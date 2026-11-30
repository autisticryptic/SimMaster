//! One original correlated multi-AID read. Only full admitted receive groups
//! publish a result; cached/synthetic maps cannot construct this observation.
use super::{arc_session::UserEntryAuth,native_rpc_budget::NativeRpcReservation,rpc_batch::BatchRequest,
    rpc_pending::RpcConnectionScope,session::AttemptOwner,ue_batch_query::{BatchQuery,data_error},
    user_entry_data::{AID_TO_UID_METHOD,RecipientUri,batch::CompleteAidMap},user_entry_rpc::UserEntryError as E};
use std::{fmt,sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}},time::Instant};
#[derive(Default)]struct ResultState{staged:Option<Result<CompleteAidMap,E>>,result:Option<Result<CompleteAidMap,E>>,received:bool,taken:bool}
pub(super) struct BatchRead{sequence:i32,query:Arc<BatchQuery>,auth:Box<UserEntryAuth>,deadline:Instant,cancelled:AtomicBool,state:Mutex<ResultState>,_charge:Arc<NativeRpcReservation>}
fn lock<T>(m:&Mutex<T>)->std::sync::MutexGuard<'_,T>{m.lock().unwrap_or_else(|p|p.into_inner())}
impl fmt::Debug for BatchRead{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("BatchRead(<redacted>)")}}
impl BatchRead{
    pub(super) fn original(sequence:i32,query:Arc<BatchQuery>,auth:Box<UserEntryAuth>,deadline:Instant,charge:Arc<NativeRpcReservation>)->Result<Arc<Self>,E>{
        query.require_current()?;let scope=query.scope();if Instant::now()>=deadline{return Err(E::Timeout);}if sequence<=0||!auth.matches(query.owner(),&scope)||!charge.belongs_to(&scope)||deadline>query.deadline(){return Err(E::Scope);}
        if !query.admit_once(){return Err(E::Scope);}
        Ok(Arc::new(Self{sequence,query,auth,deadline,cancelled:AtomicBool::new(false),state:Mutex::default(),_charge:charge}))
    }
    pub(super) fn sequence(&self)->i32{self.sequence}
    pub(super) fn query(&self)->&Arc<BatchQuery>{&self.query}
    pub(super) fn cancel(&self){self.cancelled.store(true,Ordering::Release);}
    pub(super) fn current(&self)->bool{!self.cancelled.load(Ordering::Acquire)&&self.query.live()&&self.auth.matches(self.query.owner(),&self.query.scope())&&Instant::now()<self.deadline}
    pub(super) fn pending(&self)->bool{self.current()&&!lock(&self.state).received}
    pub(super) fn expired(&self)->bool{Instant::now()>=self.deadline}
    pub(super) fn require_current(&self)->Result<(),E>{self.query.require_current()?;if Instant::now()>=self.deadline{Err(E::Timeout)}else if self.current(){Ok(())}else{Err(E::Scope)}}
    pub(super) fn nested(&self)->BatchRequest<'_>{BatchRequest{method:AID_TO_UID_METHOD.as_bytes(),arguments:self.query.arguments_retained(),metadata:self.query.metadata().to_vec()}}
    pub(super) fn stage(&self,code:u32,bytes:&[u8]){
        if !self.pending()||lock(&self.state).staged.is_some(){return;}
        let result=self.require_current().and_then(|()|self.query.data().complete(code,bytes).map_err(data_error));
        let mut state=lock(&self.state);if !state.received&&state.staged.is_none(){state.staged=Some(result);}
    }
    pub(super) fn finish_group(&self,valid:bool){
        let current=if valid{self.require_current()}else{Err(E::Protocol)};
        let mut state=lock(&self.state);let Some(staged)=state.staged.take()else{return;};
        if !state.received{state.received=true;state.result=Some(current.and(staged));}
    }
    pub(super) fn take(&self)->Option<Result<CompleteAidMap,E>>{
        if Instant::now()>=self.deadline{return Some(Err(E::Timeout));}
        if !self.current(){return Some(Err(E::Scope));}
        let mut s=lock(&self.state);if s.taken{return Some(Err(E::Scope));}
        let r=s.result.take()?;s.taken=true;Some(r)
    }
}
pub(super) struct BatchWait{read:Arc<BatchRead>,armed:bool}
impl BatchWait{
    pub(super) fn new(read:Arc<BatchRead>)->Self{Self{read,armed:true}}
    pub(super) fn sequence(&self)->i32{self.read.sequence()}
    pub(super) fn read(&self)->&Arc<BatchRead>{&self.read}
    pub(super) fn disarm(&mut self){self.armed=false;}
    pub(super) fn abandon(mut self){self.read.cancel();self.armed=false;}
    pub(super) fn finish(&mut self)->Option<Result<BatchObservation,E>>{
        let result=self.read.take()?;self.armed=false;
        Some(result.and_then(|map|{self.read.require_current()?;Ok(BatchObservation{read:self.read.clone(),map})}))
    }
}
impl Drop for BatchWait{fn drop(&mut self){if self.armed{self.read.cancel();self.read.query.cancel();}}}
pub(super) struct BatchObservation{read:Arc<BatchRead>,map:CompleteAidMap}
impl fmt::Debug for BatchObservation{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("BatchObservation(<redacted>)")}}
impl BatchObservation{
    pub(super) fn count_for(&self,query:&Arc<BatchQuery>)->Result<usize,E>{
        if !Arc::ptr_eq(query,self.read.query()){return Err(E::Scope);}self.read.require_current()?;self.map.count_for(query.data()).ok_or(E::Scope)
    }
    pub(super) fn uid_for(&self,query:&Arc<BatchQuery>,index:usize)->Option<&[u8]>{
        self.count_for(query).ok()?;let uri=RecipientUri::parse(query.input(index)?).ok()?;self.map.uid_for(query.data(),uri.aid())
    }
    // SQL is checked by the bound WRITE journal, never while holding a
    // snapshot/IO lock. This is only the original in-memory observation.
    pub(super) fn current_for_write(&self,query:&Arc<BatchQuery>)->bool{
        Arc::ptr_eq(query,self.read.query())&&query.current_target()&&self.read.current()
    }
    pub(super) fn member_rows<'a>(&'a self,query:&'a Arc<BatchQuery>)->Result<BatchMemberRows<'a>,E>{
        Ok(BatchMemberRows{observation:self,query,count:self.count_for(query)?})
    }
    pub(super) fn matches(&self,owner:&AttemptOwner,scope:&RpcConnectionScope)->bool{self.read.query.matches(owner,scope)&&self.read.current()}
}

/// Bound, borrowed lookup for one local transformation. The original intent
/// and SQL/actor conditions are checked again before a result can escape.
pub(super) struct BatchMemberRows<'a>{observation:&'a BatchObservation,query:&'a Arc<BatchQuery>,count:usize}
impl<'a> BatchMemberRows<'a>{
    pub(super) fn len(&self)->usize{self.count}
    pub(super) fn matches_alias(&self,alias:&super::ue_alias_action::AliasAction)->bool{
        self.query.shares_alias_source(alias)&&self.observation.read.current()
    }
    pub(super) fn row(&self,index:usize)->Option<(&'a [u8],&'a [u8])>{
        if index>=self.count||!self.observation.read.current(){return None;}
        let label=self.query.input(index)?;
        let pair=RecipientUri::parse(label).ok()?.aid();
        Some((label,self.observation.map.uid_for(self.query.data(),pair)?))
    }
}
