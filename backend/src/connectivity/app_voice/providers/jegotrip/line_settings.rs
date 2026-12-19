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
    offline_reception: bool,
    cleanup_on_disconnect: bool,
    reconnect: Option<ReconnectPolicy>,
    media_configured: bool,
    call_notifications: bool,
    trunk: TrunkProfileConfig,
    secret_set: bool,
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
        let login_label = self.database.with_conn(|c| c.query_row(
            "SELECT login_label FROM app_voice_reception_policy WHERE line_id=?1 AND revision=?2 AND length(login_label) BETWEEN 1 AND 254",
            rusqlite::params![line,stored.metadata.revision], |r| r.get::<_,String>(0)).optional().map_err(|_| "app_account_storage_failed"))?;
        let trunk = stored_trunk(cfg);
        Ok(LineSettings {
            line_id: stored.metadata.line_id, revision: stored.metadata.revision,
            number, login_label,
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
