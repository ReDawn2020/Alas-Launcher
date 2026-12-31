//! 后端进程托管模块：负责 gui.py（AzurPilot WebUI）子进程的完整生命周期。
//! 启动前先清理占用目标端口的残留进程，再以进程组方式拉起 Python 解释器，
//! 并注入 `AP_LAUNCHER_PID` / `ALAS_LAUNCHER_PID` 双标记，便于退出时兜底回收。
//! main.rs 在启动流程中调用 [`ManagedBackend::new_cancellable`] 拉起后端，退出时依赖
//! [`ManagedBackend`] 的 [`Drop`] 实现杀掉遗留子进程，防止进程泄漏。

use std::{
    collections::BTreeSet,
    io::Read as _,
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::{atomic::AtomicBool, Arc, Condvar, Mutex, OnceLock},
    thread::sleep,
    time::Duration,
};

use anyhow::{anyhow, bail, Result};
use chrono::Local;
#[cfg(unix)]
use command_group::{CommandGroup, GroupChild as BackendChild};
use serde_json::Value as JsonValue;
use tracing::warn;

#[cfg(windows)]
use crate::backend_process::BackendChild;
use crate::setup::{azurpilot_repo_dir, isolate_python_child_environment, venv_python};
use crate::window_util::CreateNoWindow as _;
use crate::{backend_env, launcher_trust_secret};

/// 等待后端端口就绪的总超时时长，超时后判定启动失败并交由上层恢复。
///
/// gui.py 首次启动可能包含依赖同步、前端构建等耗时步骤，因此留足 5 分钟；
/// 等待期间每 100 毫秒探测一次端口，并同时检查子进程是否已提前退出。
const BACKEND_STARTUP_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// gui.py 在启动失败时写下的日志标记。
const BACKEND_FAILURE_LOG_MARKER: &str = "[GUI] AzurPilot Web服务启动失败：";
/// 读取日志尾部的上限，失败原因位于文件末尾。
const BACKEND_FAILURE_LOG_TAIL_BYTES: u64 = 64 * 1024;

/// 等待后端端口就绪超时的专用错误类型。
///
/// 独立成类型而非普通字符串错误，便于上层用 [`is_backend_startup_timeout`]
/// 精确识别启动超时，并在错误页引导用户手动修复环境。
#[derive(Debug)]
pub(crate) struct BackendStartupTimeout {
    /// 尚未就绪的目标端口，仅用于错误信息展示。
    port: u16,
}

/// 按约定实现 `Display`，让超时错误在上层日志与界面中可读。
impl std::fmt::Display for BackendStartupTimeout {
    /// 输出形如 "Timeout waiting for port 22267 to be ready" 的英文提示。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Timeout waiting for port {} to be ready",
            self.port
        )
    }
}

/// 标记为标准错误类型，使其能被 `anyhow` 的 downcast 机制识别。
impl std::error::Error for BackendStartupTimeout {}

/// 判断任意 `anyhow` 错误是否为本模块产生的启动超时错误。
///
/// 保留专用错误类型的回归检查；超时不再自动重建环境。
#[cfg(test)]
pub(crate) fn is_backend_startup_timeout(error: &anyhow::Error) -> bool {
    error.downcast_ref::<BackendStartupTimeout>().is_some()
}

/// 一次 WebUI 启动的完整参数，来源为 AzurPilot 的 deploy 配置或保守默认值。
///
/// 各字段与 gui.py 的命令行开关一一对应，由 [`WebuiLaunchConfig::args`]
/// 负责翻译成实际的参数列表。
#[derive(Clone, Debug)]
pub struct WebuiLaunchConfig {
    /// WebUI 监听地址，默认 `127.0.0.1`，仅允许本机访问。
    pub host: String,
    /// WebUI 监听端口，默认 22267，与 AzurPilot 上游约定一致。
    pub port: u16,
    /// WebUI 访问密码；缺失时后端以无密码模式运行。
    pub password: Option<String>,
    /// 是否启用 CDN 加速静态资源加载。
    pub cdn: bool,
    /// HTTPS 私钥路径；与 `ssl_cert` 成对配置时以 HTTPS 启动。
    pub ssl_key: Option<String>,
    /// HTTPS 证书路径。
    pub ssl_cert: Option<String>,
    /// 启动后立即执行的 AzurPilot 任务名列表，经 `--run` 透传给 gui.py。
    pub run: Vec<String>,
}

/// `WebuiLaunchConfig` 的构造与命令行翻译逻辑。
impl WebuiLaunchConfig {
    /// 从 AzurPilot 的 deploy 配置中提取 WebUI 参数。
    ///
    /// `config` 为 `None` 或缺少 `Deploy.Webui` 节点时，各字段独立回退到
    /// 默认值，因此即使配置部分损坏也能以保守默认值启动后端。
    pub fn from_deploy_config(config: Option<&JsonValue>) -> Self {
        // 配置路径固定为 config["Deploy"]["Webui"]，任一层缺失都会得到 None；
        // 之后每个字段独立判空并回退默认值，保证部分缺失的配置仍可启动。
        let webui = config
            .and_then(|config| config.get("Deploy"))
            .and_then(|deploy| deploy.get("Webui"));

        Self {
            host: webui
                .and_then(|webui| webui.get("WebuiHost"))
                .and_then(value_as_string)
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "127.0.0.1".to_owned()),
            port: webui
                .and_then(|webui| webui.get("WebuiPort"))
                .and_then(value_as_u16)
                .unwrap_or(22267),
            password: webui
                .and_then(|webui| webui.get("Password"))
                .and_then(value_as_string)
                .filter(|value| !value.trim().is_empty()),
            cdn: webui
                .and_then(|webui| webui.get("CDN"))
                .and_then(value_as_bool)
                .unwrap_or(false),
            ssl_key: webui
                .and_then(|webui| webui.get("WebuiSSLKey"))
                .and_then(value_as_string)
                .filter(|value| !value.trim().is_empty()),
            ssl_cert: webui
                .and_then(|webui| webui.get("WebuiSSLCert"))
                .and_then(value_as_string)
                .filter(|value| !value.trim().is_empty()),
            run: webui
                .and_then(|webui| webui.get("Run"))
                .map(value_as_string_list)
                .unwrap_or_default(),
        }
    }

    /// 把配置翻译为传给 Python 解释器的 gui.py 参数列表（不含解释器本身）。
    ///
    /// `--host`/`--port` 恒定存在；其余开关仅在对应字段有值时追加，
    /// 保证未配置的选项不会以空值形式传给后端。
    fn args(&self) -> Vec<String> {
        // 基础参数：gui.py 入口与监听地址、端口，决定 WebUI 的访问位置。
        let mut args = vec![
            "gui.py".to_owned(),
            "--host".to_owned(),
            self.host.clone(),
            "--port".to_owned(),
            self.port.to_string(),
        ];

        if let Some(password) = &self.password {
            args.push("--key".to_owned());
            args.push(password.clone());
        }
        if self.cdn {
            args.push("--cdn".to_owned());
        }
        if let Some(ssl_key) = &self.ssl_key {
            args.push("--ssl-key".to_owned());
            args.push(ssl_key.clone());
        }
        if let Some(ssl_cert) = &self.ssl_cert {
            args.push("--ssl-cert".to_owned());
            args.push(ssl_cert.clone());
        }
        if !self.run.is_empty() {
            args.push("--run".to_owned());
            args.extend(self.run.iter().cloned());
        }

        args
    }
}

/// 把 JSON 值宽松地转换为字符串：字符串原样返回，`null` 视为缺失，
/// 其余类型（数字、布尔等）经 `Display` 字符串化，兼容配置中的异构写法。
fn value_as_string(value: &JsonValue) -> Option<String> {
    if let Some(value) = value.as_str() {
        Some(value.to_owned())
    } else if value.is_null() {
        None
    } else {
        Some(value.to_string())
    }
}

/// 把 JSON 值转换为 `u16` 端口号：优先按数字解析，其次按字符串解析；
/// 超出 `u16` 范围或无法解析时返回 `None`，由调用方回退默认端口。
fn value_as_u16(value: &JsonValue) -> Option<u16> {
    if let Some(value) = value.as_u64() {
        u16::try_from(value).ok()
    } else {
        value.as_str()?.parse::<u16>().ok()
    }
}

/// 把 JSON 值宽松地转换为布尔值：除原生布尔外还接受常见的字符串写法
/// （"true"/"1"/"yes"/"on" 等），其余一律返回 `None` 以便回退默认值。
fn value_as_bool(value: &JsonValue) -> Option<bool> {
    if let Some(value) = value.as_bool() {
        Some(value)
    } else {
        match value.as_str()?.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        }
    }
}

