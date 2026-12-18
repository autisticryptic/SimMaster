import { test, expect } from '@playwright/test'

test('Jegotrip occupies the selected line only and shows actual receiver progress', async ({ page }) => {
  const mutations: string[] = []
  let smsReads = 0
  const modem = { line_id: 'line-usb', line_kind: 'baseband', manufacturer: 'Phone fixture', model: 'Test',
    slot_label: '物理卡槽', display_order: 1, uim_slot: 1, present: true, state: 'connected', sim_iccid: '' }
  const hardware = { modem, profile: { enabled: true, vowifi: { enabled: false }, trunk: { enabled: false } },
    runtime: { registered: false, connection_attempts: [], profile_attempt_results: [] } }
  const receiver = { provider_id: 'app_voice', line_id: 'app-account-test', revision: 1, phase: 'hosted',
    offline_progress: { state: 'caught_up', received_sms: 2, cursor: 'private-position' },
    rejected_invite: { reason: 'not_ready', received_at_unix_seconds: 1700000000, peer: 'private-caller' },
    incoming_message_ready: true, incoming_call_ready: false, incoming_answer_path: 'trunk_pending', io_cleanup_required: true }
  const summary = { account_id: 'fixture-A', masked_number: '***1234', masked_login_name: 'A***',
    voice_line_id: receiver.line_id, last_authenticated_at: 1 }
  await page.route('**/*', async route => {
    const request = route.request(), url = new URL(request.url())
    if (url.hostname !== '127.0.0.1') return route.abort()
    if (!url.pathname.startsWith('/api/')) return route.continue()
    if (request.method() !== 'GET') { mutations.push(url.pathname); return route.abort() }
    if (url.pathname === `/api/non-3gpp/accounts/${receiver.line_id}/messages`) {
      smsReads++
      const sms = { id: 5, transport: 'app_voice', direction: 'incoming', classification: 'smgw_text', line_id: receiver.line_id,
        content: '本线路短信', timestamp: '2026-12-01T01:02:03Z', timestamp_source: 'received', phone_number: 'fixture sender' }
      return route.fulfill({ json: { status: 'ok', data: [sms, { ...sms, id: 6, line_id: 'other', content: '其他线路短信' }] } })
    }
    const data = url.pathname === '/api/cellular-ims/lines' ? [hardware]
      : url.pathname === '/api/jegotrip/accounts' ? [summary, { ...summary, account_id: 'fixture-B', masked_number: '***4321', voice_line_id: null }]
        : url.pathname === '/api/non-3gpp/accounts' ? [receiver] : []
    return route.fulfill({ json: { status: 'ok', data } })
  })
  await page.goto('/e2e/fixtures/lines.html')
  await expect(page.getByTestId('original-basic-info')).toBeVisible()
  const panel = page.getByTestId('jegotrip-line')
  await expect(panel).toHaveCount(0)
  await expect(page.getByText('无忧行应用账号')).toHaveCount(0)
  await expect(page.getByRole('status', { name: '无忧行连接进度' })).toHaveCount(0)
  await page.getByRole('button', { name: /无忧行.*1234/ }).click()
  await expect(panel.getByText('无忧行 · ***1234')).toBeVisible()
  await expect(panel.getByRole('status', { name: '无忧行连接进度' })).toBeVisible()
  await expect(page.getByTestId('original-basic-info')).toHaveCount(0)
  await panel.getByRole('button', { name: '安装配置' }).click()
  await expect(panel.getByRole('region', { name: '无忧行线路配置' })).toBeVisible()
  await expect(page.getByRole('dialog')).toHaveCount(0)
  await panel.getByRole('button', { name: '关闭', exact: true }).click()
  await expect(panel.getByText('短信就绪')).toBeVisible()
  await expect(panel.getByText('离线短信已同步 · 本次连接补收 2 条')).toBeVisible()
  await expect(panel.getByText(/private-position/)).toHaveCount(0)
  await expect(panel.getByText('来电未就绪')).toBeVisible()
  await expect(panel.getByText(/Trunk 尚未就绪/)).toBeVisible()
  await expect(panel.getByText(/来电未响铃.*当时来电接收器未就绪/)).toBeVisible()
  await expect(panel.getByText(/private-caller/)).toHaveCount(0)
  expect(smsReads).toBe(0)
  await panel.getByRole('button', { name: '查看短信' }).click()
  await expect(panel.getByText('本线路短信')).toBeVisible()
  await expect(panel.getByText('其他线路短信')).toHaveCount(0)
  expect(smsReads).toBe(1)
  await panel.getByRole('button', { name: '隐藏短信' }).click()
  await expect(panel.getByText('本线路短信')).toHaveCount(0)
  await panel.getByRole('button', { name: '查看短信' }).click()
  await expect(panel.getByText('本线路短信')).toBeVisible()
  await expect(page.getByRole('tab', { name: 'IMS 与 Trunk' })).toHaveCount(0)
  await panel.getByRole('button', { name: '安装配置' }).click()
  await page.getByRole('button', { name: /无忧行.*4321/ }).click()
  await expect(page.getByRole('region', { name: '无忧行线路配置' })).toHaveCount(0)
  await expect(panel.getByText(/尚未关联接收器/)).toBeVisible()
  await expect(panel.getByText(/Trunk 尚未就绪/)).toHaveCount(0)
  await expect(panel.getByText(/来电未响铃/)).toHaveCount(0)
  await expect(panel.getByText('本线路短信')).toHaveCount(0)
  await expect(panel.getByText('短信就绪')).toHaveCount(0)
  await expect(panel.getByText(/本次连接补收/)).toHaveCount(0)
  await page.getByRole('button', { name: /Phone fixture/ }).click()
  await expect(page.getByTestId('original-basic-info')).toBeVisible()
  await expect(panel).toHaveCount(0)
  expect(mutations).toEqual([])
})

