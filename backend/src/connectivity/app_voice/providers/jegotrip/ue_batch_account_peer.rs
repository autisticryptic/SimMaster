//! Actions-only dual-connection Router/TLS/Common peer. Exactly one nested set
//! per explicit step. Retained sequence is the same request, not business retry.
use super::*;
use n::{common_runtime::tests::CommonPeer,group_owner_only_test_support as support,rpc_envelope::{decode_request,encode_reply},rpc_stream::{Reader,Writer,RpcProperty}};
use std::collections::BTreeMap;
use tokio_rustls::rustls::ServerConfig;
#[path="mixed_group_write_peer.rs"]mod mixed_write;
pub(crate) use mixed_write::{ReplyGate,WriteDialogue,WriteFlow};
#[derive(Clone,Copy)]pub(crate) enum Mode{Good,Missing,Foreign,Ambiguous,Rejected,Malformed,RealmChange,Aliases,AliasEmpty,AliasRejected,CurrentAlice,OtherAliasKind,OwnerMap}
impl Mode{fn alias(self)->bool{matches!(self,Self::Aliases|Self::AliasEmpty|Self::AliasRejected|Self::CurrentAlice|Self::OtherAliasKind)}}
pub(crate) struct Step{pub mode:Mode,pub seen:oneshot::Sender<()>,pub release:oneshot::Receiver<()>}
pub(super) const FACTORY:&[u8]=b" original/UserEntry ";
fn reply(id:i32,body:&[u8])->Vec<u8>{let mut p=vec![1];p.extend_from_slice(encode_reply(id,0,body).unwrap().expose_to_transport());p}
fn result(mode:Mode)->Vec<u8>{
    let mut w=Writer::new();w.boolean(!matches!(mode,Mode::Rejected)).unwrap();w.u32(if matches!(mode,Mode::Missing){1}else{2}).unwrap();
    w.bytes(if matches!(mode,Mode::OwnerMap){support::UID}else{b"7_9"}).unwrap();w.bytes(b"username").unwrap();w.bytes(if matches!(mode,Mode::Foreign){b"other"}else{b"alice"}).unwrap();
    if !matches!(mode,Mode::Missing){w.bytes(b"008_1").unwrap();w.bytes(if matches!(mode,Mode::Ambiguous){b"username"}else{b"phone"}).unwrap();w.bytes(if matches!(mode,Mode::Ambiguous){b"alice"}else{b"+12345"}).unwrap();}
    w.bytes(b"").unwrap();let mut raw=w.finish().expose_to_transport().to_vec();if matches!(mode,Mode::Malformed){raw.push(255);}raw
}
fn alias_result(mode:Mode)->Vec<u8>{
    assert!(mode.alias());let mut w=Writer::new();w.boolean(!matches!(mode,Mode::AliasRejected)).unwrap();
    let sample=match mode{Mode::Aliases=>Some((b"fixture-account".as_slice(),true)),Mode::CurrentAlice=>Some((b"alice".as_slice(),false)),Mode::OtherAliasKind=>Some((b"+12345".as_slice(),true)),_=>None};
    w.u32(u32::from(sample.is_some())).unwrap();
    if let Some((value,preemptible))=sample{w.bytes(b"username").unwrap();w.bytes(value).unwrap();w.boolean(preemptible).unwrap();}
    w.bytes(b"").unwrap();w.finish().expose_to_transport().to_vec()
}
pub(crate) async fn serve_dialogue(listener:TcpListener,tls:Arc<ServerConfig>,mut steps:mpsc::Receiver<Step>,has_reference:bool,mut writes:Option<WriteDialogue>)->usize{
    let raw=listener.into_std().unwrap();let mut boot=CommonPeer::open(TcpListener::from_std(raw.try_clone().unwrap()).unwrap(),tls.clone()).await;
    let p=boot.next().await.unwrap();let call=decode_request(&p[1..]).unwrap();assert_eq!(call.method,b"getAppConfigs.AccountEntry.Account");boot.send(&[reply(call.call_id,&support::bootstrap(if has_reference{FACTORY}else{b""}))]).await;
    let sdk=async{
        let mut p=CommonPeer::open(TcpListener::from_std(raw.try_clone().unwrap()).unwrap(),tls).await;let frame=p.next().await.unwrap();let login=decode_request(&frame[1..]).unwrap();assert_eq!(login.call_id,1);assert_eq!(login.method,b"loginSession.AccountEntry.Account");p.send(&[reply(login.call_id,&support::login_result())]).await;
        let mut last=1;let mut hosts=[None,None];let mut reads=0;let mut saved=BTreeMap::<i32,(Vec<u8>,Vec<u8>,Vec<u8>)>::new();
        loop{
            // Keep the original sequence/metadata checks and service already
            // admitted polls until EOF. Two READs alone do not mean the client
            // has reached the deliberate physical interruption.
            let Some(frame)=p.next().await else{
                let w=writes.as_ref().expect("original fixture must reach logout");
                assert!(w.expect_no_create_close());assert_eq!(reads,2);assert!(hosts[0].is_some()&&hosts[1].is_none());
                assert!(steps.try_recv().is_err());w.finish(true);break;
            };
            if writes.as_ref().is_some_and(|w|w.expect_no_create_close())&&matches!(frame.as_slice(),[2]|[4]|[14]){continue;}
            assert_eq!(frame[0],0);let call=decode_request(&frame[1..]).unwrap();assert!(call.call_id>last);last=call.call_id;
            if let Some(w)=&mut writes{
                if matches!(call.method,b"createOrganize.GroupServer.Group"|b"getPropsPrefixs.GroupServer.Group"){
                    if w.respond(&mut p,&frame).await{w.finish(true);break;}
                    continue;
                }
            }
            assert_eq!(call.metadata.len(),2);assert_eq!(call.metadata.iter().find(|v|v.key==b"id").unwrap().value,b"DestEntry");assert_eq!(call.metadata.iter().find(|v|v.key==b"token").unwrap().value,b"fixture-auth");
            let mut r=Reader::versioned(call.arguments).unwrap();assert_eq!(r.bytes().unwrap(),support::UID);assert_eq!(r.bytes().unwrap(),b"fixture-original-selector");
            if call.method==b"logoutSession.AccountEntry.Account"{r.finish().unwrap();assert!(hosts.iter().all(Option::is_some));assert!(steps.try_recv().is_err());if let Some(w)=&writes{w.finish(false);}p.send(&[reply(last,&[0,1,0,0,0,0])]).await;while let Some(raw)=p.next_input_only().await{assert!(matches!(raw.as_slice(),[2]|[4]|[14]));}break;}
            assert_eq!(call.method,b"swapCalls.AccountEntry.Account");let batch=n::rpc_batch::read_payload(&mut r).unwrap();r.finish().unwrap();assert!(batch.results.is_empty());let mut fields=vec![];let mut w=Writer::new();w.boolean(true).unwrap();for v in [9,1,1,batch.fields[0],batch.fields[1],batch.fields[2]]{w.u32(v).unwrap();}w.u32(0).unwrap();w.u32(batch.requests.len()as u32).unwrap();
            for(&seq,req)in &batch.requests{
                let multi=req.method==b"aidToUid.UserEntry.User";let alias=req.method==b"getRelations.User.User";
                if multi{assert!(has_reference);assert_eq!(req.metadata,[RpcProperty{key:b"id",value:FACTORY},RpcProperty{key:b"DeviceInfo.CC",value:b"fixture-cc"}]);let mut args=Reader::versioned(req.arguments).unwrap();assert_eq!(args.u32().unwrap(),2,"one complete set, never singleton loop");for(k,v)in[(b"phone".as_slice(),b"+12345".as_slice()),(b"username",b"alice")]{assert_eq!(args.bytes().unwrap(),k);assert_eq!(args.bytes().unwrap(),v);}args.finish().unwrap();}
                else if alias{assert_eq!(req.metadata,[RpcProperty{key:b"id",value:b"#User"}]);assert_eq!(req.arguments,[0,0,1,0,0]);}
                else{assert_eq!(req.method,b"updateStatus.SipGatewayPub.SipGateway");assert_eq!(req.metadata,[RpcProperty{key:b"id",value:b"#SipGateway"}]);let mut a=Reader::versioned(req.arguments).unwrap();assert_eq!(a.bytes().unwrap(),b"[username:fixture-account@account-domain.invalid]");let props=a.properties().unwrap();a.finish().unwrap();let i=match props.iter().find(|p|p.key==b"SipFlag").unwrap().value{b"4"=>0,b"3"=>1,_=>panic!("no other business")};assert_eq!(*hosts[i].get_or_insert(seq),seq);}
                if let Some((method,args,_))=saved.get(&seq){assert_eq!(method.as_slice(),req.method);assert_eq!(args.as_slice(),req.arguments);}else{
                    let body=if multi||alias{assert!(hosts[0].is_some()&&hosts[1].is_none());let step=steps.try_recv().expect("no unsolicited or retried read");assert_eq!(step.mode.alias(),alias,"the original alias and batch work remain separate");reads+=1;step.seen.send(()).unwrap();step.release.await.unwrap();if matches!(step.mode,Mode::RealmChange){fields.push(RpcProperty{key:b"DomainName",value:b"changed.invalid"});}if alias{alias_result(step.mode)}else{result(step.mode)}}else{vec![0,1,0,0,0,0]};saved.insert(seq,(req.method.to_vec(),req.arguments.to_vec(),body));
                }
                w.i32(seq).unwrap();w.u32(0).unwrap();w.bytes(&saved[&seq].2).unwrap();
            }
            w.properties(&fields).unwrap();w.bytes(b"").unwrap();p.send(&[reply(last,w.finish().expose_to_transport())]).await;
        }reads
    };let(_,reads)=tokio::join!(Box::pin(boot.no_more_common()),Box::pin(sdk));assert_eq!(raw.accept().unwrap_err().kind(),std::io::ErrorKind::WouldBlock,"no third connection");reads
}