/// 把 JSON 值转换为非空字符串列表：数组逐元素转换并丢弃空串；
/// 非数组值按单个字符串处理，兼容配置里把列表写成单值的情况。
fn value_as_string_list(value: &JsonValue) -> Vec<String> {
    match value {
        JsonValue::Array(values) => values
            .iter()
            .filter_map(value_as_string)
            .filter(|value| !value.trim().is_empty())
            .collect(),
        _ => value_as_string(value)
            .filter(|value| !value.trim().is_empty())
            .into_iter()
            .collect(),
    }
}

/// 兼容桥随启动器内嵌，只落在启动器私有目录，不修改用户的 Alas 源码。
fn install_backend_bridge() -> Result<PathBuf> {
    let directory = crate::repository::data_dir().join("bridge");
    std::fs::create_dir_all(&directory)?;
    let path = directory.join("bridge.py");
    let content = include_bytes!("../python/bridge.py");
    if std::fs::read(&path).ok().as_deref() != Some(content.as_slice()) {
        let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
        use std::io::Write;
        temporary.write_all(content)?;
        temporary.persist(&path).map_err(|error| error.error)?;
    }
    Ok(path)
}

/// 托管中的 gui.py 子进程句柄。
///
/// 持有后端进程组，使终止操作能连同 gui.py 派生的孙进程
/// （例如 uvicorn worker）一并结束；子进程的归属另通过 AP / ALAS 双 PID 标记
/// 环境变量在进程表层面标记，供 `Drop` 兜底回收使用。Windows 模拟器由
/// AzurPilot 显式脱离 Job，并清除上述归属标记，从而独立于后端存活。
pub struct ManagedBackend {
    /// 进程组子进程句柄；`None` 表示已被 [`ManagedBackend::terminate`]
    /// 取走或从未成功拉起，此时 `Drop` 不再重复强杀。
    child: Option<BackendChild>,
    environment: Option<crate::environment_cleanup::EnvironmentUse>,
    cleanup_processes: Option<Vec<CapturedProcess>>,
    cleanup_session: Option<crate::runtime_ownership::Session>,
}

/// `ManagedBackend` 的启动与终止逻辑。
impl ManagedBackend {
    /// 按配置启动 gui.py 并阻塞等待其 WebUI 端口就绪。
    ///
    /// 流程依次为：清理占用目标端口的残留进程、向后端命令注入双名称环境变量、
    /// 以进程组拉起子进程、轮询 TCP 连接直至就绪或超时。超时路径
    /// 会先主动终止刚拉起的子进程再返回错误，避免遗留半死进程。
    ///
    /// # Errors
    ///
    /// 端口清理或进程拉起失败、等待期间子进程提前退出（此时会尝试从
    /// gui 日志提取可读原因）时返回错误；等待超过 [`BACKEND_STARTUP_TIMEOUT`]
    /// 时返回 [`BackendStartupTimeout`]。
    ///
    /// # Panics
    ///
    /// 仅当 `127.0.0.1:{port}` 无法解析为 `SocketAddr` 时 `unwrap` 会 panic；
    /// `u16` 端口拼上固定回环地址恒可解析，该不变量由类型系统保证。
    pub fn new_cancellable(
        config: &WebuiLaunchConfig,
        cancel: &std::sync::atomic::AtomicBool,
        environment: Option<crate::environment_cleanup::EnvironmentUse>,
        skip_repository_update: bool,
    ) -> Result<Self> {
        crate::launcher::ensure_not_cancelled(cancel)?;
        kill_processes_using_port(config.port, cancel)?;

        // 使用仓库 venv 内的 Python 解释器，避免依赖系统全局 Python 环境。
        let mut command = Command::new(venv_python());
        let bridge = install_backend_bridge()?;
        command.arg("-u").arg(bridge).args(config.args());
        command.current_dir(azurpilot_repo_dir());
        command.env("AP_BRIDGE_PORT", config.port.to_string());
        let ready_id = format!("{:032x}", rand::random::<u128>());
        command.env("AP_READY_ID", &ready_id);
        command.env("AP_SKIP_REPOSITORY_UPDATE", if skip_repository_update { "1" } else { "0" });
        // 同时注入 AP / ALAS 的归属标记与信任密钥，兼容新旧 Python 后端。
        let session = crate::runtime_ownership::Session::create(&crate::repository::data_dir(), &crate::repository::repository_key(&azurpilot_repo_dir()))?;
        backend_env::configure(&mut command, std::process::id(), launcher_trust_secret());
        session.configure(&mut command);
        if let Some(environment) = &environment { environment.bind_session(session.clone()); }
        isolate_python_child_environment(&mut command);
        command
            .env_remove("AZURPILOT_PREBUILT")
            .env("AZURPILOT_NO_UV_BOOTSTRAP", "1");
        // 以进程组方式拉起：terminate/drop 时可整组回收，防止孙进程残留。
        #[cfg(unix)]
        let child = command.group().create_no_window().spawn()?;
        #[cfg(windows)]
        let child = BackendChild::spawn(&mut command)?;
        let mut res = Self { child: Some(child), environment, cleanup_processes: None, cleanup_session: Some(session) };

        // ReDawnUI 需要来自本次桥接会话的 HTML 首页。旧版与 TLS 保留原握手兼容。
        let check_html = config.ssl_cert.is_none() && config.ssl_key.is_none()
            && azurpilot_repo_dir().join("module/api/app.py").is_file()
            && std::fs::read_to_string(azurpilot_repo_dir().join("gui.py"))
                .is_ok_and(|text| text.contains("module.api.app:app"));
        let address = format!("127.0.0.1:{}", config.port).parse().unwrap();
        let start_time = std::time::Instant::now();
        // 每 100 毫秒探测一次；探测间隔同时决定了感知子进程退出的最大延迟。
        while start_time.elapsed() < BACKEND_STARTUP_TIMEOUT {
            crate::launcher::ensure_not_cancelled(cancel)?;
            let attempt = std::time::Instant::now();
            let ready = if check_html {
                crate::environment_cleanup::probe_html(config.port, cancel, Duration::from_millis(300), Some(&ready_id))
            } else {
                TcpStream::connect_timeout(&address, Duration::from_millis(100)).is_ok()
            };
            // 端口未就绪但子进程已退出时立即报错，避免傻等满超时。
            if let Some(child) = res.child.as_mut() {
                if let Some(status) = child.try_wait()? {
                    return Err(backend_exit_error(config, &status));
                }
            }
            if ready {
                tracing::info!(elapsed_ms = start_time.elapsed().as_millis() as u64, check_html, "Backend ready");
                return Ok(res);
            }
            sleep(Duration::from_millis(100).saturating_sub(attempt.elapsed()));
        }
        // 超时路径：先回收刚拉起的子进程，再向上报告超时，保证不留孤儿进程。
        res.terminate().map_err(|error| {
            anyhow!(
                "Failed to stop timed out backend on port {} before recovery: {error:#}",
                config.port
            )
        })?;
        Err(BackendStartupTimeout { port: config.port }.into())
    }

