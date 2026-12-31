//! WebUI 端口占用进程的查询与启动前回收。
//!
//! 只处理当前 WebUI 端口监听者；不扫描无关进程。
use crate::window_util::CreateNoWindow;
use anyhow::{anyhow, bail, Result};
use serde::Serialize;
use std::collections::BTreeSet;
use std::process::Command;
use tracing::{info, warn};

const PROTECTED_PROCESS_NAMES: &[&str] = &[
    "system", "system idle process", "registry", "smss.exe", "csrss.exe",
    "wininit.exe", "services.exe", "lsass.exe", "winlogon.exe", "svchost.exe",
    "taskhostw.exe", "dllhost.exe",
];
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ConflictProcess {
    pub pid: u32,
    pub name: String,
    pub reason: String,
    pub allowed: bool,
    #[serde(skip)]
    identity: Option<(u16, u64, Option<u64>)>,
}

#[derive(Clone, Debug)]
struct Candidate {
    pid: u32,
    name: String,
    reason: String,
    allowed: bool,
    identity: (u16, u64, Option<u64>),
}

#[derive(Clone, Debug)]
struct ProcessIdentity {
    pid: u32,
    name: String,
    start: u64,
    created: Option<u64>,
}

/// 查询占用 WebUI 端口的本机监听者。查询失败时返回 Err，调用方不得因此
/// 终止任何进程。
pub(crate) fn inspect(port: u16) -> Result<Vec<ConflictProcess>> {
    let mut candidates = Vec::new();
    for pid in pids_using_tcp_port(port)? {
        if pid == 0 || pid == std::process::id() {
            continue;
        }
        let Some(process) = read_process_identity(pid) else {
            continue;
        };
        let allowed = process.pid > 4 && !is_protected_listener(&process);
        candidates.push(Candidate {
            pid,
            name: process.name.clone(),
            reason: rust_i18n::t!("launcher.conflict_reason_port", port = port).to_string(),
            allowed,
            identity: (port, process.start, process.created),
        });
    }

    let mut seen = BTreeSet::new();
    candidates.retain(|candidate| seen.insert(candidate.pid));
    candidates.sort_by_key(|candidate| candidate.pid);
    Ok(candidates
        .into_iter()
        .map(|candidate| ConflictProcess {
            pid: candidate.pid,
            name: candidate.name,
            reason: candidate.reason,
            allowed: candidate.allowed,
            identity: Some(candidate.identity),
        })
        .collect())
}

fn is_protected_listener(process: &ProcessIdentity) -> bool {
    process.pid <= 4
        || PROTECTED_PROCESS_NAMES
            .iter()
            .any(|name| process.name.eq_ignore_ascii_case(name))
}

/// 对已确认的冲突进程重新核对身份后终止。已自行退出的 PID 忽略。
pub(crate) fn terminate(confirmed: &[ConflictProcess]) -> Result<Vec<u32>> {
    let mut verified = Vec::new();
    for item in confirmed {
        if item.pid == 0 || item.pid == std::process::id() || !item.allowed {
            bail!(rust_i18n::t!("launcher.kill_unsafe").to_string());
        }
        let Some(process) = read_process_identity(item.pid) else {
            continue;
        };
        let Some((port, start, created)) = item.identity else {
            bail!(rust_i18n::t!("launcher.kill_changed").to_string());
        };
        if process.name != item.name || !allowed_now(&process)
            || process.start != start || process.created != created
            || (cfg!(windows) && created.is_none()) || !pids_using_tcp_port(port)?.contains(&item.pid) {
            warn!(pid = item.pid, "Refused to terminate changed or unverified process");
            bail!(rust_i18n::t!("launcher.kill_changed").to_string());
        }
        verified.push(process);
    }
    let mut terminated = Vec::new();
    for process in verified {
        let pid = process.pid;
        if terminate_identity(&process)? {
            terminated.push(pid);
        }
    }
    info!(terminated = ?terminated, "Terminated confirmed startup conflicts");
    Ok(terminated)
}

fn allowed_now(process: &ProcessIdentity) -> bool {
    !is_protected_listener(process)
}

fn read_process_identity(pid: u32) -> Option<ProcessIdentity> {
    let system = crate::runtime_ownership::inventory().ok()?;
    let process = system.process(sysinfo::Pid::from_u32(pid))?;
    if process.start_time() == 0 {
        return None;
    }
    #[cfg(windows)]
    let created = windows_process_created(pid);
    #[cfg(not(windows))]
    let created = None;
    Some(ProcessIdentity {
        pid,
        name: process.name().to_string_lossy().into_owned(),
        start: process.start_time(),
        created,
    })
}

