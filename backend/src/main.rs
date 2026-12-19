//! SimAdmin - Debian SIM Management Service
//!
//! A backend service for managing Debian-based modem and SIM devices.
//! Built with Rust + Axum + zbus.
//!

use anyhow::Result;
use axum::{
    extract::DefaultBodyLimit,
    http::{StatusCode, Uri},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Router,
};
use clap::{Args as ClapArgs, Parser, Subcommand};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};
use tracing::{info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};
use zbus::Connection;

mod api;
mod connectivity;
mod hardware;
mod platform;
mod services;
mod state;

use api::handlers::*;
use hardware::cellular::control::ensure_nm_modem_profile;
use hardware::sim::esim::EsimSupervisor;
use platform::config::{get_default_config_path, ConfigManager};
use platform::config_maintenance;
use platform::db::Database;
use services::event_bus::AppEventBus;
use services::network::device_network::DdnsManager;
use services::notify::notification::NotificationSender;
use services::notify::notification_queue::*;
use services::system::system_event::{
    codes as system_event_codes, severity as system_event_severity, status as system_event_status,
    SystemEventEmitter,
};
use state::{AppState, AppStateDependencies};

/// How often per-line proxy traffic counters are written to disk. Short enough
/// that an unexpected power loss costs little, long enough not to write on
/// every request.
const LINE_TRAFFIC_FLUSH_SECS: u64 = 30;

/// 获取二进制文件同级目录下的 www 目录路径
fn get_www_dir() -> PathBuf {
    // 获取当前可执行文件的路径
    let exe_path = std::env::current_exe().expect("Failed to get executable path");

    // 获取可执行文件所在目录
    let exe_dir = exe_path
        .parent()
        .expect("Failed to get executable directory");

    // 拼接 www 目录
    exe_dir.join("www")
}

fn get_data_db_path() -> PathBuf {
    std::env::current_exe()
        .expect("Failed to get executable path")
        .parent()
        .expect("Failed to get executable directory")
        .join("data.db")
}

fn get_default_carrier_catalog_path() -> PathBuf {
    std::env::current_exe()
        .expect("Failed to get executable path")
        .parent()
        .expect("Failed to get executable directory")
        .join("carrier-bundles.sqlite3")
}

fn spawn_runtime_event_bridge(app: AppState) {
    tokio::spawn(async move {
        use std::collections::{HashMap, VecDeque};

        let mut seen_cellular_ims_attempts: HashMap<String, VecDeque<String>> = HashMap::new();
        let mut trunk_fingerprints: HashMap<String, String> = HashMap::new();
        let mut ticker = tokio::time::interval(tokio::time::Duration::from_secs(1));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            ticker.tick().await;
            for line in app.line_registry.all().await {
                let line_id = line.binding().line_id;
                // This poller is one shared task, but everything it publishes in
                // here describes a single line's UE. Scoping the body attributes
                // those records to that UE instead of to the poller, which is
                // what keeps the diagnostic log readable when several cards are
                // retrying at the same time.
                services::system::diagnostic_log::with_ue_worker_context(async {
                    let cellular_ims = line.cellular_ims.snapshot().await;
                    let seen = seen_cellular_ims_attempts.entry(line_id.clone()).or_default();

                    for attempt in &cellular_ims.connection_attempts {
                        let key = format!("{}:{}", attempt.sequence, attempt.at);
                        if seen.contains(&key) {
                            continue;
                        }
                        if let Err(error) = app.event_bus.publish(
                            "cellular_ims.connection_attempt",
                            Some(&line_id),
                            Some("cellular_ims"),
                            serde_json::json!({ "attempt": attempt }),
                        ) {
                            tracing::warn!(line_id, error = %error, "Failed to publish VoLTE connection event");
                        }
                        seen.push_back(key);
                        while seen.len() > 200 {
                            seen.pop_front();
                        }
                    }

                    let trunk = line.trunk.status().await;
                    let fingerprint = serde_json::json!({
                        "phase": &trunk.phase,
                        "stage": &trunk.stage,
                        "enabled": trunk.enabled,
                        "registered": trunk.registered,
                        "last_sip_status": trunk.last_sip_status,
                        "last_error": &trunk.last_error,
                        "register_attempts": trunk.register_attempts,
                        "reconnect_count": trunk.reconnect_count,
                        "active_calls": trunk.active_calls,
                        "media_negotiations": trunk.media_negotiations,
                        "video_negotiations": trunk.video_negotiations,
                        "dtmf_events": trunk.dtmf_events,
                    })
                    .to_string();
                    let previous = trunk_fingerprints.insert(line_id.clone(), fingerprint.clone());
                    if previous.as_deref() != Some(&fingerprint)
                        && (previous.is_some() || trunk.enabled || trunk.phase != "disabled")
                    {
                        if let Err(error) = app.event_bus.publish(
                            "trunk.status_changed",
                            Some(&line_id),
                            Some("trunk"),
                            serde_json::to_value(&trunk).unwrap_or_else(|_| serde_json::json!({})),
                        ) {
                            tracing::warn!(line_id, error = %error, "Failed to publish Trunk status event");
                        }
                    }
                })
                .await;
            }
        }
    });
}

/// SPA fallback handler - 对于所有前端路由返回 index.html
async fn spa_fallback(uri: Uri) -> Response {
    let path = uri.path();

    // 如果是 API 路由，返回 404（不应该走到这里，但作为保险）
    if path.starts_with("/api/") {
        return (StatusCode::NOT_FOUND, "API endpoint not found").into_response();
    }

    // 获取 www 目录的绝对路径
    let www_dir = get_www_dir();

    // 构建请求文件的完整路径
    let requested_path = if path == "/" { "/index.html" } else { path };
    let file_path = www_dir.join(requested_path.trim_start_matches('/'));

    // 如果文件存在，返回文件内容
    if let Ok(content) = tokio::fs::read(&file_path).await {
        // 根据文件扩展名设置正确的 Content-Type
        let content_type = match file_path.extension().and_then(|ext| ext.to_str()) {
            Some("html") => "text/html; charset=utf-8",
            Some("css") => "text/css; charset=utf-8",
            Some("js") => "application/javascript; charset=utf-8",
            Some("json") => "application/json",
            Some("png") => "image/png",
            Some("jpg") | Some("jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("svg") => "image/svg+xml",
            Some("ico") => "image/x-icon",
            _ => "application/octet-stream",
        };

        return (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, content_type)],
            content,
        )
            .into_response();
    }

    // 如果文件不存在，返回 index.html（SPA 路由）
    let index_path = www_dir.join("index.html");
    match tokio::fs::read(&index_path).await {
        Ok(content) => (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
            content,
        )
            .into_response(),
        Err(_) => (
            StatusCode::NOT_FOUND,
            format!(
                "index.html not found at {:?}. Please build the frontend first.",
                index_path
            ),
        )
            .into_response(),
    }
}

/// 确保 ModemManager 开启 debug 提权模式，但为了防止日志爆炸，
/// 启动后立刻通过 ExecStartPost 将日志级别降回 INFO。
/// 这完美绕过了 Modem.Command 的 Unauthorized 限制，同时保持系统纯净。
fn ensure_modemmanager_debug_override() {
    // MM may already be deliberately configured with additional platform
    // options. Do not overwrite that working owner or restart it merely to
    // normalize this application's drop-in text.
    if modemmanager_debug_is_running() {
        tracing::info!("Preserving existing running ModemManager debug configuration");
        return;
    }
    let override_dir = "/etc/systemd/system/ModemManager.service.d";
    // `zz-` must sort after vendor drop-ins such as `mobile-tweaks.conf`, which
    // also reset ExecStart on the Qualcomm image.
    let override_file = "/etc/systemd/system/ModemManager.service.d/zz-simadmin-debug.conf";
    let legacy_override = "/etc/systemd/system/ModemManager.service.d/99-simadmin-debug.conf";

    let desired_content = "\
# SimAdmin: enable ModemManager debug mode so that Modem.Command D-Bus
# interface is available for AT+CRSM (SIM file read) and AT+CSCA? (SMSC query).
# We immediately set logging level back to INFO via ExecStartPost to prevent log spam.
[Service]
ExecStart=
ExecStart=/usr/sbin/ModemManager --debug
ExecStartPost=-/usr/bin/busctl call org.freedesktop.ModemManager1 /org/freedesktop/ModemManager1 org.freedesktop.ModemManager1 SetLogging s \"INFO\"
";

    let needs_update = match std::fs::read_to_string(override_file) {
        Ok(content) => content != desired_content,
        Err(_) => true,
    };

    if needs_update {
        tracing::info!("Applying ModemManager debug override (with silent logging)...");
        let _ = std::fs::create_dir_all(override_dir);
        if let Err(e) = std::fs::write(override_file, desired_content) {
            tracing::warn!("Failed to write MM debug override: {}", e);
            return;
        }
        let _ = std::fs::remove_file(legacy_override);

        // Reload systemd & restart ModemManager silently
        let _ = std::process::Command::new("systemctl")
            .arg("daemon-reload")
            .output();
        let _ = std::process::Command::new("systemctl")
            .args(["restart", "ModemManager.service"])
            .output();
        tracing::info!("ModemManager debug override applied and service restarted.");
    }
}

fn modemmanager_debug_command(executable: &std::path::Path, cmdline: &[u8]) -> bool {
    if executable.file_name().and_then(|name| name.to_str()) != Some("ModemManager")
        || cmdline.len() > 16384
        || cmdline.last() != Some(&0)
    {
        return false;
    }
    let mut args = cmdline.split(|byte| *byte == 0);
    let Some(program) = args.next().and_then(|arg| std::str::from_utf8(arg).ok()) else {
        return false;
    };
    std::path::Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        == Some("ModemManager")
        && args
            .take_while(|arg| *arg != b"--")
            .any(|arg| arg == b"--debug")
}

fn modemmanager_debug_is_running() -> bool {
    let output = match std::process::Command::new("systemctl")
        .args(["show", "ModemManager.service", "-p", "MainPID", "--value"])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return false,
    };
    let Some(pid) = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|pid| *pid > 0)
    else {
        return false;
    };
    let root = std::path::PathBuf::from(format!("/proc/{pid}"));
    let executable = match std::fs::read_link(root.join("exe")) {
        Ok(path) => path,
        Err(_) => return false,
    };
    let command = match std::fs::read(root.join("cmdline")) {
        Ok(value) => value,
        Err(_) => return false,
    };
    modemmanager_debug_command(&executable, &command)
}

#[cfg(test)]
mod mm_startup_policy_tests {
    use super::*;

    #[test]
    fn uncreated_retirement_cli_is_explicit_and_accepts_only_known_actions() {
        for action in ["inspect-uncreated", "retire-uncreated"] {
            let cli = Cli::try_parse_from([
                "simadmin",
                "mm-ims-profile-lease",
                "--action",
                action,
                "--modem",
                "/org/freedesktop/ModemManager1/Modem/0",
                "--device",
                "/dev/wwan0qmi0",
                "--family",
                "ipv4v6",
                "--apn",
                "ims",
            ])
            .unwrap();
            assert!(
                matches!(cli.command, Some(CliCommand::MmImsProfileLease { action: parsed, .. }) if parsed == action)
            );
        }
        assert!(Cli::try_parse_from([
            "simadmin",
            "mm-ims-profile-lease",
            "--action",
            "auto-retire"
        ])
        .is_err());
    }
    #[test]
    fn secondary_device_initializer_cli_is_not_a_management_server() {
        let cli = Cli::try_parse_from(["simadmin", "device-init"]).unwrap();
        assert!(matches!(cli.command, Some(CliCommand::DeviceInit { write_udev_rule: true, dry_run: false })));
        let unit = include_str!("../../deploy/devices/qcm410/system/simadmin-secondary-qmi.service");
        assert!(unit.lines().any(|line| line == "ExecStart=/opt/simadmin/simadmin device-init"));
        for path in ["/opt/simadmin/simadmin", "/opt/simadmin/simadmin (deleted)"] {
            assert!(hardware::devices::qcm410::mm_ims_profile_lease::is_device_initializer_process(
                std::path::Path::new(path), b"/opt/simadmin/simadmin\0device-init\0"
            ));
        }
    }

    #[test]
    fn actual_management_server_cli_remains_a_competing_process() {
        let cli = Cli::try_parse_from(["simadmin", "serve", "--port", "3001"]).unwrap();
        assert!(matches!(cli.command, Some(CliCommand::Serve(ServeArgs { port: 3001, .. }))));
        assert!(!hardware::devices::qcm410::mm_ims_profile_lease::is_device_initializer_process(
            std::path::Path::new("/opt/simadmin/simadmin"),
            b"/opt/simadmin/simadmin\0serve\0--port\x003001\0"
        ));
    }

    #[test]
    fn running_debug_with_platform_options_is_preserved() {
        assert!(modemmanager_debug_command(
            std::path::Path::new("/usr/sbin/ModemManager"),
            b"/usr/sbin/ModemManager\0--debug\0--test-quick-suspend-resume\0"
        ));
        assert!(modemmanager_debug_command(
            std::path::Path::new("/usr/bin/ModemManager"),
            b"ModemManager\0--debug\0"
        ));
    }
    #[test]
    fn command_substrings_other_programs_and_invalid_records_do_not_bypass_setup() {
        let exe = std::path::Path::new("/usr/sbin/ModemManager");
        for command in [
            b"/usr/sbin/ModemManager\0".as_slice(),
            b"ModemManager\0--debug-extra\0",
            b"ModemManager\0--\0--debug\0",
            b"other\0--debug\0",
            b"ModemManager\0--debug",
            b"",
        ] {
            assert!(!modemmanager_debug_command(exe, command));
        }
        assert!(!modemmanager_debug_command(
            std::path::Path::new("/usr/bin/other"),
            b"ModemManager\0--debug\0"
        ));
        assert!(!modemmanager_debug_command(exe, &vec![0; 16385]));
    }
}

fn run_extract_zip(archive: &str, target: &str) -> Result<()> {
    use std::io;

    let file = std::fs::File::open(archive)
        .map_err(|e| anyhow::anyhow!("Failed to open {}: {}", archive, e))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| anyhow::anyhow!("Invalid zip archive {}: {}", archive, e))?;

    let target_dir = std::path::Path::new(target);
    std::fs::create_dir_all(target_dir)
        .map_err(|e| anyhow::anyhow!("Failed to create target dir {}: {}", target, e))?;

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let Some(path) = entry.enclosed_name().map(|p| target_dir.join(p)) else {
            continue;
        };

        if entry.is_dir() {
            std::fs::create_dir_all(&path)?;
            continue;
        }

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut outfile = std::fs::File::create(&path)?;
        io::copy(&mut entry, &mut outfile)?;

        // 保留可执行权限
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Some(mode) = entry.unix_mode() {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
            }
        }
    }

    println!("Extracted {} entries to {}", zip.len(), target);
    Ok(())
}

#[derive(Parser, Debug)]
#[command(name = "simadmin")]
#[command(author, version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Option<CliCommand>,

    #[command(flatten)]
    serve: ServeArgs,
}

fn read_backend_config(
    path: PathBuf,
) -> Result<hardware::cellular::backends::config::BackendConfig> {
    if !path.exists() {
        return Ok(Default::default());
    }
    platform::config_file::ensure_regular_file(&path).map_err(anyhow::Error::msg)?;
    let format = platform::config_file::TextFormat::from_path(&path)
        .ok_or_else(|| anyhow::anyhow!("Unsupported backend configuration format"))?;
    let main: platform::config::MainConfig =
        platform::config_file::parse(&std::fs::read_to_string(&path)?, format, &path)
            .map_err(anyhow::Error::msg)?;
    if main.config_version != platform::config::CURRENT_LINE_CONFIG_VERSION {
        anyhow::bail!("Unsupported backend configuration version");
    }
    main.cellular_backend
        .validate()
        .map_err(anyhow::Error::msg)?;
    Ok(main.cellular_backend)
}

