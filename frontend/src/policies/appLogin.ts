import type { AppLoginAttempt, AppLoginInput, JegotripLoginInput, JegotripLoginIntent, JegotripTrustQueryObservation, JegotripDeviceSyncObservation, JegotripStartupFailure, JegotripCommunicationOperation } from '../api/current'
import { validCommunicationOperation, communicationWrites } from './communicationOps.ts'

export type AppLoginMode = 'account' | 'phone' | 'email'
export interface AppLoginDraft {
  mode: AppLoginMode
  username: string
  password: string
  country: string
  consent: boolean
  startReceiver: boolean
  intent?: JegotripLoginIntent
  deviceMode?: 'auto' | 'manual' | 'phone_app'
  deviceId?: string
  communicationOperation?: JegotripCommunicationOperation
  writeConsent?: boolean
  configurationRevision?: number
}

export function emptyAppLoginDraft(): AppLoginDraft {
  return { mode: 'phone', username: '', password: '', country: '86', consent: false, startReceiver: true, intent: 'enable_hosting', deviceMode: 'auto', deviceId: '' }
}

export function canSubmitAppLogin(draft: AppLoginDraft): boolean {
  const user = draft.username.trim()
  const byteLength = (value: string) => new TextEncoder().encode(value).length
  if (!draft.consent || !user || byteLength(user) > 254 || /\p{Cc}/u.test(user)
    || !draft.password || byteLength(draft.password) > 1024 || /\p{Cc}/u.test(draft.password)) return false
  if (draft.mode === 'email') return /^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(user)
  return draft.mode === 'account'
    || (draft.mode === 'phone' && /^\+?\d{1,4}$/.test(draft.country.trim()) && /^\d{1,20}$/.test(user))
}

export function appLoginInput(attemptId: string, draft: AppLoginDraft): AppLoginInput {
  if (!/^[a-f0-9]{32}$/.test(attemptId) || !canSubmitAppLogin(draft)) throw new Error('app_login_request_invalid')
  return {
    attempt_id: attemptId,
    username: draft.username.trim(),
    password: draft.password, // The native password path does NOT trim it.
    country_code: draft.mode === 'phone' ? draft.country.trim().replace(/^\+/, '') : null,
    enable_hosting: true,
    start_receiver: draft.startReceiver,
  }
}

export function validJegotripDeviceId(value: string): boolean {
  return /^[A-Za-z0-9_-]{8,64}$/.test(value.trim())
}

export function validPhoneAppUuid(value: string): boolean {
  return /^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$/.test(value.trim())
}

export function canSubmitJegotripLogin(draft: AppLoginDraft): boolean {
  const intent = draft.intent ?? 'enable_hosting'
  const deviceMode = draft.deviceMode ?? 'auto'
  const reusing = intent === 'reuse_hosting' || intent === 'enable_trusted_hosting'
  const localReceiver = intent === 'prepare_local_receiver'
  const communication = intent === 'communication'
  if (communication && (deviceMode !== 'phone_app' || draft.startReceiver || !validCommunicationOperation(draft.communicationOperation)
    || !Number.isSafeInteger(draft.configurationRevision) || (draft.configurationRevision ?? -1) < 0
    || (communicationWrites(draft.communicationOperation?.kind) && !draft.writeConsent))) return false
  return canSubmitAppLogin(draft)
    && (deviceMode === 'auto' || (deviceMode === 'manual' && validJegotripDeviceId(draft.deviceId ?? ''))
      || (deviceMode === 'phone_app' && validPhoneAppUuid(draft.deviceId ?? '')))
    && (!reusing || deviceMode === 'phone_app')
    && (!localReceiver || deviceMode === 'phone_app')
    && (deviceMode !== 'phone_app' || reusing || localReceiver || communication || intent === 'authenticate' || intent === 'check_device_trust')
    && (communication || reusing || localReceiver || intent === 'enable_hosting' || intent === 'attach_hosting'
      || ((intent === 'authenticate' || intent === 'check_device_trust') && !draft.startReceiver))
}

