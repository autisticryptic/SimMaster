//! Original-run call supervisor. Notifications, native semantic
//! results, actual media ownership and API/Trunk connected state stay separate.
//! No outbound SDK/IMS/CS/cost lookup or new owner is synthesized on delivery.
use super::{
    account_call_history::{self as history, HistoryTicket}, account_runs::{self, RunToken}, account_store,
    call_control::CallControlTicket, call_delivery::IncomingCallDelivery, call_settings::CallSettings,
    media_endpoint::{MediaEndpointPlan, MediaError}, native_audio_sdp::PlainAudioOffer, rpc_calls::{CallNoticeKind, CallOperation},
    runtime_backend::NativeHostingBackend, session::AttemptOwner, rpc_pending::RpcConnectionScope,
    tcp_mpath_audio::{self as audio, AudioHandle, BoundAudioSocket}, rpc_stream::RpcProperty, transport_actor::RuntimeError,
};
use crate::{platform::db::Database, services::trunk::{bridge::{OperatorCommand, OperatorEvent}, operator::OperatorLink, runtime::TrunkRuntime}};
use serde::Serialize;
use std::{collections::BTreeMap, fmt, future::Future, pin::Pin, sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering}}, task::Poll, time::Instant};
use tokio::{sync::{broadcast, oneshot, Mutex as AsyncMutex}, task::JoinHandle};
const SCOPE: &str = "app_account_call_scope_invalid";
const UNAVAILABLE: &str = "app_account_call_runtime_unavailable";
const MAX_CALLS: usize = 128;
const MAX_ACTIVE: usize = 16;
// Local ceiling for a lost remote Release. It only runs while unattended,
// independently of SIP/SDK transaction and notification deadlines.
const MAX_RINGING: std::time::Duration = std::time::Duration::from_secs(120);
#[path="account_call_maintenance.rs"]
mod maintenance;
#[path="account_call_notification_runtime.rs"]
mod notifications;
#[path="account_invite_notifications.rs"]
mod invites;
#[path="account_outbound.rs"]
mod outbound;
fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> { value.lock().unwrap_or_else(|poison| poison.into_inner()) }
fn call_error(error:RuntimeError)->&'static str{match error{
    RuntimeError::CallRejected=>"app_account_call_rejected",RuntimeError::CallNotReady=>"app_account_call_not_ready",
    RuntimeError::Backpressure=>"app_account_call_backpressure",RuntimeError::Timeout=>"app_account_call_timeout",
    RuntimeError::Protocol=>"app_account_call_protocol_invalid",_=>SCOPE,
}}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase { Checking, Ringing, Dialing, Accepting, Connected, Ending, Ended, Failed }
impl Phase { fn name(self) -> &'static str { match self { Self::Checking=>"checking",Self::Ringing=>"ringing",Self::Dialing=>"dialing",Self::Accepting=>"accepting",Self::Connected=>"connected",Self::Ending=>"ending",Self::Ended=>"ended",Self::Failed=>"failed" } } }
struct State { phase: Phase, error: Option<&'static str>, socket: Option<BoundAudioSocket>, local:Option<std::net::SocketAddr>, media: Option<Arc<AudioHandle>>, connected: Option<Instant>, release_attempted:bool, accept_queued:bool, end_queued:bool, ring_deadline: Option<Instant> }
impl State {
    fn unattended_until(&self) -> Option<Instant> {
        if self.phase == Phase::Ringing && !self.accept_queued && !self.end_queued { self.ring_deadline } else { None }
    }
}
struct Call { id: String, ticket: CallControlTicket, offer: PlainAudioOffer, caller: String, history: HistoryTicket,
    trunk_dialog: Option<tokio::sync::watch::Receiver<()>>,
    received: u64, cancelled: AtomicBool, changed: tokio::sync::Notify, operation: AsyncMutex<()>, state: Mutex<State>, watch: AsyncMutex<Option<JoinHandle<()>>>,
    native_timing:Mutex<Option<super::native_call_lifecycle::NativeCallTiming>>,keepalive:AsyncMutex<Option<JoinHandle<()>>>,
    notice_snapshot:Mutex<Option<Result<Option<Box<dyn super::account_call_notifications::CallNoticeSnapshot>>,&'static str>>>,
    notice_task:AsyncMutex<Option<JoinHandle<()>>>,notice_error:Mutex<Option<&'static str>>,invite_consumed:AtomicBool }
impl Call {
    fn expire_unanswered(&self, now: Instant) -> bool {
        // Serialize with answer and hangup admission. A stale timer must
        // never terminate an already queued answer, even before its RPC.
        let mut state = lock(&self.state);
        if !self.ticket.is_live() || self.cancelled.load(Ordering::SeqCst)
            || !state.unattended_until().is_some_and(|at| now >= at) { return false; }
        state.end_queued = true;
        state.error = Some("app_account_call_unanswered");
        true
    }
    fn retire(&self) { self.cancelled.store(true,Ordering::SeqCst); self.ticket.revoke(); let mut state=lock(&self.state);
        state.socket.take(); if let Some(media)=&state.media { media.retire(); } }
    fn view(&self) -> CallView {
        let(phase,media_active,local,error,traffic)={let state=lock(&self.state);(state.phase,
            state.phase==Phase::Connected&&self.ticket.is_live()&&state.media.as_ref().is_some_and(|media|media.scope().is_open()),state.local,state.error,
            state.media.as_ref().map(|media| media.rtp_snapshot()))};
        let (rtp_uplink_packets, rtp_downlink_packets, rtp_quality) = traffic
            .map_or((0, 0, None), |(up, down, stats)| (up, down, Some(stats)));
        // SDP rendering does not retain the call-state lock or affect action
        // admission. Read-only polling cannot reject a legitimate answer.
        let sdp=local.and_then(|local|self.offer.with_local_endpoint(&self.ticket,local).ok()).and_then(|body|std::str::from_utf8(&body).ok().map(str::to_owned));
        CallView{id:self.id.clone(),history_id:self.history.id(),phase:phase.name(),received_at_unix_seconds:self.received,peer:self.caller.clone(),
            peer_source:if self.ticket.outbound(){"outbound_target"}else{"native_invitation_peer"},
            media_active:media_active&&self.ticket.is_live(),rtp_uplink_packets,rtp_downlink_packets,rtp_quality,sdp,last_error:error,notification_error:*lock(&self.notice_error),
            answered_elsewhere: (phase == Phase::Ended && self.ticket.answered_elsewhere()).then_some(true),
            sdk_invite_notification:self.invite_consumed.load(Ordering::SeqCst).then_some("consumed")}
    }
}
#[derive(Clone, Serialize)]
pub struct CallView { pub id:String,pub history_id:i64,pub phase:&'static str,pub received_at_unix_seconds:u64,pub peer:String,
    pub peer_source:&'static str,pub media_active:bool,pub sdp:Option<String>,pub last_error:Option<&'static str>,
    pub rtp_uplink_packets:u64,pub rtp_downlink_packets:u64,
    #[serde(skip_serializing_if="Option::is_none")]
    rtp_quality: Option<audio::RtpQuality>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub answered_elsewhere:Option<bool>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub notification_error:Option<&'static str>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub sdk_invite_notification:Option<&'static str> }
impl fmt::Debug for CallView { fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {f.write_str("AppCallView(<redacted>)")} }
struct Binding { owner:AttemptOwner,scope:RpcConnectionScope }
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InviteRejection { NotReady, MissingOffer, InvalidOffer, UnsupportedAudio, CodecMismatch, Capacity }

#[derive(Clone, Copy, Debug, Serialize)]
pub struct RejectedInvite {
    pub reason: InviteRejection,
    pub received_at_unix_seconds: u64,
}
pub(super) struct CallService { database:Arc<Database>,run:Arc<RunToken>,backend:Arc<NativeHostingBackend>,settings:CallSettings,expiry:Option<u64>,
    outbound: Mutex<outbound::DialState>,
    rejected_invite: Mutex<Option<RejectedInvite>>,
    bound:Mutex<Option<Binding>>,accepting:AtomicBool,quiescent:AtomicBool,changed:tokio::sync::Notify,calls:Mutex<BTreeMap<String,Arc<Call>>>,
    tasks:AsyncMutex<Vec<JoinHandle<()>>>,commands:AsyncMutex<Option<JoinHandle<()>>>,operator:OperatorLink,trunk:TrunkRuntime,
    notice_planner:Option<Arc<dyn super::account_notifications::NoticePlanner>>,invites:Mutex<invites::InviteQueue> }
impl fmt::Debug for CallService { fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {f.write_str("CallService(<redacted>)")} }
impl CallService {
    pub(super) fn new(database:Arc<Database>,run:Arc<RunToken>,backend:Arc<NativeHostingBackend>,settings:CallSettings,expiry:Option<u64>)->Arc<Self> {
        let operator=OperatorLink::default();operator.set_ready(false);
        let trunk=TrunkRuntime::with_operator(operator.clone());
        Arc::new(Self {database,run,backend,settings,expiry,bound:Mutex::new(None),accepting:AtomicBool::new(false),quiescent:AtomicBool::new(false),changed:tokio::sync::Notify::new(),
            outbound: Mutex::new(outbound::DialState::default()),
            rejected_invite: Mutex::new(None),
            calls:Mutex::new(BTreeMap::new()),tasks:AsyncMutex::new(Vec::new()),commands:AsyncMutex::new(None),operator,trunk,notice_planner:None,invites:Mutex::new(invites::InviteQueue::default())})
    }
    pub(super) fn with_notifications(mut self:Arc<Self>,planner:Option<Arc<dyn super::account_notifications::NoticePlanner>>)->Arc<Self>{
        Arc::get_mut(&mut self).expect("unpublished call service").notice_planner=planner;self
    }
    fn configuration_current(&self)->bool { if self.expiry.is_some_and(|at|at<=super::account_runtime::unix_now()){return false;}
        self.database.with_conn(|conn| {
        let metadata=account_store::metadata(conn,self.run.line_id())?.ok_or(SCOPE)?;
        Ok(metadata.revision==self.run.revision()&&account_runs::runtime_matches(conn,&self.run)?)
    }).unwrap_or(false) }
    fn matches(&self,owner:&AttemptOwner,scope:&RpcConnectionScope)->bool { lock(&self.bound).as_ref()
        .is_some_and(|bound|bound.owner==*owner&&bound.scope.matches(scope)&&scope.is_open())&&self.configuration_current() }
    pub(super) fn ready(&self)->bool {
        if !self.accepting.load(Ordering::SeqCst)||!self.operator.incoming_call_allowed()||!self.configuration_current(){return false;}
        let current=lock(&self.bound).as_ref().is_some_and(|bound|bound.scope.is_open()
            &&self.backend.original_call_receiver_ready(&bound.owner,&bound.scope));
        current&&self.operator.has_command_consumer()&&(!self.settings.trunk.as_ref().is_some_and(|profile|profile.enabled)
            ||self.operator.trunk_local_ip().is_some()&&self.operator.has_trunk_consumer())
    }
    pub(super) async fn start(self:&Arc<Self>,owner:&AttemptOwner,scope:&RpcConnectionScope)->Result<(),&'static str> {
        if !scope.is_open()||!self.configuration_current()||!self.backend.original_call_receiver_ready(owner,scope){return Err(SCOPE);}
        {let mut bound=lock(&self.bound);if let Some(original)=bound.as_ref(){
            if original.owner==*owner&&original.scope.matches(scope){return Ok(());}return Err(SCOPE);
        }*bound=Some(Binding{owner:owner.clone(),scope:scope.clone()});}
        self.accepting.store(true,Ordering::SeqCst);
        let hosted = if self.settings.trunk_outbound {
            Some(self.operator.subscribe_hosted_invites().ok_or(UNAVAILABLE)?)
        } else { None };
        let receiver=self.operator.subscribe_commands();let weak=Arc::downgrade(self);let mut command=self.commands.lock().await;
        *command=Some(tokio::spawn(command_loop(weak,receiver,hosted)));drop(command);
        if let Some(profile)=&self.settings.trunk{self.trunk.activate_profile(profile).await;}
        if !self.matches(owner,scope){self.retire();return Err(SCOPE);}
        self.accepting.store(true,Ordering::SeqCst);self.operator.set_ready(true);Ok(())
    }
    pub(super) fn retire(&self) { self.accepting.store(false,Ordering::SeqCst);self.changed.notify_waiters();self.operator.set_ready(false);
        self.clear_outbound();
        lock(&self.invites).retire();
        for call in lock(&self.calls).values(){call.retire();} }
    async fn stopped(&self){loop{let wake=self.changed.notified();tokio::pin!(wake);wake.as_mut().enable();if !self.accepting.load(Ordering::SeqCst){return;}wake.await;}}
    fn find(&self,id:&str)->Result<Arc<Call>,&'static str>{lock(&self.calls).get(id).cloned().ok_or("app_account_call_not_found")}
    pub(super) fn active_count(&self) -> usize {
        lock(&self.calls).values().filter(|call| !matches!(lock(&call.state).phase, Phase::Ended | Phase::Failed)).count()
    }
    fn original(&self,ticket:&CallControlTicket)->bool{self.matches(ticket.owner(),&ticket.connection_scope())}
    fn active(&self,call:&Call)->bool{self.accepting.load(Ordering::SeqCst)&&self.operator.incoming_call_allowed()&&self.original(&call.ticket)&&call.ticket.is_live()&&!call.cancelled.load(Ordering::SeqCst)
        && call.trunk_dialog.as_ref().is_none_or(|dialog| dialog.has_changed().is_ok())}
    pub(super) fn list(&self)->Result<Vec<CallView>,&'static str>{if !self.configuration_current(){return Err(SCOPE);}Ok(lock(&self.calls).values().map(|call|call.view()).collect())}
    pub(super) fn get(&self,id:&str)->Result<CallView,&'static str>{if !self.configuration_current(){return Err(SCOPE);}Ok(self.find(id)?.view())}
    pub(super) fn operator(&self)->OperatorLink{self.operator.clone()}
    #[cfg(test)]
    pub(super) fn invite_holders_for_test(&self)->usize{lock(&self.invites).retained_holders()}
    pub(super) async fn trunk_status(&self)->crate::services::trunk::runtime::TrunkRuntimeStatus{self.trunk.status().await}
    /// Report only the configured handoff and local driver state. No SIP
    /// addresses, credentials, or claims about the remote handset or audio.
    pub(super) async fn answer_path(&self) -> &'static str {
        use crate::{platform::config::TrunkRegistrationMode, services::trunk::runtime::{TrunkPhase, TrunkStage}};
        let Some(profile) = self.settings.trunk.as_ref().filter(|p| p.enabled) else { return "external_rtp"; };
        let status = self.trunk.snapshot().await;
        if status.phase == TrunkPhase::Degraded { return "trunk_degraded"; }
        if !status.enabled || status.registration_mode != profile.registration_mode
            || !self.operator.has_trunk_consumer() || self.operator.trunk_local_ip().is_none() {
            return "trunk_pending";
        }
        match (status.registration_mode, status.phase, status.stage) {
            (TrunkRegistrationMode::StaticPeer, TrunkPhase::Ready, TrunkStage::Listening) => "trunk_listening",
            (TrunkRegistrationMode::OutboundRegister, TrunkPhase::Registered, TrunkStage::Registered) if status.registered => "trunk_registered",
            _ => "trunk_pending",
        }
    }
    /// Install once, before publishing the call. Ringing has no media actor yet,
    /// but still owns history/Trunk state which must end with its original scope.
    fn watch_original(self: &Arc<Self>, call: &Arc<Call>) {
        let weak = Arc::downgrade(self); let original = call.clone();
        let mut watch = call.watch.try_lock().expect("unpublished original call watcher");
        debug_assert!(watch.is_none());
        *watch = Some(tokio::spawn(async move {
            let mut dialog = original.trunk_dialog.clone();
            loop {
                let changed = original.changed.notified(); tokio::pin!(changed); changed.as_mut().enable();
                let (media, deadline) = {
                    let state = lock(&original.state);
                    (state.media.as_ref().map(|media| media.scope()), state.unattended_until())
                };
                tokio::select! { biased;
                    _ = original.ticket.revoked() => break,
                    _ = async { if let Some(dialog) = &mut dialog { let _ = dialog.changed().await; } else { std::future::pending::<()>().await; } } => {
                        original.retire(); break;
                    }
                    _ = async { if let Some(scope) = media { scope.closed().await; } else { std::future::pending::<()>().await; } } => break,
                    _ = async { if let Some(at) = deadline { tokio::time::sleep_until(at.into()).await; } else { std::future::pending::<()>().await; } } => {
                        if original.expire_unanswered(Instant::now()) {
                            original.retire();
                            break;
                        }
                    }
                    _ = changed => {},
                }
            }
            if let Some(service) = weak.upgrade() {
                let _guard = original.operation.lock().await;
                if let Err(code) = service.finish(&original, true).await { lock(&original.state).error.get_or_insert(code); }
            }
        }));
    }
    pub(super) fn rejected_invite(&self) -> Option<RejectedInvite> { *lock(&self.rejected_invite) }

