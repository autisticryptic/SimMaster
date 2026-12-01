"""Source and synthetic SQLite fences for mixed CREATE. Native IO is checked in Actions."""
from pathlib import Path
import re
import sqlite3
import unittest

ROOT=Path(__file__).resolve().parents[2]
P=ROOT/'backend/src/connectivity/app_voice/providers/jegotrip'
def src(name):return (P/name).read_text(encoding='utf-8')

class MixedWriteContract(unittest.TestCase):
    def test_installation_and_current_independent_consent(self):
        self.assertIn('group_mixed_write:false',src('runtime_backend.rs'))
        config=src('runtime_relation_updates.rs').split('fn with_group_mixed_write',1)[1].split('impl NativeHostingBackend',1)[0]
        for k in ('!config.write','self.group_creation.is_none()','!self.session_alias_read','self.common_bootstrap.is_none()','self.gateway_uri.is_some()'):
            self.assertIn(k,config)
        s=src('account_mixed_write.rs').split('fn approve_mixed_group',1)[1].split('async fn submit_mixed_group',1)[0]
        for k in ('if !write_consent','group_mixed_write_enabled()','material.require_current(self)?','properties_read_consent&&(!draft.read_properties', 'canonical_for_mixed_write('):
            self.assertIn(k,s)
        self.assertLess(s.index('if !write_consent'),s.index('MixedWriteApproval{'))
        self.assertNotIn('.await',s)

    def test_mixed_capability_keeps_only_original_witnesses(self):
        s=src('account_mixed_write.rs').split('struct MixedGroupWrite',1)[1].split('struct PreparedMixedWrite',1)[0]
        for k in ('self.approval.matches(draft,scope)','self.alias.matches(owner,scope)','self.query.shares_alias_source(&self.alias)','self.aliases.current()','self.resolution.current_for_write(&self.query)','first_for_mixed('):self.assertIn(k,s)
        self.assertNotIn('ManagedRun',s);self.assertNotIn('RelationIntent',s);self.assertNotIn('with_conn',s)
        b=src('ue_batch_read.rs').split('fn current_for_write',1)[1].split('fn member_rows',1)[0]
        self.assertIn('Arc::ptr_eq(query,self.read.query())',b);self.assertIn('query.current_target()',b)

    def test_legacy_cannot_bind_or_encode_the_read_draft(self):
        i=src('relation_intent.rs');self.assertLess(i.index('if self.message.preparation_only(){return Err(SCOPE);}'),i.index('RelationAction::original_captured'))
        j=src('relation_journal.rs');self.assertIn('RelationPayload::Mixed(work) if intent.is_some()&&message.mixed_read_draft()',j)
        self.assertIn('if self.mixed.is_some()||slot.cancelled',j)
        self.assertIn('if action.mixed.is_some()||hash.as_slice()!=',j)
        self.assertIn('if self.preparation_only{return Err(CodecError::InvalidField);}',src('group_create.rs'))
        b=src('group_mixed_materialize.rs').split('fn canonical_for_mixed_write',1)[1].split('fn matches_draft',1)[0]
        self.assertLess(b.index('approval.matches(&self.draft,scope)'),b.index('scope.reserve_native_rpc(size'))
        self.assertLess(b.index('scope.reserve_native_rpc(size'),b.index('Vec::with_capacity(size)'))

    def test_canonical_arguments_are_bound_atomically_to_original_intent(self):
        body=src('relation_journal.rs').split('fn capture(database:',1)[1].split('fn live(&self)',1)[0]
        k=('original-mixed-relation-intent-v1','TransactionBehavior::Immediate','INSERT INTO app_voice_relation_writes','SET arguments_hash=?2','intent.commit_binding(&tx,id)?','tx.commit()')
        self.assertEqual([body.index(x) for x in k],sorted(body.index(x) for x in k))
        self.assertNotIn('SET body_hash',body)
        self.assertIn('digest,&[u8::from(m.read_after())]',body)

    def test_submit_and_independent_read_remain_original_and_separate(self):
        s=src('account_mixed_write.rs').split('async fn submit_mixed_group',1)[1].split('#[cfg(test)]',1)[0]
        k=('p.require_current(self)?','controller.phase()!=Phase::Hosted','commands.original_im_binding','p.intent.bind_mixed(binding,mixed)?','action.permit_mixed()?','commands.update_relations(', 'drop(p);','Self::committed_group_view(')
        self.assertEqual([s.index(x) for x in k],sorted(s.index(x) for x in k))
        self.assertIn('timeout_at(p.deadline.into()',s)
        j=src('relation_journal.rs').split('fn resolve(',1)[1].split('fn cancel(',1)[0]
        self.assertLess(j.index('tx.commit()'),j.index('let token=CreateCommit'))
        self.assertIn('created.accepted&&input.read_properties&&self.action.mixed.as_ref().is_none_or(|m|m.read_after())',j)
        self.assertIn('creation_receipt:None',src('relation_journal.rs'))

    def test_only_real_router_polls_start_the_new_write_phase(self):
        a=src('transport_actor.rs');self.assertIn('!work.permit.mixed_physical_write()&&!work.permit.begin_write(packets.call_id)',a)
        guard=src('group_event_packets.rs').split('fn poll_original_write',1)[1].split('fn direct_reply',1)[0]
        self.assertLess(guard.index('!e.current(Instant::now())||!e.begin_mixed_wire()'),guard.index('std::future::Future::poll(original.as_mut(),cx)'))
        self.assertIn('poll_original_write(poll_before(&scope,io.write(&bytes[offset..]),end),event)',src('router_runtime.rs'))
        j=src('relation_journal.rs');self.assertIn('QUEUED=>self.begin_write(id)',j)
        self.assertIn('self.action.mixed_current()&&self.durable_wire_check(id)&&self.action.mixed_current()',j)
        self.assertIn('if old==QUEUED',j);self.assertIn('else{self.action.scope().close();}',j)

    def test_same_sql_snapshot_checks_current_bound_request_and_other_unknown(self):
        j=src('relation_journal.rs');body=j.split('fn durable_wire_check',1)[1].split('fn arm(',1)[0]
        for k in ('TransactionBehavior::Deferred','self.action.validate(&tx)?','self.fixed(&tx)?','self.mixed_row(&tx,Some(id))?','tx.commit()'):self.assertIn(k,body)
        sql=re.search(r'"(SELECT EXISTS\(SELECT 1 FROM app_voice_relation_writes w WHERE w\.id=\?1[^"\n]+)"',j)[1]
        c=sqlite3.connect(':memory:');self.addCleanup(c.close)
        c.executescript("CREATE TABLE app_voice_relation_writes(id INTEGER,line_id TEXT,state INTEGER,request_id INTEGER);INSERT INTO app_voice_relation_writes VALUES(1,'original',0,NULL),(2,'other',0,7);")
        def ok(row,request):return c.execute(sql,(row,request)).fetchone()[0]
        self.assertEqual(ok(1,None),1);self.assertEqual(ok(1,7),0)
        c.execute('UPDATE app_voice_relation_writes SET request_id=9 WHERE id=1');self.assertEqual(ok(1,9),1);self.assertEqual(ok(1,10),0)
        c.execute("INSERT INTO app_voice_relation_writes VALUES(3,'original',0,10)");self.assertEqual(ok(1,9),0)
        c.execute('UPDATE app_voice_relation_writes SET state=3 WHERE id=3');self.assertEqual(ok(1,9),1)
        c.execute('UPDATE app_voice_relation_writes SET state=1 WHERE id=1');self.assertEqual(ok(1,9),0)

    def test_fixture_keeps_canonical_packet_and_receipt_proof(self):
        self.assertIn('#[path="mixed_group_write_account_tests.rs"]mod write;',src('mixed_group_account_tests.rs'))
        peer=src('mixed_group_write_peer.rs')
        for k in ('at most one authorized CREATE','physical.as_slice()','independent READ only after successful durable CREATE result','r.bytes().unwrap(),GROUP'):self.assertIn(k,peer)
        self.assertIn('no third connection',src('ue_batch_account_peer.rs'))

    def test_only_the_dedicated_authenticated_http_route_can_select_the_mixed_write_pipeline(self):
        for p in (ROOT/'backend/src/api').glob('app_voice*.rs'):
            if p.name.endswith('_http_tests.rs'):
                continue
            code=p.read_text(encoding='utf-8')
            for k in ('approve_mixed_group(', 'submit_mixed_group('):
                self.assertNotIn(k,code,p.name)
            self.assertEqual(code.count('/groups/create/mixed'),int(p.name=='app_voice.rs'),p.name)
            self.assertEqual(code.count('prepare_admin_mixed_group('),int(p.name=='app_voice_group_mixed.rs'),p.name)
        mixed=(ROOT/'backend/src/api/app_voice_group_mixed.rs').read_text(encoding='utf-8')
        self.assertIn('AdminSessionCheck::capture(&state.database,&parts.headers)',mixed)
        self.assertIn('async fn create(WebSession(admin):WebSession',mixed)
        self.assertIn('group_mixed::route()', (ROOT/'backend/src/api/app_voice.rs').read_text(encoding='utf-8'))

if __name__=='__main__':unittest.main()
