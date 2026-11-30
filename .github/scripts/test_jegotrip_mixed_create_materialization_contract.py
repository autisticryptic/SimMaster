"""SOURCE-only boundaries for one materialized mixed-group draft, not an actor test."""
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]
P = ROOT / 'backend/src/connectivity/app_voice/providers/jegotrip'

def source(name):
    return (P / name).read_text(encoding='utf-8')

class MixedMaterialization(unittest.TestCase):
    def test_consumes_exact_preparation_and_checks_both_sides_of_actor_wait(self):
        body=source('account_mixed_group.rs').split('async fn materialize_mixed_group(',1)[1]
        items=('evidence.require_current(self)?','capture_mixed_owner(', 'commands.original_relation_identity', 'evidence.require_current(self)?;', 'mixed_read_draft()', 'member_rows(&p.query)', 'materialize_read_draft(', 'result.require_current(self)?')
        cursor=0
        for item in items:
            cursor=body.index(item,cursor)+len(item)
        self.assertIn('evidence:MixedGroupEvidence',body)
        self.assertIn('p.while_live(',body)
        self.assertNotIn('prepare_mixed_group(',body)

    def test_code_uses_current_actor_uid_and_exact_original_login_uri(self):
        src=source('relation_identity.rs')
        self.assertIn('self.login_uri.as_ref().map',src)
        self.assertIn('uid:Zeroizing::new(auth.user_id.clone())',src)
        owner=source('group_owner_only.rs').split('fn first_for_mixed(',1)[1].split('fn size(',1)[0]
        self.assertIn('identity.matches(owner,scope)',owner)
        self.assertIn('identity.matches_group_login_uri(&self.uri_digest)',owner)
        impl=source('runtime_relation_updates.rs').split('fn capture_mixed_owner(',1)[1].split('async fn read_created_properties(',1)[0]
        for item in ('attempt.scope.matches(&scope)','attempt.user_entry_uid_local','attempt.session_uri','alias.realm_is(r)','parsed.authority().is_some_and(|r|realm.same_value(r))'):
            self.assertIn(item,impl)
        self.assertNotIn('.await',impl)

    def test_presence_uses_live_complete_pair_not_bit_or_same_spelled_realm(self):
        alias=source('ue_alias_action.rs').split('fn contains_any_for(',1)[1].split('fn current(',1)[0]
        self.assertIn('Arc::ptr_eq(action,&self.action)',alias)
        self.assertIn('action.realm_is(realm)',alias)
        obs=source('ue_alias_snapshot.rs').split('fn observed_any_pair(',1)[1].split('fn observed_count(',1)[0]
        self.assertIn('rows.contains(aid.kind().bytes(),aid.value())',obs)
        self.assertNotIn('preemptible',obs)
        shape=source('group_mixed_materialize.rs')
        self.assertIn('row.label==uid',shape)
        self.assertIn('inserted_owner=!raw_uid_present&&!alias_present',shape)

    def test_remap_preserves_spelling_and_existing_destination_record(self):
        shape=source('group_mixed_materialize.rs')
        rename=shape.split('fn rename_one',1)[1].split('impl CreateInput',1)[0]
        self.assertLess(rename.index('if source==destination'),rename.index('row.label==destination'))
        self.assertLess(rename.index('if !rows.iter().any(|row|row.label==destination)'),rename.index('rows.push(copy)'))
        self.assertLess(rename.index('rows.push(copy)'),rename.index('rows.remove(index)'))
        self.assertIn('properties:std::mem::take(&mut record.properties)',rename)
        self.assertIn('RecipientUri::parse(label)?.kind()==AidKind::Uid',shape)
        self.assertIn('row.label==label',shape)
        self.assertIn('w.bytes(row.label)?',shape)

    def test_only_same_complete_batch_and_private_unbound_body(self):
        b=source('ue_batch_read.rs').split('fn member_rows',1)[1]
        self.assertIn('count:self.count_for(query)?',b)
        self.assertIn('self.query.shares_alias_source(alias)',b)
        self.assertIn('self.observation.read.current()',b)
        self.assertIn('self.observation.map.uid_for(self.query.data(),pair)',b)
        s=source('group_mixed_materialize.rs')
        self.assertIn('remote_count!=batch.len()',s)
        self.assertIn('Arc::ptr_eq(&self.draft,draft)',s)
        self.assertIn('self.creation.as_ref().filter(|c|c.preparation_only())',source('relation_journal.rs'))

    def test_precharge_scratch_and_final_material_before_copying(self):
        s=source('group_mixed_materialize.rs').split('fn materialize_read_draft',1)[1]
        self.assertLess(s.index('measure_rows(&self.members)'),s.index('scope.reserve_native_rpc(scratch)'))
        self.assertLess(s.index('scope.reserve_native_rpc(scratch)'),s.index('read_rows(&self.members,2)'))
        self.assertLess(s.index('rename_one('),s.index('rows.len()>MAX_MAP_ENTRIES'))
        self.assertLess(s.index('scope.reserve_native_rpc(size*2'),s.index('Writer::measured(size)'))
        self.assertIn('size.checked_add(self.properties.len()+3)',s)

    def test_no_legacy_write_construction_or_receipt_and_failure_never_rebrands(self):
        impl=source('account_mixed_group.rs')
        for marker in ('RelationWriteGrant','RelationPermit::','createOrganize.GroupServer.Group','read_created_properties(', 'update_relations(', 'prepare_relation_update('):
            self.assertNotIn(marker,impl)
        self.assertIn('if checked.is_err(){self.evidence.preparation.retire();}',impl)
        self.assertIn('self.evidence.require_current(manager)?',impl)
        self.assertIn('if self.message.preparation_only(){return Err(SCOPE);}',source('relation_intent.rs'))
        self.assertNotIn('fn arguments(',source('group_mixed_materialize.rs'))

    def test_new_cases_mounted_in_original_account_fixture(self):
        self.assertIn('#[path="mixed_group_materialize_tests.rs"]mod materialization;',source('mixed_group_account_tests.rs'))
        self.assertIn('no third connection',source('ue_batch_account_peer.rs'))
        self.assertIn('assert_eq!(call.method,b"swapCalls.AccountEntry.Account")',source('ue_batch_account_peer.rs'))

if __name__=='__main__':unittest.main()
