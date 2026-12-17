// Local original-Invite consumption metadata only. Never a channel/answer/
// media/hosting/device-trust grant and never a raw native ID/token/peer display.
const consumed = '原 SDK Invite 已消费并持久保存；不代表渠道送达、来电已接听或媒体就绪'
const absent = '未观察到原 SDK Invite 的已消费记录；不推断设备授信或接收成功'
const unknown = '邀请消费状态未知；不反射服务原值，也不自动重发或重新登录'
export function sdkInviteLabel(value: unknown): string {
  if (value === 'consumed') return consumed
  if (value === undefined || value === null) return absent
  return unknown
}
export interface SdkInviteRow { historyId: number; label: string; phase: string; active: boolean; traffic?: string }
function callTraffic(entry: Record<string, unknown>): string | undefined {
  if (!Object.hasOwn(entry, 'phase') || entry.phase !== 'connected' || !Object.hasOwn(entry, 'media_active') || entry.media_active !== true) return
  if (!Object.hasOwn(entry, 'rtp_uplink_packets') || !Object.hasOwn(entry, 'rtp_downlink_packets')) return
  const up = entry.rtp_uplink_packets, down = entry.rtp_downlink_packets
  if (typeof up !== 'number' || typeof down !== 'number' || !Number.isSafeInteger(up) || !Number.isSafeInteger(down) || up < 0 || down < 0) return
  const direction = up && down ? '双向' : up ? '仅上行' : down ? '仅下行' : '暂无数据'
  return `本次 RTP 转发 · ${direction}（上行 ${up} 包，下行 ${down} 包）`
}
function callPhase(entry: Record<string, unknown>): Pick<SdkInviteRow, 'phase' | 'active'> {
  const unknownPhase = { phase: '', active: false }
  if (!Object.hasOwn(entry, 'phase')) return unknownPhase
  switch (entry.phase) {
    case 'checking': return { active: true, phase: '正在确认来电' }
    case 'ringing': return { active: true, phase: '来电响铃中' }
    case 'accepting': return { active: true, phase: '正在接听' }
    case 'connected': return { active: true, phase: Object.hasOwn(entry, 'media_active') && entry.media_active === true ? '已接通 · 媒体已启动' : '已接通 · 媒体未确认' }
    case 'ending': return { active: true, phase: '正在结束' }
    case 'ended': return { active: false, phase: '已结束' }
    case 'failed': return { active: false, phase: '通话失败' }
    default: return unknownPhase
  }
}
export function sdkInviteRows(value: unknown): SdkInviteRow[] {
  if (!Array.isArray(value)) return []
  const rows: SdkInviteRow[] = []; const seen = new Set<number>()
  for (const entry of value.slice(0, 128)) {
    if (typeof entry !== 'object' || entry === null || Array.isArray(entry) || !Object.prototype.hasOwnProperty.call(entry, 'history_id')) continue
    const id: unknown = (entry as Record<string, unknown>).history_id
    if (typeof id !== 'number' || !Number.isSafeInteger(id) || id <= 0 || seen.has(id)) continue
    const state = Object.prototype.hasOwnProperty.call(entry, 'sdk_invite_notification') ? (entry as Record<string, unknown>).sdk_invite_notification : undefined
    const call = entry as Record<string, unknown>
    seen.add(id); rows.push({ historyId: id, label: sdkInviteLabel(state), ...callPhase(call), traffic: callTraffic(call) })
  }
  // The server stores calls by opaque ID. Show live calls before history.
  return rows.sort((a, b) => Number(b.active) - Number(a.active) || Number(!!b.phase) - Number(!!a.phase)
    || (a.phase ? b.historyId - a.historyId : 0)).slice(0, 16)
}
