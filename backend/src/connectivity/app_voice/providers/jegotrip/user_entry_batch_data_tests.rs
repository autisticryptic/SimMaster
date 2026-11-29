//! Actions-only original binary codec + resource-accounting DATA tests.
//! No socket, realm grant, actor submission, HTTP or group WRITE is exercised.
use crate::connectivity::app_voice::providers::jegotrip::{
    rpc_pending::RpcConnectionScope, rpc_stream::{Reader, RpcProperty, Writer, MAX_STREAM_BYTES},
    user_entry_data::{self as d, batch::{BatchAidData, BatchDataError as E}, Aid, AidKind},
};
use std::sync::Arc;
type Triple<'a> = (&'a [u8], &'a [u8], &'a [u8]);
fn aid(kind: AidKind, value: &[u8]) -> Aid<'_> { Aid::original(kind,value).unwrap() }
fn inputs() -> [Aid<'static>;2] { [aid(AidKind::Username,b"fixture-user"),aid(AidKind::Phone,b"+12345")] }
fn response(yes: bool, entries: &[(&[u8],&[u8],&[u8])], reason: &[u8], footer: &[RpcProperty<'_>]) -> Vec<u8> {
    let mut w=Writer::new();w.boolean(yes).unwrap();w.u32(entries.len() as u32).unwrap();
    for &(uid,kind,value) in entries {w.bytes(uid).unwrap();w.bytes(kind).unwrap();w.bytes(value).unwrap();}
    w.bytes(reason).unwrap();if !footer.is_empty(){w.properties(footer).unwrap();}w.finish().expose_to_transport().to_vec()
}
fn complete_bytes() -> Vec<u8> { response(true,&[(b"007_9",b"username",b"fixture-user"),(b"8_1",b"phone",b"+12345")],b"",&[]) }
#[test]
fn batch_aid_data_measured_single_set_matches_original_codec_and_order(){
    let scope=RpcConnectionScope::fresh();let values=[aid(AidKind::Username,b"a"),aid(AidKind::Phone,b"1234"),aid(AidKind::Phone,b"123"),aid(AidKind::Email,b"a@b.invalid")];
    let p=BatchAidData::capture(&scope,&values).unwrap();let bytes=p.arguments().unwrap();
    assert_eq!(bytes.expose_to_transport(),d::encode_aid_to_uid(&values).unwrap().expose_to_transport());assert_eq!(bytes.allocated_capacity(),bytes.expose_to_transport().len());
    let mut r=Reader::versioned(bytes.expose_to_transport()).unwrap();assert_eq!(r.u32().unwrap(),4);
    for (kind,value) in [(b"email".as_slice(),b"a@b.invalid".as_slice()),(b"phone",b"123"),(b"phone",b"1234"),(b"username",b"a")] {assert_eq!(r.bytes().unwrap(),kind);assert_eq!(r.bytes().unwrap(),value);}
    r.finish().unwrap();drop(p);assert_eq!(scope.native_rpc_resources(),(0,0));
}
#[test]
fn batch_aid_data_empty_duplicate_uid_and_oversize_inputs_never_reserve(){
    let scope=RpcConnectionScope::fresh();let a=inputs()[0];
    for values in [vec![],vec![a,a],vec![aid(AidKind::Uid,b"7_9")],vec![a;129]] {assert_eq!(BatchAidData::capture(&scope,&values).unwrap_err(),E::InvalidRequest);assert_eq!(scope.native_rpc_resources(),(0,0));}
}
#[test]
fn batch_aid_data_same_value_different_kind_requires_both_pairs(){
    let scope=RpcConnectionScope::fresh();let values=[aid(AidKind::Phone,b"123"),aid(AidKind::Username,b"123")];let p=BatchAidData::capture(&scope,&values).unwrap();
    let raw=response(true,&[(b"1_2",b"username",b"123"),(b"2_3",b"phone",b"123")],b"",&[]);let result=p.complete(0,&raw).unwrap();
    assert_eq!(result.count_for(&p),Some(2));assert_eq!(result.uid_for(&p,values[0]),Some(b"2_3".as_slice()));assert_eq!(result.uid_for(&p,values[1]),Some(b"1_2".as_slice()));
    assert_eq!(result.uid_for(&p,aid(AidKind::Phone,b"124")),None);drop(result);drop(p);assert_eq!(scope.native_rpc_resources(),(0,0));
}
#[test]
fn batch_aid_data_full_mapping_accepts_both_wire_orders_and_preserves_uid_spelling(){
    for reverse in [false,true] {let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();
        let mut entries=vec![(b"007_9".as_slice(),b"username".as_slice(),b"fixture-user".as_slice()),(b"8_1",b"phone",b"+12345")];if reverse{entries.reverse();}
        let result=p.complete(0,&response(true,&entries,b"",&[])).unwrap();assert_eq!(result.count_for(&p),Some(2));assert_eq!(result.uid_for(&p,inputs()[0]),Some(b"007_9".as_slice()));assert_eq!(result.uid_for(&p,inputs()[1]),Some(b"8_1".as_slice()));
    }
}
#[test]
fn batch_aid_data_missing_and_separate_singleton_replies_never_accumulate(){
    let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();let baseline=scope.native_rpc_resources();
    for entries in [vec![],vec![(b"7_9".as_slice(),b"username".as_slice(),b"fixture-user".as_slice())],vec![(b"8_1".as_slice(),b"phone".as_slice(),b"+12345".as_slice())]] {
        assert_eq!(p.complete(0,&response(true,&entries,b"",&[])).unwrap_err(),E::Incomplete);assert_eq!(scope.native_rpc_resources(),baseline);
    }
    assert_eq!(p.complete(0,&complete_bytes()).unwrap().count_for(&p),Some(2));
}
#[test]
fn batch_aid_data_unsolicited_extra_or_wrong_kind_fails_entire_response(){
    let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();let baseline=scope.native_rpc_resources();
    let cases: [Vec<Triple<'_>>;3] = [vec![(b"7_9",b"username",b"other"),(b"8_1",b"phone",b"+12345")],vec![(b"7_9",b"username",b"fixture-user"),(b"8_1",b"phone",b"+12345"),(b"9_1",b"username",b"extra")],vec![(b"7_9",b"uid",b"7_9")]];
    for entries in cases {
        assert_eq!(p.complete(0,&response(true,&entries,b"",&[])).unwrap_err(),E::Unrequested);assert_eq!(scope.native_rpc_resources(),baseline);
    }
}
#[test]
fn batch_aid_data_duplicate_uid_is_not_collision_resolution_or_last_wins(){
    let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();let baseline=scope.native_rpc_resources();
    let raw=response(true,&[(b"7_9",b"username",b"fixture-user"),(b"7_9",b"phone",b"+12345")],b"",&[]);assert_eq!(p.complete(0,&raw).unwrap_err(),E::Protocol);assert_eq!(scope.native_rpc_resources(),baseline);
}
#[test]
fn batch_aid_data_multiple_uids_for_one_pair_are_ambiguous_not_complete(){
    let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();let baseline=scope.native_rpc_resources();
    for extra in [false,true] {let mut rows=vec![(b"7_9".as_slice(),b"username".as_slice(),b"fixture-user".as_slice()),(b"8_1",b"username",b"fixture-user")];if extra{rows.push((b"9_1",b"phone",b"+12345"));}
        assert_eq!(p.complete(0,&response(true,&rows,b"",&[])).unwrap_err(),E::Ambiguous);assert_eq!(scope.native_rpc_resources(),baseline);
    }
}
#[test]
fn batch_aid_data_false_nonzero_code_and_reason_never_export_partial_rows(){
    let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();let baseline=scope.native_rpc_resources();let raw=complete_bytes();
    assert_eq!(p.complete(65537,&raw).unwrap_err(),E::Rejected);
    let rows=[(b"007_9".as_slice(),b"username".as_slice(),b"fixture-user".as_slice()),(b"8_1",b"phone",b"+12345")];
    for (yes,reason) in [(false,b"".as_slice()),(true,b"private remote error")] {assert_eq!(p.complete(0,&response(yes,&rows,reason,&[])).unwrap_err(),E::Rejected);assert_eq!(scope.native_rpc_resources(),baseline);}
}
#[test]
fn batch_aid_data_all_truncations_invalid_marker_bad_boolean_and_trailing_bytes_reject(){
    let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();let baseline=scope.native_rpc_resources();let raw=complete_bytes();
    for len in 0..raw.len() {assert_eq!(p.complete(0,&raw[..len]).unwrap_err(),E::Protocol);assert_eq!(scope.native_rpc_resources(),baseline);}
    for mode in 0..3 {let mut bad=raw.clone();match mode {0=>bad[0]=1,1=>bad[1]=2,_=>bad.push(255)}assert_eq!(p.complete(0,&bad).unwrap_err(),E::Protocol);assert_eq!(scope.native_rpc_resources(),baseline);}
}
#[test]
fn batch_aid_data_invalid_uid_kind_or_value_is_not_silently_omitted(){
    let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();
    for (uid,kind,value) in [(b"7_0".as_slice(),b"username".as_slice(),b"fixture-user".as_slice()),(b"7_9",b"unknown",b"fixture-user"),(b"7_9",b"phone",b"x23")] {
        assert_eq!(p.complete(0,&response(true,&[(uid,kind,value)],b"",&[])).unwrap_err(),E::Protocol);
    }
}
#[test]
fn batch_aid_data_entire_optional_footer_is_validated_not_converted_to_authority(){
    let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();let baseline=scope.native_rpc_resources();let mut raw=complete_bytes();
    let fields=[RpcProperty{key:b"Arc.Realm",value:b"untrusted.invalid"},RpcProperty{key:b"token",value:b"not-auth"}];let mut footer=Writer::new();footer.properties(&fields).unwrap();raw.extend_from_slice(&footer.finish().expose_to_transport()[1..]);
    let result=p.complete(0,&raw).unwrap();assert_eq!(result.count_for(&p),Some(2));drop(result);assert_eq!(scope.native_rpc_resources(),baseline);
    let mut duplicate=complete_bytes();let mut w=Writer::new();w.u32(2).unwrap();for _ in 0..2{w.bytes(b"x").unwrap();w.bytes(b"y").unwrap();}duplicate.extend_from_slice(&w.finish().expose_to_transport()[1..]);assert_eq!(p.complete(0,&duplicate).unwrap_err(),E::Protocol);
}
#[test]
fn batch_aid_data_input_and_result_bytes_are_owned_not_borrowed_after_return(){
    let scope=RpcConnectionScope::fresh();let mut value=b"private-user".to_vec();let p=BatchAidData::capture(&scope,&[aid(AidKind::Username,&value)]).unwrap();value.fill(b'x');
    let original=aid(AidKind::Username,b"private-user");assert_eq!(p.arguments().unwrap().expose_to_transport(),d::encode_aid_to_uid(&[original]).unwrap().expose_to_transport());
    let mut raw=response(true,&[(b"0007_9",b"username",b"private-user")],b"",&[]);let result=p.complete(0,&raw).unwrap();raw.fill(0);
    assert_eq!(result.uid_for(&p,original),Some(b"0007_9".as_slice()));let debug=format!("{p:?} {result:?}");for secret in ["private-user","0007_9"]{assert!(!debug.contains(secret));}
}
#[test]
fn batch_aid_data_equal_inputs_cannot_rebind_complete_map_to_another_preparation(){
    let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();let same=BatchAidData::capture(&scope,&inputs()).unwrap();let foreign=BatchAidData::capture(&RpcConnectionScope::fresh(),&inputs()).unwrap();let result=p.complete(0,&complete_bytes()).unwrap();
    let clone=Arc::clone(&p);assert_eq!(result.count_for(&clone),Some(2));for other in [&same,&foreign] {assert_eq!(result.count_for(other),None);assert_eq!(result.uid_for(other,inputs()[0]),None);}
}
#[test]
fn batch_aid_data_128_pairs_complete_once_and_129_reply_entries_are_rejected(){
    let scope=RpcConnectionScope::fresh();let values=(0..128).map(|i|format!("user{i}").into_bytes()).collect::<Vec<_>>();let uids=(0..128).map(|i|format!("{i}_1").into_bytes()).collect::<Vec<_>>();let aids=values.iter().map(|v|aid(AidKind::Username,v)).collect::<Vec<_>>();let p=BatchAidData::capture(&scope,&aids).unwrap();
    let rows=values.iter().zip(&uids).rev().map(|(v,u)|(u.as_slice(),b"username".as_slice(),v.as_slice())).collect::<Vec<_>>();let result=p.complete(0,&response(true,&rows,b"",&[])).unwrap();assert_eq!(result.count_for(&p),Some(128));
    for (i,a) in aids.iter().enumerate(){assert_eq!(result.uid_for(&p,*a),Some(uids[i].as_slice()));}drop(result);
    let mut too_many=rows;too_many.push((b"128_1",b"username",b"extra"));assert_eq!(p.complete(0,&response(true,&too_many,b"",&[])).unwrap_err(),E::Protocol);
}
#[test]
fn batch_aid_data_nested_argument_bound_and_shared_byte_capacity_are_not_expanded(){
    let scope=RpcConnectionScope::fresh();let values=(0..128).map(|i|format!("{:0>512}",i+100).into_bytes()).collect::<Vec<_>>();let aids=values.iter().map(|v|aid(AidKind::Phone,v)).collect::<Vec<_>>();assert_eq!(BatchAidData::capture(&scope,&aids).unwrap_err(),E::Capacity);assert_eq!(scope.native_rpc_resources(),(0,0));
    let full=scope.reserve_native_rpc(MAX_STREAM_BYTES).unwrap();assert_eq!(BatchAidData::capture(&scope,&inputs()).unwrap_err(),E::Capacity);drop(full);assert_eq!(scope.native_rpc_resources(),(0,0));
    let p=BatchAidData::capture(&scope,&inputs()).unwrap();let baseline=scope.native_rpc_resources();let full=scope.reserve_native_rpc(MAX_STREAM_BYTES-baseline.1).unwrap();let occupied=scope.native_rpc_resources();
    assert_eq!(p.complete(0,&complete_bytes()).unwrap_err(),E::Capacity);assert_eq!(scope.native_rpc_resources(),occupied);drop(full);assert_eq!(scope.native_rpc_resources(),baseline);assert_eq!(p.complete(0,&vec![0;MAX_STREAM_BYTES+1]).unwrap_err(),E::Capacity);
}
#[test]
fn batch_aid_data_shared_entry_capacity_refuses_before_decoder_and_refunds_failed_results(){
    let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();let baseline=scope.native_rpc_resources();let mut held=Vec::new();while let Ok(r)=scope.reserve_native_rpc(1){held.push(r);}assert_eq!(scope.native_rpc_resources().0,128);
    assert_eq!(p.complete(0,&complete_bytes()).unwrap_err(),E::Capacity);assert_eq!(BatchAidData::capture(&scope,&inputs()).unwrap_err(),E::Capacity);drop(held);assert_eq!(scope.native_rpc_resources(),baseline);let result=p.complete(0,&complete_bytes()).unwrap();drop(result);assert_eq!(scope.native_rpc_resources(),baseline);
}
#[test]
fn batch_aid_data_close_or_revoke_suppresses_data_but_last_result_owns_original_charge(){
    for revoke in [false,true] {let scope=RpcConnectionScope::fresh();let p=BatchAidData::capture(&scope,&inputs()).unwrap();let result=p.complete(0,&complete_bytes()).unwrap();let held=scope.native_rpc_resources();assert_eq!(held.0,2);
        if revoke{scope.mark_session_revoked();}else{scope.close();}assert!(p.arguments().is_none());assert_eq!(result.count_for(&p),None);assert_eq!(result.uid_for(&p,inputs()[0]),None);assert_eq!(p.complete(0,&complete_bytes()).unwrap_err(),E::Scope);assert_eq!(BatchAidData::capture(&scope,&inputs()).unwrap_err(),E::Scope);
        drop(p);assert_eq!(scope.native_rpc_resources(),held);drop(result);assert_eq!(scope.native_rpc_resources(),(0,0));
    }
}
