//! Actions-only physical Common peer. A preempt and alias result share one
//! server response/group. The original peer ACKs retained results before STOP.
use super::*;
use n::{common_runtime::tests::CommonPeer,rpc_envelope::{decode_request,decode_reply,encode_reply,encode_request},rpc_stream::{Reader,Writer,RpcProperty},group_owner_only_test_support as support};
use tokio_rustls::rustls::ServerConfig;
#[derive(Clone,Copy,Debug,PartialEq,Eq)]pub(super) enum Mode { DirectFirst, DirectLast, Batch, Off, Empty, WrongToken, CorruptTail }
impl Mode {fn direct(self)->bool{self!=Self::Batch} fn fatal(self)->bool{matches!(self,Self::WrongToken|Self::CorruptTail)}}
pub(super) struct Signals {pub seen:oneshot::Sender<()>,pub release:oneshot::Receiver<()>,pub acknowledged:oneshot::Sender<()>}
fn reply(id:i32,bytes:&[u8])->Vec<u8>{let mut p=vec![1];p.extend_from_slice(encode_reply(id,0,bytes).unwrap().expose_to_transport());p}
fn notice(mode:Mode)->Vec<u8>{let mut w=Writer::versioned().unwrap();w.bytes(b"User.RelationPreempt").unwrap();let fields=if mode==Mode::Empty{vec![]}else{vec![RpcProperty{key:b"RelationType",value:b"username"},RpcProperty{key:b"RelationId",value:b"private-example"}]};w.properties(&fields).unwrap();w.bytes(b"ignored-private-body").unwrap();let mut bytes=w.finish().expose_to_transport().to_vec();if mode==Mode::CorruptTail{bytes.push(255);}bytes}
fn direct(mode:Mode)->Vec<u8>{let mut fields=vec![RpcProperty{key:b"id",value:b"MessageReceiver"},RpcProperty{key:b"__magic",value:b"original-preempt"}];if mode==Mode::WrongToken{fields.push(RpcProperty{key:b"token",value:b"wrong-old-token"});}let mut p=vec![0];p.extend_from_slice(encode_request(91,&fields,b"recvOnlineMessage.MessageReceiver.Client",&notice(mode)).unwrap().expose_to_transport());p}
fn aliases(empty:bool)->Vec<u8>{let mut w=Writer::new();w.boolean(true).unwrap();w.u32(if empty{0}else{1}).unwrap();if !empty{w.bytes(b"username").unwrap();w.bytes(b"private-example").unwrap();w.boolean(true).unwrap();}w.bytes(b"").unwrap();w.finish().expose_to_transport().to_vec()}
pub(super) async fn serve(listener:TcpListener,server:Arc<ServerConfig>,mode:Mode,signals:Signals)->usize {
    let raw=listener.into_std().unwrap();let mut boot=CommonPeer::open(TcpListener::from_std(raw.try_clone().unwrap()).unwrap(),server.clone()).await;
    let p=boot.next().await.unwrap();let call=decode_request(&p[1..]).unwrap();assert_eq!(call.method,b"getAppConfigs.AccountEntry.Account");boot.send(&[reply(call.call_id,&support::bootstrap(b""))]).await;
    let dest=async{
        let mut p=CommonPeer::open(TcpListener::from_std(raw.try_clone().unwrap()).unwrap(),server).await;let wire=p.next().await.unwrap();let login=decode_request(&wire[1..]).unwrap();assert_eq!(login.method,b"loginSession.AccountEntry.Account");p.send(&[reply(login.call_id,&support::login_result())]).await;
        let mut reads=0;let mut last=login.call_id;let mut known=std::collections::BTreeMap::<i32,(Vec<u8>,Vec<u8>,Vec<u8>)>::new();let mut seen=Some(signals.seen);let mut release=Some(signals.release);let mut acknowledged=Some(signals.acknowledged);let mut preempt_sent=false;let mut preempt_acked=false;let mut unregister=false;
        loop{
            let Some(wire)=p.next().await else{assert!(mode.fatal());return reads;};
            if wire[0]==1{let r=decode_reply(&wire[1..]).unwrap();assert!(mode.direct()&&preempt_sent&&!preempt_acked);assert_eq!(r.call_id,91);assert_eq!(r.result_code,0);assert_eq!(r.result_stream,[0,u8::from(mode!=Mode::Off),0,0,0,0]);preempt_acked=true;acknowledged.take().unwrap().send(()).unwrap();continue;}
            assert_eq!(wire[0],0);let req=decode_request(&wire[1..]).unwrap();assert!(req.call_id>last);last=req.call_id;assert_eq!(req.metadata.len(),2);assert_eq!(req.metadata.iter().find(|x|x.key==b"id").unwrap().value,b"DestEntry");assert_eq!(req.metadata.iter().find(|x|x.key==b"token").unwrap().value,b"fixture-auth");let mut r=Reader::versioned(req.arguments).unwrap();assert_eq!(r.bytes().unwrap(),support::UID);assert_eq!(r.bytes().unwrap(),b"fixture-original-selector");
            if req.method==b"logoutSession.AccountEntry.Account"{assert!(preempt_acked&&unregister&&!mode.fatal());p.send(&[reply(last,&[0,1,0,0,0,0])]).await;while let Some(w)=p.next_input_only().await{assert!(matches!(w.as_slice(),[2]|[4]|[14]));}return reads;}
            assert_eq!(req.method,b"swapCalls.AccountEntry.Account");let b=n::rpc_batch::read_payload(&mut r).unwrap();r.finish().unwrap();
            if !b.results.is_empty(){assert_eq!(mode,Mode::Batch);assert!(preempt_sent);assert_eq!(b.results.len(),1);let r=&b.results[&51];assert_eq!(r.result_code,0);assert_eq!(r.result_stream,[0,1,0,0,0,0]);preempt_acked=true;}
            let mut inject=false;let mut results=Vec::new();
            for(&seq,q)in &b.requests{
                let response=if let Some((m,args,data))=known.get(&seq){assert_eq!(m.as_slice(),q.method);assert_eq!(args.as_slice(),q.arguments);data.clone()}else{
                    let response=if q.method==b"getRelations.User.User"{assert_eq!(q.metadata,[RpcProperty{key:b"id",value:b"#User"}]);assert_eq!(q.arguments,[0,0,1,0,0]);reads+=1;assert!(reads<=2);if reads==1{seen.take().unwrap().send(()).unwrap();release.take().unwrap().await.unwrap();inject=true;preempt_sent=true;}aliases(reads==2)}
                    else{assert_eq!(q.method,b"updateStatus.SipGatewayPub.SipGateway");let mut r=Reader::versioned(q.arguments).unwrap();assert_eq!(r.bytes().unwrap(),b"[username:fixture-account@account-domain.invalid]");let fields=r.properties().unwrap();let flag=fields.iter().find(|p|p.key==b"SipFlag").unwrap().value;assert!(matches!(flag,b"4"|b"3"));if flag==b"3"{assert!(preempt_acked);unregister=true;}vec![0,1,0,0,0,0]};known.insert(seq,(q.method.to_vec(),q.arguments.to_vec(),response.clone()));response};results.push((seq,response));
            }
            let mut w=Writer::new();w.boolean(true).unwrap();for x in [9,1,1,b.fields[0],b.fields[1],b.fields[2]]{w.u32(x).unwrap();}w.u32(u32::from(inject&&mode==Mode::Batch)).unwrap();if inject&&mode==Mode::Batch{w.i32(51).unwrap();w.bytes(b"recvOnlineMessage.MessageReceiver.Client").unwrap();w.bytes(&notice(mode)).unwrap();w.properties(&[RpcProperty{key:b"id",value:b"MessageReceiver"}]).unwrap();}
            w.u32(results.len()as u32).unwrap();for(seq,raw)in results{w.i32(seq).unwrap();w.u32(0).unwrap();w.bytes(&raw).unwrap();}w.properties(&[]).unwrap();w.bytes(b"").unwrap();let answer=reply(last,w.finish().expose_to_transport());
            let packets=if inject&&mode.direct(){if mode==Mode::DirectLast{vec![answer,direct(mode)]}else{vec![direct(mode),answer]}}else{vec![answer]};p.send(&packets).await;
            if inject&&mode.fatal(){while let Some(w)=p.next_input_only().await{assert!(matches!(w.as_slice(),[2]|[4]|[14]));}return reads;}
            if preempt_acked&&mode==Mode::Batch{if let Some(ack)=acknowledged.take(){ack.send(()).unwrap();}}
        }
    };
    let(_,count)=tokio::join!(Box::pin(boot.no_more_common()),Box::pin(dest));assert_eq!(raw.accept().unwrap_err().kind(),std::io::ErrorKind::WouldBlock);count
}
