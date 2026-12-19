//! Original-owned raw TCP -> endpoint TLS -> Router connect runtime.
//! No task is detached: this object owns the socket until Drop/close, and the
//! caller's owning task must be joined before its account/run lease is released.
//! Router assignment is logical routing data, never SDK/hosting/incoming proof.
use super::{native_router::{RouterAssignment, RouterConnectError, RouterConnectTracker, PreparedRouterControl},
    router_ports::{RouterPorts, PortLease, PortDelivery, ListenProtocol, PortError},
    packet_transport::{OwnedWireFrames, RouterTiming}, rpc_pending::RpcConnectionScope,
    rpc_stream::RpcProperty, router_connector::{poll_before, ConnectedRouterIo, RouterPolicy, RouterTcpConnector},
    runtime_connector::{BoxRuntimeIo, ConnectError}, session::AttemptOwner,
    tls_engine::{EndpointTlsEngine, TlsError, TlsPhase, VerifiedEndpointPackets}, transport_packets::TransportBytes};
use ring::rand::{SecureRandom, SystemRandom};
use std::{fmt, time::{Duration, Instant}};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouterIoError { Connect(ConnectError), Tls(TlsError), Control(RouterConnectError), Scope, Io, Timeout, Entropy, Configuration }
impl From<ConnectError> for RouterIoError {fn from(e:ConnectError)->Self{Self::Connect(e)}}
impl From<TlsError> for RouterIoError {fn from(e:TlsError)->Self{Self::Tls(e)}}
impl From<RouterConnectError> for RouterIoError {fn from(e:RouterConnectError)->Self{Self::Control(e)}}
impl From<PortError> for RouterIoError {fn from(e:PortError)->Self{match e {
    PortError::Closed=>Self::Scope, PortError::ClockRollback=>Self::Control(RouterConnectError::ClockRollback),
    PortError::HostChanged|PortError::Protocol=>Self::Control(RouterConnectError::Protocol), _=>Self::Configuration,
}}}
const NODE_PROBE_INTERVAL:Duration=Duration::from_secs(3);
const MAX_DELIVERY_BYTES:usize=super::router_packets::MAX_ROUTED_BODY_BYTES*2;

// Server-first endpoints use a single, unfragmented Router/Common ping or
// pong. Never accept an RPC, a route with extra addresses, or a data frame
// in its place. The encrypted transport has already removed the length word.
struct RouterHello { id: u32, destination: u16, flag: u8 }
impl RouterHello {
    fn parse(bytes: &[u8]) -> Result<Self, RouterIoError> {
        if bytes.len() != 23 || bytes[6..8] != [0, 0x11] || bytes[8..20] != [0; 12]
            || bytes[20..22] != [0xff, 0xff] || !matches!(bytes[22], 2 | 14) {
            return Err(RouterConnectError::Protocol.into());
        }
        let id = u32::from_be_bytes([bytes[0],bytes[1],bytes[2],bytes[3]]);
        let destination = u16::from_be_bytes([bytes[4],bytes[5]]);
        Ok(Self {id, destination, flag: bytes[22]})
    }

    fn response(&self) -> TransportBytes {
        let mut packet = vec![0; 23];
        packet[..4].copy_from_slice(&self.id.to_be_bytes());
        packet[7] = 0x11;
        packet[20..].copy_from_slice(&[0xff, 0xff, 2]);
        TransportBytes::from_bytes(packet)
    }
}
#[derive(Clone, Copy)]
pub(super) struct RouterTimeouts {pub connect:Duration,pub handshake:Duration,pub partial:Duration,pub io:Duration,pub startup:Duration}
impl RouterTimeouts { fn validate(self)->Result<(),RouterIoError> {
    for (value,max) in [(self.connect,10),(self.handshake,30),(self.partial,30),(self.io,30),(self.startup,30)] {
        if value.is_zero() || value>Duration::from_secs(max) {return Err(RouterIoError::Configuration);}
    } Ok(())
} }
struct CancelGuard {scope:RpcConnectionScope,armed:bool}
impl Drop for CancelGuard {fn drop(&mut self){if self.armed {self.scope.close();}}}

