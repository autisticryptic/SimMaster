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
    if (url.pathname === '/api/sms/list') {
      expect(url.searchParams.get('channel_id')).toBe(receiver.line_id)
      smsReads++
      const sms = { id: 5, transport: 'app_voice', direction: 'incoming', classification: 'smgw_text', line_id: receiver.line_id,
        content: '本线路短信', timestamp: '2026-12-01T01:02:03Z', timestamp_source: 'received', phone_number: 'fixture sender' }
      return route.fulfill({ json: { status: 'ok', data: { messages: [sms, { ...sms, id: 6, line_id: 'other', content: '其他线路短信' }] } } })
    }
    const data = url.pathname === '/api/cellular-ims/lines' ? [hardware]
      : url.pathname === '/api/jegotrip/accounts' ? [summary, { ...summary, account_id: 'fixture-B', masked_number: '***4321', voice_line_id: null }]
        : url.pathname === '/api/non-3gpp/accounts' ? [receiver]
          : url.pathname.endsWith('/settings') ? { line_id: receiver.line_id, revision: 1, trunk: { codec_allow: [] },
            last_check: { observed_at: 1700000000, device: 'rejected', previously_passed: true, hosting_enabled: true, maintenance: false } } : []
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
  await expect(panel.getByRole('button', { name: /安装配置|账号登录/ })).toHaveCount(0)
  await expect(panel.getByRole('tab')).toHaveText(['概览', 'IMS 与 Trunk', '短信', '自动化', '通知'])
  await expect(panel.getByText('短信收件箱')).toHaveCount(0)
  await expect(page.getByRole('dialog')).toHaveCount(0)
  await expect(panel.getByText('短信就绪')).toBeVisible()
  await expect(panel.getByText(/设备授信 · 曾通过，上次安全验证失败/)).toBeVisible()
  await expect(panel.getByText('托管业务 · 已开启')).toBeVisible()
  await expect(panel.getByText('离线短信已同步 · 本次连接补收 2 条')).toBeVisible()
  await expect(panel.getByText(/private-position/)).toHaveCount(0)
  await expect(panel.getByText('来电未就绪')).toBeVisible()
  await expect(panel.getByText(/Trunk 尚未就绪/)).toBeVisible()
  await expect(panel.getByText(/来电未响铃.*当时来电接收器未就绪/)).toBeVisible()
  await expect(panel.getByText(/private-caller/)).toHaveCount(0)
  expect(smsReads).toBe(0)
  await panel.getByRole('tab', { name: '短信' }).click()
  await expect(panel.getByRole('button', { name: '新建对话' })).toHaveCount(0)
  await expect(panel.getByRole('button', { name: '短信路径策略' })).toHaveCount(0)
  await expect(panel.getByText('本线路短信')).toBeVisible()
  await expect(panel.getByText('其他线路短信')).toHaveCount(0)
  expect(smsReads).toBe(1)
  await panel.getByRole('tab', { name: '概览' }).click()
  await expect(panel.getByText('本线路短信')).toHaveCount(0)
  await panel.getByRole('tab', { name: '短信' }).click()
  await expect(panel.getByText('本线路短信')).toBeVisible()
  await expect(page.getByRole('tab', { name: 'IMS 与 Trunk' })).toHaveCount(1)
  await page.getByRole('button', { name: /无忧行.*4321/ }).click()
  await expect(page.getByRole('region', { name: '无忧行线路配置' })).toHaveCount(0)
  await expect(panel.getByText(/尚未关联接收器/)).toBeVisible()
  await expect(panel.getByRole('region', { name: '上次核验' })).toHaveCount(0)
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
    if (url.pathname === '/api/sms/list') {
      const id = ++reads
      const line_id = url.searchParams.get('channel_id')
      if (id === 4) await delayed
      return route.fulfill({ json: { status: 'ok', data: { messages: [{ id, line_id, classification: 'smgw_text', transport: 'app_voice',
        direction: 'incoming', content: `短信 ${line_id} ${id}`, phone_number: 'fixture',
        timestamp: '2026-12-01T01:02:03Z', timestamp_source: 'sender' }] } } })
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
  await panel.getByRole('tab', { name: '短信' }).click()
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
  await panel.getByRole('tab', { name: '短信' }).click()
  await expect(panel.getByText('短信 second 5')).toBeVisible()
  finishLate()
  await expect(panel.getByText(/短信 first/)).toHaveCount(0)
  await panel.getByRole('tab', { name: '概览' }).click()
  await page.clock.fastForward(20000)
  expect(reads).toBe(5)
})

