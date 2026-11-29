import { test, expect, type Page } from '@playwright/test'
const first = 'app-account-0123456789abcdef0123456789abcdef'
const base = `/api/non-3gpp/accounts/${first}`
const path = `${base}/session-aliases/read`
const fixture = '/e2e/fixtures/session-alias.html'
const checkbox = (page: Page) => page.getByRole('checkbox', { name: '授权本次读取别名条数', exact: true })
const button = (page: Page) => page.getByRole('button', { name: '读取别名条数', exact: true })
const observed = (n: number) => `本次读取：${n} 条别名记录。`
const unverified = '本次读取未核实，不显示条数，也不会自动重试。'
const ok = (rows: number) => ({ status: 'ok', message: 'ok', data: { reported_rows: rows } })
async function pictures(page: Page, prefix: string) {
  await page.screenshot({ path: `test-results/jegotrip-device-ui/${prefix}-desktop.png`, fullPage: true, animations: 'disabled' })
  await page.setViewportSize({ width: 390, height: 844 })
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1)).toBe(true)
  await page.screenshot({ path: `test-results/jegotrip-device-ui/${prefix}-mobile.png`, fullPage: true, animations: 'disabled' })
}
// A response which finished on the wire need not honour a later AbortSignal.
// Hold just this browser fetch, including the response body, to test that case.
declare global { interface Window { heldAliasResponses: { signal?: AbortSignal | null; deliver: (n: number) => void }[] } }
async function holdAliasFetch(page: Page) {
  await page.evaluate(() => {
    const original = window.fetch.bind(window); window.heldAliasResponses = []
    window.fetch = (input, init) => {
      if (typeof input !== 'string' || !input.endsWith('/session-aliases/read')) return original(input, init)
      return new Promise<Response>((resolve) => {
        window.heldAliasResponses.push({ signal: init?.signal, deliver: (n) => resolve(new Response(JSON.stringify({ status: 'ok', message: 'ok', data: { reported_rows: n } }), { headers: { 'Content-Type': 'application/json' } })) })
      })
    }
  })
}

