//! Owned imports for independent application accounts, never SIM provisioning.
//! Private JSON follows the machine-local data.db convention; it is NOT encrypted
//! at rest and must never be exposed through an API or diagnostic/export path.
use super::{
    credentials::{ImportedCredentials, Secret},
    legacy_config::ConfigDecodeKey,
    packet_transport::PacketRoute,
    rpc_stream::{RpcProperty, MAX_FIELD_BYTES, MAX_MAP_ENTRIES},
    runtime_backend::{RuntimeBootstrapInputs, RuntimeCommonBootstrapInputs, RuntimeCommonInputs, RuntimeProfile, RuntimeProfileInputs},
    runtime_provision::{AccountTrust, AccountTrustInputs},
    runtime_connector::{validate_explicit_profile, ConnectionInput},
};
use serde::{ser::SerializeSeq, Deserialize, Serialize, Serializer};
use std::{fmt, io, net::IpAddr, time::Duration};
use zeroize::{Zeroize, Zeroizing};

const INVALID: &str = "app_account_configuration_invalid";
const MAX_PRIVATE_BYTES: usize = 256 * 1024;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountConfig {
    pub credentials: ImportedCredentials,
    pub profile: ProfileConfig,
    pub bootstrap: Option<BootstrapConfig>,
    pub call_media: Option<CallMediaConfig>,
    /// Opt in to bounded cleanup of this manager's already-retired original
    /// run. Never automatic SDK startup/reconnect or unowned process takeover.
    #[serde(default)]
    pub cleanup_on_disconnect: bool,
    /// Opt-in bounded supervisor: after THIS manager's retired run completed
    /// cleanup and every original Join, repeat an explicit fresh start with the
    /// same stored revision. Not token renewal, session resume or takeover.
    #[serde(default)]
    pub reconnect: Option<ReconnectPolicy>,
}

/// Bounded retry of a disconnected run. Authentication, hosting rejection,
/// expiry, revision/owner or storage failures are never retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReconnectPolicy {
    pub max_attempts: u32,
    pub initial_delay_ms: u64,
    pub max_delay_ms: u64,
}
impl ReconnectPolicy {
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        if !(1..=16).contains(&self.max_attempts) || !(1_000..=600_000).contains(&self.initial_delay_ms)
            || self.max_delay_ms < self.initial_delay_ms || self.max_delay_ms > 3_600_000 { return Err(INVALID); }
        Ok(())
    }
    /// attempt is 1-based; exponential, saturating at max_delay_ms.
    pub(super) fn delay(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(20);
        Duration::from_millis(self.initial_delay_ms.saturating_mul(1u64 << shift).min(self.max_delay_ms))
    }
}
impl fmt::Debug for AccountConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("AccountConfig(<redacted>)") }
}

/// Native Common requires its own explicit physical Router trust/access.
///The legacy string representation is retained for old directTLS profiles.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileRoute { DirectTlsCarrier, RouterCommon(Box<RouterProfileConfig>) }
impl fmt::Debug for ProfileRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ProfileRoute(<redacted>)") }
}

#[derive(Clone,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterProfileAnchor{
    pub router_id:i32,pub host:Secret,pub port:u16,pub authority:Secret,pub root_der_base64:Secret,pub enable_sni:bool,
}
impl fmt::Debug for RouterProfileAnchor{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("RouterProfileAnchor(<redacted>)")}}
#[derive(Clone,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterProfileConfig{
    pub reference:Secret,pub anchors:Vec<RouterProfileAnchor>,pub access:Vec<ProfileProperty>,
    pub endpoint_index:usize,pub resolved_host_index:usize,pub startup_timeout_ms:u64,pub attempt_timeout_ms:u64,pub compress_above:Option<usize>,
}
impl fmt::Debug for RouterProfileConfig{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("RouterProfileConfig(<redacted>)")}}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileProperty { pub key: Vec<u8>, pub value: Vec<u8> }
impl Drop for ProfileProperty {
    fn drop(&mut self) { self.key.zeroize(); self.value.zeroize(); }
}
impl fmt::Debug for ProfileProperty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ProfileProperty(<redacted>)") }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IncomingBinding {
    pub object_id: Vec<u8>,
    pub domain: Vec<u8>,
    pub receiver_kind: Vec<u8>,
}
impl Drop for IncomingBinding {
    fn drop(&mut self) { self.object_id.zeroize(); self.domain.zeroize(); self.receiver_kind.zeroize(); }
}
impl fmt::Debug for IncomingBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("IncomingBinding(<redacted>)") }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallIncomingConfig{pub object_id:Vec<u8>,pub domain:Vec<u8>}
impl Drop for CallIncomingConfig{fn drop(&mut self){self.object_id.zeroize();self.domain.zeroize();}}
impl fmt::Debug for CallIncomingConfig{fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("CallIncomingConfig(<redacted>)")}}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootstrapConfig {
    pub account_authority: Secret,
    pub account_root_der_base64: Secret,
    pub account_enable_sni: bool,
    pub routing: Vec<ProfileProperty>,
    pub handoff_timeout_ms: u64,
}
impl fmt::Debug for BootstrapConfig {
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("BootstrapConfig(<redacted>)")}
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterBootstrapConfig {
    pub routing: Vec<ProfileProperty>,
    pub handoff_timeout_ms: u64,
}
impl fmt::Debug for RouterBootstrapConfig {
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("RouterBootstrapConfig(<redacted>)")}
}

