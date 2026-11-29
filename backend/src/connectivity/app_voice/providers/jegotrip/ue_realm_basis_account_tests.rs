//! Actions-only actual two TCP/TLS/Common connections and original AccountManager.
//! The private property response can retire aliases, never create a new realm.
use super::*;
fn unknown(f:&Fixture){
    f.temp.database.with_conn(|c|c.execute("INSERT INTO app_voice_relation_writes(line_id,revision,user_nonce,intent_hash,identity_key,run_nonce,scope_epoch,target_kind,additions,updates,removals,state,updated_at) VALUES(?1,1,?2,zeroblob(32),zeroblob(32),'original','original','buddy',1,0,0,0,'2026-01-01T00:00:00Z')",rusqlite::params![f.line,"e".repeat(32)]).map_err(|_|"fixture")).unwrap();
}
fn no_write(f:&Fixture){assert_eq!(f.manager.relation_write_history(&f.line,128).unwrap()[0].state,"uncertain");assert!(f.manager.relation_intent_history(&f.line,128).unwrap().is_empty());assert!(f.temp.database.get_recent_app_events(Some(&f.line),128).unwrap().is_empty());}
#[tokio::test]
async fn ue_realm_basis_account_same_patch_keeps_read_but_changed_patch_never_reports_rows_or_clears_unknown(){Box::pin(async{
    let f=Fixture::new(true).await;unknown(&f);assert_eq!(f.read(Rows::BasisSame).await,Ok(2));
    assert_eq!(f.read(Rows::BasisChanged).await,Err("app_account_session_alias_scope_invalid"));assert!(f.scope.is_open());
    for _ in 0..2{let p=f.prepare().unwrap();assert_eq!(bounded(f.manager.finish_session_alias_read(p)).await,Err("app_account_session_alias_scope_invalid"));}
    no_write(&f);f.stop(2).await;
}).await;}
#[tokio::test]
async fn ue_realm_basis_account_empty_patch_is_invalidation_not_successful_empty_alias_table(){Box::pin(async{
    let f=Fixture::new(true).await;assert_eq!(f.read(Rows::BasisEmpty).await,Err("app_account_session_alias_scope_invalid"));assert!(f.scope.is_open());f.stop(1).await;
}).await;}
#[tokio::test]
async fn ue_realm_basis_account_controller_wait_cannot_submit_on_context_retired_by_original_reply(){Box::pin(async{
    let f=Fixture::new(true).await;unknown(&f);let p=f.prepare().unwrap();let(seen,go)=f.plan(Rows::BasisChanged).await;let mut first=Box::pin(f.manager.finish_session_alias_read(p));
    tokio::select!{r=&mut first=>panic!("before original reply {r:?}"),r=bounded(seen)=>r.unwrap()}
    let slot=f.manager.slot(&f.line).unwrap();let run=lock(&slot.run).clone().unwrap();let controller=run.controller.lock().await;
    let p=f.prepare().unwrap();let mut queued=Box::pin(f.manager.finish_session_alias_read(p));std::future::poll_fn(|cx|{assert!(queued.as_mut().poll(cx).is_pending());std::task::Poll::Ready(())}).await;
    go.send(()).unwrap();assert_eq!(bounded(first).await,Err("app_account_session_alias_scope_invalid"));drop(controller);
    assert_eq!(bounded(queued).await,Err("app_account_session_alias_scope_invalid"));drop(run);no_write(&f);f.stop(1).await;
}).await;}
#[tokio::test]
async fn ue_realm_basis_account_exact_alias_one_byte_prefix_finishes_original_frame_then_retires_without_retry(){Box::pin(async{
    let f=Fixture::new(true).await;let p=f.prepare().unwrap();let hold=p.hold_actor(ClientReadTestPoint::Prefix(1));let(seen,go)=f.plan(Rows::BasisChanged).await;
    let mut op=Box::pin(f.manager.finish_session_alias_read(p));tokio::select!{r=&mut op=>panic!("before actual prefix {r:?}"),_=bounded(hold.paused())=>{}}
    assert_eq!(hold.accepted.load(Ordering::SeqCst),1);assert!(f.scope.native_rpc_resources().1>0);hold.release();
    tokio::select!{r=&mut op=>panic!("before original reply {r:?}"),r=bounded(seen)=>r.unwrap()}
    go.send(()).unwrap();assert_eq!(bounded(op).await,Err("app_account_session_alias_scope_invalid"));assert!(hold.accepted.load(Ordering::SeqCst)>1);assert!(f.scope.is_open());f.stop(1).await;assert!(hold.dropped.load(Ordering::SeqCst));
}).await;}
#[tokio::test]
async fn ue_realm_basis_account_matched_login_change_blocks_first_read_without_redial_or_write(){Box::pin(async{
    let cert=Certificates::generate("IP:127.0.0.1");let listener=TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,0)).await.unwrap();let temp=TempDatabase::new();let manager=AccountManager::new(temp.database.clone());
    let cfg=serde_json::from_value(profile(&cert.root,listener.local_addr().unwrap().port(),true)).unwrap();let line=manager.create(cfg,100).await.unwrap().account.line_id;let(steps,rx)=mpsc::channel(2);
    let peer=tokio::spawn(Box::pin(bounded(local_peer::serve_basis(listener,cert.server_config(&TLS13),rx,Some(b"changed.invalid")))));
    bounded(manager.start(&line,1,100)).await.unwrap();phase(&manager,&line,"hosted").await;let slot=manager.slot(&line).unwrap();let run=lock(&slot.run).clone().unwrap();let owner=run.controller.lock().await.resource_owner().unwrap();let scope=run.backend.original_scope(&owner).unwrap();drop(run);
    let f=Fixture{temp,manager,line,scope,steps,peer};unknown(&f);let p=f.prepare().unwrap();assert_eq!(bounded(f.manager.finish_session_alias_read(p)).await,Err("app_account_session_alias_scope_invalid"));no_write(&f);f.stop(0).await;
}).await;}
