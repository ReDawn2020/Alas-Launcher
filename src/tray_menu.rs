//! Windows 使用明石源的 Fluent 自绘托盘菜单，macOS 保留原生菜单。
//!
//! 自绘窗口先隐藏加载，React 就绪后才显示；实例状态在后台刷新并缓存，
//! 弹出和调整尺寸不访问后端。失焦、Esc 和菜单动作都会收起窗口。
use crate::control_api;
use crate::windows::{
    hide_launcher_home, hide_window, show_launcher_home, toggle_main_window_visibility,
};
#[cfg(windows)]
use crate::windows::reveal_window;
use rust_i18n::t;
use std::sync::Arc;
#[cfg(any(windows, target_os = "macos"))]
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use tauri::{Emitter, Manager, State, WebviewWindow};
use tracing::{debug, warn};
#[cfg(windows)]
use {
    anyhow::Context as _,
    std::time::{Duration, Instant},
    tauri::{WebviewUrl, WebviewWindowBuilder},
};

/// 自绘托盘窗口 label，与 capability 和前端路由一致。
pub(crate) const TRAY_MENU_LABEL: &str = "tray_menu";

#[cfg(windows)]
const TRAY_MENU_LOGICAL_SIZE: (f64, f64) = (252.0, 141.0);
#[cfg(windows)]
const RECLICK_CLOSE: Duration = Duration::from_millis(450);
#[cfg(windows)]
const PENDING_OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// 与 trayMenu.module.css 的行高、分隔线和阴影边距一致。
#[cfg(any(windows, test))]
fn menu_height(instance_count: usize) -> f64 {
    if instance_count == 0 {
        141.0
    } else {
        16.0 + 8.0 + 36.0 * (5 + instance_count) as f64 + 9.0 * 3.0
    }
}

/// 原生菜单与兼容的自绘托盘页面共用动作逻辑。
pub(crate) fn handle_tray_menu_action(app: &tauri::AppHandle, id: &str) {
    let controller = app.state::<Arc<crate::launcher::Launcher>>();
    match id {
        "home" => {
            let _ = show_launcher_home(app);
        }
        "toggle" => {
            if controller.snapshot().backend_running {
                toggle_main_window_visibility(app, controller.port(), controller.recreate());
            } else if let Some(window) = app.get_webview_window("launcher") {
                if window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false) {
                    hide_launcher_home(app);
                    #[cfg(target_os = "macos")]
                    crate::windows::set_macos_activation_policy(app, false);
                } else {
                    let _ = show_launcher_home(app);
                }
            } else {
                let _ = show_launcher_home(app);
            }
        }
        "quit" => {
            if controller.snapshot().can_cancel {
                let _ = show_launcher_home(app);
                let _ = app.emit_to("launcher", "launcher://close-requested", ());
            } else {
                let _ = controller.exit();
            }
        }
        id if id.starts_with("scheduler:") => {
            let view = controller.snapshot();
            if !view.backend_running {
                return;
            }
            let controller = controller.inner().clone();
            let app = app.clone();
            let id = id.to_owned();
            // 控制通道可能等待超时或逐个启停实例，不能阻塞系统菜单所在的 UI 线程。
            std::thread::spawn(move || {
                // 互斥覆盖整个列表查询和批量执行；后续“全部停止”必须看到
                // 前一个“全部启动”结束后的状态，不能与其交错使用旧快照。
                #[cfg(any(windows, target_os = "macos"))]
                let tray_state = app.state::<TrayMenuState>();
                #[cfg(any(windows, target_os = "macos"))]
                let _action = tray_state.scheduler_actions.lock().unwrap_or_else(|p| p.into_inner());
                let current = controller.snapshot();
                if !current.backend_running || current.task_id != view.task_id {
                    return;
                }
                let port = controller.port();
                let outcome: anyhow::Result<Vec<(String, String)>> = match id.as_str() {
                    "scheduler:start-all" => control_api::set_all(port, true).map(|r| r.failed),
                    "scheduler:stop-all" => control_api::set_all(port, false).map(|r| r.failed),
                    _ => {
                        let (instance, start) = match id.strip_prefix("scheduler:start:") {
                            Some(name) => (name, true),
                            None => match id.strip_prefix("scheduler:stop:") {
                                Some(name) => (name, false),
                                None => return,
                            },
                        };
                        control_api::set_scheduler(port, instance, start).map(|_| Vec::new())
                    }
                };
                match outcome {
                    Ok(failed) if failed.is_empty() => {
                        debug!("Tray scheduler action succeeded: {id}");
                    }
                    Ok(failed) => {
                        let detail = failed
                            .iter()
                            .map(|(name, error)| format!("{name}: {error}"))
                            .collect::<Vec<_>>()
                            .join("; ");
                        notify_failure(&app, &detail);
                    }
                    Err(error) => notify_failure(&app, &format!("{error:#}")),
                }
                #[cfg(any(windows, target_os = "macos"))]
                refresh_tray_instances(&app);
            });
        }
        _ => {}
    }
}

