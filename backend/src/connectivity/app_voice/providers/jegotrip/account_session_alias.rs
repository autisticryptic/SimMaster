//! A READ of this login's aliases is not a directory query, a realm assertion
//! or a group grant. Only the count from *this* complete response can escape.
use super::*;
use super::super::{im_inbox::ImReceiptGate, ue_alias_action::AliasAction};

const SCOPE: &str = "app_account_session_alias_scope_invalid";
const TIMEOUT: &str = "app_account_session_alias_timeout";

/// Installed once, by start_with, before the original controller starts. A
/// retained login, action or physical frame must not keep the ManagedRun alive.
#[derive(Clone)]
pub(in super::super) struct AliasAccount(std::sync::Weak<ManagedRun>);
impl AliasAccount {
    pub(super) fn original(run: &Arc<ManagedRun>) -> Self { Self(Arc::downgrade(run)) }
    pub(in super::super) fn same(&self, other: &Self) -> bool { self.0.ptr_eq(&other.0) }
    pub(in super::super) fn parent_gate(&self) -> Option<Arc<ImReceiptGate>> {
        Some(self.0.upgrade()?.im_gate.clone())
    }
    // Never called under the snapshot or physical IO mutex. The three SQL
    // checks share one SQLite snapshot even if another connection owns the DB.
    pub(in super::super) fn require_current(&self, owner: &AttemptOwner, scope: &RpcConnectionScope,
        gate: &Arc<ImReceiptGate>) -> Result<(), &'static str> {
        let run = self.0.upgrade().ok_or(SCOPE)?;
        let active = || run.accepting.load(Ordering::SeqCst) && !run.stopping.load(Ordering::SeqCst)
            && !run.finalized.load(Ordering::SeqCst) && Arc::ptr_eq(&run.im_gate, gate) && gate.live()
            && run.credential_expiry.is_none_or(|at| unix_now() < at)
            && owner.line_id() == run.line_id && scope.is_open() && !scope.session_revoked()
            && run.backend.original_scope(owner).is_some_and(|s| s.matches(scope));
        if !active() { return Err(SCOPE); }
        let config = run.relation_configuration.as_ref().ok_or(SCOPE)?;
        run.database.with_conn(|conn| {
            let tx = conn.unchecked_transaction().map_err(|_| SCOPE)?;
            let token = &run.run_token;
            if !account_runs::runtime_matches(&tx, token)? { return Err(SCOPE); }
            account_runs::require_live(&tx, token.line_id(), token.revision(), token.nonce()).map_err(|_| SCOPE)?;
            config.require_current(&tx, token.line_id(), token.revision(), scope).map_err(|e|
                if e == "app_account_relation_capacity" { "app_account_session_alias_capacity" } else { SCOPE })?;
            tx.commit().map_err(|_| SCOPE)
        })?;
        if active() { Ok(()) } else { Err(SCOPE) }
    }
}

