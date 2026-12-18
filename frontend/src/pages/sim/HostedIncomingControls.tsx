import { useRef, useState } from 'react'
import { Alert, Button, Stack, TextField, Typography } from '@mui/material'
import { api } from '../../api/current'
import { hostedAudioAnswer, type HostedIncomingCall } from '../../policies/sdkInviteNotifications'

type Props = {
  lineId: string
  revision: number
  call: HostedIncomingCall
  busy: boolean
  refresh: () => void
}
type Action = 'answer' | 'reject' | 'hangup'

// Mounted only on external RTP lines and keyed to a single local call.
// Neither the user's SDP nor the response is persisted across calls.
export default function HostedIncomingControls({ lineId, revision, call, busy, refresh }: Props) {
  const [draft, setDraft] = useState('')
  const [open, setOpen] = useState(false)
  const [pending, setPending] = useState<Action>()
  const [message, setMessage] = useState('')
  const writing = useRef(false)
  const ringing = call.phase === 'ringing'
  const answer = ringing && open ? hostedAudioAnswer(draft) : undefined
  const disabled = busy || !!pending
  const submit = async (action: Action) => {
    if (disabled || writing.current || document.hidden || !Number.isSafeInteger(revision) || revision < 1) return
    if (ringing ? action === 'hangup' : action !== 'hangup') return
    if (action === 'answer' && !answer) return
    writing.current = true
    setPending(action); setMessage('')
    try {
      if (action === 'answer' && answer) await api.answerHostedCall(lineId, revision, call.id, answer.body)
      else if (action === 'reject') await api.rejectHostedCall(lineId, revision, call.id)
      else if (action === 'hangup') await api.endHostedCall(lineId, revision, call.id)
      setDraft(''); setOpen(false)
    } catch (cause) {
      const code = cause instanceof Error ? cause.message : ''
      if (action === 'answer' && (code === 'jegotrip_media_configuration_invalid' || code === 'jegotrip_media_protocol_invalid')) {
        setMessage('音频参数不匹配。若仍在响铃，请核对接听端地址、端口和编码。')
      } else if (code === 'app_account_call_operation_pending' || code === 'app_account_call_scope_invalid') {
        setMessage('通话状态已变化，请查看最新进度。')
      } else setMessage('未确认操作结果，请查看最新通话状态。没有自动重试。')
    } finally {
      writing.current = false; setPending(undefined); refresh()
    }
  }
  return <Stack spacing={1}>
    {ringing && open && <>
      <Typography variant="body2">请在可信网络中使用自己的 RTP 接听端。浏览器只控制接听，声音由外部设备收发。</Typography>
      {call.localPort && <Typography variant="body2">本机音频端口 {call.localPort} · {call.codecs.join('、') || '请核对来电编码'}</Typography>}
      <TextField label="接听端 SDP" size="small" multiline minRows={3} maxRows={7} autoComplete="off"
        value={draft} disabled={disabled} onChange={e => setDraft(e.target.value)}
        helperText="填写接听端的应答，包含一个 c= 地址、单路 RTP/AVP 音频和 a=rtcp-mux。" />
      {answer && <Typography variant="body2" role="status">明文 RTP 将发往 {answer.destination}</Typography>}
    </>}
    <Stack direction="row" gap={1} flexWrap="wrap">
      {ringing ? <>
        {open && <Button size="small" variant="contained" disabled={disabled || !answer} onClick={() => void submit('answer')}>确认接听</Button>}
        <Button size="small" variant={open ? 'outlined' : 'contained'} disabled={disabled} onClick={() => {
          setOpen(!open); setDraft(''); setMessage('')
        }}>{open ? '取消填写' : '接听来电'}</Button>
        <Button size="small" variant="outlined" color="error" disabled={disabled} onClick={() => void submit('reject')}>拒接来电</Button>
      </> : <Button size="small" variant="outlined" color="error" disabled={disabled} onClick={() => void submit('hangup')}>挂断来电</Button>}
    </Stack>
    {pending && <Typography role="status" variant="body2">正在等待通话操作结果…</Typography>}
    {message && <Alert severity="warning">{message}</Alert>}
  </Stack>
}
