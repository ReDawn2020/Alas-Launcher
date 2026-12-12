//! 本安装的运行时会话凭证；归属凭证不等同于环境实际占用。
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, ffi::{OsStr, OsString}, fs, path::Path, process::Command};
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System, UpdateKind};

const PREFIXES: [&str; 2] = ["AP_", "ALAS_"];
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Session {
    install: String,
    repository: String,
    token: String,
    owner_pid: u32,
    owner_start: u64,
}

pub(crate) fn value<'a>(environment: &'a [OsString], key: &str) -> Option<&'a OsStr> {
    let mut found = None;
    for entry in environment {
        let Some((name, value)) = entry.to_str().and_then(|text| text.split_once('=')) else { continue; };
        if name.eq_ignore_ascii_case(key) {
            if found.is_some() { return None; }
            found = Some(OsStr::new(value));
        }
    }
    found
}

fn install_key(data: &Path) -> Result<String> {
    let path = fs::canonicalize(data)?;
    #[cfg(windows)]
    let text = path.to_string_lossy().trim_start_matches(r"\\?\").replace('/', "\\").to_lowercase();
    #[cfg(not(windows))]
    let text = path.to_string_lossy();
    Ok(format!("{:x}", Sha256::digest(text.as_bytes())))
}

pub(crate) fn refresh_kind() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing().with_exe(UpdateKind::Always).with_cmd(UpdateKind::Always)
        .with_cwd(UpdateKind::Always).with_environ(UpdateKind::Always)
}

impl Session {
    pub(crate) fn create(data: &Path, repository: &str) -> Result<Self> {
        let private = crate::environment_cleanup::session_directory(data, repository)?;
        let mut system = System::new();
        let pid = Pid::from_u32(std::process::id());
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, refresh_kind());
        let start = system.process(pid).map_or(0, Process::start_time);
        if start == 0 { bail!("cannot establish launcher process identity"); }
        let session = Self {
            install: install_key(data)?, repository: repository.to_owned(),
            token: rand::random::<[u8; 32]>().iter().map(|byte| format!("{byte:02x}")).collect(),
            owner_pid: std::process::id(), owner_start: start,
        };
        let path = crate::components::secure_target(&private, &format!("{}.json", session.token))?;
        use std::io::Write;
        let mut temporary = tempfile::NamedTempFile::new_in(&private)?;
        temporary.write_all(&serde_json::to_vec(&session)?)?;
        temporary.as_file().sync_all()?;
        temporary.persist_noclobber(path).map_err(|error| error.error)?;
        Ok(session)
    }

    pub(crate) fn configure(&self, command: &mut Command) {
        for prefix in PREFIXES {
            for (key, value) in [
                ("LAUNCHER_PID", self.owner_pid.to_string()),
                ("LAUNCHER_START", self.owner_start.to_string()),
                ("LAUNCHER_INSTALL", self.install.clone()),
                ("LAUNCHER_REPOSITORY", self.repository.clone()),
                ("LAUNCHER_SESSION", self.token.clone()),
            ] { command.env(format!("{prefix}{key}"), value); }
        }
    }

    pub(crate) fn matches(&self, environment: &[OsString]) -> bool {
        PREFIXES.iter().all(|prefix| {
            [("LAUNCHER_PID", self.owner_pid.to_string()),
             ("LAUNCHER_START", self.owner_start.to_string()),
             ("LAUNCHER_INSTALL", self.install.clone()),
             ("LAUNCHER_REPOSITORY", self.repository.clone()),
             ("LAUNCHER_SESSION", self.token.clone())].iter().all(|(key, expected)| {
                value(environment, &format!("{prefix}{key}")).is_some_and(|actual| actual == OsStr::new(expected))
             })
        })
    }

    pub(crate) fn from_environment(data: &Path, repository: &str, environment: &[OsString]) -> Result<Option<Self>> {
        let Some(token) = value(environment, "AP_LAUNCHER_SESSION").and_then(OsStr::to_str) else { return Ok(None); };
        if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) { return Ok(None); }
        let directory = crate::environment_cleanup::session_directory(data, repository)?;
        let record = crate::components::secure_target(&directory, &format!("{token}.json"))?;
        let metadata = match fs::metadata(&record) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_file() || metadata.len() > 4096 { return Ok(None); }
        let Ok(session) = serde_json::from_slice::<Self>(&fs::read(record)?) else { return Ok(None); };
        Ok((session.install == install_key(data)? && session.repository == repository && session.token == token
            && session.owner_pid != 0 && session.owner_start != 0 && session.matches(environment)).then_some(session))
    }

    pub(crate) fn owner_exited(&self, system: &System) -> bool {
        match system.process(Pid::from_u32(self.owner_pid)) {
            Some(process) => process.status() == sysinfo::ProcessStatus::Zombie
                || (process.start_time() != 0 && process.start_time() != self.owner_start)
                || !process_may_exist(Pid::from_u32(self.owner_pid)),
            None => !process_may_exist(Pid::from_u32(self.owner_pid)),
        }
    }
}