test('SMS follows new arrivals only while open and visible and rejects late results after switching', async ({ page }) => {
  await page.clock.install()
  let reads = 0
  let finishLate!: () => void
  const delayed = new Promise<void>(resolve => { finishLate = resolve })
  const lines = ['first', 'second'].map((line_id, i) => ({ provider_id: 'app_voice', line_id, revision: i + 1,
    phase: 'hosted', io_cleanup_required: true, incoming_message_ready: true, incoming_call_ready: false }))
  const summaries = lines.map(({ line_id }, i) => ({ account_id: line_id, masked_number: `***${1000 + i}`,
    masked_login_name: line_id, voice_line_id: line_id, last_authenticated_at: 1 }))
  await page.route('**/*', async route => {
    const request = route.request(), url = new URL(request.url())
    if (url.hostname !== '127.0.0.1' || request.method() !== 'GET') return route.abort()
    if (!url.pathname.startsWith('/api/')) return route.continue()
    if (url.pathname.endsWith('/messages')) {
      const id = ++reads
      const line_id = url.pathname.split('/').at(-2)
      if (id === 4) await delayed
      return route.fulfill({ json: { status: 'ok', data: [{ id, line_id, classification: 'smgw_text', transport: 'app_voice',
        direction: 'incoming', content: `短信 ${line_id} ${id}`, phone_number: 'fixture',
        timestamp: '2026-12-01T01:02:03Z', timestamp_source: 'sender' }] } })
    }
    const data = url.pathname === '/api/jegotrip/accounts' ? summaries : url.pathname === '/api/non-3gpp/accounts' ? lines : []
    return route.fulfill({ json: { status: 'ok', data } })
  })
  const visibility = (hidden: boolean) => page.evaluate(value => {
    Object.defineProperty(document, 'hidden', { configurable: true, value })
    document.dispatchEvent(new Event('visibilitychange'))
  }, hidden)
  await page.goto('/e2e/fixtures/lines.html')
  const panel = page.getByTestId('jegotrip-line')
  await page.getByRole('button', { name: /无忧行.*1000/ }).click()
  await panel.getByRole('button', { name: '查看短信' }).click()
  await expect(panel.getByText('短信 first 1')).toBeVisible()
  await page.clock.fastForward(10001)
  await expect(panel.getByText('短信 first 2')).toBeVisible()
  await visibility(true)
  await expect(panel.getByText('短信 first 2')).toHaveCount(0)
  await page.clock.fastForward(30000)
  expect(reads).toBe(2)
  await visibility(false)
  await expect(panel.getByText('短信 first 3')).toBeVisible()
  await page.clock.fastForward(10001)
  await expect.poll(() => reads).toBe(4)
  await page.getByRole('button', { name: /无忧行.*1001/ }).click()
  await panel.getByRole('button', { name: '查看短信' }).click()
  await expect(panel.getByText('短信 second 5')).toBeVisible()
  finishLate()
  await expect(panel.getByText(/短信 first/)).toHaveCount(0)
  await panel.getByRole('button', { name: '隐藏短信' }).click()
  await page.clock.fastForward(20000)
  expect(reads).toBe(5)
})

