//! 在旧版副本中监督更新。候选程序必须回报正确的版本和当前启动会话。
use crate::window_util::CreateNoWindow;
use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs, io::{Read, Write}, path::{Path, PathBuf}, process::Command,
    sync::Once, thread, time::{Duration, Instant},
};

const WATCH: &str = "--launcher-update-watch";
const TRIAL: &str = "ALAS_UPDATE_TRIAL";
const ROLLBACK: &str = "ALAS_UPDATE_ROLLBACK";
const TIMEOUT: Duration = Duration::from_secs(60);

fn adjacent(exe: &Path, id: &str, kind: &str) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(format!(".{id}.{kind}"));
    PathBuf::from(name)
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn digest(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 { break; }
        hash.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

// 临时文件与目标同卷。写满、同步后才原子替换，失败时保留完整旧程序。
fn stage(source: &Path, target: &Path) -> Result<tempfile::NamedTempFile> {
    let mut temp = tempfile::NamedTempFile::new_in(target.parent().context("缺少安装目录")?)?;
    let mut input = fs::File::open(source)?;
    std::io::copy(&mut input, temp.as_file_mut())?;
    temp.as_file_mut().flush()?;
    temp.as_file().sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755))?;
    }
    Ok(temp)
}

pub(crate) fn prepare(candidate: &Path, version: &str, hash: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    let id = format!("{:032x}", rand::random::<u128>());
    let helper = adjacent(&exe, &id, "rollback.exe");
    let staged = adjacent(&exe, &id, "candidate");
    let copy = stage(candidate, &exe)?;
    if digest(copy.path())? != hash.to_ascii_lowercase() { bail!("更新文件已改变"); }
    let watcher = stage(&exe, &exe)?;
    drop(copy.persist_noclobber(&staged)?);
    let result = (|| -> Result<()> {
        drop(watcher.persist_noclobber(&helper)?);
        let mut command = Command::new(&helper);
        command.arg(WATCH).arg(std::process::id().to_string()).arg(&id).arg(version).arg(hash)
            .args(std::env::args_os().skip(1)).create_no_window();
        if let Err(error) = command.spawn() {
            let _ = fs::remove_file(&helper);
            return Err(error).context("无法启动更新保护程序");
        }
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_file(&staged); }
    result
}

pub(crate) fn supervised() -> bool {
    [TRIAL, ROLLBACK].iter().any(|key| std::env::var(key).is_ok_and(|id| valid_id(&id)))
}

// 只有本地首页拿到状态并完成 React 渲染后才回报成功。标记文件不接受外部路径。
pub(crate) fn ready() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let Ok(exe) = std::env::current_exe() else { return; };
        let restoring = std::env::var(ROLLBACK).is_ok();
        let id = std::env::var(if restoring { ROLLBACK } else { TRIAL }).unwrap_or_default();
        if !valid_id(&id) { return; }
        if !restoring {
            let file = adjacent(&exe, &id, "ready");
            if fs::write(file, env!("CARGO_PKG_VERSION")).is_err() { return; }
        }
        thread::spawn(move || {
            let helper = adjacent(&exe, &id, "rollback.exe");
            let ready = adjacent(&exe, &id, "ready");
            // 助手读到回执并退出后才能移除备份。Windows 在映像仍运行时会拒绝删除。
            for _ in 0..80 {
                thread::sleep(Duration::from_millis(250));
                if !ready.exists() && fs::remove_file(&helper).is_ok() { break; }
            }
        });
    });
}

fn replace(mut file: tempfile::NamedTempFile, exe: &Path) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match file.persist(exe) {
            Ok(_) => return Ok(()),
            Err(error) if Instant::now() < deadline => {
                file = error.file;
                thread::sleep(Duration::from_millis(150));
            }
            Err(error) => return Err(error.error.into()),
        }
    }
}

