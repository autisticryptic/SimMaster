//! Recovered native Router path primitives. These are NOT SDK authentication,
//! NetStream byte delivery, service provisioning, or a provider registration.
//! The existing strict ordered Router codec remains available unchanged.
use super::{router_packets::{RouterHeader, MAX_ROUTED_BODY_BYTES},
    object_reference::{ReferenceEndpoint, RouterHost, RouterLogicalHost},
    packet_stream::MAX_NETWORK_PACKET_BYTES, transport_packets::{TransportBytes, TransportError}};
use std::{collections::BTreeMap, fmt, time::{Duration, Instant}};
use zeroize::Zeroize;

const HEADER_BYTES: usize = 8;
const MAX_CACHED_HALVES: usize = 64; // local resource policy, not a remote limit
const MAX_CACHED_BYTES: usize = MAX_ROUTED_BODY_BYTES * 2;
const HALF_AGE: Duration = Duration::from_millis(10_000);

/// Native kinds0/1 carry routing/data, kind2 requests timing feedback, kind3
/// returns feedback. Neither kind2 nor3 is an ARC/login/message acknowledgement.
pub fn decode_path_header(bytes: &[u8]) -> Result<(RouterHeader, &[u8]), TransportError> {
    if bytes.len() > MAX_NETWORK_PACKET_BYTES { return Err(TransportError::TooLarge); }
    let h = bytes.get(..HEADER_BYTES).ok_or(TransportError::Truncated)?;
    if h[7] & 0x88 != 0 { return Err(TransportError::UnsupportedKind); }
    let header = RouterHeader { sequence: u16::from_be_bytes([h[0],h[1]]),
        word1: u16::from_be_bytes([h[2],h[3]]), word2: u16::from_be_bytes([h[4],h[5]]),
        byte6: h[6], packet_kind: h[7] & 7, fragment_part: (h[7] >> 4) & 7 };
    validate(&header)?;
    Ok((header, &bytes[HEADER_BYTES..]))
}
fn validate(header: &RouterHeader) -> Result<(), TransportError> {
    // Native kind0/type0 is the unfragmented logical-node control envelope.
    // Kinds2/3 retain the independently recovered normal/type1 timing shape.
    if header.packet_kind > 3 || header.fragment_part > 3
        || header.fragment_part == 0 && header.packet_kind != 0
        || header.packet_kind > 1 && header.fragment_part != 1 { return Err(TransportError::UnsupportedKind); }
    Ok(())
}
fn packet(header: RouterHeader, body: &[u8]) -> Result<TransportBytes, TransportError> {
    validate(&header)?;
    if body.len() > MAX_ROUTED_BODY_BYTES { return Err(TransportError::TooLarge); }
    let mut bytes = Vec::with_capacity(HEADER_BYTES + body.len());
    bytes.extend_from_slice(&header.sequence.to_be_bytes()); bytes.extend_from_slice(&header.word1.to_be_bytes());
    bytes.extend_from_slice(&header.word2.to_be_bytes()); bytes.push(header.byte6);
    bytes.push(header.packet_kind | header.fragment_part << 4); bytes.extend_from_slice(body);
    Ok(TransportBytes::from_bytes(bytes))
}

/// Native normal packets split into balanced adjacent halves with u16 wrap.
/// The older ordered/strict router_packets API intentionally remains unchanged.
pub(super) fn encode_path_packets(header: RouterHeader, body: &[u8], mtu: usize) -> Result<Vec<TransportBytes>, TransportError> {
    validate(&header)?;
    if header.packet_kind > 1 || header.fragment_part != 1 || body.is_empty() || !(16..=MAX_NETWORK_PACKET_BYTES).contains(&mtu) {
        return Err(TransportError::InvalidPacket);
    }
    if body.len() > MAX_ROUTED_BODY_BYTES { return Err(TransportError::TooLarge); }
    if body.len() + HEADER_BYTES < mtu { return Ok(vec![packet(header, body)?]); }
    let half = body.len() / 2;
    if half == 0 || body.len() - half + HEADER_BYTES > mtu { return Err(TransportError::TooLarge); }
    Ok(vec![packet(RouterHeader { fragment_part: 2, ..header }, &body[..half])?,
        packet(RouterHeader { sequence: header.sequence.wrapping_add(1), fragment_part: 3, ..header }, &body[half..])?])
}

pub struct TimingProbe { pub peer_send_time: u16, pub peer_sequence: u16 }
impl fmt::Debug for TimingProbe { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("TimingProbe(<redacted>)") } }
/// A path-level probe can have no body or exactly two BE16 echoed peer words.
/// Alternate control payloads are not guessed from arbitrary trailing bytes.
pub fn encode_probe(header: RouterHeader, echo: Option<TimingProbe>) -> Result<TransportBytes, TransportError> {
    if header.packet_kind != 2 || header.fragment_part != 1 { return Err(TransportError::InvalidPacket); }
    let mut body = Vec::new(); if let Some(echo) = echo {
        body.extend_from_slice(&echo.peer_send_time.to_be_bytes()); body.extend_from_slice(&echo.peer_sequence.to_be_bytes());
    }
    packet(header, &body)
}
pub fn encode_feedback(header: RouterHeader) -> Result<TransportBytes, TransportError> {
    if header.packet_kind != 3 || header.fragment_part != 1 { return Err(TransportError::InvalidPacket); }
    packet(header, &[])
}
pub fn decode_probe(body: &[u8]) -> Result<Option<TimingProbe>, TransportError> {
    match body {
        [] => Ok(None),
        [a,b,c,d] => Ok(Some(TimingProbe { peer_send_time: u16::from_be_bytes([*a,*b]), peer_sequence: u16::from_be_bytes([*c,*d]) })),
        _ => Err(TransportError::InvalidPacket),
    }
}

/// Native u16 wrap is confined to this ORIGINAL path. Values are not reusable
/// ARC IDs, and caller must not transfer this state to a replacement path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveObservation { FirstOrReset, New, Duplicate }
pub struct SequenceBookkeeping { words: [u32; 64], head: usize, base: Option<u16> }
impl Default for SequenceBookkeeping { fn default() -> Self { Self { words: [0;64], head: 0, base: None } } }
impl fmt::Debug for SequenceBookkeeping { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("SequenceBookkeeping(<redacted>)") } }
impl SequenceBookkeeping {
    pub fn observe(&mut self, sequence: u16) -> ReceiveObservation {
        let mut reset = false;
        let mut distance = self.base.map(|base| sequence.wrapping_sub(base) as i16);
        if distance.is_none_or(|d| !(0..=2047).contains(&d)) {
            self.words.fill(0); self.head = 0; self.base = Some(sequence.wrapping_sub(512)); distance = Some(512); reset = true;
        }
        let mut distance = distance.unwrap_or(512) as usize;
        if distance > 1023 {
            let advance = (distance - 1024) / 32 + 1;
            for _ in 0..advance { self.words[self.head] = 0; self.head = (self.head + 1) & 63; }
            self.base = self.base.map(|base| base.wrapping_add((advance * 32) as u16)); distance -= advance * 32;
        }
        let index = (self.head + distance / 32) & 63; let bit = 1u32 << (distance & 31);
        if self.words[index] & bit != 0 { return ReceiveObservation::Duplicate; }
        self.words[index] |= bit;
        if reset { ReceiveObservation::FirstOrReset } else { ReceiveObservation::New }
    }
}

