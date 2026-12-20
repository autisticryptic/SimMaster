//! Isolated original SDK connection and two media Router connections.
use super::*;
use tokio::io::AsyncWriteExt;
use tokio::sync::oneshot;

const ENDPOINT: &[u8] = b"#fixture-ep:sarc -h 42 -p 98;";
const DIRECT: &[u8] = b"#fixture-direct:sarc -h 43 -p 99;";

#[derive(Clone, Copy, PartialEq)]
enum Outcome { Duplex, G729, Interrupted, Rejected, Cancelled }

fn relay_packet(outcome: Outcome, sequence: u16) -> Vec<u8> {
    let mut bytes = audio(sequence);
    if outcome == Outcome::G729 {
        bytes[1] = 18;
        bytes.truncate(32);
        bytes[12..].fill(sequence as u8);
    }
    bytes
}

async fn expect_idle_probe(peer: &mut CommonPeer) {
    // Skip the immediate ACK for the handshake reply. No RPC or audio is
    // allowed to substitute for an idle media Channel pulse.
    let mut previous = peer.peer.client_high;
    loop {
        let frame = peer.peer.read_channel().await.unwrap();
        assert_eq!(frame.kind, n::native_channel::PacketKind::Probe);
        assert_eq!(frame.wire, previous.wrapping_add(1));
        previous = frame.wire;
        if frame.body.is_empty() { break; }
        assert_eq!(frame.body, [0x89, 0x87, 0x22, 0x83]);
    }
}

#[test]
fn direct_media_is_private_opt_in_and_requires_the_native_router_profile() {
    let cert = Certificates::generate("IP:127.0.0.1");
    let mut legacy = call_config(&cert.root, &cert.root);
    assert!(!legacy.runtime_calls().unwrap().unwrap().content_direct);
    legacy.call_media.as_mut().unwrap().content_direct = true;
    assert!(legacy.runtime_calls().is_err());
    let mut config = account_config(&cert.root, 12345, false);
    config.profile.native_call_control = true;
    config.call_media = legacy.call_media;
    config.validate(100).unwrap();
    let encoded = config.encode_private().unwrap();
    let loaded = AccountConfig::decode_private(&encoded).unwrap();
    assert!(loaded.runtime_calls().unwrap().unwrap().content_direct);
    assert_eq!(loaded.encode_private().unwrap().as_slice(), encoded.as_slice());
}