#[derive(Subcommand, Debug)]
enum CliCommand {
    /// 启动 Web 管理服务
    Serve(ServeArgs),
    /// 管理 Web 登录认证（用于 SSH 本机恢复）
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Explicit configuration database maintenance.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// 解压 ZIP 文件到指定目录（供安装脚本调用）
    ExtractZip {
        /// ZIP 文件路径
        archive: String,
        /// 解压目标目录
        target: String,
    },
    /// Read-only JSON inventory of every ModemManager modem/SIM line.
    InspectModems,
    /// Read-only sysfs walk proposing native-backend device entries. Opens no
    /// device node, writes nothing and does not need ModemManager.
    DiscoverNative {
        /// sysfs root (tests and chroots).
        #[arg(long, default_value = "/sys")]
        sys_root: PathBuf,
        /// /dev root (tests and chroots).
        #[arg(long, default_value = "/dev")]
        dev_root: PathBuf,
    },
    /// Inspect native crash receipts before backend startup; archive only
    /// previously confirmed cleanup, never replay old hardware resource IDs.
    NativeRecovery {
        #[arg(long)]
        receipt: Option<String>,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, requires_all = ["receipt", "expected_revision", "confirm_line_id", "confirm_physical_key"])]
        apply: bool,
        #[arg(long, requires = "apply")]
        expected_revision: Option<String>,
        #[arg(long, requires = "apply")]
        confirm_line_id: Option<String>,
        #[arg(long, requires = "apply")]
        confirm_physical_key: Option<String>,
    },
    /// Inspect or explicitly repair one DJI 2ca3:4006 USB modem; default is a passive plan.
    DjiPrepare {
        #[arg(long)]
        usb_device: String,
        #[arg(long)]
        apply: bool,
        #[arg(long, requires = "apply")]
        expected_generation: Option<String>,
        #[arg(long, requires = "apply")]
        confirm_usb_device: Option<String>,
    },
    /// Read backend selection without opening a bus, probing hardware or changing services.
    ModemBackendMode {
        #[arg(long)]
        config: Option<PathBuf>,
        /// systemd ExecCondition: exit 1 when MM is not the selected backend.
        #[arg(long)]
        require_mm: bool,
    },
    /// Explicit IMS maintenance. probe activates a bearer; reconcile-stale requires
    /// a matching inspected plan before mutating an inactive cross-owner profile.
    MmImsProfileLease {
        #[arg(long, default_value = "inspect", value_parser = ["inspect", "acquire", "acquire-at", "probe", "probe-required", "release", "inspect-retired", "retire-absent", "inspect-uncreated", "retire-uncreated", "inspect-stale", "reconcile-stale"])]
        action: String,
        #[arg(long)]
        modem: String,
        #[arg(long)]
        device: String,
        #[arg(long, value_parser = ["ipv4v6", "ipv6", "ipv4"])]
        family: String,
        #[arg(long)]
        apn: String,
        /// Token from matching inspection, mandatory for acquire, probe or retirement.
        #[arg(long)]
        expected_plan: Option<String>,
    },
    /// Run the detected device driver's boot-time native-bearer initializer.
    DeviceInit {
        /// Write any device-owned udev rules and reload udev (default: yes).
        #[arg(long, default_value_t = true)]
        write_udev_rule: bool,
        /// Report what would happen without changing device state.
        #[arg(long)]
        dry_run: bool,
    },
    /// Install resources owned by the detected device driver.
    InstallDeviceResources {
        /// Unpacked package root containing devices/<device>/system.
        #[arg(long, default_value = ".")]
        staging_dir: String,
        /// Activate installed services immediately instead of deferring to boot.
        #[arg(long)]
        activate: bool,
    },
    /// Internal: per-UE worker process, spawned by the manager with `setns`.
    /// The worker is born inside the UE network namespace and serves the
    /// control protocol over a JSON-lines Unix socket.
    #[command(hide = true)]
    UeWorker,
}

#[derive(Subcommand, Debug)]
enum AuthCommand {
    /// 交互式重置管理员密码，并清空所有 Web 会话
    ResetPassword,
    /// 清除管理员密码，让 Web UI 下次进入首次设置
    Clear,
}

#[derive(Subcommand, Debug)]
enum ConfigCommand {
    /// Create an online-consistent SQLite snapshot (never copy WAL sidecars).
    Backup { output: PathBuf },
    /// Export the typed application config and per-SIM overrides as JSON.
    Export { output: PathBuf },
    /// Explicitly import a prior SimAdmin JSON export with a rollback snapshot.
    Import { input: PathBuf },
    /// Restore a prior SQLite snapshot, retaining the current database first.
    Restore { input: PathBuf },
}

#[derive(ClapArgs, Debug, Clone)]
struct ServeArgs {
    /// 监听端口 (默认: 3000)
    #[arg(short, long, default_value = "3000", env = "PORT")]
    port: u16,

    /// 监听地址 (默认: ::，双栈监听 IPv4/IPv6)
    #[arg(short = 'H', long, default_value = "::", env = "HOST")]
    host: String,

    /// Read-only carrier_Bundles SQLite release.
    #[arg(long, env = "SIMADMIN_CARRIER_CATALOG")]
    carrier_catalog: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    // 初始化 tracing 日志框架
    // 通过 RUST_LOG 环境变量控制日志级别，默认为 info
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .init();

    // 解析命令行参数
    let cli = Cli::parse();

