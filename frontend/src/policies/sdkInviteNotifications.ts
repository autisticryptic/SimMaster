// Line-scoped call observations. Never render raw native IDs, tokens, remote
// addresses, SDP, or error strings returned by the server.
const consumed = '原 SDK Invite 已消费并持久保存；不代表渠道送达、来电已接听或媒体就绪'
const absent = '未观察到原 SDK Invite 的已消费记录；不推断设备授信或接收成功'
const unknown = '邀请消费状态未知；不反射服务原值，也不自动重发或重新登录'
export function sdkInviteLabel(value: unknown): string {
  if (value === 'consumed') return consumed
  if (value === undefined || value === null) return absent
  return unknown
}
export interface HostedIncomingCall {
  id: string
  phase: 'ringing' | 'accepting' | 'connected'
  localPort?: number
  codecs: string[]
}
export interface SdkInviteRow { historyId: number; label: string; phase: string; active: boolean; traffic?: string; failure?: string; outboundId?: string; incoming?: HostedIncomingCall }

// Only project the local listen port and recognised payloads from the relay's
// offer. Never prefill an answer from that offer or display raw session data.
function incomingCall(call: Record<string, unknown>): HostedIncomingCall | undefined {
  if (!Object.hasOwn(call, 'peer_source') || call.peer_source !== 'native_invitation_peer'
    || !Object.hasOwn(call, 'id') || typeof call.id !== 'string' || !/^[0-9a-f]{32}$/.test(call.id)
    || !Object.hasOwn(call, 'phase') || !Object.hasOwn(call, 'media_active') || typeof call.media_active !== 'boolean') return
  const { id, phase } = call
  if (phase !== 'ringing' && phase !== 'accepting' && phase !== 'connected') return
  if (phase !== 'connected' && call.media_active) return
  const result: HostedIncomingCall = { id, phase, codecs: [] }
  if (!Object.hasOwn(call, 'sdp') || typeof call.sdp !== 'string' || call.sdp.length > 16384) return result
  const lines = call.sdp.split('\r\n')
  const media = lines.filter(line => line.startsWith('m='))
  const audio = media.length === 1 && /^m=audio (\d{1,5}) RTP\/AVP ((?:\d{1,3} ){0,19}\d{1,3})$/.exec(media[0])
  if (!audio || !Number(audio[1]) || Number(audio[1]) > 65535 || !lines.includes('a=rtcp-mux')) return result
  result.localPort = Number(audio[1])
  const payloads = audio[2].split(' ')
  for (const line of lines) {
    const codec = /^a=rtpmap:(\d{1,3}) (PCMA|PCMU|G729|AMR|AMR-WB|EVS|opus)\/(8000|16000|48000)(?:\/[12])?$/.exec(line)
    if (codec && Number(codec[1]) <= 127 && payloads.includes(codec[1]) && result.codecs.length < 16) {
      result.codecs.push(`${codec[2]} (PT ${codec[1]})`)
    }
  }
  return result
}

