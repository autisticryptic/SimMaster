import type {
  ApiResponse,
  AutomationConfig,
  AutomationLogsResponse,
  AuthSettingsResponse,
  AuthStatusResponse,
  BandLockRequest,
  BandLockStatus,
  BasebandRestartResponse,
  CallHistoryResponse,
  CallListResponse,
  CallSettingsResponse,
  CarrierProfileImportRequest,
  CarrierProfileImportResult,
  CarrierCatalogAssetsResponse,
  CarrierCatalogInstallRequest,
  CarrierCatalogInstallResponse,
  CarrierCatalogStatusResponse,
  CarrierProfileRecord,
  CarrierProfileSummary,
  CellLocationResponse,
  ResolvedCarrierProfile,
  StoredCarrierProfile,
  CellLockRequest,
  CellLockResult,
  CellLockStatusResponse,
  ChangePasswordRequest,
  CellsResponse,
  ConnectionAddressesResponse,
  ConnectivityCheckResponse,
  LineNetworkControlsResponse,
  LineDataProxyConfig,
  DdnsConfig,
  DdnsLogsResponse,
  DdnsStatusResponse,
  DdnsSyncResponse,
  DeviceInfo,
  DiagnosticLogConfig,
  DiagnosticLogSettingsResponse,
  EsimCommandResponse,
  EsimDownloadRequest,
  EsimConfig,
  EsimReaderConfig,
  EsimEuiccInfo,
  EsimLpacRepairRequest,
  EsimLpacRepairResponse,
  EsimLpacStatusResponse,
  EsimProfilesResponse,
  ExternalVowifiProfile,
  LoginRequest,
  LineRuntimeStatus,
  LineInventoryResponse,
  SupplementarySnapshot,
  ManualRegisterRequest,
  TrunkProfileConfig,
  VowifiLineConfigResponse,
  LineVowifiConfig,
  ImsOverrideResponse,
  ImsSubsystemState,
  ImsAccessPreference,
  ImsAccessPreferencePayload,
  SimImsOverride,
  TrunkProfileResponse,
  CellularImsLineControlResponse,
  ImsProfileSelectionConfig,
  CellularImsProfileSelectionResponse,
  NetworkInfo,
  NativeImsObservationStatus,
  NetworkInterfacesResponse,
  NotificationConfig,
  NotificationLogsResponse,
  NotificationQueueResponse,
  OperatorListResponse,
  OtaStatusResponse,
  OtaLatestReleaseResponse,
  OtaOnlinePrepareRequest,
  OtaUploadResponse,
  GithubDownloadProxyConfig,
  RadioMode,
  RadioModeResponse,
  RoamingRequest,
  SecurityConfig,
  SignalStrengthResponse,
  SimInfo,
  UpdateSimCacheRequest,
  UssdResponse,
  SmsMessage,
  SmsConversationRequest,
  SmsChannelResponse,
  SmsListRequest,
  SmsStats,
  SmsPathPolicy,
  SystemStatsResponse,
  VowifiProfilesResponse,
  VowifiRuntimeEventsResponse,
  WebhookTestResponse,
  LineEsimControlResponse,
  VoicePathPolicy,
  WebCallCapabilitiesResponse,
  VilteConfig,
  VilteStatusResponse,
  CellularImsVoiceStatusResponse,
  WlanConnectRequest,
  WlanForgetRequest,
  WlanProfileRequest,
  WlanProfilesResponse,
  WlanScanResponse,
  WlanStatusResponse,
  E911Capability,
  E911Operation,
  E911Status,
} from './types'
import { humanizeCostPolicyError } from '../policies/imsRegistration'
import { userReadRecipientBody } from '../policies/userEntry'
import { ImSendNotAdmittedError, imSendFailureEnvelope, imSendMetadataBody, type ImSendMetadataInput } from '../policies/imSend'

type SmsListResponse = {
  messages: SmsMessage[]
}

const API_BASE = '/api'

type RequestOptions = RequestInit & {
  returnText?: boolean
  timeoutMs?: number
  skipAuthRedirect?: boolean
  imSendNonceTag?: string
}

function redirectToLogin() {
  const currentPath = `${window.location.pathname}${window.location.search}`
  if (window.location.pathname === '/login') return
  window.location.assign(currentPath === '/' ? '/login' : `/login?next=${encodeURIComponent(currentPath)}`)
}

function httpStatusMessage(status: number) {
  if (status === 400) return '请求参数有误'
  if (status === 401) return '请先登录'
  if (status === 403) return '没有权限执行此操作'
  if (status === 404) return '请求的接口不存在'
  if (status === 408) return '请求超时'
  if (status === 413) return '上传内容过大'
  if (status >= 500) return '服务器处理失败'
  return `请求失败，状态码 ${status}`
}

function throwIfApiEnvelopeError(payload: unknown): void {
  if (typeof payload !== 'object' || payload === null) return
  if (!('status' in payload)) return
  const status = (payload as { status: unknown }).status
  const message = (payload as { message?: unknown }).message
  if (status === 'error' && typeof message === 'string') {
    throw new Error(humanizeCostPolicyError(message))
  }
}

export interface VirtualSimProfileView {
  line_id: string
  profile_id: string
  iccid_tail: string
  imsi_prefix: string
  op_kind: string
  has_msisdn: boolean
  installed: boolean
}

export interface VirtualSimDetailView {
  line_id: string
  iccid: string
  imsi: string
  ki: string
  op_kind: string
  op: string
  msisdn: string | null
}

export interface CreateVirtualSimInput {
  iccid: string
  imsi: string
  ki: string
  op?: string
  opc?: string
  msisdn?: string
}

export interface Non3gppProviderView {
  id: string
  label: string
  capabilities: string[]
  availability: string
}

export interface AppLoginSetup {
  implemented: boolean
  deployment_present: boolean
  accepting: boolean
  manual_sdk_credentials_required: boolean
  accepting_authenticate?: boolean
  native_configured?: boolean
  configuration_source?: string
  configuration_revision?: number
  configuration_error?: string | null
  accepting_local_receiver?: boolean
  communication_actions?: JegotripCommunicationAction[]
}

export type JegotripLoginIntent = 'authenticate' | 'enable_hosting' | 'attach_hosting' | 'check_device_trust' | 'reuse_hosting' | 'enable_trusted_hosting' | 'prepare_local_receiver' | 'communication'
export interface JegotripTrustQueryObservation {
  state: 'not_configured' | 'not_requested' | 'observed' | 'failed'
  authentication_code: number | null
  error: string | null
  server_code: number | null
}
export interface JegotripDeviceSyncObservation {
  state: 'not_configured' | 'not_requested' | 'request_uncertain' | 'accepted' | 'rejected'
  error: string | null
  server_code: number | null
}
export interface JegotripDeviceTrustObservation {
  device_identity_id: string
  device_identity_revision: number
  observed_at: number
  purpose?: 'local_receiver' | null
  security_verify: JegotripTrustQueryObservation
  existing_device: JegotripTrustQueryObservation
  hosting_enabled: boolean | null
  business_query_error: string | null
  business_query_server_code: number | null
  call_status?: JegotripTrustQueryObservation | null
  local_cs_forward?: number | null
  device_sync?: JegotripDeviceSyncObservation | null
}
export interface JegotripConfigurationView {
  configuration_source: string
  revision: number
  initialized: boolean
  http_configured: boolean
  native_configured: boolean
  accepting_authenticate: boolean
  accepting_enable_hosting: boolean
  accepting_local_receiver?: boolean
}
export interface JegotripAppVersionView {
  stored: { version: string; source: string; observed_at: number } | null
  stored_age_seconds: number | null
  store_ttl_seconds: number
  configured_file: boolean
  configured_mobile_page: boolean
  configured_ios_lookup: boolean
  configured_static: boolean
  store_enabled: boolean
}
export interface JegotripPushStatus {
  initialized: boolean
  observed_at_unix_seconds: number
  configuration: {
    runtime_template_present: boolean
    sms_receiver_present: boolean
    sip_request_receiver_selected: boolean
    call_receiver_present: boolean
    call_control_present: boolean
    call_media_present: boolean
    reconnect_configured: boolean
    call_notifications_enabled?: boolean
  }
  implementation: {
    online_native_sms: boolean
    online_native_calls: boolean
    browser_event_stream: boolean
    platform_offline_wakeup: boolean
    sms_notification_forwarding: boolean
    call_notification_forwarding: boolean
  }
  native_accounts: AppAccountView[]
  stored_observations: {
    app_sms_records: number | null
    app_call_records: number | null
    retained_inbox_records: number | null
    pending_sms_notifications: number | null
  }
  warnings: string[]
  receiver_namespace_verification: string
  external_delivery_verification: string
}
export interface JegotripDeviceIdentityView {
  id: string
  device_id: string
  source: 'generated' | 'manual' | 'legacy'
  revision: number
  bound_account_id: string | null
  masked_number: string | null
  reserved: boolean
  in_use: boolean
  created_at: number
  updated_at: number
}
export interface JegotripDeviceIdentityState {
  initialized: boolean
  configured_mode: 'store' | 'static'
  max_identities: number
  identities: JegotripDeviceIdentityView[]
}
export interface JegotripDeviceIdentityInput {
  id: string | null
  expected_revision: number
  account_id: string | null
  device_id: string | null
}
export type JegotripCommunicationAction = 'query_profile' | 'query_phone_service' | 'query_display_status' | 'query_forwarding_state' | 'set_phone_service' | 'set_voip_profile' | 'close_forward' | 'set_jego_m_status' | 'logout'
export type JegotripCommunicationOperation = { kind: 'query_profile' | 'query_phone_service' | 'query_display_status' | 'query_forwarding_state' | 'close_forward' | 'logout' }
  | { kind: 'set_phone_service'; status: number } | { kind: 'set_voip_profile'; cs_forward: string }
  | { kind: 'set_jego_m_status'; jegom_status: string; region_code: string; country_code: string }
