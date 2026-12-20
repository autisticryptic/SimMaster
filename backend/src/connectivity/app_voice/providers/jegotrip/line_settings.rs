//! Per-receiver edits. No login material or media trust material in the read model.
use super::{account_store, lock, AccountManager};
use super::super::account_config::{AccountConfig, CallMediaConfig, ReconnectPolicy};
use crate::platform::config::{TrunkIncomingMode, TrunkProfileConfig};
use serde::{Deserialize, Serialize};
use rusqlite::OptionalExtension;

const INVALID: &str = "app_account_call_configuration_invalid";

#[derive(Serialize)]
pub(crate) struct LineSettings {
    line_id: String,
    revision: u64,
    number: Option<String>,
    login_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_check: Option<LineCheck>,
    offline_reception: bool,
    cleanup_on_disconnect: bool,
    reconnect: Option<ReconnectPolicy>,
    media_configured: bool,
    call_notifications: bool,
    trunk: TrunkProfileConfig,
    secret_set: bool,
}

/// This is a snapshot of a completed check, not the status of a live session.
/// Never expose the internal device id, device value or returned server text.
#[derive(Serialize)]
struct LineCheck {
    observed_at: i64,
    device: &'static str,
    previously_passed: bool,
    hosting_enabled: Option<bool>,
    maintenance: bool,
}

