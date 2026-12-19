export interface ApiResponse<T> {
  status: string
  message: string
  data?: T
}

// Separate from operational data: never pass these cards to line controls.
export interface PassiveModemInventory {
  line_id: string
  manufacturer: string
  model: string
  slot_source: string
  slot_stable: boolean
  uim_slot: number
  present: boolean
  sim_missing: boolean | null
  observation_source: 'modemmanager_cache'
}

export interface LineInventoryResponse<T> extends ApiResponse<T[]> {
  display_only_lines?: PassiveModemInventory[]
  blocked_reason?: string
}

export interface AuthStatusResponse {
  configured: boolean
  authenticated: boolean
  settings?: SecurityConfig
}

export interface SecurityConfig {
  password_protection_enabled: boolean
  password_min_length: number
  password_require_letters: boolean
  password_require_digits: boolean
  password_require_symbols: boolean
  session_ttl_seconds: number
  idle_timeout_seconds: number
}

export interface AuthSettingsResponse {
  configured: boolean
  settings: SecurityConfig
}

export interface LoginRequest {
  password: string
}

export interface ChangePasswordRequest {
  new_password: string
}

/** Per-line eSIM (eUICC) management control and detection state. */
export interface LineEsimControlResponse {
  line_id: string
  /** `null` = auto (follow detection); `true`/`false` = explicit override. */
  esim_control: boolean | null
  sim_type: string
  esim_status: string
  /** Whether the discovered SIM advertises a eUICC chip. */
  euicc_detected: boolean
  /** Effective result: may this line run lpac eSIM operations right now? */
  esim_enabled: boolean
}

export interface EsimCommandResponse {
  code: number
  status: string
  action: string
  msg: string
  data?: unknown
}

export interface EsimEuiccInfo {
  eid: string
  status: string
  manufacturer: string
  memory_total_kb?: number
  memory_available_kb?: number
  raw: unknown
}

export interface EsimConfig {
  lpac_path: string
  /** Deprecated global reader fields returned by older backends. */
  apdu_backend?: string
  http_backend?: string
  at_device?: string
  qmi_device?: string
  qmi_uim_slot?: number
}

export interface EsimReaderConfig {
  apdu_backend: string
  http_backend: string
  at_device: string
  qmi_device: string
  qmi_uim_slot: number
  pcsc_reader_name: string
  pcsc_reader_index?: number | null
  mbim_device: string
  mbim_uim_slot: number
  mbim_use_proxy: boolean
  mbim_skip_slot_mapping: boolean
}

export interface EsimProfile {
  iccid: string
  name: string
  provider: string
  state: string
  class: string
  imsi?: string
  msisdn?: string
  smsc?: string
  smdp?: string
  matching_id?: string
  isdp_aid?: string
  mcc?: string
  mnc?: string
  disable_allowed?: boolean
  delete_allowed?: boolean
  raw: unknown
}

export interface EsimProfilesResponse {
  profiles: EsimProfile[]
}

export interface EsimLpacStatusResponse {
  installed: boolean
  usable: boolean
  path: string
  arch: string
  glibc_version: string
  asset_name: string
  message: string
  source?: string
}

export interface EsimLpacRepairRequest {
  proxy_prefix?: string
  asset_url?: string
}

export interface EsimDownloadRequest {
  smdp: string
  matching_id: string
  confirmation_code?: string
  imei?: string
}

export interface EsimLpacRepairResponse {
  installed: boolean
  path: string
  arch: string
  asset_name: string
  asset_url: string
  message: string
}

export interface CarrierCatalogStatusResponse {
  installed: boolean
  usable: boolean
  path: string
  release_id: string
  generated_at: string
  sealed: boolean
  cellular_ims_profiles: number
  vowifi_profiles: number
  message: string
}

export interface CarrierCatalogAsset {
  name: string
  label: string
  size: number
  download_url: string
}

/** Databases in the upstream release, enumerated at request time. */
export interface CarrierCatalogAssetsResponse {
  release_tag: string
  published_at: string
  assets: CarrierCatalogAsset[]
  message: string
}

export interface CarrierCatalogInstallRequest {
  proxy_prefix?: string
  asset_url?: string
}

export interface CarrierCatalogInstallResponse {
  installed: boolean
  path: string
  asset_url: string
  release_id: string
  generated_at: string
  cellular_ims_profiles: number
  vowifi_profiles: number
  message: string
}

export interface DeviceInfo {
  imei: string
  manufacturer: string
  model: string
  revision?: string
  online: boolean
  powered: boolean
}

export interface SimInfo {
  present: boolean
  iccid: string
  imsi: string
  phone_numbers: string[]
  sms_center: string
  mcc: string
  mnc: string
  phone_number_is_manual?: boolean
  sms_center_is_manual?: boolean
  sim_path: string
  modem_path: string
  sim_type: string
  esim_status: string
  active: boolean
  operator_name: string
  registered_operator_name: string
  registered_operator_code: string
  lock_status: string
  pin1_retries?: number
  puk1_retries?: number
  pin2_retries?: number
  puk2_retries?: number
  carrier_config: string
  carrier_config_revision: string
  sms_used?: number | null
  sms_total?: number | null
}

export interface UpdateSimCacheRequest {
  phone_number?: string
  sms_center?: string
}

export interface NetworkInfo {
  operator_name: string
  registration_status: string
  technology_preference: string
  signal_strength: number
  mcc?: string
  mnc?: string
}

export interface ServingCell {
  tech: string
  cell_id: number
  tac: number
}

export interface CellInfo {
  is_serving: boolean
  tech: string
  cell_id?: number
  band: string
  arfcn: string
  pci: string
  rsrp: string
  rsrq: string
  sinr: string
  earfcn?: string
  nrarfcn?: string
  type?: string
  ssb_rsrp?: string
  ssb_rsrq?: string
  ssb_sinr?: string
}

export interface CellsResponse {
  serving_cell: ServingCell
  cells: CellInfo[]
}

export interface QosInfo {
  qci: number
  dl_speed: number
  ul_speed: number
  raw_response?: string
  /** When set, dl/ul are estimated from WWAN netdev byte counters (not 3GPP QCI/AMBR). */
  source?: 'interface'
}

export interface ThermalZone {
  zone: string
  type: string
  label?: string
  temperature: number
}

export interface RoamingResponse {
  roaming_allowed: boolean
  is_roaming: boolean
}

/** Body of the per-line roaming toggle; there is no device-wide equivalent. */
export interface RoamingRequest {
  allowed: boolean
}

export interface AirplaneModeResponse {
  enabled: boolean
  powered: boolean
  online: boolean
}

export interface BasebandRestartStep {
  step: string
  status: string
  detail?: string
}

export interface BasebandRestartResponse {
  steps: BasebandRestartStep[]
  running: boolean
  current_registration?: string
}

export interface NetworkSpeed {
  interface: string
  rx_bytes_per_sec: number
  tx_bytes_per_sec: number
  total_rx_bytes: number
  total_tx_bytes: number
}

export interface NetworkSpeedResponse {
  interfaces: NetworkSpeed[]
  interval_seconds: number
}

export interface MemoryInfo {
  total_bytes: number
  available_bytes: number
  used_bytes: number
  used_percent: number
  cached_bytes: number
  buffers_bytes: number
}

export interface UptimeInfo {
  uptime_seconds: number
  idle_seconds: number
  uptime_formatted: string
}

export interface SystemInfo {
  sysname: string
  nodename: string
  release: string
  version: string
  machine: string
  domainname?: string
  full_info: string
}

export interface DiskInfo {
  mount_point: string
  fs_type: string
  total_bytes: number
  used_bytes: number
  available_bytes: number
  used_percent: number
}

export interface CpuLoadInfo {
  load_1min: number
  load_5min: number
  load_15min: number
  core_count: number
  load_percent: number
}

export interface SystemStatsResponse {
  network_speed: NetworkSpeedResponse
  memory: MemoryInfo
  disk: DiskInfo[]
  cpu_load: CpuLoadInfo
  uptime: UptimeInfo
  system_info: SystemInfo
  temperature: ThermalZone[]
}

export interface IpAddress {
  address: string
  prefix_len: number
  ip_type: string
  scope: string
}

export interface NetworkInterfaceInfo {
  name: string
  status: string
  is_wireless?: boolean
  is_cellular?: boolean
  is_default_ipv4?: boolean
  is_default_ipv6?: boolean
  mac_address?: string
  mtu: number
  ip_addresses: IpAddress[]
  rx_bytes: number
  tx_bytes: number
  rx_packets: number
  tx_packets: number
  rx_errors: number
  tx_errors: number
}

export interface NetworkInterfacesResponse {
  interfaces: NetworkInterfaceInfo[]
  total_count: number
}

export interface ConnectionAddressesResponse {
  ipv4: string[]
  ipv6: string[]
  ipv4_interface?: string
  ipv6_interface?: string
}

export type RadioMode = 'auto' | 'lte' | 'nr'

export interface RadioModeResponse {
  mode: string
  technology_preference: string
  supported_modes: string[]
}

export interface BandLockStatus {
  locked: boolean
  supported_lte_fdd_bands: number[]
  supported_lte_tdd_bands: number[]
  supported_nr_fdd_bands: number[]
  supported_nr_tdd_bands: number[]
  lte_fdd_bands: number[]
  lte_tdd_bands: number[]
  nr_fdd_bands: number[]
  nr_tdd_bands: number[]
}

export interface BandLockRequest {
  lte_fdd_bands: number[]
  lte_tdd_bands: number[]
  nr_fdd_bands: number[]
  nr_tdd_bands: number[]
}

export interface CellLockRatStatus {
  rat: number
  rat_name: string
  enabled: boolean
  lock_type: number
  pci: number | null
  arfcn: number | null
}

