//! A remembered local preference. No saved session, automatic business change,
//! phone login or restoration of readiness. Each boot uses a fresh receiver.
use super::{AccountConfig, AccountManager, AccountView, ManagedRun, Phase, TerminalObservation, unix_now};
use rusqlite::{OptionalExtension, params};
use std::sync::Arc;

const STORAGE: &str = "app_account_storage_failed";

#[derive(Clone, Copy)]
pub(super) enum StartMode<'a> { Manual, Resume(Option<&'a str>), Boot }

pub(super) fn apply_defaults(config: &mut AccountConfig) {
    config.cleanup_on_disconnect = true;
    config.profile.offline_reception = config.profile.native_receivers.is_some() || config.profile.incoming.is_some();
}

impl TerminalObservation {
    pub(super) fn blocks_resume(&self) -> bool {
        matches!(self.phase, Phase::AuthenticationFailed | Phase::CredentialExpired)
            || matches!(self.error, "app_account_authentication_rejected" | "app_account_credential_expired"
                | "app_account_session_revoked" | "app_account_hosting_rejected")
            || self.startup_failure.is_some_and(|failure| failure.blocks_reconnect())
    }
}

pub(super) fn block(run: &ManagedRun) -> Result<(), &'static str> {
    run.database.with_conn(|c| {
        c.execute("UPDATE app_voice_reception_policy SET mode='blocked'
            WHERE line_id=?1 AND revision=?2 AND mode='enabled' AND EXISTS(
            SELECT 1 FROM app_voice_runtime_leases WHERE line_id=?1 AND revision=?2 AND run_nonce=?3)",
            params![run.line_id, run.revision, run.run_token.nonce()]).map_err(|_| STORAGE)?;
        Ok(())
    })
}

impl AccountManager {
    pub(super) fn reception_mode(&self, line: &str, revision: u64) -> Result<Option<&'static str>, &'static str> {
        self.database.with_conn(|c| {
            let mode: Option<String> = c.query_row("SELECT mode FROM app_voice_reception_policy WHERE line_id=?1 AND revision=?2",
                params![line,revision], |r| r.get(0)).optional().map_err(|_| STORAGE)?;
            match mode.as_deref() {
                None => Ok(None), Some("enabled") => Ok(Some("enabled")), Some("paused") => Ok(Some("paused")),
                Some("blocked") => Ok(Some("blocked")), _ => Err(STORAGE),
            }
        })
    }

    pub(super) fn with_reception_mode(&self, mut view: AccountView) -> Result<AccountView, &'static str> {
        view.reception_mode = self.reception_mode(&view.account.line_id, view.account.revision)?;
        view.manual_start_required = view.reception_mode != Some("enabled");
        Ok(view)
    }

    pub(super) fn enable_reception(&self, line: &str, revision: u64, label: Option<&str>) -> Result<(), &'static str> {
        self.database.with_conn(|c| {
            let changed = c.execute("INSERT INTO app_voice_reception_policy(line_id,revision,mode,login_label)
                SELECT line_id,revision,'enabled',?3 FROM app_voice_accounts WHERE line_id=?1 AND revision=?2
                ON CONFLICT(line_id) DO UPDATE SET revision=excluded.revision,mode='enabled',
                login_label=coalesce(excluded.login_label,CASE WHEN revision=excluded.revision THEN login_label END)",
                params![line,revision,label]).map_err(|_| STORAGE)?;
            if changed == 1 { Ok(()) } else { Err("app_account_revision_conflict") }
        })
    }

    pub(super) fn pause_reception(&self, line: &str, revision: u64) -> Result<(), &'static str> {
        self.database.with_conn(|c| {
            c.execute("UPDATE app_voice_reception_policy SET mode='paused' WHERE line_id=?1 AND revision=?2",
                params![line,revision]).map_err(|_| STORAGE)?;
            Ok(())
        })
    }

    pub(crate) async fn resume_reception(&self, line: &str, revision: u64, now: u64, label: Option<&str>)
        -> Result<AccountView, &'static str> {
        if self.login_process_owner().is_none() { return Err("app_account_runtime_owner_unconfirmed"); }
        Box::pin(self.start_with(line, revision, now, None, StartMode::Resume(label))).await
    }

    pub(crate) fn start_saved_receivers(self: &Arc<Self>, mut shutdown: crate::platform::shutdown::ShutdownSignal) {
        if self.login_process_owner().is_none() { return; }
        let manager = self.clone();
        let Ok(lines) = self.database.with_conn(super::account_store::list) else {
            tracing::warn!("Unable to read stored receiver preferences"); return;
        };
        tokio::spawn(async move {
            // Let the management API start before network work. Recheck mode,
            // owner, revision and any intervening start under the line lock.
            tokio::select! {
                _ = shutdown.wait() => return,
                _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
            }
            for line in lines {
                if shutdown.is_shutting_down() { return; }
                if manager.reception_mode(&line.line_id, line.revision) != Ok(Some("enabled")) { continue; }
                if let Err(code) = Box::pin(manager.start_with(&line.line_id, line.revision, unix_now(), None, StartMode::Boot)).await {
                    tracing::warn!(code, "Saved receiver did not start");
                }
            }
        });
    }
}
