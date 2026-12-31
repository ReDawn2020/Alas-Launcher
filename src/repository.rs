//! 可编辑的源码地址与分支。设置独立于 .git/config。
//! 更新沿用上游 `deploy.git` 的语义：fetch 后把仓库跟踪的文件强制对齐到所选
//! 分支（等价 `git reset --hard`），只覆盖仓库跟踪的文件，绝不清理未跟踪文件。
//! 原始远端只在内存中供 Git 使用；界面、日志和错误不包含 URL 凭据。
use anyhow::{anyhow, bail, Result};
use crate::{launcher::ensure_not_cancelled, task_process::TaskChild, window_util::CreateNoWindow};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::{Path, PathBuf}, process::{Command, ExitStatus, Stdio},
    sync::{atomic::AtomicBool, mpsc, Mutex}, thread, time::{Duration, Instant}};
use tracing::{info, warn};

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Repository { pub url: String, pub branch: String }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateOutcome { Updated, Current, SkippedNoRepository }

/// 安装目录里已存在的文件/记录，用于设置页确认“直接继承、不重复下载”。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DirectoryState {
    pub base: String,
    pub repository: String,
    pub data: String,
    pub has_gui: bool,
    pub has_git: bool,
    pub complete: bool,
    pub has_settings: bool,
    pub has_environment: bool,
    pub has_tools: bool,
}

pub(crate) fn inspect_directory(base: &Path) -> DirectoryState {
    let repository = base.join("Alas");
    let data = base.join(".alas");
    let has_gui = repository.join("gui.py").is_file();
    let has_git = repository.join(".git").exists();
    let manifest = repository.join("pyproject.toml").is_file() && repository.join("uv.lock").is_file()
        || repository.join("requirements.txt").is_file();
    let complete = has_gui && manifest && repository.join("module").is_dir();
    let non_empty = |path: PathBuf| fs::read_dir(path).map(|mut entries| entries.next().is_some()).unwrap_or(false);
    DirectoryState {
        base: base.display().to_string(),
        repository: repository.display().to_string(),
        data: data.display().to_string(),
        has_gui,
        has_git,
        complete,
        has_settings: data.join("launcher.db").is_file(),
        has_environment: non_empty(data.join("environments")),
        has_tools: non_empty(data.join("tools")),
    }
}


impl UpdateOutcome {
    pub(crate) fn detail(self) -> &'static str {
        match self {
            Self::Updated => "已把仓库跟踪的代码对齐到所选分支，未跟踪文件保持不变",
            Self::Current => "当前代码已是所选分支的最新版本",
            Self::SkippedNoRepository => "当前目录没有可更新的 Git 仓库，继续使用本地文件",
        }
    }
}

/// 数据目录在进程内只解析一次：设置页切换「安装目录」后必须重启才生效，
/// 避免同一个进程里一半模块用旧路径、一半用新路径。
static DATA_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub(crate) fn data_dir() -> PathBuf { DATA_DIR.get_or_init(resolve_data_dir).clone() }

fn resolve_data_dir() -> PathBuf {
    // 优先级：显式环境变量 > 设置页安装目录下的 `.alas` > 已有便携安装的 exe/.alas >
    // 系统数据目录。首次运行、还没选安装目录时不在 exe 旁创建 `.alas`。
    if let Some(path) = std::env::var_os("ALAS_LAUNCHER_DATA_DIR") { return PathBuf::from(path); }
    if let Some(root) = stored_portable_root() {
        if root.is_dir() { return root.join(".alas"); }
        // 已选过安装目录但当前不可用（磁盘未连接、目录被移动等）：回退到系统数据目录，
        // 绝不回退到 exe 旁，避免用户明确配置后又在 exe 同目录产生 `.alas`。
        warn!("Configured install directory is unavailable, using the system data directory: {}", root.display());
        return system_data_dir();
    }
    let exe = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_owned));
    if let Some(dir) = &exe {
        let legacy = dir.join(".alas");
        if legacy.is_dir() { return legacy; }
    }
    system_data_dir()
}

/// 系统级数据目录：不随 exe 位置变化，也不是用户选择的安装目录。
fn system_data_dir() -> PathBuf {
    dirs::data_local_dir().map(|p| p.join("AlasLauncher"))
        .or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(|dir| dir.join(".alas"))))
        .unwrap_or_else(|| std::env::temp_dir().join("AlasLauncher"))
}

pub(crate) fn repository_key(root: &Path) -> String {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    format!("{:x}", Sha256::digest(root.to_string_lossy().as_bytes()))[..20].to_owned()
}
fn settings_path(root: &Path) -> PathBuf { data_dir().join("repositories").join(format!("{}.json", repository_key(root))) }

/// IPC 返回值仅包含可展示的仓库地址和分支，绝不返回 HTTP 令牌/密码。
/// 只回显用户显式保存过的地址；未保存时返回构建时的默认仓库（可能为空），
/// 绝不把某个目录里已存在仓库的 origin 当作“已填写地址”自动填入。
pub(crate) fn get() -> Result<Repository> {
    let root = crate::setup::azurpilot_repo_dir();
    if let Ok(bytes) = fs::read(settings_path(&root)) {
        let mut value: Repository = serde_json::from_slice(&bytes).map_err(|_| anyhow!("仓库设置文件无效"))?;
        value.url = sanitize_url(&value.url);
        return Ok(value);
    }
    let fallback = default_repository();
    if !fallback.url.is_empty() {
        return Ok(Repository { url: sanitize_url(&fallback.url), branch: fallback.branch });
    }
    Ok(Repository { url: String::new(), branch: String::new() })
}

/// 首次启动时使用的默认仓库，构建时经 `AZURPILOT_DEFAULT_REPOSITORY` /
/// `AZURPILOT_DEFAULT_BRANCH` 指定。与老启动器一致：没有配置过仓库、目录里
/// 也没有代码时，直接按这个默认值初始化/克隆，而不是先让用户填写设置。
/// 未指定时保持为空，回到“引导用户填写”的原有行为。
fn default_repository() -> Repository {
    let url = option_env!("AZURPILOT_DEFAULT_REPOSITORY").unwrap_or("").trim().to_owned();
    let branch = option_env!("AZURPILOT_DEFAULT_BRANCH").unwrap_or("master").trim().to_owned();
    Repository { url, branch }
}

/// 设置页“安装目录”保存的便携根目录：其下同时放 `.alas`（运行数据/环境/设置）
/// 和 `Alas`（源码仓库）。
///
/// 持久化不再在 exe 旁留下 `portable-root.txt`：Windows 写当前用户注册表
/// （`HKCU\Software\ReDawn\ALASLauncher` 的 `InstallRoot`），其它平台写用户
/// 配置目录。旧的 `portable-root.txt` 会在首次读取时自动迁移到新位置并删除。
#[cfg(windows)]
const ROOT_KEY_PATH: &str = r"Software\ReDawn\ALASLauncher";
#[cfg(windows)]
const ROOT_VALUE_NAME: &str = "InstallRoot";

