import { test, expect } from '@playwright/test'
test('external RTP reception stays on the selected call with outbound disabled and checks the result after a lost reply', async ({ page }) => {
  const writes: string[] = []
  const id = '7'.repeat(32)
  const line = 'app-account-fedcba9876543210fedcba9876543210'
  const offer = 'v=0\r\no=private-session 20 1 IN IP4 192.0.2.1\r\nc=IN IP4 192.0.2.1\r\nm=audio 4500 RTP/AVP 8\r\na=rtpmap:8 PCMA/8000\r\na=rtcp-mux\r\n'
  const answer = 'v=0\nc=IN IP4 192.0.2.2\nm=audio 5000 RTP/AVP 8\na=rtcp-mux\n'
  let phase = 'ringing'
  await page.route(url => url.pathname.startsWith('/api/'), async route => {
    const req = route.request(); const path = new URL(req.url()).pathname
    if (req.method() === 'GET') {
      expect(path.endsWith('/calls')).toBeTruthy()
      return route.fulfill({ json: { status: 'ok', data: [{ id, history_id: 5, peer_source: 'native_invitation_peer', phase,
        media_active: phase === 'connected', peer: 'private-peer', sdp: offer }] } })
    }
    expect(req.method()).toBe('POST')
    writes.push(path)
    if (path.endsWith('/answer')) {
      expect(req.postDataJSON()).toEqual({ expected_revision: 3, sdp: answer.replaceAll('\n', '\r\n') })
      phase = 'connected'
      return route.abort('failed')
    }
    expect(req.postDataJSON()).toEqual({ expected_revision: 3 })
    phase = 'ended'
    return route.fulfill({ json: { status: 'ok', data: { id, phase } } })
  })
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/e2e/fixtures/app-invite-notifications.html?incoming')
  const button = (name: string) => page.getByRole('button', { name, exact: true })
  await button('接听来电').click()
  await expect(page.getByText(/本机音频端口 4500.*PCMA/)).toBeVisible()
  await expect(button('挂断外呼')).toHaveCount(0)
  await expect(page.getByText(/private-session|private-peer|192\.0\.2\.1/)).toHaveCount(0)
  await page.getByLabel('接听端 SDP').fill(answer)
  await expect(page.getByText(/明文 RTP 将发往 192\.0\.2\.2:5000/)).toBeVisible()
  await button('切换原账号').click()
  await button('接听来电').click()
  await expect(page.getByLabel('接听端 SDP')).toHaveValue('')
  await expect(button('确认接听')).toBeDisabled()
  expect(writes).toHaveLength(0)
  await page.getByLabel('接听端 SDP').fill(answer)
  await button('确认接听').click()
  await expect(page.getByText('已接通 · 媒体已启动')).toBeVisible()
  await expect(button('拒接来电')).toHaveCount(0)
  await button('挂断来电').click()
  await expect(page.getByText('已结束', { exact: true })).toBeVisible()
  expect(writes).toEqual([`/api/non-3gpp/accounts/${line}/calls/${id}/answer`, `/api/non-3gpp/accounts/${line}/calls/${id}/hangup`])
  phase = 'ringing'
  await page.reload()
  await button('拒接来电').click()
  await expect(page.getByText('已结束', { exact: true })).toBeVisible()
  expect(writes).toHaveLength(3)
  expect(writes[2]).toMatch(new RegExp(`/calls/${id}/reject$`))
  phase = 'ringing'
  await page.goto('/e2e/fixtures/app-invite-notifications.html?outbound')
  await expect(page.getByText('来电响铃中')).toBeVisible()
  await expect(button('接听来电')).toHaveCount(0)
  await expect(button('拒接来电')).toHaveCount(0)
  expect(writes).toHaveLength(3)
})
test('Trunk reviews require explicit per-line decisions and never repeat a submitted review', async ({ page }) => {
  const writes: unknown[] = []
  let rejected = false
  const nonce = 'a'.repeat(32)
  await page.route((url) => url.pathname.startsWith('/api/'), async route => {
    const req = route.request(); const url = new URL(req.url())
    if (url.pathname.endsWith('/calls')) return route.fulfill({ json: { status: 'ok', data: [] } })
    expect(url.pathname.endsWith('/outbound/trunk')).toBeTruthy()
    const first = url.pathname.includes('0123456789abcdef0123456789abcdef')
    if (req.method() === 'GET') {
      expect(url.searchParams.get('expected_revision')).toBe('3')
      const data = first ? { confirmation: nonce, target: '+12025550101' }
        : { confirmation: (rejected ? 'c' : 'b').repeat(32), target: rejected ? '+12025550103' : '+12025550102' }
      return route.fulfill({ json: { status: 'ok', data: { ...data, remaining_ms: 28000 } } })
    }
    expect(first).toBe(false)
    writes.push(req.postDataJSON())
    rejected = true
    return route.fulfill({ json: { status: 'ok', data: null } })
  })
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/e2e/fixtures/app-invite-notifications.html?trunk')
  await expect(page.getByText('分机请求呼叫 +12025550101')).toBeVisible()
  await expect(page.getByText(nonce)).toHaveCount(0)
  await page.getByRole('button', { name: '切换原账号' }).click()
  await expect(page.getByText(/12025550101/)).toHaveCount(0)
  await expect(page.getByText('分机请求呼叫 +12025550102')).toBeVisible()
  expect(writes).toHaveLength(0)
  await page.getByRole('button', { name: '拒绝外呼' }).click()
  await expect(page.getByText('分机请求呼叫 +12025550103')).toBeVisible()
  await page.getByRole('button', { name: '确认可能收费并拨号' }).click()
  await expect(page.getByText(/分机外呼已创建/)).toBeVisible()
  await expect(page.getByRole('button', { name: '确认可能收费并拨号' })).toHaveCount(0)
  expect(writes).toEqual([
    { expected_revision: 3, target: '+12025550102', confirmation: 'b'.repeat(32), confirm_charges: false },
    { expected_revision: 3, target: '+12025550103', confirmation: 'c'.repeat(32), confirm_charges: true },
  ])
})
test('hosted manual dial binds the review to the current line and submits once', async ({ page }) => {
  const writes: string[] = []
  const id = 'a'.repeat(32)
  const confirmation = 'b'.repeat(32)
  let dialing = false
  await page.route((url) => url.pathname.startsWith('/api/'), async route => {
    const req = route.request(); const path = new URL(req.url()).pathname
    if (req.method() === 'GET') {
      return route.fulfill({ json: { status: 'ok', data: dialing ? [{ id, history_id: 8, phase: 'dialing', peer_source: 'outbound_target' }] : [] } })
    }
    writes.push(path)
    if (path.endsWith('/prepare')) return route.fulfill({ json: { status: 'ok', data: { confirmation } } })
    if (path.endsWith('/outbound/calls')) {
      expect(req.postDataJSON()).toEqual({ expected_revision: 3, target: '+12025550101', confirm_charges: true, confirmation })
      dialing = true
    } else { expect(path.endsWith(`/calls/${id}/hangup`)).toBeTruthy(); dialing = false }
    await route.fulfill({ json: { status: 'ok' } })
  })
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/e2e/fixtures/app-invite-notifications.html?outbound')
  const review = async () => {
    await page.getByRole('button', { name: '手动外呼' }).click()
    await page.getByLabel(/被叫号码/).fill('+12025550101')
    await page.getByLabel('外部音频端 SDP').fill('v=0\r\nm=audio 5000 RTP/AVP 8\r\n')
    await page.getByRole('button', { name: '核对号码与音频端' }).click()
    await expect(page.getByText(/即将呼叫/)).toBeVisible()
  }
  await review(); expect(writes).toHaveLength(1)
  await page.getByRole('button', { name: '切换原账号' }).click()
  await expect(page.getByText(/即将呼叫/)).toHaveCount(0)
  await review(); expect(writes).toHaveLength(2)
  await page.getByRole('button', { name: '确认可能收费并拨号' }).click()
  await expect(page.getByText(/外呼中 · 等待对方接听/)).toBeVisible()
  await page.getByRole('button', { name: '挂断外呼' }).click()
  await expect(page.getByText(/外呼中 · 等待对方接听/)).toHaveCount(0)
  expect(writes).toHaveLength(4); expect(writes[2]).toContain('fedcba9876543210fedcba9876543210/outbound/calls')
})
test('original Invite status is bounded read-only metadata and not channel answer media or trust success', async ({ page }) => {
  const writes: string[] = []; const errors: string[] = []; page.on('pageerror', (error) => errors.push(error.message))
  await page.route((url) => url.pathname.startsWith('/api/'), async (route) => {
    const request = route.request(); if (request.method() !== 'GET') writes.push(request.method())
    const path = new URL(request.url()).pathname; expect(path.endsWith('/calls')).toBe(true)
    const old = path.includes('0123456789abcdef0123456789abcdef')
    await route.fulfill({ json: { status: 'ok', data: [{ history_id: old ? 91 : 92, phase: old ? 'ringing' : 'connected', media_active: true, rtp_uplink_packets: 17, rtp_downlink_packets: 15,
      rtp_quality: old ? undefined : { uplink: { gaps: 1, late_or_duplicate: 2, source_changes: 0, source: 'private-ssrc' },
        downlink: { gaps: 0, late_or_duplicate: 0, source_changes: 1 } }, sdk_invite_notification: old ? 'consumed' : undefined, peer: 'private-peer', sdp: 'private-sdp' },
      { history_id: 93, sdk_invite_notification: 'private-token', phase: 'ended', last_error: 'private-address' },
      { history_id: 95, phase: 'ended', media_active: false, last_error: old ? 'jegotrip_media_direct_rejected' : 'jegotrip_media_interrupted',
        rtp_uplink_packets: 0, rtp_downlink_packets: old ? 0 : 7 }, { history_id: '94', sdk_invite_notification: 'consumed' }] } })
  })
  await page.setViewportSize({ width: 1280, height: 1000 }); await page.goto('/e2e/fixtures/app-invite-notifications.html')
  await expect(page.getByText(/原通话记录 91.*原 SDK Invite 已消费并持久保存/)).toBeVisible()
  await expect(page.getByText('来电响铃中')).toBeVisible()
  await expect(page.getByText(/第二次媒体握手/)).toBeVisible()
  await expect(page.getByText(/private-address/)).toHaveCount(0)
  await expect(page.getByText(/本次 RTP 转发/)).toHaveCount(0)
  await expect(page.getByText('已接通 · 媒体已启动')).toHaveCount(0)
  await expect(page.getByText(/不代表渠道送达、来电已接听或媒体就绪/)).toBeVisible()
  for (const value of ['private-peer', 'private-sdp', 'private-token', '原通话记录 94']) await expect(page.getByText(value, { exact: false })).toHaveCount(0)
  await page.screenshot({ path: 'test-results/jegotrip-device-ui/invite-notifications-desktop.png', fullPage: true, animations: 'disabled' })
  await page.getByRole('button', { name: '切换原账号' }).click(); await page.setViewportSize({ width: 390, height: 844 })
  await expect(page.getByText(/原通话记录 92.*未观察到原 SDK Invite 的已消费记录/)).toBeVisible()
  await expect(page.getByText(/原通话记录 91/)).toHaveCount(0)
  await expect(page.getByText('已接通 · 媒体已启动')).toBeVisible()
  await expect(page.getByText(/双向（上行 17 包，下行 15 包）/)).toBeVisible()
  await expect(page.getByText(/上行：序号缺口 1，乱序或重复 2；下行：音源切换 1/)).toBeVisible()
  await expect(page.getByText('private-ssrc')).toHaveCount(0)
  await expect(page.getByText(/最终 RTP 转发 · 仅下行/)).toBeVisible()
  await expect(page.getByText('通话中音频连接意外断开。')).toBeVisible()
  await expect(page.getByText(/第二次媒体握手/)).toHaveCount(0)
  await expect(page.getByText('来电响铃中')).toHaveCount(0)
  await expect(page.getByText(/双向声音需在通话中确认/)).toBeVisible()
  expect(writes).toEqual([]); expect(errors).toEqual([])
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth + 1)).toBe(true)
  await page.screenshot({ path: 'test-results/jegotrip-device-ui/invite-notifications-mobile.png', fullPage: true, animations: 'disabled' })
  await page.getByRole('button', { name: '停止本地状态读取' }).click()
  await expect(page.getByText(/原通话记录 92/)).toHaveCount(0)
})