export interface CellLockStatusResponse {
  rat_status?: CellLockRatStatus[]
  any_locked: boolean
}

export interface CellLockRequest {
  rat: number
  enable: boolean
  lock_type?: number
  pci?: number
  arfcn?: number
}

export interface CellLockResult {
  locked?: boolean
  tech?: string
  arfcn?: number
  pci?: number
  success?: boolean
  steps?: string[]
  raw_response?: string
}

export interface SmsMessage {
  id: number
  direction: string
  phone_number: string
  content: string
  timestamp: string
  status: string
  pdu?: string
  transport?: string
  line_id?: string
}

export interface ModemBinding {
  line_id: string
  display_order: number
  slot_label: string
  slot_source: string
  slot_stable: boolean
  slot_conflict: boolean
  modem_id: string
  modem_path: string
  manufacturer: string
  model: string
  device_family?: string
  control_transport?: string
  primary_port: string
  qmi_device?: string | null
  uim_slot: number
  sim_path?: string | null
  sim_iccid: string
  operator_id: string
  state: string
  present: boolean
  /** ModemManager SimType: "physical" | "esim" | "unknown". */
  sim_type?: string
  /** ModemManager EsimStatus: "none" | "no-profiles" | "with-profiles" | "unknown". */
  esim_status?: string
  /** "baseband" for a cellular modem line, "reader" for a standalone SIM reader. */
  line_kind?: string
}

export type ImsProfileSource = 'database' | 'carrier_catalog' | 'derived'

export interface ImsProfileCandidate {
  source: ImsProfileSource
  /** Missing/null means automatic IMSI/Home-PLMN matching inside the selected source. */
  profile_id?: string | null
}

export interface ImsProfileSelectionConfig {
  /** Exactly three ordered logical attempts, stored independently on each physical line. */
  attempts: ImsProfileCandidate[]
}

export interface CellularImsProfileAttemptResult {
  index: number
  requested_source: ImsProfileSource
  requested_profile_id?: string
  effective_source?: ImsProfileSource
  effective_profile_id?: string
  fallback_reason?: string
  outcome: string
  error_code?: string
  at: string
}

export interface CellularImsConnectionAttempt {
  sequence: number
  stage: string
  ip_family?: string
  outcome: string
  error_code?: string
  detail?: string
  at_cid?: number
  qmi_device?: string
  bearer_path?: string
  interface?: string
  pcscf?: string
  at: string
}

export type ImsFactSource = 'unknown' | 'database' | 'carrier_catalog' | 'derived' | 'sim_override' | 'isim' | 'usim' | 'environment' | 'bearer_pco' | 'profile' | 'access_configuration' | 'dns' | 'dhcp' | 'runtime'
export type ImsFactFamily = 'unknown' | 'ipv4' | 'ipv6' | 'ipv4v6'
export type ImsFactProcedure = 'not_observed' | 'initial' | 'refresh' | 'unregister' | 'registration_event'
export interface ImsIpsecAlgorithms {
  integrity: 'hmac_sha1_96' | 'hmac_md5_96'
  encryption: 'aes_cbc' | 'null'
}
/** Execution facts, not profile estimates or authority to change readiness. */
export interface ImsRegistrationDiagnostics {
  version: number
  observed: boolean
  procedure: ImsFactProcedure
  profile_id?: string | null
  profile_source: ImsFactSource
  identity_source: 'unknown' | 'isim' | 'usim_derived' | 'sim_override_derived'
  declared_identity_source: 'unknown' | 'isim' | 'derived' | 'carrier_device_model' | 'other'
  identity_rule_status: 'not_observed' | 'uicc_resolved' | 'standard_derived' | 'declared_only'
  domain_source: ImsFactSource
  realm_source: ImsFactSource
  requested_family: ImsFactFamily
  granted_family: ImsFactFamily
  signaling_family: ImsFactFamily
  pcscf_source: ImsFactSource
  transport: 'unknown' | 'udp' | 'tcp' | 'tls'
  pcscf_port?: number | null
  signaling_port?: number | null
  socket_ready: boolean
  endpoint_index?: number | null
  endpoint_count?: number | null
  tls_verification: 'not_observed' | 'not_applicable' | 'pending' | 'verified' | 'failed'
  tls_algorithms?: { version?: string | null; cipher_suite?: string | null } | null
  offered_ipsec?: ImsIpsecAlgorithms[] | null
  negotiated_ipsec: ImsIpsecAlgorithms[]
  security_mode: 'unknown' | 'plain' | 'ipsec' | 'tls'
  digest_algorithm?: 'akav1_md5' | 'akav2_md5' | 'akav2_sha256' | 'plain_md5' | null
  rspauth_verified?: boolean | null
  failure?: {
    scope: 'unknown' | 'endpoint' | 'bearer' | 'binding' | 'authentication' | 'negotiation' | 'local' | 'ownership'
    reason_code?: string | null
    sip_status?: number | null
    auth_stage?: 'initial' | 'authentication' | 'authenticated' | null
    lease_negotiation_observed: boolean
    response_retry_after_seconds?: number | null
    response_retry_after_invalid: boolean
    procedure: ImsFactProcedure
    endpoint_index?: number | null
  } | null
  wait: { status: 'unknown' | 'ready' | 'waiting' | 'stopped'; retry_after_seconds?: number | null; not_before?: string | null }
  negotiated_from_success: boolean
  updated_at?: string | null
}

export interface CellularImsRuntimeStatus {
  phase: string
  stage: string
  registration_mode: string
  diagnostics?: ImsRegistrationDiagnostics
  pcscf?: string
  session_started_at?: string
  registered_at?: string
  last_register_refresh_at?: string
  last_rx_at?: string
  last_tx_at?: string
  last_error?: string
  last_failure_at?: string
  next_retry_at?: string
  registered: boolean
  sent_count: number
  received_count: number
  duplicate_count: number
  reconnect_count: number
  register_refresh_count: number
  data_path_mode?: string
  /** Primary QMI control port — ModemManager uses this for normal mobile data. */
  qmi_device?: string
  /** Opaque endpoint selected by the native IMS bearer provider. */
  native_bearer_endpoint?: string
  /** Opaque retained-session identifier selected by the provider. */
  native_bearer_session?: string
  bearer_interface?: string
  bearer_ip_type?: string
  current_ip_family?: string
  identity_source?: string
  profile_id?: string
  profile_source?: 'carrier_catalog' | 'database' | 'derived'
  profile_fallback_reason?: string
  profile_candidate_index?: number
  profile_candidate_source?: ImsProfileSource
  profile_candidate_profile_id?: string
  profile_attempt_results: CellularImsProfileAttemptResult[]
  usim_aid?: string
  isim_aid?: string
  connection_attempts: CellularImsConnectionAttempt[]
  recovery_state: 'idle' | 'waiting_modem' | 'waiting_native_endpoint' | 'restarting_baseband' | 'connecting' | 'registered' | 'exhausted'
  recovery_source?: string
  retry_attempt: number
  retry_max: number
  modem_restart_attempt: number
  modem_restart_max: number
  manual_retry_available: boolean
}

export type TrunkRegistrationMode = 'static_peer' | 'outbound_register'
export type TrunkIncomingMode = 'secondary_dial' | 'bound_pending' | 'bound_immediate'
export type TrunkIpConnectMode = 'first_rtp' | 'gsm_answer'

export interface TrunkProfileConfig {
  enabled: boolean
  registration_mode: TrunkRegistrationMode
  asterisk_host: string
  asterisk_port: number
  local_port: number
  username: string
  secret: string
  context: string
  incoming_mode: TrunkIncomingMode
  incoming_binding: string
  outgoing_binding: string
  ip_connect_mode: TrunkIpConnectMode
  codec_allow: string[]
  register_expiry_secs: number
  match_host?: string | null
  vowifi_only: boolean
  allow_home_cellular_calls?: boolean
}

export interface TrunkRuntimeStatus {
  phase: string
  stage: string
  enabled: boolean
  registration_mode: TrunkRegistrationMode
  peer?: string
  local_endpoint?: string
  registered: boolean
  last_sip_status?: number
  started_at?: string
  registered_at?: string
  expires_at?: string
  next_retry_at?: string
  last_error?: string
  register_attempts: number
  reconnect_count: number
  active_dialogs: number
  active_calls: number
  sip_rx_frames: number
  sip_rx_bytes: number
  sip_tx_frames: number
  sip_tx_bytes: number
  invite_count: number
  reinvite_count: number
  media_negotiations: number
  video_negotiations: number
  operator_commands: number
  operator_events: number
  dtmf_events: number
  active_media_relays: number
  rtp_from_asterisk_packets: number
  rtp_from_asterisk_bytes: number
  rtp_to_asterisk_packets: number
  rtp_to_asterisk_bytes: number
  last_activity_at?: string
}

export interface TrunkProfileResponse {
  line_id: string
  modem: ModemBinding
  trunk: TrunkProfileConfig
  secret_set: boolean
  runtime: TrunkRuntimeStatus
}

export interface AutoRestoreConfig {
  initial_delay_secs: number
  attempts: number
  retry_delay_secs: number
}

export interface LineProfileConfig {
  line_id: string
  enabled: boolean
  cellular_ims_connection_enabled: boolean
  cellular_ims_auto_restore: AutoRestoreConfig
  cellular_ims_profile_selection: ImsProfileSelectionConfig
  vilte: VilteConfig
  vowifi: LineVowifiConfig
  trunk: TrunkProfileConfig
  data_connection_enabled: boolean
  data_proxy: LineDataProxyConfig
  roaming_allowed: boolean
  airplane_mode_enabled: boolean
  /**
   * Per-line eSIM management override. `null`/undefined = auto (managed only
   * when the SIM reports a eUICC chip), `true` = force eSIM controls on,
   * `false` = treat as a plain SIM (no lpac calls).
   */
  esim_control?: boolean | null
  esim_reader: EsimReaderConfig
}