pub struct RouterPath {owner:AttemptOwner,scope:RpcConnectionScope,io:Option<BoxRuntimeIo>,engine:EndpointTlsEngine,
    tracker:RouterConnectTracker,assignment:Option<RouterAssignment>,ports:RouterPorts,
    deliveries:Vec<PortDelivery>,delivery_bytes:usize,last_node_probe:Option<Instant>,io_timeout:Duration}
impl fmt::Debug for RouterPath {fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("RouterPath(<redacted>)")}}
impl RouterPath {
    pub(super) async fn open(owner:AttemptOwner,scope:RpcConnectionScope,policy:&RouterPolicy,access:&[RpcProperty<'_>],
        timeouts:RouterTimeouts)->Result<Self,RouterIoError> {
        timeouts.validate()?;
        if !scope.is_open(){return Err(RouterIoError::Scope);}
        let mut cancelled=CancelGuard{scope:scope.clone(),armed:true};let start=Instant::now();
        let deadline=start.checked_add(timeouts.startup).ok_or(RouterIoError::Configuration)?;
        let connected=RouterTcpConnector::new(timeouts.connect.min(timeouts.startup))?.connect(&owner,&scope,policy).await?;
        let result=Self::attach(owner,scope,policy,connected,access,timeouts,start,deadline,None).await;
        if result.is_ok(){cancelled.armed=false;}result
    }
    /// Explicit auxiliary transport of one current original account operation.
    /// Parent and auxiliary poll gates stay independent; no SDK login occurs.
    pub(super) async fn open_user_entry(owner:AttemptOwner,scope:RpcConnectionScope,parent:&RpcConnectionScope,
        policy:&RouterPolicy,access:&[RpcProperty<'_>],timeouts:RouterTimeouts,operation_end:Instant)->Result<Self,RouterIoError>{
        timeouts.validate()?;
        if parent.matches(&scope)||!parent.is_open()||parent.session_revoked()||!scope.is_open(){return Err(RouterIoError::Scope);}
        let mut cancelled=CancelGuard{scope:scope.clone(),armed:true};let start=Instant::now();
        let deadline=start.checked_add(timeouts.startup).ok_or(RouterIoError::Configuration)?.min(operation_end);
        if start>=deadline{return Err(RouterIoError::Timeout);}
        let connector=RouterTcpConnector::new(timeouts.connect.min(deadline.duration_since(start)))?;
        let connecting=connector.connect(&owner,&scope,policy);
        let connected=tokio::select!{biased;_=parent.session_ended()=>return Err(RouterIoError::Scope),_=scope.closed()=>return Err(RouterIoError::Scope),result=connecting=>result?};
        let result=Self::attach(owner,scope,policy,connected,access,timeouts,start,deadline,Some((parent,operation_end))).await;
        if result.is_ok(){cancelled.armed=false;}result
    }
    async fn attach(owner:AttemptOwner,scope:RpcConnectionScope,policy:&RouterPolicy,connected:ConnectedRouterIo,
        access:&[RpcProperty<'_>],timeouts:RouterTimeouts,start:Instant,deadline:Instant,parent:Option<(&RpcConnectionScope,Instant)>)->Result<Self,RouterIoError> {
        let(index,io)=connected.into_original(&owner,&scope,policy)?;
        let io:BoxRuntimeIo=if let Some((parent,operation_end))=parent{Box::new(super::user_entry_io::UserEntryIo::original(io,parent.clone(),scope.clone(),operation_end).map_err(|_|RouterIoError::Scope)?)}else{io};
        let mut random=[0u8;6];SystemRandom::new().fill(&mut random).map_err(|_|RouterIoError::Entropy)?;
        let nonce=u32::from_ne_bytes(random[..4].try_into().map_err(|_|RouterIoError::Entropy)?).max(1);
        let sequence=u16::from_ne_bytes(random[4..].try_into().map_err(|_|RouterIoError::Entropy)?);
        let engine=EndpointTlsEngine::for_original(owner.clone(),scope.clone(),policy.tls_for(index,timeouts.handshake,timeouts.partial)?,start)?;
        // Native default path MTU is 1460 (D657C0). No guessed OS address is
        // derived from router_id; its association stays in the original policy.
        let tracker=RouterConnectTracker::for_original(owner.clone(),scope.clone(),policy.router_id(index)?,nonce,access,
            1460,sequence,timeouts.startup,start)?;
        let ports=tracker.create_ports(&owner,&scope,10000,start)?.ok_or(RouterIoError::Scope)?;
        let mut path=Self{owner,scope,io:Some(io),engine,tracker,assignment:None,ports,
            deliveries:Vec::new(),delivery_bytes:0,last_node_probe:None,io_timeout:timeouts.io};
        let wire=path.engine.take_wire_output(&path.owner,&path.scope,Instant::now())?;
        path.write_wire(&wire,deadline).await?;
        let mut early_hello = None;
        while path.engine.phase()!=TlsPhase::Verified {
            let input=path.receive_until(deadline).await?;
            let frames = input.packets_for(&path.owner,&path.scope).ok_or(RouterIoError::Scope)?;
            if !frames.is_empty() {
                if !policy.server_hello() || path.engine.phase() != TlsPhase::Verified || frames.len() != 1 {
                    return Err(RouterIoError::Configuration);
                }
                early_hello = Some(RouterHello::parse(frames[0].expose_to_transport())?);
            }
        }
        if policy.server_hello() {
            Box::pin(path.exchange_hello(early_hello, deadline)).await?;
            if access.is_empty() && policy.jegotrip_agent(index) {
                let mut seed = [0u8; 16];
                SystemRandom::new().fill(&mut seed).map_err(|_| RouterIoError::Entropy)?;
                let prefix = seed[..12].try_into().map_err(|_| RouterIoError::Entropy)?;
                let id = u32::from_be_bytes(seed[12..].try_into().map_err(|_| RouterIoError::Entropy)?);
                // Positive signed IDs with room for subsequent resolve/peer calls.
                path.tracker.enable_jegotrip_agent(prefix, (id & 0x3fff_ffff) as i32 + 1, policy.logical_backends(index))?;
            }
        }
        // Before any peer clock observation, native D639F4 clears delay/loss.
        let timing=RouterTiming{word1:Instant::now().duration_since(start).as_millis() as u16,word2:0,byte6:0};
        let request=path.tracker.prepare(&path.owner,&path.scope,timing,Instant::now())?.ok_or(RouterIoError::Scope)?;
        let wire=path.engine.encrypt_packets(&path.owner,&path.scope,request.packets_for(&path.owner,&path.scope).ok_or(RouterIoError::Scope)?,Instant::now())?
            .ok_or(RouterIoError::Scope)?;
        path.write_wire(&wire,deadline).await?;
        loop {
            let input=path.receive_until(deadline).await?;
            let assignment=path.tracker.on_packets(&path.owner,&path.scope,input,Instant::now())?;
            path.flush_feedback(deadline).await?;
            if let Some(assignment)=assignment {path.assignment=Some(assignment);return Ok(path);}
            if let Some(next) = path.tracker.follow_assignment(&path.owner, &path.scope, timing, Instant::now())? {
                // One server-directed continuation on the same verified path;
                // neither the startup deadline nor connection identity changes.
                let wire = path.engine.encrypt_packets(&path.owner, &path.scope,
                    next.packets_for(&path.owner, &path.scope).ok_or(RouterIoError::Scope)?, Instant::now())?
                    .ok_or(RouterIoError::Scope)?;
                path.write_wire(&wire, deadline).await?;
            }
        }
    }
    async fn read_hello(&mut self, deadline: Instant) -> Result<RouterHello, RouterIoError> {
        loop {
            let input = self.receive_until(deadline).await.map_err(|error| match error {
                RouterIoError::Timeout => RouterIoError::Control(RouterConnectError::Timeout),
                other => other,
            })?;
            match input.packets_for(&self.owner,&self.scope).ok_or(RouterIoError::Scope)? {
                [] => continue, // TLS control data or a partial frame
                [packet] => return RouterHello::parse(packet.expose_to_transport()),
                _ => return Err(RouterConnectError::Protocol.into()),
            }
        }
    }

    async fn exchange_hello(&mut self, early: Option<RouterHello>, deadline: Instant) -> Result<(), RouterIoError> {
        let server = match early { Some(frame) => frame, None => self.read_hello(deadline).await? };
        let wire = self.engine.encrypt_packets(&self.owner, &self.scope, &[server.response()], Instant::now())?
            .ok_or(RouterIoError::Scope)?;
        self.write_wire(&wire, deadline).await?;
        let peer = self.read_hello(deadline).await?;
        if peer.flag != 14 { return Err(RouterConnectError::Protocol.into()); }
        let source = if peer.destination != 0 { peer.destination } else { peer.id as u16 };
        let next = ((server.id >> 16) as u16).wrapping_add(1);
        self.tracker.finish_hello(peer.id, source, next, Instant::now())?;
        Ok(())
    }
    pub(super) fn owner(&self)->AttemptOwner{self.owner.clone()}
    pub(super) fn scope(&self)->RpcConnectionScope{self.scope.clone()}
    pub(super) fn channel_clock(&self,owner:&AttemptOwner,scope:&RpcConnectionScope,lease:&PortLease,
        peer:&super::router_peer::PeerBinding)->Option<super::router_ports::PortClock>{
        if !self.original(owner,scope){return None;}self.tracker.channel_clock(owner,scope,lease,peer)
    }
    pub(super) fn ids(&self)->Option<(u32,u32)>{self.assignment.as_ref()?.ids_for(&self.owner,&self.scope)}
    pub(super) fn path_metrics(&self,owner:&AttemptOwner,scope:&RpcConnectionScope)->Option<super::router_timing::PathMetrics>{
        if !self.original(owner,scope){return None;}self.tracker.metrics_for(owner,scope)
    }
    pub(super) fn close(&mut self){
        self.scope.close();self.engine.close();self.tracker.close();self.ports.close();
        self.deliveries.clear();self.delivery_bytes=0;self.io=None;self.assignment=None;
    }
    fn timing(&mut self,now:Instant)->Result<RouterTiming,RouterIoError>{
        self.tracker.timing_for(&self.owner,&self.scope,now)?.ok_or(RouterIoError::Scope)
    }
    async fn send_control(&mut self,request:&PreparedRouterControl,deadline:Instant)->Result<(),RouterIoError>{
        let wire=self.engine.encrypt_packets(&self.owner,&self.scope,
            request.packets_for(&self.owner,&self.scope).ok_or(RouterIoError::Scope)?,Instant::now())?.ok_or(RouterIoError::Scope)?;
        self.write_wire(&wire,deadline).await
    }
    async fn flush_feedback(&mut self,deadline:Instant)->Result<(),RouterIoError>{
        loop {
            let now=Instant::now();let timing=self.timing(now)?;
            let Some(response)=self.tracker.prepare_feedback(&self.owner,&self.scope,timing,now)? else{break;};
            self.send_control(&response,deadline).await?;
        } Ok(())
    }
    /// Resolve and negotiate one immutable logical endpoint on this ORIGINAL
    /// Router tracker. Its alternate hint is retained but never used for DNS,
    /// a new socket, an authority replacement or a silent endpoint rewrite.
    pub(super) async fn connect_peer(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,
        endpoint:&super::object_reference::ReferenceEndpoint,index:usize,deadline:Instant)
        ->Result<Option<super::router_peer::PeerBinding>,RouterIoError>{
        if !self.original(owner,scope){return Ok(None);}
        let now=Instant::now();
        if deadline.checked_duration_since(now).is_none_or(|left|left.is_zero()||left>Duration::from_secs(30)){return Err(RouterIoError::Configuration);}
        let query=matches!(endpoint.router_host().map_err(|_|RouterIoError::Configuration)?,super::object_reference::RouterHost::Query(_));
        let mut cancelled=CancelGuard{scope:self.scope.clone(),armed:true};
        let result=async {
            if query {
                let now=Instant::now();let timing=self.timing(now)?;
                let request=self.tracker.prepare_resolve(owner,scope,endpoint,timing,deadline,now)?.ok_or(RouterIoError::Scope)?;
                if !self.send(owner,scope,request.packets_for(owner,scope).ok_or(RouterIoError::Scope)?,deadline).await?{return Err(RouterIoError::Scope);}
            }
            let target=loop {
                match self.tracker.capture_peer_target(owner,scope,endpoint,index,Instant::now()) {
                    Ok(Some(target))=>break target,
                    Ok(None)=>return Err(RouterIoError::Scope),
                    Err(RouterConnectError::Pending)=>{if !self.drive_routing(owner,scope,deadline).await?{return Err(RouterIoError::Scope);}},
                    Err(error)=>return Err(error.into()),
                }
            };
            let now=Instant::now();let timing=self.timing(now)?;
            let request=self.tracker.prepare_peer(owner,scope,&target,timing,deadline,now)?.ok_or(RouterIoError::Scope)?;
            if !self.send(owner,scope,request.packets_for(owner,scope).ok_or(RouterIoError::Scope)?,deadline).await?{return Err(RouterIoError::Scope);}
            loop {
                if let Some(binding)=self.tracker.take_peer_binding(owner,scope,&target){return Ok(Some(binding));}
                if !self.drive_routing(owner,scope,deadline).await?{return Err(RouterIoError::Scope);}
            }
        }.await;
        if result.is_ok(){cancelled.armed=false;}else{self.close();}result
    }
    /// A still-live original port and negotiated peer are required for every
    /// normal Router datagram. Waiting for a route report does not create a new
    /// RPC/business request or renew the caller's absolute deadline.
    pub(super) async fn send_datagram(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,lease:&PortLease,
        peer:&super::router_peer::PeerBinding,tag:u32,priority:u8,payload:&[u8],deadline:Instant)->Result<bool,RouterIoError>{
        if !self.original(owner,scope){return Ok(false);}
        if priority>3||payload.is_empty(){return Err(RouterIoError::Configuration);}
        let mut cancelled=CancelGuard{scope:self.scope.clone(),armed:true};
        let result=async {
            loop {
                let now=Instant::now();if now>=deadline{return Err(RouterIoError::Timeout);}
                let timing=self.timing(now)?;
                match self.tracker.prepare_datagram(owner,scope,lease,peer,tag,priority,payload,timing,now) {
                    Ok(Some(data))=>return self.send(owner,scope,data.packets_for(owner,scope).ok_or(RouterIoError::Scope)?,deadline).await,
                    Ok(None)=>return Err(RouterIoError::Scope),
                    Err(RouterConnectError::Pending)=>{if !self.drive_routing(owner,scope,deadline).await?{return Err(RouterIoError::Scope);}},
                    Err(error)=>return Err(error.into()),
                }
            }
        }.await;
        if result.is_ok(){cancelled.armed=false;}else{self.close();}result
    }
    /// Reserve under this ORIGINAL tracker/book, then wait for actual node
    /// traffic. This returns a logical listen, never a Channel/SDK-ready grant.
    pub(super) async fn listen(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,protocol:ListenProtocol,
        requested:Option<u16>,reuse:bool,deadline:Instant)->Result<Option<PortLease>,RouterIoError>{
        if !self.original(owner,scope){return Ok(None);}
        let lease=self.ports.reserve(owner,scope,protocol,requested,reuse,deadline,Instant::now())?.ok_or(RouterIoError::Scope)?;
        let mut cancelled=CancelGuard{scope:self.scope.clone(),armed:true};
        let result=async {
            while lease.address_for(owner,scope).is_none(){
                if !self.drive_routing(owner,scope,deadline).await? {return Err(RouterIoError::Scope);}
            }
            if !self.original(owner,scope){return Err(RouterIoError::Scope);}
            Ok(Some(lease))
        }.await;
        if result.is_ok(){cancelled.armed=false;}else{self.close();}result
    }
    pub(super) fn take_deliveries(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope)->Option<Vec<PortDelivery>>{
        if !self.original(owner,scope){return None;}
        self.delivery_bytes=0;Some(std::mem::take(&mut self.deliveries))
    }
    /// Service node controls and routed input while retaining same-group data.
    /// The supplied absolute caller deadline is never renewed by keepalives.
    pub(super) async fn drive_routing(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,deadline:Instant)->Result<bool,RouterIoError>{
        if !self.original(owner,scope){return Ok(false);}
        let mut cancelled=CancelGuard{scope:self.scope.clone(),armed:true};
        let result=self.drive_until(deadline).await;
        if result.is_ok(){cancelled.armed=false;}else{self.close();}result
    }
    /// Offer the original socket one cancellation-safe read poll, even while
    ///Channel output is queued. Pending means no bytes consumed, not a deadline
    ///failure. Any resulting TLS/control writes retain the HARD deadline.
    pub(super) async fn try_drive_routing(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,deadline:Instant)->Result<bool,RouterIoError>{
        if !self.original(owner,scope){return Ok(false);}
        let mut cancelled=CancelGuard{scope:self.scope.clone(),armed:true};
        let result=async{
            let now=Instant::now();if now>=deadline{return Err(RouterIoError::Timeout);}
            self.engine.tick(&self.owner,&self.scope,now)?;self.tracker.tick(&self.owner,&self.scope,now)?;self.ports.tick(&self.owner,&self.scope,now)?;
            if self.dispatch_pending(deadline).await?{return Ok(true);}
            let now=Instant::now();
            if self.last_node_probe.is_none_or(|last|now.duration_since(last)>=NODE_PROBE_INTERVAL){
                let timing=self.timing(now)?;
                let request=self.tracker.prepare_node_probe(&self.owner,&self.scope,timing,now)?.ok_or(RouterIoError::Scope)?;
                self.send_control(&request,deadline).await?;self.last_node_probe=Some(now);
            }
            let Some(input)=self.receive_available(deadline).await? else{return Ok(false);};
            if self.tracker.on_packets(&self.owner,&self.scope,input,Instant::now())?.is_some(){return Err(RouterIoError::Configuration);}
            self.flush_feedback(deadline).await?;self.dispatch_pending(deadline).await?;Ok(true)
        }.await;
        if result.is_ok(){cancelled.armed=false;}else{self.close();}result
    }
    /// A Channel retransmission/partial timer may wake only the READ side.
    /// TLS output still uses the original hard operation deadline; no failed
    /// write/flush or consumed input is reclassified as a successful idle tick.
    pub(super) async fn drive_routing_tick(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,
        wake:Instant,deadline:Instant)->Result<bool,RouterIoError>{
        if !self.original(owner,scope){return Ok(false);}
        let mut cancelled=CancelGuard{scope:self.scope.clone(),armed:true};
        let result=self.drive_step_until(deadline,Some(wake)).await;
        if result.is_ok(){cancelled.armed=false;}else{self.close();}result
    }
    async fn drive_until(&mut self,deadline:Instant)->Result<bool,RouterIoError>{
        self.drive_step_until(deadline,None).await
    }
    async fn drive_step_until(&mut self,deadline:Instant,wake:Option<Instant>)->Result<bool,RouterIoError>{
        loop {
            let now=Instant::now();if now>=deadline{return Err(RouterIoError::Timeout);}
            self.engine.tick(&self.owner,&self.scope,now)?;
            self.tracker.tick(&self.owner,&self.scope,now)?;self.ports.tick(&self.owner,&self.scope,now)?;
            if self.dispatch_pending(deadline).await? {return Ok(true);}
            if wake.is_some_and(|end|now>=end){return Ok(false);}
            if self.last_node_probe.is_none_or(|last|now.duration_since(last)>=NODE_PROBE_INTERVAL){
                let timing=self.timing(now)?;
                let request=self.tracker.prepare_node_probe(&self.owner,&self.scope,timing,now)?.ok_or(RouterIoError::Scope)?;
                self.send_control(&request,deadline).await?;self.last_node_probe=Some(now);
            }
            let pulse=self.last_node_probe.and_then(|last|last.checked_add(NODE_PROBE_INTERVAL)).ok_or(RouterIoError::Configuration)?;
            let mut read_end=deadline.min(pulse);
            if let Some(end)=wake{read_end=read_end.min(end);}
            if let Some(end)=self.tracker.next_deadline(){read_end=read_end.min(end);}
            let input=match self.receive_step(read_end,deadline).await? {
                Some(input)=>input,
                None=>{
                    let now=Instant::now();
                    // None means a READ wake only, never failed/partial TLS
                    // output. Real IO failures cannot discard admitted input.
                    self.engine.tick(&self.owner,&self.scope,now)?;
                    self.tracker.tick(&self.owner,&self.scope,now)?;
                    self.ports.tick(&self.owner,&self.scope,now)?;
                    if !self.scope.is_open(){return Err(RouterIoError::Scope);}
                    if now>=deadline{return Err(RouterIoError::Timeout);}
                    if wake.is_some_and(|end|now>=end){return Ok(false);}
                    if now>=pulse{continue;}
                    return Err(RouterIoError::Timeout);
                }
            };
            if self.tracker.on_packets(&self.owner,&self.scope,input,Instant::now())?.is_some(){return Err(RouterIoError::Configuration);}
            self.flush_feedback(deadline).await?;
            self.dispatch_pending(deadline).await?;
            return Ok(true);
        }
    }
    async fn dispatch_pending(&mut self,deadline:Instant)->Result<bool,RouterIoError>{
        let pending=self.tracker.take_data(&self.owner,&self.scope).ok_or(RouterIoError::Scope)?;
        let any=!pending.is_empty();
        for data in pending {
            let delivery=self.ports.on_data(&self.owner,&self.scope,self.assignment.as_ref().ok_or(RouterIoError::Scope)?,&data,Instant::now())?;
            if let Some(delivery)=delivery {
                let bytes=delivery.retained_bytes();
                if self.deliveries.len()==64||bytes>MAX_DELIVERY_BYTES-self.delivery_bytes{return Err(RouterIoError::Configuration);}
                self.delivery_bytes+=bytes;self.deliveries.push(delivery);
            }
            let now=Instant::now();let timing=self.timing(now)?;
            if let Some(response)=self.tracker.prepare_node_reply(&self.owner,&self.scope,&data,timing,now)?{
                self.send_control(&response,deadline).await?;
            }
        }
        Ok(any)
    }
    fn original(&self,owner:&AttemptOwner,scope:&RpcConnectionScope)->bool {
        &self.owner==owner && self.scope.matches(scope) && self.scope.is_open() && self.io.is_some()
    }
    // Once TCP has connected, poll_before still uses ConnectError for its
    // timer. Report the deadline that bounded this poll, even on a late wake.
    fn io_timeout_at(&self, end: Instant) -> RouterIoError {
        if self.engine.next_deadline().is_some_and(|tls| tls <= end) {
            RouterIoError::Tls(TlsError::Timeout)
        } else {
            RouterIoError::Timeout
        }
    }
    async fn write_wire(&mut self,wire:&[OwnedWireFrames],deadline:Instant)->Result<(),RouterIoError> {
        let now=Instant::now();self.engine.tick(&self.owner,&self.scope,now)?;
        let mut end=deadline.min(now.checked_add(self.io_timeout).ok_or(RouterIoError::Configuration)?);
        for original in self.engine.next_deadline().into_iter().chain(self.tracker.next_deadline()).chain(self.ports.next_deadline()){
            end=end.min(original);
        }
        let timeout = self.io_timeout_at(end);
        if now>=end{return Err(timeout);}
        let scope=self.scope.clone();let owner=&self.owner;let io=self.io.as_mut().ok_or(RouterIoError::Scope)?;
        let write=async {
            for output in wire {for frame in output.frames_for(owner,&scope).ok_or(RouterIoError::Scope)? {
                let bytes=frame.expose_to_transport();let mut offset=0;
                while offset<bytes.len(){
                    let n=poll_before(&scope,io.write(&bytes[offset..]),end).await?.map_err(|_|RouterIoError::Io)?;
                    if n==0 {return Err(RouterIoError::Io);}offset+=n;
                }
            }}
            poll_before(&scope,io.flush(),end).await?.map_err(|_|RouterIoError::Io)?;
            if Instant::now()>=end {return Err(timeout);}Ok(())
        };
        tokio::select!{biased;_=scope.closed()=>Err(RouterIoError::Scope),
            result=tokio::time::timeout_at(end.into(),write)=>match result {
                Err(_) | Ok(Err(RouterIoError::Connect(ConnectError::Timeout))) => Err(timeout),
                Ok(result) => result,
            }}
    }
    async fn receive_available(&mut self,deadline:Instant)->Result<Option<VerifiedEndpointPackets>,RouterIoError>{
        use std::{future::{Future,poll_fn},task::Poll};
        self.engine.tick(&self.owner,&self.scope,Instant::now())?;
        let mut buffer=[0u8;16384];
        let count={
            let io=self.io.as_mut().ok_or(RouterIoError::Scope)?;
            // AsyncReadExt::read is cancellation-safe (unlike read_exact).
            // The single Pending poll consumes no prefix/body bytes.
            let mut read=Box::pin(io.read(&mut buffer));
            let once=poll_fn(|cx|match read.as_mut().poll(cx){
                Poll::Pending=>Poll::Ready(Ok(None)),
                Poll::Ready(result)=>Poll::Ready(result.map(Some)),
            });
            match poll_before(&self.scope,once,deadline).await {
                Err(ConnectError::Timeout) => return Err(RouterIoError::Timeout),
                result => result?.map_err(|_|RouterIoError::Io)?,
            }
        };
        let Some(count)=count else{return Ok(None);};
        Ok(Some(self.process_read(&buffer[..count],deadline).await?))
    }
    async fn receive_until(&mut self,deadline:Instant)->Result<VerifiedEndpointPackets,RouterIoError> {
        self.receive_step(deadline,deadline).await?.ok_or(RouterIoError::Timeout)
    }
    async fn receive_step(&mut self,read_deadline:Instant,write_deadline:Instant)->Result<Option<VerifiedEndpointPackets>,RouterIoError>{
        let now=Instant::now();self.engine.tick(&self.owner,&self.scope,now)?;
        let end=self.engine.next_deadline().map_or(read_deadline,|tls|tls.min(read_deadline));
        if now>=end{return Ok(None);}
        let timeout = self.io_timeout_at(end);
        let mut buffer=[0u8;16384];let io=self.io.as_mut().ok_or(RouterIoError::Scope)?;
        let read=async {poll_before(&self.scope,io.read(&mut buffer),end).await?.map_err(|_|RouterIoError::Io)};
        let outcome=tokio::select!{biased;_=self.scope.closed()=>return Err(RouterIoError::Scope),
            result=tokio::time::timeout_at(end.into(),read)=>result};
        let n=match outcome {
            Err(_)|Ok(Err(RouterIoError::Connect(ConnectError::Timeout)))=>{
                // An earlier keepalive wake must still return control to the driver.
                return match timeout {
                    RouterIoError::Timeout => Ok(None),
                    error => Err(error),
                };
            }
            Ok(result)=>result?,
        };
        Ok(Some(self.process_read(&buffer[..n],write_deadline).await?))
    }
    async fn process_read(&mut self,bytes:&[u8],write_deadline:Instant)->Result<VerifiedEndpointPackets,RouterIoError>{
        if bytes.is_empty(){let error=self.engine.finish_eof(&self.owner,&self.scope).err().unwrap_or(TlsError::Closed);return Err(error.into());}
        let progress=self.engine.on_wire_bytes(&self.owner,&self.scope,bytes,Instant::now())?.ok_or(RouterIoError::Scope)?;
        // A keepalive read wake must not shorten the write/flush budget or turn
        // an IO error into an idle tick after TLS has consumed this input.
        self.write_wire(&progress.wire,write_deadline).await?;
        Ok(progress.plaintext)
    }
    /// Original-only raw endpoint packets; the later Router routing layer must
    /// validate their path/control semantics before any Common/SDK delivery.
    pub(super) async fn receive(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,deadline:Instant)
        ->Result<Option<VerifiedEndpointPackets>,RouterIoError> {
        if !self.original(owner,scope){return Ok(None);}
        let mut cancelled=CancelGuard{scope:self.scope.clone(),armed:true};
        let result=self.receive_until(deadline).await;
        if result.is_ok(){cancelled.armed=false;}else{self.close();}result.map(Some)
    }
    pub(super) async fn send(&mut self,owner:&AttemptOwner,scope:&RpcConnectionScope,packets:&[TransportBytes],deadline:Instant)
        ->Result<bool,RouterIoError> {
        if !self.original(owner,scope){return Ok(false);}
        let mut cancelled=CancelGuard{scope:self.scope.clone(),armed:true};
        let result=async {
            let wire=self.engine.encrypt_packets(owner,scope,packets,Instant::now())?.ok_or(RouterIoError::Scope)?;
            self.write_wire(&wire,deadline).await
        }.await;
        if result.is_ok(){cancelled.armed=false;}else{self.close();}result.map(|()|true)
    }
}
impl Drop for RouterPath {fn drop(&mut self){self.close();}}

#[cfg(test)]
#[path="router_runtime_tests.rs"]
pub(super) mod tests;