export interface JegotripCommunicationObservation {
  action: JegotripCommunicationAction
  state: 'not_requested' | 'request_uncertain' | 'accepted_unconfirmed' | 'acknowledged' | 'observed' | 'confirmed' | 'rejected'
  configuration_revision: number
  device_identity_id: string
  device_identity_revision: number
  observed_at: number
  status: { phone_server_status: number | null; cs_forward: number | null; jegom_status: number | null;
    profile?: { allow_mo_voice: number | null; allow_mt_voice: number | null; mo_voice_limit: number | null; mt_voice_limit: number | null;
      forbidden_countries: { country_code: string; region_id: string | null }[]; answer_forbidden_countries: { country_code: string; region_id: string | null }[] } | null;
    region_code?: string | null; masked_jegom_phone?: string | null } | null
  error: string | null
  server_code: number | null
}
export interface JegotripLoginInput {
  line_target?: { account_id?: string; receiver?: { line_id: string; revision: number }; automatic_reception?: boolean }
  attempt_id: string
  username: string
  password: string
  country_code: string | null
  intent: JegotripLoginIntent
  consent: boolean
  start_receiver: boolean
  device_id?: string
  communication_operation?: JegotripCommunicationOperation
  write_consent?: boolean
  expected_configuration_revision?: number
}
export interface JegotripAccountView {
  account_id: string
  masked_login_name: string
  masked_number: string
  last_authenticated_at: number
  configuration_revision: number
  voice_line_id: string | null
}
export interface JegotripAuthorizationMigrationAccount {
  country_code: string
  mobile: string
  username: string
  account_id?: string | null
}
export interface JegotripAuthorizationMigration {
  format: 'jegotrip-authorization-migration'
  version: 1
  exported_at: number
  source: 'android_root_phone'
  app_version?: string | null
  app_version_code?: number | null
  account: JegotripAuthorizationMigrationAccount
  device: { app_device_uuid: string }
  authorization: { app_session_token: string }
}
export interface JegotripAuthorizationImportInput {
  expected_revision: number
  confirm: boolean
  file: JegotripAuthorizationMigration
}
export interface JegotripAuthorizationImportVerification {
  authentication_code: number
  hosting_enabled: boolean
  local_cs_forward: number | null
  checked_at: number
  phone_credentials_refreshed: boolean
  device_identity_id: string
  device_identity_revision: number
  unchanged_device_identity: boolean
}
export interface JegotripAuthorizationImportResult {
  line_id: string
  revision: number
  masked_number: string
  masked_login_name: string
  device_uuid: string
  exported_at: number
  app_version: string | null
  server_verification: JegotripAuthorizationImportVerification
}

export interface AppLoginInput {
  attempt_id: string
  username: string
  password: string
  country_code: string | null
  enable_hosting: boolean
  start_receiver: boolean
}

export interface AppLoginAttempt {
  attempt_id: string
  phase: string
  business_state: string
  completed: boolean
  line_id: string | null
  masked_number: string | null
  error: string | null
  server_code: number | null
  created_at: number
  updated_at: number
  intent?: JegotripLoginIntent
  account_id?: string | null
  device_trust?: JegotripDeviceTrustObservation | null
  communication?: JegotripCommunicationObservation
}

export interface JegotripStartupFailure {
  phase: 'bootstrap' | 'account'
  stage: 'preparation' | 'attempt' | 'router_connect' | 'router_tls' | 'router_control' | 'router_io' | 'logical_channel' | 'common_framing' | 'app_config' | 'sdk_login'
  code: string
}
export interface JegotripStartupTlsDetail {
  phase: 'bootstrap' | 'account'
  reason: 'malformed_record' | 'read_failed' | 'no_peer_chain' | 'name_mismatch' | 'exact_name_missing' | 'unknown_issuer' | 'expired' | 'not_yet_valid' | 'revoked' | 'bad_encoding' | 'bad_signature' | 'unsupported_signature' | 'invalid_purpose' | 'invalid_chain' | 'no_protocol_version' | 'no_cipher_suite' | 'peer_alert' | 'peer_protocol' | 'decryption_failed' | 'protocol_other'
}
export interface JegotripStartupConnectDetail {
  phase: 'bootstrap' | 'account'
  step: 'dns' | 'tcp'
}
export interface AppCallNotificationStatus {
  id: number
  call_history_id: number
  state: 'pending' | 'sending' | 'delivered' | 'failed' | 'cancelled' | 'uncertain' | 'expired'
  attempts: number
  expires_at: number
}
export interface HostedReconnect { max_attempts: number; initial_delay_ms: number; max_delay_ms: number }
export interface HostedLineSettings {
  number?: string | null
  login_label?: string | null
  last_check?: {
    observed_at: number
    device: 'passed' | 'rejected' | 'conflict' | 'unknown'
    previously_passed: boolean
    hosting_enabled: boolean | null
    maintenance: boolean
  }
  line_id: string
  revision: number
  offline_reception: boolean
  cleanup_on_disconnect: boolean
  reconnect: HostedReconnect | null
  media_configured: boolean
  call_notifications: boolean
  trunk: TrunkProfileConfig
  secret_set: boolean
}
export type HostedChange =
  | { kind: 'reconnect'; reconnect: HostedReconnect | null }
  | { kind: 'call_notifications'; enabled: boolean }
  | { kind: 'trunk'; trunk: TrunkProfileConfig; media?: unknown }

export interface AppAccountView {
  reception_mode?: 'enabled' | 'paused' | 'blocked'
  line_id: string
  provider_id: string
  revision: number
  phase: string
  io_cleanup_required: boolean
  cleanup_error?: string
  reconnect_attempt?: number
  reconnect_state?: 'scheduled' | 'exhausted' | 'not_retryable' | 'start_rejected' | 'unsupervised' | 'restarted'
  reconnect_error?: string
  incoming_call_ready: boolean
  incoming_answer_path?: 'not_configured' | 'external_rtp' | 'trunk_pending' | 'trunk_degraded' | 'trunk_listening' | 'trunk_registered'
  active_call_count?: number
  rejected_invite?: {
    reason: 'not_ready' | 'missing_offer' | 'invalid_offer' | 'unsupported_audio' | 'codec_mismatch' | 'capacity'
    received_at_unix_seconds: number
  }
  incoming_message_ready: boolean
  offline_progress?: { state: 'disabled' | 'syncing' | 'waiting' | 'caught_up'; received_sms: number }
  outbound_authorized: boolean
  manual_outbound_enabled?: boolean
  trunk_outbound_enabled?: boolean
  last_error?: string
  account_alive_state?: 'absent' | 'disabled' | 'unsupported' | 'starting' | 'registering' | 'registered' | 'retrying' | 'blocked' | 'unapproved' | 'session_invalid' | 'stopped'
  startup_failure?: JegotripStartupFailure
  startup_tls_detail?: JegotripStartupTlsDetail
  startup_connect_detail?: JegotripStartupConnectDetail
  im_user_read_supported?: boolean
  im_user_read_recipient_supported?: boolean
  im_read_status_supported?: boolean
  im_read_status_recipient_supported?: boolean
  im_send_supported?: boolean
  im_reconciliation_supported?: boolean
  user_entry_supported?: boolean
  user_entry_uid_local_supported?: boolean
}