thread_local! { static ACTIVE: RefCell<Option<Session>> = const { RefCell::new(None) }; }
pub(crate) struct Scope(Option<Session>);
impl Scope {
    pub(crate) fn enter(session: Session) -> Self { Self(ACTIVE.with(|active| active.replace(Some(session)))) }
}
impl Drop for Scope { fn drop(&mut self) { ACTIVE.with(|active| active.replace(self.0.take())); } }
pub(crate) fn configure_active(command: &mut Command) {
    ACTIVE.with(|active| { if let Some(session) = active.borrow().as_ref() { session.configure(command); } });
}

/// PID 与启动时间固定在首次观察时。Windows 另保存原始创建时间，发信号时持同一内核句柄。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessIdentity {
    pub pid: Pid,
    pub start: u64,
    #[cfg(windows)]
    created: u64,
}
impl ProcessIdentity {
    pub(crate) fn capture(process: &Process) -> Option<Self> {
        if process.start_time() == 0 { return None; }
        #[cfg(windows)]
        let created = {
            let handle = windows_handle(process.pid(), false)?;
            let created = windows_created(&handle)?;
            if windows_unix_seconds(created) != process.start_time() { return None; }
            created
        };
        Some(Self { pid: process.pid(), start: process.start_time(), #[cfg(windows)] created })
    }
    pub(crate) fn matches(&self, process: &Process) -> bool {
        self.pid == process.pid() && self.start != 0 && self.start == process.start_time()
            && Self::capture(process).is_some_and(|current| current == *self)
    }
    pub(crate) fn confirmed_replaced(&self, process: &Process) -> bool {
        if self.pid != process.pid() || (self.start != 0 && process.start_time() != 0 && self.start != process.start_time()) { return true; }
        #[cfg(windows)]
        { windows_handle(self.pid, false).and_then(|handle| windows_created(&handle)).is_some_and(|created| created != self.created) }
        #[cfg(not(windows))]
        { false }
    }
    pub(crate) fn kill_if(&self, allowed: impl FnOnce(&Process) -> bool) -> bool {
        #[cfg(windows)]
        let handle = match windows_handle(self.pid, true) {
            Some(handle) if windows_created(&handle) == Some(self.created) => handle,
            _ => return false,
        };
        let mut system = System::new();
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[self.pid]), true, refresh_kind());
        let Some(process) = system.process(self.pid) else { return false; };
        if !self.matches(process) || !allowed(process) { return false; }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            // 不调用 sysinfo::kill：该版本 Windows 实现会按 PID 启动 taskkill。
            unsafe { winapi::um::processthreadsapi::TerminateProcess(handle.as_raw_handle() as _, 1) != 0 }
        }
        #[cfg(unix)]
        { process.kill() }
    }
}