    pub(crate) fn environment(&self) -> Option<crate::environment_cleanup::EnvironmentUse> {
        self.environment.clone()
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    fn capture_cleanup_processes(&mut self) {
        if self.cleanup_processes.is_none() {
            self.cleanup_processes = Some(capture_owned_python(std::process::id(), self.cleanup_session.as_ref()));
        }
    }

    /// 终止托管的 gui.py 进程组并等待其退出。
    ///
    /// Unix 上先向进程组发送 `SIGTERM` 并给予 500 毫秒优雅退出窗口，仍未
    /// 退出才强杀；Windows 没有 SIGTERM 语义，直接强杀。子进程句柄已被取走
    /// 或从未拉起时，返回默认的 `ExitStatus`（视同正常退出）。
    ///
    /// # Errors
    ///
    /// 强杀或回收退出状态失败（例如句柄已失效、等待被中断）时返回错误。
    pub fn terminate(&mut self) -> Result<ExitStatus> {
        // 第一次停止时即固定目标；Drop 不得稍后把新会话加入旧回收线程。
        self.capture_cleanup_processes();
        // take() 让 self.child 变为 None：无论后续成败，本函数只会执行一次，
        // Drop 也不会再对同一进程重复 kill。
        if let Some(mut child) = self.child.take() {
            #[cfg(unix)]
            {
                use command_group::{Signal, UnixChildExt};
                // 先礼后兵：SIGTERM 让 uvicorn 有机会清理子资源；忽略发送
                // 失败（进程可能已退出），由下方的强杀兜底。
                let _ = child.signal(Signal::SIGTERM);
                let start_time = std::time::Instant::now();
                while start_time.elapsed() < Duration::from_millis(500) {
                    if let Ok(Some(exit_status)) = child.try_wait() {
                        return Ok(exit_status);
                    }
                    sleep(Duration::from_millis(100));
                }
                warn!("gui.py didn't exit, killing it...");
            }
            // 兜底强杀：SIGTERM 窗口超时，或平台本就没有优雅退出语义。
            child.kill()?;
            Ok(child.wait()?)
        } else {
            // 没有可终止的子进程（未启动或已回收），按"正常退出"处理。
            Ok(ExitStatus::default())
        }
    }
}

/// 内核回收监听 socket 的等待上限；等待期间仍响应启动取消。
const PORT_RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

/// 只回收本安装已结束会话的运行时监听者；无法确认的端口一律报占用。
pub(crate) fn kill_processes_using_port(port: u16, cancel: &AtomicBool) -> Result<()> {
    let data = crate::repository::data_dir();
    let key = crate::repository::repository_key(&azurpilot_repo_dir());
    kill_processes_using_port_for_install(port, cancel, &data, &key)
}

/// 显式传入安装身份，使隔离 fixture 不会读写真实 data 目录。
fn kill_processes_using_port_for_install(port: u16, cancel: &AtomicBool, data: &Path, key: &str) -> Result<()> {
    crate::launcher::ensure_not_cancelled(cancel)?;
    let pids = pids_using_tcp_port(port)?;
    if pids.is_empty() { return Ok(()); }
    let system = crate::runtime_ownership::inventory()?;
    for pid in pids {
        crate::launcher::ensure_not_cancelled(cancel)?;
        if pid == 0 || pid == std::process::id() { return Err(port_in_use(port, pid)); }
        let Some(process) = system.process(sysinfo::Pid::from_u32(pid)) else {
            if crate::runtime_ownership::process_may_exist(sysinfo::Pid::from_u32(pid)) { return Err(port_in_use(port, pid)); }
            continue;
        };
        let session = crate::runtime_ownership::Session::from_environment(data, key, process.environ())?;
        let Some(session) = session.filter(|session| session.owner_exited(&system)) else {
            return Err(port_in_use(port, pid));
        };
        if !crate::environment_cleanup::runtime_process(&process.name().to_string_lossy()) { return Err(port_in_use(port, pid)); }
        let Some(identity) = crate::runtime_ownership::ProcessIdentity::capture(process) else { return Err(port_in_use(port, pid)); };
        identity.kill_if(|process| session.matches(process.environ())
            && crate::environment_cleanup::runtime_process(&process.name().to_string_lossy())
            && crate::runtime_ownership::inventory().is_ok_and(|fresh| session.owner_exited(&fresh)));
    }
    wait_for_port_release(port, cancel).map_err(|error| {
        if let Ok(conflicts) = crate::process_conflict::inspect(port) {
            if !conflicts.is_empty() {
                return crate::launcher::with_conflict(anyhow!("{error:#}"), conflicts);
            }
        }
        error
    })
}

fn port_in_use(port: u16, pid: u32) -> anyhow::Error {
    anyhow!(rust_i18n::t!("uv_runtime.port_in_use", port = port, pid = pid).to_string())
}

fn wait_for_port_release(port: u16, cancel: &AtomicBool) -> Result<()> {
    let deadline = std::time::Instant::now() + PORT_RELEASE_TIMEOUT;
    loop {
        crate::launcher::ensure_not_cancelled(cancel)?;
        let pids = pids_using_tcp_port(port)?;
        let Some(pid) = pids.first().copied() else { return Ok(()); };
        if std::time::Instant::now() >= deadline { return Err(port_in_use(port, pid)); }
        sleep(Duration::from_millis(100));
    }
}

/// 列出当前监听指定 TCP 端口的进程 PID 集合（Windows 实现）。
///
/// 选用 `netstat -ano -p tcp`：Windows 自带、无需第三方依赖；
/// Unix 平台的同名函数改用 `lsof`，见 `#[cfg(unix)]` 版本。
///
/// # Errors
///
/// `netstat` 无法启动（不在 PATH 中）或以非零状态退出时返回错误。
#[cfg(windows)]
fn pids_using_tcp_port(port: u16) -> Result<BTreeSet<u32>> {
    let output = Command::new("netstat")
        .args(["-ano", "-p", "tcp"])
        .create_no_window()
        .output()?;
    if !output.status.success() {
        return Err(anyhow!("netstat failed with status {}", output.status));
    }

    Ok(parse_windows_netstat_pids(&output.stdout, port))
}

/// 解析 `netstat -ano -p tcp` 的输出，返回监听目标端口的所有 PID。
///
/// netstat 的数据行格式为 `协议 本地地址 外部地址 状态 PID`（至少 5 列，
/// 另有表头与分隔行），因此必须同时满足：首列为 `TCP`、状态列为
/// `LISTENING`、本地地址列（第 2 列）的端口与目标一致，此时末列才是
/// 可解析的 PID；`-a` 会列出全部连接，必须靠状态列过滤。
#[cfg(windows)]
fn parse_windows_netstat_pids(output: &[u8], port: u16) -> BTreeSet<u32> {
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| {
            // netstat 行形如 "TCP    0.0.0.0:22267   0.0.0.0:0  LISTENING  1234"；
            // 表头行、分隔行与非 LISTENING 行都不满足下列条件，直接过滤。
            let parts: Vec<_> = line.split_whitespace().collect();
            if parts.len() < 5
                || !parts[0].eq_ignore_ascii_case("TCP")
                || !parts[3].eq_ignore_ascii_case("LISTENING")
                || !local_address_uses_port(parts[1], port)
            {
                return None;
            }
            // 通过全部校验后，末列即 PID。
            parts.last()?.parse::<u32>().ok()
        })
        .collect()
}

/// 列出当前监听指定 TCP 端口的进程 PID 集合（Unix 实现）。
///
/// 选用 `lsof -nP -iTCP:{port} -sTCP:LISTEN -t`：`-t` 只输出 PID（省去
/// 表头）、`-nP` 跳过主机名与端口名的反解以加速；Windows 上 lsof 不可用，
/// 故同名函数基于 `netstat` 文本解析实现。
///
/// # Errors
///
/// `lsof` 命令无法启动时返回错误；注意 lsof 在"无进程监听该端口"时也会
/// 以非零状态退出且输出为空，这是正常情况，此处返回空集合而非错误。
#[cfg(unix)]
fn pids_using_tcp_port(port: u16) -> Result<BTreeSet<u32>> {
    let output = Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"])
        .create_no_window()
        .output()?;
    // 非零退出码 + 空 stdout 是 lsof 表示"没有匹配进程"的方式，不是故障。
    if !output.status.success() {
        if output.status.code() == Some(1) && output.stdout.is_empty() && output.stderr.is_empty() { return Ok(BTreeSet::new()); }
        bail!("unable to inspect listening TCP processes");
    }

    // 输出每行一个 PID；空行与无法解析的行直接忽略。
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .collect())
}

/// 判断 netstat 的"本地地址"列是否指向目标端口。
///
/// 用 `rsplit_once(':')` 从右侧切出端口：IPv6 监听地址形如 `[::]:22267`，
/// 只有从右往左切才能正确越过方括号内的冒号。
#[cfg(windows)]
fn local_address_uses_port(address: &str, port: u16) -> bool {
    address
        .rsplit_once(':')
        .and_then(|(_, port_part)| port_part.parse::<u16>().ok())
        == Some(port)
}

/// 等待旧会话回收时不持有控制器的 model/backend 锁。
#[derive(Default)]
struct CleanupTracker {
    state: Mutex<CleanupTrackerState>,
    changed: Condvar,
}

#[derive(Default)]
struct CleanupTrackerState {
    pending: usize,
    // 线程创建失败时不能让闭包析构提前释放租约。全局 tracker 保留到启动器退出。
    retained_environments: Vec<crate::environment_cleanup::EnvironmentUse>,
}

struct CleanupReceipt {
    tracker: Arc<CleanupTracker>,
}

impl CleanupTracker {
    fn register(self: &Arc<Self>) -> CleanupReceipt {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).pending += 1;
        CleanupReceipt { tracker: self.clone() }
    }

    fn wait(&self, cancel: &AtomicBool, budget: Duration) -> Result<()> {
        let deadline = std::time::Instant::now() + budget;
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            crate::launcher::ensure_not_cancelled(cancel)?;
            if state.pending == 0 { return Ok(()); }
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()).filter(|time| !time.is_zero()) else {
                bail!(rust_i18n::t!("uv_runtime.environment_in_use").to_string());
            };
            let (next, _) = self.changed.wait_timeout(state, remaining.min(Duration::from_millis(50)))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
        }
    }
}

