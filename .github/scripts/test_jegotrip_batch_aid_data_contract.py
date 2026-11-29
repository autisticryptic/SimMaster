"""Private complete-batch DATA source guards. Runtime proof remains own original Actions."""
from pathlib import Path
import unittest
R=Path(__file__).resolve().parents[2];P=R/'backend/src/connectivity/app_voice/providers/jegotrip'
def src(n):return(P/(n+'.rs')).read_text(encoding='utf-8')
class BatchAidDataContracts(unittest.TestCase):
 def test_data_only_has_no_actor_network_or_write_permission(self):
  s=src('user_entry_batch_data')
  for bad in ['pub fn ','Deserialize','Serialize','TcpStream','tokio::spawn','RelationPermit','UserEntryAuth','AccountManager','createOrganize','async fn']:self.assertNotIn(bad,s)
  for n in ['account_group_create','runtime_relation_updates','group_create','user_entry_actor','runtime_user_entry']:self.assertNotIn('BatchAidData',src(n))
 def test_original_pair_order_and_one_measured_versioned_set(self):
  s=src('user_entry_batch_data');self.assertIn('compare(&a.borrowed(),&b.borrowed())',s);self.assertIn('Writer::versioned_measured(wire)',s);self.assertIn('writer.u32(owned.len() as u32)',s)
  self.assertIn('aid.kind() == AidKind::Uid',s);self.assertIn('aids[..i].iter().any',s);self.assertIn('wire > MAX_FIELD_BYTES',s)
 def test_capture_precharges_all_owned_values_before_allocation(self):
  s=src('user_entry_batch_data').split('fn capture',1)[1].split('fn live',1)[0];self.assertLess(s.index('scope.reserve_native_rpc(peak)'),s.index('Vec::with_capacity(aids.len())'));self.assertLess(s.index('scope.reserve_native_rpc(peak)'),s.index('aid.value().to_vec()'));self.assertIn('size_of::<OwnedAid>()',s)
 def test_result_precharges_unchanged_decoder_models_and_owned_uids(self):
  s=src('user_entry_batch_data').split('fn complete',1)[1];self.assertLess(s.index('self.scope.reserve_native_rpc(peak)'),s.index('decode_aid_to_uid(code, bytes)'));self.assertLess(s.index('self.scope.reserve_native_rpc(peak)'),s.index('vec![None;'));self.assertIn('size_of::<AidUidEntry',s);self.assertIn('MAX_MAP_ENTRIES*size_of::<RpcProperty',s)
 def test_complete_mapping_rejects_foreign_ambiguous_and_missing_pairs(self):
  s=src('user_entry_batch_data');self.assertIn('self.index(entry.aid).map_err(|_|BatchDataError::Unrequested)',s);self.assertIn('matched[index].replace(entry.uid).is_some()',s);self.assertIn('matched.iter().any(Option::is_none)',s)
  self.assertLess(s.index('matched.iter().any(Option::is_none)'),s.index('uid.ok_or(BatchDataError::Incomplete)?.to_vec()'));self.assertIn('if !data.accepted',s)
 def test_identity_and_liveness_are_not_equal_bytes_or_relabelled_scopes(self):
  s=src('user_entry_batch_data');self.assertIn('Arc::ptr_eq(batch,&self.batch) && batch.live()',s);self.assertIn('self.scope.is_open() && !self.scope.session_revoked()',s);self.assertIn('batch: self.clone()',s);self.assertIn('_charge: charge',s);self.assertIn('Zeroizing<Vec<u8>>',s)
 def test_canonical_new_bool_boundary_does_not_change_legacy_reader(self):
  self.assertIn('bytes.get(1).is_some_and(|v| *v > 1)',src('user_entry_batch_data'));self.assertIn('Ok(self.take(1)?[0] != 0)',src('rpc_stream'))
 def test_new_leaf_is_under_existing_nonempty_native_filter(self):
  self.assertIn('#[path="user_entry_batch_data.rs"]\npub(super) mod batch;',src('user_entry_data'));self.assertIn('#[path="user_entry_batch_data_tests.rs"]\nmod batch_data;',src('user_entry_data_tests'))
  for wf in ['build-release','beta-validation']:self.assertIn('connectivity::app_voice::providers::jegotrip::deployment::tests',(R/'.github/workflows'/(wf+'.yml')).read_text(encoding='utf-8'))
  s=src('user_entry_batch_data_tests');self.assertNotIn('#[ignore',s);self.assertIn('128_pairs_complete_once',s);self.assertIn('separate_singleton_replies_never_accumulate',s);self.assertIn('last_result_owns_original_charge',s)
if __name__=='__main__':unittest.main()
