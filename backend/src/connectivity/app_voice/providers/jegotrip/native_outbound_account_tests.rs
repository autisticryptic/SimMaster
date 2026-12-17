//! Full synthetic hosted line, loopback Router, Endpoint and RTP peer only.
use super::*;
use n::credentials::Secret;
#[path="native_trunk_outbound_tests.rs"]
mod trunk;
const TARGET: &str = "+12025550101";

fn enabled(root: &str, port: u16, media: &str) -> AccountConfig {
    let mut config = account_config(root, port, false);
    config.credentials.sdk.account_identity = Secret::from_owned("+12025550100".into());
    config.profile.native_call_control = true;
    config.call_media = call_config(root, media).call_media;
    let settings = config.call_media.as_mut().unwrap();
    settings.native_lifecycle = Some(NativeCallLifecycleConfig { session_timer_seconds: 30 });
    settings.outbound_calls = true;
    config
}

#[test]
fn outbound_opt_in_roundtrips_and_requires_native_control_and_lifecycle() {
    let cert = Certificates::generate("IP:127.0.0.1");
    let mut config = enabled(&cert.root, 19001, &cert.root);
    config.validate(100).unwrap();
    let private = config.encode_private().unwrap();
    let restored = AccountConfig::decode_private(&private).unwrap();
    assert!(restored.runtime_calls().unwrap().unwrap().outbound_calls);
    config.call_media.as_mut().unwrap().native_lifecycle = None;
    assert!(config.validate(100).is_err());
    config.call_media.as_mut().unwrap().outbound_calls = false;
    let legacy = config.encode_private().unwrap();
    assert!(!std::str::from_utf8(&legacy).unwrap().contains("outbound_calls"));
    let old = AccountConfig::decode_private(&legacy).unwrap();
    assert!(!old.runtime_calls().unwrap().unwrap().outbound_calls);
    config.call_media.as_mut().unwrap().outbound_calls = true;
    config.profile.native_call_control = false;
    assert!(config.validate(100).is_err());
}

async fn create_result(peer: &mut CommonPeer, accepted: bool) -> std::net::SocketAddr {
    loop {
        let packet = peer.next().await.unwrap();
        let req = decode_request(&packet[1..]).unwrap();
        assert_eq!(req.method, n::rpc_batch::SWAP_CALLS_METHOD.as_bytes());
        let mut rd = Reader::versioned(req.arguments).unwrap(); rd.bytes().unwrap(); rd.bytes().unwrap();
        let batch = n::rpc_batch::read_payload(&mut rd).unwrap();
        if batch.requests.is_empty() {
            peer.send(&[reply(req.call_id, &n::runtime_backend::tests::swap_result(None, true, batch.fields))]).await;
            continue;
        }
        assert_eq!(batch.requests.len(), 1);
        let (&seq, nested) = batch.requests.iter().next().unwrap();
        assert_eq!(nested.method, n::rpc_calls::CREATE_METHOD);
        let mut args = Reader::versioned(nested.arguments).unwrap();
        assert_eq!(args.bytes().unwrap(), b"[username:+12025550101@fixture.invalid]");
        let properties = args.properties().unwrap();
        let sdp = properties.iter().find(|p| p.key == b"RseEx.SDP").unwrap().value;
        let local = PlainAudioOffer::trunk(sdp, true).unwrap().endpoint().unwrap();
        let mut body = Writer::new(); body.boolean(accepted).unwrap();
        if accepted { body.u64(NATIVE_ID).unwrap(); }
        body.u32(0).unwrap();
        let mut w = Writer::new(); w.boolean(true).unwrap();
        for word in [9, 2, 3, batch.fields[0], batch.fields[1], batch.fields[2]] { w.u32(word).unwrap(); }
        w.u32(0).unwrap(); w.u32(1).unwrap(); w.i32(seq).unwrap(); w.u32(0).unwrap();
        w.bytes(body.finish().expose_to_transport()).unwrap(); w.properties(&[]).unwrap(); w.bytes(b"").unwrap();
        peer.send(&[reply(req.call_id, w.finish().expose_to_transport())]).await;
        return local;
    }
}

async fn expect_control(peer: &mut CommonPeer, op: CallOperation) {
    let packet = non_poll(peer).await;
    let req = decode_request(&packet[1..]).unwrap();
    assert_eq!(req.method, op.method().as_bytes());
    assert!(req.metadata.iter().any(|p| p.key == b"id" && p.value == b"#CallServerEx"));
    let mut rd = Reader::versioned(req.arguments).unwrap(); assert_eq!(rd.u64().unwrap(), NATIVE_ID);
    let fields = rd.properties().unwrap();
    if op == CallOperation::KeepAlive {
        assert!(fields.iter().any(|p| p.key == b"RseEx.ConnDuration"));
        assert!(fields.iter().any(|p| p.key == b"RseEx.AcceptDuration"));
    } else { assert!(fields.is_empty()); }
    answer(peer, req.call_id, op, true, None).await;
}

