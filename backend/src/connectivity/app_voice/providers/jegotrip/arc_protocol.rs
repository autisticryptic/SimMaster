//! Composes owned ARC RPC sessions with recovered call-packet framing.
//!
//! This is an offline protocol engine for a future Linux backend, NOT a
//! HostingBackend/provider. The caller must supply verified routing/config and
//! TLS plaintext packet boundaries. Socket, bootstrap routes, trust/handshake,
//! configured incoming-message dispatch are offline only, not wire readiness.
use super::{
    batch_scheduler::{BatchError, BatchScheduler, ScheduledBatch},
    call_binding::{CallIncomingBinding,CallDispatcher},
    call_delivery::{IncomingCallDelivery,CallReplyTicket,CallReplySource},
    call_control::CallControlTicket,
    rpc_calls::{CallNoticeKind,NativeCallId,CallOperation,encode_notice_result},
    arc_session::{ArcLoginInputs, ArcPhase, ArcReply, ArcRpcSession},
    rpc_batch::BatchPayload,
    rpc_envelope::{decode_request, encode_reply},
    rpc_incoming::{IncomingBinding, IncomingDispatcher, encode_online_message_result},
    rpc_pending::{HostingRpcTracker, RpcConnectionScope},
    packet_transport::{OwnedPacketTransport, PacketRoute},
    tls_engine::{TlsEngine, TlsError, TlsParameters},
    rpc_stream::{CodecError, RpcProperty},
    session::AttemptOwner,
    transport_packets::{encode_call_packets, CallAssembler, CallKind, TransportBytes, TransportError, TLS_FRAGMENT_THRESHOLD},
};
use std::{collections::BTreeMap, fmt, time::Instant};
use super::direct_history::{self, DirectHistory};
#[path="arc_ue_preempt.rs"]
mod ue_preempt;
use ue_preempt::PreemptState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolError { Rpc(CodecError), Transport(TransportError), Batch(BatchError) }

impl From<CodecError> for ProtocolError { fn from(error: CodecError) -> Self { Self::Rpc(error) } }
impl From<TransportError> for ProtocolError { fn from(error: TransportError) -> Self { Self::Transport(error) } }
impl From<BatchError> for ProtocolError { fn from(error: BatchError) -> Self { Self::Batch(error) } }

pub struct OwnedCallPackets { pub call_id: i32, pub packets: Vec<TransportBytes>, _send_budget:Option<std::sync::Arc<super::rpc_im_send::ImSendRpcRequest>>,_client_holders:Vec<std::sync::Arc<super::user_entry_client::ClientUserEntryRequest>>,_client_packet_budget:Option<std::sync::Arc<super::native_rpc_budget::NativeRpcReservation>>,_client_only:bool,_has_business_work:bool,_alias_sequence:Option<i32>,_multi_sequence:Option<i32> }
impl OwnedCallPackets{
    fn uncharged(call_id:i32,packets:Vec<TransportBytes>)->Self{Self{call_id,packets,_send_budget:None,_client_holders:Vec::new(),_client_packet_budget:None,_client_only:false,_has_business_work:true,_alias_sequence:None,_multi_sequence:None}}
    pub(super) fn has_business_work(&self)->bool{self._has_business_work}
    pub(super) fn client_only(&self)->bool{self._client_only}
    /// A fully sent alias-only outer waits under its own READ deadline. Any
    /// hosting/result WRITE or another Client request keeps existing handling.
    pub(super) fn alias_only(&self)->bool{self._client_only&&self._alias_sequence.is_some()&&self._client_holders.is_empty()}
    pub(super) fn multi_only(&self)->bool{self._client_only&&self._multi_sequence.is_some()&&self._client_holders.is_empty()}
    pub(super) fn client_sequences(&self)->Vec<i32>{self._client_holders.iter().map(|request|request.sequence()).chain(self._alias_sequence).chain(self._multi_sequence).collect()}
}

impl fmt::Debug for OwnedCallPackets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedCallPackets").field("call_id", &self.call_id)
            .field("packet_count", &self.packets.len()).field("data", &"<redacted>").finish()
    }
}

pub enum ProtocolEvent<'a> {
    Reply(ArcReply<'a>),
    Control(CallKind),
    Incoming(IncomingProtocolMessage),
    IncomingCall(IncomingCallDelivery),
    InviteNotification(Box<super::native_invite_notifications::IncomingInviteNotification>),
    Im(Box<super::im_delivery::IncomingImDelivery>),
    ImStatus(Box<super::im_status_delivery::IncomingImStatus>),
    GroupEvent(Box<super::group_event_delivery::IncomingGroupEvent>),
    OfflineHint(super::rpc_offline::IncomingOfflineHint),
    ClientEx { reply: OwnedCallPackets, notice: Option<super::rpc_client_ex::OwnedClientExNotice> },
    OutgoingReply(OwnedCallPackets),
}

pub struct DirectReplyTicket { owner: AttemptOwner, connection: RpcConnectionScope, call_id: i32 }

impl DirectReplyTicket {
    pub fn is_open(&self) -> bool { self.connection.is_open() }
    pub(super) fn request_id(&self) -> i32 { self.call_id }
    pub(super) fn matches(&self, owner: &AttemptOwner, scope: &RpcConnectionScope) -> bool {
        &self.owner == owner && self.connection.matches(scope) && self.connection.is_open()
    }
    pub(super) fn captured_copy(&self) -> Self {
        Self { owner: self.owner.clone(), connection: self.connection.clone(), call_id: self.call_id }
    }
}

impl fmt::Debug for DirectReplyTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("DirectReplyTicket(<redacted>)") }
}

pub struct IncomingProtocolMessage {
    owner: AttemptOwner,
    message: super::native_events::IncomingMessage,
    reply: DirectReplyTicket,
}

impl IncomingProtocolMessage {
    pub fn owner(&self) -> &AttemptOwner { &self.owner }
    pub fn message(&self) -> &super::native_events::IncomingMessage { &self.message }
    pub fn reply_ticket(&self) -> &DirectReplyTicket { &self.reply }
    pub fn into_parts(self) -> (AttemptOwner, super::native_events::IncomingMessage, DirectReplyTicket) {
        (self.owner, self.message, self.reply)
    }
}

impl fmt::Debug for IncomingProtocolMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("IncomingProtocolMessage(<redacted>)") }
}

#[derive(Clone,Copy)]
enum DirectResponse{Message,OfflineHint,Call{kind:CallNoticeKind,native_id:NativeCallId},
    Invite{notification_id:u64,fingerprint:[u8;32],deadline:Instant},Im{fingerprint:[u8;32],deadline:Instant},ImStatus{fingerprint:[u8;32],deadline:Instant},GroupEvent{fingerprint:[u8;32],deadline:Instant}}