/// 调度器操作失败时用原生通知反馈；菜单点完即收起，无处显示行内错误。
fn notify_failure(app: &tauri::AppHandle, error: &str) {
    if app
        .try_state::<Arc<crate::settings::Store>>()
        .is_some_and(|store| !store.get().system_notifications)
    {
        return;
    }
    use tauri_plugin_notification::NotificationExt;
    let message = t!("tray.scheduler_failed", error = error).to_string();
    if let Err(failure) = app
        .notification()
        .builder()
        .title("ALAS++")
        .body(&message)
        .show()
    {
        warn!("Failed to show scheduler notification: {failure}");
    }
}

/// 失焦、Esc、菜单动作都取消尚未完成的弹出请求。
pub(crate) fn hide_tray_menu_window(app: &tauri::AppHandle) {
    debug!("Hiding tray popup");
    #[cfg(windows)]
    {
        let state = app.state::<TrayMenuState>();
        let mut popup = state.popup.lock().unwrap_or_else(|p| p.into_inner());
        if popup.anchor.is_some() || popup.pending.is_some() {
            popup.last_hidden = Some(Instant::now());
        }
        popup.anchor = None;
        popup.pending = None;
    }
    if let Some(window) = app.get_webview_window(TRAY_MENU_LABEL) {
        let _ = hide_window(&window);
    }
}

/// WebView2 把键盘焦点交给内部子窗口时也会发出 Focused(false)。
/// 只有前台窗口实际离开弹窗才收起，避免迟到的失焦事件关闭刚打开的菜单。
pub(crate) fn hide_tray_menu_on_blur(app: &tauri::AppHandle) {
    #[cfg(windows)]
    if let Some(window) = app.get_webview_window(TRAY_MENU_LABEL) {
        if let Ok(hwnd) = window.hwnd() {
            use winapi::um::winuser::{GetAncestor, GetForegroundWindow, GA_ROOT};
            let foreground = unsafe { GetForegroundWindow() };
            let root = unsafe { GetAncestor(foreground, GA_ROOT) };
            if !foreground.is_null() && root == hwnd.0 as winapi::shared::windef::HWND {
                debug!("Ignoring tray blur while popup remains foreground");
                return;
            }
        }
    }
    hide_tray_menu_window(app);
}

#[tauri::command]
pub(crate) fn tray_menu_action(window: WebviewWindow, id: String) -> Result<(), String> {
    authorize_tray_menu(&window)?;
    // 先收起菜单，避免后续窗口恢复被失焦回调干扰。
    hide_tray_menu_window(window.app_handle());
    handle_tray_menu_action(window.app_handle(), &id);
    Ok(())
}

