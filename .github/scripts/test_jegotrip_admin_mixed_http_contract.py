"""Mixed admin HTTP SOURCE and SQLite micro-contracts; no SDK or native runner."""
from pathlib import Path
import re
import sqlite3
import unittest

R=Path(__file__).resolve().parents[2]
P=R/'backend/src/connectivity/app_voice/providers/jegotrip'
A=R/'backend/src/api'

def text(p):return p.read_text(encoding='utf-8')
def src(n):return text(P/n)

class AdminMixedContract(unittest.TestCase):
    def test_session_sql_is_actual_configured_unexpired_cookie_without_refresh(self):
        auth=text(A/'auth.rs').split('pub(crate) struct AdminSessionCheck',1)[1].split('fn is_authenticated',1)[0]
        current=auth.split('fn current_in',1)[1]
        self.assertIn('fn belongs_to(&self, database:',auth)
        self.assertIn('hash_session_token(&token)',auth)
        for marker in ('with_conn','DELETE ','UPDATE ','INSERT '):self.assertNotIn(marker,current)
        sql=re.search(r'"(SELECT EXISTS\(SELECT 1 FROM auth_config[^"\n]+)"',current)[1]
        db=sqlite3.connect(':memory:');self.addCleanup(db.close)
        db.executescript("CREATE TABLE auth_config(key,value); CREATE TABLE auth_sessions(session_hash,expires_at); INSERT INTO auth_sessions VALUES('original',100),('other',101);")
        check=lambda session,t:db.execute(sql,(session,t)).fetchone()[0]
        self.assertEqual(check('original',99),0)
        db.execute("INSERT INTO auth_config VALUES('admin_password_hash','synthetic')")
        self.assertEqual((check('original',99),check('original',100),check('missing',99)),(1,0,0))
        db.execute("DELETE FROM auth_sessions WHERE session_hash='original'")
        self.assertEqual((check('original',0),check('other',100)),(0,1))

    def test_optional_schema_only_migrates_explicit_config_and_does_not_rebrand_rows(self):
        store=src('group_create_store.rs');acct=src('account_store.rs')
        self.assertEqual(acct.count('if config.profile.group_mixed_write.is_some(){super::group_create_store::enable_admin_mixed(&tx)?;}'),2)
        ddl=re.search(r'execute_batch\("(CREATE TABLE IF NOT EXISTS app_voice_group_creations[^"\\]+)"',store)[1]
        add=re.search(r'execute_batch\("(ALTER TABLE app_voice_group_creations ADD COLUMN admin_mixed_hash[^"\\]+)"',store)[1]
        immutable=re.search(r'execute_batch\("(CREATE TRIGGER IF NOT EXISTS app_voice_admin_mixed_mode_immutable[^"\\]+)"',store)[1]
        insert=re.findall(r'"(INSERT INTO app_voice_group_creations[^"\\]+)"',store)
        mixed=next(q for q in insert if 'admin_mixed_hash' in q)
        sql=re.search(r'"(SELECT CASE WHEN admin_mixed_hash IS NULL[^"\\]+)"',store)[1]
        c=sqlite3.connect(':memory:');self.addCleanup(c.close)
        old=('acct','a'*32);new=('acct','b'*32)
        c.executescript(ddl);c.execute(insert[0],(*old,1,2,2,1,b'R'*32));c.executescript(add);c.executescript(immutable)
        self.assertEqual(c.execute(sql,old).fetchone(),(0,))
        c.execute(mixed,(*new,2,2,2,1,b'M'*32));self.assertEqual(c.execute(sql,new).fetchone(),(1,))
        for set_clause,row in [('admin_mixed_hash=body_hash',old),('admin_mixed_hash=NULL',new),('body_hash=zeroblob(32)',new)]:
            with self.assertRaises(sqlite3.IntegrityError):
                c.execute(f'UPDATE app_voice_group_creations SET {set_clause} WHERE line_id=? AND user_nonce=?',row)
        self.assertIn('1 if legacy==GroupWriteOperation::Create=>Ok(GroupWriteOperation::CreateMixed)',store)
        self.assertIn('original-admin-mixed-group-preparation-v1',src('group_mixed_input.rs'))

    def test_original_admin_check_remains_in_same_stores_through_prepare_and_send(self):
        intent=src('relation_intent.rs'); j=src('relation_journal.rs'); entry=src('account_mixed_http.rs')
        self.assertIn('mixed_admin!=admin.is_some()||admin.as_ref().is_some_and(|a|!a.belongs_to(&database))',intent)
        self.assertLess(intent.index('!a.current_in(&tx)'),intent.index('INSERT INTO app_voice_relation_intents'))
        read=intent.split('fn require_read_preparation',1)[1].split('fn bind(',1)[0]
        self.assertIn('self.require_admin(&tx)?;',read)
        physical=j.split('fn mixed_row(',1)[1].split('fn arm(',1)[0]
        self.assertIn('self.action.intent.as_ref().ok_or(SCOPE)?.require_admin(c)?',physical)
        self.assertIn('self.mixed_row(&tx,Some(id))?',physical)
        self.assertIn('if !admin.current(&self.database){return Err(ADMIN_REQUIRED);}',entry)
        self.assertIn('scratch.0.belongs_to(&scope)',src('account_mixed_group.rs'))

    def test_possibly_sent_status_and_authorized_property_read_have_separate_checks(self):
        j=src('relation_journal.rs'); resolved=j.split('fn resolve(',1)[1].split('fn cancel(',1)[0]
        self.assertNotIn('require_admin(',resolved)
        self.assertLess(resolved.index('tx.commit()'),resolved.index('let token=CreateCommit'))
        self.assertIn('self.intent.require_admin(c)?;self.intent.fixed(c,1,Some(self.write))?',j.split('impl CreateCommit',1)[1])
        i=src('relation_intent.rs');self.assertNotIn('require_admin(',i.split('pub(super) fn require_bound',1)[1].split('pub(in super::super) fn cancel',1)[0])
        self.assertIn('if old==QUEUED',j)

    def test_dto_is_bounded_and_borrowed_metadata_is_charged_before_assigning_intent(self):
        route=text(A/'app_voice_group_mixed.rs'); f=route.split('struct MixedFields',1)[1].split('impl Drop for MixedFields',1)[0]
        for k in ('owner_uid','group_id','token','domain','transport','role_override'):
            self.assertNotIn(k,f)
        for k in ('de.deserialize_map(MapOnly','Vec<Object<MixedMember>>','MAX_MIXED_REQUEST_BYTES:usize=128*1024','uri.query().is_some()','!request.resolution_read_consent','!request.write_consent','mixed_label_is_uid'):
            self.assertIn(k,route)
        self.assertLess(route.index('reserve_admin_mixed_scratch'),route.index('.collect::<Vec<_>>()'))
        self.assertLess(route.index('drop(request);drop(scratch);'),route.index('finish_admin_mixed_group(p)'))
        self.assertIn('if !has_aid||wire>MAX_FIELD_BYTES',route)

    def test_legacy_does_not_gain_mixed_or_renew_terminal_nonce(self):
        self.assertIn('request.operation==GroupWriteOperation::CreateMixed{return failure(',text(A/'app_voice_group_management.rs'))
        self.assertIn('GroupWriteOperation::CreateOwnerOnly|GroupWriteOperation::CreateMixed=>false',src('group_management.rs'))
        self.assertIn('if admin_mixed{"app_account_relation_nonce_retired"}else{SCOPE}',src('account_mixed_group.rs'))
        self.assertIn('group_mixed_write_supported:None',src('account_runtime.rs'))

    def test_destructive_network_and_auth_fault_cases_are_mounted_as_existing_actions_scope(self):
        test=text(A/'app_voice_group_mixed_http_tests.rs');self.assertIn('include!("app_voice_group_mixed_http_tests.rs")',text(A/'app_voice_http_tests.rs'))
        for k in ('mixed_admin_http_original_create_and_independent_read_pair_with_distinct_history','mixed_admin_http_logout_before_actor_admission_retires_the_same_intent','mixed_admin_http_revocation_after_send_preserves_commit_without_reply_or_after_read','im_send_actor_barrier_for_test'):
            self.assertIn(k,test)
        wire=src('mixed_group_write_account_tests.rs').split('fn admin_mixed_revocation_at_router_boundary_does_not_emit_create',1)[1].split('#[tokio::test]',1)[0]
        self.assertLess(wire.index('gate.entered()'),wire.index('replace_admin_password_hash'))
        self.assertLess(wire.index('replace_admin_password_hash'),wire.index('gate.release()'))
        self.assertIn('join_faulted(m,(3,j.1,true,false)).await',wire)

    def test_frontend_mode_and_same_origin_unknown_lock_are_independent(self):
        web=R/'frontend/src';pane=text(web/'pages/sim/AppGroupCreatePane.tsx');flow=text(web/'policies/groupCreateFlow.ts');api=text(web/'api/current.ts')
        for need in ('props.mixedInstalled === true',"mode === 'create_mixed'",'resolutionConsent','readInstalled && form.readConsent','simadmin-relation-write-v1:${lineId}','ifAvailable: true','setForm(empty)'):
            self.assertIn(need,pane)
        self.assertIn("captureMixedGroupCreateBody(input), 'create_mixed'",flow)
        self.assertLess(flow.index('storeRelationMarker('),flow.index('await ports.post(body)'))
        self.assertIn('relationMarkerResolved(marker, after)',flow)
        method=api.split('async createMixedGroup',1)[1].split('async createOwnerOnlyGroup',1)[0]
        self.assertIn('/groups/create/mixed',method);self.assertIn('skipAuthRedirect: true',method)
        self.assertTrue(method.rstrip().endswith('}'), 'API client class methods cannot end in a comma')

    def test_original_frontend_runners_cover_exact_mixed_own_history_and_reload(self):
        ui=R/'frontend';self.assertIn(' tests/groupMixedCreate.test.ts',text(ui/'package.json'));self.assertIn(".concat(['jegotrip-group-mixed.spec.ts'])",text(ui/'playwright.jegotrip.config.ts'))
        browser=text(ui/'e2e/jegotrip-group-mixed.spec.ts');unit=text(ui/'tests/groupMixedCreate.test.ts')
        self.assertIn('same-tag legacy history',browser);self.assertIn('await page.reload()',browser)
        self.assertIn('expect(posts).toBe(1)',browser);self.assertIn('group-mixed-unknown',browser)
        self.assertIn('lost mixed reply blocks another nonce',unit)
        self.assertNotRegex(unit,r'\b(?:const|let|var)\s+private\b')

if __name__=='__main__':unittest.main()
