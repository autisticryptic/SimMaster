//! Internal explicit READ preparation only. No HTTP surface or implicit CREATE
//! use. Future WRITE requires its own persistent intent and fresh authorization.
use super::*;
use super::super::{ue_batch_query::{BatchQuery,BatchInterest},ue_batch_read::BatchObservation,runtime_backend::multi_error};
const SCOPE:&str="app_account_multi_aid_scope_invalid";
const TIMEOUT:&str="app_account_multi_aid_timeout";
pub(in super::super) struct PreparedMultiAid {run:Arc<ManagedRun>,query:Arc<BatchQuery>}
impl fmt::Debug for PreparedMultiAid{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("PreparedMultiAid(<redacted>)")}}
pub(in super::super) struct AccountMultiAid {query:Arc<BatchQuery>,observation:BatchObservation}
impl fmt::Debug for AccountMultiAid{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("AccountMultiAid(<redacted>)")}}
impl AccountMultiAid{
    pub(in super::super) fn count(&self)->Result<usize,&'static str>{self.observation.count_for(&self.query).map_err(multi_error)}
    #[cfg(test)]pub(in super::super) fn uid(&self,index:usize)->Option<&[u8]>{self.observation.uid_for(&self.query,index)}
}
impl AccountManager{
    pub(in super::super) fn prepare_multi_aid(&self,line:&str,revision:u64,inputs:&[&[u8]],consent:bool)->Result<PreparedMultiAid,&'static str>{
        let started=Instant::now();if !consent{return Err("app_account_multi_aid_consent_required");}self.check_revision(line,revision)?;
        let slot=self.slot(line)?;let run=lock(&slot.run).clone().ok_or(SCOPE)?;if run.line_id!=line||run.revision!=revision{return Err(SCOPE);}
        run.configuration_current()?;let query=run.backend.reserve_multi_aid(started,&AliasAccount::original(&run),run.im_gate.clone(),inputs)?;Ok(PreparedMultiAid{run,query})
    }
    fn require_multi(&self,p:&PreparedMultiAid)->Result<(),&'static str>{
        if Instant::now()>=p.query.deadline(){return Err(TIMEOUT);}
        let slot=self.slot(&p.run.line_id)?;if !lock(&slot.run).as_ref().is_some_and(|r|Arc::ptr_eq(r,&p.run)){return Err(SCOPE);}
        p.query.require_current().map_err(multi_error)
    }
    pub(in super::super) async fn finish_multi_aid(&self,p:PreparedMultiAid)->Result<AccountMultiAid,&'static str>{
        let mut interest=BatchInterest::new(p.query.clone());self.require_multi(&p)?;
        let ctrl=tokio::select!{biased;_=p.query.retired()=>return Err(SCOPE),v=tokio::time::timeout_at(p.query.deadline().into(),p.run.controller.lock())=>v.map_err(|_|TIMEOUT)?};
        self.require_multi(&p)?;if ctrl.phase()!=Phase::Hosted||ctrl.resource_owner().as_ref()!=Some(p.query.owner()){return Err(SCOPE);}drop(ctrl);
        let observation=p.run.backend.read_multi_aid(p.query.clone()).await?;self.require_multi(&p)?;observation.count_for(&p.query).map_err(multi_error)?;interest.disarm();Ok(AccountMultiAid{query:p.query,observation})
    }
}
#[cfg(test)]impl PreparedMultiAid{
    pub(in super::super) fn hold(&self,point:super::super::router_runtime::tests::client_read_io::ClientReadTestPoint)->Arc<super::super::router_runtime::tests::client_read_io::ClientReadIoTest>{let t=super::super::router_runtime::tests::client_read_io::ClientReadIoTest::original(point);self.query.set_test(t.clone());t}
}