test('scheduled reconnect can be cancelled after the old receiver has released all IO', async ({ page }) => {
  const writes: string[] = []
  const lineId = 'app-account-reconnect-fixture'
  const receiver = { provider_id: 'app_voice', line_id: lineId, revision: 3, phase: 'disconnected',
    reconnect_state: 'scheduled', io_cleanup_required: false, incoming_message_ready: false, incoming_call_ready: false }
  const summary = { account_id: 'fixture-C', masked_number: '***5678', masked_login_name: 'C***',
    voice_line_id: lineId, last_authenticated_at: 1 }
  await page.route('**/*', async route => {
    const request = route.request(), url = new URL(request.url())
    if (url.hostname !== '127.0.0.1') return route.abort()
    if (!url.pathname.startsWith('/api/')) return route.continue()
    if (request.method() !== 'GET') {
      writes.push(url.pathname)
      expect(request.method()).toBe('POST')
      expect(request.postDataJSON()).toEqual({ expected_revision: 3 })
      receiver.phase = 'stopped'
      receiver.reconnect_state = ''
      return route.fulfill({ json: { status: 'ok', data: receiver } })
    }
    const data = url.pathname === '/api/jegotrip/accounts' ? [summary]
      : url.pathname === '/api/non-3gpp/accounts' ? [receiver] : []
    return route.fulfill({ json: { status: 'ok', data } })
  })
  await page.goto('/e2e/fixtures/lines.html')
  await page.getByRole('button', { name: /无忧行.*5678/ }).click()
  const panel = page.getByTestId('jegotrip-line')
  await expect(panel.getByText('等待自动重连')).toBeVisible()
  await expect(panel.getByRole('button', { name: '启动接收' })).toBeDisabled()
  await panel.getByRole('button', { name: '取消重连' }).click()
  await expect(panel.getByText('已停止')).toBeVisible()
  await expect(panel.getByRole('button', { name: '启动接收' })).toBeEnabled()
  expect(writes).toEqual([`/api/non-3gpp/accounts/${lineId}/stop`])
})

test('blocked hardware stays in the original selectable workbench with saved controls', async ({ page }, testInfo) => {
  const requests: Array<{ path: string; method: string }> = []
  page.on('pageerror', (error) => { void testInfo.attach('browser-error', { body: error.stack ?? error.message, contentType: 'text/plain' }) })
  const lines = ['a', 'b'].map((id, index) => ({
    modem: { line_id: `line-${id}`, line_kind: 'baseband', manufacturer: `Fixture ${id}`, model: 'QCM410',
      slot_label: `测试槽${index + 1}`, slot_source: 'physdev', slot_stable: true, slot_conflict: false,
      display_order: index + 1, uim_slot: 1, present: true, sim_iccid: '', modem_path: '', qmi_device: null, state: 'no_sim' },
    profile: { enabled: true, cellular_ims_connection_enabled: true, data_connection_enabled: true,
      airplane_mode_enabled: true, roaming_allowed: true, vowifi: { enabled: true }, trunk: { enabled: true } },
    runtime: { phase: 'blocked', stage: 'waiting_modem', registered: false, registration_mode: '',
      recovery_state: 'waiting_modem', last_error: 'ims_startup_recovery_pending', manual_retry_available: false,
      connection_attempts: [], profile_attempt_results: [], retry_attempt: 0, retry_max: 0, modem_restart_attempt: 0,
      modem_restart_max: 0, reconnect_count: 0, register_refresh_count: 0, sent_count: 0, received_count: 0, duplicate_count: 0 },
    read_only: true, blocked_reason: 'ims_startup_recovery_pending',
  }))
  await page.route('**/*', async (route) => {
    const request = route.request(), url = new URL(request.url())
    if (url.hostname !== '127.0.0.1') return route.abort()
    if (!url.pathname.startsWith('/api/')) return route.continue()
    requests.push({ path: url.pathname, method: request.method() })
    if (url.pathname === '/api/cellular-ims/lines') return route.fulfill({ json: { status: 'ok', data: lines } })
    // The line card also lists five-code WLAN lines; blocked hardware must not
    // turn that read into an operational call.
    if (url.pathname === '/api/ims/virtual-sim') return route.fulfill({ json: { status: 'ok', data: [] } })
    return route.fulfill({ status: 503, json: { status: 'error', message: 'fixture blocks operational API' } })
  })
  await page.goto('/e2e/fixtures/lines.html')
  await expect(page.getByTestId('selected-line')).toHaveText('line-a')
  await expect(page.getByText('线路控制', { exact: true })).toBeVisible()
  await expect(page.getByTestId('original-basic-info')).toBeVisible()
  await expect(page.getByRole('tab')).toHaveCount(7)
  await expect(page.getByRole('checkbox', { name: '飞行模式' })).toBeChecked()
  await expect(page.getByRole('checkbox', { name: '飞行模式' })).toBeDisabled()
  await expect(page.getByRole('button', { name: /测试槽2/ })).toBeEnabled()
  await page.getByRole('button', { name: /测试槽2/ }).click()
  await expect(page.getByTestId('selected-line')).toHaveText('line-b')
  await page.getByRole('tab', { name: 'eSIM', exact: true }).click()
  await expect(page.getByText('原 eSIM 标签内容')).toBeVisible()
  await page.getByRole('tab', { name: '概览', exact: true }).click()
  await expect(page.getByTestId('original-basic-info')).toBeVisible()
  await expect(page.getByText('物理硬件已发现 · 仅供查看')).toHaveCount(0)
  await expect(page.getByRole('button', { name: '刷新硬件清单' })).toHaveCount(0)
  const allowedReads = new Set(['/api/cellular-ims/lines', '/api/ims/virtual-sim'])
  expect(requests.every((request) => allowedReads.has(request.path) && request.method === 'GET')).toBe(true)
  await page.screenshot({ path: testInfo.outputPath('original-workbench-blocked.png'), fullPage: true })
})
