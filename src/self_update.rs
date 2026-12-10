//! 启动器自更新：从构建时配置的自建清单检查版本，下载并校验 SHA-256 后替换
//! 当前 exe 并重启。
//!
//! 设计约束：
//! - 不接入上游更新服务器、证书或 Mirror 酱；只有构建时设置
//!   `AZURPILOT_LAUNCHER_UPDATE_URL`（或运行时同名环境变量）才会启用。
//! - 清单与安装包都必须由维护者自己托管；安装包必须提供 SHA-256。
//! - 替换方式：把正在运行的 exe 改名为 `.old`，复制新 exe 到原路径并启动，
//!   然后退出当前进程；下次启动清理 `.old`。

use anyhow::{anyhow, bail, Context, Result};
use crate::window_util::CreateNoWindow;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        Arc, Once,
    },
    time::Duration,
};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tracing::{info, warn};

/// 单个更新包的大小上限，防止清单被滥用。
const MAX_UPDATE_BYTES: u64 = 300 * 1024 * 1024;

#[derive(Deserialize)]
struct Manifest {
    version: String,
    url: String,
    sha256: String,
    #[serde(default)]
    notes: String,
}

fn update_source() -> Option<String> {
    let value = std::env::var("AZURPILOT_LAUNCHER_UPDATE_URL")
        .ok()
        .or_else(|| option_env!("AZURPILOT_LAUNCHER_UPDATE_URL").map(str::to_owned))
        .unwrap_or_default();
    let value = value.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

fn updates_dir() -> PathBuf { crate::repository::data_dir().join("updates") }

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateStatus {
    pub current: String,
    pub latest: Option<String>,
    pub notes: Option<String>,
    pub url: Option<String>,
    pub available: bool,
    pub configured: bool,
}

/// 设置页「检查更新」：只查询清单并比较版本，不下载。
pub(crate) fn check() -> Result<UpdateStatus> {
    let current = env!("CARGO_PKG_VERSION").to_owned();
    let Some(source) = update_source() else {
        return Ok(UpdateStatus { current, latest: None, notes: None, url: None, available: false, configured: false });
    };
    let manifest = fetch_manifest(&source)?;
    let available = compare_versions(&manifest.version, &current) == Ordering::Greater;
    Ok(UpdateStatus {
        current,
        latest: Some(manifest.version),
        notes: Some(manifest.notes),
        url: Some(manifest.url),
        available,
        configured: true,
    })
}

/// 设置页「立即更新」：重新读取清单、确认后下载并替换。
pub(crate) fn apply(app: &tauri::AppHandle, allow_exit: &Arc<AtomicBool>) -> Result<()> {
    let source = update_source().ok_or_else(|| anyhow!("未配置启动器更新源"))?;
    check_and_apply(app, allow_exit, &source)
}

/// 启动时调用：后台检查一次自更新；未配置清单地址时什么都不做。
pub(crate) fn spawn_check(app: tauri::AppHandle, allow_exit: Arc<AtomicBool>) {
    cleanup_previous();
    let Some(source) = update_source() else { return; };
    static STARTED: Once = Once::new();
    let mut start = false;
    STARTED.call_once(|| start = true);
    if !start { return; }
    std::thread::spawn(move || {
        if let Err(error) = check_and_apply(&app, &allow_exit, &source) {
            warn!("Launcher self-update check failed: {error:#}");
        }
    });
}

/// 删除上次更新留下的 `ALASLauncher.exe.old` 与下载缓存。
pub(crate) fn cleanup_previous() {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("exe.old");
        if old.is_file() { let _ = fs::remove_file(&old); }
    }
    let directory = updates_dir();
    if directory.is_dir() { let _ = fs::remove_dir_all(&directory); }
}

fn check_and_apply(app: &tauri::AppHandle, allow_exit: &Arc<AtomicBool>, source: &str) -> Result<()> {
    let manifest = fetch_manifest(source)?;
    let current = env!("CARGO_PKG_VERSION");
    if compare_versions(&manifest.version, current) != Ordering::Greater {
        info!("Launcher {} is already up to date", current);
        return Ok(());
    }
    let notes = if manifest.notes.trim().is_empty() { String::new() } else { format!("\n\n{}", manifest.notes.trim()) };
    let confirmed = app
        .dialog()
        .message(format!(
            "发现启动器新版本 {}（当前 {}）。\n\n点击「确定」立即下载更新，安装完成后会自动重启启动器，无需再手动选择。{}",
            manifest.version, current, notes
        ))
        .title("启动器更新")
        .buttons(MessageDialogButtons::OkCancel)
        .blocking_show();
    if !confirmed {
        info!("Launcher self-update declined by user");
        return Ok(());
    }
    fs::create_dir_all(updates_dir())?;
    let download = updates_dir().join(format!("ALASLauncher-{}.exe", manifest.version));
    download_package(&manifest.url, manifest.sha256.trim(), &download)?;
    apply_update(&download, allow_exit, app)?;
    Ok(())
}

fn fetch_manifest(source: &str) -> Result<Manifest> {
    let client = crate::http_client::Client::builder()
        .standard_tls()
        .https_only(false)
        .allow_plain_http()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .user_agent("AlasLauncher/self-update")
        .build()?;
    let cancel = Arc::new(AtomicBool::new(false));
    let body = crate::http_client::read_limited(client.get(source), 512 * 1024, cancel)
        .map_err(|error| anyhow!("无法读取启动器更新清单：{error}"))?;
    let manifest: Manifest = serde_json::from_slice(&body).context("启动器更新清单格式无效")?;
    if manifest.version.trim().is_empty() || manifest.url.trim().is_empty() || manifest.sha256.trim().len() != 64 {
        bail!("启动器更新清单缺少 version/url/sha256");
    }
    Ok(manifest)
}

