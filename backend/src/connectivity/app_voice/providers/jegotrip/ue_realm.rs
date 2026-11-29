//! One ephemeral UE realm owner for the supported provisioned Common session.
//! Original 6AAA1C commits Arc_AcGetConfig("Arc.Realm") through the UE store;
//! that getter selects DomainName, whereas later config patches are NOT setters.
//! No raw setter, profile-file loader, generation counter or public input exists
//! here. Unsupported original JNI/profile mutations cannot mint a new context.
use super::{im_inbox::ImReceiptGate, native_rpc_budget::NativeRpcReservation, router_connector::{RouterPolicy,RouterPolicyIdentity},
    rpc_pending::RpcConnectionScope, rpc_stream::CodecError, runtime_provision::ProvisionedCommonLogin, session::AttemptOwner};
use std::{fmt,sync::{Arc,Mutex,Weak,atomic::{AtomicBool,Ordering}}};
use zeroize::Zeroizing;

#[derive(Default)]
enum Slot { #[default] Vacant, Installing(Weak<RealmContext>), Committed(Weak<RealmContext>), Retired }
#[derive(Default)]
pub(super) struct RealmSlot { state: Mutex<Slot> }
fn lock<T>(m:&Mutex<T>)->std::sync::MutexGuard<'_,T>{m.lock().unwrap_or_else(|p|p.into_inner())}
impl RealmSlot {
    pub(super) fn original()->Arc<Self>{Arc::new(Self::default())}
    pub(super) fn retire(&self){
        let context={
            let mut s=lock(&self.state);
            let context=match &*s{Slot::Installing(r)|Slot::Committed(r)=>r.upgrade(),_=>None};
            if let Some(r)=&context{r.invalidate();}*s=Slot::Retired;context
        };
        // A last strong holder's Drop re-enters the slot: never drop it while
        // holding this mutex, including a simultaneous context-owner teardown.
        drop(context);
    }
    pub(super) fn current(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,gate:&Arc<ImReceiptGate>)->Option<Arc<RealmContext>>{
        let r={let s=lock(&self.state);let Slot::Committed(r)=&*s else{return None;};r.upgrade()?};
        (r.matches(owner,scope,gate)&&r.current()).then_some(r)
    }
}
/// Identity is this actual stored object, not its bytes or a resettable integer.
/// It owns the committed value and original provenance until the last holder.
pub(super) struct RealmContext {
    owner:AttemptOwner, scope:RpcConnectionScope, gate:Arc<ImReceiptGate>,
    _source:RpcConnectionScope, _bootstrap_id:i32, _router:RouterPolicyIdentity,
    realm:Zeroizing<Vec<u8>>, committed:AtomicBool, retired:AtomicBool, changed:tokio::sync::Notify,
    _charge:Arc<NativeRpcReservation>,
}
impl fmt::Debug for RealmContext {fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("RealmContext(<redacted>)")}}
impl RealmContext {
    // A plan cannot be made from a UI string: from_reply matched its original
    // request, complete result and separately prebound destination/Router.
    pub(super) fn prepare(owner:&AttemptOwner,scope:&RpcConnectionScope,router:&RouterPolicy,plan:&ProvisionedCommonLogin,gate:Arc<ImReceiptGate>)->Result<Arc<Self>,CodecError>{
        let fields=plan.fields_for(owner,scope,router).map_err(|_|CodecError::InvalidField)?;
        if !scope.is_open()||scope.session_revoked()||!gate.live()||plan.bootstrap_call_id()<=0{return Err(CodecError::InvalidField);}
        let bytes=std::mem::size_of::<Self>().checked_add(owner.line_id().len()).and_then(|n|n.checked_add(fields.domain_name.len()+128)).ok_or(CodecError::TooLarge)?;
        let charge=scope.reserve_native_rpc(bytes)?;
        Ok(Arc::new(Self{owner:owner.clone(),scope:scope.clone(),gate,_source:plan.original_source_scope(),_bootstrap_id:plan.bootstrap_call_id(),_router:router.original_identity(),
            realm:Zeroizing::new(fields.domain_name.to_vec()),committed:AtomicBool::new(false),retired:AtomicBool::new(false),changed:tokio::sync::Notify::new(),_charge:charge}))
    }
    pub(super) fn matches(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,gate:&Arc<ImReceiptGate>)->bool{
        &self.owner==owner&&self.scope.matches(scope)&&Arc::ptr_eq(&self.gate,gate)&&self.eligible()
    }
    pub(super) fn eligible(&self)->bool{self.scope.is_open()&&!self.scope.session_revoked()&&self.gate.live()&&!self.retired.load(Ordering::Acquire)&&self._charge.belongs_to(&self.scope)}
    pub(super) fn current(&self)->bool{self.committed.load(Ordering::Acquire)&&self.eligible()}
    pub(super) fn same_value(&self,value:&[u8])->bool{self.realm.as_slice()==value}
    pub(super) fn permits_target(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,gate:&Arc<ImReceiptGate>,router:&RouterPolicy,target:&super::user_entry_client_target::NewClientTarget)->bool{
        self.current()&&self.matches(owner,scope,gate)&&self._router.matches(router)&&target.matches(owner,scope,router)
            &&target.original_source_is(&self._source)&&target.original_bootstrap_id()==self._bootstrap_id
            &&target.realm_for(owner,scope,router).is_some_and(|v|self.same_value(v))
    }
    fn invalidate(&self){self.retired.store(true,Ordering::Release);self.changed.notify_waiters();}
    pub(super) fn retire(&self){
        self.invalidate();
        let slot=self.scope.realm_slot();let mut s=lock(&slot.state);
        if matches!(&*s,Slot::Installing(r)|Slot::Committed(r) if std::ptr::eq(r.as_ptr(),self)){*s=Slot::Retired;}
    }
    /// Single admission before the original login is encoded. Dropping an
    /// unsubmitted claim refunds only its vacancy; a committed slot is terminal.
    pub(super) fn begin(self:&Arc<Self>)->Result<RealmInstall,CodecError>{
        let slot=self.scope.realm_slot();let mut s=lock(&slot.state);
        if !self.eligible()||self.committed.load(Ordering::Acquire)||!matches!(*s,Slot::Vacant){return Err(CodecError::InvalidField);}
        *s=Slot::Installing(Arc::downgrade(self));Ok(RealmInstall{context:self.clone(),done:false})
    }
    pub(super) async fn invalidated(&self){
        loop{let changed=self.changed.notified();tokio::pin!(changed);changed.as_mut().enable();if !self.current(){return;}changed.await;}
    }
    #[cfg(test)]pub(super) fn value(&self)->Option<&[u8]>{self.current().then_some(self.realm.as_slice())}
}
pub(super) struct RealmInstall{context:Arc<RealmContext>,done:bool}
impl RealmInstall {
    // No SQL, IO, await, external callback or allocation under the slot mutex.
    pub(super) fn commit(mut self)->Result<(),CodecError>{
        let slot=self.context.scope.realm_slot();let mut s=lock(&slot.state);
        if !self.context.eligible()||!matches!(&*s,Slot::Installing(r) if std::ptr::eq(r.as_ptr(),Arc::as_ptr(&self.context))){return Err(CodecError::InvalidField);}
        self.context.committed.store(true,Ordering::Release);*s=Slot::Committed(Arc::downgrade(&self.context));self.done=true;Ok(())
    }
}
impl Drop for RealmInstall{fn drop(&mut self){
    if self.done{return;}let slot=self.context.scope.realm_slot();let mut s=lock(&slot.state);
    if matches!(&*s,Slot::Installing(r) if std::ptr::eq(r.as_ptr(),Arc::as_ptr(&self.context))){
        *s=if self.context.eligible(){Slot::Vacant}else{Slot::Retired};
    }
}}
impl Drop for RealmContext{fn drop(&mut self){self.retire();}}
