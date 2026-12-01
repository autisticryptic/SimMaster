// Actions only: the real admin HTTP router, original SQLite and two loopback
// Common connections. No SDK/service side effects outside the fixture.
use crate::connectivity::app_voice::providers::jegotrip::{account_runtime::mixed_admin_test_peer as mixed_peer,session_alias_account_peer as mixed_profile};
const MIXED_TEST_PATH:&str="/api/non-3gpp/accounts/app-account-0123456789abcdef0123456789abcdef/groups/create/mixed";
const MIXED_TEST_NONCE:&str="77770000111122223333444455556666";
fn mixed_http_input()->serde_json::Value{
    let members=["[uid:33_7]","[username:alice@account-domain.invalid]","[phone:+12345@account-domain.invalid]"].map(|label|serde_json::json!({"label":label,"relation_type":257,"first":"first","second":"","properties":[]}));
    serde_json::json!({"expected_revision":1,"nonce":MIXED_TEST_NONCE,"name":"team","group_type":0,"members":members,"properties":[],
        "consent":true,"resolution_read_consent":true,"write_consent":true,"properties_read_consent":true})
}
fn mixed_http_error(body:&str,code:&str){no_secrets(body);assert_eq!(serde_json::from_str::<serde_json::Value>(body).unwrap(),serde_json::json!({"status":"error","message":code}));}
fn mixed_http_redacted(body:&str){
    no_secrets(body);
    for private in [MIXED_TEST_NONCE,"alice","33_7","+12345","fixture-auth","account-domain.invalid","711111111_822222222","811111111-922222222","group_id","request_id","admin_mixed_hash","arguments_hash"]{assert!(!body.contains(private));}
}
struct MixedHttp{
    state:TempState,served:Served,cookie:String,line:String,prefix:String,path:String,
    steps:tokio::sync::mpsc::Sender<mixed_peer::Step>,peer:tokio::task::JoinHandle<usize>,
}
impl MixedHttp{
    async fn open(enabled:bool,flow:Option<(mixed_peer::WriteFlow,Option<mixed_peer::ReplyGate>)>)->Self{
        let state=build_test_router().await.expect("Actions private D-Bus required; no skip");
        let served=serve(state.router.clone()).await;let cookie=authenticate(&served).await;
        let cert=Certificates::generate("IP:127.0.0.1");let listener=tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,0)).await.unwrap();
        let mut config=mixed_profile::profile(&cert.root,listener.local_addr().unwrap().port(),true);
        config["profile"]["group_creation"]=serde_json::json!({"create":true,"read_properties":true});
        if enabled{config["profile"]["group_mixed_write"]=serde_json::json!({"write":true});}
        let(s,h,b)=account_request(&served,reqwest::Method::POST,"/api/non-3gpp/accounts",Some(serde_json::json!({"provider_id":"app_voice","config":config})),Some(&cookie)).await;
        assert_eq!(s,StatusCode::CREATED);no_store(&h);no_secrets(&b);
        let line=created_line(&b);let prefix=format!("/api/non-3gpp/accounts/{line}");let path=format!("{prefix}/groups/create/mixed");
        let dialogue=flow.map(|(flow,gate)|mixed_peer::WriteDialogue::new_admin(flow,state.app.database.clone(),line.clone(),gate));
        let(steps,rx)=tokio::sync::mpsc::channel(2);
        let peer=tokio::spawn(Box::pin(mixed_peer::serve_dialogue(listener,cert.server_config(&tokio_rustls::rustls::version::TLS13),rx,true,dialogue)));
        let(s,_,_)=account_request(&served,reqwest::Method::POST,&format!("{prefix}/start"),Some(serde_json::json!({"expected_revision":1})),Some(&cookie)).await;
        assert_eq!(s,StatusCode::ACCEPTED);
        tokio::time::timeout(std::time::Duration::from_secs(6),async{while state.app.app_accounts.get(&line,100).await.unwrap().phase!="hosted"{tokio::task::yield_now().await;}}).await.unwrap();
        let(s,h,b)=account_request(&served,reqwest::Method::GET,&prefix,None,Some(&cookie)).await;
        assert_eq!(s,StatusCode::OK);no_store(&h);no_secrets(&b);
        let view:serde_json::Value=serde_json::from_str(&b).unwrap();assert_eq!(view["data"].get("group_mixed_write_supported").and_then(|v|v.as_bool()),enabled.then_some(true));
        Self{state,served,cookie,line,prefix,path,steps,peer}
    }
    async fn request(&self)->(StatusCode,reqwest::header::HeaderMap,String){
        account_request(&self.served,reqwest::Method::POST,&self.path,Some(mixed_http_input()),Some(&self.cookie)).await
    }
    async fn run_reads(&self)->(StatusCode,reqwest::header::HeaderMap,String){
        let mut releases=Vec::new();
        for mode in [mixed_peer::Mode::AliasEmpty,mixed_peer::Mode::Good]{
            let(seen,ready)=tokio::sync::oneshot::channel();let(go,release)=tokio::sync::oneshot::channel();releases.push((ready,go));
            self.steps.send(mixed_peer::Step{mode,seen,release}).await.unwrap();
        }
        let mut request=Box::pin(self.request());
        for (ready,go) in releases{tokio::select!{v=&mut request=>panic!("before original read completion: {}",v.0),r=ready=>r.unwrap()};go.send(()).unwrap();}
        request.await
    }
    async fn close(self,wanted_reads:usize){
        assert!(!self.state.app.app_accounts.stop(&self.line,1,100).await.unwrap().io_cleanup_required);
        assert_eq!(tokio::time::timeout(std::time::Duration::from_secs(12),self.peer).await.unwrap().unwrap(),wanted_reads);
    }
}