fn download_package(url: &str, digest: &str, target: &Path) -> Result<()> {
    let cancel = Arc::new(AtomicBool::new(false));
    let client = crate::http_client::Client::builder()
        .standard_tls()
        .https_only(url.starts_with("https:"))
        .allow_plain_http()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30 * 60))
        .user_agent("AlasLauncher/self-update")
        .build()?;
    let response = crate::cancel::request(client.get(url), &cancel)
        .map_err(|_| anyhow!("无法连接启动器更新下载源"))?
        .error_for_status()
        .map_err(|_| anyhow!("启动器更新下载源返回错误"))?;
    if response.content_length().is_some_and(|length| length > MAX_UPDATE_BYTES) { bail!("启动器更新包超过大小限制"); }
    let mut body = crate::cancel::body(response, cancel.clone());
    let mut file = File::create(target)?;
    let mut hash = Sha256::new();
    let mut received = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = std::io::Read::read(&mut body, &mut buffer).map_err(|_| anyhow!("下载中断，请稍后重试"))?;
        if count == 0 { break; }
        received += count as u64;
        if received > MAX_UPDATE_BYTES { bail!("启动器更新包超过大小限制"); }
        file.write_all(&buffer[..count])?;
        hash.update(&buffer[..count]);
    }
    if received == 0 { bail!("启动器更新包为空"); }
    file.sync_all()?;
    if format!("{:x}", hash.finalize()) != digest.to_ascii_lowercase() {
        let _ = fs::remove_file(target);
        bail!("启动器更新包 SHA-256 校验失败");
    }
    Ok(())
}

fn apply_update(new_exe: &Path, allow_exit: &Arc<AtomicBool>, app: &tauri::AppHandle) -> Result<()> {
    let exe = std::env::current_exe()?;
    let old = exe.with_extension("exe.old");
    if old.exists() { let _ = fs::remove_file(&old); }
    fs::rename(&exe, &old).with_context(|| format!("无法重命名当前启动器：{}", exe.display()))?;
    if let Err(error) = fs::copy(new_exe, &exe) {
        let _ = fs::rename(&old, &exe);
        return Err(error).with_context(|| format!("无法写入新启动器：{}", exe.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&exe, fs::Permissions::from_mode(0o755));
    }
    // 由同一 exe 的重启助手等待本进程退出后再启动新实例；直接 spawn 会被
    // 单实例插件当成第二次启动，转发参数后立即退出，导致更新后没有窗口。
    let mut command = std::process::Command::new(&exe);
    command.arg(crate::restart::HELPER_FLAG)
        .arg(std::process::id().to_string())
        .arg(&exe)
        .create_no_window();
    if let Ok(directory) = std::env::current_dir() { command.current_dir(directory); }
    if let Err(error) = command.spawn() {
        let _ = fs::remove_file(&exe);
        let _ = fs::rename(&old, &exe);
        return Err(error).context("无法启动更新后的启动器");
    }
    info!("Launcher updated; restarting into the new executable");
    allow_exit.store(true, AtomicOrdering::SeqCst);
    app.exit(0);
    Ok(())
}

/// 版本比较：先比数字核心，再按 semver 方式比 `-redawn.1` 这类后缀。
fn compare_versions(left: &str, right: &str) -> Ordering {
    let (left_core, left_suffix) = split_version(left);
    let (right_core, right_suffix) = split_version(right);
    for index in 0..left_core.len().max(right_core.len()) {
        let a = left_core.get(index).copied().unwrap_or(0);
        let b = right_core.get(index).copied().unwrap_or(0);
        if a != b { return a.cmp(&b); }
    }
    match (left_suffix.is_empty(), right_suffix.is_empty()) {
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    for index in 0..left_suffix.len().max(right_suffix.len()) {
        let Some(a) = left_suffix.get(index) else { return Ordering::Less };
        let Some(b) = right_suffix.get(index) else { return Ordering::Greater };
        let (a_number, b_number) = (a.parse::<u64>().ok(), b.parse::<u64>().ok());
        match (a_number, b_number) {
            (Some(a), Some(b)) if a != b => return a.cmp(&b),
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            _ => {}
        }
        if a != b { return a.cmp(b); }
    }
    Ordering::Equal
}

fn split_version(value: &str) -> (Vec<u64>, Vec<String>) {
    let (core, suffix) = match value.trim().split_once('-') {
        Some((core, suffix)) => (core, Some(suffix)),
        None => (value.trim(), None),
    };
    let core = core.split('.').map(|part| part.parse().unwrap_or(0)).collect();
    let suffix = suffix
        .into_iter()
        .flat_map(|suffix| suffix.split(['.', '-']))
        .map(str::to_owned)
        .collect();
    (core, suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_numeric_and_prerelease_versions() {
        assert_eq!(compare_versions("3.1.5", "3.1.4"), Ordering::Greater);
        assert_eq!(compare_versions("3.1.4", "3.1.4-redawn.1"), Ordering::Greater);
        assert_eq!(compare_versions("3.1.4-redawn.2", "3.1.4-redawn.1"), Ordering::Greater);
        assert_eq!(compare_versions("3.1.4-redawn.10", "3.1.4-redawn.9"), Ordering::Greater);
        assert_eq!(compare_versions("3.1.4-redawn.1", "3.1.4-redawn.1"), Ordering::Equal);
        assert_eq!(compare_versions("3.1.4", "3.1.5"), Ordering::Less);
    }
}
