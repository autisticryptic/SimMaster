//! Nine simultaneous native receivers, one shared database, loopback only.
use super::*;
use n::{account_runtime::unix_now, credentials::Secret};
use tokio::sync::oneshot;

const LINES: usize = 9;
const STOPPED: usize = 4;

async fn deliver(peer: &mut CommonPeer, selector: &[u8], id: i32, body: &str) {
    let mut args = Writer::versioned().unwrap();
    args.bytes(b"Sip.Request").unwrap();
    args.properties(&[
        RpcProperty { key: b"Sip.Message.From", value: b"fixture-sender" },
        RpcProperty { key: b"Sip.Message.Time", value: b"1700000000123" },
    ]).unwrap();
    args.bytes(body.as_bytes()).unwrap();
    peer.send(&[direct(id, n::rpc_incoming::ONLINE_MESSAGE_METHOD.as_bytes(),
        args.finish().expose_to_transport(), b"MessageReceiver", None)]).await;
    assert_eq!(next_reply_for_selector(peer, id, selector).await, [0, 1, 0, 0, 0, 0]);
}

async fn exercise_lines() {
    let cert = Certificates::generate("IP:127.0.0.1");
    let server = cert.server_config(&TLS13);
    let temp = TempDatabase::new();
    let manager = AccountManager::new(temp.database.clone());
    let mut lines = Vec::new();
    let mut workers = Vec::new();
    let mut first_receipts = Vec::new();
    let mut resume = Vec::new();
    let mut second_receipts = Vec::new();
    for index in 0..LINES {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut cfg = account_config(&cert.root, listener.local_addr().unwrap().port(), false);
        let name = format!("fixture-line-{index}");
        let selector = format!("fixture-selector-{index}");
        cfg.credentials.sdk.account_identity = Secret::from_owned(name.clone());
        cfg.credentials.sdk.selected_session_id = Some(Secret::from_owned(selector.clone()));
        cfg.credentials.hosting.sip_number = Secret::from_owned(format!("fixture-number-{index}"));
        cfg.profile.gateway_uri = Secret::from_owned(format!("fixture-gateway-{index}"));
        cfg.profile.rpc_timeout_ms = 5000;
        cfg.profile.idle_poll_timeout_ms = Some(15000);
        let line = manager.create(cfg, unix_now()).await.unwrap().account.line_id;
        let server = server.clone();
        let (first, receipt) = oneshot::channel();
        first_receipts.push(receipt);
        let second = if index == STOPPED { None } else {
            let (start, go) = oneshot::channel();
            let (done, receipt) = oneshot::channel();
            resume.push(start);
            second_receipts.push(receipt);
            Some((go, done))
        };
        workers.push(tokio::spawn(Box::pin(async move {
            let mut peer = CommonPeer::open(listener, server).await;
            let packet = peer.next().await.unwrap();
            let login = decode_request(&packet[1..]).unwrap();
            assert_eq!(login.method, n::rpc_login::LOGIN_SESSION_METHOD.as_bytes());
            let mut fields = Reader::versioned(login.arguments).unwrap();
            assert_eq!(fields.bytes().unwrap(), format!("[username:{name}@fixture.invalid]").as_bytes());
            assert_eq!(fields.bytes().unwrap(), selector.as_bytes());
            peer.send(&[reply(login.call_id, &login_result())]).await;
            let (uri, flag) = hosting_call(&mut peer).await;
            assert_eq!(uri, format!("fixture-gateway-{index}").as_bytes());
            assert_eq!(flag, b"4");
            // Same sender, time, content and remote request ID on every connection.
            deliver(&mut peer, selector.as_bytes(), 91, "shared text").await;
            first.send(()).unwrap();
            if let Some((go, done)) = second {
                go.await.unwrap();
                deliver(&mut peer, selector.as_bytes(), 92, &format!("only-{index}")).await;
                done.send(()).unwrap();
            }
            finish_account(&mut peer).await;
        })));
        lines.push(line);
    }
    for result in futures_util::future::join_all(lines.iter().map(|line| manager.start(line, 1, unix_now()))).await {
        result.unwrap();
    }
    for receipt in first_receipts { receipt.await.unwrap(); }
    let mut ids = std::collections::HashSet::new();
    for line in &lines {
        let state = manager.get(line, unix_now()).await.unwrap();
        assert_eq!(state.phase, "hosted");
        assert!(state.incoming_message_ready && !state.incoming_call_ready && !state.outbound_authorized);
        let rows = manager.messages(line, 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].message.content, "shared text");
        assert!(ids.insert(rows[0].message.id));
    }
    assert!(!manager.stop(&lines[STOPPED], 1, unix_now()).await.unwrap().io_cleanup_required);
    for start in resume { start.send(()).unwrap(); }
    for receipt in second_receipts { receipt.await.unwrap(); }
    for (index, line) in lines.iter().enumerate() {
        let state = manager.get(line, unix_now()).await.unwrap();
        assert_eq!(state.incoming_message_ready, index != STOPPED);
        let rows = manager.messages(line, 10).unwrap();
        assert_eq!(rows.len(), if index == STOPPED { 1 } else { 2 });
        assert!(rows.iter().all(|row| row.message.line_id.as_deref() == Some(line.as_str())));
        if index != STOPPED {
            assert_eq!(rows[0].message.content, format!("only-{index}"));
            assert!(ids.insert(rows[0].message.id));
        }
        let events = temp.database.get_recent_app_events(Some(line), 10).unwrap();
        assert_eq!(events.iter().filter(|e| e.event_type == "sms.received").count(), rows.len());
    }
    assert_eq!(ids.len(), 17);
    assert_eq!(manager.shutdown_all().await, 0);
    for worker in workers { worker.await.unwrap(); }
    for (index, line) in lines.iter().enumerate() {
        assert!(!temp.database.with_conn(|c| n::account_runs::ownership_pending(c, line)).unwrap());
        assert_eq!(manager.messages(line, 10).unwrap().len(), if index == STOPPED { 1 } else { 2 });
    }
}

#[tokio::test]
async fn nine_native_receivers_isolate_sms_and_keep_eight_live_after_one_stops() {
    tokio::time::timeout(Duration::from_secs(30), Box::pin(exercise_lines())).await.unwrap();
}