#[tokio::test]
async fn mixed_admin_http_requires_a_real_session_even_with_general_protection_off(){Box::pin(async{
    let state=build_test_router().await.expect("Actions private D-Bus required");let served=serve(state.router.clone()).await;
    let(s,h,b)=account_request(&served,reqwest::Method::POST,MIXED_TEST_PATH,Some(mixed_http_input()),None).await;
    assert_eq!(s,StatusCode::UNAUTHORIZED);no_store(&h);no_secrets(&b);
    let cookie=authenticate(&served).await;let mut settings=state.config_manager.get_security();settings.password_protection_enabled=false;state.config_manager.set_security(settings).unwrap();
    for claim in [None,Some("simadmin_session=synthetic-invalid")]{
        let(s,h,b)=account_request(&served,reqwest::Method::POST,MIXED_TEST_PATH,Some(mixed_http_input()),claim).await;
        assert_eq!(s,StatusCode::UNAUTHORIZED);no_store(&h);mixed_http_error(&b,"app_account_group_mixed_auth_required");
    }
    let(s,h,b)=account_request(&served,reqwest::Method::POST,MIXED_TEST_PATH,Some(mixed_http_input()),Some(&cookie)).await;
    assert_eq!(s,StatusCode::NOT_FOUND);no_store(&h);mixed_http_error(&b,"app_account_not_found");
    assert!(state.app.app_accounts.list(100).await.unwrap().is_empty());
}).await;}
#[tokio::test]
async fn mixed_admin_http_bounds_and_rejects_positionals_duplicates_overrides_and_queries(){Box::pin(async{
    let state=build_test_router().await.expect("Actions private D-Bus required");let served=serve(state.router.clone()).await;let cookie=authenticate(&served).await;
    for field in ["expected_owner_uid","group_id","domain_name","source","token","role_override","operation"]{
        let mut input=mixed_http_input();input[field]=serde_json::json!("must-not-be-accepted");
        let(s,h,b)=account_request(&served,reqwest::Method::POST,MIXED_TEST_PATH,Some(input),Some(&cookie)).await;
        assert_eq!(s,StatusCode::BAD_REQUEST);no_store(&h);mixed_http_error(&b,"app_account_group_mixed_invalid");
    }
    let mut positional=mixed_http_input();positional["members"][0]=serde_json::json!(["[uid:33_7]",257,"first","",[]]);
    let mut no_aid=mixed_http_input();no_aid["members"]=serde_json::json!([{"label":"33_7","relation_type":257,"first":"first","second":""}]);
    let raw=crate::platform::dns::http_client_builder().no_proxy().redirect(reqwest::redirect::Policy::none()).timeout(std::time::Duration::from_secs(10)).build().unwrap();
    let mut cases=vec![("[1,true]".to_owned(),400),(format!("{{\"consent\":false,{}",&mixed_http_input().to_string()[1..]),400),
        (positional.to_string(),400),(no_aid.to_string(),400),(format!("{}{}"," ".repeat(128*1024),mixed_http_input()),413)];
    for (body,wanted) in cases.drain(..){
        let r=raw.post(format!("{}{MIXED_TEST_PATH}",served.base)).header("cookie",&cookie).header("content-type","application/json").body(body).send().await.unwrap();
        assert_eq!(r.status().as_u16(),wanted);no_store(r.headers());mixed_http_error(&r.text().await.unwrap(),if wanted==413{"app_account_group_mixed_request_too_large"}else{"app_account_group_mixed_invalid"});
    }
    let(s,h,b)=account_request(&served,reqwest::Method::POST,&format!("{MIXED_TEST_PATH}?realm=other.invalid"),Some(mixed_http_input()),Some(&cookie)).await;
    assert_eq!(s,StatusCode::BAD_REQUEST);no_store(&h);mixed_http_error(&b,"app_account_group_mixed_invalid");
    let(s,_,_)=account_request(&served,reqwest::Method::GET,MIXED_TEST_PATH,None,Some(&cookie)).await;assert_eq!(s,StatusCode::METHOD_NOT_ALLOWED);
}).await;}
#[tokio::test]
async fn mixed_admin_http_default_off_and_unresolved_write_never_prepare_or_read(){Box::pin(async{
    let disabled=MixedHttp::open(false,None).await;
    for(field,code)in[("consent","app_account_group_mixed_consent_required"),("resolution_read_consent","app_account_group_mixed_consent_required"),("write_consent","app_account_group_mixed_write_consent_required")]{
        let mut input=mixed_http_input();input[field]=false.into();
        let(s,h,b)=account_request(&disabled.served,reqwest::Method::POST,&disabled.path,Some(input),Some(&disabled.cookie)).await;
        assert_eq!(s,StatusCode::FORBIDDEN);no_store(&h);mixed_http_error(&b,code);
    }
    let(s,h,b)=disabled.request().await;assert_eq!(s,StatusCode::FORBIDDEN);no_store(&h);mixed_http_error(&b,"app_account_group_mixed_write_not_installed");
    assert!(disabled.state.app.app_accounts.relation_intent_history(&disabled.line,128).unwrap().is_empty());disabled.close(0).await;
    let f=MixedHttp::open(true,None).await;
    f.state.app.database.with_conn(|c|c.execute("INSERT INTO app_voice_relation_writes(line_id,revision,user_nonce,intent_hash,identity_key,run_nonce,scope_epoch,target_kind,additions,updates,removals,state,updated_at) VALUES(?1,1,?2,zeroblob(32),zeroblob(32),'original','original','buddy',1,0,0,0,'2026-01-01T00:00:00Z')",rusqlite::params![f.line,"c".repeat(32)]).map_err(|_|"fixture")).unwrap();
    let(s,h,b)=f.request().await;assert_eq!(s,StatusCode::CONFLICT);no_store(&h);mixed_http_error(&b,"app_account_relation_uncertain");
    assert!(f.state.app.app_accounts.relation_intent_history(&f.line,128).unwrap().is_empty());
    assert_eq!(f.state.app.app_accounts.relation_write_history(&f.line,128).unwrap()[0].state,"uncertain");f.close(0).await;
}).await;}
#[tokio::test]
async fn mixed_admin_http_original_create_and_independent_read_pair_with_distinct_history(){Box::pin(async{
    let f=MixedHttp::open(true,Some((mixed_peer::WriteFlow::ConfirmedRead,None))).await;
    let(s,h,b)=f.run_reads().await;assert_eq!(s,StatusCode::OK);no_store(&h);mixed_http_redacted(&b);
    let out:serde_json::Value=serde_json::from_str(&b).unwrap();let write=&out["data"]["write"];
    assert_eq!(write["state"],"confirmed");assert_eq!(write["management"],serde_json::json!({"operation":"create_mixed","properties":2}));
    assert_eq!(out["data"]["properties_read"],serde_json::json!({"state":"observed","accepted":true,"properties":1}));
    let(s,h,b)=account_request(&f.served,reqwest::Method::GET,&format!("{}/relation-intents",f.prefix),None,Some(&f.cookie)).await;
    assert_eq!(s,StatusCode::OK);no_store(&h);mixed_http_redacted(&b);let intents:serde_json::Value=serde_json::from_str(&b).unwrap();let intent=&intents["data"][0];
    assert_eq!(intent["write_id"],write["id"]);assert_eq!(intent["management"],write["management"]);
    let(s,h,b)=f.request().await;assert_eq!(s,StatusCode::CONFLICT);no_store(&h);mixed_http_error(&b,"app_account_relation_nonce_retired");
    let legacy=serde_json::json!({"expected_revision":1,"nonce":MIXED_TEST_NONCE,"name":"team","group_type":0,"expected_owner_uid":"711111111_822222222","members":[{"uid":"711111111_822222222","relation_type":257,"first":"first","second":""}],"consent":true,"write_consent":true});
    let(s,h,b)=account_request(&f.served,reqwest::Method::POST,&format!("{}/groups/create",f.prefix),Some(legacy),Some(&f.cookie)).await;
    assert_eq!(s,StatusCode::CONFLICT);no_store(&h);mixed_http_error(&b,"app_account_relation_nonce_conflict");f.close(2).await;
}).await;}
#[tokio::test]
async fn mixed_admin_http_logout_before_actor_admission_retires_the_same_intent(){Box::pin(async{
    let f=MixedHttp::open(true,None).await;let manager=&f.state.app.app_accounts;
    let (entered,ready)=tokio::sync::oneshot::channel();let(release,wait)=tokio::sync::oneshot::channel();
    let mut holding=Box::pin(manager.relation_controller_pause_for_test(&f.line,entered,wait));
    tokio::select!{_=&mut holding=>panic!("controller released early"),v=ready=>v.unwrap()};
    let mut request=Box::pin(f.request());
    tokio::select!{v=&mut request=>panic!("before controller release: {}",v.0),r=tokio::time::timeout(std::time::Duration::from_secs(2),async{
        while !manager.relation_intent_history(&f.line,128).unwrap().iter().any(|x|x.state=="preparing"){tokio::task::yield_now().await;}
    })=>r.unwrap()}
    let(s,_,_)=account_request(&f.served,reqwest::Method::POST,"/api/auth/logout",None,Some(&f.cookie)).await;assert_eq!(s,StatusCode::OK);
    release.send(()).unwrap();holding.await.unwrap();let(s,h,b)=request.await;assert_eq!(s,StatusCode::UNAUTHORIZED);no_store(&h);mixed_http_error(&b,"app_account_group_mixed_auth_required");
    let intents=manager.relation_intent_history(&f.line,128).unwrap();assert_eq!(intents.len(),1);assert_eq!(intents[0].state,"not_sent");assert_eq!(intents[0].management.as_ref().unwrap().operation,"create_mixed");
    assert!(manager.relation_write_history(&f.line,128).unwrap().is_empty());f.close(0).await;
}).await;}
#[tokio::test]
async fn mixed_admin_http_revocation_after_send_preserves_commit_without_reply_or_after_read(){Box::pin(async{
    let(sent,arrived)=tokio::sync::oneshot::channel();let(release,ready)=tokio::sync::oneshot::channel();
    let gate=mixed_peer::ReplyGate{sent,release:ready};
    let f=MixedHttp::open(true,Some((mixed_peer::WriteFlow::ConfirmedOnly,Some(gate)))).await;
    let mut request=Box::pin(f.run_reads());
    tokio::select!{v=&mut request=>panic!("before exact CREATE reply: {}",v.0),r=arrived=>r.unwrap()};
    // A local command queued behind CREATE establishes the original actor's
    // submitted boundary, not merely bytes observed before its final flush.
    f.state.app.app_accounts.im_send_actor_barrier_for_test(&f.line,1).await.unwrap();
    let(s,_,_)=account_request(&f.served,reqwest::Method::POST,"/api/auth/logout",None,Some(&f.cookie)).await;assert_eq!(s,StatusCode::OK);
    release.send(()).unwrap();let(s,h,b)=request.await;assert_eq!(s,StatusCode::UNAUTHORIZED);no_store(&h);mixed_http_error(&b,"app_account_group_mixed_auth_required");
    let rows=f.state.app.app_accounts.relation_write_history(&f.line,128).unwrap();assert_eq!(rows.len(),1);assert_eq!(rows[0].state,"confirmed");
    assert_eq!(rows[0].management.as_ref().unwrap().operation,"create_mixed");f.close(2).await;
}).await;}
