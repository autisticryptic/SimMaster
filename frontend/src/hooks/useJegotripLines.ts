import { useCallback, useEffect, useRef, useState } from 'react'
import { api, type AppLoginAttempt } from '../api/current'
import { appLoginError } from '../policies/appLogin'
import { jegotripLines, type JegotripLine } from '../policies/jegotripLines'

export function useJegotripLines(enabled: boolean, selectedKey: string) {
  const [lines, setLines] = useState<JegotripLine[]>([])
  const [error, setError] = useState(false)
  const [version, setVersion] = useState(0)
  const [busy, setBusy] = useState<string | null>(null)
  const [failure, setFailure] = useState<{ key: string; message: string } | null>(null)
  const submitting = useRef(false)
  const refresh = useCallback(() => setVersion(v => v + 1), [])

  useEffect(() => {
    if (!enabled) return
    let active = true
    let timer: ReturnType<typeof setTimeout> | undefined
    const read = async () => {
      try {
        const [summary, accounts] = await Promise.all([api.getJegotripAccounts(), api.getAppAccounts()])
        if (!active) return
        if (!Array.isArray(summary.data) || !Array.isArray(accounts.data)) throw new Error('missing inventory')
        let attempts: AppLoginAttempt[] = []
        if (selectedKey) {
          const response = await api.getJegotripLoginAttempts().catch(() => null)
          if (Array.isArray(response?.data)) attempts = response.data
        }
        if (!active) return
        setLines(jegotripLines(summary.data, accounts.data, attempts))
        setError(false)
      } catch {
        if (active) setError(true)
      }
      if (active) timer = setTimeout(() => { void read() }, selectedKey ? 5000 : 30000)
    }
    void read()
    return () => { active = false; clearTimeout(timer) }
  }, [enabled, selectedKey, version])

  const operate = async (line: JegotripLine, start: boolean) => {
    if (!enabled || error || submitting.current || !line.receiver || selectedKey !== line.key) return
    submitting.current = true
    setBusy(line.key)
    setFailure(null)
    try {
      const { line_id, revision } = line.receiver
      const response = await api.setAppAccountRunning(line_id, revision, start)
      if (response.data?.line_id === line_id && response.data.revision === revision) {
        const receiver = response.data
        setLines(previous => previous.map(entry => entry.key === line.key && entry.receiver?.line_id === line_id && entry.receiver.revision === revision
          ? { ...entry, receiver } : entry))
      }
      else throw new Error('app_account_revision_conflict')
    } catch (e) { setFailure({ key: line.key, message: appLoginError(e) }) }
    finally { submitting.current = false; setBusy(null); refresh() }
  }
  return { lines: enabled ? lines : [], error: enabled && error, busy, failure, operate, refresh }
}
