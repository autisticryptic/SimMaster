import { useEffect, useState } from 'react'
import { Alert, Box, Button, Divider, Paper, Stack, Typography } from '@mui/material'
import { api } from '../../api/current'
import { hostedSmsRows, type HostedSms } from '../../policies/jegotripLines'

// Mounted only on explicit demand and keyed by the receiver revision. Closing
// or changing lines discards the entire view, including late request results.
function Messages({ lineId }: { lineId: string }) {
  const [rows, setRows] = useState<HostedSms[] | null>(null)
  const [error, setError] = useState(false)
  const [refresh, setRefresh] = useState(0)
  useEffect(() => {
    let request: AbortController | undefined
    let timer: ReturnType<typeof setTimeout> | undefined
    const pause = () => {
      clearTimeout(timer)
      request?.abort()
      request = undefined
    }
    const read = async () => {
      if (document.hidden || request) return
      const current = new AbortController()
      request = current
      try {
        const result = await api.getHostedSms(lineId, current.signal)
        if (current.signal.aborted) return
        setRows(hostedSmsRows(result.data, lineId))
        setError(false)
      } catch {
        if (!current.signal.aborted) { setRows(null); setError(true) }
      } finally {
        if (request === current) {
          request = undefined
          timer = setTimeout(() => { void read() }, 10000)
        }
      }
    }
    const visibilityChanged = () => {
      pause()
      if (document.hidden) { setRows(null); setError(false) }
      else void read()
    }
    document.addEventListener('visibilitychange', visibilityChanged)
    void read()
    return () => { document.removeEventListener('visibilitychange', visibilityChanged); pause() }
  }, [lineId, refresh])

  return <Stack spacing={1.5} divider={<Divider />}>
    <Stack direction="row" alignItems="center" justifyContent="space-between">
      <Typography variant="caption" color="text.secondary">最近 20 条 · 每 10 秒刷新</Typography>
      <Button size="small" disabled={!rows && !error} onClick={() => { setError(false); setRows(null); setRefresh(v => v + 1) }}>刷新短信</Button>
    </Stack>
    {error ? <Alert severity="warning">暂时无法读取本线路的短信，请稍后刷新。</Alert>
      : !rows ? <Typography role="status">正在读取短信…</Typography>
        : !rows.length ? <Typography color="text.secondary" variant="body2">暂无已接收的短信</Typography>
          : rows.map(row => <Box key={row.id} sx={{ overflowWrap: 'anywhere' }}>
            <Stack direction="row" gap={1} flexWrap="wrap" alignItems="baseline" justifyContent="space-between">
              <Typography variant="subtitle2">{row.sender}</Typography>
              <Typography variant="caption" color="text.secondary">{row.received ? '接收' : '发送'}时间 · {new Date(row.time).toLocaleString()}</Typography>
            </Stack>
            <Typography variant="body2" sx={{ whiteSpace: 'pre-wrap', mt: 0.5 }}>{row.content}</Typography>
          </Box>)}
  </Stack>
}

export default function HostedSmsInbox({ lineId }: { lineId: string }) {
  const [open, setOpen] = useState(false)
  return <Paper variant="outlined" sx={{ p: 2 }}>
    <Stack direction="row" alignItems="center" justifyContent="space-between">
      <Typography variant="subtitle1" fontWeight={700}>短信收件箱</Typography>
      <Button size="small" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? '隐藏短信' : '查看短信'}</Button>
    </Stack>
    {open && <Messages lineId={lineId} />}
  </Paper>
}