test('hosted settings bind to the selected line and keep PBX drafts separate from readiness', async ({ page }) => {
  const id = 'app-account-test'
  const writes: string[] = []
  const receiver = { line_id: id, provider_id: 'app_voice', revision: 1, phase: 'stopped', io_cleanup_required: false }
  const trunk = { enabled: false, registration_mode: 'static_peer', asterisk_host: '', asterisk_port: 5060, local_port: 0,
    username: '', secret: '', context: '', incoming_mode: 'bound_pending', incoming_binding: '', outgoing_binding: '',
    ip_connect_mode: 'gsm_answer', codec_allow: [], register_expiry_secs: 600, vowifi_only: false }
  const settings = { line_id: id, revision: 1, number: '+12025550123', login_label: 'account@example.invalid', offline_reception: true, reconnect: null, cleanup_on_disconnect: true,
    media_configured: false, trunk, secret_set: false, call_notifications: false,
    last_check: { observed_at: 1700000000, device: 'passed', previously_passed: false, hosting_enabled: null, maintenance: true } }
  await page.route('**/*', async route => {
    const req = route.request(), url = new URL(req.url())
    if (url.hostname !== '127.0.0.1') return route.abort()
    if (!url.pathname.startsWith('/api/')) return route.continue()
    const path = url.pathname
    if (req.method() !== 'GET') {
      expect(path).toBe(`/api/non-3gpp/accounts/${id}/settings`)
      expect(req.method()).toBe('PUT')
      const { change, expected_revision } = req.postDataJSON()
      expect(expected_revision).toBe(settings.revision)
      writes.push(change.kind)
      if (change.kind === 'trunk') {
        expect(change.trunk.incoming_binding).toBe('6108')
        expect(change.trunk.enabled).toBe(false)
        Object.assign(trunk, change.trunk)
      } else {
        expect(change).not.toHaveProperty('cleanup_on_disconnect')
        expect(change).not.toHaveProperty('offline_reception')
        expect(change.reconnect.max_attempts).toBe(5)
        Object.assign(settings, change)
      }
      receiver.revision = ++settings.revision
    }
    if (path === '/api/notifications/logs' || path === '/api/notifications/queue') expect(url.searchParams.get('line_id')).toBe(id)
    const data = path === '/api/non-3gpp/accounts' ? [receiver]
      : path === '/api/automation/config' ? { enabled: true, tasks: [] }
      : path.endsWith('/settings') ? settings : path === '/api/notifications/config' ? { channels: [], rules: [] } : []
    return route.fulfill({ json: { status: 'ok', data } })
  })
  await page.goto('/e2e/fixtures/lines.html')
  const panel = page.getByTestId('jegotrip-line')
  await panel.getByRole('tab', { name: 'IMS 与 Trunk' }).click()
  await expect(panel.getByText(/缺少通话媒体/)).toBeVisible()
  await panel.getByRole('button', { name: '配置 Trunk' }).click()
  const dialog = page.getByRole('dialog')
  await expect(dialog.getByText(/VoWiFi/)).toHaveCount(0)
  await dialog.getByLabel('Asterisk 地址', { exact: true }).fill('pbx.invalid')
  await dialog.getByLabel('呼入绑定', { exact: true }).fill('6108')
  await dialog.getByRole('button', { name: '保存配置' }).click()
  await expect(panel.getByText(/分机 6108/)).toBeVisible()
  await panel.getByRole('tab', { name: '概览' }).click()
  await expect(panel.getByText('绑定号码 · +12025550123')).toBeVisible()
  await expect(panel.getByText('设备授信 · 安全验证通过')).toBeVisible()
  await expect(panel.getByText('托管业务 · 未确认')).toBeVisible()
  await expect(panel.getByText(/上次核验时服务端提示维护，恢复时间未知/)).toBeVisible()
  await expect(panel.getByLabel('上线后补收离线短信')).toHaveCount(0)
  await expect(panel.getByLabel('断线后自动释放连接')).toHaveCount(0)
  await panel.getByLabel('断线后自动重连').check()
  await panel.getByRole('button', { name: '保存重连设置' }).click()
  await expect.poll(() => writes).toEqual(['trunk', 'reconnect'])
  await expect(panel.getByLabel('断线后自动重连')).toBeChecked()
  await panel.getByRole('tab', { name: '自动化' }).click()
  await expect(panel.getByRole('button', { name: '新建任务' })).toBeVisible()
  await expect(panel.getByRole('button', { name: '收到短信后转发' })).toBeVisible()
  await expect(panel.getByLabel('断线后自动重连')).toHaveCount(0)
  await panel.getByRole('tab', { name: '通知', exact: true }).click()
  await expect(panel.getByRole('tab', { name: '转发规则' })).toBeVisible()
  await panel.getByRole('tab', { name: '概览' }).click()
  await expect(panel.getByText('来电未就绪')).toBeVisible()
})

