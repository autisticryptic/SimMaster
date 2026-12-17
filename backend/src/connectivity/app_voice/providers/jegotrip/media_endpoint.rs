//! Original CallEx Accept -> separately bound native Media Endpoint session.
//! Neither a parsed map nor a true CallEx result alone grants an audio socket.
//! Direct references use an explicitly imported, independent TLS anchor. The
//! original call, account scope, media scope, trust and RPC sequence are retained.
use super::{
    call_control::{CallControlTicket,OwnedCallOperationReply,validate_routing},
    legacy_config::{ConfigDecodeKey,decode_configuration}, object_reference::{parse_object_reference, ObjectReference, ReferenceTarget, ReferenceEndpoint},
    rpc_calls::CallOperation,rpc_envelope::{decode_reply,encode_request},
    rpc_endpoint::{EndpointConnectInputs,decode_endpoint_connect_result,encode_endpoint_connect,CONNECT_ENDPOINT_METHOD},
    rpc_pending::RpcConnectionScope,rpc_stream::{CodecError,RpcBytes,RpcProperty,MAX_STREAM_BYTES},
    runtime_connector::{ConnectionInput,validate_explicit_profile}, runtime_provision::AccountTrust,
    session::AttemptOwner,
};
use std::{fmt,sync::Arc,time::Duration};
use zeroize::Zeroizing;

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum MediaError{Scope,Configuration,UnsupportedReference,MissingProperty,Protocol,Rejected,Timeout,Io,Closed,Backpressure,AlreadyStarted,VirtualRoute,DirectRejected}
impl MediaError{pub fn code(self)->&'static str{match self{
    Self::Scope=>"jegotrip_media_scope_invalid",Self::Configuration=>"jegotrip_media_configuration_invalid",
    Self::UnsupportedReference=>"jegotrip_media_reference_unsupported",Self::MissingProperty=>"jegotrip_media_property_missing",
    Self::VirtualRoute=>"jegotrip_media_virtual_route",Self::DirectRejected=>"jegotrip_media_direct_rejected",
    Self::Protocol=>"jegotrip_media_protocol_invalid",Self::Rejected=>"jegotrip_media_endpoint_rejected",
    Self::Timeout=>"jegotrip_media_deadline_expired",Self::Io=>"jegotrip_media_io_failed",
    Self::Closed=>"jegotrip_media_closed",Self::Backpressure=>"jegotrip_media_backpressure",Self::AlreadyStarted=>"jegotrip_media_already_started",
}}}
struct Property{key:Zeroizing<Vec<u8>>,value:Zeroizing<Vec<u8>>}
fn properties(input:&[RpcProperty<'_>])->Result<Vec<Property>,MediaError>{
    // The codec checks native map/set/stream bounds before ownership transfer.
    let mut writer=super::rpc_stream::Writer::new();writer.properties(input).map_err(|_|MediaError::Configuration)?;
    Ok(input.iter().map(|p|Property{key:Zeroizing::new(p.key.to_vec()),value:Zeroizing::new(p.value.to_vec())}).collect())
}
fn borrowed(input:&[Property])->Vec<RpcProperty<'_>>{input.iter().map(|p|RpcProperty{key:&p.key,value:&p.value}).collect()}

pub struct MediaEndpointProfileInputs<'a>{
    pub trust:Arc<AccountTrust>,pub routing:&'a[RpcProperty<'a>],
    pub features:&'a[&'a[u8]],pub properties:&'a[RpcProperty<'a>],
    pub reference_decode_key:Option<ConfigDecodeKey>,
    pub handshake_timeout:Duration,pub partial_timeout:Duration,pub io_timeout:Duration,pub rpc_timeout:Duration,
}
impl fmt::Debug for MediaEndpointProfileInputs<'_>{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("MediaEndpointProfileInputs(<redacted>)")}}
pub struct MediaEndpointProfile{
    trust:Arc<AccountTrust>,routing:Vec<Property>,features:Vec<Zeroizing<Vec<u8>>>,properties:Vec<Property>,
    key:Option<ConfigDecodeKey>,pub(super) handshake_timeout:Duration,pub(super) partial_timeout:Duration,
    pub(super) io_timeout:Duration,pub(super) rpc_timeout:Duration,
}
impl fmt::Debug for MediaEndpointProfile{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("MediaEndpointProfile(<redacted>)")}}
impl MediaEndpointProfile{
    pub fn supplied(input:MediaEndpointProfileInputs<'_>)->Result<Self,MediaError>{
        validate_routing(input.routing).map_err(|_|MediaError::Configuration)?;
        if input.properties.iter().any(|p|matches!(p.key,b"Client.ArcPort"|b"pwd"|b"token")){return Err(MediaError::Configuration);}
        for(timeout,max)in [(input.handshake_timeout,30),(input.partial_timeout,30),(input.io_timeout,30),(input.rpc_timeout,60)]{
            if timeout.is_zero()||timeout>Duration::from_secs(max){return Err(MediaError::Configuration);}
        }
        let encoded=encode_endpoint_connect(EndpointConnectInputs{content:b"bound-check",features:input.features,properties:input.properties}).map_err(|_|MediaError::Configuration)?;
        let routing=properties(input.routing)?;
        let total=encoded.expose_to_transport().len()+input.routing.iter().map(|p|p.key.len()+p.value.len()).sum::<usize>()
            +input.trust.authority().len()+input.trust.root_der_base64().len();
        if total>MAX_STREAM_BYTES{return Err(MediaError::Configuration);}
        Ok(Self{trust:input.trust,routing,features:input.features.iter().map(|p|Zeroizing::new(p.to_vec())).collect(),
            properties:properties(input.properties)?,key:input.reference_decode_key,
            handshake_timeout:input.handshake_timeout,partial_timeout:input.partial_timeout,io_timeout:input.io_timeout,rpc_timeout:input.rpc_timeout})
    }
}