export function jegotripLoginInput(attemptId: string, draft: AppLoginDraft): JegotripLoginInput {
  if (!/^[a-f0-9]{32}$/.test(attemptId) || !canSubmitJegotripLogin(draft)) throw new Error('app_login_request_invalid')
  return {
    attempt_id: attemptId, username: draft.username.trim(), password: draft.password,
    country_code: draft.mode === 'phone' ? draft.country.trim().replace(/^\+/, '') : null,
    intent: draft.intent ?? 'enable_hosting', consent: draft.consent, start_receiver: draft.startReceiver,
    ...(draft.deviceMode === 'manual' || draft.deviceMode === 'phone_app' ? { device_id: (draft.deviceId ?? '').trim() } : {}),
    ...(draft.intent === 'communication' ? { communication_operation: draft.communicationOperation, write_consent: communicationWrites(draft.communicationOperation?.kind) && draft.writeConsent === true,
      expected_configuration_revision: draft.configurationRevision } : {}),
  }
}

const errors: Record<string, string> = {
  app_login_request_invalid: '请检查账号、密码、区号并确认授权。',
  app_login_deployment_missing: '后台尚未提供无忧行部署配置。',
  app_login_deployment_invalid: '后台部署配置无效；请检查原 App 与原生连接上下文。',
  app_login_unavailable: '后台登录功能尚未初始化或未取得数据库运行锁。',
  app_login_busy: '已有登录任务正在处理，请先查看任务结果。',
  app_login_attempt_exists: '该登录任务已存在，请查看原任务；不会重复提交开通。',
  app_login_attempt_limit: '登录任务记录已达上限，需要管理员检查。',
  app_login_account_limit: '无忧行账号摘要已达上限，需要管理员检查。',
  app_login_configuration_revision_conflict: '安装配置版本已变化，请重新读取后再保存。',
  app_login_migration_conflict: '新旧无忧行任务表同时有数据，迁移已保留原记录并停止，请管理员核对。',
  app_login_native_configuration_missing: '完整原生启动配置尚未就绪，未开启托管或启动无忧行；不会退回仅保存认证摘要。',
  app_login_verification_required: '服务要求额外安全验证，尚未开启接收；不会伪造验证通过。',
  app_login_existing_business_action_required: '服务要求处理既有业务状态；程序未自动关闭原托管或呼转。',
  app_login_migration_required: '该账号需要先完成原服务的账号迁移。',
  app_login_session_revoked: 'App 会话已被服务撤销，请确认其他设备登录情况。',
  app_login_service_maintenance: '无忧行服务当前维护中。',
  app_login_phone_binding_required: '账号没有返回可用的已绑定手机号码。',
  app_login_identity_mismatch: '返回的绑定号码与本次输入或该设备标识原绑定的号码不一致，已停止，未修改托管业务。',
  app_login_native_configuration_invalid: '原生接收配置不完整或不受支持，未提交业务开通。',
  app_login_account_creation_failed: '本地账号保存失败；请先核对任务中的远端业务结果。',
  app_login_receiver_start_failed: '账号已保存，接收器启动失败。请在对应线路的概览中查看原因。',
  app_login_line_conflict: '线路已关联、已变更或仍在运行。请刷新后在原线路操作。',
  app_login_receiver_device_check_missing: '本地接收准备需要已有设备查询端点；当前未配置，未请求电话资料或启动SDK。',
  app_login_communication_not_configured: '本次通信操作端点未配置；需要数据库安装配置，不会猜测地址。',
  app_login_communication_writes_disabled: '安装侧未批准业务写操作；未发送请求。',
  app_login_communication_unconfirmed: '请求已被接受但未确认原状态；不会自动重发或启动SDK。',
  app_login_communication_unresolved: '该原设备有尚未确认的业务写任务，只允许查询；请先核对原任务，不会换任务标识重放。',
  app_login_version_discovery_failed: '未能从 App Store 或官方页面取得版本号；请手工填写后保存。',
  app_login_device_identity_conflict: '该标识已分配或保留给另一身份，或与本账号现有标识不一致。请勿复用他人标识；更换现有标识请使用下方设备标识管理。',
  app_login_device_identity_revision_conflict: '设备标识已被其他操作修改，请刷新后再保存。',
  app_login_device_identity_not_found: '设备标识已不存在，请刷新列表。',
  app_login_device_identity_limit: '设备标识或历史保留记录已达上限，请管理员核对；不会覆盖旧绑定。',
  app_login_device_identity_in_use: '有登录任务、接收器或未完成的清理正在使用该标识，请等待任务结束并停止接收器后再修改。',
  app_login_device_untrusted: '本次未取得该原 UUID 的明确服务器认可，或服务端拒绝本机（506）；生成或更换设备标识不等于通过一键验证。已停止，未自动申请新授信。',
  app_login_business_not_enabled: '服务端显示该号码尚未开启托管。请在无忧行 App 核对绑定号码和托管状态；本机未更改托管或呼转。',
  app_login_device_sync_context_missing: '已配置设备同步，但缺少本次 user-info.accountid 或受支持的本人手机报告资料；未猜测字段或申请新授信，请检查安装配置。',
  app_login_business_unconfirmed: '开通请求已被接受，但未确认业务状态；未启动接收器。',
  app_login_rate_limited: '服务请求过于频繁，请勿自动重复登录。',
  app_login_server_rejected: '无忧行服务拒绝了本次请求。',
  app_login_transport_failed: '连接未完成，请核对任务结果，避免重复开通。',
  app_login_response_invalid: '服务响应与已支持的协议不匹配，已停止。',
  app_login_storage_failed: '任务状态存储失败；不要据此重复开通，请先检查后台。',
  app_login_interrupted: '任务被中断；已发出的业务请求可能仍有效，不会自动重放。',
  app_login_timeout: '任务超时，请先核对业务结果，不会自动重放开通。',
  app_login_shutting_down: '后台正在退出，未接受新的登录。',
  app_account_runtime_owner_unconfirmed: '原运行归属或清理尚未确认，不能强制接管。',
  app_account_alive_outage: '独立保活通道持续离线，接收器已停止。',
  app_account_alive_unavailable: '独立保活通道不可用，请检查服务返回的地址和安装配置。',
  app_account_authentication_rejected: '无忧行拒绝了接收器登录，请核对账号认证状态。',
  app_account_sdk_response_invalid: 'SDK 登录响应未通过检查，已暂停接收。这不代表账号密码错误。',
  app_account_hosting_rejected: '无忧行拒绝了托管注册，请核对托管业务状态。',
  app_account_credential_expired: 'SDK 接收凭据已过期，请重新登录账号。这不代表设备授信已过期。',
  app_account_disconnected: '接收器与无忧行的连接已断开。',
  app_account_backend_unavailable: '接收服务暂时不可用，请检查连接和安装配置。',
  app_account_operation_timeout: '接收器操作超时，请查看最新连接状态。',
  app_account_sdk_reply_timeout: '等待 SDK 登录回执超时，请检查网络连接。',
  app_account_hosting_reply_timeout: 'SDK 登录已通过，等待托管注册回执超时。',
  app_account_offline_stream_unsupported: '离线短信格式暂不支持，已隔离本页，补收位置保持不变。',
  app_account_offline_cursor_conflict: '服务端与本地补收位置不一致，已停止补收。',
  app_account_offline_no_progress: '服务端返回了重复的积压页，已停止连续取件。',
  app_account_offline_page_unmatched: '离线短信与当前取件请求不匹配，已停止接收。',
  app_account_offline_binding_missing: '离线补收缺少当前线路的接收配置。',
  app_account_offline_submission_failed: '离线短信取件请求未确认，请检查连接状态。',
  app_account_offline_hint_reply_failed: '积压短信提示的回执未确认，请检查连接状态。',
  app_account_inbox_full: '托管收件箱已达到容量限制，接收已暂停。',
  app_account_inbox_storage_failed: '托管收件箱写入失败，请检查设备存储。',
  app_account_sms_storage_failed: '短信写入失败，请检查设备存储。',
  app_account_cleanup_unconfirmed: '原连接尚未确认释放，请先停止接收。',
  app_account_session_revoked: '无忧行服务器已撤销本次接收会话，可能有其他设备登录；已停止，不会自动重连争抢，请先核对本人手机。',
  app_account_revision_conflict: '账号配置版本已变化，请刷新后再操作。',
}
export function appLoginError(error: unknown): string {
  const text = error instanceof Error ? error.message : typeof error === 'string' ? error : ''
  for (const [code, message] of Object.entries(errors)) if (text.includes(code)) return message
  // Never echo an unrecognized service error, URL, password or token.
  return '请求结果尚未确认，请查看后台任务与账号状态，避免重复开通。'
}
export function appBusinessLabel(state: string): string {
  return ({ not_requested: '未提交开通', request_uncertain: '开通结果不确定', accepted_unconfirmed: '服务已接受，状态待确认',
    enabled: '业务已确认开启', already_enabled: '业务原已开启', rejected: '开通请求被拒绝' } as Record<string, string>)[state] ?? '业务状态未知'
}
export function appLoginPhase(phase: string): string {
  return ({ queued: '已入队', authenticating: '登录 App 账号', reading_bound_number: '核对绑定号码', fetching_credentials: '后台取得通话凭据',
    saving_app_account: '保存最近 App 认证摘要', checking_device_trust: '查询该 UUID 的服务器授信状态', syncing_device: '同步已明确配置的本人手机设备资料',
    checking_business: '查询托管业务', enabling_business: '提交开通请求', confirming_business: '确认业务状态', creating_account: '保存独立账号',
    communication_request: '执行本次通信操作', communication_confirm: '读回本次通信状态',
    starting_receiver: '提交接收器启动', completed: '登录配置任务完成', failed: '任务失败', interrupted: '任务中断' } as Record<string, string>)[phase] ?? '未知任务状态'
}
export function appLoginNeedsPolling(attempt: AppLoginAttempt): boolean { return !attempt.completed && !attempt.error }

