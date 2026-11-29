//! Actions-only, loopback peer. Only a test-planned alias sequence is admitted.
//! Reliable retention must preserve the method, metadata and arguments, not
//! create a second logical read. No external endpoints or device data.
use crate::connectivity::app_voice::providers::jegotrip as n;
use n::{common_runtime::tests::CommonPeer, group_owner_only_test_support as support,
    rpc_envelope::{decode_request, encode_reply}, rpc_stream::{Reader, RpcProperty, Writer}};
use std::{collections::BTreeMap, sync::Arc};
use tokio::{net::TcpListener, sync::{mpsc, oneshot}};
use tokio_rustls::rustls::ServerConfig;

#[derive(Clone, Copy)]
pub(crate) enum Rows { Two, Empty, Rejected, BasisSame, BasisChanged, BasisEmpty }
pub(crate) struct Step { pub rows: Rows, pub seen: oneshot::Sender<()>, pub release: oneshot::Receiver<()> }
pub(crate) fn profile(root: &str, port: u16, enabled: bool) -> serde_json::Value {
    let mut v = support::account_json(root, port);
    let p = v["profile"].as_object_mut().unwrap();
    for key in ["group_creation", "group_owner_only"] { p.remove(key); }
    if enabled { p.insert("session_alias_read".into(), serde_json::json!({"current_session":true})); }
    v
}
fn reply(id: i32, args: &[u8]) -> Vec<u8> {
    let mut p = vec![1]; p.extend_from_slice(encode_reply(id, 0, args).unwrap().expose_to_transport()); p
}
fn result(mode: Rows) -> Vec<u8> {
    let mut w = Writer::new(); w.boolean(!matches!(mode, Rows::Rejected)).unwrap();
    w.u32(if matches!(mode, Rows::Two | Rows::BasisSame | Rows::BasisChanged | Rows::BasisEmpty) { 2 } else { 0 }).unwrap();
    if matches!(mode, Rows::Two | Rows::BasisSame | Rows::BasisChanged | Rows::BasisEmpty) {
        for bit in [false, true] { w.bytes(b"username").unwrap(); w.bytes(b"private-example").unwrap(); w.boolean(bit).unwrap(); }
    }
    w.bytes(b"").unwrap(); w.finish().expose_to_transport().to_vec()
}
pub(crate) async fn serve(listener: TcpListener, tls: Arc<ServerConfig>, steps: mpsc::Receiver<Step>) -> usize {
    serve_basis(listener,tls,steps,None).await
}
pub(crate) async fn serve_basis(listener: TcpListener, tls: Arc<ServerConfig>, mut steps: mpsc::Receiver<Step>, login_domain: Option<&'static [u8]>) -> usize {
    let raw = listener.into_std().unwrap();
    let mut boot = CommonPeer::open(TcpListener::from_std(raw.try_clone().unwrap()).unwrap(), tls.clone()).await;
    let first = boot.next().await.unwrap(); let call = decode_request(&first[1..]).unwrap();
    assert_eq!(call.method, b"getAppConfigs.AccountEntry.Account");
    boot.send(&[reply(call.call_id, &support::bootstrap(b""))]).await;
    let sdk = async {
        let mut peer = CommonPeer::open(TcpListener::from_std(raw.try_clone().unwrap()).unwrap(), tls).await;
        let login = peer.next().await.unwrap(); let call = decode_request(&login[1..]).unwrap();
        assert_eq!(call.call_id, 1); assert_eq!(call.method, b"loginSession.AccountEntry.Account");
        assert_eq!(call.metadata.iter().find(|p| p.key == b"id").unwrap().value, b"DestEntry");
        let login_result=if let Some(value)=login_domain {
            let mut w=Writer::new();w.boolean(true).unwrap();w.bytes(support::UID).unwrap();w.bytes(b"fixture-auth").unwrap();w.properties(&[RpcProperty{key:b"mainAccount",value:b"not-the-owner-first"},RpcProperty{key:b"DomainName",value}]).unwrap();w.bytes(b"").unwrap();w.finish().expose_to_transport().to_vec()
        }else{support::login_result()};
        peer.send(&[reply(call.call_id, &login_result)]).await;
        let mut last = call.call_id; let mut reads = 0;
        let mut hosts = [None, None];
        let mut saved = BTreeMap::<i32, (Vec<u8>, Vec<u8>, Vec<u8>)>::new();
        let mut basis = BTreeMap::<i32, &'static [u8]>::new();
        loop {
            let frame = peer.next().await.unwrap(); assert_eq!(frame[0], 0);
            let call = decode_request(&frame[1..]).unwrap(); assert!(call.call_id > last); last = call.call_id;
            assert_eq!(call.metadata.len(), 2);
            assert_eq!(call.metadata.iter().find(|p| p.key == b"id").unwrap().value, b"DestEntry");
            assert_eq!(call.metadata.iter().find(|p| p.key == b"token").unwrap().value, b"fixture-auth");
            let mut r = Reader::versioned(call.arguments).unwrap(); assert_eq!(r.bytes().unwrap(), support::UID);
            assert_eq!(r.bytes().unwrap(), b"fixture-original-selector");
            if call.method == b"logoutSession.AccountEntry.Account" {
                r.finish().unwrap(); assert!(hosts.iter().all(Option::is_some)); assert!(steps.try_recv().is_err());
                peer.send(&[reply(last, &[0, 1, 0, 0, 0, 0])]).await;
                while let Some(p) = peer.next_input_only().await { assert!(matches!(p.as_slice(), [2] | [4] | [14])); }
                break;
            }
            assert_eq!(call.method, n::rpc_batch::SWAP_CALLS_METHOD.as_bytes());
            let batch = n::rpc_batch::read_payload(&mut r).unwrap(); r.finish().unwrap(); assert!(batch.results.is_empty());
            let mut w = Writer::new(); w.boolean(true).unwrap();
            for word in [9, 1, 1, batch.fields[0], batch.fields[1], batch.fields[2]] { w.u32(word).unwrap(); }
            w.u32(0).unwrap(); w.u32(batch.requests.len() as u32).unwrap();
            for (&seq, req) in &batch.requests {
                let alias = req.method == b"getRelations.User.User";
                if alias { assert_eq!(req.metadata, [RpcProperty { key: b"id", value: b"#User" }]); assert_eq!(req.arguments, [0, 0, 1, 0, 0]); }
                else {
                    assert_eq!(req.method, n::rpc_arguments::UPDATE_STATUS_METHOD.as_bytes());
                    assert_eq!(req.metadata, [RpcProperty { key: b"id", value: b"#SipGateway" }]);
                    let mut a = Reader::versioned(req.arguments).unwrap(); assert_eq!(a.bytes().unwrap(), b"[username:fixture-account@account-domain.invalid]");
                    let fields = a.properties().unwrap(); a.finish().unwrap();
                    let index = match fields.iter().find(|p| p.key == b"SipFlag").unwrap().value { b"4" => 0, b"3" => 1, _ => panic!("unexpected status") };
                    assert_eq!(*hosts[index].get_or_insert(seq), seq);
                }
                if let Some((method, args, _)) = saved.get(&seq) {
                    assert_eq!(method.as_slice(), req.method); assert_eq!(args.as_slice(), req.arguments);
                } else {
                    let stream = if alias {
                        assert!(hosts[0].is_some() && hosts[1].is_none());
                        let step = steps.try_recv().expect("no unsolicited or retried alias read");
                        reads += 1; step.seen.send(()).unwrap(); step.release.await.unwrap();
                        match step.rows { Rows::BasisSame=>{basis.insert(seq,b"account-domain.invalid");},Rows::BasisChanged=>{basis.insert(seq,b"changed.invalid");},Rows::BasisEmpty=>{basis.insert(seq,b"");},_=>{} }
                        result(step.rows)
                    } else { vec![0, 1, 0, 0, 0, 0] };
                    saved.insert(seq, (req.method.to_vec(), req.arguments.to_vec(), stream));
                }
                w.i32(seq).unwrap(); w.u32(0).unwrap(); w.bytes(&saved[&seq].2).unwrap();
            }
            let fields=batch.requests.keys().find_map(|seq|basis.get(seq)).map(|v|vec![RpcProperty{key:b"DomainName",value:*v}]).unwrap_or_default();
            w.properties(&fields).unwrap(); w.bytes(b"").unwrap(); peer.send(&[reply(last, w.finish().expose_to_transport())]).await;
        }
        reads
    };
    let (_, reads) = tokio::join!(Box::pin(boot.no_more_common()), Box::pin(sdk));
    assert_eq!(raw.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock, "no third socket");
    reads
}