/// Local policy for an explicit READ of the current session only. It carries
/// no object name, identity, realm, routing, or group permission.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionAliasReadConfig { pub current_session: bool }
/// Independent inbound invalidation opt-in; never a READ or WRITE grant.
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionAliasPreemptConfig { pub current_session: bool }

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileConfig {
    pub route: ProfileRoute,
    pub authority: Secret,
    pub enable_sni: bool,
    pub identity_type: Secret,
    pub domain_name: Option<Secret>,
    pub domain_id: Option<Secret>,
    pub application_id: Option<Secret>,
    pub device_info_cc: Option<Secret>,
    pub client_properties: Vec<ProfileProperty>,
    pub include_device_id: bool,
    pub login_routing: Vec<ProfileProperty>,
    pub gateway_uri: Secret,
    pub gateway_metadata: Vec<ProfileProperty>,
    pub poll_routing: Vec<ProfileProperty>,
    pub logout_routing: Vec<ProfileProperty>,
    pub incoming: Option<IncomingBinding>,
    /// 安装侧明确开启离线积压消费；默认关闭，不改变旧在线接收行为。
    #[serde(default)]
    pub offline_reception: bool,
    /// Exact ClientEx controls on the already configured receiver; default off.
    /// Does not derive object/domain, activate AccountAlive or grant readiness.
    #[serde(default)]
    pub client_ex: bool,
    /// Opt-in native local client adapter. None keeps legacy exact bindings.
    /// Known MessageReceiver/Sip.Request and CallClientEx objects are installed
    /// only on the original authenticated Common runtime, not from this flag.
    #[serde(default)]
    pub native_receivers: Option<super::native_receiver::NativeReceiverConfig>,
    /// Native Common bootstrap over the SAME explicit physical Router: the
    /// logical AccountEntry destination and DomainName/DomainId/AppId/CC come
    /// only from the matched getAppConfigs reply. Only valid with RouterCommon;
    /// `credentials.sdk.server_address` then names the bootstrap entry.
    #[serde(default)]
    pub bootstrap_via_router: Option<RouterBootstrapConfig>,
    pub call_incoming:Option<CallIncomingConfig>,
    pub call_control:Option<Vec<ProfileProperty>>,
    /// Original ClientI default #CallServerEx route, only with native receivers.
    #[serde(default)]
    pub native_call_control:bool,
    #[serde(default)]
    pub account_alive:Option<super::alive_profile::AccountAliveConfig>,
    /// Explicit original IM synchronization read policy; None sends no query.
    #[serde(default)]
    pub im_sync:Option<super::im_sync_policy::NativeImSyncConfig>,
    /// Separate opt-in for original received-position remote writes.
    #[serde(default)]
    pub im_receipts:Option<super::im_receipt_policy::NativeImReceiptConfig>,
    /// Separately installed user mark-read; only explicit user actions invoke it.
    #[serde(default)]
    pub im_user_read:Option<super::im_user_read_policy::NativeUserReadConfig>,
    /// Manual setReadStatus is separate consent, not automatic receipt policy.
    #[serde(default)]
    pub im_read_status:Option<super::im_read_status_policy::NativeReadStatusConfig>,
    /// Separately consented original IM sends, never automatic business IO.
    #[serde(default)]
    pub im_send:Option<super::im_send_policy::NativeImSendConfig>,
    /// Independent relation-changing rights; absent preserves every legacy field.
    #[serde(default)]
    pub relation_updates:Option<super::relation_update_policy::NativeRelationUpdateConfig>,
    #[serde(default)]
    pub group_management:Option<super::group_management::NativeGroupManagementConfig>,
    #[serde(default)]
    pub group_creation:Option<super::group_create::NativeGroupCreateConfig>,
    #[serde(default)]
    pub group_owner_only:Option<super::group_owner_only::GroupOwnerOnlyConfig>,
    #[serde(default)]
    pub group_mixed_write:Option<super::group_create::GroupMixedWriteConfig>,
    #[serde(default)]
    pub session_alias_read: Option<SessionAliasReadConfig>,
    #[serde(default)]
    pub session_alias_preempt: Option<SessionAliasPreemptConfig>,
    /// Independent incoming Group event opt-in, never a relation WRITE grant.
    #[serde(default)]
    pub relation_events:Option<super::group_events::NativeRelationEventsConfig>,
    #[serde(default)]
    pub org_relation_sync:Option<super::org_relation_sync::NativeOrgRelationSyncConfig>,
    #[serde(default)]
    pub relation_roster:Option<super::relation_roster::NativeRelationRosterConfig>,
    /// Explicit UID relationship inspection, independent of directory/WRITE.
    #[serde(default)]
    pub buddy_relation_check:Option<super::buddy_relation_check::NativeBuddyRelationCheckConfig>,
    pub connect_timeout_ms: u64,
    pub handshake_timeout_ms: u64,
    pub partial_timeout_ms: u64,
    pub io_timeout_ms: u64,
    pub rpc_timeout_ms: u64,
}
impl fmt::Debug for ProfileConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ProfileConfig(<redacted>)") }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileBytes { pub value: Vec<u8> }
impl Drop for ProfileBytes { fn drop(&mut self) { self.value.zeroize(); } }
impl fmt::Debug for ProfileBytes { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("ProfileBytes(<redacted>)") } }

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallMediaConfig {
    pub authority: Secret, pub root_der_base64: Secret, pub enable_sni: bool,
    pub routing: Vec<ProfileProperty>, pub features: Vec<ProfileBytes>, pub properties: Vec<ProfileProperty>,
    pub reference_decode_key: Option<Secret>, pub audio_bind_ip: IpAddr, pub allow_plain_media: bool,
    pub trunk: Option<crate::platform::config::TrunkProfileConfig>,
    #[serde(default)]
    pub native_lifecycle:Option<super::native_call_lifecycle::NativeCallLifecycleConfig>,
    #[serde(default)]
    pub call_notifications:bool,
}
impl fmt::Debug for CallMediaConfig { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("CallMediaConfig(<redacted>)") } }
impl Drop for CallMediaConfig { fn drop(&mut self) { if let Some(trunk) = &mut self.trunk { trunk.secret.zeroize(); } } }

