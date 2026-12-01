// The mixed path permits member labels, not an owner, realm override, or SDK credential.
import { parseChanges, type RelationChangeBody } from './relationWrite.ts'
import { groupPropertyList } from './groupManagement.ts'

export interface MixedGroupCreateBody {
  expected_revision: number; nonce: string; name: string; group_type: number
  members: RelationChangeBody[]; properties: { key: string; value: string | number }[]
  consent: true; resolution_read_consent: true; write_consent: true; properties_read_consent: boolean
}
const MAX_REQUEST_BYTES = 128 * 1024
const enc = new TextEncoder()
function text(s: string, max: number): boolean {
  return !s.includes('\0') && enc.encode(s).length <= max && new TextDecoder('utf-8', { fatal: true }).decode(enc.encode(s)) === s
}
function labelKind(label: string): 'uid' | 'aid' | null {
  const uid = (value: string) => /^[0-9]+_[1-9][0-9]*$/.exec(value)?.[0] === value
  if (!text(label, 512) || Array.from(label, (ch) => ch.charCodeAt(0)).some((n) => n < 32 || n === 127)) return null
  if (uid(label)) return 'uid'
  if (!label.startsWith('[') || !label.endsWith(']') || label.length <= 8) return null
  const colon = label.indexOf(':'); if (colon < 2) return null
  const kind = label.slice(1, colon), rest = label.slice(colon + 1, -1), at = rest.lastIndexOf('@')
  const value = at < 0 ? rest : rest.slice(0, at)
  if (at >= 0) {
    const authority = rest.slice(at + 1)
    if (!authority.includes('.') || Array.from(authority).some((ch) => ' []{}:/\\'.includes(ch))) return null
  } else if (kind !== 'uid') return null
  if (kind === 'uid') return uid(value) ? 'uid' : null
  if (kind === 'phone') return value.length > 2 && /^\+?[0-9]+$/.exec(value)?.[0] === value ? 'aid' : null
  if (kind === 'username') return /^[A-Za-z0-9+_][A-Za-z0-9+_.-]{0,63}$/.exec(value)?.[0] === value ? 'aid' : null
  if (kind === 'email') {
    const parts = value.split('@')
    return parts.length === 2 && value.length > 2 && parts[1]?.includes('.') === true ? 'aid' : null
  }
  return null
}

export function mixedGroupCreateBody(revision: number, nonce: string, name: string, groupType: number, membersJson: string, propertiesJson: string,
  consent: boolean, resolutionConsent: boolean, writeConsent: boolean, readAfter: boolean): MixedGroupCreateBody | null {
  if (!Number.isSafeInteger(revision) || revision < 1 || /^[0-9a-f]{32}$/.exec(nonce)?.[0] !== nonce || !name || !text(name, 65536)
    || !Number.isInteger(groupType) || groupType < 0 || groupType > 4 || consent !== true || resolutionConsent !== true || writeConsent !== true || typeof readAfter !== 'boolean'
    || enc.encode(membersJson).length + enc.encode(propertiesJson).length > MAX_REQUEST_BYTES) return null
  const members = parseChanges(membersJson, true)
  if (!members?.length) return null
  let hasAid = false, wire = 128 + enc.encode(name).length
  for (const m of members) {
    const kind = labelKind(m.label)
    if (!kind || !text(m.first, 65536) || !text(m.second, 65536) || m.properties.some((p) => p.key.includes(0) || p.value.includes(0))) return null
    hasAid ||= kind === 'aid'
    wire += 20 + enc.encode(m.label + m.first + m.second).length + m.properties.reduce((n, p) => n + 8 + p.key.length + p.value.length, 0)
  }
  if (!hasAid) return null
  const properties = groupPropertyList(propertiesJson, 0, 126, 0)
  if (!properties || properties.some((p) => !text(p.key, 65536) || ['Name','Type','Group.Org.Name','Group.Org.Type'].includes(p.key))) return null
  for (const p of properties) wire += 8 + enc.encode(p.key).length + (typeof p.value === 'number' ? 32 : enc.encode(p.value).length)
  const body: MixedGroupCreateBody = { expected_revision: revision, nonce, name, group_type: groupType, members, properties,
    consent: true, resolution_read_consent: true, write_consent: true, properties_read_consent: readAfter }
  return wire <= 65536 && enc.encode(JSON.stringify(body)).length <= MAX_REQUEST_BYTES ? body : null
}

export function captureMixedGroupCreateBody(value: unknown): MixedGroupCreateBody | null {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null
  const v = value as Record<string, unknown>
  const fields = ['expected_revision','nonce','name','group_type','members','properties','consent','resolution_read_consent','write_consent','properties_read_consent']
  if (Reflect.ownKeys(v).length !== fields.length || !fields.every((k) => Object.hasOwn(v, k)) || typeof v.expected_revision !== 'number'
    || typeof v.nonce !== 'string' || typeof v.name !== 'string' || typeof v.group_type !== 'number' || typeof v.properties_read_consent !== 'boolean'
    || !Array.isArray(v.members) || v.members.length > 128 || !Array.isArray(v.properties) || v.properties.length > 126) return null
  try {
    return mixedGroupCreateBody(v.expected_revision, v.nonce, v.name, v.group_type, JSON.stringify(v.members), JSON.stringify(v.properties),
      v.consent === true, v.resolution_read_consent === true, v.write_consent === true, v.properties_read_consent)
  } catch { return null }
}

export const MIXED_GROUP_SCOPE = '须由当前管理员会话提交。只在本次原 SDK 会话读取当前别名并批量解析成员，不能指定 owner 或更改域。建群 WRITE 与确认后属性 READ 分别授权；未知结果只核对，不重放。'