    // 处理非服务子命令
    if let Some(CliCommand::ExtractZip { archive, target }) = &cli.command {
        return run_extract_zip(archive, target);
    }
    if let Some(CliCommand::Auth { command }) = &cli.command {
        // One database instance serves both the auth tables and the
        // configuration's per-line half.
        let db = Arc::new(Database::new(get_data_db_path())?);
        let config_manager = ConfigManager::try_new(get_default_config_path(), Arc::clone(&db))
            .map_err(anyhow::Error::msg)?;
        let security = config_manager.get_security();
        return match command {
            AuthCommand::ResetPassword => {
                api::auth::reset_admin_password_interactive(&db, &security)
            }
            AuthCommand::Clear => api::auth::clear_admin_auth(&db),
        };
    }
    if let Some(CliCommand::Config { command }) = &cli.command {
        // Configuration spans the text file and the application database, so
        // every command below names both.
        let config_path = get_default_config_path();
        let database_path = get_data_db_path();
        let report_rollback = |rollback: &config_maintenance::RollbackPaths, verb: &str| match (
            &rollback.database,
            &rollback.config_file,
        ) {
            (None, None) => println!("Configuration {verb} onto a device with nothing to keep"),
            _ => {
                println!("Configuration {verb}. Kept for rollback:");
                if let Some(path) = &rollback.database {
                    println!("  database:    {}", path.display());
                }
                if let Some(path) = &rollback.config_file {
                    println!("  config file: {}", path.display());
                }
            }
        };
        return match command {
            ConfigCommand::Backup { output } => {
                let summary = config_maintenance::backup(&config_path, &database_path, output)
                    .map_err(anyhow::Error::msg)?;
                println!("Configuration backed up to {}", output.display());
                println!(
                    "  {} line profiles, {} modem slots, {} reader slots, {} SIM overrides",
                    summary.line_profiles,
                    summary.modem_slots,
                    summary.standalone_sim_slots,
                    summary.overrides
                );
                if config_path.exists() {
                    println!("  the config file was saved beside the snapshot");
                }
                Ok(())
            }
            ConfigCommand::Export { output } => {
                let summary = config_maintenance::export_json(&config_path, &database_path, output)
                    .map_err(anyhow::Error::msg)?;
                println!("Configuration exported to {}", output.display());
                println!(
                    "  {} line profiles, {} modem slots, {} reader slots, {} SIM overrides",
                    summary.line_profiles,
                    summary.modem_slots,
                    summary.standalone_sim_slots,
                    summary.overrides
                );
                Ok(())
            }
            ConfigCommand::Import { input } => {
                let rollback = config_maintenance::import_json(&config_path, &database_path, input)
                    .map_err(anyhow::Error::msg)?;
                report_rollback(&rollback, "imported");
                Ok(())
            }
            ConfigCommand::Restore { input } => {
                let rollback = config_maintenance::restore(&config_path, &database_path, input)
                    .map_err(anyhow::Error::msg)?;
                report_rollback(&rollback, "restored");
                Ok(())
            }
        };
    }
    if let Some(CliCommand::ModemBackendMode { config, require_mm }) = &cli.command {
        let backend = read_backend_config(config.clone().unwrap_or_else(get_default_config_path))?;
        let mode = match backend.mode {
            hardware::cellular::backends::config::BackendMode::Modemmanager => "modemmanager",
            hardware::cellular::backends::config::BackendMode::Native => "native",
        };
        println!("{mode}");
        if *require_mm && mode == "modemmanager" {
            hardware::cellular::backends::ensure_mm_handover_clear().map_err(anyhow::Error::msg)?;
        }
        if *require_mm && mode != "modemmanager" {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(CliCommand::DiscoverNative { sys_root, dev_root }) = &cli.command {
        if !sys_root.is_dir() || !dev_root.is_dir() {
            anyhow::bail!("native_discovery_roots_unavailable");
        }
        let modems = hardware::cellular::backends::discovery::discover(sys_root, dev_root);
        println!("{}", serde_json::to_string_pretty(&modems)?);
        return Ok(());
    }
    if let Some(CliCommand::NativeRecovery {
        receipt,
        config,
        apply,
        expected_revision,
        confirm_line_id,
        confirm_physical_key,
    }) = &cli.command
    {
        use hardware::cellular::backends::recovery;
        if let Some(file) = receipt {
            let backend =
                read_backend_config(config.clone().unwrap_or_else(get_default_config_path))?;
            let plan = if *apply {
                recovery::apply(
                    file,
                    &backend.devices,
                    expected_revision
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("native_recovery_revision_required"))?,
                    confirm_line_id.as_deref().ok_or_else(|| {
                        anyhow::anyhow!("native_recovery_line_confirmation_required")
                    })?,
                    confirm_physical_key.as_deref().ok_or_else(|| {
                        anyhow::anyhow!("native_recovery_physical_confirmation_required")
                    })?,
                )
                .await?
            } else {
                recovery::plan(file, &backend.devices)?
            };
            println!("{}", serde_json::to_string_pretty(&plan)?);
        } else {
            println!("{}", serde_json::to_string_pretty(&recovery::inventory()?)?);
        }
        return Ok(()); // No backend initialization, worker sweep or service start.
    }
    if let Some(CliCommand::DjiPrepare {
        usb_device,
        apply,
        expected_generation,
        confirm_usb_device,
    }) = &cli.command
    {
        if *apply {
            let generation = expected_generation
                .clone()
                .ok_or_else(|| anyhow::anyhow!("dji_expected_generation_required"))?;
            let confirm = confirm_usb_device
                .clone()
                .ok_or_else(|| anyhow::anyhow!("dji_explicit_confirmation_required"))?;
            let result =
                hardware::devices::dji::apply(usb_device.clone(), generation, confirm).await?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            if !result.qmi_ready {
                anyhow::bail!("dji_maintenance_unconfirmed_review_receipt");
            }
        } else {
            println!(
                "{}",
                serde_json::to_string_pretty(&hardware::devices::dji::plan(usb_device)?)?
            );
        }
        return Ok(());
    }
    if matches!(&cli.command, Some(CliCommand::InspectModems)) {
        let conn = Arc::new(Connection::system().await?);
        let backend = read_backend_config(get_default_config_path())?;
        let (observations, _) = hardware::cellular::backends::initialize(&backend, conn)
            .await
            .map_err(anyhow::Error::msg)?;
        let mut bindings = observations.discover().await?;
        for binding in &mut bindings {
            binding.sim_iccid = services::system::system_event::mask_identifier(&binding.sim_iccid);
        }
        println!("{}", serde_json::to_string_pretty(&bindings)?);
        return Ok(());
    }
    if let Some(CliCommand::MmImsProfileLease {
        action,
        modem,
        device,
        family,
        apn,
        expected_plan,
    }) = &cli.command
    {
        #[cfg(target_os = "linux")]
        {
            let report = hardware::devices::qcm410::mm_ims_profile_lease::maintain(
                action,
                modem,
                device,
                family,
                apn,
                expected_plan.as_deref(),
            )
            .await
            .map_err(anyhow::Error::msg)?;
            println!("{}", serde_json::to_string(&report)?);
            return Ok(());
        }
        #[cfg(not(target_os = "linux"))]
        anyhow::bail!("MM IMS profile maintenance requires Linux");
    }
    if let Some(CliCommand::DeviceInit {
        write_udev_rule,
        dry_run,
    }) = &cli.command
    {
        return hardware::devices::run_native_bearer_init(
            hardware::devices::detect_device_kind(),
            *write_udev_rule,
            *dry_run,
        )
        .await;
    }
    if let Some(CliCommand::InstallDeviceResources {
        staging_dir,
        activate,
    }) = &cli.command
    {
        let backend = read_backend_config(get_default_config_path())?;
        println!(
            "{}",
            hardware::devices::install_update_resources_for_backend(
                hardware::devices::detect_device_kind(),
                staging_dir,
                *activate,
                backend.mode == hardware::cellular::backends::config::BackendMode::Modemmanager,
            )
        );
        return Ok(());
    }
    if matches!(&cli.command, Some(CliCommand::UeWorker)) {
        return services::ue_worker::run_worker_from_env().await;
    }
    let args = match cli.command {
        Some(CliCommand::Serve(args)) => args,
        None => cli.serve,
        _ => unreachable!(),
    };
    let bind_addr = display_bind_addr(&args.host, args.port);

    let carrier_catalog_path = args
        .carrier_catalog
        .clone()
        .unwrap_or_else(get_default_carrier_catalog_path);
    let carrier_catalog = Arc::new(
        connectivity::modems::ims::vowifi::carrier_catalog::CarrierCatalog::at_path(
            &carrier_catalog_path,
        ),
    );
    match carrier_catalog.release() {
        Ok(carrier_release) if carrier_release.sealed => info!(
            path = ?carrier_catalog_path,
            release_id = %carrier_release.release_id,
            generated_at = %carrier_release.generated_at,
            "Loaded read-only carrier catalog"
        ),
        Ok(carrier_release) => warn!(
            path = ?carrier_catalog_path,
            release_id = %carrier_release.release_id,
            "Carrier catalog is not sealed; IMS profiles remain unavailable until a valid catalog is installed"
        ),
        Err(error) => warn!(
            path = ?carrier_catalog_path,
            error = %error,
            "Carrier catalog is unavailable; install a schema-v7 catalog from the WebUI"
        ),
    }

    let e911 = Arc::new(services::e911::orchestrator::E911Orchestrator::new(
        services::e911::state_store::E911StateStore::default(),
        services::e911::registry::E911ProviderRegistry::default(),
        Arc::new(services::e911::ts43::Ts43Transport::new()),
    ));

    // 创建应用数据库（存储在可执行文件同级目录）
    //
    // This has to come before both the override store and the configuration
    // manager: per-SIM IMS overrides are rows in it, and the configuration's
    // per-line half is read from it at load time.
    let db_path = get_data_db_path();
    let app_db = Arc::new(Database::new(db_path)?);

    // Per-SIM IMS overrides live beside the other per-line records, so a device
    // backup captures them. `SIMADMIN_OVERRIDES_DIR` still selects the file
    // backend for recovery.
    let sim_overrides = Arc::new(
        connectivity::modems::ims::profile_override::SimOverrideStore::resolve(Arc::clone(&app_db)),
    );

    // 初始化配置管理器
    //
    // The main program settings come from the text file; per-line profiles, slot
    // maps, notification and automation records come from the database.
    let config_path = get_default_config_path();
    info!(path = ?config_path, "Loading config");
    let config_manager = Arc::new(
        ConfigManager::try_new(config_path, Arc::clone(&app_db)).map_err(anyhow::Error::msg)?,
    );
    // Validate configuration before altering/restarting a system modem service.
    // This remains MM-specific startup work, not a native backend or a promise
    // that the firmware/NM could not have enabled RF before SimAdmin started.
    let backend_config = config_manager.get_cellular_backend();
    let using_mm =
        backend_config.mode == hardware::cellular::backends::config::BackendMode::Modemmanager;
    if using_mm {
        hardware::cellular::backends::ensure_mm_handover_clear().map_err(anyhow::Error::msg)?;
        ensure_modemmanager_debug_override();
        // Replaces the unconditional systemd Wants=MM dependency. Native mode
        // must never cause systemd/D-Bus to start MM behind its owner gate.
        match std::process::Command::new("systemctl")
            .args(["start", "ModemManager.service"])
            .output()
        {
            Ok(output) if output.status.success() => {}
            _ => warn!("ModemManager startup request failed; MM backend will report unavailable"),
        }
    }
    let dbus_conn = Arc::new(Connection::system().await?);
    let (modem_observations, modem_radio) =
        hardware::cellular::backends::initialize(&backend_config, Arc::clone(&dbus_conn))
            .await
            .map_err(anyhow::Error::msg)?;
    let device_kind = hardware::devices::detect_device_kind();
    info!(?device_kind, "Detected hardware device kind");

    let cell_monitoring_active =
        Arc::new(tokio::sync::Mutex::new(std::collections::HashSet::new()));
    let line_registry = Arc::new(
        services::line_registry::LineRuntimeRegistry::with_config_for_device(
            Arc::clone(&config_manager),
            Arc::clone(&app_db),
            device_kind,
            modem_observations,
        ),
    );
    // Must precede the first discovery pass. A previous process that was killed
    // before `deactivate` ran leaves its data netdev inside a UE namespace, and
    // namespace names are stable per line, so this process re-attaches to the
    // namespace still holding it. The resolver only enumerates the host, so the
    // interface would be invisible and the session would come up as `Assumed`
    // (unverified), which makes SIP fail silently. Nothing owns a netdev yet at
    // this point, so anything found inside a namespace is a leftover.
    if using_mm {
        if hardware::devices::recover_owned_ims_sessions().await {
            platform::netns::reclaim_all_stranded_hardware_links().await;
        } else {
            warn!("Skipping namespace sweep while owned IMS recovery is unverified");
            if hardware::devices::requires_pre_namespace_ims_recovery() {
                // MM/SIM can still be enumerating at boot. Keep EVERY refresh
                // path behind the proof instead of recreating the old namespace
                // and worker, which would itself prevent later retirement.
                line_registry.defer_ims_startup_recovery().await;
            }
        }
    }
    // Native ownership receipts require explicit reconciliation. A global
    // namespace sweep is not proof that an old native resource is ours.

    match line_registry.refresh().await {
        Ok(count) => info!(count, "Discovered modem/SIM lines"),
        Err(error) => warn!(error = %error, "Initial modem/SIM line discovery failed"),
    }
    line_registry
        .sync_trunk_profiles(config_manager.as_ref())
        .await;
    {
        let profile_store = connectivity::modems::ims::vowifi::profile_store::ProfileStore::new(
            Arc::clone(&carrier_catalog),
            Arc::clone(&app_db),
        );
        // Make the catalog rows visible to the live matcher; without this the
        // API would list profiles that never resolve at connect time.
        profile_store.publish();
    }

    let esim_supervisor = Arc::new(EsimSupervisor::new(
        Arc::clone(&config_manager),
        Arc::clone(&app_db),
    ));

    if using_mm {
        let nm_result = ensure_nm_modem_profile().await;
        tracing::info!(result = %nm_result, "NetworkManager modem profile setup completed");
    }

    // 初始化通知发送器
    let notification_sender = Arc::new(NotificationSender::new(
        Arc::clone(&config_manager),
        Arc::clone(&dbus_conn),
        Arc::clone(&app_db),
    ));
    // On-disk diagnostic log. Created before the event bus so published events
    // can be mirrored to the file; the writer task owns the file and drains a
    // bounded queue, so a slow or full disk never blocks a request path.
    let diagnostic_log_sink =
        services::system::diagnostic_log::spawn_diagnostic_logger(Arc::clone(&config_manager));
    let event_bus = Arc::new(
        AppEventBus::new(Arc::clone(&app_db)).with_diagnostic_log(Arc::clone(&diagnostic_log_sink)),
    );
    let system_event_emitter = Arc::new(SystemEventEmitter::new(
        Arc::clone(&notification_sender),
        Arc::clone(&event_bus),
    ));
    let (sms_resync, sms_resync_rx) = services::messaging::sms_listener::sms_resync_channel();
    let ddns_manager = Arc::new(DdnsManager::new());
    {
        let notification_queue_worker = Arc::clone(&notification_sender);
        tokio::spawn(async move {
            notification_queue_worker.run_queue_worker().await;
        });
    }
    services::system::system_event_monitor::spawn_system_event_monitor(
        Arc::clone(&system_event_emitter),
        Arc::clone(&dbus_conn),
    );
    services::system::device_status::spawn_device_status_scheduler(
        Arc::clone(&config_manager),
        Arc::clone(&notification_sender),
        Arc::clone(&app_db),
        Arc::clone(&dbus_conn),
        Arc::clone(&ddns_manager),
    );

    {
        let ddns_manager_clone = Arc::clone(&ddns_manager);
        let config_clone = Arc::clone(&config_manager);
        let notification_clone = Arc::clone(&notification_sender);
        tokio::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_secs(10)).await;
            loop {
                let config = config_clone.get_ddns_config();
                let interval = config.interval_seconds.max(60);
                if config.enabled {
                    if let Err(err) = ddns_manager_clone
                        .sync_now(Arc::clone(&config_clone), Arc::clone(&notification_clone))
                        .await
                    {
                        tracing::warn!(error = %err, "DDNS background sync failed");
                    }
                }
                tokio::time::sleep(tokio::time::Duration::from_secs(interval)).await;
            }
        });
    }

    {
        let config_clone = Arc::clone(&config_manager);
        let notification_clone = Arc::clone(&notification_sender);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(
                    crate::services::system::ota::duration_until_next_update_check(),
                )
                .await;
                let config = config_clone.get_version_update_notifications();
                if config.enabled {
                    if let Err(err) = crate::services::system::ota::check_and_notify_version_update(
                        Arc::clone(&config_clone),
                        Arc::clone(&notification_clone),
                    )
                    .await
                    {
                        tracing::warn!(error = %err, "Version update notification check failed");
                    }
                }
            }
        });
    }

    // 启动 SMS 监听线程。MT 短信会通过 broadcast 桥接到 Asterisk trunk，
    // 由 AppState 就绪后的转发任务负责发布（见 spawn_modem_mt_sms_bridge）。
    let (modem_mt_sms_tx, modem_mt_sms_rx) =
        tokio::sync::broadcast::channel::<platform::db::SmsMessage>(256);
    {
        let conn_clone = Connection::system().await?;
        let db_clone = Arc::clone(&app_db);
        let notification_clone = Arc::clone(&notification_sender);
        let sms_config_clone = Arc::clone(&config_manager);
        let sms_line_registry = Arc::clone(&line_registry);
        let resync_rx = sms_resync_rx;
        let mt_sms_tx = modem_mt_sms_tx;
        tokio::spawn(async move {
            let _ = services::messaging::sms_listener::start_sms_listener(
                conn_clone,
                db_clone,
                notification_clone,
                sms_config_clone,
                sms_line_registry,
                mt_sms_tx,
                resync_rx,
            )
            .await;
        });
    }

    // The per-line CS call monitor is started after AppState is available.

    // Boot-time cellular data is brought up per-line and proxy-isolated by the
    // per-line data supervisor spawned after AppState is built (see below).
    // Data only comes up for lines whose profile has
    // `data_connection_enabled`; proxied traffic is bound to that SIM with
    // SO_BINDTODEVICE.

    // A dedicated supervisor for each line is started after AppState is available.

    system_event_emitter
        .emit_code(
            system_event_codes::SYSTEM_SERVICE_STARTED,
            system_event_severity::INFO,
            system_event_status::SUCCEEDED,
            "simadmin",
            "SimAdmin 服务启动完成",
        )
        .await;

    // CORS 配置：允许前端开发服务器跨域访问
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    // Announced to long-lived responses (the SSE stream) so they can end. An
    // SSE response never completes on its own, and `with_graceful_shutdown`
    // waits for in-flight connections, so without this a single open browser
    // tab holds the drain until the force-exit watchdog fires.
    let (shutdown_controller, shutdown_signal) = platform::shutdown::channel();

    // 创建统一的应用状态
    let app_state = AppState::new(AppStateDependencies {
        shutdown: shutdown_signal,
        modem_radio,
        dbus_conn,
        database: app_db,
        config_manager,
        diagnostic_log_sink: Arc::clone(&diagnostic_log_sink),
        notification_sender,
        system_event_emitter,
        event_bus,
        ddns_manager,
        esim_supervisor: Arc::clone(&esim_supervisor),
        sms_resync,
        line_registry,
        cell_monitoring_active,
        carrier_catalog,
        sim_overrides,
        e911,
    });

    // Explicitly install only the implemented basic inbound voice/text provider.
    // Its descriptor never grants outgoing SDK operations or SIM billing;
    // availability is tied to this manager's actual original hosted pipelines.
    connectivity::app_voice::registry::registry().install(Box::new(
        connectivity::app_voice::providers::jegotrip::message_provider::MessagingProvider::for_accounts(&app_state.app_accounts),
    )).map_err(anyhow::Error::msg)?;

    // Before any account start or notification worker: an exclusive flock beside
    // data.db proves earlier tagged holders exited, so their leases are released
    // (open app calls ended, sending notices uncertain). A held lock means another
    // live SimAdmin owns the database; nothing is recovered or taken over.
    let mut app_owner_lock = get_data_db_path().into_os_string(); app_owner_lock.push(".app-voice-owner.lock");
    match app_state.app_accounts.claim_process_ownership(std::path::Path::new(&app_owner_lock)) {
        Ok(report) => info!(recovered = report.recovered_runs, uncertain = report.uncertain_notifications,
            legacy = report.legacy_unconfirmed_leases, "Application account process ownership claimed"),
        Err(code) => warn!(code, "Application account orphan recovery unavailable"),
    }
    // Private installation context, not user SDK tokens. Only explicit login
    // reads the file or contacts a service; setup/recovery creates no sessions.
    let app_login_path = get_data_db_path().with_file_name("jegotrip-login.json");
    if let Err(code) = app_state.app_logins.initialize(app_login_path) {
        warn!(code, "Application account login unavailable");
    }
    // Kept out of the router's state so session teardown can still run after
    // `serve` returns and the state itself has been consumed.
    let shutdown_registry = Arc::clone(&app_state.line_registry);
    let mut app_notification_worker=connectivity::app_voice::providers::jegotrip::account_notifications::NotificationWorker::spawn(
        app_state.database.clone(),app_state.notification_sender.clone(),app_state.shutdown.clone());
    let account_shutdown={
        let accounts=app_state.app_accounts.clone();let logins=app_state.app_logins.clone();let mut shutdown=app_state.shutdown.clone();
        tokio::spawn(async move {
            shutdown.wait().await;
            // Retire provisioning first so no new receiver can start after the
            // original account teardown. Interrupted business writes stay unknown.
            let _ = tokio::time::timeout(std::time::Duration::from_secs(8),logins.shutdown()).await;
            tokio::time::timeout(std::time::Duration::from_secs(20),accounts.shutdown_all()).await
        })
    };

    api::handlers::spawn_call_monitor(app_state.clone());
    spawn_runtime_event_bridge(app_state.clone());
    spawn_trunk_sms_bridge(app_state.clone());
    spawn_modem_mt_sms_bridge(app_state.clone(), modem_mt_sms_rx);
    if hardware::cellular::backends::active_native().is_some() {
        let mut events = hardware::cellular::backends::events::subscribe();
        let bus = app_state.event_bus.clone();
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(event) => {
                        let _ = bus.publish(
                            "modem.native_observation",
                            Some(&event.line_id),
                            Some("modem"),
                            serde_json::json!(event.hints),
                        );
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                        let _ = bus.publish(
                            "modem.native_observation_gap",
                            None,
                            Some("modem"),
                            serde_json::json!({"dropped":count}),
                        );
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    // Restore only explicitly enabled per-line data and airplane-mode intents.
    {
        let restore_app = app_state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_secs(8)).await;
            for line in restore_app.line_registry.all().await {
                api::handlers::restore_line_runtime_intents(&restore_app, &line).await;
            }
        });
    }

    // Keep the line inventory synchronized with ModemManager hotplug and SIM
    // replacement events. Refresh preserves existing per-line runtime state.
    {
        let refresh_app = app_state.clone();
        tokio::spawn(async move {
            let mut previous_presence = refresh_app
                .line_registry
                .all()
                .await
                .into_iter()
                .map(|line| {
                    let binding = line.binding();
                    (binding.line_id, binding.present)
                })
                .collect::<HashMap<_, _>>();
            let native = hardware::cellular::backends::active_native().is_some();
            let mut events = hardware::cellular::backends::events::subscribe();
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(if native {
                60
            } else {
                10
            }));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = interval.tick() => {},
                    event = events.recv(), if native => match event {
                        Ok(event) if event.hints.registration_changed || event.hints.vendor => {},
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {},
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        _ => continue,
                    },
                }
                if let Err(error) = refresh_app.line_registry.refresh().await {
                    tracing::warn!(error = %error, "Modem/SIM line inventory refresh failed");
                } else {
                    refresh_app
                        .line_registry
                        .sync_trunk_profiles(refresh_app.config_manager.as_ref())
                        .await;
                    let lines = refresh_app.line_registry.all().await;
                    let mut next_presence = HashMap::with_capacity(lines.len());
                    for line in lines {
                        let binding = line.binding();
                        let was_present = previous_presence
                            .get(&binding.line_id)
                            .copied()
                            .unwrap_or(false);
                        next_presence.insert(binding.line_id.clone(), binding.present);
                        if let Some(ticket) = line.cellular_ims.mm_calibration_ticket() {
                            let app = refresh_app.clone();
                            let target = Arc::clone(&line);
                            tokio::spawn(async move {
                                api::handlers::recalibrate_line_mm_binding(&app, &target, ticket)
                                    .await;
                            });
                        }
                        if binding.present == was_present {
                            continue;
                        }
                        let reconcile_app = refresh_app.clone();
                        tokio::spawn(async move {
                            if binding.present {
                                api::handlers::restore_line_runtime_intents(&reconcile_app, &line)
                                    .await;
                            } else {
                                api::handlers::suspend_line_runtime_for_hotplug(
                                    &reconcile_app,
                                    &line,
                                )
                                .await;
                            }
                        });
                    }
                    previous_presence = next_presence;
                }
            }
        });
    }

    // 启动自动化中心后台调度引擎
    services::automation::spawn_automation_scheduler(app_state.clone());
    app_state.app_accounts.start_saved_receivers(app_state.shutdown.clone());
    spawn_line_data_supervisor(app_state.clone());

    // Flush each line's proxied-traffic counters to disk periodically. Counting
    // is in memory for speed; this is what makes the totals survive a restart.
    {
        let traffic_registry = Arc::clone(&app_state.line_registry);
        tokio::spawn(async move {
            let mut ticker =
                tokio::time::interval(tokio::time::Duration::from_secs(LINE_TRAFFIC_FLUSH_SECS));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip the immediate first tick; nothing has been counted yet.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                traffic_registry.flush_data_traffic().await;
            }
        });
    }

    // Phase C: prune both dedup fingerprints and user-visible SMS history each
    // day so long-running installs remain bounded. Both limits are
    // user-configurable via the SMS path policy.
    {
        let cleanup_app = app_state.clone();
        tokio::spawn(async move {
            let db = cleanup_app.database.clone();
            let config_manager = cleanup_app.config_manager.clone();
            let line_registry = cleanup_app.line_registry.clone();
            // Small startup delay so the first sweep doesn't race with boot.
            tokio::time::sleep(tokio::time::Duration::from_secs(60)).await;
            loop {
                let mut line_ids = config_manager
                    .get_line_profiles()
                    .into_iter()
                    .map(|profile| profile.line_id)
                    .filter(|line_id| !line_id.trim().is_empty())
                    .collect::<Vec<_>>();
                for line in line_registry.all().await {
                    line_ids.push(line.binding().line_id);
                }
                line_ids.sort();
                line_ids.dedup();

                for line_id in line_ids {
                    let policy = config_manager.get_line_sms_path_policy(&line_id);
                    let retention_days = policy.dedup_retention_days;
                    match db.cleanup_sms_dedup(&line_id, retention_days) {
                        Ok(deleted) if deleted > 0 => {
                            tracing::info!(
                                line_id,
                                deleted,
                                retention_days,
                                "Pruned expired SMS dedup fingerprints"
                            );
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::warn!(
                                line_id,
                                error = %err,
                                "Failed to prune SMS dedup fingerprints"
                            );
                        }
                    }
                    match db.prune_sms_messages_for_line(&line_id, policy.message_retention_limit) {
                        Ok(deleted) if deleted > 0 => {
                            tracing::info!(
                                line_id,
                                deleted,
                                message_retention_limit = policy.message_retention_limit,
                                "Pruned oldest SMS history rows"
                            );
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::warn!(
                                line_id,
                                error = %err,
                                "Failed to prune SMS history rows"
                            );
                        }
                    }
                }
                tokio::time::sleep(tokio::time::Duration::from_secs(24 * 60 * 60)).await;
            }
        });
    }

    // Build protected routes - 使用统一的 AppState
    // Five-code subscriptions are installed before any line is served, so a
    // virtual line never starts without its identity.
    match app_state
        .database
        .with_conn(|conn| connectivity::modems::ims::virtual_sim::db::install_all(conn))
    {
        Ok((installed, failed)) if installed + failed > 0 => tracing::info!(
            installed,
            failed,
            "five-code virtual SIM profiles loaded"
        ),
        Ok(_) => {}
        Err(code) => tracing::warn!(code, "five-code virtual SIM profiles not loaded"),
    }
    spawn_vowifi_auto_restore(app_state.clone());
    spawn_cellular_ims_auto_restore(app_state.clone());

    let app = build_router(app_state, cors);

    // Start server - 显示版权信息
    info!(
        version = env!("APP_VERSION"),
        branch = env!("GIT_BRANCH"),
        commit = env!("GIT_COMMIT"),
        "SimAdmin - Debian SIM Management Service"
    );
    info!("Copyright © 2026 GitHub 3899 - SimAdmin");

    // 绑定端口，如果被占用则轮询等待（最多 30 秒）
    let listener = bind_with_retry(&args.host, args.port, 30).await?;
    info!(addr = %bind_addr, "Server listening");
    // 使用优雅关闭
    let (ims_cleanup_done, ims_cleanup_wait) = tokio::sync::oneshot::channel();
    axum::serve(listener, app)
        .with_graceful_shutdown(wait_for_shutdown_signal(
            shutdown_controller,
            Arc::clone(&shutdown_registry),
            using_mm,
            ims_cleanup_done,
        ))
        .await?;
    let _ = ims_cleanup_wait.await;
    match account_shutdown.await {
        Ok(Ok(0))=>{},
        Ok(Ok(failed))=>warn!(failed,"Application account shutdown had unconfirmed cleanup results"),
        _=>warn!("Application account shutdown deadline reached; original scopes retired without fabricating release proof"),
    }
    if tokio::time::timeout(std::time::Duration::from_secs(3),app_notification_worker.join()).await.is_err(){
        warn!("Application notification drain deadline reached; outstanding claims remain unconfirmed");
    }
    drop(app_notification_worker);

    // Only reached once the drain completes, which is what the shutdown signal
    // above makes possible. Releasing the data sessions here is what keeps the
    // DATA netdev from being left inside a UE namespace.
    tokio::join!(
        release_data_sessions(&shutdown_registry),
        hardware::devices::shutdown_owned_ims_sessions()
    );

    // Exit explicitly rather than returning. Returning drops the tokio runtime,
    // and that drop blocks until every `spawn_blocking` task has finished --
    // but several of them never finish by design. `spawn_tun_reader` is the
    // clearest: it re-checks its shutdown flag only at the top of its loop and
    // otherwise parks in a blocking `read()` on the IMS TUN fd, so once the
    // flag is set it still waits for a packet that may never arrive.
    //
    // That drop, not the drain, is what historically held the process for the
    // full watchdog on the device: the drain finished in 8ms and the bearers were
    // released 155ms in, after which the log went completely silent until the
    // watchdog called `exit`. Everything that has to outlive the process has
    // already happened by this point, so exiting here is deliberate rather
    // than a shortcut -- and it demotes the watchdog to the backstop it was
    // meant to be.
    info!("Shutdown complete; exiting");
    std::process::exit(0);
}

