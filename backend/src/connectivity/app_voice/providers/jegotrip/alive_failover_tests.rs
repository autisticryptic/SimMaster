//! Actions-only fallback fixtures. All traffic is between isolated loopback peers.
use super::{alive_reply, authenticated, policy_config, receiver, AccountAliveEndpoint, AliveBudgets, AlivePolicy, AliveRun};
use super::io::{assert_registration, Peer};
use crate::connectivity::app_voice::providers::jegotrip::transport_packets::CallKind;
use std::{future::Future, time::{Duration, Instant}};
use tokio::net::{TcpListener, TcpSocket};

fn policy(first: u16, second: u16) -> AlivePolicy {
    let mut config = policy_config(second, true);
    // The local allowlist order deliberately differs from the server reference.
    config.endpoints.push(AccountAliveEndpoint {host: "127.0.0.1".into(), port: first});
    AlivePolicy::capture(&config).unwrap()
}
fn reference(first: u16, second: u16) -> String {
    format!("AccountAlive:stcp -h 127.0.0.1 -p {first};stcp -h 127.0.0.1 -p {second};")
}
fn budgets() -> AliveBudgets {
    AliveBudgets { connect: Duration::from_secs(2), rpc: Duration::from_secs(2),
        partial: Duration::from_millis(200), io: Duration::from_secs(1) }
}
async fn bounded<F: Future>(seconds: u64, future: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(seconds), future).await.expect("isolated AccountAlive failover fixture deadline")
}
async fn registration(peer: &mut Peer) -> i32 {
    let (kind, bytes) = bounded(3, peer.next()).await;
    assert_eq!(kind, CallKind::Request);
    assert_registration(&bytes, b"fixture-alive-user", b"fixture-alive-selector", b"fixture-alive-token")
}
async fn no_connection(listener: &TcpListener) {
    assert!(tokio::time::timeout(Duration::from_millis(50), listener.accept()).await.is_err());
}

#[test]
fn alive_routes_follow_matched_reference_order_without_inventing_peers() {
    let policy = policy(18080, 18081);
    let mut routes = policy.select(reference(18080, 18081).as_bytes()).unwrap();
    assert!(routes.has_alternates());
    assert_eq!(routes.current().port, 18080);
    routes.advance();
    assert_eq!(routes.current().port, 18081);
    routes.advance();
    assert_eq!(routes.current().port, 18080);

    let mut single = policy.select(b"AccountAlive:stcp -h 127.0.0.1 -p 18081;").unwrap();
    assert!(!single.has_alternates());
    single.advance();
    assert_eq!(single.current().port, 18081);
}

#[test]
fn alive_routes_reject_every_part_of_an_unapproved_or_mixed_reference() {
    let policy = policy(18080, 18081);
    for tail in ["stcp -h 127.0.0.1 -p 18080;", "stcp -h 127.0.0.1 -p 18082;",
        "stcp -h localhost -p 18081;", "tls -h 127.0.0.1 -p 18081;", "stcp -h 127.0.0.1 -p 18081 -ri 1;"] {
        let reference = format!("AccountAlive:stcp -h 127.0.0.1 -p 18080;{tail}");
        assert!(policy.select(reference.as_bytes()).is_err());
    }
    let overlong = format!("AccountAlive:{}", "stcp -h 127.0.0.1 -p 18080;".repeat(17));
    assert!(policy.select(overlong.as_bytes()).is_err());
}

