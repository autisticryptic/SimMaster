//! Only explicitly provisioned, root-owned local units. No caller-supplied
//! command, argument, environment, sender, message text or shell expansion.
use crate::services::automation::traits::AutomationTaskHandler;
use crate::state::AppState;
use anyhow::{anyhow, Result};
use futures_util::future::BoxFuture;
use std::{os::unix::fs::MetadataExt, path::Path, process::Stdio};

const DIR: &str = "/etc/systemd/system";
const PREFIX: &str = "simadmin-task-";

pub(crate) fn valid_job(job: &str) -> bool {
    (1..=48).contains(&job.len()) && job.as_bytes()[0].is_ascii_lowercase()
        && job.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b,b'-'|b'_'))
}

pub(crate) fn installed(job: &str) -> bool {
    if !valid_job(job) { return false; }
    let path = Path::new(DIR).join(format!("{PREFIX}{job}.service"));
    path.ancestors().all(|p| p.symlink_metadata().is_ok_and(|m| {
        m.uid() == 0 && m.mode() & 0o022 == 0 && if p == path { m.is_file() } else { m.is_dir() }
    }))
}

pub(crate) fn jobs() -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entries) = std::fs::read_dir(DIR) {
        for file in entries.flatten() {
            let name = file.file_name();
            if let Some(job) = name.to_str().and_then(|s| s.strip_prefix(PREFIX))
                .and_then(|s| s.strip_suffix(".service")) {
                if installed(job) { names.push(job.to_owned()); }
            }
        }
    }
    names.sort(); names.truncate(128); names
}

pub struct ScriptHandler;
impl AutomationTaskHandler for ScriptHandler {
    fn task_type(&self) -> &'static str { "run_script" }
    fn execute<'a>(&'a self, _app: &'a AppState, params: &'a serde_json::Value) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let job = params.get("job").and_then(|v| v.as_str()).filter(|v| installed(v))
                .ok_or_else(|| anyhow!("预设脚本未安装或文件权限不安全"))?;
            let unit = format!("{PREFIX}{job}.service");
            let mut show = tokio::process::Command::new("/usr/bin/systemctl");
            let result = show.args(["show", "-p", "Type", "-p", "ActiveState", "-p", "FragmentPath", "-p", "RemainAfterExit", "--", &unit])
                .stdin(Stdio::null()).kill_on_drop(true).output().await?;
            let properties = std::str::from_utf8(&result.stdout).unwrap_or_default();
            if !result.status.success() || !properties.lines().any(|v| v == "Type=oneshot")
                || !properties.lines().any(|v| v == "RemainAfterExit=no")
                || !properties.lines().any(|v| v == "ActiveState=inactive" || v == "ActiveState=failed")
                || !properties.lines().any(|v| v == format!("FragmentPath={DIR}/{unit}")) {
                return Err(anyhow!("请检查预设任务的类型、状态和安装位置"));
            }
            let result = tokio::process::Command::new("/usr/bin/systemctl").args(["start", "--", &unit])
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).status().await?;
            if !result.success() { return Err(anyhow!("预设脚本执行失败，请检查设备上的服务日志")); }
            Ok(())
        })
    }
}
