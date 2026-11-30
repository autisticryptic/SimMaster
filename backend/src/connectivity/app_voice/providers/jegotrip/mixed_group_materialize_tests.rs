//! Own complete Common observations and materialized member DATA; the peer
//! never accepts CREATE, getPropsPrefixs, a new login or a third connection.
use super::*;
use n::{account_runtime::mixed_group::MaterializedMixedGroup,group_owner_only_test_support::UID,rpc_stream::RpcProperty};
const WRAPPED_SELF:&[u8]=b"[uid:711111111_822222222]";

fn named<'a>(label:&'a [u8],first:&'a [u8],flags:u32)->Relation<'a>{
    Relation{label,first,flags,second:b"retained-second",properties:vec![RpcProperty{key:b"tag",value:first}]}
}
async fn evidence_for(m:&Multi,members:&[Relation<'_>],alias:Mode,method:Mode)->Result<MixedGroupEvidence,&'static str>{
    let p=m.f.manager.prepare_mixed_group(&m.f.line,1,input(members,NONCE,"team"),true,true)?;
    let (first,go_first)=m.plan(alias).await;let (second,go_second)=m.plan(method).await;
    let mut work=Box::pin(m.f.manager.finish_mixed_group(p));
    tokio::select!{got=&mut work=>panic!("before complete aliases {got:?}"),r=bounded(first)=>r.unwrap()}
    go_first.send(()).unwrap();
    tokio::select!{got=&mut work=>panic!("before complete AID read {got:?}"),r=bounded(second)=>r.unwrap()}
    go_second.send(()).unwrap();bounded(work).await
}
async fn materialize(m:&Multi,rows:&[Relation<'_>],alias:Mode,method:Mode)->Result<MaterializedMixedGroup,&'static str>{
    let e=evidence_for(m,rows,alias,method).await?;
    bounded(m.f.manager.materialize_mixed_group(e)).await
}
fn check_preparation_only(m:&Multi,state:&str,count:i64){
    let intents=m.f.manager.relation_intent_history(&m.f.line,128).unwrap();
    assert_eq!(intents.len(),1);assert_eq!(intents[0].state,state);assert_eq!(intents[0].write_id,None);
    assert!(m.f.manager.relation_write_history(&m.f.line,128).unwrap().is_empty());
    let stored=m.f.temp.database.with_conn(|c|c.query_row(
        "SELECT initial_members FROM app_voice_group_creations WHERE line_id=?1 AND write_id IS NULL AND group_id IS NULL AND reply_hash IS NULL",
        [&m.f.line],|r|r.get::<_,i64>(0)).map_err(|_|"unbound descriptor")).unwrap();
    assert_eq!(stored,count,"initial body is not replaced with the materialized count");
}
fn check_record(x:Relation<'_>,expected_first:&[u8],flags:u32){
    assert_eq!(x.first,expected_first);assert_eq!(x.flags,flags);assert_eq!(x.second,b"retained-second");
    assert_eq!(x.properties,[RpcProperty{key:b"tag",value:expected_first}]);
}

#[tokio::test]
async fn mixed_materialization_inserts_real_owner_and_keeps_both_existing_destinations(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;
    let rows=[named(INPUTS[0],b"not-the-owner-first",10),named(WRAPPED_SELF,b"wrapped-original",11),
        named(b"008_1",b"existing-destination",12),named(INPUTS[1],b"must-not-win",13)];
    let material=materialize(&m,&rows,Mode::AliasEmpty,Mode::OwnerMap).await.unwrap();
    assert_eq!(material.fixture_inserted_owner(&m.f.manager),Some(true));
    let owner=material.fixture_member(&m.f.manager,UID).unwrap();
    assert_eq!((owner.first,owner.flags,owner.second),(b"fixture-account".as_slice(),0,b"".as_slice()));
    assert!(owner.properties.is_empty());
    check_record(material.fixture_member(&m.f.manager,WRAPPED_SELF).unwrap(),b"wrapped-original",11);
    check_record(material.fixture_member(&m.f.manager,b"008_1").unwrap(),b"existing-destination",12);
    for a in INPUTS{assert!(material.fixture_member(&m.f.manager,a).is_none());}
    assert!(!format!("{material:?}").contains("fixture-account"));
    check_preparation_only(&m,"preparing",4);drop(material);check_preparation_only(&m,"not_sent",4);m.stop(2).await;
}).await;}
#[tokio::test]
async fn mixed_materialization_exact_current_uid_preserves_an_explicit_record(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;
    let rows=[named(UID,b"existing-current-record",2),named(INPUTS[0],b"alias-source",12),row(INPUTS[1])];
    let material=materialize(&m,&rows,Mode::AliasEmpty,Mode::OwnerMap).await.unwrap();
    assert_eq!(material.fixture_inserted_owner(&m.f.manager),Some(false));
    check_record(material.fixture_member(&m.f.manager,UID).unwrap(),b"existing-current-record",2);
    assert!(material.fixture_member(&m.f.manager,INPUTS[0]).is_none());
    drop(material);not_written(&m,"not_sent");m.stop(2).await;
}).await;}
#[tokio::test]
async fn mixed_materialization_current_alias_pair_suppresses_insertion_without_changing_role(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;
    let rows=[row(b"[uid:33_7]"),named(INPUTS[0],b"kept-alias-fields",11),row(INPUTS[1])];
    let material=materialize(&m,&rows,Mode::CurrentAlice,Mode::OwnerMap).await.unwrap();
    // Presence is by kind/value, including the supported false preemptible bit.
    assert_eq!(material.fixture_inserted_owner(&m.f.manager),Some(false));
    check_record(material.fixture_member(&m.f.manager,UID).unwrap(),b"kept-alias-fields",11);
    assert!(material.fixture_member(&m.f.manager,b"[uid:33_7]").is_some());
    drop(material);not_written(&m,"not_sent");m.stop(2).await;
}).await;}
#[tokio::test]
async fn mixed_materialization_same_alias_value_in_a_different_kind_is_not_the_owner(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;
    let rows=members(b"[uid:33_7]");
    let material=materialize(&m,&rows,Mode::OtherAliasKind,Mode::Good).await.unwrap();
    assert_eq!(material.fixture_inserted_owner(&m.f.manager),Some(true));
    assert_eq!(material.fixture_member(&m.f.manager,b"008_1").unwrap().first,b"first");
    assert_eq!(material.fixture_member(&m.f.manager,UID).unwrap().first,b"fixture-account");
    drop(material);not_written(&m,"not_sent");m.stop(2).await;
}).await;}
#[tokio::test]
async fn mixed_materialization_does_not_reuse_an_evidence_pair_after_alias_supersession(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;let r=observe(&m,Mode::CurrentAlice,Mode::OwnerMap).await.unwrap();
    let p=m.f.manager.prepare_session_alias_read(&m.f.line,1,true).unwrap();let (seen,go)=m.plan(Mode::AliasEmpty).await;
    let mut read=Box::pin(m.f.manager.finish_session_alias_read(p));
    tokio::select!{got=&mut read=>panic!("before replacement alias {got:?}"),v=bounded(seen)=>v.unwrap()}
    go.send(()).unwrap();assert_eq!(bounded(read).await,Ok(0));
    assert!(bounded(m.f.manager.materialize_mixed_group(r)).await.is_err());
    not_written(&m,"not_sent");m.stop(3).await;
}).await;}
#[tokio::test]
async fn mixed_materialization_configuration_aba_cannot_restore_retired_material(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;let rows=members(b"33_7");
    let material=materialize(&m,&rows,Mode::AliasEmpty,Mode::Good).await.unwrap();
    assert!(material.require_current(&m.f.manager).is_ok());m.f.alter_blob(false);
    assert!(material.require_current(&m.f.manager).is_err());m.f.alter_blob(true);
    assert!(material.require_current(&m.f.manager).is_err());
    assert!(material.fixture_member(&m.f.manager,UID).is_none());
    not_written(&m,"not_sent");drop(material);m.stop(2).await;
}).await;}
#[tokio::test]
async fn mixed_materialization_late_unknown_prevents_material_without_clearing_it(){Box::pin(async{
    let m=Multi::open_profile(true,true,true).await;let r=observe(&m,Mode::AliasEmpty,Mode::Good).await.unwrap();
    assert_eq!(m.f.temp.database.with_conn(|c|c.execute(
        "INSERT INTO app_voice_relation_writes(line_id,revision,user_nonce,intent_hash,identity_key,run_nonce,scope_epoch,target_kind,additions,updates,removals,state,updated_at) VALUES(?1,1,?2,zeroblob(32),zeroblob(32),'other','other','buddy',1,0,0,0,'2026-01-01T00:00:00Z')",rusqlite::params![m.f.line,OTHER]).map_err(|_|"fixture")).unwrap(),1);
    assert_eq!(bounded(m.f.manager.materialize_mixed_group(r)).await.unwrap_err(),"app_account_relation_uncertain");
    let intents=m.f.manager.relation_intent_history(&m.f.line,128).unwrap();
    assert_eq!(intents[0].state,"not_sent");assert_eq!(intents[0].write_id,None);
    let writes=m.f.manager.relation_write_history(&m.f.line,128).unwrap();assert_eq!(writes.len(),1);assert_eq!(writes[0].state,"uncertain");m.stop(2).await;
}).await;}
#[tokio::test]
async fn mixed_materialization_checks_final_count_without_turning_collision_into_overwrite(){Box::pin(async{
    for collision in [true,false]{
        let m=Multi::open_profile(true,true,true).await;
        let labels=(1000..1125).map(|n|format!("{n}_1")).collect::<Vec<_>>();
        let mut rows=labels.iter().map(|label|row(label.as_bytes())).collect::<Vec<_>>();
        rows.push(named(if collision{b"008_1"}else{b"9999_1"},b"full-map-record",2));rows.extend([row(INPUTS[0]),row(INPUTS[1])]);
        assert_eq!(rows.len(),128);
        let result=materialize(&m,&rows,Mode::AliasEmpty,Mode::Good).await;
        if collision{
            let material=result.unwrap();
            check_record(material.fixture_member(&m.f.manager,b"008_1").unwrap(),b"full-map-record",2);
            assert_eq!(material.fixture_inserted_owner(&m.f.manager),Some(true));check_preparation_only(&m,"preparing",128);
        }else{assert_eq!(result.unwrap_err(),"app_account_relation_capacity");}
        check_preparation_only(&m,"not_sent",128);m.stop(2).await;
    }
}).await;}