fn required_secret(value:&Option<Secret>)->Result<&str,&'static str>{
    let value=value.as_ref().ok_or(INVALID)?.expose_to_backend();
    if value.trim().is_empty(){return Err(INVALID);}Ok(value)
}
fn borrowed(properties: &[ProfileProperty]) -> Result<Vec<RpcProperty<'_>>, &'static str> {
    if properties.len() > MAX_MAP_ENTRIES { return Err(INVALID); }
    Ok(properties.iter().map(|p| RpcProperty { key: &p.key, value: &p.value }).collect())
}
impl ProfileConfig {
    fn validate_timeouts(&self) -> Result<(), &'static str> {
        for (value, maximum) in [(self.connect_timeout_ms, 10_000),
            (self.handshake_timeout_ms, 30_000), (self.partial_timeout_ms, 30_000),
            (self.io_timeout_ms, 30_000), (self.rpc_timeout_ms, 60_000)] {
            if value == 0 || value > maximum { return Err(INVALID); }
        }
        Ok(())
    }
}
impl AccountConfig {
    fn reference_key(&self) -> Result<Option<ConfigDecodeKey>, &'static str> {
        self.credentials.sdk.reference_decode_key.as_ref().map(|key| {
            if key.expose_to_backend().trim().is_empty() { return Err(INVALID); }
            ConfigDecodeKey::supplied(key.expose_to_backend().as_bytes()).map_err(|_| INVALID)
        }).transpose()
    }

    /// Copies the EXACT supplied binary properties, never re-encodes them as text.
    /// The reference decode context comes exclusively from sdk.reference_decode_key.
    pub fn runtime_profile(&self) -> Result<RuntimeProfile, &'static str> {
        let p = &self.profile;
        p.validate_timeouts()?;
        if p.identity_type.expose_to_backend().trim().is_empty() { return Err(INVALID); }
        let router_bootstrap=p.bootstrap_via_router.is_some();
        if router_bootstrap && !matches!(&p.route,ProfileRoute::RouterCommon(_)) { return Err(INVALID); }
        // An empty gateway URI means "derive current_user_uri from the matched
        // loginSession identity" and is only supported by the native bootstrap
        // route; every other route still requires the exact URI up front.
        let derived_uri=p.gateway_uri.expose_to_backend().is_empty();
        if derived_uri && !router_bootstrap { return Err(INVALID); }
        match &p.route{
            ProfileRoute::DirectTlsCarrier=>if p.authority.expose_to_backend().trim().is_empty(){return Err(INVALID);},
            ProfileRoute::RouterCommon(_)=>if !p.authority.expose_to_backend().is_empty()||p.enable_sni||self.bootstrap.is_some(){return Err(INVALID);},
        }
        let (domain_name,domain_id,application_id,cc)=if self.bootstrap.is_some()||router_bootstrap{
            if [&p.domain_name,&p.domain_id,&p.application_id,&p.device_info_cc].iter().any(|value|value.is_some()){return Err(INVALID);}
            ("","","","")
        }else{(required_secret(&p.domain_name)?,required_secret(&p.domain_id)?,required_secret(&p.application_id)?,
            p.device_info_cc.as_ref().map(Secret::expose_to_backend).unwrap_or(""))};
        let client = borrowed(&p.client_properties)?;
        let login = borrowed(&p.login_routing)?;
        let gateway = borrowed(&p.gateway_metadata)?;
        let poll = borrowed(&p.poll_routing)?;
        let logout = borrowed(&p.logout_routing)?;
        let inputs=RuntimeProfileInputs {
            route: match &p.route { ProfileRoute::DirectTlsCarrier => PacketRoute::DirectTlsCarrier, ProfileRoute::RouterCommon(_)=>PacketRoute::NativeCommon },
            authority: p.authority.expose_to_backend(), enable_sni: p.enable_sni,
            identity_type: p.identity_type.expose_to_backend(), domain_name,
            domain_id, application_id,
            device_info_cc: cc, client_properties: &client,
            include_device_id: p.include_device_id, login_routing: &login,
            gateway_uri: p.gateway_uri.expose_to_backend(), gateway_metadata: &gateway,
            poll_routing: &poll, logout_routing: &logout,
            incoming: p.incoming.as_ref().map(|b| super::rpc_incoming::IncomingBinding {
                object_id: &b.object_id, domain: &b.domain, receiver_kind: &b.receiver_kind,
            }),
            reference_decode_key: self.reference_key()?,
            handshake_timeout: Duration::from_millis(p.handshake_timeout_ms),
            partial_timeout: Duration::from_millis(p.partial_timeout_ms),
            io_timeout: Duration::from_millis(p.io_timeout_ms),
            rpc_timeout: Duration::from_millis(p.rpc_timeout_ms),
        };
        let profile=if let ProfileRoute::RouterCommon(native)=&p.route{
            if native.anchors.is_empty()||native.anchors.len()>16{return Err(INVALID);}
            let anchors:Vec<_>=native.anchors.iter().map(|a|super::router_connector::RouterAnchor{router_id:a.router_id,host:a.host.expose_to_backend(),port:a.port,
                authority:a.authority.expose_to_backend(),root:a.root_der_base64.expose_to_backend(),enable_sni:a.enable_sni}).collect();
            let router=super::router_connector::RouterPolicy::supplied(native.reference.expose_to_backend(),&anchors).map_err(|_|INVALID)?;
            let access=borrowed(&native.access)?;
            if let Some(bootstrap)=&p.bootstrap_via_router{
                if bootstrap.handoff_timeout_ms==0||bootstrap.handoff_timeout_ms>120_000{return Err(INVALID);}
                let routing=borrowed(&bootstrap.routing)?;
                let client_key=self.credentials.sdk.client_config_decode_key.as_ref().map(|key|ConfigDecodeKey::supplied(key.expose_to_backend().as_bytes()).map_err(|_|INVALID)).transpose()?;
                RuntimeProfile::supplied_common_bootstrap(inputs,RuntimeCommonInputs{router,account_reference:"",access:&access,
                    endpoint_index:native.endpoint_index,resolved_host_index:native.resolved_host_index,connect_timeout:Duration::from_millis(p.connect_timeout_ms),
                    startup_timeout:Duration::from_millis(native.startup_timeout_ms),attempt_timeout:Duration::from_millis(native.attempt_timeout_ms),compress_above:native.compress_above},
                    RuntimeCommonBootstrapInputs{routing:&routing,client_config_decode_key:client_key,handoff_timeout:Duration::from_millis(bootstrap.handoff_timeout_ms)}).map_err(|_|INVALID)?
            }else{
                RuntimeProfile::supplied_common(inputs,RuntimeCommonInputs{router,account_reference:self.credentials.sdk.server_address.expose_to_backend(),access:&access,
                    endpoint_index:native.endpoint_index,resolved_host_index:native.resolved_host_index,connect_timeout:Duration::from_millis(p.connect_timeout_ms),
                    startup_timeout:Duration::from_millis(native.startup_timeout_ms),attempt_timeout:Duration::from_millis(native.attempt_timeout_ms),compress_above:native.compress_above}).map_err(|_|INVALID)?
            }
        }else if let Some(bootstrap)=&self.bootstrap{
            if bootstrap.handoff_timeout_ms==0||bootstrap.handoff_timeout_ms>30_000
                ||bootstrap.account_root_der_base64.expose_to_backend().len()>16_384{return Err(INVALID);}
            let routing=borrowed(&bootstrap.routing)?;
            let account_trust=AccountTrust::supplied(AccountTrustInputs{authority:bootstrap.account_authority.expose_to_backend(),
                root_der_base64:bootstrap.account_root_der_base64.expose_to_backend(),enable_sni:bootstrap.account_enable_sni}).map_err(|_|INVALID)?;
            let client_key=self.credentials.sdk.client_config_decode_key.as_ref().map(|key|ConfigDecodeKey::supplied(key.expose_to_backend().as_bytes()).map_err(|_|INVALID)).transpose()?;
            RuntimeProfile::supplied_bootstrap(inputs,RuntimeBootstrapInputs{account_trust,routing:&routing,client_config_decode_key:client_key,
                handoff_timeout:Duration::from_millis(bootstrap.handoff_timeout_ms)}).map_err(|_|INVALID)?
        }else{RuntimeProfile::supplied(inputs).map_err(|_|INVALID)?};
        if p.native_receivers.as_ref().is_some_and(|receiver| receiver.invite_notifications.is_some())
            && (!p.client_ex || !p.native_call_control || self.call_media.is_none()) { return Err(INVALID); }
        if p.native_receivers.as_ref().is_some_and(|receiver| receiver.im_messages.is_some()) && !p.client_ex { return Err(INVALID); }
        let profile=profile.with_native_receivers(p.native_receivers.as_ref()).map_err(|_|INVALID)?;
        let profile=profile.with_offline_reception(p.offline_reception).map_err(|_|INVALID)?;
        let profile=profile.with_client_ex(p.client_ex).map_err(|_|INVALID)?;
        let profile=profile.with_call_receiver(p.call_incoming.as_ref().map(|binding|super::call_binding::CallIncomingBinding{object_id:&binding.object_id,domain:&binding.domain})).map_err(|_|INVALID)?;
        let profile=if let Some(properties)=&p.call_control{profile.with_call_control(&borrowed(properties)?).map_err(|_|INVALID)?}else{profile};
        if p.native_call_control{profile.with_native_call_control().map_err(|_|INVALID)}else{Ok(profile)}
            .and_then(|profile|profile.with_account_alive(p.account_alive.as_ref()).map_err(|_|INVALID))
            .and_then(|profile|profile.with_im_sync(p.im_sync.as_ref()).map_err(|_|INVALID))
            .and_then(|profile|profile.with_im_receipts(p.im_receipts.as_ref()).map_err(|_|INVALID))
            .and_then(|profile|profile.with_user_read(p.im_user_read.as_ref()).map_err(|_|INVALID))
            .and_then(|profile|profile.with_im_read_status(p.im_read_status.as_ref()).map_err(|_|INVALID))
            .and_then(|profile|profile.with_im_send(p.im_send.as_ref()).map_err(|_|INVALID))
            .and_then(|profile|profile.with_relation_updates(p.relation_updates).map_err(|_|INVALID))
            .and_then(|profile|profile.with_group_management(p.group_management).map_err(|_|INVALID))
            .and_then(|profile|profile.with_group_creation(p.group_creation).map_err(|_|INVALID))
            .and_then(|profile|profile.with_group_owner_only(p.group_owner_only).map_err(|_|INVALID))
            .and_then(|profile|profile.with_session_alias_read(p.session_alias_read).map_err(|_|INVALID))
            .and_then(|profile|profile.with_session_alias_preempt(p.session_alias_preempt).map_err(|_|INVALID))
            .and_then(|profile|profile.with_group_mixed_write(p.group_mixed_write).map_err(|_|INVALID))
            .and_then(|profile|profile.with_buddy_relation_check(p.buddy_relation_check).map_err(|_|INVALID))
            .and_then(|profile|profile.with_relation_events(p.relation_events).map_err(|_|INVALID))
            .and_then(|profile|profile.with_org_relation_sync(p.org_relation_sync).map_err(|_|INVALID))
            .and_then(|profile|profile.with_relation_roster(p.relation_roster).map_err(|_|INVALID))
    }

    pub(super) fn runtime_calls(&self) -> Result<Option<super::call_settings::CallSettings>, &'static str> {
        let Some(media) = &self.call_media else { return Ok(None); };
        if media.native_lifecycle.is_some() && !self.profile.native_call_control {return Err(INVALID);}
        if self.profile.native_receivers.is_none() {
            if self.profile.call_incoming.is_none() || self.profile.call_control.is_none() { return Err(INVALID); }
        } else if self.profile.call_control.is_none() && !self.profile.native_call_control { return Err(INVALID); }
        let routing = borrowed(&media.routing)?; let properties = borrowed(&media.properties)?;
        let features = media.features.iter().map(|feature| feature.value.as_slice()).collect::<Vec<_>>();
        let key = media.reference_decode_key.as_ref().map(|key| ConfigDecodeKey::supplied(key.expose_to_backend().as_bytes()).map_err(|_| INVALID)).transpose()?;
        super::call_settings::CallSettings::supplied(super::call_settings::Inputs {
            authority: media.authority.expose_to_backend(), root: media.root_der_base64.expose_to_backend(), enable_sni: media.enable_sni,
            routing: &routing, features: &features, properties: &properties, key,
            connect_timeout: Duration::from_millis(self.profile.connect_timeout_ms), handshake_timeout: Duration::from_millis(self.profile.handshake_timeout_ms),
            partial_timeout: Duration::from_millis(self.profile.partial_timeout_ms), io_timeout: Duration::from_millis(self.profile.io_timeout_ms),
            rpc_timeout: Duration::from_millis(self.profile.rpc_timeout_ms), bind_ip: media.audio_bind_ip, allow_plain_media: media.allow_plain_media,
            trunk: media.trunk.as_ref(),native_lifecycle:media.native_lifecycle,call_notifications:media.call_notifications,
        }).map(Some)
    }

    /// Pure admission only: no DNS, network, SDK execution or readiness state.
    pub fn validate(&self, now: u64) -> Result<(), &'static str> {
        self.credentials.validate(now).map_err(|_| INVALID)?;
        let sdk = &self.credentials.sdk;
        let hosting = &self.credentials.hosting;
        let selector = sdk.selected_session_id.as_ref().ok_or(INVALID)?;
        // Match NativeHostingBackend's LoginCapture text and identity rules.
        for value in [&sdk.account_identity, &sdk.phone_login_token, &sdk.application_key,
            &sdk.root_der_base64, selector].into_iter().chain(sdk.device_id.iter()) {
            let text = value.expose_to_backend();
            if text.trim().is_empty() || text.contains("ENC(") || text.len() > MAX_FIELD_BYTES {
                return Err(INVALID);
            }
        }
        for value in [&sdk.server_address, &hosting.sip_number, &hosting.sip_password,
            &hosting.authname_prefix, &hosting.channel_id].into_iter()
            .chain(sdk.client_config_decode_key.iter()).chain(sdk.reference_decode_key.iter()) {
            if value.expose_to_backend().trim().is_empty() { return Err(INVALID); }
        }
        if hosting.delete_int_code.trim().is_empty()
            || sdk.account_identity.expose_to_backend().bytes().any(|b| matches!(b, b':' | b'[' | b']' | b'@'))
            || sdk.device_id.is_some() && !self.profile.include_device_id
            || self.profile.identity_type.expose_to_backend().len()
                .checked_add(1).and_then(|n| n.checked_add(sdk.account_identity.expose_to_backend().len()))
                .map_or(true, |n| n > MAX_FIELD_BYTES) {
            return Err(INVALID);
        }
        // Constructing the profile is bounded and validates all property maps,
        // incoming binding, required text, supported route and explicit deadlines.
        if let Some(policy) = &self.reconnect {
            // Retry needs the original-run cleanup proof first; never a
            // second owner racing an uncleaned retired run.
            if !self.cleanup_on_disconnect { return Err(INVALID); }
            policy.validate()?;
        }
        let _profile = self.runtime_profile()?;
        let _calls = self.runtime_calls()?;
        // Native profile construction already checked the ENTIRE logical
        //entry and separate original Router anchors; never feed it to the
        //legacy rawTCP/innerTLS connector validation or infer reverse routes.
        if matches!(&self.profile.route,ProfileRoute::RouterCommon(_)){return Ok(());}
        let key = self.reference_key()?;
        validate_explicit_profile(ConnectionInput {
            server_reference: sdk.server_address.expose_to_backend(),
            authority: self.profile.authority.expose_to_backend(),
            root_der_base64: sdk.root_der_base64.expose_to_backend(),
            enable_sni: self.profile.enable_sni,
            reference_decode_key: key.as_ref(),
        }).map_err(|_| INVALID)
    }

    /// Internal persistence only, deliberately NOT a Serialize implementation.
    pub fn encode_private(&self) -> Result<Zeroizing<Vec<u8>>, &'static str> {
        let mirror = PrivateEnvelopeRef { format_version: 1, config: PrivateConfigRef::new(self) };
        // Reserve the entire bounded buffer to avoid secret-bearing old Vec
        // allocations being freed unwiped during growth.
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_PRIVATE_BYTES));
        // Bound the writer itself, so failures/oversized imports wipe partial JSON.
        serde_json::to_writer(PrivateWriter(&mut bytes), &mirror).map_err(|_| INVALID)?;
        Ok(bytes)
    }

    /// Bounded versioned private import. Errors never include serde diagnostics.
    /// Input copy and owned fields wipe on drop. serde's internal parser scratch
    /// allocations cannot be controlled here; this is not a secure-memory claim.
    pub fn decode_private(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.is_empty() || bytes.len() > MAX_PRIVATE_BYTES { return Err(INVALID); }
        let input = Zeroizing::new(bytes.to_vec());
        let envelope: PrivateEnvelope = serde_json::from_slice(&input).map_err(|_| INVALID)?;
        if envelope.format_version != 1 { return Err(INVALID); }
        Ok(envelope.config)
    }
}

