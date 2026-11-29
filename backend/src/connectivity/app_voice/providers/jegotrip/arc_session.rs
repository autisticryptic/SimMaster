//! Owned ARC RPC session for verified codecs, not a network/provider backend.
//!
//! Original selected session id, imported phone token (`pwd`) and returned ARC
//! auth token (`token`) are distinct. Caller supplies verified routing metadata
//! and decoded deployment properties; this module never guesses endpoints,
//! decrypts ENC values, resolves addresses, takes over a device or grants channels.
use super::{
    batch_scheduler::{BatchError, BatchScheduler, ScheduledBatch},
    packet_transport::{OwnedPacketTransport, PacketRoute},
    tls_engine::{TlsEngine, TlsError, TlsParameters},
    controller::Callback,
    call_control::{CallBook,CallControlTicket,OwnedCallOperationReply},
    call_binding::OwnedCallNotice,
    rpc_calls::{CallOperation,decode_operation_result},
    rpc_batch::{decode_swap_calls_reply, encode_swap_calls, BatchPayload, BatchReply, SWAP_CALLS_METHOD},
    rpc_bootstrap::{decode_get_app_configs_result, encode_get_app_configs, AppConfigsResult, GET_APP_CONFIGS_METHOD},
    rpc_envelope::{decode_reply, encode_request},
    rpc_login::{decode_login_session_result, encode_login_session, normalize_session_identity, LOGIN_SESSION_METHOD},
    rpc_logout::{encode_logout_session, decode_logout_result, LOGOUT_SESSION_METHOD},
    rpc_pending::{HostingRpcTracker, OwnedRpcCallback, RpcConnectionScope},
    rpc_stream::{CodecError, RpcBytes, RpcFooter, RpcProperty, MAX_FIELD_BYTES, MAX_MAP_ENTRIES},
    session::{AttemptOwner, BackendFailure},
    transport_packets::TransportError,
};
use std::{collections::BTreeMap, fmt, sync::Arc};
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArcPhase { Initial, LoginPending, Authenticated, LogoutPending, LoggedOut, Closed }

/// All references/values are captured from the original SDK configuration.
/// Requiring a selected id is deliberate: this adapter does not invent the
/// Android library's built-in deployment defaults or force-login behaviour.
pub struct ArcLoginInputs<'a> {
    pub typed_identity: &'a [u8],
    pub domain_name: &'a [u8],
    pub selected_session_id: &'a [u8],
    pub phone_login_token: &'a [u8],
    pub application_key: &'a [u8],
    pub domain_id: &'a [u8],
    pub application_id: &'a [u8],
    pub device_info_cc: &'a [u8],
    pub client_properties: &'a [RpcProperty<'a>],
}

impl fmt::Debug for ArcLoginInputs<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ArcLoginInputs(<redacted>)") }
}

#[path="im_send_identity.rs"]
mod send_identity;
pub(super) use send_identity::ImSendIdentity;
#[path="relation_identity.rs"]
mod relation_identity;
pub(super) use relation_identity::RelationIdentity;
#[path="rpc_relation_update_session.rs"]
mod relation_session;
#[path="rpc_alias_realm.rs"]
mod alias_realm;
struct ArcAuthentication { user_id: Vec<u8>, selected_session_id: Vec<u8>, token: Vec<u8> }
impl Drop for ArcAuthentication {
    fn drop(&mut self) { self.user_id.zeroize(); self.selected_session_id.zeroize(); self.token.zeroize(); }
}

#[derive(Clone, Copy)]
enum PendingKind { Bootstrap, Login, Swap, Logout, Call, ImRead, ImWrite, UserRead, ImSend, RelationUpdate, Offline { position: i64 } }
struct PendingCall{ticket:CallControlTicket,operation:CallOperation}

struct PendingRpc {
    kind: PendingKind, selected_session_id: Option<Vec<u8>>, scheduler: Option<Arc<()>>,call:Option<PendingCall>,
    im:Option<Arc<super::rpc_im::ImRequest>>,
    received:Option<Arc<super::rpc_im_received::ReceivedRpcRequest>>,
    user_read:Option<Arc<super::im_user_read_rpc::UserReadRpcRequest>>,
    send:Option<Arc<super::rpc_im_send::ImSendRpcRequest>>,
}
impl Drop for PendingRpc {
    fn drop(&mut self) { if let Some(selector) = &mut self.selected_session_id { selector.zeroize(); } }
}

/// Input bytes cannot become callbacks for a different owner or connection.
/// Missing/retired ids are ignored, allocation never reuses a call id.
pub struct ArcRpcSession {
    owner: AttemptOwner,
    connection: RpcConnectionScope,
    phase: ArcPhase,
    next_id: Option<i32>,
    pending: BTreeMap<i32, PendingRpc>,
    authentication: Option<ArcAuthentication>,
    alias_source: Option<std::sync::Weak<super::batch_scheduler::AliasOrigin>>,
    hosting_tracker_taken: bool,
    batch_scheduler_taken: bool,
    packet_transport_taken: bool,
    common_transport_claimed:bool,common_identity:Option<Vec<u8>>,main_account:Option<Zeroizing<Vec<u8>>>,login_uri:Option<Zeroizing<Vec<u8>>>,login_application:Option<Zeroizing<Vec<u8>>>,login_domain:Option<Zeroizing<Vec<u8>>>,
    call_book:CallBook,
    alive:Arc<super::alive_session::AliveLink>,
    im_replies:Vec<super::rpc_im::OwnedImReply>,
    received_replies:Vec<super::rpc_im_received::OwnedReceivedReply>,
    user_read_replies:Vec<super::im_user_read_rpc::OwnedUserReadReply>,
    send_replies:Vec<super::rpc_im_send::OwnedImSendReply>,
    relation_requests:BTreeMap<i32,Arc<super::rpc_relation_update::RelationRpcRequest>>,
    relation_replies:Vec<super::rpc_relation_update::OwnedRelationReply>,
}

impl fmt::Debug for ArcRpcSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArcRpcSession").field("phase", &self.phase)
            .field("pending_count", &self.pending.len()).field("material", &"<redacted>").finish()
    }
}

/// Successfully matched outer batch with its original ARC provenance. The
/// fields cannot be reconstructed or rebound by a reply consumer. A closed ARC
/// scope also invalidates replies retained by offline/mock callers.
pub struct OwnedBatchReply<'a> {
    owner: AttemptOwner,
    connection: RpcConnectionScope,
    call_id: i32,
    reply: BatchReply<'a>,
    scheduler: Option<Arc<()>>,
    alias_source: Option<std::sync::Weak<super::batch_scheduler::AliasOrigin>>,
}

