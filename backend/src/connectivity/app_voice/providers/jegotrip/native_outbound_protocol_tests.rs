//! Synthetic ARC only. No dial, socket, token import or real targets.
use super::*;
use n::{account_call_test_support::sdp, call_control::DialingCall, media_endpoint::{MediaEndpointPlan, MediaError},
    media_test_support::{CONTENT, ENDPOINT, profile}, native_audio_sdp::PlainAudioOffer,
    native_call_lifecycle::NativeCallLifecycleConfig, rpc_calls::{ACCEPTED_METHOD, RELEASED_METHOD},
    tls_engine::tests::Certificates, transport_actor::RuntimeError};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const TIMER: NativeCallLifecycleConfig = NativeCallLifecycleConfig { session_timer_seconds: 15 };
const TARGET: &str = "+12025550101";
fn local() -> Vec<u8> { sdp("127.0.0.1:5010".parse().unwrap()) }
fn line() -> (AttemptOwner, RpcConnectionScope, OfflineBackend) {
    let (original, scope, mut backend) = prepared_native_control(default_policy());
    let login = backend.prepare_login(ArcLoginInputs { typed_identity: b"username:+12025550100", ..inputs() }, &[]).unwrap();
    backend.on_plaintext_packet(&original, &scope, &login_reply(login.call_id), 0).unwrap();
    backend.configure_native_receivers(17).unwrap();
    (original, scope, backend)
}
fn submit(backend: &mut OfflineBackend) -> (n::arc_protocol::OwnedCallPackets, oneshot::Receiver<Result<DialingCall, RuntimeError>>) {
    let (tx, rx) = oneshot::channel();
    let packets = backend.prepare_create(1, &[], TARGET, &local(), TIMER, Instant::now() + Duration::from_secs(10), tx).unwrap();
    (packets, rx)
}
fn notice(id: u64, properties: &[RpcProperty<'_>]) -> Vec<u8> {
    let mut w = Writer::versioned().unwrap(); w.u64(id).unwrap(); w.properties(properties).unwrap();
    w.finish().expose_to_transport().to_vec()
}
fn created() -> Vec<u8> {
    let mut w = Writer::new(); w.boolean(true).unwrap(); w.u64(CALL_ID).unwrap(); w.u32(0).unwrap();
    w.finish().expose_to_transport().to_vec()
}
fn response(outer: &n::arc_protocol::OwnedCallPackets, status: u32, body: &[u8], notices: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let envelope = decode_request(&outer.packets[0].expose_to_transport()[1..]).unwrap();
    let mut rd = Reader::versioned(envelope.arguments).unwrap(); rd.bytes().unwrap(); rd.bytes().unwrap();
    let batch = n::rpc_batch::read_payload(&mut rd).unwrap();
    let (&seq, create) = batch.requests.iter().next().unwrap();
    assert_eq!(create.method, n::rpc_calls::CREATE_METHOD);
    let mut args = Reader::versioned(create.arguments).unwrap();
    assert_eq!(args.bytes().unwrap(), b"[username:+12025550101@fixture.invalid]");
    assert!(args.properties().unwrap().iter().any(|p| p.key == b"calleeDisplay" && p.value == b"+12025550100"));
    let mut w = Writer::new(); w.boolean(true).unwrap();
    for word in [55, 1, 1, batch.fields[0], batch.fields[1], batch.fields[2]] { w.u32(word).unwrap(); }
    w.u32(notices.len() as u32).unwrap();
    for (index, (method, data)) in notices.iter().enumerate() {
        w.i32(index as i32 + 1).unwrap(); w.bytes(method.as_bytes()).unwrap(); w.bytes(data).unwrap();
        w.properties(&[RpcProperty { key: b"id", value: CALL_OBJECT }]).unwrap();
    }
    w.u32(1).unwrap(); w.i32(seq).unwrap(); w.u32(status).unwrap(); w.bytes(body).unwrap();
    w.properties(&[]).unwrap(); w.bytes(b"").unwrap(); result(outer.call_id, w.finish().expose_to_transport())
}
fn calls(events: Vec<OfflineEvent>) -> Vec<n::call_delivery::IncomingCallDelivery> {
    events.into_iter().filter_map(|e| match e { OfflineEvent::Call(c) => Some(c), _ => None }).collect()
}

#[test]
fn same_batch_answer_precedes_waiter_and_duplicate_cannot_start_a_second_endpoint() {
    let cert = Certificates::generate("DNS:fixture.invalid");
    let profile = profile(&cert.root, "fixture.invalid");
    for (route, routed) in [(ENDPOINT, false), (b"#first:sarc -h 42 -p 98;".as_slice(), true)] {
        let (owner, scope, mut backend) = line();
        let (outer, mut result) = submit(&mut backend);
        let sdp = local();
        let fields = [RpcProperty { key: b"rtpGateway.SDP", value: &sdp }, RpcProperty { key: b"calleeEp", value: route },
            RpcProperty { key: b"rtpGateway.cp", value: CONTENT }];
        let packet = response(&outer, 0, &created(), &[(ACCEPTED_METHOD, notice(CALL_ID, &fields)), (ACCEPTED_METHOD, notice(CALL_ID, &[]))]);
        let events = calls(backend.on_plaintext_packet(&owner, &scope, &packet, 2).unwrap());
        assert_eq!(events.len(), 2);
        let ticket = events[0].control_ticket().unwrap();
        assert!(ticket.outbound() && ticket.is_live() && !ticket.answered_elsewhere());
        assert!(events[1].control_ticket().is_none());
        assert!(backend.complete_call(events[0].ticket(), true, &[]).unwrap().is_some());
        assert!(ticket.deliver_answer(&events[0]));
        assert!(!ticket.deliver_answer(&events[0]));
        assert!(result.try_recv().is_err());
        assert!(backend.publish_create(Instant::now()).is_none());
        let mut call = result.try_recv().unwrap().unwrap();
        assert!(ticket.same_call(&call.ticket));
        assert!(backend.prepare_call(ticket, CallOperation::Accept, &[]).is_err());
        let answer = call.answer.try_recv().unwrap();
        let offer = PlainAudioOffer::trunk(&sdp, true).unwrap();
        let (plan, _) = MediaEndpointPlan::for_remote_answer(&answer, ticket, &offer, profile.clone(), routed).unwrap();
        assert_eq!(plan.is_mpath(), !routed);
        assert_eq!(MediaEndpointPlan::for_remote_answer(&answer, ticket, &offer, profile.clone(), routed).err(), Some(MediaError::AlreadyStarted));
        let released = request(93, RELEASED_METHOD.as_bytes(), &notice(CALL_ID, &[]), CALL_OBJECT, None, None);
        backend.on_plaintext_packet(&owner, &scope, &released, 3).unwrap();
        assert!(!plan.live() && ticket.remote_released() && answer.properties_for(ticket).is_none());
        assert!(scope.is_open());
    }
}

#[test]
fn direct_answer_is_bound_to_one_line_and_cannot_change_the_offered_codec() {
    let (a, sa, mut first) = line(); let (b, sb, mut second) = line();
    let (outer, mut ra) = submit(&mut first); let (other, mut rb) = submit(&mut second);
    let packet = response(&outer, 0, &created(), &[]);
    assert!(second.on_plaintext_packet(&a, &sa, &packet, 2).unwrap().is_empty());
    first.on_plaintext_packet(&a, &sa, &packet, 2).unwrap();
    second.on_plaintext_packet(&b, &sb, &response(&other, 0, &created(), &[]), 2).unwrap();
    first.publish_create(Instant::now()); second.publish_create(Instant::now());
    let mut one = ra.try_recv().unwrap().unwrap(); let mut two = rb.try_recv().unwrap().unwrap();
    let changed = String::from_utf8(local()).unwrap().replace("AVP 0", "AVP 8").replace("0 PCMU", "8 PCMA");
    let args = notice(CALL_ID, &[RpcProperty { key: b"RseEx.SDP", value: changed.as_bytes() }]);
    let packet = request(95, ACCEPTED_METHOD.as_bytes(), &args, CALL_OBJECT, None, None);
    let events = calls(first.on_plaintext_packet(&a, &sa, &packet, 3).unwrap());
    assert!(!two.ticket.deliver_answer(&events[0]));
    assert!(one.ticket.deliver_answer(&events[0]));
    let answer = one.answer.try_recv().unwrap();
    assert!(answer.properties_for(&two.ticket).is_none());
    assert_eq!(PlainAudioOffer::trunk(&local(), true).unwrap().remote_answer(&answer, &one.ticket).err(), Some(MediaError::Configuration));
    assert!(two.answer.try_recv().is_err());
    assert!(second.prepare_call(&two.ticket, CallOperation::Release, &[]).is_ok());
    assert!(second.prepare_call(&two.ticket, CallOperation::Release, &[]).is_err());
    assert!(one.ticket.is_live() && !two.ticket.is_live());
}

#[test]
fn rejection_timeout_and_malformed_result_never_create_a_call_from_an_answer_or_retry() {
    for (status, bytes, expected) in [(403, vec![], RuntimeError::CallRejected), (0, vec![0,1], RuntimeError::Protocol),
        (0, created(), RuntimeError::Timeout)] {
        let (owner, scope, mut backend) = line(); let (outer, mut rx) = submit(&mut backend);
        if expected == RuntimeError::Timeout { backend.publish_create(Instant::now() + Duration::from_secs(11)); }
        let packet = response(&outer, status, &bytes, &[(ACCEPTED_METHOD, notice(CALL_ID, &[]))]);
        let events = calls(backend.on_plaintext_packet(&owner, &scope, &packet, 2).unwrap());
        assert!(events[0].control_ticket().is_none());
        backend.publish_create(Instant::now());
        assert_eq!(rx.try_recv().unwrap().err(), Some(expected));
        let next = backend.prepare_swap(3, &[]).unwrap();
        let envelope = decode_request(&next.packets[0].expose_to_transport()[1..]).unwrap();
        let mut rd = Reader::versioned(envelope.arguments).unwrap(); rd.bytes().unwrap(); rd.bytes().unwrap();
        assert!(n::rpc_batch::read_payload(&mut rd).unwrap().requests.is_empty());
        assert!(scope.is_open());
    }
}

#[test]
fn abandoned_create_yields_exactly_one_cleanup_ticket_and_remote_release_wins() {
    for released in [false, true] {
        let (owner, scope, mut backend) = line(); let (outer, rx) = submit(&mut backend); drop(rx);
        let notices = if released { vec![(RELEASED_METHOD, notice(CALL_ID, &[]))] } else { vec![] };
        backend.on_plaintext_packet(&owner, &scope, &response(&outer, 0, &created(), &notices), 2).unwrap();
        let cleanup = backend.publish_create(Instant::now());
        assert_eq!(cleanup.is_some(), !released);
        if let Some(ticket) = cleanup { assert!(backend.prepare_call(&ticket, CallOperation::Release, &[]).is_ok()); }
        assert!(backend.publish_create(Instant::now()).is_none());
        assert!(scope.is_open());
    }
}

#[test]
fn collision_preserves_incoming_and_invalid_group_cannot_publish_success() {
    let (owner, scope, mut backend) = line();
    let incoming = request(91, n::rpc_calls::INVITED_METHOD.as_bytes(), &invitation(), CALL_OBJECT, None, None);
    let original = calls(backend.on_plaintext_packet(&owner, &scope, &incoming, 1).unwrap());
    let (outer, mut rx) = submit(&mut backend);
    backend.on_plaintext_packet(&owner, &scope, &response(&outer, 0, &created(), &[]), 2).unwrap();
    assert!(backend.publish_create(Instant::now()).is_none());
    assert_eq!(rx.try_recv().unwrap().err(), Some(RuntimeError::Protocol));
    let ticket = original[0].control_ticket().unwrap(); assert!(!ticket.outbound() && ticket.is_live());
    let (owner, scope, mut backend) = line(); let (outer, mut rx) = submit(&mut backend);
    let malformed = response(&outer, 0, &created(), &[(ACCEPTED_METHOD, vec![0])]);
    assert!(backend.on_plaintext_packet(&owner, &scope, &malformed, 2).is_err());
    assert!(rx.try_recv().is_err() && !scope.is_open());
}