struct PrivateWriter<'a>(&'a mut Zeroizing<Vec<u8>>);
impl io::Write for PrivateWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_PRIVATE_BYTES.saturating_sub(self.0.len()) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, INVALID));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivateEnvelope { format_version: u32, config: AccountConfig }
#[derive(Serialize)]
struct PrivateEnvelopeRef<'a> { format_version: u32, config: PrivateConfigRef<'a> }
#[derive(Serialize)]
struct PrivateConfigRef<'a> { credentials: PrivateCredentialsRef<'a>, profile: PrivateProfileRef<'a>, bootstrap:Option<PrivateBootstrapRef<'a>>,
    call_media: Option<PrivateCallMediaRef<'a>>, cleanup_on_disconnect: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reconnect: Option<ReconnectPolicy> }
#[derive(Serialize)]
pub(super) struct PrivateCallMediaRef<'a> { authority: &'a str, root_der_base64: &'a str, enable_sni: bool,
    routing: PrivateProperties<'a>, features: PrivateFeatures<'a>, properties: PrivateProperties<'a>, reference_decode_key: Option<&'a str>,
    audio_bind_ip: IpAddr, allow_plain_media: bool, trunk: Option<&'a crate::platform::config::TrunkProfileConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_lifecycle:Option<super::native_call_lifecycle::NativeCallLifecycleConfig>,
    #[serde(skip_serializing_if="std::ops::Not::not")]
    call_notifications:bool,
}
#[derive(Serialize)]
struct PrivateFeatureRef<'a> { value: &'a [u8] }
struct PrivateFeatures<'a>(&'a [ProfileBytes]);
impl Serialize for PrivateFeatures<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut values = serializer.serialize_seq(Some(self.0.len()))?;
        for feature in self.0 { values.serialize_element(&PrivateFeatureRef { value: &feature.value })?; } values.end()
    }
}
#[derive(Serialize)]
pub(super) struct PrivateBootstrapRef<'a>{account_authority:&'a str,account_root_der_base64:&'a str,account_enable_sni:bool,
    routing:PrivateProperties<'a>,handoff_timeout_ms:u64}
