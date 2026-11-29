//! Purpose-private negative mutation from the original online MessageReceiver.
//! A positive result means this registered receiver handled the notice, not
//! that a row was removed or that any READ/WRITE is authorized.
use super::{arc_session::RelationIdentity, batch_scheduler::{AliasOrigin, IncomingBatchRequest},
    native_receiver::{NativeReceiverBinding, ReceiverObject, ReceiverTransport}, native_rpc_budget::NativeRpcReservation,
    rpc_envelope::RpcRequest, rpc_pending::RpcConnectionScope, rpc_stream::{CodecError, Reader, RpcProperty}, session::AttemptOwner};
use std::{fmt, sync::Arc, time::{Duration, Instant}};

pub(super) const KIND: &[u8] = b"User.RelationPreempt";
pub(super) struct PreemptBinding {
    origin: Arc<AliasOrigin>, native: NativeReceiverBinding, identity: Arc<RelationIdentity>, timeout: Duration,
    _charge: Arc<NativeRpcReservation>,
}
impl fmt::Debug for PreemptBinding { fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result { f.write_str("PreemptBinding(<redacted>)") } }
impl PreemptBinding {
    /// Only ArcProtocol supplies the original native binding and matched login.
    pub(super) fn authenticated(origin: Arc<AliasOrigin>, native: NativeReceiverBinding, identity: Arc<RelationIdentity>, timeout: Duration) -> Result<Arc<Self>,CodecError> {
        if timeout.is_zero() || timeout>Duration::from_secs(30) || !origin.matches(origin.owner(),origin.scope())
            || !native.matches(origin.owner(),origin.scope()) || !identity.matches(origin.owner(),origin.scope()) || !origin.account_current() { return Err(CodecError::InvalidField); }
        let charge=origin.scope().reserve_native_rpc(std::mem::size_of::<Self>()+128)?;
        Ok(Arc::new(Self{origin,native,identity,timeout,_charge:charge}))
    }
    fn current(&self)->bool {
        self.origin.matches(self.origin.owner(),self.origin.scope()) && self.native.matches(self.origin.owner(),self.origin.scope())
            && self.identity.matches(self.origin.owner(),self.origin.scope()) && self.origin.account_current()
    }
    pub(super) fn direct(self:&Arc<Self>,owner:&AttemptOwner,scope:&RpcConnectionScope,request:&RpcRequest<'_>)->Result<Option<Arc<PreemptReceipt>>,CodecError> {
        if !self.native.matches(owner,scope) { return Err(CodecError::InvalidField); }
        self.consume(request.method,&request.metadata,request.arguments,ReceiverTransport::Direct)
    }
    pub(super) fn batch(self:&Arc<Self>,incoming:&IncomingBatchRequest)->Result<Option<Arc<PreemptReceipt>>,CodecError> {
        if !incoming.ticket().matches(self.origin.owner(),self.origin.scope()) { return Err(CodecError::InvalidField); }
        let request=incoming.request();self.consume(request.method,&request.metadata,request.arguments,ReceiverTransport::Batch)
    }
    fn consume(self:&Arc<Self>,method:&[u8],metadata:&[RpcProperty<'_>],args:&[u8],transport:ReceiverTransport)->Result<Option<Arc<PreemptReceipt>>,CodecError> {
        if method!=super::rpc_incoming::ONLINE_MESSAGE_METHOD.as_bytes() { return Ok(None); }
        let mut reader=Reader::versioned(args)?;
        if reader.bytes()?!=KIND { return Ok(None); }
        let started=Instant::now();let deadline=started.checked_add(self.timeout).ok_or(CodecError::InvalidField)?;
        self.native.policy().validate(ReceiverObject::Message,metadata,transport)?;
        // Absent token is permitted by the native local MessageReceiver. A
        // supplied one must still be this login's, never a phone or old token.
        if metadata.iter().find(|p|p.key==b"token").is_some_and(|p|Some(p.value)!=self.identity.token_for(self.origin.owner(),self.origin.scope())) { return Err(CodecError::InvalidField); }
        if !self.current() { return Err(CodecError::InvalidField); }
        let count=reader.count(8)?;
        let scratch=self.origin.scope().reserve_native_rpc(count*std::mem::size_of::<RpcProperty<'_>>()+64)?;
        // Rewind only the bounded borrowed reader, not any operation or ID.
        let value=super::rpc_incoming::decode_online_message(args)?;
        let find=|key:&[u8]|value.properties.iter().find(|p|p.key==key).map(|p|p.value).filter(|v|!v.is_empty());
        let pair=find(b"RelationType").zip(find(b"RelationId"));
        // Fixed memory mutation and its small semantic reply remain charged
        // through retained batch results and the last actual transport packet.
        let charge=self.origin.scope().reserve_native_rpc(std::mem::size_of::<PreemptReceipt>()+512)?;
        if !self.current() || Instant::now()>=deadline { return Err(CodecError::InvalidField); }
        if let Some((kind,id))=pair { self.origin.preempt(kind,id); }
        drop(value);drop(scratch);
        Ok(Some(Arc::new(PreemptReceipt{binding:self.clone(),deadline,_charge:charge})))
    }
}
pub(super) struct PreemptReceipt { binding: Arc<PreemptBinding>, deadline: Instant, _charge: Arc<NativeRpcReservation> }
impl fmt::Debug for PreemptReceipt { fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result { f.write_str("PreemptReceipt(<redacted>)") } }
impl PreemptReceipt {
    pub(super) fn current(&self,scope:&RpcConnectionScope,now:Instant)->bool {
        now<self.deadline && self.binding.origin.scope().matches(scope) && self._charge.belongs_to(scope) && self.binding.current() && Instant::now()<self.deadline
    }
    pub(super) fn scope(&self)->&RpcConnectionScope { self.binding.origin.scope() }
}
/// Immutable packet-specific copies; no retained property/body/alias strings.
pub(super) struct PreemptPackets { entries: Vec<Arc<PreemptReceipt>>, _charge: Arc<NativeRpcReservation> }
impl PreemptPackets {
    pub(super) fn capture<'a>(scope:&RpcConnectionScope,receipts:impl ExactSizeIterator<Item=&'a Arc<PreemptReceipt>>)->Result<Arc<Self>,CodecError> {
        let count=receipts.len();if count==0||count>super::rpc_stream::MAX_MAP_ENTRIES {return Err(CodecError::InvalidField);}
        let charge=scope.reserve_native_rpc(std::mem::size_of::<Self>()+count*std::mem::size_of::<Arc<PreemptReceipt>>()+64)?;
        let mut entries=Vec::with_capacity(count);
        for receipt in receipts { if !receipt.current(scope,Instant::now()){return Err(CodecError::InvalidField);}entries.push(receipt.clone()); }
        Ok(Arc::new(Self{entries,_charge:charge}))
    }
    pub(super) fn current(&self,now:Instant)->bool { self.entries.iter().all(|r|r.current(r.scope(),now)) }
}
