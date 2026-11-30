//! Real original Common/TLS/Router + AccountManager and SQLite. Actions only;
//! the peer permits alias and AID READs but never a CREATE or property read.
#[path="mixed_group_materialize_tests.rs"]mod materialization;
#[path="mixed_group_write_account_tests.rs"]mod write;
use super::*;
use n::{account_runtime::mixed_group::{MixedGroupEvidence,PreparedMixedGroup},
    group_create::{CreateInput,MixedGroupInput},group_directory_data::Relation};
const NONCE:&str="11112222333344445555666677778888";
const OTHER:&str="88998899889988998899889988998899";

fn row(label:&[u8])->Relation<'_>{Relation{label,flags:0,first:b"first",second:b"",properties:vec![]}}
fn members(uid:&[u8])->[Relation<'_>;3]{[row(uid),row(INPUTS[0]),row(INPUTS[1])]}
fn input<'a>(members:&'a [Relation<'a>],nonce:&'a str,name:&'a str)->MixedGroupInput<'a>{
    MixedGroupInput{name,kind:0,members,properties:&[],nonce,read_properties:true}
}
fn prepare(m:&Multi,nonce:&str)->Result<PreparedMixedGroup,&'static str>{
    let rows=members(b"[uid:33_7]");m.f.manager.prepare_mixed_group(&m.f.line,1,input(&rows,nonce,"team"),true,true)
}
fn not_written(m:&Multi,state:&str){
    let intents=m.f.manager.relation_intent_history(&m.f.line,128).unwrap();
    assert_eq!(intents.len(),1);assert_eq!(intents[0].state,state);assert_eq!(intents[0].write_id,None);
    assert_eq!(intents[0].target_kind,"group");
    assert!(m.f.manager.relation_write_history(&m.f.line,128).unwrap().is_empty());
    let uncommitted=m.f.temp.database.with_conn(|c|c.query_row(
        "SELECT count(*) FROM app_voice_group_creations WHERE line_id=?1 AND write_id IS NULL AND group_id IS NULL AND reply_hash IS NULL AND initial_members=3",
        [&m.f.line],|r|r.get::<_,i64>(0)).map_err(|_|"draft descriptor" )).unwrap();
    assert_eq!(uncommitted,1);
}
async fn observe(m:&Multi,alias:Mode,batch:Mode)->Result<MixedGroupEvidence,&'static str>{
    let draft=prepare(m,NONCE)?;let (first,go_first)=m.plan(alias).await;let (second,go_second)=m.plan(batch).await;
    let mut op=Box::pin(m.f.manager.finish_mixed_group(draft));
    tokio::select!{got=&mut op=>panic!("before original aliases {got:?}"),v=bounded(first)=>v.unwrap()}
    go_first.send(()).unwrap();
    tokio::select!{got=&mut op=>panic!("before original batch {got:?}"),v=bounded(second)=>v.unwrap()}
    go_second.send(()).unwrap();bounded(op).await
}

