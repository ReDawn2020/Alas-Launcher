//! 启动器状态机及任务调度。所有环境操作必须先在同一把锁下取得任务槽位。
#[cfg(any(windows, target_os = "macos"))]
use crate::tray_icon_for_platform;
use crate::{
    backend::{ManagedBackend, WebuiLaunchConfig},
    crash_report::{self, CrashReport},
    initialize_logging,
    launcher_control::{start_launcher_channel, ChannelHandler, LauncherChannel},
    notify::NotificationClickHandler,
    progress::{self, SplashUpdate},
    setup::{self, get_deploy_config, setup_azurpilot_repo, setup_environment},
    start_minimized_arg_present,
    windows::*,
};
// window_util 仅在 Windows 控制台探测中使用；拆出按平台导入避免 Linux 告警。
#[cfg(windows)]
use crate::window_util;
use crate::window_util::CreateNoWindow;
use anyhow::{bail, Result};
use rust_i18n::t;
use serde::Serialize;
use std::sync::Condvar;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::Emitter;
#[cfg(any(windows, target_os = "macos"))]
use tauri::tray::TrayIconBuilder;
use tauri::{Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use tracing::{debug, info, warn};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Checking,
    UpdateAvailable,
    Updating,
    Idle,
    Deploying,
    Starting,
    Running,
    Stopping,
    Repairing,
    Cancelling,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Operation {
    Check,
    Update,
    Deploy,
    Start,
    Stop,
    Repair,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Snapshot {
    pub sequence: u64,
    pub task_id: u64,
    pub phase: Phase,
    pub operation: Option<Operation>,
    pub update_version: Option<String>,
    /// 更新清单中的更新说明；随版本信息一并展示在首页。
    pub update_notes: Option<String>,
    pub update_checked: bool,
    pub backend_running: bool,
    pub deployment_required: bool,
    pub progress: Option<SplashUpdate>,
    pub error: Option<String>,
    pub error_code: Option<i32>,
    /// 面向用户的友好提示：网络类错误时给出“请检查互联网连接”等可行动建议。
    /// 原始技术细节仍在 `error`，供日志卡片与排障使用。
    pub error_hint: Option<String>,
    /// 后端崩溃报告（启动失败 / 运行期意外退出时填充），供独立崩溃报告窗口展示。
    pub crash: Option<CrashReport>,
    pub connection_error: Option<String>,
    pub message: Option<String>,
    /// 启动或运行时的端口占用进程，供首页冲突对话框展示与用户确认。
    pub conflict: Option<Vec<crate::process_conflict::ConflictProcess>>,
    pub can_start: bool,
    pub can_start_offline: bool,
    pub can_deploy: bool,
    pub can_repair: bool,
    pub can_stop: bool,
    pub can_check: bool,
    pub can_update: bool,
    pub can_cancel: bool,
}

struct Model {
    view: Snapshot,
    active: bool,
    cancel: Arc<AtomicBool>,
    committing: bool,
    exiting: bool,
    dirty: bool,
    progress: progress::ProgressState,
}

impl Model {
    fn new() -> Self {
        Self {
            view: Snapshot {
                sequence: 1,
                task_id: 0,
                phase: Phase::Idle,
                operation: None,
                update_version: None,
                update_notes: None,
                update_checked: false,
                backend_running: false,
                deployment_required: true,
                progress: None,
                error: None,
                error_code: None,
                error_hint: None,
                crash: None,
                connection_error: None,
                message: None,
                conflict: None,
                can_start: false,
                can_start_offline: false,
                can_deploy: false,
                can_repair: false,
                can_stop: false,
                can_check: true,
                can_update: false,
                can_cancel: false,
            },
            active: false,
            cancel: Arc::new(AtomicBool::new(false)),
            committing: false,
            exiting: false,
            dirty: true,
            progress: Default::default(),
        }
    }

    fn snapshot(&self) -> Snapshot {
        let mut view = self.view.clone();
        let free = !self.active && !self.exiting;
        let ready = free && !view.backend_running;
        view.can_start = ready && !view.deployment_required;
        view.can_start_offline &= view.can_start && view.phase == Phase::Error && view.operation == Some(Operation::Start);
        view.can_deploy = ready && view.deployment_required;
        view.can_repair = ready;
        view.can_stop = free && view.backend_running;
        view.can_check = false;
        view.can_update = false;
        view.can_cancel = self.active && !self.committing && !self.exiting;
        view
    }

    fn touch(&mut self) {
        self.view.sequence += 1;
        self.dirty = true;
    }

    fn begin(&mut self, operation: Operation) -> Result<(u64, Arc<AtomicBool>)> {
        let view = self.snapshot();
        let allowed = match operation {
            Operation::Check => view.can_check,
            Operation::Update => view.can_update,
            Operation::Start => view.can_start,
            Operation::Deploy => view.can_deploy,
            Operation::Repair => view.can_repair,
            Operation::Stop => view.can_stop,
        };
        if !allowed {
            bail!(t!("launcher.busy"));
        }
        self.active = true;
        self.committing = false;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.progress = Default::default();
        self.view.task_id += 1;
        self.view.phase = match operation {
            Operation::Check => Phase::Checking,
            Operation::Update => Phase::Updating,
            Operation::Start => Phase::Starting,
            Operation::Deploy => Phase::Deploying,
            Operation::Stop => Phase::Stopping,
            Operation::Repair => Phase::Repairing,
        };
        self.view.operation = Some(operation);
        self.view.can_start_offline = false;
        self.view.error_hint = None;
        self.view.crash = None;
        self.view.progress = None;
        self.view.error = None;
        self.view.error_code = None;
        self.view.conflict = None;
        self.view.message = None;
        if operation == Operation::Check {
            self.view.update_checked = false;
        }
        self.touch();
        Ok((self.view.task_id, self.cancel.clone()))
    }

    fn begin_start(&mut self, offline_task: Option<u64>) -> Result<(u64, Arc<AtomicBool>)> {
        if let Some(id) = offline_task {
            if id != self.view.task_id || !self.snapshot().can_start_offline { bail!(t!("launcher.busy")); }
        }
        self.begin(Operation::Start)
    }

    fn accepts(&self, task: u64) -> bool {
        self.active
            && self.view.task_id == task
            && !self.cancel.load(Ordering::SeqCst)
            && !self.exiting
    }

    fn publish(&mut self, task: u64, update: SplashUpdate) {
        if self.accepts(task) && self.progress.accept(update) {
            self.view.progress = self.progress.latest.clone();
            self.touch();
        }
    }

    fn finish(&mut self, task: u64, result: Result<()>) {
        if self.view.task_id != task {
            return;
        }
        self.active = false;
        self.committing = false;
        if !self.exiting {
            match result {
                Ok(()) => {
                    self.view.phase = if self.view.backend_running {
                        Phase::Running
                    } else {
                        Phase::Idle
                    };
                    self.view.error = None;
                    self.view.error_code = None;
                    self.view.error_hint = None;
                    self.view.crash = None;
                    self.view.progress = None;
                    self.view.conflict = None;
                }
                Err(error) => {
                    self.view.phase = Phase::Error;
                    let (text, code) = split_error_code(&format!("{error:#}"));
                    self.view.error_hint = network_error_hint(&text);
                    // 带分类退出码的启动/部署失败属于后端崩溃，采集报告并弹窗。
                    // 分类码之外的普通任务错误（如 check/update 的网络失败）不弹崩溃窗。
                    if code.is_some_and(is_crash_code) {
                        self.view.crash = Some(crash_report::collect(code, &text));
                    }
                    self.view.error = Some(text);
                    self.view.error_code = code;
                    self.view.conflict = None;
                }
            }
        }
        self.touch();
    }
}

struct Session {
    task: u64,
    streams: Vec<thread::JoinHandle<()>>,
    channel: Arc<LauncherChannel>,
}

struct NativeChannelHandler {
    app: tauri::AppHandle,
    on_click: NotificationClickHandler,
}

impl ChannelHandler for NativeChannelHandler {
    fn autostart(&self, enabled: Option<bool>) -> Result<serde_json::Value> {
        let state = match enabled {
            Some(enabled) => crate::autostart::set_enabled(enabled)?,
            None => crate::autostart::query()?,
        };
        Ok(serde_json::json!({"supported":state.supported,"enabled":state.enabled}))
    }

    fn notification(&self, data: serde_json::Value) -> Result<()> {
        crate::notify::display(&self.app, data, &self.on_click)
    }
}

pub(crate) struct Launcher {
    app: tauri::AppHandle,
    model: Mutex<Model>,
    changed: Condvar,
    backend: Mutex<Option<(u64, ManagedBackend)>>,
    session: Mutex<Option<Session>>,
    allow_exit: Arc<AtomicBool>,
    recreate: Arc<AtomicBool>,
    /// 已通知过的更新版本号，避免轮询期间对同一版本重复发通知。
    port: u16,
    skip_update: bool,
    minimized: bool,
}

impl Launcher {
    fn lock_model(&self) -> std::sync::MutexGuard<'_, Model> {
        self.model.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn lock_backend(&self) -> std::sync::MutexGuard<'_, Option<(u64, ManagedBackend)>> {
        self.backend.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn lock_session(&self) -> std::sync::MutexGuard<'_, Option<Session>> {
        self.session.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// main 窗口重建标记：托盘“显示/隐藏”走恢复路径时需要。
    pub(crate) fn recreate(&self) -> Arc<AtomicBool> {
        self.recreate.clone()
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        self.lock_model().snapshot()
    }

    fn change(&self, change: impl FnOnce(&mut Model)) {
        let mut model = self.lock_model();
        change(&mut model);
        self.changed.notify_all();
    }

    fn publish(&self, task: u64, update: SplashUpdate) {
        self.change(|m| m.publish(task, update));
    }

    fn dispatch(self: &Arc<Self>) {
        let controller = self.clone();
        thread::spawn(move || {
            let mut sent = Instant::now() - progress::UPDATE_INTERVAL;
            #[cfg(any(windows, target_os = "macos"))]
            let mut tray_session = None;
            loop {
                let mut model = controller.lock_model();
                while !model.dirty && !controller.allow_exit.load(Ordering::SeqCst) {
                    model = controller
                        .changed
                        .wait(model)
                        .unwrap_or_else(|p| p.into_inner());
                }
                if controller.allow_exit.load(Ordering::SeqCst) {
                    return;
                }
                let urgent = !model.active
                    || matches!(model.view.phase, Phase::Cancelling | Phase::Error)
                    || model
                        .view
                        .progress
                        .as_ref()
                        .is_some_and(|p| p.is_error || p.progress >= 100.0);
                let delay = progress::UPDATE_INTERVAL.saturating_sub(sent.elapsed());
                if !urgent && !delay.is_zero() {
                    let _ = controller
                        .changed
                        .wait_timeout(model, delay)
                        .unwrap_or_else(|p| p.into_inner());
                    continue;
                }
                model.dirty = false;
                let snapshot = model.snapshot();
                drop(model);
                #[cfg(any(windows, target_os = "macos"))]
                {
                    let current = (snapshot.task_id, snapshot.backend_running);
                    if tray_session != Some(current) {
                        tray_session = Some(current);
                        crate::tray_menu::refresh_tray_instances(&controller.app);
                    }
                }
                let _ = controller
                    .app
                    .emit_to("launcher", "launcher://state", &snapshot);
                if let Some(window) = controller.app.get_webview_window("main") {
                    if is_local_page(&controller.app, &window) {
                        let _ = window.emit("launcher://state", &snapshot);
                    }
                }
                sent = Instant::now();
            }
        });
    }

    fn begin(&self, operation: Operation) -> Result<(u64, Arc<AtomicBool>)> {
        let result = self.lock_model().begin(operation);
        self.changed.notify_all();
        result
    }

    fn finish(&self, task: u64, result: Result<()>) {
        let failed = result.is_err();
        let unavailable = result.as_ref().is_err_and(|error| error.is::<crate::repository::RepositoryUnavailable>());
        let offline = unavailable && setup::offline_ready();
        let conflicts = result
            .as_ref()
            .err()
            .and_then(|error| error.downcast_ref::<StartupConflict>())
            .map(|conflict| conflict.conflicts.clone());
        let deployment_required =
            crate::components::deployment_required(&setup::azurpilot_repo_dir());
        self.change(|m| {
            if m.view.task_id != task { return; }
            m.view.deployment_required = deployment_required;
            m.finish(task, result);
            if unavailable && !m.cancel.load(Ordering::SeqCst) {
                m.view.can_start_offline = offline;
                m.view.error_hint = (!offline).then(|| t!("launcher.offline_incomplete").to_string());
            }
            if let Some(conflicts) = conflicts {
                m.view.conflict = Some(conflicts);
            }
        });
        if failed && !self.lock_model().exiting {
            // 带分类退出码的崩溃已写入 Snapshot.crash，弹出独立崩溃报告窗口。
            if self.lock_model().view.crash.is_some() {
                crate::native_dialog::show_crash_dialog(&self.app);
            }
            let _ = show_launcher_home(&self.app);
        }
    }

    /// 检查本地准备状态；不联系上游启动器更新服务。
    fn check(self: &Arc<Self>, auto_start: bool) -> Result<()> {
        let required = crate::components::deployment_required(&setup::azurpilot_repo_dir());
        self.change(|model| {
            model.view.deployment_required = required;
            model.view.update_checked = true;
            model.view.phase = if model.view.backend_running { Phase::Running } else { Phase::Idle };
            model.touch();
        });
        if auto_start && self.snapshot().can_start { self.start()?; }
        Ok(())
    }

    pub(crate) fn commit_launcher_update(&self, prepare: impl FnOnce() -> Result<()>) -> Result<()> {
        {
            let mut model = self.lock_model();
            if model.active || model.exiting || model.committing || model.view.backend_running {
                bail!(t!("launcher.busy"));
            }
            model.active = true;
            model.committing = true;
            model.touch();
            self.changed.notify_all();
        }
        if let Err(error) = prepare() {
            self.change(|model| {
                model.active = false;
                model.committing = false;
                model.touch();
            });
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn repository_editable(&self) -> bool {
        let model = self.lock_model();
        !model.active && !model.exiting && !model.view.backend_running
    }

    fn deploy(self: &Arc<Self>) -> Result<()> {
        let (task, cancel) = self.begin(Operation::Deploy)?;
        let controller = self.clone();
        thread::spawn(move || {
            let result = (|| {
                crate::components::deploy(
                    &setup::azurpilot_repo_dir(),
                    &mut |mut update: SplashUpdate| {
                        update.progress =
                            ((update.progress - 5.0) / 19.0 * 100.0).clamp(0.0, 100.0);
                        controller.publish(task, update);
                    },
                    cancel.clone(),
                    controller.skip_update,
                    &controller
                        .app
                        .state::<Arc<crate::settings::Store>>()
                        .get()
                        .sources,
                )?;
                ensure_not_cancelled(&cancel)?;
                controller.change(|model| {
                    if model.accepts(task) {
                        model.view.message = Some(t!("launcher.deploy_done").to_string());
                    }
                });
                Ok(())
            })();
            controller.finish(task, result);
        });
        Ok(())
    }

    fn start(self: &Arc<Self>) -> Result<()> { self.start_with_mode(None) }

    fn start_with_mode(self: &Arc<Self>, offline_task: Option<u64>) -> Result<()> {
        let deployment_required =
            crate::components::deployment_required(&setup::azurpilot_repo_dir());
        self.change(|model| {
            model.view.deployment_required = deployment_required;
            model.touch();
        });
        let (task, cancel) = {
            let mut model = self.lock_model();
            let result = model.begin_start(offline_task)?;
            self.changed.notify_all();
            result
        };
        let controller = self.clone();
        thread::spawn(move || {
            let result = (|| {
                crate::backend::wait_for_previous_cleanup(&cancel)?;
                crate::backend::kill_processes_using_port(controller.port, &cancel)?;
                info!(port = controller.port, "Startup port checked");
                let started = Instant::now();
                let settings = controller.app.state::<Arc<crate::settings::Store>>().get();
                let offline = offline_task.is_some();
                let skip = offline || controller.skip_update || settings.skip_repository_update;
                let environment = setup_azurpilot_repo(
                    |u| controller.publish(task, u),
                    cancel.clone(),
                    skip, offline, &settings,
                )?;
                ensure_not_cancelled(&cancel)?;
                let mut config =
                    WebuiLaunchConfig::from_deploy_config(get_deploy_config().as_ref());
                config.port = controller.port;
                controller.publish(
                    task,
                    SplashUpdate::loading(t!("splash.starting"), t!("splash.starting_backend"), 97),
                );
                let backend = ManagedBackend::new_cancellable(&config, &cancel, environment, skip)?;
                // Prevent cancellation racing with adoption of a newly spawned backend.
                {
                    let mut model = controller.model.lock().unwrap();
                    if !model.accepts(task) {
                        bail!(t!("launcher.cancelled"));
                    }
                    *controller.backend.lock().unwrap() = Some((task, backend));
                    model.view.backend_running = true;
                    model.view.connection_error = None;
                }
                info!(elapsed_ms = started.elapsed().as_millis() as u64, offline, skip, "ALAS startup to backend readiness");
                controller.start_session(task);
                let store = controller.app.state::<Arc<crate::settings::Store>>();
                if let Err(error) = store.flush_language(controller.port) {
                    warn!("Language sync pending: {error:#}");
                }
                Ok(())
            })();
            let success = result.is_ok();
            controller.finish(task, result);
            if success && !controller.model.lock().unwrap().exiting {
                if controller.minimized {
                    #[cfg(target_os = "linux")]
                    hide_launcher_home(&controller.app);
                } else {
                    controller.open_webui();
                }
            }
        });
        Ok(())
    }

    fn repair(self: &Arc<Self>) -> Result<()> {
        let (task, cancel) = self.begin(Operation::Repair)?;
        let controller = self.clone();
        thread::spawn(move || {
            let result = (|| {
                crate::backend::wait_for_previous_cleanup(&cancel)?;
                setup::repair_environment(
                    |u| controller.publish(task, u),
                    cancel,
                    &controller.app.state::<Arc<crate::settings::Store>>().get(),
                )?;
                controller.change(|m| {
                    if m.accepts(task) {
                        m.view.message = Some(t!("launcher.repair_done").to_string());
                    }
                });
                Ok(())
            })();
            controller.finish(task, result);
        });
        Ok(())
    }

    fn start_session(self: &Arc<Self>, task: u64) {
        // 重新启动时关闭上一次的崩溃报告窗口。
        let _ = crate::native_dialog::close_crash_dialog(&self.app);
        let stop = Arc::new(AtomicBool::new(false));
        let on_click: NotificationClickHandler = {
            let controller = self.clone();
            let stop = stop.clone();
            Arc::new(move || {
                if !stop.load(Ordering::SeqCst) {
                    controller.open_webui();
                }
            })
        };
        let handler = Arc::new(NativeChannelHandler {
            app: self.app.clone(),
            on_click,
        });
        let (channel, worker) = start_launcher_channel(
            self.port,
            crate::launcher_trust_secret().to_owned(),
            stop.clone(),
            handler,
        );
        let environment = self.lock_backend().as_ref().and_then(|(_, backend)| backend.environment());
        let cleanup_worker = self.start_environment_cleanup(task, stop.clone(), channel.clone(), environment);
        let streams = vec![worker, cleanup_worker];
        *self.lock_session() = Some(Session {
            task,
            streams,
            channel,
        });
        let controller = self.clone();
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(250));
                let exit_status = {
                    let mut backend = controller.lock_backend();
                    backend
                        .as_mut()
                        .filter(|(id, _)| *id == task)
                        .and_then(|(_, b)| b.try_wait().ok().flatten())
                };
                if let Some(status) = exit_status {
                    if !stop.load(Ordering::SeqCst) {
                        controller.unexpected_exit(task, status.code());
                        break;
                    }
                }
            }
        });
    }

    fn start_environment_cleanup(
        self: &Arc<Self>, task: u64, stop: Arc<AtomicBool>, channel: Arc<LauncherChannel>,
        environment: Option<crate::environment_cleanup::EnvironmentUse>,
    ) -> thread::JoinHandle<()> {
        let controller = self.clone();
        thread::spawn(move || {
            let Some(environment) = environment else { return; };
            let deadline = Instant::now() + Duration::from_secs(5 * 60);
            let mut ready_since = None;
            while !stop.load(Ordering::SeqCst) && Instant::now() < deadline {
                let running = {
                    let model = controller.lock_model();
                    if model.exiting || model.cancel.load(Ordering::SeqCst) || model.view.task_id != task
                        || !model.view.backend_running || matches!(model.view.phase, Phase::Stopping | Phase::Cancelling | Phase::Error) {
                        return;
                    }
                    !model.active && model.view.phase == Phase::Running
                };
                let stable = if running && channel.is_ready() {
                    ready_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(2)
                } else {
                    ready_since = None;
                    false
                };
                if stable && crate::environment_cleanup::webui_page_ready(controller.port, &stop) {
                    let still_running = || {
                        if stop.load(Ordering::SeqCst) || !channel.is_ready() { return false; }
                        {
                            let model = controller.lock_model();
                            if model.exiting || model.active || model.cancel.load(Ordering::SeqCst) || model.view.task_id != task
                                || !model.view.backend_running || model.view.phase != Phase::Running {
                                return false;
                            }
                        }
                        controller.lock_backend().as_mut().is_some_and(|(id, backend)| {
                            *id == task && matches!(backend.try_wait(), Ok(None))
                        })
                    };
                    if let Err(error) = crate::environment_cleanup::cleanup_after_success(&environment, &stop, still_running) {
                        if !stop.load(Ordering::SeqCst) { warn!("Private environment cleanup deferred: {error:#}"); }
                    }
                    return;
                }
                thread::sleep(Duration::from_millis(250));
            }
            if !stop.load(Ordering::SeqCst) {
                info!("Kept previous environments because backend readiness was not confirmed");
            }
        })
    }

    fn unexpected_exit(&self, task: u64, exit_code: Option<i32>) {
        // Claim this session before joining its streams. A simultaneous stop wins safely.
        {
            let mut model = self.lock_model();
            if model.active
                || model.exiting
                || !model.view.backend_running
                || model.view.task_id != task
            {
                return;
            }
            model.active = true;
            model.view.phase = Phase::Stopping;
            model.touch();
        }
        let _ = self.stop_backend();
        let fallback = t!("launcher.backend_exited").to_string();
        let report = crash_report::collect(exit_code, &fallback);
        self.change(|m| {
            m.active = false;
            m.view.backend_running = false;
            m.view.phase = Phase::Error;
            m.view.operation = Some(Operation::Start);
            m.view.error = Some(fallback.clone());
            m.view.error_code = exit_code;
            m.view.connection_error = m.view.error.clone();
            m.view.crash = Some(report);
            m.touch();
        });
        if let Some(window) = self.app.get_webview_window("main") {
            let _ = navigate_to_backend_error(&window, self.port, &fallback);
        }
        // 独立崩溃报告窗口（PCL2 风格：人话摘要 + 可展开详情 + 下载日志）。
        crate::native_dialog::show_crash_dialog(&self.app);
        let _ = show_launcher_home(&self.app);

        // 后端意外退出（如熔断退出码 76 等）时发送系统通知；点击通知唤起启动器主页
        let click_app = self.app.clone();
        let click: crate::notify::NotificationClickHandler = Arc::new(move || {
            let _ = show_launcher_home(&click_app);
        });
        let data = serde_json::json!({
            "title": t!("launcher.backend_exited").to_string(),
            "content": t!("launcher.backend_exited_notify").to_string(),
        });
        if let Err(error) = crate::notify::display(&self.app, data, &click) {
            warn!("Failed to show backend exit notification: {error:#}");
        }
    }

    fn stop_backend(&self) -> Result<()> {
        let session = self.lock_session().take();
        if let Some(session) = &session {
            session.channel.close();
        }
        let result = if let Some((_, mut backend)) = self.lock_backend().take() {
            backend.terminate().map(|_| ())
        } else {
            Ok(())
        };
        if let Some(session) = session {
            for stream in session.streams {
                let _ = stream.join();
            }
            debug!("Stopped backend session {}", session.task);
        }
        result
    }

    fn stop(self: &Arc<Self>) -> Result<()> {
        let (task, _) = self.begin(Operation::Stop)?;
        if let Some(window) = self.app.get_webview_window("main") {
            let _ = window.destroy();
        }
        let controller = self.clone();
        thread::spawn(move || {
            let result = controller.stop_backend();
            controller.change(|m| {
                m.view.backend_running = false;
                m.view.connection_error = None;
                m.view.message = Some(t!("launcher.stopped").to_string());
            });
            controller.finish(task, result);
        });
        Ok(())
    }

    pub(crate) fn connection_error(&self, error: String) {
        self.change(|m| {
            m.view.connection_error = Some(error);
            m.touch();
        });
    }

    pub(crate) fn open_webui(&self) {
        let view = self.snapshot();
        if !view.backend_running || view.phase != Phase::Running {
            let _ = show_launcher_home(&self.app);
            return;
        }
        restore_main_window_from_any_thread(self.app.clone(), self.port, self.recreate.clone());
    }

    pub(crate) fn webui_url(&self) -> String {
        let channel = self
            .session
            .lock()
            .unwrap()
            .as_ref()
            .map(|session| session.channel.clone());
        crate::webui_navigate_url(self.port, channel)
    }

    pub(crate) fn request_close(self: &Arc<Self>) {
        let view = self.snapshot();
        if view.can_cancel {
            let _ = show_launcher_home(&self.app);
            let _ = self
                .app
                .emit_to("launcher", "launcher://close-requested", ());
        } else if view.backend_running {
            hide_launcher_home(&self.app);
        } else if !self.lock_model().active {
            let _ = self.exit();
        }
    }

    /// 取消当前任务但保持启动器运行：置位任务取消标志并切换到 Cancelling
    /// 阶段，任务流程在下一个取消检查点中止，随后以 `launcher.cancelled`
    /// 错误进入错误态；启动器窗口保留，可直接重试或退出。
    ///
    /// # Errors
    /// 任务处于提交（committing）阶段时返回 `launcher.busy`；其余情况返回
    /// `Ok`，包括当前没有活动任务（幂等空操作）。
    pub(crate) fn cancel_task(self: &Arc<Self>) -> Result<()> {
        let mut model = self.lock_model();
        if model.committing {
            bail!(t!("launcher.busy"));
        }
        if !model.active || model.exiting {
            return Ok(());
        }
        model.cancel.store(true, Ordering::SeqCst);
        model.view.phase = Phase::Cancelling;
        model.touch();
        self.changed.notify_all();
        Ok(())
    }

    pub(crate) fn exit(self: &Arc<Self>) -> Result<()> {
        {
            let mut model = self.lock_model();
            if model.committing {
                bail!(t!("launcher.busy"));
            }
            if model.exiting {
                return Ok(());
            }
            model.exiting = true;
            model.cancel.store(true, Ordering::SeqCst);
            model.view.phase = Phase::Cancelling;
            model.touch();
            self.changed.notify_all();
        }
        let controller = self.clone();
        thread::spawn(move || {
            let wait_start = Instant::now();
            let timeout = Duration::from_secs(5);
            let mut model = controller.lock_model();
            while model.active {
                let elapsed = wait_start.elapsed();
                if elapsed >= timeout {
                    warn!(
                        "Active task did not complete within {:?}, forcing shutdown",
                        timeout
                    );
                    break;
                }
                let remaining = timeout - elapsed;
                let (next_model, wait_res) = controller
                    .changed
                    .wait_timeout(model, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                model = next_model;
                if wait_res.timed_out() {
                    warn!("Wait for active task timed out, forcing shutdown");
                    break;
                }
            }
            drop(model);
            if let Err(error) = controller.stop_backend() {
                warn!("Backend shutdown: {error:#}");
            }
            controller.allow_exit.store(true, Ordering::SeqCst);
            controller.changed.notify_all();
            controller.app.exit(0);
        });
        Ok(())
    }

    /// 重启启动器：先起一个后台助手进程等待本进程退出，再启动新实例，
    /// 让“保存安装目录”等必须重启才生效的设置立即落地。
    pub(crate) fn restart(self: &Arc<Self>) -> Result<()> {
        {
            let model = self.lock_model();
            if model.committing || model.active || model.exiting || model.view.backend_running {
                bail!(t!("launcher.busy"));
            }
        }
        let exe = std::env::current_exe()?;
        let mut command = std::process::Command::new(&exe);
        command.arg(crate::restart::HELPER_FLAG)
            .arg(std::process::id().to_string())
            .arg(&exe)
            .create_no_window();
        command.spawn().map_err(|error| anyhow::anyhow!("无法启动重启助手：{error}"))?;
        info!("Restarting launcher to apply the install directory");
        self.allow_exit.store(true, Ordering::SeqCst);
        self.changed.notify_all();
        self.app.exit(0);
        Ok(())
    }
}

pub(crate) fn ensure_not_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::SeqCst) {
        bail!(t!("launcher.cancelled"));
    }
    Ok(())
}