export interface LineDataProxyConfig {
  listen_ip: string
  listen_port: number
  username?: string
  password?: string
}

export interface DataProxyStatus {
  running: boolean
  phase: string
  stage: string
  listen_ip?: string | null
  port?: number | null
  interface_name?: string | null
  protocols: string[]
  auth_required?: boolean
  last_error?: string | null
  /** Cumulative traffic, surviving restarts. */
  traffic: DataProxyTraffic
  /** Whether this SIM has carried any proxied traffic at all. */
  traffic_used: boolean
}

// ===================== VoWiFi carrier profile database =====================

export interface CarrierProfileMetaRecord {
  profile_id: string
  mcc: string
  mnc: string
  mnc_len: number
  plmn: string
  country_iso2: string
  brand: string
  operator_legal_name: string
  aliases: string[]
  source_refs: string[]
  last_verified: string
}

export interface ProfileIdentityPolicyRecord {
  device_model_hint: string
  spoof_imei: boolean
  /** Present a device identity (IMEI) during IKE_AUTH. */
  device_identity_enabled: boolean
  /** null = use the modem's own IMEI. */
  device_identity_imei: string | null
}

export interface EpdgPolicyRecord {
  host: string
  port: number
  apn: string | null
  ip_stack: 'ipv4' | 'ipv6' | 'ipv4v6'
  dns_server: string | null
  /** Ordered DNS servers tried in turn when resolving the ePDG. */
  dns_servers: string[]
}

export interface Ikev2PolicyRecord {
  nat_keepalive_seconds: number
  dpd_interval_seconds: number
  reauth_interval_seconds: number | null
  ike_proposals: string[]
  esp_proposals: string[]
  aka_challenge_mode: string
  include_epdg_idr: boolean
  /** Optional RFC822 IDi template. MCC 999 profiles must set this explicitly. */
  identity_template: string | null
}

export type RequestUriPolicy = 'home_domain' | 'registrar' | 'pcscf' | 'configured'
export type InitialAuthorization = 'none' | 'aka_empty' | 'digest_empty' | 'implementation_variant'
export type ContactMode = 'standard' | 'android_default' | 'legacy' | 'custom'
export type AccessIdentityPolicy =
  | 'omit'
  | 'static'
  | 'dynamic_if_known'
  | 'required_dynamic'

export interface RegisterPolicyRecord {
  supported_header: string
  request_uri_policy: RequestUriPolicy
  include_pani_initial: boolean
  include_pani_authenticated: boolean
  initial_authorization: InitialAuthorization
  include_mmtel_features: boolean
  include_route_header: boolean
  include_visited_network: boolean
  include_p_preferred_identity: boolean
  visited_network_header: string | null
  allow_methods: string | null
  strict_security_server_offer: boolean
  enable_initial_reject_fallback: boolean
  use_plain_digest_placeholder: boolean
  require_sec_agree_headers: boolean
  proxy_require_sec_agree_headers: boolean
  sec_agree_mode: 'auto' | 'required' | 'disabled'
  security_client_mechanisms: string[]
  live_header_variant_set: string
  expires_seconds: number
  access_network_info: string
  pani_identity_policy: AccessIdentityPolicy
  cellular_network_info: string | null
  cni_identity_policy: AccessIdentityPolicy
  contact_mode: ContactMode
  contact_param_order: string[]
  always_add_sip_instance: boolean
  enable_cellular_network_info: boolean
  temporary_status_codes: number[]
  forbidden_status_codes: number[]
  initial_reject_fallback_status_codes: number[]
  temporary_retry_seconds: number
}

export type ImsBearerCapabilitySupport = 'supported' | 'unsupported' | 'unknown'

/** Passive adapter support, never current network or registration readiness. */
export interface ImsBearerCapabilities {
  auth_none: ImsBearerCapabilitySupport
  pap: ImsBearerCapabilitySupport
  chap: ImsBearerCapabilitySupport
  pap_or_chap: ImsBearerCapabilitySupport
  pco_request_policy: ImsBearerCapabilitySupport
  pco_pcscf_addresses: ImsBearerCapabilitySupport
  pco_pcscf_domains: ImsBearerCapabilitySupport
  dhcp_information: ImsBearerCapabilitySupport
}

/** Public metadata only. Credential values are deliberately not in this type. */
export interface ImsBearerPolicy {
  authentication: {
    method: 'unspecified' | 'none' | 'pap' | 'chap' | 'pap_or_chap'
    username_present?: boolean
    password_present?: boolean
  }
  pcscf_via_pco: 'network_default' | 'required' | 'disabled'
  pcscf_via_dhcp: 'disabled' | 'information_request'
}

export interface EffectiveImsBearerPolicy extends ImsBearerPolicy {
  source: string
  validation_error?: string
}

export interface EffectiveImsField { value: string; source: string }
export interface EffectiveImsProfile {
  profile_id: string
  domain: EffectiveImsField
  realm: EffectiveImsField
  pcscf?: EffectiveImsField
  registrar?: EffectiveImsField
  ims_apn?: EffectiveImsField
  pinned_profile_id?: EffectiveImsField
  bearer?: EffectiveImsBearerPolicy
}

export interface ImsPolicyRecord {
  /** Redacted metadata. Omit on unchanged saves; never replay as credentials. */
  bearer?: ImsBearerPolicy
  /** Request-only guard: require an existing policy at this profile/APN. */
  bearer_unchanged?: true
  domain: string
  realm: string
  registrar: string | null
  pcscf: string | null
  transport: string
  local_port: number
  user_agent: string
  identity_source: string
  tcp_keepalive_seconds: number
  options_ping_interval_seconds: number
  register: RegisterPolicyRecord
}

export interface SmsPolicyRecord {
  receiver_transport: string
  smsc_auth_required: boolean
}

export interface VoiceCodecPolicyRecord {
  codec: string
  payload_type: number | null
  sample_rate: number | null
  fmtp: string | null
}

export interface VoicePolicyRecord {
  vowifi_enabled: boolean
  carrier_fallback_enabled: boolean
  preferred_codecs: string[]
  codec_policies: VoiceCodecPolicyRecord[]
  amr_octet_align: boolean
  ptime_ms: number
  sip_endpoint_exposed: boolean
  voicemail_number: string | null
}

export interface E911PolicyRecord {
  enabled: boolean
  provider: string | null
  entitlement_url: string | null
  websheet_host_policy: string | null
}

export interface UtPolicyRecord {
  enabled: boolean
  xcap_root: string | null
  document_selector: string | null
  namespace: string | null
  authentication: string
  partial_update: boolean
  call_waiting_selector: string | null
  diversion_rule_selector: string | null
  oip_selector: string | null
  oir_selector: string | null
  tls_min_version: string
  tls_max_version: string
  tls_builtin_roots: boolean
  tls_additional_ca_pem: string | null
}

export interface E911Capability {
  profile_id: string
  provider_kind: string
  provider_id: string
  operator_requires: boolean
  query_supported: boolean
  websheet_expected: boolean
}

export interface E911Status {
  profile_id: string
  provider_kind: string
  state: string
  source: string
  operator_requires: boolean
  address_saved_locally: boolean
  operator_confirmed: boolean
  emergency_unverified: boolean
  needs_user_action: boolean
  needs_reconfirm: boolean
  retry_after_epoch?: number | null
}

export interface E911Operation {
  operation_id: string
  line_id: string
  launch_url: string
  server_flow_url: string
  expires_epoch: number
  state: string
}

export interface CarrierProfileRecord {
  meta: CarrierProfileMetaRecord
  identity: ProfileIdentityPolicyRecord
  epdg: EpdgPolicyRecord
  ikev2: Ikev2PolicyRecord
  ims: ImsPolicyRecord
  sms: SmsPolicyRecord
  voice: VoicePolicyRecord
  e911: E911PolicyRecord
  ut: UtPolicyRecord
}

/** Where a resolved profile came from. */
export type ProfileOrigin = 'carrier_catalog' | 'database' | 'builtin' | 'derived'

export interface StoredCarrierProfile {
  profile_id: string
  plmn: string
  origin: ProfileOrigin
  /** `builtin`, `manual`, `aosp_apns`, `ipcc`, … */
  source: string
  updated_at: string
  record: CarrierProfileRecord
  cellular_ims_ready: boolean
  vowifi_ready: boolean
  vilte_enabled: boolean
  smsoip_enabled: boolean
  ut_xcap_enabled: boolean
}

export interface CarrierProfileSummary {
  profile_id: string
  plmn: string
  mcc: string
  brand: string
  operator_legal_name: string
  aliases: string[]
  origin: ProfileOrigin
  source: string
  updated_at: string
  cellular_ims_ready: boolean
  vowifi_ready: boolean
  vilte_enabled: boolean
  smsoip_enabled: boolean
  ut_xcap_enabled: boolean
}

export interface CellularImsProfileSelectionResponse {
  line_id: string
  selection: ImsProfileSelectionConfig
  profiles: StoredCarrierProfile[]
  runtime: CellularImsRuntimeStatus
  legacy_pinned_profile_id?: string
}

export interface ResolvedCarrierProfile {
  origin: ProfileOrigin
  /** Whether emergency configuration is expected for this carrier's country. */
  e911_expected: boolean
  record: CarrierProfileRecord
}

export type CarrierProfileImportFormat = 'aosp_apns' | 'aosp_carrier_config' | 'ipcc'

