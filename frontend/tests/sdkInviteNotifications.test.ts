import test from 'node:test'
import assert from 'node:assert/strict'
import { hostedAudioAnswer, sdkInviteLabel, sdkInviteRows } from '../src/policies/sdkInviteNotifications.ts'
void test('only a current inbound call can be answered, no raw offer data is projected', () => {
  const sdp = 'v=0\r\no=private-identity 19 1 IN IP4 192.0.2.1\r\nc=IN IP4 192.0.2.1\r\nm=audio 4900 RTP/AVP 8 18 101\r\na=rtpmap:8 PCMA/8000\r\na=rtpmap:18 G729/8000\r\na=rtpmap:101 telephone-event/8000\r\na=rtcp-mux\r\n'
  const call = { history_id: 17, id: '2'.repeat(32), phase: 'ringing', peer_source: 'native_invitation_peer', media_active: false, sdp }
  const [row] = sdkInviteRows([call])
  assert.deepEqual(row.incoming, { id: call.id, phase: 'ringing', localPort: 4900, codecs: ['PCMA (PT 8)', 'G729 (PT 18)'] })
  assert.doesNotMatch(JSON.stringify(row), /private-identity|192\.0\.2\.1|telephone-event/)
  assert.equal(row.outboundId, undefined)
  for (const invalid of [{ ...call, id: '../bad' }, { ...call, media_active: true }, { ...call, phase: 'ended' },
    { ...call, peer_source: 'outbound_target' }, { ...call, phase: 'checking' }, { ...call, phase: 'ending' },
    Object.assign(Object.create({ peer_source: call.peer_source }), { id: call.id, history_id: 3, phase: 'ringing', media_active: false })]) {
    assert.equal(sdkInviteRows([invalid])[0].incoming, undefined)
  }
})
void test('operator-provided RTP answer is bounded and previews one explicit audio destination', () => {
  const sdp = 'v=0\nc=IN IP4 192.0.2.2\nm=audio 5000 RTP/AVP 8\na=rtcp-mux'
  const answer = hostedAudioAnswer(sdp)
  assert.equal(answer?.destination, '192.0.2.2:5000')
  assert.equal(answer?.body, sdp.replaceAll('\n', '\r\n') + '\r\n')
  assert.equal(hostedAudioAnswer(sdp.replace('IP4 192.0.2.2', 'IP6 2001:db8::1'))?.destination, '[2001:db8::1]:5000')
  for (const invalid of ['', sdp.replace('5000', '0'), sdp.replace('5000', '65536'), sdp.replace('rtcp-mux', 'sendrecv'),
    sdp.replace('192.0.2.2', '0.0.0.0'), sdp.replace('192.0.2.2', '239.1.1.1'), sdp.replace('IP4 192.0.2.2', 'IP6 ::'),
    sdp + '\nc=IN IP4 192.0.2.1', sdp + '\nm=video 5002 RTP/AVP 96', sdp + '\ns=' + '字'.repeat(6000)]) {
    assert.equal(hostedAudioAnswer(invalid), undefined)
  }
})
void test('only an active original outgoing call has a local hangup action', () => {
  const call = { history_id: 11, id: 'a'.repeat(32), peer_source: 'outbound_target', phase: 'dialing', peer: 'private-number' }
  const [row] = sdkInviteRows([call])
  assert.equal(row.outboundId, call.id); assert.match(row.phase, /等待对方接听/); assert.doesNotMatch(JSON.stringify(row), /private-number/)
  for (const invalid of [{ ...call, phase: 'ended' }, { ...call, phase: 'ending' }, { ...call, id: '../wrong' },
    { ...call, peer_source: 'native_invitation_peer' }, Object.assign(Object.create({ id: call.id }), { ...call, id: undefined })]) {
    assert.equal(sdkInviteRows([invalid])[0].outboundId, undefined)
  }
})
void test('only an explicit terminal observation can report an answer elsewhere', () => {
  const row = { history_id: 20, phase: 'ended', media_active: false }
  const phase = (entry: unknown) => sdkInviteRows([entry])[0]?.phase
  assert.equal(phase({ ...row, answered_elsewhere: true }), '其他设备已接听')
  assert.equal(phase({ ...row, answered_elsewhere: 'true' }), '已结束')
  assert.equal(phase(Object.assign(Object.create({ answered_elsewhere: true }), row)), '已结束')
  assert.equal(phase({ ...row, phase: 'ringing', answered_elsewhere: true }), '来电响铃中')
})
void test('short calls keep final packet totals and display only known terminal errors', () => {
  const ended = { history_id: 20, phase: 'ended', media_active: false, rtp_uplink_packets: 0, rtp_downlink_packets: 12 }
  const [row] = sdkInviteRows([ended])
  assert.match(row.traffic ?? '', /最终 RTP 转发 · 仅下行/)
  assert.equal(row.active, false)
  const [failed] = sdkInviteRows([{ ...ended, rtp_downlink_packets: 0, last_error: 'jegotrip_media_direct_rejected' }])
  assert.equal(failed.traffic, undefined)
  assert.match(failed.failure ?? '', /第二次媒体握手/)
  const [interrupted] = sdkInviteRows([{ ...ended, rtp_uplink_packets: 5, last_error: 'jegotrip_media_interrupted' }])
  assert.equal(interrupted.failure, '通话中音频连接意外断开。')
  const missed = { history_id: 21, phase: 'ended', media_active: false, last_error: 'app_account_call_unanswered' }
  assert.match(sdkInviteRows([missed])[0]?.failure ?? '', /无人接听/)
  assert.equal(sdkInviteRows([{ ...missed, phase: 'accepting' }])[0]?.failure, undefined)
  assert.match(interrupted.traffic ?? '', /最终 RTP 转发 · 双向/)
  assert.equal(row.failure, undefined)
  for (const entry of [{ ...ended, last_error: 'private-address' }, { ...ended, phase: 'ringing', last_error: 'jegotrip_media_direct_rejected' },
    Object.assign(Object.create({ last_error: 'jegotrip_media_direct_rejected' }), ended) as unknown]) {
    assert.equal(sdkInviteRows([entry])[0]?.failure, undefined)
  }
})
void test('RTP evidence is per connected relay and requires two exact packet counts', () => {
  const call = { history_id: 1, phase: 'connected', media_active: true, rtp_uplink_packets: 3, rtp_downlink_packets: 4 }
  const traffic = (fields: Record<string, unknown>) => sdkInviteRows([{ ...call, ...fields }])[0]?.traffic
  assert.match(traffic({}) ?? '', /双向（上行 3 包，下行 4 包）/)
  assert.match(traffic({ rtp_uplink_packets: 0 }) ?? '', /仅下行/)
  assert.match(traffic({ rtp_downlink_packets: 0 }) ?? '', /仅上行/)
  assert.match(traffic({ rtp_downlink_packets: 0, rtp_uplink_packets: 0 }) ?? '', /暂无数据/)
  for (const fields of [{ phase: 'ended' }, { media_active: false }, { rtp_uplink_packets: -1 }, { rtp_downlink_packets: 'secret' },
    { rtp_uplink_packets: undefined }, { rtp_downlink_packets: Number.MAX_SAFE_INTEGER + 1 }]) assert.equal(traffic(fields), undefined)
})
void test('per-direction sequence observations do not expose raw sources or make a loss estimate', () => {
  const call = { history_id: 1, phase: 'connected', media_active: true, rtp_uplink_packets: 7, rtp_downlink_packets: 7 }
  const stats = { gaps: 1, late_or_duplicate: 2, source_changes: 0, source: 'private-source' }
  const traffic = (rtp_quality: unknown) => sdkInviteRows([{ ...call, rtp_quality }])[0]?.traffic
  const label = traffic({ uplink: stats, downlink: { ...stats, gaps: 0, late_or_duplicate: 0, source_changes: 1 } })
  assert.match(label ?? '', /上行：序号缺口 1，乱序或重复 2；下行：音源切换 1/)
  assert.doesNotMatch(label ?? '', /丢包|private-source/)
  for (const uplink of [null, 'private', { ...stats, gaps: -1 }, { ...stats, late_or_duplicate: 7 },
    { ...stats, source_changes: 1.5 }, { ...stats, gaps: Number.MAX_SAFE_INTEGER }, Object.create(stats)]) {
    assert.equal(traffic({ uplink }), traffic(undefined))
  }
})
void test('current call is visible ahead of past calls and a media flag alone never implies connected', () => {
  const rows = sdkInviteRows([
    ...Array.from({ length: 24 }, (_, i) => ({ history_id: i + 10, phase: 'ended' })),
    { history_id: 5, phase: 'ringing', media_active: true },
    { history_id: 6, phase: 'connected', media_active: false },
    { history_id: 7, phase: 'connected', media_active: true },
  ])
  assert.equal(rows.length, 16)
  assert.deepEqual(rows.slice(0, 3).map(row => row.phase), ['已接通 · 媒体已启动', '已接通 · 媒体未确认', '来电响铃中'])
})
void test('original SDK Invite consumption label is not channel delivery answer media or trust readiness', () => {
  assert.match(sdkInviteLabel('consumed'), /已消费并持久保存/)
  assert.match(sdkInviteLabel('consumed'), /不代表渠道送达、来电已接听或媒体就绪/)
  assert.match(sdkInviteLabel(undefined), /不推断设备授信或接收成功/)
  for (const value of ['private-token', 'registered', 'hosted', 'constructor', true, {}, null]) {
    assert.doesNotMatch(sdkInviteLabel(value), /private-token|registered|hosted|constructor/)
  }
})
void test('Invite metadata ignores raw peer SDP native ID unsafe history numbers and inherited state', () => {
  const inherited = Object.assign(Object.create({ sdk_invite_notification: 'consumed' }), { history_id: 7 }) as unknown
  const rows = sdkInviteRows([{ history_id: 1, sdk_invite_notification: 'consumed', peer: 'private-peer', sdp: 'private-sdp', notification_id: 'private-native-id' },
    { history_id: 1, sdk_invite_notification: 'private-token' }, { history_id: '2', sdk_invite_notification: 'consumed' },
    { history_id: Number.MAX_SAFE_INTEGER + 1, sdk_invite_notification: 'consumed' }, { history_id: 0 }, inherited,
    Object.create({ history_id: 9, sdk_invite_notification: 'consumed' }) as unknown])
  assert.equal(rows.length, 2); assert.equal(rows[0]?.historyId, 1); assert.equal(rows[1]?.historyId, 7)
  assert.match(rows[1]?.label ?? '', /未观察到/)
  assert.doesNotMatch(JSON.stringify(rows), /private-peer|private-sdp|private-native-id|private-token/)
})
void test('Invite read-only projection keeps finite input output and unknown state labels', () => {
  for (const value of [null, undefined, 'consumed', {}, 1]) assert.deepEqual(sdkInviteRows(value), [])
  const rows = sdkInviteRows(Array.from({ length: 1000 }, (_, id) => ({ history_id: id + 1, sdk_invite_notification: id === 0 ? 'private-token' : undefined })))
  assert.equal(rows.length, 16); assert.match(rows[0]?.label ?? '', /状态未知/); assert.doesNotMatch(rows[0]?.label ?? '', /private-token/)
})
