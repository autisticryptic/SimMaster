//! Independently authorized mixed CREATE on one original preparation. The
//! wire owner keeps only immutable DATA and liveness witnesses, never an
//! account/intent RAII guard which could reacquire SQLite during a poll.
use super::*;
use super::super::super::{group_create::{CreateInput,MixedCreateWire},relation_journal::RelationWait};
const CONSENT:&str="app_account_group_mixed_write_consent_required";
const WRITE_ABSENT:&str="app_account_group_mixed_write_not_installed";
const UNKNOWN:&str="app_account_relation_uncertain";

pub(in super::super::super) struct MixedWriteApproval {draft:Arc<CreateInput>,scope:RpcConnectionScope}
impl MixedWriteApproval {
    pub(in super::super::super) fn matches(&self,draft:&Arc<CreateInput>,scope:&RpcConnectionScope)->bool{
        Arc::ptr_eq(&self.draft,draft)&&draft.preparation_only()&&draft.belongs_to(scope)&&self.scope.matches(scope)&&scope.is_open()&&!scope.session_revoked()
    }
}

pub(in super::super::super) struct MixedGroupWrite {
    approval:MixedWriteApproval,wire:MixedCreateWire,identity:Arc<RelationIdentity>,source:Arc<OwnerOnlySource>,
    alias:Arc<AliasAction>,aliases:AliasObservation,query:Arc<BatchQuery>,resolution:BatchObservation,
    read_after:bool,
    #[cfg(test)] before_wire:Option<Arc<MixedWireTest>>,
    #[cfg(test)] prefix:Option<Arc<super::super::super::router_runtime::tests::client_read_io::ClientReadIoTest>>,
}
impl MixedGroupWrite {
    pub(in super::super::super) fn live(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,draft:&Arc<CreateInput>)->bool{
        self.approval.matches(draft,scope)&&self.wire.belongs_to(scope)&&self.alias.matches(owner,scope)
            &&self.query.shares_alias_source(&self.alias)&&self.aliases.current()&&self.resolution.current_for_write(&self.query)
            &&self.source.first_for_mixed(owner,scope,&self.identity).is_some()
    }
    pub(in super::super::super) fn identity(&self)->&Arc<RelationIdentity>{&self.identity}
    pub(in super::super::super) fn arguments(&self)->&[u8]{self.wire.bytes()}
    pub(in super::super::super) fn read_after(&self)->bool{self.read_after}
    pub(in super::super::super) fn matches_uri(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,uri:Option<&[u8]>)->bool{
        self.source.current_uri(owner,scope,uri)
    }
    #[cfg(test)]pub(in super::super::super) fn before_wire(&self)->Option<Arc<MixedWireTest>>{self.before_wire.clone()}
    #[cfg(test)]pub(in super::super::super) fn prefix(&self)->Option<Arc<super::super::super::router_runtime::tests::client_read_io::ClientReadIoTest>>{self.prefix.clone()}
}

#[must_use]
pub(in super::super::super) struct PreparedMixedWrite{preparation:PreparedMixedGroup,mixed:MixedGroupWrite}
impl fmt::Debug for PreparedMixedWrite{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("PreparedMixedWrite(<redacted>)")}}
impl AccountManager {
    /// Installation permits selecting this mode, never submitting it. The
    /// current internal caller must consent separately after materialization.
    pub(in super::super::super) fn approve_mixed_group(&self,material:MaterializedMixedGroup,write_consent:bool,properties_read_consent:bool)->Result<PreparedMixedWrite,&'static str>{
        if !write_consent{return Err(CONSENT);}
        let p=&material.evidence.preparation;
        if !p.run.backend.group_mixed_write_enabled(){return Err(WRITE_ABSENT);}
        material.require_current(self)?;
        let scope=p.alias.scope();
        let draft=p.message.mixed_read_draft().ok_or(SCOPE)?;
        if properties_read_consent&&(!draft.read_properties||!p.run.backend.group_creation_properties_enabled()){return Err(CONSENT);}
        let approval=MixedWriteApproval{draft:draft.clone(),scope:scope.clone()};
        let wire=material.members.canonical_for_mixed_write(&approval,&scope).map_err(|e|if e==CodecError::TooLarge{CAPACITY}else{SCOPE})?;
        let MaterializedMixedGroup{evidence:MixedGroupEvidence{preparation,aliases,resolution},identity,source,..}=material;
        let mixed=MixedGroupWrite{approval,wire,identity,source,alias:preparation.alias.clone(),aliases,query:preparation.query.clone(),resolution,read_after:properties_read_consent,
            #[cfg(test)]before_wire:None,#[cfg(test)]prefix:None};
        Ok(PreparedMixedWrite{preparation,mixed})
    }