struct PendingDirect { magic: Vec<u8>, response:DirectResponse }

/// Private protocol replay boundary, NOT a server ACK, channel or new owner.
/// Only the original authenticated protocol can mint it; pending lower IDs keep
/// the frontier below them even if a later response was actually submitted.
pub(super) struct DirectReplayFrontier { owner: AttemptOwner, scope: RpcConnectionScope, through: i32 }
impl DirectReplayFrontier {
    pub(super) fn matches(&self, owner: &AttemptOwner, scope: &RpcConnectionScope) -> bool {
        &self.owner == owner && self.scope.matches(scope) && scope.is_open()
    }
    pub(super) fn through(&self) -> i32 { self.through }
}
impl fmt::Debug for DirectReplayFrontier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("DirectReplayFrontier(<redacted>)") }
}

pub struct ArcProtocol {
    preempt: Box<PreemptState>,
    rpc: ArcRpcSession, assembler: CallAssembler, incoming: Option<IncomingDispatcher>,
    call_incoming:Option<CallDispatcher>,
    client_ex: Option<super::rpc_client_ex::ClientExDispatcher>,
    client_ex_registration: Option<super::rpc_client_ex::ClientExRegistration>,
    native_receivers: Option<std::sync::Arc<super::native_receiver::NativeReceiverSetup>>,
    im_binding: Option<std::sync::Arc<super::im_delivery::ImBinding>>,
    relation_events_policy:Option<super::group_events::NativeRelationEventsConfig>,
    relation_events:Option<std::sync::Arc<super::group_event_delivery::RelationEventBinding>>,
    direct_pending: BTreeMap<i32, PendingDirect>, direct_seen: DirectHistory, direct_last_id: i32,
}

impl fmt::Debug for ArcProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ArcProtocol(<redacted>)") }
}

impl ArcProtocol {
    pub fn new(owner: AttemptOwner) -> Self {
        Self { preempt: Box::default(), rpc: ArcRpcSession::new(owner), assembler: CallAssembler::default(), incoming: None, call_incoming:None, client_ex: None, client_ex_registration: None, native_receivers: None, im_binding: None,relation_events_policy:None,relation_events:None,
            direct_pending: BTreeMap::new(), direct_seen: DirectHistory::new(Instant::now()), direct_last_id: 0 }
    }

    pub fn connection_scope(&self) -> RpcConnectionScope { self.rpc.connection_scope() }
    pub fn phase(&self) -> ArcPhase { self.rpc.phase() }
    pub(super) fn is_pending(&self, id: i32) -> bool { self.rpc.is_pending(id) }
    pub fn take_packet_transport(&mut self, route: PacketRoute<'_>) -> Result<OwnedPacketTransport, ProtocolError> {
        Ok(self.rpc.take_packet_transport(route)?)
    }
    pub fn take_tls_engine(&mut self, route: PacketRoute<'_>, parameters: TlsParameters<'_>, now: std::time::Instant)
        -> Result<TlsEngine, TlsError> { self.rpc.take_tls_engine(route, parameters, now) }
    pub(super) fn claim_common_transport(&mut self)->Result<(),ProtocolError>{Ok(self.rpc.claim_common_transport()?)}
    pub(super) fn initial_common_object_is(&self, entry: &[u8]) -> bool { self.rpc.initial_common_object_is(entry) }
    pub(super) fn bind_common_identity(&mut self,identity:&[u8])->Result<(),ProtocolError>{Ok(self.rpc.bind_common_identity(identity)?)}
    pub fn take_hosting_tracker(&mut self) -> Result<HostingRpcTracker, ProtocolError> {
        Ok(self.rpc.take_hosting_tracker()?)
    }
    pub fn retire_request(&mut self, id: i32) {
        self.rpc.retire_request(id);
        if self.rpc.phase() == ArcPhase::Closed { self.assembler.close(); }
    }
    pub fn close(&mut self) {
        self.preempt.clear();
        self.native_receivers = None; self.im_binding = None;self.relation_events=None;self.relation_events_policy=None;
        self.rpc.close(); self.assembler.close(); self.incoming = None; self.call_incoming=None; self.client_ex=None; self.client_ex_registration=None; self.direct_pending.clear(); self.direct_seen.clear();
    }

    pub fn take_batch_scheduler(&mut self, incarnation: u32) -> Result<BatchScheduler, ProtocolError> {
        Ok(self.rpc.take_batch_scheduler(incarnation)?)
    }

    pub fn install_incoming(&mut self, binding: IncomingBinding<'_>) -> Result<(), ProtocolError> {
        if self.native_receivers.is_some() || self.incoming.is_some() || self.client_ex.as_ref().is_some_and(|dispatcher| !dispatcher.matches_binding(&binding)) {
            return Err(CodecError::InvalidField.into());
        }
        self.incoming = Some(self.rpc.incoming_dispatcher(binding)?);
        Ok(())
    }

    pub fn install_calls(&mut self,binding:CallIncomingBinding<'_>)->Result<(),ProtocolError>{
        if self.native_receivers.is_some() || self.call_incoming.is_some(){return Err(CodecError::InvalidField.into());}
        self.call_incoming=Some(self.rpc.incoming_call_dispatcher(binding)?);Ok(())
    }

