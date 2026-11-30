//! A single private #User observation on one matched Common login plan. The
//! bootstrap domain is NOT an unconditional Arc.Realm. No URI-to-owner API.
use super::super::{arc_session::ArcLoginInputs, im_inbox::ImReceiptGate, native_rpc_budget::NativeRpcReservation,
    router_connector::RouterPolicy, rpc_batch::BatchRequest, rpc_pending::RpcConnectionScope,
    rpc_stream::{CodecError, RpcProperty}, runtime_provision::ProvisionedCommonLogin,
    session::AttemptOwner, ue_alias_data::AliasRows};
use std::{fmt, mem::size_of, sync::{Arc, Mutex, MutexGuard, Weak}, time::Instant};

const METHOD: &[u8] = b"getRelations.User.User";
#[derive(Default)]
struct State {
    retired: bool,
    waiting: Weak<AliasRead>,
    // Distinguishes this read's full reply from cached data left by a failed
    // refresh or a selective notification. Neither weak link owns a read.
    observed: Weak<AliasRead>,
    snapshot: Option<AliasRows>,
}
pub(in super::super) struct AliasOrigin {
    owner: AttemptOwner, scope: RpcConnectionScope, gate: Arc<ImReceiptGate>,
    account: Option<super::super::account_runtime::AliasAccount>,
    // Exact bytes from the matched provision, never a public effective-realm
    // assertion. A later different DomainName only invalidates this context.
    domain_basis: zeroize::Zeroizing<Vec<u8>>,
    realm: Arc<super::super::ue_realm::RealmContext>,
    state: Mutex<State>, _charge: Arc<NativeRpcReservation>,
}
impl AliasOrigin {
    /// Called while binding the actual login, before its request is prepared.
    /// Never reconstruct this brand after login from equal-looking strings.
    pub(in super::super) fn from_plan(owner: &AttemptOwner, scope: &RpcConnectionScope, router: &RouterPolicy,
        plan: &ProvisionedCommonLogin, inputs: &ArcLoginInputs<'_>, gate: Arc<ImReceiptGate>) -> Result<Arc<Self>, CodecError> {
        Self::from_bound_plan(owner, scope, router, plan, inputs, gate, None)
    }
    pub(in super::super) fn from_bound_plan(owner: &AttemptOwner, scope: &RpcConnectionScope, router: &RouterPolicy,
        plan: &ProvisionedCommonLogin, inputs: &ArcLoginInputs<'_>, gate: Arc<ImReceiptGate>,
        account: Option<super::super::account_runtime::AliasAccount>) -> Result<Arc<Self>, CodecError> {
        let fields = plan.fields_for(owner, scope, router).map_err(|_| CodecError::InvalidField)?;
        if plan.bootstrap_call_id() <= 0 || !gate.live() || scope.session_revoked()
            || inputs.domain_name != fields.domain_name || inputs.domain_id != fields.domain_id
            || inputs.application_id != fields.application_id || inputs.device_info_cc != fields.device_info_cc
            || inputs.client_properties.iter().any(|p| matches!(p.key, b"DomainName" | b"Arc.Realm")) {
            return Err(CodecError::InvalidField);
        }
        let charge = scope.reserve_native_rpc(size_of::<Self>() + owner.line_id().len() + fields.domain_name.len() + 128)?;
        let realm = super::super::ue_realm::RealmContext::prepare(owner,scope,router,plan,gate.clone())?;
        let source = Arc::new(Self { owner: owner.clone(), scope: scope.clone(), gate, account, realm,
            domain_basis: zeroize::Zeroizing::new(fields.domain_name.to_vec()), state: Mutex::default(), _charge: charge });
        source.require_account()?;
        Ok(source)
    }
    fn require_account(&self) -> Result<(), CodecError> {
        if let Some(account) = &self.account {
            account.require_current(&self.owner, &self.scope, &self.gate).map_err(|e|
                if e == "app_account_session_alias_capacity" { CodecError::TooLarge } else { CodecError::InvalidField })?;
        }
        Ok(())
    }
    pub(in super::super) fn account_current(&self) -> bool { self.require_account().is_ok() }
    pub(in super::super) fn require_action(&self, action: &super::super::ue_alias_action::AliasAction) -> Result<(), CodecError> {
        let same_account = match (&self.account, action.account()) {
            (Some(original), Some(prepared)) => original.same(prepared), (None, None) => true, _ => false,
        };
        if !same_account || !self.matches(&self.owner, &self.scope) || !action.realm_is(&self.realm) || !Arc::ptr_eq(&self.gate, &action.parent_gate()) || !action.matches(&self.owner, &self.scope) {
            return Err(CodecError::InvalidField);
        }
        self.require_account()
    }
    pub(in super::super) fn domain_basis_is(&self, bytes: &[u8]) -> bool { self.domain_basis.as_slice() == bytes && self.realm.same_value(bytes) }
    pub(in super::super) fn begin_realm_install(&self)->Result<super::super::ue_realm::RealmInstall,CodecError>{self.realm.begin()}
    /// __adjustOutParams installs login fields and patches successful swap
    /// fields. Absent DomainName keeps the original fallback; empty, opaque or
    /// different bytes cannot renew it. Retirement is sticky even for A-B-A.
    /// Arc.Realm in this map is NOT the separate MTC UE property setter.
    pub(in super::super) fn observe_domain_basis(&self, fields: &[RpcProperty<'_>]) {
        if fields.iter().any(|p| p.key == b"DomainName" && !self.domain_basis_is(p.value)) { self.retire(); }
    }
    pub(in super::super) fn owner(&self) -> &AttemptOwner { &self.owner }
    pub(in super::super) fn scope(&self) -> &RpcConnectionScope { &self.scope }
    fn state(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|p| p.into_inner()) }
    fn live(&self) -> bool { self.scope.is_open() && !self.scope.session_revoked() && self.gate.live() && self.realm.current() }
    pub(in super::super) fn matches(&self, owner: &AttemptOwner, scope: &RpcConnectionScope) -> bool {
        // Before original login encoding a candidate may only be bound; reads
        // additionally require the actual committed context through live().
        &self.owner == owner && self.scope.matches(scope) && self.realm.eligible() && !self.state().retired
    }
    pub(in super::super) fn retire(&self) {
        self.realm.retire();
        let mut state = self.state(); *state = State { retired: true, ..State::default() };
    }
    pub(in super::super) fn reported_pair(&self, kind: &[u8], value: &[u8]) -> Option<bool> {
        let s = self.state();
        if self.account.is_some() || !self.live() || s.retired || kind.is_empty() || value.is_empty() { return None; }
        s.snapshot.as_ref().map(|rows| rows.contains(kind, value))
    }
    // A private negative-only mutation. The caller must authenticate the
    // original notification before using it; never creates a known empty set.
    pub(in super::super) fn preempt(&self, kind: &[u8], value: &[u8]) {
        if kind.is_empty() || value.is_empty() { return; }
        let mut s = self.state();
        if !self.live() || s.retired { return; }
        s.waiting = Weak::new();
        s.observed = Weak::new();
        if let Some(rows) = &mut s.snapshot { rows.preempt(kind, value); }
    }
}
impl fmt::Debug for AliasOrigin { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("AliasOrigin(<redacted>)") } }