impl<'a> OwnedBatchReply<'a> {
    pub fn owner(&self) -> &AttemptOwner { &self.owner }
    pub fn call_id(&self) -> i32 { self.call_id }
    pub fn reply(&self) -> &BatchReply<'a> { &self.reply }
    pub(super) fn is_scheduled(&self) -> bool { self.scheduler.is_some() }
    pub(super) fn observe_alias_basis(&self) {
        if let Some(source) = self.alias_source.as_ref().and_then(std::sync::Weak::upgrade) {
            source.observe_domain_basis(&self.reply.properties);
        }
    }
    pub(super) fn matches_scheduler(&self, scheduler: &Arc<()>) -> bool {
        self.scheduler.as_ref().is_some_and(|original| Arc::ptr_eq(original, scheduler))
    }
    pub(super) fn matches(&self, owner: &AttemptOwner, connection: &RpcConnectionScope) -> bool {
        &self.owner == owner && self.connection.matches(connection) && self.connection.is_open()
    }
}

impl fmt::Debug for OwnedBatchReply<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("OwnedBatchReply(<redacted>)") }
}

/// Successfully matched bootstrap result with immutable original provenance.
/// Merely decoding getAppConfigs bytes cannot construct this delivery object.
/// Configuration/references stay private and never grant TLS/SDK/channel ready.
pub struct OwnedBootstrapReply {
    owner: AttemptOwner,
    connection: RpcConnectionScope,
    call_id: i32,
    properties: Vec<(Vec<u8>, Vec<u8>)>,
    account_entry: Vec<u8>,
    account_alive: Vec<u8>,
    user_entry: Vec<u8>,
    footer_properties: Vec<(Vec<u8>, Vec<u8>)>,
}
impl OwnedBootstrapReply {
    pub fn owner(&self) -> &AttemptOwner { &self.owner }
    pub fn call_id(&self) -> i32 { self.call_id }
    /// Checked snapshot of only this matched result. Closing/dropping the ARC
    /// prevents new access, not revocation of already borrowed/copied bytes.
    pub fn material_for(&self, owner: &AttemptOwner, scope: &RpcConnectionScope) -> Option<AppConfigsResult<'_>> {
        if &self.owner != owner || !self.connection.matches(scope) || !self.connection.is_open() { return None; }
        fn fields(properties: &[(Vec<u8>, Vec<u8>)]) -> Vec<RpcProperty<'_>> {
            properties.iter().map(|(key, value)| RpcProperty { key, value }).collect()
        }
        Some(AppConfigsResult { properties: fields(&self.properties), account_entry: &self.account_entry,
            account_alive: &self.account_alive, user_entry: &self.user_entry,
            footer: RpcFooter { reason: &[], properties: fields(&self.footer_properties) } })
    }
}
impl Drop for OwnedBootstrapReply {
    fn drop(&mut self) {
        for (key, value) in self.properties.iter_mut().chain(self.footer_properties.iter_mut()) { key.zeroize(); value.zeroize(); }
        self.properties.clear(); self.footer_properties.clear();
        self.account_entry.zeroize(); self.account_alive.zeroize(); self.user_entry.zeroize();
    }
}
impl fmt::Debug for OwnedBootstrapReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("OwnedBootstrapReply(<redacted>)") }
}

/// Matched terminal logout result from this original ARC. Not a physical IO
/// release receipt; the transport actor must still end and drop its original IO.
pub struct OwnedLogoutReply { owner: AttemptOwner, connection: RpcConnectionScope, call_id: i32, accepted: bool }
impl OwnedLogoutReply {
    pub fn call_id(&self) -> i32 { self.call_id }
    pub fn accepted(&self) -> bool { self.accepted }
    pub(super) fn matches(&self, owner: &AttemptOwner, scope: &RpcConnectionScope) -> bool {
        &self.owner == owner && self.connection.matches(scope) && self.connection.is_open()
    }
}
impl fmt::Debug for OwnedLogoutReply { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("OwnedLogoutReply(<redacted>)") } }

pub enum ArcReply<'a> {
    Bootstrap(OwnedBootstrapReply),
    Logout(OwnedLogoutReply),
    Login(OwnedRpcCallback),
    Swap(OwnedBatchReply<'a>),
    Failure(OwnedRpcCallback),
    Call(OwnedCallOperationReply),
    Offline(super::rpc_offline::OwnedOfflinePage),
}

impl fmt::Debug for ArcReply<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ArcReply(<redacted>)") }
}

impl ArcRpcSession {
    pub fn new(owner: AttemptOwner) -> Self {
        let connection=RpcConnectionScope::fresh();let call_book=CallBook::new(owner.clone(),connection.clone());
        let alive=super::alive_session::AliveLink::original(owner.clone(),connection.clone());
        Self { owner, connection, phase: ArcPhase::Initial,
            next_id: Some(1), pending: BTreeMap::new(), authentication: None, alias_source: None, hosting_tracker_taken: false,
            batch_scheduler_taken: false, packet_transport_taken: false,common_transport_claimed:false,common_identity:None,main_account:None,login_uri:None,login_application:None,login_domain:None,call_book,alive,im_replies:Vec::new(),received_replies:Vec::new(),user_read_replies:Vec::new(),send_replies:Vec::new(),relation_requests:BTreeMap::new(),relation_replies:Vec::new() }
    }

    pub fn connection_scope(&self) -> RpcConnectionScope { self.connection.clone() }
    pub(super) fn alive_link(&self)->Arc<super::alive_session::AliveLink>{self.alive.clone()}
    pub fn phase(&self) -> ArcPhase {
        if self.connection.is_open() { self.phase } else { ArcPhase::Closed }
    }
    pub(super) fn is_pending(&self, id: i32) -> bool { self.pending.contains_key(&id) }
    pub(super) fn owner(&self) -> &AttemptOwner { &self.owner }

    /// One explicitly configured lower PacketSender transport per ARC. It only
    /// frames opaque TLS bytes; taking it does not authenticate or grant ready.
    /// Capture errors do not consume this slot, and no current scope is accepted
    /// from a caller who might accidentally bind another session's transport.
    pub fn take_packet_transport(&mut self, route: PacketRoute<'_>) -> Result<OwnedPacketTransport, TransportError> {
        if self.phase() == ArcPhase::Closed { return Err(TransportError::Closed); }
        if self.packet_transport_taken { return Err(TransportError::InvalidPacket); }
        let transport = OwnedPacketTransport::for_arc_session(self.owner.clone(), self.connection.clone(), route)?;
        self.packet_transport_taken = true;
        Ok(transport)
    }

