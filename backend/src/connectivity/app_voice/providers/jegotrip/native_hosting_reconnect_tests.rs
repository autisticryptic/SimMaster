//! One persisted line across two isolated Router/TLS connections. Reuse the
//! provider's call ID to exercise the local identity boundary after reconnect.
use super::*;
use n::{account_config::ReconnectPolicy, account_runtime::unix_now};
use tokio::sync::oneshot;

async fn register(peer: &mut CommonPeer) {
    let packet = peer.next().await.unwrap();
    let login = decode_request(&packet[1..]).unwrap();
    assert_eq!(login.method, n::rpc_login::LOGIN_SESSION_METHOD.as_bytes());
    peer.send(&[reply(login.call_id, &login_result())]).await;
    assert_eq!(hosting_call(peer).await.1, b"4");
}

async fn offline_page(peer: &mut CommonPeer, expected: i64, position: i64, high: i64) {
    let packet = non_poll(peer).await;
    let request = decode_request(&packet[1..]).unwrap();
    assert_eq!(request.method, n::rpc_offline::GET_OFFLINE_METHOD.as_bytes());
    let mut args = Reader::versioned(request.arguments).unwrap();
    assert_eq!(args.bytes().unwrap(), b"fixture-user");
    assert_eq!(args.bytes().unwrap(), b"fixture-original-selector");
    assert_eq!(args.i64().unwrap(), expected);
    assert_eq!(args.u32().unwrap(), 100);
    args.finish().unwrap();
    let mut sms = Writer::new();
    sms.bytes(b"Sip.Request").unwrap();
    sms.properties(&[
        RpcProperty { key: b"mtcSmgwMessageFromKey", value: b"fixture-sender" },
        RpcProperty { key: b"MTCSMGWMESSAGEKEY", value: format!("offline-{position}").as_bytes() },
    ]).unwrap();
    sms.bytes(b"").unwrap();
    let mut page = Writer::new();
    page.boolean(true).unwrap();
    page.u32(1).unwrap();
    page.i64(position).unwrap();
    page.bytes(sms.finish().expose_to_transport()).unwrap();
    page.i64(high).unwrap();
    page.bytes(b"").unwrap();
    peer.send(&[reply(request.call_id, page.finish().expose_to_transport())]).await;
}

async fn invite(peer: &mut CommonPeer) {
    let offer = pcma_sdp("127.0.0.1:5006".parse().unwrap());
    let mut args = Writer::versioned().unwrap();
    args.u64(NATIVE_ID).unwrap();
    args.bytes(b"fixture-caller").unwrap();
    args.properties(&[
        RpcProperty { key: b"callServerEx.oid", value: b"#native-original-call" },
        RpcProperty { key: b"RseEx.SDP", value: &offer },
    ]).unwrap();
    peer.send(&[direct(91, n::rpc_calls::INVITED_METHOD.as_bytes(), args.finish().expose_to_transport(), b"CallClientEx", None)]).await;
    assert_eq!(next_reply_for_selector(peer, 91, b"fixture-original-selector").await, [0,1,0,0,0,0]);
    let (id, _) = control(peer, CallOperation::Inform).await;
    answer(peer, id, CallOperation::Inform, true, None).await;
}

