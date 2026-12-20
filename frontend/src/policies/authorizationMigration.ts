import type { JegotripAuthorizationMigration } from '../api/current'

const UUID = /^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$/
const MAX_BYTES = 256 * 1024

function plainObject(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value)
}
function onlyKeys(value: Record<string, unknown>, required: string[], optional: string[] = []) {
  const actual = Object.keys(value)
  return required.every(key => Object.hasOwn(value, key))
    && actual.every(key => required.includes(key) || optional.includes(key))
}
function text(value: unknown, minimum: number, maximum: number, digits = false): value is string {
  return typeof value === 'string' && value.length >= minimum && value.length <= maximum
    && [...value].every(char => { const code = char.charCodeAt(0); return code >= 32 && code !== 127 })
    && (!digits || /^\d+$/.test(value))
}
function optionalText(value: unknown, maximum: number): value is string | null | undefined {
  return value === undefined || value === null || text(value, 1, maximum)
}

// Strict local preview parser. It never treats a parsed file as authorization:
// the authenticated backend still verifies the account/UUID with the server.
export function parseAuthorizationMigration(raw: string): JegotripAuthorizationMigration {
  if (!raw || new TextEncoder().encode(raw).length > MAX_BYTES) throw new Error('authorization_migration_invalid')
  let value: unknown
  try { value = JSON.parse(raw) } catch { throw new Error('authorization_migration_invalid') }
  if (!plainObject(value) || !onlyKeys(value,
    ['format', 'version', 'exported_at', 'source', 'account', 'device', 'authorization'], ['app_version', 'app_version_code'])) {
    throw new Error('authorization_migration_invalid')
  }
  const exportedAt = value.exported_at
  if (value.format !== 'jegotrip-authorization-migration' || value.version !== 1 || value.source !== 'android_root_phone'
    || typeof exportedAt !== 'number' || !Number.isSafeInteger(exportedAt) || exportedAt < 0) {
    throw new Error('authorization_migration_invalid')
  }
  const appVersion = value.app_version
  if (appVersion !== null && appVersion !== undefined
    && (typeof appVersion !== 'string' || !/^\d{1,4}(?:\.\d{1,4}){1,4}$/.test(appVersion) || appVersion.length > 24)) {
    throw new Error('authorization_migration_invalid')
  }
  const appVersionCode = value.app_version_code
  if (appVersionCode !== null && appVersionCode !== undefined
    && (typeof appVersionCode !== 'number' || !Number.isSafeInteger(appVersionCode)
      || appVersionCode <= 0 || appVersionCode > 2147483647)) {
    throw new Error('authorization_migration_invalid')
  }
  const account = value.account
  if (!plainObject(account) || !onlyKeys(account, ['country_code', 'mobile', 'username'], ['account_id'])
    || !text(account.country_code, 1, 4, true) || !text(account.mobile, 1, 20, true)
    || !text(account.username, 1, 254) || !account.username.trim()
    || !optionalText(account.account_id, 254)) throw new Error('authorization_migration_invalid')
  const device = value.device
  if (!plainObject(device) || !onlyKeys(device, ['app_device_uuid'])
    || typeof device.app_device_uuid !== 'string' || !UUID.test(device.app_device_uuid)) {
    throw new Error('authorization_migration_invalid')
  }
  const authorization = value.authorization
  if (!plainObject(authorization) || !onlyKeys(authorization, ['app_session_token'])
    || !text(authorization.app_session_token, 1, 4096)) throw new Error('authorization_migration_invalid')
  return value as unknown as JegotripAuthorizationMigration
}

export function maskedMigrationAccount(file: JegotripAuthorizationMigration): string {
  return `+${file.account.country_code}***${file.account.mobile.slice(-4)}`
}
export function migrationIdentityLine(file: JegotripAuthorizationMigration): string {
  return `+${file.account.country_code}${file.account.mobile}`
}
export function targetIdentityLine(number: string | null | undefined): string | null {
  const value = (number ?? '').trim()
  return /^\+\d{3,24}$/.test(value) ? value : null
}
export function authorizationImportError(error: unknown): string {
  const text = error instanceof Error ? error.message : typeof error === 'string' ? error : ''
  if (text.includes('app_login_identity_mismatch')) return '文件账号与当前线路账号不一致，未修改线路配置。'
  if (text.includes('app_login_device_untrusted')) return '服务器未认可该手机 App UUID 的当前授信，未修改线路配置。'
  if (text.includes('app_login_business_not_enabled')) return '服务器显示该账号托管未开启，未修改线路配置。'
  if (text.includes('app_login_session_revoked')) return '手机 App 会话已过期或被撤销，请重新登录 App 后导出，未修改线路配置。'
  if (text.includes('app_login_line_conflict')) return '线路仍在运行、版本已变化或账号未关联，请暂停并刷新后重试。'
  if (text.includes('app_login_device_identity_conflict') || text.includes('app_login_device_identity_in_use')) return '设备标识被其他账号占用或正在使用，未修改线路配置。'
  if (text.includes('app_login_request_invalid')) return '授权迁移文件无效或格式不受支持。'
  return '服务器验证或导入未完成，线路配置未被覆盖。'
}