impl CleanupReceipt {
    /// 完成通知必须晚于租约释放；receipt 意外析构不能被当作回收成功。
    fn complete_after<T>(self, environment: T, reap: impl FnOnce()) {
        reap();
        drop(environment);
        let mut state = self.tracker.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.pending -= 1;
        self.tracker.changed.notify_all();
    }

    fn retain_environment(self, environment: Option<crate::environment_cleanup::EnvironmentUse>) {
        if let Some(environment) = environment {
            self.tracker.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
                .retained_environments.push(environment);
        }
        // pending 故意不减；即使没有私有租约，也不能越过尚未确认完成的旧回收任务。
    }
}

fn cleanup_tracker() -> &'static Arc<CleanupTracker> {
    static TRACKER: OnceLock<Arc<CleanupTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Arc::new(CleanupTracker::default()))
}

pub(crate) fn wait_for_previous_cleanup(cancel: &AtomicBool) -> Result<()> {
    cleanup_tracker().wait(cancel, Duration::from_secs(5))
}

fn start_cleanup_worker(
    tracker: &Arc<CleanupTracker>, captured: Vec<CapturedProcess>, launcher_pid: u32,
    environment: Option<crate::environment_cleanup::EnvironmentUse>,
    session: Option<crate::runtime_ownership::Session>,
) {
    // 在 spawn 前登记并在调用方保留 payload；spawn 失败时闭包析构不会释放最后一个租约。
    let work = Arc::new(Mutex::new(Some((tracker.register(), captured, environment))));
    let worker = work.clone();
    let result = std::thread::Builder::new().name("backend-reaper".to_owned()).spawn(move || {
        let (receipt, captured, environment) = worker.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()).take().unwrap();
        let candidate = environment.as_ref().map(|environment| environment.path().to_owned());
        receipt.complete_after(environment, || reap_captured_processes(captured, launcher_pid, session.as_ref(), candidate.as_deref()));
    });
    if let Err(error) = result {
        let (receipt, _, environment) = work.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()).take().unwrap();
        receipt.retain_environment(environment);
        warn!("Failed to start backend reaper; retaining its cleanup receipt and environment lease: {error}");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CapturedProcess {
    pid: sysinfo::Pid,
    start_time: u64,
    identity: Option<crate::runtime_ownership::ProcessIdentity>,
}

fn cleanup_refresh_kind() -> sysinfo::ProcessRefreshKind {
    crate::runtime_ownership::refresh_kind()
}

/// 仅同步捕获此时存在且完整会话匹配的 Python/uv；后台不得扩充目标。
fn capture_owned_python(launcher_pid: u32, session: Option<&crate::runtime_ownership::Session>) -> Vec<CapturedProcess> {
    let Some(session) = session else { return Vec::new(); };
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing().with_processes(cleanup_refresh_kind()),
    );
    system.processes().values().filter(|process| {
        process.pid().as_u32() != launcher_pid
            && crate::environment_cleanup::runtime_process(&process.name().to_string_lossy())
            && session.matches(process.environ())
    }).map(|process| CapturedProcess {
        pid: process.pid(), start_time: process.start_time(),
        identity: crate::runtime_ownership::ProcessIdentity::capture(process),
    }).collect()
}

#[derive(Debug, PartialEq, Eq)]
enum CapturedAction {
    Finished,
    Kill,
    Wait,
}

fn captured_action(expected: u64, observed: u64, zombie: bool, managed: bool) -> CapturedAction {
    if expected != 0 && observed != 0 && expected != observed {
        return CapturedAction::Finished;
    }
    if zombie { return CapturedAction::Finished; }
    // 身份读不到或标记被清除时不杀，也不假定已退出而放开环境锁。
    if expected == 0 || observed == 0 || !managed { return CapturedAction::Wait; }
    CapturedAction::Kill
}

#[cfg(unix)]
fn process_may_exist(pid: sysinfo::Pid) -> bool {
    !matches!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid.as_u32() as i32), None),
        Err(nix::errno::Errno::ESRCH),
    )
}

#[cfg(windows)]
fn process_may_exist(pid: sysinfo::Pid) -> bool {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use winapi::um::{
        processthreadsapi::OpenProcess, synchapi::WaitForSingleObject,
        winbase::WAIT_OBJECT_0, winnt::{PROCESS_QUERY_LIMITED_INFORMATION, SYNCHRONIZE},
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid.as_u32()) };
    if handle.is_null() {
        // ERROR_INVALID_PARAMETER 表示 PID 已不存在；权限或其它错误保守等待。
        return std::io::Error::last_os_error().raw_os_error() != Some(87);
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle as _) };
    unsafe { WaitForSingleObject(handle.as_raw_handle() as _, 0) != WAIT_OBJECT_0 }
}

/// 最终发信号时必须再次确认运行时类型：Unix exec 不会改变 PID/启动时间。
fn cleanup_process_allowed(process: &sysinfo::Process, launcher_pid: u32,
    session: Option<&crate::runtime_ownership::Session>) -> bool {
    if let Some(session) = session {
        return session.matches(process.environ())
            && crate::environment_cleanup::runtime_process(&process.name().to_string_lossy());
    }
    // 租约 fixture 本身是 Rust 测试二进制；生产构建不存在此例外。
    #[cfg(test)]
    {
        backend_env::is_managed_child(process.environ(), launcher_pid)
            && crate::runtime_ownership::value(process.environ(), "AZURPILOT_CLEANUP_FIXTURE_ROLE")
                .and_then(std::ffi::OsStr::to_str)
                .is_some_and(|role| matches!(role, "owned" | "detached" | "late" | "orphan"))
            && process.cmd().windows(2).any(|arguments| arguments[0] == "--exact"
                && arguments[1] == "backend::tests::cleanup_lease_fixture")
    }
    #[cfg(not(test))]
    { let _ = launcher_pid; false }
}

/// 只处理固定身份；每轮重新读取标记，发出 kill 后仍等到确认退出。
fn reap_captured_processes(mut captured: Vec<CapturedProcess>, launcher_pid: u32,
    session: Option<&crate::runtime_ownership::Session>, candidate: Option<&Path>) {
    let started = std::time::Instant::now();
    let mut warned = false;
    while !captured.is_empty() {
        let pids = captured.iter().map(|process| process.pid).collect::<Vec<_>>();
        // 每轮新建，避免刷新失败后继续使用上轮缓存的环境标记。
        let mut system = sysinfo::System::new();
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&pids), true, cleanup_refresh_kind(),
        );
        captured.retain(|target| {
            if !process_may_exist(target.pid) { return false; }
            let Some(process) = system.process(target.pid) else {
                return process_may_exist(target.pid);
            };
            // Windows 可能在同一秒内复用 PID；只有 native 创建时间确实不同才完成旧目标。
            if target.identity.is_some_and(|identity| identity.confirmed_replaced(process)) { return false; }
            let action = captured_action(
                target.start_time, process.start_time(),
                process.status() == sysinfo::ProcessStatus::Zombie,
                cleanup_process_allowed(process, launcher_pid, session),
            );
            if action == CapturedAction::Finished { return false; }
            // 读取失败与身份被替换不同；未核实固定身份前不得放开环境租约。
            let Some(identity) = target.identity.filter(|identity| identity.matches(process)) else { return true; };
            match action {
                CapturedAction::Finished => false,
                CapturedAction::Wait => {
                    // 完整可读、已脱离且并非运行时/不再使用环境时可放开租约。
                    // 仍在私有环境内执行的 Python 即使清了标记也继续等待。
                    if session.is_some() && !process.environ().is_empty() && process.exe().is_some()
                        && !process.cmd().is_empty() && process.cwd().is_some()
                        && (!crate::environment_cleanup::runtime_process(&process.name().to_string_lossy())
                            || candidate.is_some_and(|path| !crate::environment_cleanup::process_uses_environment(process, path))) {
                        false
                    } else { true }
                }
                CapturedAction::Kill => {
                    identity.kill_if(|fresh| cleanup_process_allowed(fresh, launcher_pid, session));
                    true
                }
            }
        });
        if captured.is_empty() { break; }
        if !warned && started.elapsed() >= Duration::from_secs(5) {
            warned = true;
            warn!(remaining = captured.len(), "Keeping the private environment lease until captured backend processes exit");
        }
        sleep(Duration::from_millis(100));
    }
}