fn trial_success(child: &mut std::process::Child, marker: &Path, version: &str, timeout: Duration) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() { return Ok(false); }
        if let Ok(found) = fs::read_to_string(marker) {
            if found == version { return Ok(true); }
            if !found.is_empty() { break; }
        }
        if Instant::now() >= deadline { break; }
        thread::sleep(Duration::from_millis(100));
    }
    // 只处理助手直接启动、尚未确认成功的候选进程。
    if child.try_wait()?.is_none() { child.kill()?; }
    child.wait()?;
    Ok(false)
}

pub(crate) fn run_if_requested() -> Result<bool> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(WATCH)) { return Ok(false); }
    let mut next = || args.next().and_then(|s| s.into_string().ok()).context("更新参数无效");
    let pid = next()?.parse::<u32>()?;
    let id = next()?;
    let version = next()?;
    let hash = next()?.to_ascii_lowercase();
    if !valid_id(&id) || pid == 0 { bail!("无效更新会话"); }
    let helper = std::env::current_exe()?;
    let name = helper.file_name().and_then(|s| s.to_str()).context("更新路径无效")?;
    let original = name.strip_suffix(&format!(".{id}.rollback.exe")).filter(|v| !v.is_empty()).context("更新助手名称不符")?;
    let exe = helper.with_file_name(original);
    let candidate = adjacent(&exe, &id, "candidate");
    let marker = adjacent(&exe, &id, "ready");
    let extra = args.collect::<Vec<_>>();
    let launch = |key: &str| {
        let mut command = Command::new(&exe);
        command.args(&extra).env_remove(TRIAL).env_remove(ROLLBACK).env(key, &id).create_no_window();
        command.spawn()
    };
    crate::restart::wait_for_exit(pid)?;
    if digest(&helper)? != digest(&exe)? || marker.exists() { bail!("安装目录已改变，已取消更新"); }
    let install = (|| -> Result<()> {
        let file = stage(&candidate, &exe)?;
        if digest(file.path())? != hash { bail!("更新包校验失败"); }
        replace(file, &exe)
    })();
    let _ = fs::remove_file(&candidate);
    if install.is_ok() {
        if let Ok(mut child) = launch(TRIAL) {
            let accepted = trial_success(&mut child, &marker, &version, TIMEOUT)?;
            let _ = fs::remove_file(&marker);
            if accepted { return Ok(true); }
        }
        if digest(&exe)? != hash { return Err(anyhow!("待回退的文件已被替换，已保留旧程序")); }
        replace(stage(&helper, &exe)?, &exe).context("回退失败，旧版仍保留为 rollback.exe")?;
    }
    launch(ROLLBACK).context("无法重新启动旧版")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_is_reversible_and_failed_staging_leaves_target_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("launcher.exe");
        let new = dir.path().join("new");
        fs::write(&exe, b"old").unwrap();
        assert!(stage(&new, &exe).is_err());
        let backup = stage(&exe, &exe).unwrap();
        fs::write(&new, b"new").unwrap();
        replace(stage(&new, &exe).unwrap(), &exe).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new");
        replace(backup, &exe).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"old");
        assert!(!valid_id("../../not-an-id"));
    }
    #[test]
    fn trial_fixture() {
        if std::env::var_os("ALAS_TRIAL_TEST").is_some() { thread::sleep(Duration::from_secs(3)); }
    }
    #[test]
    fn trial_requires_matching_ack_and_stops_only_the_timed_out_child() {
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("ready");
        for (message, expected) in [("new", true), ("old", false), ("", false)] {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", "update_watch::tests::trial_fixture"]).env("ALAS_TRIAL_TEST", "1").create_no_window();
            let mut child = command.spawn().unwrap();
            fs::write(&marker, message).unwrap();
            assert_eq!(trial_success(&mut child, &marker, "new", Duration::from_millis(300)).unwrap(), expected);
            if expected { child.kill().unwrap(); child.wait().unwrap(); }
            else { assert!(child.try_wait().unwrap().is_some()); }
        }
    }
}