async function request<T>(
  url: string,
  options: RequestOptions = {},
): Promise<T> {
  const { returnText, timeoutMs, skipAuthRedirect, imSendNonceTag, ...fetchOptions } = options
  const controller = timeoutMs ? new AbortController() : undefined
  const externalSignal = fetchOptions.signal
  const abort = () => controller?.abort(externalSignal?.reason)
  if (controller && externalSignal) {
    if (externalSignal.aborted) abort()
    else externalSignal.addEventListener('abort', abort, { once: true })
  }
  const timeoutId = controller
    ? window.setTimeout(() => controller.abort(), timeoutMs)
    : undefined

  try {
    const response = await fetch(`${API_BASE}${url}`, {
      headers: {
        'Content-Type': 'application/json',
        ...fetchOptions.headers,
      },
      credentials: 'same-origin',
      ...fetchOptions,
      signal: controller?.signal ?? fetchOptions.signal,
    })
    // Keep the timeout active until the body has arrived. During a modem
    // reset the connection can stall after the headers but before the JSON.
    return await readApiResponse<T>(response, url, { method: fetchOptions.method, returnText, skipAuthRedirect, imSendNonceTag })
  } catch (err) {
    if (controller?.signal.aborted && !externalSignal?.aborted) {
      throw new Error(`Request timed out after ${timeoutMs}ms`)
    }
    throw err
  } finally {
    if (timeoutId !== undefined) window.clearTimeout(timeoutId)
    externalSignal?.removeEventListener('abort', abort)
  }
}

async function readApiResponse<T>(response: Response, url: string, options: RequestOptions): Promise<T> {
  const { method, returnText, skipAuthRedirect, imSendNonceTag } = options
  if (!response.ok) {
    if (response.status === 401 && !skipAuthRedirect) {
      redirectToLogin()
    }
    let apiMessage: string | undefined
    let imSendNotAdmitted = false
    try {
      const payload = await response.json()
      if (imSendNonceTag && method === 'POST' && url.endsWith('/im-outbox')) imSendNotAdmitted = imSendFailureEnvelope(payload, imSendNonceTag)
      if (typeof payload === 'object' && payload !== null && 'message' in payload) {
        const message = (payload as { message?: unknown }).message
        if (typeof message === 'string') apiMessage = message
      }
    } catch {
      // Fall back to the HTTP status below; malformed/missing stage metadata
      // never becomes a claim that this native intent was not admitted.
    }
    if (imSendNotAdmitted && imSendNonceTag) throw new ImSendNotAdmittedError(apiMessage ?? 'app_account_im_send_scope_invalid', imSendNonceTag)
    if (apiMessage) throw new Error(humanizeCostPolicyError(apiMessage))
    throw new Error(httpStatusMessage(response.status))
  }

  if (returnText) {
    return (await response.text()) as T
  }

  const json = (await response.json()) as T
  throwIfApiEnvelopeError(json)
  return json
}

function modemLinePath(lineId: string, suffix: string) {
  return `/modem/lines/${encodeURIComponent(lineId)}${suffix}`
}

class SimAdminCurrentAPI {
  async getAuthStatus() {
    return request<ApiResponse<AuthStatusResponse>>('/auth/status', {
      skipAuthRedirect: true,
    })
  }

  async setupAdminPassword(password: string) {
    const body: LoginRequest = { password }
    return request<ApiResponse<null>>('/auth/setup', {
      method: 'POST',
      body: JSON.stringify(body),
      skipAuthRedirect: true,
    })
  }

  async login(password: string) {
    const body: LoginRequest = { password }
    return request<ApiResponse<null>>('/auth/login', {
      method: 'POST',
      body: JSON.stringify(body),
      skipAuthRedirect: true,
    })
  }

  async changeAdminPassword(newPassword: string) {
    const body: ChangePasswordRequest = {
      new_password: newPassword,
    }
    return request<ApiResponse<null>>('/auth/password', {
      method: 'POST',
      body: JSON.stringify(body),
    })
  }

  async getAuthSettings() {
    return request<ApiResponse<AuthSettingsResponse>>('/auth/settings')
  }

  async setAuthSettings(settings: SecurityConfig) {
    return request<ApiResponse<SecurityConfig>>('/auth/settings', {
      method: 'POST',
      body: JSON.stringify(settings),
    })
  }

  async logout() {
    return request<ApiResponse<null>>('/auth/logout', {
      method: 'POST',
      body: JSON.stringify({}),
      skipAuthRedirect: true,
    })
  }

  async health() {
    return request<{ status: string; message: string; version: string }>('/health')
  }

  async getLineEsimControl(lineId: string) {
    return request<ApiResponse<LineEsimControlResponse>>(
      `/modem/lines/${encodeURIComponent(lineId)}/esim-control`,
    )
  }

  async setLineEsimControl(lineId: string, esimControl: boolean | null) {
    return request<ApiResponse<LineEsimControlResponse>>(
      `/modem/lines/${encodeURIComponent(lineId)}/esim-control`,
      {
        method: 'POST',
        body: JSON.stringify({ esim_control: esimControl }),
        timeoutMs: 10000,
      },
    )
  }

  async getLineEsimReaderConfig(lineId: string) {
    return request<ApiResponse<EsimReaderConfig>>(
      modemLinePath(lineId, '/esim-reader'),
    )
  }

  async setLineEsimReaderConfig(lineId: string, config: EsimReaderConfig) {
    return request<ApiResponse<EsimReaderConfig>>(
      modemLinePath(lineId, '/esim-reader'),
      {
        method: 'POST',
        body: JSON.stringify(config),
        timeoutMs: 10000,
      },
    )
  }

  async getEsimConfig() {
    return request<ApiResponse<EsimConfig>>('/esim/config')
  }

