"""Source-only guards for the supported ephemeral realm owner, not universal SDK generation proof."""
from pathlib import Path
import unittest
R=Path(__file__).resolve().parents[2];P=R/'backend/src/connectivity/app_voice/providers/jegotrip'
def s(n):return(P/(n+'.rs')).read_text(encoding='utf-8')
class RealmContext(unittest.TestCase):
 def test_original_provision_plan_only_no_raw_setter(self):
  r=s('ue_realm');self.assertIn('plan:&ProvisionedCommonLogin',r);self.assertIn('plan.fields_for(owner,scope,router)',r);self.assertIn('_source:plan.original_source_scope()',r);self.assertIn('_router:router.original_identity()',r)
  for bad in ['pub fn ', 'Deserialize','Serialize','fn set_realm','AtomicU64','wrapping_add','from_utf8_lossy']:self.assertNotIn(bad,r)
 def test_candidate_prepaid_and_committed_by_original_login_admission(self):
  r=s('ue_realm');self.assertLess(r.index('scope.reserve_native_rpc(bytes)'),r.index('fields.domain_name.to_vec()'))
  p=s('rpc_alias_realm');self.assertLess(p.index('source.begin_realm_install()?'),p.index('self.prepare_login(inputs,routing)?'));self.assertLess(p.index('self.prepare_login(inputs,routing)?'),p.index('install.commit()'));self.assertLess(p.index('install.commit()'),p.index('Arc::downgrade(source)'))
 def test_single_slot_weak_owner_and_sticky_retirement_no_reinstall(self):
  r=s('ue_realm');self.assertIn('Installing(Weak<RealmContext>), Committed(Weak<RealmContext>), Retired',r);self.assertIn('!matches!(*s,Slot::Vacant)',r);self.assertIn('Slot::Retired',r);self.assertIn('impl Drop for RealmContext',r)
  self.assertIn('self.context.committed.store(true,Ordering::Release)',r);self.assertIn('Slot::Committed(Arc::downgrade(&self.context))',r)
 def test_retirement_drops_upgraded_holder_outside_slot_lock(self):
  r=s('ue_realm');body=r.split('pub(super) fn retire(&self)',1)[1].split('pub(super) fn current',1)[0];self.assertIn('let context={',body);self.assertIn('drop(context);',body)
  current=r.split('pub(super) fn current(&self,owner:',1)[1].split('/// Identity',1)[0];self.assertIn('r.upgrade()?};',current)
 def test_scope_closure_preserves_original_io_gate_and_then_retires_slot(self):
  r=s('rpc_pending');self.assertEqual(r.count('self.5.retire();'),2);self.assertIn('self.3.store(true, Ordering::Release); self.2.notify_waiters();',r);self.assertIn('self.0.store(false, Ordering::Release); self.2.notify_waiters();',r)
  self.assertIn('Arc::ptr_eq(&self.4,budget)',r);self.assertIn('Arc::ptr_eq(&self.0, &other.0)',r)
 def test_before_await_action_freezes_pointer_and_waits_retirement(self):
  r=s('ue_alias_action');self.assertIn('scope.realm_slot().current(owner,scope,&gate)',r);self.assertIn('Arc::ptr_eq(r,realm)&&r.current()',r);self.assertIn('r.invalidated().await',r)
  self.assertIn('!action.realm_is(&self.realm)',s('ue_alias_snapshot'));self.assertIn('self.realm.retire();',s('ue_alias_snapshot'))
 def test_no_new_public_realm_input_or_write_permission(self):
  for n in ['account_config','group_create','group_owner_only','runtime_relation_updates']:self.assertNotIn('RealmContext',s(n))
  for p in (R/'backend/src/api').glob('*.rs'):self.assertNotIn('RealmContext',p.read_text(encoding='utf-8'))
  self.assertIn('p.key == b"DomainName" && !self.domain_basis_is(p.value)',s('ue_alias_snapshot'))
 def test_native_tests_mounted_and_exact_semantic_io_gate(self):
  for parent,child in [('ue_alias_protocol_tests','ue_realm_context_tests'),('session_alias_account_tests','ue_realm_context_account_tests'),('arc_native_actor_tests','ue_realm_context_io_tests')]:self.assertIn(child+'.rs',s(parent))
  p=s('ue_realm_context_io_tests');self.assertIn('test_preempt_reply_gate(prefix.clone())',p);self.assertNotIn('prefix.arm()',p);self.assertIn('realm.retire();prefix.wake_original()',p);self.assertIn('assert_eq!(cleanup.reason,RuntimeError::Closed',p);self.assertIn('f.close(true).await',p)
if __name__=='__main__':unittest.main()