export interface CarrierProfileImportRequest {
  format: CarrierProfileImportFormat
  content: string
  mcc?: string
  mnc?: string
  dry_run?: boolean
}

export interface CarrierProfileImportResult {
  dry_run: boolean
  imported: Array<{
    profile_id: string
    plmn: string
    brand: string
    ims_apn: string | null
    vowifi_supported: boolean | null
    e911_expected: boolean
  }>
  skipped: Array<{ plmn: string; reason: string }>
}

/** Traffic one line's proxy has carried, from the SIM's point of view. */
export interface DataProxyTraffic {
  /** Bytes sent out through this SIM. */
  uplink_bytes: number
  /** Bytes received on this SIM. */
  downlink_bytes: number
  total_connections: number
  active_connections: number
}

export interface LineNetworkControlsResponse {
  line_id: string
  /** Human-readable slot name for labelling per-line state. */
  slot_label: string
  modem_path: string
  present: boolean
  data: {
    enabled: boolean
    connected: boolean
    config: LineDataProxyConfig
    password_set?: boolean
    proxy: DataProxyStatus
  }
  roaming: RoamingResponse
  airplane_mode: AirplaneModeResponse
  airplane_mode_requested: boolean
  /** null means unknown/transitional, not "flight mode disabled". */
  airplane_mode_observed?: boolean | null
  radio_state?: 'on' | 'off' | 'turning_on' | 'turning_off' | 'unknown'
  airplane_error?: string | null
  airplane_phase: string
  airplane_stage: string
}

/**
 * Transports able to carry IKEv2/NAT-T (UDP 500/4500).
 * Plain HTTP CONNECT is absent (TCP-only); MASQUE/Connect-UDP was removed because
 * no reachable deployment can target an operator ePDG at an arbitrary host:port.
 */
export type VowifiProxyMode = 'direct' | 'socks5_udp_associate' | 'udp_relay'

export interface LineVowifiConfig {
  enabled: boolean
  proxy_mode: VowifiProxyMode
  proxy_endpoint: string
  profile_selection: ImsProfileSelectionConfig
  auto_restore: AutoRestoreConfig
}

export interface ImsAccessOverride {
  /** Response metadata; editors omit it on unchanged saves. Explicit null clears via API. */
  bearer?: ImsBearerPolicy | null
  profile_id?: string | null
  apn?: string | null
  domain?: string | null
  realm?: string | null
  registrar?: string | null
  pcscf?: string[] | null
  epdg_host?: string | null
  epdg_port?: number | null
  ip_stack?: string | null
  dns?: string[] | null
  spoof_imsi: boolean
  custom_imsi?: string | null
}

export interface SimImsOverride {
  ims_common: {
    custom_imei?: string | null
    voicemail_number?: string | null
  }
  ims_cellular: ImsAccessOverride
  ims_vowifi: ImsAccessOverride
  services: {
    call_waiting?: boolean | null
    caller_id_restriction?: boolean | null
  }
  emergency: {
    e911_address?: string | null
  }
}

export interface ImsOverrideResponse {
  binding: {
    kind: string
    iccid_last4?: string | null
  }
  override_: SimImsOverride
}

export interface VowifiLineConfigResponse {
  line_id: string
  modem: ModemBinding
  config: LineVowifiConfig
  runtime_phase: string
  runtime_stage: string
  runtime_registered: boolean
  runtime_restore_in_progress: boolean
  runtime_error?: string | null
  matched_profile_id?: string | null
  matched_profile_source?: ImsProfileSource | null
  matched_profile_fallback_reason?: string | null
  diagnostics?: ImsRegistrationDiagnostics
}

export interface AccessNetworkRuntimeStatus {
  available: boolean
  stale: boolean
  technology?: string | null
  serving_plmn?: string | null
  age_seconds?: number | null
  last_error?: string | null
}

/** Read-only modem observations, never host IMS readiness or service routing input. */
export interface NativeImsObservationSample {
  schema: 'ec20_ce_fag_v0803'
  /** Reported flags only; not proof of a successful persistent NV read. */
  registration_reporting: boolean
  service_reporting: boolean
  registration: 'unknown_or_unreported' | 'registering' | 'registered' | 'limited' | 'unknown'
  sms: NativeImsServiceObservation
  voice: NativeImsServiceObservation
  /** Supplementary services, not video. */
  ut: NativeImsServiceObservation
}

export type NativeImsServiceObservation = 'unknown_or_unreported' | 'limited' | 'available' | 'unknown'

export interface NativeImsObservationStatus {
  line_id: string
  /** Topology/installed adapter only, not firmware qualification. */
  adapter_available: boolean
  state: 'not_probed' | 'probing' | 'observed' | 'stale' | 'unavailable'
  sample?: NativeImsObservationSample | null
  observed_at: string | null
  age_seconds: number | null
  stale: boolean
  last_error: string | null
  sample_kind: 'sequential_not_atomic'
  purpose: 'modem_observation_not_host_ims_readiness'
}

export interface LineRuntimeStatus {
  modem: ModemBinding
  cellular_ims: CellularImsRuntimeStatus
  ims_access_network: AccessNetworkRuntimeStatus
  trunk: TrunkRuntimeStatus
  supplementary: SupplementarySnapshot
}

export interface SupplementarySnapshot {
  line_id: string
  call_waiting: 'enabled' | 'disabled' | 'unknown'
  call_waiting_capability: CapabilityReadiness
  forwarding_capability: CapabilityReadiness
  identity_capability: CapabilityReadiness
  mwi_capability: CapabilityReadiness
  message_waiting?: MessageWaitingSummary | null
}

export interface CapabilityReadiness {
  supported: boolean
  ready: boolean
  reason?: string | null
}

export interface MessageWaitingSummary {
  source: 'operator_ims' | 'asterisk_local'
  messages_waiting: boolean
  message_account?: string | null
  voice?: MessageCount | null
}

export interface MessageCount {
  new: number
  old: number
  urgent_new: number
  urgent_old: number
}

export interface CellularImsLineControlResponse {
  bearer_capabilities?: ImsBearerCapabilities
  /** Cached display projection; never an operational line admission. */
  read_only?: boolean
  blocked_reason?: string
  modem: ModemBinding
  profile: LineProfileConfig
  runtime: CellularImsRuntimeStatus
}

export interface UssdResponse {
  line_id: string
  text: string
  raw: string
  status: string
  session_id?: string | null
  continueable: boolean
}

export interface SmsListRequest {
  limit?: number
  offset?: number
  direction?: 'incoming' | 'outgoing'
  channel_id?: string
}

export interface SmsConversationRequest {
  phone_number: string
  limit?: number
  channel_id?: string
}

export interface SmsChannelResponse {
  id: string
  kind: 'modem_line' | 'standalone_sim_slot' | 'unassigned'
  label: string
  available: boolean
  uim_slot: number
  line_id?: string | null
  slot_id?: string | null
  iccid?: string | null
  operator_id?: string | null
}

export interface SmsStats {
  total: number
  incoming: number
  outgoing: number
  pushed?: number
  push_attempted?: number
}

export interface CallInfo {
  path: string
  line_id: string
  phone_number: string
  state: string
  direction: string
  start_time?: string
}

export interface CallListResponse {
  calls: CallInfo[]
}

export interface CallRecord {
  id: number
  line_id?: string
  direction: string
  phone_number: string
  duration: number
  start_time: string
  end_time?: string
  answered: boolean
  sip_status?: number
  failure_code?: string
  failure_category?: string
  q850_cause?: number
  failure_retryable?: boolean
  retry_after_seconds?: number
  carrier_reason?: string
}

export interface CallStats {
  total: number
  incoming: number
  outgoing: number
  missed: number
  total_duration: number
}

export interface CallHistoryResponse {
  line_id: string
  records: CallRecord[]
  stats: CallStats
}

export interface CallSettingsResponse {
  calling_line_presentation: string
  calling_name_presentation: string
  connected_line_presentation: string
  connected_line_restriction: string
  called_line_presentation: string
  calling_line_restriction: string
  hide_caller_id: string
  voice_call_waiting: string
}

export type AccessPathKind = 'vowifi' | 'cellular_ims' | 'cs'

export type ImsAccessFamily = 'three_gpp' | 'non_three_gpp'

export type ImsAccessPathStage =
  | 'disabled'
  | 'down'
  | 'transport_up'
  | 'signaling_ready'
  | 'registered'
  | 'degraded'

export interface ImsAccessPath {
  kind: AccessPathKind
  family: ImsAccessFamily
  configured: boolean
  stage: ImsAccessPathStage
  registered: boolean
  pcscf?: string | null
  degraded_reason?: string | null
}

export interface ThreeGppAccess extends ImsAccessPath {
  diagnostics?: ImsRegistrationDiagnostics
  radio_available: boolean
  bearer_up: boolean
  registration_mode?: string | null
}

export interface NonThreeGppAccess extends ImsAccessPath {
  diagnostics?: ImsRegistrationDiagnostics
  epdg_host?: string | null
  epdg_ready: boolean
  ike_ready: boolean
  child_sa_ready: boolean
  esp_ready: boolean
  tunnel_up: boolean
}

export interface ImsRegistrationState {
  registered_over: AccessPathKind[]
}

export type VoiceRouteRejection =
  | 'policy_disabled'
  | 'feature_disabled'
  | 'not_registered'
  | 'media_gateway_unavailable'

export interface RejectedVoiceLeg {
  kind: AccessPathKind
  reason: VoiceRouteRejection
}

export interface VoiceAccessSelection {
  active?: AccessPathKind | null
  candidates: AccessPathKind[]
  rejected: RejectedVoiceLeg[]
  gateway_mode: boolean
}

