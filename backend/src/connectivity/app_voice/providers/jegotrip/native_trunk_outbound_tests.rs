//! Loopback Asterisk peer. No live SIM, PBX or paid call.
use super::*;
use crate::{connectivity::core::sip_frame, platform::config::{TrunkIncomingMode, TrunkProfileConfig, TrunkRegistrationMode}};
use std::net::SocketAddr;

pub(super) struct Pbx {
    socket: UdpSocket,
    destination: SocketAddr,
    to: std::sync::OnceLock<String>,
}
impl Pbx {
    pub(super) async fn install(config: &mut AccountConfig) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let reserved = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let destination = reserved.local_addr().unwrap();
        let settings = config.call_media.as_mut().unwrap();
        settings.outbound_calls = false;
        settings.trunk_outbound = true;
        settings.trunk = Some(TrunkProfileConfig { enabled: true, registration_mode: TrunkRegistrationMode::StaticPeer,
            asterisk_host: "127.0.0.1".into(), asterisk_port: socket.local_addr().unwrap().port(), local_port: destination.port(),
            username: "41000".into(), incoming_binding: "6108".into(), outgoing_binding: "6108".into(),
            incoming_mode: TrunkIncomingMode::BoundPending, codec_allow: vec!["pcma".into()], ..TrunkProfileConfig::default() });
        Self { socket, destination, to: std::sync::OnceLock::new() }
    }
    async fn send(&self, method: &str, seq: u32, caller: &str, body: &[u8]) {
        let to = self.to.get().map(String::as_str).unwrap_or("<sip:41000@simadmin>");
        let local = self.socket.local_addr().unwrap();
        let mut frame = format!("{method} sip:{TARGET}@simadmin SIP/2.0\r\nVia: SIP/2.0/UDP {local};branch=z9hG4bK{seq}\r\nFrom: <sip:{caller}@pbx>;tag=pbx-a\r\nTo: {to}\r\nCall-ID: reused-pbx-dialog\r\nCSeq: {seq} {method}\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        frame.extend_from_slice(body);
        self.socket.send_to(&frame, self.destination).await.unwrap();
    }
    async fn next(&self, code: u16) -> Vec<u8> {
        bounded(async {
            loop {
                let mut bytes = [0; 8192]; let (n, from) = self.socket.recv_from(&mut bytes).await.unwrap();
                assert_eq!(from, self.destination);
                if bytes[..n].iter().all(u8::is_ascii_whitespace) { continue; }
                assert!(bytes[..n].starts_with(format!("SIP/2.0 {code} ").as_bytes()), "expected SIP {code}");
                return bytes[..n].to_vec();
            }
        }).await
    }
    async fn pending(&self, manager: &AccountManager, line: &str, rev: u64) -> String {
        bounded(async { loop {
            if let Some(review) = manager.trunk_review(line, rev, 100).await.unwrap() {
                assert_eq!(review.target, TARGET); assert!((1..=30000).contains(&review.remaining_ms));
                return review.confirmation;
            }
            tokio::task::yield_now().await;
        }}).await
    }
    pub(super) async fn review(&self, manager: &AccountManager, line: &str, rev: u64, offer: &[u8]) -> String {
        assert!(manager.prepare_outbound_call(line, rev, TARGET, offer, 100).await.is_err());
        self.send("INVITE", 1, "6109", offer).await; self.next(403).await;
        let wrong_peer = pcma_sdp("192.0.2.10:4998".parse().unwrap());
        self.send("INVITE", 2, "6108", &wrong_peer).await; self.next(100).await; self.next(480).await;
        assert!(manager.trunk_review(line, rev, 100).await.unwrap().is_none());
        self.send("INVITE", 3, "6108", offer).await; self.next(100).await;
        let cancelled = self.pending(manager, line, rev).await;
        self.send("INVITE", 3, "6108", offer).await; self.next(100).await;
        assert_eq!(self.pending(manager, line, rev).await, cancelled);
        self.send("CANCEL", 3, "6108", &[]).await; self.next(200).await; self.next(487).await;
        assert!(manager.decide_trunk_call(line, rev, TARGET, &cancelled, true, 100).await.is_err());
        self.send("INVITE", 4, "6108", offer).await; self.next(100).await;
        let declined = self.pending(manager, line, rev).await;
        assert_ne!(declined, cancelled);
        assert!(manager.decide_trunk_call(line, rev, TARGET, &declined, false, 100).await.unwrap().is_none());
        self.next(480).await;
        self.send("INVITE", 5, "6108", offer).await; self.next(100).await;
        let nonce = self.pending(manager, line, rev).await;
        assert_ne!(nonce, declined);
        self.send("CANCEL", 3, "6108", &[]).await; self.next(481).await;
        assert_eq!(self.pending(manager, line, rev).await, nonce);
        assert!(manager.start_outbound_call(line, rev, TARGET, &nonce, true, 100).await.is_err());
        assert!(manager.decide_trunk_call(line, rev, TARGET, &declined, true, 100).await.is_err());
        assert!(manager.decide_trunk_call(line, rev, "+12025550102", &nonce, true, 100).await.is_err());
        assert!(manager.calls(line).await.unwrap().is_empty());
        nonce
    }
    pub(super) async fn no_answer(&self) {
        let mut buffer = [0; 8192];
        assert!(tokio::time::timeout(Duration::from_millis(25), self.socket.recv_from(&mut buffer)).await.is_err());
    }
    pub(super) async fn ack(&self, local: SocketAddr) {
        let response = self.next(200).await;
        assert_eq!(PlainAudioOffer::trunk(sip_frame::body(&response), true).unwrap().endpoint().unwrap(), local);
        // Lose the first answer. The same dialog must recover on the wire
        // without sending a second create, changing media ports or tags.
        assert_eq!(self.next(200).await, response);
        self.to.set(sip_frame::header_value(&response, "To").unwrap()).unwrap();
        self.send("ACK", 5, "6108", &[]).await;
    }
    pub(super) async fn bye(&self) { self.send("BYE", 6, "6108", &[]).await; self.next(200).await; }
}
