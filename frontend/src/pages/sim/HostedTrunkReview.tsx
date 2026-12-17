import { useEffect, useRef, useState } from 'react'
import { Alert, Button, Stack, Typography } from '@mui/material'
import { api } from '../../api/current'

type Props = { lineId: string; revision: number; busy: boolean }
type Review = { target: string; confirmation: string; deadline: number }

function parseReview(data: unknown, started: number): Review | null {
  if (data === null || data === undefined) return null
  if (typeof data !== 'object' || Array.isArray(data)) throw new Error('Invalid review')
  const { target, confirmation, remaining_ms: left } = data as Record<string, unknown>
  if (typeof target !== 'string' || !/^\+[1-9]\d{1,14}$/.test(target)
    || typeof confirmation !== 'string' || !/^[a-f0-9]{32}$/.test(confirmation)
    || typeof left !== 'number' || !Number.isSafeInteger(left) || left <= 0 || left > 30000) throw new Error('Invalid review')
  return { target, confirmation, deadline: started + left }
}

// The parent keys this component by line and revision. A change of visibility
// also invalidates the displayed decision until a fresh read completes.
export default function HostedTrunkReview({ lineId, revision, busy }: Props) {
  const [review, setReview] = useState<Review | null>(null)
  const [seconds, setSeconds] = useState(0)
  const [working, setWorking] = useState(false)
  const [unavailable, setUnavailable] = useState(false)
  const [result, setResult] = useState('')
  const submitted = useRef('')
  const writing = useRef(false)
  useEffect(() => {
    if (working) return
    let request: AbortController | undefined
    let timer: ReturnType<typeof setTimeout> | undefined
    const stop = () => {
      clearTimeout(timer)
      request?.abort()
      request = undefined
    }
    const read = async () => {
      if (document.hidden || writing.current || request) return
      const current = new AbortController()
      request = current
      const started = Date.now()
      try {
        const { data } = await api.getHostedTrunkReview(lineId, revision, current.signal)
        if (current.signal.aborted || writing.current) return
        const next = parseReview(data, started)
        setUnavailable(false)
        if (!next || next.confirmation === submitted.current || next.deadline <= Date.now()) { setReview(null); return }
        setReview(previous => previous?.confirmation === next.confirmation
          ? { ...next, deadline: Math.min(next.deadline, previous.deadline) } : next)
        setResult('')
      } catch {
        if (!current.signal.aborted && !writing.current) { setReview(null); setUnavailable(true) }
      } finally {
        if (request === current) {
          request = undefined
          timer = setTimeout(() => { void read() }, 2000)
        }
      }
    }
    const visibilityChanged = () => { stop(); setReview(null); if (!document.hidden) void read() }
    document.addEventListener('visibilitychange', visibilityChanged)
    void read()
    return () => { document.removeEventListener('visibilitychange', visibilityChanged); stop() }
  }, [lineId, revision, working])
  useEffect(() => {
    if (!review) return
    const tick = () => {
      const remaining = review.deadline - Date.now()
      setSeconds(Math.max(0, Math.ceil(remaining / 1000)))
      if (remaining <= 0) setReview(null)
    }
    tick()
    const timer = setInterval(tick, 500)
    return () => clearInterval(timer)
  }, [review])
  const decide = async (confirmCharges: boolean) => {
    if (!review || busy || writing.current || submitted.current === review.confirmation || document.hidden || Date.now() >= review.deadline) return
    writing.current = true
    submitted.current = review.confirmation
    setWorking(true); setReview(null); setResult('')
    try {
      await api.decideHostedTrunkCall(lineId, revision, review.target, review.confirmation, confirmCharges)
      setResult(confirmCharges ? '分机外呼已创建，请在分机上等待对方接听。' : '已拒绝本次分机外呼。')
    } catch (cause) {
      const code = cause instanceof Error ? cause.message : ''
      if (code === 'app_account_outbound_confirmation_required') setResult('分机请求已取消或过期。')
      else if (code === 'app_account_call_rejected') setResult('服务端拒绝了外呼，请核对套餐或号码限制。')
      else setResult('未确认处理结果，请核对分机和通话记录。')
    } finally { writing.current = false; setWorking(false) }
  }
  if (working) return <Typography role="status" variant="body2">正在处理分机请求…</Typography>
  if (!review) return <Typography role="status" variant="body2" color="text.secondary">{unavailable ? '暂时无法读取分机外呼请求。' : result || '分机外呼已启用，每次拨号都需要在此确认。'}</Typography>
  return <Alert severity="warning" key={review.confirmation}>
    <Stack spacing={1}>
      <Typography variant="subtitle2">分机请求呼叫 {review.target}</Typography>
      <Typography variant="body2">可能产生套餐外费用。剩余 {seconds} 秒，超时自动拒绝。</Typography>
      <Stack direction="row" gap={1} flexWrap="wrap">
        <Button size="small" variant="outlined" disabled={busy} onClick={() => void decide(false)}>拒绝外呼</Button>
        <Button size="small" variant="contained" color="warning" disabled={busy || !seconds} onClick={() => void decide(true)}>确认可能收费并拨号</Button>
      </Stack>
    </Stack>
  </Alert>
}
