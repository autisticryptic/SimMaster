//! Real AccountManager, SQLite and original bootstrap/destination loopback peers; Actions only.
use super::*;
use crate::connectivity::app_voice::providers::jegotrip as n;
use n::{account_runtime::session_alias::PreparedSessionAliasRead, group_owner_only_test_support as support,
    router_runtime::tests::client_read_io::ClientReadTestPoint};
use std::future::Future;
use tokio::net::TcpListener;
use tokio_rustls::rustls::version::TLS13;
#[path = "session_alias_account_peer.rs"]
mod local_peer;
use local_peer::{Rows, Step};

fn profile(root: &str, port: u16, enabled: bool) -> serde_json::Value {
    let mut v = support::account_json(root, port);
    let p = v["profile"].as_object_mut().unwrap();
    for key in ["group_creation", "group_owner_only"] { p.remove(key); }
    if enabled { p.insert("session_alias_read".into(), serde_json::json!({"current_session":true})); }
    v
}
async fn bounded<F: Future>(f: F) -> F::Output { tokio::time::timeout(Duration::from_secs(12), f).await.expect("original alias account fixture bound") }
struct Fixture {
    temp: TempDatabase, manager: AccountManager, line: String, scope: RpcConnectionScope,
    steps: mpsc::Sender<Step>, peer: tokio::task::JoinHandle<usize>,
}
impl Fixture {
    async fn new(enabled: bool) -> Self {
        let cert = Certificates::generate("IP:127.0.0.1");
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let temp = TempDatabase::new(); let manager = AccountManager::new(temp.database.clone());
        let cfg = serde_json::from_value(profile(&cert.root, listener.local_addr().unwrap().port(), enabled)).unwrap();
        let line = manager.create(cfg, 100).await.unwrap().account.line_id;
        let (steps, rx) = mpsc::channel(2);
        let peer = tokio::spawn(Box::pin(bounded(local_peer::serve(listener, cert.server_config(&TLS13), rx))));
        bounded(manager.start(&line, 1, 100)).await.unwrap(); phase(&manager, &line, "hosted").await;
        let slot = manager.slot(&line).unwrap(); let run = lock(&slot.run).clone().unwrap();
        let owner = run.controller.lock().await.resource_owner().unwrap(); let scope = run.backend.original_scope(&owner).unwrap();
        Self { temp, manager, line, scope, steps, peer }
    }
    fn prepare(&self) -> Result<PreparedSessionAliasRead, &'static str> { self.manager.prepare_session_alias_read(&self.line, 1, true) }
    async fn plan(&self, rows: Rows) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (seen, rx) = oneshot::channel(); let (release, wait) = oneshot::channel();
        self.steps.send(Step { rows, seen, release: wait }).await.unwrap(); (rx, release)
    }
    async fn read(&self, rows: Rows) -> Result<usize, &'static str> {
        let p = self.prepare()?; let (seen, go) = self.plan(rows).await;
        let mut op = Box::pin(self.manager.finish_session_alias_read(p));
        tokio::select! { r=&mut op=>panic!("before original reply {r:?}"), r=bounded(seen)=>r.unwrap() }
        go.send(()).unwrap(); bounded(op).await
    }
    fn alter_blob(&self, restore: bool) {
        let (from, to) = if restore { ("fixTure-number", "fixture-number") } else { ("fixture-number", "fixTure-number") };
        self.temp.database.with_conn(|c| {
            let n = c.execute("UPDATE app_voice_accounts SET private_config=CAST(replace(CAST(private_config AS TEXT),?2,?3) AS BLOB) WHERE line_id=?1 AND revision=1 AND instr(private_config,?2)>0",rusqlite::params![self.line,from,to]).map_err(|_|"fixture blob")?;
            assert_eq!(n, 1); Ok(())
        }).unwrap();
    }
    async fn stop(self, expected: usize) {
        assert!(!bounded(self.manager.stop(&self.line, 1, 100)).await.unwrap().io_cleanup_required);
        assert_eq!(bounded(self.peer).await.unwrap(), expected);
        assert!(!self.scope.is_open()); assert_eq!(self.scope.native_rpc_resources(), (0, 0));
        assert!(!self.temp.database.with_conn(|c| n::account_runs::ownership_pending(c, &self.line)).unwrap());
    }
}

