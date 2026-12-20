//! Import the owner's existing phone App authorization into one hosted line.
//!
//! The file carries the phone App's current account summary, its stable App
//! UUID and the existing App session token. Nothing is trusted from the file:
//! the App HTTPS `user_info` and `getCallStatus` responses must confirm the
//! same account, original UUID trust and fresh phone/SIP material. Hosting
//! state is reported but is not required: the operator may import login and
//! device authorization before enabling the remote business later. No business
//! switch, enrolment, device report, receiver start or forced login is
//! performed. Paused/blocked reception state is preserved by the same-identity
//! refresh path.
use super::{AppLoginManager, Error};
use super::http::{CallStatus, TransportFactory};
use super::super::{account_store, credentials::Secret};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

const FORMAT: &str = "jegotrip-authorization-migration";
const VERSION: u32 = 1;
const SOURCE: &str = "android_root_phone";

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthorizationImportRequest {
    pub expected_revision: u64,
    pub confirm: bool,
    pub file: AuthorizationMigration,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuthorizationMigration {
    pub format: String,
    pub version: u32,
    pub exported_at: i64,
    pub source: String,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub app_version_code: Option<i64>,
    pub account: MigrationAccount,
    pub device: MigrationDevice,
    pub authorization: MigrationAuthorization,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MigrationAccount {
    pub country_code: String,
    pub mobile: String,
    pub username: String,
    #[serde(default)]
    pub account_id: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MigrationDevice {
    pub app_device_uuid: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MigrationAuthorization {
    pub app_session_token: Secret,
}

#[derive(Serialize)]
pub(crate) struct AuthorizationImportView {
    pub line_id: String,
    pub revision: u64,
    pub masked_number: String,
    pub masked_login_name: String,
    pub device_uuid: String,
    pub exported_at: i64,
    pub app_version: Option<String>,
    pub server_verification: AuthorizationImportVerification,
}

#[derive(Serialize)]
pub(crate) struct AuthorizationImportVerification {
    pub authentication_code: i64,
    pub hosting_enabled: bool,
    pub local_cs_forward: Option<i64>,
    pub checked_at: i64,
    pub phone_credentials_refreshed: bool,
    pub device_identity_id: String,
    pub device_identity_revision: u64,
    pub unchanged_device_identity: bool,
}

struct LinkedSummary {
    account_id: String,
    identity_key: Vec<u8>,
}

fn invalid() -> Error { Error::new("app_login_request_invalid") }
fn bounded_text(value: &str, minimum: usize, maximum: usize, digits: bool) -> bool {
    (minimum..=maximum).contains(&value.len())
        && !value.chars().any(char::is_control)
        && (!digits || value.bytes().all(|byte| byte.is_ascii_digit()))
}
fn valid_hint(value: &str) -> bool {
    value.strip_suffix("***").is_some_and(|prefix| prefix.chars().count() == 1 && !prefix.chars().any(char::is_control))
}

impl AuthorizationMigration {
    fn validate(&self, _now: i64) -> Result<(), Error> {
        if self.format != FORMAT || self.version != VERSION || self.source != SOURCE || self.exported_at < 0
            || !bounded_text(&self.account.country_code, 1, 4, true)
            || !bounded_text(&self.account.mobile, 1, 20, true)
            || !bounded_text(self.account.username.trim(), 1, 254, false)
            || self.account.account_id.as_deref().is_some_and(|value| !bounded_text(value, 1, 254, false))
            || !super::device_identity::valid_phone_app_uuid(&self.device.app_device_uuid)
            || !bounded_text(self.authorization.app_session_token.expose_to_backend(), 1, 4096, false)
            || self.app_version.as_deref().is_some_and(|value| !super::config::valid_app_version(value))
            || self.app_version_code.is_some_and(|value| value <= 0 || value > 2_147_483_647) {
            return Err(invalid());
        }
        Ok(())
    }
}

fn require_current_authorization(status: CallStatus) -> Result<CallStatus, Error> {
    if status.authentication_code != Some(1) { return Err(Error::new("app_login_device_untrusted")); }
    Ok(status)
}
fn masked_hint(username: &str) -> String {
    let first = username.trim().chars().next().unwrap_or('*');
    format!("{first}***")
}
fn linked_summary(conn: &Connection, line_id: &str) -> Result<Option<LinkedSummary>, Error> {
    let mut statement = conn.prepare("SELECT account_id, identity_key FROM jegotrip_accounts WHERE voice_line_id=?1 LIMIT 2")
        .map_err(|_| Error::new("app_login_storage_failed"))?;
    let rows = statement.query_map([line_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<Vec<u8>>>(1)?)))
        .map_err(|_| Error::new("app_login_storage_failed"))?
        .collect::<Result<Vec<_>, _>>().map_err(|_| Error::new("app_login_storage_failed"))?;
    if rows.len() > 1 { return Err(Error::new("app_login_line_conflict")); }
    let Some((account_id, key)) = rows.into_iter().next() else { return Ok(None); };
    if !super::valid_attempt_id(&account_id) { return Err(Error::new("app_login_storage_failed")); }
    let key = key.ok_or(Error::new("app_login_storage_failed"))?;
    if key.len() != 32 { return Err(Error::new("app_login_storage_failed")); }
    Ok(Some(LinkedSummary { account_id, identity_key: key }))
}

impl AppLoginManager {
    pub(crate) async fn import_authorization(&self, line_id: &str, request: AuthorizationImportRequest, now: i64)
        -> Result<AuthorizationImportView, Error> {
        if !request.confirm || request.expected_revision == 0 || !account_store::valid_line_id(line_id) || now < 0 {
            return Err(invalid());
        }
        request.file.validate(now)?;
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) { return Err(Error::new("app_login_shutting_down")); }
        let (_, configuration_revision, configuration) = self.selected_configuration().map_err(Error::new)?;
        let configuration = configuration.ok_or(Error::new("app_login_deployment_missing"))?;
        let runtime = configuration.runtime.clone().ok_or(Error::new("app_login_native_configuration_missing"))?;
        let accounts = self.accounts.upgrade().ok_or(Error::new("app_login_unavailable"))?;
        accounts.login_preflight_refresh(line_id, request.expected_revision).map_err(Error::new)?;
        let stored = self.database.with_conn(|conn| account_store::load(conn, line_id))
            .map_err(Error::new)?.ok_or(Error::new("app_login_line_conflict"))?;
        if stored.metadata.revision != request.expected_revision { return Err(Error::new("app_login_line_conflict")); }
        let expected_identity = format!("+{}{}", request.file.account.country_code, request.file.account.mobile);
        if stored.config.credentials.sdk.account_identity.expose_to_backend() != expected_identity
            || stored.config.credentials.hosting.sip_number.expose_to_backend() != expected_identity {
            return Err(Error::new("app_login_identity_mismatch"));
        }
        let summary = self.database.with_conn(|conn| linked_summary(conn, line_id).map_err(|e| e.code))
            .map_err(Error::new)?.ok_or(Error::new("app_login_line_conflict"))?;

        let mut client = self.factory.build(&configuration.http)?;
        client = client.with_trusted_reuse()?;
        client = client.with_device_id(&request.file.device.app_device_uuid);
        client = client.with_session_token(&request.file.authorization.app_session_token)?;
        let bound = client.bound_number_for_import().await?;
        let bound_identity = bound.identity();
        if bound_identity.as_str() != expected_identity.as_str()
            || request.file.account.account_id.as_deref().is_some_and(|expected|
                bound.app_account_id().is_some_and(|actual| actual != expected)) {
            return Err(Error::new("app_login_identity_mismatch"));
        }
        let account_key = client.account_key(&bound)?;
        if account_key != summary.identity_key { return Err(Error::new("app_login_identity_mismatch")); }

        // Read-only origin checks: the live server must still recognize the
        // original phone UUID and enabled hosting before any local write.
        let initial = client.call_status().await?;
        require_current_authorization(initial)?;
        let material = client.phone_credentials(&bound).await?;
        let fresh = runtime.bind(&bound_identity, material)?;
        fresh.validate(now as u64).map_err(|_| Error::new("app_login_native_configuration_invalid"))?;
        let latest = client.call_status().await?;
        let latest = require_current_authorization(latest)?;

        // Re-check the line admission and update only the same account's device
        // identity. Active runs/conflicts fail before the line config is touched.
        accounts.login_preflight_refresh(line_id, request.expected_revision).map_err(Error::new)?;
        let existing = self.database.with_conn(|conn|
            super::device_identity::active_for_account(conn, &account_key).map_err(|e| e.code)
        ).map_err(Error::new)?;
        let unchanged = existing.as_ref().is_some_and(|snapshot|
            snapshot.device_id.expose_to_backend().eq_ignore_ascii_case(&request.file.device.app_device_uuid));
        if !unchanged {
            let (id, revision) = existing.as_ref().map_or((None, 0), |snapshot| (Some(snapshot.id.as_str()), snapshot.revision));
            self.database.with_conn(|conn| super::device_identity::set(conn, id, revision, Some(&account_key),
                Some(&request.file.device.app_device_uuid), now).map_err(|e| e.code)).map_err(Error::new)?;
        }
        let snapshot = self.database.with_conn(|conn|
            super::device_identity::active_for_account(conn, &account_key).map_err(|e| e.code)
        ).map_err(Error::new)?.ok_or(Error::new("app_login_storage_failed"))?;

        let refreshed = accounts.refresh_login(line_id, request.expected_revision, fresh, now as u64).await
            .map_err(Error::new)?;
        let hint = masked_hint(&request.file.account.username);
        let masked = bound.masked();
        if !valid_hint(&hint) { return Err(Error::new("app_login_storage_failed")); }
        let account_id = self.database.with_conn(|conn| super::accounts::record(
            conn, &account_key, &hint, &masked, configuration_revision, now).map_err(|e| e.code))
            .map_err(Error::new)?;
        if account_id != summary.account_id { return Err(Error::new("app_login_identity_mismatch")); }

        Ok(AuthorizationImportView {
            line_id: line_id.to_owned(),
            revision: refreshed.account.revision,
            masked_number: masked,
            masked_login_name: hint,
            device_uuid: request.file.device.app_device_uuid,
            exported_at: request.file.exported_at,
            app_version: request.file.app_version,
            server_verification: AuthorizationImportVerification {
                authentication_code: latest.authentication_code.unwrap_or(1),
                hosting_enabled: latest.hosting_enabled,
                local_cs_forward: latest.local_cs_forward,
                checked_at: now,
                phone_credentials_refreshed: true,
                device_identity_id: snapshot.id,
                device_identity_revision: snapshot.revision,
                unchanged_device_identity: unchanged,
            },
        })
    }
}
