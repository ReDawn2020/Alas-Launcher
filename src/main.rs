//! AzurPilot 桌面启动器入口与通用辅助功能。
//! React 页面驱动本地 Alas 的启动、停止和环境修复。

// 在 Windows 上不创建默认控制台窗口
#![windows_subsystem = "windows"]

/// 开机自启动管理。
mod autostart;
/// gui.py 后端子进程的托管（启动、就绪探测、终止等）。
mod backend;
/// 后端环境协议的新旧名称与进程归属判断。
mod backend_env;
/// Windows 后端 Job：回收工作进程，同时允许模拟器显式脱离。
#[cfg(windows)]
mod backend_process;
mod cancel;
/// 前端安装与构建命令：可取消、限量诊断输出与脱敏。
mod build_command;
/// 后端 WebUI v1 本机控制通道：托盘查询实例与启停调度器。
mod control_api;
mod format_util;
mod fs_util;
/// 后端确认可用后安全回收旧私有环境。
mod environment_cleanup;
/// Rust 自身的 HTTP/3 优先联网与安全回退。
mod http_client;
/// 多语言（i18n）初始化与本地化支持。
mod i18n;
mod launcher;
/// 本机启动器 WS：控制、通知、心跳与免密票据。
mod launcher_control;
mod launcher_protocol;
/// 连接错误的 zsui 原生弹窗（Windows；非 Windows 由 React 弹窗负责）。
mod native_dialog;
/// 后端前端构建所需的 Node.js 检测与便携运行时自动下载。
mod nodejs;
/// 平台原生通知与点击回调。
mod notify;
/// “阻止计算机自动睡眠”设置对应的三平台电源锁。
mod power;
/// 统一的启动进度状态、快照与推送节奏。
mod progress;
/// 启动冲突：启动前检查并自动回收 WebUI 端口占用进程。
mod process_conflict;
/// 启动器行为设置：SQLite 存储、Tauri 命令与开机自启副作用。
mod settings;
mod sources;
mod task_process;
mod runtime_ownership;
/// Windows 托盘右键自绘弹窗菜单（原生 HMENU 不可定制样式）。
mod tray_menu;
mod repository;
/// 重启助手：设置页保存安装目录后，由同一 exe 等旧进程退出再启动新实例。
mod restart;
mod windows;
use windows::*;
mod components;
/// 后端崩溃报告：退出码人话映射与日志详情提取。
mod crash_report;
/// 首次部署、组件更新与后端配置。
mod self_update;
mod update_watch;
mod setup;
/// 锁定版本的 uv 引导与独立项目环境。
mod uv_runtime;
/// 窗口工具（控制台附着状态等平台辅助）。
mod window_util;

#[macro_use]
extern crate rust_i18n;
i18n!("locales", fallback = "en");

use anyhow::{anyhow, Context, Result};
use base64::{prelude::BASE64_STANDARD, Engine};
use chrono::Local;
use rust_i18n::t;
use std::{
    fs,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};
#[cfg(any(windows, target_os = "macos"))]
use tauri::image::Image;
use tauri::{
    webview::{PageLoadEvent, PageLoadPayload},
    Emitter, Manager, State, Url, WebviewWindow,
};
use tauri_plugin_dialog::{DialogExt, FilePath};
use tracing::{error, info, warn};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, Layer};

/// macOS 托盘图标（2x 分辨率 PNG）：Retina 屏幕菜单栏使用的高清版本。
#[cfg(target_os = "macos")]
const MENUBAR_ICON_2X: &[u8] = include_bytes!("../icons/menubar@2x.png");
/// macOS 托盘图标（1x 分辨率 PNG）：2x 图标解码失败时的降级备选。
#[cfg(target_os = "macos")]
const MENUBAR_ICON_1X: &[u8] = include_bytes!("../icons/menubar.png");
/// Windows 系统托盘图标（PNG）。使用内嵌字节而非文件路径，保证打包后
/// 即使资源缺失托盘图标也能正常加载。
#[cfg(windows)]
const WINDOWS_TRAY_ICON: &[u8] = include_bytes!("../icons/icon.png");
const BACKEND_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const BACKEND_NAVIGATION_TIMEOUT: Duration = Duration::from_secs(10);
/// 所有 WebView 窗口统一使用的 User-Agent（伪装为 Electron 40）。
/// 由 build.rs 从 tauri.conf.json 的 UA 模板注入版本后写入，单一来源。
const WEBVIEW_USER_AGENT: &str = env!("AZURPILOT_WEBVIEW_UA");
/// 请求"启动后最小化到托盘"的命令行参数。
const START_MINIMIZED_ARGS: &[&str] = &["--start-minimized", "/start-minimized"];