/// An SARC coordinate is only meaningful within the trusted Router. It must
/// never be interpreted as an IP address, a DNS name or an OS socket port.
pub(super) struct VirtualRoute(ObjectReference);
impl VirtualRoute {
    pub(super) fn parse(raw: &[u8]) -> Result<Self, MediaError> {
        let fail = MediaError::UnsupportedReference;
        let reference = parse_object_reference(raw).map_err(|_| fail)?;
        let ReferenceTarget::Direct(endpoints) = reference.target() else { return Err(fail); };
        let [peer] = endpoints.as_slice() else { return Err(fail); };
        if reference.components().len() != 1 || reference.identity().len() > 256 || peer.scheme() != b"sarc"
            || !reference.identity().iter().all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'#' | b'.' | b'-' | b'_'))
            || !peer.host().iter().all(u8::is_ascii_digit) || peer.host().starts_with(b"0")
            || peer.router_host().is_err() || reference.encode_native().map_err(|_| fail)?.expose_to_backend() != raw {
            return Err(fail);
        }
        Ok(Self(reference))
    }
    pub(super) fn endpoint(&self) -> &ReferenceEndpoint {
        let ReferenceTarget::Direct(endpoints) = self.0.target() else { unreachable!() };
        &endpoints[0]
    }
    pub(super) fn identity(&self) -> &[u8] { self.0.identity() }
    pub(super) fn raw(&self) -> &[u8] { self.0.original_factory_input() }
}
fn accept_fields<'a>(data: &[RpcProperty<'a>]) -> Result<(&'a [u8], &'a [u8]), MediaError> {
    let field = |key: &[u8]| data.iter().find(|p| p.key == key).map(|p| p.value);
    let get = |name: &[u8]| {
        let alternate = match name {
            b"endpoint" => field(b"calleeEp"),
            b"content" => field(b"rtpGateway.cp"),
            _ => return Err(MediaError::MissingProperty),
        };
        let primary = field(name);
        match (primary.filter(|v| !v.is_empty()), alternate.filter(|v| !v.is_empty())) {
            (Some(a), Some(b)) if a != b => Err(MediaError::Protocol),
            (Some(a), _) | (_, Some(a)) => Ok(a),
            _ => primary.or(alternate).ok_or(MediaError::MissingProperty),
        }
    };
    Ok((get(b"endpoint")?, get(b"content")?))
}