    pub(super) fn arm_native_receivers(&mut self, setup: std::sync::Arc<super::native_receiver::NativeReceiverSetup>) -> Result<(), ProtocolError> {
        if !self.rpc.can_arm_native_receivers() || self.native_receivers.is_some() || self.client_ex_registration.is_some()
            || self.incoming.is_some() || self.call_incoming.is_some() || self.client_ex.is_some() {
            return Err(CodecError::InvalidField.into());
        }
        self.native_receivers = Some(setup); Ok(())
    }
    pub(super) fn arm_relation_events(&mut self,config:super::group_events::NativeRelationEventsConfig)->Result<(),ProtocolError>{
        config.validate().map_err(|_|CodecError::InvalidField)?;
        if !self.rpc.can_arm_native_receivers()||self.relation_events_policy.is_some()||self.native_receivers.as_ref().is_none_or(|s|!s.client_ex||s.policy.im_messages().is_none()){return Err(CodecError::InvalidField.into());}
        self.relation_events_policy=Some(config);Ok(())
    }
    pub(super) fn captured_relation_event_binding(&self)->Option<std::sync::Arc<super::group_event_delivery::RelationEventBinding>>{
        (self.phase()==ArcPhase::Authenticated).then(||self.relation_events.clone()).flatten()
    }
    pub(super) fn native_setup(&self) -> Option<std::sync::Arc<super::native_receiver::NativeReceiverSetup>> {
        self.rpc.native_receiver_scope().then(|| self.native_receivers.clone()).flatten()
    }
    pub(super) fn native_message_dispatcher(&self) -> Result<IncomingDispatcher, ProtocolError> {
        let setup = self.native_setup().ok_or(CodecError::InvalidField)?;
        Ok(self.rpc.incoming_native_dispatcher(setup.policy.clone())?)
    }
    pub(super) fn native_call_dispatcher(&self) -> Result<CallDispatcher, ProtocolError> {
        let setup = self.native_setup().ok_or(CodecError::InvalidField)?;
        Ok(self.rpc.native_call_dispatcher(setup.policy.clone())?)
    }
    fn activate_native_receivers(&mut self) -> Result<(), ProtocolError> {
        let Some(setup) = self.native_setup() else { return Ok(()); };
        self.incoming = Some(self.rpc.incoming_native_dispatcher(setup.policy.clone())?);
        self.activate_preempt()?;
        self.call_incoming = Some(self.rpc.native_call_dispatcher(setup.policy.clone())?);
        self.im_binding = self.rpc.native_im_binding(setup.policy.clone())?;
        if let Some(config)=self.relation_events_policy{let im=self.im_binding.as_ref().cloned().ok_or(CodecError::InvalidField)?;self.relation_events=Some(super::group_event_delivery::RelationEventBinding::original(im,self.rpc.relation_identity()?,config)?);}
        if setup.client_ex { self.client_ex = Some(self.rpc.native_client_ex_dispatcher(setup.policy.clone())?.with_im(self.im_binding.clone())?); }
        if setup.native_call_control { self.rpc.configure_native_call_control()?; }
        else if let Some(routing) = setup.control() { self.rpc.configure_call_control(&routing)?; }
        Ok(())
    }

    pub(super) fn arm_client_ex(&mut self, binding: IncomingBinding<'_>) -> Result<(), ProtocolError> {
        if self.native_receivers.is_some() || self.rpc.phase() != ArcPhase::Initial || self.client_ex.is_some() || self.client_ex_registration.is_some() {
            return Err(CodecError::InvalidField.into());
        }
        self.client_ex_registration = Some(super::rpc_client_ex::ClientExRegistration::capture(binding)?); Ok(())
    }

    /// The same original CommonObject registered as MessageReceiver dispatches
    /// ClientEx first. No object/domain/token is accepted from the caller here.
    pub(super) fn install_client_ex(&mut self) -> Result<(), ProtocolError> {
        if self.native_receivers.is_some() || self.client_ex.is_some() { return Err(CodecError::InvalidField.into()); }
        let binding = self.incoming.as_ref().ok_or(CodecError::InvalidField)?.binding();
        self.client_ex = Some(self.rpc.client_ex_dispatcher(binding)?); Ok(())
    }
    pub(super) fn capture_client_user_entry_auth(&self,query:&std::sync::Arc<super::user_entry_client::ClientUserEntryQuery>)->Result<(Box<super::arc_session::UserEntryAuth>,std::sync::Arc<super::native_rpc_budget::NativeRpcReservation>),super::user_entry_rpc::UserEntryError>{self.rpc.capture_client_user_entry_auth(query)}
    pub(super) fn capture_multi_aid_auth(&self,query:&std::sync::Arc<super::ue_batch_query::BatchQuery>)->Result<(Box<super::arc_session::UserEntryAuth>,std::sync::Arc<super::native_rpc_budget::NativeRpcReservation>),super::user_entry_rpc::UserEntryError>{self.rpc.capture_multi_aid_auth(query)}
    pub(super) fn captured_user_entry_auth(&self)->Result<Box<super::arc_session::UserEntryAuth>,CodecError>{self.rpc.user_entry_auth()}
    pub(super) fn captured_send_identity(&self)->Result<std::sync::Arc<super::arc_session::ImSendIdentity>,CodecError>{self.rpc.send_identity()}
    pub(super) fn captured_relation_identity(&self)->Result<std::sync::Arc<super::arc_session::RelationIdentity>,CodecError>{
        let binding=self.im_binding.as_ref().ok_or(CodecError::InvalidField)?;let identity=self.rpc.relation_identity()?;
        if !identity.authenticates(binding){return Err(CodecError::InvalidField);}Ok(identity)
    }
    pub(super) fn prepare_relation_update(&mut self,permit:std::sync::Arc<super::relation_journal::RelationPermit>,deadline:std::time::Instant)->Result<OwnedCallPackets,ProtocolError>{
        let binding=self.im_binding.clone().ok_or(CodecError::InvalidField)?;let(id,bytes)=self.rpc.prepare_relation_update(binding,permit,deadline)?;
        let original=self.rpc.pending_relation_update(id).ok_or(CodecError::InvalidField)?;let creation=original.permit().management_operation().is_some_and(|op|op.is_create());
        let mut packets=match self.packets(id,bytes.expose_to_transport()){Ok(p)=>p,Err(e)=>{if creation{self.rpc.retire_relation_update(id);}return Err(e);}};
        let guard=if original.permit().management_operation().is_some(){match super::group_event_packets::GroupEventPackets::capture_management(&self.rpc.connection_scope(),original.clone()){Ok(g)=>Some(g),Err(e)=>{if creation{self.rpc.retire_relation_update(id);}return Err(e.into());}}}else{None};
        for packet in &mut packets.packets{packet.retain_relation_packet(original.clone());if let Some(guard)=&guard{packet.retain_group_event_packet(guard.clone());}}Ok(packets)
    }
    pub(super) fn take_relation_replies(&mut self)->Vec<super::rpc_relation_update::OwnedRelationReply>{self.rpc.take_relation_replies()}
    pub(super) fn retire_relation_update(&mut self,id:i32){self.rpc.retire_relation_update(id);}
    pub(super) fn prepare_im_send(&mut self,permit:std::sync::Arc<super::im_inbox::ImSendPermit>,deadline:std::time::Instant)->Result<OwnedCallPackets,ProtocolError>{let binding=self.im_binding.clone().ok_or(CodecError::InvalidField)?;let(id,bytes)=self.rpc.prepare_im_send(binding,permit,deadline)?;let original=self.rpc.pending_im_send(id).ok_or(CodecError::InvalidField)?;let mut packets=self.packets(id,bytes.expose_to_transport())?;packets._send_budget=Some(original);Ok(packets)}
    pub(super) fn take_im_send_replies(&mut self)->Vec<super::rpc_im_send::OwnedImSendReply>{self.rpc.take_im_send_replies()}
    pub(super) fn retire_im_send(&mut self,id:i32){self.rpc.retire_im_send(id);}
    pub(super) fn captured_im_binding(&self)->Option<std::sync::Arc<super::im_delivery::ImBinding>>{self.im_binding.clone()}
    pub(super) fn captured_client_ex(&self) -> Option<super::rpc_client_ex::ClientExDispatcher> {
        self.client_ex.as_ref().map(super::rpc_client_ex::ClientExDispatcher::captured_copy)
    }

