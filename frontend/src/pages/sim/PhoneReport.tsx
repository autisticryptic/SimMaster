import { useRef, useState } from 'react'
import { Alert, Button, Stack, Typography } from '@mui/material'
import { UploadFile } from '@mui/icons-material'

// Only display the non-secret observations emitted by read_phone.py. Never
// spread the selected JSON into an API request or infer an account from a SIM.
function describe(input: unknown): string[] {
  if (!input || typeof input !== 'object') throw new Error()
  const report = input as Record<string, unknown>
  if (report.package !== 'com.cmi.jegotrip' || !Array.isArray(report.slots) || report.slots.length > 16
    || report.hosting_status !== 'not_checked') throw new Error()
  const seen = new Set<number>()
  const slots = report.slots.map(slot => {
    if (!Number.isSafeInteger(slot?.slot) || slot.slot < 1 || slot.slot > 16 || seen.has(slot.slot)) throw new Error()
    seen.add(slot.slot)
    const ready = slot.state === 'READY' || slot.state === 'LOADED'
    const code = ready && typeof slot.mcc_mnc === 'string' && /^\d{5,6}$/.test(slot.mcc_mnc) ? ` · 运营商 ${slot.mcc_mnc}` : ''
    return `卡槽 ${slot.slot} · ${ready ? '已就绪' : '未就绪'}${code}`
  })
  const rows = [slots.join(' / ') || '未读到卡槽状态']
  if (typeof report.app_version === 'string' && /^\d{1,4}(\.\d{1,4}){1,4}$/.test(report.app_version)) {
    rows.push(`手机无忧行版本 · ${report.app_version}（仅供参考）`)
  }
  if (report.app_process === 'seen') rows.push('采集时检测到无忧行进程。请先确认手机端没有同时接收。')
  const settings = report.sdk_settings as { state?: unknown; scan?: Record<string, unknown>; values?: Record<string, unknown> } | undefined
  if (settings?.scan !== undefined) {
    const { files, readable, xml_like: xml, limited } = settings.scan
    if (typeof files !== 'number' || typeof readable !== 'number' || typeof xml !== 'number'
      || ![files, readable, xml].every(Number.isSafeInteger) || typeof limited !== 'boolean'
      || xml < 0 || xml > readable || readable > files || files > 16 || (limited && files !== 16)) throw new Error()
    rows.push(`扫描 ${files} 份配置 · 可读取 ${readable} 份 · 可识别 XML 标记 ${xml} 份${limited ? '（已达到扫描上限）' : ''}`)
  }
  switch (settings?.state) {
    case 'not_requested': return [...rows, '未请求读取连接和音频设置。']
    case 'no_files': return [...rows, '未找到匹配的配置文件。']
    case 'unavailable': return [...rows, '配置目录或文件不可读，或扫描中断。请检查手机权限。']
    case 'unrecognized_format': return [...rows, '能读取文件，但未识别出配置格式。']
    case 'no_readable_fields': return [...rows, '未识别到连接或音频设置，不能据此判断托管状态。']
    case undefined: case 'observed': break // Original reports had no scan summary.
    default: throw new Error()
  }
  const codecs = settings?.values?.AudioCodec
  const names = Array.isArray(codecs) ? codecs.filter(c => typeof c === 'string' && /^(PCMA|PCMU|G\.?729|OPUS|AMR(-WB)?|EVS)$/i.test(c)).slice(0, 8) : []
  rows.push(names.length ? `音频编码 · ${names.join('、')}` : '未读到音频编码')
  for (const [key, label] of [['TlsOnly', '仅 TLS'], ['AlwaysTryAlive', '保活'], ['RTCPPortMultiplex', 'RTCP 端口复用'], ['PacketTime', '音频打包时间']]) {
    const values = settings?.values?.[key]
    if (!Array.isArray(values) || !values.length || values.length > 16
      || !values.every(n => Number.isSafeInteger(n) && n >= 0 && n <= 99999)) continue
    if (values.length > 1) rows.push(`${label} · 多份配置不一致，未选用`)
    else if (key === 'PacketTime') rows.push(`${label} · ${values[0]} ms`)
    else if (values[0] <= 1) rows.push(`${label} · ${values[0] ? '开启' : '关闭'}`)
  }
  return rows
}

export default function PhoneReport({ disabled }: { disabled: boolean }) {
  const generation = useRef(0)
  const [rows, setRows] = useState<string[]>()
  const [invalid, setInvalid] = useState(false)
  const read = async (file: File) => {
    const current = ++generation.current
    setRows(undefined); setInvalid(false)
    try {
      if (!file.size || file.size > 256 * 1024) throw new Error()
      const values = describe(JSON.parse(await file.text()))
      if (current === generation.current) setRows(values)
    } catch { if (current === generation.current) setInvalid(true) }
  }
  return <Stack spacing={1}>
    <Button component="label" variant="outlined" disabled={disabled} startIcon={<UploadFile />}>
      {rows ? '重新选择手机报告' : '选择 ADB 手机报告（可选）'}
      <input type="file" accept="application/json,.json" hidden disabled={disabled} onChange={event => {
        const file = event.target.files?.[0]; event.target.value = ''; if (file) void read(file)
      }} />
    </Button>
    {invalid && <Alert severity="warning">请选择 read_phone.py 生成的 JSON 文件（不超过 256 KiB）。</Alert>}
    {rows && <Alert severity="info">{rows.map(row => <div key={row}>{row}</div>)}</Alert>}
    <Typography variant="caption" color="text.secondary">报告只在浏览器里预览，不上传或覆盖线路设置。卡槽不等于托管号码，请用目标号码的无忧行账号认证。</Typography>
  </Stack>
}
