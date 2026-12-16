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
    let active = true
    void api.getHostedSms(lineId).then(result => {
      if (active) setRows(hostedSmsRows(result.data, lineId))
    }).catch(() => { if (active) setError(true) })
    return () => { active = false }
  }, [lineId, refresh])

  return <Stack spacing={1.5} divider={<Divider />}>
    <Stack direction="row" alignItems="center" justifyContent="space-between">
      <Typography variant="caption" color="text.secondary">本线路最近 20 条短信</Typography>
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