test('new terminal observation refreshes without saving a draft, repeating login or carrying stale results', async ({ page }) => {
  await page.clock.install()
  const line = { provider_id: 'app_voice', line_id: 'snapshot-line', revision: 7, phase: 'stopped', io_cleanup_required: false }
  const summary = { account_id: 'snapshot-account', masked_number: '***4554', masked_login_name: 'L***', voice_line_id: line.line_id, last_authenticated_at: 1 }
  const writes: string[] = []
  let completed = false, reads = 0, unavailable = false
  await page.route('**/*', async route => {
    const request = route.request(), url = new URL(request.url())
    if (url.hostname !== '127.0.0.1') return route.abort()
    if (!url.pathname.startsWith('/api/')) return route.continue()
    if (request.method() !== 'GET') { writes.push(url.pathname); return route.abort() }
    if (url.pathname.endsWith('/settings')) {
      reads++
      if (unavailable) return route.fulfill({ status: 503, json: { status: 'error' } })
      const last_check = reads > 3 ? undefined : { observed_at: 1700000000 + reads, device: completed ? 'rejected' : 'passed',
        previously_passed: completed, hosting_enabled: false, maintenance: false }
      return route.fulfill({ json: { status: 'ok', data: { ...line, last_check, trunk: { codec_allow: [] }, reconnect: null } } })
    }
    const attempt = { attempt_id: 'fixture-attempt', account_id: summary.account_id, line_id: line.line_id, completed: true, updated_at: 2 }
    const data = url.pathname === '/api/jegotrip/accounts' ? [summary] : url.pathname === '/api/non-3gpp/accounts' ? [line]
      : url.pathname === '/api/jegotrip/login/attempts' && completed ? [attempt] : []
    return route.fulfill({ json: { status: 'ok', data } })
  })
  await page.goto('/e2e/fixtures/lines.html')
  await page.getByRole('button', { name: /无忧行.*4554/ }).click()
  const panel = page.getByTestId('jegotrip-line')
  await expect(panel.getByText('设备授信 · 安全验证通过')).toBeVisible()
  await panel.getByLabel('断线后自动重连').check()
  await panel.getByLabel('最多尝试次数').fill('9')
  completed = true
  await page.clock.fastForward(5500)
  await expect(panel.getByText(/设备授信 · 曾通过，上次安全验证失败/)).toBeVisible()
  await expect(panel.getByLabel('最多尝试次数')).toHaveValue('9')
  await page.clock.fastForward(5500)
  expect(reads).toBe(2)
  unavailable = true
  await panel.getByRole('button', { name: '刷新本地记录' }).click()
  await expect(panel.getByText(/无法读取当前线路的设置和核验记录/)).toBeVisible()
  await expect(panel.getByText(/上次安全验证失败/)).toHaveCount(0)
  unavailable = false
  await panel.getByRole('button', { name: '重试', exact: true }).click()
  await expect(panel.getByText('设备授信 · 当前设备暂无匹配记录')).toBeVisible()
  await expect(panel.getByLabel('最多尝试次数')).toHaveValue('9')
  expect(writes).toEqual([])
})