export type ImsAccessPreference = 'concurrent' | 'wlan_preferred' | 'cellular_preferred'

export interface ImsAccessPreferencePayload {
  preference: ImsAccessPreference
}

export interface ImsAccessDecision {
  cellular_registers: boolean
  wlan_registers: boolean
  code: string
}

export interface ImsRegistrationPolicyStatus {
  requested: ImsAccessPreference
  effective: 'none' | 'single_registration' | 'concurrent'
  concurrent_support: 'client_incomplete' | 'not_negotiated' | 'not_supported' | 'negotiated'
  multiple_registration_blocked?: boolean
  desired: ImsAccessDecision
  applied: ImsAccessDecision
  switch_deferred_for_call: boolean
  cellular_last_response?: { require_outbound: boolean; flow_timer_seconds?: number | null } | null
  wlan_last_response?: { require_outbound: boolean; flow_timer_seconds?: number | null } | null
  cellular_flow?: ImsRegistrationFlowStatus | null
  wlan_flow?: ImsRegistrationFlowStatus | null
}

export interface ImsRegistrationFlowStatus {
  binding_live: boolean
  outbound_offered: boolean
  outbound_negotiated: boolean
  transport_validated: boolean
  expires_in_seconds: number
}

export interface ImsSubsystemState {
  line_id: string
  registration: ImsRegistrationState
  registration_policy?: ImsRegistrationPolicyStatus | null
  three_gpp: ThreeGppAccess
  non_three_gpp: NonThreeGppAccess
  voice: VoiceAccessSelection
}

export interface PathLayerConfig {
  kind: AccessPathKind
  enabled: boolean
}

export interface SmsPathPolicy {
  priority: PathLayerConfig[]
  force_vowifi_send: boolean
  dedupe_enabled: boolean
  cs_fallback_receiver: boolean
  mid_flight_disable: 'auto_switch' | 'fail'
  dedup_retention_days: number
  message_retention_limit: number
}

export type VoiceAccessPathKind = 'vowifi' | 'cellular_ims'

export interface VoicePathLayerConfig {
  kind: VoiceAccessPathKind
  enabled: boolean
}

export interface VoicePathPolicy {
  priority: VoicePathLayerConfig[]
  gateway_mode: boolean
}

export interface MediaIngressCapabilities {
  adapter: string
  signaling_ready: boolean
  audio_capture_ready: boolean
  browser_webrtc_ready: boolean
  reason: string
}

export interface WebCallCapabilitiesResponse {
  available: boolean
  control_plane_ready: boolean
  ingress: MediaIngressCapabilities
  recommended_adapter: string
  required_media_security: string[]
  note: string
}

export interface VilteConfig {
  cellular_ims_enabled: boolean
  vowifi_enabled: boolean
  codec: string
  video_payload_type: number
  h264_fmtp: string
}

export interface VilteStatusResponse {
  line_id: string
  enabled: boolean
  feature_enabled: boolean
  registered: boolean
  gateway_mode: boolean
  local_video_capable: boolean
  config: VilteConfig
}

export interface CellularImsVoiceStatusResponse {
  line_id: string
  enabled: boolean
  ims_connection_enabled: boolean
  voice_enabled: boolean
  registered: boolean
  gateway_mode: boolean
  local_audio_capable: boolean
}

export interface SignalStrengthResponse {
  strength: number
}

export interface CellLocationInfo {
  mcc: string
  mnc: string
  lac: number
  cid: number
  signal_strength: number
  radio_type: string
  arfcn?: number
  pci?: number
  rsrq?: number
  sinr?: number
}

export interface CellLocationResponse {
  available: boolean
  cell_info?: CellLocationInfo
  neighbor_cells: CellLocationInfo[]
  cells?: CellLocationInfo[]
}

export interface OperatorInfo {
  path: string
  name: string
  status: string
  mcc: string
  mnc: string
  technologies: string[]
}

export interface OperatorListResponse {
  operators: OperatorInfo[]
}

export interface ManualRegisterRequest {
  mccmnc: string
}

export interface PingResult {
  success: boolean
  latency_ms?: number
  target: string
  error?: string
}

export interface ConnectivityCheckResponse {
  ipv4: PingResult
  ipv6: PingResult
}

export interface WebhookConfig {
  enabled: boolean
  url: string
  forward_sms: boolean
  forward_calls: boolean
  forward_ddns: boolean
  forward_updates: boolean
  headers: Record<string, string>
  secret: string
  sms_template: string
  call_template: string
  ddns_template: string
  update_template: string
}

export type NotificationChannelKey =
  | 'webhook'
  | 'bark'
  | 'pushplus'
  | 'wecom_app'
  | 'wecom_robot'
  | 'dingtalk_robot'
  | 'dingtalk_app'
  | 'feishu_robot'
  | 'telegram'

export type NotificationEventType = 'sms' | 'call' | 'ddns' | 'version_update' | 'system_event' | 'device_status' | 'automation'
export type NotificationLogStatus = 'success' | 'failed' | 'no_available_channel' | 'quiet_hours' | 'unmatched'
export type MatcherOperator = 'always' | 'contains' | 'not_contains' | 'equals' | 'regex'

export interface MessageChannelConfig {
  enabled: boolean
  forward_sms: boolean
  forward_calls: boolean
  forward_ddns: boolean
  forward_updates: boolean
  sms_template: string
  call_template: string
  ddns_template: string
  update_template: string
}

export interface BarkConfig extends MessageChannelConfig {
  server_url: string
  device_key: string
  title_template: string
  group: string
  sound: string
  level: string
  icon: string
  click_url: string
  copy: string
  auto_copy: boolean
  save_history: boolean
}

export interface PushPlusConfig extends MessageChannelConfig {
  token: string
  title_template: string
  topic: string
  template: string
  channel: string
  option: string
  callback_url: string
}

export interface WecomAppConfig extends MessageChannelConfig {
  corp_id: string
  agent_id: string
  secret: string
  to_user: string
  to_party: string
  to_tag: string
  safe: boolean
}

export interface WecomRobotConfig extends MessageChannelConfig {
  webhook_url: string
  key: string
}

export interface DingtalkRobotConfig extends MessageChannelConfig {
  webhook_url: string
  access_token: string
  secret: string
  at_mobiles: string
  at_all: boolean
}

export interface DingtalkAppConfig extends MessageChannelConfig {
  app_key: string
  app_secret: string
  robot_code: string
  open_conversation_id: string
  msg_key: string
}

export interface FeishuRobotConfig extends MessageChannelConfig {
  webhook_url: string
  token: string
  secret: string
}

export interface TelegramConfig extends MessageChannelConfig {
  bot_token: string
  chat_id: string
  /** Bot API 基址；留空使用官方 https://api.telegram.org，可填反代地址 */
  api_base: string
  parse_mode: string
  disable_web_page_preview: boolean
}

export interface NotificationConfig {
  version: number
  channels: NotificationChannelInstance[]
  rules: NotificationRule[]
  log_cleanup: NotificationLogCleanupConfig
}

export interface NotificationRateLimitConfig {
  enabled: boolean
  max_messages: number
  window_seconds: number
}

export interface NotificationLogCleanupConfig {
  retention_days_enabled: boolean
  retention_days: number
  max_entries_enabled: boolean
  max_entries: number
}

export interface NotificationChannelInstance {
  id: string
  type: NotificationChannelKey
  name: string
  enabled: boolean
  rate_limit: NotificationRateLimitConfig
  config: Record<string, unknown>
}

export interface RuleMatcher {
  field: string
  operator: MatcherOperator
  value: string
}

export interface QuietHoursSchedule {
  enabled: boolean
  weekdays: number[]
  start: string
  end: string
}

export interface DeviceStatusSchedule {
  mode: 'fixed' | 'interval'
  interval_minutes: number
  weekdays: number[]
  times: string[]
}

export interface NotificationRule {
  id: string
  type: NotificationEventType
  name: string
  enabled: boolean
  matcher: RuleMatcher
  channel_ids: string[]
  sim_channel_ids: string[]
  event_codes: string[]
  template: string
  quiet_hours: QuietHoursSchedule[]
  ddns_failure_threshold: number
  device_status_items: string[]
  device_status_schedule: DeviceStatusSchedule
  device_status_sms_period: 'today' | 'last_24h' | 'last_7d' | 'all'
}

export interface NotificationLogEntry {
  id: number
  line_id?: string | null
  event_type: NotificationEventType
  status: NotificationLogStatus
  summary: string
  rule_id: string
  rule_name: string
  channel_id: string
  channel_name: string
  message: string
  created_at: string
}

export interface NotificationLogsResponse {
  logs: NotificationLogEntry[]
  total: number
}

export type NotificationQueueItemStatus = 'pending' | 'scheduled' | 'retrying' | 'sending' | 'failed'

export interface NotificationQueueEntry {
  id: number
  line_id?: string | null
  status: NotificationQueueItemStatus
  event_type: NotificationEventType
  event_label: string
  summary: string
  reason: string
  channel_id: string
  channel_name: string
  channel_type: NotificationChannelKey
  rule_id: string
  rule_name: string
  title: string
  body: string
  next_attempt_at: string
  attempt_count: number
  max_attempts: number
  created_at: string
  updated_at: string
}

export interface NotificationQueueResponse {
  items: NotificationQueueEntry[]
  total: number
}

export const DEFAULT_SMS_TEMPLATE = `{
  "msg_type": "text",
  "content": {
    "text": "📱 短信通知\\n号码: {{phone_number}}\\n内容: {{content}}\\n时间: {{timestamp}}\\n路径: {{transport}}\\n来源: {{own_number}}"
  }
}`

