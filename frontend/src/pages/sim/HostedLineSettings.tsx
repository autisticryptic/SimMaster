import { useEffect, useRef, useState } from 'react'
import { Alert, Box, Button, CircularProgress, FormControlLabel, Stack, Switch, TextField, Typography } from '@mui/material'
import { api, type AppAccountView, type HostedChange, type HostedLineSettings as Settings } from '../../api/current'
import TrunkProfileDialog from './TrunkProfileDialog'

export type LineIdentity = Pick<Settings, 'line_id' | 'revision' | 'number' | 'login_label' | 'last_check'> & { checkKey: string }

type Props = {
  receiver: AppAccountView
  page: 'ims' | 'overview' | 'notifications'
  locked: boolean
  refresh: () => void
  checkKey: string
  onIdentity: (value: LineIdentity) => void
}

function settingsError(error: unknown) {
  switch (error instanceof Error ? error.message : '') {
    case 'app_account_revision_conflict': return '线路配置已变化，请刷新后重新检查。'
    case 'app_account_stop_before_replace': return '请先停止接收并等待线路释放。'
    case 'app_account_media_required': return '请先为此线路设置通话媒体。'
    case 'app_account_trunk_secret_required': return '更换服务器、用户名或注册模式时，请重新填写鉴权密码。'
    case 'app_account_call_configuration_invalid': return '通话配置无效，请检查媒体参数、端口和呼入绑定。'
    case 'app_account_configuration_invalid': return '设置与当前线路不兼容，请检查线路配置。'
    default: return '未能确认设置已保存，请重新读取线路状态。'
  }
}