export function deviceTrustQueryLabel(observation: JegotripTrustQueryObservation): string {
  if (observation.state === 'not_configured') return '查询端点未配置，状态未知'
  if (observation.state === 'not_requested') return '本次复用流程未请求此端点'
  if (observation.state === 'failed') return `查询失败：${appLoginError(observation.error)}`
  if (observation.state !== 'observed') return '状态未知'
  if (observation.authentication_code === 1) return '服务器本次返回 1（认可该设备）'
  if (observation.authentication_code === 2) return '服务器本次返回 2（未认可该设备）'
  return '服务器未返回已支持的明确授信结论'
}

export function callForwardingQueryLabel(observation: JegotripTrustQueryObservation): string {
  if (observation.state !== 'observed') return deviceTrustQueryLabel(observation)
  const code = observation.authentication_code
  if (typeof code !== 'number' || !Number.isInteger(code) || code < 0 || code > 999999) return '接口未返回规范状态码；不推断SDK状态'
  return `接口本次返回 ${code}（独立呼转业务观察，不是本地SDK注册结果）`
}

export function localReceiverTaskLabel(attempt: AppLoginAttempt): string {
  if (attempt.error) return appLoginError(attempt.error)
  if (!attempt.completed) return appLoginPhase(attempt.phase)
  return attempt.line_id ? '本地接收账号已准备；SDK与收件状态请查看独立账号' : '本地接收任务已结束，未建立接收账号'
}