/// Bridge SIP MESSAGE requests received by each line's Asterisk trunk into the
/// existing SMS sender, and forward VoLTE MT SMS toward the trunk as SIP
/// MESSAGE. Both directions are deliberately independent from the voice event
/// stream so SMS cannot affect call state or media routing.
fn spawn_trunk_sms_bridge(app: AppState) {
    tokio::spawn(async move {
        let mut attached = HashMap::<String, tokio::task::JoinHandle<()>>::new();
        loop {
            for line in app.line_registry.all().await {
                let line_id = line.binding().line_id;
                if attached.contains_key(&line_id) {
                    continue;
                }
                let mut requests = line.trunk.operator_link().subscribe_sms_requests();
                let mut cellular_ims_mt = line.cellular_ims_live.subscribe_mt_sms();
                let app_task = app.clone();
                let attach_id = line_id.clone();
                let handle = tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            maybe = requests.recv() => {
                                match maybe {
                                    Ok(request) => {
                                        let target = if request.to.trim().is_empty() {
                                            request.from.clone()
                                        } else {
                                            request.to.clone()
                                        };
                                        if let Err(error) = crate::api::handlers::send_sms_on_line_from_trunk(
                                            &app_task,
                                            &attach_id,
                                            &target,
                                            &request.body,
                                        )
                                        .await
                                        {
                                            tracing::warn!(line_id = %attach_id, error = %error, "Trunk SIP MESSAGE SMS send failed");
                                        }
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                        tracing::warn!(line_id = %attach_id, skipped, "Trunk SMS receiver lagged");
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                                }
                            }
                            maybe = cellular_ims_mt.recv() => {
                                match maybe {
                                    Ok(sms) => {
                                        crate::api::handlers::publish_sms_to_trunk(&app_task, &sms).await;
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                        tracing::warn!(line_id = %attach_id, skipped, "VoLTE MT SMS receiver lagged");
                                    }
                                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                                }
                            }
                        }
                    }
                });
                attached.insert(line_id, handle);
            }
            attached.retain(|_, handle| !handle.is_finished());
            tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
        }
    });
}

/// Forward ModemManager (CS) MT SMS toward each line's Asterisk trunk as SIP
/// MESSAGE. The listener itself runs before AppState exists, so this task owns
/// the broadcast receiver and publishes once the app state is available.
fn spawn_modem_mt_sms_bridge(
    app: AppState,
    mut rx: tokio::sync::broadcast::Receiver<platform::db::SmsMessage>,
) {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(sms) => crate::api::handlers::publish_sms_to_trunk(&app, &sms).await,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "Modem MT SMS receiver lagged");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

/// Deactivate every DATA bearer before the process exits.
///
/// The device data transport moves its native netdev back out of the UE
/// namespace and releases the retained QMI client. Every other caller is either
/// an API handler or the reconcile path that reacts to a SIM going away, so
/// before this existed a normal `systemctl restart simadmin` never ran it at
/// all: the netdev stayed in the namespace, the next process re-attached to that
/// same namespace, and the data interface was invisible to a resolver that only
/// enumerates the host. See
/// [`crate::platform::netns::reclaim_all_stranded_hardware_links`], which cleans
/// up after the cases this cannot cover (SIGKILL, power loss).
///
/// Bounded, because systemd's `TimeoutStopSec` is the next thing in line and a
/// QMI deactivate can hang on a wedged baseband. Exceeding the bound is not
/// fatal: the startup reclaim recovers whatever is left behind.
async fn release_data_sessions(line_registry: &services::line_registry::LineRuntimeRegistry) {
    const BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

    let lines = line_registry.all().await;
    if lines.is_empty() {
        return;
    }

    let released = tokio::time::timeout(BUDGET, async {
        for line in lines {
            let line_id = line.binding().line_id;
            if line.cellular_data.interface().await.is_none() {
                continue;
            }
            info!(line_id = %line_id, "Releasing DATA bearer for shutdown");
            line.cellular_data.stop().await;
        }
    })
    .await;

    if released.is_err() {
        warn!(
            timeout_s = BUDGET.as_secs(),
            "DATA bearer release did not finish before the shutdown budget; \
             the next start will reclaim any netdev left in a namespace"
        );
    }
}

/// 绑定端口，如果被占用则轮询等待
fn display_bind_addr(host: &str, port: u16) -> String {
    let host = host.trim_matches(|c| c == '[' || c == ']');
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

async fn bind_listener(host: &str, port: u16) -> std::io::Result<tokio::net::TcpListener> {
    let normalized_host = host.trim_matches(|c| c == '[' || c == ']');
    if normalized_host == "::" {
        let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
        socket.set_reuse_address(true)?;
        socket.set_only_v6(false)?;
        socket.bind(&SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port).into())?;
        socket.listen(1024)?;
        socket.set_nonblocking(true)?;
        let listener: std::net::TcpListener = socket.into();
        return tokio::net::TcpListener::from_std(listener);
    }

    tokio::net::TcpListener::bind((normalized_host, port)).await
}

async fn bind_with_retry(
    host: &str,
    port: u16,
    max_retries: u32,
) -> Result<tokio::net::TcpListener> {
    use std::time::Duration;
    let addr = display_bind_addr(host, port);

    for i in 0..max_retries {
        match bind_listener(host, port).await {
            Ok(listener) => return Ok(listener),
            Err(e) => {
                if i == 0 {
                    warn!(addr = %addr, "Port busy, waiting for release...");
                }
                if i + 1 < max_retries {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                } else {
                    return Err(anyhow::anyhow!("Failed to bind to {}: {}", addr, e));
                }
            }
        }
    }
    unreachable!()
}

