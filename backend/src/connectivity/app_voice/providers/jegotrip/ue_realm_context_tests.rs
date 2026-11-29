//! Original plan/ARC/scheduler tests; no native SDK execution or guessed profile input.
use super::*;
use n::{ue_realm::RealmContext, ue_alias_action::AliasAction};
fn candidate(f:&Case,p:&RouterPolicy,plan:&ProvisionedCommonLogin)->Arc<RealmContext>{RealmContext::prepare(&f.owner,&f.scope,p,plan,f.gate.clone()).unwrap()}
fn context(f:&Case)->Arc<RealmContext>{f.scope.realm_slot().current(&f.owner,&f.scope,&f.gate).unwrap()}
#[test]
fn ue_realm_context_candidate_requires_original_plan_scope_router_and_gate(){
    let(f,p,plan)=Case::initial(b"DestEntry");
    assert!(RealmContext::prepare(&who(),&f.scope,&p,&plan,f.gate.clone()).is_err());
    assert!(RealmContext::prepare(&f.owner,&RpcConnectionScope::fresh(),&p,&plan,f.gate.clone()).is_err());
    assert!(RealmContext::prepare(&f.owner,&f.scope,&router(),&plan,f.gate.clone()).is_err());
    let retired=ImReceiptGate::fresh();retired.retire();assert!(RealmContext::prepare(&f.owner,&f.scope,&p,&plan,retired).is_err());
    assert_eq!(f.scope.native_rpc_resources(),(0,0));let r=candidate(&f,&p,&plan);assert!(!r.current());assert_eq!(r.value(),None);assert!(f.scope.realm_slot().current(&f.owner,&f.scope,&f.gate).is_none());drop(r);assert_eq!(f.scope.native_rpc_resources(),(0,0));
}
#[test]
fn ue_realm_context_commit_publishes_exact_stored_value_and_original_identity_only(){
    let(f,p,plan)=Case::initial(b"DestEntry");let r=candidate(&f,&p,&plan);let claim=r.begin().unwrap();assert!(!r.current());assert!(f.scope.realm_slot().current(&f.owner,&f.scope,&f.gate).is_none());claim.commit().unwrap();
    assert_eq!(r.value(),Some(inputs().domain_name));assert!(Arc::ptr_eq(&context(&f),&r));assert!(f.scope.realm_slot().current(&who(),&f.scope,&f.gate).is_none());assert!(f.scope.realm_slot().current(&f.owner,&RpcConnectionScope::fresh(),&f.gate).is_none());assert!(f.scope.realm_slot().current(&f.owner,&f.scope,&ImReceiptGate::fresh()).is_none());assert!(!format!("{r:?}").contains("fixture"));
}
#[test]
fn ue_realm_context_unsubmitted_claim_drop_rolls_back_vacancy_not_existing_context(){
    let(f,p,plan)=Case::initial(b"DestEntry");let a=candidate(&f,&p,&plan);let b=candidate(&f,&p,&plan);let claim=a.begin().unwrap();assert!(b.begin().is_err());drop(claim);assert!(!a.current());b.begin().unwrap().commit().unwrap();drop(a);assert!(b.current());assert!(Arc::ptr_eq(&context(&f),&b));
}
#[test]
fn ue_realm_context_original_arc_bad_login_does_not_consume_realm_slot_or_rpc_id(){
    let(mut f,p,plan)=Case::initial(b"DestEntry");
    assert!(f.b.prepare_login_with_ue_alias_source(&plan,&p,f.gate.clone(),ArcLoginInputs{selected_session_id:b"",..inputs()},&[]).is_err());assert_eq!(f.scope.native_rpc_resources(),(0,0));
    assert_eq!(f.b.prepare_login_with_ue_alias_source(&plan,&p,f.gate.clone(),inputs(),&[]).unwrap().call_id,1);assert!(context(&f).current());
}
#[test]
fn ue_realm_context_scope_close_or_revoke_before_commit_never_publishes(){
    for revoke in [false,true]{let(f,p,plan)=Case::initial(b"DestEntry");let r=candidate(&f,&p,&plan);let claim=r.begin().unwrap();if revoke{f.scope.mark_session_revoked();}else{f.scope.close();}assert!(claim.commit().is_err());assert!(!r.current());assert!(r.begin().is_err());assert!(f.scope.realm_slot().current(&f.owner,&f.scope,&f.gate).is_none());drop(r);assert_eq!(f.scope.native_rpc_resources(),(0,0));}
}
#[test]
fn ue_realm_context_retired_or_dropped_committed_value_cannot_be_replaced_with_same_bytes(){
    for drop_first in [false,true]{let(f,p,plan)=Case::initial(b"DestEntry");let a=candidate(&f,&p,&plan);a.begin().unwrap().commit().unwrap();let b=candidate(&f,&p,&plan);assert!(b.same_value(inputs().domain_name));assert!(b.begin().is_err());if !drop_first{a.retire();assert!(!a.current());}drop(a);assert!(b.begin().is_err());assert!(f.scope.realm_slot().current(&f.owner,&f.scope,&f.gate).is_none());drop(b);assert_eq!(f.scope.native_rpc_resources(),(0,0));}
}
#[test]
fn ue_realm_context_same_value_new_session_has_distinct_brand_and_old_action_cannot_rebind(){
    let mut old=Case::new();let previous=context(&old);let action=AliasAction::capture(&old.owner,&old.scope,old.gate.clone(),end()).unwrap();assert!(action.realm_is(&previous));old.b.close();
    let fresh=Case::new();let next=context(&fresh);assert!(!Arc::ptr_eq(&previous,&next));assert!(next.same_value(inputs().domain_name));assert!(!action.live());assert!(!action.realm_is(&next));drop(action);drop(previous);assert_eq!(old.scope.native_rpc_resources(),(0,0));
}
#[test]
fn ue_realm_context_action_prepared_before_commit_cannot_borrow_later_context(){
    let(mut f,p,plan)=Case::initial(b"DestEntry");let old=AliasAction::capture(&f.owner,&f.scope,f.gate.clone(),end()).unwrap();let call=f.b.prepare_login_with_ue_alias_source(&plan,&p,f.gate.clone(),inputs(),&[]).unwrap();
    let mut w=Writer::new();w.boolean(true).unwrap();w.bytes(b"7_9").unwrap();w.bytes(b"fixture-auth").unwrap();w.properties(&[]).unwrap();w.bytes(b"").unwrap();f.feed(&packet(call.call_id,0,w.finish().expose_to_transport()));f.b.configure(77,None).unwrap();
    assert!(!old.realm_is(&context(&f)));assert!(f.b.begin_actor_alias_read(&old,end()).is_err());let fresh=AliasAction::capture(&f.owner,&f.scope,f.gate.clone(),end()).unwrap();assert!(fresh.realm_is(&context(&f)));assert!(f.b.begin_actor_alias_read(&fresh,end()).is_ok());
}
#[test]
fn ue_realm_context_retirement_suppresses_waiting_observed_and_late_rows(){
    let mut f=Case::new();let observed=f.read(&single());let waiting=f.begin();let sent=f.swap();let r=context(&f);r.retire();assert_eq!(f.fresh(&observed),None);assert_eq!(f.cached(),None);f.result(&sent,waiting.sequence(),0,&single());assert_eq!(f.fresh(&waiting),None);assert!(f.b.begin_ue_alias_read(&f.owner,&f.scope,end()).is_err());assert!(f.scope.is_open());
}
#[test]
fn ue_realm_context_shared_capacity_refuses_before_copy_and_retained_owner_refunds_last(){
    let(f,p,plan)=Case::initial(b"DestEntry");let full=f.scope.reserve_native_rpc(128*1024).unwrap();assert_eq!(RealmContext::prepare(&f.owner,&f.scope,&p,&plan,f.gate.clone()).unwrap_err(),CodecError::TooLarge);drop(full);assert_eq!(f.scope.native_rpc_resources(),(0,0));let r=candidate(&f,&p,&plan);r.begin().unwrap().commit().unwrap();let held=r.clone();let charge=f.scope.native_rpc_resources();f.scope.close();drop(r);assert_eq!(f.scope.native_rpc_resources(),charge);drop(held);assert_eq!(f.scope.native_rpc_resources(),(0,0));
}
#[tokio::test]
async fn ue_realm_context_retirement_wakes_original_waiter_without_reopening_scope(){
    let f=Case::new();let r=context(&f);let mut waiter=Box::pin(r.invalidated());std::future::poll_fn(|cx|{assert!(std::future::Future::poll(waiter.as_mut(),cx).is_pending());std::task::Poll::Ready(())}).await;r.retire();tokio::time::timeout(Duration::from_secs(1),waiter).await.unwrap();assert!(f.scope.is_open());
}
#[test]
fn ue_realm_context_last_holder_drop_and_parallel_close_do_not_deadlock(){
    for _ in 0..32{let(f,p,plan)=Case::initial(b"DestEntry");let r=candidate(&f,&p,&plan);r.begin().unwrap().commit().unwrap();let scope=f.scope.clone();let barrier=Arc::new(std::sync::Barrier::new(2));let b=barrier.clone();let join=std::thread::spawn(move||{b.wait();scope.close();});barrier.wait();drop(r);join.join().unwrap();assert_eq!(f.scope.native_rpc_resources(),(0,0));}
}
