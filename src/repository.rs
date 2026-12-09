//! 可编辑的源码地址与分支。设置独立于 .git/config，更新只允许快进。
//! 原始远端只在内存中供 Git 使用；界面、日志和错误不包含 URL 凭据。
use anyhow::{anyhow, bail, Result};
use crate::{launcher::ensure_not_cancelled, task_process::TaskChild, window_util::CreateNoWindow};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::{Path, PathBuf}, process::{Command, ExitStatus, Stdio},
    sync::{atomic::AtomicBool, mpsc}, thread, time::{Duration, Instant}};
use tracing::info;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Repository { pub url: String, pub branch: String }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateOutcome { Updated, Current, SkippedDirty, SkippedDetached, SkippedDiverged, SkippedNoRepository }

impl UpdateOutcome {
    pub(crate) fn detail(self) -> &'static str {
        match self {
            Self::Updated => "脚本代码已安全快进到所选分支",
            Self::Current => "当前代码已是所选分支的最新版本",
            Self::SkippedDirty => "检测到本地未提交或未跟踪的改动，已跳过代码更新并保留现有文件",
            Self::SkippedDetached => "当前仓库处于游离提交状态，已跳过代码更新",
            Self::SkippedDiverged => "本地与所选分支存在分叉，已跳过更新；不会重置或覆盖本地提交",
            Self::SkippedNoRepository => "当前目录没有可更新的 Git 仓库，继续使用本地文件",
        }
    }
}

pub(crate) fn data_dir() -> PathBuf {
    // 便携优先：可执行文件所在目录下的 `.alas`，让环境、工具、设置与仓库
    // 全部随 exe 走，不写全局 %LOCALAPPDATA%；仅当取不到 exe 路径时才回退全局目录。
    std::env::var_os("ALAS_LAUNCHER_DATA_DIR").map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join(".alas"))))
        .or_else(|| dirs::data_local_dir().map(|p| p.join("AlasLauncher")))
        .unwrap_or_else(|| std::env::temp_dir().join("AlasLauncher"))
}

pub(crate) fn repository_key(root: &Path) -> String {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    format!("{:x}", Sha256::digest(root.to_string_lossy().as_bytes()))[..20].to_owned()
}
fn settings_path(root: &Path) -> PathBuf { data_dir().join("repositories").join(format!("{}.json", repository_key(root))) }

/// IPC 返回值仅包含可展示的仓库地址和分支，绝不返回 HTTP 令牌/密码。
/// 只回显用户显式保存过的地址；未保存时返回空，绝不把某个目录里已存在
/// 仓库的 origin 当作“已填写地址”自动填入，保证全新部署从空白引导开始。
pub(crate) fn get() -> Result<Repository> {
    let root = crate::setup::azurpilot_repo_dir();
    if let Ok(bytes) = fs::read(settings_path(&root)) {
        let mut value: Repository = serde_json::from_slice(&bytes).map_err(|_| anyhow!("仓库设置文件无效"))?;
        value.url = sanitize_url(&value.url);
        return Ok(value);
    }
    Ok(Repository { url: String::new(), branch: String::new() })
}

pub(crate) fn set(value: Repository) -> Result<Repository> {
    set_at(&crate::setup::azurpilot_repo_dir(), value)
}

/// 仓库是否已可用：目录里已有 `gui.py`（无论是否 Git），或已保存过可展示的仓库地址。
/// 用于首页判断是否需要引导用户填写仓库地址与分支。不触发任何网络或 Git 操作。
pub(crate) fn configured() -> bool {
    let root = crate::setup::azurpilot_repo_dir();
    if root.join("gui.py").is_file() { return true; }
    get().map(|repository| !repository.url.is_empty()).unwrap_or(false)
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
    let configured = if settings_path(root).is_file() { Some(get_raw_at(root)?) } else { None };
    let raw_origin = origin(root, &git, cancel);
    let selected = match configured {
        // json 里保存的是完整地址（含 HTTP 凭据，见 set_at/get_raw_at），
        // 直接使用；不要用 .git/config 的 origin 覆盖，否则会把私有库的
        // 用户名密码（git 写入 origin 时已剥离）丢失，导致认证失败。
        Some(selection) => selection,
        None => Repository { url: raw_origin.unwrap_or_default(), branch: current_branch(root, &git, cancel).unwrap_or_default() },
    };
    update_at(root, &git, &selected, cancel, proxy)
}