struct Half { header: RouterHeader, bytes: Vec<u8>, received: Instant }
impl Drop for Half { fn drop(&mut self) { self.bytes.zeroize(); } }
pub struct PathMessage { pub first_header: RouterHeader, pub last_header: Option<RouterHeader>, pub body: TransportBytes }
impl fmt::Debug for PathMessage { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("PathMessage(<redacted>)") } }
pub enum PathInput {
    Data { observation: ReceiveObservation, message: Option<PathMessage> },
    Probe { header: RouterHeader, echo: Option<TimingProbe> },
    Feedback { header: RouterHeader },
}
impl fmt::Debug for PathInput { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("PathInput(<redacted>)") } }

/// Bidirectional half pairing with the recovered sequence-reset/window/age
/// cleanup. Path RTT/loss/keepalive feedback is a separate state machine. The bitmap
/// is BOOKKEEPING only: duplicate full packets are still returned as native
/// RouterPathI does. Reliable NetStream, not this Router path, decides delivery.
pub struct PathReceiver {
    bookkeeping: SequenceBookkeeping, halves: BTreeMap<u16, Half>, cached_bytes: usize,
    highest: Option<u16>, last_clock: Option<Instant>, closed: bool,
}
impl Default for PathReceiver { fn default() -> Self { Self { bookkeeping: SequenceBookkeeping::default(), halves: BTreeMap::new(),
    cached_bytes: 0, highest: None, last_clock: None, closed: false } } }
impl fmt::Debug for PathReceiver { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("PathReceiver")
    .field("closed", &self.closed).field("cached_halves", &self.halves.len()).field("data", &"<redacted>").finish() } }
impl PathReceiver {
    pub(super) fn reset_for_peer_clock(&mut self) {
        if self.closed { return; }
        self.bookkeeping = SequenceBookkeeping::default(); self.halves.clear(); self.cached_bytes = 0; self.highest = None;
        // Keep the ORIGINAL local monotonic guard; peer clock reset is not a
        // new owner/epoch and must not renew any caller's partial deadline.
    }
    pub fn has_partial(&self) -> bool { !self.halves.is_empty() }
    pub fn close(&mut self) { self.halves.clear(); self.cached_bytes = 0; self.closed = true; }
    pub fn on_packet(&mut self, bytes: &[u8], now: Instant) -> Result<PathInput, TransportError> {
        if self.closed { return Err(TransportError::Closed); }
        let result = self.consume(bytes, now); if result.is_err() { self.close(); } result
    }
    fn consume(&mut self, bytes: &[u8], now: Instant) -> Result<PathInput, TransportError> {
        if self.last_clock.is_some_and(|last| now < last) { return Err(TransportError::InvalidPacket); }
        self.last_clock = Some(now);
        let (header, body) = decode_path_header(bytes)?;
        let observation = self.bookkeeping.observe(header.sequence);
        if observation == ReceiveObservation::FirstOrReset { self.halves.clear(); self.cached_bytes = 0; self.highest = Some(header.sequence); }
        if self.highest.is_none_or(|highest| header.sequence.wrapping_sub(highest) as i16 > 0) { self.highest = Some(header.sequence); }
        // Expire on every admitted input as a conservative local retention
        // rule; native pairing also performs this check before consuming halves.
        let highest = self.highest.unwrap_or(header.sequence);
        let cached_bytes = &mut self.cached_bytes;
        self.halves.retain(|&sequence, half| {
            let keep = now.duration_since(half.received) < HALF_AGE && (highest.wrapping_sub(sequence) as i16) < 1000;
            if !keep { *cached_bytes -= half.bytes.len(); } keep
        });
        match header.packet_kind {
            2 => return Ok(PathInput::Probe { header, echo: decode_probe(body)? }),
            3 if body.is_empty() => return Ok(PathInput::Feedback { header }),
            3 => return Err(TransportError::InvalidPacket),
            _ => {},
        }
        if body.is_empty() { return Err(TransportError::Truncated); }
        if header.fragment_part <= 1 {
            return Ok(PathInput::Data { observation, message: Some(PathMessage { first_header: header, last_header: None,
                body: TransportBytes::from_bytes(body.to_vec()) }) });
        }
        let peer = if header.fragment_part == 2 { header.sequence.wrapping_add(1) } else { header.sequence.wrapping_sub(1) };
        if let Some(half) = self.halves.get(&peer) {
            if half.header.fragment_part + header.fragment_part != 5 || half.header.packet_kind != header.packet_kind {
                return Err(TransportError::InvalidFragment);
            }
            if body.len() > MAX_ROUTED_BODY_BYTES - half.bytes.len() { return Err(TransportError::TooLarge); }
            let half = self.halves.remove(&peer).ok_or(TransportError::InvalidFragment)?;
            self.cached_bytes -= half.bytes.len();
            let mut joined = Vec::with_capacity(half.bytes.len() + body.len());
            let (first_header, last_header) = if header.fragment_part == 2 {
                joined.extend_from_slice(body); joined.extend_from_slice(&half.bytes); (header, half.header)
            } else {
                joined.extend_from_slice(&half.bytes); joined.extend_from_slice(body); (half.header, header)
            };
            return Ok(PathInput::Data { observation, message: Some(PathMessage { first_header, last_header: Some(last_header),
                body: TransportBytes::from_bytes(joined) }) });
        }
        if let Some(half) = self.halves.get(&header.sequence) {
            if half.header.packet_kind != header.packet_kind || half.header.fragment_part != header.fragment_part || half.bytes != body {
                return Err(TransportError::InvalidFragment);
            }
            return Ok(PathInput::Data { observation, message: None });
        }
        if self.halves.len() >= MAX_CACHED_HALVES || body.len() > MAX_CACHED_BYTES - self.cached_bytes { return Err(TransportError::TooLarge); }
        self.cached_bytes += body.len(); self.halves.insert(header.sequence, Half { header, bytes: body.to_vec(), received: now });
        Ok(PathInput::Data { observation, message: None })
    }
    pub fn finish_eof(&mut self) -> Result<(), TransportError> {
        if self.closed { return Err(TransportError::Closed); }
        let partial = self.has_partial(); self.close(); if partial { Err(TransportError::Truncated) } else { Ok(()) }
    }
}

/// Original Router-agent connection control over the separately verified
/// endpoint packet boundary. This is NOT an SDK login or incoming grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouterConnectError {
    Configuration, Pending, Timeout, ClockRollback, Rejected, Protocol,
    // Initial logical address assignment only. Never retain the remote text,
    // result value, address or other response material in a diagnostic.
    AssignmentRpcError, AssignmentDeclined, AssignmentReason, AssignmentInvalid,
    AssignmentHintRejected, AssignmentDeclinedAgain,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouterConnectPhase { Initial, Pending, Connected, Closed }
