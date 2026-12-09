//! 本地运行工具：优先复用现有 Git/ADB，缺失时直接从工具上游获取。
//! 不访问 AzurPilot 的 stable/mTLS 服务，不下载或覆盖后端 deploy 脚本。

use anyhow::{anyhow, bail, Context, Result};
use crate::{http_client::Client, launcher::ensure_not_cancelled, progress::SplashUpdate,
    sources::Preferences, window_util::CreateNoWindow};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{env, fs::{self, File}, io::{Read, Write}, path::{Component, Path, PathBuf},
    process::{Command, Stdio}, sync::{atomic::AtomicBool, Arc}, time::Duration};
use tracing::info;

pub(crate) const TOOLS_DIR: &str = ".azurpilot/tools";
const MAX_DOWNLOAD: u64 = 200 * 1024 * 1024;

/// 工具安装在启动器的数据目录（便携模式下位于 exe 相邻的 `.alas`），
/// 不向用户的脚本仓库写入引导文件。
pub(crate) fn tools_dir() -> PathBuf {
    crate::repository::data_dir()
}

fn executable_ready(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

pub(crate) fn configured_path(root: &Path, section: &str, key: &str) -> Option<PathBuf> {
    // 只解析所需字段；绝不输出配置文本或其中的私有远端/密码。
    let value: serde_json::Value = serde_yaml::from_str(
        &fs::read_to_string(root.join("config/deploy.yaml")).ok()?).ok()?;
    let text = value.get("Deploy")?.get(section)?.get(key)?.as_str()?;
    let path = PathBuf::from(text);
    let path = if path.is_absolute() { path } else { root.join(path) };
    executable_ready(&path).then_some(path)
}

pub(crate) fn find_on_path(name: &str) -> Option<PathBuf> {
    env::var_os("PATH").into_iter().flat_map(|p| env::split_paths(&p).collect::<Vec<_>>())
        .map(|p| p.join(name)).find(|p| executable_ready(p))
}

/// 返回现有可用工具，兼容旧 toolkit、现有配置、SourceTree 和系统工具。
pub(crate) fn available_tool(root: &Path, id: &str) -> Option<PathBuf> {
    let (name, section, key) = match id {
        "git" => (if cfg!(windows) { "git.exe" } else { "git" }, "Git", "GitExecutable"),
        "adb" => (if cfg!(windows) { "adb.exe" } else { "adb" }, "Adb", "AdbExecutable"),
        _ => return None,
    };
    let explicit = env::var_os(if id == "git" { "ALAS_GIT" } else { "ALAS_ADB" }).map(PathBuf::from);
    let mut paths = Vec::new();
    paths.extend(explicit);
    paths.extend(configured_path(root, section, key));
    if id == "git" {
        paths.extend([
            root.join("toolkit/Git/cmd/git.exe"), root.join("toolkit/Git/bin/git.exe"),
            root.join(".azurpilot/tools/git/cmd/git.exe"), root.join(".venv/Scripts/git/cmd/git.exe"),
            tools_dir().join("git/cmd/git.exe"), tools_dir().join("git/bin/git"),
            tools_dir().join("conda-tools/bin/git"), tools_dir().join("conda-tools/Library/bin/git.exe"),
        ]);
        #[cfg(windows)]
        {
            for key in ["ProgramFiles", "LOCALAPPDATA"] {
                if let Some(base) = env::var_os(key) {
                    let base = PathBuf::from(base);
                    paths.extend([base.join("Git/cmd/git.exe"), base.join("Programs/Git/cmd/git.exe"),
                        base.join("Atlassian/SourceTree/git_local/cmd/git.exe")]);
                }
            }
        }
    } else {
        paths.extend([root.join("toolkit/Lib/site-packages/adbutils/binaries/adb.exe"),
            root.join("toolkit/adb/adb.exe"), root.join(".venv/Scripts/adb.exe"),
            root.join(".azurpilot/tools/adb").join(name), tools_dir().join("adb").join(name)]);
    }
    paths.into_iter().find(|p| executable_ready(p)).or_else(|| find_on_path(name))
}

pub(crate) fn deployment_required(root: &Path) -> bool {
    available_tool(root, "git").is_none() || available_tool(root, "adb").is_none()
}

/// 为旧调用者保留签名；组件现在使用各自上游，不再接受官方更新清单。
#[allow(dead_code)]
pub(crate) fn remember_manifest(_root: &Path, _value: serde_json::Value) -> Result<()> { Ok(()) }

pub(crate) fn deploy(root: &Path, progress: &mut impl FnMut(SplashUpdate),
    cancel: Arc<AtomicBool>, _skip_update: bool, sources: &Preferences) -> Result<()> {
    install(root, progress, cancel, sources)
}
pub(crate) fn repair(root: &Path, progress: &mut impl FnMut(SplashUpdate),
    cancel: Arc<AtomicBool>, sources: &Preferences) -> Result<()> {
    // 修复只补齐启动器自己的工具；不会覆盖用户配置、Git、ADB 或 deploy 脚本。
    install(root, progress, cancel, sources)
}

fn install(root: &Path, progress: &mut impl FnMut(SplashUpdate), cancel: Arc<AtomicBool>,
    sources: &Preferences) -> Result<()> {
    ensure_not_cancelled(&cancel)?;
    let proxy = sources.normalized_proxy();
    progress(SplashUpdate::loading("检查运行工具", "优先复用现有 Git 和 ADB", 5));
    if available_tool(root, "git").is_none() {
        progress(SplashUpdate::loading("准备 Git", "从工具上游获取独立 Git", 10));
        install_git(cancel.clone(), proxy.as_deref())?;
    }
    if available_tool(root, "adb").is_none() {
        progress(SplashUpdate::loading("准备 ADB", "从 Android 官方获取 platform-tools", 60));
        install_adb(cancel.clone(), proxy.as_deref())?;
    }
    ensure_not_cancelled(&cancel)?;
    if deployment_required(root) { bail!("运行工具未完整安装，请检查下载连接后重试"); }
    progress(SplashUpdate::loading("工具准备完成", "现有脚本、配置与模拟器未作更改", 100));
    Ok(())
}

pub(crate) fn client(proxy: Option<&str>) -> Result<Client> {
    // 工具下载访问 GitHub/Google 等公网可达源，用标准 HTTPS/TCP 传输，
    // 不尝试 QUIC 或 TLS 分片，避免普通网络下“防 SNI”传输握手失败。
    let mut builder = Client::builder().standard_tls().https_only(true).connect_timeout(Duration::from_secs(15));
    if let Some(proxy) = proxy { builder = builder.proxy(proxy)?; }
    Ok(builder.timeout(Duration::from_secs(15 * 60)).user_agent("AlasLauncher/local-adaptation").build()?)
}

/// 有上游摘要时执行 SHA-256 校验；所有下载还要求 HTTPS、大小限制及完整写入。
pub(crate) fn download_file(url: &str, digest: Option<&str>, target: &Path,
    cancel: Arc<AtomicBool>, proxy: Option<&str>) -> Result<()> {
    let client = client(proxy)?;
    let response = crate::cancel::request(client.get(url), &cancel)
        .map_err(|_| anyhow!("无法连接工具下载源"))?.error_for_status()
        .map_err(|_| anyhow!("工具下载源暂不可用"))?;
    let expected_length = response.content_length();
    if expected_length.is_some_and(|n| n > MAX_DOWNLOAD) { bail!("工具下载包超过大小限制"); }
    let mut body = crate::cancel::body(response, cancel.clone());
    let mut file = File::create(target)?;
    let mut sha = Sha256::new();
    let mut received = 0u64;
    let mut bytes = [0u8; 64 * 1024];
    loop {
        ensure_not_cancelled(&cancel)?;
        let n = body.read(&mut bytes).map_err(|_| anyhow!("下载中断，请重试"))?;
        if n == 0 { break; }
        received += n as u64;
        if received > MAX_DOWNLOAD { bail!("工具下载包超过大小限制"); }
        file.write_all(&bytes[..n])?;
        sha.update(&bytes[..n]);
    }
    if received == 0 || expected_length.is_some_and(|n| received != n) { bail!("工具下载包不完整"); }
    if digest.is_some_and(|d| !format!("{:x}", sha.finalize()).eq_ignore_ascii_case(d)) {
        bail!("工具下载包 SHA-256 校验失败");
    }
    file.sync_all()?;
    Ok(())
}

/// 固定上游 micromamba 2.10.0，SHA-256 来自该正式发行的 GitHub 元数据。
/// 它只在私有目录创建 Python/Git 环境，不安装系统软件或改写 shell 配置。
pub(crate) fn ensure_micromamba(cancel: Arc<AtomicBool>, proxy: Option<&str>) -> Result<PathBuf> {
    let (asset, digest) = match (env::consts::OS, env::consts::ARCH) {
        ("windows", _) => ("micromamba-win-64.exe", "f8b4284bd4eb1134122eaf93b3ea6c7be567e596de5829e1a6f478e34e41974a"),
        ("linux", "x86_64") => ("micromamba-linux-64", "701f39c06f8e6a670a0e186c8479b9e5c0502a2f0cda6cef65d83bdd2875e8bd"),
        ("linux", "aarch64") => ("micromamba-linux-aarch64", "3bb56786e21b9b24024f599fe9185b4a59dc3f9f59937a42311ee583adbbb23c"),
        ("macos", "x86_64") => ("micromamba-osx-64", "8421462a1ef1df9f7acd114f9e2a24c1332ce4f4e29f44465b4acb44e2755172"),
        ("macos", "aarch64") => ("micromamba-osx-arm64", "c547639f5caf742236641c362746abb4a3505774753ecd08fe341643670c4c01"),
        _ => bail!("此系统架构暂不支持自动准备 Python，请在设置中选择现有兼容环境"),
    };
    let root = tools_dir();
    fs::create_dir_all(&root)?;
    let target = secure_target(&root, if cfg!(windows) { "micromamba.exe" } else { "micromamba" })?;
    if target.is_file() {
        let hash = Sha256::digest(fs::read(&target)?);
        if format!("{hash:x}") == digest { return Ok(target); }
        bail!("已有安装引导工具校验失败，请移除启动器工具目录中的 micromamba 后重试");
    }
    let temporary = tempfile::NamedTempFile::new_in(&root)?;
    download_file(&format!("https://github.com/mamba-org/micromamba-releases/releases/download/2.10.0-0/{asset}"),
        Some(digest), temporary.path(), cancel, proxy)?;
    set_executable(temporary.path())?;
    temporary.persist(&target).map_err(|e| e.error)?;
    Ok(target)
}

#[derive(Deserialize)]
struct Release { assets: Vec<Asset> }
#[derive(Deserialize)]
struct Asset { name: String, browser_download_url: String, digest: Option<String> }

fn install_git(cancel: Arc<AtomicBool>, proxy: Option<&str>) -> Result<()> {
    #[cfg(windows)]
    {
        let client = client(proxy)?;
        let body = crate::http_client::read_limited(
            client.get("https://api.github.com/repos/git-for-windows/git/releases/latest"),
            4 * 1024 * 1024, cancel.clone()).map_err(|_| anyhow!("无法读取 Git 官方发行信息"))?;
        let release: Release = serde_json::from_slice(&body).map_err(|_| anyhow!("Git 发行信息无效"))?;
        let asset = release.assets.into_iter().find(|a| a.name.starts_with("MinGit-")
            && a.name.ends_with("-busybox-64-bit.zip"))
            .ok_or_else(|| anyhow!("Git 官方暂无可用的便携安装包"))?;
        let digest = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:"))
            .filter(|d| d.len() == 64).ok_or_else(|| anyhow!("Git 发行包未提供 SHA-256 摘要"))?;
        let root = tools_dir(); fs::create_dir_all(&root)?;
        let temp = tempfile::tempdir_in(&root)?;
        let archive = temp.path().join("git.zip");
        download_file(&asset.browser_download_url, Some(digest), &archive, cancel.clone(), proxy)?;
        let staged = temp.path().join("git"); fs::create_dir(&staged)?;
        unpack_zip(&archive, &staged, None, &cancel)?;
        if !staged.join("cmd/git.exe").is_file() { bail!("Git 安装包缺少程序入口"); }
        activate(&staged, &secure_target(&root, "git")?)?;
        info!("Installed a private Git toolchain");
        Ok(())
    }
    #[cfg(unix)]
    {
        let mamba = ensure_micromamba(cancel.clone(), proxy)?;
        let target = secure_target(&tools_dir(), "conda-tools")?;
        let mut command = Command::new(mamba);
        command.args(["create", "--yes", "--no-rc", "--override-channels", "--channel", "conda-forge", "--prefix"])
            .arg(&target).arg("git").env("MAMBA_ROOT_PREFIX", tools_dir().join("mamba-cache"))
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).create_no_window();
        if !crate::setup::run_status_command(&mut command, &cancel)?.success() {
            bail!("无法自动准备 Git，请安装系统 Git 或通过 ALAS_GIT 指定已有程序");
        }
        Ok(())
    }
}