export function accountAliveLabel(value: unknown): string {
  const labels: Record<string, string> = {
    absent: '未返回独立通道', disabled: '独立通道已禁用', unsupported: '未配置受支持的独立通道',
    starting: '独立通道准备中', registering: '等待独立注册回复', registered: '独立注册已确认（旧式stcp，非TLS）',
    retrying: '独立注册失败，按原退避等待', blocked: '未批准旧式stcp传输，未连接', unapproved: '返回的独立端点未获准，未连接',
    session_invalid: '本次原生会话已失效', stopped: '独立通道已停止',
  }
  const label = typeof value === 'string' && Object.prototype.hasOwnProperty.call(labels, value) ? labels[value] : '独立通道状态未知'
  return `${label}；不代表短信、来电或媒体就绪`
}

export function startupFailureLabel(failure: unknown): string {
  const fields = typeof failure === 'object' && failure !== null ? failure as Partial<JegotripStartupFailure> : {}
  const own = (values: Record<string, string>, key: unknown) => typeof key === 'string' && Object.prototype.hasOwnProperty.call(values, key) ? values[key] : undefined
  const phase = own({ bootstrap: 'Bootstrap', account: '账号连接' }, fields.phase) ?? '来源未知'
  const stage = own({ preparation: '准备参数', attempt: '启动流程（具体阶段未确认）', router_connect: 'Router TCP/DNS', router_tls: 'Router TLS', router_control: 'Router控制',
    router_io: 'Router收发', logical_channel: '逻辑通道', common_framing: 'Common封装', app_config: '获取初始配置', sdk_login: 'SDK 登录' }, fields.stage) ?? '阶段未知'
  const reasons: Record<string, string> = {
    jegotrip_login_rpc_error: '登录服务返回错误，已暂停接收', jegotrip_login_declined: '服务端未接受本次登录，请在官方 App 核对账号与托管状态',
    jegotrip_login_fields_invalid: '响应缺少有效的账号或会话信息', jegotrip_login_malformed: '登录响应格式不兼容',
    jegotrip_login_server_changed: '返回的账号服务与当前连接不一致，未切换服务', jegotrip_login_state_mismatch: '响应与当前登录状态不匹配',
    jegotrip_config_entry_invalid: '初始配置入口无效', jegotrip_config_submit_failed: '初始配置请求未能提交',
    jegotrip_config_response_closed: '收到配置回执前通道已关闭', jegotrip_config_response_invalid: '服务端未接受请求或配置回执无效',
    jegotrip_config_rpc_error: '初始配置服务返回错误', jegotrip_config_declined: '服务端拒绝下发初始配置',
    jegotrip_config_entry_missing: '配置回执缺少账号入口', jegotrip_config_malformed: '配置回执格式不兼容',
    jegotrip_config_event_invalid: '配置回执与当前请求不匹配', jegotrip_config_handoff_failed: '无法将初始配置交给账号连接',
    jegotrip_provision_scope_invalid: '初始配置已不属于当前连接', jegotrip_provision_configuration_invalid: '无法读取服务端返回的配置',
    jegotrip_provision_reference_unsupported: '暂不支持返回的账号入口格式', jegotrip_provision_property_missing: '服务端配置缺少必需字段',
    jegotrip_provision_property_invalid: '服务端配置字段无效', jegotrip_provision_resource_limit: '服务端配置超过大小上限',
    jegotrip_tls_handshake_failed: 'TLS握手或证书验证失败', jegotrip_tls_deadline_expired: 'TLS截止时间已到',
    jegotrip_tls_closed: 'TLS连接已关闭', jegotrip_connector_io_failed: '连接I/O失败', jegotrip_connector_timeout: '连接超时',
    jegotrip_router_control_rejected: 'Router拒绝连接', jegotrip_router_control_protocol_failed: 'Router控制响应无效',
    jegotrip_router_assignment_rpc_error: 'Router 地址分配请求返回服务错误',
    jegotrip_router_assignment_declined: 'Router 拒绝分配地址',
    jegotrip_router_assignment_reason: 'Router 的地址分配回执包含错误说明',
    jegotrip_router_assignment_invalid: 'Router 返回的路由或节点编号为零',
    jegotrip_router_assignment_hint_rejected: 'Router 返回的路由提示无效或不在已配置范围内，已停止连接',
    jegotrip_router_assignment_declined_again: 'Router 指定的备用节点仍拒绝分配地址，已停止连接',
    jegotrip_router_control_timeout: 'Router控制超时', jegotrip_router_io_failed: 'Router收发失败', jegotrip_router_timeout: 'Router超时',
    jegotrip_logical_channel_timeout: '逻辑通道超时', jegotrip_logical_channel_session_failed: '逻辑通道建立失败',
    jegotrip_channel_peer_reset: '对端重置了逻辑通道', jegotrip_channel_packet_invalid: '逻辑通道的数据包或确认序号无效',
    jegotrip_channel_packet_unsupported: '逻辑通道返回了暂不支持的数据包', jegotrip_channel_window_invalid: '数据包超出逻辑通道接收窗口',
    jegotrip_logical_channel_closed: '逻辑通道已关闭', jegotrip_common_peer_release: '对端主动释放了通道',
    jegotrip_common_compression_invalid: '响应解压失败', jegotrip_common_fragment_invalid: '响应分片不完整或顺序错误',
    jegotrip_common_startup_closed: '响应通道已关闭', jegotrip_common_startup_timeout: '等待完整响应超时',
    jegotrip_common_startup_channel_failed: '响应通道异常', jegotrip_common_batch_invalid: '批量响应格式无效',
    jegotrip_transport_too_large: '传输记录过大', jegotrip_transport_truncated: '传输记录被截断',
    jegotrip_transport_packet_invalid: '传输记录无效', jegotrip_transport_fragment_invalid: '传输记录分片无效',
    jegotrip_transport_kind_unsupported: '不支持的传输记录类型', jegotrip_transport_compression_unsupported: '不支持的压缩格式',
    jegotrip_transport_route_unsupported: '不支持的传输路由', jegotrip_transport_closed: '传输通道已关闭',
    jegotrip_rpc_arguments_too_large: '响应超过大小限制', jegotrip_rpc_truncated: '响应被截断',
    jegotrip_rpc_stream_unsupported: '不支持的响应流格式', jegotrip_rpc_version_unsupported: '不支持的响应版本',
    jegotrip_rpc_duplicate_key: '响应包含重复字段', jegotrip_rpc_call_id_invalid: '响应请求编号无效',
    jegotrip_rpc_field_invalid: '响应字段无效', jegotrip_rpc_remote_failure: '远端服务返回错误', jegotrip_rpc_trailing_data: '响应尾部有多余数据',
    jegotrip_common_startup_packet_failed: 'Common封装无效', jegotrip_common_startup_control_failed: 'Common控制失败',
    jegotrip_startup_scope_invalid: '原连接归属已失效', jegotrip_startup_configuration_invalid: '准备参数无效',
    jegotrip_startup_closed: '原连接已关闭', jegotrip_startup_cancelled: '原连接准备已取消', jegotrip_startup_timeout: '准备超时',
  }
  return `${phase} / ${stage}：${own(reasons, fields.code) ?? '未识别的原生启动错误'}（仅失败阶段观察，不恢复连接或就绪）`
}

