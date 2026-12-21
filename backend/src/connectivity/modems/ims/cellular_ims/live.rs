//! Live VoLTE IMS registration driver for the Qualcomm target.
//!
//! This layer wires the pure stage-B pieces together: ModemManager owns the
//! dedicated `ims` bearer, Linux owns IP routing/xfrm, the USIM owns AKA, and
//! the shared `ims::register` driver owns the SIP transaction sequence.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, RwLock as StdRwLock},
    time::{Duration, Instant},
};

#[path = "register_fallback.rs"]
mod register_fallback;
#[path = "security_hint.rs"]
mod security_hint;
#[path = "register_failure_diagnostics.rs"]
mod register_failure_diagnostics;
#[path = "live_retry.rs"]
mod live_retry;
#[path = "pcscf_refresh.rs"]
mod pcscf_refresh;
#[path = "live_reg_event.rs"]
mod live_reg_event;

#[cfg(all(test, local_registration_sim))]
pub(crate) mod offline_sim_adapter {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../offline-registration-sim/cellular_adapter.rs"
    ));
}

use chrono::Utc;
use tokio::{process::Command, sync::Mutex};

use crate::{
    connectivity::core::{
        access::ImsChannel,
        access_network::{
            resolve_access_identity, AccessIdentityPolicy, ImsAccessNetworkContext,
            ImsAccessNetworkRuntime,
        },
        context::{ImsRoute, SipTransport},
        ims_failure::{ImsFailureDiagnostic, ImsServiceState, ImsServiceVerdict},
        ims_video::{negotiate_video, parse_video_sdp, VideoMediaDescription},
        media::{
            ActiveRtpRelay, MediaRelayMetrics, MediaRelayPolicy, OperatorSocketCreator,
            PayloadTypeMapping, PendingRtpRelay,
        },
        register::{
            run_register, run_register_observed, run_unregister,
            status_permits_register_variant_fallback, RegisterAuthenticator, RegisterFailure,
        },
        register_response::RegisterArtifacts,
        registration_diagnostics as reg_diag,
        registration::{
            ImsRegistrationAccess, RegisteredImsContext, RegistrationLease, RegistrationLossReason,
            RegistrationRefreshResult, UnregisterResult,
        },
        sip_message::SipHeader,
        supplementary::{
            build_dialog_refer, build_mwi_subscribe, classify_mwi_frame, parse_refer_notify,
            DialogReferRequest, DialogTransfer, MwiIncomingFrame, SubscribeIds,
        },
        voice::{parse_audio_sdp, SdpAddrType, SdpAudioDescription},
        ImsError,
    },
    connectivity::modems::ims::vowifi::{
        profile_store::{ProfileOrigin, ProfileStore},
        profiles::CarrierProfile,
    },
    hardware::{
        cellular::bindings::ModemBinding,
        devices::transport::{ImsBearerTransport, ImsPcscfDiscovery},
    },
    platform::config::{ImsProfileCandidate, TrunkIpConnectMode},
    platform::db::{Database, SmsMessage},
    services::trunk::{
        bridge::{
            parse_rtp_telephone_event, DtmfCapabilities, DtmfSource, MediaOffer, OperatorCommand,
            OperatorEvent, RtpTelephoneEvent, VideoOffer, VoiceCallObservation,
        },
        operator::OperatorLink,
    },
    services::{
        notify::notification::NotificationSender,
        supplementary::{
            ut::{XcapAccessContext, XcapDigestProvider},
            SupplementaryRuntime,
        },
        ue_worker::{worker_for_line, UeWorkerBinding, UeWorkerHandle},
    },
};

use crate::connectivity::modems::ims::{
    effective_profile::{
        resolve_effective_device_identity, resolve_effective_ims_profile, EffectiveDeviceIdentity,
        EffectiveImsProfile,
    },
    profile_override::SimOverride,
};

use super::{
    bearer::{
        configure_bearer_network_in_worker, ensure_bearer_interface_ready,
        route_media_host_in_worker, route_pcscf_candidates_in_worker, route_pcscf_in_worker,
        BearerConnection, BearerRequest,
    },
    channel::CellularImsSipChannel,
    data_slot::DataSlotMode,
    digest_aka,
    errors::{code, CellularImsError},
    identity,
    ipsec::{self, SecAgree, XfrmInstallPlan},
    native_bearer::{self, NativeImsBearer},
    pcscf::{
        discover_pcscf_endpoints_with_discovery_in_worker, discover_pcscf_via_active_at_context, pcscf_socket,
        PcscfEndpoint, PcscfTransport,
        prepare_ims_profile_context, set_pcscf_reporting, ImsProfileLease,
    },
    plan::{FailureClass, ImsConnectionPlan},
    readiness,
    runtime::{
        CellularImsPhase, CellularImsRuntime, CellularImsRuntimeStatus, CellularImsStage,
        RegistrationMode,
    },
    sip::{self, ImsIdentity, RequestIds},
    sms::{MtIngest, MtReassembler, TRANSPORT_TAG},
};

const QMI_PROXY_SOCKET: &str = "@qmi-proxy";
// An eSIM profile switch re-enumerates the modem before cellular registration
// has necessarily completed. Give ModemManager one full registration window,
// while keeping the wait cancellable through the VoLTE generation.
const MM_MODEM_WAIT_ATTEMPTS: usize = 46;
const MM_MODEM_WAIT_DELAY: Duration = Duration::from_secs(2);
const FAILED_BEARER_MIN_RETENTION: Duration = Duration::from_secs(3);
/// SIP interoperability candidates are separate from the outer bearer
/// recovery budget. Keep the ladder bounded so a malformed profile cannot
/// create an unbounded REGISTER storm on a baseband.
const CELLULAR_IMS_REGISTER_CANDIDATE_LIMIT: usize = 24;
/// 3GPP IMS uses the well-known SIP/UDP port for the unprotected initial
/// REGISTER.  The negotiated ipsec-3gpp client/server ports replace this
/// endpoint after the P-CSCF sends its Security-Server challenge.
const CELLULAR_IMS_SIP_PORT: u16 = 5060;
// Shared across the new stream connection/candidate ladder on one discovered
// bearer. Never cancel an installed SA/REGISTER in flight to enforce this:
// only pre-security connection creation is wrapped in the remaining budget.
const CELLULAR_IMS_STREAM_CONNECT_BUDGET: Duration = Duration::from_secs(120);
const MWI_SUBSCRIBE_EXPIRES_SECONDS: u32 = 3600;
const REINVITE_TIMEOUT: Duration = Duration::from_secs(32);
const REFER_RESPONSE_TIMEOUT: Duration = Duration::from_secs(32);
const OPTIONS_PING_INTERVAL: Duration = Duration::from_secs(45);
const OPTIONS_RETRY_INTERVAL: Duration = Duration::from_secs(5);
const OPTIONS_RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
const OPTIONS_MAX_CONSECUTIVE_FAILURES: u8 = 2;
/// A missing refresh response does not invalidate an existing REGISTER
/// binding. Retry over the same protected association while its lease remains
/// valid instead of tearing down the native IMS bearer and modem session.
/// Keep the retry well outside the normal SIP transaction timeout so a lost
/// response cannot turn into a tight REGISTER loop on the baseband.
const REGISTER_REFRESH_RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// Temporary device-validation override. Keep this at 120 seconds only while
/// observing refresh behavior on the test device; restore None afterwards so
/// production scheduling uses the network-provided RegistrationLease value.
const CELLULAR_IMS_REFRESH_TEST_DELAY_SECONDS: Option<u64> = None;

fn diagnostic_value_source(source: crate::connectivity::modems::ims::profile_override::OverrideSource,
    profile: reg_diag::FactSource) -> reg_diag::FactSource {
    use crate::connectivity::modems::ims::profile_override::OverrideSource;
    match source {
        OverrideSource::Catalog => profile,
        OverrideSource::Isim => reg_diag::FactSource::Isim,
        OverrideSource::SimOverride => reg_diag::FactSource::SimOverride,
        OverrideSource::Modem => reg_diag::FactSource::Runtime,
        OverrideSource::Network => reg_diag::FactSource::AccessConfiguration,
    }
}

fn diagnostic_pcscf_source(source: super::pcscf::PcscfSource, effective: &EffectiveImsProfile) -> reg_diag::FactSource {
    use super::pcscf::PcscfSource;
    match source {
        PcscfSource::Environment => reg_diag::FactSource::Environment,
        PcscfSource::BearerPco => reg_diag::FactSource::BearerPco,
        PcscfSource::BearerDhcp => reg_diag::FactSource::Dhcp,
        PcscfSource::Profile => if effective.pcscf.as_ref().is_some_and(|field|
            field.source == crate::connectivity::modems::ims::profile_override::OverrideSource::SimOverride)
            { reg_diag::FactSource::SimOverride } else { reg_diag::FactSource::Profile },
        PcscfSource::Isim => reg_diag::FactSource::Isim,
        PcscfSource::StandardDns => reg_diag::FactSource::Dns,
    }
}

async fn observe_retry_diagnostics(runtime: &CellularImsRuntime, admission: super::register_retry::RetryAdmission) {
    runtime.observe_diagnostics(|diagnostics| match admission {
        super::register_retry::RetryAdmission::Allowed => diagnostics.wait_ready(),
        super::register_retry::RetryAdmission::Deferred { not_before } => diagnostics.wait_until(not_before),
        super::register_retry::RetryAdmission::Stopped(_) => diagnostics.wait_stopped(),
    }).await;
}

fn scheduled_cellular_ims_refresh_delay(lease: &RegistrationLease) -> Duration {
    let normal = lease.refresh_after.max(Duration::from_secs(1));
    CELLULAR_IMS_REFRESH_TEST_DELAY_SECONDS
        .map(Duration::from_secs)
        .map(|test| test.min(normal))
        .unwrap_or(normal)
}
/// Keep two independent IMS dialogs for call waiting. A further call is
/// rejected with a stable busy error before allocating RTP relays.
const MAX_CONCURRENT_CALLS: usize = 2;

struct CellularImsWorkerOperatorSocketCreator {
    worker: UeWorkerHandle,
}

impl OperatorSocketCreator for CellularImsWorkerOperatorSocketCreator {
    fn create_udp<'a>(
        &'a self,
        local: SocketAddr,
        bind_to_device: Option<&'a str>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = std::io::Result<tokio::net::UdpSocket>> + Send + 'a>,
    > {
        let spec = crate::services::ue_worker::UeSocketSpec::udp_bound(
            local,
            bind_to_device.map(str::to_string),
        );
        Box::pin(async move {
            match self.worker.create_socket(spec).await {
                Ok(crate::services::ue_worker::UeSocket::Udp(socket)) => Ok(socket),
                Ok(_) => Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "UE worker returned a non-UDP socket for VoLTE RTP",
                )),
                Err(error) => Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    error.to_string(),
                )),
            }
        })
    }
}

/// Return a VoLTE worker only when it is ready and can actually see the
/// bearer interface. Merely having a worker is insufficient: until the native
/// IMS `wwanX` has been moved into that namespace, creating a socket there
/// would select the wrong route and can make IMS registration fail silently.
async fn worker_for_bearer(line_id: &str, interface: &str) -> Option<UeWorkerHandle> {
    let worker = worker_for_line(line_id)?;
    let status = worker.status().await;
    if !status.ready {
        return None;
    }
    let visible = status
        .last_net_status
        .as_ref()
        .is_some_and(|snapshot| snapshot.interfaces.iter().any(|name| name == interface));
    visible.then_some(worker)
}

async fn ready_worker(line_id: &str) -> Option<UeWorkerHandle> {
    let worker = worker_for_line(line_id)?;
    worker.status().await.ready.then_some(worker)
}

async fn trunk_worker_for_bearer(line_id: &str, interface: &str) -> Option<UeWorkerHandle> {
    worker_for_bearer(line_id, interface).await
}

/// Device-specific inputs formerly hard-coded to modem 0, `/dev/wwan0qmi0`
/// and UIM slot 1. A distinct value is injected for every discovered line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellularImsDeviceBinding {
    pub line_id: String,
    pub modem_id: String,
    pub qmi_device: String,
    pub uim_slot: u8,
    pub equipment_identifier: String,
}

impl CellularImsDeviceBinding {
    pub fn from_modem(binding: &ModemBinding) -> Result<Self, CellularImsError> {
        let qmi_device = binding
            .control_device()
            .map(str::to_string)
            .ok_or_else(|| CellularImsError::new(code::QMI_DEVICE_MISSING))?;
        Ok(Self {
            line_id: binding.line_id.clone(),
            modem_id: binding.modem_id.clone(),
            qmi_device,
            uim_slot: binding.uim_slot,
            equipment_identifier: binding.equipment_identifier.clone(),
        })
    }
}

/// One independently owned protected SIP session/listener pair. The handle is
/// cloneable so its receive task and API callers coordinate only within the
/// same physical modem/SIM line.
#[derive(Clone)]
pub struct CellularImsLiveHandle {
    session: Arc<Mutex<Option<CellularImsLiveSession>>>,
    failed_bearer: Arc<Mutex<Option<RetainedFailedBearer>>>,
    listener: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    operator: OperatorLink,
    supplementary: Arc<StdRwLock<Option<Arc<SupplementaryRuntime>>>>,
    mt_sms: tokio::sync::broadcast::Sender<SmsMessage>,
    retry_scope: Arc<Mutex<live_retry::RetryScope>>,
    native_observation_busy: Arc<std::sync::atomic::AtomicUsize>,
}

struct NativeObservationCleanupFence(Arc<std::sync::atomic::AtomicUsize>);
impl NativeObservationCleanupFence {
    fn new(counter: &Arc<std::sync::atomic::AtomicUsize>) -> Self {
        counter.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self(Arc::clone(counter))
    }
}
impl Drop for NativeObservationCleanupFence {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

impl Default for CellularImsLiveHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl CellularImsLiveHandle {
    pub fn new() -> Self {
        let (mt_sms, _) = tokio::sync::broadcast::channel(256);
        Self {
            session: Arc::new(Mutex::new(None)),
            failed_bearer: Arc::new(Mutex::new(None)),
            listener: Arc::new(Mutex::new(None)),
            operator: OperatorLink::default(),
            supplementary: Arc::new(StdRwLock::new(None)),
            mt_sms,
            retry_scope: Arc::new(Mutex::new(live_retry::RetryScope::default())),
            native_observation_busy: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    /// Local ownership only: no readiness inference, cleanup or hardware IO.
    /// Caller holds the shared native-observation permit, preventing new starts.
    pub fn idle_for_native_ims_observation(&self) -> bool {
        let Ok(session) = self.session.try_lock() else { return false; };
        let Ok(failed) = self.failed_bearer.try_lock() else { return false; };
        let Ok(listener) = self.listener.try_lock() else { return false; };
        session.is_none() && failed.is_none() && listener.is_none()
            && self.native_observation_busy.load(std::sync::atomic::Ordering::Acquire) == 0
    }

    pub fn bind_supplementary(&self, runtime: Arc<SupplementaryRuntime>) {
        *self
            .supplementary
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(runtime);
    }

    fn supplementary_runtime(&self) -> Option<Arc<SupplementaryRuntime>> {
        self.supplementary
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn operator_link(&self) -> OperatorLink {
        self.operator.clone()
    }

    pub fn subscribe_mt_sms(&self) -> tokio::sync::broadcast::Receiver<SmsMessage> {
        self.mt_sms.subscribe()
    }

    pub async fn live_xcap_access(&self) -> Option<XcapAccessContext> {
        let session = self.session.lock().await;
        let session = session.as_ref()?;
        if session.reg_event.revoked { return None; }
        Some(XcapAccessContext {
            access: ImsRegistrationAccess::CellularIms,
            profile: session.profile,
            local_address: session.channel.route().local_addr.ip(),
            digest: Arc::new(CellularImsXcapDigestProvider {
                device: session.device.clone(),
                aid: session.aka_aid.clone(),
                auth_binding: session.auth_binding.clone(),
                username: session.identity.private_user.clone(),
            }),
        })
    }
}

struct CellularImsXcapDigestProvider {
    device: CellularImsDeviceBinding,
    aid: Vec<u8>,
    auth_binding: Option<UiccCardBinding>,
    username: String,
}

impl XcapDigestProvider for CellularImsXcapDigestProvider {
    fn authorize<'a>(
        &'a self,
        challenge: &'a str,
        proxy: bool,
        method: &'a str,
        uri: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<String, crate::connectivity::core::ut::UtError>>
    {
        Box::pin(async move {
            build_cellular_ims_xcap_authorization(
                self.device.clone(),
                self.aid.clone(),
                self.auth_binding.as_ref(),
                &self.username,
                challenge,
                proxy,
                method,
                uri,
            )
            .await
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn build_cellular_ims_xcap_authorization(
    device: CellularImsDeviceBinding,
    aid: Vec<u8>,
    auth_binding: Option<&UiccCardBinding>,
    username: &str,
    challenge_value: &str,
    proxy: bool,
    method: &str,
    uri: &str,
) -> Result<String, crate::connectivity::core::ut::UtError> {
    use crate::connectivity::core::ut::UtError;

    let challenge = digest_aka::parse_digest_challenge(challenge_value, proxy)
        .map_err(|_| UtError::new("ut_xcap_challenge_invalid"))?;
    let aka_challenge = digest_aka::decode_aka_nonce(&challenge.nonce)
        .map_err(|_| UtError::new("ut_xcap_challenge_invalid"))?;
    verify_ims_card_binding(&device, auth_binding).await
        .map_err(|_| UtError::new("ims_uicc_binding_changed"))?;
    let auth_device = device.clone();
    let aka = tokio::task::spawn_blocking(move || {
        identity::run_usim_aka(
            QMI_PROXY_SOCKET,
            &device.qmi_device,
            device.uim_slot,
            &aid,
            &aka_challenge.rand,
            &aka_challenge.autn,
            2,
            Duration::from_secs(5),
            Duration::from_millis(300),
        )
    })
    .await
    .map_err(|_| UtError::new("ut_xcap_aka_failed"))?
    .map_err(|_| UtError::new("ut_xcap_aka_failed"))?;
    let cnonce = sip::hex_token(8);
    if let Some(auts) = aka.auts.as_deref() {
        return Ok(
            crate::connectivity::core::digest_aka::build_resync_authorization_header_with_digest(
                &challenge,
                username,
                uri,
                auts,
                challenge.qop.as_ref().map(|_| cnonce.as_str()),
                challenge.qop.as_ref().map(|_| "00000001"),
            ),
        );
    }
    let response = digest_aka::compute_aka_response(
        username,
        &challenge.realm,
        &aka,
        &challenge.algorithm,
        method,
        uri,
        &challenge.nonce,
        challenge.qop.as_deref(),
        &cnonce,
        "00000001",
    )
    .map_err(|_| UtError::new("ut_xcap_aka_failed"))?;
    verify_ims_card_binding(&auth_device, auth_binding).await
        .map_err(|_| UtError::new("ims_uicc_binding_changed"))?;
    Ok(digest_aka::build_authorization_header(
        &challenge, username, uri, &response, &cnonce, "00000001",
    ))
}

struct CellularImsLiveSession {
    channel: CellularImsSipChannel,
    /// Immutable identity that created this REGISTER binding. In particular,
    /// the USIM-derived temporary IMPU remains the REGISTER From/To identity
    /// for refresh and deregistration (TS 24.229 5.1.1.1A / 5.1.1.4.1).
    registration_identity: ImsIdentity,
    /// Default originating identity learned from P-Associated-URI. It is for
    /// calls/SMS/subscriptions, not a replacement for the registered AoR.
    identity: ImsIdentity,
    registration: RegisteredImsContext,
    bearer: BearerConnection,
    /// A device-owned bearer may wrap a WDS client or a private MM bearer.
    /// Its display path is synthetic; only the retained provider handle knows
    /// which controller resources to release.
    native_bearer: Option<NativeImsBearer>,
    data_slot_mode: DataSlotMode,
    /// Qualcomm P-CSCF reporting is scoped to this session and restored during
    /// teardown. It changes PCO contents only; activation remains owned by WDS.
    pcscf_reporting_cid: Option<u8>,
    /// beta2-style AT IMS context retained until the WDS/SIP session ends.
    ims_profile_lease: Option<ImsProfileLease>,
    pcscf: SocketAddr,
    selected_endpoint: PcscfEndpoint,
    video_capability_enabled: bool,
    dynamic_visited_network_fallback: bool,
    endpoint_retries: live_retry::SharedEndpointRetries,
    ip_family: &'static str,
    xfrm_plan: Option<XfrmInstallPlan>,
    /// Previous successful SA retained for delayed protected traffic until the
    /// next registration procedure (TS 33.203 7.4.1a/7.4.2a).
    retired_xfrm_plan: Option<XfrmInstallPlan>,
    /// Namespace owner of `xfrm_plan`.
    xfrm_worker: UeWorkerHandle,
    /// Worker namespace that owns the native bearer interface and routes.
    network_worker: UeWorkerHandle,
    /// Generation of the UE worker that owns the bearer, XFRM state and SIP
    /// socket. The handle itself survives respawns, so it cannot detect stale
    /// resources on its own.
    worker_binding: UeWorkerBinding,
    register_ids: RequestIds,
    next_register_cseq: u32,
    /// Authorization proof from the last successful IMS AKA exchange.
    /// 3GPP TS 24.229 §5.1.1.4.2 requires reregistration to send the
    /// previously calculated response instead of starting a fresh 401 round.
    refresh_authorization: Option<CellularImsRefreshAuthorization>,
    /// Exact Security-Client value used by the successful registration.
    /// A protected re-registration offers fresh parameters while the current
    /// SA protects the request; a challenged refresh replaces this value with
    /// the newly negotiated association.
    security_client: Option<String>,
    sip_instance: String,
    security_binding: SecAgree,
    register_variant: CellularImsRegisterVariant,
    device: CellularImsDeviceBinding,
    aka_aid: Vec<u8>,
    auth_binding: Option<UiccCardBinding>,
    provisioning: uicc_ims::provisioning::UiccImsProvisioning,
    profile: &'static CarrierProfile,
    /// Owned access-specific values fixed when this session started. Refresh,
    /// SMS and voice must not re-read SimOverrideStore mid-session.
    effective_ims: EffectiveImsProfile,
    /// Runtime `P-Visited-Network-ID` derived from the currently registered
    /// PLMN. The home carrier profile remains unchanged while roaming.
    visited_network_header: Option<String>,
    /// Serving-cell snapshot captured once for the REGISTER lifecycle. It is
    /// reused for authentication, refresh and unregister so one binding never
    /// changes identity halfway through an exchange.
    access_network: Option<ImsAccessNetworkContext>,
    /// Operator-side RTP factory fixed when this session is created. It is
    /// intentionally immutable for the lifetime of a dialog so an access
    /// switch cannot move an established call to another UE.
    media_operator_creator: Arc<dyn OperatorSocketCreator>,
    voice_calls: HashMap<String, LiveVoiceCall>,
    mwi_subscription: Option<MwiSubscription>,
    reg_event: live_reg_event::Observer,
    /// Supplementary QMI UIM refresh detector (None = modem does not support
    /// it, or the line has no UICC binding; boundary checks still apply).
    identity_refresh: Option<crate::connectivity::modems::ims::vowifi::qmi_uim::refresh::RefreshSubscription>,
    /// Card provisioning changed while registered; do not re-register or renew
    /// with the stale identity until calls drain and the gated rebuild runs.
    identity_stale: bool,
    diagnostic_scope: Option<reg_diag::DiagnosticsToken>,
}

async fn bind_cellular_ims_operator_relay(
    operator_ip: IpAddr,
    trunk_local_ip: IpAddr,
    operator_interface: Option<String>,
    operator_creator: Arc<dyn OperatorSocketCreator>,
) -> Result<PendingRtpRelay, std::io::Error> {
    PendingRtpRelay::bind_with_operator_source(
        operator_ip,
        trunk_local_ip,
        operator_interface.as_deref(),
        operator_creator,
    )
    .await
}

struct MwiSubscription {
    ids: SubscribeIds,
    refresh_at: tokio::time::Instant,
    authenticated: bool,
}

struct PendingOptionsPing {
    call_id: String,
    cseq: u32,
    deadline: tokio::time::Instant,
}

fn remaining_registration_lifetime(registration: &RegisteredImsContext) -> Duration {
    registration.registered_at.elapsed()
        .map(|elapsed| registration.lease.expires_after.saturating_sub(elapsed))
        .unwrap_or(Duration::ZERO)
}

fn refresh_retry_delay(
    registration: &RegisteredImsContext,
    loss_reason: RegistrationLossReason,
) -> Option<Duration> {
    if loss_reason != RegistrationLossReason::SignalingTransportLost {
        return None;
    }
    // A missing SIP response is not proof that the access bearer is gone. Keep
    // retrying the same REGISTER transaction on the same channel until the
    // network lease actually expires. Rebuilding here hides a refresh defect
    // and needlessly tears down an otherwise usable IMS bearer.
    let remaining = remaining_registration_lifetime(registration);
    (!remaining.is_zero()).then_some(remaining.min(REGISTER_REFRESH_RETRY_INTERVAL))
}

fn advance_register_cseq(current: u32, last_sent: u32) -> u32 {
    current.max(last_sent.saturating_add(1))
}

struct RetainedFailedBearer {
    bearer: BearerConnection,
    native_bearer: Option<NativeImsBearer>,
    network_worker: UeWorkerHandle,
    worker_binding: UeWorkerBinding,
    modem_id: String,
    pcscf_reporting_cid: Option<u8>,
    ims_profile_lease: Option<ImsProfileLease>,
    retained_at: tokio::time::Instant,
}

struct LiveVoiceCall {
    direction: LiveVoiceDirection,
    dialog: sip::DialogIds,
    callee_uri: String,
    invite_branch: String,
    initial_invite: Option<Vec<u8>>,
    internal_offer: MediaOffer,
    operator_local: SocketAddr,
    internal_local: SocketAddr,
    pending_relay: Option<PendingRtpRelay>,
    active_relay: Option<ActiveRtpRelay>,
    ip_answer_wait_armed: bool,
    operator_answered: bool,
    next_cseq: u32,
    media_metrics: Option<Arc<dyn MediaRelayMetrics>>,
    pending_operator_reinvite: Option<Vec<u8>>,
    pending_asterisk_reinvite: bool,
    pending_video_relay: Option<PendingRtpRelay>,
    active_video_relay: Option<ActiveRtpRelay>,
    operator_video_local: Option<SocketAddr>,
    internal_video_local: Option<SocketAddr>,
    pending_media_rollback: Option<LiveVoiceMediaSnapshot>,
    renegotiation_deadline: Option<Instant>,
    /// SDP answer already negotiated from a provisional (18x) response. Per RFC 3262
    /// the operator does not repeat the answer in the final 200 OK, so it is
    /// retained here and reused instead of failing on an empty final body.
    early_answer: Option<String>,
    transfer: Option<DialogTransfer>,
    transfer_deadline: Option<Instant>,
}

/// Confirmed media state retained while a SIP re-INVITE is in flight. A
/// rejected re-INVITE must not replace the live audio relay with its pending
/// video/audio sockets.
#[derive(Clone)]
struct LiveVoiceMediaSnapshot {
    internal_offer: MediaOffer,
    operator_local: SocketAddr,
    internal_local: SocketAddr,
    operator_video_local: Option<SocketAddr>,
    internal_video_local: Option<SocketAddr>,
}

impl LiveVoiceCall {
    fn stage_media_update(
        &mut self,
        offer: MediaOffer,
        pending_relay: PendingRtpRelay,
        operator_local: SocketAddr,
        internal_local: SocketAddr,
        pending_video_relay: Option<PendingRtpRelay>,
        operator_video_local: Option<SocketAddr>,
        internal_video_local: Option<SocketAddr>,
    ) {
        self.pending_media_rollback = Some(LiveVoiceMediaSnapshot {
            internal_offer: self.internal_offer.clone(),
            operator_local: self.operator_local,
            internal_local: self.internal_local,
            operator_video_local: self.operator_video_local,
            internal_video_local: self.internal_video_local,
        });
        self.internal_offer = offer;
        self.pending_relay = Some(pending_relay);
        self.operator_local = operator_local;
        self.internal_local = internal_local;
        self.pending_video_relay = pending_video_relay;
        self.operator_video_local = operator_video_local;
        self.internal_video_local = internal_video_local;
    }

    fn commit_media_update(&mut self) {
        self.pending_media_rollback = None;
    }

    fn rollback_media_update(&mut self) {
        self.pending_relay = None;
        self.pending_video_relay = None;
        let Some(snapshot) = self.pending_media_rollback.take() else {
            return;
        };
        self.internal_offer = snapshot.internal_offer;
        self.operator_local = snapshot.operator_local;
        self.internal_local = snapshot.internal_local;
        self.operator_video_local = snapshot.operator_video_local;
        self.internal_video_local = snapshot.internal_video_local;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveVoiceDirection {
    MobileOriginated,
    MobileTerminated,
}

use crate::connectivity::modems::ims::uicc_ims::{self, UiccCardBinding};

struct DeviceIdentity {
    diagnostic_required_security: bool,
    ims: ImsIdentity,
    profile: &'static CarrierProfile,
    effective_ims: EffectiveImsProfile,
    effective_device_identity: EffectiveDeviceIdentity,
    visited_network_header: Option<String>,
    dynamic_visited_network_fallback: bool,
    aka_aid: Vec<u8>,
    usim_aid: String,
    isim_aid: Option<String>,
    isim_pcscf: Vec<String>,
    auth_binding: UiccCardBinding,
    provisioning: uicc_ims::provisioning::UiccImsProvisioning,
    source: &'static str,
}

fn effective_register_target(profile: &EffectiveImsProfile) -> sip::RegisterTarget<'_> {
    sip::RegisterTarget {
        domain: &profile.domain.value,
        realm: &profile.realm.value,
        registrar: profile.registrar.as_ref().map(|field| field.value.as_str()),
    }
}

#[derive(Debug, Clone)]
pub struct CellularImsSmsSendResult {
    pub message_id: String,
    pub trace_id: String,
    pub part_count: usize,
    pub sip_statuses: Vec<u16>,
}

#[derive(Clone)]
struct CellularImsRefreshAuthorization {
    challenge: digest_aka::DigestChallenge,
    aka: crate::connectivity::modems::ims::vowifi::qmi_uim::UsimAkaApduResult,
    /// Immutable provenance of the retained AKA keys; nextnonce is not AKA.
    aka_origin: Option<digest_aka::AkaChallenge>,
    cnonce: String,
    nonce_count: u32,
    /// Immutable context for the most recently serialized credential-bearing
    /// request. It is independent of a subsequently committed nextnonce.
    request_proof: Option<crate::connectivity::core::digest_aka::DigestRequestProof>,
}

impl CellularImsRefreshAuthorization {
    fn new(
        challenge: digest_aka::DigestChallenge,
        aka: crate::connectivity::modems::ims::vowifi::qmi_uim::UsimAkaApduResult,
    ) -> Self {
        let aka_origin = crate::connectivity::core::digest_aka::decode_aka_nonce(&challenge.nonce).ok();
        Self {
            challenge,
            aka,
            aka_origin,
            cnonce: sip::hex_token(8),
            nonce_count: 0,
            request_proof: None,
        }
    }

    /// Build a fresh Digest proof for one emitted REGISTER. The old code
    /// replayed the complete Authorization header from the initial register;
    /// that left `nc` and `response` stale. RFC 2617 requires a new digest
    /// response for every request, with a monotonically increasing nonce-count
    /// when the nonce is reused.
    fn authorization_for(
        &mut self,
        identity: &ImsIdentity,
        request_uri: &str,
    ) -> Result<String, CellularImsError> {
        // Do not consume a nonce-count until the complete Authorization value
        // has been built. A local digest/AKA error must not make the next
        // retry appear to have sent an unseen request.
        let nonce_count = self
            .nonce_count
            .checked_add(1)
            .ok_or_else(|| CellularImsError::new(code::REGISTER_NONCE_COUNT_EXHAUSTED))?;
        let nc = format!("{nonce_count:08x}");
        let response = digest_aka::compute_aka_response(
            &identity.private_user,
            &self.challenge.realm,
            &self.aka,
            &self.challenge.algorithm,
            "REGISTER",
            request_uri,
            &self.challenge.nonce,
            self.challenge.qop.as_deref(),
            &self.cnonce,
            &nc,
        )?;
        let authorization = digest_aka::build_authorization_header(
            &self.challenge,
            &identity.private_user,
            request_uri,
            &response,
            &self.cnonce,
            &nc,
        );
        let password = digest_aka::aka_digest_password(&self.challenge.algorithm, &self.aka)?;
        let request_proof = crate::connectivity::core::digest_aka::DigestRequestProof::new(
            &self.challenge, &identity.private_user, &password, request_uri, &self.cnonce, &nc,
        ).map_err(|error| CellularImsError::with_detail(code::DIGEST_REQUEST_CONTEXT_INVALID, error.code()))?;
        self.nonce_count = nonce_count;
        self.request_proof = Some(request_proof);
        Ok(authorization)
    }

    /// Validate server authentication before committing nextnonce. A final 2xx
    /// alone is not evidence that the server knows this request's credentials.
    /// Keep the immutable proof even when nextnonce resets the mutable counter.
    fn apply_success_authentication_info(&mut self, response: &[u8]) -> Result<bool, ImsError> {
        let verified = crate::connectivity::core::digest_aka::validate_response_authentication(
            self.request_proof.as_ref(), response,
        )?;
        let Some(nextnonce) = verified.nextnonce() else {
            return Ok(false);
        };
        if self.challenge.nonce == nextnonce {
            return Ok(false);
        }
        self.challenge.nonce = nextnonce.to_owned();
        self.nonce_count = 0;
        Ok(true)
    }
}

#[derive(Clone)]
struct PreparedAuth {
    authorization: String,
    refresh_authorization: Option<CellularImsRefreshAuthorization>,
    security_client: Option<String>,
    security_verify: Option<String>,
    register_policy: sip::RegisterRequestPolicy,
}

/// Preserve the sec-agree declaration that triggered an AKA challenge even
/// when that challenge does not contain a Security-Server offer. In that case
/// there is no negotiated SA and therefore no Security-Verify, but dropping
/// Security-Client/Require from the authenticated REGISTER makes a P-CSCF that
/// already answered 421 ask for sec-agree again.
fn unnegotiated_authenticated_security(
    initial_security_client: Option<&str>,
    register_policy: sip::RegisterRequestPolicy,
) -> (Option<String>, Option<String>, sip::RegisterRequestPolicy) {
    (
        initial_security_client.map(str::to_string),
        None,
        register_policy,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellularImsInitialAuthorization {
    UriFirstEmptyAka,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellularImsSecurityClientOffer {
    Full,
    FullSpaced,
    Compact,
}

impl CellularImsSecurityClientOffer {
    fn build(
        self,
        binding: SecAgree,
        profile: &CarrierProfile,
    ) -> Result<String, CellularImsError> {
        if profile.ims.register.sec_agree_mode == "disabled" {
            return Ok(String::new());
        }
        super::security_agreement::client_offer(
            binding,
            profile.ims.register.security_client_mechanisms,
            self == Self::Compact,
            self == Self::FullSpaced,
        )
    }
}

impl CellularImsInitialAuthorization {
    fn label(self) -> &'static str {
        match self {
            Self::UriFirstEmptyAka => "aka_empty_uri_first",
            Self::None => "none",
        }
    }

    fn build(self, realm: &str, identity: &ImsIdentity, request_uri: &str) -> Option<String> {
        match self {
            Self::UriFirstEmptyAka => {
                Some(digest_aka::build_initial_authorization_header_uri_first(
                    &identity.private_user,
                    realm,
                    request_uri,
                ))
            }
            Self::None => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CellularImsRegisterVariant {
    label: &'static str,
    authorization: CellularImsInitialAuthorization,
    policy: sip::RegisterRequestPolicy,
    server_required_sec_agree: bool,
    security_client_offer: CellularImsSecurityClientOffer,
    /// Attempt-local restriction learned from a validated pre-auth hint. It is
    /// retained in the live register_variant for refresh, never in the profile.
    security_mechanism: Option<usize>,
}

impl CellularImsRegisterVariant {
    fn build_security_offer(self, binding: SecAgree, profile: &CarrierProfile) -> Result<String, CellularImsError> {
        let Some(index) = self.security_mechanism else {
            return self.security_client_offer.build(binding, profile);
        };
        if profile.ims.register.sec_agree_mode == "disabled" {
            return Err(CellularImsError::new(code::SECURITY_CLIENT_INVALID));
        }
        let mechanism = profile.ims.register.security_client_mechanisms.get(index)
            .ok_or_else(|| CellularImsError::new(code::SECURITY_CLIENT_INVALID))?;
        super::security_agreement::client_offer(binding, &[*mechanism],
            self.security_client_offer == CellularImsSecurityClientOffer::Compact,
            self.security_client_offer == CellularImsSecurityClientOffer::FullSpaced)
    }
    fn with_visited_network(self) -> Self {
        let label = match self.authorization {
            CellularImsInitialAuthorization::UriFirstEmptyAka => {
                "ims_features_aka_uri_first_roaming_visited_network"
            }
            CellularImsInitialAuthorization::None => {
                "ims_features_no_initial_authorization_roaming_visited_network"
            }
        };
        Self {
            label,
            policy: sip::RegisterRequestPolicy {
                include_visited_network: true,
                ..self.policy
            },
            ..self
        }
    }

    fn without_visited_network(self) -> Self {
        let label = match self.authorization {
            CellularImsInitialAuthorization::UriFirstEmptyAka => {
                "ims_features_aka_uri_first_no_visited_network"
            }
            CellularImsInitialAuthorization::None => {
                "ims_features_no_initial_authorization_no_visited_network"
            }
        };
        Self {
            label,
            policy: sip::RegisterRequestPolicy {
                include_visited_network: false,
                ..self.policy
            },
            ..self
        }
    }

    fn without_access_network_info(self) -> Self {
        Self {
            label: "generic_ims_register_no_pani",
            policy: sip::RegisterRequestPolicy {
                include_access_network_info: false,
                ..self.policy
            },
            ..self
        }
    }

    fn without_route_header(self) -> Self {
        Self {
            label: "generic_ims_register_no_route",
            policy: sip::RegisterRequestPolicy {
                include_route_header: false,
                ..self.policy
            },
            ..self
        }
    }

    fn without_sip_instance(self) -> Self {
        Self {
            label: "generic_ims_register_no_instance",
            policy: sip::RegisterRequestPolicy {
                include_sip_instance: false,
                ..self.policy
            },
            ..self
        }
    }

    fn requiring_sec_agree(self) -> Self {
        let label = match self.authorization {
            CellularImsInitialAuthorization::UriFirstEmptyAka => {
                "ims_features_aka_uri_first_sec_agree_required"
            }
            CellularImsInitialAuthorization::None => {
                "ims_features_no_initial_authorization_sec_agree_required"
            }
        };
        Self {
            label,
            policy: sip::RegisterRequestPolicy {
                advertise_sec_agree: true,
                require_sec_agree: true,
                proxy_require_sec_agree: true,
                ..self.policy
            },
            server_required_sec_agree: true,
            ..self
        }
    }

    /// Preserve the request shape selected by the core and add the empty AKA
    /// identity hint that lets it issue a 401/407 challenge.
    ///
    /// This is intentionally cumulative: a core that has already required
    /// sec-agree must not lose Require/Proxy-Require when Authorization is
    /// added. Maxis (50212) rejects those independent partial shapes, but
    /// challenges the stacked request.
    fn with_empty_aka_authorization(self) -> Self {
        Self {
            authorization: CellularImsInitialAuthorization::UriFirstEmptyAka,
            ..self
        }
        .requiring_sec_agree()
    }

    fn requiring_sec_agree_without_proxy(self) -> Self {
        let label = match self.authorization {
            CellularImsInitialAuthorization::UriFirstEmptyAka => {
                "ims_features_aka_uri_first_sec_agree_require_only"
            }
            CellularImsInitialAuthorization::None => {
                "ims_features_no_initial_authorization_sec_agree_require_only"
            }
        };
        Self {
            label,
            policy: sip::RegisterRequestPolicy {
                require_sec_agree: true,
                proxy_require_sec_agree: false,
                ..self.policy
            },
            ..self
        }
    }

    fn with_compact_security_client(self) -> Self {
        let label = match self.authorization {
            CellularImsInitialAuthorization::UriFirstEmptyAka => {
                "ims_features_aka_uri_first_sec_agree_compact_security"
            }
            CellularImsInitialAuthorization::None => {
                "ims_features_no_initial_authorization_sec_agree_compact_security"
            }
        };
        Self {
            label,
            security_client_offer: CellularImsSecurityClientOffer::Compact,
            ..self
        }
    }

    fn with_spaced_security_client(self) -> Self {
        let label = match self.authorization {
            CellularImsInitialAuthorization::UriFirstEmptyAka => {
                "ims_features_aka_uri_first_sec_agree_spaced_security"
            }
            CellularImsInitialAuthorization::None => {
                "ims_features_no_initial_authorization_sec_agree_spaced_security"
            }
        };
        Self {
            label,
            security_client_offer: CellularImsSecurityClientOffer::FullSpaced,
            ..self
        }
    }
}

#[cfg(test)]
const CELLULAR_IMS_REGISTER_VARIANTS: &[CellularImsRegisterVariant] = &[
    // This request shape completed AKA/IPsec registration on the target
    // Qualcomm/Maxis deployment. Keep it first so exploratory carrier variants
    // cannot alter P-CSCF transaction state before the proven form.
    CellularImsRegisterVariant {
        label: "reference_sms_sec_agree",
        authorization: CellularImsInitialAuthorization::None,
        policy: sip::RegisterRequestPolicy::LEGACY,
        server_required_sec_agree: false,
        security_client_offer: CellularImsSecurityClientOffer::Full,
        security_mechanism: None,
    },
    CellularImsRegisterVariant {
        label: "ims_features_aka_uri_first",
        authorization: CellularImsInitialAuthorization::UriFirstEmptyAka,
        policy: sip::RegisterRequestPolicy {
            advertise_sec_agree: true,
            require_sec_agree: false,
            proxy_require_sec_agree: false,
            include_mmtel_features: true,
            include_video_feature: false,
            include_route_header: true,
            include_visited_network: true,
            include_access_network_info: true,
            include_sip_instance: true,
        },
        server_required_sec_agree: false,
        security_client_offer: CellularImsSecurityClientOffer::Full,
        security_mechanism: None,
    },
    CellularImsRegisterVariant {
        label: "ims_features_no_initial_authorization",
        authorization: CellularImsInitialAuthorization::None,
        policy: sip::RegisterRequestPolicy {
            advertise_sec_agree: true,
            require_sec_agree: false,
            proxy_require_sec_agree: false,
            include_mmtel_features: true,
            include_video_feature: false,
            include_route_header: true,
            include_visited_network: true,
            include_access_network_info: true,
            include_sip_instance: true,
        },
        server_required_sec_agree: false,
        security_client_offer: CellularImsSecurityClientOffer::Full,
        security_mechanism: None,
    },
];

fn register_variants(profile: &CarrierProfile) -> Vec<CellularImsRegisterVariant> {
    let authorization = match profile.ims.register.initial_authorization {
        "aka_empty" | "digest_empty" | "implementation_variant" => {
            CellularImsInitialAuthorization::UriFirstEmptyAka
        }
        _ => CellularImsInitialAuthorization::None,
    };
    let disabled = profile.ims.register.sec_agree_mode == "disabled";
    let required = !disabled
        && (profile.ims.register.sec_agree_mode == "required"
            || profile.ims.register.require_sec_agree_headers);
    let advertise = !disabled
        && profile
            .ims
            .register
            .supported_header
            .split(',')
            .any(|token| token.trim().eq_ignore_ascii_case("sec-agree"));
    // PANI follows the profile's per-phase decision; an explicit omit (both
    // booleans false) suppresses the header even when MMTEL is advertised.
    let profile_includes_pani = profile.ims.register.include_pani_initial
        || profile.ims.register.include_pani_authenticated;
    let primary = CellularImsRegisterVariant {
        label: profile.ims.register.live_header_variant_set,
        authorization,
        policy: sip::RegisterRequestPolicy {
            advertise_sec_agree: advertise,
            require_sec_agree: required,
            proxy_require_sec_agree: required
                && profile.ims.register.proxy_require_sec_agree_headers,
            include_mmtel_features: profile.ims.register.include_mmtel_features,
            include_video_feature: false,
            include_route_header: profile.ims.register.include_route_header,
            include_visited_network: profile.ims.register.include_visited_network,
            include_access_network_info: profile_includes_pani,
            include_sip_instance: profile.ims.register.always_add_sip_instance,
        },
        // A standards-derived proactive declaration is not evidence of a
        // server demand. Keep response-driven 400/403 identity hints gated on
        // a real escalation (or an explicitly required carrier policy).
        server_required_sec_agree: required
            && (profile.ims.register.sec_agree_mode == "required"
                || !crate::connectivity::modems::ims::vowifi::profiles::is_standard_derived_profile(profile)),
        security_client_offer: CellularImsSecurityClientOffer::Full,
        security_mechanism: None,
    };
    // A database row can be syntactically valid yet disagree with a visited
    // P-CSCF's initial REGISTER expectations. Keep the profile-specific form
    // first, then allow one conservative generic form to proceed to AKA. The
    // transaction loop still refuses this fallback after an authentication
    // round, so it cannot mask bad credentials or USIM authentication errors.
    let fallback = CellularImsRegisterVariant {
        label: "generic_ims_register_fallback",
        // Header interoperability must not erase the already-selected AKA
        // identity. An empty AKA header is still an unauthenticated request.
        authorization,
        policy: sip::RegisterRequestPolicy {
            advertise_sec_agree: advertise || primary.server_required_sec_agree,
            // Retract only a local proactive declaration, never an explicit
            // configured requirement. Observed requirements are carried by
            // RegisterFallbackState across later static candidates.
            require_sec_agree: primary.server_required_sec_agree,
            proxy_require_sec_agree: primary.server_required_sec_agree
                && primary.policy.proxy_require_sec_agree,
            include_mmtel_features: profile.ims.register.include_mmtel_features,
            include_video_feature: false,
            include_route_header: profile.ims.register.include_route_header,
            include_visited_network: profile.ims.register.include_visited_network,
            include_access_network_info: profile_includes_pani,
            include_sip_instance: profile.ims.register.always_add_sip_instance,
        },
        server_required_sec_agree: primary.server_required_sec_agree,
        security_client_offer: CellularImsSecurityClientOffer::Full,
        security_mechanism: None,
    };
    let mut variants = vec![primary, fallback];
    // RFC 3455 §4.3.2.1 says a UA SHOULD NOT originate P-Visited-Network-ID.
    // Keep a single omission candidate for catalog rows that explicitly carry
    // the header, since some legacy P-CSCFs reject that extension from a UE.
    if profile.ims.register.include_visited_network
        || profile.ims.register.visited_network_header.is_some()
    {
        variants.push(primary.without_visited_network());
    }
    // These are deliberately linear, not a Cartesian product. They only run
    // after an authentication-free format rejection/timeout, within the
    // session-wide candidate budget, and never alter the selected PLMN.
    if fallback.policy.include_access_network_info {
        variants.push(fallback.without_access_network_info());
    }
    if fallback.policy.include_route_header {
        variants.push(fallback.without_route_header());
    }
    if fallback.policy.include_sip_instance {
        variants.push(fallback.without_sip_instance());
    }
    // Last resort for profiles that explicitly start without an AKA identity.
    // Empty AKA is unauthenticated identity, not a computed challenge response;
    // keep it on subsequent variants once supplied. Derived LTE starts with
    // that identity already and must never lose it by entering generic.
    //
    // Appended rather than reordered: no operator loses its unauthenticated
    // first attempt, and this only runs after every other shape was rejected.
    // Skipped when the profile already starts from an empty AKA, since then the
    // shapes above already carry one.
    if authorization == CellularImsInitialAuthorization::None && !disabled {
        // The empty AKA alone is not enough. The observed Maxis sequence is
        // cumulative -- Security-Client, then Require, then Proxy-Require, then
        // the empty AKA -- and a candidate carrying only the last step is
        // answered 421 (Require: sec-agree missing), exactly as measured on the
        // device. So this candidate stacks the sec-agree headers *and* the empty
        // AKA, which together are step four of that sequence.
        variants.push(CellularImsRegisterVariant {
            label: "ims_features_empty_aka_last_resort",
            authorization: CellularImsInitialAuthorization::UriFirstEmptyAka,
            ..primary.requiring_sec_agree()
        });
    }
    variants
}

struct CellularImsRegisterAuthenticator {
    identity: ImsIdentity,
    ids: RequestIds,
    sip_instance: String,
    offered_security: String,
    // Frozen for this entire procedure: SM7 must repeat the offer sent in SM1.
    offered_security_binding: SecAgree,
    route: ImsRoute,
    pending: Option<PreparedAuth>,
    mode: RegistrationMode,
    xfrm_plan: Option<XfrmInstallPlan>,
    device: CellularImsDeviceBinding,
    runtime: CellularImsRuntime,
    reuse_security: bool,
    resync_sent: bool,
    security_mechanism: Option<usize>,
    required_security: bool,
    aka_aid: Vec<u8>,
    auth_binding: Option<UiccCardBinding>,
    provisioning: Option<uicc_ims::provisioning::UiccImsProvisioning>,
    register_policy: sip::RegisterRequestPolicy,
    profile: &'static CarrierProfile,
    effective_ims: EffectiveImsProfile,
    visited_network_header: Option<String>,
    access_network: Option<ImsAccessNetworkContext>,
    expires_seconds: u32,
    /// CSeq of the most recent REGISTER actually emitted by this exchange.
    /// Min-Expires retries and AKA challenges all advance the sequence, so the
    /// next refresh must continue from here instead of assuming a fixed number
    /// of authentication rounds.
    last_cseq: u32,
    /// Authorization carried by the initial (unauthenticated) REGISTER. A 423
    /// rebuild repeats the same initial shape with a longer lease, so the
    /// authenticator must remember what the first request looked like instead
    /// of reconstructing it from the 401 challenge.
    initial_authorization: Option<String>,
    /// Digest AKA state used to construct each authenticated refresh request.
    refresh_authorization: Option<CellularImsRefreshAuthorization>,
    /// Security-Client offered on the initial REGISTER, if any.
    initial_security_client: Option<String>,
    /// Security-Verify carried by an already protected refresh. A 423 retry is
    /// still part of that protected registration flow and must not fall back to
    /// an unprotected "initial" header shape.
    refresh_security_verify: Option<String>,
    /// Mandatory per-line worker used for SIP/IPsec sockets.
    worker: UeWorkerHandle,
    worker_binding: UeWorkerBinding,
}

impl CellularImsRegisterAuthenticator {
    fn new(
        identity: ImsIdentity,
        ids: RequestIds,
        sip_instance: String,
        offered_security_binding: SecAgree,
        offered_security: String,
        route: ImsRoute,
        device: CellularImsDeviceBinding,
        runtime: CellularImsRuntime,
        reuse_security: bool,
        aka_aid: Vec<u8>,
        register_policy: sip::RegisterRequestPolicy,
        profile: &'static CarrierProfile,
        effective_ims: EffectiveImsProfile,
        visited_network_header: Option<String>,
        access_network: Option<ImsAccessNetworkContext>,
        initial_authorization: Option<String>,
        refresh_authorization: Option<CellularImsRefreshAuthorization>,
        initial_security_client: Option<String>,
        refresh_security_verify: Option<String>,
        worker: UeWorkerHandle,
    ) -> Self {
        let last_cseq = ids.cseq;
        Self {
            identity,
            ids,
            sip_instance,
            offered_security,
            offered_security_binding,
            route,
            pending: None,
            mode: RegistrationMode::None,
            xfrm_plan: None,
            device,
            runtime,
            reuse_security,
            resync_sent: false,
            security_mechanism: None,
            required_security: false,
            aka_aid,
            auth_binding: None,
            provisioning: None,
            register_policy,
            profile,
            effective_ims,
            visited_network_header,
            access_network,
            expires_seconds: profile.ims.register.expires_seconds,
            last_cseq,
            initial_authorization,
            refresh_authorization,
            initial_security_client,
            refresh_security_verify,
            worker_binding: worker.bind(),
            worker,
        }
    }

    fn ensure_task_current(&self) -> Result<(), ImsError> {
        if !self.runtime.task_is_current() {
            return Err(ImsError::new(code::RUNTIME_NOT_RUNNING));
        }
        ensure_worker_binding_current_ims(&self.worker_binding)
    }

    fn with_auth_binding(mut self, binding: Option<UiccCardBinding>) -> Self {
        self.auth_binding = binding;
        self
    }

    fn with_provisioning(mut self, provisioning: uicc_ims::provisioning::UiccImsProvisioning) -> Self {
        self.provisioning = Some(provisioning);
        self
    }

    async fn verify_provisioning(&self) -> Result<(), ImsError> {
        self.ensure_task_current()?;
        let expected = self.provisioning.as_ref().ok_or_else(|| ImsError::new("ims_uicc_provisioning_invalid"))?;
        verify_ims_registration_material(&self.device, self.auth_binding.as_ref(), expected).await?;
        self.ensure_task_current()
    }

    fn with_required_security(mut self, required: bool) -> Self {
        self.required_security = required;
        self
    }

    fn with_security_mechanism(mut self, mechanism: Option<usize>) -> Self {
        self.security_mechanism = mechanism;
        self
    }

    fn with_expires_seconds(mut self, expires_seconds: u32) -> Self {
        self.expires_seconds = expires_seconds;
        self
    }

    /// Return the last challenge-bound Authorization generated by this
    /// authenticator. It is intentionally copied only after a successful
    /// REGISTER; a failed challenge must never poison the live session's
    /// reregistration credentials.
    fn emitted_authorization(&self) -> Option<&CellularImsRefreshAuthorization> {
        // A pending AUTS replaces the last emitted request, even though older
        // credentials remain retained for rollback. Never borrow their proof.
        match self.pending.as_ref() {
            Some(prepared) => prepared.refresh_authorization.as_ref(),
            None => self.refresh_authorization.as_ref(),
        }
    }

    fn refresh_authorization(&self) -> Option<CellularImsRefreshAuthorization> {
        self.emitted_authorization().cloned()
    }

    /// Return the authenticator state emitted by the successful REGISTER and
    /// commit a server-provided nextnonce to that state. This keeps the
    /// challenge state transactional: a failed response cannot replace the
    /// session's last known-good nonce. Failure preserves only the original
    /// association's consumed nonce-count via `refresh_authorization_after_failure`.
    fn refresh_authorization_after_success(
        &self,
        response: &[u8],
    ) -> Result<Option<CellularImsRefreshAuthorization>, ImsError> {
        self.validate_success(response)?;
        let Some(mut authorization) = self.refresh_authorization() else {
            return Ok(None);
        };
        authorization.apply_success_authentication_info(response)?;
        Ok(Some(authorization))
    }

    fn refresh_authorization_after_failure(&self) -> Option<CellularImsRefreshAuthorization> {
        self.refresh_authorization.clone()
    }

    async fn rollback_security(&mut self, channel: &mut CellularImsSipChannel) {
        channel.rollback_security();
        if let Some(plan) = self.xfrm_plan.take() {
            if self.worker_binding.is_current() {
                ipsec::uninstall_plan_in_worker(&plan, &self.worker_binding).await;
            } else {
                tracing::warn!(
                    "Skipping tentative VoLTE XFRM cleanup on a stale UE worker generation"
                );
            }
        }
    }

    async fn prepare_aka_result(
        &mut self,
        challenge: digest_aka::DigestChallenge,
        aka: crate::connectivity::modems::ims::vowifi::qmi_uim::UsimAkaApduResult,
        security_server: Option<super::security_agreement::Agreement>,
        channel: &mut CellularImsSipChannel,
    ) -> Result<(), ImsError> {
        if let Some(auts) = aka.auts.as_deref() {
            if auts.len() != 14 { return Err(ImsError::new(code::AKA_MATERIAL_INVALID)); }
            if self.resync_sent { return Err(ImsError::new("ims_aka_resync_repeated")); }
            // AUTS is an authentication message, not permission to downgrade a
            // protected refresh. Keep SM1's offer and the active Security-Verify.
            self.route = channel.advertised_route();
            let request_uri = sip::register_request_uri_with_target(
                self.profile,
                effective_register_target(&self.effective_ims),
                &self.route,
            );
            let (security_client, security_verify, mut register_policy) =
                unnegotiated_authenticated_security(
                    self.initial_security_client.as_deref(),
                    self.register_policy,
                );
            let security_verify = channel
                .security_verify()
                .map(str::to_string)
                .or(security_verify);
            if security_verify.is_some() {
                register_policy.require_sec_agree = true;
            }
            let cnonce = challenge.qop.as_ref().map(|_| sip::hex_token(8));
            self.resync_sent = true;
            self.pending = Some(PreparedAuth {
                authorization: digest_aka::build_resync_authorization_header_with_digest(
                    &challenge,
                    &self.identity.private_user,
                    &request_uri,
                    auts,
                    cnonce.as_deref(),
                    Some("00000001"),
                ),
                security_client,
                security_verify,
                refresh_authorization: None,
                register_policy,
            });
            return Ok(());
        }

        let (security_client, security_verify, register_policy) = if self.reuse_security {
            let security_verify = channel.security_verify().map(str::to_string);
            self.mode = if security_verify.is_some() {
                RegistrationMode::Ipsec
            } else {
                RegistrationMode::from_transport(channel.route().transport)
            };
            let mut register_policy = self.register_policy;
            register_policy.require_sec_agree = security_verify.is_some();
            if security_verify.is_none() {
                register_policy.proxy_require_sec_agree = false;
            }
            // TS 24.229 section 5.1.1.4.2 requires a protected AKA
            // re-registration to repeat the negotiated Security-Client offer
            // and mirror it with Security-Verify. Omitting Security-Client
            // makes the P-CSCF reject an otherwise valid refresh with 4xx.
            (
                security_verify
                    .as_ref()
                    .map(|_| self.offered_security.clone()),
                security_verify.clone(),
                register_policy,
            )
        } else if channel.security_verify().is_some() && security_server.is_none() {
            // A protected refresh can be challenged for AKA without starting a
            // new security negotiation. Keep the current SA and repeat both
            // security headers; dropping Security-Verify here would turn the
            // authenticated retry into an inconsistent protected request.
            self.mode = RegistrationMode::Ipsec;
            let mut register_policy = self.register_policy;
            register_policy.require_sec_agree = true;
            (
                Some(self.offered_security.clone()),
                channel.security_verify().map(str::to_string),
                register_policy,
            )
        } else if let Some(agreement) = security_server {
            let selected = agreement.binding;
            let verify = agreement.verify;
            let algs = agreement.algorithms;
            // SM1 already reserved and advertised the replacement tuple.
            // Only the challenge authorizes installing new SAs; SM7 must use
            // exactly that frozen offer, not allocate different parameters.
            if let Some(previous) = channel.security_verify() {
                let previous = select_security_server_for_mechanism(self.profile, &[previous.to_string()], self.security_mechanism)?
                    .ok_or_else(|| ImsError::new(code::SECURITY_SERVER_INVALID))?
                    .binding;
                ipsec::validate_server_rollover(&previous, &selected).map_err(to_ims_error)?;
                if self.offered_security_binding.port_c == channel.send_route().local_addr.port()
                    || self.offered_security_binding.port_s != channel.route().local_addr.port()
                {
                    return Err(ImsError::new(code::SECURITY_SERVER_INVALID));
                }
            }
            // Both ports/SPIs were offered before the challenge. Never generate
            // a different Security-Client in SM7: the P-CSCF already installed
            // its registration SAs using SM1. Re-reserve exact ports only if a
            // previous authentication round in this procedure was rolled back.
            channel
                .reserve_security_receive_port_in_worker_at(
                    &self.worker,
                    self.offered_security_binding.port_s,
                )
                .await?;
            channel
                .reserve_security_send_port_in_worker_at(
                    &self.worker,
                    self.offered_security_binding.port_c,
                    self.offered_security_binding.port_s,
                )
                .await?;
            self.runtime
                .update(|state| state.stage = CellularImsStage::Ipsec)
                .await;
            let route = channel.route();
            let plan = ipsec::build_install_plan_for_transport(
                route.local_addr.ip(),
                route.pcscf_addr.ip(),
                &self.offered_security_binding,
                &selected,
                &aka.ik,
                &aka.ck,
                algs,
                if route.transport == SipTransport::Udp { ipsec::XfrmTransport::Udp } else { ipsec::XfrmTransport::Tcp },
            )
            .map_err(to_ims_error)?;
            ipsec::install_plan_in_worker(&plan, &self.worker_binding)
                .await
                .map_err(to_ims_error)?;
            let protected_send_route = ImsRoute {
                local_addr: SocketAddr::new(
                    route.local_addr.ip(),
                    self.offered_security_binding.port_c,
                ),
                pcscf_addr: SocketAddr::new(route.pcscf_addr.ip(), selected.port_s),
                transport: route.transport,
            };
            let receive_local =
                SocketAddr::new(route.local_addr.ip(), self.offered_security_binding.port_s);
            let receive_remote = SocketAddr::new(route.pcscf_addr.ip(), selected.port_c);
            let activation = channel
                .activate_security_in_worker(
                    protected_send_route,
                    receive_local,
                    receive_remote,
                    Some(verify.clone()),
                    &self.worker,
                )
                .await;
            if let Err(error) = activation {
                if self.worker_binding.is_current() {
                    ipsec::uninstall_plan_in_worker(&plan, &self.worker_binding).await;
                } else {
                    tracing::warn!(
                        "Skipping VoLTE XFRM cleanup after security activation failure on a stale UE worker generation"
                    );
                }
                return Err(error);
            }
            self.xfrm_plan = Some(plan);
            self.mode = RegistrationMode::Ipsec;
            let mut register_policy = self.register_policy;
            register_policy.require_sec_agree = true;
            (
                Some(self.offered_security.clone()),
                Some(verify),
                register_policy,
            )
        } else if self.profile.ims.register.sec_agree_mode == "required" || self.security_mechanism.is_some() {
            return Err(ImsError::new(code::SECURITY_SERVER_MISSING));
        } else {
            self.mode = RegistrationMode::from_transport(channel.route().transport);
            unnegotiated_authenticated_security(
                self.initial_security_client.as_deref(),
                self.register_policy,
            )
        };
        // `self.route` only ever feeds header construction (Via/Contact and the
        // Request-URI), never a socket, so it must carry the advertised route.
        // After sec-agree that means the protected *server* port: TS 24.229
        // §5.1.1.2.2 b)/c) requires the UE to advertise port_us even though the
        // request leaves from port_uc. Advertising port_uc instead points the
        // P-CSCF at a port nothing receives on, so terminating INVITEs are lost.
        self.route = channel.advertised_route();
        let request_uri = sip::register_request_uri_with_target(
            self.profile,
            effective_register_target(&self.effective_ims),
            &self.route,
        );
        let cnonce = sip::hex_token(8);
        let nc = "00000001";
        let proof = digest_aka::compute_aka_response(
            &self.identity.private_user,
            &challenge.realm,
            &aka,
            &challenge.algorithm,
            "REGISTER",
            &request_uri,
            &challenge.nonce,
            challenge.qop.as_deref(),
            &cnonce,
            nc,
        )
        .map_err(to_ims_error)?;
        let refresh_authorization = CellularImsRefreshAuthorization {
            challenge: challenge.clone(),
            aka: aka.clone(),
            aka_origin: crate::connectivity::core::digest_aka::decode_aka_nonce(&challenge.nonce).ok(),
            cnonce,
            nonce_count: 0,
            request_proof: None,
        };
        // Validate the state once here, but defer consuming nonce-count 1 to
        // authenticated_request(), which is the point at which the request is
        // actually emitted.
        let _ = digest_aka::build_authorization_header(
            &challenge,
            &self.identity.private_user,
            &request_uri,
            &proof,
            &refresh_authorization.cnonce,
            nc,
        );
        self.pending = Some(PreparedAuth {
            authorization: String::new(),
            refresh_authorization: Some(refresh_authorization),
            security_client,
            security_verify,
            register_policy,
        });
        Ok(())
    }

    fn with_worker_binding(mut self, worker_binding: UeWorkerBinding) -> Self {
        self.worker_binding = worker_binding;
        self
    }
}

fn select_security_server_for_mechanism(
    profile: &CarrierProfile, values: &[String], mechanism: Option<usize>,
) -> Result<Option<super::security_agreement::Agreement>, ImsError> {
    let Some(index) = mechanism else { return select_security_server(profile, values); };
    if profile.ims.register.sec_agree_mode == "disabled" {
        return Err(ImsError::new(code::SECURITY_SERVER_INVALID));
    }
    let offered = profile.ims.register.security_client_mechanisms.get(index)
        .ok_or_else(|| ImsError::new(code::SECURITY_SERVER_INVALID))?;
    // The challenge must match the singleton actually sent, not merely some
    // other mechanism in the shared profile. Keep the complete Verify list.
    super::security_agreement::select(values, &[*offered], true).map_err(to_ims_error)
}

fn select_security_server(
    profile: &CarrierProfile,
    values: &[String],
) -> Result<Option<super::security_agreement::Agreement>, ImsError> {
    if profile.ims.register.sec_agree_mode == "disabled" && !values.is_empty() {
        // An unsolicited challenge cannot override an explicit no-IPsec policy.
        return Err(ImsError::new(code::SECURITY_SERVER_INVALID));
    }
    let selected = super::security_agreement::select(
        values,
        profile.ims.register.security_client_mechanisms,
        profile.ims.register.strict_security_server_offer,
    );
    if selected.is_err() {
        // Never log the raw list: unknown extensions may contain private data.
        tracing::warn!(
            offer_count = values.len(),
            "VoLTE REGISTER challenge has no usable Security-Server offer"
        );
    }
    selected.map_err(to_ims_error)
}

async fn reserve_refresh_security_offer(
    channel: &mut CellularImsSipChannel,
    worker: &UeWorkerHandle,
    current: SecAgree,
) -> Result<SecAgree, ImsError> {
    let server_port = channel
        .reserve_security_receive_port_in_worker_at(worker, current.port_s)
        .await?;
    let client_port = channel
        .reserve_security_send_port_in_worker(worker, server_port)
        .await?;
    Ok(offered_refresh_security(current, client_port))
}

fn offered_refresh_security(current: SecAgree, client_port: u16) -> SecAgree {
    loop {
        let offered = offered_security(client_port, current.port_s);
        if offered.spi_c != current.spi_c
            && offered.spi_c != current.spi_s
            && offered.spi_s != current.spi_c
            && offered.spi_s != current.spi_s
        {
            return offered;
        }
    }
}

fn ensure_worker_binding_current(binding: &UeWorkerBinding) -> Result<(), CellularImsError> {
    if binding.is_current() {
        Ok(())
    } else {
        Err(CellularImsError::new(
            code::RUNTIME_UE_WORKER_GENERATION_CHANGED,
        ))
    }
}

fn ensure_worker_binding_current_ims(binding: &UeWorkerBinding) -> Result<(), ImsError> {
    ensure_worker_binding_current(binding).map_err(to_ims_error)
}

fn ensure_required_security_before_aka(
    profile: &CarrierProfile,
    usable_server: bool,
    protected_binding: bool,
) -> Result<(), ImsError> {
    if profile.ims.register.sec_agree_mode == "required" && !usable_server && !protected_binding {
        return Err(ImsError::new(code::SECURITY_SERVER_MISSING));
    }
    Ok(())
}

impl RegisterAuthenticator<CellularImsSipChannel> for CellularImsRegisterAuthenticator {
    fn validate_request(&self, request: &[u8]) -> Result<(), ImsError> {
        if let Some(state) = self.emitted_authorization() {
            state.request_proof.as_ref()
                .ok_or_else(|| ImsError::new("digest_request_auth_context_missing"))?
                .validate_request(request)?;
        }
        Ok(())
    }

    fn validate_success(&self, response: &[u8]) -> Result<(), ImsError> {
        if self.resync_sent && self.pending.as_ref().and_then(|pending| pending.refresh_authorization.as_ref()).is_none_or(|state| state.request_proof.is_none()) {
            return Err(ImsError::new("ims_aka_resync_unexpected_status"));
        }
        crate::connectivity::core::digest_aka::validate_response_authentication(
            self.emitted_authorization().and_then(|state| state.request_proof.as_ref()), response,
        )?;
        Ok(())
    }

    async fn prepare_authenticated_channel(
        &mut self,
        challenge_response: &[u8],
        channel: &mut CellularImsSipChannel,
    ) -> Result<(), ImsError> {
        self.ensure_task_current()?;
        self.verify_provisioning().await?;
        self.runtime
            .update(|state| state.stage = CellularImsStage::IdentityAka)
            .await;
        let security_server_values = sip::header_values(challenge_response, "Security-Server");
        let security_server = select_security_server_for_mechanism(self.profile, &security_server_values, self.security_mechanism)?;
        let challenge = parse_digest_challenge(challenge_response).map_err(to_ims_error)?;
        if channel.route().transport == SipTransport::Tls && security_server.is_some() {
            return Err(ImsError::new(code::TLS_IPSEC_UNSUPPORTED));
        }
        // Only credentials used by the preceding request are reusable. AUTS
        // deliberately has no proof state and cannot fall through to an older
        // session's credentials just because those are still retained for rollback.
        let previous = match &self.pending {
            Some(pending) => pending.refresh_authorization.clone(),
            None => self.refresh_authorization.clone(),
        }.filter(|state| state.nonce_count > 0);
        let action = crate::connectivity::core::digest_aka::challenge_action(
            &challenge, previous.as_ref().map(|state| &state.challenge),
            previous.as_ref().and_then(|state| state.aka_origin.as_ref()),
        )?;
        if action == crate::connectivity::core::digest_aka::ChallengeAction::ReuseCredentials {
            let current_verify = channel.security_verify();
            if security_server.as_ref().is_some_and(|offer| current_verify != Some(offer.verify.as_str())) {
                return Err(ImsError::new("digest_stale_security_changed"));
            }
            if (self.required_security || self.security_mechanism.is_some()) && current_verify.is_none() {
                return Err(ImsError::new(code::SECURITY_SERVER_MISSING));
            }
            ensure_required_security_before_aka(self.profile, false, current_verify.is_some())?;
            verify_ims_card_binding(&self.device, self.auth_binding.as_ref()).await?;
            self.ensure_task_current()?;
            let previous = previous.expect("stale reuse requires sent credential context");
            let reuse_security = self.reuse_security;
            self.reuse_security = true;
            let result = self.prepare_aka_result(challenge, previous.aka, None, channel).await;
            self.reuse_security = reuse_security;
            return result;
        }
        // A genuinely fresh AKA vector replaces only this procedure's tentative
        // SA. Stale renewal above keeps the protected flow and never replays UICC.
        if self.xfrm_plan.is_some() {
            self.rollback_security(channel).await;
        }
        self.pending = None;
        if self.required_security && security_server.is_none() && channel.security_verify().is_none() {
            return Err(ImsError::new(code::SECURITY_SERVER_MISSING));
        }
        if self.security_mechanism.is_some() && security_server.is_none() && channel.security_verify().is_none() {
            return Err(ImsError::new(code::SECURITY_SERVER_MISSING));
        }
        tracing::info!(
            security_server_count = security_server_values.len(),
            usable_security_server_present = security_server.is_some(),
            initial_security_client_present = self.initial_security_client.is_some(),
            declared_require_sec_agree = self.register_policy.require_sec_agree,
            sensitive_values = "redacted",
            "VoLTE IMS REGISTER authentication challenge metadata received"
        );
        ensure_required_security_before_aka(
            self.profile,
            security_server.is_some(),
            channel.security_verify().is_some(),
        )?;
        let aka_challenge = digest_aka::decode_aka_nonce(&challenge.nonce).map_err(to_ims_error)?;
        let aid = self.aka_aid.clone();
        let rand = aka_challenge.rand;
        let autn = aka_challenge.autn;
        let qmi_device = self.device.qmi_device.clone();
        let uim_slot = self.device.uim_slot;
        let aka_runtime = self.runtime.clone();
        self.ensure_task_current()?;
        verify_ims_card_binding(&self.device, self.auth_binding.as_ref()).await?;
        let aka = tokio::task::spawn_blocking(move || {
            if !aka_runtime.task_is_current() {
                return Err(CellularImsError::new(code::RUNTIME_NOT_RUNNING));
            }
            identity::run_usim_aka(
                QMI_PROXY_SOCKET,
                qmi_device.as_str(),
                uim_slot,
                &aid,
                &rand,
                &autn,
                2,
                Duration::from_secs(5),
                Duration::from_millis(300),
            )
        })
        .await
        .map_err(|_| ImsError::new(code::USIM_AKA_FAILED))?
        .map_err(to_ims_error)?;

        self.verify_provisioning().await?;
        self.ensure_task_current()?;
        tracing::info!(
            res_length = aka.res.len(),
            ck_length = aka.ck.len(),
            ik_length = aka.ik.len(),
            auts_length = aka.auts.as_ref().map(Vec::len),
            sensitive_values = "redacted",
            "VoLTE USIM AKA result metadata"
        );
        self.prepare_aka_result(challenge, aka, security_server, channel)
            .await
    }

    async fn authenticated_request(
        &mut self,
        _challenge_response: &[u8],
        cseq: u32,
    ) -> Result<Vec<u8>, ImsError> {
        self.ensure_task_current()?;
        self.verify_provisioning().await?;
        self.runtime
            .update(|state| state.stage = CellularImsStage::RegisterAuthenticated)
            .await;
        self.ensure_task_current()?;
        let mut prepared = self
            .pending
            .clone()
            .ok_or(ImsError::new(code::REGISTER_AUTH_NOT_PREPARED))?;
        let mut ids = self.ids.clone();
        ids.cseq = self.ids.cseq.saturating_add(cseq.saturating_sub(1));
        self.last_cseq = ids.cseq;
        if let Some(mut refresh_authorization) = prepared.refresh_authorization.clone() {
            let request_uri = sip::register_request_uri_with_target(
                self.profile,
                effective_register_target(&self.effective_ims),
                &self.route,
            );
            prepared.authorization = refresh_authorization
                .authorization_for(&self.identity, &request_uri)
                .map_err(to_ims_error)?;
            prepared.refresh_authorization = Some(refresh_authorization);
            self.pending = Some(prepared.clone());
        }
        let request = sip::build_register_from_profile_with_target_visited_and_access(
            self.profile,
            effective_register_target(&self.effective_ims),
            sip::RegisterPhase::Authenticated,
            &self.identity,
            &self.route,
            &ids,
            self.expires_seconds,
            Some(&prepared.authorization),
            prepared.security_client.as_deref(),
            prepared.security_verify.as_deref(),
            &self.sip_instance,
            prepared.register_policy,
            self.visited_network_header.as_deref(),
            self.access_network.as_ref(),
        );
        let diagnostic_offer = sip::header_value(&request, "Security-Client");
        let diagnostic_digest = prepared.refresh_authorization.as_ref().map(|state| state.challenge.algorithm.clone());
        self.runtime.observe_diagnostics(|diagnostics| {
            diagnostics.offer(diagnostic_offer.as_deref());
            diagnostics.facts.digest_algorithm = diagnostic_digest.as_deref().and_then(reg_diag::DigestAlgorithm::parse);
        }).await;
        tracing::info!(
            registration_mode = self.mode.as_str(),
            request_authorization_present =
                !sip::header_values(&request, "Authorization").is_empty(),
            request_security_client_present =
                !sip::header_values(&request, "Security-Client").is_empty(),
            request_security_verify_present =
                !sip::header_values(&request, "Security-Verify").is_empty(),
            request_require_present = !sip::header_values(&request, "Require").is_empty(),
            request_proxy_require_present =
                !sip::header_values(&request, "Proxy-Require").is_empty(),
            request_call_id_matches_initial = sip::header_value(&request, "Call-ID").as_deref()
                == Some(self.ids.call_id.as_str()),
            request_cseq = sip::header_value(&request, "CSeq"),
            sensitive_values = "redacted",
            "VoLTE IMS authenticated REGISTER request metadata prepared"
        );
        Ok(request)
    }

    async fn rebuild_register_with_min_expires(
        &mut self,
        challenge_response: &[u8],
        cseq: u32,
        min_expires: u32,
        authenticated: bool,
    ) -> Result<Vec<u8>, ImsError> {
        self.ensure_task_current()?;
        self.verify_provisioning().await?;
        if authenticated {
            // Keep the negotiated security context and challenge proof; only
            // the lease floor changes for the retry.
            self.expires_seconds = min_expires.max(self.expires_seconds);
            return self.authenticated_request(challenge_response, cseq).await;
        }
        self.expires_seconds = min_expires;
        // A refresh request is already authenticated before the registrar can
        // answer 423. RFC 3261/TS 24.229 require the Min-Expires retry to stay
        // on the same REGISTER flow; rebuilding the unauthenticated initial
        // shape here drops Security-Verify and sends a stale/empty digest. Keep
        // the existing channel and recompute the digest for the new Expires.
        if self.refresh_authorization.is_some() {
            let mut ids = self.ids.clone();
            ids.cseq = self.ids.cseq.saturating_add(cseq.saturating_sub(1));
            self.last_cseq = ids.cseq;
            let request_uri = sip::register_request_uri_with_target(
                self.profile,
                effective_register_target(&self.effective_ims),
                &self.route,
            );
            let mut refresh_authorization = self
                .refresh_authorization
                .clone()
                .ok_or(ImsError::new(code::REGISTER_AUTH_NOT_PREPARED))?;
            let authorization = refresh_authorization
                .authorization_for(&self.identity, &request_uri)
                .map_err(to_ims_error)?;
            self.refresh_authorization = Some(refresh_authorization);
            return Ok(
                sip::build_register_from_profile_with_target_visited_and_access(
                    self.profile,
                    effective_register_target(&self.effective_ims),
                    sip::RegisterPhase::Refresh,
                    &self.identity,
                    &self.route,
                    &ids,
                    self.expires_seconds,
                    Some(&authorization),
                    self.initial_security_client.as_deref(),
                    self.refresh_security_verify.as_deref(),
                    &self.sip_instance,
                    self.register_policy,
                    self.visited_network_header.as_deref(),
                    self.access_network.as_ref(),
                ),
            );
        }
        let mut ids = self.ids.clone();
        ids.cseq = self.ids.cseq.saturating_add(cseq.saturating_sub(1));
        self.last_cseq = ids.cseq;
        let authorization =
            if let Some(mut refresh_authorization) = self.refresh_authorization.clone() {
                let request_uri = sip::register_request_uri_with_target(
                    self.profile,
                    effective_register_target(&self.effective_ims),
                    &self.route,
                );
                let authorization = refresh_authorization
                    .authorization_for(&self.identity, &request_uri)
                    .map_err(to_ims_error)?;
                self.refresh_authorization = Some(refresh_authorization);
                Some(authorization)
            } else {
                self.initial_authorization.as_deref().map(str::to_string)
            };
        Ok(
            sip::build_register_from_profile_with_target_visited_and_access(
                self.profile,
                effective_register_target(&self.effective_ims),
                sip::RegisterPhase::Initial,
                &self.identity,
                &self.route,
                &ids,
                self.expires_seconds,
                authorization.as_deref(),
                self.initial_security_client.as_deref(),
                None,
                &self.sip_instance,
                self.register_policy,
                self.visited_network_header.as_deref(),
                self.access_network.as_ref(),
            ),
        )
    }
}

pub async fn connect_live_for_line(
    live: &CellularImsLiveHandle,
    device: &CellularImsDeviceBinding,
    ims_bearer_transport: Option<&dyn ImsBearerTransport>,
    runtime: &Arc<CellularImsRuntime>,
    access_network_runtime: &ImsAccessNetworkRuntime,
    profile_candidate: &ImsProfileCandidate,
    allow_roaming: bool,
    data_slot_mode: DataSlotMode,
    dedupe_enabled: bool,
    profile_store: ProfileStore,
    sim_override: SimOverride,
    database: Arc<Database>,
    notification_sender: Arc<NotificationSender>,
) -> Result<CellularImsRuntimeStatus, CellularImsError> {
    // Fail closed even if a future caller bypasses the API restore workflow.
    // Existing protected refreshes deliberately do not pass this bring-up gate.
    let registration_coordinator =
        crate::connectivity::core::ims_registration_coordinator::for_line(&device.line_id);
    let _registration_permit = registration_coordinator
        .admit(crate::connectivity::core::ims_access::ImsAccess::Cellular)
        .await
        .map_err(|reason| {
            CellularImsError::with_detail(reason, "cellular registration is parked")
        })?;
    // Connection, media and address-family intent are all supplied for this
    // physical line.
    let _advance = runtime.advance_guard().await;
    if !runtime.mm_binding_ready() {
        return Err(CellularImsError::new("cellular_ims_mm_binding_calibrating"));
    }
    if live.session.lock().await.is_some() {
        return Ok(runtime.status().await);
    }
    cleanup_retained_failed_bearer(live).await;
    let generation = runtime
        .admitted_generation()
        .ok_or_else(|| CellularImsError::new("cellular_ims_mm_binding_calibrating"))?;
    // Carry the immutable token through all nested MM helpers and the live
    // listener. Final-result checks alone miss delayed refresh/error updates.
    let scoped_runtime;
    let runtime = if !crate::hardware::cellular::backends::is_native_selector(&device.modem_id) {
        scoped_runtime = Arc::new(runtime.for_generation(generation));
        &scoped_runtime
    } else {
        runtime
    };
    let diagnostic_scope = runtime.begin_diagnostics().await;
    let diagnostic_runtime = Arc::new(runtime.with_diagnostics(diagnostic_scope));
    let runtime = &diagnostic_runtime;
    runtime
        .update(|state| {
            state.phase = CellularImsPhase::Starting;
            state.stage = CellularImsStage::Starting;
            state.session_started_at = Some(now());
            state.registered_at = None;
            state.last_register_refresh_at = None;
            state.register_refresh_count = 0;
            state.last_error = None;
            state.qmi_device = Some(device.qmi_device.clone());
            state.native_bearer_endpoint = None;
            state.native_bearer_session = None;
            state.bearer_interface = None;
            state.bearer_ip_type = None;
            state.bearer_path = None;
            state.at_cid = None;
            state.current_ip_family = None;
            state.connection_attempts.clear();
        })
        .await;

    // Production always retains the complete multi-SIM fallback policy. No
    // per-line, per-SIM or catalog field may narrow this attempt plan.
    let plan = ImsConnectionPlan::default();

    match connect_inner(
        live,
        runtime,
        access_network_runtime,
        generation,
        device,
        ims_bearer_transport,
        plan,
        allow_roaming,
        data_slot_mode,
        &profile_store,
        profile_candidate,
        &sim_override,
        #[cfg(target_os = "linux")]
        None,
    )
    .await
    {
        Ok(session) => {
            let mode = if session.xfrm_plan.is_some() {
                RegistrationMode::Ipsec
            } else {
                RegistrationMode::from_transport(session.channel.route().transport)
            };
            let pcscf = session.pcscf.to_string();
            let data_path_mode = session.data_slot_mode.as_str().to_string();
            let mut session = Some(session);
            let mut slot = live.session.lock().await;
            let published = runtime
                .update_current(generation, |state| {
                    *slot = session.take();
                    live.operator.set_ready(true);
                    state.phase = CellularImsPhase::Registered;
                    state.stage = CellularImsStage::Registered;
                    state.registration_mode = mode;
                    state.pcscf = Some(pcscf);
                    state.registered_at = Some(now());
                    // The initial REGISTER transaction already proved both
                    // directions of the SIP path. Seed the health timestamps
                    // so the UI cannot present a freshly-created session with
                    // an empty/unknown data path.
                    state.last_tx_at = Some(now());
                    state.last_rx_at = Some(now());
                    state.data_path_mode = Some(data_path_mode);
                    state.recovery_state = super::runtime::CellularImsRecoveryState::Registered;
                    state.manual_retry_available = false;
                    state.next_retry_at = None;
                })
                .await;
            if !published {
                // advance_guard and the calibration admission gate exclude a
                // new session. Release only this just-completed old attempt.
                *slot = session.take();
                drop(slot);
                cleanup_live_session_with_binding(live, false).await;
                return Err(CellularImsError::new(code::RUNTIME_NOT_RUNNING));
            }
            drop(slot);
            start_live_listener(
                live.clone(),
                device.line_id.clone(),
                Arc::clone(runtime),
                database,
                notification_sender,
                generation,
                dedupe_enabled,
            )
            .await;
            Ok(runtime.status().await)
        }
        Err(error) => {
            runtime.observe_diagnostics(|diagnostics|
                super::runtime::observe_diagnostic_failure(diagnostics, &error, reg_diag::FailureScope::Local)).await;
            let message = error.to_string();
            runtime
                .update_current(generation, |state| {
                    state.phase = CellularImsPhase::Degraded;
                    if let Some(stage) = failure_stage(&error) {
                        state.stage = stage;
                    }
                    state.last_error = Some(message);
                    state.last_failure_at = Some(now());
                })
                .await;
            Err(error)
        }
    }
}

/// One explicit maintenance REGISTER. No server, scheduler, SMS/call listener,
/// refresh loop, data bearer, device initializer or outer recovery is started.
#[cfg(target_os = "linux")]
pub(crate) async fn probe_owned_profile_once(
    probe: &crate::hardware::devices::qcm410::mm_ims_profile_lease::VerifiedProfileProbe,
) -> Result<serde_json::Value, String> {
    use crate::platform::config::ImsProfileSource;
    use crate::platform::netns::{self, NetnsName};
    use crate::services::ue_worker::register_line_worker;
    let mut binding = probe.binding().await?;
    let access_network = ImsAccessNetworkRuntime::default();
    match probe.serving_access(&binding).await {
        Ok(snapshot) => access_network.publish(snapshot),
        Err(_) => access_network.record_refresh_error("profile_probe_serving_context_unavailable"),
    }
    binding.line_id = format!("ims-profile-probe-{}", probe.label());
    let device = CellularImsDeviceBinding::from_modem(&binding).map_err(|e| e.to_string())?;
    let runtime = Arc::new(CellularImsRuntime::new());
    runtime.observe_mm_binding(&binding);
    let generation = runtime
        .admitted_generation()
        .ok_or("mm_ims_profile_probe_binding_not_ready")?;
    let scoped = runtime.for_generation(generation);
    let coordinator =
        crate::connectivity::core::ims_registration_coordinator::for_line(&device.line_id);
    prepare_profile_probe_admission(&coordinator).await;
    let _permit = coordinator
        .admit(crate::connectivity::core::ims_access::ImsAccess::Cellular)
        .await
        .map_err(str::to_string)?;
    let _advance = scoped.advance_guard().await;
    let family = match probe.family() {
        1 => super::plan::IpType::Ipv4,
        2 => super::plan::IpType::Ipv6,
        4 => super::plan::IpType::Ipv4v6,
        _ => return Err("mm_ims_profile_probe_family_invalid".into()),
    };
    let database = Arc::new(
        Database::new(std::path::PathBuf::from(":memory:"))
            .map_err(|_| "mm_ims_profile_probe_memory_database_failed")?,
    );
    let profile_store = ProfileStore::new(
        Arc::new(
            crate::connectivity::modems::ims::vowifi::carrier_catalog::CarrierCatalog::at_path(
                std::path::PathBuf::from("/nonexistent/simadmin-profile-probe.sqlite3"),
            ),
        ),
        database,
    );
    let namespace = NetnsName::for_line(netns::DEFAULT_NAMESPACE_PREFIX, &device.line_id);
    if netns::exists(&namespace) {
        return Err("mm_ims_profile_probe_namespace_exists".into());
    }
    // Unlike ensure(), a concurrent existing namespace must fail, not be adopted.
    let created = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new("ip")
            .args(["netns", "add", namespace.as_str()])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "mm_ims_profile_probe_namespace_create_uncertain")?
    .map_err(|_| "mm_ims_profile_probe_namespace_create_failed")?;
    if !created.status.success() {
        return Err("mm_ims_profile_probe_namespace_create_failed".into());
    }
    let worker = UeWorkerHandle::for_line(&device.line_id, namespace.clone());
    let live = CellularImsLiveHandle::new();
    let result: Result<serde_json::Value, String> = async {
        netns::set_loopback_up(&namespace).await.map_err(|_|"mm_ims_profile_probe_loopback_failed")?;
        worker.spawn().await.map_err(|_|"mm_ims_profile_probe_worker_failed")?;
        worker.wait_ready(Duration::from_secs(10)).await.map_err(|_|"mm_ims_profile_probe_worker_failed")?;
        register_line_worker(&device.line_id,Some(worker.clone()));
        let connected = tokio::time::timeout(Duration::from_secs(240),connect_inner(
            &live,&scoped,&access_network,generation,&device,Some(probe),
            ImsConnectionPlan::for_profile_probe(family),true,DataSlotMode::UeNativeIms,
            &profile_store,&ImsProfileCandidate::automatic(ImsProfileSource::Derived),&SimOverride::default(),Some(probe),
        )).await;
        match connected {
            Ok(Ok(session)) => {
                // A validated REGISTER transaction, not merely a granted address.
                let mode = if session.xfrm_plan.is_some() { "ipsec" } else { "udp" };
                let mut report = serde_json::json!({"registered":true,"registration_mode":mode,"profile_id":session.profile.meta.profile_id,"bearer_interface":session.bearer.interface,"granted_ip_type":session.bearer.ip_type});
                *live.session.lock().await = Some(session);
                // No live listener is installed: no OPTIONS, refreshes or calls.
                let unregister = tokio::time::timeout(Duration::from_secs(40),unregister_live_session(&live,&scoped)).await;
                report["unregister_result"] = probe_unregister_outcome(unregister.ok()).into();
                Ok(report)
            }
            Ok(Err(error)) => Ok(serde_json::json!({"registered":false,"error":error.to_string()})),
            Err(_) => Ok(serde_json::json!({"registered":false,"error":"mm_ims_profile_probe_timeout"})),
        }
    }.await;
    let cleanup_finished =
        tokio::time::timeout(Duration::from_secs(60), cleanup_live_session(&live))
            .await
            .is_ok();
    let drained = probe.drain_bearers().await;
    let worker_stopped = worker.shutdown().await.is_ok();
    register_line_worker(&device.line_id, None);
    // Never remove a namespace still carrying a hardware link or unknown state.
    let only_loopback = netns::links_in(&namespace)
        .await
        .is_ok_and(|links| links.iter().all(|name| name == "lo"));
    let cleaned = cleanup_finished && drained.is_ok() && worker_stopped && only_loopback;
    if cleaned {
        netns::remove(&namespace)
            .await
            .map_err(|_| "mm_ims_profile_probe_namespace_cleanup_failed")?;
    }
    let mut report: serde_json::Value = result?;
    report["bearer_cleanup_verified"] = cleaned.into();
    report["profile_release_required"] = true.into();
    report["diagnostic_required_security"] = probe.require_initial_security().into();
    Ok(report)
}

fn required_security_probe_profile(
    profile: &CarrierProfile,
) -> Result<CarrierProfile, CellularImsError> {
    if !crate::connectivity::modems::ims::vowifi::profiles::is_standard_derived_profile(profile)
        || profile.ims.register.sec_agree_mode == "disabled"
    {
        return Err(CellularImsError::new(
            "mm_ims_profile_probe_security_not_admitted",
        ));
    }
    let mut required = *profile;
    required.ims.register.sec_agree_mode = "required";
    required.ims.register.require_sec_agree_headers = true;
    required.ims.register.proxy_require_sec_agree_headers = true;
    required.ims.register.live_header_variant_set = "diagnostic_initial_security_required";
    Ok(required)
}

fn runtime_profile_preparation_allowed(
    profile: &CarrierProfile,
    data_slot_mode: DataSlotMode,
) -> bool {
    // First production scope is IMS-only. Do not stop ordinary data or alter
    // its profile to make this optional preparation applicable.
    data_slot_mode == DataSlotMode::UeNativeIms
        && crate::connectivity::modems::ims::vowifi::profiles::is_standard_derived_profile(profile)
}

#[cfg(target_os = "linux")]
async fn prepare_profile_probe_admission(
    coordinator: &crate::connectivity::core::ims_registration_coordinator::ImsRegistrationCoordinator,
) {
    // Only the unique maintenance line reaches this entry, after its persisted
    // one-shot lease admission. Do not change the default production policy or
    // authorize WLAN, voice, SMS, or a second access leg.
    let _transition = coordinator.transition_lock.lock().await;
    coordinator
        .publish(
            crate::connectivity::core::ims_access::ImsAccessDecision::cellular_only(
                "ims_owned_profile_probe",
            ),
        )
        .await;
}

#[cfg(target_os = "linux")]
fn probe_unregister_outcome(result: Option<UnregisterResult>) -> &'static str {
    match result {
        Some(UnregisterResult::Confirmed) => "confirmed",
        Some(UnregisterResult::AlreadyExpired) => "already_expired",
        Some(UnregisterResult::Rejected) => "rejected",
        Some(UnregisterResult::AccessLost) => "access_lost",
        None => "timeout",
    }
}

fn failure_stage(error: &CellularImsError) -> Option<CellularImsStage> {
    Some(match error.code() {
        code::MM_IMSI_MISSING | code::IMSI_MISSING => CellularImsStage::Identity,
        code::CARRIER_PROFILE_MISSING | code::CARRIER_IMS_APN_MISSING => {
            CellularImsStage::CarrierProfile
        }
        code::USIM_AID_MISSING
        | code::USIM_AID_NOT_USIM
        | code::USIM_AKA_FAILED
        | code::AKA_MATERIAL_INVALID
        | code::AKA_RES_EMPTY => CellularImsStage::IdentityAka,
        code::RUNTIME_MM_MODEM_WAIT_TIMEOUT => CellularImsStage::Modem,
        code::RUNTIME_CELLULAR_NETWORK_NOT_REGISTERED => CellularImsStage::Radio,
        code::RUNTIME_MM_BEARER_ROAMING_FORBIDDEN
        | code::RUNTIME_MM_BEARER_NOT_CONNECTED
        | code::RUNTIME_MM_BEARER_CONNECT_FAILED
        | code::RUNTIME_IMS_ENDPOINT_UNAVAILABLE
        | code::RUNTIME_IMS_BEARER_START_FAILED
        | code::BEARER_REQUIREMENTS_INVALID
        | code::BEARER_REQUIREMENTS_UNSUPPORTED
        | code::BEARER_SESSION_LOST
        | code::RUNTIME_MM_BEARER_PATH_MISSING
        | code::RUNTIME_IMS_FAMILY_UNSUPPORTED
        | code::DATA_SLOT_MODE_MISSING => CellularImsStage::Bearer,
        code::RUNTIME_ALL_PCSCF_FAILED
        | code::RUNTIME_PROFILE_PCSCF_MISSING
        | code::DHCP_PCSCF_FAILED
        | code::PCSCF_FAMILY_MISMATCH => CellularImsStage::Pcscf,
        code::IP_SETTINGS_MISSING
        | code::IPV6_GATEWAY_MISSING
        | code::BEARER_NETDEV_NOT_UP
        | code::BEARER_NETDEV_RUNTIME_ERROR
        | code::BEARER_NETDEV_NOT_READY => CellularImsStage::IpConfig,
        code::REGISTER_SEND_FAILED
        | code::REGISTER_INITIAL_UNEXPECTED_STATUS
        | code::REGISTER_NONCE_NOT_AKA
        | code::DIGEST_CHALLENGE_MISSING
        | code::DIGEST_REALM_MISSING
        | code::DIGEST_NONCE_MISSING
        | code::DIGEST_NONCE_DECODE_FAILED => CellularImsStage::RegisterInitial,
        code::REGISTER_AUTH_SEND_FAILED | code::REGISTER_AUTH_UNEXPECTED_STATUS => {
            CellularImsStage::RegisterAuthenticated
        }
        code::REGISTER_REFRESH_SEND_FAILED
        | code::REGISTER_REFRESH_RECEIVE_FAILED
        | code::REGISTER_REFRESH_UNEXPECTED_STATUS
        | code::REGISTER_REFRESH_AUTH_FAILED
        | code::RUNTIME_UE_WORKER_GENERATION_CHANGED => CellularImsStage::RegisterRefresh,
        _ => return None,
    })
}

/// The admission gate is deliberately before owned-profile preparation and
/// reporting changes, not merely before the eventual bearer activation.
fn validate_bearer_profile_requirements(
    transport: Option<&dyn ImsBearerTransport>, effective: &EffectiveImsProfile,
) -> Result<(), CellularImsError> {
    effective.validate_bearer().map_err(|reason|
        CellularImsError::with_detail(code::BEARER_REQUIREMENTS_INVALID, reason))?;
    transport.ok_or_else(|| CellularImsError::with_detail(
        code::RUNTIME_IMS_ENDPOINT_UNAVAILABLE, "native_ims_transport_unsupported_for_device"))?
        .validate_ims_bearer_requirements(&effective.bearer)
        .map_err(native_bearer::cellular_ims_error_from_ims_bearer)
}

async fn connect_inner(
    live: &CellularImsLiveHandle,
    runtime: &CellularImsRuntime,
    access_network_runtime: &ImsAccessNetworkRuntime,
    generation: u64,
    device: &CellularImsDeviceBinding,
    ims_bearer_transport: Option<&dyn ImsBearerTransport>,
    plan: ImsConnectionPlan,
    allow_roaming: bool,
    data_slot_mode: DataSlotMode,
    profile_store: &ProfileStore,
    profile_candidate: &ImsProfileCandidate,
    sim_override: &SimOverride,
    #[cfg(target_os = "linux")] diagnostic_profile: Option<
        &crate::hardware::devices::qcm410::mm_ims_profile_lease::VerifiedProfileProbe,
    >,
) -> Result<CellularImsLiveSession, CellularImsError> {
    if !runtime.task_is_current() {
        return Err(CellularImsError::new(code::RUNTIME_NOT_RUNNING));
    }
    // The canonical production plan is always dual-stack -> IPv6 -> IPv4.
    // Only the explicitly isolated maintenance probe receives a bounded plan.
    // AT probes, bearer fallback and SIP local-address order share this object.
    runtime
        .update(|state| state.stage = CellularImsStage::Radio)
        .await;
    let mut device = resolve_device_binding(device, runtime, generation).await?;
    #[cfg(target_os = "linux")]
    if diagnostic_profile
        .is_some_and(|probe| !probe.accepts_endpoint(&device.modem_id, &device.qmi_device))
    {
        return Err(CellularImsError::new(code::BEARER_SESSION_LOST));
    }

    // beta2 readiness gate: wait for the QMI auto-activate marker to settle before
    // driving the modem, so IMS setup does not race the initial UIM provisioning.
    // This is advisory — a timeout falls through to the ordinary modem-readiness
    // checks rather than failing (matching beta2's
    // "continuing with modem readiness checks").
    if !crate::hardware::cellular::backends::is_native_selector(&device.modem_id) {
        tracing::info!("Waiting for initial QMI UIM provisioning to settle");
        let readiness = readiness::wait_for_qmi_ready().await;
        match readiness {
            readiness::ReadinessOutcome::Ready => tracing::info!("{}", readiness.log_message()),
            readiness::ReadinessOutcome::TimedOut => tracing::warn!("{}", readiness.log_message()),
        }
    }

    runtime
        .update(|state| state.stage = CellularImsStage::Identity)
        .await;
    let expected_mm_sim = runtime.expected_mm_sim();
    let mut device_identity = load_device_identity(
        &device,
        runtime,
        profile_store,
        profile_candidate,
        sim_override,
        expected_mm_sim.as_ref(),
    )
    .await?;
    #[cfg(target_os = "linux")]
    if diagnostic_profile.is_some_and(|probe| probe.require_initial_security()) {
        let profile = required_security_probe_profile(device_identity.profile)?;
        // CLI probe is one bounded process. Never publish this temporary policy
        // into the shared derived-profile cache or persisted carrier config.
        device_identity.profile = Box::leak(Box::new(profile));
        device_identity.diagnostic_required_security = true;
    }
    let endpoint_retries = live.retry_scope.lock().await.for_card(&device_identity.auth_binding);
    let retry_now = Instant::now();
    let retry_admission = endpoint_retries.lock().await.restart_admission(retry_now);
    observe_retry_diagnostics(runtime, retry_admission).await;
    if let Some(error) = live_retry::admission_error(retry_admission, retry_now) {
        return Err(error);
    }
    PcscfTransport::from_profile(device_identity.profile.ims.transport)?;
    // Catalog `ip_stack` remains metadata, not permission to narrow or reorder
    // the production dual-stack -> IPv6 -> IPv4 fallback sequence.
    let ims_apn = device_identity
        .effective_ims
        .ims_apn
        .as_ref()
        .map(|field| field.value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| CellularImsError::new(code::CARRIER_IMS_APN_MISSING))?;
    ensure_generation(runtime, generation)?;
    validate_bearer_profile_requirements(ims_bearer_transport, &device_identity.effective_ims)?;

    runtime
        .update(|state| state.stage = CellularImsStage::ImsContext)
        .await;

    // UE-only mode always establishes IMS through a SimAdmin-owned bearer that
    // can move into the line namespace. There is no ModemManager/host bearer
    // fallback.
    ensure_generation(runtime, generation)?;
    device = resolve_device_binding(&device, runtime, generation).await?;

    runtime
        .update(|state| state.stage = CellularImsStage::Bearer)
        .await;
    let mut ims_profile_lease: Option<ImsProfileLease> = None;
    #[cfg(target_os = "linux")]
    let (runtime_profile_transport, _ordinary_profile_guard) = {
        let supported = diagnostic_profile.is_none()
            && !crate::hardware::cellular::backends::is_native_selector(&device.modem_id)
            && ims_bearer_transport
                .is_some_and(|transport| transport.supports_owned_mm_profile_preparation());
        let eligible = supported
            && runtime_profile_preparation_allowed(device_identity.profile, data_slot_mode);
        let prepared = if eligible {
            // A previous cancelled/dead generation may have retained a proven
            // runtime lease. Recover it before creating any new profile; this
            // hook never resets global bearer shutdown or recovery budgets.
            crate::hardware::devices::qcm410::mm_ims_profile_lease::runtime::recover(
                &device.qmi_device,
            )
            .await
            .map_err(|error| CellularImsError::with_detail(code::BEARER_SESSION_LOST, error))?;
            ensure_generation(runtime, generation)?;
            let expected = expected_mm_sim
                .as_ref()
                .ok_or_else(|| CellularImsError::new(code::BEARER_SESSION_LOST))?;
            let task = runtime.clone();
            crate::hardware::devices::qcm410::mm_ims_profile_lease::runtime::prepare(
                &device.qmi_device,
                &device.modem_id,
                ims_apn,
                (&expected.0, expected.1),
                &device.line_id,
                generation,
                Arc::new(move || task.task_is_current() && task.generation() == generation),
            )
            .await
            .map_err(|error| CellularImsError::with_detail(code::BEARER_SESSION_LOST, error))?
        } else {
            None
        };
        let ordinary_guard = if supported && prepared.is_none() {
            // Hold the same device flock throughout legacy selection/setup,
            // not only while observing that the profile ledger is empty.
            Some(
                crate::hardware::devices::qcm410::mm_ims_profile_lease::ordinary_profile_guard(
                    &device.qmi_device,
                )
                .map_err(|error| CellularImsError::with_detail(code::BEARER_SESSION_LOST, error))?,
            )
        } else {
            None
        };
        (prepared, ordinary_guard)
    };
    #[cfg(target_os = "linux")]
    let profile_prepared_by_runtime = runtime_profile_transport.is_some();
    #[cfg(not(target_os = "linux"))]
    let profile_prepared_by_runtime = false;
    #[cfg(target_os = "linux")]
    let ims_bearer_transport: Option<
        &dyn crate::hardware::devices::transport::ImsBearerTransport,
    > = runtime_profile_transport
        .as_ref()
        .map(|transport| transport as &dyn crate::hardware::devices::transport::ImsBearerTransport)
        .or(ims_bearer_transport);
    #[cfg(target_os = "linux")]
    let diagnostic_context = if let Some(probe) = diagnostic_profile {
        if !crate::connectivity::modems::ims::vowifi::profiles::is_standard_derived_profile(
            device_identity.profile,
        ) || ims_apn != probe.apn()
            || !probe.accepts_endpoint(&device.modem_id, &device.qmi_device)
        {
            return Err(CellularImsError::new("mm_ims_profile_probe_not_derived"));
        }
        probe
            .verify()
            .await
            .map_err(|error| CellularImsError::with_detail(code::BEARER_SESSION_LOST, error))?;
        Some(super::pcscf::ImsProfileContext {
            cid: probe.cid(),
            created: false,
        })
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let diagnostic_context: Option<super::pcscf::ImsProfileContext> = None;
    let ims_profile = if profile_prepared_by_runtime {
        // The runtime adapter selects a new exact-family ID at each existing
        // bearer attempt, arms reporting on its retained owner, and owns its
        // lifetime. Do not reuse an APN match or write a placeholder CID here.
        None
    } else if let Some(context) = diagnostic_context {
        Some(context)
    } else {
        match prepare_ims_profile_context(&device.modem_id, &plan, ims_apn).await {
            Ok(profile) => {
                tracing::info!(
                    cid = profile.cid,
                    created = profile.created,
                    "Prepared native IMS profile without AT activation"
                );
                runtime
                    .update(|state| state.at_cid = Some(profile.cid))
                    .await;
                Some(profile)
            }
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "Unable to select an IMS 3GPP profile; continuing with APN-only bearer setup"
                );
                None
            }
        }
    };
    ensure_generation(runtime, generation)?;
    let mut request = BearerRequest::for_apn(ims_apn, allow_roaming);
    request.requirements = device_identity.effective_ims.bearer.clone();
    request.profile_id = ims_profile.map(|profile| u32::from(profile.cid));

    // WDS must be the only activation owner. Arm P-CSCF reporting on the
    // inactive profile, then read the resulting PCO through CGCONTRDP after the
    // WDS session is established.
    #[cfg(target_os = "linux")]
    let reporting_prepared_by_probe = diagnostic_profile.is_some() || profile_prepared_by_runtime;
    #[cfg(not(target_os = "linux"))]
    let reporting_prepared_by_probe = false;
    let pcscf_reporting_cid = if reporting_prepared_by_probe {
        // probe_with already armed and verified reporting on its retained MM
        // owner before entering this core. Never write via a reusable selector.
        ims_profile.map(|profile| profile.cid)
    } else if let Some(profile) = ims_profile {
        match set_pcscf_reporting(&device.modem_id, profile.cid, true).await {
            Ok(()) => {
                tracing::info!(cid = profile.cid, "Enabled IMS P-CSCF reporting");
                Some(profile.cid)
            }
            Err(error) => {
                tracing::warn!(cid = profile.cid, error = %error, "IMS P-CSCF reporting command failed; bearer PCO and DNS discovery remain available");
                None
            }
        }
    } else {
        None
    };

    runtime
        .record_attempt(
            CellularImsStage::Bearer,
            None,
            "started",
            None,
            Some(format!("native_qmi:{}", device.qmi_device)),
        )
        .await;
    let ims_bearer_transport = ims_bearer_transport.ok_or_else(|| {
        CellularImsError::with_detail(
            code::RUNTIME_IMS_ENDPOINT_UNAVAILABLE,
            "native_ims_transport_unsupported_for_device",
        )
    })?;
    let mut requested_family = None;
    let established = native_bearer::establish_native_ims_bearer_observed(
        ims_bearer_transport,
        &device.qmi_device,
        &device.modem_id,
        &request,
        &plan,
        expected_mm_sim.as_ref(),
        |family| requested_family = Some(family),
    ).await;
    runtime.observe_diagnostics(|diagnostics| {
        diagnostics.facts.requested_family = requested_family.map(reg_diag::IpFamily::parse).unwrap_or_default();
    }).await;
    let mut native_bearer = match established {
        Ok(established) => {
            runtime
                .record_attempt(
                    CellularImsStage::Bearer,
                    Some(established.connection.ip_type.as_str()),
                    "succeeded",
                    None,
                    Some(format!(
                        "native_qmi:{}:netdev={}:{}",
                        device.qmi_device, established.interface, established.netdev_method
                    )),
                )
                .await;
            Some(established)
        }
        Err(error) => {
            runtime
                .record_attempt(
                    CellularImsStage::Bearer,
                    None,
                    "failed",
                    Some(&error),
                    Some("native_qmi".to_string()),
                )
                .await;
            if crate::hardware::cellular::backends::is_native_selector(&device.modem_id)
                && ensure_generation(runtime, generation).is_ok()
                && error.code() != code::BEARER_SESSION_LOST
            {
                disable_pcscf_reporting(&device.modem_id, pcscf_reporting_cid).await;
                cleanup_ims_profile_lease(ims_profile_lease.take()).await;
            }
            return Err(error);
        }
    };
    let verified = async {
        ensure_generation(runtime, generation)?;
        if let Some((iccid, slot)) = expected_mm_sim.as_ref() {
            native_bearer
                .as_mut()
                .expect("native bearer was established")
                .verify_mm_sim_binding(iccid, *slot)
                .await?;
        }
        ensure_generation(runtime, generation)
    }
    .await;
    if let Err(error) = verified {
        cleanup_unverified_native_bearer(&mut native_bearer).await;
        return Err(error);
    }
    let mut bearer = native_bearer
        .as_ref()
        .expect("native bearer was established")
        .connection
        .clone();
    let native_bearer_endpoint = native_bearer
        .as_ref()
        .expect("native bearer was established")
        .provider_endpoint
        .clone();
    let native_bearer_session = native_bearer
        .as_ref()
        .expect("native bearer was established")
        .provider_session
        .clone();
    let worker = match ready_worker(&device.line_id).await {
        Some(worker) => worker,
        None => {
            let error = CellularImsError::with_detail(
                code::RUNTIME_UE_WORKER_UNAVAILABLE,
                format!("line={}", device.line_id),
            );
            cleanup_pending_native_bearer(
                &mut native_bearer,
                &device.modem_id,
                pcscf_reporting_cid,
                &mut ims_profile_lease,
            )
            .await;
            return Err(error);
        }
    };
    let bearer_interface = native_bearer
        .as_ref()
        .expect("native bearer was established")
        .interface
        .clone();
    if let Err(error) = ensure_bearer_interface_ready(&bearer_interface).await {
        cleanup_pending_native_bearer(
            &mut native_bearer,
            &device.modem_id,
            pcscf_reporting_cid,
            &mut ims_profile_lease,
        )
        .await;
        return Err(error);
    }
    if let Err(error) = native_bearer
        .as_mut()
        .expect("native bearer was established")
        .move_into_worker(worker.clone())
        .await
    {
        cleanup_pending_native_bearer(
            &mut native_bearer,
            &device.modem_id,
            pcscf_reporting_cid,
            &mut ims_profile_lease,
        )
        .await;
        return Err(error);
    }
    // Reuse the binding captured by the native bearer while it was moved into
    // the namespace. Binding the long-lived handle here would race a worker
    // respawn and could bless a replacement process that never received the
    // interface, routes or sockets.
    let network_worker_binding = match native_bearer
        .as_ref()
        .and_then(NativeImsBearer::worker_binding)
        .cloned()
    {
        Some(binding) => binding,
        None => {
            let error = CellularImsError::new(code::RUNTIME_UE_WORKER_GENERATION_CHANGED);
            cleanup_pending_native_bearer(
                &mut native_bearer,
                &device.modem_id,
                pcscf_reporting_cid,
                &mut ims_profile_lease,
            )
            .await;
            return Err(error);
        }
    };
    if !network_worker_binding.is_current() {
        let error = CellularImsError::new(code::RUNTIME_UE_WORKER_GENERATION_CHANGED);
        cleanup_pending_native_bearer(
            &mut native_bearer,
            &device.modem_id,
            pcscf_reporting_cid,
            &mut ims_profile_lease,
        )
        .await;
        return Err(error);
    }
    let network_worker = worker;
    let mut pco_domains = Vec::new();
    if !bearer.settings.pcscf.is_empty() {
        tracing::info!(
            pcscf_count = bearer.settings.pcscf.len(),
            "Native VoLTE using P-CSCF candidates delivered by the active IMS profile"
        );
    }
    // WDS PCO, the active context, and IMS DNS remain ordered fallbacks when
    // the profile prefetch did not yield an address.
    if bearer.settings.pcscf.is_empty() {
        tracing::info!("VoLTE bearer settings contain no P-CSCF; querying retained-provider or exact-address AT observation");
        runtime
            .record_attempt(
                CellularImsStage::Pcscf,
                None,
                "started",
                None,
                Some("retained_provider_or_exact_at_fallback".to_string()),
            )
            .await;
        let bearer_local_addresses = [bearer.settings.ipv4_address, bearer.settings.ipv6_address]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        let discovery = native_bearer
            .as_mut()
            .expect("native bearer was established")
            .discover_pcscf(|| async {
                discover_pcscf_via_active_at_context(
                    &device.modem_id,
                    ims_apn,
                    &bearer_local_addresses,
                )
                .await
                .map(|discovery| ImsPcscfDiscovery {
                    candidates: discovery.candidates,
                    domains: Vec::new(),
                    ipv6_complete: true,
                    context_id: Some(discovery.cid),
                    source: "at_cgcontrdp_exact_address",
                })
            })
            .await;
        let binding = ensure_generation(runtime, generation).and_then(|_| {
            if !network_worker_binding.is_current() {
                return Err(CellularImsError::new(
                    code::RUNTIME_UE_WORKER_GENERATION_CHANGED,
                ));
            }
            native_bearer
                .as_mut()
                .expect("native bearer was established")
                .check_liveness()
        });
        if let Err(error) = binding {
            cleanup_unverified_native_bearer(&mut native_bearer).await;
            return Err(error);
        }
        match discovery {
            Ok(discovery) => {
                runtime
                    .record_attempt(
                        CellularImsStage::Pcscf,
                        None,
                        "succeeded",
                        None,
                        Some(format!(
                            "{}:cid={:?}",
                            discovery.source, discovery.context_id
                        )),
                    )
                    .await;
                tracing::info!(
                    source = discovery.source,
                    cid = ?discovery.context_id,
                    pcscf_count = discovery.candidates.len(),
                    "Associated P-CSCF candidates with the retained IMS bearer"
                );
                runtime
                    .update(|state| state.at_cid = discovery.context_id)
                    .await;
                pco_domains = discovery.domains;
                for candidate in discovery.candidates {
                    if !bearer.settings.pcscf.contains(&candidate) {
                        bearer.settings.pcscf.push(candidate);
                    }
                }
            }
            Err(error) if !pcscf_observation_allows_fallback(&error) => {
                cleanup_unverified_native_bearer(&mut native_bearer).await;
                return Err(error);
            }
            Err(error) => {
                runtime
                    .record_attempt(
                        CellularImsStage::Pcscf,
                        None,
                        "failed",
                        Some(&error),
                        Some("retained_provider_or_exact_at_fallback".to_string()),
                    )
                    .await;
                tracing::warn!(
                    error = %error,
                    "VoLTE P-CSCF observation failed; explicit configuration and bearer DNS remain available"
                );
            }
        }
    }
    let mut tls_required = device_identity.profile.ims.transport.eq_ignore_ascii_case("tls");
    runtime.observe_diagnostics(|diagnostics| {
        diagnostics.facts.granted_family = reg_diag::IpFamily::granted(
            bearer.settings.ipv4_address.is_some(), bearer.settings.ipv6_address.is_some());
    }).await;
    let result = async {
        runtime
            .update(|state| {
                state.stage = CellularImsStage::IpConfig;
                state.native_bearer_endpoint = Some(native_bearer_endpoint.clone());
                state.native_bearer_session = Some(native_bearer_session.clone());
                state.bearer_interface = Some(bearer.interface.clone());
                state.bearer_ip_type = Some(bearer.ip_type.clone());
                state.bearer_path = Some(bearer.path.clone());
            })
            .await;
        let configured = configure_bearer_network_in_worker(&bearer, &network_worker_binding).await;
        if let Err(error) = configured {
            runtime
                .record_attempt(
                    CellularImsStage::IpConfig,
                    None,
                    "failed",
                    Some(&error),
                    Some(bearer.interface.clone()),
                )
                .await;
            return Err(error);
        }
        runtime
            .record_attempt(
                CellularImsStage::IpConfig,
                None,
                "succeeded",
                None,
                Some(bearer.interface.clone()),
            )
            .await;
        ensure_generation(runtime, generation)?;
        let dhcp_discovery = if request.requirements.pcscf_via_dhcp
            == crate::hardware::devices::ims_bearer_policy::DhcpPcscfPolicy::InformationRequest {
            verify_mm_task_bearer(runtime, native_bearer.as_mut()).await?;
            let locals = bearer.settings.ordered_local_addrs(&plan);
            let discovery = super::dhcp_pcscf::discover(&network_worker_binding,
                &bearer.interface, &locals).await?;
            ensure_generation(runtime, generation)?;
            ensure_worker_binding_current(&network_worker_binding)?;
            verify_mm_task_bearer(runtime, native_bearer.as_mut()).await?;
            Some(discovery)
        } else { None };
        let local_addrs = bearer.settings.ordered_local_addrs(&plan);
        if local_addrs.is_empty() {
            // The bearer connected but carries no address in a family the
            // configured preference admits (e.g. an ipv4-only preference on an
            // IPv6-only bearer). This is a family-support mismatch, not a
            // generic missing-settings error.
            let has_any_addr =
                bearer.settings.ipv4_address.is_some() || bearer.settings.ipv6_address.is_some();
            let code = if has_any_addr {
                code::RUNTIME_IMS_FAMILY_UNSUPPORTED
            } else {
                code::IP_SETTINGS_MISSING
            };
            return Err(CellularImsError::new(code));
        }
        let mut last_error = None;
        let stream_connect_deadline = tokio::time::Instant::now() + CELLULAR_IMS_STREAM_CONNECT_BUDGET;
        for (index, local_addr) in local_addrs.iter().copied().enumerate() {
            ensure_generation(runtime, generation)?;
            let family = ip_family_name(local_addr);
            runtime
                .update(|state| state.current_ip_family = Some(family.to_string()))
                .await;
            let worker = network_worker_binding.worker().clone();
            let configured_pcscf = device_identity
                .effective_ims
                .pcscf
                .as_ref()
                .map(|field| field.value.as_str());
            runtime.observe_diagnostics(|diagnostics| diagnostics.start_discovery()).await;
            let pcscf_endpoints = match discover_pcscf_endpoints_with_discovery_in_worker(
                &bearer.settings,
                &device_identity.ims.home_domain,
                configured_pcscf,
                &device_identity.isim_pcscf,
                &pco_domains,
                dhcp_discovery.as_ref(),
                local_addr,
                &bearer.interface,
                &worker,
                if tls_required { PcscfTransport::Tls } else { PcscfTransport::from_profile(device_identity.profile.ims.transport)? },
            )
            .await
            .map_err(|error| {
                if error.code() == code::TLS_ENDPOINT_FAILED { tls_required = true; }
                error
            })
            {
                Ok(candidates) => candidates,
                Err(error)
                    if index + 1 < local_addrs.len()
                        && FailureClass::from_error(&error).is_retryable_family() =>
                {
                    runtime
                        .record_attempt(
                            CellularImsStage::Pcscf,
                            Some(family),
                            "failed",
                            Some(&error),
                            Some("trying_next_family".to_string()),
                        )
                        .await;
                    last_error = Some(error);
                    continue;
                }
                Err(error) => {
                    runtime
                        .record_attempt(
                            CellularImsStage::Pcscf,
                            Some(family),
                            "failed",
                            Some(&error),
                            None,
                        )
                        .await;
                    return Err(error);
                }
            };
            for endpoint in &pcscf_endpoints {
                tracing::debug!(source = ?endpoint.source, transport = ?endpoint.transport,
                    port = endpoint.socket.port(), ttl = ?endpoint.ttl,
                    "Selected P-CSCF endpoint provenance");
            }
            let pcscf_candidates: Vec<SocketAddr> = pcscf_endpoints.iter().map(|endpoint| endpoint.socket).collect();
            // Route the whole accepted bearer list and the selected discovery
            // result before the first SIP candidate. This does not merge or
            // reorder discovery sources, profiles, or address-family fallbacks.
            verify_mm_task_bearer(runtime, native_bearer.as_mut()).await?;
            ensure_generation(runtime, generation)?;
            let prepared_routes = route_pcscf_candidates_in_worker(
                &bearer,
                &pcscf_candidates,
                &network_worker_binding,
            )
            .await?;
            ensure_generation(runtime, generation)?;
            ensure_worker_binding_current(&network_worker_binding)?;
            tracing::info!(
                family,
                pcscf_count = pcscf_candidates.len(),
                "VoLTE will try every discovered P-CSCF candidate"
            );
            for (pcscf_index, endpoint) in pcscf_endpoints.iter().enumerate() {
                if tls_required && endpoint.transport != PcscfTransport::Tls { continue; }
                tls_required |= endpoint.transport == PcscfTransport::Tls;
                let pcscf = endpoint.socket;
                let endpoint_source = diagnostic_pcscf_source(endpoint.source, &device_identity.effective_ims);
                runtime.observe_diagnostics(|diagnostics| {
                    diagnostics.endpoint(endpoint_source, endpoint.transport.sip_transport(), pcscf, pcscf_index + 1, pcscf_endpoints.len());
                }).await;
                let has_next_pcscf = pcscf_endpoints[pcscf_index + 1..].iter()
                    .any(|next| !tls_required || next.transport == PcscfTransport::Tls);
                runtime
                    .record_attempt(
                        CellularImsStage::Pcscf,
                        Some(family),
                        "started",
                        None,
                        Some(format!(
                            "pcscf_candidate={}/{}:{pcscf}",
                            pcscf_index + 1,
                            pcscf_candidates.len()
                        )),
                    )
                    .await;
                // Failed route outcomes skip connect_family, so validate the
                // same ownership/liveness gates before consuming either result.
                verify_mm_task_bearer(runtime, native_bearer.as_mut()).await?;
                ensure_generation(runtime, generation)?;
                ensure_worker_binding_current(&network_worker_binding)?;
                if let Some(native) = native_bearer.as_mut() {
                    native.check_liveness()?;
                }
                let attempt = match prepared_routes.require(pcscf.ip()) {
                    Ok(()) => {
                        connect_family(
                            runtime,
                            &bearer,
                            &device_identity,
                            local_addr,
                            endpoint,
                            stream_connect_deadline,
                            has_next_pcscf,
                            &endpoint_retries,
                            &device,
                            live.operator.video_enabled(),
                            access_network_runtime,
                            &network_worker_binding,
                            native_bearer.as_mut(),
                            None,
                        )
                        .await
                    }
                    Err(error) => Err(error),
                };
                if let Err(error) = &attempt {
                    if let Some(metadata) = error.register_failure() {
                        endpoint_retries.lock().await.observe_failure(pcscf, metadata, Instant::now());
                    }
                }
                if device_identity.diagnostic_required_security {
                    // This diagnostic observes only the first P-CSCF/shape;
                    // a rejection must not silently switch test parameters.
                    return attempt;
                }
                match attempt {
                    Ok(session) => {
                        runtime
                            .record_attempt(
                                CellularImsStage::Registered,
                                Some(family),
                                "succeeded",
                                None,
                                Some(format!(
                                    "pcscf_candidate={}/{}:{pcscf}",
                                    pcscf_index + 1,
                                    pcscf_candidates.len()
                                )),
                            )
                            .await;
                        return Ok(session);
                    }
                    Err(error) if FailureClass::from_error(&error).is_retryable_family() => {
                        let has_next_family = index + 1 < local_addrs.len();
                        let detail = if has_next_pcscf {
                            Some("trying_next_pcscf".to_string())
                        } else if has_next_family {
                            Some("trying_next_family".to_string())
                        } else {
                            None
                        };
                        runtime
                            .record_attempt(
                                CellularImsStage::Pcscf,
                                Some(family),
                                "failed",
                                Some(&error),
                                detail,
                            )
                            .await;
                        if has_next_pcscf {
                            last_error = Some(error);
                            continue;
                        }
                        if has_next_family {
                            last_error = Some(error);
                            break;
                        }
                        return Err(error);
                    }
                    Err(error) => {
                        runtime
                            .record_attempt(
                                CellularImsStage::Pcscf,
                                Some(family),
                                "failed",
                                Some(&error),
                                None,
                            )
                            .await;
                        return Err(error);
                    }
                }
            }
        }
        Err(last_error.unwrap_or_else(|| CellularImsError::new(code::RUNTIME_ALL_PCSCF_FAILED)))
    }
    .await;
    let result = result.map_err(|error| if tls_required { preserve_tls_requirement(error) } else { error });
    let result = match result {
        Ok(session) => {
            endpoint_retries.lock().await.registered();
            runtime.observe_diagnostics(|diagnostics| diagnostics.wait_ready()).await;
            Ok(session)
        }
        Err(error) => {
            let now = Instant::now();
            let admission = endpoint_retries.lock().await.pause_restart(now);
            observe_retry_diagnostics(runtime, admission).await;
            runtime.observe_diagnostics(|diagnostics|
                super::runtime::observe_diagnostic_failure(diagnostics, &error, reg_diag::FailureScope::Endpoint)).await;
            Err(match admission {
                super::register_retry::RetryAdmission::Deferred { not_before } => error.with_retry_not_before(not_before),
                super::register_retry::RetryAdmission::Stopped(_) => {
                    let stopped = CellularImsError::with_detail(code::REGISTER_RETRY_STOPPED, error.to_string());
                    match error.register_failure() { Some(metadata) => stopped.with_register_failure(*metadata), None => stopped }
                }
                super::register_retry::RetryAdmission::Allowed => error,
            })
        }
    };
    if let Err(error) = &result {
        if should_retain_failed_bearer(error) {
            tracing::warn!(
                error = %error,
                bearer_path = %bearer.path,
                retention_secs = FAILED_BEARER_MIN_RETENTION.as_secs(),
                "Retaining failed IMS bearer to avoid an immediate firmware disconnect race"
            );
            *live.failed_bearer.lock().await = Some(RetainedFailedBearer {
                bearer: bearer.clone(),
                native_bearer: native_bearer.take(),
                network_worker: network_worker.clone(),
                worker_binding: network_worker_binding.clone(),
                modem_id: device.modem_id.clone(),
                pcscf_reporting_cid,
                ims_profile_lease: ims_profile_lease.take(),
                retained_at: tokio::time::Instant::now(),
            });
            return Err(error.clone());
        }
        if !crate::hardware::cellular::backends::is_native_selector(&device.modem_id) {
            cleanup_pending_native_bearer(
                &mut native_bearer,
                &device.modem_id,
                pcscf_reporting_cid,
                &mut ims_profile_lease,
            )
            .await;
            return Err(error.clone());
        }
        if let Some(established) = native_bearer.take() {
            // Native release owns worker network cleanup, interface restore
            // and WDS teardown. Avoid performing the same worker cleanup
            // twice here.
            native_bearer::release_native_ims_bearer(established).await;
        } else if network_worker_binding.is_current() {
            super::bearer::teardown_bearer_network_in_worker(&bearer, &network_worker_binding)
                .await;
        } else {
            tracing::warn!(
                interface = %bearer.interface,
                "Skipping failed VoLTE bearer cleanup bound to a stale UE worker generation"
            );
        }
        disable_pcscf_reporting(&device.modem_id, pcscf_reporting_cid).await;
        cleanup_ims_profile_lease(ims_profile_lease.take()).await;
    }
    result.map(|mut session| {
        // Hand the session ownership of the native bearer so `cleanup_live_session`
        // can stop the WDS session and release its client id. Without this the PDP
        // context would outlive the SIP session.
        session.native_bearer = native_bearer;
        session.data_slot_mode = data_slot_mode;
        session.pcscf_reporting_cid = pcscf_reporting_cid;
        session.ims_profile_lease = ims_profile_lease;
        session
    })
}

/// Once a TLS endpoint is selected, an outer profile change must not turn its
/// connection/DNS/SIP failure into a plaintext retry. Keep the actual REGISTER
/// metadata, and preserve critical owner/baseband error codes unchanged.
fn preserve_tls_requirement(error: CellularImsError) -> CellularImsError {
    if error.code().starts_with("cellular_ims_tls_")
        || matches!(error.code(), code::RUNTIME_NOT_RUNNING | code::RUNTIME_UE_WORKER_GENERATION_CHANGED | code::BEARER_SESSION_LOST)
        || FailureClass::from_error(&error).is_unsafe_to_retry()
    { return error; }
    let wrapped = CellularImsError::with_detail(code::TLS_ENDPOINT_FAILED, error.code());
    match error.register_failure() {
        Some(metadata) => wrapped.with_register_failure(*metadata),
        None => wrapped,
    }
}

async fn verify_mm_task_bearer(
    runtime: &CellularImsRuntime,
    bearer: Option<&mut NativeImsBearer>,
) -> Result<(), CellularImsError> {
    if !runtime.task_is_current() {
        return Err(CellularImsError::new(code::RUNTIME_NOT_RUNNING));
    }
    if let Some((iccid, slot)) = runtime.expected_mm_sim() {
        let bearer = bearer.ok_or_else(|| CellularImsError::new(code::BEARER_SESSION_LOST))?;
        bearer.verify_mm_sim_binding(&iccid, slot).await?;
    }
    if !runtime.task_is_current() {
        return Err(CellularImsError::new(code::RUNTIME_NOT_RUNNING));
    }
    Ok(())
}

async fn connect_family(
    runtime: &CellularImsRuntime,
    bearer: &BearerConnection,
    device_identity: &DeviceIdentity,
    local_addr: IpAddr,
    endpoint: &PcscfEndpoint,
    stream_connect_deadline: tokio::time::Instant,
    has_alternate_pcscf: bool,
    endpoint_retries: &live_retry::SharedEndpointRetries,
    device: &CellularImsDeviceBinding,
    video_capability_enabled: bool,
    access_network_runtime: &ImsAccessNetworkRuntime,
    worker_binding: &UeWorkerBinding,
    mut native_bearer: Option<&mut NativeImsBearer>,
    retained: Option<&pcscf_refresh::RetainedSetup>,
) -> Result<CellularImsLiveSession, CellularImsError> {
    let pcscf = endpoint.socket;
    let inherited_protection = retained.is_some_and(|setup| setup.require_protection);
    if endpoint.transport == PcscfTransport::Tls && device_identity.profile.ims.register.sec_agree_mode == "required" {
        // Authored required IMS-IPsec is not waived by TLS. Auto/supported
        // profiles may register over authenticated TLS when no IPsec selection
        // is made; an actual IPsec challenge still fails explicitly below.
        return Err(CellularImsError::new(code::TLS_IPSEC_UNSUPPORTED));
    }
    if let Some(native) = native_bearer.as_deref_mut() {
        native.check_liveness()?;
    }
    runtime
        .update(|state| state.stage = CellularImsStage::Pcscf)
        .await;
    ensure_worker_binding_current(worker_binding)?;
    let worker = worker_binding.worker().clone();
    bearer
        .settings
        .ensure_family_match(local_addr, pcscf.ip())?;
    ensure_worker_binding_current(worker_binding)?;
    // Keep an idempotent just-in-time guard as well as the all-candidate
    // preparation barrier: earlier REGISTER attempts may take minutes.
    route_pcscf_in_worker(bearer, pcscf.ip(), worker_binding).await?;
    ensure_worker_binding_current(worker_binding)?;
    // Worker host routes are scoped to this namespace and select the captured
    // bearer source/interface (no host policy-rule indirection). A re-addressed
    // bearer must fail here, not reuse an old source for the next REGISTER.
    let worker_status = worker.refresh_net_status().await.map_err(|error| {
        CellularImsError::with_detail(code::RUNTIME_UE_WORKER_UNAVAILABLE, error.to_string())
    })?;
    ensure_worker_binding_current(worker_binding)?;
    if !worker_status
        .addresses
        .iter()
        .any(|address| address == &local_addr.to_string())
    {
        return Err(CellularImsError::with_detail(
            code::BEARER_ADDRESS_CHANGED,
            format!(
                "interface={} policy_source={local_addr} pcscf={pcscf}",
                bearer.interface
            ),
        ));
    }
    runtime
        .update(|state| {
            state.stage = CellularImsStage::RegisterInitial;
            state.pcscf = Some(pcscf.to_string());
        })
        .await;

    let route = ImsRoute {
        local_addr: SocketAddr::new(local_addr, if retained.is_some() { 0 } else { CELLULAR_IMS_SIP_PORT }),
        pcscf_addr: pcscf,
        transport: endpoint.transport.sip_transport(),
    };
    let profile = device_identity.profile;
    let network_worker = worker.clone();
    let media_operator_creator = if let Some(setup) = retained {
        setup.media_operator_creator.clone()
    } else {
        let media_worker = trunk_worker_for_bearer(&device.line_id, &bearer.interface)
            .await.ok_or_else(|| CellularImsError::new(code::RUNTIME_UE_WORKER_UNAVAILABLE))?;
        Arc::new(CellularImsWorkerOperatorSocketCreator { worker: media_worker }) as Arc<dyn OperatorSocketCreator>
    };
    let sip_instance = sip_instance_for_profile(
        profile,
        &device_identity.ims,
        device_identity.effective_device_identity.imei.as_deref(),
    );
    let sip_instance = if let Some(setup) = retained { setup.sip_instance.clone() } else {
        crate::connectivity::core::ims_registration_coordinator::for_line(&device.line_id)
            .registration_instance(&sip_instance)
    };
    let access_network = (profile.ims.register.include_pani_initial
        || profile.ims.register.include_pani_authenticated
        || profile.ims.register.enable_cellular_network_info)
        .then(|| access_network_runtime.context(profile.ims.register.access_network_info))
        .flatten();
    let access_network = retained.map(|setup| setup.access_network.clone()).unwrap_or(access_network);
    let requires_dynamic_pani = profile.ims.register.pani_identity_policy
        == AccessIdentityPolicy::RequiredDynamic
        && (profile.ims.register.include_pani_initial
            || profile.ims.register.include_pani_authenticated);
    let requires_dynamic_cni = profile.ims.register.enable_cellular_network_info
        && profile.ims.register.cni_identity_policy == AccessIdentityPolicy::RequiredDynamic;
    if access_network.is_none() && (requires_dynamic_pani || requires_dynamic_cni) {
        return Err(CellularImsError::new(if requires_dynamic_pani {
            code::PANI_REQUIRED_DYNAMIC_UNAVAILABLE
        } else {
            code::CNI_REQUIRED_DYNAMIC_UNAVAILABLE
        }));
    }
    let pani_resolution = resolve_access_identity(
        profile.ims.register.pani_identity_policy,
        Some(profile.ims.register.access_network_info),
        access_network.as_ref(),
    );
    let cni_resolution = resolve_access_identity(
        profile.ims.register.cni_identity_policy,
        profile.ims.register.cellular_network_info,
        access_network.as_ref(),
    );
    tracing::debug!(
        line_id = %device.line_id,
        access_network_present = access_network.is_some(),
        pani_identity_source = pani_resolution.source.as_str(),
        cni_identity_source = cni_resolution.source.as_str(),
        "Captured serving-cell context for the VoLTE REGISTER lifecycle"
    );
    let mut variants = register_variants(profile);
    if device_identity.diagnostic_required_security {
        variants.truncate(1);
    }
    let mut fallback_state = register_fallback::RegisterFallbackState::new(variants[0]);
    let mut candidate_history = register_fallback::RegisterCandidateHistory::default();
    let mut register_variants = variants.into_iter().peekable();
    let mut last_error = None;
    let mut pending_variant = None;
    let mut candidate_attempts = 0usize;
    let mut consecutive_silent_failures = 0usize;
    let mut lease_budget = crate::connectivity::core::register::RegisterNegotiationBudget::default();
    while pending_variant.is_some() || register_variants.peek().is_some() {
        let now = Instant::now();
        if let Some(error) = live_retry::admission_error(endpoint_retries.lock().await.check(pcscf, now), now) {
            return Err(error);
        }
        if let Some(native) = native_bearer.as_deref_mut() {
            native.check_liveness()?;
        }
        if candidate_attempts >= CELLULAR_IMS_REGISTER_CANDIDATE_LIMIT {
            tracing::warn!(
                line_id = %device.line_id,
                candidate_attempts,
                "VoLTE REGISTER interoperability candidate budget exhausted"
            );
            break;
        }
        let mut variant = match pending_variant.take() {
            Some(variant) => variant,
            None => fallback_state.apply(
                register_variants
                    .next()
                    .expect("REGISTER variant iterator was checked before use"),
            ),
        };
        variant.policy.include_video_feature = video_capability_enabled;
        if !candidate_history.record(variant, inherited_protection || fallback_state.requires_protection(profile)) {
            continue;
        }
        candidate_attempts = candidate_attempts.saturating_add(1);
        tracing::info!(
            line_id = %device.line_id,
            candidate_attempt = candidate_attempts,
            register_variant = variant.label,
            "Trying bounded VoLTE REGISTER interoperability candidate"
        );
        let bind = CellularImsSipChannel::bind_endpoint_in_worker(route, &worker,
            Some(&bearer.interface), None, endpoint.tls_authority.as_deref());
        let mut channel = if endpoint.transport == PcscfTransport::Udp {
            bind.await.map_err(map_channel_error)?
        } else {
            if tokio::time::Instant::now() >= stream_connect_deadline {
                return Err(CellularImsError::new(code::CHANNEL_STREAM_BUDGET_EXHAUSTED));
            }
            tokio::time::timeout_at(stream_connect_deadline, bind).await
                .map_err(|_| CellularImsError::new(code::CHANNEL_STREAM_BUDGET_EXHAUSTED))?
                .map_err(map_channel_error)?
        };
        ensure_worker_binding_current(worker_binding)?;
        let tls_algorithms = channel.tls_algorithms();
        let diagnostic_route = channel.route();
        runtime.observe_diagnostics(|diagnostics| {
            diagnostics.signaling_route(diagnostic_route);
            diagnostics.established_tls(tls_algorithms);
        }).await;
        let socket_worker = worker.clone();
        let receive_port = channel
            .reserve_security_receive_port_in_worker(&socket_worker)
            .await
            .map_err(map_channel_error)?;
        let send_port = channel
            .reserve_security_send_port_in_worker(&socket_worker, receive_port)
            .await
            .map_err(map_channel_error)?;
        ensure_worker_binding_current(worker_binding)?;
        channel.configure_outbound(
            &device.line_id,
            &sip_instance,
            !profile
                .ims
                .register
                .contact_mode
                .eq_ignore_ascii_case("custom"),
        );
        let ids = RequestIds::fresh(1);
        // port_c is reserved before SM1 and is retained through activation. The
        // plain 5060 socket remains only the unprotected SM1 transport; using it
        // in Security-Client would make the offer disagree with the protected
        // XFRM/socket selector and causes later REGISTER refreshes to disappear.
        let offered_binding = offered_security(send_port, receive_port);
        // TS 24.229 / RFC 3329: the initial REGISTER already advertises the
        // full ipsec-3gpp offer (alg/ealg/prot/mod + client SPI/ports). The
        // 401 then supplies the server binding; the authenticated REGISTER
        // repeats the identical Security-Client and mirrors Security-Server in
        // Security-Verify. A bare "Security-Client: ipsec-3gpp" is rejected by
        // strict P-CSCFs ("400 Bad header field: security-client").
        let negotiated_security = variant.build_security_offer(offered_binding, profile)?;
        let request_uri = sip::register_request_uri_with_target(
            profile,
            effective_register_target(&device_identity.effective_ims),
            &channel.route(),
        );
        let initial_authorization = variant.authorization.build(
            &device_identity.effective_ims.realm.value,
            &device_identity.ims,
            &request_uri,
        );
        let initial_security_client = (profile.ims.register.sec_agree_mode != "disabled"
            && !profile.ims.register.security_client_mechanisms.is_empty())
        .then_some(negotiated_security.clone());
        let initial = sip::build_register_from_profile_with_target_visited_and_access(
            profile,
            effective_register_target(&device_identity.effective_ims),
            sip::RegisterPhase::Initial,
            &device_identity.ims,
            &channel.route(),
            &ids,
            profile.ims.register.expires_seconds,
            initial_authorization.as_deref(),
            initial_security_client.as_deref(),
            None,
            &sip_instance,
            variant.policy,
            device_identity.visited_network_header.as_deref(),
            access_network.as_ref(),
        );
        log_cellular_ims_register_request_metadata(variant, &channel, &initial);
        let offered = sip::header_value(&initial, "Security-Client");
        runtime.observe_diagnostics(|diagnostics| diagnostics.offer(offered.as_deref())).await;
        runtime
            .record_attempt(
                CellularImsStage::RegisterInitial,
                Some(ip_family_name(local_addr)),
                "started",
                None,
                Some(format!("register_variant={}", variant.label)),
            )
            .await;
        let mut authenticator = CellularImsRegisterAuthenticator::new(
            device_identity.ims.clone(),
            ids,
            sip_instance.clone(),
            offered_binding,
            negotiated_security,
            channel.route(),
            device.clone(),
            runtime.clone(),
            false,
            device_identity.aka_aid.clone(),
            variant.policy,
            profile,
            device_identity.effective_ims.clone(),
            device_identity.visited_network_header.clone(),
            access_network.clone(),
            initial_authorization.clone(),
            None,
            initial_security_client,
            None,
            socket_worker,
        )
        .with_auth_binding(Some(device_identity.auth_binding.clone()))
        .with_provisioning(device_identity.provisioning.clone())
        .with_worker_binding(worker_binding.clone())
        .with_required_security(inherited_protection || fallback_state.requires_protection(profile))
        .with_security_mechanism(variant.security_mechanism);
        ensure_worker_binding_current(worker_binding)?;
        verify_mm_task_bearer(runtime, native_bearer.as_deref_mut()).await?;
        verify_ims_registration_material(device, Some(&device_identity.auth_binding), &device_identity.provisioning).await
            .map_err(|error| CellularImsError::new(error.code()))?;
        let registration_result =
            crate::connectivity::core::register::run_register_observed_with_budget(
                &mut channel, &initial, &mut authenticator, &mut lease_budget,
            ).await;
        if let Err(error) = verify_mm_task_bearer(runtime, native_bearer.as_deref_mut()).await {
            authenticator.rollback_security(&mut channel).await;
            return Err(error);
        }
        if let Some(native) = native_bearer.as_deref_mut() {
            if let Err(error) = native.check_liveness() {
                authenticator.rollback_security(&mut channel).await;
                return Err(error);
            }
        }
        if let Err(error) = verify_ims_registration_material(device, Some(&device_identity.auth_binding), &device_identity.provisioning).await {
            if let Err(failure) = &registration_result {
                endpoint_retries.lock().await.observe_failure(pcscf, &lease_budget.failure_metadata(failure), Instant::now());
                endpoint_retries.lock().await.pause_restart(Instant::now());
            }
            authenticator.rollback_security(&mut channel).await;
            return Err(CellularImsError::new(error.code()));
        }
        if registration_result.as_ref().is_ok_and(|result| result.remaining_lifetime(authenticator.expires_seconds).is_zero()) {
            authenticator.rollback_security(&mut channel).await;
            return Err(CellularImsError::new("ims_register_lease_expired"));
        }
        let registration = match registration_result {
            Ok(registration) => registration,
            Err(failure) => {
                log_cellular_ims_register_failure_metadata(variant, &failure, None);
                if let Some(plan) = authenticator.xfrm_plan.as_ref() {
                    if authenticator.worker_binding.is_current() {
                        ipsec::uninstall_plan_in_worker(plan, &authenticator.worker_binding).await;
                    } else {
                        tracing::warn!(
                            "Skipping failed VoLTE REGISTER XFRM cleanup bound to a stale UE worker generation"
                        );
                    }
                }
                let metadata = lease_budget.failure_metadata(&failure);
                let error = map_register_failure(&failure).with_register_failure(metadata);
                if silent_pcscf_failure(&failure) {
                    consecutive_silent_failures = consecutive_silent_failures.saturating_add(1);
                } else {
                    consecutive_silent_failures = 0;
                }
                runtime
                    .record_attempt(
                        CellularImsStage::RegisterInitial,
                        Some(ip_family_name(local_addr)),
                        "failed",
                        Some(&error),
                        Some(format!("register_variant={}", variant.label)),
                    )
                    .await;
                if device_identity.diagnostic_required_security {
                    return Err(error);
                }
                if metadata.kind == crate::connectivity::core::register::RegisterFailureKind::TemporaryEndpoint
                    || (metadata.kind != crate::connectivity::core::register::RegisterFailureKind::Transport
                        && metadata.retry_after != crate::connectivity::core::register::RetryAfter::Absent)
                {
                    endpoint_retries.lock().await.observe_failure(pcscf, &metadata, Instant::now());
                    // A server wait is not a header/profile compatibility hint.
                    // Only the outer loop may consider an eligible other endpoint.
                    return Err(error);
                }
                // 423 commits this attempt to its current request/security
                // shape. Even a later 400/timeout cannot reopen any dynamic,
                // static or security-hint candidate (nor an outer profile).
                if !lease_budget.permits_candidate_expansion() {
                    return Err(error);
                }
                if has_alternate_pcscf
                    && should_handoff_pcscf(&failure, consecutive_silent_failures)
                {
                    tracing::info!(
                        pcscf = %pcscf,
                        consecutive_silent_failures,
                        "VoLTE P-CSCF candidate produced no SIP response; handing off to the next candidate"
                    );
                    return Err(error);
                }
                variant = match fallback_state.observe(profile, variant, &failure) {
                    Ok(observed) => observed,
                    Err(reason) => {
                        tracing::warn!(reason, "Stopping REGISTER fallback at required-security boundary");
                        return Err(error);
                    }
                };
                match security_hint::decide(profile, variant, &failure) {
                    security_hint::Decision::Retry(next) => {
                        tracing::info!(reason = "validated_preferred_security_offer", "Retrying one security-preserving REGISTER offer");
                        last_error = Some(error);
                        pending_variant = Some(next);
                        continue;
                    }
                    security_hint::Decision::Stop(reason) => {
                        tracing::warn!(reason, "Stopping REGISTER security-hint path without generic fallback");
                        return Err(error);
                    }
                    security_hint::Decision::NotApplicable => {}
                }
                let next_variant_available = register_variants.peek().is_some();
                if let Some(upgraded_variant) = next_dynamic_register_variant_with_roaming(
                    profile,
                    variant,
                    &failure,
                    device_identity.dynamic_visited_network_fallback,
                ) {
                    last_error = Some(error);
                    pending_variant = Some(upgraded_variant);
                    continue;
                }
                if next_variant_available && sec_agree_require_only_was_rejected(variant, &failure)
                {
                    last_error = Some(error);
                    continue;
                }
                if next_variant_available
                    && failure.auth_rounds == 0
                    && pre_authentication_variant_failure(&failure)
                {
                    last_error = Some(error);
                    continue;
                }
                // Record the service verdict only where registration actually
                // gives up. Doing it per attempt would leave a stale denial
                // behind whenever a later variant succeeds -- this device is
                // answered 421 on its first variant and registers on the next.
                if let Some(response) = failure.response.as_deref() {
                    let verdict = ImsServiceVerdict::from_register_failure(response);
                    if verdict.voice != ImsServiceState::Unknown {
                        tracing::warn!(
                            register_variant = variant.label,
                            voice_service = verdict.voice.as_str(),
                            voice_service_code = verdict.code,
                            carrier_reason = ?verdict.carrier_reason,
                            alternative_service = ?verdict.alternative_service,
                            "VoLTE IMS registration refused MMTEL voice service"
                        );
                    }
                    runtime
                        .update(|state| {
                            state.voice_service = verdict.voice.as_str();
                            state.voice_service_code = verdict.code;
                            state.voice_service_reason = verdict.carrier_reason;
                            state.voice_alternative_service = verdict.alternative_service;
                        })
                        .await;
                }
                return Err(error);
            }
        };
        if (inherited_protection || device_identity.diagnostic_required_security || variant.security_mechanism.is_some()
            || fallback_state.requires_protection(profile))
            && (authenticator.mode != RegistrationMode::Ipsec
                || authenticator.xfrm_plan.is_none()
                || channel.security_verify().is_none())
        {
            return Err(CellularImsError::new(code::SECURITY_SERVER_MISSING));
        }
        let refresh_authorization = match authenticator
            .refresh_authorization_after_success(&registration.response)
        {
            Ok(authorization) => authorization,
            Err(error) => {
                authenticator.rollback_security(&mut channel).await;
                return Err(map_register_error(error));
            }
        };
        let artifacts = match channel
            .outbound_registered(&registration.response, authenticator.expires_seconds)
        {
            Ok(artifacts) => artifacts,
            Err(error) => {
                if let Some(plan) = authenticator.xfrm_plan.as_ref() {
                    if authenticator.worker_binding.is_current() {
                        ipsec::uninstall_plan_in_worker(plan, &authenticator.worker_binding).await;
                    }
                }
                return Err(map_channel_error(error));
            }
        };
        let diagnostic_route = channel.route();
        let diagnostic_verify = channel.security_verify().map(str::to_owned);
        let diagnostic_digest = authenticator.emitted_authorization().map(|state| state.challenge.algorithm.clone());
        let diagnostic_rspauth = authenticator.emitted_authorization().and_then(|state| state.request_proof.as_ref())
            .and_then(|proof| proof.verify_response(&registration.response).ok()).map(|info| info.rspauth_verified());
        runtime.observe_diagnostics(|diagnostics| {
            diagnostics.signaling_route(diagnostic_route);
            diagnostics.accepted(diagnostic_route.transport, diagnostic_verify.as_deref(), diagnostic_digest.as_deref(), diagnostic_rspauth);
        }).await;
        // Publish the validated binding before retiring the preceding flow.
        // Otherwise a concurrent policy read can briefly see no negotiated
        // binding and incorrectly park the other access.
        channel.commit_security();
        runtime
            .record_attempt(
                CellularImsStage::Registered,
                Some(ip_family_name(local_addr)),
                "succeeded",
                None,
                Some(format!("register_variant={}", variant.label)),
            )
            .await;
        log_cellular_ims_register_success_metadata("initial", variant, &artifacts);
        crate::connectivity::core::ims_registration_coordinator::for_line(&device.line_id)
            .observe_response(
                crate::connectivity::core::ims_access::ImsAccess::Cellular,
                &artifacts,
            );
        let registered = RegisteredImsContext::from_artifacts(
            ImsRegistrationAccess::CellularIms,
            artifacts,
            authenticator.expires_seconds,
        ).with_received_at(registration.received_at);
        let associated_uri = registered.default_associated_uri();
        let mut registered_identity = device_identity.ims.clone();
        if let Some(uri) = associated_uri {
            // P-Associated-URI supplies the default identity for originating
            // services. Do not replace the identity used to REGISTER: a USIM's
            // temporary IMPU is intentionally different from this default.
            registered_identity.public_uri = uri.to_string();
        }
        // Profile policy and local media capability decide what the UE advertises.
        // A successful REGISTER only reports registrar artifacts; it does not
        // prove that the TAS will select this binding for terminating calls.
        // Publish the bounded observation without turning it into a local gate.
        let verdict = ImsServiceVerdict::from_register_success(&registration.response);
        tracing::info!(
            register_variant = variant.label,
            service_route_present = registered.service_route.is_some(),
            associated_uri_present = associated_uri.is_some(),
            voice_service = verdict.voice.as_str(),
            voice_service_code = verdict.code,
            "VoLTE IMS registration routing identities captured"
        );
        // Publish the registered identities. The registrar's P-Associated-URI
        // set is the only place this line's own number is observable -- the SIM
        // reports nothing and USSD needs a network a data-only bearer does not
        // provide -- so it has to leave this function or it is lost.
        let published_public_uri = registered_identity.public_uri.clone();
        let published_associated_uris = registered.associated_uris.clone();
        runtime
            .update(|state| {
                state.public_uri = Some(published_public_uri);
                state.associated_uris = published_associated_uris;
                state.voice_service = verdict.voice.as_str();
                state.voice_service_code = verdict.code;
                state.voice_service_reason = verdict.carrier_reason.clone();
                state.voice_alternative_service = verdict.alternative_service.clone();
            })
            .await;
        // The runtime snapshot above carries the raw URIs, but every existing
        // reader of "this line's number" -- the UI, notification templates,
        // device status -- goes through the own-number cache instead, and this
        // function has no database handle. Publish the dialable numbers where
        // the API layer can pick them up and persist them.
        crate::connectivity::core::own_numbers::record(
            &device.line_id,
            crate::connectivity::core::ims_failure::telephone_numbers_from_register_success(
                &registration.response,
            ),
        );
        if authenticator.mode == RegistrationMode::Udp {
            runtime
                .update(|state| state.stage = CellularImsStage::RegisterUdp)
                .await;
        }
        if authenticator.xfrm_plan.is_some() {
            // Keep the session's SIP route authoritative even if the socket
            // activation path returned a stale/unprotected header port.
            channel.sync_protected_advertised_port(authenticator.offered_security_binding.port_s);
        }
        return Ok(CellularImsLiveSession {
            channel,
            registration_identity: device_identity.ims.clone(),
            identity: registered_identity,
            registration: registered,
            bearer: bearer.clone(),
            pcscf,
            selected_endpoint: endpoint.clone(),
            video_capability_enabled,
            dynamic_visited_network_fallback: device_identity.dynamic_visited_network_fallback,
            endpoint_retries: endpoint_retries.clone(),
            ip_family: ip_family_name(local_addr),
            xfrm_plan: authenticator.xfrm_plan,
            retired_xfrm_plan: None,
            xfrm_worker: authenticator.worker.clone(),
            network_worker,
            worker_binding: authenticator.worker_binding.clone(),
            // Attached by `connect_inner`, which owns it until the session is known
            // to be good.
            native_bearer: None,
            data_slot_mode: DataSlotMode::UeNativeIms,
            pcscf_reporting_cid: None,
            ims_profile_lease: None,
            register_ids: authenticator.ids.clone(),
            next_register_cseq: authenticator.last_cseq.saturating_add(1),
            refresh_authorization,
            security_client: authenticator.initial_security_client.clone(),
            sip_instance: authenticator.sip_instance,
            security_binding: authenticator.offered_security_binding,
            register_variant: variant,
            device: device.clone(),
            aka_aid: device_identity.aka_aid.clone(),
            auth_binding: Some(device_identity.auth_binding.clone()),
            provisioning: device_identity.provisioning.clone(),
            profile,
            effective_ims: device_identity.effective_ims.clone(),
            visited_network_header: device_identity.visited_network_header.clone(),
            access_network: authenticator.access_network,
            media_operator_creator,
            voice_calls: HashMap::new(),
            mwi_subscription: None,
            reg_event: live_reg_event::Observer::default(),
            identity_refresh: crate::connectivity::modems::ims::vowifi::qmi_uim::refresh::start(
                QMI_PROXY_SOCKET, &device.qmi_device, device.uim_slot, device_identity.aka_aid.clone()),
            identity_stale: false,
            diagnostic_scope: runtime.diagnostics_token(),
        });
    }
    Err(last_error
        .unwrap_or_else(|| CellularImsError::new(code::REGISTER_INITIAL_UNEXPECTED_STATUS)))
}

/// Release all resources owned by a failed profile slot before the recovery
/// batch advances to another slot. Unlike a user disconnect this deliberately
/// keeps the runtime generation stable, because the outer three-slot batch is
/// still current; only bearer/P-CSCF/profile-lease/security/dialog ownership is
/// discarded.
pub async fn cleanup_live_for_profile_switch(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
) {
    if let Some(listener) = live.listener.lock().await.take() {
        listener.abort();
    }
    cleanup_live_session(live).await;
    runtime.prepare_profile_switch().await;
}

/// Caller holds bearer/connect/advance locks and admission remains closed.
/// A replacement SIM must never receive the old SIM's unregister or AT cleanup.
pub async fn discard_live_for_mm_binding_change(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
) {
    if let Some(listener) = live.listener.lock().await.take() {
        listener.abort();
        let _ = listener.await;
    }
    cleanup_live_session_with_binding(live, false).await;
    runtime
        .reset_runtime("cellular_ims_mm_binding_recalibrated")
        .await;
}

/// Local protocol resources must be released before the device-wide bearer
/// drain during service shutdown. No new REGISTER/AKA is sent here; explicit
/// disconnect retains its separately reported network unregister transaction.
pub async fn cleanup_live_for_shutdown(live: &CellularImsLiveHandle) {
    if let Some(listener) = live.listener.lock().await.take() {
        listener.abort();
        let _ = listener.await;
    }
    cleanup_live_session(live).await;
}

pub async fn disconnect_live_for_line(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
    reason: &str,
) -> CellularImsRuntimeStatus {
    if let Some(listener) = live.listener.lock().await.take() {
        listener.abort();
    }
    let unregister = unregister_live_session(live, runtime).await;
    tracing::info!(result = ?unregister, "VoLTE explicit IMS unregister finished");
    cleanup_live_session(live).await;
    runtime.reset_runtime(reason).await;
    runtime.status().await
}

async fn unregister_live_session(
    live: &CellularImsLiveHandle,
    runtime: &CellularImsRuntime,
) -> UnregisterResult {
    let mut sessions = live.session.lock().await;
    let Some(session) = sessions.as_mut() else {
        return UnregisterResult::AlreadyExpired;
    };
    let diagnostic_runtime = runtime.with_diagnostics(session.diagnostic_scope);
    let runtime = &diagnostic_runtime;
    if session.reg_event.revoked { return UnregisterResult::AlreadyExpired; }
    if session
        .registration
        .registered_at
        .elapsed()
        .is_ok_and(|age| age >= session.registration.lease.expires_after)
    {
        return UnregisterResult::AlreadyExpired;
    }

    if verify_mm_task_bearer(runtime, session.native_bearer.as_mut())
        .await
        .is_err()
    {
        return UnregisterResult::AccessLost;
    }
    if verify_ims_registration_material(&session.device, session.auth_binding.as_ref(), &session.provisioning).await.is_err()
        || !session.endpoint_retries.lock().await.check(session.pcscf, Instant::now()).is_allowed()
    {
        return UnregisterResult::AccessLost;
    }
    let mut ids = session.register_ids.clone();
    ids.cseq = session.next_register_cseq;
    let security_verify = session.channel.security_verify().map(str::to_string);
    let security_client = security_verify
        .as_ref()
        .and_then(|_| session.security_client.clone());
    let request_uri = sip::register_request_uri_with_target(
        session.profile,
        effective_register_target(&session.effective_ims),
        &session.channel.route(),
    );
    // Deregistration is a request on the authenticated binding, not a new
    // initial REGISTER. Consume fresh nonce-count state before any send/await.
    let initial_authorization = match session
        .refresh_authorization
        .as_mut()
        .map(|state| state.authorization_for(&session.registration_identity, &request_uri))
        .transpose()
    {
        Ok(value) => value,
        Err(_) => return UnregisterResult::Rejected,
    };
    let register_policy = sip::RegisterRequestPolicy {
        require_sec_agree: security_verify.is_some(),
        ..session.register_variant.policy
    };
    let request = sip::build_register_from_profile_with_target_visited_and_access(
        session.profile,
        effective_register_target(&session.effective_ims),
        sip::RegisterPhase::Refresh,
        &session.registration_identity,
        &session.channel.route(),
        &ids,
        0,
        initial_authorization.as_deref(),
        security_client.as_deref(),
        security_verify.as_deref(),
        &session.sip_instance,
        register_policy,
        session.visited_network_header.as_deref(),
        session.access_network.as_ref(),
    );
    let mut authenticator = CellularImsRegisterAuthenticator::new(
        session.registration_identity.clone(),
        ids,
        session.sip_instance.clone(),
        session.security_binding,
        session.security_client.clone().unwrap_or_default(),
        session.channel.route(),
        session.device.clone(),
        runtime.clone(),
        true,
        session.aka_aid.clone(),
        register_policy,
        session.profile,
        session.effective_ims.clone(),
        session.visited_network_header.clone(),
        session.access_network.clone(),
        initial_authorization,
        session.refresh_authorization.clone(),
        security_client,
        security_verify,
        session.xfrm_worker.clone(),
    )
    .with_auth_binding(session.auth_binding.clone())
    .with_provisioning(session.provisioning.clone())
    .with_worker_binding(session.worker_binding.clone())
    .with_security_mechanism(session.register_variant.security_mechanism)
    .with_expires_seconds(0);
    runtime.observe_diagnostics(|state| state.facts.procedure = reg_diag::RegistrationProcedure::Unregister).await;
    match crate::connectivity::core::register::run_unregister_observed(&mut session.channel, &request, &mut authenticator).await {
        Ok(_) => {
            if verify_ims_registration_material(&session.device, session.auth_binding.as_ref(), &session.provisioning).await.is_err() {
                return UnregisterResult::AccessLost;
            }
            runtime.observe_diagnostics(|state| state.facts.failure = None).await;
            UnregisterResult::Confirmed
        }
        Err(failure) => {
            let metadata = failure.metadata();
            // The session retains the original subscription's Arc across the
            // exchange. Cleanup or a replacement SIM cannot redirect this wait
            // into a new scope, and diagnostics are not a control input.
            let admission = session.endpoint_retries.lock().await.observe_unregister_failure(
                session.pcscf, &metadata, Instant::now());
            runtime.observe_diagnostics(|state| state.failure(failure.error.code(), Some(metadata))).await;
            observe_retry_diagnostics(runtime, admission).await;
            if failure.response.is_some() { UnregisterResult::Rejected } else { UnregisterResult::AccessLost }
        }
    }
}

async fn start_live_listener(
    live: CellularImsLiveHandle,
    line_id: String,
    runtime: Arc<CellularImsRuntime>,
    database: Arc<Database>,
    notification_sender: Arc<NotificationSender>,
    generation: u64,
    dedupe_enabled: bool,
) {
    let mut listener = live.listener.lock().await;
    if let Some(previous) = listener.take() {
        previous.abort();
    }
    let receive_live = live.clone();
    *listener = Some(tokio::spawn(async move {
        live_receive_loop(
            receive_live,
            line_id,
            runtime,
            database,
            notification_sender,
            generation,
            dedupe_enabled,
        )
        .await;
    }));
}

async fn start_cellular_ims_mwi_subscription(live: &CellularImsLiveHandle) {
    if live.session.lock().await.as_ref().is_some_and(|session| session.reg_event.revoked) { return; }
    let Some(runtime) = live.supplementary_runtime() else {
        return;
    };
    let is_refresh = {
        let sessions = live.session.lock().await;
        sessions
            .as_ref()
            .is_some_and(|session| session.mwi_subscription.is_some())
    };
    if is_refresh {
        if !runtime
            .owns_mwi_subscription(ImsRegistrationAccess::CellularIms)
            .await
        {
            if let Some(session) = live.session.lock().await.as_mut() {
                session.mwi_subscription = None;
            }
            return;
        }
    } else {
        runtime
            .begin_mwi_subscription(ImsRegistrationAccess::CellularIms)
            .await;
    }
    let send_result = {
        let mut sessions = live.session.lock().await;
        let Some(session) = sessions.as_mut() else {
            return;
        };
        let ids = match session.mwi_subscription.take() {
            Some(previous) => SubscribeIds {
                branch: sip::new_branch(),
                from_tag: previous.ids.from_tag,
                to_tag: previous.ids.to_tag,
                call_id: previous.ids.call_id,
                cseq: previous.ids.cseq.saturating_add(1),
            },
            None => {
                let request_ids = RequestIds::fresh(1);
                SubscribeIds {
                    branch: sip::new_branch(),
                    from_tag: request_ids.from_tag,
                    to_tag: None,
                    call_id: request_ids.call_id,
                    cseq: request_ids.cseq,
                }
            }
        };
        let mut access_headers = vec![SipHeader::new("P-Access-Network-Info", sip::PANI_EUTRAN)];
        if let Some(value) = session.channel.security_verify() {
            access_headers.push(SipHeader::new("Security-Verify", value));
        }
        let frame = build_mwi_subscribe(
            &session.identity,
            &session.channel.route(),
            &session.registration,
            &ids,
            MWI_SUBSCRIBE_EXPIRES_SECONDS,
            sip::USER_AGENT,
            &access_headers,
        );
        match session.channel.send_sip(&frame).await {
            Ok(()) => {
                let refresh_seconds =
                    (u64::from(MWI_SUBSCRIBE_EXPIRES_SECONDS).saturating_mul(11) / 12).max(1);
                session.mwi_subscription = Some(MwiSubscription {
                    ids,
                    refresh_at: tokio::time::Instant::now() + Duration::from_secs(refresh_seconds),
                    authenticated: false,
                });
                Ok(())
            }
            Err(error) => {
                session.mwi_subscription = None;
                Err(error)
            }
        }
    };
    if let Err(error) = send_result {
        runtime
            .fail_mwi_subscription(ImsRegistrationAccess::CellularIms, error.code())
            .await;
    }
}

async fn live_receive_loop(
    live: CellularImsLiveHandle,
    line_id: String,
    runtime: Arc<CellularImsRuntime>,
    database: Arc<Database>,
    notification_sender: Arc<NotificationSender>,
    generation: u64,
    dedupe_enabled: bool,
) {
    let mut reassembler = MtReassembler::new();
    let mut operator_commands = live.operator.subscribe_commands();
    live_reg_event::poll(&live, &runtime).await;
    start_cellular_ims_mwi_subscription(&live).await;
    let mut options_cseq = 1u32;
    let mut options_due = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut pending_options: Option<PendingOptionsPing> = None;
    let mut options_failures = 0u8;
    let mut refresh_at = {
        let sessions = live.session.lock().await;
        sessions
            .as_ref()
            .map(|session| {
                let protected = session.channel.security_verify().is_some();
                let delay = scheduled_cellular_ims_refresh_delay(&session.registration.lease)
                    .saturating_sub(session.registration.registered_at.elapsed().unwrap_or(Duration::MAX)).max(Duration::from_secs(1));
                tracing::info!(
                    refresh_after_seconds = delay.as_secs(),
                    network_refresh_after_seconds =
                        session.registration.lease.refresh_after.as_secs(),
                    lease_seconds = session.registration.lease.expires_seconds,
                    test_override_seconds = CELLULAR_IMS_REFRESH_TEST_DELAY_SECONDS,
                    protected,
                    "VoLTE IMS refresh scheduled"
                );
                tokio::time::Instant::now() + delay
            })
            .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(60))
    };
    // Refresh retries stay on this live channel. Rebuilding is reserved for
    // an expired registration or a proven worker/access-generation loss.
    // A provider-process exit proves access loss. An unanswered advisory probe
    // does not; REGISTER refresh remains the end-to-end IMS health signal.
    loop {
        if runtime.generation() != generation {
            break;
        }
        let bearer_error = {
            let mut sessions = live.session.lock().await;
            sessions
                .as_mut()
                .and_then(|session| session.native_bearer.as_mut())
                .and_then(|native| native.check_liveness().err())
        };
        if let Some(error) = bearer_error {
            live.operator.set_ready(false);
            runtime
                .update(|state| {
                    state.phase = CellularImsPhase::Degraded;
                    state.stage = CellularImsStage::Bearer;
                    state.last_error = Some(error.to_string());
                    state.last_failure_at = Some(now());
                })
                .await;
            tracing::warn!(error = %error, "VoLTE retained IMS bearer ended");
            // A lost MM binding can be a replacement SIM even before the
            // inventory watcher notices. Never restore old CID settings there.
            let legacy_cleanup = runtime.expected_mm_sim().is_none() && runtime.mm_binding_ready();
            cleanup_live_session_with_binding(&live, legacy_cleanup).await;
            break;
        }
        // A QMI UIM refresh completion is only a hint: re-read the bounded
        // snapshot and fail closed on change or read error. Calls drain first.
        let refresh_event = {
            let mut sessions = live.session.lock().await;
            sessions.as_mut().and_then(|session| session.identity_refresh.as_mut())
                .and_then(|refresh| refresh.poll_event())
        };
        if refresh_event == Some(crate::connectivity::modems::ims::vowifi::qmi_uim::refresh::RefreshEvent::Completed) {
            let captured = {
                let sessions = live.session.lock().await;
                sessions.as_ref().map(|session| (session.device.clone(), session.auth_binding.clone(), session.provisioning.clone()))
            };
            let stale = match captured {
                Some((device, binding, provisioning)) => verify_ims_registration_material(
                    &device, binding.as_ref(), &provisioning,
                ).await.is_err(),
                None => false,
            };
            if stale {
                let mut sessions = live.session.lock().await;
                if let Some(session) = sessions.as_mut() { session.identity_stale = true; }
                tracing::warn!(line_id = %line_id, "UIM refresh changed IMS provisioning; deferring re-registration");
            }
        }
        let (reg_event_revoked, calls_drained) = {
            let sessions = live.session.lock().await;
            let Some(session) = sessions.as_ref() else { break; };
            (session.reg_event.revoked || session.identity_stale, session.voice_calls.is_empty())
        };
        if reg_event_revoked {
            pending_options = None;
            if calls_drained {
                cleanup_live_session(&live).await;
                break;
            }
        } else {
            live_reg_event::poll(&live, &runtime).await;
        }
        if let Some(pending) = pending_options.as_ref() {
            if tokio::time::Instant::now() >= pending.deadline {
                pending_options = None;
                options_failures = options_failures.saturating_add(1);
                if options_failures >= OPTIONS_MAX_CONSECUTIVE_FAILURES {
                    let error =
                        format!("cellular_ims_options_ping_timeout:failures={options_failures}");
                    // OPTIONS is only an advisory probe. Some carrier IMS
                    // cores accept protected REGISTER traffic but do not answer
                    // out-of-dialog OPTIONS. REGISTER refresh remains the
                    // authoritative health check for an established session.
                    tracing::warn!(
                        error = %error,
                        "VoLTE SIP liveness probe unanswered; retaining registered session"
                    );
                    options_failures = 0;
                    options_due = tokio::time::Instant::now() + OPTIONS_PING_INTERVAL;
                } else {
                    options_due = tokio::time::Instant::now() + OPTIONS_RETRY_INTERVAL;
                }
            }
        }
        if !reg_event_revoked && pending_options.is_none() && tokio::time::Instant::now() >= options_due {
            let (call_id, cseq, send_result) = {
                let mut sessions = live.session.lock().await;
                let Some(session) = sessions.as_mut() else {
                    break;
                };
                let cseq = options_cseq;
                options_cseq = options_cseq.saturating_add(1);
                let frame = sip::build_options(
                    &session.identity,
                    &session.channel.route(),
                    session.registration.service_route.as_deref(),
                    cseq,
                    session.channel.security_verify(),
                );
                let call_id = sip::header_value(&frame, "Call-ID")
                    .unwrap_or_else(|| format!("options-{cseq}@simadmin"));
                let send_result = session.channel.send_sip(&frame).await;
                (call_id, cseq, send_result)
            };
            if let Err(error) = send_result {
                let error = map_channel_error(error);
                live.operator.set_ready(false);
                runtime
                    .update(|state| {
                        state.phase = CellularImsPhase::Degraded;
                        state.last_error = Some(error.to_string());
                        state.last_failure_at = Some(now());
                    })
                    .await;
                cleanup_live_session(&live).await;
                break;
            }
            runtime.update(|state| state.last_tx_at = Some(now())).await;
            pending_options = Some(PendingOptionsPing {
                call_id,
                cseq,
                deadline: tokio::time::Instant::now() + OPTIONS_RESPONSE_TIMEOUT,
            });
            continue;
        }
        if let Err(error) = expire_cellular_ims_renegotiations(&live).await {
            tracing::warn!(error = %error, "VoLTE re-INVITE timeout handling failed");
            cleanup_live_session(&live).await;
            break;
        }
        let mwi_refresh_due = {
            let sessions = live.session.lock().await;
            sessions
                .as_ref()
                .and_then(|session| session.mwi_subscription.as_ref())
                .is_some_and(|subscription| tokio::time::Instant::now() >= subscription.refresh_at)
        };
        if mwi_refresh_due {
            start_cellular_ims_mwi_subscription(&live).await;
            continue;
        }
        if !reg_event_revoked && tokio::time::Instant::now() >= refresh_at {
            let (refresh_result, reselected) = {
                let mut sessions = live.session.lock().await;
                match sessions.as_mut() {
                    Some(session) => {
                        let previous = session.register_ids.call_id.clone();
                        if let Some(refresh) = session.identity_refresh.as_ref() { refresh.set_busy(true); }
                        let result = refresh_live_registration(session, &runtime, &line_id, &database).await;
                        if let Some(refresh) = session.identity_refresh.as_ref() { refresh.set_busy(false); }
                        (result, session.register_ids.call_id != previous)
                    }
                    None => break,
                }
            };
            match refresh_result.outcome {
                RegistrationRefreshResult::Refreshed(registration) => {
                    if reselected {
                        // Old advisory transactions/subscription dialogs belong
                        // to the retired flow, never to its replacement peer.
                        pending_options = None;
                        options_failures = 0;
                        options_due = tokio::time::Instant::now() + Duration::from_secs(5);
                        live_reg_event::poll(&live, &runtime).await;
                        start_cellular_ims_mwi_subscription(&live).await;
                    }
                    let protected = {
                        let sessions = live.session.lock().await;
                        sessions
                            .as_ref()
                            .is_some_and(|session| session.channel.security_verify().is_some())
                    };
                    let delay = scheduled_cellular_ims_refresh_delay(&registration.lease)
                        .saturating_sub(registration.registered_at.elapsed().unwrap_or(Duration::MAX)).max(Duration::from_secs(1));
                    tracing::info!(
                        refresh_after_seconds = delay.as_secs(),
                        network_refresh_after_seconds = registration.lease.refresh_after.as_secs(),
                        lease_seconds = registration.lease.expires_seconds,
                        test_override_seconds = CELLULAR_IMS_REFRESH_TEST_DELAY_SECONDS,
                        protected,
                        "VoLTE IMS refresh rescheduled after successful REGISTER"
                    );
                    refresh_at = tokio::time::Instant::now() + delay;
                    continue;
                }
                RegistrationRefreshResult::Retry => {
                    let retry_after = refresh_result
                        .retry_after
                        .unwrap_or(REGISTER_REFRESH_RETRY_INTERVAL);
                    let error = refresh_result.error.unwrap_or_else(|| {
                        CellularImsError::new(code::REGISTER_REFRESH_RECEIVE_FAILED)
                    });
                    tracing::warn!(
                        error = %error,
                        retry_after_seconds = retry_after.as_secs(),
                        "VoLTE REGISTER refresh will retry on the existing bearer"
                    );
                    runtime
                        .update(|state| {
                            state.phase = CellularImsPhase::Registered;
                            state.stage = CellularImsStage::Registered;
                            state.last_error =
                                Some(format!("cellular_ims_register_refresh_retry:{}", error));
                            state.last_failure_at = Some(now());
                        })
                        .await;
                    refresh_at = tokio::time::Instant::now() + retry_after;
                    continue;
                }
                RegistrationRefreshResult::RebuildAccess(loss_reason) => {
                    let error = refresh_result.error.unwrap_or_else(|| {
                        CellularImsError::with_detail(
                            code::REGISTER_AUTH_UNEXPECTED_STATUS,
                            loss_reason.as_str(),
                        )
                    });
                    tracing::warn!(
                        error = %error,
                        registration_loss = loss_reason.as_str(),
                        "VoLTE REGISTER refresh failed; rebuilding session"
                    );
                    runtime
                        .update(|state| {
                            state.phase = CellularImsPhase::Degraded;
                            state.last_error = Some(format!(
                                "cellular_ims_register_refresh_failed:{}:{error}",
                                loss_reason.as_str()
                            ));
                            state.last_failure_at = Some(now());
                            state.reconnect_count = state.reconnect_count.saturating_add(1);
                        })
                        .await;
                    cleanup_live_session(&live).await;
                    break;
                }
            }
        }
        let input = {
            let mut sessions = live.session.lock().await;
            let Some(session) = sessions.as_mut() else {
                break;
            };
            tokio::select! {
                frame = session.channel.recv_sip(Duration::from_secs(1)) => LiveLoopInput::Sip(frame),
                command = operator_commands.recv() => LiveLoopInput::Command(Box::new(command)),
            }
        };
        match input {
            LiveLoopInput::Command(command) => match *command {
                Ok(command) => {
                    if let Err(error) = handle_operator_command(&live, &runtime, command).await {
                        tracing::warn!(error = %error, "VoLTE operator command failed");
                    }
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "VoLTE operator command receiver lagged");
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
            LiveLoopInput::Sip(Err(error)) if error.code() == code::CHANNEL_READ_TIMEOUT => {
                continue;
            }
            LiveLoopInput::Sip(Err(error)) => {
                tracing::warn!(error = %error, "VoLTE protected SIP receive failed");
                runtime
                    .update(|state| {
                        state.phase = CellularImsPhase::Degraded;
                        state.last_error = Some(error.to_string());
                        state.last_failure_at = Some(now());
                    })
                    .await;
                cleanup_live_session(&live).await;
                break;
            }
            LiveLoopInput::Sip(Ok(frame)) => {
                runtime.update(|state| state.last_rx_at = Some(now())).await;
                if let Some(pending) = pending_options.as_ref() {
                    let response_call_id = sip::header_value(&frame, "Call-ID");
                    let response_cseq = sip::header_value(&frame, "CSeq").and_then(|value| {
                        let mut parts = value.split_whitespace();
                        parts.next()?.parse::<u32>().ok()
                    });
                    if response_call_id.as_deref() == Some(pending.call_id.as_str())
                        && response_cseq == Some(pending.cseq)
                    {
                        let status = sip::parse_status(&frame).ok();
                        pending_options = None;
                        options_due = tokio::time::Instant::now() + OPTIONS_PING_INTERVAL;
                        options_failures = 0;
                        tracing::debug!(?status, "VoLTE SIP liveness response received");
                        runtime
                            .update(|state| {
                                state.phase = CellularImsPhase::Registered;
                                state.stage = CellularImsStage::Registered;
                                state.last_error = None;
                                state.last_rx_at = Some(now());
                            })
                            .await;
                        continue;
                    }
                    // An INVITE, MESSAGE, NOTIFY, or unrelated SIP response is
                    // equally strong proof that the protected inbound path is
                    // alive. Do not tear down a working call leg merely because
                    // the carrier chose not to answer OPTIONS.
                    pending_options = None;
                    options_failures = 0;
                    options_due = tokio::time::Instant::now() + OPTIONS_PING_INTERVAL;
                }
                if let Err(error) = handle_live_frame(
                    LiveFrameContext {
                        live: &live,
                        line_id: &line_id,
                        runtime: &runtime,
                        database: &database,
                        notification_sender: &notification_sender,
                        dedupe_enabled,
                    },
                    &mut reassembler,
                    &frame,
                )
                .await
                {
                    tracing::warn!(error = %error, "VoLTE protected SIP frame handling failed");
                }
            }
        }
    }
}

/// Roll back an unanswered re-INVITE without touching the confirmed dialog or
/// active audio relay. Network-initiated re-INVITEs receive a timeout response;
/// trunk-initiated re-INVITEs receive a local 408 event.
async fn expire_cellular_ims_renegotiations(
    live: &CellularImsLiveHandle,
) -> Result<(), CellularImsError> {
    let now = Instant::now();
    let mut trunk_timeouts = Vec::new();
    let mut transfer_timeouts = Vec::new();
    let mut sessions = live.session.lock().await;
    let Some(session) = sessions.as_mut() else {
        return Ok(());
    };
    let mut network_responses = Vec::new();
    for (call_id, call) in &mut session.voice_calls {
        if call
            .renegotiation_deadline
            .is_some_and(|deadline| deadline <= now)
        {
            call.renegotiation_deadline = None;
            call.rollback_media_update();
            if let Some(request) = call.pending_operator_reinvite.take() {
                network_responses.push(sip::build_response(
                    &request,
                    504,
                    "Server Time-out",
                    Some(&call.dialog.local_tag),
                    None,
                    None,
                ));
            }
            if call.pending_asterisk_reinvite {
                call.pending_asterisk_reinvite = false;
                trunk_timeouts.push(call_id.clone());
            }
        }
        if call
            .transfer_deadline
            .is_some_and(|deadline| deadline <= now)
        {
            call.transfer_deadline = None;
            if let Some(transfer) = call.transfer.as_mut() {
                let _ = transfer.on_refer_response(408);
            }
            transfer_timeouts.push(call_id.clone());
        }
    }
    for response in network_responses {
        session
            .channel
            .send_sip(&response)
            .await
            .map_err(map_channel_error)?;
    }
    drop(sessions);
    for call_id in trunk_timeouts {
        live.operator.send_event(OperatorEvent::Rejected {
            call_id,
            status: 408,
            diagnostic: ImsFailureDiagnostic::from_status(408),
        });
    }
    for call_id in transfer_timeouts {
        live.operator.send_event(OperatorEvent::TransferResponse {
            call_id,
            status: 408,
        });
    }
    Ok(())
}

async fn refresh_live_registration(
    session: &mut CellularImsLiveSession,
    runtime: &CellularImsRuntime,
    line_id: &str,
    database: &Database,
) -> CellularImsRefreshAttempt {
    if session.reg_event.revoked {
        return CellularImsRefreshAttempt {
            outcome: RegistrationRefreshResult::RebuildAccess(RegistrationLossReason::NetworkRejected),
            error: Some(CellularImsError::new(code::REG_EVENT_BINDING_TERMINATED)), retry_after: None,
        };
    }
    runtime.observe_diagnostics(|diagnostics| diagnostics.facts.procedure = reg_diag::RegistrationProcedure::Refresh).await;
    if let Err(error) = verify_mm_task_bearer(runtime, session.native_bearer.as_mut()).await {
        runtime.observe_diagnostics(|state|
            super::runtime::observe_diagnostic_failure(state, &error, reg_diag::FailureScope::Bearer)).await;
        return lost_refresh_attempt(error);
    }
    // Do not start another SIP/XFRM attempt after the network lease has
    // actually expired. A retry cooldown can race the lease boundary, and
    // entering the refresh path in that state would otherwise recreate
    // sockets/security state before the timeout branch notices expiry.
    let remaining_lifetime = remaining_registration_lifetime(&session.registration);
    if remaining_lifetime.is_zero() {
        session.endpoint_retries.lock().await.pause_restart(Instant::now());
        let error = CellularImsError::with_detail(
            code::REGISTER_REFRESH_RECEIVE_FAILED,
            "registration_lease_expired",
        );
        tracing::warn!(
            error = %error,
            "VoLTE IMS registration lease expired before refresh attempt"
        );
        runtime
            .record_attempt(
                CellularImsStage::RegisterRefresh,
                Some(session.ip_family),
                "failed",
                Some(&error),
                Some("registration_lease_expired".to_string()),
            )
            .await;
        return CellularImsRefreshAttempt {
            outcome: RegistrationRefreshResult::RebuildAccess(RegistrationLossReason::Expired),
            error: Some(error),
            retry_after: None,
        };
    }

    if let Err(error) = ensure_worker_binding_current(&session.worker_binding) {
        runtime
            .record_attempt(
                CellularImsStage::RegisterRefresh,
                Some(session.ip_family),
                "failed",
                Some(&error),
                Some("worker_generation_changed".to_string()),
            )
            .await;
        return CellularImsRefreshAttempt {
            outcome: RegistrationRefreshResult::RebuildAccess(
                RegistrationLossReason::AccessTransportLost,
            ),
            error: Some(error),
            retry_after: None,
        };
    }
    if let Err(error) = verify_ims_registration_material(&session.device, session.auth_binding.as_ref(), &session.provisioning).await {
        let error = CellularImsError::new(error.code());
        runtime.observe_diagnostics(|state|
            super::runtime::observe_diagnostic_failure(state, &error, reg_diag::FailureScope::Ownership)).await;
        return lost_refresh_attempt(error);
    }
    let retry_now = Instant::now();
    let admission = session.endpoint_retries.lock().await.check(session.pcscf, retry_now);
    observe_retry_diagnostics(runtime, admission).await;
    if let Some(decision) = super::register_retry::refresh_wait_decision(admission, retry_now, remaining_lifetime) {
        let error = live_retry::admission_error(admission, retry_now)
            .unwrap_or_else(|| CellularImsError::new(code::REGISTER_RETRY_DEFERRED));
        return live_retry::refresh_attempt(decision, error);
    }
    // The live session owns the negotiated protected channel. Before every
    // refresh, restore the header advertisement from the session's original
    // client binding. This is a SIP-route repair only: do not tear down the
    // bearer or rebuild access merely because an in-memory port marker drifted.
    if session.channel.security_verify().is_some() {
        session
            .channel
            .sync_protected_advertised_port(session.security_binding.port_s);
    }
    if let Some(attempt) = pcscf_refresh::refresh_if_changed(session, runtime, line_id).await {
        return attempt;
    }
    runtime
        .update(|state| state.stage = CellularImsStage::RegisterRefresh)
        .await;
    runtime
        .record_attempt(
            CellularImsStage::RegisterRefresh,
            Some(session.ip_family),
            "started",
            None,
            None,
        )
        .await;

    // A 423 negotiation on refresh may raise the accepted lease above the
    // profile default, so both the request and the fallback lease follow the
    // currently registered value (never below the profile floor).
    let refresh_expires = session
        .registration
        .lease
        .expires_seconds
        .max(session.profile.ims.register.expires_seconds);

    // SM1 stays on the current SA. It offers fresh client parameters in case
    // the network challenges it, while port_us remains stable (TS 33.203 7.4).
    // No response is ever interpreted as permission to send plaintext here.
    let normal_protected_refresh = session.channel.security_verify().is_some();
    session.channel.discard_retired_security();
    if let Some(retired) = session.retired_xfrm_plan.take() {
        ipsec::uninstall_plan_in_worker(&retired, &session.worker_binding).await;
    }

    // Refresh first retries the exact shape that registered, then drops PANI
    // and finally the Route header only after a complete SIP status explicitly
    // permits interoperability fallback. A missing response is a transport
    // condition, not evidence that changing headers will help.
    let candidates = [
        session.register_variant,
        session.register_variant.without_access_network_info(),
        session.register_variant.without_route_header(),
    ];
    // A 423 is lease negotiation, not a header-format hint. Keep its budget
    // outside the entire refresh ladder so a later 400/timeout cannot start
    // another exchange with a fresh Min-Expires/authentication allowance.
    let mut lease_budget = crate::connectivity::core::register::RegisterNegotiationBudget::default();
    let mut last_failure: Option<(CellularImsRegisterVariant, RegisterFailure)> = None;
    for variant in candidates.into_iter().take(if session.register_variant.security_mechanism.is_some() { 1 } else { 3 }) {
        let mut ids = session.register_ids.clone();
        ids.cseq = session.next_register_cseq;
        let security_verify = session.channel.security_verify().map(str::to_string);
        let pending_security_binding = if normal_protected_refresh {
            match reserve_refresh_security_offer(
                &mut session.channel,
                &session.xfrm_worker,
                session.security_binding,
            )
            .await
            {
                Ok(binding) => binding,
                Err(error) => {
                    session.channel.discard_reserved_security_ports();
                    let error = map_channel_error(error);
                    tracing::warn!(error = %error, "VoLTE refresh could not reserve its security offer; retaining protected channel");
                    return CellularImsRefreshAttempt {
                        outcome: RegistrationRefreshResult::Retry,
                        error: Some(error),
                        retry_after: refresh_retry_delay(
                            &session.registration,
                            RegistrationLossReason::SignalingTransportLost,
                        ),
                    };
                }
            }
        } else {
            session.security_binding
        };
        let security_client = match security_verify
            .as_ref()
            .map(|_| {
                variant.build_security_offer(pending_security_binding, session.profile)
            })
            .transpose()
        {
            Ok(value) => value,
            Err(error) => {
                session.channel.discard_reserved_security_ports();
                return CellularImsRefreshAttempt {
                    outcome: RegistrationRefreshResult::Retry,
                    error: Some(error),
                    retry_after: refresh_retry_delay(
                        &session.registration,
                        RegistrationLossReason::SignalingTransportLost,
                    ),
                };
            }
        };
        let require_sec_agree = security_verify.is_some();
        let mut refresh_authorization = session.refresh_authorization.clone();
        let request_uri = sip::register_request_uri_with_target(
            session.profile,
            effective_register_target(&session.effective_ims),
            &session.channel.route(),
        );
        let initial_authorization = match refresh_authorization
            .as_mut()
            .map(|state| state.authorization_for(&session.registration_identity, &request_uri))
            .transpose()
        {
            Ok(value) => value,
            Err(error) => {
                session.channel.discard_reserved_security_ports();
                return CellularImsRefreshAttempt {
                    outcome: RegistrationRefreshResult::RebuildAccess(
                        RegistrationLossReason::AuthenticationRejected,
                    ),
                    error: Some(error),
                    retry_after: None,
                };
            }
        };
        // `authorization_for` consumes nonce-count state. Move that updated
        // state into the authenticator as well as the wire request; otherwise
        // a successful refresh would store the pre-request clone and the next
        // refresh would repeat the old `nc` (and potentially the old response).
        let emitted_refresh_authorization = refresh_authorization;
        let register_policy = sip::RegisterRequestPolicy {
            require_sec_agree,
            ..variant.policy
        };
        let initial = sip::build_register_from_profile_with_target_visited_and_access(
            session.profile,
            effective_register_target(&session.effective_ims),
            sip::RegisterPhase::Refresh,
            &session.registration_identity,
            &session.channel.route(),
            &ids,
            refresh_expires,
            initial_authorization.as_deref(),
            security_client.as_deref(),
            security_verify.as_deref(),
            &session.sip_instance,
            register_policy,
            session.visited_network_header.as_deref(),
            session.access_network.as_ref(),
        );
        log_cellular_ims_register_request_metadata(variant, &session.channel, &initial);
        let diagnostic_offer = sip::header_value(&initial, "Security-Client");
        runtime.observe_diagnostics(|diagnostics| diagnostics.offer(diagnostic_offer.as_deref())).await;
        let mut authenticator = CellularImsRegisterAuthenticator::new(
            session.registration_identity.clone(),
            ids.clone(),
            session.sip_instance.clone(),
            pending_security_binding,
            security_client
                .clone()
                .or_else(|| session.security_client.clone())
                .unwrap_or_default(),
            session.channel.route(),
            session.device.clone(),
            runtime.clone(),
            !normal_protected_refresh,
            session.aka_aid.clone(),
            register_policy,
            session.profile,
            session.effective_ims.clone(),
            session.visited_network_header.clone(),
            session.access_network.clone(),
            initial_authorization,
            emitted_refresh_authorization,
            security_client.clone(),
            security_verify,
            session.xfrm_worker.clone(),
        )
        .with_auth_binding(session.auth_binding.clone())
        .with_provisioning(session.provisioning.clone())
        .with_worker_binding(session.worker_binding.clone())
        .with_security_mechanism(variant.security_mechanism)
        .with_expires_seconds(refresh_expires);
        if let Err(error) = verify_mm_task_bearer(runtime, session.native_bearer.as_mut()).await {
            return lost_refresh_attempt(error);
        }
        let registration_result =
            crate::connectivity::core::register::run_register_observed_with_budget(
                &mut session.channel, &initial, &mut authenticator, &mut lease_budget,
            ).await;
        // Every emitted transaction consumes its counters even when the
        // post-response owner/material check rejects an otherwise valid 2xx.
        // Preserve only the ORIGINAL association, not pending AKA/nextnonce.
        session.next_register_cseq = advance_register_cseq(session.next_register_cseq, authenticator.last_cseq);
        if let Some(authorization) = authenticator.refresh_authorization_after_failure() {
            session.refresh_authorization = Some(authorization);
        }
        if let Err(error) = verify_mm_task_bearer(runtime, session.native_bearer.as_mut()).await {
            authenticator.rollback_security(&mut session.channel).await;
            return lost_refresh_attempt(error);
        }
        if let Err(error) = verify_ims_registration_material(&session.device, session.auth_binding.as_ref(), &session.provisioning).await {
            if let Err(failure) = &registration_result {
                session.endpoint_retries.lock().await.observe_failure(session.pcscf, &lease_budget.failure_metadata(failure), Instant::now());
                session.endpoint_retries.lock().await.pause_restart(Instant::now());
            }
            authenticator.rollback_security(&mut session.channel).await;
            return lost_refresh_attempt(CellularImsError::new(error.code()));
        }
        if registration_result.as_ref().is_ok_and(|result| result.remaining_lifetime(authenticator.expires_seconds).is_zero()) {
            authenticator.rollback_security(&mut session.channel).await;
            return lost_refresh_attempt(CellularImsError::new("ims_register_lease_expired"));
        }
        let registration = match registration_result {
            Ok(registration) => registration,
            Err(failure) => {
                log_cellular_ims_register_failure_metadata(variant, &failure, Some(&initial));
                // Roll back both sockets and selectors before any retry. A
                // challenged timeout must not leave new sockets paired with
                // old Security-Client headers or replace the old AKA state.
                authenticator.rollback_security(&mut session.channel).await;
                if let Some(authorization) = authenticator.refresh_authorization_after_failure() {
                    session.refresh_authorization = Some(authorization);
                }
                let metadata = lease_budget.failure_metadata(&failure);
                let error = map_refresh_register_failure(&failure).with_register_failure(metadata);
                let invalid_security_offer = failure.error.code() == code::SECURITY_SERVER_INVALID;
                // A SIP REGISTER with no response is retryable on this flow;
                // an RFC 5626 keepalive failure is different: the flow has
                // been proven dead and must enter flow recovery now. Retrying
                // REGISTER on a failed OutboundFlow can never repair it.
                if is_outbound_flow_failure(&failure) {
                    tracing::warn!(error = %error, "VoLTE outbound flow failed; recovering the access transport");
                    return CellularImsRefreshAttempt {
                        outcome: RegistrationRefreshResult::RebuildAccess(
                            RegistrationLossReason::AccessTransportLost,
                        ),
                        error: Some(error),
                        retry_after: None,
                    };
                }
                if metadata.kind == crate::connectivity::core::register::RegisterFailureKind::TemporaryEndpoint {
                    let decision = session.endpoint_retries.lock().await.observe_refresh_failure(
                        session.pcscf, &metadata, Instant::now(),
                        remaining_registration_lifetime(&session.registration),
                    );
                    let admission = session.endpoint_retries.lock().await.check(session.pcscf, Instant::now());
                    observe_retry_diagnostics(runtime, admission).await;
                    runtime.record_attempt(CellularImsStage::RegisterRefresh, Some(session.ip_family),
                        "failed", Some(&error), Some("temporary_endpoint_existing_binding".into())).await;
                    return live_retry::refresh_attempt(decision, error);
                }
                if metadata.kind != crate::connectivity::core::register::RegisterFailureKind::Transport
                    && metadata.retry_after != crate::connectivity::core::register::RetryAfter::Absent
                {
                    session.endpoint_retries.lock().await.observe_failure(session.pcscf, &metadata, Instant::now());
                    last_failure = Some((variant, failure));
                    break;
                }
                if is_refresh_transport_failure(&failure) || invalid_security_offer {
                    let remaining_lifetime = remaining_registration_lifetime(&session.registration);
                    let retry_after = refresh_retry_delay(
                        &session.registration,
                        RegistrationLossReason::SignalingTransportLost,
                    );
                    runtime
                        .record_attempt(
                            CellularImsStage::RegisterRefresh,
                            Some(session.ip_family),
                            "failed",
                            Some(&error),
                            Some(format!(
                                "transport_retry=existing_channel;remaining_lifetime_seconds={}",
                                remaining_lifetime.as_secs()
                            )),
                        )
                        .await;
                    if let Some(retry_after) = retry_after {
                        tracing::warn!(
                            error = %error,
                            retry_after_seconds = retry_after.as_secs(),
                            register_variant = variant.label,
                            remaining_lifetime_seconds = remaining_lifetime.as_secs(),
                            invalid_security_offer,
                            "VoLTE REGISTER refresh failed; retaining protected bearer and session"
                        );
                        return CellularImsRefreshAttempt {
                            outcome: RegistrationRefreshResult::Retry,
                            error: Some(error),
                            retry_after: Some(retry_after),
                        };
                    }
                    // The lease has actually expired. This is no longer a
                    // refresh failure while a registered binding is valid, so
                    // recovery may establish a new registration.
                    if normal_protected_refresh && authenticator.xfrm_plan.is_none() {
                        session.channel.discard_reserved_security_ports();
                    }
                    tracing::warn!(
                        error = %error,
                        register_variant = variant.label,
                        remaining_lifetime_seconds = remaining_lifetime.as_secs(),
                        "VoLTE IMS registration lease expired while refresh was unanswered"
                    );
                    return CellularImsRefreshAttempt {
                        outcome: RegistrationRefreshResult::RebuildAccess(
                            RegistrationLossReason::Expired,
                        ),
                        error: Some(error),
                        retry_after: None,
                    };
                }
                // A first protected refresh request is still the exchange's
                // Initial stage. Its ordinary 400/415/... compatibility stays
                // eligible, but new AKA, 423 provenance or Retry-After never
                // becomes permission to reopen the header ladder.
                let retry_variant = lease_budget.permits_candidate_expansion()
                    && metadata.permits_variant_fallback();
                last_failure = Some((variant, failure));
                if retry_variant {
                    continue;
                }
                break;
            }
        };
        // Server proof and nextnonce remain tentative until all response and
        // outbound checks pass. No new lease, SA or readiness is visible yet.
        let accepted_authorization = match authenticator
            .refresh_authorization_after_success(&registration.response)
        {
            Ok(authorization) => authorization,
            Err(error) => {
                authenticator.rollback_security(&mut session.channel).await;
                session.refresh_authorization = authenticator.refresh_authorization_after_failure();
                return CellularImsRefreshAttempt {
                    outcome: RegistrationRefreshResult::RebuildAccess(
                        RegistrationLossReason::AuthenticationRejected,
                    ),
                    error: Some(map_refresh_register_error(error)),
                    retry_after: None,
                };
            }
        };
        // Validate and publish the new flow BEFORE retiring its predecessor.
        // A 200 alone is not successful refresh if its own binding/negotiation
        // is missing. Never commit tentative security on that error path.
        let artifacts = match session
            .channel
            .outbound_registered(&registration.response, authenticator.expires_seconds)
        {
            Ok(artifacts) => artifacts,
            Err(error) => {
                authenticator.rollback_security(&mut session.channel).await;
                if let Some(authorization) = authenticator.refresh_authorization_after_failure() {
                    session.refresh_authorization = Some(authorization);
                }
                return CellularImsRefreshAttempt {
                    outcome: RegistrationRefreshResult::RebuildAccess(
                        RegistrationLossReason::SignalingTransportLost,
                    ),
                    error: Some(map_channel_error(error)),
                    retry_after: None,
                };
            }
        };
        let diagnostic_route = session.channel.route();
        let diagnostic_verify = session.channel.security_verify().map(str::to_owned);
        let diagnostic_digest = authenticator.emitted_authorization().map(|state| state.challenge.algorithm.clone());
        let diagnostic_rspauth = authenticator.emitted_authorization().and_then(|state| state.request_proof.as_ref())
            .and_then(|proof| proof.verify_response(&registration.response).ok()).map(|info| info.rspauth_verified());
        runtime.observe_diagnostics(|diagnostics| {
            diagnostics.signaling_route(diagnostic_route);
            diagnostics.accepted(diagnostic_route.transport, diagnostic_verify.as_deref(), diagnostic_digest.as_deref(), diagnostic_rspauth);
        }).await;
        // Only the validated final 2xx commits a tentative association and its AKA
        // state. Direct 200 refreshes discard the unneeded offer and keep the
        // exact active sockets/SAs. Retain one old protected path for delayed
        // traffic; it is released before the next registration procedure.
        if let Some(plan) = authenticator.xfrm_plan.take() {
            session.retired_xfrm_plan = session.xfrm_plan.replace(plan);
            session.security_binding = authenticator.offered_security_binding;
            session.security_client = authenticator.initial_security_client.clone();
            tracing::info!(
                port_uc = session.security_binding.port_c,
                port_us = session.security_binding.port_s,
                "VoLTE IMS challenged refresh security association committed"
            );
        }
        session.channel.commit_security();
        // Remember the shape that refreshed so later refreshes do not repeat a
        // rejected form; the session still carries the successfully bound one.
        if session.register_variant != variant {
            tracing::info!(
                label = variant.label,
                "VoLTE refresh settled on a different register variant"
            );
        }
        session.register_variant = variant;
        if let Some(authorization) = accepted_authorization {
            session.refresh_authorization = Some(authorization);
        }
        log_cellular_ims_register_success_metadata("refresh", variant, &artifacts);
        crate::connectivity::core::ims_registration_coordinator::for_line(line_id)
            .observe_response(
                crate::connectivity::core::ims_access::ImsAccess::Cellular,
                &artifacts,
            );
        let registered = RegisteredImsContext::from_artifacts(
            ImsRegistrationAccess::CellularIms,
            artifacts,
            authenticator.expires_seconds,
        ).with_received_at(registration.received_at);
        if let Some(uri) = registered.default_associated_uri() {
            session.identity.public_uri = uri.to_string();
        }
        session.registration = registered.clone();
        // A refresh can hand back a different identity set than the initial
        // register did, so republish rather than assuming the first one still holds.
        let refreshed_public_uri = session.identity.public_uri.clone();
        let refreshed_associated_uris = registered.associated_uris.clone();
        runtime
            .record_attempt(
                CellularImsStage::RegisterRefresh,
                Some(session.ip_family),
                "succeeded",
                None,
                Some(format!("cseq={}", ids.cseq)),
            )
            .await;
        let refreshed_at = now();
        if let Err(error) = database.increment_cellular_ims_refresh_stats(line_id, &refreshed_at) {
            tracing::warn!(
                line_id = %line_id,
                %error,
                "Failed to persist successful VoLTE REGISTER refresh"
            );
        }
        runtime
            .update(move |state| {
                let next_count = state.register_refresh_count.saturating_add(1);
                state.phase = CellularImsPhase::Registered;
                state.stage = CellularImsStage::Registered;
                state.last_error = None;
                state.last_register_refresh_at = Some(refreshed_at);
                state.last_tx_at = Some(now());
                state.last_rx_at = Some(now());
                state.register_refresh_count = next_count;
                state.public_uri = Some(refreshed_public_uri);
                state.associated_uris = refreshed_associated_uris;
            })
            .await;
        return CellularImsRefreshAttempt {
            outcome: RegistrationRefreshResult::Refreshed(registered),
            error: None,
            retry_after: None,
        };
    }

    if normal_protected_refresh {
        session.channel.discard_reserved_security_ports();
    }
    let (variant, failure) = last_failure.expect("at least one refresh candidate");
    let loss_reason = RegistrationLossReason::from_register_failure(&failure);
    let error = map_refresh_register_failure(&failure)
        .with_register_failure(lease_budget.failure_metadata(&failure));
    runtime
        .record_attempt(
            CellularImsStage::RegisterRefresh,
            Some(session.ip_family),
            "failed",
            Some(&error),
            Some(format!("label={}", variant.label)),
        )
        .await;
    CellularImsRefreshAttempt {
        outcome: RegistrationRefreshResult::RebuildAccess(loss_reason),
        error: Some(error),
        retry_after: refresh_retry_delay(&session.registration, loss_reason),
    }
}

fn lost_refresh_attempt(error: CellularImsError) -> CellularImsRefreshAttempt {
    CellularImsRefreshAttempt {
        outcome: RegistrationRefreshResult::RebuildAccess(
            RegistrationLossReason::AccessTransportLost,
        ),
        error: Some(error),
        retry_after: None,
    }
}

struct CellularImsRefreshAttempt {
    outcome: RegistrationRefreshResult,
    error: Option<CellularImsError>,
    retry_after: Option<Duration>,
}

async fn cleanup_live_session(live: &CellularImsLiveHandle) {
    cleanup_live_session_with_binding(live, true).await;
}

async fn cleanup_live_session_with_binding(live: &CellularImsLiveHandle, binding_current: bool) {
    let _native_observation = NativeObservationCleanupFence::new(&live.native_observation_busy);
    live.operator.set_ready(false);
    let session = live.session.lock().await.take();
    if let Some(session) = session {
        // MM profile/reporting settings are persistent, not a lease owned by
        // this SIP session. Never restore them through a reusable selector.
        // Let the unique-owner retained provider reconcile its own netdev.
        let binding_current = binding_current
            && crate::hardware::cellular::backends::is_native_selector(&session.device.modem_id);
        for plan in session
            .xfrm_plan
            .iter()
            .chain(session.retired_xfrm_plan.iter())
        {
            if session.worker_binding.is_current() {
                ipsec::uninstall_plan_in_worker(plan, &session.worker_binding).await;
            } else {
                tracing::warn!("Skipping VoLTE XFRM cleanup bound to a stale UE worker generation");
            }
        }
        // Release the device-owned session through its opaque handle. It may
        // own a private MM object, but the synthetic path is not an MM object
        // that this upper layer may disconnect by itself.
        match session.native_bearer {
            Some(native) if !binding_current => {
                native_bearer::release_unverified_native_ims_bearer(native).await
            }
            Some(native) => native_bearer::release_native_ims_bearer(native).await,
            None if session.worker_binding.is_current() => {
                super::bearer::teardown_bearer_network_in_worker(
                    &session.bearer,
                    &session.worker_binding,
                )
                .await;
            }
            None => {
                tracing::warn!(
                    interface = %session.bearer.interface,
                    "Skipping VoLTE bearer cleanup bound to a stale UE worker generation"
                );
            }
        }
        if binding_current {
            disable_pcscf_reporting(&session.device.modem_id, session.pcscf_reporting_cid).await;
            cleanup_ims_profile_lease(session.ims_profile_lease).await;
        }
    }
    if let Some(runtime) = live.supplementary_runtime() {
        runtime
            .clear_registration(ImsRegistrationAccess::CellularIms)
            .await;
    }
    cleanup_retained_failed_bearer_with_binding(live, binding_current).await;
}

async fn cleanup_retained_failed_bearer(live: &CellularImsLiveHandle) {
    cleanup_retained_failed_bearer_with_binding(live, true).await;
}

async fn cleanup_retained_failed_bearer_with_binding(
    live: &CellularImsLiveHandle,
    binding_current: bool,
) {
    let _native_observation = NativeObservationCleanupFence::new(&live.native_observation_busy);
    let Some(retained) = live.failed_bearer.lock().await.take() else {
        return;
    };
    let binding_current = binding_current
        && crate::hardware::cellular::backends::is_native_selector(&retained.modem_id);
    let elapsed = retained.retained_at.elapsed();
    if elapsed < FAILED_BEARER_MIN_RETENTION {
        tokio::time::sleep(FAILED_BEARER_MIN_RETENTION - elapsed).await;
    }
    match retained.native_bearer {
        Some(native) if !binding_current => {
            native_bearer::release_unverified_native_ims_bearer(native).await
        }
        Some(native) => native_bearer::release_native_ims_bearer(native).await,
        None if retained.worker_binding.is_current() => {
            super::bearer::teardown_bearer_network_in_worker(
                &retained.bearer,
                &retained.worker_binding,
            )
            .await;
        }
        None => {
            // The old worker process may already have been replaced.  Sending
            // cleanup through the long-lived handle would then target the new
            // generation and could flush a newly reused interface/route.
            // The retired namespace generation owns no live control channel,
            // so leave its device-scoped state to worker teardown instead.
            tracing::warn!(
                interface = %retained.bearer.interface,
                "Skipping retained VoLTE bearer network cleanup bound to a stale UE worker generation"
            );
        }
    }
    if binding_current {
        disable_pcscf_reporting(&retained.modem_id, retained.pcscf_reporting_cid).await;
        cleanup_ims_profile_lease(retained.ims_profile_lease).await;
    }
}

async fn cleanup_ims_profile_lease(lease: Option<ImsProfileLease>) {
    if let Some(lease) = lease {
        lease.cleanup().await;
    }
}

/// Only missing/unsupported/ambiguous P-CSCF on a still-verified bearer may
/// continue to configured proxies or IMS DNS. Other provider errors are fatal.
fn pcscf_observation_allows_fallback(error: &CellularImsError) -> bool {
    error.code() == code::RUNTIME_ALL_PCSCF_FAILED
}

/// A discovered owner/profile/worker change invalidates modem-wide AT cleanup.
/// Release only through the retained provider handle: a reusable modem/CID
/// selector could now refer to a replacement device or somebody else's profile.
/// The caller must leave legacy reporting/profile state untouched for explicit
/// reconciliation; the current owned-bearer path creates no temporary AT lease.
async fn cleanup_unverified_native_bearer(native_bearer: &mut Option<NativeImsBearer>) {
    tracing::warn!(
        "IMS binding is unverified; skipping modem-wide P-CSCF reporting/profile restoration"
    );
    if let Some(native) = native_bearer.take() {
        native_bearer::release_unverified_native_ims_bearer(native).await;
    }
}

/// Release an established handle on ordinary setup failure, then restore the
/// legacy context state. Known-invalid bindings must instead use the retained
/// provider-only cleanup above, without re-resolving a modem/CID selector.
async fn cleanup_pending_native_bearer(
    native_bearer: &mut Option<NativeImsBearer>,
    modem_id: &str,
    pcscf_reporting_cid: Option<u8>,
    ims_profile_lease: &mut Option<ImsProfileLease>,
) {
    if !crate::hardware::cellular::backends::is_native_selector(modem_id) {
        cleanup_unverified_native_bearer(native_bearer).await;
        // No AT profile lease is created by the retained MM path. Drop legacy
        // metadata rather than replaying writes against a replacement SIM.
        *ims_profile_lease = None;
        return;
    }
    if let Some(native) = native_bearer.take() {
        native_bearer::release_native_ims_bearer(native).await;
    }
    disable_pcscf_reporting(modem_id, pcscf_reporting_cid).await;
    cleanup_ims_profile_lease(ims_profile_lease.take()).await;
}

async fn disable_pcscf_reporting(modem: &str, cid: Option<u8>) {
    let Some(cid) = cid else {
        return;
    };
    if let Err(error) = set_pcscf_reporting(modem, cid, false).await {
        tracing::warn!(cid, error = %error, "Failed to restore IMS P-CSCF reporting state");
    }
}

struct LiveFrameContext<'a> {
    live: &'a CellularImsLiveHandle,
    line_id: &'a str,
    runtime: &'a Arc<CellularImsRuntime>,
    database: &'a Arc<Database>,
    notification_sender: &'a Arc<NotificationSender>,
    dedupe_enabled: bool,
}

enum LiveLoopInput {
    Sip(Result<Vec<u8>, ImsError>),
    Command(Box<Result<OperatorCommand, tokio::sync::broadcast::error::RecvError>>),
}

async fn handle_operator_command(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
    command: OperatorCommand,
) -> Result<(), CellularImsError> {
    let call_id = operator_command_call_id(&command).to_string();
    let initial_call = matches!(&command, OperatorCommand::StartCall { .. });
    let renegotiate = matches!(&command, OperatorCommand::Renegotiate { .. });
    let transfer = matches!(&command, OperatorCommand::TransferCall { .. });
    let connected = matches!(&command, OperatorCommand::AcceptCall { .. });
    let result = handle_operator_command_inner(live, runtime, command).await;
    if result.is_err() && initial_call {
        if result
            .as_ref()
            .is_err_and(|error| error.code() == code::CONCURRENT_CALL_LIMIT)
        {
            live.operator.send_event(OperatorEvent::Rejected {
                call_id: call_id.clone(),
                status: 486,
                diagnostic: ImsFailureDiagnostic::from_status(486),
            });
        } else {
            live.operator.send_event(OperatorEvent::Unavailable {
                call_id: call_id.clone(),
            });
        }
    }
    if result.is_err() && renegotiate {
        let mut sessions = live.session.lock().await;
        if let Some(call) = sessions
            .as_mut()
            .and_then(|session| session.voice_calls.get_mut(&call_id))
        {
            call.pending_asterisk_reinvite = false;
            call.rollback_media_update();
            call.renegotiation_deadline = None;
        }
    }
    if result.is_err() && transfer {
        let status = result
            .as_ref()
            .err()
            .map(CellularImsError::code)
            .map(|code| {
                if code.ends_with("_pending") {
                    491
                } else if code.ends_with("_unknown") || code.ends_with("_not_confirmed") {
                    481
                } else {
                    500
                }
            })
            .unwrap_or(500);
        live.operator.send_event(OperatorEvent::TransferResponse {
            call_id: call_id.clone(),
            status,
        });
    }
    if result.is_ok() && connected {
        live.operator
            .send_event(OperatorEvent::Connected { call_id });
    }
    result
}

async fn handle_operator_command_inner(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
    command: OperatorCommand,
) -> Result<(), CellularImsError> {
    let mut sessions = live.session.lock().await;
    let session = sessions
        .as_mut()
        .ok_or_else(|| CellularImsError::new(code::RUNTIME_NOT_REGISTERED))?;
    if session.reg_event.revoked && matches!(command, OperatorCommand::StartCall { .. }) {
        return Err(CellularImsError::new(code::REG_EVENT_BINDING_TERMINATED));
    }
    let frame = match command {
        OperatorCommand::StartCall {
            call_id,
            callee,
            trunk_local_ip,
            offer,
            ..
        } => {
            if session.voice_calls.contains_key(&call_id) {
                return Err(CellularImsError::new(code::VOICE_CALL_DUPLICATE));
            }
            if session.voice_calls.len() >= MAX_CONCURRENT_CALLS {
                return Err(CellularImsError::new(code::CONCURRENT_CALL_LIMIT));
            }
            if offer.video.is_some() && !live.operator.video_enabled() {
                return Err(CellularImsError::new("vilte_feature_disabled"));
            }
            let callee_uri = normalize_operator_callee(&callee, &session.identity.home_domain)?;
            let relay = bind_cellular_ims_operator_relay(
                session.channel.route().local_addr.ip(),
                trunk_local_ip,
                session.channel.interface().map(str::to_string),
                session.media_operator_creator.clone(),
            )
            .await
            .map_err(|error| {
                CellularImsError::with_detail(code::RTP_BIND_FAILED, error.to_string())
            })?;
            let operator_local = relay.operator_local_addr().map_err(|error| {
                CellularImsError::with_detail(code::RTP_LOCAL_ADDR_FAILED, error.to_string())
            })?;
            let internal_local = relay.internal_local_addr().map_err(|error| {
                CellularImsError::with_detail(code::RTP_LOCAL_ADDR_FAILED, error.to_string())
            })?;
            let (video_relay, operator_video_local, internal_video_local) = if offer.video.is_some()
            {
                let relay = bind_cellular_ims_operator_relay(
                    session.channel.route().local_addr.ip(),
                    trunk_local_ip,
                    session.channel.interface().map(str::to_string),
                    session.media_operator_creator.clone(),
                )
                .await
                .map_err(|error| {
                    CellularImsError::with_detail("vilte_rtp_bind_failed", error.to_string())
                })?;
                let operator_local = relay.operator_local_addr().map_err(|error| {
                    CellularImsError::with_detail("vilte_rtp_local_addr_failed", error.to_string())
                })?;
                let internal_local = relay.internal_local_addr().map_err(|error| {
                    CellularImsError::with_detail("vilte_rtp_local_addr_failed", error.to_string())
                })?;
                (Some(relay), Some(operator_local), Some(internal_local))
            } else {
                (None, None, None)
            };
            let body = relay_media_sdp(&offer, operator_local, operator_video_local);
            let dialog = sip::DialogIds::fresh();
            let frame = sip::build_invite(
                &session.identity,
                &session.channel.route(),
                session.registration.service_route.as_deref(),
                &dialog,
                &callee_uri,
                body.as_bytes(),
                session.channel.security_verify(),
            );
            let invite_branch = top_via_branch(&frame)
                .ok_or_else(|| CellularImsError::new(code::VOICE_INVITE_BRANCH_MISSING))?;
            session.voice_calls.insert(
                call_id,
                LiveVoiceCall {
                    direction: LiveVoiceDirection::MobileOriginated,
                    next_cseq: dialog.cseq.saturating_add(1),
                    dialog,
                    callee_uri,
                    invite_branch,
                    initial_invite: None,
                    internal_offer: offer,
                    operator_local,
                    internal_local,
                    pending_relay: Some(relay),
                    active_relay: None,
                    ip_answer_wait_armed: false,
                    operator_answered: false,
                    media_metrics: Some(live.operator.media_metrics()),
                    pending_operator_reinvite: None,
                    pending_asterisk_reinvite: false,
                    pending_video_relay: video_relay,
                    active_video_relay: None,
                    operator_video_local,
                    internal_video_local,
                    pending_media_rollback: None,
                    renegotiation_deadline: None,
                    early_answer: None,
                    transfer: None,
                    transfer_deadline: None,
                },
            );
            frame
        }
        OperatorCommand::CancelCall { call_id } => {
            let call = session
                .voice_calls
                .remove(&call_id)
                .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
            sip::build_cancel(
                &session.identity,
                &session.channel.route(),
                session.registration.service_route.as_deref(),
                &call.dialog,
                &call.callee_uri,
                &call.invite_branch,
            )
        }
        OperatorCommand::HangupCall { call_id } => {
            let call = session
                .voice_calls
                .remove(&call_id)
                .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
            if call.dialog.remote_tag.is_some() {
                sip::build_bye(
                    &session.identity,
                    &session.channel.route(),
                    session.registration.service_route.as_deref(),
                    &call.dialog,
                    &call.callee_uri,
                    call.next_cseq,
                )
            } else {
                sip::build_cancel(
                    &session.identity,
                    &session.channel.route(),
                    session.registration.service_route.as_deref(),
                    &call.dialog,
                    &call.callee_uri,
                    &call.invite_branch,
                )
            }
        }
        OperatorCommand::SendDtmf { call_id, signal } => {
            let call = session
                .voice_calls
                .get_mut(&call_id)
                .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
            let cseq = call.next_cseq;
            call.next_cseq = call.next_cseq.saturating_add(1);
            sip::build_dtmf_info(
                &session.identity,
                &session.channel.route(),
                session.registration.service_route.as_deref(),
                &call.dialog,
                &call.callee_uri,
                cseq,
                signal.digit,
                signal.duration_ms,
            )?
        }
        OperatorCommand::TransferCall { call_id, refer_to } => {
            let operator_refer_to =
                normalize_operator_callee(&refer_to, &session.identity.home_domain)?;
            let call = session
                .voice_calls
                .get_mut(&call_id)
                .ok_or_else(|| CellularImsError::new(code::TRANSFER_CALL_UNKNOWN))?;
            if !call.operator_answered || call.dialog.remote_tag.is_none() {
                return Err(CellularImsError::new(code::TRANSFER_CALL_NOT_CONFIRMED));
            }
            if call
                .transfer
                .as_ref()
                .is_some_and(|transfer| !transfer.state().is_terminal())
            {
                return Err(CellularImsError::new(code::TRANSFER_PENDING));
            }
            let cseq = call.next_cseq;
            call.next_cseq = call.next_cseq.saturating_add(1);
            let to_value = format!(
                "<{}>;tag={}",
                call.callee_uri,
                call.dialog.remote_tag.as_deref().unwrap_or_default()
            );
            let mut access_headers = vec![
                SipHeader::new("P-Access-Network-Info", sip::PANI_EUTRAN),
                SipHeader::new("User-Agent", sip::USER_AGENT),
            ];
            if let Some(value) = session.channel.security_verify() {
                access_headers.push(SipHeader::new("Security-Verify", value));
            }
            let branch = sip::new_branch();
            let frame = build_dialog_refer(
                &session.identity,
                &session.channel.route(),
                &session.registration,
                &DialogReferRequest {
                    request_uri: &call.callee_uri,
                    branch: &branch,
                    from_uri: &session.identity.public_uri,
                    from_tag: &call.dialog.local_tag,
                    to_value: &to_value,
                    call_id: &call.dialog.call_id,
                    cseq,
                    refer_to: &operator_refer_to,
                    referred_by: Some(&session.identity.public_uri),
                },
                &access_headers,
            )
            .map_err(|error| {
                CellularImsError::with_detail(code::TRANSFER_REQUEST_INVALID, error.to_string())
            })?;
            call.transfer = Some(DialogTransfer::for_refer_cseq(cseq));
            call.transfer_deadline = Some(Instant::now() + REFER_RESPONSE_TIMEOUT);
            frame
        }
        OperatorCommand::Renegotiate {
            call_id,
            trunk_local_ip,
            offer,
        } => {
            if offer.video.is_some() && !live.operator.video_enabled() {
                return Err(CellularImsError::new("vilte_feature_disabled"));
            }
            let operator_ip = session.channel.route().local_addr.ip();
            let pending = bind_cellular_ims_operator_relay(
                operator_ip,
                trunk_local_ip,
                session.channel.interface().map(str::to_string),
                session.media_operator_creator.clone(),
            )
            .await
            .map_err(|error| {
                CellularImsError::with_detail(code::RTP_BIND_FAILED, error.to_string())
            })?;
            let operator_local = pending.operator_local_addr().map_err(|error| {
                CellularImsError::with_detail(code::RTP_LOCAL_ADDR_FAILED, error.to_string())
            })?;
            let internal_local = pending.internal_local_addr().map_err(|error| {
                CellularImsError::with_detail(code::RTP_LOCAL_ADDR_FAILED, error.to_string())
            })?;
            let (video_relay, operator_video_local, internal_video_local) = if offer.video.is_some()
            {
                let relay = bind_cellular_ims_operator_relay(
                    operator_ip,
                    trunk_local_ip,
                    session.channel.interface().map(str::to_string),
                    session.media_operator_creator.clone(),
                )
                .await
                .map_err(|error| {
                    CellularImsError::with_detail("vilte_rtp_bind_failed", error.to_string())
                })?;
                let operator_local = relay.operator_local_addr().map_err(|error| {
                    CellularImsError::with_detail("vilte_rtp_local_addr_failed", error.to_string())
                })?;
                let internal_local = relay.internal_local_addr().map_err(|error| {
                    CellularImsError::with_detail("vilte_rtp_local_addr_failed", error.to_string())
                })?;
                (Some(relay), Some(operator_local), Some(internal_local))
            } else {
                (None, None, None)
            };
            let call = session
                .voice_calls
                .get_mut(&call_id)
                .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
            if call.pending_operator_reinvite.is_some() || call.pending_asterisk_reinvite {
                return Err(CellularImsError::new(code::VOICE_REINVITE_PENDING));
            }
            call.dialog.cseq = call.next_cseq;
            call.next_cseq = call.next_cseq.saturating_add(1);
            call.stage_media_update(
                offer.clone(),
                pending,
                operator_local,
                internal_local,
                video_relay,
                operator_video_local,
                internal_video_local,
            );
            call.pending_asterisk_reinvite = true;
            call.renegotiation_deadline = Some(Instant::now() + REINVITE_TIMEOUT);
            let body = relay_media_sdp(&offer, call.operator_local, call.operator_video_local);
            sip::build_reinvite(
                &session.identity,
                &session.channel.route(),
                session.registration.service_route.as_deref(),
                &call.dialog,
                &call.callee_uri,
                body.as_bytes(),
                session.channel.security_verify(),
            )
        }
        OperatorCommand::AcceptRenegotiation { call_id, body } => {
            let call = session
                .voice_calls
                .get_mut(&call_id)
                .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
            let answer = prepare_incoming_media(call, &body)?;
            let request = call
                .pending_operator_reinvite
                .take()
                .ok_or_else(|| CellularImsError::new(code::VOICE_REINVITE_NOT_PENDING))?;
            call.commit_media_update();
            call.renegotiation_deadline = None;
            let contact = ims_contact(&session.identity, &session.channel.route());
            sip::build_response(
                &request,
                200,
                "OK",
                Some(&call.dialog.local_tag),
                Some(&contact),
                Some(answer.as_bytes()),
            )
        }
        OperatorCommand::RejectRenegotiation { call_id, status } => {
            let call = session
                .voice_calls
                .get_mut(&call_id)
                .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
            let request = call
                .pending_operator_reinvite
                .take()
                .ok_or_else(|| CellularImsError::new(code::VOICE_REINVITE_NOT_PENDING))?;
            call.rollback_media_update();
            call.renegotiation_deadline = None;
            sip::build_response(
                &request,
                status,
                ims_reason(status),
                Some(&call.dialog.local_tag),
                None,
                None,
            )
        }
        OperatorCommand::ReportProvisional {
            call_id,
            status,
            body,
        } => {
            let (request, local_tag, answer) = {
                let call = session
                    .voice_calls
                    .get_mut(&call_id)
                    .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
                if call.direction != LiveVoiceDirection::MobileTerminated {
                    return Err(CellularImsError::new(code::VOICE_DIRECTION_MISMATCH));
                }
                if call.operator_answered {
                    return Ok(());
                }
                let request = call
                    .initial_invite
                    .clone()
                    .ok_or_else(|| CellularImsError::new(code::VOICE_INITIAL_INVITE_MISSING))?;
                let local_tag = call.dialog.local_tag.clone();
                let answer = body
                    .as_deref()
                    .map(|body| prepare_incoming_media(call, body))
                    .transpose();
                (request, local_tag, answer)
            };
            match answer {
                Ok(answer) => sip::build_response(
                    &request,
                    status,
                    ims_reason(status),
                    Some(&local_tag),
                    None,
                    answer.as_deref().map(str::as_bytes),
                ),
                Err(error) => {
                    session.voice_calls.remove(&call_id);
                    live.operator.send_event(OperatorEvent::Cancelled {
                        call_id: call_id.clone(),
                    });
                    tracing::warn!(error = %error, "Rejected unusable Asterisk early media");
                    sip::build_response(
                        &request,
                        488,
                        "Not Acceptable Here",
                        Some(&local_tag),
                        None,
                        None,
                    )
                }
            }
        }
        OperatorCommand::AcceptCall { call_id, body } => {
            let contact = ims_contact(&session.identity, &session.channel.route());
            let (request, local_tag, operator_answered, answer) = {
                let call = session
                    .voice_calls
                    .get_mut(&call_id)
                    .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
                if call.direction != LiveVoiceDirection::MobileTerminated {
                    return Err(CellularImsError::new(code::VOICE_DIRECTION_MISMATCH));
                }
                let request = call
                    .initial_invite
                    .clone()
                    .ok_or_else(|| CellularImsError::new(code::VOICE_INITIAL_INVITE_MISSING))?;
                let local_tag = call.dialog.local_tag.clone();
                let operator_answered = call.operator_answered;
                let answer = prepare_incoming_media(call, &body);
                (request, local_tag, operator_answered, answer)
            };
            match answer {
                Ok(_) if operator_answered => return Ok(()),
                Ok(answer) => sip::build_response(
                    &request,
                    200,
                    "OK",
                    Some(&local_tag),
                    Some(&contact),
                    Some(answer.as_bytes()),
                ),
                Err(error) => {
                    let call = session.voice_calls.remove(&call_id);
                    live.operator.send_event(OperatorEvent::Ended {
                        call_id: call_id.clone(),
                    });
                    tracing::warn!(error = %error, "Rejected unusable Asterisk answer");
                    if operator_answered {
                        let call =
                            call.ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
                        sip::build_bye(
                            &session.identity,
                            &session.channel.route(),
                            session.registration.service_route.as_deref(),
                            &call.dialog,
                            &call.callee_uri,
                            call.next_cseq,
                        )
                    } else {
                        sip::build_response(
                            &request,
                            488,
                            "Not Acceptable Here",
                            Some(&local_tag),
                            None,
                            None,
                        )
                    }
                }
            }
        }
        OperatorCommand::RejectCall { call_id, status } => {
            let call = session
                .voice_calls
                .remove(&call_id)
                .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
            if call.direction != LiveVoiceDirection::MobileTerminated {
                return Err(CellularImsError::new(code::VOICE_DIRECTION_MISMATCH));
            }
            if call.operator_answered {
                sip::build_bye(
                    &session.identity,
                    &session.channel.route(),
                    session.registration.service_route.as_deref(),
                    &call.dialog,
                    &call.callee_uri,
                    call.next_cseq,
                )
            } else {
                let request = call
                    .initial_invite
                    .as_deref()
                    .ok_or_else(|| CellularImsError::new(code::VOICE_INITIAL_INVITE_MISSING))?;
                sip::build_response(
                    request,
                    status,
                    ims_reason(status),
                    Some(&call.dialog.local_tag),
                    None,
                    None,
                )
            }
        }
    };
    session
        .channel
        .send_sip(&frame)
        .await
        .map_err(map_channel_error)?;
    runtime.update(|state| state.last_tx_at = Some(now())).await;
    Ok(())
}

fn operator_command_call_id(command: &OperatorCommand) -> &str {
    match command {
        OperatorCommand::StartCall { call_id, .. }
        | OperatorCommand::CancelCall { call_id }
        | OperatorCommand::HangupCall { call_id }
        | OperatorCommand::Renegotiate { call_id, .. }
        | OperatorCommand::AcceptRenegotiation { call_id, .. }
        | OperatorCommand::RejectRenegotiation { call_id, .. }
        | OperatorCommand::ReportProvisional { call_id, .. }
        | OperatorCommand::AcceptCall { call_id, .. }
        | OperatorCommand::RejectCall { call_id, .. }
        | OperatorCommand::SendDtmf { call_id, .. }
        | OperatorCommand::TransferCall { call_id, .. } => call_id,
    }
}

fn normalize_operator_callee(callee: &str, home_domain: &str) -> Result<String, CellularImsError> {
    let user = crate::connectivity::core::voice::normalize_ims_dial_user(callee)
        .map_err(|_| CellularImsError::new(code::VOICE_CALLEE_INVALID))?;
    Ok(format!("sip:{user}@{home_domain};user=phone"))
}

fn top_via_branch(frame: &[u8]) -> Option<String> {
    let via = sip::header_value(frame, "Via")?;
    via.split(';').find_map(|parameter| {
        parameter
            .trim()
            .strip_prefix("branch=")
            .map(ToOwned::to_owned)
    })
}

fn relay_audio_sdp(
    description: &SdpAudioDescription,
    dtmf: Option<&RtpTelephoneEvent>,
    local: SocketAddr,
) -> String {
    let mut audio = description.clone();
    audio.connection_addr = local.ip().to_string();
    audio.addr_type = if local.is_ipv4() {
        SdpAddrType::Ip4
    } else {
        SdpAddrType::Ip6
    };
    audio.media_port = local.port();
    let base = audio.to_sdp();
    let Some(dtmf) = dtmf else {
        return base;
    };
    let mut output = String::new();
    for line in base.lines() {
        if line.starts_with("m=audio ") {
            output.push_str(line);
            output.push(' ');
            output.push_str(&dtmf.payload_type.to_string());
            output.push_str("\r\n");
            continue;
        }
        if line.starts_with("a=send") || line == "a=recvonly" || line == "a=inactive" {
            output.push_str(&format!(
                "a=rtpmap:{} telephone-event/{}\r\n",
                dtmf.payload_type, dtmf.clock_rate
            ));
            if let Some(events) = dtmf.events.as_deref() {
                output.push_str(&format!("a=fmtp:{} {events}\r\n", dtmf.payload_type));
            }
        }
        output.push_str(line);
        output.push_str("\r\n");
    }
    output
}

fn relay_media_sdp(
    offer: &MediaOffer,
    audio_local: SocketAddr,
    video_local: Option<SocketAddr>,
) -> String {
    let mut audio = offer.audio.clone();
    audio.direction = audio.direction.for_peer();
    let mut output = relay_audio_sdp(&audio, offer.dtmf.rtp_event.as_ref(), audio_local);
    if let (Some(video), Some(local)) = (offer.video.as_ref(), video_local) {
        let mut description = video.description.clone();
        description.direction = description.direction.for_peer();
        description.media_port = local.port();
        description.connection_addr = Some(local.ip().to_string());
        description.addr_type = Some(if local.is_ipv4() {
            SdpAddrType::Ip4
        } else {
            SdpAddrType::Ip6
        });
        output.push_str(&description.media_lines());
    }
    output
}

async fn handle_operator_sip_frame(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
    frame: &[u8],
) -> Result<bool, CellularImsError> {
    let observed_call = if let Some(ims_id) = sip::header_value(frame, "Call-ID") {
        live.session.lock().await.as_ref().and_then(|session| {
            session
                .voice_calls
                .iter()
                .find(|(_, call)| call.dialog.call_id == ims_id)
                .map(|(id, _)| id.clone())
        })
    } else {
        None
    };
    let result = handle_operator_sip_frame_inner(live, runtime, frame).await;
    if result.is_err() {
        if let Some(call_id) = observed_call {
            live.operator.send_event(OperatorEvent::Observation {
                call_id,
                fact: VoiceCallObservation::LocalFailure,
            });
        }
    }
    result
}

async fn handle_operator_sip_frame_inner(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
    frame: &[u8],
) -> Result<bool, CellularImsError> {
    // An inbound INVITE left no trace until it had already been accepted, so a
    // terminating call that we dropped on a missing Call-ID, an absent session
    // or a local gate was indistinguishable from one the network never
    // delivered. Log arrival first, then the outcome, so MT diagnosis can tell
    // "no call reached us" from "a call reached us and we refused it".
    let inbound_invite = sip::is_request(frame, "INVITE");
    if inbound_invite {
        tracing::info!(
            call_id = ?sip::header_value(frame, "Call-ID"),
            from = ?sip::header_value(frame, "From"),
            has_sdp = !sip::sip_body(frame).is_empty(),
            "VoLTE inbound INVITE received on the IMS leg"
        );
    }
    let Some(ims_call_id) = sip::header_value(frame, "Call-ID") else {
        if inbound_invite {
            tracing::warn!("VoLTE inbound INVITE dropped: no Call-ID header");
        }
        return Ok(false);
    };
    let mut sessions = live.session.lock().await;
    let Some(session) = sessions.as_mut() else {
        if inbound_invite {
            tracing::warn!(
                call_id = %ims_call_id,
                "VoLTE inbound INVITE dropped: no live IMS session"
            );
        }
        return Ok(false);
    };
    let Some(trunk_call_id) = session
        .voice_calls
        .iter()
        .find(|(_, call)| call.dialog.call_id == ims_call_id)
        .map(|(call_id, _)| call_id.clone())
    else {
        if sip::is_request(frame, "INVITE") {
            return begin_incoming_operator_call(live, runtime, session, frame, ims_call_id).await;
        }
        return Ok(false);
    };

    if sip::is_request(frame, "NOTIFY")
        && sip::header_value(frame, "Event").is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|event| event.trim().eq_ignore_ascii_case("refer"))
        })
    {
        let parsed = parse_refer_notify(frame);
        let accepted = parsed.as_ref().is_ok_and(|notification| {
            session
                .voice_calls
                .get_mut(&trunk_call_id)
                .is_some_and(|call| {
                    call.transfer
                        .as_mut()
                        .is_some_and(|transfer| transfer.on_notify(notification).is_ok())
                })
        });
        let (status, reason) = if accepted {
            (200, "OK")
        } else if parsed.is_err() {
            (400, "Bad Request")
        } else {
            (481, "Call/Transaction Does Not Exist")
        };
        let response = sip::build_response(frame, status, reason, None, None, None);
        session
            .channel
            .send_sip(&response)
            .await
            .map_err(map_channel_error)?;
        if accepted {
            live.operator.send_event(OperatorEvent::TransferNotify {
                call_id: trunk_call_id,
                notification: parsed.expect("accepted REFER notification must be parsed"),
            });
        }
        runtime.update(|state| state.last_tx_at = Some(now())).await;
        return Ok(true);
    }

    if sip::is_request(frame, "INVITE") {
        let Some(trunk_local_ip) = live.operator.trunk_local_ip() else {
            send_incoming_rejection(session, runtime, frame, 480).await?;
            return Ok(true);
        };
        if !live.operator.is_available() {
            send_incoming_rejection(session, runtime, frame, 480).await?;
            return Ok(true);
        }
        if session.voice_calls.get(&trunk_call_id).is_some_and(|call| {
            call.pending_operator_reinvite.is_some() || call.pending_asterisk_reinvite
        }) {
            send_incoming_rejection(session, runtime, frame, 491).await?;
            return Ok(true);
        }
        let operator_audio = parse_audio_sdp(sip::sip_body(frame)).map_err(|error| {
            CellularImsError::with_detail(code::VOICE_SDP_INVALID, error.to_string())
        })?;
        let operator_remote = media_socket_addr(&operator_audio)?;
        ensure_operator_sdp_routes(
            &session.bearer,
            &session.worker_binding,
            sip::sip_body(frame),
        )
        .await?;
        let operator_video = parse_video_sdp(sip::sip_body(frame))
            .ok()
            .and_then(|description| {
                media_endpoint_for_video(&operator_audio, &description)
                    .ok()
                    .map(|endpoint| VideoOffer {
                        description,
                        endpoint,
                    })
            });
        if operator_video.is_some() && !live.operator.video_enabled() {
            send_incoming_rejection(session, runtime, frame, 488).await?;
            return Ok(true);
        }
        let pending = bind_cellular_ims_operator_relay(
            session.channel.route().local_addr.ip(),
            trunk_local_ip,
            session.channel.interface().map(str::to_string),
            session.media_operator_creator.clone(),
        )
        .await
        .map_err(|error| CellularImsError::with_detail(code::RTP_BIND_FAILED, error.to_string()))?;
        let operator_local = pending.operator_local_addr().map_err(|error| {
            CellularImsError::with_detail(code::RTP_LOCAL_ADDR_FAILED, error.to_string())
        })?;
        let internal_local = pending.internal_local_addr().map_err(|error| {
            CellularImsError::with_detail(code::RTP_LOCAL_ADDR_FAILED, error.to_string())
        })?;
        let (video_relay, operator_video_local, internal_video_local) = if operator_video.is_some()
        {
            let relay = bind_cellular_ims_operator_relay(
                session.channel.route().local_addr.ip(),
                trunk_local_ip,
                session.channel.interface().map(str::to_string),
                session.media_operator_creator.clone(),
            )
            .await
            .map_err(|error| {
                CellularImsError::with_detail("vilte_rtp_bind_failed", error.to_string())
            })?;
            let operator_local = relay.operator_local_addr().map_err(|error| {
                CellularImsError::with_detail("vilte_rtp_local_addr_failed", error.to_string())
            })?;
            let internal_local = relay.internal_local_addr().map_err(|error| {
                CellularImsError::with_detail("vilte_rtp_local_addr_failed", error.to_string())
            })?;
            (Some(relay), Some(operator_local), Some(internal_local))
        } else {
            (None, None, None)
        };
        let operator_dtmf = parse_rtp_telephone_event(sip::sip_body(frame));
        let offer = MediaOffer {
            audio: operator_audio,
            audio_endpoint: operator_remote,
            video: operator_video,
            dtmf: DtmfCapabilities {
                preferred: if operator_dtmf.is_some() {
                    DtmfSource::RtpEvent
                } else {
                    DtmfSource::SipInfo
                },
                rtp_event: operator_dtmf,
                sip_info: true,
            },
        };
        let trunk_offer = relay_media_sdp(&offer, internal_local, internal_video_local);
        let call = session
            .voice_calls
            .get_mut(&trunk_call_id)
            .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
        call.pending_operator_reinvite = Some(frame.to_vec());
        call.stage_media_update(
            offer,
            pending,
            operator_local,
            internal_local,
            video_relay,
            operator_video_local,
            internal_video_local,
        );
        call.renegotiation_deadline = Some(Instant::now() + REINVITE_TIMEOUT);
        let trying = sip::build_response(
            frame,
            100,
            "Trying",
            Some(&call.dialog.local_tag),
            None,
            None,
        );
        session
            .channel
            .send_sip(&trying)
            .await
            .map_err(map_channel_error)?;
        live.operator.send_event(OperatorEvent::Renegotiate {
            call_id: trunk_call_id,
            body: trunk_offer.into_bytes(),
        });
        runtime.update(|state| state.last_tx_at = Some(now())).await;
        return Ok(true);
    }

    if sip::is_request(frame, "CANCEL") {
        if session
            .voice_calls
            .get(&trunk_call_id)
            .is_some_and(|call| call.operator_answered)
        {
            let completed = sip::build_response(
                frame,
                481,
                "Call/Transaction Does Not Exist",
                None,
                None,
                None,
            );
            session
                .channel
                .send_sip(&completed)
                .await
                .map_err(map_channel_error)?;
            runtime.update(|state| state.last_tx_at = Some(now())).await;
            return Ok(true);
        }
        let call = session
            .voice_calls
            .remove(&trunk_call_id)
            .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
        if call.direction != LiveVoiceDirection::MobileTerminated {
            return Ok(false);
        }
        let ok = sip::build_response(frame, 200, "OK", None, None, None);
        session
            .channel
            .send_sip(&ok)
            .await
            .map_err(map_channel_error)?;
        if let Some(invite) = call.initial_invite.as_deref() {
            let terminated = sip::build_response(
                invite,
                487,
                "Request Terminated",
                Some(&call.dialog.local_tag),
                None,
                None,
            );
            session
                .channel
                .send_sip(&terminated)
                .await
                .map_err(map_channel_error)?;
        }
        live.operator.send_event(OperatorEvent::Cancelled {
            call_id: trunk_call_id,
        });
        runtime.update(|state| state.last_tx_at = Some(now())).await;
        return Ok(true);
    }

    if sip::is_request(frame, "BYE") {
        let call = session.voice_calls.get(&trunk_call_id);
        tracing::info!(
            ims_call_id = %ims_call_id,
            trunk_call_id = %trunk_call_id,
            operator_reinvite_pending = call.is_some_and(|call| call.pending_operator_reinvite.is_some()),
            asterisk_reinvite_pending = call.is_some_and(|call| call.pending_asterisk_reinvite),
            "Received operator BYE for VoLTE call"
        );
        let response = sip::build_response(frame, 200, "OK", None, None, None);
        session
            .channel
            .send_sip(&response)
            .await
            .map_err(map_channel_error)?;
        session.voice_calls.remove(&trunk_call_id);
        live.operator.send_event(OperatorEvent::Observation {
            call_id: trunk_call_id.clone(),
            fact: VoiceCallObservation::RemoteEnded,
        });
        live.operator.send_event(OperatorEvent::Ended {
            call_id: trunk_call_id,
        });
        runtime.update(|state| state.last_tx_at = Some(now())).await;
        return Ok(true);
    }
    if sip::is_request(frame, "INFO") {
        let response = sip::build_response(frame, 200, "OK", None, None, None);
        session
            .channel
            .send_sip(&response)
            .await
            .map_err(map_channel_error)?;
        if let Some(signal) = crate::services::trunk::bridge::parse_operator_dtmf_info(frame) {
            live.operator.send_event(OperatorEvent::Dtmf {
                call_id: trunk_call_id,
                signal,
            });
        }
        runtime.update(|state| state.last_tx_at = Some(now())).await;
        return Ok(true);
    }
    if frame.starts_with(b"SIP/2.0 ") {
        let status = sip::parse_status(frame)?;
        let method = sip::header_value(frame, "CSeq")
            .and_then(|value| value.split_whitespace().nth(1).map(str::to_string));
        if method
            .as_deref()
            .is_some_and(|method| method.eq_ignore_ascii_case("REFER"))
        {
            let call = session
                .voice_calls
                .get_mut(&trunk_call_id)
                .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
            let transfer = call
                .transfer
                .as_mut()
                .ok_or_else(|| CellularImsError::new(code::TRANSFER_NOT_PENDING))?;
            transfer.on_refer_response(status).map_err(|error| {
                CellularImsError::with_detail(code::TRANSFER_RESPONSE_INVALID, error.to_string())
            })?;
            if status >= 200 {
                call.transfer_deadline = None;
            }
            live.operator.send_event(OperatorEvent::TransferResponse {
                call_id: trunk_call_id,
                status,
            });
            return Ok(true);
        }
        if method.as_deref() != Some("INVITE") {
            return Ok(true);
        }
        let is_asterisk_reinvite = session
            .voice_calls
            .get(&trunk_call_id)
            .is_some_and(|call| call.pending_asterisk_reinvite);
        if (100..200).contains(&status) {
            if is_asterisk_reinvite {
                live.operator.send_event(OperatorEvent::Provisional {
                    call_id: trunk_call_id,
                    status,
                    body: None,
                });
                return Ok(true);
            }
            let identity = session.identity.clone();
            let route = session.channel.route();
            if !sip::sip_body(frame).is_empty() {
                ensure_operator_sdp_routes(
                    &session.bearer,
                    &session.worker_binding,
                    sip::sip_body(frame),
                )
                .await?;
            }
            let delayed_ip_connect =
                live.operator.ip_connect_mode() == TrunkIpConnectMode::FirstRtp;
            let (body, prack, first_operator_rtp) = {
                let call = session
                    .voice_calls
                    .get_mut(&trunk_call_id)
                    .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
                if let Some(tag) = response_to_tag(frame) {
                    call.dialog.set_remote_tag(tag);
                }
                let body = if sip::sip_body(frame).is_empty() {
                    None
                } else {
                    let answer = prepare_operator_media(call, sip::sip_body(frame))?;
                    // Retain the early answer so a final 200 OK without SDP can
                    // reuse it instead of being rejected as unusable media.
                    call.early_answer = Some(answer.clone());
                    Some(answer)
                };
                let first_operator_rtp = delayed_ip_connect
                    .then(|| arm_first_rtp_ip_answer(call))
                    .flatten();
                let reliable = sip::header_value(frame, "Require")
                    .is_some_and(|value| value.split(',').any(|item| item.trim() == "100rel"));
                let prack = if reliable {
                    let rseq = sip::header_value(frame, "RSeq")
                        .and_then(|value| value.trim().parse::<u32>().ok())
                        .ok_or_else(|| CellularImsError::new(code::VOICE_RSEQ_MISSING))?;
                    let cseq = call.next_cseq;
                    call.next_cseq = call.next_cseq.saturating_add(1);
                    Some(sip::build_prack(
                        &identity,
                        &route,
                        session.registration.service_route.as_deref(),
                        &call.dialog,
                        &call.callee_uri,
                        cseq,
                        rseq,
                        call.dialog.cseq,
                    ))
                } else {
                    None
                };
                (body, prack, first_operator_rtp)
            };
            if let Some(prack) = prack {
                session
                    .channel
                    .send_sip(&prack)
                    .await
                    .map_err(map_channel_error)?;
                runtime.update(|state| state.last_tx_at = Some(now())).await;
            }
            if status == 180 {
                live.operator.send_event(OperatorEvent::Observation {
                    call_id: trunk_call_id.clone(),
                    fact: VoiceCallObservation::RemoteRinging,
                });
            }
            live.operator.send_event(OperatorEvent::Provisional {
                call_id: trunk_call_id.clone(),
                status,
                body: body.clone().map(String::into_bytes),
            });
            if let (Some(answer), Some(first_operator_rtp)) = (body, first_operator_rtp) {
                spawn_first_rtp_ip_answer(
                    live.operator.clone(),
                    trunk_call_id,
                    answer.into_bytes(),
                    first_operator_rtp,
                );
            }
            return Ok(true);
        }
        if (200..300).contains(&status) {
            let identity = session.identity.clone();
            let route = session.channel.route();
            if !sip::sip_body(frame).is_empty() {
                ensure_operator_sdp_routes(
                    &session.bearer,
                    &session.worker_binding,
                    sip::sip_body(frame),
                )
                .await?;
            }
            let immediate_ip_connect =
                live.operator.ip_connect_mode() == TrunkIpConnectMode::GsmAnswer;
            let (ack, answer, first_operator_rtp) = {
                let call = session
                    .voice_calls
                    .get_mut(&trunk_call_id)
                    .ok_or_else(|| CellularImsError::new(code::VOICE_CALL_UNKNOWN))?;
                let tag = response_to_tag(frame)
                    .ok_or_else(|| CellularImsError::new(code::VOICE_REMOTE_TAG_MISSING))?;
                call.dialog.set_remote_tag(tag);
                let answer = prepare_final_operator_media(call, sip::sip_body(frame));
                let first_operator_rtp =
                    if !is_asterisk_reinvite && !immediate_ip_connect && answer.is_ok() {
                        arm_first_rtp_ip_answer(call)
                    } else {
                        None
                    };
                call.pending_asterisk_reinvite = false;
                call.operator_answered = true;
                if answer.is_ok() {
                    call.commit_media_update();
                }
                // The early answer only applies to the INVITE it was negotiated
                // for; drop it so a later re-INVITE cannot reuse a stale SDP.
                call.early_answer = None;
                call.renegotiation_deadline = None;
                let ack = sip::build_ack(
                    &identity,
                    &route,
                    session.registration.service_route.as_deref(),
                    &call.dialog,
                    &call.callee_uri,
                );
                (ack, answer, first_operator_rtp)
            };
            session
                .channel
                .send_sip(&ack)
                .await
                .map_err(map_channel_error)?;
            runtime.update(|state| state.last_tx_at = Some(now())).await;
            if !is_asterisk_reinvite && answer.is_ok() {
                live.operator.send_event(OperatorEvent::Observation {
                    call_id: trunk_call_id.clone(),
                    fact: VoiceCallObservation::RemoteAnswered,
                });
            }
            match answer {
                Ok(answer) if immediate_ip_connect || is_asterisk_reinvite => {
                    live.operator.send_event(OperatorEvent::Answered {
                        call_id: trunk_call_id,
                        body: answer.into_bytes(),
                    });
                }
                Ok(answer) => {
                    if let Some(first_operator_rtp) = first_operator_rtp {
                        spawn_first_rtp_ip_answer(
                            live.operator.clone(),
                            trunk_call_id,
                            answer.into_bytes(),
                            first_operator_rtp,
                        );
                    }
                }
                Err(error) => {
                    let bye = session.voice_calls.get(&trunk_call_id).map(|call| {
                        sip::build_bye(
                            &identity,
                            &route,
                            session.registration.service_route.as_deref(),
                            &call.dialog,
                            &call.callee_uri,
                            call.next_cseq,
                        )
                    });
                    if let Some(bye) = bye {
                        session
                            .channel
                            .send_sip(&bye)
                            .await
                            .map_err(map_channel_error)?;
                    }
                    session.voice_calls.remove(&trunk_call_id);
                    live.operator.send_event(OperatorEvent::Rejected {
                        call_id: trunk_call_id,
                        status: 488,
                        diagnostic: ImsFailureDiagnostic::from_status(488),
                    });
                    tracing::warn!(error = %error, "Rejected IMS answer with unusable media");
                }
            }
            return Ok(true);
        }
        if is_asterisk_reinvite {
            if let Some(call) = session.voice_calls.get_mut(&trunk_call_id) {
                call.pending_asterisk_reinvite = false;
                call.rollback_media_update();
                call.renegotiation_deadline = None;
            }
        } else {
            session.voice_calls.remove(&trunk_call_id);
        }
        live.operator.send_event(OperatorEvent::Rejected {
            call_id: trunk_call_id,
            status,
            diagnostic: ImsFailureDiagnostic::from_response(frame)
                .unwrap_or_else(|_| ImsFailureDiagnostic::from_status(status))
                .for_initial_invite(!is_asterisk_reinvite),
        });
        return Ok(true);
    }
    Ok(false)
}

async fn begin_incoming_operator_call(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
    session: &mut CellularImsLiveSession,
    frame: &[u8],
    ims_call_id: String,
) -> Result<bool, CellularImsError> {
    if !live.operator.incoming_call_allowed() {
        send_incoming_rejection(session, runtime, frame, 480).await?;
        return Ok(true);
    }
    let Some(trunk_local_ip) = live.operator.trunk_local_ip() else {
        send_incoming_rejection(session, runtime, frame, 480).await?;
        return Ok(true);
    };
    if !live.operator.is_available() {
        send_incoming_rejection(session, runtime, frame, 480).await?;
        return Ok(true);
    }
    if session.voice_calls.len() >= MAX_CONCURRENT_CALLS {
        send_incoming_rejection(session, runtime, frame, 486).await?;
        return Ok(true);
    }
    let operator_audio = match parse_audio_sdp(sip::sip_body(frame)) {
        Ok(audio) => audio,
        Err(_) => {
            send_incoming_rejection(session, runtime, frame, 488).await?;
            return Ok(true);
        }
    };
    let operator_remote = match media_socket_addr(&operator_audio) {
        Ok(remote) => remote,
        Err(_) => {
            send_incoming_rejection(session, runtime, frame, 488).await?;
            return Ok(true);
        }
    };
    let operator_video = parse_video_sdp(sip::sip_body(frame))
        .ok()
        .and_then(|description| {
            media_endpoint_for_video(&operator_audio, &description)
                .ok()
                .map(|endpoint| VideoOffer {
                    description,
                    endpoint,
                })
        });
    ensure_operator_media_routes(
        &session.bearer,
        &session.worker_binding,
        operator_remote,
        operator_video.as_ref(),
    )
    .await?;
    if operator_video.is_some() && !live.operator.video_enabled() {
        send_incoming_rejection(session, runtime, frame, 488).await?;
        return Ok(true);
    }
    let Some(from_uri) = sip::sip_header_uri(frame, "From") else {
        send_incoming_rejection(session, runtime, frame, 400).await?;
        return Ok(true);
    };
    let caller = crate::connectivity::core::supplementary::resolve_caller_identity(frame)
        .uri
        .as_deref()
        .map(normalize_incoming_caller)
        .unwrap_or_else(|| "sip:anonymous@anonymous.invalid".to_string());
    let remote_target = sip::sip_header_uri(frame, "Contact").unwrap_or(from_uri);
    let Some(remote_tag) =
        sip::header_value(frame, "From").and_then(|value| sip_parameter(&value, "tag"))
    else {
        send_incoming_rejection(session, runtime, frame, 400).await?;
        return Ok(true);
    };
    let Some(invite_cseq) = sip::header_value(frame, "CSeq")
        .and_then(|value| value.split_whitespace().next()?.parse::<u32>().ok())
    else {
        send_incoming_rejection(session, runtime, frame, 400).await?;
        return Ok(true);
    };
    let relay = match bind_cellular_ims_operator_relay(
        session.channel.route().local_addr.ip(),
        trunk_local_ip,
        session.channel.interface().map(str::to_string),
        session.media_operator_creator.clone(),
    )
    .await
    {
        Ok(relay) => relay,
        Err(error) => {
            tracing::warn!(error = %error, "Unable to allocate MT RTP relay");
            send_incoming_rejection(session, runtime, frame, 500).await?;
            return Ok(true);
        }
    };
    let operator_local = relay.operator_local_addr().map_err(|error| {
        CellularImsError::with_detail(code::RTP_LOCAL_ADDR_FAILED, error.to_string())
    })?;
    let internal_local = relay.internal_local_addr().map_err(|error| {
        CellularImsError::with_detail(code::RTP_LOCAL_ADDR_FAILED, error.to_string())
    })?;
    let (video_relay, operator_video_local, internal_video_local) = if operator_video.is_some() {
        let relay = bind_cellular_ims_operator_relay(
            session.channel.route().local_addr.ip(),
            trunk_local_ip,
            session.channel.interface().map(str::to_string),
            session.media_operator_creator.clone(),
        )
        .await
        .map_err(|error| {
            CellularImsError::with_detail("vilte_rtp_bind_failed", error.to_string())
        })?;
        let operator_local = relay.operator_local_addr().map_err(|error| {
            CellularImsError::with_detail("vilte_rtp_local_addr_failed", error.to_string())
        })?;
        let internal_local = relay.internal_local_addr().map_err(|error| {
            CellularImsError::with_detail("vilte_rtp_local_addr_failed", error.to_string())
        })?;
        (Some(relay), Some(operator_local), Some(internal_local))
    } else {
        (None, None, None)
    };
    let operator_dtmf = parse_rtp_telephone_event(sip::sip_body(frame));
    let media_offer = MediaOffer {
        audio: operator_audio.clone(),
        audio_endpoint: operator_remote,
        video: operator_video,
        dtmf: DtmfCapabilities {
            preferred: if operator_dtmf.is_some() {
                DtmfSource::RtpEvent
            } else {
                DtmfSource::SipInfo
            },
            rtp_event: operator_dtmf.clone(),
            sip_info: true,
        },
    };
    let trunk_offer = relay_media_sdp(&media_offer, internal_local, internal_video_local);
    let dialog = sip::DialogIds {
        call_id: ims_call_id.clone(),
        local_tag: sip::hex_token(8),
        remote_tag: Some(remote_tag),
        cseq: invite_cseq,
    };
    let trying = sip::build_response(frame, 100, "Trying", Some(&dialog.local_tag), None, None);
    session
        .channel
        .send_sip(&trying)
        .await
        .map_err(map_channel_error)?;
    // Media preparation and 100 Trying can await; recheck the cost gate before
    // any 200 OK, not after forwarding an already-answered call to the router.
    if !live.operator.incoming_call_allowed() {
        send_incoming_rejection(session, runtime, frame, 480).await?;
        return Ok(true);
    }
    let operator_answered = live.operator.may_auto_answer_incoming();
    if operator_answered {
        let contact = ims_contact(&session.identity, &session.channel.route());
        let answer = relay_media_sdp(&media_offer, operator_local, operator_video_local);
        let accepted = sip::build_response(
            frame,
            200,
            "OK",
            Some(&dialog.local_tag),
            Some(&contact),
            Some(answer.as_bytes()),
        );
        session
            .channel
            .send_sip(&accepted)
            .await
            .map_err(map_channel_error)?;
    }
    session.voice_calls.insert(
        ims_call_id.clone(),
        LiveVoiceCall {
            direction: LiveVoiceDirection::MobileTerminated,
            dialog,
            callee_uri: remote_target,
            invite_branch: String::new(),
            initial_invite: Some(frame.to_vec()),
            internal_offer: media_offer,
            operator_local,
            internal_local,
            pending_relay: Some(relay),
            active_relay: None,
            ip_answer_wait_armed: false,
            operator_answered,
            next_cseq: 1,
            media_metrics: Some(live.operator.media_metrics()),
            pending_operator_reinvite: None,
            pending_asterisk_reinvite: false,
            pending_video_relay: video_relay,
            active_video_relay: None,
            operator_video_local,
            internal_video_local,
            pending_media_rollback: None,
            renegotiation_deadline: None,
            early_answer: None,
            transfer: None,
            transfer_deadline: None,
        },
    );
    live.operator.send_event(OperatorEvent::Incoming {
        call_id: ims_call_id,
        caller,
        body: trunk_offer.into_bytes(),
    });
    runtime.update(|state| state.last_tx_at = Some(now())).await;
    Ok(true)
}

async fn send_incoming_rejection(
    session: &mut CellularImsLiveSession,
    runtime: &Arc<CellularImsRuntime>,
    frame: &[u8],
    status: u16,
) -> Result<(), CellularImsError> {
    // Every MT-call rejection used to be silent, which made "the call never
    // arrived" and "we rejected the call" indistinguishable from the journal:
    // an INVITE could be answered 480/486/488 without leaving a single line.
    // Diagnosing MT delivery needs to tell those two apart.
    tracing::warn!(
        status,
        reason = ims_reason(status),
        is_invite = sip::is_request(frame, "INVITE"),
        call_id = ?sip::header_value(frame, "Call-ID"),
        "VoLTE MT call rejected locally"
    );
    let response = sip::build_response(frame, status, ims_reason(status), None, None, None);
    session
        .channel
        .send_sip(&response)
        .await
        .map_err(map_channel_error)?;
    runtime.update(|state| state.last_tx_at = Some(now())).await;
    Ok(())
}

fn sip_parameter(value: &str, expected: &str) -> Option<String> {
    value.split(';').skip(1).find_map(|parameter| {
        let (name, value) = parameter.trim().split_once('=')?;
        name.eq_ignore_ascii_case(expected)
            .then(|| value.trim().trim_matches('"').to_string())
    })
}

fn normalize_incoming_caller(caller: &str) -> String {
    if let Some(number) = caller.strip_prefix("tel:") {
        format!("sip:{number}@simadmin")
    } else if let Some(uri) = caller.strip_prefix("sips:") {
        format!("sip:{uri}")
    } else {
        caller.to_string()
    }
}

fn prepare_operator_media(
    call: &mut LiveVoiceCall,
    body: &[u8],
) -> Result<String, CellularImsError> {
    let operator_audio = parse_audio_sdp(body).map_err(|error| {
        CellularImsError::with_detail(code::VOICE_SDP_INVALID, error.to_string())
    })?;
    let operator_remote = media_socket_addr(&operator_audio)?;
    let mut internal_answer = operator_audio.clone();
    internal_answer.direction = operator_audio.direction.for_peer();
    internal_answer.codecs = operator_audio
        .codecs
        .iter()
        .filter_map(|operator_codec| {
            call.internal_offer
                .audio
                .find_matching_codec(operator_codec)
                .cloned()
        })
        .collect();
    if internal_answer.codecs.is_empty() {
        return Err(CellularImsError::new(code::VOICE_NO_COMMON_CODEC));
    }
    let operator_dtmf = parse_rtp_telephone_event(body);
    let internal_dtmf = call.internal_offer.dtmf.rtp_event.as_ref();
    let mut mappings = operator_audio
        .codecs
        .iter()
        .filter_map(|operator_codec| {
            let internal = call
                .internal_offer
                .audio
                .find_matching_codec(operator_codec)?;
            (operator_codec.payload_type != internal.payload_type).then_some(PayloadTypeMapping {
                operator: operator_codec.payload_type,
                internal: internal.payload_type,
            })
        })
        .collect::<Vec<_>>();
    if let (Some(operator), Some(internal)) = (operator_dtmf.as_ref(), internal_dtmf) {
        if operator.payload_type != internal.payload_type {
            mappings.push(PayloadTypeMapping {
                operator: operator.payload_type,
                internal: internal.payload_type,
            });
        }
    }
    if call.active_relay.is_none() || call.pending_relay.is_some() {
        let pending = call
            .pending_relay
            .take()
            .ok_or_else(|| CellularImsError::new(code::RTP_RELAY_MISSING))?;
        let policy = MediaRelayPolicy::from_directions(
            operator_audio.direction,
            call.internal_offer.audio.direction,
        );
        call.active_relay = Some(pending.activate_with_metrics_and_policy(
            operator_remote,
            call.internal_offer.audio_endpoint,
            mappings,
            policy,
            call.media_metrics.clone(),
        ));
    }
    let mut answer = relay_audio_sdp(&internal_answer, internal_dtmf, call.internal_local);
    if let (Some(internal_video), Ok(operator_video), Some(_), Some(internal_local)) = (
        call.internal_offer.video.as_ref(),
        parse_video_sdp(body),
        call.operator_video_local,
        call.internal_video_local,
    ) {
        if operator_video.is_rejected() {
            call.pending_video_relay = None;
            call.active_video_relay = None;
            answer.push_str(&internal_video.description.rejected_answer().media_lines());
        } else {
            negotiate_video(&internal_video.description, &operator_video).map_err(|error| {
                CellularImsError::with_detail("vilte_video_negotiation_failed", error.to_string())
            })?;
            let operator_remote = media_endpoint_for_video(&operator_audio, &operator_video)?;
            if call.active_video_relay.is_none() || call.pending_video_relay.is_some() {
                let pending = call
                    .pending_video_relay
                    .take()
                    .ok_or_else(|| CellularImsError::new("vilte_rtp_relay_missing"))?;
                let mappings = (operator_video.payload_type
                    != internal_video.description.payload_type)
                    .then_some(PayloadTypeMapping {
                        operator: operator_video.payload_type,
                        internal: internal_video.description.payload_type,
                    });
                call.active_video_relay = Some(pending.activate_with_metrics(
                    operator_remote,
                    internal_video.endpoint,
                    mappings,
                    call.media_metrics.clone(),
                ));
            }
            let mut trunk_video = operator_video;
            trunk_video.direction = trunk_video.direction.for_peer();
            trunk_video.media_port = internal_local.port();
            trunk_video.connection_addr = Some(internal_local.ip().to_string());
            trunk_video.addr_type = Some(if internal_local.is_ipv4() {
                SdpAddrType::Ip4
            } else {
                SdpAddrType::Ip6
            });
            answer.push_str(&trunk_video.media_lines());
        }
    } else {
        call.pending_video_relay = None;
        call.active_video_relay = None;
        if let Some(internal_video) = call.internal_offer.video.as_ref() {
            answer.push_str(&internal_video.description.rejected_answer().media_lines());
        }
    }
    Ok(answer)
}

fn prepare_final_operator_media(
    call: &mut LiveVoiceCall,
    body: &[u8],
) -> Result<String, CellularImsError> {
    if body.is_empty() {
        return call.early_answer.clone().ok_or_else(|| {
            CellularImsError::with_detail(code::VOICE_SDP_INVALID, "voice_sdp_empty".to_string())
        });
    }
    prepare_operator_media(call, body)
}

async fn ensure_operator_sdp_routes(
    bearer: &BearerConnection,
    worker: &UeWorkerBinding,
    body: &[u8],
) -> Result<(), CellularImsError> {
    let audio = parse_audio_sdp(body).map_err(|error| {
        CellularImsError::with_detail(code::VOICE_SDP_INVALID, error.to_string())
    })?;
    let audio_remote = media_socket_addr(&audio)?;
    let video = parse_video_sdp(body).ok().and_then(|description| {
        let endpoint = media_endpoint_for_video(&audio, &description).ok()?;
        Some(VideoOffer {
            description,
            endpoint,
        })
    });
    ensure_operator_media_routes(bearer, worker, audio_remote, video.as_ref()).await
}

async fn ensure_operator_media_routes(
    bearer: &BearerConnection,
    worker: &UeWorkerBinding,
    audio: SocketAddr,
    video: Option<&VideoOffer>,
) -> Result<(), CellularImsError> {
    route_media_host_in_worker(bearer, audio.ip(), worker).await?;
    if let Some(video) = video {
        route_media_host_in_worker(bearer, video.endpoint.ip(), worker).await?;
    }
    Ok(())
}

fn arm_first_rtp_ip_answer(call: &mut LiveVoiceCall) -> Option<tokio::sync::watch::Receiver<bool>> {
    if call.ip_answer_wait_armed {
        return None;
    }
    let first_operator_rtp = call.active_relay.as_ref()?.subscribe_first_operator_rtp();
    call.ip_answer_wait_armed = true;
    Some(first_operator_rtp)
}

fn spawn_first_rtp_ip_answer(
    operator: OperatorLink,
    call_id: String,
    body: Vec<u8>,
    mut first_operator_rtp: tokio::sync::watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        while !*first_operator_rtp.borrow() {
            if first_operator_rtp.changed().await.is_err() {
                return;
            }
        }
        operator.send_event(OperatorEvent::Answered { call_id, body });
    });
}

/// Translate Asterisk's answer for an MT call back into the payload numbers
/// and relay address advertised on the operator IMS dialog.
fn prepare_incoming_media(
    call: &mut LiveVoiceCall,
    body: &[u8],
) -> Result<String, CellularImsError> {
    let internal_audio = parse_audio_sdp(body).map_err(|error| {
        CellularImsError::with_detail(code::VOICE_SDP_INVALID, error.to_string())
    })?;
    let internal_remote = media_socket_addr(&internal_audio)?;
    let mut operator_answer = call.internal_offer.audio.clone();
    operator_answer.direction = internal_audio.direction.for_peer();
    operator_answer.codecs = call
        .internal_offer
        .audio
        .codecs
        .iter()
        .filter(|operator| internal_audio.find_matching_codec(operator).is_some())
        .cloned()
        .collect();
    if operator_answer.codecs.is_empty() {
        return Err(CellularImsError::new(code::VOICE_NO_COMMON_CODEC));
    }
    let operator_dtmf = call.internal_offer.dtmf.rtp_event.as_ref();
    let internal_dtmf = parse_rtp_telephone_event(body);
    let mut mappings = operator_answer
        .codecs
        .iter()
        .filter_map(|operator| {
            let internal = internal_audio.find_matching_codec(operator)?;
            (operator.payload_type != internal.payload_type).then_some(PayloadTypeMapping {
                operator: operator.payload_type,
                internal: internal.payload_type,
            })
        })
        .collect::<Vec<_>>();
    if let (Some(operator), Some(internal)) = (operator_dtmf, internal_dtmf.as_ref()) {
        if operator.payload_type != internal.payload_type {
            mappings.push(PayloadTypeMapping {
                operator: operator.payload_type,
                internal: internal.payload_type,
            });
        }
    }
    if call.active_relay.is_none() || call.pending_relay.is_some() {
        let pending = call
            .pending_relay
            .take()
            .ok_or_else(|| CellularImsError::new(code::RTP_RELAY_MISSING))?;
        let policy = MediaRelayPolicy::from_directions(
            call.internal_offer.audio.direction,
            internal_audio.direction,
        );
        call.active_relay = Some(pending.activate_with_metrics_and_policy(
            call.internal_offer.audio_endpoint,
            internal_remote,
            mappings,
            policy,
            call.media_metrics.clone(),
        ));
    }
    let mut answer = relay_audio_sdp(&operator_answer, operator_dtmf, call.operator_local);
    if let (Some(operator_video), Ok(internal_video), Some(operator_local)) = (
        call.internal_offer.video.as_ref(),
        parse_video_sdp(body),
        call.operator_video_local,
    ) {
        if internal_video.is_rejected() {
            call.pending_video_relay = None;
            call.active_video_relay = None;
            answer.push_str(&operator_video.description.rejected_answer().media_lines());
        } else {
            negotiate_video(&operator_video.description, &internal_video).map_err(|error| {
                CellularImsError::with_detail("vilte_video_negotiation_failed", error.to_string())
            })?;
            let internal_remote = media_endpoint_for_video(&internal_audio, &internal_video)?;
            if call.active_video_relay.is_none() || call.pending_video_relay.is_some() {
                let pending = call
                    .pending_video_relay
                    .take()
                    .ok_or_else(|| CellularImsError::new("vilte_rtp_relay_missing"))?;
                let mappings = (operator_video.description.payload_type
                    != internal_video.payload_type)
                    .then_some(PayloadTypeMapping {
                        operator: operator_video.description.payload_type,
                        internal: internal_video.payload_type,
                    });
                call.active_video_relay = Some(pending.activate_with_metrics(
                    operator_video.endpoint,
                    internal_remote,
                    mappings,
                    call.media_metrics.clone(),
                ));
            }
            let mut ims_video = operator_video.description.clone();
            ims_video.direction = internal_video.direction.for_peer();
            ims_video.media_port = operator_local.port();
            ims_video.connection_addr = Some(operator_local.ip().to_string());
            ims_video.addr_type = Some(if operator_local.is_ipv4() {
                SdpAddrType::Ip4
            } else {
                SdpAddrType::Ip6
            });
            answer.push_str(&ims_video.media_lines());
        }
    } else {
        call.pending_video_relay = None;
        call.active_video_relay = None;
        if let Some(operator_video) = call.internal_offer.video.as_ref() {
            answer.push_str(&operator_video.description.rejected_answer().media_lines());
        }
    }
    Ok(answer)
}

fn media_endpoint_for_video(
    audio: &SdpAudioDescription,
    video: &VideoMediaDescription,
) -> Result<SocketAddr, CellularImsError> {
    let ip = video
        .connection_addr
        .as_deref()
        .unwrap_or(&audio.connection_addr)
        .parse::<IpAddr>()
        .map_err(|_| CellularImsError::new("vilte_video_address_invalid"))?;
    if video.media_port == 0 {
        return Err(CellularImsError::new("vilte_video_port_invalid"));
    }
    Ok(SocketAddr::new(ip, video.media_port))
}

fn ims_contact(identity: &ImsIdentity, route: &ImsRoute) -> String {
    format!(
        "sip:{}@{}:{};transport={}",
        identity.contact_user,
        sip::sip_host(route.local_addr.ip()),
        route.local_addr.port(),
        route.transport.as_param(),
    )
}

fn ims_reason(status: u16) -> &'static str {
    match status {
        100 => "Trying",
        180 => "Ringing",
        183 => "Session Progress",
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        408 => "Request Timeout",
        480 => "Temporarily Unavailable",
        486 => "Busy Here",
        487 => "Request Terminated",
        488 => "Not Acceptable Here",
        491 => "Request Pending",
        500 => "Server Internal Error",
        603 => "Decline",
        _ => "Call Failed",
    }
}

fn media_socket_addr(audio: &SdpAudioDescription) -> Result<SocketAddr, CellularImsError> {
    let ip = audio
        .connection_addr
        .parse::<IpAddr>()
        .map_err(|_| CellularImsError::new(code::VOICE_MEDIA_ADDRESS_INVALID))?;
    if audio.media_port == 0 {
        return Err(CellularImsError::new(code::VOICE_MEDIA_PORT_INVALID));
    }
    Ok(SocketAddr::new(ip, audio.media_port))
}

fn response_to_tag(frame: &[u8]) -> Option<String> {
    sip::header_value(frame, "To")?
        .split(';')
        .find_map(|parameter| parameter.trim().strip_prefix("tag=").map(ToOwned::to_owned))
}

async fn handle_live_frame(
    context: LiveFrameContext<'_>,
    reassembler: &mut MtReassembler,
    frame: &[u8],
) -> Result<(), CellularImsError> {
    let LiveFrameContext {
        live,
        line_id,
        runtime,
        database,
        notification_sender,
        dedupe_enabled,
    } = context;
    if live_reg_event::on_frame(live, runtime, frame).await? { return Ok(()); }
    let reject_new = {
        let sessions = live.session.lock().await;
        sessions.as_ref().is_some_and(|session| session.reg_event.revoked &&
            (sip::is_request(frame, "MESSAGE") || (sip::is_request(frame, "INVITE") &&
                !sip::header_value(frame, "Call-ID").is_some_and(|id| session.voice_calls.contains_key(&id)))))
    };
    if reject_new {
        let response = sip::build_response(frame, 480, "Temporarily Unavailable", None, None, None);
        send_live_frame(live, runtime, &response).await?;
        return Ok(());
    }
    if handle_cellular_ims_mwi_frame(live, runtime, frame).await? {
        return Ok(());
    }
    if handle_operator_sip_frame(live, runtime, frame).await? {
        return Ok(());
    }
    if !sip::is_request(frame, "MESSAGE") {
        if let Ok(sip_status) = sip::parse_status(frame) {
            tracing::debug!(sip_status, "VoLTE protected SIP response received");
            return Ok(());
        }
        let (status, reason) = if sip::is_request(frame, "INVITE") {
            (480, "Temporarily Unavailable")
        } else {
            (200, "OK")
        };
        let response = sip::build_response(frame, status, reason, None, None, None);
        send_live_frame(live, runtime, &response).await?;
        return Ok(());
    }

    // Complete the SIP transaction before parsing/storing the RP-DATA.
    let response = sip::build_response(frame, 200, "OK", None, None, None);
    send_live_frame(live, runtime, &response).await?;

    let deliver = crate::connectivity::core::sms_codec::parse_mt_rp_data(sip::sip_body(frame))
        .map_err(|_| CellularImsError::new(code::MT_RP_DATA_INVALID))?;
    let rp_ack_body =
        crate::connectivity::core::sms_codec::build_network_rp_ack(deliver.rp_message_reference);
    let rp_ack = {
        let sessions = live.session.lock().await;
        let session = sessions
            .as_ref()
            .ok_or_else(|| CellularImsError::new(code::RUNTIME_NOT_REGISTERED))?;
        sip::build_rp_ack(
            &session.identity,
            &session.channel.route(),
            session.registration.service_route.as_deref(),
            frame,
            &rp_ack_body,
            &session.identity.public_uri,
            session.channel.security_verify(),
        )
    };
    send_live_frame(live, runtime, &rp_ack).await?;
    tracing::info!(
        originator_len = deliver.originator.len(),
        body_bytes = sip::sip_body(frame).len(),
        "VoLTE MT SMS received and RP-ACK submitted"
    );

    match reassembler.ingest_deliver(deliver) {
        MtIngest::Complete(message) => {
            if dedupe_enabled {
                let fingerprint = crate::services::orchestrator::message_fingerprint(
                    &crate::services::orchestrator::MessageFingerprintInput {
                        service_center_timestamp: &message.service_center_timestamp,
                        originator: &message.originator,
                        text: &message.text,
                        segment_reference: None,
                        segment_sequence: 1,
                        segment_total: 1,
                    },
                );
                let claimed = database
                    .claim_sms_dedup(line_id, &fingerprint, TRANSPORT_TAG)
                    .map_err(|error| {
                        CellularImsError::with_detail(code::SMS_DB_FAILED, error.to_string())
                    })?;
                if !claimed {
                    runtime.update(|state| state.duplicate_count += 1).await;
                    return Ok(());
                }
            }
            if database
                .sms_exists_by_pdu_for_line(line_id, &message.dedup_marker)
                .map_err(|error| {
                    CellularImsError::with_detail(code::SMS_DB_FAILED, error.to_string())
                })?
            {
                runtime.update(|state| state.duplicate_count += 1).await;
                return Ok(());
            }
            let timestamp = if message.service_center_timestamp.trim().is_empty() {
                crate::platform::db::utc_sms_now_string()
            } else {
                message.service_center_timestamp.clone()
            };
            let id = database
                .insert_sms_at_with_transport_for_line(
                    "incoming",
                    &message.originator,
                    &message.text,
                    &timestamp,
                    "received",
                    Some(&message.dedup_marker),
                    TRANSPORT_TAG,
                    Some(line_id),
                )
                .map_err(|error| {
                    CellularImsError::with_detail(code::SMS_DB_FAILED, error.to_string())
                })?;
            runtime.update(|state| state.received_count += 1).await;
            let sms = SmsMessage {
                id,
                direction: "incoming".to_string(),
                phone_number: message.originator,
                content: message.text,
                timestamp,
                status: "received".to_string(),
                pdu: Some(message.dedup_marker),
                transport: TRANSPORT_TAG.to_string(),
                line_id: Some(line_id.to_string()),
            };
            let _ = live.mt_sms.send(sms.clone());
            let notification_sender = Arc::clone(notification_sender);
            tokio::spawn(async move {
                let _ = notification_sender.forward_sms(&sms).await;
            });
            tracing::info!(segment_total = message.segment_total, "Stored VoLTE MT SMS");
        }
        MtIngest::Buffered {
            reference,
            have,
            total,
        } => {
            tracing::debug!(
                reference,
                have,
                total,
                "Buffered VoLTE MT multipart segment"
            );
        }
        MtIngest::ParseError => return Err(CellularImsError::new(code::MT_RP_DATA_INVALID)),
    }
    Ok(())
}

async fn handle_cellular_ims_mwi_frame(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
    frame: &[u8],
) -> Result<bool, CellularImsError> {
    let active_call_id = {
        let sessions = live.session.lock().await;
        sessions.as_ref().and_then(|session| {
            session
                .mwi_subscription
                .as_ref()
                .map(|subscription| subscription.ids.call_id.clone())
        })
    };
    match classify_mwi_frame(frame, active_call_id.as_deref()) {
        MwiIncomingFrame::Notify {
            response_status,
            summary,
        } => {
            let reason = if response_status == 200 {
                "OK"
            } else {
                "Call/Transaction Does Not Exist"
            };
            let response = sip::build_response(frame, response_status, reason, None, None, None);
            send_live_frame(live, runtime, &response).await?;
            if let (Some(supplementary), Some(summary)) = (live.supplementary_runtime(), summary) {
                match summary {
                    Ok(summary) => {
                        supplementary
                            .update_message_waiting(ImsRegistrationAccess::CellularIms, summary)
                            .await;
                    }
                    Err(error) => {
                        supplementary
                            .fail_mwi_subscription(ImsRegistrationAccess::CellularIms, error.code())
                            .await;
                    }
                }
            }
            Ok(true)
        }
        MwiIncomingFrame::SubscribeResponse { status, to_tag } => {
            let Some(supplementary) = live.supplementary_runtime() else {
                return Ok(true);
            };
            match status {
                Ok(200..=299) => {
                    if let Some(tag) = to_tag {
                        let mut sessions = live.session.lock().await;
                        if let Some(subscription) = sessions
                            .as_mut()
                            .and_then(|session| session.mwi_subscription.as_mut())
                        {
                            subscription.ids.to_tag = Some(tag);
                        }
                    }
                    supplementary
                        .mark_mwi_subscribed(ImsRegistrationAccess::CellularIms)
                        .await;
                }
                Ok(401 | 407) => {
                    if let Err(error) =
                        retry_cellular_ims_mwi_subscription_with_aka(live, frame).await
                    {
                        supplementary
                            .fail_mwi_subscription(ImsRegistrationAccess::CellularIms, error.code())
                            .await;
                    }
                }
                Ok(_) | Err(_) => {
                    supplementary
                        .fail_mwi_subscription(
                            ImsRegistrationAccess::CellularIms,
                            "mwi_subscribe_rejected",
                        )
                        .await;
                }
            }
            Ok(true)
        }
        MwiIncomingFrame::Other => Ok(false),
    }
}

async fn retry_cellular_ims_mwi_subscription_with_aka(
    live: &CellularImsLiveHandle,
    challenge_frame: &[u8],
) -> Result<(), CellularImsError> {
    let (device, aid, auth_binding, identity, route, registration, profile, security_verify) = {
        let sessions = live.session.lock().await;
        let session = sessions
            .as_ref()
            .ok_or_else(|| CellularImsError::new("mwi_subscription_missing"))?;
        let subscription = session
            .mwi_subscription
            .as_ref()
            .ok_or_else(|| CellularImsError::new("mwi_subscription_missing"))?;
        if subscription.authenticated {
            return Err(CellularImsError::new(
                "mwi_subscribe_authentication_rejected",
            ));
        }
        (
            session.device.clone(),
            session.aka_aid.clone(),
            session.auth_binding.clone(),
            session.identity.clone(),
            session.channel.route(),
            session.registration.clone(),
            session.profile,
            session.channel.security_verify().map(str::to_string),
        )
    };
    let challenge = parse_digest_challenge(challenge_frame)?;
    let aka_challenge = digest_aka::decode_aka_nonce(&challenge.nonce)?;
    verify_ims_card_binding(&device, auth_binding.as_ref()).await
        .map_err(|_| CellularImsError::new("ims_uicc_binding_changed"))?;
    let auth_device = device.clone();
    let aka = tokio::task::spawn_blocking(move || {
        identity::run_usim_aka(
            QMI_PROXY_SOCKET,
            &device.qmi_device,
            device.uim_slot,
            &aid,
            &aka_challenge.rand,
            &aka_challenge.autn,
            2,
            Duration::from_secs(5),
            Duration::from_millis(300),
        )
    })
    .await
    .map_err(|_| CellularImsError::new(code::USIM_AKA_FAILED))??;
    verify_ims_card_binding(&auth_device, auth_binding.as_ref()).await
        .map_err(|_| CellularImsError::new("ims_uicc_binding_changed"))?;
    let cnonce = sip::hex_token(8);
    let digest_uri = identity.public_uri.as_str();
    let authorization = if let Some(auts) = aka.auts.as_deref() {
        crate::connectivity::core::digest_aka::build_resync_authorization_header_with_digest(
            &challenge,
            &identity.private_user,
            digest_uri,
            auts,
            challenge.qop.as_ref().map(|_| cnonce.as_str()),
            challenge.qop.as_ref().map(|_| "00000001"),
        )
    } else {
        let response = digest_aka::compute_aka_response(
            &identity.private_user,
            &challenge.realm,
            &aka,
            &challenge.algorithm,
            "SUBSCRIBE",
            digest_uri,
            &challenge.nonce,
            challenge.qop.as_deref(),
            &cnonce,
            "00000001",
        )?;
        digest_aka::build_authorization_header(
            &challenge,
            &identity.private_user,
            digest_uri,
            &response,
            &cnonce,
            "00000001",
        )
    };
    let (header_name, header_value) = authorization
        .split_once(':')
        .ok_or_else(|| CellularImsError::new("mwi_authorization_header_invalid"))?;

    let mut sessions = live.session.lock().await;
    let session = sessions
        .as_mut()
        .ok_or_else(|| CellularImsError::new("mwi_subscription_missing"))?;
    let subscription = session
        .mwi_subscription
        .as_mut()
        .ok_or_else(|| CellularImsError::new("mwi_subscription_missing"))?;
    if subscription.authenticated {
        return Err(CellularImsError::new(
            "mwi_subscribe_authentication_rejected",
        ));
    }
    subscription.ids.branch = sip::new_branch();
    subscription.ids.cseq = subscription.ids.cseq.saturating_add(1);
    let mut access_headers = vec![
        SipHeader::new("P-Access-Network-Info", sip::PANI_EUTRAN),
        SipHeader::new(header_name.trim(), header_value.trim()),
    ];
    if let Some(value) = security_verify {
        access_headers.push(SipHeader::new("Security-Verify", value));
    }
    let request = build_mwi_subscribe(
        &identity,
        &route,
        &registration,
        &subscription.ids,
        MWI_SUBSCRIBE_EXPIRES_SECONDS,
        profile.ims.user_agent,
        &access_headers,
    );
    session
        .channel
        .send_sip(&request)
        .await
        .map_err(map_channel_error)?;
    subscription.authenticated = true;
    Ok(())
}

async fn send_live_frame(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
    frame: &[u8],
) -> Result<(), CellularImsError> {
    let mut sessions = live.session.lock().await;
    let session = sessions
        .as_mut()
        .ok_or_else(|| CellularImsError::new(code::RUNTIME_NOT_REGISTERED))?;
    session
        .channel
        .send_sip(frame)
        .await
        .map_err(map_channel_error)?;
    runtime.update(|state| state.last_tx_at = Some(now())).await;
    Ok(())
}

pub async fn send_live_sms_for_line(
    live: &CellularImsLiveHandle,
    runtime: &Arc<CellularImsRuntime>,
    recipient: &str,
    text: &str,
    service_center: &str,
) -> Result<CellularImsSmsSendResult, CellularImsError> {
    if !runtime.status().await.registered {
        return Err(CellularImsError::new(code::RUNTIME_NOT_REGISTERED));
    }
    if service_center.trim().is_empty() {
        return Err(CellularImsError::new(code::SMSC_MISSING));
    }
    let submissions = crate::connectivity::modems::ims::cellular_ims::sms::build_mo_submissions(
        recipient,
        text,
        service_center,
    )
    .map_err(|error| CellularImsError::with_detail(code::SMS_ENCODE_FAILED, error.to_string()))?;
    let first = submissions
        .first()
        .ok_or_else(|| CellularImsError::new(code::SMS_ENCODE_FAILED))?;
    let message_id = first.message_id.clone();
    let trace_id = first.trace_id.clone();
    let part_count = submissions.len();
    let mut sip_statuses = Vec::with_capacity(part_count);

    for submission in submissions {
        let mut sessions = live.session.lock().await;
        let session = sessions
            .as_mut()
            .ok_or_else(|| CellularImsError::new(code::RUNTIME_NOT_REGISTERED))?;
        if session.reg_event.revoked { return Err(CellularImsError::new(code::REG_EVENT_BINDING_TERMINATED)); }
        let (service_center_uri, recipient_uri) =
            mo_sms_uris(recipient, service_center, &session.identity.home_domain)?;
        let frame = sip::build_sms_message(
            &session.identity,
            &session.channel.route(),
            session.registration.service_route.as_deref(),
            &service_center_uri,
            &recipient_uri,
            &submission.body,
            session.channel.security_verify(),
        );
        session
            .channel
            .send_sip(&frame)
            .await
            .map_err(map_channel_error)?;
        runtime.update(|state| state.last_tx_at = Some(now())).await;
        let response = session
            .channel
            .recv_sip(Duration::from_secs(10))
            .await
            .map_err(map_channel_error)?;
        let sip_status = sip::parse_status(&response)?;
        runtime.update(|state| state.last_rx_at = Some(now())).await;
        if !(200..300).contains(&sip_status) {
            tracing::warn!(
                sip_status,
                reason = ?sip::header_value(&response, "Reason"),
                warning = ?sip::header_value(&response, "Warning"),
                service_route_present = session.registration.service_route.is_some(),
                "VoLTE MO SMS SIP MESSAGE rejected"
            );
            return Err(CellularImsError::with_detail(
                code::SMS_MESSAGE_REJECTED,
                sip_status.to_string(),
            ));
        }
        sip_statuses.push(sip_status);
    }
    runtime.update(|state| state.sent_count += 1).await;
    Ok(CellularImsSmsSendResult {
        message_id,
        trace_id,
        part_count,
        sip_statuses,
    })
}

fn register_service_route(response: &[u8]) -> Option<String> {
    RegisterArtifacts::parse(response).service_route
}

/// Return the network-selected default public user identity from REGISTER.
/// P-Associated-URI is an ordered list (possibly repeated across header lines),
/// so the first supported URI is the default identity for later requests.
fn register_associated_uri(response: &[u8]) -> Option<String> {
    RegisterArtifacts::parse(response)
        .default_associated_uri()
        .map(str::to_string)
}

fn mo_sms_uris(
    recipient: &str,
    service_center: &str,
    domain: &str,
) -> Result<(String, String), CellularImsError> {
    Ok((
        phone_uri(service_center, domain)?,
        phone_uri(recipient, domain)?,
    ))
}

fn phone_uri(number: &str, domain: &str) -> Result<String, CellularImsError> {
    let number = number.trim();
    if number.is_empty()
        || !number.chars().enumerate().all(|(index, character)| {
            character.is_ascii_digit() || (index == 0 && character == '+')
        })
    {
        return Err(CellularImsError::new(code::PHONE_URI_INVALID));
    }
    Ok(format!("sip:{number}@{domain};user=phone"))
}

fn parse_digest_challenge(frame: &[u8]) -> Result<digest_aka::DigestChallenge, CellularImsError> {
    let www_values = sip::header_values(frame, "WWW-Authenticate");
    let proxy_values = sip::header_values(frame, "Proxy-Authenticate");
    // The VoLTE path currently has no plain-Digest credential implementation:
    // it always derives the proof from a USIM AKA run. Do not select MD5 until
    // such a carrier-gated implementation exists on this access leg.
    digest_aka::select_digest_challenge(&www_values, &proxy_values, false)
}

async fn load_device_identity(
    device: &CellularImsDeviceBinding,
    runtime: &CellularImsRuntime,
    profile_store: &ProfileStore,
    profile_candidate: &ImsProfileCandidate,
    sim_override: &SimOverride,
    expected_mm_sim: Option<&(String, u8)>,
) -> Result<DeviceIdentity, CellularImsError> {
    let auth_binding = uicc_ims::capture_card_binding(&device.qmi_device, device.uim_slot, &device.modem_id)
        .await.map_err(CellularImsError::new)?;
    let modem = command_output(
        "mmcli",
        &["-m", device.modem_id.as_str(), "--output-keyvalue"],
    )
    .await?;
    // ModemManager can expose the modem before its SIM object path is ready.
    // Do not fail the whole IMS startup at that point: AT+CIMI and the cached
    // SIM properties are valid identity sources while the object settles.
    let sim_path =
        key_value(&modem, "modem.generic.sim").filter(|value| !value.is_empty() && value != "/");
    let sim = if let Some(path) = sim_path.as_deref() {
        match command_output("mmcli", &["-i", path, "--output-keyvalue"]).await {
            Ok(output) => output,
            Err(error) => {
                tracing::warn!(error = %error, sim_path = path, "ModemManager SIM object is not readable yet; continuing with modem identity");
                String::new()
            }
        }
    } else {
        tracing::warn!(
            "ModemManager has no SIM object path yet; continuing with AT identity probes"
        );
        String::new()
    };
    if let Some((expected, slot)) = expected_mm_sim {
        let observed = key_value(&sim, "sim.properties.iccid")
            .map(|value| crate::platform::utils::normalize_iccid(&value));
        if observed.as_deref() != Some(expected.as_str()) || *slot != device.uim_slot {
            return Err(CellularImsError::with_detail(
                code::BEARER_SESSION_LOST,
                "mm_sim_identity_changed_or_unavailable",
            ));
        }
    }
    let sim_imsi = key_value(&sim, "sim.properties.imsi")
        .filter(|value| value.len() >= 5 && value.bytes().all(|byte| byte.is_ascii_digit()));
    // Resolve the full AID for this slot before a UIM identity fallback needs
    // to open the USIM application. Never borrow an AID from another slot.
    let applications = load_uicc_applications(device).await?;
    let aka_aid = identity::resolve_usim_aid(applications.usim_aid.as_deref());
    let usim_aid = identity::aid_hex(&aka_aid);
    let isim_aid = applications.isim_aid.as_deref().map(identity::aid_hex);
    let (imsi, imsi_source, ef_ad_mnc_length) =
        match crate::hardware::cellular::control::at_command(&device.modem_id, "AT+CIMI").await {
            Ok(output) => match identity::parse_cimi_response(&output) {
                Some(imsi) => (imsi, "at_cimi", None),
                None => {
                    tracing::warn!(
                    "Native VoLTE AT+CIMI response did not contain an IMSI; using SIM/UIM fallback"
                );
                    resolve_fallback_imsi(device, sim_imsi.as_deref(), &aka_aid)
                        .await
                        .ok_or_else(|| {
                            CellularImsError::with_detail(
                                code::MM_IMSI_MISSING,
                                "at_cimi_modemmanager_and_uim_imsi_invalid",
                            )
                        })
                        .map(|identity| (identity.imsi, identity.source, identity.mnc_length))?
                }
            },
            Err(error) => {
                tracing::warn!(error = %error, "Native VoLTE ModemManager AT+CIMI failed; using SIM/UIM IMSI fallback");
                resolve_fallback_imsi(device, sim_imsi.as_deref(), &aka_aid)
                    .await
                    .ok_or_else(|| {
                        CellularImsError::with_detail(
                            code::MM_IMSI_MISSING,
                            "modemmanager_sim_at_and_uim_identity_unavailable",
                        )
                    })
                    .map(|identity| (identity.imsi, identity.source, identity.mnc_length))?
            }
        };
    let registered_plmn =
        key_value(&modem, "modem.3gpp.operator-code").filter(|candidate| valid_plmn(candidate));
    let registration_state =
        key_value(&modem, "modem.3gpp.registration-state").map(|state| state.to_ascii_lowercase());
    // The serving PLMN is subscription-owned evidence only when NAS explicitly
    // says the UE is registered at home. In roaming it is the VPLMN and must
    // never select the IMS profile/domain.
    let registered_home_plmn = registration_state
        .as_deref()
        .is_some_and(|state| state == "home")
        .then(|| registered_plmn.clone())
        .flatten()
        .filter(|candidate| valid_home_plmn(&imsi, candidate));
    let sim_home_plmn = [
        key_value(&sim, "sim.properties.operator-code"),
        key_value(&sim, "sim.properties.operator-id"),
        key_value(&sim, "sim.properties.operator-identifier"),
        registered_home_plmn,
    ]
    .into_iter()
    .flatten()
    .find(|candidate| valid_home_plmn(&imsi, candidate));
    let mut home_plmn = sim_home_plmn.clone();
    let mut ef_ad_mnc_length = ef_ad_mnc_length;
    if home_plmn.is_none() && ef_ad_mnc_length.is_none() {
        if let Some(uim_identity) = read_uim_identity(device, &aka_aid).await {
            if uim_identity.imsi == imsi {
                ef_ad_mnc_length = uim_identity.mnc_length;
            }
        }
    }
    if home_plmn.is_none() && ef_ad_mnc_length.is_none() {
        // Some MM/firmware combinations allow CRSM even when a QMI logical
        // channel cannot be opened. This fallback only reads EF_AD, brackets
        // it with the same IMSI and has a total deadline; it never guesses MNC.
        ef_ad_mnc_length = tokio::time::timeout(
            Duration::from_secs(12),
            identity::read_mnc_length_via_at(&imsi, |command| {
                crate::hardware::cellular::control::at_command(&device.modem_id, command)
            }),
        )
        .await
        .ok()
        .flatten();
    }
    if home_plmn.is_none() {
        home_plmn = identity::resolve_home_plmn(
            &imsi,
            sim_home_plmn.as_deref(),
            ef_ad_mnc_length.map(usize::from),
        )
        .ok()
        .map(|resolved| format!("{}{}", resolved.mcc, resolved.mnc));
    }
    let identity_source = match (imsi_source, isim_aid.is_some()) {
        ("at_cimi", true) => "at_cimi_isim_detected",
        ("at_cimi", false) => "at_cimi",
        ("uim_ef_imsi_fallback", true) => "uim_ef_imsi_isim_detected",
        ("uim_ef_imsi_fallback", false) => "uim_ef_imsi",
        (_, true) => "sim_imsi_fallback_isim_detected",
        (_, false) => "sim_imsi_fallback",
    };
    runtime
        .update(|state| {
            state.stage = CellularImsStage::CarrierProfile;
            state.identity_source = Some(identity_source.to_string());
            state.profile_id = None;
            state.profile_source = None;
            state.profile_fallback_reason = None;
            state.usim_aid = Some(usim_aid.clone());
            state.isim_aid = isim_aid.clone();
        })
        .await;
    let resolved = profile_store
        .resolve_cellular_ims_candidate(
            profile_candidate,
            sim_override.ims_cellular.profile_id.as_deref(),
            &imsi,
            home_plmn.as_deref(),
        )
        .map_err(|detail| CellularImsError::with_detail(code::CARRIER_PROFILE_MISSING, detail))?
        .ok_or_else(|| {
            let identity_hint = home_plmn
                .as_deref()
                .map(|plmn| format!("home_plmn:{plmn}"))
                .unwrap_or_else(|| {
                    let prefix = imsi.get(..imsi.len().min(6)).unwrap_or("unknown");
                    format!("imsi_prefix:{prefix}")
                });
            CellularImsError::with_detail(
                code::CARRIER_PROFILE_MISSING,
                format!("{identity_hint}:access:lte_epc:no_ready_profile"),
            )
        })?;
    let profile = resolved.profile;
    runtime
        .update(|state| {
            state.profile_id = Some(profile.meta.profile_id.to_string());
            state.profile_source = Some(resolved.origin.as_str().to_string());
            state.profile_fallback_reason = resolved.fallback_reason.clone();
        })
        .await;
    runtime.observe_diagnostics(|diagnostics| {
        diagnostics.profile(profile.meta.profile_id, reg_diag::FactSource::profile(resolved.origin.as_str()), profile.ims.identity_source);
    }).await;
    let mut effective_ims = resolve_effective_ims_profile(profile, Some(sim_override));
    let material = if let Some(aid) = applications.isim_aid.as_ref() {
        let endpoint = device.qmi_device.clone();
        let slot = device.uim_slot;
        let aid = aid.clone();
        Some(tokio::task::spawn_blocking(move || {
            crate::connectivity::modems::ims::vowifi::qmi_uim::read_isim_ims_material_via_proxy_reason(
                QMI_PROXY_SOCKET, &endpoint, slot, &aid, Duration::from_secs(3),
            )
        }).await.map_err(|_| CellularImsError::new("isim_read_task_failed"))?
          .map_err(CellularImsError::new)?)
    } else { None };
    let provisioning = uicc_ims::provisioning::UiccImsProvisioning::new(applications.clone(), material)
        .map_err(CellularImsError::new)?;
    let selected = uicc_ims::resolve_ims_identity(
        &imsi, &aka_aid,
        applications.isim_aid.as_deref().zip(provisioning.material.as_ref()),
        &effective_ims.domain.value, &effective_ims.realm.value,
        resolved.origin != ProfileOrigin::Derived || sim_override.ims_cellular.domain.is_some(),
        resolved.origin != ProfileOrigin::Derived || sim_override.ims_cellular.realm.is_some(),
        uicc_ims::IdentitySourcePolicy::parse(profile.ims.identity_source),
    ).map_err(CellularImsError::new)?;
    if selected.source == uicc_ims::ImsIdentitySource::Isim && resolved.origin == ProfileOrigin::Derived {
        if sim_override.ims_cellular.domain.is_none() {
            effective_ims.domain.source = crate::connectivity::modems::ims::profile_override::OverrideSource::Isim;
        }
        if sim_override.ims_cellular.realm.is_none() {
            effective_ims.realm.source = crate::connectivity::modems::ims::profile_override::OverrideSource::Isim;
        }
    }
    effective_ims.domain.value = selected.identity.home_domain.clone();
    effective_ims.realm.value = selected.realm;
    let identity_source = if selected.source == uicc_ims::ImsIdentitySource::Isim { "isim" } else { identity_source };
    runtime.update(|state| state.identity_source = Some(identity_source.to_owned())).await;
    let actual_identity = if selected.source == uicc_ims::ImsIdentitySource::Isim { reg_diag::IdentityOrigin::Isim }
        else { reg_diag::IdentityOrigin::UsimDerived };
    let origin = reg_diag::FactSource::profile(resolved.origin.as_str());
    runtime.observe_diagnostics(|diagnostics| {
        diagnostics.profile(profile.meta.profile_id, origin, profile.ims.identity_source);
        diagnostics.identity(actual_identity, diagnostic_value_source(effective_ims.domain.source, origin),
            diagnostic_value_source(effective_ims.realm.source, origin));
    }).await;
    let derived_visited_network_candidate = resolved.origin == ProfileOrigin::Derived;
    let visited_network_header = visited_network_header(
        &imsi,
        home_plmn.as_deref(),
        registered_plmn.as_deref(),
        // The visited PLMN never changes the selected home IMS profile.  It is
        // exposed immediately only for an explicit, carrier-tested exception.
        // A standards-derived profile keeps the value as a bounded fallback
        // candidate after the visited P-CSCF has required sec-agree and then
        // rejected or dropped the otherwise compliant request.
        profile.ims.register.include_visited_network || derived_visited_network_candidate,
    );
    let dynamic_visited_network_fallback =
        derived_visited_network_candidate && visited_network_header.is_some();
    let effective_device_identity = resolve_effective_device_identity(
        Some(sim_override),
        (!device.equipment_identifier.trim().is_empty())
            .then_some(device.equipment_identifier.as_str()),
    );
    tracing::info!(
        profile_id = profile.meta.profile_id,
        profile_origin = resolved.origin.as_str(),
        profile_fallback_reason = ?resolved.fallback_reason,
        ims_domain_source = ?effective_ims.domain.source,
        home_plmn = ?home_plmn,
        registered_plmn = ?registered_plmn,
        registration_state = ?registration_state,
        roaming = home_plmn.as_deref().zip(registered_plmn.as_deref()).is_some_and(|(home, visited)| canonical_plmn(home) != canonical_plmn(visited)),
        roaming_visited_network = ?visited_network_header,
        "Resolved native VoLTE carrier profile"
    );
    // Identity probes can span a SIM change before inventory observes it.
    // Re-read MM rather than pairing a pre-change ICCID with post-change IMSI.
    if let Some((expected, _)) = expected_mm_sim {
        let path = sim_path
            .as_deref()
            .ok_or_else(|| CellularImsError::new(code::BEARER_SESSION_LOST))?;
        let fresh = command_output("mmcli", &["-i", path, "--output-keyvalue"]).await?;
        let observed = key_value(&fresh, "sim.properties.iccid")
            .map(|value| crate::platform::utils::normalize_iccid(&value));
        if observed.as_deref() != Some(expected.as_str()) || !runtime.task_is_current() {
            return Err(CellularImsError::with_detail(
                code::BEARER_SESSION_LOST,
                "mm_sim_changed_during_identity_read",
            ));
        }
    }
    let current = uicc_ims::capture_card_binding(&device.qmi_device, device.uim_slot, &device.modem_id)
        .await.map_err(CellularImsError::new)?;
    auth_binding.verify(&current).map_err(CellularImsError::new)?;
    if auth_binding.imsi != imsi { return Err(CellularImsError::new("ims_uicc_binding_changed")); }
    provisioning.verify_bound(&auth_binding, &device.modem_id, QMI_PROXY_SOCKET).await.map_err(CellularImsError::new)?;
    Ok(DeviceIdentity {
        diagnostic_required_security: false,
        ims: selected.identity,
        profile,
        effective_ims,
        effective_device_identity,
        visited_network_header,
        dynamic_visited_network_fallback,
        aka_aid: selected.auth_aid,
        usim_aid,
        source: identity_source,
        isim_aid,
        isim_pcscf: selected.isim_pcscf,
        auth_binding,
        provisioning,
    })
}

async fn verify_ims_registration_material(
    device: &CellularImsDeviceBinding, binding: Option<&UiccCardBinding>,
    provisioning: &uicc_ims::provisioning::UiccImsProvisioning,
) -> Result<(), ImsError> {
    let expected = binding.ok_or_else(|| ImsError::new("ims_uicc_binding_invalid"))?;
    provisioning.verify_bound(expected, &device.modem_id, QMI_PROXY_SOCKET).await.map_err(ImsError::new)
}

async fn verify_ims_card_binding(
    device: &CellularImsDeviceBinding,
    binding: Option<&UiccCardBinding>,
) -> Result<(), ImsError> {
    let expected = binding.ok_or_else(|| ImsError::new("ims_uicc_binding_invalid"))?;
    let current = uicc_ims::capture_card_binding(&device.qmi_device, device.uim_slot, &device.modem_id)
        .await.map_err(ImsError::new)?;
    expected.verify(&current).map_err(ImsError::new)
}

async fn load_uicc_applications(device: &CellularImsDeviceBinding) -> Result<identity::UiccApplications, CellularImsError> {
    let endpoint = device.qmi_device.clone();
    let slot = device.uim_slot;
    let aids = tokio::task::spawn_blocking(move || {
        crate::connectivity::modems::ims::vowifi::qmi_uim::read_uicc_application_aids_via_proxy_reason(
            QMI_PROXY_SOCKET, &endpoint, slot, Duration::from_secs(3),
        )
    }).await.map_err(|_| CellularImsError::new("isim_read_task_failed"))?
      .map_err(CellularImsError::new)?;
    identity::UiccApplications::from_aids(aids).map_err(CellularImsError::new)
}

async fn resolve_fallback_imsi(
    device: &CellularImsDeviceBinding,
    modemmanager_imsi: Option<&str>,
    aka_aid: &[u8],
) -> Option<FallbackImsi> {
    if let Some(imsi) = modemmanager_imsi {
        return Some(FallbackImsi {
            imsi: imsi.to_string(),
            source: "sim_imsi_fallback",
            mnc_length: None,
        });
    }
    read_uim_identity(device, aka_aid)
        .await
        .map(|identity| FallbackImsi {
            imsi: identity.imsi,
            source: "uim_ef_imsi_fallback",
            mnc_length: identity.mnc_length,
        })
}

async fn read_uim_identity(
    device: &CellularImsDeviceBinding,
    aka_aid: &[u8],
) -> Option<crate::connectivity::modems::ims::vowifi::qmi_uim::UsimIdentity> {
    let qmi_device = device.qmi_device.clone();
    let uim_slot = device.uim_slot;
    let aka_aid = aka_aid.to_vec();
    tokio::task::spawn_blocking(move || {
        crate::connectivity::modems::ims::vowifi::qmi_uim::read_usim_identity_via_proxy_reason(
            QMI_PROXY_SOCKET,
            &qmi_device,
            uim_slot,
            &aka_aid,
            Duration::from_secs(3),
        )
        .ok()
    })
    .await
    .ok()
    .flatten()
}

struct FallbackImsi {
    imsi: String,
    source: &'static str,
    mnc_length: Option<u8>,
}

async fn resolve_device_binding(
    requested: &CellularImsDeviceBinding,
    runtime: &CellularImsRuntime,
    generation: u64,
) -> Result<CellularImsDeviceBinding, CellularImsError> {
    if crate::hardware::cellular::backends::is_native_selector(&requested.modem_id)
        || crate::hardware::cellular::backends::active_native().is_some()
    {
        let controller = crate::hardware::cellular::backends::native_device(&requested.modem_id)
            .map_err(|e| {
                CellularImsError::with_detail("native_ims_owner_unavailable", e.to_string())
            })?;
        if controller.spec.control_device != requested.qmi_device
            || controller.spec.line_id() != requested.line_id
        {
            return Err(CellularImsError::new("native_ims_device_binding_mismatch"));
        }
        for attempt in 0..MM_MODEM_WAIT_ATTEMPTS {
            ensure_generation(runtime, generation)?;
            let network = controller.network().await.map_err(|e| {
                CellularImsError::with_detail(
                    "native_ims_network_observation_failed",
                    e.to_string(),
                )
            })?;
            if network.registration.registered() {
                return Ok(requested.clone());
            }
            if attempt + 1 < MM_MODEM_WAIT_ATTEMPTS {
                tokio::time::sleep(MM_MODEM_WAIT_DELAY).await;
            }
        }
        return Err(CellularImsError::new("native_ims_network_not_registered"));
    }
    let mut current = requested.clone();
    let mut modem_seen = false;
    for attempt in 0..MM_MODEM_WAIT_ATTEMPTS {
        ensure_generation(runtime, generation)?;
        if let Ok(details) = command_output(
            "mmcli",
            &["-m", current.modem_id.as_str(), "--output-keyvalue"],
        )
        .await
        {
            modem_seen = true;
            if modem_is_ready(&details) {
                return Ok(current);
            }
        }

        // ModemManager renumbers its modem index on every re-probe, and
        // restarting SimAdmin is itself enough to trigger one -- the device has
        // walked modem6 -> modem9 -> modem10 across three restarts. A cached
        // index therefore goes stale routinely, and polling it cannot recover:
        // `mmcli -m <stale>` fails with "couldn't find modem" every time, so
        // the whole wait window reports a timeout for a modem that may already
        // have reappeared under a new index. The IMEI survives renumbering, so
        // use it to find the modem's current index before another delay.
        if let Some((found, ready)) = relocate_modem_by_equipment_id(requested).await {
            modem_seen = true;
            if found.modem_id != current.modem_id {
                tracing::info!(
                    previous_modem_id = %current.modem_id,
                    modem_id = %found.modem_id,
                    attempt,
                    "Modem index changed; re-resolved the VoLTE binding by equipment id"
                );
            }
            current = found;
            if ready {
                return Ok(current);
            }
        }

        if attempt + 1 < MM_MODEM_WAIT_ATTEMPTS {
            tokio::time::sleep(MM_MODEM_WAIT_DELAY).await;
        }
    }
    Err(CellularImsError::new(if modem_seen {
        code::RUNTIME_CELLULAR_NETWORK_NOT_REGISTERED
    } else {
        code::RUNTIME_MM_MODEM_WAIT_TIMEOUT
    }))
}

/// Find the modem that currently carries this binding's equipment id (IMEI).
///
/// Returns the matching binding plus its current registration readiness. A
/// matching but not-yet-registered modem is still useful because subsequent
/// polls should follow its new index. Matching on the IMEI rather than the
/// index is the point: the index is ModemManager's own enumeration order and
/// is not stable across a re-probe.
async fn relocate_modem_by_equipment_id(
    requested: &CellularImsDeviceBinding,
) -> Option<(CellularImsDeviceBinding, bool)> {
    let wanted = requested.equipment_identifier.trim();
    if wanted.is_empty() {
        return None;
    }

    let listed = command_output("mmcli", &["-L", "--output-keyvalue"])
        .await
        .ok()?;
    // `--output-keyvalue` separates with " : ", not "=", and the first line is a
    // `modem-list.length` count rather than a path -- hence keying off the
    // `modem-list.value` prefix instead of just taking every value.
    for candidate in listed
        .lines()
        .filter(|line| line.trim_start().starts_with("modem-list.value"))
        .filter_map(|line| line.split(':').nth(1))
        .filter_map(|value| value.trim().rsplit('/').next())
        .filter(|index| !index.is_empty() && *index != requested.modem_id)
    {
        let Ok(details) = command_output("mmcli", &["-m", candidate, "--output-keyvalue"]).await
        else {
            continue;
        };
        let matches_equipment = key_value(&details, "modem.generic.equipment-identifier")
            .as_deref()
            .map(str::trim)
            == Some(wanted);
        if matches_equipment {
            return Some((
                CellularImsDeviceBinding {
                    modem_id: candidate.to_string(),
                    ..requested.clone()
                },
                modem_is_ready(&details),
            ));
        }
    }
    None
}

fn modem_is_ready(output: &str) -> bool {
    matches!(
        key_value(output, "modem.generic.state").as_deref(),
        Some("registered" | "connected")
    )
}

async fn command_output(program: &str, args: &[&str]) -> Result<String, CellularImsError> {
    if program == "mmcli" {
        let native_mode = crate::hardware::cellular::backends::active_native().is_some()
            || args
                .get(1)
                .is_some_and(|s| crate::hardware::cellular::backends::is_native_selector(s));
        if native_mode {
            let selector = args
                .get(1)
                .ok_or_else(|| CellularImsError::new("native_ims_selector_missing"))?;
            let result = match (args.first().copied(), args.get(2).copied()) {
                (Some("-m"), Some("--output-keyvalue")) => {
                    crate::hardware::cellular::control::native_ims_properties(selector, false).await
                }
                (Some("-i"), Some("--output-keyvalue")) => {
                    crate::hardware::cellular::control::native_ims_properties(selector, true).await
                }
                (Some("-m"), Some(command)) if command.starts_with("--command=") => {
                    crate::hardware::cellular::control::at_command(
                        selector,
                        &command["--command=".len()..],
                    )
                    .await
                }
                _ => Err("native_ims_legacy_query_not_supported".into()),
            };
            return result
                .map_err(|e| CellularImsError::with_detail("native_ims_control_failed", e));
        }
    }
    if program == "qmicli" {
        if let Some(fleet) = crate::hardware::cellular::backends::active_native() {
            let port = args
                .windows(2)
                .find(|pair| pair[0] == "-d")
                .map(|pair| pair[1])
                .ok_or_else(|| CellularImsError::new("native_ims_qmi_port_missing"))?;
            let device = fleet.by_control_device(port).map_err(|e| {
                CellularImsError::with_detail("native_ims_owner_unavailable", e.to_string())
            })?;
            if device.spec.protocol
                != crate::hardware::cellular::backends::config::NativeProtocol::Qmi
            {
                // Optional UICC AID enumeration has an existing USIM-prefix
                // fallback; never send QMI frames down an MBIM/AT port.
                return Err(CellularImsError::new("native_uicc_enumeration_not_qmi"));
            }
            let request = crate::hardware::cellular::backends::protocol::CommandRequest {
                tool: crate::hardware::cellular::backends::protocol::Tool::Qmi,
                device: port.to_string(),
                arguments: args.iter().map(|s| s.to_string()).collect(),
                timeout_seconds: 20,
            };
            return device.command(request).await.map_err(|e| {
                CellularImsError::with_detail("native_ims_uim_query_failed", e.to_string())
            });
        }
    }
    let output = Command::new(program)
        .args(args)
        .output()
        .await
        .map_err(|error| {
            CellularImsError::with_detail(code::COMMAND_SPAWN_FAILED, format!("{program}:{error}"))
        })?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr)
            .trim()
            .replace('\n', " ");
        Err(CellularImsError::with_detail(
            code::COMMAND_FAILED,
            format!(
                "{program}:{}:{}:{}",
                output.status.code().unwrap_or(-1),
                args.join(" "),
                stderr
            ),
        ))
    }
}

fn key_value(output: &str, key: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let (candidate, value) = line.split_once(':')?;
        (candidate.trim() == key).then(|| value.trim().to_string())
    })
}

fn valid_home_plmn(imsi: &str, candidate: &str) -> bool {
    valid_plmn(candidate) && imsi.starts_with(candidate)
}

fn valid_plmn(candidate: &str) -> bool {
    matches!(candidate.len(), 5 | 6) && candidate.bytes().all(|byte| byte.is_ascii_digit())
}

fn visited_network_header(
    imsi: &str,
    home_plmn: Option<&str>,
    registered_plmn: Option<&str>,
    include_visited_network: bool,
) -> Option<String> {
    if !include_visited_network {
        return None;
    }
    let registered = registered_plmn.filter(|plmn| valid_plmn(plmn))?;
    let home = home_plmn.filter(|plmn| valid_home_plmn(imsi, plmn));
    let roaming = home.map_or_else(
        || !imsi.starts_with(registered),
        |home| canonical_plmn(home) != canonical_plmn(registered),
    );
    roaming.then(|| {
        let mcc = &registered[..3];
        let mnc = &registered[3..];
        format!("\"ims.mnc{:0>3}.mcc{}.3gppnetwork.org\"", mnc, mcc)
    })
}

fn canonical_plmn(plmn: &str) -> String {
    format!("{}{:0>3}", &plmn[..3], &plmn[3..])
}

fn offered_security(send_port: u16, receive_port: u16) -> SecAgree {
    let spi = || {
        u32::from_str_radix(&sip::hex_token(4), 16)
            .ok()
            .filter(|value| *value != 0)
            // Keep decimal offers within eight digits for existing peers,
            // and never choose RFC 4303's reserved SPI range 0..=255.
            .map(|value| 256 + value % (100_000_000 - 256))
            .unwrap_or(256)
    };
    let spi_c = spi();
    let spi_s = loop {
        let candidate = spi();
        if candidate != spi_c {
            break candidate;
        }
    };
    SecAgree {
        spi_c,
        spi_s,
        port_c: send_port,
        port_s: receive_port,
    }
}

/// `+sip.instance` for this line's VoLTE registration.
///
/// Derived from the IMPI rather than randomised per registration, so this leg
/// and the VoWiFi leg present the *same* instance id for the same subscription.
/// See [`stable_sip_instance`] for why that matters to terminating calls.
///
/// [`stable_sip_instance`]: crate::connectivity::core::device_identity::stable_sip_instance
fn sip_instance_for_profile(
    profile: &CarrierProfile,
    identity: &ImsIdentity,
    effective_imei: Option<&str>,
) -> String {
    crate::connectivity::core::device_identity::stable_sip_instance(
        &identity.private_user,
        effective_imei,
        profile.identity.device_identity_enabled && profile.ims.register.always_add_sip_instance,
    )
}

fn ensure_generation(runtime: &CellularImsRuntime, expected: u64) -> Result<(), CellularImsError> {
    if runtime.generation() == expected {
        Ok(())
    } else {
        Err(CellularImsError::new(code::RUNTIME_NOT_RUNNING))
    }
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

fn to_ims_error(error: CellularImsError) -> ImsError {
    ImsError::new(error.code())
}

fn map_channel_error(error: ImsError) -> CellularImsError {
    if error.code().starts_with("cellular_ims_channel_stream_") || error.code().starts_with("cellular_ims_tls_") {
        return CellularImsError::new(error.code());
    }
    if error.code().starts_with("ims_outbound_") {
        return CellularImsError::new(error.code());
    }
    CellularImsError::with_detail(code::IPSEC_UDP_BIND_FAILED, error.code())
}

fn map_register_error(error: ImsError) -> CellularImsError {
    if error.code().starts_with("digest_request_auth_") {
        return CellularImsError::with_detail(code::DIGEST_REQUEST_CONTEXT_INVALID, error.code());
    }
    if error.code().starts_with("digest_response_auth_") {
        return CellularImsError::with_detail(code::DIGEST_RESPONSE_AUTH_FAILED, error.code());
    }
    if error.code().starts_with("ims_outbound_") {
        return CellularImsError::new(error.code());
    }
    let stage = match error.code() {
        "ims_register_initial_send_failed"
        | "ims_register_initial_receive_failed"
        | "ims_register_initial_unexpected_status"
        | "ims_register_initial_min_expires_invalid"
        | "ims_register_initial_min_expires_exhausted"
        | "ims_register_initial_min_expires_unsupported" => {
            code::REGISTER_INITIAL_UNEXPECTED_STATUS
        }
        _ => code::REGISTER_AUTH_UNEXPECTED_STATUS,
    };
    CellularImsError::with_detail(stage, error.code())
}

fn is_outbound_flow_failure(failure: &RegisterFailure) -> bool {
    matches!(
        failure.error.code(),
        "ims_outbound_flow_failed"
            | "ims_outbound_keepalive_timeout"
            | "ims_outbound_keepalive_send_failed"
            | "ims_outbound_stun_error"
            | "ims_outbound_mapping_changed"
    )
}

fn is_refresh_transport_failure(failure: &RegisterFailure) -> bool {
    matches!(
        failure.error.code(),
        "ims_register_initial_send_failed"
            | "ims_register_initial_receive_failed"
            | "ims_register_authenticated_send_failed"
            | "ims_register_authenticated_receive_failed"
    )
}

fn map_refresh_register_error(error: ImsError) -> CellularImsError {
    if error.code().starts_with("digest_request_auth_") {
        return CellularImsError::with_detail(code::DIGEST_REQUEST_CONTEXT_INVALID, error.code());
    }
    if error.code().starts_with("digest_response_auth_") {
        return CellularImsError::with_detail(code::DIGEST_RESPONSE_AUTH_FAILED, error.code());
    }
    if error.code().starts_with("ims_outbound_") {
        return CellularImsError::new(error.code());
    }
    let stage = match error.code() {
        "ims_register_initial_send_failed" | "ims_register_authenticated_send_failed" => {
            code::REGISTER_REFRESH_SEND_FAILED
        }
        "ims_register_initial_receive_failed" | "ims_register_authenticated_receive_failed" => {
            code::REGISTER_REFRESH_RECEIVE_FAILED
        }
        "ims_register_auth_rejected" => code::REGISTER_REFRESH_AUTH_FAILED,
        "ims_register_initial_unexpected_status"
        | "ims_register_authenticated_unexpected_status"
        | "ims_register_initial_min_expires_invalid"
        | "ims_register_initial_min_expires_exhausted"
        | "ims_register_initial_min_expires_unsupported"
        | "ims_register_authenticated_min_expires_invalid"
        | "ims_register_authenticated_min_expires_exhausted"
        | "ims_register_authenticated_min_expires_unsupported" => {
            code::REGISTER_REFRESH_UNEXPECTED_STATUS
        }
        _ => code::REGISTER_REFRESH_AUTH_FAILED,
    };
    CellularImsError::with_detail(stage, error.code())
}

fn map_refresh_register_failure(failure: &RegisterFailure) -> CellularImsError {
    let mapped = map_refresh_register_error(failure.error);
    let mapped = match register_failure_status(failure) {
        Some(status) => CellularImsError::with_detail(
            mapped.code(),
            format!("{}:sip_status={status}", failure.error.code()),
        ),
        None => mapped,
    };
    mapped.with_register_failure(failure.metadata())
}

fn register_failure_status(failure: &RegisterFailure) -> Option<u16> {
    failure
        .response
        .as_deref()
        .and_then(|response| sip::parse_status(response).ok())
}

fn silent_pcscf_failure(failure: &RegisterFailure) -> bool {
    failure.auth_rounds == 0
        && failure.response.is_none()
        && failure.error.code() == "ims_register_initial_receive_failed"
}

fn should_handoff_pcscf(failure: &RegisterFailure, consecutive_silent_failures: usize) -> bool {
    consecutive_silent_failures >= 2 && silent_pcscf_failure(failure)
}

/// Only format/interoperability failures may advance to another REGISTER
/// candidate. Once AKA has started, credentials and security negotiation are
/// fixed for this session and must not be hidden by header experimentation.
fn pre_authentication_variant_failure(failure: &RegisterFailure) -> bool {
    if failure.auth_rounds != 0 {
        return false;
    }
    // Lease failures are never formatting hints. The attempt-level budget also
    // guards the outer loop against a later 400/timeout after a valid 423.
    failure.metadata().permits_variant_fallback()
        || (failure.response.is_none()
            && failure.error.code() == "ims_register_initial_receive_failed")
}

fn sec_agree_retry_variant(
    profile: &CarrierProfile,
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
) -> Option<CellularImsRegisterVariant> {
    if profile.ims.register.sec_agree_mode == "disabled"
        || variant.policy.require_sec_agree
        || failure.auth_rounds != 0
        || !matches!(register_failure_status(failure), Some(421 | 494))
    {
        return None;
    }
    let response = failure.response.as_deref()?;
    if register_failure_status(failure) == Some(494) {
        // RFC 3329: a 494 itself means the registrar demands a security
        // agreement, even when a lenient core omits the Require header.
        // Escalate directly instead of dropping the response.
        return Some(variant.requiring_sec_agree());
    }
    (response_requires_only_extension(response, "sec-agree")
        || response_has_only_extension(response, "Proxy-Require", "sec-agree"))
        .then(|| variant.requiring_sec_agree())
}

/// Offer the security agreement once when the initial REGISTER draws no reply
/// at all.
///
/// `sec_agree_retry_variant` keys on a 421 naming sec-agree, but a core is free
/// to drop a REGISTER that offers `Security-Client` without declaring
/// `Require`/`Proxy-Require` rather than answer it. Maxis does exactly that on
/// the LTE leg: over VoWiFi the same shape comes back as 421 and escalates, but
/// over the IMS APN the transaction just times out, so the 421-driven rung can
/// never fire and every attempt repeats the rejected shape. A variant always
/// carries a Security-Client offer, so a silent timeout is worth one compliant
/// retry before moving on.
fn sec_agree_timeout_retry_variant(
    profile: &CarrierProfile,
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
) -> Option<CellularImsRegisterVariant> {
    if profile.ims.register.sec_agree_mode == "disabled"
        || variant.policy.require_sec_agree
        || failure.auth_rounds != 0
        || failure.response.is_some()
    {
        return None;
    }
    (failure.error.code() == "ims_register_initial_receive_failed")
        .then(|| variant.requiring_sec_agree())
}

/// Advance one REGISTER request shape using only evidence from the response.
///
/// Ordering matters. Once a core has demanded sec-agree and rejects the fully
/// declared unauthenticated request with 400, the field-tested next step is to
/// add the empty AKA Authorization while preserving every sec-agree header.
/// Security-Client formatting experiments come afterwards, so the known
/// 421 -> 400 -> 401 path does not burn most of the bounded candidate budget.
fn next_dynamic_register_variant_with_roaming(
    profile: &CarrierProfile,
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
    dynamic_visited_network_fallback: bool,
) -> Option<CellularImsRegisterVariant> {
    sec_agree_retry_variant(profile, variant, failure)
        .or_else(|| derived_missing_sec_agree_retry_variant(profile, variant, failure))
        .or_else(|| sec_agree_timeout_retry_variant(profile, variant, failure))
        .or_else(|| sec_agree_proxy_require_retry_variant(variant, failure))
        // A derived roaming profile already knows the visited PLMN. Once that
        // P-CSCF has required sec-agree and still rejects the request, identify
        // the visited network before adding an empty AKA header. Otherwise some
        // cores answer the identity-less hint with a 401 carrying an empty nonce.
        .or_else(|| {
            roaming_visited_network_retry_variant(
                variant,
                failure,
                dynamic_visited_network_fallback,
            )
        })
        .or_else(|| sec_agree_empty_aka_retry_variant(variant, failure))
        .or_else(|| {
            roaming_visited_network_empty_aka_retry_variant(
                variant,
                failure,
                dynamic_visited_network_fallback,
            )
        })
        .or_else(|| sec_agree_spaced_security_retry_variant(variant, failure))
        .or_else(|| sec_agree_compact_security_retry_variant(variant, failure))
        .or_else(|| sec_agree_require_only_retry_variant(variant, failure))
}

#[cfg(test)]
fn next_dynamic_register_variant(
    profile: &CarrierProfile,
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
) -> Option<CellularImsRegisterVariant> {
    next_dynamic_register_variant_with_roaming(profile, variant, failure, false)
}

/// Some profiles already require sec-agree but omit Proxy-Require. A 400 on
/// that initial full-format request is the measured signal to complete the
/// declaration before adding Authorization or changing Security-Client syntax.
///
/// Restrict this transition to the untouched full offer. The final compact
/// require-only fallback intentionally removes Proxy-Require; adding it back
/// there would create a two-state retry loop until the candidate budget expires.
fn sec_agree_proxy_require_retry_variant(
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
) -> Option<CellularImsRegisterVariant> {
    (variant.server_required_sec_agree
        && variant.policy.require_sec_agree
        && !variant.policy.proxy_require_sec_agree
        && variant.security_client_offer == CellularImsSecurityClientOffer::Full
        && failure.auth_rounds == 0
        && register_failure_status(failure) == Some(400))
    .then(|| variant.requiring_sec_agree())
}

/// A 400 or authentication-free 403 after the network has explicitly required
/// the complete sec-agree declaration is the observed signal that the core may
/// still need the empty AKA identity hint before it can issue a challenge.
///
/// The 403 case is intentionally narrow: it only applies to the dynamic variant
/// that a preceding 421/494 marked as server-required, before any AKA round.
/// An ordinary 403 remains terminal. If the response was actually caused by
/// Security-Client formatting, the resulting empty-AKA request may also fail;
/// the next transition then proceeds to the formatting fallbacks without
/// dropping Authorization.
fn sec_agree_empty_aka_retry_variant(
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
) -> Option<CellularImsRegisterVariant> {
    (variant.server_required_sec_agree
        && variant.policy.require_sec_agree
        && variant.policy.proxy_require_sec_agree
        && variant.authorization == CellularImsInitialAuthorization::None
        && failure.auth_rounds == 0
        && matches!(register_failure_status(failure), Some(400 | 403)))
    .then(|| variant.with_empty_aka_authorization())
}

fn roaming_visited_network_empty_aka_retry_variant(
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
    dynamic_visited_network_fallback: bool,
) -> Option<CellularImsRegisterVariant> {
    (dynamic_visited_network_fallback
        && variant.server_required_sec_agree
        && variant.policy.require_sec_agree
        && variant.policy.proxy_require_sec_agree
        && variant.policy.include_visited_network
        && variant.authorization == CellularImsInitialAuthorization::None
        && failure.auth_rounds == 0
        && failure.response.is_none()
        && failure.error.code() == "ims_register_initial_receive_failed")
        .then(|| variant.with_empty_aka_authorization())
}

/// Some visited P-CSCFs require the UE-provided roaming network identifier
/// before they will route a home-operator identity to an AKA challenge. RFC
/// 3455 normally leaves this header to the P-CSCF, so the standards-derived
/// profile only enables it after the core has explicitly required sec-agree
/// and then rejects or drops that compliant pre-authentication request.
fn roaming_visited_network_retry_variant(
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
    dynamic_visited_network_fallback: bool,
) -> Option<CellularImsRegisterVariant> {
    let rejected_before_aka = register_failure_status(failure) == Some(403)
        || (failure.response.is_none()
            && failure.error.code() == "ims_register_initial_receive_failed");
    (dynamic_visited_network_fallback
        && variant.server_required_sec_agree
        && variant.policy.require_sec_agree
        && variant.policy.proxy_require_sec_agree
        && !variant.policy.include_visited_network
        && failure.auth_rounds == 0
        && rejected_before_aka)
        .then(|| variant.with_visited_network())
}

fn sec_agree_require_only_retry_variant(
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
) -> Option<CellularImsRegisterVariant> {
    (variant.server_required_sec_agree
        && variant.policy.require_sec_agree
        && variant.policy.proxy_require_sec_agree
        && variant.security_client_offer == CellularImsSecurityClientOffer::Compact
        && failure.auth_rounds == 0
        && register_failure_status(failure) == Some(400))
    .then(|| variant.requiring_sec_agree_without_proxy())
}

fn sec_agree_require_only_was_rejected(
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
) -> bool {
    variant.server_required_sec_agree
        && variant.policy.require_sec_agree
        && !variant.policy.proxy_require_sec_agree
        && failure.auth_rounds == 0
        && register_failure_status(failure) == Some(421)
        && failure
            .response
            .as_deref()
            .is_some_and(|response| response_requires_only_extension(response, "sec-agree"))
}

fn sec_agree_compact_security_retry_variant(
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
) -> Option<CellularImsRegisterVariant> {
    (variant.server_required_sec_agree
        && variant.policy.require_sec_agree
        && variant.policy.proxy_require_sec_agree
        && variant.security_client_offer == CellularImsSecurityClientOffer::FullSpaced
        && failure.auth_rounds == 0
        && register_failure_status(failure) == Some(400))
    .then(|| variant.with_compact_security_client())
}

fn sec_agree_spaced_security_retry_variant(
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
) -> Option<CellularImsRegisterVariant> {
    (variant.server_required_sec_agree
        && variant.policy.require_sec_agree
        && variant.policy.proxy_require_sec_agree
        && variant.security_client_offer == CellularImsSecurityClientOffer::Full
        && failure.auth_rounds == 0
        && register_failure_status(failure) == Some(400))
    .then(|| variant.with_spaced_security_client())
}

/// A visited core can report 420/Unsupported: sec-agree while Warning 399
/// explicitly says the request is *without* sec-agree and security is on.
/// Only complete the already offered agreement for a standard-derived profile;
/// never interpret a generic 420 as permission to remove security or broaden
/// the existing catalog/fallback policy.
fn derived_missing_sec_agree_retry_variant(
    profile: &CarrierProfile,
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
) -> Option<CellularImsRegisterVariant> {
    if !crate::connectivity::modems::ims::vowifi::profiles::is_standard_derived_profile(profile)
        || profile.ims.register.sec_agree_mode == "disabled"
        || variant.policy.require_sec_agree
        || failure.auth_rounds != 0
        || register_failure_status(failure) != Some(420)
    {
        return None;
    }
    let response = failure.response.as_deref()?;
    (response_has_only_extension(response, "Unsupported", "sec-agree")
        && response_warns_missing_sec_agree(response))
    .then(|| variant.requiring_sec_agree())
}

fn response_warns_missing_sec_agree(response: &[u8]) -> bool {
    sip::header_values(response, "Warning").iter().any(|value| {
        let Some(rest) = value.trim().strip_prefix("399 ") else {
            return false;
        };
        // Do not log free-form Warning text or its warning-agent (may include
        // subscriber/network identifiers). Match only the observed shape.
        let Some((_, quoted)) = rest.split_once('"') else {
            return false;
        };
        let Some((text, trailing)) = quoted.split_once('"') else {
            return false;
        };
        let text = text.to_ascii_lowercase();
        let words: Vec<_> = text
            .split(|c: char| !c.is_ascii_alphabetic() && c != '-')
            .filter(|word| !word.is_empty())
            .collect();
        // The passive observer established this seven-token sequence, not
        // literal punctuation/spacing. Do not make commas or a final period
        // change its meaning, or infer semantics from a generic 420 alone.
        trailing.trim().is_empty()
            && matches!(
                words.as_slice(),
                ["without", "sec-agree", "and", _, "is", _, "on"]
            )
    })
}

fn response_requires_only_extension(response: &[u8], supported_extension: &str) -> bool {
    response_has_only_extension(response, "Require", supported_extension)
}

fn response_has_only_extension(response: &[u8], header: &str, supported_extension: &str) -> bool {
    let mut found = false;
    for value in sip::header_values(response, header) {
        for extension in value
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            found = true;
            if !extension.eq_ignore_ascii_case(supported_extension) {
                return false;
            }
        }
    }
    found
}

fn terminal_register_failure_status(failure: &RegisterFailure) -> Option<u16> {
    matches!(
        failure.error.code(),
        "ims_register_initial_unexpected_status"
            | "ims_register_authenticated_unexpected_status"
            | "ims_register_auth_rejected"
            | "ims_register_initial_min_expires_invalid"
            | "ims_register_initial_min_expires_exhausted"
            | "ims_register_initial_min_expires_unsupported"
            | "ims_register_authenticated_min_expires_invalid"
            | "ims_register_authenticated_min_expires_exhausted"
            | "ims_register_authenticated_min_expires_unsupported"
    )
    .then(|| register_failure_status(failure))
    .flatten()
}

fn map_register_failure(failure: &RegisterFailure) -> CellularImsError {
    let mapped = map_register_error(failure.error);
    let mapped = match terminal_register_failure_status(failure) {
        Some(status) => CellularImsError::with_detail(
            mapped.code(),
            format!("{}:sip_status={status}", failure.error.code()),
        ),
        None => mapped,
    };
    mapped.with_register_failure(failure.metadata())
}

fn should_retain_failed_bearer(error: &CellularImsError) -> bool {
    match error.code() {
        // Qualcomm 410 firmware has a short-lived WDS teardown race when
        // every P-CSCF candidate is rejected/unreachable. Keep the connected
        // bearer alive for the same bounded grace period used for terminal SIP
        // failures instead of disconnecting it in the crash window.
        code::RUNTIME_ALL_PCSCF_FAILED => true,
        code::REGISTER_INITIAL_UNEXPECTED_STATUS | code::REGISTER_AUTH_UNEXPECTED_STATUS => error
            .detail()
            .is_some_and(|detail| detail.contains("sip_status=")),
        _ => false,
    }
}

fn log_cellular_ims_register_request_metadata(
    variant: CellularImsRegisterVariant,
    channel: &CellularImsSipChannel,
    request: &[u8],
) {
    let route = channel.route();
    let send_route = channel.send_route();
    let actual_send_port = channel.local_addr().ok().map(|address| address.port());
    tracing::info!(
        register_variant = variant.label,
        initial_authorization = variant.authorization.label(),
        request_uri = "home_registrar",
        local_family = ip_family_name(route.local_addr.ip()),
        // `local_port` is retained as the advertised Via/Contact port. The
        // protected request is actually emitted from `actual_send_port`/
        // `send_route_port` (port_uc), which must be distinct from port_us.
        local_port = route.local_addr.port(),
        advertised_port = route.local_addr.port(),
        actual_send_port,
        send_route_port = send_route.local_addr.port(),
        pcscf = %route.pcscf_addr,
        send_pcscf = %send_route.pcscf_addr,
        protected_channel = channel.security_verify().is_some(),
        route_header_present = !sip::header_values(request, "Route").is_empty(),
        authorization_present = !sip::header_values(request, "Authorization").is_empty(),
        security_client_present = !sip::header_values(request, "Security-Client").is_empty(),
        security_verify_present = !sip::header_values(request, "Security-Verify").is_empty(),
        negotiated_security_client_offer = ?variant.security_client_offer,
        p_preferred_identity_present =
            !sip::header_values(request, "P-Preferred-Identity").is_empty(),
        pani_present = !sip::header_values(request, "P-Access-Network-Info").is_empty(),
        visited_network_present = !sip::header_values(request, "P-Visited-Network-ID").is_empty(),
        sec_agree_advertised = variant.policy.advertise_sec_agree,
        sec_agree_required = variant.policy.require_sec_agree,
        proxy_sec_agree_required = variant.policy.proxy_require_sec_agree,
        mmtel_features_present = variant.policy.include_mmtel_features,
        // Report what the Contact actually carries, not just what the policy
        // asked for. These two disagreed while the builder silently dropped
        // every feature tag for profiles with an empty contact_param_order,
        // and the policy-only field made the REGISTER look correct.
        icsi_ref_advertised = sip::header_values(request, "Contact")
            .iter()
            .any(|contact| contact.to_ascii_lowercase().contains("+g.3gpp.icsi-ref")),
        audio_feature_advertised = sip::header_values(request, "Contact")
            .iter()
            .any(|contact| contact.to_ascii_lowercase().contains(";audio")),
        sip_instance_advertised = sip::header_values(request, "Contact")
            .iter()
            .any(|contact| contact.to_ascii_lowercase().contains("+sip.instance")),
        sms_over_ip_advertised = sip::header_values(request, "Contact")
            .iter()
            .any(|contact| contact.to_ascii_lowercase().contains("+g.3gpp.smsip")),
        accept_contact_count = sip::header_values(request, "Accept-Contact").len(),
        request_bytes = request.len(),
        sensitive_values = "redacted",
        "VoLTE IMS REGISTER request metadata prepared"
    );
}

fn log_cellular_ims_register_success_metadata(
    register_phase: &'static str,
    variant: CellularImsRegisterVariant,
    artifacts: &RegisterArtifacts,
) {
    tracing::info!(
        register_phase,
        register_variant = variant.label,
        expires_seconds = artifacts.expires_seconds,
        service_route_count = artifacts.service_route_count,
        associated_uri_count = artifacts.associated_uris.len(),
        contact_binding_count = artifacts.contact_binding_count,
        contact_expiry_ambiguous = artifacts.contact_expiry_ambiguous,
        wildcard_contact_present = artifacts.wildcard_contact_present,
        sensitive_values = "redacted",
        "VoLTE IMS REGISTER success metadata received"
    );

    if artifacts.contact_binding_count > 1 {
        tracing::warn!(
            register_phase,
            register_variant = variant.label,
            contact_binding_count = artifacts.contact_binding_count,
            "Registrar returned multiple current Contact bindings; terminating routing may select another flow"
        );
    }
    if artifacts.contact_expiry_ambiguous {
        tracing::warn!(
            register_phase,
            register_variant = variant.label,
            contact_binding_count = artifacts.contact_binding_count,
            "Contact expiry differs or is missing across registrar bindings; using response Expires or the profile fallback"
        );
    }
    if artifacts.wildcard_contact_present {
        tracing::warn!(
            register_phase,
            register_variant = variant.label,
            "Successful REGISTER response unexpectedly included a wildcard Contact"
        );
    }
}

fn log_cellular_ims_register_failure_metadata(
    variant: CellularImsRegisterVariant,
    failure: &RegisterFailure,
    request: Option<&[u8]>,
) {
    if let Some(request) = request {
        tracing::warn!(
            register_phase = "refresh",
            request_route_present = !sip::header_values(request, "Route").is_empty(),
            request_authorization_present =
                !sip::header_values(request, "Authorization").is_empty(),
            request_security_verify_present =
                !sip::header_values(request, "Security-Verify").is_empty(),
            request_security_client_present =
                !sip::header_values(request, "Security-Client").is_empty(),
            request_require_present = !sip::header_values(request, "Require").is_empty(),
            request_proxy_require_present =
                !sip::header_values(request, "Proxy-Require").is_empty(),
            request_pani_present = !sip::header_values(request, "P-Access-Network-Info").is_empty(),
            request_cseq = sip::header_value(request, "CSeq")
                .and_then(|value| value.split_whitespace().next().map(str::to_owned)),
            sensitive_values = "redacted",
            "VoLTE IMS REGISTER refresh request metadata"
        );
    }
    let Some(response) = failure.response.as_deref() else {
        tracing::warn!(
            register_variant = variant.label,
            error = failure.error.code(),
            auth_rounds = failure.auth_rounds,
            "VoLTE IMS REGISTER failed before a complete response"
        );
        return;
    };
    let diagnostic = register_failure_diagnostics::summarize(response);
    tracing::warn!(
        register_variant = variant.label,
        security_hint_reoffer = variant.security_mechanism.is_some(),
        security_mechanisms = ?diagnostic.security_mechanisms,
        security_integrity = ?diagnostic.integrity,
        security_encryption = ?diagnostic.encryption,
        warning_codes = ?diagnostic.warning_codes,
        warning_classes = ?diagnostic.warning_classes,
        diagnostics_malformed = diagnostic.malformed,
        error = failure.error.code(),
        sip_status = ?register_failure_status(failure),
        auth_rounds = failure.auth_rounds,
        digest_challenge_present = !sip::header_values(response, "WWW-Authenticate").is_empty()
            || !sip::header_values(response, "Proxy-Authenticate").is_empty(),
        security_server_count = sip::header_values(response, "Security-Server").len(),
        warning_present = !sip::header_values(response, "Warning").is_empty(),
        unsupported_present = !sip::header_values(response, "Unsupported").is_empty(),
        unsupported_only_sec_agree = response_has_only_extension(response, "Unsupported", "sec-agree"),
        missing_sec_agree_warning = response_warns_missing_sec_agree(response),
        require_present = !sip::header_values(response, "Require").is_empty(),
        proxy_require_present = !sip::header_values(response, "Proxy-Require").is_empty(),
        response_route_present = !sip::header_values(response, "Route").is_empty(),
        response_security_server_count = sip::header_values(response, "Security-Server").len(),
        response_cseq = diagnostic.response_cseq,
        sensitive_values = "redacted",
        "VoLTE IMS REGISTER terminal response metadata received"
    );
}

fn ip_family_name(address: IpAddr) -> &'static str {
    if address.is_ipv6() {
        "ipv6"
    } else {
        "ipv4"
    }
}

#[cfg(test)]
#[path = "live_bearer_policy_tests.rs"]
mod bearer_policy_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectivity::core::voice::MediaDirection;
    use crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;

    #[test]
    fn tls_requirement_survives_outer_profile_failure_mapping_without_hiding_owner_faults() {
        use crate::connectivity::core::register::RegisterFailureKind;
        let dns = preserve_tls_requirement(CellularImsError::new(code::RUNTIME_ALL_PCSCF_FAILED));
        assert_eq!(dns.code(), code::TLS_ENDPOINT_FAILED);
        let failure = RegisterFailure { error: ImsError::new("ims_register_initial_receive_failed"), response: None, auth_rounds: 0 };
        let mapped = preserve_tls_requirement(map_register_failure(&failure));
        assert_eq!(mapped.code(), code::TLS_ENDPOINT_FAILED);
        assert_eq!(mapped.register_failure().unwrap().kind, RegisterFailureKind::Transport);
        for reason in [code::RUNTIME_NOT_RUNNING, code::RUNTIME_UE_WORKER_GENERATION_CHANGED,
            code::BEARER_SESSION_LOST, code::RUNTIME_IMS_BASEBAND_WEDGED]
        {
            assert_eq!(preserve_tls_requirement(CellularImsError::new(reason)).code(), reason);
        }
        assert_eq!(preserve_tls_requirement(CellularImsError::new(code::TLS_HANDSHAKE_FAILED)).code(), code::TLS_HANDSHAKE_FAILED);
    }

    #[test]
    fn required_security_probe_changes_only_local_security_policy_not_shared_profile() {
        let original =
            crate::connectivity::modems::ims::vowifi::profiles::derive_standard_3gpp_profile(
                "204",
                "08",
                crate::connectivity::modems::ims::vowifi::profiles::Standard3gppAccess::LteEpc,
            )
            .unwrap();
        let before = register_variants(original)[0];
        let required = required_security_probe_profile(original).unwrap();
        let candidate = register_variants(&required)[0];
        assert_eq!(required.ims.register.sec_agree_mode, "required");
        assert!(candidate.policy.require_sec_agree && candidate.policy.proxy_require_sec_agree);
        assert_eq!(candidate.authorization, before.authorization);
        assert_eq!(
            candidate.security_client_offer,
            before.security_client_offer
        );
        assert_eq!(
            required.ims.register.security_client_mechanisms,
            original.ims.register.security_client_mechanisms
        );
        assert_eq!(required.ims.domain, original.ims.domain);
        assert_eq!(required.ims.realm, original.ims.realm);
        assert_eq!(required.meta.profile_id, original.meta.profile_id);
        assert_eq!(register_variants(original)[0].policy, before.policy);
        assert!(required_security_probe_profile(&GB_EE_23433).is_err());
        let mut disabled = *original;
        disabled.ims.register.sec_agree_mode = "disabled";
        assert!(required_security_probe_profile(&disabled).is_err());
    }

    #[test]
    fn required_security_missing_server_is_rejected_before_aka_but_protected_refresh_is_allowed() {
        let mut profile = GB_EE_23433;
        profile.ims.register.sec_agree_mode = "required";
        assert!(ensure_required_security_before_aka(&profile, false, false).is_err());
        assert!(ensure_required_security_before_aka(&profile, true, false).is_ok());
        assert!(ensure_required_security_before_aka(&profile, false, true).is_ok());
        profile.ims.register.sec_agree_mode = "supported";
        assert!(ensure_required_security_before_aka(&profile, false, false).is_ok());
    }

    #[test]
    fn production_profile_preparation_is_derived_and_ims_only() {
        let derived =
            crate::connectivity::modems::ims::vowifi::profiles::derive_standard_3gpp_profile(
                "515",
                "02",
                crate::connectivity::modems::ims::vowifi::profiles::Standard3gppAccess::LteEpc,
            )
            .unwrap();
        assert!(runtime_profile_preparation_allowed(
            derived,
            DataSlotMode::UeNativeIms
        ));
        assert!(!runtime_profile_preparation_allowed(
            derived,
            DataSlotMode::UeNativeImsWithData
        ));
        assert!(!runtime_profile_preparation_allowed(
            &GB_EE_23433,
            DataSlotMode::UeNativeIms
        ));
        assert!(!runtime_profile_preparation_allowed(
            &GB_EE_23433,
            DataSlotMode::UeNativeImsWithData
        ));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn profile_probe_admits_only_its_cellular_line_without_changing_defaults() {
        use crate::connectivity::core::ims_access::ImsAccess;
        use crate::connectivity::core::ims_registration_coordinator::ImsRegistrationCoordinator;
        let probe = ImsRegistrationCoordinator::default();
        let ordinary = ImsRegistrationCoordinator::default();
        assert!(probe.admit(ImsAccess::Cellular).await.is_err());
        prepare_profile_probe_admission(&probe).await;
        let permit = probe.admit(ImsAccess::Cellular).await.unwrap();
        drop(permit);
        assert!(probe.admit(ImsAccess::Wlan).await.is_err());
        assert!(ordinary.admit(ImsAccess::Cellular).await.is_err());
        assert!(ordinary.admit(ImsAccess::Wlan).await.is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn profile_probe_unregister_report_does_not_claim_timeout_or_loss_as_confirmed() {
        for (result, expected) in [
            (Some(UnregisterResult::Confirmed), "confirmed"),
            (Some(UnregisterResult::AlreadyExpired), "already_expired"),
            (Some(UnregisterResult::Rejected), "rejected"),
            (Some(UnregisterResult::AccessLost), "access_lost"),
            (None, "timeout"),
        ] {
            assert_eq!(probe_unregister_outcome(result), expected);
        }
    }

    #[test]
    fn security_server_selection_preserves_all_wire_header_values() {
        let profile = GB_EE_23433;
        let offer = "ipsec-3gpp;alg=hmac-sha-1-96;ealg=aes-cbc;prot=esp;mod=trans;spi-c=100;spi-s=101;port-c=5064;port-s=5062;q=0.8";
        let response = format!(
            "SIP/2.0 401 Unauthorized\r\nSecurity-Server: tls;q=0.9\r\nSecurity-Server: {offer}\r\nContent-Length: 0\r\n\r\n"
        );
        let values = sip::header_values(response.as_bytes(), "Security-Server");
        let selected = select_security_server(&profile, &values).unwrap().unwrap();
        assert_eq!(selected.binding.spi_c, 100);
        assert_eq!(selected.algorithms.auth, "hmac(sha1)");
        assert_eq!(selected.verify, format!("tls;q=0.9, {offer}"));
        let stored = select_security_server(&profile, &[selected.verify.clone()])
            .unwrap()
            .unwrap();
        assert_eq!(stored.binding, selected.binding);
        assert_eq!(stored.algorithms, selected.algorithms);
    }

    #[test]
    fn client_offer_preserves_all_explicitly_configured_mechanisms() {
        let mut profile = GB_EE_23433;
        profile.ims.register.security_client_mechanisms = &[
            "hmac-sha-1-96/aes-cbc/esp/trans",
            "hmac-md5-96/null/esp/trans",
        ];
        let binding = SecAgree {
            spi_c: 100,
            spi_s: 101,
            port_c: 5064,
            port_s: 5062,
        };
        let before = CellularImsSecurityClientOffer::Full
            .build(binding, &profile)
            .unwrap();
        profile.ims.register.security_client_mechanisms = &["hmac-sha-1-96/aes-cbc/esp/trans"];
        let single = CellularImsSecurityClientOffer::Full
            .build(binding, &profile)
            .unwrap();
        assert_eq!(before.split(", ").next().unwrap(), single);
        assert!(before.contains("hmac-md5-96"));
        assert_eq!(before.split(", ").count(), 2);
        for value in before.split(", ") {
            assert_eq!(ipsec::parse_security_server(value).unwrap(), binding);
        }
    }

    #[test]
    fn pcscf_binding_and_provider_failures_cannot_fall_through_to_dns_or_sip() {
        assert!(pcscf_observation_allows_fallback(&CellularImsError::new(
            code::RUNTIME_ALL_PCSCF_FAILED,
        )));
        for code in [
            code::BEARER_SESSION_LOST,
            code::RUNTIME_UE_WORKER_GENERATION_CHANGED,
            code::RUNTIME_IMS_BASEBAND_WEDGED,
            code::RUNTIME_IMS_ENDPOINT_UNAVAILABLE,
            code::IP_SETTINGS_MISSING,
            code::COMMAND_FAILED,
        ] {
            assert!(!pcscf_observation_allows_fallback(&CellularImsError::new(
                code
            )));
        }
    }

    #[tokio::test]
    async fn invalid_pcscf_binding_releases_only_the_retained_handle_once() {
        use crate::hardware::devices::transport::{
            ImsBearerError, ImsBearerErrorKind, ImsBearerFailureHint, ImsBearerHandle,
            ImsBearerInfo,
        };
        use std::{
            future::Future,
            pin::Pin,
            sync::atomic::{AtomicUsize, Ordering},
        };
        struct RetainedHandle(Arc<AtomicUsize>);
        impl ImsBearerHandle for RetainedHandle {
            fn check_liveness(&mut self) -> Result<(), ImsBearerError> {
                Err(ImsBearerError {
                    kind: ImsBearerErrorKind::SessionLost,
                    hint: ImsBearerFailureHint::None,
                    detail: "test_owner_changed".into(),
                })
            }
            fn release(self: Box<Self>) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
                Box::pin(async move {
                    self.0.fetch_add(1, Ordering::AcqRel);
                })
            }
        }
        let releases = Arc::new(AtomicUsize::new(0));
        let info = ImsBearerInfo {
            ipv6_address: Some("2001:db8::2".parse().unwrap()),
            ..Default::default()
        };
        let mut bearer = Some(
            native_bearer::adopt_bearer(info, Box::new(RetainedHandle(Arc::clone(&releases))))
                .await
                .unwrap(),
        );
        cleanup_unverified_native_bearer(&mut bearer).await;
        cleanup_unverified_native_bearer(&mut bearer).await;
        assert!(bearer.is_none());
        assert_eq!(releases.load(Ordering::Acquire), 1);
    }

    #[test]
    fn protected_refresh_uses_the_standard_lease_schedule() {
        let registration = RegisteredImsContext::from_response(
            ImsRegistrationAccess::CellularIms,
            b"SIP/2.0 200 OK\r\nExpires: 2767\r\n\r\n",
            2767,
        );
        assert_eq!(registration.lease.refresh_after, Duration::from_secs(2167));
    }

    #[test]
    fn short_protected_lease_keeps_the_existing_refresh_point() {
        let registration = RegisteredImsContext::from_response(
            ImsRegistrationAccess::CellularIms,
            b"SIP/2.0 200 OK\r\nExpires: 600\r\n\r\n",
            600,
        );
        assert_eq!(registration.lease.refresh_after, Duration::from_secs(300));
    }

    #[test]
    fn refresh_transport_timeout_retains_unexpired_registration() {
        let mut registration = RegisteredImsContext::from_response(
            ImsRegistrationAccess::CellularIms,
            b"SIP/2.0 200 OK\r\nExpires: 60\r\n\r\n",
            60,
        );
        registration.registered_at = std::time::SystemTime::now() - Duration::from_secs(10);
        assert_eq!(
            refresh_retry_delay(
                &registration,
                RegistrationLossReason::SignalingTransportLost
            ),
            Some(REGISTER_REFRESH_RETRY_INTERVAL)
        );

        registration.registered_at = std::time::SystemTime::now() - Duration::from_secs(61);
        assert_eq!(
            refresh_retry_delay(
                &registration,
                RegistrationLossReason::SignalingTransportLost
            ),
            None
        );
        assert_eq!(
            refresh_retry_delay(&registration, RegistrationLossReason::NetworkRejected),
            None
        );
        registration.registered_at = std::time::SystemTime::now() - Duration::from_secs(40);
        let delay = refresh_retry_delay(
            &registration,
            RegistrationLossReason::SignalingTransportLost,
        )
        .expect("an unexpired lease remains retryable");
        assert!(delay <= REGISTER_REFRESH_RETRY_INTERVAL);
        assert!(delay > Duration::from_secs(14));
    }

    #[test]
    fn refresh_transport_retry_is_allowed_until_lease_expiry() {
        let mut registration = RegisteredImsContext::from_response(
            ImsRegistrationAccess::CellularIms,
            b"SIP/2.0 200 OK\r\nExpires: 60\r\n\r\n",
            60,
        );
        registration.registered_at = std::time::SystemTime::now() - Duration::from_secs(50);
        let delay = refresh_retry_delay(
            &registration,
            RegistrationLossReason::SignalingTransportLost,
        )
        .expect("the lease has not expired");
        assert!(delay <= Duration::from_secs(10));
        assert!(delay > Duration::from_secs(9));
    }

    #[test]
    fn refresh_cseq_advances_even_after_an_unanswered_request() {
        assert_eq!(advance_register_cseq(42, 42), 43);
        assert_eq!(advance_register_cseq(43, 42), 43);
        assert_eq!(advance_register_cseq(u32::MAX, u32::MAX), u32::MAX);
    }

    #[test]
    fn refresh_authorization_recomputes_digest_and_commits_nextnonce() {
        let challenge = digest_aka::DigestChallenge {
            realm: "ims.example".to_string(),
            nonce: "nonce-a".to_string(),
            algorithm: "AKAv1-MD5".to_string(),
            qop: Some("auth".to_string()),
            opaque: None,
            proxy: false,
            stale: false,
        };
        let aka = crate::connectivity::modems::ims::vowifi::qmi_uim::UsimAkaApduResult {
            res: b"Circle Of Life".to_vec(),
            ck: Vec::new(),
            ik: Vec::new(),
            auts: None,
        };
        let identity = ImsIdentity {
            private_user: "user@ims.example".to_string(),
            public_uri: "sip:+15551234567@ims.example".to_string(),
            contact_user: "user".to_string(),
            home_domain: "ims.example".to_string(),
            contact_user_phone: false,
        };
        let mut authorization = CellularImsRefreshAuthorization::new(challenge, aka);

        let first = authorization
            .authorization_for(&identity, "sip:ims.example")
            .unwrap();
        let second = authorization
            .authorization_for(&identity, "sip:ims.example")
            .unwrap();
        assert!(first.contains("nc=00000001"));
        assert!(second.contains("nc=00000002"));
        assert_ne!(first, second, "each refresh must carry a new digest proof");

        assert!(authorization.apply_success_authentication_info(
            b"SIP/2.0 200 OK\r\nAuthentication-Info: nextnonce=\"nonce-b\"\r\n\r\n"
        ).unwrap());
        let after_nextnonce = authorization
            .authorization_for(&identity, "sip:ims.example")
            .unwrap();
        assert!(after_nextnonce.contains("nonce=\"nonce-b\""));
        assert!(after_nextnonce.contains("nc=00000001"));
    }

    #[test]
    fn refresh_authorization_uses_proxy_authentication_info_for_407() {
        let challenge = digest_aka::DigestChallenge {
            realm: "ims.example".to_string(),
            nonce: "nonce-a".to_string(),
            algorithm: "AKAv1-MD5".to_string(),
            qop: Some("auth".to_string()),
            opaque: None,
            proxy: true,
            stale: false,
        };
        let aka = crate::connectivity::modems::ims::vowifi::qmi_uim::UsimAkaApduResult {
            res: b"Circle Of Life".to_vec(),
            ck: Vec::new(),
            ik: Vec::new(),
            auts: None,
        };
        let mut authorization = CellularImsRefreshAuthorization::new(challenge, aka);
        let identity = ImsIdentity {
            private_user: "user@ims.example".into(),
            public_uri: "sip:user@ims.example".into(),
            contact_user: "user".into(),
            home_domain: "ims.example".into(),
            contact_user_phone: false,
        };
        authorization.authorization_for(&identity, "sip:ims.example").unwrap();
        assert!(authorization.apply_success_authentication_info(
            b"SIP/2.0 200 OK\r\nProxy-Authentication-Info: nextnonce=\"nonce-proxy\"\r\n\r\n"
        ).unwrap());
        assert_eq!(authorization.challenge.nonce, "nonce-proxy");
        assert_eq!(authorization.nonce_count, 0);
    }

    #[tokio::test]
    async fn profile_switch_aborts_listener_and_releases_line_scoped_registration() {
        let live = CellularImsLiveHandle::new();
        let runtime = Arc::new(CellularImsRuntime::new());
        let supplementary = Arc::new(SupplementaryRuntime::for_line("line-profile-switch"));
        supplementary
            .begin_mwi_subscription(ImsRegistrationAccess::CellularIms)
            .await;
        live.bind_supplementary(Arc::clone(&supplementary));

        let candidate = ImsProfileCandidate {
            source: crate::platform::config::ImsProfileSource::Database,
            profile_id: Some("profile-a".to_string()),
        };
        runtime.begin_profile_attempt_batch().await;
        runtime.begin_profile_attempt(1, &candidate).await;
        runtime
            .update(|state| {
                state.phase = CellularImsPhase::Registered;
                state.stage = CellularImsStage::Registered;
                state.registration_mode = RegistrationMode::Ipsec;
                state.pcscf = Some("192.0.2.10:5060".to_string());
                state.profile_id = Some("effective-profile-a".to_string());
                state.profile_source = Some("database".to_string());
                state.public_uri = Some("sip:user@example.test".to_string());
                state.retry_attempt = 1;
                state.retry_max = 3;
            })
            .await;
        runtime
            .finish_profile_attempt(1, &candidate, "failed", None)
            .await;
        let generation = runtime.generation();

        let listener = tokio::spawn(std::future::pending::<()>());
        let listener_abort = listener.abort_handle();
        *live.listener.lock().await = Some(listener);

        cleanup_live_for_profile_switch(&live, &runtime).await;
        tokio::task::yield_now().await;

        assert!(live.listener.lock().await.is_none());
        assert!(listener_abort.is_finished(), "old listener must be aborted");
        assert!(
            !supplementary
                .owns_mwi_subscription(ImsRegistrationAccess::CellularIms)
                .await,
            "the old profile must not retain supplementary registration ownership"
        );
        assert_eq!(runtime.generation(), generation);
        let status = runtime.status().await;
        assert_eq!(status.profile_candidate_index, Some(1));
        assert_eq!(status.profile_attempt_results.len(), 1);
        assert_eq!(status.retry_attempt, 1);
        assert_eq!(status.retry_max, 3);
        assert_eq!(status.phase, "starting");
        assert!(status.pcscf.is_none());
        assert!(status.profile_id.is_none());
        assert!(status.profile_source.is_none());
        assert!(status.public_uri.is_none());
    }

    #[test]
    fn carrier_profile_failures_are_not_reported_as_sim_identity_failures() {
        assert_eq!(
            failure_stage(&CellularImsError::with_detail(
                code::CARRIER_PROFILE_MISSING,
                "home_plmn:46000:access:lte_epc:no_ready_profile",
            )),
            Some(CellularImsStage::CarrierProfile)
        );
        assert_eq!(
            failure_stage(&CellularImsError::new(code::MM_IMSI_MISSING)),
            Some(CellularImsStage::Identity)
        );
        for error_code in [
            code::BEARER_NETDEV_RUNTIME_ERROR,
            code::BEARER_NETDEV_NOT_UP,
            code::BEARER_NETDEV_NOT_READY,
        ] {
            assert_eq!(
                failure_stage(&CellularImsError::new(error_code)),
                Some(CellularImsStage::IpConfig)
            );
        }
    }

    fn register_variant(label: &str) -> CellularImsRegisterVariant {
        *CELLULAR_IMS_REGISTER_VARIANTS
            .iter()
            .find(|variant| variant.label == label)
            .unwrap_or_else(|| panic!("missing REGISTER variant: {label}"))
    }

    /// Preserve the field-tested compatibility ladder for explicit/older
    /// profiles that omit initial Authorization. New standards-derived LTE
    /// profiles identify the AKA user in their first REGISTER instead.
    fn legacy_derived_without_initial_authorization(mcc: &str, mnc: &str) -> CarrierProfile {
        let mut profile =
            *crate::connectivity::modems::ims::vowifi::profiles::derive_standard_3gpp_profile(
                mcc,
                mnc,
                crate::connectivity::modems::ims::vowifi::profiles::Standard3gppAccess::LteEpc,
            )
            .expect("legacy LTE profile fixture");
        profile.ims.register.initial_authorization = "none";
        profile.ims.register.require_sec_agree_headers = false;
        profile.ims.register.proxy_require_sec_agree_headers = false;
        profile
    }

    fn test_audio_offer(endpoint: SocketAddr, direction: MediaDirection) -> MediaOffer {
        let sdp = format!(
            "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=call\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0 101\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:101 telephone-event/8000\r\na=fmtp:101 0-16\r\na={}\r\n",
            endpoint.port(),
            direction.as_str()
        );
        MediaOffer {
            audio_endpoint: endpoint,
            audio: parse_audio_sdp(sdp.as_bytes()).unwrap(),
            video: None,
            dtmf: DtmfCapabilities {
                rtp_event: Some(RtpTelephoneEvent {
                    payload_type: 101,
                    clock_rate: 8000,
                    events: Some("0-16".into()),
                }),
                sip_info: true,
                preferred: DtmfSource::RtpEvent,
            },
        }
    }

    fn test_network_audio_sdp(endpoint: SocketAddr, direction: MediaDirection) -> String {
        format!(
            "v=0\r\no=- 2 2 IN IP4 127.0.0.1\r\ns=call\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0 96\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:96 telephone-event/8000\r\na=fmtp:96 0-16\r\na={}\r\n",
            endpoint.port(),
            direction.as_str()
        )
    }

    async fn recv_test_sip(socket: &tokio::net::UdpSocket) -> Vec<u8> {
        let mut frame = vec![0u8; 65_535];
        let (len, _) = tokio::time::timeout(Duration::from_secs(1), socket.recv_from(&mut frame))
            .await
            .expect("timed out waiting for VoLTE SIP frame")
            .unwrap();
        frame.truncate(len);
        frame
    }

    pub(super) async fn test_voice_session() -> (
        CellularImsLiveHandle,
        Arc<CellularImsRuntime>,
        tokio::net::UdpSocket,
    ) {
        let pcscf = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let pcscf_addr = pcscf.local_addr().unwrap();
        let channel = CellularImsSipChannel::bind(
            ImsRoute {
                local_addr: "127.0.0.1:0".parse().unwrap(),
                pcscf_addr,
                transport: SipTransport::Udp,
            },
            None,
            None,
        )
        .unwrap();
        let profile = &crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;
        let live = CellularImsLiveHandle::new();
        let test_worker = UeWorkerHandle::for_line(
            "volte-dialog-matrix",
            crate::platform::netns::NetnsName::for_line(
                crate::platform::netns::DEFAULT_NAMESPACE_PREFIX,
                "volte-dialog-matrix",
            ),
        );
        test_worker.enable_test_net_config().await;
        let test_binding = test_worker.bind();
        let identity = ImsIdentity {
            private_user: "234330000000001@ims.example".into(),
            public_uri: "sip:+441234567890@ims.example".into(),
            contact_user: "234330000000001".into(),
            home_domain: "ims.example".into(),
            contact_user_phone: false,
        };
        let test_card = UiccCardBinding {
            endpoint: "/dev/null".into(), slot: 1, owner: "test-owner".into(),
            iccid: "synthetic-voice-card".into(), imsi: "234330000000001".into(),
        };
        uicc_ims::register_test_binding("test", test_card.clone());
        *live.session.lock().await = Some(CellularImsLiveSession {
            channel,
            registration_identity: identity.clone(),
            identity,
            registration: RegisteredImsContext::from_response(
                ImsRegistrationAccess::CellularIms,
                b"SIP/2.0 200 OK\r\nExpires: 3600\r\nContent-Length: 0\r\n\r\n",
                3600,
            ),
            bearer: BearerConnection {
                path: "/org/freedesktop/ModemManager1/Bearer/1".into(),
                interface: "lo".into(),
                ip_type: "ipv4".into(),
                settings: crate::connectivity::modems::ims::cellular_ims::pcscf::ImsIpSettings {
                    ipv4_address: Some("127.0.0.1".parse().unwrap()),
                    ..Default::default()
                },
                ipv4_prefix: Some(8),
                ipv6_prefix: None,
                mtu: None,
            },
            native_bearer: None,
            data_slot_mode: DataSlotMode::UeNativeIms,
            pcscf_reporting_cid: None,
            ims_profile_lease: None,
            pcscf: pcscf_addr,
            selected_endpoint: PcscfEndpoint { socket: pcscf_addr, source: super::super::pcscf::PcscfSource::Profile,
                host: None, transport: PcscfTransport::Udp, tls_authority: None, ttl: None, srv_priority: None, srv_weight: None },
            video_capability_enabled: false,
            dynamic_visited_network_fallback: false,
            endpoint_retries: Arc::new(Mutex::new(super::super::register_retry::EndpointRetryState::default())),
            ip_family: "ipv4",
            xfrm_plan: None,
            retired_xfrm_plan: None,
            xfrm_worker: test_worker.clone(),
            network_worker: test_worker.clone(),
            worker_binding: test_binding,
            register_ids: RequestIds::fresh(1),
            next_register_cseq: 2,
            refresh_authorization: None,
            security_client: Some("ipsec-3gpp;alg=hmac-md5-96;ealg=null;prot=esp;mod=trans;spi-c=1;spi-s=2;port-c=5064;port-s=5063".into()),
            sip_instance: "urn:uuid:00000000-0000-4000-8000-000000000000".into(),
            security_binding: SecAgree {
                spi_c: 1,
                spi_s: 2,
                port_c: 5060,
                port_s: 5062,
            },
            register_variant: register_variant("reference_sms_sec_agree"),
            device: CellularImsDeviceBinding {
                line_id: "volte-dialog-matrix".into(),
                modem_id: "test".into(),
                qmi_device: "/dev/null".into(),
                uim_slot: 1,
                equipment_identifier: "490154203237518".into(),
            },
            aka_aid: Vec::new(),
            provisioning: uicc_ims::provisioning::default_for_test("test", &test_card),
            auth_binding: Some(test_card),
            profile,
            effective_ims: resolve_effective_ims_profile(profile, None),
            visited_network_header: None,
            access_network: None,
            media_operator_creator: crate::connectivity::core::media::test_operator_socket_creator(
            ),
            voice_calls: HashMap::new(),
            mwi_subscription: None,
            reg_event: live_reg_event::Observer::default(),
            identity_refresh: None,
            identity_stale: false,
            diagnostic_scope: None,
        });
        (live, Arc::new(CellularImsRuntime::new()), pcscf)
    }

    #[tokio::test]
    async fn incoming_cost_gate_rejects_before_immediate_answer() {
        let (live, runtime, pcscf) = test_voice_session().await;
        let _commands = live.operator.subscribe_commands();
        live.operator.set_ready(true);
        live.operator
            .set_trunk_local_ip(Some("127.0.0.1".parse().unwrap()));
        live.operator
            .set_incoming_mode(crate::platform::config::TrunkIncomingMode::BoundImmediate);
        live.operator.set_incoming_call_allowed(false);
        let invite = b"INVITE sip:callee@ims.test SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:5060;branch=z9hG4bKcost\r\nFrom: <sip:caller@ims.test>;tag=remote\r\nTo: <sip:callee@ims.test>\r\nCall-ID: incoming-cost\r\nCSeq: 1 INVITE\r\nContent-Length: 0\r\n\r\n";
        let mut guard = live.session.lock().await;
        let session = guard.as_mut().unwrap();
        assert!(begin_incoming_operator_call(
            &live,
            &runtime,
            session,
            invite,
            "incoming-cost".into()
        )
        .await
        .unwrap());
        let mut frame = [0; 4096];
        let (length, _) = tokio::time::timeout(Duration::from_secs(1), pcscf.recv_from(&mut frame))
            .await
            .unwrap()
            .unwrap();
        assert!(frame[..length].starts_with(b"SIP/2.0 480"));
        assert!(
            session.voice_calls.is_empty(),
            "no answered dialog or media relay"
        );
    }

    #[test]
    fn reference_sms_sec_agree_variant_is_attempted_first() {
        let first = CELLULAR_IMS_REGISTER_VARIANTS[0];

        assert_eq!(first.label, "reference_sms_sec_agree");
        assert_eq!(first.authorization, CellularImsInitialAuthorization::None);
        assert_eq!(first.policy, sip::RegisterRequestPolicy::LEGACY);
        assert_eq!(
            first.security_client_offer,
            CellularImsSecurityClientOffer::Full
        );
    }

    #[test]
    fn production_register_variants_keep_identity_in_generic_second_attempt() {
        use crate::connectivity::modems::ims::vowifi::profiles::{derive_standard_3gpp_profile, Standard3gppAccess};
        let mut profile = *derive_standard_3gpp_profile("001", "01", Standard3gppAccess::LteEpc).unwrap();
        profile.ims.register.require_sec_agree_headers = false;
        profile.ims.register.proxy_require_sec_agree_headers = false;
        profile.ims.register.include_visited_network = true;
        profile.ims.register.include_route_header = true;
        profile.ims.register.always_add_sip_instance = false;
        let variants = register_variants(&profile);
        assert_eq!(variants.len(), 5);
        assert_eq!(
            variants[0].label,
            profile.ims.register.live_header_variant_set
        );
        assert_eq!(variants[1].label, "generic_ims_register_fallback");
        assert_eq!(
            variants[1].authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );
        assert!(variants[1].policy.advertise_sec_agree);
        assert!(!variants[1].policy.require_sec_agree);
        assert_eq!(
            variants[2].label,
            "ims_features_aka_uri_first_no_visited_network"
        );
        assert!(!variants[2].policy.include_visited_network);
        assert!(!variants[3].policy.include_access_network_info);
        assert!(!variants[4].policy.include_route_header);
        assert!(variants
            .iter()
            .all(|variant| !variant.policy.include_sip_instance));
    }

    /// A profile that starts unauthenticated must still end up offering an empty
    /// AKA Authorization.
    ///
    /// TS 24.229 §5.1.1.2.2 wants the first REGISTER unauthenticated, so the
    /// derived and catalog profiles set `initial_authorization: "none"`. Some
    /// cores answer 400/421 to every unauthenticated shape and only challenge
    /// once an empty AKA is present -- observed on Maxis (50212), where the
    /// sequence reaching 200 OK ends `+empty AKA -> 401 -> AKA`. Without a
    /// candidate carrying it, `auth_rounds` stays 0 and the leg dies on a
    /// terminal 400 having never been challenged, which is exactly what the
    /// device logged.
    #[test]
    fn an_unauthenticated_profile_still_offers_an_empty_aka_last_resort() {
        let mut profile = crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;
        profile.ims.register.initial_authorization = "none";

        let variants = register_variants(&profile);

        // Every earlier candidate stays unauthenticated, so no operator loses
        // its RFC-correct first attempt.
        let last = variants.last().expect("ladder is never empty");
        assert!(
            variants[..variants.len() - 1]
                .iter()
                .all(|variant| variant.authorization == CellularImsInitialAuthorization::None),
            "only the final candidate may pre-fill Authorization: {:?}",
            variants.iter().map(|v| v.label).collect::<Vec<_>>()
        );

        assert_eq!(last.label, "ims_features_empty_aka_last_resort");
        assert_eq!(
            last.authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );
        // The empty AKA must arrive *with* the sec-agree headers. Measured on the
        // device: a candidate carrying only the empty AKA is answered 421
        // (Require: sec-agree missing), because the working sequence is
        // cumulative rather than a set of independent steps.
        assert!(last.policy.advertise_sec_agree);
        assert!(last.policy.require_sec_agree);
        assert!(last.policy.proxy_require_sec_agree);
    }

    /// A profile that already starts from an empty AKA gains no extra candidate:
    /// its shapes carry one already, so appending a duplicate would waste an
    /// attempt from the session-wide candidate budget.
    #[test]
    fn a_profile_already_using_empty_aka_gains_no_extra_candidate() {
        let mut profile = crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;
        profile.ims.register.initial_authorization = "aka_empty";

        let variants = register_variants(&profile);

        assert!(
            variants
                .iter()
                .all(|variant| variant.label != "ims_features_empty_aka_last_resort"),
            "no last-resort candidate is needed: {:?}",
            variants.iter().map(|v| v.label).collect::<Vec<_>>()
        );
        // Empty AKA identifies the subscriber without a computed challenge
        // response. Header compatibility fallbacks must preserve that identity.
        assert!(variants.iter().all(|variant|
            variant.authorization == CellularImsInitialAuthorization::UriFirstEmptyAka));
    }

    #[test]
    fn register_fallback_never_reenables_explicitly_disabled_profile_capabilities() {
        let mut profile = crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;
        profile.ims.register.include_mmtel_features = false;
        profile.ims.register.include_route_header = false;
        profile.ims.register.always_add_sip_instance = false;

        let variants = register_variants(&profile);

        assert!(variants.iter().all(|variant| {
            !variant.policy.include_mmtel_features
                && !variant.policy.include_route_header
                && !variant.policy.include_sip_instance
        }));
        assert!(variants
            .iter()
            .all(|variant| variant.label != "generic_ims_register_no_route"));
        assert!(variants
            .iter()
            .all(|variant| variant.label != "generic_ims_register_no_instance"));
    }

    /// Prove an explicit carrier `omit` reaches the wire, not just the policy.
    ///
    /// The existing coverage stops at `RegisterPolicyRecord` (catalog v7) and at
    /// `RegisterRequestPolicy` (`register_fallback_never_reenables_...`). This
    /// walks the whole chain a real registration uses — record → `intern()` →
    /// `register_variants()` → REGISTER bytes — and asserts the headers are
    /// absent from the built request in every phase, for every variant the
    /// fallback ladder would try.
    #[test]
    fn omitted_register_switches_are_absent_from_the_built_request() {
        use crate::connectivity::core::context::{ImsIdentity, ImsRoute, SipTransport};
        use crate::connectivity::modems::ims::vowifi::profile_record::CarrierProfileRecord;

        let mut record = CarrierProfileRecord::from_profile(&GB_EE_23433);
        // A distinct id: `intern()` caches per profile_id and other tests in
        // this binary intern the unmodified GB_EE_23433.
        record.meta.profile_id = "test-omit-e2e-23433".to_string();
        record.ims.register.include_pani_initial = false;
        record.ims.register.include_pani_authenticated = false;
        record.ims.register.include_route_header = false;
        record.ims.register.include_p_preferred_identity = false;
        record.ims.register.always_add_sip_instance = false;
        record.ims.register.enable_cellular_network_info = false;
        record.ims.register.require_sec_agree_headers = false;
        record.ims.register.proxy_require_sec_agree_headers = false;
        record.ims.register.sec_agree_mode = "disabled".to_string();
        record.validate().expect("omit record must stay valid");

        let profile = record.intern();
        let identity = ImsIdentity {
            private_user: "310410123456789@ims.mnc410.mcc310.3gppnetwork.org".to_string(),
            public_uri: "sip:+15551230000@ims.mnc410.mcc310.3gppnetwork.org".to_string(),
            contact_user: "+15551230000".to_string(),
            home_domain: "ims.mnc410.mcc310.3gppnetwork.org".to_string(),
            contact_user_phone: true,
        };
        // A P-CSCF address is present on purpose: Route is only suppressed by
        // the profile switch, so a test without one would pass vacuously.
        let route = ImsRoute {
            local_addr: "10.0.0.2:5060".parse().expect("local addr"),
            pcscf_addr: "10.0.0.1:5060".parse().expect("pcscf addr"),
            transport: SipTransport::Udp,
        };

        let variants = register_variants(profile);
        assert!(
            !variants.is_empty(),
            "the ladder must offer at least one variant"
        );

        for variant in &variants {
            for phase in [
                sip::RegisterPhase::Initial,
                sip::RegisterPhase::Authenticated,
                sip::RegisterPhase::Refresh,
            ] {
                let frame = sip::build_register_from_profile_with_target_visited_and_access(
                    profile,
                    sip::RegisterTarget::from_profile(profile),
                    phase,
                    &identity,
                    &route,
                    &sip::RequestIds::fresh(1),
                    profile.ims.register.expires_seconds,
                    None,
                    None,
                    None,
                    "urn:uuid:test-omit-e2e",
                    variant.policy,
                    None,
                    None,
                );
                let text = String::from_utf8_lossy(&frame);
                let label = variant.label;
                let where_ = format!("variant {label}, phase {phase:?}");

                for header in [
                    "P-Access-Network-Info",
                    "Cellular-Network-Info",
                    "P-Preferred-Identity",
                    "Route",
                    "Security-Client",
                    "Security-Verify",
                ] {
                    assert_eq!(
                        sip::header_value(&frame, header),
                        None,
                        "{header} must be absent ({where_}) in:\n{text}"
                    );
                }

                for header in ["Require", "Proxy-Require"] {
                    let value = sip::header_value(&frame, header).unwrap_or_default();
                    assert!(
                        !value.contains("sec-agree"),
                        "{header} must not require sec-agree ({where_}), got {value:?}"
                    );
                }

                let contact = sip::header_value(&frame, "Contact")
                    .unwrap_or_else(|| panic!("Contact is mandatory ({where_})"));
                assert!(
                    !contact.contains("+sip.instance"),
                    "Contact must not carry +sip.instance ({where_}), got {contact:?}"
                );
            }
        }
    }

    /// A SIM override must not be able to resurrect an omitted header.
    ///
    /// This is structural rather than incidental: `ImsAccessOverride` carries
    /// only addressing, DNS and IMSI fields, and the override path resolves to
    /// `EffectiveImsProfile`, which has no register policy at all. The builder
    /// takes header policy from `&CarrierProfile` and addressing from a separate
    /// `RegisterTarget`, so an override can change *where* REGISTER is sent but
    /// never *which headers* it carries.
    ///
    /// The override here is deliberately populated and its effect asserted, so
    /// the test cannot pass merely because the override was ignored.
    #[test]
    fn a_sim_override_cannot_resurrect_an_omitted_register_header() {
        use crate::connectivity::core::context::{ImsIdentity, ImsRoute, SipTransport};
        use crate::connectivity::modems::ims::effective_profile::{
            resolve_effective_ims_profile_for_access, EffectiveImsAccess,
        };
        use crate::connectivity::modems::ims::profile_override::{ImsAccessOverride, SimOverride};
        use crate::connectivity::modems::ims::vowifi::profile_record::CarrierProfileRecord;

        let mut record = CarrierProfileRecord::from_profile(&GB_EE_23433);
        record.meta.profile_id = "test-omit-vs-override".to_string();
        record.ims.register.include_pani_initial = false;
        record.ims.register.include_pani_authenticated = false;
        record.ims.register.include_route_header = false;
        record.ims.register.include_p_preferred_identity = false;
        record.ims.register.always_add_sip_instance = false;
        record.ims.register.enable_cellular_network_info = false;
        record.ims.register.require_sec_agree_headers = false;
        record.ims.register.proxy_require_sec_agree_headers = false;
        record.ims.register.sec_agree_mode = "disabled".to_string();
        record.validate().expect("omit record must stay valid");
        let profile = record.intern();

        let override_ = SimOverride {
            ims_cellular: ImsAccessOverride {
                domain: Some("override.ims.example".to_string()),
                realm: Some("override.realm.example".to_string()),
                registrar: Some("sip:registrar.override.example".to_string()),
                pcscf: Some(vec!["10.9.9.9:5060".to_string()]),
                ..Default::default()
            },
            ..Default::default()
        };
        let effective = resolve_effective_ims_profile_for_access(
            profile,
            Some(&override_),
            EffectiveImsAccess::CellularIms,
        );

        // Prove the override really is in force before asserting what it cannot
        // reach. Without this the test would pass on an ignored override.
        assert_eq!(effective.domain.value, "override.ims.example");
        assert_eq!(effective.realm.value, "override.realm.example");
        assert_eq!(
            effective.registrar.as_ref().map(|field| &field.value),
            Some(&"sip:registrar.override.example".to_string())
        );

        let identity = ImsIdentity {
            private_user: "234331234567890@ims.mnc033.mcc234.3gppnetwork.org".to_string(),
            public_uri: "sip:+447700900000@ims.mnc033.mcc234.3gppnetwork.org".to_string(),
            contact_user: "+447700900000".to_string(),
            home_domain: "ims.mnc033.mcc234.3gppnetwork.org".to_string(),
            contact_user_phone: true,
        };
        let route = ImsRoute {
            local_addr: "10.0.0.2:5060".parse().expect("local addr"),
            pcscf_addr: "10.0.0.1:5060".parse().expect("pcscf addr"),
            transport: SipTransport::Udp,
        };

        for variant in &register_variants(profile) {
            for phase in [
                sip::RegisterPhase::Initial,
                sip::RegisterPhase::Authenticated,
                sip::RegisterPhase::Refresh,
            ] {
                let frame = sip::build_register_from_profile_with_target_visited_and_access(
                    profile,
                    effective_register_target(&effective),
                    phase,
                    &identity,
                    &route,
                    &sip::RequestIds::fresh(1),
                    profile.ims.register.expires_seconds,
                    None,
                    None,
                    None,
                    "urn:uuid:test-omit-vs-override",
                    variant.policy,
                    None,
                    None,
                );
                let label = variant.label;
                let where_ = format!("variant {label}, phase {phase:?}");

                for header in [
                    "P-Access-Network-Info",
                    "Cellular-Network-Info",
                    "P-Preferred-Identity",
                    "Route",
                    "Security-Client",
                    "Security-Verify",
                ] {
                    assert_eq!(
                        sip::header_value(&frame, header),
                        None,
                        "{header} must stay omitted under a SIM override ({where_})"
                    );
                }

                // The override's addressing did land, which is what an override
                // is allowed to change.
                let text = String::from_utf8_lossy(&frame);
                assert!(
                    text.contains("override.ims.example")
                        || text.contains("registrar.override.example"),
                    "the override's addressing must reach the request ({where_}) in:\n{text}"
                );
            }
        }
    }

    #[test]
    fn derived_profile_register_variants_do_not_originate_visited_network() {
        let profile =
            crate::connectivity::modems::ims::vowifi::profiles::derive_standard_3gpp_profile(
                "460",
                "00",
                crate::connectivity::modems::ims::vowifi::profiles::Standard3gppAccess::LteEpc,
            )
            .expect("derived LTE profile");
        let variants = register_variants(&profile);

        // IMS AKA identifies the private user before a challenge. Do not defer
        // that standards requirement to a last resort behind a terminal 403.
        assert_eq!(
            variants[0].authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );
        assert!(!variants
            .iter()
            .any(|variant| variant.label == "ims_features_empty_aka_last_resort"));
        assert!(variants
            .iter()
            .all(|variant| !variant.policy.include_visited_network));
    }

    #[test]
    fn derived_cellular_first_offer_declares_security_before_auth_and_retains_generic_fallback() {
        use crate::connectivity::modems::ims::vowifi::profiles::{
            derive_standard_3gpp_profile, Standard3gppAccess,
        };
        for (mcc, mnc) in [("204", "08"), ("515", "02"), ("460", "11")] {
            let profile =
                derive_standard_3gpp_profile(mcc, mnc, Standard3gppAccess::LteEpc).unwrap();
            let variants = register_variants(profile);
            let first = variants[0];
            assert!(
                first.policy.advertise_sec_agree
                    && first.policy.require_sec_agree
                    && first.policy.proxy_require_sec_agree
            );
            assert_eq!(
                first.authorization,
                CellularImsInitialAuthorization::UriFirstEmptyAka
            );
            assert_eq!(
                first.security_client_offer,
                CellularImsSecurityClientOffer::Full
            );
            assert_eq!(
                profile.ims.register.sec_agree_mode, "auto",
                "do not make every legacy fallback IPsec-only"
            );
            assert!(
                !first.server_required_sec_agree,
                "a local declaration is not a server demand"
            );
            for status in [400, 403] {
                let failure = RegisterFailure {
                    error: ImsError::new("ims_register_initial_unexpected_status"),
                    response: Some(format!("SIP/2.0 {status} Rejected\r\n\r\n").into_bytes()),
                    auth_rounds: 0,
                };
                assert!(next_dynamic_register_variant(profile, first, &failure).is_none());
            }
            assert_eq!(variants[1].label, "generic_ims_register_fallback");
            assert!(
                !variants[1].policy.require_sec_agree
                    && !variants[1].policy.proxy_require_sec_agree
            );
            assert!(!pre_authentication_variant_failure(&RegisterFailure {
                error: ImsError::new("ims_register_auth_rejected"),
                response: Some(b"SIP/2.0 401 Unauthorized\r\n\r\n".to_vec()),
                auth_rounds: 1,
            }));
            let wifi =
                derive_standard_3gpp_profile(mcc, mnc, Standard3gppAccess::WifiEpdg).unwrap();
            assert!(
                !wifi.ims.register.require_sec_agree_headers
                    && !wifi.ims.register.proxy_require_sec_agree_headers
            );
        }
    }

    #[test]
    fn standard_derived_cellular_initial_register_identifies_aka_user() {
        let profile =
            crate::connectivity::modems::ims::vowifi::profiles::derive_standard_3gpp_profile(
                "454",
                "00",
                crate::connectivity::modems::ims::vowifi::profiles::Standard3gppAccess::LteEpc,
            )
            .unwrap();
        let variant = register_variants(profile)[0];
        let identity = ImsIdentity {
            private_user: format!("test-subscriber@{}", profile.ims.domain),
            public_uri: format!("sip:test-subscriber@{}", profile.ims.domain),
            contact_user: "test-subscriber".into(),
            home_domain: profile.ims.domain.into(),
            contact_user_phone: false,
        };
        let route = ImsRoute {
            local_addr: "[2001:db8::2]:5060".parse().unwrap(),
            pcscf_addr: "[2001:db8::1]:5060".parse().unwrap(),
            transport: SipTransport::Udp,
        };
        let request_uri = sip::register_request_uri(profile, &route);
        let authorization = variant
            .authorization
            .build(profile.ims.realm, &identity, &request_uri)
            .expect("initial IMS AKA identity");
        let security_client = variant
            .security_client_offer
            .build(offered_security(5060, 5062), profile)
            .unwrap();
        let request = sip::build_register_from_profile_with_target_visited_and_access(
            profile,
            sip::RegisterTarget::from_profile(profile),
            sip::RegisterPhase::Initial,
            &identity,
            &route,
            &RequestIds::fresh(1),
            profile.ims.register.expires_seconds,
            Some(&authorization),
            Some(&security_client),
            None,
            "urn:uuid:00000000-0000-4000-8000-000000000000",
            variant.policy,
            None,
            None,
        );
        let authorization = sip::header_value(&request, "Authorization").unwrap();
        for directive in [
            format!("username=\"{}\"", identity.private_user),
            format!("realm=\"{}\"", profile.ims.realm),
            format!("uri=\"{request_uri}\""),
            "nonce=\"\"".into(),
            "response=\"\"".into(),
        ] {
            assert!(authorization.contains(&directive), "missing {directive}");
        }
        assert!(sip::header_value(&request, "Security-Client").is_some());
        assert!(sip::header_value(&request, "Security-Verify").is_none());
        assert_eq!(
            sip::header_value(&request, "Require").as_deref(),
            Some("sec-agree")
        );
        assert_eq!(
            sip::header_value(&request, "Proxy-Require").as_deref(),
            Some("sec-agree")
        );
        let forbidden = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(
                b"SIP/2.0 403 Forbidden\r\nWarning: 399 ims \"Authentication Failure\"\r\nContent-Length: 0\r\n\r\n".to_vec(),
            ),
            auth_rounds: 0,
        };
        assert!(next_dynamic_register_variant(profile, variant, &forbidden).is_none());
        assert!(!pre_authentication_variant_failure(&forbidden));
    }

    #[test]
    fn legacy_omitted_authorization_profiles_keep_the_bounded_last_resort() {
        let profile = legacy_derived_without_initial_authorization("460", "00");
        let variants = register_variants(&profile);
        assert_eq!(variants.len(), 5);
        assert_eq!(
            variants[0].authorization,
            CellularImsInitialAuthorization::None
        );
        assert_eq!(
            variants.last().map(|variant| variant.label),
            Some("ims_features_empty_aka_last_resort")
        );
    }

    #[test]
    fn cellular_ims_refresh_starts_without_initial_empty_aka_authorization() {
        let profile = &crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;
        let variant = register_variant("ims_features_aka_uri_first");
        let identity = ImsIdentity {
            private_user: "234330000000001@ims.example".into(),
            public_uri: "sip:+441234567890@ims.example".into(),
            contact_user: "234330000000001".into(),
            home_domain: "ims.example".into(),
            contact_user_phone: false,
        };
        let route = ImsRoute {
            local_addr: "10.0.0.2:5063".parse().unwrap(),
            pcscf_addr: "10.0.0.1:6000".parse().unwrap(),
            transport: SipTransport::Udp,
        };
        let binding = SecAgree {
            spi_c: 0x0102_0304,
            spi_s: 0x0506_0708,
            port_c: 5064,
            port_s: 5063,
        };
        let security = binding.security_client_value();
        let request = sip::build_register_from_profile_with_target_visited_and_access(
            profile,
            sip::RegisterTarget {
                domain: "ims.example",
                realm: "ims.example",
                registrar: None,
            },
            sip::RegisterPhase::Refresh,
            &identity,
            &route,
            &RequestIds::fresh(3),
            3306,
            None,
            Some(&security),
            Some(&security),
            "urn:uuid:00000000-0000-4000-8000-000000000000",
            sip::RegisterRequestPolicy {
                require_sec_agree: true,
                proxy_require_sec_agree: true,
                ..variant.policy
            },
            None,
            None,
        );
        assert!(sip::header_value(&request, "Authorization").is_none());
        assert!(sip::header_value(&request, "Security-Client").is_some());
        assert!(sip::header_value(&request, "Security-Verify").is_some());
    }
    #[test]
    fn register_candidate_ladder_stops_after_authentication() {
        let failure = RegisterFailure {
            error: ImsError::new("ims_register_authenticated_unexpected_status"),
            response: Some(b"SIP/2.0 400 Bad Request\r\nContent-Length: 0\r\n\r\n".to_vec()),
            auth_rounds: 1,
        };

        assert!(!pre_authentication_variant_failure(&failure));
    }

    #[test]
    fn refresh_offer_keeps_port_us_and_changes_port_uc() {
        let profile = &GB_EE_23433;
        let old = SecAgree {
            spi_c: 0x1001,
            spi_s: 0x1002,
            port_c: 5064,
            port_s: 5063,
        };
        let replacement = offered_refresh_security(old, 51731);
        let header = CellularImsSecurityClientOffer::Full
            .build(replacement, profile)
            .unwrap();

        assert_eq!(replacement.port_s, old.port_s);
        assert_ne!(replacement.port_c, old.port_c);
        assert!(header.contains("port-c=51731"));
        assert!(header.contains("port-s=5063"));
    }

    #[test]
    fn min_expires_failures_stop_cellular_header_candidates() {
        use crate::connectivity::core::register::{RegisterFailureStage, RegisterMinExpiresFailure};
        for authenticated in [false, true] {
            for reason in [RegisterMinExpiresFailure::Invalid, RegisterMinExpiresFailure::Unsupported,
                RegisterMinExpiresFailure::Exhausted] {
                let failure = RegisterFailure {
                    error: reason.error(authenticated),
                    response: Some(b"SIP/2.0 423 Interval Too Brief\r\n\r\n".to_vec()),
                    auth_rounds: u8::from(authenticated),
                };
                assert!(!pre_authentication_variant_failure(&failure));
                let mapped = map_register_failure(&failure);
                let metadata = mapped.register_failure().unwrap();
                assert_eq!(metadata.min_expires, Some(reason));
                assert_eq!(metadata.sip_status, Some(423));
                assert_eq!(metadata.stage, if authenticated {
                    RegisterFailureStage::Authenticated
                } else { RegisterFailureStage::Initial });
                assert!(mapped.to_string().contains(failure.error.code()));
            }
        }
        assert_eq!(CELLULAR_IMS_REGISTER_CANDIDATE_LIMIT, 24);
    }

    #[test]
    fn register_candidate_ladder_advances_on_shaped_rejections() {
        let retryable = [400, 415, 420, 421, 494];
        for status in retryable {
            let failure = RegisterFailure {
                error: ImsError::new("ims_register_initial_unexpected_status"),
                response: Some(
                    format!("SIP/2.0 {status} X\r\nContent-Length: 0\r\n\r\n").into_bytes(),
                ),
                auth_rounds: 0,
            };
            assert!(
                pre_authentication_variant_failure(&failure),
                "status {status} should advance to the next REGISTER candidate"
            );
        }
    }

    #[test]
    fn register_candidate_ladder_gives_up_on_terminal_rejections() {
        let terminal = [
            300, 302, 403, 405, 406, 409, 413, 414, 416, 422, 432, 433, 436, 437, 438, 481, 482,
            483, 484, 485, 486, 487, 488, 489, 493, 505, 513, 580, 600, 603,
        ];
        for status in terminal {
            let failure = RegisterFailure {
                error: ImsError::new("ims_register_initial_unexpected_status"),
                response: Some(
                    format!("SIP/2.0 {status} X\r\nContent-Length: 0\r\n\r\n").into_bytes(),
                ),
                auth_rounds: 0,
            };
            assert!(
                !pre_authentication_variant_failure(&failure),
                "status {status} should stop the REGISTER ladder"
            );
        }
    }

    /// Verbatim `mmcli -L --output-keyvalue` output from the 410. The separator
    /// is " : " rather than "=", and the first line is a count -- parsing it as
    /// a path would make the relocation silently never match, which is
    /// indistinguishable from the stale-index bug it exists to fix.
    #[test]
    fn modem_list_keyvalue_parsing_yields_the_indices() {
        let listed = "modem-list.length   : 1\n\
                      modem-list.value[1] : /org/freedesktop/ModemManager1/Modem/10\n";

        let indices: Vec<&str> = listed
            .lines()
            .filter(|line| line.trim_start().starts_with("modem-list.value"))
            .filter_map(|line| line.split(':').nth(1))
            .filter_map(|value| value.trim().rsplit('/').next())
            .filter(|index| !index.is_empty())
            .collect();

        assert_eq!(indices, vec!["10"]);
    }

    /// The IMEI is what survives ModemManager renumbering, so the key name is
    /// load-bearing. Verbatim from `mmcli -m 10 --output-keyvalue` on the 410.
    #[test]
    fn equipment_identifier_is_read_from_the_generic_key() {
        let details = "modem.generic.equipment-identifier              : 861716071107730\n\
                       modem.generic.state                             : connected\n";

        assert_eq!(
            key_value(details, "modem.generic.equipment-identifier").as_deref(),
            Some("861716071107730")
        );
        assert!(modem_is_ready(details));
    }

    #[test]
    fn device_binding_uses_discovered_modem_qmi_and_slot() {
        let modem = ModemBinding {
            line_id: "line-0123456789abcdef0123456789abcdef".to_string(),
            modem_id: "7".to_string(),
            qmi_device: Some("/dev/cdc-wdm3".to_string()),
            uim_slot: 2,
            equipment_identifier: "490154203237518".to_string(),
            ..ModemBinding::default()
        };
        let device = CellularImsDeviceBinding::from_modem(&modem).unwrap();
        assert_eq!(device.modem_id, "7");
        assert_eq!(device.qmi_device, "/dev/cdc-wdm3");
        assert_eq!(device.uim_slot, 2);
        assert_eq!(device.equipment_identifier, "490154203237518");
    }

    fn instance_identity(impi: &str) -> ImsIdentity {
        ImsIdentity {
            private_user: impi.to_string(),
            public_uri: format!("sip:{impi}"),
            contact_user: impi.to_string(),
            home_domain: "ims.example".to_string(),
            contact_user_phone: false,
        }
    }

    #[test]
    fn sip_instance_imei_is_strictly_carrier_policy_gated() {
        let mut profile = crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;
        let identity = instance_identity("460001234567890@ims.example");
        profile.ims.register.always_add_sip_instance = true;
        profile.identity.device_identity_enabled = false;
        assert!(
            sip_instance_for_profile(&profile, &identity, Some("490154203237518"))
                .starts_with("urn:uuid:")
        );

        profile.identity.device_identity_enabled = true;
        assert_eq!(
            sip_instance_for_profile(&profile, &identity, Some("490154203237518")),
            "urn:imei:490154203237518"
        );
        assert!(
            sip_instance_for_profile(&profile, &identity, Some("12345")).starts_with("urn:uuid:")
        );
        assert!(sip_instance_for_profile(&profile, &identity, None).starts_with("urn:uuid:"));
    }

    #[test]
    fn sip_instance_is_stable_per_subscription_not_per_registration() {
        // RFC 5626 §4.1: the instance id names the UE. Re-registering, or
        // registering the same IMPU over the other access leg, must present the
        // same value or the S-CSCF keeps two bindings for one identity and a
        // terminating INVITE can be delivered to the wrong one.
        let profile = crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;
        let identity = instance_identity("460001234567890@ims.example");
        let first = sip_instance_for_profile(&profile, &identity, None);
        let second = sip_instance_for_profile(&profile, &identity, None);
        assert_eq!(first, second);
        assert!(first.starts_with("urn:uuid:"));

        let other = instance_identity("460009999999999@ims.example");
        assert_ne!(first, sip_instance_for_profile(&profile, &other, None));
    }

    #[test]
    fn device_binding_rejects_modem_without_qmi_control_port() {
        assert!(CellularImsDeviceBinding::from_modem(&ModemBinding::default()).is_err());
    }

    #[test]
    fn parses_device_identity_without_serializing_it() {
        let modem = "modem.generic.sim : /org/freedesktop/ModemManager1/SIM/0\nmodem.3gpp.operator-code : 46011\n";
        assert_eq!(
            key_value(modem, "modem.3gpp.operator-code").as_deref(),
            Some("46011")
        );
        assert!(!format!("{modem:?}").contains("460111234567890"));
    }

    #[test]
    fn roaming_visited_network_uses_current_registered_plmn() {
        assert_eq!(
            visited_network_header("234331234567890", Some("23433"), Some("46000"), true,)
                .as_deref(),
            Some("\"ims.mnc000.mcc460.3gppnetwork.org\"")
        );
    }

    #[test]
    fn home_registration_does_not_override_profile_visited_network() {
        assert_eq!(
            visited_network_header("460011234567890", Some("46001"), Some("46001"), true,),
            None
        );
        assert_eq!(
            visited_network_header("234331234567890", Some("23433"), Some("46000"), false,),
            None
        );
        assert_eq!(
            visited_network_header("460011234567890", Some("46001"), Some("460001"), true,),
            None
        );
    }

    #[test]
    fn modem_readiness_waits_for_registration() {
        assert!(modem_is_ready("modem.generic.state : registered\n"));
        assert!(modem_is_ready("modem.generic.state : connected\n"));
        assert!(!modem_is_ready("modem.generic.state : enabling\n"));
        assert!(!modem_is_ready("modem.generic.state : disabled\n"));
    }

    #[test]
    fn cellular_registration_timeout_is_reported_at_the_radio_stage() {
        let error = CellularImsError::new(code::RUNTIME_CELLULAR_NETWORK_NOT_REGISTERED);
        assert_eq!(failure_stage(&error), Some(CellularImsStage::Radio));
    }

    #[test]
    fn prefix_unavailable_failure_is_classified_distinctly() {
        // The bearer prefix-unavailable failure is classified on its own so the
        // family-fallback logic can react to it. (The old AT-context cleanup-and-
        // retry workaround that keyed off this was removed with the beta2 P-CSCF
        // reordering, since AT no longer runs before the bearer.)
        let prefix = CellularImsError::with_detail(
            code::RUNTIME_MM_BEARER_CONNECT_FAILED,
            "cellular_ims_command_failed:mmcli:prefix-unavailable",
        );
        assert_eq!(
            FailureClass::from_details(prefix.detail().unwrap_or("")),
            FailureClass::PrefixUnavailable
        );
        let generic = CellularImsError::with_detail(
            code::RUNTIME_MM_BEARER_CONNECT_FAILED,
            "cellular_ims_command_failed:mmcli:operation-failed",
        );
        assert_ne!(
            FailureClass::from_details(generic.detail().unwrap_or("")),
            FailureClass::PrefixUnavailable
        );
        assert_ne!(
            FailureClass::from_details(
                CellularImsError::new(code::RUNTIME_ALL_PCSCF_FAILED)
                    .detail()
                    .unwrap_or("")
            ),
            FailureClass::PrefixUnavailable
        );
    }

    #[test]
    fn security_offer_contains_nonzero_spis_and_distinct_send_receive_ports() {
        let offer = offered_security(42799, 45652);
        let parsed = ipsec::parse_security_server(&offer.security_client_value()).unwrap();
        assert_ne!(parsed.spi_c, 0);
        assert_ne!(parsed.spi_s, 0);
        assert_eq!(parsed.port_c, 42799);
        assert_eq!(parsed.port_s, 45652);
    }

    #[test]
    fn phone_uri_accepts_e164_and_rejects_non_phone_text() {
        assert_eq!(
            phone_uri("+8613800138000", "ims.example").unwrap(),
            "sip:+8613800138000@ims.example;user=phone"
        );
        assert!(phone_uri("+86-138", "ims.example").is_err());
        assert!(phone_uri("", "ims.example").is_err());
    }

    #[test]
    fn mo_sms_routes_via_service_center_but_targets_recipient() {
        let (request_uri, to_uri) =
            mo_sms_uris("+8619399144749", "+8613800100500", "ims.example").unwrap();
        assert_eq!(request_uri, "sip:+8613800100500@ims.example;user=phone");
        assert_eq!(to_uri, "sip:+8619399144749@ims.example;user=phone");
    }

    #[test]
    fn register_service_route_is_preserved_for_later_requests() {
        let response = b"SIP/2.0 200 OK\r\nService-Route: <sip:pcscf.example:9900;lr>\r\nContent-Length: 0\r\n\r\n";
        assert_eq!(
            register_service_route(response).as_deref(),
            Some("<sip:pcscf.example:9900;lr>")
        );
        assert!(register_service_route(b"SIP/2.0 200 OK\r\n\r\n").is_none());
    }

    #[test]
    fn register_default_associated_uri_is_preserved_for_later_requests() {
        let response = b"SIP/2.0 200 OK\r\nP-Associated-URI: <sip:+8613800138000@ims.example;user=phone>, <tel:+8613800138000>\r\nContent-Length: 0\r\n\r\n";
        assert_eq!(
            register_associated_uri(response).as_deref(),
            Some("sip:+8613800138000@ims.example;user=phone")
        );
        assert!(register_associated_uri(b"SIP/2.0 200 OK\r\n\r\n").is_none());
    }

    #[test]
    fn register_associated_uri_accepts_repeated_bare_tel_header() {
        let response = b"SIP/2.0 200 OK\r\nP-Associated-URI: tel:+8613800138000\r\nP-Associated-URI: <sip:460001234567890@ims.example>\r\n\r\n";
        assert_eq!(
            register_associated_uri(response).as_deref(),
            Some("tel:+8613800138000")
        );
    }

    #[test]
    fn digest_challenge_prefers_www_then_proxy() {
        let frame = b"SIP/2.0 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"ims.example\",nonce=\"YWJj\",algorithm=AKAv1-MD5\r\nContent-Length: 0\r\n\r\n";
        let challenge = parse_digest_challenge(frame).unwrap();
        assert_eq!(challenge.realm, "ims.example");
        assert!(!challenge.proxy);
    }

    #[test]
    fn digest_challenge_accepts_folded_aka_parameters() {
        let frame = concat!(
            "SIP/2.0 401 Unauthorized\r\n",
            "WWW-Authenticate: Digest realm=\"ims.example\",\r\n",
            " nonce=\"YWJj\",algorithm=AKAv1-MD5,\r\n",
            " qop=\"auth\"\r\n",
            "Content-Length: 0\r\n\r\n",
        )
        .as_bytes();

        let challenge = parse_digest_challenge(frame).unwrap();
        assert_eq!(challenge.realm, "ims.example");
        assert_eq!(challenge.nonce, "YWJj");
        assert_eq!(challenge.algorithm, "AKAv1-MD5");
        assert_eq!(challenge.qop.as_deref(), Some("auth"));
        assert!(!challenge.proxy);
    }

    #[test]
    fn digest_challenge_skips_unusable_earlier_www_values() {
        let frame = b"SIP/2.0 401 Unauthorized\r\n\
WWW-Authenticate: Digest realm=\"unsupported\",nonce=\"one\",algorithm=SHA-512\r\n\
WWW-Authenticate: Digest nonce=\"missing-realm\",algorithm=AKAv1-MD5\r\n\
WWW-Authenticate: Digest realm=\"selected\",nonce=\"three\",algorithm=AKAv2-SHA-256,qop=\"auth\"\r\n\
Content-Length: 0\r\n\r\n";

        let challenge = parse_digest_challenge(frame).unwrap();
        assert_eq!(challenge.realm, "selected");
        assert_eq!(challenge.algorithm, "AKAv2-SHA-256");
        assert!(!challenge.proxy);
    }

    #[test]
    fn digest_challenge_splits_compound_value_without_splitting_quoted_qop() {
        let frame = b"SIP/2.0 401 Unauthorized\r\n\
WWW-Authenticate: Digest realm=\"plain\",nonce=\"one\",algorithm=MD5, Digest realm=\"aka\",nonce=\"two\",algorithm=AKAv1-MD5,qop=\"auth,auth-int\"\r\n\
Content-Length: 0\r\n\r\n";

        let challenge = parse_digest_challenge(frame).unwrap();
        assert_eq!(challenge.realm, "aka");
        assert_eq!(challenge.qop.as_deref(), Some("auth"));
    }

    #[test]
    fn digest_challenge_keeps_topmost_supported_algorithm_order() {
        let frame = b"SIP/2.0 401 Unauthorized\r\n\
WWW-Authenticate: Digest realm=\"akav1-first\",nonce=\"one\",algorithm=AKAv1-MD5\r\n\
WWW-Authenticate: Digest realm=\"akav2-later\",nonce=\"two\",algorithm=AKAv2-SHA-256\r\n\
Content-Length: 0\r\n\r\n";

        let challenge = parse_digest_challenge(frame).unwrap();
        assert_eq!(challenge.realm, "akav1-first");
        assert_eq!(challenge.algorithm, "AKAv1-MD5");
    }

    #[test]
    fn digest_challenge_falls_back_to_proxy_after_unusable_www() {
        let frame = b"SIP/2.0 407 Proxy Authentication Required\r\n\
WWW-Authenticate: Digest realm=\"plain-disabled\",nonce=\"one\",algorithm=MD5\r\n\
Proxy-Authenticate: Digest realm=\"proxy-aka\",nonce=\"two\",algorithm=AKAv2-MD5\r\n\
Content-Length: 0\r\n\r\n";

        let challenge = parse_digest_challenge(frame).unwrap();
        assert_eq!(challenge.realm, "proxy-aka");
        assert!(challenge.proxy);
    }

    /// Maxis drops a non-compliant REGISTER on the LTE leg instead of answering
    /// 421, so the 421-driven rung never fires and every retry repeats the
    /// rejected shape. A silent timeout must escalate too.
    #[test]
    fn sec_agree_timeout_upgrades_when_the_core_never_answers() {
        let timeout = RegisterFailure {
            error: ImsError::new("ims_register_initial_receive_failed"),
            response: None,
            auth_rounds: 0,
        };
        let base = register_variant("ims_features_aka_uri_first");
        assert!(!base.policy.require_sec_agree);

        let upgraded =
            sec_agree_timeout_retry_variant(&GB_EE_23433, base, &timeout).expect("escalates");
        assert!(upgraded.policy.require_sec_agree);
        assert!(upgraded.policy.proxy_require_sec_agree);
        assert!(upgraded.policy.advertise_sec_agree);
        assert!(upgraded.server_required_sec_agree);

        // Already compliant: a second identical attempt would loop.
        assert!(sec_agree_timeout_retry_variant(&GB_EE_23433, upgraded, &timeout).is_none());

        // A timeout after authentication is a different problem.
        let after_auth = RegisterFailure {
            error: ImsError::new("ims_register_initial_receive_failed"),
            response: None,
            auth_rounds: 1,
        };
        assert!(sec_agree_timeout_retry_variant(&GB_EE_23433, base, &after_auth).is_none());

        // A real response is the 421 rung's job, not this one.
        let answered = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(b"SIP/2.0 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_vec()),
            auth_rounds: 0,
        };
        assert!(sec_agree_timeout_retry_variant(&GB_EE_23433, base, &answered).is_none());
    }

    #[test]
    fn explicit_sec_agree_disabled_blocks_status_and_timeout_escalation() {
        let mut profile = crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;
        profile.ims.register.sec_agree_mode = "disabled";
        // Treat the explicit mode as authoritative even if a stale imported
        // record still carries the legacy boolean switches.
        profile.ims.register.require_sec_agree_headers = true;
        profile.ims.register.proxy_require_sec_agree_headers = true;
        let base = register_variant("ims_features_aka_uri_first");
        let timeout = RegisterFailure {
            error: ImsError::new("ims_register_initial_receive_failed"),
            response: None,
            auth_rounds: 0,
        };
        let required = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(
                b"SIP/2.0 494 Security Agreement Required\r\nContent-Length: 0\r\n\r\n".to_vec(),
            ),
            auth_rounds: 0,
        };

        assert!(sec_agree_timeout_retry_variant(&profile, base, &timeout).is_none());
        assert!(sec_agree_retry_variant(&profile, base, &required).is_none());
        assert!(next_dynamic_register_variant(&profile, base, &timeout).is_none());
        assert!(next_dynamic_register_variant(&profile, base, &required).is_none());

        // A static last-resort candidate must not silently override the same
        // explicit disable when the profile starts without Authorization.
        profile.ims.register.initial_authorization = "none";
        let variants = register_variants(&profile);
        assert!(variants.iter().all(|variant| {
            !variant.policy.advertise_sec_agree
                && !variant.policy.require_sec_agree
                && !variant.policy.proxy_require_sec_agree
                && !variant.server_required_sec_agree
        }));
        assert!(variants
            .iter()
            .all(|variant| variant.label != "ims_features_empty_aka_last_resort"));
    }

    #[test]
    fn derived_420_missing_agreement_completes_security_without_downgrade_or_new_budget() {
        let profile =
            crate::connectivity::modems::ims::vowifi::profiles::derive_standard_3gpp_profile(
                "515",
                "02",
                crate::connectivity::modems::ims::vowifi::profiles::Standard3gppAccess::LteEpc,
            )
            .unwrap();
        // Preserve regression coverage for the pre-auth generic fallback,
        // whose unrequired shape can still receive this observed warning.
        let base = register_variants(profile)[1];
        let response = b"SIP/2.0 420 Bad Extension\r\nUnsupported: SEC-AGREE\r\nWarning: 399 pcscf.example \"Without sec-agree and security is configured on\"\r\nContent-Length: 0\r\n\r\n";
        let failure = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(response.to_vec()),
            auth_rounds: 0,
        };
        let upgraded = next_dynamic_register_variant(profile, base, &failure).unwrap();
        assert!(upgraded.policy.advertise_sec_agree);
        assert!(upgraded.policy.require_sec_agree);
        assert!(upgraded.policy.proxy_require_sec_agree);
        assert_eq!(upgraded.authorization, base.authorization);
        assert_eq!(upgraded.security_client_offer, base.security_client_offer);
        assert_eq!(
            upgraded.policy.include_access_network_info,
            base.policy.include_access_network_info
        );
        assert!(next_dynamic_register_variant(profile, upgraded, &failure).is_none());
        assert!(derived_missing_sec_agree_retry_variant(&GB_EE_23433, base, &failure).is_none());
    }

    #[test]
    fn derived_missing_agreement_warning_normalizes_only_observed_words_not_raw_punctuation() {
        for text in [
            "Without sec-agree and security is configured on",
            "Without sec-agree, and IPsec is switched ON.",
            "Without sec-agree and Rel7 is switched on.",
            "Without   sec-agree and security is configured on.",
        ] {
            let response =
                format!("SIP/2.0 420 Bad Extension\r\nWarning: 399 proxy \"{text}\"\r\n\r\n");
            assert!(
                response_warns_missing_sec_agree(response.as_bytes()),
                "{text}"
            );
        }
        for text in [
            "Without sec-agree and security is configured off.",
            "Not without sec-agree and security is configured on.",
            "Without sec-agree and security is not configured on.",
            "sec-agree is unsupported",
        ] {
            let response =
                format!("SIP/2.0 420 Bad Extension\r\nWarning: 399 proxy \"{text}\"\r\n\r\n");
            assert!(
                !response_warns_missing_sec_agree(response.as_bytes()),
                "{text}"
            );
        }
    }

    #[test]
    fn derived_420_security_completion_requires_exact_unauthenticated_warning_evidence() {
        let original =
            crate::connectivity::modems::ims::vowifi::profiles::derive_standard_3gpp_profile(
                "515",
                "02",
                crate::connectivity::modems::ims::vowifi::profiles::Standard3gppAccess::LteEpc,
            )
            .unwrap();
        let base = register_variants(original)[1];
        for (status, unsupported, warning, auth_rounds, disabled) in [
            (420, "sec-agree", "", 0, false),
            (
                420,
                "sec-agree",
                "399 proxy \"sec-agree is unsupported\"",
                0,
                false,
            ),
            (
                420,
                "sec-agree,path",
                "399 proxy \"Without sec-agree and security is on\"",
                0,
                false,
            ),
            (
                420,
                "path",
                "399 proxy \"Without sec-agree and security is on\"",
                0,
                false,
            ),
            (
                403,
                "sec-agree",
                "399 proxy \"Without sec-agree and security is on\"",
                0,
                false,
            ),
            (
                420,
                "sec-agree",
                "399 proxy \"Without sec-agree and security is on\"",
                1,
                false,
            ),
            (
                420,
                "sec-agree",
                "399 proxy \"Without sec-agree and security is on\"",
                0,
                true,
            ),
            (
                420,
                "sec-agree",
                "399 proxy \"Without sec-agree and security is off\"",
                0,
                false,
            ),
            (
                420,
                "sec-agree",
                "399 proxy \"Without sec-agree and security is on\", 399 other \"other\"",
                0,
                false,
            ),
        ] {
            let mut profile = *original;
            if disabled {
                profile.ims.register.sec_agree_mode = "disabled";
            }
            let failure = RegisterFailure {
                error: ImsError::new("ims_register_initial_unexpected_status"),
                response: Some(format!("SIP/2.0 {status} Result\r\nUnsupported: {unsupported}\r\nWarning: {warning}\r\nContent-Length: 0\r\n\r\n").into_bytes()),
                auth_rounds,
            };
            assert!(
                derived_missing_sec_agree_retry_variant(&profile, base, &failure).is_none(),
                "{status}/{unsupported}/{warning}/{auth_rounds}/{disabled}"
            );
        }
    }

    #[test]
    fn sec_agree_421_upgrades_the_same_ims_register_variant() {
        let failure = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(
                b"SIP/2.0 421 Extension Required\r\nRequire: SEC-AGREE\r\nContent-Length: 0\r\n\r\n"
                    .to_vec(),
            ),
            auth_rounds: 0,
        };
        let base = register_variant("ims_features_aka_uri_first");
        let upgraded = sec_agree_retry_variant(&GB_EE_23433, base, &failure).unwrap();

        assert_eq!(
            upgraded.label,
            "ims_features_aka_uri_first_sec_agree_required"
        );
        assert_eq!(upgraded.authorization, base.authorization);
        assert_eq!(
            upgraded.policy,
            sip::RegisterRequestPolicy {
                advertise_sec_agree: true,
                require_sec_agree: true,
                proxy_require_sec_agree: true,
                ..base.policy
            }
        );

        let identity = ImsIdentity {
            private_user: "460001234567890@ims.example".to_string(),
            public_uri: "sip:460001234567890@ims.example".to_string(),
            contact_user: "460001234567890".to_string(),
            home_domain: "ims.example".to_string(),
            contact_user_phone: false,
        };
        let route = ImsRoute {
            local_addr: "192.0.2.2:5060".parse().unwrap(),
            pcscf_addr: "192.0.2.1:5060".parse().unwrap(),
            transport: SipTransport::Udp,
        };
        let authorization = upgraded
            .authorization
            .build(
                crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433
                    .ims
                    .realm,
                &identity,
                "sip:ims.example",
            )
            .unwrap();
        let request = sip::build_register_with_policy(
            &identity,
            &route,
            &RequestIds::fresh(1),
            3600,
            Some(&authorization),
            Some("ipsec-3gpp;alg=hmac-md5-96;ealg=null;spi-c=1;spi-s=2;port-c=5060;port-s=5062"),
            None,
            "urn:uuid:00000000-0000-4000-8000-000000000000",
            upgraded.policy,
        );

        assert!(sip::header_value(&request, "Authorization")
            .is_some_and(|value| value.starts_with("Digest uri=\"sip:ims.example\",username=")));
        assert!(sip::header_value(&request, "Contact")
            .is_some_and(|value| value.contains(";+g.3gpp.icsi-ref=")));
        assert!(sip::header_values(&request, "Accept-Contact").is_empty());
        assert_eq!(
            sip::header_value(&request, "Route").as_deref(),
            Some("<sip:192.0.2.1:5060;lr>")
        );
        assert_eq!(
            sip::header_value(&request, "P-Visited-Network-ID").as_deref(),
            Some("\"ims.example\"")
        );
        assert_eq!(
            sip::header_value(&request, "Require").as_deref(),
            Some("sec-agree")
        );
        assert_eq!(
            sip::header_value(&request, "Proxy-Require").as_deref(),
            Some("sec-agree")
        );
    }

    /// Lock the exact request bytes for the known Maxis 50212 negotiation:
    /// 421 asks for sec-agree, 400 asks for the empty AKA identity hint, then
    /// the 401-authenticated request must retain the complete security headers.
    #[test]
    fn maxis_50212_dynamic_register_upgrade_is_cumulative_end_to_end() {
        let profile = &legacy_derived_without_initial_authorization("502", "12");
        let base = register_variants(profile)[0];
        assert_eq!(base.authorization, CellularImsInitialAuthorization::None);
        assert!(!base.policy.require_sec_agree);
        assert!(!base.policy.proxy_require_sec_agree);

        let requires_sec_agree = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(
                b"SIP/2.0 421 Extension Required\r\nRequire: sec-agree\r\nContent-Length: 0\r\n\r\n"
                    .to_vec(),
            ),
            auth_rounds: 0,
        };
        let declared = next_dynamic_register_variant(profile, base, &requires_sec_agree)
            .expect("421 must preserve the variant and declare sec-agree");
        assert_eq!(
            declared.authorization,
            CellularImsInitialAuthorization::None
        );
        assert!(declared.policy.advertise_sec_agree);
        assert!(declared.policy.require_sec_agree);
        assert!(declared.policy.proxy_require_sec_agree);

        let needs_empty_aka = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(b"SIP/2.0 400 Bad Request\r\nContent-Length: 0\r\n\r\n".to_vec()),
            auth_rounds: 0,
        };
        let cumulative = next_dynamic_register_variant(profile, declared, &needs_empty_aka)
            .expect("400 after declared sec-agree must add empty AKA before format probes");
        assert_eq!(
            cumulative.authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );
        assert_eq!(
            cumulative.security_client_offer,
            CellularImsSecurityClientOffer::Full,
            "the empty-AKA transition must precede Security-Client format probes"
        );
        assert!(cumulative.policy.require_sec_agree);
        assert!(cumulative.policy.proxy_require_sec_agree);

        // If the cumulative request is still rejected, formatting fallbacks
        // preserve Authorization and cannot cycle back from require-only to
        // Proxy-Require.
        let spaced = next_dynamic_register_variant(profile, cumulative, &needs_empty_aka)
            .expect("a second 400 moves to the spaced Security-Client offer");
        assert_eq!(
            spaced.authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );
        assert_eq!(
            spaced.security_client_offer,
            CellularImsSecurityClientOffer::FullSpaced
        );
        let compact = next_dynamic_register_variant(profile, spaced, &needs_empty_aka)
            .expect("a third 400 moves to the compact Security-Client offer");
        assert_eq!(
            compact.authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );
        assert_eq!(
            compact.security_client_offer,
            CellularImsSecurityClientOffer::Compact
        );
        let require_only = next_dynamic_register_variant(profile, compact, &needs_empty_aka)
            .expect("a fourth 400 removes Proxy-Require as the final format fallback");
        assert!(require_only.policy.require_sec_agree);
        assert!(!require_only.policy.proxy_require_sec_agree);
        assert_eq!(
            require_only.authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );
        assert!(
            next_dynamic_register_variant(profile, require_only, &needs_empty_aka).is_none(),
            "require-only rejection must advance to the next static candidate, not loop"
        );

        let after_auth = RegisterFailure {
            auth_rounds: 1,
            ..needs_empty_aka.clone()
        };
        assert!(next_dynamic_register_variant(profile, declared, &after_auth).is_none());

        let identity = ImsIdentity {
            private_user: "502121234567890@ims.mnc012.mcc502.3gppnetwork.org".to_string(),
            public_uri: "sip:502121234567890@ims.mnc012.mcc502.3gppnetwork.org".to_string(),
            contact_user: "502121234567890".to_string(),
            home_domain: "ims.mnc012.mcc502.3gppnetwork.org".to_string(),
            contact_user_phone: false,
        };
        let route = ImsRoute {
            local_addr: "192.0.2.2:5060".parse().unwrap(),
            pcscf_addr: "192.0.2.1:5060".parse().unwrap(),
            transport: SipTransport::Udp,
        };
        let ids = RequestIds::fresh(1);
        let request_uri = sip::register_request_uri(profile, &route);
        let initial_authorization = cumulative
            .authorization
            .build(profile.ims.realm, &identity, &request_uri)
            .expect("cumulative request carries empty AKA Authorization");
        let security_client = cumulative
            .security_client_offer
            .build(offered_security(5060, 5062), profile)
            .unwrap();
        let initial = sip::build_register_from_profile_with_target_visited_and_access(
            profile,
            sip::RegisterTarget::from_profile(profile),
            sip::RegisterPhase::Initial,
            &identity,
            &route,
            &ids,
            profile.ims.register.expires_seconds,
            Some(&initial_authorization),
            Some(&security_client),
            None,
            "urn:uuid:maxis-register-flow-test",
            cumulative.policy,
            None,
            None,
        );

        assert!(sip::header_value(&initial, "Security-Client").is_some());
        assert_eq!(
            sip::header_value(&initial, "Require").as_deref(),
            Some("sec-agree")
        );
        assert_eq!(
            sip::header_value(&initial, "Proxy-Require").as_deref(),
            Some("sec-agree")
        );
        assert!(
            sip::header_value(&initial, "Authorization").is_some_and(|value| {
                value.starts_with(&format!("Digest uri=\"{request_uri}\",username="))
                    && value.contains("algorithm=AKAv1-MD5")
                    && value.contains("response=\"\"")
                    && value.contains("nonce=\"\"")
            })
        );
        assert_eq!(
            sip::header_value(&initial, "CSeq").as_deref(),
            Some("1 REGISTER")
        );
        let call_id = sip::header_value(&initial, "Call-ID").expect("initial Call-ID");

        // The hardware-backed authenticator computes the real digest after 401.
        // Maxis challenges this cumulative request without Security-Server, so
        // the authenticated REGISTER must keep the declaration that caused the
        // challenge while correctly omitting Security-Verify (no SA exists yet).
        let (authenticated_security_client, authenticated_security_verify, auth_policy) =
            unnegotiated_authenticated_security(Some(&security_client), cumulative.policy);
        let mut authenticated_ids = ids.clone();
        authenticated_ids.cseq = 2;
        let authenticated = sip::build_register_from_profile_with_target_visited_and_access(
            profile,
            sip::RegisterTarget::from_profile(profile),
            sip::RegisterPhase::Authenticated,
            &identity,
            &route,
            &authenticated_ids,
            profile.ims.register.expires_seconds,
            Some("Authorization: Digest username=\"impi\",realm=\"ims\",nonce=\"n\",uri=\"sip:ims\",response=\"proof\",algorithm=AKAv1-MD5"),
            authenticated_security_client.as_deref(),
            authenticated_security_verify.as_deref(),
            "urn:uuid:maxis-register-flow-test",
            auth_policy,
            None,
            None,
        );
        assert_eq!(
            sip::header_value(&authenticated, "Call-ID").as_deref(),
            Some(call_id.as_str())
        );
        assert_eq!(
            sip::header_value(&authenticated, "CSeq").as_deref(),
            Some("2 REGISTER")
        );
        for header in [
            "Authorization",
            "Security-Client",
            "Require",
            "Proxy-Require",
        ] {
            assert!(
                sip::header_value(&authenticated, header).is_some(),
                "authenticated REGISTER lost {header}"
            );
        }
        assert!(
            sip::header_value(&authenticated, "Security-Verify").is_none(),
            "a 401 without Security-Server must not fabricate Security-Verify"
        );
    }

    #[test]
    fn sec_agree_403_before_aka_gets_one_identity_hint_retry() {
        let profile = &legacy_derived_without_initial_authorization("255", "03");
        let base = register_variants(profile)[0];
        let declared = base.requiring_sec_agree();
        let forbidden = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(b"SIP/2.0 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_vec()),
            auth_rounds: 0,
        };

        let retry = next_dynamic_register_variant(profile, declared, &forbidden)
            .expect("server-required sec-agree 403 before AKA gets one identity-hint retry");
        assert_eq!(
            retry.authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );
        assert!(retry.policy.require_sec_agree);
        assert!(retry.policy.proxy_require_sec_agree);

        assert!(next_dynamic_register_variant(profile, base, &forbidden).is_none());
        let after_auth = RegisterFailure {
            auth_rounds: 1,
            ..forbidden
        };
        assert!(next_dynamic_register_variant(profile, declared, &after_auth).is_none());
    }

    #[test]
    fn derived_roaming_timeout_tries_visited_network_then_empty_aka() {
        let profile = &legacy_derived_without_initial_authorization("255", "03");
        let timeout = RegisterFailure {
            error: ImsError::new("ims_register_initial_receive_failed"),
            response: None,
            auth_rounds: 0,
        };
        let declared = register_variants(profile)[0].requiring_sec_agree();

        assert!(
            next_dynamic_register_variant_with_roaming(profile, declared, &timeout, false,)
                .is_none()
        );

        let with_visited =
            next_dynamic_register_variant_with_roaming(profile, declared, &timeout, true)
                .expect("a derived roaming timeout gets one visited-network candidate");
        assert!(with_visited.policy.include_visited_network);
        assert_eq!(
            with_visited.authorization,
            CellularImsInitialAuthorization::None
        );
        assert!(with_visited.server_required_sec_agree);

        let with_empty_aka =
            next_dynamic_register_variant_with_roaming(profile, with_visited, &timeout, true)
                .expect("a silent visited-network request retains one empty-AKA fallback");
        assert!(with_empty_aka.policy.include_visited_network);
        assert_eq!(
            with_empty_aka.authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );
        assert!(next_dynamic_register_variant_with_roaming(
            profile,
            with_empty_aka,
            &timeout,
            true,
        )
        .is_none());
    }

    #[test]
    fn derived_roaming_403_identifies_visited_network_before_empty_aka() {
        let profile = &legacy_derived_without_initial_authorization("255", "03");
        let forbidden = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(b"SIP/2.0 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_vec()),
            auth_rounds: 0,
        };
        let timeout = RegisterFailure {
            error: ImsError::new("ims_register_initial_receive_failed"),
            response: None,
            auth_rounds: 0,
        };
        let declared = register_variants(profile)[0].requiring_sec_agree();

        let with_visited =
            next_dynamic_register_variant_with_roaming(profile, declared, &forbidden, true)
                .expect("403 first identifies the visited network");
        assert!(with_visited.policy.include_visited_network);
        assert_eq!(
            with_visited.authorization,
            CellularImsInitialAuthorization::None
        );

        let with_empty_aka =
            next_dynamic_register_variant_with_roaming(profile, with_visited, &forbidden, true)
                .expect("a second rejection adds the AKA identity hint");
        assert!(with_empty_aka.policy.include_visited_network);
        assert_eq!(
            with_empty_aka.authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );

        assert!(next_dynamic_register_variant_with_roaming(
            profile,
            with_empty_aka,
            &timeout,
            true,
        )
        .is_none());
    }

    #[test]
    fn profile_required_sec_agree_400_completes_proxy_require_before_empty_aka() {
        let profile = crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;
        let failure = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(b"SIP/2.0 400 Bad Request\r\nContent-Length: 0\r\n\r\n".to_vec()),
            auth_rounds: 0,
        };
        let partial = register_variant("ims_features_no_initial_authorization")
            .requiring_sec_agree()
            .requiring_sec_agree_without_proxy();
        assert_eq!(
            partial.security_client_offer,
            CellularImsSecurityClientOffer::Full
        );
        assert_eq!(partial.authorization, CellularImsInitialAuthorization::None);
        assert!(partial.policy.require_sec_agree);
        assert!(!partial.policy.proxy_require_sec_agree);

        let complete = next_dynamic_register_variant(&profile, partial, &failure)
            .expect("400 on a profile-level Require must add Proxy-Require first");
        assert_eq!(
            complete.authorization,
            CellularImsInitialAuthorization::None
        );
        assert!(complete.policy.require_sec_agree);
        assert!(complete.policy.proxy_require_sec_agree);
        assert_eq!(
            complete.security_client_offer,
            CellularImsSecurityClientOffer::Full
        );

        let with_empty_aka = next_dynamic_register_variant(&profile, complete, &failure)
            .expect("the next 400 must add empty AKA after Proxy-Require");
        assert_eq!(
            with_empty_aka.authorization,
            CellularImsInitialAuthorization::UriFirstEmptyAka
        );
        assert!(with_empty_aka.policy.require_sec_agree);
        assert!(with_empty_aka.policy.proxy_require_sec_agree);
    }

    #[test]
    fn server_required_sec_agree_400_retries_formats_then_without_proxy_require() {
        let failure = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(b"SIP/2.0 400 Bad Request\r\nContent-Length: 0\r\n\r\n".to_vec()),
            auth_rounds: 0,
        };
        let base = register_variant("ims_features_aka_uri_first");
        assert!(sec_agree_require_only_retry_variant(base, &failure).is_none());
        assert!(sec_agree_spaced_security_retry_variant(base, &failure).is_none());
        assert!(sec_agree_compact_security_retry_variant(base, &failure).is_none());

        let require_and_proxy = base.requiring_sec_agree();
        assert!(sec_agree_require_only_retry_variant(require_and_proxy, &failure).is_none());
        assert!(sec_agree_compact_security_retry_variant(require_and_proxy, &failure).is_none());
        let spaced_security =
            sec_agree_spaced_security_retry_variant(require_and_proxy, &failure).unwrap();
        assert_eq!(
            spaced_security.label,
            "ims_features_aka_uri_first_sec_agree_spaced_security"
        );
        assert_eq!(
            spaced_security.security_client_offer,
            CellularImsSecurityClientOffer::FullSpaced
        );
        let compact_security =
            sec_agree_compact_security_retry_variant(spaced_security, &failure).unwrap();
        assert_eq!(
            compact_security.label,
            "ims_features_aka_uri_first_sec_agree_compact_security"
        );
        assert_eq!(
            compact_security.security_client_offer,
            CellularImsSecurityClientOffer::Compact
        );
        let require_only =
            sec_agree_require_only_retry_variant(compact_security, &failure).unwrap();
        assert_eq!(
            require_only.label,
            "ims_features_aka_uri_first_sec_agree_require_only"
        );
        assert_eq!(require_only.authorization, base.authorization);
        assert!(require_only.policy.require_sec_agree);
        assert!(!require_only.policy.proxy_require_sec_agree);
        assert!(require_only.policy.include_mmtel_features);
        assert!(require_only.policy.include_route_header);

        let require_only_rejection = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(
                b"SIP/2.0 421 Extension Required\r\nRequire: sec-agree\r\nContent-Length: 0\r\n\r\n"
                    .to_vec(),
            ),
            auth_rounds: 0,
        };
        assert!(sec_agree_require_only_was_rejected(
            require_only,
            &require_only_rejection
        ));
        assert!(!sec_agree_require_only_was_rejected(
            base,
            &require_only_rejection
        ));

        let identity = ImsIdentity {
            private_user: "460001234567890@ims.example".to_string(),
            public_uri: "sip:460001234567890@ims.example".to_string(),
            contact_user: "460001234567890".to_string(),
            home_domain: "ims.example".to_string(),
            contact_user_phone: false,
        };
        let request = sip::build_register_with_policy(
            &identity,
            &ImsRoute {
                local_addr: "192.0.2.2:5060".parse().unwrap(),
                pcscf_addr: "192.0.2.1:5060".parse().unwrap(),
                transport: SipTransport::Udp,
            },
            &RequestIds::fresh(1),
            3600,
            require_only
                .authorization
                .build(
                    crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433
                        .ims
                        .realm,
                    &identity,
                    "sip:ims.example",
                )
                .as_deref(),
            Some("ipsec-3gpp;alg=hmac-md5-96;ealg=null;spi-c=1;spi-s=2;port-c=5060;port-s=5062"),
            None,
            "urn:uuid:00000000-0000-4000-8000-000000000000",
            require_only.policy,
        );
        assert_eq!(
            sip::header_value(&request, "Require").as_deref(),
            Some("sec-agree")
        );
        assert!(sip::header_value(&request, "Proxy-Require").is_none());
        assert!(sip::header_value(&request, "Authorization")
            .is_some_and(|value| value.starts_with("Digest uri=\"sip:ims.example\",username=")));
        assert_eq!(
            sip::header_value(&request, "Route").as_deref(),
            Some("<sip:192.0.2.1:5060;lr>")
        );
    }

    #[test]
    fn other_421_requirements_do_not_select_a_retry_variant() {
        for require in ["timer", "sec-agree, timer"] {
            let failure = RegisterFailure {
                error: ImsError::new("ims_register_initial_unexpected_status"),
                response: Some(
                    format!(
                        "SIP/2.0 421 Extension Required\r\nRequire: {require}\r\nContent-Length: 0\r\n\r\n"
                    )
                    .into_bytes(),
                ),
                auth_rounds: 0,
            };

            assert!(sec_agree_retry_variant(
                &GB_EE_23433,
                register_variant("ims_features_aka_uri_first"),
                &failure
            )
            .is_none());
        }
    }

    #[test]
    fn register_transport_errors_preserve_initial_vs_authenticated_stage() {
        let initial = map_register_error(ImsError::new("ims_register_initial_receive_failed"));
        assert_eq!(initial.code(), code::REGISTER_INITIAL_UNEXPECTED_STATUS);
        assert_eq!(
            initial.detail(),
            Some("ims_register_initial_receive_failed")
        );

        let authenticated =
            map_register_error(ImsError::new("ims_register_authenticated_receive_failed"));
        assert_eq!(authenticated.code(), code::REGISTER_AUTH_UNEXPECTED_STATUS);
        assert_eq!(
            authenticated.detail(),
            Some("ims_register_authenticated_receive_failed")
        );
    }

    #[test]
    fn lost_provider_session_is_a_bearer_failure_without_retention() {
        let error = CellularImsError::with_detail(
            code::BEARER_SESSION_LOST,
            "secondary_qmi_session_exited:exit status: 0",
        );
        assert_eq!(failure_stage(&error), Some(CellularImsStage::Bearer));
        assert!(!should_retain_failed_bearer(&error));
    }

    #[test]
    fn pcscf_handoff_requires_two_pre_authentication_silent_failures() {
        let silent = RegisterFailure {
            error: ImsError::new("ims_register_initial_receive_failed"),
            response: None,
            auth_rounds: 0,
        };
        assert!(!should_handoff_pcscf(&silent, 1));
        assert!(should_handoff_pcscf(&silent, 2));

        let forbidden = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(b"SIP/2.0 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_vec()),
            auth_rounds: 0,
        };
        assert!(!should_handoff_pcscf(&forbidden, 2));

        let after_aka = RegisterFailure {
            error: ImsError::new("ims_register_initial_receive_failed"),
            response: None,
            auth_rounds: 1,
        };
        assert!(!should_handoff_pcscf(&after_aka, 2));
    }

    #[test]
    fn bearer_retention_requires_a_terminal_register_response() {
        let terminal = RegisterFailure {
            error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(b"SIP/2.0 400 Bad Request\r\nContent-Length: 0\r\n\r\n".to_vec()),
            auth_rounds: 0,
        };
        let terminal_error = map_register_failure(&terminal);
        assert!(should_retain_failed_bearer(&terminal_error));
        assert!(terminal_error
            .detail()
            .is_some_and(|detail| detail.contains("sip_status=400")));

        let local_auth_failure = RegisterFailure {
            error: ImsError::new(code::USIM_AKA_FAILED),
            response: Some(b"SIP/2.0 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".to_vec()),
            auth_rounds: 1,
        };
        let local_error = map_register_failure(&local_auth_failure);
        assert!(!should_retain_failed_bearer(&local_error));
        assert!(!local_error
            .detail()
            .is_some_and(|detail| detail.contains("sip_status=")));

        assert!(should_retain_failed_bearer(&CellularImsError::new(
            code::RUNTIME_ALL_PCSCF_FAILED,
        )));
    }

    #[test]
    fn family_fallback_is_limited_to_discovery_and_initial_transport_failures() {
        assert!(
            FailureClass::from_error(&CellularImsError::new(code::RUNTIME_ALL_PCSCF_FAILED))
                .is_retryable_family()
        );
        // A display code alone has no transport provenance. Only typed
        // initial transport/temporary-endpoint failures may change family.
        assert!(!FailureClass::from_error(&CellularImsError::new(
            code::REGISTER_INITIAL_UNEXPECTED_STATUS
        )).is_retryable_family());
        let transport = RegisterFailure { error: ImsError::new("ims_register_initial_receive_failed"), response: None, auth_rounds: 0 };
        assert!(FailureClass::from_error(&map_register_failure(&transport)).is_retryable_family());
        let temporary = RegisterFailure { error: ImsError::new("ims_register_initial_unexpected_status"),
            response: Some(b"SIP/2.0 503 Service Unavailable\r\nRetry-After: 30\r\n\r\n".to_vec()), auth_rounds: 0 };
        assert!(FailureClass::from_error(&map_register_failure(&temporary)).is_retryable_family());
        assert!(!FailureClass::from_error(&CellularImsError::new(
            code::REGISTER_AUTH_UNEXPECTED_STATUS
        ))
        .is_retryable_family());
        assert!(
            !FailureClass::from_error(&CellularImsError::new(code::USIM_AKA_FAILED))
                .is_retryable_family()
        );
        assert_eq!(ip_family_name("2001:db8::1".parse().unwrap()), "ipv6");
        assert_eq!(ip_family_name("192.0.2.1".parse().unwrap()), "ipv4");
    }

    #[test]
    fn operator_callee_uses_request_user_and_ims_home_domain() {
        assert_eq!(
            normalize_operator_callee("sip:+8613800138000@10.0.0.116", "ims.example").unwrap(),
            "sip:+8613800138000@ims.example;user=phone"
        );
        assert_eq!(
            normalize_operator_callee("*86", "ims.example").unwrap(),
            "sip:*86@ims.example;user=phone"
        );
        assert!(normalize_operator_callee("sip:not-a-number@pbx", "ims.example").is_err());
        assert_eq!(
            normalize_incoming_caller("tel:+8613800138000"),
            "sip:+8613800138000@simadmin"
        );
        assert_eq!(
            normalize_incoming_caller("sips:+8613800138000@ims.example"),
            "sip:+8613800138000@ims.example"
        );
    }

    #[test]
    fn relay_sdp_advertises_allocated_endpoint_and_dtmf() {
        let source = b"v=0\r\no=- 1 1 IN IP4 10.0.0.3\r\ns=call\r\nc=IN IP4 10.0.0.3\r\nt=0 0\r\nm=audio 40000 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\n";
        let audio = parse_audio_sdp(source).unwrap();
        let sdp = relay_audio_sdp(
            &audio,
            Some(&RtpTelephoneEvent {
                payload_type: 101,
                clock_rate: 8000,
                events: Some("0-16".into()),
            }),
            "192.0.2.10:32000".parse().unwrap(),
        );
        assert!(sdp.contains("c=IN IP4 192.0.2.10\r\n"));
        assert!(sdp.contains("m=audio 32000 RTP/AVP 0 101\r\n"));
        assert!(sdp.contains("a=rtpmap:101 telephone-event/8000\r\n"));
        assert!(sdp.contains("a=fmtp:101 0-16\r\n"));
    }

    /// A reliable provisional response carries the SDP answer, and the operator's
    /// final 200 OK then arrives with an empty body. The retained early answer
    /// must be reused so the call is not torn down as unusable media.
    #[tokio::test]
    async fn empty_final_answer_reuses_early_provisional_answer() {
        let operator_remote = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let internal_remote = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let internal_audio = parse_audio_sdp(
            format!(
                "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=call\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\n",
                internal_remote.local_addr().unwrap().port()
            )
            .as_bytes(),
        )
        .unwrap();
        let internal_offer = MediaOffer {
            audio: internal_audio,
            audio_endpoint: internal_remote.local_addr().unwrap(),
            video: None,
            dtmf: DtmfCapabilities {
                rtp_event: None,
                sip_info: true,
                preferred: DtmfSource::SipInfo,
            },
        };
        let pending =
            PendingRtpRelay::bind("127.0.0.1".parse().unwrap(), "127.0.0.1".parse().unwrap())
                .await
                .unwrap();
        let operator_local = pending.operator_local_addr().unwrap();
        let internal_local = pending.internal_local_addr().unwrap();
        let mut call = LiveVoiceCall {
            direction: LiveVoiceDirection::MobileOriginated,
            dialog: sip::DialogIds::fresh(),
            callee_uri: "sip:+601112023012@ims.example;user=phone".into(),
            invite_branch: "z9hG4bKearly".into(),
            initial_invite: None,
            internal_offer,
            operator_local,
            internal_local,
            pending_relay: Some(pending),
            active_relay: None,
            ip_answer_wait_armed: false,
            operator_answered: false,
            next_cseq: 2,
            media_metrics: None,
            pending_operator_reinvite: None,
            pending_asterisk_reinvite: false,
            pending_video_relay: None,
            active_video_relay: None,
            operator_video_local: None,
            internal_video_local: None,
            pending_media_rollback: None,
            renegotiation_deadline: None,
            early_answer: None,
            transfer: None,
            transfer_deadline: None,
        };

        // The operator answers inside the reliable 183, exactly as Maxis does.
        let provisional_sdp = format!(
            "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=call\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\n",
            operator_remote.local_addr().unwrap().port()
        );
        let early = prepare_operator_media(&mut call, provisional_sdp.as_bytes()).unwrap();
        call.early_answer = Some(early.clone());
        assert!(early.contains("m=audio"));

        // The final 200 OK has no SDP, so the production final-answer path reuses
        // the answer negotiated from the reliable provisional response.
        assert_eq!(prepare_final_operator_media(&mut call, b"").unwrap(), early);
    }

    #[test]
    fn relay_sdp_preserves_independent_video_addressing() {
        let source = b"v=0\r\no=- 1 1 IN IP4 10.0.0.3\r\ns=call\r\nc=IN IP4 10.0.0.3\r\nt=0 0\r\nm=audio 40000 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\nm=video 50000 RTP/AVP 99\r\nc=IN IP4 10.0.0.4\r\na=rtpmap:99 H264/90000\r\na=sendrecv\r\n";
        let audio = parse_audio_sdp(source).unwrap();
        let video = parse_video_sdp(source).unwrap();
        assert_eq!(
            media_endpoint_for_video(&audio, &video).unwrap(),
            "10.0.0.4:50000".parse().unwrap()
        );
        let offer = MediaOffer {
            audio_endpoint: "10.0.0.3:40000".parse().unwrap(),
            audio,
            video: Some(VideoOffer {
                description: video,
                endpoint: "10.0.0.4:50000".parse().unwrap(),
            }),
            dtmf: DtmfCapabilities {
                rtp_event: None,
                sip_info: true,
                preferred: DtmfSource::SipInfo,
            },
        };
        let sdp = relay_media_sdp(
            &offer,
            "192.0.2.10:32000".parse().unwrap(),
            Some("198.51.100.20:33000".parse().unwrap()),
        );
        assert!(sdp.contains("c=IN IP4 192.0.2.10\r\n"));
        assert!(sdp.contains("m=video 33000 RTP/AVP 99\r\nc=IN IP4 198.51.100.20\r\n"));
    }

    #[tokio::test]
    async fn local_media_failure_is_visible_to_task_observer_after_ringing() {
        let (live, runtime, pcscf) = test_voice_session().await;
        let mut observations = live.operator.subscribe_call_events();
        let rtp = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        handle_operator_command(
            &live,
            &runtime,
            OperatorCommand::StartCall {
                call_id: "media-failure".into(),
                caller: "fixture".into(),
                callee: "+12025550100".into(),
                trunk_local_ip: "127.0.0.1".parse().unwrap(),
                offer: test_audio_offer(rtp.local_addr().unwrap(), MediaDirection::SendRecv),
            },
        )
        .await
        .unwrap();
        let invite = recv_test_sip(&pcscf).await;
        let ringing = sip::build_response(&invite, 180, "Ringing", Some("peer"), None, None);
        handle_operator_sip_frame(&live, &runtime, &ringing)
            .await
            .unwrap();
        while observations.try_recv().is_ok() {}
        let invalid = sip::build_response(
            &invite,
            183,
            "Session Progress",
            Some("peer"),
            None,
            Some(b"not SDP"),
        );
        assert!(handle_operator_sip_frame(&live, &runtime, &invalid)
            .await
            .is_err());
        assert!(
            matches!(observations.try_recv().unwrap(), OperatorEvent::Observation { call_id, fact: VoiceCallObservation::LocalFailure } if call_id == "media-failure")
        );
    }

    #[tokio::test]
    async fn two_dialogs_keep_progress_media_dtmf_and_reinvite_state_independent() {
        let (live, runtime, pcscf) = test_voice_session().await;
        let mut events = live.operator.subscribe_events();
        let mut observations = live.operator.subscribe_call_events();
        let trunk_rtp_a = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let trunk_rtp_b = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let trunk_rtp_c = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let network_rtp_a = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let network_rtp_c = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();

        for (call_id, callee, endpoint) in [
            (
                "matrix-call-a",
                "+441234567891",
                trunk_rtp_a.local_addr().unwrap(),
            ),
            (
                "matrix-call-b",
                "+441234567892",
                trunk_rtp_b.local_addr().unwrap(),
            ),
        ] {
            handle_operator_command(
                &live,
                &runtime,
                OperatorCommand::StartCall {
                    call_id: call_id.into(),
                    caller: "6108".into(),
                    callee: callee.into(),
                    trunk_local_ip: "127.0.0.1".parse().unwrap(),
                    offer: test_audio_offer(endpoint, MediaDirection::SendRecv),
                },
            )
            .await
            .unwrap();
        }
        let invite_a = recv_test_sip(&pcscf).await;
        let invite_b = recv_test_sip(&pcscf).await;
        let ims_call_a = sip::header_value(&invite_a, "Call-ID").unwrap();
        let ims_call_b = sip::header_value(&invite_b, "Call-ID").unwrap();
        let relay_a =
            media_socket_addr(&parse_audio_sdp(sip::sip_body(&invite_a)).unwrap()).unwrap();
        assert_ne!(ims_call_a, ims_call_b);

        let ringing_a =
            sip::build_response(&invite_a, 180, "Ringing", Some("network-a"), None, None);
        assert!(handle_operator_sip_frame(&live, &runtime, &ringing_a)
            .await
            .unwrap());
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), events.recv())
                .await
                .unwrap()
                .unwrap(),
            OperatorEvent::Provisional { call_id, status: 180, body: None }
                if call_id == "matrix-call-a"
        ));

        let busy_b =
            sip::build_response(&invite_b, 486, "Busy Here", Some("network-b"), None, None);
        assert!(handle_operator_sip_frame(&live, &runtime, &busy_b)
            .await
            .unwrap());
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), events.recv())
                .await
                .unwrap()
                .unwrap(),
            OperatorEvent::Rejected { call_id, status: 486, diagnostic }
                if call_id == "matrix-call-b" && diagnostic.network_response && diagnostic.initial_invite
        ));

        let mut ringing_seen = false;
        while let Ok(event) = observations.try_recv() {
            if matches!(event, OperatorEvent::Observation { call_id, fact: VoiceCallObservation::RemoteRinging } if call_id == "matrix-call-a")
            {
                ringing_seen = true;
            }
        }
        assert!(
            ringing_seen,
            "real initial 180 emits observation-only ringing"
        );

        // Reuse the rejected slot while call A remains in its original dialog.
        handle_operator_command(
            &live,
            &runtime,
            OperatorCommand::StartCall {
                call_id: "matrix-call-c".into(),
                caller: "6108".into(),
                callee: "+441234567893".into(),
                trunk_local_ip: "127.0.0.1".parse().unwrap(),
                offer: test_audio_offer(
                    trunk_rtp_c.local_addr().unwrap(),
                    MediaDirection::SendRecv,
                ),
            },
        )
        .await
        .unwrap();
        let invite_c = recv_test_sip(&pcscf).await;
        let ims_call_c = sip::header_value(&invite_c, "Call-ID").unwrap();
        let relay_c =
            media_socket_addr(&parse_audio_sdp(sip::sip_body(&invite_c)).unwrap()).unwrap();
        assert_ne!(ims_call_a, ims_call_c);
        assert_ne!(relay_a, relay_c);

        let answer_a = test_network_audio_sdp(
            network_rtp_a.local_addr().unwrap(),
            MediaDirection::SendRecv,
        );
        let answer_c = test_network_audio_sdp(
            network_rtp_c.local_addr().unwrap(),
            MediaDirection::SendRecv,
        );
        let progress_c = sip::build_response(
            &invite_c,
            183,
            "Session Progress",
            Some("network-c"),
            None,
            Some(answer_c.as_bytes()),
        );
        assert!(handle_operator_sip_frame(&live, &runtime, &progress_c)
            .await
            .unwrap());
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), events.recv())
                .await
                .unwrap()
                .unwrap(),
            OperatorEvent::Provisional { call_id, status: 183, body: Some(_) }
                if call_id == "matrix-call-c"
        ));

        for (invite, answer, call_id, ims_call_id, tag) in [
            (
                &invite_a,
                answer_a.as_bytes(),
                "matrix-call-a",
                ims_call_a.as_str(),
                "network-a",
            ),
            (
                &invite_c,
                answer_c.as_bytes(),
                "matrix-call-c",
                ims_call_c.as_str(),
                "network-c",
            ),
        ] {
            let accepted = sip::build_response(invite, 200, "OK", Some(tag), None, Some(answer));
            assert!(handle_operator_sip_frame(&live, &runtime, &accepted)
                .await
                .unwrap());
            let ack = recv_test_sip(&pcscf).await;
            assert!(ack.starts_with(b"ACK "));
            assert_eq!(
                sip::header_value(&ack, "Call-ID").as_deref(),
                Some(ims_call_id)
            );
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(1), events.recv())
                    .await
                    .unwrap()
                    .unwrap(),
                OperatorEvent::Answered { call_id: answered, .. } if answered == call_id
            ));
        }

        let hold_rtp = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        handle_operator_command(
            &live,
            &runtime,
            OperatorCommand::Renegotiate {
                call_id: "matrix-call-a".into(),
                trunk_local_ip: "127.0.0.1".parse().unwrap(),
                offer: test_audio_offer(hold_rtp.local_addr().unwrap(), MediaDirection::Inactive),
            },
        )
        .await
        .unwrap();
        let hold = recv_test_sip(&pcscf).await;
        assert_eq!(
            sip::header_value(&hold, "Call-ID").as_deref(),
            Some(ims_call_a.as_str())
        );
        assert_eq!(
            parse_audio_sdp(sip::sip_body(&hold)).unwrap().direction,
            MediaDirection::Inactive
        );
        let inactive = test_network_audio_sdp(
            network_rtp_a.local_addr().unwrap(),
            MediaDirection::Inactive,
        );
        let held = sip::build_response(
            &hold,
            200,
            "OK",
            Some("network-a"),
            None,
            Some(inactive.as_bytes()),
        );
        assert!(handle_operator_sip_frame(&live, &runtime, &held)
            .await
            .unwrap());
        assert!(recv_test_sip(&pcscf).await.starts_with(b"ACK "));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), events.recv())
                .await
                .unwrap()
                .unwrap(),
            OperatorEvent::Answered { call_id, body }
                if call_id == "matrix-call-a"
                    && parse_audio_sdp(&body).unwrap().direction == MediaDirection::Inactive
        ));

        // Call C still carries RTP and DTMF while A is held.
        let packet = crate::connectivity::core::voice::RtpPacket {
            payload_type: 0,
            marker: false,
            sequence: 7,
            timestamp: 1120,
            ssrc: 0x0102_0304,
            payload: vec![0xaa, 0xbb],
        }
        .encode();
        network_rtp_c.send_to(&packet, relay_c).await.unwrap();
        let mut received = [0u8; 256];
        let (len, _) =
            tokio::time::timeout(Duration::from_secs(1), trunk_rtp_c.recv_from(&mut received))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(&received[..len], packet.as_slice());

        handle_operator_command(
            &live,
            &runtime,
            OperatorCommand::SendDtmf {
                call_id: "matrix-call-c".into(),
                signal: crate::services::trunk::bridge::DtmfSignal {
                    digit: '7',
                    duration_ms: 200,
                    source: DtmfSource::SipInfo,
                },
            },
        )
        .await
        .unwrap();
        let info_c = recv_test_sip(&pcscf).await;
        assert!(info_c.starts_with(b"INFO "));
        assert_eq!(
            sip::header_value(&info_c, "Call-ID").as_deref(),
            Some(ims_call_c.as_str())
        );
        assert_eq!(sip::sip_body(&info_c), b"Signal=7\r\nDuration=200\r\n");

        let resume_rtp = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        handle_operator_command(
            &live,
            &runtime,
            OperatorCommand::Renegotiate {
                call_id: "matrix-call-a".into(),
                trunk_local_ip: "127.0.0.1".parse().unwrap(),
                offer: test_audio_offer(resume_rtp.local_addr().unwrap(), MediaDirection::SendRecv),
            },
        )
        .await
        .unwrap();
        let resume = recv_test_sip(&pcscf).await;
        assert_eq!(
            parse_audio_sdp(sip::sip_body(&resume)).unwrap().direction,
            MediaDirection::SendRecv
        );
        let resumed = sip::build_response(
            &resume,
            200,
            "OK",
            Some("network-a"),
            None,
            Some(answer_a.as_bytes()),
        );
        assert!(handle_operator_sip_frame(&live, &runtime, &resumed)
            .await
            .unwrap());
        assert!(recv_test_sip(&pcscf).await.starts_with(b"ACK "));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), events.recv())
                .await
                .unwrap()
                .unwrap(),
            OperatorEvent::Answered { call_id, .. } if call_id == "matrix-call-a"
        ));

        for (call_id, ims_call_id) in [
            ("matrix-call-a", ims_call_a.as_str()),
            ("matrix-call-c", ims_call_c.as_str()),
        ] {
            handle_operator_command(
                &live,
                &runtime,
                OperatorCommand::HangupCall {
                    call_id: call_id.into(),
                },
            )
            .await
            .unwrap();
            let bye = recv_test_sip(&pcscf).await;
            assert!(bye.starts_with(b"BYE "));
            assert_eq!(
                sip::header_value(&bye, "Call-ID").as_deref(),
                Some(ims_call_id)
            );
        }
        *live.session.lock().await = None;
    }

    #[tokio::test]
    async fn operator_answer_activates_relay_and_maps_dtmf_payload() {
        let operator_remote = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let internal_remote = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let internal_sdp = format!(
            "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=call\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0 101\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:101 telephone-event/8000\r\na=fmtp:101 0-16\r\na=sendrecv\r\n",
            internal_remote.local_addr().unwrap().port()
        );
        let internal_audio = parse_audio_sdp(internal_sdp.as_bytes()).unwrap();
        let pending =
            PendingRtpRelay::bind("127.0.0.1".parse().unwrap(), "127.0.0.1".parse().unwrap())
                .await
                .unwrap();
        let operator_local = pending.operator_local_addr().unwrap();
        let internal_local = pending.internal_local_addr().unwrap();
        let mut call = LiveVoiceCall {
            direction: LiveVoiceDirection::MobileOriginated,
            dialog: sip::DialogIds::fresh(),
            callee_uri: "sip:+8613800138000@ims.example;user=phone".into(),
            invite_branch: "z9hG4bKtest".into(),
            initial_invite: None,
            internal_offer: MediaOffer {
                audio_endpoint: internal_remote.local_addr().unwrap(),
                audio: internal_audio,
                video: None,
                dtmf: crate::services::trunk::bridge::DtmfCapabilities {
                    rtp_event: Some(RtpTelephoneEvent {
                        payload_type: 101,
                        clock_rate: 8000,
                        events: Some("0-16".into()),
                    }),
                    sip_info: true,
                    preferred: crate::services::trunk::bridge::DtmfSource::RtpEvent,
                },
            },
            operator_local,
            internal_local,
            pending_relay: Some(pending),
            active_relay: None,
            ip_answer_wait_armed: false,
            operator_answered: false,
            next_cseq: 2,
            media_metrics: None,
            pending_operator_reinvite: None,
            pending_asterisk_reinvite: false,
            pending_video_relay: None,
            active_video_relay: None,
            operator_video_local: None,
            internal_video_local: None,
            pending_media_rollback: None,
            renegotiation_deadline: None,
            early_answer: None,
            transfer: None,
            transfer_deadline: None,
        };
        let operator_sdp = format!(
            "v=0\r\no=- 2 2 IN IP4 127.0.0.1\r\ns=call\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0 96\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:96 telephone-event/8000\r\na=fmtp:96 0-16\r\na=sendrecv\r\n",
            operator_remote.local_addr().unwrap().port()
        );
        let answer = prepare_operator_media(&mut call, operator_sdp.as_bytes()).unwrap();
        assert!(answer.contains(&format!("m=audio {} RTP/AVP 0 101", internal_local.port())));
        assert!(call.active_relay.is_some());
        let operator = OperatorLink::default();
        let mut events = operator.subscribe_events();
        let first_operator_rtp = arm_first_rtp_ip_answer(&mut call).unwrap();
        assert!(arm_first_rtp_ip_answer(&mut call).is_none());
        spawn_first_rtp_ip_answer(
            operator,
            "delayed-ip-answer".into(),
            answer.as_bytes().to_vec(),
            first_operator_rtp,
        );

        let packet = crate::connectivity::modems::ims::vowifi::voice::RtpPacket {
            payload_type: 96,
            marker: true,
            sequence: 1,
            timestamp: 160,
            ssrc: 7,
            payload: vec![5, 0, 0, 160],
        }
        .encode();
        operator_remote
            .send_to(&packet, operator_local)
            .await
            .unwrap();
        let mut received = [0u8; 256];
        let (len, _) = tokio::time::timeout(
            Duration::from_secs(1),
            internal_remote.recv_from(&mut received),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(1), events.recv())
                .await
                .unwrap()
                .unwrap(),
            OperatorEvent::Answered { call_id, body }
                if call_id == "delayed-ip-answer" && body == answer.as_bytes()
        ));
        assert_eq!(received[1] & 0x7f, 101);
        assert_eq!(&received[2..len], &packet[2..]);
    }

    #[tokio::test]
    async fn asterisk_answer_activates_mt_relay_and_maps_dtmf_payload() {
        let operator_remote = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let internal_remote = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let operator_sdp = format!(
            "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=call\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0 96\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:96 telephone-event/8000\r\na=fmtp:96 0-16\r\na=sendrecv\r\n",
            operator_remote.local_addr().unwrap().port()
        );
        let operator_audio = parse_audio_sdp(operator_sdp.as_bytes()).unwrap();
        let pending =
            PendingRtpRelay::bind("127.0.0.1".parse().unwrap(), "127.0.0.1".parse().unwrap())
                .await
                .unwrap();
        let operator_local = pending.operator_local_addr().unwrap();
        let internal_local = pending.internal_local_addr().unwrap();
        let mut call = LiveVoiceCall {
            direction: LiveVoiceDirection::MobileTerminated,
            dialog: sip::DialogIds {
                call_id: "ims-mt-1".into(),
                local_tag: "local".into(),
                remote_tag: Some("remote".into()),
                cseq: 1,
            },
            callee_uri: "sip:+8613800138000@ims.example".into(),
            invite_branch: String::new(),
            initial_invite: Some(Vec::new()),
            internal_offer: MediaOffer {
                audio_endpoint: operator_remote.local_addr().unwrap(),
                audio: operator_audio,
                video: None,
                dtmf: DtmfCapabilities {
                    rtp_event: Some(RtpTelephoneEvent {
                        payload_type: 96,
                        clock_rate: 8000,
                        events: Some("0-16".into()),
                    }),
                    sip_info: true,
                    preferred: DtmfSource::RtpEvent,
                },
            },
            operator_local,
            internal_local,
            pending_relay: Some(pending),
            active_relay: None,
            ip_answer_wait_armed: false,
            operator_answered: false,
            next_cseq: 1,
            media_metrics: None,
            pending_operator_reinvite: None,
            pending_asterisk_reinvite: false,
            pending_video_relay: None,
            active_video_relay: None,
            operator_video_local: None,
            internal_video_local: None,
            pending_media_rollback: None,
            renegotiation_deadline: None,
            early_answer: None,
            transfer: None,
            transfer_deadline: None,
        };
        let internal_sdp = format!(
            "v=0\r\no=- 2 2 IN IP4 127.0.0.1\r\ns=call\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0 101\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:101 telephone-event/8000\r\na=fmtp:101 0-16\r\na=sendrecv\r\n",
            internal_remote.local_addr().unwrap().port()
        );
        let answer = prepare_incoming_media(&mut call, internal_sdp.as_bytes()).unwrap();
        assert!(answer.contains(&format!("m=audio {} RTP/AVP 0 96", operator_local.port())));
        assert!(call.active_relay.is_some());

        let packet = crate::connectivity::modems::ims::vowifi::voice::RtpPacket {
            payload_type: 101,
            marker: true,
            sequence: 1,
            timestamp: 160,
            ssrc: 9,
            payload: vec![5, 0, 0, 160],
        }
        .encode();
        internal_remote
            .send_to(&packet, internal_local)
            .await
            .unwrap();
        let mut received = [0u8; 256];
        let (len, _) = tokio::time::timeout(
            Duration::from_secs(1),
            operator_remote.recv_from(&mut received),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(received[1] & 0x7f, 96);
        assert_eq!(&received[2..len], &packet[2..]);
    }

    #[tokio::test]
    async fn rejected_video_reinvite_restores_confirmed_audio_relay() {
        let operator_remote = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let internal_remote = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let confirmed_audio = parse_audio_sdp(
            format!(
                "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=call\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=audio {} RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=sendrecv\r\n",
                internal_remote.local_addr().unwrap().port()
            )
            .as_bytes(),
        )
        .unwrap();
        let confirmed_offer = MediaOffer {
            audio: confirmed_audio,
            audio_endpoint: internal_remote.local_addr().unwrap(),
            video: None,
            dtmf: DtmfCapabilities {
                rtp_event: None,
                sip_info: true,
                preferred: DtmfSource::SipInfo,
            },
        };
        let confirmed_pending =
            PendingRtpRelay::bind("127.0.0.1".parse().unwrap(), "127.0.0.1".parse().unwrap())
                .await
                .unwrap();
        let confirmed_operator_local = confirmed_pending.operator_local_addr().unwrap();
        let confirmed_internal_local = confirmed_pending.internal_local_addr().unwrap();
        let confirmed_relay = confirmed_pending.activate(
            operator_remote.local_addr().unwrap(),
            confirmed_offer.audio_endpoint,
            std::iter::empty::<PayloadTypeMapping>(),
        );
        let mut call = LiveVoiceCall {
            direction: LiveVoiceDirection::MobileOriginated,
            dialog: sip::DialogIds::fresh(),
            callee_uri: "sip:+601112023012@ims.example;user=phone".into(),
            invite_branch: "z9hG4bKtest".into(),
            initial_invite: None,
            internal_offer: confirmed_offer.clone(),
            operator_local: confirmed_operator_local,
            internal_local: confirmed_internal_local,
            pending_relay: None,
            active_relay: Some(confirmed_relay),
            ip_answer_wait_armed: false,
            operator_answered: true,
            next_cseq: 2,
            media_metrics: None,
            pending_operator_reinvite: None,
            pending_asterisk_reinvite: true,
            pending_video_relay: None,
            active_video_relay: None,
            operator_video_local: None,
            internal_video_local: None,
            pending_media_rollback: None,
            renegotiation_deadline: Some(Instant::now() + REINVITE_TIMEOUT),
            early_answer: None,
            transfer: None,
            transfer_deadline: None,
        };

        let upgraded_internal = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let upgraded_video = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.unwrap();
        let mut upgraded_offer = confirmed_offer.clone();
        upgraded_offer.audio_endpoint = upgraded_internal.local_addr().unwrap();
        upgraded_offer.video = Some(VideoOffer {
            description: crate::connectivity::core::ims_video::build_video_offer(
                "h264",
                99,
                "packetization-mode=1;profile-level-id=42e01f",
                upgraded_video.local_addr().unwrap().port(),
            ),
            endpoint: upgraded_video.local_addr().unwrap(),
        });
        let upgraded_pending =
            PendingRtpRelay::bind("127.0.0.1".parse().unwrap(), "127.0.0.1".parse().unwrap())
                .await
                .unwrap();
        let upgraded_operator_local = upgraded_pending.operator_local_addr().unwrap();
        let upgraded_internal_local = upgraded_pending.internal_local_addr().unwrap();
        let upgraded_video_pending =
            PendingRtpRelay::bind("127.0.0.1".parse().unwrap(), "127.0.0.1".parse().unwrap())
                .await
                .unwrap();
        let upgraded_operator_video_local = upgraded_video_pending.operator_local_addr().unwrap();
        let upgraded_internal_video_local = upgraded_video_pending.internal_local_addr().unwrap();
        call.stage_media_update(
            upgraded_offer,
            upgraded_pending,
            upgraded_operator_local,
            upgraded_internal_local,
            Some(upgraded_video_pending),
            Some(upgraded_operator_video_local),
            Some(upgraded_internal_video_local),
        );

        // Simulate a 488 response to the video upgrade.
        call.pending_asterisk_reinvite = false;
        call.renegotiation_deadline = None;
        call.rollback_media_update();
        assert_eq!(call.internal_offer, confirmed_offer);
        assert_eq!(call.operator_local, confirmed_operator_local);
        assert_eq!(call.internal_local, confirmed_internal_local);
        assert!(call.active_relay.is_some());
        assert!(call.pending_relay.is_none());
        assert!(call.active_video_relay.is_none());
        assert!(call.pending_video_relay.is_none());

        let packet = crate::connectivity::core::voice::RtpPacket {
            payload_type: 0,
            marker: false,
            sequence: 1,
            timestamp: 160,
            ssrc: 0x0506_0708,
            payload: vec![0xcc, 0xdd],
        }
        .encode();
        operator_remote
            .send_to(&packet, confirmed_operator_local)
            .await
            .unwrap();
        let mut received = [0u8; 256];
        let (len, _) = tokio::time::timeout(
            Duration::from_secs(1),
            internal_remote.recv_from(&mut received),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&received[..len], packet.as_slice());
    }

    #[tokio::test]
    async fn explicit_unregister_reuses_register_dialog_and_requires_final_success() {
        let (live, runtime, pcscf) = test_voice_session().await;
        let (expected_call_id, expected_from_tag, expected_cseq) = {
            let sessions = live.session.lock().await;
            let session = sessions.as_ref().unwrap();
            (
                session.register_ids.call_id.clone(),
                session.register_ids.from_tag.clone(),
                session.next_register_cseq,
            )
        };
        let unregister_live = live.clone();
        let unregister_runtime = Arc::clone(&runtime);
        let unregister = tokio::spawn(async move {
            unregister_live_session(&unregister_live, &unregister_runtime).await
        });

        let mut request = vec![0u8; 65_535];
        let (len, peer) =
            tokio::time::timeout(Duration::from_secs(1), pcscf.recv_from(&mut request))
                .await
                .unwrap()
                .unwrap();
        request.truncate(len);
        assert!(request.starts_with(b"REGISTER "));
        assert_eq!(
            sip::header_value(&request, "Call-ID").as_deref(),
            Some(expected_call_id.as_str())
        );
        assert!(sip::header_value(&request, "From")
            .is_some_and(|value| value.contains(&format!(";tag={expected_from_tag}"))));
        assert_eq!(
            sip::header_value(&request, "CSeq").as_deref(),
            Some(format!("{expected_cseq} REGISTER").as_str())
        );
        assert_eq!(sip::header_value(&request, "Expires").as_deref(), Some("0"));
        assert!(sip::header_value(&request, "Contact").is_some());

        let accepted =
            sip::build_response(&request, 200, "OK", Some("network-register"), None, None);
        pcscf.send_to(&accepted, peer).await.unwrap();
        assert_eq!(unregister.await.unwrap(), UnregisterResult::Confirmed);
        *live.session.lock().await = None;
    }

    #[tokio::test]
    async fn shared_register_contract_covers_cellular_ims_exchange_shape() {
        crate::connectivity::core::register::contract::assert_register_contract(
            crate::connectivity::core::register::contract::AuthenticatedExchangeStyle::SharedDriver,
            ImsRegistrationAccess::CellularIms,
        )
        .await;
    }
}

#[cfg(test)]
#[path = "refresh_tests.rs"]
mod refresh_tests;
