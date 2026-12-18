import { useState } from 'react'
import type { useJegotripLines } from '../../hooks/useJegotripLines'
import { Alert, Box, Button, Chip, Paper, Stack, Typography } from '@mui/material'
import { accountAliveLabel, appBusinessLabel, appLoginError, appLoginPhase, startupConnectDetailLabel, startupFailureLabel, startupTlsDetailLabel } from '../../policies/appLogin'
import { incomingAnswerLabel, offlineSmsLabel, receiverStatus, rejectedInviteLabel, type JegotripLine } from '../../policies/jegotripLines'
import AppCallNotificationsPane from './AppCallNotificationsPane'
import AppInviteNotificationsPane from './AppInviteNotificationsPane'
import HostedSmsInbox from './HostedSmsInbox'
import HostedDialer from './HostedDialer'
import HostedTrunkReview from './HostedTrunkReview'
import AppAccountLoginPane from './AppAccountLoginPane'
import JegotripConfigurationDialog from './JegotripConfigurationDialog'

type Props = { line: JegotripLine; state: ReturnType<typeof useJegotripLines> }

export default function AppAccountsPanel({ line, state }: Props) {
  const [editing, setEditing] = useState<'login' | 'settings' | null>(null)
  const { receiver, attempt, summary } = line
  const { label, stage } = receiverStatus(receiver)
  const busy = state.busy !== null
  const pending = ['sdk_login_pending', 'sdk_logged_in', 'hosting_pending', 'stopping'].includes(receiver?.phase ?? '')
  const current = !state.error && receiver?.phase === 'hosted'
  const answerLabel = current ? incomingAnswerLabel(receiver) : undefined
  const smsLabel = current ? offlineSmsLabel(receiver) : undefined
  const lastDecline = current ? rejectedInviteLabel(receiver) : undefined
  const scheduled = receiver?.reconnect_state === 'scheduled'
  const diagnostic = receiver?.startup_failure
  return <Stack spacing={2} data-testid="jegotrip-line">
    <Paper variant="outlined" sx={{ p: { xs: 1.5, sm: 2 }, bgcolor: 'background.default' }}>
      <Stack direction="row" justifyContent="space-between" alignItems="center" gap={1} flexWrap="wrap">
        <Box minWidth={0}>
          <Typography variant="h6" fontWeight={800}>无忧行 · {line.number}</Typography>
          <Typography variant="caption" color="text.secondary">{summary?.masked_login_name || '独立接收器'}{receiver && ` · 线路 ${receiver.line_id.slice(-8)}`}</Typography>
        </Box>
        <Stack direction="row" alignItems="center" gap={1} flexWrap="wrap">
          <Chip size="small" label={state.error ? '状态待更新' : label} color={state.error ? 'warning' : stage === 3 ? 'success' : pending ? 'info' : 'default'} />
          <Button size="small" variant="outlined" disabled={busy || state.error} aria-expanded={editing === 'login'}
            onClick={() => setEditing(editing === 'login' ? null : 'login')}>{editing === 'login' ? '收起登录' : '账号登录'}</Button>
          <Button size="small" variant="outlined" disabled={busy || state.error || editing === 'settings'} aria-expanded={editing === 'settings'}
            onClick={() => setEditing('settings')}>安装配置</Button>
        </Stack>
      </Stack>
      <Box display="grid" gridTemplateColumns="repeat(3,minmax(0,1fr))" gap={1} mt={2} role="status" aria-label="无忧行连接进度">
        {['SDK 登录', '托管注册', '短信与来电'].map((name, i) => <Box key={name}>
          <Box sx={{ height: 8, borderRadius: 1, bgcolor: state.error ? 'action.disabledBackground' : i < stage ? 'success.main' : pending && i === stage ? 'info.main' : 'action.disabledBackground' }} />
          <Typography variant="caption" color="text.secondary">{name}</Typography>
        </Box>)}
      </Box>
      <Stack spacing={1.5} mt={2}>
        {receiver ? <Stack direction="row" gap={1} flexWrap="wrap" alignItems="center">
          <Chip size="small" color={current && receiver.incoming_message_ready ? 'success' : 'default'} label={current && receiver.incoming_message_ready ? '短信就绪' : '短信未就绪'} />
          <Chip size="small" color={current && receiver.incoming_call_ready ? 'success' : 'default'} label={current && receiver.incoming_call_ready ? '来电就绪' : '来电未就绪'} />
          <Button size="small" variant="contained" disabled={busy || state.error || pending || scheduled || receiver.io_cleanup_required || current} onClick={() => void state.operate(line, true)}>启动接收</Button>
          <Button size="small" variant="outlined" disabled={busy || state.error || (!scheduled && !receiver.io_cleanup_required)} onClick={() => void state.operate(line, false)}>{scheduled ? '取消重连' : '停止接收'}</Button>
        </Stack> : <Alert severity="info">此账号尚未关联接收器，请在账号登录中完成接收配置。</Alert>}
        {smsLabel && <Typography variant="body2" color="text.secondary">{smsLabel}</Typography>}
        {answerLabel && <Typography variant="body2" color="text.secondary">接听 · {answerLabel}</Typography>}
        {lastDecline && <Alert severity="warning">{lastDecline}</Alert>}
        {state.busy === line.key && <Typography role="status">正在等待接收器响应…</Typography>}
        {state.failure?.key === line.key && <Alert severity="warning">{state.failure.message}</Alert>}
        {diagnostic && <Alert severity="warning">{[startupFailureLabel(diagnostic), startupConnectDetailLabel(diagnostic, receiver?.startup_connect_detail), startupTlsDetailLabel(diagnostic, receiver?.startup_tls_detail)].filter(Boolean).join(' · ')}</Alert>}
        {!diagnostic && receiver?.last_error && <Alert severity="warning">{appLoginError(receiver.last_error)}</Alert>}
        {receiver?.cleanup_error && <Alert severity="warning">清理异常 · {appLoginError(receiver.cleanup_error)}</Alert>}
        {scheduled && <Typography role="status" variant="body2">接收器将自动重连，可取消本次等待。</Typography>}
        {receiver?.reconnect_state === 'start_rejected' && <Alert severity="warning">{appLoginError(receiver.reconnect_error)}</Alert>}
        {receiver?.reconnect_state === 'unsupervised' && <Alert severity="warning">自动重连未运行，请手动启动接收。</Alert>}
        {receiver?.reconnect_state === 'exhausted' && <Alert severity="warning">自动重连已停止，请检查网络和配置后再启动接收。</Alert>}
        {attempt && <Typography variant="body2">最近任务 · {appLoginPhase(attempt.phase)} · {appBusinessLabel(attempt.business_state)}{attempt.error && ` · ${appLoginError(attempt.error)}`}</Typography>}
        {summary && <Typography variant="body2">上次账号认证 · {new Date(summary.last_authenticated_at * 1000).toLocaleString()}</Typography>}
        {receiver?.account_alive_state && <Typography variant="body2">保活 · {accountAliveLabel(receiver.account_alive_state)}</Typography>}
        {!state.error && editing === 'settings' && <JegotripConfigurationDialog inline open onClose={() => setEditing(null)} onSaved={state.refresh} />}
        {!state.error && editing === 'login' && <Box component="section" aria-label="无忧行线路登录">
          <Typography variant="subtitle2" mb={1}>当前线路 · {line.number}，请核对登录号码</Typography>
          <AppAccountLoginPane open onCreated={state.refresh} />
        </Box>}
        {receiver && <>
          <Typography variant="caption" color="text.secondary">停止接收仅注销本客户端，保留服务端托管和呼转设置。</Typography>
          <AppCallNotificationsPane lineId={receiver.line_id} />
          {current && receiver.manual_outbound_enabled === true && <HostedDialer key={`dial:${receiver.line_id}:${receiver.revision}`} lineId={receiver.line_id} revision={receiver.revision} busy={busy || !!receiver.active_call_count} />}
          {current && receiver.trunk_outbound_enabled === true && <HostedTrunkReview key={`trunk:${receiver.line_id}:${receiver.revision}`} lineId={receiver.line_id} revision={receiver.revision} busy={busy || !!receiver.active_call_count} />}
          {current && receiver.incoming_call_ready && <AppInviteNotificationsPane key={`${receiver.line_id}:${receiver.revision}`}
            lineId={receiver.line_id} enabled busy={busy}
            incomingRevision={receiver.incoming_answer_path === 'external_rtp' ? receiver.revision : undefined}
            revision={receiver.manual_outbound_enabled || receiver.trunk_outbound_enabled ? receiver.revision : undefined} />}
        </>}
      </Stack>
    </Paper>
    {receiver && !state.error && <HostedSmsInbox key={`${receiver.line_id}:${receiver.revision}`} lineId={receiver.line_id} />}
  </Stack>
}
