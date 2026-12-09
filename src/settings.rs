//! 本地 Alas 启动器设置。只保存桌面行为、静态背景和环境下载偏好。
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::{path::{Path, PathBuf}, sync::{Arc, Mutex}};
use tauri_plugin_dialog::DialogExt;
use tracing::{info, warn};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub launch_on_startup: bool,
    pub auto_start_service: bool,
    pub keep_webview_on_tray: bool,
    pub reduced_motion: bool,
    pub prevent_sleep: bool,
    pub language: Option<String>,
    pub accent_color: Option<String>,
    pub custom_background_image: Option<String>,
    #[serde(flatten)]
    pub sources: crate::sources::Preferences,
}

pub struct Store { connection: Mutex<rusqlite::Connection> }
impl Store {
    pub fn new() -> Self {
        Self::open().unwrap_or_else(|error| {
            warn!("Settings database unavailable; using memory: {error:#}");
            Self::memory()
        })
    }
    fn open() -> Result<Self> {
        let path = database_path()?;
        std::fs::create_dir_all(path.parent().ok_or_else(|| anyhow!("Missing settings directory"))?)?;
        let connection = rusqlite::Connection::open(path)?;
        Self::ensure_table(&connection)?;
        Ok(Self { connection: Mutex::new(connection) })
    }
    fn memory() -> Self {
        let connection = rusqlite::Connection::open_in_memory().expect("in-memory settings");
        Self::ensure_table(&connection).expect("settings schema");
        Self { connection: Mutex::new(connection) }
    }
    fn ensure_table(connection: &rusqlite::Connection) -> Result<()> {
        connection.execute("CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value INTEGER NOT NULL)", [])?;
        Ok(())
    }
    pub fn get(&self) -> Settings {
        let connection = self.connection.lock().unwrap();
        let raw = |key: &str| -> Option<rusqlite::types::Value> {
            connection.query_row("SELECT value FROM settings WHERE key = ?1", [key], |row| row.get(0)).ok()
        };
        let boolean = |key| match raw(key) {
            Some(rusqlite::types::Value::Integer(value)) => value != 0,
            Some(rusqlite::types::Value::Text(value)) => value == "1",
            _ => false,
        };
        let text = |key| match raw(key) {
            Some(rusqlite::types::Value::Text(value)) if !value.is_empty() => Some(value),
            _ => None,
        };
        Settings {
            launch_on_startup: boolean("launchOnStartup"),
            auto_start_service: boolean("autoStartService"),
            keep_webview_on_tray: boolean("keepWebviewOnTray"),
            reduced_motion: boolean("reducedMotion"),
            prevent_sleep: boolean("preventSleep"),
            language: text("language"),
            accent_color: text("accentColor"),
            custom_background_image: text("customBackgroundImage"),
            sources: crate::sources::Preferences {
                download_source: read_source(raw("downloadSource")),
                python_source: read_source(raw("pythonSource")),
                nodejs_source: read_source(raw("nodejsSource")),
                pypi_source: read_source(raw("pypiSource")),
                use_proxy: boolean("useProxy"),
                proxy: text("proxy"),
            },
        }
    }
    pub fn set(&self, settings: &Settings) -> Result<()> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction()?;
        let upsert = |key: &str, value: &str| -> Result<()> {
            transaction.execute("INSERT INTO settings (key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", rusqlite::params![key, value])?;
            Ok(())
        };
        for (key, value) in [
            ("launchOnStartup", settings.launch_on_startup),
            ("autoStartService", settings.auto_start_service),
            ("keepWebviewOnTray", settings.keep_webview_on_tray),
            ("reducedMotion", settings.reduced_motion),
            ("preventSleep", settings.prevent_sleep),
        ] { upsert(key, if value { "1" } else { "0" })?; }
        for (key, value) in [
            ("language", settings.language.as_deref()),
            ("accentColor", settings.accent_color.as_deref()),
            ("customBackgroundImage", settings.custom_background_image.as_deref()),
        ] {
            if let Some(value) = value { upsert(key, value)?; }
            else { transaction.execute("DELETE FROM settings WHERE key=?1", [key])?; }
        }
        for (key, value) in [
            ("downloadSource", serde_json::to_value(settings.sources.download_source)?),
            ("pythonSource", serde_json::to_value(settings.sources.python_source)?),
            ("nodejsSource", serde_json::to_value(settings.sources.nodejs_source)?),
            ("pypiSource", serde_json::to_value(settings.sources.pypi_source)?),
        ] { upsert(key, value.as_str().ok_or_else(|| anyhow!("Invalid source preference"))?)?; }
        // 代理开关单独存储；地址独立保存（关闭开关不丢地址），保存前校验格式。
        upsert("useProxy", if settings.sources.use_proxy { "1" } else { "0" })?;
        match settings.sources.proxy.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            Some(proxy) => { settings.sources.validate_proxy().map_err(|e| anyhow!(e))?; upsert("proxy", proxy.trim_end_matches('/'))?; }
            None => { transaction.execute("DELETE FROM settings WHERE key='proxy'", [])?; }
        }
        // 旧安装器保存的更新令牌和视频配置不再使用，也不留在设置库里。
        transaction.execute("DELETE FROM settings WHERE key IN ('skipUpdate','updateChannel','updateSource','useMirrorChyan','mirrorChyanCdk','audioEnabled','disableBackgroundVideo','customBackgroundVideo')", [])?;
        transaction.commit()?;
        Ok(())
    }
    pub fn keep_webview_on_tray(&self) -> bool { self.get().keep_webview_on_tray }
    pub fn auto_start_service(&self) -> bool { self.get().auto_start_service }
    #[cfg(test)]
    pub(crate) fn in_memory() -> Self { Self::memory() }
}
fn database_path() -> Result<PathBuf> {
    Ok(crate::repository::data_dir().join("launcher.db"))
}
#[tauri::command]
pub(crate) fn settings_get(window: tauri::WebviewWindow, store: tauri::State<'_, Arc<Store>>) -> Result<Settings, String> {
    crate::launcher::authorize(&window, false)?;
    Ok(store.get())
}
#[tauri::command]
pub(crate) fn settings_set(window: tauri::WebviewWindow, store: tauri::State<'_, Arc<Store>>, settings: Settings) -> Result<Settings, String> {
    crate::launcher::authorize(&window, true)?;
    if let Some(color) = &settings.accent_color {
        if color.len() != 7 || !color.starts_with('#') || !color[1..].bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("Expected a #RRGGBB accent color".to_string());
        }
    }
    let previous = store.get();
    store.set(&settings).map_err(|error| error.to_string())?;
    if previous.launch_on_startup != settings.launch_on_startup {
        if let Err(error) = crate::autostart::set_enabled(settings.launch_on_startup) {
            let _ = store.set(&previous);
            return Err(error.to_string());
        }
    }
    if previous.prevent_sleep != settings.prevent_sleep {
        if let Err(error) = crate::power::set_prevent_sleep(settings.prevent_sleep) {
            if previous.launch_on_startup != settings.launch_on_startup { let _ = crate::autostart::set_enabled(previous.launch_on_startup); }
            let _ = store.set(&previous);
            return Err(error.to_string());
        }
    }
    crate::i18n::apply_override(settings.language.as_deref());
    Ok(store.get())
}