pub(in super::super) struct AliasRead { origin: Arc<AliasOrigin>, sequence: i32, deadline: Instant,
    outcome: Mutex<Option<Result<(), CodecError>>>, actor_interest: Mutex<Option<(Arc<ImReceiptGate>,Arc<ImReceiptGate>)>>, _charge: Arc<NativeRpcReservation> }
impl AliasRead {
    pub(super) fn start(origin: &Arc<AliasOrigin>, sequence: i32, deadline: Instant) -> Result<Arc<Self>, CodecError> {
        let mut s = origin.state();
        let now = Instant::now();
        if !origin.live() || s.retired || sequence <= 0 || now >= deadline
            || deadline.saturating_duration_since(now) > std::time::Duration::from_secs(30)
            || s.waiting.upgrade().is_some_and(|old| now < old.deadline) { return Err(CodecError::InvalidField); }
        let charge = origin.scope.reserve_native_rpc(size_of::<Self>() + 4096)?;
        let read = Arc::new(Self { origin: origin.clone(), sequence, deadline, outcome: Mutex::new(None), actor_interest: Mutex::new(None), _charge: charge });
        s.waiting = Arc::downgrade(&read);
        s.observed = Weak::new();
        Ok(read)
    }
    pub(super) fn sequence(&self) -> i32 { self.sequence }
    fn is_waiting(&self, s: &State) -> bool {
        std::ptr::eq(s.waiting.as_ptr(), self) && !s.retired && self.origin.live() && self.actor_current() && Instant::now() < self.deadline
    }
    fn actor_current(&self)->bool{self.actor_interest.lock().unwrap_or_else(|p|p.into_inner()).as_ref().is_none_or(|(interest,parent)|interest.live()&&parent.live())}
    pub(in super::super) fn account_current(&self) -> bool { self.origin.account_current() }
    pub(in super::super) fn pending(&self) -> bool { self.is_waiting(&self.origin.state()) }
    pub(in super::super) fn cancel(&self) {
        let mut s = self.origin.state(); if std::ptr::eq(s.waiting.as_ptr(), self) { s.waiting = Weak::new(); }
    }
    pub(super) fn nested(&self) -> BatchRequest<'static> {
        BatchRequest { method: METHOD, arguments: &[0, 0, 1, 0, 0], metadata: vec![RpcProperty { key: b"id", value: b"#User" }] }
    }
    pub(super) fn stage(self: &Arc<Self>, code: u32, bytes: &[u8]) -> StagedAliases {
        let rows = if self.pending() { AliasRows::decode(&self.origin.scope, code, bytes) } else { Err(CodecError::InvalidField) };
        StagedAliases { read: self.clone(), rows }
    }
}
impl fmt::Debug for AliasRead { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("AliasRead(<redacted>)") } }
/// No raw rows/bytes leave this scope. A failed refresh leaves the last good
/// snapshot unchanged. The original interest and absolute deadline are checked
/// again *after* decoding and all sibling event validation, under the same lock.
pub(in super::super) struct StagedAliases { read: Arc<AliasRead>, rows: Result<AliasRows, CodecError> }
impl StagedAliases {
    pub(super) fn sequence(&self) -> i32 { self.read.sequence }
    pub(super) fn belongs_to(&self, read: &Arc<AliasRead>) -> bool { Arc::ptr_eq(&self.read, read) }
    pub(in super::super) fn discard(self) { self.read.cancel(); }
    pub(super) fn finish(self, origin: &Arc<AliasOrigin>) {
        if !Arc::ptr_eq(&self.read.origin, origin) { return; }
        // Do not publish even a well-formed stale reply into the last-good cache.
        // In particular no DB lock may be nested inside origin.state().
        if !origin.account_current() { self.read.cancel(); return; }
        let mut s = origin.state();
        if !self.read.is_waiting(&s) { return; }
        s.waiting = Weak::new();
        let outcome = match self.rows {
            Ok(rows) => { s.snapshot = Some(rows); s.observed = Arc::downgrade(&self.read); Ok(()) }
            Err(error) => Err(error),
        };
        *self.read.outcome.lock().unwrap_or_else(|p| p.into_inner()) = Some(outcome);
    }
}
pub(in super::super) enum AliasOutcome { Expired, Live(Option<Result<(), CodecError>>) }
pub(in super::super) struct AliasWait(Arc<AliasRead>);
impl AliasWait {
    pub(in super::super) fn original(read: Arc<AliasRead>) -> Self { Self(read) }
    pub(in super::super) fn sequence(&self) -> i32 { self.0.sequence }
    pub(in super::super) fn attach_actor_interest(&self,gate:Arc<ImReceiptGate>,parent:Arc<ImReceiptGate>)->bool{
        let state=self.0.origin.state();if !self.0.is_waiting(&state)||!gate.live()||!parent.live(){return false;}
        let mut slot=self.0.actor_interest.lock().unwrap_or_else(|p|p.into_inner());if slot.is_some(){return false;}*slot=Some((gate,parent));true
    }
    /// Sample the actual clipped READ deadline under its original state lock.
    /// Do not compare an earlier actor tick with a later decoder clock: crossing
    /// the deadline between those two reads is expiration, not cancellation.
    pub(in super::super) fn sampled_outcome(&self) -> AliasOutcome {
        let read = &self.0; let s = read.origin.state();
        if Instant::now() >= read.deadline { return AliasOutcome::Expired; }
        if s.retired || !read.origin.live() || !read.actor_current() { return AliasOutcome::Live(Some(Err(CodecError::InvalidField))); }
        let value = *read.outcome.lock().unwrap_or_else(|p| p.into_inner());
        if value == Some(Ok(())) && !std::ptr::eq(s.observed.as_ptr(), Arc::as_ptr(read)) { return AliasOutcome::Live(Some(Err(CodecError::InvalidField))); }
        if value.is_none() && !std::ptr::eq(s.waiting.as_ptr(), Arc::as_ptr(read)) { return AliasOutcome::Live(Some(Err(CodecError::InvalidField))); }
        AliasOutcome::Live(value)
    }
    pub(in super::super) fn outcome(&self) -> Option<Result<(), CodecError>> {
        match self.sampled_outcome() { AliasOutcome::Expired => Some(Err(CodecError::InvalidField)), AliasOutcome::Live(value) => value }
    }
    /// Read-only DATA from exactly this successful, still-current full reply.
    /// Failure, supersession or even a selective mutation cannot borrow it.
    pub(in super::super) fn observed_pair(&self, owner: &AttemptOwner, scope: &RpcConnectionScope, kind: &[u8], value: &[u8]) -> Option<bool> {
        if kind.is_empty() || value.is_empty() { return None; }
        self.observed(owner, scope, |rows| rows.contains(kind, value))
    }
    pub(in super::super) fn observed_any_pair(&self, owner:&AttemptOwner, scope:&RpcConnectionScope, pairs:&[super::super::user_entry_data::Aid<'_>])->Option<bool>{
        self.observed(owner,scope,|rows|pairs.iter().any(|aid|rows.contains(aid.kind().bytes(),aid.value())))
    }
    pub(in super::super) fn observed_count(&self, owner: &AttemptOwner, scope: &RpcConnectionScope) -> Option<usize> {
        self.observed(owner, scope, AliasRows::count)
    }
    fn observed<T>(&self, owner: &AttemptOwner, scope: &RpcConnectionScope, select: impl FnOnce(&AliasRows) -> T) -> Option<T> {
        let read = &self.0; let origin = &read.origin;
        if !origin.account_current() { return None; }
        let s = origin.state();
        if &origin.owner != owner || !origin.scope.matches(scope) || !origin.live() || s.retired
            || !read.actor_current() || Instant::now() >= read.deadline || !std::ptr::eq(s.observed.as_ptr(), Arc::as_ptr(read)) { return None; }
        s.snapshot.as_ref().map(select)
    }
}
impl Drop for AliasWait { fn drop(&mut self) { self.0.cancel(); } }
