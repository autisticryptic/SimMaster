import test from 'node:test'
import assert from 'node:assert/strict'
import { sessionAliasBody, sessionAliasRows } from '../src/policies/sessionAliasRead.ts'
const line = 'app-account-0123456789abcdef0123456789abcdef'
const envelope = (data: unknown) => ({ status: 'ok', message: 'ok', data })
void test('session alias READ admits only this local account revision and explicit consent', () => {
  assert.deepEqual(sessionAliasBody(line, 1, true), { expected_revision: 1, read_consent: true }); assert.equal(sessionAliasBody(line, 1, false), null)
  for (const n of [0, -1, 0.5, NaN, Infinity, Number.MAX_SAFE_INTEGER + 1]) assert.equal(sessionAliasBody(line, n, true), null)
  for (const id of ['', line.toUpperCase(), line + '\n', line.slice(1), '../' + line, '+1234']) assert.equal(sessionAliasBody(id, 1, true), null)
})
void test('session alias count preserves zero and the maximum complete triple count', () => {
  for (const n of [0, 1, 2, 127, 128]) assert.equal(sessionAliasRows(envelope({ reported_rows: n })), n)
})
void test('session alias count rejects unverified and malformed success envelopes rather than defaulting to zero', () => {
  for (const reply of [null, 0, [], {}, { status: 'error', data: { reported_rows: 0 } }, { status: 'ok', data: { reported_rows: 0 } }, { ...envelope({ reported_rows: 0 }), message: 'private' }, { ...envelope({ reported_rows: 1 }), token: 'private' }, envelope(null), envelope([])]) assert.equal(sessionAliasRows(reply), null)
})
void test('session alias count rejects coercion extra private fields and out of range numbers', () => {
  for (const n of ['0', false, null, -0, -1, 1.5, Infinity, NaN, 129]) assert.equal(sessionAliasRows(envelope({ reported_rows: n })), null)
  for (const data of [{}, { reported_rows: 1, aliases: ['private'] }, { reported_rows: 1, [Symbol('private')]: true }]) assert.equal(sessionAliasRows(envelope(data)), null)
})
void test('session alias projection neither inherits fields nor evaluates accessors', () => {
  assert.equal(sessionAliasRows(envelope(Object.create({ reported_rows: 1 }))), null)
  assert.equal(sessionAliasRows(envelope(Object.defineProperty({}, 'reported_rows', { enumerable: true, get: () => { throw new Error('must not read') } }))), null)
  assert.equal(sessionAliasRows(envelope(Object.defineProperty({}, 'reported_rows', { value: 1 }))), null)
})
