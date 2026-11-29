"""SOURCE guards, not runtime proof. Original Actions execute the native tests."""
from pathlib import Path
import unittest
R=Path(__file__).resolve().parents[2];P=R/'backend/src/connectivity/app_voice/providers/jegotrip'
def s(n):return(P/(n+'.rs')).read_text(encoding='utf-8')
class RealmBasis(unittest.TestCase):
 def test_only_original_prelogin_source_and_weak_arc_link(self):
  p=s('rpc_alias_realm');self.assertIn('!self.can_arm_native_receivers()',p);self.assertIn('!source.account_current()',p);self.assertIn('!source.domain_basis_is(inputs.domain_name)',p)
  self.assertLess(p.index('self.prepare_login('),p.index('Arc::downgrade(source)'));self.assertIn('Weak<super::batch_scheduler::AliasOrigin>',s('arc_session'))
 def test_actual_login_and_validated_scheduler_before_row_staging(self):
  a=s('arc_session');self.assertLess(a.index('self.pending.remove(&reply.call_id)'),a.index('self.observe_alias_properties(&result.properties)'))
  b=s('batch_scheduler');x=b.index('batch.observe_alias_basis()');self.assertLess(b.index('!batch.matches_scheduler'),x);self.assertLess(b.index('words.ack_next_batch > self.next_batch'),x);self.assertLess(x,b.index('read.stage(result.result_code'))
  self.assertIn('source.observe_domain_basis(&self.reply.properties)',a)
 def test_exact_byte_negative_only_not_realm_or_new_identity(self):
  p=s('ue_alias_snapshot');self.assertIn('self.domain_basis.as_slice() == bytes',p);self.assertIn('p.key == b"DomainName" && !self.domain_basis_is(p.value)',p)
  body=p.split('fn observe_domain_basis',1)[1].split('pub(in super::super) fn owner',1)[0];self.assertIn('self.retire()',body)
  for bad in ['State::default','from_bound_plan','AliasRead::start','snapshot =','RelationPermit','Arc.Realm"']:self.assertNotIn(bad,body)
 def test_sticky_retirement_and_prepaid_zeroizing_basis(self):
  p=s('ue_alias_snapshot');self.assertIn('domain_basis: zeroize::Zeroizing<Vec<u8>>',p);self.assertLess(p.index('fields.domain_name.len() + 128'),p.index('fields.domain_name.to_vec()'));self.assertIn('State { retired: true, ..State::default() }',p)
  self.assertIn('!self.matches(&self.owner, &self.scope)',p.split('fn require_action',1)[1].split('fn domain_basis_is',1)[0]);self.assertEqual(s('arc_session').count('self.retire_alias_source();'),2)
 def test_no_public_setter_or_write_or_config_addition(self):
  for f in (R/'backend/src/api').glob('*.rs'):self.assertNotIn('observe_domain_basis',f.read_text(encoding='utf-8'))
  for n in ['group_create','group_owner_only','runtime_relation_updates','account_config']:self.assertNotIn('domain_basis',s(n))
  self.assertNotIn('Serialize',s('rpc_alias_realm'));self.assertIn('!origin.matches',s('ue_preempt'))
 def test_original_native_namespaces_and_actual_io_not_a_definition_count(self):
  self.assertIn('ue_realm_basis_protocol_tests.rs',s('ue_alias_protocol_tests'));self.assertIn('ue_realm_basis_account_tests.rs',s('session_alias_account_tests'))
  p=s('ue_realm_basis_account_tests');self.assertIn('ClientReadTestPoint::Prefix(1)',p);self.assertIn('hold.accepted.load(Ordering::SeqCst),1',p);self.assertIn('f.stop(1).await',p);self.assertIn('controller.lock().await',p)
  for n in ['ue_realm_basis_account_tests','ue_realm_basis_protocol_tests']:self.assertNotIn('#[ignore',s(n))
if __name__=='__main__':unittest.main()