    pub(super) fn alive_link(&self)->std::sync::Arc<super::alive_session::AliveLink>{self.rpc.alive_link()}
    pub(super) fn configure_call_control(&mut self,routing:&[RpcProperty<'_>])->Result<(),ProtocolError>{Ok(self.rpc.configure_call_control(routing)?)}
    pub(super) fn register_call_notice(&mut self,notice:&super::call_binding::OwnedCallNotice)->Result<Option<CallControlTicket>,ProtocolError>{Ok(self.rpc.register_call_notice(notice)?)}
    pub(super) fn call_acknowledged(&mut self,ticket:&CallControlTicket,accepted:bool)->Result<(),ProtocolError>{Ok(self.rpc.call_acknowledged(ticket,accepted)?)}
    pub(super) fn call_acknowledgement_ready(&self,ticket:&CallControlTicket)->bool{self.rpc.call_acknowledgement_ready(ticket)}
    pub(super) fn prepare_call(&mut self,ticket:&CallControlTicket,operation:CallOperation,properties:&[RpcProperty<'_>])->Result<OwnedCallPackets,ProtocolError>{
        let(id,bytes)=self.rpc.prepare_call(ticket,operation,properties)?;self.packets(id,bytes.expose_to_transport())
    }

    pub fn prepare_scheduled_swap(&mut self, batch: &ScheduledBatch, routing: &[RpcProperty<'_>])
        -> Result<OwnedCallPackets, ProtocolError> {
        let charge=self.rpc.reserve_scheduled_client_packets(batch,routing).map_err(|error|if error==CodecError::TooLarge{ProtocolError::Batch(BatchError::Backpressure)}else{error.into()})?;
        let holders=batch.client_holders();
        let (id, bytes) = self.rpc.prepare_scheduled_swap(batch, routing)?;
        let mut packets=self.packets(id, bytes.expose_to_transport())?;
        if let Some(budget)=&charge{
            let actual=super::client_packet_retention::ClientPacketRetention::original(holders.clone(),budget.clone(),batch.alias_holder(),batch.multi_holder());
            for packet in &mut packets.packets{packet.retain_client_packet(actual.clone());}
        }
        packets._multi_sequence=batch.multi_sequence();packets._alias_sequence=batch.alias_sequence();packets._client_holders=holders;packets._client_packet_budget=charge;packets._client_only=batch.client_only();packets._has_business_work=batch.has_business_work();Ok(packets)
    }

    fn packets(&mut self, id: i32, bytes: &[u8]) -> Result<OwnedCallPackets, ProtocolError> {
        match encode_call_packets(CallKind::Request, bytes, TLS_FRAGMENT_THRESHOLD) {
            Ok(packets) => Ok(OwnedCallPackets::uncharged(id, packets)),
            Err(error) => { self.rpc.retire_request(id); self.close(); Err(error.into()) }
        }
    }

    pub fn prepare_bootstrap(&mut self, application_key: &[u8], routing: &[RpcProperty<'_>])
        -> Result<OwnedCallPackets, ProtocolError> {
        let (id, bytes) = self.rpc.prepare_bootstrap(application_key, routing)?;
        self.packets(id, bytes.expose_to_transport())
    }

    pub(super) fn prepare_alias_bound_login(&mut self, source: &std::sync::Arc<super::batch_scheduler::AliasOrigin>, inputs: ArcLoginInputs<'_>, routing: &[RpcProperty<'_>]) -> Result<OwnedCallPackets,ProtocolError> {
        let (id,bytes)=self.rpc.prepare_alias_bound_login(source,inputs,routing)?;
        self.packets(id,bytes.expose_to_transport())
    }
    pub fn prepare_login(&mut self, inputs: ArcLoginInputs<'_>, routing: &[RpcProperty<'_>])
        -> Result<OwnedCallPackets, ProtocolError> {
        let (id, bytes) = self.rpc.prepare_login(inputs, routing)?;
        self.packets(id, bytes.expose_to_transport())
    }

    pub fn prepare_logout(&mut self, routing: &[RpcProperty<'_>]) -> Result<OwnedCallPackets, ProtocolError> {
        let (id, bytes) = self.rpc.prepare_logout(routing)?;
        self.preempt.clear();
        self.native_receivers = None;
        self.incoming = None; self.call_incoming=None; self.client_ex=None; self.client_ex_registration=None; self.direct_pending.clear(); self.direct_seen.clear();
        self.packets(id, bytes.expose_to_transport())
    }

    pub(super) fn prepare_im_read(&mut self,query:std::sync::Arc<super::rpc_im::ImQuery>,gate:std::sync::Arc<super::im_inbox::ImReceiptGate>,deadline:Instant)->Result<OwnedCallPackets,ProtocolError>{
        let binding=self.im_binding.as_ref().ok_or(CodecError::InvalidField)?.clone();let(id,bytes)=self.rpc.prepare_im_read(binding,query,gate,deadline)?;
        let created=self.rpc.pending_created_properties(id);let mut packets=match self.packets(id,bytes.expose_to_transport()){Ok(p)=>p,Err(e)=>{if created.is_some(){self.rpc.retire_im_read(id);}return Err(e);}};
        if let Some(original)=created{let guard=match super::group_event_packets::GroupEventPackets::capture_created_read(&self.rpc.connection_scope(),original.clone()){Ok(g)=>g,Err(e)=>{self.rpc.retire_im_read(id);return Err(e.into());}};for packet in &mut packets.packets{packet.retain_created_properties_packet(original.clone());packet.retain_group_event_packet(guard.clone());}}
        if let Some(original)=self.rpc.pending_buddy_check(id){let guard=super::group_event_packets::GroupEventPackets::capture_buddy_check(&self.rpc.connection_scope(),original.clone())?;for packet in &mut packets.packets{packet.retain_buddy_check_packet(original.clone());packet.retain_group_event_packet(guard.clone());}}Ok(packets)
    }
    pub(super) fn take_im_replies(&mut self)->Vec<super::rpc_im::OwnedImReply>{self.rpc.take_im_replies()}
    pub(super) fn retire_im_read(&mut self,id:i32){self.rpc.retire_im_read(id);}
    pub(super) fn prepare_received_write(&mut self,permit:std::sync::Arc<super::im_inbox::ReceivedWritePermit>,deadline:Instant)->Result<OwnedCallPackets,ProtocolError>{
        let binding=self.im_binding.as_ref().ok_or(CodecError::InvalidField)?.clone();let(id,bytes)=self.rpc.prepare_received_write(binding,permit,deadline)?;self.packets(id,bytes.expose_to_transport())
    }
    pub(super) fn take_received_replies(&mut self)->Vec<super::rpc_im_received::OwnedReceivedReply>{self.rpc.take_received_replies()}
    pub(super) fn retire_received_write(&mut self,id:i32){self.rpc.retire_received_write(id);}
    pub(super) fn prepare_user_read_write(&mut self,permit:std::sync::Arc<super::im_inbox::UserReadPermit>,deadline:Instant)->Result<OwnedCallPackets,ProtocolError>{
        let binding=self.im_binding.as_ref().ok_or(CodecError::InvalidField)?.clone();let(id,bytes)=self.rpc.prepare_user_read_write(binding,permit,deadline)?;self.packets(id,bytes.expose_to_transport())
    }
    pub(super) fn take_user_read_replies(&mut self)->Vec<super::im_user_read_rpc::OwnedUserReadReply>{self.rpc.take_user_read_replies()}
    pub(super) fn retire_user_read_write(&mut self,id:i32){self.rpc.retire_user_read_write(id);}

    pub(super) fn prepare_offline(&mut self, position: i64, routing: &[RpcProperty<'_>]) -> Result<OwnedCallPackets, ProtocolError> {
        if self.incoming.is_none() { return Err(CodecError::InvalidField.into()); }
        let (id, bytes) = self.rpc.prepare_offline(position, routing)?;
        self.packets(id, bytes.expose_to_transport())
    }

    pub fn prepare_swap_calls(&mut self, payload: &BatchPayload<'_>, routing: &[RpcProperty<'_>])
        -> Result<OwnedCallPackets, ProtocolError> {
        let (id, bytes) = self.rpc.prepare_swap_calls(payload, routing)?;
        self.packets(id, bytes.expose_to_transport())
    }

    /// The supplied packet is from the original authenticated TLS engine, not
    /// raw TCP/HTTP/API or a native notification. Old scopes are rejected before
    /// decoding/copying, so stale input cannot poison a newer fragment assembly.
    /// Reply contents are passed synchronously to avoid storing borrowed data or
    /// assigning their owner on receipt. Without an explicitly configured
    /// original receiver binding, server requests fail closed. This method is
    /// not a public inbound-SMS endpoint or a raw TCP/TLS read decoder.
    pub fn on_plaintext_packet<F>(&mut self, owner: &AttemptOwner, connection: &RpcConnectionScope,
        packet: &[u8], deliver: F) -> Result<bool, ProtocolError>
        where F: for<'a> FnOnce(ProtocolEvent<'a>) {
        self.on_plaintext_packet_at(owner, connection, packet, Instant::now(), deliver)
    }
    pub(super) fn on_plaintext_packet_at<F>(&mut self, owner: &AttemptOwner, connection: &RpcConnectionScope,
        packet: &[u8], now: Instant, deliver: F) -> Result<bool, ProtocolError>
        where F: for<'a> FnOnce(ProtocolEvent<'a>) {
        if self.rpc.phase() == ArcPhase::Closed { self.close(); return Ok(false); }
        if !self.rpc.accepts_scope(owner, connection) { return Ok(false); }
        if let Err(error) = self.direct_seen.tick(now) { self.close(); return Err(error.into()); }
        let message = match self.assembler.on_packet(packet) {
            Ok(Some(message)) => message,
            Ok(None) => return Ok(false),
            Err(error) => { self.close(); return Err(error.into()); }
        };
        match message.kind {
            CallKind::Reply => match self.rpc.on_reply(owner, connection, message.payload.expose_to_transport()) {
                Ok(Some(reply)) => {
                    if matches!(&reply, ArcReply::Login(callback) if callback.callback == (super::controller::Callback::SdkLogin { success: true })) {
                        self.activate_native_receivers()?;
                        if let Some(registration) = self.client_ex_registration.take() {
                            self.client_ex = Some(self.rpc.client_ex_dispatcher(registration.binding())?);
                        }
                    }
                    if self.rpc.phase() == ArcPhase::Closed { self.close(); }
                    deliver(ProtocolEvent::Reply(reply));
                    Ok(true)
                }
                Ok(None) => Ok(false),
                Err(error) => { self.close(); Err(error.into()) }
            },
            CallKind::Request if matches!(self.rpc.phase(), ArcPhase::LogoutPending | ArcPhase::LoggedOut) => Ok(false),
            CallKind::Request => self.incoming_request(owner, connection, message.payload.expose_to_transport(), deliver),
            kind => {
                if kind == CallKind::Release { self.close(); }
                deliver(ProtocolEvent::Control(kind));
                Ok(true)
            }
        }
    }

    /// The input is a complete trusted plaintext call packet; direct server IDs
    /// must be monotonic/non-reused in this subset. Binary magic duplicates are
    /// stopped before inbox delivery. No accepted reply is emitted until the
    /// local consumer explicitly completes its original ticket.
    fn incoming_request<F>(&mut self, owner: &AttemptOwner, scope: &RpcConnectionScope, bytes: &[u8], deliver: F)
        -> Result<bool, ProtocolError> where F: for<'a> FnOnce(ProtocolEvent<'a>) {
        if self.rpc.phase() != ArcPhase::Authenticated || self.incoming.is_none() && self.call_incoming.is_none() && self.client_ex.is_none() {
            self.close(); return Err(TransportError::UnsupportedKind.into());
        }
        let request = match decode_request(bytes) { Ok(request) => request, Err(error) => { self.close(); return Err(error.into()); } };
        let call_kind=match request.method {
            method if method==super::rpc_calls::INVITED_METHOD.as_bytes()=>Some(CallNoticeKind::Invited),
            method if method==super::rpc_calls::RELEASED_METHOD.as_bytes()=>Some(CallNoticeKind::Released),
            method if method==super::rpc_calls::ACCEPTED_METHOD.as_bytes()=>Some(CallNoticeKind::Accepted),_=>None,
        };
        let offline_hint = request.method == super::rpc_offline::MORE_OFFLINE_METHOD.as_bytes();
        let client_ex = super::rpc_client_ex::method_kind(request.method).is_some();
        if request.method != super::rpc_incoming::ONLINE_MESSAGE_METHOD.as_bytes() && call_kind.is_none() && !offline_hint && !client_ex {
            self.close(); return Err(TransportError::UnsupportedKind.into());
        }
        if self.direct_pending.contains_key(&request.call_id) || self.direct_seen.contains_id(request.call_id) { return Ok(false); }
        if request.call_id <= self.direct_last_id { self.close(); return Err(CodecError::InvalidCallId.into()); }
        let Some(magic) = request.metadata.iter().find(|p| p.key == b"__magic").map(|p| p.value) else {
            self.close(); return Err(CodecError::InvalidField.into());
        };
        if magic.is_empty() { self.close(); return Err(CodecError::InvalidField.into()); }
        if self.direct_pending.values().any(|p| p.magic == magic) || self.direct_seen.refresh_duplicate(request.call_id, magic) {
            self.direct_last_id = request.call_id; // a suppressed new RPC id may never be reused later
            return Ok(false);
        }
        let retained_bytes = self.direct_pending.values().map(|p| p.magic.len()).sum::<usize>() + self.direct_seen.bytes();
        if self.direct_pending.len() >= super::rpc_stream::MAX_MAP_ENTRIES
            || self.direct_seen.count() + self.direct_pending.len() >= direct_history::MAX_HISTORY
            || magic.len() > direct_history::MAX_MAGIC_BYTES
            || retained_bytes + magic.len() > direct_history::MAX_RETAINED_BYTES {
            self.close(); return Err(CodecError::TooLarge.into());
        }
        if client_ex {
            let dispatcher = self.client_ex.as_ref().ok_or(CodecError::InvalidField)?;
            let action = dispatcher.on_direct(owner, scope, &request)?.ok_or(CodecError::InvalidField)?;
            if let Some(notice) = action.im {
                let incoming=self.capture_im(*notice,request.call_id,magic)?;
                deliver(ProtocolEvent::Im(Box::new(incoming)));return Ok(true);
            }
            if let Some(data) = action.invite {
                let original = self.rpc.owner().clone();
                let ticket = DirectReplyTicket { owner: original, connection: self.rpc.connection_scope(), call_id: request.call_id };
                let incoming = super::native_invite_notifications::IncomingInviteNotification::from_direct(data, ticket)?;
                self.direct_last_id = request.call_id;
                self.direct_pending.insert(request.call_id, PendingDirect { magic: magic.to_vec(), response: DirectResponse::Invite {
                    notification_id: incoming.notification_id(), fingerprint: incoming.fingerprint(), deadline: incoming.deadline(),
                } });
                deliver(ProtocolEvent::InviteNotification(Box::new(incoming)));
                return Ok(true);
            }
            let reply = encode_reply(request.call_id, 0, action.result.expose_to_transport())?;
            let packets = encode_call_packets(CallKind::Reply, reply.expose_to_transport(), TLS_FRAGMENT_THRESHOLD)?;
            self.direct_last_id = request.call_id;
            self.record_direct(request.call_id, magic.to_vec());
            deliver(ProtocolEvent::ClientEx { reply: OwnedCallPackets::uncharged(request.call_id, packets), notice: action.notice });
            return Ok(true);
        }
        if offline_hint {
            let position = match self.incoming.as_ref().ok_or(CodecError::InvalidField)?.on_direct_offline_hint(owner, scope, &request) {
                Ok(Some(position)) => position,
                Ok(None) => { self.close(); return Err(CodecError::InvalidField.into()); }
                Err(error) => { self.close(); return Err(error.into()); }
            };
            self.direct_last_id = request.call_id;
            self.direct_pending.insert(request.call_id, PendingDirect { magic: magic.to_vec(), response: DirectResponse::OfflineHint });
            let original = self.rpc.owner().clone(); let original_scope = self.rpc.connection_scope();
            let ticket = DirectReplyTicket { owner: original.clone(), connection: original_scope.clone(), call_id: request.call_id };
            deliver(ProtocolEvent::OfflineHint(super::rpc_offline::IncomingOfflineHint::direct(original, original_scope, position, ticket)));
            return Ok(true);
        }
        if let Some(kind)=call_kind{
            let dispatcher=match self.call_incoming.as_ref(){Some(value)=>value,None=>{self.close();return Err(TransportError::UnsupportedKind.into());}};
            let decoded=match dispatcher.on_direct_request(owner,scope,&request){Ok(value)=>value,Err(error)=>{self.close();return Err(error.into());}};
            self.direct_last_id=request.call_id;
            if let Some(notice)=decoded{
                let control=self.rpc.register_call_notice(&notice)?;
                self.direct_pending.insert(request.call_id,PendingDirect{magic:magic.to_vec(),response:DirectResponse::Call{kind,native_id:notice.native_id()}});
                let original=self.rpc.owner().clone();let ticket=DirectReplyTicket{owner:original,connection:self.rpc.connection_scope(),call_id:request.call_id};
                deliver(ProtocolEvent::IncomingCall(IncomingCallDelivery::from_direct(notice,ticket)?.with_control(control)?));
            }else{
                let result=encode_notice_result(kind,false,&[])?;let reply=encode_reply(request.call_id,0,result.expose_to_transport())?;
                let packets=encode_call_packets(CallKind::Reply,reply.expose_to_transport(),TLS_FRAGMENT_THRESHOLD)?;
                self.record_direct(request.call_id,magic.to_vec());deliver(ProtocolEvent::OutgoingReply(OwnedCallPackets::uncharged(request.call_id,packets)));
            }
            return Ok(true);
        }
        if let Some(reply)=self.direct_preempt(owner,scope,&request,magic)? {
            deliver(ProtocolEvent::OutgoingReply(reply));return Ok(true);
        }
        if let Some(binding)=&self.relation_events{if let Some(notice)=super::group_event_delivery::direct(binding,owner,scope,&request)?{
            let ticket=DirectReplyTicket{owner:self.rpc.owner().clone(),connection:self.rpc.connection_scope(),call_id:request.call_id};
            let event=super::group_event_delivery::IncomingGroupEvent::direct(notice,ticket)?;
            self.direct_last_id=request.call_id;self.direct_pending.insert(request.call_id,PendingDirect{magic:magic.to_vec(),response:DirectResponse::GroupEvent{fingerprint:*event.ticket().fingerprint(),deadline:event.ticket().deadline()}});
            deliver(ProtocolEvent::GroupEvent(Box::new(event)));return Ok(true);
        }}
        if let Some(binding)=&self.im_binding {
            if let Some(notice)=super::im_delivery::direct_message(binding,owner,scope,&request)? {
                let incoming=self.capture_im(notice,request.call_id,magic)?;
                deliver(ProtocolEvent::Im(Box::new(incoming)));return Ok(true);
            }
            if let Some(notice)=super::im_status_delivery::direct(binding,owner,scope,&request)?{
                let incoming=self.capture_im_status(notice,request.call_id,magic)?;
                deliver(ProtocolEvent::ImStatus(Box::new(incoming)));return Ok(true);
            }
        }
        let decoded = match self.incoming.as_ref().ok_or(CodecError::InvalidField)?.on_direct_request(owner, scope, &request) {
            Ok(value) => value, Err(error) => { self.close(); return Err(error.into()); }
        };
        self.direct_last_id = request.call_id;
        if let Some(message) = decoded {
            self.direct_pending.insert(request.call_id, PendingDirect { magic: magic.to_vec(), response:DirectResponse::Message });
            let original_owner = self.rpc.owner().clone();
            deliver(ProtocolEvent::Incoming(IncomingProtocolMessage { owner: original_owner.clone(), message,
                reply: DirectReplyTicket { owner: original_owner, connection: self.rpc.connection_scope(), call_id: request.call_id } }));
        } else {
            let result = encode_online_message_result(false)?;
            let reply = encode_reply(request.call_id, 0, result.expose_to_transport())?;
            let packets = encode_call_packets(CallKind::Reply, reply.expose_to_transport(), TLS_FRAGMENT_THRESHOLD)?;
            self.record_direct(request.call_id, magic.to_vec());
            deliver(ProtocolEvent::OutgoingReply(OwnedCallPackets::uncharged(request.call_id, packets)));
        }
        Ok(true)
    }

    fn capture_im(&mut self,notice:super::im_delivery::ImNotice,id:i32,magic:&[u8])->Result<super::im_delivery::IncomingImDelivery,ProtocolError>{
        let ticket=DirectReplyTicket{owner:self.rpc.owner().clone(),connection:self.rpc.connection_scope(),call_id:id};
        let incoming=super::im_delivery::IncomingImDelivery::direct(notice,ticket)?;
        self.direct_last_id=id;self.direct_pending.insert(id,PendingDirect{magic:magic.to_vec(),response:DirectResponse::Im{fingerprint:*incoming.ticket().fingerprint(),deadline:incoming.ticket().deadline()}});
        Ok(incoming)
    }
    pub(super) fn complete_im(&mut self,ticket:&super::im_delivery::ImReplyTicket,proof:Option<&super::im_inbox::CommittedIm>)->Result<Option<OwnedCallPackets>,ProtocolError>{
        let scope=self.rpc.connection_scope();
        if self.rpc.phase()!=ArcPhase::Authenticated||!ticket.matches(self.rpc.owner(),&scope){return Ok(None);}
        let super::im_delivery::ImReplySource::Direct(inner)=ticket.source()else{return Err(CodecError::InvalidField.into());};
        let Some(pending)=self.direct_pending.get(&inner.call_id)else{return Ok(None);};
        let DirectResponse::Im{fingerprint,deadline}=pending.response else{return Err(CodecError::InvalidField.into());};
        if &fingerprint!=ticket.fingerprint()||deadline!=ticket.deadline()||proof.is_some_and(|proof|!proof.authorizes(ticket,Instant::now())){return Err(CodecError::InvalidField.into());}
        let retained=super::group_event_packets::GroupEventPackets::capture_with_org(&scope,std::iter::empty(),proof.into_iter().map(|p|(ticket,p)))?;
        let reply=if retained.is_some(){super::group_event_packets::direct_reply(inner.call_id,true)?}else{let result=encode_online_message_result(proof.is_some())?;encode_reply(inner.call_id,0,result.expose_to_transport())?};
        let mut packets=encode_call_packets(CallKind::Reply,reply.expose_to_transport(),TLS_FRAGMENT_THRESHOLD)?;
        if let Some(retained)=retained{for packet in &mut packets{packet.retain_group_event_packet(retained.clone());}}
        let pending=self.direct_pending.remove(&inner.call_id).ok_or(CodecError::InvalidField)?;self.record_direct(inner.call_id,pending.magic);
        Ok(Some(OwnedCallPackets::uncharged(inner.call_id,packets)))
    }

    pub(super) fn complete_group_event(&mut self,ticket:&super::group_event_delivery::GroupEventTicket,proof:Option<&super::group_event_inbox::CommittedGroupEvent>)->Result<Option<OwnedCallPackets>,ProtocolError>{
        let scope=self.rpc.connection_scope();if self.phase()!=ArcPhase::Authenticated||!ticket.matches(self.rpc.owner(),&scope){return Ok(None);}
        let super::im_delivery::ImReplySource::Direct(inner)=ticket.source()else{return Err(CodecError::InvalidField.into());};
        let id=inner.request_id();let Some(pending)=self.direct_pending.get(&id)else{return Ok(None);};
        let DirectResponse::GroupEvent{fingerprint,deadline}=pending.response else{return Err(CodecError::InvalidField.into());};
        if &fingerprint!=ticket.fingerprint()||deadline!=ticket.deadline()||proof.is_some_and(|p|!p.authorizes(ticket,Instant::now())){return Err(CodecError::InvalidField.into());}
        let retained=super::group_event_packets::GroupEventPackets::capture(&scope,std::iter::once((ticket,proof)))?;
        let reply=super::group_event_packets::direct_reply(id,proof.is_some())?;
        let mut packets=encode_call_packets(CallKind::Reply,reply.expose_to_transport(),TLS_FRAGMENT_THRESHOLD)?;
        for packet in &mut packets{packet.retain_group_event_packet(retained.clone());}
        let pending=self.direct_pending.remove(&id).ok_or(CodecError::InvalidField)?;self.record_direct(id,pending.magic);Ok(Some(OwnedCallPackets::uncharged(id,packets)))
    }
    fn capture_im_status(&mut self,notice:super::im_status_delivery::ImStatusNotice,id:i32,magic:&[u8])->Result<super::im_status_delivery::IncomingImStatus,ProtocolError>{
        let ticket=DirectReplyTicket{owner:self.rpc.owner().clone(),connection:self.rpc.connection_scope(),call_id:id};
        let incoming=super::im_status_delivery::IncomingImStatus::direct(notice,ticket)?;
        self.direct_last_id=id;self.direct_pending.insert(id,PendingDirect{magic:magic.to_vec(),response:DirectResponse::ImStatus{fingerprint:*incoming.ticket().fingerprint(),deadline:incoming.ticket().deadline()}});Ok(incoming)
    }
    pub(super) fn complete_im_status(&mut self,ticket:&super::im_status_delivery::ImStatusTicket,proof:Option<&super::im_inbox::CommittedImStatus>)->Result<Option<OwnedCallPackets>,ProtocolError>{
        let scope=self.rpc.connection_scope();if self.phase()!=ArcPhase::Authenticated||!ticket.matches(self.rpc.owner(),&scope){return Ok(None);}
        let super::im_delivery::ImReplySource::Direct(inner)=ticket.source()else{return Err(CodecError::InvalidField.into());};
        let Some(pending)=self.direct_pending.get(&inner.call_id)else{return Ok(None);};
        let DirectResponse::ImStatus{fingerprint,deadline}=pending.response else{return Err(CodecError::InvalidField.into());};
        if &fingerprint!=ticket.fingerprint()||deadline!=ticket.deadline()||proof.is_some_and(|p|!p.authorizes(ticket,Instant::now())){return Err(CodecError::InvalidField.into());}
        let result=encode_online_message_result(proof.is_some())?;let reply=encode_reply(inner.call_id,0,result.expose_to_transport())?;
        let packets=encode_call_packets(CallKind::Reply,reply.expose_to_transport(),TLS_FRAGMENT_THRESHOLD)?;
        let pending=self.direct_pending.remove(&inner.call_id).ok_or(CodecError::InvalidField)?;self.record_direct(inner.call_id,pending.magic);Ok(Some(OwnedCallPackets::uncharged(inner.call_id,packets)))
    }
    fn record_direct(&mut self, id: i32, magic: Vec<u8>) {
        self.direct_seen.record(id, magic);
    }
    pub(super) fn direct_replay_frontier(&self) -> Option<DirectReplayFrontier> {
        if self.rpc.phase() != ArcPhase::Authenticated || !self.rpc.connection_scope().is_open() || self.rpc.connection_scope().session_revoked() || self.direct_last_id <= 0 { return None; }
        let through = self.direct_pending.keys().next().map_or(self.direct_last_id, |pending| pending.saturating_sub(1))
            .min(self.direct_last_id);
        (through > 0).then(|| DirectReplayFrontier { owner: self.rpc.owner().clone(), scope: self.rpc.connection_scope(), through })
    }

    pub(super) fn complete_invite_notification(&mut self, ticket: &super::native_invite_notifications::InviteReplyTicket, accepted: bool)
        -> Result<Option<OwnedCallPackets>, ProtocolError> {
        let super::native_invite_notifications::InviteReplySource::Direct(inner) = ticket.source() else { return Err(CodecError::InvalidField.into()); };
        if !ticket.matches(self.rpc.owner(), &self.rpc.connection_scope()) || !self.rpc.accepts_scope(&inner.owner, &inner.connection) { return Ok(None); }
        let Some(pending) = self.direct_pending.get(&inner.call_id) else { return Ok(None); };
        let DirectResponse::Invite { notification_id, fingerprint, deadline } = pending.response else { return Err(CodecError::InvalidField.into()); };
        if notification_id != ticket.notification_id() || &fingerprint != ticket.fingerprint() || deadline != ticket.deadline()
            || accepted && !ticket.positive_is_current() { return Err(CodecError::InvalidField.into()); }
        let result = super::native_invite_notifications::encode_completion(accepted)?;
        let reply = encode_reply(inner.call_id, 0, result.expose_to_transport())?;
        let packets = encode_call_packets(CallKind::Reply, reply.expose_to_transport(), TLS_FRAGMENT_THRESHOLD)?;
        let pending = self.direct_pending.remove(&inner.call_id).ok_or(CodecError::InvalidField)?;
        self.record_direct(inner.call_id, pending.magic);
        Ok(Some(OwnedCallPackets::uncharged(inner.call_id, packets)))
    }

    pub fn complete_incoming(&mut self, ticket: &DirectReplyTicket, accepted: bool)
        -> Result<Option<OwnedCallPackets>, ProtocolError> {
        if self.rpc.phase() == ArcPhase::Closed { self.close(); return Ok(None); }
        if !self.rpc.accepts_scope(&ticket.owner, &ticket.connection) { return Ok(None); }
        if self.direct_pending.get(&ticket.call_id).is_some_and(|pending|!matches!(pending.response,DirectResponse::Message)){
            return Err(CodecError::InvalidField.into());
        }
        let Some(pending) = self.direct_pending.remove(&ticket.call_id) else { return Ok(None); };
        let result = encode_online_message_result(accepted)?;
        let reply = encode_reply(ticket.call_id, 0, result.expose_to_transport())?;
        let packets = encode_call_packets(CallKind::Reply, reply.expose_to_transport(), TLS_FRAGMENT_THRESHOLD)?;
        self.record_direct(ticket.call_id, pending.magic);
        Ok(Some(OwnedCallPackets::uncharged(ticket.call_id, packets)))
    }
    pub(super) fn complete_offline_hint(&mut self, ticket: &DirectReplyTicket, accepted: bool) -> Result<Option<OwnedCallPackets>, ProtocolError> {
        if !self.rpc.accepts_scope(&ticket.owner, &ticket.connection) { return Ok(None); }
        let Some(pending) = self.direct_pending.get(&ticket.call_id) else { return Ok(None); };
        if !matches!(pending.response, DirectResponse::OfflineHint) { return Err(CodecError::InvalidField.into()); }
        let result = encode_online_message_result(accepted)?;
        let reply = encode_reply(ticket.call_id, 0, result.expose_to_transport())?;
        let packets = encode_call_packets(CallKind::Reply, reply.expose_to_transport(), TLS_FRAGMENT_THRESHOLD)?;
        let pending = self.direct_pending.remove(&ticket.call_id).ok_or(CodecError::InvalidField)?;
        self.record_direct(ticket.call_id, pending.magic);
        Ok(Some(OwnedCallPackets::uncharged(ticket.call_id, packets)))
    }

    pub fn complete_call(&mut self,ticket:&CallReplyTicket,accepted:bool,properties:&[RpcProperty<'_>])->Result<Option<OwnedCallPackets>,ProtocolError>{
        let CallReplySource::Direct(inner)=ticket.source()else{return Err(CodecError::InvalidField.into());};
        if !ticket.matches(self.rpc.owner(),&self.rpc.connection_scope()) || !self.rpc.accepts_scope(&inner.owner,&inner.connection){return Ok(None);}
        let Some(pending)=self.direct_pending.get(&inner.call_id)else{return Ok(None);};
        if !matches!(&pending.response,DirectResponse::Call{kind,native_id} if *kind==ticket.kind()&&*native_id==ticket.native_id()){
            return Err(CodecError::InvalidField.into());
        }
        // Construct/validate the entire reply before consuming the original
        // pending capability; malformed local properties retain its retry.
        let result=encode_notice_result(ticket.kind(),accepted,properties)?;let reply=encode_reply(inner.call_id,0,result.expose_to_transport())?;
        let packets=encode_call_packets(CallKind::Reply,reply.expose_to_transport(),TLS_FRAGMENT_THRESHOLD)?;
        if ticket.kind()==CallNoticeKind::Invited{if let Some(control)=ticket.control_ticket(){self.rpc.call_acknowledged(control,accepted)?;}}
        let pending=self.direct_pending.remove(&inner.call_id).ok_or(CodecError::InvalidField)?;
        self.record_direct(inner.call_id,pending.magic);Ok(Some(OwnedCallPackets::uncharged(inner.call_id,packets)))
    }
}

impl Drop for ArcProtocol {
    fn drop(&mut self) { self.close(); }
}

#[cfg(test)]
#[path = "arc_protocol_tests.rs"]
mod tests;