    pub(in super::super::super) async fn submit_mixed_group(&self,prepared:PreparedMixedWrite)->Result<GroupCreateView,&'static str>{
        let PreparedMixedWrite{preparation:p,mixed}=prepared;
        p.require_current(self)?;
        let owner=p.alias.owner().clone();let scope=p.alias.scope();let read_after=mixed.read_after();
        let controller=p.while_live(p.run.controller.lock()).await?;
        p.require_current(self)?;
        if controller.phase()!=Phase::Hosted||controller.resource_owner().as_ref()!=Some(&owner){return Err(SCOPE);}
        drop(controller);
        let commands=p.run.backend.mixed_write_commands(&owner,&scope)?;
        let binding=p.while_live(commands.original_im_binding(&owner,&scope)).await?.map_err(|_|SCOPE)?;
        p.require_current(self)?;
        let run=p.run.clone();
        let result={
            let action=p.intent.bind_mixed(binding,mixed)?;
            let _wait=RelationWait::original(action.clone());
            let permit=action.permit_mixed()?;
            let intent_gate=p.intent.gate();
            let send=Box::pin(commands.update_relations(&owner,&scope,permit));
            tokio::select!{biased;
                _=scope.session_ended()=>return Err(UNKNOWN),
                _=run.im_gate.retired()=>return Err(UNKNOWN),
                _=intent_gate.retired()=>return Err(UNKNOWN),
                outcome=tokio::time::timeout_at(p.deadline.into(),send)=>outcome.map_err(|_|TIMEOUT)?.map_err(|_|UNKNOWN)?,
            }
        };
        drop(p); // retire preparation/evidence, not the committed READ brand
        Ok(Self::committed_group_view(run,owner,scope,read_after,result).await)
    }
}

#[cfg(test)]
pub(in super::super::super) struct MixedWireTest{once:AtomicBool,entered:tokio::sync::Semaphore,resume:tokio::sync::Semaphore}
#[cfg(test)]
impl MixedWireTest {
    pub(in super::super::super) async fn pause(&self){
        if !self.once.swap(true,Ordering::SeqCst){self.entered.add_permits(1);self.resume.acquire().await.unwrap().forget();}
    }
    pub(in super::super::super) async fn entered(&self){self.entered.acquire().await.unwrap().forget();}
    pub(in super::super::super) fn release(&self){self.resume.add_permits(1);}
}
#[cfg(test)]
impl PreparedMixedWrite {
    pub(in super::super::super) fn hold_before_wire(&mut self)->Arc<MixedWireTest>{
        let test=Arc::new(MixedWireTest{once:AtomicBool::new(false),entered:tokio::sync::Semaphore::new(0),resume:tokio::sync::Semaphore::new(0)});
        assert!(self.mixed.before_wire.replace(test.clone()).is_none());test
    }
    pub(in super::super::super) fn hold_after_byte(&mut self)->Arc<super::super::super::router_runtime::tests::client_read_io::ClientReadIoTest>{
        use super::super::super::router_runtime::tests::client_read_io::{ClientReadIoTest,ClientReadTestPoint};
        let test=ClientReadIoTest::original(ClientReadTestPoint::Prefix(1));assert!(self.mixed.prefix.replace(test.clone()).is_none());test
    }
}
