//! Explicit private multi-AID READ on the actual original Common attempt.
//! No reconnect, auxiliary socket, public input, or group creation permit.
use super::*;
use super::super::{account_runtime::AliasAccount,im_inbox::ImReceiptGate,ue_batch_query::BatchQuery,ue_batch_read::BatchObservation,user_entry_rpc::UserEntryError as E};
pub(in super::super) fn multi_error(e:E)->&'static str{match e{E::Timeout=>"app_account_multi_aid_timeout",E::Capacity=>"app_account_multi_aid_capacity",E::Realm=>"app_account_multi_aid_realm_mismatch",E::Rejected=>"app_account_multi_aid_rejected",E::Protocol|E::Ambiguous=>"app_account_multi_aid_reply_invalid",E::Configuration=>"app_account_multi_aid_input_invalid",_=>"app_account_multi_aid_scope_invalid"}}
impl NativeHostingBackend{
    pub(in super::super) fn reserve_multi_aid(&self,started:Instant,source:&AliasAccount,gate:Arc<ImReceiptGate>,inputs:&[&[u8]])->Result<Arc<BatchQuery>,&'static str>{
        let account=self.bound_account().ok_or("app_account_multi_aid_not_installed")?;if !account.same(source){return Err(multi_error(E::Scope));}
        let attempt=lock(&self.state).slot.clone().ok_or(multi_error(E::Scope))?;
        {let state=lock(&attempt.state);if !state.configured||state.retired||state.unregister_started||state.logout_started{return Err(multi_error(E::Scope));}}
        let common=self.profile.common.as_ref().ok_or(multi_error(E::Configuration))?;
        let target=attempt.user_entries.client_target().map_err(|_|multi_error(E::Scope))?.ok_or("app_account_multi_aid_not_installed")?;
        let deadline=started.checked_add(self.user_entry_timeout()).ok_or(multi_error(E::Timeout))?;
        BatchQuery::from_account(&attempt.owner,&attempt.scope,&common.router,target,attempt.user_entries.clone(),gate,inputs,deadline,account.clone()).map_err(multi_error)
    }
    pub(in super::super) async fn read_multi_aid(&self,query:Arc<BatchQuery>)->Result<BatchObservation,&'static str>{
        query.require_current().map_err(multi_error)?;let attempt=self.original(query.owner()).map_err(|_|multi_error(E::Scope))?;
        {let state=lock(&attempt.state);if !state.configured||state.retired||state.unregister_started||state.logout_started||!attempt.scope.matches(&query.scope()){return Err(multi_error(E::Scope));}}
        let c=attempt.commands(query.owner(),&query.scope()).map_err(|_|multi_error(E::Scope))?;let routing=borrowed(&self.profile.poll_routing);
        let result=c.multi_aid(query.clone(),&routing).await.map_err(multi_error)?;
        if !self.original(query.owner()).is_ok_and(|p|Arc::ptr_eq(&p,&attempt)){return Err(multi_error(E::Scope));}result.count_for(&query).map_err(multi_error)?;Ok(result)
    }
}
