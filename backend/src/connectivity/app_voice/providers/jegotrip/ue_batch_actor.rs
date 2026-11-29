//! Single-set READ on original Common actor. Cancellation retires interest,
//! never interrupts an already-owned mixed frame or resubmits business work.
use super::*;
use super::super::{ue_batch_query::{BatchQuery,BatchInterest},ue_batch_read::{BatchWait,BatchObservation},user_entry_rpc::UserEntryError as E};
pub(super) struct MultiWork{query:Arc<BatchQuery>,routing:Vec<Property>,reply:oneshot::Sender<Result<BatchObservation,E>>,_charge:Arc<super::super::native_rpc_budget::NativeRpcReservation>}
impl MultiWork{pub(super) fn bytes(&self)->usize{std::mem::size_of::<Self>()+self.routing.iter().map(|p|p.key.len()+p.value.len()).sum::<usize>()}pub(super) fn deadline(&self)->Instant{self.query.deadline()}pub(super) fn reject(self,e:E){let _=self.reply.send(Err(e));}}
pub(in super::super) struct MultiPending{wait:BatchWait,work:MultiWork}
fn mapped(e:RuntimeError)->E{match e{RuntimeError::Timeout=>E::Timeout,RuntimeError::Backpressure=>E::Capacity,RuntimeError::Protocol=>E::Protocol,_=>E::Scope}}
impl RuntimeCommands{
    pub(in super::super) async fn multi_aid(&self,query:Arc<BatchQuery>,routing:&[RpcProperty<'_>])->Result<BatchObservation,E>{
        query.require_current()?;let owner=query.owner();let scope=query.scope();if !self.accepts(owner,&scope)||!query.claim(){return Err(E::Scope);}
        let mut interest=BatchInterest::new(query.clone());
        let bytes=routing.iter().try_fold(std::mem::size_of::<MultiWork>()+128usize,|n,p|n.checked_add(p.key.len()+p.value.len()+std::mem::size_of::<Property>()+std::mem::size_of::<RpcProperty<'_>>()).ok_or(E::Capacity))?;
        let charge=scope.reserve_native_rpc(bytes).map_err(|_|E::Capacity)?;let routing=Property::capture(routing).map_err(mapped)?;let(reply,result)=oneshot::channel();
        let submitted=self.enqueue(owner,&scope,Operation::MultiAid(Box::new(MultiWork{query:query.clone(),routing,reply,_charge:charge}))).map_err(mapped)?;
        let op=async{submitted.await.map_err(|_|E::Scope)?.map_err(mapped)?;result.await.map_err(|_|E::Scope)?};
        let observation=tokio::select!{biased;_=query.retired()=>return Err(E::Scope),r=tokio::time::timeout_at(query.deadline().into(),op)=>r.map_err(|_|E::Timeout)??};
        observation.count_for(&query)?;interest.disarm();Ok(observation)
    }
}
impl<I> Actor<I> where I:AsyncRead+AsyncWrite+Unpin+Send+'static{
    pub(super) async fn prepare_multi(&mut self,work:MultiWork,end:Option<Instant>,elapsed:u64)->Result<(super::super::arc_protocol::OwnedCallPackets,Box<MultiPending>),RuntimeError>{
        let fail=|work:MultiWork,error:E|{work.reject(error);match error{E::Capacity=>RuntimeError::Backpressure,E::Timeout=>RuntimeError::Timeout,_=>RuntimeError::Scope}};
        if self.common.is_none()||self.backend.client_read_state().multi.is_some()||work.reply.is_closed()||!work.query.matches(&self.owner,&self.scope){return Err(fail(work,E::Scope));}
        let Some(end)=end else{return Err(fail(work,E::Scope));};let end=end.min(work.deadline());
        if Instant::now()>=end{return Err(fail(work,E::Timeout));}
        let wait=match self.backend.begin_multi_aid(work.query.clone(),end){Ok(w)=>w,Err(_)if Instant::now()>=end=>return Err(fail(work,E::Timeout)),Err(e)=>return Err(fail(work,e))};
        #[cfg(test)]if let Some(test)=work.query.test(){test.after_admission(wait.sequence(),&self.scope).await;}
        if Instant::now()>=end{wait.abandon();return Err(fail(work,E::Timeout));}
        if let Err(e)=work.query.require_current(){wait.abandon();return Err(fail(work,e));}
        if work.reply.is_closed(){wait.abandon();return Err(fail(work,E::Scope));}
        let packets=match self.backend.prepare_swap(elapsed,&borrowed(&work.routing)){Ok(p)=>p,Err(e)=>{wait.abandon();return Err(fail(work,match e{super::super::arc_protocol::ProtocolError::Batch(super::super::batch_scheduler::BatchError::Backpressure)=>E::Capacity,_=>E::Protocol}));}};
        Ok((packets,Box::new(MultiPending{wait,work})))
    }
    #[cfg(test)]pub(super) fn multi_prefix_test(&mut self,pending:&MultiPending)->Result<(),RuntimeError>{if let Some(test)=pending.work.query.test(){if test.is_prefix(){self.common.as_mut().ok_or(RuntimeError::Closed)?.gate_client_read_test(test);}}Ok(())}
    pub(super) fn retain_multi(&mut self,pending:Box<MultiPending>){self.backend.client_read_state_mut().multi=Some(pending);self.finish_multi(Ok(()));}
    pub(super) fn multi_sequences_pending(&self,sequences:&[i32])->bool{self.backend.client_read_state().multi.as_ref().is_some_and(|p|sequences.contains(&p.wait.sequence()))}
    pub(super) fn retire_multi(&mut self){
        let Some(p)=self.backend.client_read_state().multi.as_ref()else{return;};
        let error=if p.wait.read().expired(){Some(E::Timeout)}else if p.work.reply.is_closed()||!p.wait.read().current(){Some(E::Scope)}else{None};
        if let Some(e)=error{let mut p=self.backend.client_read_state_mut().multi.take().expect("original multi retirement");p.wait.read().cancel();p.wait.disarm();let _=p.work.reply.send(Err(e));}
    }
    pub(super) fn finish_multi(&mut self,outcome:Result<(),RuntimeError>){
        let Some(p)=self.backend.client_read_state_mut().multi.as_mut()else{return;};
        let result=if let Err(e)=outcome{Some(Err(mapped(e)))}else if p.work.reply.is_closed(){Some(Err(E::Scope))}else{p.wait.finish()};
        if let Some(result)=result{let mut p=self.backend.client_read_state_mut().multi.take().expect("original multi completion");if result.is_err(){p.wait.read().cancel();}p.wait.disarm();let _=p.work.reply.send(result);}
    }
}
