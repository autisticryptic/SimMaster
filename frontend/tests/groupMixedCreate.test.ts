import test from 'node:test'
import assert from 'node:assert/strict'
import { captureMixedGroupCreateBody, mixedGroupCreateBody } from '../src/policies/groupMixedCreate.ts'
import { captureGroupCreateBody, groupCreateOutcome } from '../src/policies/groupCreate.ts'
import { captureOwnerOnlyBody } from '../src/policies/groupOwnerOnly.ts'
import { submitMixedGroupOnce, type MixedCreatePorts } from '../src/policies/groupCreateFlow.ts'
import { relationNonceTags } from '../src/policies/relationWrite.ts'
import { loadRelationMarker, relationStorageKey, type RelationMarkerStore } from '../src/policies/relationWriteStorage.ts'

const line = 'mixed-fixture', nonce = '5'.repeat(32)
const labels = ['[uid:33_7]', '[username:alice@realm.invalid]', '[phone:+12345@realm.invalid]']
const members = labels.map((label) => ({ label, relation_type: 257, first: 'first', second: '', properties: [] }))
const empty = { intents: [], writes: [] }
function storage(): RelationMarkerStore {
  const data = new Map<string, string>()
  return { getItem: (k) => data.get(k) ?? null, setItem: (k,v) => { data.set(k,v) }, removeItem: (k) => { data.delete(k) } }
}
function body(readAfter = true) {
  const b = mixedGroupCreateBody(1,nonce,'private-mixed-name',0,JSON.stringify(members),'[]',true,true,true,readAfter)
  assert.ok(b); return b
}
async function history(operation = 'create_mixed', unresolved = false) {
  const tags = await relationNonceTags(nonce)
  const meta = { management: { operation, properties: 2 }, target_kind: 'group', additions: 0, updates: 0, removals: 0, updated_at: '2026-01-01T00:00:00Z' }
  return { intents: [{ ...meta, id: 4, state: 'bound', write_id: 7, nonce_tag: tags.intentTag }],
    writes: [{ ...meta, id: 7, state: unresolved ? 'uncertain' : 'confirmed', nonce_tag: tags.writeTag, base_time: unresolved ? null : '-7', update_time: unresolved ? null : '12' }] }
}
const read = { state: 'observed', accepted: true, properties: 1 }

void test('mixed form captures labels with independent resolution and write consent', () => {
  const good = body(); assert.deepEqual(good.members, members)
  assert.equal(good.resolution_read_consent,true);assert.equal(body(false).properties_read_consent,false)
  for (const field of ['consent','resolution_read_consent','write_consent']) assert.equal(captureMixedGroupCreateBody({ ...good,[field]:false }),null)
  assert.equal(captureGroupCreateBody(good),null);assert.equal(captureOwnerOnlyBody(good),null)
})
void test('mixed form rejects owner override duplicate labels invalid AIDs and excess bytes', () => {
  const good = body()
  for (const field of ['owner','expected_owner_uid','realm','group_id','token','operation']) assert.equal(captureMixedGroupCreateBody({ ...good,[field]:'other' }),null)
  for (const label of ['[username:alice]', '[phone:+12@singlerealm]', '[uid:33_7]', '1_2', '[email:name@domain@realm.invalid]']) {
    assert.equal(captureMixedGroupCreateBody({ ...good,members:[{ ...members[0],label }] }),null)
  }
  assert.equal(captureMixedGroupCreateBody({ ...good,members:[members[1],members[1]] }),null)
  assert.equal(captureMixedGroupCreateBody({ ...good,properties:[{ key:'Group.Org.Name',value:'override' }] }),null)
  assert.equal(mixedGroupCreateBody(1,nonce,'a'.repeat(65536),0,JSON.stringify(members),'[]',true,true,true,false),null)
  const copied = captureMixedGroupCreateBody(good); assert.ok(copied); good.members[0].first = 'mutable'; assert.equal(copied.members[0].first,'first')
})
void test('mixed result rejects old modes unresolved writes and leaked response fields', async () => {
  const write = (await history()).writes[0]
  const data = { write, properties_read: read }
  assert.equal(groupCreateOutcome(data),null)
  assert.equal(groupCreateOutcome(data,'create_mixed')?.write.management?.operation,'create_mixed')
  assert.equal(groupCreateOutcome({ ...data, group_id:'private' },'create_mixed'),null)
  assert.equal(groupCreateOutcome({ write: (await history('create_mixed',true)).writes[0],properties_read:{ state:'not_attempted',accepted:null,properties:null } },'create_mixed'),null)
  assert.equal(groupCreateOutcome({ write: (await history('create')).writes[0],properties_read:read },'create_mixed'),null)
})
void test('mixed one-shot stores only an opaque marker and requires paired durable result', async () => {
  const h = await history(), s = storage();let reads=0,posts=0
  const p: MixedCreatePorts = { storage:s,current:()=>true,read:()=>Promise.resolve(++reads===1 ? empty : h),post:(submitted)=>{
    posts++;assert.deepEqual(submitted,body());const raw=s.getItem(relationStorageKey(line));assert.ok(raw)
    for (const private of [nonce,'private-mixed-name','alice','realm.invalid']) assert.ok(!raw.includes(private))
    assert.equal(loadRelationMarker(s,line)?.management?.operation,'create_mixed')
    return Promise.resolve({ write:h.writes[0],properties_read:read })
  } }
  const result=await submitMixedGroupOnce(p,line,body());assert.equal(result.status,'observed_terminal');assert.equal(result.create?.read.properties,1)
  assert.equal(posts,1);assert.equal(reads,2);assert.equal(loadRelationMarker(s,line),null)
})
void test('lost mixed reply blocks another nonce even when old mode has identical tags', async () => {
  for (const h of [await history('create'),await history('create_mixed',true),empty]) {
    const s=storage();let reads=0,posts=0
    const p:MixedCreatePorts={storage:s,current:()=>true,read:()=>Promise.resolve(++reads===1?empty:h),post:()=>{posts++;return Promise.reject(new Error('lost'))}}
    assert.equal((await submitMixedGroupOnce(p,line,body())).status,'unresolved')
    assert.equal((await submitMixedGroupOnce(p,line,{ ...body(),nonce:'c'.repeat(32) })).status,'blocked')
    assert.equal(posts,1);assert.equal(loadRelationMarker(s,line)?.management?.operation,'create_mixed')
  }
})
void test('unrequested property observation stays hidden and stale submit keeps marker', async () => {
  const h=await history(),s=storage();let reads=0
  const p:MixedCreatePorts={storage:s,current:()=>true,read:()=>Promise.resolve(++reads===1?empty:h),post:()=>Promise.resolve({write:h.writes[0],properties_read:read})}
  const result=await submitMixedGroupOnce(p,line,body(false));assert.equal(result.status,'observed_terminal');assert.equal(result.create,undefined)
  assert.equal(loadRelationMarker(s,line),null)
  let active=true
  const stale:MixedCreatePorts={...p,current:()=>active,read:()=>Promise.resolve(empty),post:()=>{active=false;return Promise.resolve({write:h.writes[0],properties_read:read})}}
  assert.equal((await submitMixedGroupOnce(stale,line,body())).status,'stale');assert.ok(loadRelationMarker(s,line))
})
