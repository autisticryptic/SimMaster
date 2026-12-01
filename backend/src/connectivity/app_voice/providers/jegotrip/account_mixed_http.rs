//! One admin-owned submission, using the original mixed preparation and journal.
use super::*;
const WRITE_ABSENT:&str="app_account_group_mixed_write_not_installed";

/// Metadata allocation only; it is never an intent or a WRITE capability.
pub(crate) struct MixedHttpScratch(pub(super) Arc<NativeRpcReservation>);
pub(crate) struct PreparedAdminMixedGroup {
    prepared:PreparedMixedGroup, admin:Arc<AdminSessionCheck>, read_after:bool,
}

impl AccountManager {
    pub(crate) fn reserve_admin_mixed_scratch(&self,line:&str,revision:u64,bytes:usize,admin:&AdminSessionCheck)->Result<MixedHttpScratch,&'static str>{
        if !admin.current(&self.database){return Err(ADMIN_REQUIRED);}
        self.check_revision(line,revision)?;
        let slot=self.slot(line)?;let run=lock(&slot.run).clone().ok_or(SCOPE)?;
        if run.revision!=revision||!run.accepting.load(Ordering::SeqCst)||run.stopping.load(Ordering::SeqCst)||run.finalized.load(Ordering::SeqCst)||!run.im_gate.live(){return Err(SCOPE);}
        if !run.backend.group_mixed_write_enabled(){return Err(WRITE_ABSENT);}
        run.configuration_current()?;
        let (scope,budget)=run.backend.reserve_creation_scratch(bytes)?;
        let configuration=run.relation_configuration.as_ref().ok_or(WRITE_ABSENT)?;
        run.database.with_conn(|c|{
            if !admin.current_in(c){return Err(ADMIN_REQUIRED);}
            if !super::super::super::group_create_store::admin_mixed_installed(c)?{return Err(WRITE_ABSENT);}
            configuration.require_current(c,line,revision,&scope)
        })?;
        Ok(MixedHttpScratch(budget))
    }

    pub(crate) fn prepare_admin_mixed_group(&self,line:&str,revision:u64,input:MixedGroupInput<'_>,confirm:bool,read_consent:bool,write_consent:bool,
        admin:Arc<AdminSessionCheck>,scratch:&MixedHttpScratch)->Result<PreparedAdminMixedGroup,&'static str>{
        if !write_consent{return Err("app_account_group_mixed_write_consent_required");}
        let read_after=input.read_properties;
        let prepared=self.prepare_mixed_group_with_admin(line,revision,input,confirm,read_consent,Some((admin.clone(),scratch)))?;
        Ok(PreparedAdminMixedGroup{prepared,admin,read_after})
    }

    async fn approve_admin_preparation(&self,prepared:PreparedMixedGroup,read_after:bool)->Result<super::write::PreparedMixedWrite,&'static str>{
        let evidence=Box::pin(self.finish_mixed_group(prepared)).await?;
        let material=Box::pin(self.materialize_mixed_group(evidence)).await?;
        self.approve_mixed_group(material,true,read_after)
    }

    #[cfg(test)]
    pub(in super::super::super) async fn approve_admin_mixed_for_test(&self,request:PreparedAdminMixedGroup)->Result<super::write::PreparedMixedWrite,&'static str>{
        self.approve_admin_preparation(request.prepared,request.read_after).await
    }

    pub(crate) async fn finish_admin_mixed_group(&self,request:PreparedAdminMixedGroup)->Result<GroupCreateView,&'static str>{
        let PreparedAdminMixedGroup{prepared,admin,read_after}=request;
        let result=async{
            let approved=Box::pin(self.approve_admin_preparation(prepared,read_after)).await?;
            Box::pin(self.submit_mixed_group(approved)).await
        }.await;
        // No revoked-session disclosure; the actor persists an exact result
        // independently if that session had already sent bytes.
        if !admin.current(&self.database){return Err(ADMIN_REQUIRED);}
        result
    }
}