#[cfg(windows)]
fn windows_handle(pid: Pid, terminate: bool) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use winapi::um::{processthreadsapi::OpenProcess, winnt::{PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, SYNCHRONIZE}};
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE | if terminate { PROCESS_TERMINATE } else { 0 }, 0, pid.as_u32()) };
    (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle as _) })
}
#[cfg(windows)]
fn windows_created(handle: &std::os::windows::io::OwnedHandle) -> Option<u64> {
    use std::os::windows::io::AsRawHandle;
    let mut created = winapi::shared::minwindef::FILETIME::default();
    let mut exited = created;
    let mut kernel = created;
    let mut user = created;
    if unsafe { winapi::um::processthreadsapi::GetProcessTimes(handle.as_raw_handle() as _, &mut created, &mut exited, &mut kernel, &mut user) } == 0 { return None; }
    Some(((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
}
#[cfg(windows)]
fn windows_unix_seconds(created: u64) -> u64 { (created / 10_000_000).saturating_sub(11_644_473_600) }

#[cfg(windows)]
pub(crate) fn process_may_exist(pid: Pid) -> bool {
    use std::os::windows::io::AsRawHandle;
    if let Some(handle) = windows_handle(pid, false) {
        unsafe { winapi::um::synchapi::WaitForSingleObject(handle.as_raw_handle() as _, 0) != winapi::um::winbase::WAIT_OBJECT_0 }
    } else { std::io::Error::last_os_error().raw_os_error() != Some(87) }
}
#[cfg(unix)]
pub(crate) fn process_may_exist(pid: Pid) -> bool {
    !matches!(nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid.as_u32() as i32), None), Err(nix::errno::Errno::ESRCH))
}

pub(crate) fn inventory() -> Result<System> {
    let system = System::new_with_specifics(RefreshKind::nothing().with_processes(refresh_kind()));
    if system.processes().is_empty() { bail!("process inventory unavailable"); }
    Ok(system)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window_util::CreateNoWindow;
    use std::{path::PathBuf, process::{Child, Stdio}, sync::atomic::AtomicBool, time::{Duration, Instant}};
    const KEY: &str = "dddddddddddddddddddd";
    const NAME: &str = "uv-dddddddddddddddddddd";
    const FIXTURE: &str = "runtime_ownership::tests::runtime_fixture";

    fn command(executable: &Path, role: &str, directory: &Path) -> Command {
        let mut command = Command::new(executable);
        command.args(["--exact", FIXTURE, "--nocapture"])
            .env("AP_RUNTIME_FIXTURE_ROLE", role).env("AP_RUNTIME_FIXTURE_DIRECTORY", directory)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit()).create_no_window();
        command
    }
    struct ChildGuard(Child);
    impl Drop for ChildGuard { fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); } }
    fn wait(mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready() { assert!(Instant::now() < deadline, "isolated runtime fixture timed out"); std::thread::sleep(Duration::from_millis(20)); }
    }
    fn env(command: &Command) -> Vec<OsString> {
        command.get_envs().filter_map(|(key, value)| value.map(|value| { let mut entry = key.to_owned(); entry.push("="); entry.push(value); entry })).collect()
    }

    #[test]
    fn session_records_reject_other_installs_repositories_partial_aliases_and_live_owner() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let session = Session::create(&data, KEY).unwrap();
        let second = Session::create(&data, KEY).unwrap();
        let mut cmd = Command::new("fixture"); session.configure(&mut cmd);
        let environment = env(&cmd);
        assert!(session.matches(&environment));
        assert!(!second.matches(&environment));
        assert!(Session::from_environment(&data, KEY, &environment).unwrap().is_some());
        assert!(Session::from_environment(&temp.path().join("other"), KEY, &environment).unwrap().is_none());
        assert!(Session::from_environment(&data, "eeeeeeeeeeeeeeeeeeee", &environment).unwrap().is_none());
        assert!(!session.owner_exited(&inventory().unwrap()));
        for key in ["AP_LAUNCHER_SESSION", "ALAS_LAUNCHER_PID", "ALAS_LAUNCHER_START", "AP_LAUNCHER_INSTALL"] {
            let mut partial = environment.clone(); partial.retain(|entry| !entry.to_string_lossy().starts_with(&format!("{key}=")));
            assert!(!session.matches(&partial));
        }
        let mut duplicate = environment.clone(); duplicate.push(OsString::from("AP_LAUNCHER_SESSION=other"));
        assert!(!session.matches(&duplicate));
        cmd.env("AP_LAUNCHER_SESSION", "../escape");
        assert!(Session::from_environment(&data, KEY, &env(&cmd)).unwrap().is_none());
    }

    #[test]
    fn preparation_scope_is_thread_local_and_restores_previous_session() {
        let temp = tempfile::tempdir().unwrap();
        let first = Session::create(&temp.path().join("data"), KEY).unwrap();
        let second = Session::create(&temp.path().join("data"), KEY).unwrap();
        let snapshot = || { let mut cmd = Command::new("fixture"); configure_active(&mut cmd); env(&cmd) };
        assert!(snapshot().is_empty());
        {
            let _first = Scope::enter(first.clone());
            assert!(first.matches(&snapshot()));
            {
                let _second = Scope::enter(second.clone());
                assert!(second.matches(&snapshot()));
            }
            assert!(first.matches(&snapshot()));
            assert!(std::thread::spawn(|| { let mut cmd = Command::new("fixture"); configure_active(&mut cmd); env(&cmd).is_empty() }).join().unwrap());
        }
        assert!(snapshot().is_empty());
    }

    #[test]
    fn runtime_fixture() {
        let Ok(role) = std::env::var("AP_RUNTIME_FIXTURE_ROLE") else { return; };
        let directory = PathBuf::from(std::env::var_os("AP_RUNTIME_FIXTURE_DIRECTORY").unwrap());
        if role == "owner" {
            let data = directory.join("data");
            let session = Session::create(&data, KEY).unwrap();
            let candidate = data.join("environments").join(KEY).join(NAME);
            for role in ["owned", "detached", "native", "other-install", "uv-sync", "uvx", "uv-version", "uv-run"] {
                let executable = if role == "native" { std::env::current_exe().unwrap() }
                    else if matches!(role, "uv-sync" | "uvx" | "uv-version" | "uv-run") { directory.join("outside").join(if role == "uvx" { if cfg!(windows) { "uvx.exe" } else { "uvx" } } else { if cfg!(windows) { "uv.exe" } else { "uv" } }) }
                    else if role == "other-install" { directory.join(if cfg!(windows) { "outside/python.exe" } else { "outside/python" }) }
                    else { candidate.join(if cfg!(windows) { "python.exe" } else { "python" }) };
                let mut cmd = command(&executable, role, &directory);
                if matches!(role, "uv-sync" | "uv-run") {
                    cmd = Command::new(&executable);
                    cmd.args([if role == "uv-sync" { "sync" } else { "run" }, "--exact", FIXTURE, "--nocapture"])
                        .env("AP_RUNTIME_FIXTURE_ROLE", role).env("AP_RUNTIME_FIXTURE_DIRECTORY", &directory)
                        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit()).create_no_window();
                }
                if role == "uv-run" { cmd.env("UV_ISOLATED", "1"); }
                let target = if matches!(role, "uv-sync" | "uvx" | "uv-version" | "uv-run") { data.join("environments").join(KEY).join("uv-eeeeeeeeeeeeeeeeeeee") } else { candidate.clone() };
                cmd.current_dir(directory.join("outside")).env("UV_PROJECT_ENVIRONMENT", &target)
                    .env("VIRTUAL_ENV", &target).env("CONDA_PREFIX", &target);
                session.configure(&mut cmd);
                if role == "detached" { cmd.env_remove("ALAS_LAUNCHER_PID"); }
                if role == "other-install" { Session::create(&directory.join("other-data"), KEY).unwrap().configure(&mut cmd); }
                let _child = cmd.spawn().unwrap();
                wait(|| directory.join(role).is_file());
            }
            return;
        }
        fs::write(directory.join(&role), std::process::id().to_string()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(25);
        while !directory.join(format!("release-{role}")).is_file() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn stale_private_runtime_is_recovered_without_killing_detached_native_or_other_install() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path();
        let data = directory.join("data");
        let candidate = data.join("environments").join(KEY).join(NAME);
        fs::create_dir_all(&candidate).unwrap(); fs::create_dir(directory.join("outside")).unwrap();
        let name = if cfg!(windows) { "python.exe" } else { "python" };
        fs::copy(std::env::current_exe().unwrap(), candidate.join(name)).unwrap();
        fs::copy(std::env::current_exe().unwrap(), directory.join("outside").join(name)).unwrap();
        for tool in if cfg!(windows) { ["uv.exe", "uvx.exe"] } else { ["uv", "uvx"] } {
            fs::copy(std::env::current_exe().unwrap(), directory.join("outside").join(tool)).unwrap();
        }
        let mut owner = ChildGuard(command(&std::env::current_exe().unwrap(), "owner", directory).spawn().unwrap());
        wait(|| owner.0.try_wait().unwrap().is_some());
        let read_identity = |role: &str| {
            let pid = Pid::from_u32(fs::read_to_string(directory.join(role)).unwrap().parse().unwrap());
            let system = inventory().unwrap(); ProcessIdentity::capture(system.process(pid).unwrap()).unwrap()
        };
        let owned = read_identity("owned");
        let detached = read_identity("detached");
        let native = read_identity("native");
        let other = read_identity("other-install");
        let uv = read_identity("uv-sync");
        let uvx = read_identity("uvx");
        let uv_version = read_identity("uv-version");
        let uv_run = read_identity("uv-run");
        let missing = data.join("environments").join(KEY).join("uv-eeeeeeeeeeeeeeeeeeee");
        assert!(!missing.exists());
        let snapshot = inventory().unwrap();
        let process = snapshot.process(owned.pid).unwrap();
        assert!(crate::environment_cleanup::runtime_targets_environment(process, &candidate), "fixture runtime path missing: name={:?}, exe={:?}, argv={:?}, candidate={:?}", process.name(), process.exe(), process.cmd(), candidate);
        let proof = Session::from_environment(&data, KEY, process.environ()).unwrap().expect("fixture session proof must validate");
        assert!(proof.owner_exited(&snapshot), "fixture owner must be confirmed exited");
        let preparation = crate::environment_cleanup::Preparation::acquire(&data, KEY).unwrap();
        let usage = preparation.use_environment_cancellable(NAME, &AtomicBool::new(false)).unwrap();
        let _missing_usage = preparation.use_environment_cancellable("uv-eeeeeeeeeeeeeeeeeeee", &AtomicBool::new(false)).unwrap();
        let system = inventory().unwrap();
        assert!(!process_may_exist(uv.pid) || system.process(uv.pid).is_none_or(|process| !uv.matches(process) || process.status() == sysinfo::ProcessStatus::Zombie), "uv sync must be recovered before it creates the environment");
        assert!(!missing.exists());
        assert!(!process_may_exist(owned.pid) || system.process(owned.pid).is_none_or(|process| !owned.matches(process) || process.status() == sysinfo::ProcessStatus::Zombie));
        for identity in [detached, native, other, uvx, uv_version, uv_run] {
            assert!(system.process(identity.pid).is_some_and(|process| identity.matches(process)), "unrelated or detached fixture was killed");
        }
        assert!(usage.ensure_modifiable().is_err(), "detached private interpreter must retain occupancy");
        fs::write(directory.join("release-detached"), "exit").unwrap();
        wait(|| !process_may_exist(detached.pid) || inventory().unwrap().process(detached.pid).is_none_or(|process| process.status() == sysinfo::ProcessStatus::Zombie || !detached.matches(process)));
        // 当前机器可能有不可读的外部Python；具体分类独立断言，避免用真实安装推断fixture结论。
        let system = inventory().unwrap();
        assert!(!crate::environment_cleanup::process_uses_environment(system.process(native.pid).unwrap(), &candidate));
        assert!(!crate::environment_cleanup::runtime_targets_environment(system.process(other.pid).unwrap(), &candidate));
        assert!(!crate::environment_cleanup::runtime_targets_environment(system.process(uv_run.pid).unwrap(), &missing));
        assert!(crate::environment_cleanup::process_uses_environment(system.process(uv_run.pid).unwrap(), &missing), "ambiguous run retains conservative occupancy without allowing termination");
        for role in ["native", "other-install", "uvx", "uv-version", "uv-run"] { fs::write(directory.join(format!("release-{role}")), "exit").unwrap(); }
        wait(|| [native, other, uvx, uv_version, uv_run].iter().all(|identity| !process_may_exist(identity.pid) || inventory().unwrap().process(identity.pid).is_none_or(|process| process.status() == sysinfo::ProcessStatus::Zombie || !identity.matches(process))));
    }

    #[test]
    fn fixed_identity_refuses_changed_start_time_and_rechecks_permission_before_killing() {
        let temp = tempfile::tempdir().unwrap();
        let mut child = ChildGuard(command(&std::env::current_exe().unwrap(), "identity", temp.path()).spawn().unwrap());
        wait(|| temp.path().join("identity").is_file());
        let system = inventory().unwrap();
        let identity = ProcessIdentity::capture(system.process(Pid::from_u32(child.0.id())).unwrap()).unwrap();
        let mut wrong = identity; wrong.start += 1;
        assert!(wrong.confirmed_replaced(system.process(identity.pid).unwrap()));
        assert!(!identity.confirmed_replaced(system.process(identity.pid).unwrap()));
        #[cfg(windows)]
        {
            let mut reused = identity; reused.created += 1;
            assert!(reused.confirmed_replaced(system.process(identity.pid).unwrap()));
            assert!(!reused.kill_if(|_| true));
        }
        assert!(!wrong.kill_if(|_| true));
        assert!(!identity.kill_if(|_| false));
        assert!(child.0.try_wait().unwrap().is_none());
        assert!(identity.kill_if(|process| value(process.environ(), "AP_RUNTIME_FIXTURE_ROLE") == Some(OsStr::new("identity"))));
        wait(|| child.0.try_wait().unwrap().is_some());
    }
}