/// 从错误文本提取 `AZURPILOT_ERROR:{code}:` 标记：返回（剥掉标记的文本, 错误码）。
/// Python 侧（AzurPilot deploy/installer.py）以该前缀携带分类退出码。
pub(crate) fn split_error_code(text: &str) -> (String, Option<i32>) {
    const MARK: &str = "AZURPILOT_ERROR:";
    let Some(pos) = text.find(MARK) else {
        return (text.to_string(), None);
    };
    let rest = &text[pos + MARK.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let Ok(code) = digits.parse::<i32>() else {
        return (text.to_string(), None);
    };
    // 剥掉标记本身与其后的消息分隔冒号，保留下一段可读文本。
    let mut clean = String::new();
    clean.push_str(&text[..pos]);
    let after = &rest[digits.len()..];
    clean.push_str(after.strip_prefix(':').unwrap_or(after));
    (clean.trim().to_string(), Some(code))
}

/// 是否属于「后端崩溃」分类退出码：deploy ErrorCodes（1、10-13）与 gui EXIT_*（70-78）。
/// 只有这些码才弹独立崩溃报告窗口；check/update 的普通错误不带此类码。
fn is_crash_code(code: i32) -> bool {
    code == 1 || (10..=13).contains(&code) || (70..=78).contains(&code)
}

/// 端口占用失败携带本轮查询到的进程；上层转入首页冲突确认，不把普通
/// 外部占用误报成后端崩溃。
#[derive(Debug)]
pub(crate) struct StartupConflict {
    pub(crate) conflicts: Vec<crate::process_conflict::ConflictProcess>,
}
impl std::fmt::Display for StartupConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", t!("launcher.conflict_blocked"))
    }
}
impl std::error::Error for StartupConflict {}