/// 旧版写在 exe 旁的配置文件；现在只用于一次性迁移，不再写入。
fn legacy_portable_root_file() -> PathBuf {
    std::env::current_exe().ok().and_then(|path| path.parent().map(|dir| dir.join("portable-root.txt")))
        .unwrap_or_else(|| PathBuf::from("portable-root.txt"))
}

fn read_portable_root(file: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(file).ok()?;
    let path = PathBuf::from(text.trim());
    (path.is_absolute() && path.is_dir()).then_some(path)
}

/// 把任意文件路径写成安装目录（旧格式）；仅测试与迁移复用。
#[cfg(test)]
fn write_portable_root(file: &Path, path: Option<&Path>) -> Result<Option<PathBuf>> {
    match path {
        None => {
            if let Err(error) = fs::remove_file(file) {
                if error.kind() != std::io::ErrorKind::NotFound { return Err(error.into()); }
            }
            Ok(None)
        }
        Some(path) => {
            let target = prepare_root(path)?;
            let parent = crate::fs_util::ensure_parent_dir(file)?;
            let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
            use std::io::Write;
            temporary.write_all(target.to_string_lossy().as_bytes())?;
            temporary.as_file().sync_all()?;
            temporary.persist(file).map_err(|error| error.error)?;
            Ok(Some(target))
        }
    }
}