// ---------------------------------------------------------------------------
// 启动器信任免密登录
//
// 启动器为每次会话生成一个随机信任密钥，经 backend_env 的双名称环境变量注入到
// gui.py 子进程。WebUI 启动后会据当前 --key / deploy.yaml Password 登记该
// 密钥；窗口导航前通过 WS 换发一次性票据，再由后端认证浏览器会话。
// 票据不包含 WebUI 密码，其他浏览器仍走原密码门禁。
// 手动 gui.py 启动时密钥未注入，WebUI 端整体关闭该通道。
// ---------------------------------------------------------------------------
/// 信任密钥的原始随机字节数（base64 编码后约 32 字符）。
const TRUST_SECRET_LENGTH: usize = 24;
/// 本次会话的信任密钥缓存：首次调用时生成并全程复用，进程结束即失效。
static LAUNCHER_TRUST_SECRET: OnceLock<String> = OnceLock::new();

/// 生成（首次）并返回本次会话的启动器信任密钥。
pub(crate) fn launcher_trust_secret() -> &'static str {
    LAUNCHER_TRUST_SECRET.get_or_init(|| {
        use rand::RngCore;
        let mut bytes = [0u8; TRUST_SECRET_LENGTH];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        BASE64_STANDARD.encode(bytes)
    })
}

/// 通过本次后端会话的 WS 换取一次性票据，失败时进入正常首页。
fn webui_navigate_url(
    port: u16,
    channel: Option<Arc<launcher_control::LauncherChannel>>,
) -> String {
    match channel.and_then(|channel| channel.login_ticket().ok()) {
        Some(ticket) => format!("http://127.0.0.1:{port}/?launcherTicket={ticket}"),
        None => backend_url(port),
    }
}

/// URL 的日志安全形式：只保留 scheme/host/port/path，剔除 query，避免
/// 启动器的一次性登录票据经日志落盘。
fn redacted_url_log(url: &Url) -> String {
    let Some(host) = url.host_str() else {
        return url.to_string();
    };
    let mut out = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        out.push(':');
        out.push_str(&port.to_string());
    }
    out.push_str(url.path());
    out
}

#[cfg(target_os = "macos")]
fn tray_icon_for_platform() -> Image<'static> {
    info!("Loading macOS tray icon from embedded bytes...");
    let result = Image::from_bytes(MENUBAR_ICON_2X)
        .or_else(|_| {
            info!("2x icon failed, trying 1x...");
            Image::from_bytes(MENUBAR_ICON_1X)
        })
        .unwrap_or_else(|err| {
            error!(
                ?err,
                "Failed to load tray icon from embedded menubar icon bytes (2x and 1x)."
            );
            panic!("Failed to load tray icon from embedded menubar icon bytes: {err}");
        });
    info!("Tray icon loaded successfully");
    result
}

/// 加载 Windows 托盘图标（从内嵌 PNG 字节解码）。
///
/// # Panics
/// 图标字节解码失败时 panic——没有图标时托盘无法创建。
#[cfg(windows)]
fn tray_icon_for_platform() -> Image<'static> {
    Image::from_bytes(WINDOWS_TRAY_ICON).unwrap_or_else(|err| {
        error!(?err, "Failed to load tray icon from embedded icon bytes.");
        panic!("Failed to load tray icon from embedded icon bytes: {err}");
    })
}

fn launcher_arg_present(flags: &[&str]) -> bool {
    std::env::args().skip(1).any(|arg| {
        let arg = arg.to_ascii_lowercase();
        flags.iter().any(|flag| arg == *flag)
    })
}

/// 是否以"启动后最小化到托盘"模式启动。
fn start_minimized_arg_present() -> bool {
    launcher_arg_present(START_MINIMIZED_ARGS)
}

fn main() -> Result<()> {
    launcher::run()
}

