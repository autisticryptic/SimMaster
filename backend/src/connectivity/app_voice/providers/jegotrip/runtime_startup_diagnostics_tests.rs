//! Actions-only runtime/account projection of original startup failures.
use super::*;
use crate::connectivity::app_voice::providers::jegotrip::{startup_diagnostics::{StartupPhase,StartupStage},
    account_runtime::AccountManager,account_test_support::TempDatabase};

#[test]
fn bootstrap_direct_metadata_is_isolated_to_the_installed_service_and_never_overrides_an_explicit_route() {
    use crate::connectivity::app_voice::providers::jegotrip::router_connector::{RouterAnchor, RouterPolicy};
    let cert=Certificates::generate("DNS:cloud.juphoon.com");
    let host="awstlsa.jegotrip.com.cn";
    let router=RouterPolicy::supplied(&format!("Router:tls -h {host} -p 10900 -ri 12001;"),&[
        RouterAnchor{host,authority:host,router_id:12001,port:10900,root:&cert.root,enable_sni:true,tls_server_name:Some("cloud.juphoon.com")}]).unwrap().with_server_hello(true).unwrap();
    let mut buf=[0u8;16];
    assert!(config_routing(&router,b"Other",&[],&[],&mut buf).unwrap().is_empty());
    let supplied=[Property{key:b"domain".to_vec(),value:b"fixture".to_vec()}];
    assert_eq!(config_routing(&router,b"AccountEntry",&[],&supplied,&mut buf).unwrap(),borrowed(&supplied));
    let fields=config_routing(&router,b"AccountEntry",&[],&[],&mut buf).unwrap();
    assert_eq!(fields.len(),3);
    assert_eq!(fields[0], RpcProperty{key:b"domain",value:b"102286"});
    assert_eq!(fields[1].key,b"__magic");assert_eq!(fields[1].value.len(),16);
    assert_eq!(fields[2],RpcProperty{key:b"__locate",value:b"direct"});
}

#[tokio::test]
async fn invalid_native_login_reply_does_not_request_reauthentication_after_cleanup_or_stop() {
    let cert = Certificates::generate("IP:127.0.0.1");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = cert.server_config(&TLS13);
    let worker = tokio::spawn(async move {
        for (method, body) in [("getAppConfigs.AccountEntry.Account",bootstrap_result()),
            ("loginSession.AccountEntry.Account",vec![0,1])] {
            let (socket,_) = listener.accept().await.unwrap();
            let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let target = relay.local_addr().unwrap();
            let forward = tokio::spawn(async move {
                let mut socket = socket;
                let mut peer = tokio::net::TcpStream::connect(target).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut socket, &mut peer).await;
            });
            let mut peer = CommonPeer::open(relay,server.clone()).await;
            let packet = peer.next().await.unwrap();
            let req = decode_request(&packet[1..]).unwrap();
            assert_eq!(req.method,method.as_bytes());
            peer.send(&[reply(req.call_id,&body)]).await;
            peer.no_more_common().await;
            forward.await.unwrap();
        }
    });
    let temp = TempDatabase::new();
    let manager = AccountManager::new(temp.database.clone());
    let mut config = bootstrap_account_config(&cert.root,port);
    config.cleanup_on_disconnect = true;
    let line = manager.create(config,100).await.unwrap().account.line_id;
    let _ = manager.start(&line,1,100).await;
    let failed = tokio::time::timeout(Duration::from_secs(8),async {
        loop {
            let view = manager.get(&line,100).await.unwrap();
            if !view.io_cleanup_required && view.last_error.is_some() {break view;}
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(failed.last_error,Some("app_account_sdk_response_invalid"));
    assert_eq!(failed.startup_failure.unwrap().code,"jegotrip_login_malformed");
    assert!(!failed.incoming_message_ready && !failed.incoming_call_ready);
    let stopped = manager.stop(&line,1,100).await.unwrap();
    assert!(stopped.last_error.is_none());
    tokio::time::timeout(Duration::from_secs(5),worker).await.unwrap().unwrap();
}

#[tokio::test]
async fn bootstrap_actor_preserves_remote_release_before_the_event_queue_closes() {
    let cert = Certificates::generate("IP:127.0.0.1");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = cert.server_config(&TLS13);
    let worker = tokio::spawn(async move {
        let mut peer = CommonPeer::open(listener, server).await;
        let packet = peer.next().await.unwrap();
        assert_eq!(decode_request(&packet[1..]).unwrap().method,b"getAppConfigs.AccountEntry.Account");
        peer.send(&[vec![4]]).await;
        peer.no_more_common().await;
    });
    let profile = RuntimeProfile::supplied_common_bootstrap(bootstrap_inputs(), bootstrap_common(&cert.root,port), bootstrap_route()).unwrap();
    let connector = Arc::new(LegacyDenied{calls:AtomicUsize::new(0)});
    let (backend,_events) = NativeHostingBackend::new(profile,connector.clone());
    let original = owner();
    assert!(backend.login(original.clone(), SdkLoginRequest{server_address:BOOTSTRAP_SDK,..request(&cert.root)}).await.is_err());
    let failure = backend.startup_failure_observation(&original).unwrap();
    assert_eq!(failure.phase,StartupPhase::Bootstrap);
    assert_eq!(failure.stage,StartupStage::CommonFraming);
    assert_eq!(failure.code,"jegotrip_common_peer_release");
    assert_eq!(connector.calls.load(Ordering::Acquire),0);
    backend.logout(original).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5),worker).await.unwrap().unwrap();
}

