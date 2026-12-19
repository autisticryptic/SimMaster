//! API 处理器模块 (ModemManager 版)
//!
//! 包含所有 HTTP API 的处理函数
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse},
    Json,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::fs;
use std::process::{Command, Output};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{error, info, warn};
use zbus::Connection;

// Central IMS error-code table. Handlers must reference these constants rather
// than re-spelling the code strings; `test_ims_error_code_table.py` enforces it.
use crate::connectivity::modems::ims::cellular_ims::errors::code;

use crate::{
    api::models::*,
    connectivity::modems::ims::vowifi::diagnostics::{
        self as vowifi_diagnostics, VowifiDiagnosticsResponse, VowifiProfilesResponse,
        VowifiStatusResponse,
    },
    connectivity::modems::ims::vowifi::restore::RestorePhase,
    connectivity::modems::ims::vowifi::{
        live::{
            clear_live_runtime_for_line, live_ims_refresh_failure_count_for_line,
            live_ims_refresh_rebuild_pending_for_line, live_xcap_access_for_line,
            mark_live_ims_refresh_rebuild_pending, record_live_ims_refresh_failure,
            send_live_sms_over_ims_for_line, verify_live_sim_auth_access_for_line,
            LiveImsRefreshFailureDecision, LiveSelectedProfile, LIVE_IMS_REFRESH_REBUILD_FAILURES,
        },
        sms::{MoSmsSipOutcome, MtSmsDeliver},
    },
    hardware::cellular::bindings::ModemBinding,
    hardware::cellular::control::{
        answer_call_on_modem_checked, get_band_lock_status_for_modem,
        get_baseband_restart_progress_for_line, get_call_by_path_for_modem,
        get_call_settings_for_modem, get_cell_location_for_modem, get_cells_data_for_modem,
        get_device_info_for_modem, get_is_roaming_for_modem, get_network_info_for_modem,
        get_operators_list_for_modem, get_radio_mode_for_modem, get_signal_strength_for_modem,
        get_sim_info_for_modem_with_cache, hangup_all_calls_for_modem, hangup_call_on_modem,
        list_current_calls_for_modem, make_call_on_modem_checked,
        power_cycle_sim_for_profile_switch_via_modem, recover_absent_baseband_via_qmi,
        register_operator_for_modem, request_operator_registration_for_modem,
        restart_baseband_via_modem, scan_operators_for_modem, send_call_dtmf_on_modem,
        send_sms_via_modem, set_band_lock_for_modem, set_call_waiting_for_modem,
        set_radio_mode_for_modem, sim_identity_for_modem, start_cell_monitoring_for_modem,
        stop_cell_monitoring_for_modem,
    },
    hardware::cellular::{control as modem, ussd},
    hardware::sim::esim::EsimApiError,
    platform::config::{
        AccessPathKind, AutoRestoreConfig, DiagnosticLogConfig, EsimReaderConfig,
        GithubDownloadProxyConfig, ImsProfileCandidate, ImsProfileSelectionConfig,
        ImsProfileSource, ImsVideoConfig, LineDataProxyConfig, LineProfileConfig, LineVowifiConfig,
        SmsPathPolicy, StandaloneSimSlotConfig, TrunkProfileConfig, VoicePathPolicy,
    },
    platform::db::{
        NewVowifiSmsDelivery, NewVowifiSmsPart, SmsMessage, VowifiEsimRestoreEntry,
        VowifiRuntimeEventsResponse, VowifiSmsDeliveriesResponse, VowifiSoakRunsResponse,
    },
    platform::utils::{
        connection_addresses_from_interfaces, format_uptime, get_active_interfaces, read_cpu_info,
        read_cpu_load_sync, read_disk_info, read_interface_stats, read_memory_info,
        read_network_interfaces, read_system_info, read_uptime, sample_cpu_usage,
    },
    services::orchestrator::radio_intent::{
        airplane_intent_view, data_start_admission, native_call_radio_admission,
        runtime_restore_plan, DataStartPurpose, RuntimeRestorePlan,
    },
    services::system::diagnostic_log,
    services::system::system_event::{
        codes as system_event_codes, mask_identifier, severity as system_event_severity,
        status as system_event_status,
    },
    services::trunk::bridge::{DtmfSignal, DtmfSource, OperatorCommand},
    services::ue_worker::{worker_for_line, UeWorkerBinding},
    state::AppState,
};

const ESIM_SIM_IDENTITY_TIMEOUT_SECS: u64 = 3;
const ESIM_SIM_ENRICH_TIMEOUT_SECS: u64 = 12;
const VOWIFI_SIM_IDENTITY_TIMEOUT_SECS: u64 = 5;
const VOWIFI_STATUS_STAGE_TIMEOUT_SECS: u64 = 12;
const VOWIFI_LIVE_STAGE_TIMEOUT_SECS: u64 = 90;
const VOWIFI_MANUAL_CONNECT_ATTEMPTS: u8 = 3;
const VOWIFI_MANUAL_CONNECT_RETRY_DELAY_SECS: u64 = 1;
const VOWIFI_PROFILE_SWITCH_RESTORE_INITIAL_DELAY_SECS: u64 = 1;
const VOWIFI_RESTORE_IDENTITY_GATE_ATTEMPTS: u8 = 5;
const CELLULAR_IMS_MODEM_MISSING_POLLS: u32 = 6;
const CELLULAR_IMS_MODEM_MISSING_POLL_DELAY_SECS: u64 = 5;
const VOWIFI_RESTORE_IDENTITY_GATE_DELAY_SECS: u64 = 2;
const VOWIFI_PROFILE_SWITCH_CONNECT_RETRY_DELAY_SECS: u64 = 1;
const VOWIFI_AUTO_RESTORE_EXHAUSTED_REASON: &str = "vowifi_auto_restore_exhausted";
const SMS_DB_MAINTENANCE_DELETE_THRESHOLD: usize = 100;
const SMS_DB_MAINTENANCE_DELAY_SECS: u64 = 60;
const LINE_DATA_WATCHDOG_INTERVAL_SECS: u64 = 15;
const LINE_DATA_REGISTER_THRESHOLD: u32 = 4;
const LINE_DATA_REGISTER_COOLDOWN_SECS: u64 = 120;
const LINE_DATA_CONNECT_COOLDOWN_SECS: u64 = 60;
const CALL_MONITOR_INTERVAL_SECS: u64 = 2;
const CALL_END_MISSING_POLLS: u8 = 2;
/// GitHub API endpoint for the carrier catalog releases.
const CARRIER_CATALOG_RELEASE_API: &str =
    "https://api.github.com/repos/autisticryptic/carrier_Bundles/releases/latest";
/// Prefix every legitimate catalog asset URL shares.
///
/// Replaces the old exact-URL allowlist. That list pinned tag
/// `v0.3.0-catalog-v7` and three filenames, which broke twice over: the release
/// renamed `iphone16promax-26.6` to `26.6.1`, so that entry became a 404, and a
/// fourth database (`xiaomi15ultra-xuanyuan-baseband`) was never reachable.
/// Validating the prefix keeps the SSRF guard — downloads still cannot leave
/// this repository's release assets — while letting the set of databases change
/// upstream without a code change.
const CARRIER_CATALOG_URL_PREFIX: &str =
    "https://github.com/autisticryptic/carrier_Bundles/releases/download/";
const MAX_CARRIER_CATALOG_BYTES: usize = 64 * 1024 * 1024;
const MM_MODEM_STATE_SEARCHING: i32 = 7;
/// Local sink used by HTTP-originated supplementary calls until a local audio
/// backend attaches to the per-line trunk. The IMS relay still owns distinct
/// ephemeral sockets per dialog; this is only the internal RTP destination.
const LOCAL_VOICE_API_MEDIA_PORT: u16 = 40000;

// ============ 基础接口 ============

/// 处理 OPTIONS 请求（CORS 预检）
pub async fn options_handler() -> impl IntoResponse {
    StatusCode::NO_CONTENT
}

/// Gate-blocked inventory is strictly display-only; a discovery failure stays
/// an error rather than masquerading as no hardware or an operational line.
async fn blocked_modem_inventory<T>(
    registry: &crate::services::line_registry::LineRuntimeRegistry,
) -> Option<(StatusCode, Json<LineInventoryResponse<T>>)> {
    Some(match registry.passive_inventory_if_blocked().await? {
        Ok((reason, inventory)) => (
            StatusCode::OK,
            Json(LineInventoryResponse::blocked(reason, inventory)),
        ),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiResponse::error(format!(
                "Failed to discover passive modems: {error}"
            )).into()),
        ),
    })
}

/// Enumerate every physical modem together with its active SIM and independent
/// VoLTE runtime. Discovery is refreshed on demand so hotplug does not require
/// a service restart.
pub async fn get_modem_lines_handler(
    State(app): State<AppState>,
) -> (
    StatusCode,
    Json<LineInventoryResponse<crate::services::line_registry::LineRuntimeStatus>>,
) {
    if let Some(response) = blocked_modem_inventory(app.line_registry.as_ref()).await {
        return response;
    }
    match app.line_registry.refresh().await {
        Ok(_) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Success",
                app.line_registry.statuses().await,
            ).into()),
        ),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiResponse::error(format!(
                "Failed to discover modems: {error}"
            )).into()),
        ),
    }
}

/// GET /api/health
pub async fn health_check() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "message": "Service is running",
            "platform": "linux-modem",
            "version": env!("CARGO_PKG_VERSION"),
        })),
    )
}

fn esim_error_response<T: Default>(error: EsimApiError) -> (StatusCode, Json<ApiResponse<T>>) {
    let status = match error {
        EsimApiError::Disabled => StatusCode::FORBIDDEN,
        EsimApiError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
        EsimApiError::Command(_) => StatusCode::OK,
    };
    (status, Json(ApiResponse::<T>::error(error.message())))
}

/// Decide whether a line may run eSIM/lpac operations.
///
/// `Some(false)` on the profile forces the line to behave as a plain SIM, so no
/// lpac command is ever issued. `Some(true)` force-enables management even when
/// the SIM cannot advertise a eUICC (e.g. a bare reader). `None` is the auto
/// policy: trust ModemManager when it reports a eUICC, otherwise prove the card
/// is a eUICC with a line-scoped lpac `chip info` probe. Removable eUICCs are
/// commonly exposed as an ordinary SIM by older ModemManager versions.
fn line_reports_euicc(binding: &crate::hardware::cellular::control::ModemBinding) -> bool {
    binding.sim_type == "esim"
        || matches!(
            binding.esim_status.as_str(),
            "no-profiles" | "with-profiles"
        )
}

fn esim_detection_identity_key(
    app: &AppState,
    line_id: &str,
    binding: &crate::hardware::cellular::control::ModemBinding,
) -> Option<String> {
    let iccid = crate::platform::utils::normalize_iccid(&binding.sim_iccid);
    if iccid.is_empty() {
        return None;
    }
    let reader = app.config_manager.get_line_esim_reader_config(line_id);
    let reader_json = serde_json::to_string(&reader).ok()?;
    let material = format!(
        "{}\0{}\0{}\0{}\0{}\0{}",
        line_id.trim(),
        binding.hardware_key.trim(),
        binding.qmi_device.as_deref().unwrap_or_default().trim(),
        binding.uim_slot,
        iccid,
        reader_json,
    );
    Some(format!("{:x}", md5::compute(material.as_bytes())))
}

/// Returns the explicitly named line when it is allowed to run eSIM operations.
/// A missing or unknown line is never allowed to fall through to a different
/// reader or modem.
async fn resolve_line_esim_gate(
    app: &AppState,
    line_id: &str,
    force_refresh: bool,
) -> Result<
    (
        Arc<crate::services::line_registry::LineRuntime>,
        Option<EsimEuiccInfo>,
    ),
    EsimApiError,
> {
    let line_id = line_id.trim();
    if line_id.is_empty() {
        return Err(EsimApiError::Unavailable("line_id_required".to_string()));
    }
    let mut line = app.line_registry.get(line_id).await;
    if line.is_none() {
        let _ = app.line_registry.refresh().await;
        line = app.line_registry.get(line_id).await;
    }
    let line = line.ok_or_else(|| EsimApiError::Unavailable("line_not_found".to_string()))?;

    match app.config_manager.get_line_profile(line_id).esim_control {
        Some(false) => Err(EsimApiError::Disabled),
        Some(true) => Ok((line, None)),
        None => {
            let binding = line.binding();
            let identity_key = esim_detection_identity_key(app, line_id, &binding);
            if !force_refresh
                && (line_reports_euicc(&binding)
                    || app
                        .esim_supervisor
                        .euicc_detected_for_identity(identity_key.as_deref()))
            {
                Ok((line, None))
            } else {
                let info = app
                    .esim_supervisor
                    .get_euicc_info_for_line(line_id, identity_key.as_deref(), force_refresh)
                    .await?;
                Ok((line, Some(info)))
            }
        }
    }
}

fn esim_command_succeeded(response: &EsimCommandResponse) -> bool {
    response.code == 0
        && (response.status.is_empty()
            || response.status.eq_ignore_ascii_case("success")
            || response.status.eq_ignore_ascii_case("ok"))
}

fn esim_profile_is_active(profile: &EsimProfile) -> bool {
    matches!(
        profile.state.trim().to_ascii_lowercase().as_str(),
        "enabled" | "active" | "1" | "true"
    )
}

fn enrich_profiles_with_current_sim(profiles: &mut [EsimProfile], sim: &SimInfoResponse) {
    if !sim.present {
        return;
    }
    let current_index = profiles
        .iter()
        .position(|profile| !sim.iccid.is_empty() && profile.iccid == sim.iccid)
        .or_else(|| profiles.iter().position(esim_profile_is_active));

    let Some(profile) = current_index.and_then(|index| profiles.get_mut(index)) else {
        return;
    };

    if profile.state == "unknown" || !sim.iccid.is_empty() && profile.iccid == sim.iccid {
        profile.state = "enabled".to_string();
    }
    if profile.imsi.is_none() && !sim.imsi.is_empty() {
        profile.imsi = Some(sim.imsi.clone());
    }
    if profile.msisdn.is_none() {
        if let Some(number) = sim
            .phone_numbers
            .iter()
            .find(|number| !number.trim().is_empty())
        {
            profile.msisdn = Some(number.clone());
        }
    }
    if profile.smsc.is_none() && !sim.sms_center.is_empty() {
        profile.smsc = Some(sim.sms_center.clone());
    }
    if profile.mcc.is_none() && !sim.mcc.is_empty() {
        profile.mcc = Some(sim.mcc.clone());
    }
    if profile.mnc.is_none() && !sim.mnc.is_empty() {
        profile.mnc = Some(sim.mnc.clone());
    }
}

fn split_profile_operator_code(code: &str) -> (String, String) {
    let digits: String = code.chars().filter(|ch| ch.is_ascii_digit()).collect();
    if digits.len() >= 6 {
        (digits[..3].to_string(), digits[3..6].to_string())
    } else if digits.len() >= 5 {
        (digits[..3].to_string(), digits[3..].to_string())
    } else {
        (String::new(), String::new())
    }
}

fn enrich_profiles_with_current_identity(
    profiles: &mut [EsimProfile],
    identity: &crate::hardware::cellular::control::SimIdentity,
) {
    let current_index = profiles
        .iter()
        .position(|profile| !identity.iccid.is_empty() && profile.iccid == identity.iccid)
        .or_else(|| profiles.iter().position(esim_profile_is_active));

    let Some(profile) = current_index.and_then(|index| profiles.get_mut(index)) else {
        return;
    };

    if profile.state == "unknown" || !identity.iccid.is_empty() && profile.iccid == identity.iccid {
        profile.state = "enabled".to_string();
    }
    if profile.imsi.is_none() && !identity.imsi.is_empty() {
        profile.imsi = Some(identity.imsi.clone());
    }
    let (mcc, mnc) = split_profile_operator_code(&identity.operator_id);
    if profile.mcc.is_none() && !mcc.is_empty() {
        profile.mcc = Some(mcc);
    }
    if profile.mnc.is_none() && !mnc.is_empty() {
        profile.mnc = Some(mnc);
    }
}

fn profile_cache_value(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn optional_profile_cache_value(value: &Option<String>) -> Option<String> {
    value.as_deref().and_then(profile_cache_value)
}

fn profile_cache_entry(profile: &EsimProfile) -> EsimProfileCacheEntry {
    EsimProfileCacheEntry {
        iccid: profile.iccid.trim().to_string(),
        name: profile_cache_value(&profile.name),
        provider: profile_cache_value(&profile.provider),
        profile_class: profile_cache_value(&profile.profile_class),
        imsi: optional_profile_cache_value(&profile.imsi),
        msisdn: optional_profile_cache_value(&profile.msisdn),
        smsc: optional_profile_cache_value(&profile.smsc),
        smdp: optional_profile_cache_value(&profile.smdp),
        matching_id: optional_profile_cache_value(&profile.matching_id),
        isdp_aid: optional_profile_cache_value(&profile.isdp_aid),
        mcc: optional_profile_cache_value(&profile.mcc),
        mnc: optional_profile_cache_value(&profile.mnc),
        updated_at: String::new(),
    }
}

fn fill_cached_string(target: &mut String, cached: Option<String>) {
    if target.trim().is_empty() {
        if let Some(value) = cached.and_then(|item| profile_cache_value(&item)) {
            *target = value;
        }
    }
}

fn fill_cached_option(target: &mut Option<String>, cached: Option<String>) {
    if target.as_deref().unwrap_or("").trim().is_empty() {
        if let Some(value) = cached.and_then(|item| profile_cache_value(&item)) {
            *target = Some(value);
        }
    }
}

fn hydrate_profile_from_cache(db: &Database, profile: &mut EsimProfile) {
    let cache = match db.get_esim_profile_cache(&profile.iccid) {
        Ok(Some(cache)) => cache,
        Ok(None) => return,
        Err(err) => {
            warn!(iccid = %profile.iccid, error = %err, "Failed to read eSIM profile cache");
            return;
        }
    };

    fill_cached_string(&mut profile.name, cache.name);
    fill_cached_string(&mut profile.provider, cache.provider);
    fill_cached_string(&mut profile.profile_class, cache.profile_class);
    fill_cached_option(&mut profile.imsi, cache.imsi);
    fill_cached_option(&mut profile.msisdn, cache.msisdn);
    fill_cached_option(&mut profile.smsc, cache.smsc);
    fill_cached_option(&mut profile.smdp, cache.smdp);
    fill_cached_option(&mut profile.matching_id, cache.matching_id);
    fill_cached_option(&mut profile.isdp_aid, cache.isdp_aid);
    fill_cached_option(&mut profile.mcc, cache.mcc);
    fill_cached_option(&mut profile.mnc, cache.mnc);
}

fn hydrate_profiles_from_cache(db: &Database, profiles: &mut [EsimProfile]) {
    for profile in profiles {
        hydrate_profile_from_cache(db, profile);
    }
}

fn cache_esim_profiles(db: &Database, profiles: &[EsimProfile]) {
    for profile in profiles {
        if let Err(err) = db.upsert_esim_profile_cache(&profile_cache_entry(profile)) {
            warn!(iccid = %profile.iccid, error = %err, "Failed to write eSIM profile cache");
        }
    }
}

fn profile_from_cache_entry(entry: EsimProfileCacheEntry) -> EsimProfile {
    EsimProfile {
        iccid: entry.iccid,
        name: entry.name.unwrap_or_default(),
        provider: entry.provider.unwrap_or_default(),
        state: "unknown".to_string(),
        profile_class: entry.profile_class.unwrap_or_default(),
        imsi: entry.imsi,
        msisdn: entry.msisdn,
        smsc: entry.smsc,
        smdp: entry.smdp,
        matching_id: entry.matching_id,
        isdp_aid: entry.isdp_aid,
        mcc: entry.mcc,
        mnc: entry.mnc,
        disable_allowed: Some(true),
        delete_allowed: Some(true),
        raw: json!({
            "source": "cache",
            "updated_at": entry.updated_at,
        }),
    }
}

// ============ eSIM ============

/// GET /api/esim/lpac/status
pub async fn get_esim_lpac_status_handler(State(app): State<AppState>) -> impl IntoResponse {
    match app.esim_supervisor.get_lpac_status().await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(err) => esim_error_response::<EsimLpacStatusResponse>(err),
    }
}

/// POST /api/esim/lpac/repair
pub async fn repair_esim_lpac_handler(
    State(app): State<AppState>,
    Json(mut payload): Json<EsimLpacRepairRequest>,
) -> impl IntoResponse {
    if payload.proxy_prefix.is_none() {
        payload.proxy_prefix = Some(configured_github_proxy_prefix(&app));
    }
    match app.esim_supervisor.repair_lpac(payload).await {
        Ok(data) => {
            app.system_event_emitter
                .emit_code(
                    system_event_codes::ESIM_LPAC_REPAIR_SUCCEEDED,
                    system_event_severity::INFO,
                    system_event_status::SUCCEEDED,
                    "lpac",
                    "lpac 修复成功",
                )
                .await;
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("lpac repaired", data)),
            )
        }
        Err(err) => {
            let message = err.message();
            app.system_event_emitter
                .emit_code(
                    system_event_codes::ESIM_LPAC_REPAIR_FAILED,
                    system_event_severity::WARNING,
                    system_event_status::FAILED,
                    "lpac",
                    format!("lpac 修复失败: {message}"),
                )
                .await;
            esim_error_response::<EsimLpacRepairResponse>(err)
        }
    }
}

fn configured_github_proxy_prefix(app: &AppState) -> String {
    let config = app.config_manager.get_github_download_proxy();
    if config.enabled {
        crate::services::system::ota::normalize_proxy_prefix(Some(config.proxy_prefix))
    } else {
        String::new()
    }
}

fn requested_github_proxy_prefix(app: &AppState, requested: Option<String>) -> String {
    requested.map_or_else(
        || configured_github_proxy_prefix(app),
        |prefix| crate::services::system::ota::normalize_proxy_prefix(Some(prefix)),
    )
}

/// GET /api/settings/github-download-proxy
pub async fn get_github_download_proxy_handler(State(app): State<AppState>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            app.config_manager.get_github_download_proxy(),
        )),
    )
}

/// POST /api/settings/github-download-proxy
pub async fn set_github_download_proxy_handler(
    State(app): State<AppState>,
    Json(payload): Json<GithubDownloadProxyConfig>,
) -> impl IntoResponse {
    match app.config_manager.set_github_download_proxy(payload) {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "GitHub download proxy updated",
                app.config_manager.get_github_download_proxy(),
            )),
        ),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(ApiResponse::<GithubDownloadProxyConfig>::error(error)),
        ),
    }
}

/// Settings plus on-disk state, so one request populates the whole settings card.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct DiagnosticLogSettingsResponse {
    pub config: DiagnosticLogConfig,
    pub status: diagnostic_log::DiagnosticLogStatus,
}

fn diagnostic_log_settings(app: &AppState) -> DiagnosticLogSettingsResponse {
    let config = app.config_manager.get_diagnostic_log();
    let status = diagnostic_log::read_status(&config, app.diagnostic_log_sink.dropped_count());
    DiagnosticLogSettingsResponse { config, status }
}

/// GET /api/settings/diagnostic-log
///
/// Returns the settings plus on-disk state (size, file count, oldest record) so
/// the UI can show whether the log is actually accumulating anything before a
/// user tries to download it.
pub async fn get_diagnostic_log_handler(State(app): State<AppState>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            diagnostic_log_settings(&app),
        )),
    )
}

/// POST /api/settings/diagnostic-log
pub async fn set_diagnostic_log_handler(
    State(app): State<AppState>,
    Json(payload): Json<DiagnosticLogConfig>,
) -> impl IntoResponse {
    if let Err(error) = payload.validate() {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiResponse::<DiagnosticLogSettingsResponse>::error(error)),
        );
    }
    match app.config_manager.set_diagnostic_log(payload) {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Diagnostic log settings updated",
                diagnostic_log_settings(&app),
            )),
        ),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(ApiResponse::<DiagnosticLogSettingsResponse>::error(error)),
        ),
    }
}

/// Ceiling on one download response.
///
/// Retention allows far more than this on disk, and the whole body is buffered to
/// set Content-Length, so newest-first truncation keeps a large archive from
/// pinning that many megabytes of device RAM per concurrent request. Recent
/// records are the ones being diagnosed, so the oldest files are what gets cut.
const DIAGNOSTIC_LOG_DOWNLOAD_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// GET /api/settings/diagnostic-log/download
///
/// Returns the rotated files concatenated newest-first as one plain-text
/// attachment. Redaction already happened at write time, so what lands on disk
/// is what the operator gets — there is no second, unredacted copy to leak.
pub async fn download_diagnostic_log_handler(State(app): State<AppState>) -> impl IntoResponse {
    let config = app.config_manager.get_diagnostic_log();
    let directory = diagnostic_log::resolve_log_directory(&config);
    let files = diagnostic_log::list_log_files(&directory);
    if files.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            [(
                axum::http::header::CONTENT_TYPE,
                "text/plain; charset=utf-8",
            )],
            "诊断日志文件尚未生成".to_string().into_bytes(),
        )
            .into_response();
    }

    let mut body = Vec::new();
    let mut budget = DIAGNOSTIC_LOG_DOWNLOAD_MAX_BYTES;
    let mut omitted = 0usize;
    // Newest first: `list_log_files` returns oldest-first, and each file is
    // reversed as well so date order and time order point in the same direction.
    for file in files.iter().rev() {
        if budget == 0 {
            omitted += 1;
            continue;
        }
        match fs::read(&file.path) {
            Ok(bytes) => {
                body.extend_from_slice(format!("===== {} =====\n", file.name).as_bytes());
                let bytes = diagnostic_log::newest_first_log_bytes(&bytes);
                let take = bytes.len().min(budget as usize);
                body.extend_from_slice(&bytes[..take]);
                if take < bytes.len() {
                    body.extend_from_slice(
                        format!("\n===== {} 已按下载上限截断 =====\n", file.name).as_bytes(),
                    );
                } else if !bytes.ends_with(b"\n") {
                    body.push(b'\n');
                }
                budget = budget.saturating_sub(take as u64);
            }
            Err(error) => {
                warn!(file = %file.name, %error, "failed to read diagnostic log file for download");
            }
        }
    }
    if omitted > 0 {
        body.extend_from_slice(
            format!("===== 另有 {omitted} 个较早的日志文件因下载上限未包含 =====\n").as_bytes(),
        );
    }

    let filename = format!(
        "simadmin-diagnostics-{}.log",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    (
        StatusCode::OK,
        [
            (
                axum::http::header::CONTENT_TYPE,
                "text/plain; charset=utf-8".to_string(),
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
        ],
        body,
    )
        .into_response()
}

/// GET /api/esim/config
pub async fn get_esim_config_handler(State(app): State<AppState>) -> impl IntoResponse {
    let esim_config = app.config_manager.get_esim_config();
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", esim_config)),
    )
}

/// POST /api/esim/config
pub async fn set_esim_config_handler(
    State(app): State<AppState>,
    Json(payload): Json<crate::platform::config::EsimConfig>,
) -> impl IntoResponse {
    match app.config_manager.set_esim_config(payload) {
        Ok(_) => (
            StatusCode::OK,
            Json(ApiResponse::<()>::success_with_message(
                "eSIM config updated successfully",
                (),
            )),
        ),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiResponse::<()>::error(err)),
        ),
    }
}

/// GET /api/modem/lines/{line_id}/esim-reader
pub async fn get_line_esim_reader_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<EsimReaderConfig>>) {
    let _ = app.line_registry.refresh().await;
    if app.line_registry.get(&line_id).await.is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            app.config_manager.get_line_esim_reader_config(&line_id),
        )),
    )
}

/// POST /api/modem/lines/{line_id}/esim-reader
pub async fn set_line_esim_reader_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<EsimReaderConfig>,
) -> (StatusCode, Json<ApiResponse<EsimReaderConfig>>) {
    let _ = app.line_registry.refresh().await;
    if app.line_registry.get(&line_id).await.is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    }
    match app
        .config_manager
        .set_line_esim_reader_config(&line_id, payload)
    {
        Ok(reader) => {
            let _ = app.database.delete_esim_detection_cache_for_line(&line_id);
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "eSIM reader config updated",
                    reader,
                )),
            )
        }
        Err(error) => (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct EsimEuiccQuery {
    #[serde(default)]
    refresh: bool,
}

/// GET /api/modem/lines/{line_id}/esim/euicc
pub async fn get_esim_euicc_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Query(query): Query<EsimEuiccQuery>,
) -> impl IntoResponse {
    let (line, probed_info) = match resolve_line_esim_gate(&app, &line_id, query.refresh).await {
        Ok(result) => result,
        Err(err) => return esim_error_response::<EsimEuiccInfo>(err),
    };
    if let Some(data) = probed_info {
        return (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        );
    }
    let binding = line.binding();
    let identity_key = esim_detection_identity_key(&app, &line_id, &binding);
    match app
        .esim_supervisor
        .get_euicc_info_for_line(&line_id, identity_key.as_deref(), query.refresh)
        .await
    {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(err) => esim_error_response::<EsimEuiccInfo>(err),
    }
}

/// GET /api/esim/profiles/cache
pub async fn get_cached_esim_profiles_handler(State(app): State<AppState>) -> impl IntoResponse {
    match app.database.list_esim_profile_cache() {
        Ok(entries) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Cached profiles",
                EsimProfilesResponse {
                    profiles: entries.into_iter().map(profile_from_cache_entry).collect(),
                },
            )),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<EsimProfilesResponse>::error(format!(
                "Failed to read cached profiles: {err}"
            ))),
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct EsimProfilesQuery {
    #[serde(default)]
    card_only: bool,
}

/// GET /api/modem/lines/{line_id}/esim/profiles
pub async fn get_esim_profiles_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Query(query): Query<EsimProfilesQuery>,
) -> impl IntoResponse {
    let line = match resolve_line_esim_gate(&app, &line_id, false).await {
        Ok((line, _)) => line,
        Err(err) => return esim_error_response::<EsimProfilesResponse>(err),
    };
    match app.esim_supervisor.get_profiles_for_line(&line_id).await {
        Ok(mut data) => {
            hydrate_profiles_from_cache(&app.database, &mut data.profiles);
            // The switch preflight and readback need live eUICC state, not two
            // extra modem queries while MM is re-enumerating. Cached metadata
            // never supplies `state` or policy. Don't persist partial results.
            if query.card_only {
                return (StatusCode::OK, Json(ApiResponse::success_with_message("Success", data)));
            }
            let binding = line.binding();
            if binding.present && !binding.modem_path.is_empty() {
                match tokio::time::timeout(
                    std::time::Duration::from_secs(ESIM_SIM_IDENTITY_TIMEOUT_SECS),
                    sim_identity_for_modem(&app.dbus_conn, &binding.modem_path),
                )
                .await
                {
                    Ok(Some(identity)) => {
                        enrich_profiles_with_current_identity(&mut data.profiles, &identity)
                    }
                    Ok(None) => {}
                    Err(_) => warn!(
                        line_id = %line_id,
                        timeout_secs = ESIM_SIM_IDENTITY_TIMEOUT_SECS,
                        "Timed out enriching eSIM profiles with line SIM identity"
                    ),
                }
                match tokio::time::timeout(
                    std::time::Duration::from_secs(ESIM_SIM_ENRICH_TIMEOUT_SECS),
                    get_sim_info_for_modem_with_cache(
                        &app.dbus_conn,
                        &binding.modem_path,
                        Some(&app.database),
                    ),
                )
                .await
                {
                    Ok(Ok(sim_info)) => {
                        enrich_profiles_with_current_sim(&mut data.profiles, &sim_info)
                    }
                    Ok(Err(err)) => warn!(
                        line_id = %line_id,
                        error = %err,
                        "Failed to enrich eSIM profiles with line SIM"
                    ),
                    Err(_) => warn!(
                        line_id = %line_id,
                        timeout_secs = ESIM_SIM_ENRICH_TIMEOUT_SECS,
                        "Timed out enriching eSIM profiles with line SIM"
                    ),
                }
            }
            cache_esim_profiles(&app.database, &data.profiles);
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("Success", data)),
            )
        }
        Err(err) => esim_error_response::<EsimProfilesResponse>(err),
    }
}

/// POST /api/modem/lines/{line_id}/esim/profiles/{iccid}/enable
pub async fn enable_esim_profile_handler(
    State(app): State<AppState>,
    Path((line_id, iccid)): Path<(String, String)>,
) -> impl IntoResponse {
    let line_id = line_id.trim().to_owned();
    let line = match resolve_line_esim_gate(&app, &line_id, false).await {
        Ok((line, _)) => line,
        Err(err) => return esim_error_response::<EsimCommandResponse>(err).into_response(),
    };
    let progress_guard = match modem::BasebandRestartRunGuard::try_begin(&line_id) {
        Ok(guard) => guard,
        Err(reason) => return (
            StatusCode::CONFLICT,
            Json(ApiResponse::<EsimCommandResponse>::error(reason)),
        ).into_response(),
    };
    modem::record_restart_step_for_line(&line_id, "准备 eSIM 切换", "running", None);
    // The QCM410 proof is deliberately independent of begin_mm_switch's
    // applicability: a withdrawn MM binding must not hide an old receipt.
    #[cfg(target_os = "linux")]
    let needs_ims_drain = {
        let binding = line.binding();
        app.line_registry.device_kind() == crate::hardware::devices::DeviceKind::Qcm410
            && binding.line_kind != "reader"
            && crate::hardware::cellular::backends::active_native().is_none()
            && !crate::hardware::cellular::backends::is_native_selector(&binding.modem_path)
    };
    #[cfg(target_os = "linux")]
    let switch_inventory = if needs_ims_drain {
        match app.line_registry.reserve_esim_switch_inventory() {
            Ok(guard) => Some(guard),
            Err(reason) => {
                return (
                    StatusCode::CONFLICT,
                    Json(ApiResponse::<EsimCommandResponse>::error(reason)),
                )
                    .into_response();
            }
        }
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    if needs_ims_drain {
        // The recovery below stops MM process-wide. This small barrier only
        // closes this line's admission; do not claim it drains other modems.
        // Refuse known multi-modem inventories, even if currently idle. A
        // duplicate physical slot is also unsafe: registry deduplication can
        // collapse multiple MM objects into one line with slot_conflict set.
        // The inventory reservation prevents hotplug from publishing/admitting
        // another line until the global MM mutation has finished.
        for other in app.line_registry.all().await {
            let binding = other.binding();
            if binding.line_kind != "reader"
                && (!Arc::ptr_eq(&other, &line) || binding.slot_conflict)
            {
                return (
                    StatusCode::CONFLICT,
                    Json(ApiResponse::<EsimCommandResponse>::error(
                        "mm_ims_switch_multiline_drain_unverified",
                    )),
                )
                    .into_response();
            }
        }
    }
    // Close MM IMS admission before lpac can change the SIM. This guard is
    // moved into the background operation and also releases on error/cancel.
    let mm_switch = match line.cellular_ims.begin_mm_switch() {
        Ok(guard) => guard,
        Err(reason) => {
            return (
                StatusCode::CONFLICT,
                Json(ApiResponse::<EsimCommandResponse>::error(reason)),
            )
                .into_response()
        }
    };
    if mm_switch.is_some() {
        let _bearer = line.bearer_operation_lock.lock().await;
        let _connect = line.cellular_ims_connect_lock.lock().await;
        let _advance = line.cellular_ims.advance_guard().await;
        crate::connectivity::modems::ims::cellular_ims::live::discard_live_for_mm_binding_change(
            &line.cellular_ims_live,
            &line.cellular_ims,
        )
        .await;
    }
    // Cleanup returns (), and retained profile cleanup failures only warn.
    // Prove absence under the Context flock before ANY lpac task is spawned.
    // Never put this verification/cleanup inside the serial permit: profile
    // snapshots acquire that same permit themselves.
    #[cfg(target_os = "linux")]
    let ims_switch_drain = if needs_ims_drain {
        match crate::hardware::devices::qcm410::esim_switch_drain_guard() {
            Ok(guard) => Some(guard),
            Err(reason) => {
                return (
                    StatusCode::CONFLICT,
                    Json(ApiResponse::<EsimCommandResponse>::error(reason)),
                )
                    .into_response();
            }
        }
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    if needs_ims_drain && mm_switch.is_none() {
        // Absence alone does not reserve admission. A withdrawn MM binding
        // can make begin_mm_switch return None and later become ready again.
        // Check receipts above regardless, but never switch without the ticket.
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::<EsimCommandResponse>::error(
                "mm_ims_switch_admission_unverified",
            )),
        )
            .into_response();
    }
    let event_entity = mask_identifier(&iccid);
    let bg_line_id = line_id.clone();
    let bg_binding = line.binding();

    // A registrar number and REGISTER-refresh history are scoped to the active
    // eSIM profile even though the stable line ID belongs to the physical slot.
    // Clear both the old and target learned identities before ModemManager can
    // re-enumerate the modem. Manual numbers intentionally survive this cleanup.
    crate::connectivity::core::own_numbers::clear(&line_id);
    modem::clear_non_manual_own_numbers_for_iccid(&app.database, &bg_binding.sim_iccid);
    modem::clear_non_manual_own_numbers_for_iccid(&app.database, &iccid);
    modem::invalidate_sim_identity_cache(bg_binding.qmi_device.as_deref(), bg_binding.uim_slot);
    if let Err(error) = app.database.clear_cellular_ims_refresh_stats(&line_id) {
        warn!(line_id = %line_id, %error, "Failed to clear VoLTE refresh stats for eSIM switch");
    }
    line.cellular_ims
        .update(|snapshot| {
            snapshot.register_refresh_count = 0;
            snapshot.last_register_refresh_at = None;
        })
        .await;

    let line_vowifi_before_switch = app.config_manager.get_line_profile(&line_id).vowifi;
    let switch_token = new_vowifi_switch_token("profile-switch");
    if line_vowifi_before_switch.enabled {
        persist_vowifi_restore_phase(
            &app,
            &line_id,
            &switch_token,
            RestorePhase::Snapshot.as_str(),
            Instant::now(),
            false,
            false,
            None,
            0,
        );
        let scope = VowifiScope::for_line(Arc::clone(&line));
        let _ = reset_vowifi_runtime_for_scope(&app, &scope, "vowifi_profile_switch_pre_teardown")
            .await;
    }

    // Progress belongs to this line even though the underlying ModemManager
    // maintenance operation is process-wide.
    modem::record_restart_step_for_line(&line_id, "准备 eSIM 切换", "ok", None);
    modem::record_restart_step_for_line(&line_id, "启用 eSIM Profile", "running", None);

    let bg_app = app.clone();
    let bg_iccid = iccid.clone();
    let bg_event_entity = event_entity.clone();
    let bg_switch_token = switch_token.clone();
    let bg_cellular_ims_runtime = Arc::clone(&line.cellular_ims);

    let progress_line_id = bg_line_id.clone();
    tokio::spawn(modem::with_baseband_restart_progress(
        progress_line_id,
        async move {
            let _guard = progress_guard;
            let _mm_switch = mm_switch;
            #[cfg(target_os = "linux")]
            let _ims_switch_drain = ims_switch_drain;
            #[cfg(target_os = "linux")]
            let mut switch_inventory = switch_inventory;

            match bg_app
                .esim_supervisor
                .enable_profile(&bg_line_id, bg_iccid.clone())
                .await
            {
                Ok(data) => {
                    if esim_command_succeeded(&data) {
                        modem::record_restart_step("启用 eSIM Profile", "ok", None);
                        let line_profile = bg_app.config_manager.get_line_profile(&bg_line_id);
                        let auto_connect_data = line_profile.data_connection_enabled;
                        let allow_roaming = line_profile.roaming_allowed;
                        let apn_config = bg_app.config_manager.get_line_apn_config(&bg_line_id);
                        let recovery = if bg_binding.line_kind == "reader"
                            || bg_binding.modem_path.is_empty()
                        {
                            modem::record_restart_step(
                                "独立读卡器无需重启基带",
                                "ok",
                                Some(bg_line_id.clone()),
                            );
                            Ok(get_baseband_restart_progress_for_line(&bg_line_id))
                        } else {
                            power_cycle_sim_for_profile_switch_via_modem(
                                &bg_app.dbus_conn,
                                &bg_line_id,
                                &bg_binding.modem_path,
                                bg_binding.qmi_device.as_deref(),
                                auto_connect_data,
                                allow_roaming,
                                Some(apn_config),
                            )
                            .await
                        };
                        modem::invalidate_sim_identity_cache(
                            bg_binding.qmi_device.as_deref(),
                            bg_binding.uim_slot,
                        );
                        crate::connectivity::core::own_numbers::clear(&bg_line_id);
                        // A previous live listener can finish one last refresh
                        // while the modem is switching profiles. Clear again
                        // after recovery so that refresh history never leaks
                        // from the old ICCID into the newly active profile.
                        if let Err(error) = bg_app
                            .database
                            .clear_cellular_ims_refresh_stats(&bg_line_id)
                        {
                            warn!(
                                line_id = %bg_line_id,
                                %error,
                                "Failed to clear VoLTE refresh stats after eSIM recovery"
                            );
                        }
                        bg_cellular_ims_runtime
                            .update(|snapshot| {
                                snapshot.register_refresh_count = 0;
                                snapshot.last_register_refresh_at = None;
                            })
                            .await;
                        // All global MM mutations are complete. Release only
                        // the inventory reservation before refresh reacquires
                        // it; the line admission ticket and device flock remain
                        // held through identity reconciliation below.
                        #[cfg(target_os = "linux")]
                        drop(switch_inventory.take());
                        if let Err(error) = bg_app.line_registry.refresh().await {
                            warn!(
                                line_id = %bg_line_id,
                                %error,
                                "Failed to refresh line identity after eSIM profile switch"
                            );
                        }
                        match recovery {
                            Ok(_recovery) => {
                                if bg_app.sms_resync.request_scan("profile-switch") {
                                    info!("Requested SMS resync after eSIM profile switch");
                                } else {
                                    warn!("Failed to request SMS resync after eSIM profile switch");
                                }
                                spawn_vowifi_profile_switch_restore(
                                    bg_app.clone(),
                                    bg_switch_token,
                                    bg_line_id.clone(),
                                );
                                bg_app
                                    .system_event_emitter
                                    .emit_code(
                                        system_event_codes::ESIM_PROFILE_ENABLE_SUCCEEDED,
                                        system_event_severity::INFO,
                                        system_event_status::SUCCEEDED,
                                        bg_event_entity,
                                        "Profile 启用成功，基带恢复完成",
                                    )
                                    .await;
                            }
                            Err(err) => {
                                modem::record_restart_step("切换后恢复基带", "error", Some(err.clone()));
                                bg_app
                                .system_event_emitter
                                .emit_code(
                                    system_event_codes::ESIM_PROFILE_SWITCH_BASEBAND_RECOVERY_FAILED,
                                    system_event_severity::CRITICAL,
                                    system_event_status::FAILED,
                                    bg_event_entity,
                                    format!("Profile 切换后基带恢复失败: {err}"),
                                )
                                .await;
                                if bg_app
                                    .sms_resync
                                    .request_scan("profile-switch-recovery-failed")
                                {
                                    info!(
                                        "Requested SMS resync after failed eSIM profile recovery"
                                    );
                                } else {
                                    warn!(
                                    "Failed to request SMS resync after failed eSIM profile recovery"
                                );
                                }
                            }
                        }
                    } else {
                        modem::record_restart_step(
                            "启用 eSIM Profile",
                            "error",
                            Some(data.msg.clone()),
                        );
                        bg_app
                            .system_event_emitter
                            .emit_code(
                                system_event_codes::ESIM_PROFILE_ENABLE_FAILED,
                                system_event_severity::WARNING,
                                system_event_status::FAILED,
                                bg_event_entity.clone(),
                                format!("Profile 启用失败: {}", data.msg),
                            )
                            .await;
                    }
                }
                Err(err) => {
                    let message = err.message();
                    modem::record_restart_step("启用 eSIM Profile", "error", Some(message.clone()));
                    bg_app
                        .system_event_emitter
                        .emit_code(
                            system_event_codes::ESIM_PROFILE_ENABLE_FAILED,
                            system_event_severity::WARNING,
                            system_event_status::FAILED,
                            bg_event_entity.clone(),
                            format!("Profile 启用失败: {message}"),
                        )
                        .await;
                }
            }
        },
    ));

    let success_resp = EsimCommandResponse {
        code: 0,
        status: "success".to_string(),
        action: "enable".to_string(),
        msg: "Profile enable task started in background".to_string(),
        data: None,
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Profile enable requested",
            success_resp,
        )),
    )
        .into_response()
}

/// POST /api/modem/lines/{line_id}/esim/profiles/{iccid}/rename
pub async fn rename_esim_profile_handler(
    State(app): State<AppState>,
    Path((line_id, iccid)): Path<(String, String)>,
    Json(payload): Json<EsimRenameRequest>,
) -> impl IntoResponse {
    if let Err(err) = resolve_line_esim_gate(&app, &line_id, false).await {
        return esim_error_response::<EsimCommandResponse>(err);
    }
    let name = payload.name.trim().to_string();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiResponse::<EsimCommandResponse>::error(
                "Profile name cannot be empty",
            )),
        );
    }
    match app
        .esim_supervisor
        .rename_profile(&line_id, iccid, name)
        .await
    {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Profile renamed", data)),
        ),
        Err(err) => esim_error_response::<EsimCommandResponse>(err),
    }
}

/// DELETE /api/modem/lines/{line_id}/esim/profiles/{iccid}
pub async fn delete_esim_profile_handler(
    State(app): State<AppState>,
    Path((line_id, iccid)): Path<(String, String)>,
) -> impl IntoResponse {
    if let Err(err) = resolve_line_esim_gate(&app, &line_id, false).await {
        return esim_error_response::<EsimCommandResponse>(err);
    }
    match app
        .esim_supervisor
        .delete_profile(&line_id, iccid.clone())
        .await
    {
        Ok(data) => {
            if esim_command_succeeded(&data) {
                if let Err(err) = app.database.delete_esim_profile_cache(&iccid) {
                    warn!(iccid = %iccid, error = %err, "Failed to delete eSIM profile cache");
                }
                app.system_event_emitter
                    .emit_code(
                        system_event_codes::ESIM_PROFILE_DELETED,
                        system_event_severity::WARNING,
                        system_event_status::SUCCEEDED,
                        mask_identifier(&iccid),
                        "Profile 已删除",
                    )
                    .await;
            }
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("Profile deleted", data)),
            )
        }
        Err(err) => esim_error_response::<EsimCommandResponse>(err),
    }
}

fn find_and_normalize_profile(value: &serde_json::Value) -> Option<EsimProfile> {
    if let Some(obj) = value.as_object() {
        if obj.contains_key("iccid") || obj.contains_key("ICCID") {
            return Some(crate::hardware::sim::esim::normalize_profile(value));
        }
        for (_, val) in obj {
            if let Some(p) = find_and_normalize_profile(val) {
                return Some(p);
            }
        }
    } else if let Some(arr) = value.as_array() {
        for val in arr {
            if let Some(p) = find_and_normalize_profile(val) {
                return Some(p);
            }
        }
    }
    None
}

/// POST /api/modem/lines/{line_id}/esim/profiles
pub async fn download_esim_profile_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<EsimDownloadRequest>,
) -> impl IntoResponse {
    if let Err(err) = resolve_line_esim_gate(&app, &line_id, false).await {
        return esim_error_response::<EsimCommandResponse>(err);
    }
    let smdp = payload.smdp.trim().to_string();
    let matching_id = payload.matching_id.trim().to_string();
    if smdp.is_empty() || matching_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiResponse::<EsimCommandResponse>::error(
                "SM-DP+ server and Matching ID cannot be empty",
            )),
        );
    }

    // 在写卡前，先异步读取一次卡上的所有 profile ICCID 集合，用于后续新卡判断
    let initial_iccids_opt: Option<std::collections::HashSet<String>> = app
        .esim_supervisor
        .get_profiles_for_line(&line_id)
        .await
        .ok()
        .map(|resp| {
            resp.profiles
                .into_iter()
                .map(|p| crate::platform::utils::normalize_iccid(&p.iccid))
                .collect()
        });

    match app
        .esim_supervisor
        .download_profile(&line_id, payload.clone())
        .await
    {
        Ok(data) => {
            if esim_command_succeeded(&data) {
                // Attempt to recursively find the downloaded profile details in lpac's response
                let profile_val = data.data.clone().unwrap_or(serde_json::Value::Null);
                if let Some(mut profile) = find_and_normalize_profile(&profile_val) {
                    // Supplement SM-DP+ if not returned
                    if profile.smdp.as_deref().unwrap_or("").trim().is_empty() {
                        profile.smdp = Some(smdp.clone());
                    }
                    if profile
                        .matching_id
                        .as_deref()
                        .unwrap_or("")
                        .trim()
                        .is_empty()
                    {
                        profile.matching_id = Some(matching_id.clone());
                    }

                    let entry = EsimProfileCacheEntry {
                        iccid: profile.iccid.clone(),
                        name: Some(profile.name.clone()),
                        provider: Some(profile.provider.clone()),
                        profile_class: Some(profile.profile_class.clone()),
                        imsi: profile.imsi.clone(),
                        msisdn: profile.msisdn.clone(),
                        smsc: profile.smsc.clone(),
                        smdp: profile.smdp.clone(),
                        matching_id: profile.matching_id.clone(),
                        isdp_aid: profile.isdp_aid.clone(),
                        mcc: profile.mcc.clone(),
                        mnc: profile.mnc.clone(),
                        updated_at: chrono::Utc::now().to_rfc3339(),
                    };

                    if let Err(err) = app.database.upsert_esim_profile_cache(&entry) {
                        warn!(iccid = %entry.iccid, error = %err, "Failed to cache downloaded eSIM profile to database");
                    }

                    app.system_event_emitter
                        .emit_code(
                            system_event_codes::ESIM_PROFILE_DOWNLOAD_SUCCEEDED,
                            system_event_severity::INFO,
                            system_event_status::SUCCEEDED,
                            mask_identifier(&entry.iccid),
                            "Profile 写入并缓存成功",
                        )
                        .await;
                } else {
                    // Fallback if we couldn't parse the profile details from lpac.
                    // Query the profiles on the card to identify the new one(s) that lack smdp/matching_id in cache.
                    let mut cached_fallback_iccid = None;

                    // 1. 等待 1.5 秒，让 eUICC 卡片状态恢复稳定
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;

                    // 2. 尝试读取最新列表，最多重试 4 次，每次间隔 1.5 秒
                    let mut profiles_resp = None;
                    for attempt in 1..=4 {
                        match app.esim_supervisor.get_profiles_for_line(&line_id).await {
                            Ok(resp) => {
                                profiles_resp = Some(resp);
                                break;
                            }
                            Err(err) => {
                                warn!(attempt = attempt, error = ?err, "Failed to get profiles during fallback retry");
                                if attempt < 4 {
                                    tokio::time::sleep(std::time::Duration::from_millis(1500))
                                        .await;
                                }
                            }
                        }
                    }

                    if let Some(resp) = profiles_resp {
                        if let Some(ref init_iccids) = initial_iccids_opt {
                            for p in resp.profiles {
                                let norm_iccid = crate::platform::utils::normalize_iccid(&p.iccid);
                                let is_new_profile = !init_iccids.contains(&norm_iccid);

                                if is_new_profile {
                                    let needs_cache =
                                        match app.database.get_esim_profile_cache(&p.iccid) {
                                            Ok(Some(cached_entry)) => cached_entry
                                                .smdp
                                                .as_deref()
                                                .unwrap_or("")
                                                .trim()
                                                .is_empty(),
                                            _ => true,
                                        };
                                    if needs_cache {
                                        let entry = EsimProfileCacheEntry {
                                            iccid: p.iccid.clone(),
                                            name: Some(p.name.clone()),
                                            provider: Some(p.provider.clone()),
                                            profile_class: Some(p.profile_class.clone()),
                                            imsi: p.imsi.clone(),
                                            msisdn: p.msisdn.clone(),
                                            smsc: p.smsc.clone(),
                                            smdp: Some(smdp.clone()),
                                            matching_id: Some(matching_id.clone()),
                                            isdp_aid: p.isdp_aid.clone(),
                                            mcc: p.mcc.clone(),
                                            mnc: p.mnc.clone(),
                                            updated_at: chrono::Utc::now().to_rfc3339(),
                                        };
                                        if let Err(err) =
                                            app.database.upsert_esim_profile_cache(&entry)
                                        {
                                            warn!(iccid = %entry.iccid, error = %err, "Failed to cache fallback eSIM profile to database");
                                        } else {
                                            cached_fallback_iccid = Some(p.iccid.clone());
                                        }
                                    }
                                }
                            }
                        } else {
                            warn!("Initial ICCIDs list was unavailable before writing; fallback difference detection skipped to prevent profile mismatch");
                        }
                    } else {
                        error!("Failed to fetch profiles list after writing even with retries; fallback profile caching cannot proceed");
                    }

                    let event_entity = cached_fallback_iccid
                        .as_ref()
                        .map(|iccid| mask_identifier(iccid))
                        .unwrap_or_else(|| "esim".to_string());

                    app.system_event_emitter
                        .emit_code(
                            system_event_codes::ESIM_PROFILE_DOWNLOAD_SUCCEEDED,
                            system_event_severity::INFO,
                            system_event_status::SUCCEEDED,
                            event_entity,
                            "Profile 写入成功，已通过列表扫描更新缓存",
                        )
                        .await;
                }
            } else {
                let msg = data.msg.clone();
                let is_refused = msg.contains("MatchingID is refused")
                    || msg.contains("es9p_initiate_authentication")
                    || msg.contains("es10b_load_bound_profile_package")
                    || data
                        .data
                        .as_ref()
                        .map(|v| {
                            let s = v.to_string();
                            s.contains("MatchingID is refused")
                                || s.contains("es9p_initiate_authentication")
                                || s.contains("es10b_load_bound_profile_package")
                        })
                        .unwrap_or(false);

                if is_refused {
                    info!("MatchingID is refused, attempting to bind matching info to the profile if it exists");
                    let mut cached_fallback_iccid = None;
                    if let Ok(profiles_resp) =
                        app.esim_supervisor.get_profiles_for_line(&line_id).await
                    {
                        for p in profiles_resp.profiles {
                            let needs_cache = match app.database.get_esim_profile_cache(&p.iccid) {
                                Ok(Some(cached_entry)) => {
                                    cached_entry.smdp.as_deref().unwrap_or("").trim().is_empty()
                                }
                                _ => true,
                            };
                            if needs_cache {
                                let entry = EsimProfileCacheEntry {
                                    iccid: p.iccid.clone(),
                                    name: Some(p.name.clone()),
                                    provider: Some(p.provider.clone()),
                                    profile_class: Some(p.profile_class.clone()),
                                    imsi: p.imsi.clone(),
                                    msisdn: p.msisdn.clone(),
                                    smsc: p.smsc.clone(),
                                    smdp: Some(smdp.clone()),
                                    matching_id: Some(matching_id.clone()),
                                    isdp_aid: p.isdp_aid.clone(),
                                    mcc: p.mcc.clone(),
                                    mnc: p.mnc.clone(),
                                    updated_at: chrono::Utc::now().to_rfc3339(),
                                };
                                // Keep the result alive through the branch so any future Drop
                                // side effects retain the established ordering.
                                #[allow(clippy::redundant_pattern_matching)]
                                if let Ok(_) = app.database.upsert_esim_profile_cache(&entry) {
                                    cached_fallback_iccid = Some(p.iccid.clone());
                                    break;
                                }
                            }
                        }
                    }
                    if let Some(ref iccid) = cached_fallback_iccid {
                        app.system_event_emitter
                            .emit_code(
                                system_event_codes::ESIM_PROFILE_DOWNLOAD_SUCCEEDED,
                                system_event_severity::INFO,
                                system_event_status::SUCCEEDED,
                                mask_identifier(iccid),
                                "Profile 已被使用，成功将 Matching ID 绑定至对应卡片",
                            )
                            .await;
                    }
                }

                app.system_event_emitter
                    .emit_code(
                        system_event_codes::ESIM_PROFILE_DOWNLOAD_FAILED,
                        system_event_severity::WARNING,
                        system_event_status::FAILED,
                        "esim",
                        format!("Profile 写入失败: {}", data.msg),
                    )
                    .await;
            }
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Profile downloaded",
                    data,
                )),
            )
        }
        Err(err) => {
            let message = err.message();
            app.system_event_emitter
                .emit_code(
                    system_event_codes::ESIM_PROFILE_DOWNLOAD_FAILED,
                    system_event_severity::WARNING,
                    system_event_status::FAILED,
                    "esim",
                    format!("Profile 写入失败: {message}"),
                )
                .await;
            esim_error_response::<EsimCommandResponse>(err)
        }
    }
}

// ============ 设备信息 ============

/// GET /api/modem/lines/{line_id}/device
pub async fn get_device_info(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let _ = app.line_registry.refresh().await;
    if let Some(line) = app.line_registry.get(line_id.trim()).await {
        let binding = line.binding();
        if binding.line_kind == "reader" {
            return (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Success",
                    DeviceInfoResponse {
                        manufacturer: binding.manufacturer,
                        model: binding.model,
                        online: binding.present,
                        powered: binding.present,
                        ..Default::default()
                    },
                )),
            );
        }
    }
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<DeviceInfoResponse>::error(reason)),
            )
        }
    };
    match get_device_info_for_modem(&app.dbus_conn, &modem_path).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<DeviceInfoResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

// ============ SIM 卡 ============

/// Fill in this line's own number from an IMS registration when no other source
/// knew it, and persist it so every other reader sees it too.
///
/// On a data-only line the SIM does not carry the number: `EF-MSISDN` is
/// commonly unprogrammed, so ModemManager reports nothing and the own-number
/// cache stays empty -- which is why the UI showed `N/A` even while the line was
/// registered. The registrar's `P-Associated-URI` is the only observable source
/// (TS 24.229 §5.1.1.2), and both access legs publish what they learned into
/// `connectivity::core::own_numbers`.
///
/// Two things this deliberately does not do: it never overrides a manual entry
/// (the user's own statement outranks an observed one), and it never overwrites
/// numbers another source already supplied.
async fn apply_ims_observed_own_numbers(
    app: &AppState,
    line_id: &str,
    info: &mut crate::api::models::SimInfoResponse,
) {
    if info.phone_number_is_manual || !info.phone_numbers.is_empty() {
        return;
    }
    let observed = crate::connectivity::core::own_numbers::for_line(line_id);
    if observed.is_empty() {
        return;
    }
    // Persisting needs the ICCID: it is the cache's identity key, and without it
    // the value would be re-derived from the registrar on every read.
    if !info.iccid.is_empty() {
        crate::hardware::cellular::control::cache_own_numbers_for_identity(
            &app.database,
            &crate::hardware::cellular::control::SimIdentity {
                iccid: info.iccid.clone(),
                imsi: info.imsi.clone(),
                operator_id: format!("{}{}", info.mcc, info.mnc),
            },
            &observed,
            crate::connectivity::core::own_numbers::IMS_NUMBER_SOURCE,
        );
    }
    tracing::debug!(
        line_id,
        number_count = observed.len(),
        "Reported this line's own number from the IMS registrar's P-Associated-URI"
    );
    info.phone_numbers = observed;
}

/// GET /api/modem/lines/{line_id}/sim
pub async fn get_sim_info(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let _ = app.line_registry.refresh().await;
    if let Some(line) = app.line_registry.get(line_id.trim()).await {
        let binding = line.binding();
        if binding.line_kind == "reader" {
            let identity = if binding.present && binding.model.starts_with("pcsc://") {
                crate::hardware::devices::pcsc::read_identity_async(&binding.model)
                    .await
                    .ok()
            } else {
                None
            };
            let imsi = identity
                .as_ref()
                .map(|identity| identity.imsi.clone())
                .unwrap_or_default();
            let iccid = identity
                .as_ref()
                .map(|identity| identity.iccid.clone())
                .filter(|value| !value.is_empty())
                .unwrap_or(binding.sim_iccid.clone());
            let operator_id = if !binding.operator_id.is_empty() {
                binding.operator_id.clone()
            } else {
                identity
                    .as_ref()
                    .and_then(|identity| {
                        let mnc_length =
                            identity.mnc_length.map(usize::from).unwrap_or_else(|| {
                                if identity.imsi.starts_with("460") {
                                    2
                                } else {
                                    3
                                }
                            });
                        (identity.imsi.len() >= 3 + mnc_length)
                            .then(|| identity.imsi[..3 + mnc_length].to_string())
                    })
                    .unwrap_or_default()
            };
            let (mcc, mnc) = if operator_id.len() >= 5 {
                (operator_id[..3].to_string(), operator_id[3..].to_string())
            } else {
                (String::new(), String::new())
            };
            let cache_identity = crate::hardware::cellular::control::SimIdentity {
                iccid: iccid.clone(),
                imsi: imsi.clone(),
                operator_id: operator_id.clone(),
            };
            let (phone_numbers, sms_center, phone_number_is_manual, sms_center_is_manual) =
                crate::hardware::cellular::control::cached_sim_metadata_for_identity(
                    &app.database,
                    &cache_identity,
                );
            let mut info = SimInfoResponse {
                present: binding.present,
                iccid,
                imsi,
                phone_numbers,
                sms_center,
                mcc,
                mnc,
                phone_number_is_manual,
                sms_center_is_manual,
                sim_path: binding.model,
                modem_path: String::new(),
                sim_type: binding.sim_type,
                esim_status: binding.esim_status,
                active: binding.present,
                operator_name: operator_id.clone(),
                registered_operator_name: "VoWiFi".to_string(),
                registered_operator_code: operator_id,
                lock_status: "none".to_string(),
                ..Default::default()
            };
            // A reader line has no baseband to ask, so the registrar's answer is
            // the only source of its number.
            apply_ims_observed_own_numbers(&app, line_id.trim(), &mut info).await;
            return (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("Success", info)),
            );
        }
    }
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<SimInfoResponse>::error(reason)),
            )
        }
    };
    match get_sim_info_for_modem_with_cache(&app.dbus_conn, &modem_path, Some(&app.database)).await
    {
        Ok(mut data) => {
            // The modem had nothing to say about the number on a data-only line;
            // the IMS registrar did.
            apply_ims_observed_own_numbers(&app, line_id.trim(), &mut data).await;
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("Success", data)),
            )
        }
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<SimInfoResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// POST /api/modem/lines/{line_id}/sim/cache
pub async fn update_sim_cache_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<UpdateSimCacheRequest>,
) -> impl IntoResponse {
    let _ = app.line_registry.refresh().await;
    if let Some(line) = app.line_registry.get(line_id.trim()).await {
        let binding = line.binding();
        if binding.line_kind == "reader" {
            let pcsc_identity =
                match crate::hardware::devices::pcsc::read_identity_async(&binding.model).await {
                    Ok(identity) => identity,
                    Err(reason) => {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(ApiResponse::<serde_json::Value>::error(reason)),
                        )
                    }
                };
            let identity = crate::hardware::cellular::control::SimIdentity {
                iccid: pcsc_identity.iccid,
                imsi: pcsc_identity.imsi,
                operator_id: binding.operator_id,
            };
            if let Some(sms_center) = &payload.sms_center {
                crate::hardware::cellular::control::cache_smsc_for_identity(
                    &app.database,
                    &identity,
                    sms_center,
                    "manual",
                );
            }
            if let Some(phone_number) = &payload.phone_number {
                crate::hardware::cellular::control::cache_own_numbers_for_identity(
                    &app.database,
                    &identity,
                    std::slice::from_ref(phone_number),
                    "manual",
                );
            }
            return (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "SIM cache updated",
                    json!({}),
                )),
            );
        }
    }
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            )
        }
    };
    let identity = match tokio::time::timeout(
        std::time::Duration::from_secs(ESIM_SIM_IDENTITY_TIMEOUT_SECS),
        sim_identity_for_modem(&app.dbus_conn, &modem_path),
    )
    .await
    {
        Ok(Some(identity)) => identity,
        _ => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(ApiResponse::<serde_json::Value>::error(
                    "Unable to get current SIM identity",
                )),
            );
        }
    };

    if let Some(sms_center) = &payload.sms_center {
        crate::hardware::cellular::control::cache_smsc_for_identity(
            &app.database,
            &identity,
            sms_center,
            "manual",
        );
    }

    if let Some(phone_number) = &payload.phone_number {
        crate::hardware::cellular::control::cache_own_numbers_for_identity(
            &app.database,
            &identity,
            std::slice::from_ref(phone_number),
            "manual",
        );
    }

    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "SIM cache updated",
            json!({}),
        )),
    )
}

// ============ 网络信息 ============

/// GET /api/modem/lines/{line_id}/network
pub async fn get_network_info(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let _ = app.line_registry.refresh().await;
    if let Some(line) = app.line_registry.get(line_id.trim()).await {
        let binding = line.binding();
        if binding.line_kind == "reader" {
            let (mcc, mnc) = if binding.operator_id.len() >= 5 {
                (
                    Some(binding.operator_id[..3].to_string()),
                    Some(binding.operator_id[3..].to_string()),
                )
            } else {
                (None, None)
            };
            return (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Success",
                    NetworkInfoResponse {
                        operator_name: binding.operator_id,
                        registration_status: if binding.present {
                            "vowifi_available".to_string()
                        } else {
                            "not_present".to_string()
                        },
                        technology_preference: "VoWiFi".to_string(),
                        signal_strength: 0,
                        mcc,
                        mnc,
                    },
                )),
            );
        }
    }
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<NetworkInfoResponse>::error(reason)),
            )
        }
    };
    match get_network_info_for_modem(&app.dbus_conn, &modem_path).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<NetworkInfoResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// Resolve the modem owned by an explicitly named cellular line. Unknown,
/// absent, or disabled lines fail instead of falling through to another
/// baseband.
async fn resolve_modem_path(app: &AppState, line_id: &str) -> Result<String, String> {
    let _ = app.line_registry.refresh().await;
    let line_id = line_id.trim();
    if line_id.is_empty() {
        return Err("line_id_required".to_string());
    }
    let line = app
        .line_registry
        .get(line_id)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    let binding = line.binding();
    if !binding.present {
        return Err("line_not_present".to_string());
    }
    if !app
        .config_manager
        .get_line_profile(&binding.line_id)
        .enabled
    {
        return Err("line_disabled".to_string());
    }
    Ok(binding.modem_path)
}

fn binding_has_baseband(binding: &crate::hardware::cellular::control::ModemBinding) -> bool {
    binding.line_kind.is_empty() || binding.line_kind == "baseband"
}

/// Resolve an explicitly selected voice-capable line. Reader lines return an
/// empty modem path and are routed through their private VoWiFi operator link.
async fn resolve_call_line(app: &AppState, line_id: &str) -> Result<(String, String), String> {
    let _ = app.line_registry.refresh().await;
    let line_id = line_id.trim();
    if line_id.is_empty() {
        return Err("call_line_id_required".to_string());
    }
    let line = app
        .line_registry
        .get(line_id)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    let binding = line.binding();
    if !binding.present {
        return Err("line_not_present".to_string());
    }
    if !app
        .config_manager
        .get_line_profile(&binding.line_id)
        .enabled
    {
        return Err("line_disabled".to_string());
    }
    if binding.line_kind != "reader"
        && (!binding_has_baseband(&binding) || binding.modem_path.trim().is_empty())
    {
        return Err("line_has_no_baseband".to_string());
    }
    Ok((binding.line_id, binding.modem_path))
}

async fn resolve_baseband_line(app: &AppState, line_id: &str) -> Result<(String, String), String> {
    resolve_call_line(app, line_id).await
}

async fn resolve_sms_line_id(app: &AppState, requested: &str) -> Result<String, String> {
    let _ = app.line_registry.refresh().await;
    let line_id = requested.trim();
    if line_id.is_empty() {
        return Err("sms_line_id_required".to_string());
    }
    let line = app
        .line_registry
        .get(line_id)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    if !line.binding().present {
        return Err("line_not_present".to_string());
    }
    if !app.config_manager.get_line_profile(line_id).enabled {
        return Err("line_disabled".to_string());
    }
    Ok(line.binding().line_id)
}

/// Resolve a real modem-backed line for USSD/USSI. Standalone PC/SC reader
/// lines deliberately fail here: a reader has no cellular AT endpoint and
/// must never borrow another line's modem.
async fn resolve_ussd_line(app: &AppState, requested: &str) -> Result<(String, String), String> {
    let _ = app.line_registry.refresh().await;
    let line_id = requested.trim();
    if line_id.is_empty() {
        return Err("ussd_line_id_required".to_string());
    }
    let line = app
        .line_registry
        .get(line_id)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    let binding = line.binding();
    if !binding.present {
        return Err("line_not_present".to_string());
    }
    if !app
        .config_manager
        .get_line_profile(&binding.line_id)
        .enabled
    {
        return Err("line_disabled".to_string());
    }
    if binding.line_kind == "reader"
        || (!binding_has_baseband(&binding) || binding.modem_path.trim().is_empty())
    {
        return Err("该线路没有可用的蜂窝 modem，无法使用 USSD/USSI".to_string());
    }
    Ok((binding.line_id, binding.modem_path))
}

/// GET /api/modem/lines/{line_id}/cells
pub async fn get_cells(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<CellsResponse>::error(reason)),
            )
        }
    };
    match get_cells_data_for_modem(&app.dbus_conn, &modem_path).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<CellsResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// POST /api/modem/lines/{line_id}/cell-monitor/start
pub async fn start_cell_monitor_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let (line_id, modem_path) = match resolve_baseband_line(&app, &line_id).await {
        Ok(line) => line,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            )
        }
    };
    if !app
        .cell_monitoring_active
        .lock()
        .await
        .insert(line_id.clone())
    {
        return (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Cell monitor already active",
                json!({ "line_id": line_id }),
            )),
        );
    }

    match start_cell_monitoring_for_modem(&modem_path).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Cell monitor activated",
                json!({ "line_id": line_id }),
            )),
        ),
        Err(e) => {
            app.cell_monitoring_active.lock().await.remove(&line_id);
            (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(format!(
                    "Failed: {}",
                    e
                ))),
            )
        }
    }
}

/// POST /api/modem/lines/{line_id}/cell-monitor/stop
pub async fn stop_cell_monitor_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let (line_id, modem_path) = match resolve_baseband_line(&app, &line_id).await {
        Ok(line) => line,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            )
        }
    };
    if !app.cell_monitoring_active.lock().await.remove(&line_id) {
        return (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Cell monitor already inactive",
                json!({ "line_id": line_id }),
            )),
        );
    }

    match stop_cell_monitoring_for_modem(&modem_path).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Cell monitor deactivated",
                json!({ "line_id": line_id }),
            )),
        ),
        Err(e) => {
            app.cell_monitoring_active.lock().await.insert(line_id);
            (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(format!(
                    "Failed: {}",
                    e
                ))),
            )
        }
    }
}

/// GET /api/modem/lines/{line_id}/radio-mode
pub async fn get_radio_mode_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<RadioModeResponse>::error(reason)),
            )
        }
    };
    match get_radio_mode_for_modem(&app.dbus_conn, &modem_path).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<RadioModeResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// POST /api/modem/lines/{line_id}/radio-mode
pub async fn set_radio_mode_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<RadioModeRequest>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            )
        }
    };
    match set_radio_mode_for_modem(&app.dbus_conn, &modem_path, payload.mode).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Radio mode updated",
                json!({}),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// GET /api/modem/lines/{line_id}/band-lock
pub async fn get_band_lock_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<BandLockStatus>::error(reason)),
            )
        }
    };
    match get_band_lock_status_for_modem(&app.dbus_conn, &modem_path).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<BandLockStatus>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// POST /api/modem/lines/{line_id}/band-lock
pub async fn set_band_lock_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<BandLockRequest>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            )
        }
    };
    match set_band_lock_for_modem(&app.dbus_conn, &modem_path, &payload).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Band selection updated",
                json!({}),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// GET /api/modem/lines/{line_id}/location/cell-info
pub async fn get_cell_location_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<CellLocationResponse>::error(reason)),
            )
        }
    };
    match get_cell_location_for_modem(&app.dbus_conn, &modem_path).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<CellLocationResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// GET /api/modem/lines/{line_id}/network/operators
pub async fn get_network_operators(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<OperatorListResponse>::error(reason)),
            )
        }
    };
    match get_operators_list_for_modem(&app.dbus_conn, &modem_path).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<OperatorListResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// GET /api/modem/lines/{line_id}/network/operators/scan
pub async fn scan_network_operators(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<OperatorListResponse>::error(reason)),
            )
        }
    };
    match scan_operators_for_modem(&app.dbus_conn, &modem_path).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<OperatorListResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// POST /api/modem/lines/{line_id}/network/register-manual
pub async fn register_network_manual(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<ManualRegisterRequest>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            )
        }
    };
    match register_operator_for_modem(&app.dbus_conn, &modem_path, &payload.mccmnc).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Registration started",
                json!({}),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// POST /api/modem/lines/{line_id}/network/register-auto
pub async fn register_network_auto(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            )
        }
    };
    match register_operator_for_modem(&app.dbus_conn, &modem_path, "").await {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Auto registration started",
                json!({}),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// GET /api/modem/lines/{line_id}/cell-lock
pub async fn get_cell_lock_status_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let line_id = match resolve_cell_lock_line(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<CellLockStatusResponse>::error(reason)),
            )
        }
    };
    let store = app.cell_lock.lock().await;
    let data = store.get(&line_id).cloned().unwrap_or_default().status();
    drop(store);
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", data)),
    )
}

/// The cell-lock store is keyed by line, so every request must name the exact
/// line whose lock state it reads or mutates.
async fn resolve_cell_lock_line(app: &AppState, line_id: &str) -> Result<String, String> {
    let line_id = line_id.trim();
    if line_id.is_empty() {
        return Err("line_id_required".to_string());
    }
    app.line_registry
        .get(line_id)
        .await
        .map(|line| line.binding().line_id)
        .ok_or_else(|| "line_not_found".to_string())
}

/// POST /api/modem/lines/{line_id}/cell-lock
pub async fn set_cell_lock_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<CellLockRequest>,
) -> impl IntoResponse {
    let line_id = match resolve_cell_lock_line(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<CellLockResult>::error(reason)),
            )
        }
    };
    let mut store = app.cell_lock.lock().await;
    match store.entry(line_id).or_default().apply(&payload) {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "OK",
                CellLockResult { success: true },
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<CellLockResult>::error(e)),
        ),
    }
}

/// POST /api/modem/lines/{line_id}/cell-lock/unlock-all
pub async fn unlock_all_cells_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let line_id = match resolve_cell_lock_line(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<CellLockResult>::error(reason)),
            )
        }
    };
    let mut store = app.cell_lock.lock().await;
    store.entry(line_id).or_default().unlock_all();
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Unlocked",
            CellLockResult { success: true },
        )),
    )
}

/// GET /api/network/interfaces
pub async fn get_network_interfaces_info(
    State(dbus_conn): State<Arc<Connection>>,
) -> impl IntoResponse {
    match read_network_interfaces(Some(&dbus_conn)).await {
        Ok(interfaces) => {
            let total_count = interfaces.len();
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Success",
                    NetworkInterfacesResponse {
                        interfaces,
                        total_count,
                    },
                )),
            )
        }
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<NetworkInterfacesResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// GET /api/network/connection-addresses
pub async fn get_network_connection_addresses(
    State(dbus_conn): State<Arc<Connection>>,
) -> impl IntoResponse {
    match read_network_interfaces(Some(&dbus_conn)).await {
        Ok(interfaces) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Success",
                connection_addresses_from_interfaces(&interfaces),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<ConnectionAddressesResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// GET /api/device-network/ddns/config
pub async fn get_device_ddns_config_handler(State(app): State<AppState>) -> impl IntoResponse {
    let config = app.config_manager.get_ddns_config();
    let access_secret_set = !config.access_secret.trim().is_empty();
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            ddns_config_response(config, access_secret_set),
        )),
    )
}

/// POST /api/device-network/ddns/config
pub async fn set_device_ddns_config_handler(
    State(app): State<AppState>,
    Json(mut payload): Json<crate::platform::config::DdnsConfig>,
) -> impl IntoResponse {
    let current = app.config_manager.get_ddns_config();
    if is_masked_secret(&payload.access_id) {
        payload.access_id = current.access_id;
    }
    if payload.access_secret.trim().is_empty() || is_masked_secret(&payload.access_secret) {
        payload.access_secret = current.access_secret;
    }
    if payload.interval_seconds == 0 {
        payload.interval_seconds = 300;
    }
    if payload.ttl == 0 {
        payload.ttl = 600;
    }

    match app.config_manager.set_ddns_config(payload.clone()) {
        Ok(()) => {
            let access_secret_set = !payload.access_secret.trim().is_empty();
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "DDNS config updated",
                    ddns_config_response(payload, access_secret_set),
                )),
            )
        }
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed: {}",
                err
            ))),
        ),
    }
}

fn ddns_config_response(
    mut config: crate::platform::config::DdnsConfig,
    access_secret_set: bool,
) -> serde_json::Value {
    config.access_id = mask_secret(&config.access_id);
    config.access_secret = mask_secret(&config.access_secret);
    let mut value = serde_json::to_value(config).unwrap_or_else(|_| json!({}));
    if let Some(object) = value.as_object_mut() {
        object.insert("access_secret_set".to_string(), json!(access_secret_set));
    }
    value
}

fn mask_secret(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let prefix: String = trimmed.chars().take(3).collect();
    format!("{prefix}******")
}

fn is_masked_secret(value: &str) -> bool {
    value.contains('*')
}

/// GET /api/device-network/ddns/status
pub async fn get_device_ddns_status_handler(State(app): State<AppState>) -> impl IntoResponse {
    let config = app.config_manager.get_ddns_config();
    let status = app.ddns_manager.status(&config).await;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", status)),
    )
}

/// POST /api/device-network/ddns/sync
pub async fn sync_device_ddns_handler(State(app): State<AppState>) -> impl IntoResponse {
    match app
        .ddns_manager
        .sync_now(app.config_manager.clone(), app.notification_sender.clone())
        .await
    {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "DDNS sync completed",
                data,
            )),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<DdnsSyncResponse>::error(format!(
                "Failed: {}",
                err
            ))),
        ),
    }
}

/// GET /api/device-network/ddns/logs
pub async fn get_device_ddns_logs_handler(State(app): State<AppState>) -> impl IntoResponse {
    let logs = app.ddns_manager.logs().await;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", logs)),
    )
}

/// POST /api/device-network/ddns/logs/clear
pub async fn clear_device_ddns_logs_handler(State(app): State<AppState>) -> impl IntoResponse {
    app.ddns_manager.clear_logs().await;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "DDNS logs cleared",
            json!({}),
        )),
    )
}

/// GET /api/device-network/wlan/status
pub async fn get_device_wlan_status_handler() -> impl IntoResponse {
    match crate::services::network::device_network::wlan_status().await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<WlanStatusResponse>::error(format!(
                "Failed: {}",
                err
            ))),
        ),
    }
}

/// POST /api/device-network/wlan/enabled
pub async fn set_device_wlan_enabled_handler(
    Json(payload): Json<WlanEnabledRequest>,
) -> impl IntoResponse {
    match crate::services::network::device_network::wlan_set_enabled(payload).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "WLAN state updated",
                data,
            )),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<WlanStatusResponse>::error(format!(
                "Failed: {}",
                err
            ))),
        ),
    }
}

/// POST /api/device-network/wlan/scan
pub async fn scan_device_wlan_handler() -> impl IntoResponse {
    match crate::services::network::device_network::wlan_scan().await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<WlanScanResponse>::error(format!(
                "Failed: {}",
                err
            ))),
        ),
    }
}

/// GET /api/device-network/wlan/profiles
pub async fn get_device_wlan_profiles_handler() -> impl IntoResponse {
    match crate::services::network::device_network::wlan_profiles().await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<WlanProfilesResponse>::error(format!(
                "Failed: {}",
                err
            ))),
        ),
    }
}

/// POST /api/device-network/wlan/forget
pub async fn forget_device_wlan_handler(
    Json(payload): Json<WlanForgetRequest>,
) -> impl IntoResponse {
    match crate::services::network::device_network::wlan_forget(payload).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "WLAN profile forgotten",
                data,
            )),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<WlanProfilesResponse>::error(format!(
                "Failed: {}",
                err
            ))),
        ),
    }
}

/// POST /api/device-network/wlan/connect
pub async fn connect_device_wlan_handler(
    State(app): State<AppState>,
    Json(payload): Json<WlanConnectRequest>,
) -> impl IntoResponse {
    let target_ssid = payload.ssid.clone();
    let previous = crate::services::network::device_network::wlan_status()
        .await
        .ok();
    match crate::services::network::device_network::wlan_connect(payload).await {
        Ok(data) => {
            if data.connected {
                app.system_event_emitter
                    .emit_code(
                        system_event_codes::DEVICE_NETWORK_WLAN_CONNECTED,
                        system_event_severity::INFO,
                        system_event_status::SUCCEEDED,
                        data.ssid.clone().unwrap_or_else(|| target_ssid.clone()),
                        "WLAN 已连接",
                    )
                    .await;
                let previous_ssid = previous.and_then(|status| status.ssid);
                if previous_ssid.is_some() && previous_ssid != data.ssid && data.ssid.is_some() {
                    app.system_event_emitter
                        .emit_code(
                            system_event_codes::DEVICE_NETWORK_WLAN_SSID_CHANGED,
                            system_event_severity::INFO,
                            system_event_status::CHANGED,
                            data.ssid.clone().unwrap_or_default(),
                            "WLAN SSID 已变化",
                        )
                        .await;
                }
            }
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("WLAN connected", data)),
            )
        }
        Err(err) => {
            app.system_event_emitter
                .emit_code(
                    system_event_codes::DEVICE_NETWORK_WLAN_CONNECT_FAILED,
                    system_event_severity::WARNING,
                    system_event_status::FAILED,
                    target_ssid,
                    format!("WLAN 连接失败: {err}"),
                )
                .await;
            (
                StatusCode::OK,
                Json(ApiResponse::<WlanStatusResponse>::error(format!(
                    "Failed: {}",
                    err
                ))),
            )
        }
    }
}

/// POST /api/device-network/wlan/disconnect
pub async fn disconnect_device_wlan_handler(State(app): State<AppState>) -> impl IntoResponse {
    let previous = crate::services::network::device_network::wlan_status()
        .await
        .ok();
    match crate::services::network::device_network::wlan_disconnect().await {
        Ok(data) => {
            if previous
                .as_ref()
                .map(|status| status.connected)
                .unwrap_or(false)
                && !data.connected
            {
                app.system_event_emitter
                    .emit_code(
                        system_event_codes::DEVICE_NETWORK_WLAN_DISCONNECTED,
                        system_event_severity::INFO,
                        system_event_status::CHANGED,
                        previous.and_then(|status| status.ssid).unwrap_or_default(),
                        "WLAN 已断开",
                    )
                    .await;
            }
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("WLAN disconnected", data)),
            )
        }
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<WlanStatusResponse>::error(format!(
                "Failed: {}",
                err
            ))),
        ),
    }
}

/// POST /api/device-network/wlan/profile
pub async fn save_device_wlan_profile_handler(
    Json(payload): Json<WlanProfileRequest>,
) -> impl IntoResponse {
    match crate::services::network::device_network::wlan_save_profile(payload).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "WLAN profile updated",
                data,
            )),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<WlanStatusResponse>::error(format!(
                "Failed: {}",
                err
            ))),
        ),
    }
}

/// GET /api/modem/lines/{line_id}/network/signal-strength
pub async fn get_signal_strength_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let modem_path = match resolve_modem_path(&app, &line_id).await {
        Ok(path) => path,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<SignalStrengthResponse>::error(reason)),
            )
        }
    };
    match get_signal_strength_for_modem(&app.dbus_conn, &modem_path).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<SignalStrengthResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

async fn restart_selected_baseband(
    app: &AppState,
    requested_line_id: &str,
) -> (StatusCode, Json<ApiResponse<BasebandRestartResponse>>) {
    let _ = app.line_registry.refresh().await;
    let line_id = requested_line_id.trim();
    let Some(line) = app.line_registry.get(line_id).await else {
        return (
            StatusCode::OK,
            Json(ApiResponse::<BasebandRestartResponse>::error(
                "line_not_found",
            )),
        );
    };
    let _bearer_guard = line.bearer_operation_lock.lock().await;
    let binding = line.binding();
    if !binding_has_baseband(&binding) {
        return (
            StatusCode::OK,
            Json(ApiResponse::<BasebandRestartResponse>::error(
                "line_has_no_baseband",
            )),
        );
    }
    let profile = app.config_manager.get_line_profile(&line_id);
    if !profile.enabled {
        return (
            StatusCode::OK,
            Json(ApiResponse::<BasebandRestartResponse>::error(
                "line_disabled",
            )),
        );
    }
    let apn_config = app.config_manager.get_line_apn_config(&line_id);
    let result = if binding.present && !binding.modem_path.trim().is_empty() {
        restart_baseband_via_modem(
            &app.dbus_conn,
            line_id,
            &binding.modem_path,
            profile.data_connection_enabled,
            profile.roaming_allowed,
            Some(apn_config),
        )
        .await
    } else if let Some(qmi_device) = binding
        .qmi_device
        .as_deref()
        .filter(|device| !device.trim().is_empty())
    {
        recover_absent_baseband_via_qmi(
            &app.dbus_conn,
            line_id,
            qmi_device,
            profile.data_connection_enabled,
            profile.roaming_allowed,
            Some(apn_config),
        )
        .await
    } else {
        Err("离线线路没有保留的 QMI 控制口，无法安全定位要恢复的基带".to_string())
    };
    let result = match result {
        Ok(mut data)
            if app
                .config_manager
                .get_line_profile(line_id)
                .airplane_mode_enabled =>
        {
            let _ = app.line_registry.refresh().await;
            let recovered = line.binding();
            if !recovered.present || recovered.modem_path.trim().is_empty() {
                Err("基带已执行恢复，但重新枚举后仍无法应用飞行模式配置".to_string())
            } else {
                match apply_line_airplane_mode_locked(app, &line, true).await {
                    Ok(_) => {
                        let step = BasebandRestartStep {
                            step: "应用已保存的飞行模式".to_string(),
                            status: "ok".to_string(),
                            detail: Some("移动射频保持关闭".to_string()),
                        };
                        modem::record_restart_step_for_line(
                            line_id,
                            &step.step,
                            &step.status,
                            step.detail.clone(),
                        );
                        data.steps.push(step);
                        Ok(data)
                    }
                    Err(error) => Err(format!("基带已恢复，但应用飞行模式失败：{error}")),
                }
            }
        }
        result => result,
    };
    match result {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                if binding.present {
                    "Baseband restarted"
                } else {
                    "Offline baseband recovered"
                },
                data,
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<BasebandRestartResponse>::error(format!(
                "重启基带失败：{e}",
            ))),
        ),
    }
}

pub async fn restart_line_baseband_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    restart_selected_baseband(&app, &line_id).await
}

pub async fn get_line_baseband_restart_status_handler(
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            get_baseband_restart_progress_for_line(line_id.trim()),
        )),
    )
}

async fn build_line_network_controls(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
) -> LineNetworkControlsResponse {
    let binding = line.binding();
    let profile = app.config_manager.get_line_profile(&binding.line_id);
    let connected = binding.present && line.cellular_data.interface().await.is_some();
    let airplane_mode_requested = profile.airplane_mode_enabled;
    let airplane = airplane_intent_view(
        airplane_mode_requested,
        app.modem_radio.observe(&binding).await,
    );
    let is_roaming = if binding.present {
        get_is_roaming_for_modem(app.dbus_conn.as_ref(), &binding.modem_path)
            .await
            .unwrap_or(false)
    } else {
        false
    };
    let mut proxy_status = line.data_proxy.status().await;
    if binding.present
        && profile.data_connection_enabled
        && !proxy_status.running
        && proxy_status.phase == "disabled"
    {
        proxy_status.phase = "connecting".to_string();
        proxy_status.stage = if connected {
            "移动数据已连接，正在启动代理监听"
        } else {
            "正在建立移动数据连接"
        }
        .to_string();
    }
    LineNetworkControlsResponse {
        line_id: binding.line_id,
        slot_label: format!("{} · 卡槽 {}", binding.slot_label, binding.uim_slot),
        modem_path: binding.modem_path,
        present: binding.present,
        data: LineDataConnectionResponse {
            enabled: profile.data_connection_enabled,
            connected,
            password_set: !profile.data_proxy.password.is_empty(),
            config: profile.data_proxy.redacted(),
            proxy: proxy_status,
        },
        roaming: RoamingResponse {
            roaming_allowed: profile.roaming_allowed,
            is_roaming,
        },
        airplane_mode: AirplaneModeResponse {
            enabled: airplane.legacy_enabled,
            powered: airplane.legacy_powered,
            online: airplane.legacy_online,
        },
        airplane_mode_requested,
        airplane_mode_observed: airplane.observed,
        radio_state: airplane.radio_state,
        airplane_error: airplane.error,
        airplane_phase: airplane.phase.to_string(),
        airplane_stage: airplane.stage.to_string(),
    }
}

pub async fn get_line_network_controls_handler(
    State(app): State<AppState>,
) -> (
    StatusCode,
    Json<ApiResponse<Vec<LineNetworkControlsResponse>>>,
) {
    if let Err(error) = app.line_registry.refresh().await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiResponse::error(format!(
                "Failed to discover modems: {error}"
            ))),
        );
    }
    let lines = app.line_registry.all().await;
    let mut response = Vec::with_capacity(lines.len());
    for line in lines {
        response.push(build_line_network_controls(&app, &line).await);
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", response)),
    )
}

/// Read-only, redacted startup selection. There is deliberately no live
/// backend-toggle endpoint: handover requires releasing all physical resources.
pub async fn get_modem_backend_status_handler(State(app): State<AppState>) -> impl IntoResponse {
    let configured = app.config_manager.get_cellular_backend();
    let native = crate::hardware::cellular::backends::active_native();
    let devices = native.map(|fleet| fleet.all().into_iter().map(|device| {
        let at = device.spec.at_device.is_some()
            || device.spec.protocol == crate::hardware::cellular::backends::config::NativeProtocol::At;
        json!({
            "line_id": device.spec.line_id(),
            "protocol": device.spec.protocol,
            "hardware_validated": false,
            "radio_logic": true,
            "sim_auth_logic": at || device.spec.protocol == crate::hardware::cellular::backends::config::NativeProtocol::Qmi,
            "sms_voice_ussd_logic": at,
            "sms_reception_enabled": device.spec.sms_reception_enabled,
            "sim_channels": device.sim_channel_status(),
            "ims_endpoint_configured": device.spec.ims.is_some(),
            "data_endpoint_configured": device.spec.data.is_some(),
            "band_lock_logic": device.spec.protocol == crate::hardware::cellular::backends::config::NativeProtocol::Qmi,
            "automatic_owner_handover": false,
        })
    }).collect::<Vec<_>>()).unwrap_or_default();
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            json!({
                "configured_backend": configured.mode,
                "active_backend": if native.is_some() { "native" } else { "modemmanager" },
                "default_backend": "modemmanager",
                "experimental_native": native.is_some(),
                "native_hardware_validation": "deferred",
                "native_devices": devices,
                "switch_requires_restart_and_maintenance": true,
                "automatic_fallback": false,
            }),
        )),
    )
}

/// POST /api/modem/lines/{line_id}/data/traffic/reset
///
/// Zero one line's proxied-traffic counters, in memory and on disk. Useful at
/// the start of a billing cycle; other lines are untouched.
pub async fn reset_line_data_traffic_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<LineNetworkControlsResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    app.line_registry.reset_data_traffic(&line_id).await;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_line_network_controls(&app, &line).await,
        )),
    )
}

pub(crate) async fn start_line_data_runtime(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
) -> Result<(), String> {
    let _guard = line.bearer_operation_lock.lock().await;
    start_line_data_runtime_locked(app, line, None).await
}

/// Only an explicit automation run may temporarily open a loopback proxy while
/// the saved data switch is off. It still obeys the latest line/RF/roaming gates.
pub(crate) async fn start_temporary_line_data_runtime(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    proxy: &LineDataProxyConfig,
) -> Result<(), String> {
    let _guard = line.bearer_operation_lock.lock().await;
    start_line_data_runtime_locked(app, line, Some(proxy)).await
}

/// Temporary-task cleanup samples the current intent under the same lock as
/// toggles, so an old task cannot resurrect data after a newer airplane request.
pub(crate) async fn finish_temporary_line_data_runtime(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
) -> Result<(), String> {
    let _guard = line.bearer_operation_lock.lock().await;
    let binding = line.binding();
    let current = app.config_manager.get_line_profile(&binding.line_id);
    if data_start_admission(
        binding.present,
        binding_has_baseband(&binding),
        &current,
        DataStartPurpose::SavedIntent,
    )
    .is_ok()
    {
        start_line_data_runtime_locked(app, line, None).await
    } else {
        stop_line_data_runtime_locked(app, line).await;
        Ok(())
    }
}

async fn start_line_data_runtime_locked(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    temporary_proxy: Option<&LineDataProxyConfig>,
) -> Result<(), String> {
    let binding = line.binding();
    // Never admit from a profile snapshot taken before acquiring the operation
    // lock. Boot/hotplug/watchdog/VoWiFi restores are saved-intent consumers.
    let profile = app.config_manager.get_line_profile(&binding.line_id);
    data_start_admission(
        binding.present,
        binding_has_baseband(&binding),
        &profile,
        if temporary_proxy.is_some() {
            DataStartPurpose::TemporaryAutomation
        } else {
            DataStartPurpose::SavedIntent
        },
    )
    .map_err(str::to_string)?;
    let proxy = temporary_proxy.unwrap_or(&profile.data_proxy);
    if !profile.roaming_allowed {
        match get_is_roaming_for_modem(app.dbus_conn.as_ref(), &binding.modem_path).await {
            Ok(false) => {}
            Ok(true) => return Err("cellular_data_roaming_forbidden".into()),
            Err(_) => return Err("cellular_data_roaming_state_unknown".into()),
        }
    }

    // A native secondary session is the only supported cellular data bearer.
    // Reuse it when it is already alive and visible inside this line's worker.
    if let Some(interface) = line.cellular_data.interface().await {
        line.data_proxy
            .start_for_line(&binding.line_id, &interface, proxy)
            .await?;
        return Ok(());
    }

    let configured_apn = app.config_manager.get_line_apn_config(&binding.line_id);
    let apn = modem::resolve_data_apn_config(
        app.dbus_conn.as_ref(),
        &binding.modem_path,
        Some(&configured_apn),
    )
    .await;

    if let Some(qmi_device) = binding.control_device() {
        match line
            .cellular_data
            .start(&binding.line_id, qmi_device, &apn)
            .await
        {
            Ok(interface) => {
                line.data_proxy
                    .start_for_line(&binding.line_id, &interface, proxy)
                    .await?;
                return Ok(());
            }
            Err(error) => return Err(error),
        }
    } else {
        return Err("cellular_native_data_endpoint_unavailable".to_string());
    }
}

/// GET /api/modem/lines/{line_id}/data
///
/// Every cellular data status is scoped to a physical SIM line. The bulk
/// `/api/modem/line-controls` endpoint remains useful for dashboards, while
/// this endpoint gives controllers an unambiguous per-line read path.
pub async fn get_line_data_connection_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<LineNetworkControlsResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_line_network_controls(&app, &line).await,
        )),
    )
}

pub(crate) async fn stop_line_data_runtime(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
) {
    let _guard = line.bearer_operation_lock.lock().await;
    stop_line_data_runtime_locked(app, line).await;
}

/// Restore only the persisted network intents owned by one present line. Used
/// at boot and when a stable line reappears after hotplug.
pub(crate) async fn restore_line_runtime_intents(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
) {
    let _guard = line.bearer_operation_lock.lock().await;
    let binding = line.binding();
    let profile = app.config_manager.get_line_profile(&binding.line_id);
    match runtime_restore_plan(binding.present, binding_has_baseband(&binding), &profile) {
        RuntimeRestorePlan::ApplyAirplane => {
            if let Err(error) = apply_line_airplane_mode_locked(app, line, true).await {
                warn!(line_id = %binding.line_id, error = %error, "Failed to restore line airplane mode");
            }
        }
        RuntimeRestorePlan::StopData => stop_line_data_runtime_locked(app, line).await,
        RuntimeRestorePlan::StartData => {
            if let Err(error) = start_line_data_runtime_locked(app, line, None).await {
                line.data_proxy.record_error(error.clone()).await;
                warn!(line_id = %binding.line_id, error = %error, "Failed to restore per-line data runtime");
            }
        }
        RuntimeRestorePlan::Offline
        | RuntimeRestorePlan::NoCellularRadio
        | RuntimeRestorePlan::LeaveUnchanged => {}
    }
}

/// Caller holds bearer_operation_lock through both teardown and RF control.
/// Lock order remains bearer -> cellular IMS; do not take a VoWiFi admission
/// lock here. Airplane mode removes only 3GPP, not the WLAN registration/trunk.
async fn apply_line_airplane_mode_locked(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    enabled: bool,
) -> Result<(), String> {
    if enabled {
        stop_line_data_runtime_locked(app, line).await;
        let _ims_guard = line.cellular_ims_connect_lock.lock().await;
        crate::connectivity::modems::ims::cellular_ims::live::disconnect_live_for_line(
            &line.cellular_ims_live,
            &line.cellular_ims,
            "line_airplane_mode_enabled",
        )
        .await;
    }
    app.modem_radio
        .set_airplane_mode(&line.binding(), enabled)
        .await
        .map_err(|error| error.to_string())
}

fn cooldown_elapsed(last_attempt: Option<Instant>, cooldown_secs: u64) -> bool {
    last_attempt
        .map(|attempt| attempt.elapsed() >= Duration::from_secs(cooldown_secs))
        .unwrap_or(true)
}

/// Resolve the worker generation that can currently see a data interface.
///
/// A worker handle in the line registry is not sufficient by itself: the
/// process may still be handshaking, or the bearer may have moved back to the
/// host namespace after a worker restart.  Refreshing the namespace snapshot
/// here keeps the watchdog's expected binding in lock-step with
/// `DataProxyRuntime::start_for_line`.
async fn current_data_proxy_worker(
    line_id: &str,
    interface: Option<&str>,
) -> Option<UeWorkerBinding> {
    let interface = interface?;
    let worker = worker_for_line(line_id)?;
    if !worker.status().await.ready {
        return None;
    }
    let binding = worker.bind();
    worker
        .refresh_net_status()
        .await
        .ok()
        .filter(|snapshot| snapshot.interfaces.iter().any(|name| name == interface))
        .map(|_| binding)
}

/// Reconcile registration, bearer and proxy health for one selected line. The
/// caller holds that line's watchdog state lock; no counters or cooldowns are
/// shared with another SIM.
async fn reconcile_line_data_health(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
) {
    let Ok(mut watchdog) = line.data_watchdog.try_lock() else {
        return;
    };
    // Do not let a registration recovery (which may cycle RF inside MM) race
    // a newer flight-mode request. Busy transitions are skipped, not queued.
    let Ok(_bearer_guard) = line.bearer_operation_lock.try_lock() else {
        return;
    };
    let binding = line.binding();
    // A five-code line has no modem to poll: ModemManager has no object for it,
    // so asking for its state every tick would only log an error.
    if binding.line_kind == "virtual" {
        watchdog.reset();
        return;
    }
    let profile = app.config_manager.get_line_profile(&binding.line_id);
    if !binding.present || !profile.enabled || profile.airplane_mode_enabled {
        watchdog.reset();
        return;
    }

    match modem::get_modem_state_for_modem(app.dbus_conn.as_ref(), &binding.modem_path).await {
        Ok(MM_MODEM_STATE_SEARCHING) => {
            watchdog.searching_polls = watchdog.searching_polls.saturating_add(1);
            if watchdog.searching_polls >= LINE_DATA_REGISTER_THRESHOLD
                && cooldown_elapsed(
                    watchdog.last_register_attempt,
                    LINE_DATA_REGISTER_COOLDOWN_SECS,
                )
            {
                watchdog.last_register_attempt = Some(Instant::now());
                app.system_event_emitter
                    .emit_code(
                        system_event_codes::CELLULAR_SEARCHING_THRESHOLD,
                        system_event_severity::WARNING,
                        system_event_status::TRIGGERED,
                        binding.line_id.clone(),
                        format!(
                            "Line {} remained searching; requesting automatic registration on {}",
                            binding.line_id, binding.modem_path
                        ),
                    )
                    .await;
                match request_operator_registration_for_modem(
                    app.dbus_conn.as_ref(),
                    &binding.modem_path,
                    "",
                )
                .await
                {
                    Ok(()) => {
                        watchdog.searching_polls = 0;
                        info!(line_id = %binding.line_id, modem_path = %binding.modem_path, "Per-line watchdog requested automatic registration");
                    }
                    Err(error) => {
                        warn!(line_id = %binding.line_id, modem_path = %binding.modem_path, error = %error, "Per-line automatic registration failed")
                    }
                }
            }
        }
        Ok(_) => watchdog.searching_polls = 0,
        Err(error) => {
            warn!(line_id = %binding.line_id, modem_path = %binding.modem_path, error = %error, "Per-line watchdog could not read modem state");
            return;
        }
    }

    if !profile.data_connection_enabled {
        watchdog.missing_data_polls = 0;
        watchdog.last_connect_attempt = None;
        return;
    }

    let interface = line.cellular_data.interface().await;
    let proxy = line.data_proxy.status().await;
    let current_worker = current_data_proxy_worker(&binding.line_id, interface.as_deref()).await;
    let worker_binding_matches = line
        .data_proxy
        .worker_binding_matches(current_worker.as_ref())
        .await;
    let healthy = interface.as_deref().is_some_and(|interface| {
        proxy.running
            && proxy.interface_name.as_deref() == Some(interface)
            && worker_binding_matches
    });
    if healthy {
        watchdog.missing_data_polls = 0;
        return;
    }

    watchdog.missing_data_polls = watchdog.missing_data_polls.saturating_add(1);
    if !cooldown_elapsed(
        watchdog.last_connect_attempt,
        LINE_DATA_CONNECT_COOLDOWN_SECS,
    ) {
        return;
    }
    watchdog.last_connect_attempt = Some(Instant::now());
    match start_line_data_runtime_locked(app, line, None).await {
        Ok(()) => {
            watchdog.missing_data_polls = 0;
            info!(line_id = %binding.line_id, "Per-line watchdog restored data bearer and proxy");
        }
        Err(error) => {
            line.data_proxy.record_error(error.clone()).await;
            warn!(line_id = %binding.line_id, error = %error, "Per-line watchdog data restore failed");
        }
    }
}

/// Start one independent data-health workflow per present line. Each tick is
/// scheduled concurrently, while a line-local `try_lock` prevents overlap.
pub fn spawn_line_data_supervisor(app: AppState) {
    tokio::spawn(async move {
        let mut interval =
            tokio::time::interval(Duration::from_secs(LINE_DATA_WATCHDOG_INTERVAL_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            interval.tick().await;
            for line in app.line_registry.all().await {
                let reconcile_app = app.clone();
                tokio::spawn(async move {
                    // Marks every diagnostic record this reconcile publishes as
                    // per-line UE work, so the log separates it from the
                    // device-wide schedulers sharing the same runtime.
                    diagnostic_log::with_ue_worker_context(reconcile_line_data_health(
                        &reconcile_app,
                        &line,
                    ))
                    .await;
                });
            }
        }
    });
}

/// Reconcile an observed MM SIM/binding change, including external eSIM
/// switches and physical replacement at an unchanged line_id/modem path.
/// Inventory never waits for bearer locks: refresh can also run inside a
/// restore operation. The maintenance ticket prevents a delayed job from
/// acknowledging another SIM's transition.
pub(crate) async fn recalibrate_line_mm_binding(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    ticket: u64,
) {
    {
        // Do not queue one cleanup task on every inventory tick behind a slow
        // connection. The pending ticket is retried by the next inventory pass.
        let Ok(_bearer) = line.bearer_operation_lock.try_lock() else {
            return;
        };
        let Ok(_connect) = line.cellular_ims_connect_lock.try_lock() else {
            return;
        };
        let _advance = line.cellular_ims.advance_guard().await;
        if line.cellular_ims.mm_calibration_ticket() != Some(ticket) {
            return;
        }
        crate::connectivity::modems::ims::cellular_ims::live::discard_live_for_mm_binding_change(
            &line.cellular_ims_live,
            &line.cellular_ims,
        )
        .await;
        if line.cellular_ims.mm_calibration_ticket() != Some(ticket) {
            return;
        }
        let binding = line.binding();
        modem::invalidate_sim_identity_cache(binding.qmi_device.as_deref(), binding.uim_slot);
        crate::connectivity::core::own_numbers::clear(&binding.line_id);
        if !line.cellular_ims.finish_mm_calibration(ticket) {
            return;
        }
        info!(line_id = %binding.line_id, "MM IMS binding recalibrated; next connection will reselect and verify its profile");
    }
    // Existing intent/access-policy/cooldown/profile/family controls decide
    // whether to connect. Calibration itself never enables radio or data.
    start_line_cellular_ims_restore(app.clone(), Arc::clone(line), "automatic").await;
}

/// Tear down only volatile resources for a removed line. Persisted switches are
/// deliberately untouched so the same stable line can recover after hotplug.
pub(crate) async fn suspend_line_runtime_for_hotplug(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
) {
    let binding = line.binding();
    {
        let _bearer_guard = line.bearer_operation_lock.lock().await;
        // A queued absence observation must not tear down a returned line.
        if line.binding().present {
            return;
        }
        line.data_proxy.stop().await;
        line.cellular_data.stop().await;
        let _connect_guard = line.cellular_ims_connect_lock.lock().await;
        crate::connectivity::modems::ims::cellular_ims::live::disconnect_live_for_line(
            &line.cellular_ims_live,
            &line.cellular_ims,
            code::LINE_NOT_PRESENT,
        )
        .await;
    }
    let scope = VowifiScope::for_line(Arc::clone(line));
    let _ = reset_vowifi_runtime_for_scope(app, &scope, "vowifi_line_not_present").await;
    info!(line_id = %binding.line_id, "Suspended volatile runtimes for absent line");
}

async fn stop_line_data_runtime_locked(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
) {
    let binding = line.binding();
    line.data_proxy.stop().await;
    line.cellular_data.stop().await;
    // Clean up any bearer created by an older build. It is never adopted or
    // used by the UE-only runtime.
    if binding.present && binding_has_baseband(&binding) && !binding.modem_path.trim().is_empty() {
        if let Err(error) =
            modem::disconnect_data_via_modem(app.dbus_conn.as_ref(), &binding.modem_path).await
        {
            warn!(line_id = %binding.line_id, error = %error, "Legacy host data bearer cleanup failed");
        }
    }
}

/// Prepare the UE-only native bearer allocation. The caller must hold
/// `bearer_operation_lock` through IMS activation.
async fn prepare_line_data_slot_for_cellular_ims(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    profile: &LineProfileConfig,
) -> Result<
    crate::connectivity::modems::ims::cellular_ims::data_slot::DataSlotMode,
    crate::connectivity::modems::ims::cellular_ims::CellularImsError,
> {
    use crate::connectivity::modems::ims::cellular_ims::data_slot::{
        select_data_slot_mode, DataSlotInputs,
    };

    let binding = line.binding();
    let inputs = DataSlotInputs {
        ims_endpoint_available: binding.control_device().is_some_and(|device| {
            line.ims_bearer
                .as_ref()
                .is_some_and(|transport| transport.endpoint_available(device))
        }),
        data_requested: profile.data_connection_enabled,
        // On QCA410 this is the project-created DATA6 leg; the selected device
        // transport owns the actual readiness check for every device family.
        data_endpoint_available: binding
            .control_device()
            .is_some_and(|device| line.cellular_data.endpoint_available(device)),
    };
    let mode = match select_data_slot_mode(inputs) {
        Ok(mode) => mode,
        Err(error) => {
            line.data_proxy.record_error(error.to_string()).await;
            warn!(line_id = %binding.line_id, error = %error, "VoLTE/data slot allocation failed");
            return Err(error);
        }
    };

    // An older build may have left ordinary data on qmi0. It is not a valid
    // allocation in UE-only mode and must not remain active as a hidden host
    // fallback.
    if modem::data_interface_for_modem(app.dbus_conn.as_ref(), &binding.modem_path)
        .await
        .unwrap_or(None)
        .is_some()
    {
        line.data_proxy.stop().await;
        if let Err(error) =
            modem::disconnect_data_via_modem(app.dbus_conn.as_ref(), &binding.modem_path).await
        {
            warn!(line_id = %binding.line_id, error = %error, "Legacy host data bearer cleanup failed before VoLTE");
        }
    }

    if profile.data_connection_enabled {
        let data_start_error = start_line_data_runtime_locked(app, line, None).await.err();
        let cellular_data_active = line.cellular_data.interface().await.is_some();
        if let Some(error) = data_start_error {
            line.data_proxy.record_error(error.clone()).await;
            if cellular_data_active {
                warn!(line_id = %binding.line_id, error = %error, "Native data bearer is active but its UE proxy is unavailable");
            } else {
                warn!(line_id = %binding.line_id, error = %error, "Native data bearer preparation failed");
            }
        }
    }

    info!(
        line_id = %binding.line_id,
        mode = mode.as_str(),
        allocation = mode.allocation_message(),
        "VoLTE/data slot allocation selected"
    );
    Ok(mode)
}

pub async fn set_line_data_connection_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<LineNetworkToggleRequest>,
) -> (StatusCode, Json<ApiResponse<LineNetworkControlsResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let _bearer_guard = line.bearer_operation_lock.lock().await;
    let binding = line.binding();
    let profile = app.config_manager.get_line_profile(&line_id);
    if payload.enabled && !profile.enabled {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::error("line_disabled")),
        );
    }
    if payload.enabled && profile.airplane_mode_enabled {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::error("line_airplane_mode_enabled")),
        );
    }

    if payload.enabled && !profile.data_connection_enabled {
        // Each explicit disabled -> enabled transition starts a new usage
        // session. Clear both the in-memory counters and persisted baseline
        // before accepting clients on the new listener.
        app.line_registry.reset_data_traffic(&line_id).await;
    }
    if let Err(error) = app
        .config_manager
        .set_line_data_connection_enabled(&line_id, payload.enabled)
    {
        return (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {error}"))),
        );
    }
    // Offline lines remain configurable. Persist the requested state now and
    // let the inventory reconciler apply it after this exact line reappears.
    if !binding.present {
        drop(_bearer_guard);
        return (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Saved; device offline",
                build_line_network_controls(&app, &line).await,
            )),
        );
    }
    if payload.enabled {
        if let Err(error) = start_line_data_runtime_locked(&app, &line, None).await {
            line.data_proxy.record_error(error.clone()).await;
            return (
                StatusCode::OK,
                Json(ApiResponse::error(format!("Failed: {error}"))),
            );
        }
    } else {
        stop_line_data_runtime_locked(&app, &line).await;
    }
    drop(_bearer_guard);
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_line_network_controls(&app, &line).await,
        )),
    )
}

pub async fn set_line_data_proxy_config_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(mut payload): Json<LineDataProxyConfig>,
) -> (StatusCode, Json<ApiResponse<LineNetworkControlsResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let _bearer_guard = line.bearer_operation_lock.lock().await;
    let current = app.config_manager.get_line_profile(&line_id).data_proxy;
    payload.username = payload.username.trim().to_string();
    if !payload.username.is_empty()
        && payload.password.is_empty()
        && payload.username == current.username
        && !current.password.is_empty()
    {
        // An empty password from the redacted edit form means “keep saved”.
        payload.password = current.password;
    }
    let profile = match app
        .config_manager
        .set_line_data_proxy_config(&line_id, payload)
    {
        Ok(profile) => profile,
        Err(error) => {
            return (
                StatusCode::CONFLICT,
                Json(ApiResponse::error(format!("Failed: {error}"))),
            )
        }
    };
    if profile.data_connection_enabled {
        let binding = line.binding();
        if binding.present {
            if let Err(error) = start_line_data_runtime_locked(&app, &line, None).await {
                line.data_proxy.record_error(error.clone()).await;
                return (
                    StatusCode::OK,
                    Json(ApiResponse::error(format!("Failed: {error}"))),
                );
            }
        } else {
            line.data_proxy.stop().await;
        }
    }
    drop(_bearer_guard);
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_line_network_controls(&app, &line).await,
        )),
    )
}

pub async fn set_line_roaming_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<RoamingRequest>,
) -> (StatusCode, Json<ApiResponse<LineNetworkControlsResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let _bearer_guard = line.bearer_operation_lock.lock().await;
    let profile = match app
        .config_manager
        .set_line_roaming_allowed(&line_id, payload.allowed)
    {
        Ok(profile) => profile,
        Err(error) => {
            return (
                StatusCode::CONFLICT,
                Json(ApiResponse::error(format!("Failed: {error}"))),
            )
        }
    };
    let mut data_error = None;
    if profile.data_connection_enabled {
        let binding = line.binding();
        if binding.present {
            stop_line_data_runtime_locked(&app, &line).await;
            if let Err(error) = start_line_data_runtime_locked(&app, &line, None).await {
                line.data_proxy.record_error(error.clone()).await;
                data_error = Some(error);
            }
        }
    }
    drop(_bearer_guard);
    if line.binding().present && profile.enabled && profile.cellular_ims_connection_enabled {
        let status = line.cellular_ims.status().await;
        if status.registered {
            let _bearer_guard = line.bearer_operation_lock.lock().await;
            let _guard = line.cellular_ims_connect_lock.lock().await;
            crate::connectivity::modems::ims::cellular_ims::live::disconnect_live_for_line(
                &line.cellular_ims_live,
                &line.cellular_ims,
                "line_roaming_policy_changed",
            )
            .await;
        }
        if !line.cellular_ims_retry_in_progress() {
            start_line_cellular_ims_restore(
                app.clone(),
                Arc::clone(&line),
                "roaming_policy_changed",
            )
            .await;
        }
    }
    if let Some(error) = data_error {
        return (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {error}"))),
        );
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_line_network_controls(&app, &line).await,
        )),
    )
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AirplaneIntentApply {
    SavedOffline,
    Applied,
}

/// Resolved-line control entry point, shared by the HTTP handler and isolated
/// control tests. No discovery, worker startup or VoWiFi admission in this gate.
pub(crate) async fn apply_line_airplane_intent(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    enabled: bool,
) -> Result<AirplaneIntentApply, String> {
    // Persist and apply under one gate for BOTH directions. Old boot/hotplug
    // snapshots cannot apply an older request after a newer toggle completes.
    let _bearer_guard = line.bearer_operation_lock.lock().await;
    let binding = line.binding();
    if !binding_has_baseband(&binding) {
        return Err("line_has_no_baseband".into());
    }
    app.config_manager
        .set_line_airplane_mode(&binding.line_id, enabled)?;
    if !binding.present {
        return Ok(AirplaneIntentApply::SavedOffline);
    }
    apply_line_airplane_mode_locked(app, line, enabled).await?;
    Ok(AirplaneIntentApply::Applied)
}

pub async fn set_line_airplane_mode_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<LineNetworkToggleRequest>,
) -> (StatusCode, Json<ApiResponse<LineNetworkControlsResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    match apply_line_airplane_intent(&app, &line, payload.enabled).await {
        Ok(AirplaneIntentApply::Applied) => {}
        Ok(AirplaneIntentApply::SavedOffline) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Saved; device offline",
                    build_line_network_controls(&app, &line).await,
                )),
            );
        }
        Err(error) => {
            return (
                if error == "line_has_no_baseband" {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::OK
                },
                Json(ApiResponse::error(format!("Failed: {error}"))),
            );
        }
    }
    // The intent gate has been released: VoWiFi admission can itself acquire
    // bearer/access locks, and must not be called from inside that gate.
    if payload.enabled && app.config_manager.get_line_profile(&line_id).vowifi.enabled {
        // Airplane mode only removes the 3GPP access. The connect path is
        // idempotent: it preserves a healthy non-3GPP registration and repairs
        // it only when the tunnel, operator link, or REGISTER lease is stale.
        let refresh_app = app.clone();
        let scope = VowifiScope::for_line(Arc::clone(&line));
        tokio::spawn(async move {
            let _ = connect_vowifi_on_line(
                &refresh_app,
                &scope,
                VOWIFI_MANUAL_CONNECT_ATTEMPTS,
                Duration::from_secs(VOWIFI_MANUAL_CONNECT_RETRY_DELAY_SECS),
                false,
            )
            .await;
        });
    }
    sync_line_video_capabilities(&app).await;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_line_network_controls(&app, &line).await,
        )),
    )
}

// ============ 短信功能 ============

use crate::platform::db::{Database, EsimProfileCacheEntry};

fn schedule_sms_db_maintenance(app: &AppState, deleted: usize) {
    if deleted < SMS_DB_MAINTENANCE_DELETE_THRESHOLD {
        return;
    }

    if app.sms_db_maintenance_pending.swap(true, Ordering::SeqCst) {
        info!(
            deleted,
            threshold = SMS_DB_MAINTENANCE_DELETE_THRESHOLD,
            "SMS database maintenance already scheduled"
        );
        return;
    }

    let db = Arc::clone(&app.database);
    let pending = Arc::clone(&app.sms_db_maintenance_pending);
    tokio::spawn(async move {
        info!(
            deleted,
            delay_secs = SMS_DB_MAINTENANCE_DELAY_SECS,
            "SMS database maintenance scheduled"
        );
        tokio::time::sleep(tokio::time::Duration::from_secs(
            SMS_DB_MAINTENANCE_DELAY_SECS,
        ))
        .await;

        let result = tokio::task::spawn_blocking(move || db.vacuum()).await;
        match result {
            Ok(Ok(())) => info!("SMS database maintenance completed"),
            Ok(Err(err)) => warn!(error = %err, "SMS database maintenance failed"),
            Err(err) => warn!(error = %err, "SMS database maintenance task failed"),
        }
        pending.store(false, Ordering::SeqCst);
    });
}

fn persist_vowifi_mt_deliveries(
    db: &Database,
    line_id: &str,
    outcome: &MoSmsSipOutcome,
    dedupe_enabled: bool,
) -> Vec<SmsMessage> {
    if outcome.mt_deliveries.is_empty() {
        return Vec::new();
    }

    let mut groups: std::collections::BTreeMap<String, Vec<&MtSmsDeliver>> =
        std::collections::BTreeMap::new();
    for deliver in &outcome.mt_deliveries {
        groups
            .entry(vowifi_mt_delivery_group_key(deliver))
            .or_default()
            .push(deliver);
    }

    let mut inserted_messages = Vec::new();
    for (group_key, mut parts) in groups {
        parts.sort_by_key(|part| part.segment_sequence);
        let originator = parts
            .first()
            .map(|part| part.originator.as_str())
            .unwrap_or_default();
        let reference = parts
            .first()
            .and_then(|part| part.segment_reference)
            .or_else(|| {
                parts
                    .first()
                    .map(|part| u16::from(part.rp_message_reference))
            })
            .unwrap_or_default();
        let total = parts
            .iter()
            .map(|part| part.segment_total)
            .max()
            .unwrap_or(1)
            .max(1);
        let complete = (1..=total).all(|sequence| {
            parts
                .iter()
                .any(|part| part.segment_sequence == sequence && !part.text.is_empty())
        });
        let mut api_sms_id = None;
        let mut storage_key = group_key.clone();

        if complete {
            let mut text = String::new();
            for sequence in 1..=total {
                if let Some(part) = parts.iter().find(|part| part.segment_sequence == sequence) {
                    text.push_str(&part.text);
                }
            }
            storage_key = vowifi_mt_storage_key(line_id, outcome, originator, &text);
            let storage_marker = format!("vowifi-mt:{storage_key}");
            api_sms_id = db
                .sms_id_by_pdu_for_line(line_id, &storage_marker)
                .unwrap_or(None);
            let should_insert = if api_sms_id.is_some() {
                false
            } else if !dedupe_enabled {
                true
            } else {
                let service_center_timestamp = parts
                    .first()
                    .map(|part| part.service_center_timestamp.as_str())
                    .unwrap_or_default();
                let fingerprint = crate::services::orchestrator::message_fingerprint(
                    &crate::services::orchestrator::MessageFingerprintInput {
                        service_center_timestamp,
                        originator,
                        text: &text,
                        segment_reference: None,
                        segment_sequence: 1,
                        segment_total: 1,
                    },
                );
                match db.claim_sms_dedup(line_id, &fingerprint, "vowifi_ims") {
                    Ok(claimed) => claimed,
                    Err(error) => {
                        warn!(
                            line_id,
                            error = %error,
                            "Failed to claim VoWiFi MT SMS fingerprint"
                        );
                        false
                    }
                }
            };
            if should_insert {
                let timestamp = parts
                    .first()
                    .map(|part| part.service_center_timestamp.trim())
                    .filter(|timestamp| !timestamp.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(crate::platform::db::utc_sms_now_string);
                api_sms_id = db
                    .insert_sms_at_with_transport_for_line(
                        "incoming",
                        originator,
                        &text,
                        &timestamp,
                        "received",
                        Some(&storage_marker),
                        "vowifi_ims",
                        Some(line_id),
                    )
                    .ok();
                if let Some(id) = api_sms_id {
                    inserted_messages.push(SmsMessage {
                        id,
                        direction: "incoming".to_string(),
                        phone_number: originator.to_string(),
                        content: text.clone(),
                        timestamp,
                        status: "received".to_string(),
                        pdu: Some(storage_marker.clone()),
                        transport: "vowifi_ims".to_string(),
                        line_id: Some(line_id.to_string()),
                    });
                }
            }
        }
        let short_key = &storage_key[..std::cmp::min(16, storage_key.len())];
        let mt_message_id = format!("vowifi-mt-{short_key}");
        let mt_trace_id = format!("{}-mt-{short_key}", outcome.trace_id);

        let _ = db.upsert_vowifi_sms_delivery(NewVowifiSmsDelivery {
            message_id: &mt_message_id,
            line_id,
            trace_id: &mt_trace_id,
            direction: "mobile_terminated",
            state: if complete { "received" } else { "submitted" },
            sip_state: "accepted",
            rpdu_ack: "acked",
            delivery_reported: complete,
            failure_cause: None,
            retry_count: 0,
            api_sms_id,
        });

        for part in parts {
            let _ = db.upsert_vowifi_sms_part(NewVowifiSmsPart {
                line_id,
                message_id: &mt_message_id,
                reference: i64::from(reference),
                sequence: i64::from(part.segment_sequence),
                total: i64::from(total),
                received: true,
            });
        }
    }

    inserted_messages
}

fn spawn_vowifi_sms_followup_persist(
    app: AppState,
    line_id: String,
    mut followup: tokio::sync::mpsc::UnboundedReceiver<
        crate::connectivity::modems::ims::vowifi::live::LiveSmsFollowupFrame,
    >,
) {
    tokio::spawn(async move {
        while let Some(frame) = followup.recv().await {
            let dedupe_enabled = app
                .config_manager
                .get_line_sms_path_policy(&line_id)
                .dedupe_enabled;
            let mt_messages = persist_vowifi_mt_deliveries(
                &app.database,
                &line_id,
                &frame.outcome,
                dedupe_enabled,
            );
            let mt_complete_count = vowifi_mt_complete_group_count(&frame.outcome);
            if !frame.outcome.mt_deliveries.is_empty() || mt_complete_count > 0 {
                info!(
                    trace_id = frame.outcome.trace_id.as_str(),
                    message_id = frame.outcome.message_id.as_str(),
                    mt_received_count = frame.outcome.mt_deliveries.len(),
                    mt_complete_count,
                    mt_inserted_count = mt_messages.len(),
                    "VoWiFi SMS follow-up deliveries persisted"
                );
            }
            for sms in mt_messages {
                publish_sms_to_trunk(&app, &sms).await;
                let notification_sender = Arc::clone(&app.notification_sender);
                tokio::spawn(async move {
                    let _ = notification_sender.forward_sms(&sms).await;
                });
            }
        }
    });
}

fn ensure_vowifi_mt_listener(app: &AppState, scope: &VowifiScope) {
    if !scope.line.begin_vowifi_sms_listener() {
        return;
    }
    let app = app.clone();
    let line = Arc::clone(&scope.line);
    let line_id = scope.line_id().to_string();
    let mut receiver =
        crate::connectivity::modems::ims::vowifi::operator::subscribe_mt_sms_for_line(&line_id);
    tokio::spawn(async move {
        let mut multipart =
            std::collections::BTreeMap::<String, (Instant, Vec<MtSmsDeliver>)>::new();
        loop {
            let deliver = match receiver.recv().await {
                Ok(deliver) => deliver,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    warn!(line_id, skipped, "VoWiFi MT SMS listener lagged");
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            multipart
                .retain(|_, (received_at, _)| received_at.elapsed() < Duration::from_secs(86_400));
            let group_key = vowifi_mt_delivery_group_key(&deliver);
            let deliveries = {
                let (_, deliveries) = multipart
                    .entry(group_key.clone())
                    .or_insert_with(|| (Instant::now(), Vec::new()));
                if let Some(existing) = deliveries.iter_mut().find(|existing| {
                    existing.segment_sequence == deliver.segment_sequence
                        && existing.segment_reference == deliver.segment_reference
                }) {
                    *existing = deliver;
                } else {
                    deliveries.push(deliver);
                }
                deliveries.clone()
            };
            let outcome = MoSmsSipOutcome {
                trace_id: format!("vowifi-passive-mt-trace-{group_key}"),
                message_id: format!("vowifi-passive-mt-{group_key}"),
                sip_status: 200,
                rpdu_ack: crate::connectivity::modems::ims::vowifi::sms::RpduAckState::Acked,
                delivery_state:
                    crate::connectivity::modems::ims::vowifi::sms::SmsDeliveryState::Delivered,
                failure_cause: None,
                mt_deliveries: deliveries,
            };
            let complete = vowifi_mt_complete_group_count(&outcome) > 0;
            let dedupe_enabled = app
                .config_manager
                .get_line_sms_path_policy(&line_id)
                .dedupe_enabled;
            let inserted =
                persist_vowifi_mt_deliveries(&app.database, &line_id, &outcome, dedupe_enabled);
            for sms in inserted {
                publish_sms_to_trunk(&app, &sms).await;
                let notification_sender = Arc::clone(&app.notification_sender);
                tokio::spawn(async move {
                    let _ = notification_sender.forward_sms(&sms).await;
                });
            }
            if complete {
                multipart.remove(&group_key);
            }
        }
        line.finish_vowifi_sms_listener();
    });
}
fn vowifi_mt_complete_group_count(outcome: &MoSmsSipOutcome) -> usize {
    let mut groups: std::collections::BTreeMap<String, Vec<&MtSmsDeliver>> =
        std::collections::BTreeMap::new();
    for deliver in &outcome.mt_deliveries {
        groups
            .entry(vowifi_mt_delivery_group_key(deliver))
            .or_default()
            .push(deliver);
    }

    groups
        .values()
        .filter(|parts| {
            let total = parts
                .iter()
                .map(|part| part.segment_total)
                .max()
                .unwrap_or(1)
                .max(1);
            (1..=total).all(|sequence| {
                parts
                    .iter()
                    .any(|part| part.segment_sequence == sequence && !part.text.is_empty())
            })
        })
        .count()
}

fn vowifi_mt_delivery_group_key(deliver: &MtSmsDeliver) -> String {
    let logical_part = if let Some(reference) = deliver.segment_reference {
        format!("segment:{reference:04x}:{}", deliver.segment_total)
    } else {
        let text_hash = format!("{:x}", md5::compute(deliver.text.as_bytes()));
        format!("single:{}:{text_hash}", deliver.service_center_timestamp)
    };
    let material = format!("{}|{}", deliver.originator, logical_part);
    format!("{:x}", md5::compute(material.as_bytes()))
}

fn vowifi_mt_storage_key(
    line_id: &str,
    outcome: &MoSmsSipOutcome,
    originator: &str,
    text: &str,
) -> String {
    let text_hash = format!("{:x}", md5::compute(text.as_bytes()));
    let material = format!("{line_id}|{}|{originator}|{text_hash}", outcome.message_id);
    format!("{:x}", md5::compute(material.as_bytes()))
}

fn new_vowifi_switch_token(reason: &str) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    format!("{reason}-{millis:x}")
}

// This is a persistence boundary whose fields intentionally mirror one restore
// snapshot. Named arguments are supplied from a small set of local call sites.
#[allow(clippy::too_many_arguments)]
fn persist_vowifi_restore_phase(
    app: &AppState,
    line_id: &str,
    switch_token: &str,
    switch_phase: &'static str,
    phase_started_at: Instant,
    identity_ready: bool,
    sim_auth_ready: bool,
    degraded_reason: Option<&str>,
    retry_count: u8,
) {
    if let Err(err) =
        app.database
            .upsert_vowifi_esim_restore(crate::platform::db::NewVowifiEsimRestore {
                line_id,
                switch_token: Some(switch_token),
                switch_phase: Some(switch_phase),
                phase_ms: Some(phase_started_at.elapsed().as_millis().min(i64::MAX as u128) as i64),
                identity_ready,
                sim_auth_ready,
                degraded_reason,
                retry_count: i64::from(retry_count),
            })
    {
        warn!(error = %err, "Failed to persist VoWiFi eSIM restore phase");
    }
}

/// POST /api/modem/lines/{line_id}/ussd
pub async fn start_ussd_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<UssdRequest>,
) -> impl IntoResponse {
    let (line_id, modem_path) = match resolve_ussd_line(&app, &line_id).await {
        Ok(value) => value,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<UssdResponse>::error(format!(
                    "Failed to start USSD/USSI: {reason}"
                ))),
            )
        }
    };
    match ussd::start(app.dbus_conn.as_ref(), &line_id, &modem_path, &payload.code).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "USSD/USSI completed",
                data,
            )),
        ),
        Err(reason) => (
            StatusCode::OK,
            Json(ApiResponse::<UssdResponse>::error(format!(
                "Failed to start USSD/USSI: {reason}"
            ))),
        ),
    }
}

/// POST /api/modem/lines/{line_id}/ussd/{session_id}/continue
pub async fn continue_ussd_handler(
    State(app): State<AppState>,
    Path((line_id, session_id)): Path<(String, String)>,
    Json(payload): Json<UssdContinueRequest>,
) -> impl IntoResponse {
    let (line_id, modem_path) = match resolve_ussd_line(&app, &line_id).await {
        Ok(value) => value,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<UssdResponse>::error(format!(
                    "Failed to continue USSD/USSI: {reason}"
                ))),
            )
        }
    };
    match ussd::continue_session(
        app.dbus_conn.as_ref(),
        &line_id,
        &modem_path,
        &session_id,
        &payload.input,
    )
    .await
    {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "USSD/USSI continued",
                data,
            )),
        ),
        Err(reason) => (
            StatusCode::OK,
            Json(ApiResponse::<UssdResponse>::error(format!(
                "Failed to continue USSD/USSI: {reason}"
            ))),
        ),
    }
}

/// POST /api/modem/lines/{line_id}/ussd/{session_id}/cancel
pub async fn cancel_ussd_handler(
    State(app): State<AppState>,
    Path((line_id, session_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let (line_id, modem_path) = match resolve_ussd_line(&app, &line_id).await {
        Ok(value) => value,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<UssdResponse>::error(format!(
                    "Failed to cancel USSD/USSI: {reason}"
                ))),
            )
        }
    };
    match ussd::cancel_session(app.dbus_conn.as_ref(), &line_id, &modem_path, &session_id).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "USSD/USSI cancelled",
                data,
            )),
        ),
        Err(reason) => (
            StatusCode::OK,
            Json(ApiResponse::<UssdResponse>::error(format!(
                "Failed to cancel USSD/USSI: {reason}"
            ))),
        ),
    }
}

pub async fn send_sms_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<SendSmsRequest>,
) -> impl IntoResponse {
    if crate::connectivity::app_voice::providers::jegotrip::account_store::valid_line_id(&line_id) {
        return (StatusCode::NOT_IMPLEMENTED, Json(ApiResponse::<serde_json::Value>::error("app_account_outbound_unsupported")));
    }
    let line_id = match resolve_sms_line_id(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(format!(
                    "Failed to send SMS: {reason}"
                ))),
            )
        }
    };
    match send_sms_on_line(&app, &line_id, &payload.phone_number, &payload.content).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("SMS sent", data)),
        ),
        Err(reason) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed to send SMS: {reason}"
            ))),
        ),
    }
}

/// Send through the selected line's configured access policy. Automation and
/// the interactive API share this path so reader-backed lines use VoWiFi
/// instead of accidentally requiring a ModemManager SMS interface.
pub(crate) async fn send_sms_on_line(
    app: &AppState,
    line_id: &str,
    phone_number: &str,
    content: &str,
) -> Result<serde_json::Value, String> {
    send_sms_on_line_with_origin(
        app,
        line_id,
        phone_number,
        content,
        crate::services::orchestrator::sms_router::SmsSendOrigin::Local,
    )
    .await
}

/// Keep the request's origin, not just a stale snapshot of its cost switch.
pub(crate) async fn send_sms_on_line_from_trunk(
    app: &AppState,
    line_id: &str,
    phone_number: &str,
    content: &str,
) -> Result<serde_json::Value, String> {
    send_sms_on_line_with_origin(
        app,
        line_id,
        phone_number,
        content,
        crate::services::orchestrator::sms_router::SmsSendOrigin::Trunk,
    )
    .await
}

fn check_sms_send_cost_guard(
    app: &AppState,
    line_id: &str,
    path: AccessPathKind,
    guard: crate::services::orchestrator::sms_router::SmsSendGuard,
) -> Result<(), String> {
    let profile = app.config_manager.get_line_profile(line_id);
    if guard.allows(path, &profile.sms_path, profile.trunk.vowifi_only) {
        Ok(())
    } else {
        Err("sms_vowifi_only_required".to_string())
    }
}

async fn send_sms_on_line_with_origin(
    app: &AppState,
    line_id: &str,
    phone_number: &str,
    content: &str,
    origin: crate::services::orchestrator::sms_router::SmsSendOrigin,
) -> Result<serde_json::Value, String> {
    // App-account reception does not authorize 3GPP/CS fallback or paid sends,
    // including automation and trunk callers which do not use the HTTP handler.
    if crate::connectivity::app_voice::providers::jegotrip::account_store::valid_line_id(line_id) {
        return Err("app_account_outbound_unsupported".to_owned());
    }
    let payload = SendSmsRequest {
        phone_number: phone_number.to_string(),
        content: content.to_string(),
    };
    // Sending uses the configured VoWiFi -> VoLTE -> CS order unless this line
    // explicitly requires VoWiFi-only delivery.
    let scope = match VowifiScope::resolve(&app, &line_id).await {
        Ok(scope) => scope,
        Err(reason) => return Err(reason),
    };
    let profile = app.config_manager.get_line_profile(scope.line_id());
    let policy = &profile.sms_path;
    let guard = crate::services::orchestrator::sms_router::SmsSendGuard::new(
        policy,
        profile.trunk.vowifi_only,
        origin,
    );
    let mut failures = Vec::new();
    let paths: Vec<AccessPathKind> = policy
        .enabled_layers()
        .filter(|path| guard.allows(*path, policy, profile.trunk.vowifi_only))
        .collect();
    for path in paths {
        if let Err(reason) = check_sms_send_cost_guard(app, &line_id, path, guard) {
            failures.push(reason);
            break;
        }
        let result = match path {
            AccessPathKind::Vowifi => send_sms_over_vowifi_path(&app, &scope, &payload).await,
            AccessPathKind::CellularIms => {
                send_sms_over_cellular_ims_path(&app, &line_id, &payload, guard).await
            }
            AccessPathKind::Cs => send_sms_over_cs_path(&app, &line_id, &payload, guard).await,
        };
        match result {
            Ok(data) => {
                return Ok(data);
            }
            Err(reason) => {
                failures.push(format!("{}:{reason}", path.as_str()));
                warn!(path = path.as_str(), reason = %reason, "SMS send path failed");
            }
        }
    }
    if let Err(reason) =
        check_sms_send_cost_guard(app, &line_id, AccessPathKind::CellularIms, guard)
    {
        if !failures.contains(&reason) {
            failures.push(reason);
        }
    }
    let detail = if failures.is_empty() {
        "no enabled SMS path".to_string()
    } else {
        failures.join("; ")
    };
    Err(detail)
}

pub(crate) async fn publish_sms_to_trunk(app: &AppState, sms: &crate::platform::db::SmsMessage) {
    if sms.direction != "incoming" {
        return;
    }
    let Some(line_id) = sms.line_id.as_deref() else {
        return;
    };
    let Some(line) = app.line_registry.get(line_id).await else {
        return;
    };
    // Cost switches restrict outgoing SMS and voice, not receipt of an
    // already-delivered SMS. Both IMS paths retain the shared dedup pipeline.
    let profile = app.config_manager.get_line_profile(line_id);
    line.trunk
        .operator_link()
        .send_sms_delivery(crate::services::trunk::operator::SmsDelivery {
            from: sms.phone_number.clone(),
            to: profile.trunk.incoming_binding.clone(),
            body: sms.content.clone(),
        });
}

async fn send_sms_over_vowifi_path(
    app: &AppState,
    scope: &VowifiScope,
    payload: &SendSmsRequest,
) -> Result<serde_json::Value, String> {
    if !app
        .config_manager
        .get_line_profile(scope.line_id())
        .vowifi
        .enabled
    {
        return Err("disabled".to_string());
    }
    let mut ready = scope.runtime().snapshot().await.readiness().sms_ready;
    if !ready {
        // Airplane-mode SMS must use the same cross-access gate too; the
        // universal connect path already preserves the radio-off preference.
        ready = connect_vowifi_on_line(
            app,
            scope,
            VOWIFI_MANUAL_CONNECT_ATTEMPTS,
            Duration::from_secs(VOWIFI_MANUAL_CONNECT_RETRY_DELAY_SECS),
            false,
        )
        .await
        .readiness
        .sms_ready;
    }
    if !ready {
        return Err("sms_ready_not_reached".to_string());
    }
    let send_result = send_live_sms_over_ims_for_line(
        scope.line_id(),
        &payload.phone_number,
        &payload.content,
        scope.runtime().access_network(),
    )
    .await
    .map_err(|error| error.reason)?;
    let outcome = send_result.outcome;
    let api_sms_id = app
        .database
        .insert_sms_with_transport_for_line(
            "outgoing",
            &payload.phone_number,
            &payload.content,
            outcome.api_status(),
            None,
            "vowifi_ims",
            Some(scope.line_id()),
        )
        .ok();
    let _ = app
        .database
        .upsert_vowifi_sms_delivery(NewVowifiSmsDelivery {
            message_id: &outcome.message_id,
            line_id: scope.line_id(),
            trace_id: &outcome.trace_id,
            direction: "mobile_originated",
            state: outcome.delivery_state.as_str(),
            sip_state: if (200..300).contains(&outcome.sip_status) {
                "accepted"
            } else {
                "rejected"
            },
            rpdu_ack: outcome.rpdu_ack.as_str(),
            delivery_reported: false,
            failure_cause: outcome.failure_cause.as_deref(),
            retry_count: 0,
            api_sms_id,
        });
    spawn_vowifi_sms_followup_persist(
        app.clone(),
        scope.line_id().to_string(),
        send_result.followup,
    );
    Ok(json!({
        "path": "vowifi_ims",
        "transport": "vowifi_ims",
        "message_id": outcome.message_id,
        "trace_id": outcome.trace_id,
        "delivery_state": outcome.delivery_state.as_str(),
        "rpdu_ack": outcome.rpdu_ack.as_str(),
        "mt_followup": "background",
        "line_id": scope.line_id(),
    }))
}

async fn send_sms_over_cellular_ims_path(
    app: &AppState,
    line_id: &str,
    payload: &SendSmsRequest,
    guard: crate::services::orchestrator::sms_router::SmsSendGuard,
) -> Result<serde_json::Value, String> {
    check_sms_send_cost_guard(app, line_id, AccessPathKind::CellularIms, guard)?;
    let _ = app.line_registry.refresh().await;
    let line = app
        .line_registry
        .get(line_id)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    let binding = line.binding();
    if !binding.present {
        return Err("line_not_present".to_string());
    }
    let profile = app.config_manager.get_line_profile(line_id);
    if !profile.enabled || !profile.cellular_ims_connection_enabled {
        return Err(code::LINE_CELLULAR_IMS_CONNECTION_DISABLED.to_string());
    }
    if !line.cellular_ims.status().await.registered {
        if !line.begin_cellular_ims_retry() {
            return Err(code::PROFILE_RESTORE_IN_PROGRESS.to_string());
        }
        let retry_max = profile.cellular_ims_profile_selection.attempts.len() as u32;
        line.cellular_ims
            .update(|state| {
                state.recovery_state =
                    crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::Connecting;
                state.recovery_source = Some("sms".to_string());
                state.retry_attempt = 0;
                state.retry_max = retry_max;
                state.manual_retry_available = false;
                state.next_retry_at = None;
                state.last_error = None;
            })
            .await;
        let generation = line.cellular_ims.generation();
        run_line_cellular_ims_restore_batch(app, &line, "sms", generation).await;
        line.finish_cellular_ims_retry();
        let status = line.cellular_ims.status().await;
        if !status.registered {
            return Err(status
                .last_error
                .unwrap_or_else(|| code::PROFILE_ATTEMPTS_EXHAUSTED.to_string()));
        }
    }
    let sim =
        get_sim_info_for_modem_with_cache(&app.dbus_conn, &binding.modem_path, Some(&app.database))
            .await
            .map_err(|error| error.to_string())?;
    // Registration/SIM reads can take time. Do not use an earlier permissive
    // snapshot if the user enabled VoWiFi-only during that preparation.
    check_sms_send_cost_guard(app, line_id, AccessPathKind::CellularIms, guard)?;
    let result = crate::connectivity::modems::ims::cellular_ims::live::send_live_sms_for_line(
        &line.cellular_ims_live,
        &line.cellular_ims,
        &payload.phone_number,
        &payload.content,
        &sim.sms_center,
    )
    .await
    .map_err(|error| error.to_string())?;
    app.database
        .insert_sms_with_transport_for_line(
            "outgoing",
            &payload.phone_number,
            &payload.content,
            "sent",
            None,
            "cellular_ims",
            Some(line_id),
        )
        .map_err(|error| error.to_string())?;
    Ok(json!({
            "path": "cellular_ims",
            "transport": "cellular_ims",
            "line_id": line_id,
            "message_id": result.message_id,
            "trace_id": result.trace_id,
            "part_count": result.part_count,
            "sip_statuses": result.sip_statuses,
    }))
}

async fn send_sms_over_cs_path(
    app: &AppState,
    line_id: &str,
    payload: &SendSmsRequest,
    guard: crate::services::orchestrator::sms_router::SmsSendGuard,
) -> Result<serde_json::Value, String> {
    let line = app
        .line_registry
        .get(line_id)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    let binding = line.binding();
    if !binding.present {
        return Err("line_not_present".to_string());
    }
    if !binding_has_baseband(&binding) || binding.modem_path.trim().is_empty() {
        return Err("line_has_no_baseband".to_string());
    }
    check_sms_send_cost_guard(app, line_id, AccessPathKind::Cs, guard)?;
    if crate::hardware::cellular::backends::is_native_selector(&binding.modem_path) {
        if !app.config_manager.get_line_profile(line_id).enabled {
            return Err("line_disabled".into());
        }
        let device = crate::hardware::cellular::backends::native_device(&binding.modem_path)
            .map_err(|error| error.to_string())?;
        if device.spec.line_id() != line_id {
            return Err("native_sms_line_scope_mismatch".into());
        }
        let result = device
            .send_sms_persisted(
                app.database.as_ref().clone(),
                &payload.phone_number,
                &payload.content,
            )
            .await
            .map_err(|error| error.to_string())?;
        // An uncertain multipart send is not an invitation to resend/fallback.
        // Its pending DB row and submitted prefix remain available for diagnosis.
        return Ok(json!({
            "path": result.path, "transport": "modem", "line_id": line_id,
            "sms_id": result.sms_id, "part_count": result.part_count,
            "submitted_parts": result.submitted_parts,
            "submission_state": if result.confirmed { "sent" } else { "unconfirmed" },
        }));
    }
    let path = send_sms_via_modem(
        &app.dbus_conn,
        &binding.modem_path,
        &payload.phone_number,
        &payload.content,
    )
    .await
    .map_err(|error| error.to_string())?;
    app.database
        .insert_sms_with_transport_for_line(
            "outgoing",
            &payload.phone_number,
            &payload.content,
            "sent",
            None,
            "modem",
            Some(line_id),
        )
        .map_err(|error| error.to_string())?;
    Ok(json!({ "path": path, "transport": "modem", "line_id": line_id }))
}

async fn ensure_vowifi_voice_ready(app: &AppState, line_id: &str) -> Result<(), String> {
    let scope = VowifiScope::resolve(app, line_id).await?;
    if !scope.is_present() {
        return Err("line_not_present".to_string());
    }
    if !app.config_manager.get_line_profile(scope.line_id()).enabled {
        return Err("line_disabled".to_string());
    }
    if !app
        .config_manager
        .get_line_profile(scope.line_id())
        .vowifi
        .enabled
    {
        return Err("vowifi_voice_disabled".to_string());
    }
    let mut voice_ready = scope.runtime().snapshot().await.readiness().voice_ready;
    if !voice_ready {
        voice_ready = connect_vowifi_on_line(
            app,
            &scope,
            VOWIFI_MANUAL_CONNECT_ATTEMPTS,
            Duration::from_secs(VOWIFI_MANUAL_CONNECT_RETRY_DELAY_SECS),
            false,
        )
        .await
        .readiness
        .voice_ready;
    }
    if !voice_ready {
        return Err("vowifi_voice_ready_not_reached".to_string());
    }
    Ok(())
}

/// Start an outgoing call through the per-line IMS router. `force_vowifi` is
/// used only by the explicit VoWiFi endpoint; automation and the normal line
/// endpoint let the configured router choose VoWiFi before VoLTE.
async fn start_routed_ims_voice_call(
    app: &AppState,
    requested_line_id: &str,
    phone_number: &str,
    force_vowifi: bool,
    expected: Option<(&ModemBinding, u64)>,
    cancelled: Option<Arc<std::sync::atomic::AtomicBool>>,
) -> Result<(String, String, &'static str), String> {
    let (line_id, _) = resolve_call_line(app, requested_line_id).await?;
    let line = app
        .line_registry
        .get(&line_id)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    let (expected, generation) = expected
        .map(|(binding, generation)| (binding.clone(), generation))
        .unwrap_or_else(|| (line.binding(), line.cellular_ims.generation()));
    if !same_voice_binding(&expected, &line.binding())
        || generation != line.cellular_ims.generation()
    {
        return Err("voice_call_binding_changed".into());
    }
    ensure_ims_voice_listener(app, &line);
    let profile = app.config_manager.get_line_profile(&line_id);
    if force_vowifi && !profile.vowifi.enabled {
        return Err("vowifi_voice_disabled".to_string());
    }

    let cellular_ims = line.cellular_ims_live.live_xcap_access().await;
    let mut vowifi = live_xcap_access_for_line(&line_id).await;
    if profile.vowifi.enabled && vowifi.is_none() && (force_vowifi || cellular_ims.is_none()) {
        match ensure_vowifi_voice_ready(app, &line_id).await {
            Ok(()) => vowifi = live_xcap_access_for_line(&line_id).await,
            Err(error) if force_vowifi => return Err(error),
            Err(error) => tracing::debug!(
                line_id,
                %error,
                "VoWiFi was not ready for normal call routing"
            ),
        }
    }
    let has_vowifi = vowifi.is_some();
    let local_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    let call_id = format!("{}@simadmin", crate::services::trunk::sip::token(16));
    let mut plan = crate::services::trunk::access_router::VoiceCallPlan::new(
        call_id,
        "simadmin",
        phone_number,
        local_ip,
    );
    if let Some(context) = vowifi {
        plan = plan.with_offer(
            AccessPathKind::Vowifi,
            local_voice_media_offer(context.profile, local_ip),
        );
    }
    if !force_vowifi {
        if let Some(context) = cellular_ims {
            plan = plan.with_offer(
                AccessPathKind::CellularIms,
                local_voice_media_offer(context.profile, local_ip),
            );
        }
    }
    if force_vowifi && !has_vowifi {
        return Err("vowifi_voice_ready_not_reached".to_string());
    }
    let scoped_line = Arc::downgrade(&line);
    let config = Arc::clone(&app.config_manager);
    plan = plan.with_admission(
        Arc::new(move || {
            let Some(scoped_line) = scoped_line.upgrade() else {
                return false;
            };
            let profile = config.get_line_profile(&expected.line_id);
            profile.enabled
                && !cancelled
                    .as_ref()
                    .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
                && same_voice_binding(&expected, &scoped_line.binding())
                && generation == scoped_line.cellular_ims.generation()
        }),
        profile.trunk.vowifi_only,
        profile.trunk.allow_home_cellular_calls,
    );
    let queued = line
        .voice_access
        .start_call(plan)
        .await
        .map_err(|error| error.to_string())?;
    let path = ims_call_path(&line_id, &queued.call_id);
    Ok((line_id, path, queued.access.transport_tag()))
}

/// POST /api/vowifi/lines/{line_id}/voice/call
///
/// Places a VoWiFi voice call over IMS. Requires the VoWiFi feature to be
/// enabled and the runtime to have reached `voice_ready`. Unlike SMS, there is
/// no modem fallback wired here yet: the carrier (AT + USB-Audio) leg is a
/// reserved interface and is not exposed until a media backend is attached.
pub async fn place_call_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<PlaceCallRequest>,
) -> impl IntoResponse {
    let resolved_line_id = line_id.trim().to_string();
    match start_routed_ims_voice_call(
        &app,
        &resolved_line_id,
        &payload.phone_number,
        true,
        None,
        None,
    )
    .await
    {
        Ok((line_id, path, transport)) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Call placed",
                json!({
                    "transport": transport,
                    "line_id": line_id,
                    "path": path,
                    "media_followup": "operator_link",
                }),
            )),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed to place call over IMS: {}",
                err
            ))),
        ),
    }
}

/// GET /api/sms/list
pub async fn get_sms_channels_handler(
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<Vec<SmsChannelResponse>>>) {
    let _ = app.line_registry.refresh().await;
    let mut channels = Vec::new();
    for line in app.line_registry.all().await {
        let modem = line.binding();
        channels.push(SmsChannelResponse {
            id: modem.line_id.clone(),
            kind: "modem_line".to_string(),
            label: format!("{} · 卡槽 {}", modem.slot_label, modem.uim_slot),
            available: modem.present,
            incoming_ready: None,
            outbound_authorized: None,
            uim_slot: modem.uim_slot,
            line_id: Some(modem.line_id),
            slot_id: None,
            iccid: (!modem.sim_iccid.trim().is_empty()).then_some(modem.sim_iccid),
            operator_id: (!modem.operator_id.trim().is_empty()).then_some(modem.operator_id),
        });
    }
    let accounts = match app.database.with_conn(crate::connectivity::app_voice::providers::jegotrip::account_store::list) {
        Ok(accounts) => accounts,
        Err(code) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiResponse::error(code))),
    };
    for account in accounts {
        let receiving = app.app_accounts.messaging_availability(&account.line_id)
            == crate::connectivity::app_voice::registry::ProviderAvailability::Available;
        channels.push(SmsChannelResponse {
            id: account.line_id.clone(), kind: "app_account".to_owned(),
            label: "无忧行 · 应用账号".to_owned(), available: receiving,
            incoming_ready: Some(receiving), outbound_authorized: Some(false),
            line_id: Some(account.line_id), ..Default::default()
        });
    }
    if app.database.has_unassigned_sms().unwrap_or(false) {
        channels.push(SmsChannelResponse {
            id: "unassigned".to_string(),
            kind: "unassigned".to_string(),
            label: "历史未归属短信".to_string(),
            available: true,
            ..Default::default()
        });
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", channels)),
    )
}

fn sms_channel_filter(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

pub async fn get_sms_list_handler(
    State(db): State<Arc<Database>>,
    Query(params): Query<SmsListRequest>,
) -> (StatusCode, Json<ApiResponse<SmsListResponse>>) {
    let limit = if params.limit > 0 { params.limit } else { 50 };
    let offset = if params.offset >= 0 { params.offset } else { 0 };
    let direction = params
        .direction
        .as_deref()
        .filter(|value| matches!(*value, "incoming" | "outgoing"));

    let channel_id = sms_channel_filter(params.channel_id.as_deref());
    match db.get_sms_messages_for_channel(limit, offset, direction, channel_id) {
        Ok(messages) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Success",
                SmsListResponse { messages },
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<SmsListResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// GET /api/sms/conversation
pub async fn get_sms_conversation_handler(
    State(db): State<Arc<Database>>,
    Query(params): Query<SmsConversationRequest>,
) -> (StatusCode, Json<ApiResponse<SmsListResponse>>) {
    let limit = if params.limit > 0 { params.limit } else { 50 };
    let channel_id = sms_channel_filter(params.channel_id.as_deref());
    match db.get_sms_conversation_for_channel(&params.phone_number, limit, channel_id) {
        Ok(messages) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Success",
                SmsListResponse { messages },
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<SmsListResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// GET /api/sms/stats
pub async fn get_sms_stats_handler(
    State(db): State<Arc<Database>>,
    Query(params): Query<SmsStatsRequest>,
) -> (StatusCode, Json<ApiResponse<SmsStatsResponse>>) {
    match db.get_sms_stats_for_channel(sms_channel_filter(params.channel_id.as_deref())) {
        Ok(stats) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", stats)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<SmsStatsResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// POST /api/sms/clear
pub async fn clear_sms_handler(
    State(app): State<AppState>,
    Query(params): Query<SmsMutationRequest>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let Some(channel_id) = sms_channel_filter(Some(&params.channel_id)) else {
        return (
            StatusCode::OK,
            Json(ApiResponse::error("channel_id is required")),
        );
    };

    match app.database.clear_sms_for_channel(channel_id) {
        Ok(deleted) => {
            schedule_sms_db_maintenance(&app, deleted);
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "SMS channel cleared",
                    json!({ "deleted": deleted }),
                )),
            )
        }
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", e))),
        ),
    }
}

/// DELETE /api/sms/message/{id}
pub async fn delete_sms_message_handler(
    State(db): State<Arc<Database>>,
    Path(id): Path<i64>,
    Query(params): Query<SmsMutationRequest>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let Some(channel_id) = sms_channel_filter(Some(&params.channel_id)) else {
        return (
            StatusCode::OK,
            Json(ApiResponse::error("channel_id is required")),
        );
    };

    match db.delete_sms_for_channel(id, channel_id) {
        Ok(deleted) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "SMS deleted",
                json!({ "deleted": deleted }),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", e))),
        ),
    }
}

/// DELETE /api/sms/conversation/{phone_number}
pub async fn delete_sms_conversation_handler(
    State(app): State<AppState>,
    Path(phone_number): Path<String>,
    Query(params): Query<SmsMutationRequest>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let Some(channel_id) = sms_channel_filter(Some(&params.channel_id)) else {
        return (
            StatusCode::OK,
            Json(ApiResponse::error("channel_id is required")),
        );
    };

    match app
        .database
        .delete_sms_conversation_for_channel(&phone_number, channel_id)
    {
        Ok(deleted) => {
            schedule_sms_db_maintenance(&app, deleted);
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "SMS conversation deleted",
                    json!({ "deleted": deleted }),
                )),
            )
        }
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", e))),
        ),
    }
}

/// POST /api/sms/batch-delete
pub async fn delete_sms_batch_handler(
    State(app): State<AppState>,
    Json(payload): Json<SmsBatchDeleteRequest>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    if payload.ids.is_empty() && payload.phone_numbers.is_empty() {
        return (StatusCode::OK, Json(ApiResponse::error("No SMS selected")));
    }
    let Some(channel_id) = sms_channel_filter(Some(&payload.channel_id)) else {
        return (
            StatusCode::OK,
            Json(ApiResponse::error("channel_id is required")),
        );
    };

    match app.database.delete_sms_batch_for_channel(
        &payload.ids,
        &payload.phone_numbers,
        channel_id,
    ) {
        Ok(deleted) => {
            schedule_sms_db_maintenance(&app, deleted);
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "SMS batch deleted",
                    json!({ "deleted": deleted }),
                )),
            )
        }
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", e))),
        ),
    }
}

// ============ 系统信息 ============

// 读取温度传感器数据
// ============ 电话功能 ============

async fn track_call_start(
    app: &AppState,
    line_id: &str,
    path: &str,
    direction: &str,
    phone_number: &str,
    answered: bool,
) {
    let mut active = app.active_calls.lock().await;
    if let Some(record) = active.get_mut(path) {
        if record.direction == "unknown" && direction != "unknown" {
            record.direction = direction.to_string();
        }
        if answered {
            record.answered = true;
            if record.answered_at.is_none() {
                record.answered_at = Some(std::time::Instant::now());
            }
        }
        if !phone_number.trim().is_empty() {
            record.phone_number = phone_number.to_string();
        }
        record.state = if answered {
            "active".to_string()
        } else if direction == "incoming" {
            "incoming".to_string()
        } else {
            "dialing".to_string()
        };
        record.missing_polls = 0;
        return;
    }
    if let Ok(id) = app
        .database
        .insert_call(Some(line_id), direction, phone_number, answered)
    {
        active.insert(
            path.to_string(),
            crate::state::ActiveCallRecord {
                id,
                line_id: line_id.to_string(),
                direction: direction.to_string(),
                phone_number: phone_number.to_string(),
                state: if answered {
                    "active".to_string()
                } else if direction == "incoming" {
                    "incoming".to_string()
                } else {
                    "dialing".to_string()
                },
                answered_at: answered.then(std::time::Instant::now),
                answered,
                missing_polls: 0,
                media_offer: None,
            },
        );
    }
}

async fn mark_tracked_call_answered(app: &AppState, path: &str) {
    let mut active = app.active_calls.lock().await;
    if let Some(record) = active.get_mut(path) {
        record.answered = true;
        record.state = "active".to_string();
        if record.answered_at.is_none() {
            record.answered_at = Some(std::time::Instant::now());
        }
        record.missing_polls = 0;
    }
}

fn call_poll_marks_finished(record: &mut crate::state::ActiveCallRecord, observed: bool) -> bool {
    if observed {
        record.missing_polls = 0;
        return false;
    }
    record.missing_polls = record.missing_polls.saturating_add(1);
    record.missing_polls >= CALL_END_MISSING_POLLS
}

async fn finish_tracked_call(
    app: &AppState,
    path: &str,
    answered_now: bool,
) -> Option<crate::platform::db::CallRecord> {
    let record = {
        let mut active = app.active_calls.lock().await;
        active.remove(path)
    };
    if let Some(mut record) = record {
        if answered_now && record.answered_at.is_none() {
            record.answered_at = Some(std::time::Instant::now());
        }
        let duration = record
            .answered_at
            .map(|at| at.elapsed().as_secs() as i64)
            .unwrap_or(0);
        let answered = record.answered || answered_now;
        let result = if record.direction == "incoming" && !answered {
            app.database.mark_call_missed(record.id)
        } else {
            app.database.update_call_end(record.id, duration, answered)
        };
        if let Err(error) = result {
            warn!(call_id = record.id, %error, "Failed to finish tracked call history");
            return None;
        }
        let call = app.database.get_call_by_id(record.id).ok().flatten();
        if let Some(call) = call.clone() {
            let notification_sender = Arc::clone(&app.notification_sender);
            tokio::spawn(async move {
                if let Err(error) = notification_sender.forward_call(&call).await {
                    warn!(
                        call_id = call.id,
                        line_id = ?call.line_id,
                        %error,
                        "Failed to forward call notification"
                    );
                }
            });
        }
        // A refresh threshold reached during an active/held call is deliberately
        // deferred so the current operator session is not torn down underneath
        // media. Once this terminal event removes the last protected call, let a
        // background task perform the queued access rebuild.
        let line_id = record.line_id.clone();
        if live_ims_refresh_rebuild_pending_for_line(&line_id).await {
            spawn_pending_vowifi_rebuild(app, &line_id);
        }
        return call;
    }
    None
}

async fn record_tracked_call_failure(
    app: &AppState,
    path: &str,
    diagnostic: &crate::connectivity::core::ims_failure::ImsFailureDiagnostic,
) {
    let id = {
        let active = app.active_calls.lock().await;
        active.get(path).map(|record| record.id)
    };
    if let Some(id) = id {
        if let Err(error) = app.database.update_call_failure(id, diagnostic) {
            warn!(call_id = id, %error, "Failed to persist IMS call failure diagnostic");
        }
    }
}

fn is_ims_call_path(path: &str) -> bool {
    path.starts_with("ims:")
}

fn ims_call_path(line_id: &str, call_id: &str) -> String {
    format!("ims:{line_id}:{call_id}")
}

fn ims_call_id_for_line<'a>(path: &'a str, line_id: &str) -> Option<&'a str> {
    let scoped = path.strip_prefix("ims:")?;
    let (owner_line_id, call_id) = scoped.split_once(':')?;
    (owner_line_id == line_id && !call_id.trim().is_empty()).then_some(call_id)
}

/// Keep IMS MT calls visible to the HTTP API even when there is no Asterisk
/// trunk. The live VoLTE/VoWiFi adapters publish one event stream per line;
/// this listener is deliberately attached to the line's aggregate router link
/// so the selected access leg is never confused with another SIM.
fn ensure_ims_voice_listener(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
) {
    if !line.begin_ims_voice_listener() {
        return;
    }
    let app = app.clone();
    let line = Arc::clone(line);
    let line_id = line.binding().line_id;
    let mut receiver = line.voice_access.operator_link().subscribe_events();
    tokio::spawn(async move {
        loop {
            let event = match receiver.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    warn!(line_id, skipped, "IMS voice event listener lagged");
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            match event {
                crate::services::trunk::bridge::OperatorEvent::Started {
                    call_id, callee, ..
                } => {
                    track_call_start(
                        &app,
                        &line_id,
                        &ims_call_path(&line_id, &call_id),
                        "outgoing",
                        &callee,
                        false,
                    )
                    .await;
                }
                crate::services::trunk::bridge::OperatorEvent::Incoming {
                    call_id,
                    caller,
                    body,
                } => {
                    let path = ims_call_path(&line_id, &call_id);
                    track_call_start(&app, &line_id, &path, "incoming", &caller, false).await;
                    {
                        let mut active = app.active_calls.lock().await;
                        if let Some(record) = active.get_mut(&path) {
                            record.media_offer = Some(body);
                        }
                    }
                    // Without an Asterisk driver there is nobody else to send
                    // a provisional response. A 180 keeps the carrier dialog
                    // alive while the UI decides whether to answer or reject.
                    if !line.trunk.status().await.enabled {
                        let _ = line.voice_access.operator_link().send_command(
                            crate::services::trunk::bridge::OperatorCommand::ReportProvisional {
                                call_id,
                                status: 180,
                                body: None,
                            },
                        );
                    }
                }
                crate::services::trunk::bridge::OperatorEvent::Provisional {
                    call_id,
                    status,
                    ..
                } => {
                    let path = ims_call_path(&line_id, &call_id);
                    let mut active = app.active_calls.lock().await;
                    if let Some(record) = active.get_mut(&path) {
                        record.state = if status >= 180 {
                            "ringing".into()
                        } else {
                            "dialing".into()
                        };
                        record.missing_polls = 0;
                    }
                }
                crate::services::trunk::bridge::OperatorEvent::Answered { call_id, .. } => {
                    mark_tracked_call_answered(&app, &ims_call_path(&line_id, &call_id)).await;
                }
                crate::services::trunk::bridge::OperatorEvent::Connected { call_id } => {
                    mark_tracked_call_answered(&app, &ims_call_path(&line_id, &call_id)).await;
                }
                crate::services::trunk::bridge::OperatorEvent::Rejected {
                    call_id,
                    diagnostic,
                    ..
                } => {
                    let path = ims_call_path(&line_id, &call_id);
                    record_tracked_call_failure(&app, &path, &diagnostic).await;
                    let _ = finish_tracked_call(&app, &path, false).await;
                }
                crate::services::trunk::bridge::OperatorEvent::Unavailable { call_id }
                | crate::services::trunk::bridge::OperatorEvent::Ended { call_id }
                | crate::services::trunk::bridge::OperatorEvent::Cancelled { call_id } => {
                    let path = ims_call_path(&line_id, &call_id);
                    let _ = finish_tracked_call(&app, &path, false).await;
                }
                // Observation-only metadata travels on a separate subscriber
                // bus. Even if delivered here, it must not rewrite call history.
                crate::services::trunk::bridge::OperatorEvent::AttemptChanged { .. }
                | crate::services::trunk::bridge::OperatorEvent::Observation { .. }
                | crate::services::trunk::bridge::OperatorEvent::Renegotiate { .. }
                | crate::services::trunk::bridge::OperatorEvent::Dtmf { .. }
                | crate::services::trunk::bridge::OperatorEvent::TransferResponse { .. }
                | crate::services::trunk::bridge::OperatorEvent::TransferNotify { .. } => {}
            }
        }
        line.finish_ims_voice_listener();
    });
}

async fn list_calls_for_line(
    app: &AppState,
    line_id: &str,
    modem_path: &str,
) -> Result<CallListResponse, String> {
    let ims_calls = {
        let active = app.active_calls.lock().await;
        active
            .iter()
            .filter(|(path, record)| record.line_id == line_id && is_ims_call_path(path))
            .map(|(path, record)| CallInfo {
                path: path.clone(),
                line_id: record.line_id.clone(),
                phone_number: record.phone_number.clone(),
                state: record.state.clone(),
                direction: record.direction.clone(),
                start_time: None,
            })
            .collect::<Vec<_>>()
    };

    let mut calls = if modem_path.trim().is_empty() {
        Vec::new()
    } else {
        match list_current_calls_for_modem(&app.dbus_conn, modem_path).await {
            Ok(data) => data.calls,
            Err(error) if !ims_calls.is_empty() => {
                tracing::debug!(line_id, %error, "ModemManager call poll unavailable; returning IMS calls");
                Vec::new()
            }
            Err(error) => return Err(error.to_string()),
        }
    };
    for call in &mut calls {
        call.line_id = line_id.to_string();
    }
    calls.extend(ims_calls);
    Ok(CallListResponse { calls })
}

async fn track_observed_calls(app: &AppState, data: &CallListResponse) {
    for call in &data.calls {
        // IMS calls are already tracked by the per-line operator event stream.
        // Re-inserting a polled IMS snapshot can resurrect a call after its
        // terminal event has removed it from `active_calls`.
        if is_ims_call_path(&call.path) {
            continue;
        }
        let answered = matches!(call.state.as_str(), "active" | "held");
        track_call_start(
            app,
            &call.line_id,
            &call.path,
            &call.direction,
            &call.phone_number,
            answered,
        )
        .await;
    }
}

async fn reconcile_finished_calls(
    app: &AppState,
    reconciled_lines: &HashSet<String>,
    observed_paths: &HashSet<String>,
) {
    let finished_paths = {
        let mut active = app.active_calls.lock().await;
        active
            .iter_mut()
            .filter_map(|(path, record)| {
                if is_ims_call_path(path) || !reconciled_lines.contains(&record.line_id) {
                    return None;
                }
                call_poll_marks_finished(record, observed_paths.contains(path))
                    .then(|| path.clone())
            })
            .collect::<Vec<_>>()
    };
    for path in finished_paths {
        let _ = finish_tracked_call(app, &path, false).await;
    }
}

pub fn spawn_call_monitor(app: AppState) {
    tokio::spawn(async move {
        let native = crate::hardware::cellular::backends::active_native().is_some();
        let mut events = crate::hardware::cellular::backends::events::subscribe();
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(if native {
            15
        } else {
            CALL_MONITOR_INTERVAL_SECS
        }));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut active_poll =
            tokio::time::interval(std::time::Duration::from_secs(CALL_MONITOR_INTERVAL_SECS));
        active_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            // Retain the established disappearance grace while a native call
            // is active; idle devices no longer need frequent CLCC queries.
            let active_native_call = native
                && app
                    .active_calls
                    .lock()
                    .await
                    .keys()
                    .any(|path| path.starts_with("native:"));
            tokio::select! {
                _ = interval.tick() => {},
                _ = active_poll.tick(), if active_native_call => {},
                event = events.recv(), if native => match event {
                    Ok(event) if event.hints.call_changed => {},
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {},
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    _ => continue,
                },
            }
            let mut reconciled_lines = HashSet::new();
            let mut observed_paths = HashSet::new();
            for line in app.line_registry.all().await {
                let binding = line.binding();
                ensure_ims_voice_listener(&app, &line);
                if binding.line_kind == "reader" {
                    continue;
                }
                if !binding.present {
                    reconciled_lines.insert(binding.line_id);
                    continue;
                }
                match list_calls_for_line(&app, &binding.line_id, &binding.modem_path).await {
                    Ok(data) => {
                        reconciled_lines.insert(binding.line_id);
                        observed_paths.extend(
                            data.calls
                                .iter()
                                .filter(|call| !is_ims_call_path(&call.path))
                                .map(|call| call.path.clone()),
                        );
                        track_observed_calls(&app, &data).await;
                    }
                    Err(error) => tracing::debug!(
                        line_id = %binding.line_id,
                        %error,
                        "Call monitor could not poll line"
                    ),
                }
            }
            reconcile_finished_calls(&app, &reconciled_lines, &observed_paths).await;
        }
    });
}

pub async fn get_line_calls_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let (line_id, modem_path) = match resolve_call_line(&app, &line_id).await {
        Ok(line) => line,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<CallListResponse>::error(reason)),
            )
        }
    };
    if let Some(line) = app.line_registry.get(&line_id).await {
        ensure_ims_voice_listener(&app, &line);
    }
    match list_calls_for_line(&app, &line_id, &modem_path).await {
        Ok(data) => {
            track_observed_calls(&app, &data).await;
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("Success", data)),
            )
        }
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::<CallListResponse>::error(format!(
                "Failed: {error}"
            ))),
        ),
    }
}

async fn dial_call_on_line(
    app: &AppState,
    requested_line_id: &str,
    phone_number: String,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let phone_number = phone_number.trim().to_string();
    if phone_number.is_empty() {
        return (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(
                "Phone number is required",
            )),
        );
    }
    match start_call_for_automation(app, requested_line_id, &phone_number).await {
        Ok((line_id, path, transport)) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Call started",
                json!({ "path": path, "line_id": line_id, "transport": transport }),
            )),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed to dial: {error}"
            ))),
        ),
    }
}

fn cellular_call_cost_rule(
    initial_only: bool,
    initial_home: bool,
    current_only: bool,
    current_home: bool,
) -> Result<bool, &'static str> {
    if (initial_only && !initial_home) || (current_only && !current_home) {
        return Err("voice_vowifi_only_required");
    }
    Ok(initial_only || current_only)
}

fn same_voice_binding(a: &ModemBinding, b: &ModemBinding) -> bool {
    a.line_id == b.line_id
        && a.modem_path == b.modem_path
        && a.sim_path == b.sim_path
        && a.sim_iccid == b.sim_iccid
        && a.uim_slot == b.uim_slot
        && a.primary_port == b.primary_port
        && b.present
        && !b.slot_conflict
}

async fn admit_cellular_call_cost(
    app: &AppState,
    line: &crate::services::line_registry::LineRuntime,
    initial_only: bool,
    initial_home: bool,
    expected: &ModemBinding,
    generation: u64,
) -> Result<(), &'static str> {
    if !same_voice_binding(expected, &line.binding())
        || line.cellular_ims.generation() != generation
    {
        return Err("voice_call_binding_changed");
    }
    let current = app.config_manager.get_line_profile(&expected.line_id).trunk;
    let needs_home = cellular_call_cost_rule(
        initial_only,
        initial_home,
        current.vowifi_only,
        current.allow_home_cellular_calls,
    )?;
    if needs_home {
        let home = line.voice_access.registered_home_voice().await;
        let current = app
            .config_manager
            .get_line_profile(&line.binding().line_id)
            .trunk;
        cellular_call_cost_rule(
            initial_only,
            initial_home,
            current.vowifi_only,
            current.allow_home_cellular_calls,
        )?;
        if !home {
            return Err("voice_registered_home_required");
        }
    }
    if !same_voice_binding(expected, &line.binding())
        || line.cellular_ims.generation() != generation
    {
        return Err("voice_call_binding_changed");
    }
    let profile = app.config_manager.get_line_profile(&expected.line_id);
    if !profile.enabled {
        return Err("line_disabled");
    }
    if profile.airplane_mode_enabled {
        return Err("cs_blocked_by_airplane_mode");
    }
    Ok(())
}

/// Timed automation requires an owned IMS call ID. Raw AT/CLCC indices and
/// same-number modem-call reuse cannot safely own a later automatic hangup.
pub(crate) async fn start_owned_automation_call(
    app: &AppState,
    line_id: &str,
    phone_number: &str,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
) -> Result<String, String> {
    let (resolved, _) = resolve_call_line(app, line_id).await?;
    let line = app
        .line_registry
        .get(&resolved)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    let binding = line.binding();
    let generation = line.cellular_ims.generation();
    let (_, path, _) = start_routed_ims_voice_call(
        app,
        &resolved,
        phone_number,
        false,
        Some((&binding, generation)),
        Some(cancelled),
    )
    .await?;
    ims_call_id_for_line(&path, &resolved)
        .map(str::to_string)
        .ok_or_else(|| "automation_call_ownership_unverified".into())
}

pub(crate) async fn start_call_for_automation(
    app: &AppState,
    requested_line_id: &str,
    phone_number: &str,
) -> Result<(String, String, &'static str), String> {
    let (line_id, modem_path) = resolve_call_line(app, requested_line_id).await?;
    let line = app
        .line_registry
        .get(&line_id)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    let binding = line.binding();
    let generation = line.cellular_ims.generation();
    let initial_trunk = app.config_manager.get_line_profile(&line_id).trunk;
    let initially_vowifi_only = initial_trunk.vowifi_only;
    let initially_home_allowed = initial_trunk.allow_home_cellular_calls;
    match start_routed_ims_voice_call(
        app,
        &line_id,
        phone_number,
        false,
        Some((&binding, generation)),
        None,
    )
    .await
    {
        Ok(result) => return Ok(result),
        Err(ims_error) => {
            if modem_path.trim().is_empty() {
                return Err(ims_error);
            }
            admit_cellular_call_cost(
                app,
                &line,
                initially_vowifi_only,
                initially_home_allowed,
                &binding,
                generation,
            )
            .await
            .map_err(|reason| format!("{ims_error};{reason}"))?;
            let _bearer_guard = line.bearer_operation_lock.lock().await;
            let current = app.config_manager.get_line_profile(&line_id);
            if !current.enabled {
                return Err("line_disabled".to_string());
            }
            native_call_radio_admission(
                current.airplane_mode_enabled,
                app.modem_radio.observe(&binding).await,
            )
            .map_err(|reason| format!("{ims_error};{reason}"))?;
            // Recheck both the cost policy and fresh network evidence after
            // waiting for the bearer/radio gates. Unknown is not non-roaming.
            admit_cellular_call_cost(
                app,
                &line,
                initially_vowifi_only,
                initially_home_allowed,
                &binding,
                generation,
            )
            .await
            .map_err(|reason| format!("{ims_error};{reason}"))?;
            let path = make_call_on_modem_checked(
                &app.dbus_conn,
                &binding.modem_path,
                phone_number,
                || async {
                    admit_cellular_call_cost(
                        app,
                        &line,
                        initially_vowifi_only,
                        initially_home_allowed,
                        &binding,
                        generation,
                    )
                    .await
                    .map_err(str::to_string)
                },
            )
            .await
            .map_err(|error| format!("{ims_error};modem_call_failed:{error}"))?;
            drop(_bearer_guard);
            track_call_start(app, &line_id, &path, "outgoing", phone_number, false).await;
            return Ok((line_id, path, "modem"));
        }
    }
}

pub(crate) async fn hangup_call_for_automation(
    app: &AppState,
    requested_line_id: &str,
    path: &str,
) -> Result<(), String> {
    let (line_id, modem_path) = resolve_call_line(app, requested_line_id).await?;
    if is_ims_call_path(path) {
        let existed = app
            .active_calls
            .lock()
            .await
            .get(path)
            .is_some_and(|record| record.line_id == line_id);
        if !existed {
            return Ok(());
        }
        let call_id = ims_call_id_for_line(path, &line_id)
            .ok_or_else(|| "call_not_found_on_selected_line".to_string())?;
        let line = app
            .line_registry
            .get(&line_id)
            .await
            .ok_or_else(|| "line_not_found".to_string())?;
        let link = line.voice_access.operator_link();
        link.send_command(OperatorCommand::HangupCall {
            call_id: call_id.to_string(),
        })
        .map_err(|_| "vowifi_operator_channel_unavailable".to_string())?;
        let _ = finish_tracked_call(app, path, false).await;
        return Ok(());
    }
    if modem_path.trim().is_empty() {
        return Err("call_transport_unavailable".to_string());
    }
    match hangup_call_on_modem(&app.dbus_conn, &modem_path, path).await {
        Ok(()) => {
            let _ = finish_tracked_call(app, path, false).await;
            Ok(())
        }
        Err(error) => match list_current_calls_for_modem(&app.dbus_conn, &modem_path).await {
            Ok(calls) if calls.calls.iter().all(|call| call.path != path) => Ok(()),
            _ => Err(error.to_string()),
        },
    }
}

pub async fn dial_line_call_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<MakeCallRequest>,
) -> impl IntoResponse {
    dial_call_on_line(&app, &line_id, payload.phone_number).await
}

async fn resolve_call_owner(
    app: &AppState,
    requested_line_id: &str,
    call_path: &str,
) -> Result<(String, String, CallInfo), String> {
    let (line_id, modem_path) = resolve_call_line(app, requested_line_id).await?;
    if is_ims_call_path(call_path) {
        let active = app.active_calls.lock().await;
        let record = active
            .get(call_path)
            .filter(|record| record.line_id == line_id)
            .ok_or_else(|| "call_not_found_on_selected_line".to_string())?;
        return Ok((
            line_id.clone(),
            String::new(),
            CallInfo {
                path: call_path.to_string(),
                line_id,
                phone_number: record.phone_number.clone(),
                state: record.state.clone(),
                direction: record.direction.clone(),
                start_time: None,
            },
        ));
    }
    let mut call = get_call_by_path_for_modem(&app.dbus_conn, &modem_path, call_path)
        .await
        .map_err(|_| "call_not_found_on_selected_line".to_string())?;
    call.line_id = line_id.clone();
    Ok((line_id, modem_path, call))
}

async fn hangup_call_on_line(
    app: &AppState,
    requested_line_id: &str,
    path: String,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let (line_id, modem_path, before) =
        match resolve_call_owner(app, requested_line_id, &path).await {
            Ok(owner) => owner,
            Err(reason) => {
                return (
                    StatusCode::OK,
                    Json(ApiResponse::<serde_json::Value>::error(reason)),
                )
            }
        };
    let answered = matches!(before.state.as_str(), "active" | "held");
    track_call_start(
        app,
        &line_id,
        &path,
        &before.direction,
        &before.phone_number,
        answered,
    )
    .await;
    let hangup_result = if is_ims_call_path(&path) {
        let Some(call_id) = ims_call_id_for_line(&path, &line_id) else {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(
                    "call_not_found_on_selected_line",
                )),
            );
        };
        let line = app
            .line_registry
            .get(&line_id)
            .await
            .ok_or_else(|| "line_not_found".to_string());
        let link = match line {
            Ok(line) => line.voice_access.operator_link(),
            Err(error) => {
                return (
                    StatusCode::OK,
                    Json(ApiResponse::<serde_json::Value>::error(error)),
                )
            }
        };
        link.send_command(OperatorCommand::HangupCall {
            call_id: call_id.to_string(),
        })
        .map_err(|_| "vowifi_operator_channel_unavailable".to_string())
    } else {
        hangup_call_on_modem(&app.dbus_conn, &modem_path, &path)
            .await
            .map_err(|error| error.to_string())
    };
    match hangup_result {
        Ok(()) => {
            let _ = finish_tracked_call(app, &path, answered).await;
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Call hung up",
                    json!({ "line_id": line_id }),
                )),
            )
        }
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed to hang up: {error}"
            ))),
        ),
    }
}

pub async fn hangup_line_call_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<HangupCallRequest>,
) -> impl IntoResponse {
    hangup_call_on_line(&app, &line_id, payload.path).await
}

async fn hangup_all_calls_on_lines(
    app: &AppState,
    requested_line_id: &str,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let lines = match resolve_call_line(app, requested_line_id).await {
        Ok(line) => vec![line],
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            )
        }
    };

    let mut failures = Vec::new();
    for (line_id, modem_path) in lines {
        let before = list_calls_for_line(app, &line_id, &modem_path)
            .await
            .unwrap_or_default();
        if before.calls.is_empty() {
            continue;
        }
        let mut result: Result<(), String> = Ok(());
        let mut has_cs_call = false;
        for call in &before.calls {
            if is_ims_call_path(&call.path) {
                let Some(line) = app.line_registry.get(&line_id).await else {
                    result = Err("line_not_found".to_string());
                    break;
                };
                let link = line.voice_access.operator_link();
                if link
                    .send_command(OperatorCommand::HangupCall {
                        call_id: match ims_call_id_for_line(&call.path, &line_id) {
                            Some(call_id) => call_id.to_string(),
                            None => {
                                result = Err("call_not_found_on_selected_line".to_string());
                                break;
                            }
                        },
                    })
                    .is_err()
                {
                    result = Err("ims_operator_channel_unavailable".to_string());
                    break;
                }
            } else {
                has_cs_call = true;
            }
        }
        if result.is_ok() && has_cs_call {
            result = if modem_path.trim().is_empty() {
                Err("cs_call_modem_unavailable".to_string())
            } else {
                hangup_all_calls_for_modem(&app.dbus_conn, &modem_path)
                    .await
                    .map_err(|error| error.to_string())
            };
        }
        if let Err(error) = result {
            failures.push(format!("{line_id}: {error}"));
            continue;
        }
        for call in before.calls {
            let answered = matches!(call.state.as_str(), "active" | "held");
            let _ = finish_tracked_call(app, &call.path, answered).await;
        }
    }
    if failures.is_empty() {
        (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "All calls hung up",
                json!({}),
            )),
        )
    } else {
        (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed to hang up calls: {}",
                failures.join("; ")
            ))),
        )
    }
}

pub async fn hangup_all_line_calls_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    hangup_all_calls_on_lines(&app, &line_id).await
}

async fn answer_call_on_line(
    app: &AppState,
    requested_line_id: &str,
    path: String,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let (line_id, modem_path, before) =
        match resolve_call_owner(app, requested_line_id, &path).await {
            Ok(owner) => owner,
            Err(reason) => {
                return (
                    StatusCode::OK,
                    Json(ApiResponse::<serde_json::Value>::error(reason)),
                )
            }
        };
    track_call_start(
        app,
        &line_id,
        &path,
        &before.direction,
        &before.phone_number,
        matches!(before.state.as_str(), "active" | "held"),
    )
    .await;
    let answer_result = if is_ims_call_path(&path) {
        let body = match build_ims_answer_body(app, &line_id, &path).await {
            Ok(body) => body,
            Err(error) => {
                return (
                    StatusCode::OK,
                    Json(ApiResponse::<serde_json::Value>::error(error)),
                )
            }
        };
        let Some(line) = app.line_registry.get(&line_id).await else {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error("line_not_found")),
            );
        };
        let link = line.voice_access.operator_link();
        let Some(call_id) = ims_call_id_for_line(&path, &line_id) else {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(
                    "call_not_found_on_selected_line",
                )),
            );
        };
        link.send_command(OperatorCommand::AcceptCall {
            call_id: call_id.to_string(),
            body,
        })
        .map_err(|_| "ims_operator_channel_unavailable".to_string())
    } else {
        async {
            let line = app
                .line_registry
                .get(&line_id)
                .await
                .ok_or_else(|| "line_not_found".to_string())?;
            let expected = line.binding();
            if expected.modem_path != modem_path {
                return Err("voice_call_binding_changed".into());
            }
            let generation = line.cellular_ims.generation();
            let initial = app.config_manager.get_line_profile(&line_id).trunk;
            let _bearer = line.bearer_operation_lock.lock().await;
            admit_cellular_call_cost(
                app,
                &line,
                initial.vowifi_only,
                initial.allow_home_cellular_calls,
                &expected,
                generation,
            )
            .await
            .map_err(str::to_string)?;
            answer_call_on_modem_checked(&app.dbus_conn, &modem_path, &path, || async {
                admit_cellular_call_cost(
                    app,
                    &line,
                    initial.vowifi_only,
                    initial.allow_home_cellular_calls,
                    &expected,
                    generation,
                )
                .await
                .map_err(str::to_string)
            })
            .await
            .map_err(|error| error.to_string())
        }
        .await
    };
    match answer_result {
        Ok(()) => {
            // IMS enqueue is an answer request, not a network-confirmed 200.
            // The operator lifecycle alone publishes Answered/Connected.
            if !is_ims_call_path(&path) {
                mark_tracked_call_answered(app, &path).await;
            }
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    if is_ims_call_path(&path) {
                        "Call answer requested"
                    } else {
                        "Call answered"
                    },
                    json!({ "line_id": line_id }),
                )),
            )
        }
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed to answer call: {error}"
            ))),
        ),
    }
}

async fn build_ims_answer_body(
    app: &AppState,
    line_id: &str,
    path: &str,
) -> Result<Vec<u8>, String> {
    let offer_body = {
        let active = app.active_calls.lock().await;
        active
            .get(path)
            .and_then(|record| record.media_offer.clone())
            .ok_or_else(|| "ims_incoming_offer_unavailable".to_string())?
    };
    let offer = crate::connectivity::core::voice::parse_audio_sdp(&offer_body)
        .map_err(|error| format!("ims_incoming_offer_invalid:{error}"))?;
    let call_id = ims_call_id_for_line(path, line_id)
        .ok_or_else(|| "ims_call_id_invalid_for_line".to_string())?;
    let line = app
        .line_registry
        .get(line_id)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    let access = line
        .voice_access
        .call_access(call_id)
        .await
        .ok_or_else(|| "ims_call_access_unavailable".to_string())?;
    if access != AccessPathKind::Vowifi {
        let expected = line.binding();
        let generation = line.cellular_ims.generation();
        admit_cellular_call_cost(app, &line, false, false, &expected, generation)
            .await
            .map_err(str::to_string)?;
    }
    let local_ip = std::net::Ipv4Addr::LOCALHOST;
    let addr_type = crate::connectivity::core::voice::SdpAddrType::Ip4;
    let context = match access {
        AccessPathKind::Vowifi => live_xcap_access_for_line(line_id).await,
        AccessPathKind::CellularIms => line.cellular_ims_live.live_xcap_access().await,
        _ => None,
    }
    .ok_or_else(|| format!("ims_{}_registration_unavailable", access.as_str()))?;
    let params = crate::connectivity::modems::ims::vowifi::voice::voice_params(context.profile);
    crate::connectivity::core::voice::build_sdp_answer_with_params(
        &params,
        &offer,
        &local_ip.to_string(),
        addr_type,
        LOCAL_VOICE_API_MEDIA_PORT,
    )
    .map(|answer| answer.to_sdp().into_bytes())
    .map_err(|error| format!("ims_answer_sdp_failed:{error}"))
}

pub async fn answer_line_call_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<HangupCallRequest>,
) -> impl IntoResponse {
    answer_call_on_line(&app, &line_id, payload.path).await
}

pub async fn send_line_call_dtmf_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<SendCallDtmfRequest>,
) -> impl IntoResponse {
    let (line_id, modem_path, call) = match resolve_call_owner(&app, &line_id, &payload.path).await
    {
        Ok(owner) => owner,
        Err(reason) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            )
        }
    };
    if !matches!(call.state.as_str(), "active" | "held") {
        return (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(
                "call_not_active_on_selected_line",
            )),
        );
    }
    let result = if is_ims_call_path(&payload.path) {
        let digit = payload
            .digit
            .chars()
            .next()
            .ok_or_else(|| "dtmf_digit_required".to_string());
        match digit {
            Ok(digit) => {
                let link = app
                    .line_registry
                    .get(&line_id)
                    .await
                    .map(|line| line.voice_access.operator_link())
                    .ok_or_else(|| "line_not_found".to_string());
                let link = match link {
                    Ok(link) => link,
                    Err(error) => {
                        return (
                            StatusCode::OK,
                            Json(ApiResponse::<serde_json::Value>::error(error)),
                        )
                    }
                };
                let Some(call_id) = ims_call_id_for_line(&payload.path, &line_id) else {
                    return (
                        StatusCode::OK,
                        Json(ApiResponse::<serde_json::Value>::error(
                            "call_not_found_on_selected_line",
                        )),
                    );
                };
                link.send_command(OperatorCommand::SendDtmf {
                    call_id: call_id.to_string(),
                    signal: DtmfSignal {
                        digit,
                        duration_ms: 160,
                        source: DtmfSource::SipInfo,
                    },
                })
                .map_err(|_| "vowifi_operator_channel_unavailable".to_string())
            }
            Err(error) => Err(error),
        }
    } else {
        send_call_dtmf_on_modem(&app.dbus_conn, &modem_path, &payload.path, &payload.digit)
            .await
            .map_err(|error| error.to_string())
    };
    match result {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "DTMF sent",
                json!({ "line_id": line_id }),
            )),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed to send DTMF: {error}"
            ))),
        ),
    }
}

pub async fn get_line_call_history_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Query(params): Query<CallHistoryRequest>,
) -> (StatusCode, Json<ApiResponse<CallHistoryResponse>>) {
    let (line_id, _) = match resolve_call_line(&app, &line_id).await {
        Ok(line) => line,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<CallHistoryResponse>::error(reason)),
            )
        }
    };
    let limit = if params.limit > 0 { params.limit } else { 50 };
    let offset = if params.offset >= 0 { params.offset } else { 0 };
    let records = app
        .database
        .get_call_history_for_line(&line_id, limit, offset);
    let stats = app.database.get_call_stats_for_line(&line_id);
    match (records, stats) {
        (Ok(records), Ok(stats)) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Success",
                CallHistoryResponse {
                    line_id,
                    records,
                    stats,
                },
            )),
        ),
        (Err(e), _) | (_, Err(e)) => (
            StatusCode::OK,
            Json(ApiResponse::<CallHistoryResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

pub async fn delete_line_call_history_handler(
    State(app): State<AppState>,
    Path((line_id, id)): Path<(String, i64)>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let (line_id, _) = match resolve_call_line(&app, &line_id).await {
        Ok(line) => line,
        Err(reason) => return (StatusCode::OK, Json(ApiResponse::error(reason))),
    };
    match app.database.delete_call_for_line(&line_id, id) {
        Ok(1) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Call record deleted",
                json!({}),
            )),
        ),
        Ok(_) => (
            StatusCode::OK,
            Json(ApiResponse::error("call_record_not_found_on_selected_line")),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {error}"))),
        ),
    }
}

pub async fn clear_line_call_history_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let (line_id, _) = match resolve_call_line(&app, &line_id).await {
        Ok(line) => line,
        Err(reason) => return (StatusCode::OK, Json(ApiResponse::error(reason))),
    };
    match app.database.clear_calls_for_line(&line_id) {
        Ok(deleted) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Call history cleared",
                json!({ "deleted": deleted }),
            )),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {error}"))),
        ),
    }
}

pub async fn get_line_call_settings_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    let (_, modem_path) = match resolve_call_line(&app, &line_id).await {
        Ok(line) => line,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<CallSettingsResponse>::error(reason)),
            )
        }
    };
    match get_call_settings_for_modem(&app.dbus_conn, &modem_path).await {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<CallSettingsResponse>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

pub async fn set_line_call_settings_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<SetCallSettingRequest>,
) -> impl IntoResponse {
    if payload.property != "VoiceCallWaiting" {
        return (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(
                "Only VoiceCallWaiting is supported by ModemManager",
            )),
        );
    }
    let enabled = matches!(payload.value.as_str(), "enabled" | "on" | "true" | "1");
    let (_, modem_path) = match resolve_call_line(&app, &line_id).await {
        Ok(line) => line,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            )
        }
    };
    match set_call_waiting_for_modem(&app.dbus_conn, &modem_path, enabled).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Call setting updated",
                json!({}),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed to update call setting: {}",
                e
            ))),
        ),
    }
}

pub async fn get_line_call_volume_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    if let Err(reason) = resolve_call_line(&app, &line_id).await {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::<CallVolumeResponse>::error(reason)),
        );
    }
    (
        StatusCode::OK,
        Json(ApiResponse::<CallVolumeResponse>::error(
            "Call volume control is not exposed by ModemManager on this backend",
        )),
    )
}

pub async fn set_line_call_volume_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<SetCallVolumeRequest>,
) -> impl IntoResponse {
    if let Err(reason) = resolve_call_line(&app, &line_id).await {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::<CallVolumeResponse>::error(reason)),
        );
    }
    let _ = (
        payload.speaker_volume,
        payload.microphone_volume,
        payload.muted,
    );
    (
        StatusCode::OK,
        Json(ApiResponse::<CallVolumeResponse>::error(
            "Call volume control is not exposed by ModemManager on this backend",
        )),
    )
}

pub async fn get_line_call_forwarding_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    if let Err(reason) = resolve_call_line(&app, &line_id).await {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::<CallForwardingResponse>::error(reason)),
        );
    }
    (
        StatusCode::OK,
        Json(ApiResponse::<CallForwardingResponse>::error(
            "Call forwarding is not exposed by ModemManager on this backend",
        )),
    )
}

pub async fn set_line_call_forwarding_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<SetCallForwardingRequest>,
) -> impl IntoResponse {
    if let Err(reason) = resolve_call_line(&app, &line_id).await {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::<CallForwardingResponse>::error(reason)),
        );
    }
    let _ = (payload.forward_type, payload.number, payload.timeout);
    (
        StatusCode::OK,
        Json(ApiResponse::<CallForwardingResponse>::error(
            "Call forwarding is not exposed by ModemManager on this backend",
        )),
    )
}

use crate::services::orchestrator::ims_access::{
    ImsSubsystemState, NonThreeGppObservation, ThreeGppObservation,
};

/// Unified IMS view for one line.
///
/// Reports IMS registration, the 3GPP access path, the non-3GPP (Wi-Fi/ePDG)
/// access path and the current voice access selection as four separate things.
/// Registration observations and permission are distinct: a dual snapshot does
/// not prove outbound support. The response includes desired/applied admission
/// and whether a real access switch is deferred to protect a call.
pub async fn get_line_ims_status_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> impl IntoResponse {
    // Deliberately not `resolve_call_line`: that helper requires a present
    // baseband, but a line whose radio is off can still be registered over the
    // non-3GPP access. Refusing to report IMS state in exactly that case would
    // hide the coexistence this endpoint exists to show.
    let Some(line) = app.line_registry.get(line_id.trim()).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::<ImsSubsystemState>::error("line_not_found")),
        );
    };

    let binding = line.binding();
    let line_id = binding.line_id.clone();
    let profile = app.config_manager.get_line_profile(&line_id);
    let policy = app.config_manager.get_line_voice_path_policy(&line_id);

    let cellular_ims = line.cellular_ims.snapshot().await;
    let three_gpp = ThreeGppObservation {
        configured: profile.cellular_ims_connection_enabled,
        // Airplane mode powers down *this line's* baseband, so it disables the
        // 3GPP access only. The non-3GPP path keeps working over Wi-Fi.
        radio_available: binding.present && !profile.airplane_mode_enabled,
        bearer_up: cellular_ims.bearer_up(),
        signaling_ready: cellular_ims.signaling_ready(),
        pcscf: cellular_ims.pcscf.clone(),
        registered: cellular_ims.registered(),
        registration_mode: match cellular_ims.registration_mode.as_str() {
            "" => None,
            mode => Some(mode.to_string()),
        },
        // Only a genuinely degraded phase is a degradation. A stale `last_error`
        // from an earlier attempt must not mark a healthy registration down.
        degraded_reason: (cellular_ims.phase
            == crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsPhase::Degraded)
            .then(|| {
                cellular_ims
                    .last_error
                    .clone()
                    .unwrap_or_else(|| code::DEGRADED.to_string())
            }),
        media_gateway_ready: line
            .voice_access
            .media_gateway_ready(AccessPathKind::CellularIms),
        // Current live runtimes do not yet expose authoritative EPS/5GS, PDU
        // session, QoS-flow or VoNR capability metadata. Preserve that as
        // unknown until a device-specific bearer provider reports it.
        ..Default::default()
    };

    let vowifi = VowifiScope::for_line(Arc::clone(&line)).status().await;
    let non_three_gpp = NonThreeGppObservation {
        configured: profile.vowifi.enabled,
        epdg_host: vowifi.profile.epdg.as_ref().map(|epdg| epdg.host.clone()),
        epdg_ready: vowifi.readiness.epdg_ready,
        ike_ready: vowifi.readiness.ike_ready,
        child_sa_ready: vowifi.readiness.child_sa_ready,
        esp_ready: vowifi.readiness.esp_ready,
        pcscf: vowifi
            .profile
            .ims
            .as_ref()
            .and_then(|ims| ims.pcscf)
            .map(str::to_string),
        registered: crate::connectivity::modems::ims::vowifi::operator::operator_link_for_line(&line_id).is_available()
            && crate::connectivity::modems::ims::vowifi::live::live_ims_registration_valid_for_line(&line_id).await,
        degraded_reason: vowifi.degraded_reason.clone(),
        media_gateway_ready: line
            .voice_access
            .media_gateway_ready(AccessPathKind::Vowifi),
    };

    let desired = line_ims_access_decision(&app, &line).await;
    let mut state = ImsSubsystemState::build(line_id.as_str(), &policy, &three_gpp, &non_three_gpp);
    state.three_gpp.diagnostics = cellular_ims.diagnostics.report();
    state.non_three_gpp.diagnostics = vowifi.diagnostics;
    state.registration_policy = Some(
        line.ims_registration
            .status(profile.ims_access_preference, desired),
    );

    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("ok", state)),
    )
}

fn disabled_vowifi_status(reason: &str) -> VowifiStatusResponse {
    VowifiStatusResponse {
        degraded_reason: Some(reason.to_string()),
        ..Default::default()
    }
}
fn vowifi_restore_reason_is_soft_retry(reason: Option<&str>) -> bool {
    reason.is_some_and(|reason| {
        matches!(
            reason,
            "vowifi_connect_already_running"
                | "live_connect_already_running"
                | "ims_access_transition_in_progress"
                | "ims_access_registration_parked"
                | "vowifi_register_retry_deferred"
                | "vowifi_register_retry_stopped"
        ) || reason.split(':').any(|code| matches!(code, "vowifi_register_retry_deferred" | "vowifi_register_retry_stopped"))
            || reason.starts_with("vowifi_registration_refresh_retry_pending")
            || reason.starts_with("vowifi_registration_refresh_rebuild_pending")
    })
}

async fn vowifi_register_wait_status(app: &AppState, scope: &VowifiScope) -> Option<VowifiStatusResponse> {
    let error = crate::connectivity::modems::ims::vowifi::live::check_live_register_retry_gate(scope.line_id()).await.err()?;
    let mut status = scope.status().await;
    status.degraded_reason = Some(error.reason);
    persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
    Some(status)
}

fn vowifi_auto_restore_is_exhausted(reason: Option<&str>) -> bool {
    reason == Some(VOWIFI_AUTO_RESTORE_EXHAUSTED_REASON)
}

fn active_call_state_protects_vowifi_rebuild(state: &str) -> bool {
    matches!(state, "active" | "held")
}

async fn line_has_protected_active_call(app: &AppState, line_id: &str) -> bool {
    let active = app.active_calls.lock().await;
    active.values().any(|record| {
        record.line_id == line_id && active_call_state_protects_vowifi_rebuild(&record.state)
    })
}

fn spawn_pending_vowifi_rebuild(app: &AppState, line_id: &str) {
    let line_id = line_id.to_string();
    let app = app.clone();
    tokio::spawn(async move {
        // Let the terminal call event finish removing its record before taking
        // the snapshot. A simultaneous second call will be detected below and
        // keep the rebuild deferred until its own terminal event.
        tokio::task::yield_now().await;
        if !live_ims_refresh_rebuild_pending_for_line(&line_id).await
            || line_has_protected_active_call(&app, &line_id).await
            || crate::connectivity::modems::ims::vowifi::live::live_reg_event_retry_remaining_for_line(&line_id).await.is_some()
            || crate::connectivity::modems::ims::vowifi::live::live_register_retry_remaining_for_line(&line_id).await.is_some()
        {
            return;
        }
        let Some(line) = app.line_registry.get(&line_id).await else {
            return;
        };
        let profile = app.config_manager.get_line_profile(&line_id);
        if !profile.enabled || !profile.vowifi.enabled || !line.binding().present {
            return;
        }
        let scope = VowifiScope::for_line(line);
        {
            let _transition = scope.line.ims_registration.transition_lock.lock().await;
            if line_has_call_blocking_ims_switch(&app, &line_id).await
                || crate::connectivity::modems::ims::vowifi::live::live_reg_event_retry_remaining_for_line(&line_id).await.is_some()
                || crate::connectivity::modems::ims::vowifi::live::live_register_retry_remaining_for_line(&line_id).await.is_some()
                || !apply_line_ims_access_policy_locked(
                    &app,
                    scope.line(),
                    Some(crate::connectivity::core::ims_access::ImsAccess::Wlan),
                )
                .await
            {
                return;
            }
            scope
                .line
                .ims_registration
                .park(crate::connectivity::core::ims_access::ImsAccess::Wlan)
                .await;
            let _connect = scope.line.vowifi_connect_lock.lock().await;
            let _ = reset_vowifi_runtime_for_scope(
                &app,
                &scope,
                "vowifi_registration_refresh_rebuild_after_call",
            )
            .await;
        }
        let _ = connect_vowifi_on_line(
            &app,
            &scope,
            VOWIFI_MANUAL_CONNECT_ATTEMPTS,
            Duration::from_secs(VOWIFI_MANUAL_CONNECT_RETRY_DELAY_SECS),
            true,
        )
        .await;
    });
}

/// One explicitly selected line and its private VoWiFi runtime.
///
/// There is deliberately no unbound/global scope: an unknown line must fail
/// instead of sharing a fallback runtime with another SIM.
#[derive(Clone)]
pub struct VowifiScope {
    line: Arc<crate::services::line_registry::LineRuntime>,
    runtime: Arc<crate::connectivity::modems::ims::vowifi::runtime::VowifiRuntime>,
    line_id: String,
}

impl VowifiScope {
    fn for_line(line: Arc<crate::services::line_registry::LineRuntime>) -> Self {
        let line_id = line.binding().line_id;
        let runtime = Arc::clone(&line.vowifi);
        Self {
            line,
            runtime,
            line_id,
        }
    }

    async fn resolve(app: &AppState, line_id: &str) -> Result<Self, String> {
        let line_id = line_id.trim();
        if line_id.is_empty() {
            return Err("vowifi_line_id_required".to_string());
        }
        let scope = app
            .line_registry
            .get(line_id)
            .await
            .map(Self::for_line)
            .ok_or_else(|| "vowifi_line_not_found".to_string())?;
        ensure_vowifi_mt_listener(app, &scope);
        Ok(scope)
    }

    fn line_id(&self) -> &str {
        &self.line_id
    }

    fn runtime(&self) -> &Arc<crate::connectivity::modems::ims::vowifi::runtime::VowifiRuntime> {
        &self.runtime
    }

    fn is_present(&self) -> bool {
        self.line.binding().present
    }

    fn line(&self) -> &Arc<crate::services::line_registry::LineRuntime> {
        &self.line
    }

    /// The modem this line owns, when the line is actually present. `None` means
    /// there is nothing to act on, which callers treat as a no-op rather than
    /// falling back to some other baseband.
    fn modem_path(&self) -> Option<String> {
        let binding = self.line.binding();
        binding.present.then_some(binding.modem_path)
    }

    /// The connect guard is per line, so two lines can dial their ePDGs at the
    /// same time while each line still rejects a second concurrent connect.
    fn try_connect_lock(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.line.vowifi_connect_lock.try_lock().ok()
    }

    async fn status(&self) -> VowifiStatusResponse {
        self.runtime.snapshot().await.status_response()
    }
}

struct VowifiRestoreClaim(Arc<crate::services::line_registry::LineRuntime>);

impl VowifiRestoreClaim {
    fn acquire(scope: &VowifiScope) -> Option<Self> {
        if scope.line.begin_vowifi_restore() {
            Some(Self(Arc::clone(&scope.line)))
        } else {
            None
        }
    }
}

impl Drop for VowifiRestoreClaim {
    fn drop(&mut self) {
        self.0.finish_vowifi_restore();
    }
}

fn vowifi_restore_intent_enabled(app: &AppState, workflow: &VowifiRestoreWorkflow) -> bool {
    let profile = app.config_manager.get_line_profile(&workflow.line_id);
    profile.enabled && profile.vowifi.enabled
}

async fn reset_vowifi_runtime_for_scope(
    app: &AppState,
    scope: &VowifiScope,
    reason: &str,
) -> VowifiStatusResponse {
    clear_live_runtime_for_line(scope.line_id()).await;
    let snapshot = scope.runtime().reset_runtime(reason).await;
    let status = snapshot.status_response();
    persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
    status
}

async fn restore_cellular_and_reset_vowifi(
    app: &AppState,
    scope: &VowifiScope,
    reason: &str,
) -> VowifiStatusResponse {
    let current = scope.status().await;
    let profile_meta = current.profile.profile.as_ref();
    let profile_id = profile_meta.map(|p| p.profile_id);

    // 1. IPSEC Event: 发送 IKEv2 INFORMATIONAL 报文，拆除全部 ESP 安全关联并注销会话
    let _ = app
        .database
        .insert_vowifi_runtime_event(crate::platform::db::NewVowifiRuntimeEvent {
            line_id: scope.line_id(),
            trace_id: Some("runtime-stop"),
            level: "info",
            phase: "connection_stop",
            profile_id,
            event_type: "ike_teardown",
            detail_json: "{}",
        });

    // Stopping VoWiFi is not permission to enable RF either. Only restore a
    // separately saved data intent, subject to the latest flight-mode gate.
    restore_cellular_data_after_vowifi(app, scope).await;

    // 2. SMS Event: 非 3GPP 短信路径已释放；不代表蜂窝已驻网或已承接短信。
    let _ = app
        .database
        .insert_vowifi_runtime_event(crate::platform::db::NewVowifiRuntimeEvent {
            line_id: scope.line_id(),
            trace_id: Some("runtime-stop"),
            level: "info",
            phase: "connection_stop",
            profile_id,
            event_type: "sms_path_released",
            detail_json: "{}",
        });

    let status = reset_vowifi_runtime_for_scope(app, scope, reason).await;

    // 3. SYS Event: WiFi Calling 核心服务运行时已停止
    let _ = app
        .database
        .insert_vowifi_runtime_event(crate::platform::db::NewVowifiRuntimeEvent {
            line_id: scope.line_id(),
            trace_id: Some("runtime-stop"),
            level: "info",
            phase: "connection_stop",
            profile_id,
            event_type: "runtime_stop",
            detail_json: "{}",
        });

    status
}

async fn stop_vowifi_and_restore_cellular(
    app: &AppState,
    scope: &VowifiScope,
    reason: &str,
) -> VowifiStatusResponse {
    let _transition = scope.line.ims_registration.transition_lock.lock().await;
    let _ = disable_vowifi_connection_for_scope(app, scope);
    scope
        .line
        .ims_registration
        .park(crate::connectivity::core::ims_access::ImsAccess::Wlan)
        .await;
    let _connect = scope.line.vowifi_connect_lock.lock().await;
    restore_cellular_and_reset_vowifi(app, scope, reason).await
}

/// Turn off the VoWiFi connection intent for exactly one line.
fn disable_vowifi_connection_for_scope(app: &AppState, scope: &VowifiScope) -> Result<(), String> {
    app.config_manager
        .set_line_vowifi_connection_enabled(scope.line_id(), false)
        .map(|_| ())
}

fn spawn_vowifi_profile_switch_restore(app: AppState, switch_token: String, line_id: String) {
    let line_enabled = app.config_manager.get_line_profile(&line_id).vowifi.enabled;
    if !line_enabled {
        return;
    }
    tokio::spawn(async move {
        run_vowifi_restore_workflow(
            app,
            VowifiRestoreWorkflow::profile_switch(switch_token, line_id),
        )
        .await;
    });
}

#[derive(Clone)]
struct VowifiRestoreWorkflow {
    trigger: VowifiRestoreTrigger,
    line_id: String,
    initial_delay: Duration,
    connect_attempts: u8,
    connect_retry_delay: Duration,
    start_reason: &'static str,
    disabled_reason: &'static str,
}

#[derive(Clone)]
enum VowifiRestoreTrigger {
    ProfileSwitch { switch_token: String },
    BootAutoRestore,
}

impl VowifiRestoreWorkflow {
    fn profile_switch(switch_token: String, line_id: String) -> Self {
        Self {
            trigger: VowifiRestoreTrigger::ProfileSwitch { switch_token },
            line_id,
            initial_delay: Duration::from_secs(VOWIFI_PROFILE_SWITCH_RESTORE_INITIAL_DELAY_SECS),
            connect_attempts: 1,
            connect_retry_delay: Duration::from_secs(
                VOWIFI_PROFILE_SWITCH_CONNECT_RETRY_DELAY_SECS,
            ),
            start_reason: "vowifi_profile_switch_teardown",
            disabled_reason: "vowifi_profile_switch_connection_disabled",
        }
    }

    fn boot_auto_restore(config: &AutoRestoreConfig, line_id: String) -> Self {
        Self {
            trigger: VowifiRestoreTrigger::BootAutoRestore,
            line_id,
            initial_delay: Duration::from_secs(config.initial_delay_secs.clamp(30, 300)),
            connect_attempts: 1,
            connect_retry_delay: Duration::from_secs(config.retry_delay_secs.clamp(10, 180)),
            start_reason: "vowifi_auto_restore_start",
            disabled_reason: "vowifi_auto_restore_connection_disabled",
        }
    }

    fn switch_token(&self) -> Option<&str> {
        match &self.trigger {
            VowifiRestoreTrigger::ProfileSwitch { switch_token } => Some(switch_token.as_str()),
            VowifiRestoreTrigger::BootAutoRestore => None,
        }
    }

    fn is_profile_switch(&self) -> bool {
        matches!(self.trigger, VowifiRestoreTrigger::ProfileSwitch { .. })
    }

    fn label(&self) -> &'static str {
        match self.trigger {
            VowifiRestoreTrigger::ProfileSwitch { .. } => "profile_switch",
            VowifiRestoreTrigger::BootAutoRestore => "boot_auto_restore",
        }
    }
}

async fn run_vowifi_restore_workflow(app: AppState, workflow: VowifiRestoreWorkflow) {
    let scope = match VowifiScope::resolve(&app, &workflow.line_id).await {
        Ok(scope) => scope,
        Err(error) => {
            warn!(line_id = %workflow.line_id, error = %error, "Skipping WiFi Calling restore for an unknown line");
            persist_optional_vowifi_restore_phase(
                &app,
                &workflow,
                RestorePhase::Failed,
                Instant::now(),
                false,
                false,
                Some(&error),
                0,
            );
            return;
        }
    };
    let Some(_claim) = VowifiRestoreClaim::acquire(&scope) else {
        return;
    };

    if !vowifi_restore_intent_enabled(&app, &workflow) {
        persist_optional_vowifi_restore_phase(
            &app,
            &workflow,
            RestorePhase::Failed,
            Instant::now(),
            false,
            false,
            Some("vowifi_connection_disabled"),
            0,
        );
        let _ = stop_vowifi_and_restore_cellular(&app, &scope, workflow.disabled_reason).await;
        return;
    }

    // The access policy can park this leg even though the line's VoWiFi switch
    // is on: `CellularPreferred` keeps WLAN down while the cellular leg is
    // usable. Asked in the bring-up form, so "WLAN is not up yet" is not itself
    // the reason for refusing. The user's enable intent is left untouched --
    // flipping the preference must be enough to bring this leg back.
    let wlan_decision = line_ims_access_permits_bringup(
        &app,
        scope.line(),
        crate::connectivity::core::ims_access::ImsAccess::Wlan,
    )
    .await;
    if !wlan_decision.permits(crate::connectivity::core::ims_access::ImsAccess::Wlan)
        && !crate::connectivity::modems::ims::vowifi::live::live_ims_registration_valid_for_line(
            scope.line_id(),
        )
        .await
    {
        tracing::debug!(
            line_id = %workflow.line_id,
            reason = wlan_decision.code,
            "Skipping WiFi Calling restore: IMS access policy does not permit the WLAN leg"
        );
        return;
    }

    if workflow.is_profile_switch() {
        let _transition = scope.line.ims_registration.transition_lock.lock().await;
        if line_has_call_blocking_ims_switch(&app, scope.line_id()).await {
            scope.line.ims_registration.defer_switch_for_call();
            return;
        }
        if !apply_line_ims_access_policy_locked(
            &app,
            scope.line(),
            Some(crate::connectivity::core::ims_access::ImsAccess::Wlan),
        )
        .await
        {
            return;
        }
        scope
            .line
            .ims_registration
            .park(crate::connectivity::core::ims_access::ImsAccess::Wlan)
            .await;
        let _connect = scope.line.vowifi_connect_lock.lock().await;
        persist_optional_vowifi_restore_phase(
            &app,
            &workflow,
            RestorePhase::TeardownVowifi,
            Instant::now(),
            false,
            false,
            None,
            0,
        );
        let _ = reset_vowifi_runtime_for_scope(&app, &scope, workflow.start_reason).await;
    }

    persist_optional_vowifi_restore_phase(
        &app,
        &workflow,
        RestorePhase::CardResetSettling,
        Instant::now(),
        false,
        false,
        None,
        0,
    );
    tokio::time::sleep(workflow.initial_delay).await;

    // Explicit disable and physical removal both cancel a pending delayed
    // restore. A removed card keeps its persisted intent so the hotplug
    // reconciler can try again when the same stable line returns.
    if !vowifi_restore_intent_enabled(&app, &workflow) || !scope.is_present() {
        return;
    }

    if let Err(error) = configure_vowifi_live_overrides(&app, &scope).await {
        persist_optional_vowifi_restore_phase(
            &app,
            &workflow,
            RestorePhase::Failed,
            Instant::now(),
            false,
            false,
            Some(&error),
            0,
        );
        return;
    }

    let attempts = app
        .config_manager
        .get_line_profile(scope.line_id())
        .vowifi
        .profile_selection
        .attempts
        .len()
        .max(1) as u8;
    let runtime_started_at = Instant::now();
    persist_optional_vowifi_restore_phase(
        &app,
        &workflow,
        RestorePhase::RuntimeRestore,
        runtime_started_at,
        true,
        true,
        None,
        0,
    );
    let last_status =
        connect_vowifi_on_line(&app, &scope, attempts, workflow.connect_retry_delay, false).await;
    let readiness = &last_status.readiness;
    if readiness.sms_ready {
        persist_optional_vowifi_restore_phase(
            &app,
            &workflow,
            RestorePhase::SmsReady,
            runtime_started_at,
            readiness.identity_ready,
            readiness.sim_auth_ready,
            None,
            attempts.saturating_sub(1),
        );
        info!(
            trigger = workflow.label(),
            "WiFi Calling restore workflow completed"
        );
        return;
    }

    if vowifi_restore_reason_is_soft_retry(last_status.degraded_reason.as_deref()) {
        info!(
            trigger = workflow.label(),
            reason = last_status.degraded_reason.as_deref().unwrap_or("unknown"),
            "WiFi Calling restore workflow left active connection attempt in charge"
        );
        return;
    }
    if !scope.is_present() || !vowifi_restore_intent_enabled(&app, &workflow) {
        return;
    }
    let readiness = &last_status.readiness;
    persist_optional_vowifi_restore_phase(
        &app,
        &workflow,
        RestorePhase::Failed,
        Instant::now(),
        readiness.identity_ready,
        readiness.sim_auth_ready,
        last_status.degraded_reason.as_deref(),
        attempts,
    );
    warn!(
        trigger = workflow.label(),
        reason = last_status.degraded_reason.as_deref().unwrap_or("unknown"),
        "WiFi Calling restore workflow failed after retries"
    );
    // Preserve the user's enable intent but mark this restore budget as
    // exhausted. The outer 10-second scheduler must not create a fresh budget
    // forever. A config edit, explicit off/on, profile switch, or process
    // restart clears the marker and permits a new bounded batch.
    let _transition = scope.line.ims_registration.transition_lock.lock().await;
    if crate::connectivity::modems::ims::vowifi::live::live_ims_registration_valid_for_line(
        scope.line_id(),
    )
    .await
        || line_has_call_blocking_ims_switch(&app, scope.line_id()).await
    {
        return;
    }
    scope
        .line
        .ims_registration
        .park(crate::connectivity::core::ims_access::ImsAccess::Wlan)
        .await;
    let _connect = scope.line.vowifi_connect_lock.lock().await;
    let _ =
        restore_cellular_and_reset_vowifi(&app, &scope, VOWIFI_AUTO_RESTORE_EXHAUSTED_REASON).await;
}

async fn wait_for_vowifi_identity_gate(
    app: &AppState,
    scope: &VowifiScope,
    workflow: Option<&VowifiRestoreWorkflow>,
    retry_count: u8,
) -> VowifiStatusResponse {
    let mut last_status = disabled_vowifi_status("identity_refresh_not_attempted");
    for gate_attempt in 1..=VOWIFI_RESTORE_IDENTITY_GATE_ATTEMPTS.max(1) {
        let phase_started_at = Instant::now();
        let snapshot = scope
            .runtime()
            .refresh_identity_with_timeout(
                &app.dbus_conn,
                Duration::from_secs(VOWIFI_SIM_IDENTITY_TIMEOUT_SECS),
            )
            .await;
        last_status = snapshot.status_response();
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &last_status);
        let identity_ready = last_status.readiness.identity_ready;
        let profile_matched = last_status.readiness.profile_matched;
        let degraded_reason = if identity_ready && profile_matched {
            None
        } else if !identity_ready {
            Some("identity_refresh_not_ready")
        } else {
            Some("profile_not_matched")
        };
        if let Some(workflow) = workflow {
            persist_optional_vowifi_restore_phase(
                app,
                workflow,
                RestorePhase::IdentityRefresh,
                phase_started_at,
                identity_ready,
                false,
                degraded_reason,
                retry_count,
            );
        }
        if identity_ready && profile_matched {
            return last_status;
        }
        if gate_attempt < VOWIFI_RESTORE_IDENTITY_GATE_ATTEMPTS {
            tokio::time::sleep(Duration::from_secs(VOWIFI_RESTORE_IDENTITY_GATE_DELAY_SECS)).await;
        }
    }

    if last_status.degraded_reason.is_none() {
        last_status.degraded_reason = Some(if !last_status.readiness.identity_ready {
            "identity_refresh_not_ready".to_string()
        } else {
            "profile_not_matched".to_string()
        });
    }
    persist_vowifi_runtime_snapshot(app, scope.line_id(), &last_status);
    last_status
}

async fn wait_for_vowifi_sim_auth_gate(
    app: &AppState,
    scope: &VowifiScope,
    workflow: Option<&VowifiRestoreWorkflow>,
    retry_count: u8,
) -> Result<(), VowifiStatusResponse> {
    let sim_auth_started_at = Instant::now();
    if let Some(workflow) = workflow {
        persist_optional_vowifi_restore_phase(
            app,
            workflow,
            RestorePhase::SimAuthGate,
            sim_auth_started_at,
            true,
            false,
            None,
            retry_count,
        );
    }

    if let Err(err) = verify_live_sim_auth_access_for_line(scope.line_id()).await {
        let mut status = scope.status().await;
        status.degraded_reason = Some(err.reason);
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
        if let Some(workflow) = workflow {
            persist_optional_vowifi_restore_phase(
                app,
                workflow,
                RestorePhase::SimAuthGate,
                sim_auth_started_at,
                status.readiness.identity_ready,
                false,
                status.degraded_reason.as_deref(),
                retry_count,
            );
        }
        return Err(status);
    }

    if let Some(workflow) = workflow {
        persist_optional_vowifi_restore_phase(
            app,
            workflow,
            RestorePhase::SimAuthGate,
            sim_auth_started_at,
            true,
            true,
            None,
            retry_count,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn persist_optional_vowifi_restore_phase(
    app: &AppState,
    workflow: &VowifiRestoreWorkflow,
    switch_phase: RestorePhase,
    phase_started_at: Instant,
    identity_ready: bool,
    sim_auth_ready: bool,
    degraded_reason: Option<&str>,
    retry_count: u8,
) {
    if let Some(switch_token) = workflow.switch_token() {
        persist_vowifi_restore_phase(
            app,
            &workflow.line_id,
            switch_token,
            switch_phase.as_str(),
            phase_started_at,
            identity_ready,
            sim_auth_ready,
            degraded_reason,
            retry_count,
        );
    }
}

async fn pause_cellular_data_for_vowifi(app: &AppState, scope: &VowifiScope) -> Result<(), String> {
    // SIM access for VoWiFi is not permission to enable cellular RF. If a
    // device cannot authenticate with RF off, report the SIM access failure;
    // do not secretly cancel flight mode or enable a previously disabled modem.
    let binding = scope.line().binding();
    if !binding.present || !binding_has_baseband(&binding) {
        return Ok(());
    }
    stop_line_data_runtime(app, scope.line()).await;
    Ok(())
}

async fn restore_cellular_data_after_vowifi(app: &AppState, scope: &VowifiScope) {
    // Whether cellular data comes back is this line's own setting, not a global
    // one: a second SIM that never had data enabled must not get it here.
    let line_profile = app.config_manager.get_line_profile(scope.line_id());
    let should_restore_data =
        line_profile.data_connection_enabled && !line_profile.airplane_mode_enabled;
    if !should_restore_data {
        return;
    }
    if let Some(line) = app.line_registry.get(scope.line_id()).await {
        if let Err(err) = start_line_data_runtime(app, &line).await {
            warn!(error = %err, "Failed to restore cellular data after WiFi Calling");
        }
    }
}

fn vowifi_profile_batch_stops_register_negotiation(reason: Option<&str>) -> bool {
    reason.is_some_and(
        crate::connectivity::modems::ims::vowifi::live::register_reason_blocks_profile_fallback,
    )
}

async fn attempt_vowifi_connect_once(
    app: &AppState,
    scope: &VowifiScope,
    refresh_identity: bool,
) -> VowifiStatusResponse {
    if refresh_identity {
        scope
            .runtime()
            .refresh_identity_with_timeout(
                &app.dbus_conn,
                std::time::Duration::from_secs(VOWIFI_SIM_IDENTITY_TIMEOUT_SECS),
            )
            .await;
    }
    let snapshot = scope
        .runtime()
        .connect_live_with_stage_timeout(
            Some(&app.database),
            std::time::Duration::from_secs(VOWIFI_LIVE_STAGE_TIMEOUT_SECS),
        )
        .await;
    let status = snapshot.status_response();
    persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
    status
}

/// Publish the immutable SIM-bound connection snapshot before profile matching
/// starts. Manual connects and boot/profile restores must both do this so a
/// presented IMSI behaves consistently after restart.
async fn configure_vowifi_live_overrides(
    app: &AppState,
    scope: &VowifiScope,
) -> Result<(), String> {
    let line_id = scope.line_id().to_string();
    let line_config = app.config_manager.get_line_profile(&line_id).vowifi;
    let (_, sim_override) = ims_override_for_line(app, &line_id).await?;
    let device_imei = app
        .line_registry
        .get(&line_id)
        .await
        .map(|line| line.binding().equipment_identifier.clone());
    crate::connectivity::modems::ims::vowifi::live::configure_live_network_overrides_with_device_imei(
        &line_id,
        &line_config,
        Some(&sim_override),
        device_imei.as_deref(),
    )
}

async fn select_vowifi_profile_candidate(
    app: &AppState,
    scope: &VowifiScope,
    candidate: &ImsProfileCandidate,
) -> Result<(), String> {
    let modem_path = scope
        .modem_path()
        .ok_or_else(|| "vowifi_line_not_present".to_string())?;
    let identity = sim_identity_for_modem(app.dbus_conn.as_ref(), &modem_path)
        .await
        .ok_or_else(|| "vowifi_sim_identity_not_ready".to_string())?;
    let imsi = crate::connectivity::modems::ims::vowifi::live::effective_imsi_for_line(
        scope.line_id(),
        &identity.imsi,
    );
    let legacy_pinned_profile_id =
        crate::connectivity::modems::ims::vowifi::live::line_pinned_profile_id(scope.line_id());
    let resolved = profile_store(app)
        .resolve_vowifi_candidate(
            candidate,
            legacy_pinned_profile_id.as_deref(),
            &imsi,
            Some(&identity.operator_id),
        )?
        .ok_or_else(|| format!("vowifi_profile_not_resolved:{}", candidate.source.as_str()))?;
    crate::connectivity::modems::ims::vowifi::live::configure_live_profile_selection(
        scope.line_id(),
        LiveSelectedProfile {
            profile: resolved.profile,
            source: resolved.origin.as_str().to_string(),
            fallback_reason: resolved.fallback_reason,
        },
    )
}

#[cfg(test)]
pub(crate) async fn connect_vowifi_wait_test(app: &AppState, line: Arc<crate::services::line_registry::LineRuntime>) -> VowifiStatusResponse {
    connect_vowifi_on_line(app, &VowifiScope::for_line(line), 3, Duration::ZERO, false).await
}

async fn connect_vowifi_on_line(
    app: &AppState,
    scope: &VowifiScope,
    attempts: u8,
    retry_delay: std::time::Duration,
    fallback_to_cellular_on_failure: bool,
) -> VowifiStatusResponse {
    if !scope.is_present() {
        return disabled_vowifi_status("vowifi_line_not_present");
    }
    if let Some(wait) = crate::connectivity::modems::ims::vowifi::live::live_reg_event_retry_remaining_for_line(scope.line_id()).await {
        let mut status = scope.status().await;
        status.degraded_reason = Some(if wait == std::time::Duration::MAX {
            "ims_reg_event_recovery_stopped".to_string()
        } else {
            format!("ims_reg_event_recovery_wait:retry_after_seconds={}", wait.as_secs().saturating_add(1))
        });
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
        return status;
    }
    if let Some(status) = vowifi_register_wait_status(app, scope).await { return status; }
    let Ok(_transition_guard) = scope.line.ims_registration.transition_lock.try_lock() else {
        let mut status = scope.status().await;
        status.degraded_reason = Some("ims_access_transition_in_progress".to_string());
        return status;
    };
    if !apply_line_ims_access_policy_locked(
        app,
        scope.line(),
        Some(crate::connectivity::core::ims_access::ImsAccess::Wlan),
    )
    .await
    {
        let mut status = scope.status().await;
        status.degraded_reason = Some("ims_access_registration_parked".to_string());
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
        return status;
    }
    let operator_ready =
        crate::connectivity::modems::ims::vowifi::operator::operator_link_for_line(scope.line_id())
            .is_available();
    let refresh_due =
        crate::connectivity::modems::ims::vowifi::live::live_ims_registration_refresh_due_for_line(
            scope.line_id(),
        )
        .await;
    let current = scope.status().await;
    if current.readiness.sms_ready && operator_ready && !refresh_due {
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &current);
        return current;
    }
    if live_ims_refresh_rebuild_pending_for_line(scope.line_id()).await {
        if line_has_protected_active_call(app, scope.line_id()).await {
            let mut status = current;
            status.degraded_reason =
                Some("vowifi_registration_refresh_rebuild_pending_active_call".to_string());
            persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
            return status;
        }
        // The terminal-call path normally owns this transition. If a caller
        // reaches connect after the last call has already disappeared, queue the
        // same one-line rebuild here rather than attempting another refresh.
        spawn_pending_vowifi_rebuild(app, scope.line_id());
        let mut status = current;
        status.degraded_reason = Some("vowifi_registration_refresh_rebuild_pending".to_string());
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
        return status;
    }

    // Resolve and publish SIM-bound values only after proving that this call is
    // starting a new session. PATCHing SimOverrideStore while a session is
    // active therefore cannot alter its IKE/REGISTER refresh behavior.
    if let Err(error) = configure_vowifi_live_overrides(app, scope).await {
        let mut status = disabled_vowifi_status("vowifi_line_network_config_invalid");
        status.degraded_reason = Some(error);
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
        return status;
    }

    let Some(_connect_guard) = scope.try_connect_lock() else {
        let mut status = scope.status().await;
        if !status.readiness.sms_ready {
            status.degraded_reason = Some("vowifi_connect_already_running".to_string());
        }
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
        return status;
    };

    let current = scope.status().await;
    let operator_ready =
        crate::connectivity::modems::ims::vowifi::operator::operator_link_for_line(scope.line_id())
            .is_available();
    let refresh_due =
        crate::connectivity::modems::ims::vowifi::live::live_ims_registration_refresh_due_for_line(
            scope.line_id(),
        )
        .await;
    let refresh_failure_count = live_ims_refresh_failure_count_for_line(scope.line_id()).await;
    let refresh_cycle = refresh_due
        && operator_ready
        && (current.readiness.ims_registered || refresh_failure_count > 0);
    if current.readiness.sms_ready && operator_ready && !refresh_due {
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &current);
        return current;
    }
    if live_ims_refresh_rebuild_pending_for_line(scope.line_id()).await {
        if line_has_protected_active_call(app, scope.line_id()).await {
            let mut status = current;
            status.degraded_reason =
                Some("vowifi_registration_refresh_rebuild_pending_active_call".to_string());
            persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
            return status;
        }
        spawn_pending_vowifi_rebuild(app, scope.line_id());
        let mut status = current;
        status.degraded_reason = Some("vowifi_registration_refresh_rebuild_pending".to_string());
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
        return status;
    }
    if refresh_cycle {
        // Keep the ePDG/IKE/ESP path and the old operator channel alive while
        // the refresh-specific REGISTER is retried. The operator layer already
        // defers channel handover when a call is active.
        scope
            .runtime()
            .prepare_live_ims_registration_refresh("vowifi_registration_refresh_due")
            .await;
    } else if !operator_ready
        && (current.readiness.ims_registered
            || current.readiness.sms_ready
            || current.readiness.voice_ready)
    {
        // The SIP task clears the operator link when REGISTER expires, while
        // the runtime snapshot still contains the last successful readiness.
        // There is no safe channel to refresh on, so a genuinely expired access
        // leg still gets the old full teardown path.
        let _ = reset_vowifi_runtime_for_scope(app, scope, "vowifi_registration_expired").await;
    }

    if let Err(err) = pause_cellular_data_for_vowifi(app, scope).await {
        let mut status = disabled_vowifi_status("vowifi_cellular_data_pause_failed");
        status.degraded_reason = Some(format!("vowifi_cellular_data_pause_failed:{err}"));
        persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
        return status;
    }

    let profile_candidates = app
        .config_manager
        .get_line_profile(scope.line_id())
        .vowifi
        .profile_selection
        .attempts;
    let attempts = if refresh_cycle {
        attempts.max(1)
    } else {
        profile_candidates.len().max(1) as u8
    };
    let mut last_status = disabled_vowifi_status("vowifi_connect_not_attempted");
    for attempt in 1..=attempts {
        // Recheck before selecting/resetting another profile, not merely before
        // its SIP send. Waiting does not consume a new attempt or data action.
        if let Some(status) = vowifi_register_wait_status(app, scope).await { return status; }
        let candidate = (!refresh_cycle)
            .then(|| profile_candidates.get(usize::from(attempt - 1)))
            .flatten();
        if let Some(candidate) = candidate {
            if attempt > 1 {
                let _ =
                    reset_vowifi_runtime_for_scope(app, scope, "vowifi_profile_candidate_changed")
                        .await;
            }
            if let Err(error) = select_vowifi_profile_candidate(app, scope, candidate).await {
                last_status = disabled_vowifi_status("vowifi_profile_candidate_failed");
                last_status.degraded_reason = Some(error.clone());
                persist_vowifi_runtime_snapshot(app, scope.line_id(), &last_status);
                warn!(
                    line_id = scope.line_id(),
                    attempt,
                    requested_profile_source = candidate.source.as_str(),
                    requested_profile_id = ?candidate.profile_id,
                    error = %error,
                    "WiFi Calling profile candidate could not be resolved"
                );
                if attempt < attempts {
                    tokio::time::sleep(retry_delay).await;
                }
                continue;
            }
        }

        let prepared = wait_for_vowifi_identity_gate(app, scope, None, attempt - 1).await;
        if !prepared.readiness.identity_ready || !prepared.readiness.profile_matched {
            last_status = prepared;
            if attempt < attempts {
                tokio::time::sleep(retry_delay).await;
            }
            continue;
        }
        if let Err(status) = wait_for_vowifi_sim_auth_gate(app, scope, None, attempt - 1).await {
            last_status = status;
            if attempt < attempts {
                tokio::time::sleep(retry_delay).await;
            }
            continue;
        }

        let profile_id = prepared
            .profile
            .profile
            .as_ref()
            .map(|profile| profile.profile_id);
        let _ =
            app.database
                .insert_vowifi_runtime_event(crate::platform::db::NewVowifiRuntimeEvent {
                    line_id: scope.line_id(),
                    trace_id: Some("runtime-connect"),
                    level: "info",
                    phase: "connect_start",
                    profile_id,
                    event_type: "connect_start",
                    detail_json: "{}",
                });
        info!(
            attempt = attempt,
            attempts = attempts,
            requested_profile_source = candidate.map(|value| value.source.as_str()),
            requested_profile_id = ?candidate.and_then(|value| value.profile_id.as_deref()),
            "WiFi Calling connection attempt started"
        );
        last_status = attempt_vowifi_connect_once(app, scope, false).await;
        if let Some(recovery) = last_status.register_recovery {
            if refresh_cycle && recovery.attempted {
                // Typed control evidence, not diagnostics or a reason-string
                // guess. Count this real failure once even if a short wait has
                // already elapsed while returning through the API.
                let reason = last_status.degraded_reason.as_deref().unwrap_or("vowifi_registration_refresh_failed");
                if matches!(record_live_ims_refresh_failure(scope.line_id(), reason).await,
                    LiveImsRefreshFailureDecision::RebuildAccess) {
                    mark_live_ims_refresh_rebuild_pending(scope.line_id()).await;
                }
            }
            if let Some(wait_status) = vowifi_register_wait_status(app, scope).await { return wait_status; }
            if refresh_cycle {
                last_status.degraded_reason = Some(format!("vowifi_registration_refresh_retry_pending:{}",
                    last_status.degraded_reason.as_deref().unwrap_or("vowifi_registration_refresh_failed")));
            }
            return last_status;
        }
        if last_status.readiness.sms_ready {
            return last_status;
        }
        if vowifi_profile_batch_stops_register_negotiation(last_status.degraded_reason.as_deref()) {
            // Neither another profile nor a fresh ESP/header ladder may reset
            // a lease budget, even when the last result was 400/transport loss.
            break;
        }
        if attempt < attempts {
            tokio::time::sleep(retry_delay).await;
        }
    }

    if refresh_cycle {
        // A refresh cycle may contain several socket/header attempts. Count the
        // exhausted cycle once, rather than treating every internal attempt as
        // a separate access failure. The first two failed cycles deliberately
        // retain ePDG/IKE/ESP so the next REGISTER can reuse the live access leg.
        let refresh_reason = last_status
            .degraded_reason
            .clone()
            .as_deref()
            .filter(|reason| !reason.trim().is_empty())
            .unwrap_or("vowifi_registration_refresh_failed")
            .to_string();
        let decision = record_live_ims_refresh_failure(scope.line_id(), &refresh_reason).await;
        match decision {
            LiveImsRefreshFailureDecision::Retry => {
                let mut status = last_status;
                status.degraded_reason = Some(format!(
                    "vowifi_registration_refresh_retry_pending:{refresh_reason}"
                ));
                persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
                return status;
            }
            LiveImsRefreshFailureDecision::RebuildAccess => {
                if line_has_protected_active_call(app, scope.line_id()).await {
                    mark_live_ims_refresh_rebuild_pending(scope.line_id()).await;
                    let mut status = last_status;
                    status.degraded_reason = Some(format!(
                        "vowifi_registration_refresh_rebuild_pending:{refresh_reason}"
                    ));
                    persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
                    return status;
                }

                let rebuild_reason = format!(
                    "vowifi_registration_refresh_rebuild_after_{}failures:{refresh_reason}",
                    LIVE_IMS_REFRESH_REBUILD_FAILURES
                );
                warn!(
                    line_id = scope.line_id(),
                    failures = LIVE_IMS_REFRESH_REBUILD_FAILURES,
                    reason = refresh_reason,
                    "VoWiFi IMS refresh failure threshold reached; rebuilding access"
                );
                last_status = if fallback_to_cellular_on_failure {
                    restore_cellular_and_reset_vowifi(
                        app,
                        scope,
                        VOWIFI_AUTO_RESTORE_EXHAUSTED_REASON,
                    )
                    .await
                } else {
                    reset_vowifi_runtime_for_scope(app, scope, &rebuild_reason).await
                };
                return last_status;
            }
            LiveImsRefreshFailureDecision::RebuildPending => {
                // Another path may have marked this line pending between the
                // entry check and the failure accounting. Never tear down a
                // session in that state; let the terminal-call path retry the
                // rebuild once media is no longer protected.
                let mut status = last_status;
                status.degraded_reason = Some(format!(
                    "vowifi_registration_refresh_rebuild_pending:{refresh_reason}"
                ));
                persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
                return status;
            }
        }
    }

    if fallback_to_cellular_on_failure {
        let fallback_reason = last_status
            .degraded_reason
            .as_deref()
            .map(|reason| format!("vowifi_connect_failed_cellular_fallback:{reason}"))
            .unwrap_or_else(|| "vowifi_connect_failed_cellular_fallback".to_string());
        warn!(
            reason = fallback_reason.as_str(),
            "WiFi Calling connection attempts exhausted; falling back to cellular"
        );
        // Preserve the configured enable intent, but expose only the bounded
        // retry result in runtime status. The detailed terminal reason above is
        // retained in logs and runtime events.
        last_status =
            restore_cellular_and_reset_vowifi(app, scope, VOWIFI_AUTO_RESTORE_EXHAUSTED_REASON)
                .await;
    }
    last_status
}

#[derive(Deserialize)]
pub struct VowifiListQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    pub trace_id: Option<String>,
    pub live: Option<bool>,
}

#[derive(Deserialize, Default)]
pub struct VowifiStatusQuery {
    #[serde(default)]
    pub live: Option<bool>,
}

#[derive(Deserialize)]
pub struct VowifiControlToggleRequest {
    pub enabled: bool,
}

// ===================== VoLTE handlers (stage 1 skeleton) =====================

#[derive(Deserialize)]
pub struct CellularImsControlToggleRequest {
    pub enabled: bool,
}

#[derive(Debug, serde::Serialize, Default)]
pub struct CellularImsLineControlResponse {
    pub modem: crate::hardware::cellular::control::ModemBinding,
    pub profile: LineProfileConfig,
    pub runtime: crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus,
    /// Passive adapter support, not proof of current bearer/network readiness.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bearer_capabilities: Option<crate::hardware::devices::transport::ImsBearerCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
}

#[derive(Debug, Default, serde::Serialize)]
pub struct VowifiLineConfigResponse {
    pub line_id: String,
    pub modem: crate::hardware::cellular::control::ModemBinding,
    pub config: LineVowifiConfig,
    pub runtime_phase: String,
    pub runtime_stage: String,
    pub runtime_registered: bool,
    pub runtime_restore_in_progress: bool,
    pub runtime_error: Option<String>,
    pub matched_profile_id: Option<String>,
    pub matched_profile_source: Option<String>,
    pub matched_profile_fallback_reason: Option<String>,
    pub diagnostics: crate::connectivity::core::registration_diagnostics::RegistrationDiagnostics,
}

async fn build_vowifi_line_response(
    app: &AppState,
    line: &crate::services::line_registry::LineRuntime,
) -> VowifiLineConfigResponse {
    let modem = line.binding();
    let config = app.config_manager.get_line_profile(&modem.line_id).vowifi;
    // Every line has a real runtime now, so report that line's own phase instead
    // of the old "only the primary line has a runtime" placeholder.
    let status = line.vowifi.snapshot().await.status_response();
    // The runtime snapshot records the last completed IMS stage, while the
    // operator link is the live source of truth for whether the REGISTER
    // channel still has a consumer.  A SIP registration can expire between
    // snapshot refreshes; do not report stale sms/voice readiness as active.
    let operator_ready =
        crate::connectivity::modems::ims::vowifi::operator::operator_link_for_line(&modem.line_id)
            .is_available();
    let (
        runtime_phase,
        runtime_stage,
        runtime_registered,
        runtime_error,
        matched_profile_id,
        matched_profile_source,
        matched_profile_fallback_reason,
    ) = {
        let stage = if !config.enabled {
            "disabled".to_string()
        } else if status.phase == "not_started" {
            "starting".to_string()
        } else if config.enabled && status.readiness.ims_registered && !operator_ready {
            "reconnecting".to_string()
        } else {
            status.phase.to_string()
        };
        (
            if config.enabled {
                status.phase.to_string()
            } else {
                "disabled".to_string()
            },
            stage,
            config.enabled && status.readiness.ims_registered && operator_ready,
            if !config.enabled {
                None
            } else if !operator_ready && status.readiness.ims_registered {
                Some("vowifi_registration_expired".to_string())
            } else {
                status.degraded_reason
            },
            status
                .profile
                .profile
                .map(|profile| profile.profile_id.to_string()),
            status.profile.profile_source,
            status.profile.profile_fallback_reason,
        )
    };
    VowifiLineConfigResponse {
        line_id: modem.line_id.clone(),
        modem,
        config,
        runtime_phase,
        runtime_stage,
        runtime_registered,
        runtime_restore_in_progress: line.vowifi_restore_in_progress(),
        runtime_error,
        matched_profile_id,
        matched_profile_source,
        matched_profile_fallback_reason,
        diagnostics: status.diagnostics,
    }
}

pub async fn get_vowifi_lines_handler(
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<Vec<VowifiLineConfigResponse>>>) {
    if let Err(error) = app.line_registry.refresh().await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiResponse::error(format!(
                "Failed to discover modems: {error}"
            ))),
        );
    }
    let lines = app.line_registry.all().await;
    let mut response = Vec::with_capacity(lines.len());
    for line in &lines {
        response.push(build_vowifi_line_response(&app, line).await);
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", response)),
    )
}

pub async fn get_vowifi_line_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<VowifiLineConfigResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_vowifi_line_response(&app, &line).await,
        )),
    )
}

pub async fn set_vowifi_line_config_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<LineVowifiConfig>,
) -> (StatusCode, Json<ApiResponse<VowifiLineConfigResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    if let Err((status, error)) = validate_vowifi_profile_selection_references(
        &profile_store(&app),
        &payload.profile_selection,
    ) {
        return (status, Json(ApiResponse::error(error)));
    }
    let saved = match app.config_manager.set_line_vowifi_config(&line_id, payload) {
        Ok(saved) => saved,
        Err(error) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::error(format!("Failed: {error}"))),
            )
        }
    };
    let scope = VowifiScope::for_line(Arc::clone(&line));
    {
        let _transition = scope.line.ims_registration.transition_lock.lock().await;
        scope
            .line
            .ims_registration
            .park(crate::connectivity::core::ims_access::ImsAccess::Wlan)
            .await;
        let _connect = scope.line.vowifi_connect_lock.lock().await;
        crate::connectivity::modems::ims::vowifi::live::forget_live_network_overrides(&line_id);
        let _ = reset_vowifi_runtime_for_scope(&app, &scope, "vowifi_config_updated").await;
    }
    if saved.enabled && saved.vowifi.enabled && line.binding().present {
        let connect_app = app.clone();
        tokio::spawn(async move {
            let _ = connect_vowifi_on_line(
                &connect_app,
                &scope,
                VOWIFI_MANUAL_CONNECT_ATTEMPTS,
                Duration::from_secs(VOWIFI_MANUAL_CONNECT_RETRY_DELAY_SECS),
                true,
            )
            .await;
        });
    }
    sync_line_video_capabilities(&app).await;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_vowifi_line_response(&app, &line).await,
        )),
    )
}

pub async fn set_vowifi_line_connection_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<VowifiControlToggleRequest>,
) -> (StatusCode, Json<ApiResponse<VowifiLineConfigResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let binding = line.binding();
    // Validate the future connection snapshot without replacing an active
    // session's immutable values. Publication happens inside the connect lock.
    if payload.enabled && binding.present {
        let mut next = app.config_manager.get_line_profile(&line_id).vowifi;
        next.enabled = true;
        let (_, sim_override) = match ims_override_for_line(&app, &line_id).await {
            Ok(resolved) => resolved,
            Err(error) => {
                return (
                    StatusCode::CONFLICT,
                    Json(ApiResponse::error(format!("Failed: {error}"))),
                );
            }
        };
        if let Err(error) =
            crate::connectivity::modems::ims::vowifi::live::validate_live_network_overrides(
                &next,
                Some(&sim_override),
            )
        {
            return (
                StatusCode::CONFLICT,
                Json(ApiResponse::error(format!("Failed: {error}"))),
            );
        }
    }
    if !payload.enabled {
        // Drop the overrides so a disabled line stops influencing anything.
        crate::connectivity::modems::ims::vowifi::live::forget_live_network_overrides(&line_id);
    }
    if let Err(error) = app
        .config_manager
        .set_line_vowifi_connection_enabled(&line_id, payload.enabled)
    {
        return (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {error}"))),
        );
    }
    sync_line_video_capabilities(&app).await;
    if !binding.present {
        return (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Saved; device offline",
                build_vowifi_line_response(&app, &line).await,
            )),
        );
    }
    // Connect/disconnect the line the request names. Lines no longer share a
    // runtime, so a secondary SIM can hold its own VoWiFi registration while the
    // primary one is up (or down).
    let scope = VowifiScope::for_line(Arc::clone(&line));
    if payload.enabled {
        let connect_app = app.clone();
        tokio::spawn(async move {
            let _ = connect_vowifi_on_line(
                &connect_app,
                &scope,
                VOWIFI_MANUAL_CONNECT_ATTEMPTS,
                Duration::from_secs(VOWIFI_MANUAL_CONNECT_RETRY_DELAY_SECS),
                true,
            )
            .await;
        });
    } else {
        let _transition = scope.line.ims_registration.transition_lock.lock().await;
        scope
            .line
            .ims_registration
            .park(crate::connectivity::core::ims_access::ImsAccess::Wlan)
            .await;
        let _connect = scope.line.vowifi_connect_lock.lock().await;
        let _ = reset_vowifi_runtime_for_scope(&app, &scope, "vowifi_line_disabled").await;
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_vowifi_line_response(&app, &line).await,
        )),
    )
}

pub async fn get_standalone_sim_slots_handler(
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<Vec<StandaloneSimSlotConfig>>>) {
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            app.config_manager.get_standalone_sim_slots(),
        )),
    )
}

pub async fn get_pcsc_readers_handler(
    State(_app): State<AppState>,
) -> (
    StatusCode,
    Json<ApiResponse<Vec<crate::hardware::devices::pcsc::PcscReaderInfo>>>,
) {
    match crate::hardware::devices::pcsc::discover_readers().await {
        Ok(readers) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", readers)),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {error}"))),
        ),
    }
}

pub async fn set_standalone_sim_slots_handler(
    State(app): State<AppState>,
    Json(payload): Json<Vec<StandaloneSimSlotConfig>>,
) -> (StatusCode, Json<ApiResponse<Vec<StandaloneSimSlotConfig>>>) {
    match app.config_manager.set_standalone_sim_slots(payload) {
        Ok(slots) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", slots)),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {error}"))),
        ),
    }
}

/// One line's eSIM management state: the persisted override plus whether the
/// hardware actually reports a eUICC, so the UI can render the "auto" case
/// without paying for an lpac probe on every refresh.
#[derive(Debug, Default, serde::Serialize)]
pub struct LineEsimControlResponse {
    pub line_id: String,
    /// `None` = auto (follow detection), `Some(true/false)` = explicit override.
    pub esim_control: Option<bool>,
    /// ModemManager's view of the card: "physical" / "esim" / "unknown".
    pub sim_type: String,
    /// "none" / "no-profiles" / "with-profiles" / "unknown".
    pub esim_status: String,
    /// Whether the discovered SIM advertises a eUICC chip.
    pub euicc_detected: bool,
    /// Effective result: may this line run lpac eSIM operations right now?
    pub esim_enabled: bool,
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct LineEsimControlRequest {
    /// Omit or send `null` to return the line to automatic detection.
    #[serde(default)]
    pub esim_control: Option<bool>,
}

fn build_line_esim_control_response(
    line_id: &str,
    esim_control: Option<bool>,
    binding: &crate::hardware::cellular::control::ModemBinding,
) -> LineEsimControlResponse {
    let euicc_detected = line_reports_euicc(binding);
    LineEsimControlResponse {
        line_id: line_id.to_string(),
        esim_control,
        sim_type: binding.sim_type.clone(),
        esim_status: binding.esim_status.clone(),
        euicc_detected,
        esim_enabled: esim_control.unwrap_or(euicc_detected),
    }
}

/// GET /api/modem/lines/{line_id}/esim-control
pub async fn get_line_esim_control_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<LineEsimControlResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let esim_control = app.config_manager.get_line_profile(&line_id).esim_control;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_line_esim_control_response(&line_id, esim_control, &line.binding()),
        )),
    )
}

/// POST /api/modem/lines/{line_id}/esim-control
pub async fn set_line_esim_control_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<LineEsimControlRequest>,
) -> (StatusCode, Json<ApiResponse<LineEsimControlResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let profile = match app
        .config_manager
        .set_line_esim_control(&line_id, payload.esim_control)
    {
        Ok(profile) => profile,
        Err(error) => {
            return (
                StatusCode::CONFLICT,
                Json(ApiResponse::error(format!("Failed: {error}"))),
            )
        }
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "eSIM control updated",
            build_line_esim_control_response(&line_id, profile.esim_control, &line.binding()),
        )),
    )
}

async fn build_cellular_ims_line_response(
    app: &AppState,
    status: crate::services::line_registry::LineRuntimeStatus,
) -> CellularImsLineControlResponse {
    let bearer_capabilities = app.line_registry.get(&status.modem.line_id).await
        .and_then(|line| line.ims_bearer.as_ref().map(|transport| transport.ims_bearer_capabilities()));
    CellularImsLineControlResponse {
        // Redacted: the embedded trunk settings carry a Digest secret that must
        // never cross the API boundary.
        profile: app
            .config_manager
            .get_line_profile(&status.modem.line_id)
            .redacted(),
        modem: status.modem,
        runtime: status.cellular_ims,
        bearer_capabilities,
        read_only: None,
        blocked_reason: None,
    }
}

/// A serialized view in the existing line schema, not a LineRuntime and not
/// an operational binding. Persisted configuration is read/redacted unchanged.
fn build_blocked_cellular_ims_line_response(
    inventory: crate::hardware::cellular::observations::PassiveModemInventory,
    profile: LineProfileConfig,
    reason: &str,
) -> CellularImsLineControlResponse {
    CellularImsLineControlResponse {
        modem: crate::hardware::cellular::control::ModemBinding {
            line_id: inventory.line_id,
            manufacturer: inventory.manufacturer,
            model: inventory.model,
            line_kind: "baseband".into(),
            uim_slot: inventory.uim_slot,
            slot_source: inventory.slot_source,
            slot_stable: inventory.slot_stable,
            present: inventory.present,
            state: if inventory.sim_missing == Some(true) { "no_sim" } else { "unknown" }.into(),
            sim_type: "unknown".into(),
            esim_status: "unknown".into(),
            ..Default::default()
        },
        profile: profile.redacted(),
        runtime: crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus {
            phase: "blocked".into(), stage: "waiting_modem".into(),
            last_error: Some(reason.into()), recovery_state: "waiting_modem".into(),
            voice_service: "unknown".into(), voice_service_code: "ims_voice_service_unknown".into(),
            ..Default::default()
        },
        bearer_capabilities: None,
        read_only: Some(true), blocked_reason: Some(reason.into()),
    }
}

async fn blocked_cellular_ims_lines(app: &AppState)
    -> Option<Result<Vec<CellularImsLineControlResponse>, String>> {
    Some(match app.line_registry.passive_inventory_if_blocked().await? {
        Ok((reason, inventory)) => Ok(inventory.into_iter().map(|item| {
            let profile = app.config_manager.get_line_profile(&item.line_id);
            build_blocked_cellular_ims_line_response(item, profile, reason)
        }).collect()),
        Err(error) => Err(format!("Failed to observe modems: {error}")),
    })
}

pub async fn get_cellular_ims_lines_handler(
    State(app): State<AppState>,
) -> (
    StatusCode,
    Json<LineInventoryResponse<CellularImsLineControlResponse>>,
) {
    if let Some(result) = blocked_cellular_ims_lines(&app).await {
        return match result {
            Ok(lines) => (StatusCode::OK, Json(ApiResponse::success_with_message("Success", lines).into())),
            Err(error) => (StatusCode::SERVICE_UNAVAILABLE, Json(ApiResponse::error(error).into())),
        };
    }
    if let Err(error) = app.line_registry.refresh().await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiResponse::error(format!(
                "Failed to discover modems: {error}"
            )).into()),
        );
    }
    let mut lines = Vec::new();
    for status in app.line_registry.statuses().await {
        lines.push(build_cellular_ims_line_response(&app, status).await);
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", lines).into()),
    )
}

pub async fn get_cellular_ims_line_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (
    StatusCode,
    Json<ApiResponse<CellularImsLineControlResponse>>,
) {
    if let Some(result) = blocked_cellular_ims_lines(&app).await {
        return match result {
            Ok(lines) => match lines.into_iter().find(|line| line.modem.line_id == line_id) {
                Some(line) => (StatusCode::OK, Json(ApiResponse::success_with_message("Success", line))),
                None => (StatusCode::NOT_FOUND, Json(ApiResponse::error("line_not_found"))),
            },
            Err(error) => (StatusCode::SERVICE_UNAVAILABLE, Json(ApiResponse::error(error))),
        };
    }
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            build_cellular_ims_line_response(&app, line.status().await).await,
        )),
    )
}

#[derive(Debug, Deserialize)]
pub struct CellularImsProfileSelectionRequest {
    pub attempts: Vec<CellularImsProfileCandidateRequest>,
}

#[derive(Debug, Deserialize)]
pub struct CellularImsProfileCandidateRequest {
    pub source: String,
    #[serde(default)]
    pub profile_id: Option<String>,
}

impl TryFrom<CellularImsProfileSelectionRequest> for ImsProfileSelectionConfig {
    type Error = String;

    fn try_from(request: CellularImsProfileSelectionRequest) -> Result<Self, Self::Error> {
        let attempts = request
            .attempts
            .into_iter()
            .map(|candidate| {
                let source = match candidate.source.trim() {
                    "database" => ImsProfileSource::Database,
                    "carrier_catalog" => ImsProfileSource::CarrierCatalog,
                    "derived" => ImsProfileSource::Derived,
                    _ => return Err(code::PROFILE_SOURCE_UNSUPPORTED.to_string()),
                };
                Ok(ImsProfileCandidate {
                    source,
                    profile_id: candidate.profile_id,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self { attempts })
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CellularImsProfileSelectionResponse {
    pub line_id: String,
    pub selection: ImsProfileSelectionConfig,
    pub profiles: Vec<crate::connectivity::modems::ims::vowifi::profile_store::StoredProfile>,
    pub runtime: crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub legacy_pinned_profile_id: Option<String>,
}

fn assemble_cellular_ims_profile_selection_response(
    line_id: &str,
    selection: ImsProfileSelectionConfig,
    profiles: Vec<crate::connectivity::modems::ims::vowifi::profile_store::StoredProfile>,
    runtime: crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus,
    legacy_pinned_profile_id: Option<String>,
) -> CellularImsProfileSelectionResponse {
    CellularImsProfileSelectionResponse {
        line_id: line_id.to_string(),
        selection,
        profiles,
        runtime,
        legacy_pinned_profile_id,
    }
}

async fn build_cellular_ims_profile_selection_response(
    app: &AppState,
    line_id: &str,
    runtime: crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus,
) -> Result<CellularImsProfileSelectionResponse, String> {
    let profiles = profile_store(app).list_for_access(
        crate::connectivity::modems::ims::vowifi::carrier_catalog::CatalogAccessKind::LteEpc,
    )?;
    let legacy_pinned_profile_id = ims_override_for_line(app, line_id)
        .await
        .ok()
        .and_then(|(_, override_)| override_.ims_cellular.profile_id);
    Ok(assemble_cellular_ims_profile_selection_response(
        line_id,
        app.config_manager
            .get_line_cellular_ims_profile_selection(line_id),
        profiles,
        runtime,
        legacy_pinned_profile_id,
    ))
}

fn validate_and_save_cellular_ims_profile_selection(
    config_manager: &ConfigManager,
    store: &crate::connectivity::modems::ims::vowifi::profile_store::ProfileStore,
    line_id: &str,
    request: CellularImsProfileSelectionRequest,
) -> Result<LineProfileConfig, (StatusCode, String)> {
    let mut selection = ImsProfileSelectionConfig::try_from(request)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    selection
        .validate()
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;

    for candidate in &selection.attempts {
        let Some(profile_id) = candidate.profile_id.as_deref() else {
            continue;
        };
        match store.cellular_ims_reference_state(candidate.source, profile_id) {
            Ok(
                crate::connectivity::modems::ims::vowifi::profile_store::ImsProfileReferenceState::Ready,
            ) => {}
            Ok(
                crate::connectivity::modems::ims::vowifi::profile_store::ImsProfileReferenceState::NotLteReady,
            ) => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "cellular_ims_profile_not_lte_ready:{}:{profile_id}",
                        candidate.source.as_str()
                    ),
                ));
            }
            Ok(
                crate::connectivity::modems::ims::vowifi::profile_store::ImsProfileReferenceState::Missing,
            ) => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "cellular_ims_profile_not_found_in_source:{}:{profile_id}",
                        candidate.source.as_str()
                    ),
                ));
            }
            Err(error) => return Err((StatusCode::SERVICE_UNAVAILABLE, error)),
        }
    }

    config_manager
        .set_line_cellular_ims_profile_selection(line_id, selection)
        .map_err(|error| (StatusCode::BAD_REQUEST, error))
}

fn validate_vowifi_profile_selection_references(
    store: &crate::connectivity::modems::ims::vowifi::profile_store::ProfileStore,
    selection: &ImsProfileSelectionConfig,
) -> Result<(), (StatusCode, String)> {
    let mut normalized = selection.clone();
    normalized
        .validate()
        .map_err(|error| (StatusCode::BAD_REQUEST, error))?;
    for candidate in &normalized.attempts {
        let Some(profile_id) = candidate.profile_id.as_deref() else {
            continue;
        };
        match store.vowifi_reference_state(candidate.source, profile_id) {
            Ok(
                crate::connectivity::modems::ims::vowifi::profile_store::ImsProfileReferenceState::Ready,
            ) => {}
            Ok(
                crate::connectivity::modems::ims::vowifi::profile_store::ImsProfileReferenceState::NotLteReady,
            ) => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "vowifi_profile_not_ready:{}:{profile_id}",
                        candidate.source.as_str()
                    ),
                ));
            }
            Ok(
                crate::connectivity::modems::ims::vowifi::profile_store::ImsProfileReferenceState::Missing,
            ) => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "vowifi_profile_not_found_in_source:{}:{profile_id}",
                        candidate.source.as_str()
                    ),
                ));
            }
            Err(error) => return Err((StatusCode::SERVICE_UNAVAILABLE, error)),
        }
    }
    Ok(())
}

fn should_restart_after_cellular_ims_profile_selection_put(
    line_present: bool,
    saved: &LineProfileConfig,
) -> bool {
    line_present && saved.enabled && saved.cellular_ims_connection_enabled
}

pub async fn get_cellular_ims_profile_selection_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (
    StatusCode,
    Json<ApiResponse<CellularImsProfileSelectionResponse>>,
) {
    let _ = app.line_registry.refresh().await;
    let line = app.line_registry.get(&line_id).await;
    let configured = app
        .config_manager
        .get_line_profiles()
        .iter()
        .any(|profile| profile.line_id == line_id);
    if line.is_none() && !configured {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    }
    let runtime = match line {
        Some(line) => line.cellular_ims.status().await,
        None => crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus::default(),
    };
    match build_cellular_ims_profile_selection_response(&app, &line_id, runtime).await {
        Ok(response) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", response)),
        ),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiResponse::error(error)),
        ),
    }
}

pub async fn set_cellular_ims_profile_selection_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(request): Json<CellularImsProfileSelectionRequest>,
) -> (
    StatusCode,
    Json<ApiResponse<CellularImsProfileSelectionResponse>>,
) {
    let _ = app.line_registry.refresh().await;
    let line = app.line_registry.get(&line_id).await;
    if line.is_none()
        && !app
            .config_manager
            .get_line_profiles()
            .iter()
            .any(|profile| profile.line_id == line_id)
    {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    }

    let store = profile_store(&app);
    let saved = match validate_and_save_cellular_ims_profile_selection(
        app.config_manager.as_ref(),
        &store,
        &line_id,
        request,
    ) {
        Ok(profile) => profile,
        Err((status, error)) => return (status, Json(ApiResponse::error(error))),
    };

    if let Some(line) = line.as_ref() {
        if should_restart_after_cellular_ims_profile_selection_put(line.binding().present, &saved) {
            let restart_generation = {
                let _bearer_guard = line.bearer_operation_lock.lock().await;
                let _guard = line.cellular_ims_connect_lock.lock().await;
                crate::connectivity::modems::ims::cellular_ims::live::disconnect_live_for_line(
                    &line.cellular_ims_live,
                    &line.cellular_ims,
                    code::PROFILE_SELECTION_CHANGED,
                )
                .await;
                line.cellular_ims.generation()
            };
            schedule_line_cellular_ims_profile_selection_restart(
                app.clone(),
                Arc::clone(line),
                saved.cellular_ims_profile_selection.clone(),
                restart_generation,
            );
        }
    }

    let runtime = match line {
        Some(line) => line.cellular_ims.status().await,
        None => crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus::default(),
    };
    match build_cellular_ims_profile_selection_response(&app, &line_id, runtime).await {
        Ok(response) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", response)),
        ),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiResponse::error(error)),
        ),
    }
}

pub async fn set_cellular_ims_line_connection_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<CellularImsControlToggleRequest>,
) -> (
    StatusCode,
    Json<ApiResponse<CellularImsLineControlResponse>>,
) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let binding = line.binding();
    if payload.enabled
        && app
            .config_manager
            .get_line_profile(&line_id)
            .airplane_mode_enabled
    {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::error("line_airplane_mode_enabled")),
        );
    }
    let profile = match app
        .config_manager
        .set_line_cellular_ims_connection_enabled(&line_id, payload.enabled)
    {
        Ok(profile) => profile,
        Err(error) => {
            return (
                StatusCode::OK,
                Json(ApiResponse::error(format!("Failed: {error}"))),
            )
        }
    };
    if !payload.enabled {
        if let Err(error) = app.database.clear_cellular_ims_refresh_stats(&line_id) {
            warn!(line_id = %line_id, %error, "Failed to clear disabled VoLTE refresh stats");
        }
        line.cellular_ims
            .update(|snapshot| {
                snapshot.register_refresh_count = 0;
                snapshot.last_register_refresh_at = None;
            })
            .await;
    }
    if !binding.present {
        sync_line_video_capabilities(&app).await;
        return (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Saved; device offline",
                CellularImsLineControlResponse {
                    modem: line.binding(),
                    profile: profile.redacted(),
                    runtime: line.cellular_ims.status().await,
                    bearer_capabilities: line.ims_bearer.as_ref().map(|transport| transport.ims_bearer_capabilities()),
                    read_only: None, blocked_reason: None,
                },
            )),
        );
    }
    let result: Result<
        crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus,
        crate::connectivity::modems::ims::cellular_ims::CellularImsError,
    > = if payload.enabled {
        start_line_cellular_ims_restore(app.clone(), Arc::clone(&line), "connection_enabled").await;
        Ok(line.cellular_ims.status().await)
    } else {
        let _transition = line.ims_registration.transition_lock.lock().await;
        line.ims_registration
            .park(crate::connectivity::core::ims_access::ImsAccess::Cellular)
            .await;
        let _bearer_guard = line.bearer_operation_lock.lock().await;
        let _guard = line.cellular_ims_connect_lock.lock().await;
        Ok(
            crate::connectivity::modems::ims::cellular_ims::live::disconnect_live_for_line(
                &line.cellular_ims_live,
                &line.cellular_ims,
                code::LINE_CONNECTION_DISABLED,
            )
            .await,
        )
    };
    sync_line_video_capabilities(&app).await;
    let response = CellularImsLineControlResponse {
        modem: line.binding(),
        profile: profile.redacted(),
        runtime: line.cellular_ims.status().await,
        bearer_capabilities: line.ims_bearer.as_ref().map(|transport| transport.ims_bearer_capabilities()),
        read_only: None, blocked_reason: None,
    };
    match result {
        Ok(_) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", response)),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {error}"))),
        ),
    }
}

/// Start a fresh three-attempt recovery batch without changing the persisted
/// VoLTE switch.  The response is immediate; progress is returned by the normal
/// line status endpoint and automatic polling.
pub async fn retry_cellular_ims_line_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (
    StatusCode,
    Json<ApiResponse<CellularImsLineControlResponse>>,
) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let profile = app.config_manager.get_line_profile(&line_id);
    if !profile.enabled || !profile.cellular_ims_connection_enabled {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::error(code::LINE_CONNECTION_DISABLED)),
        );
    }
    if line.cellular_ims.status().await.registered {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::error(code::LINE_ALREADY_REGISTERED)),
        );
    }
    if !start_line_cellular_ims_restore(app.clone(), Arc::clone(&line), "manual").await {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::error(code::RETRY_ALREADY_RUNNING)),
        );
    }
    (
        StatusCode::ACCEPTED,
        Json(ApiResponse::success_with_message(
            "VoLTE retry started",
            build_cellular_ims_line_response(&app, line.status().await).await,
        )),
    )
}

// ===================== Trunk handlers (stage D3b: config only) =====================

/// Response for the per-line trunk config endpoints. The trunk `secret` is
/// always redacted; `secret_set` tells the UI whether one is stored so it can
/// show a "configured" hint without leaking the value.
#[derive(Debug, Default, serde::Serialize)]
pub struct TrunkProfileResponse {
    pub line_id: String,
    pub modem: crate::hardware::cellular::control::ModemBinding,
    pub trunk: TrunkProfileConfig,
    pub secret_set: bool,
    pub runtime: crate::services::trunk::runtime::TrunkRuntimeStatus,
}

impl TrunkProfileResponse {
    async fn from_line(
        profile: &LineProfileConfig,
        line: &crate::services::line_registry::LineRuntime,
    ) -> Self {
        Self {
            line_id: profile.line_id.clone(),
            modem: line.binding(),
            secret_set: profile.trunk.secret_set(),
            trunk: profile.trunk.redacted(),
            runtime: line.trunk.status().await,
        }
    }
}

pub async fn get_trunk_lines_handler(
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<Vec<TrunkProfileResponse>>>) {
    if let Err(error) = app.line_registry.refresh().await {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ApiResponse::error(format!(
                "Failed to discover modems: {error}"
            ))),
        );
    }
    let lines = app.line_registry.all().await;
    let mut responses = Vec::with_capacity(lines.len());
    for line in lines {
        let profile = app.config_manager.get_line_profile(&line.binding().line_id);
        line.reconcile_trunk_profile(&profile.trunk).await;
        responses.push(TrunkProfileResponse::from_line(&profile, &line).await);
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", responses)),
    )
}

/// Read one line's trunk settings (secret redacted). Returns the inert default
/// for a line that has never been configured, so the UI always has a shape.
pub async fn get_line_trunk_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<TrunkProfileResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let profile = app.config_manager.get_line_profile(&line_id);
    line.reconcile_trunk_profile(&profile.trunk).await;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            TrunkProfileResponse::from_line(&profile, &line).await,
        )),
    )
}

/// Replace one line's trunk settings. An empty `secret` in the payload keeps the
/// stored secret (redacted round-trip). Validation/gating lives in the config
/// layer; its error strings are surfaced verbatim for the UI to map.
pub async fn set_line_trunk_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<TrunkProfileConfig>,
) -> (StatusCode, Json<ApiResponse<TrunkProfileResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let active_line_ids = app
        .line_registry
        .all()
        .await
        .into_iter()
        .filter_map(|runtime| {
            let binding = runtime.binding();
            binding.present.then_some(binding.line_id)
        })
        .collect::<HashSet<_>>();
    match app.config_manager.set_line_trunk_profile_for_active_lines(
        &line_id,
        payload,
        &active_line_ids,
    ) {
        Ok(profile) => {
            line.activate_trunk_profile(&profile.trunk).await;
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Success",
                    TrunkProfileResponse::from_line(&profile, &line).await,
                )),
            )
        }
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::<TrunkProfileResponse>::error(format!(
                "Failed: {error}"
            ))),
        ),
    }
}

/// Toggle one line's trunk on/off without resubmitting the full settings.
pub async fn set_line_trunk_enabled_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<CellularImsControlToggleRequest>,
) -> (StatusCode, Json<ApiResponse<TrunkProfileResponse>>) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let active_line_ids = app
        .line_registry
        .all()
        .await
        .into_iter()
        .filter_map(|runtime| {
            let binding = runtime.binding();
            binding.present.then_some(binding.line_id)
        })
        .collect::<HashSet<_>>();
    match app.config_manager.set_line_trunk_enabled_for_active_lines(
        &line_id,
        payload.enabled,
        &active_line_ids,
    ) {
        Ok(profile) => {
            line.activate_trunk_profile(&profile.trunk).await;
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Success",
                    TrunkProfileResponse::from_line(&profile, &line).await,
                )),
            )
        }
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::<TrunkProfileResponse>::error(format!(
                "Failed: {error}"
            ))),
        ),
    }
}

async fn resolve_control_line(
    app: &AppState,
    line_id: &str,
) -> Option<Arc<crate::services::line_registry::LineRuntime>> {
    let _ = app.line_registry.refresh().await;
    app.line_registry.get(line_id).await
}

fn line_cellular_ims_enabled(
    app: &AppState,
    line: &crate::services::line_registry::LineRuntime,
) -> bool {
    let binding = line.binding();
    let profile = app.config_manager.get_line_profile(&binding.line_id);
    binding.present && profile.enabled && profile.cellular_ims_connection_enabled
}

/// Whether this line presents a user-supplied IMEI rather than the modem's own.
///
/// Reading the SIM override is a database load, so failures resolve to `false`:
/// an unreadable override must not silently switch a line into the
/// spoofed-identity regime and take the cellular leg down.
async fn line_device_identity_spoofed(app: &AppState, line_id: &str) -> bool {
    use crate::connectivity::modems::ims::effective_profile::resolve_effective_device_identity;
    let Ok((_, sim_override)) = ims_override_for_line(app, line_id).await else {
        return false;
    };
    // `None` for the modem IMEI is deliberate: only the override decides
    // whether the presented identity is user-supplied, and an invalid custom
    // IMEI is already rejected by the resolver.
    resolve_effective_device_identity(Some(&sim_override), None).source
        == OverrideSource::SimOverride
}

/// Registration eligibility includes bounded recovery and full live leases.
/// A present modem alone is not a usable IMS access, and a refresh deadline
/// does not make the currently registered access disappear.
async fn line_ims_access_decision(
    app: &AppState,
    line: &crate::services::line_registry::LineRuntime,
) -> crate::connectivity::core::ims_access::ImsAccessDecision {
    line_ims_access_decision_assuming(app, line, None).await
}

/// An explicit bring-up may retry an exhausted target, but cannot bypass its
/// enabled intent, identity rule, or an already selected valid registration.
async fn line_ims_access_decision_assuming(
    app: &AppState,
    line: &crate::services::line_registry::LineRuntime,
    assume_available: Option<crate::connectivity::core::ims_access::ImsAccess>,
) -> crate::connectivity::core::ims_access::ImsAccessDecision {
    use crate::connectivity::core::ims_access::{decide, ImsAccess, ImsAccessInputs};
    use crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState;

    let binding = line.binding();
    let line_id = &binding.line_id;
    let profile = app.config_manager.get_line_profile(line_id);
    let cellular = line.cellular_ims.snapshot().await;
    let wlan = line.vowifi.snapshot().await;
    let wlan_registered =
        crate::connectivity::modems::ims::vowifi::operator::operator_link_for_line(line_id).is_available()
        && crate::connectivity::modems::ims::vowifi::live::live_ims_registration_valid_for_line(line_id).await;
    let cellular_retryable = !cellular.manual_retry_available
        && cellular.recovery_state != CellularImsRecoveryState::Exhausted
        && !line.baseband_wedge_permanent()
        && line.baseband_wedge_remaining().is_none();
    let radio_ready = matches!(
        binding.state.as_str(),
        "registered" | "connected" | "connecting"
    );
    // A five-code line has no cellular leg at all, so its VoWiFi intent is the
    // existence of the line rather than a stored cellular profile.
    let virtual_line = crate::connectivity::modems::ims::virtual_sim::is_virtual_line(line_id);
    decide(ImsAccessInputs {
        cellular_enabled: profile.enabled
            && profile.cellular_ims_connection_enabled
            && !profile.airplane_mode_enabled,
        wlan_enabled: virtual_line || (profile.enabled && profile.vowifi.enabled),
        cellular_available: binding.present
            && line
                .ims_registration
                .registration_candidate_ready(ImsAccess::Cellular, profile.ims_access_preference)
            && binding_has_baseband(&binding)
            && !profile.airplane_mode_enabled
            && !line.baseband_wedge_permanent()
            && ((radio_ready && cellular_retryable)
                || assume_available == Some(ImsAccess::Cellular)),
        // Give a preferred/cold WLAN access one bounded attempt even before its
        // ePDG exists. Exhaustion then releases eligibility to the fallback.
        wlan_available: binding.present
            && line
                .ims_registration
                .registration_candidate_ready(ImsAccess::Wlan, profile.ims_access_preference)
            && (!vowifi_auto_restore_is_exhausted(wlan.degraded_reason.as_deref())
                || assume_available == Some(ImsAccess::Wlan)),
        cellular_registered: cellular.registered(),
        wlan_registered,
        device_identity_spoofed: line_device_identity_spoofed(app, line_id).await,
        preference: profile.ims_access_preference,
        concurrent_support: line.ims_registration.concurrent_support(),
        multiple_registration_blocked: line.ims_registration.multiple_registration_blocked(),
    })
}

async fn line_ims_access_permits_bringup(
    app: &AppState,
    line: &crate::services::line_registry::LineRuntime,
    access: crate::connectivity::core::ims_access::ImsAccess,
) -> crate::connectivity::core::ims_access::ImsAccessDecision {
    line_ims_access_decision_assuming(app, line, Some(access)).await
}

async fn line_has_call_blocking_ims_switch(app: &AppState, line_id: &str) -> bool {
    let calls = app.active_calls.lock().await;
    calls.values().any(|call| {
        call.line_id == line_id
            && crate::connectivity::core::ims_access::call_blocks_access_switch(&call.state)
    })
}

/// Policy parking releases resources, not an exhausted recovery budget. A
/// generic disconnect resets that budget; doing so here would immediately make
/// the failed primary eligible again and steal admission from its fallback.
fn preserve_exhausted_cellular_ims_recovery_after_policy_park(
    previous: &crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsSnapshot,
    parked: &mut crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsSnapshot,
) {
    use crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState;
    if !previous.registered()
        && (previous.manual_retry_available
            || previous.recovery_state == CellularImsRecoveryState::Exhausted)
    {
        parked.recovery_state = previous.recovery_state;
        parked.manual_retry_available = previous.manual_retry_available;
        parked.retry_attempt = previous.retry_attempt;
        parked.retry_max = previous.retry_max;
        parked.next_retry_at = previous.next_retry_at.clone();
        parked.last_error = previous.last_error.clone();
        parked.last_failure_at = previous.last_failure_at.clone();
    }
}

/// Caller owns the per-line transition lock BEFORE taking any bearer/access
/// lock. Close REGISTER admission, drain in-flight exchanges, then release the
/// opposite path before authorizing a replacement. Never change enabled flags.
async fn apply_line_ims_access_policy_locked(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    target: Option<crate::connectivity::core::ims_access::ImsAccess>,
) -> bool {
    use crate::connectivity::core::ims_access::{ImsAccess, ImsAccessDecision};
    let line_id = line.binding().line_id;
    let desired = line_ims_access_decision_assuming(app, line, target).await;
    let requested = app
        .config_manager
        .get_line_profile(&line_id)
        .ims_access_preference;
    let previous = line.ims_registration.status(requested, desired).applied;
    let cellular = line.cellular_ims.snapshot().await;
    let wlan = line.vowifi.snapshot().await;
    let cellular_up = cellular.registered() || cellular.bearer_up();
    let wlan_up = wlan.readiness().ike_ready
        || wlan.readiness().esp_ready
        || crate::connectivity::modems::ims::vowifi::operator::operator_link_for_line(&line_id)
            .is_available();
    let release = desired.legs_to_release(cellular_up, wlan_up);
    if !release.is_empty() && line_has_call_blocking_ims_switch(app, &line_id).await {
        line.ims_registration.defer_switch_for_call();
        // Preserve refresh on the old, still-admitted leg while a preference
        // change waits for the last call to finish. Do not admit the new leg.
        return target.is_none_or(|access| previous.permits(access));
    }
    if !release.is_empty() {
        line.ims_registration
            .publish(ImsAccessDecision::none("ims_access_transition_in_progress"))
            .await;
        // Calls may have arrived while an in-flight REGISTER was draining.
        if line_has_call_blocking_ims_switch(app, &line_id).await {
            line.ims_registration.publish(previous).await;
            line.ims_registration.defer_switch_for_call();
            return target.is_none_or(|access| previous.permits(access));
        }
        for access in &release {
            match access {
                ImsAccess::Cellular => {
                    let _bearer = line.bearer_operation_lock.lock().await;
                    let _connect = line.cellular_ims_connect_lock.lock().await;
                    if line_has_call_blocking_ims_switch(app, &line_id).await {
                        line.ims_registration.publish(previous).await;
                        line.ims_registration.defer_switch_for_call();
                        return target.is_none_or(|access| previous.permits(access));
                    }
                    crate::connectivity::modems::ims::cellular_ims::live::disconnect_live_for_line(
                        &line.cellular_ims_live,
                        &line.cellular_ims,
                        "ims_access_registration_parked",
                    )
                    .await;
                    line.cellular_ims
                        .update(|parked| {
                            preserve_exhausted_cellular_ims_recovery_after_policy_park(
                                &cellular, parked,
                            );
                        })
                        .await;
                }
                ImsAccess::Wlan => {
                    let _connect = line.vowifi_connect_lock.lock().await;
                    if line_has_call_blocking_ims_switch(app, &line_id).await {
                        line.ims_registration.publish(previous).await;
                        line.ims_registration.defer_switch_for_call();
                        return target.is_none_or(|access| previous.permits(access));
                    }
                    // Only this IMS/ePDG path is parked. Do not flip radio or
                    // data configuration, and do not touch the other SIM.
                    let reason =
                        if vowifi_auto_restore_is_exhausted(wlan.degraded_reason.as_deref()) {
                            VOWIFI_AUTO_RESTORE_EXHAUSTED_REASON
                        } else {
                            "ims_access_registration_parked"
                        };
                    reset_vowifi_runtime_for_scope(
                        app,
                        &VowifiScope::for_line(Arc::clone(line)),
                        reason,
                    )
                    .await;
                }
            }
        }
    }
    line.ims_registration.publish(desired).await;
    if previous != desired || !release.is_empty() {
        info!(line_id, requested = requested.as_str(), effective = desired.effective_mode(),
            reason = desired.code, released = ?release,
            "IMS registration access policy reconciled (enabled intents unchanged)");
    }
    target.is_none_or(|access| desired.permits(access))
}

async fn reconcile_line_ims_access_policy(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
) {
    let Ok(_transition) = line.ims_registration.transition_lock.try_lock() else {
        return;
    };
    apply_line_ims_access_policy_locked(app, line, None).await;
}

fn spawn_line_ims_access_reconcile(
    app: &AppState,
    line: Arc<crate::services::line_registry::LineRuntime>,
) {
    let app = app.clone();
    tokio::spawn(async move {
        reconcile_line_ims_access_policy(&app, &line).await;
    });
}

async fn sync_line_video_capabilities(app: &AppState) {
    for line in app.line_registry.all().await {
        let line_id = line.binding().line_id;
        // A connected IMS leg is a voice-capable leg. There is no separate
        // "voice enabled" opinion to AND in any more: MMTEL voice and video are
        // why the line registers at all, and a carrier that withholds them
        // answers the REGISTER or the INVITE with a SIP error.
        let line_enabled = line_cellular_ims_enabled(app, &line);
        let ims_video = app.config_manager.get_line_ims_video_config(&line_id);
        let registered = line.cellular_ims.status().await.registered;
        line.cellular_ims_live
            .operator_link()
            .set_ready(line_enabled && registered);
        line.voice_access.set_backend_video_enabled(
            AccessPathKind::CellularIms,
            line_enabled && ims_video.cellular_ims_enabled,
        );
        let vowifi = app.config_manager.get_line_profile(&line_id).vowifi;
        line.voice_access.set_backend_video_enabled(
            AccessPathKind::Vowifi,
            vowifi.enabled && ims_video.vowifi_enabled,
        );
    }
}

/// VoLTE voice (gateway-mode) status. The target device relays RTP between the
/// operator IMS leg and an internal SIP UA; it never plays audio locally.
///
/// MMTEL voice is the reason this project registers IMS at all, so there is no
/// separate voice switch to report: `enabled` follows the line's IMS connection.
/// `voice_enabled` is retained as a response field for API compatibility and is
/// now a mirror of `ims_connection_enabled`. A carrier that does not permit
/// voice answers the REGISTER or the INVITE with a SIP error, which the runtime
/// surfaces instead of pre-emptively refusing locally. Media capabilities come
/// from the detected device driver.
#[derive(Debug, serde::Serialize, Default)]
pub struct CellularImsVoiceStatusResponse {
    pub line_id: String,
    pub enabled: bool,
    pub ims_connection_enabled: bool,
    pub voice_enabled: bool,
    pub registered: bool,
    pub gateway_mode: bool,
    pub local_audio_capable: bool,
}

impl CellularImsVoiceStatusResponse {
    fn build(
        line_id: String,
        line_enabled: bool,
        registered: bool,
        capabilities: crate::hardware::devices::DeviceCapabilities,
    ) -> Self {
        Self {
            line_id,
            enabled: line_enabled,
            ims_connection_enabled: line_enabled,
            voice_enabled: line_enabled,
            registered,
            gateway_mode: capabilities.gateway_mode,
            local_audio_capable: capabilities.local_audio_capable,
        }
    }
}

async fn current_cellular_ims_voice_status(
    app: &AppState,
    line: &crate::services::line_registry::LineRuntime,
) -> CellularImsVoiceStatusResponse {
    let line_id = line.binding().line_id;
    let registered = line.cellular_ims.status().await.registered;
    CellularImsVoiceStatusResponse::build(
        line_id,
        line_cellular_ims_enabled(app, line),
        registered,
        crate::hardware::devices::capabilities(app.line_registry.device_kind()),
    )
}

pub async fn get_cellular_ims_call_status_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (
    StatusCode,
    Json<ApiResponse<CellularImsVoiceStatusResponse>>,
) {
    let Some(line) = resolve_control_line(&app, &line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            current_cellular_ims_voice_status(&app, &line).await,
        )),
    )
}

// ============ SMS multi-path orchestration policy (phase C) ============

/// Read the current SMS multi-path routing policy. The returned policy is
/// normalized so the priority list always contains every path kind exactly
/// once (missing kinds appended in canonical order), which keeps the UI's
/// reorder/enable controls well-defined.
pub async fn get_sms_path_policy_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<SmsPathPolicy>>) {
    if resolve_control_line(&app, &line_id).await.is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            app.config_manager.get_line_sms_path_policy(&line_id),
        )),
    )
}

/// Replace the SMS multi-path routing policy. The incoming policy is normalized
/// before persisting, so a partial or duplicated priority list from the UI can
/// never leave the config in an invalid state.
pub async fn set_sms_path_policy_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<SmsPathPolicy>,
) -> (StatusCode, Json<ApiResponse<SmsPathPolicy>>) {
    if resolve_control_line(&app, &line_id).await.is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    }
    match app
        .config_manager
        .set_line_sms_path_policy(&line_id, payload)
    {
        Ok(policy) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", policy)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<SmsPathPolicy>::error(format!(
                "Failed: {err}"
            ))),
        ),
    }
}

// ==================== ViLTE (video over LTE) policy (phase F) ====================

/// ViLTE status: persisted config + a derived `enabled` that reflects the full
/// gating chain (the target line's IMS connection, voice gateway and ViLTE
/// switches). `gateway_mode`/`local_video_capable` mirror the
/// VoLTE voice response: the device is a pure video relay, never a video
/// endpoint.
#[derive(Debug, serde::Serialize, Default)]
pub struct VilteStatusResponse {
    pub line_id: String,
    /// Whether VoLTE video is effectively available (config + voice + ready).
    pub enabled: bool,
    /// Whether the VoLTE video gate is enabled in config (independent of ready).
    pub feature_enabled: bool,
    pub registered: bool,
    pub gateway_mode: bool,
    pub local_video_capable: bool,
    pub config: ImsVideoConfig,
}

impl VilteStatusResponse {
    async fn build(app: &AppState, line: &crate::services::line_registry::LineRuntime) -> Self {
        let line_id = line.binding().line_id;
        let ims_video = app.config_manager.get_line_ims_video_config(&line_id);
        let voice_ready = line_cellular_ims_enabled(app, line);
        let capabilities = crate::hardware::devices::capabilities(app.line_registry.device_kind());
        Self {
            line_id,
            enabled: voice_ready && ims_video.cellular_ims_enabled,
            feature_enabled: ims_video.cellular_ims_enabled,
            registered: line.cellular_ims.status().await.registered,
            gateway_mode: capabilities.gateway_mode,
            local_video_capable: capabilities.local_video_capable,
            config: ims_video,
        }
    }
}

pub async fn get_vilte_control_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<VilteStatusResponse>>) {
    let Some(line) = resolve_control_line(&app, &line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            VilteStatusResponse::build(&app, &line).await,
        )),
    )
}

/// Replace the IMS video codec / payload type / fmtp settings. Access enablement
/// is derived from the corresponding VoLTE and VoWiFi connection settings.
pub async fn set_vilte_config_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<ImsVideoConfig>,
) -> (StatusCode, Json<ApiResponse<VilteStatusResponse>>) {
    let Some(line) = resolve_control_line(&app, &line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    match app
        .config_manager
        .set_line_ims_video_config(&line_id, payload)
    {
        Ok(_) => {
            sync_line_video_capabilities(&app).await;
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Success",
                    VilteStatusResponse::build(&app, &line).await,
                )),
            )
        }
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::<VilteStatusResponse>::error(format!(
                "Failed: {err}"
            ))),
        ),
    }
}

pub async fn get_vowifi_profiles_handler() -> (StatusCode, Json<ApiResponse<VowifiProfilesResponse>>)
{
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            vowifi_diagnostics::list_profiles(),
        )),
    )
}

// ===================== VoWiFi carrier profile store =====================

fn profile_store(
    app: &AppState,
) -> crate::connectivity::modems::ims::vowifi::profile_store::ProfileStore {
    crate::connectivity::modems::ims::vowifi::profile_store::ProfileStore::new(
        Arc::clone(&app.carrier_catalog),
        Arc::clone(&app.database),
    )
}

fn carrier_catalog_status(app: &AppState) -> Result<CarrierCatalogStatusResponse, String> {
    let release = app.carrier_catalog.release()?;
    if !release.sealed {
        return Err(format!(
            "carrier_catalog_release_not_sealed:{}",
            release.release_id
        ));
    }
    let summaries = app.carrier_catalog.list_summaries()?;
    let cellular_ims_profiles = summaries
        .iter()
        .filter(|profile| profile.cellular_ims_ready)
        .count();
    let vowifi_profiles = summaries
        .iter()
        .filter(|profile| profile.vowifi_ready)
        .count();
    Ok(CarrierCatalogStatusResponse {
        installed: true,
        usable: true,
        path: app.carrier_catalog.path().display().to_string(),
        release_id: release.release_id,
        generated_at: release.generated_at,
        sealed: true,
        cellular_ims_profiles,
        vowifi_profiles,
        message: "carrier catalog is ready".to_string(),
    })
}

/// GET /api/vowifi/carrier-catalog/status
pub async fn get_carrier_catalog_status_handler(
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<CarrierCatalogStatusResponse>>) {
    match carrier_catalog_status(&app) {
        Ok(status) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", status)),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Carrier catalog unavailable",
                CarrierCatalogStatusResponse {
                    installed: app.carrier_catalog.path().is_file(),
                    usable: false,
                    path: app.carrier_catalog.path().display().to_string(),
                    message: error,
                    ..CarrierCatalogStatusResponse::default()
                },
            )),
        ),
    }
}

/// Whether a URL is a catalog database asset we are willing to fetch.
///
/// Two conditions, both required: it lives under this repository's release
/// download path, and it names a `.sqlite3` file. The release also publishes
/// build logs, manifests and checksum files; those are not databases and must
/// not be installable as one.
///
/// The path check rejects `..` so a crafted URL cannot climb out of the release
/// prefix while still appearing to start with it.
fn is_allowed_carrier_catalog_url(url: &str) -> bool {
    let Some(path) = url.strip_prefix(CARRIER_CATALOG_URL_PREFIX) else {
        return false;
    };
    !path.is_empty()
        && !path.contains("..")
        && path
            .rsplit('/')
            .next()
            .is_some_and(|name| name.ends_with(".sqlite3"))
}

/// Turn a catalog filename into something readable for the picker.
///
/// `carrier-bundles-iphone16promax-26.6.1.sqlite3` -> `iphone16promax 26.6.1`.
/// Deliberately mechanical: a hand-maintained label map is what went stale in
/// the first place.
fn carrier_catalog_asset_label(name: &str) -> String {
    let stem = name.strip_suffix(".sqlite3").unwrap_or(name);
    // Fall back to the stem, not the raw name: falling back to `name` would
    // re-add the `.sqlite3` that was just removed.
    let trimmed = stem.strip_prefix("carrier-bundles-").unwrap_or(stem);
    if trimmed.is_empty() {
        name.to_string()
    } else {
        trimmed.replace('-', " ")
    }
}

/// List every catalog database in the upstream release.
async fn fetch_carrier_catalog_assets(
    proxy_prefix: &str,
) -> Result<crate::api::models::CarrierCatalogAssetsResponse, String> {
    use crate::api::models::{CarrierCatalogAsset, CarrierCatalogAssetsResponse};

    let client = crate::services::system::ota::build_ota_http_client()?;
    let mut last_error = String::new();
    for url in crate::services::system::ota::ota_request_urls(
        CARRIER_CATALOG_RELEASE_API,
        proxy_prefix,
        false,
    ) {
        let response = match client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                last_error = format!("carrier_catalog_release_request_failed:{error}");
                continue;
            }
        };
        if !response.status().is_success() {
            last_error = format!("carrier_catalog_release_http_status:{}", response.status());
            continue;
        }
        let release = match response
            .json::<crate::api::models::OtaLatestReleaseResponse>()
            .await
        {
            Ok(release) => release,
            Err(error) => {
                last_error = format!("carrier_catalog_release_parse_failed:{error}");
                continue;
            }
        };

        let mut assets = release
            .assets
            .into_iter()
            .filter(|asset| is_allowed_carrier_catalog_url(&asset.browser_download_url))
            .map(|asset| CarrierCatalogAsset {
                label: carrier_catalog_asset_label(&asset.name),
                name: asset.name,
                size: asset.size,
                download_url: asset.browser_download_url,
            })
            .collect::<Vec<_>>();
        // Largest first: the bigger bundles carry more carriers, so the most
        // broadly useful database is the default choice.
        assets.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));

        if assets.is_empty() {
            return Err(format!(
                "carrier_catalog_release_has_no_database:{}",
                release.tag_name
            ));
        }
        return Ok(CarrierCatalogAssetsResponse {
            release_tag: release.tag_name,
            published_at: release.published_at,
            message: format!("{} database(s) available", assets.len()),
            assets,
        });
    }
    Err(if last_error.is_empty() {
        "carrier_catalog_release_request_failed".to_string()
    } else {
        last_error
    })
}

/// GET /api/vowifi/carrier-catalog/assets
pub async fn get_carrier_catalog_assets_handler(
    State(app): State<AppState>,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> (
    StatusCode,
    Json<ApiResponse<crate::api::models::CarrierCatalogAssetsResponse>>,
) {
    let proxy_prefix = requested_github_proxy_prefix(&app, params.get("proxy_prefix").cloned());
    match fetch_carrier_catalog_assets(&proxy_prefix).await {
        Ok(assets) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", assets)),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Carrier catalog release unavailable",
                crate::api::models::CarrierCatalogAssetsResponse {
                    message: error,
                    ..Default::default()
                },
            )),
        ),
    }
}

async fn download_carrier_catalog(asset_url: &str, proxy_prefix: &str) -> Result<Vec<u8>, String> {
    if !is_allowed_carrier_catalog_url(asset_url) {
        return Err("carrier_catalog_asset_not_allowed".to_string());
    }

    let client = crate::platform::dns::http_client_builder()
        .user_agent("SimAdmin carrier catalog installer")
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|error| format!("carrier_catalog_http_client_failed:{error}"))?;
    let mut last_error = String::new();
    for url in crate::services::system::ota::ota_request_urls(asset_url, proxy_prefix, false) {
        let response = match client.get(&url).send().await {
            Ok(response) => response,
            Err(error) => {
                last_error = format!("carrier_catalog_download_failed:{error}");
                continue;
            }
        };
        if !response.status().is_success() {
            last_error = format!("carrier_catalog_download_http_status:{}", response.status());
            continue;
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_CARRIER_CATALOG_BYTES as u64)
        {
            return Err("carrier_catalog_download_too_large".to_string());
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|error| format!("carrier_catalog_download_read_failed:{error}"))?;
        if bytes.len() > MAX_CARRIER_CATALOG_BYTES {
            return Err("carrier_catalog_download_too_large".to_string());
        }
        return Ok(bytes.to_vec());
    }
    Err(if last_error.is_empty() {
        "carrier_catalog_download_failed".to_string()
    } else {
        last_error
    })
}

/// POST /api/vowifi/carrier-catalog/install
pub async fn install_carrier_catalog_handler(
    State(app): State<AppState>,
    Json(payload): Json<CarrierCatalogInstallRequest>,
) -> (StatusCode, Json<ApiResponse<CarrierCatalogInstallResponse>>) {
    use crate::connectivity::modems::ims::vowifi::{
        carrier_catalog::{CarrierCatalog, CatalogAccessKind},
        profile_store::ProfileStore,
    };

    let requested_url = payload
        .asset_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let proxy_prefix = requested_github_proxy_prefix(&app, payload.proxy_prefix);

    // No explicit choice: resolve the current release's largest database rather
    // than a compiled-in URL, which is what used to go stale on a rename.
    let asset_url = match requested_url {
        Some(url) => url,
        None => match fetch_carrier_catalog_assets(&proxy_prefix).await {
            Ok(listing) => match listing.assets.into_iter().next() {
                Some(asset) => asset.download_url,
                None => {
                    return (
                        StatusCode::OK,
                        Json(ApiResponse::error(
                            "carrier_catalog_release_has_no_database".to_string(),
                        )),
                    )
                }
            },
            Err(error) => return (StatusCode::OK, Json(ApiResponse::error(error))),
        },
    };

    let result = async {
        let bytes = download_carrier_catalog(&asset_url, &proxy_prefix).await?;
        let target = app.carrier_catalog.path();
        let parent = target
            .parent()
            .ok_or_else(|| "carrier_catalog_target_parent_missing".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("carrier_catalog_target_create_failed:{error}"))?;
        let temp_path = parent.join(format!(
            ".carrier-bundles-{}-{}.sqlite3",
            std::process::id(),
            chrono::Utc::now().timestamp_millis()
        ));

        let install_result = (|| {
            fs::write(&temp_path, &bytes)
                .map_err(|error| format!("carrier_catalog_temp_write_failed:{error}"))?;
            let candidate = CarrierCatalog::open(&temp_path)?;
            let release = candidate.release()?;
            if !release.sealed {
                return Err(format!(
                    "carrier_catalog_release_not_sealed:{}",
                    release.release_id
                ));
            }
            let cellular_ims_profiles = candidate.list(CatalogAccessKind::LteEpc)?.len();
            let vowifi_profiles = candidate.list(CatalogAccessKind::WifiEpdg)?.len();
            fs::rename(&temp_path, target)
                .map_err(|error| format!("carrier_catalog_activate_failed:{error}"))?;
            ProfileStore::new(Arc::clone(&app.carrier_catalog), Arc::clone(&app.database))
                .publish();
            Ok(CarrierCatalogInstallResponse {
                installed: true,
                path: target.display().to_string(),
                asset_url: asset_url.clone(),
                release_id: release.release_id,
                generated_at: release.generated_at,
                cellular_ims_profiles,
                vowifi_profiles,
                message: "carrier catalog downloaded, validated, and activated".to_string(),
            })
        })();
        if temp_path.exists() {
            let _ = fs::remove_file(&temp_path);
        }
        install_result
    }
    .await;

    match result {
        Ok(installed) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Carrier catalog installed",
                installed,
            )),
        ),
        Err(error) => (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    }
}

/// GET /api/vowifi/carrier-profiles
pub async fn list_vowifi_carrier_profiles_handler(
    State(app): State<AppState>,
) -> (
    StatusCode,
    Json<
        ApiResponse<
            Vec<crate::connectivity::modems::ims::vowifi::profile_store::StoredProfileSummary>,
        >,
    >,
) {
    match profile_store(&app).list_stored_profile_summaries() {
        Ok(profiles) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", profiles)),
        ),
        Err(error) => (StatusCode::OK, Json(ApiResponse::error(error))),
    }
}

/// GET /api/vowifi/carrier-profiles/detail/{origin}/{profile_id}
pub async fn get_vowifi_carrier_profile_handler(
    State(app): State<AppState>,
    Path((origin, profile_id)): Path<(String, String)>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    use crate::connectivity::modems::ims::vowifi::profile_store::ProfileOrigin;

    let origin = match origin.as_str() {
        "database" => ProfileOrigin::Database,
        "carrier_catalog" => ProfileOrigin::Catalog,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiResponse::error("stored_profile_origin_invalid")),
            )
        }
    };
    match profile_store(&app).get_stored_profile(origin, &profile_id) {
        Ok(Some(profile)) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", json!(profile))),
        ),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("stored_carrier_profile_not_found")),
        ),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiResponse::error(error)),
        ),
    }
}

/// PUT /api/vowifi/carrier-profiles
///
/// Store an operator-authored override in `data.db`. The sealed catalog remains
/// untouched, so downloading a newer release cannot overwrite local profiles.
///
/// Takes the raw body rather than a typed record on purpose. The REGISTER
/// switches are tri-state in a carrier bundle but plain `bool` in the record, so
/// only the unparsed JSON can tell an absent switch from an authored `false`.
/// Four of them default to `true`, so accepting a partial body would let a
/// caller silently cancel an operator's `omit`. `from_api_value` refuses that
/// and names the missing fields.
pub async fn upsert_vowifi_carrier_profile_handler(
    State(app): State<AppState>,
    Json(mut body): Json<serde_json::Value>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let store = profile_store(&app);
    let profile_id = body.pointer("/meta/profile_id").and_then(serde_json::Value::as_str).unwrap_or_default().to_string();
    use crate::connectivity::modems::ims::vowifi::profile_store::ProfileOrigin;
    let existing = match store.get_stored_profile(ProfileOrigin::Database, &profile_id) {
        Ok(existing) => existing,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    };
    if existing.is_none() && body.pointer("/ims/bearer").is_none() {
        // Browsing omits invalid database rows. An old editor must not mistake
        // such a row for a new profile and overwrite an unparsed bearer policy.
        match app.database.list_custom_carrier_profiles() {
            Ok(entries) if entries.iter().any(|entry| entry.profile_id == profile_id) => {
                return (StatusCode::BAD_REQUEST, Json(ApiResponse::error("ims_bearer_update_intent_required")));
            }
            Err(_) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error("custom_carrier_profile_list_failed"))),
            _ => {}
        }
    }
    if let Err(error) = preserve_carrier_bearer_update(&mut body, existing.as_ref().map(|profile| &profile.record)) {
        return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error)));
    }
    let record =
        match crate::connectivity::modems::ims::vowifi::profile_record::CarrierProfileRecord::from_api_value(
            body,
        ) {
            Ok(record) => record,
            Err(error) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
        };
    match profile_store(&app).upsert(record) {
        Ok(profile) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Custom carrier profile saved",
                json!(profile),
            )),
        ),
        Err(error) => (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    }
}

/// Omission is the legacy "unchanged" intent, never a credential merge.
/// Explicit null clears the entire policy; an object replaces it atomically.
fn preserve_carrier_bearer_update(
    body: &mut serde_json::Value,
    existing: Option<&crate::connectivity::modems::ims::vowifi::profile_record::CarrierProfileRecord>,
) -> Result<(), String> {
    use crate::hardware::devices::ims_bearer_policy::ImsBearerRequirements;
    // Editors mark non-default redacted policies explicitly, so a catalog copy
    // or changed profile id cannot silently turn into a new default policy.
    if let Some(marker) = body.pointer("/ims/bearer_unchanged") {
        if marker != &serde_json::Value::Bool(true)
            || body.pointer("/ims/bearer").is_some()
            || existing.is_none()
        {
            return Err("ims_bearer_update_intent_required".into());
        }
        body["ims"].as_object_mut().unwrap().remove("bearer_unchanged");
    }
    if body.pointer("/ims/bearer").is_some_and(serde_json::Value::is_null) {
        body["ims"]["bearer"] = serde_json::to_value(ImsBearerRequirements::default()).unwrap();
    } else if body.pointer("/ims/bearer").is_none() {
        if let Some(existing) = existing {
            let candidate: crate::connectivity::modems::ims::vowifi::profile_record::CarrierProfileRecord =
                serde_json::from_value(body.clone()).map_err(|_| "carrier_profile_json_invalid".to_string())?;
            if !existing.ims.bearer.is_default()
                && (candidate.meta.profile_id != existing.meta.profile_id
                    || candidate.meta.plmn != existing.meta.plmn
                    || candidate.meta.mcc != existing.meta.mcc
                    || candidate.meta.mnc != existing.meta.mnc
                    || candidate.epdg.apn != existing.epdg.apn)
            {
                return Err("ims_bearer_update_intent_required".into());
            }
            body["ims"]["bearer"] = serde_json::to_value(&existing.ims.bearer).unwrap();
        }
    }
    Ok(())
}

/// DELETE /api/vowifi/carrier-profiles/{profile_id}
pub async fn delete_vowifi_carrier_profile_handler(
    State(app): State<AppState>,
    Path(profile_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    match profile_store(&app).delete(&profile_id) {
        Ok(true) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Custom carrier profile deleted",
                json!({ "deleted": true }),
            )),
        ),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("custom_carrier_profile_not_found")),
        ),
        Err(error) => (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    }
}

/// GET /api/vowifi/carrier-profiles/{profile_id}/icon
pub async fn get_vowifi_carrier_profile_icon_handler(
    State(app): State<AppState>,
    Path(profile_id): Path<String>,
) -> axum::response::Response {
    match app.carrier_catalog.profile_icon(&profile_id) {
        Ok(Some(icon)) => (
            StatusCode::OK,
            [
                (axum::http::header::CONTENT_TYPE, icon.media_type),
                (
                    axum::http::header::CACHE_CONTROL,
                    "private, max-age=86400".to_string(),
                ),
            ],
            icon.data,
        )
            .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            warn!(profile_id, error = %error, "Failed to read carrier profile icon");
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

/// GET /api/vowifi/carrier-profiles/resolve?plmn=23433
///
/// Compatibility lookup for one stored PLMN. This endpoint used to call the
/// runtime resolver and could therefore return a derived profile; database
/// browsing must now be strict, while live registration keeps its fallback.
pub async fn resolve_vowifi_carrier_profile_handler(
    State(app): State<AppState>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let plmn = query
        .get("plmn")
        .map(|value| value.trim())
        .unwrap_or_default();
    if !matches!(plmn.len(), 5 | 6) || !plmn.bytes().all(|byte| byte.is_ascii_digit()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiResponse::error("plmn_must_be_five_or_six_digits")),
        );
    }
    match profile_store(&app).search_stored_profiles(Some(plmn), None, None) {
        Ok(profiles) => match profiles.into_iter().next() {
            Some(profile) => {
                let e911_expected = profile.record.e911_expected();
                (
                    StatusCode::OK,
                    Json(ApiResponse::success_with_message(
                        "Success",
                        json!({
                            "origin": profile.origin.as_str(),
                            "e911_expected": e911_expected,
                            "record": profile.record.sanitized(),
                        }),
                    )),
                )
            }
            None => (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::error("stored_carrier_profile_not_found")),
            ),
        },
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiResponse::error(error)),
        ),
    }
}

async fn resolve_vowifi_diagnostic_line_id(
    app: &AppState,
    requested: &str,
) -> Result<String, String> {
    let _ = app.line_registry.refresh().await;
    let line_ids = app
        .line_registry
        .all()
        .await
        .into_iter()
        .map(|line| line.binding().line_id)
        .collect::<Vec<_>>();
    select_vowifi_diagnostic_line_id(requested, &line_ids)
}

fn select_vowifi_diagnostic_line_id(
    requested: &str,
    present_line_ids: &[String],
) -> Result<String, String> {
    let line_id = requested.trim();
    if line_id.is_empty() {
        return Err("vowifi_line_id_required".to_string());
    }
    present_line_ids
        .iter()
        .find(|candidate| candidate.as_str() == line_id)
        .cloned()
        .ok_or_else(|| "vowifi_line_not_found".to_string())
}

async fn current_vowifi_status(
    app: &AppState,
    line_id: &str,
    live_probe: bool,
) -> VowifiStatusResponse {
    let _ = app.line_registry.refresh().await;
    let scope = match VowifiScope::resolve(app, line_id).await {
        Ok(scope) => scope,
        Err(reason) => return disabled_vowifi_status(&reason),
    };
    let connection_enabled = app
        .config_manager
        .get_line_profile(scope.line_id())
        .vowifi
        .enabled;
    scope
        .runtime()
        .refresh_identity_with_timeout(
            &app.dbus_conn,
            std::time::Duration::from_secs(VOWIFI_SIM_IDENTITY_TIMEOUT_SECS),
        )
        .await;
    let snapshot = if live_probe && connection_enabled {
        scope
            .runtime()
            .refresh_status_readiness_with_stage_timeout(
                Some(&app.database),
                std::time::Duration::from_secs(VOWIFI_STATUS_STAGE_TIMEOUT_SECS),
            )
            .await
    } else {
        scope.runtime().snapshot().await
    };
    let mut status = snapshot.status_response();
    if !connection_enabled {
        status.phase = "not_started";
    }
    persist_vowifi_runtime_snapshot(app, scope.line_id(), &status);
    status
}

pub fn spawn_vowifi_auto_restore(app: AppState) {
    tokio::spawn(async move {
        loop {
            let _ = app.line_registry.refresh().await;
            let present_lines = app
                .line_registry
                .all()
                .await
                .into_iter()
                .filter(|line| {
                    let binding = line.binding();
                    binding.present
                        && app
                            .config_manager
                            .get_line_profile(&binding.line_id)
                            .enabled
                })
                .collect::<Vec<_>>();
            for line in &present_lines {
                spawn_line_ims_access_reconcile(&app, Arc::clone(line));
            }
            for line in present_lines.into_iter().filter(|line| {
                line_vowifi_restore_enabled(
                    &app.config_manager.get_line_profile(&line.binding().line_id),
                    &line.binding().line_id,
                )
            }) {
                let line_id = line.binding().line_id;
                let auto_restore = app
                    .config_manager
                    .get_line_profile(&line_id)
                    .vowifi
                    .auto_restore;
                schedule_vowifi_auto_restore(&app, &auto_restore, line, line_id).await;
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });
}

fn line_vowifi_restore_enabled(profile: &LineProfileConfig, line_id: &str) -> bool {
    // A five-code line has no cellular profile to configure, so its presence in
    // the registry is the user's intent to run VoWiFi on it.
    crate::connectivity::modems::ims::virtual_sim::is_virtual_line(line_id)
        || (profile.enabled && profile.vowifi.enabled)
}

async fn schedule_vowifi_auto_restore(
    app: &AppState,
    config: &AutoRestoreConfig,
    line: Arc<crate::services::line_registry::LineRuntime>,
    line_id: String,
) {
    let operator_ready =
        crate::connectivity::modems::ims::vowifi::operator::operator_link_for_line(&line_id)
            .is_available();
    let refresh_due =
        crate::connectivity::modems::ims::vowifi::live::live_ims_registration_refresh_due_for_line(
            &line_id,
        )
        .await;
    let snapshot = line.vowifi.snapshot().await;
    if line.vowifi_restore_in_progress()
        || vowifi_auto_restore_is_exhausted(snapshot.degraded_reason.as_deref())
        || (snapshot.readiness().sms_ready && operator_ready && !refresh_due)
    {
        return;
    }
    let decision = line_ims_access_decision(app, &line).await;
    if !decision.permits(crate::connectivity::core::ims_access::ImsAccess::Wlan)
        && !crate::connectivity::modems::ims::vowifi::live::live_ims_registration_valid_for_line(
            &line_id,
        )
        .await
    {
        return;
    }
    let workflow = VowifiRestoreWorkflow::boot_auto_restore(config, line_id);
    let attempts = app
        .config_manager
        .get_line_profile(&line.binding().line_id)
        .vowifi
        .profile_selection
        .attempts
        .len();
    info!(
        line_id = %line.binding().line_id,
        initial_delay_secs = workflow.initial_delay.as_secs(),
        attempts,
        "WiFi Calling line auto-restore scheduled"
    );
    let restore_app = app.clone();
    tokio::spawn(async move {
        // Attributed to the line rather than the shared scheduler loop that
        // queued it: everything this workflow publishes belongs to one UE.
        diagnostic_log::with_ue_worker_context(run_vowifi_restore_workflow(restore_app, workflow))
            .await;
    });
}

fn cellular_ims_next_retry_at(delay_secs: u64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(delay_secs as i64)).to_rfc3339()
}

async fn start_line_cellular_ims_restore(
    app: AppState,
    line: Arc<crate::services::line_registry::LineRuntime>,
    source: &'static str,
) -> bool {
    let generation = line.cellular_ims.generation();
    let runtime = line.cellular_ims.for_admission_generation(generation);
    if !line_cellular_ims_restore_enabled(&app, &line) || !line.cellular_ims.mm_binding_ready() {
        return false;
    }
    // The access policy can forbid this leg even when the line's own VoLTE
    // switch is on: a presented device identity excludes the cellular leg
    // outright, and a single-registration preference parks it behind WLAN. Both
    // are configuration the user chose, so refusing here is not a failure --
    // hence debug rather than warn.
    let decision = if source == "automatic" {
        line_ims_access_decision(&app, &line).await
    } else {
        line_ims_access_permits_bringup(
            &app,
            &line,
            crate::connectivity::core::ims_access::ImsAccess::Cellular,
        )
        .await
    };
    if !decision.permits(crate::connectivity::core::ims_access::ImsAccess::Cellular) {
        tracing::debug!(
            line_id = %line.binding().line_id,
            reason = decision.code,
            "Skipping VoLTE restore: IMS access policy does not permit the cellular leg"
        );
        return false;
    }
    if !runtime.task_is_current() {
        return false;
    }
    if line.baseband_wedge_permanent() {
        tracing::warn!(
            line_id = %line.binding().line_id,
            source,
            "Skipping VoLTE restore: baseband data path is latched until a full system reboot"
        );
        runtime
            .update(|state| {
                state.phase = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsPhase::Degraded;
                state.recovery_state =
                    crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::Exhausted;
                state.manual_retry_available = false;
                state.next_retry_at = None;
                state.last_error = Some(
                    "cellular_ims_baseband_wedged:cellular_ims_bearer_netdev_runtime_error:full_system_reboot_required"
                        .to_string(),
                );
            })
            .await;
        return false;
    }
    // Only an explicit manual retry may bypass the transient cooldown. Startup,
    // profile changes and other automatic triggers must not reopen it indirectly.
    if source != "manual" {
        if let Some(remaining) = line.baseband_wedge_remaining() {
            tracing::debug!(
                line_id = %line.binding().line_id,
                remaining_secs = remaining.as_secs(),
                "Skipping automatic VoLTE restore: baseband wedge cooldown active"
            );
            return false;
        }
    }
    if !line.begin_cellular_ims_retry() {
        return false;
    }
    let line_id = line.binding().line_id;
    let retry_max = app
        .config_manager
        .get_line_cellular_ims_profile_selection(&line_id)
        .attempts
        .len() as u32;
    let ims_video = app.config_manager.get_line_ims_video_config(&line_id);
    line.voice_access
        .set_backend_video_enabled(AccessPathKind::CellularIms, ims_video.cellular_ims_enabled);
    runtime
        .update(|state| {
            state.recovery_state =
                crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::Connecting;
            state.recovery_source = Some(source.to_string());
            state.retry_attempt = 0;
            state.retry_max = retry_max;
            state.modem_restart_attempt = 0;
            state.modem_restart_max = 0;
            state.manual_retry_available = false;
            state.next_retry_at = None;
            state.last_error = None;
        })
        .await;
    tokio::spawn(async move {
        // Attributes this line's registration diagnostics to per-line UE work.
        // This is the path that produces the nested
        // `cellular_ims_runtime_mm_bearer_connect_failed:...` chains, so separating it
        // from the device-wide schedulers is what makes the log readable when
        // several cards are retrying at once.
        diagnostic_log::with_ue_worker_context(async {
            run_line_cellular_ims_restore_batch(&app, &line, source, generation).await;
            line.finish_cellular_ims_retry();
        })
        .await;
    });
    true
}

enum LineModemWait {
    Ready,
    Cancelled,
    Deferred,
}

fn line_cellular_ims_restore_enabled(
    app: &AppState,
    line: &crate::services::line_registry::LineRuntime,
) -> bool {
    let profile = app.config_manager.get_line_profile(&line.binding().line_id);
    profile.enabled && profile.cellular_ims_connection_enabled && !profile.airplane_mode_enabled
}

fn cellular_ims_profile_restart_is_current(
    expected_generation: u64,
    current_generation: u64,
    expected_selection: &ImsProfileSelectionConfig,
    current_selection: &ImsProfileSelectionConfig,
    restore_enabled: bool,
    line_present: bool,
) -> bool {
    expected_generation == current_generation
        && expected_selection == current_selection
        && restore_enabled
        && line_present
}

/// Restart a line after a profile-selection update without racing the previous
/// recovery task. `disconnect_live_for_line` invalidates the old generation, but
/// that task owns the retry flag until it observes cancellation and unwinds. A
/// waiter tied to both the saved selection and the new generation starts exactly
/// one replacement batch; a later PUT/disable/hot-unplug makes the waiter stale.
fn schedule_line_cellular_ims_profile_selection_restart(
    app: AppState,
    line: Arc<crate::services::line_registry::LineRuntime>,
    expected_selection: ImsProfileSelectionConfig,
    expected_generation: u64,
) {
    tokio::spawn(async move {
        let line_id = line.binding().line_id;
        loop {
            let current_selection = app
                .config_manager
                .get_line_cellular_ims_profile_selection(&line_id);
            if !cellular_ims_profile_restart_is_current(
                expected_generation,
                line.cellular_ims.generation(),
                &expected_selection,
                &current_selection,
                line_cellular_ims_restore_enabled(&app, &line),
                line.binding().present,
            ) {
                tracing::debug!(
                    line_id = %line_id,
                    expected_generation,
                    current_generation = line.cellular_ims.generation(),
                    "Discarding stale VoLTE profile-selection restart"
                );
                return;
            }
            if !line.cellular_ims_retry_in_progress() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        if start_line_cellular_ims_restore(
            app.clone(),
            Arc::clone(&line),
            "profile_selection_changed",
        )
        .await
        {
            return;
        }

        if line.cellular_ims_retry_in_progress() {
            tracing::debug!(
                line_id = %line_id,
                "VoLTE profile-selection restart was claimed by another recovery workflow"
            );
        } else {
            tracing::warn!(
                line_id = %line_id,
                "VoLTE profile-selection restart could not be started after the previous workflow stopped"
            );
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellularImsProfileBatchAction {
    Succeeded,
    Continue,
    WaitForNetwork,
    WaitForNativeEndpoint,
    WaitForRegister,
    StopRegister,
    Exhausted,
    AbortUnsafe,
    Cancelled,
}

fn cellular_ims_profile_batch_action(
    generation_current: bool,
    attempt: u32,
    max_attempts: u32,
    error: Option<&crate::connectivity::modems::ims::cellular_ims::CellularImsError>,
) -> CellularImsProfileBatchAction {
    if !generation_current {
        return CellularImsProfileBatchAction::Cancelled;
    }
    let Some(error) = error else {
        return CellularImsProfileBatchAction::Succeeded;
    };
    if error.code()
        == crate::connectivity::modems::ims::cellular_ims::errors::code::RUNTIME_CELLULAR_NETWORK_NOT_REGISTERED
    {
        CellularImsProfileBatchAction::WaitForNetwork
    } else if matches!(
        error.code(),
        crate::connectivity::modems::ims::cellular_ims::errors::code::DATA_SLOT_MODE_MISSING
            | crate::connectivity::modems::ims::cellular_ims::errors::code::RUNTIME_IMS_ENDPOINT_UNAVAILABLE
    ) {
        CellularImsProfileBatchAction::WaitForNativeEndpoint
    } else if crate::connectivity::modems::ims::cellular_ims::plan::FailureClass::from_error(error)
        == crate::connectivity::modems::ims::cellular_ims::plan::FailureClass::BasebandWedged
    {
        CellularImsProfileBatchAction::AbortUnsafe
    } else if error.retry_remaining().is_some() {
        CellularImsProfileBatchAction::WaitForRegister
    } else if matches!(error.code(), code::REGISTER_RETRY_STOPPED | code::REGISTER_RETRY_DEFERRED
        | code::BEARER_REQUIREMENTS_INVALID | code::BEARER_REQUIREMENTS_UNSUPPORTED | code::DHCP_PCSCF_FAILED
        | code::TLS_ENDPOINT_FAILED | code::TLS_AUTHORITY_INVALID | code::TLS_HANDSHAKE_FAILED | code::TLS_HANDSHAKE_TIMEOUT
        | code::TLS_IPSEC_UNSUPPORTED | code::CHANNEL_STREAM_BUDGET_EXHAUSTED
        | code::CHANNEL_STREAM_FRAME_INVALID | code::CHANNEL_STREAM_RESPONSE_OWNER_MISSING)
        || error.register_failure().is_some_and(|failure| {
            use crate::connectivity::core::register::{RegisterFailureKind, RegisterFailureStage};
            failure.min_expires.is_some()
                || failure.stage != RegisterFailureStage::Initial
                || !matches!(failure.kind, RegisterFailureKind::Negotiation | RegisterFailureKind::Transport)
        })
    {
        CellularImsProfileBatchAction::StopRegister
    } else if attempt < max_attempts {
        CellularImsProfileBatchAction::Continue
    } else {
        CellularImsProfileBatchAction::Exhausted
    }
}

fn line_native_ims_endpoint_available(line: &crate::services::line_registry::LineRuntime) -> bool {
    let binding = line.binding();
    let Some(device) = binding.control_device() else {
        return false;
    };
    line.ims_bearer
        .as_ref()
        .is_some_and(|transport| transport.endpoint_available(device))
}

fn cellular_ims_wait_for_native_endpoint(
    state: &mut crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsSnapshot,
    error: &crate::connectivity::modems::ims::cellular_ims::CellularImsError,
) {
    use crate::connectivity::modems::ims::cellular_ims::runtime::{
        CellularImsPhase, CellularImsRecoveryState, CellularImsStage,
    };
    state.phase = CellularImsPhase::Degraded;
    state.stage = CellularImsStage::Bearer;
    state.recovery_state = CellularImsRecoveryState::WaitingNativeEndpoint;
    state.last_error = Some(error.to_string());
    state.last_failure_at = Some(chrono::Utc::now().to_rfc3339());
    state.next_retry_at = None;
    // The periodic restore loop only reads endpoint readiness while waiting.
    // It does not bind/probe ports or restart any modem/service.
    state.manual_retry_available = false;
}

async fn wait_for_cellular_ims_batch_delay(
    line: &crate::services::line_registry::LineRuntime,
    batch_generation: u64,
    delay: Duration,
) -> bool {
    let deadline = Instant::now() + delay;
    loop {
        if line.cellular_ims.generation() != batch_generation {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        tokio::time::sleep((deadline - now).min(Duration::from_millis(100))).await;
    }
}

async fn wait_for_line_modem(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    batch_generation: u64,
) -> LineModemWait {
    for poll in 0..CELLULAR_IMS_MODEM_MISSING_POLLS {
        if line.cellular_ims.generation() != batch_generation
            || !line_cellular_ims_restore_enabled(app, line)
        {
            return LineModemWait::Cancelled;
        }
        let refreshed = app.line_registry.refresh().await.is_ok();
        if refreshed && line.binding().present {
            return if line.cellular_ims.mm_binding_ready() {
                LineModemWait::Ready
            } else {
                LineModemWait::Deferred
            };
        }
        line.cellular_ims
            .update_current(batch_generation, |state| {
                state.phase = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsPhase::Degraded;
                state.stage = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsStage::Modem;
                state.recovery_state =
                    crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::WaitingModem;
                state.last_error = Some(format!(
                    "cellular_ims_modem_missing_wait:{}/{}",
                    poll + 1,
                    CELLULAR_IMS_MODEM_MISSING_POLLS
                ));
                state.next_retry_at =
                    Some(cellular_ims_next_retry_at(CELLULAR_IMS_MODEM_MISSING_POLL_DELAY_SECS));
            })
            .await;
        if poll + 1 < CELLULAR_IMS_MODEM_MISSING_POLLS
            && !wait_for_cellular_ims_batch_delay(
                line,
                batch_generation,
                Duration::from_secs(CELLULAR_IMS_MODEM_MISSING_POLL_DELAY_SECS),
            )
            .await
        {
            return LineModemWait::Cancelled;
        }
    }

    // A missing stable line may simply be a removed USB modem or SIM tray.
    // Never restart the process-wide baseband to recover one absent line: that
    // would interrupt healthy calls on every other card. Preserve intent and
    // let the inventory reconciler start a fresh batch after hotplug.
    line.cellular_ims
        .update(|state| {
            state.phase = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsPhase::Degraded;
            state.recovery_state =
                crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::WaitingModem;
            state.manual_retry_available = false;
            state.next_retry_at = None;
            state.last_error = Some(code::LINE_NOT_PRESENT.to_string());
        })
        .await;
    LineModemWait::Deferred
}

async fn run_line_cellular_ims_restore_batch(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    source: &'static str,
    generation: u64,
) {
    run_line_cellular_ims_restore_round(app, line, source, generation).await;
    // Recovery is considered only after normal configured/PCO/DNS and profile
    // fallbacks have failed. It never interrupts an already registered line.
    // Shield the admitted maintenance task: dropping this caller must not
    // release its gates while MM is disabled or a command is still in flight.
    let recovery_app = app.clone();
    let recovery_line = Arc::clone(line);
    let recovered = tokio::spawn(async move {
        try_mm_pcscf_reattach(&recovery_app, &recovery_line, generation).await
    })
    .await
    .unwrap_or(false);
    if recovered && line.cellular_ims.generation() == generation {
        // Exactly one extra ordered batch, not recursion. The durable driver
        // budget is not reset by profile changes, application restarts or retry.
        run_line_cellular_ims_restore_round(app, line, source, generation).await;
    }
}

fn mm_pcscf_recovery_is_candidate(
    status: &crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus,
) -> bool {
    !status.registered
        && status.phase == "degraded"
        && status.stage == "pcscf"
        && status.recovery_state == "exhausted"
        && status.profile_source.as_deref() == Some("derived")
        && status.last_error.as_deref() == Some(code::RUNTIME_ALL_PCSCF_FAILED)
}

async fn mm_pcscf_recovery_policy_current(
    app: &AppState,
    line: &crate::services::line_registry::LineRuntime,
    generation: u64,
    modem: &str,
) -> bool {
    let binding = line.binding();
    let profile = app.config_manager.get_line_profile(&binding.line_id);
    line.cellular_ims.generation() == generation
        && line.cellular_ims.mm_binding_ready()
        && binding.present
        && binding.modem_path == modem
        && !binding.slot_conflict
        && profile.enabled
        && profile.cellular_ims_connection_enabled
        && !profile.airplane_mode_enabled
        && !profile.data_connection_enabled
        && !profile.vowifi.enabled
        && app.config_manager.get_cellular_backend().mode
            == crate::hardware::cellular::backends::config::BackendMode::Modemmanager
        && crate::hardware::cellular::backends::active_native().is_none()
        && app.line_registry.device_kind() == crate::hardware::devices::DeviceKind::Qcm410
        && !line_has_call_blocking_ims_switch(app, &binding.line_id).await
}

// Compensation is not another IMS attempt. Only explicit radio-off or a
// different owner/endpoint/SIM may veto restoring the radio we disabled.
// The driver independently verifies its retained unique owner and SIM.
fn mm_pcscf_radio_restore_policy_current(
    app: &AppState,
    line: &crate::services::line_registry::LineRuntime,
    modem: &str,
) -> bool {
    let binding = line.binding();
    let profile = app.config_manager.get_line_profile(&binding.line_id);
    binding.present
        && binding.modem_path == modem
        && !binding.slot_conflict
        && !profile.airplane_mode_enabled
        && app.config_manager.get_cellular_backend().mode
            == crate::hardware::cellular::backends::config::BackendMode::Modemmanager
        && crate::hardware::cellular::backends::active_native().is_none()
        && app.line_registry.device_kind() == crate::hardware::devices::DeviceKind::Qcm410
}

fn mm_pcscf_recovery_stopped(
    state: &mut crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsSnapshot,
) {
    use crate::connectivity::modems::ims::cellular_ims::runtime::{
        CellularImsPhase, CellularImsRecoveryState, CellularImsStage,
    };
    state.phase = CellularImsPhase::Degraded;
    state.stage = CellularImsStage::Modem;
    state.recovery_state = CellularImsRecoveryState::Exhausted;
    state.manual_retry_available = true;
    state.next_retry_at = None;
    state.last_error = Some(format!(
        "{}:mm_reporting_recovery_stopped",
        code::RUNTIME_ALL_PCSCF_FAILED
    ));
}

async fn try_mm_pcscf_reattach(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    generation: u64,
) -> bool {
    let runtime = Arc::new(line.cellular_ims.for_admission_generation(generation));
    if !runtime.task_is_current() || !mm_pcscf_recovery_is_candidate(&runtime.status().await) {
        return false;
    }
    let _transition = line.ims_registration.transition_lock.lock().await;
    let _bearer = line.bearer_operation_lock.lock().await;
    let _connect = line.cellular_ims_connect_lock.lock().await;
    let binding = line.binding();
    if !mm_pcscf_recovery_policy_current(app, line, generation, &binding.modem_path).await
        || !mm_pcscf_recovery_is_candidate(&line.cellular_ims.status().await)
    {
        return false;
    }
    // One physical modem can back multiple line objects. Never cycle it while
    // any other line on the same endpoint may own calls or data.
    if app.line_registry.all().await.iter().any(|other| {
        let other = other.binding();
        other.line_id != binding.line_id
            && other.present
            && (other.modem_path == binding.modem_path
                || other
                    .qmi_device
                    .as_ref()
                    .is_some_and(|device| binding.qmi_device.as_ref() == Some(device)))
    }) {
        return false;
    }
    match list_calls_for_line(app, &binding.line_id, &binding.modem_path).await {
        Ok(calls) if calls.calls.is_empty() => {}
        _ => return false,
    }
    let plan = match crate::hardware::devices::qcm410::mm_pcscf_recovery::RecoveryPlan::inspect(
        &binding.modem_path,
    )
    .await
    {
        Ok(Some(plan)) if plan.budget_available() => plan,
        Ok(_) => return false,
        Err(_) => {
            tracing::info!("MM P-CSCF recovery not admitted: context ownership is unverified");
            return false;
        }
    };
    // Normal cleanup observes the existing firmware grace period, releases the
    // namespace and bearer, and keeps unknown receipts. The driver refuses the
    // operation unless its exact original lease reports successful cleanup.
    crate::connectivity::modems::ims::cellular_ims::live::cleanup_live_for_profile_switch(
        &line.cellular_ims_live,
        &runtime,
    )
    .await;
    if !mm_pcscf_recovery_policy_current(app, line, generation, &binding.modem_path).await {
        if line.cellular_ims.generation() == generation {
            runtime.update(mm_pcscf_recovery_stopped).await;
        }
        return false;
    }
    let cid = plan.context_id();
    runtime.update(|state| {
        state.stage = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsStage::Modem;
        state.recovery_state = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::WaitingModem;
        state.manual_retry_available = false;
        state.next_retry_at = None;
    }).await;
    tracing::info!(line_id = %binding.line_id, cid, "MM P-CSCF reporting recovery starting; one bounded reattach");
    let result = plan
        .execute(
            || mm_pcscf_recovery_policy_current(app, line, generation, &binding.modem_path),
            || {
                std::future::ready(mm_pcscf_radio_restore_policy_current(
                    app,
                    line,
                    &binding.modem_path,
                ))
            },
        )
        .await;
    if line.cellular_ims.generation() != generation {
        return false;
    }
    match result {
        Ok(()) => {
            tracing::info!(line_id = %binding.line_id, cid, "MM P-CSCF reporting recovery completed; retrying original profile/family order");
            true
        }
        Err(error) => {
            tracing::warn!(line_id = %binding.line_id, %error, "MM P-CSCF recovery stopped; no automatic repeat");
            runtime.update(mm_pcscf_recovery_stopped).await;
            false
        }
    }
}

async fn run_line_cellular_ims_restore_round(
    app: &AppState,
    line: &Arc<crate::services::line_registry::LineRuntime>,
    source: &'static str,
    batch_generation: u64,
) {
    let runtime = Arc::new(line.cellular_ims.for_admission_generation(batch_generation));
    match wait_for_line_modem(app, line, batch_generation).await {
        LineModemWait::Ready => {}
        LineModemWait::Cancelled => return,
        LineModemWait::Deferred => return,
    }

    // QCA410 IMS is on the fixed primary qmi0 access leg. DATA6 is only a
    // prerequisite when ordinary cellular data was requested; IMS alone must
    // not be blocked because the project-created DATA6 endpoint is absent.
    if !line_native_ims_endpoint_available(line) {
        let error = crate::connectivity::modems::ims::cellular_ims::CellularImsError::new(
            crate::connectivity::modems::ims::cellular_ims::errors::code::DATA_SLOT_MODE_MISSING,
        );
        runtime.begin_profile_attempt_batch().await;
        runtime
            .update(|state| cellular_ims_wait_for_native_endpoint(state, &error))
            .await;
        return;
    }

    let _transition_guard = line.ims_registration.transition_lock.lock().await;
    if !runtime.task_is_current()
        || !apply_line_ims_access_policy_locked(
            app,
            line,
            Some(crate::connectivity::core::ims_access::ImsAccess::Cellular),
        )
        .await
    {
        return;
    }

    let line_id = line.binding().line_id;
    let line_profile = app.config_manager.get_line_profile(&line_id);
    let restore_policy = line_profile.cellular_ims_auto_restore;
    let candidates = line_profile.cellular_ims_profile_selection.attempts;
    let max_attempts = candidates.len() as u32;
    runtime.begin_profile_attempt_batch().await;
    runtime
        .update(|state| {
            state.retry_attempt = 0;
            state.retry_max = max_attempts;
        })
        .await;

    for (candidate_offset, candidate) in candidates.iter().enumerate() {
        if !runtime.task_is_current()
            || !line_ims_access_permits_bringup(
                app,
                line,
                crate::connectivity::core::ims_access::ImsAccess::Cellular,
            )
            .await
            .permits(crate::connectivity::core::ims_access::ImsAccess::Cellular)
        {
            return;
        }
        if candidate_offset > 0 {
            // The previous slot may have left a deliberately retained bearer
            // inside the Qualcomm firmware crash-avoidance window. Release it,
            // along with P-CSCF reporting, profile leases and any temporary
            // security/dialog state, before resolving the next source. Keep the
            // generation stable so this remains one ordered recovery batch.
            let _bearer_guard = line.bearer_operation_lock.lock().await;
            let _guard = line.cellular_ims_connect_lock.lock().await;
            if !runtime.task_is_current() {
                return;
            }
            crate::connectivity::modems::ims::cellular_ims::live::cleanup_live_for_profile_switch(
                &line.cellular_ims_live,
                &runtime,
            )
            .await;
        }
        let attempt = candidate_offset as u32 + 1;
        let profile = app.config_manager.get_line_profile(&line.binding().line_id);
        if !profile.enabled || !profile.cellular_ims_connection_enabled {
            runtime
                .update(|state| {
                    state.recovery_state =
                        crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::Idle;
                    state.recovery_source = None;
                    state.next_retry_at = None;
                    state.manual_retry_available = false;
                })
                .await;
            return;
        }

        runtime.begin_profile_attempt(attempt, candidate).await;
        let refreshed = app.line_registry.refresh().await;
        if !runtime.task_is_current() {
            return;
        }
        if let Err(error) = refreshed {
            let attempt_error =
                crate::connectivity::modems::ims::cellular_ims::CellularImsError::with_detail(
                    code::MODEM_REFRESH_FAILED,
                    error.to_string(),
                );
            runtime
                .update(|state| {
                    state.phase = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsPhase::Degraded;
                    state.stage = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsStage::Modem;
                    state.recovery_state =
                        crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::WaitingModem;
                    state.last_error = Some(attempt_error.to_string());
                    state.next_retry_at =
                        Some(cellular_ims_next_retry_at(CELLULAR_IMS_MODEM_MISSING_POLL_DELAY_SECS));
                })
                .await;
            runtime
                .finish_profile_attempt(attempt, candidate, "failed", Some(&attempt_error))
                .await;
            if attempt < max_attempts {
                if !wait_for_cellular_ims_batch_delay(
                    line,
                    batch_generation,
                    Duration::from_secs(CELLULAR_IMS_MODEM_MISSING_POLL_DELAY_SECS),
                )
                .await
                {
                    return;
                }
                continue;
            }
            break;
        }
        if !line.binding().present {
            match wait_for_line_modem(app, line, batch_generation).await {
                LineModemWait::Ready => {}
                LineModemWait::Cancelled | LineModemWait::Deferred => return,
            }
        }
        let binding = line.binding();
        let device =
            match crate::connectivity::modems::ims::cellular_ims::live::CellularImsDeviceBinding::from_modem(
                &binding,
            ) {
                Ok(device) => device,
                Err(error) => {
                    runtime
                        .update(|state| state.last_error = Some(error.to_string()))
                        .await;
                    runtime
                        .finish_profile_attempt(attempt, candidate, "failed", Some(&error))
                        .await;
                    continue;
                }
            };
        runtime
            .update(|state| {
                state.recovery_state =
                    crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::Connecting;
                state.recovery_source = Some(source.to_string());
                state.retry_attempt = attempt;
                state.next_retry_at = None;
                state.manual_retry_available = false;
                state.reconnect_count = state.reconnect_count.saturating_add(1);
            })
            .await;

        let result = {
            let _bearer_guard = line.bearer_operation_lock.lock().await;
            // A flight-mode toggle may have completed while this batch waited
            // for the bearer gate. Its old profile/device snapshot is not new
            // permission to allocate an IMS bearer or turn RF back on.
            let profile = app.config_manager.get_line_profile(&binding.line_id);
            if !runtime.task_is_current()
                || !line.binding().present
                || !profile.enabled
                || profile.airplane_mode_enabled
                || !profile.cellular_ims_connection_enabled
            {
                return;
            }
            match prepare_line_data_slot_for_cellular_ims(app, line, &profile).await {
                Ok(data_slot_mode) => match ims_override_for_line(app, &binding.line_id).await {
                    Err(error) => Err(
                        crate::connectivity::modems::ims::cellular_ims::CellularImsError::with_detail(
                            code::SIM_OVERRIDE_NOT_READY,
                            error,
                        ),
                    ),
                    Ok((_, sim_override)) => {
                        let _guard = line.cellular_ims_connect_lock.lock().await;
                        if !runtime.task_is_current() { return; }
                        if line.cellular_ims.status().await.registered {
                            Ok(line.cellular_ims.status().await)
                        } else {
                            crate::connectivity::modems::ims::cellular_ims::live::connect_live_for_line(
                                &line.cellular_ims_live,
                                &device,
                                line.ims_bearer.as_deref(),
                                &runtime,
                                &line.ims_access_network,
                                candidate,
                                profile.roaming_allowed,
                                data_slot_mode,
                                app.config_manager
                                    .get_line_sms_path_policy(&binding.line_id)
                                    .dedupe_enabled,
                                profile_store(app),
                                sim_override,
                                Arc::clone(&app.database),
                                Arc::clone(&app.notification_sender),
                            )
                            .await
                        }
                    }
                },
                Err(error) => Err(error),
            }
        };
        // A crash can withdraw MM admission before Connect returns. Record its
        // physical-line safety consequence first; scoped runtime publication
        // below must still reject old SIM/generation results.
        let unsafe_failure = result
            .as_ref()
            .err()
            .and_then(|error| line.observe_cellular_ims_failure(error));
        if !runtime.task_is_current()
            || result
                .as_ref()
                .err()
                .is_some_and(|error| error.code() == "cellular_ims_mm_binding_calibrating")
        {
            return; // Unknown MM inventory is a prerequisite, not profile exhaustion.
        }
        let batch_action = cellular_ims_profile_batch_action(
            line.cellular_ims.generation() == batch_generation,
            attempt,
            max_attempts,
            result.as_ref().err(),
        );
        if batch_action == CellularImsProfileBatchAction::Cancelled {
            return;
        }
        match result {
            Ok(_) => {
                runtime
                    .finish_profile_attempt(attempt, candidate, "succeeded", None)
                    .await;
                // This baseband accepted an IMS session, so any earlier wedge was
                // a transient firmware race rather than a standing refusal. Drop
                // the backoff so the next failure starts from the base window.
                line.clear_baseband_wedge();
                runtime
                    .update(|state| {
                        state.recovery_state =
                            crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::Registered;
                        state.manual_retry_available = false;
                        state.next_retry_at = None;
                    })
                    .await;
                info!(
                    line_id = %binding.line_id,
                    attempt,
                    source,
                    requested_profile_source = candidate.source.as_str(),
                    requested_profile_id = ?candidate.profile_id,
                    "VoLTE IMS restore registered"
                );
                return;
            }
            Err(error) => {
                runtime
                    .finish_profile_attempt(attempt, candidate, "failed", Some(&error))
                    .await;
                // Pre-live errors do not pass through connect_live_for_line's
                // diagnostic update. Preserve their actual cause instead of
                // replacing it with "profile attempts exhausted".
                runtime
                    .update(|state| {
                        state.last_error = Some(error.to_string());
                        state.last_failure_at = Some(chrono::Utc::now().to_rfc3339());
                    })
                    .await;
                warn!(
                    line_id = %binding.line_id,
                    attempt,
                    source,
                    requested_profile_source = candidate.source.as_str(),
                    requested_profile_id = ?candidate.profile_id,
                    error = %error,
                    "VoLTE IMS restore attempt failed"
                );
                // The modem exists, but the SIM has not registered on a
                // cellular network yet. This prerequisite is independent of
                // the IMS profile source, so do not waste the remaining
                // database/catalog/derived attempts. Leave automatic recovery
                // enabled; the periodic restore loop will resume after the
                // modem reaches registered/connected.
                if batch_action == CellularImsProfileBatchAction::WaitForNetwork {
                    let delay = 30;
                    runtime
                        .update(|state| {
                            state.phase = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsPhase::Degraded;
                            state.stage = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsStage::Radio;
                            state.recovery_state =
                                crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::Idle;
                            state.manual_retry_available = false;
                            state.next_retry_at = Some(cellular_ims_next_retry_at(delay));
                            state.last_error = Some(error.to_string());
                            state.last_failure_at = Some(chrono::Utc::now().to_rfc3339());
                        })
                        .await;
                    return;
                }
                if batch_action == CellularImsProfileBatchAction::WaitForNativeEndpoint {
                    runtime
                        .update(|state| cellular_ims_wait_for_native_endpoint(state, &error))
                        .await;
                    return;
                }
                // A wedged baseband must not be retried. Re-issuing IMS PDP
                // activation against it can escalate to a modem subsystem
                // restart and take the whole device down, so stop the batch and
                // wait for an explicit operator retry instead.
                if batch_action == CellularImsProfileBatchAction::AbortUnsafe {
                    // Recorded before the admission check, without publishing
                    // any stale-generation status or incrementing it twice.
                    let (permanent, cooldown) = unsafe_failure
                        .expect("unsafe batch failure was observed before admission checks");
                    warn!(
                        line_id = %binding.line_id,
                        error = %error,
                        permanent,
                        cooldown_secs = cooldown.map(|value| value.as_secs()),
                        "VoLTE IMS restore aborted: the baseband refused the session in a way that is unsafe to retry"
                    );
                    runtime
                        .update(|state| {
                            state.phase = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsPhase::Degraded;
                            state.recovery_state =
                                crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::Exhausted;
                            state.manual_retry_available = !permanent;
                            state.next_retry_at = None;
                            state.last_error = Some(format!("cellular_ims_baseband_wedged:{error}"));
                            state.last_failure_at = Some(chrono::Utc::now().to_rfc3339());
                        })
                        .await;
                    return;
                }
                if batch_action == CellularImsProfileBatchAction::WaitForRegister {
                    // The live handle has already checked every eligible
                    // endpoint and retained the same-SIM not-before state.
                    let remaining = error.retry_remaining().unwrap_or(Duration::from_secs(30));
                    let delay = remaining.as_secs().saturating_add(1);
                    runtime.update(|state| {
                        state.phase = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsPhase::Degraded;
                        state.recovery_state = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::Idle;
                        state.manual_retry_available = false;
                        state.next_retry_at = Some(cellular_ims_next_retry_at(delay));
                    }).await;
                    return;
                }
                if batch_action == CellularImsProfileBatchAction::StopRegister {
                    break;
                }
                if batch_action == CellularImsProfileBatchAction::Continue {
                    let delay = restore_policy.retry_delay_secs.clamp(5, 180);
                    runtime
                        .update(|state| {
                            state.next_retry_at = Some(cellular_ims_next_retry_at(delay))
                        })
                        .await;
                    if !wait_for_cellular_ims_batch_delay(
                        line,
                        batch_generation,
                        Duration::from_secs(delay),
                    )
                    .await
                    {
                        return;
                    }
                }
            }
        }
    }

    runtime
        .update(|state| {
            state.phase = crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsPhase::Degraded;
            state.recovery_state =
                crate::connectivity::modems::ims::cellular_ims::runtime::CellularImsRecoveryState::Exhausted;
            state.manual_retry_available = true;
            state.next_retry_at = None;
            if state.last_error.is_none() {
                state.last_error = Some(code::PROFILE_ATTEMPTS_EXHAUSTED.to_string());
            }
        })
        .await;
}

/// Keep explicitly enabled VoLTE lines alive, but stop after one bounded batch.
/// A later registered-session failure starts a fresh batch; an exhausted batch
/// waits for an explicit Web retry instead of looping forever.
pub fn spawn_cellular_ims_auto_restore(app: AppState) {
    tokio::spawn(async move {
        let started_at = Instant::now();
        loop {
            let _ = app.line_registry.refresh().await;
            for profile in app
                .config_manager
                .get_line_profiles()
                .iter()
                .filter(|profile| {
                    profile.enabled
                        && profile.cellular_ims_connection_enabled
                        && !profile.airplane_mode_enabled
                })
            {
                if started_at.elapsed()
                    < Duration::from_secs(
                        profile
                            .cellular_ims_auto_restore
                            .initial_delay_secs
                            .clamp(5, 300),
                    )
                {
                    continue;
                }
                let Some(line) = app.line_registry.get(&profile.line_id).await else {
                    continue;
                };
                if !line.binding().present {
                    continue;
                }
                let status = line.cellular_ims.status().await;
                if status.registered
                    || status.next_retry_at.as_deref().and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                        .is_some_and(|deadline| deadline > chrono::Utc::now())
                    || status.manual_retry_available
                    || line.cellular_ims_retry_in_progress()
                    || (status.recovery_state == "waiting_native_endpoint"
                        && !line_native_ims_endpoint_available(&line))
                {
                    continue;
                }
                start_line_cellular_ims_restore(app.clone(), line, "automatic").await;
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
}

fn persist_vowifi_runtime_snapshot(app: &AppState, line_id: &str, status: &VowifiStatusResponse) {
    let profile_meta = status.profile.profile.as_ref();
    if let Err(err) =
        app.database
            .upsert_vowifi_runtime_snapshot(crate::platform::db::NewVowifiRuntimeSnapshot {
                line_id,
                phase: status.phase,
                profile_id: profile_meta.map(|profile| profile.profile_id),
                plmn: profile_meta.map(|profile| profile.plmn),
                identity_ready: status.readiness.identity_ready,
                sim_auth_ready: status.readiness.sim_auth_ready,
                profile_matched: status.readiness.profile_matched,
                epdg_ready: status.readiness.epdg_ready,
                ike_ready: status.readiness.ike_ready,
                child_sa_ready: status.readiness.child_sa_ready,
                esp_ready: status.readiness.esp_ready,
                ims_registered: status.readiness.ims_registered,
                sms_ready: status.readiness.sms_ready,
                degraded_reason: status.degraded_reason.as_deref(),
            })
    {
        warn!(error = %err, "Failed to persist VoWiFi runtime snapshot");
    }
}

pub async fn get_vowifi_status_handler(
    Path(line_id): Path<String>,
    Query(query): Query<VowifiStatusQuery>,
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<VowifiStatusResponse>>) {
    let line_id = match resolve_vowifi_diagnostic_line_id(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    };
    let status = current_vowifi_status(&app, &line_id, query.live.unwrap_or(true)).await;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", status)),
    )
}

async fn vowifi_diagnostics_for_line(
    app: &AppState,
    line_id: &str,
    query: &VowifiListQuery,
) -> Result<VowifiDiagnosticsResponse, String> {
    let status = current_vowifi_status(app, line_id, query.live.unwrap_or(true)).await;
    let trace_filter = query
        .trace_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let persisted_snapshot = app
        .database
        .get_vowifi_runtime_snapshot_for_line(line_id)
        .map_err(|error| error.to_string())?;
    let events = app
        .database
        .get_vowifi_runtime_events_for_line(
            line_id,
            query.limit.unwrap_or(100),
            query.offset.unwrap_or(0),
            trace_filter.as_deref(),
        )
        .map_err(|error| error.to_string())?;
    let sms_deliveries = app
        .database
        .get_vowifi_sms_deliveries_for_line(line_id, 200, 0)
        .map_err(|error| error.to_string())?;
    let soak_runs = app
        .database
        .get_vowifi_soak_runs_for_line(line_id, 20, 0)
        .map_err(|error| error.to_string())?;
    let restore = app
        .database
        .get_vowifi_esim_restore_for_line(line_id)
        .map_err(|error| error.to_string())?;

    Ok(vowifi_diagnostics::build_diagnostics_response(
        Some(line_id.to_string()),
        status,
        persisted_snapshot,
        events,
        sms_deliveries,
        soak_runs,
        restore,
        trace_filter,
    ))
}

pub async fn get_vowifi_diagnostics_handler(
    Path(line_id): Path<String>,
    Query(query): Query<VowifiListQuery>,
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<VowifiDiagnosticsResponse>>) {
    let line_id = match resolve_vowifi_diagnostic_line_id(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    };
    match vowifi_diagnostics_for_line(&app, &line_id, &query).await {
        Ok(diagnostics) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", diagnostics)),
        ),
        Err(error) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {error}"))),
        ),
    }
}

pub async fn get_vowifi_events_handler(
    Path(line_id): Path<String>,
    Query(query): Query<VowifiListQuery>,
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<VowifiRuntimeEventsResponse>>) {
    let line_id = match resolve_vowifi_diagnostic_line_id(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    };
    let result = app.database.get_vowifi_runtime_events_for_line(
        &line_id,
        query.limit.unwrap_or(100),
        query.offset.unwrap_or(0),
        query.trace_id.as_deref(),
    );
    match result {
        Ok(events) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", events)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", err))),
        ),
    }
}

pub async fn get_vowifi_soak_runs_handler(
    Path(line_id): Path<String>,
    Query(query): Query<VowifiListQuery>,
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<VowifiSoakRunsResponse>>) {
    let line_id = match resolve_vowifi_diagnostic_line_id(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    };
    let result = app.database.get_vowifi_soak_runs_for_line(
        &line_id,
        query.limit.unwrap_or(20),
        query.offset.unwrap_or(0),
    );
    match result {
        Ok(runs) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", runs)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", err))),
        ),
    }
}

pub async fn get_vowifi_sms_deliveries_handler(
    Path(line_id): Path<String>,
    Query(query): Query<VowifiListQuery>,
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<VowifiSmsDeliveriesResponse>>) {
    let line_id = match resolve_vowifi_diagnostic_line_id(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    };
    let result = app.database.get_vowifi_sms_deliveries_for_line(
        &line_id,
        query.limit.unwrap_or(50),
        query.offset.unwrap_or(0),
    );
    match result {
        Ok(deliveries) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", deliveries)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", err))),
        ),
    }
}

pub async fn get_vowifi_sms_delivery_handler(
    Path((line_id, message_id)): Path<(String, String)>,
    State(app): State<AppState>,
) -> (
    StatusCode,
    Json<ApiResponse<Option<crate::platform::db::VowifiSmsDeliveryEntry>>>,
) {
    let line_id = match resolve_vowifi_diagnostic_line_id(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    };
    let result = app
        .database
        .get_vowifi_sms_delivery_for_line(&line_id, &message_id);
    match result {
        Ok(delivery) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", delivery)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", err))),
        ),
    }
}

pub async fn get_vowifi_esim_restore_handler(
    Path(line_id): Path<String>,
    State(app): State<AppState>,
) -> (
    StatusCode,
    Json<ApiResponse<Option<VowifiEsimRestoreEntry>>>,
) {
    let line_id = match resolve_vowifi_diagnostic_line_id(&app, &line_id).await {
        Ok(line_id) => line_id,
        Err(error) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(error))),
    };
    let result = app.database.get_vowifi_esim_restore_for_line(&line_id);
    match result {
        Ok(restore) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", restore)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", err))),
        ),
    }
}

pub async fn get_voice_path_policy_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<VoicePathPolicy>>) {
    if resolve_control_line(&app, &line_id).await.is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            app.config_manager.get_line_voice_path_policy(&line_id),
        )),
    )
}

pub async fn set_voice_path_policy_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<VoicePathPolicy>,
) -> (StatusCode, Json<ApiResponse<VoicePathPolicy>>) {
    let Some(line) = resolve_control_line(&app, &line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    match app
        .config_manager
        .set_line_voice_path_policy(&line_id, payload)
    {
        Ok(policy) => {
            line.voice_access.set_policy(policy.clone());
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("Saved", policy)),
            )
        }
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {err}"))),
        ),
    }
}

/// Which IMS access legs may hold a *registration* for this line.
///
/// Deliberately a separate endpoint from `voice/path-policy`: that orders
/// **originating** calls across already-registered legs, while this decides which
/// legs register at all. See `connectivity::core::ims_access`.
// `Default` is required by `ApiResponse::error`, which both handlers below use
// on the not-found path.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize)]
pub struct ImsAccessPreferencePayload {
    pub preference: crate::connectivity::core::ims_access::ImsAccessPreference,
}

pub async fn get_ims_access_preference_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<ImsAccessPreferencePayload>>) {
    if resolve_control_line(&app, &line_id).await.is_none()
        && !app
            .config_manager
            .get_line_profiles()
            .iter()
            .any(|profile| profile.line_id == line_id)
    {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            ImsAccessPreferencePayload {
                preference: app.config_manager.get_line_ims_access_preference(&line_id),
            },
        )),
    )
}

pub async fn set_ims_access_preference_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<ImsAccessPreferencePayload>,
) -> (StatusCode, Json<ApiResponse<ImsAccessPreferencePayload>>) {
    let line = resolve_control_line(&app, &line_id).await;
    if line.is_none()
        && !app
            .config_manager
            .get_line_profiles()
            .iter()
            .any(|profile| profile.line_id == line_id)
    {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    }
    match app
        .config_manager
        .set_line_ims_access_preference(&line_id, payload.preference)
    {
        Ok(preference) => {
            // The transition is asynchronous and call-aware. Both enabled
            // intents remain unchanged; status reports desired vs applied.
            if let Some(line) = line {
                spawn_line_ims_access_reconcile(&app, line);
            }
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Saved; IMS access reconciliation queued",
                    ImsAccessPreferencePayload { preference },
                )),
            )
        }
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {err}"))),
        ),
    }
}

pub async fn get_web_call_capabilities_handler(
) -> (StatusCode, Json<ApiResponse<WebCallCapabilitiesResponse>>) {
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            WebCallCapabilitiesResponse {
                available: false,
                control_plane_ready: true,
                ingress: MediaIngressCapabilities::unwired(),
                recommended_adapter: "browser_webrtc_gateway".to_string(),
                required_media_security: vec![
                    "wss".to_string(),
                    "webrtc_dtls_srtp".to_string(),
                    "ice".to_string(),
                    "short_lived_session_token".to_string(),
                ],
                note: "网页可作为独立内部话机，但浏览器不能直接收发 IMS SIP/RTP；需先接入可插拔 WebRTC 媒体网关。".to_string(),
            },
        )),
    )
}

pub(crate) fn temperature_sensor_label(sensor_type: &str, zone: &str) -> String {
    let source = if sensor_type.trim().is_empty() {
        if zone.trim().is_empty() {
            "unknown"
        } else {
            zone.trim()
        }
    } else {
        sensor_type.trim()
    };
    let normalized = source.to_ascii_lowercase().replace('_', "-");

    if ["modem", "baseband", "wwan", "qmi", "mhi"]
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return "基带".to_string();
    }
    if ["gpu", "adreno"]
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return "GPU".to_string();
    }
    if ["camera", "cam", "isp"]
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return "摄像头".to_string();
    }
    if ["wifi", "wlan"]
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return "Wi-Fi".to_string();
    }
    if ["battery", "batt"]
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return "电池".to_string();
    }
    if ["charger", "charge"]
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return "充电".to_string();
    }
    if ["pmic", "power"]
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return "电源管理".to_string();
    }
    if ["soc", "tsens"]
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return "SoC".to_string();
    }
    if ["skin", "shell", "case"]
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return "外壳".to_string();
    }
    if ["ambient", "board"]
        .iter()
        .any(|pattern| normalized.contains(pattern))
    {
        return "环境".to_string();
    }

    if let Some((first, second)) = extract_number_range_after(&normalized, "cpu") {
        return second
            .map(|second| format!("CPU {first}-{second}"))
            .unwrap_or_else(|| format!("CPU {first}"));
    }
    if normalized.contains("cpu") {
        return "CPU".to_string();
    }

    if let Some((first, second)) = extract_number_range_after(&normalized, "core") {
        return second
            .map(|second| format!("核心 {first}-{second}"))
            .unwrap_or_else(|| format!("核心 {first}"));
    }
    if normalized.contains("core") {
        return "核心".to_string();
    }

    let cleaned = source
        .replace(['-', '_', ' '], " ")
        .split_whitespace()
        .filter(|part| {
            !matches!(
                part.to_ascii_lowercase().as_str(),
                "thermal" | "therm" | "temperature" | "temp" | "sensor" | "zone"
            )
        })
        .collect::<Vec<_>>()
        .join(" ");

    if cleaned.is_empty() {
        source.to_string()
    } else {
        cleaned
    }
}

fn extract_number_range_after(value: &str, prefix: &str) -> Option<(String, Option<String>)> {
    let start = value.find(prefix)? + prefix.len();
    let chars = value[start..].char_indices();
    let mut first_start = None;
    for (index, ch) in chars {
        if ch.is_ascii_digit() {
            first_start = Some(start + index);
            break;
        }
    }
    let first_start = first_start?;
    let first_end = value[first_start..]
        .char_indices()
        .find_map(|(index, ch)| (!ch.is_ascii_digit()).then_some(first_start + index))
        .unwrap_or(value.len());
    let first = value[first_start..first_end].to_string();

    let after_first = &value[first_end..];
    let mut second_start = None;
    for (index, ch) in after_first.char_indices() {
        if ch.is_ascii_digit() {
            second_start = Some(first_end + index);
            break;
        }
        if ch.is_ascii_alphabetic() {
            break;
        }
    }
    let Some(second_start) = second_start else {
        return Some((first, None));
    };
    let second_end = value[second_start..]
        .char_indices()
        .find_map(|(index, ch)| (!ch.is_ascii_digit()).then_some(second_start + index))
        .unwrap_or(value.len());
    Some((first, Some(value[second_start..second_end].to_string())))
}

pub(crate) fn read_temperature_sensors() -> Vec<ThermalZone> {
    use std::fs;
    use std::path::Path;

    let thermal_path = Path::new("/sys/class/thermal");
    let mut sensors = Vec::new();

    if let Ok(entries) = fs::read_dir(thermal_path) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();

            if name.starts_with("thermal_zone") {
                let zone_path = entry.path();
                let sensor_type = fs::read_to_string(zone_path.join("type"))
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                let temperature = fs::read_to_string(zone_path.join("temp"))
                    .ok()
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .map(|t| t as f64 / 1000.0)
                    .unwrap_or(0.0);

                let label = temperature_sensor_label(&sensor_type, &name);
                sensors.push(ThermalZone {
                    zone: name.to_string(),
                    sensor_type,
                    label,
                    temperature,
                });
            }
        }
    }
    sensors.sort_by(|a, b| a.zone.cmp(&b.zone));
    sensors
}

/// GET /api/stats
pub async fn get_system_stats(State(dbus_conn): State<Arc<Connection>>) -> impl IntoResponse {
    let result: Result<SystemStatsResponse, String> = async {
        let interfaces =
            get_active_interfaces().map_err(|e| format!("Failed to get interfaces: {}", e))?;

        let mut initial: Vec<(String, u64, u64)> = Vec::new();
        for iface in &interfaces {
            if let Ok((rx, tx)) = read_interface_stats(iface, Some(&dbus_conn)).await {
                initial.push((iface.clone(), rx, tx));
            }
        }

        // 并行执行 CPU 采样 (200ms) 和网速采样间隔 (1000ms)，节省 200ms
        let (cpu_usage, _) = tokio::join!(
            async { sample_cpu_usage().await.unwrap_or(0.0) },
            tokio::time::sleep(tokio::time::Duration::from_millis(1000)),
        );

        let mut speed_data = Vec::new();
        let elapsed = 1.0_f64;
        for (interface, rx1, tx1) in &initial {
            if let Ok((rx2, tx2)) = read_interface_stats(interface, Some(&dbus_conn)).await {
                let rx_speed = rx2.saturating_sub(*rx1);
                let tx_speed = tx2.saturating_sub(*tx1);
                speed_data.push(NetworkSpeed {
                    interface: interface.clone(),
                    rx_bytes_per_sec: rx_speed,
                    tx_bytes_per_sec: tx_speed,
                    total_rx_bytes: rx2,
                    total_tx_bytes: tx2,
                });
            }
        }

        let (total, available, cached, buffers) = read_memory_info()?;
        let used = total.saturating_sub(available);
        let used_percent = if total > 0 {
            (used as f64 / total as f64) * 100.0
        } else {
            0.0
        };
        let disk = read_disk_info();
        let mut cpu_load = read_cpu_load_sync().unwrap_or_default();
        cpu_load.load_percent = cpu_usage;
        let (uptime, idle) = read_uptime()?;
        let formatted = format_uptime(uptime);
        let system_info = read_system_info()?;
        let temperature = read_temperature_sensors();

        Ok(SystemStatsResponse {
            network_speed: NetworkSpeedResponse {
                interfaces: speed_data,
                interval_seconds: elapsed,
            },
            memory: MemoryInfo {
                total_bytes: total,
                available_bytes: available,
                used_bytes: used,
                used_percent,
                cached_bytes: cached,
                buffers_bytes: buffers,
            },
            disk,
            cpu_load,
            uptime: UptimeInfo {
                uptime_seconds: uptime,
                idle_seconds: idle,
                uptime_formatted: formatted,
            },
            system_info,
            temperature,
        })
    }
    .await;

    match result {
        Ok(data) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", data)),
        ),
        Err(msg) => (
            StatusCode::OK,
            Json(ApiResponse::<SystemStatsResponse>::error(msg)),
        ),
    }
}

/// GET /api/stats/cpu
pub async fn get_cpu_info() -> impl IntoResponse {
    match read_cpu_info() {
        Ok(info) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", info)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<CpuInfo>::error(format!("Failed: {}", e))),
        ),
    }
}

/// GET /api/connectivity
pub async fn get_connectivity_check() -> (StatusCode, Json<ApiResponse<ConnectivityCheckResponse>>)
{
    // 两个 ping 并行执行，超时从 2s 缩短到 1s
    let (ipv4_result, ipv6_result) = tokio::join!(
        async_ping_host("223.5.5.5", false),
        async_ping_host("2400:3200::1", true),
    );
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Connectivity check completed",
            ConnectivityCheckResponse {
                ipv4: ipv4_result,
                ipv6: ipv6_result,
            },
        )),
    )
}

pub(crate) async fn async_ping_host(target: &str, is_ipv6: bool) -> PingResult {
    let cmd = if is_ipv6 { "ping6" } else { "ping" };
    let output = tokio::process::Command::new(cmd)
        .args(["-c", "1", "-W", "1", target])
        .output()
        .await;
    match output {
        Ok(result) => {
            if result.status.success() {
                let stdout = String::from_utf8_lossy(&result.stdout);
                let latency = parse_ping_latency(&stdout);
                PingResult {
                    success: true,
                    latency_ms: latency,
                    target: target.to_string(),
                    error: None,
                }
            } else {
                let stderr = String::from_utf8_lossy(&result.stderr);
                PingResult {
                    success: false,
                    latency_ms: None,
                    target: target.to_string(),
                    error: Some(if stderr.is_empty() {
                        "Unreachable".to_string()
                    } else {
                        stderr.trim().to_string()
                    }),
                }
            }
        }
        Err(e) => PingResult {
            success: false,
            latency_ms: None,
            target: target.to_string(),
            error: Some(format!("Failed: {}", e)),
        },
    }
}

fn parse_ping_latency(output: &str) -> Option<f64> {
    for line in output.lines() {
        if let Some(time_pos) = line.find("time=") {
            let after_time = &line[time_pos + 5..];
            let num_str: String = after_time
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            if let Ok(latency) = num_str.parse::<f64>() {
                return Some(latency);
            }
        }
    }
    None
}

/// POST /api/system/reboot
pub async fn system_reboot(
    State(app): State<AppState>,
    Json(payload): Json<SystemRebootRequest>,
) -> impl IntoResponse {
    let delay = payload.delay_seconds;
    app.system_event_emitter
        .emit_code(
            system_event_codes::SYSTEM_SERVICE_REBOOT_REQUESTED,
            system_event_severity::WARNING,
            system_event_status::TRIGGERED,
            "system",
            format!("用户触发系统重启，延迟 {} 秒执行", delay),
        )
        .await;
    let system_events = Arc::clone(&app.system_event_emitter);
    let dbus_conn = Arc::clone(&app.dbus_conn);
    tokio::spawn(async move {
        run_safe_os_reboot_sequence(delay, dbus_conn, system_events).await;
    });
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            format!("System will perform safe OS reboot in {} seconds", delay),
            json!({ "delay_seconds": delay }),
        )),
    )
}

pub async fn run_safe_os_reboot_sequence(
    delay_seconds: u32,
    dbus_conn: Arc<Connection>,
    system_events: Arc<crate::services::system::system_event::SystemEventEmitter>,
) {
    if delay_seconds > 0 {
        tokio::time::sleep(tokio::time::Duration::from_secs(delay_seconds as u64)).await;
    }

    info!("Starting safe OS reboot sequence");

    if let Some(message) = disable_all_modem_radios_for_reboot(&dbus_conn).await {
        system_events
            .emit_code(
                system_event_codes::SYSTEM_SERVICE_REBOOT_PREP_FAILED,
                system_event_severity::WARNING,
                system_event_status::FAILED,
                "disable modem radio",
                message,
            )
            .await;
    }
    if crate::hardware::cellular::backends::active_native().is_none() {
        if let Some(message) = run_reboot_prep_command(
            "stop ModemManager IPC service",
            "systemctl",
            &["stop", "ModemManager"],
            false,
        ) {
            system_events
                .emit_code(
                    system_event_codes::SYSTEM_SERVICE_REBOOT_PREP_FAILED,
                    system_event_severity::WARNING,
                    system_event_status::FAILED,
                    "stop ModemManager IPC service",
                    message,
                )
                .await;
        }
        let _ = run_reboot_prep_command("stop qmi-proxy", "killall", &["qmi-proxy"], true);
        cleanup_modemmanager_runtime_cache();
    }
    if let Some(message) = run_reboot_prep_command("flush filesystem cache", "sync", &[], false) {
        system_events
            .emit_code(
                system_event_codes::SYSTEM_SERVICE_REBOOT_PREP_FAILED,
                system_event_severity::WARNING,
                system_event_status::FAILED,
                "flush filesystem cache",
                message,
            )
            .await;
    }

    tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;

    info!("Safe OS reboot preparation complete, executing reboot");
    if let Err(err) = Command::new("reboot").output() {
        error!(error = %err, "Failed to execute reboot command");
    }
}

async fn disable_all_modem_radios_for_reboot(conn: &Connection) -> Option<String> {
    let modem_paths = match modem::list_modem_paths(conn).await {
        Ok(paths) if !paths.is_empty() => paths,
        Ok(_) => return Some("重启预处理步骤失败: ModemManager 未枚举到任何基带".to_string()),
        Err(error) => {
            return Some(format!(
                "重启预处理步骤失败: 无法枚举 ModemManager 基带: {error}"
            ))
        }
    };

    let mut failures = Vec::new();
    for modem_path in modem_paths {
        match modem::set_modem_enabled(conn, &modem_path, false).await {
            Ok(_) => info!(modem_path = %modem_path, "Disabled modem radio for safe OS reboot"),
            Err(error) => failures.push(format!("{modem_path}: {error}")),
        }
    }
    if failures.is_empty() {
        None
    } else {
        Some(format!(
            "重启预处理步骤失败: 部分基带射频未关闭: {}",
            failures.join("; ")
        ))
    }
}

fn run_reboot_prep_command(
    label: &str,
    program: &str,
    args: &[&str],
    allow_failure: bool,
) -> Option<String> {
    match Command::new(program).args(args).output() {
        Ok(output) if output.status.success() => {
            info!(step = label, "Safe OS reboot step completed");
            None
        }
        Ok(output) => {
            let severity = if allow_failure {
                "optional"
            } else {
                "required"
            };
            warn_reboot_prep_failure(label, program, severity, &output);
            if allow_failure {
                None
            } else {
                Some(format!(
                    "重启预处理步骤失败: {label}; command={program}; status={}",
                    output.status
                ))
            }
        }
        Err(err) if allow_failure => {
            warn!(step = label, command = program, error = %err, "Optional safe OS reboot step failed");
            None
        }
        Err(err) => {
            warn!(step = label, command = program, error = %err, "Safe OS reboot step failed");
            Some(format!(
                "重启预处理步骤失败: {label}; command={program}; error={err}"
            ))
        }
    }
}

fn cleanup_modemmanager_runtime_cache() {
    const CACHE_DIR: &str = "/var/lib/ModemManager";

    match fs::read_dir(CACHE_DIR) {
        Ok(entries) => {
            let mut removed = 0usize;
            for entry in entries {
                match entry {
                    Ok(entry) => {
                        let path = entry.path();
                        let result = if path.is_dir() {
                            fs::remove_dir_all(&path)
                        } else {
                            fs::remove_file(&path)
                        };

                        match result {
                            Ok(()) => removed += 1,
                            Err(err) => warn!(
                                path = %path.display(),
                                error = %err,
                                "Failed to remove ModemManager runtime cache entry"
                            ),
                        }
                    }
                    Err(err) => warn!(
                        directory = CACHE_DIR,
                        error = %err,
                        "Failed to read ModemManager runtime cache entry"
                    ),
                }
            }
            info!(
                directory = CACHE_DIR,
                removed, "ModemManager runtime cache cleanup completed"
            );
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            info!(
                directory = CACHE_DIR,
                "ModemManager runtime cache directory does not exist"
            );
        }
        Err(err) => {
            warn!(
                directory = CACHE_DIR,
                error = %err,
                "Failed to open ModemManager runtime cache directory"
            );
        }
    }
}

fn warn_reboot_prep_failure(label: &str, program: &str, severity: &str, output: &Output) {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    warn!(
        step = label,
        command = program,
        severity = severity,
        status = %output.status,
        stderr = %stderr,
        stdout = %stdout,
        "Safe OS reboot step returned non-zero status"
    );
}

// ============ 通知配置 ============

pub async fn restart_service_handler(State(app): State<AppState>) -> impl IntoResponse {
    app.system_event_emitter
        .emit_code(
            system_event_codes::SYSTEM_SERVICE_SIMADMIN_RESTART_REQUESTED,
            system_event_severity::WARNING,
            system_event_status::TRIGGERED,
            "simadmin",
            "用户触发 SimAdmin 服务重启",
        )
        .await;
    tokio::spawn(async move {
        tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;
        let _ = Command::new("systemctl")
            .args(["restart", "simadmin"])
            .output();
    });
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "SimAdmin service will restart",
            json!({}),
        )),
    )
}

/// Restart the system ModemManager service without restarting SimAdmin or the OS.
pub async fn restart_modem_manager_handler(State(app): State<AppState>) -> impl IntoResponse {
    if crate::hardware::cellular::backends::active_native().is_some() {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::<serde_json::Value>::error(
                "native_backend_owns_devices_release_before_starting_modemmanager",
            )),
        );
    }
    let output = tokio::task::spawn_blocking(|| {
        Command::new("systemctl")
            .args(["restart", "ModemManager.service"])
            .output()
    })
    .await;

    let result = match output {
        Ok(Ok(output)) if output.status.success() => Ok(()),
        Ok(Ok(output)) => Err(String::from_utf8_lossy(&output.stderr).trim().to_string()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(error) => Err(error.to_string()),
    };

    match result {
        Ok(()) => {
            app.system_event_emitter
                .emit_code(
                    system_event_codes::BASEBAND_MODEMMANAGER_RESTARTED,
                    system_event_severity::WARNING,
                    system_event_status::SUCCEEDED,
                    "ModemManager.service",
                    "用户手动重启 ModemManager.service",
                )
                .await;
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "ModemManager service restarted",
                    json!({}),
                )),
            )
        }
        Err(error) => {
            app.system_event_emitter
                .emit_code(
                    system_event_codes::BASEBAND_MODEMMANAGER_RESTART_FAILED,
                    system_event_severity::CRITICAL,
                    system_event_status::FAILED,
                    "ModemManager.service",
                    format!("用户手动重启 ModemManager.service 失败: {error}"),
                )
                .await;
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiResponse::<serde_json::Value>::error(format!(
                    "重启 ModemManager.service 失败: {error}"
                ))),
            )
        }
    }
}

use crate::platform::config::ConfigManager;
use crate::services::notify::notification::NotificationSender;

#[derive(Debug, Default, Deserialize)]
pub struct NotificationLogQuery {
    #[serde(default, rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub line_id: String,
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub start_date: String,
    #[serde(default)]
    pub end_date: String,
    #[serde(default = "default_notification_log_limit")]
    pub limit: i64,
    #[serde(default)]
    pub offset: i64,
}

#[derive(Debug, Default, Deserialize)]
pub struct NotificationLogClearRequest {
    #[serde(default, rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub line_id: String,
    #[serde(default)]
    pub start_date: String,
    #[serde(default)]
    pub end_date: String,
}

fn default_notification_log_limit() -> i64 {
    50
}

/// GET /api/notifications/config
pub async fn get_notification_config_handler(
    State(config_manager): State<Arc<ConfigManager>>,
) -> (
    StatusCode,
    Json<ApiResponse<crate::platform::config::NotificationConfig>>,
) {
    let config = config_manager.get_notifications();
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", config)),
    )
}

/// POST /api/notifications/config
pub async fn set_notification_config_handler(
    State(config_manager): State<Arc<ConfigManager>>,
    Json(notification_config): Json<crate::platform::config::NotificationConfig>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    match config_manager.set_notifications(notification_config) {
        Ok(_) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Notification config updated",
                json!({}),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", e))),
        ),
    }
}

/// POST /api/notifications/test/{channel}
pub async fn test_notification_channel_handler(
    Path(channel): Path<String>,
    State(notification_sender): State<Arc<NotificationSender>>,
) -> (
    StatusCode,
    Json<ApiResponse<crate::api::models::WebhookTestResponse>>,
) {
    match notification_sender.test_channel(&channel).await {
        Ok(message) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Notification test successful",
                WebhookTestResponse {
                    success: true,
                    message,
                },
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Notification test failed",
                WebhookTestResponse {
                    success: false,
                    message: e,
                },
            )),
        ),
    }
}

// ============ OTA 更新 ============

/// GET /api/notifications/logs
pub async fn get_notification_logs_handler(
    Query(query): Query<NotificationLogQuery>,
    State(database): State<Arc<Database>>,
) -> (
    StatusCode,
    Json<ApiResponse<crate::platform::db::NotificationLogsResponse>>,
) {
    match database.get_notification_logs(
        &query.event_type,
        &query.status,
        &query.line_id,
        &query.q,
        &query.start_date,
        &query.end_date,
        query.limit,
        query.offset,
    ) {
        Ok(logs) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", logs)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", err))),
        ),
    }
}

/// POST /api/notifications/logs/clear
pub async fn clear_notification_logs_handler(
    State(database): State<Arc<Database>>,
    payload: Option<Json<NotificationLogClearRequest>>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let filters = payload.map(|Json(value)| value).unwrap_or_default();
    match database.clear_notification_logs(
        &filters.event_type,
        &filters.status,
        &filters.line_id,
        &filters.start_date,
        &filters.end_date,
    ) {
        Ok(deleted) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Notification logs cleared",
                json!({ "deleted": deleted }),
            )),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", err))),
        ),
    }
}

/// GET /api/ota/status
pub async fn get_ota_status_handler() -> impl IntoResponse {
    let status = crate::services::system::ota::get_ota_status();
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", status)),
    )
}

/// POST /api/ota/upload
pub async fn upload_ota_handler(body: axum::body::Bytes) -> impl IntoResponse {
    match crate::services::system::ota::handle_ota_upload(&body) {
        Ok(response) => {
            let message = if response.validation.valid {
                "OTA uploaded and validated"
            } else {
                "OTA uploaded but validation failed"
            };
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(message, response)),
            )
        }
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<crate::api::models::OtaUploadResponse>::error(
                format!("Failed: {}", e),
            )),
        ),
    }
}

/// POST /api/ota/latest-release
pub async fn get_latest_ota_release_handler(
    State(app): State<AppState>,
    Json(req): Json<crate::api::models::OtaOnlinePrepareRequest>,
) -> impl IntoResponse {
    let result: Result<crate::api::models::OtaLatestReleaseResponse, String> = async {
        let proxy_prefix = requested_github_proxy_prefix(&app, req.proxy_prefix);
        let client = crate::services::system::ota::build_ota_http_client()?;

        crate::services::system::ota::fetch_latest_github_release(&client, &proxy_prefix, false)
            .await
    }
    .await;

    match result {
        Ok(release) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", release)),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<crate::api::models::OtaLatestReleaseResponse>::error(format!(
                "Failed: {}. GitHub may have rate-limited this request; try again later or enable a proxy.",
                e
            ))),
        ),
    }
}

/// POST /api/ota/online-prepare
pub async fn prepare_online_ota_handler(
    State(app): State<AppState>,
    Json(req): Json<crate::api::models::OtaOnlinePrepareRequest>,
) -> impl IntoResponse {
    let result: Result<crate::api::models::OtaUploadResponse, String> = async {
        let proxy_prefix = requested_github_proxy_prefix(&app, req.proxy_prefix);
        let client = crate::services::system::ota::build_ota_http_client()?;

        let release = crate::services::system::ota::fetch_latest_github_release(
            &client,
            &proxy_prefix,
            false,
        )
        .await?;

        let asset = crate::services::system::ota::supported_release_asset(&release)
            .ok_or_else(|| "No supported OTA asset found in latest release".to_string())?;

        if asset.size > crate::services::system::ota::MAX_OTA_BYTES {
            return Err(format!(
                "OTA asset is too large: {} bytes exceeds {} bytes",
                asset.size,
                crate::services::system::ota::MAX_OTA_BYTES
            ));
        }

        let bytes = crate::services::system::ota::download_ota_asset_bytes(
            &client,
            &proxy_prefix,
            false,
            asset,
        )
        .await?;

        crate::services::system::ota::handle_ota_upload(&bytes)
    }
    .await;

    match result {
        Ok(response) => {
            let message = if response.validation.valid {
                "Online OTA downloaded and validated"
            } else {
                "Online OTA downloaded but validation failed"
            };
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(message, response)),
            )
        }
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<crate::api::models::OtaUploadResponse>::error(
                format!("Failed: {}", e),
            )),
        ),
    }
}

/// POST /api/ota/apply
pub async fn apply_ota_handler(
    Json(req): Json<crate::api::models::OtaApplyRequest>,
) -> impl IntoResponse {
    match crate::services::system::ota::apply_ota_update(req.restart_now) {
        Ok(message) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                &message,
                json!({ "applied": true }),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

/// POST /api/ota/cancel
pub async fn cancel_ota_handler() -> impl IntoResponse {
    match crate::services::system::ota::cancel_pending_update() {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Update cancelled",
                json!({}),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(format!(
                "Failed: {}",
                e
            ))),
        ),
    }
}

fn default_log_limit() -> i64 {
    100
}

#[derive(Debug, Deserialize)]
pub struct AutomationLogQuery {
    #[serde(default, rename = "type")]
    pub task_type: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub line_id: String,
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub start_date: String,
    #[serde(default)]
    pub end_date: String,
    #[serde(default = "default_log_limit")]
    pub limit: i64,
    #[serde(default)]
    pub offset: i64,
}

#[derive(Debug, Deserialize, Default)]
pub struct AutomationLogClearRequest {
    #[serde(default, rename = "type")]
    pub task_type: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub line_id: String,
    #[serde(default)]
    pub start_date: String,
    #[serde(default)]
    pub end_date: String,
}

pub async fn get_automation_scripts_handler() -> Json<ApiResponse<Vec<String>>> {
    Json(ApiResponse::success_with_message("ok", crate::services::automation::tasks::script::jobs()))
}

/// GET /api/automation/config
pub async fn get_automation_config_handler(
    State(config_manager): State<Arc<ConfigManager>>,
) -> (
    StatusCode,
    Json<ApiResponse<crate::platform::config::AutomationConfig>>,
) {
    let config = config_manager.get_automation_config();
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", config)),
    )
}

/// POST /api/automation/config
pub async fn set_automation_config_handler(
    State(config_manager): State<Arc<ConfigManager>>,
    Json(config): Json<crate::platform::config::AutomationConfig>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    match config_manager.set_automation_config(config) {
        Ok(_) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Automation config updated",
                json!({}),
            )),
        ),
        Err(e) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", e))),
        ),
    }
}

/// GET /api/automation/logs
pub async fn get_automation_logs_handler(
    Query(query): Query<AutomationLogQuery>,
    State(database): State<Arc<Database>>,
) -> (
    StatusCode,
    Json<ApiResponse<crate::platform::db::AutomationLogsResponse>>,
) {
    match database.get_automation_logs(
        &query.task_type,
        &query.status,
        &query.line_id,
        &query.q,
        &query.start_date,
        &query.end_date,
        query.limit,
        query.offset,
    ) {
        Ok(logs) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", logs)),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", err))),
        ),
    }
}

/// POST /api/automation/logs/clear
pub async fn clear_automation_logs_handler(
    State(database): State<Arc<Database>>,
    payload: Option<Json<AutomationLogClearRequest>>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let filters = payload.map(|Json(value)| value).unwrap_or_default();
    match database.clear_automation_logs(
        &filters.task_type,
        &filters.status,
        &filters.line_id,
        &filters.start_date,
        &filters.end_date,
    ) {
        Ok(deleted) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Automation logs cleared",
                json!({ "deleted": deleted }),
            )),
        ),
        Err(err) => (
            StatusCode::OK,
            Json(ApiResponse::error(format!("Failed: {}", err))),
        ),
    }
}

/// POST /api/automation/test/{task_id}
pub async fn test_automation_task_handler(
    Path(task_id): Path<String>,
    State(app_state): State<AppState>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let config = app_state.config_manager.get_automation_config();
    let task = config.tasks.iter().find(|t| t.id == task_id).cloned();

    let Some(task) = task else {
        return (StatusCode::OK, Json(ApiResponse::error("自动化任务不存在")));
    };

    let start_result = crate::services::automation::spawn_automation_task(
        app_state,
        Arc::new(crate::services::automation::tasks::TaskRegistry::new()),
        task,
    );
    if start_result == crate::services::automation::AutomationStartResult::Invalid {
        return (StatusCode::BAD_REQUEST, Json(ApiResponse::error("自动化目标或动作不可用")));
    }
    if start_result == crate::services::automation::AutomationStartResult::AlreadyRunning {
        return (
            StatusCode::OK,
            Json(ApiResponse::error("该任务或目标线路已有自动化任务正在执行")),
        );
    }

    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "任务已在后台下发立即执行",
            json!({}),
        )),
    )
}

// =====================================================================
// P1.4 — per-SIM IMS override and effective profile API
// =====================================================================

use crate::connectivity::modems::ims::effective_profile::{
    EffectiveServices, EffectiveVowifiProfile,
};
use crate::connectivity::modems::ims::profile_override::{
    OverrideSource, SimBindingKey, SimOverride,
};
use crate::connectivity::modems::ims::vowifi::carrier_catalog::CatalogAccessKind;
use crate::connectivity::modems::ims::vowifi::profiles::CarrierProfile;

/// Resolve the current SIM binding for a line. The binding is re-read here and
/// again before a write so a card swap during editing cannot target another SIM.
async fn resolve_ims_binding(
    app: &AppState,
    line_id: &str,
) -> Result<
    (
        SimBindingKey,
        crate::hardware::cellular::control::ModemBinding,
    ),
    String,
> {
    let _ = app.line_registry.refresh().await;
    let line = app
        .line_registry
        .get(line_id)
        .await
        .ok_or_else(|| "line_not_found".to_string())?;
    let binding = line.binding();
    let iccid = if binding.sim_iccid.trim().is_empty() {
        None
    } else {
        Some(binding.sim_iccid.as_str())
    };
    let eid = if binding.sim_type == "esim" {
        let identity_key = esim_detection_identity_key(app, line_id, &binding);
        app.esim_supervisor
            .get_euicc_info_for_line(line_id, identity_key.as_deref(), false)
            .await
            .ok()
            .map(|info| info.eid)
    } else {
        None
    };
    let key = SimBindingKey::resolve(iccid, eid.as_deref()).map_err(|error| error.to_string())?;
    Ok((key, binding))
}

fn effective_vowifi_dto(profile: &EffectiveVowifiProfile) -> EffectiveVowifiDto {
    EffectiveVowifiDto {
        profile_id: profile.profile_id.clone(),
        epdg_host: FieldDto {
            value: profile.epdg_host.value.clone(),
            source: source_str(profile.epdg_host.source),
        },
        epdg_port: profile.epdg_port,
        epdg_port_source: source_str(profile.epdg_port_source),
        apn: profile.apn.as_ref().map(|apn| FieldDto {
            value: apn.value.clone(),
            source: source_str(apn.source),
        }),
        ip_stack: FieldDto {
            value: profile.ip_stack.value.clone(),
            source: source_str(profile.ip_stack.source),
        },
        dns_servers: profile
            .dns_servers
            .iter()
            .map(|server| FieldDto {
                value: server.value.clone(),
                source: source_str(server.source),
            })
            .collect(),
    }
}

fn source_str(source: OverrideSource) -> String {
    match source {
        OverrideSource::Catalog => "catalog".to_string(),
        OverrideSource::Isim => "isim".to_string(),
        OverrideSource::SimOverride => "sim_override".to_string(),
        OverrideSource::Modem => "modem".to_string(),
        OverrideSource::Network => "network".to_string(),
    }
}

/// Map the effective device identity origin to the `custom|modem|unavailable`
/// vocabulary used by the P2 plan and logs. The raw IMEI is never returned.
fn device_identity_source_str(source: OverrideSource) -> String {
    match source {
        OverrideSource::SimOverride => "custom".to_string(),
        OverrideSource::Modem => "modem".to_string(),
        OverrideSource::Catalog | OverrideSource::Network | OverrideSource::Isim => "unavailable".to_string(),
    }
}

fn source_opt_str(source: Option<OverrideSource>) -> Option<String> {
    source.map(source_str)
}

fn binding_dto(key: &SimBindingKey) -> BindingKeyDto {
    let iccid = key.iccid();
    BindingKeyDto {
        kind: match key {
            SimBindingKey::Plain { .. } => "plain".to_string(),
            SimBindingKey::Euicc { .. } => "euicc".to_string(),
        },
        iccid_last4: (!iccid.is_empty()).then(|| {
            let len = iccid.chars().count();
            if len <= 4 {
                iccid.to_string()
            } else {
                iccid.chars().skip(len - 4).collect()
            }
        }),
    }
}

fn identifier_last4(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let len = value.chars().count();
    Some(if len <= 4 {
        value.to_string()
    } else {
        value.chars().skip(len - 4).collect()
    })
}

/// Resolve the carrier catalog baseline for a line, honoring a pinned
/// `profile_id` from the override before falling back to IMSI/PLMN matching.
fn resolve_ims_catalog(
    app: &AppState,
    imsi: Option<&str>,
    pinned: Option<&str>,
    access: CatalogAccessKind,
) -> Option<&'static CarrierProfile> {
    crate::connectivity::modems::ims::vowifi::profile_store::ProfileStore::new(
        Arc::clone(&app.carrier_catalog),
        Arc::clone(&app.database),
    )
    .resolve_for_imsi_access(pinned, imsi.unwrap_or_default(), None, access)
    .ok()
    .flatten()
    .map(|resolved| resolved.profile)
}

async fn query_sim_voicemail_number(modem_id: &str) -> Option<String> {
    if modem_id.trim().is_empty() {
        return None;
    }
    let output = tokio::time::timeout(
        Duration::from_secs(4),
        crate::hardware::cellular::control::at_command(modem_id, "AT+CSVM?"),
    )
    .await
    .ok()?
    .ok()?;
    parse_csvm_voicemail_number(&output)
}

fn parse_csvm_voicemail_number(output: &str) -> Option<String> {
    let payload = output.split("+CSVM:").nth(1)?;
    let start = payload.find('"')? + 1;
    let end = payload[start..].find('"')? + start;
    let number = payload[start..end].trim();
    (!number.is_empty()
        && number.len() <= 32
        && number
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'+' | b'*' | b'#')))
    .then(|| number.to_string())
}

fn build_effective_response(
    app: &AppState,
    key: &SimBindingKey,
    binding: &crate::hardware::cellular::control::ModemBinding,
    imsi: Option<&str>,
    sim_voicemail_number: Option<&str>,
) -> Result<EffectiveImsProfileResponse, String> {
    let override_ = app
        .sim_overrides
        .load(key)
        .map_err(|error| error.to_string())?;
    let cellular_ims_pinned = override_
        .as_ref()
        .and_then(|o| o.ims_cellular.profile_id.as_deref());
    let vowifi_pinned = override_
        .as_ref()
        .and_then(|o| o.ims_vowifi.profile_id.as_deref());
    let cellular_ims_catalog =
        resolve_ims_catalog(app, imsi, cellular_ims_pinned, CatalogAccessKind::LteEpc)
            .ok_or_else(|| code::CARRIER_PROFILE_NOT_RESOLVED.to_string())?;
    let vowifi_catalog = resolve_ims_catalog(app, imsi, vowifi_pinned, CatalogAccessKind::WifiEpdg)
        .ok_or_else(|| "vowifi_carrier_profile_not_resolved".to_string())?;

    let vowifi =
        crate::connectivity::modems::ims::effective_profile::resolve_effective_vowifi_profile(
            vowifi_catalog,
            override_.as_ref(),
        );
    let cellular_ims =
        crate::connectivity::modems::ims::effective_profile::resolve_effective_ims_profile(
            cellular_ims_catalog,
            override_.as_ref(),
        );
    let vowifi_ims =
        crate::connectivity::modems::ims::effective_profile::resolve_effective_vowifi_ims_profile(
            vowifi_catalog,
            override_.as_ref(),
        );
    let identity =
        crate::connectivity::modems::ims::effective_profile::resolve_effective_device_identity(
            override_.as_ref(),
            (!binding.equipment_identifier.trim().is_empty())
                .then_some(binding.equipment_identifier.as_str()),
        );
    let common =
        crate::connectivity::modems::ims::effective_profile::resolve_effective_common_with_sources(
            override_.as_ref(),
            sim_voicemail_number,
            vowifi_catalog
                .voice
                .voicemail_number
                .or(cellular_ims_catalog.voice.voicemail_number),
        );
    let services = EffectiveServices::from_override(override_.as_ref());
    let emergency =
        crate::connectivity::modems::ims::effective_profile::resolve_effective_emergency(
            override_.as_ref(),
        );
    let source_map = crate::connectivity::modems::ims::effective_profile::source_map_of(
        &vowifi,
        &cellular_ims,
        &vowifi_ims,
        &identity,
        &common,
        &services,
        &emergency,
    );

    Ok(EffectiveImsProfileResponse {
        binding: binding_dto(key),
        vowifi: effective_vowifi_dto(&vowifi),
        cellular_ims: effective_ims_dto(&cellular_ims),
        vowifi_ims: effective_ims_dto(&vowifi_ims),
        identity: EffectiveDeviceIdentityDto {
            available: identity.imei.is_some(),
            imei_last4: identity.imei.as_deref().and_then(identifier_last4),
            source: device_identity_source_str(identity.source),
        },
        common: EffectiveCommonDto {
            voicemail_number: common.voicemail_number.clone(),
            voicemail_number_source: source_opt_str(common.voicemail_number_source),
        },
        services: EffectiveServicesDto {
            call_waiting: services.call_waiting,
            call_waiting_source: source_opt_str(services.call_waiting_source),
            caller_id_restriction: services.caller_id_restriction,
            caller_id_restriction_source: source_opt_str(services.caller_id_restriction_source),
        },
        emergency: EffectiveEmergencyDto {
            address_saved_locally: emergency.address_saved_locally,
            address_source: source_opt_str(emergency.address_source),
        },
        source_map: source_map
            .into_iter()
            .map(|(field, source)| SourceEntryDto {
                field,
                source: source_str(source),
            })
            .collect(),
    })
}

fn effective_ims_dto(
    profile: &crate::connectivity::modems::ims::effective_profile::EffectiveImsProfile,
) -> EffectiveImsDto {
    EffectiveImsDto {
        profile_id: profile.profile_id.clone(),
        domain: FieldDto {
            value: profile.domain.value.clone(),
            source: source_str(profile.domain.source),
        },
        realm: FieldDto {
            value: profile.realm.value.clone(),
            source: source_str(profile.realm.source),
        },
        pcscf: profile.pcscf.as_ref().map(|pcscf| FieldDto {
            value: pcscf.value.clone(),
            source: source_str(pcscf.source),
        }),
        registrar: profile.registrar.as_ref().map(|registrar| FieldDto {
            value: registrar.value.clone(),
            source: source_str(registrar.source),
        }),
        ims_apn: profile.ims_apn.as_ref().map(|apn| FieldDto {
            value: apn.value.clone(),
            source: source_str(apn.source),
        }),
        bearer: Some(ImsBearerRequirementDto {
            authentication: ImsBearerAuthenticationDto {
                method: profile.bearer.authentication.method,
                username_present: profile.bearer.authentication.username.is_some(),
                password_present: profile.bearer.authentication.password.is_some(),
            },
            pcscf_via_pco: profile.bearer.pcscf_via_pco,
            pcscf_via_dhcp: profile.bearer.pcscf_via_dhcp,
            source: source_str(profile.bearer_source),
            validation_error: profile.validate_bearer().err().map(str::to_string),
        }),
        pinned_profile_id: profile.pinned_profile_id.as_ref().map(|pinned| FieldDto {
            value: pinned.value.clone(),
            source: source_str(pinned.source),
        }),
    }
}

/// Normalize a user-submitted override before persistence. Whitespace-only
/// values are treated as unset so the API never writes empty strings.
fn normalize_ims_override_payload(mut payload: SimOverride) -> SimOverride {
    if let Some(imei) = payload.ims_common.custom_imei.as_deref() {
        let trimmed = imei.trim();
        if trimmed.is_empty() {
            payload.ims_common.custom_imei = None;
        } else if trimmed != imei {
            payload.ims_common.custom_imei = Some(trimmed.to_string());
        }
    }
    if let Some(number) = payload.ims_common.voicemail_number.as_deref() {
        let trimmed = number.trim();
        if trimmed.is_empty() {
            payload.ims_common.voicemail_number = None;
        } else if trimmed != number {
            payload.ims_common.voicemail_number = Some(trimmed.to_string());
        }
    }
    if let Some(address) = payload.emergency.e911_address.as_deref() {
        let trimmed = address.trim();
        if trimmed.is_empty() {
            payload.emergency.e911_address = None;
        } else if trimmed != address {
            payload.emergency.e911_address = Some(trimmed.to_string());
        }
    }
    if !payload.ims_vowifi.spoof_imsi {
        payload.ims_vowifi.custom_imsi = None;
    } else if let Some(imsi) = payload.ims_vowifi.custom_imsi.as_deref() {
        let trimmed = imsi.trim();
        if trimmed.is_empty() {
            payload.ims_vowifi.custom_imsi = None;
            payload.ims_vowifi.spoof_imsi = false;
        } else if trimmed != imsi {
            payload.ims_vowifi.custom_imsi = Some(trimmed.to_string());
        }
    }
    payload
}

async fn ims_override_for_line(
    app: &AppState,
    line_id: &str,
) -> Result<(SimBindingKey, SimOverride), String> {
    let (key, _binding) = resolve_ims_binding(app, line_id).await?;
    let override_ = app
        .sim_overrides
        .load(&key)
        .map_err(|error| error.to_string())?;
    Ok((key, override_.unwrap_or_default()))
}

fn override_response(key: &SimBindingKey, override_: &SimOverride) -> ImsOverrideResponse {
    ImsOverrideResponse {
        binding: binding_dto(key),
        override_: override_.sanitized(),
    }
}

/// GET /api/ims/lines/{line_id}/profile
pub async fn get_effective_ims_profile_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<EffectiveImsProfileResponse>>) {
    let (key, binding) = match resolve_ims_binding(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<EffectiveImsProfileResponse>::error(reason)),
            );
        }
    };
    let imsi = crate::hardware::cellular::control::sim_identity_for_modem(
        app.dbus_conn.as_ref(),
        &binding.modem_path,
    )
    .await
    .map(|identity| identity.imsi);
    let sim_voicemail_number = query_sim_voicemail_number(&binding.modem_id).await;
    match build_effective_response(
        &app,
        &key,
        &binding,
        imsi.as_deref(),
        sim_voicemail_number.as_deref(),
    ) {
        Ok(response) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", response)),
        ),
        Err(reason) => (
            StatusCode::OK,
            Json(ApiResponse::<EffectiveImsProfileResponse>::error(reason)),
        ),
    }
}

/// GET /api/ims/lines/{line_id}/supplementary
pub async fn get_ims_supplementary_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (
    StatusCode,
    Json<ApiResponse<crate::services::supplementary::SupplementarySnapshot>>,
) {
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::<
                crate::services::supplementary::SupplementarySnapshot,
            >::error("line_not_found")),
        );
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            line.supplementary.snapshot().await,
        )),
    )
}

fn local_voice_media_offer(
    profile: &'static CarrierProfile,
    local_ip: std::net::IpAddr,
) -> crate::services::trunk::bridge::MediaOffer {
    let params = crate::connectivity::modems::ims::vowifi::voice::voice_params(profile);
    let audio = crate::connectivity::core::voice::build_mo_audio_offer_with_params(
        &params,
        &local_ip.to_string(),
        crate::connectivity::core::voice::SdpAddrType::Ip4,
        LOCAL_VOICE_API_MEDIA_PORT,
    );
    crate::services::trunk::bridge::MediaOffer {
        audio,
        audio_endpoint: std::net::SocketAddr::new(local_ip, LOCAL_VOICE_API_MEDIA_PORT),
        video: None,
        dtmf: crate::services::trunk::bridge::DtmfCapabilities {
            rtp_event: None,
            sip_info: true,
            preferred: crate::services::trunk::bridge::DtmfSource::SipInfo,
        },
    }
}

/// POST /api/ims/lines/{line_id}/voicemail/call
///
/// Queue a voicemail call using this line's current voice-access policy. The
/// endpoint deliberately does not call a VoWiFi/VoLTE live adapter directly:
/// `VoiceAccessRouter` picks the registered IMS leg and records the route, so
/// every later SIP event, DTMF command, cancellation, and failover keeps the
/// normal per-line lifecycle.
///
/// There is no browser media endpoint in this API. Its RTP target is the local
/// reserved sink used by the existing direct-call API; a trunk/audio backend
/// may attach there later without changing this signaling contract.
pub async fn place_voicemail_call_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let (binding_key, binding) = match resolve_ims_binding(&app, &line_id).await {
        Ok(context) => context,
        Err(reason) => return (StatusCode::NOT_FOUND, Json(ApiResponse::error(reason))),
    };
    if !binding.present {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::error("line_not_present")),
        );
    }
    let line_profile = app.config_manager.get_line_profile(&line_id);
    if !line_profile.enabled {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::error("line_disabled")),
        );
    }
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let override_ = match app.sim_overrides.load(&binding_key) {
        Ok(value) => value.unwrap_or_default(),
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiResponse::error(error.to_string())),
            )
        }
    };

    let imsi = crate::hardware::cellular::control::sim_identity_for_modem(
        app.dbus_conn.as_ref(),
        &binding.modem_path,
    )
    .await
    .map(|identity| identity.imsi);
    let cellular_ims_catalog = resolve_ims_catalog(
        &app,
        imsi.as_deref(),
        override_.ims_cellular.profile_id.as_deref(),
        CatalogAccessKind::LteEpc,
    );
    let vowifi_catalog = resolve_ims_catalog(
        &app,
        imsi.as_deref(),
        override_.ims_vowifi.profile_id.as_deref(),
        CatalogAccessKind::WifiEpdg,
    );
    let sim_voicemail_number = query_sim_voicemail_number(&binding.modem_id).await;
    let common =
        crate::connectivity::modems::ims::effective_profile::resolve_effective_common_with_sources(
            Some(&override_),
            sim_voicemail_number.as_deref(),
            vowifi_catalog
                .and_then(|profile| profile.voice.voicemail_number)
                .or_else(|| {
                    cellular_ims_catalog.and_then(|profile| profile.voice.voicemail_number)
                }),
        );
    let Some(voicemail_number) = common.voicemail_number else {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::error("voicemail_number_unavailable")),
        );
    };
    let voicemail_number =
        match crate::connectivity::core::voice::normalize_ims_dial_user(&voicemail_number) {
            Ok(value) => value,
            Err(_) => {
                return (
                    StatusCode::CONFLICT,
                    Json(ApiResponse::error("voicemail_number_invalid")),
                )
            }
        };

    let local_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
    let call_id = format!("{}@simadmin", crate::services::trunk::sip::token(16));
    let mut plan = crate::services::trunk::access_router::VoiceCallPlan::new(
        call_id,
        "simadmin",
        voicemail_number,
        local_ip,
    );
    if let Some(profile) = vowifi_catalog {
        plan = plan.with_offer(
            AccessPathKind::Vowifi,
            local_voice_media_offer(profile, local_ip),
        );
    }
    if let Some(profile) = cellular_ims_catalog {
        plan = plan.with_offer(
            AccessPathKind::CellularIms,
            local_voice_media_offer(profile, local_ip),
        );
    }

    match line.voice_access.start_call(plan).await {
        Ok(queued) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message(
                "Voicemail call queued",
                json!({
                    "line_id": line_id,
                    "call_id": queued.call_id,
                    "access": queued.access.as_str(),
                    "voicemail_number_source": common
                        .voicemail_number_source
                        .map(source_str),
                    "call_state": "dialing",
                    "invite_state": "queued",
                    "media_followup": "operator_link",
                }),
            )),
        ),
        Err(error) => (StatusCode::CONFLICT, Json(ApiResponse::error(error.code()))),
    }
}

fn parse_ut_document_kind(value: &str) -> Option<crate::connectivity::core::ut::UtDocumentKind> {
    use crate::connectivity::core::ut::UtDocumentKind;
    match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "communication-waiting" | "call-waiting" => Some(UtDocumentKind::CommunicationWaiting),
        "communication-diversion" | "call-forwarding" => {
            Some(UtDocumentKind::CommunicationDiversion)
        }
        "originating-identity-presentation" | "oip" | "clip" => {
            Some(UtDocumentKind::OriginatingIdentityPresentation)
        }
        "originating-identity-presentation-restriction"
        | "originating-identity-restriction"
        | "oir"
        | "clir" => Some(UtDocumentKind::OriginatingIdentityRestriction),
        _ => None,
    }
}

async fn xcap_client_for_line(
    line: &crate::services::line_registry::LineRuntime,
) -> Result<
    (
        crate::services::supplementary::ut::HttpXcapTransport,
        crate::connectivity::core::ut::XcapPolicy,
        crate::connectivity::core::registration::ImsRegistrationAccess,
    ),
    &'static str,
> {
    use crate::platform::config::AccessPathKind;
    use crate::services::supplementary::ut::{
        xcap_policy_from_carrier, HttpXcapTransport, XcapAccessContext,
    };

    let preferred = line.voice_access.preferred_ready_ims_access();
    let mut order = Vec::with_capacity(2);
    if let Some(access) = preferred {
        order.push(access);
    }
    for access in [AccessPathKind::Vowifi, AccessPathKind::CellularIms] {
        if !order.contains(&access) {
            order.push(access);
        }
    }

    let mut selected: Option<XcapAccessContext> = None;
    for access in order {
        let context = match access {
            AccessPathKind::Vowifi => live_xcap_access_for_line(&line.binding().line_id).await,
            AccessPathKind::CellularIms => line.cellular_ims_live.live_xcap_access().await,
            AccessPathKind::Cs => None,
        };
        if context.is_some() {
            selected = context;
            break;
        }
    }
    let context = selected.ok_or("ut_ims_registration_required")?;
    let policy = xcap_policy_from_carrier(context.profile)
        .map_err(|error| error.code())?
        .ok_or("ut_xcap_not_configured")?;
    let transport = HttpXcapTransport::new(Some(context.local_address), &policy)
        .map_err(|error| error.code())?
        .with_digest_provider(context.digest);
    Ok((transport, policy, context.access))
}

/// GET /api/ims/lines/{line_id}/ut/{document}
pub async fn get_ims_ut_document_handler(
    State(app): State<AppState>,
    Path((line_id, document)): Path<(String, String)>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let Some(kind) = parse_ut_document_kind(&document) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiResponse::error("ut_document_kind_invalid")),
        );
    };
    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let (transport, policy, access) = match xcap_client_for_line(&line).await {
        Ok(client) => client,
        Err(reason) => return (StatusCode::CONFLICT, Json(ApiResponse::error(reason))),
    };
    line.supplementary.begin_ut_request(access, kind).await;
    match crate::services::supplementary::ut::read_document(&transport, &policy, kind).await {
        Ok(document) => {
            line.supplementary.mark_ut_document(access, &document).await;
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Success",
                    json!({
                        "access": match access {
                            crate::connectivity::core::registration::ImsRegistrationAccess::CellularIms => "cellular_ims",
                            crate::connectivity::core::registration::ImsRegistrationAccess::Vowifi => "vowifi",
                        },
                        "document": document,
                    }),
                )),
            )
        }
        Err(error) => {
            line.supplementary
                .fail_ut_request(access, kind, error.code())
                .await;
            (
                StatusCode::BAD_GATEWAY,
                Json(ApiResponse::error(error.code())),
            )
        }
    }
}

/// PUT /api/ims/lines/{line_id}/ut/{document}
pub async fn put_ims_ut_document_handler(
    State(app): State<AppState>,
    Path((line_id, document)): Path<(String, String)>,
    Json(payload): Json<UpdateImsUtRequest>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    use crate::connectivity::core::ut::{UtDocument, UtDocumentKind, UtMutation};

    let Some(kind) = parse_ut_document_kind(&document) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiResponse::error("ut_document_kind_invalid")),
        );
    };
    let supplied = usize::from(payload.call_waiting.is_some())
        + usize::from(payload.forwarding_rule.is_some())
        + usize::from(payload.identity_presentation.is_some());
    let matches_kind = match kind {
        UtDocumentKind::CommunicationWaiting => payload.call_waiting.is_some(),
        UtDocumentKind::CommunicationDiversion => payload.forwarding_rule.is_some(),
        UtDocumentKind::OriginatingIdentityPresentation
        | UtDocumentKind::OriginatingIdentityRestriction => payload.identity_presentation.is_some(),
    };
    if supplied != 1 || !matches_kind {
        return (
            StatusCode::BAD_REQUEST,
            Json(ApiResponse::error("ut_update_field_mismatch")),
        );
    }
    if let Some(rule) = payload.forwarding_rule.as_ref() {
        let mut validation = UtDocument::empty(UtDocumentKind::CommunicationDiversion);
        if let Err(error) = validation.set_forwarding_rule(rule.clone()) {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiResponse::error(error.code())),
            );
        }
    }
    if let Some(presentation) = payload.identity_presentation {
        let mut validation = UtDocument::empty(kind);
        if let Err(error) = validation.set_identity_presentation(presentation) {
            return (
                StatusCode::BAD_REQUEST,
                Json(ApiResponse::error(error.code())),
            );
        }
    }

    let _ = app.line_registry.refresh().await;
    let Some(line) = app.line_registry.get(&line_id).await else {
        return (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::error("line_not_found")),
        );
    };
    let (transport, policy, access) = match xcap_client_for_line(&line).await {
        Ok(client) => client,
        Err(reason) => return (StatusCode::CONFLICT, Json(ApiResponse::error(reason))),
    };
    line.supplementary.begin_ut_request(access, kind).await;
    let mutation = match kind {
        UtDocumentKind::CommunicationWaiting => {
            UtMutation::CallWaiting(payload.call_waiting.expect("validated field"))
        }
        UtDocumentKind::CommunicationDiversion => {
            UtMutation::ForwardingRule(payload.forwarding_rule.expect("validated field"))
        }
        UtDocumentKind::OriginatingIdentityPresentation
        | UtDocumentKind::OriginatingIdentityRestriction => UtMutation::IdentityPresentation(
            payload.identity_presentation.expect("validated field"),
        ),
    };
    let result =
        crate::services::supplementary::ut::update_document(&transport, &policy, kind, mutation)
            .await;
    match result {
        Ok(outcome) => {
            line.supplementary
                .mark_ut_document(access, &outcome.document)
                .await;
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Updated and read back",
                    json!({
                        "access": match access {
                            crate::connectivity::core::registration::ImsRegistrationAccess::CellularIms => "cellular_ims",
                            crate::connectivity::core::registration::ImsRegistrationAccess::Vowifi => "vowifi",
                        },
                        "changed": outcome.changed,
                        "document": outcome.document,
                    }),
                )),
            )
        }
        Err(error) => {
            line.supplementary
                .fail_ut_request(access, kind, error.code())
                .await;
            (
                StatusCode::BAD_GATEWAY,
                Json(ApiResponse::error(error.code())),
            )
        }
    }
}

/// GET /api/ims/lines/{line_id}/override
pub async fn get_ims_override_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<ImsOverrideResponse>>) {
    let (key, override_) = match ims_override_for_line(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<ImsOverrideResponse>::error(reason)),
            );
        }
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            override_response(&key, &override_),
        )),
    )
}

fn parse_ims_override_update(
    body: serde_json::Value,
    existing: &SimOverride,
) -> Result<SimOverride, String> {
    let mut payload: SimOverride = serde_json::from_value(body.clone())
        .map_err(|_| "ims_override_json_invalid".to_string())?;
    for (name, alias, next, previous) in [
        ("ims_cellular", "ims_volte", &mut payload.ims_cellular, &existing.ims_cellular),
        ("ims_vowifi", "ims_vowifi", &mut payload.ims_vowifi, &existing.ims_vowifi),
    ] {
        let explicit = body.get(name).or_else(|| body.get(alias))
            .and_then(|access| access.get("bearer")).is_some();
        if !explicit && previous.bearer.is_some() {
            if next.apn != previous.apn || next.profile_id != previous.profile_id {
                return Err("ims_bearer_update_intent_required".into());
            }
            next.bearer = previous.bearer.clone();
        }
    }
    Ok(normalize_ims_override_payload(payload))
}

/// PATCH /api/ims/lines/{line_id}/override
pub async fn patch_ims_override_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<ApiResponse<ImsOverrideResponse>>) {
    let (initial_key, existing) = match ims_override_for_line(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<ImsOverrideResponse>::error(reason)),
            );
        }
    };
    let payload = match parse_ims_override_update(body, &existing) {
        Ok(payload) => payload,
        Err(error) => return (StatusCode::UNPROCESSABLE_ENTITY, Json(ApiResponse::error(error))),
    };
    let problems = crate::connectivity::modems::ims::effective_profile::validate_override(&payload);
    if !problems.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ApiResponse::<ImsOverrideResponse>::error(
                problems.join(","),
            )),
        );
    }
    // Re-confirm the binding key right before writing so a card swap during
    // editing cannot target another SIM.
    let (key, _binding) = match resolve_ims_binding(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<ImsOverrideResponse>::error(reason)),
            );
        }
    };
    if key != initial_key {
        return (
            StatusCode::CONFLICT,
            Json(ApiResponse::<ImsOverrideResponse>::error(
                "sim_binding_changed_during_update",
            )),
        );
    }
    if let Err(error) = app.sim_overrides.save(&key, &payload) {
        return (
            StatusCode::OK,
            Json(ApiResponse::<ImsOverrideResponse>::error(error.to_string())),
        );
    }
    let saved = app
        .sim_overrides
        .load(&key)
        .ok()
        .flatten()
        .unwrap_or_default();
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            override_response(&key, &saved),
        )),
    )
}

/// DELETE /api/ims/lines/{line_id}/override
pub async fn delete_ims_override_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<ImsOverrideResponse>>) {
    let (key, _binding) = match resolve_ims_binding(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<ImsOverrideResponse>::error(reason)),
            );
        }
    };
    if let Err(error) = app.sim_overrides.delete(&key) {
        return (
            StatusCode::OK,
            Json(ApiResponse::<ImsOverrideResponse>::error(error.to_string())),
        );
    }
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            override_response(&key, &SimOverride::default()),
        )),
    )
}

/// POST /api/ims/lines/{line_id}/override/validate
pub async fn validate_ims_override_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<ApiResponse<ImsOverrideValidationResponse>>) {
    let (_, existing) = match ims_override_for_line(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(error) => return (StatusCode::NOT_FOUND, Json(ApiResponse::error(error))),
    };
    let problems = match parse_ims_override_update(body, &existing) {
        Ok(payload) => crate::connectivity::modems::ims::effective_profile::validate_override(&payload),
        Err(error) => vec![error],
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            ImsOverrideValidationResponse {
                valid: problems.is_empty(),
                problems,
            },
        )),
    )
}

/// Resolve the current line's binding and the carrier profile (from the pinned
/// profile or the IMSI-based catalog), returning them together with the loaded
/// override. Shared by all E911 handlers so the SIM re-confirmation rule is
/// enforced in one place.
async fn resolve_e911_context(
    app: &AppState,
    line_id: &str,
) -> Result<
    (
        SimBindingKey,
        crate::hardware::cellular::control::ModemBinding,
        &'static CarrierProfile,
        SimOverride,
    ),
    String,
> {
    let (key, binding) = resolve_ims_binding(app, line_id).await?;
    let override_ = app
        .sim_overrides
        .load(&key)
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let pinned = override_
        .ims_cellular
        .profile_id
        .as_deref()
        .or_else(|| override_.ims_vowifi.profile_id.as_deref());
    let access = if override_.ims_cellular.profile_id.is_some() {
        CatalogAccessKind::LteEpc
    } else {
        CatalogAccessKind::WifiEpdg
    };
    let imsi = crate::hardware::cellular::control::sim_identity_for_modem(
        app.dbus_conn.as_ref(),
        &binding.modem_path,
    )
    .await
    .map(|identity| identity.imsi);
    let catalog = resolve_ims_catalog(app, imsi.as_deref(), pinned, access)
        .ok_or_else(|| "carrier_profile_not_resolved".to_string())?;
    Ok((key, binding, catalog, override_))
}

#[derive(Clone)]
struct LineE911AkaProvider {
    qmi_device: String,
    uim_slot: u8,
    proxy_socket: String,
}

impl crate::services::e911::SimAkaProvider for LineE911AkaProvider {
    fn authenticate<'a>(
        &'a self,
        rand: &'a [u8],
        autn: &'a [u8],
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<crate::connectivity::modems::ims::vowifi::qmi_uim::UsimAkaApduResult, String>,
    > {
        let qmi_device = self.qmi_device.clone();
        let uim_slot = self.uim_slot;
        let proxy_socket = self.proxy_socket.clone();
        let rand = rand.to_vec();
        let autn = autn.to_vec();
        Box::pin(async move {
            if qmi_device.is_empty() {
                return Err("e911_sim_auth_device_unavailable".to_string());
            }
            tokio::task::spawn_blocking(move || {
                crate::connectivity::modems::ims::vowifi::qmi_uim::execute_usim_authenticate_via_proxy_reason_with_retry(
                    &proxy_socket,
                    &qmi_device,
                    uim_slot,
                    crate::connectivity::modems::ims::vowifi::qmi_uim::USIM_AID_PREFIX,
                    &rand,
                    &autn,
                    3,
                    Duration::from_secs(5),
                    Duration::from_millis(250),
                )
                .map_err(str::to_string)
            })
            .await
            .map_err(|_| "e911_sim_auth_runtime_failed".to_string())?
        })
    }
}

fn e911_request_context(
    binding: &crate::hardware::cellular::control::ModemBinding,
    catalog: &CarrierProfile,
    override_: &SimOverride,
    imsi: String,
) -> crate::services::e911::EntitlementRequestContext {
    let device_identity =
        crate::connectivity::modems::ims::effective_profile::resolve_effective_device_identity(
            Some(override_),
            Some(&binding.equipment_identifier),
        );
    crate::services::e911::EntitlementRequestContext {
        imsi,
        mcc: catalog.meta.mcc.to_string(),
        mnc: catalog.meta.mnc.to_string(),
        // Sending an IMEI is carrier evidence, not a global default. Reuse the
        // sealed profile's existing device-identity policy as the privacy gate.
        terminal_id: catalog
            .identity
            .device_identity_enabled
            .then_some(device_identity.imei)
            .flatten(),
        terminal_vendor: binding.manufacturer.clone(),
        terminal_model: binding.model.clone(),
        terminal_sw_version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// GET /api/ims/lines/{line_id}/e911/capability
pub async fn get_e911_capability_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<E911CapabilityDto>>) {
    let (key, _binding, catalog, override_) = match resolve_e911_context(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<E911CapabilityDto>::error(reason)),
            );
        }
    };
    let provider = crate::services::e911::registry::provider_from_profile(catalog);
    let dto = E911CapabilityDto {
        profile_id: provider.profile_id.clone(),
        provider_kind: provider.kind.as_str().to_string(),
        provider_id: provider.profile_id.clone(),
        operator_requires: provider.kind.may_query() || override_.emergency.e911_address.is_some(),
        query_supported: provider.kind.may_query(),
        websheet_expected: provider.websheet_host_policy.is_some(),
    };
    let _ = key;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", dto)),
    )
}

/// GET /api/ims/lines/{line_id}/e911/status
pub async fn get_e911_status_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<E911StatusDto>>) {
    let (key, _binding, catalog, override_) = match resolve_e911_context(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<E911StatusDto>::error(reason)),
            );
        }
    };
    let provider = crate::services::e911::registry::provider_from_profile(catalog);
    let view = match app.e911.status_with_provider(
        &provider,
        &key,
        override_.emergency.e911_address.is_some(),
    ) {
        Ok(view) => view,
        Err(_reason) => {
            // A store read failure must not leak internals; report a stable
            // state and keep emergency unverified.
            crate::services::e911::orchestrator::E911StatusView {
                profile_id: provider.profile_id.clone(),
                provider_kind: provider.kind,
                state: crate::connectivity::core::entitlement::E911State::Unknown,
                source: crate::connectivity::core::entitlement::E911StateSource::Unknown,
                operator_requires: provider.kind.may_query(),
                address_saved_locally: override_.emergency.e911_address.is_some(),
                operator_confirmed: false,
                emergency_unverified: true,
                needs_user_action: false,
                needs_reconfirm: false,
                retry_after_epoch: None,
            }
        }
    };
    let dto = E911StatusDto {
        profile_id: view.profile_id,
        provider_kind: view.provider_kind.as_str().to_string(),
        state: view.state.as_str().to_string(),
        source: view.source.as_str().to_string(),
        operator_requires: view.operator_requires,
        address_saved_locally: view.address_saved_locally,
        operator_confirmed: view.operator_confirmed,
        emergency_unverified: view.emergency_unverified,
        needs_user_action: view.needs_user_action,
        needs_reconfirm: view.needs_reconfirm,
        retry_after_epoch: view.retry_after_epoch,
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", dto)),
    )
}

/// POST /api/ims/lines/{line_id}/e911/query
/// Read-only entitlement query. Never opens a websheet and never writes the
/// user override file; only the E911 state store is updated.
pub async fn post_e911_query_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<E911StatusDto>>) {
    let (key, binding, catalog, override_) = match resolve_e911_context(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<E911StatusDto>::error(reason)),
            );
        }
    };
    let provider = crate::services::e911::registry::provider_from_profile(catalog);
    if !provider.may_query() {
        return (
            StatusCode::OK,
            Json(ApiResponse::<E911StatusDto>::error(
                crate::services::e911::orchestrator::ERR_UNSUPPORTED,
            )),
        );
    }
    let sim_identity =
        match sim_identity_for_modem(app.dbus_conn.as_ref(), &binding.modem_path).await {
            Some(identity) if !identity.imsi.is_empty() => identity,
            _ => {
                return (
                    StatusCode::OK,
                    Json(ApiResponse::<E911StatusDto>::error(
                        crate::services::e911::orchestrator::ERR_NOT_READY,
                    )),
                );
            }
        };
    let context = e911_request_context(&binding, catalog, &override_, sim_identity.imsi);
    let sim_auth = LineE911AkaProvider {
        qmi_device: binding.control_device().unwrap_or_default().to_string(),
        uim_slot: binding.uim_slot,
        proxy_socket: std::env::var("SIMADMIN_VOWIFI_QMI_PROXY_SOCKET")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "@qmi-proxy".to_string()),
    };
    let secrets = app.e911.store().load_secrets(&key).unwrap_or_default();
    match app
        .e911
        .query_with_provider(&provider, &key, &context, &secrets, &sim_auth)
        .await
    {
        Ok(_outcome) => {
            let view = app
                .e911
                .status_with_provider(&provider, &key, override_.emergency.e911_address.is_some())
                .unwrap();
            let dto = E911StatusDto {
                profile_id: view.profile_id,
                provider_kind: view.provider_kind.as_str().to_string(),
                state: view.state.as_str().to_string(),
                source: view.source.as_str().to_string(),
                operator_requires: view.operator_requires,
                address_saved_locally: view.address_saved_locally,
                operator_confirmed: view.operator_confirmed,
                emergency_unverified: view.emergency_unverified,
                needs_user_action: view.needs_user_action,
                needs_reconfirm: view.needs_reconfirm,
                retry_after_epoch: view.retry_after_epoch,
            };
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message("Success", dto)),
            )
        }
        Err(reason) => (
            StatusCode::OK,
            Json(ApiResponse::<E911StatusDto>::error(reason)),
        ),
    }
}

/// POST /api/ims/lines/{line_id}/e911/operations
/// Create a websheet operation from the current stored state. The URL must have
/// already been SSRF-checked by the transport; if the current state carries no
/// websheet directive we refuse rather than guessing.
pub async fn create_e911_operation_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<E911OperationDto>>) {
    let (key, _binding, catalog, override_) = match resolve_e911_context(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<E911OperationDto>::error(reason)),
            );
        }
    };
    let provider = crate::services::e911::registry::provider_from_profile(catalog);
    // Only create an operation when the carrier asked for a websheet (a
    // metadata-only provider or a provider that never gave us a flow URL has
    // nothing to open).
    let secrets = app.e911.store().load_secrets(&key).unwrap_or_default();
    let record = match app.e911.store().load(&key) {
        Ok(record) => record,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiResponse::<E911OperationDto>::error(error.to_string())),
            );
        }
    };
    let needs_websheet = matches!(
        record.state,
        crate::connectivity::core::entitlement::E911State::NeedsTerms
            | crate::connectivity::core::entitlement::E911State::NeedsAddress
            | crate::connectivity::core::entitlement::E911State::NeedsUserAction
    ) && provider.kind.may_query();
    if !needs_websheet {
        return (
            StatusCode::OK,
            Json(ApiResponse::<E911OperationDto>::error(
                crate::services::e911::orchestrator::ERR_UNCONFIGURED,
            )),
        );
    }
    // We need a real server-flow URL. The transport stores it only in the
    // secret store; without it there is nothing safe to open.
    let server_flow_url = secrets.server_flow_url.unwrap_or_default();
    if server_flow_url.is_empty() {
        return (
            StatusCode::OK,
            Json(ApiResponse::<E911OperationDto>::error(
                crate::services::e911::orchestrator::ERR_UNCONFIGURED,
            )),
        );
    }
    let operation = app
        .e911
        .create_operation(&line_id, &key, &server_flow_url, 600)
        .await
        .unwrap();
    let _ = override_;
    let launch_url = operation.launch_path();
    let dto = E911OperationDto {
        operation_id: operation.operation_id,
        line_id: operation.line_id,
        launch_url,
        server_flow_url: operation.server_flow_url,
        expires_epoch: operation.expires_epoch,
        state: operation.state.as_str().to_string(),
    };
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message("Success", dto)),
    )
}

/// GET /api/ims/lines/{line_id}/e911/operations/{operation_id}
pub async fn get_e911_operation_handler(
    State(app): State<AppState>,
    Path((line_id, operation_id)): Path<(String, String)>,
) -> (StatusCode, Json<ApiResponse<E911OperationDto>>) {
    let (binding, _) = match resolve_ims_binding(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<E911OperationDto>::error(reason)),
            )
        }
    };
    match app
        .e911
        .get_operation_for_binding(&line_id, &operation_id, &binding)
        .await
    {
        Ok(operation) => {
            let launch_url = operation.launch_path();
            (
                StatusCode::OK,
                Json(ApiResponse::success_with_message(
                    "Success",
                    E911OperationDto {
                        operation_id: operation.operation_id,
                        line_id: operation.line_id,
                        launch_url,
                        server_flow_url: operation.server_flow_url,
                        expires_epoch: operation.expires_epoch,
                        state: operation.state.as_str().to_string(),
                    },
                )),
            )
        }
        Err(reason) => (
            StatusCode::NOT_FOUND,
            Json(ApiResponse::<E911OperationDto>::error(reason)),
        ),
    }
}

/// GET /api/ims/lines/{line_id}/e911/operations/{operation_id}/launch
///
/// This is intentionally a same-origin HTML response instead of another JSON
/// endpoint. TS.43 calls for `ServiceFlow_UserData` to be sent as the POST
/// body. A short-lived operation is the only capability needed to render it;
/// no token, cookie or callback state is returned to JavaScript/API callers.
///
/// Most carrier flows use URL-encoded user data. If a carrier supplies a
/// different body format, the page refuses to guess and gives the user a
/// direct link rather than silently sending a malformed provisioning request.
pub async fn launch_e911_operation_handler(
    State(app): State<AppState>,
    Path((line_id, operation_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let (binding, _) = match resolve_ims_binding(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => return (StatusCode::NOT_FOUND, Html(error_html(&reason))).into_response(),
    };
    let operation = match app
        .e911
        .get_operation_for_binding(&line_id, &operation_id, &binding)
        .await
    {
        Ok(operation) => operation,
        Err(reason) => return (StatusCode::NOT_FOUND, Html(error_html(&reason))).into_response(),
    };
    if operation.state != crate::services::e911::orchestrator::E911OperationState::Pending {
        return (
            StatusCode::GONE,
            Html(error_html("e911_operation_not_pending")),
        )
            .into_response();
    }

    let secrets = match app.e911.store().load_secrets(&operation.binding) {
        Ok(secrets) => secrets,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Html(error_html(error.code())),
            )
                .into_response()
        }
    };
    let target = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(operation.server_flow_url.as_bytes());
    let user_data = secrets.server_flow_user_data.unwrap_or_default();
    let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(user_data.as_bytes());
    let html = format!(
        "<!doctype html><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; script-src 'unsafe-inline'; form-action https:\"><title>运营商 E911 流程</title><body><p id=\"status\">正在打开运营商 E911 流程…</p><noscript>请启用 JavaScript 后重试。</noscript><script>(()=>{{const decode=(v)=>{{const normalized=v.replace(/-/g,'+').replace(/_/g,'/');const padded=normalized+'='.repeat((4-normalized.length%4)%4);const s=atob(padded);const b=Uint8Array.from(s,c=>c.charCodeAt(0));return new TextDecoder().decode(b)}};const target=decode('{target}');const body=decode('{body}');const status=document.getElementById('status');if(!body){{location.replace(target);return}};if(!body.includes('=')){{status.textContent='运营商返回了非 URL-encoded 流程数据，请使用直接链接继续。';const a=document.createElement('a');a.href=target;a.textContent='打开运营商页面';a.rel='noreferrer';document.body.append(a);return}};const form=document.createElement('form');form.method='POST';form.action=target;form.enctype='application/x-www-form-urlencoded';for(const [name,value] of new URLSearchParams(body)){{const input=document.createElement('input');input.type='hidden';input.name=name;input.value=value;form.append(input)}};document.body.append(form);form.submit()}})()</script></body>",
    );
    (StatusCode::OK, Html(html)).into_response()
}

fn error_html(message: &str) -> String {
    let escaped = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    format!("<!doctype html><meta charset=\"utf-8\"><title>E911 流程不可用</title><p>{escaped}</p>")
}

/// POST /api/ims/lines/{line_id}/e911/operations/{operation_id}/callback
/// Called when the websheet completes in the browser. Requires the secret
/// callback state. This only marks the operation completed; the client must
/// then call POST .../query again, and only a confirming re-query moves the
/// line to `provisioned`.
pub async fn callback_e911_operation_handler(
    State(app): State<AppState>,
    Path((line_id, operation_id)): Path<(String, String)>,
    Json(payload): Json<serde_json::Value>,
) -> (StatusCode, Json<ApiResponse<()>>) {
    let (binding, _) = match resolve_ims_binding(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<()>::error(reason)),
            )
        }
    };
    let callback_state = payload
        .get("callback_state")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    match app
        .e911
        .complete_operation_for_binding(&line_id, &operation_id, &binding, &callback_state)
        .await
    {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", ())),
        ),
        Err(reason) => (StatusCode::OK, Json(ApiResponse::<()>::error(reason))),
    }
}

/// POST /api/ims/lines/{line_id}/e911/operations/{operation_id}/cancel
pub async fn cancel_e911_operation_handler(
    State(app): State<AppState>,
    Path((line_id, operation_id)): Path<(String, String)>,
) -> (StatusCode, Json<ApiResponse<()>>) {
    match app.e911.cancel_operation(&line_id, &operation_id).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ApiResponse::success_with_message("Success", ())),
        ),
        Err(reason) => (StatusCode::OK, Json(ApiResponse::<()>::error(reason))),
    }
}

/// GET /api/ims/lines/{line_id}/e911/address
/// The full address is returned only on this authenticated edit endpoint, per
/// the research doc §12.4.
pub async fn get_e911_address_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let (key, _binding, _catalog, override_) = match resolve_e911_context(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            );
        }
    };
    let address = override_.emergency.e911_address;
    let _ = key;
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            json!({ "e911_address": address }),
        )),
    )
}

/// PUT /api/ims/lines/{line_id}/e911/address
/// Saves the user-entered civic address into the SIM override. Re-confirms the
/// binding before writing, exactly like the override PATCH path.
pub async fn put_e911_address_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
    Json(payload): Json<serde_json::Value>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let (_key, _binding, _catalog, mut override_) = match resolve_e911_context(&app, &line_id).await
    {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            );
        }
    };
    let raw = payload.get("e911_address").and_then(|value| value.as_str());
    override_.emergency.e911_address = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let problems =
        crate::connectivity::modems::ims::effective_profile::validate_override(&override_);
    if !problems.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(ApiResponse::<serde_json::Value>::error(problems.join(","))),
        );
    }
    // Re-confirm the binding right before writing.
    let (key, _binding) = match resolve_ims_binding(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            );
        }
    };
    if let Err(error) = app.sim_overrides.save(&key, &override_) {
        return (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(error.to_string())),
        );
    }
    // Saving an address never confirms it: mark the entitlement stale so the
    // UI shows needs-reconfirm and a query is required.
    let mut record = match app.e911.store().load(&key) {
        Ok(record) => record,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiResponse::<serde_json::Value>::error(error.to_string())),
            );
        }
    };
    record.invalidate();
    let _ = app.e911.store().save(&key, &record);
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            json!({ "e911_address": override_.emergency.e911_address }),
        )),
    )
}

/// DELETE /api/ims/lines/{line_id}/e911/address
pub async fn delete_e911_address_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<serde_json::Value>>) {
    let (_key, _binding, _catalog, mut override_) = match resolve_e911_context(&app, &line_id).await
    {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            );
        }
    };
    override_.emergency.e911_address = None;
    let (key, _binding) = match resolve_ims_binding(&app, &line_id).await {
        Ok(resolved) => resolved,
        Err(reason) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ApiResponse::<serde_json::Value>::error(reason)),
            );
        }
    };
    if let Err(error) = app.sim_overrides.save(&key, &override_) {
        return (
            StatusCode::OK,
            Json(ApiResponse::<serde_json::Value>::error(error.to_string())),
        );
    }
    let mut record = match app.e911.store().load(&key) {
        Ok(record) => record,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiResponse::<serde_json::Value>::error(error.to_string())),
            );
        }
    };
    record.invalidate();
    let _ = app.e911.store().save(&key, &record);
    (
        StatusCode::OK,
        Json(ApiResponse::success_with_message(
            "Success",
            json!({ "e911_address": None::<String> }),
        )),
    )
}

#[cfg(test)]
pub(crate) mod ims_bearer_api_tests {
    use super::*;
    use crate::connectivity::modems::ims::vowifi::{profile_record::CarrierProfileRecord, profiles};
    use crate::hardware::devices::ims_bearer_policy::{ImsApnAuthMethod, ImsBearerRequirements};

    fn requirements() -> ImsBearerRequirements {
        let mut policy = ImsBearerRequirements::default();
        policy.authentication.method = ImsApnAuthMethod::Pap;
        policy.authentication.username = Some("synthetic-pap-user".into());
        policy.authentication.password = Some("synthetic-pap-password".into());
        policy
    }

    fn record() -> CarrierProfileRecord {
        let profile = profiles::derive_standard_3gpp_profile("001", "01", profiles::Standard3gppAccess::LteEpc).unwrap();
        let mut record = CarrierProfileRecord::from_profile(profile);
        record.meta.profile_id = "synthetic-bearer-api".into();
        record.ims.bearer = requirements();
        record
    }

    fn assert_no_credentials(value: &serde_json::Value) {
        let text = value.to_string();
        assert!(!text.contains("synthetic-pap-user"));
        assert!(!text.contains("synthetic-pap-password"));
    }

    #[test]
    fn bearer_api_response_projections_redact_but_private_records_roundtrip() {
        use crate::connectivity::modems::ims::effective_profile::resolve_effective_ims_profile;
        use crate::connectivity::modems::ims::vowifi::profile_store::{ProfileOrigin, StoredProfile};
        let record = record();
        let private = serde_json::to_value(&record).unwrap();
        assert_eq!(serde_json::from_value::<CarrierProfileRecord>(private.clone()).unwrap(), record);
        assert_eq!(private["ims"]["bearer"]["authentication"]["password"], "synthetic-pap-password");
        let stored = StoredProfile {
            profile_id: record.meta.profile_id.clone(), plmn: record.meta.plmn.clone(),
            origin: ProfileOrigin::Database, source: "manual".into(), updated_at: String::new(),
            record: record.clone(), cellular_ims_ready: true, vowifi_ready: false,
            vilte_enabled: false, smsoip_enabled: true, ut_xcap_enabled: false,
        };
        assert_no_credentials(&serde_json::to_value(&stored).unwrap());
        // Listing a profile does not mutate the private record subsequently used for execution.
        assert_eq!(stored.record.ims.bearer, requirements());
        let mut override_ = SimOverride::default();
        override_.ims_cellular.bearer = Some(requirements());
        let key = SimBindingKey::resolve(Some("8900101000000000001"), None).unwrap();
        assert_no_credentials(&serde_json::to_value(override_response(&key, &override_)).unwrap());
        assert_eq!(override_.ims_cellular.bearer, Some(requirements()));
        let effective = resolve_effective_ims_profile(record.intern(), Some(&override_));
        let dto = serde_json::to_value(effective_ims_dto(&effective)).unwrap();
        assert_no_credentials(&dto);
        assert_eq!(dto["bearer"]["authentication"]["method"], "pap");
        assert_eq!(dto["bearer"]["authentication"]["username_present"], true);
        assert_eq!(dto["bearer"]["authentication"]["password_present"], true);
        assert_eq!(dto["bearer"]["source"], "sim_override");
    }

    #[test]
    fn bearer_api_carrier_update_omission_preserves_and_explicit_clear_or_replace_is_atomic() {
        let saved = record();
        let mut body = serde_json::to_value(saved.sanitized()).unwrap();
        assert!(CarrierProfileRecord::from_api_value(body.clone()).is_err(), "redacted PAP is not replacement input");
        body["ims"].as_object_mut().unwrap().remove("bearer");
        body["ims"]["bearer_unchanged"] = json!(true);
        assert_eq!(preserve_carrier_bearer_update(&mut body.clone(), None).unwrap_err(), "ims_bearer_update_intent_required", "a catalog copy/new id must not drop auth");
        body["ims"]["user_agent"] = json!("Synthetic editor update");
        preserve_carrier_bearer_update(&mut body, Some(&saved)).unwrap();
        assert_eq!(CarrierProfileRecord::from_api_value(body.clone()).unwrap().ims.bearer, saved.ims.bearer);
        body["ims"].as_object_mut().unwrap().remove("bearer");
        body["epdg"]["apn"] = json!("changed-apn");
        assert_eq!(preserve_carrier_bearer_update(&mut body, Some(&saved)).unwrap_err(), "ims_bearer_update_intent_required");
        body["ims"]["bearer"] = serde_json::Value::Null;
        preserve_carrier_bearer_update(&mut body, Some(&saved)).unwrap();
        assert!(CarrierProfileRecord::from_api_value(body.clone()).unwrap().ims.bearer.is_default());
        let mut replacement = requirements();
        replacement.authentication.method = ImsApnAuthMethod::Chap;
        replacement.authentication.password = Some(String::new());
        body["ims"]["bearer"] = serde_json::to_value(&replacement).unwrap();
        preserve_carrier_bearer_update(&mut body, Some(&saved)).unwrap();
        assert_eq!(CarrierProfileRecord::from_api_value(body).unwrap().ims.bearer, replacement);
    }

    #[test]
    fn bearer_api_override_legacy_save_preserves_without_accepting_redacted_credentials() {
        let mut saved = SimOverride::default();
        saved.ims_cellular.apn = Some("ims".into());
        saved.ims_cellular.bearer = Some(requirements());
        let mut body = serde_json::to_value(saved.sanitized()).unwrap();
        let replay = parse_ims_override_update(body.clone(), &saved).unwrap();
        assert!(!crate::connectivity::modems::ims::effective_profile::validate_override(&replay).is_empty());
        body["ims_cellular"].as_object_mut().unwrap().remove("bearer");
        body["services"]["call_waiting"] = json!(true);
        let update = parse_ims_override_update(body.clone(), &saved).unwrap();
        assert_eq!(update.ims_cellular.bearer, saved.ims_cellular.bearer);
        assert_eq!(update.services.call_waiting, Some(true));
        body["ims_cellular"]["apn"] = json!("another-apn");
        assert_eq!(parse_ims_override_update(body.clone(), &saved).unwrap_err(), "ims_bearer_update_intent_required");
        body["ims_cellular"]["bearer"] = serde_json::Value::Null;
        assert!(parse_ims_override_update(body.clone(), &saved).unwrap().ims_cellular.bearer.is_none());
        body["ims_cellular"]["bearer"] = serde_json::to_value(requirements()).unwrap();
        assert_eq!(parse_ims_override_update(body, &saved).unwrap().ims_cellular.bearer, Some(requirements()));
    }

    /// Called by the main private-D-Bus HTTP fixture, which owns router setup,
    /// authentication and ephemeral listener teardown. No live selectors exist.
    pub(crate) async fn http_contract(app: &AppState, base: &str, cookie: &str) {
        use crate::connectivity::modems::ims::vowifi::profile_store::ProfileOrigin;
        use reqwest::StatusCode;
        let client = crate::platform::dns::http_client_builder().no_proxy()
            .timeout(std::time::Duration::from_secs(10)).build().unwrap();
        let record = record();
        let path = format!("{base}/api/vowifi/carrier-profiles");
        let unauthenticated = client.put(&path).json(&record).send().await.unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        let response = client.put(&path).header("Cookie", cookie).json(&record).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_no_credentials(&body);
        let detail = format!("{path}/detail/database/{}", record.meta.profile_id);
        let body: serde_json::Value = client.get(&detail).header("Cookie", cookie).send().await.unwrap().json().await.unwrap();
        assert_no_credentials(&body);
        let mut update = body["data"]["record"].clone();
        assert_eq!(update["ims"]["bearer"]["authentication"]["method"], "pap");
        let replay = client.put(&path).header("Cookie", cookie).json(&update).send().await.unwrap();
        assert_eq!(replay.status(), StatusCode::BAD_REQUEST, "redacted response cannot become credentials");
        update["ims"].as_object_mut().unwrap().remove("bearer");
        update["ims"]["bearer_unchanged"] = json!(true);
        update["ims"]["user_agent"] = json!("Synthetic unchanged bearer editor");
        let response = client.put(&path).header("Cookie", cookie).json(&update).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_no_credentials(&response.json().await.unwrap());
        let stored = profile_store(app).get_stored_profile(ProfileOrigin::Database, &record.meta.profile_id).unwrap().unwrap();
        assert_eq!(stored.record.ims.bearer, requirements());
        let mut ambiguous = update.clone();
        ambiguous["epdg"]["apn"] = json!("changed-apn");
        assert_eq!(client.put(&path).header("Cookie", cookie).json(&ambiguous).send().await.unwrap().status(), StatusCode::BAD_REQUEST);
        update["ims"].as_object_mut().unwrap().remove("bearer_unchanged");
        update["ims"]["bearer"] = serde_json::Value::Null;
        assert_eq!(client.put(&path).header("Cookie", cookie).json(&update).send().await.unwrap().status(), StatusCode::OK);
        assert!(profile_store(app).get_stored_profile(ProfileOrigin::Database, &record.meta.profile_id).unwrap().unwrap().record.ims.bearer.is_default());
        let response = client.put(&path).header("Cookie", cookie).json(&record).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_no_credentials(&response.json().await.unwrap());
        assert_eq!(profile_store(app).get_stored_profile(ProfileOrigin::Database, &record.meta.profile_id).unwrap().unwrap().record.ims.bearer, requirements());

        let line_id = "line-00000000000000000000000000bea001";
        let binding = crate::hardware::cellular::control::ModemBinding {
            line_id: line_id.into(), hardware_key: "synthetic-bearer-http".into(),
            line_kind: "baseband".into(), sim_iccid: "8900101000000000001".into(),
            // No modem/QMI selector; this fixture never opens real hardware.
            ..Default::default()
        };
        let line = app.line_registry.insert_control_test_line(binding).await;
        app.config_manager.reconcile_line_profiles(&[line_id.into()]).unwrap();
        let before = serde_json::to_value(app.config_manager.get_line_profile(line_id)).unwrap();
        let override_path = format!("{base}/api/ims/lines/{line_id}/override");
        let mut saved = SimOverride::default();
        saved.ims_cellular.apn = Some("ims".into());
        saved.ims_cellular.bearer = Some(requirements());
        let response = client.patch(&override_path).header("Cookie", cookie).json(&saved).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_no_credentials(&response.json().await.unwrap());
        let body: serde_json::Value = client.get(&override_path).header("Cookie", cookie).send().await.unwrap().json().await.unwrap();
        assert_no_credentials(&body);
        let mut update = body["data"]["override_"].clone();
        update["ims_cellular"].as_object_mut().unwrap().remove("bearer");
        update["services"]["call_waiting"] = json!(true);
        let response = client.patch(&override_path).header("Cookie", cookie).json(&update).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_no_credentials(&response.json().await.unwrap());
        let key = SimBindingKey::resolve(Some("8900101000000000001"), None).unwrap();
        assert_eq!(app.sim_overrides.load(&key).unwrap().unwrap().ims_cellular.bearer, saved.ims_cellular.bearer);
        update["ims_cellular"]["apn"] = json!("another-apn");
        assert_eq!(client.patch(&override_path).header("Cookie", cookie).json(&update).send().await.unwrap().status(), StatusCode::UNPROCESSABLE_ENTITY);
        let response: serde_json::Value = client.get(format!("{base}/api/cellular-ims/lines/{line_id}")).header("Cookie", cookie).send().await.unwrap().json().await.unwrap();
        let expected = line.ims_bearer.as_ref().map(|transport| transport.ims_bearer_capabilities());
        assert_eq!(response["data"]["bearer_capabilities"], serde_json::to_value(expected).unwrap());
        assert_eq!(response["data"]["runtime"]["registered"], false);
        assert_no_credentials(&response);
        let selection: serde_json::Value = client.get(format!("{base}/api/cellular-ims/lines/{line_id}/profile-selection")).header("Cookie", cookie).send().await.unwrap().json().await.unwrap();
        assert_no_credentials(&selection);
        assert!(selection["data"]["profiles"].as_array().unwrap().iter().any(|profile| profile["profile_id"] == record.meta.profile_id));
        assert_eq!(serde_json::to_value(app.config_manager.get_line_profile(line_id)).unwrap(), before);
    }

    #[test]
    fn bearer_api_support_projection_is_not_registration_readiness() {
        use crate::hardware::devices::transport::{CapabilitySupport, ImsBearerCapabilities};
        let mut response = CellularImsLineControlResponse::default();
        response.bearer_capabilities = Some(ImsBearerCapabilities { pap: CapabilitySupport::Supported, ..Default::default() });
        let value = serde_json::to_value(response).unwrap();
        assert_eq!(value["bearer_capabilities"]["pap"], "supported");
        assert_eq!(value["bearer_capabilities"]["chap"], "unknown");
        assert_eq!(value["runtime"]["registered"], false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cellular_ims_profile_batch_mm_recovery_failure_is_not_left_starting() {
        use crate::connectivity::modems::ims::cellular_ims::runtime::{
            CellularImsPhase, CellularImsRecoveryState, CellularImsSnapshot, CellularImsStage,
        };
        let mut state = CellularImsSnapshot::default();
        mm_pcscf_recovery_stopped(&mut state);
        assert_eq!(state.phase, CellularImsPhase::Degraded);
        assert_eq!(state.stage, CellularImsStage::Modem);
        assert_eq!(state.recovery_state, CellularImsRecoveryState::Exhausted);
        assert!(state.manual_retry_available);
        assert!(state.next_retry_at.is_none());
        assert_eq!(
            state.last_error.as_deref(),
            Some("cellular_ims_runtime_all_pcscf_failed:mm_reporting_recovery_stopped")
        );
    }

    #[test]
    fn cellular_ims_profile_batch_mm_recovery_requires_exhausted_derived_pcscf_failure() {
        use crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus;
        let eligible = || CellularImsRuntimeStatus {
            registered: false,
            phase: "degraded".into(),
            stage: "pcscf".into(),
            recovery_state: "exhausted".into(),
            profile_source: Some("derived".into()),
            last_error: Some(code::RUNTIME_ALL_PCSCF_FAILED.into()),
            ..Default::default()
        };
        assert!(mm_pcscf_recovery_is_candidate(&eligible()));
        let mut registered = eligible();
        registered.registered = true;
        assert!(!mm_pcscf_recovery_is_candidate(&registered));
        for stage in ["radio", "bearer", "register_initial", "registered"] {
            let mut state = eligible();
            state.stage = stage.into();
            assert!(!mm_pcscf_recovery_is_candidate(&state));
        }
        for source in [None, Some("database"), Some("carrier_catalog")] {
            let mut state = eligible();
            state.profile_source = source.map(str::to_string);
            assert!(!mm_pcscf_recovery_is_candidate(&state));
        }
        for error in [
            None,
            Some(code::REGISTER_AUTH_UNEXPECTED_STATUS),
            Some(code::RUNTIME_IMS_BASEBAND_WEDGED),
        ] {
            let mut state = eligible();
            state.last_error = error.map(str::to_string);
            assert!(!mm_pcscf_recovery_is_candidate(&state));
        }
        let mut pending = eligible();
        pending.recovery_state = "connecting".into();
        assert!(!mm_pcscf_recovery_is_candidate(&pending));
    }

    use crate::hardware::cellular::control::SimIdentity;

    #[test]
    fn blocked_line_projection_preserves_original_schema_and_saved_intents() {
        let mut saved = LineProfileConfig::for_line("line-display");
        saved.cellular_ims_connection_enabled = true;
        saved.data_connection_enabled = true;
        saved.airplane_mode_enabled = true;
        saved.roaming_allowed = true;
        saved.vowifi.enabled = true;
        let expected = serde_json::to_value(saved.redacted()).unwrap();
        let line = build_blocked_cellular_ims_line_response(
            crate::hardware::cellular::observations::PassiveModemInventory {
                line_id: "line-display".into(), manufacturer: "fixture".into(), model: "modem".into(),
                slot_source: "physdev".into(), slot_stable: true, uim_slot: 1, present: true,
                sim_missing: Some(true), observation_source: "modemmanager_cache",
            }, saved, "ims_startup_recovery_pending",
        );
        let value = serde_json::to_value(line).unwrap();
        assert_eq!(value["profile"], expected);
        assert_eq!(value["modem"]["line_id"], "line-display");
        assert_eq!(value["modem"]["present"], true);
        assert_eq!(value["modem"]["state"], "no_sim");
        assert_eq!(value["modem"]["modem_path"], "");
        assert_eq!(value["read_only"], true);
        assert_eq!(value["runtime"]["phase"], "blocked");
        assert_eq!(value["runtime"]["registered"], false);
        assert_eq!(value["runtime"]["manual_retry_available"], false);
        assert_eq!(value["blocked_reason"], "ims_startup_recovery_pending");
    }

    #[test]
    fn coexistence_parking_preserves_exhausted_cellular_budget_for_wlan_fallback() {
        use crate::connectivity::core::ims_access::{decide, ImsAccessInputs, ImsAccessPreference};
        use crate::connectivity::modems::ims::cellular_ims::runtime::{
            CellularImsRecoveryState, CellularImsSnapshot,
        };
        let mut failed = CellularImsSnapshot::default();
        failed.recovery_state = CellularImsRecoveryState::Exhausted;
        failed.manual_retry_available = true;
        failed.retry_attempt = 3;
        failed.retry_max = 3;
        failed.last_error = Some("cellular_ims_profile_attempts_exhausted".to_string());
        let mut parked = CellularImsSnapshot::default();
        preserve_exhausted_cellular_ims_recovery_after_policy_park(&failed, &mut parked);
        assert_eq!(parked.recovery_state, CellularImsRecoveryState::Exhausted);
        assert!(parked.manual_retry_available);
        assert_eq!(parked.retry_attempt, 3);
        assert_eq!(parked.last_error, failed.last_error);
        for preference in [
            ImsAccessPreference::Concurrent,
            ImsAccessPreference::CellularPreferred,
        ] {
            let decision = decide(ImsAccessInputs {
                cellular_enabled: true,
                wlan_enabled: true,
                cellular_available: !parked.manual_retry_available
                    && parked.recovery_state != CellularImsRecoveryState::Exhausted,
                wlan_available: true,
                preference,
                ..Default::default()
            });
            assert!(!decision.cellular_registers);
            assert!(decision.wlan_registers);
        }
    }

    #[test]
    fn coexistence_parking_a_healthy_cellular_leg_does_not_exhaust_it() {
        use crate::connectivity::modems::ims::cellular_ims::runtime::{
            CellularImsPhase, CellularImsRecoveryState, CellularImsSnapshot,
        };
        let mut healthy = CellularImsSnapshot::default();
        healthy.phase = CellularImsPhase::Registered;
        healthy.recovery_state = CellularImsRecoveryState::Registered;
        let mut parked = CellularImsSnapshot::default();
        preserve_exhausted_cellular_ims_recovery_after_policy_park(&healthy, &mut parked);
        assert_eq!(parked.recovery_state, CellularImsRecoveryState::Idle);
        assert!(!parked.manual_retry_available);
        assert!(!parked.registered());
    }

    #[test]
    fn coexistence_policy_waits_do_not_exhaust_vowifi_recovery() {
        for reason in [
            "ims_access_transition_in_progress",
            "ims_access_registration_parked",
        ] {
            assert!(vowifi_restore_reason_is_soft_retry(Some(reason)));
            assert!(!vowifi_auto_restore_is_exhausted(Some(reason)));
        }
    }

    #[test]
    fn vowifi_refresh_rebuild_protects_only_active_or_held_calls() {
        assert!(active_call_state_protects_vowifi_rebuild("active"));
        assert!(active_call_state_protects_vowifi_rebuild("held"));
        assert!(!active_call_state_protects_vowifi_rebuild("ringing"));
        assert!(!active_call_state_protects_vowifi_rebuild("incoming"));
        assert!(!active_call_state_protects_vowifi_rebuild("dialing"));
        assert!(!active_call_state_protects_vowifi_rebuild("ended"));
    }

    #[test]
    fn vowifi_refresh_failure_statuses_are_soft_retries() {
        assert!(vowifi_restore_reason_is_soft_retry(Some(
            "vowifi_registration_refresh_retry_pending:ims_register_read_failed"
        )));
        assert!(vowifi_restore_reason_is_soft_retry(Some(
            "vowifi_registration_refresh_rebuild_pending:ims_register_read_failed"
        )));
        assert!(!vowifi_restore_reason_is_soft_retry(Some(
            "vowifi_registration_refresh_rebuild_after_3failures:ims_register_read_failed"
        )));
    }

    fn cellular_ims_profile_handler_fixture() -> (
        ConfigManager,
        crate::connectivity::modems::ims::vowifi::profile_store::ProfileStore,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let (catalog, catalog_path) =
            crate::connectivity::modems::ims::vowifi::carrier_catalog::test_catalog_fixture();
        let database = Arc::new(
            crate::platform::db::Database::new(std::path::PathBuf::from(":memory:"))
                .expect("create VoLTE profile handler database"),
        );
        let config_path = std::env::temp_dir().join(format!(
            "simadmin-volte-profile-handler-{}-{}.yaml",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let config_manager = ConfigManager::try_new(config_path.clone(), Arc::clone(&database))
            .expect("create VoLTE profile handler config");
        let store = crate::connectivity::modems::ims::vowifi::profile_store::ProfileStore::new(
            Arc::new(catalog),
            database,
        );
        (config_manager, store, config_path, catalog_path)
    }

    fn remove_cellular_ims_profile_handler_fixture(
        config_path: std::path::PathBuf,
        catalog_path: std::path::PathBuf,
    ) {
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_file(catalog_path);
    }

    fn candidate_request(
        source: &str,
        profile_id: Option<&str>,
    ) -> CellularImsProfileCandidateRequest {
        CellularImsProfileCandidateRequest {
            source: source.to_string(),
            profile_id: profile_id.map(str::to_string),
        }
    }

    #[test]
    fn cellular_ims_profile_selection_request_rejects_unknown_source() {
        let request = CellularImsProfileSelectionRequest {
            attempts: vec![
                candidate_request("database", None),
                candidate_request("downloaded", None),
                candidate_request("derived", None),
            ],
        };

        assert_eq!(
            ImsProfileSelectionConfig::try_from(request),
            Err("cellular_ims_profile_source_unsupported".to_string())
        );
    }

    #[test]
    fn cellular_ims_profile_selection_request_validates_shape_before_profile_lookup() {
        let mut derived_with_id =
            ImsProfileSelectionConfig::try_from(CellularImsProfileSelectionRequest {
                attempts: vec![
                    candidate_request("database", None),
                    candidate_request("carrier_catalog", None),
                    candidate_request("derived", Some("not-allowed")),
                ],
            })
            .expect("supported source names");
        assert_eq!(
            derived_with_id.validate(),
            Err("cellular_ims_derived_profile_id_not_allowed".to_string())
        );

        let mut wrong_count =
            ImsProfileSelectionConfig::try_from(CellularImsProfileSelectionRequest {
                attempts: vec![
                    candidate_request("database", None),
                    candidate_request("derived", None),
                ],
            })
            .expect("supported source names");
        assert_eq!(
            wrong_count.validate(),
            Err("cellular_ims_profile_attempt_count_invalid".to_string())
        );
    }

    #[test]
    fn cellular_ims_profile_selection_response_preserves_get_payload_fields() {
        let mut runtime =
            crate::connectivity::modems::ims::cellular_ims::CellularImsRuntimeStatus::default();
        runtime.profile_id = Some("effective-profile".to_string());
        runtime.profile_source = Some("database".to_string());
        let selection = ImsProfileSelectionConfig::default();
        let response = assemble_cellular_ims_profile_selection_response(
            "line-0123456789abcdef0123456789abcdef",
            selection.clone(),
            Vec::new(),
            runtime,
            Some("legacy-profile".to_string()),
        );

        assert_eq!(response.line_id, "line-0123456789abcdef0123456789abcdef");
        assert_eq!(response.selection, selection);
        assert!(response.profiles.is_empty());
        assert_eq!(
            response.runtime.profile_id.as_deref(),
            Some("effective-profile")
        );
        assert_eq!(response.runtime.profile_source.as_deref(), Some("database"));
        assert_eq!(
            response.legacy_pinned_profile_id.as_deref(),
            Some("legacy-profile")
        );
    }

    #[test]
    fn cellular_ims_profile_selection_put_persists_source_bound_ids_without_crossing_lines() {
        let _resolver_guard =
            crate::connectivity::modems::ims::vowifi::profiles::profile_resolver_test_guard();
        let (config_manager, store, config_path, catalog_path) =
            cellular_ims_profile_handler_fixture();
        let line_a = "line-0123456789abcdef0123456789abcdef";
        let line_b = "line-fedcba9876543210fedcba9876543210";

        let mut custom = store
            .list()
            .expect("list catalog profiles")
            .into_iter()
            .find(|profile| {
                profile.origin
                    == crate::connectivity::modems::ims::vowifi::profile_store::ProfileOrigin::Catalog
                    && profile.profile_id == "test-v7-23433"
            })
            .expect("catalog LTE profile")
            .record;
        custom.meta.brand = "User shadow profile".to_string();
        store.upsert(custom).expect("save same-id database profile");

        let saved = validate_and_save_cellular_ims_profile_selection(
            &config_manager,
            &store,
            line_a,
            CellularImsProfileSelectionRequest {
                attempts: vec![
                    candidate_request("database", Some("test-v7-23433")),
                    candidate_request("carrier_catalog", Some("test-v7-23433")),
                    candidate_request("derived", None),
                ],
            },
        )
        .expect("save source-bound selection");

        assert_eq!(
            saved.cellular_ims_profile_selection.attempts[0].source,
            ImsProfileSource::Database
        );
        assert_eq!(
            saved.cellular_ims_profile_selection.attempts[1].source,
            ImsProfileSource::CarrierCatalog
        );
        assert_eq!(
            saved.cellular_ims_profile_selection.attempts[0]
                .profile_id
                .as_deref(),
            Some("test-v7-23433")
        );
        assert_eq!(
            config_manager.get_line_cellular_ims_profile_selection(line_a),
            saved.cellular_ims_profile_selection
        );
        assert_eq!(
            config_manager.get_line_cellular_ims_profile_selection(line_b),
            ImsProfileSelectionConfig::default(),
            "a PUT for one physical line must not alter another line"
        );

        remove_cellular_ims_profile_handler_fixture(config_path, catalog_path);
    }

    #[test]
    fn cellular_ims_profile_selection_put_rejects_missing_and_non_lte_explicit_profiles() {
        let (config_manager, store, config_path, catalog_path) =
            cellular_ims_profile_handler_fixture();
        let line_id = "line-0123456789abcdef0123456789abcdef";

        let missing_database = validate_and_save_cellular_ims_profile_selection(
            &config_manager,
            &store,
            line_id,
            CellularImsProfileSelectionRequest {
                attempts: vec![
                    candidate_request("database", Some("missing-user-profile")),
                    candidate_request("carrier_catalog", None),
                    candidate_request("derived", None),
                ],
            },
        )
        .expect_err("missing database profile must be rejected");
        assert_eq!(missing_database.0, StatusCode::BAD_REQUEST);
        assert_eq!(
            missing_database.1,
            "cellular_ims_profile_not_found_in_source:database:missing-user-profile"
        );

        {
            let connection = rusqlite::Connection::open(&catalog_path)
                .expect("open carrier catalog fixture for mutation");
            connection
                .execute(
                    "UPDATE carrier_profiles SET lte_ims_status = 'partial' WHERE profile_id = 'test-v7-23433'",
                    [],
                )
                .expect("mark catalog profile non-LTE-ready");
        }
        let non_lte_catalog = validate_and_save_cellular_ims_profile_selection(
            &config_manager,
            &store,
            line_id,
            CellularImsProfileSelectionRequest {
                attempts: vec![
                    candidate_request("database", None),
                    candidate_request("carrier_catalog", Some("test-v7-23433")),
                    candidate_request("derived", None),
                ],
            },
        )
        .expect_err("non-LTE catalog profile must be rejected");
        assert_eq!(non_lte_catalog.0, StatusCode::BAD_REQUEST);
        assert_eq!(
            non_lte_catalog.1,
            "cellular_ims_profile_not_lte_ready:carrier_catalog:test-v7-23433"
        );

        remove_cellular_ims_profile_handler_fixture(config_path, catalog_path);
    }

    #[test]
    fn cellular_ims_profile_selection_put_only_restarts_an_online_enabled_cellular_ims_line() {
        let line_id = "line-0123456789abcdef0123456789abcdef";
        let mut saved = LineProfileConfig::for_line(line_id);

        assert!(!should_restart_after_cellular_ims_profile_selection_put(
            false, &saved
        ));
        assert!(!should_restart_after_cellular_ims_profile_selection_put(
            true, &saved
        ));

        saved.cellular_ims_connection_enabled = true;
        assert!(should_restart_after_cellular_ims_profile_selection_put(
            true, &saved
        ));
        assert!(!should_restart_after_cellular_ims_profile_selection_put(
            false, &saved
        ));

        saved.enabled = false;
        assert!(!should_restart_after_cellular_ims_profile_selection_put(
            true, &saved
        ));
    }

    #[test]
    fn cellular_ims_profile_restart_waiter_is_bound_to_generation_selection_and_line_state() {
        let expected = ImsProfileSelectionConfig::default();
        let mut changed = expected.clone();
        changed.attempts.swap(0, 1);

        assert!(cellular_ims_profile_restart_is_current(
            7, 7, &expected, &expected, true, true
        ));
        assert!(!cellular_ims_profile_restart_is_current(
            7, 8, &expected, &expected, true, true
        ));
        assert!(!cellular_ims_profile_restart_is_current(
            7, 7, &expected, &changed, true, true
        ));
        assert!(!cellular_ims_profile_restart_is_current(
            7, 7, &expected, &expected, false, true
        ));
        assert!(!cellular_ims_profile_restart_is_current(
            7, 7, &expected, &expected, true, false
        ));
    }

    #[derive(Clone, Copy)]
    enum MockCellularImsProfileOutcome {
        Success,
        Failure,
        NetworkNotRegistered,
        NativeEndpointMissing,
        BasebandWedged,
    }

    fn simulate_cellular_ims_profile_batch(
        outcomes: &[MockCellularImsProfileOutcome],
    ) -> (Vec<usize>, CellularImsProfileBatchAction) {
        let max_attempts = outcomes.len() as u32;
        let mut attempted = Vec::new();
        for (offset, outcome) in outcomes.iter().enumerate() {
            let attempt = offset as u32 + 1;
            attempted.push(attempt as usize);
            let error = match outcome {
                MockCellularImsProfileOutcome::Success => None,
                MockCellularImsProfileOutcome::Failure => Some(
                    crate::connectivity::modems::ims::cellular_ims::CellularImsError::new(
                        crate::connectivity::modems::ims::cellular_ims::errors::code::CARRIER_PROFILE_MISSING,
                    ),
                ),
                MockCellularImsProfileOutcome::NetworkNotRegistered => Some(
                    crate::connectivity::modems::ims::cellular_ims::CellularImsError::new(
                        crate::connectivity::modems::ims::cellular_ims::errors::code::RUNTIME_CELLULAR_NETWORK_NOT_REGISTERED,
                    ),
                ),
                MockCellularImsProfileOutcome::NativeEndpointMissing => Some(
                    crate::connectivity::modems::ims::cellular_ims::CellularImsError::new(
                        crate::connectivity::modems::ims::cellular_ims::errors::code::DATA_SLOT_MODE_MISSING,
                    ),
                ),
                MockCellularImsProfileOutcome::BasebandWedged => Some(
                    crate::connectivity::modems::ims::cellular_ims::CellularImsError::new(
                        crate::connectivity::modems::ims::cellular_ims::errors::code::BEARER_NETDEV_RUNTIME_ERROR,
                    ),
                ),
            };
            let action =
                cellular_ims_profile_batch_action(true, attempt, max_attempts, error.as_ref());
            if action != CellularImsProfileBatchAction::Continue {
                return (attempted, action);
            }
        }
        unreachable!("a non-empty batch always terminates")
    }

    #[test]
    fn voice_home_cost_rule_keeps_strict_defaults_and_manual_roaming_override() {
        assert_eq!(
            cellular_call_cost_rule(false, false, false, false),
            Ok(false)
        );
        assert_eq!(cellular_call_cost_rule(false, true, false, true), Ok(false));
        assert_eq!(cellular_call_cost_rule(true, true, true, true), Ok(true));
        assert_eq!(cellular_call_cost_rule(true, true, false, false), Ok(true));
        assert_eq!(cellular_call_cost_rule(false, false, true, true), Ok(true));
        assert_eq!(
            cellular_call_cost_rule(true, false, false, true),
            Err("voice_vowifi_only_required")
        );
        assert_eq!(
            cellular_call_cost_rule(true, true, true, false),
            Err("voice_vowifi_only_required")
        );
    }

    #[test]
    fn voice_home_binding_check_rejects_replacement_sim_endpoint_or_absence() {
        let expected = ModemBinding {
            line_id: "line-voice-fixture".into(),
            modem_path: "/org/freedesktop/ModemManager1/Modem/9".into(),
            sim_path: Some("/org/freedesktop/ModemManager1/SIM/9".into()),
            sim_iccid: "8900000000000000001".into(),
            primary_port: "wwan0qmi0".into(),
            uim_slot: 1,
            present: true,
            ..Default::default()
        };
        assert!(same_voice_binding(&expected, &expected));
        for change in 0..6 {
            let mut observed = expected.clone();
            match change {
                0 => observed.sim_iccid.push('2'),
                1 => observed.modem_path.push('1'),
                2 => observed.primary_port.push('1'),
                3 => observed.uim_slot = 2,
                4 => observed.present = false,
                _ => observed.slot_conflict = true,
            }
            assert!(!same_voice_binding(&expected, &observed));
        }
    }

    #[test]
    fn cellular_ims_profile_batch_keeps_explicit_bearer_requirements() {
        for reason in [code::BEARER_REQUIREMENTS_INVALID, code::BEARER_REQUIREMENTS_UNSUPPORTED,
            code::DHCP_PCSCF_FAILED] {
            let error = crate::connectivity::modems::ims::cellular_ims::CellularImsError::new(reason);
            assert_eq!(cellular_ims_profile_batch_action(true, 1, 8, Some(&error)),
                CellularImsProfileBatchAction::StopRegister,
                "new profile must not discard an explicit APN/PCO/DHCP requirement");
        }
    }

    #[test]
    fn cellular_ims_profile_batch_tls_and_stream_validation_failures_cannot_downgrade() {
        use crate::connectivity::modems::ims::cellular_ims::CellularImsError;
        for reason in [code::TLS_ENDPOINT_FAILED, code::TLS_AUTHORITY_INVALID, code::TLS_HANDSHAKE_FAILED, code::TLS_HANDSHAKE_TIMEOUT,
            code::TLS_IPSEC_UNSUPPORTED, code::CHANNEL_STREAM_FRAME_INVALID,
            code::CHANNEL_STREAM_RESPONSE_OWNER_MISSING, code::CHANNEL_STREAM_BUDGET_EXHAUSTED]
        {
            let error = CellularImsError::new(reason);
            assert_eq!(cellular_ims_profile_batch_action(true, 1, 24, Some(&error)), CellularImsProfileBatchAction::StopRegister);
            assert_eq!(cellular_ims_profile_batch_action(false, 1, 24, Some(&error)), CellularImsProfileBatchAction::Cancelled);
        }
    }

    #[test]
    fn cellular_ims_profile_batch_keeps_remote_wait_and_stops_authenticated_fallback() {
        use crate::connectivity::core::register::{RegisterFailure, RegisterFailureStage};
        use crate::connectivity::core::ImsError;
        use crate::connectivity::modems::ims::cellular_ims::CellularImsError;
        let failure = RegisterFailure {
            error: ImsError::new("ims_register_authenticated_unexpected_status"),
            response: Some(b"SIP/2.0 503 Service Unavailable\r\nRetry-After: 120\r\n\r\n".to_vec()),
            auth_rounds: 1,
        };
        assert_eq!(failure.metadata().stage, RegisterFailureStage::Authenticated);
        let error = CellularImsError::new(code::REGISTER_AUTH_UNEXPECTED_STATUS).with_register_failure(failure.metadata());
        assert_eq!(cellular_ims_profile_batch_action(true, 1, 3, Some(&error)), CellularImsProfileBatchAction::StopRegister);
        let error = error.with_retry_not_before(std::time::Instant::now() + Duration::from_secs(120));
        assert_eq!(cellular_ims_profile_batch_action(true, 1, 3, Some(&error)), CellularImsProfileBatchAction::WaitForRegister);
        let stopped = CellularImsError::new(code::REGISTER_RETRY_STOPPED);
        assert_eq!(cellular_ims_profile_batch_action(true, 1, 3, Some(&stopped)), CellularImsProfileBatchAction::StopRegister);
    }

    #[test]
    fn cellular_ims_profile_batch_min_expires_failure_never_reopens_profiles() {
        use crate::connectivity::core::register::{RegisterFailure, RegisterMinExpiresFailure};
        use crate::connectivity::core::ImsError;
        use crate::connectivity::modems::ims::cellular_ims::CellularImsError;
        for reason in ["invalid", "unsupported", "exhausted"] {
            let code = match reason {
                "invalid" => "ims_register_initial_min_expires_invalid",
                "unsupported" => "ims_register_initial_min_expires_unsupported",
                _ => "ims_register_initial_min_expires_exhausted",
            };
            let failure = RegisterFailure {
                error: ImsError::new(code),
                response: Some(b"SIP/2.0 423 Interval Too Brief\r\n\r\n".to_vec()),
                auth_rounds: 0,
            };
            let error = CellularImsError::new(code::REGISTER_INITIAL_UNEXPECTED_STATUS)
                .with_register_failure(failure.metadata());
            assert_eq!(cellular_ims_profile_batch_action(true, 1, 3, Some(&error)),
                CellularImsProfileBatchAction::StopRegister);
        }
        // The adapter carries the negotiated provenance even if the final
        // response/transport error is not itself 423. Do not throw it away.
        for code in ["ims_register_initial_unexpected_status", "ims_register_initial_receive_failed"] {
            let failure = RegisterFailure {
                error: ImsError::new(code),
                response: Some(b"SIP/2.0 400 Bad Request\r\n\r\n".to_vec()),
                auth_rounds: 0,
            };
            let mut metadata = failure.metadata();
            metadata.min_expires = Some(RegisterMinExpiresFailure::Negotiated);
            let error = CellularImsError::new(code::REGISTER_INITIAL_UNEXPECTED_STATUS)
                .with_register_failure(metadata);
            assert_eq!(cellular_ims_profile_batch_action(true, 1, 3, Some(&error)),
                CellularImsProfileBatchAction::StopRegister);
        }
    }

    #[test]
    fn cellular_ims_profile_batch_advances_in_order_until_success_or_exhaustion() {
        assert_eq!(
            simulate_cellular_ims_profile_batch(&[
                MockCellularImsProfileOutcome::Failure,
                MockCellularImsProfileOutcome::Success,
                MockCellularImsProfileOutcome::Failure,
            ]),
            (vec![1, 2], CellularImsProfileBatchAction::Succeeded)
        );
        assert_eq!(
            simulate_cellular_ims_profile_batch(&[
                MockCellularImsProfileOutcome::Failure,
                MockCellularImsProfileOutcome::Failure,
                MockCellularImsProfileOutcome::Success,
            ]),
            (vec![1, 2, 3], CellularImsProfileBatchAction::Succeeded)
        );
        assert_eq!(
            simulate_cellular_ims_profile_batch(&[
                MockCellularImsProfileOutcome::Failure,
                MockCellularImsProfileOutcome::Failure,
                MockCellularImsProfileOutcome::Failure,
            ]),
            (vec![1, 2, 3], CellularImsProfileBatchAction::Exhausted)
        );
    }

    #[test]
    fn cellular_ims_profile_batch_aborts_on_baseband_wedge_or_generation_change() {
        assert_eq!(
            simulate_cellular_ims_profile_batch(&[
                MockCellularImsProfileOutcome::BasebandWedged,
                MockCellularImsProfileOutcome::Success,
                MockCellularImsProfileOutcome::Success,
            ]),
            (vec![1], CellularImsProfileBatchAction::AbortUnsafe)
        );
        let error = crate::connectivity::modems::ims::cellular_ims::CellularImsError::new(
            crate::connectivity::modems::ims::cellular_ims::errors::code::CARRIER_PROFILE_MISSING,
        );
        assert_eq!(
            cellular_ims_profile_batch_action(false, 1, 3, Some(&error)),
            CellularImsProfileBatchAction::Cancelled
        );
    }

    #[test]
    fn cellular_ims_profile_batch_preserves_provider_wedge_across_error_conversion() {
        use crate::connectivity::modems::ims::cellular_ims::native_bearer::cellular_ims_error_from_ims_bearer;
        use crate::hardware::devices::transport::{
            ImsBearerError, ImsBearerErrorKind, ImsBearerFailureHint,
        };
        for kind in [
            ImsBearerErrorKind::SessionStartFailed,
            ImsBearerErrorKind::NetdevUnresolved,
        ] {
            for detail in ["opaque provider failure", "prefix-unavailable"] {
                let error = cellular_ims_error_from_ims_bearer(ImsBearerError {
                    kind,
                    hint: ImsBearerFailureHint::BasebandWedged,
                    detail: detail.into(),
                });
                let mut attempts = 0;
                for attempt in 1..=3 {
                    attempts += 1;
                    let action = cellular_ims_profile_batch_action(true, attempt, 3, Some(&error));
                    if action != CellularImsProfileBatchAction::Continue {
                        assert_eq!(action, CellularImsProfileBatchAction::AbortUnsafe);
                        break;
                    }
                }
                assert_eq!(attempts, 1);
                let ordinary = cellular_ims_error_from_ims_bearer(ImsBearerError {
                    kind,
                    hint: ImsBearerFailureHint::None,
                    detail: detail.into(),
                });
                assert_eq!(
                    cellular_ims_profile_batch_action(true, 1, 3, Some(&ordinary)),
                    CellularImsProfileBatchAction::Continue
                );
            }
        }
    }

    #[test]
    fn cellular_ims_profile_batch_waits_for_cellular_registration_without_fallback() {
        assert_eq!(
            simulate_cellular_ims_profile_batch(&[
                MockCellularImsProfileOutcome::NetworkNotRegistered,
                MockCellularImsProfileOutcome::Success,
                MockCellularImsProfileOutcome::Success,
            ]),
            (vec![1], CellularImsProfileBatchAction::WaitForNetwork)
        );
    }

    #[test]
    fn cellular_ims_profile_batch_waits_for_native_endpoint_without_profile_fallback() {
        use crate::connectivity::modems::ims::cellular_ims::{
            errors::code,
            runtime::{CellularImsRecoveryState, CellularImsSnapshot},
            CellularImsError,
        };
        assert_eq!(
            simulate_cellular_ims_profile_batch(&[
                MockCellularImsProfileOutcome::NativeEndpointMissing,
                MockCellularImsProfileOutcome::Success,
                MockCellularImsProfileOutcome::Success,
            ]),
            (
                vec![1],
                CellularImsProfileBatchAction::WaitForNativeEndpoint
            )
        );
        for code in [
            code::DATA_SLOT_MODE_MISSING,
            code::RUNTIME_IMS_ENDPOINT_UNAVAILABLE,
        ] {
            let error = CellularImsError::new(code);
            assert_eq!(
                cellular_ims_profile_batch_action(true, 3, 3, Some(&error)),
                CellularImsProfileBatchAction::WaitForNativeEndpoint
            );
            let mut snapshot = CellularImsSnapshot::default();
            cellular_ims_wait_for_native_endpoint(&mut snapshot, &error);
            assert_eq!(
                snapshot.recovery_state,
                CellularImsRecoveryState::WaitingNativeEndpoint
            );
            assert_eq!(snapshot.last_error.as_deref(), Some(code));
            assert!(!snapshot.manual_retry_available);
            assert_eq!(snapshot.retry_attempt, 0);
            assert!(snapshot.profile_attempt_results.is_empty());
        }
    }

    #[test]
    fn call_monitor_requires_consecutive_missing_polls() {
        let mut record = crate::state::ActiveCallRecord {
            id: 1,
            line_id: "line-a".to_string(),
            direction: "incoming".to_string(),
            phone_number: "+10000".to_string(),
            state: "incoming".to_string(),
            answered_at: None,
            answered: false,
            missing_polls: 0,
            media_offer: None,
        };

        assert!(!call_poll_marks_finished(&mut record, false));
        assert_eq!(record.missing_polls, 1);
        assert!(!call_poll_marks_finished(&mut record, true));
        assert_eq!(record.missing_polls, 0);
        assert!(!call_poll_marks_finished(&mut record, false));
        assert!(call_poll_marks_finished(&mut record, false));
    }

    #[test]
    fn ims_call_paths_scope_identical_call_ids_to_their_line() {
        let line_a = "line-0123456789abcdef0123456789abcdef";
        let line_b = "line-fedcba9876543210fedcba9876543210";
        let call_id = "same-call-id@carrier.example";
        let path_a = ims_call_path(line_a, call_id);
        let path_b = ims_call_path(line_b, call_id);

        assert_ne!(path_a, path_b);
        assert_eq!(ims_call_id_for_line(&path_a, line_a), Some(call_id));
        assert_eq!(ims_call_id_for_line(&path_b, line_b), Some(call_id));
        assert_eq!(ims_call_id_for_line(&path_a, line_b), None);
        assert_eq!(ims_call_id_for_line(&path_b, line_a), None);
        assert_eq!(ims_call_id_for_line("ims:same-call-id", line_a), None);
    }

    #[test]
    fn poll_reconciliation_never_finishes_ims_event_records() {
        let mut ims_record = crate::state::ActiveCallRecord {
            id: 1,
            line_id: "line-a".to_string(),
            direction: "outgoing".to_string(),
            phone_number: "+10000".to_string(),
            state: "dialing".to_string(),
            answered_at: None,
            answered: false,
            missing_polls: 0,
            media_offer: None,
        };

        assert!(is_ims_call_path("ims:line-a:call-a"));
        assert!(!call_poll_marks_finished(&mut ims_record, true));
        assert_eq!(ims_record.missing_polls, 0);
    }

    #[test]
    fn enabled_line_participates_in_vowifi_restore() {
        let mut offline = LineProfileConfig::for_line("line-0123456789abcdef0123456789abcdef");
        offline.vowifi.enabled = true;

        assert!(line_vowifi_restore_enabled(&offline, "line-physical"));
    }

    #[test]
    fn vowifi_auto_restore_exhaustion_is_a_terminal_scheduler_state() {
        assert!(vowifi_auto_restore_is_exhausted(Some(
            VOWIFI_AUTO_RESTORE_EXHAUSTED_REASON
        )));
        assert!(!vowifi_auto_restore_is_exhausted(Some("vowifi_dns_failed")));
        assert!(!vowifi_auto_restore_is_exhausted(None));
    }

    #[test]
    fn vowifi_profile_batch_min_expires_stops_before_selecting_another_profile() {
        for reason in [
            "ims_register_initial_min_expires_invalid:sip_status=423",
            "ims_register_initial_min_expires_unsupported:sip_status=423",
            "ims_register_initial_min_expires_exhausted:sip_status=423",
            "ims_register_authenticated_min_expires_invalid:sip_status=423",
            "ims_register_authenticated_min_expires_unsupported:sip_status=423",
            "ims_register_authenticated_min_expires_exhausted:sip_status=423",
            "ims_register_min_expires_negotiated:ims_register_initial_unexpected_status:sip_status=400",
            "ims_register_min_expires_negotiated:ims_register_read_failed:sip_status=423",
            "ims_register_min_expires_negotiated:ims_register_write_failed",
        ] {
            assert!(vowifi_profile_batch_stops_register_negotiation(Some(reason)), "{reason}");
        }
        for reason in [None, Some("ims_register_initial_unexpected_status:sip_status=400"),
            Some("ims_register_read_failed"), Some("carrier warning about Min-Expires")] {
            assert!(!vowifi_profile_batch_stops_register_negotiation(reason));
        }
    }

    #[test]
    fn vowifi_auto_restore_uses_one_connect_pass_for_the_profile_batch() {
        let config = AutoRestoreConfig {
            initial_delay_secs: 30,
            attempts: 3,
            retry_delay_secs: 10,
        };
        let workflow = VowifiRestoreWorkflow::boot_auto_restore(&config, "line-a".to_string());
        assert_eq!(workflow.connect_attempts, 1);
    }

    #[test]
    fn airplane_mode_keeps_non_three_gpp_restore_enabled() {
        let mut airplane = LineProfileConfig::for_line("line-0123456789abcdef0123456789abcdef");
        airplane.airplane_mode_enabled = true;
        airplane.vowifi.enabled = true;

        assert!(line_vowifi_restore_enabled(&airplane, "line-physical"));
    }

    #[test]
    fn disabled_line_does_not_participate_in_vowifi_restore() {
        let mut disabled = LineProfileConfig::for_line("line-0123456789abcdef0123456789abcdef");
        disabled.enabled = false;
        disabled.vowifi.enabled = true;

        assert!(!line_vowifi_restore_enabled(&disabled, "line-physical"));
    }

    #[test]
    fn cellular_ims_voice_status_uses_only_the_requested_line() {
        let capabilities = crate::hardware::devices::DeviceCapabilities {
            gateway_mode: true,
            local_audio_capable: false,
            local_video_capable: false,
        };
        let enabled = CellularImsVoiceStatusResponse::build(
            "line-0123456789abcdef0123456789abcdef".to_string(),
            true,
            true,
            capabilities,
        );
        let disabled = CellularImsVoiceStatusResponse::build(
            "line-fedcba9876543210fedcba9876543210".to_string(),
            false,
            false,
            capabilities,
        );

        assert!(enabled.enabled);
        assert!(enabled.registered);
        assert!(!disabled.enabled);
        assert!(!disabled.ims_connection_enabled);
        assert!(!disabled.registered);
        assert_ne!(enabled.line_id, disabled.line_id);
    }

    #[test]
    fn cellular_ims_voice_is_available_whenever_the_ims_connection_is() {
        // Voice used to need its own switch on top of the IMS connection, so a
        // connected line could still report voice unavailable and refuse calls
        // locally. MMTEL voice is the reason this project registers IMS, so the
        // only local precondition is the connection itself; a carrier that
        // withholds voice says so with a SIP error.
        let connected = CellularImsVoiceStatusResponse::build(
            "line-0123456789abcdef0123456789abcdef".to_string(),
            true,
            false,
            crate::hardware::devices::DeviceCapabilities {
                gateway_mode: true,
                local_audio_capable: false,
                local_video_capable: false,
            },
        );

        assert!(connected.enabled);
        assert!(connected.voice_enabled);
        assert!(connected.ims_connection_enabled);
        assert!(connected.gateway_mode);
        assert!(!connected.local_audio_capable);
    }

    #[test]
    fn enriches_enabled_esim_profile_from_current_sim_identity() {
        let mut profiles = vec![
            EsimProfile {
                iccid: "profile-a".to_string(),
                state: "disabled".to_string(),
                ..Default::default()
            },
            EsimProfile {
                iccid: "profile-b".to_string(),
                state: "disabled".to_string(),
                ..Default::default()
            },
        ];
        let identity = SimIdentity {
            iccid: "profile-b".to_string(),
            imsi: "234336".to_string(),
            operator_id: "234336".to_string(),
        };

        enrich_profiles_with_current_identity(&mut profiles, &identity);

        assert_eq!(profiles[1].state, "enabled");
        assert_eq!(profiles[1].imsi.as_deref(), Some("234336"));
        assert_eq!(profiles[1].mcc.as_deref(), Some("234"));
        assert_eq!(profiles[1].mnc.as_deref(), Some("336"));
        assert!(profiles[0].mcc.is_none());
    }

    #[test]
    fn splits_five_digit_operator_codes_for_profile_enrichment() {
        assert_eq!(
            split_profile_operator_code("46002"),
            ("460".to_string(), "02".to_string())
        );
    }

    #[test]
    fn vowifi_boot_restore_keeps_the_selected_line_scope() {
        let workflow = VowifiRestoreWorkflow::boot_auto_restore(
            &AutoRestoreConfig::default(),
            "line-b".to_string(),
        );
        assert_eq!(workflow.line_id, "line-b");
        assert_eq!(workflow.label(), "boot_auto_restore");
    }

    #[test]
    fn vowifi_diagnostics_use_only_the_path_line() {
        let lines = vec!["line-a".to_string(), "line-b".to_string()];

        assert_eq!(
            select_vowifi_diagnostic_line_id("", &lines),
            Err("vowifi_line_id_required".to_string())
        );
        assert_eq!(
            select_vowifi_diagnostic_line_id(" line-b ", &lines),
            Ok("line-b".to_string())
        );
        assert_eq!(
            select_vowifi_diagnostic_line_id("line-c", &lines),
            Err("vowifi_line_not_found".to_string())
        );
        assert_eq!(
            select_vowifi_diagnostic_line_id("", &["line-a".to_string()]),
            Err("vowifi_line_id_required".to_string())
        );
        assert_eq!(
            select_vowifi_diagnostic_line_id("line-a", &[]),
            Err("vowifi_line_not_found".to_string())
        );
    }

    #[test]
    fn labels_temperature_sensors_with_dashboard_names() {
        assert_eq!(temperature_sensor_label("modem-thermal", ""), "基带");
        assert_eq!(temperature_sensor_label("cpu0-1-thermal", ""), "CPU 0-1");
        assert_eq!(temperature_sensor_label("core2_3_temp", ""), "核心 2-3");
        assert_eq!(temperature_sensor_label("wifi_sensor", ""), "Wi-Fi");
    }

    #[test]
    fn vowifi_mt_storage_key_preserves_repeated_identical_replies() {
        let first = crate::connectivity::modems::ims::vowifi::sms::MoSmsSipOutcome {
            trace_id: "trace-a".to_string(),
            message_id: "mo-a".to_string(),
            sip_status: 202,
            rpdu_ack: crate::connectivity::modems::ims::vowifi::sms::RpduAckState::None,
            delivery_state:
                crate::connectivity::modems::ims::vowifi::sms::SmsDeliveryState::Accepted,
            failure_cause: None,
            mt_deliveries: Vec::new(),
        };
        let mut second = first.clone();
        second.trace_id = "trace-b".to_string();
        second.message_id = "mo-b".to_string();

        let first_key = vowifi_mt_storage_key(
            "line-a",
            &first,
            "10086",
            "You don't have any credit balance",
        );
        let second_key = vowifi_mt_storage_key(
            "line-a",
            &second,
            "10086",
            "You don't have any credit balance",
        );
        let other_line_key = vowifi_mt_storage_key(
            "line-b",
            &first,
            "10086",
            "You don't have any credit balance",
        );

        assert_ne!(first_key, second_key);
        assert_ne!(first_key, other_line_key);
    }

    #[test]
    fn vowifi_mt_delivery_persists_selected_line_identity() {
        let db =
            Database::new(std::path::PathBuf::from(":memory:")).expect("create in-memory database");
        let line_id = "line-0123456789abcdef0123456789abcdef";
        let outcome = crate::connectivity::modems::ims::vowifi::sms::MoSmsSipOutcome {
            trace_id: "trace-line".to_string(),
            message_id: "message-line".to_string(),
            sip_status: 202,
            rpdu_ack: crate::connectivity::modems::ims::vowifi::sms::RpduAckState::Acked,
            delivery_state:
                crate::connectivity::modems::ims::vowifi::sms::SmsDeliveryState::Delivered,
            failure_cause: None,
            mt_deliveries: vec![
                crate::connectivity::modems::ims::vowifi::sms::MtSmsDeliver {
                    rp_message_reference: 1,
                    originator: "10086".to_string(),
                    text: "line reply".to_string(),
                    user_data_bytes: 10,
                    service_center_timestamp: "2026-08-04 21:30:00".to_string(),
                    segment_reference: None,
                    segment_sequence: 1,
                    segment_total: 1,
                },
            ],
        };

        let inserted = persist_vowifi_mt_deliveries(&db, line_id, &outcome, true);

        assert_eq!(inserted.len(), 1);
        assert_eq!(inserted[0].line_id.as_deref(), Some(line_id));
        let stored = db
            .get_sms_messages_for_channel(10, 0, None, Some(line_id))
            .expect("read line SMS messages");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].line_id.as_deref(), Some(line_id));
        assert!(db
            .get_sms_messages_for_channel(10, 0, None, Some("line-other"))
            .expect("read other line SMS messages")
            .is_empty());
    }

    #[test]
    fn vowifi_mt_cross_transport_dedup_is_isolated_by_line() {
        let db =
            Database::new(std::path::PathBuf::from(":memory:")).expect("create in-memory database");
        let line_a = "line-0123456789abcdef0123456789abcdef";
        let line_b = "line-fedcba9876543210fedcba9876543210";
        let outcome = crate::connectivity::modems::ims::vowifi::sms::MoSmsSipOutcome {
            trace_id: "trace-dedup".to_string(),
            message_id: "message-dedup".to_string(),
            sip_status: 202,
            rpdu_ack: crate::connectivity::modems::ims::vowifi::sms::RpduAckState::Acked,
            delivery_state:
                crate::connectivity::modems::ims::vowifi::sms::SmsDeliveryState::Delivered,
            failure_cause: None,
            mt_deliveries: vec![
                crate::connectivity::modems::ims::vowifi::sms::MtSmsDeliver {
                    rp_message_reference: 1,
                    originator: "10086".to_string(),
                    text: "same delivery".to_string(),
                    user_data_bytes: 13,
                    service_center_timestamp: "2026-08-04 21:30:00".to_string(),
                    segment_reference: None,
                    segment_sequence: 1,
                    segment_total: 1,
                },
            ],
        };
        let fingerprint = crate::services::orchestrator::message_fingerprint(
            &crate::services::orchestrator::MessageFingerprintInput {
                service_center_timestamp: "2026-08-04 21:30:00",
                originator: "10086",
                text: "same delivery",
                segment_reference: None,
                segment_sequence: 1,
                segment_total: 1,
            },
        );
        assert!(db
            .claim_sms_dedup(line_a, &fingerprint, "modem")
            .expect("seed line-a modem claim"));

        assert!(persist_vowifi_mt_deliveries(&db, line_a, &outcome, true).is_empty());
        assert_eq!(
            db.get_sms_messages_for_channel(10, 0, None, Some(line_a))
                .unwrap()
                .len(),
            0
        );

        let line_b_messages = persist_vowifi_mt_deliveries(&db, line_b, &outcome, true);
        assert_eq!(line_b_messages.len(), 1);
        assert_eq!(line_b_messages[0].line_id.as_deref(), Some(line_b));
    }

    #[test]
    fn vowifi_mt_complete_group_count_collapses_segments() {
        let outcome = crate::connectivity::modems::ims::vowifi::sms::MoSmsSipOutcome {
            trace_id: "trace-a".to_string(),
            message_id: "mo-a".to_string(),
            sip_status: 202,
            rpdu_ack: crate::connectivity::modems::ims::vowifi::sms::RpduAckState::None,
            delivery_state:
                crate::connectivity::modems::ims::vowifi::sms::SmsDeliveryState::Accepted,
            failure_cause: None,
            mt_deliveries: vec![
                crate::connectivity::modems::ims::vowifi::sms::MtSmsDeliver {
                    rp_message_reference: 1,
                    originator: "10086".to_string(),
                    text: "part1".to_string(),
                    user_data_bytes: 5,
                    service_center_timestamp: "2026-06-22 13:13:59".to_string(),
                    segment_reference: Some(7),
                    segment_sequence: 1,
                    segment_total: 2,
                },
                crate::connectivity::modems::ims::vowifi::sms::MtSmsDeliver {
                    rp_message_reference: 2,
                    originator: "10086".to_string(),
                    text: "part2".to_string(),
                    user_data_bytes: 5,
                    service_center_timestamp: "2026-06-22 13:13:59".to_string(),
                    segment_reference: Some(7),
                    segment_sequence: 2,
                    segment_total: 2,
                },
            ],
        };

        assert_eq!(vowifi_mt_complete_group_count(&outcome), 1);
    }

    #[test]
    fn effective_services_reflects_override_entries() {
        let mut override_ = SimOverride::default();
        override_.services.call_waiting = Some(true);
        let services = EffectiveServices::from_override(Some(&override_));
        assert_eq!(services.call_waiting, Some(true));
        assert_eq!(
            services.call_waiting_source,
            Some(OverrideSource::SimOverride)
        );
        assert_eq!(services.caller_id_restriction, None);

        let none = EffectiveServices::from_override(None);
        assert_eq!(none.call_waiting, None);
        assert_eq!(none.call_waiting_source, None);
    }

    #[test]
    fn effective_services_ignores_unset_booleans() {
        let override_ = SimOverride::default();
        let services = EffectiveServices::from_override(Some(&override_));
        assert_eq!(services.call_waiting, None);
        assert_eq!(services.caller_id_restriction, None);
    }

    #[test]
    fn binding_dto_masks_iccid_to_last4() {
        let key = SimBindingKey::Plain {
            iccid: "89012345678901234567".to_string(),
        };
        let dto = binding_dto(&key);
        assert_eq!(dto.kind, "plain");
        assert_eq!(dto.iccid_last4.as_deref(), Some("4567"));
    }

    #[test]
    fn binding_dto_masks_euicc_binding() {
        let key = SimBindingKey::Euicc {
            eid: "89049032023442222222555555555555".to_string(),
            profile_iccid: "89012345678901234567".to_string(),
        };
        let dto = binding_dto(&key);
        assert_eq!(dto.kind, "euicc");
        assert_eq!(dto.iccid_last4.as_deref(), Some("4567"));
    }

    #[test]
    fn binding_dto_handles_short_iccid() {
        let key = SimBindingKey::Plain {
            iccid: "123".to_string(),
        };
        let dto = binding_dto(&key);
        assert_eq!(dto.iccid_last4.as_deref(), Some("123"));
    }

    #[test]
    fn source_str_maps_all_origins() {
        assert_eq!(source_str(OverrideSource::Catalog), "catalog");
        assert_eq!(source_str(OverrideSource::SimOverride), "sim_override");
        assert_eq!(source_str(OverrideSource::Modem), "modem");
        assert_eq!(source_str(OverrideSource::Network), "network");
    }

    #[test]
    fn device_identity_source_str_uses_custom_modem_unavailable_vocabulary() {
        assert_eq!(
            device_identity_source_str(OverrideSource::SimOverride),
            "custom"
        );
        assert_eq!(device_identity_source_str(OverrideSource::Modem), "modem");
        assert_eq!(
            device_identity_source_str(OverrideSource::Catalog),
            "unavailable"
        );
        assert_eq!(
            device_identity_source_str(OverrideSource::Network),
            "unavailable"
        );
    }

    #[test]
    fn normalize_payload_drops_whitespace_only_custom_imei() {
        let mut payload = SimOverride::default();
        payload.ims_common.custom_imei = Some("   ".to_string());
        let normalized = normalize_ims_override_payload(payload);
        assert_eq!(normalized.ims_common.custom_imei, None);
    }

    #[test]
    fn normalize_payload_trims_custom_imei_and_keeps_value() {
        let mut payload = SimOverride::default();
        payload.ims_common.custom_imei = Some("  490154203237518  ".to_string());
        let normalized = normalize_ims_override_payload(payload);
        assert_eq!(
            normalized.ims_common.custom_imei.as_deref(),
            Some("490154203237518")
        );
    }

    #[test]
    fn parses_only_the_csvm_quoted_voicemail_number() {
        assert_eq!(
            parse_csvm_voicemail_number("response: '+CSVM: 1,\"*86\",129'\n").as_deref(),
            Some("*86")
        );
        assert_eq!(
            parse_csvm_voicemail_number("response: '+CSVM: 1,\"+60123456789\",145'\n").as_deref(),
            Some("+60123456789")
        );
        assert!(parse_csvm_voicemail_number("response: '+CSVM: 1,\"1; reboot\",129'").is_none());
    }

    #[test]
    fn normalize_payload_drops_whitespace_only_voicemail() {
        let mut payload = SimOverride::default();
        payload.ims_common.voicemail_number = Some("  ".to_string());
        let normalized = normalize_ims_override_payload(payload);
        assert_eq!(normalized.ims_common.voicemail_number, None);
    }

    #[test]
    fn normalize_payload_preserves_empty_override() {
        let payload = SimOverride::default();
        let normalized = normalize_ims_override_payload(payload);
        assert_eq!(normalized, SimOverride::default());
    }

    #[test]
    fn two_lines_resolve_distinct_custom_imei_without_crossing() {
        let first = SimOverride {
            ims_common: crate::connectivity::modems::ims::profile_override::ImsCommonOverride {
                custom_imei: Some("490154203237518".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let second = SimOverride {
            ims_common: crate::connectivity::modems::ims::profile_override::ImsCommonOverride {
                custom_imei: Some("351234567890124".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let first_identity =
            crate::connectivity::modems::ims::effective_profile::resolve_effective_device_identity(
                Some(&first),
                Some("999999999999999"),
            );
        let second_identity =
            crate::connectivity::modems::ims::effective_profile::resolve_effective_device_identity(
                Some(&second),
                Some("999999999999999"),
            );
        assert_eq!(first_identity.imei.as_deref(), Some("490154203237518"));
        assert_eq!(second_identity.imei.as_deref(), Some("351234567890124"));
        assert_ne!(first_identity.imei, second_identity.imei);
    }

    /// The catalog URL guard replaced an exact-URL allowlist, so it now carries
    /// the whole SSRF boundary for this download. A prefix check is only safe if
    /// it actually confines the request to the release path.
    #[test]
    fn carrier_catalog_url_guard_confines_downloads_to_release_databases() {
        // Any database under the release prefix is accepted, including ones that
        // did not exist when this code was written -- that is the point.
        for url in [
            "https://github.com/autisticryptic/carrier_Bundles/releases/download/v0.3.0-catalog-v7/carrier-bundles-pixel-mustang.sqlite3",
            // The rename that broke the old pinned list.
            "https://github.com/autisticryptic/carrier_Bundles/releases/download/v0.3.0-catalog-v7/carrier-bundles-iphone16promax-26.6.1.sqlite3",
            // Present in the release but unreachable before.
            "https://github.com/autisticryptic/carrier_Bundles/releases/download/v0.3.0-catalog-v7/carrier-bundles-xiaomi15ultra-xuanyuan-baseband.sqlite3",
            // A future tag must work without a code change.
            "https://github.com/autisticryptic/carrier_Bundles/releases/download/v9.9.9-catalog-v8/carrier-bundles-anything-new.sqlite3",
        ] {
            assert!(
                is_allowed_carrier_catalog_url(url),
                "should accept a release database: {url}"
            );
        }

        for url in [
            // Another host entirely.
            "https://evil.example/carrier-bundles-pixel-mustang.sqlite3",
            // Right host, wrong repository.
            "https://github.com/someone-else/carrier_Bundles/releases/download/v1/carrier-bundles-x.sqlite3",
            // Right repo, but not a release asset path.
            "https://github.com/autisticryptic/carrier_Bundles/raw/main/carrier-bundles-x.sqlite3",
            // Non-database assets in the same release: logs, manifests and
            // checksums must never install as a catalog.
            "https://github.com/autisticryptic/carrier_Bundles/releases/download/v0.3.0-catalog-v7/SHA256SUMS",
            "https://github.com/autisticryptic/carrier_Bundles/releases/download/v0.3.0-catalog-v7/ipcc-manifest.json",
            "https://github.com/autisticryptic/carrier_Bundles/releases/download/v0.3.0-catalog-v7/pixel-build.log",
            // Traversal that still starts with the prefix.
            "https://github.com/autisticryptic/carrier_Bundles/releases/download/v1/../../../etc/passwd.sqlite3",
            // Prefix present but no asset named.
            "https://github.com/autisticryptic/carrier_Bundles/releases/download/",
            // Prefix appearing later in the string rather than at the start.
            "https://evil.example/?u=https://github.com/autisticryptic/carrier_Bundles/releases/download/v1/x.sqlite3",
        ] {
            assert!(
                !is_allowed_carrier_catalog_url(url),
                "should reject: {url}"
            );
        }
    }

    /// Labels are derived from the filename because a hand-maintained map is
    /// exactly what went stale before.
    #[test]
    fn carrier_catalog_labels_are_derived_from_the_filename() {
        assert_eq!(
            carrier_catalog_asset_label("carrier-bundles-iphone16promax-26.6.1.sqlite3"),
            "iphone16promax 26.6.1"
        );
        assert_eq!(
            carrier_catalog_asset_label("carrier-bundles-pixel-mustang.sqlite3"),
            "pixel mustang"
        );
        assert_eq!(
            carrier_catalog_asset_label("carrier-bundles-xiaomi15ultra-xuanyuan-baseband.sqlite3"),
            "xiaomi15ultra xuanyuan baseband"
        );
        // A name without the usual prefix still loses its extension and gets
        // dashes turned into spaces.
        assert_eq!(carrier_catalog_asset_label("odd-name.sqlite3"), "odd name");
        assert_eq!(
            carrier_catalog_asset_label("carrier-bundles-.sqlite3"),
            "carrier-bundles-.sqlite3"
        );
    }
}

// ---------------------------------------------------------------------------
// Five-code virtual SIM (WLAN-only lines)
// ---------------------------------------------------------------------------

/// A stored subscription as the UI sees it: identification only, never keys.
#[derive(Debug, Default, Serialize)]
pub struct VirtualSimProfileView {
    pub line_id: String,
    pub profile_id: String,
    pub iccid_tail: String,
    pub imsi_prefix: String,
    pub op_kind: String,
    pub has_msisdn: bool,
    pub installed: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateVirtualSimRequest {
    pub iccid: String,
    pub imsi: String,
    pub ki: String,
    #[serde(default)]
    pub op: Option<String>,
    #[serde(default)]
    pub opc: Option<String>,
    #[serde(default)]
    pub msisdn: Option<String>,
}

fn parse_hex_key(value: &str) -> Result<crate::connectivity::modems::ims::virtual_sim::milenage::Key, &'static str> {
    let text = value.trim();
    if text.len() != 32 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("ims_virtual_sim_key_invalid");
    }
    let mut key = [0u8; 16];
    for index in 0..16 {
        key[index] = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)
            .map_err(|_| "ims_virtual_sim_key_invalid")?;
    }
    Ok(key)
}

fn virtual_line_id(iccid: &str) -> String { format!("virtual-{iccid}") }

fn view_of(line_id: &str, codes: &crate::connectivity::modems::ims::virtual_sim::FiveCodes,
    profile_id: &str) -> VirtualSimProfileView {
    VirtualSimProfileView {
        line_id: line_id.to_string(),
        profile_id: profile_id.to_string(),
        iccid_tail: codes.iccid.get(codes.iccid.len().saturating_sub(4)..).unwrap_or("").to_string(),
        imsi_prefix: codes.imsi.get(..6.min(codes.imsi.len())).unwrap_or("").to_string(),
        op_kind: if codes.is_opc() { "opc" } else { "op" }.to_string(),
        has_msisdn: codes.msisdn.is_some(),
        installed: crate::connectivity::modems::ims::virtual_sim::for_line(line_id).is_some(),
    }
}

pub async fn get_virtual_sim_profiles_handler(
    State(app): State<AppState>,
) -> (StatusCode, Json<ApiResponse<Vec<VirtualSimProfileView>>>) {
    let stored = app.database.with_conn(|conn| {
        let mut out = Vec::new();
        for (line_id, profile_id) in
            crate::connectivity::modems::ims::virtual_sim::db::list_profiles(conn)?
        {
            if let Some(codes) =
                crate::connectivity::modems::ims::virtual_sim::db::open_profile(conn, &line_id)?
            {
                out.push(view_of(&line_id, &codes, &profile_id));
            }
        }
        Ok(out)
    });
    match stored {
        Ok(profiles) => (StatusCode::OK, Json(ApiResponse::success_with_message("ok", profiles))),
        Err(code) => (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiResponse::error(code))),
    }
}

/// Full record for one line. The UI shows these fields behind its own reveal
/// toggle; nothing is logged and the response is never cached.
#[derive(Debug, Default, Serialize)]
pub struct VirtualSimDetailView {
    pub line_id: String,
    pub iccid: String,
    pub imsi: String,
    pub ki: String,
    pub op_kind: String,
    pub op: String,
    pub msisdn: Option<String>,
}

fn hex_of(key: &[u8; 16]) -> String {
    key.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub async fn get_virtual_sim_detail_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<VirtualSimDetailView>>) {
    use crate::connectivity::modems::ims::virtual_sim::db;
    let detail = app.database.with_conn(|conn| {
        let Some(codes) = db::open_profile(conn, &line_id)? else {
            return Err("ims_virtual_sim_profile_not_found");
        };
        let material = codes.raw_op();
        Ok(VirtualSimDetailView {
            line_id: line_id.clone(),
            iccid: codes.iccid.clone(),
            imsi: codes.imsi.clone(),
            ki: hex_of(codes.ki()),
            op_kind: if codes.is_opc() { "opc".to_string() } else { "op".to_string() },
            op: hex_of(&material),
            msisdn: codes.msisdn.clone(),
        })
    });
    match detail {
        Ok(view) => (StatusCode::OK, Json(ApiResponse::success_with_message("ok", view))),
        Err(code) => (StatusCode::NOT_FOUND, Json(ApiResponse::error(code))),
    }
}

pub async fn create_virtual_sim_profile_handler(
    State(app): State<AppState>,
    Json(request): Json<CreateVirtualSimRequest>,
) -> (StatusCode, Json<ApiResponse<VirtualSimProfileView>>) {
    use crate::connectivity::modems::ims::virtual_sim::{db, FiveCodes, OpMaterial, VirtualSim};
    let key = match (request.op.as_deref(), request.opc.as_deref()) {
        (Some(_), Some(_)) => Err("ims_virtual_sim_op_opc_conflict"),
        (Some(op), None) => parse_hex_key(op).map(OpMaterial::Op),
        (None, Some(opc)) => parse_hex_key(opc).map(OpMaterial::Opc),
        (None, None) => Err("ims_virtual_sim_op_missing"),
    };
    let codes = key.and_then(|material| {
        parse_hex_key(&request.ki).and_then(|ki| {
            FiveCodes::new(
                request.iccid.trim(), request.imsi.trim(), ki, material,
                request.msisdn.as_deref().map(str::trim).filter(|value| !value.is_empty()),
            )
        })
    });
    let codes = match codes {
        Ok(codes) => codes,
        Err(code) => return (StatusCode::BAD_REQUEST, Json(ApiResponse::error(code))),
    };
    let line_id = virtual_line_id(&codes.iccid);
    let stored = app.database.with_conn(|conn| db::store_profile(conn, &line_id, &codes.iccid, &codes));
    if let Err(code) = stored {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiResponse::error(code)));
    }
    // Replace, so re-submitting the same ICCID updates instead of duplicating.
    crate::connectivity::modems::ims::virtual_sim::remove_for_line(&line_id);
    if let Err(code) =
        crate::connectivity::modems::ims::virtual_sim::install_for_line(&line_id, VirtualSim::new(&codes.iccid, codes.clone()))
    {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiResponse::error(code)));
    }
    let view = view_of(&line_id, &codes, &codes.iccid);
    (StatusCode::CREATED, Json(ApiResponse::success_with_message("created", view)))
}

pub async fn delete_virtual_sim_profile_handler(
    State(app): State<AppState>,
    Path(line_id): Path<String>,
) -> (StatusCode, Json<ApiResponse<()>>) {
    use crate::connectivity::modems::ims::virtual_sim;
    let removed = app.database.with_conn(|conn| virtual_sim::db::delete_profile(conn, &line_id));
    match removed {
        Ok(true) => {
            virtual_sim::remove_for_line(&line_id);
            (StatusCode::OK, Json(ApiResponse::success_with_message("deleted", ())))
        }
        Ok(false) => (StatusCode::NOT_FOUND, Json(ApiResponse::error("ims_virtual_sim_profile_not_found"))),
        Err(code) => (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiResponse::error(code))),
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Non3gppProviderView {
    pub id: String,
    pub label: String,
    pub capabilities: Vec<String>,
    pub implemented_operations: Vec<String>,
    pub availability: String,
}

pub async fn get_jegotrip_credential_contract_handler() -> (
    StatusCode,
    [(axum::http::HeaderName, axum::http::HeaderValue); 1],
    Json<ApiResponse<crate::connectivity::app_voice::providers::jegotrip::credentials::CredentialContract>>,
) {
    // Static implementation metadata, not account readiness or authorization.
    // No SDK initialization, account credentials or network I/O.
    (
        StatusCode::OK,
        [(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"))],
        Json(ApiResponse::success_with_message(
            "ok",
            crate::connectivity::app_voice::providers::jegotrip::credentials::contract(),
        )),
    )
}

pub async fn get_non_3gpp_providers_handler(
) -> (StatusCode, [(axum::http::HeaderName, axum::http::HeaderValue); 1], Json<ApiResponse<Vec<Non3gppProviderView>>>) {
    use crate::connectivity::app_voice::registry as non_3gpp_voice;
    let registry = non_3gpp_voice::registry();
    let installed = registry.descriptors();
    let reserved = non_3gpp_voice::PLANNED_PROVIDERS
        .iter()
        .filter(|&&(id, _)| !installed.iter().any(|descriptor| descriptor.id == id))
        .map(|(id, label)| Non3gppProviderView {
            id: id.to_string(),
            label: label.to_string(),
            capabilities: crate::connectivity::app_voice::providers::reserved_capabilities(id)
                .iter().map(|capability| format!("{capability:?}").to_lowercase()).collect(),
            implemented_operations: Vec::new(),
            availability: "unsupported".to_string(),
        })
        .collect::<Vec<_>>();
    let providers = installed
        .into_iter()
        .map(|descriptor| Non3gppProviderView {
            id: descriptor.id.to_string(),
            label: descriptor.label.to_string(),
            capabilities: descriptor
                .capabilities
                .iter()
                .map(|capability| format!("{capability:?}").to_lowercase())
                .collect(),
            implemented_operations: registry.implemented_operations(descriptor.id)
                .iter().map(|operation| operation.as_str().to_owned()).collect(),
            // No line was requested. Installation is not live readiness of
            // every account/capability, and never permission for paid sends.
            availability: "unknown".to_string(),
        })
        .chain(reserved)
        .collect();
    (StatusCode::OK, [(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"))],
        Json(ApiResponse::success_with_message("ok", providers)))
}
