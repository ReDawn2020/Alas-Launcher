//! 成功运行后回收当前仓库的旧私有环境；准备、运行和回收共用跨进程锁。
use anyhow::{anyhow, bail, Context, Result};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Component, Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};
use sysinfo::{ProcessRefreshKind, RefreshKind, System, UpdateKind};
use tracing::{info, warn};

fn hex_key(value: &str) -> bool {
    value.len() == 20 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn timestamp(value: &str, fractional: bool) -> bool {
    let length = if fractional { 23 } else { 14 };
    value.len() == length && value.bytes().all(|b| b.is_ascii_digit())
        && chrono::NaiveDateTime::parse_from_str(&value[..14], "%Y%m%d%H%M%S").is_ok()
}

/// 仅认领启动器生成的名字，未知目录不参与回收。
fn environment_name(name: &str) -> bool {
    if name == "runtime" { return true; }
    if let Some(stamp) = name.strip_prefix("runtime-backup-") { return timestamp(stamp, false); }
    let Some(rest) = name.strip_prefix("uv-") else { return false; };
    if hex_key(rest) { return true; }
    rest.split_once("-backup-").is_some_and(|(key, stamp)| {
        hex_key(key) && (timestamp(stamp, false) || timestamp(stamp, true))
    })
}

fn real_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || crate::fs_util::is_symlink_or_reparse_point(&metadata) {
        bail!(rust_i18n::t!("uv_runtime.unsafe_environment_path").to_string());
    }
    Ok(())
}

/// 检查数据根的祖先，不能只检查仓库组本身而漏掉 environments 上的 junction。
fn checked_private(data: &Path, key: &str, create: bool) -> Result<PathBuf> {
    if !hex_key(key) || data.components().any(|part| matches!(part, Component::ParentDir)) {
        bail!(rust_i18n::t!("uv_runtime.unsafe_environment_path").to_string());
    }
    for ancestor in data.ancestors().filter(|path| !path.as_os_str().is_empty()) {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => real_directory(ancestor)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {},
            Err(error) => return Err(error.into()),
        }
    }
    let private = data.join("environments").join(key);
    for directory in [data.to_owned(), data.join("environments"), private.clone()] {
        if create && !directory.try_exists()? { fs::create_dir_all(&directory)?; }
        real_directory(&directory)?;
    }
    Ok(private)
}

fn ensure_modifiable(candidate: &Path, inventory: impl FnOnce() -> Result<Processes>) -> Result<()> {
    match fs::symlink_metadata(candidate) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(_) => real_directory(candidate)?,
    }
    if referenced(candidate, &inventory()?) {
        bail!(rust_i18n::t!("uv_runtime.environment_in_use").to_string());
    }
    Ok(())
}

fn lock_file(directory: &Path, name: &str) -> Result<File> {
    real_directory(directory)?;
    let path = crate::components::secure_target(directory, name)?;
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    file.try_lock().map_err(|error| anyhow!(error))
        .context(rust_i18n::t!("uv_runtime.environment_in_use").to_string())?;
    Ok(file)
}

/// 准备与删除互斥；租约文件放在环境外，并永久保留，避免删掉锁文件造成锁分裂。
pub(crate) struct Preparation {
    data: PathBuf,
    key: String,
    private: PathBuf,
    _maintenance: File,
}

fn anchor_data(data: &Path) -> Result<PathBuf> {
    let data = std::path::absolute(data)?;
    if data.components().any(|part| matches!(part, Component::ParentDir)) {
        bail!(rust_i18n::t!("uv_runtime.unsafe_environment_path").to_string());
    }
    match fs::symlink_metadata(&data) {
        Ok(_) => real_directory(&data)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Err(error) => return Err(error.into()),
    }
    // 数据根之上的系统别名（例如 macOS /var -> /private/var）在开始准备时固定为
    // 真实路径。数据根自身和它下面的所有清理路径仍拒绝 symlink/junction。
    let mut ancestor = data.as_path();
    let mut missing = Vec::new();
    while !ancestor.try_exists()? {
        missing.push(ancestor.file_name().ok_or_else(|| anyhow!("missing data directory name"))?.to_owned());
        ancestor = ancestor.parent().ok_or_else(|| anyhow!("missing data directory parent"))?;
    }
    let mut anchored = fs::canonicalize(ancestor)?;
    for name in missing.into_iter().rev() { anchored.push(name); }
    Ok(anchored)
}

