//! One short-lived quote per hosted line. Creating a quote does no IO.
//! Only a confirmed, single-use quote can reach the actor's create path.
use super::*;
use super::super::{account_runtime::local_nonce, rpc_calls::dial_number, call_control::RemoteAnswer};
use std::time::Duration;
use zeroize::Zeroizing;
use crate::services::trunk::operator::HostedInvite;

const DENIED: &str = "app_account_outbound_confirmation_required";
const BUSY: &str = "app_account_call_operation_pending";
const INVALID: &str = "app_account_request_invalid";
const VALID_FOR: Duration = Duration::from_secs(60);
const TRUNK_REVIEW: Duration = Duration::from_secs(30);

struct TrunkLeg {
    id: String,
    dialog: tokio::sync::watch::Receiver<()>,
    _review: oneshot::Sender<()>,
}
impl TrunkLeg {
    fn open(&self) -> bool { self.dialog.has_changed().is_ok() }
}

fn sip_user(uri: &str) -> Option<&str> {
    let (user, host) = uri.strip_prefix("sip:")?.split_once('@')?;
    if user.is_empty() || host.is_empty() || host.contains('@') || uri.bytes().any(|c| c.is_ascii_whitespace() || c.is_ascii_control()) { return None; }
    Some(user)
}

struct Quote {
    nonce: Zeroizing<String>, target: Zeroizing<String>, expires: Instant, offer: PlainAudioOffer,
    trunk: Option<TrunkLeg>,
}
#[derive(Default)]
pub(super) struct DialState { quote: Option<Quote>, pending: bool }
impl DialState {
    fn consume(&mut self, target: &str, nonce: &str, confirmed: bool, trunk: bool, now: Instant) -> Result<Quote, &'static str> {
        if self.pending { return Err(BUSY); }
        let quote = self.quote.as_ref().ok_or(DENIED)?;
        if !confirmed || now >= quote.expires || quote.target.as_str() != target || quote.nonce.as_str() != nonce
            || quote.trunk.is_some() != trunk || quote.trunk.as_ref().is_some_and(|leg| !leg.open()) { return Err(DENIED); }
        self.pending = true;
        self.quote.take().ok_or(DENIED)
    }
}
struct Reservation(Arc<CallService>);
impl Drop for Reservation { fn drop(&mut self) { lock(&self.0.outbound).pending = false; } }

