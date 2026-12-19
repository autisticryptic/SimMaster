use super::*;
use n::{account_config::ReconnectPolicy, account_runtime::line_settings::SettingsChange};
use crate::platform::config::TrunkProfileConfig;

#[tokio::test]
async fn line_changes_keep_offline_position_and_do_not_export_credentials_or_start_io() {
    let cert = Certificates::generate("IP:127.0.0.1");
    let db = TempDatabase::new();
    let manager = AccountManager::new(db.database.clone());
    let line = manager.create(account_config(&cert.root, 12001, true), 100).await.unwrap().account.line_id;
    let other = manager.create(account_config(&cert.root, 12002, true), 100).await.unwrap().account.line_id;
    db.database.with_conn(|c| c.execute("INSERT INTO app_voice_offline_cursors VALUES(?1,1,'test-key',28)",
        [&line]).map_err(|_| "cursor")).unwrap();
    let automate = || SettingsChange::Automation { offline_reception: true, cleanup_on_disconnect: true,
        reconnect: Some(ReconnectPolicy { max_attempts: 3, initial_delay_ms: 2000, max_delay_ms: 60000 }) };
    for (offline_reception, cleanup_on_disconnect) in [(true, false), (false, true)] {
        let change = SettingsChange::Automation { offline_reception, cleanup_on_disconnect, reconnect: None };
        assert_eq!(manager.change_line_settings(&line, 1, change, 101).await.err(), Some("app_account_configuration_invalid"));
    }
    let updated = manager.change_line_settings(&line, 1, automate(), 101).await.unwrap();
    let value = serde_json::to_value(updated).unwrap();
    assert_eq!(value["revision"], 2);
    assert_eq!(value["reconnect"]["max_attempts"], 3);
    assert_eq!(manager.change_line_settings(&line, 1, automate(), 102).await.err(), Some("app_account_revision_conflict"));
    let trunk = TrunkProfileConfig { asterisk_host: "pbx.invalid".into(), local_port: 5064,
        incoming_binding: "6108".into(), secret: "fixture-pbx-secret".into(), ..Default::default() };
    let value = manager.change_line_settings(&line, 2, SettingsChange::Trunk { trunk: trunk.clone(), media: None }, 102).await.unwrap();
    let data = serde_json::to_value(value).unwrap();
    assert_eq!(data["trunk"]["incoming_binding"], "6108");
    assert_eq!(data["trunk"]["secret"], "");
    assert_eq!(data["secret_set"], true);
    assert_eq!(data["media_configured"], false);
    for key in ["fixture-pbx-secret", "fixture-original", "root_der_base64", "credentials", "sip_password"] {
        assert!(!data.to_string().contains(key));
    }
    let mut changed = trunk.redacted();
    changed.asterisk_host = "changed.invalid".into();
    assert_eq!(manager.change_line_settings(&line, 3, SettingsChange::Trunk { trunk: changed, media: None }, 103).await.err(),
        Some("app_account_trunk_secret_required"));
    let mut enabled = trunk.redacted();
    enabled.enabled = true;
    assert_eq!(manager.change_line_settings(&line, 3, SettingsChange::Trunk { trunk: enabled.clone(), media: None }, 103).await.err(),
        Some("app_account_media_required"));
    let media = n::account_call_test_support::call_config(&cert.root, &cert.root).call_media.map(Box::new);
    let provisioned = manager.change_line_settings(&line, 3, SettingsChange::Trunk { trunk: enabled, media }, 103).await.unwrap();
    let data = serde_json::to_value(provisioned).unwrap();
    assert_eq!(data["media_configured"], true);
    assert_eq!(data["trunk"]["enabled"], true);
    assert_eq!(data["secret_set"], true);
    let saved = manager.change_line_settings(&line, 4, SettingsChange::CallNotifications { enabled: true }, 104).await.unwrap();
    assert_eq!(serde_json::to_value(saved).unwrap()["call_notifications"], true);
    let cursor: i64 = db.database.with_conn(|c| c.query_row("SELECT next_position FROM app_voice_offline_cursors WHERE line_id=?1 AND revision=5",
        [&line], |r| r.get(0)).map_err(|_| "cursor")).unwrap();
    assert_eq!(cursor, 28);
    assert_eq!(manager.get(&other, 104).await.unwrap().account.revision, 1);
    let state = manager.get(&line, 104).await.unwrap();
    assert_eq!(state.phase, "stopped");
    assert!(!state.incoming_call_ready && !state.incoming_message_ready && !state.io_cleanup_required);
    assert!(!db.database.with_conn(|c| n::account_runs::ownership_pending(c, &line)).unwrap());
}
