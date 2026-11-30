"""Source-only guards for the internal mixed CREATE preparation, not a wire test."""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]
P = ROOT / 'backend/src/connectivity/app_voice/providers/jegotrip'

def source(name):
    return (P / name).read_text(encoding='utf-8')

class MixedGroupPreparation(unittest.TestCase):
    def test_same_original_capture_before_first_await(self):
        code = source('account_mixed_group.rs')
        prepare = code.split('fn prepare_mixed_group(', 1)[1].split('async fn finish_mixed_group(', 1)[0]
        self.assertNotIn('.await', prepare)
        self.assertIn('!prepare_consent||!read_consent', prepare)
        self.assertIn('alias.realm_is(&realm)', prepare)
        checks = ('reserve_account_alias(', 'capture_mixed_preparation(', 'reserve_multi_aid(', 'query.shares_alias_source(&alias)', 'RelationIntent::capture(', 'IntentAdmission::Fresh(intent)', 'p.require_current(self)?')
        self.assertEqual(sorted(prepare.index(s) for s in checks), [prepare.index(s) for s in checks])
        self.assertIn('alias.deadline().min(query.deadline())', prepare)

    def test_driver_uses_complete_reads_and_revalidates_the_durable_intent(self):
        code = source('account_mixed_group.rs')
        finish = code.split('async fn finish_mixed_group(', 1)[1]
        self.assertLess(finish.index('read_account_alias('), finish.index('aliases.count_for('))
        self.assertLess(finish.index('aliases.count_for('), finish.index('read_multi_aid('))
        self.assertLess(finish.index('read_multi_aid('), finish.index('evidence.require_current('))
        self.assertIn('self.intent.require_read_preparation(self.alias.owner()', code)
        self.assertIn('Arc::ptr_eq(r,&self.run)', code)
        self.assertIn('self.aliases.current()', code)
        self.assertIn('self.resolution.count_for(&p.query)', code)
        bind = source('ue_batch_query.rs').split('fn shares_alias_source(', 1)[1].split('fn claim(', 1)[0]
        for value in ('self.matches(alias.owner(),&alias.scope())', 'alias.realm_is(&self.realm)', 'Arc::ptr_eq(&self.gate,&alias.parent_gate())', 'batch.same(read)'):
            self.assertIn(value, bind)

    def test_preparation_only_rejects_the_old_write_paths(self):
        code = source('relation_intent.rs')
        check, bind = code.split('fn require_read_preparation(', 1)[1].split('fn bind(', 1)
        self.assertIn('==PREPARING', check)
        self.assertIn('self.fixed(&tx,0,None)?', check)
        self.assertIn('app_voice_relation_writes WHERE line_id=?1 AND state=0', check)
        self.assertNotIn('UPDATE ', check)
        self.assertLess(bind.index('if self.message.preparation_only()'), bind.index('RelationAction::original_captured'))
        self.assertIn('!self.preparation_only()&&self.budget.belongs_to(scope)', source('relation_journal.rs'))
        self.assertGreaterEqual(source('group_create.rs').count('if self.preparation_only{return Err(CodecError::InvalidField);}'), 2)

    def test_exact_frozen_data_is_charged_and_not_a_write(self):
        code = source('group_mixed_input.rs')
        self.assertLess(code.index('scope.reserve_native_rpc('), code.index('members.iter().collect()'))
        for value in ('field(m.first)?;field(m.second)?', 'compare_keys(a.label,b.label)', 'w.bytes(m.label)?', 'original-mixed-group-read-preparation-v1', 'preparation_only:true'):
            self.assertIn(value, code)
        for value in ('read_created_properties(', 'update_relations(', 'RelationWriteGrant', 'prepare_relation_update(', 'createOrganize.GroupServer.Group', 'tokio::spawn'):
            self.assertNotIn(value, source('account_mixed_group.rs'))

    def test_dropping_or_rejecting_evidence_retires_read_interests_and_original_intent(self):
        code = source('account_mixed_group.rs')
        self.assertIn('self.alias.cancel();self.query.cancel();self.intent.cancel()', code)
        self.assertIn('impl Drop for PreparedMixedGroup', code)
        self.assertIn('if result.is_err(){self.preparation.retire();}', code)
        self.assertIn('intent_gate.retired()', code)
        self.assertIn('tokio::time::timeout_at(self.deadline.into(),work)', code)
        self.assertNotIn('pub(crate) fn finish_mixed_group', code)

    def test_actual_common_fixture_is_mounted_with_no_other_business_calls(self):
        self.assertIn('#[path="mixed_group_account_tests.rs"]mod mixed_group;', source('ue_batch_account_tests.rs'))
        code = source('ue_batch_account_peer.rs')
        self.assertIn('the original alias and batch work remain separate', code)
        self.assertIn('no third connection', code)
        self.assertIn('assert_eq!(call.method,b"swapCalls.AccountEntry.Account")', code)
        self.assertIn('assert_eq!(step.mode.alias(),alias', code)

if __name__ == '__main__':
    unittest.main()