fn install_adb(cancel: Arc<AtomicBool>, proxy: Option<&str>) -> Result<()> {
    let platform = match env::consts::OS {
        "windows" => "windows", "linux" => "linux", "macos" => "darwin",
        _ => bail!("此平台暂不支持自动准备 ADB"),
    };
    let root = tools_dir(); fs::create_dir_all(&root)?;
    let temp = tempfile::tempdir_in(&root)?;
    let archive = temp.path().join("adb.zip");
    download_file(&format!("https://dl.google.com/android/repository/platform-tools-latest-{platform}.zip"),
        None, &archive, cancel.clone(), proxy)?;
    let staged = temp.path().join("adb"); fs::create_dir(&staged)?;
    unpack_zip(&archive, &staged, Some("platform-tools/"), &cancel)?;
    let adb = staged.join(if cfg!(windows) { "adb.exe" } else { "adb" });
    if !adb.is_file() { bail!("Android 官方安装包缺少 ADB"); }
    set_executable(&adb)?;
    activate(&staged, &secure_target(&root, "adb")?)?;
    info!("Installed private Android platform-tools");
    Ok(())
}

fn activate(staged: &Path, target: &Path) -> Result<()> {
    if target.exists() { bail!("工具目标目录已存在，未覆盖现有工具；请检查其配置路径"); }
    fs::rename(staged, target)?;
    Ok(())
}

