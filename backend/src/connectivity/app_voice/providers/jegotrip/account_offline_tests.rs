//! Actions-only：真实内存 TLS actor→账号消费器→SQLite；不是手机授信实测。
use super::*;
use super::super::{account_test_support::{config, peer, QueuedFactory, TempDatabase},
    rpc_envelope::{decode_request, decode_reply, encode_request}, rpc_offline::{GET_OFFLINE_METHOD, MORE_OFFLINE_METHOD},
    rpc_stream::{Reader, Writer, RpcProperty}, runtime_backend::tests::{Peer, next_non_poll, swap_result},
    session::{STATUS_REGISTER, STATUS_UNREGISTER}, tls_engine::tests::Certificates, transport_packets::CallKind};
use tokio::sync::oneshot;

fn offline_config(root: &str) -> AccountConfig {
    let mut config = config(root); config.profile.offline_reception = true;
    config.profile.incoming.as_mut().unwrap().receiver_kind = b"Sip.Request".to_vec(); config
}
fn message(text: &[u8]) -> Vec<u8> {
    let mut writer = Writer::new(); writer.bytes(b"Sip.Request").unwrap();
    writer.properties(&[RpcProperty { key: b"Sip.Message.From", value: b"fixture-sender" }, RpcProperty { key: b"Sip.Message.Time", value: b"1700000000000" }]).unwrap();
    writer.bytes(text).unwrap(); writer.finish().expose_to_transport().to_vec()
}
fn page(records: &[(i64, &[u8])], last: i64) -> Vec<u8> {
    let mut writer = Writer::new(); writer.boolean(true).unwrap(); writer.u32(records.len() as u32).unwrap();
    for (position, record) in records { writer.i64(*position).unwrap(); writer.bytes(record).unwrap(); }
    writer.i64(last).unwrap(); writer.bytes(b"").unwrap(); writer.finish().expose_to_transport().to_vec()
}
async fn next_get(peer: &mut Peer, expected_position: i64) -> i32 {
    loop {
        let message = peer.receive().await.unwrap(); assert_eq!(message.kind, CallKind::Request);
        let request = decode_request(message.payload.expose_to_transport()).unwrap();
        let mut reader = Reader::versioned(request.arguments).unwrap();
        assert_eq!(request.metadata.iter().find(|property| property.key == b"token").unwrap().value, b"fixture-auth");
        assert!(!request.metadata.iter().any(|property| property.key == b"pwd"));
        assert_eq!(reader.bytes().unwrap(), b"fixture-user"); assert_eq!(reader.bytes().unwrap(), b"fixture-original-selector");
        if request.method == GET_OFFLINE_METHOD.as_bytes() {
            assert_eq!(reader.i64().unwrap(), expected_position); assert_eq!(reader.u32().unwrap(), 100); reader.finish().unwrap(); return request.call_id;
        }
        assert_eq!(request.method, super::super::rpc_batch::SWAP_CALLS_METHOD.as_bytes());
        let payload = super::super::rpc_batch::read_payload(&mut reader).unwrap(); reader.finish().unwrap();
        assert!(payload.requests.is_empty()); peer.reply(request.call_id, &swap_result(None, true, payload.fields)).await;
    }
}
async fn finish(peer: &mut Peer) {
    peer.swap(Some(STATUS_UNREGISTER), true).await;
    let message = next_non_poll(peer).await; let request = decode_request(message.payload.expose_to_transport()).unwrap();
    assert_eq!(request.method, super::super::rpc_logout::LOGOUT_SESSION_METHOD.as_bytes());
    peer.reply(request.call_id, &[0, 1, 0, 0, 0, 0]).await; assert!(peer.receive().await.is_none());
}
async fn wait_messages(manager: &AccountManager, line: &str, expected: usize) {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if manager.messages(line, 128).unwrap().len() == expected { return; }
            let status = manager.get(line, 100).await.unwrap(); assert!(status.last_error.is_none(), "{:?}", status.last_error);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
}

