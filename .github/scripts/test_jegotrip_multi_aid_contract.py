"""SOURCE guards for the single-set private multi-AID READ. Runtime acceptance is own original Actions."""
from pathlib import Path
import unittest
R=Path(__file__).resolve().parents[2];P=R/'backend/src/connectivity/app_voice/providers/jegotrip'
def s(n):return(P/(n+'.rs')).read_text(encoding='utf-8')
class MultiAid(unittest.TestCase):
 def test_before_await_freezes_actual_realm_and_same_provision_target(self):
  q=s('ue_batch_query');self.assertIn('scope.realm_slot().current(owner,scope,&gate)',q);self.assertIn('realm.permits_target(owner,scope,&gate,router,&target)',q);self.assertIn('book.matches_client_target(owner,scope,&target)',q)
  r=s('ue_realm');self.assertIn('target.original_source_is(&self._source)',r);self.assertIn('target.original_bootstrap_id()==self._bootstrap_id',r)
 def test_account_permission_and_configuration_are_rechecked_in_one_original_source(self):
  q=s('ue_batch_query');self.assertGreaterEqual(q.count('require_current('),4);self.assertIn('a.require_current(&self.owner,&self.scope,&self.gate)',q);self.assertIn('realm.same_value(v)',q)
  p=s('account_multi_aid');self.assertIn('let started=Instant::now()',p);self.assertLess(p.index('reserve_multi_aid(started'),p.index('async fn finish_multi_aid'));self.assertIn('ctrl.phase()!=Phase::Hosted',p);self.assertIn('Arc::ptr_eq(r,&p.run)',p)
 def test_separate_read_has_no_http_or_create_or_write_permission(self):
  for name in ['group_create','account_group_create','relation_intent','runtime_relation_updates']:self.assertNotIn('BatchQuery',s(name));self.assertNotIn('multi_aid(',s(name))
  for f in (R/'backend/src/api').glob('*.rs'):self.assertNotIn('prepare_multi_aid(',f.read_text(encoding='utf-8'))
  for name in ['ue_batch_query','ue_batch_read','account_multi_aid']:self.assertNotIn('Serialize',s(name));self.assertNotIn('Deserialize',s(name))
 def test_one_set_uses_existing_complete_data_decoder_not_singletons(self):
  self.assertIn('BatchAidData::capture(scope,&aids)',s('ue_batch_query'));self.assertIn('self.query.data().complete(code,bytes)',s('ue_batch_read'));self.assertIn('AID_TO_UID_METHOD.as_bytes()',s('ue_batch_read'))
  for name in ['ue_batch_actor','runtime_multi_aid']:self.assertNotIn('resolve_user_entry(',s(name));self.assertNotIn('TcpStream',s(name));self.assertNotIn('tokio::spawn',s(name))
 def test_original_positive_sequence_only_after_scheduler_admission(self):
  p=s('rpc_pending').split('fn queue_multi_aid',1)[1].split('fn prepare_client_user_entry',1)[0];self.assertLess(p.index('scheduler.queue_multi_aid('),p.index('self.next_id=sequence.checked_add(1)'));self.assertIn('self.retained_read_count()',p)
  self.assertIn('admitted.compare_exchange(false,true',s('ue_batch_query'));self.assertIn('claimed.compare_exchange(false,true',s('ue_batch_query'))
 def test_shared_budget_precedes_auth_and_input_copies(self):
  p=s('ue_batch_query');self.assertLess(p.index('scope.reserve_native_rpc(size)'),p.index('inputs.iter().map(|v|Zeroizing'))
  p=s('rpc_client_user_entry_session').split('fn capture_multi_aid_auth',1)[1].split('fn capture_client_user_entry_auth',1)[0];self.assertLess(p.index('reserve_native_rpc(bytes)'),p.index('self.user_entry_auth()'))
 def test_full_receive_group_finishes_before_private_map_delivery(self):
  p=s('offline_ue_alias');self.assertLess(p.index('let events = receive'),p.index('scheduler.finish_multi_group(valid)'))
  p=s('ue_batch_read');self.assertIn('staged:Option<Result<CompleteAidMap,E>>',p);self.assertIn('state.result=Some(current.and(staged))',p)
  t=s('transport_actor');self.assertLess(t.index('self.deliver_relation_replies(outcome)?'),t.index('self.finish_multi(outcome)'))
 def test_actual_packet_holder_and_old_mixed_write_rules_remain(self):
  self.assertIn('_multi:Option<Arc<super::ue_batch_read::BatchRead>>',s('client_packet_retention'));self.assertIn('batch.multi_holder()',s('arc_protocol'))
  p=s('transport_actor');self.assertIn('if read_owned_frame{None}',p);self.assertIn('Operation::MultiAid(_)',p);self.assertIn('self.backend.im_write_guard()',p);self.assertIn('self.backend.invite_write_guard()',p)
 def test_clipped_read_timeout_does_not_reopen_pure_read_connection_deadline(self):
  p=s('ue_batch_actor');self.assertIn('end.min(work.deadline())',p);self.assertIn('timeout_at(query.deadline().into(),op)',p);self.assertIn('read().expired()',p);self.assertIn('query.retired()',p)
  self.assertIn('if !packets.multi_only(){self.pending.insert(packets.call_id,rpc_deadline);}',s('transport_actor'));self.assertIn('!self.multi_sequences_pending(sequences)',s('client_user_entry_actor'))
 def test_original_target_book_and_result_identity_no_rebinding(self):
  self.assertIn('Arc::ptr_eq(t,target)',s('user_entry_ownership'));self.assertIn('!Arc::ptr_eq(query,self.read.query())',s('ue_batch_read'));self.assertIn('self.read.require_current()?',s('ue_batch_read'))
  self.assertIn('no third connection',s('ue_batch_account_peer'));self.assertIn('one complete set, never singleton loop',s('ue_batch_account_peer'));self.assertIn('ClientReadTestPoint::Prefix(1)',s('ue_batch_account_tests'))
if __name__=='__main__':unittest.main()
