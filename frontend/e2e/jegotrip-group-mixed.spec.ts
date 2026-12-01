import { test, expect, type Page } from '@playwright/test'
const line='app-account-0123456789abcdef0123456789abcdef', base=`/api/non-3gpp/accounts/${line}`, nonce='5'.repeat(32)
const key=`simadmin:relation-pending:v1:${line}`, path='/e2e/fixtures/group-mixed.html'
const mode='按当前会话解析混合成员建群', submit='执行本次混合成员群组创建', check='核对创建与所有关系未决记录（只读）'
const unresolved=/本次关系修改尚未核实/
const members=['[uid:33_7]','[username:alice@realm.invalid]','[phone:+12345@realm.invalid]'].map((label)=>({label,relation_type:257,first:'first',second:'',properties:[]}))
const meta={target_kind:'group',additions:0,updates:0,removals:0,updated_at:'2026-01-01T00:00:00Z'}
interface Marker { intentTag:string;writeTag:string;management:{operation:string} }
async function captureMarker(page:Page):Promise<Marker>{
  const raw=await page.evaluate((k)=>localStorage.getItem(k),key)
  expect(raw).not.toBeNull()
  for(const hidden of [nonce,'private-mixed-name','alice','realm.invalid'])expect(raw).not.toContain(hidden)
  const marker=JSON.parse(raw??'null') as Marker
  expect(marker.management.operation).toBe('create_mixed');expect(marker.intentTag).toMatch(/^[0-9a-f]{64}$/);expect(marker.writeTag).toMatch(/^[0-9a-f]{64}$/)
  return marker
}
async function draft(page:Page){
  await page.getByRole('checkbox',{name:mode,exact:true}).check()
  await expect(page.getByLabel('创建预期 owner 原 UID',{exact:true})).toHaveCount(0)
  await page.getByRole('button',{name:check,exact:true}).click()
  await page.getByLabel('创建群组名称',{exact:true}).fill('private-mixed-name')
  await page.getByLabel('创建初始成员 JSON',{exact:true}).fill(JSON.stringify(members))
  await page.getByLabel('创建本次 nonce',{exact:true}).fill(nonce)
  await page.getByRole('checkbox',{name:'确认本次群组名称和完整初始成员记录',exact:true}).check()
  await page.getByRole('checkbox',{name:'授权本次创建 WRITE，不重放未知结果',exact:true}).check()
  await expect(page.getByRole('button',{name:submit,exact:true})).toBeDisabled()
  await page.getByRole('checkbox',{name:'授权本次读取当前别名与批量解析成员',exact:true}).check()
  await expect(page.getByRole('button',{name:submit,exact:true})).toBeEnabled()
}
async function pictures(page:Page,name:string){
  await page.screenshot({path:`test-results/jegotrip-device-ui/${name}-desktop.png`, fullPage:true,animations:'disabled'})
  await page.setViewportSize({width:390,height:844});expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1)).toBe(true)
  await page.screenshot({path:`test-results/jegotrip-device-ui/${name}-mobile.png`,fullPage:true,animations:'disabled'})
}

test('mixed group uses separate member resolution and postcommit consent with exactly one POST',async({page})=>{
  let posts=0, marker:Marker|undefined
  const management={operation:'create_mixed',properties:2}
  const write=()=>({...meta,id:7,nonce_tag:marker?.writeTag,state:'confirmed',base_time:'-7',update_time:'12',management})
  page.on('dialog',async d=>{expect(d.message()).toContain('当前管理员');await d.accept()})
  await page.route(u=>u.pathname.startsWith('/api/'),async route=>{
    const r=route.request(), p=new URL(r.url()).pathname
    if(r.method()==='POST'){
      expect(p).toBe(`${base}/groups/create/mixed`)
      expect(r.postDataJSON()).toEqual({expected_revision:1,nonce,name:'private-mixed-name',group_type:1,members,properties:[],consent:true,resolution_read_consent:true,write_consent:true,properties_read_consent:true})
      marker=await captureMarker(page);posts++
      await route.fulfill({json:{status:'ok',data:{write:write(),properties_read:{state:'observed',accepted:true,properties:1}}}});return
    }
    expect(r.method()).toBe('GET');expect([`${base}/relation-intents`,`${base}/relation-writes`]).toContain(p)
    await route.fulfill({json:{status:'ok',data:!marker?[]:p.endsWith('/relation-intents')?[{...meta,id:4,state:'bound',nonce_tag:marker.intentTag,write_id:7,management}]:[write()]}})
  })
  await page.setViewportSize({width:1280,height:1000})
  await page.goto(`${path}?mixed=off`);await expect(page.getByRole('checkbox',{name:mode,exact:true})).toHaveCount(0)
  await page.goto(path);await draft(page)
  await page.getByRole('checkbox',{name:'独立授权本次已确认创建后的属性 READ',exact:true}).check()
  await page.getByRole('button',{name:submit,exact:true}).click()
  await expect(page.getByText(/创建记录 #7 · confirmed；独立属性 READ：observed · 属性 1/)).toBeVisible()
  await expect(page.getByLabel('创建初始成员 JSON',{exact:true})).toHaveValue('[]')
  expect(await page.evaluate(k=>localStorage.getItem(k),key)).toBeNull();expect(posts).toBe(1)
  await pictures(page,'group-mixed')
})

test('mixed Unknown keeps its marker across reload and same-tag legacy history',async({page})=>{
  let posts=0, marker:Marker|undefined
  const management={operation:'create',properties:2}
  page.on('dialog',async d=>{await d.accept()})
  await page.route(u=>u.pathname.startsWith('/api/'),async route=>{
    const r=route.request(), p=new URL(r.url()).pathname
    if(r.method()==='POST'){
      expect(p).toBe(`${base}/groups/create/mixed`);expect((r.postDataJSON() as {properties_read_consent:boolean}).properties_read_consent).toBe(false)
      marker=await captureMarker(page);posts++;await route.abort();return
    }
    expect(r.method()).toBe('GET');expect([`${base}/relation-intents`,`${base}/relation-writes`]).toContain(p)
    // A different mode with the same tags and counts cannot settle this marker.
    await route.fulfill({json:{status:'ok',data:!marker?[]:p.endsWith('/relation-intents')?[{...meta,id:4,state:'bound',nonce_tag:marker.intentTag,write_id:7,management}]:[{...meta,id:7,nonce_tag:marker.writeTag,state:'confirmed',base_time:'-7',update_time:'12',management}]}})
  })
  await page.setViewportSize({width:1280,height:1000});await page.goto(path);await draft(page)
  await page.getByRole('button',{name:submit,exact:true}).click();await expect(page.getByText(unresolved)).toBeVisible()
  const before=await page.evaluate(k=>localStorage.getItem(k),key);expect(before).not.toBeNull()
  await page.reload();await page.getByRole('button',{name:check,exact:true}).click();await expect(page.getByText(unresolved)).toBeVisible()
  await expect(page.getByRole('button',{name:'执行本次显式成员群组创建',exact:true})).toBeDisabled()
  await page.getByRole('checkbox',{name:mode,exact:true}).check();await page.getByRole('button',{name:check,exact:true}).click()
  await expect(page.getByText(unresolved)).toBeVisible();await expect(page.getByRole('button',{name:submit,exact:true})).toBeDisabled()
  expect(await page.evaluate(k=>localStorage.getItem(k),key)).toBe(before);expect(posts).toBe(1)
  await pictures(page,'group-mixed-unknown')
})
