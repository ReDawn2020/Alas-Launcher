//! 启动器自更新：从构建时配置的自建清单检查版本，下载并校验 SHA-256 后替换
//! 当前 exe 并重启。
//!
//! 设计约束：
//! - 不接入上游更新服务器、证书或 Mirror 酱；只有构建时设置
//!   `AZURPILOT_LAUNCHER_UPDATE_URL`（或运行时同名环境变量）才会启用。
//! - 清单与安装包都必须由维护者自己托管；安装包必须提供 SHA-256。
//! - 旧版本副本负责更新监督，首页完成初始化并回报版本后才清理备份。

use anyhow::{anyhow, bail, Context, Result};
use tauri::Manager;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering as AtomicOrdering},
        Arc, Once, Mutex, MutexGuard,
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
    size: Option<u64>,
    #[serde(default)]
    platform: Option<String>,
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

static UPDATE: Mutex<()> = Mutex::new(());
fn reserve() -> Result<MutexGuard<'static, ()>> {
    UPDATE.try_lock().map_err(|_| anyhow!(rust_i18n::t!("launcher.busy").to_string()))
}

/// 设置页「检查更新」：只查询清单并比较版本，不下载。
pub(crate) fn check() -> Result<UpdateStatus> {
    let _guard = reserve()?;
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

/// 兼容从旧版升级。只有缓存恰好等于运行中的版本才清掉这一份，不递归清空用户目录。
pub(crate) fn cleanup_legacy() {
    static CLEAN: Once = Once::new();
    CLEAN.call_once(|| {
        std::thread::spawn(|| {
            let Ok(exe) = std::env::current_exe() else { return; };
            let file = updates_dir().join(format!("ALASLauncher-{}.exe", env!("CARGO_PKG_VERSION")));
            if file.is_file() && exe.with_extension("exe.old").is_file()
                && fs::read(&file).is_ok_and(|bytes| fs::read(&exe).is_ok_and(|running| running == bytes)) {
                let _ = fs::remove_file(exe.with_extension("exe.old"));
                let _ = fs::remove_file(file);
            }
        });
    });
}

fn check_and_apply(app: &tauri::AppHandle, allow_exit: &Arc<AtomicBool>, source: &str) -> Result<()> {
    let _guard = reserve()?;
    let manifest = fetch_manifest(source)?;
    let current = env!("CARGO_PKG_VERSION");
    if compare_versions(&manifest.version, current) != Ordering::Greater {
        info!("Launcher {} is already up to date", current);
        return Ok(());
    }
    let controller = app.state::<Arc<crate::launcher::Launcher>>();
    if !controller.repository_editable() { bail!(rust_i18n::t!("launcher.busy")); }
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
    let download = tempfile::Builder::new().prefix("launcher-").suffix(".part").tempfile_in(updates_dir())?.into_temp_path();
    retry_download(|| download_package(&manifest, &download))?;
    validate_platform(&download)?;
    controller.commit_launcher_update(|| crate::update_watch::prepare(&download, &manifest.version, &manifest.sha256))?;
    drop(download);
    allow_exit.store(true, AtomicOrdering::SeqCst);
    app.exit(0);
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
    validate_manifest(&manifest)?;
    if source.starts_with("https:") && !manifest.url.starts_with("https:") { bail!("更新地址不能从 HTTPS 降级"); }
    Ok(manifest)
}

fn validate_manifest(manifest: &Manifest) -> Result<()> {
    let version = &manifest.version;
    let core = version.split('-').next().unwrap_or_default();
    let url = reqwest::Url::parse(&manifest.url).context("更新地址无效")?;
    if version.len() > 96 || core.split('.').count() != 3 || !core.split('.').all(|p| p.parse::<u64>().is_ok())
        || !version.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        || !matches!(url.scheme(), "https" | "http") || !url.username().is_empty() || url.password().is_some()
        || manifest.sha256.len() != 64 || !manifest.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || manifest.size.is_some_and(|n| n == 0 || n > MAX_UPDATE_BYTES) {
        bail!("启动器更新清单格式或大小无效");
    }
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "win-x64", ("windows", "aarch64") => "win-arm64",
        ("macos", "aarch64") => "mac-arm64", ("macos", "x86_64") => "mac-x64",
        ("linux", "aarch64") => "linux-arm64", _ => "linux-x64",
    };
    if manifest.platform.as_deref().is_some_and(|name| name != platform) { bail!("更新包与当前平台不匹配"); }
    Ok(())
}

