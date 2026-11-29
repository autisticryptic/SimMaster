// Actions only: real authenticated HTTP router, isolated SQLite and the same
// two original synthetic Common connections used by the account regressions.
use crate::connectivity::app_voice::providers::jegotrip::session_alias_account_peer as alias_peer;
const ALIAS_TEST_PATH: &str = "/api/non-3gpp/accounts/app-account-0123456789abcdef0123456789abcdef/session-aliases/read";
fn alias_input() -> serde_json::Value { serde_json::json!({"expected_revision":1,"read_consent":true}) }
fn alias_error(body: &str, code: &str) {
    no_secrets(body);
    assert_eq!(serde_json::from_str::<serde_json::Value>(body).unwrap(), serde_json::json!({"status":"error","message":code}));
}
struct AliasHttp {
    state: TempState, served: Served, cookie: String, line: String, path: String,
    steps: tokio::sync::mpsc::Sender<alias_peer::Step>, peer: tokio::task::JoinHandle<usize>,
}
impl AliasHttp {
    async fn open(enabled: bool) -> Self {
        let state = build_test_router().await.expect("Actions private D-Bus required; no skip");
        let served = serve(state.router.clone()).await; let cookie = authenticate(&served).await;
        let cert = Certificates::generate("IP:127.0.0.1");
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,0)).await.unwrap();
        let cfg = alias_peer::profile(&cert.root, listener.local_addr().unwrap().port(), enabled);
        let (status,headers,body) = account_request(&served,reqwest::Method::POST,"/api/non-3gpp/accounts",
            Some(serde_json::json!({"provider_id":"app_voice","config":cfg})),Some(&cookie)).await;
        assert_eq!(status,StatusCode::CREATED); no_store(&headers); no_secrets(&body);
        assert!(!body.contains("session_alias_read_installed")); let line = created_line(&body);
        let path=format!("/api/non-3gpp/accounts/{line}/session-aliases/read");
        let (s,h,b)=account_request(&served,reqwest::Method::POST,&path,Some(alias_input()),Some(&cookie)).await;
        assert_eq!(s,StatusCode::SERVICE_UNAVAILABLE); no_store(&h); alias_error(&b,"app_account_session_alias_scope_invalid");
        let (steps,rx) = tokio::sync::mpsc::channel(2);
        let peer = tokio::spawn(Box::pin(alias_peer::serve(listener,cert.server_config(&tokio_rustls::rustls::version::TLS13),rx)));
        let (s,_,_) = account_request(&served,reqwest::Method::POST,&format!("/api/non-3gpp/accounts/{line}/start"),Some(serde_json::json!({"expected_revision":1})),Some(&cookie)).await;
        assert_eq!(s,StatusCode::ACCEPTED);
        tokio::time::timeout(std::time::Duration::from_secs(6),async { while state.app.app_accounts.get(&line,100).await.unwrap().phase!="hosted" { tokio::task::yield_now().await; } }).await.unwrap();
        let (s,h,b)=account_request(&served,reqwest::Method::GET,&format!("/api/non-3gpp/accounts/{line}"),None,Some(&cookie)).await;
        assert_eq!(s,StatusCode::OK);no_store(&h);no_secrets(&b);let view:serde_json::Value=serde_json::from_str(&b).unwrap();
        assert_eq!(view["data"].get("session_alias_read_installed").and_then(|v|v.as_bool()),enabled.then_some(true));assert!(!b.contains("reported_rows"));
        Self{state,served,cookie,line,path,steps,peer}
    }
    async fn request(&self) -> (StatusCode, reqwest::header::HeaderMap, String) {
        account_request(&self.served,reqwest::Method::POST,&self.path,Some(alias_input()),Some(&self.cookie)).await
    }
    async fn plan(&self, rows: alias_peer::Rows) -> (tokio::sync::oneshot::Receiver<()>,tokio::sync::oneshot::Sender<()>) {
        let(seen,rx)=tokio::sync::oneshot::channel();let(tx,release)=tokio::sync::oneshot::channel();
        self.steps.send(alias_peer::Step{rows,seen,release}).await.unwrap();(rx,tx)
    }
    async fn logout(&self) {
        let(s,_,_)=account_request(&self.served,reqwest::Method::POST,"/api/auth/logout",None,Some(&self.cookie)).await;assert_eq!(s,StatusCode::OK);
    }
    async fn close(self, wanted_reads:usize) {
        assert!(!self.state.app.app_accounts.stop(&self.line,1,100).await.unwrap().io_cleanup_required);
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(12),self.peer).await.unwrap().unwrap(),wanted_reads);
        assert!(self.state.app.app_accounts.get(&self.line,100).await.unwrap().session_alias_read_installed.is_none());
        let leases=self.state.app.database.with_conn(|c|c.query_row("SELECT count(*) FROM app_voice_runtime_leases WHERE line_id=?1",[&self.line],|r|r.get::<_,i64>(0)).map_err(|_|"fixture lease")).unwrap();assert_eq!(leases,0);
    }
}
#[tokio::test]
async fn session_alias_http_requires_real_admin_cookie_in_protected_and_open_console_modes() {
    let state=build_test_router().await.expect("Actions private D-Bus required; no skip");let served=serve(state.router.clone()).await;
    let (s,h,b)=account_request(&served,reqwest::Method::POST,ALIAS_TEST_PATH,Some(alias_input()),None).await;
    assert_eq!(s,StatusCode::UNAUTHORIZED);no_store(&h);no_secrets(&b);
    let cookie=authenticate(&served).await;let mut settings=state.config_manager.get_security();settings.password_protection_enabled=false;state.config_manager.set_security(settings).unwrap();
    for offered in [None,Some("simadmin_session=not-a-valid-session")] {
        let(s,h,b)=account_request(&served,reqwest::Method::POST,ALIAS_TEST_PATH,Some(alias_input()),offered).await;
        assert_eq!(s,StatusCode::UNAUTHORIZED);no_store(&h);alias_error(&b,"app_account_session_alias_auth_required");
    }
    let(s,h,b)=account_request(&served,reqwest::Method::POST,ALIAS_TEST_PATH,Some(alias_input()),Some(&cookie)).await;
    assert_eq!(s,StatusCode::NOT_FOUND);no_store(&h);alias_error(&b,"app_account_not_found");
    assert!(state.app.app_accounts.list(100).await.unwrap().is_empty());
}
#[tokio::test]
async fn session_alias_http_accepts_only_a_bounded_two_field_object_without_query_or_get() {
    let state=build_test_router().await.expect("Actions private D-Bus required; no skip");let served=serve(state.router.clone()).await;let cookie=authenticate(&served).await;
    let raw=crate::platform::dns::http_client_builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(10)).build().unwrap();
    for bad in [r#"[1,true]"#,r#"{}"#,r#"{"expected_revision":1}"#,r#"{"expected_revision":1,"read_consent":false,"read_consent":true}"#,
        r#"{"expected_revision":1,"expected_revision":1,"read_consent":true}"#,r#"{"expected_revision":"1","read_consent":true}"#,r#"{"expected_revision":1,"read_consent":1}"#] {
        let r=raw.post(format!("{}{ALIAS_TEST_PATH}",served.base)).header("cookie",&cookie).header("content-type","application/json").body(bad.to_owned()).send().await.unwrap();
        assert_eq!(r.status().as_u16(),400);no_store(r.headers());alias_error(&r.text().await.unwrap(),"app_account_session_alias_request_invalid");
    }
    for field in ["uid","realm","kind","selector","token","aliases","nonce","clear_unknown","write_consent"] {
        let mut input=alias_input();input[field]=serde_json::json!("fixture-private-input");let(s,h,b)=account_request(&served,reqwest::Method::POST,ALIAS_TEST_PATH,Some(input),Some(&cookie)).await;
        assert_eq!(s,StatusCode::BAD_REQUEST);no_store(&h);alias_error(&b,"app_account_session_alias_request_invalid");
    }
    let r=raw.post(format!("{}{ALIAS_TEST_PATH}",served.base)).header("cookie",&cookie).header("content-type","application/json").body(format!("{}{}"," ".repeat(256),alias_input())).send().await.unwrap();
    assert_eq!(r.status().as_u16(),413);no_store(r.headers());alias_error(&r.text().await.unwrap(),"app_account_session_alias_request_too_large");
    let(s,h,b)=account_request(&served,reqwest::Method::POST,&format!("{ALIAS_TEST_PATH}?realm=fixture-private"),Some(alias_input()),Some(&cookie)).await;
    assert_eq!(s,StatusCode::BAD_REQUEST);no_store(&h);alias_error(&b,"app_account_session_alias_request_invalid");
    let(s,_,_)=account_request(&served,reqwest::Method::GET,ALIAS_TEST_PATH,None,Some(&cookie)).await;assert_eq!(s,StatusCode::METHOD_NOT_ALLOWED);
}
#[tokio::test]
async fn session_alias_http_default_off_consent_and_revision_refuse_without_any_read() {Box::pin(async{
    let f=AliasHttp::open(false).await;
    for (input,expected,code) in [(serde_json::json!({"expected_revision":1,"read_consent":false}),StatusCode::FORBIDDEN,"app_account_session_alias_consent_required"),
        (serde_json::json!({"expected_revision":2,"read_consent":true}),StatusCode::CONFLICT,"app_account_revision_conflict"),
        (alias_input(),StatusCode::FORBIDDEN,"app_account_session_alias_not_installed")] {
        let(s,h,b)=account_request(&f.served,reqwest::Method::POST,&f.path,Some(input),Some(&f.cookie)).await;assert_eq!(s,expected);no_store(&h);alias_error(&b,code);
    }
    f.close(0).await;
}).await;}
#[tokio::test]
async fn session_alias_http_reports_only_this_count_distinguishes_rejection_and_keeps_unknown_write() {Box::pin(async{
    let f=AliasHttp::open(true).await;
    f.state.app.database.with_conn(|c|c.execute("INSERT INTO app_voice_relation_writes(line_id,revision,user_nonce,intent_hash,identity_key,run_nonce,scope_epoch,target_kind,additions,updates,removals,state,updated_at) VALUES(?1,1,?2,zeroblob(32),zeroblob(32),'original','original','buddy',1,0,0,0,'2026-01-01T00:00:00Z')",rusqlite::params![f.line,"c".repeat(32)]).map_err(|_|"fixture")).unwrap();
    for(rows,count) in [(alias_peer::Rows::Two,Some(2)),(alias_peer::Rows::Rejected,None),(alias_peer::Rows::Empty,Some(0))] {
        let(seen,go)=f.plan(rows).await;let mut read=Box::pin(f.request());tokio::select!{_=&mut read=>panic!("before semantic result"),v=seen=>v.unwrap()};go.send(()).unwrap();
        let(s,h,b)=read.await;no_store(&h);no_secrets(&b);
        if let Some(n)=count { assert_eq!(s,StatusCode::OK);assert_eq!(serde_json::from_str::<serde_json::Value>(&b).unwrap(),serde_json::json!({"status":"ok","message":"ok","data":{"reported_rows":n}})); }
        else {assert_eq!(s,StatusCode::SERVICE_UNAVAILABLE);alias_error(&b,"app_account_session_alias_reply_invalid");}
    }
    let writes=f.state.app.app_accounts.relation_write_history(&f.line,128).unwrap();assert_eq!(writes.len(),1);assert_eq!(writes[0].state,"uncertain");
    assert!(f.state.app.app_accounts.relation_intent_history(&f.line,128).unwrap().is_empty());assert!(f.state.app.database.get_recent_app_events(Some(&f.line),128).unwrap().is_empty());f.close(3).await;
}).await;}
#[tokio::test]
async fn session_alias_http_logout_while_controller_is_held_cancels_before_sdk_submission() {Box::pin(async{
    let f=AliasHttp::open(true).await;let manager=&f.state.app.app_accounts;
    let(entered,ready)=tokio::sync::oneshot::channel();let(release,wait)=tokio::sync::oneshot::channel();
    let mut holding=Box::pin(manager.relation_controller_pause_for_test(&f.line,entered,wait));tokio::select!{_=&mut holding=>panic!("controller released early"),v=ready=>v.unwrap()};
    let start=manager.relation_resources_for_test(&f.line).unwrap().0;let mut read=Box::pin(f.request());
    tokio::select!{_=&mut read=>panic!("original controller held"),r=tokio::time::timeout(std::time::Duration::from_secs(2),async{while manager.relation_resources_for_test(&f.line).unwrap().0<=start{tokio::task::yield_now().await;}})=>r.unwrap()};
    f.logout().await;release.send(()).unwrap();holding.await.unwrap();let(s,h,b)=read.await;assert_eq!(s,StatusCode::UNAUTHORIZED);no_store(&h);alias_error(&b,"app_account_session_alias_auth_required");f.close(0).await;
}).await;}
#[tokio::test]
async fn session_alias_http_revoked_cookie_cannot_obtain_submitted_reply_and_no_replay_occurs() {Box::pin(async{
    let f=AliasHttp::open(true).await;let(seen,go)=f.plan(alias_peer::Rows::Two).await;let mut read=Box::pin(f.request());
    tokio::select!{_=&mut read=>panic!("before held result"),v=seen=>v.unwrap()};f.logout().await;go.send(()).unwrap();
    let(s,h,b)=read.await;assert_eq!(s,StatusCode::UNAUTHORIZED);no_store(&h);alias_error(&b,"app_account_session_alias_auth_required");f.close(1).await;
}).await;}
