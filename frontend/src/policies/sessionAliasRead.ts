// The only public observation is the number of triples in this complete reply.
// Neither a cached list, identity check, nor permission to write a relation.
export interface SessionAliasReadBody { expected_revision: number; read_consent: true }
export function sessionAliasBody(line: string, revision: number, consent: boolean): SessionAliasReadBody | null {
  if (line.length !== 44 || !/^app-account-[0-9a-f]{32}$/.test(line) || !Number.isSafeInteger(revision) || revision < 1 || consent !== true) return null
  return { expected_revision: revision, read_consent: true }
}
function exactObject(value: unknown, keys: string[]): value is Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return false
  const proto: unknown = Object.getPrototypeOf(value)
  return (proto === Object.prototype || proto === null) && Reflect.ownKeys(value).length === keys.length && keys.every((key) => {
    const field = Object.getOwnPropertyDescriptor(value, key)
    return field?.enumerable === true && Object.hasOwn(field, 'value')
  })
}
export function sessionAliasRows(reply: unknown): number | null {
  if (!exactObject(reply, ['status', 'message', 'data']) || reply.status !== 'ok' || reply.message !== 'ok' || !exactObject(reply.data, ['reported_rows'])) return null
  const n = reply.data.reported_rows
  return typeof n === 'number' && Number.isSafeInteger(n) && n >= 0 && n <= 128 && !Object.is(n, -0) ? n : null
}