pub(crate) fn with_conflict(
    error: anyhow::Error,
    conflicts: Vec<crate::process_conflict::ConflictProcess>,
) -> anyhow::Error {
    anyhow::Error::new(StartupConflict { conflicts }).context(error.to_string())
}

/// 从错误文本识别网络类错误，返回面向用户的可行动提示；非网络错误返回 None。
///
/// 错误来源混杂：既有 i18n 中文（如 `network.deadline` = "网络请求超时"），
/// 也有 reqwest/anyhow 的英文串（如 `HTTP status server error (500)`、
/// `primary unavailable`、`dns error`）。这里按关键词归类，给出统一提示，
/// 原始技术串仍由 `error` 字段保留在日志卡片中供排障。
///
/// 本地后端不可达（`errors.backend_unreachable`）不属于互联网问题，排除在外，
/// 它由独立的连接错误窗口处理。
pub(crate) fn network_error_hint(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();

    // 本地后端错误走独立的连接错误窗口，不套用互联网提示。
    if lower.contains("本地后端") || lower.contains("local backend") {
        return None;
    }

    const NETWORK_MARKERS: &[&str] = &[
        "http", "https", "tls", "ssl", "dns", "tcp", "quic",
        "connection", "connect ", "connected", "refused", "unreachable",
        "timeout", "timed out", "deadline", "download", "download failed",
        "primary unavailable", "network", "socket", "certificate",
        "redirect", "response", "checksum", "sha256", "digest mismatch",
        "网络", "连接", "下载", "超时", "校验", "无法检查", "无法获取组件清单",
    ];
    if !NETWORK_MARKERS.iter().any(|m| lower.contains(m)) {
        return None;
    }

    let hint = if lower.contains("checksum")
        || lower.contains("sha256")
        || lower.contains("digest mismatch")
        || lower.contains("校验")
    {
        t!("errors.network_checksum_hint")
    } else if lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("deadline")
        || lower.contains("超时")
    {
        t!("errors.network_timeout_hint")
    } else if lower.contains("http status")
        || lower.contains("returned http")
        || (lower.contains("http ") && lower.contains("error"))
    {
        t!("errors.network_http_hint")
    } else {
        t!("errors.network_hint")
    };
    Some(hint.to_string())
}