/// 自绘菜单只读缓存；后端查询由后台刷新负责，避免 UI 线程等待超时。
#[tauri::command]
pub(crate) fn tray_instances(
    window: WebviewWindow,
    controller: State<'_, Arc<crate::launcher::Launcher>>,
) -> Result<Vec<control_api::InstanceInfo>, String> {
    authorize_tray_menu(&window)?;
    #[cfg(any(windows, target_os = "macos"))]
    {
        let view = controller.snapshot();
        let state = window.state::<TrayMenuState>();
        let cache = state.instances.lock().unwrap_or_else(|p| p.into_inner());
        Ok(cache.for_session(view.task_id, view.backend_running).to_vec())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = controller;
        Ok(Vec::new())
    }
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrayView {
    locale: String,
    reduced_motion: bool,
    instances: Vec<control_api::InstanceInfo>,
}

fn tray_view(app: &tauri::AppHandle) -> TrayView {
    let settings = app.state::<Arc<crate::settings::Store>>().get();
    #[cfg(any(windows, target_os = "macos"))]
    let instances = {
        let view = app.state::<Arc<crate::launcher::Launcher>>().snapshot();
        let state = app.state::<TrayMenuState>();
        let cache = state.instances.lock().unwrap_or_else(|p| p.into_inner());
        cache.for_session(view.task_id, view.backend_running).to_vec()
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let instances = Vec::new();
    TrayView {
        locale: rust_i18n::locale().to_string(),
        reduced_motion: settings.reduced_motion,
        instances,
    }
}

/// React 提交菜单并订阅更新后才确认就绪，冷启动时不会露出透明空窗。
#[tauri::command]
pub(crate) fn tray_menu_ready(window: WebviewWindow) -> Result<TrayView, String> {
    authorize_tray_menu(&window)?;
    #[cfg(windows)]
    {
        let app = window.app_handle();
        let has_pending = {
            let state = app.state::<TrayMenuState>();
            let mut popup = state.popup.lock().unwrap_or_else(|p| p.into_inner());
            popup.ready = true;
            popup.pending.is_some()
        };
        if has_pending {
            let app = app.clone();
            let handle = app.clone();
            handle.run_on_main_thread(move || {
                let pending = app.state::<TrayMenuState>().popup
                    .lock().unwrap_or_else(|p| p.into_inner()).pending.take();
                if let Some((anchor, requested, foreground)) = pending {
                    // 菜单尚未显示时不会收到失焦事件；用户已切走则放弃迟到请求。
                    let current = unsafe { winapi::um::winuser::GetForegroundWindow() } as isize;
                    if requested.elapsed() < PENDING_OPEN_TIMEOUT && current == foreground {
                        if let Err(error) = open_tray_menu_popup(&app, anchor) {
                            warn!("Failed to show ready tray menu: {error:#}");
                        }
                    }
                }
            }).map_err(|e| e.to_string())?;
        }
    }
    Ok(tray_view(window.app_handle()))
}

#[tauri::command]
pub(crate) fn tray_menu_hide(window: WebviewWindow) -> Result<(), String> {
    authorize_tray_menu(&window)?;
    hide_tray_menu_window(window.app_handle());
    Ok(())
}

/// ACL 已限定 tray_menu 窗口，这里再查一次标签。
fn authorize_tray_menu(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != TRAY_MENU_LABEL {
        warn!(
            "Rejected IPC from window '{}': tray_menu only",
            window.label()
        );
        return Err(t!("launcher.forbidden").to_string());
    }
    Ok(())
}

#[cfg(any(windows, target_os = "macos", test))]
#[derive(Default)]
struct CachedInstances {
    task_id: u64,
    items: Vec<control_api::InstanceInfo>,
}

#[cfg(any(windows, target_os = "macos", test))]
impl CachedInstances {
    fn for_session(&self, task_id: u64, backend_running: bool) -> &[control_api::InstanceInfo] {
        if backend_running && self.task_id == task_id {
            &self.items
        } else {
            &[]
        }
    }
}

#[cfg(windows)]
#[derive(Default)]
struct PopupState {
    ready: bool,
    pending: Option<(tauri::PhysicalPosition<f64>, Instant, isize)>,
    anchor: Option<tauri::PhysicalPosition<f64>>,
    last_hidden: Option<Instant>,
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Default)]
pub(crate) struct TrayMenuState {
    instances: Mutex<CachedInstances>,
    scheduler_actions: Mutex<()>,
    refreshing: AtomicBool,
    refresh_pending: AtomicBool,
    #[cfg(windows)]
    popup: Mutex<PopupState>,
}

/// None 为分隔线。基础项始终存在，实例列表仅在两者之间追加调度器操作。
#[cfg(any(target_os = "macos", test))]
fn menu_entries(instances: &[control_api::InstanceInfo]) -> Vec<Option<(String, String)>> {
    let mut entries = vec![
        Some(("home".into(), t!("launcher.home").to_string())),
        Some(("toggle".into(), t!("tray.toggle_visibility").to_string())),
    ];
    if !instances.is_empty() {
        entries.push(None);
        for item in instances {
            let (action, status) = if item.status == "running" {
                use control_api::StaggerState;
                let text = match item.stagger {
                    Some(StaggerState::Independent) => t!("launcher.stagger_independent"),
                    Some(StaggerState::Idle) => t!("launcher.stagger_idle"),
                    Some(StaggerState::Waiting) => t!("launcher.stagger_waiting"),
                    Some(StaggerState::Running) => t!("launcher.stagger_running"),
                    Some(StaggerState::Exempt) => t!("launcher.stagger_exempt"),
                    None => t!("launcher.scheduler_running"),
                };
                ("stop", text)
            } else {
                ("start", t!("launcher.scheduler_stopped"))
            };
            entries.push(Some((
                format!("scheduler:{action}:{}", item.name),
                format!("{} · {status}", item.name),
            )));
        }
        entries.extend([
            None,
            Some((
                "scheduler:start-all".into(),
                t!("launcher.scheduler_start_all").to_string(),
            )),
            Some((
                "scheduler:stop-all".into(),
                t!("launcher.scheduler_stop_all").to_string(),
            )),
        ]);
    }
    entries.extend([None, Some(("quit".into(), t!("tray.quit").to_string()))]);
    entries
}

/// macOS 使用原生菜单；构建只读缓存，不访问后端。
#[cfg(target_os = "macos")]
pub(crate) fn native_menu(
    app: &tauri::AppHandle,
) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{MenuBuilder, MenuItemBuilder};

    let view = app.state::<Arc<crate::launcher::Launcher>>().snapshot();
    let state = app.state::<TrayMenuState>();
    let entries = {
        let cache = state.instances.lock().unwrap_or_else(|p| p.into_inner());
        menu_entries(cache.for_session(view.task_id, view.backend_running))
    };
    let mut builder = MenuBuilder::new(app);
    for entry in entries {
        builder = match entry {
            Some((id, label)) => builder.item(&MenuItemBuilder::new(label).id(id).build(app)?),
            None => builder.separator(),
        };
    }
    builder.build()
}

