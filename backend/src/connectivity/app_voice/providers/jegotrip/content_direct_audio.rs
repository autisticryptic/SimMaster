//! Dedicated Router/TLS paths for the Endpoint and ContentDirect of one
//! accepted call. Both channels and the local RTP socket live in one task.
use super::*;
use crate::connectivity::app_voice::providers::jegotrip::{
    common_control::ControlError, common_runtime::{CommonIoError, CommonPath}, media_endpoint::VirtualRoute,
    netstream_runtime::{NetstreamError, NetstreamPath}, router_ports::{ListenProtocol, PortLease},
    router_runtime::{RouterIoError, RouterPath}, rpc_endpoint::{self, CONNECT_DIRECT_METHOD},
    rpc_envelope::{decode_reply, encode_request}, rpc_stream::{CodecError, RpcProperty},
    reliable_channel::ProbeMode, runtime_backend::RuntimeProfile, transport_packets::TransportBytes,
};

const DIRECT_ID: i32 = 2;
const DIRECT_PATH: u8 = 2;

fn common_error(err: CommonIoError) -> MediaError {
    match err {
        CommonIoError::Scope => MediaError::Scope,
        CommonIoError::Timeout | CommonIoError::Control(ControlError::Timeout)
            | CommonIoError::Netstream(NetstreamError::Timeout | NetstreamError::Router(RouterIoError::Timeout)) => MediaError::Timeout,
        CommonIoError::Control(ControlError::RemoteReleased) => MediaError::Closed,
        CommonIoError::Netstream(_) => MediaError::Io,
        _ => MediaError::Protocol,
    }
}

// The physical Router gates are separate from both the call and its media
// handle. Hold the latter only over a nonblocking poll, never over an await.
async fn guarded<T>(plan: &MediaEndpointPlan, end: Instant, op: impl Future<Output=Result<T,MediaError>>)
    -> Result<T, MediaError> {
    let mut op = Box::pin(op);
    let poll = poll_fn(|cx| {
        if Instant::now() >= end { return Poll::Ready(Err(MediaError::Timeout)); }
        plan.with_io_gate(|| op.as_mut().poll(cx)).unwrap_or(Poll::Ready(Err(MediaError::Scope)))
    });
    let result = tokio::time::timeout_at(end.into(), poll).await.map_err(|_| MediaError::Timeout)??;
    check_deadline(Some(end))?;
    if !plan.live() { return Err(MediaError::Scope); }
    Ok(result)
}

async fn open_router(plan: &MediaEndpointPlan, profile: &RuntimeProfile, end: Instant) -> Result<RouterPath,MediaError> {
    let (policy, access, mut timeouts) = profile.media_router().ok_or(MediaError::Configuration)?;
    timeouts.startup = timeouts.startup.min(end.saturating_duration_since(Instant::now()));
    let scope = RpcConnectionScope::fresh();
    guarded(plan, end, async {
        RouterPath::open(plan.owner().clone(), scope, policy, &access, timeouts).await.map_err(|err| match err {
            RouterIoError::Timeout => MediaError::Timeout,
            RouterIoError::Tls(reason) => tls_error(reason),
            _ => MediaError::Io,
        })
    }).await
}

async fn open_channel(plan: &MediaEndpointPlan, router: RouterPath, route: &VirtualRoute,
    reserved: Option<PortLease>, end: Instant) -> Result<CommonPath, MediaError> {
    let partial = plan.profile().partial_timeout;
    guarded(plan, end, async {
        let path = NetstreamPath::open_reserved(router, route.endpoint(), 0, end, partial, reserved)
            .await.map_err(|_| MediaError::Io)?;
        CommonPath::from_original(path, partial, None).map_err(common_error)
    }).await
}

