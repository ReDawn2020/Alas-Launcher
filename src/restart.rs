//! 重启助手：设置页保存「安装目录」等必须重启才生效的设置后，由同一 exe
//! 起一个后台助手进程，等旧进程退出后再启动新实例。
//!
//! 不能直接 `spawn` 新实例：单实例插件会把它当作“第二次启动”，转发参数后
//! 立即退出，导致旧进程退出后没有新窗口。助手先等待旧 PID 消失再启动。
use anyhow::{Context, Result};
use crate::window_util::CreateNoWindow;
use std::time::{Duration, Instant};

/// 内部命令行参数；普通用户无需手动使用。
pub(crate) const HELPER_FLAG: &str = "--restart-helper";

/// 等待旧进程退出的最长时间，避免异常时永久驻留。
const WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// 若命令行带重启助手参数，等待旧进程退出并启动新实例，返回退出码。
/// 普通启动返回 `None`，交给 Tauri 正常初始化。
pub(crate) fn run_if_requested() -> Result<Option<i32>> {
    let arguments: Vec<String> = std::env::args().collect();
    let Some(index) = arguments.iter().position(|argument| argument == HELPER_FLAG) else {
        return Ok(None);
    };
    let pid: u32 = arguments
        .get(index + 1)
        .context("重启助手缺少进程号")?
        .parse()
        .context("重启助手进程号无效")?;
    let exe = arguments
        .get(index + 2)
        .context("重启助手缺少启动器路径")?
        .clone();

    wait_for_exit(pid)?;

    let mut command = std::process::Command::new(&exe);
    command.create_no_window();
    command
        .spawn()
        .with_context(|| format!("无法重新启动启动器：{exe}"))?;
    Ok(Some(0))
}

pub(crate) fn wait_for_exit(pid: u32) -> Result<()> {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while process_alive(pid) {
        if Instant::now() >= deadline { anyhow::bail!("旧启动器未退出，已取消重启"); }
        std::thread::sleep(Duration::from_millis(150));
    }
    Ok(())
}

/// 只查询单个 PID 是否存在，不读取完整进程表以外的信息。
fn process_alive(pid: u32) -> bool {
    crate::runtime_ownership::process_may_exist(sysinfo::Pid::from_u32(pid))
}
