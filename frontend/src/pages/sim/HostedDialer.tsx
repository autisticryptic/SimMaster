import { useEffect, useRef, useState } from 'react'
import { Alert, Button, Stack, TextField, Typography } from '@mui/material'
import { api } from '../../api/current'

type Props = { lineId: string; revision: number; busy: boolean }
type Review = { target: string; confirmation: string; expires: number }

export default function HostedDialer({ lineId, revision, busy }: Props) {
  const [open, setOpen] = useState(false)
  const [target, setTarget] = useState('')
  const [sdp, setSdp] = useState('')
  const [review, setReview] = useState<Review>()
  const [working, setWorking] = useState(false)
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')
  const writing = useRef(false)
  useEffect(() => {
    if (!review) return
    const timer = setTimeout(() => { setReview(undefined); setError('确认已过期，请重新核对号码。') }, Math.max(0, review.expires - Date.now()))
    return () => clearTimeout(timer)
  }, [review])
  const submit = async () => {
    if (busy || writing.current) return
    writing.current = true
    setWorking(true); setNotice(''); setError('')
    try {
      if (!review) {
        const expires = Date.now() + 60000
        const body = sdp.replace(/\r?\n/g, '\r\n').trimEnd() + '\r\n'
        const { data } = await api.prepareHostedCall(lineId, revision, target, body)
        if (!data || typeof data.confirmation !== 'string' || !/^[a-f0-9]{32}$/.test(data.confirmation)) throw new Error()
        setReview({ target, confirmation: data.confirmation, expires })
      } else {
        setReview(undefined)
        if (Date.now() >= review.expires) { setError('确认已过期，请重新核对号码。'); return }
        await api.startHostedCall(lineId, revision, review.target, review.confirmation)
        setOpen(false); setSdp(''); setTarget(''); setNotice('呼叫已创建，可在本线路的通话记录中查看进度或挂断。')
      }
    } catch (cause) {
      const code = cause instanceof Error ? cause.message : ''
      if (!review) setError('尚未拨号，请核对外部音频端的 SDP、号码和线路状态。')
      else if (code === 'app_account_call_rejected') setError('服务端拒绝了外呼，请核对套餐或号码限制。')
      else if (code === 'app_account_outbound_confirmation_required') setError('本次确认已失效，请重新核对号码。')
      else setError('未确认外呼结果。请先核对通话记录，避免重复拨号。')
    } finally { writing.current = false; setWorking(false) }
  }
  return <Stack spacing={1}>
    <Button variant="outlined" size="small" sx={{ alignSelf: 'flex-start' }} disabled={working || (!open && busy)} onClick={() => {
      setOpen(!open); setTarget(''); setSdp(''); setReview(undefined); setNotice(''); setError('')
    }}>{open ? '取消外呼准备' : '手动外呼'}</Button>
    {notice && <Typography variant="body2" role="status">{notice}</Typography>}
    {error && <Alert severity="warning">{error}</Alert>}
    {open && <>
      <Typography variant="body2">使用本线路和外部 RTP 音频端。浏览器不提供麦克风或扬声器。</Typography>
      {review ? <Alert severity="warning">即将呼叫 {review.target}。可能产生套餐外费用，确认仅在本次连接中有效，60 秒后过期。</Alert> : <>
        <TextField size="small" label="被叫号码（含 + 和国家码）" value={target} disabled={working} autoComplete="off" onChange={e => setTarget(e.target.value.trim())} />
        <TextField size="small" label="外部音频端 SDP" multiline minRows={3} maxRows={8} value={sdp} disabled={working} onChange={e => setSdp(e.target.value)} helperText="仅支持单路 RTP/AVP 音频，需要 rtcp-mux。" />
      </>}
      <Button size="small" variant="contained" color={review ? 'warning' : 'primary'} disabled={working || busy || !/^\+[1-9]\d{1,14}$/.test(target) || !sdp.trim() || sdp.length > 16384} onClick={() => void submit()}>
        {working ? '正在提交…' : review ? '确认可能收费并拨号' : '核对号码与音频端'}
      </Button>
    </>}
  </Stack>
}