test('WLAN setup reads only the local phone report and submits one explicit authentication', async ({ page }) => {
  const requests: string[] = []
  const receiver = { line_id: 'new-line', revision: 1, provider_id: 'app_voice', phase: 'hosting_pending', reception_mode: 'enabled' }
  const summary = { account_id: 'new-account', voice_line_id: receiver.line_id, masked_number: '***1234', masked_login_name: 'T***', last_authenticated_at: 1 }
  let inventoryReady = false
  await page.route('**/*', async route => {
    const req = route.request(), url = new URL(req.url())
    if (url.hostname !== '127.0.0.1') return route.abort()
    if (!url.pathname.startsWith('/api/')) return route.continue()
    if (req.method() === 'POST') {
      requests.push(url.pathname)
      const input = req.postDataJSON()
      expect(input.intent).toBe('attach_hosting')
      expect(input.line_target).toEqual({ automatic_reception: true })
      expect(input.start_receiver).toBe(true)
      expect(input).not.toHaveProperty('device_id')
      expect(input).not.toHaveProperty('sdk_settings')
      expect(input).not.toHaveProperty('slots')
      expect(input).not.toHaveProperty('app_version')
      expect(JSON.stringify(input)).not.toContain('private-marker')
      return route.fulfill({ json: { status: 'ok', data: { attempt_id: input.attempt_id, completed: true,
        line_id: receiver.line_id, account_id: summary.account_id, phase: 'completed' } } })
    }
    const data = url.pathname === '/api/jegotrip/login/setup' ? { accepting: true, native_configured: true }
      : url.pathname === '/api/jegotrip/accounts' ? [{ ...summary, account_id: 'old-account', voice_line_id: 'old-line' }, ...(inventoryReady ? [summary] : [])]
        : url.pathname === '/api/non-3gpp/accounts' ? [{ ...receiver, line_id: 'old-line', phase: 'stopped' }, ...(inventoryReady ? [receiver] : [])] : []
    return route.fulfill({ json: { status: 'ok', data } })
  })
  await page.goto('/e2e/fixtures/lines.html')
  await page.getByRole('button', { name: '新建 WLAN 线路' }).click()
  await page.getByRole('combobox', { name: '接入类型' }).click()
  await page.getByRole('option', { name: '无忧行', exact: true }).click()
  const dialog = page.getByRole('dialog')
  await expect(dialog.getByText(/设备标识|安装配置|托管操作|原始备份/)).toHaveCount(0)
  const file = dialog.locator('input[type=file]')
  await file.setInputFiles({ name: 'bad.json', mimeType: 'application/json', buffer: Buffer.from('{}') })
  await expect(dialog.getByText(/请选择 read_phone/)).toBeVisible()
  const sample = { package: 'com.cmi.jegotrip', app_version: '8.0.1.0', app_process: 'not_seen', hosting_status: 'not_checked',
    slots: [{ slot: 1, state: 'LOADED', mcc_mnc: '12345' }, { slot: 2, state: 'LOADED', mcc_mnc: '12346' }],
    sdk_settings: { state: 'no_readable_fields', values: {}, scan: { files: 3, readable: 3, xml_like: 1, limited: false } } }
  await file.setInputFiles({ name: 'phone.json', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify(sample)) })
  await expect(dialog.getByText(/扫描 3 份配置 · 可读取 3 份 · 可识别 XML 标记 1 份/)).toBeVisible()
  await expect(dialog.getByText(/未识别到连接或音频设置/)).toBeVisible()
  await expect(dialog.getByText(/手机无忧行版本 · 8.0.1.0/)).toBeVisible()
  await expect(dialog.getByLabel('已绑定手机号')).toHaveValue('')
  await expect(dialog.getByRole('checkbox')).not.toBeChecked()
  await file.setInputFiles({ name: 'duplicates.json', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify({
    ...sample, slots: [sample.slots[0], sample.slots[0]],
  })) })
  await expect(dialog.getByText(/请选择 read_phone/)).toBeVisible()
  await expect(dialog.getByText(/扫描 3 份配置/)).toHaveCount(0)
  await file.setInputFiles({ name: 'report.json', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify({
    package: 'com.cmi.jegotrip', slots: [{ slot: 2, state: 'READY', mcc_mnc: '12345' }], hosting_status: 'not_checked',
    sdk_settings: { values: { AudioCodec: ['PCMA'], TlsOnly: [0, 1], PacketTime: [20] } }, extra: 'private-marker',
  })) })
  await expect(dialog.getByText(/卡槽 2 · 已就绪/)).toBeVisible()
  await expect(dialog.getByText(/音频编码 · PCMA/)).toBeVisible()
  await expect(dialog.getByText(/仅 TLS · 多份配置不一致/)).toBeVisible()
  await expect(dialog.getByText(/音频打包时间 · 20 ms/)).toBeVisible()
  expect(requests).toEqual([])
  await dialog.getByLabel('已绑定手机号').fill('123456')
  await dialog.getByLabel('无忧行密码').fill('fixture-input')
  await dialog.getByRole('checkbox').check()
  await dialog.getByRole('button', { name: '认证并接收' }).click()
  await expect(dialog.getByText(/已关联接收器/)).toBeVisible()
  const view = dialog.getByRole('button', { name: '查看此线路的接收状态' })
  const loaded = page.waitForResponse(r => new URL(r.url()).pathname === '/api/non-3gpp/accounts')
  await view.click()
  await loaded
  await expect(dialog.getByText(/无需重复认证/)).toBeVisible()
  inventoryReady = true
  await view.click()
  await expect(page.locator('button[aria-pressed]').filter({ hasText: 'new-line' })).toHaveCount(1)
  await view.click()
  await expect(dialog).toHaveCount(0)
  await expect(page.getByTestId('jegotrip-line').getByText('正在注册托管')).toBeVisible()
  expect(requests).toEqual(['/api/jegotrip/login/attempts'])
})

