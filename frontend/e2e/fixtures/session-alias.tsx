import { useState } from 'react'
import { createRoot } from 'react-dom/client'
import { Button, CssBaseline, Stack, ThemeProvider, createTheme } from '@mui/material'
import AppSessionAliasPane from '../../src/pages/sim/AppSessionAliasPane'
import AppGroupManagementPane from '../../src/pages/sim/AppGroupManagementPane'
const first = 'app-account-0123456789abcdef0123456789abcdef'
const second = 'app-account-fedcba9876543210fedcba9876543210'
export default function Fixture() {
  const [line, setLine] = useState(first); const [revision, setRevision] = useState(1)
  const [hosted, setHosted] = useState(true); const [installed, setInstalled] = useState(true)
  return <ThemeProvider theme={createTheme()}><CssBaseline /><Stack spacing={2} sx={{ p: 2, minHeight: 600 }}>
    <AppSessionAliasPane lineId={line} revision={revision} hosted={hosted} installed={installed} />
    {location.search === '?writes' && <AppGroupManagementPane lineId={line} revision={revision} hosted={hosted} installed />}
    <Button onClick={() => setLine((v) => v === first ? second : first)}>切换夹具账号</Button>
    <Button onClick={() => setRevision((v) => v + 1)}>切换夹具版本</Button>
    <Button onClick={() => setHosted((v) => !v)}>切换夹具托管状态</Button>
    <Button onClick={() => setInstalled((v) => !v)}>切换夹具安装状态</Button>
  </Stack></ThemeProvider>
}
const root = document.getElementById('root'); if (!root) throw new Error('Missing fixture root')
createRoot(root).render(<Fixture />)