#[derive(Serialize)]
struct PrivateCredentialsRef<'a> { sdk: PrivateSdkRef<'a>, hosting: PrivateHostingRef<'a> }
#[derive(Serialize)]
struct PrivateSdkRef<'a> {
    account_identity: &'a str, phone_login_token: &'a str, application_key: &'a str,
    server_address: &'a str, device_id: Option<&'a str>, selected_session_id: Option<&'a str>,
    root_der_base64: &'a str, client_config_decode_key: Option<&'a str>, reference_decode_key: Option<&'a str>,
    tls_only: bool, expires_at_unix_seconds: Option<u64>,
}
#[derive(Serialize)]
struct PrivateHostingRef<'a> {
    sip_number: &'a str, sip_password: &'a str, authname_prefix: &'a str, channel_id: &'a str,
    delete_int_code: &'a str, enrollment_confirmed: bool,
}
#[derive(Serialize)]
struct PrivatePropertyRef<'a> { key: &'a [u8], value: &'a [u8] }
struct PrivateProperties<'a>(&'a [ProfileProperty]);
impl Serialize for PrivateProperties<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for p in self.0 {
            seq.serialize_element(&PrivatePropertyRef { key: &p.key, value: &p.value })?;
        }
        seq.end()
    }
}
#[derive(Serialize)]
struct PrivateIncomingRef<'a> { object_id: &'a [u8], domain: &'a [u8], receiver_kind: &'a [u8] }
#[derive(Serialize)]
struct PrivateCallIncomingRef<'a>{object_id:&'a [u8],domain:&'a [u8]}
#[derive(Serialize)]
#[serde(rename_all="snake_case")]
enum PrivateProfileRoute<'a>{DirectTlsCarrier,RouterCommon(PrivateRouterProfile<'a>)}
#[derive(Serialize)]
struct PrivateRouterProfile<'a>{reference:&'a str,anchors:PrivateRouterAnchors<'a>,access:PrivateProperties<'a>,
    endpoint_index:usize,resolved_host_index:usize,startup_timeout_ms:u64,attempt_timeout_ms:u64,compress_above:Option<usize>}