#[tokio::test]
async fn matched_bootstrap_missing_properties_has_a_finite_cause_and_never_dials_the_account() {
    let cert=Certificates::generate("IP:127.0.0.1");
    let listener=TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port=listener.local_addr().unwrap().port();
    let server=cert.server_config(&TLS13);
    let worker=tokio::spawn(async move {
        let mut peer=CommonPeer::open(listener,server).await;
        let packet=peer.next().await.unwrap();
        let call=decode_request(&packet[1..]).unwrap();
        let mut w=Writer::new();w.boolean(true).unwrap();w.properties(&[]).unwrap();
        w.bytes(DESTINATION.as_bytes()).unwrap();w.bytes(b"").unwrap();w.bytes(b"").unwrap();w.bytes(b"").unwrap();
        peer.send(&[reply(call.call_id,w.finish().expose_to_transport())]).await;
        peer.no_more_common().await;
    });
    let profile=RuntimeProfile::supplied_common_bootstrap(bootstrap_inputs(),bootstrap_common(&cert.root,port),bootstrap_route()).unwrap();
    let connector=Arc::new(LegacyDenied{calls:AtomicUsize::new(0)});
    let (backend,_events)=NativeHostingBackend::new(profile,connector.clone());
    let original=owner();
    assert_eq!(backend.login(original.clone(),SdkLoginRequest{server_address:BOOTSTRAP_SDK,..request(&cert.root)}).await,Err(BackendFailure::Unavailable));
    let failure=backend.startup_failure_observation(&original).unwrap();
    assert_eq!(failure.phase, StartupPhase::Bootstrap);assert_eq!(failure.stage,StartupStage::AppConfig);
    assert_eq!(failure.code,"jegotrip_provision_property_missing");assert!(failure.blocks_reconnect());
    assert_eq!(connector.calls.load(Ordering::Acquire),0);
    backend.logout(original).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5),worker).await.unwrap().unwrap();
}

async fn no_payload_on_bad_name(listener:TcpListener,server:Arc<tokio_rustls::rustls::ServerConfig>) {
    tokio::time::timeout(Duration::from_secs(8),async move {
        let (tcp,_)=listener.accept().await.unwrap();
        if let Ok(mut tls)=tokio_rustls::TlsAcceptor::from(server).accept(tcp).await {
            let mut bytes=[0;32];assert!(matches!(tls.read(&mut bytes).await,Ok(0)|Err(_)));
        }
    }).await.unwrap();
}

