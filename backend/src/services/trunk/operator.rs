//! Per-line non-blocking seam between the Asterisk trunk task and VoLTE live IO.

use std::{
    net::IpAddr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, RwLock, Weak,
    },
    time::Duration,
};

use tokio::sync::{broadcast, oneshot, Notify};

use super::bridge::{OperatorCommand, OperatorEvent};
use crate::connectivity::core::media::MediaRelayMetrics;
use crate::platform::config::{TrunkIncomingMode, TrunkIpConnectMode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmsRequest {
    pub from: String,
    pub to: String,
    pub body: String,
}
pub type SmsDelivery = SmsRequest;

#[derive(Clone)]
pub struct OperatorLink {
    inner: Arc<OperatorLinkInner>,
}

struct OperatorLinkInner {
    hosted_invites: std::sync::OnceLock<tokio::sync::mpsc::Sender<HostedInvite>>,
    ready: AtomicBool,
    access_generation: AtomicU64,
    video_enabled: AtomicBool,
    incoming_call_allowed: AtomicBool,
    incoming_auto_answer_allowed: AtomicBool,
    trunk_local_ip: RwLock<Option<IpAddr>>,
    incoming_mode: RwLock<TrunkIncomingMode>,
    ip_connect_mode: RwLock<TrunkIpConnectMode>,
    commands: broadcast::Sender<OperatorCommand>,
    events: broadcast::Sender<OperatorEvent>,
    trunk_dispatch: broadcast::Sender<TrunkDispatch>,
    trunk_consumer: Mutex<Option<Weak<TrunkConsumer>>>,
    call_observations: broadcast::Sender<OperatorEvent>,
    sms_requests: broadcast::Sender<SmsRequest>,
    sms_deliveries: broadcast::Sender<SmsDelivery>,
    metrics: Arc<OperatorMediaMetrics>,
}

/// Private handoff from the connected SIP driver. Retain the original SDP so
/// the application line can check the exact transport and codec attributes.
pub(crate) struct HostedInvite {
    pub id: String,
    pub caller: String,
    pub callee: String,
    pub local_ip: IpAddr,
    pub peer_ip: IpAddr,
    pub sdp: zeroize::Zeroizing<Vec<u8>>,
    pub dialog: tokio::sync::watch::Receiver<()>,
}

// A private FIFO fence for the actual SIP driver, not an observation subscriber
// and not a peer ACK. Old/dropped driver identities cannot acknowledge new work.
struct TrunkConsumer { live: AtomicBool, changed: Notify }
impl TrunkConsumer {
    fn close(&self) { self.live.store(false, Ordering::SeqCst); self.changed.notify_waiters(); }
    async fn closed(&self) {
        loop {
            let changed = self.changed.notified(); tokio::pin!(changed); changed.as_mut().enable();
            if !self.live.load(Ordering::SeqCst) { return; } changed.await;
        }
    }
}
struct TrunkFence { consumer: Arc<TrunkConsumer>, completion: Mutex<Option<oneshot::Sender<()>>> }
#[derive(Clone)]
enum TrunkDispatch { Event(OperatorEvent), Fence(Arc<TrunkFence>) }
pub(super) struct TrunkEventReceiver { receiver: broadcast::Receiver<TrunkDispatch>, consumer: Arc<TrunkConsumer> }
impl TrunkEventReceiver {
    pub(super) async fn recv(&mut self) -> Result<Option<OperatorEvent>, broadcast::error::RecvError> {
        if !self.consumer.live.load(Ordering::SeqCst) { return Err(broadcast::error::RecvError::Closed); }
        let dispatch = match self.receiver.recv().await {
            Ok(dispatch) => dispatch,
            Err(error) => { self.consumer.close(); return Err(error); }
        };
        match dispatch {
            TrunkDispatch::Event(event) => Ok(Some(event)),
            TrunkDispatch::Fence(fence) => {
                if Arc::ptr_eq(&fence.consumer, &self.consumer) && self.consumer.live.load(Ordering::SeqCst) {
                    if let Ok(mut completion) = fence.completion.lock() { if let Some(sender) = completion.take() { let _ = sender.send(()); } }
                }
                Ok(None)
            }
        }
    }
}
impl Drop for TrunkEventReceiver { fn drop(&mut self) { self.consumer.close(); } }

#[derive(Default)]
pub struct OperatorMediaMetrics {
    active_relays: AtomicU64,
    rtp_from_asterisk_packets: AtomicU64,
    rtp_from_asterisk_bytes: AtomicU64,
    rtp_to_asterisk_packets: AtomicU64,
    rtp_to_asterisk_bytes: AtomicU64,
    command_count: AtomicU64,
    event_count: AtomicU64,
    dtmf_events: AtomicU64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OperatorDiagnostics {
    pub active_relays: u64,
    pub rtp_from_asterisk_packets: u64,
    pub rtp_from_asterisk_bytes: u64,
    pub rtp_to_asterisk_packets: u64,
    pub rtp_to_asterisk_bytes: u64,
    pub command_count: u64,
    pub event_count: u64,
    pub dtmf_events: u64,
}

impl OperatorMediaMetrics {
    pub fn relay_started(&self) {
        self.active_relays.fetch_add(1, Ordering::Relaxed);
    }

    pub fn relay_stopped(&self) {
        self.active_relays
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                Some(value.saturating_sub(1))
            })
            .ok();
    }

    pub fn record_rtp_from_asterisk(&self, bytes: usize) {
        self.rtp_from_asterisk_packets
            .fetch_add(1, Ordering::Relaxed);
        self.rtp_from_asterisk_bytes
            .fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn record_rtp_to_asterisk(&self, bytes: usize) {
        self.rtp_to_asterisk_packets.fetch_add(1, Ordering::Relaxed);
        self.rtp_to_asterisk_bytes
            .fetch_add(bytes as u64, Ordering::Relaxed);
    }

    fn snapshot(&self) -> OperatorDiagnostics {
        OperatorDiagnostics {
            active_relays: self.active_relays.load(Ordering::Relaxed),
            rtp_from_asterisk_packets: self.rtp_from_asterisk_packets.load(Ordering::Relaxed),
            rtp_from_asterisk_bytes: self.rtp_from_asterisk_bytes.load(Ordering::Relaxed),
            rtp_to_asterisk_packets: self.rtp_to_asterisk_packets.load(Ordering::Relaxed),
            rtp_to_asterisk_bytes: self.rtp_to_asterisk_bytes.load(Ordering::Relaxed),
            command_count: self.command_count.load(Ordering::Relaxed),
            event_count: self.event_count.load(Ordering::Relaxed),
            dtmf_events: self.dtmf_events.load(Ordering::Relaxed),
        }
    }

    fn replace_relay_counters(&self, diagnostics: OperatorDiagnostics) {
        self.active_relays
            .store(diagnostics.active_relays, Ordering::Relaxed);
        self.rtp_from_asterisk_packets
            .store(diagnostics.rtp_from_asterisk_packets, Ordering::Relaxed);
        self.rtp_from_asterisk_bytes
            .store(diagnostics.rtp_from_asterisk_bytes, Ordering::Relaxed);
        self.rtp_to_asterisk_packets
            .store(diagnostics.rtp_to_asterisk_packets, Ordering::Relaxed);
        self.rtp_to_asterisk_bytes
            .store(diagnostics.rtp_to_asterisk_bytes, Ordering::Relaxed);
    }
}

impl MediaRelayMetrics for OperatorMediaMetrics {
    fn relay_started(&self) {
        OperatorMediaMetrics::relay_started(self);
    }

    fn relay_stopped(&self) {
        OperatorMediaMetrics::relay_stopped(self);
    }

    fn record_rtp_from_asterisk(&self, bytes: usize) {
        OperatorMediaMetrics::record_rtp_from_asterisk(self, bytes);
    }

    fn record_rtp_to_asterisk(&self, bytes: usize) {
        OperatorMediaMetrics::record_rtp_to_asterisk(self, bytes);
    }
}

impl Default for OperatorLink {
    fn default() -> Self {
        let (commands, _) = broadcast::channel(32);
        let (events, _) = broadcast::channel(32);
        let (trunk_dispatch, _) = broadcast::channel(128);
        let (call_observations, _) = broadcast::channel(64);
        let (sms_requests, _) = broadcast::channel(32);
        let (sms_deliveries, _) = broadcast::channel(32);
        Self {
            inner: Arc::new(OperatorLinkInner {
                hosted_invites: std::sync::OnceLock::new(),
                ready: AtomicBool::new(false),
                access_generation: AtomicU64::new(0),
                video_enabled: AtomicBool::new(false),
                incoming_call_allowed: AtomicBool::new(true),
                incoming_auto_answer_allowed: AtomicBool::new(true),
                trunk_local_ip: RwLock::new(None),
                incoming_mode: RwLock::new(TrunkIncomingMode::default()),
                ip_connect_mode: RwLock::new(TrunkIpConnectMode::default()),
                commands,
                events,
                trunk_dispatch,
                trunk_consumer: Mutex::new(None),
                call_observations,
                sms_requests,
                sms_deliveries,
                metrics: Arc::new(OperatorMediaMetrics::default()),
            }),
        }
    }
}

impl OperatorLink {
    pub(crate) fn subscribe_hosted_invites(&self) -> Option<tokio::sync::mpsc::Receiver<HostedInvite>> {
        let (sender, receiver) = tokio::sync::mpsc::channel(4);
        self.inner.hosted_invites.set(sender).ok()?;
        Some(receiver)
    }
    pub(super) fn hosted_invites(&self) -> Option<&tokio::sync::mpsc::Sender<HostedInvite>> {
        self.inner.hosted_invites.get()
    }
    /// Read by the IMS adapter BEFORE it can auto-answer the network leg.
    /// Registration/SMS readiness is deliberately unaffected by this gate.
    pub fn set_incoming_call_allowed(&self, allowed: bool) {
        self.inner
            .incoming_call_allowed
            .store(allowed, Ordering::SeqCst);
    }

    pub fn incoming_call_allowed(&self) -> bool {
        self.inner.incoming_call_allowed.load(Ordering::SeqCst)
    }

    pub fn set_incoming_auto_answer_allowed(&self, allowed: bool) {
        self.inner
            .incoming_auto_answer_allowed
            .store(allowed, Ordering::SeqCst);
    }

    pub fn may_auto_answer_incoming(&self) -> bool {
        self.incoming_call_allowed()
            && self
                .inner
                .incoming_auto_answer_allowed
                .load(Ordering::SeqCst)
            && self.incoming_mode() == TrunkIncomingMode::BoundImmediate
    }

    pub fn set_ready(&self, ready: bool) {
        if self.inner.ready.swap(ready, Ordering::SeqCst) && !ready {
            self.inner.access_generation.fetch_add(1, Ordering::SeqCst);
            self.send_event(OperatorEvent::Observation {
                call_id: String::new(),
                fact: super::bridge::VoiceCallObservation::EvidenceLost,
            });
        }
    }

    pub fn access_generation(&self) -> u64 {
        self.inner.access_generation.load(Ordering::SeqCst)
    }

    pub fn is_available(&self) -> bool {
        self.inner.ready.load(Ordering::SeqCst) && self.inner.commands.receiver_count() > 0
    }

    pub(crate) fn has_command_consumer(&self) -> bool {
        self.inner.commands.receiver_count() > 0
    }

    pub fn set_video_enabled(&self, enabled: bool) {
        self.inner.video_enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn video_enabled(&self) -> bool {
        self.inner.video_enabled.load(Ordering::SeqCst)
    }

    pub fn set_ip_connect_mode(&self, mode: TrunkIpConnectMode) {
        if let Ok(mut current) = self.inner.ip_connect_mode.write() {
            *current = mode;
        }
    }

    pub fn ip_connect_mode(&self) -> TrunkIpConnectMode {
        self.inner
            .ip_connect_mode
            .read()
            .map(|mode| *mode)
            .unwrap_or_default()
    }

    /// Publish the address selected by the connected Asterisk UDP socket. The
    /// IMS task uses it to bind the internal side of an MT-call RTP relay
    /// before it asks the trunk task to originate the INVITE toward Asterisk.
    pub fn set_trunk_local_ip(&self, address: Option<IpAddr>) {
        if let Ok(mut current) = self.inner.trunk_local_ip.write() {
            *current = address;
        }
    }

    pub fn trunk_local_ip(&self) -> Option<IpAddr> {
        self.inner
            .trunk_local_ip
            .read()
            .ok()
            .and_then(|address| *address)
    }

    pub fn set_incoming_mode(&self, mode: TrunkIncomingMode) {
        if let Ok(mut current) = self.inner.incoming_mode.write() {
            *current = mode;
        }
    }

    pub fn incoming_mode(&self) -> TrunkIncomingMode {
        self.inner
            .incoming_mode
            .read()
            .map(|mode| *mode)
            .unwrap_or_default()
    }

    pub fn subscribe_commands(&self) -> broadcast::Receiver<OperatorCommand> {
        self.inner.commands.subscribe()
    }

    /// Includes observation-only metadata; subscribing does NOT add a command
    /// consumer or make a disconnected provider appear available.
    pub fn subscribe_call_events(&self) -> broadcast::Receiver<OperatorEvent> {
        self.inner.call_observations.subscribe()
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<OperatorEvent> {
        self.inner.events.subscribe()
    }

    pub(super) fn subscribe_trunk_events(&self) -> Result<TrunkEventReceiver, &'static str> {
        let receiver = self.inner.trunk_dispatch.subscribe();
        let mut current = self.inner.trunk_consumer.lock().map_err(|_| "trunk_operator_consumer_unavailable")?;
        if current.as_ref().and_then(Weak::upgrade).is_some_and(|consumer| consumer.live.load(Ordering::SeqCst)) {
            return Err("trunk_operator_consumer_busy");
        }
        let consumer = Arc::new(TrunkConsumer { live: AtomicBool::new(true), changed: Notify::new() });
        *current = Some(Arc::downgrade(&consumer));
        Ok(TrunkEventReceiver { receiver, consumer })
    }

    pub(crate) fn has_trunk_consumer(&self) -> bool {
        self.inner.trunk_consumer.lock().ok().and_then(|current| current.as_ref().and_then(Weak::upgrade))
            .is_some_and(|consumer| consumer.live.load(Ordering::SeqCst))
    }

    /// Complete only after this original SIP driver handled all preceding
    /// events (including their local sends). Never rebind to a replacement.
    pub(crate) async fn drain_trunk_events(&self, timeout: Duration) -> Result<(), &'static str> {
        let consumer = self.inner.trunk_consumer.lock().ok().and_then(|current| current.as_ref().and_then(Weak::upgrade))
            .filter(|consumer| consumer.live.load(Ordering::SeqCst)).ok_or("trunk_operator_consumer_unavailable")?;
        let (completion, receipt) = oneshot::channel();
        let fence = Arc::new(TrunkFence { consumer: consumer.clone(), completion: Mutex::new(Some(completion)) });
        self.inner.trunk_dispatch.send(TrunkDispatch::Fence(fence)).map_err(|_| "trunk_operator_consumer_unavailable")?;
        tokio::select! { biased;
            _ = consumer.closed() => Err("trunk_operator_consumer_unavailable"),
            result = tokio::time::timeout(timeout, receipt) => result.map_err(|_| "trunk_operator_drain_timeout")?
                .map_err(|_| "trunk_operator_consumer_unavailable"),
        }
    }

    pub fn subscribe_sms_requests(&self) -> broadcast::Receiver<SmsRequest> {
        self.inner.sms_requests.subscribe()
    }

    pub fn send_sms_request(&self, request: SmsRequest) {
        let _ = self.inner.sms_requests.send(request);
    }

    pub fn subscribe_sms_deliveries(&self) -> broadcast::Receiver<SmsDelivery> {
        self.inner.sms_deliveries.subscribe()
    }

    pub fn send_sms_delivery(&self, delivery: SmsDelivery) {
        let _ = self.inner.sms_deliveries.send(delivery);
    }

    pub fn media_metrics(&self) -> Arc<OperatorMediaMetrics> {
        Arc::clone(&self.inner.metrics)
    }

    pub fn diagnostics(&self) -> OperatorDiagnostics {
        self.inner.metrics.snapshot()
    }

    /// Replace only relay/RTP counters. Command, event, and DTMF counters belong
    /// to this link itself and must not be double-counted by an access router.
    pub(crate) fn replace_relay_diagnostics(&self, diagnostics: OperatorDiagnostics) {
        self.inner.metrics.replace_relay_counters(diagnostics);
    }

    pub fn send_command(&self, command: OperatorCommand) -> Result<(), Box<OperatorCommand>> {
        let is_dtmf = matches!(&command, OperatorCommand::SendDtmf { .. });
        let result = self
            .inner
            .commands
            .send(command)
            .map(|_| ())
            .map_err(|error| Box::new(error.0));
        if result.is_ok() {
            self.inner
                .metrics
                .command_count
                .fetch_add(1, Ordering::Relaxed);
            if is_dtmf {
                self.inner
                    .metrics
                    .dtmf_events
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        result
    }

    pub fn send_event(&self, event: OperatorEvent) {
        let _ = self.inner.call_observations.send(event.clone());
        if matches!(
            &event,
            OperatorEvent::Observation { .. } | OperatorEvent::AttemptChanged { .. }
        ) {
            return; // No SIP bridge, call-history or media side effects.
        }
        let is_dtmf = matches!(&event, OperatorEvent::Dtmf { .. });
        let _ = self.inner.trunk_dispatch.send(TrunkDispatch::Event(event.clone()));
        let _ = self.inner.events.send(event);
        self.inner
            .metrics
            .event_count
            .fetch_add(1, Ordering::Relaxed);
        if is_dtmf {
            self.inner
                .metrics
                .dtmf_events
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::Future, task::Poll};

    #[tokio::test]
    async fn original_trunk_fence_waits_for_fifo_and_observers_cannot_ack() {
        let link = OperatorLink::default(); let mut observer = link.subscribe_events();
        let mut driver = link.subscribe_trunk_events().unwrap(); assert!(link.has_trunk_consumer());
        link.send_event(OperatorEvent::Ended { call_id: "fixture-first".into() });
        let fence = link.drain_trunk_events(Duration::from_secs(1)); tokio::pin!(fence);
        assert!(std::future::poll_fn(|cx| Poll::Ready(fence.as_mut().poll(cx).is_pending())).await);
        assert!(matches!(observer.recv().await.unwrap(), OperatorEvent::Ended { .. }));
        assert!(observer.try_recv().is_err(), "a fence is not a public/observation event");
        assert!(matches!(driver.recv().await.unwrap(), Some(OperatorEvent::Ended { .. })));
        assert!(std::future::poll_fn(|cx| Poll::Ready(fence.as_mut().poll(cx).is_pending())).await);
        assert_eq!(driver.recv().await.unwrap(), None); assert_eq!(fence.await, Ok(()));
        assert_eq!(link.diagnostics().event_count, 1); assert!(!link.is_available());
    }

    #[tokio::test]
    async fn dropped_trunk_consumer_fence_cannot_transfer_to_replacement() {
        let link = OperatorLink::default(); let original = link.subscribe_trunk_events().unwrap();
        assert_eq!(link.subscribe_trunk_events().err(), Some("trunk_operator_consumer_busy"));
        let fence = link.drain_trunk_events(Duration::from_secs(1)); tokio::pin!(fence);
        assert!(std::future::poll_fn(|cx| Poll::Ready(fence.as_mut().poll(cx).is_pending())).await);
        drop(original); let mut replacement = link.subscribe_trunk_events().unwrap();
        assert_eq!(fence.await, Err("trunk_operator_consumer_unavailable"));
        let next = link.drain_trunk_events(Duration::from_secs(1)); tokio::pin!(next);
        assert!(std::future::poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx).is_pending())).await);
        assert_eq!(replacement.recv().await.unwrap(), None); assert_eq!(next.await, Ok(()));
    }

    #[tokio::test]
    async fn lagged_trunk_consumer_cannot_ack_after_losing_prior_end_events() {
        let link = OperatorLink::default(); let mut driver = link.subscribe_trunk_events().unwrap();
        for _ in 0..130 { link.send_event(OperatorEvent::Ended { call_id: "fixture-backpressure".into() }); }
        let fence = link.drain_trunk_events(Duration::from_secs(1)); tokio::pin!(fence);
        assert!(std::future::poll_fn(|cx| Poll::Ready(fence.as_mut().poll(cx).is_pending())).await);
        assert!(matches!(driver.recv().await, Err(broadcast::error::RecvError::Lagged(_))));
        assert!(!link.has_trunk_consumer());
        assert_eq!(fence.await, Err("trunk_operator_consumer_unavailable"));
        assert!(matches!(driver.recv().await, Err(broadcast::error::RecvError::Closed)));
    }

    #[tokio::test]
    async fn unconsumed_trunk_fence_expires_without_claiming_dispatch_success() {
        let link = OperatorLink::default(); let mut driver = link.subscribe_trunk_events().unwrap();
        assert_eq!(link.drain_trunk_events(Duration::from_millis(10)).await, Err("trunk_operator_drain_timeout"));
        assert!(link.has_trunk_consumer()); assert_eq!(driver.recv().await.unwrap(), None);
        assert_eq!(link.diagnostics().event_count, 0);
    }

    #[test]
    fn observation_metadata_does_not_add_command_consumers_or_bridge_events() {
        let link = OperatorLink::default();
        let mut bridge = link.subscribe_events();
        let mut observer = link.subscribe_call_events();
        link.set_ready(true);
        assert!(!link.is_available());
        link.send_event(OperatorEvent::Observation {
            call_id: "fixture".into(),
            fact: super::super::bridge::VoiceCallObservation::RemoteRinging,
        });
        assert!(observer.try_recv().is_ok());
        assert!(bridge.try_recv().is_err());
        assert!(!link.is_available());
    }

    #[test]
    fn incoming_cost_gate_prevents_immediate_answer_without_disabling_registration() {
        let link = OperatorLink::default();
        let _commands = link.subscribe_commands();
        link.set_ready(true);
        link.set_incoming_mode(TrunkIncomingMode::BoundImmediate);
        assert!(link.may_auto_answer_incoming());
        link.set_incoming_call_allowed(false);
        assert!(!link.incoming_call_allowed());
        assert!(!link.may_auto_answer_incoming());
        assert!(
            link.is_available(),
            "cost policy must not deregister the IMS access"
        );
        link.set_incoming_call_allowed(true);
        assert!(link.may_auto_answer_incoming());
        link.set_incoming_mode(TrunkIncomingMode::BoundPending);
        assert!(!link.may_auto_answer_incoming());
    }

    #[test]
    fn readiness_requires_a_live_command_consumer() {
        let link = OperatorLink::default();
        link.set_ready(true);
        assert!(!link.is_available());
        let _commands = link.subscribe_commands();
        assert!(link.is_available());
        link.set_ready(false);
        assert!(!link.is_available());
    }

    #[test]
    fn shares_selected_trunk_media_address_with_ims_task() {
        let link = OperatorLink::default();
        let address = "192.0.2.10".parse().unwrap();
        assert_eq!(link.trunk_local_ip(), None);
        link.set_trunk_local_ip(Some(address));
        assert_eq!(link.trunk_local_ip(), Some(address));
        link.set_trunk_local_ip(None);
        assert_eq!(link.trunk_local_ip(), None);
    }

    #[test]
    fn shares_incoming_route_mode_with_ims_task() {
        let link = OperatorLink::default();
        assert_eq!(link.incoming_mode(), TrunkIncomingMode::BoundPending);
        link.set_incoming_mode(TrunkIncomingMode::BoundImmediate);
        assert_eq!(link.incoming_mode(), TrunkIncomingMode::BoundImmediate);
    }

    #[test]
    fn shares_ip_connect_mode_with_ims_task() {
        let link = OperatorLink::default();
        assert_eq!(link.ip_connect_mode(), TrunkIpConnectMode::GsmAnswer);
        link.set_ip_connect_mode(TrunkIpConnectMode::FirstRtp);
        assert_eq!(link.ip_connect_mode(), TrunkIpConnectMode::FirstRtp);
    }

    #[tokio::test]
    async fn commands_and_events_cross_the_per_line_seam() {
        let link = OperatorLink::default();
        let mut commands = link.subscribe_commands();
        let mut events = link.subscribe_events();
        link.send_command(OperatorCommand::CancelCall {
            call_id: "call-a".into(),
        })
        .unwrap();
        assert!(matches!(
            commands.recv().await.unwrap(),
            OperatorCommand::CancelCall { .. }
        ));
        link.send_command(OperatorCommand::SendDtmf {
            call_id: "call-a".into(),
            signal: crate::services::trunk::bridge::DtmfSignal {
                digit: '4',
                duration_ms: 120,
                source: crate::services::trunk::bridge::DtmfSource::SipInfo,
            },
        })
        .unwrap();
        assert!(matches!(
            commands.recv().await.unwrap(),
            OperatorCommand::SendDtmf { .. }
        ));
        link.send_event(OperatorEvent::Ended {
            call_id: "call-a".into(),
        });
        assert!(matches!(
            events.recv().await.unwrap(),
            OperatorEvent::Ended { .. }
        ));

        link.send_event(OperatorEvent::Dtmf {
            call_id: "call-a".into(),
            signal: crate::services::trunk::bridge::DtmfSignal {
                digit: '5',
                duration_ms: 160,
                source: crate::services::trunk::bridge::DtmfSource::SipInfo,
            },
        });
        assert!(matches!(
            events.recv().await.unwrap(),
            OperatorEvent::Dtmf { .. }
        ));
        assert_eq!(link.diagnostics().dtmf_events, 2);
    }
}