async fn scenario_direct(outcome: Outcome) {
    let connected = matches!(outcome, Outcome::Duplex | Outcome::G729 | Outcome::Interrupted);
    let cert = Certificates::generate("IP:127.0.0.1");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap().into_std().unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut config = account_config(&cert.root, port, false);
    config.profile.native_call_control = true;
    config.profile.rpc_timeout_ms = 6000;
    config.call_media = call_config(&cert.root, &cert.root).call_media;
    config.call_media.as_mut().unwrap().content_direct = true;
    let temp = TempDatabase::new();
    let manager = Arc::new(AccountManager::new(temp.database.clone()));
    let line = manager.create(config, 100).await.unwrap().account.line_id;
    let server = cert.server_config(&TLS13);
    let media_server = server.clone();
    let sdk_listener = TcpListener::from_std(listener.try_clone().unwrap()).unwrap();
    let ep_listener = TcpListener::from_std(listener.try_clone().unwrap()).unwrap();
    let direct_listener = TcpListener::from_std(listener).unwrap();
    let (invite, invited) = oneshot::channel();
    let (stop, stopping) = oneshot::channel();
    let (pending, on_pending) = oneshot::channel();
    let (respond, response) = oneshot::channel();
    let (send_audio, sending) = oneshot::channel();
    let (seen, uplink) = oneshot::channel();
    let (listen_media, listening) = oneshot::channel();
    let sdk = tokio::spawn(async move {
        let mut peer = CommonPeer::open(sdk_listener, server).await;
        let packet = peer.next().await.unwrap();
        let login = decode_request(&packet[1..]).unwrap();
        peer.send(&[reply(login.call_id, &login_result())]).await;
        assert_eq!(hosting_call(&mut peer).await.1, b"4");
        invited.await.unwrap();
        let mut offer = pcma_sdp("127.0.0.1:5006".parse().unwrap());
        if matches!(outcome, Outcome::Duplex | Outcome::G729) {
            offer = String::from_utf8(offer).unwrap().replace("RTP/AVP 8\r\n", "RTP/AVP 8 18 101\r\na=rtpmap:18 G729/8000\r\na=rtpmap:101 telephone-event/8000\r\n").into_bytes();
        }
        let mut args = Writer::versioned().unwrap();
        args.u64(NATIVE_ID).unwrap(); args.bytes(b"[username:+12025550101@fixture.invalid]").unwrap();
        let (oid_key, sdp_key): (&[u8], &[u8]) = match outcome {
            Outcome::Interrupted => (b"callServerOid", b"rtpGateway.SDP"),
            Outcome::Duplex => (b"CallServerEx.Oid", b"RseEx.SDP"),
            _ => (b"callServerEx.oid", b"RseEx.SDP"),
        };
        args.properties(&[RpcProperty { key:oid_key, value:b"#native-original-call" },
            RpcProperty { key:sdp_key, value:&offer }]).unwrap();
        peer.send(&[direct(91, n::rpc_calls::INVITED_METHOD.as_bytes(), args.finish().expose_to_transport(), b"CallClientEx", None)]).await;
        let ack = non_poll(&mut peer).await;
        assert_eq!(decode_reply(&ack[1..]).unwrap().result_stream, [0,1,0,0,0,0]);
        let (id, _) = control(&mut peer, CallOperation::Inform).await;
        answer(&mut peer, id, CallOperation::Inform, true, None).await;
        let (id, properties) = control(&mut peer, CallOperation::Accept).await;
        let answer_sdp = std::str::from_utf8(field(&properties, b"RseEx.SDP").unwrap()).unwrap();
        assert!(answer_sdp.contains(if outcome == Outcome::G729 { "RTP/AVP 18\r\n" } else { "RTP/AVP 8\r\n" }));
        let mut result = Writer::new(); result.boolean(true).unwrap();
        result.properties(&[RpcProperty { key:b"calleeEp",value:ENDPOINT },
            RpcProperty { key:b"rtpGateway.cp", value:b"fixture-content" }]).unwrap();
        result.bytes(b"").unwrap();
        listen_media.send(()).unwrap();
        peer.send(&[reply(id, result.finish().expose_to_transport())]).await;
        let (id, _) = control(&mut peer, CallOperation::Release).await;
        answer(&mut peer, id, CallOperation::Release, true, None).await;
        stopping.await.unwrap(); finish_account(&mut peer).await;
    });
    let media = tokio::spawn(async move {
        listening.await.unwrap();
        let mut ep = CommonPeer::open_media(ep_listener, media_server.clone(), 42, 98).await;
        // The second Router must process the reservation before the first
        // receives its request. Its channel opens only after the first reply.
        let opening = tokio::spawn(CommonPeer::open_media(direct_listener, media_server, 43, 99));
        let packet = ep.next().await.unwrap();
        let req = decode_request(&packet[1..]).unwrap();
        assert_eq!(req.metadata, [RpcProperty { key:b"id",value:b"#fixture-ep" }]);
        assert_eq!(req.method, b"connect.Endpoint.Endpoint");
        let mut args = Reader::versioned(req.arguments).unwrap();
        assert_eq!(args.bytes().unwrap(), b"fixture-content"); assert_eq!(args.u32().unwrap(), 0);
        let fields = args.properties().unwrap(); args.finish().unwrap();
        assert_eq!(fields.len(), 1); assert_eq!(fields[0].key, b"Client.ArcPort");
        let port = std::str::from_utf8(fields[0].value).unwrap().parse::<u16>().unwrap();
        let mut result = Writer::new(); result.boolean(true).unwrap(); result.u32(0).unwrap();
        result.properties(&[RpcProperty { key:b"out.directContent", value:DIRECT }]).unwrap(); result.bytes(b"").unwrap();
        ep.send(&[reply(req.call_id, result.finish().expose_to_transport())]).await;
        let mut media = opening.await.unwrap();
        assert_eq!(media.peer.port, port);
        let packet = media.next().await.unwrap();
        let req = decode_request(&packet[1..]).unwrap();
        assert_eq!(req.method,b"connect.ContentDirect.Content");
        assert_eq!(req.metadata, [RpcProperty { key:b"id",value:b"#fixture-direct" }]);
        let mut args = Reader::versioned(req.arguments).unwrap();
        assert_eq!(args.bytes().unwrap(), ENDPOINT); assert_eq!(args.u32().unwrap(), 0); args.finish().unwrap();
        pending.send(()).unwrap();
        if outcome != Outcome::Cancelled {
            response.await.unwrap();
            media.send(&[reply(req.call_id, &[0, u8::from(connected), 0,0,0,0])]).await;
        }
        if connected {
            sending.await.unwrap();
            tokio::join!(expect_idle_probe(&mut ep), expect_idle_probe(&mut media));
            for (seq, from) in [(11,100), (12,99)] {
                let (packets, _) = tcp_mpath::encode_payload(2, seq, 1200, 0, &relay_packet(outcome, seq)).unwrap();
                let wire = media.peer.datagram(packets[0].expose_to_transport(), from);
                media.peer.tls.write_all(&wire).await.unwrap(); media.peer.tls.flush().await.unwrap();
            }
            let raw = media.peer.read_media().await;
            let mut receiver = tcp_mpath::Receiver::default();
            let Some(MpathInput::Payload { header, channel:0, payload }) = receiver.on_packet(&raw, Instant::now()).unwrap()
                else { panic!("expected direct RTP") };
            assert_eq!(header.path, 2); assert_eq!(payload.expose_to_transport(), relay_packet(outcome, 22));
            seen.send(()).unwrap();
            if outcome == Outcome::Interrupted {
                // A Common Release on the media path is not a native call
                // release. The SDK must still release this call exactly once.
                media.send(&[vec![4]]).await;
            }
        }
        tokio::join!(ep.no_more_common(), media.no_more_common());
    });
    manager.start(&line, 1, 100).await.unwrap();
    while !manager.get(&line, 100).await.unwrap().incoming_call_ready { tokio::task::yield_now().await; }
    invite.send(()).unwrap();
    let call = loop {
        if let Some(call) = manager.calls(&line).await.unwrap().into_iter().find(|call| call.phase == "ringing") { break call; }
        tokio::task::yield_now().await;
    };
    assert_eq!(call.peer, "+12025550101");
    assert_eq!(temp.database.get_call_by_id(call.history_id).unwrap().unwrap().phone_number, call.peer);
    let offered = PlainAudioOffer::trunk(call.sdp.as_ref().unwrap().as_bytes(), true).unwrap().endpoint().unwrap();
    let operator = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut answer_body = pcma_sdp(operator.local_addr().unwrap());
    if outcome == Outcome::G729 {
        answer_body = String::from_utf8(answer_body).unwrap().replace("RTP/AVP 8", "RTP/AVP 18")
            .replace("8 PCMA/8000", "18 G729/8000").into_bytes();
    }
    let answering = {
        let (manager, line, id) = (manager.clone(), line.clone(), call.id.clone());
        tokio::spawn(async move { manager.answer_call(&line, 1, &id, answer_body, 100).await })
    };
    on_pending.await.unwrap();
    let waiting = manager.call(&line, &call.id).await.unwrap();
    assert_eq!(waiting.phase, "accepting"); assert!(!waiting.media_active);
    if outcome == Outcome::Cancelled {
        manager.hangup_call(&line, 1, &call.id, 100).await.unwrap();
        assert!(answering.await.unwrap().is_err());
    } else {
        respond.send(()).unwrap();
        let result = answering.await.unwrap();
        if connected {
            assert!(result.unwrap().media_active);
            send_audio.send(()).unwrap();
            let mut buffer = [0;2048]; let (size, from) = operator.recv_from(&mut buffer).await.unwrap();
            assert_eq!(from, offered); assert_eq!(&buffer[..size], relay_packet(outcome, 12));
            operator.send_to(&relay_packet(outcome, 22), offered).await.unwrap(); uplink.await.unwrap();
            let done = if outcome == Outcome::Interrupted {
                loop {
                    let view = manager.call(&line, &call.id).await.unwrap();
                    if view.phase == "ended" { break view; }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            } else { manager.hangup_call(&line, 1, &call.id, 100).await.unwrap() };
            assert_eq!(done.last_error, (outcome == Outcome::Interrupted).then_some("jegotrip_media_interrupted"));
            assert_eq!((done.rtp_uplink_packets, done.rtp_downlink_packets), (1,1));
            let view = serde_json::to_value(&done).unwrap();
            assert_eq!(view["rtp_quality"]["uplink"]["gaps"], 0);
            assert_eq!(view["rtp_quality"]["downlink"]["source_changes"], 0);
        } else { assert_eq!(result.err(), Some("jegotrip_media_direct_rejected")); }
    }
    media.await.unwrap();
    assert!(!manager.call(&line, &call.id).await.unwrap().media_active);
    assert!(manager.get(&line, 100).await.unwrap().incoming_message_ready);
    let rebound = UdpSocket::bind(offered).await.unwrap(); assert_eq!(rebound.local_addr().unwrap(), offered);
    stop.send(()).unwrap(); manager.stop(&line, 1, 100).await.unwrap(); sdk.await.unwrap();
}

#[tokio::test]
async fn routed_inbound_call_waits_for_both_replies_and_forwards_only_bound_duplex_audio() {
    tokio::time::timeout(Duration::from_secs(15), Box::pin(scenario_direct(Outcome::Duplex))).await.unwrap();
}
#[tokio::test]
async fn mixed_offer_with_g729_selected_forwards_encoded_packets_in_both_directions() {
    tokio::time::timeout(Duration::from_secs(15), Box::pin(scenario_direct(Outcome::G729))).await.unwrap();
}
#[tokio::test]
async fn interrupted_media_after_silence_retains_traffic_and_releases_only_the_call() {
    tokio::time::timeout(Duration::from_secs(15), Box::pin(scenario_direct(Outcome::Interrupted))).await.unwrap();
}
#[tokio::test]
async fn rejected_direct_reply_cleanup_keeps_the_sdk_receiver_alive() {
    tokio::time::timeout(Duration::from_secs(15), Box::pin(scenario_direct(Outcome::Rejected))).await.unwrap();
}
#[tokio::test]
async fn hangup_while_waiting_for_direct_reply_joins_both_media_paths() {
    tokio::time::timeout(Duration::from_secs(15), Box::pin(scenario_direct(Outcome::Cancelled))).await.unwrap();
}