// Preview only the destination the operator entered. Reject ambiguous routing
// before submission. Codec, endpoint and call ownership checks stay server-side.
export function hostedAudioAnswer(text: string) {
  if (!text || text.length > 16384 || text.includes('\0')) return
  const body = text.replace(/\r?\n/g, '\r\n').trimEnd() + '\r\n'
  if (!body.startsWith('v=0\r\n') || new TextEncoder().encode(body).length > 16384) return
  const lines = body.split('\r\n')
  const media = lines.filter(line => line.startsWith('m='))
  const targets = lines.filter(line => line.startsWith('c='))
  if (media.length !== 1 || targets.length !== 1 || !lines.includes('a=rtcp-mux')) return
  const audio = /^m=audio (\d{1,5}) RTP\/AVP \d{1,3}(?: \d{1,3})*$/.exec(media[0])
  const target = /^c=IN (IP4|IP6) ([0-9a-fA-F:.]{2,45})$/.exec(targets[0])
  if (!audio || !target || !Number(audio[1]) || Number(audio[1]) > 65535) return
  const host = target[2]
  if (target[1] === 'IP4') {
    const parts = host.split('.')
    if (parts.length !== 4 || parts.some(part => !/^(0|[1-9]\d{0,2})$/.test(part) || Number(part) > 255)
      || Number(parts[0]) === 0 || Number(parts[0]) >= 224) return
  } else {
    if (!host.includes(':') || /^ff/i.test(host) || /^[0:]+$/.test(host)) return
    if (!URL.canParse(`http://[${host}]/`)) return
  }
  return { body, destination: `${target[1] === 'IP4' ? host : `[${host}]`}:${Number(audio[1])}` }
}
function callFailure(entry: Record<string, unknown>): string | undefined {
  if (!Object.hasOwn(entry, 'last_error') || !Object.hasOwn(entry, 'phase')) return
  if (entry.phase !== 'ended' && entry.phase !== 'failed') return
  switch (entry.last_error) {
    case 'jegotrip_media_virtual_route': return '来电需要虚拟媒体路由，请核对 ContentDirect 配置。'
    case 'jegotrip_media_direct_rejected': return 'ContentDirect 拒绝了第二次媒体握手。'
    case 'jegotrip_media_endpoint_rejected': return '媒体端点拒绝了连接。'
    case 'jegotrip_media_property_missing': return '服务端未返回完整的媒体路由信息。'
    case 'jegotrip_media_reference_unsupported': return '媒体地址格式或目标与线路配置不匹配。'
    case 'jegotrip_media_configuration_invalid': return '音频协商失败，请核对媒体和接听端配置。'
    case 'jegotrip_media_protocol_invalid': return '媒体协议校验失败。'
    case 'jegotrip_media_deadline_expired': return '媒体连接超时。'
    case 'jegotrip_media_io_failed': return '媒体传输中断。'
    case 'jegotrip_media_interrupted': return '通话中音频连接意外断开。'
    case 'app_account_call_rejected': return '服务端拒绝了通话请求。'
    case 'app_account_call_timeout': return '通话请求超时。'
    case 'app_account_call_unanswered': return '响铃超过 120 秒无人接听，已结束本地来电。'
    case 'app_account_outbound_unanswered': return '对方超过 120 秒未接听，已结束外呼。'
    case 'app_account_call_release_failed': return '服务端未确认通话已释放。'
    default: return
  }
}
function sequenceNotice(value: unknown, direction: string, packets: number): string | undefined {
  if (packets < 2 || !value || typeof value !== 'object' || Array.isArray(value)) return
  const stats = value as Record<string, unknown>
  const fields = ['gaps', 'late_or_duplicate', 'source_changes'] as const
  if (!fields.every(key => Object.hasOwn(stats, key))) return
  const { gaps, late_or_duplicate: late, source_changes: changes } = stats
  if (typeof gaps !== 'number' || typeof late !== 'number' || typeof changes !== 'number'
    || ![gaps, late, changes].every(n => Number.isSafeInteger(n) && n >= 0)
    || late + changes >= packets || gaps > (packets - 1 - late - changes) * 32766) return
  const issues = [gaps && `序号缺口 ${gaps}`, late && `乱序或重复 ${late}`, changes && `音源切换 ${changes}`].filter(Boolean)
  if (issues.length) return `${direction}：${issues.join('，')}`
}

function callTraffic(entry: Record<string, unknown>): string | undefined {
  if (!Object.hasOwn(entry, 'phase') || !Object.hasOwn(entry, 'media_active')) return
  const ended = entry.phase === 'ended' && entry.media_active === false
  if (!ended && (entry.phase !== 'connected' || entry.media_active !== true)) return
  if (!Object.hasOwn(entry, 'rtp_uplink_packets') || !Object.hasOwn(entry, 'rtp_downlink_packets')) return
  const up = entry.rtp_uplink_packets, down = entry.rtp_downlink_packets
  if (typeof up !== 'number' || typeof down !== 'number' || !Number.isSafeInteger(up) || !Number.isSafeInteger(down) || up < 0 || down < 0) return
  if (ended && !up && !down) return
  const direction = up && down ? '双向' : up ? '仅上行' : down ? '仅下行' : '暂无数据'
  const totals = `${ended ? '最终' : '本次'} RTP 转发 · ${direction}（上行 ${up} 包，下行 ${down} 包）`
  const data = entry.rtp_quality
  if (!Object.hasOwn(entry, 'rtp_quality') || !data || typeof data !== 'object' || Array.isArray(data)) return totals
  const quality = data as Record<string, unknown>
  const issues = [Object.hasOwn(quality, 'uplink') && sequenceNotice(quality.uplink, '上行', up),
    Object.hasOwn(quality, 'downlink') && sequenceNotice(quality.downlink, '下行', down)].filter(Boolean)
  return issues.length ? `${totals} · ${issues.join('；')}` : totals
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
    case 'ended': return { active: false, phase: Object.hasOwn(entry, 'answered_elsewhere') && entry.answered_elsewhere === true ? '其他设备已接听' : '已结束' }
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
    const outbound = Object.hasOwn(call, 'peer_source') && call.peer_source === 'outbound_target'
    const status = callPhase(call)
    if (outbound && Object.hasOwn(call, 'phase')) {
      if (call.phase === 'dialing') { status.phase = '外呼中 · 等待对方接听'; status.active = true }
      if (call.phase === 'accepting') status.phase = '对方已接听 · 正在建立音频连接'
    }
    const outboundId = outbound && status.active && call.phase !== 'ending' && Object.hasOwn(call, 'id') && typeof call.id === 'string'
      && /^[0-9a-f]{32}$/.test(call.id) ? call.id : undefined
    seen.add(id); rows.push({ historyId: id, label: outbound ? '本线路外呼' : sdkInviteLabel(state), ...status, outboundId, incoming: incomingCall(call), traffic: callTraffic(call), failure: callFailure(call) })
  }
  // The server stores calls by opaque ID. Show live calls before history.
  return rows.sort((a, b) => Number(b.active) - Number(a.active) || Number(!!b.phase) - Number(!!a.phase)
    || (a.phase ? b.historyId - a.historyId : 0)).slice(0, 16)
}