fn update_at(root: &Path, git: &Path, selected: &Repository, cancel: &AtomicBool, proxy: Option<&str>) -> Result<UpdateOutcome> {
    ensure_not_cancelled(cancel)?;
    let repository = run_git(git, root, &["rev-parse", "--is-inside-work-tree"], cancel, proxy)?;
    if !repository.success() || repository.text() != "true" {
        // 有本地源码但不是 Git 仓库时不会初始化或覆盖它。
        if root.join("gui.py").is_file() || selected.url.is_empty() { return Ok(UpdateOutcome::SkippedNoRepository); }
        validate_url(&selected.url)?; validate_branch(&selected.branch)?;
        if fs::read_dir(root)?.next().is_some() { bail!("目标目录已有文件，未覆盖；请选择空目录或现有 Alas 仓库"); }
        let result = run_git(git, root, &["clone", "--single-branch", "--branch", &selected.branch, "--", &selected.url, "."], cancel, proxy)?;
        if !result.success() { bail!("克隆所选仓库失败，请检查地址、分支及 Git 登录状态"); }
        return Ok(UpdateOutcome::Updated);
    }
    let status = run_git(git, root, &["status", "--porcelain=v1", "--untracked-files=all"], cancel, proxy)?;
    if !status.success() { bail!("无法确认仓库工作区状态，未执行更新"); }
    if !status.stdout.is_empty() { info!("Skipped repository update because local changes exist"); return Ok(UpdateOutcome::SkippedDirty); }
    let Some(current) = current_branch(root, git, cancel) else { return Ok(UpdateOutcome::SkippedDetached); };
    if selected.url.is_empty() || selected.branch.is_empty() { return Ok(UpdateOutcome::SkippedNoRepository); }
    validate_url(&selected.url)?; validate_branch(&selected.branch)?;
    let initial = checked_git(git, root, &["rev-parse", "HEAD"], cancel, proxy, "无法读取当前提交")?.text();
    let fetched = run_git(git, root, &["-c", "fetch.recurseSubmodules=false", "fetch", "--no-tags", "--no-recurse-submodules", "--", &selected.url, &selected.branch], cancel, proxy)?;
    if !fetched.success() { bail!("获取所选仓库分支失败，现有文件未改动；请检查网络、分支及 Git 登录状态"); }
    // 更新前再次检查，避免 fetch 期间由编辑器/用户产生的改动被分支切换碰触。
    let status = checked_git(git, root, &["status", "--porcelain=v1", "--untracked-files=all"], cancel, proxy, "无法再次确认工作区状态")?;
    let now = checked_git(git, root, &["rev-parse", "HEAD"], cancel, proxy, "无法确认当前提交")?.text();
    if !status.stdout.is_empty() || now != initial { return Ok(UpdateOutcome::SkippedDirty); }
    let head = checked_git(git, root, &["rev-parse", "FETCH_HEAD"], cancel, proxy, "未取得有效远端提交")?.text();
    if !run_git(git, root, &["merge-base", "--is-ancestor", "HEAD", "FETCH_HEAD"], cancel, proxy)?.success() {
        return Ok(UpdateOutcome::SkippedDiverged);
    }
    if current != selected.branch {
        let target = format!("refs/heads/{}", selected.branch);
        let local = run_git(git, root, &["rev-parse", "--verify", &target], cancel, proxy)?;
        if local.success() {
            if !run_git(git, root, &["merge-base", "--is-ancestor", &target, "FETCH_HEAD"], cancel, proxy)?.success() {
                return Ok(UpdateOutcome::SkippedDiverged);
            }
            checked_git(git, root, &["checkout", "--no-overwrite-ignore", &selected.branch], cancel, proxy, "无法切换分支；未强制覆盖文件")?;
        } else {
            checked_git(git, root, &["checkout", "--no-overwrite-ignore", "-b", &selected.branch, "FETCH_HEAD"], cancel, proxy, "无法创建所选分支；未强制覆盖文件")?;
        }
    }
    checked_git(git, root, &["-c", "core.hooksPath=", "merge", "--ff-only", "--no-edit", "FETCH_HEAD"], cancel, proxy,
        "无法快进合并；已保留本地提交，未执行重置")?;
    info!("Repository update completed without changing origin or resetting local commits");
    Ok(if initial == head && current == selected.branch { UpdateOutcome::Current } else { UpdateOutcome::Updated })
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
    thread::spawn(move || { let mut data = Vec::new(); let result = stdout.take(2 * 1024 * 1024).read_to_end(&mut data).map(|_| data); let _ = sender.send(result); });
    let deadline = Instant::now() + Duration::from_secs(5 * 60);
    loop {
        ensure_not_cancelled(cancel)?;
        if let Some(status) = child.try_wait().map_err(|_| anyhow!("无法读取 Git 进程状态"))? {
            let stdout = receiver.recv_timeout(Duration::from_secs(2)).ok().and_then(|v| v.ok()).unwrap_or_default();
            return Ok(GitOutput { status, stdout });
        }
        if Instant::now() >= deadline { bail!("Git 操作超时，已停止任务；现有工作文件未强制重置"); }
        thread::sleep(Duration::from_millis(50));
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
    fn display_and_saved_url_remove_credentials_queries_and_fragments() {
        assert_eq!(sanitize_url("https://secret:password@example.invalid/repo.git?token=private#fragment"), "https://example.invalid/repo.git");
        assert_eq!(sanitize_url("http://secret@example.invalid/repo.git"), "http://example.invalid/repo.git");
        for branch in ["-x", "main..bad", "a.lock", "a/../b", "a b", "main\n"] { assert!(validate_branch(branch).is_err()); }
        assert!(validate_url("ext::echo secret").is_err());
    }
    #[test]
    fn dirty_worktree_is_skipped_before_fetch_and_preserved() {
        let (_temp, source, local) = fixture(); commit(&source, "two"); fs::write(local.join("tracked.txt"), "my changes").unwrap();
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::SkippedDirty);
        assert_eq!(fs::read_to_string(local.join("tracked.txt")).unwrap(), "my changes");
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
    fn divergent_local_commits_are_never_reset() {
        let (_temp, source, local) = fixture(); commit(&source, "remote"); commit(&local, "local"); let before = cmd(&local, &["rev-parse", "HEAD"]);
        let selected = Repository { url: source.to_string_lossy().into_owned(), branch: "main".into() };
        assert_eq!(update_at(&local, &git(), &selected, &AtomicBool::new(false), None).unwrap(), UpdateOutcome::SkippedDiverged);
        assert_eq!(cmd(&local, &["rev-parse", "HEAD"]), before);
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
