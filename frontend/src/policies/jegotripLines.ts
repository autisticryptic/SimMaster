import type { AppAccountView, AppLoginAttempt, HostedLineSettings, JegotripAccountView } from '../api/current'

export type JegotripLine = {
  key: string
  number: string
  summary?: JegotripAccountView
  receiver?: AppAccountView
  attempt?: AppLoginAttempt
}

export interface HostedSms { id: number; sender: string; content: string; time: string; received: boolean }

export function hostedSmsRows(data: unknown, lineId: string): HostedSms[] {
  if (!lineId || !Array.isArray(data)) throw new Error('Invalid SMS list')
  const rows: HostedSms[] = []
  const seen = new Set<number>()
  for (const item of data.slice(0, 20)) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue
    const row = item as Record<string, unknown>
    const { id, phone_number, content, timestamp, timestamp_source } = row
    if (row.line_id !== lineId || row.classification !== 'smgw_text' || row.transport !== 'app_voice' || row.direction !== 'incoming') continue
    if (typeof id !== 'number' || !Number.isSafeInteger(id) || id <= 0 || seen.has(id)) continue
    if (typeof phone_number !== 'string' || !phone_number.trim() || phone_number.length > 1024 || typeof content !== 'string' || content.length > 65536) continue
    if (typeof timestamp !== 'string' || !Number.isFinite(Date.parse(timestamp)) || (timestamp_source !== 'received' && timestamp_source !== 'sender')) continue
    seen.add(id)
    rows.push({ id, sender: phone_number, content, time: timestamp, received: timestamp_source === 'received' })
  }
  return rows
}

// Login and receiver IDs are separate namespaces. Never join using the masked
// number, the currently selected SIM, or the position in a response array.
export function jegotripLines(summaries: JegotripAccountView[], accounts: AppAccountView[], attempts: AppLoginAttempt[]): JegotripLine[] {
  const receivers = new Map(accounts.filter(a => a.provider_id === 'app_voice').map(a => [a.line_id, a]))
  const latest = [...attempts].sort((a, b) => b.updated_at - a.updated_at)
  const lines: JegotripLine[] = []
  for (const summary of summaries) {
    const receiver = summary.voice_line_id ? receivers.get(summary.voice_line_id) : undefined
    if (receiver) receivers.delete(receiver.line_id)
    const attempt = latest.find(a => a.account_id
      ? a.account_id === summary.account_id && (!a.line_id || a.line_id === summary.voice_line_id)
      : !!receiver && a.line_id === receiver.line_id)
    lines.push({ key: `account:${summary.account_id}`, number: summary.masked_number || summary.masked_login_name, summary, receiver, attempt })
  }
  for (const receiver of receivers.values()) {
    const attempt = latest.find(a => a.line_id === receiver.line_id)
    lines.push({ key: `receiver:${receiver.line_id}`, number: attempt?.masked_number || `线路 ${receiver.line_id.slice(-8)}`, receiver, attempt })
  }
  return lines
}

// A dated observation is not a live grant, a business switch or media readiness.
export function lastCheckLabels(check: HostedLineSettings['last_check']) {
  if (!check || !Number.isSafeInteger(check.observed_at) || check.observed_at <= 0 || check.observed_at > 253402300799) return
  let device: string
  switch (check.device) {
    case 'passed': device = '安全验证通过'; break
    case 'rejected': device = check.previously_passed === true ? '曾通过，上次安全验证失败（原因未确认）' : '安全验证失败，设备未获认可'; break
    case 'conflict': device = '验证结果不一致，无法确认'; break
    default: device = '未确认'
  }
  return {
    time: new Date(check.observed_at * 1000).toLocaleString(), device,
    hosting: check.hosting_enabled === true ? '已开启' : check.hosting_enabled === false ? '未开启' : '未确认',
    maintenance: check.maintenance === true,
  }
}

export function offlineSmsLabel(receiver: AppAccountView): string | undefined {
  if (receiver.phase !== 'hosted' || receiver.incoming_message_ready !== true || receiver.cleanup_error || receiver.reconnect_state === 'scheduled') return
  const sync = receiver.offline_progress
  if (!sync || typeof sync !== 'object' || !Object.hasOwn(sync, 'state') || !Object.hasOwn(sync, 'received_sms')) return
  const count = sync.received_sms
  if (!Number.isSafeInteger(count) || count < 0 || count > 0xffffffff) return
  switch (sync.state) {
    case 'disabled': return count === 0 ? '仅接收在线短信，未开启离线补收' : undefined
    case 'syncing': return `正在补收离线短信 · 本次连接已补收 ${count} 条`
    case 'waiting': return `等待服务端更新积压短信 · 本次连接已补收 ${count} 条`
    case 'caught_up': return count === 0 ? '离线短信已检查，暂无新增' : `离线短信已同步 · 本次连接补收 ${count} 条`
  }
}