  async setEsimConfig(config: EsimConfig) {
    return request<ApiResponse<void>>('/esim/config', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async getEsimEuicc(lineId: string, refresh = false) {
    const suffix = refresh ? '/esim/euicc?refresh=true' : '/esim/euicc'
    return request<ApiResponse<EsimEuiccInfo>>(modemLinePath(lineId, suffix), {
      timeoutMs: 30000,
    })
  }

  async getEsimProfiles(lineId: string, cardOnly = false) {
    const suffix = cardOnly ? '/esim/profiles?card_only=true' : '/esim/profiles'
    return request<ApiResponse<EsimProfilesResponse>>(modemLinePath(lineId, suffix), {
      timeoutMs: 30000, cache: 'no-store',
    })
  }

  async getCachedEsimProfiles() {
    return request<ApiResponse<EsimProfilesResponse>>('/esim/profiles/cache', {
      timeoutMs: 5000,
    })
  }

  async getEsimLpacStatus() {
    return request<ApiResponse<EsimLpacStatusResponse>>('/esim/lpac/status', {
      timeoutMs: 15000,
    })
  }

  async repairEsimLpac(config: EsimLpacRepairRequest) {
    return request<ApiResponse<EsimLpacRepairResponse>>('/esim/lpac/repair', {
      method: 'POST',
      body: JSON.stringify(config),
      timeoutMs: 120000,
    })
  }

  async enableEsimProfile(lineId: string, iccid: string) {
    return request<ApiResponse<EsimCommandResponse>>(modemLinePath(lineId, `/esim/profiles/${encodeURIComponent(iccid)}/enable`), {
      method: 'POST',
      body: JSON.stringify({}),
      // The handler must drain IMS and VoWiFi before accepting the background job.
      timeoutMs: 45000,
    })
  }


  async renameEsimProfile(lineId: string, iccid: string, name: string) {
    return request<ApiResponse<EsimCommandResponse>>(modemLinePath(lineId, `/esim/profiles/${encodeURIComponent(iccid)}/rename`), {
      method: 'POST',
      body: JSON.stringify({ name }),
      timeoutMs: 60000,
    })
  }

  async deleteEsimProfile(lineId: string, iccid: string) {
    return request<ApiResponse<EsimCommandResponse>>(modemLinePath(lineId, `/esim/profiles/${encodeURIComponent(iccid)}`), {
      method: 'DELETE',
      timeoutMs: 60000,
    })
  }

  async downloadEsimProfile(lineId: string, requestData: EsimDownloadRequest) {
    return request<ApiResponse<EsimCommandResponse>>(modemLinePath(lineId, '/esim/profiles'), {
      method: 'POST',
      body: JSON.stringify(requestData),
      timeoutMs: 180000, // 3 minutes timeout
    })
  }

  async getDeviceInfo(lineId: string) {
    return request<ApiResponse<DeviceInfo>>(modemLinePath(lineId, '/device'))
  }

  async getSimInfo(lineId: string) {
    return request<ApiResponse<SimInfo>>(modemLinePath(lineId, '/sim'))
  }

  async updateSimCache(lineId: string, data: UpdateSimCacheRequest) {
    return request<ApiResponse<void>>(modemLinePath(lineId, '/sim/cache'), {
      method: 'POST',
      body: JSON.stringify(data),
    })
  }

  async getNetworkInfo(lineId: string) {
    return request<ApiResponse<NetworkInfo>>(modemLinePath(lineId, '/network'))
  }

  async getCellsInfo(lineId: string) {
    return request<ApiResponse<CellsResponse>>(modemLinePath(lineId, '/cells'))
  }

  async startCellMonitor(lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/cell-monitor/start'), {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async stopCellMonitor(lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/cell-monitor/stop'), {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async restartBaseband(lineId: string) {
    return request<ApiResponse<BasebandRestartResponse>>(modemLinePath(lineId, '/baseband/restart'), {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async getBasebandRestartStatus(lineId: string) {
    return request<ApiResponse<BasebandRestartResponse>>(modemLinePath(lineId, '/baseband/restart/status'), { timeoutMs: 10000, cache: 'no-store' })
  }

  async restartService() {
    return request<ApiResponse<Record<string, never>>>('/service/restart', {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async restartModemManager() {
    return request<ApiResponse<Record<string, never>>>('/service/modem-manager/restart', {
      method: 'POST',
      body: JSON.stringify({}),
      timeoutMs: 30000,
    })
  }

  async rebootSystem(delaySeconds = 1) {
    return request<ApiResponse<{ delay_seconds: number }>>('/system/reboot', {
      method: 'POST',
      body: JSON.stringify({ delay_seconds: delaySeconds }),
    })
  }

  // Roaming and airplane mode are per line only — see `setLineRoaming` and
  // `setLineAirplaneMode`, and read state from `getLineNetworkControls`. The old
  // global `/roaming` and `/airplane-mode` endpoints are gone: they acted on
  // whichever modem came first while pretending to be device-wide.

  async getLineNetworkControls() {
    return request<ApiResponse<LineNetworkControlsResponse[]>>('/modem/line-controls')
  }

  async getLineDataConnection(lineId: string) {
    return request<ApiResponse<LineNetworkControlsResponse>>(
      `/modem/lines/${encodeURIComponent(lineId)}/data`,
    )
  }

  async setLineDataConnection(lineId: string, enabled: boolean) {
    return request<ApiResponse<LineNetworkControlsResponse>>(
      `/modem/lines/${encodeURIComponent(lineId)}/data`,
      { method: 'POST', body: JSON.stringify({ enabled }) },
    )
  }

  async setLineDataProxyConfig(lineId: string, config: LineDataProxyConfig) {
    return request<ApiResponse<LineNetworkControlsResponse>>(
      `/modem/lines/${encodeURIComponent(lineId)}/data/config`,
      { method: 'POST', body: JSON.stringify(config) },
    )
  }

  async setLineRoaming(lineId: string, allowed: boolean) {
    const body: RoamingRequest = { allowed }
    return request<ApiResponse<LineNetworkControlsResponse>>(
      `/modem/lines/${encodeURIComponent(lineId)}/roaming`,
      { method: 'POST', body: JSON.stringify(body) },
    )
  }

  /** Zero one line's proxied-traffic counters. */
  async resetLineDataTraffic(lineId: string) {
    return request<ApiResponse<LineNetworkControlsResponse>>(
      `/modem/lines/${encodeURIComponent(lineId)}/data/traffic/reset`,
      { method: 'POST', body: JSON.stringify({}) },
    )
  }

  async setLineAirplaneMode(lineId: string, enabled: boolean) {
    return request<ApiResponse<LineNetworkControlsResponse>>(
      `/modem/lines/${encodeURIComponent(lineId)}/airplane-mode`,
      { method: 'POST', body: JSON.stringify({ enabled }) },
    )
  }

  async getSystemStats() {
    return request<ApiResponse<SystemStatsResponse>>('/stats')
  }

  async getNetworkInterfaces() {
    return request<ApiResponse<NetworkInterfacesResponse>>('/network/interfaces')
  }

  async getNetworkConnectionAddresses() {
    return request<ApiResponse<ConnectionAddressesResponse>>('/network/connection-addresses')
  }

  async getSignalStrength(lineId: string) {
    return request<ApiResponse<SignalStrengthResponse>>(modemLinePath(lineId, '/network/signal-strength'))
  }

  async getCellLocationInfo(lineId: string) {
    return request<ApiResponse<CellLocationResponse>>(modemLinePath(lineId, '/location/cell-info'))
  }

  async getOperators(lineId: string) {
    return request<ApiResponse<OperatorListResponse>>(modemLinePath(lineId, '/network/operators'))
  }

  async scanOperators(lineId: string) {
    return request<ApiResponse<OperatorListResponse>>(modemLinePath(lineId, '/network/operators/scan'))
  }

  async registerOperatorManual(mccmnc: string, lineId: string) {
    const body: ManualRegisterRequest = { mccmnc }
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/network/register-manual'), {
      method: 'POST',
      body: JSON.stringify(body),
    })
  }

  async registerOperatorAuto(lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/network/register-auto'), {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async getRadioMode(lineId: string) {
    return request<ApiResponse<RadioModeResponse>>(modemLinePath(lineId, '/radio-mode'))
  }

  async setRadioMode(mode: RadioMode, lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/radio-mode'), {
      method: 'POST',
      body: JSON.stringify({ mode }),
    })
  }

  async getBandLockStatus(lineId: string) {
    return request<ApiResponse<BandLockStatus>>(modemLinePath(lineId, '/band-lock'))
  }

  async setBandLock(config: BandLockRequest, lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/band-lock'), {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async getCellLockStatus(lineId: string) {
    return request<ApiResponse<CellLockStatusResponse>>(modemLinePath(lineId, '/cell-lock'))
  }

  async setCellLock(lineId: string, config: CellLockRequest) {
    return request<ApiResponse<CellLockResult>>(modemLinePath(lineId, '/cell-lock'), {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async unlockAllCells(lineId: string) {
    return request<ApiResponse<CellLockResult>>(modemLinePath(lineId, '/cell-lock/unlock-all'), {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async getConnectivity() {
    return request<ApiResponse<ConnectivityCheckResponse>>('/connectivity')
  }

  async getDdnsConfig() {
    return request<ApiResponse<DdnsConfig>>('/device-network/ddns/config')
  }

  async setDdnsConfig(config: DdnsConfig) {
    return request<ApiResponse<DdnsConfig>>('/device-network/ddns/config', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async getDdnsStatus() {
    return request<ApiResponse<DdnsStatusResponse>>('/device-network/ddns/status')
  }

  async syncDdnsNow() {
    return request<ApiResponse<DdnsSyncResponse>>('/device-network/ddns/sync', {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async getDdnsLogs() {
    return request<ApiResponse<DdnsLogsResponse>>('/device-network/ddns/logs')
  }

  async clearDdnsLogs() {
    return request<ApiResponse<Record<string, never>>>('/device-network/ddns/logs/clear', {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async getWlanStatus() {
    return request<ApiResponse<WlanStatusResponse>>('/device-network/wlan/status')
  }

  async setWlanEnabled(enabled: boolean) {
    return request<ApiResponse<WlanStatusResponse>>('/device-network/wlan/enabled', {
      method: 'POST',
      body: JSON.stringify({ enabled }),
    })
  }

  async scanWlan() {
    return request<ApiResponse<WlanScanResponse>>('/device-network/wlan/scan', {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async getWlanProfiles() {
    return request<ApiResponse<WlanProfilesResponse>>('/device-network/wlan/profiles')
  }

  async forgetWlan(config: WlanForgetRequest) {
    return request<ApiResponse<WlanProfilesResponse>>('/device-network/wlan/forget', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async connectWlan(config: WlanConnectRequest) {
    return request<ApiResponse<WlanStatusResponse>>('/device-network/wlan/connect', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async disconnectWlan() {
    return request<ApiResponse<WlanStatusResponse>>('/device-network/wlan/disconnect', {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async saveWlanProfile(config: WlanProfileRequest) {
    return request<ApiResponse<WlanStatusResponse>>('/device-network/wlan/profile', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async getModemLines() {
    return request<LineInventoryResponse<LineRuntimeStatus>>('/modems')
  }

  async getLineImsStatus(lineId: string) {
    return request<ApiResponse<ImsSubsystemState>>(
      modemLinePath(lineId, '/ims/status'),
    )
  }

  /** Cache only: does not query hardware. Called explicitly by the observation panel. */
  async getNativeImsObservationStatus(lineId: string) {
    return request<ApiResponse<NativeImsObservationStatus>>(
      modemLinePath(lineId, '/native/ims/status'),
    )
  }

  /** One explicit, read-only sample; never called by polling or intent controls. */
  async probeNativeImsObservation(lineId: string) {
    return request<ApiResponse<NativeImsObservationStatus>>(
      modemLinePath(lineId, '/native/ims/probe'),
      { method: 'POST', body: JSON.stringify({}) },
    )
  }

  async getImsAccessPreference(lineId: string) {
    return request<ApiResponse<ImsAccessPreferencePayload>>(modemLinePath(lineId, '/ims/access-preference'))
  }

  async setImsAccessPreference(lineId: string, preference: ImsAccessPreference) {
    return request<ApiResponse<ImsAccessPreferencePayload>>(modemLinePath(lineId, '/ims/access-preference'), {
      method: 'POST',
      body: JSON.stringify({ preference }),
    })
  }

  async getImsSupplementary(lineId: string) {
    return request<ApiResponse<SupplementarySnapshot>>(
      `/ims/lines/${encodeURIComponent(lineId)}/supplementary`,
    )
  }

  async getCellularImsLines() {
    return request<LineInventoryResponse<CellularImsLineControlResponse>>('/cellular-ims/lines')
  }

  async getCellularImsLine(lineId: string) {
    return request<ApiResponse<CellularImsLineControlResponse>>(`/cellular-ims/lines/${encodeURIComponent(lineId)}`)
  }

  async getCellularImsProfileSelection(lineId: string) {
    return request<ApiResponse<CellularImsProfileSelectionResponse>>(
      `/cellular-ims/lines/${encodeURIComponent(lineId)}/profile-selection`,
    )
  }

  async setCellularImsProfileSelection(lineId: string, selection: ImsProfileSelectionConfig) {
    return request<ApiResponse<CellularImsProfileSelectionResponse>>(
      `/cellular-ims/lines/${encodeURIComponent(lineId)}/profile-selection`,
      { method: 'PUT', body: JSON.stringify(selection) },
    )
  }

  async setCellularImsLineConnection(lineId: string, enabled: boolean) {
    return request<ApiResponse<CellularImsLineControlResponse>>(
      `/cellular-ims/lines/${encodeURIComponent(lineId)}/connection`,
      {
        method: 'POST',
        body: JSON.stringify({ enabled }),
      },
    )
  }

  async retryCellularImsLine(lineId: string) {
    return request<ApiResponse<CellularImsLineControlResponse>>(
      `/cellular-ims/lines/${encodeURIComponent(lineId)}/retry`,
      { method: 'POST', body: JSON.stringify({}) },
    )
  }

  async getVowifiLines() {
    return request<ApiResponse<VowifiLineConfigResponse[]>>('/vowifi/lines')
  }

  async getVirtualSimProfiles() {
    return request<ApiResponse<VirtualSimProfileView[]>>('/ims/virtual-sim')
  }

  async createVirtualSimProfile(input: CreateVirtualSimInput) {
    return request<ApiResponse<VirtualSimProfileView>>('/ims/virtual-sim', {
      method: 'POST',
      body: JSON.stringify(input),
    })
  }

  async getVirtualSimDetail(lineId: string) {
    return request<ApiResponse<VirtualSimDetailView>>(
      `/ims/virtual-sim/${encodeURIComponent(lineId)}`,
    )
  }

  async deleteVirtualSimProfile(lineId: string) {
    return request<ApiResponse<null>>(`/ims/virtual-sim/${encodeURIComponent(lineId)}`, {
      method: 'DELETE',
    })
  }

  async rotateVirtualSimKey() {
    return request<ApiResponse<{ reencrypted: number; skipped: number }>>('/ims/virtual-sim/rotate', {
      method: 'POST',
    })
  }

  async getNon3gppProviders() {
    return request<ApiResponse<Non3gppProviderView[]>>('/non-3gpp/providers')
  }

  async getJegotripConfiguration() {
    return request<ApiResponse<JegotripConfigurationView>>('/jegotrip/config')
  }

  async saveJegotripConfiguration(revision: number, configuration: unknown) {
    return request<ApiResponse<JegotripConfigurationView>>('/jegotrip/config', {
      method: 'PUT', body: JSON.stringify({ expected_revision: revision, configuration }), timeoutMs: 15000,
    })
  }

  async clearJegotripConfiguration(revision: number) {
    return request<ApiResponse<JegotripConfigurationView>>(`/jegotrip/config?expected_revision=${revision}`, { method: 'DELETE' })
  }

  async getJegotripAccounts() {
    return request<ApiResponse<JegotripAccountView[]>>('/jegotrip/accounts', { timeoutMs: 10000 })
  }

  async getJegotripAppVersion() {
    return request<ApiResponse<JegotripAppVersionView>>('/jegotrip/app-version')
  }

  async saveJegotripAppVersion(version: string) {
    return request<ApiResponse<JegotripAppVersionView>>('/jegotrip/app-version', {
      method: 'PUT', body: JSON.stringify({ version }), timeoutMs: 15000,
    })
  }

  async refreshJegotripAppVersion() {
    return request<ApiResponse<JegotripAppVersionView>>('/jegotrip/app-version/refresh', {
      method: 'POST', timeoutMs: 20000,
    })
  }

  async getJegotripPushStatus() {
    return request<ApiResponse<JegotripPushStatus>>('/jegotrip/push/status')
  }

  async getJegotripDeviceIdentities() {
    return request<ApiResponse<JegotripDeviceIdentityState>>('/jegotrip/device-identities')
  }

  async saveJegotripDeviceIdentity(input: JegotripDeviceIdentityInput) {
    return request<ApiResponse<JegotripDeviceIdentityState>>('/jegotrip/device-identities', {
      method: 'PUT', body: JSON.stringify(input), timeoutMs: 15000,
    })
  }

  async deleteJegotripDeviceIdentity(id: string, revision: number) {
    return request<ApiResponse<JegotripDeviceIdentityState>>(`/jegotrip/device-identities/${encodeURIComponent(id)}?expected_revision=${revision}`, {
      method: 'DELETE', timeoutMs: 15000,
    })
  }

  async getJegotripLoginSetup() {
    return request<ApiResponse<AppLoginSetup>>('/jegotrip/login/setup', { timeoutMs: 10000, cache: 'no-store' })
  }

  async submitJegotripLogin(input: JegotripLoginInput) {
    return request<ApiResponse<AppLoginAttempt>>('/jegotrip/login/attempts', {
      method: 'POST', body: JSON.stringify(input), timeoutMs: 15000,
    })
  }

  async getJegotripLoginAttempt(attemptId: string) {
    return request<ApiResponse<AppLoginAttempt>>(`/jegotrip/login/attempts/${encodeURIComponent(attemptId)}`, { timeoutMs: 10000, cache: 'no-store' })
  }

  async getJegotripLoginAttempts() {
    return request<ApiResponse<AppLoginAttempt[]>>('/jegotrip/login/attempts', { timeoutMs: 10000 })
  }

  async getAppLoginSetup() {
    return request<ApiResponse<AppLoginSetup>>('/non-3gpp/app-login/setup')
  }

  async submitAppLogin(input: AppLoginInput) {
    return request<ApiResponse<AppLoginAttempt>>('/non-3gpp/app-login/attempts', {
      method: 'POST', body: JSON.stringify(input), timeoutMs: 15000,
    })
  }

  async getAppLoginAttempt(attemptId: string) {
    return request<ApiResponse<AppLoginAttempt>>(`/non-3gpp/app-login/attempts/${encodeURIComponent(attemptId)}`)
  }

  async getAppLoginAttempts() {
    return request<ApiResponse<AppLoginAttempt[]>>('/non-3gpp/app-login/attempts')
  }

  async getAppImMessages(lineId: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-messages?limit=16`, { cache: 'no-store', timeoutMs: 10000 })
  }
  async getAppImReceipts(lineId: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-receipts?limit=16`, { cache: 'no-store', timeoutMs: 10000 })
  }
  async getAppImReadStatusTargets(lineId: string, revision: number) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-read-status-targets?expected_revision=${revision}`, { cache: 'no-store', timeoutMs: 10000 })
  }
  async getAppImReadStatusHistory(lineId: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-read-status-actions?limit=128`, { cache: 'no-store', timeoutMs: 10000 })
  }
  async setAppImReadStatus(lineId: string, targetId: number, revision: number, index: string, nonce: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-read-status-targets/${targetId}/set`, { method: 'POST', body: JSON.stringify({ expected_revision: revision, expected_index: index, nonce, consent: true }), cache: 'no-store', timeoutMs: 10000 })
  }
  async setAppImReadStatusViaRecipient(lineId: string, targetId: number, revision: number, index: string, nonce: string, recipient: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-read-status-targets/${targetId}/set/recipient`, { method: 'POST', body: JSON.stringify({ expected_revision: revision, expected_index: index, nonce, recipient, consent: true }), cache: 'no-store', timeoutMs: 10000 })
  }
  async getAppImOutbox(lineId: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-outbox?limit=128`, { cache: 'no-store', timeoutMs: 10000 })
  }
  async sendAppIm(lineId: string, revision: number, nonce: string, recipient: string, content: string, infoType?: string, nonceTag?: string, metadata?: ImSendMetadataInput) {
    const extra = imSendMetadataBody(metadata)
    if (!extra || infoType !== undefined && extra.notification_digest !== undefined) { if (nonceTag) throw new ImSendNotAdmittedError('app_account_im_send_request_invalid', nonceTag); throw new Error('Original IM notification data invalid') }
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-outbox`, { method: 'POST', body: JSON.stringify({ expected_revision: revision, nonce, recipient, content, ...(infoType === undefined ? {} : { info_type: infoType }), ...extra, consent: true, write_consent: true }), cache: 'no-store', timeoutMs: 10000, imSendNonceTag: nonceTag })
  }
  async getAppImUserReads(lineId: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-user-reads?limit=16`, { cache: 'no-store', timeoutMs: 10000 })
  }
  async markAppImUserRead(lineId: string, messageId: number, expectedRevision: number, nonce: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-messages/${messageId}/mark-read`, { method: 'POST', body: JSON.stringify({ expected_revision: expectedRevision, nonce, consent: true }), timeoutMs: 10000 })
  }
  async markAppImUserReadViaRecipient(lineId: string, messageId: number, expectedRevision: number, nonce: string, recipient: string) {
    const body = userReadRecipientBody(expectedRevision, nonce, recipient)
    if (!body || !Number.isSafeInteger(messageId) || messageId <= 0) throw new Error('Original recipient user-read intent invalid')
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-messages/${messageId}/mark-read/recipient`, { method: 'POST', body: JSON.stringify(body), cache: 'no-store', timeoutMs: 10000 })
  }
  async reconcileAppImUserRead(lineId: string, receiptId: number, expectedRevision: number) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-user-reads/${receiptId}/reconcile`, { method: 'POST', body: JSON.stringify({ expected_revision: expectedRevision, consent: true }), cache: 'no-store', timeoutMs: 10000 })
  }
  async lookupAppUserEntry(lineId: string, expectedRevision: number, recipient: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/user-entry/lookup`, { method: 'POST', body: JSON.stringify({ expected_revision: expectedRevision, recipient, consent: true }), cache: 'no-store', timeoutMs: 10000 })
  }
  async deleteAppImMessage(lineId: string, id: number) {
    return request<ApiResponse<boolean>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/im-messages/${id}`, { method: 'DELETE', timeoutMs: 10000 })
  }

  async getAppCalls(lineId: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/calls`, { cache: 'no-store', timeoutMs: 10000 })
  }
  async getHostedTrunkReview(lineId: string, revision: number, signal: AbortSignal) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/outbound/trunk?expected_revision=${revision}`, {
      cache: 'no-store', timeoutMs: 5000, signal,
    })
  }
  async decideHostedTrunkCall(lineId: string, revision: number, target: string, confirmation: string, confirmCharges: boolean) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/outbound/trunk`, {
      method: 'POST', body: JSON.stringify({ expected_revision: revision, target, confirmation, confirm_charges: confirmCharges }),
      cache: 'no-store', timeoutMs: 35000,
    })
  }
  async prepareHostedCall(lineId: string, revision: number, target: string, sdp: string) {
    return request<ApiResponse<{ confirmation: string }>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/outbound/calls/prepare`, {
      method: 'POST', body: JSON.stringify({ expected_revision: revision, target, sdp }), cache: 'no-store', timeoutMs: 10000,
    })
  }
  async startHostedCall(lineId: string, revision: number, target: string, confirmation: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/outbound/calls`, {
      method: 'POST', body: JSON.stringify({ expected_revision: revision, target, confirmation, confirm_charges: true }), cache: 'no-store', timeoutMs: 35000,
    })
  }
  async answerHostedCall(lineId: string, revision: number, callId: string, sdp: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/calls/${encodeURIComponent(callId)}/answer`, {
      method: 'POST', body: JSON.stringify({ expected_revision: revision, sdp }), cache: 'no-store', timeoutMs: 35000,
    })
  }
  async rejectHostedCall(lineId: string, revision: number, callId: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/calls/${encodeURIComponent(callId)}/reject`, {
      method: 'POST', body: JSON.stringify({ expected_revision: revision }), cache: 'no-store', timeoutMs: 35000,
    })
  }
  async endHostedCall(lineId: string, revision: number, callId: string) {
    return request<ApiResponse<unknown>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/calls/${encodeURIComponent(callId)}/hangup`, {
      method: 'POST', body: JSON.stringify({ expected_revision: revision }), cache: 'no-store', timeoutMs: 35000,
    })
  }

  async getHostedSettings(lineId: string) {
    return request<ApiResponse<HostedLineSettings>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/settings`, { cache: 'no-store', timeoutMs: 10000 })
  }

  async saveHostedSettings(lineId: string, revision: number, change: HostedChange) {
    return request<ApiResponse<HostedLineSettings>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/settings`, {
      method: 'PUT', body: JSON.stringify({ expected_revision: revision, change }), timeoutMs: 15000,
    })
  }

  async importJegotripAuthorization(lineId: string, input: JegotripAuthorizationImportInput) {
    return request<ApiResponse<JegotripAuthorizationImportResult>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/authorization-import`, {
      method: 'POST', body: JSON.stringify(input), cache: 'no-store', timeoutMs: 30000,
    })
  }

  async getAppCallNotifications(lineId: string) {
    return request<ApiResponse<AppCallNotificationStatus[]>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/call-notifications?limit=16`)
  }
  async getAppAccounts() {
    return request<ApiResponse<AppAccountView[]>>('/non-3gpp/accounts', { timeoutMs: 10000 })
  }

  async setAppAccountRunning(lineId: string, revision: number, running: boolean) {
    return request<ApiResponse<AppAccountView>>(`/non-3gpp/accounts/${encodeURIComponent(lineId)}/${running ? 'resume' : 'stop'}`, {
      method: 'POST', body: JSON.stringify({ expected_revision: revision }), timeoutMs: 45000,
    })
  }

  async getVowifiLine(lineId: string) {
    return request<ApiResponse<VowifiLineConfigResponse>>(`/vowifi/lines/${encodeURIComponent(lineId)}`)
  }

  async getVowifiEvents(lineId: string, params?: { limit?: number; offset?: number; trace_id?: string }) {
    const query = new URLSearchParams()
    if (params?.limit !== undefined) query.set('limit', String(params.limit))
    if (params?.offset !== undefined) query.set('offset', String(params.offset))
    if (params?.trace_id) query.set('trace_id', params.trace_id)
    const suffix = query.toString() ? `?${query.toString()}` : ''
    return request<ApiResponse<VowifiRuntimeEventsResponse>>(
      `/vowifi/lines/${encodeURIComponent(lineId)}/events${suffix}`,
    )
  }

  async setVowifiLineConnection(lineId: string, enabled: boolean) {
    return request<ApiResponse<VowifiLineConfigResponse>>(
      `/vowifi/lines/${encodeURIComponent(lineId)}/connection`,
      {
        method: 'POST',
        body: JSON.stringify({ enabled }),
      },
    )
  }

  async setVowifiLineConfig(lineId: string, config: LineVowifiConfig) {
    return request<ApiResponse<VowifiLineConfigResponse>>(`/vowifi/lines/${encodeURIComponent(lineId)}`, {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async getImsOverride(lineId: string) {
    return request<ApiResponse<ImsOverrideResponse>>(
      `/ims/lines/${encodeURIComponent(lineId)}/override`,
    )
  }

  async setImsOverride(lineId: string, override: SimImsOverride) {
    return request<ApiResponse<ImsOverrideResponse>>(
      `/ims/lines/${encodeURIComponent(lineId)}/override`,
      { method: 'PATCH', body: JSON.stringify(override) },
    )
  }

  async getTrunkLines() {
    return request<ApiResponse<TrunkProfileResponse[]>>('/trunk/lines')
  }

  async getTrunkLine(lineId: string) {
    return request<ApiResponse<TrunkProfileResponse>>(`/trunk/lines/${encodeURIComponent(lineId)}`)
  }

  async setTrunkLine(lineId: string, profile: TrunkProfileConfig) {
    return request<ApiResponse<TrunkProfileResponse>>(`/trunk/lines/${encodeURIComponent(lineId)}`, {
      method: 'POST',
      body: JSON.stringify(profile),
    })
  }

  async setTrunkLineEnabled(lineId: string, enabled: boolean) {
    return request<ApiResponse<TrunkProfileResponse>>(`/trunk/lines/${encodeURIComponent(lineId)}/enabled`, {
      method: 'POST',
      body: JSON.stringify({ enabled }),
    })
  }

  async sendSms(lineId: string, phoneNumber: string, content: string) {
    return request<ApiResponse<{ path: string; transport?: string; line_id: string; submission_state?: 'sent' | 'unconfirmed'; sms_id?: number; part_count?: number; submitted_parts?: number }>>(modemLinePath(lineId, '/sms/send'), {
      method: 'POST',
      body: JSON.stringify({ phone_number: phoneNumber, content }),
    })
  }

  async startUssd(lineId: string, code: string) {
    return request<ApiResponse<UssdResponse>>(modemLinePath(lineId, '/ussd'), {
      method: 'POST',
      body: JSON.stringify({ code }),
      timeoutMs: 30000,
    })
  }

  async continueUssd(lineId: string, sessionId: string, input: string) {
    return request<ApiResponse<UssdResponse>>(
      modemLinePath(lineId, `/ussd/${encodeURIComponent(sessionId)}/continue`),
      {
        method: 'POST',
        body: JSON.stringify({ input }),
        timeoutMs: 30000,
      },
    )
  }

  async cancelUssd(lineId: string, sessionId: string) {
    return request<ApiResponse<UssdResponse>>(
      modemLinePath(lineId, `/ussd/${encodeURIComponent(sessionId)}/cancel`),
      {
        method: 'POST',
        body: JSON.stringify({}),
        timeoutMs: 10000,
      },
    )
  }

  async getSmsList(params?: SmsListRequest) {
    const query = new URLSearchParams()
    if (params?.limit) query.append('limit', params.limit.toString())
    if (params?.offset) query.append('offset', params.offset.toString())
    if (params?.direction) query.append('direction', params.direction)
    if (params?.channel_id) query.append('channel_id', params.channel_id)
    const queryStr = query.toString() ? `?${query.toString()}` : ''
    return request<ApiResponse<SmsListResponse>>(`/sms/list${queryStr}`, { cache: 'no-store', timeoutMs: 15000 })
  }

  async getSmsConversation(params: SmsConversationRequest) {
    const query = new URLSearchParams()
    query.append('phone_number', params.phone_number)
    if (params.limit) query.append('limit', params.limit.toString())
    if (params.channel_id) query.append('channel_id', params.channel_id)
    return request<ApiResponse<SmsListResponse>>(`/sms/conversation?${query.toString()}`, { cache: 'no-store', timeoutMs: 15000 })
  }

  async getSmsChannels() {
    return request<ApiResponse<SmsChannelResponse[]>>('/sms/channels')
  }

  async getSmsStats(channelId?: string) {
    const query = channelId ? `?channel_id=${encodeURIComponent(channelId)}` : ''
    return request<ApiResponse<SmsStats>>(`/sms/stats${query}`, { cache: 'no-store', timeoutMs: 10000 })
  }

  openAppEventStream(params?: { lineId?: string; afterId?: number }) {
    const query = new URLSearchParams()
    if (params?.lineId) query.set('line_id', params.lineId)
    if (params?.afterId !== undefined) query.set('after_id', String(params.afterId))
    const suffix = query.toString() ? `?${query.toString()}` : ''
    return new EventSource(`/api/events${suffix}`)
  }

  async getSmsPathPolicy(lineId: string) {
    return request<ApiResponse<SmsPathPolicy>>(modemLinePath(lineId, '/sms/path-policy'))
  }

  async setSmsPathPolicy(lineId: string, policy: SmsPathPolicy) {
    return request<ApiResponse<SmsPathPolicy>>(modemLinePath(lineId, '/sms/path-policy'), {
      method: 'POST',
      body: JSON.stringify(policy),
    })
  }

  async deleteSmsMessage(id: number, channelId: string) {
    return request<ApiResponse<{ deleted: number }>>(`/sms/message/${id}?channel_id=${encodeURIComponent(channelId)}`, {
      method: 'DELETE',
    })
  }

  async deleteSmsConversation(phoneNumber: string, channelId: string) {
    const query = `?channel_id=${encodeURIComponent(channelId)}`
    return request<ApiResponse<{ deleted: number }>>(
      `/sms/conversation/${encodeURIComponent(phoneNumber)}${query}`,
      { method: 'DELETE' },
    )
  }

  async deleteSmsBatch(payload: { ids?: number[]; phone_numbers?: string[]; channel_id: string }) {
    return request<ApiResponse<{ deleted: number }>>('/sms/batch-delete', {
      method: 'POST',
      body: JSON.stringify(payload),
    })
  }

  async getCalls(lineId: string) {
    return request<ApiResponse<CallListResponse>>(modemLinePath(lineId, '/calls'))
  }

  async dialCall(phoneNumber: string, lineId: string) {
    return request<ApiResponse<{ path: string; line_id: string }>>(modemLinePath(lineId, '/calls/dial'), {
      method: 'POST',
      body: JSON.stringify({ phone_number: phoneNumber }),
    })
  }

  async hangupCall(path: string, lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/calls/hangup'), {
      method: 'POST',
      body: JSON.stringify({ path }),
    })
  }

  async hangupAllCalls(lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/calls/hangup-all'), {
      method: 'POST',
      body: JSON.stringify({}),
    })
  }

  async answerCall(path: string, lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/calls/answer'), {
      method: 'POST',
      body: JSON.stringify({ path }),
    })
  }

  async sendCallDtmf(path: string, digit: string, lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/calls/dtmf'), {
      method: 'POST',
      body: JSON.stringify({ path, digit }),
    })
  }

  async getCallHistory(params: { lineId: string; limit?: number; offset?: number }) {
    const query = new URLSearchParams()
    if (params?.limit) query.append('limit', params.limit.toString())
    if (params?.offset) query.append('offset', params.offset.toString())
    const queryStr = query.toString() ? `?${query.toString()}` : ''
    return request<ApiResponse<CallHistoryResponse>>(
      modemLinePath(params.lineId, `/calls/history${queryStr}`),
    )
  }

  async deleteCallRecord(id: number, lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, `/calls/history/${id}`), {
      method: 'DELETE',
    })
  }

  async clearCallHistory(lineId: string) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/calls/history/clear'), {
      method: 'POST',
    })
  }

  async getVoicePathPolicy(lineId: string) {
    return request<ApiResponse<VoicePathPolicy>>(modemLinePath(lineId, '/voice/path-policy'))
  }

  async setVoicePathPolicy(lineId: string, policy: VoicePathPolicy) {
    return request<ApiResponse<VoicePathPolicy>>(modemLinePath(lineId, '/voice/path-policy'), {
      method: 'POST',
      body: JSON.stringify(policy),
    })
  }

  async getWebCallCapabilities() {
    return request<ApiResponse<WebCallCapabilitiesResponse>>('/web-call/capabilities')
  }

  async getCellularImsVoiceStatus(lineId: string) {
    return request<ApiResponse<CellularImsVoiceStatusResponse>>(modemLinePath(lineId, '/cellular-ims/call/status'))
  }

  async getVilteStatus(lineId: string) {
    return request<ApiResponse<VilteStatusResponse>>(modemLinePath(lineId, '/vilte/control'))
  }

  async setVilteConfig(lineId: string, config: VilteConfig) {
    return request<ApiResponse<VilteStatusResponse>>(modemLinePath(lineId, '/vilte/config'), {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async getCallSettings(lineId: string) {
    return request<ApiResponse<CallSettingsResponse>>(modemLinePath(lineId, '/calls/settings'))
  }

  async setCallWaiting(lineId: string, enabled: boolean) {
    return request<ApiResponse<Record<string, never>>>(modemLinePath(lineId, '/calls/settings'), {
      method: 'POST',
      body: JSON.stringify({ property: 'VoiceCallWaiting', value: enabled ? 'enabled' : 'disabled' }),
    })
  }

  async getNotificationConfig() {
    return request<ApiResponse<NotificationConfig>>('/notifications/config')
  }

  async setNotificationConfig(config: NotificationConfig) {
    return request<ApiResponse<Record<string, unknown>>>('/notifications/config', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async testNotificationChannel(channel: string) {
    return request<ApiResponse<WebhookTestResponse>>(`/notifications/test/${channel}`, {
      method: 'POST',
    })
  }

  async getNotificationLogs(params?: { type?: string; status?: string; line_id?: string; q?: string; start_date?: string; end_date?: string; limit?: number; offset?: number }) {
    const query = new URLSearchParams()
    if (params?.type) query.append('type', params.type)
    if (params?.status) query.append('status', params.status)
    if (params?.line_id) query.append('line_id', params.line_id)
    if (params?.q) query.append('q', params.q)
    if (params?.start_date) query.append('start_date', params.start_date)
    if (params?.end_date) query.append('end_date', params.end_date)
    if (params?.limit) query.append('limit', params.limit.toString())
    if (params?.offset) query.append('offset', params.offset.toString())
    const queryStr = query.toString() ? `?${query.toString()}` : ''
    return request<ApiResponse<NotificationLogsResponse>>(`/notifications/logs${queryStr}`)
  }

  async clearNotificationLogs(filters?: { type?: string; status?: string; line_id?: string; start_date?: string; end_date?: string }) {
    return request<ApiResponse<{ deleted: number }>>('/notifications/logs/clear', {
      method: 'POST',
      body: JSON.stringify(filters ?? {}),
    })
  }

  async getNotificationQueue(params?: { line_id?: string; limit?: number }) {
    const query = new URLSearchParams()
    if (params?.line_id) query.append('line_id', params.line_id)
    if (params?.limit) query.append('limit', params.limit.toString())
    const queryStr = query.toString() ? `?${query.toString()}` : ''
    return request<ApiResponse<NotificationQueueResponse>>(`/notifications/queue${queryStr}`)
  }

  async retryNotificationQueueItem(id: number | string) {
    return request<ApiResponse<{ updated: number }>>(`/notifications/queue/${id}/retry`, {
      method: 'POST',
    })
  }

  async deleteNotificationQueueItem(id: number | string) {
    return request<ApiResponse<{ updated: number }>>(`/notifications/queue/${id}`, {
      method: 'DELETE',
    })
  }

  async retryAllNotificationQueue() {
    return request<ApiResponse<{ updated: number }>>('/notifications/queue/retry-all', {
      method: 'POST',
    })
  }

  async clearNotificationQueue() {
    return request<ApiResponse<{ updated: number }>>('/notifications/queue/clear', {
      method: 'POST',
    })
  }

  async getOtaStatus() {
    return request<ApiResponse<OtaStatusResponse>>('/ota/status')
  }

  async getGithubDownloadProxy() {
    return request<ApiResponse<GithubDownloadProxyConfig>>('/settings/github-download-proxy')
  }

  async setGithubDownloadProxy(config: GithubDownloadProxyConfig) {
    return request<ApiResponse<GithubDownloadProxyConfig>>('/settings/github-download-proxy', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async getDiagnosticLog() {
    return request<ApiResponse<DiagnosticLogSettingsResponse>>('/settings/diagnostic-log')
  }

  async setDiagnosticLog(config: DiagnosticLogConfig) {
    return request<ApiResponse<DiagnosticLogSettingsResponse>>('/settings/diagnostic-log', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  /**
   * Fetch the log archive as a Blob.
   *
   * Not a plain `<a href>`: the endpoint sits behind the session cookie and
   * answers 401 by redirecting to the login page, which a naive link would
   * silently save as an HTML file named like a log.
   */
  async downloadDiagnosticLog(): Promise<Blob> {
    const response = await fetch(`${API_BASE}/settings/diagnostic-log/download`, {
      credentials: 'same-origin',
    })
    if (!response.ok) {
      if (response.status === 401) {
        redirectToLogin()
      }
      if (response.status === 404) {
        throw new Error('诊断日志文件尚未生成')
      }
      throw new Error(httpStatusMessage(response.status))
    }
    return response.blob()
  }

  async uploadOta(file: File) {
    const response = await fetch(`${API_BASE}/ota/upload`, {
      method: 'POST',
      body: file,
      credentials: 'same-origin',
      headers: {
        'Content-Type': 'application/octet-stream',
      },
    })

    if (!response.ok) {
      if (response.status === 401) {
        redirectToLogin()
      }
      throw new Error(httpStatusMessage(response.status))
    }

    return response.json() as Promise<ApiResponse<OtaUploadResponse>>
  }

  async prepareOnlineOta(config: OtaOnlinePrepareRequest) {
    return request<ApiResponse<OtaUploadResponse>>('/ota/online-prepare', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async getLatestOtaRelease(config: OtaOnlinePrepareRequest) {
    return request<ApiResponse<OtaLatestReleaseResponse>>('/ota/latest-release', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async getVowifiProfiles() {
    return request<ApiResponse<VowifiProfilesResponse>>('/vowifi/profiles', {
      timeoutMs: 10000,
    })
  }

  // ---- VoWiFi carrier profile database ----
  // The browser receives a lightweight stored-only index. Complete records are
  // loaded from their source database only when the operator opens one.

  async listVowifiCarrierProfiles() {
    return request<ApiResponse<CarrierProfileSummary[]>>('/vowifi/carrier-profiles', {
      timeoutMs: 15000,
    })
  }

  async getVowifiCarrierProfile(origin: 'database' | 'carrier_catalog', profileId: string) {
    return request<ApiResponse<StoredCarrierProfile>>(
      `/vowifi/carrier-profiles/detail/${origin}/${encodeURIComponent(profileId)}`,
      { timeoutMs: 15000 },
    )
  }

  async getCarrierCatalogStatus() {
    return request<ApiResponse<CarrierCatalogStatusResponse>>('/vowifi/carrier-catalog/status', {
      timeoutMs: 15000,
    })
  }

  /** List the databases in the upstream release. Reaches GitHub, so it is slower
   *  than a local status read. */
  async getCarrierCatalogAssets() {
    return request<ApiResponse<CarrierCatalogAssetsResponse>>('/vowifi/carrier-catalog/assets', {
      timeoutMs: 45000,
    })
  }

  async installCarrierCatalog(config: CarrierCatalogInstallRequest) {
    return request<ApiResponse<CarrierCatalogInstallResponse>>('/vowifi/carrier-catalog/install', {
      method: 'POST',
      body: JSON.stringify(config),
      timeoutMs: 240000,
    })
  }

  async saveVowifiCarrierProfile(record: CarrierProfileRecord) {
    return request<ApiResponse<StoredCarrierProfile>>(
      '/vowifi/carrier-profiles',
      { method: 'PUT', body: JSON.stringify(record) },
    )
  }

  async deleteVowifiCarrierProfile(profileId: string) {
    return request<ApiResponse<{ deleted: boolean }>>(
      `/vowifi/carrier-profiles/${encodeURIComponent(profileId)}`,
      { method: 'DELETE' },
    )
  }

  /** Show which profile a PLMN resolves to, and whether it is stored or derived. */
  async resolveVowifiCarrierProfile(plmn: string) {
    return request<ApiResponse<ResolvedCarrierProfile>>(
      `/vowifi/carrier-profiles/resolve?plmn=${encodeURIComponent(plmn)}`,
    )
  }

  async importVowifiCarrierProfiles(payload: CarrierProfileImportRequest) {
    return request<ApiResponse<CarrierProfileImportResult>>('/vowifi/carrier-profiles/import', {
      method: 'POST',
      body: JSON.stringify(payload),
      timeoutMs: 30000,
    })
  }

  async getExternalVowifiProfiles() {
    return request<ApiResponse<ExternalVowifiProfile[]>>('/vowifi/external-profiles')
  }

  async setExternalVowifiProfile(profile: ExternalVowifiProfile) {
    return request<ApiResponse<ExternalVowifiProfile[]>>('/vowifi/external-profiles', {
      method: 'POST',
      body: JSON.stringify(profile),
    })
  }

  async getE911Capability(lineId: string) {
    return request<ApiResponse<E911Capability>>(
      `/ims/lines/${encodeURIComponent(lineId)}/e911/capability`,
      { timeoutMs: 10000 },
    )
  }

  async getE911Status(lineId: string) {
    return request<ApiResponse<E911Status>>(
      `/ims/lines/${encodeURIComponent(lineId)}/e911/status`,
      { timeoutMs: 10000 },
    )
  }

  async queryE911(lineId: string) {
    return request<ApiResponse<E911Status>>(
      `/ims/lines/${encodeURIComponent(lineId)}/e911/query`,
      { method: 'POST', timeoutMs: 30000 },
    )
  }

  async createE911Operation(lineId: string) {
    return request<ApiResponse<E911Operation>>(
      `/ims/lines/${encodeURIComponent(lineId)}/e911/operations`,
      { method: 'POST', timeoutMs: 10000 },
    )
  }

  async applyOta(restartNow = false) {
    return request<ApiResponse<{ applied: boolean }>>('/ota/apply', {
      method: 'POST',
      body: JSON.stringify({ restart_now: restartNow }),
    })
  }

  async cancelOta() {
    return request<ApiResponse<Record<string, unknown>>>('/ota/cancel', {
      method: 'POST',
    })
  }

  async getAutomationScripts() {
    return request<ApiResponse<string[]>>('/automation/scripts', { cache: 'no-store', timeoutMs: 10000 })
  }

  async getAutomationConfig() {
    return request<ApiResponse<AutomationConfig>>('/automation/config')
  }

  async setAutomationConfig(config: AutomationConfig) {
    return request<ApiResponse<Record<string, unknown>>>('/automation/config', {
      method: 'POST',
      body: JSON.stringify(config),
    })
  }

  async testAutomationTask(taskId: string) {
    return request<ApiResponse<Record<string, unknown>>>(`/automation/test/${encodeURIComponent(taskId)}`, {
      method: 'POST',
    })
  }

  async getAutomationLogs(params?: { type?: string; status?: string; line_id?: string; start_date?: string; end_date?: string; q?: string; limit?: number; offset?: number }) {
    const query = new URLSearchParams()
    if (params?.type) query.append('type', params.type)
    if (params?.status) query.append('status', params.status)
    if (params?.line_id) query.append('line_id', params.line_id)
    if (params?.q) query.append('q', params.q)
    if (params?.start_date) query.append('start_date', params.start_date)
    if (params?.end_date) query.append('end_date', params.end_date)
    if (params?.limit) query.append('limit', params.limit.toString())
    if (params?.offset) query.append('offset', params.offset.toString())
    const queryStr = query.toString() ? `?${query.toString()}` : ''
    return request<ApiResponse<AutomationLogsResponse>>(`/automation/logs${queryStr}`)
  }

  async clearAutomationLogs(filters?: { type?: string; status?: string; line_id?: string; start_date?: string; end_date?: string }) {
    return request<ApiResponse<{ deleted: number }>>('/automation/logs/clear', {
      method: 'POST',
      body: JSON.stringify(filters ?? {}),
    })
  }
}

export const api = new SimAdminCurrentAPI()

export * from './types'
