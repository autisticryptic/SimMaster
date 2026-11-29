"""Source boundaries only; original CI executes the real loopback/SQLite cases."""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]
P = ROOT / 'backend/src/connectivity/app_voice/providers/jegotrip'


def source(stem):
    return (P / (stem + '.rs')).read_text(encoding='utf-8')


class SessionAliasRead(unittest.TestCase):
    def test_independent_local_installation_no_default_or_wire_fields(self):
        config = source('account_config')
        self.assertEqual(config.count('session_alias_read:p.session_alias_read'), 2)
        self.assertIn('#[serde(default)]\n    pub session_alias_read: Option<SessionAliasReadConfig>', config)
        self.assertIn('#[serde(skip_serializing_if = "Option::is_none")]\n    session_alias_read:', config)
        self.assertIn('pub struct SessionAliasReadConfig { pub current_session: bool }', config)
        self.assertIn('stored.config.profile.session_alias_read.is_some()', source('account_relation_updates'))
        self.assertNotIn('session_alias_read', source('account_store'))

    def test_only_real_managed_run_provides_nonowning_nonrebindable_origin(self):
        s = source('account_session_alias'); startup = source('account_runtime')
        self.assertIn('AliasAccount(std::sync::Weak<ManagedRun>)', s)
        self.assertIn('self.alias_account.set(binding.clone())', source('runtime_session_alias'))
        self.assertLess(startup.index('backend.reserve_alias_binding()?'), startup.index('account_runs::register_runtime_held('))
        self.assertLess(startup.index('binding.set(AliasAccount::original(&run))'), startup.index('result=controller.start(now)'))
        self.assertIn('alias_opt_in != backend.session_alias_installed()', startup)
        self.assertIn('!Arc::ptr_eq(&self.gate, &action.parent_gate())', source('ue_alias_snapshot'))

    def test_single_sql_snapshot_original_line_lease_config_and_live_gate(self):
        s = source('account_session_alias').split('fn require_current(', 1)[1].split('/// Move-only', 1)[0]
        self.assertNotIn('.await', s)
        for check in ('conn.unchecked_transaction()', 'account_runs::runtime_matches(&tx, token)',
                      'account_runs::require_live(&tx', 'config.require_current(&tx', 'tx.commit()',
                      'run.stopping.load', 'run.finalized.load', 'run.credential_expiry', 'Arc::ptr_eq(&run.im_gate, gate)'):
            self.assertIn(check, s)

    def test_one_deadline_consent_and_same_observation_only(self):
        s = source('account_session_alias'); capture = s.split('fn prepare_session_alias_read', 1)[1].split('fn check_alias_preparation', 1)[0]
        self.assertNotIn('.await', capture)
        self.assertLess(capture.index('if !read_consent'), capture.index('self.check_revision'))
        finish = s.split('async fn finish_session_alias_read', 1)[1]
        self.assertEqual(finish.count('self.check_alias_preparation(&p)?'), 3)
        self.assertLess(finish.index('drop(controller)'), finish.index('read_account_alias('))
        self.assertIn('observation.count_for(&p.action)', finish)
        self.assertIn('started.checked_add(self.profile.rpc_timeout.min(Duration::from_secs(30)))', source('runtime_session_alias'))
        self.assertIn('!Arc::ptr_eq(action, &self.action)', source('ue_alias_action'))

    def test_retained_poll_and_semantic_publication_recheck_without_io_lock(self):
        self.assertIn('if read.pending() && !read.account_current() { read.cancel(); }', source('batch_ue_alias'))
        finish = source('ue_alias_snapshot').split('fn finish(self, origin:', 1)[1].split('pub(in super::super) enum AliasOutcome', 1)[0]
        self.assertLess(finish.index('!origin.account_current()'), finish.index('let mut s = origin.state();'))
        actor = source('ue_alias_actor').split('async fn prepare_alias_read', 1)[1].split('Ok((packets,Box::new', 1)[0]
        self.assertLess(actor.index('self.backend.check_alias_action'), actor.index('self.backend.prepare_swap('))

    def test_no_http_write_preemption_or_fresh_connection_added(self):
        for stem in ('account_session_alias', 'runtime_session_alias'):
            s = source(stem)
            for word in ('TcpStream', 'tokio::spawn', 'preempt_ue_pair', 'RelationPermit', 'reported_ue_pair(', 'update_relations('):
                self.assertNotIn(word, s)
        for p in (ROOT / 'backend/src/api').glob('*.rs'):
            self.assertNotIn('prepare_session_alias_read', p.read_text(encoding='utf-8'))
        self.assertNotIn('session_alias', source('group_create'))

    def test_executed_under_both_original_account_filters(self):
        self.assertIn('#[path = "session_alias_account_tests.rs"]\nmod session_alias_read;', source('account_runtime_tests'))
        for wf in ('build-release', 'beta-validation'):
            self.assertIn('connectivity::app_voice::providers::jegotrip::account_runtime::tests',
                          (ROOT / '.github/workflows' / (wf + '.yml')).read_text(encoding='utf-8'))
        self.assertIn('no unsolicited or retried alias read', source('session_alias_account_peer'))
        self.assertIn('ClientReadTestPoint::Prefix(1)', source('session_alias_account_tests'))


if __name__ == '__main__':
    unittest.main()
