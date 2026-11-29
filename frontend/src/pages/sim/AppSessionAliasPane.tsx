import { useLayoutEffect, useRef, useState } from 'react'
import { Alert, Button, Checkbox, FormControlLabel, Stack, Typography } from '@mui/material'
import { api } from '../../api/current'
import { sessionAliasBody, sessionAliasRows } from '../../policies/sessionAliasRead'

type Props = { lineId: string; revision: number; installed: boolean; hosted: boolean }
type Result = { state: 'idle' | 'reading' | 'unverified' } | { state: 'observed'; count: number }
export default function AppSessionAliasPane({ lineId, revision, installed, hosted }: Props) {
  if (!installed) return null
  return <ReadPane key={JSON.stringify([lineId, revision, hosted])} lineId={lineId} revision={revision} hosted={hosted} />
}
function ReadPane({ lineId, revision, hosted }: Omit<Props, 'installed'>) {
  const [consent, setConsent] = useState(false)
  const [result, setResult] = useState<Result>({ state: 'idle' })
  const pending = useRef<{ controller: AbortController; timer: number } | null>(null)
  useLayoutEffect(() => () => {
    const original = pending.current
    pending.current = null
    if (original) { window.clearTimeout(original.timer); original.controller.abort() }
  }, [])
  const body = sessionAliasBody(lineId, revision, consent)
  const busy = result.state === 'reading'
  const read = async () => {
    if (pending.current || !hosted || !body) return
    setConsent(false); setResult({ state: 'idle' })
    if (!window.confirm('读取这个账号当前托管会话的别名条数？只读，不显示别名，也不确认或重放写入。')) return
    const original = { controller: new AbortController(), timer: 0 }
    pending.current = original; setResult({ state: 'reading' })
    // Covers the response body as well as fetch. A late completion cannot
    // overwrite a timeout or a newer account/revision/mount, even after ABA.
    original.timer = window.setTimeout(() => {
      if (pending.current !== original) return
      pending.current = null; original.controller.abort(); setResult({ state: 'unverified' })
    }, 10000)
    try {
      const reply = await api.readAppSessionAliasCount(lineId, body, original.controller.signal)
      if (pending.current !== original) return
      const count = sessionAliasRows(reply)
      setResult(count === null ? { state: 'unverified' } : { state: 'observed', count })
    } catch {
      if (pending.current === original) setResult({ state: 'unverified' })
    } finally {
      window.clearTimeout(original.timer)
      if (pending.current === original) pending.current = null
    }
  }
  return <Stack spacing={1} sx={{ mt: 1, minWidth: 0, overflowWrap: 'anywhere' }}>
    <Typography variant="subtitle2">当前会话别名（只读）</Typography>
    <Typography variant="caption">只统计本次完整回复中的记录，不显示别名内容。条数不是人数，也不代表建群权限。</Typography>
    <FormControlLabel control={<Checkbox checked={consent} disabled={!hosted || busy} onChange={(e) => { setConsent(e.target.checked); setResult({ state: 'idle' }) }} />} label="授权本次读取别名条数" />
    <Button size="small" disabled={!hosted || busy || !body} onClick={() => { void read() }}>读取别名条数</Button>
    {!hosted && <Typography variant="caption">当前没有可用的托管会话，不会自动登录。</Typography>}
    {busy && <Typography role="status" variant="caption">等候本次读取结果…</Typography>}
    {result.state === 'observed' && <Alert severity="info">本次读取：{result.count} 条别名记录。</Alert>}
    {result.state === 'unverified' && <Alert severity="warning">本次读取未核实，不显示条数，也不会自动重试。</Alert>}
    <Typography variant="caption" color="text.secondary">此读取不会改变结果未知的写入（Unknown-WRITE）。</Typography>
  </Stack>
}