    /// Takes the same one-time transport slot, now with a trusted TLS engine.
    /// Configuration failure emits no TLS/wire data and does not claim auth.
    pub fn take_tls_engine(&mut self, route: PacketRoute<'_>, parameters: TlsParameters<'_>, now: std::time::Instant)
        -> Result<TlsEngine, TlsError> {
        if self.phase() == ArcPhase::Closed { return Err(TlsError::Closed); }
        if self.packet_transport_taken { return Err(TlsError::InvalidConfiguration); }
        let engine = TlsEngine::for_arc_session(self.owner.clone(), self.connection.clone(), route, parameters, now)?;
        self.packet_transport_taken = true;
        Ok(engine)
    }

    /// Claims the one original lower-layer slot BEFORE any Router DNS/IO.
    ///This is not a TLS engine or authentication grant; the prepared native
    ///actor must build its physical CommonPath with this same owned scope.
    pub(super) fn claim_common_transport(&mut self)->Result<(),TransportError>{
        if self.phase()!=ArcPhase::Initial||!self.pending.is_empty()||self.packet_transport_taken{return Err(TransportError::InvalidPacket);}
        self.packet_transport_taken=true;self.common_transport_claimed=true;Ok(())
    }
    pub(super) fn bind_common_identity(&mut self,identity:&[u8])->Result<(),CodecError>{
        if !self.common_transport_claimed||self.phase()!=ArcPhase::Initial||!self.pending.is_empty()||self.common_identity.is_some(){return Err(CodecError::InvalidField);}
        validate_bytes(identity,true)?;self.common_identity=Some(identity.to_vec());Ok(())
    }
    pub(super) fn initial_common_object_is(&self, entry: &[u8]) -> bool {
        self.common_transport_claimed && self.phase() == ArcPhase::Initial && !self.connection.session_revoked()
            && self.pending.is_empty() && self.common_identity.as_deref() == Some(entry)
    }
    /// Original account-level `mainAccount` captured from a matched login reply.
    /// Not a credential and not a routing override.
    pub(super) fn main_account(&self)->Option<&[u8]>{self.main_account.as_deref().map(|value|value.as_slice())}
    /// Account metadata on a Common incarnation must carry the SAME entry
    ///identity that was bound before the physical connection. A caller-supplied
    ///conflicting id is refused instead of being rewritten or duplicated.
    fn account_metadata<'c>(&self,properties:&[RpcProperty<'c>],identity:Option<&'c [u8]>)->Result<Vec<RpcProperty<'c>>,CodecError>{
        let mut result=properties.to_vec();
        if self.common_transport_claimed{
            let identity=identity.ok_or(CodecError::InvalidField)?;
            if properties.iter().any(|p|p.key==b"id"&&p.value!=identity){return Err(CodecError::InvalidField);}
            if !properties.iter().any(|p|p.key==b"id"){result.push(RpcProperty{key:b"id",value:identity});}
        }
        Ok(result)
    }
    /// One tracker per ARC incarnation keeps nested sequences unique and binds
    /// owner/connection at construction, never when a batch arrives.
    pub fn take_hosting_tracker(&mut self) -> Result<HostingRpcTracker, CodecError> {
        if self.phase() == ArcPhase::Closed || self.connection.session_revoked() || self.hosting_tracker_taken { return Err(CodecError::InvalidField); }
        self.hosting_tracker_taken = true;
        Ok(HostingRpcTracker::for_arc_session(self.owner.clone(), self.connection.clone()))
    }

    pub fn incoming_dispatcher(&self, binding: super::rpc_incoming::IncomingBinding<'_>)
        -> Result<super::rpc_incoming::IncomingDispatcher, CodecError> {
        if self.phase() != ArcPhase::Authenticated || self.connection.session_revoked() { return Err(CodecError::InvalidField); }
        super::rpc_incoming::IncomingDispatcher::for_arc_session(self.owner.clone(), self.connection.clone(), binding)
    }

    pub(super) fn native_receiver_scope(&self) -> bool {
        self.common_transport_claimed && self.phase() == ArcPhase::Authenticated && !self.connection.session_revoked()
    }
    pub(super) fn incoming_native_dispatcher(&self, policy: Arc<super::native_receiver::NativeReceiverPolicy>) -> Result<super::rpc_incoming::IncomingDispatcher, CodecError> {
        if !self.native_receiver_scope() { return Err(CodecError::InvalidField); }
        super::rpc_incoming::IncomingDispatcher::for_native_client(self.owner.clone(), self.connection.clone(), policy)
    }
    pub(super) fn native_call_dispatcher(&self, policy: Arc<super::native_receiver::NativeReceiverPolicy>) -> Result<super::call_binding::CallDispatcher, CodecError> {
        if !self.native_receiver_scope() { return Err(CodecError::InvalidField); }
        super::call_binding::CallDispatcher::for_native_client(self.owner.clone(), self.connection.clone(), policy)
    }
    pub(super) fn native_im_binding(&self, policy: Arc<super::native_receiver::NativeReceiverPolicy>) -> Result<Option<Arc<super::im_delivery::ImBinding>>, CodecError> {
        if !self.native_receiver_scope() { return Err(CodecError::InvalidField); }
        if policy.im_messages().is_none() { return Ok(None); }
        let authentication = self.authentication.as_ref().ok_or(CodecError::InvalidField)?;
        super::im_delivery::ImBinding::authenticated(self.owner.clone(),self.connection.clone(),policy,&authentication.user_id,&authentication.selected_session_id).map(Some)
    }
    pub(super) fn native_client_ex_dispatcher(&self, policy: Arc<super::native_receiver::NativeReceiverPolicy>) -> Result<super::rpc_client_ex::ClientExDispatcher, CodecError> {
        if !self.native_receiver_scope() { return Err(CodecError::InvalidField); }
        let authentication = self.authentication.as_ref().ok_or(CodecError::InvalidField)?;
        // ArcProtocol attaches its single captured IM binding to this
        // dispatcher. Do not mint a second SQL receipt epoch for ClientEx.
        super::rpc_client_ex::ClientExDispatcher::for_native_client(self.owner.clone(), self.connection.clone(), policy, &authentication.token)?.with_alive(self.alive.clone())
    }
    pub(super) fn can_arm_native_receivers(&self) -> bool {
        self.common_transport_claimed && self.phase() == ArcPhase::Initial && self.pending.is_empty()
    }

    pub(super) fn client_ex_dispatcher(&self, binding: super::rpc_incoming::IncomingBinding<'_>)
        -> Result<super::rpc_client_ex::ClientExDispatcher, CodecError> {
        if self.phase() != ArcPhase::Authenticated || self.connection.session_revoked() { return Err(CodecError::InvalidField); }
        let authentication = self.authentication.as_ref().ok_or(CodecError::InvalidField)?;
        super::rpc_client_ex::ClientExDispatcher::for_arc_session(self.owner.clone(), self.connection.clone(), binding, &authentication.token)?.with_alive(self.alive.clone())
    }

    pub(super) fn prepare_im_read(&mut self,binding:Arc<super::im_delivery::ImBinding>,query:Arc<super::rpc_im::ImQuery>,gate:Arc<super::im_inbox::ImReceiptGate>,deadline:std::time::Instant)->Result<(i32,RpcBytes),CodecError>{
        let deadline=query.clipped_deadline(deadline);
        if !self.native_receiver_scope()||!binding.matches(&self.owner,&self.connection)||!gate.live()||std::time::Instant::now()>=deadline
            ||query.operation()==super::rpc_im::ImOperation::SetReceived||query.directory_query()&&!binding.directory_queries()||!query.directory_input_matches(&self.connection){return Err(CodecError::InvalidField);}
        if query.buddy_check_query()&&(!binding.policy().buddy_relation_check()||!query.buddy_context_current(&self.owner,&self.connection,&gate)){return Err(CodecError::InvalidField);}
        if query.created_properties_query()&&(!binding.policy().creation_properties()||!query.created_context_current(&self.owner,&self.connection,&gate)){return Err(CodecError::InvalidField);}
        if self.pending.len()>=MAX_MAP_ENTRIES||self.im_reply_count()>=MAX_MAP_ENTRIES{return Err(CodecError::TooLarge);}
        if query.created_properties_query(){return self.prepare_created_properties_read(binding,query,gate,deadline);}
        if query.buddy_check_query(){return self.prepare_buddy_check_read(binding,query,gate,deadline);}
        let auth=self.authentication.as_ref().ok_or(CodecError::InvalidField)?;
        if !binding.authenticates(&auth.user_id,&auth.selected_session_id){return Err(CodecError::InvalidField);}
        let arguments=query.arguments(&auth.user_id)?;let id=self.next_id.ok_or(CodecError::InvalidCallId)?;
        // Native591560 stores the named Agent's original112 field;59994C
        // installs exactly that field as id. #Group is not AccountEntry and is
        // never an endpoint/facet fallback. The token is this matched login.
        let bytes=encode_request(id,&[RpcProperty{key:b"id",value:super::rpc_im::GROUP_OBJECT},RpcProperty{key:b"token",value:&auth.token}],query.method().as_bytes(),arguments.expose_to_transport())?;
        let retained=bytes.expose_to_transport().len().checked_add(query.retained_bytes()).and_then(|n|n.checked_add(64)).ok_or(CodecError::TooLarge)?;
        let budget=self.connection.reserve_native_rpc(retained)?;
        let request=super::rpc_im::ImRequest::original(binding,query.clone(),gate,deadline,id,budget)?;
        self.next_id=id.checked_add(1);self.pending.insert(id,PendingRpc{kind:PendingKind::ImRead,selected_session_id:None,scheduler:None,call:None,im:Some(request),received:None,user_read:None,send:None});Ok((id,bytes))
    }
    fn prepare_buddy_check_read(&mut self,binding:Arc<super::im_delivery::ImBinding>,query:Arc<super::rpc_im::ImQuery>,gate:Arc<super::im_inbox::ImReceiptGate>,deadline:std::time::Instant)->Result<(i32,RpcBytes),CodecError>{
        let super::rpc_im::ImQuery::BuddyCheck{uid,..}=query.as_ref()else{return Err(CodecError::InvalidField);};
        let auth=self.authentication.as_ref().ok_or(CodecError::InvalidField)?;if !binding.authenticates(&auth.user_id,&auth.selected_session_id){return Err(CodecError::InvalidField);}
        let id=self.next_id.ok_or(CodecError::InvalidCallId)?;let method=query.method().as_bytes();let arguments_size=9+uid.len();
        let size=1+4+4+(4+2+4+6)+(4+5+4+auth.token.len())+4+method.len()+4+arguments_size;
        // New query reserves its envelope/body/packet peak before allocation.
        // Use the original request holder, pending limit, deadline and Drop.
        let budget=self.connection.reserve_native_rpc(size.checked_mul(3).and_then(|n|n.checked_add(arguments_size+query.retained_bytes()+512)).ok_or(CodecError::TooLarge)?)?;
        let arguments=query.arguments(&auth.user_id)?;let mut w=super::rpc_stream::Writer::measured(size)?;w.i32(id)?;w.properties(&[RpcProperty{key:b"id",value:super::rpc_im::GROUP_OBJECT},RpcProperty{key:b"token",value:&auth.token}])?;w.bytes(method)?;w.bytes(arguments.expose_to_transport())?;let bytes=w.finish();
        let request=super::rpc_im::ImRequest::original(binding,query,gate,deadline,id,budget)?;
        self.next_id=id.checked_add(1);self.pending.insert(id,PendingRpc{kind:PendingKind::ImRead,selected_session_id:None,scheduler:None,call:None,im:Some(request),received:None,user_read:None,send:None});Ok((id,bytes))
    }
    fn prepare_created_properties_read(&mut self,binding:Arc<super::im_delivery::ImBinding>,query:Arc<super::rpc_im::ImQuery>,gate:Arc<super::im_inbox::ImReceiptGate>,deadline:std::time::Instant)->Result<(i32,RpcBytes),CodecError>{
        let super::rpc_im::ImQuery::CreatedProperties{receipt,..}=query.as_ref()else{return Err(CodecError::InvalidField);};
        let auth=self.authentication.as_ref().ok_or(CodecError::InvalidField)?;if !binding.authenticates(&auth.user_id,&auth.selected_session_id){return Err(CodecError::InvalidField);}
        let id=self.next_id.ok_or(CodecError::InvalidCallId)?;let method=query.method().as_bytes();let arguments_size=17+receipt.group().len();let size=1usize+4+4+(4+2+4+6)+(4+5+4+auth.token.len())+4+method.len()+4+arguments_size;
        let budget=self.connection.reserve_native_rpc(size.checked_mul(3).and_then(|n|n.checked_add(arguments_size+query.retained_bytes()+512)).ok_or(CodecError::TooLarge)?)?;
        let arguments=query.arguments(&auth.user_id)?;let mut w=super::rpc_stream::Writer::measured(size)?;w.i32(id)?;w.properties(&[RpcProperty{key:b"id",value:super::rpc_im::GROUP_OBJECT},RpcProperty{key:b"token",value:&auth.token}])?;w.bytes(method)?;w.bytes(arguments.expose_to_transport())?;let bytes=w.finish();let request=super::rpc_im::ImRequest::original(binding,query,gate,deadline,id,budget)?;
        self.next_id=id.checked_add(1);self.pending.insert(id,PendingRpc{kind:PendingKind::ImRead,selected_session_id:None,scheduler:None,call:None,im:Some(request),received:None,user_read:None,send:None});Ok((id,bytes))
    }
    pub(super) fn pending_created_properties(&self,id:i32)->Option<Arc<super::rpc_im::ImRequest>>{self.pending.get(&id).and_then(|p|p.im.as_ref()).filter(|r|r.query().created_properties_query()).cloned()}
    pub(super) fn pending_buddy_check(&self,id:i32)->Option<Arc<super::rpc_im::ImRequest>>{self.pending.get(&id).and_then(|p|p.im.as_ref()).filter(|r|r.query().buddy_check_query()).cloned()}
    pub(super) fn take_im_replies(&mut self)->Vec<super::rpc_im::OwnedImReply>{std::mem::take(&mut self.im_replies)}
    pub(super) fn retire_im_read(&mut self,id:i32){
        if self.pending.get(&id).is_some_and(|p|matches!(p.kind,PendingKind::ImRead)){self.pending.remove(&id);}
    }

    pub fn incoming_call_dispatcher(&self,binding:super::call_binding::CallIncomingBinding<'_>)
        ->Result<super::call_binding::CallDispatcher,CodecError>{
        if self.phase()!=ArcPhase::Authenticated || self.connection.session_revoked(){return Err(CodecError::InvalidField);}
        super::call_binding::CallDispatcher::for_arc_session(self.owner.clone(),self.connection.clone(),binding)
    }

    pub(super) fn configure_call_control(&mut self,routing:&[RpcProperty<'_>])->Result<(),CodecError>{
        if self.phase()!=ArcPhase::Authenticated || self.connection.session_revoked(){return Err(CodecError::InvalidField);}
        self.call_book.configure(routing)
    }
    pub(super) fn configure_native_call_control(&mut self)->Result<(),CodecError>{
        if self.phase()!=ArcPhase::Authenticated||!self.common_transport_claimed||self.connection.session_revoked(){return Err(CodecError::InvalidField);}
        self.call_book.configure_native()
    }
    pub(super) fn register_call_notice(&mut self,notice:&OwnedCallNotice)->Result<Option<CallControlTicket>,CodecError>{
        if self.phase()!=ArcPhase::Authenticated||!notice.matches(&self.owner,&self.connection){return Err(CodecError::InvalidField);}
        if self.call_book.is_configured(){self.call_book.register(notice)}else{Ok(None)}
    }
    pub(super) fn call_acknowledged(&mut self,ticket:&CallControlTicket,accepted:bool)->Result<(),CodecError>{self.call_book.acknowledged(ticket,accepted)}
    pub(super) fn call_acknowledgement_ready(&self,ticket:&CallControlTicket)->bool{self.call_book.acknowledgement_ready(ticket)}
    pub(super) fn prepare_call(&mut self,ticket:&CallControlTicket,operation:CallOperation,properties:&[RpcProperty<'_>])->Result<(i32,RpcBytes),CodecError>{
        if self.phase()!=ArcPhase::Authenticated || self.connection.session_revoked() || !ticket.matches(&self.owner,&self.connection){return Err(CodecError::InvalidField);}
        if self.pending.len()>=MAX_MAP_ENTRIES{return Err(CodecError::TooLarge);}
        let id=self.next_id.ok_or(CodecError::InvalidCallId)?;let arguments=self.call_book.arguments(ticket,operation,properties)?;
        let bytes={
            let mut metadata=self.call_book.prepare(ticket,operation)?;let auth=self.authentication.as_ref().ok_or(CodecError::InvalidField)?;
            metadata.push(RpcProperty{key:b"token",value:&auth.token});encode_request(id,&metadata,operation.method().as_bytes(),arguments.expose_to_transport())?
        };
        self.next_id=id.checked_add(1);
        self.pending.insert(id,PendingRpc{kind:PendingKind::Call,selected_session_id:None,scheduler:None,call:Some(PendingCall{ticket:ticket.captured_copy(),operation}),im:None,received:None,user_read:None,send:None});
        if let Err(error)=self.call_book.submitted(ticket,operation){self.pending.remove(&id);return Err(error);}
        Ok((id,bytes))
    }

    /// Enable exactly one owned scheduler before any raw swap submission. The
    /// nonzero incarnation is generated/imported locally, never a credential or
    /// endpoint default. Configuring this engine performs no network operation.
    pub fn take_batch_scheduler(&mut self, incarnation: u32) -> Result<BatchScheduler, BatchError> {
        if self.phase() != ArcPhase::Authenticated || self.connection.session_revoked() || self.batch_scheduler_taken
            || self.pending.values().any(|p| matches!(p.kind, PendingKind::Swap)) { return Err(BatchError::Scope); }
        let scheduler = BatchScheduler::for_arc_session(self.owner.clone(), self.connection.clone(), incarnation)?;
        self.batch_scheduler_taken = true;
        Ok(scheduler)
    }

    fn allocate(&mut self, metadata: &[RpcProperty<'_>], method: &[u8], arguments: &[u8],
        pending: PendingRpc) -> Result<(i32, RpcBytes), CodecError> {
        if self.phase() == ArcPhase::Closed || self.connection.session_revoked() { return Err(CodecError::InvalidField); }
        if self.pending.len() >= MAX_MAP_ENTRIES { return Err(CodecError::TooLarge); }
        let id = self.next_id.ok_or(CodecError::InvalidCallId)?;
        let metadata=self.account_metadata(metadata,self.common_identity.as_deref())?;
        let bytes = encode_request(id, &metadata, method, arguments)?;
        self.next_id = id.checked_add(1);
        self.pending.insert(id, pending);
        Ok((id, bytes))
    }

    /// Must still travel over the verified trusted lower-layer connection.
    /// Routing keys id/domain/__magic are supplied, not parsed/derived here.
    pub fn prepare_bootstrap(&mut self, application_key: &[u8], routing: &[RpcProperty<'_>])
        -> Result<(i32, RpcBytes), CodecError> {
        if self.phase != ArcPhase::Initial || !self.pending.is_empty() { return Err(CodecError::InvalidField); }
        reject_auth_keys(routing)?;
        let arguments = encode_get_app_configs(application_key)?;
        self.allocate(routing, GET_APP_CONFIGS_METHOD.as_bytes(), arguments.expose_to_transport(),
            PendingRpc { kind: PendingKind::Bootstrap, selected_session_id: None, scheduler: None,call:None,im:None,received:None,user_read:None,send:None })
    }

    /// The imported phone token is per-call metadata `pwd`, not a method string
    /// and not SipPwd. client-properties are copied, then native keys override.
    /// ForceFlag=1 is explicitly rejected: do not inherit Android's forced
    /// takeover just because its DEX uses Mtc_CliDbSetForceLogin(true).
    pub fn prepare_login(&mut self, inputs: ArcLoginInputs<'_>, routing: &[RpcProperty<'_>])
        -> Result<(i32, RpcBytes), CodecError> {
        if self.phase != ArcPhase::Initial || !self.pending.is_empty() { return Err(CodecError::InvalidField); }
        reject_auth_keys(routing)?;
        validate_bytes(inputs.typed_identity, true)?;
        validate_bytes(inputs.domain_name, true)?;
        validate_bytes(inputs.selected_session_id, true)?;
        if inputs.selected_session_id.len() > 127 { return Err(CodecError::TooLarge); }
        validate_bytes(inputs.phone_login_token, true)?;
        validate_bytes(inputs.application_key, true)?;
        validate_bytes(inputs.domain_id, true)?;
        validate_bytes(inputs.application_id, true)?;
        validate_bytes(inputs.device_info_cc, false)?;
        validate_properties(inputs.client_properties)?;
        if inputs.client_properties.iter().any(|field| {
            (field.key == b"ForceFlag" && field.value != b"0") || field.key == b"pwd" || field.key == b"token"
        }) { return Err(CodecError::InvalidField); }
        let identity = normalize_session_identity(inputs.typed_identity, inputs.domain_name)?;
        let mut properties = inputs.client_properties.to_vec();
        if !properties.iter().any(|field| field.key == b"ForceFlag") {
            properties.push(RpcProperty { key: b"ForceFlag", value: b"0" });
        }
        for (key, value) in [(b"__appKey".as_slice(), inputs.application_key),
            (b"__domain".as_slice(), inputs.domain_id), (b"__app".as_slice(), inputs.application_id),
            (b"DeviceInfo.CC".as_slice(), inputs.device_info_cc)] {
            properties.retain(|field| field.key != key);
            properties.push(RpcProperty { key, value });
        }
        let arguments = encode_login_session(identity.expose_to_backend(), inputs.selected_session_id, &properties)?;
        let mut metadata = routing.to_vec();
        metadata.push(RpcProperty { key: b"pwd", value: inputs.phone_login_token });
        let selected_session_id = inputs.selected_session_id.to_vec();
        let prepared = self.allocate(&metadata, LOGIN_SESSION_METHOD.as_bytes(), arguments.expose_to_transport(),
            PendingRpc { kind: PendingKind::Login, selected_session_id: Some(selected_session_id), scheduler: None,call:None,im:None,received:None,user_read:None,send:None })?;
        // Original58F6F8 prepares ClientI+2080 from the exact normalized request
        // identity. This remains DATA until the same native login is matched.
        self.login_uri=Some(Zeroizing::new(identity.expose_to_backend().to_vec()));
        self.login_application=Some(Zeroizing::new(inputs.application_id.to_vec()));self.login_domain=Some(Zeroizing::new(inputs.domain_id.to_vec()));
        self.phase = ArcPhase::LoginPending;
        Ok(prepared)
    }

    /// Submit on ORIGINAL authenticated user/selected session/auth token only.
    /// Preparing a valid logout retires other pending operations without reusing
    /// IDs; invalid input must leave authentication and pending state untouched.
    pub fn prepare_logout(&mut self, routing: &[RpcProperty<'_>]) -> Result<(i32, RpcBytes), CodecError> {
        if self.phase() != ArcPhase::Authenticated || self.connection.session_revoked() { return Err(CodecError::InvalidField); }
        reject_auth_keys(routing)?;
        let auth = self.authentication.as_ref().ok_or(CodecError::InvalidField)?;
        let arguments = encode_logout_session(&auth.user_id, &auth.selected_session_id)?;
        let mut metadata = self.account_metadata(routing,self.common_identity.as_deref())?; metadata.push(RpcProperty { key: b"token", value: &auth.token });
        let bytes = encode_request(self.next_id.ok_or(CodecError::InvalidCallId)?, &metadata, LOGOUT_SESSION_METHOD.as_bytes(), arguments.expose_to_transport())?;
        let id = self.next_id.ok_or(CodecError::InvalidCallId)?;
        self.next_id = id.checked_add(1); self.pending.clear();self.call_book.close();self.alive.close();
        self.pending.insert(id, PendingRpc { kind: PendingKind::Logout, selected_session_id: None, scheduler: None,call:None,im:None,received:None,user_read:None,send:None });
        self.im_replies.clear();self.received_replies.clear();self.user_read_replies.clear();self.send_replies.clear();
        self.retire_alias_source();
        self.phase = ArcPhase::LogoutPending; Ok((id, bytes))
    }

    pub fn prepare_swap_calls(&mut self, payload: &BatchPayload<'_>, routing: &[RpcProperty<'_>])
        -> Result<(i32, RpcBytes), CodecError> {
        if self.batch_scheduler_taken { return Err(CodecError::InvalidField); }
        self.prepare_swap(payload, routing, None)
    }

    pub fn prepare_scheduled_swap(&mut self, batch: &ScheduledBatch, routing: &[RpcProperty<'_>])
        -> Result<(i32, RpcBytes), CodecError> {
        if !self.batch_scheduler_taken || !batch.matches(&self.owner, &self.connection) || batch.is_encoded() {
            return Err(CodecError::InvalidField);
        }
        let result = if batch.has_client_reads() {
            self.prepare_swap_encoded(&batch.payload(), routing, Some(batch.identity()), true)?
        } else { self.prepare_swap(&batch.payload(), routing, Some(batch.identity()))? };
        batch.mark_encoded();
        Ok(result)
    }

    fn prepare_swap(&mut self, payload: &BatchPayload<'_>, routing: &[RpcProperty<'_>], scheduler: Option<Arc<()>>)
        -> Result<(i32, RpcBytes), CodecError> {
        self.prepare_swap_encoded(payload, routing, scheduler, false)
    }
    fn prepare_swap_encoded(&mut self, payload: &BatchPayload<'_>, routing: &[RpcProperty<'_>], scheduler: Option<Arc<()>>, measured_client: bool)
        -> Result<(i32, RpcBytes), CodecError> {
        if self.phase() != ArcPhase::Authenticated || self.connection.session_revoked() { return Err(CodecError::InvalidField); }
        if scheduler.is_some() && payload.fields[0] == 0 { return Err(CodecError::InvalidField); }
        reject_auth_keys(routing)?;
        let auth = self.authentication.as_ref().ok_or(CodecError::InvalidField)?;
        let arguments = if measured_client { super::client_user_entry_encoding::encode_swap_calls(&auth.user_id, &auth.selected_session_id, payload)? }
            else { encode_swap_calls(&auth.user_id, &auth.selected_session_id, payload)? };
        let mut metadata = self.account_metadata(routing,self.common_identity.as_deref())?;
        metadata.push(RpcProperty { key: b"token", value: &auth.token });
        let id = self.next_id.ok_or(CodecError::InvalidCallId)?;
        if self.pending.len() >= MAX_MAP_ENTRIES { return Err(CodecError::TooLarge); }
        let bytes = if measured_client { super::client_user_entry_encoding::encode_request(id, &metadata, SWAP_CALLS_METHOD.as_bytes(), arguments.expose_to_transport())? }
            else { encode_request(id, &metadata, SWAP_CALLS_METHOD.as_bytes(), arguments.expose_to_transport())? };
        self.next_id = id.checked_add(1);
        self.pending.insert(id, PendingRpc { kind: PendingKind::Swap, selected_session_id: None, scheduler,call:None,im:None,received:None,user_read:None,send:None });
        Ok((id, bytes))
    }

    /// 用本次原生 UID/selector/token 在原账号连接取件；不读取导入 token 或
    /// caller 身份，不替换路由。一次只允许一页，消费前不提交下一位置。
    pub(super) fn prepare_offline(&mut self, position: i64, routing: &[RpcProperty<'_>]) -> Result<(i32, RpcBytes), CodecError> {
        if self.phase() != ArcPhase::Authenticated || self.connection.session_revoked() || self.pending.values().any(|pending| matches!(pending.kind, PendingKind::Offline { .. })) {
            return Err(CodecError::InvalidField);
        }
        reject_auth_keys(routing)?;
        if self.pending.len() >= MAX_MAP_ENTRIES { return Err(CodecError::TooLarge); }
        let id = self.next_id.ok_or(CodecError::InvalidCallId)?;
        let auth = self.authentication.as_ref().ok_or(CodecError::InvalidField)?;
        let arguments = super::rpc_offline::encode_get_offline(&auth.user_id, &auth.selected_session_id, position)?;
        let mut metadata = self.account_metadata(routing, self.common_identity.as_deref())?;
        metadata.push(RpcProperty { key: b"token", value: &auth.token });
        let bytes = encode_request(id, &metadata, super::rpc_offline::GET_OFFLINE_METHOD.as_bytes(), arguments.expose_to_transport())?;
        self.next_id = id.checked_add(1);
        self.pending.insert(id, PendingRpc { kind: PendingKind::Offline { position }, selected_session_id: None, scheduler: None, call: None, im:None,received:None,user_read:None,send:None });
        Ok((id, bytes))
    }

    /// Retire timeouts explicitly. A submitted login may have changed remote
    /// state, so cancelling it closes this incarnation rather than reopening it.
    pub fn retire_request(&mut self, id: i32) {
        self.relation_requests.remove(&id);
        if self.pending.remove(&id).is_some_and(|pending| matches!(pending.kind, PendingKind::Login | PendingKind::Logout)) {
            self.close();
        }
    }

    pub fn close(&mut self) {
        self.retire_alias_source();
        self.phase = ArcPhase::Closed;
        self.connection.close();
        self.authentication = None;
        if let Some(identity)=&mut self.common_identity{identity.zeroize();}self.common_identity=None;
        if let Some(account)=&mut self.main_account{account.zeroize();}self.main_account=None;
        if let Some(uri)=&mut self.login_uri{uri.zeroize();}self.login_uri=None;
        if let Some(app)=&mut self.login_application{app.zeroize();}self.login_application=None;if let Some(domain)=&mut self.login_domain{domain.zeroize();}self.login_domain=None;
        self.pending.clear();self.im_replies.clear();self.received_replies.clear();self.user_read_replies.clear();self.send_replies.clear();self.relation_requests.clear();self.relation_replies.clear();self.call_book.close();self.alive.close();
    }

    pub fn accepts_scope(&self, owner: &AttemptOwner, connection: &RpcConnectionScope) -> bool {
        self.phase != ArcPhase::Closed && &self.owner == owner
            && self.connection.matches(connection) && self.connection.is_open() && !self.connection.session_revoked()
    }

    fn failure(&mut self) -> ArcReply<'static> {
        self.close();
        ArcReply::Failure(OwnedRpcCallback { owner: self.owner.clone(),
            callback: Callback::Failure(BackendFailure::AuthenticationRejected) })
    }

    /// Caller delivers already-authenticated, demultiplexed reply bytes. Only a
    /// successful matched login emits SdkLogin, never hosting/channels readiness.
    /// A failed/false batch emits no nested results and closes this auth scope.
    pub fn on_reply<'a>(&mut self, owner: &AttemptOwner, connection: &RpcConnectionScope, bytes: &'a [u8])
        -> Result<Option<ArcReply<'a>>, CodecError> {
        if !self.accepts_scope(owner, connection) { return Ok(None); }
        let reply = match decode_reply(bytes) {
            Ok(reply) => reply,
            Err(error) => { self.close(); return Err(error); }
        };
        let Some(mut pending) = self.pending.remove(&reply.call_id) else { return Ok(None); };
        let result = match pending.kind {
            PendingKind::RelationUpdate=>{self.captured_relation_reply(reply.call_id,owner,connection,reply.result_code,reply.result_stream)?;return Ok(None);},
            PendingKind::ImRead=>{
                let Some(request)=pending.im.take()else{self.close();return Err(CodecError::InvalidField);};
                // A fully submitted READ has no durable remote write to
                // replay. Late/cancelled interest is retired, not rebound or
                // allowed to break otherwise healthy SDK logout. No read data
                // escapes; write operations do not use this branch.
                if self.phase()!=ArcPhase::Authenticated||!request.matches(owner,connection){return Ok(None);}
                let result=match super::rpc_im::OwnedImReply::original(request,reply.result_code,reply.result_stream){Ok(result)=>result,Err(error)=>{self.close();return Err(error);}};
                let retained=self.im_reply_bytes();
                if self.im_reply_count()>=MAX_MAP_ENTRIES||retained.checked_add(result.retained_bytes()).is_none_or(|n|n>super::rpc_stream::MAX_STREAM_BYTES){self.close();return Err(CodecError::TooLarge);}
                self.im_replies.push(result);return Ok(None);
            },
            PendingKind::ImWrite=>{
                let Some(request)=pending.received.take()else{self.close();return Err(CodecError::InvalidField);};
                self.captured_received_reply(request,owner,connection,reply.result_code,reply.result_stream)?;return Ok(None);
            },
            PendingKind::UserRead=>{
                let Some(request)=pending.user_read.take()else{self.close();return Err(CodecError::InvalidField);};
                self.captured_user_read_reply(request,owner,connection,reply.result_code,reply.result_stream)?;return Ok(None);
            },
            PendingKind::ImSend=>{let Some(request)=pending.send.take()else{self.close();return Err(CodecError::InvalidField);};self.captured_im_send_reply(request,owner,connection,reply.result_code,reply.result_stream)?;return Ok(None);},
            PendingKind::Offline { position } => {
                if self.phase() != ArcPhase::Authenticated || reply.result_code != 0 { self.close(); return Err(CodecError::RemoteFailure); }
                let auth = self.authentication.as_ref().ok_or(CodecError::InvalidField)?;
                match super::rpc_offline::OwnedOfflinePage::original(self.owner.clone(), self.connection.clone(), reply.call_id, position,
                    &auth.user_id, &auth.selected_session_id, self.common_identity.as_deref(), reply.result_stream) {
                    Ok(page) => ArcReply::Offline(page),
                    Err(error) => { self.close(); return Err(error); }
                }
            }
            PendingKind::Call=>{
                let Some(call)=pending.call.take()else{self.close();return Err(CodecError::InvalidField);};
                let material=match decode_operation_result(call.operation,reply.result_code,reply.result_stream){
                    Ok(value)=>Some(value),Err(CodecError::RemoteFailure)=>None,Err(error)=>{self.close();return Err(error);}
                };
                let accepted=material.as_ref().is_some_and(|value|value.accepted);
                let valid=self.call_book.result(&call.ticket,call.operation,accepted);
                let properties=material.as_ref().map_or(&[][..],|value|value.properties.as_slice());
                ArcReply::Call(OwnedCallOperationReply::original(self.owner.clone(),self.connection.clone(),reply.call_id,call.ticket,call.operation,accepted,valid,properties)?)
            }
            PendingKind::Bootstrap => match decode_get_app_configs_result(reply.result_code, reply.result_stream) {
                Ok(result) => ArcReply::Bootstrap(OwnedBootstrapReply { owner: self.owner.clone(), connection: self.connection.clone(),
                    call_id: reply.call_id, properties: result.properties.iter().map(|p| (p.key.to_vec(), p.value.to_vec())).collect(),
                    account_entry: result.account_entry.to_vec(), account_alive: result.account_alive.to_vec(), user_entry: result.user_entry.to_vec(),
                    footer_properties: result.footer.properties.iter().map(|p| (p.key.to_vec(), p.value.to_vec())).collect() }),
                Err(_) => self.failure(),
            },
            PendingKind::Login => match decode_login_session_result(reply.result_code, reply.result_stream) {
                Ok(result) if self.phase == ArcPhase::LoginPending => {
                    // Native __adjustOutParams treats mainAccountServer as the
                    // loginSessionAgent identity: a changed value makes the
                    // original client CREATE A NEW agent. This single-incarnation
                    // session can only continue on the identity bound before the
                    // transport existed, so anything else is refused here rather
                    // than silently ignored or rewritten.
                    if let Some(server) = result.main_account_server {
                        if self.common_identity.as_deref() != Some(server) { return Ok(Some(self.failure())); }
                    }
                    if let Some(account) = result.main_account { self.main_account = Some(Zeroizing::new(account.to_vec())); }
                    let Some(selected_session_id) = pending.selected_session_id.take() else { return Ok(Some(self.failure())); };
                    self.alive.bind_authenticated(&self.owner,&self.connection,result.user_id,&selected_session_id,result.session_token,self.main_account.as_deref().map(|v|v.as_slice()))?;
                    self.authentication = Some(ArcAuthentication { user_id: result.user_id.to_vec(),
                        selected_session_id, token: result.session_token.to_vec() });
                    self.phase = ArcPhase::Authenticated;
                    self.observe_alias_properties(&result.properties);
                    ArcReply::Login(OwnedRpcCallback { owner: self.owner.clone(), callback: Callback::SdkLogin { success: true } })
                }
                _ => self.failure(),
            },
            PendingKind::Logout => match decode_logout_result(reply.result_code, reply.result_stream) {
                Ok(result) if self.phase == ArcPhase::LogoutPending => {
                    self.authentication = None; self.phase = ArcPhase::LoggedOut;
                    ArcReply::Logout(OwnedLogoutReply { owner: self.owner.clone(), connection: self.connection.clone(), call_id: reply.call_id, accepted: result.accepted })
                }
                _ => self.failure(),
            },
            PendingKind::Swap => match decode_swap_calls_reply(reply.result_code, reply.result_stream) {
                Ok(result) if result.success => {
                    // Preserve the original weak source until its scheduler
                    // validates epoch/ACK before observing this response's patch.
                    ArcReply::Swap(OwnedBatchReply {
                        owner: self.owner.clone(), connection: self.connection.clone(), call_id: reply.call_id, reply: result,
                        scheduler: pending.scheduler.take(), alias_source: self.alias_source.clone(),
                    })
                },
                _ => self.failure(),
            },
        };
        Ok(Some(result))
    }
}

impl Drop for ArcRpcSession {
    fn drop(&mut self) { self.close(); }
}

fn validate_bytes(bytes: &[u8], required: bool) -> Result<(), CodecError> {
    if (required && bytes.is_empty()) || bytes.iter().any(|byte| byte.is_ascii_control())
        || bytes.windows(4).any(|value| value == b"ENC(") { return Err(CodecError::InvalidField); }
    if bytes.len() > MAX_FIELD_BYTES { return Err(CodecError::TooLarge); }
    Ok(())
}

fn validate_properties(properties: &[RpcProperty<'_>]) -> Result<(), CodecError> {
    if properties.len() > MAX_MAP_ENTRIES { return Err(CodecError::TooLarge); }
    for (index, field) in properties.iter().enumerate() {
        if field.key.len() > MAX_FIELD_BYTES || field.value.len() > MAX_FIELD_BYTES { return Err(CodecError::TooLarge); }
        if properties[..index].iter().any(|previous| previous.key == field.key) { return Err(CodecError::DuplicateKey); }
    }
    Ok(())
}

fn reject_auth_keys(properties: &[RpcProperty<'_>]) -> Result<(), CodecError> {
    validate_properties(properties)?;
    if properties.iter().any(|field| field.key == b"pwd" || field.key == b"token") {
        return Err(CodecError::InvalidField);
    }
    Ok(())
}

#[cfg(test)]
#[path = "rpc_offline_session_tests.rs"]
mod offline_tests;

#[path="rpc_im_received_session.rs"]
mod received;
#[path="rpc_user_read_session.rs"]
mod user_read;
#[path="rpc_im_send_session.rs"]
mod im_send;
#[path="user_entry_auth.rs"]
mod user_entry_auth;
pub(super) use user_entry_auth::UserEntryAuth;
#[path="rpc_client_user_entry_session.rs"]
mod client_user_entry;
#[cfg(test)]
#[path = "arc_session_tests.rs"]
mod tests;
