//! Actions-only actual Router/TLS/Common sockets. Separate multi-AID peer with
//! strict no-singleton/no-third-connection, partial-frame and Join assertions.
use super::*;
use super::ue_alias::bounded;
use crate::connectivity::app_voice::providers::jegotrip as n;
use n::{arc_session::ArcReply,runtime_provision::ProvisionedCommonLogin,ue_alias_login::AliasLogin,
    ue_batch_query::BatchQuery,user_entry_ownership::UserEntryBook,user_entry_rpc::UserEntryError as E,
    router_runtime::tests::client_read_io::{ClientReadIoTest,ClientReadTestPoint}};
use std::sync::atomic::{AtomicUsize,Ordering};
use tokio::sync::oneshot;
#[derive(Clone,Copy,Debug,PartialEq,Eq)]enum Mode{Good,PolicyTimeout,PrefixDrop,MixedPrefixDrop,PrefixClose,AdmissionDrop,CorruptGroup}
const INPUTS:[&[u8];2]=[b"[username:alice@fixture.invalid]",b"[phone:+12345@fixture.invalid]"];
const FACTORY:&[u8]=b" original/UserEntry ";
fn bootstrap()->Vec<u8>{let i=login();let mut w=Writer::new();w.boolean(true).unwrap();w.properties(&[RpcProperty{key:b"DomainName",value:i.domain_name},RpcProperty{key:b"DomainId",value:i.domain_id},RpcProperty{key:b"AppId",value:i.application_id},RpcProperty{key:b"CC",value:i.device_info_cc}]).unwrap();w.bytes(b"AccountEntry:sarc -h 42.7 -p 98;").unwrap();w.bytes(b"").unwrap();w.bytes(FACTORY).unwrap();w.bytes(b"").unwrap();w.finish().expose_to_transport().to_vec()}
fn mapping()->Vec<u8>{let mut w=Writer::new();w.boolean(true).unwrap();w.u32(2).unwrap();for(u,k,v)in[(b"7_9".as_slice(),b"username".as_slice(),b"alice".as_slice()),(b"008_1",b"phone",b"+12345")]{w.bytes(u).unwrap();w.bytes(k).unwrap();w.bytes(v).unwrap();}w.bytes(b"").unwrap();w.finish().expose_to_transport().to_vec()}
fn swap(fields:[u32;6],results:&[(i32,&[u8])],ack:bool)->Vec<u8>{let mut w=Writer::new();w.boolean(true).unwrap();for v in [9,1,1,if ack{fields[0]}else{0},if ack{fields[1]}else{0},if ack{fields[2]}else{0}]{w.u32(v).unwrap();}w.u32(0).unwrap();w.u32(results.len()as u32).unwrap();for &(seq,raw)in results{w.i32(seq).unwrap();w.u32(0).unwrap();w.bytes(raw).unwrap();}w.properties(&[]).unwrap();w.bytes(b"").unwrap();w.finish().expose_to_transport().to_vec()}
async fn peer(listener:TcpListener,tls:Arc<tokio_rustls::rustls::ServerConfig>,mode:Mode,seen:oneshot::Sender<()>,release:oneshot::Receiver<()>,reads:Arc<AtomicUsize>){
    let raw=listener.into_std().unwrap();let mut boot=CommonPeer::open(TcpListener::from_std(raw.try_clone().unwrap()).unwrap(),tls.clone()).await;let p=boot.next().await.unwrap();let call=decode_request(&p[1..]).unwrap();assert_eq!(call.method,b"getAppConfigs.AccountEntry.Account");boot.send(&[reply(call.call_id,&bootstrap())]).await;boot.no_more_common().await;
    let mut p=CommonPeer::open(TcpListener::from_std(raw.try_clone().unwrap()).unwrap(),tls).await;let wire=p.next().await.unwrap();let call=decode_request(&wire[1..]).unwrap();assert_eq!(call.method,b"loginSession.AccountEntry.Account");assert_eq!(call.call_id,1);p.send(&[reply(1,&login_result(true))]).await;
    let mut last=1;let mut sequence=None;let mut host=None;let mut seen=Some(seen);let mut release=Some(release);let mut late=None;
    loop{
        let wire=if matches!(mode,Mode::PrefixClose|Mode::CorruptGroup){p.next_input_only().await}else{p.next().await};
        let Some(wire)=wire else{assert!(matches!(mode,Mode::PrefixClose|Mode::CorruptGroup));assert_eq!(reads.load(Ordering::SeqCst),usize::from(mode==Mode::CorruptGroup));break;};
        if mode==Mode::CorruptGroup&&sequence.is_some(){assert!(matches!(wire.as_slice(),[2]|[4]|[14]),"no additional business after corrupt group");continue;}
        assert_eq!(wire[0],0);let call=decode_request(&wire[1..]).unwrap();assert!(call.call_id>last);last=call.call_id;assert_eq!(call.metadata.len(),2);assert_eq!(call.metadata.iter().find(|x|x.key==b"id").unwrap().value,b"AccountEntry");assert_eq!(call.metadata.iter().find(|x|x.key==b"token").unwrap().value,b"fixture-auth");let mut r=Reader::versioned(call.arguments).unwrap();assert_eq!(r.bytes().unwrap(),b"fixture-user");assert_eq!(r.bytes().unwrap(),login().selected_session_id);
        if call.method==b"logoutSession.AccountEntry.Account"{r.finish().unwrap();assert!(late.is_none());assert_eq!(reads.load(Ordering::SeqCst),usize::from(mode!=Mode::AdmissionDrop));p.send(&[reply(last,&[0,1,0,0,0,0])]).await;p.no_more_common().await;break;}
        assert_eq!(call.method,b"swapCalls.AccountEntry.Account");let b=n::rpc_batch::read_payload(&mut r).unwrap();r.finish().unwrap();assert!(b.results.is_empty());let mut found=None;let mut first_host=None;
        for(&seq,req)in &b.requests{
            if req.method==b"aidToUid.UserEntry.User"{assert!(sequence.is_none(),"no new or replayed logical lookup after ACK");assert_eq!(req.metadata,[RpcProperty{key:b"id",value:FACTORY},RpcProperty{key:b"DeviceInfo.CC",value:b"fixture-cc"}]);let mut a=Reader::versioned(req.arguments).unwrap();assert_eq!(a.u32().unwrap(),2);for(k,v)in[(b"phone".as_slice(),b"+12345".as_slice()),(b"username",b"alice")]{assert_eq!(a.bytes().unwrap(),k);assert_eq!(a.bytes().unwrap(),v);}a.finish().unwrap();assert_eq!(seq,if mode==Mode::MixedPrefixDrop{2}else{1});sequence=Some(seq);found=Some(seq);reads.fetch_add(1,Ordering::SeqCst);}
            else{assert_eq!(mode,Mode::MixedPrefixDrop);assert_eq!(req.method,b"updateStatus.SipGatewayPub.SipGateway");assert_eq!(req.metadata,[RpcProperty{key:b"id",value:b"#SipGateway"}]);assert_eq!(seq,1);if let Some(old)=&host{assert_eq!(old,req.arguments);}else{host=Some(req.arguments.to_vec());first_host=Some(seq);}}
        }
        if let Some(seq)=found{
            assert_eq!(b.requests.len(),if mode==Mode::MixedPrefixDrop{2}else{1});seen.take().unwrap().send(()).unwrap();
            if mode==Mode::PolicyTimeout{late=Some((call.call_id,b.fields,seq));release.take().unwrap().await.unwrap();continue;}
            let result=mapping();let answer=reply(call.call_id,&swap(b.fields,&[(seq,&result)],true));
            if mode==Mode::CorruptGroup{p.send(&[answer,vec![1,255]]).await;}else{p.send(&[answer]).await;}
        }else if let Some((outer,fields,seq))=late.take(){assert!(b.requests.is_empty());p.send(&[reply(outer,&swap(fields,&[(seq,&mapping())],true)),reply(call.call_id,&swap(b.fields,&[],true))]).await;}
        else{let replies=first_host.map(|s|vec![(s,b"\0\x01\0\0\0\0".as_slice())]).unwrap_or_default();p.send(&[reply(call.call_id,&swap(b.fields,&replies,mode!=Mode::MixedPrefixDrop))]).await;}
    }
    assert_eq!(raw.accept().unwrap_err().kind(),std::io::ErrorKind::WouldBlock,"no third resolver connection");
}
async fn run(mode:Mode){
    let cert=Certificates::generate("IP:127.0.0.1");let listener=TcpListener::bind((std::net::Ipv4Addr::LOCALHOST,0)).await.unwrap();let policy=router_policy(&cert.root,listener.local_addr().unwrap().port());let(seen,mut arrived)=oneshot::channel();let(go,release)=oneshot::channel();let reads=Arc::new(AtomicUsize::new(0));let task=tokio::spawn(Box::pin(bounded(peer(listener,cert.server_config(&TLS13),mode,seen,release,reads.clone()))));
    let who=owner();let dest=prepare_common(who.clone(),rpc_policy(),Instant::now()+Duration::from_secs(6)).unwrap();let scope=dest.connection_scope();let original=reference(false);let ReferenceTarget::Direct(endpoints)=original.target()else{panic!()};
    let boot=prepare_common(who.clone(),rpc_policy(),Instant::now()+Duration::from_secs(6)).unwrap();let source=boot.connection_scope();let(mut bh,mut be)=Box::pin(boot.connect(&policy,&[],b"BootEntry",&endpoints[0],0,timeouts(),None)).await.unwrap().attach().unwrap();bounded(bh.bootstrap(&who,&source,b"fixture-key",&[])).await.unwrap();let event=bounded(be.recv()).await.unwrap();let matched=event.into_events(&who,&source).unwrap().into_iter().find_map(|e|if let OfflineEvent::Bootstrap(r)=e{Some(r)}else{None}).unwrap();let plan=ProvisionedCommonLogin::from_reply(&matched,&who,&source,&scope,&policy,None,None).unwrap();let target=plan.user_entry_client_for(&who,&scope,&policy).unwrap().unwrap();let book=UserEntryBook::original(who.clone(),scope.clone());book.install_client_target(&who,&scope,Ok(Some(target.clone()))).unwrap();assert!(bounded(bh.close()).await.io_released());assert!(!source.is_open());
    let mut connected=Box::pin(dest.connect(&policy,&[],b"AccountEntry",&endpoints[0],0,timeouts(),None)).await.unwrap();if mode==Mode::PolicyTimeout{connected.policy.as_mut().unwrap().rpc_timeout=Duration::from_millis(100);}
    let(mut handle,mut events)=connected.attach().unwrap();let c=handle.command_handle();let gate=ImReceiptGate::fresh();let binding=AliasLogin::capture(&who,&scope,&plan,&policy,gate.clone(),&login()).unwrap();bounded(c.login_with_alias_source(&who,&scope,binding,login(),&[])).await.unwrap();bounded(events.recv()).await.unwrap();bounded(c.configure(&who,&scope,77,None)).await.unwrap();
    if mode==Mode::MixedPrefixDrop{let reg=GatewayRegistration{authname_prefix:"fixture",channel_id:"fixture",delete_int_code:"1",sip_number:"fixture",sip_password:"fixture"};bounded(c.hosting(&who,&scope,"fixture-uri",STATUS_REGISTER,reg,&[RpcProperty{key:b"id",value:b"#SipGateway"}],&[])).await.unwrap();let event=bounded(events.recv()).await.unwrap();assert!(event.events_for(&who,&scope).unwrap().iter().any(|e|matches!(e,OfflineEvent::Callback(v)if v.callback==Callback::HostingAck{success:true})));}
    let q=BatchQuery::original(&who,&scope,&policy,target,book.clone(),gate,&INPUTS,Instant::now()+Duration::from_secs(3)).unwrap();let barrier=if matches!(mode,Mode::AdmissionDrop|Mode::PrefixDrop|Mode::MixedPrefixDrop|Mode::PrefixClose){let t=ClientReadIoTest::original(if mode==Mode::AdmissionDrop{ClientReadTestPoint::Admission}else{ClientReadTestPoint::Prefix(1)});q.set_test(t.clone());Some(t)}else{None};
    let mut op=Box::pin(c.multi_aid(q.clone(),&[]));let fatal=matches!(mode,Mode::PrefixClose|Mode::CorruptGroup);
    if let Some(t)=&barrier{
        tokio::select!{r=&mut op=>panic!("before original gate {r:?}"),_=bounded(async{if mode==Mode::AdmissionDrop{t.entered().await}else{t.paused().await}})=>{}}
        assert_eq!(reads.load(Ordering::SeqCst),0);assert_eq!(t.accepted.load(Ordering::SeqCst),usize::from(mode!=Mode::AdmissionDrop));
        if mode==Mode::PrefixClose{scope.close();assert!(bounded(op).await.is_err());}else{drop(op);assert!(scope.is_open());t.release();if mode!=Mode::AdmissionDrop{bounded(&mut arrived).await.unwrap();}}
    }else if mode==Mode::PolicyTimeout{tokio::select!{r=&mut op=>panic!("before held reply {r:?}"),r=bounded(&mut arrived)=>r.unwrap()}assert_eq!(bounded(op).await.unwrap_err(),E::Timeout);assert!(Instant::now()<q.deadline());assert!(scope.is_open());go.send(()).unwrap();bounded(c.poll(&who,&scope,&[])).await.unwrap();}
    else if mode==Mode::CorruptGroup{assert!(bounded(op).await.is_err());}
    else{let result=bounded(op).await.unwrap();assert_eq!(result.count_for(&q),Ok(2));assert_eq!(result.uid_for(&q,1),Some(b"008_1".as_slice()));drop(result);assert!(bounded(c.multi_aid(q.clone(),&[])).await.is_err());}
    if fatal{assert!(bounded(handle.close()).await.io_released());}else{assert!(bounded(handle.logout(&who,&scope,&[])).await.unwrap().io_released());}
    bounded(task).await.unwrap();assert!(!scope.is_open());if let Some(t)=barrier{if mode!=Mode::AdmissionDrop{assert!(t.dropped.load(Ordering::SeqCst));assert_eq!(t.accepted.load(Ordering::SeqCst)==1,mode==Mode::PrefixClose);}}
    drop(q);drop(events);drop(book);assert_eq!(scope.native_rpc_resources(),(0,0));
}
#[tokio::test]async fn ue_batch_io_real_pairset_and_original_bootstrap_destination_joins(){Box::pin(run(Mode::Good)).await;}
#[tokio::test]async fn ue_batch_io_shorter_rpc_deadline_not_preparation_deadline_and_healthy_logout(){Box::pin(run(Mode::PolicyTimeout)).await;}
#[tokio::test]async fn ue_batch_io_admission_cancel_emits_no_query_and_joins(){Box::pin(run(Mode::AdmissionDrop)).await;}
#[tokio::test]async fn ue_batch_io_exact_query_prefix_cancel_finishes_original_frame(){Box::pin(run(Mode::PrefixDrop)).await;}
#[tokio::test]async fn ue_batch_io_exact_mixed_prefix_cancel_preserves_hosting_work(){Box::pin(run(Mode::MixedPrefixDrop)).await;}
#[tokio::test]async fn ue_batch_io_exact_prefix_scope_close_stops_at_one_byte_and_joins(){Box::pin(run(Mode::PrefixClose)).await;}
#[tokio::test]async fn ue_batch_io_later_corrupt_common_group_prevents_successful_map(){Box::pin(run(Mode::CorruptGroup)).await;}