fn unpack_zip(archive: &Path, destination: &Path, prefix: Option<&str>, cancel: &AtomicBool) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    let mut size = 0u64;
    let mut names = std::collections::HashSet::new();
    for i in 0..zip.len() {
        ensure_not_cancelled(cancel)?;
        let mut entry = zip.by_index(i)?;
        let name = match prefix { Some(p) => match entry.name().strip_prefix(p) {
            Some(n) => n.to_owned(), None => continue,
        }, None => entry.name().to_owned() };
        if entry.is_dir() || name.is_empty() { continue; }
        if entry.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) || !names.insert(name.to_lowercase()) {
            bail!("工具压缩包包含符号链接或重复路径");
        }
        size = size.checked_add(entry.size()).context("工具压缩包大小无效")?;
        if size > 500 * 1024 * 1024 { bail!("工具压缩包展开后过大"); }
        let target = secure_target(destination, &name)?;
        crate::fs_util::ensure_parent_dir(&target)?;
        let mut output = File::create(&target)?;
        let copied = std::io::copy(&mut entry, &mut output)?;
        if copied != entry.size() { bail!("工具压缩包不完整"); }
        #[cfg(unix)]
        { use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(entry.unix_mode().unwrap_or(0o644) & 0o777))?; }
    }
    Ok(())
}