#[derive(Serialize)]
struct PrivateRouterAnchor<'a>{router_id:i32,host:&'a str,port:u16,authority:&'a str,root_der_base64:&'a str,enable_sni:bool}
struct PrivateRouterAnchors<'a>(&'a [RouterProfileAnchor]);
impl Serialize for PrivateRouterAnchors<'_>{
    fn serialize<S:Serializer>(&self,serializer:S)->Result<S::Ok,S::Error>{
        let mut seq=serializer.serialize_seq(Some(self.0.len()))?;
        for a in self.0{seq.serialize_element(&PrivateRouterAnchor{router_id:a.router_id,host:a.host.expose_to_backend(),port:a.port,
            authority:a.authority.expose_to_backend(),root_der_base64:a.root_der_base64.expose_to_backend(),enable_sni:a.enable_sni})?;}seq.end()
    }
}
fn private_route(route:&ProfileRoute)->PrivateProfileRoute<'_>{match route{
    ProfileRoute::DirectTlsCarrier=>PrivateProfileRoute::DirectTlsCarrier,
    ProfileRoute::RouterCommon(route)=>PrivateProfileRoute::RouterCommon(PrivateRouterProfile{reference:route.reference.expose_to_backend(),anchors:PrivateRouterAnchors(&route.anchors),access:PrivateProperties(&route.access),
        endpoint_index:route.endpoint_index,resolved_host_index:route.resolved_host_index,startup_timeout_ms:route.startup_timeout_ms,attempt_timeout_ms:route.attempt_timeout_ms,compress_above:route.compress_above}),
}}
#[derive(Serialize)]
struct PrivateRouterBootstrapRef<'a>{routing:PrivateProperties<'a>,handoff_timeout_ms:u64}
fn private_router_bootstrap(b:&Option<RouterBootstrapConfig>)->Option<PrivateRouterBootstrapRef<'_>>{
    b.as_ref().map(|b|PrivateRouterBootstrapRef{routing:PrivateProperties(&b.routing),handoff_timeout_ms:b.handoff_timeout_ms})
}
#[derive(Serialize)]
struct PrivateDomainFilter<'a> { mode: &'static str, values: &'a [Vec<u8>] }
#[derive(Serialize)]
struct PrivateNativeReceivers<'a> { direct_domains: Option<PrivateDomainFilter<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    invite_notifications: Option<&'a super::native_invite_notifications::NativeInviteConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    im_messages: Option<&'a super::im_delivery::NativeImConfig>,
}
fn private_native_receivers(config: &Option<super::native_receiver::NativeReceiverConfig>) -> Option<PrivateNativeReceivers<'_>> {
    config.as_ref().map(|config| PrivateNativeReceivers { direct_domains: config.direct_domains.as_ref().map(|filter| PrivateDomainFilter {
        mode: match filter.mode { super::native_receiver::DomainMode::DenyList => "deny_list", super::native_receiver::DomainMode::AllowList => "allow_list" }, values: &filter.values,
    }), invite_notifications: config.invite_notifications.as_ref(), im_messages: config.im_messages.as_ref() })
}
#[derive(Serialize)]
pub(super) struct PrivateProfileRef<'a> {
    route: PrivateProfileRoute<'a>, authority: &'a str, enable_sni: bool, identity_type: &'a str,
    domain_name: Option<&'a str>, domain_id: Option<&'a str>, application_id: Option<&'a str>, device_info_cc: Option<&'a str>,
    client_properties: PrivateProperties<'a>, include_device_id: bool,
    login_routing: PrivateProperties<'a>, gateway_uri: &'a str,
    gateway_metadata: PrivateProperties<'a>, poll_routing: PrivateProperties<'a>,
    logout_routing: PrivateProperties<'a>, incoming: Option<PrivateIncomingRef<'a>>,
    #[serde(skip_serializing_if = "offline_disabled")]
    offline_reception: bool,
    #[serde(skip_serializing_if = "offline_disabled")]
    client_ex: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_receivers: Option<PrivateNativeReceivers<'a>>,
    bootstrap_via_router: Option<PrivateRouterBootstrapRef<'a>>,
    call_incoming:Option<PrivateCallIncomingRef<'a>>,call_control:Option<PrivateProperties<'a>>,
    #[serde(skip_serializing_if = "offline_disabled")]
    native_call_control:bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_alive:Option<&'a super::alive_profile::AccountAliveConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    im_sync:Option<&'a super::im_sync_policy::NativeImSyncConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    im_receipts:Option<&'a super::im_receipt_policy::NativeImReceiptConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    im_user_read:Option<&'a super::im_user_read_policy::NativeUserReadConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    im_read_status:Option<&'a super::im_read_status_policy::NativeReadStatusConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    im_send:Option<&'a super::im_send_policy::NativeImSendConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relation_updates:Option<super::relation_update_policy::NativeRelationUpdateConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_management:Option<super::group_management::NativeGroupManagementConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_creation:Option<super::group_create::NativeGroupCreateConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_owner_only:Option<super::group_owner_only::GroupOwnerOnlyConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group_mixed_write:Option<super::group_create::GroupMixedWriteConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_alias_read: Option<SessionAliasReadConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_alias_preempt: Option<SessionAliasPreemptConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relation_events:Option<super::group_events::NativeRelationEventsConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    org_relation_sync:Option<super::org_relation_sync::NativeOrgRelationSyncConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relation_roster:Option<super::relation_roster::NativeRelationRosterConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    buddy_relation_check:Option<super::buddy_relation_check::NativeBuddyRelationCheckConfig>,
    connect_timeout_ms: u64, handshake_timeout_ms: u64, partial_timeout_ms: u64,
    io_timeout_ms: u64, rpc_timeout_ms: u64,
}
fn offline_disabled(value: &bool) -> bool { !value }
fn private_properties(properties: &[ProfileProperty]) -> PrivateProperties<'_> {
    PrivateProperties(properties)
}
fn exposed(secret: &Option<Secret>) -> Option<&str> { secret.as_ref().map(Secret::expose_to_backend) }
impl<'a> PrivateConfigRef<'a> {
    fn new(config: &'a AccountConfig) -> Self {
        let s = &config.credentials.sdk;
        let h = &config.credentials.hosting;
        let p = &config.profile;
        Self {
            credentials: PrivateCredentialsRef {
                sdk: PrivateSdkRef {
                    account_identity: s.account_identity.expose_to_backend(), phone_login_token: s.phone_login_token.expose_to_backend(),
                    application_key: s.application_key.expose_to_backend(), server_address: s.server_address.expose_to_backend(),
                    device_id: exposed(&s.device_id), selected_session_id: exposed(&s.selected_session_id),
                    root_der_base64: s.root_der_base64.expose_to_backend(), client_config_decode_key: exposed(&s.client_config_decode_key),
                    reference_decode_key: exposed(&s.reference_decode_key), tls_only: s.tls_only,
                    expires_at_unix_seconds: s.expires_at_unix_seconds,
                },
                hosting: PrivateHostingRef {
                    sip_number: h.sip_number.expose_to_backend(), sip_password: h.sip_password.expose_to_backend(),
                    authname_prefix: h.authname_prefix.expose_to_backend(), channel_id: h.channel_id.expose_to_backend(),
                    delete_int_code: &h.delete_int_code, enrollment_confirmed: h.enrollment_confirmed,
                },
            },
            profile: PrivateProfileRef {
                route: private_route(&p.route),
                authority: p.authority.expose_to_backend(), enable_sni: p.enable_sni,
                identity_type: p.identity_type.expose_to_backend(), domain_name: exposed(&p.domain_name),
                domain_id: exposed(&p.domain_id), application_id: exposed(&p.application_id),
                device_info_cc: exposed(&p.device_info_cc), client_properties: private_properties(&p.client_properties),
                include_device_id: p.include_device_id, login_routing: private_properties(&p.login_routing),
                gateway_uri: p.gateway_uri.expose_to_backend(), gateway_metadata: private_properties(&p.gateway_metadata),
                poll_routing: private_properties(&p.poll_routing), logout_routing: private_properties(&p.logout_routing),
                incoming: p.incoming.as_ref().map(|b| PrivateIncomingRef { object_id: &b.object_id, domain: &b.domain, receiver_kind: &b.receiver_kind }),
                offline_reception: p.offline_reception,
                client_ex: p.client_ex,
                native_receivers: private_native_receivers(&p.native_receivers),
                bootstrap_via_router: private_router_bootstrap(&p.bootstrap_via_router),
                call_incoming:p.call_incoming.as_ref().map(|binding|PrivateCallIncomingRef{object_id:&binding.object_id,domain:&binding.domain}),
                call_control:p.call_control.as_ref().map(|properties|PrivateProperties(properties)),
                native_call_control:p.native_call_control,account_alive:p.account_alive.as_ref(),im_sync:p.im_sync.as_ref(),im_receipts:p.im_receipts.as_ref(),im_user_read:p.im_user_read.as_ref(),im_read_status:p.im_read_status.as_ref(),im_send:p.im_send.as_ref(),relation_updates:p.relation_updates,group_management:p.group_management,group_creation:p.group_creation,relation_events:p.relation_events,org_relation_sync:p.org_relation_sync,relation_roster:p.relation_roster,buddy_relation_check:p.buddy_relation_check,
                group_owner_only:p.group_owner_only, group_mixed_write:p.group_mixed_write, session_alias_read:p.session_alias_read, session_alias_preempt:p.session_alias_preempt,
                connect_timeout_ms: p.connect_timeout_ms, handshake_timeout_ms: p.handshake_timeout_ms,
                partial_timeout_ms: p.partial_timeout_ms, io_timeout_ms: p.io_timeout_ms, rpc_timeout_ms: p.rpc_timeout_ms,
            },
            cleanup_on_disconnect: config.cleanup_on_disconnect,
            reconnect: config.reconnect,
            call_media: config.call_media.as_ref().map(|media| PrivateCallMediaRef { authority: media.authority.expose_to_backend(),
                root_der_base64: media.root_der_base64.expose_to_backend(), enable_sni: media.enable_sni,
                routing: PrivateProperties(&media.routing), features: PrivateFeatures(&media.features), properties: PrivateProperties(&media.properties),
                reference_decode_key: exposed(&media.reference_decode_key), audio_bind_ip: media.audio_bind_ip, allow_plain_media: media.allow_plain_media,
                trunk: media.trunk.as_ref(),native_lifecycle:media.native_lifecycle,call_notifications:media.call_notifications }),
            bootstrap:config.bootstrap.as_ref().map(|b|PrivateBootstrapRef{account_authority:b.account_authority.expose_to_backend(),
                account_root_der_base64:b.account_root_der_base64.expose_to_backend(),account_enable_sni:b.account_enable_sni,
                routing:private_properties(&b.routing),handoff_timeout_ms:b.handoff_timeout_ms}),
        }
    }
}