export function startupTlsDetailLabel(failure: unknown, detail: unknown): string {
  if (typeof failure !== 'object' || failure === null || typeof detail !== 'object' || detail === null) return ''
  const base = failure as Record<string, unknown>; const data = detail as Record<string, unknown>
  if (!['phase', 'stage', 'code'].every((key) => Object.hasOwn(base, key)) || !['phase', 'reason'].every((key) => Object.hasOwn(data, key))) return ''
  if ((base.phase !== 'bootstrap' && base.phase !== 'account') || base.phase !== data.phase || base.stage !== 'router_tls' || base.code !== 'jegotrip_tls_handshake_failed' || typeof data.reason !== 'string') return ''
  const labels: Record<string, string> = {
    malformed_record: 'TLS记录格式无效', read_failed: 'TLS读取失败', no_peer_chain: '对端未提供验证链', name_mismatch: '验证名称不匹配', exact_name_missing: '缺少要求的精确SAN名称',
    unknown_issuer: '信任链发行方未知', expired: '验证时间晚于有效期', not_yet_valid: '验证时间早于有效期', revoked: '验证链已撤销', bad_encoding: '验证链编码无效',
    bad_signature: '签名校验失败', unsupported_signature: '签名算法不受支持', invalid_purpose: '验证用途不匹配', invalid_chain: '验证链无效', no_protocol_version: '协议版本不兼容',
    no_cipher_suite: '没有兼容加密套件', peer_alert: '对端返回TLS告警', peer_protocol: '对端协议无效', decryption_failed: 'TLS解密失败', protocol_other: '其它TLS协议失败',
  }
  if (!Object.hasOwn(labels, data.reason)) return ''
  return `${labels[data.reason]}；仅本次失败分类，不授信、不恢复连接或就绪`
}

