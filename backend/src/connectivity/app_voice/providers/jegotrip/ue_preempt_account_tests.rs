//! Real original account, SQL and physical Router/Common lifecycle. Actions only.
use super::*;
#[path="ue_preempt_account_peer.rs"]
mod peer;
use peer::{Mode,Signals};
#[test]
fn ue_preempt_profile_requires_separate_opt_in_and_preserves_legacy_private_bytes(){
    let cert=Certificates::generate("IP:127.0.0.1");let v=profile(&cert.root,1,true);let old:AccountConfig=serde_json::from_value(v.clone()).unwrap();let raw=old.encode_private().unwrap();assert!(!String::from_utf8_lossy(&raw).contains("session_alias_preempt"));
    let mut on=v.clone();on["profile"]["session_alias_preempt"]=serde_json::json!({"current_session":true});let cfg:AccountConfig=serde_json::from_value(on.clone()).unwrap();assert!(cfg.runtime_profile().is_ok());let bytes=cfg.encode_private().unwrap();assert_eq!(AccountConfig::decode_private(&bytes).unwrap().encode_private().unwrap(),bytes);
    for mode in 0..4{let mut bad=on.clone();match mode{0=>bad["profile"]["session_alias_preempt"]["current_session"]=false.into(),1=>bad["profile"]["session_alias_read"]=serde_json::Value::Null,2=>bad["profile"]["native_receivers"]=serde_json::Value::Null,_=>bad["profile"]["session_alias_preempt"]["token"]="fake".into()};assert!(serde_json::from_value::<AccountConfig>(bad).and_then(|c|c.runtime_profile().map_err(serde::de::Error::custom)).is_err());}
}
async fn run(mode:Mode){
    let cert=Certificates::generate("IP:127.0.0.1");let listener=TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,0)).await.unwrap();let t=TempDatabase::new();let m=AccountManager::new(t.database.clone());let mut cfg=profile(&cert.root,listener.local_addr().unwrap().port(),true);if mode!=Mode::Off{cfg["profile"]["session_alias_preempt"]=serde_json::json!({"current_session":true});}let line=m.create(serde_json::from_value(cfg).unwrap(),100).await.unwrap().account.line_id;
    let(seen,mut arrived)=oneshot::channel();let(go,release)=oneshot::channel();let(acknowledged,ack)=oneshot::channel();let task=tokio::spawn(Box::pin(bounded(peer::serve(listener,cert.server_config(&TLS13),mode,Signals{seen,release,acknowledged}))));
    bounded(m.start(&line,1,100)).await.unwrap();phase(&m,&line,"hosted").await;let slot=m.slot(&line).unwrap();let run=lock(&slot.run).clone().unwrap();let owner=run.controller.lock().await.resource_owner().unwrap();let scope=run.backend.original_scope(&owner).unwrap();drop(run);
    t.database.with_conn(|c|c.execute("INSERT INTO app_voice_relation_writes(line_id,revision,user_nonce,intent_hash,identity_key,run_nonce,scope_epoch,target_kind,additions,updates,removals,state,updated_at) VALUES(?1,1,?2,zeroblob(32),zeroblob(32),'original','original','buddy',1,0,0,0,'2026-01-01T00:00:00Z')",rusqlite::params![line,"d".repeat(32)]).map_err(|_|"fixture")).unwrap();
    if matches!(mode,Mode::WrongToken|Mode::CorruptTail) { bounded(m.test_user_entry_fixture_barrier(&line,None)).await.unwrap(); }
    let p=m.prepare_session_alias_read(&line,1,true).unwrap();let mut reading=Box::pin(m.finish_session_alias_read(p));tokio::select!{r=&mut reading=>panic!("before original held response {r:?}"),r=&mut arrived=>r.unwrap()};go.send(()).unwrap();let result=bounded(reading).await;
    if matches!(mode,Mode::Off|Mode::Empty){assert_eq!(result,Ok(1));}else{assert!(result.is_err(),"preempt and coalesced full read must never both succeed");}
    let fatal=matches!(mode,Mode::WrongToken|Mode::CorruptTail);
    if fatal{phase(&m,&line,"disconnected").await;}else{
        bounded(ack).await.unwrap();assert!(scope.is_open());assert_eq!(m.get(&line,100).await.unwrap().phase,"hosted");
        // Observe the exact original ACK by the next manual read, not a sleep.
        let p=m.prepare_session_alias_read(&line,1,true).unwrap();assert_eq!(bounded(m.finish_session_alias_read(p)).await,Ok(0));
    }
    assert_eq!(m.relation_write_history(&line,128).unwrap()[0].state,"uncertain");assert!(m.relation_intent_history(&line,128).unwrap().is_empty());assert!(t.database.get_recent_app_events(Some(&line),128).unwrap().is_empty());
    assert!(!bounded(m.stop(&line,1,100)).await.unwrap().io_cleanup_required);assert_eq!(bounded(task).await.unwrap(),if fatal{1}else{2});assert!(!scope.is_open());assert_eq!(scope.native_rpc_resources(),(0,0));assert!(!t.database.with_conn(|c|n::account_runs::ownership_pending(c,&line)).unwrap());
}
#[tokio::test]async fn ue_preempt_account_physical_direct_before_reply_invalidates_without_write_or_redial(){Box::pin(run(Mode::DirectFirst)).await;}
#[tokio::test]async fn ue_preempt_account_physical_direct_after_reply_in_same_group_discards_count(){Box::pin(run(Mode::DirectLast)).await;}
#[tokio::test]async fn ue_preempt_account_physical_batch_ack_then_fresh_manual_read_keeps_original_joins(){Box::pin(run(Mode::Batch)).await;}
#[tokio::test]async fn ue_preempt_account_no_opt_in_preserves_negative_ack_and_current_read(){Box::pin(run(Mode::Off)).await;}
#[tokio::test]async fn ue_preempt_account_empty_properties_select_receiver_but_do_not_delete_or_cancel(){Box::pin(run(Mode::Empty)).await;}
#[tokio::test]async fn ue_preempt_account_wrong_token_closes_before_any_positive_ack_or_alias_count(){Box::pin(run(Mode::WrongToken)).await;}
#[tokio::test]async fn ue_preempt_account_bad_later_argument_never_discloses_coalesced_alias_count(){Box::pin(run(Mode::CorruptTail)).await;}
