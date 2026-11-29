//! Real AccountManager/SQLite and original two Common loopback connections.
//! Retire the very committed context held by the original managed session.
use super::*;
async fn current(f:&Fixture)->Arc<n::ue_realm::RealmContext>{
    let slot=f.manager.slot(&f.line).unwrap();let run=lock(&slot.run).clone().unwrap();
    let owner=run.controller.lock().await.resource_owner().unwrap();
    f.scope.realm_slot().current(&owner,&f.scope,&run.im_gate).unwrap()
}
#[tokio::test]
async fn ue_realm_context_account_controller_wait_wakes_before_lock_release_on_retirement(){Box::pin(async{
    let f=Fixture::new(true).await;let realm=current(&f).await;let slot=f.manager.slot(&f.line).unwrap();let run=lock(&slot.run).clone().unwrap();let held=run.controller.lock().await;
    let prepared=f.prepare().unwrap();let mut read=Box::pin(f.manager.finish_session_alias_read(prepared));std::future::poll_fn(|cx|{assert!(read.as_mut().poll(cx).is_pending());std::task::Poll::Ready(())}).await;
    realm.retire();assert_eq!(bounded(read).await,Err("app_account_session_alias_scope_invalid"));assert!(f.scope.is_open());drop(held);drop(run);drop(realm);f.stop(0).await;
}).await;}
#[tokio::test]
async fn ue_realm_context_account_submitted_read_retires_without_new_rpc_or_unknown_recovery(){Box::pin(async{
    let f=Fixture::new(true).await;let realm=current(&f).await;let p=f.prepare().unwrap();let(seen,go)=f.plan(Rows::Two).await;let mut read=Box::pin(f.manager.finish_session_alias_read(p));
    tokio::select!{r=&mut read=>panic!("before original reply {r:?}"),r=bounded(seen)=>r.unwrap()}
    realm.retire();assert_eq!(bounded(read).await,Err("app_account_session_alias_scope_invalid"));go.send(()).unwrap();bounded(f.manager.im_send_actor_barrier_for_test(&f.line,1)).await.unwrap();
    let p=f.prepare().unwrap();assert_eq!(bounded(f.manager.finish_session_alias_read(p)).await,Err("app_account_session_alias_scope_invalid"));assert!(f.scope.is_open());assert!(f.manager.relation_intent_history(&f.line,128).unwrap().is_empty());drop(realm);f.stop(1).await;
}).await;}
#[tokio::test]
async fn ue_realm_context_account_original_provision_value_is_not_replaced_by_reply_config_patch(){Box::pin(async{
    let f=Fixture::new(true).await;let realm=current(&f).await;assert_eq!(realm.value(),Some(b"account-domain.invalid".as_slice()));assert_eq!(f.read(Rows::BasisSame).await,Ok(2));assert!(Arc::ptr_eq(&realm,&current(&f).await));
    assert_eq!(f.read(Rows::BasisChanged).await,Err("app_account_session_alias_scope_invalid"));assert_eq!(realm.value(),None);assert!(f.scope.is_open());drop(realm);f.stop(2).await;
}).await;}