export const DEFAULT_CALL_TEMPLATE = `{
  "msg_type": "text",
  "content": {
    "text": "📞 来电通知\\n号码: {{phone_number}}\\n类型: {{direction}}\\n时间: {{start_time}}\\n时长: {{duration}}秒\\n已接听: {{answered}}"
  }
}`

export const DEFAULT_DDNS_TEMPLATE = `{
  "msg_type": "text",
  "content": {
    "text": "SimAdmin DDNS 通知\\n域名: {{domains}}\\nIP类型: {{ip_type}}\\n新IP: {{new_ip}}\\n旧IP: {{old_ip}}\\n服务商: {{provider}}\\n记录类型: {{record_type}}\\n状态: {{status}}\\n消息: {{message}}\\n更新时间: {{timestamp}}"
  }
}`

export const DEFAULT_UPDATE_TEMPLATE = `{
  "msg_type": "text",
  "content": {
    "text": "🚀 SimAdmin 发现新版本\\n固件包: {{asset_name}}\\n版本号: {{version}}\\nCommit: {{commit}}\\n时间: {{time}}\\n来源: {{own_number}}\\n\\n请前往 OTA 更新页面的在线更新模块检查更新，可一键下载并升级。"
  }
}`

export const DEFAULT_PLAIN_SMS_TEMPLATE = `📱 短信通知
号码: {{phone_number}}
内容: {{content}}
时间: {{timestamp}}
路径: {{transport}}
来源: {{own_number}}`

export const DEFAULT_PLAIN_CALL_TEMPLATE = `📞 来电通知
号码: {{phone_number}}
类型: {{direction}}
时间: {{start_time}}
时长: {{duration}}秒
已接听: {{answered}}`

export const DEFAULT_PLAIN_DDNS_TEMPLATE = `SimAdmin DDNS 通知
域名: {{domains}}
IP类型: {{ip_type}}
新IP: {{new_ip}}
旧IP: {{old_ip}}
服务商: {{provider}}
记录类型: {{record_type}}
状态: {{status}}
消息: {{message}}
更新时间: {{timestamp}}`

export const DEFAULT_PLAIN_UPDATE_TEMPLATE = `🚀 SimAdmin 发现新版本
固件包: {{asset_name}}
版本号: {{version}}
Commit: {{commit}}
时间: {{time}}
来源: {{own_number}}

请前往 OTA 更新页面的在线更新模块检查更新，可一键下载并升级。`

export interface WebhookTestResponse {
  success: boolean
  message: string
}

export interface OtaMeta {
  version: string
  commit: string
  build_time: string
  binary_md5: string
  frontend_md5: string
  arch: string
  min_version?: string
}

export interface OtaValidation {
  valid: boolean
  is_newer: boolean
  binary_md5_match: boolean
  frontend_md5_match: boolean
  arch_match: boolean
  error?: string
}

export interface OtaStatusResponse {
  current_version: string
  current_commit: string
  arch: string
  pending_update: boolean
  pending_meta?: OtaMeta
}

export interface OtaUploadResponse {
  meta: OtaMeta
  validation: OtaValidation
}

export interface OtaOnlinePrepareRequest {
  proxy_prefix?: string
}

export interface GithubDownloadProxyConfig {
  enabled: boolean
  proxy_prefix: string
}

/** Lowest severity written to the on-disk diagnostic log. */
export type DiagnosticLogSeverity = 'debug' | 'info' | 'warn' | 'error'

export interface DiagnosticLogConfig {
  enabled: boolean
  retention_days: number
  max_total_mb: number
  min_severity: DiagnosticLogSeverity
  redact_sensitive: boolean
  directory: string | null
}

export interface DiagnosticLogStatus {
  directory: string
  file_count: number
  total_bytes: number
  earliest_date: string | null
  latest_date: string | null
  /** Records discarded because the writer fell behind; non-zero means gaps. */
  dropped_records: number
}

export interface DiagnosticLogSettingsResponse {
  config: DiagnosticLogConfig
  status: DiagnosticLogStatus
}

export interface OtaReleaseAsset {
  name: string
  size: number
  browser_download_url: string
}

export interface OtaLatestReleaseResponse {
  tag_name: string
  name?: string
  published_at: string
  target_commitish?: string
  body?: string
  html_url?: string
  assets?: OtaReleaseAsset[]
}

export interface VowifiCarrierProfile {
  profile_id: string
  mcc: string
  mnc: string
  mnc_len: number
  plmn: string
  country_iso2: string
  brand: string
  operator_legal_name: string
  aliases: string[]
  source_refs: string[]
  last_verified: string
  supported: boolean
  support_stage: string
}

export interface VowifiProfilesResponse {
  profiles: VowifiCarrierProfile[]
  count: number
}

export interface ExternalVowifiProfile {
  profile_id: string
  mcc: string
  mnc: string
  epdg_host: string
  epdg_port: number
  ip_stack: string
  apn?: string | null
  dns_server?: string | null
}

export interface VowifiMaskedSimIdentity {
  present: boolean
  iccid: string
  imsi: string
  operator_id: string
}

export interface VowifiProfileMatchResponse {
  matched: boolean
  matched_prefix?: string
  profile_source?: 'database' | 'derived' | null
  profile_fallback_reason?: string | null
  profile?: VowifiCarrierProfile
  sim_auth?: VowifiAkaAdapterPlan | null
  epdg?: VowifiEpdgPlan | null
  ike?: VowifiIkePlan | null
  dataplane?: VowifiDataplanePlan | null
  ims?: VowifiImsPlan | null
  sim: VowifiMaskedSimIdentity
}

export interface VowifiEpdgPlan {
  host: string
  port: number
  ip_stack: string
  apn?: string | null
  dns_server?: string | null
  route_kind: string
  route_policy_id: string
  route_note: string
  source?: string
  proxy_endpoint_configured?: boolean
}

export interface VowifiIkeProposalPlan {
  proposal: string
  encryption: string
  integrity: string
  prf: string
  dh_group: string
}

export interface VowifiEspProposalPlan {
  proposal: string
  encryption: string
  integrity: string
  mode: string
}

export interface VowifiChildSaPlan {
  mode: string
  anti_replay_window: number
  mtu_strategy: string
  esp_proposals: VowifiEspProposalPlan[]
}

export interface VowifiIkePlan {
  exchange_phases: string[]
  aka_challenge_mode: string
  nat_keepalive_seconds: number
  dpd_interval_seconds: number
  reauth_interval_seconds?: number | null
  retransmit_policy: string
  mobike_policy: string
  ike_proposals: VowifiIkeProposalPlan[]
  child_sa: VowifiChildSaPlan
  sensitive_values_policy: string
}

export interface VowifiSecAgreeMechanismPlan {
  mechanism: string
  integrity: string
  encryption: string
  protocol: string
  mode: string
}

export interface VowifiImsPlan {
  domain: string
  realm: string
  registrar?: string | null
  pcscf?: string | null
  transport: string
  local_port: number
  user_agent_family: string
  identity_source: string
  supported_header: string
  include_pani_authenticated: boolean
  strict_security_server_offer: boolean
  enable_initial_reject_fallback: boolean
  security_client_mechanisms: VowifiSecAgreeMechanismPlan[]
  sms_receiver_transport: string
  sensitive_values_policy: string
}

export interface VowifiDataplaneEspProposalPlan {
  proposal: string
  encryption: string
  integrity: string
  encapsulation: string
}

export interface VowifiTrafficSelectorPlan {
  local_selector: string
  remote_selector: string
  address_assignment: string
}

export interface VowifiSmoltcpGatewayPlan {
  stack: string
  gateway_mode: string
  ip_stack: string
  tcp_enabled: boolean
  udp_enabled: boolean
  icmp_enabled: boolean
  socket_policy: string
}

export interface VowifiDataplanePlan {
  outer_encapsulation: string
  nat_t_port: number
  nat_keepalive_seconds: number
  anti_replay_window: number
  mtu_strategy: string
  mtu: VowifiMtuPlan
  traffic_selectors: VowifiTrafficSelectorPlan
  smoltcp: VowifiSmoltcpGatewayPlan
  esp_proposals: VowifiDataplaneEspProposalPlan[]
  plaintext_capture_policy: string
  sensitive_values_policy: string
}

export interface VowifiAntiReplayWindowSnapshot {
  window_size: number
  highest_sequence: number
  tracked_slots: number
  sensitive_values_policy: string
}

export interface VowifiMtuPlan {
  outer_mtu: number
  estimated_overhead_bytes: number
  inner_mtu: number
  ipv4_header_bytes: number
  udp_header_bytes: number
  esp_header_bytes: number
  iv_bytes: number
  trailer_budget_bytes: number
  integrity_check_bytes: number
  sensitive_values_policy: string
}

export interface VowifiEspPacketMetadata {
  sa_identifier_present: boolean
  sequence_number: number
  protected_bytes: number
  outer_frame_bytes: number
  header_bytes: number
  sensitive_values_policy: string
}

export interface VowifiNattPacketSummary {
  kind: string
  udp_port: number
  wire_bytes: number
  esp?: VowifiEspPacketMetadata | null
  sensitive_values_policy: string
}

export interface VowifiMtuDecision {
  decision: string
  accepted: boolean
  inner_packet_bytes: number
  estimated_outer_frame_bytes: number
  outer_mtu: number
  sensitive_values_policy: string
}

export interface VowifiInnerPacketMetadata {
  packet_id: number
  direction: string
  ip_version: string
  packet_bytes: number
  accepted: boolean
  drop_reason?: string | null
  sensitive_values_policy: string
}

export interface VowifiInnerGatewayPublicState {
  adapter: string
  ip_stack: string
  queue_capacity: number
  queued_packets: number
  packets_to_esp: number
  packets_from_esp: number
  last_packet?: VowifiInnerPacketMetadata | null
  sensitive_values_policy: string
}

