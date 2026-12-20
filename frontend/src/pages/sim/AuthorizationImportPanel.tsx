import { useEffect, useRef, useState } from 'react'
import { Alert, Box, Button, Checkbox, FormControlLabel, Stack, Typography } from '@mui/material'
import { api, type JegotripAuthorizationImportResult, type JegotripAuthorizationMigration } from '../../api/current'
import {
  authorizationImportError, maskedMigrationAccount, migrationIdentityLine,
  parseAuthorizationMigration, targetIdentityLine,
} from '../../policies/authorizationMigration'

type Props = {
  lineId: string
  revision: number
  number?: string | null
  disabled: boolean
  onImported: () => void
}

export default function AuthorizationImportPanel({ lineId, revision, number, disabled, onImported }: Props) {
  const [file, setFile] = useState<JegotripAuthorizationMigration>()
  const [parseError, setParseError] = useState('')
  const [reading, setReading] = useState(false)
  const [confirm, setConfirm] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [result, setResult] = useState<JegotripAuthorizationImportResult>()
  const fileGeneration = useRef(0)
  const mounted = useRef(true)
  useEffect(() => { mounted.current = true; return () => { mounted.current = false } }, [])

  const target = targetIdentityLine(number)
  const fileIdentity = file ? migrationIdentityLine(file) : null
  const matches = !!file && !!target && fileIdentity === target
  const locked = disabled || busy || reading
  const clear = () => {
    fileGeneration.current += 1
    setFile(undefined); setParseError(''); setReading(false); setConfirm(false); setResult(undefined); setError('')
  }
  const read = (selected: File | undefined) => {
    fileGeneration.current += 1
    const current = fileGeneration.current
    setFile(undefined); setParseError(''); setConfirm(false); setResult(undefined); setError('')
    if (!selected) { setReading(false); return }
    if (!selected.size || selected.size > 256 * 1024) {
      setReading(false); setParseError('请选择 read_phone.py --export-migration 生成的 JSON 文件（不超过 256 KiB）。'); return
    }
    setReading(true)
    void selected.text().then((text) => {
      if (!mounted.current || current !== fileGeneration.current) return
      try { setFile(parseAuthorizationMigration(text)) }
      catch { setParseError('授权迁移文件格式不受支持或已损坏。') }
    }).catch(() => {
      if (mounted.current && current === fileGeneration.current) setParseError('无法读取所选授权迁移文件。')
    }).finally(() => {
      if (mounted.current && current === fileGeneration.current) setReading(false)
    })
  }
  const submit = async () => {
    if (!file || !confirm || !matches || locked) return
    setBusy(true); setError(''); setResult(undefined)
    try {
      const response = await api.importJegotripAuthorization(lineId, { expected_revision: revision, confirm: true, file })
      if (!response.data || response.data.line_id !== lineId || response.data.server_verification.authentication_code !== 1
        || typeof response.data.server_verification.hosting_enabled !== 'boolean') throw new Error('app_login_response_invalid')
      if (mounted.current) {
        setResult(response.data); setConfirm(false)
      }
      onImported()
    } catch (failure) {
      if (mounted.current) setError(authorizationImportError(failure))
    } finally {
      if (mounted.current) setBusy(false)
    }
  }

  return <Stack spacing={1} data-testid="jegotrip-authorization-import">
    <Typography variant="subtitle2">从手机导入授权迁移文件</Typography>
    <Typography variant="caption" color="text.secondary">
      使用独立脚本导出的当前账号文件。文件包含手机 App UUID 与既有 App 会话；导入前由服务器核对账号、设备授信和托管状态，仅刷新本线路凭证，不会自动开通远端业务或启动接收器。
    </Typography>
    <Stack direction={{ xs: 'column', sm: 'row' }} spacing={1}>
      <Button component="label" size="small" variant="outlined" disabled={locked}>
        {file ? '重新选择授权迁移文件' : '选择手机授权迁移文件'}
        <input type="file" accept=".json,application/json" hidden disabled={locked} aria-label="选择手机授权迁移文件"
          onChange={(event) => { const selected = event.target.files?.[0]; event.target.value = ''; read(selected) }} />
      </Button>
      {(file || parseError) && <Button size="small" disabled={busy} onClick={clear}>取消</Button>}
      {reading && <Typography variant="body2" role="status">正在读取本地文件…</Typography>}
    </Stack>
    {parseError && <Alert severity="warning">{parseError}</Alert>}
    {file && <Alert severity={matches ? 'info' : 'warning'}>
      <Typography variant="body2">文件账号 · {maskedMigrationAccount(file)}</Typography>
      <Typography variant="body2">文件 App UUID · {file.device.app_device_uuid}</Typography>
      <Typography variant="body2">导出时间 · {new Date(file.exported_at * 1000).toLocaleString()}{file.app_version ? ` · 手机版本 ${file.app_version}` : ''}</Typography>
      <Typography variant="body2">目标线路 · {number || '号码尚未加载'}</Typography>
      {!matches && <Typography variant="body2">文件账号与当前线路约定账号不一致，或线路号码尚未加载，不能导入。请确认选择的是对应账号和线路。</Typography>}
      <Typography variant="caption">本地预览不是授权成功；确认后仍须服务器验证结果。</Typography>
    </Alert>}
    {file && <FormControlLabel disabled={!matches || locked} control={<Checkbox checked={confirm} disabled={!matches || locked}
      onChange={(_, value) => setConfirm(value)} />} label="我确认此文件属于当前线路账号，并授权服务器核对及刷新本线路凭证" />}
    {file && <Box>
      <Button size="small" variant="contained" disabled={!matches || !confirm || locked} onClick={() => { void submit() }}>
        {busy ? '正在验证并导入…' : '确认导入并验证'}
      </Button>
    </Box>}
    {error && <Alert severity="warning">{error}</Alert>}
    {result && <Alert severity="success">
      <Typography variant="subtitle2">导入完成 · 服务器验证结果</Typography>
      <Typography variant="body2">服务器核对号码 · {result.masked_number} · authentication_code={result.server_verification.authentication_code} · 托管业务{result.server_verification.hosting_enabled ? '已开启' : '未开启'}</Typography>
      <Typography variant="body2">App UUID · {result.device_uuid} · {result.server_verification.phone_credentials_refreshed ? '已刷新电话/SIP凭据' : '未刷新凭据'} · {result.server_verification.unchanged_device_identity ? '设备标识未变化' : '设备标识已更新'}</Typography>
      <Typography variant="caption">验证时间 · {new Date(result.server_verification.checked_at * 1000).toLocaleString()} · 线路配置版本 {result.revision}；未自动开通业务、未启动接收器。</Typography>
    </Alert>}
  </Stack>
}