pub(crate) fn set_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    { use std::os::unix::fs::PermissionsExt; fs::set_permissions(path, fs::Permissions::from_mode(0o755))?; }
    #[cfg(windows)]
    let _ = path;
    Ok(())
}

/// 拒绝绝对路径、父级跳转、Windows 设备路径及已有链接/重解析点。
pub(crate) fn secure_target(root: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty() || name.contains(['\\', ':', '\0']) { bail!("工具路径无效"); }
    let relative = Path::new(name);
    if relative.components().any(|p| !matches!(p, Component::Normal(_))) { bail!("工具路径无效"); }
    for segment in name.split('/') {
        let stem = segment.split('.').next().unwrap_or("").to_ascii_uppercase();
        if segment.is_empty() || segment.ends_with(['.', ' '])
            || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit()) { bail!("工具路径无效"); }
    }
    let mut path = root.to_owned();
    if fs::symlink_metadata(&path).is_ok_and(|m| crate::fs_util::is_symlink_or_reparse_point(&m)) {
        bail!("拒绝通过目录链接写入工具");
    }
    for part in relative.components() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(m) if crate::fs_util::is_symlink_or_reparse_point(&m) => bail!("拒绝通过目录链接写入工具"),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {},
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn safe_targets_reject_archive_traversal_and_device_paths() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["../outside", "/absolute", "a/../../b", "a\\b", "a:b", "NUL.txt", "COM1", "a//b"] {
            assert!(secure_target(temp.path(), name).is_err(), "{name}");
        }
        assert!(secure_target(temp.path(), "node/bin/node").is_ok());
    }
    #[test]
    fn no_official_bootstrap_files_are_required_for_existing_tools() {
        let temp = tempfile::tempdir().unwrap();
        let name = if cfg!(windows) { "adb.exe" } else { "adb" };
        fs::create_dir_all(temp.path().join(".azurpilot/tools/adb")).unwrap();
        fs::write(temp.path().join(".azurpilot/tools/adb").join(name), b"existing").unwrap();
        assert!(available_tool(temp.path(), "adb").is_some());
        assert!(!temp.path().join("deploy").exists());
    }
}