#[cfg(windows)]
fn windows_process_created(pid: u32) -> Option<u64> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use winapi::um::processthreadsapi::{GetProcessTimes, OpenProcess};
    use winapi::um::winnt::{PROCESS_QUERY_LIMITED_INFORMATION, SYNCHRONIZE};
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle as _) };
    let (mut created, mut exited, mut kernel, mut user) = unsafe {
        (std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed())
    };
    if unsafe { GetProcessTimes(handle.as_raw_handle() as _, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some(((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
}

fn terminate_identity(process: &ProcessIdentity) -> Result<bool> {
    #[cfg(windows)]
    {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use winapi::um::processthreadsapi::{OpenProcess, TerminateProcess};
        use winapi::um::synchapi::WaitForSingleObject;
        use winapi::um::winbase::WAIT_OBJECT_0;
        use winapi::um::winnt::{PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, SYNCHRONIZE};
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE,
                0,
                process.pid,
            )
        };
        if handle.is_null() {
            return Err(anyhow!("cannot open process {} for termination", process.pid));
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(handle as _) };
        if windows_created_handle(&handle) != process.created {
            bail!(rust_i18n::t!("launcher.kill_changed").to_string());
        }
        if unsafe { TerminateProcess(handle.as_raw_handle() as _, 1) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let _ = unsafe { WaitForSingleObject(handle.as_raw_handle() as _, 5000) };
        Ok(unsafe { WaitForSingleObject(handle.as_raw_handle() as _, 0) == WAIT_OBJECT_0 })
    }
    #[cfg(not(windows))]
    {
        let system = crate::runtime_ownership::inventory()?;
        let Some(current) = system.process(sysinfo::Pid::from_u32(process.pid)) else {
            return Ok(false);
        };
        if current.start_time() != process.start || current.name().to_string_lossy() != process.name {
            bail!(rust_i18n::t!("launcher.kill_changed").to_string());
        }
        Ok(current.kill())
    }
}

#[cfg(windows)]
fn windows_created_handle(handle: &std::os::windows::io::OwnedHandle) -> Option<u64> {
    use std::os::windows::io::AsRawHandle;
    use winapi::um::processthreadsapi::GetProcessTimes;
    let (mut created, mut exited, mut kernel, mut user) = unsafe {
        (std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed())
    };
    if unsafe { GetProcessTimes(handle.as_raw_handle() as _, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some(((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
}

#[cfg(windows)]
fn pids_using_tcp_port(port: u16) -> Result<BTreeSet<u32>> {
    let output = Command::new("netstat")
        .args(["-ano", "-p", "tcp"])
        .create_no_window()
        .output()?;
    if !output.status.success() {
        return Err(anyhow!("netstat failed with status {}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let parts: Vec<_> = line.split_whitespace().collect();
            if parts.len() < 5
                || !parts[0].eq_ignore_ascii_case("TCP")
                || !parts[3].eq_ignore_ascii_case("LISTENING")
                || !parts[1]
                    .rsplit_once(':')
                    .is_some_and(|(_, part)| part.parse::<u16>().ok() == Some(port))
            {
                return None;
            }
            parts.last()?.parse::<u32>().ok()
        })
        .collect())
}

#[cfg(not(windows))]
fn pids_using_tcp_port(port: u16) -> Result<BTreeSet<u32>> {
    let output = Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"])
        .create_no_window()
        .output()?;
    if !output.status.success() {
        if output.status.code() == Some(1) && output.stdout.is_empty() && output.stderr.is_empty() {
            return Ok(BTreeSet::new());
        }
        bail!("unable to inspect listening TCP processes");
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_self_and_unallowed_or_changed_targets() {
        let invalid = ConflictProcess {
            pid: std::process::id(),
            name: "self".into(),
            reason: "".into(),
            identity: None,
            allowed: true,
        };
        assert!(terminate(&[invalid]).is_err());
        let blocked = ConflictProcess {
            pid: u32::MAX,
            name: "other".into(),
            reason: "".into(),
            identity: None,
            allowed: false,
        };
        assert!(terminate(&[blocked]).is_err());
    }

    #[test]
    fn manual_confirmation_protects_windows_core_processes() {
        let user_process = ProcessIdentity {
            pid: 42,
            name: "SomeService.exe".into(),
            start: 1,
            created: None,
        };
        assert!(allowed_now(&user_process));
        let protected = ProcessIdentity {
            name: "services.exe".into(),
            ..user_process
        };
        assert!(!allowed_now(&protected));
    }
}
