//! Only the original bound alias login can arm this local receiver.
use super::*;
use super::super::{batch_scheduler::AliasOrigin, ue_preempt::PreemptBinding};
use std::{sync::Arc,time::Duration};
#[derive(Default)]
pub(super) struct PreemptState { pending: Option<(Arc<AliasOrigin>,Duration)>, binding: Option<Arc<PreemptBinding>>,
    #[cfg(test)] reply_gate: Option<Arc<super::super::router_runtime::tests::auxiliary_io::AuxiliaryIoTest>>,
}
impl PreemptState { pub(super) fn clear(&mut self) { self.pending=None;self.binding=None; } }
impl ArcProtocol {
    #[cfg(test)]
    pub(in super::super) fn test_preempt_reply_gate(&mut self,gate:Arc<super::super::router_runtime::tests::auxiliary_io::AuxiliaryIoTest>){
        assert!(self.preempt.reply_gate.replace(gate).is_none());
    }
    pub(in super::super) fn prepare_preempt_login(&mut self,origin:Arc<AliasOrigin>,timeout:Duration,inputs:ArcLoginInputs<'_>,routing:&[RpcProperty<'_>])->Result<OwnedCallPackets,ProtocolError> {
        if !self.rpc.can_arm_native_receivers() || self.native_receivers.is_none() || self.preempt.pending.is_some() || self.preempt.binding.is_some()
            || timeout.is_zero() || timeout>Duration::from_secs(30) || !origin.matches(self.rpc.owner(),&self.rpc.connection_scope()) { return Err(CodecError::InvalidField.into()); }
        let packet=self.prepare_alias_bound_login(&origin,inputs,routing)?;
        self.preempt.pending=Some((origin,timeout));Ok(packet)
    }
    pub(super) fn activate_preempt(&mut self)->Result<(),ProtocolError> {
        let Some((origin,timeout))=self.preempt.pending.take() else{return Ok(());};
        let setup=self.native_setup().ok_or(CodecError::InvalidField)?;
        let native=super::super::native_receiver::NativeReceiverBinding::original(self.rpc.owner().clone(),self.rpc.connection_scope(),setup.policy.clone())?;
        self.preempt.binding=Some(PreemptBinding::authenticated(origin,native,self.rpc.relation_identity()?,timeout)?);Ok(())
    }
    pub(in super::super) fn captured_preempt(&self)->Option<Arc<PreemptBinding>> {
        if !self.rpc.native_receiver_scope(){return None;}self.preempt.binding.clone()
    }
    pub(super) fn direct_preempt(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,request:&super::super::rpc_envelope::RpcRequest<'_>,magic:&[u8])->Result<Option<OwnedCallPackets>,ProtocolError> {
        let Some(binding)=&self.preempt.binding else{return Ok(None);};
        let Some(receipt)=binding.direct(owner,scope,request)? else{return Ok(None);};
        let guard=super::super::group_event_packets::GroupEventPackets::with_preempt(scope,None,std::iter::once(&receipt))?.ok_or(CodecError::InvalidField)?;
        let reply=super::super::group_event_packets::direct_reply(request.call_id,true)?;
        let mut packets=encode_call_packets(CallKind::Reply,reply.expose_to_transport(),TLS_FRAGMENT_THRESHOLD)?;
        for packet in &mut packets{packet.retain_group_event_packet(guard.clone());}
        self.direct_last_id=request.call_id;self.record_direct(request.call_id,magic.to_vec());
        // Fixture gate arms only after the actual semantic preempt reply exists,
        // never on an earlier transport ACK needed to receive the notification.
        #[cfg(test)] if let Some(gate)=self.preempt.reply_gate.take(){gate.arm();}
        Ok(Some(OwnedCallPackets::uncharged(request.call_id,packets)))
    }
}
