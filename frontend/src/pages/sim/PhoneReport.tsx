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
  const slots = report.slots.map(slot => {
    if (!Number.isSafeInteger(slot?.slot) || slot.slot < 1 || slot.slot > 16) throw new Error()
    const ready = slot.state === 'READY' || slot.state === 'LOADED'
    const code = ready && typeof slot.mcc_mnc === 'string' && /^\d{5,6}$/.test(slot.mcc_mnc) ? ` · 运营商 ${slot.mcc_mnc}` : ''
    return `卡槽 ${slot.slot} · ${ready ? '已就绪' : '未就绪'}${code}`
  })
  const settings = report.sdk_settings as { values?: { AudioCodec?: unknown } } | undefined
  const codecs = settings?.values?.AudioCodec
  const names = Array.isArray(codecs) ? codecs.filter(c => typeof c === 'string' && /^(PCMA|PCMU|G\.?729|OPUS|AMR(-WB)?|EVS)$/i.test(c)).slice(0, 8) : []
  return [slots.join(' / ') || '未读到卡槽状态', names.length ? `音频编码 · ${names.join('、')}` : '未读到音频编码']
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
    <Typography variant="caption" color="text.secondary">报告仅在本机解析，用于核对卡槽和音频设置。新线路仍需本人账号认证。</Typography>
  </Stack>
}
