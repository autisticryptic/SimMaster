import { useState } from 'react'
import type { useJegotripLines } from '../../hooks/useJegotripLines'
import { Alert, Box, Button, Card, CardContent, CardHeader, Chip, Dialog, DialogContent, DialogTitle, Paper, Stack, Tab, Tabs, Typography } from '@mui/material'
import { Wifi } from '@mui/icons-material'
import { accountAliveLabel, appBusinessLabel, appLoginError, appLoginPhase, startupConnectDetailLabel, startupFailureLabel, startupTlsDetailLabel } from '../../policies/appLogin'
import { incomingAnswerLabel, lastCheckLabels, offlineSmsLabel, receiverNeedsLogin, receiverStatus, rejectedInviteLabel, type JegotripLine } from '../../policies/jegotripLines'
import AppCallNotificationsPane from './AppCallNotificationsPane'
import AppInviteNotificationsPane from './AppInviteNotificationsPane'
import SMSPage from '../SMS'
import AutomationCenter from '../AutomationCenter'
import NotificationCenterPage from '../NotificationCenter'
import HostedLineSettings, { type LineIdentity } from './HostedLineSettings'
import HostedDialer from './HostedDialer'
import HostedTrunkReview from './HostedTrunkReview'
import AppAccountLoginPane from './AppAccountLoginPane'
import AuthorizationImportPanel from './AuthorizationImportPanel'

type Props = { line: JegotripLine; state: ReturnType<typeof useJegotripLines> }