test('optional email editor clears credentials on mode change; rejected login renews its original receiver revision', async ({ page }) => {
  const receivers = ['app_account_hosting_rejected', 'app_account_authentication_rejected'].map((last_error, index) => ({
    line_id: `app-account-${String(index).repeat(32)}`, provider_id: 'app_voice', revision: index + 2,
    phase: 'authentication_failed', io_cleanup_required: false, last_error,
  }))
  const summaries = receivers.map(({ line_id }, index) => ({ account_id: String(index + 2).repeat(32),
    masked_number: `***${7100 + index}`, masked_login_name: 'A***', voice_line_id: line_id, last_authenticated_at: 1 }))
  let setups = 0
  const targets: unknown[] = []
  await page.route('**/*', async route => {
    const request = route.request(), url = new URL(request.url())
    if (url.hostname !== '127.0.0.1') return route.abort()
    if (!url.pathname.startsWith('/api/')) return route.continue()
    if (request.method() !== 'GET') {
      expect(url.pathname).toBe('/api/jegotrip/login/attempts')
      const input = request.postDataJSON()
      targets.push(input.line_target)
      return route.fulfill({ json: { status: 'ok', data: { attempt_id: input.attempt_id, completed: true,
        line_id: receivers[1].line_id, phase: 'completed' } } })
    }
    if (url.pathname === '/api/jegotrip/login/setup') setups++
    const data = url.pathname === '/api/jegotrip/accounts' ? summaries : url.pathname === '/api/non-3gpp/accounts' ? receivers
      : url.pathname === '/api/jegotrip/login/setup' ? { accepting: true } : []
    return route.fulfill({ json: { status: 'ok', data } })
  })
  await page.goto('/e2e/fixtures/lines.html')
  const panel = page.getByTestId('jegotrip-line')
  await page.getByRole('button', { name: /无忧行.*7100/ }).click()
  await expect(panel.getByText('托管注册被拒')).toBeVisible()
  await expect(panel.getByLabel('无忧行密码')).toHaveCount(0)
  expect(setups).toBe(0)
  await panel.getByRole('button', { name: '修改登录信息' }).click()
  const editor = page.getByRole('dialog')
  await editor.getByLabel('已绑定手机号').fill('123456')
  await editor.getByLabel('无忧行密码').fill('fixture-input')
  await editor.getByRole('checkbox').check()
  await editor.getByRole('combobox').click()
  await page.getByRole('option', { name: '邮箱登录' }).click()
  await expect(editor.getByLabel('登录邮箱')).toHaveValue('')
  await expect(editor.getByLabel('无忧行密码')).toHaveValue('')
  await expect(editor.getByRole('checkbox')).not.toBeChecked()
  await editor.getByRole('button', { name: '取消修改' }).click()
  await expect(editor).toHaveCount(0)
  expect(targets).toEqual([])
  await page.getByRole('button', { name: /无忧行.*7101/ }).click()
  await panel.getByRole('button', { name: '重新认证 / 修改登录信息' }).click()
  const renewal = page.getByRole('dialog')
  await renewal.getByLabel('已绑定手机号').fill('123456')
  await renewal.getByLabel('无忧行密码').fill('fixture-input')
  await renewal.getByRole('checkbox').check()
  await renewal.getByRole('button', { name: '认证并接收' }).click()
  await expect.poll(() => targets).toEqual([{ account_id: summaries[1].account_id, automatic_reception: true,
    receiver: { line_id: receivers[1].line_id, revision: 3 } }])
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
  await expect(panel.getByRole('button', { name: '恢复自动接收' })).toHaveCount(0)
  await panel.getByRole('button', { name: '取消重连并暂停' }).click()
  await expect(panel.getByText('已停止')).toBeVisible()
  await expect(panel.getByRole('button', { name: '恢复自动接收' })).toBeEnabled()
  expect(writes).toEqual([`/api/non-3gpp/accounts/${lineId}/stop`])
})