pub(crate) fn is_local_page(app: &tauri::AppHandle, window: &WebviewWindow) -> bool {
    let Ok(url) = window.url() else {
        return false;
    };
    let Ok(local) = local_page_url(app, "") else {
        return false;
    };
    // 只比对 origin：自定义协议域名下全部是启动器内嵌资产，不存在外部
    // 页面；不再限定路径形式（macOS WKWebView 可能对路径做规范化变体，
    // 曾导致本地页面被误判为非本地而拒绝 IPC）。
    same_local_origin(&url, &local)
}

fn conflict_port(controller: &Launcher) -> u16 {
    controller.port
}

#[tauri::command]
async fn launcher_conflicts(
    window: WebviewWindow,
    controller: State<'_, Arc<Launcher>>,
) -> std::result::Result<Vec<crate::process_conflict::ConflictProcess>, String> {
    authorize(&window, false)?;
    let port = conflict_port(controller.inner());
    let inner = controller.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conflicts = crate::process_conflict::inspect(port).map_err(|error| format!("{error:#}"))?;
        {
            let mut model = inner.lock_model();
            if !model.active && !model.exiting && !model.view.backend_running
                && (!conflicts.is_empty() || model.view.conflict.is_some())
            {
                model.view.conflict = if conflicts.is_empty() { None } else { Some(conflicts.clone()) };
                model.touch();
            }
        }
        Ok::<_, String>(conflicts)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn launcher_kill_conflicts(
    window: WebviewWindow,
    controller: State<'_, Arc<Launcher>>,
) -> std::result::Result<Vec<u32>, String> {
    authorize(&window, true)?;
    let Some(confirmed) = controller.snapshot().conflict else {
        return Err(t!("launcher.conflict_confirm_required").to_string());
    };
    if confirmed.is_empty() {
        return Ok(Vec::new());
    }
    {
        let mut model = controller.lock_model();
        if model.active || model.exiting || model.view.backend_running || model.view.conflict.is_none() {
            return Err(t!("launcher.busy").to_string());
        }
        model.view.conflict = None;
        model.view.error = None;
        model.view.error_hint = None;
        model.touch();
    }
    let conflicts = tauri::async_runtime::spawn_blocking(move || {
        crate::process_conflict::terminate(&confirmed).map_err(|error| format!("{error:#}"))
    })
    .await
    .map_err(|error| error.to_string())??;
    controller.change(|m| {
        m.view.phase = if m.view.backend_running { Phase::Running } else { Phase::Idle };
        m.touch();
    });
    Ok(conflicts)
}

#[tauri::command]
fn launcher_start_after_conflict(
    window: WebviewWindow,
    controller: State<'_, Arc<Launcher>>,
) -> std::result::Result<(), String> {
    authorize(&window, true)?;
    {
        let mut model = controller.lock_model();
        if model.active || model.exiting || model.view.backend_running {
            return Err(t!("launcher.busy").to_string());
        }
        model.view.error = None;
        model.view.error_hint = None;
        model.touch();
    }
    let port = conflict_port(controller.inner());
    if crate::process_conflict::inspect(port)
        .map_err(|error| format!("{error:#}"))?
        .iter()
        .any(|item| !item.allowed)
    {
        return Err(t!("launcher.kill_unsafe").to_string());
    }
    controller.change(|m| {
        m.view.conflict = None;
        m.view.error = None;
        m.view.error_hint = None;
        m.touch();
    });
    controller.start().map_err(|error| format!("{error:#}"))
}

// url::Origin treats custom schemes as opaque; compare explicit components so
// tauri://localhost also authorizes correctly on macOS and Linux.
fn same_local_origin(url: &tauri::Url, local: &tauri::Url) -> bool {
    url.scheme() == local.scheme()
        && url.host_str() == local.host_str()
        && url.port() == local.port()
        && url.username().is_empty()
        && url.password().is_none()
}

pub(crate) fn authorize(window: &WebviewWindow, home_only: bool) -> Result<(), String> {
    // 来源由 permissions/launcher.toml 和 capabilities/*.json 交给 Tauri
    // 按本次 IPC 的调用来源校验；这里仅保留窗口标签的防御性检查。
    // 不再读取 WebView 当前 URL，避免 WKWebView 的 URL 查询差异误拒本地调用。
    // tray_menu 弹窗与 crash 崩溃报告窗口只做只读调用（读语言、状态/设置）。
    let label = window.label();
    let read_only_aux = label == crate::tray_menu::TRAY_MENU_LABEL || label == "crash";
    if label != "launcher" && (home_only || (label != "main" && !read_only_aux)) {
        warn!(
            "Rejected IPC from window '{}': home_only={}",
            label, home_only
        );
        return Err(t!("launcher.forbidden").to_string());
    }
    Ok(())
}

#[tauri::command]
fn launcher_context(window: WebviewWindow) -> Result<serde_json::Value, String> {
    authorize(&window, false)?;
    info!("React page context ready: {}", window.label());
    Ok(
        serde_json::json!({ "locale": crate::i18n::detect_locale(), "version": env!("CARGO_PKG_VERSION"), "platform": std::env::consts::OS, "repositoryConfigured": crate::repository::configured() }),
    )
}
#[tauri::command]
fn launcher_snapshot(
    window: WebviewWindow,
    controller: State<'_, Arc<Launcher>>,
) -> Result<Snapshot, String> {
    authorize(&window, false)?;
    debug!("React page snapshot ready: {}", window.label());
    Ok(controller.snapshot())
}

macro_rules! action_command {
    ($name:ident, $method:ident) => {
        #[tauri::command]
        fn $name(
            window: WebviewWindow,
            controller: State<'_, Arc<Launcher>>,
        ) -> Result<(), String> {
            authorize(&window, true)?;
            controller.$method().map_err(|e| format!("{e:#}"))
        }
    };
}
#[tauri::command]
fn launcher_start_offline(window: WebviewWindow, controller: State<'_, Arc<Launcher>>, task_id: u64) -> Result<(), String> {
    authorize(&window, true)?;
    controller.start_with_mode(Some(task_id)).map_err(|error| format!("{error:#}"))
}
action_command!(launcher_start, start);
action_command!(launcher_deploy, deploy);
action_command!(launcher_stop, stop);
action_command!(launcher_repair, repair);
action_command!(launcher_cancel_and_exit, exit);
action_command!(launcher_cancel, cancel_task);
#[tauri::command]
async fn repository_get(window: WebviewWindow) -> Result<crate::repository::Repository, String> {
    authorize(&window, true)?;
    tauri::async_runtime::spawn_blocking(crate::repository::get).await
        .map_err(|error| error.to_string())?.map_err(|error| format!("{error:#}"))
}
#[tauri::command]
fn repository_set(window: WebviewWindow, controller: State<'_, Arc<Launcher>>, repository: crate::repository::Repository) -> Result<crate::repository::Repository, String> {
    authorize(&window, true)?;
    let model = controller.lock_model();
    if model.active || model.exiting || model.view.backend_running { return Err(t!("launcher.busy").to_string()); }
    let result = crate::repository::set(repository).map_err(|error| format!("{error:#}"));
    drop(model);
    result
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RepositoryDirectory {
    /// 设置页保存的便携目录；空串表示使用 exe 旁的 `.alas` / `Alas`。
    saved: String,
    /// 本次进程实际使用的源码仓库目录。
    resolved: String,
    /// 本次进程实际使用的数据目录（`.alas`）。
    data_dir: String,
    /// 目标 Alas 目录不完整时的提示；正常为 null。
    warning: Option<String>,
    /// 保存的安装目录是否已在本进程生效；false 表示需要重启启动器。
    applied: bool,
    /// 该目录里已有的文件/记录，用于确认“直接继承、不重复下载”。
    detected: Option<crate::repository::DirectoryState>,
}

fn repository_directory_snapshot() -> RepositoryDirectory {
    let resolved = crate::setup::azurpilot_repo_dir();
    let stored = crate::repository::stored_portable_root();
    let base = stored.clone().filter(|path| path.is_dir())
        .or_else(|| resolved.parent().map(std::path::Path::to_owned))
        .unwrap_or_else(|| resolved.clone());
    let applied = stored.as_ref().is_some_and(|root| {
        root.is_dir() && crate::setup::same_path(&resolved, &root.join("Alas"))
    });
    let mut warning = match &stored {
        Some(root) if !root.is_dir() => Some(format!(
            "安装目录 {} 当前不可用（可能被移动，或所在磁盘未连接）。启动器不会改在 exe 同目录安装。",
            root.display()
        )),
        _ => crate::setup::repository_warning(&resolved),
    };
    if warning.is_none() && stored.is_some() && !applied {
        warning = Some("安装目录已更改；重启启动器后生效。".to_owned());
    }
    RepositoryDirectory {
        saved: stored.map(|path| path.to_string_lossy().into_owned()).unwrap_or_default(),
        resolved: resolved.to_string_lossy().into_owned(),
        data_dir: crate::repository::data_dir().to_string_lossy().into_owned(),
        warning,
        applied,
        detected: base.is_dir().then(|| crate::repository::inspect_directory(&base)),
    }
}

#[tauri::command]
async fn repository_directory_get(window: WebviewWindow) -> Result<RepositoryDirectory, String> {
    authorize(&window, true)?;
    tauri::async_runtime::spawn_blocking(repository_directory_snapshot).await
        .map_err(|error| error.to_string())
}

#[tauri::command]
fn repository_directory_set(
    window: WebviewWindow,
    controller: State<'_, Arc<Launcher>>,
    path: String,
) -> Result<RepositoryDirectory, String> {
    authorize(&window, true)?;
    let model = controller.lock_model();
    if model.active || model.exiting || model.view.backend_running {
        return Err(t!("launcher.busy").to_string());
    }
    let trimmed = path.trim().to_owned();
    let result = crate::repository::save_portable_root(
        if trimmed.is_empty() { None } else { Some(std::path::Path::new(&trimmed)) },
    )
    .map(|saved| {
        let mut snapshot = repository_directory_snapshot();
        // 保存后尚未重启：resolved/dataDir 仍是旧位置，只提示新目录里的 Alas 是否完整。
        if let Some(root) = saved.as_ref() {
            if let Some(message) = crate::setup::repository_warning(&root.join("Alas")) {
                snapshot.warning = Some(message);
            }
        }
        snapshot
    })
    .map_err(|error| format!("{error:#}"));
    drop(model);
    result
}

/// 保存安装目录等“重启后生效”的设置后立即重启启动器。
/// 重启由同一 exe 的辅助模式在后台等待本进程退出，避免被单实例插件当成第二次启动。
#[tauri::command]
fn launcher_restart(window: WebviewWindow, controller: State<'_, Arc<Launcher>>) -> Result<(), String> {
    authorize(&window, true)?;
    controller.restart().map_err(|error| format!("{error:#}"))
}

/// 打开系统目录选择框；返回选中的绝对路径，由设置页立即保存（自动保存，避免忘记点保存）。
#[tauri::command]
async fn repository_directory_pick(
    app: tauri::AppHandle,
    window: WebviewWindow,
    controller: State<'_, Arc<Launcher>>,
) -> Result<Option<String>, String> {
    authorize(&window, true)?;
    {
        let model = controller.lock_model();
        if model.active || model.exiting || model.view.backend_running {
            return Err(t!("launcher.busy").to_string());
        }
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    app.dialog().file().set_parent(&window).pick_folder(move |path| {
        let _ = sender.send(path.and_then(|path| path.into_path().ok()));
    });
    let picked = tauri::async_runtime::spawn_blocking(move || receiver.recv())
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    Ok(picked.map(|path| path.to_string_lossy().into_owned()))
}

#[tauri::command]
fn launcher_ready(window: WebviewWindow) -> Result<(), String> {
    authorize(&window, true)?;
    crate::update_watch::ready();
    crate::self_update::cleanup_legacy();
    Ok(())
}

#[tauri::command]
async fn launcher_update_check(window: WebviewWindow) -> Result<crate::self_update::UpdateStatus, String> {
    authorize(&window, true)?;
    tauri::async_runtime::spawn_blocking(crate::self_update::check)
        .await.map_err(|e| e.to_string())?.map_err(|error| format!("{error:#}"))
}

#[tauri::command]
async fn launcher_update_apply(
    window: WebviewWindow,
    app: tauri::AppHandle,
    controller: State<'_, Arc<Launcher>>,
) -> Result<(), String> {
    authorize(&window, true)?;
    if !controller.repository_editable() { return Err(t!("launcher.busy").to_string()); }
    let allow_exit = controller.allow_exit.clone();
    tauri::async_runtime::spawn_blocking(move || crate::self_update::apply(&app, &allow_exit))
        .await.map_err(|e| e.to_string())?.map_err(|error| format!("{error:#}"))
}

#[tauri::command]
fn launcher_open_webui(
    window: WebviewWindow,
    controller: State<'_, Arc<Launcher>>,
) -> Result<(), String> {
    authorize(&window, true)?;
    controller.open_webui();
    Ok(())
}
#[tauri::command]
fn launcher_show_home(window: WebviewWindow) -> Result<(), String> {
    authorize(&window, false)?;
    show_launcher_home(window.app_handle()).map_err(|e| e.to_string())?;
    if window.label() == "main" {
        let _ = window.destroy();
    }
    Ok(())
}
#[tauri::command]
fn launcher_back(
    window: WebviewWindow,
    controller: State<'_, Arc<Launcher>>,
) -> Result<(), String> {
    authorize(&window, true)?;
    controller.change(|m| {
        if !m.active {
            m.view.phase = if m.view.backend_running {
                Phase::Running
            } else {
                Phase::Idle
            };
            m.view.error = None;
            m.view.error_hint = None;
            m.view.conflict = None;
            m.view.progress = None;
            m.touch();
        }
    });
    Ok(())
}

pub(crate) fn run() -> Result<()> {
    // 重启助手模式：只等待旧进程退出并启动新实例，不初始化 UI。
    if crate::update_watch::run_if_requested()? { return Ok(()); }
    if let Some(code) = crate::restart::run_if_requested()? { std::process::exit(code); }
    #[cfg(windows)]
    {
        unsafe {
            use winapi::um::wincon::{AttachConsole, ATTACH_PARENT_PROCESS};
            window_util::HAS_CONSOLE.store(AttachConsole(ATTACH_PARENT_PROCESS) != 0, Ordering::Relaxed);
        }
    }
    setup_environment()?;
    let _log_guard = initialize_logging()?;
    crate::i18n::init();
    let allow_exit = Arc::new(AtomicBool::new(false));
    let allow_for_setup = allow_exit.clone();
    let allow_for_run = allow_exit.clone();
    let allow_for_update = allow_for_run.clone();
    let port = WebuiLaunchConfig::from_deploy_config(get_deploy_config().as_ref()).port;
    let preview_deploy =
        cfg!(debug_assertions) && std::env::args().any(|arg| arg == "--preview-deploy");
    let minimized = start_minimized_arg_present();
    let auto_start = std::env::var_os("AZURPILOT_RESUME_START").is_some();
    let settings_store = Arc::new(crate::settings::Store::new());
    // 启动时恢复已保存的语言覆盖，Rust 侧消息与前端一致。
    settings_store.refresh_language();
    crate::i18n::apply_override(settings_store.get().language.as_deref());
    std::env::remove_var("AZURPILOT_RESUME_START");
    info!("Starting React launcher {}", env!("CARGO_PKG_VERSION"));
    let context = tauri::generate_context!();
    #[cfg(windows)]
    let context = {
        // Windows 窗口与托盘统一使用内嵌 PNG，保留透明通道。
        let mut context = context;
        context.set_default_window_icon(Some(tray_icon_for_platform()));
        context
    };
    tauri::Builder::default()
        .on_page_load(|webview, payload| {
            if payload.event() == tauri::webview::PageLoadEvent::Finished {
                if let Some(window) = webview.app_handle().get_webview_window(webview.label()) {
                    sync_webview_visibility(&window);
                }
            }
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_single_instance::init(move |app, _, _| {
            let Some(controller) = app.try_state::<Arc<Launcher>>() else { return; };
            if controller.snapshot().backend_running { controller.open_webui(); }
            else { let _ = show_launcher_home(app); }
        }))
        .invoke_handler(tauri::generate_handler![
            launcher_context, launcher_snapshot, launcher_ready, launcher_start, launcher_start_offline, launcher_deploy, launcher_stop, launcher_repair,
            repository_get, repository_set, repository_directory_get, repository_directory_set, repository_directory_pick,
            launcher_restart,
            launcher_update_check, launcher_update_apply, launcher_open_webui, launcher_show_home,
            launcher_cancel_and_exit, launcher_cancel, launcher_back,
            launcher_conflicts, launcher_kill_conflicts, launcher_start_after_conflict,
            crate::save_as, crate::download_today_gui_log, crate::download_today_launcher_log, crate::retry_backend_connection,
            crate::download_log_archive, crate::prompt_log_archive_path,
            crate::settings::settings_get, crate::settings::settings_set,
            crate::settings::pick_background_file,
            crate::window_hide, crate::window_minimize, crate::window_toggle_maximize, crate::window_close, crate::window_exit_application,
            crate::window_start_dragging, crate::window_is_maximized, crate::window_fit_content,
            crate::tray_menu::tray_menu_action, crate::tray_menu::tray_menu_hide,
            crate::tray_menu::tray_instances, crate::tray_menu::tray_menu_ready
        ])
        .setup(move |app| {
            // 便携模式：背景图保存在 exe 相邻目录，编译期 asset scope 无法预知，
            // 这里运行时把便携背景目录加入 asset 协议作用域，保证自定义背景可读。
            let backgrounds = crate::repository::data_dir().join("backgrounds");
            if let Err(error) = app.asset_protocol_scope().allow_directory(&backgrounds, true) {
                warn!("Failed to allow portable background directory {backgrounds:?}: {error:#}");
            }
            let controller = Arc::new(Launcher { app: app.handle().clone(), model: Mutex::new(Model::new()), changed: Condvar::new(),
                backend: Mutex::new(None), session: Mutex::new(None), allow_exit: allow_for_setup.clone(),
                recreate: Arc::new(AtomicBool::new(false)), port, skip_update: preview_deploy, minimized });
            app.manage(controller.clone());
            app.manage(settings_store.clone());
            let auto_start = auto_start || settings_store.auto_start_service();
            // 启动时恢复“阻止计算机自动睡眠”电源锁；失败仅记录，不阻塞启动。
            if settings_store.get().prevent_sleep {
                if let Err(error) = crate::power::set_prevent_sleep(true) {
                    warn!("Failed to restore prevent-sleep lock: {error:#}");
                }
            }
            create_tray(app)?;
            controller.dispatch();
            if !settings_store.get().skip_launcher_check && !crate::update_watch::supervised() {
                crate::self_update::spawn_check(app.handle().clone(), allow_for_update.clone());
            }
            if !minimized { show_launcher_home(app.handle())?; }
            if preview_deploy {
                controller.change(|model| { model.view.update_checked = true; model.view.deployment_required = true; model.touch(); });
                if let Some(window) = app.get_webview_window("launcher") { window.set_title("ALAS++ Debug")?; }
                show_launcher_home(app.handle())?;
            } else { controller.check(auto_start)?; }
            let ctrl_controller = controller.clone();
            ctrlc::set_handler(move || { let _ = ctrl_controller.exit(); })?;
            Ok(())
        })
        .build(context)?
        .run(move |app, event| match event {
            tauri::RunEvent::ExitRequested { api, .. } => {
                if !allow_for_run.load(Ordering::SeqCst) {
                    api.prevent_exit();
                    let controller = app.state::<Arc<Launcher>>();
                    controller.request_close();
                }
            }
            tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::CloseRequested { api, .. }, .. } => {
                if allow_for_run.load(Ordering::SeqCst) { return; }
                if label == "launcher" { api.prevent_close(); app.state::<Arc<Launcher>>().request_close(); }
                else if label == "main" {
                    api.prevent_close();
                    #[cfg(windows)]
                    if let Some(window) = app.get_webview_window("main") {
                        if window.eval("if (window.__AZURPILOT_OPEN_CLOSE_PROMPT) window.__AZURPILOT_OPEN_CLOSE_PROMPT();").is_err() { minimize_main_window_to_tray(app); }
                    }
                    #[cfg(not(windows))]
                    minimize_main_window_to_tray(app);
                }
            }
            tauri::RunEvent::WindowEvent { label, event: tauri::WindowEvent::Destroyed, .. } => {
                if label == "connection" {
                    // 独立连接弹窗被关闭：若 WebUI 尚未恢复（重试成功关闭时
                    // main 已导航回 WebUI，快照为 Running），把 main 收进托盘，
                    // 避免遗留一个只有背景的错误页窗口。
                    let view = app.state::<Arc<Launcher>>().snapshot();
                    if !view.backend_running || view.phase != Phase::Running {
                        minimize_main_window_to_tray(app);
                    }
                }
            }
            tauri::RunEvent::WindowEvent {
                label,
                event: tauri::WindowEvent::Focused(false),
                ..
            } if label == crate::tray_menu::TRAY_MENU_LABEL => {
                // WebView2 的 LostFocus 可延迟到弹窗重新获得前台后交付。
                crate::tray_menu::hide_tray_menu_on_blur(app);
            }
            tauri::RunEvent::WindowEvent {
                label,
                event: tauri::WindowEvent::Resized(_) | tauri::WindowEvent::Focused(_),
                ..
            } => {
                if let Some(window) = app.get_webview_window(&label) {
                    sync_webview_visibility(&window);
                }
            }
            tauri::RunEvent::Exit => {
                if let Some(controller) = app.try_state::<Arc<Launcher>>() { let _ = controller.stop_backend(); }
            }
            _ => {}
        });
    Ok(())
}

#[cfg(any(windows, target_os = "macos"))]
fn create_tray(app: &mut tauri::App) -> Result<()> {
    app.manage(crate::tray_menu::TrayMenuState::default());
    #[cfg(target_os = "macos")]
    let menu = crate::tray_menu::native_menu(app.handle())?;
    let builder = TrayIconBuilder::with_id("main-tray")
        .icon(tray_icon_for_platform())
        .tooltip("ALAS++")
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| {
            crate::tray_menu::handle_tray_menu_action(app, event.id().as_ref());
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(event, tauri::tray::TrayIconEvent::Enter { .. }) {
                crate::tray_menu::refresh_tray_instances(tray.app_handle());
            }
            #[cfg(target_os = "macos")]
            if matches!(event, tauri::tray::TrayIconEvent::Click { .. }) {
                crate::tray_menu::refresh_tray_instances(tray.app_handle());
                crate::tray_menu::refresh_tray_menu(tray.app_handle());
            }
            #[cfg(windows)]
            match event {
                tauri::tray::TrayIconEvent::Click {
                    button: tauri::tray::MouseButton::Left,
                    button_state: tauri::tray::MouseButtonState::Up,
                    ..
                }
                | tauri::tray::TrayIconEvent::DoubleClick {
                    button: tauri::tray::MouseButton::Left,
                    ..
                } => {
                    crate::tray_menu::hide_tray_menu_window(tray.app_handle());
                    let controller = tray.app_handle().state::<Arc<Launcher>>();
                    if controller.snapshot().backend_running {
                        controller.open_webui();
                    } else {
                        let _ = show_launcher_home(tray.app_handle());
                    }
                }
                tauri::tray::TrayIconEvent::Click {
                    button: tauri::tray::MouseButton::Right,
                    button_state: tauri::tray::MouseButtonState::Up,
                    position,
                    ..
                } => {
                    if let Err(error) = crate::tray_menu::show_tray_menu_popup(tray.app_handle(), position) {
                        warn!("Failed to show tray menu popup: {error:#}");
                    }
                }
                _ => {}
            }
        });
    #[cfg(target_os = "macos")]
    let builder = builder.menu(&menu);
    builder.build(app)?;
    #[cfg(windows)]
    if let Err(error) = crate::tray_menu::ensure_tray_menu_window(app.handle()) {
        warn!("Failed to prebuild tray menu: {error:#}");
    }
    Ok(())
}
#[cfg(not(any(windows, target_os = "macos")))]
fn create_tray(_app: &mut tauri::App) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn split_error_code_extracts_marker_and_cleans_text() {
        let (text, code) = split_error_code("AZURPILOT_ERROR:11: git fetch origin master 重试穷尽");
        assert_eq!(code, Some(11));
        assert_eq!(text, "git fetch origin master 重试穷尽");
        let (text, code) =
            split_error_code("前置说明 AZURPILOT_ERROR:13: uv sync 失败（端口 22267）");
        assert_eq!(code, Some(13));
        assert!(text.starts_with("前置说明"));
        assert!(text.contains("uv sync 失败"));
        let (text, code) = split_error_code("AZURPILOT_ERROR:bad: 无数字");
        assert_eq!(code, None);
        assert!(text.contains("AZURPILOT_ERROR"));
        let (text, code) = split_error_code("普通错误，无标记");
        assert_eq!(code, None);
        assert_eq!(text, "普通错误，无标记");
    }

    #[test]
    fn network_error_hint_classifies_network_failures() {
        // 互联网类错误都应有友好提示。
        for text in [
            "launcher update download returned HTTP 503",
            "HTTP status server error (500 Internal Server Error)",
            "网络请求超时",
            "dns error: failed to lookup address",
            "primary unavailable",
            "launcher update sha256 mismatch: expected a, got b",
            "下载组件失败：连接被重置",
        ] {
            assert!(
                network_error_hint(text).is_some(),
                "expected a network hint for: {text}"
            );
        }
    }

    #[test]
    fn network_error_hint_skips_local_backend_and_plain_errors() {
        // 本地后端错误走独立连接窗口，不应套用互联网提示。
        assert!(network_error_hint("无法连接本地后端 http://127.0.0.1:22267").is_none());
        // 普通业务错误不应误判为网络问题。
        assert!(network_error_hint("文件路径无效").is_none());
        assert!(network_error_hint("任务已取消").is_none());
        assert!(network_error_hint("").is_none());
    }

    #[test]
    fn local_origin_check_supports_custom_schemes_and_rejects_other_origins() {
        for base in [
            "tauri://localhost/index.html",
            "http://tauri.localhost/index.html",
            "http://127.0.0.1:1420/index.html",
        ] {
            let url = tauri::Url::parse(base).unwrap();
            assert!(same_local_origin(&url, &tauri::Url::parse(base).unwrap()));
            // 同 origin 下路径差异不影响判定：is_local_page 不再限定路径，
            // 以兼容 WKWebView 对本地资源 URL 的规范化变体。
            let variant = url.join("some/route").unwrap();
            assert!(same_local_origin(&variant, &url));
            assert!(!same_local_origin(
                &tauri::Url::parse("https://example.com/index.html").unwrap(),
                &url
            ));
        }
    }
    fn ready() -> Model {
        let mut m = Model::new();
        m.view.update_checked = true;
        m.view.deployment_required = false;
        m
    }
    #[test]
    fn offline_retry_is_single_use_and_bound_to_failed_task() {
        let mut m = ready();
        assert!(m.begin_start(Some(0)).is_err());
        let (id, _) = m.begin_start(None).unwrap();
        m.finish(id, Err(crate::repository::RepositoryUnavailable.into()));
        m.view.can_start_offline = true;
        assert!(m.begin_start(Some(id - 1)).is_err());
        let (next, _) = m.begin_start(Some(id)).unwrap();
        assert!(!m.snapshot().can_start_offline);
        assert!(m.begin_start(Some(id)).is_err());
        m.finish(next, Err(anyhow!("local runtime missing")));
        assert!(m.begin_start(Some(next)).is_err());
        assert!(m.begin_start(None).is_ok());
    }
    #[test]
    fn tasks_are_mutually_exclusive_and_running_repair_is_forbidden() {
        let mut m = ready();
        let (task, _) = m.begin(Operation::Start).unwrap();
        assert!(m.begin(Operation::Repair).is_err());
        m.view.backend_running = true;
        m.finish(task, Ok(()));
        assert!(m.begin(Operation::Repair).is_err());
        assert!(m.begin(Operation::Start).is_err());
        let (stop, _) = m.begin(Operation::Stop).unwrap();
        m.view.backend_running = false;
        m.finish(stop, Ok(()));
        assert!(m.begin(Operation::Repair).is_ok());
    }
    #[test]
    fn deployment_finishes_idle_and_requires_a_separate_start() {
        let mut model = ready();
        model.view.deployment_required = true;
        assert!(model.snapshot().can_deploy);
        assert!(!model.snapshot().can_start);
        assert!(model.begin(Operation::Start).is_err());
        let (task, _) = model.begin(Operation::Deploy).unwrap();
        assert_eq!(model.view.phase, Phase::Deploying);
        assert!(model.snapshot().can_cancel);
        assert!(model.begin(Operation::Start).is_err());
        model.view.deployment_required = false;
        model.finish(task, Ok(()));
        assert_eq!(model.view.phase, Phase::Idle);
        assert!(!model.view.backend_running);
        assert!(model.snapshot().can_start);
        assert!(!model.snapshot().can_deploy);
        assert_eq!(model.view.operation, Some(Operation::Deploy));
        model.begin(Operation::Start).unwrap();
        assert_eq!(model.view.phase, Phase::Starting);
    }
    #[test]
    fn local_start_does_not_require_upstream_update_checks() {
        let mut model = ready();
        model.view.update_checked = false;
        assert!(model.snapshot().can_start);
        assert!(model.snapshot().can_repair);
        assert!(!model.snapshot().can_check);
        assert!(!model.snapshot().can_update);
        model.begin(Operation::Start).unwrap();
    }
    #[test]
    fn cancellation_and_new_tasks_reject_late_progress() {
        let mut m = ready();
        let (old, cancel) = m.begin(Operation::Start).unwrap();
        m.publish(old, SplashUpdate::loading("first", "", 85));
        cancel.store(true, Ordering::SeqCst);
        m.publish(old, SplashUpdate::loading("late", "", 100));
        assert_eq!(m.view.progress.as_ref().unwrap().title, "first");
        m.finish(old, Err(anyhow!("cancelled")));
        let (new, _) = m.begin(Operation::Repair).unwrap();
        m.publish(old, SplashUpdate::loading("old", "", 100));
        m.publish(new, SplashUpdate::loading("repair", "", 5));
        assert_eq!(m.view.progress.as_ref().unwrap().progress, 5.0);
    }
    #[test]
    fn stale_completion_cannot_finish_the_next_task() {
        let mut m = ready();
        let (old, _) = m.begin(Operation::Start).unwrap();
        m.finish(old, Err(anyhow!("failed")));
        let (new, _) = m.begin(Operation::Start).unwrap();
        m.finish(old, Ok(()));
        assert!(m.active);
        assert_eq!(m.view.task_id, new);
    }

    #[test]
    fn stopped_service_can_start_a_fresh_session() {
        let mut m = ready();
        let (first, _) = m.begin(Operation::Start).unwrap();
        m.view.backend_running = true;
        m.finish(first, Ok(()));
        let (stop, _) = m.begin(Operation::Stop).unwrap();
        m.view.backend_running = false;
        m.finish(stop, Ok(()));
        let (next, _) = m.begin(Operation::Start).unwrap();
        assert!(next > first);
        assert!(m.view.progress.is_none());
        assert!(!m.accepts(first));
    }

    #[test]
    fn update_replacement_failure_releases_the_exit_barrier() {
        let mut m = ready();
        m.active = true;
        m.committing = true;
        m.view.task_id = 1;
        m.finish(1, Err(anyhow!("replacement denied")));
        assert!(!m.committing);
        assert!(!m.active);
        assert_eq!(m.view.phase, Phase::Error);
    }
}
