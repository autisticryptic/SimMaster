//! Real manager, SQLite and original bootstrap/destination Common IO, Actions only.
use super::*;
#[path="ue_batch_account_peer.rs"]pub(crate) mod peer;
#[path="mixed_group_account_tests.rs"]mod mixed_group;
use peer::{Mode,Step};
const INPUTS:[&[u8];2]=[b"[username:alice@account-domain.invalid]",b"[phone:+12345@account-domain.invalid]"];
struct Multi{f:Fixture,steps:mpsc::Sender<Step>}
impl Multi{
    async fn open(enabled:bool,reference:bool)->Self{Self::open_profile(enabled,reference,false).await}
    async fn open_profile(enabled:bool,reference:bool,creation:bool)->Self{Self::open_with(enabled,reference,creation,false,None).await}
    async fn open_mixed(installed:bool,flow:Option<peer::WriteFlow>)->Self{Self::open_with(true,true,true,installed,flow).await}
    async fn open_with(enabled:bool,reference:bool,creation:bool,mixed:bool,flow:Option<peer::WriteFlow>)->Self{
        let cert=Certificates::generate("IP:127.0.0.1");let listener=TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,0)).await.unwrap();let temp=TempDatabase::new();let manager=AccountManager::new(temp.database.clone());
        let mut input=profile(&cert.root,listener.local_addr().unwrap().port(),enabled);
        if creation{input["profile"]["group_creation"]=serde_json::json!({"create":true,"read_properties":true});}
        if mixed{input["profile"]["group_mixed_write"]=serde_json::json!({"write":true});}
        let cfg=serde_json::from_value(input).unwrap();let line=manager.create(cfg,100).await.unwrap().account.line_id;
        let(steps,rx)=mpsc::channel(2);let writes=flow.map(|flow|peer::WriteDialogue::new(flow,temp.database.clone(),line.clone()));
        let task=tokio::spawn(Box::pin(bounded(peer::serve_dialogue(listener,cert.server_config(&TLS13),rx,reference,writes))));bounded(manager.start(&line,1,100)).await.unwrap();phase(&manager,&line,"hosted").await;let slot=manager.slot(&line).unwrap();let run=lock(&slot.run).clone().unwrap();let owner=run.controller.lock().await.resource_owner().unwrap();let scope=run.backend.original_scope(&owner).unwrap();let(unused,_)=mpsc::channel(1);drop(run);
        Self{f:Fixture{temp,manager,line,scope,steps:unused,peer:task},steps}
    }
    fn prepare(&self)->Result<n::account_runtime::multi_aid::PreparedMultiAid,&'static str>{self.f.manager.prepare_multi_aid(&self.f.line,1,&INPUTS,true)}
    async fn plan(&self,mode:Mode)->(oneshot::Receiver<()>,oneshot::Sender<()>){let(seen,rx)=oneshot::channel();let(go,release)=oneshot::channel();self.steps.send(Step{mode,seen,release}).await.unwrap();(rx,go)}
    async fn read(&self,mode:Mode)->Result<n::account_runtime::multi_aid::AccountMultiAid,&'static str>{let p=self.prepare()?;let(seen,go)=self.plan(mode).await;let mut op=Box::pin(self.f.manager.finish_multi_aid(p));tokio::select!{r=&mut op=>panic!("before original reply {r:?}"),r=bounded(seen)=>r.unwrap()}go.send(()).unwrap();bounded(op).await}
    async fn stop(self,reads:usize){drop(self.steps);self.f.stop(reads).await;}
    async fn realm(&self)->Arc<n::ue_realm::RealmContext>{let slot=self.f.manager.slot(&self.f.line).unwrap();let run=lock(&slot.run).clone().unwrap();let who=run.controller.lock().await.resource_owner().unwrap();self.f.scope.realm_slot().current(&who,&self.f.scope,&run.im_gate).unwrap()}
}
#[tokio::test]async fn ue_batch_account_one_complete_set_preserves_unknown_and_does_not_mint_write(){Box::pin(async{
    let m=Multi::open(true,true).await;m.f.temp.database.with_conn(|c|c.execute("INSERT INTO app_voice_relation_writes(line_id,revision,user_nonce,intent_hash,identity_key,run_nonce,scope_epoch,target_kind,additions,updates,removals,state,updated_at) VALUES(?1,1,?2,zeroblob(32),zeroblob(32),'original','original','buddy',1,0,0,0,'2026-01-01T00:00:00Z')",rusqlite::params![m.f.line,"b".repeat(32)]).map_err(|_|"fixture")).unwrap();
    let r=m.read(Mode::Good).await.unwrap();assert_eq!(r.count(),Ok(2));assert_eq!(r.uid(0),Some(b"7_9".as_slice()));assert_eq!(r.uid(1),Some(b"008_1".as_slice()));assert!(!format!("{r:?}").contains("alice"));assert_eq!(m.f.manager.relation_write_history(&m.f.line,128).unwrap()[0].state,"uncertain");assert!(m.f.manager.relation_intent_history(&m.f.line,128).unwrap().is_empty());assert!(m.f.temp.database.get_recent_app_events(Some(&m.f.line),128).unwrap().is_empty());drop(r);m.stop(1).await;
}).await;}
#[tokio::test]async fn ue_batch_account_missing_extra_ambiguous_rejected_and_bad_footer_fail_whole_set(){Box::pin(async{
    let m=Multi::open(true,true).await;for mode in [Mode::Missing,Mode::Foreign,Mode::Ambiguous,Mode::Rejected,Mode::Malformed]{assert!(m.read(mode).await.is_err());assert!(m.f.scope.is_open());}assert_eq!(m.read(Mode::Good).await.unwrap().count(),Ok(2));m.stop(6).await;
}).await;}
#[tokio::test]async fn ue_batch_account_absent_optin_reference_consent_and_revision_never_submit(){Box::pin(async{
    for(enabled,reference)in[(false,true),(true,false)]{let m=Multi::open(enabled,reference).await;assert!(m.prepare().is_err());assert_eq!(m.f.manager.prepare_multi_aid(&m.f.line,1,&INPUTS,false).err(),Some("app_account_multi_aid_consent_required"));assert_eq!(m.f.manager.prepare_multi_aid(&m.f.line,2,&INPUTS,true).err(),Some("app_account_revision_conflict"));m.stop(0).await;}
}).await;}
#[tokio::test]async fn ue_batch_account_prepare_drop_and_foreign_manager_cannot_submit(){Box::pin(async{
    let m=Multi::open(true,true).await;drop(m.prepare().unwrap());let p=m.prepare().unwrap();let other=AccountManager::new(m.f.temp.database.clone());assert!(other.finish_multi_aid(p).await.is_err());m.stop(0).await;
}).await;}
#[tokio::test]async fn ue_batch_account_controller_wait_rechecks_original_blob_before_native_id(){Box::pin(async{
    let m=Multi::open(true,true).await;let slot=m.f.manager.slot(&m.f.line).unwrap();let run=lock(&slot.run).clone().unwrap();let ctrl=run.controller.lock().await;let p=m.prepare().unwrap();let mut read=Box::pin(m.f.manager.finish_multi_aid(p));std::future::poll_fn(|cx|{assert!(read.as_mut().poll(cx).is_pending());std::task::Poll::Ready(())}).await;m.f.alter_blob(false);drop(ctrl);assert_eq!(bounded(read).await.err(),Some("app_account_multi_aid_scope_invalid"));m.f.alter_blob(true);drop(run);m.stop(0).await;
}).await;}
#[tokio::test]async fn ue_batch_account_controller_wait_retired_realm_wakes_without_lock_release(){Box::pin(async{
    let m=Multi::open(true,true).await;let realm=m.realm().await;let slot=m.f.manager.slot(&m.f.line).unwrap();let run=lock(&slot.run).clone().unwrap();let ctrl=run.controller.lock().await;let p=m.prepare().unwrap();let mut read=Box::pin(m.f.manager.finish_multi_aid(p));std::future::poll_fn(|cx|{assert!(read.as_mut().poll(cx).is_pending());std::task::Poll::Ready(())}).await;realm.retire();assert_eq!(bounded(read).await.err(),Some("app_account_multi_aid_scope_invalid"));drop(ctrl);drop(run);drop(realm);m.stop(0).await;
}).await;}
#[tokio::test]async fn ue_batch_account_admission_barrier_rechecks_sql_before_batch_encoding(){Box::pin(async{
    let m=Multi::open(true,true).await;let p=m.prepare().unwrap();let hold=p.hold(ClientReadTestPoint::Admission);let mut read=Box::pin(m.f.manager.finish_multi_aid(p));tokio::select!{r=&mut read=>panic!("before admission {r:?}"),_=bounded(hold.entered())=>{}}m.f.alter_blob(false);hold.release();assert_eq!(bounded(read).await.err(),Some("app_account_multi_aid_scope_invalid"));m.f.alter_blob(true);m.stop(0).await;
}).await;}
#[tokio::test]async fn ue_batch_account_submitted_cancel_discards_late_reply_and_keeps_original_logout(){Box::pin(async{
    let m=Multi::open(true,true).await;let p=m.prepare().unwrap();let(seen,go)=m.plan(Mode::Good).await;let mut read=Box::pin(m.f.manager.finish_multi_aid(p));tokio::select!{r=&mut read=>panic!("before reply {r:?}"),r=bounded(seen)=>r.unwrap()}drop(read);go.send(()).unwrap();bounded(m.f.manager.im_send_actor_barrier_for_test(&m.f.line,1)).await.unwrap();assert!(m.f.scope.is_open());m.stop(1).await;
}).await;}
#[tokio::test]async fn ue_batch_account_timeout_keeps_connection_and_late_reply_cannot_install(){Box::pin(async{
    let m=Multi::open(true,true).await;let p=m.prepare().unwrap();let(seen,go)=m.plan(Mode::Good).await;let mut read=Box::pin(m.f.manager.finish_multi_aid(p));tokio::select!{r=&mut read=>panic!("before reply {r:?}"),r=bounded(seen)=>r.unwrap()}assert_eq!(bounded(read).await.err(),Some("app_account_multi_aid_timeout"));go.send(()).unwrap();bounded(m.f.manager.im_send_actor_barrier_for_test(&m.f.line,1)).await.unwrap();assert!(m.f.scope.is_open());m.stop(1).await;
}).await;}
#[tokio::test]async fn ue_batch_account_same_response_realm_change_vetoes_full_map(){Box::pin(async{
    let m=Multi::open(true,true).await;let realm=m.realm().await;assert!(m.read(Mode::RealmChange).await.is_err());assert!(!realm.current());assert!(m.prepare().is_err());assert!(m.f.scope.is_open());drop(realm);m.stop(1).await;
}).await;}
#[tokio::test]async fn ue_batch_account_actual_one_byte_prefix_cancel_finishes_owned_frame_and_joins(){Box::pin(async{
    let m=Multi::open(true,true).await;let p=m.prepare().unwrap();let hold=p.hold(ClientReadTestPoint::Prefix(1));let(seen,go)=m.plan(Mode::Good).await;let mut read=Box::pin(m.f.manager.finish_multi_aid(p));tokio::select!{r=&mut read=>panic!("before prefix {r:?}"),_=bounded(hold.paused())=>{}}assert_eq!(hold.accepted.load(Ordering::SeqCst),1);drop(read);assert!(m.f.scope.native_rpc_resources().1>0);hold.release();bounded(seen).await.unwrap();go.send(()).unwrap();bounded(m.f.manager.im_send_actor_barrier_for_test(&m.f.line,1)).await.unwrap();m.stop(1).await;assert!(hold.dropped.load(Ordering::SeqCst));assert!(hold.accepted.load(Ordering::SeqCst)>1);
}).await;}
#[tokio::test]async fn ue_batch_account_response_cannot_survive_configuration_change_or_realm_retirement(){Box::pin(async{
    let m=Multi::open(true,true).await;let result=m.read(Mode::Good).await.unwrap();m.f.alter_blob(false);assert!(result.count().is_err());m.f.alter_blob(true);let realm=m.realm().await;realm.retire();assert!(result.count().is_err());drop(realm);drop(result);m.stop(1).await;
}).await;}