test('authorization migration preview requires matching target and shows server verification result', async ({ page }) => {
  const id = `app-account-${'a'.repeat(32)}`
  const receiver = { line_id: id, provider_id: 'app_voice', revision: 1, phase: 'stopped', io_cleanup_required: false,
    reception_mode: 'paused' }
  const summary = { account_id: 'b'.repeat(32), masked_number: '***0123', masked_login_name: 'u***',
    voice_line_id: id, last_authenticated_at: 1 }
  const trunk = { enabled: false, registration_mode: 'static_peer', asterisk_host: '', asterisk_port: 5060, local_port: 0,
    username: '', secret: '', context: '', incoming_mode: 'bound_pending', incoming_binding: '', outgoing_binding: '',
    ip_connect_mode: 'gsm_answer', codec_allow: [], register_expiry_secs: 600, vowifi_only: false }
  const settings = { line_id: id, revision: 1, number: '+447700900123', login_label: 'user@example.invalid',
    offline_reception: true, reconnect: null, cleanup_on_disconnect: true, media_configured: false, trunk, secret_set: false,
    call_notifications: false }
  const writes: unknown[] = []
  let failNext = false
  await page.route('**/*', async route => {
    const request = route.request(), url = new URL(request.url())
    if (url.hostname !== '127.0.0.1') return route.abort()
    if (!url.pathname.startsWith('/api/')) return route.continue()
    const path = url.pathname
    if (request.method() === 'POST') {
      expect(path).toBe(`/api/non-3gpp/accounts/${id}/authorization-import`)
      const input = request.postDataJSON()
      writes.push(input)
      expect(input.expected_revision).toBe(receiver.revision)
      expect(input.confirm).toBe(true)
      expect(input.file.device.app_device_uuid).toBe('D5C0199B-1644-4D33-8912-B8BD5AB49224')
      expect(input.file.authorization.app_session_token).toBe('fixture-import-session')
      if (failNext) {
        failNext = false
        return route.fulfill({ json: { status: 'error', message: 'app_login_identity_mismatch' } })
      }
      receiver.revision += 1; settings.revision = receiver.revision
      return route.fulfill({ json: { status: 'ok', data: { line_id: id, revision: receiver.revision, masked_number: '***0123',
        masked_login_name: 'u***', device_uuid: 'D5C0199B-1644-4D33-8912-B8BD5AB49224', exported_at: 1700000000,
        app_version: '8.9.4.0', server_verification: { authentication_code: 1, hosting_enabled: false, local_cs_forward: 1,
          checked_at: 1700000000, phone_credentials_refreshed: true, device_identity_id: 'c'.repeat(32),
          device_identity_revision: 2, unchanged_device_identity: false } } } })
    }
    const data = path === '/api/jegotrip/accounts' ? [summary]
      : path === '/api/non-3gpp/accounts' ? [receiver]
        : path.endsWith('/settings') ? settings
          : path === '/api/jegotrip/login/attempts' ? [] : []
    return route.fulfill({ json: { status: 'ok', data } })
  })
  const migration = (mobile: string) => ({
    format: 'jegotrip-authorization-migration', version: 1, exported_at: 1700000000, source: 'android_root_phone',
    app_version: '8.9.4.0', app_version_code: 8940,
    account: { country_code: '44', mobile, username: 'user@example.invalid', account_id: null },
    device: { app_device_uuid: 'D5C0199B-1644-4D33-8912-B8BD5AB49224' },
    authorization: { app_session_token: 'fixture-import-session' },
  })
  await page.goto('/e2e/fixtures/lines.html')
  await page.getByRole('button', { name: /无忧行.*0123/ }).click()
  const panel = page.getByTestId('jegotrip-line')
  const importPanel = panel.getByTestId('jegotrip-authorization-import')
  await expect(importPanel.getByText('从手机导入授权迁移文件')).toBeVisible()
  const file = importPanel.locator('input[type=file]')
  await file.setInputFiles({ name: 'bad.json', mimeType: 'application/json', buffer: Buffer.from('{}') })
  await expect(importPanel.getByText(/授权迁移文件格式不受支持/)).toBeVisible()
  await file.setInputFiles({ name: 'wrong.json', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify(migration('7700900999'))) })
  await expect(importPanel.getByText(/目标线路/)).toContainText('+447700900123')
  await expect(importPanel.getByText(/文件账号与当前线路约定账号不一致/)).toBeVisible()
  await expect(importPanel.getByRole('button', { name: '确认导入并验证' })).toBeDisabled()
  await file.setInputFiles({ name: 'right.json', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify(migration('7700900123'))) })
  await expect(importPanel.getByText('文件账号 · +44***0123')).toBeVisible()
  await expect(importPanel.getByText(/本地预览不是授权成功/)).toBeVisible()
  await importPanel.getByRole('button', { name: '取消' }).click()
  await expect(importPanel.getByText('文件账号 · +44***0123')).toHaveCount(0)
  expect(writes).toEqual([])
  await file.setInputFiles({ name: 'right.json', mimeType: 'application/json', buffer: Buffer.from(JSON.stringify(migration('7700900123'))) })
  const confirm = importPanel.getByRole('checkbox')
  await expect(confirm).toBeEnabled()
  await confirm.check()
  failNext = true
  await importPanel.getByRole('button', { name: '确认导入并验证' }).click()
  await expect(importPanel.getByText(/文件账号与当前线路账号不一致/)).toBeVisible()
  expect(writes).toHaveLength(1)
  await confirm.check()
  await importPanel.getByRole('button', { name: '确认导入并验证' }).click()
  await expect(importPanel.getByText(/导入完成 · 服务器验证结果/)).toBeVisible()
  await expect(importPanel.getByText(/服务器核对号码 · \*\*\*0123 · authentication_code=1 · 托管业务未开启/)).toBeVisible()
  await expect(importPanel.getByText(/已刷新电话\/SIP凭据/)).toBeVisible()
  expect(writes).toHaveLength(2)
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