fn validate_platform(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = File::open(path)?;
        let mut header = [0; 64];
        file.read_exact(&mut header)?;
        if &header[..2] != b"MZ" { bail!("无效的 Windows 更新包"); }
        file.seek(SeekFrom::Start(u32::from_le_bytes(header[60..64].try_into().unwrap()) as u64))?;
        let mut pe = [0; 6];
        file.read_exact(&mut pe)?;
        let machine = if cfg!(target_arch = "aarch64") { 0xaa64 } else { 0x8664 };
        if &pe[..4] != b"PE\0\0" || u16::from_le_bytes([pe[4], pe[5]]) != machine {
            bail!("更新程序体系结构不匹配");
        }
    }
    #[cfg(not(windows))]
    if !path.is_file() { bail!("无法读取更新包"); }
    Ok(())
}

#[derive(Debug)]
struct Interrupted;
impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "下载中断，请稍后重试") }
}
impl std::error::Error for Interrupted {}

fn retry_download(mut attempt: impl FnMut() -> Result<()>) -> Result<()> {
    for delay in [250, 750] {
        match attempt() {
            Err(error) if error.is::<Interrupted>() => std::thread::sleep(Duration::from_millis(delay)),
            other => return other,
        }
    }
    attempt()
}

fn download_package(manifest: &Manifest, target: &Path) -> Result<()> {
    let url = &manifest.url;
    let digest = &manifest.sha256;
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
        .map_err(|_| Interrupted)?;
    let status = response.status();
    if status.is_server_error() || matches!(status.as_u16(), 408 | 429) { return Err(Interrupted.into()); }
    if status.as_u16() != 200 { bail!("启动器下载源返回 HTTP {}", status.as_u16()); }
    let declared = response.content_length();
    if response.content_length().is_some_and(|length| length > MAX_UPDATE_BYTES) { bail!("启动器更新包超过大小限制"); }
    let mut body = crate::cancel::body(response, cancel.clone());
    let mut file = File::create(target)?;
    let mut hash = Sha256::new();
    let mut received = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = std::io::Read::read(&mut body, &mut buffer).map_err(|_| Interrupted)?;
        if count == 0 { break; }
        received += count as u64;
        if received > MAX_UPDATE_BYTES { bail!("启动器更新包超过大小限制"); }
        file.write_all(&buffer[..count])?;
        hash.update(&buffer[..count]);
    }
    if received == 0 || declared.is_some_and(|n| n != received)
        || manifest.size.is_some_and(|n| n != received) { return Err(Interrupted.into()); }
    file.sync_all()?;
    if format!("{:x}", hash.finalize()) != digest.to_ascii_lowercase() {
        bail!("启动器更新包 SHA-256 校验失败");
    }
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
    fn rejects_bad_platform_and_digest_but_accepts_legacy_manifest() {
        let mut manifest: Manifest = serde_json::from_value(serde_json::json!({
            "version":"0.1.0-RedawnUI.5", "url":"http://example.invalid/app.exe", "sha256":"A".repeat(64)
        })).unwrap();
        validate_manifest(&manifest).unwrap();
        manifest.platform = Some("wrong".into());
        assert!(validate_manifest(&manifest).is_err());
        manifest.platform = None;
        manifest.version = "../../outside".into();
        assert!(validate_manifest(&manifest).is_err());
        manifest.version = "0.1.0".into();
        manifest.sha256 = "z".repeat(64);
        assert!(validate_manifest(&manifest).is_err());
    }
    #[test]
    fn single_flight_and_only_transient_downloads_are_retried() {
        let guard = reserve().unwrap();
        assert!(reserve().is_err());
        drop(guard);
        let mut calls = 0;
        retry_download(|| { calls += 1; if calls == 1 { Err(Interrupted.into()) } else { Ok(()) } }).unwrap();
        assert_eq!(calls, 2);
        assert!(retry_download(|| { calls += 1; bail!("摘要错误") }).is_err());
        assert_eq!(calls, 3);
    }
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