/// 兜底回收固定的旧会话进程，确认退出之前继续持有私有环境租约。
impl Drop for ManagedBackend {
    fn drop(&mut self) {
        self.capture_cleanup_processes();
        // child 仍为 Some 说明尚未走过 terminate（terminate 会 take 掉句柄），
        // 直接强杀进程组并调用 wait 回收子进程内核表项，避免僵尸进程残留。
        if let Some(mut child) = self.child.take() {
            match child.kill() {
                Ok(_) => {
                    let _ = child.wait();
                }
                Err(e) => warn!("Failed to kill gui.py process: {:?}", e),
            }
        }
        let captured = self.cleanup_processes.take().unwrap_or_default();
        let environment = self.environment.take();
        start_cleanup_worker(cleanup_tracker(), captured, std::process::id(), environment, self.cleanup_session.take());
    }
}

/// 将子进程异常退出表述为可读原因：优先取 gui.py 写在日志里的失败原因，
/// 取不到时退回端口与退出码。
fn backend_exit_error(config: &WebuiLaunchConfig, status: &ExitStatus) -> anyhow::Error {
    // 非零退出码即 Python 侧的分类错误码（deploy ErrorCodes / gui EXIT_*），
    // 以 AZURPILOT_ERROR 前缀携带，由 launcher::split_error_code 提取。
    let code_prefix = status
        .code()
        .filter(|code| *code != 0)
        .map(|code| format!("AZURPILOT_ERROR:{code}: "))
        .unwrap_or_default();
    match read_backend_failure_reason() {
        Some(reason) => anyhow!("{code_prefix}{reason}（端口 {}，{status}）", config.port),
        None => anyhow!(
            "{code_prefix}后端在端口 {} 就绪前退出：{status}（未能从日志读取失败原因）",
            config.port
        ),
    }
}

/// 读取当日 gui 日志尾部记录的失败原因。日志尚未写出时返回 None，由调用方退回通用提示。
pub(crate) fn read_backend_failure_reason() -> Option<String> {
    // 优先读当日日志；跨零点启动（如启动器挂到次日）当日文件尚未建立时，
    // 退回目录中修改时间最新的一份。
    let log_directory = azurpilot_repo_dir().join("log");
    let today = log_directory.join(format!("{}_gui.txt", Local::now().format("%Y-%m-%d")));
    let log_path = if today.is_file() {
        today
    } else {
        newest_gui_log(&log_directory)?
    };
    read_log_tail(&log_path).and_then(|tail| extract_failure_reason(&tail))
}

/// 取目录中最新的一份 gui 日志；跨零点启动时当日文件尚未建立。
fn newest_gui_log(directory: &Path) -> Option<PathBuf> {
    std::fs::read_dir(directory)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with("_gui.txt"))
        })
        .max_by_key(|path| path.metadata().and_then(|meta| meta.modified()).ok())
}

