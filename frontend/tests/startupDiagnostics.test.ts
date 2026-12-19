import assert from 'node:assert/strict'
import test from 'node:test'
import { startupFailureLabel } from '../src/policies/appLogin.ts'

const unknown = '来源未知 / 阶段未知：未识别的原生启动错误（仅失败阶段观察，不恢复连接或就绪）'

void test('SDK login rejection is not confused with an invalid response or an account service change', () => {
  for (const [suffix, reason] of [['rpc_error', '服务返回错误'], ['declined', '未接受本次登录'], ['fields_invalid', '缺少有效'],
    ['malformed', '格式不兼容'], ['server_changed', '未切换服务'], ['state_mismatch', '状态不匹配']]) {
    const text = startupFailureLabel({ phase: 'account', stage: 'sdk_login', code: `jegotrip_login_${suffix}`, detail: 'private-marker' })
    assert.match(text, /^账号连接 \/ SDK 登录：/)
    assert.ok(text.includes(reason))
    assert.doesNotMatch(text, /private-marker|密码|重试/)
  }
})

void test('a closed startup queue retains its original transport cause without leaking the response', () => {
  for (const [stage, code, reason] of [
    ['logical_channel', 'jegotrip_channel_peer_reset', '重置'],
    ['logical_channel', 'jegotrip_channel_packet_invalid', '确认序号'],
    ['common_framing', 'jegotrip_common_peer_release', '主动释放'],
    ['common_framing', 'jegotrip_rpc_truncated', '被截断'],
  ]) {
    const text = startupFailureLabel({ phase: 'bootstrap', stage, code, body: 'private-material' })
    assert.ok(text.includes(reason))
    assert.doesNotMatch(text, /private-material|密码|登录被拒/)
  }
})

void test('bootstrap configuration errors are distinct from a rejected SDK login', () => {
  for (const code of ['jegotrip_config_submit_failed', 'jegotrip_config_response_closed', 'jegotrip_config_response_invalid',
    'jegotrip_config_rpc_error', 'jegotrip_config_declined', 'jegotrip_config_entry_missing', 'jegotrip_config_malformed',
    'jegotrip_provision_configuration_invalid', 'jegotrip_provision_reference_unsupported', 'jegotrip_provision_property_missing']) {
    const text = startupFailureLabel({ phase: 'bootstrap', stage: 'app_config', code })
    assert.match(text, /Bootstrap \/ 获取初始配置：/)
    assert.doesNotMatch(text, /未识别|密码|登录被拒/)
  }
})

void test('native startup TLS failure identifies the original bootstrap phase without claiming an exact certificate cause', () => {
  const label = startupFailureLabel({ phase: 'bootstrap', stage: 'router_tls', code: 'jegotrip_tls_handshake_failed' })
  assert.equal(label, 'Bootstrap / Router TLS：TLS握手或证书验证失败（仅失败阶段观察，不恢复连接或就绪）')
  for (const claim of ['名称不匹配', '授信过期', '注册成功', '已恢复', '可以接听']) assert.equal(label.includes(claim), false)
})
void test('native startup account and logical channel stages remain distinct from bootstrap TLS', () => {
  const label = startupFailureLabel({ phase: 'account', stage: 'logical_channel', code: 'jegotrip_logical_channel_timeout' })
  assert.equal(label, '账号连接 / 逻辑通道：逻辑通道超时（仅失败阶段观察，不恢复连接或就绪）')
  assert.match(startupFailureLabel({ phase: 'account', stage: 'router_control', code: 'jegotrip_router_control_rejected' }), /Router控制：Router拒绝连接/)
  assert.match(startupFailureLabel({ phase: 'bootstrap', stage: 'attempt', code: 'jegotrip_startup_timeout' }), /启动流程（具体阶段未确认）：准备超时/)
})
void test('unknown native startup diagnostics never reflect private strings URLs or tokens', () => {
  const label = startupFailureLabel({ phase: 'private-password', stage: 'https://private.invalid', code: 'token=secret' })
  assert.equal(label, unknown)
  for (const value of ['private-password', 'private.invalid', 'secret', 'token=']) assert.equal(label.includes(value), false)
})
void test('router assignment diagnostics identify the rejection without suggesting a new login', () => {
  for (const [suffix, text] of [['rpc_error', '返回服务错误'], ['declined', '拒绝分配地址'],
    ['reason', '回执包含错误说明'], ['invalid', '编号为零'], ['hint_rejected', '路由提示无效'], ['declined_again', '备用节点仍拒绝']]) {
    const label = startupFailureLabel({ phase: 'bootstrap', stage: 'router_control',
      code: `jegotrip_router_assignment_${suffix}`, reason: 'private-marker' })
    assert.ok(label.includes(text))
    assert.doesNotMatch(label, /private-marker|重新登录|密码/)
  }
})
void test('native startup diagnostic labels reject malformed and prototype property inputs', () => {
  for (const key of ['constructor', '__proto__', 'toString', 'hasOwnProperty']) {
    assert.equal(startupFailureLabel({ phase: key, stage: key, code: key }), unknown)
  }
  for (const value of [null, undefined, [], 'private-token', 1, {}, { phase: [], stage: {}, code: false }]) {
    assert.equal(startupFailureLabel(value), unknown)
  }
})
void test('native startup diagnostic rendering does not mutate the observation or attach ready and retry fields', () => {
  const value = Object.freeze({ phase: 'bootstrap', stage: 'preparation', code: 'jegotrip_startup_configuration_invalid' })
  const before = JSON.stringify(value)
  assert.match(startupFailureLabel(value), /准备参数：准备参数无效/)
  assert.equal(JSON.stringify(value), before)
  assert.deepEqual(Object.keys(value).sort(), ['code', 'phase', 'stage'])
})