impl Preparation {
    pub(crate) fn acquire(data: &Path, key: &str) -> Result<Self> {
        let data = anchor_data(data)?;
        let private = checked_private(&data, key, true)?;
        let maintenance = lock_file(&private, ".environment-maintenance.lock")?;
        Ok(Self { data, key: key.to_owned(), private, _maintenance: maintenance })
    }

    pub(crate) fn use_environment(&self, name: &str) -> Result<EnvironmentUse> {
        if !environment_name(name) { bail!("invalid private environment name"); }
        let locks = crate::components::secure_target(&self.private, ".environment-locks")?;
        fs::create_dir_all(&locks)?;
        let lease = lock_file(&locks, &format!("{name}.lock"))?;
        let current = crate::components::secure_target(&self.private, name)?;
        Ok(EnvironmentUse(Arc::new(Lease {
            data: self.data.clone(), key: self.key.clone(), current, _lease: lease,
        })))
    }

    /// 外部 Python/toolkit/仓库 .venv 只复用，绝不纳入自动回收。
    pub(crate) fn use_python(&self, python: &Path) -> Result<Option<EnvironmentUse>> {
        for ancestor in python.ancestors().skip(1) {
            if ancestor.parent().is_some_and(|parent| {
                crate::setup::same_path(parent, &self.private)
                    || fs::canonicalize(parent).is_ok_and(|parent| crate::setup::same_path(&parent, &self.private))
            }) {
                if let Some(name) = ancestor.file_name().and_then(|name| name.to_str()).filter(|name| environment_name(name)) {
                    return self.use_environment(name).map(Some);
                }
                break;
            }
        }
        Ok(None)
    }
}

struct Lease {
    data: PathBuf,
    key: String,
    current: PathBuf,
    _lease: File,
}

/// 从 prepare 开始持有；后端及清理线程共享所有权，根进程退出不会提前释放。
#[derive(Clone)]
pub(crate) struct EnvironmentUse(Arc<Lease>);

impl EnvironmentUse {
    /// 旧版/手工进程没有租约；同步和归档前也必须确认其未占用此路径。
    pub(crate) fn ensure_modifiable(&self) -> Result<()> {
        checked_private(&self.0.data, &self.0.key, false)?;
        ensure_modifiable(&self.0.current, processes)
    }
}

#[derive(Default, Debug)]
pub(crate) struct CleanupReport {
    pub removed: usize,
    pub retained_in_use: usize,
    pub failed: usize,
}

#[derive(Default)]
struct Processes {
    references: Vec<OsString>,
    legacy_references: Vec<OsString>,
    uncertain_runtime: bool,
}

fn runtime_process(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("python") || name.contains("pypy")
        || matches!(name.as_str(), "uv" | "uv.exe" | "uvx" | "uvx.exe" | "pip" | "pip.exe" | "pip3" | "pip3.exe" | "micromamba" | "micromamba.exe" | "conda" | "conda.exe")
}

fn uncertain_runtime(name: &str, command: &[OsString], executable: Option<&Path>,
    cwd: Option<&Path>, environment: &[OsString]) -> bool {
    runtime_process(name) && (executable.is_none() || cwd.is_none() || environment.is_empty()
        // 相对 argv[0] 可能在启动后 chdir，不能拿当前 cwd 猜测最初解释器位置。
        || command.first().is_none_or(|argument| !Path::new(argument).is_absolute()))
}

fn current_backend(environment: &[OsString]) -> bool {
    crate::backend_env::is_managed_child(environment, std::process::id())
        && ["AP_WEBUI_TRUST_SECRET", "ALAS_WEBUI_TRUST_SECRET"].iter().all(|key| {
            environment.contains(&OsString::from(format!("{key}={}", crate::launcher_trust_secret())))
        })
}

