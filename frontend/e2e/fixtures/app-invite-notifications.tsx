import { useState } from 'react'
import { createRoot } from 'react-dom/client'
import { Button, CssBaseline, Stack, ThemeProvider, createTheme } from '@mui/material'
import AppInviteNotificationsPane from '../../src/pages/sim/AppInviteNotificationsPane'
import HostedDialer from '../../src/pages/sim/HostedDialer'
import HostedTrunkReview from '../../src/pages/sim/HostedTrunkReview'
export default function Fixture() {
  const [line, setLine] = useState('app-account-0123456789abcdef0123456789abcdef')
  const [enabled, setEnabled] = useState(true)
  return <ThemeProvider theme={createTheme()}><CssBaseline /><Stack spacing={2} sx={{ p: 2, minHeight: 600 }}>
    {enabled && location.search === '?outbound' && <HostedDialer key={`dial:${line}:3`} lineId={line} revision={3} busy={false} />}
    {enabled && location.search === '?trunk' && <HostedTrunkReview key={`trunk:${line}:3`} lineId={line} revision={3} busy={false} />}
    <AppInviteNotificationsPane key={`${line}:3`} lineId={line} enabled={enabled} revision={location.search === '?outbound' ? 3 : undefined}
      incomingRevision={location.search === '?incoming' ? 3 : undefined} />
    <Button onClick={() => setLine('app-account-fedcba9876543210fedcba9876543210')}>切换原账号</Button>
    <Button onClick={() => setEnabled(false)}>停止本地状态读取</Button>
  </Stack></ThemeProvider>
}
const root = document.getElementById('root')
if (!root) throw new Error('Missing fixture root')
createRoot(root).render(<Fixture />)