#[derive(Clone, Copy, PartialEq)]
enum Mode { Accept, Cancel, Reject, Trunk }
async fn round_trip(mode: Mode) {
    let connect = matches!(mode, Mode::Accept | Mode::Trunk);
    let sdk = Certificates::generate("IP:127.0.0.1"); let media = Certificates::generate("IP:127.0.0.1");
    let router = TcpListener::bind("127.0.0.1:0").await.unwrap(); let port = router.local_addr().unwrap().port();
    let media_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("#fixture-endpoint:tcp -h 127.0.0.1 -p {};", media_listener.local_addr().unwrap().port());
    let operator = UdpSocket::bind("127.0.0.1:0").await.unwrap(); let peer_addr = operator.local_addr().unwrap();
    let temp = TempDatabase::new(); let manager = AccountManager::new(temp.database.clone());
    let mut config = enabled(&sdk.root, port, &media.root);
    let pbx = if mode == Mode::Trunk { Some(trunk::Pbx::install(&mut config).await) } else { None };
    let account = manager.create(config, 100).await.unwrap().account;
    let line = account.line_id; let rev = account.revision;
    let server = sdk.server_config(&TLS13);
    let (bound, local) = tokio::sync::oneshot::channel(); let (proceed, wait) = tokio::sync::oneshot::channel();
    let (done, stop) = tokio::sync::oneshot::channel(); let (beat, heartbeat) = tokio::sync::oneshot::channel();
    let serving = tokio::spawn(async move { bounded(async move {
        let mut peer = CommonPeer::open(router, server).await;
        let login = peer.next().await.unwrap(); let login = decode_request(&login[1..]).unwrap();
        peer.send(&[reply(login.call_id, &login_result())]).await;
        assert_eq!(hosting_call(&mut peer).await.1, b"4");
        let address = create_result(&mut peer, mode != Mode::Reject).await;
        bound.send(address).unwrap();
        if connect {
            wait.await.unwrap();
            let mut w = Writer::versioned().unwrap(); w.u64(NATIVE_ID).unwrap();
            let remote = pcma_sdp("192.0.2.10:4998".parse().unwrap());
            w.properties(&[RpcProperty { key: b"RseEx.SDP", value: &remote }, RpcProperty { key: b"calleeEp", value: endpoint.as_bytes() },
                RpcProperty { key: b"rtpGateway.cp", value: b"fixture-original-content" }]).unwrap();
            peer.send(&[direct(91, n::rpc_calls::ACCEPTED_METHOD.as_bytes(), w.finish().expose_to_transport(), b"CallClientEx", None)]).await;
            let ack = non_poll(&mut peer).await; assert_eq!(ack[0], 1); assert_eq!(decode_reply(&ack[1..]).unwrap().call_id, 91);
            expect_control(&mut peer, CallOperation::KeepAlive).await; beat.send(()).unwrap();
        }
        if mode != Mode::Reject { expect_control(&mut peer, CallOperation::Release).await; }
        stop.await.unwrap(); finish_account(&mut peer).await;
    }).await });
    let media_server = media.server(&TLS13);
    let (observed, sent) = tokio::sync::oneshot::channel();
    let media_task = tokio::spawn(async move { bounded(async move {
        if !connect { return; }
        let mut peer = MediaPeer::accept(media_listener, media_server).await;
        let req = peer.next_rpc().await.unwrap().unwrap(); n::account_call_test_support::assert_mpath_request(req.payload.expose_to_transport());
        peer.reply(true).await;
        let (packets, _) = tcp_mpath::encode_payload(0, 1, 1234, 0, &audio(17)).unwrap();
        peer.send_raw(packets[0].expose_to_transport()).await;
        let raw = peer.next_raw().await.unwrap().unwrap();
        let mut receiver = tcp_mpath::Receiver::default();
        let Some(MpathInput::Payload { channel: 0, payload, .. }) = receiver.on_packet(&raw, Instant::now()).unwrap() else { panic!("outbound PCMA") };
        assert_eq!(payload.expose_to_transport(), audio(18)); observed.send(()).unwrap(); peer.eof().await;
    }).await });
    manager.start(&line, rev, 100).await.unwrap();
    bounded(async { loop {
        let view = manager.get(&line, 100).await.unwrap();
        if view.incoming_call_ready {
            assert_eq!(view.manual_outbound_enabled.is_some(), pbx.is_none());
            assert_eq!(view.trunk_outbound_enabled.is_some(), pbx.is_some());
            assert!(!view.outbound_authorized); break;
        }
        tokio::task::yield_now().await;
    } }).await;
    let offer = pcma_sdp(peer_addr);
    let (nonce, result) = if let Some(pbx) = &pbx {
        let nonce = pbx.review(&manager, &line, rev, &offer).await;
        let result = bounded(manager.decide_trunk_call(&line, rev, TARGET, &nonce, true, 100)).await.map(Option::unwrap);
        (nonce, result)
    } else {
        let old = manager.prepare_outbound_call(&line, rev, TARGET, &offer, 100).await.unwrap();
        let nonce = manager.prepare_outbound_call(&line, rev, TARGET, &offer, 100).await.unwrap();
        assert!(manager.start_outbound_call(&line, rev, TARGET, &old, true, 100).await.is_err());
        assert!(manager.start_outbound_call(&line, rev, TARGET, &nonce, false, 100).await.is_err());
        assert!(manager.start_outbound_call(&line, rev, "+12025550102", &nonce, true, 100).await.is_err());
        assert!(manager.start_outbound_call(&line, rev + 1, TARGET, &nonce, true, 100).await.is_err());
        assert!(manager.decide_trunk_call(&line, rev, TARGET, &nonce, true, 100).await.is_err());
        let result = bounded(manager.start_outbound_call(&line, rev, TARGET, &nonce, true, 100)).await;
        (nonce, result)
    };
    let local = bounded(local).await.unwrap(); assert_ne!(local, peer_addr);
    if mode == Mode::Reject {
        assert_eq!(result.err(), Some("app_account_call_rejected"));
        assert!(manager.calls(&line).await.unwrap().is_empty());
    } else {
        let call = result.unwrap(); assert_eq!(call.phase, "dialing"); assert!(!call.media_active);
        assert_eq!(call.peer_source, "outbound_target");
        assert!(manager.answer_call(&line, rev, &call.id, offer, 100).await.is_err());
        if connect {
            if let Some(pbx) = &pbx { pbx.no_answer().await; }
            proceed.send(()).unwrap(); bounded(heartbeat).await.unwrap();
            call_phase(&manager, &line, &call.id, "connected").await;
            if let Some(pbx) = &pbx { pbx.ack(local).await; }
            let mut bytes = [0; 1024]; let (len, from) = bounded(operator.recv_from(&mut bytes)).await.unwrap();
            assert_eq!(from, local); assert_eq!(&bytes[..len], audio(17));
            operator.send_to(&audio(18), local).await.unwrap(); bounded(sent).await.unwrap();
        }
        let ended = if let Some(pbx) = &pbx {
            pbx.bye().await;
            call_phase(&manager, &line, &call.id, "ended").await;
            manager.call(&line, &call.id).await.unwrap()
        } else { bounded(manager.hangup_call(&line, rev, &call.id, 100)).await.unwrap() };
        assert_eq!(ended.phase, "ended");
        let record = temp.database.get_call_by_id(call.history_id).unwrap().unwrap();
        assert_eq!(record.direction, "outgoing"); assert_eq!(record.answered, connect); assert!(record.end_time.is_some());
    }
    assert!(manager.start_outbound_call(&line, rev, TARGET, &nonce, true, 100).await.is_err());
    assert!(manager.decide_trunk_call(&line, rev, TARGET, &nonce, true, 100).await.is_err());
    assert!(manager.get(&line, 100).await.unwrap().incoming_message_ready);
    bounded(media_task).await.unwrap(); let _rebound = UdpSocket::bind(local).await.unwrap();
    done.send(()).unwrap(); bounded(manager.stop(&line, rev, 100)).await.unwrap(); bounded(serving).await.unwrap();
}
#[tokio::test]
async fn hosted_outbound_duplex_pcma_heartbeat_and_release() { Box::pin(round_trip(Mode::Accept)).await; }
#[tokio::test]
async fn hosted_outbound_cancel_before_answer_releases_socket_and_history() { Box::pin(round_trip(Mode::Cancel)).await; }
#[tokio::test]
async fn hosted_outbound_rejection_keeps_inbox_and_never_redials() { Box::pin(round_trip(Mode::Reject)).await; }
#[tokio::test]
async fn hosted_trunk_approval_cancel_reuse_duplex_pcma_and_bye() { Box::pin(round_trip(Mode::Trunk)).await; }