fn processes() -> Result<Processes> {
    let system = System::new_with_specifics(RefreshKind::nothing().with_processes(
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always).with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always).with_environ(UpdateKind::Always),
    ));
    if system.processes().is_empty() { bail!("process inventory unavailable"); }
    let mut result = Processes::default();
    for process in system.processes().values() {
        // 旧启动器和手工 Python 不持租约；读取不到相关进程信息时保守地保留。
        if uncertain_runtime(&process.name().to_string_lossy(), process.cmd(), process.exe(), process.cwd(), process.environ()) {
            result.uncertain_runtime = true;
        }
        let mut references = process.cmd().to_vec();
        if let Some(argument) = process.cmd().first() {
            let argument = Path::new(argument);
            let absolute = if argument.is_absolute() { Some(argument.to_owned()) }
                else { process.cwd().filter(|_| argument.components().count() > 1).map(|cwd| cwd.join(argument)) };
            if let Some(absolute) = absolute {
                references.push(absolute.as_os_str().to_owned());
                if let (Some(parent), Some(name)) = (absolute.parent(), absolute.file_name()) {
                    if let Ok(parent) = fs::canonicalize(parent) { references.push(parent.join(name).into_os_string()); }
                }
            }
        }
        for path in [process.exe(), process.cwd()].into_iter().flatten() {
            references.push(path.as_os_str().to_owned());
        }
        for entry in process.environ() {
            let text = entry.to_string_lossy();
            let Some((key, value)) = text.split_once('=') else { continue; };
            if ["UV_PROJECT_ENVIRONMENT", "VIRTUAL_ENV", "CONDA_PREFIX"].iter().any(|expected| key.eq_ignore_ascii_case(expected)) {
                references.push(entry.clone());
                if let Ok(path) = fs::canonicalize(value) { references.push(path.into_os_string()); }
            }
        }
        if process.pid().as_u32() != std::process::id() && !current_backend(process.environ()) {
            result.legacy_references.extend(references.iter().cloned());
        }
        result.references.extend(references);
    }
    Ok(result)
}