export interface VowifiSaPairPublicState {
  inbound_sa_identifier_present: boolean
  outbound_sa_identifier_present: boolean
  outbound_sequence_allocated: number
  packets_in: number
  packets_out: number
  bytes_in: number
  bytes_out: number
  sensitive_values_policy: string
}

export interface VowifiEspFrameDecision {
  direction: string
  decision: string
  accepted: boolean
  sequence_number?: number | null
  outer_frame_bytes: number
  natt?: VowifiNattPacketSummary | null
  mtu?: VowifiMtuDecision | null
  sensitive_values_policy: string
}

export interface VowifiChildSaPublicState {
  profile_id: string
  plmn: string
  phase: string
  selected_esp_proposal?: string | null
  inbound_sa_identifier_present: boolean
  outbound_sa_identifier_present: boolean
  sa_pair: VowifiSaPairPublicState
  replay_window: VowifiAntiReplayWindowSnapshot
  mtu: VowifiMtuPlan
  mtu_drops: number
  smoltcp: VowifiSmoltcpGatewayPlan
  inner_gateway: VowifiInnerGatewayPublicState
  packets_in: number
  packets_out: number
  bytes_in: number
  bytes_out: number
  last_frame_decision?: VowifiEspFrameDecision | null
  last_error?: string | null
  sensitive_values_policy: string
}

export interface VowifiLogicalChannelPlan {
  application_priority: string[]
  channel_scope: string
  open_policy: string
  close_policy: string
  profile_switch_cleanup: string
}

export interface VowifiAkaChallengePlan {
  method: string
  challenge_source: string
  resync_supported: boolean
  failure_mapping: string
  secret_values_policy: string
}

export interface VowifiAkaAdapterPlan {
  identity_source: string
  sim_access: string
  qmi_proxy_policy: string
  logical_channel: VowifiLogicalChannelPlan
  challenge: VowifiAkaChallengePlan
  timeout_ms: number
}

export interface VowifiIkeKeySchedulePlan {
  prf: string
  encryption: string
  integrity: string
  prf_output_bytes: number
  encryption_key_bytes: number
  integrity_key_bytes: number
  total_secret_bytes: number
  exported_secret_values: boolean
  sensitive_values_policy: string
}

export interface VowifiIkeEncryptedPayloadPlan {
  mode: string
  outer_payload: string
  cipher: string
  integrity: string
  iv_bytes: number
  block_bytes: number
  icv_bytes: number
  encrypted_payload_bytes: number
  inner_payload_count: number
  exported_plaintext: boolean
  sensitive_values_policy: string
}

export interface VowifiIkeRetransmitState {
  message_id: number
  attempts: number
  elapsed_ms: number
  next_timeout_ms: number
  decision: string
}

export interface VowifiIkeControlEvent {
  kind: string
  message_id: number
  protocol_id: number
  spi_size: number
  spi_present: boolean
  notify_type?: number | null
  notify_name?: string | null
  delete_spi_count?: number | null
  action: string
  sensitive_values_policy: string
}

export interface VowifiEapAkaAttributeSummary {
  attribute_type: number
  role: string
  units: number
  value_bytes: number
  value_redacted: boolean
}

export interface VowifiEapAkaPacketSummary {
  code: string
  identifier: number
  method: string
  subtype: string
  attribute_count: number
  attributes: VowifiEapAkaAttributeSummary[]
  raw_len: number
  secret_values_policy: string
}

export interface VowifiIkeTranscriptEvent {
  message_id: number
  exchange: string
  direction: string
  payloads: string[]
  note: string
}

export interface VowifiIkePublicSnapshot {
  profile_id: string
  plmn: string
  phase: string
  initiator_spi_present: boolean
  responder_spi_present: boolean
  next_message_id: number
  selected_proposal?: string | null
  key_schedule?: VowifiIkeKeySchedulePlan | null
  encrypted_payload?: VowifiIkeEncryptedPayloadPlan | null
  retransmit: VowifiIkeRetransmitState
  last_control_event?: VowifiIkeControlEvent | null
  eap?: VowifiEapAkaPacketSummary | null
  transcript: VowifiIkeTranscriptEvent[]
  last_error?: string | null

  sensitive_values_policy: string
}

export interface VowifiSipMessageSummary {
  direction: string
  message_kind: string
  method?: string | null
  status_code?: number | null
  transport: string
  target_domain: string
  authorization_present: boolean
  security_client_present: boolean
  security_server_present: boolean
  security_verify_present: boolean
  digest_challenge_present: boolean
  body_bytes: number
  sensitive_values_policy: string
}

export interface VowifiDigestChallengeSummary {
  header_kind: string
  algorithm: string
  realm_matches_profile: boolean
  challenge_token_present: boolean
  qop_present: boolean
  opaque_present: boolean
  stale: boolean
  values_redacted: boolean
  sensitive_values_policy: string
}

export interface VowifiAkaDigestPublicState {
  algorithm: string
  provider: string
  challenge_accepted: boolean
  auth_proof_present: boolean
  auth_proof_bytes: number
  sec_agree_key_source_ready: boolean
  exported_secret_values: boolean
  sensitive_values_policy: string
}

export interface VowifiSecAgreePublicState {
  security_mode: string
  client_offer_count: number
  server_offer_count: number
  selected_security_mechanism?: string | null
  server_offer_selected: boolean
  security_verify_ready: boolean
  protected_transport_ready: boolean
  local_sa_identifier_present: boolean
  remote_sa_identifier_present: boolean
  policy_installed: boolean
  exported_secret_values: boolean
  sensitive_values_policy: string
}

export interface VowifiImsRegisterPublicState {
  profile_id: string
  plmn: string
  phase: string
  transport: string
  target_domain: string
  last_sip_status?: number | null
  register_200_received: boolean
  registered_expires_seconds?: number | null
  security_mode: string
  selected_security_mechanism?: string | null
  challenge?: VowifiDigestChallengeSummary | null
  aka_digest?: VowifiAkaDigestPublicState | null
  sec_agree?: VowifiSecAgreePublicState | null
  service_route_present: boolean
  associated_uri_count: number
  sms_ready: boolean
  transcript: VowifiSipMessageSummary[]
  last_error?: string | null
  sensitive_values_policy: string
}

export interface VowifiSmsPartState {
  reference: number
  sequence: number
  total: number
  received: boolean
}

export interface VowifiSmsRpduSummary {
  direction: string
  rpdu_kind: string
  user_data_bytes: number
  segment_reference_present: boolean
  segment_reference?: number | null
  segment_sequence?: number | null
  segment_total?: number | null
  values_redacted: boolean
  sensitive_values_policy: string
}

export interface VowifiSmsSipMessageSummary {
  direction: string
  method: string
  transport: string
  sip_state: string
  sip_status?: number | null
  content_type: string
  body_bytes: number
  sensitive_values_policy: string
}

export interface VowifiSmsAckPlan {
  ack_kind: string
  transport: string
  sip_response_code: number
  rp_ack_present: boolean
  failure_cause?: string | null
  sensitive_values_policy: string
}

export interface VowifiSmsReassemblyState {
  key_scope: string
  reference: number
  expected_parts: number
  received_parts: number
  complete: boolean
  duplicate_parts: number
  last_sequence?: number | null
  sensitive_values_policy: string
}

export interface VowifiSmsDeliveryPublicRecord {
  trace_id: string
  message_id: string
  direction: string
  state: string
  api_status: string
  sip_state: string
  rpdu_ack: string
  delivery_reported: boolean
  failure_cause?: string | null
  retry_count: number
  parts: VowifiSmsPartState[]
  parts_complete: boolean
  db_fact_source: string
  sensitive_values_policy: string
}

export interface VowifiSmsRuntimePublicState {
  profile_id: string
  plmn: string
  sms_ready: boolean
  receiver_transport: string
  subscribe_reg_ready: boolean
  pending_delivery_count: number
  mo: VowifiSmsDeliveryPublicRecord
  mt: VowifiSmsDeliveryPublicRecord
  last_sip_message?: VowifiSmsSipMessageSummary | null
  last_rpdu?: VowifiSmsRpduSummary | null
  last_ack?: VowifiSmsAckPlan | null
  reassembly?: VowifiSmsReassemblyState | null
  state_consistency_policy: string
  sensitive_values_policy: string
}

export interface VowifiRestoreRuntimeSnapshotSummary {
  previous_runtime_active: boolean
  previous_tunnel_present: boolean
  previous_ims_registered: boolean
  previous_sms_ready: boolean
  previous_sms_mode: string
  profile_generation_captured: boolean
  sensitive_values_policy: string
}

export interface VowifiRestoreCleanupSummary {
  runtime_teardown_done: boolean
  qmi_sms_restored: boolean
  apdu_sessions_cleared: boolean
  stale_runtime_reuse_allowed: boolean
  sensitive_values_policy: string
}

export interface VowifiRestoreGateSummary {
  identity_ready: boolean
  identity_changed: boolean
  sim_auth_ready: boolean
  home_plmn_source: string
  card_reset_settling_ms: number
  sensitive_values_policy: string
}

export interface VowifiRestoreRuntimeAttemptSummary {
  attempts: number
  first_failure_retryable: boolean
  first_failure_reason?: string | null
  final_register_verified: boolean
  final_sms_ready: boolean
  rebuild_strategy: string
  sensitive_values_policy: string
}

export interface VowifiRestoreWorkflowEvent {
  phase: string
  phase_ms: number
  identity_ready: boolean
  sim_auth_ready: boolean
  retry_count: number
  sms_mode: string
  cleanup_done: boolean
  register_verified: boolean
  sms_ready: boolean
  degraded_reason?: string | null
  sensitive_values_policy: string
}