#[tokio::test]
async fn bootstrap_startup_diagnostic_survives_retirement_only_for_its_original_owner() {
    let cert=Certificates::generate("DNS:wrong.fixture.invalid");let listener=TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,0)).await.unwrap();
    let port=listener.local_addr().unwrap().port();let server=tokio::spawn(no_payload_on_bad_name(listener,cert.server_config(&TLS13)));
    let profile=RuntimeProfile::supplied_common_bootstrap(bootstrap_inputs(),bootstrap_common(&cert.root,port),bootstrap_route()).unwrap();
    let connector=Arc::new(LegacyDenied{calls:AtomicUsize::new(0)});let(backend,mut events)=NativeHostingBackend::new(profile,connector.clone());
    let original=owner();
    assert_eq!(backend.login(original.clone(),SdkLoginRequest {server_address:BOOTSTRAP_SDK,..request(&cert.root)}).await,Err(BackendFailure::Disconnected));
    let diagnostic=backend.startup_failure_observation(&original).unwrap();
    assert_eq!(diagnostic.phase,StartupPhase::Bootstrap);assert_eq!(diagnostic.stage,StartupStage::RouterTls);
    assert_eq!(diagnostic.code,"jegotrip_tls_handshake_failed");
    assert!(backend.startup_failure_observation(&owner()).is_none());assert!(!backend.original_scope(&original).unwrap().is_open());
    assert!(matches!(events.try_recv(),Err(mpsc::error::TryRecvError::Empty)));assert_eq!(connector.calls.load(Ordering::Acquire),0);
    assert!(backend.account_alive_observation(&original).is_none());backend.logout(original.clone()).await.unwrap();
    assert!(lock(&backend.original(&original).unwrap().state).released);server.await.unwrap();
}

#[tokio::test]
async fn outer_handoff_timeout_records_bootstrap_without_claiming_a_tls_or_login_failure() {
    let cert = Certificates::generate("IP:127.0.0.1");
    // Keep a local listener alive but never send a TLS reply. Only the shared
    // handoff deadline expires, before any per-stage deadline can fire.
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut route = bootstrap_route();
    route.handoff_timeout = Duration::from_millis(150);
    let profile = RuntimeProfile::supplied_common_bootstrap(bootstrap_inputs(), bootstrap_common(&cert.root, port), route).unwrap();
    let connector = Arc::new(LegacyDenied { calls: AtomicUsize::new(0) });
    let (backend, _events) = NativeHostingBackend::new(profile, connector.clone());
    let original = owner();
    let request = SdkLoginRequest { server_address: BOOTSTRAP_SDK, ..request(&cert.root) };
    assert_eq!(backend.login(original.clone(), request).await, Err(BackendFailure::Disconnected));
    let diagnostic = backend.startup_failure_observation(&original).unwrap();
    assert_eq!(diagnostic.phase, StartupPhase::Bootstrap);
    assert_eq!(diagnostic.stage, StartupStage::Attempt);
    assert_eq!(diagnostic.code, "jegotrip_startup_timeout");
    assert!(backend.startup_tls_detail_observation(&original).is_none());
    assert!(backend.startup_connect_detail_observation(&original).is_none());
    assert_eq!(connector.calls.load(Ordering::Acquire), 0);
    backend.logout(original).await.unwrap();
}

#[tokio::test]
async fn direct_common_account_startup_failure_is_not_mislabeled_as_bootstrap() {
    let cert=Certificates::generate("DNS:wrong.fixture.invalid");let listener=TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,0)).await.unwrap();
    let port=listener.local_addr().unwrap().port();let server=tokio::spawn(no_payload_on_bad_name(listener,cert.server_config(&TLS13)));
    let connector=Arc::new(LegacyDenied{calls:AtomicUsize::new(0)});let(backend,_events)=NativeHostingBackend::new(profile(&cert.root,port),connector.clone());
    let original=owner();assert_eq!(backend.login(original.clone(),request(&cert.root)).await,Err(BackendFailure::Disconnected));
    let diagnostic=backend.startup_failure_observation(&original).unwrap();
    assert_eq!(diagnostic.phase,StartupPhase::Account);assert_eq!(diagnostic.stage,StartupStage::RouterTls);
    assert_eq!(diagnostic.code,"jegotrip_tls_handshake_failed");assert_eq!(connector.calls.load(Ordering::Acquire),0);
    backend.logout(original).await.unwrap();server.await.unwrap();
}