#[tokio::test]
async fn alive_routes_fail_over_after_rejection_and_original_socket_drop() {
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ports = (first.local_addr().unwrap().port(), second.local_addr().unwrap().port());
    let (_rpc, owner, scope, link) = authenticated();
    let mut run = AliveRun::start(link.clone(), &owner, &scope, reference(ports.0, ports.1).as_bytes(),
        &policy(ports.0, ports.1), receiver(), budgets()).unwrap();
    let mut old = bounded(3, Peer::accept(first)).await;
    let id = registration(&mut old).await;
    no_connection(&second).await;
    let rejection = Instant::now();
    bounded(2, old.send(CallKind::Reply, &alive_reply(id, false, b""))).await;
    bounded(2, old.eof()).await;
    assert_eq!(link.check(&owner, &scope, b"fixture-alive-token", Instant::now()), (false, 0));

    let mut next = bounded(9, Peer::accept(second)).await;
    assert!(rejection.elapsed() >= Duration::from_secs(6));
    assert_eq!(registration(&mut next).await, 1);
    bounded(2, next.send(CallKind::Reply, &alive_reply(1, true, b""))).await;
    bounded(2, async { while link.label() != "registered" { tokio::task::yield_now().await; } }).await;
    assert_eq!(link.check(&owner, &scope, b"fixture-alive-token", Instant::now()), (true, 60));
    bounded(2, run.close()).await.unwrap();
    bounded(2, next.eof()).await;
    assert!(scope.is_open() && !scope.session_revoked());
    assert_eq!(link.label(), "stopped");
}

#[tokio::test]
async fn alive_routes_fail_over_after_an_unavailable_first_socket() {
    // Reserve the port without listening, so it cannot be reused by the fixture.
    let unavailable = TcpSocket::new_v4().unwrap();
    unavailable.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ports = (unavailable.local_addr().unwrap().port(), second.local_addr().unwrap().port());
    let (_rpc, owner, scope, link) = authenticated();
    let mut run = AliveRun::start(link, &owner, &scope, reference(ports.0, ports.1).as_bytes(),
        &policy(ports.0, ports.1), receiver(), budgets()).unwrap();
    let mut next = bounded(10, Peer::accept(second)).await;
    assert_eq!(registration(&mut next).await, 1);
    bounded(2, run.close()).await.unwrap();
    bounded(2, next.eof()).await;
    assert!(scope.is_open());
}

#[tokio::test]
async fn alive_routes_validate_the_unapproved_tail_before_any_dial() {
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let approved = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let denied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first_port = first.local_addr().unwrap().port();
    let (_rpc, owner, scope, link) = authenticated();
    let mut run = AliveRun::start(link.clone(), &owner, &scope,
        reference(first_port, denied.local_addr().unwrap().port()).as_bytes(),
        &policy(first_port, approved.local_addr().unwrap().port()), receiver(), budgets()).unwrap();
    assert_eq!(link.label(), "unapproved");
    no_connection(&first).await;
    no_connection(&denied).await;
    no_connection(&approved).await;
    run.close().await.unwrap();
}

#[tokio::test]
async fn alive_routes_session_invalidation_never_attempts_the_next_peer() {
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ports = (first.local_addr().unwrap().port(), second.local_addr().unwrap().port());
    let (_rpc, owner, scope, link) = authenticated();
    let mut run = AliveRun::start(link, &owner, &scope, reference(ports.0, ports.1).as_bytes(),
        &policy(ports.0, ports.1), receiver(), budgets()).unwrap();
    let mut old = bounded(3, Peer::accept(first)).await;
    let id = registration(&mut old).await;
    bounded(2, old.send(CallKind::Reply, &alive_reply(id, false, b"token-error:fixture"))).await;
    bounded(2, scope.session_ended()).await;
    assert!(scope.session_revoked());
    bounded(2, old.eof()).await;
    bounded(2, run.close()).await.unwrap();
    no_connection(&second).await;
}

#[tokio::test]
async fn alive_routes_stop_during_backoff_joins_without_dialing_the_alternate() {
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ports = (first.local_addr().unwrap().port(), second.local_addr().unwrap().port());
    let (_rpc, owner, scope, link) = authenticated();
    let mut run = AliveRun::start(link.clone(), &owner, &scope, reference(ports.0, ports.1).as_bytes(),
        &policy(ports.0, ports.1), receiver(), budgets()).unwrap();
    let mut old = bounded(3, Peer::accept(first)).await;
    let id = registration(&mut old).await;
    bounded(2, old.send(CallKind::Reply, &alive_reply(id, false, b""))).await;
    bounded(2, old.eof()).await;
    bounded(2, run.close()).await.unwrap();
    no_connection(&second).await;
    assert_eq!(link.label(), "stopped");
    assert!(scope.is_open());
}