export interface VowifiEsimRestorePublicState {
  switch_token: string
  switch_phase: string
  phase_ms: number
  identity_ready: boolean
  sim_auth_ready: boolean
  degraded_reason?: string | null
  retry_count: number
  snapshot: VowifiRestoreRuntimeSnapshotSummary
  cleanup: VowifiRestoreCleanupSummary
  gate: VowifiRestoreGateSummary
  runtime_restore: VowifiRestoreRuntimeAttemptSummary
  events: VowifiRestoreWorkflowEvent[]
  sensitive_values_policy: string
}
export interface VowifiReadiness {
  identity_ready: boolean
  sim_auth_ready: boolean
  profile_matched: boolean
  epdg_ready: boolean
  ike_ready: boolean
  child_sa_ready: boolean
  esp_ready: boolean
  ims_registered: boolean
  sms_ready: boolean
}

export interface VowifiRuntimeFlowStep {
  id: string
  component: string
  stage: string
  state: string
  readiness_key: string
  blocking_reason?: string | null
}

export interface VowifiRuntimeFlowStatus {
  stage: string
  controlplane_mode: string
  dataplane_mode: string
  steps: VowifiRuntimeFlowStep[]
}

export interface VowifiExecutorCapability {
  stage: string
  component: string
  enabled: boolean
  mode: string
  reason: string
}

export interface VowifiLiveExecutorGateReport {
  live_network_authorized: boolean
  device_state_changes_authorized: boolean
  adb_path_configured: boolean
  device_admin_url_configured: boolean
  implementation_ready: boolean
  effective_live_network_allowed: boolean
  effective_device_state_changes_allowed: boolean
  blockers: string[]
  sensitive_values_policy: string
}

export interface VowifiRuntimeExecutorReport {
  executor_id: string
  mode: string
  live_network_allowed: boolean
  dataplane_dry_run?: VowifiChildSaPublicState | null
  ike_dry_run?: VowifiIkePublicSnapshot | null
  ims_register_dry_run?: VowifiImsRegisterPublicState | null
  sms_dry_run?: VowifiSmsRuntimePublicState | null
  esim_restore_dry_run?: VowifiEsimRestorePublicState | null
  device_state_changes_allowed: boolean
  live_gate: VowifiLiveExecutorGateReport
  capabilities: VowifiExecutorCapability[]
}

export interface VowifiStatusResponse {
  diagnostics?: ImsRegistrationDiagnostics
  phase: string
  dataplane_mode: string
  controlplane_mode: string
  readiness: VowifiReadiness
  flow: VowifiRuntimeFlowStatus
  executor: VowifiRuntimeExecutorReport
  profile: VowifiProfileMatchResponse
  degraded_reason?: string | null
  switch_phase?: string | null
  switch_token?: string | null
  phase_ms?: number | null
  switch_identity_ready: boolean
  switch_sim_auth_ready: boolean
  switch_retry_count: number
}
export interface VowifiRuntimeSnapshotEntry {
  line_id?: string | null
  phase: string
  profile_id?: string | null
  plmn?: string | null
  identity_ready: boolean
  sim_auth_ready: boolean
  profile_matched: boolean
  epdg_ready: boolean
  ike_ready: boolean
  child_sa_ready: boolean
  esp_ready: boolean
  ims_registered: boolean
  sms_ready: boolean
  degraded_reason?: string | null
  updated_at: string
}

export interface VowifiRuntimeEventEntry {
  id: number
  line_id?: string | null
  trace_id?: string | null
  level: string
  phase: string
  profile_id?: string | null
  event_type: string
  detail_json: string
  created_at: string
}

export interface VowifiRuntimeEventsResponse {
  events: VowifiRuntimeEventEntry[]
  total: number
}

export interface AppEventEntry {
  id: number
  device_id: string
  event_type: string
  line_id?: string | null
  transport?: string | null
  payload: unknown
  created_at: string
}

export interface VowifiSmsPartEntry {
  message_id: string
  reference: number
  sequence: number
  total: number
  received: boolean
  updated_at: string
}

export interface VowifiSmsDeliveryEntry {
  message_id: string
  line_id?: string | null
  trace_id: string
  direction: string
  state: string
  sip_state: string
  rpdu_ack: string
  delivery_reported: boolean
  failure_cause?: string | null
  retry_count: number
  api_sms_id?: number | null
  parts: VowifiSmsPartEntry[]
  created_at: string
  updated_at: string
}

export interface VowifiSmsDeliveriesResponse {
  deliveries: VowifiSmsDeliveryEntry[]
  total: number
}

export interface VowifiSoakSampleEntry {
  id: number
  run_id: string
  sample_kind: string
  metric_name: string
  metric_value: number
  state: string
  created_at: string
}

export interface VowifiSoakRunEntry {
  run_id: string
  line_id?: string | null
  scenario_id: string
  profile_id?: string | null
  plmn?: string | null
  status: string
  started_at: string
  finished_at?: string | null
  duration_seconds: number
  sample_count: number
  failure_count: number
  last_error?: string | null
  sensitive_values_policy: string
  samples: VowifiSoakSampleEntry[]
}

export interface VowifiSoakRunsResponse {
  runs: VowifiSoakRunEntry[]
  total: number
  read_only: boolean
}

export interface VowifiEsimRestoreEntry {
  line_id?: string | null
  switch_token?: string | null
  switch_phase?: string | null
  phase_ms?: number | null
  identity_ready: boolean
  sim_auth_ready: boolean
  degraded_reason?: string | null
  retry_count: number
  updated_at: string
}

export type DdnsProvider = 'cloudflare' | 'alidns' | 'tencentcloud'
export type DdnsIpGetType = 'api' | 'interface'

export interface DdnsIpConfig {
  enabled: boolean
  get_type: DdnsIpGetType
  interface_name: string
  urls: string[]
  domains: string[]
}

export interface DdnsConfig {
  enabled: boolean
  provider: DdnsProvider
  access_id: string
  access_secret: string
  access_secret_set?: boolean
  interval_seconds: number
  ttl: number
  ipv4: DdnsIpConfig
  ipv6: DdnsIpConfig
}

export interface DdnsStatusResponse {
  enabled: boolean
  running: boolean
  provider: string
  last_sync_at?: string
  last_ipv4?: string
  last_ipv6?: string
  last_message?: string
}

export interface DdnsRecordSyncResult {
  record_type: string
  domains: string[]
  old_ip?: string
  new_ip?: string
  status: string
  message: string
}

export interface DdnsSyncResponse {
  started_at: string
  finished_at: string
  records: DdnsRecordSyncResult[]
}

export interface DdnsLogEntry {
  timestamp: string
  level: string
  record_type: string
  domains: string[]
  message: string
}

export interface DdnsLogsResponse {
  entries: DdnsLogEntry[]
}

export interface WlanStatusResponse {
  available: boolean
  enabled: boolean
  hardware_enabled: boolean
  interface_name?: string
  connected: boolean
  ssid?: string
  connection_id?: string
  ipv4_addresses: string[]
  ipv4_gateway?: string
  ipv6_addresses: string[]
}

export interface WlanNetwork {
  ssid: string
  bssid: string
  signal: number
  security: string
  secure: boolean
  connected: boolean
}

export interface WlanScanResponse {
  networks: WlanNetwork[]
}

export interface WlanSavedNetwork {
  id: string
  uuid: string
  ssid: string
  interface_name?: string
  active: boolean
  auto_join: boolean
}

export interface WlanProfilesResponse {
  profiles: WlanSavedNetwork[]
}

export interface WlanConnectRequest {
  ssid: string
  password?: string
  auto_join?: boolean
}

export interface WlanProfileRequest {
  connection_id: string
  auto_join?: boolean
  ipv4_mode?: 'dhcp' | 'auto' | 'manual'
  ipv4_address?: string
  ipv4_prefix?: number
  ipv4_gateway?: string
}

export interface WlanForgetRequest {
  uuid?: string
  connection_id?: string
}

export interface AutomationConfig {
  enabled: boolean
  tasks: AutomationTask[]
}

export type AutomationTrigger =
  | { type: 'sms_received' }
  | { type: 'fixed'; config: { weekdays: number[]; times: string[] } }
  | { type: 'interval'; config: { interval_value: number; interval_unit: string } }
  | { type: 'cron'; config: { expression: string } }

export type AutomationTarget =
  | { kind: 'hosted_line'; line_id: string }
  | { kind: 'modem_line'; line_id: string }
  | { kind: 'standalone_sim_slot'; slot_id: string }

export type AutomationAction =
  | { type: 'run_script'; config: { job: string } }
  | { type: 'restart_selected_baseband'; config: { modem_line_id: string } }
  | { type: 'restart_baseband'; config: null | Record<string, never> }
  | { type: 'reboot_device'; config: { delay_seconds: number } }
  | {
      type: 'send_sms'
      config: {
        phone_number: string
        content: string
        random_delay_seconds?: number
        retry_limit?: number
      }
    }
  | { type: 'consume_data'; config: { bytes: number; unit: 'auto' | 'bytes' | 'kb' | 'mb' } }
  | { type: 'dial_call'; config: { country_code: string; phone_number: string; duration_seconds: number } }

export interface AutomationTask {
  id: string
  name: string
  enabled: boolean
  trigger: AutomationTrigger
  target?: AutomationTarget | null
  action: AutomationAction
}

export interface AutomationLogEntry {
  id: number
  line_id?: string | null
  task_id: string
  task_name: string
  task_type: string
  status: string
  detail: string
  created_at: string
}

export interface AutomationLogsResponse {
  logs: AutomationLogEntry[]
  total: number
}