export default function HostedLineSettings({ receiver, page, locked, refresh, checkKey, onIdentity }: Props) {
  const { line_id: id, revision } = receiver
  const [data, setData] = useState<Settings>()
  const [error, setError] = useState('')
  const [readError, setReadError] = useState(false)
  const [saving, setSaving] = useState(false)
  const [reload, setReload] = useState(0)
  const [editing, setEditing] = useState(false)
  const [notice, setNotice] = useState('')
  const writing = useRef(false)
  const current = useRef(false)
  const fileGeneration = useRef(0)
  const [media, setMedia] = useState<unknown>()
  useEffect(() => {
    let active = true
    current.current = true
    setReadError(false)
    void api.getHostedSettings(id).then(({ data: value }) => {
      if (!active) return
      if (!value || value.line_id !== id || value.revision !== revision || !Array.isArray(value.trunk?.codec_allow)) throw new Error()
      onIdentity({ line_id: id, revision, number: value.number, login_label: value.login_label, last_check: value.last_check, checkKey })
      // A terminal login attempt may update the observations without changing
      // the configuration. Do not replace an unsaved reconnect draft on refresh.
      setData(previous => previous?.line_id === id && previous.revision >= revision ? previous : value)
    }).catch(() => { if (active) setReadError(true) })
    return () => { active = false; current.current = false }
  }, [id, revision, reload, checkKey, onIdentity])

  const save = async (change: HostedChange) => {
    if (!data || locked || writing.current || data.revision !== revision) throw new Error('请先停止接收并刷新线路。')
    writing.current = true
    setSaving(true); setError(''); setNotice('')
    try {
      const result = await api.saveHostedSettings(id, revision, change)
      if (!result.data || result.data.line_id !== id || result.data.revision !== revision + 1) throw new Error()
      if (current.current) {
        setData(result.data); setMedia(undefined)
        setNotice('已保存，下次启动接收时生效。')
      }
      refresh()
    } catch (e) {
      throw new Error(settingsError(e))
    } finally { writing.current = false; if (current.current) setSaving(false) }
  }
  const submit = (change: HostedChange) => { void save(change).catch((e: Error) => setError(e.message)) }
  const readMedia = async (file: File) => {
    const version = ++fileGeneration.current
    setMedia(undefined); setError('')
    try {
      if (!file.size || file.size > 256 * 1024) throw new Error()
      const input = JSON.parse(await file.text())
      if (!input || typeof input.authority !== 'string' || !input.root_der_base64 || !input.audio_bind_ip || !Array.isArray(input.routing)
        || input.allow_plain_media !== true || input.trunk || input.outbound_calls || input.trunk_outbound || input.call_notifications) throw new Error()
      if (current.current && version === fileGeneration.current) setMedia(input)
    } catch { if (current.current && version === fileGeneration.current) setError('请选择此线路的通话媒体 JSON，手机报告不含媒体证书与路由。') }
  }
  const readWarning = readError && <Alert severity="warning" action={<Button onClick={() => { refresh(); setReload(v => v + 1) }}>重试</Button>}>无法读取当前线路的设置和核验记录。</Alert>
  if (!data || data.line_id !== id) return readWarning || <CircularProgress size={20} />
  const disabled = locked || saving || readError || data.revision !== revision
  const { reconnect, trunk } = data
  const invalid = reconnect && (!Number.isInteger(reconnect.max_attempts) || reconnect.max_attempts < 1 || reconnect.max_attempts > 16
    || !Number.isInteger(reconnect.initial_delay_ms) || reconnect.initial_delay_ms < 1000 || reconnect.initial_delay_ms > 600000
    || !Number.isInteger(reconnect.max_delay_ms) || reconnect.max_delay_ms < reconnect.initial_delay_ms || reconnect.max_delay_ms > 3600000)
  return <Stack spacing={1.5}>
    {readWarning}
    {locked && <Typography variant="caption" color="text.secondary">修改设置前请先在概览暂停接收。</Typography>}
    {error && <Alert severity="warning">{error}</Alert>}
    {notice && <Alert severity="success">{notice}</Alert>}
    {page === 'ims' && <>
      <Stack direction="row" justifyContent="space-between" alignItems="center" gap={1}>
        <Box>
          <Typography variant="subtitle2">Trunk 注册</Typography>
          <Typography variant="body2" color="text.secondary">{trunk.asterisk_host ? `${trunk.enabled ? '已启用' : '未启用'} · ${trunk.asterisk_host}:${trunk.asterisk_port} · 分机 ${trunk.incoming_binding || '未填写'}` : '尚未配置分机'}</Typography>
        </Box>
        <Button variant="outlined" size="small" disabled={disabled} onClick={() => setEditing(true)}>配置 Trunk</Button>
      </Stack>
      <Typography variant="body2">无忧行来电 → 410 → Asterisk / FreePBX → Linphone 分机</Typography>
      {!data.media_configured && <Alert severity="info">
        此线路缺少通话媒体配置。可先保存停用的 Trunk 草稿，启用前需导入可信的媒体配置。音频通过 RTP 明文转发，请使用可信网络。
        <Box mt={1}><Button component="label" disabled={disabled} size="small" variant="outlined">选择媒体配置
          <input type="file" accept=".json,application/json" hidden disabled={disabled} onChange={e => {
            const file = e.target.files?.[0]; e.target.value = ''; if (file) void readMedia(file)
          }} />
        </Button></Box>
        {media !== undefined && <Stack direction="row" alignItems="center" gap={1}>
          <Button disabled={disabled} onClick={() => submit({ kind: 'trunk', trunk, media })}>导入并启用来电控制</Button>
          <Button disabled={saving} onClick={() => setMedia(undefined)}>取消</Button>
        </Stack>}
      </Alert>}
      {editing && <TrunkProfileDialog open line={data} onClose={() => setEditing(false)}
        hosted={{ mediaConfigured: data.media_configured, save: profile => save({ kind: 'trunk', trunk: profile }) }} />}
    </>}
    {page === 'overview' && <>
      <FormControlLabel label="断线后自动重连" control={<Switch checked={!!reconnect} disabled={disabled}
        onChange={(_, v) => setData({ ...data,
          reconnect: v ? { max_attempts: 5, initial_delay_ms: 5000, max_delay_ms: 60000 } : null })} />} />
      {reconnect && <Stack direction={{ xs: 'column', sm: 'row' }} gap={1.5}>
        <TextField size="small" type="number" label="最多尝试次数" disabled={disabled} value={reconnect.max_attempts}
          onChange={e => setData({ ...data, reconnect: { ...reconnect, max_attempts: Number(e.target.value) } })} />
        <TextField size="small" type="number" label="首次等待（秒）" disabled={disabled} value={reconnect.initial_delay_ms / 1000}
          onChange={e => setData({ ...data, reconnect: { ...reconnect, initial_delay_ms: Number(e.target.value) * 1000 } })} />
        <TextField size="small" type="number" label="最长等待（秒）" disabled={disabled} value={reconnect.max_delay_ms / 1000}
          onChange={e => setData({ ...data, reconnect: { ...reconnect, max_delay_ms: Number(e.target.value) * 1000 } })} />
      </Stack>}
      {invalid && <Alert severity="warning">可尝试 1 至 16 次。首次等待 1 至 600 秒，最长等待不得小于首次等待且不超过 3600 秒。</Alert>}
      <Typography variant="caption" color="text.secondary">仅重试临时断线。服务端拒绝、会话撤销或 SDK 凭据过期时暂停接收。</Typography>
      <Button sx={{ alignSelf: 'flex-start' }} variant="contained" disabled={disabled || !!invalid} onClick={() => submit({ kind: 'reconnect', reconnect })}>保存重连设置</Button>
    </>}
    {page === 'notifications' && data.media_configured && <FormControlLabel label="允许按本线路规则转发来电通知" control={<Switch
      checked={data.call_notifications} disabled={disabled} onChange={(_, enabled) => submit({ kind: 'call_notifications', enabled })} />} />}
  </Stack>
}
