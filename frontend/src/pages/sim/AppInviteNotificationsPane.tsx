import { useEffect, useState } from 'react'
import { Alert, Stack, Typography } from '@mui/material'
import { api } from '../../api/current'
import { sdkInviteRows, type SdkInviteRow } from '../../policies/sdkInviteNotifications'
export default function AppInviteNotificationsPane({ lineId, enabled }: { lineId: string; enabled: boolean }) {
  const [loaded, setLoaded] = useState<{ line: string; rows: SdkInviteRow[]; error: boolean } | null>(null)
  const rows = enabled && loaded?.line === lineId ? loaded.rows : []
  const error = enabled && loaded?.line === lineId && loaded.error
  useEffect(() => {
    if (!enabled) return
    let active = true; let timer: ReturnType<typeof setTimeout> | undefined
    const read = async () => {
      try {
        const response = await api.getAppCalls(lineId)
        if (!active) return
        setLoaded({ line: lineId, rows: sdkInviteRows(response.data), error: false })
      } catch { if (active) setLoaded({ line: lineId, rows: [], error: true }) }
      if (active) timer = setTimeout(() => { void read() }, 5000)
    }
    void read()
    return () => { active = false; if (timer) clearTimeout(timer) }
  }, [lineId, enabled])
  if (!enabled) return null
  if (error) return <Alert severity="warning">暂时无法读取本线路的来电状态。</Alert>
  if (!rows.length) return null
  return <Stack spacing={0.5} sx={{ overflowWrap: 'anywhere' }}>
    <Typography variant="subtitle2">本次连接的来电</Typography>
    {rows.map((row) => <Stack key={row.historyId} spacing={0.25}>
      {row.phase && <Typography variant="body2" fontWeight={600}>{row.phase}</Typography>}
      {row.failure && <Typography variant="body2" color="warning.main">{row.failure}</Typography>}
      {row.traffic && <Typography variant="body2">{row.traffic}</Typography>}
      <Typography variant="caption" color="text.secondary">原通话记录 {row.historyId} · {row.label}</Typography>
    </Stack>)}
    <Typography variant="caption" color="text.secondary">转发包数为本次通话累计值，双向声音需在通话中确认。</Typography>
  </Stack>
}