fn initialize_logging() -> Result<WorkerGuard> {
    // 启动器自身日志写入便携数据目录（exe 相邻 .alas/log），不污染源码仓库目录。
    let log_dir = crate::repository::data_dir().join("log");
    let log_filename = today_launcher_log_filename();
    truncate_log_file(&log_dir, &log_filename)?;
    // rolling::never 不做按时间/大小轮转，固定写当日文件（启动时已先截断）。
    let file_appender = tracing_appender::rolling::never(log_dir, log_filename);
    let (non_blocking_file, guard) = tracing_appender::non_blocking(file_appender);

    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking_file)
        .with_ansi(false)
        .with_target(false)
        .with_filter(tracing::level_filters::LevelFilter::DEBUG);
    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_filter(tracing::level_filters::LevelFilter::DEBUG);

    tracing_subscriber::registry()
        .with(file_layer)
        .with(stderr_layer)
        .init();

    Ok(guard)
}

/// 确保日志目录存在并把日志文件截断为空（File::create 语义）。
/// 每次启动重新记录，避免单文件无限增长。
///
/// # Errors
/// 目录创建或文件创建失败时返回 Err。
fn truncate_log_file(log_dir: &Path, filename: &str) -> Result<()> {
    fs::create_dir_all(log_dir)?;
    let path = log_dir.join(filename);
    fs::File::create(&path)
        .with_context(|| format!("truncate launcher log file {}", path.display()))?;
    Ok(())
}

/// Tauri 命令：由注入的 window.saveAs 调用（见 page_load_injector）。
///
/// 前端传入文件名与 base64 编码的文件内容，此处解码后弹出系统"另存为"
/// 对话框并写盘。无返回值，失败仅记录日志。
#[tauri::command]
fn save_as(app_handle: tauri::AppHandle, filename: &str, data: &str) {
    match BASE64_STANDARD.decode(data) {
        // 解码成功：弹出系统"另存为"对话框；写盘在回调中完成，失败只记日志。
        Ok(decoded_data) => app_handle
            .dialog()
            .file()
            .set_file_name(filename)
            .save_file(move |path| {
                let result: Result<()> = (move || {
                    let file_path = path.as_ref().and_then(FilePath::as_path).ok_or_else(|| {
                        anyhow!(t!(
                            "errors.invalid_file_path",
                            path = format!("{:?}", &path)
                        ))
                    })?;
                    fs::write(file_path, &decoded_data)?;
                    info!("Saved file to {:?}", file_path);
                    Ok(())
                })();
                if let Err(e) = result {
                    error!("Failed to save file: {:?}", e);
                }
            }),
        Err(e) => {
            error!("Failed to decode file content: {:?}", e);
        }
    }
}

/// Tauri 命令：把今天的 GUI 日志（log/{日期}_gui.txt）另存到用户选择的位置。
/// 返回被保存的文件名；读取失败时返回错误字符串。
#[tauri::command]
fn download_today_gui_log(app_handle: tauri::AppHandle) -> std::result::Result<String, String> {
    download_log_file(app_handle, today_gui_log_filename(), "GUI")
}

/// Tauri 命令：把今天的启动器日志（log/{日期}_launcher.txt）另存到用户
/// 选择的位置。返回被保存的文件名；读取失败时返回错误字符串。
#[tauri::command]
fn download_today_launcher_log(
    app_handle: tauri::AppHandle,
) -> std::result::Result<String, String> {
    download_log_file(app_handle, today_launcher_log_filename(), "launcher")
}

/// 读取指定日志文件并弹出另存为对话框。
///
/// # Errors
/// 以 Err(String) 返回（前端直接展示）：获取工作目录或读取日志文件失败时
/// 携带本地化错误文案；保存对话框是异步的，写盘失败只记日志。
fn download_log_file(
    app_handle: tauri::AppHandle,
    filename: String,
    log_name: &str,
) -> std::result::Result<String, String> {
    let log_name = log_name.to_owned();
    let source_path = crate::repository::data_dir()
        .join("log")
        .join(&filename);
    if !source_path.is_file() {
        return Err(t!(
            "errors.read_log_file",
            path = source_path.to_string_lossy().to_string(),
            error = "file not found".to_string()
        )
        .to_string());
    }

    app_handle
        .dialog()
        .file()
        .set_file_name(&filename)
        .save_file(move |path| {
            let log_name_for_save = log_name.clone();
            let source_path_for_save = source_path.clone();
            let result: Result<()> = (move || {
                let file_path = path.as_ref().and_then(FilePath::as_path).ok_or_else(|| {
                    anyhow!(t!(
                        "errors.invalid_file_path",
                        path = format!("{:?}", &path)
                    ))
                })?;
                fs::copy(&source_path_for_save, file_path)?;
                info!("Saved {} log to {:?}", log_name_for_save, file_path);
                Ok(())
            })();
            if let Err(e) = result {
                error!("Failed to save {} log: {:?}", log_name, e);
            }
        });

    Ok(filename)
}