/// Prepared from a matched local Accept or the original remote answer to a
/// confirmed create. Destination is bound before connect.
/// This is a new PHYSICAL media session: its own request sequence cannot collide
/// with the account ARC connection's existing shared pending allocator.
pub(super) struct MediaEndpointPlan{
    owner:AttemptOwner,ticket:CallControlTicket,scope:RpcConnectionScope,profile:Arc<MediaEndpointProfile>,
    reference:Zeroizing<String>,request:Option<RpcBytes>,id:i32,pending:bool,mpath:bool,
    routed: Option<(VirtualRoute, Zeroizing<Vec<u8>>)>,
}
impl fmt::Debug for MediaEndpointPlan{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("MediaEndpointPlan(<redacted>)")}}
impl Drop for MediaEndpointPlan{fn drop(&mut self){self.scope.close();}}
impl MediaEndpointPlan{
    pub(super) fn prepare_routed(reply:&OwnedCallOperationReply, ticket:&CallControlTicket,
        profile:Arc<MediaEndpointProfile>) -> Result<Self,MediaError> {
        let owner = ticket.owner();
        let account = ticket.connection_scope();
        if ticket.outbound() || !ticket.is_live() || !reply.original_call(ticket) || reply.operation() != CallOperation::Accept
            || !reply.accepted() || reply.native_id() != ticket.native_id() { return Err(MediaError::Scope); }
        let data = reply.properties_for(owner, &account).ok_or(MediaError::Scope)?;
        Self::routed(ticket, profile, &data)
    }
    pub(super) fn for_remote_answer(answer: &super::call_control::RemoteAnswer, ticket: &CallControlTicket,
        offer: &super::native_audio_sdp::PlainAudioOffer, profile: Arc<MediaEndpointProfile>, content_direct: bool)
        -> Result<(Self, super::native_audio_sdp::PlainAudioOffer), MediaError> {
        let selected = offer.remote_answer(answer, ticket)?;
        let data = answer.properties_for(ticket).ok_or(MediaError::Scope)?;
        let plan = if content_direct { Self::routed(ticket, profile, &data)? }
            else { Self::physical(ticket, RpcConnectionScope::fresh(), profile, None, &data)? };
        Ok((plan, selected))
    }
    fn routed(ticket: &CallControlTicket, profile: Arc<MediaEndpointProfile>, data: &[RpcProperty<'_>]) -> Result<Self, MediaError> {
        let owner = ticket.owner();
        let (endpoint, content) = accept_fields(data)?;
        if content.is_empty() { return Err(MediaError::MissingProperty); }
        let decoded = decode_configuration(endpoint, profile.key.as_ref()).map_err(|_| MediaError::UnsupportedReference)?;
        let route = VirtualRoute::parse(decoded.expose_to_backend())?;
        if !ticket.begin_media() { return Err(MediaError::AlreadyStarted); }
        Ok(Self { owner:owner.clone(), ticket:ticket.captured_copy(), scope:RpcConnectionScope::fresh(), profile,
            reference: Zeroizing::new(String::new()), request:None, id:1, pending:true, mpath:false,
            routed:Some((route, Zeroizing::new(content.to_vec()))) })
    }
    pub(super) fn virtual_route(&self) -> Option<&VirtualRoute> { self.routed.as_ref().map(|(r,_)| r) }
    pub(super) fn routed_request(&self, port:u16) -> Result<RpcBytes,MediaError> {
        let (route, content) = self.routed.as_ref().ok_or(MediaError::Configuration)?;
        if !self.live() || !self.pending || port == 0 { return Err(MediaError::Scope); }
        let port = port.to_string();
        let args = encode_endpoint_connect(EndpointConnectInputs { content, features:&[],
            properties:&[RpcProperty { key:b"Client.ArcPort", value:port.as_bytes() }] }).map_err(|_| MediaError::Configuration)?;
        encode_request(self.id, &[RpcProperty { key:b"id",value:route.identity() }], CONNECT_ENDPOINT_METHOD.as_bytes(),
            args.expose_to_transport()).map_err(|_| MediaError::Protocol)
    }
    /// Production creates the physical destination internally. It cannot reuse
    /// an account/another call's scope or collide with that scope's sequence 1.
    pub(super) fn prepare(reply:&OwnedCallOperationReply,ticket:&CallControlTicket,
        profile:Arc<MediaEndpointProfile>,original_arc_port:u16)->Result<Self,MediaError>{
        Self::capture(reply,ticket,RpcConnectionScope::fresh(),profile,Some(original_arc_port))
    }
    /// Native fallback when no raw-ARC SocketFactory/listener is installed.
    /// It omits Client.ArcPort and retains the same original Endpoint TCP
    /// connection for Mpath DATA. No logical address becomes an OS UDP grant.
    pub(super) fn prepare_mpath(reply:&OwnedCallOperationReply,ticket:&CallControlTicket,
        profile:Arc<MediaEndpointProfile>)->Result<Self,MediaError>{
        Self::capture(reply,ticket,RpcConnectionScope::fresh(),profile,None)
    }
    /// Only source fixtures can inject scopes to test original-scope rejection.
    #[cfg(test)]
    pub(super) fn from_accept(reply:&OwnedCallOperationReply,ticket:&CallControlTicket,scope:RpcConnectionScope,
        profile:Arc<MediaEndpointProfile>,original_arc_port:u16)->Result<Self,MediaError>{
        Self::capture(reply,ticket,scope,profile,Some(original_arc_port))
    }
    fn capture(reply:&OwnedCallOperationReply,ticket:&CallControlTicket,scope:RpcConnectionScope,
        profile:Arc<MediaEndpointProfile>,original_arc_port:Option<u16>)->Result<Self,MediaError>{
        let owner=ticket.owner();let account=ticket.connection_scope();
        if ticket.outbound()||!ticket.is_live()||!scope.is_open()||scope.matches(&account)||!reply.original_call(ticket)
            ||reply.operation()!=CallOperation::Accept||!reply.accepted()||reply.native_id()!=ticket.native_id()||original_arc_port==Some(0){return Err(MediaError::Scope);}
        let data=reply.properties_for(owner,&account).ok_or(MediaError::Scope)?;
        Self::physical(ticket, scope, profile, original_arc_port, &data)
    }
    fn physical(ticket: &CallControlTicket, scope: RpcConnectionScope, profile: Arc<MediaEndpointProfile>,
        original_arc_port: Option<u16>, data: &[RpcProperty<'_>]) -> Result<Self, MediaError> {
        let owner = ticket.owner();
        let (endpoint, content) = accept_fields(data)?;
        let decoded=decode_configuration(endpoint,profile.key.as_ref()).map_err(|_|MediaError::UnsupportedReference)?;
        let reference=parse_object_reference(decoded.expose_to_backend()).map_err(|_|MediaError::UnsupportedReference)?;
        if reference.direct_raw_tcp().is_err() {
            return Err(if VirtualRoute::parse(decoded.expose_to_backend()).is_ok() {
                MediaError::VirtualRoute
            } else { MediaError::UnsupportedReference });
        }
        if profile.routing.iter().find(|p|p.key.as_slice()==b"id").map(|p|p.value.as_slice())!=Some(reference.identity()){
            return Err(MediaError::UnsupportedReference);
        }
        let canonical=reference.encode_native().map_err(|_|MediaError::UnsupportedReference)?;
        let text=std::str::from_utf8(canonical.expose_to_backend()).map_err(|_|MediaError::UnsupportedReference)?;
        validate_explicit_profile(ConnectionInput{server_reference:text,authority:profile.trust.authority(),root_der_base64:profile.trust.root_der_base64(),
            enable_sni:profile.trust.enable_sni(),reference_decode_key:None}).map_err(|_|MediaError::UnsupportedReference)?;
        // Native Client.ArcPort is a logical Router listener port. It is DATA
        // here, not an OS UDP binding or a permission to dial an RTP endpoint.
        let port=original_arc_port.map(|port|Zeroizing::new(port.to_string()));let mut parameters=borrowed(&profile.properties);
        if let Some(port)=&port{parameters.push(RpcProperty{key:b"Client.ArcPort",value:port.as_bytes()});}
        let features:Vec<&[u8]>=profile.features.iter().map(|v|v.as_slice()).collect();
        let args=encode_endpoint_connect(EndpointConnectInputs{content,features:&features,properties:&parameters}).map_err(|_|MediaError::Configuration)?;
        let id=1;let request=encode_request(id,&borrowed(&profile.routing),CONNECT_ENDPOINT_METHOD.as_bytes(),args.expose_to_transport()).map_err(|_|MediaError::Configuration)?;
        // Consume one original-call admission only after all configuration and
        // request bounds pass. A prior/failed/dropped plan never reopens it.
        if !ticket.begin_media(){return Err(MediaError::AlreadyStarted);}
        Ok(Self{owner:owner.clone(),ticket:ticket.captured_copy(),scope,profile,reference:Zeroizing::new(text.to_owned()),request:Some(request),id,pending:true,mpath:original_arc_port.is_none(),routed:None})
    }
    pub(super) fn is_mpath(&self)->bool{self.mpath}
    pub(super) fn owner(&self)->&AttemptOwner{&self.owner}
    pub(super) fn scope(&self)->RpcConnectionScope{self.scope.clone()}
    pub(super) fn ticket(&self)->CallControlTicket{self.ticket.captured_copy()}
    pub(super) fn profile(&self)->&MediaEndpointProfile{&self.profile}
    pub(super) fn connection(&self)->Result<ConnectionInput<'_>,MediaError>{
        if self.routed.is_some() { return Err(MediaError::VirtualRoute); }
        if !self.live(){return Err(MediaError::Scope);}
        Ok(ConnectionInput{server_reference:&self.reference,authority:self.profile.trust.authority(),root_der_base64:self.profile.trust.root_der_base64(),
            enable_sni:self.profile.trust.enable_sni(),reference_decode_key:None})
    }
    pub(super) fn request(&self)->Result<&[u8],MediaError>{
        if !self.live()||!self.pending{return Err(MediaError::Scope);}
        self.request.as_ref().map(RpcBytes::expose_to_transport).ok_or(MediaError::Scope)
    }
    pub(super) fn live(&self)->bool{self.ticket.is_live()&&self.scope.is_open()}
    pub(super) fn with_io_gate<T>(&self,work:impl FnOnce()->T)->Option<T>{self.ticket.with_media_gate(||self.scope.with_io_gate(work)).flatten()}
    pub(super) fn on_reply(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,bytes:&[u8])->Result<Option<OwnedMediaEndpointReply>,MediaError>{
        if owner!=&self.owner||!self.scope.matches(scope)||!self.live(){return Ok(None);}
        let envelope=decode_reply(bytes).map_err(|_|MediaError::Protocol)?;
        if !self.pending||envelope.call_id!=self.id{return Ok(None);}
        self.pending=false;self.request=None;
        let result=decode_endpoint_connect_result(envelope.result_code,envelope.result_stream).map_err(|e|if e==CodecError::RemoteFailure{MediaError::Rejected}else{MediaError::Protocol})?;
        Ok(Some(OwnedMediaEndpointReply{owner:self.owner.clone(),ticket:self.ticket.captured_copy(),scope:self.scope.clone(),profile:self.profile.clone(),
            features:result.features.iter().map(|v|Zeroizing::new(v.to_vec())).collect(),properties:properties(&result.properties)?}))
    }
}

/// Constructed only by the original pending Endpoint receive path. Raw audio
/// still needs an original native logical listener/route or supported Mpath
/// transport and SDP. Client.Host/ArcPort are not an IP/OS UDP socket grant.
pub(super) struct OwnedMediaEndpointReply{
    owner:AttemptOwner,ticket:CallControlTicket,scope:RpcConnectionScope,profile:Arc<MediaEndpointProfile>,
    features:Vec<Zeroizing<Vec<u8>>>,properties:Vec<Property>,
}
impl fmt::Debug for OwnedMediaEndpointReply{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("OwnedMediaEndpointReply(<redacted>)")}}
impl OwnedMediaEndpointReply{
    pub(super) fn direct_route(&self, plan: &MediaEndpointPlan) -> Result<VirtualRoute, MediaError> {
        if plan.routed.is_none() || !self.matches(&plan.ticket, &plan.scope, &plan.profile) { return Err(MediaError::Scope); }
        let route = self.properties.iter().find(|p| p.key.as_slice() == b"out.directContent")
            .ok_or(MediaError::MissingProperty)?;
        VirtualRoute::parse(&route.value)
    }
    pub(super) fn matches(&self,ticket:&CallControlTicket,scope:&RpcConnectionScope,profile:&Arc<MediaEndpointProfile>)->bool{
        self.owner==*ticket.owner()&&self.ticket.same_call(ticket)&&self.scope.matches(scope)&&self.scope.is_open()&&ticket.is_live()&&Arc::ptr_eq(&self.profile,profile)
    }
    pub(super) fn properties(&self,ticket:&CallControlTicket,scope:&RpcConnectionScope,profile:&Arc<MediaEndpointProfile>)->Option<Vec<RpcProperty<'_>>>{
        self.matches(ticket,scope,profile).then(||borrowed(&self.properties))
    }
    pub(super) fn features(&self,ticket:&CallControlTicket,scope:&RpcConnectionScope,profile:&Arc<MediaEndpointProfile>)->Option<Vec<&[u8]>>{
        self.matches(ticket,scope,profile).then(||self.features.iter().map(|v|v.as_slice()).collect())
    }
}
#[cfg(test)]
#[path="media_endpoint_tests.rs"]
mod tests;