fn timing_error(error: super::router_timing::TimingError) -> RouterConnectError {
    match error { super::router_timing::TimingError::ClockRollback => RouterConnectError::ClockRollback, _ => RouterConnectError::Protocol }
}

pub struct PreparedRouterConnect {
    owner: super::session::AttemptOwner,
    scope: super::rpc_pending::RpcConnectionScope,
    packets: Vec<TransportBytes>,
}
impl PreparedRouterConnect {
    pub fn packets_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope) -> Option<&[TransportBytes]> {
        if &self.owner == owner && self.scope.matches(scope) && self.scope.is_open() { Some(&self.packets) } else { None }
    }
}
impl fmt::Debug for PreparedRouterConnect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("PreparedRouterConnect(<redacted>)") }
}
/// Node-level transport controls, not a new Router connection or ARC call.
pub(super) struct PreparedRouterControl {
    owner: super::session::AttemptOwner, scope: super::rpc_pending::RpcConnectionScope, packets: Vec<TransportBytes>,
}
impl PreparedRouterControl {
    pub fn packets_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope) -> Option<&[TransportBytes]> {
        if &self.owner == owner && self.scope.matches(scope) && self.scope.is_open() { Some(&self.packets) } else { None }
    }
}
impl fmt::Debug for PreparedRouterControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("PreparedRouterControl(<redacted>)") }
}

pub(super) struct PreparedRouterDatagram {
    owner: super::session::AttemptOwner, scope: super::rpc_pending::RpcConnectionScope,
    permit: super::router_ports::PortTransmitPermit, packets: Vec<TransportBytes>,
}
impl PreparedRouterDatagram {
    pub fn packets_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope) -> Option<&[TransportBytes]> {
        if &self.owner != owner || !self.scope.matches(scope) || !self.scope.is_open() { return None; }
        self.permit.address_for(owner, scope)?; Some(&self.packets)
    }
}
impl fmt::Debug for PreparedRouterDatagram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("PreparedRouterDatagram(<redacted>)") }
}

pub struct RouterAssignment {
    owner: super::session::AttemptOwner,
    scope: super::rpc_pending::RpcConnectionScope,
    router: u32,
    node: u32,
}
impl RouterAssignment {
    /// Logical native IDs, not an OS address/port or SDK/hosting permission.
    pub fn ids_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope) -> Option<(u32, u32)> {
        if &self.owner == owner && self.scope.matches(scope) && self.scope.is_open() { Some((self.router, self.node)) } else { None }
    }
}
impl fmt::Debug for RouterAssignment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("RouterAssignment(<redacted>)") }
}

/// Original endpoint/query capture, not a mutable current-account lookup.
struct PendingResolve { call_id: i32, scheme: Vec<u8>, query: Vec<u8>, port: u16, deadline: Instant }
struct PendingPeer { call_id: i32, target: super::router_peer::PeerTarget, local: (u32, u32), deadline: Instant }
impl Drop for PendingResolve { fn drop(&mut self) { self.scheme.zeroize(); self.query.zeroize(); } }

pub struct PreparedRouterResolve {
    owner: super::session::AttemptOwner, scope: super::rpc_pending::RpcConnectionScope,
    call_id: i32, packets: Vec<TransportBytes>,
}
impl PreparedRouterResolve {
    pub fn call_id(&self) -> i32 { self.call_id }
    pub fn packets_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope) -> Option<&[TransportBytes]> {
        if &self.owner == owner && self.scope.matches(scope) && self.scope.is_open() { Some(&self.packets) } else { None }
    }
}
impl fmt::Debug for PreparedRouterResolve {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("PreparedRouterResolve(<redacted>)") }
}

/// Only a complete, matched clientResolveHosts reply can create this object.
/// The original endpoint's scheme/host/port and original live scope all remain
/// required. Returned IDs cannot authorize an OS socket, SDK login or receiver.
pub struct RouterResolution {
    owner: super::session::AttemptOwner, scope: super::rpc_pending::RpcConnectionScope,
    call_id: i32, scheme: Vec<u8>, query: Vec<u8>, port: u16, hosts: Vec<RouterLogicalHost>,
}
impl RouterResolution {
    pub fn call_id(&self) -> i32 { self.call_id }
    pub fn hosts_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        endpoint: &ReferenceEndpoint) -> Option<&[RouterLogicalHost]> {
        if &self.owner != owner || !self.scope.matches(scope) || !self.scope.is_open()
            || endpoint.scheme() != self.scheme.as_slice() || endpoint.port() != self.port { return None; }
        match endpoint.router_host().ok()? {
            RouterHost::Query(query) if query == self.query.as_slice() => Some(&self.hosts), _ => None,
        }
    }
}
impl Drop for RouterResolution { fn drop(&mut self) { self.scheme.zeroize(); self.query.zeroize(); self.hosts.clear(); } }
impl fmt::Debug for RouterResolution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("RouterResolution(<redacted>)") }
}

/// Endpoint-TLS/path-validated data still awaiting logical port/Channel checks.
/// Retaining it prevents a control reply in the same TLS group from discarding
/// application traffic. This boundary deliberately grants no Common plaintext.
pub struct VerifiedRouterData {
    owner: super::session::AttemptOwner, scope: super::rpc_pending::RpcConnectionScope, message: PathMessage,
    port_order: super::router_ports::PortOrder, received_at: Instant,
    node_control: Option<super::router_control::NodeControl>,
}
impl VerifiedRouterData {
    pub fn message_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope) -> Option<&PathMessage> {
        if &self.owner == owner && self.scope.matches(scope) && self.scope.is_open() { Some(&self.message) } else { None }
    }
    pub(super) fn admission_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope)
        -> Option<(&PathMessage, &super::router_ports::PortOrder, Instant)> {
        Some((self.message_for(owner, scope)?, &self.port_order, self.received_at))
    }
    pub(super) fn node_control_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope)
        -> Option<&super::router_control::NodeControl> {
        self.message_for(owner, scope)?; self.node_control.as_ref()
    }
}
impl fmt::Debug for VerifiedRouterData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("VerifiedRouterData(<redacted>)") }
}

/// Do not scan an arbitrary error string for digits. Accept just the protocol
/// marker and a canonical nonzero u16; never interpret a host, URL or port.
fn assignment_hint(reason: &[u8]) -> Option<i32> {
    let digits = reason.strip_prefix(b"Router.")?;
    if !(1..=5).contains(&digits.len()) || digits[0] == b'0' || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse::<u16>().ok().map(i32::from)
}