async fn exchange(plan: &MediaEndpointPlan, path: &mut CommonPath, request: &[u8], id: i32, end: Instant)
    -> Result<TransportBytes, MediaError> {
    let owner = plan.owner();
    let scope = path.scope();
    if !path.is_open_for(owner, &scope) { return Err(MediaError::Scope); }
    guarded(plan, end, async {
        if !path.send_call(owner, &scope, CallKind::Request, request, end).await.map_err(common_error)? {
            return Err(MediaError::Scope);
        }
        let group = path.receive_calls(owner, &scope, end).await.map_err(common_error)?.ok_or(MediaError::Closed)?;
        let calls = path.calls_for(owner, &scope, &group).ok_or(MediaError::Scope)?;
        let [call] = calls else { return Err(MediaError::Protocol); };
        let bytes = call.payload.expose_to_transport();
        if call.kind != CallKind::Reply || decode_reply(bytes).map_err(|_| MediaError::Protocol)?.call_id != id {
            return Err(MediaError::Protocol);
        }
        Ok(TransportBytes::from_bytes(bytes.to_vec()))
    }).await
}

struct Channels { endpoint: CommonPath, direct: CommonPath }

async fn connect(plan: &mut MediaEndpointPlan, profile: &RuntimeProfile, end: Instant)
    -> Result<(Channels, OwnedMediaEndpointReply), MediaError> {
    let owner = plan.owner().clone();
    let router = open_router(plan, profile, end).await?;
    let mut endpoint = open_channel(plan, router, plan.virtual_route().ok_or(MediaError::Scope)?, None, end).await?;
    // Reserve on the actual media Router before advertising a logical port.
    let mut media_router = open_router(plan, profile, end).await?;
    let scope = media_router.scope();
    let lease = guarded(plan, end, async {
        media_router.listen(&owner, &scope, ListenProtocol::Arc, None, false, end).await
            .map_err(|_| MediaError::Io)?.ok_or(MediaError::Scope)
    }).await?;
    let port = lease.address_for(&owner, &scope).ok_or(MediaError::Scope)?.port;
    let request = plan.routed_request(port)?;
    let reply = exchange(plan, &mut endpoint, request.expose_to_transport(), 1, end).await?;
    let accepted = plan.on_reply(&owner, &plan.scope(), reply.expose_to_transport())?.ok_or(MediaError::Scope)?;
    let target = accepted.direct_route(plan)?;
    let mut direct = open_channel(plan, media_router, &target, Some(lease), end).await?;
    if direct.logical_port() != Some(port) || !direct.scope().matches(&scope) { return Err(MediaError::Scope); }
    direct.enable_media().map_err(common_error)?;
    let args = rpc_endpoint::encode_direct_connect(plan.virtual_route().ok_or(MediaError::Scope)?)
        .map_err(|_| MediaError::Protocol)?;
    let request = encode_request(DIRECT_ID, &[RpcProperty { key: b"id", value: target.identity() }],
        CONNECT_DIRECT_METHOD, args.expose_to_transport()).map_err(|_| MediaError::Protocol)?;
    let reply = exchange(plan, &mut direct, request.expose_to_transport(), DIRECT_ID, end).await?;
    let result = decode_reply(reply.expose_to_transport()).map_err(|_| MediaError::Protocol)?;
    rpc_endpoint::decode_direct_connect(result.result_code, result.result_stream).map_err(|error| match error {
        CodecError::RemoteFailure => MediaError::DirectRejected,
        _ => MediaError::Protocol,
    })?;
    // Never deliver media retained before the positive ContentDirect reply.
    direct.drain_media().map_err(common_error)?;
    // Both channels need their own ACK-only maintenance even in silence.
    // The forward loop pumps their existing bounded flush paths every 10 ms.
    endpoint.enable_idle_probes(ProbeMode::Media).map_err(common_error)?;
    direct.enable_idle_probes(ProbeMode::Media).map_err(common_error)?;
    service(plan, &mut endpoint, end).await?;
    Ok((Channels { endpoint, direct }, accepted))
}

async fn service(plan: &MediaEndpointPlan, path: &mut CommonPath, end: Instant) -> Result<(), MediaError> {
    let scope = path.scope();
    guarded(plan, end, async {
        if path.try_receive_calls(plan.owner(), &scope, end).await.map_err(common_error)?.is_some() {
            return Err(MediaError::Protocol);
        }
        if !path.is_open_for(plan.owner(), &scope) { return Err(MediaError::Closed); }
        Ok(())
    }).await
}

