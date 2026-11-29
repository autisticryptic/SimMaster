//! Account adapter for the existing Common login and alias READ. An independent
//! opt-in admits negative preempt notices; no resolver, automatic read or WRITE.
use super::*;
use super::super::{account_config::SessionAliasReadConfig, account_runtime::AliasAccount,
    im_inbox::ImReceiptGate, rpc_stream::CodecError, ue_alias_action::{AliasAction, AliasObservation}, ue_alias_login::AliasLogin};

const SCOPE: &str = "app_account_session_alias_scope_invalid";
const ABSENT: &str = "app_account_session_alias_not_installed";
const TIMEOUT: &str = "app_account_session_alias_timeout";
const CAPACITY: &str = "app_account_session_alias_capacity";

impl RuntimeProfile {
    pub(in super::super) fn with_session_alias_preempt(mut self, config: Option<super::super::account_config::SessionAliasPreemptConfig>) -> Result<Self, ProfileError> {
        let Some(config) = config else { return Ok(self); };
        if !config.current_session || self.session_alias_preempt || !self.session_alias_read || self.native_receivers.is_none() {
            return Err(ProfileError::InvalidConfiguration);
        }
        add_bytes(&mut self.byte_length, std::mem::size_of_val(&config))?;
        self.session_alias_preempt = true; Ok(self)
    }
    pub(in super::super) fn with_session_alias_read(mut self, config: Option<SessionAliasReadConfig>) -> Result<Self, ProfileError> {
        let Some(config) = config else { return Ok(self); };
        if !config.current_session || self.session_alias_read || self.common_bootstrap.is_none() || self.gateway_uri.is_some()
            || self.client_properties.iter().any(|p| matches!(p.key.as_slice(), b"DomainName" | b"Arc.Realm")) {
            return Err(ProfileError::InvalidConfiguration);
        }
        add_bytes(&mut self.byte_length, std::mem::size_of_val(&config))?;
        self.session_alias_read = true;
        Ok(self)
    }
}
impl NativeHostingBackend {
    pub(in super::super) fn session_alias_installed(&self) -> bool { self.profile.session_alias_read }
    // Claim the backend before registering a lease or constructing a cleanup
    // owner. A factory accidentally returning a used backend must not cause
    // the losing run's retirement guard to close the first account's socket.
    pub(in super::super) fn reserve_alias_binding(&self) -> Result<Arc<std::sync::OnceLock<AliasAccount>>, &'static str> {
        if !self.session_alias_installed() { return Err(ABSENT); }
        let binding = Arc::new(std::sync::OnceLock::new());
        self.alias_account.set(binding.clone()).map_err(|_| SCOPE)?;
        Ok(binding)
    }
    pub(super) fn bound_account(&self) -> Option<&AliasAccount> { self.alias_account.get()?.get() }
    pub(super) async fn login_with_account_alias(&self, attempt: &Attempt, commands: &RuntimeCommands,
        plan: Option<&ProvisionedCommonLogin>, inputs: ArcLoginInputs<'_>, routing: &[RpcProperty<'_>]) -> Result<RuntimeReceipt, BackendFailure> {
        let account = self.bound_account().ok_or(BackendFailure::Unavailable)?;
        let common = self.profile.common.as_ref().ok_or(BackendFailure::Unavailable)?;
        let plan = plan.ok_or(BackendFailure::Unavailable)?;
        let gate = account.parent_gate().ok_or(BackendFailure::Unavailable)?;
        let binding = AliasLogin::from_account(&attempt.owner, &attempt.scope, plan, &common.router, gate, &inputs, account.clone())
            .map_err(|_| BackendFailure::Unavailable)?;
        let binding = if self.profile.session_alias_preempt { binding.with_preempt(self.profile.rpc_timeout.min(Duration::from_secs(30))).map_err(|_| BackendFailure::Unavailable)? } else { binding };
        commands.login_with_alias_source(&attempt.owner, &attempt.scope, binding, inputs, routing).await.map_err(|_| BackendFailure::Disconnected)
    }
    fn alias_attempt_ready(attempt: &Attempt) -> bool {
        let state = lock(&attempt.state);
        state.configured && !state.retired && !state.unregister_started && !state.logout_started
            && attempt.scope.is_open() && !attempt.scope.session_revoked()
    }
    pub(in super::super) fn reserve_account_alias(&self, started: Instant, source: &AliasAccount, gate: Arc<ImReceiptGate>)
        -> Result<Arc<AliasAction>, &'static str> {
        let account = self.bound_account().ok_or(ABSENT)?;
        if !account.same(source) { return Err(SCOPE); }
        let attempt = lock(&self.state).slot.clone().ok_or(SCOPE)?;
        if !Self::alias_attempt_ready(&attempt) { return Err(SCOPE); }
        let deadline = started.checked_add(self.profile.rpc_timeout.min(Duration::from_secs(30))).ok_or(TIMEOUT)?;
        account.require_current(&attempt.owner, &attempt.scope, &gate)?;
        if Instant::now() >= deadline { return Err(TIMEOUT); }
        AliasAction::from_account(&attempt.owner, &attempt.scope, gate, deadline, account.clone()).map_err(|e|
            if e == CodecError::TooLarge { CAPACITY } else if Instant::now() >= deadline { TIMEOUT } else { SCOPE })
    }
    pub(in super::super) async fn read_account_alias(&self, action: Arc<AliasAction>) -> Result<AliasObservation, &'static str> {
        let account = self.bound_account().ok_or(ABSENT)?;
        if action.account().is_none_or(|a| !a.same(account)) { return Err(SCOPE); }
        let owner = action.owner();
        let scope = action.scope();
        let attempt = self.original(owner).map_err(|_| SCOPE)?;
        if !attempt.scope.matches(&scope) || !Self::alias_attempt_ready(&attempt) { return Err(SCOPE); }
        account.require_current(owner, &scope, &action.parent_gate())?;
        if Instant::now() >= action.deadline() { return Err(TIMEOUT); }
        let commands = attempt.commands(owner, &scope).map_err(|_| SCOPE)?;
        let routing = borrowed(&self.profile.poll_routing);
        commands.read_aliases(action, &routing).await.map_err(|e| match e {
            RuntimeError::Timeout => TIMEOUT, RuntimeError::Backpressure => CAPACITY,
            RuntimeError::Protocol => "app_account_session_alias_reply_invalid", _ => SCOPE,
        })
    }
}