    async fn decline_invite(&self, incoming: &IncomingCallDelivery, reason: InviteRejection) -> Result<(), &'static str> {
        // This is a local decision on an authenticated invitation. It has no
        // history row or media worker, and must never carry peer/SDP bytes.
        *lock(&self.rejected_invite) = Some(RejectedInvite {
            reason, received_at_unix_seconds: super::account_runtime::unix_now(),
        });
        self.backend.complete_call(incoming.owner(), &incoming.connection_scope(), incoming.ticket(), false, &[])
            .await.map_err(|_| SCOPE)?;
        Ok(())
    }
    pub(super) async fn delivery(self:&Arc<Self>,incoming:&IncomingCallDelivery)->Result<(),&'static str>{
        let owner=incoming.owner();let scope=incoming.connection_scope();
        if !self.matches(owner,&scope){return Err(SCOPE);}
        match incoming.notice().kind(){
            CallNoticeKind::Released=>{
                if let Some(ticket)=incoming.control_ticket(){
                    let call=lock(&self.calls).values().find(|call|call.ticket.same_call(ticket)).cloned();
                    if let Some(call)=call{call.retire();let weak=Arc::downgrade(self);self.spawn_task(async move{if let Some(service)=weak.upgrade(){let _guard=call.operation.lock().await;let _=service.finish(&call,false).await;}}).await;}
                }
                self.backend.complete_call(owner,&scope,incoming.ticket(),true,&[]).await.map_err(|_|SCOPE)?;Ok(())
            }
            CallNoticeKind::Accepted=>{
                self.backend.complete_call(owner,&scope,incoming.ticket(),true,&[]).await.map_err(|_|SCOPE)?;
                if let Some(ticket) = incoming.control_ticket().filter(|t| t.outbound()) { ticket.deliver_answer(incoming); }
                Ok(())
            }
            CallNoticeKind::Invited=>{
                if !self.ready(){return self.decline_invite(incoming, InviteRejection::NotReady).await;}
                let Some(ticket)=incoming.control_ticket()else{
                    self.backend.complete_call(owner,&scope,incoming.ticket(),true,&[]).await.map_err(|_|SCOPE)?;return Ok(());
                };
                if ticket.answered_elsewhere() || ticket.remote_released() {
                    self.backend.complete_call(owner,&scope,incoming.ticket(),true,&[]).await.map_err(|_|SCOPE)?;return Ok(());
                }
                let allow = self.settings.trunk.as_ref().map(|p| p.codec_allow.as_slice()).unwrap_or(&[]);
                let offer = match PlainAudioOffer::native(incoming.notice(), ticket, true) {
                    Ok(offer) => offer,
                    Err(error) => {
                        let reason = match error {
                            MediaError::MissingProperty => InviteRejection::MissingOffer,
                            MediaError::Configuration => InviteRejection::UnsupportedAudio,
                            MediaError::Scope => InviteRejection::NotReady,
                            _ => InviteRejection::InvalidOffer,
                        };
                        return self.decline_invite(incoming, reason).await;
                    }
                };
                let Ok(offer) = offer.restrict(allow) else {
                    return self.decline_invite(incoming, InviteRejection::CodecMismatch).await;
                };
                let data=incoming.notice().data_for(owner,&scope).ok_or(SCOPE)?;
                let caller = data.peer.and_then(super::rpc_calls::invitation_peer).unwrap_or_default().to_owned();
                let id=super::account_runtime::local_nonce()?;
                let active=self.active_count();
                if active>=MAX_ACTIVE{
                    return self.decline_invite(incoming, InviteRejection::Capacity).await;
                }
                let evict={let calls=lock(&self.calls);if calls.len()>=MAX_CALLS{
                    calls.values().find(|call|lock(&call.state).phase==Phase::Ended).cloned()
                }else{None}};
                if let Some(old)=evict{
                    let mut watch=old.watch.lock().await;if let Some(task)=watch.as_mut(){let _=task.await;}watch.take();
                    lock(&self.calls).remove(&old.id);
                }
                if lock(&self.calls).len() >= MAX_CALLS{
                    return self.decline_invite(incoming, InviteRejection::Capacity).await;
                }
                let notice_snapshot=if self.settings.call_notifications{
                    self.notice_planner.as_ref().ok_or("app_account_call_notification_unavailable").and_then(|planner|planner.capture_calls())
                }else{Ok(None)};
                let history=history::insert(&self.database,&self.run,&id,&caller)?;
                let native_timing=self.settings.native_lifecycle.map(|policy|policy.bind(ticket));
                let call=Arc::new(Call{id:id.clone(),trunk_dialog:None,ticket:ticket.captured_copy(),offer,caller,history,received:super::account_runtime::unix_now(),cancelled:AtomicBool::new(false),changed:tokio::sync::Notify::new(),
                    operation:AsyncMutex::new(()),state:Mutex::new(State{phase:Phase::Checking,error:None,socket:None,local:None,media:None,connected:None,release_attempted:false,accept_queued:false,end_queued:false,ring_deadline:None}),watch:AsyncMutex::new(None),
                    native_timing:Mutex::new(native_timing),keepalive:AsyncMutex::new(None),notice_snapshot:Mutex::new(Some(notice_snapshot)),notice_task:AsyncMutex::new(None),notice_error:Mutex::new(None),invite_consumed:AtomicBool::new(false)});
                self.watch_original(&call);
                // Clear in delivery order. A delayed Inform from an older call
                // must not clear a more recent decline on this line.
                *lock(&self.rejected_invite) = None;
                lock(&self.calls).insert(id,call.clone()); lock(&self.invites).wake();
                if self.backend.complete_call(owner,&scope,incoming.ticket(),true,&[]).await.is_err(){call.retire();return Err(SCOPE);}
                let weak=Arc::downgrade(self);let admitted=self.spawn_task(async move{if let Some(service)=weak.upgrade(){
                    let _guard=call.operation.lock().await;if let Err(code)=service.ring(&call).await{lock(&call.state).error=Some(code);let _=service.finish(&call,true).await;}
                }}).await;if !admitted{return Err(UNAVAILABLE);}Ok(())
            }
        }
    }
    /// Acquire/reap admission before changing a call's queued state. A caller
    /// cancelled while this lock is pending has not admitted an operation.
    async fn task_admission(&self) -> Option<tokio::sync::MutexGuard<'_, Vec<JoinHandle<()>>>> {
        if !self.accepting.load(Ordering::SeqCst) { return None; }
        let mut tasks = self.tasks.lock().await; let mut index = 0;
        while index < tasks.len() {
            if tasks[index].is_finished() {
                let result = (&mut tasks[index]).await;
                // Remove each consumed Join immediately, including if a later
                // join/lock acquisition is cancelled. Never repoll a ready Join.
                tasks.swap_remove(index);
                if result.is_err() { self.retire(); }
            } else { index += 1; }
        }
        if !self.accepting.load(Ordering::SeqCst) || tasks.len() >= 512 { return None; }
        Some(tasks)
    }
    async fn spawn_task<F>(&self,future:F)->bool where F:Future<Output=()>+Send+'static {
        let Some(mut tasks) = self.task_admission().await else { return false; };
        tasks.push(tokio::spawn(future)); true
    }
    async fn publish_state<T>(&self,call:&Call,work:impl FnOnce(&mut State)->T)->Result<T,&'static str>{
        let deadline=Instant::now()+std::time::Duration::from_millis(250);let mut work=Some(work);
        loop{
            if !self.active(call){return Err(SCOPE);}
            let published=call.ticket.with_media_gate(||{
                let Ok(mut state)=call.state.try_lock()else{return None;};
                if call.cancelled.load(Ordering::SeqCst){return None;}
                Some(work.take().expect("one original publication")(&mut state))
            }).ok_or(SCOPE)?;
            if let Some(value)=published{return Ok(value);}
            if Instant::now()>=deadline{return Err("app_account_call_timeout");}
            tokio::task::yield_now().await;
        }
    }
    async fn ring(&self,call:&Arc<Call>)->Result<(),&'static str>{
        let scope = call.ticket.connection_scope();
        let deadline = tokio::time::Instant::now() + self.settings.profile.rpc_timeout;
        // Batch completion may only queue the original invitation receipt.
        // CallNotReady is the actor's explicit PRE-admission result: no Inform
        // bytes/pending id were created. Retry only that result on the same
        // owner/ticket, under one fixed budget; never replay a submitted RPC.
        let result = loop {
            if !self.active(call) { return Err(SCOPE); }
            if tokio::time::Instant::now() >= deadline { return Err("app_account_call_timeout"); }
            let attempt = tokio::time::timeout_at(deadline, self.backend.call(
                call.ticket.owner(), &scope, &call.ticket, CallOperation::Inform, &[],
            )).await.map_err(|_| "app_account_call_timeout")?;
            match attempt {
                Ok(result) => break result,
                Err(RuntimeError::CallNotReady) => {
                    let wake = (tokio::time::Instant::now() + std::time::Duration::from_millis(10)).min(deadline);
                    tokio::select! { biased;
                        _ = call.ticket.revoked() => return Err(SCOPE),
                        _ = self.stopped() => return Err(SCOPE),
                        _ = tokio::time::sleep_until(wake) => {},
                    }
                }
                Err(error) => return Err(call_error(error)),
            }
        };
        if !result.accepted()||!self.active(call){return Err("app_account_call_rejected");}
        let socket=BoundAudioSocket::bind(&call.ticket,self.settings.bind_ip).await.map_err(|error|error.code())?;
        let address=socket.address(&call.ticket).ok_or(SCOPE)?;let body=call.offer.with_local_endpoint(&call.ticket,address).map_err(|error|error.code())?;
        if !self.active(call){return Err(SCOPE);}
        let mut socket=Some(socket);
        self.publish_state(call,|state|{
            state.socket=socket.take();state.local=Some(address);state.phase=Phase::Ringing;
            state.ring_deadline = Some(Instant::now() + MAX_RINGING);
        }).await?;
        call.changed.notify_waiters();
        self.start_call_notifications(call);
        call.ticket.with_media_gate(||self.operator.send_event(OperatorEvent::Incoming{call_id:call.id.clone(),caller:format!("sip:{}@app-account.invalid",if call.caller.is_empty(){"unknown"}else{call.caller.as_str()}),body:body.to_vec()})).ok_or(SCOPE)?;
        lock(&self.invites).wake(); Ok(())
    }
    pub(super) async fn accept(self:&Arc<Self>,id:&str,body:Vec<u8>)->Result<OperationWaiter,&'static str>{
        let call=self.find(id)?;if !self.active(&call)||lock(&call.state).phase!=Phase::Ringing{return Err(SCOPE);}
        let answer=PlainAudioOffer::trunk(&body,true).map_err(|error|error.code())?;call.offer.matching_payloads(&answer).map_err(|error|error.code())?;
        // Validate the local peer before committing an Accept to the provider.
        let peer = answer.endpoint().map_err(|error| error.code())?;
        let local = lock(&call.state).local.ok_or(SCOPE)?;
        if peer.is_ipv4() != local.is_ipv4() || peer == local { return Err(MediaError::Configuration.code()); }
        let mut tasks = self.task_admission().await.ok_or(SCOPE)?;
        if !self.active(&call) { return Err(SCOPE); }
        {let mut state=lock(&call.state);if state.phase!=Phase::Ringing||state.accept_queued||state.end_queued{return Err("app_account_call_operation_pending");}state.accept_queued=true;}
        call.changed.notify_waiters();
        // No suspension between queued-state mutation, retaining the task, and
        // constructing its cancellation-owning waiter.
        let(sender,receiver)=oneshot::channel();let service=self.clone();let original=call.clone();
        tasks.push(tokio::spawn(async move{let _guard=original.operation.lock().await;
            let result=service.accept_original(&original,answer).await;
            if let Err(code)=result{lock(&original.state).error=Some(code);let _=service.finish(&original,true).await;}
            let _=sender.send(result.map(|_|original.view()));
        }));
        Ok(OperationWaiter{call,service:Arc::downgrade(self),receiver,delivered:false})
    }
    /// A final SIP answer has already been ACKed by the bridge. If its SDP
    /// cannot be used, retire this ringing call so the watcher sends Ended
    /// (SIP BYE) and releases the original SDK call. API validation remains
    /// recoverable. Never cancel an answer already admitted by another task.
    fn reject_invalid_operator_answer(&self, id: &str, code: &'static str) {
        if !matches!(code, "jegotrip_media_configuration_invalid" | "jegotrip_media_protocol_invalid") { return; }
        let Ok(call) = self.find(id) else { return; };
        if !self.active(&call) { return; }
        {
            let mut state = lock(&call.state);
            if state.phase != Phase::Ringing || state.accept_queued || state.end_queued { return; }
            state.end_queued = true;
            state.error = Some(code);
        }
        call.retire();
    }
    async fn accept_original(self:&Arc<Self>,call:&Arc<Call>,answer:PlainAudioOffer)->Result<(),&'static str>{
        if !self.active(call){return Err(SCOPE);}let socket={let mut state=lock(&call.state);
            if state.phase!=Phase::Ringing{return Err(SCOPE);}state.phase=Phase::Accepting;state.socket.take().ok_or(SCOPE)?};
        call.changed.notify_waiters();
        let address=socket.address(&call.ticket).ok_or(SCOPE)?;let body=call.offer.native_answer(&answer,&call.ticket,address).map_err(|error|error.code())?;
        let scope=call.ticket.connection_scope();
        let result=if self.settings.native_lifecycle.is_some(){self.accept_control(call,&body).await?}
            else{self.backend.call(call.ticket.owner(),&scope,&call.ticket,CallOperation::Accept,&[RpcProperty{key:b"RseEx.SDP",value:&body}]).await.map_err(call_error)?};
        if !result.accepted()||!self.active(call){return Err("app_account_call_rejected");}
        let relay=socket.for_peer(&call.ticket,&call.offer,&answer,Some(self.operator.media_metrics())).map_err(|error|error.code())?;
        let (handle, ready) = if self.settings.content_direct {
            let router = self.backend.media_profile(&call.ticket).ok_or(SCOPE)?;
            let plan = MediaEndpointPlan::prepare_routed(&result, &call.ticket, self.settings.profile.clone()).map_err(|e| e.code())?;
            audio::spawn_routed(plan, router, relay)
        } else {
            let plan=MediaEndpointPlan::prepare_mpath(&result,&call.ticket,self.settings.profile.clone()).map_err(|error|error.code())?;
            audio::spawn(plan,self.settings.connector.clone(),relay)
        }.map_err(|error|error.code())?;
        self.connect_audio(call, handle, ready, None).await
    }
    async fn connect_audio(&self, call: &Arc<Call>, handle: AudioHandle, ready: audio::AudioWaiter, trunk_answer: Option<Vec<u8>>) -> Result<(), &'static str> {
        let handle=Arc::new(handle);
        lock(&call.state).media=Some(handle.clone());
        call.changed.notify_waiters();
        let ready=ready.await.map_err(|error|error.code())?;
        if !self.active(call)||!ready.original(&call.ticket,&handle.scope()){return Err(SCOPE);}
        self.publish_state(call,|state|{state.phase=Phase::Connected;state.connected=Some(Instant::now());}).await?;
        history::connected(&self.database,&call.history)?;
        call.ticket.with_media_gate(|| {
            if let Some(body) = trunk_answer {
                if !call.trunk_dialog.as_ref().is_some_and(|dialog| dialog.has_changed().is_ok()) { return Err(SCOPE); }
                self.operator.send_event(OperatorEvent::Answered { call_id: call.id.clone(), body });
            }
            self.operator.send_event(OperatorEvent::Connected{call_id:call.id.clone()});
            Ok(())
        }).ok_or(SCOPE)??;
        self.native_media_connected(call)?;
        Ok(())
    }
    pub(super) async fn hangup(self:&Arc<Self>,id:&str)->Result<OperationWaiter,&'static str>{
        self.queue_end(id, false).await
    }
    pub(super) async fn reject(self:&Arc<Self>,id:&str)->Result<OperationWaiter,&'static str>{
        self.queue_end(id, true).await
    }
    async fn queue_end(self:&Arc<Self>, id:&str, ringing_only:bool)->Result<OperationWaiter,&'static str>{
        let call=self.find(id)?;if !self.original(&call.ticket){return Err(SCOPE);}
        let mut tasks = self.task_admission().await.ok_or(SCOPE)?;
        if !self.original(&call.ticket) { return Err(SCOPE); }
        // Reject may arrive from a stale ringing screen. Serialize its final
        // check with Accept admission, including the window before Accept runs.
        if ringing_only && (call.ticket.outbound() || !self.active(&call)) { return Err(SCOPE); }
        {
            let mut state=lock(&call.state);
            if state.end_queued || (ringing_only && (state.phase != Phase::Ringing || state.accept_queued)) {
                return Err("app_account_call_operation_pending");
            }
            state.end_queued=true;
        }
        call.retire();
        let(sender,receiver)=oneshot::channel();let service=self.clone();let original=call.clone();
        tasks.push(tokio::spawn(async move{
            let _guard=original.operation.lock().await;let result=service.finish(&original,true).await.map(|_|original.view());let _=sender.send(result);
        }));
        Ok(OperationWaiter{call,service:Arc::downgrade(self),receiver,delivered:false})
    }
    async fn finish(&self,call:&Call,release:bool)->Result<(),&'static str>{
        let already_ended={lock(&call.state).phase==Phase::Ended};
        if already_ended{self.join_call_notifications(call).await?;return Ok(());}
        let(media,answered,duration,interrupted)={let mut state=lock(&call.state);if state.phase==Phase::Ended{return Ok(());}
            let answered=state.connected.is_some();let duration=state.connected.map(|at|at.elapsed().as_secs().min(i64::MAX as u64)as i64).unwrap_or(0);
            // Capture the order before revoking anything. Both normal hangup
            // and a failed relay eventually close the exact same media scope.
            let interrupted = state.phase == Phase::Connected && state.media.as_ref().is_some_and(|m| !m.scope().is_open())
                && call.ticket.is_live() && !call.ticket.remote_released() && !call.cancelled.load(Ordering::SeqCst);
            state.phase=Phase::Ending;state.socket.take();(state.media.clone(),answered,duration,interrupted)};
        call.ticket.revoke(); lock(&self.invites).wake();
        self.join_call_notifications(call).await?;
        self.join_native_keepalive(call).await?;
        if let Some(media) = media {
            let closed = media.close().await;
            if !closed.io_released { return Err("app_account_call_cleanup_unconfirmed"); }
            if interrupted {
                let code = match closed.reason {
                    None | Some(MediaError::Closed | MediaError::Scope) => "jegotrip_media_interrupted",
                    Some(error) => error.code(),
                };
                lock(&call.state).error.get_or_insert(code);
            }
        }
        let scope=call.ticket.connection_scope();let mut failed=None;
        let attempt_release={let mut state=lock(&call.state);let attempt=release&&scope.is_open()&&!call.ticket.remote_released()&&!call.ticket.answered_elsewhere()&&!state.release_attempted;
            if attempt{state.release_attempted=true;}attempt};
        if attempt_release{match self.backend.call(call.ticket.owner(),&scope,&call.ticket,CallOperation::Release,&[]).await{
            Ok(result)if result.accepted()=>{},Ok(_)=>failed=Some("app_account_call_rejected"),Err(_)=>failed=Some("app_account_call_release_failed"),}}
        history::ended(&self.database,&call.history,duration,answered)?;
        {let mut state=lock(&call.state);state.phase=Phase::Ended;
            if call.ticket.answered_elsewhere() && matches!(state.error, Some(SCOPE | "app_account_call_rejected" | "app_account_call_unanswered")) { state.error = None; }
            if state.error.is_none(){state.error=failed;}}
        self.operator.send_event(OperatorEvent::Ended{call_id:call.id.clone()});failed.map_or(Ok(()),Err)
    }
    pub(super) async fn close(self:&Arc<Self>)->Result<(),&'static str>{
        self.retire();
        if self.quiescent.load(Ordering::SeqCst) { return Ok(()); }
        let mut commands=self.commands.lock().await;if let Some(task)=commands.as_mut(){let _=task.await;}commands.take();drop(commands);
        // Keep the original SIP driver alive until preceding call endings have
        // been handled. Otherwise a queued CANCEL/BYE can be lost on shutdown.
        // Original operation tasks retain their handles across cancellation.
        // They can finish/reject, but retirement prevents new media owners.
        let mut tasks=self.tasks.lock().await;
        while let Some(task)=tasks.first_mut(){
            let _=task.await;
            // A completed JoinHandle cannot be polled twice. Commit each join
            // before the next await, retaining only unfinished obligations.
            tasks.remove(0);
        }
        drop(tasks);
        let calls=lock(&self.calls).values().cloned().collect::<Vec<_>>();let mut failed=None;let mut complete=true;
        for call in calls{
            {let _guard=call.operation.lock().await;if let Err(code)=self.finish(&call,true).await{
                // IO retirement alone is not completed call history/Ended.
                // Retain this run if finalization failed before the Ended state;
                // retry may finish SQL without replaying an attempted Release.
                if lock(&call.state).phase!=Phase::Ended{complete=false;}failed.get_or_insert(code);
            }}
            let mut watch=call.watch.lock().await;if let Some(task)=watch.as_mut(){let _=task.await;}watch.take();
        }
        if complete {
            if self.settings.trunk.as_ref().is_some_and(|profile| profile.enabled) {
                let budget = self.settings.profile.io_timeout.min(std::time::Duration::from_secs(1));
                if self.operator.drain_trunk_events(budget).await.is_err() {
                    failed.get_or_insert("app_account_call_trunk_delivery_unconfirmed");
                }
            }
            self.trunk.activate_profile(&crate::platform::config::TrunkProfileConfig::default()).await;
        }
        self.quiescent.store(complete,Ordering::SeqCst);
        failed.map_or(Ok(()),Err)
    }
    pub(super) fn resources_released(&self)->bool{self.quiescent.load(Ordering::SeqCst)}
}
impl Drop for CallService{fn drop(&mut self){self.retire();}}
/// A queued connected result is not a transferable or cached readiness grant.
/// Recheck its original service and physical media when the caller consumes it;
/// a confirmed Ended receipt remains deliverable after resource retirement.
pub(super) struct OperationWaiter {
    call: Arc<Call>, service: Weak<CallService>,
    receiver: oneshot::Receiver<Result<CallView, &'static str>>, delivered: bool,
}
impl Future for OperationWaiter {
    type Output = Result<CallView, &'static str>;
    fn poll(self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let result = match Pin::new(&mut this.receiver).poll(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(result) => result.unwrap_or(Err(SCOPE)),
        };
        this.delivered = true;
        if result.is_err() { this.call.retire(); }
        if result.as_ref().is_ok_and(|view| view.phase == "connected") {
            let current = this.service.upgrade().is_some_and(|service| service.active(&this.call));
            let media_open = {
                let state = lock(&this.call.state);
                state.phase == Phase::Connected && state.media.as_ref().is_some_and(|media| media.scope().is_open())
            };
            if !current || !media_open {
                this.call.retire();
                return Poll::Ready(Err(SCOPE));
            }
        }
        Poll::Ready(result)
    }
}
impl Drop for OperationWaiter{fn drop(&mut self){if !self.delivered{self.call.retire();}}}
async fn command_loop(service:Weak<CallService>,mut commands:broadcast::Receiver<OperatorCommand>,
    mut hosted: Option<tokio::sync::mpsc::Receiver<crate::services::trunk::operator::HostedInvite>>) {loop{
    let Some(current)=service.upgrade()else{return;};
    let command=tokio::select!{biased;_=current.stopped()=>return,value=commands.recv()=>value,
        invite = async { match &mut hosted { Some(rx) => rx.recv().await, None => std::future::pending().await } } => {
            if let Some(invite) = invite { current.review_trunk(invite).await; } else { hosted = None; }
            continue;
        }
    };
    let command=match command{Ok(command)=>command,Err(broadcast::error::RecvError::Closed|broadcast::error::RecvError::Lagged(_))=>{current.retire();return;}};
    match command{
        OperatorCommand::AcceptCall{call_id,body}=>match current.accept(&call_id,body).await {
            Ok(waiter) => { current.spawn_task(async move { let _ = waiter.await; }).await; }
            Err(code) => current.reject_invalid_operator_answer(&call_id, code),
        },
        OperatorCommand::CancelCall{call_id}|OperatorCommand::HangupCall{call_id}|OperatorCommand::RejectCall{call_id,..}=>{
            if let Ok(waiter)=current.hangup(&call_id).await{current.spawn_task(async move{let _=waiter.await;}).await;}},
        OperatorCommand::StartCall{call_id,..}=>current.operator.send_event(OperatorEvent::Unavailable{call_id}),
        _=>{},
    }
}}
#[cfg(test)]
#[path="account_calls_tests.rs"]
mod tests;