export function rejectedInviteLabel(receiver: AppAccountView): string | undefined {
  if (receiver.phase !== 'hosted' || receiver.cleanup_error || receiver.reconnect_state === 'scheduled') return
  const event = receiver.rejected_invite
  if (!event || typeof event !== 'object' || !Object.hasOwn(event, 'reason') || !Object.hasOwn(event, 'received_at_unix_seconds')) return
  const seconds = event.received_at_unix_seconds
  if (!Number.isSafeInteger(seconds) || seconds <= 0 || seconds > 8640000000000) return
  let reason: string
  switch (event.reason) {
    case 'not_ready': reason = '当时来电接收器未就绪'; break
    case 'missing_offer': reason = '来电缺少音频参数'; break
    case 'invalid_offer': reason = '来电音频参数无效或冲突'; break
    case 'unsupported_audio': reason = '当前接听方式不支持来电的音频格式'; break
    case 'codec_mismatch': reason = '来电与线路允许的编码不匹配'; break
    case 'capacity': reason = '当时通话数量已达上限'; break
    default: return
  }
  return `来电未响铃 · ${new Date(seconds * 1000).toLocaleString()} · ${reason}`
}

export function incomingAnswerLabel(receiver: AppAccountView): string | undefined {
  if (receiver.phase !== 'hosted' || receiver.cleanup_error || receiver.reconnect_state === 'scheduled') return
  const count = receiver.active_call_count
  const usage = typeof count === 'number' && Number.isSafeInteger(count) && count >= 0
    ? count === 0 ? '线路空闲' : `线路占用中（${count} 路）` : '占用状态未知'
  switch (receiver.incoming_answer_path) {
    case 'not_configured': return '尚未配置来电接听，请检查通话控制和音频配置。'
    case 'trunk_pending': return 'Trunk 尚未就绪，请检查连接和分机绑定。'
    case 'trunk_degraded': return 'Trunk 连接异常，请检查接听端。'
    case 'external_rtp':
    case 'trunk_listening':
    case 'trunk_registered': {
      const path = receiver.incoming_answer_path === 'external_rtp' ? '需外部 RTP 接听端'
        : receiver.incoming_answer_path === 'trunk_listening' ? '静态 Trunk 已监听' : 'Trunk 已注册'
      return `${path} · ${receiver.incoming_call_ready === true ? usage : '来电接收器未就绪'}`
    }
    default: return undefined
  }
}

export function receiverNeedsLogin(receiver?: AppAccountView): boolean {
  if (!receiver || receiver.phase === 'credential_expired') return true
  if (!['authentication_failed', 'disconnected', 'stopped'].includes(receiver.phase)) return false
  return receiver.last_error === 'app_account_credential_expired' || receiver.last_error === 'app_account_authentication_rejected'
}

export function receiverStatus(receiver?: AppAccountView) {
  if (!receiver) return { label: '未关联接收器', stage: 0 }
  if (receiver.reconnect_state === 'scheduled') return { label: '等待自动重连', stage: 0 }
  if (receiver.reconnect_state === 'exhausted') return { label: '重连次数已用完', stage: 0 }
  if (receiver.reconnect_state === 'start_rejected') return { label: '重连未启动', stage: 0 }
  if (receiver.cleanup_error) return { label: '停止异常', stage: 0 }
  if (['authentication_failed', 'disconnected'].includes(receiver.phase)) {
    switch (receiver.last_error) {
      case 'app_account_authentication_rejected': return { label: 'SDK 登录被拒', stage: 0 }
      case 'app_account_sdk_response_invalid': return { label: 'SDK 登录响应异常', stage: 0 }
      case 'app_account_session_revoked': return { label: '接收会话已撤销', stage: 0 }
      case 'app_account_hosting_rejected': return { label: '托管注册被拒', stage: 1 }
      case 'app_account_sdk_reply_timeout': return { label: 'SDK 登录超时', stage: 0 }
      case 'app_account_hosting_reply_timeout': return { label: '托管注册超时', stage: 1 }
    }
  }
  const both = receiver.incoming_message_ready && receiver.incoming_call_ready
  switch (receiver.phase) {
    case 'sdk_login_pending': return { label: '正在登录', stage: 0 }
    case 'sdk_logged_in': return { label: '已登录', stage: 1 }
    case 'hosting_pending': return { label: '正在注册托管', stage: 1 }
    case 'hosted': {
      if (receiver.account_alive_state === 'retrying') return { label: '保活重试中', stage: 2 }
      return { label: both ? '接收就绪' : '托管已注册', stage: both ? 3 : 2 }
    }
    case 'stopping': return { label: '正在停止', stage: 0 }
    case 'authentication_failed': return { label: '接收未启动', stage: 0 }
    case 'credential_expired': return { label: 'SDK 凭据已过期', stage: 0 }
    case 'disconnected': return { label: '连接断开', stage: 0 }
    case 'stopped': return { label: '已停止', stage: 0 }
    default: return { label: '等待状态更新', stage: 0 }
  }
}