/// 校验并准备安装目录：必须是绝对路径，创建目录与其中的 `.alas`，返回规范化路径。
fn prepare_root(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() { bail!("请选择本机绝对目录"); }
    fs::create_dir_all(path)?;
    fs::create_dir_all(path.join(".alas"))?;
    let canonical = path.canonicalize()?;
    Ok(PathBuf::from(canonical.to_string_lossy().trim_start_matches(r"\\?\").to_owned()))
}

fn read_persisted_root() -> Option<PathBuf> {
    #[cfg(windows)]
    let text = windows_registry::CURRENT_USER
        .open(ROOT_KEY_PATH)
        .ok()
        .and_then(|key| key.get_string(ROOT_VALUE_NAME).ok())?;
    #[cfg(not(windows))]
    let text = fs::read_to_string(config_root_file()).ok()?;
    let path = PathBuf::from(text.trim());
    path.is_absolute().then_some(path)
}

fn write_persisted_root(path: Option<&Path>) -> Result<()> {
    #[cfg(windows)]
    {
        let key = windows_registry::CURRENT_USER.create(ROOT_KEY_PATH)
            .map_err(|error| anyhow!("无法写入安装目录设置：{error:?}"))?;
        match path {
            Some(path) => key.set_string(ROOT_VALUE_NAME, &path.to_string_lossy())
                .map_err(|error| anyhow!("无法写入安装目录设置：{error:?}")),
            // 值不存在时 remove_value 会报错，这里的目标状态已经达成，忽略即可。
            None => { let _ = key.remove_value(ROOT_VALUE_NAME); Ok(()) }
        }
    }
    #[cfg(not(windows))]
    {
        let file = config_root_file();
        match path {
            Some(path) => {
                if let Some(parent) = file.parent() { fs::create_dir_all(parent)?; }
                fs::write(&file, path.to_string_lossy().as_bytes())?;
                Ok(())
            }
            None => {
                if let Err(error) = fs::remove_file(&file) {
                    if error.kind() != std::io::ErrorKind::NotFound { return Err(error.into()); }
                }
                Ok(())
            }
        }
    }
}

/// 非 Windows 平台的安装目录设置文件：位于用户配置目录，不在 exe 旁。
#[cfg(not(windows))]
fn config_root_file() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| std::env::temp_dir())
        .join("alaslauncher")
        .join("install-root")
}

/// 进程内缓存；保存后立即刷新，下一次启动才真正切换数据目录/仓库位置。
static STORED_ROOT: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

fn load_stored_root() -> Option<PathBuf> {
    if let Some(root) = read_persisted_root() { return Some(root); }
    // 迁移旧版 exe 旁 `portable-root.txt`：写入新位置成功后删除旧文件。
    let legacy_file = legacy_portable_root_file();
    let legacy = read_portable_root(&legacy_file)?;
    if write_persisted_root(Some(&legacy)).is_ok() {
        match fs::remove_file(&legacy_file) {
            Ok(()) => info!("Migrated legacy portable-root.txt to the launcher settings store"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => warn!("Failed to remove legacy portable-root.txt: {error}"),
        }
    }
    Some(legacy)
}

/// 已保存的安装目录，不要求当前可用（可能被移动或所在磁盘未连接）。
pub(crate) fn stored_portable_root() -> Option<PathBuf> {
    let mut cache = STORED_ROOT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.is_none() { *cache = Some(load_stored_root()); }
    cache.clone().unwrap_or(None)
}

/// 已保存且当前可用的安装目录。
pub(crate) fn saved_portable_root() -> Option<PathBuf> { stored_portable_root().filter(|path| path.is_dir()) }

/// 保存或清除“安装目录”。传空路径表示清除，回到自动发现。
/// 切换目录时把当前设置库与仓库选择复制到新 `.alas`，避免设置丢失。
pub(crate) fn save_portable_root(path: Option<&Path>) -> Result<Option<PathBuf>> {
    let current = data_dir();
    let saved = match path {
        None => {
            write_persisted_root(None)?;
            let _ = fs::remove_file(legacy_portable_root_file());
            None
        }
        Some(path) => {
            let target = prepare_root(path)?;
            write_persisted_root(Some(&target))?;
            // 设置已经写入新位置，旧版文件不再需要。
            let _ = fs::remove_file(legacy_portable_root_file());
            Some(target)
        }
    };
    *STORED_ROOT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(saved.clone());
    if let Some(root) = &saved {
        let target = root.join(".alas");
        if current != target && target.is_dir() {
            let database = current.join("launcher.db");
            if database.is_file() && !target.join("launcher.db").exists() {
                let _ = fs::copy(&database, target.join("launcher.db"));
            }
            let repositories = current.join("repositories");
            if repositories.is_dir() {
                let _ = fs::create_dir_all(target.join("repositories"));
                if let Ok(entries) = fs::read_dir(&repositories) {
                    for entry in entries.flatten() {
                        let destination = target.join("repositories").join(entry.file_name());
                        if entry.path().is_file() && !destination.exists() { let _ = fs::copy(entry.path(), destination); }
                    }
                }
            }
        }
    }
    Ok(saved)
}

pub(crate) fn set(value: Repository) -> Result<Repository> {
    set_at(&crate::setup::azurpilot_repo_dir(), value)
}

/// 仓库是否已可用：目录里已有 `gui.py`，或已经选过安装目录。
/// 首次运行（没有代码、也没选安装目录）返回 false，界面会先打开设置让用户选安装目录；
/// 选定之前启动器不会创建 `.alas` / `Alas`。
pub(crate) fn configured() -> bool {
    let root = crate::setup::azurpilot_repo_dir();
    if root.join("gui.py").is_file() { return true; }
    saved_portable_root().is_some()
}

fn get_at(root: &Path) -> Result<Repository> {
    if let Ok(bytes) = fs::read(settings_path(root)) {
        let mut value: Repository = serde_json::from_slice(&bytes).map_err(|_| anyhow!("仓库设置文件无效"))?;
        value.url = sanitize_url(&value.url);
        return Ok(value);
    }
    let cancel = AtomicBool::new(false);
    if let Some(git) = crate::components::available_tool(root, "git") {
        let url = origin(root, &git, &cancel).unwrap_or_default();
        let branch = current_branch(root, &git, &cancel).unwrap_or_default();
        return Ok(Repository { url: sanitize_url(&url), branch });
    }
    Ok(Repository { url: String::new(), branch: String::new() })
}

/// 读取落盘的完整仓库设置（含 HTTP 凭据），仅供 Git 操作内部使用，
/// 绝不回传界面或写入日志。
fn get_raw_at(root: &Path) -> Result<Repository> {
    if let Ok(bytes) = fs::read(settings_path(root)) {
        let value: Repository = serde_json::from_slice(&bytes).map_err(|_| anyhow!("仓库设置文件无效"))?;
        return Ok(value);
    }
    get_at(root)
}

fn set_at(root: &Path, value: Repository) -> Result<Repository> {
    validate_branch(value.branch.trim())?;
    validate_url(value.url.trim())?;
    // 保留完整 URL（含私有库的 HTTP 凭据），仅剔除查询参数与片段；
    // 凭据落盘后不回显到界面，也不进入日志。Git 操作经 get_raw 读取完整地址。
    let stored = Repository { url: strip_query_fragment(value.url.trim()), branch: value.branch.trim().to_owned() };
    // 同步写入 Alas 自己的 deploy.yaml，避免用户在启动器与 WebUI 两处重复填写。
    // 写失败时不保存启动器设置，防止两处配置分叉。
    sync_deploy_yaml(root, &stored)?;
    let path = settings_path(root);
    let parent = crate::fs_util::ensure_parent_dir(&path)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    use std::io::Write;
    temporary.write_all(&serde_json::to_vec_pretty(&stored)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(&path).map_err(|e| e.error)?;
    info!("Saved repository selection; it will apply on the next launch");
    // 返回给界面的仍然是脱敏后的地址，避免凭据显示在屏幕上。
    Ok(Repository { url: sanitize_url(&stored.url), branch: stored.branch })
}

fn origin(root: &Path, git: &Path, cancel: &AtomicBool) -> Option<String> {
    let result = run_git(git, root, &["remote", "get-url", "origin"], cancel, None).ok()?;
    result.success().then(|| result.text()).filter(|s| !s.is_empty())
}
fn current_branch(root: &Path, git: &Path, cancel: &AtomicBool) -> Option<String> {
    let result = run_git(git, root, &["symbolic-ref", "--quiet", "--short", "HEAD"], cancel, None).ok()?;
    result.success().then(|| result.text()).filter(|s| !s.is_empty())
}

fn validate_branch(branch: &str) -> Result<()> {
    if branch.is_empty() || branch.starts_with(['-', '/', '.']) || branch.ends_with(['/', '.'])
        || branch.contains([' ', '\\', '~', '^', ':', '?', '*', '[']) || branch.contains("..")
        || branch.contains("@{") || branch.contains("//") || branch == "@" || branch.len() > 240
        || branch.chars().any(char::is_control)
        || branch.split('/').any(|p| p.is_empty() || p.starts_with('.') || p.ends_with(".lock")) {
        bail!("分支名称无效，请填写普通 Git 分支名");
    }
    Ok(())
}
fn validate_url(value: &str) -> Result<()> {
    if value.is_empty() || value.starts_with('-') || value.chars().any(char::is_control) || value.len() > 4096 {
        bail!("仓库地址无效");
    }
    if value.contains("://") {
        let url = reqwest::Url::parse(value).map_err(|_| anyhow!("仓库地址格式不正确"))?;
        if !matches!(url.scheme(), "http" | "https" | "ssh" | "git" | "file") { bail!("仓库地址协议不受支持"); }
        if url.scheme() != "file" && url.host_str().is_none() { bail!("仓库地址缺少服务器名称"); }
    } else if value.contains("::") {
        bail!("仓库地址不支持 Git remote helper");
    } else if !Path::new(value).is_absolute() {
        let Some((host, path)) = value.split_once(':') else { bail!("请填写完整仓库地址或绝对目录"); };
        if host.is_empty() || host.contains(['/', '\\', ' ']) || path.is_empty() { bail!("仓库 SSH 地址无效"); }
    }
    Ok(())
}

/// 仅剥离查询参数与片段，保留 userinfo（HTTP 凭据）供私有库认证使用。
/// 与 `sanitize_url` 不同，这里**保留**用户名密码，只去掉 `?query` 和 `#fragment`。
fn strip_query_fragment(value: &str) -> String {
    if value.contains("://") {
        if let Ok(mut url) = reqwest::Url::parse(value) {
            url.set_query(None); url.set_fragment(None);
            return url.to_string().trim_end_matches('/').to_owned();
        }
        return String::new();
    }
    // Git 的 scp 风格 URL 没有 query/fragment 概念；仍去掉可能的 `?`/`#`。
    value.split(['?', '#']).next().unwrap_or("").trim().to_owned()
}

/// HTTP/SSH URL 的 userinfo、查询参数和片段一律移除，不把令牌回传界面。
pub(crate) fn sanitize_url(value: &str) -> String {
    if value.contains("://") {
        if let Ok(mut url) = reqwest::Url::parse(value) {
            let ssh_user = (url.scheme() == "ssh").then(|| url.username().to_owned());
            let _ = url.set_username(ssh_user.as_deref().unwrap_or(""));
            let _ = url.set_password(None);
            url.set_query(None); url.set_fragment(None);
            return url.to_string().trim_end_matches('/').to_owned();
        }
        return String::new();
    }
    // Git 的 scp 风格 URL 没有密码字段；去掉额外的查询/片段。
    value.split(['?', '#']).next().unwrap_or("").trim().to_owned()
}

pub(crate) fn update(root: &Path, cancel: &AtomicBool, proxy: Option<&str>) -> Result<UpdateOutcome> {
    let git = crate::components::available_tool(root, "git").ok_or_else(|| anyhow!("尚未准备 Git"))?;
    let saved = settings_path(root).is_file();
    let configured = if saved { Some(get_raw_at(root)?) } else { None };
    let selected = match configured {
        // json 里保存的是完整地址（含 HTTP 凭据，见 set_at/get_raw_at），
        // 直接使用；不要用 .git/config 的 origin 覆盖，否则会把私有库的
        // 用户名密码（git 写入 origin 时已剥离）丢失，导致认证失败。
        Some(selection) => selection,
        // 与上游 deploy.git 一致：还没在启动器里保存过仓库设置时，沿用 Alas
        // 自己的 config/deploy.yaml 里 Git.Repository / Git.Branch；仍没有时用
        // 构建时的默认仓库（老启动器的首次部署方案），最后才退回 origin 与当前分支。
        None => deploy_selection(root).or_else(|| {
            let fallback = default_repository();
            (!fallback.url.is_empty()).then_some(fallback)
        }).unwrap_or_else(|| Repository {
            url: origin(root, &git, cancel).unwrap_or_default(),
            branch: current_branch(root, &git, cancel).unwrap_or_default(),
        }),
    };
    let outcome = update_at(root, &git, &selected, cancel, proxy)?;
    // 启动器保存的设置是权威来源；对齐代码后再校准 Alas 的 deploy.yaml，
    // 让 WebUI 与仓库自带脚本看到同一组地址与分支，用户不必两处填写。
    if saved {
        if let Err(error) = sync_deploy_yaml(root, &selected) {
            warn!("Failed to sync config/deploy.yaml: {error}");
        }
    }
    Ok(outcome)
}

/// 仅接受当前提交带的入口，避免切换分支后误用未跟踪的产物。
pub(crate) fn use_bundled_frontend(root: &Path, cancel: &AtomicBool) -> Result<bool> {
    ensure_not_cancelled(cancel)?;
    let dist = root.join("frontend/dist");
    if !root.join(".git").exists() { return Ok(frontend_ready(&dist)); }
    let Some(git) = crate::components::available_tool(root, "git") else { return Ok(false); };
    let entry = run_git(&git, root, &["ls-tree", "--name-only", "HEAD", "--", "frontend/dist/index.html"], cancel, None)?;
    if !entry.success() || entry.text() != "frontend/dist/index.html" { return Ok(false); }
    if frontend_ready(&dist) { return Ok(true); }
    // 限于工作树中的已跟踪前端文件，不删除其他文件、不改暂存区、不访问远端。
    let restored = run_git(&git, root, &["restore", "--source=HEAD", "--worktree", "--overlay", "--", "frontend/dist"], cancel, None)?;
    Ok(restored.success() && frontend_ready(&dist))
}

/// 检查 Vite 入口及直接依赖，不遍历图片库或前端源码。
pub(crate) fn frontend_ready(dist: &Path) -> bool {
    let Ok(html) = fs::read_to_string(dist.join("index.html")) else { return false; };
    let mut script = false;
    for tag in html.split('<').skip(1) {
        let Some((tag, _)) = tag.split_once('>') else { continue; };
        let attr = if tag.starts_with("script ") { "src=" } else if tag.starts_with("link ") { "href=" } else { continue; };
        let Some((_, value)) = tag.split_once(attr) else { continue; };
        let path = value.trim_start_matches(['"', '\'']).split(['"', '\'', '?', '#']).next().unwrap_or_default();
        let path = path.strip_prefix("./").or_else(|| path.strip_prefix('/')).unwrap_or(path);
        if !path.starts_with("assets/") { continue; }
        if !Path::new(path).components().all(|part| matches!(part, std::path::Component::Normal(_)))
            || !dist.join(path).metadata().is_ok_and(|file| file.is_file() && file.len() > 0) {
            return false;
        }
        script |= attr == "src=" && (path.ends_with(".js") || path.ends_with(".mjs"));
    }
    script
}

/// 读取 Alas `config/deploy.yaml` 中的 Git.Repository / Git.Branch。
/// 与 `deploy.git` 使用同一份配置，不打印地址中的凭据。
fn deploy_selection(root: &Path) -> Option<Repository> {
    let value: serde_json::Value = serde_yaml::from_str(
        &fs::read_to_string(root.join("config/deploy.yaml")).ok()?).ok()?;
    let git = value.get("Deploy")?.get("Git")?;
    let url = git.get("Repository")?.as_str()?.trim();
    let branch = git.get("Branch")?.as_str()?.trim();
    (!url.is_empty() && !branch.is_empty()).then(|| Repository { url: url.to_owned(), branch: branch.to_owned() })
}

/// 把启动器里填写的仓库地址/分支同步写入 Alas 自己的 `config/deploy.yaml`
/// （`Deploy.Git.Repository` / `Deploy.Git.Branch`），用户不必在启动器和 WebUI
/// 两处重复填写。文件不存在（仓库还没部署）时什么都不做；只改这两行，其余配置、
/// 注释与缩进原样保留。返回是否写入了文件。
fn sync_deploy_yaml(root: &Path, value: &Repository) -> Result<bool> {
    let path = root.join("config/deploy.yaml");
    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let updated = apply_deploy_git_lines(&content, value);
    if updated == content { return Ok(true); }
    let directory = path.parent().ok_or_else(|| anyhow!("部署配置路径无效"))?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    use std::io::Write;
    temporary.write_all(updated.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary.persist(&path).map_err(|error| error.error)?;
    info!("Synced repository selection into config/deploy.yaml");
    Ok(true)
}

/// 逐行替换 `Deploy.Git` 下的 `Repository` 与 `Branch`，保留注释、缩进与其它配置。
/// 缺少 `Deploy:` / `Git:` 结构时不做猜测，原样返回。
fn apply_deploy_git_lines(content: &str, value: &Repository) -> String {
    let mut lines: Vec<String> = content.lines().map(str::to_owned).collect();
    let Some((deploy_index, deploy_indent)) = lines.iter().enumerate()
        .find(|(_, line)| line.trim_end() == "Deploy:")
        .map(|(index, line)| (index, indent_of(line))) else { return content.to_owned(); };
    let mut git = None;
    for index in deploy_index + 1..lines.len() {
        let line = &lines[index];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') { continue; }
        if indent_of(line) <= deploy_indent { break; }
        if trimmed == "Git:" { git = Some((index, indent_of(line))); break; }
    }
    let Some((git_index, git_indent)) = git else { return content.to_owned(); };
    let mut end = git_index + 1;
    while end < lines.len() {
        let line = &lines[end];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') { end += 1; continue; }
        if indent_of(line) <= git_indent { break; }
        end += 1;
    }
    let mut replaced_repository = false;
    let mut replaced_branch = false;
    for index in git_index + 1..end {
        let trimmed = lines[index].trim_start();
        if trimmed.starts_with("Repository:") && !replaced_repository {
            let indent = " ".repeat(indent_of(&lines[index]));
            lines[index] = format!("{indent}Repository: {}", yaml_scalar(&value.url));
            replaced_repository = true;
        } else if trimmed.starts_with("Branch:") && !replaced_branch {
            let indent = " ".repeat(indent_of(&lines[index]));
            lines[index] = format!("{indent}Branch: {}", yaml_scalar(&value.branch));
            replaced_branch = true;
        }
    }
    let key_indent = " ".repeat(git_indent + 2);
    let mut inserted = Vec::new();
    if !replaced_repository { inserted.push(format!("{key_indent}Repository: {}", yaml_scalar(&value.url))); }
    if !replaced_branch { inserted.push(format!("{key_indent}Branch: {}", yaml_scalar(&value.branch))); }
    for (offset, line) in inserted.into_iter().enumerate() { lines.insert(end + offset, line); }
    // 保留原文件的换行风格，避免一次同步把整份配置的换行全改掉。
    let newline = if content.contains("\r\n") { "\r\n" } else { "\n" };
    let mut updated = lines.join(newline);
    if content.ends_with('\n') { updated.push_str(newline); }
    updated
}

fn indent_of(line: &str) -> usize { line.len() - line.trim_start().len() }

/// 只在必要时给 YAML 标量加单引号，尽量保持与部署模板一致的写法。
fn yaml_scalar(value: &str) -> String {
    let plain = value.chars().next().is_some_and(|first| first.is_ascii_alphanumeric())
        && value.chars().all(|character| character.is_ascii_alphanumeric() || "/._:@+=-%~,()".contains(character));
    if plain { value.to_owned() } else { format!("'{}'", value.replace('\'', "''")) }
}

#[derive(Debug)]
pub(crate) struct RepositoryUnavailable;
impl std::fmt::Display for RepositoryUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", rust_i18n::t!("launcher.repository_unavailable"))
    }
}
impl std::error::Error for RepositoryUnavailable {}

fn update_at(root: &Path, git: &Path, selected: &Repository, cancel: &AtomicBool, proxy: Option<&str>) -> Result<UpdateOutcome> {
    ensure_not_cancelled(cancel)?;
    let repository = run_git(git, root, &["rev-parse", "--is-inside-work-tree"], cancel, proxy)?;
    if !repository.success() || repository.text() != "true" {
        // 有本地源码但不是 Git 仓库时不会初始化或覆盖它。
        if root.join("gui.py").is_file() || selected.url.is_empty() { return Ok(UpdateOutcome::SkippedNoRepository); }
        validate_url(&selected.url)?; validate_branch(&selected.branch)?;
        if fs::read_dir(root)?.next().is_some() { bail!("目标目录已有文件，未覆盖；请选择空目录或现有 Alas 仓库"); }
        let result = run_git(git, root, &["clone", "--single-branch", "--branch", &selected.branch, "--", &selected.url, "."], cancel, proxy)?;
        if !result.success() { return Err(RepositoryUnavailable.into()); }
        return Ok(UpdateOutcome::Updated);
    }
    if selected.url.is_empty() || selected.branch.is_empty() { return Ok(UpdateOutcome::SkippedNoRepository); }
    validate_url(&selected.url)?; validate_branch(&selected.branch)?;
    let top = checked_git(git, root, &["rev-parse", "--show-toplevel"], cancel, None, "无法确认仓库根目录")?.text();
    if !crate::setup::same_path(&fs::canonicalize(root)?, &fs::canonicalize(top)?) {
        bail!("安装目录位于另一个 Git 仓库内，已停止更新。请选择独立的 ALAS 仓库。");
    }
    let git_dir = PathBuf::from(checked_git(git, root, &["rev-parse", "--absolute-git-dir"], cancel, None, "无法确认 Git 目录")?.text());
    let started = Instant::now();
    let fetched = run_git(git, root, &["-c", "fetch.recurseSubmodules=false", "-c", "gc.auto=0", "fetch", "--no-tags", "--no-recurse-submodules", "--", &selected.url, &selected.branch], cancel, proxy)?;
    if !fetched.success() { return Err(RepositoryUnavailable.into()); }
    info!(elapsed_ms = started.elapsed().as_millis() as u64, "Repository fetch completed");
    let aligned = Instant::now();
    let local = |args: &[&str]| checked_git(git, root, args, cancel, None, "无法确认本地代码状态，已停止更新");
    wait_for_git(&git_dir, &selected.branch, cancel)?;
    let initial = local(&["rev-parse", "HEAD"])?.text();
    let head = local(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"])?.text();
    // 只有在拉取后发现版本、分支和跟踪文件都一致时才省去重复检出。
    if initial == head && local(&["branch", "--show-current"])?.text() == selected.branch
        && run_git(git, root, &["diff-index", "--quiet", "HEAD", "--"], cancel, None)?.success() {
        // 暂存内容可能与工作区相互抵消，暂存区也必须与 HEAD 一致。
        if run_git(git, root, &["diff-index", "--cached", "--quiet", "HEAD", "--"], cancel, None)?.success() {
            info!("Repository current, skipping checkout");
            return Ok(UpdateOutcome::Current);
        }
    }
    // 只检查新加入的路径。普通未跟踪文件（含被忽略的数据库）不移动、不备份、不清理。
    let incoming = local(&["diff", "--cached", "-R", "--name-only", "-z", "--no-renames", "--diff-filter=A", &head, "--"])?;
    for raw in incoming.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let relative = Path::new(std::str::from_utf8(raw)?);
        if !relative.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
            bail!("新版本文件路径无效");
        }
        let target = root.join(relative);
        for parent in target.ancestors().skip(1).take_while(|p| *p != root) {
            if parent.is_symlink() || parent.is_file() {
                bail!("新版目录与本地文件或链接冲突，请先移走 {}", parent.display());
            }
        }
        let meta = match target.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        // 本地构建产生的网页文件由仓库的预构建版本替换，避免旧产物卡住拉取。
        if meta.is_file() && (relative == Path::new("frontend/dist/index.html")
            || relative.starts_with("frontend/dist/assets")) {
            continue;
        }
        bail!("新版文件与本地未跟踪路径冲突，已保留原文件，请检查 {}", target.display());
    }
    wait_for_git(&git_dir, &selected.branch, cancel)?;
    if local(&["rev-parse", "HEAD"])?.text() != initial {
        bail!("更新期间本地提交发生变化，请重试");
    }
    // 与原有启动器一致，直接对齐所选提交，不执行 clean，也不依赖 stash 或恢复点。
    checked_git(git, root, &["checkout", "-f", "-B", &selected.branch, &head], cancel, proxy,
        "无法对齐到所选分支，请检查本地文件占用或 Git 状态后重试")?;
    info!(elapsed_ms = aligned.elapsed().as_millis() as u64, "Repository aligned to the selected branch without cleaning untracked files");
    Ok(if initial == head { UpdateOutcome::Current } else { UpdateOutcome::Updated })
}

fn wait_for_git(dir: &Path, branch: &str, cancel: &AtomicBool) -> Result<()> {
    let common = fs::read_to_string(dir.join("commondir")).map(|p| dir.join(p.trim())).unwrap_or_else(|_| dir.to_owned());
    let paths = [dir.join("index.lock"), dir.join("HEAD.lock"), dir.join("MERGE_HEAD"), dir.join("CHERRY_PICK_HEAD"),
        dir.join("rebase-apply"), dir.join("rebase-merge"), dir.join("REVERT_HEAD"), common.join("packed-refs.lock"),
        common.join("refs/heads").join(format!("{branch}.lock"))];
    let start = Instant::now();
    while let Some(path) = paths.iter().find(|p| p.symlink_metadata().is_ok()) {
        ensure_not_cancelled(cancel)?;
        if start.elapsed() >= Duration::from_secs(2) { bail!("Git 操作尚未完成，已保留 {}。请确认其他 Git 任务结束后重试。", path.display()); }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

struct GitOutput { status: ExitStatus, stdout: Vec<u8> }
impl GitOutput { fn success(&self) -> bool { self.status.success() } fn text(&self) -> String { String::from_utf8_lossy(&self.stdout).trim().to_owned() } }
fn checked_git(git: &Path, root: &Path, args: &[&str], cancel: &AtomicBool, proxy: Option<&str>, message: &'static str) -> Result<GitOutput> {
    let result = run_git(git, root, args, cancel, proxy)?;
    if !result.success() { bail!(message); }
    Ok(result)
}
fn run_git(git: &Path, root: &Path, args: &[&str], cancel: &AtomicBool, proxy: Option<&str>) -> Result<GitOutput> {
    let mut command = Command::new(git);
    command.arg("-C").arg(root).args(args).env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).create_no_window();
    // 只对本次网络命令生效，持续传输的大仓库仍保留原有总时限。
    if args.contains(&"fetch") || args.first() == Some(&"clone") {
        command.env("GIT_HTTP_LOW_SPEED_LIMIT", "1").env("GIT_HTTP_LOW_SPEED_TIME", "20");
    }
    // 用户启用本地代理时，让 Git 的 http/https 传输经代理出网（ssh 传输不受影响）。
    if let Some(proxy) = proxy {
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            command.env(key, proxy);
        }
        command.env("NO_PROXY", "127.0.0.1,localhost").env("no_proxy", "127.0.0.1,localhost");
    }
    // 输出可能包含远端中的凭据，只有受限 stdout 返回内部，绝不写日志/错误。
    let mut child = TaskChild::spawn(&mut command).map_err(|_| anyhow!("无法运行 Git"))?;
    let stdout = child.take_stdout().ok_or_else(|| anyhow!("无法读取 Git 状态"))?;
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::spawn(move || { let mut data = Vec::new(); let result = stdout.take(2 * 1024 * 1024 + 1).read_to_end(&mut data).map(|_| data); let _ = sender.send(result); });
    let deadline = Instant::now() + Duration::from_secs(5 * 60);
    loop {
        ensure_not_cancelled(cancel)?;
        if let Some(status) = child.try_wait().map_err(|_| anyhow!("无法读取 Git 进程状态"))? {
            let stdout = receiver.recv_timeout(Duration::from_secs(2)).map_err(|_| anyhow!("读取 Git 输出超时"))??;
            if stdout.len() > 2 * 1024 * 1024 { bail!("Git 返回的文件列表过大，已停止更新"); }
            return Ok(GitOutput { status, stdout });
        }
        if Instant::now() >= deadline {
            if args.contains(&"fetch") || args.first() == Some(&"clone") { return Err(RepositoryUnavailable.into()); }
            bail!("Git 操作超时，已停止任务");
        }
        thread::sleep(Duration::from_millis(15));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn git() -> PathBuf { crate::components::available_tool(Path::new("."), "git").expect("Git is required for repository tests") }
    fn cmd(root: &Path, args: &[&str]) -> String {
        let output = Command::new(git()).arg("-C").arg(root).args(args).create_no_window().output().unwrap();
        assert!(output.status.success(), "test git command failed"); String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }
    fn commit(root: &Path, text: &str) { fs::write(root.join("tracked.txt"), text).unwrap(); cmd(root, &["add", "."]); cmd(root, &["-c", "user.name=Test", "-c", "user.email=test@invalid", "commit", "-qm", "fixture"]); }
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap(); let source = temp.path().join("source"); let local = temp.path().join("local"); fs::create_dir(&source).unwrap();
        cmd(&source, &["init", "-b", "main"]); commit(&source, "one");
        cmd(temp.path(), &["clone", source.to_str().unwrap(), local.to_str().unwrap()]);
        (temp, source, local)
    }
    #[test]
    fn bundled_frontend_uses_current_commit_and_restores_missing_assets_only_in_dist() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dist = root.join("frontend/dist");
        let cancel = AtomicBool::new(false);
        fs::create_dir_all(dist.join("assets")).unwrap();
        fs::write(dist.join("index.html"), r#"<script src="./assets/main.js"></script><link href='/assets/main.css?v=1'>"#).unwrap();
        fs::write(dist.join("assets/main.js"), "bundle").unwrap();
        assert!(!use_bundled_frontend(root, &cancel).unwrap());
        fs::write(dist.join("assets/main.css"), "css").unwrap();
        assert!(use_bundled_frontend(root, &cancel).unwrap());
        cmd(root, &["init", "-b", "main"]);
        cmd(root, &["-c", "user.name=Test", "-c", "user.email=test@invalid", "commit", "--allow-empty", "-qm", "empty"]);
        assert!(!use_bundled_frontend(root, &cancel).unwrap());
        commit(root, "bundle");
        fs::write(root.join("tracked.txt"), "keep").unwrap();
        fs::write(dist.join("extra"), "keep").unwrap();
        fs::remove_file(dist.join("assets/main.js")).unwrap();
        assert!(use_bundled_frontend(root, &cancel).unwrap());
        assert_eq!(fs::read_to_string(root.join("tracked.txt")).unwrap(), "keep");
        assert!(dist.join("extra").is_file());
        assert!(use_bundled_frontend(root, &AtomicBool::new(true)).is_err());
    }
    #[test]
    fn display_and_saved_url_remove_credentials_queries_and_fragments() {
        assert_eq!(sanitize_url("https://secret:password@example.invalid/repo.git?token=private#fragment"), "https://example.invalid/repo.git");
        assert_eq!(sanitize_url("http://secret@example.invalid/repo.git"), "http://example.invalid/repo.git");
        for branch in ["-x", "main..bad", "a.lock", "a/../b", "a b", "main\n"] { assert!(validate_branch(branch).is_err()); }
        assert!(validate_url("ext::echo secret").is_err());
    }
    #[test]
    fn repository_settings_are_synced_into_deploy_yaml() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("config")).unwrap();
        let path = temp.path().join("config/deploy.yaml");
        fs::write(&path, "Deploy:\n  Git:\n    # 仓库\n    Repository: http://old/repo.git\n    Branch: master\n    AutoUpdate: true\n  Python:\n    PythonExecutable: ./toolkit/python.exe\n").unwrap();
        let value = Repository { url: "http://user:pass@example.invalid:3000/ReDawn/alas.git".into(), branch: "ReDawnUI".into() };
        assert!(sync_deploy_yaml(temp.path(), &value).unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("Repository: http://user:pass@example.invalid:3000/ReDawn/alas.git"));
        assert!(text.contains("Branch: ReDawnUI"));
        assert!(!text.contains("Branch: master"));
        assert!(text.contains("# 仓库") && text.contains("AutoUpdate: true"));
        assert!(text.contains("PythonExecutable: ./toolkit/python.exe"));
        let parsed: serde_json::Value = serde_yaml::from_str(&text).unwrap();
        assert_eq!(parsed["Deploy"]["Git"]["Repository"], serde_json::json!(value.url));
        assert_eq!(parsed["Deploy"]["Git"]["Branch"], "ReDawnUI");
    }
    #[test]
    fn missing_branch_is_inserted_under_git_without_touching_other_sections() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("config")).unwrap();
        let path = temp.path().join("config/deploy.yaml");
        fs::write(&path, "Deploy:\n  Git:\n    Repository: http://old/repo.git\n  Python:\n    PythonExecutable: ./toolkit/python.exe\n").unwrap();
        let value = Repository { url: "http://new/repo.git".into(), branch: "main".into() };
        assert!(sync_deploy_yaml(temp.path(), &value).unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("    Repository: http://new/repo.git"));
        assert!(text.contains("    Branch: main"));
        assert!(text.find("Branch: main").unwrap() < text.find("  Python:").unwrap());
        let parsed: serde_json::Value = serde_yaml::from_str(&text).unwrap();
        assert_eq!(parsed["Deploy"]["Git"]["Branch"], "main");
        assert_eq!(parsed["Deploy"]["Python"]["PythonExecutable"], "./toolkit/python.exe");
    }
    #[test]
    fn deploy_yaml_is_not_created_when_absent() {
        let temp = tempfile::tempdir().unwrap();
        let value = Repository { url: "http://example.invalid/repo.git".into(), branch: "main".into() };
        assert!(!sync_deploy_yaml(temp.path(), &value).unwrap());
        assert!(!temp.path().join("config/deploy.yaml").exists());
    }
    #[test]
    fn synced_values_with_special_characters_stay_valid_yaml() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("config")).unwrap();
        let path = temp.path().join("config/deploy.yaml");
        fs::write(&path, "Deploy:\n  Git:\n    Repository: http://old/repo.git\n    Branch: master\n").unwrap();
        let value = Repository { url: "https://example.invalid/a#b c.git".into(), branch: "tok#en".into() };
        assert!(sync_deploy_yaml(temp.path(), &value).unwrap());
        let parsed: serde_json::Value = serde_yaml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed["Deploy"]["Git"]["Repository"], serde_json::json!(value.url));
        assert_eq!(parsed["Deploy"]["Git"]["Branch"], "tok#en");
    }
    #[test]
    fn syncing_keeps_the_original_line_endings() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("config")).unwrap();
        let path = temp.path().join("config/deploy.yaml");
        fs::write(&path, "Deploy:\r\n  Git:\r\n    Repository: http://old/repo.git\r\n    Branch: master\r\n").unwrap();
        let value = Repository { url: "http://new/repo.git".into(), branch: "main".into() };
        assert!(sync_deploy_yaml(temp.path(), &value).unwrap());
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("\r\n").count(), 4);
        assert!(!text.replace("\r\n", "").contains('\n'));
        assert!(text.contains("Branch: main"));
    }
    #[test]
    fn empty_directory_is_cloned_from_the_selected_repository() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir(&source).unwrap();
        cmd(&source, &["init", "-b", "main"]);
        commit(&source, "one");
        let local = temp.path().join("local");
        fs::create_dir(&local).unwrap();
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::Updated);
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "one");
    }
    #[test]
    fn portable_root_round_trips_creates_data_dir_and_rejects_relative_paths() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("portable-root.txt");
        let target = temp.path().join("portable");
        fs::create_dir_all(&target).unwrap();
        assert!(write_portable_root(&file, Some(Path::new("relative-dir"))).is_err());
        let saved = write_portable_root(&file, Some(&target)).unwrap().unwrap();
        assert!(saved.is_absolute());
        assert!(target.join(".alas").is_dir());
        assert_eq!(read_portable_root(&file).unwrap(), saved);
        write_portable_root(&file, None).unwrap();
        assert!(read_portable_root(&file).is_none());
    }
    #[test]
    fn install_root_is_prepared_with_a_private_data_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("install");
        assert!(prepare_root(Path::new("relative")).is_err());
        let prepared = prepare_root(&root).unwrap();
        assert!(prepared.is_absolute());
        assert!(root.join(".alas").is_dir());
    }
    #[test]
    fn deploy_config_selection_matches_the_upstream_updater() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("config")).unwrap();
        fs::write(temp.path().join("config/deploy.yaml"),
            "Deploy:\n  Git:\n    Repository: https://example.invalid/repo.git\n    Branch: ReDawnUI\n").unwrap();
        let selected = deploy_selection(temp.path()).unwrap();
        assert_eq!(selected.branch, "ReDawnUI");
        assert!(selected.url.ends_with("repo.git"));
        fs::write(temp.path().join("config/deploy.yaml"), "Deploy:\n  Git:\n    Repository: ''\n").unwrap();
        assert!(deploy_selection(temp.path()).is_none());
    }
    #[test]
    fn active_git_lock_and_nested_repo_are_never_overwritten() {
        let (_temp, source, local) = fixture();
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        let lock = local.join(".git/index.lock");
        fs::write(&lock, "active").unwrap();
        assert!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).is_err());
        assert_eq!(fs::read_to_string(&lock).unwrap(), "active");
        fs::remove_file(lock).unwrap();
        let nested = local.join("nested");
        fs::create_dir(&nested).unwrap();
        assert!(update_at(&nested, &git(), &selected, &AtomicBool::new(false), None).is_err());
    }
    #[test]
    fn unreachable_repository_is_classified_without_touching_local_files() {
        let (temp, _source, local) = fixture();
        let selected = Repository { url: temp.path().join("missing").to_string_lossy().into_owned(), branch: "main".into() };
        fs::write(local.join("tracked.txt"), "keep").unwrap();
        let error = update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap_err();
        assert!(error.is::<RepositoryUnavailable>());
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "keep");
        assert!(update_at(&local, &git(), &selected, &AtomicBool::new(true), None).unwrap_err().downcast_ref::<RepositoryUnavailable>().is_none());
    }
    #[test]
    fn incoming_ignored_user_file_is_never_replaced_or_moved() {
        let (_temp, source, local) = fixture();
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        for root in [&source, &local] { fs::create_dir_all(root.join("config/fleet")).unwrap(); }
        let name = "config/fleet/ships.sqlite3";
        fs::write(source.join(name), "incoming").unwrap();
        commit(&source, "two");
        fs::write(local.join(name), "local").unwrap();
        fs::write(local.join(".git/info/exclude"), "config/fleet/*\n").unwrap();
        let err = update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap_err();
        assert!(err.to_string().contains("ships.sqlite3"));
        assert_eq!(fs::read_to_string(local.join(name)).unwrap(), "local");
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "one");
    }
    #[test]
    fn generated_assets_and_local_edits_do_not_hold_back_code_or_touch_user_data() {
        let (_temp, source, local) = fixture();
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        let generated = "frontend/dist/assets/index-A1bcdefg.js";
        for root in [&source, &local] { fs::create_dir_all(root.join("frontend/dist/assets")).unwrap(); }
        fs::write(source.join(generated), "remote").unwrap();
        fs::write(local.join(generated), "old build").unwrap();
        fs::write(local.join("tracked.txt"), "local edit").unwrap();
        let user = ["config/deploy.yaml", "config/my.json", "config/ui/stagger.json", "config/fleet/main.sqlite3",
            "config/fleet/main.sqlite3-wal", "config/redawn-statistics.db", "config/backup/old.json",
            "bin/status/test.json", "log/user.log", "screenshots/user.png", "collection/test.png", ".env"];
        for name in user {
            let path = local.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, name).unwrap();
        }
        commit(&source, "two");
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::Updated);
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "two");
        assert_eq!(fs::read_to_string(local.join(generated)).unwrap(), "remote");
        for name in user { assert_eq!(fs::read_to_string(local.join(name)).unwrap(), name); }
        assert!(cmd(&local, &["for-each-ref", "--format=%(refname)", "refs/alas-recovery/"]).is_empty());
    }
    #[test]
    fn stalled_http_fetch_returns_offline_choice_without_changing_files() {
        use std::net::TcpListener;
        let (_temp, _source, local) = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let selected = Repository { url: format!("http://{}/repo.git", listener.local_addr().unwrap()), branch: "main".into() };
        let started = Instant::now();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let (done, wait) = mpsc::channel::<()>();
        let guard = thread::spawn(move || {
            if wait.recv_timeout(Duration::from_secs(35)).is_err() { stop.store(true, std::sync::atomic::Ordering::SeqCst); }
        });
        let err = update_at(&local, &git(), &selected, &cancel, None).unwrap_err();
        let _ = done.send(());
        guard.join().unwrap();
        assert!(err.is::<RepositoryUnavailable>());
        assert!(started.elapsed() < Duration::from_secs(35));
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "one");
    }
    #[test]
    fn staged_rename_and_tracked_config_edits_do_not_block_update() {
        let (_temp, source, local) = fixture();
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        fs::create_dir(source.join("config")).unwrap();
        fs::write(source.join("config/template.yaml"), "original").unwrap();
        commit(&source, "two");
        update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap();
        cmd(&local, &["mv", "tracked.txt", "renamed.txt"]);
        fs::write(local.join("config/template.yaml"), "local").unwrap();
        fs::write(source.join("renamed.txt"), "new").unwrap();
        commit(&source, "three");
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::Updated);
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "three");
        assert_eq!(fs::read_to_string(local.join("renamed.txt")).unwrap(), "new");
    }
    #[test]
    fn twenty_recovery_points_and_same_head_edits_do_not_block_alignment() {
        let (_temp, source, local) = fixture();
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        for i in 0..20 { cmd(&local, &["update-ref", &format!("refs/alas-recovery/{i}"), "HEAD"]); }
        fs::write(local.join("tracked.txt"), "edited").unwrap();
        update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap();
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "one");
        assert_eq!(cmd(&local, &["for-each-ref", "--format=%(refname)", "refs/alas-recovery/"]).lines().count(), 20);
        commit(&source, "two");
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::Updated);
    }
    #[test]
    fn untracked_files_do_not_block_update_and_are_preserved() {
        let (_temp, source, local) = fixture();
        fs::write(local.join("user-notes.txt"), "mine").unwrap();
        fs::create_dir_all(local.join("config")).unwrap();
        fs::write(local.join("config/user.json"), "{}").unwrap();
        commit(&source, "two");
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::Updated);
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "two");
        assert_eq!(fs::read_to_string(local.join("user-notes.txt")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(local.join("config/user.json")).unwrap(), "{}");
    }
    #[test]
    fn modified_tracked_files_are_overwritten_like_reset_hard() {
        let (_temp, source, local) = fixture();
        commit(&source, "two");
        fs::write(local.join("tracked.txt"), "my changes").unwrap();
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::Updated);
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "two");
    }
    #[test]
    fn changed_source_fast_forwards_without_replacing_origin() {
        let (temp, source, local) = fixture(); let alternate = temp.path().join("alternate");
        cmd(temp.path(), &["clone", source.to_str().unwrap(), alternate.to_str().unwrap()]); commit(&alternate, "new source");
        let old_origin = cmd(&local, &["remote", "get-url", "origin"]);
        let selected = Repository { url: alternate.to_string_lossy().into_owned(), branch: "main".into() };
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::Updated);
        assert_eq!(cmd(&local, &["remote", "get-url", "origin"]), old_origin);
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "new source");
    }
    #[test]
    fn divergent_local_commits_are_aligned_to_the_selected_branch() {
        let (_temp, source, local) = fixture(); commit(&local, "local work");
        let local_head = cmd(&local, &["rev-parse", "HEAD"]); commit(&source, "remote");
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::Updated);
        assert_ne!(cmd(&local, &["rev-parse", "HEAD"]), local_head);
        assert_eq!(cmd(&local, &["rev-parse", "HEAD"]), cmd(&source, &["rev-parse", "HEAD"]));
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "remote");
    }
    #[test]
    fn detached_head_is_attached_to_the_selected_branch() {
        let (_temp, source, local) = fixture();
        cmd(&local, &["checkout", "--quiet", "--detach"]);
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::Current);
        assert_eq!(cmd(&local, &["branch", "--show-current"]), "main");
    }
    #[test]
    fn editable_branch_is_applied_on_next_update_when_fast_forward_is_possible() {
        let (_temp, source, local) = fixture(); cmd(&source, &["checkout", "-b", "selected"]); commit(&source, "selected branch");
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "selected".into() };
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::Updated);
        assert_eq!(cmd(&local, &["branch", "--show-current"]), "selected");
        assert_eq!(cmd(&local, &["remote", "get-url", "origin"]), source.to_string_lossy());
    }
}
