//! Before-await, purpose-private mixed group preparation. Neither the durable
//! reservation nor successful READs can create a RelationPermit or a GroupID.
use super::*;
use super::super::{
    group_create::MixedGroupInput,native_rpc_budget::NativeRpcReservation,
    relation_journal::{IntentAdmission,RelationIntent,RelationMessage},
    runtime_backend::multi_error,ue_alias_action::{AliasAction,AliasObservation},
    ue_batch_query::BatchQuery,ue_batch_read::BatchObservation,user_entry_data::{AidKind,RecipientUri},
};
use std::future::Future;

const SCOPE:&str="app_account_group_mixed_scope_invalid";
const ABSENT:&str="app_account_group_mixed_not_installed";
const TIMEOUT:&str="app_account_group_mixed_timeout";
const INVALID:&str="app_account_group_mixed_invalid";
const CAPACITY:&str="app_account_relation_capacity";

pub(in super::super) struct PreparedMixedGroup{
    run:Arc<ManagedRun>,message:Arc<RelationMessage>,intent:Arc<RelationIntent>,alias:Arc<AliasAction>,
    query:Arc<BatchQuery>,deadline:Instant,_charge:Arc<NativeRpcReservation>,
}
impl fmt::Debug for PreparedMixedGroup{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("PreparedMixedGroup(<redacted>)")}}
impl PreparedMixedGroup{
    fn require_current(&self,manager:&AccountManager)->Result<(),&'static str>{
        if Instant::now()>=self.deadline{return Err(TIMEOUT);}
        let slot=manager.slot(&self.run.line_id)?;
        if !lock(&slot.run).as_ref().is_some_and(|r|Arc::ptr_eq(r,&self.run))||!self.query.shares_alias_source(&self.alias){return Err(SCOPE);}
        self.query.require_current().map_err(multi_error)?;
        self.intent.require_read_preparation(self.alias.owner(),&self.alias.scope(),&self.message)?;
        if Instant::now()>=self.deadline{return Err(TIMEOUT);}
        if self.query.shares_alias_source(&self.alias){Ok(())}else{Err(SCOPE)}
    }
    fn retire(&self){self.alias.cancel();self.query.cancel();self.intent.cancel();}
    async fn while_live<T>(&self,work:impl Future<Output=T>)->Result<T,&'static str>{
        let intent_gate=self.intent.gate();
        tokio::select!{biased;
            _=intent_gate.retired()=>Err(SCOPE),
            _=self.alias.retired()=>Err(SCOPE),
            _=self.query.retired()=>Err(SCOPE),
            result=tokio::time::timeout_at(self.deadline.into(),work)=>result.map_err(|_|TIMEOUT),
        }
    }
}
impl Drop for PreparedMixedGroup{fn drop(&mut self){self.retire();}}

/// One still-current pair of observations, tied to the same in-process draft
/// and its original unbound SQL row. Never reconstructed from history.
#[must_use]
pub(in super::super) struct MixedGroupEvidence{
    preparation:PreparedMixedGroup,aliases:AliasObservation,resolution:BatchObservation,
}
impl fmt::Debug for MixedGroupEvidence{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("MixedGroupEvidence(<redacted>)")}}
impl MixedGroupEvidence{
    pub(in super::super) fn require_current(&self,manager:&AccountManager)->Result<(),&'static str>{
        let result=(||{
            let p=&self.preparation;
            p.require_current(manager)?;
            self.aliases.count_for(&p.alias).ok_or(SCOPE)?;
            self.resolution.count_for(&p.query).map_err(multi_error)?;
            p.require_current(manager)?;
            if self.aliases.current()&&self.resolution.matches(p.alias.owner(),&p.alias.scope()){Ok(())}else{Err(SCOPE)}
        })();
        if result.is_err(){self.preparation.retire();}
        result
    }
    #[cfg(test)]
    pub(in super::super) fn fixture_sample(&self,manager:&AccountManager,index:usize)->Option<(usize,usize,&[u8])>{
        self.require_current(manager).ok()?;
        let p=&self.preparation;
        Some((self.aliases.count_for(&p.alias)?,self.resolution.count_for(&p.query).ok()?,self.resolution.uid_for(&p.query,index)?))
    }
}