async fn ringing(manager: &AccountManager, line: &str) -> n::account_calls::CallView {
    loop {
        let view = manager.get(line, unix_now()).await.unwrap();
        if view.incoming_call_ready && view.incoming_message_ready {
            if let Some(call) = manager.calls(line).await.unwrap().into_iter().find(|call| call.phase == "ringing") {
                return call;
            }
        }
        assert!(view.cleanup_error.is_none(), "{:?}", view.cleanup_error);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn reconnect_during_ring() {
    let cert = Certificates::generate("IP:127.0.0.1");
    let server = cert.server_config(&TLS13);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap().into_std().unwrap();
    let first = TcpListener::from_std(listener.try_clone().unwrap()).unwrap();
    let second = TcpListener::from_std(listener.try_clone().unwrap()).unwrap();
    let spare = TcpListener::from_std(listener).unwrap();
    let mut cfg = account_config(&cert.root, first.local_addr().unwrap().port(), true);
    cfg.cleanup_on_disconnect = true;
    cfg.reconnect = Some(ReconnectPolicy { max_attempts: 2, initial_delay_ms: 1000, max_delay_ms: 1000 });
    cfg.profile.native_call_control = true;
    cfg.profile.rpc_timeout_ms = 5000;
    cfg.profile.idle_poll_timeout_ms = Some(9000);
    cfg.call_media = call_config(&cert.root, &cert.root).call_media;
    let temp = TempDatabase::new();
    let manager = Arc::new(AccountManager::new(temp.database.clone()));
    manager.enable_reconnect_supervisor();
    let line = manager.create(cfg, unix_now()).await.unwrap().account.line_id;
    let media_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("#fixture-endpoint:tcp -h 127.0.0.1 -p {};", media_listener.local_addr().unwrap().port());
    let (disconnect, lost) = oneshot::channel();
    let (resume, resumed) = oneshot::channel();
    let (live, connected) = oneshot::channel();
    let (received, acked) = oneshot::channel();
    let sdk = tokio::spawn(async move {
        let mut peer = CommonPeer::open(first, server.clone()).await;
        register(&mut peer).await;
        offline_page(&mut peer, -1, 7, 7).await;
        invite(&mut peer).await;
        lost.await.unwrap();
        drop(peer);

        let mut peer = CommonPeer::open(second, server).await;
        register(&mut peer).await;
        offline_page(&mut peer, -1, 7, 8).await;
        offline_page(&mut peer, 8, 8, 8).await;
        resumed.await.unwrap();
        invite(&mut peer).await;
        let (id, _) = control(&mut peer, CallOperation::Accept).await;
        answer(&mut peer, id, CallOperation::Accept, true, Some(&endpoint)).await;
        connected.await.unwrap();
        peer.send(&[direct(92, n::rpc_incoming::ONLINE_MESSAGE_METHOD.as_bytes(), &sms_args(), b"MessageReceiver", None)]).await;
        assert_eq!(next_reply_for_selector(&mut peer, 92, b"fixture-original-selector").await, [0,1,0,0,0,0]);
        received.send(()).unwrap();
        let (id, _) = control(&mut peer, CallOperation::Release).await;
        answer(&mut peer, id, CallOperation::Release, true, None).await;
        finish_account(&mut peer).await;
    });

    manager.start(&line, 1, unix_now()).await.unwrap();
    let old = ringing(&manager, &line).await;
    let old_port = PlainAudioOffer::trunk(old.sdp.as_ref().unwrap().as_bytes(), true).unwrap().endpoint().unwrap();
    assert_eq!(manager.messages(&line, 10).unwrap().len(), 1);
    disconnect.send(()).unwrap();
    until(|| manager.messages(&line, 10).unwrap().len() == 2).await;
    let history = temp.database.get_call_by_id(old.history_id).unwrap().unwrap();
    assert!(!history.answered && history.end_time.is_some());
    let _old_port = UdpSocket::bind(old_port).await.unwrap();
    let view = manager.get(&line, unix_now()).await.unwrap();
    assert_eq!(view.active_call_count, Some(0));
    assert_eq!(view.offline_progress.unwrap().received_sms, 1);
    assert!(!view.outbound_authorized);

    resume.send(()).unwrap();
    let fresh = ringing(&manager, &line).await;
    assert_ne!(old.id, fresh.id);
    assert_ne!(old.history_id, fresh.history_id);
    assert_eq!(manager.hangup_call(&line, 1, &old.id, unix_now()).await.err(), Some("app_account_call_not_found"));
    let offered = PlainAudioOffer::trunk(fresh.sdp.as_ref().unwrap().as_bytes(), true).unwrap().endpoint().unwrap();
    let operator = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let (sent, uplink) = oneshot::channel();
    let media_server = cert.server(&TLS13);
    let media = tokio::spawn(async move {
        let mut peer = MediaPeer::accept(media_listener, media_server).await;
        let request = peer.next_rpc().await.unwrap().unwrap();
        n::account_call_test_support::assert_mpath_request(request.payload.expose_to_transport());
        peer.reply(true).await;
        let (down, _) = tcp_mpath::encode_payload(0, 0x3fff, 1234, 0, &audio(7)).unwrap();
        peer.send_raw(down[0].expose_to_transport()).await;
        let raw = peer.next_raw().await.unwrap().unwrap();
        let mut receiver = tcp_mpath::Receiver::default();
        let Some(MpathInput::Payload { channel: 0, payload, .. }) = receiver.on_packet(&raw, Instant::now()).unwrap()
            else { panic!("missing uplink after reconnect"); };
        assert_eq!(payload.expose_to_transport(), audio(8));
        sent.send(()).unwrap();
        peer.eof().await;
    });
    let result = manager.answer_call(&line, 1, &fresh.id, pcma_sdp(operator.local_addr().unwrap()), unix_now()).await.unwrap();
    assert!(result.media_active);
    live.send(()).unwrap();
    let mut buf = [0; 2048];
    let (size, from) = operator.recv_from(&mut buf).await.unwrap();
    assert_eq!(from, offered);
    assert_eq!(&buf[..size], audio(7));
    operator.send_to(&audio(8), offered).await.unwrap();
    uplink.await.unwrap();
    acked.await.unwrap();
    let rows = manager.messages(&line, 10).unwrap();
    assert_eq!(rows.iter().map(|row| row.message.content.as_str()).collect::<Vec<_>>(), ["native 短信", "offline-8", "offline-7"]);
    assert!(rows[1..].iter().all(|row| row.message.phone_number == "fixture-sender"));
    let events = temp.database.get_recent_app_events(Some(&line), 32).unwrap();
    assert_eq!(events.iter().filter(|e| e.event_type == "sms.received").count(), 3);
    let ended = manager.hangup_call(&line, 1, &fresh.id, unix_now()).await.unwrap();
    assert_eq!((ended.rtp_uplink_packets, ended.rtp_downlink_packets), (1, 1));
    media.await.unwrap();
    assert!(UdpSocket::bind(offered).await.is_ok());
    let history = temp.database.get_call_by_id(fresh.history_id).unwrap().unwrap();
    assert!(history.answered && history.end_time.is_some());
    assert!(!manager.stop(&line, 1, unix_now()).await.unwrap().io_cleanup_required);
    sdk.await.unwrap();
    assert!(!temp.database.with_conn(|c| n::account_runs::ownership_pending(c, &line)).unwrap());
    assert!(tokio::time::timeout(Duration::from_millis(1300), spare.accept()).await.is_err());
}

#[tokio::test]
async fn native_ring_disconnect_recovers_sms_and_duplex_call_without_reusing_local_id() {
    tokio::time::timeout(Duration::from_secs(30), Box::pin(reconnect_during_ring())).await.unwrap();
}