#[test]
fn session_alias_profile_is_separate_private_and_requires_original_bootstrap() {
    let cert = Certificates::generate("IP:127.0.0.1"); let v = profile(&cert.root, 1, true);
    let plain = profile(&cert.root, 1, false);
    let old: AccountConfig = serde_json::from_value(plain).unwrap(); let raw = old.encode_private().unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("session_alias_read"));
    assert_eq!(AccountConfig::decode_private(&raw).unwrap().encode_private().unwrap(), raw);
    let configured: AccountConfig = serde_json::from_value(v.clone()).unwrap();
    let bytes = configured.encode_private().unwrap(); assert_eq!(AccountConfig::decode_private(&bytes).unwrap().encode_private().unwrap(), bytes);
    let p = configured.profile; assert!(p.session_alias_read.unwrap().current_session && p.group_creation.is_none() && p.relation_updates.is_none());
    for kind in 0..5 {
        let mut bad = v.clone(); match kind {
            0 => bad["profile"]["session_alias_read"]["current_session"] = false.into(),
            1 => bad["profile"]["gateway_uri"] = "supplied-not-derived".into(),
            2 => bad["profile"]["client_properties"].as_array_mut().unwrap().push(serde_json::json!({"key":b"Arc.Realm","value":b"other"})),
            3 => bad["profile"]["client_properties"].as_array_mut().unwrap().push(serde_json::json!({"key":b"DomainName","value":b"other"})),
            _ => { bad=n::account_test_support::config_json(&cert.root); bad["profile"]["session_alias_read"]=serde_json::json!({"current_session":true}); }
        }
        assert!(serde_json::from_value::<AccountConfig>(bad).unwrap().runtime_profile().is_err());
    }
    for key in ["realm", "selector", "token", "uri", "id", "write"] {
        let mut bad = v.clone(); bad["profile"]["session_alias_read"][key] = true.into(); assert!(serde_json::from_value::<AccountConfig>(bad).is_err());
    }
}
#[tokio::test]
async fn session_alias_account_reads_full_rows_then_known_empty_never_mutates_unknown_write() { Box::pin(async {
    let f=Fixture::new(true).await;
    f.temp.database.with_conn(|c|c.execute("INSERT INTO app_voice_relation_writes(line_id,revision,user_nonce,intent_hash,identity_key,run_nonce,scope_epoch,target_kind,additions,updates,removals,state,updated_at) VALUES(?1,1,?2,zeroblob(32),zeroblob(32),'original','original','buddy',1,0,0,0,'2026-01-01T00:00:00Z')",rusqlite::params![f.line,"a".repeat(32)]).map_err(|_|"fixture")).unwrap();
    assert_eq!(f.read(Rows::Two).await, Ok(2));
    assert_eq!(f.read(Rows::Rejected).await, Err("app_account_session_alias_reply_invalid"));
    assert_eq!(f.read(Rows::Empty).await, Ok(0));
    let rows = f.manager.relation_write_history(&f.line, 128).unwrap(); assert_eq!(rows.len(), 1); assert_eq!(rows[0].state, "uncertain");
    assert!(f.manager.relation_intent_history(&f.line,128).unwrap().is_empty());
    assert!(f.temp.database.get_recent_app_events(Some(&f.line),128).unwrap().is_empty()); f.stop(3).await;
}).await; }
#[tokio::test]
async fn session_alias_account_absent_opt_in_consent_and_wrong_revision_never_read() { Box::pin(async {
    let f=Fixture::new(false).await;
    assert_eq!(f.manager.prepare_session_alias_read(&f.line,1,false).err(),Some("app_account_session_alias_consent_required"));
    assert_eq!(f.manager.prepare_session_alias_read(&f.line,2,true).err(),Some("app_account_revision_conflict"));
    assert_eq!(f.prepare().err(),Some("app_account_session_alias_not_installed")); f.stop(0).await;
}).await; }
#[tokio::test]
async fn session_alias_account_preparation_is_charged_foreign_manager_and_drop_never_read() { Box::pin(async {
    let f=Fixture::new(true).await; let original=f.scope.native_rpc_resources(); let mut held=Vec::new();
    while let Ok(item)=f.scope.reserve_native_rpc(1){held.push(item);} assert_eq!(f.scope.native_rpc_resources().0,128);
    assert_eq!(f.prepare().err(),Some("app_account_session_alias_capacity")); drop(held);
    let p=f.prepare().unwrap(); assert!(f.scope.native_rpc_resources().1>original.1);
    let other=AccountManager::new(f.temp.database.clone()); assert!(other.finish_session_alias_read(p).await.is_err());
    assert_eq!(f.scope.native_rpc_resources(),original); drop(f.prepare().unwrap()); assert_eq!(f.scope.native_rpc_resources(),original); f.stop(0).await;
}).await; }
#[tokio::test]
async fn session_alias_account_original_lease_nonce_and_live_run_row_are_both_required() { Box::pin(async {
    let f=Fixture::new(true).await; let slot=f.manager.slot(&f.line).unwrap(); let run=lock(&slot.run).clone().unwrap();
    let controller=run.controller.lock().await;
    for lease in [true,false] {
        let (mutate,restore)=if lease {("UPDATE app_voice_runtime_leases SET run_nonce=?2 WHERE line_id=?1","UPDATE app_voice_runtime_leases SET run_nonce=?2 WHERE line_id=?1")}else{("UPDATE app_voice_inbox_runs SET state=?2 WHERE line_id=?1","UPDATE app_voice_inbox_runs SET state=?2 WHERE line_id=?1")};
        let change=|sql:&str,text:&str|f.temp.database.with_conn(|c|c.execute(sql,rusqlite::params![f.line,text]).map_err(|_|"fixture lease")).unwrap();
        let other=if run.run_token.nonce().starts_with('f'){"00000000000000000000000000000000"}else{"ffffffffffffffffffffffffffffffff"};
        assert_eq!(change(mutate,if lease{other}else{"released"}),1); assert!(f.prepare().is_err());
        assert_eq!(change(restore,if lease{run.run_token.nonce()}else{"live"}),1);
    }
    drop(controller); drop(run); f.stop(0).await;
}).await; }
#[tokio::test]
async fn session_alias_account_controller_wait_rechecks_original_blob() { Box::pin(async {
    let f=Fixture::new(true).await; let slot=f.manager.slot(&f.line).unwrap(); let run=lock(&slot.run).clone().unwrap();
    let ctrl=run.controller.lock().await; let p=f.prepare().unwrap(); let mut op=Box::pin(f.manager.finish_session_alias_read(p));
    std::future::poll_fn(|cx|{assert!(op.as_mut().poll(cx).is_pending());std::task::Poll::Ready(())}).await;
    f.alter_blob(false); drop(ctrl); assert_eq!(bounded(op).await,Err("app_account_session_alias_scope_invalid")); f.alter_blob(true); drop(run); f.stop(0).await;
}).await; }
#[tokio::test]
async fn session_alias_account_controller_wait_does_not_renew_read_deadline() { Box::pin(async {
    let f=Fixture::new(true).await; let slot=f.manager.slot(&f.line).unwrap(); let run=lock(&slot.run).clone().unwrap();
    let ctrl=run.controller.lock().await; let started=Instant::now(); let p=f.prepare().unwrap();
    assert_eq!(bounded(f.manager.finish_session_alias_read(p)).await,Err("app_account_session_alias_timeout"));
    assert!(started.elapsed()>=Duration::from_millis(2000)); drop(ctrl); drop(run); f.stop(0).await;
}).await; }
#[tokio::test]
async fn session_alias_account_actor_rechecks_configuration_before_batch_encoding() { Box::pin(async {
    let f=Fixture::new(true).await; let p=f.prepare().unwrap(); let hold=p.hold_actor(ClientReadTestPoint::Admission);
    let mut op=Box::pin(f.manager.finish_session_alias_read(p)); tokio::select!{r=&mut op=>panic!("before admission {r:?}"),_=bounded(hold.entered())=>{}}
    f.alter_blob(false); hold.release(); assert_eq!(bounded(op).await,Err("app_account_session_alias_scope_invalid")); f.alter_blob(true); f.stop(0).await;
}).await; }
#[tokio::test]
async fn session_alias_account_changed_blob_after_submission_cannot_publish_late_rows() { Box::pin(async {
    let f=Fixture::new(true).await; let p=f.prepare().unwrap(); let(seen,go)=f.plan(Rows::Two).await;
    let mut op=Box::pin(f.manager.finish_session_alias_read(p)); tokio::select!{r=&mut op=>panic!("before held reply {r:?}"),r=bounded(seen)=>r.unwrap()}
    f.alter_blob(false); go.send(()).unwrap(); assert_eq!(bounded(op).await,Err("app_account_session_alias_scope_invalid"));
    f.alter_blob(true); assert_eq!(f.read(Rows::Empty).await,Ok(0)); f.stop(2).await;
}).await; }
#[tokio::test]
async fn session_alias_account_cancelled_tcp_prefix_keeps_original_frame_and_join() { Box::pin(async {
    let f=Fixture::new(true).await; let p=f.prepare().unwrap(); let hold=p.hold_actor(ClientReadTestPoint::Prefix(1)); let(seen,go)=f.plan(Rows::Two).await;
    let mut op=Box::pin(f.manager.finish_session_alias_read(p)); tokio::select!{r=&mut op=>panic!("before actual prefix {r:?}"),_=bounded(hold.paused())=>{}}
    assert_eq!(hold.accepted.load(Ordering::SeqCst),1); drop(op); hold.release(); bounded(seen).await.unwrap(); go.send(()).unwrap();
    bounded(f.manager.im_send_actor_barrier_for_test(&f.line,1)).await.unwrap(); f.stop(1).await; assert!(hold.dropped.load(Ordering::SeqCst));
}).await; }
#[tokio::test]
async fn session_alias_account_retired_parent_cannot_finish_a_prepared_read() { Box::pin(async {
    let f=Fixture::new(true).await; let p=f.prepare().unwrap(); f.manager.relation_retire_parent_for_test(&f.line).unwrap();
    assert_eq!(bounded(f.manager.finish_session_alias_read(p)).await,Err("app_account_session_alias_scope_invalid")); f.stop(0).await;
}).await; }