#[test]
fn mixed_create_draft_fingerprints_original_spelling_without_ever_encoding_create(){
    let scope=RpcConnectionScope::fresh();
    let original=members(b"[uid:33_7]");let other=members(b"33_7");
    let reversed=[row(INPUTS[1]),row(INPUTS[0]),row(b"[uid:33_7]")];
    let a=CreateInput::capture_preparation(&scope,input(&original,NONCE,"team")).unwrap();
    let b=CreateInput::capture_preparation(&scope,input(&other,NONCE,"team")).unwrap();
    let c=CreateInput::capture_preparation(&scope,input(&reversed,NONCE,"team")).unwrap();
    assert_eq!(a.fingerprint(),c.fingerprint());assert_ne!(a.fingerprint(),b.fingerprint());assert!(a.preparation_only());
    assert!(a.measured_arguments(b"33_7").is_err());assert!(a.arguments(b"33_7").is_err());
    for rows in [[row(b"33_7"),row(b"1_1")],[row(INPUTS[0]),row(INPUTS[0])],[row(INPUTS[0]),row(b"bad")]]{
        assert!(CreateInput::capture_preparation(&scope,input(&rows,NONCE,"team")).is_err());
    }
    assert!(scope.native_rpc_resources().1>0);drop((a,b,c));assert_eq!(scope.native_rpc_resources(),(0,0));
}
#[tokio::test]
async fn mixed_create_binds_one_preawait_intent_to_two_complete_original_reads(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;let p=prepare(&m,NONCE).unwrap();not_written(&m,"preparing");
    assert_eq!(prepare(&m,NONCE).unwrap_err(),"app_account_relation_preparing");
    let changed=members(b"33_7");
    assert_eq!(m.f.manager.prepare_mixed_group(&m.f.line,1,input(&changed,NONCE,"team"),true,true).unwrap_err(),"app_account_relation_nonce_conflict");
    let uid=n::group_owner_only_test_support::UID;
    assert_eq!(m.f.manager.prepare_group_create(&m.f.line,1,"explicit",0,uid,&[row(uid)],&[],OTHER,true,true,false).unwrap_err(),"app_account_relation_preparing");
    let (alias,go_alias)=m.plan(Mode::Aliases).await;let (batch,go_batch)=m.plan(Mode::Good).await;
    let mut work=Box::pin(m.f.manager.finish_mixed_group(p));
    tokio::select!{got=&mut work=>panic!("before alias {got:?}"),v=bounded(alias)=>v.unwrap()}
    not_written(&m,"preparing");go_alias.send(()).unwrap();
    tokio::select!{got=&mut work=>panic!("before complete map {got:?}"),v=bounded(batch)=>v.unwrap()}
    not_written(&m,"preparing");go_batch.send(()).unwrap();
    let evidence=bounded(work).await.unwrap();
    assert_eq!(evidence.fixture_sample(&m.f.manager,0),Some((1,2,b"7_9".as_slice())));
    assert_eq!(evidence.fixture_sample(&m.f.manager,1),Some((1,2,b"008_1".as_slice())));
    not_written(&m,"preparing");assert_eq!(prepare(&m,OTHER).unwrap_err(),"app_account_relation_preparing");
    drop(evidence);not_written(&m,"not_sent");
    assert_eq!(prepare(&m,NONCE).unwrap_err(),"app_account_relation_nonce_retired");m.stop(2).await;
}).await;}
#[tokio::test]
async fn mixed_create_missing_optin_reference_or_consent_has_no_intent_or_read(){Box::pin(async{
    for (alias,reference,creation) in [(false,true,true),(true,false,true),(true,true,false)]{
        let m=Multi::open_profile(alias,reference,creation).await;let rows=members(b"33_7");
        for (prepare_consent,read_consent) in [(true,false),(false,true)]{
            assert_eq!(m.f.manager.prepare_mixed_group(&m.f.line,1,input(&rows,NONCE,"team"),prepare_consent,read_consent).unwrap_err(),"app_account_group_mixed_consent_required");
        }
        assert!(prepare(&m,NONCE).is_err());
        if creation{assert!(m.f.manager.relation_intent_history(&m.f.line,128).unwrap().is_empty());}
        m.stop(0).await;
    }
}).await;}
#[tokio::test]
async fn mixed_create_does_not_take_shared_slot_or_read_while_unknown_write_exists(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;
    assert_eq!(m.f.temp.database.with_conn(|c|c.execute(
        "INSERT INTO app_voice_relation_writes(line_id,revision,user_nonce,intent_hash,identity_key,run_nonce,scope_epoch,target_kind,additions,updates,removals,state,updated_at) VALUES(?1,1,?2,zeroblob(32),zeroblob(32),'original','original','buddy',1,0,0,0,'2026-01-01T00:00:00Z')",rusqlite::params![m.f.line,OTHER]).map_err(|_|"fixture")).unwrap(),1);
    assert_eq!(prepare(&m,NONCE).unwrap_err(),"app_account_relation_uncertain");
    assert!(m.f.manager.relation_intent_history(&m.f.line,128).unwrap().is_empty());
    assert_eq!(m.f.manager.relation_write_history(&m.f.line,128).unwrap()[0].state,"uncertain");m.stop(0).await;
}).await;}
#[tokio::test]
async fn mixed_create_rejected_alias_does_not_start_the_batch(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;let p=prepare(&m,NONCE).unwrap();
    let (seen,go)=m.plan(Mode::AliasRejected).await;let mut work=Box::pin(m.f.manager.finish_mixed_group(p));
    tokio::select!{got=&mut work=>panic!("before alias {got:?}"),v=bounded(seen)=>v.unwrap()}
    go.send(()).unwrap();assert!(bounded(work).await.is_err());not_written(&m,"not_sent");m.stop(1).await;
}).await;}
#[tokio::test]
async fn mixed_create_partial_batch_does_not_return_preparation_evidence(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;assert!(observe(&m,Mode::Aliases,Mode::Missing).await.is_err());
    not_written(&m,"not_sent");assert!(m.f.scope.is_open());m.stop(2).await;
}).await;}
#[tokio::test]
async fn mixed_create_controller_wait_rechecks_scope_blob_and_original_intent(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;let slot=m.f.manager.slot(&m.f.line).unwrap();let run=lock(&slot.run).clone().unwrap();
    let controller=run.controller.lock().await;let p=prepare(&m,NONCE).unwrap();let mut work=Box::pin(m.f.manager.finish_mixed_group(p));
    std::future::poll_fn(|cx|{assert!(work.as_mut().poll(cx).is_pending());std::task::Poll::Ready(())}).await;
    m.f.alter_blob(false);drop(controller);assert!(bounded(work).await.is_err());
    m.f.alter_blob(true);not_written(&m,"not_sent");drop(run);m.stop(0).await;
}).await;}
#[tokio::test]
async fn mixed_create_superseded_alias_never_rebrands_old_complete_map(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;let evidence=observe(&m,Mode::Aliases,Mode::Good).await.unwrap();
    let draft=m.f.manager.prepare_session_alias_read(&m.f.line,1,true).unwrap();let(seen,go)=m.plan(Mode::AliasEmpty).await;
    let mut read=Box::pin(m.f.manager.finish_session_alias_read(draft));
    tokio::select!{got=&mut read=>panic!("before newer alias {got:?}"),v=bounded(seen)=>v.unwrap()}
    go.send(()).unwrap();assert_eq!(bounded(read).await,Ok(0));
    assert!(evidence.require_current(&m.f.manager).is_err());assert!(evidence.fixture_sample(&m.f.manager,0).is_none());
    not_written(&m,"not_sent");drop(evidence);m.stop(3).await;
}).await;}
#[tokio::test]
async fn mixed_create_foreign_manager_retires_before_any_wire_and_releases_slot(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;let p=prepare(&m,NONCE).unwrap();
    let other=AccountManager::new(m.f.temp.database.clone());assert!(other.finish_mixed_group(p).await.is_err());
    not_written(&m,"not_sent");let p=prepare(&m,OTHER).unwrap();drop(p);
    assert_eq!(m.f.manager.relation_intent_history(&m.f.line,128).unwrap().iter().map(|r|r.state).collect::<Vec<_>>(),vec!["not_sent","not_sent"]);
    assert!(m.f.manager.relation_write_history(&m.f.line,128).unwrap().is_empty());m.stop(0).await;
}).await;}
#[tokio::test]
async fn mixed_create_caller_cancellation_preserves_the_original_channel_and_suppresses_batch(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;let p=prepare(&m,NONCE).unwrap();
    let(seen,release)=m.plan(Mode::AliasEmpty).await;let mut work=Box::pin(m.f.manager.finish_mixed_group(p));
    tokio::select!{got=&mut work=>panic!("before alias {got:?}"),v=bounded(seen)=>v.unwrap()}
    drop(work);not_written(&m,"not_sent");release.send(()).unwrap();
    bounded(m.f.manager.im_send_actor_barrier_for_test(&m.f.line,1)).await.unwrap();assert!(m.f.scope.is_open());m.stop(1).await;
}).await;}