/// Internal storage mirrors shared with the provider's installation tables.
/// Deliberately do not implement Serialize for Secret/AccountConfig or expose
/// these values through a public configuration view.
pub(super) fn private_profile_ref(p: &ProfileConfig) -> PrivateProfileRef<'_> {
    PrivateProfileRef {
        route: private_route(&p.route),
        authority: p.authority.expose_to_backend(), enable_sni: p.enable_sni,
        identity_type: p.identity_type.expose_to_backend(), domain_name: exposed(&p.domain_name),
        domain_id: exposed(&p.domain_id), application_id: exposed(&p.application_id),
        device_info_cc: exposed(&p.device_info_cc), client_properties: private_properties(&p.client_properties),
        include_device_id: p.include_device_id, login_routing: private_properties(&p.login_routing),
        gateway_uri: p.gateway_uri.expose_to_backend(), gateway_metadata: private_properties(&p.gateway_metadata),
        poll_routing: private_properties(&p.poll_routing), logout_routing: private_properties(&p.logout_routing),
        incoming: p.incoming.as_ref().map(|b| PrivateIncomingRef { object_id: &b.object_id, domain: &b.domain, receiver_kind: &b.receiver_kind }),
        offline_reception: p.offline_reception,
        client_ex: p.client_ex,
        native_receivers: private_native_receivers(&p.native_receivers),
        bootstrap_via_router: private_router_bootstrap(&p.bootstrap_via_router),
        call_incoming: p.call_incoming.as_ref().map(|b| PrivateCallIncomingRef { object_id: &b.object_id, domain: &b.domain }),
        call_control: p.call_control.as_deref().map(private_properties),
        native_call_control:p.native_call_control,account_alive:p.account_alive.as_ref(),im_sync:p.im_sync.as_ref(),im_receipts:p.im_receipts.as_ref(),im_user_read:p.im_user_read.as_ref(),im_read_status:p.im_read_status.as_ref(),im_send:p.im_send.as_ref(),relation_updates:p.relation_updates,group_management:p.group_management,group_creation:p.group_creation,relation_events:p.relation_events,org_relation_sync:p.org_relation_sync,relation_roster:p.relation_roster,buddy_relation_check:p.buddy_relation_check,
        group_owner_only:p.group_owner_only, group_mixed_write:p.group_mixed_write, session_alias_read:p.session_alias_read, session_alias_preempt:p.session_alias_preempt,
        connect_timeout_ms: p.connect_timeout_ms, handshake_timeout_ms: p.handshake_timeout_ms,
        partial_timeout_ms: p.partial_timeout_ms, io_timeout_ms: p.io_timeout_ms, rpc_timeout_ms: p.rpc_timeout_ms,
    }
}
pub(super) fn private_bootstrap_ref(b: &BootstrapConfig) -> PrivateBootstrapRef<'_> {
    PrivateBootstrapRef { account_authority: b.account_authority.expose_to_backend(), account_root_der_base64: b.account_root_der_base64.expose_to_backend(),
        account_enable_sni: b.account_enable_sni, routing: private_properties(&b.routing), handoff_timeout_ms: b.handoff_timeout_ms }
}
pub(super) fn private_call_media_ref(m: &CallMediaConfig) -> PrivateCallMediaRef<'_> {
    PrivateCallMediaRef { authority: m.authority.expose_to_backend(), root_der_base64: m.root_der_base64.expose_to_backend(), enable_sni: m.enable_sni,
        routing: PrivateProperties(&m.routing), features: PrivateFeatures(&m.features), properties: PrivateProperties(&m.properties),
        reference_decode_key: exposed(&m.reference_decode_key), audio_bind_ip: m.audio_bind_ip, allow_plain_media: m.allow_plain_media, trunk: m.trunk.as_ref(),native_lifecycle:m.native_lifecycle,call_notifications:m.call_notifications }
}

#[cfg(test)]
#[path = "account_config_tests.rs"]
pub(crate) mod tests;