/// 生成今天的 GUI 日志文件名（{日期}_gui.txt，日期取本地时区）。
fn today_gui_log_filename() -> String {
    format!("{}_gui.txt", Local::now().format("%Y-%m-%d"))
}

/// log 归档进度事件载荷：done/total 为已写入与总计字节数。
#[derive(Clone, serde::Serialize)]
struct LogArchiveProgress {
    done: u64,
    total: u64,
}

/// Tauri 命令：弹出 zip 另存为对话框（带过滤器与预填文件名），
/// 返回用户选择的目标路径；取消时返回 None。
///
/// # Errors
/// 对话框通道关闭时返回错误字符串。
#[tauri::command]
async fn prompt_log_archive_path(
    window: tauri::WebviewWindow,
    app_handle: tauri::AppHandle,
) -> std::result::Result<Option<String>, String> {
    crate::launcher::authorize(&window, true)?;
    let archive_name = format!("Alas-log-{}.zip", Local::now().format("%Y-%m-%d"));
    let mut builder = app_handle.dialog().file();
    builder = builder.add_filter("ZIP", &["zip"]);
    builder = builder.set_file_name(&archive_name);
    // 默认定位到系统"下载"文件夹；获取失败时交给系统记忆的位置。
    if let Some(downloads) = dirs::download_dir() {
        builder = builder.set_directory(downloads);
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    builder.save_file(move |path| {
        let _ = sender.send(path.map(|p| p.to_string()));
    });
    tauri::async_runtime::spawn_blocking(move || receiver.recv())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Tauri 命令：把 log 目录顶层文件打包为 zip 写入 target 路径。
/// 打包在后台线程执行，逐文件向 launcher 窗口发进度事件
/// （launcher://log-archive-progress，done/total 字节）。返回文件数。
///
/// # Errors
/// 日志目录缺失、目录扫描或 zip 写入失败时返回本地化错误字符串。
#[tauri::command]
async fn download_log_archive(
    window: tauri::WebviewWindow,
    app_handle: tauri::AppHandle,
    target: String,
) -> std::result::Result<usize, String> {
    crate::launcher::authorize(&window, true)?;
    let log_dir = crate::repository::data_dir().join("log");
    if !log_dir.is_dir() {
        return Err(t!(
            "errors.log_dir_missing",
            path = log_dir.to_string_lossy().to_string()
        )
        .to_string());
    }
    let mut files: Vec<(std::path::PathBuf, String, u64)> = Vec::new();
    for entry in std::fs::read_dir(&log_dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let size = entry.metadata().map_err(|e| e.to_string())?.len();
        files.push((path, entry.file_name().to_string_lossy().to_string(), size));
    }
    if files.is_empty() {
        return Err(t!(
            "errors.log_dir_missing",
            path = log_dir.to_string_lossy().to_string()
        )
        .to_string());
    }
    let total: u64 = files.iter().map(|(_, _, size)| *size).sum();
    let emitter = app_handle;
    tauri::async_runtime::spawn_blocking(move || {
        let file = fs::File::create(&target).map_err(|e| e.to_string())?;
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut done: u64 = 0;
        for (path, name, size) in &files {
            zip.start_file(name.clone(), options.clone())
                .map_err(|e| e.to_string())?;
            let mut source = fs::File::open(path).map_err(|e| e.to_string())?;
            std::io::copy(&mut source, &mut zip).map_err(|e| e.to_string())?;
            done += size;
            let _ = emitter.emit_to(
                "launcher",
                "launcher://log-archive-progress",
                LogArchiveProgress { done, total },
            );
        }
        zip.finish().map_err(|e| e.to_string())?;
        if let Err(e) = reveal_in_file_manager(std::path::Path::new(&target)) {
            warn!("Failed to reveal log archive: {:?}", e);
        }
        Ok(files.len())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 在系统文件管理器中定位指定文件（Windows 资源管理器选中、macOS 访达
/// 显示、Linux 打开所在目录）。失败仅由调用方记录，不影响保存结果。
fn reveal_in_file_manager(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        // explorer /select 需要反斜杠路径；"/select," 与路径作为一个参数传入。
        Command::new("explorer")
            .arg(format!(
                "/select,{}",
                path.to_string_lossy().replace('/', "\\")
            ))
            .spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::process::Command;
        Command::new("open")
            .args(["-R", &path.to_string_lossy()])
            .spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::process::Command;
        if let Some(parent) = path.parent() {
            Command::new("xdg-open").arg(parent).spawn()?;
        }
    }
    Ok(())
}

/// 生成今天的启动器日志文件名（{日期}_launcher.txt，日期取本地时区）。
fn today_launcher_log_filename() -> String {
    format!("{}_launcher.txt", Local::now().format("%Y-%m-%d"))
}

/// Tauri 命令：隐藏主窗口并最小化到托盘（自定义标题栏的"托盘化"按钮与
/// 关闭选择菜单的"最小化到托盘"选项均调用此命令）。
#[tauri::command]
fn window_hide(app_handle: tauri::AppHandle) -> tauri::Result<()> {
    minimize_main_window_to_tray(&app_handle);
    Ok(())
}

/// Tauri 命令：最小化窗口到任务栏（splash 与标题栏的最小化按钮调用）。
#[tauri::command]
fn window_minimize(window: WebviewWindow) -> tauri::Result<()> {
    minimize_window(&window)
}

/// Tauri 命令：切换窗口最大化/还原状态。
/// 返回切换后是否处于最大化，供标题栏按钮同步图标。
#[tauri::command]
fn window_toggle_maximize(window: WebviewWindow) -> tauri::Result<bool> {
    if window.is_maximized()? {
        window.unmaximize()?;
        Ok(false)
    } else {
        window.maximize()?;
        Ok(true)
    }
}

/// Tauri 命令：关闭窗口（splash 的关闭按钮调用；主窗口的关闭行为由
/// RunEvent::WindowEvent 的 CloseRequested 分支按平台处理）。
#[tauri::command]
fn window_close(window: WebviewWindow) -> tauri::Result<()> {
    window.close()
}

/// Tauri 命令：用户在关闭选择菜单确认退出时调用——置位放行标志并以
/// 退出码 0 结束应用，使 ExitRequested 分支放行真正的关停（含终止后端）。
#[tauri::command]
fn window_exit_application(app_handle: tauri::AppHandle) -> Result<(), String> {
    app_handle
        .state::<Arc<launcher::Launcher>>()
        .exit()
        .map_err(|e| e.to_string())
}

/// Tauri 命令：按 CSS 像素内容尺寸调整当前窗口大小（崩溃报告窗自适应高度）。
///
/// 前端测量内容区实际高度后传入逻辑像素尺寸，这里按窗口 DPI 换算为物理像素，
/// 使无边框弹窗高度精确贴合内容，而不是固定一个大尺寸留下空白。
#[tauri::command]
fn window_fit_content(window: WebviewWindow, width: u32, height: u32) -> tauri::Result<()> {
    use tauri::LogicalSize;
    // LogicalSize 由 Tauri 按窗口当前 DPI 自动换算为物理像素。
    window.set_size(LogicalSize::new(width, height))
}

/// Tauri 命令：开始拖动窗口（标题栏拖拽区与 splash 拖拽区调用）。
#[tauri::command]
fn window_start_dragging(window: WebviewWindow) -> tauri::Result<()> {
    window.start_dragging()
}

/// Tauri 命令：查询窗口当前是否处于最大化（标题栏按钮同步图标用）。
#[tauri::command]
fn window_is_maximized(window: WebviewWindow) -> tauri::Result<bool> {
    window.is_maximized()
}

/// Tauri 命令：错误页面的"重试连接"按钮（含每秒自动重试）调用。
///
/// 在阻塞线程中等待后端端口恢复可达，随后换发免密令牌并导航过去；
/// 超时未恢复返回 Ok(false)（前端提示"仍然失败"），恢复并成功导航返回
/// Ok(true)。
///
/// # Errors
/// 以 Err(String) 返回：阻塞任务失败、URL 解析或导航失败时携带错误信息。
#[tauri::command]
async fn retry_backend_connection(
    window: WebviewWindow,
    controller: State<'_, Arc<launcher::Launcher>>,
) -> std::result::Result<bool, String> {
    // main 与独立连接弹窗窗口均可发起重试；capabilities 已限定本地窗口。
    if window.label() != "main" && window.label() != "connection" {
        warn!("Rejected backend retry from window '{}'", window.label());
        return Err(t!("launcher.forbidden").to_string());
    }
    let port = controller.port();
    let task = controller.snapshot().task_id;
    // 等待与换发免密令牌均含阻塞调用，统一放在阻塞线程中执行。
    let navigation_controller = controller.inner().clone();
    let target_url = tauri::async_runtime::spawn_blocking(move || {
        if wait_for_backend_connection(port, BACKEND_NAVIGATION_TIMEOUT).is_err() {
            return None;
        }
        Some(navigation_controller.webui_url())
    })
    .await
    .map_err(|e| {
        error!("Backend retry task failed: {e:?}");
        e.to_string()
    })?;

    let Some(target_url) = target_url else {
        return Ok(false);
    };

    if controller.snapshot().task_id != task || !controller.snapshot().backend_running {
        return Ok(false);
    }
    let url = Url::parse(&target_url).map_err(|e| e.to_string())?;
    // 无论由哪个窗口发起，导航回 WebUI 的都是 main 窗口。
    let target = if window.label() == "main" {
        Some(window.clone())
    } else {
        window.app_handle().get_webview_window("main")
    };
    let Some(target) = target else {
        return Ok(false);
    };
    target.navigate(url).map_err(|e| {
        error!("Failed to navigate to reconnected backend: {e:?}");
        e.to_string()
    })?;
    // 后端已恢复：连接错误独立弹窗随之关闭（弹窗窗口自身调用时亦然）。
    crate::native_dialog::close_connection_dialog(window.app_handle());
    Ok(true)
}

/// 页面加载完成回调：向主窗口页面注入启动器辅助 JS。
///
/// 注入内容（一个幂等的 IIFE）：阻止浏览器历史后退；把 window.saveAs
/// 覆盖为"经 FileReader 转 base64 后调用 Tauri save_as 命令"的版本；并
/// 拼入自定义标题栏脚本（macOS 除外，见 main_window_titlebar_injection_script）。
fn page_load_injector(webview: WebviewWindow, payload: PageLoadPayload<'_>) {
    // 只在加载完成（Finished）时注入：开始加载阶段文档尚未就绪，注入无效。
    if payload.event() == PageLoadEvent::Finished {
        info!(
            "Injecting saveFile function to loaded page: {}",
            redacted_url_log(payload.url())
        );
        let injected_js = r#"
if (!window.azurpilot_launcher_injected) {
    window.azurpilot_launcher_injected = true;
    (function () {
        // Prevent going back
        history.pushState(null, document.title, location.href);
        window.addEventListener('popstate', event => {
            history.pushState(null, document.title, location.href);
        });
        // Overwrite original saveAs function
        window.saveAs = function (blob, filename) {
            const reader = new FileReader();
            reader.onload = async () => {
                const data = reader.result.split(',')[1];
                const tauriInvoke =
                    (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke)
                    || (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke);
                if (typeof tauriInvoke === 'function') {
                    tauriInvoke('save_as', { filename, data });
                }
            };
            reader.readAsDataURL(blob);
        };
__AZURPILOT_TITLEBAR_SCRIPT__
    })();
}
"#
        .replace(
            "__AZURPILOT_TITLEBAR_SCRIPT__",
            &main_window_titlebar_injection_script(),
        );
        // 注入失败不影响页面本身功能，仅记录日志。
        if let Err(e) = webview.eval(&injected_js) {
            error!("Failed to inject JS to webview: {:?}", e);
        }
    }
}

fn backend_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/")
}
