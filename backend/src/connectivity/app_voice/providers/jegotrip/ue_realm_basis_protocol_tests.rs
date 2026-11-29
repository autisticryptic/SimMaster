//! Original codecs/scheduler, synthetic DATA only. DomainName is a negative
//! fence, NOT an effective Arc.Realm value, generation, or membership grant.
use super::*;
const CHANGED: &[u8] = b"changed.invalid";
fn login_fields(fields: &[RpcProperty<'_>], preempt: bool) -> Case {
    let (mut f, router, plan) = Case::initial(b"DestEntry");
    f.b.bind_alias_transport(&router).unwrap();
    if preempt {
        use n::native_receiver::{NativeReceiverConfig, NativeReceiverPolicy, NativeReceiverSetup};
        let policy=NativeReceiverPolicy::capture(&NativeReceiverConfig{direct_domains:None,invite_notifications:None,im_messages:None}).unwrap();
        f.b.arm_native_receivers(NativeReceiverSetup::capture(policy,true,None).unwrap()).unwrap();
    }
    let binding=n::ue_alias_login::AliasLogin::capture(&f.owner,&f.scope,&plan,&router,f.gate.clone(),&inputs()).unwrap();
    let binding=if preempt{binding.with_preempt(Duration::from_secs(3)).unwrap()}else{binding};
    let call=f.b.prepare_bound_alias_login(binding,inputs(),&[]).unwrap();
    let mut w=Writer::new();w.boolean(true).unwrap();w.bytes(b"7_9").unwrap();w.bytes(b"fixture-auth").unwrap();w.properties(fields).unwrap();w.bytes(b"").unwrap();
    let raw=packet(call.call_id,0,w.finish().expose_to_transport());
    if preempt && fields.iter().any(|p|p.key==b"DomainName"&&p.value!=inputs().domain_name) {
        assert!(f.b.on_plaintext_packet(&f.owner,&f.scope,&raw,1).is_err());
        assert!(!f.scope.is_open());
    } else { f.feed(&raw); if preempt{f.b.configure_native_receivers(77).unwrap();}else{f.b.configure(77,None).unwrap();} }
    f
}
fn patch(call:&OwnedCallPackets, fields:&[RpcProperty<'_>], result:Option<(i32,&[u8])>, footer:&[RpcProperty<'_>])->Vec<u8>{
    let sent=payload(call).fields;let mut w=Writer::new();w.boolean(true).unwrap();
    for v in [81,1,1,sent[0],sent[1],sent[2]]{w.u32(v).unwrap();}
    w.u32(0).unwrap();w.u32(u32::from(result.is_some())).unwrap();
    if let Some((seq,bytes))=result{w.i32(seq).unwrap();w.u32(0).unwrap();w.bytes(bytes).unwrap();}
    w.properties(fields).unwrap();w.bytes(b"").unwrap();
    if !footer.is_empty(){w.properties(footer).unwrap();}
    packet(call.call_id,0,w.finish().expose_to_transport())
}
fn changed()->[RpcProperty<'static>;1]{[RpcProperty{key:b"DomainName",value:CHANGED}]}
fn send_patch(f:&mut Case,fields:&[RpcProperty<'_>]){let call=f.swap();f.feed(&patch(&call,fields,None,&[]));}
#[test]
fn ue_realm_basis_login_absent_or_exact_retains_read_but_different_empty_or_opaque_retires(){
    for value in [None,Some(inputs().domain_name),Some(CHANGED),Some(b"".as_slice()),Some(b"ENC(opaque)".as_slice())]{
        let fields=value.map(|v|vec![RpcProperty{key:b"DomainName",value:v}]).unwrap_or_default();let mut f=login_fields(&fields,false);
        if value.is_none()||value==Some(inputs().domain_name){let old=f.read(&single());assert_eq!(f.fresh(&old),Some(true));}
        else{assert!(f.b.begin_ue_alias_read(&f.owner,&f.scope,end()).is_err());assert!(f.scope.is_open());assert_eq!(f.cached(),None);}
    }
}
#[test]
fn ue_realm_basis_swap_absent_exact_and_unrelated_keys_do_not_renew_or_invalidate(){
    let mut f=Case::new();let old=f.read(&single());
    for fields in [vec![],vec![RpcProperty{key:b"DomainName",value:inputs().domain_name}],vec![RpcProperty{key:b"Arc.Realm",value:CHANGED}],vec![RpcProperty{key:b"domainname",value:CHANGED}]]{
        send_patch(&mut f,&fields);assert_eq!(f.fresh(&old),Some(true));assert_eq!(f.cached(),Some(true));
    }
    let call=f.swap();f.feed(&patch(&call,&[],None,&changed()));assert_eq!(f.fresh(&old),Some(true),"footer is not the config patch");
}
#[test]
fn ue_realm_basis_change_retires_full_cache_and_same_value_aba_never_rearms(){
    let mut f=Case::new();let old=f.read(&single());send_patch(&mut f,&changed());assert_eq!(f.fresh(&old),None);assert_eq!(f.cached(),None);
    for value in [inputs().domain_name,CHANGED,inputs().domain_name]{send_patch(&mut f,&[RpcProperty{key:b"DomainName",value}]);assert!(f.b.begin_ue_alias_read(&f.owner,&f.scope,end()).is_err());assert_eq!(f.fresh(&old),None);}
    assert!(f.scope.is_open());let last=f.swap();assert!(payload(&last).requests.is_empty());
}
#[test]
fn ue_realm_basis_pending_late_full_reply_and_new_manual_read_cannot_use_retired_source(){
    let mut f=Case::new();let wait=f.begin();let first=f.swap();send_patch(&mut f,&changed());
    assert!(wait.outcome().unwrap().is_err());f.feed(&patch(&first,&[],Some((wait.sequence(),&single())),&[]));assert_eq!(f.fresh(&wait),None);assert_eq!(f.cached(),None);
    assert!(payload(&f.swap()).requests.is_empty());assert!(f.b.begin_ue_alias_read(&f.owner,&f.scope,end()).is_err());
}
#[test]
fn ue_realm_basis_same_response_change_precedes_alias_result_publication(){
    let mut f=Case::new();let wait=f.begin();let call=f.swap();f.feed(&patch(&call,&changed(),Some((wait.sequence(),&single())),&[]));
    assert_eq!(f.fresh(&wait),None);assert_eq!(wait.observed_count(&f.owner,&f.scope),None);assert_eq!(f.cached(),None);assert!(f.scope.is_open());
}
#[test]
fn ue_realm_basis_both_coalesced_group_orders_discard_staged_alias_rows(){
    for before in [false,true]{let mut f=Case::new();let wait=f.begin();let result=f.swap();let config=f.swap();
        let a=patch(&result,&[],Some((wait.sequence(),&single())),&[]);let b=patch(&config,&changed(),None,&[]);let who=f.owner.clone();let scope=f.scope.clone();
        f.b.with_alias_group(&who,&scope,|backend,staged|{let mut events=Vec::new();for bytes in if before{[&b,&a]}else{[&a,&b]}{events.extend(backend.receive_packet(&who,&scope,bytes,20,staged)?);}assert_eq!(wait.observed_count(&who,&scope),None);Ok(events)}).unwrap();
        assert_eq!(f.fresh(&wait),None);assert_eq!(f.cached(),None);
    }
}
#[test]
fn ue_realm_basis_unmatched_id_foreign_scope_or_owner_cannot_change_original(){
    let mut f=Case::new();let old=f.read(&single());let call=f.swap();let raw=patch(&call,&changed(),None,&[]);
    assert!(f.b.on_plaintext_packet(&who(),&f.scope,&raw,10).unwrap().is_empty());assert!(f.b.on_plaintext_packet(&f.owner,&RpcConnectionScope::fresh(),&raw,10).unwrap().is_empty());assert_eq!(f.fresh(&old),Some(true));
    f.feed(&patch(&call,&[],None,&[]));assert_eq!(f.fresh(&old),Some(true));f.feed(&raw);assert_eq!(f.fresh(&old),Some(true),"consumed outer id is not another config event");
}
#[test]
fn ue_realm_basis_invalid_tail_or_epoch_closes_without_installing_rows(){
    for tail in [false,true]{let mut f=Case::new();let wait=f.begin();let call=f.swap();let mut raw=patch(&call,&changed(),Some((wait.sequence(),&single())),&[]);
        let r=n::rpc_envelope::decode_reply(&raw[1..]).unwrap();let mut bytes=r.result_stream.to_vec();assert_eq!(&bytes[..2],&[0,1]);assert_eq!(&bytes[2..6],&81u32.to_be_bytes());if tail{bytes.push(255);}else{bytes[2..6].fill(0);}raw=packet(call.call_id,0,&bytes);
        let result=f.b.on_plaintext_packet(&f.owner,&f.scope,&raw,10);
        if tail{assert!(result.unwrap().iter().any(|e|matches!(e,OfflineEvent::Callback(c) if matches!(c.callback,n::controller::Callback::Failure(_)))));}else{assert!(result.is_err());}
        assert!(!f.scope.is_open());assert_eq!(f.fresh(&wait),None);
    }
}
#[test]
fn ue_realm_basis_retired_preempt_receipt_vetoes_retained_packet_without_early_refund(){
    let mut f=login_fields(&[],true);let mut w=Writer::versioned().unwrap();w.bytes(b"User.RelationPreempt").unwrap();w.properties(&[RpcProperty{key:b"RelationType",value:b"username"},RpcProperty{key:b"RelationId",value:PAIR}]).unwrap();w.bytes(b"").unwrap();
    let req=n::rpc_envelope::encode_request(1,&[RpcProperty{key:b"id",value:b"MessageReceiver"},RpcProperty{key:b"__magic",value:b"basis-receipt"}],b"recvOnlineMessage.MessageReceiver.Client",w.finish().expose_to_transport()).unwrap();let mut raw=vec![0];raw.extend_from_slice(req.expose_to_transport());
    let mut events=f.feed(&raw);assert_eq!(events.len(),1);let OfflineEvent::Outgoing(mut reply)=events.remove(0)else{panic!("expected original semantic reply")};
    let packets=std::mem::take(&mut reply.packets);assert!(packets[0].group_event_packet_current(Instant::now()));send_patch(&mut f,&changed());
    assert!(!packets[0].group_event_packet_current(Instant::now()));f.b.close();drop(reply);assert!(f.scope.native_rpc_resources().1>0);drop(packets);assert_eq!(f.scope.native_rpc_resources(),(0,0));
}
#[test]
fn ue_realm_basis_mismatched_login_never_activates_preempt_on_retired_source(){
    let f=login_fields(&changed(),true);assert!(!f.scope.is_open());assert_eq!(f.cached(),None);assert_eq!(f.scope.native_rpc_resources(),(0,0));
}
#[test]
fn ue_realm_basis_old_packet_and_observation_cannot_transfer_to_equal_new_context(){
    let mut old=Case::new();let wait=old.begin();let mut call=old.swap();let packets=std::mem::take(&mut call.packets);send_patch(&mut old,&changed());old.b.close();drop(call);
    assert!(old.scope.native_rpc_resources().1>0);let mut fresh=Case::new();let now=fresh.read(&single());assert_eq!(fresh.fresh(&now),Some(true));assert_eq!(wait.observed_pair(&fresh.owner,&fresh.scope,b"username",PAIR),None);
    drop(wait);drop(packets);assert_eq!(old.scope.native_rpc_resources(),(0,0));
}