pub struct RouterConnectTracker {
    owner: super::session::AttemptOwner,
    scope: super::rpc_pending::RpcConnectionScope,
    router_id: i32,
    nonce: u32,
    hello_source: Option<u16>,
    // Per-connection RPC correlation, unrelated to credentials or the node ID.
    agent_prefix: Option<[u8; 12]>,
    assignment_call: i32,
    allowed_backends: Vec<i32>,
    pending_backend: Option<i32>,
    backend_changed: bool,
    access: Vec<(&'static [u8], zeroize::Zeroizing<Vec<u8>>)>,
    next_control_id: Option<i32>,
    pending_resolve: Option<PendingResolve>,
    pending_peer: Option<PendingPeer>,
    peer_binding: Option<super::router_peer::PeerBinding>,
    resolution: Option<RouterResolution>,
    data: Vec<VerifiedRouterData>,
    port_clock: super::router_ports::PortClock,
    assigned_ids: Option<(u32, u32)>,
    node_levels: [u8; 4],
    node_report: Option<(super::router_control::RouterReport, Instant)>,
    pending_feedback: usize,
    data_bytes: usize,
    mtu: usize,
    sequence: u16,
    deadline: Instant,
    last_now: Instant,
    phase: RouterConnectPhase,
    path_timing: super::router_timing::PathTiming,
    receiver: PathReceiver,
    common: super::transport_packets::CallAssembler,
}
impl fmt::Debug for RouterConnectTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("RouterConnectTracker(<redacted>)") }
}
impl RouterConnectTracker {
    /// Bind before any IO. ri is captured from the original selected endpoint;
    /// accessKey/accessAuth must be a proven shared-context pair, never a phone
    /// token/SipPwd substitute. Fresh native node is zero. No default host/root,
    /// reverse address or original-owner replacement is inferred here.
    pub(super) fn for_original(owner: super::session::AttemptOwner, scope: super::rpc_pending::RpcConnectionScope,
        router_id: i32, nonce: u32, access: &[super::rpc_stream::RpcProperty<'_>], mtu: usize,
        sequence: u16, timeout: Duration, now: Instant) -> Result<Self, RouterConnectError> {
        if !scope.is_open() || router_id < -999 || router_id == 0 || nonce == 0 || !(16..=MAX_NETWORK_PACKET_BYTES).contains(&mtu)
            || timeout.is_zero() || timeout > Duration::from_secs(30) { return Err(RouterConnectError::Configuration); }
        if !access.is_empty() && (access.len() != 2 || ![b"accessKey".as_slice(), b"accessAuth".as_slice()].iter()
            .all(|key| access.iter().filter(|p| p.key == *key && !p.value.is_empty() && p.value.len() <= 4096).count() == 1)) {
            return Err(RouterConnectError::Configuration);
        }
        let access = access.iter().map(|p| {
            let key = if p.key == b"accessKey" { b"accessKey".as_slice() } else { b"accessAuth".as_slice() };
            (key, zeroize::Zeroizing::new(p.value.to_vec()))
        }).collect();
        let port_clock = super::router_ports::PortClock::for_original(owner.clone(), scope.clone());
        Ok(Self { owner, scope, router_id, nonce, hello_source: None, access, mtu, sequence, port_clock, assigned_ids: None, node_levels: [0; 4], node_report: None, pending_feedback: 0,
            agent_prefix: None, assignment_call: 1, allowed_backends: Vec::new(), pending_backend: None,
            backend_changed: false, next_control_id: Some(2), pending_resolve: None, pending_peer: None, peer_binding: None, resolution: None, data: Vec::new(), data_bytes: 0,
            deadline: now.checked_add(timeout).ok_or(RouterConnectError::Configuration)?, last_now: now,
            phase: RouterConnectPhase::Initial, path_timing: super::router_timing::PathTiming::new(now), receiver: PathReceiver::default(), common: super::transport_packets::CallAssembler::default() })
    }
    /// Exactly one logical port book shares this original tracker's ingress
    /// order. A new tracker/book cannot borrow already received data simply by
    /// carrying the same scope; queued data predates any replacement lease.
    pub(super) fn create_ports(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        first_candidate: u16, now: Instant) -> Result<Option<super::router_ports::RouterPorts>, super::router_ports::PortError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        super::router_ports::RouterPorts::for_original(owner.clone(), scope.clone(), self.port_clock.clone(), first_candidate, now).map(Some)
    }
    pub fn phase(&self) -> RouterConnectPhase { if self.scope.is_open() { self.phase } else { RouterConnectPhase::Closed } }
    pub fn close(&mut self) {
        self.pending_backend = None;
        self.allowed_backends.clear();
        self.phase = RouterConnectPhase::Closed; self.scope.close(); self.receiver.close(); self.path_timing.close(); self.common.close(); self.access.clear();
        self.pending_resolve = None; self.pending_peer = None; self.peer_binding = None; self.resolution = None; self.data.clear(); self.data_bytes = 0;
        self.assigned_ids = None; self.node_levels.fill(0); self.node_report = None; self.pending_feedback = 0;
    }
    fn accepts(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope) -> bool {
        &self.owner == owner && self.scope.matches(scope) && self.scope.is_open()
    }
    fn check_time(&mut self, now: Instant) -> Result<(), RouterConnectError> {
        let error = if now < self.last_now { Some(RouterConnectError::ClockRollback) }
            else if (self.phase != RouterConnectPhase::Connected && now >= self.deadline)
                || self.pending_resolve.as_ref().is_some_and(|pending| now >= pending.deadline)
                || self.pending_peer.as_ref().is_some_and(|pending| now >= pending.deadline) { Some(RouterConnectError::Timeout) } else { None };
        if let Some(error) = error { self.close(); return Err(error); }
        self.last_now = now; Ok(())
    }
    pub fn tick(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        now: Instant) -> Result<bool, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(false); }
        self.check_time(now)?; Ok(true)
    }
    pub(super) fn timing_for(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        now: Instant) -> Result<Option<super::packet_transport::RouterTiming>, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        self.check_time(now)?;
        match self.path_timing.timing(now) {
            Ok(timing) => Ok(Some(timing)),
            Err(error) => { self.close(); Err(timing_error(error)) },
        }
    }
    pub(super) fn metrics_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope)
        -> Option<super::router_timing::PathMetrics> {
        if !self.accepts(owner, scope) { return None; } self.path_timing.metrics().ok()
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        if !self.scope.is_open() { return None; }
        [self.pending_resolve.as_ref().map(|pending| pending.deadline), self.pending_peer.as_ref().map(|pending| pending.deadline),
            (self.phase != RouterConnectPhase::Connected).then_some(self.deadline)].into_iter().flatten().min()
    }
    /// Install only this path's authenticated reply. No OS endpoint, TLS name,
    /// account identity or Router assignment is derived from the greeting.
    pub(super) fn finish_hello(&mut self, peer_id: u32, source: u16, next_seq: u16, now: Instant) -> Result<(), RouterConnectError> {
        self.check_time(now)?;
        if self.phase != RouterConnectPhase::Initial || self.hello_source.is_some() || !self.scope.is_open()
            || self.router_id <= 0 || peer_id == 0 || source == 0 { return Err(RouterConnectError::Protocol); }
        self.nonce = peer_id;
        self.sequence = next_seq;
        self.hello_source = Some(source);
        Ok(())
    }
    pub(super) fn enable_jegotrip_agent(&mut self, prefix: [u8; 12], first: i32, backends: Vec<i32>) -> Result<(), RouterConnectError> {
        if self.phase() != RouterConnectPhase::Initial || self.hello_source.is_none() || self.agent_prefix.is_some()
            || !self.access.is_empty() || first <= 0 || first == i32::MAX || backends.len() > 16
            || backends.iter().any(|&id| id == self.router_id || !(1..=65535).contains(&id)) {
            return Err(RouterConnectError::Configuration);
        }
        self.allowed_backends = backends;
        self.agent_prefix = Some(prefix);
        self.assignment_call = first;
        self.next_control_id = first.checked_add(1);
        Ok(())
    }
    pub(super) fn follow_assignment(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        timing: super::packet_transport::RouterTiming, now: Instant) -> Result<Option<PreparedRouterConnect>, RouterConnectError> {
        if !self.accepts(owner,scope) { return Ok(None); }
        let Some(id) = self.pending_backend.take() else { return Ok(None); };
        self.check_time(now)?;
        if self.phase != RouterConnectPhase::Pending || self.assigned_ids.is_some() || self.backend_changed
            || self.agent_prefix.is_none() || !self.allowed_backends.contains(&id) {
            self.close(); return Err(RouterConnectError::AssignmentHintRejected);
        }
        let call = self.next_control_id.ok_or(RouterConnectError::Configuration)?;
        self.assignment_call = call;
        self.next_control_id = call.checked_add(1);
        self.backend_changed = true;
        self.router_id = id;
        self.phase = RouterConnectPhase::Initial;
        self.prepare(owner,scope,timing,now)
    }
    pub fn prepare(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        timing: super::packet_transport::RouterTiming, now: Instant) -> Result<Option<PreparedRouterConnect>, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        self.check_time(now)?;
        if self.phase != RouterConnectPhase::Initial { return Err(RouterConnectError::Pending); }
        use super::rpc_stream::Writer;
        let mut args = Writer::versioned().map_err(|_| RouterConnectError::Configuration)?;
        args.u32(0).map_err(|_| RouterConnectError::Configuration)?;
        args.u32(self.nonce).map_err(|_| RouterConnectError::Configuration)?;
        let method = if self.router_id > 0 {
            args.u32(self.router_id as u32).map_err(|_| RouterConnectError::Configuration)?;
            b"clientConnect1.RouterClient.Common".as_slice()
        } else { b"clientConnect3.RouterClient.Common".as_slice() };
        let args = args.finish();
        let packets = self.control_packets(self.assignment_call, method, args.expose_to_transport(), timing)?;
        self.phase = RouterConnectPhase::Pending;
        Ok(Some(PreparedRouterConnect { owner: self.owner.clone(), scope: self.scope.clone(), packets }))
    }
    fn control_packets(&mut self, call_id: i32, method: &[u8], arguments: &[u8],
        timing: super::packet_transport::RouterTiming) -> Result<Vec<TransportBytes>, RouterConnectError> {
        use super::rpc_stream::RpcProperty;
        let request = if let Some(prefix) = self.agent_prefix {
            super::rpc_envelope::encode_router_agent(call_id, prefix, method, arguments)
        } else {
            let mut metadata = vec![RpcProperty { key: b"id", value: b"Router" }, RpcProperty { key: b"arcVer", value: b"16777216" }];
            metadata.extend(self.access.iter().map(|(key, value)| RpcProperty { key, value }));
            super::rpc_envelope::encode_request(call_id, &metadata, method, arguments)
        }.map_err(|_| RouterConnectError::Configuration)?;
        let common = super::transport_packets::encode_call_packets(super::transport_packets::CallKind::Request,
            request.expose_to_transport(), super::transport_packets::TLS_FRAGMENT_THRESHOLD).map_err(|_| RouterConnectError::Configuration)?;
        let mut packets = Vec::new(); let mut sequence = self.sequence;
        for item in common {
            // Original Router-agent controls use the recovered fresh zero route,
            // not the logical destination of an AccountEntry/Channel packet.
            let route = super::router_packets::RouterRouting { tag: 0, flags: 0, path_words: &[],
                address1: super::router_packets::RouterAddress { mask: 0, label: 0, bytes: &[0, 0] },
                address2: super::router_packets::RouterAddress { mask: 0, label: 0, bytes: &[0, 0] } };
            let marked = self.hello_source.map(|_| {
                let payload = item.expose_to_transport();
                let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(payload.len() + 2));
                bytes.extend_from_slice(&[0xff, 0xff]);
                bytes.extend_from_slice(payload);
                bytes
            });
            let payload = marked.as_ref().map_or(item.expose_to_transport(), |bytes| bytes.as_slice());
            let body = super::router_packets::encode_routed_body(&route, payload).map_err(|_| RouterConnectError::Configuration)?;
            let timing = self.hello_source.map_or(timing, |source| super::packet_transport::RouterTiming {word1:source,word2:0,byte6:0});
            let mut framed = encode_path_packets(RouterHeader { sequence, word1: timing.word1,
                word2: timing.word2, byte6: timing.byte6, packet_kind: 1, fragment_part: 1 }, body.expose_to_transport(), self.mtu)
                .map_err(|_| RouterConnectError::Configuration)?;
            sequence = sequence.wrapping_add(framed.len() as u16); packets.append(&mut framed);
        }
        self.sequence = sequence; self.path_timing.note_transmission(); Ok(packets)
    }
    /// E33008: version1/0 followed by the query WITHOUT its initial arc@.
    /// Only one outstanding resolution per original path. The caller supplies
    /// an absolute deadline clamped to its original overall attempt budget;
    /// packet traffic and duplicate submissions cannot renew this deadline.
    pub fn prepare_resolve(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        endpoint: &ReferenceEndpoint, timing: super::packet_transport::RouterTiming, deadline: Instant, now: Instant)
        -> Result<Option<PreparedRouterResolve>, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        self.check_time(now)?;
        if self.phase != RouterConnectPhase::Connected || self.pending_resolve.is_some() || self.resolution.is_some()
            || self.pending_peer.is_some() || self.peer_binding.is_some() {
            return Err(RouterConnectError::Pending);
        }
        if deadline.checked_duration_since(now).is_none_or(|remaining| remaining.is_zero() || remaining > Duration::from_secs(30)) {
            return Err(RouterConnectError::Configuration);
        }
        let RouterHost::Query(query) = endpoint.router_host().map_err(|_| RouterConnectError::Configuration)? else {
            return Err(RouterConnectError::Configuration);
        };
        let call_id = self.next_control_id.ok_or(RouterConnectError::Configuration)?;
        let mut args = super::rpc_stream::Writer::versioned().map_err(|_| RouterConnectError::Configuration)?;
        args.bytes(query).map_err(|_| RouterConnectError::Configuration)?; let args = args.finish();
        let packets = self.control_packets(call_id, b"clientResolveHosts.RouterClient.Common", args.expose_to_transport(), timing)?;
        self.next_control_id = call_id.checked_add(1);
        self.pending_resolve = Some(PendingResolve { call_id, scheme: endpoint.scheme().to_vec(), query: query.to_vec(), port: endpoint.port(), deadline });
        Ok(Some(PreparedRouterResolve { owner: self.owner.clone(), scope: self.scope.clone(), call_id, packets }))
    }
    /// Capture only this tracker's unconsumed resolution, never a replacement
    /// tracker relabeled with the original scope. Numeric ARC endpoints require
    /// no name query but are still captured with this tracker's private clock.
    pub(super) fn capture_peer_target(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        endpoint: &ReferenceEndpoint, index: usize, now: Instant) -> Result<Option<super::router_peer::PeerTarget>, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        self.check_time(now)?;
        if self.phase != RouterConnectPhase::Connected || self.pending_resolve.is_some() || self.pending_peer.is_some() {
            return Err(RouterConnectError::Pending);
        }
        let target = super::router_peer::PeerTarget::capture(owner, scope, &self.port_clock, endpoint, self.resolution.as_ref(), index)?;
        self.resolution = None; Ok(Some(target))
    }
    pub(super) fn prepare_peer(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        target: &super::router_peer::PeerTarget, timing: super::packet_transport::RouterTiming, deadline: Instant, now: Instant)
        -> Result<Option<PreparedRouterResolve>, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        let Some((network, node, _)) = target.ids_for(owner, scope, &self.port_clock) else { return Ok(None); };
        self.check_time(now)?;
        if self.phase != RouterConnectPhase::Connected || self.pending_peer.is_some() || self.peer_binding.is_some()
            || self.pending_resolve.is_some() || self.resolution.is_some() { return Err(RouterConnectError::Pending); }
        if deadline.checked_duration_since(now).is_none_or(|left| left.is_zero() || left > Duration::from_secs(30)) { return Err(RouterConnectError::Configuration); }
        let local = self.assigned_ids.ok_or(RouterConnectError::Pending)?;
        let arguments = super::router_peer::encode_peer_arguments(self.router_id, local, self.nonce, (network, node))?;
        let call_id = self.next_control_id.ok_or(RouterConnectError::Configuration)?;
        let packets = self.control_packets(call_id, arguments.method, arguments.bytes.expose_to_transport(), timing)?;
        self.next_control_id = call_id.checked_add(1);
        self.pending_peer = Some(PendingPeer { call_id, target: target.clone(), local, deadline });
        Ok(Some(PreparedRouterResolve { owner: self.owner.clone(), scope: self.scope.clone(), call_id, packets }))
    }
    pub(super) fn take_peer_binding(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        target: &super::router_peer::PeerTarget) -> Option<super::router_peer::PeerBinding> {
        if !self.accepts(owner, scope) { return None; }
        self.peer_binding.as_ref()?.reply_for(owner, scope, &self.port_clock, target)?;
        self.peer_binding.take()
    }
    /// Return only this tracker's original clock after peer/port/local-ID
    ///checks. A Channel claim cannot be bootstrapped with an equal new tracker.
    pub(super) fn channel_clock(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        lease: &super::router_ports::PortLease, peer: &super::router_peer::PeerBinding) -> Option<super::router_ports::PortClock> {
        if !self.accepts(owner, scope) { return None; }
        peer.target().ids_for(owner, scope, &self.port_clock)?;
        peer.reply_for(owner, scope, &self.port_clock, peer.target())?;
        let local = lease.address_for_clock(owner, scope, &self.port_clock)?;
        if self.local_node().ok()? != (local.network, local.node) { return None; }
        Some(self.port_clock.clone())
    }
    pub(super) fn prepare_datagram(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        lease: &super::router_ports::PortLease, peer: &super::router_peer::PeerBinding, tag: u32, priority: u8,
        payload: &[u8], timing: super::packet_transport::RouterTiming, now: Instant) -> Result<Option<PreparedRouterDatagram>, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        let Some(ids) = peer.target().ids_for(owner, scope, &self.port_clock) else { return Ok(None); };
        let Some(reply) = peer.reply_for(owner, scope, &self.port_clock, peer.target()) else { return Ok(None); };
        let Some(local) = lease.address_for_clock(owner, scope, &self.port_clock) else { return Ok(None); };
        let Some(permit) = lease.transmit_permit(owner, scope, &self.port_clock) else { return Ok(None); };
        self.check_time(now)?;
        if self.local_node()? != (local.network, local.node) { return Err(RouterConnectError::Protocol); }
        if payload.is_empty() { return Err(RouterConnectError::Configuration); }
        let route = super::router_peer::relay_routing(local, ids, reply, self.node_report.as_ref().map(|(report, _)| report), tag, priority)?;
        let body = super::native_routing::encode_routing_body(&route, payload).map_err(|_| RouterConnectError::Configuration)?;
        let packets = encode_path_packets(RouterHeader { sequence: self.sequence, word1: timing.word1, word2: timing.word2,
            byte6: timing.byte6, packet_kind: 0, fragment_part: 1 }, body.expose_to_transport(), self.mtu).map_err(|_| RouterConnectError::Configuration)?;
        self.sequence = self.sequence.wrapping_add(packets.len() as u16); self.path_timing.note_transmission();
        Ok(Some(PreparedRouterDatagram { owner: self.owner.clone(), scope: self.scope.clone(), permit, packets }))
    }
    pub(super) fn report_for(&self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope)
        -> Option<(&super::router_control::RouterReport, Instant)> {
        if !self.accepts(owner, scope) { return None; }
        self.node_report.as_ref().map(|(report, received)| (report, *received))
    }
    /// D6429C responds to a kind2 timing probe with a kind3/type1 header, not
    /// an ARC reply or node-host acknowledgement. The original caller supplies
    /// its timing observation; this shares the same path wire sequence.
    pub(super) fn prepare_feedback(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        timing: super::packet_transport::RouterTiming, now: Instant) -> Result<Option<PreparedRouterControl>, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        self.check_time(now)?;
        if self.pending_feedback == 0 { return Ok(None); }
        let frame = encode_feedback(RouterHeader { sequence: self.sequence, word1: timing.word1, word2: timing.word2,
            byte6: timing.byte6, packet_kind: 3, fragment_part: 1 }).map_err(|_| RouterConnectError::Protocol)?;
        self.sequence = self.sequence.wrapping_add(1); self.pending_feedback -= 1; self.path_timing.note_transmission();
        Ok(Some(PreparedRouterControl { owner: self.owner.clone(), scope: self.scope.clone(), packets: vec![frame] }))
    }
    /// D47FF8: original allocated node, port0, kind0/type0 and ONE byte0.
    /// Uses the same wire sequence, without allocating/reusing any RPC call ID.
    pub(super) fn prepare_node_probe(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        timing: super::packet_transport::RouterTiming, now: Instant) -> Result<Option<PreparedRouterControl>, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        self.check_time(now)?;
        let (network, node) = self.local_node()?;
        let route = super::native_routing::Routing {
            source: super::native_routing::RouteAddress { mask: 3, network, node, ..Default::default() },
            destination: super::native_routing::RouteAddress { mask: 1, network, ..Default::default() }, ..Default::default() };
        self.node_packet(route, 0, timing).map(Some)
    }
    /// D47F08: reply only to an original, fully admitted node probe, exchanging
    /// its addresses after original-path restoration. Never reply to an Alive
    /// or timing packet, and never infer an OS endpoint from IP decorations.
    pub(super) fn prepare_node_reply(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        input: &VerifiedRouterData, timing: super::packet_transport::RouterTiming, now: Instant)
        -> Result<Option<PreparedRouterControl>, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        let Some((message, order, received)) = input.admission_for(owner, scope) else { return Ok(None); };
        if !self.port_clock.owns(order) || !matches!(input.node_control_for(owner, scope), Some(super::router_control::NodeControl::Probe)) { return Ok(None); }
        self.check_time(now)?;
        if now.checked_duration_since(received).is_none_or(|age| age >= Duration::from_secs(6)) { return Ok(None); }
        let (network, node) = self.local_node()?;
        let incoming = super::native_routing::decode_routing_body(message.body.expose_to_transport()).map_err(|_| RouterConnectError::Protocol)?;
        let mut source = incoming.routing.destination; source.mask |= 3; source.network = network; source.node = node;
        let mut destination = incoming.routing.source;
        if destination.mask & 1 == 0 { destination.mask |= 1; destination.network = network; }
        let route = super::native_routing::Routing { priority: incoming.routing.priority, source, destination, ..Default::default() };
        self.node_packet(route, 1, timing).map(Some)
    }
    fn local_node(&self) -> Result<(u16, u32), RouterConnectError> {
        if self.phase != RouterConnectPhase::Connected { return Err(RouterConnectError::Pending); }
        let (network, node) = self.assigned_ids.ok_or(RouterConnectError::Pending)?;
        let network = u16::try_from(network).map_err(|_| RouterConnectError::Configuration)?;
        if network == 0 || node == 0 || node == u32::MAX { return Err(RouterConnectError::Configuration); }
        Ok((network, node))
    }
    fn node_packet(&mut self, mut route: super::native_routing::Routing, opcode: u8,
        timing: super::packet_transport::RouterTiming) -> Result<PreparedRouterControl, RouterConnectError> {
        let (network, node) = self.local_node()?;
        if route.source.network != network || route.source.node != node || route.source.port != 0
            || route.destination.port != 0 || route.priority > 3 { return Err(RouterConnectError::Configuration); }
        // D47CEC: original local source implicit; source label0, destination
        // label is this original RouterItem's reported priority-indexed level.
        route.source.mask &= !3; route.source.label = 0;
        route.destination.label = self.node_levels[route.priority as usize];
        if route.destination.network == network { route.destination.mask &= !1; }
        let body = super::native_routing::encode_routing_body(&route, &[opcode]).map_err(|_| RouterConnectError::Configuration)?;
        // Native only fragments Packet_Normal; a node control must fit its MTU.
        if body.expose_to_transport().len() + HEADER_BYTES >= self.mtu { return Err(RouterConnectError::Configuration); }
        let frame = packet(RouterHeader { sequence: self.sequence, word1: timing.word1, word2: timing.word2,
            byte6: timing.byte6, packet_kind: 0, fragment_part: 0 }, body.expose_to_transport()).map_err(|_| RouterConnectError::Configuration)?;
        self.sequence = self.sequence.wrapping_add(1); self.path_timing.note_transmission();
        Ok(PreparedRouterControl { owner: self.owner.clone(), scope: self.scope.clone(), packets: vec![frame] })
    }
    pub fn take_resolution(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope) -> Option<RouterResolution> {
        if !self.accepts(owner, scope) { return None; } self.resolution.take()
    }
    pub fn take_data(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope) -> Option<Vec<VerifiedRouterData>> {
        if !self.accepts(owner, scope) { return None; }
        self.data_bytes = 0; Some(std::mem::take(&mut self.data))
    }
    pub fn on_packets(&mut self, owner: &super::session::AttemptOwner, scope: &super::rpc_pending::RpcConnectionScope,
        input: super::tls_engine::VerifiedEndpointPackets, now: Instant) -> Result<Option<RouterAssignment>, RouterConnectError> {
        if !self.accepts(owner, scope) { return Ok(None); }
        let Some(packets) = input.packets_for(owner, scope) else { return Ok(None); };
        self.check_time(now)?;
        let result = self.consume(packets, now);
        if result.is_err() { self.close(); }
        result
    }
    fn consume(&mut self, packets: &[TransportBytes], now: Instant) -> Result<Option<RouterAssignment>, RouterConnectError> {
        let mut assignment: Option<RouterAssignment> = None; let mut resolution: Option<RouterResolution> = None;
        let mut backend_hint = None;
        let mut node_report: Option<super::router_control::RouterReport> = None;
        let mut peer_reply: Option<super::router_peer::PeerReply> = None;
        for raw in packets {
            let (header, _) = decode_path_header(raw.expose_to_transport()).map_err(|_| RouterConnectError::Protocol)?;
            let observed = self.path_timing.observe(header, now).map_err(timing_error)?;
            if observed.reset_receiver { self.receiver.reset_for_peer_clock(); }
            if observed.feedback_due {
                if self.pending_feedback == 64 { return Err(RouterConnectError::Protocol); }
                self.pending_feedback += 1;
            }
            let path = self.receiver.on_packet(raw.expose_to_transport(), now).map_err(|_| RouterConnectError::Protocol)?;
            let message = match path {
                PathInput::Probe { .. } => {
                    if self.pending_feedback == 64 { return Err(RouterConnectError::Protocol); }
                    self.pending_feedback += 1; continue;
                }
                PathInput::Feedback { .. } | PathInput::Data { message: None, .. } => continue,
                PathInput::Data { message: Some(message), .. } => message,
            };
            if message.first_header.packet_kind == 0 {
                let route = super::native_routing::decode_routing_body(message.body.expose_to_transport()).map_err(|_| RouterConnectError::Protocol)?;
                let node_control = if message.first_header.fragment_part == 0 && route.routing.destination.port == 0 {
                    if route.routing.source.port != 0 { return Err(RouterConnectError::Protocol); }
                    Some(super::router_control::decode_node_control(route.payload).map_err(|_| RouterConnectError::Protocol)?)
                } else { None };
                if self.phase != RouterConnectPhase::Connected && assignment.is_none() {
                    // D4EA28 ignores original node controls while no local node
                    // has been assigned. They neither grant ports nor renew the
                    // fixed connect deadline. Unsolicited normal data still fails.
                    if node_control.is_some() { continue; }
                    return Err(RouterConnectError::Protocol);
                }
                if let Some(super::router_control::NodeControl::Report(report)) = &node_control {
                    let merged = node_report.get_or_insert_with(|| self.node_report.as_ref().map(|(prior, _)| prior.clone()).unwrap_or_default());
                    merged.merge_from(report).map_err(|_| RouterConnectError::Protocol)?;
                }
                let bytes = message.body.expose_to_transport().len();
                if self.data.len() >= 64 || bytes > MAX_CACHED_BYTES - self.data_bytes { return Err(RouterConnectError::Protocol); }
                self.data_bytes += bytes;
                let port_order = self.port_clock.stamp().map_err(|_| RouterConnectError::Protocol)?;
                self.data.push(VerifiedRouterData { owner: self.owner.clone(), scope: self.scope.clone(), message, port_order, received_at: now, node_control });
                continue;
            }
            if message.first_header.packet_kind != 1 { return Err(RouterConnectError::Protocol); }
            let route = super::router_packets::decode_routed_body(message.body.expose_to_transport()).map_err(|_| RouterConnectError::Protocol)?;
            let payload = if self.hello_source.is_some() {
                route.payload.strip_prefix(&[0xff, 0xff]).ok_or(RouterConnectError::Protocol)?
            } else { route.payload };
            let Some(common) = self.common.on_packet(payload).map_err(|_| RouterConnectError::Protocol)? else { continue; };
            if matches!(common.kind, super::transport_packets::CallKind::Ping | super::transport_packets::CallKind::Pong) { continue; }
            if common.kind != super::transport_packets::CallKind::Reply { return Err(RouterConnectError::Protocol); }
            let reply = super::rpc_envelope::decode_reply(common.payload.expose_to_transport()).map_err(|_| RouterConnectError::Protocol)?;
            if self.phase == RouterConnectPhase::Pending && reply.call_id != self.assignment_call { continue; }
            if self.phase == RouterConnectPhase::Pending {
                if reply.result_code != 0 { return Err(RouterConnectError::AssignmentRpcError); }
                let mut reader = super::rpc_stream::Reader::new(reply.result_stream).map_err(|_| RouterConnectError::Protocol)?;
                let accepted = reader.boolean().map_err(|_| RouterConnectError::Protocol)?;
                let router = if self.router_id > 0 { self.router_id as u32 } else { reader.u32().map_err(|_| RouterConnectError::Protocol)? };
                let node = reader.u32().map_err(|_| RouterConnectError::Protocol)?;
                let footer = super::rpc_stream::read_footer(&mut reader).map_err(|_| RouterConnectError::Protocol)?;
                reader.finish().map_err(|_| RouterConnectError::Protocol)?;
                if !accepted {
                    if self.backend_changed { return Err(RouterConnectError::AssignmentDeclinedAgain); }
                    if self.agent_prefix.is_none() || !footer.reason.starts_with(b"Router.") {
                        return Err(RouterConnectError::AssignmentDeclined);
                    }
                    let id = assignment_hint(footer.reason).filter(|id| self.allowed_backends.contains(id))
                        .ok_or(RouterConnectError::AssignmentHintRejected)?;
                    if !footer.properties.is_empty() || assignment.is_some() || backend_hint.is_some() || self.pending_backend.is_some() {
                        return Err(RouterConnectError::AssignmentHintRejected);
                    }
                    backend_hint = Some(id);
                    continue;
                }
                if backend_hint.is_some() || self.pending_backend.is_some() { return Err(RouterConnectError::AssignmentHintRejected); }
                if !footer.reason.is_empty() { return Err(RouterConnectError::AssignmentReason); }
                if router == 0 || node == 0 { return Err(RouterConnectError::AssignmentInvalid); }
                if let Some(prior) = &assignment {
                    if prior.router != router || prior.node != node { return Err(RouterConnectError::Protocol); }
                } else {
                    assignment = Some(RouterAssignment { owner: self.owner.clone(), scope: self.scope.clone(), router, node });
                }
            } else if let Some(pending) = self.pending_resolve.as_ref().filter(|pending| pending.call_id == reply.call_id) {
                if reply.result_code != 0 { return Err(RouterConnectError::Rejected); }
                let mut reader = super::rpc_stream::Reader::new(reply.result_stream).map_err(|_| RouterConnectError::Protocol)?;
                let accepted = reader.boolean().map_err(|_| RouterConnectError::Protocol)?;
                let count = reader.u32().map_err(|_| RouterConnectError::Protocol)?;
                if count > 32 { return Err(RouterConnectError::Protocol); }
                let mut hosts = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    let host = reader.bytes().map_err(|_| RouterConnectError::Protocol)?;
                    hosts.push(RouterLogicalHost::parse(host).map_err(|_| RouterConnectError::Protocol)?);
                }
                let footer = super::rpc_stream::read_footer(&mut reader).map_err(|_| RouterConnectError::Protocol)?;
                reader.finish().map_err(|_| RouterConnectError::Protocol)?;
                if !accepted || hosts.is_empty() || !footer.reason.is_empty() { return Err(RouterConnectError::Rejected); }
                if let Some(prior) = &resolution {
                    // Native path duplicates still reach the RPC layer. Parse
                    // the entire duplicate too; only an identical result is inert.
                    if prior.hosts != hosts { return Err(RouterConnectError::Protocol); }
                } else {
                    resolution = Some(RouterResolution { owner: self.owner.clone(), scope: self.scope.clone(), call_id: pending.call_id,
                        scheme: pending.scheme.clone(), query: pending.query.clone(), port: pending.port, hosts });
                }
            } else if let Some(pending) = self.pending_peer.as_ref().filter(|pending| pending.call_id == reply.call_id) {
                if reply.result_code != 0 { return Err(RouterConnectError::Rejected); }
                let decoded = super::router_peer::decode_peer_reply(reply.result_stream, self.router_id, pending.local)?;
                if peer_reply.as_ref().is_some_and(|prior| prior != &decoded) { return Err(RouterConnectError::Protocol); }
                peer_reply = Some(decoded);
            }
        }
        // Publish only after the ENTIRE endpoint-TLS group has parsed. Later
        // malformed packets close the scope and invalidate all retained results.
        if let Some(id) = backend_hint { self.pending_backend = Some(id); }
        if assignment.is_some() { self.phase = RouterConnectPhase::Connected; self.assigned_ids = assignment.as_ref().map(|original| (original.router, original.node)); }
        if let Some(report) = node_report { self.node_levels = report.levels; self.node_report = Some((report, now)); }
        if let Some(resolution) = resolution { self.pending_resolve = None; self.resolution = Some(resolution); }
        if let Some(reply) = peer_reply {
            let pending = self.pending_peer.take().ok_or(RouterConnectError::Protocol)?;
            self.peer_binding = Some(super::router_peer::PeerBinding::from_matched(pending.call_id, pending.target, reply));
        }
        Ok(assignment)
    }
}
impl Drop for RouterConnectTracker { fn drop(&mut self) { self.close(); } }

#[cfg(test)]
#[path = "native_router_tests.rs"]
mod tests;
