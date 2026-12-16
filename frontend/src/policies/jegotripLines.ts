import type { AppAccountView, AppLoginAttempt, JegotripAccountView } from '../api/current'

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
    const attempt = latest.find(a => a.account_id === summary.account_id ||
      (!a.account_id && !!receiver && a.line_id === receiver.line_id))
    lines.push({ key: `account:${summary.account_id}`, number: summary.masked_number || summary.masked_login_name, summary, receiver, attempt })
  }
  for (const receiver of receivers.values()) {
    const attempt = latest.find(a => a.line_id === receiver.line_id)
    lines.push({ key: `receiver:${receiver.line_id}`, number: attempt?.masked_number || `线路 ${receiver.line_id.slice(-8)}`, receiver, attempt })
  }
  return lines
}

export function receiverStatus(receiver?: AppAccountView) {
  if (!receiver) return { label: '未关联接收器', stage: 0 }
  if (receiver.reconnect_state === 'scheduled') return { label: '等待自动重连', stage: 0 }
  if (receiver.reconnect_state === 'exhausted') return { label: '重连次数已用完', stage: 0 }
  if (receiver.reconnect_state === 'start_rejected') return { label: '重连未启动', stage: 0 }
  if (receiver.cleanup_error) return { label: '停止异常', stage: 0 }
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
    case 'authentication_failed': return { label: '认证失败', stage: 0 }
    case 'credential_expired': return { label: '认证已过期', stage: 0 }
    case 'disconnected': return { label: '连接断开', stage: 0 }
    case 'stopped': return { label: '已停止', stage: 0 }
    default: return { label: '等待状态更新', stage: 0 }
  }
}