/// 只允许静态图片；文件完整复制到私有目录后才返回新路径。
#[tauri::command]
pub(crate) async fn pick_background_file(app: tauri::AppHandle, window: tauri::WebviewWindow, kind: String) -> Result<Option<String>, String> {
    crate::launcher::authorize(&window, true)?;
    if kind != "image" { return Err("Only static image backgrounds are supported".to_string()); }
    let (sender, receiver) = std::sync::mpsc::channel();
    app.dialog().file().set_parent(&window).add_filter("Images", &["png", "jpg", "jpeg", "webp", "bmp", "avif"]).pick_file(move |path| {
        let _ = sender.send(path.and_then(|path| path.into_path().ok()));
    });
    let source = tauri::async_runtime::spawn_blocking(move || receiver.recv()).await.map_err(|error| error.to_string())?.map_err(|error| error.to_string())?;
    let Some(source) = source else { return Ok(None); };
    let extension = source.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    if !["png", "jpg", "jpeg", "webp", "bmp", "avif"].contains(&extension.as_str()) { return Err("Unsupported image format".to_string()); }
    // 与 assetProtocol scope 一致，沿用原背景目录以支持已保存的自定义图片。
    let directory = crate::repository::data_dir().join("backgrounds");
    let destination = directory.join(format!("background_image.{extension}"));
    tauri::async_runtime::spawn_blocking(move || {
        copy_background_file(&source, &destination).map_err(|error| error.to_string())?;
        info!("Custom static background saved");
        Ok(Some(destination.to_string_lossy().into_owned()))
    }).await.map_err(|error| error.to_string())?
}
fn copy_background_file(source: &Path, destination: &Path) -> Result<()> {
    let directory = destination.parent().ok_or_else(|| anyhow!("Missing background directory"))?;
    std::fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    std::io::copy(&mut std::fs::File::open(source)?, &mut temporary)?;
    temporary.persist(destination)?;
    Ok(())
}
fn read_source<T: serde::de::DeserializeOwned + Default>(value: Option<rusqlite::types::Value>) -> T {
    match value { Some(rusqlite::types::Value::Text(text)) => serde_json::from_value(serde_json::Value::String(text)).unwrap_or_default(), _ => T::default() }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_round_trip_preserves_all_languages_and_has_no_removed_features() {
        let store = Store::in_memory();
        assert!(!store.get().prevent_sleep);
        let mut settings = store.get();
        settings.language = Some("zh-neko".into());
        settings.custom_background_image = Some("picture.png".into());
        settings.prevent_sleep = true;
        store.set(&settings).unwrap();
        let value = serde_json::to_value(store.get()).unwrap();
        assert_eq!(value["language"], "zh-neko");
        assert_eq!(value["customBackgroundImage"], "picture.png");
        for key in ["audioEnabled", "customBackgroundVideo", "updateChannel", "mirrorChyanCdk", "skipUpdate"] { assert!(value.get(key).is_none()); }
    }
    #[test]
    fn sources_round_trip_and_reject_unrecognized_urls() {
        let store = Store::in_memory();
        let mut settings = store.get();
        settings.sources.nodejs_source = crate::sources::NodejsSource::Nju;
        store.set(&settings).unwrap();
        assert_eq!(store.get().sources.nodejs_source, crate::sources::NodejsSource::Nju);
        let mut value = serde_json::to_value(settings).unwrap();
        value["pythonSource"] = "https://example.com/runtime".into();
        assert!(serde_json::from_value::<Settings>(value).is_err());
    }
    #[test]
    fn replacing_image_keeps_previous_file_on_failure() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("selected.png");
        let destination = root.path().join("backgrounds/image.png");
        std::fs::write(&source, b"image one").unwrap();
        copy_background_file(&source, &destination).unwrap();
        assert!(copy_background_file(&root.path().join("missing.png"), &destination).is_err());
        assert_eq!(std::fs::read(&destination).unwrap(), b"image one");
        std::fs::write(&source, b"image two").unwrap();
        copy_background_file(&source, &destination).unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"image two");
    }
}