/// macOS 展示前从缓存更新原生菜单。
#[cfg(target_os = "macos")]
pub(crate) fn refresh_tray_menu(app: &tauri::AppHandle) {
    match native_menu(app) {
        Ok(menu) => {
            if let Some(tray) = app.tray_by_id("main-tray") {
                if let Err(error) = tray.set_menu(Some(menu)) {
                    warn!("Failed to refresh native tray menu: {error}");
                }
            }
        }
        Err(error) => warn!("Failed to build native tray menu: {error}"),
    }
}

/// 在主线程提交 macOS 的新缓存，不依赖下一次点击才更新。
#[cfg(target_os = "macos")]
fn refresh_cached_native_menu(app: &tauri::AppHandle) {
    let app = app.clone();
    let handle = app.clone();
    let _ = handle.run_on_main_thread(move || refresh_tray_menu(&app));
}

/// 预建隐藏的 Fluent 菜单窗口。无权限访问外部页面或管理设置。
#[cfg(windows)]
pub(crate) fn ensure_tray_menu_window(app: &tauri::AppHandle) -> tauri::Result<WebviewWindow> {
    if let Some(window) = app.get_webview_window(TRAY_MENU_LABEL) {
        return Ok(window);
    }
    app.state::<TrayMenuState>().popup.lock().unwrap_or_else(|p| p.into_inner()).ready = false;
    WebviewWindowBuilder::new(
        app,
        TRAY_MENU_LABEL,
        WebviewUrl::App("index.html?view=tray".into()),
    )
    .title("ALAS++ Tray")
    .user_agent(crate::WEBVIEW_USER_AGENT)
    .inner_size(TRAY_MENU_LOGICAL_SIZE.0, TRAY_MENU_LOGICAL_SIZE.1)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .decorations(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .visible(false)
    .focused(false)
    .additional_browser_args(
        "--enable-features=msWebView2EnableDraggableRegions --disable-features=ElasticOverscroll,msWebOOUI,msPdfOOUI,msSmartScreenProtection --no-proxy-server --autoplay-policy=no-user-gesture-required",
    )
    .transparent(true)
    .shadow(false)
    .build()
}

/// 使用同一缓存快照渲染与定尺寸；窗口受工作区限制，长实例列表由前端滚动。
#[cfg(windows)]
fn update_tray_popup(
    app: &tauri::AppHandle,
    window: &WebviewWindow,
    anchor: tauri::PhysicalPosition<f64>,
    opening: bool,
) -> anyhow::Result<()> {
    let view = tray_view(app);
    let monitor = app.monitor_from_point(anchor.x, anchor.y)?
        .or_else(|| app.primary_monitor().ok().flatten());
    let scale = monitor.as_ref().map(|m| m.scale_factor()).unwrap_or(1.0);
    let gap = (8.0 * scale).round() as i32;
    let mut width = (TRAY_MENU_LOGICAL_SIZE.0 * scale).round() as u32;
    let mut height = (menu_height(view.instances.len()) * scale).round() as u32;
    let mut x = anchor.x.round() as i32 - gap;
    let mut y = anchor.y.round() as i32 - height as i32 - gap;
    if let Some(monitor) = monitor {
        let area = monitor.work_area();
        let left = area.position.x;
        let top = area.position.y;
        let right = left + area.size.width as i32;
        let bottom = top + area.size.height as i32;
        width = width.min((area.size.width as i32 - 2 * gap).max(1) as u32);
        height = height.min((area.size.height as i32 - 2 * gap).max(1) as u32);
        x = x.clamp(left + gap, (right - width as i32 - gap).max(left + gap));
        y = anchor.y.round() as i32 - height as i32 - gap;
        if y < top + gap {
            y = anchor.y.round() as i32 + gap;
        }
        y = y.clamp(top + gap, (bottom - height as i32 - gap).max(top + gap));
    }
    window.set_size(tauri::PhysicalSize::new(width, height)).context("resize tray menu")?;
    window.set_position(tauri::PhysicalPosition::new(x, y)).context("position tray menu")?;
    let payload = serde_json::json!({
        "locale": view.locale,
        "reducedMotion": view.reduced_motion,
        "instances": view.instances,
        "opening": opening,
    });
    window.emit("tray-menu://show", payload).context("render tray menu")?;
    Ok(())
}

#[cfg(windows)]
fn open_tray_menu_popup(app: &tauri::AppHandle, anchor: tauri::PhysicalPosition<f64>) -> anyhow::Result<()> {
    let window = ensure_tray_menu_window(app)?;
    update_tray_popup(app, &window, anchor, true)?;
    reveal_window(&window).context("show tray menu")?;
    app.state::<TrayMenuState>().popup.lock().unwrap_or_else(|p| p.into_inner()).anchor = Some(anchor);
    Ok(())
}

/// 右键再次点击收起；冷启动的请求等 React 就绪后再显示，收起会取消请求。
#[cfg(windows)]
pub(crate) fn show_tray_menu_popup(app: &tauri::AppHandle, anchor: tauri::PhysicalPosition<f64>) -> anyhow::Result<()> {
    let window = ensure_tray_menu_window(app)?;
    let visible = window.is_visible().unwrap_or(false);
    let state = app.state::<TrayMenuState>();
    let mut popup = state.popup.lock().unwrap_or_else(|p| p.into_inner());
    debug!(visible, ready = popup.ready, pending = popup.pending.is_some(), recently_hidden = popup.last_hidden.map(|last| last.elapsed().as_millis()), "Tray popup requested");
    if visible || popup.pending.is_some() || popup.last_hidden.is_some_and(|last| last.elapsed() < RECLICK_CLOSE) {
        popup.last_hidden = None;
        drop(popup);
        hide_tray_menu_window(app);
        return Ok(());
    }
    if !popup.ready {
        let foreground = unsafe { winapi::um::winuser::GetForegroundWindow() } as isize;
        popup.pending = Some((anchor, Instant::now(), foreground));
        return Ok(());
    }
    drop(popup);
    open_tray_menu_popup(app, anchor)?;
    refresh_tray_instances(app);
    Ok(())
}

/// 查询结束只更新已打开的菜单，不会因迟到响应唤醒已收起的窗口。
#[cfg(windows)]
fn refresh_open_tray_popup(app: &tauri::AppHandle) {
    let app = app.clone();
    let handle = app.clone();
    let _ = handle.run_on_main_thread(move || {
        let anchor = app.state::<TrayMenuState>().popup.lock().unwrap_or_else(|p| p.into_inner()).anchor;
        if let (Some(anchor), Some(window)) = (anchor, app.get_webview_window(TRAY_MENU_LABEL)) {
            if window.is_visible().unwrap_or(false) {
                if let Err(error) = update_tray_popup(&app, &window, anchor, false) {
                    warn!("Failed to refresh open tray menu: {error:#}");
                }
            }
        }
    });
}

/// 每次最多一条查询在后台执行；旧后端会话的响应不能覆盖新会话的实例列表。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn refresh_tray_instances(app: &tauri::AppHandle) {
    let controller = app.state::<Arc<crate::launcher::Launcher>>();
    let view = controller.snapshot();
    let state = app.state::<TrayMenuState>();
    if !view.backend_running {
        state
            .instances
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .items
            .clear();
        #[cfg(windows)]
        refresh_open_tray_popup(app);
        #[cfg(target_os = "macos")]
        refresh_cached_native_menu(app);
        return;
    }
    state.refresh_pending.store(true, Ordering::SeqCst);
    if state.refreshing.swap(true, Ordering::SeqCst) {
        return;
    }
    state.refresh_pending.store(false, Ordering::SeqCst);
    let app = app.clone();
    let port = controller.port();
    std::thread::spawn(move || {
        let result = control_api::instances(port);
        let current = app.state::<Arc<crate::launcher::Launcher>>().snapshot();
        let state = app.state::<TrayMenuState>();
        if current.backend_running && current.task_id == view.task_id {
            match result {
                Ok(items) => {
                    *state.instances.lock().unwrap_or_else(|p| p.into_inner()) = CachedInstances {
                        task_id: view.task_id,
                        items,
                    };
                }
                Err(error) => warn!("Failed to refresh tray instances: {error:#}"),
            }
        }
        state.refreshing.store(false, Ordering::SeqCst);
        #[cfg(windows)]
        refresh_open_tray_popup(&app);
        #[cfg(target_os = "macos")]
        refresh_cached_native_menu(&app);
        let pending = state.refresh_pending.swap(false, Ordering::SeqCst);
        if current.backend_running && (current.task_id != view.task_id || pending) {
            refresh_tray_instances(&app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(name: &str, status: &str) -> control_api::InstanceInfo {
        control_api::InstanceInfo {
            name: name.into(),
            status: status.into(),
            current_task: None,
            stagger: None,
        }
    }

    fn ids(entries: &[Option<(String, String)>]) -> Vec<&str> {
        entries
            .iter()
            .filter_map(|entry| entry.as_ref().map(|(id, _)| id.as_str()))
            .collect()
    }

    #[test]
    fn tray_base_actions_remain_available_without_instances() {
        let entries = menu_entries(&[]);
        assert_eq!(ids(&entries), ["home", "toggle", "quit"]);
        assert_eq!(entries.iter().filter(|entry| entry.is_none()).count(), 1);
    }

    #[test]
    fn tray_preserves_instance_and_batch_actions_between_base_items() {
        let entries = menu_entries(&[
            instance("alas:主号", "running"),
            instance("alas2", "stopped"),
            instance("alas3", "unknown"),
        ]);
        assert_eq!(
            ids(&entries),
            [
                "home",
                "toggle",
                "scheduler:stop:alas:主号",
                "scheduler:start:alas2",
                "scheduler:start:alas3",
                "scheduler:start-all",
                "scheduler:stop-all",
                "quit",
            ]
        );
        assert_eq!(entries.iter().filter(|entry| entry.is_none()).count(), 3);
    }

    #[test]
    fn popup_height_matches_rows_and_separators() {
        assert_eq!(menu_height(0), 141.0);
        assert_eq!(menu_height(1), 267.0);
        assert_eq!(menu_height(3), 339.0);
    }

    #[test]
    fn tray_cache_cannot_leak_instances_from_another_backend_session() {
        let cache = CachedInstances {
            task_id: 7,
            items: vec![instance("alas", "running")],
        };
        assert_eq!(cache.for_session(7, true).len(), 1);
        assert!(cache.for_session(7, false).is_empty());
        assert!(cache.for_session(8, true).is_empty());
    }
}
