//! Original loopback Common WRITE and optional independent READ, Actions only.
use super::*;
use peer::WriteFlow;

async fn material(m:&Multi)->n::account_runtime::mixed_group::MaterializedMixedGroup{
    let e=observe(m,Mode::AliasEmpty,Mode::Good).await.unwrap();
    bounded(m.f.manager.materialize_mixed_group(e)).await.unwrap()
}
fn journal(m:&Multi)->(i64,Option<i32>,bool,bool){
    m.f.temp.database.with_conn(|c|c.query_row(
        "SELECT w.state,w.request_id,w.arguments_hash IS NOT NULL,d.group_id IS NOT NULL FROM app_voice_relation_writes w JOIN app_voice_group_creations d ON d.write_id=w.id",
        [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(|_|"mixed fixture journal")).unwrap()
}
fn event_count(m:&Multi)->usize{
    m.f.temp.database.get_recent_app_events(Some(&m.f.line),32).unwrap().iter()
        .filter(|e|e.event_type=="app_voice.group_created").count()
}
async fn pause_for_physical_fault(m:&Multi){
    let slot=m.f.manager.slot(&m.f.line).unwrap();let run=lock(&slot.run).clone().unwrap();
    let owner=run.controller.lock().await.resource_owner().unwrap();
    // Use the existing fixture-only admission fence, not a sleep or a budget
    // change. Work admitted earlier still goes through the original peer.
    bounded(run.backend.pause_create_fixture_polls(&owner,&m.f.scope)).await.unwrap();
}
async fn join_faulted(m:Multi,expected:(i64,Option<i32>,bool,bool)){
    assert!(!m.f.scope.is_open(),"already forced closed, not a graceful logout fixture");
    let slot=m.f.manager.slot(&m.f.line).unwrap();let run=lock(&slot.run).clone().unwrap();
    match bounded(m.f.manager.stop(&m.f.line,1,100)).await{
        Ok(view)=>assert!(!view.io_cleanup_required),
        // The controller can observe a dead transport during its original
        // unregister instead of before stop. Both paths must actually join.
        Err("app_account_disconnected")=>{},
        Err(code)=>panic!("unexpected original fault cleanup result {code}"),
    }
    assert!(run.finalized.load(Ordering::SeqCst));assert!(run.controller.lock().await.resources_released());
    assert!(run.task.lock().await.is_none());assert!(run.cleanup_task.lock().await.is_none());
    assert_eq!(journal(&m),expected);assert_eq!(event_count(&m),0);
    let Multi{f,steps}=m;drop(steps);
    assert_eq!(bounded(f.peer).await.unwrap(),2);assert!(!f.scope.is_open());assert_eq!(f.scope.native_rpc_resources(),(0,0));
    assert!(!f.temp.database.with_conn(|c|n::account_runs::ownership_pending(c,&f.line)).unwrap());
}

#[test]
fn mixed_write_installation_is_independent_default_off_and_roundtrips_privately(){
    let cert=Certificates::generate("IP:127.0.0.1");
    let mut raw=profile(&cert.root,1,true);
    let old:AccountConfig=serde_json::from_value(raw.clone()).unwrap();
    assert!(!String::from_utf8_lossy(&old.encode_private().unwrap()).contains("group_mixed_write"));
    raw["profile"]["group_mixed_write"]=serde_json::json!({"write":true});
    assert!(serde_json::from_value::<AccountConfig>(raw.clone()).unwrap().runtime_profile().is_err(),"requires original create installation");
    raw["profile"]["group_creation"]=serde_json::json!({"create":true,"read_properties":true});
    let config=serde_json::from_value::<AccountConfig>(raw.clone()).unwrap();assert!(config.runtime_profile().is_ok());
    let bytes=config.encode_private().unwrap();assert_eq!(AccountConfig::decode_private(&bytes).unwrap().encode_private().unwrap(),bytes);
    let mut no_alias=raw.clone();no_alias["profile"].as_object_mut().unwrap().remove("session_alias_read");
    assert!(serde_json::from_value::<AccountConfig>(no_alias).unwrap().runtime_profile().is_err());
    raw["profile"]["group_mixed_write"]["write"]=false.into();assert!(serde_json::from_value::<AccountConfig>(raw).unwrap().runtime_profile().is_err());
}
#[tokio::test]
async fn mixed_write_data_cannot_supply_the_separate_installation_or_consent(){Box::pin(async{
    for (enabled,consent,reason) in [(false,true,"app_account_group_mixed_write_not_installed"),(true,false,"app_account_group_mixed_write_consent_required")]{
        let m=Multi::open_mixed(enabled,None).await;let draft=material(&m).await;
        assert_eq!(m.f.manager.approve_mixed_group(draft,consent,true).unwrap_err(),reason);
        not_written(&m,"not_sent");m.stop(2).await;
    }
}).await;}
async fn completed(flow:WriteFlow,read:bool,expected_write:&str,expected_read:&str,expected_props:Option<usize>){
    let m=Multi::open_mixed(true,Some(flow)).await;let draft=material(&m).await;not_written(&m,"preparing");
    let prepared=m.f.manager.approve_mixed_group(draft,true,read).unwrap();not_written(&m,"preparing");
    let view=bounded(m.f.manager.submit_mixed_group(prepared)).await.unwrap();
    assert_eq!(view.write.state,expected_write);assert_eq!(view.properties_read.state,expected_read);
    assert_eq!(view.properties_read.properties,expected_props);
    let j=journal(&m);assert_eq!(j.0,if expected_write=="confirmed"{1}else{2});assert!(j.1.unwrap()>0&&j.2);
    assert_eq!(j.3,expected_write=="confirmed");assert_eq!(event_count(&m),usize::from(expected_write=="confirmed"));
    let intents=m.f.manager.relation_intent_history(&m.f.line,128).unwrap();assert_eq!(intents.len(),1);
    assert_eq!(intents[0].write_id,Some(view.write.id));assert_eq!(intents[0].state,"bound");
    assert!(view.write.creation_receipt.is_none(),"no returned fresh property grant");
    assert!(m.f.manager.relation_write_history(&m.f.line,128).unwrap()[0].creation_receipt.is_none());
    assert!(prepare(&m,NONCE).is_err(),"history cannot start another mixed read or send with this nonce");
    assert!(m.f.scope.is_open());m.stop(2).await;
}
#[tokio::test]
async fn mixed_write_one_physical_create_then_same_commit_independent_property_read(){Box::pin(completed(WriteFlow::ConfirmedRead,true,"confirmed","observed",Some(1))).await;}
#[tokio::test]
async fn mixed_write_draft_read_preference_is_not_independent_postcommit_consent(){Box::pin(completed(WriteFlow::ConfirmedOnly,false,"confirmed","not_requested",None)).await;}
#[tokio::test]
async fn mixed_write_exact_rejection_never_authorizes_property_read_or_retry(){Box::pin(completed(WriteFlow::Rejected,true,"rejected","not_attempted",None)).await;}
#[tokio::test]
async fn mixed_write_rejected_property_read_does_not_undo_confirmed_create(){Box::pin(completed(WriteFlow::ReadRejected,true,"confirmed","rejected",Some(0))).await;}
#[tokio::test]
async fn mixed_write_final_router_boundary_vetoes_original_config_or_realm_before_first_poll(){Box::pin(async{
    for config in [true,false]{
        let m=Multi::open_mixed(true,Some(WriteFlow::Abort)).await;let realm=m.realm().await;let draft=material(&m).await;
        pause_for_physical_fault(&m).await;
        let mut approved=m.f.manager.approve_mixed_group(draft,true,true).unwrap();let gate=approved.hold_before_wire();
        let mut work=Box::pin(m.f.manager.submit_mixed_group(approved));
        tokio::select!{got=&mut work=>panic!("before retained Router poll {got:?}"),_=bounded(gate.entered())=>{}}
        let j=journal(&m);assert_eq!(j.0,0);assert!(j.1.unwrap()>0&&j.2&&!j.3,"already armed, but no lower send poll");
        if config{m.f.alter_blob(false);}else{realm.retire();}
        gate.release();assert!(bounded(work).await.is_err());
        if config{m.f.alter_blob(true);}drop(realm);bounded(m.f.scope.closed()).await;
        assert_eq!(journal(&m),(3,j.1,true,false));assert_eq!(event_count(&m),0);join_faulted(m,(3,j.1,true,false)).await;
    }
}).await;}
#[tokio::test]
async fn mixed_write_cancellation_after_one_actual_transport_byte_preserves_unknown_and_joins(){Box::pin(async{
    let m=Multi::open_mixed(true,Some(WriteFlow::Abort)).await;let draft=material(&m).await;
    pause_for_physical_fault(&m).await;
    let mut approved=m.f.manager.approve_mixed_group(draft,true,true).unwrap();let prefix=approved.hold_after_byte();
    let mut work=Box::pin(m.f.manager.submit_mixed_group(approved));
    tokio::select!{got=&mut work=>panic!("before first actual byte {got:?}"),_=bounded(prefix.paused())=>{}}
    assert_eq!(prefix.accepted.load(Ordering::SeqCst),1);assert!(prefix.scope().matches(&m.f.scope));
    let j=journal(&m);assert_eq!(j.0,0);assert!(j.1.unwrap()>0&&j.2&&!j.3);
    drop(work);bounded(m.f.scope.closed()).await;prefix.release();
    assert_eq!(journal(&m),j);assert_eq!(event_count(&m),0);join_faulted(m,j).await;
    assert!(prefix.dropped.load(Ordering::SeqCst));assert_eq!(prefix.accepted.load(Ordering::SeqCst),1);
}).await;}
#[tokio::test]
async fn admin_mixed_revocation_at_router_boundary_does_not_emit_create(){Box::pin(async{
    let m=Multi::open_mixed(true,Some(WriteFlow::Abort)).await;
    let admin=Arc::new(crate::api::auth::AdminSessionCheck::fixture(&m.f.temp.database));
    let entries=members(b"[uid:33_7]");
    let scratch=m.f.manager.reserve_admin_mixed_scratch(&m.f.line,1,256,&admin).unwrap();
    let request=m.f.manager.prepare_admin_mixed_group(&m.f.line,1,input(&entries,NONCE,"team"),true,true,true,admin.clone(),&scratch).unwrap();drop(scratch);
    let (alias_ready,alias_go)=m.plan(Mode::AliasEmpty).await;
    let (batch_ready,batch_go)=m.plan(Mode::Good).await;
    let mut preparing=Box::pin(m.f.manager.approve_admin_mixed_for_test(request));
    tokio::select!{r=&mut preparing=>panic!("before original alias {r:?}"),v=bounded(alias_ready)=>v.unwrap()};alias_go.send(()).unwrap();
    tokio::select!{r=&mut preparing=>panic!("before original batch {r:?}"),v=bounded(batch_ready)=>v.unwrap()};batch_go.send(()).unwrap();
    let mut approved=bounded(preparing).await.unwrap();pause_for_physical_fault(&m).await;
    let gate=approved.hold_before_wire();let mut work=Box::pin(m.f.manager.submit_mixed_group(approved));
    tokio::select!{r=&mut work=>panic!("before retained Router poll {r:?}"),_=bounded(gate.entered())=>{}}
    let j=journal(&m);assert_eq!(j.0,0);assert!(j.1.unwrap()>0&&j.2&&!j.3,"armed before the real poll");
    assert!(admin.current(&m.f.temp.database));
    m.f.temp.database.replace_admin_password_hash("rotated-before-wire").unwrap();assert!(!admin.current(&m.f.temp.database));
    gate.release();assert!(bounded(work).await.is_err());bounded(m.f.scope.closed()).await;
    assert_eq!(journal(&m),(3,j.1,true,false));
    let stored=m.f.manager.relation_write_history(&m.f.line,128).unwrap();assert_eq!(stored[0].management.as_ref().unwrap().operation,"create_mixed");
    drop(stored);join_faulted(m,(3,j.1,true,false)).await;
}).await;}
#[tokio::test]
async fn mixed_write_complete_request_with_lost_reply_stays_unknown_and_never_runs_after_read(){Box::pin(async{
    let m=Multi::open_mixed(true,Some(WriteFlow::LostReply)).await;let draft=material(&m).await;
    let approved=m.f.manager.approve_mixed_group(draft,true,true).unwrap();assert!(bounded(m.f.manager.submit_mixed_group(approved)).await.is_err());
    bounded(m.f.scope.closed()).await;let j=journal(&m);assert_eq!(j.0,0);assert!(j.1.unwrap()>0&&j.2&&!j.3);
    assert_eq!(event_count(&m),0);join_faulted(m,j).await;
}).await;}