/// 日志为 UTF-8，从尾部按字符边界回溯，避免截断多字节字符。
fn read_log_tail(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = length.saturating_sub(BACKEND_FAILURE_LOG_TAIL_BYTES);
    if start > 0 {
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(start)).ok()?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    // 起始偏移可能落在 UTF-8 多字节字符中间，先跳过开头的 UTF-8 连续字节（0x80..=0xBF）
    let slice = if start > 0 {
        let mut offset = 0;
        while offset < bytes.len() && (bytes[offset] & 0xC0) == 0x80 {
            offset += 1;
        }
        &bytes[offset..]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(slice);
    if start == 0 {
        return Some(text.into_owned());
    }
    // 起始偏移可能落在字符中间，丢掉不完整的首行。
    text.split_once('\n').map(|(_, tail)| tail.to_owned())
}

/// 日志行形如「时间 | 级别 | [GUI] AzurPilot Web服务启动失败：原因」，取最后一次的原因。
fn extract_failure_reason(log_tail: &str) -> Option<String> {
    log_tail
        .lines()
        .rev()
        .find_map(|line| line.split_once(BACKEND_FAILURE_LOG_MARKER))
        .map(|(_, reason)| reason.trim().to_owned())
        .filter(|reason| !reason.is_empty())
}

/// 读取崩溃报告的原始详情：(原因, 详情文本)。
///
/// 复用失败原因的日志定位逻辑（当日或最新 `_gui.txt` 尾部）。详情取尾部中
/// 最后一个结构化错误块（`[错误] ... / 原因 / 影响 / 建议 / Traceback`）起
/// 到末尾的内容——gui.py 的致命错误都先写该块再写失败标记，因此它包含真正
/// 的异常类型和堆栈；找不到块时退回整个日志尾部。
///
/// 读取失败返回 `(None, String::new())`，由调用方退用已有错误文本。
pub(crate) fn read_backend_failure_detail() -> (Option<String>, String) {
    let log_directory = azurpilot_repo_dir().join("log");
    let today = log_directory.join(format!("{}_gui.txt", Local::now().format("%Y-%m-%d")));
    let log_path = if today.is_file() {
        today
    } else {
        match newest_gui_log(&log_directory) {
            Some(path) => path,
            None => return (None, String::new()),
        }
    };
    let tail = match read_log_tail(&log_path) {
        Some(tail) => tail,
        None => return (None, String::new()),
    };
    let reason = extract_failure_reason(&tail);
    let detail = extract_error_block(&tail).unwrap_or_else(|| tail.trim_end().to_owned());
    (reason, detail)
}

/// 从日志尾部截取最后一个结构化错误块到末尾。
///
/// 块起始标志为行内出现 `[错误]`；错误块的后续行（原因/影响/建议/异常/
/// Traceback）通常不带日志前缀，因此直接从该行截到尾部即可完整保留。
fn extract_error_block(log_tail: &str) -> Option<String> {
    let lines: Vec<&str> = log_tail.lines().collect();
    let start = lines
        .iter()
        .rposition(|line| line.contains("[错误]"))?;
    let block = lines[start..].join("\n");
    let block = block.trim_end().to_owned();
    if block.is_empty() {
        None
    } else {
        Some(block)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_receipt_completes_only_after_reaping_and_releasing_its_lease() {
        use std::sync::atomic::Ordering;
        struct LeaseProbe {
            tracker: Arc<CleanupTracker>,
            released: Arc<AtomicBool>,
        }
        impl Drop for LeaseProbe {
            fn drop(&mut self) {
                assert_eq!(self.tracker.state.lock().unwrap().pending, 1);
                self.released.store(true, Ordering::SeqCst);
            }
        }
        let tracker = Arc::new(CleanupTracker::default());
        let receipt = tracker.register();
        let released = Arc::new(AtomicBool::new(false));
        let lease = LeaseProbe { tracker: tracker.clone(), released: released.clone() };
        receipt.complete_after(lease, || {
            assert!(!released.load(Ordering::SeqCst));
            assert_eq!(tracker.state.lock().unwrap().pending, 1);
        });
        tracker.wait(&AtomicBool::new(false), Duration::ZERO).unwrap();
        assert!(released.load(Ordering::SeqCst));
    }

    #[test]
    fn cleanup_wait_timeout_and_cancel_never_complete_an_unfinished_receipt() {
        use std::sync::atomic::Ordering;
        let tracker = Arc::new(CleanupTracker::default());
        let receipt = tracker.register();
        let cancel = Arc::new(AtomicBool::new(false));
        let error = tracker.wait(&cancel, Duration::ZERO).unwrap_err();
        assert_eq!(error.to_string(), rust_i18n::t!("uv_runtime.environment_in_use").to_string());
        assert_eq!(tracker.state.lock().unwrap().pending, 1);
        let waiter_tracker = tracker.clone();
        let waiter_cancel = cancel.clone();
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let waiter = std::thread::spawn(move || {
            let result = waiter_tracker.wait(&waiter_cancel, Duration::from_secs(30));
            sender.send(result).unwrap();
        });
        cancel.store(true, Ordering::SeqCst);
        let error = receiver.recv_timeout(Duration::from_secs(1)).unwrap().unwrap_err();
        assert_eq!(error.to_string(), rust_i18n::t!("launcher.cancelled").to_string());
        waiter.join().unwrap();
        assert_eq!(tracker.state.lock().unwrap().pending, 1);
        receipt.complete_after((), || {});
        cancel.store(false, Ordering::SeqCst);
        tracker.wait(&cancel, Duration::ZERO).unwrap();
    }

    #[test]
    fn abandoned_cleanup_receipt_cannot_report_success() {
        let tracker = Arc::new(CleanupTracker::default());
        drop(tracker.register());
        assert!(tracker.wait(&AtomicBool::new(false), Duration::ZERO).is_err());
    }

    #[test]
    fn captured_identity_rechecks_start_time_and_preserves_detached_or_unknown_processes() {
        assert_eq!(captured_action(10, 10, false, true), CapturedAction::Kill);
        assert_eq!(captured_action(10, 11, false, true), CapturedAction::Finished);
        assert_eq!(captured_action(10, 10, true, true), CapturedAction::Finished);
        assert_eq!(captured_action(10, 10, false, false), CapturedAction::Wait);
        assert_eq!(captured_action(0, 10, false, true), CapturedAction::Wait);
        assert_eq!(captured_action(10, 0, false, true), CapturedAction::Wait);
    }

    const LEASE_FIXTURE: &str = "backend::tests::cleanup_lease_fixture";
    const LEASE_KEY: &str = "cccccccccccccccccccc";
    const LEASE_ENVIRONMENT: &str = "uv-cccccccccccccccccccc";

    fn lease_fixture_command(role: &str, directory: &Path) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", LEASE_FIXTURE, "--nocapture"])
            .env("AZURPILOT_CLEANUP_FIXTURE_ROLE", role)
            .env("AZURPILOT_CLEANUP_FIXTURE_DIRECTORY", directory)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit());
        backend_env::configure(&mut command, std::process::id(), "isolated-cleanup-fixture");
        command.create_no_window();
        command
    }

    #[test]
    fn cleanup_lease_fixture() {
        let Ok(role) = std::env::var("AZURPILOT_CLEANUP_FIXTURE_ROLE") else { return; };
        let directory = PathBuf::from(std::env::var_os("AZURPILOT_CLEANUP_FIXTURE_DIRECTORY").unwrap());
        #[cfg(unix)]
        if role == "root" {
            let mut command = lease_fixture_command("orphan", &directory);
            // 后代归属原测试启动器，而不是短命根进程。
            for key in backend_env::LAUNCHER_PID_ENVS {
                command.env(key, std::env::var(key).unwrap());
            }
            let _worker = command.spawn().unwrap();
            wait_until(|| directory.join("orphan").is_file(), "worker did not initialize");
            return;
        }
        #[cfg(unix)]
        if role == "orphan" {
            unsafe {
                nix::sys::signal::signal(
                    nix::sys::signal::Signal::SIGTERM,
                    nix::sys::signal::SigHandler::SigIgn,
                ).unwrap();
            }
        }
        std::fs::write(directory.join(&role), std::process::id().to_string()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while !directory.join(format!("release-{role}")).exists()
            && std::time::Instant::now() < deadline {
            sleep(Duration::from_millis(10));
        }
    }

    fn wait_until(mut predicate: impl FnMut() -> bool, message: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !predicate() {
            assert!(std::time::Instant::now() < deadline, "{message}");
            sleep(Duration::from_millis(10));
        }
    }

    fn fixture_identity(directory: &Path, role: &str) -> CapturedProcess {
        let mut pid = None;
        wait_until(|| {
            pid = std::fs::read_to_string(directory.join(role)).ok().and_then(|text| text.parse::<u32>().ok());
            pid.is_some()
        }, "fixture did not publish its PID");
        let pid = sysinfo::Pid::from_u32(pid.unwrap());
        let mut system = sysinfo::System::new();
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[pid]), true, cleanup_refresh_kind(),
        );
        let process = system.process(pid).expect("fixture process exists");
        assert_ne!(process.start_time(), 0);
        assert!(process.environ().iter().any(|value| {
            value == &std::ffi::OsString::from(format!("AZURPILOT_CLEANUP_FIXTURE_ROLE={role}"))
        }));
        CapturedProcess { pid, start_time: process.start_time(), identity: crate::runtime_ownership::ProcessIdentity::capture(process) }
    }

    #[cfg(unix)]
    fn fixture_alive(target: CapturedProcess) -> bool {
        let mut system = sysinfo::System::new();
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[target.pid]), true, cleanup_refresh_kind(),
        );
        system.process(target.pid).is_some_and(|process| {
            process.start_time() == target.start_time
                && process.status() != sysinfo::ProcessStatus::Zombie
        })
    }

    struct FixtureChild(std::process::Child);
    impl Drop for FixtureChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    const PORT_FIXTURE: &str = "backend::tests::isolated_port_fixture";
    const PORT_ROLES: &[&str] = &["runtime", "native", "foreign", "external", "detached"];

    fn port_fixture_command(executable: &Path, role: &str, directory: &Path) -> Command {
        let mut command = Command::new(executable);
        command.args(["--exact", PORT_FIXTURE, "--nocapture"])
            .env("AP_BACKEND_PORT_FIXTURE_ROLE", role)
            .env("AP_BACKEND_PORT_FIXTURE_DIRECTORY", directory)
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit()).create_no_window();
        #[cfg(windows)]
        command.env("__COMPAT_LAYER", "RunAsInvoker");
        command
    }

    fn random_loopback_listener() -> std::net::TcpListener {
        loop {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            if listener.local_addr().unwrap().port() != 22267 { return listener; }
        }
    }

    #[test]
    fn isolated_port_fixture() {
        let Ok(role) = std::env::var("AP_BACKEND_PORT_FIXTURE_ROLE") else { return; };
        let directory = PathBuf::from(std::env::var_os("AP_BACKEND_PORT_FIXTURE_DIRECTORY").unwrap());
        let data = directory.join("data");
        let candidate = data.join("environments").join(LEASE_KEY).join(LEASE_ENVIRONMENT);
        let executable_name = if cfg!(windows) { "python.exe" } else { "python" };
        let native = directory.join("native").join(if cfg!(windows) { "listener.exe" } else { "listener" });
        if role == "owner" {
            let session = crate::runtime_ownership::Session::create(&data, LEASE_KEY).unwrap();
            let foreign = crate::runtime_ownership::Session::create(&directory.join("foreign-data"), LEASE_KEY).unwrap();
            for role in PORT_ROLES.iter().copied().chain(if cfg!(unix) { Some("exec-runtime") } else { None }) {
                let executable = match role {
                    "native" => native.clone(),
                    "foreign" => directory.join("outside").join(executable_name),
                    _ => candidate.join(executable_name),
                };
                let mut command = port_fixture_command(&executable, role, &directory);
                command.current_dir(directory.join("outside"))
                    .env("VIRTUAL_ENV", &candidate).env("UV_PROJECT_ENVIRONMENT", &candidate);
                if role == "foreign" { foreign.configure(&mut command); }
                else { session.configure(&mut command); }
                if role == "external" {
                    for prefix in ["AP_", "ALAS_"] {
                        for field in ["LAUNCHER_PID", "LAUNCHER_START", "LAUNCHER_INSTALL", "LAUNCHER_REPOSITORY", "LAUNCHER_SESSION"] {
                            command.env_remove(format!("{prefix}{field}"));
                        }
                    }
                }
                if role == "detached" { command.env_remove("ALAS_LAUNCHER_PID"); }
                let _child = command.spawn().unwrap();
                wait_until(|| directory.join(format!("{role}.json")).is_file(), "port listener did not start");
            }
            std::fs::write(directory.join("owner-ready"), "ready").unwrap();
        } else {
            let listener = random_loopback_listener();
            let port = listener.local_addr().unwrap().port();
            std::fs::write(directory.join(format!("{role}.json")), serde_json::to_vec(&serde_json::json!({
                "pid": std::process::id(), "port": port,
            })).unwrap()).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(40);
            while !directory.join(format!("release-{role}")).is_file() && std::time::Instant::now() < deadline {
                #[cfg(unix)]
                if role == "exec-runtime" && directory.join("exec-now").is_file() {
                    use std::os::unix::process::CommandExt;
                    // 保留 Session 环境和固定 PID/start；换成明确非 runtime 的 native 可执行文件。
                    let error = port_fixture_command(&native, "exec-native", &directory).exec();
                    panic!("fixture exec failed: {error}");
                }
                sleep(Duration::from_millis(10));
            }
            drop(listener);
            return;
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(40);
        while !directory.join("release-owner").is_file() && std::time::Instant::now() < deadline {
            sleep(Duration::from_millis(10));
        }
    }

    struct PortFixtureTarget {
        role: &'static str,
        captured: CapturedProcess,
        port: u16,
        directory: PathBuf,
    }

    impl PortFixtureTarget {
        fn read(directory: &Path, role: &'static str) -> Self {
            let mut record = None;
            wait_until(|| {
                record = std::fs::read(directory.join(format!("{role}.json"))).ok()
                    .and_then(|bytes| serde_json::from_slice::<JsonValue>(&bytes).ok());
                record.is_some()
            }, "port fixture did not publish its listener");
            let record = record.unwrap();
            let pid = sysinfo::Pid::from_u32(record["pid"].as_u64().unwrap().try_into().unwrap());
            let port: u16 = record["port"].as_u64().unwrap().try_into().unwrap();
            assert_ne!(port, 22267);
            let system = crate::runtime_ownership::inventory().unwrap();
            let process = system.process(pid).expect("port fixture process exists");
            assert_eq!(crate::runtime_ownership::value(process.environ(), "AP_BACKEND_PORT_FIXTURE_ROLE"), Some(std::ffi::OsStr::new(role)));
            let identity = crate::runtime_ownership::ProcessIdentity::capture(process).expect("fixture identity is readable");
            Self { role, captured: CapturedProcess { pid, start_time: process.start_time(), identity: Some(identity) }, port, directory: directory.to_owned() }
        }

        fn alive(&self) -> bool {
            crate::runtime_ownership::inventory().unwrap().process(self.captured.pid).is_some_and(|process| {
                self.captured.identity.unwrap().matches(process) && process.status() != sysinfo::ProcessStatus::Zombie
            })
        }
    }

    impl Drop for PortFixtureTarget {
        fn drop(&mut self) {
            // 仅回收此临时目录发布的固定身份；Unix exec 后仍允许收尾自身 native fixture。
            self.captured.identity.unwrap().kill_if(|process| {
                crate::runtime_ownership::value(process.environ(), "AP_BACKEND_PORT_FIXTURE_DIRECTORY") == Some(self.directory.as_os_str())
                    && crate::runtime_ownership::value(process.environ(), "AP_BACKEND_PORT_FIXTURE_ROLE")
                        .and_then(std::ffi::OsStr::to_str).is_some_and(|role| role == self.role || (self.role == "exec-runtime" && role == "exec-native"))
                    && process.cmd().windows(2).any(|arguments| arguments[0] == "--exact" && arguments[1] == PORT_FIXTURE)
            });
        }
    }

    struct PortFixture {
        targets: Vec<PortFixtureTarget>,
        owner: FixtureChild,
        directory: tempfile::TempDir,
    }

    impl PortFixture {
        fn start() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let candidate = directory.path().join("data/environments").join(LEASE_KEY).join(LEASE_ENVIRONMENT);
            for path in [&candidate, &directory.path().join("native"), &directory.path().join("outside")] {
                std::fs::create_dir_all(path).unwrap();
            }
            let executable = std::env::current_exe().unwrap();
            let runtime_name = if cfg!(windows) { "python.exe" } else { "python" };
            std::fs::copy(&executable, candidate.join(runtime_name)).unwrap();
            std::fs::copy(&executable, directory.path().join("outside").join(runtime_name)).unwrap();
            let native = directory.path().join("native").join(if cfg!(windows) { "listener.exe" } else { "listener" });
            std::fs::copy(&executable, &native).unwrap();
            let owner = FixtureChild(port_fixture_command(&native, "owner", directory.path()).spawn().unwrap());
            let mut targets = Vec::new();
            for role in PORT_ROLES.iter().copied().chain(if cfg!(unix) { Some("exec-runtime") } else { None }) {
                targets.push(PortFixtureTarget::read(directory.path(), role));
            }
            wait_until(|| directory.path().join("owner-ready").is_file(), "port fixture owner did not finish setup");
            Self { targets, owner, directory }
        }

        fn target(&self, role: &str) -> &PortFixtureTarget { self.targets.iter().find(|target| target.role == role).unwrap() }

        fn stop_owner(&mut self) {
            std::fs::write(self.directory.path().join("release-owner"), "exit").unwrap();
            wait_until(|| self.owner.0.try_wait().unwrap().is_some(), "port fixture owner did not exit");
        }
    }

    #[test]
    fn port_recovery_requires_exited_session_and_preserves_native_foreign_and_detached_listeners() {
        let mut fixture = PortFixture::start();
        let data = fixture.directory.path().join("data");
        let cancel = AtomicBool::new(false);
        let runtime = fixture.target("runtime");
        let error = kill_processes_using_port_for_install(runtime.port, &cancel, &data, LEASE_KEY).unwrap_err();
        assert_eq!(error.to_string(), port_in_use(runtime.port, runtime.captured.pid.as_u32()).to_string());
        assert!(runtime.alive(), "a live Session owner must protect its listener");
        fixture.stop_owner();
        let runtime = fixture.target("runtime");
        let system = crate::runtime_ownership::inventory().unwrap();
        let process = system.process(runtime.captured.pid).unwrap();
        let session = crate::runtime_ownership::Session::from_environment(&data, LEASE_KEY, process.environ()).unwrap().expect("fixture has a complete Session");
        assert!(session.owner_exited(&system));
        kill_processes_using_port_for_install(runtime.port, &cancel, &data, LEASE_KEY).unwrap();
        wait_until(|| !runtime.alive(), "stale Session runtime survived port recovery");
        assert!(pids_using_tcp_port(runtime.port).unwrap().is_empty());
        for role in ["native", "foreign", "external", "detached"] {
            let target = fixture.target(role);
            if role == "native" {
                let system = crate::runtime_ownership::inventory().unwrap();
                let process = system.process(target.captured.pid).unwrap();
                assert!(crate::runtime_ownership::Session::from_environment(&data, LEASE_KEY, process.environ()).unwrap().is_some(), "native fixture must retain this install's complete Session");
                assert!(!crate::environment_cleanup::runtime_process(&process.name().to_string_lossy()));
            }
            let error = kill_processes_using_port_for_install(target.port, &cancel, &data, LEASE_KEY).unwrap_err();
            assert_eq!(error.to_string(), port_in_use(target.port, target.captured.pid.as_u32()).to_string());
            assert!(target.alive(), "protected {role} listener was killed");
        }
    }

    #[cfg(unix)]
    #[test]
    fn fresh_reaper_permission_preserves_a_runtime_that_execed_to_native() {
        let fixture = PortFixture::start();
        let target = fixture.target("exec-runtime");
        let system = crate::runtime_ownership::inventory().unwrap();
        let process = system.process(target.captured.pid).unwrap();
        let session = crate::runtime_ownership::Session::from_environment(&fixture.directory.path().join("data"), LEASE_KEY, process.environ()).unwrap().unwrap();
        assert!(cleanup_process_allowed(process, std::process::id(), Some(&session)));
        std::fs::write(fixture.directory.path().join("exec-now"), "exec").unwrap();
        let native = PortFixtureTarget::read(fixture.directory.path(), "exec-native");
        assert_eq!(target.captured.pid, native.captured.pid);
        assert_eq!(target.captured.start_time, native.captured.start_time);
        assert!(!target.captured.identity.unwrap().kill_if(|fresh| cleanup_process_allowed(fresh, std::process::id(), Some(&session))));
        assert!(native.alive(), "fresh runtime check killed native after exec");
        reap_captured_processes(vec![target.captured], std::process::id(), Some(&session), None);
        assert!(native.alive(), "reaper killed native after exec");
    }

    #[test]
    fn port_release_wait_is_bounded_to_five_seconds_and_cancellable() {
        use std::sync::atomic::Ordering;
        assert_eq!(PORT_RELEASE_TIMEOUT, Duration::from_secs(5));
        let listener = random_loopback_listener();
        let port = listener.local_addr().unwrap().port();
        assert!(pids_using_tcp_port(port).unwrap().contains(&std::process::id()));
        let started = std::time::Instant::now();
        assert!(wait_for_port_release(port, &AtomicBool::new(false)).is_err());
        assert!(started.elapsed() >= PORT_RELEASE_TIMEOUT);
        assert!(started.elapsed() < Duration::from_secs(10), "port release wait exceeded its budget");
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let canceller = std::thread::spawn(move || { sleep(Duration::from_millis(150)); signal.store(true, Ordering::SeqCst); });
        let started = std::time::Instant::now();
        let error = wait_for_port_release(port, &cancel).unwrap_err();
        canceller.join().unwrap();
        assert_eq!(error.to_string(), rust_i18n::t!("launcher.cancelled").to_string());
        assert!(started.elapsed() < Duration::from_secs(3), "port release wait ignored cancellation");
        drop(listener);
    }

    // 后代 fixture 不是当前测试的直接 Child，用固定身份和专属环境标记兜底回收。
    #[cfg(unix)]
    struct FixtureDescendant(CapturedProcess);
    #[cfg(unix)]
    impl Drop for FixtureDescendant {
        fn drop(&mut self) {
            let mut system = sysinfo::System::new();
            system.refresh_processes_specifics(
                sysinfo::ProcessesToUpdate::Some(&[self.0.pid]), true, cleanup_refresh_kind(),
            );
            if let Some(process) = system.process(self.0.pid) {
                if process.start_time() == self.0.start_time
                    && process.environ().iter().any(|value| {
                        value == &std::ffi::OsString::from("AZURPILOT_CLEANUP_FIXTURE_ROLE=orphan")
                    }) {
                    let _ = process.kill();
                }
            }
        }
    }

    fn environment_fixture(directory: &Path) -> crate::environment_cleanup::EnvironmentUse {
        let preparation = crate::environment_cleanup::Preparation::acquire(&directory.join("data"), LEASE_KEY).unwrap();
        let usage = preparation.use_environment(LEASE_ENVIRONMENT).unwrap();
        std::fs::create_dir_all(directory.join("data/environments").join(LEASE_KEY).join(LEASE_ENVIRONMENT)).unwrap();
        usage
    }

    fn environment_available(directory: &Path) -> bool {
        crate::environment_cleanup::Preparation::acquire(&directory.join("data"), LEASE_KEY)
            .and_then(|preparation| preparation.use_environment(LEASE_ENVIRONMENT)).is_ok()
    }

    #[test]
    fn failed_cleanup_dispatch_retains_its_environment_and_pending_receipt() {
        let directory = tempfile::tempdir().unwrap();
        let tracker = Arc::new(CleanupTracker::default());
        let environment = environment_fixture(directory.path());
        tracker.register().retain_environment(Some(environment));
        assert!(tracker.wait(&AtomicBool::new(false), Duration::ZERO).is_err());
        assert!(!environment_available(directory.path()), "dispatch failure must not release the lease");
        // 仅测试局部 tracker 的析构；生产 tracker 是进程级 static，退出前不会释放。
        drop(tracker);
        assert!(environment_available(directory.path()));
    }

    #[test]
    fn local_cleanup_tracker_waits_for_a_still_running_detached_fixture() {
        let directory = tempfile::tempdir().unwrap();
        let mut command = lease_fixture_command("detached", directory.path());
        command.env_remove("ALAS_LAUNCHER_PID");
        let mut child = FixtureChild(command.spawn().unwrap());
        let target = fixture_identity(directory.path(), "detached");
        let tracker = Arc::new(CleanupTracker::default());
        let environment = environment_fixture(directory.path());
        start_cleanup_worker(&tracker, vec![target], std::process::id(), Some(environment), None);
        assert!(tracker.wait(&AtomicBool::new(false), Duration::from_millis(50)).is_err());
        assert!(child.0.try_wait().unwrap().is_none(), "detached fixture must remain alive");
        assert!(!environment_available(directory.path()));
        std::fs::write(directory.path().join("release-detached"), "exit").unwrap();
        wait_until(|| child.0.try_wait().unwrap().is_some(), "detached fixture did not exit");
        tracker.wait(&AtomicBool::new(false), Duration::from_secs(5)).unwrap();
        assert!(environment_available(directory.path()), "receipt completed before releasing its lease");
    }

    #[test]
    fn delayed_cleanup_keeps_lease_for_detached_process_and_never_adopts_new_session() {
        let directory = tempfile::tempdir().unwrap();
        let mut owned = FixtureChild(lease_fixture_command("owned", directory.path()).spawn().unwrap());
        let owned_id = fixture_identity(directory.path(), "owned");
        let mut detached_command = lease_fixture_command("detached", directory.path());
        detached_command.env_remove("ALAS_LAUNCHER_PID");
        let mut detached = FixtureChild(detached_command.spawn().unwrap());
        let detached_id = fixture_identity(directory.path(), "detached");
        let usage = environment_fixture(directory.path());
        // 显式给出本测试身份；fixture 不是 Python，不会扫描或回收其它测试进程。
        let backend = ManagedBackend {
            child: None, environment: Some(usage),
            cleanup_processes: Some(vec![owned_id, detached_id]), cleanup_session: None,
        };
        let mut late = FixtureChild(lease_fixture_command("late", directory.path()).spawn().unwrap());
        fixture_identity(directory.path(), "late");
        drop(backend);
        wait_until(|| owned.0.try_wait().unwrap().is_some(), "captured owned fixture survived cleanup");
        assert!(detached.0.try_wait().unwrap().is_none(), "detached process must not be killed");
        assert!(late.0.try_wait().unwrap().is_none(), "late session must not be adopted by old cleanup");
        assert!(!environment_available(directory.path()), "a live detached process still pins the environment");
        std::fs::write(directory.path().join("release-detached"), "exit").unwrap();
        wait_until(|| detached.0.try_wait().unwrap().is_some(), "detached fixture did not exit");
        wait_until(|| environment_available(directory.path()), "environment lease was not released after exit");
        assert!(late.0.try_wait().unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn unix_root_exit_retains_worker_lease_until_captured_worker_is_reaped() {
        let directory = tempfile::tempdir().unwrap();
        let child = lease_fixture_command("root", directory.path()).group().spawn().unwrap();
        let worker_id = fixture_identity(directory.path(), "orphan");
        let _worker_guard = FixtureDescendant(worker_id);
        let usage = environment_fixture(directory.path());
        let mut backend = ManagedBackend {
            child: Some(child), environment: Some(usage), cleanup_processes: Some(vec![worker_id]), cleanup_session: None,
        };
        wait_until(|| backend.try_wait().unwrap().is_some(), "root fixture did not exit first");
        assert!(fixture_alive(worker_id));
        backend.terminate().unwrap();
        assert!(fixture_alive(worker_id), "fixture ignores SIGTERM and outlives its root");
        assert!(!environment_available(directory.path()));
        drop(backend);
        wait_until(|| !fixture_alive(worker_id), "captured worker survived cleanup");
        wait_until(|| environment_available(directory.path()), "worker exit did not release the lease");
    }

    /// 启动超时阈值应为 5 分钟，覆盖依赖同步等慢启动场景。
    #[test]
    fn backend_startup_timeout_is_five_minutes() {
        assert_eq!(BACKEND_STARTUP_TIMEOUT, Duration::from_secs(5 * 60));
    }

    /// 超时错误可被精确识别，且不会误判其他 `anyhow` 错误。
    #[test]
    fn backend_startup_timeout_is_identified_without_matching_other_errors() {
        let timeout: anyhow::Error = BackendStartupTimeout { port: 22267 }.into();

        assert!(is_backend_startup_timeout(&timeout));
        assert!(!is_backend_startup_timeout(&anyhow!("other startup error")));
    }
    /// 能从真实格式的 gui 日志行中提取失败原因。
    #[test]
    fn failure_reason_is_extracted_from_a_real_gui_log_line() {
        // 与 rich 日志实际落盘格式一致：时间 | 级别 | 消息
        let line = format!(
            "2026-09-21 20:14:40.595 | ERROR | {BACKEND_FAILURE_LOG_MARKER}React 前端构建失败\r"
        );

        assert_eq!(
            extract_failure_reason(&line).as_deref(),
            Some("React 前端构建失败")
        );
    }

    /// 多条失败记录并存时取最后一次（最新）的原因。
    #[test]
    fn failure_reason_uses_the_last_recorded_failure() {
        let tail =
            format!("{BACKEND_FAILURE_LOG_MARKER}旧原因\n{BACKEND_FAILURE_LOG_MARKER}新原因\n");

        assert_eq!(extract_failure_reason(&tail).as_deref(), Some("新原因"));
    }

    /// 无标记行、或标记后原因为空时，均不产生失败原因。
    #[test]
    fn failure_reason_is_absent_without_the_marker() {
        assert!(extract_failure_reason("2026-09-21 20:14:40 | INFO | 普通日志\n").is_none());
        // 标记出现但原因为空时同样不作为原因
        assert!(extract_failure_reason(&format!("{BACKEND_FAILURE_LOG_MARKER}\n")).is_none());
    }

    /// 从文件中部回溯读取后，落在多字节字符中间的不完整首行应被丢弃。
    #[test]
    fn log_tail_drops_the_incomplete_first_line_after_seeking() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("2026-09-21_gui.txt");
        // 超过读取上限，迫使实现从文件中部定位
        let mut content = "x".repeat(BACKEND_FAILURE_LOG_TAIL_BYTES as usize + 64);
        content.push_str("\n第一行完整\n");
        content.push_str(&format!("{BACKEND_FAILURE_LOG_MARKER}依赖同步失败\n"));
        std::fs::write(&path, content).expect("write log");

        let tail = read_log_tail(&path).expect("tail");

        assert!(!tail.starts_with("xxxx"), "首行应从字符边界之后开始");
        assert_eq!(
            extract_failure_reason(&tail).as_deref(),
            Some("依赖同步失败")
        );
    }

    /// 日志文件不存在时返回 `None` 而非报错。
    #[test]
    fn log_tail_is_absent_for_a_missing_file() {
        assert!(read_log_tail(Path::new("does-not-exist_gui.txt")).is_none());
    }
}