/// Move-only, captured before controller acquisition, never reconstructed from
/// a line ID after an await. Dropping it does not send or repeat a request.
pub(crate) struct PreparedSessionAliasRead { run: Arc<ManagedRun>, action: Arc<AliasAction> }
#[cfg(test)]
impl PreparedSessionAliasRead {
    pub(super) fn hold_actor(&self, point: super::super::router_runtime::tests::client_read_io::ClientReadTestPoint)
        -> Arc<super::super::router_runtime::tests::client_read_io::ClientReadIoTest> {
        let hold = super::super::router_runtime::tests::client_read_io::ClientReadIoTest::original(point);
        self.action.set_test(hold.clone());
        hold
    }
}
impl fmt::Debug for PreparedSessionAliasRead {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("PreparedSessionAliasRead(<redacted>)") }
}
impl AccountManager {
    pub(crate) fn prepare_session_alias_read(&self, line: &str, revision: u64, read_consent: bool)
        -> Result<PreparedSessionAliasRead, &'static str> {
        let started = Instant::now();
        if !read_consent { return Err("app_account_session_alias_consent_required"); }
        self.check_revision(line, revision)?;
        let slot = self.slot(line)?;
        let run = lock(&slot.run).clone().ok_or(SCOPE)?;
        if run.line_id != line || run.revision != revision { return Err(SCOPE); }
        run.configuration_current()?;
        let action = run.backend.reserve_account_alias(started, &AliasAccount::original(&run), run.im_gate.clone())?;
        Ok(PreparedSessionAliasRead { run, action })
    }
    fn check_alias_preparation(&self, p: &PreparedSessionAliasRead) -> Result<(), &'static str> {
        if Instant::now() >= p.action.deadline() { return Err(TIMEOUT); }
        let slot = self.slot(&p.run.line_id)?;
        if !lock(&slot.run).as_ref().is_some_and(|r| Arc::ptr_eq(r, &p.run)) || !p.action.live() { return Err(SCOPE); }
        p.run.configuration_current()?;
        let account = p.action.account().ok_or(SCOPE)?;
        if !account.same(&AliasAccount::original(&p.run)) { return Err(SCOPE); }
        account.require_current(p.action.owner(), &p.action.scope(), &p.action.parent_gate())?;
        if Instant::now() >= p.action.deadline() { return Err(TIMEOUT); }
        Ok(())
    }
    /// Synchronously reserve on the original run. The caller receives only a
    /// single-use future for a count, not the prepared action or any rows.
    pub(crate) fn session_alias_count<'m>(&'m self, line: &str, revision: u64, read_consent: bool,
        authorized: impl Fn() -> bool + Send + Sync + 'm,
    ) -> Result<impl std::future::Future<Output = Result<usize, &'static str>> + Send + 'm, &'static str> {
        if !authorized() { return Err("app_account_session_alias_auth_required"); }
        let p = self.prepare_session_alias_read(line, revision, read_consent)?;
        Ok(self.finish_session_alias_checked(p, authorized))
    }
    /// Number of reported triples (not distinct identities). A known empty
    /// result is zero; a stale, rejected or absent observation is an error.
    pub(crate) async fn finish_session_alias_read(&self, p: PreparedSessionAliasRead) -> Result<usize, &'static str> {
        self.finish_session_alias_checked(p, || true).await
    }
    async fn finish_session_alias_checked(&self, p: PreparedSessionAliasRead, authorized: impl Fn() -> bool + Send + Sync) -> Result<usize, &'static str> {
        self.check_alias_preparation(&p)?;
        let deadline = p.action.deadline();
        let controller = tokio::select! { biased;
            _ = p.action.retired() => return Err(SCOPE),
            r = tokio::time::timeout_at(deadline.into(), p.run.controller.lock()) => r.map_err(|_| TIMEOUT)?,
        };
        self.check_alias_preparation(&p)?;
        if controller.phase() != Phase::Hosted || controller.resource_owner().as_ref() != Some(p.action.owner()) { return Err(SCOPE); }
        drop(controller);
        // Controller contention must not admit an action on a retired web
        // session. Only the account capability (not web credentials) enters IO.
        if !authorized() { return Err("app_account_session_alias_auth_required"); }
        let response = tokio::select! { biased;
            _ = p.action.retired() => return Err(SCOPE),
            r = tokio::time::timeout_at(deadline.into(), Box::pin(p.run.backend.read_account_alias(p.action.clone()))) => r.map_err(|_| TIMEOUT)?,
        };
        // Check disclosure authorization before the final native deadline and
        // same-observation checks: time spent checking cannot extend the READ.
        if !authorized() { return Err("app_account_session_alias_auth_required"); }
        let observation = response?;
        self.check_alias_preparation(&p)?;
        observation.count_for(&p.action).ok_or_else(|| if observation.expired() { TIMEOUT } else { SCOPE })
    }
}
