//! Private batch operation on the same original Client transport and tracker.
use super::*;
use super::super::{ue_batch_query::BatchQuery,ue_batch_read::BatchWait,user_entry_rpc::UserEntryError as E};
use std::{sync::Arc,time::Instant};
impl OfflineBackend{
    pub(in super::super) fn begin_multi_aid(&mut self,query:Arc<BatchQuery>,deadline:Instant)->Result<BatchWait,E>{
        query.require_current()?;
        if self.phase()!=ArcPhase::Authenticated||self.scheduler.is_none(){return Err(E::Scope);}
        let (auth,charge)=self.protocol.capture_multi_aid_auth(&query)?;
        self.tracker.queue_multi_aid(self.scheduler.as_mut().ok_or(E::Scope)?,query,auth,charge,deadline)
    }
}
