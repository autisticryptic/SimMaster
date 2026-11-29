"""Source-only guards for authenticated, negative-only current alias invalidation."""
from pathlib import Path
import unittest
R=Path(__file__).resolve().parents[2];P=R/'backend/src/connectivity/app_voice/providers/jegotrip'
def s(name):return(P/(name+'.rs')).read_text(encoding='utf-8')
class Preempt(unittest.TestCase):
 def test_separate_default_off_optin_requires_original_read_and_native_receiver(self):
  c=s('account_config');self.assertIn('pub struct SessionAliasPreemptConfig { pub current_session: bool }',c);self.assertEqual(c.count('session_alias_preempt:p.session_alias_preempt'),2)
  self.assertIn('#[serde(default)]\n    pub session_alias_preempt',c);self.assertIn('session_alias_preempt:false',s('runtime_backend'))
  p=s('runtime_session_alias').split('fn with_session_alias_preempt',1)[1].split('fn with_session_alias_read',1)[0]
  for x in ['!config.current_session','!self.session_alias_read','self.native_receivers.is_none()']:self.assertIn(x,p)
 def test_bound_login_is_the_only_activation_and_matched_auth_is_required(self):
  p=s('arc_ue_preempt');self.assertIn('!self.rpc.can_arm_native_receivers()',p);self.assertIn('self.native_receivers.is_none()',p)
  self.assertLess(p.index('let packet=self.prepare_alias_bound_login('),p.index('self.preempt.pending=Some'))
  self.assertIn('self.rpc.relation_identity()?',p);self.assertIn('self.activate_preempt()?;',s('arc_protocol'))
  self.assertIn('binding.preempt_source()',s('offline_ue_alias'));self.assertIn('self.preempt.clear();',s('arc_protocol'))
 def test_metadata_kind_pair_and_full_body_are_independent(self):
  p=s('ue_preempt');self.assertIn('self.native.policy().validate(ReceiverObject::Message,metadata,transport)?',p);self.assertIn('self.identity.token_for',p)
  self.assertIn('if reader.bytes()?!=KIND { return Ok(None); }',p);self.assertIn('find(b"RelationType").zip(find(b"RelationId"))',p)
  self.assertLess(p.index('decode_online_message(args)?'),p.index('self.origin.preempt(kind,id)'))
  for bad in ['value.body.to_vec','Serialize','RelationPermit','reported_pair','tokio::spawn','TcpStream']:self.assertNotIn(bad,p)
 def test_preempt_response_packet_keeps_old_guard_and_original_resources(self):
  p=s('group_event_packets');self.assertIn('preempt:Some(preempt),original',p);self.assertIn('self.original.as_ref().is_none_or(|p|p.current(now))',p)
  q=s('ue_preempt');self.assertLess(q.index('scope.reserve_native_rpc(std::mem::size_of::<Self>()+count'),q.index('Vec::with_capacity(count)'))
  self.assertIn('Instant::now()<self.deadline',q);self.assertIn('packet.retain_group_event_packet(guard.clone())',s('arc_ue_preempt'))
 def test_original_dedup_and_exact_batch_ack_retirement_remain_in_use(self):
  p=s('arc_protocol').split('fn incoming_request',1)[1];self.assertLess(p.index('self.direct_seen.refresh_duplicate'),p.index('self.direct_preempt('))
  b=s('offline_backend');self.assertIn('group_events.preempt_completed.remove(&(retirement.peer_incarnation(),*sequence))',b)
  self.assertIn('scheduler.complete_server_request(incoming.ticket(),0,result.expose_to_transport())',b)
  self.assertIn('if self.account.is_some() ||',s('ue_alias_snapshot'))
 def test_read_write_http_and_existing_io_gates_are_not_replaced(self):
  self.assertIn('s.waiting = Weak::new();\n        s.observed = Weak::new();',s('ue_alias_snapshot'))
  self.assertIn('if events.is_ok() && self.phase() == ArcPhase::Authenticated',s('offline_ue_alias'))
  for f in (R/'backend/src/api').glob('*.rs'):self.assertNotIn('preempt_ue_pair(',f.read_text(encoding='utf-8'))
  for name in ['ue_preempt_protocol_tests','ue_preempt_account_tests','ue_preempt_io_tests']:self.assertNotIn('#[ignore',s(name))
  self.assertIn('ue_preempt_io_tests.rs',s('arc_native_actor_tests'));self.assertIn('ue_preempt_protocol_tests.rs',s('ue_alias_protocol_tests'));self.assertIn('ue_preempt_account_tests.rs',s('session_alias_account_tests'))
 def test_physical_prefix_is_armed_only_after_semantic_reply_not_prior_channel_ack(self):
  proto=s('arc_ue_preempt').split('fn direct_preempt',1)[1];self.assertLess(proto.index('encode_call_packets(CallKind::Reply'),proto.index('gate.arm()'))
  test=s('ue_preempt_io_tests');self.assertIn('test_preempt_reply_gate(prefix.clone())',test);self.assertNotIn('prefix.arm()',test);self.assertIn('gate.retire();prefix.wake_original()',test);self.assertIn('assert_eq!(cleanup.reason,RuntimeError::Closed',test)
  gate=s('user_entry_io_test_gate').split('fn wake_original',1)[1].split('fn scope',1)[0];self.assertIn('w.wake()',gate);self.assertNotIn('poll_write',gate)
if __name__=='__main__':unittest.main()