impl AccountManager{
    /// Explicit preparation consent reserves the shared relation slot. Separate
    /// consent admits the two READs. Neither is consent to send a WRITE.
    pub(in super::super) fn prepare_mixed_group(&self,line:&str,revision:u64,input:MixedGroupInput<'_>,prepare_consent:bool,read_consent:bool)->Result<PreparedMixedGroup,&'static str>{
        let started=Instant::now();
        if !prepare_consent||!read_consent{return Err("app_account_group_mixed_consent_required");}
        self.check_revision(line,revision)?;
        let slot=self.slot(line)?;
        let run=lock(&slot.run).clone().ok_or(SCOPE)?;
        if run.line_id!=line||run.revision!=revision{return Err(SCOPE);}
        if !run.backend.group_creation_enabled()||!run.backend.session_alias_installed(){return Err(ABSENT);}
        run.configuration_current()?;
        let configuration=run.relation_configuration.as_ref().cloned().ok_or(ABSENT)?;
        let account=AliasAccount::original(&run);
        let alias=run.backend.reserve_account_alias(started,&account,run.im_gate.clone())?;
        let owner=alias.owner();
        let scope=alias.scope();
        let realm=scope.realm_slot().current(owner,&scope,&run.im_gate).ok_or(SCOPE)?;
        if !alias.realm_is(&realm){return Err(SCOPE);}
        let message=Arc::new(run.backend.capture_mixed_preparation(owner,&scope,input)?);
        let charge=scope.reserve_native_rpc(std::mem::size_of::<MixedGroupEvidence>()+256).map_err(|_|CAPACITY)?;
        let query={
            let _scratch=scope.reserve_native_rpc(input.members.len()*std::mem::size_of::<&[u8]>()+64).map_err(|_|CAPACITY)?;
            let mut remote=Vec::with_capacity(input.members.len());
            for member in input.members{
                let uri=RecipientUri::parse(member.label).map_err(|_|INVALID)?;
                if uri.authority().is_some_and(|value|!realm.same_value(value)){return Err(INVALID);}
                if uri.kind()!=AidKind::Uid{remote.push(member.label);}
            }
            run.backend.reserve_multi_aid(started,&account,run.im_gate.clone(),&remote)?
        };
        if !query.shares_alias_source(&alias){return Err(SCOPE);}
        let deadline=alias.deadline().min(query.deadline());
        if Instant::now()>=deadline{return Err(TIMEOUT);}
        let admission=RelationIntent::capture(run.database.clone(),run.run_token.clone(),owner.clone(),scope,message.clone(),configuration,run.im_gate.clone(),deadline)?;
        let IntentAdmission::Fresh(intent)=admission else{return Err(SCOPE);};
        let p=PreparedMixedGroup{run,message,intent,alias,query,deadline,_charge:charge};
        p.require_current(self)?;
        Ok(p)
    }

    pub(in super::super) async fn finish_mixed_group(&self,p:PreparedMixedGroup)->Result<MixedGroupEvidence,&'static str>{
        p.require_current(self)?;
        let controller=p.while_live(p.run.controller.lock()).await?;
        p.require_current(self)?;
        if controller.phase()!=Phase::Hosted||controller.resource_owner().as_ref()!=Some(p.alias.owner()){return Err(SCOPE);}
        drop(controller);
        let aliases=p.while_live(Box::pin(p.run.backend.read_account_alias(p.alias.clone()))).await??;
        p.require_current(self)?;
        aliases.count_for(&p.alias).ok_or(SCOPE)?;
        let resolution=p.while_live(Box::pin(p.run.backend.read_multi_aid(p.query.clone()))).await??;
        let evidence=MixedGroupEvidence{preparation:p,aliases,resolution};
        evidence.require_current(self)?;
        Ok(evidence)
    }
}
