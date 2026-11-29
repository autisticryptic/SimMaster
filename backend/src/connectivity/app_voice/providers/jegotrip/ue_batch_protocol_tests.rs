//! Original login/tracker/scheduler codecs and actual retained packets. Actions only.
use super::*;
use n::{ue_batch_query::BatchQuery,ue_batch_read::BatchWait,user_entry_ownership::UserEntryBook,user_entry_client_target::NewClientTarget,user_entry_rpc::UserEntryError as E};
const INPUTS:[&[u8];2]=[b"[username:alice@fixture.invalid]",b"[phone:+12345@fixture.invalid]"];
fn batch_plan(who:&AttemptOwner,dest:&RpcConnectionScope,policy:&RouterPolicy,reference:&[u8])->ProvisionedCommonLogin{
    let mut rpc=ArcRpcSession::new(who.clone());let scope=rpc.connection_scope();let(id,_)=rpc.prepare_bootstrap(b"fixture-key",&[]).unwrap();let i=inputs();let mut w=Writer::new();w.boolean(true).unwrap();w.properties(&[RpcProperty{key:b"DomainName",value:i.domain_name},RpcProperty{key:b"DomainId",value:i.domain_id},RpcProperty{key:b"AppId",value:i.application_id},RpcProperty{key:b"CC",value:i.device_info_cc}]).unwrap();w.bytes(b"DestEntry:sarc -h 42.7 -p 98;").unwrap();w.bytes(b"").unwrap();w.bytes(reference).unwrap();w.bytes(b"").unwrap();let raw=packet(id,0,w.finish().expose_to_transport());let Some(ArcReply::Bootstrap(p))=rpc.on_reply(who,&scope,&raw[1..]).unwrap()else{panic!()};ProvisionedCommonLogin::from_reply(&p,who,&scope,dest,policy,None,None).unwrap()
}
struct Multi{f:Case,router:RouterPolicy,target:Arc<NewClientTarget>,book:Arc<UserEntryBook>}
impl Multi{
    fn new()->Self{let who=who();let mut b=OfflineBackend::new(who.clone());let scope=b.connection_scope();b.claim_common_transport().unwrap();b.bind_common_identity(b"DestEntry").unwrap();let router=router();let plan=batch_plan(&who,&scope,&router,b" original/UserEntry ");let gate=ImReceiptGate::fresh();let target=plan.user_entry_client_for(&who,&scope,&router).unwrap().unwrap();let book=UserEntryBook::original(who.clone(),scope.clone());book.install_client_target(&who,&scope,Ok(Some(target.clone()))).unwrap();let call=b.prepare_login_with_ue_alias_source(&plan,&router,gate.clone(),inputs(),&[]).unwrap();let mut f=Case{b,owner:who,scope,gate,clock:0};let mut w=Writer::new();w.boolean(true).unwrap();w.bytes(b"7_9").unwrap();w.bytes(b"fixture-auth").unwrap();w.properties(&[]).unwrap();w.bytes(b"").unwrap();f.feed(&packet(call.call_id,0,w.finish().expose_to_transport()));f.b.configure(77,None).unwrap();Self{f,router,target,book}}
    fn query(&self)->Arc<BatchQuery>{BatchQuery::original(&self.f.owner,&self.f.scope,&self.router,self.target.clone(),self.book.clone(),self.f.gate.clone(),&INPUTS,end()).unwrap()}
    fn begin(&mut self,q:Arc<BatchQuery>)->BatchWait{let end=q.deadline();self.f.b.begin_multi_aid(q,end).unwrap()}
    fn deliver(&mut self,p:&OwnedCallPackets,seq:i32,raw:&[u8]){let bytes=batch_result(payload(p).fields,seq,0,raw);self.f.feed(&packet(p.call_id,0,&bytes));}
}
fn mapping(rows:&[(&[u8],&[u8],&[u8])])->Vec<u8>{let mut w=Writer::new();w.boolean(true).unwrap();w.u32(rows.len()as u32).unwrap();for &(uid,k,v)in rows{w.bytes(uid).unwrap();w.bytes(k).unwrap();w.bytes(v).unwrap();}w.bytes(b"").unwrap();w.finish().expose_to_transport().to_vec()}
fn good()->Vec<u8>{mapping(&[(b"008_1",b"phone",b"+12345"),(b"7_9",b"username",b"alice")])}
#[test]fn ue_batch_protocol_one_original_pairset_exact_factory_cc_and_positive_shared_sequence(){
    let mut m=Multi::new();let host=m.f.b.queue_hosting(m.f.owner.clone(),"uid:7_9",STATUS_REGISTER,&registration(),&[]).unwrap();let q=m.query();let w=m.begin(q);assert_eq!(w.sequence(),host+1);let p=m.f.swap();let b=payload(&p);assert_eq!(b.requests.len(),2);let req=&b.requests[&w.sequence()];assert_eq!(req.method,b"aidToUid.UserEntry.User");assert_eq!(req.metadata,[RpcProperty{key:b"id",value:b" original/UserEntry "},RpcProperty{key:b"DeviceInfo.CC",value:b"fixture-cc"}]);let mut r=Reader::versioned(req.arguments).unwrap();assert_eq!(r.u32().unwrap(),2);for(k,v)in[(b"phone".as_slice(),b"+12345".as_slice()),(b"username",b"alice")]{assert_eq!(r.bytes().unwrap(),k);assert_eq!(r.bytes().unwrap(),v);}r.finish().unwrap();assert!(!p.multi_only());assert!(p.has_business_work());
}
#[test]fn ue_batch_protocol_complete_result_requires_same_query_and_preserves_uid_spelling(){
    let mut m=Multi::new();let q=m.query();let mut w=m.begin(q.clone());let p=m.f.swap();m.deliver(&p,w.sequence(),&good());let r=w.finish().unwrap().unwrap();assert_eq!(r.count_for(&q),Ok(2));assert_eq!(r.uid_for(&q,0),Some(b"7_9".as_slice()));assert_eq!(r.uid_for(&q,1),Some(b"008_1".as_slice()));assert_eq!(r.count_for(&m.query()),Err(E::Scope));assert!(w.finish().unwrap().is_err());assert!(m.f.b.begin_multi_aid(q,end()).is_err());
}
#[test]fn ue_batch_protocol_no_target_brand_transfer_from_equal_foreign_provision(){
    let m=Multi::new();let p=batch_plan(&m.f.owner,&m.f.scope,&m.router,b" original/UserEntry ");let target=p.user_entry_client_for(&m.f.owner,&m.f.scope,&m.router).unwrap().unwrap();let book=UserEntryBook::original(m.f.owner.clone(),m.f.scope.clone());book.install_client_target(&m.f.owner,&m.f.scope,Ok(Some(target.clone()))).unwrap();assert!(BatchQuery::original(&m.f.owner,&m.f.scope,&m.router,target,book,m.f.gate.clone(),&INPUTS,end()).is_err());
    assert!(BatchQuery::original(&m.f.owner,&m.f.scope,&router(),m.target.clone(),m.book.clone(),m.f.gate.clone(),&INPUTS,end()).is_err());
}
#[test]fn ue_batch_protocol_wrong_realm_local_uid_duplicate_or_empty_input_never_admits(){
    let m=Multi::new();for values in [vec![],vec![INPUTS[0],INPUTS[0]],vec![b"7_9".as_slice()],vec![b"[username:alice@other.invalid]".as_slice()]]{assert!(BatchQuery::original(&m.f.owner,&m.f.scope,&m.router,m.target.clone(),m.book.clone(),m.f.gate.clone(),&values,end()).is_err());}
}
#[test]fn ue_batch_protocol_ack_is_not_result_and_wrong_nested_sequence_is_ignored(){
    let mut m=Multi::new();let q=m.query();let mut w=m.begin(q);let p=m.f.swap();m.f.feed(&packet(p.call_id,0,&ack_without_result(payload(&p).fields)));assert!(w.finish().is_none());let p=m.f.swap();assert!(payload(&p).requests.is_empty());m.deliver(&p,w.sequence()+1,&good());assert!(w.finish().is_none());let p=m.f.swap();m.deliver(&p,w.sequence(),&good());assert!(w.finish().unwrap().is_ok());
}
#[test]fn ue_batch_protocol_partial_ambiguous_unsolicited_or_corrupt_result_never_partial_success(){
    for raw in [mapping(&[(b"7_9",b"username",b"alice")]),mapping(&[(b"7_9",b"username",b"alice"),(b"8_1",b"username",b"alice")]),mapping(&[(b"7_9",b"username",b"other"),(b"8_1",b"phone",b"+12345")]),{let mut x=good();x.push(255);x}]{let mut m=Multi::new();let q=m.query();let mut w=m.begin(q);let p=m.f.swap();m.deliver(&p,w.sequence(),&raw);assert!(w.finish().unwrap().is_err());assert!(m.f.scope.is_open());}
}
#[test]fn ue_batch_protocol_cancel_burns_sequence_and_late_reply_cannot_complete_new_query(){
    let mut m=Multi::new();let q=m.query();let w=m.begin(q);let seq=w.sequence();let p=m.f.swap();drop(w);let q=m.query();let mut next=m.begin(q);assert_eq!(next.sequence(),seq+1);m.deliver(&p,seq,&good());assert!(next.finish().is_none());let p=m.f.swap();assert!(!payload(&p).requests.contains_key(&seq));m.deliver(&p,next.sequence(),&good());assert!(next.finish().unwrap().is_ok());
}
#[test]fn ue_batch_protocol_entire_group_and_later_realm_change_veto_staged_success(){
    for corrupt in [false,true]{let mut m=Multi::new();let q=m.query();let mut w=m.begin(q);let p=m.f.swap();let raw=packet(p.call_id,0,&batch_result(payload(&p).fields,w.sequence(),0,&good()));let owner=m.f.owner.clone();let scope=m.f.scope.clone();let gate=m.f.gate.clone();let result=m.f.b.with_alias_group(&owner,&scope,|b,staged|{let e=b.receive_packet(&owner,&scope,&raw,10,staged)?;assert!(w.finish().is_none());if corrupt{b.receive_packet(&owner,&scope,&[1,255],10,staged)?;}else{scope.realm_slot().current(&owner,&scope,&gate).unwrap().retire();}Ok(e)});assert_eq!(result.is_err(),corrupt);assert!(w.finish().unwrap().is_err());}
}
#[test]fn ue_batch_protocol_clipped_deadline_expires_only_read_not_original_connection(){
    let mut m=Multi::new();let q=m.query();let end=Instant::now()+Duration::from_millis(20);let mut w=m.f.b.begin_multi_aid(q,end).unwrap();let p=m.f.swap();std::thread::sleep(end.saturating_duration_since(Instant::now()));m.deliver(&p,w.sequence(),&good());assert_eq!(w.finish().unwrap().unwrap_err(),E::Timeout);assert!(m.f.scope.is_open());
}
#[test]fn ue_batch_protocol_book_retirement_and_shared_budget_fail_without_new_rpc(){
    let mut m=Multi::new();let q=m.query();let full=m.f.scope.reserve_native_rpc(128*1024-m.f.scope.native_rpc_resources().1).unwrap();assert!(m.f.b.begin_multi_aid(q,end()).is_err());drop(full);let q=m.query();m.book.retire();assert!(m.f.b.begin_multi_aid(q,end()).is_err());assert!(m.f.scope.is_open());
}
#[test]fn ue_batch_protocol_abandoned_unencoded_wait_cannot_be_sent_by_later_poll(){
    let mut m=Multi::new();let q=m.query();let w=m.begin(q.clone());w.abandon();let p=m.f.swap();assert!(payload(&p).requests.is_empty());assert!(m.f.b.begin_multi_aid(q,end()).is_err());assert!(m.f.scope.is_open());
}
#[test]fn ue_batch_protocol_detached_actual_packets_hold_data_charge_and_preserve_mixed_work(){
    let mut m=Multi::new();let host=m.f.b.queue_hosting(m.f.owner.clone(),"uid:7_9",STATUS_REGISTER,&registration(),&[]).unwrap();let q=m.query();let w=m.begin(q);let mut p=m.f.swap();let bytes=std::mem::take(&mut p.packets);drop(w);let next=m.f.swap();assert_eq!(payload(&next).requests.keys().copied().collect::<Vec<_>>(),[host]);m.f.b.close();drop(next);drop(p);assert!(m.f.scope.native_rpc_resources().1>0);drop(bytes);assert_eq!(m.f.scope.native_rpc_resources(),(0,0));
}
