import type { BasebandRestartResponse, EsimCommandResponse, EsimProfile } from '../api/contracts'

export function esimProfileActive(profile: Pick<EsimProfile, 'state'>): boolean {
  return ['active', 'enabled', '1', 'true'].includes(profile.state.trim().toLowerCase())
}

export function esimSwitchBlockReason(profile: EsimProfile, profiles: readonly EsimProfile[]): string | null {
  if (esimProfileActive(profile)) return '已启用'
  if (!profile.iccid || !['disabled', 'inactive', '0', 'false'].includes(profile.state.trim().toLowerCase())) return '状态不可切换'
  if (profiles.some((item) => esimProfileActive(item) && item.disable_allowed === false)) return '当前配置不允许停用'
  return null
}

export type EsimQuickSwitchApi = {
  profiles: (lineId: string, cardOnly?: boolean) => Promise<EsimProfile[]>
  progress: (lineId: string) => Promise<BasebandRestartResponse>
  enable: (lineId: string, iccid: string) => Promise<EsimCommandResponse>
  delay: (milliseconds: number) => Promise<void>
}

/** Exactly one enable request, followed only by bounded read-only observation.
 * "task accepted" is not "profile enabled"; only fresh readback confirms it. */
export async function switchEsimProfile(
  api: EsimQuickSwitchApi,
  lineId: string,
  iccid: string,
  isCurrent: () => boolean,
  options: { maxPolls?: number; now?: () => number; onStage?: (label: string) => void } = {},
): Promise<EsimProfile[]> {
  const ensureCurrent = () => { if (!isCurrent()) throw new Error('线路已变化，停止界面等待；已提交的切换可能仍在后台执行') }
  const now = options.now ?? Date.now
  ensureCurrent()
  options.onStage?.('正在检查线路是否空闲')
  const idle = await api.progress(lineId)
  ensureCurrent()
  if (idle.running) throw new Error('当前线路正在切换或恢复，请等待完成')
  options.onStage?.('正在读取卡内配置')
  const before = await api.profiles(lineId, true)
  ensureCurrent()
  const target = before.find((profile) => profile.iccid === iccid)
  if (!target) throw new Error('未找到此配置，请刷新列表')
  if (before.filter(profile => profile.iccid === iccid).length !== 1) throw new Error('卡内配置编号重复，请刷新确认')
  // A different window can start maintenance while lpac is reading the card.
  const latest = await api.progress(lineId)
  ensureCurrent()
  if (latest.running) throw new Error('当前线路正在切换或恢复，请等待完成')
  if (esimProfileActive(target)) return before
  const blocked = esimSwitchBlockReason(target, before)
  if (blocked) throw new Error(blocked)
  options.onStage?.('正在等待线路释放并提交切换')
  let accepted: EsimCommandResponse | undefined
  try {
    accepted = await api.enable(lineId, iccid)
  } catch (error) {
    // Losing the HTTP reply can coincide with modem recovery. Only observe
    // the same line from here. A definite rejection must be reported as-is.
    if (!(error instanceof TypeError || error instanceof SyntaxError) && !(error instanceof Error && /timed out|timeout|network error|connection lost|未读取到 eSIM 响应/i.test(error.message))) throw error
    options.onStage?.('未收到提交回执，正在核对设备状态')
  }
  ensureCurrent()
  if (accepted && (accepted.code !== 0 || !['', 'ok', 'success'].includes(accepted.status.toLowerCase()))) {
    throw new Error(accepted.msg || '切换请求未被接受')
  }
  const deadline = now() + 180_000
  let observedRunning = false
  let idleReads = 0
  let readErrors = 0
  const uncertain = '切换尚未确认，后台可能仍在执行；请刷新查看，不要重复提交'
  for (let count = 0; count < (options.maxPolls ?? 90) && now() < deadline; count++) {
    ensureCurrent()
    let progress: BasebandRestartResponse
    try { progress = await api.progress(lineId) }
    catch {
      ensureCurrent()
      if (++readErrors >= 3) throw new Error(uncertain)
      options.onStage?.('设备暂时不可达，正在等待状态恢复')
      await api.delay(2000)
      continue
    }
    ensureCurrent()
    observedRunning ||= progress.running
    const failure = progress.steps.find((step) => step.status === 'error')
    if (failure && (accepted || observedRunning)) throw new Error(failure.detail || `${failure.step}失败，请刷新确认当前配置`)
    if (progress.running) {
      readErrors = idleReads = 0
      options.onStage?.(progress.steps.some(step => step.step === '启用 eSIM Profile' && step.status === 'ok')
        ? '配置已写入，正在恢复基带与网络' : '设备正在切换配置')
    } else {
      options.onStage?.('正在回读当前启用的配置')
      let profiles: EsimProfile[]
      try { profiles = await api.profiles(lineId, true) }
      catch {
        ensureCurrent()
        if (++readErrors >= 3) throw new Error(uncertain)
        options.onStage?.('读卡通道恢复中，正在等待回读')
        await api.delay(2000)
        continue
      }
      ensureCurrent()
      readErrors = 0
      if (profiles.filter(profile => profile.iccid === iccid).length === 1
        && profiles.some((profile) => profile.iccid === iccid && esimProfileActive(profile))) return profiles
      // Do not hammer lpac for three minutes when the modem is already idle.
      if (++idleReads >= 3) throw new Error(uncertain)
    }
    await api.delay(Math.max(0, Math.min(2000, deadline - now())))
  }
  throw new Error(uncertain)
}