impl CallService {
    pub(in super::super) fn outbound_enabled(&self) -> bool { self.settings.outbound_calls }
    pub(in super::super) fn trunk_outbound_enabled(&self) -> bool { self.settings.trunk_outbound }
    fn can_dial(&self, trunk: bool) -> Result<(), &'static str> {
        let enabled = if trunk { self.settings.trunk_outbound } else { self.settings.outbound_calls };
        if !enabled { return Err("app_account_outbound_unsupported"); }
        if !self.ready() { return Err(UNAVAILABLE); }
        if self.active_count() != 0 || lock(&self.calls).len() >= MAX_CALLS { return Err(BUSY); }
        Ok(())
    }
    fn decline(&self, quote: Option<Quote>) {
        if let Some(leg) = quote.and_then(|q| q.trunk).filter(TrunkLeg::open) {
            self.operator.send_event(OperatorEvent::Unavailable { call_id: leg.id });
        }
    }
    pub(super) fn clear_outbound(&self) {
        let previous = lock(&self.outbound).quote.take();
        self.decline(previous);
    }
    fn trunk_quote(&self, invite: &HostedInvite, review: oneshot::Sender<()>) -> Result<Quote, &'static str> {
        self.can_dial(true)?;
        let profile = self.settings.trunk.as_ref().filter(|p| p.enabled).ok_or(DENIED)?;
        if invite.dialog.has_changed().is_err() || self.operator.trunk_local_ip() != Some(invite.local_ip)
            || self.settings.bind_ip != invite.local_ip || sip_user(&invite.caller) != Some(profile.outgoing_binding.trim()) {
            return Err(DENIED);
        }
        let target = sip_user(&invite.callee).filter(|s| dial_number(s)).ok_or(INVALID)?;
        let offer = PlainAudioOffer::trunk(&invite.sdp, true).and_then(|o| o.restrict(&profile.codec_allow)).map_err(|e| e.code())?;
        let peer = offer.endpoint().map_err(|e| e.code())?;
        if peer.ip() != invite.peer_ip || peer.is_ipv4() != invite.local_ip.is_ipv4() { return Err(INVALID); }
        Ok(Quote { target: Zeroizing::new(target.to_owned()), nonce: Zeroizing::new(local_nonce()?), offer,
            expires: Instant::now() + TRUNK_REVIEW,
            trunk: Some(TrunkLeg { id: invite.id.clone(), dialog: invite.dialog.clone(), _review: review }) })
    }
    pub(super) async fn review_trunk(self: &Arc<Self>, mut invite: HostedInvite) {
        let (tx, done) = oneshot::channel();
        let Ok(quote) = self.trunk_quote(&invite, tx) else {
            self.operator.send_event(OperatorEvent::Unavailable { call_id: invite.id }); return;
        };
        let Some(mut tasks) = self.task_admission().await else { self.decline(Some(quote)); return; };
        let expires = quote.expires;
        let mut state = lock(&self.outbound);
        if state.pending || state.quote.as_ref().is_some_and(|q| q.expires > Instant::now() && q.trunk.as_ref().is_none_or(TrunkLeg::open))
            || !self.accepting.load(Ordering::SeqCst) || invite.dialog.has_changed().is_err() {
            drop(state); self.decline(Some(quote)); return;
        }
        let previous = state.quote.replace(quote);
        drop(state); self.decline(previous);
        let weak = Arc::downgrade(self);
        let id = invite.id;
        tasks.push(tokio::spawn(async move {
            tokio::select! {
                _ = done => return,
                _ = invite.dialog.changed() => {},
                _ = tokio::time::sleep_until(expires.into()) => {},
            }
            if let Some(service) = weak.upgrade() {
                let stale = lock(&service.outbound).quote.take_if(|q| q.trunk.as_ref().is_some_and(|leg| leg.id == id));
                service.decline(stale);
            }
        }));
    }
    pub(in super::super) fn pending_trunk(&self) -> Option<super::super::account_runtime::TrunkReview> {
        self.can_dial(true).ok()?;
        let state = lock(&self.outbound);
        let q = state.quote.as_ref()?;
        let left = q.expires.checked_duration_since(Instant::now())?.as_millis() as u64;
        if !q.trunk.as_ref()?.open() || left == 0 { return None; }
        Some(super::super::account_runtime::TrunkReview { target: q.target.to_string(), confirmation: q.nonce.to_string(), remaining_ms: left })
    }
    pub(in super::super) fn reject_trunk(&self, target: &str, nonce: &str) -> Result<(), &'static str> {
        let removed = lock(&self.outbound).quote.take_if(|q| q.trunk.is_some() && q.target.as_str() == target && q.nonce.as_str() == nonce);
        if removed.is_none() { return Err(DENIED); }
        self.decline(removed); Ok(())
    }
    pub(in super::super) fn prepare_dial(&self, target: &str, sdp: &[u8]) -> Result<String, &'static str> {
        self.can_dial(false)?;
        if !dial_number(target) { return Err(INVALID); }
        let offer = PlainAudioOffer::trunk(sdp, true).map_err(|e| e.code())?;
        let peer = offer.endpoint().map_err(|e| e.code())?;
        if peer.is_ipv4() != self.settings.bind_ip.is_ipv4() { return Err(INVALID); }
        let nonce = local_nonce()?;
        let mut state = lock(&self.outbound);
        if state.pending || state.quote.as_ref().is_some_and(|q| q.trunk.is_some()) { return Err(BUSY); }
        state.quote = Some(Quote { nonce: Zeroizing::new(nonce.clone()), target: Zeroizing::new(target.to_owned()),
            expires: Instant::now() + VALID_FOR, offer, trunk: None });
        Ok(nonce)
    }
    pub(in super::super) async fn dial(self: &Arc<Self>, target: &str, nonce: &str, confirmed: bool, trunk: bool) -> Result<CallView, &'static str> {
        self.can_dial(trunk)?;
        let (tx, rx) = oneshot::channel();
        {
            let mut tasks = self.task_admission().await.ok_or(UNAVAILABLE)?;
            let quote = lock(&self.outbound).consume(target, nonce, confirmed, trunk, Instant::now())?;
            let reservation = Reservation(self.clone());
            let service = self.clone();
            tasks.push(tokio::spawn(Box::pin(async move {
                let leg = quote.trunk.as_ref().map(|leg| (leg.id.clone(), leg.dialog.clone()));
                let result = service.create_outbound(quote, &tx).await;
                drop(reservation);
                let (call, answer, started) = match result {
                    Ok(result) => result,
                    Err(code) => {
                        if let Some((call_id, dialog)) = leg {
                            if dialog.has_changed().is_ok() && service.find(&call_id).is_err() {
                                service.operator.send_event(OperatorEvent::Unavailable { call_id });
                            }
                        }
                        let _ = tx.send(Err(code)); return;
                    }
                };
                if tx.send(Ok(call.view())).is_err() { call.retire(); return; }
                service.wait_for_answer(call, answer, started).await;
            })));
        }
        rx.await.unwrap_or(Err(SCOPE))
    }
    async fn create_outbound(self: &Arc<Self>, quote: Quote, waiter: &oneshot::Sender<Result<CallView, &'static str>>)
        -> Result<(Arc<Call>, oneshot::Receiver<RemoteAnswer>, Instant), &'static str> {
        let (owner, scope) = lock(&self.bound).as_ref().map(|b| (b.owner.clone(), b.scope.clone())).ok_or(SCOPE)?;
        let policy = self.settings.native_lifecycle.ok_or(UNAVAILABLE)?;
        let id = match &quote.trunk { Some(leg) => leg.id.clone(), None => local_nonce()? };
        if id.len() != 32 || !id.bytes().all(|v| v.is_ascii_hexdigit()) || self.find(&id).is_ok() { return Err(INVALID); }
        let session_id = u64::from_str_radix(&id[..15], 16).map_err(|_| INVALID)?;
        let socket = audio::OutboundSocket::reserve(&owner, &scope, self.settings.bind_ip).await.map_err(|e| e.code())?;
        let local = socket.local();
        if quote.offer.endpoint().map_err(|e| e.code())? == local { return Err(INVALID); }
        let body = quote.offer.render_offer(session_id, local).map_err(|e| e.code())?;
        self.can_dial(quote.trunk.is_some())?;
        if waiter.is_closed() || !self.matches(&owner, &scope) || Instant::now() >= quote.expires
            || quote.trunk.as_ref().is_some_and(|leg| !leg.open()) { return Err(DENIED); }
        let started = Instant::now();
        let dialog = quote.trunk.as_ref().map(|leg| leg.dialog.clone());
        let dialing = self.backend.create_call(&owner, &scope, &quote.target, &body, policy.config(), quote.expires, dialog.clone()).await.map_err(call_error)?;
        let ticket = dialing.ticket;
        // A concurrently admitted incoming call wins. Never evict it and
        // never leave a known remote ID behind on a failed local admission.
        let admitted = (|| {
            self.can_dial(quote.trunk.is_some())?;
            if waiter.is_closed() || !self.original(&ticket) || dialog.as_ref().is_some_and(|leg| leg.has_changed().is_err()) { return Err(SCOPE); }
            let socket = socket.attach(&ticket).map_err(|e| e.code())?;
            let history = history::outgoing(&self.database, &self.run, &id, &quote.target)?;
            let call = Arc::new(Call { id: id.clone(), trunk_dialog: dialog, ticket: ticket.captured_copy(), offer: quote.offer,
                caller: quote.target.to_string(), history, received: super::super::account_runtime::unix_now(),
                cancelled: AtomicBool::new(false), changed: tokio::sync::Notify::new(), operation: AsyncMutex::new(()),
                state: Mutex::new(State { phase: Phase::Dialing, socket: Some(socket), local: Some(local), media: None,
                    connected: None, release_attempted: false, accept_queued: false, end_queued: false, ring_deadline: None, error: None }),
                watch: AsyncMutex::new(None), native_timing: Mutex::new(Some(policy.bind(&ticket))), keepalive: AsyncMutex::new(None),
                notice_snapshot: Mutex::new(None), notice_task: AsyncMutex::new(None), notice_error: Mutex::new(None), invite_consumed: AtomicBool::new(false) });
            self.watch_original(&call);
            lock(&self.calls).insert(id, call.clone());
            if !self.accepting.load(Ordering::SeqCst) { call.retire(); }
            Ok(call)
        })();
        let call = match admitted {
            Ok(call) => call,
            Err(code) => {
                if ticket.is_live() { let _ = self.backend.call(&owner, &scope, &ticket, CallOperation::Release, &[]).await; }
                return Err(code);
            }
        };
        if !self.active(&call) { call.retire(); return Err(SCOPE); }
        Ok((call, dialing.answer, started))
    }
    async fn wait_for_answer(self: &Arc<Self>, call: Arc<Call>, answer: oneshot::Receiver<RemoteAnswer>, started: Instant) {
        let received = tokio::select! { biased;
            _ = call.ticket.revoked() => return,
            _ = tokio::time::sleep_until((started + MAX_RINGING).into()) => Err("app_account_outbound_unanswered"),
            result = answer => result.map_err(|_| SCOPE),
        };
        let _guard = call.operation.lock().await;
        if !call.ticket.is_live() { return; }
        let result = match received {
            Ok(answer) => self.connect_outbound(&call, answer, started).await,
            Err(code) => Err(code),
        };
        if let Err(code) = result {
            if call.ticket.is_live() { lock(&call.state).error.get_or_insert(code); }
            let _ = self.finish(&call, true).await;
        }
    }
    async fn connect_outbound(self: &Arc<Self>, call: &Arc<Call>, answer: RemoteAnswer, started: Instant) -> Result<(), &'static str> {
        if !self.active(call) { return Err(SCOPE); }
        let socket = {
            let mut state = lock(&call.state);
            if state.phase != Phase::Dialing || state.end_queued { return Err(SCOPE); }
            state.phase = Phase::Accepting;
            state.socket.take().ok_or(SCOPE)?
        };
        let (plan, selected) = MediaEndpointPlan::for_remote_answer(&answer, &call.ticket, &call.offer,
            self.settings.profile.clone(), self.settings.content_direct).map_err(|e| e.code())?;
        let trunk_answer = if call.trunk_dialog.is_some() {
            let local = socket.address(&call.ticket).ok_or(SCOPE)?;
            Some(selected.with_local_endpoint(&call.ticket, local).map_err(|e| e.code())?.to_vec())
        } else { None };
        let relay = socket.for_outbound(&call.ticket, &call.offer, &selected, Some(self.operator.media_metrics())).map_err(|e| e.code())?;
        lock(&call.native_timing).as_mut().ok_or(SCOPE)?.remote_accepted(&call.ticket, &answer, started, Instant::now())?;
        self.start_native_keepalive(call);
        let (handle, ready) = if self.settings.content_direct {
            audio::spawn_routed(plan, self.backend.media_profile(&call.ticket).ok_or(SCOPE)?, relay)
        } else { audio::spawn(plan, self.settings.connector.clone(), relay) }.map_err(|e| e.code())?;
        self.connect_audio(call, handle, ready, trunk_answer).await
    }
}
