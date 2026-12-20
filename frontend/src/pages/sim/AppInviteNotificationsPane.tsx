import { useEffect, useRef, useState } from 'react'
import { Alert, Button, Stack, Typography } from '@mui/material'
import { api } from '../../api/current'
import { sdkInviteRows, type SdkInviteRow } from '../../policies/sdkInviteNotifications'
import HostedIncomingControls from './HostedIncomingControls'
type Props = { lineId: string; enabled: boolean; revision?: number; incomingRevision?: number; busy?: boolean }
export default function AppInviteNotificationsPane({ lineId, enabled, revision, incomingRevision, busy = false }: Props) {
  const [loaded, setLoaded] = useState<{ line: string; rows: SdkInviteRow[]; error: boolean } | null>(null)
  const [refresh, setRefresh] = useState(0)
  const [ending, setEnding] = useState(false)
  const [failedEnd, setFailedEnd] = useState(false)
  const writing = useRef(false)
  const [checking, setChecking] = useState(false)
  const generation = useRef(0)
  const reloadCalls = () => {
    generation.current += 1
    setChecking(true); setRefresh(n => n + 1)
  }
  const hangup = async (id?: string) => {
    if (!id || writing.current || !revision || !enabled) return
    writing.current = true; setEnding(true); setFailedEnd(false)
    try { await api.endHostedCall(lineId, revision, id) } catch { setFailedEnd(true) }
    finally { writing.current = false; setEnding(false); reloadCalls() }
  }
  const rows = enabled && loaded?.line === lineId ? loaded.rows : []
  const error = enabled && loaded?.line === lineId && loaded.error
  useEffect(() => {
    if (!enabled) return
    let active = true; let timer: ReturnType<typeof setTimeout> | undefined
    const current = generation.current
    const read = async () => {
      try {
        const response = await api.getAppCalls(lineId)
        if (!active || current !== generation.current) return
        if (!Array.isArray(response.data)) throw new Error('Invalid calls')
        setLoaded({ line: lineId, rows: sdkInviteRows(response.data), error: false })
      } catch {
        if (!active || current !== generation.current) return
        setLoaded({ line: lineId, rows: [], error: true })
      }
      setChecking(false)
      timer = setTimeout(() => { void read() }, revision || incomingRevision ? 2000 : 5000)
    }
    void read()
    return () => { active = false; if (timer) clearTimeout(timer) }
  }, [lineId, enabled, revision, incomingRevision, refresh])
  if (!enabled) return null
  if (error) return <Alert severity="warning">暂时无法读取本线路的通话状态。</Alert>
  if (!rows.length) return null
  return <Stack spacing={0.5} sx={{ overflowWrap: 'anywhere' }}>
    <Typography variant="subtitle2">{revision ? '本次连接的通话' : '本次连接的来电'}</Typography>
    {failedEnd && <Alert severity="warning">未收到挂断确认，请核对当前通话状态。</Alert>}
    {rows.map((row) => <Stack key={row.historyId} spacing={0.25}>
      {row.phase && <Typography variant="body2" fontWeight={600}>{row.phase}</Typography>}
      {revision && row.outboundId && <Button size="small" color="error" variant="outlined" sx={{ alignSelf: 'flex-start' }} disabled={ending || checking || busy} onClick={() => void hangup(row.outboundId)}>挂断外呼</Button>}
      {incomingRevision && row.incoming && <HostedIncomingControls key={`${lineId}:${incomingRevision}:${row.incoming.id}`}
        lineId={lineId} revision={incomingRevision} call={row.incoming} busy={busy || checking} refresh={reloadCalls} />}
      {row.failure && <Typography variant="body2" color="warning.main">{row.failure}</Typography>}
      {row.traffic && <Typography variant="body2">{row.traffic}</Typography>}
      <Typography variant="caption" color="text.secondary">原通话记录 {row.historyId} · {row.label}</Typography>
    </Stack>)}
    <Typography variant="caption" color="text.secondary">转发包数为本次通话累计值。序号缺口可能由迟到包补齐，不等于实际丢包。双向声音需在通话中确认。</Typography>
  </Stack>
}