#[tokio::test]
async fn account_view_exposes_bounded_startup_failure_without_ready_and_stop_does_not_restore_it() {
    let cert=Certificates::generate("DNS:wrong.fixture.invalid");let listener=TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,0)).await.unwrap();
    let port=listener.local_addr().unwrap().port();let server=tokio::spawn(no_payload_on_bad_name(listener,cert.server_config(&TLS13)));
    let temp=TempDatabase::new();let manager=AccountManager::new(temp.database.clone());
    let created=manager.create(bootstrap_account_config(&cert.root,port),100).await.unwrap();let line=created.account.line_id;
    assert!(created.startup_failure.is_none());assert!(manager.start(&line,1,100).await.is_err());
    let failed=manager.get(&line,100).await.unwrap();assert_eq!(failed.phase,"disconnected");assert!(failed.io_cleanup_required);
    let diagnostic=failed.startup_failure.unwrap();assert_eq!(diagnostic.phase,StartupPhase::Bootstrap);
    assert_eq!(diagnostic.stage,StartupStage::RouterTls);assert_eq!(diagnostic.code,"jegotrip_tls_handshake_failed");
    assert!(!failed.incoming_message_ready);assert!(!failed.incoming_call_ready);assert!(!failed.outbound_authorized);
    assert_eq!(failed.provider_availability,"unsupported");assert!(failed.account_alive_state.is_none());
    let encoded=serde_json::to_string(&failed).unwrap();
    for value in ["fixture","wrong.","phone_login_token","root_der","certificate","private_config","token"] {assert!(!encoded.contains(value));}
    manager.stop(&line,1,100).await.unwrap();let stopped=manager.get(&line,100).await.unwrap();
    assert_eq!(stopped.phase,"stopped");assert!(!stopped.io_cleanup_required);assert!(stopped.startup_failure.is_none());
    assert!(!stopped.incoming_message_ready);assert!(!stopped.incoming_call_ready);
    assert_eq!(temp.database.with_conn(|c|c.query_row("SELECT COUNT(*) FROM app_voice_runtime_leases",[],|r|r.get::<_,i64>(0)).map_err(|_|"test_query_failed")).unwrap(),0);
    assert_eq!(manager.list(100).await.unwrap().len(),1);server.await.unwrap();
}

#[tokio::test]
async fn automatic_cleanup_keeps_only_original_failure_codes_until_manual_stop() {
    let cert = super::super::super::tls_engine::tests::DiagnosticCertificates::generate("DNS:wrong.fixture.invalid");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = bootstrap_account_config(&cert.root, listener.local_addr().unwrap().port());
    config.cleanup_on_disconnect = true;
    let server = tokio::spawn(no_payload_on_bad_name(listener, cert.server_config(&TLS13)));
    let temp = TempDatabase::new();
    let manager = AccountManager::new(temp.database.clone());
    let line = manager.create(config, 100).await.unwrap().account.line_id;
    assert!(manager.start(&line, 1, 100).await.is_err());
    let failed = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let view = manager.get(&line, 100).await.unwrap();
            if !view.io_cleanup_required { break view; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(failed.phase, "disconnected");
    assert_eq!(failed.startup_failure.unwrap().stage, StartupStage::RouterTls);
    assert_eq!(failed.startup_tls_detail.unwrap().phase, StartupPhase::Bootstrap);
    assert!(failed.startup_connect_detail.is_none());
    assert!(!failed.incoming_message_ready && !failed.incoming_call_ready);
    assert!(!serde_json::to_string(&failed).unwrap().contains("fixture"));
    manager.stop(&line, 1, 100).await.unwrap();
    let stopped = manager.get(&line, 100).await.unwrap();
    assert!(stopped.startup_failure.is_none() && stopped.startup_tls_detail.is_none());
    server.await.unwrap();
}

#[path="runtime_tls_detail_tests.rs"]
mod tls_detail;

#[path="runtime_connect_detail_tests.rs"]
mod connect_detail;
