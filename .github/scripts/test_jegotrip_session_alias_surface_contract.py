"""Only SOURCE guards; the original push workflows exercise the actual router and browser."""
from pathlib import Path
import unittest
ROOT = Path(__file__).resolve().parents[2]
P = ROOT / 'backend/src/connectivity/app_voice/providers/jegotrip'
A = ROOT / 'backend/src/api'
F = ROOT / 'frontend'


def s(p): return p.read_text(encoding='utf-8')


class SessionAliasSurface(unittest.TestCase):
    def test_only_bounded_post_under_existing_protected_router(self):
        a = s(A/'app_voice_session_alias.rs'); self.assertIn('post(read_count).layer(DefaultBodyLimit::max(256))', a)
        self.assertIn('uri.query().is_some()',a); self.assertIn('de.deserialize_map(Object)',a);self.assertIn('#[serde(deny_unknown_fields)]', a)
        self.assertIn('struct ReadFields { expected_revision: u64, read_consent: bool }', a)
        self.assertIn('struct Observation { reported_rows: usize }', a);self.assertIn('session-aliases/read", session_alias::route()', s(A/'app_voice.rs'))
        m=s(ROOT/'backend/src/main.rs');self.assertLess(m.index('.merge(api::app_voice::routes())'),m.index('api::auth::auth_middleware'))

    def test_real_web_proof_and_native_authority_remain_separate(self):
        a=s(A/'app_voice_session_alias.rs');self.assertIn('FromRequestParts<AppState> for WebSession',a);self.assertIn('AdminSessionCheck::capture(&state.database, &parts.headers)',a)
        self.assertIn('|| web.current()',a);self.assertNotIn('cookie_token',a)
        auth=s(A/'auth.rs').split('struct AdminSessionCheck',1)[1].split('fn is_authenticated',1)[0]
        self.assertIn('hash_session_token(&token)',auth);self.assertIn('auth_session_valid(&self.0)',auth);self.assertNotIn('password_protection_enabled',auth)
        for path in [P/'ue_alias_actor.rs',P/'ue_alias_action.rs',P/'ue_alias_snapshot.rs']:
            self.assertNotIn('AdminSessionCheck',s(path))

    def test_synchronous_account_prepare_and_web_revalidation_around_io(self):
        code=s(P/'account_session_alias.rs');init=code.split('fn session_alias_count',1)[1].split('/// Number of reported',1)[0]
        self.assertNotIn('.await',init);self.assertLess(init.index('!authorized()'),init.index('self.prepare_session_alias_read'))
        finish=code.split('async fn finish_session_alias_checked',1)[1];self.assertLess(finish.index('drop(controller)'),finish.index('!authorized()'));self.assertLess(finish.index('!authorized()'),finish.index('p.run.backend.read_account_alias'))
        self.assertLess(finish.index('p.run.backend.read_account_alias'),finish.rindex('!authorized()'));self.assertLess(finish.rindex('!authorized()'),finish.index('observation.count_for'))

    def test_ui_no_mount_reads_no_history_or_persistent_write_marker_access(self):
        p=s(F/'src/pages/sim/AppSessionAliasPane.tsx');self.assertIn('if (!installed) return null',p);self.assertEqual(p.count('api.'),1)
        for forbidden in ('localStorage','sessionStorage','navigator.locks','relationWriteStorage','console.', 'setInterval', 'reported_ue_pair'):
            self.assertNotIn(forbidden,p)
        self.assertIn('pending.current !== original',p);self.assertIn('original.controller.abort()',p);self.assertIn('setConsent(false)',p)
        hit=s(F/'src/api/current.ts').split('async readAppSessionAliasCount',1)[1].split('async checkAppBuddyRelation',1)[0];self.assertIn("cache: 'no-store', redirect: 'error', skipAuthRedirect: true, signal",hit)

    def test_installation_is_only_a_hint_and_new_cases_in_original_runners(self):
        self.assertIn('installed={account.session_alias_read_installed === true}',s(F/'src/pages/sim/AppAccountsPanel.tsx'))
        self.assertIn('snapshot.session_alias_read_installed = Some(true)',s(P/'account_runtime.rs'));self.assertIn('app_voice_session_alias_http_tests.rs',s(A/'app_voice_http_tests.rs'));self.assertIn('tests/sessionAliasRead.test.ts',s(F/'package.json'));self.assertIn('jegotrip-session-alias.spec.ts',s(F/'playwright.jegotrip.config.ts'))
        self.assertIn('#[cfg(test)]\npub(crate) mod session_alias_account_peer;',s(P/'mod.rs'));self.assertIn('no unsolicited or retried alias read',s(P/'session_alias_account_peer.rs'))

if __name__=='__main__':unittest.main()