async fn forward(plan: &MediaEndpointPlan, mut paths: Channels, relay: &AudioRelay, counts: &RtpCounts)
    -> Result<(), MediaError> {
    let mut receiver = tcp_mpath::Receiver::default();
    let mut outgoing = Zeroizing::new(vec![0; tcp_mpath::MAX_MPATH_PAYLOAD + 1]);
    let start = Instant::now();
    let mut sequence = 0;
    let mut poll = tokio::time::interval(Duration::from_millis(10));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let end = Instant::now() + plan.profile().io_timeout;
        tokio::select! {
            _ = poll.tick() => {
                service(plan, &mut paths.endpoint, end).await?;
                service(plan, &mut paths.direct, end).await?;
                receiver.expire(Instant::now()).map_err(|_| MediaError::Protocol)?;
                for frame in paths.direct.drain_media().map_err(common_error)? {
                    let packet = receiver.on_packet(frame.expose_to_transport(), Instant::now()).map_err(|_| MediaError::Protocol)?;
                    let Some(MpathInput::Payload { header, channel: 0, payload }) = packet else { continue; };
                    if header.path != DIRECT_PATH { continue; }
                    let data = payload.expose_to_transport();
                    let kind = relay.admitted_kind(data)?;
                    send_asterisk(plan, relay, data, Some(end)).await?;
                    if kind == AudioPacketKind::Rtp {
                        counts.downlink.fetch_add(1, Ordering::Relaxed);
                        if let Some(metrics) = &relay.metrics { metrics.record_rtp_to_asterisk(data.len()); }
                    }
                }
            }
            packet = read_asterisk(plan, relay, &mut outgoing) => {
                let (size, source) = packet?;
                if source != relay.peer { continue; }
                if size > tcp_mpath::MAX_MPATH_PAYLOAD { return Err(MediaError::Protocol); }
                let kind = relay.admitted_kind(&outgoing[..size])?;
                let (frames, next) = tcp_mpath::encode_payload(DIRECT_PATH, sequence, start.elapsed().as_millis() as u16,
                    0, &outgoing[..size]).map_err(|_| MediaError::Protocol)?;
                for frame in frames {
                    guarded(plan, end, async {
                        paths.direct.send_media(frame.expose_to_transport(), end).await.map_err(common_error)
                    }).await?;
                }
                sequence = next;
                if kind == AudioPacketKind::Rtp {
                    counts.uplink.fetch_add(1, Ordering::Relaxed);
                    if let Some(metrics) = &relay.metrics { metrics.record_rtp_from_asterisk(size); }
                }
            }
        }
    }
}

pub(super) async fn run_direct(mut plan: MediaEndpointPlan, profile: Arc<RuntimeProfile>, relay: AudioRelay,
    sender: &mut Option<oneshot::Sender<Result<AudioReady, MediaError>>>, counts: &RtpCounts) -> Result<(), MediaError> {
    let scope = plan.scope();
    let ticket = plan.ticket();
    let end = Instant::now() + plan.profile().rpc_timeout.min(Duration::from_secs(30));
    let work = async {
        let (paths, endpoint) = Box::pin(connect(&mut plan, &profile, end)).await?;
        let ready = AudioReady { endpoint, ticket: ticket.captured_copy(), scope: scope.clone(), local: relay.bound.local };
        let completion = sender.take().ok_or(MediaError::Scope)?;
        plan.with_io_gate(|| {
            check_deadline(Some(end))?;
            completion.send(Ok(ready)).map_err(|_| MediaError::Closed)
        }).ok_or(MediaError::Scope)??;
        let _metrics = MetricsGuard { metrics: relay.metrics.clone(), started: true };
        if let Some(metrics) = &relay.metrics { metrics.relay_started(); }
        Box::pin(forward(&plan, paths, &relay, counts)).await
    };
    tokio::select! { biased;
        _ = ticket.revoked() => Err(MediaError::Scope),
        _ = scope.closed() => Err(MediaError::Closed),
        result = work => result,
    }
}
