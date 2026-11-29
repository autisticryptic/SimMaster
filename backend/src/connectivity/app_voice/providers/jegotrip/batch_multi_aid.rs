//! Original scheduler custody for one multi-AID set. No synthetic RPC IDs.
use super::*;
use super::super::ue_batch_read::BatchRead;
impl ScheduledBatch{
    pub(in super::super) fn multi_holder(&self)->Option<Arc<BatchRead>>{self.bucket.requests.values().find_map(|r|r.multi.clone())}
    pub(in super::super) fn multi_sequence(&self)->Option<i32>{self.multi_holder().map(|r|r.sequence())}
}
impl BatchScheduler{
    pub(in super::super) fn queue_multi_aid(&mut self,read:Arc<BatchRead>)->Result<(),BatchError>{
        self.require_open()?;self.expire_multi_aid();
        if !read.query().matches(&self.owner,&self.connection)||read.require_current().is_err(){return Err(BatchError::Scope);}
        let seq=read.sequence();if seq<=self.last_client_sequence{return Err(BatchError::Epoch);}
        if self.prepared.is_some()||self.multi_read.is_some(){return Err(BatchError::Backpressure);}
        let size=RequestData::measure(&read.nested())?;let(count,_,bytes)=self.totals();
        if count>=MAX_MAP_ENTRIES||self.pending_client.len()>=MAX_MAP_ENTRIES||bytes.checked_add(size).is_none_or(|n|n>MAX_RETAINED_BYTES){return Err(BatchError::Backpressure);}
        let data=RequestData{method:vec![],arguments:vec![],metadata:vec![],bytes:size,client:None,alias:None,multi:Some(read.clone())};
        self.last_client_sequence=seq;self.pending_client.insert(seq);self.client_reads.insert(seq);self.working.requests.insert(seq,Arc::new(data));self.multi_read=Some(read);Ok(())
    }
    pub(in super::super) fn expire_multi_aid(&mut self){
        if let Some(read)=&self.multi_read{if read.pending()&&read.require_current().is_err(){read.cancel();}}
        if self.multi_read.as_ref().is_some_and(|r|!r.pending()){
            let read=self.multi_read.take().expect("original multi read");self.retire_client_read(read.sequence());
        }
    }
    pub(in super::super) fn finish_multi_group(&mut self,valid:bool){
        if let Some(read)=&self.multi_read{read.finish_group(valid);}self.expire_multi_aid();
    }
}