/// 监听 Ctrl+C 和 SIGTERM 信号，用于优雅关闭
///
/// Firing `controller` is what lets the drain finish at all. Axum waits for
/// in-flight responses, and the SSE stream at `/api/events` never ends on its
/// own, so an open browser tab would otherwise hold the drain until the
/// watchdog below force-exits -- skipping the session teardown that returns
/// DATA netdevs to the host namespace.
async fn wait_for_shutdown_signal(
    controller: platform::shutdown::ShutdownController,
    lines: Arc<services::line_registry::LineRuntimeRegistry>,
    using_mm: bool,
    cleanup_done: tokio::sync::oneshot::Sender<()>,
) {
    use tokio::signal;

    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("Failed to install Ctrl+C signal handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("Failed to install SIGTERM signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    warn!("Shutdown signal received; starting graceful shutdown");
    hardware::devices::begin_ims_shutdown();
    // The protocol cleanup and device drain are one ordered task, independent
    // of the HTTP/SSE drain. Do not race a global bearer stop ahead of the live
    // session's XFRM removal and its runtime profile ownership handoff.
    tokio::spawn(async move {
        if using_mm {
            let cleanup = async {
                for line in lines.all().await {
                    connectivity::modems::ims::cellular_ims::live::cleanup_live_for_shutdown(
                        &line.cellular_ims_live,
                    )
                    .await;
                }
            };
            if tokio::time::timeout(std::time::Duration::from_secs(5), cleanup)
                .await
                .is_err()
            {
                warn!("IMS protocol shutdown exceeded budget; retained device cleanup follows");
            }
        }
        hardware::devices::shutdown_owned_ims_sessions().await;
        let _ = cleanup_done.send(());
    });
    // Before the watchdog, so long-lived responses get the whole window to end.
    controller.trigger();
    std::thread::spawn(|| {
        // Protocol cleanup (5s), bearer draining (5s) and profile cleanup
        // (20s) precede process exit. Keep a margin for the final HTTP drain;
        // interrupted writes still retain their durable ownership record.
        std::thread::sleep(std::time::Duration::from_secs(40));
        eprintln!("SimAdmin graceful shutdown exceeded 40s; forcing process exit");
        std::process::exit(0);
    });
}

/// Assemble the HTTP router: public routes, then the authenticated
/// routes merged in behind `auth_middleware`, then state, CORS and the
/// SPA fallback.
///
/// Extracted from `main` so a test can build the real router. Nothing here
/// is conditional on having booted: given an `AppState` and a `CorsLayer`
/// it returns exactly the router the binary serves.
fn build_router(app_state: AppState, cors: CorsLayer) -> Router {
    let protected_routes = Router::new()
        .merge(api::app_voice::routes())
        .route(
            "/api/events",
            get(api::events::stream_app_events).options(options_handler),
        )
        // ========== 设备信息接口 ==========
        .route(
            "/api/modem/lines/{line_id}/device",
            get(get_device_info).options(options_handler),
        )
        .route(
            "/api/modems",
            get(get_modem_lines_handler)
                .post(get_modem_lines_handler)
                .options(options_handler),
        )
        // ========== SIM 卡接口 ==========
        .route(
            "/api/modem/lines/{line_id}/sim",
            get(get_sim_info).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/sim/cache",
            post(update_sim_cache_handler).options(options_handler),
        )
        // ========== 网络接口 ==========
        .route(
            "/api/modem/lines/{line_id}/network",
            get(get_network_info).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/cells",
            get(get_cells).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/cell-monitor/start",
            post(start_cell_monitor_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/cell-monitor/stop",
            post(stop_cell_monitor_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/radio-mode",
            get(get_radio_mode_handler)
                .post(set_radio_mode_handler)
                .options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/band-lock",
            get(get_band_lock_handler)
                .post(set_band_lock_handler)
                .options(options_handler),
        )
        .route(
            "/api/network/interfaces",
            get(get_network_interfaces_info).options(options_handler),
        )
        .route(
            "/api/network/connection-addresses",
            get(get_network_connection_addresses).options(options_handler),
        )
        .route(
            "/api/device-network/ddns/config",
            get(get_device_ddns_config_handler)
                .post(set_device_ddns_config_handler)
                .options(options_handler),
        )
        .route(
            "/api/device-network/ddns/status",
            get(get_device_ddns_status_handler).options(options_handler),
        )
        .route(
            "/api/device-network/ddns/sync",
            post(sync_device_ddns_handler).options(options_handler),
        )
        .route(
            "/api/device-network/ddns/logs",
            get(get_device_ddns_logs_handler).options(options_handler),
        )
        .route(
            "/api/device-network/ddns/logs/clear",
            post(clear_device_ddns_logs_handler).options(options_handler),
        )
        .route(
            "/api/device-network/wlan/status",
            get(get_device_wlan_status_handler).options(options_handler),
        )
        .route(
            "/api/device-network/wlan/enabled",
            post(set_device_wlan_enabled_handler).options(options_handler),
        )
        .route(
            "/api/device-network/wlan/scan",
            post(scan_device_wlan_handler).options(options_handler),
        )
        .route(
            "/api/device-network/wlan/profiles",
            get(get_device_wlan_profiles_handler).options(options_handler),
        )
        .route(
            "/api/device-network/wlan/forget",
            post(forget_device_wlan_handler).options(options_handler),
        )
        .route(
            "/api/device-network/wlan/connect",
            post(connect_device_wlan_handler).options(options_handler),
        )
        .route(
            "/api/device-network/wlan/disconnect",
            post(disconnect_device_wlan_handler).options(options_handler),
        )
        .route(
            "/api/device-network/wlan/profile",
            post(save_device_wlan_profile_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/network/signal-strength",
            get(get_signal_strength_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/location/cell-info",
            get(get_cell_location_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/network/operators",
            get(get_network_operators).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/network/operators/scan",
            get(scan_network_operators).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/network/register-manual",
            post(register_network_manual).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/network/register-auto",
            post(register_network_auto).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/cell-lock",
            get(get_cell_lock_status_handler)
                .post(set_cell_lock_handler)
                .options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/cell-lock/unlock-all",
            post(unlock_all_cells_handler).options(options_handler),
        )
        // Cellular data, roaming and airplane mode are per-line only. The old global
        // `/api/data` endpoint acted on whichever modem came first while
        // pretending to be device-wide, so it is intentionally gone; use
        // `/api/modem/lines/{line_id}/data` and `/api/modem/line-controls`.
        .route(
            "/api/modem/lines/{line_id}/data",
            get(get_line_data_connection_handler)
                .post(set_line_data_connection_handler)
                .options(options_handler),
        )
        // Roaming and airplane mode are per-line only. The old global
        // `/api/roaming` and `/api/airplane-mode` endpoints acted on whichever
        // modem came first while pretending to be device-wide, so they are gone;
        // use `/api/modem/lines/{line_id}/roaming` and
        // `/api/modem/lines/{line_id}/airplane-mode` instead, and read state
        // from `/api/modem/line-controls`.
        .route(
            "/api/modem/line-controls",
            get(get_line_network_controls_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/native/ims/status",
            get(api::native_ims_observation::status).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/native/ims/probe",
            post(api::native_ims_observation::probe).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/native/quectel/diagnostics",
            get(api::native_controls::quectel_diagnostics).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/native/quectel/plan",
            post(api::native_controls::quectel_plan).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/native/quectel/apply",
            post(api::native_controls::quectel_apply).options(options_handler),
        )
        .route(
            "/api/modem/backend",
            get(get_modem_backend_status_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/data/config",
            post(set_line_data_proxy_config_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/data/traffic/reset",
            post(reset_line_data_traffic_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/roaming",
            post(set_line_roaming_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/airplane-mode",
            post(set_line_airplane_mode_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/baseband/restart",
            post(restart_line_baseband_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/baseband/restart/status",
            get(get_line_baseband_restart_status_handler).options(options_handler),
        )
        // ========== eSIM 管理 ==========
        .route(
            "/api/modem/lines/{line_id}/esim-control",
            get(get_line_esim_control_handler)
                .post(set_line_esim_control_handler)
                .options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/esim-reader",
            get(get_line_esim_reader_handler)
                .post(set_line_esim_reader_handler)
                .options(options_handler),
        )
        .route(
            "/api/esim/config",
            get(get_esim_config_handler)
                .post(set_esim_config_handler)
                .options(options_handler),
        )
        .route(
            "/api/esim/lpac/status",
            get(get_esim_lpac_status_handler).options(options_handler),
        )
        .route(
            "/api/esim/lpac/repair",
            post(repair_esim_lpac_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/esim/euicc",
            get(get_esim_euicc_handler).options(options_handler),
        )
        .route(
            "/api/esim/profiles/cache",
            get(get_cached_esim_profiles_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/esim/profiles",
            get(get_esim_profiles_handler)
                .post(download_esim_profile_handler)
                .options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/esim/profiles/{iccid}/enable",
            post(enable_esim_profile_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/esim/profiles/{iccid}/rename",
            post(rename_esim_profile_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/esim/profiles/{iccid}",
            delete(delete_esim_profile_handler).options(options_handler),
        )
        // ========== 电话功能接口 ==========
        .route(
            "/api/modem/lines/{line_id}/calls",
            get(get_line_calls_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/dial",
            post(dial_line_call_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/hangup",
            post(hangup_line_call_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/hangup-all",
            post(hangup_all_line_calls_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/answer",
            post(answer_line_call_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/dtmf",
            post(send_line_call_dtmf_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/settings",
            get(get_line_call_settings_handler)
                .post(set_line_call_settings_handler)
                .options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/volume",
            get(get_line_call_volume_handler)
                .post(set_line_call_volume_handler)
                .options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/forwarding",
            get(get_line_call_forwarding_handler)
                .post(set_line_call_forwarding_handler)
                .options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/ims/status",
            get(get_line_ims_status_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/profile",
            get(get_effective_ims_profile_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/supplementary",
            get(get_ims_supplementary_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/voicemail/call",
            post(place_voicemail_call_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/ut/{document}",
            get(get_ims_ut_document_handler)
                .put(put_ims_ut_document_handler)
                .options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/override",
            get(get_ims_override_handler)
                .patch(patch_ims_override_handler)
                .delete(delete_ims_override_handler)
                .options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/override/validate",
            post(validate_ims_override_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/e911/capability",
            get(get_e911_capability_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/e911/status",
            get(get_e911_status_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/e911/query",
            post(post_e911_query_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/e911/operations",
            post(create_e911_operation_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/e911/operations/{operation_id}",
            get(get_e911_operation_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/e911/operations/{operation_id}/launch",
            get(launch_e911_operation_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/e911/operations/{operation_id}/callback",
            post(callback_e911_operation_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/e911/operations/{operation_id}/cancel",
            post(cancel_e911_operation_handler).options(options_handler),
        )
        .route(
            "/api/ims/lines/{line_id}/e911/address",
            get(get_e911_address_handler)
                .put(put_e911_address_handler)
                .delete(delete_e911_address_handler)
                .options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/history",
            get(get_line_call_history_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/history/{id}",
            delete(delete_line_call_history_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/calls/history/clear",
            post(clear_line_call_history_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/lines/{line_id}/status",
            get(get_vowifi_status_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/lines/{line_id}/diagnostics",
            get(get_vowifi_diagnostics_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/profiles",
            get(get_vowifi_profiles_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/carrier-profiles",
            get(list_vowifi_carrier_profiles_handler)
                .put(upsert_vowifi_carrier_profile_handler)
                .options(options_handler),
        )
        .route(
            "/api/ims/virtual-sim",
            get(get_virtual_sim_profiles_handler)
                .post(create_virtual_sim_profile_handler)
                .options(options_handler),
        )
        .route(
            "/api/ims/virtual-sim/{line_id}",
            get(get_virtual_sim_detail_handler)
                .delete(delete_virtual_sim_profile_handler)
                .options(options_handler),
        )
        .route(
            "/api/non-3gpp/providers/app_voice/credential-contract",
            get(get_jegotrip_credential_contract_handler).options(options_handler),
        )
        .route(
            "/api/non-3gpp/providers",
            get(get_non_3gpp_providers_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/carrier-profiles/{profile_id}",
            delete(delete_vowifi_carrier_profile_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/carrier-profiles/{profile_id}/icon",
            get(get_vowifi_carrier_profile_icon_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/carrier-profiles/detail/{origin}/{profile_id}",
            get(get_vowifi_carrier_profile_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/carrier-catalog/status",
            get(get_carrier_catalog_status_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/carrier-catalog/assets",
            get(get_carrier_catalog_assets_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/carrier-catalog/install",
            post(install_carrier_catalog_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/carrier-profiles/resolve",
            get(resolve_vowifi_carrier_profile_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/lines",
            get(get_vowifi_lines_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/lines/{line_id}",
            get(get_vowifi_line_handler)
                .post(set_vowifi_line_config_handler)
                .options(options_handler),
        )
        .route(
            "/api/vowifi/lines/{line_id}/connection",
            post(set_vowifi_line_connection_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/lines/{line_id}/events",
            get(get_vowifi_events_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/lines/{line_id}/soak",
            get(get_vowifi_soak_runs_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/lines/{line_id}/sms/delivery",
            get(get_vowifi_sms_deliveries_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/lines/{line_id}/sms/delivery/{message_id}",
            get(get_vowifi_sms_delivery_handler).options(options_handler),
        )
        .route(
            "/api/vowifi/lines/{line_id}/esim-restore/status",
            get(get_vowifi_esim_restore_handler).options(options_handler),
        )
        .route(
            "/api/cellular-ims/lines",
            get(get_cellular_ims_lines_handler).options(options_handler),
        )
        .route(
            "/api/cellular-ims/lines/{line_id}",
            get(get_cellular_ims_line_handler).options(options_handler),
        )
        .route(
            "/api/cellular-ims/lines/{line_id}/profile-selection",
            get(get_cellular_ims_profile_selection_handler)
                .put(set_cellular_ims_profile_selection_handler)
                .options(options_handler),
        )
        .route(
            "/api/cellular-ims/lines/{line_id}/connection",
            post(set_cellular_ims_line_connection_handler).options(options_handler),
        )
        .route(
            "/api/cellular-ims/lines/{line_id}/retry",
            post(retry_cellular_ims_line_handler).options(options_handler),
        )
        // Legacy routes remain exact aliases, including their response schema.
        // Persisted/serialized keys are migrated separately from type names.
        .route(
            "/api/volte/lines",
            get(get_cellular_ims_lines_handler).options(options_handler),
        )
        .route(
            "/api/volte/lines/{line_id}",
            get(get_cellular_ims_line_handler).options(options_handler),
        )
        .route(
            "/api/volte/lines/{line_id}/profile-selection",
            get(get_cellular_ims_profile_selection_handler)
                .put(set_cellular_ims_profile_selection_handler)
                .options(options_handler),
        )
        .route(
            "/api/volte/lines/{line_id}/connection",
            post(set_cellular_ims_line_connection_handler).options(options_handler),
        )
        .route(
            "/api/volte/lines/{line_id}/retry",
            post(retry_cellular_ims_line_handler).options(options_handler),
        )
        .route(
            "/api/sim/slots",
            get(get_standalone_sim_slots_handler)
                .post(set_standalone_sim_slots_handler)
                .options(options_handler),
        )
        .route(
            "/api/sim/readers",
            get(get_pcsc_readers_handler).options(options_handler),
        )
        .route(
            "/api/trunk/lines",
            get(get_trunk_lines_handler).options(options_handler),
        )
        .route(
            "/api/trunk/lines/{line_id}",
            get(get_line_trunk_handler)
                .post(set_line_trunk_handler)
                .options(options_handler),
        )
        .route(
            "/api/trunk/lines/{line_id}/enabled",
            post(set_line_trunk_enabled_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/cellular-ims/call/status",
            get(get_cellular_ims_call_status_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/volte/call/status",
            get(get_cellular_ims_call_status_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/voice/path-policy",
            get(get_voice_path_policy_handler)
                .post(set_voice_path_policy_handler)
                .options(options_handler),
        )
        // Which access legs may hold an IMS *registration*. Deliberately a
        // separate endpoint from voice/path-policy above, which orders
        // originating calls over legs that are already registered.
        .route(
            "/api/modem/lines/{line_id}/ims/access-preference",
            get(get_ims_access_preference_handler)
                .post(set_ims_access_preference_handler)
                .options(options_handler),
        )
        .route(
            "/api/web-call/capabilities",
            get(get_web_call_capabilities_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/sms/path-policy",
            get(get_sms_path_policy_handler)
                .post(set_sms_path_policy_handler)
                .options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/vilte/control",
            get(get_vilte_control_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/vilte/config",
            post(set_vilte_config_handler).options(options_handler),
        )
        // ========== 短信功能接口 ==========
        .route(
            "/api/modem/lines/{line_id}/ussd",
            post(start_ussd_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/ussd/{session_id}/continue",
            post(continue_ussd_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/ussd/{session_id}/cancel",
            post(cancel_ussd_handler).options(options_handler),
        )
        .route(
            "/api/modem/lines/{line_id}/sms/send",
            post(send_sms_handler).options(options_handler),
        )
        .route(
            "/api/sms/channels",
            get(get_sms_channels_handler).options(options_handler),
        )
        .route(
            "/api/sms/list",
            get(get_sms_list_handler).options(options_handler),
        )
        .route(
            "/api/sms/conversation",
            get(get_sms_conversation_handler).options(options_handler),
        )
        .route(
            "/api/sms/stats",
            get(get_sms_stats_handler).options(options_handler),
        )
        .route(
            "/api/sms/batch-delete",
            post(delete_sms_batch_handler).options(options_handler),
        )
        .route(
            "/api/sms/conversation/{phone_number}",
            axum::routing::delete(delete_sms_conversation_handler).options(options_handler),
        )
        .route(
            "/api/sms/message/{id}",
            axum::routing::delete(delete_sms_message_handler).options(options_handler),
        )
        .route(
            "/api/sms/clear",
            post(clear_sms_handler).options(options_handler),
        )
        // ========== 语音通话接口 (VoWiFi) ==========
        .route(
            "/api/vowifi/lines/{line_id}/voice/call",
            post(place_call_handler).options(options_handler),
        )
        // ========== 系统接口 ==========
        .route("/api/stats", get(get_system_stats).options(options_handler))
        .route("/api/stats/cpu", get(get_cpu_info).options(options_handler))
        .route(
            "/api/connectivity",
            get(get_connectivity_check).options(options_handler),
        )
        .route(
            "/api/system/reboot",
            post(system_reboot).options(options_handler),
        )
        .route(
            "/api/service/restart",
            post(restart_service_handler).options(options_handler),
        )
        .route(
            "/api/service/modem-manager/restart",
            post(restart_modem_manager_handler).options(options_handler),
        )
        .route(
            "/api/settings/github-download-proxy",
            get(get_github_download_proxy_handler)
                .post(set_github_download_proxy_handler)
                .options(options_handler),
        )
        // ========== 诊断日志接口 ==========
        .route(
            "/api/settings/diagnostic-log",
            get(get_diagnostic_log_handler)
                .post(set_diagnostic_log_handler)
                .options(options_handler),
        )
        .route(
            "/api/settings/diagnostic-log/download",
            get(download_diagnostic_log_handler).options(options_handler),
        )
        // ========== 通知配置接口 ==========
        .route(
            "/api/notifications/config",
            get(get_notification_config_handler)
                .post(set_notification_config_handler)
                .options(options_handler),
        )
        .route(
            "/api/notifications/test/{channel}",
            post(test_notification_channel_handler).options(options_handler),
        )
        // ========== OTA 更新接口 ==========
        .route(
            "/api/notifications/logs",
            get(get_notification_logs_handler).options(options_handler),
        )
        .route(
            "/api/notifications/logs/clear",
            post(clear_notification_logs_handler).options(options_handler),
        )
        .route(
            "/api/notifications/queue",
            get(get_notification_queue_handler).options(options_handler),
        )
        .route(
            "/api/notifications/queue/retry-all",
            post(retry_all_notification_queue_handler).options(options_handler),
        )
        .route(
            "/api/notifications/queue/clear",
            post(clear_notification_queue_handler).options(options_handler),
        )
        .route(
            "/api/notifications/queue/{id}",
            delete(delete_notification_queue_item_handler).options(options_handler),
        )
        .route(
            "/api/notifications/queue/{id}/retry",
            post(retry_notification_queue_item_handler).options(options_handler),
        )
        // ========== 自动化中心接口 ==========
        .route("/api/automation/scripts", get(get_automation_scripts_handler).options(options_handler))
        .route(
            "/api/automation/config",
            get(get_automation_config_handler)
                .post(set_automation_config_handler)
                .options(options_handler),
        )
        .route(
            "/api/automation/logs",
            get(get_automation_logs_handler).options(options_handler),
        )
        .route(
            "/api/automation/logs/clear",
            post(clear_automation_logs_handler).options(options_handler),
        )
        .route(
            "/api/automation/test/{task_id}",
            post(test_automation_task_handler).options(options_handler),
        )
        .route(
            "/api/ota/status",
            get(get_ota_status_handler).options(options_handler),
        )
        .route(
            "/api/ota/upload",
            post(upload_ota_handler)
                .options(options_handler)
                .layer(DefaultBodyLimit::max(50 * 1024 * 1024)),
        )
        .route(
            "/api/ota/latest-release",
            post(get_latest_ota_release_handler).options(options_handler),
        )
        .route(
            "/api/ota/online-prepare",
            post(prepare_online_ota_handler).options(options_handler),
        )
        .route(
            "/api/ota/apply",
            post(apply_ota_handler).options(options_handler),
        )
        .route(
            "/api/ota/cancel",
            post(cancel_ota_handler).options(options_handler),
        )
        .route(
            "/api/auth/password",
            post(api::auth::change_password).options(options_handler),
        )
        .route(
            "/api/auth/settings",
            get(api::auth::get_settings)
                .post(api::auth::set_settings)
                .options(options_handler),
        )
        .route_layer(middleware::from_fn_with_state(
            app_state.clone(),
            api::auth::auth_middleware,
        ));

    let app = Router::new()
        .route("/api/health", get(health_check).options(options_handler))
        .route(
            "/api/auth/status",
            get(api::auth::status).options(options_handler),
        )
        .route(
            "/api/auth/setup",
            post(api::auth::setup).options(options_handler),
        )
        .route(
            "/api/auth/login",
            post(api::auth::login).options(options_handler),
        )
        .route(
            "/api/auth/logout",
            post(api::auth::logout).options(options_handler),
        )
        .merge(protected_routes)
        .with_state(app_state)
        .layer(cors)
        .fallback(spa_fallback);

    app
}

/// HTTP-level tests against the real router.
///
/// These need an `AppState`, which needs a D-Bus connection. `Connection::system`
/// honours `DBUS_SYSTEM_BUS_ADDRESS`, so a session bus can stand in:
///
/// ```text
/// dbus-run-session -- env DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" \
///   cargo test --bin simadmin http_router
/// ```
///
/// Without a bus every test here skips rather than fails: a plain `cargo test`
/// must stay green on a machine with no D-Bus, and CI does not run these.
#[cfg(test)]
mod http_router_tests {
    use super::*;
    use hardware::cellular::{
        bindings::ModemBinding,
        radio::{ModemRadioControl, RadioError, RadioState},
    };
    use hardware::devices::transport::TransportFuture;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    include!("api/app_voice_http_tests.rs");

    /// Radio-only fixture. No modem, worker process, netns, call or packet is
    /// created by a command; failures/ordering can be exercised deterministically.
    struct TestRadio {
        observation: std::sync::Mutex<Result<RadioState, RadioError>>,
        commands: std::sync::Mutex<Vec<bool>>,
        block_next: AtomicBool,
        fail_apply: AtomicBool,
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    impl TestRadio {
        fn new(observation: Result<RadioState, RadioError>) -> Self {
            Self {
                observation: std::sync::Mutex::new(observation),
                commands: std::sync::Mutex::new(Vec::new()),
                block_next: AtomicBool::new(false),
                fail_apply: AtomicBool::new(false),
                entered: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
            }
        }

        fn commands(&self) -> Vec<bool> {
            self.commands.lock().unwrap().clone()
        }
    }

    impl ModemRadioControl for TestRadio {
        fn observe<'a>(
            &'a self,
            _binding: &'a ModemBinding,
        ) -> TransportFuture<'a, Result<RadioState, RadioError>> {
            Box::pin(async move { self.observation.lock().unwrap().clone() })
        }

        fn set_airplane_mode<'a>(
            &'a self,
            _binding: &'a ModemBinding,
            enabled: bool,
        ) -> TransportFuture<'a, Result<(), RadioError>> {
            Box::pin(async move {
                self.commands.lock().unwrap().push(enabled);
                if self.block_next.swap(false, Ordering::SeqCst) {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                if self.fail_apply.load(Ordering::SeqCst) {
                    return Err(RadioError::Failed("test_radio_apply_failed".into()));
                }
                *self.observation.lock().unwrap() = Ok(if enabled {
                    RadioState::Off
                } else {
                    RadioState::On
                });
                Ok(())
            })
        }
    }

    fn radio_test_binding(tag: u64, present: bool) -> ModemBinding {
        ModemBinding {
            line_id: format!("line-{tag:032x}"),
            hardware_key: format!("test-radio-control-{tag}"),
            line_kind: "baseband".into(),
            present,
            uim_slot: 1,
            // Deliberately no MM or QMI selector; never touch a real modem.
            ..Default::default()
        }
    }

    /// Distinct temp paths per test; several of these run in one process.
    fn temp_path(tag: &str, extension: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "simadmin-router-{tag}-{}-{nonce}-{seq}.{extension}",
            std::process::id()
        ))
    }

    /// Warn once, so a skipped run says why instead of looking like a pass.
    fn note_missing_bus(error: &dyn std::fmt::Display) {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            eprintln!(
                "skipping http_router_tests: no system D-Bus ({error}). \
                 Run under `dbus-run-session` with DBUS_SYSTEM_BUS_ADDRESS set."
            );
        }
    }

    /// Files backing one test's state, removed on drop.
    ///
    /// `config_manager` is kept so a test can register a line without hardware:
    /// `reconcile_line_profiles` creates a config entry, and the profile-selection
    /// handler accepts a line that exists in config even when no modem is bound.
    struct TempState {
        router: Router,
        app: AppState,
        config_manager: Arc<ConfigManager>,
        paths: Vec<PathBuf>,
    }

    impl Drop for TempState {
        fn drop(&mut self) {
            for path in &self.paths {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    /// Build the real router over throwaway storage, or `None` with no bus.
    ///
    /// The default fixture uses the same MM adapters as main, on a private bus.
    async fn build_test_router() -> Option<TempState> {
        build_test_router_with_radio(None).await
    }

    /// Explicit radio injection is only for control tests; the router, config,
    /// authentication and remaining dependencies remain real.
    async fn build_test_router_with_radio(
        radio: Option<Arc<dyn hardware::cellular::radio::ModemRadioControl>>,
    ) -> Option<TempState> {
        build_test_router_with_observations(radio, None).await
    }

    async fn build_test_router_with_observations(
        radio: Option<Arc<dyn hardware::cellular::radio::ModemRadioControl>>,
        observations: Option<Arc<dyn hardware::cellular::observations::ModemObservationProvider>>,
    ) -> Option<TempState> {
        let dbus_conn = match zbus::Connection::system().await {
            Ok(connection) => Arc::new(connection),
            Err(error) => {
                note_missing_bus(&error);
                return None;
            }
        };

        let db_path = temp_path("db", "db");
        let config_path = temp_path("config", "yaml");
        let catalog_path = temp_path("catalog", "sqlite3");
        let paths = vec![db_path.clone(), config_path.clone(), catalog_path.clone()];

        let app_db = Arc::new(Database::new(db_path).expect("create test database"));
        let sim_overrides = Arc::new(
            connectivity::modems::ims::profile_override::SimOverrideStore::resolve(Arc::clone(
                &app_db,
            )),
        );
        let config_manager = Arc::new(
            ConfigManager::try_new(config_path, Arc::clone(&app_db))
                .expect("create test config manager"),
        );
        let config_manager_for_test = Arc::clone(&config_manager);
        let carrier_catalog = Arc::new(
            connectivity::modems::ims::vowifi::carrier_catalog::CarrierCatalog::at_path(
                &catalog_path,
            ),
        );
        let cell_monitoring_active =
            Arc::new(tokio::sync::Mutex::new(std::collections::HashSet::new()));
        let line_registry = Arc::new(services::line_registry::LineRuntimeRegistry::with_config(
            Arc::clone(&config_manager),
            Arc::clone(&app_db),
            observations.unwrap_or_else(|| Arc::new(
                hardware::cellular::mm_observations::ModemManagerObservations::new(Arc::clone(
                    &dbus_conn,
                )),
            )),
        ));
        let esim_supervisor = Arc::new(EsimSupervisor::new(
            Arc::clone(&config_manager),
            Arc::clone(&app_db),
        ));
        let notification_sender = Arc::new(NotificationSender::new(
            Arc::clone(&config_manager),
            Arc::clone(&dbus_conn),
            Arc::clone(&app_db),
        ));
        let diagnostic_log_sink =
            services::system::diagnostic_log::spawn_diagnostic_logger(Arc::clone(&config_manager));
        let event_bus = Arc::new(
            AppEventBus::new(Arc::clone(&app_db))
                .with_diagnostic_log(Arc::clone(&diagnostic_log_sink)),
        );
        let system_event_emitter = Arc::new(SystemEventEmitter::new(
            Arc::clone(&notification_sender),
            Arc::clone(&event_bus),
        ));
        let (sms_resync, _sms_resync_rx) = services::messaging::sms_listener::sms_resync_channel();
        let ddns_manager = Arc::new(DdnsManager::new());
        let e911 = Arc::new(services::e911::orchestrator::E911Orchestrator::new(
            services::e911::state_store::E911StateStore::default(),
            services::e911::registry::E911ProviderRegistry::default(),
            Arc::new(services::e911::ts43::Ts43Transport::new()),
        ));
        let (_shutdown_controller, shutdown_signal) = platform::shutdown::channel();
        let modem_radio = radio.unwrap_or_else(|| {
            Arc::new(hardware::cellular::mm_radio::ModemManagerRadio::new(
                Arc::clone(&dbus_conn),
            ))
        });

        let app_state = AppState::new(AppStateDependencies {
            shutdown: shutdown_signal,
            modem_radio,
            dbus_conn,
            database: app_db,
            config_manager,
            diagnostic_log_sink,
            notification_sender,
            system_event_emitter,
            event_bus,
            ddns_manager,
            esim_supervisor,
            sms_resync,
            line_registry,
            cell_monitoring_active,
            carrier_catalog,
            sim_overrides,
            e911,
        });

        let cors = CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any);

        Some(TempState {
            router: build_router(app_state.clone(), cors),
            app: app_state,
            config_manager: config_manager_for_test,
            paths,
        })
    }

    /// Serve the router on an ephemeral port for the duration of one test.
    ///
    /// A real socket rather than `tower::ServiceExt::oneshot`: `tower` is only a
    /// transitive dependency, and going over TCP also covers `axum::serve` and
    /// the layers outside the router, which is the point of an integration test.
    struct Served {
        base: String,
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for Served {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    async fn serve(router: Router) -> Served {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let address = listener.local_addr().expect("listener address");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Served {
            base: format!("http://{address}"),
            handle,
        }
    }

    /// One request, returning status, headers and body.
    async fn send(
        served: &Served,
        method: reqwest::Method,
        path: &str,
    ) -> (StatusCode, reqwest::header::HeaderMap, String) {
        let client = crate::platform::dns::http_client_builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(10))
            // A redirect would hide which status the router actually chose.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build client");
        let response = client
            .request(method, format!("{}{path}", served.base))
            .send()
            .await
            .expect("router must answer");
        let status = StatusCode::from_u16(response.status().as_u16()).expect("valid status");
        let headers = response.headers().clone();
        let body = response.text().await.unwrap_or_default();
        (status, headers, body)
    }

    /// POST a JSON body, optionally replaying a session cookie.
    ///
    /// The cookie is carried by hand rather than with `reqwest`'s cookie store,
    /// which needs the `cookies` feature that this crate does not enable.
    async fn post_json(
        served: &Served,
        path: &str,
        body: serde_json::Value,
        cookie: Option<&str>,
    ) -> (StatusCode, reqwest::header::HeaderMap, String) {
        let client = crate::platform::dns::http_client_builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build client");
        let mut request = client.post(format!("{}{path}", served.base)).json(&body);
        if let Some(cookie) = cookie {
            request = request.header(reqwest::header::COOKIE, cookie);
        }
        let response = request.send().await.expect("router must answer");
        let status = StatusCode::from_u16(response.status().as_u16()).expect("valid status");
        let headers = response.headers().clone();
        let text = response.text().await.unwrap_or_default();
        (status, headers, text)
    }

    /// PUT a JSON body with a session cookie.
    async fn put_json(
        served: &Served,
        path: &str,
        body: serde_json::Value,
        cookie: &str,
    ) -> (StatusCode, String) {
        let client = crate::platform::dns::http_client_builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build client");
        let response = client
            .put(format!("{}{path}", served.base))
            .header(reqwest::header::COOKIE, cookie)
            .json(&body)
            .send()
            .await
            .expect("router must answer");
        let status = StatusCode::from_u16(response.status().as_u16()).expect("valid status");
        let text = response.text().await.unwrap_or_default();
        (status, text)
    }

    /// GET with a session cookie.
    async fn get_with_cookie(served: &Served, path: &str, cookie: &str) -> (StatusCode, String) {
        let client = crate::platform::dns::http_client_builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build client");
        let response = client
            .get(format!("{}{path}", served.base))
            .header(reqwest::header::COOKIE, cookie)
            .send()
            .await
            .expect("router must answer");
        let status = StatusCode::from_u16(response.status().as_u16()).expect("valid status");
        let text = response.text().await.unwrap_or_default();
        (status, text)
    }

    /// Set the admin password on a fresh install and return the session cookie.
    ///
    /// A fresh database has no admin configured, which is why the protected
    /// routes answer 401 with "管理员密码尚未设置" until this runs.
    async fn authenticate(served: &Served) -> String {
        let password = "test-only-password-ck2fF9";
        let (status, headers, body) = post_json(
            served,
            "/api/auth/setup",
            serde_json::json!({ "password": password }),
            None,
        )
        .await;
        assert!(
            status.is_success(),
            "setup must succeed on a fresh database, got {status}: {body}"
        );

        // Setup already returns a session; prove login issues one too, since
        // that is the path a returning operator takes.
        let (status, headers_login, body) = post_json(
            served,
            "/api/auth/login",
            serde_json::json!({ "password": password }),
            None,
        )
        .await;
        assert!(
            status.is_success(),
            "login must succeed with the password just set, got {status}: {body}"
        );

        let cookie = headers_login
            .get(reqwest::header::SET_COOKIE)
            .or_else(|| headers.get(reqwest::header::SET_COOKIE))
            .and_then(|value| value.to_str().ok())
            .map(|value| value.split(';').next().unwrap_or(value).to_string())
            .expect("login must set a session cookie");
        assert!(
            cookie.starts_with("simadmin_session="),
            "unexpected session cookie: {cookie}"
        );
        cookie
    }

    /// The whole auth gate end to end: a fresh install refuses, setup and login
    /// issue a session, and that session opens the protected routes.
    ///
    /// This is what makes the harness useful beyond smoke tests -- every
    /// authenticated endpoint test can now start from `authenticate`.
    #[tokio::test]
    async fn a_session_from_login_opens_the_protected_routes() {
        let Some(state) = build_test_router().await else {
            return;
        };
        let served = serve(state.router.clone()).await;

        let (status, _headers, body) = send(&served, reqwest::Method::GET, "/api/modems").await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "a fresh install must refuse first: {body}"
        );

        let cookie = authenticate(&served).await;

        let (status, body) = get_with_cookie(&served, "/api/modems", &cookie).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the session must open a protected route, got {status}: {body}"
        );

        // A wrong cookie must still be refused, or the check above would pass
        // for any string at all.
        let (status, body) =
            get_with_cookie(&served, "/api/modems", "simadmin_session=not-a-real-token").await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "a forged session must be refused, got {status}: {body}"
        );
    }

    /// Real HTTP alias and authentication checks on a private D-Bus. CI sets
    /// DBUS_SYSTEM_BUS_ADDRESS to that private bus; it must not silently skip.
    #[tokio::test]
    async fn cellular_ims_route_aliases_keep_auth_and_response_contract() {
        let state = build_test_router()
            .await
            .expect("run with a private DBUS_SYSTEM_BUS_ADDRESS; no hardware is required");
        let served = serve(state.router.clone()).await;
        let unknown = format!("line-{:032x}", 0xdeadbeefu64);
        let root = format!("/api/volte/lines/{unknown}");
        let selection = serde_json::json!({
            "attempts": [
                {"source": "database"},
                {"source": "carrier_catalog"},
                {"source": "derived"}
            ]
        });
        let cases = [
            (
                reqwest::Method::GET,
                "/api/volte/lines".to_string(),
                serde_json::json!({}),
            ),
            (reqwest::Method::GET, root.clone(), serde_json::json!({})),
            (
                reqwest::Method::GET,
                format!("{root}/profile-selection"),
                serde_json::json!({}),
            ),
            (
                reqwest::Method::PUT,
                format!("{root}/profile-selection"),
                selection,
            ),
            (
                reqwest::Method::POST,
                format!("{root}/connection"),
                serde_json::json!({"enabled": false}),
            ),
            (
                reqwest::Method::POST,
                format!("{root}/retry"),
                serde_json::json!({}),
            ),
            (
                reqwest::Method::GET,
                format!("/api/modem/lines/{unknown}/volte/call/status"),
                serde_json::json!({}),
            ),
        ];
        // Verify every new endpoint is protected, not merely reachable.
        for (method, legacy, _) in &cases {
            let canonical = legacy.replace("/volte/", "/cellular-ims/");
            let (status, _, body) = send(&served, method.clone(), &canonical).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{canonical}: {body}");
        }
        let cookie = authenticate(&served).await;
        for (method, legacy, payload) in cases {
            let canonical = legacy.replace("/volte/", "/cellular-ims/");
            let mut responses = Vec::new();
            for path in [&legacy, &canonical] {
                let (status, body) = if method == reqwest::Method::GET {
                    get_with_cookie(&served, path, &cookie).await
                } else if method == reqwest::Method::PUT {
                    put_json(&served, path, payload.clone(), &cookie).await
                } else {
                    let (status, _, body) =
                        post_json(&served, path, payload.clone(), Some(&cookie)).await;
                    (status, body)
                };
                let json: serde_json::Value = serde_json::from_str(&body)
                    .unwrap_or_else(|_| panic!("missing JSON route {path}: {status} {body}"));
                responses.push((status, json));
            }
            assert_eq!(
                responses[0], responses[1],
                "{method} {canonical} differs from {legacy}"
            );
        }
    }

    #[tokio::test]
    async fn retired_family_override_routes_cannot_modify_any_line() {
        let state = build_test_router()
            .await
            .expect("run with a private DBUS_SYSTEM_BUS_ADDRESS; no hardware is required");
        let served = serve(state.router.clone()).await;
        let line_id = format!("line-{:032x}", 0xfa1111u64);
        state
            .config_manager
            .reconcile_line_profiles(&[line_id.clone()])
            .unwrap();
        let before = serde_json::to_value(state.config_manager.get_line_profile(&line_id)).unwrap();
        let cookie = authenticate(&served).await;
        for root in ["cellular-ims", "volte"] {
            let path = format!("/api/{root}/lines/{line_id}/ip-families");
            for families in [
                serde_json::json!(["ipv6"]),
                serde_json::json!(["ipv4"]),
                serde_json::json!(["ipv4v6"]),
            ] {
                let (status, _, _) = post_json(
                    &served,
                    &path,
                    serde_json::json!({"families": families}),
                    Some(&cookie),
                )
                .await;
                assert!(
                    matches!(
                        status,
                        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
                    ),
                    "retired endpoint {path}: {status}"
                );
                assert_eq!(
                    before,
                    serde_json::to_value(state.config_manager.get_line_profile(&line_id)).unwrap()
                );
            }
        }
    }

    #[tokio::test]
    async fn vowifi_register_wait_admission_preserves_profile_intent_and_failure_budget() {
        use crate::connectivity::modems::ims::vowifi::live;
        let state = build_test_router().await.expect("private D-Bus only; no hardware");
        let binding = radio_test_binding(0xd1a611, true);
        let line_id = binding.line_id.clone();
        let line = state.app.line_registry.insert_control_test_line(binding).await;
        state.config_manager.reconcile_line_profiles(&[line_id.clone()]).unwrap();
        let before = serde_json::to_value(state.config_manager.get_line_profile(&line_id)).unwrap();
        live::seed_register_retry_for_test(&line_id, 120).await;
        live::record_live_ims_refresh_failure(&line_id, "actual-failed-cycle").await;
        live::record_live_ims_refresh_failure(&line_id, "actual-failed-cycle").await;
        for _ in 0..3 {
            let status = crate::api::handlers::connect_vowifi_wait_test(&state.app, line.clone()).await;
            assert_eq!(status.degraded_reason.as_deref(), Some("vowifi_register_retry_deferred"));
            assert!(status.register_recovery.is_none(), "gate visits are not executed REGISTER attempts");
            assert_eq!(live::live_ims_refresh_failure_count_for_line(&line_id).await, 2);
            assert_eq!(serde_json::to_value(state.config_manager.get_line_profile(&line_id)).unwrap(), before);
        }
        let served = serve(state.router.clone()).await;
        let cookie = authenticate(&served).await;
        let path = format!("/api/modem/lines/{line_id}/ims/status");
        let (status, body) = get_with_cookie(&served, &path, &cookie).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let response: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(response["data"]["non_three_gpp"]["diagnostics"]["wait"]["status"], "waiting");
        assert!(!body.contains("register_recovery") && !body.contains("retained_until"));
    }

    #[tokio::test]
    async fn native_ims_observation_api_is_explicit_authenticated_and_never_changes_host_readiness() {
        use crate::services::native_ims_observation::tests::native_fixture;
        let (provider, io, binding) = native_fixture();
        let line_id = binding.line_id.clone();
        let state = build_test_router_with_observations(None, Some(provider)).await
            .expect("private D-Bus required; native IO is fully synthetic");
        let line = state.app.line_registry.insert_control_test_line(binding).await;
        state.config_manager.reconcile_line_profiles(&[line_id.clone()]).unwrap();
        let before = serde_json::to_value(state.config_manager.get_line_profile(&line_id)).unwrap();
        let served = serve(state.router.clone()).await;
        let root = format!("/api/modem/lines/{line_id}/native/ims");
        for (method, path) in [(reqwest::Method::GET, format!("{root}/status")), (reqwest::Method::POST, format!("{root}/probe"))] {
            assert_eq!(send(&served, method, &path).await.0, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(io.calls.load(Ordering::Acquire), 0);
        let cookie = authenticate(&served).await;
        for _ in 0..3 {
            let (status, body) = get_with_cookie(&served, &format!("{root}/status"), &cookie).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let result: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(result["data"]["state"], "not_probed");
            assert!(result["data"]["sample"].is_null());
        }
        assert_eq!(io.calls.load(Ordering::Acquire), 0);
        let (status, _, _) = post_json(&served, &format!("{root}/probe"), serde_json::json!({"command":"AT+CFUN=1"}), Some(&cookie)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(io.calls.load(Ordering::Acquire), 0);
        let (status, _, body) = post_json(&served, &format!("{root}/probe"), serde_json::json!({}), Some(&cookie)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let result: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(result["data"]["state"], "observed");
        assert_eq!(result["data"]["sample"]["registration"], "registered");
        assert_eq!(result["data"]["sample"]["sms"], "unknown_or_unreported");
        assert_eq!(result["data"]["sample"]["ut"], "available");
        assert_eq!(result["data"]["sample_kind"], "sequential_not_atomic");
        for secret in ["8900000000000000001", "QIMSCFG", "/dev/", "worker_generation", "hardware_key"] {
            assert!(!body.contains(secret));
        }
        assert_eq!(io.calls.load(Ordering::Acquire), 7);
        let (status, body) = get_with_cookie(&served, &format!("{root}/status"), &cookie).await;
        assert_eq!(status, StatusCode::OK);
        let cached: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(cached["data"]["observed_at"], result["data"]["observed_at"]);
        assert_eq!(io.calls.load(Ordering::Acquire), 7);
        assert_eq!(post_json(&served, &format!("{root}/probe"), serde_json::json!({}), Some(&cookie)).await.0, StatusCode::CONFLICT);
        assert!(!line.cellular_ims.status().await.registered);
        assert!(!line.vowifi.snapshot().await.live_readiness.ims_registered);
        assert_eq!(serde_json::to_value(state.config_manager.get_line_profile(&line_id)).unwrap(), before);
        state.config_manager.set_line_cellular_ims_connection_enabled(&line_id, true).unwrap();
        assert_eq!(post_json(&served, &format!("{root}/probe"), serde_json::json!({}), Some(&cookie)).await.0, StatusCode::CONFLICT);
        let (_, body) = get_with_cookie(&served, &format!("{root}/status"), &cookie).await;
        let blocked: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(blocked["data"]["sample"].is_null());
        assert_eq!(io.calls.load(Ordering::Acquire), 7);
        let absent = "/api/modem/lines/line-ffffffffffffffffffffffffffffffff/native/ims";
        assert_eq!(get_with_cookie(&served, &format!("{absent}/status"), &cookie).await.0, StatusCode::NOT_FOUND);
        assert_eq!(post_json(&served, &format!("{absent}/probe"), serde_json::json!({}), Some(&cookie)).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn native_ims_observation_api_does_not_fall_back_to_modemmanager_or_other_lines() {
        let state = build_test_router().await.expect("private D-Bus required");
        let binding = radio_test_binding(0xec2002, false);
        let line_id = binding.line_id.clone();
        state.app.line_registry.insert_control_test_line(binding).await;
        let served = serve(state.router.clone()).await;
        let cookie = authenticate(&served).await;
        let root = format!("/api/modem/lines/{line_id}/native/ims");
        let (status, body) = get_with_cookie(&served, &format!("{root}/status"), &cookie).await;
        assert_eq!(status, StatusCode::OK);
        let result: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(result["data"]["adapter_available"], false);
        assert!(result["data"]["sample"].is_null());
        let (status, _, body) = post_json(&served, &format!("{root}/probe"), serde_json::json!({}), Some(&cookie)).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    }

    #[tokio::test]
    async fn ims_bearer_policy_api_preserves_credentials_and_projects_capabilities() {
        let state = build_test_router().await.expect("private D-Bus required; no hardware");
        let served = serve(state.router.clone()).await;
        let cookie = authenticate(&served).await;
        api::handlers::ims_bearer_api_tests::http_contract(&state.app, &served.base, &cookie).await;
    }

    #[tokio::test]
    async fn ims_bearer_api_redacts_credentials_and_preserves_legacy_profile_saves() {
        use crate::connectivity::modems::ims::vowifi::{
            profile_record::CarrierProfileRecord,
            profile_store::{ProfileOrigin, ProfileStore},
            profiles::{derive_standard_3gpp_profile, Standard3gppAccess},
        };
        use crate::hardware::devices::ims_bearer_policy::{ImsApnAuthMethod, ImsApnAuthentication};
        let state = build_test_router().await.expect("private D-Bus required; no modem or network gateway");
        let served = serve(state.router.clone()).await;
        let path = "/api/vowifi/carrier-profiles";
        assert_eq!(send(&served, reqwest::Method::PUT, path).await.0, StatusCode::UNAUTHORIZED);
        let cookie = authenticate(&served).await;
        let mut record = CarrierProfileRecord::from_profile(
            derive_standard_3gpp_profile("001", "01", Standard3gppAccess::LteEpc).unwrap());
        record.meta.profile_id = "synthetic-http-bearer".into();
        record.ims.bearer.authentication = ImsApnAuthentication {
            method: ImsApnAuthMethod::Pap, username: Some("http-fixture-user".into()),
            password: Some("http-fixture-secret".into()),
        };
        let requirements = record.ims.bearer.clone();
        let store = ProfileStore::new(state.app.carrier_catalog.clone(), state.app.database.clone());
        let original = serde_json::to_value(&record).unwrap();
        let (status, body) = put_json(&served, path, original.clone(), &cookie).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("http-fixture-user") && !body.contains("http-fixture-secret"));
        assert_eq!(store.get_stored_profile(ProfileOrigin::Database, &record.meta.profile_id).unwrap().unwrap().record.ims.bearer, requirements);
        let detail = format!("/api/vowifi/carrier-profiles/detail/database/{}", record.meta.profile_id);
        let (status, body) = get_with_cookie(&served, &detail, &cookie).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("http-fixture-user") && !body.contains("http-fixture-secret"));
        let safe: serde_json::Value = serde_json::from_str(&body).unwrap();
        let (status, body) = put_json(&served, path, safe["data"]["record"].clone(), &cookie).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "redacted credentials must not be saved: {body}");
        assert_eq!(store.get_stored_profile(ProfileOrigin::Database, &record.meta.profile_id).unwrap().unwrap().record.ims.bearer, requirements);
        let mut legacy = original.clone();
        legacy["ims"].as_object_mut().unwrap().remove("bearer");
        legacy["ims"]["user_agent"] = "Synthetic legacy editor".into();
        let (status, body) = put_json(&served, path, legacy.clone(), &cookie).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("http-fixture-user") && !body.contains("http-fixture-secret"));
        let saved = store.get_stored_profile(ProfileOrigin::Database, &record.meta.profile_id).unwrap().unwrap();
        assert_eq!(saved.record.ims.bearer, requirements);
        assert_eq!(saved.record.ims.user_agent, "Synthetic legacy editor");
        legacy["epdg"]["apn"] = "different.example".into();
        let (status, _) = put_json(&served, path, legacy, &cookie).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "APN cannot redirect inherited credentials");
        let mut invalid = original;
        invalid["ims"]["bearer"]["authentication"]["method"] = "misplaced-http-secret".into();
        let (status, body) = put_json(&served, path, invalid, &cookie).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!body.contains("misplaced-http-secret"));
        assert_eq!(store.get_stored_profile(ProfileOrigin::Database, &record.meta.profile_id).unwrap().unwrap().record.ims.bearer, requirements);
    }

    #[tokio::test]
    async fn ims_execution_diagnostics_api_is_same_runtime_projection_without_changing_intents() {
        use crate::connectivity::core::registration_diagnostics as facts;
        let state = build_test_router().await.expect("private test D-Bus only; no hardware");
        let binding = radio_test_binding(0xd1a610, false);
        let line_id = binding.line_id.clone();
        let line = state.app.line_registry.insert_control_test_line(binding).await;
        state.config_manager.reconcile_line_profiles(&[line_id.clone()]).unwrap();
        let before = serde_json::to_value(state.config_manager.get_line_profile(&line_id)).unwrap();
        let cellular = line.cellular_ims.with_diagnostics(line.cellular_ims.begin_diagnostics().await);
        cellular.observe_diagnostics(|state| {
            state.profile("observed-cellular", facts::FactSource::Database, "carrier_device_model");
            state.identity(facts::IdentityOrigin::Isim, facts::FactSource::Isim, facts::FactSource::SimOverride);
            state.facts.requested_family = facts::IpFamily::Ipv4v6;
            state.facts.granted_family = facts::IpFamily::Ipv6;
            state.facts.negotiated_from_success = true;
        }).await;
        let wifi_token = line.vowifi.begin_ims_diagnostics().await.unwrap();
        line.vowifi.observe_ims_diagnostics(wifi_token, |state| {
            state.profile("observed-wifi", facts::FactSource::Derived, "isim");
            state.identity(facts::IdentityOrigin::UsimDerived, facts::FactSource::Derived, facts::FactSource::Derived);
            state.facts.requested_family = facts::IpFamily::Ipv4v6;
            state.facts.granted_family = facts::IpFamily::Ipv4;
        }).await;
        let expected_cell = serde_json::to_value(line.cellular_ims.status().await.diagnostics).unwrap();
        let expected_wifi = serde_json::to_value(line.vowifi.snapshot().await.status_response().diagnostics).unwrap();
        let served = serve(state.router.clone()).await;
        let path = format!("/api/modem/lines/{line_id}/ims/status");
        assert_eq!(send(&served, reqwest::Method::GET, &path).await.0, StatusCode::UNAUTHORIZED);
        let cookie = authenticate(&served).await;
        for _ in 0..2 {
            let (status, body) = get_with_cookie(&served, &path, &cookie).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let response: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(response["data"]["three_gpp"]["diagnostics"], expected_cell);
            assert_eq!(response["data"]["non_three_gpp"]["diagnostics"], expected_wifi);
            assert_eq!(response["data"]["registration"]["registered_over"], serde_json::json!([]), "historical negotiation is not current readiness");
            assert_eq!(serde_json::to_value(state.config_manager.get_line_profile(&line_id)).unwrap(), before);
        }
    }

    #[tokio::test]
    async fn ims_registration_preference_api_preserves_cost_and_enable_settings() {
        let state = build_test_router()
            .await
            .expect("run with a private DBUS_SYSTEM_BUS_ADDRESS; no hardware is required");
        let served = serve(state.router.clone()).await;
        let line_id = format!("line-{:032x}", 0x1a5a110du64);
        let path = format!("/api/modem/lines/{line_id}/ims/access-preference");
        state
            .config_manager
            .reconcile_line_profiles(&[line_id.clone()])
            .unwrap();
        let mut sms = state.config_manager.get_line_sms_path_policy(&line_id);
        sms.force_vowifi_send = true;
        state
            .config_manager
            .set_line_sms_path_policy(&line_id, sms)
            .unwrap();
        let before = serde_json::to_value(state.config_manager.get_line_profile(&line_id)).unwrap();
        let (status, _, _) = send(&served, reqwest::Method::GET, &path).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _) = post_json(
            &served,
            &path,
            serde_json::json!({"preference":"concurrent"}),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let cookie = authenticate(&served).await;
        for preference in ["wlan_preferred", "cellular_preferred", "concurrent"] {
            let (status, _, body) = post_json(
                &served,
                &path,
                serde_json::json!({"preference":preference}),
                Some(&cookie),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let response: serde_json::Value = serde_json::from_str(&body).unwrap();
            if preference == "concurrent" {
                assert_eq!(response["data"]["preference"], "concurrent");
            } else {
                assert_eq!(response["status"], "error");
                assert!(response["message"]
                    .as_str()
                    .unwrap()
                    .contains("ims_registration_mode_automatic_only"));
            }
            let (status, body) = get_with_cookie(&served, &path, &cookie).await;
            assert_eq!(status, StatusCode::OK);
            let response: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(response["data"]["preference"], "concurrent");
            let expected = before.clone();
            assert_eq!(
                serde_json::to_value(state.config_manager.get_line_profile(&line_id)).unwrap(),
                expected,
                "registration mode must not rewrite connection, SMS, Trunk or voice policy"
            );
        }
        let (status, _, _) = post_json(
            &served,
            &path,
            serde_json::json!({"preference":"force_dual"}),
            Some(&cookie),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let unknown = format!(
            "/api/modem/lines/line-{:032x}/ims/access-preference",
            0xdeadbeefu64
        );
        assert_eq!(
            get_with_cookie(&served, &unknown, &cookie).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn radio_intent_api_preserves_unknown_and_saved_offline_state() {
        let radio = Arc::new(TestRadio::new(Err(RadioError::Unavailable(
            "test_radio_query_unavailable".into(),
        ))));
        let state = build_test_router_with_radio(Some(radio.clone()))
            .await
            .expect("run on a private D-Bus; no modem is required");
        let binding = radio_test_binding(0xa11501, false);
        let line_id = binding.line_id.clone();
        state
            .app
            .line_registry
            .insert_control_test_line(binding)
            .await;
        state
            .config_manager
            .set_line_data_connection_enabled(&line_id, true)
            .unwrap();
        state
            .config_manager
            .set_line_cellular_ims_connection_enabled(&line_id, true)
            .unwrap();
        state
            .config_manager
            .set_line_vowifi_connection_enabled(&line_id, true)
            .unwrap();
        let before = state.config_manager.get_line_profile(&line_id);
        let served = serve(state.router.clone()).await;
        let path = format!("/api/modem/lines/{line_id}/airplane-mode");
        let read_path = format!("/api/modem/lines/{line_id}/data");

        let (status, _, _) =
            post_json(&served, &path, serde_json::json!({"enabled":true}), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let cookie = authenticate(&served).await;
        let (status, body) = get_with_cookie(&served, &read_path, &cookie).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let response: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(response["data"]["airplane_mode_requested"], false);
        assert_eq!(response["data"]["airplane_phase"], "unknown");
        assert!(response["data"]["airplane_mode_observed"].is_null());
        assert_eq!(response["data"]["radio_state"], "unknown");
        assert_eq!(
            response["data"]["airplane_error"],
            "test_radio_query_unavailable"
        );
        assert_ne!(response["data"]["airplane_stage"], "移动射频正常");

        let (status, _, body) = post_json(
            &served,
            &path,
            serde_json::json!({"enabled":true}),
            Some(&cookie),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let response: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(response["data"]["present"], false);
        assert_eq!(response["data"]["airplane_mode_requested"], true);
        assert!(response["data"]["airplane_mode_observed"].is_null());
        assert!(
            radio.commands().is_empty(),
            "offline writes must not reach hardware"
        );
        let after = state.config_manager.get_line_profile(&line_id);
        assert!(after.airplane_mode_enabled);
        assert!(!after.data_connection_enabled);
        assert!(!after.cellular_ims_connection_enabled);
        assert_eq!(
            serde_json::to_value(after.vowifi).unwrap(),
            serde_json::to_value(before.vowifi).unwrap()
        );
        assert_eq!(
            serde_json::to_value(after.trunk).unwrap(),
            serde_json::to_value(before.trunk).unwrap()
        );
        assert_eq!(
            serde_json::to_value(after.sms_path).unwrap(),
            serde_json::to_value(before.sms_path).unwrap()
        );
        assert_eq!(
            serde_json::to_value(after.voice_path).unwrap(),
            serde_json::to_value(before.voice_path).unwrap()
        );
        assert_eq!(
            serde_json::to_value(after.ims_access_preference).unwrap(),
            serde_json::to_value(before.ims_access_preference).unwrap()
        );
    }

    #[tokio::test]
    async fn backend_selection_mm_default_never_claims_parked_native_hardware() {
        use hardware::cellular::backends::{self, config::*};
        let state = build_test_router()
            .await
            .expect("private D-Bus is required");
        let config = BackendConfig {
            devices: vec![NativeDeviceConfig {
                hardware_key: "test-slot".into(),
                sysfs_anchor: "/sys/devices/nonexistent-test-slot".into(),
                protocol: NativeProtocol::Qmi,
                control_device: "/dev/nonexistent-test-qmi".into(),
                at_device: None,
                sms_reception_enabled: false,
                uim_slot: 1,
                ims: None,
                data: None,
            }],
            ..Default::default()
        };
        let (observations, _) = backends::initialize(&config, state.app.dbus_conn.clone())
            .await
            .unwrap();
        assert_eq!(observations.name(), "modemmanager");
        assert!(backends::active_native().is_none());
        let defaults = serde_json::to_value(platform::config::MainConfig::default()).unwrap();
        assert!(
            defaults.get("cellular_backend").is_none(),
            "default MM config should stay rollback-compatible"
        );
    }

    #[tokio::test]
    async fn backend_selection_status_is_authenticated_read_only_and_mm_first() {
        let state = build_test_router()
            .await
            .expect("private D-Bus is required");
        let served = serve(state.router.clone()).await;
        let path = "/api/modem/backend";
        assert_eq!(
            send(&served, reqwest::Method::GET, path).await.0,
            StatusCode::UNAUTHORIZED
        );
        let cookie = authenticate(&served).await;
        let (status, body) = get_with_cookie(&served, path, &cookie).await;
        assert_eq!(status, StatusCode::OK);
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["data"]["active_backend"], "modemmanager");
        assert_eq!(body["data"]["automatic_fallback"], false);
        assert_eq!(body["data"]["native_hardware_validation"], "deferred");
        assert_eq!(body["data"]["native_devices"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn radio_intent_serializes_both_toggle_directions_before_persisting() {
        use api::handlers::{apply_line_airplane_intent, AirplaneIntentApply};
        let radio = Arc::new(TestRadio::new(Ok(RadioState::Off)));
        radio.block_next.store(true, Ordering::SeqCst);
        let state = build_test_router_with_radio(Some(radio.clone()))
            .await
            .unwrap();
        let line = state
            .app
            .line_registry
            .insert_control_test_line(radio_test_binding(0xa11502, true))
            .await;
        let app = state.app.clone();
        let first_line = line.clone();
        let first =
            tokio::spawn(async move { apply_line_airplane_intent(&app, &first_line, false).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), radio.entered.notified())
            .await
            .unwrap();
        let second = apply_line_airplane_intent(&state.app, &line, true);
        tokio::pin!(second);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), second.as_mut())
                .await
                .is_err()
        );
        assert!(
            !state
                .config_manager
                .get_line_profile(&line.binding().line_id)
                .airplane_mode_enabled
        );
        assert_eq!(
            radio.commands(),
            vec![false],
            "second request must still be gated"
        );
        radio.release.notify_one();
        assert_eq!(first.await.unwrap(), Ok(AirplaneIntentApply::Applied));
        assert_eq!(second.await, Ok(AirplaneIntentApply::Applied));
        assert_eq!(radio.commands(), vec![false, true]);
        assert!(
            state
                .config_manager
                .get_line_profile(&line.binding().line_id)
                .airplane_mode_enabled
        );
    }

    #[tokio::test]
    async fn radio_intent_restore_rereads_saved_profile_after_waiting() {
        let radio = Arc::new(TestRadio::new(Ok(RadioState::On)));
        let state = build_test_router_with_radio(Some(radio.clone()))
            .await
            .unwrap();
        let line = state
            .app
            .line_registry
            .insert_control_test_line(radio_test_binding(0xa11503, true))
            .await;
        let line_id = line.binding().line_id;
        state
            .config_manager
            .set_line_data_connection_enabled(&line_id, true)
            .unwrap();
        let guard = line.bearer_operation_lock.lock().await;
        let restore = api::handlers::restore_line_runtime_intents(&state.app, &line);
        tokio::pin!(restore);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), restore.as_mut())
                .await
                .is_err()
        );
        // Models a newer intent being saved by the current holder of the gate.
        state
            .config_manager
            .set_line_airplane_mode(&line_id, true)
            .unwrap();
        drop(guard);
        restore.await;
        assert_eq!(
            radio.commands(),
            vec![true],
            "must not execute stale data=true"
        );
        state
            .config_manager
            .set_line_airplane_mode(&line_id, false)
            .unwrap();
        api::handlers::restore_line_runtime_intents(&state.app, &line).await;
        assert_eq!(
            radio.commands(),
            vec![true],
            "idle restore is not an RF-enable command"
        );
    }

    #[tokio::test]
    async fn radio_intent_apply_failure_blocks_saved_and_temporary_data() {
        use api::handlers::{
            apply_line_airplane_intent, start_line_data_runtime, start_temporary_line_data_runtime,
        };
        let radio = Arc::new(TestRadio::new(Ok(RadioState::On)));
        radio.fail_apply.store(true, Ordering::SeqCst);
        let state = build_test_router_with_radio(Some(radio.clone()))
            .await
            .unwrap();
        let line = state
            .app
            .line_registry
            .insert_control_test_line(radio_test_binding(0xa11504, true))
            .await;
        let line_id = line.binding().line_id;
        state
            .config_manager
            .set_line_data_connection_enabled(&line_id, true)
            .unwrap();
        state
            .config_manager
            .set_line_cellular_ims_connection_enabled(&line_id, true)
            .unwrap();
        assert_eq!(
            apply_line_airplane_intent(&state.app, &line, true).await,
            Err("test_radio_apply_failed".into())
        );
        let profile = state.config_manager.get_line_profile(&line_id);
        assert!(profile.airplane_mode_enabled);
        assert!(!profile.data_connection_enabled);
        assert!(!profile.cellular_ims_connection_enabled);
        assert_eq!(
            start_line_data_runtime(&state.app, &line).await,
            Err("line_airplane_mode_enabled".into())
        );
        assert_eq!(
            start_temporary_line_data_runtime(&state.app, &line, &profile.data_proxy).await,
            Err("line_airplane_mode_enabled".into())
        );
        let view = services::orchestrator::radio_intent::airplane_intent_view(
            true,
            radio.observe(&line.binding()).await,
        );
        assert_eq!(view.observed, Some(false));
        assert_eq!(
            view.phase, "enabling",
            "failed command must not confirm RF off"
        );
        radio.fail_apply.store(false, Ordering::SeqCst);
        apply_line_airplane_intent(&state.app, &line, false)
            .await
            .unwrap();
        let profile = state.config_manager.get_line_profile(&line_id);
        assert!(
            !profile.data_connection_enabled,
            "leaving flight mode does not re-enable data"
        );
        assert!(
            !profile.cellular_ims_connection_enabled,
            "leaving flight mode does not re-enable IMS"
        );
    }

    #[tokio::test]
    async fn radio_intent_reader_rejects_control_without_changing_saved_intent() {
        let radio = Arc::new(TestRadio::new(Ok(RadioState::On)));
        let state = build_test_router_with_radio(Some(radio.clone()))
            .await
            .unwrap();
        let mut binding = radio_test_binding(0xa11505, true);
        binding.line_kind = "reader".into();
        let line = state
            .app
            .line_registry
            .insert_control_test_line(binding)
            .await;
        assert_eq!(
            api::handlers::apply_line_airplane_intent(&state.app, &line, true).await,
            Err("line_has_no_baseband".into())
        );
        assert!(radio.commands().is_empty());
        assert!(
            !state
                .config_manager
                .get_line_profile(&line.binding().line_id)
                .airplane_mode_enabled
        );
    }

    /// A partial PUT body is refused at the boundary.
    ///
    /// The switches are tri-state in a bundle but plain `bool` in the record, so
    /// a body missing one would let serde's default decide -- and four default to
    /// `true`, which would cancel an operator's `omit` and turn a header back on
    /// with no error. The handler reads the raw body to prevent that.
    ///
    /// Asserted through the live endpoint because that is where a real client
    /// meets it; `profile_record::tests::the_api_parser_refuses_a_body_missing_register_switches`
    /// covers the field-by-field detail.
    #[tokio::test]
    async fn a_partial_put_body_is_refused_by_the_live_endpoint() {
        use crate::connectivity::modems::ims::vowifi::profile_record::CarrierProfileRecord;
        use crate::connectivity::modems::ims::vowifi::profiles::GB_EE_23433;

        let Some(state) = build_test_router().await else {
            return;
        };
        let served = serve(state.router.clone()).await;
        let cookie = authenticate(&served).await;

        // Start from a valid record with the switch explicitly off. The
        // profile_id and PLMN are left exactly as `from_profile` produced them,
        // because validation cross-checks them.
        let mut record = CarrierProfileRecord::from_profile(&GB_EE_23433);
        record.ims.register.always_add_sip_instance = false;
        let profile_id = record.meta.profile_id.clone();
        let plmn = record.meta.plmn.clone();

        let mut body = serde_json::to_value(&record).expect("serialize record");
        let register = body
            .pointer_mut("/ims/register")
            .and_then(serde_json::Value::as_object_mut)
            .expect("register object");
        register.remove("always_add_sip_instance");
        assert!(!register.contains_key("always_add_sip_instance"));

        let (status, response) =
            put_json(&served, "/api/vowifi/carrier-profiles", body, &cookie).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "a partial body must be refused: {response}"
        );
        assert!(
            response.contains("carrier_profile_register_switch_missing"),
            "the refusal must say a switch is missing: {response}"
        );
        assert!(
            response.contains("always_add_sip_instance"),
            "the refusal must name the missing switch: {response}"
        );

        // Nothing was stored. Database browsing must answer 404 rather than
        // manufacturing a derived runtime fallback for the PLMN.
        let (status, resolved) = get_with_cookie(
            &served,
            &format!("/api/vowifi/carrier-profiles/resolve?plmn={plmn}"),
            &cookie,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "strict stored lookup must not derive a profile: {resolved}"
        );
        assert!(
            !resolved.contains(&profile_id) && !resolved.contains("derived"),
            "the refused body must not be stored or inferred: {resolved}"
        );

        // The same record with every switch present is accepted, so the refusal
        // above is about the missing field and not about the record itself.
        let complete = serde_json::to_value(&record).expect("serialize complete record");
        let (status, response) =
            put_json(&served, "/api/vowifi/carrier-profiles", complete, &cookie).await;
        assert!(
            status.is_success(),
            "a complete body must still be accepted, got {status}: {response}"
        );

        // And the operator's omit survived into stored state.
        let (status, resolved) = get_with_cookie(
            &served,
            &format!("/api/vowifi/carrier-profiles/resolve?plmn={plmn}"),
            &cookie,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "resolve must answer: {resolved}");
        assert!(
            resolved.contains("\"always_add_sip_instance\":false"),
            "the stored record must keep the omit: {resolved}"
        );

        let (status, summaries) =
            get_with_cookie(&served, "/api/vowifi/carrier-profiles", &cookie).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "summary list must answer: {summaries}"
        );
        assert!(
            summaries.contains(&profile_id) && summaries.contains("\"origin\":\"database\""),
            "summary list must contain the custom profile: {summaries}"
        );
        assert!(
            !summaries.contains("\"record\":"),
            "summary list must not transfer complete records: {summaries}"
        );

        let (status, detail) = get_with_cookie(
            &served,
            &format!("/api/vowifi/carrier-profiles/detail/database/{profile_id}"),
            &cookie,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "database detail must answer: {detail}"
        );
        assert!(
            detail.contains("\"always_add_sip_instance\":false"),
            "detail lookup must return the stored record: {detail}"
        );
    }

    /// The profile-selection PUT error matrix, over HTTP.
    ///
    /// Section 14.6 lists the codes this endpoint must produce. A test machine
    /// has no modem, but the handler accepts a line that exists in config even
    /// with nothing bound, so `reconcile_line_profiles` unlocks every validation
    /// error without hardware. Only the happy path needs a real line, because
    /// saving starts a connection batch.
    #[tokio::test]
    async fn profile_selection_put_reports_each_validation_error() {
        let Some(state) = build_test_router().await else {
            return;
        };
        let served = serve(state.router.clone()).await;
        let cookie = authenticate(&served).await;

        // `line-` plus 32 hex digits is the only accepted shape.
        let line_id = format!("line-{:032x}", 0x5eaf00du64);
        let unknown_id = format!("line-{:032x}", 0xdeadbeefu64);
        state
            .config_manager
            .reconcile_line_profiles(&[line_id.clone()])
            .expect("register a config-only line");

        let three_valid = serde_json::json!({
            "attempts": [
                { "source": "database" },
                { "source": "carrier_catalog" },
                { "source": "derived" },
            ]
        });

        // An unknown line is refused before any policy is stored, so a typo
        // cannot leave a selection nobody reads.
        let (status, body) = put_json(
            &served,
            &format!("/api/volte/lines/{unknown_id}/profile-selection"),
            three_valid.clone(),
            &cookie,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(body.contains("line_not_found"), "{body}");

        // Exactly three slots. The three-slot shape is the policy, so a shorter
        // list must not be silently padded.
        let (status, body) = put_json(
            &served,
            &format!("/api/volte/lines/{line_id}/profile-selection"),
            serde_json::json!({ "attempts": [{ "source": "database" }] }),
            &cookie,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body.contains("cellular_ims_profile_attempt_count_invalid"),
            "{body}"
        );

        // `derived` is computed from the SIM's home PLMN, so pinning an id in
        // that slot is a contradiction rather than a preference.
        let (status, body) = put_json(
            &served,
            &format!("/api/volte/lines/{line_id}/profile-selection"),
            serde_json::json!({
                "attempts": [
                    { "source": "derived", "profile_id": "some-profile" },
                    { "source": "carrier_catalog" },
                    { "source": "derived" },
                ]
            }),
            &cookie,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body.contains("cellular_ims_derived_profile_id_not_allowed"),
            "{body}"
        );

        // An explicit id that does not exist in the named source is refused,
        // and the error names the source so a same-id row in the other origin
        // cannot be mistaken for a match.
        let (status, body) = put_json(
            &served,
            &format!("/api/volte/lines/{line_id}/profile-selection"),
            serde_json::json!({
                "attempts": [
                    { "source": "database", "profile_id": "no-such-profile" },
                    { "source": "carrier_catalog" },
                    { "source": "derived" },
                ]
            }),
            &cookie,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body.contains("cellular_ims_profile_not_found_in_source"),
            "{body}"
        );
        assert!(
            body.contains("database"),
            "the error must name the source it searched: {body}"
        );

        // An unrecognised source must be rejected, not defaulted.
        let (status, body) = put_json(
            &served,
            &format!("/api/volte/lines/{line_id}/profile-selection"),
            serde_json::json!({
                "attempts": [
                    { "source": "not_a_source" },
                    { "source": "carrier_catalog" },
                    { "source": "derived" },
                ]
            }),
            &cookie,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "an unknown source must be refused: {body}"
        );
    }

    /// GET profile-selection must answer for a config-only line, so the dialog
    /// can be opened before a modem is present, and must still refuse an
    /// unknown line.
    #[tokio::test]
    async fn profile_selection_get_answers_for_a_config_only_line() {
        let Some(state) = build_test_router().await else {
            return;
        };
        let served = serve(state.router.clone()).await;
        let cookie = authenticate(&served).await;

        let line_id = format!("line-{:032x}", 0xc0ffeeu64);
        let unknown_id = format!("line-{:032x}", 0xbadf00du64);
        state
            .config_manager
            .reconcile_line_profiles(&[line_id.clone()])
            .expect("register a config-only line");

        let (status, body) = get_with_cookie(
            &served,
            &format!("/api/volte/lines/{line_id}/profile-selection"),
            &cookie,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        // The three ordered slots are the contract the dialog renders.
        assert!(
            body.contains("attempts"),
            "the response must carry the candidate slots: {body}"
        );

        let (status, body) = get_with_cookie(
            &served,
            &format!("/api/volte/lines/{unknown_id}/profile-selection"),
            &cookie,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    }

    /// `/api/health` is public and must answer before any login. This is the
    /// first test to exercise the assembled router over HTTP rather than
    /// calling a handler directly.
    #[tokio::test]
    async fn health_is_reachable_without_authentication() {
        let Some(state) = build_test_router().await else {
            return;
        };
        let served = serve(state.router.clone()).await;

        let (status, _headers, body) = send(&served, reqwest::Method::GET, "/api/health").await;

        assert_eq!(status, StatusCode::OK, "body: {body}");
        assert!(
            body.contains("\"status\""),
            "health payload should report a status: {body}"
        );
    }

    /// The auth middleware is applied with `route_layer`, so it must guard the
    /// protected routes while leaving the public ones alone. A regression here
    /// would expose every device endpoint, and no test covered it.
    #[tokio::test]
    async fn protected_routes_reject_an_unauthenticated_request() {
        let Some(state) = build_test_router().await else {
            return;
        };
        let served = serve(state.router.clone()).await;

        // Three different subsystems, all registered without a path parameter
        // so the request cannot 404 for an unrelated reason.
        for uri in [
            "/api/modems",
            "/api/vowifi/carrier-profiles",
            "/api/sms/list",
            "/api/network/interfaces",
        ] {
            let (status, _headers, body) = send(&served, reqwest::Method::GET, uri).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{uri} must not serve an unauthenticated caller, got {status}: {body}"
            );
            // A 404 here would mean the path never matched a route, so the
            // assertion above would pass for the wrong reason on a renamed
            // endpoint. Requiring the auth error body rules that out.
            assert!(
                body.contains("error"),
                "{uri} must be refused by the auth layer, not fall through: {body}"
            );
        }
    }

    /// `spa_fallback` has two branches and picking the wrong one is silent: an
    /// unmatched client route must be handed to the frontend, while an unmatched
    /// `/api/` path must 404 rather than be answered with `index.html`.
    ///
    /// Both branches 404 in a test checkout, because `www/` holds no built
    /// assets, so the status alone cannot tell them apart. Assert on the body,
    /// which names the branch that ran.
    #[tokio::test]
    async fn unknown_paths_reach_the_spa_branch_but_unknown_api_paths_do_not() {
        let Some(state) = build_test_router().await else {
            return;
        };
        let served = serve(state.router.clone()).await;

        let (_status, _headers, body) =
            send(&served, reqwest::Method::GET, "/some/client/route").await;
        assert!(
            body.contains("index.html"),
            "a client route must reach the asset branch, got: {body}"
        );

        let (status, _headers, body) =
            send(&served, reqwest::Method::GET, "/api/definitely-not-a-route").await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "an unknown /api path must 404, got: {body}"
        );
        assert!(
            !body.contains("index.html"),
            "an /api path must never be answered with the SPA shell, got: {body}"
        );
    }

    /// CORS is layered outside the router, so a preflight must be answered even
    /// for a protected path -- the browser sends it before any credentials.
    #[tokio::test]
    async fn preflight_is_answered_on_a_protected_route() {
        let Some(state) = build_test_router().await else {
            return;
        };
        let served = serve(state.router.clone()).await;

        let (status, headers, body) = send(&served, reqwest::Method::OPTIONS, "/api/modems").await;

        assert!(
            status.is_success(),
            "preflight must succeed, got {status}: {body}"
        );
        assert!(
            headers.contains_key("access-control-allow-origin"),
            "preflight response must carry CORS headers: {headers:?}"
        );
    }
}