export function startupConnectDetailLabel(failure: unknown, detail: unknown): string {
  if (typeof failure !== 'object' || failure === null || typeof detail !== 'object' || detail === null) return ''
  const base = failure as Record<string, unknown>; const data = detail as Record<string, unknown>
  if (!['phase', 'stage', 'code'].every((key) => Object.hasOwn(base, key)) || !['phase', 'step'].every((key) => Object.hasOwn(data, key))) return ''
  if ((base.phase !== 'bootstrap' && base.phase !== 'account') || base.phase !== data.phase || base.stage !== 'router_connect' || base.code !== 'jegotrip_connector_timeout' || typeof data.step !== 'string') return ''
  const labels: Record<string, string> = { dns: 'DNS准备或解析时限到达', tcp: 'TCP连接时限到达' }
  if (!Object.hasOwn(labels, data.step)) return ''
  return `${labels[data.step]}；仅本次超时步骤，不授信、不延长时限、不重试或恢复就绪`
}

export function deviceSyncLabel(observation: JegotripDeviceSyncObservation): string {
  if (observation.state === 'not_configured') return '未配置本人手机报告，未发送'
  if (observation.state === 'not_requested') return '本次未发送设备报告'
  if (observation.state === 'accepted') return '服务器已接受本次设备报告（不是授信或收件成功）'
  if (observation.state === 'rejected') return `报告被拒绝：${appLoginError(observation.error)}`
  return '设备报告结果不确定，不会自动重放'
}