fn last_check(conn: &rusqlite::Connection, line: &str, revision: u64) -> Option<LineCheck> {
    use super::super::app_login::DeviceTrustObservation;
    // Search this account independently of the global 32-attempt UI feed.
    // A replaced/retired device invalidates prior readings even if its number
    // and receiver survived the change. A malformed latest record fails closed.
    let mut query = conn.prepare("SELECT d.id, d.revision, CASE WHEN typeof(t.device_trust)='text'
            AND length(CAST(t.device_trust AS BLOB)) BETWEEN 1 AND 2048 THEN t.device_trust END,
            t.business_state, t.error='app_login_service_maintenance',
            t.error='app_login_device_untrusted' AND t.server_code=506
        FROM app_voice_accounts a JOIN jegotrip_accounts j ON j.voice_line_id=a.line_id
        JOIN jegotrip_device_identities d ON d.account_key=j.identity_key AND d.retired=0
        JOIN jegotrip_login_attempts t ON t.account_id=j.account_id
        WHERE a.line_id=?1 AND a.revision=?2 AND t.completed=1 AND t.device_trust IS NOT NULL
          AND t.intent IN ('check_device_trust','attach_hosting','enable_hosting','prepare_local_receiver')
          AND (t.line_id=a.line_id OR t.line_id IS NULL)
          AND (SELECT COUNT(*) FROM jegotrip_accounts WHERE voice_line_id=a.line_id)=1
        ORDER BY t.updated_at DESC,t.rowid DESC LIMIT 32").ok()?;
    let mut rows = query.query(rusqlite::params![line, revision]).ok()?;
    let mut last: Option<LineCheck> = None;
    while let Some(row) = rows.next().ok()? {
        let Some(record) = row.get_ref(2).ok().and_then(|value| value.as_str().ok())
            .and_then(|text| DeviceTrustObservation::decode(text).ok()) else { break; };
        if record.device_identity_id != row.get_ref(0).ok()?.as_str().ok()?
            || record.device_identity_revision != row.get::<_,u64>(1).ok()? { continue; }
        let device = match (record.check_label(), row.get::<_, Option<bool>>(5).ok()?) {
            ("passed" | "conflict", Some(true)) => "conflict",
            (_, Some(true)) => "rejected",
            (label, _) => label,
        };
        if let Some(recent) = last.as_mut() {
            if record.observed_at < recent.observed_at && device == "passed" {
                recent.previously_passed = true;
                break;
            }
            continue;
        }
        // The observation can precede a request to switch on hosting. Only a
        // confirmed final readback supersedes it; a pending write is unknown.
        let hosting_enabled = match row.get_ref(3).ok()?.as_str().ok()? {
            "enabled" => Some(true),
            "request_uncertain" | "accepted_unconfirmed" => None,
            _ => record.hosting_enabled,
        };
        last = Some(LineCheck {
            observed_at: record.observed_at, device, previously_passed: false,
            hosting_enabled,
            maintenance: row.get::<_, Option<bool>>(4).ok()? == Some(true)
                || [record.security_verify.error.as_deref(), record.existing_device.error.as_deref(),
                record.business_query_error.as_deref()].contains(&Some("app_login_service_maintenance")),
        });
        if device != "rejected" { break; }
    }
    last
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SettingsChange {
    Reconnect { reconnect: Option<ReconnectPolicy> },
    Automation { offline_reception: bool, cleanup_on_disconnect: bool, reconnect: Option<ReconnectPolicy> },
    Trunk { trunk: TrunkProfileConfig, #[serde(default)] media: Option<Box<CallMediaConfig>> },
    CallNotifications { enabled: bool },
}

fn stored_trunk(config: &AccountConfig) -> Option<&TrunkProfileConfig> {
    config.call_media.as_ref().and_then(|m| m.trunk.as_ref()).or(config.pending_trunk.as_ref())
}

fn change_trunk(config: &mut AccountConfig, mut trunk: TrunkProfileConfig,
    media: Option<Box<CallMediaConfig>>) -> Result<(), &'static str> {
    if trunk.vowifi_only || trunk.allow_home_cellular_calls || trunk.incoming_mode == TrunkIncomingMode::BoundImmediate
        || [&trunk.asterisk_host, &trunk.username, &trunk.incoming_binding, &trunk.outgoing_binding, &trunk.context,
            &trunk.secret].iter().any(|s| s.len() > 1024 || s.chars().any(char::is_control))
        || trunk.match_host.as_ref().is_some_and(|s| s.len() > 1024 || s.chars().any(char::is_control)) {
        return Err(INVALID);
    }
    if let Some(old) = stored_trunk(config) {
        if trunk.secret.is_empty() && old.secret_set() {
            if old.asterisk_host != trunk.asterisk_host || old.asterisk_port != trunk.asterisk_port
                || old.username != trunk.username || old.registration_mode != trunk.registration_mode {
                return Err("app_account_trunk_secret_required");
            }
            trunk.secret.clone_from(&old.secret);
        }
    }
    if let Some(media) = media {
        // Initial media provisioning is separate from editing an existing PBX.
        // Never enable outgoing service, change trust or import another trunk here.
        if config.call_media.is_some() || config.profile.native_receivers.is_none()
            || config.profile.call_control.is_some() || media.trunk.is_some()
            || media.trunk_outbound || media.outbound_calls || media.call_notifications {
            return Err(INVALID);
        }
        config.profile.native_call_control = true;
        config.call_media = Some(*media);
    }
    if let Some(media) = &mut config.call_media {
        if !trunk.enabled { media.trunk_outbound = false; }
        media.trunk = Some(trunk);
        config.pending_trunk = None;
    } else {
        if trunk.enabled { return Err("app_account_media_required"); }
        config.pending_trunk = Some(trunk);
    }
    Ok(())
}

impl AccountManager {
    pub(crate) fn line_settings(&self, line: &str) -> Result<LineSettings, &'static str> {
        let stored = self.database.with_conn(|c| account_store::load(c, line))?.ok_or("app_account_not_found")?;
        let cfg = &stored.config;
        // Only expose a dialable number to the authenticated line editor.
        // Never substitute arbitrary SDK identities, SIP URIs or tokens.
        let raw = cfg.credentials.hosting.sip_number.expose_to_backend();
        let digits = raw.strip_prefix('+').unwrap_or(raw);
        let number = ((3..=20).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()))
            .then(|| raw.to_owned());
        let (login_label, last_check) = self.database.with_conn(|c| {
            let label = c.query_row(
                "SELECT login_label FROM app_voice_reception_policy WHERE line_id=?1 AND revision=?2 AND length(login_label) BETWEEN 1 AND 254",
                rusqlite::params![line,stored.metadata.revision], |r| r.get::<_,String>(0)).optional().map_err(|_| "app_account_storage_failed")?;
            Ok((label, last_check(c, line, stored.metadata.revision)))
        })?;
        let trunk = stored_trunk(cfg);
        Ok(LineSettings {
            line_id: stored.metadata.line_id, revision: stored.metadata.revision,
            number, login_label, last_check,
            offline_reception: cfg.profile.native_receivers.is_some() || cfg.profile.incoming.is_some(), cleanup_on_disconnect: true,
            reconnect: cfg.reconnect, media_configured: cfg.call_media.is_some(),
            call_notifications: cfg.call_media.as_ref().is_some_and(|m| m.call_notifications),
            trunk: trunk.map(TrunkProfileConfig::redacted).unwrap_or_default(),
            secret_set: trunk.is_some_and(TrunkProfileConfig::secret_set),
        })
    }

    pub(crate) async fn change_line_settings(&self, line: &str, revision: u64, change: SettingsChange, now: u64)
        -> Result<LineSettings, &'static str> {
        let slot = self.slot(line)?;
        let _operation = slot.operation.lock().await;
        self.check_revision(line, revision)?;
        self.require_released(line, &slot).await?;
        if lock(&slot.run).as_ref().is_some_and(|run| *lock(&run.reconnect_state) == Some("scheduled")) {
            return Err("app_account_stop_before_replace");
        }
        let stored = self.database.with_conn(|c| account_store::load(c, line))?.ok_or("app_account_not_found")?;
        if stored.metadata.revision != revision { return Err("app_account_revision_conflict"); }
        let mut config = stored.config;
        match change {
            SettingsChange::Automation { offline_reception: true, cleanup_on_disconnect: true, reconnect }
                | SettingsChange::Reconnect { reconnect } => config.reconnect = reconnect,
            SettingsChange::Automation { .. } => return Err("app_account_configuration_invalid"),
            SettingsChange::Trunk { trunk, media } => change_trunk(&mut config, trunk, media)?,
            SettingsChange::CallNotifications { enabled } => {
                config.call_media.as_mut().ok_or("app_account_media_required")?.call_notifications = enabled;
            }
        }
        super::reception_policy::apply_defaults(&mut config);
        config.validate(now)?;
        self.database.with_conn(|c| account_store::replace_settings(c, line, revision, &config, now))?;
        if let Some(old) = lock(&slot.run).take() { old.retire(); }
        self.line_settings(line)
    }
}