export default function AppAccountsPanel({ line, state }: Props) {
  const [page, setPage] = useState<'overview' | 'ims' | 'sms' | 'automation' | 'notifications'>('overview')
  const { receiver, attempt, summary } = line
  const [identity, setIdentity] = useState<LineIdentity>()
  const [readVersion, setReadVersion] = useState(0)
  const checkKey = `${readVersion}:${attempt?.completed ? `${attempt.attempt_id}:${attempt.updated_at}` : ''}`
  const [editingLogin, setEditingLogin] = useState<string>()
  const info = identity && identity.line_id === receiver?.line_id && identity.revision === receiver.revision ? identity : undefined
  const number = info?.number || line.number
  const currentRecord = info?.checkKey === checkKey
  const check = currentRecord ? lastCheckLabels(info?.last_check) : undefined
  const { label, stage } = receiverStatus(receiver)
  const busy = state.busy !== null
  const pending = ['sdk_login_pending', 'sdk_logged_in', 'hosting_pending', 'stopping'].includes(receiver?.phase ?? '')
  const current = !state.error && receiver?.phase === 'hosted'
  const answerLabel = current ? incomingAnswerLabel(receiver) : undefined
  const smsLabel = current ? offlineSmsLabel(receiver) : undefined
  const lastDecline = current ? rejectedInviteLabel(receiver) : undefined
  const scheduled = receiver?.reconnect_state === 'scheduled'
  const diagnostic = receiver?.startup_failure
  const needsLogin = receiverNeedsLogin(receiver)
  const automatic = receiver?.reception_mode === 'enabled'
  const blocked = receiver?.reception_mode === 'blocked'
  const mustPause = automatic || current || scheduled || pending || !!receiver?.io_cleanup_required
  const locked = busy || pending || current || scheduled || !!receiver?.io_cleanup_required
  const scope = receiver && `${receiver.line_id}:${receiver.revision}`
  return <Stack spacing={2} data-testid="jegotrip-line">
    <Paper variant="outlined" sx={{ p: { xs: 1.5, sm: 2 }, bgcolor: 'background.default' }}>
      <Stack direction="row" justifyContent="space-between" alignItems="center" gap={1} flexWrap="wrap">
        <Box minWidth={0}>
          <Typography variant="h6" fontWeight={800}>无忧行 · {number}</Typography>
          <Typography variant="caption" color="text.secondary">{info?.login_label || summary?.masked_login_name || '独立接收器'}{receiver && ` · 线路 ${receiver.line_id.slice(-8)}`}</Typography>
        </Box>
        <Stack direction="row" alignItems="center" gap={1} flexWrap="wrap">
          <Chip size="small" label={state.error ? '状态待更新' : label} color={state.error ? 'warning' : stage === 3 ? 'success' : pending ? 'info' : 'default'} />
        </Stack>
      </Stack>
      <Box display="grid" gridTemplateColumns="repeat(3,minmax(0,1fr))" gap={1} mt={2} role="status" aria-label="无忧行连接进度">
        {['SDK 登录', '托管注册', '短信与来电'].map((name, i) => <Box key={name}>
          <Box sx={{ height: 8, borderRadius: 1, bgcolor: state.error ? 'action.disabledBackground' : i < stage ? 'success.main' : pending && i === stage ? 'info.main' : 'action.disabledBackground' }} />
          <Typography variant="caption" color="text.secondary">{name}</Typography>
        </Box>)}
      </Box>
    </Paper>
    <Card variant="outlined">
      <CardHeader avatar={<Wifi color={current ? 'primary' : 'disabled'} />} title="无忧行 · WLAN 线路"
        titleTypographyProps={{ variant: 'subtitle1', fontWeight: 600 }}
        subheader={receiver ? `线路 ${receiver.line_id.slice(-8)} · ${number}` : number} />
      <Tabs value={page} onChange={(_, value) => setPage(value)} variant="scrollable" scrollButtons="auto"
        sx={{ px: 2, borderTop: 1, borderBottom: 1, borderColor: 'divider', minHeight: 44 }}>
        <Tab value="overview" label="概览" />
        <Tab value="ims" label="IMS 与 Trunk" />
        <Tab value="sms" label="短信" />
        <Tab value="automation" label="自动化" />
        <Tab value="notifications" label="通知" />
      </Tabs>
      <CardContent>
      {state.error ? <Alert severity="warning" action={<Button onClick={state.refresh}>重试</Button>}>暂时无法刷新此线路。</Alert> : <Stack spacing={2}>
        {!receiver && <Alert severity="info">此账号尚未关联接收器，请在概览中完成认证。</Alert>}
        {page === 'overview' && <>
        <Box display="grid" gridTemplateColumns={{ xs: '1fr', sm: '1fr 1fr' }} gap={1.75}>
          <Paper variant="outlined" sx={{ p: 2 }}>
            <Typography variant="subtitle2" mb={1}>基本信息</Typography>
            <Typography variant="body2">绑定号码 · {number}</Typography>
            {summary && <Typography variant="body2" sx={{ overflowWrap: 'anywhere' }}>登录账号 · {info?.login_label || (info?.number ? '旧记录未保存完整账号名' : summary.masked_login_name)}</Typography>}
            {receiver && <Typography variant="body2" sx={{ overflowWrap: 'anywhere' }}>线路 ID · {receiver.line_id}</Typography>}
            {summary && <Typography variant="caption" color="text.secondary" display="block">上次账号登录 · {new Date(summary.last_authenticated_at * 1000).toLocaleString()}</Typography>}
            {receiver && summary && !mustPause && !locked && <>
              <Button size="small" sx={{ mt: 1 }} onClick={() => setEditingLogin(scope)}>{needsLogin ? '重新认证 / 修改登录信息' : '修改登录信息'}</Button>
              {editingLogin === scope && <Dialog open fullWidth maxWidth="sm" aria-labelledby="edit-line-login">
                <DialogTitle id="edit-line-login">修改登录信息 · {number}</DialogTitle>
                <DialogContent><AppAccountLoginPane open lineSetup onCreated={state.refresh} onCloseEditor={() => setEditingLogin(undefined)}
                  target={{ account_id: summary.account_id, receiver: { line_id: receiver.line_id, revision: receiver.revision } }} /></DialogContent>
              </Dialog>}
            </>}
          </Paper>
          <Paper variant="outlined" sx={{ p: 2 }}>
            <Typography variant="subtitle2" mb={1}>接收状态</Typography>
            <Stack spacing={1}>
        {receiver ? <Stack direction="row" gap={1} flexWrap="wrap" alignItems="center">
          <Chip size="small" color={current && receiver.incoming_message_ready ? 'success' : 'default'} label={current && receiver.incoming_message_ready ? '短信就绪' : '短信未就绪'} />
          <Chip size="small" color={current && receiver.incoming_call_ready ? 'success' : 'default'} label={current && receiver.incoming_call_ready ? '来电就绪' : '来电未就绪'} />
        </Stack> : <Typography variant="body2">等待关联</Typography>}
        {smsLabel && <Typography variant="body2" color="text.secondary">{smsLabel}</Typography>}
        {receiver?.account_alive_state && <Typography variant="body2">保活 · {accountAliveLabel(receiver.account_alive_state)}</Typography>}
            </Stack>
          </Paper>
        </Box>
        {info && <Box role="region" aria-label="上次核验" sx={{ px: 0.5 }}>
          <Stack direction="row" alignItems="center" gap={1} flexWrap="wrap">
            <Typography variant="subtitle2">上次核验{check && ` · ${check.time}`}</Typography>
            <Button size="small" disabled={!currentRecord} onClick={() => setReadVersion(v => v + 1)}>刷新本地记录</Button>
          </Stack>
          {currentRecord ? <Stack direction={{ xs: 'column', sm: 'row' }} gap={{ xs: 0.25, sm: 3 }}>
            <Typography variant="body2">设备授信 · {check?.device ?? '当前设备暂无匹配记录'}</Typography>
            <Typography variant="body2">托管业务 · {check?.hosting ?? '未确认'}</Typography>
          </Stack> : <Typography variant="body2">核验记录待更新</Typography>}
          {check?.maintenance && <Typography variant="body2" color="warning.main">上次核验时服务端提示维护，恢复时间未知。</Typography>}
          <Typography variant="caption" color="text.secondary">仅显示核验时的结果，不代表当前仍有效。托管开关和本机接收状态分别判断。</Typography>
        </Box>}
        {receiver && <Stack direction="row" gap={1} flexWrap="wrap" alignItems="center">
          <Chip size="small" label={automatic ? '开机自动接收' : blocked ? '需确认后恢复' : mustPause ? '接收任务未释放' : '自动接收已暂停'} />
          {mustPause && <Button size="small" variant="outlined" disabled={busy || receiver.phase === 'stopping' || !!receiver.active_call_count} onClick={() => void state.operate(line, false)}>{scheduled ? '取消重连并暂停' : receiver.io_cleanup_required && !current && !pending ? '释放任务并暂停' : '暂停接收'}</Button>}
          {!locked && !needsLogin && <Button size="small" variant="contained" onClick={() => void state.operate(line, true)}>{automatic ? '重新连接' : '恢复自动接收'}</Button>}
          <Typography variant="caption" color="text.secondary">插卡回手机前可暂停，重启后保持暂停。恢复前请确认 App 中仍已开通托管，本机不会自动开通或更改呼转。</Typography>
        </Stack>}
        {state.busy === line.key && <Typography role="status">正在等待接收器响应…</Typography>}
        {state.failure?.key === line.key && !diagnostic && !receiver?.last_error && <Alert severity="warning">{state.failure.message}</Alert>}
        {diagnostic && <Alert severity="warning">{[startupFailureLabel(diagnostic), startupConnectDetailLabel(diagnostic, receiver?.startup_connect_detail), startupTlsDetailLabel(diagnostic, receiver?.startup_tls_detail)].filter(Boolean).join(' · ')}</Alert>}
        {!diagnostic && receiver?.last_error && <Alert severity="warning">{appLoginError(receiver.last_error)}</Alert>}
        {receiver?.cleanup_error && <Alert severity="warning">清理异常 · {appLoginError(receiver.cleanup_error)}</Alert>}
        {scheduled && <Typography role="status" variant="body2">接收器将自动重连，可取消本次等待。</Typography>}
        {receiver?.reconnect_state === 'start_rejected' && <Alert severity="warning">{appLoginError(receiver.reconnect_error)}</Alert>}
        {receiver?.reconnect_state === 'unsupervised' && <Alert severity="warning">自动重连未运行，请手动启动接收。</Alert>}
        {receiver?.reconnect_state === 'exhausted' && <Alert severity="warning">自动重连已停止，请检查网络和配置后再启动接收。</Alert>}
        {attempt && (!receiver || !attempt.completed) && <Typography variant="body2">最近任务 · {appLoginPhase(attempt.phase)} · {appBusinessLabel(attempt.business_state)}{attempt.error && ` · ${appLoginError(attempt.error)}`}</Typography>}
        {needsLogin && mustPause && <Alert severity="info">请先暂停接收，再在此线路重新认证。</Alert>}
        {needsLogin && (!receiver || !summary) && !locked && !mustPause && <AppAccountLoginPane key={`${line.key}:${scope}`} open lineSetup onCreated={state.refresh}
          target={{ account_id: summary?.account_id, receiver: receiver && { line_id: receiver.line_id, revision: receiver.revision } }} />}
        </>}
        {(page === 'overview' || page === 'ims') && answerLabel && <Typography variant="body2" color="text.secondary">接听 · {answerLabel}</Typography>}
        {(page === 'overview' || page === 'ims') && lastDecline && <Alert severity="warning">{lastDecline}</Alert>}
        {receiver && (page === 'ims' || page === 'overview' || page === 'notifications') && <HostedLineSettings
          key={`${scope}:${page}`} receiver={receiver} page={page} locked={locked} refresh={state.refresh} checkKey={checkKey} onIdentity={setIdentity} />}
        {receiver && page === 'overview' && <AuthorizationImportPanel key={receiver.line_id} lineId={receiver.line_id}
          revision={receiver.revision} number={info?.number || line.number} disabled={locked} onImported={state.refresh} />}
        {receiver && page === 'automation' && <AutomationCenter key={scope} embedded lineId={receiver.line_id}
          fixedTarget={{ kind: 'hosted_line', line_id: receiver.line_id }} />}
        {receiver && page === 'sms' && <SMSPage key={scope} embeddedLineId={receiver.line_id} receiveOnly />}
        {receiver && page === 'notifications' && <>
          <NotificationCenterPage key={scope} lineId={receiver.line_id} embedded />
          <AppCallNotificationsPane key={`notifications:${scope}`} lineId={receiver.line_id} />
        </>}
        {receiver && (page === 'ims' || page === 'overview') && <>
          {current && receiver.manual_outbound_enabled === true && <HostedDialer key={`dial:${receiver.line_id}:${receiver.revision}`} lineId={receiver.line_id} revision={receiver.revision} busy={busy || !!receiver.active_call_count} />}
          {current && receiver.trunk_outbound_enabled === true && <HostedTrunkReview key={`trunk:${receiver.line_id}:${receiver.revision}`} lineId={receiver.line_id} revision={receiver.revision} busy={busy || !!receiver.active_call_count} />}
          {current && receiver.incoming_call_ready && <AppInviteNotificationsPane key={`${receiver.line_id}:${receiver.revision}`}
            lineId={receiver.line_id} enabled busy={busy}
            incomingRevision={receiver.incoming_answer_path === 'external_rtp' ? receiver.revision : undefined}
            revision={receiver.manual_outbound_enabled || receiver.trunk_outbound_enabled ? receiver.revision : undefined} />}
        </>}
      </Stack>}
      </CardContent>
    </Card>
  </Stack>
}