fn normalized(value: &std::ffi::OsStr) -> String {
    let value = value.to_string_lossy();
    #[cfg(windows)]
    { value.replace(r"\\?\", "").replace('\\', "/").to_lowercase() }
    #[cfg(not(windows))]
    { value.into_owned() }
}

fn references_path(candidate: &Path, references: &[OsString]) -> bool {
    let needle = normalized(candidate.as_os_str());
    references.iter().any(|value| {
        let text = normalized(value);
        text.match_indices(&needle).any(|(at, _)| {
            text[at + needle.len()..].chars().next().is_none_or(|next| matches!(next, '/' | '"' | '\'' | ' ' | '\t' | ';'))
        })
    })
}

fn referenced(candidate: &Path, inventory: &Processes) -> bool {
    inventory.uncertain_runtime || references_path(candidate, &inventory.references)
}

fn cleanup_referenced(candidate: &Path, inventory: &Processes) -> bool {
    if referenced(candidate, inventory) { return true; }
    let Some(name) = candidate.file_name().and_then(|name| name.to_str()).filter(|name| environment_name(name)) else { return true; };
    // 旧版本可能在手工进程仍运行时改名。其 argv/env 继续指向原名，也要保护备份。
    // 新后端已在修改前检查全部占用并贯穿持锁；仅原名扫描排除本次双标记和密钥匹配的后端。
    name.split_once("-backup-").is_some_and(|(source, _)| {
        candidate.parent().is_none_or(|parent| references_path(&parent.join(source), &inventory.legacy_references))
    })
}

pub(crate) fn cleanup_after_success(
    usage: &EnvironmentUse, stop: &AtomicBool, still_running: impl Fn() -> bool,
) -> Result<CleanupReport> {
    cleanup(usage, stop, still_running, processes)
}

fn cleanup(
    usage: &EnvironmentUse, stop: &AtomicBool, still_running: impl Fn() -> bool,
    mut inventory: impl FnMut() -> Result<Processes>,
) -> Result<CleanupReport> {
    let mut report = CleanupReport::default();
    if !still_running() { return Ok(report); }
    crate::launcher::ensure_not_cancelled(stop)?;
    let lease = &usage.0;
    let private = checked_private(&lease.data, &lease.key, false)?;
    let _maintenance = lock_file(&private, ".environment-maintenance.lock")?;
    real_directory(&lease.current)?;
    let locks = private.join(".environment-locks");
    real_directory(&locks)?;
    for entry in fs::read_dir(&private)? {
        crate::launcher::ensure_not_cancelled(stop)?;
        if !still_running() { break; }
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned).filter(|name| environment_name(name)) else { continue; };
        let candidate = entry.path();
        if crate::setup::same_path(&candidate, &lease.current) { continue; }
        // 顶层链接整个跳过；内部链接由 fs_util 只删除链接本身，不递归目标。
        if real_directory(&candidate).is_err() { continue; }
        let candidate_lease = match lock_file(&locks, &format!("{name}.lock")) {
            Ok(lock) => lock,
            Err(_) => { report.retained_in_use += 1; continue; }
        };
        if cleanup_referenced(&candidate, &inventory()?) {
            report.retained_in_use += 1;
            continue;
        }
        // 删除前再次验证完整边界和会话，不能拿枚举时的路径判断代替。
        checked_private(&lease.data, &lease.key, false)?;
        real_directory(&candidate)?;
        if !still_running() { break; }
        crate::launcher::ensure_not_cancelled(stop)?;
        match crate::fs_util::remove_dir_all_with_retry(&candidate, stop) {
            Ok(()) => { report.removed += 1; info!(environment = %name, "Removed an unused private Python environment"); }
            Err(error) => {
                crate::launcher::ensure_not_cancelled(stop)?;
                report.failed += 1;
                warn!(environment = %name, "Unused environment cleanup deferred: {error:#}");
            }
        }
        drop(candidate_lease);
    }
    info!(removed = report.removed, retained_in_use = report.retained_in_use, failed = report.failed,
        "Finished private environment cleanup after verified backend startup");
    Ok(report)
}

/// 只访问回环地址，不走代理、不重定向；HTTP 页面返回成功才允许回收。
/// 认证和本次会话归属由既有 WS hello 另行确认。
pub(crate) fn webui_page_ready(port: u16, stop: &AtomicBool) -> bool {
    webui_page_ready_with_timeout(port, stop, Duration::from_secs(2))
}

fn webui_page_ready_with_timeout(port: u16, stop: &AtomicBool, budget: Duration) -> bool {
    use std::sync::atomic::Ordering;
    (|| -> std::io::Result<bool> {
        let deadline = std::time::Instant::now() + budget;
        if stop.load(Ordering::SeqCst) || budget.is_zero() { return Ok(false); }
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let mut stream = TcpStream::connect_timeout(&address, budget.min(Duration::from_secs(1)))?;
        let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()).filter(|value| !value.is_zero()) else { return Ok(false); };
        stream.set_write_timeout(Some(remaining.min(Duration::from_secs(1))))?;
        write!(stream, "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")?;
        let mut headers = Vec::new();
        let mut chunk = [0u8; 1024];
        let end = loop {
            if stop.load(Ordering::SeqCst) || headers.len() >= 16 * 1024 { return Ok(false); }
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()).filter(|value| !value.is_zero()) else { return Ok(false); };
            stream.set_read_timeout(Some(remaining.min(Duration::from_millis(100))))?;
            match stream.read(&mut chunk) {
                Ok(0) => return Ok(false),
                Ok(count) => headers.extend_from_slice(&chunk[..count]),
                Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                Err(error) => return Err(error),
            }
            if let Some(end) = headers.windows(4).position(|part| part == b"\r\n\r\n") { break end; }
        };
        if stop.load(Ordering::SeqCst) || std::time::Instant::now() >= deadline { return Ok(false); }
        let Ok(headers) = std::str::from_utf8(&headers[..end]) else { return Ok(false); };
        let mut lines = headers.split("\r\n");
        if !matches!(lines.next().unwrap_or("").split_whitespace().take(2).collect::<Vec<_>>().as_slice(), ["HTTP/1.1" | "HTTP/1.0", "200"]) { return Ok(false); }
        Ok(lines.filter_map(|line| line.split_once(':')).any(|(key, value)| {
            key.eq_ignore_ascii_case("content-type")
                && value.trim().split(';').next().is_some_and(|value| value.trim().eq_ignore_ascii_case("text/html"))
        }))
    })().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader}, sync::atomic::Ordering};
    const KEY: &str = "aaaaaaaaaaaaaaaaaaaa";
    const CURRENT: &str = "uv-22222222222222222222";
    const OLD: &str = "uv-11111111111111111111";

    fn fixture() -> (tempfile::TempDir, EnvironmentUse, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let preparation = Preparation::acquire(&temp.path().join("data"), KEY).unwrap();
        let usage = preparation.use_environment(CURRENT).unwrap();
        fs::create_dir(&usage.0.current).unwrap();
        let private = preparation.private.clone();
        drop(preparation);
        (temp, usage, private)
    }

    fn old(private: &Path, name: &str) -> PathBuf {
        let path = private.join(name);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("dependency"), "old dependency").unwrap();
        path
    }

    #[test]
    fn verified_start_removes_only_generated_old_environments_in_current_group() {
        let (temp, usage, private) = fixture();
        for name in [OLD, "runtime", "runtime-backup-20261212123456", "uv-11111111111111111111-backup-20261212123456123456789"] { old(&private, name); }
        for name in ["npm-cache", "custom", "uv-not-a-fingerprint", "runtime-backup-20269999999999"] { old(&private, name); }
        fs::write(private.join("runtime.json"), "record").unwrap();
        let other = temp.path().join("data/environments/bbbbbbbbbbbbbbbbbbbb");
        fs::create_dir_all(&other).unwrap();
        let other_old = old(&other, OLD);
        let report = cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes::default())).unwrap();
        assert_eq!(report.removed, 4);
        assert!(usage.0.current.is_dir());
        assert!(private.join("npm-cache/dependency").is_file());
        assert!(private.join("custom/dependency").is_file());
        assert!(private.join("runtime-backup-20269999999999").is_dir());
        assert!(private.join("runtime.json").is_file());
        assert!(other_old.join("dependency").is_file());
    }

    #[test]
    fn unverified_cancelled_or_stopped_sessions_preserve_old_dependencies() {
        let (_temp, usage, private) = fixture();
        let previous = old(&private, OLD);
        let cancel = AtomicBool::new(false);
        assert_eq!(cleanup(&usage, &cancel, || false, || panic!("must not inspect processes")).unwrap().removed, 0);
        cancel.store(true, Ordering::SeqCst);
        assert!(cleanup(&usage, &cancel, || true, || panic!("cancelled")).is_err());
        assert!(previous.join("dependency").is_file());
        cancel.store(false, Ordering::SeqCst);
        let report = cleanup(&usage, &cancel, || true, || { cancel.store(true, Ordering::SeqCst); Ok(Processes::default()) });
        assert!(report.is_err());
        assert!(previous.join("dependency").is_file());
    }

    #[test]
    fn live_leases_and_legacy_process_references_are_retained() {
        let (_temp, usage, private) = fixture();
        let previous = old(&private, OLD);
        let prepare = Preparation::acquire(&usage.0.data, KEY).unwrap();
        let other_backend = prepare.use_environment(OLD).unwrap();
        assert!(prepare.use_environment(OLD).is_err());
        drop(prepare);
        assert_eq!(cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes::default())).unwrap().retained_in_use, 1);
        drop(other_backend);
        let report = cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes {
            references: vec![OsString::from(format!("UV_PROJECT_ENVIRONMENT={}", previous.display()))], ..Processes::default()
        })).unwrap();
        assert_eq!(report.retained_in_use, 1);
        assert!(previous.join("dependency").is_file());
        assert_eq!(cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes::default())).unwrap().removed, 1);
    }

    #[test]
    fn unreadable_process_inventory_and_failed_scan_preserve_environments() {
        let (_temp, usage, private) = fixture();
        let previous = old(&private, OLD);
        assert_eq!(cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes { uncertain_runtime: true, ..Processes::default() })).unwrap().removed, 0);
        assert!(cleanup(&usage, &AtomicBool::new(false), || true, || bail!("scan failed")).is_err());
        assert!(previous.join("dependency").is_file());
    }

    #[test]
    fn occupied_or_unverifiable_environments_are_not_modified_before_sync_or_backup() {
        let (_temp, usage, private) = fixture();
        let previous = old(&private, OLD);
        let before = fs::read(previous.join("dependency")).unwrap();
        assert!(ensure_modifiable(&previous, || Ok(Processes {
            references: vec![previous.join("bin/python").into_os_string()], ..Processes::default()
        })).is_err());
        assert!(ensure_modifiable(&previous, || Ok(Processes { uncertain_runtime: true, ..Processes::default() })).is_err());
        assert!(ensure_modifiable(&previous, || bail!("scan unavailable")).is_err());
        assert_eq!(fs::read(previous.join("dependency")).unwrap(), before);
        ensure_modifiable(&previous, || Ok(Processes::default())).unwrap();
        ensure_modifiable(&private.join("uv-99999999999999999999"), || panic!("new directory has no old occupants")).unwrap();
        assert!(usage.0.current.is_dir());
    }

    #[test]
    fn relative_interpreters_and_unreadable_working_directories_make_inventory_uncertain() {
        let executable = std::env::current_exe().unwrap();
        let environment = [OsString::from("PATH=known")];
        let absolute = [executable.as_os_str().to_owned()];
        assert!(!uncertain_runtime("python", &absolute, Some(&executable), Some(Path::new("/changed")), &environment));
        for relative in ["python", ".venv/bin/python", "Scripts/python.exe"] {
            assert!(uncertain_runtime("python", &[OsString::from(relative)], Some(&executable), Some(Path::new("/changed")), &environment));
        }
        assert!(uncertain_runtime("python", &absolute, Some(&executable), None, &environment));
        assert!(uncertain_runtime("python", &absolute, None, Some(Path::new("/changed")), &environment));
        assert!(uncertain_runtime("python", &absolute, Some(&executable), Some(Path::new("/changed")), &[]));
        assert!(!uncertain_runtime("unrelated", &[], None, None, &[]));
    }

    #[test]
    fn historical_backups_keep_legacy_source_references_but_new_backend_does_not_pin_repair_backup() {
        let (_temp, usage, private) = fixture();
        let name = format!("{OLD}-backup-20261212123456123456789");
        let backup = old(&private, &name);
        let original = private.join(OLD).join("bin/python").into_os_string();
        let legacy = Processes { references: vec![original.clone()], legacy_references: vec![original.clone()], ..Processes::default() };
        assert!(!referenced(&backup, &legacy));
        assert!(cleanup_referenced(&backup, &legacy));
        assert_eq!(cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes {
            references: legacy.references.clone(), legacy_references: legacy.legacy_references.clone(), ..Processes::default()
        })).unwrap().removed, 0);
        assert!(backup.join("dependency").is_file());
        // 当前可信后端使用重建后的原名，备份本身无引用时可安全清理。
        let current = Processes { references: vec![original], ..Processes::default() };
        assert!(!cleanup_referenced(&backup, &current));
        assert!(cleanup_referenced(&backup, &Processes {
            references: vec![backup.join("bin/python").into_os_string()], ..Processes::default()
        }));
        assert_eq!(cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes {
            references: current.references.clone(), ..Processes::default()
        })).unwrap().removed, 1);
        let mut command = std::process::Command::new("fixture");
        crate::backend_env::configure(&mut command, std::process::id(), crate::launcher_trust_secret());
        let mut environment = command.get_envs().map(|(key, value)| {
            let mut entry = key.to_owned(); entry.push("="); entry.push(value.unwrap()); entry
        }).collect::<Vec<_>>();
        assert!(current_backend(&environment));
        environment.retain(|entry| !entry.to_string_lossy().starts_with("ALAS_WEBUI_TRUST_SECRET="));
        assert!(!current_backend(&environment));
    }

    #[test]
    fn preparing_and_cleanup_are_mutually_exclusive() {
        let (_temp, usage, private) = fixture();
        let previous = old(&private, OLD);
        let _prepare = Preparation::acquire(&usage.0.data, KEY).unwrap();
        assert!(cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes::default())).is_err());
        assert!(previous.join("dependency").is_file());
    }

    #[test]
    fn path_references_have_component_boundaries_and_windows_aliases() {
        let path = Path::new(if cfg!(windows) { r"C:\ALAS++\.alas\environments\abc\uv-11111111111111111111" } else { "/data/env/uv-11111111111111111111" });
        assert!(referenced(path, &Processes { references: vec![path.join("bin/python").into_os_string()], ..Processes::default() }));
        assert!(!referenced(path, &Processes { references: vec![OsString::from(format!("{}0/bin/python", path.display()))], ..Processes::default() }));
        #[cfg(windows)]
        assert!(referenced(path, &Processes { references: vec![OsString::from(format!(r"\\?\{}\Scripts\python.exe", path.display()).to_uppercase())], ..Processes::default() }));
    }

    #[test]
    fn external_python_does_not_become_a_cleanup_target() {
        let temp = tempfile::tempdir().unwrap();
        let prepare = Preparation::acquire(&temp.path().join("data"), KEY).unwrap();
        assert!(prepare.use_python(&temp.path().join("repository/.venv/bin/python")).unwrap().is_none());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn directory_links_are_skipped_and_nested_links_do_not_touch_their_targets() {
        let (temp, usage, private) = fixture();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let sentinel = outside.join("keep");
        fs::write(&sentinel, "user source").unwrap();
        let mut permissions = fs::metadata(&sentinel).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&sentinel, permissions).unwrap();
        fn link(target: &Path, name: &Path) {
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, name).unwrap();
            #[cfg(windows)]
            std::os::windows::fs::symlink_dir(target, name).unwrap();
        }
        link(&outside, &private.join("uv-33333333333333333333"));
        let previous = old(&private, OLD);
        link(&outside, &previous.join("nested"));
        assert_eq!(cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes::default())).unwrap().removed, 1);
        assert!(private.join("uv-33333333333333333333").exists());
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "user source");
        assert!(fs::metadata(&sentinel).unwrap().permissions().readonly());
        let environments = temp.path().join("data/environments");
        let relocated = temp.path().join("original-environments");
        // 两个已知的隔离 fixture 路径，移动前检查其明确归属。
        assert_eq!(environments.parent(), Some(temp.path().join("data").as_path()));
        assert!(!relocated.exists());
        drop(usage);
        fs::rename(&environments, &relocated).unwrap();
        link(&relocated, &environments);
        assert!(checked_private(&temp.path().join("data"), KEY, false).is_err());
        let mut permissions = fs::metadata(&sentinel).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(&sentinel, permissions).unwrap();
    }

    #[test]
    #[ignore = "self-spawned fixture for the cross-process cleanup test"]
    fn process_holder_fixture() {
        let data = PathBuf::from(std::env::var_os("ALAS_CLEANUP_FIXTURE_DATA").unwrap());
        let mode = std::env::var("ALAS_CLEANUP_FIXTURE_LEASE").unwrap();
        let _usage = if mode == "1" {
            let preparation = Preparation::acquire(&data, KEY).unwrap();
            Some(preparation.use_environment(OLD).unwrap())
        } else { None };
        fs::write(format!("ready-{mode}"), "ready").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !Path::new(&format!("release-{mode}")).exists() {
            assert!(std::time::Instant::now() < deadline, "fixture was not released");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn real_process_lease_and_legacy_working_directory_protect_old_environment() {
        use crate::window_util::CreateNoWindow;
        let (_temp, usage, private) = fixture();
        let previous = old(&private, OLD);
        for mode in ["1", "0"] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", "environment_cleanup::tests::process_holder_fixture", "--ignored", "--nocapture"])
                .current_dir(&previous).env("ALAS_CLEANUP_FIXTURE_DATA", &usage.0.data)
                .env("ALAS_CLEANUP_FIXTURE_LEASE", mode)
                .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
                .create_no_window();
            let mut child = crate::task_process::TaskChild::spawn(&mut command).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !previous.join(format!("ready-{mode}")).is_file() {
                assert!(child.try_wait().unwrap().is_none(), "fixture exited before readiness");
                assert!(std::time::Instant::now() < deadline, "fixture readiness timed out");
                std::thread::sleep(Duration::from_millis(20));
            }
            let report = if mode == "1" {
                cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes::default()))
            } else {
                cleanup_after_success(&usage, &AtomicBool::new(false), || true)
            }.unwrap();
            assert_eq!(report.removed, 0);
            assert_eq!(report.retained_in_use, 1);
            assert!(previous.join("dependency").is_file());
            if mode == "0" {
                let preparation = Preparation::acquire(&usage.0.data, KEY).unwrap();
                let previous_usage = preparation.use_environment(OLD).unwrap();
                assert!(previous_usage.ensure_modifiable().is_err(), "legacy process must block sync and backup");
            }
            fs::write(previous.join(format!("release-{mode}")), "release").unwrap();
            loop {
                if let Some(status) = child.try_wait().unwrap() { assert!(status.success()); break; }
                assert!(std::time::Instant::now() < deadline, "fixture exit timed out");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        assert_eq!(cleanup(&usage, &AtomicBool::new(false), || true, || Ok(Processes::default())).unwrap().removed, 1);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn trusted_parent_alias_is_anchored_but_data_root_link_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        let alias = temp.path().join("alias");
        fs::create_dir(&real).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&real, &alias).unwrap();
        assert!(Preparation::acquire(&alias, KEY).is_err());
        let preparation = Preparation::acquire(&alias.join("data"), KEY).unwrap();
        let usage = preparation.use_environment(CURRENT).unwrap();
        assert_eq!(usage.0.data, fs::canonicalize(real.join("data")).unwrap());
        fs::create_dir(&usage.0.current).unwrap();
        let alias_python = alias.join("data/environments").join(KEY).join(CURRENT).join("Scripts/python.exe");
        assert!(preparation.use_python(&alias_python).is_err(), "alias must resolve to the already leased current environment");
    }

    #[test]
    fn http_readiness_has_a_total_deadline_and_stops_during_trickled_headers() {
        for cancel in [false, true] {
            let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(AtomicBool::new(false));
            let server_stop = stop.clone();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut request = [0u8; 1024];
                assert!(stream.read(&mut request).unwrap() > 0);
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nX-Slow: ").unwrap();
                if cancel { server_stop.store(true, Ordering::SeqCst); }
                for _ in 0..100 {
                    if stream.write_all(b"x").is_err() { break; }
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
            let started = std::time::Instant::now();
            assert!(!webui_page_ready_with_timeout(port, &stop, Duration::from_millis(200)));
            assert!(started.elapsed() < Duration::from_secs(1), "probe ignored its total deadline or cancellation");
            server.join().unwrap();
        }
    }

    #[test]
    fn http_readiness_requires_successful_html_and_never_follows_redirects() {
        for (response, expected) in [
            ("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 0\r\n\r\n", true),
            ("HTTP/1.1 503 Failed\r\nContent-Type: text/html\r\n\r\n", false),
            ("HTTP/1.1 302 Found\r\nLocation: http://example.invalid/\r\n\r\n", false),
            ("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n", false),
        ] {
            let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                loop { line.clear(); if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" { break; } }
                stream.write_all(response.as_bytes()).unwrap();
            });
            assert_eq!(webui_page_ready(port, &AtomicBool::new(false)), expected);
            server.join().unwrap();
        }
    }
}
