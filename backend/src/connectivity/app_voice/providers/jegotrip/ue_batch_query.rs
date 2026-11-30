//! A purpose-private, single-use complete AID READ preparation. Not a member
//! rewrite, persistent WRITE intent, CREATE grant, or general resolver API.
use super::{account_runtime::AliasAccount, im_inbox::ImReceiptGate, native_rpc_budget::NativeRpcReservation,
    router_connector::RouterPolicy, rpc_pending::RpcConnectionScope, rpc_stream::CodecError, session::AttemptOwner,
    ue_realm::RealmContext, user_entry_client_target::NewClientTarget, user_entry_ownership::UserEntryBook,
    user_entry_data::{AidKind,RecipientUri,batch::{BatchAidData,BatchDataError}}, user_entry_rpc::UserEntryError as E};
use std::{fmt,sync::{Arc,atomic::{AtomicBool,Ordering}},time::{Duration,Instant}};
use zeroize::Zeroizing;
pub(super) struct BatchQuery {
    owner:AttemptOwner, scope:RpcConnectionScope, gate:Arc<ImReceiptGate>, interest:Arc<ImReceiptGate>,
    realm:Arc<RealmContext>, target:Arc<NewClientTarget>, book:Arc<UserEntryBook>, account:Option<AliasAccount>,
    deadline:Instant, claimed:AtomicBool, admitted:AtomicBool, inputs:Vec<Zeroizing<Vec<u8>>>, data:Arc<BatchAidData>,
    factory:Zeroizing<Vec<u8>>, cc:Zeroizing<Vec<u8>>, _charge:Arc<NativeRpcReservation>,
    #[cfg(test)] test:std::sync::Mutex<Option<Arc<super::router_runtime::tests::client_read_io::ClientReadIoTest>>>,
}
impl fmt::Debug for BatchQuery{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("BatchQuery(<redacted>)")}}
pub(super) fn data_error(e:BatchDataError)->E{match e{BatchDataError::Scope=>E::Scope,BatchDataError::Capacity=>E::Capacity,BatchDataError::Rejected=>E::Rejected,BatchDataError::Ambiguous=>E::Ambiguous,BatchDataError::InvalidRequest=>E::Configuration,_=>E::Protocol}}
impl BatchQuery {
    #[cfg(test)]
    pub(super) fn original(owner:&AttemptOwner,scope:&RpcConnectionScope,router:&RouterPolicy,target:Arc<NewClientTarget>,book:Arc<UserEntryBook>,gate:Arc<ImReceiptGate>,inputs:&[&[u8]],deadline:Instant)->Result<Arc<Self>,E>{Self::capture(owner,scope,router,target,book,gate,inputs,deadline,None)}
    pub(super) fn from_account(owner:&AttemptOwner,scope:&RpcConnectionScope,router:&RouterPolicy,target:Arc<NewClientTarget>,book:Arc<UserEntryBook>,gate:Arc<ImReceiptGate>,inputs:&[&[u8]],deadline:Instant,account:AliasAccount)->Result<Arc<Self>,E>{Self::capture(owner,scope,router,target,book,gate,inputs,deadline,Some(account))}
    fn capture(owner:&AttemptOwner,scope:&RpcConnectionScope,router:&RouterPolicy,target:Arc<NewClientTarget>,book:Arc<UserEntryBook>,gate:Arc<ImReceiptGate>,inputs:&[&[u8]],deadline:Instant,account:Option<AliasAccount>)->Result<Arc<Self>,E>{
        let now=Instant::now();if now>=deadline{return Err(E::Timeout);}if deadline.duration_since(now)>Duration::from_secs(30)||inputs.is_empty()||inputs.len()>128{return Err(E::Configuration);}
        let realm=scope.realm_slot().current(owner,scope,&gate).ok_or(E::Scope)?;
        if !book.matches_client_target(owner,scope,&target)||!realm.permits_target(owner,scope,&gate,router,&target){return Err(E::Scope);}
        if let Some(a)=&account{a.require_current(owner,scope,&gate).map_err(|_|E::Scope)?;}
        let factory=target.factory_input_for(owner,scope,router).ok_or(E::Scope)?;let cc=target.cc_for(owner,scope,router).ok_or(E::Scope)?;
        let mut size=std::mem::size_of::<Self>()+owner.line_id().len()+target.retained_bytes()+factory.len()+cc.len()+256;
        for raw in inputs{let uri=RecipientUri::parse(raw).map_err(|_|E::Configuration)?;if uri.kind()==AidKind::Uid{return Err(E::Configuration);}if !uri.authority().is_some_and(|v|realm.same_value(v)){return Err(E::Realm);}size=size.checked_add(raw.len()+std::mem::size_of::<Zeroizing<Vec<u8>>>()+std::mem::size_of::<super::user_entry_data::Aid<'_>>()).ok_or(E::Capacity)?;}
        let charge=scope.reserve_native_rpc(size).map_err(|_|E::Capacity)?;
        let mut aids=Vec::with_capacity(inputs.len());
        for raw in inputs{aids.push(RecipientUri::parse(raw).map_err(|_|E::Configuration)?.aid());}
        let data=BatchAidData::capture(scope,&aids).map_err(data_error)?;
        let q=Arc::new(Self{owner:owner.clone(),scope:scope.clone(),gate,interest:ImReceiptGate::fresh(),realm,target:target.clone(),book,account,deadline,claimed:AtomicBool::new(false),admitted:AtomicBool::new(false),
            inputs:inputs.iter().map(|v|Zeroizing::new(v.to_vec())).collect(),data,factory:Zeroizing::new(factory.to_vec()),cc:Zeroizing::new(cc.to_vec()),_charge:charge,
            #[cfg(test)]test:std::sync::Mutex::new(None)});
        q.require_current()?;Ok(q)
    }
    pub(super) fn owner(&self)->&AttemptOwner{&self.owner}
    pub(super) fn scope(&self)->RpcConnectionScope{self.scope.clone()}
    pub(super) fn deadline(&self)->Instant{self.deadline}
    pub(super) fn live(&self)->bool{self.scope.is_open()&&!self.scope.session_revoked()&&self.gate.live()&&self.interest.live()&&self.realm.current()&&self.book.permits_client_read(&self.owner,&self.scope)&&Instant::now()<self.deadline}
    pub(super) fn current_target(&self)->bool{self.live()&&self.book.matches_client_target(&self.owner,&self.scope,&self.target)}
    pub(super) fn require_current(&self)->Result<(),E>{
        if Instant::now()>=self.deadline{return Err(E::Timeout);}
        if !self.live()||!self.book.matches_client_target(&self.owner,&self.scope,&self.target){return Err(E::Scope);}
        if let Some(a)=&self.account{a.require_current(&self.owner,&self.scope,&self.gate).map_err(|_|E::Scope)?;}
        if Instant::now()>=self.deadline{return Err(E::Timeout);}if !self.live(){return Err(E::Scope);}Ok(())
    }
    pub(super) fn matches(&self,owner:&AttemptOwner,scope:&RpcConnectionScope)->bool{&self.owner==owner&&self.scope.matches(scope)&&self.live()}
    pub(super) fn realm_is(&self,realm:&Arc<RealmContext>)->bool{Arc::ptr_eq(&self.realm,realm)&&self.realm.current()}
    pub(super) fn shares_alias_source(&self,alias:&super::ue_alias_action::AliasAction)->bool{
        self.matches(alias.owner(),&alias.scope())&&alias.live()&&alias.realm_is(&self.realm)&&Arc::ptr_eq(&self.gate,&alias.parent_gate())
            &&self.account.as_ref().zip(alias.account()).is_some_and(|(batch,read)|batch.same(read))
    }
    pub(super) fn claim(&self)->bool{self.live()&&self.claimed.compare_exchange(false,true,Ordering::SeqCst,Ordering::SeqCst).is_ok()}
    pub(super) fn admit_once(&self)->bool{self.live()&&self.admitted.compare_exchange(false,true,Ordering::SeqCst,Ordering::SeqCst).is_ok()}
    pub(super) fn cancel(&self){self.interest.retire();}
    pub(super) fn data(&self)->&Arc<BatchAidData>{&self.data}
    pub(super) fn arguments(&self)->Result<&[u8],CodecError>{self.data.arguments().map(|b|b.expose_to_transport()).ok_or(CodecError::InvalidField)}
    pub(super) fn arguments_retained(&self)->&[u8]{self.data.retained_arguments()}
    pub(super) fn metadata(&self)->[super::rpc_stream::RpcProperty<'_>;2]{[super::rpc_stream::RpcProperty{key:b"DeviceInfo.CC",value:&self.cc},super::rpc_stream::RpcProperty{key:b"id",value:&self.factory}]}
    pub(super) fn input(&self,index:usize)->Option<&[u8]>{self.inputs.get(index).map(|v|v.as_slice())}
    pub(super) async fn retired(&self){tokio::select!{biased;_=self.scope.session_ended()=>{},_=self.gate.retired()=>{},_=self.interest.retired()=>{},_=self.realm.invalidated()=>{},_=self.book.retired()=>{}}}
    #[cfg(test)]pub(super) fn set_test(&self,t:Arc<super::router_runtime::tests::client_read_io::ClientReadIoTest>){assert!(self.test.lock().unwrap().replace(t).is_none());}
    #[cfg(test)]pub(super) fn test(&self)->Option<Arc<super::router_runtime::tests::client_read_io::ClientReadIoTest>>{self.test.lock().unwrap().clone()}
}
pub(super) struct BatchInterest{query:Arc<BatchQuery>,armed:bool}
impl BatchInterest{pub(super) fn new(query:Arc<BatchQuery>)->Self{Self{query,armed:true}}pub(super) fn disarm(&mut self){self.armed=false;}}
impl Drop for BatchInterest{fn drop(&mut self){if self.armed{self.query.cancel();}}}
