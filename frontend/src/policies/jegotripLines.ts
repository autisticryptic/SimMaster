import type { AppAccountView, AppLoginAttempt, JegotripAccountView } from '../api/current'

export type JegotripLine = {
  key: string
  number: string
  summary?: JegotripAccountView
  receiver?: AppAccountView
  attempt?: AppLoginAttempt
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
  const both = receiver.incoming_message_ready && receiver.incoming_call_ready
  switch (receiver.phase) {
    case 'sdk_login_pending': return { label: '正在登录', stage: 0 }
    case 'sdk_logged_in': return { label: '已登录', stage: 1 }
    case 'hosting_pending': return { label: '正在注册托管', stage: 1 }
    case 'hosted': return { label: both ? '接收就绪' : '托管已注册', stage: both ? 3 : 2 }
    case 'stopping': return { label: '正在停止', stage: 0 }
    case 'authentication_failed': return { label: '认证失败', stage: 0 }
    case 'credential_expired': return { label: '认证已过期', stage: 0 }
    case 'disconnected': return { label: '连接断开', stage: 0 }
    case 'stopped': return { label: '已停止', stage: 0 }
    default: return { label: '等待状态更新', stage: 0 }
  }
}