test('session alias manual read returns a fresh zero and does not reconcile an outstanding group write', async ({ page }) => {
  const key = `simadmin:relation-pending:v1:${first}`
  const marker = JSON.stringify({ version: 1, intentTag: 'a'.repeat(64), writeTag: 'b'.repeat(64), revision: 1, afterIntent: 0, afterWrite: 0, target: 'buddy', additions: 1, updates: 0, removals: 0 })
  await page.addInitScript(({ k, v }) => localStorage.setItem(k, v), { k: key, v: marker })
  const posts: unknown[] = []; const gets: string[] = []; let accept = false; const errors: string[] = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('dialog', async (d) => { expect(d.message()).toContain('不确认或重放写入'); if (accept) await d.accept(); else await d.dismiss() })
  await page.route((u) => u.pathname.startsWith('/api/'), async (route) => {
    const req = route.request(); const u = new URL(req.url())
    if (req.method() === 'GET') { expect(u.search).toBe('?limit=128'); expect([`${base}/relation-intents`, `${base}/relation-writes`]).toContain(u.pathname); gets.push(u.pathname); await route.fulfill({ json: { status: 'ok', data: [] } }); return }
    expect(req.method()).toBe('POST'); expect(u.search).toBe(''); expect(u.pathname).toBe(path); posts.push(req.postDataJSON()); await route.fulfill({ json: ok(posts.length === 1 ? 2 : 0) })
  })
  await page.setViewportSize({ width: 1280, height: 1000 }); await page.goto(fixture + '?writes'); await expect(button(page)).toBeDisabled(); expect(posts).toEqual([]); expect(gets).toEqual([])
  await page.getByRole('button', { name: '核对所有关系准备与结果（只读）', exact: true }).click(); await expect(page.getByText(/本次关系修改尚未核实/)).toBeVisible()
  await checkbox(page).check(); await button(page).click(); await expect(checkbox(page)).not.toBeChecked(); expect(posts).toEqual([])
  accept = true; await checkbox(page).check(); await button(page).evaluate((node) => { const b = node as HTMLButtonElement; b.click(); b.click() })
  await expect(page.getByText(observed(2), { exact: true })).toBeVisible(); await expect(button(page)).toBeDisabled()
  await checkbox(page).check(); await button(page).click(); await expect(page.getByText(observed(0), { exact: true })).toBeVisible(); await expect(checkbox(page)).not.toBeChecked()
  expect(posts).toEqual(Array(2).fill({ expected_revision: 1, read_consent: true })); expect(gets.sort()).toEqual([`${base}/relation-intents`, `${base}/relation-writes`]); expect(await page.evaluate((k) => localStorage.getItem(k), key)).toBe(marker)
  await expect(page.getByRole('button', { name: '执行本次群组管理 WRITE', exact: true })).toBeDisabled(); expect(errors).toEqual([]); await pictures(page, 'session-alias-zero')
})
test('session alias drops an old ABA reply and invalidates consent on revision stop or opt out', async ({ page }) => {
  page.on('dialog', async (d) => { await d.accept() }); await page.setViewportSize({ width: 1280, height: 1000 }); await page.goto(fixture); await holdAliasFetch(page)
  await checkbox(page).check(); await button(page).click(); await expect(page.getByRole('status')).toHaveText('等候本次读取结果…')
  for (let i = 0; i < 2; i++) await page.getByRole('button', { name: '切换夹具账号' }).click()
  await expect(checkbox(page)).not.toBeChecked(); expect(await page.evaluate(() => window.heldAliasResponses[0].signal?.aborted)).toBe(true)
  await checkbox(page).check(); await button(page).click(); await page.evaluate(() => window.heldAliasResponses[1].deliver(3)); await expect(page.getByText(observed(3))).toBeVisible()
  await page.evaluate(async () => { window.heldAliasResponses[0].deliver(99); await new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r()))) }); await expect(page.getByText(observed(99))).toHaveCount(0); await expect(page.getByText(observed(3))).toBeVisible()
  await checkbox(page).check(); await page.getByRole('button', { name: '切换夹具版本' }).click(); await expect(checkbox(page)).not.toBeChecked(); await expect(button(page)).toBeDisabled()
  await page.getByRole('button', { name: '切换夹具安装状态' }).click(); await expect(button(page)).toHaveCount(0); await page.getByRole('button', { name: '切换夹具安装状态' }).click(); await checkbox(page).check()
  await page.getByRole('button', { name: '切换夹具托管状态' }).click(); await expect(checkbox(page)).toBeDisabled(); await expect(checkbox(page)).not.toBeChecked(); await expect(button(page)).toBeDisabled(); expect(await page.evaluate(() => window.heldAliasResponses.length)).toBe(2); await pictures(page, 'session-alias-stopped')
})
test('session alias rejects private errors malformed successes and a late body after timeout without retry', async ({ page }) => {
  let calls = 0; page.on('dialog', async (d) => { await d.accept() }); await page.setViewportSize({ width: 1280, height: 1000 })
  await page.route((u) => u.pathname.startsWith('/api/'), async (route) => {
    expect(route.request().method()).toBe('POST'); expect(new URL(route.request().url()).pathname).toBe(path); calls++
    if (calls === 1) await route.fulfill({ json: { ...ok(0), data: { reported_rows: 0, aliases: ['private-do-not-show'] } } })
    else await route.fulfill({ status: 401, json: { status: 'error', message: 'private-do-not-show' } })
  })
  await page.goto(fixture); for (let i = 0; i < 2; i++) { await checkbox(page).check(); await button(page).click(); await expect(page.getByText(unverified)).toBeVisible(); await expect(button(page)).toBeDisabled() }
  expect(calls).toBe(2); await expect(page).toHaveURL(new RegExp('session-alias\\.html$')); await expect(page.getByText(/private-do-not-show/)).toHaveCount(0); await expect(page.getByText(observed(0))).toHaveCount(0)
  await holdAliasFetch(page); await page.clock.install(); await checkbox(page).check(); await button(page).click(); await expect(page.getByRole('status')).toHaveText('等候本次读取结果…'); await page.clock.fastForward(10001)
  await expect(page.getByText(unverified)).toBeVisible(); expect(await page.evaluate(() => window.heldAliasResponses[0].signal?.aborted)).toBe(true); await page.evaluate(() => window.heldAliasResponses[0].deliver(77)); await page.clock.runFor(50); await expect(page.getByText(observed(77))).toHaveCount(0); await expect(page.getByText(unverified)).toBeVisible(); expect(await page.evaluate(() => window.heldAliasResponses.length)).toBe(1); await pictures(page, 'session-alias-unverified')
})