async fn send_hint_and_expect_receipt(peer: &mut Peer, id: i32, position: i64) {
    let mut writer = Writer::versioned().unwrap();
    writer.i64(position).unwrap();
    let hint = encode_request(id, &[
        RpcProperty { key: b"id", value: b"#fixture-client" },
        RpcProperty { key: b"domain", value: b"fixture-domain" },
        RpcProperty { key: b"__magic", value: &id.to_be_bytes() },
    ], MORE_OFFLINE_METHOD.as_bytes(), writer.finish().expose_to_transport()).unwrap();
    peer.send_call(CallKind::Request, hint.expose_to_transport()).await;
    let packet = next_non_poll(peer).await;
    assert_eq!(packet.kind, CallKind::Reply, "unexpected second in-flight get or extra fetch");
    let receipt = decode_reply(packet.payload.expose_to_transport()).unwrap();
    assert_eq!(receipt.call_id, id);
    assert_eq!(receipt.result_stream, &[0, 1, 0, 0, 0, 0]);
}

#[tokio::test]
async fn racing_offline_hints_only_fetch_the_uncovered_tail_and_never_skip_the_cursor() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let cert = Certificates::generate("DNS:fixture.invalid");
        let database = TempDatabase::new();
        let factory = Arc::new(QueuedFactory::default());
        let (mut endpoint, _, _) = peer(&cert, &factory);
        let manager = AccountManager::with_factory(database.database.clone(), factory);
        let line = manager.create(offline_config(&cert.root), 100).await.unwrap().account.line_id;
        let (barrier, checked) = oneshot::channel();
        let serving = tokio::spawn(async move {
            endpoint.authenticate().await;
            endpoint.swap(Some(STATUS_REGISTER), true).await;
            let first = next_get(&mut endpoint, -1).await;
            send_hint_and_expect_receipt(&mut endpoint, 800001, 3).await;
            send_hint_and_expect_receipt(&mut endpoint, 800002, 3).await;
            endpoint.reply(first, &page(&[(1, &message(b"first"))], 1)).await;
            // A hint beyond the reply's high-water needs one read from 2.
            let tail = next_get(&mut endpoint, 2).await;
            send_hint_and_expect_receipt(&mut endpoint, 800003, 4).await;
            endpoint.reply(tail, &page(&[(2, &message(b"second")), (3, &message(b"third")), (4, &message(b"last"))], 4)).await;
            // Position 4 is now committed. A new request here, even before
            // the next receipt, would be visible to this ordered peer.
            send_hint_and_expect_receipt(&mut endpoint, 800004, 4).await;
            barrier.send(()).unwrap();
            finish(&mut endpoint).await;
        });
        manager.start(&line, 1, 100).await.unwrap();
        checked.await.unwrap();
        wait_messages(&manager, &line, 4).await;
        let sms_only = manager.get(&line, 100).await.unwrap();
        assert!(sms_only.incoming_message_ready && !sms_only.incoming_call_ready);
        assert_eq!(sms_only.incoming_answer_path, Some("not_configured"));
        assert_eq!(sms_only.active_call_count, None);
        manager.stop(&line, 1, 100).await.unwrap();
        serving.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn one_hint_covers_multiple_short_pages_and_a_stale_page_waits_for_notification() {
    tokio::time::timeout(Duration::from_secs(12), Box::pin(async {
        let cert = Certificates::generate("DNS:fixture.invalid");
        let database = TempDatabase::new();
        let factory = Arc::new(QueuedFactory::default());
        let (mut endpoint, _, _) = peer(&cert, &factory);
        let manager = AccountManager::with_factory(database.database.clone(), factory);
        let line = manager.create(offline_config(&cert.root), 100).await.unwrap().account.line_id;
        let (waiting, checked) = oneshot::channel();
        let serving = tokio::spawn(async move {
            endpoint.authenticate().await;
            endpoint.swap(Some(STATUS_REGISTER), true).await;
            let first = next_get(&mut endpoint, -1).await;
            send_hint_and_expect_receipt(&mut endpoint, 800001, 3).await;
            endpoint.reply(first, &page(&[(1, &message(b"first"))], 1)).await;
            let second = next_get(&mut endpoint, 2).await;
            endpoint.reply(second, &page(&[(2, &message(b"second"))], 2)).await;
            // The only hint arrived before the first page. Keep the target.
            let third = next_get(&mut endpoint, 3).await;
            endpoint.reply(third, &page(&[], 2)).await;
            checked.await.unwrap();
            // The receipt must precede the next read. A tight loop or a
            // permanently ignored duplicate notification fails this fixture.
            send_hint_and_expect_receipt(&mut endpoint, 800002, 3).await;
            let retry = next_get(&mut endpoint, 3).await;
            endpoint.reply(retry, &page(&[(3, &message(b"third"))], 3)).await;
            finish(&mut endpoint).await;
        });
        manager.start(&line, 1, unix_now()).await.unwrap();
        loop {
            let view = manager.get(&line, unix_now()).await.unwrap();
            assert!(view.last_error.is_none());
            if let Some(progress) = view.offline_progress {
                if progress.state == "waiting" {
                    assert_eq!(progress.received_sms, 2);
                    assert!(view.incoming_message_ready);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        waiting.send(()).unwrap();
        wait_messages(&manager, &line, 3).await;
        let view = manager.get(&line, unix_now()).await.unwrap();
        assert_eq!(view.offline_progress, Some(OfflineProgress { state: "caught_up", received_sms: 3 }));
        let stopped = manager.stop(&line, 1, unix_now()).await.unwrap();
        assert!(stopped.offline_progress.is_none());
        serving.await.unwrap();
    })).await.unwrap();
}

#[tokio::test]
async fn matched_tls_offline_pages_and_hint_ack_use_committed_position_before_the_next_request() {
    let cert = Certificates::generate("DNS:fixture.invalid"); let database = TempDatabase::new();
    let factory = Arc::new(QueuedFactory::default()); let (mut endpoint, connector, dropped) = peer(&cert, &factory);
    let manager = AccountManager::with_factory(database.database.clone(), factory.clone());
    let line = manager.create(offline_config(&cert.root), 100).await.unwrap().account.line_id;
    let (first_consumed, continue_after_first) = oneshot::channel();
    let serving = tokio::spawn(async move {
        endpoint.authenticate().await; endpoint.swap(Some(STATUS_REGISTER), true).await;
        let first = next_get(&mut endpoint, -1).await;
        let one = message(b"fixture-one"); let two = message(b"fixture-two");
        endpoint.reply(first, &page(&[(1, &one), (2, &two)], 2)).await;
        continue_after_first.await.unwrap();
        let mut writer = Writer::versioned().unwrap(); writer.i64(4).unwrap();
        let hint = encode_request(800001, &[RpcProperty { key: b"id", value: b"#fixture-client" },
            RpcProperty { key: b"domain", value: b"fixture-domain" }, RpcProperty { key: b"__magic", value: b"fixture-hint" }],
            MORE_OFFLINE_METHOD.as_bytes(), writer.finish().expose_to_transport()).unwrap();
        endpoint.send_call(CallKind::Request, hint.expose_to_transport()).await;
        loop {
            let packet = endpoint.receive().await.unwrap();
            if packet.kind == CallKind::Reply {
                let reply = decode_reply(packet.payload.expose_to_transport()).unwrap(); assert_eq!(reply.call_id, 800001);
                assert_eq!(reply.result_stream, &[0, 1, 0, 0, 0, 0]); break;
            }
            let request = decode_request(packet.payload.expose_to_transport()).unwrap();
            assert_eq!(request.method, super::super::rpc_batch::SWAP_CALLS_METHOD.as_bytes());
            let mut reader = Reader::versioned(request.arguments).unwrap(); reader.bytes().unwrap(); reader.bytes().unwrap();
            let payload = super::super::rpc_batch::read_payload(&mut reader).unwrap(); assert!(payload.requests.is_empty());
            endpoint.reply(request.call_id, &swap_result(None, true, payload.fields)).await;
        }
        // hint=4 不能把 cursor 提前写成5；已提交位置是第一批最大2+1。
        let second = next_get(&mut endpoint, 3).await; assert!(second > first);
        let last = message(b"fixture-later"); endpoint.reply(second, &page(&[(4, &last)], 4)).await;
        finish(&mut endpoint).await;
    });
    manager.start(&line, 1, 100).await.unwrap(); wait_messages(&manager, &line, 2).await;
    first_consumed.send(()).unwrap(); wait_messages(&manager, &line, 3).await;
    let history = manager.messages(&line, 128).unwrap(); assert_eq!(history[0].message.content, "fixture-later");
    assert!(history.iter().all(|message| message.classification == "smgw_text" && message.message.pdu.is_none()));
    let original = connector.captured_scope().unwrap();
    let stopped = manager.stop(&line, 1, 100).await.unwrap(); assert!(!stopped.io_cleanup_required); assert!(!original.is_open());
    assert!(dropped.load(Ordering::SeqCst)); serving.await.unwrap(); assert_eq!(factory.build_count(), 1);
    let saved: i64 = database.database.with_conn(|conn| conn.query_row("SELECT next_position FROM app_voice_offline_cursors WHERE line_id=?1", [&line], |row| row.get(0)).map_err(|_| "fixture")).unwrap();
    assert_eq!(saved, 5);
    let reopen = AccountManager::with_factory(Arc::new(Database::new(database.path.clone()).unwrap()), factory.clone());
    let state = reopen.get(&line, 100).await.unwrap(); assert_eq!(state.phase, "stopped"); assert!(!state.incoming_message_ready); assert_eq!(factory.build_count(), 1);
}

#[tokio::test]
async fn supervised_disconnect_replays_once_catches_up_then_accepts_online_sms() {
    use super::super::account_config::ReconnectPolicy;
    tokio::time::timeout(Duration::from_secs(24), Box::pin(async {
        let cert = Certificates::generate("DNS:fixture.invalid");
        let database = TempDatabase::new();
        let factory = Arc::new(QueuedFactory::default());
        let (mut first, first_connector, retired) = peer(&cert, &factory);
        let (mut second, second_connector, closed) = peer(&cert, &factory);
        let manager = Arc::new(AccountManager::with_factory(database.database.clone(), factory.clone()));
        manager.enable_reconnect_supervisor();
        let mut config = offline_config(&cert.root);
        config.cleanup_on_disconnect = true;
        config.reconnect = Some(ReconnectPolicy { max_attempts: 3, initial_delay_ms: 1000, max_delay_ms: 2000 });
        let line = manager.create(config, unix_now()).await.unwrap().account.line_id;
        let (disconnect, release) = oneshot::channel();
        let (caught_up, resumed) = oneshot::channel();
        let (send_online, ready) = oneshot::channel();
        let (acked, received) = oneshot::channel();
        let serving = tokio::spawn(async move {
            let one = message(b"original");
            first.authenticate().await;
            first.swap(Some(STATUS_REGISTER), true).await;
            let id = next_get(&mut first, -1).await;
            first.reply(id, &page(&[(1, &one)], 1)).await;
            release.await.unwrap();
            drop(first);

            second.authenticate().await;
            assert!(retired.load(Ordering::SeqCst));
            second.swap(Some(STATUS_REGISTER), true).await;
            let id = next_get(&mut second, -1).await;
            second.reply(id, &page(&[(1, &one)], 2)).await;
            let id = next_get(&mut second, 2).await;
            let mut sms = Writer::new();
            sms.bytes(b"Sip.Request").unwrap();
            sms.properties(&[
                RpcProperty { key: b"MtcSmgwMessageFromKey", value: b"fixture-sender" },
                RpcProperty { key: b"MtcSmgwMessageKey", value: b"missed" },
            ]).unwrap();
            sms.bytes(b"").unwrap();
            let tail = sms.finish();
            second.reply(id, &page(&[(2, tail.expose_to_transport())], 2)).await;
            caught_up.send(()).unwrap();
            ready.await.unwrap();
            second.incoming_with_fields(91, b"Sip.Request", b"live", Some(b"fixture-sender"), None).await;
            let packet = next_non_poll(&mut second).await;
            assert_eq!(packet.kind, CallKind::Reply);
            let reply = decode_reply(packet.payload.expose_to_transport()).unwrap();
            assert_eq!(reply.call_id, 91);
            assert_eq!(reply.result_stream, &[0, 1, 0, 0, 0, 0]);
            acked.send(()).unwrap();
            finish(&mut second).await;
        });
        manager.start(&line, 1, unix_now()).await.unwrap();
        wait_messages(&manager, &line, 1).await;
        assert_eq!(manager.get(&line, unix_now()).await.unwrap().phase, "hosted");
        disconnect.send(()).unwrap();
        resumed.await.unwrap();
        wait_messages(&manager, &line, 2).await;
        assert!(!first_connector.captured_scope_is_open());
        assert!(second_connector.captured_scope_is_open());
        let fresh = manager.get(&line, unix_now()).await.unwrap();
        assert!(fresh.incoming_message_ready);
        assert_eq!(fresh.offline_progress, Some(OfflineProgress { state: "caught_up", received_sms: 1 }));
        send_online.send(()).unwrap();
        received.await.unwrap();
        assert_eq!(manager.get(&line, unix_now()).await.unwrap().offline_progress, fresh.offline_progress);
        let rows = manager.messages(&line, 20).unwrap();
        assert_eq!(rows.iter().map(|r| r.message.content.as_str()).collect::<Vec<_>>(), ["live", "missed", "original"]);
        let events = database.database.get_recent_app_events(Some(&line), 20).unwrap();
        for kind in ["app_voice.inbox_stored", "sms.received"] {
            assert_eq!(events.iter().filter(|event| event.event_type == kind).count(), 3);
        }
        let cursor: i64 = database.database.with_conn(|conn| conn.query_row(
            "SELECT next_position FROM app_voice_offline_cursors WHERE line_id=?1", [&line], |row| row.get(0)
        ).map_err(|_| "fixture")).unwrap();
        assert_eq!(cursor, 3);
        assert!(!manager.stop(&line, 1, unix_now()).await.unwrap().io_cleanup_required);
        serving.await.unwrap();
        assert!(closed.load(Ordering::SeqCst));
        tokio::time::sleep(Duration::from_millis(2200)).await;
        assert_eq!(factory.build_count(), 2);
        assert_eq!(manager.get(&line, unix_now()).await.unwrap().phase, "stopped");
    })).await.unwrap();
}

#[tokio::test]
async fn reopened_receiver_skips_replayed_page_and_fetches_next_committed_position_once() {
    let cert = Certificates::generate("DNS:fixture.invalid");
    let database = TempDatabase::new();
    let factory = Arc::new(QueuedFactory::default());
    let (mut first, _, first_closed) = peer(&cert, &factory);
    let (mut second, _, second_closed) = peer(&cert, &factory);
    let manager = AccountManager::with_factory(database.database.clone(), factory.clone());
    let line = manager.create(offline_config(&cert.root), 100).await.unwrap().account.line_id;
    let serving = tokio::spawn(async move {
        let one = message(b"early");
        first.authenticate().await;
        first.swap(Some(STATUS_REGISTER), true).await;
        let id = next_get(&mut first, -1).await;
        first.reply(id, &page(&[(1, &one)], 1)).await;
        finish(&mut first).await;

        second.authenticate().await;
        second.swap(Some(STATUS_REGISTER), true).await;
        let id = next_get(&mut second, -1).await;
        // Only the matched reply establishes which persisted cursor applies.
        // A duplicate page with new high-water must still fetch the tail.
        second.reply(id, &page(&[(1, &one)], 3)).await;
        let next = next_get(&mut second, 2).await;
        let two = message(b"later");
        let three = message(b"last");
        second.reply(next, &page(&[(3, &three), (2, &two)], 3)).await;
        finish(&mut second).await;
    });
    manager.start(&line, 1, 100).await.unwrap();
    wait_messages(&manager, &line, 1).await;
    manager.stop(&line, 1, 100).await.unwrap();
    assert!(first_closed.load(Ordering::SeqCst));
    drop(manager);
    let reopened = Arc::new(Database::new(database.path.clone()).unwrap());
    let manager = AccountManager::with_factory(reopened.clone(), factory.clone());
    manager.start(&line, 1, 100).await.unwrap();
    wait_messages(&manager, &line, 3).await;
    let history = manager.messages(&line, 20).unwrap();
    assert_eq!(history.iter().map(|r| r.message.content.as_str()).collect::<Vec<_>>(), ["last", "later", "early"]);
    manager.stop(&line, 1, 100).await.unwrap();
    serving.await.unwrap();
    assert!(second_closed.load(Ordering::SeqCst));
    assert_eq!(factory.build_count(), 2);
    let next: i64 = reopened.with_conn(|c| c.query_row("SELECT next_position FROM app_voice_offline_cursors WHERE line_id=?1", [&line], |r| r.get(0)).map_err(|_| "fixture")).unwrap();
    assert_eq!(next, 4);
}

#[test]
fn offline_install_option_is_explicit_private_roundtripped_and_cannot_create_a_receiver() {
    let cert = Certificates::generate("DNS:fixture.invalid"); let mut original = config(&cert.root);
    assert!(!original.profile.offline_reception);
    let old = original.encode_private().unwrap(); assert!(!std::str::from_utf8(&old).unwrap().contains("offline_reception"));
    original.profile.offline_reception = true;
    let encoded = original.encode_private().unwrap(); let decoded = AccountConfig::decode_private(&encoded).unwrap();
    assert!(decoded.profile.offline_reception); assert!(decoded.runtime_profile().is_ok());
    original.profile.incoming = None; assert!(original.runtime_profile().is_err());
    assert!(!format!("{original:?}").contains("fixture"));
}

#[tokio::test]
async fn unsupported_nested_stream_is_preserved_and_cannot_trigger_a_followup_get_or_sms() {
    let cert = Certificates::generate("DNS:fixture.invalid"); let database = TempDatabase::new();
    let factory = Arc::new(QueuedFactory::default()); let (mut endpoint, connector, _dropped) = peer(&cert, &factory);
    let manager = AccountManager::with_factory(database.database.clone(), factory);
    let line = manager.create(offline_config(&cert.root), 100).await.unwrap().account.line_id;
    let serving = tokio::spawn(async move {
        endpoint.authenticate().await; endpoint.swap(Some(STATUS_REGISTER), true).await;
        let request = next_get(&mut endpoint, -1).await;
        endpoint.reply(request, &page(&[(1, b"\x02{\"body\":\"unknown\"}")], 8)).await;
        // 允许已在途的空 poll；绝无新的取件位置、消费 ACK 或业务请求。
        while let Some(packet) = endpoint.receive().await {
            if packet.kind != CallKind::Request { continue; }
            let request = decode_request(packet.payload.expose_to_transport()).unwrap();
            assert_ne!(request.method, GET_OFFLINE_METHOD.as_bytes());
        }
    });
    manager.start(&line, 1, 100).await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while connector.captured_scope_is_open() { tokio::time::sleep(Duration::from_millis(5)).await; }
    }).await.unwrap();
    assert!(manager.messages(&line, 10).unwrap().is_empty());
    database.database.with_conn(|conn| {
        let cursors: i64 = conn.query_row("SELECT COUNT(*) FROM app_voice_offline_cursors", [], |row| row.get(0)).map_err(|_| "fixture")?;
        let quarantined: i64 = conn.query_row("SELECT COUNT(*) FROM app_voice_offline_quarantine", [], |row| row.get(0)).map_err(|_| "fixture")?;
        assert_eq!(cursors, 0); assert_eq!(quarantined, 1); Ok(())
    }).unwrap();
    let _ = manager.stop(&line, 1, 100).await;
    serving.await.unwrap();
}
