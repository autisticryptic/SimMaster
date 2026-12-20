use super::*;
use crate::connectivity::app_voice::providers::jegotrip::{rpc_stream::Writer, session::HostingSession, tests::imported};
#[path = "im_data_tests.rs"]
mod im_data;

fn owner() -> AttemptOwner {
    let mut s = HostingSession::new("line-a".into()); s.import(imported(), 100).unwrap(); s.begin_login(100).unwrap()
}
fn arguments(kind: &[u8], properties: &[RpcProperty<'_>], body: &[u8]) -> RpcBytes {
    let mut w = Writer::versioned().unwrap(); w.bytes(kind).unwrap(); w.properties(properties).unwrap(); w.bytes(body).unwrap(); w.finish()
}
fn dispatcher(owner: AttemptOwner, scope: RpcConnectionScope) -> IncomingDispatcher {
    IncomingDispatcher::for_arc_session(owner, scope, IncomingBinding { object_id: b"#fixture-incoming", domain: b"fixture-domain",
        receiver_kind: b"fixture.registered.message-kind" }).unwrap()
}

fn gateway_arguments(fields: &[RpcProperty<'_>], text: &[u8]) -> RpcBytes {
    let mut writer = Writer::versioned().unwrap();
    writer.properties(fields).unwrap();
    writer.bytes(text).unwrap();
    writer.bytes(&[0x80, 0, 0xff]).unwrap();
    writer.finish()
}

#[test]
fn gateway_stream_delivers_only_text_to_the_current_sms_binding() {
    let original = owner();
    let scope = RpcConnectionScope::fresh();
    let receiver = IncomingDispatcher::for_arc_session(original.clone(), scope.clone(), IncomingBinding {
        object_id: b"#fixture-incoming", domain: b"fixture-domain", receiver_kind: b"Sip.Request",
    }).unwrap();
    let raw = gateway_arguments(&[
        RpcProperty {key:b"MtcSmgwMessageFromKey",value:b"sender"},
        RpcProperty {key:b"MtcSmgwMessageKey",value:"离线通知".as_bytes()},
    ], b"");
    let request = RpcRequest { call_id: 3, method: ONLINE_MESSAGE_METHOD.as_bytes(), arguments: raw.expose_to_transport(),
        metadata: vec![RpcProperty {key:b"id",value:b"#fixture-incoming"},RpcProperty {key:b"domain",value:b"fixture-domain"}] };
    let message = receiver.on_direct_request(&original, &scope, &request).unwrap().unwrap();
    assert_eq!(message.body, "离线通知".as_bytes());
    assert_eq!(message.from.as_deref(), Some(b"sender".as_slice()));
    assert!(dispatcher(original.clone(),scope.clone()).on_direct_request(&original,&scope,&request).unwrap().is_none());
    scope.close();
    assert!(receiver.on_direct_request(&original, &scope, &request).unwrap().is_none());
}

#[test]
fn sms_headers_fold_ascii_only_for_gateway_keys_and_reject_ambiguous_maps() {
    let fields = [
        RpcProperty { key: b"mtcSMGWmessageFROMkey", value: b"sender" },
        RpcProperty { key: b"MTCSMGWMESSAGEKEY", value: b"notice" },
        RpcProperty { key: b"sip.message.TIME", value: b"1700000000123" },
        RpcProperty { key: b"sip.messagegw.oid", value: b"ignored" },
    ];
    for raw in [arguments(b"Sip.Request", &fields, b""), gateway_arguments(&fields, b"")] {
        let sms = decode_online_message(raw.expose_to_transport()).unwrap();
        assert_eq!(sms.body, b"notice");
        assert!(sms.properties.iter().any(|p| p.key == b"Sip.Message.From" && p.value == b"sender"));
        assert!(sms.properties.iter().any(|p| p.key == b"Sip.Message.Time" && p.value == fields[2].value));
        assert!(sms.properties.contains(&fields[3]));
    }
    let tagged = arguments(b"Sip.Request", &[RpcProperty { key: b"sip.message.from", value: b"sender" }], b"ordinary");
    assert_eq!(decode_online_message(tagged.expose_to_transport()).unwrap().properties[0].key, b"Sip.Message.From");
    let chat = arguments(b"fixture.im", &fields, b"original");
    let msg = decode_online_message(chat.expose_to_transport()).unwrap();
    assert!(fields.iter().all(|p| msg.properties.contains(p)));
    assert_eq!(msg.body, b"original");
    for duplicate in [
        RpcProperty { key: b"MtcSmgwMessageFromKey", value: b"sender" },
        RpcProperty { key: b"MtcSmgwMessageKey", value: b"other" },
        RpcProperty { key: b"Sip.Message.Time", value: b"1700000000123" },
        RpcProperty { key: b"SIP.MESSAGE.FROM", value: b"other" },
    ] {
        let mut ambiguous = fields.to_vec();
        ambiguous.push(duplicate);
        for raw in [arguments(b"Sip.Request", &ambiguous, b""), gateway_arguments(&ambiguous, b"")] {
            assert!(decode_online_message(raw.expose_to_transport()).is_err());
        }
    }
}

#[test]
fn tagged_gateway_properties_work_with_no_opaque_tail_and_do_not_reclassify_im() {
    let sender = RpcProperty { key: b"MtcSmgwMessageFromKey", value: b"sender" };
    let text = RpcProperty { key: b"MtcSmgwMessageKey", value: "短信通知".as_bytes() };
    let standard = RpcProperty { key: b"Sip.Message.From", value: b"sender" };
    for (fields, body) in [
        (vec![sender, text], b"".as_slice()), (vec![sender], text.value),
        (vec![standard, text], b""), (vec![standard, sender, text], text.value),
    ] {
        let packet = arguments(b"Sip.Request", &fields, body);
        let message = decode_online_message(packet.expose_to_transport()).unwrap();
        assert_eq!(message.body, text.value);
        assert_eq!(message.properties.iter().find(|p| p.key == standard.key).unwrap().value, sender.value);
        let mut truncated = packet.expose_to_transport().to_vec();
        truncated.extend_from_slice(&[0, 0, 0, 1]);
        assert!(decode_online_message(&truncated).is_err());
        truncated.push(0xff);
        assert_eq!(decode_online_message(&truncated).unwrap().body, text.value);
    }
    for (fields, body) in [
        (vec![sender, text], b"conflict".as_slice()),
        (vec![sender, text, RpcProperty { key: standard.key, value: b"other" }], b""),
        (vec![sender, text, RpcProperty { key: b"Sip.Message.Time", value: b"-1" }], b""),
        (vec![text], b""), (vec![sender], b""), (vec![sender], &[0xff]),
    ] {
        let packet = arguments(b"Sip.Request", &fields, body);
        assert!(decode_online_message(packet.expose_to_transport()).is_err());
    }
    let other = arguments(b"fixture.im", &[sender, text], b"original");
    let message = decode_online_message(other.expose_to_transport()).unwrap();
    assert_eq!(message.receiver_kind, b"fixture.im");
    assert_eq!(message.body, b"original");
    assert!(!message.properties.iter().any(|p| p.key == standard.key));
}

#[test]
fn untagged_sms_requires_unique_gateway_fields_and_a_complete_stream() {
    let sender = RpcProperty {key:b"Sip.Message.From",value:b"sender"};
    let message = gateway_arguments(&[sender], b"text");
    let bytes = message.expose_to_transport();
    assert_eq!(decode_online_message(bytes).unwrap().body, b"text");
    for length in 0..bytes.len() { assert!(decode_online_message(&bytes[..length]).is_err(), "length {length}"); }
    let mut trailing = bytes.to_vec(); trailing.push(0);
    assert!(decode_online_message(&trailing).is_err());
    for fields in [
        vec![RpcProperty {key:b"from",value:b"chat"}],
        vec![sender, RpcProperty {key:b"MtcSmgwMessageFromKey",value:b"different"}],
        vec![sender, RpcProperty {key:b"MtcSmgwMessageKey",value:b"different"}],
        vec![sender, RpcProperty {key:b"Sip.Message.Time",value:b"yesterday"}],
    ] {
        assert!(decode_online_message(gateway_arguments(&fields,b"text").expose_to_transport()).is_err());
    }
    assert!(decode_online_message(gateway_arguments(&[sender], &[0xff]).expose_to_transport()).is_err());
}

#[test]
fn online_message_independent_fixture_uses_type_version_kind_properties_and_raw_stream() {
    let bytes = [0, 0, 1, 0, 0, 0, 0, 0, 1, b'k', 0, 0, 0, 0, 0, 0, 0, 2, 0xff, 0];
    let message = decode_online_message(&bytes).unwrap();
    assert_eq!(message.receiver_kind, b"k"); assert!(message.properties.is_empty()); assert_eq!(message.body, &[0xff, 0]);
    assert_eq!(encode_online_message_result(true).unwrap().expose_to_transport(), &[0, 1, 0, 0, 0, 0]);
    assert_eq!(encode_online_message_result(false).unwrap().expose_to_transport(), &[0, 0, 0, 0, 0, 0]);
}

#[test]
fn incoming_parameters_preserve_optional_sender_time_and_unknown_binary_properties() {
    let properties = [RpcProperty { key: b"Sip.Message.From", value: &[0xff, 0] },
        RpcProperty { key: b"Sip.Message.Time", value: b"fixture-opaque-time" },
        RpcProperty { key: b"unknown", value: &[0, 0xff] }];
    let bytes = arguments(b"fixture-kind", &properties, &[0xff, 0, 1]);
    let message = decode_online_message(bytes.expose_to_transport()).unwrap();
    assert_eq!(message.properties.len(), 3);
    for property in properties {
        assert_eq!(message.properties.iter().find(|p| p.key == property.key).unwrap().value, property.value);
    }
    assert_eq!(message.body, &[0xff, 0, 1]);
    assert!(!format!("{message:?}").contains("fixture"));
}

#[test]
fn truncated_trailing_duplicate_wrong_version_and_oversized_fields_are_not_delivered() {
    let bytes = arguments(b"kind", &[], b"body"); let bytes = bytes.expose_to_transport();
    for length in 0..bytes.len() { assert!(decode_online_message(&bytes[..length]).is_err()); }
    let mut trailing = bytes.to_vec(); trailing.push(0); assert_eq!(decode_online_message(&trailing).err(), Some(CodecError::TrailingData));
    let mut version = bytes.to_vec(); version[2] = 2; assert_eq!(decode_online_message(&version).err(), Some(CodecError::UnsupportedVersion));
    let mut duplicate = vec![0, 0, 1, 0, 0, 0, 0, 0, 1, b'k', 0, 0, 0, 2];
    for _ in 0..2 { duplicate.extend_from_slice(&[0, 0, 0, 1, b'p', 0, 0, 0, 0]); }
    assert_eq!(decode_online_message(&duplicate).err(), Some(CodecError::DuplicateKey));
    let large = [0, 0, 1, 0, 0, 0, 1, 0, 1]; assert_eq!(decode_online_message(&large).err(), Some(CodecError::TooLarge));
}

#[test]
fn exact_configured_receiver_and_original_object_domain_are_mandatory() {
    let owner = owner(); let scope = RpcConnectionScope::fresh(); let dispatcher = dispatcher(owner.clone(), scope.clone());
    let bytes = arguments(b"fixture.registered.message-kind", &[RpcProperty { key: b"Sip.Message.From", value: b"sender" }], b"body");
    let metadata = vec![RpcProperty { key: b"id", value: b"#fixture-incoming" }, RpcProperty { key: b"domain", value: b"fixture-domain" },
        RpcProperty { key: b"__magic", value: &[0, 0xff] }];
    let request = RpcRequest { call_id: 1, metadata, method: ONLINE_MESSAGE_METHOD.as_bytes(), arguments: bytes.expose_to_transport() };
    let message = dispatcher.on_direct_request(&owner, &scope, &request).unwrap().unwrap();
    assert_eq!(message.body, b"body"); assert_eq!(message.from, Some(b"sender".to_vec())); assert!(message.time.is_none());
    let mut wrong = request; wrong.metadata[0].value = b"#other";
    assert_eq!(dispatcher.on_direct_request(&owner, &scope, &wrong).err(), Some(CodecError::InvalidField));
    wrong.metadata[0].value = b"#fixture-incoming"; wrong.metadata[1].value = b"other-domain";
    assert_eq!(dispatcher.on_direct_request(&owner, &scope, &wrong).err(), Some(CodecError::InvalidField));
}

#[test]
fn gateway_oid_is_cached_only_inside_the_original_receiver_scope() {
    let original = owner(); let scope = RpcConnectionScope::fresh(); let d = dispatcher(original.clone(), scope.clone());
    assert!(d.latest_gateway_oid().is_none());
    // Native 523EC0 stores Sip.MessageGw.Oid in a module-global; this subset
    // keeps the same value bound to the ORIGINAL receiver scope instead.
    let first_bytes = arguments(b"fixture.registered.message-kind",
        &[RpcProperty { key: b"Sip.MessageGw.Oid", value: b"fixture-gw-1" }], b"one");
    let first = RpcRequest { call_id: 1, metadata: vec![RpcProperty { key: b"id", value: b"#fixture-incoming" },
        RpcProperty { key: b"domain", value: b"fixture-domain" }], method: ONLINE_MESSAGE_METHOD.as_bytes(),
        arguments: first_bytes.expose_to_transport() };
    assert!(d.on_direct_request(&original, &scope, &first).unwrap().is_some());
    assert_eq!(d.latest_gateway_oid().as_deref(), Some(b"fixture-gw-1".as_slice()));
    let second_bytes = arguments(b"fixture.registered.message-kind",
        &[RpcProperty { key: b"Sip.MessageGw.Oid", value: b"fixture-gw-2" }], b"two");
    let second = RpcRequest { call_id: 1, metadata: vec![RpcProperty { key: b"id", value: b"#fixture-incoming" },
        RpcProperty { key: b"domain", value: b"fixture-domain" }], method: ONLINE_MESSAGE_METHOD.as_bytes(),
        arguments: second_bytes.expose_to_transport() };
    assert!(d.on_direct_request(&original, &scope, &second).unwrap().is_some());
    assert_eq!(d.latest_gateway_oid().as_deref(), Some(b"fixture-gw-2".as_slice()));
    // The reference stays opaque: arbitrary bytes are preserved verbatim and are
    // never decoded as text, routed, or treated as a sender/credential.
    let binary_bytes = arguments(b"fixture.registered.message-kind",
        &[RpcProperty { key: b"Sip.MessageGw.Oid", value: &[0xff, 0xfe] }], b"body");
    let binary = RpcRequest { call_id: 1, metadata: vec![RpcProperty { key: b"id", value: b"#fixture-incoming" },
        RpcProperty { key: b"domain", value: b"fixture-domain" }], method: ONLINE_MESSAGE_METHOD.as_bytes(),
        arguments: binary_bytes.expose_to_transport() };
    assert!(d.on_direct_request(&original, &scope, &binary).unwrap().is_some());
    assert_eq!(d.latest_gateway_oid().as_deref(), Some(&[0xff, 0xfe][..]));
    // An empty or oversized value is not truncated or substituted, and it does
    // not silently replace the reference already in scope.
    for bad in [b"".as_slice(), &[0x41u8; MAX_GATEWAY_OID_BYTES + 1][..]] {
        let bytes = arguments(b"fixture.registered.message-kind",
            &[RpcProperty { key: b"Sip.MessageGw.Oid", value: bad }], b"body");
        let bad_request = RpcRequest { call_id: 1, metadata: vec![RpcProperty { key: b"id", value: b"#fixture-incoming" },
            RpcProperty { key: b"domain", value: b"fixture-domain" }], method: ONLINE_MESSAGE_METHOD.as_bytes(),
            arguments: bytes.expose_to_transport() };
        assert!(d.on_direct_request(&original, &scope, &bad_request).unwrap().is_some());
        assert_eq!(d.latest_gateway_oid().as_deref(), Some(&[0xff, 0xfe][..]),
            "an unusable oid must not replace or clear the in-scope reference");
    }
    // A message without the property does not reuse or disturb it either.
    let plain_bytes = arguments(b"fixture.registered.message-kind", &[], b"three");
    let plain = RpcRequest { call_id: 1, metadata: vec![RpcProperty { key: b"id", value: b"#fixture-incoming" },
        RpcProperty { key: b"domain", value: b"fixture-domain" }], method: ONLINE_MESSAGE_METHOD.as_bytes(),
        arguments: plain_bytes.expose_to_transport() };
    assert!(d.on_direct_request(&original, &scope, &plain).unwrap().is_some());
    assert_eq!(d.latest_gateway_oid().as_deref(), Some(&[0xff, 0xfe][..]));
    // The cache never leaves the original scope: a foreign owner/scope sees
    // nothing and stores nothing.
    let observed = d.latest_gateway_oid();
    assert!(d.on_direct_request(&owner(), &scope, &first).unwrap().is_none());
    assert!(d.on_direct_request(&original, &RpcConnectionScope::fresh(), &first).unwrap().is_none());
    assert_eq!(d.latest_gateway_oid(), observed);
    assert!(!format!("{d:?}").contains("fixture"));
}

#[test]
fn missing_receiver_configuration_or_wildcard_is_not_guessed_from_gateway_name() {
    for kind in [b"".as_slice(), b"fixture.*", b"ENC(unresolved)"] {
        assert!(IncomingDispatcher::for_arc_session(owner(), RpcConnectionScope::fresh(), IncomingBinding {
            object_id: b"#fixture", domain: b"fixture-domain", receiver_kind: kind }).is_err());
    }
    let original = owner(); let scope = RpcConnectionScope::fresh(); let d = dispatcher(original.clone(), scope.clone());
    let bytes = arguments(b"other-kind", &[], b"body");
    let request = RpcRequest { call_id: 1, metadata: vec![RpcProperty { key: b"id", value: b"#fixture-incoming" },
        RpcProperty { key: b"domain", value: b"fixture-domain" }], method: ONLINE_MESSAGE_METHOD.as_bytes(), arguments: bytes.expose_to_transport() };
    assert!(d.on_direct_request(&original, &scope, &request).unwrap().is_none());
}

#[test]
fn wrong_scope_unsupported_outbound_method_and_closed_binding_are_checked_before_parsing() {
    let original = owner(); let scope = RpcConnectionScope::fresh(); let d = dispatcher(original.clone(), scope.clone());
    let mut request = RpcRequest { call_id: 1, metadata: vec![], method: ONLINE_MESSAGE_METHOD.as_bytes(), arguments: &[0xff] };
    assert!(d.on_direct_request(&owner(), &scope, &request).unwrap().is_none());
    assert!(d.on_direct_request(&original, &RpcConnectionScope::fresh(), &request).unwrap().is_none());
    request.method = super::super::rpc_arguments::UPDATE_STATUS_METHOD.as_bytes();
    assert!(d.on_direct_request(&original, &scope, &request).unwrap().is_none());
    request.method = b"receiveSipMESSAGE.SipGatewayPub.SipGateway";
    assert!(d.on_direct_request(&original, &scope, &request).unwrap().is_none());
    scope.close(); request.method = ONLINE_MESSAGE_METHOD.as_bytes();
    assert!(d.on_direct_request(&original, &scope, &request).unwrap().is_none());
}

#[test]
fn configured_binding_debug_and_body_never_become_credentials_or_channel_success() {
    let binding = IncomingBinding { object_id: b"fixture-secret-object", domain: b"fixture-secret-domain", receiver_kind: b"fixture-kind" };
    assert!(!format!("{binding:?}").contains("fixture"));
    let dispatcher = IncomingDispatcher::for_arc_session(owner(), RpcConnectionScope::fresh(), binding).unwrap();
    assert!(!format!("{dispatcher:?}").contains("fixture"));
    let empty = arguments(b"kind", &[], b""); assert!(decode_online_message(empty.expose_to_transport()).unwrap().body.is_empty());
}
