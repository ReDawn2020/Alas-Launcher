//! 本地 Alas 启动器设置。保存桌面行为、背景媒体和环境下载偏好。
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{io::{Read, Write}, path::{Path, PathBuf}, sync::{Arc, Mutex}};
use tauri_plugin_dialog::DialogExt;
use tracing::{info, warn};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub launch_on_startup: bool,
    pub auto_start_service: bool,
    pub skip_repository_update: bool,
    pub skip_launcher_check: bool,
    pub build_frontend: bool,
    pub keep_webview_on_tray: bool,
    pub reduced_motion: bool,
    /// 关闭背景视频时改用图片；默认仍允许播放视频。
    pub disable_background_video: bool,
    pub prevent_sleep: bool,
    /// 播放背景视频自带的音轨，默认静音。
    pub audio_enabled: bool,
    /// 是否显示启动器系统通知；兼容旧设置时默认开启。
    #[serde(default = "default_true")]
    pub system_notifications: bool,
    pub language: Option<String>,
    pub accent_color: Option<String>,
    pub custom_background_image: Option<String>,
    pub custom_background_video: Option<String>,
    #[serde(flatten)]
    pub sources: crate::sources::Preferences,
}

fn default_true() -> bool { true }

impl Default for Settings {
    fn default() -> Self {
        Self {
            launch_on_startup: false,
            auto_start_service: false,
            skip_repository_update: false,
            skip_launcher_check: false,
            build_frontend: false,
            keep_webview_on_tray: false,
            reduced_motion: false,
            disable_background_video: false,
            prevent_sleep: false,
            audio_enabled: false,
            system_notifications: true,
            language: None,
            accent_color: None,
            custom_background_image: None,
            custom_background_video: None,
            sources: crate::sources::Preferences::default(),
        }
    }
}

const LANGUAGES: [(&str, &str); 5] = [
    ("zh-CN", "zh-CN"), ("zh-TW", "zh-TW"), ("en", "en-US"),
    ("ja", "ja-JP"), ("zh-neko", "zh-CN-neko"),
];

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
            skip_repository_update: boolean("skipRepositoryUpdate"),
            skip_launcher_check: boolean("skipLauncherCheck"),
            build_frontend: boolean("buildFrontend"),
            keep_webview_on_tray: boolean("keepWebviewOnTray"),
            reduced_motion: boolean("reducedMotion"),
            disable_background_video: boolean("disableBackgroundVideo"),
            prevent_sleep: boolean("preventSleep"),
            audio_enabled: boolean("audioEnabled"),
            system_notifications: raw("systemNotifications").map(|value| match value {
                rusqlite::types::Value::Integer(value) => value != 0,
                rusqlite::types::Value::Text(value) => value == "1",
                _ => false,
            }).unwrap_or(true),
            language: text("language"),
            accent_color: text("accentColor"),
            custom_background_image: text("customBackgroundImage"),
            custom_background_video: text("customBackgroundVideo"),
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
        self.save(settings, None)
    }
    fn save(&self, settings: &Settings, online: Option<u16>) -> Result<()> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction()?;
        let changed = transaction.query_row(
            "SELECT (SELECT value FROM settings WHERE key='language') IS NOT ?1",
            [&settings.language], |row| row.get::<_, bool>(0),
        )?;
        let upsert = |key: &str, value: &str| -> Result<()> {
            transaction.execute("INSERT INTO settings (key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", rusqlite::params![key, value])?;
            Ok(())
        };
        for (key, value) in [
            ("launchOnStartup", settings.launch_on_startup),
            ("autoStartService", settings.auto_start_service),
            ("skipRepositoryUpdate", settings.skip_repository_update),
            ("skipLauncherCheck", settings.skip_launcher_check),
            ("buildFrontend", settings.build_frontend),
            ("keepWebviewOnTray", settings.keep_webview_on_tray),
            ("reducedMotion", settings.reduced_motion),
            ("disableBackgroundVideo", settings.disable_background_video),
            ("preventSleep", settings.prevent_sleep),
            ("audioEnabled", settings.audio_enabled),
            ("systemNotifications", settings.system_notifications),
        ] { upsert(key, if value { "1" } else { "0" })?; }
        for (key, value) in [
            ("language", settings.language.as_deref()),
            ("accentColor", settings.accent_color.as_deref()),
            ("customBackgroundImage", settings.custom_background_image.as_deref()),
            ("customBackgroundVideo", settings.custom_background_video.as_deref()),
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
        // 旧安装器保存的更新配置和令牌不再使用，也不留在设置库里。
        transaction.execute("DELETE FROM settings WHERE key IN ('skipUpdate','updateChannel','updateSource','useMirrorChyan','mirrorChyanCdk')", [])?;
        if changed {
            if let Some(port) = online {
                let code = web_language(settings.language.clone())?;
                crate::control_api::set_language(port, code)?;
                upsert("languageSync", code)?;
            } else {
                upsert("languageSync", "pending")?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
    pub(crate) fn refresh_language(&self) {
        let config = crate::setup::get_deploy_config();
        let web = config.as_ref().and_then(|v| {
            v.pointer("/Deploy/Webui/Language").or_else(|| v.get("Language"))?.as_str()
        });
        if let Err(error) = self.import_language(web, &crate::i18n::detect_locale()) {
            warn!("Cannot read WebUI language: {error:#}");
        }
    }

    // languageSync 记录上次同步的网页值；离线选择未送达前不接受旧配置回写。
    fn import_language(&self, web: Option<&str>, system: &str) -> Result<()> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction()?;
        let (saved, last): (Option<String>, Option<String>) = tx.query_row(
            "SELECT (SELECT value FROM settings WHERE key='language'),
                    (SELECT value FROM settings WHERE key='languageSync')", [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if last.as_deref() == Some("pending") { return Ok(()); }
        let marker = match LANGUAGES.iter().find(|(_, code)| Some(*code) == web) {
            Some(&(locale, code)) if saved.is_none() && (last.as_deref() == web || last.is_none() && locale == system) => {
                if locale == system { code } else { "pending" }
            }
            Some(&(locale, code)) => {
                if saved.as_deref() != Some(locale) {
                    tx.execute("INSERT OR REPLACE INTO settings VALUES ('language', ?1)", [locale])?;
                }
                code
            }
            None if web.is_none() && last.is_none() => "pending",
            None => return Ok(()),
        };
        if last.as_deref() != Some(marker) {
            tx.execute("INSERT OR REPLACE INTO settings VALUES ('languageSync', ?1)", [marker])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn flush_language(&self, port: u16) -> Result<()> {
        self.send_language(|code| crate::control_api::set_language(port, code))
    }

    fn send_language(&self, send: impl FnOnce(&str) -> Result<()>) -> Result<()> {
        let db = self.connection.lock().unwrap();
        let pending: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM settings WHERE key='languageSync' AND value='pending')",
            [], |row| row.get(0),
        )?;
        if !pending { return Ok(()); }
        let saved: Option<String> = db.query_row("SELECT (SELECT value FROM settings WHERE key='language')", [], |row| row.get(0))?;
        let code = web_language(saved)?;
        send(code)?;
        db.execute("UPDATE settings SET value=?1 WHERE key='languageSync'", [code])?;
        Ok(())
    }

    pub fn keep_webview_on_tray(&self) -> bool { self.get().keep_webview_on_tray }
    pub fn auto_start_service(&self) -> bool { self.get().auto_start_service }
    #[cfg(test)]
    pub(crate) fn in_memory() -> Self { Self::memory() }
}
fn web_language(saved: Option<String>) -> Result<&'static str> {
    let locale = saved.unwrap_or_else(crate::i18n::detect_locale);
    LANGUAGES.iter().find(|(name, _)| *name == locale)
        .map(|(_, code)| *code).ok_or_else(|| anyhow!("Unknown language"))
}
fn database_path() -> Result<PathBuf> {
    Ok(crate::repository::data_dir().join("launcher.db"))
}
#[tauri::command]
pub(crate) fn settings_get(window: tauri::WebviewWindow, store: tauri::State<'_, Arc<Store>>) -> Result<Settings, String> {
    crate::launcher::authorize(&window, false)?;
    store.refresh_language();
    let settings = store.get();
    crate::i18n::apply_override(settings.language.as_deref());
    Ok(settings)
}
#[tauri::command]
pub(crate) fn settings_set(
    window: tauri::WebviewWindow, store: tauri::State<'_, Arc<Store>>,
    controller: tauri::State<'_, Arc<crate::launcher::Launcher>>, settings: Settings,
) -> Result<Settings, String> {
    crate::launcher::authorize(&window, true)?;
    if let Some(color) = &settings.accent_color {
        if color.len() != 7 || !color.starts_with('#') || !color[1..].bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("Expected a #RRGGBB accent color".to_string());
        }
    }
    let previous = store.get();
    let online = controller.snapshot().backend_running.then_some(controller.port());
    store.save(&settings, online).map_err(|error| error.to_string())?;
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

#[derive(Clone, Copy)]
enum BackgroundKind {
    Image,
    Video,
}

impl BackgroundKind {
    fn parse(kind: &str) -> Result<Self> {
        match kind {
            "image" => Ok(Self::Image),
            "video" => Ok(Self::Video),
            _ => Err(anyhow!("Unsupported background kind: {kind}")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
        }
    }

    fn filter_name(self) -> &'static str {
        match self {
            Self::Image => "Images",
            Self::Video => "Videos",
        }
    }

    fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Image => &["png", "jpg", "jpeg", "webp", "gif", "bmp", "avif"],
            // 容器过滤不保证编解码器可用；实际播放能力由系统 WebView 决定。
            Self::Video => &["mp4", "webm", "m4v", "mov", "ogv"],
        }
    }
}

/// 选择图片或视频，完整复制到私有目录后返回新路径；取消时不改动文件或设置。
#[tauri::command]
pub(crate) async fn pick_background_file(app: tauri::AppHandle, window: tauri::WebviewWindow, kind: String) -> Result<Option<String>, String> {
    crate::launcher::authorize(&window, true)?;
    let kind = BackgroundKind::parse(&kind).map_err(|error| error.to_string())?;
    let (sender, receiver) = std::sync::mpsc::channel();
    app.dialog().file().set_parent(&window).add_filter(kind.filter_name(), kind.extensions()).pick_file(move |path| {
        let _ = sender.send(path.and_then(|path| path.into_path().ok()));
    });
    let source = tauri::async_runtime::spawn_blocking(move || receiver.recv()).await.map_err(|error| error.to_string())?.map_err(|error| error.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        // 与 assetProtocol scope 一致，保留已保存的旧背景文件供设置回滚使用。
        let directory = crate::repository::data_dir().join("backgrounds");
        let destination = import_background_file(source.as_deref(), kind, &directory).map_err(|error| error.to_string())?;
        if destination.is_some() {
            info!(kind = kind.name(), "Custom background saved");
        }
        Ok(destination.map(|path| path.to_string_lossy().into_owned()))
    }).await.map_err(|error| error.to_string())?
}

fn import_background_file(source: Option<&Path>, kind: BackgroundKind, directory: &Path) -> Result<Option<PathBuf>> {
    let Some(source) = source else { return Ok(None); };
    let extension = source.extension().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    if !kind.extensions().contains(&extension.as_str()) {
        return Err(anyhow!("Unsupported {} format", kind.name()));
    }
    let mut file = std::fs::File::open(source)?;
    if !file.metadata()?.is_file() {
        return Err(anyhow!("The selected background must be a regular file"));
    }
    copy_background_file(&mut file, kind, &extension, directory).map(Some)
}

fn copy_background_file(source: &mut impl Read, kind: BackgroundKind, extension: &str, directory: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let length = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(length) => length,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        temporary.write_all(&buffer[..length])?;
        digest.update(&buffer[..length]);
    }
    temporary.as_file().sync_all()?;
    // 摘要取自实际复制的字节。视频内容变化时 URL 随之变化，避免 WebView 缓存旧视频。
    // 同文件/同内容复选只复用目标，不替换正在播放的文件，也不提前删除旧背景。
    let destination = directory.join(format!("background_{}_{:x}.{extension}", kind.name(), digest.finalize()));
    match temporary.persist_noclobber(&destination) {
        Ok(_) => Ok(destination),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists && destination.is_file() => Ok(destination),
        Err(error) => Err(error.error.into()),
    }
}
fn read_source<T: serde::de::DeserializeOwned + Default>(value: Option<rusqlite::types::Value>) -> T {
    match value { Some(rusqlite::types::Value::Text(text)) => serde_json::from_value(serde_json::Value::String(text)).unwrap_or_default(), _ => T::default() }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_sync_round_trip() -> Result<()> {
        for (locale, code) in LANGUAGES {
            let store = Store::memory();
            let mut settings = store.get();
            settings.language = Some(locale.into());
            store.set(&settings)?;
            store.import_language(Some("zh-CN"), "en")?;
            store.send_language(|value| { assert_eq!(value, code); Ok(()) })?;
            store.send_language(|_| panic!("already synced"))?;
            let other = Store::memory();
            other.import_language(Some(code), "other")?;
            assert_eq!(other.get().language.as_deref(), Some(locale));
        }
        let store = Store::memory();
        store.import_language(None, "en")?;
        let system = crate::i18n::detect_locale();
        let mut sent = String::new();
        store.send_language(|value| { sent = value.to_owned(); Ok(()) })?;
        store.import_language(Some(&sent), &system)?;
        assert_eq!(store.get().language, None);
        store.import_language(Some("zh-CN-neko"), &system)?;
        assert_eq!(store.get().language.as_deref(), Some("zh-neko"));
        Ok(())
    }

    #[test]
    fn media_defaults_are_compatible_with_existing_settings() {
        for settings in [
            Store::in_memory().get(),
            serde_json::from_value::<Settings>(serde_json::json!({
                "language": "zh-neko",
                "customBackgroundImage": "existing.png"
            })).unwrap(),
        ] {
            assert!(!settings.skip_repository_update && !settings.skip_launcher_check && !settings.build_frontend);
            assert!(!settings.audio_enabled);
            assert!(!settings.disable_background_video);
            assert!(settings.system_notifications);
            assert!(settings.custom_background_video.is_none());
        }
    }

    #[test]
    fn settings_round_trip_preserves_local_and_media_preferences() {
        let store = Store::in_memory();
        let mut settings = store.get();
        settings.launch_on_startup = true;
        settings.auto_start_service = true;
        settings.skip_repository_update = true;
        settings.skip_launcher_check = true;
        settings.build_frontend = true;
        settings.keep_webview_on_tray = true;
        settings.reduced_motion = true;
        settings.prevent_sleep = true;
        settings.audio_enabled = true;
        settings.system_notifications = true;
        settings.disable_background_video = true;
        settings.accent_color = Some("#aabbcc".into());
        settings.custom_background_image = Some("picture.png".into());
        settings.custom_background_video = Some("video.webm".into());
        settings.sources.download_source = crate::sources::DownloadSource::Github;
        settings.sources.python_source = crate::sources::PythonSource::Nju;
        settings.sources.nodejs_source = crate::sources::NodejsSource::Nju;
        settings.sources.pypi_source = crate::sources::PypiSource::Ustc;
        settings.sources.use_proxy = true;
        settings.sources.proxy = Some("http://127.0.0.1:10809".into());
        for language in ["zh-CN", "zh-TW", "zh-neko", "ja", "en"] {
            settings.language = Some(language.into());
            store.set(&settings).unwrap();
            let value = serde_json::to_value(store.get()).unwrap();
            assert_eq!(value, serde_json::to_value(&settings).unwrap());
            assert_eq!(value["audioEnabled"], true);
            assert_eq!(value["buildFrontend"], true);
            assert_eq!(value["disableBackgroundVideo"], true);
            assert_eq!(value["systemNotifications"], true);
            assert_eq!(value["customBackgroundVideo"], "video.webm");
            for key in ["updateChannel", "updateSource", "mirrorChyanCdk", "skipUpdate"] {
                assert!(value.get(key).is_none());
            }
        }
        // 关闭代理只改变开关，仍保留用户填写的地址。
        settings.sources.use_proxy = false;
        settings.build_frontend = false;
        settings.skip_repository_update = false;
        settings.skip_launcher_check = false;
        settings.audio_enabled = false;
        settings.system_notifications = false;
        settings.disable_background_video = false;
        settings.custom_background_video = None;
        store.set(&settings).unwrap();
        assert_eq!(serde_json::to_value(store.get()).unwrap(), serde_json::to_value(settings).unwrap());
    }

    #[test]
    fn missing_system_notifications_key_defaults_to_enabled() {
        let store = Store::in_memory();
        assert!(store.get().system_notifications);
        let settings: Settings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(settings.system_notifications);
    }

    #[test]
    fn saving_legacy_database_retains_media_keys_and_removes_obsolete_update_keys() {
        let store = Store::in_memory();
        {
            let connection = store.connection.lock().unwrap();
            for (key, value) in [
                ("audioEnabled", "1"),
                ("disableBackgroundVideo", "1"),
                ("customBackgroundVideo", "backgrounds/background_video.mp4"),
                ("customBackgroundImage", "backgrounds/background_image.png"),
                ("updateChannel", "obsolete"),
                ("updateSource", "obsolete"),
                ("skipUpdate", "1"),
                ("useMirrorChyan", "1"),
                ("mirrorChyanCdk", "obsolete-test-value"),
            ] {
                connection.execute("INSERT INTO settings (key,value) VALUES (?1,?2)", [key, value]).unwrap();
            }
        }
        let settings = store.get();
        assert!(settings.audio_enabled);
        assert!(settings.disable_background_video);
        assert_eq!(settings.custom_background_video.as_deref(), Some("backgrounds/background_video.mp4"));
        store.set(&settings).unwrap();
        assert_eq!(serde_json::to_value(store.get()).unwrap(), serde_json::to_value(&settings).unwrap());
        let connection = store.connection.lock().unwrap();
        for key in ["audioEnabled", "disableBackgroundVideo", "customBackgroundVideo"] {
            let count: u32 = connection.query_row("SELECT COUNT(*) FROM settings WHERE key=?1", [key], |row| row.get(0)).unwrap();
            assert_eq!(count, 1, "missing media key: {key}");
        }
        let obsolete: u32 = connection.query_row("SELECT COUNT(*) FROM settings WHERE key IN ('skipUpdate','updateChannel','updateSource','useMirrorChyan','mirrorChyanCdk')", [], |row| row.get(0)).unwrap();
        assert_eq!(obsolete, 0);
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
    fn media_import_accepts_picker_formats_and_rejects_other_kinds_and_extensions() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("backgrounds");
        for (kind, extensions) in [
            (BackgroundKind::Image, &["png", "jpg", "jpeg", "webp", "gif", "bmp", "avif"][..]),
            (BackgroundKind::Video, &["mp4", "webm", "m4v", "mov", "ogv"][..]),
        ] {
            for extension in extensions {
                let source = root.path().join(format!("selected.{}", extension.to_ascii_uppercase()));
                std::fs::write(&source, b"format fixture").unwrap();
                let destination = import_background_file(Some(&source), kind, &directory).unwrap().unwrap();
                assert_eq!(destination.extension().and_then(|value| value.to_str()), Some(*extension));
                assert_eq!(std::fs::read(destination).unwrap(), b"format fixture");
            }
        }
        assert!(BackgroundKind::parse("audio").is_err());
        let image = root.path().join("selected.png");
        std::fs::write(&image, b"image").unwrap();
        assert!(import_background_file(Some(&image), BackgroundKind::Video, &directory).is_err());
        let video = root.path().join("selected.avi");
        std::fs::write(&video, b"unsupported container").unwrap();
        assert!(import_background_file(Some(&video), BackgroundKind::Video, &directory).is_err());
    }

    #[test]
    fn cancelled_and_failed_imports_preserve_previous_backgrounds() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("backgrounds");
        assert!(import_background_file(None, BackgroundKind::Video, &directory).unwrap().is_none());
        assert!(!directory.exists());
        for (kind, extension) in [(BackgroundKind::Image, "png"), (BackgroundKind::Video, "mp4")] {
            let source = root.path().join(format!("selected.{extension}"));
            std::fs::write(&source, b"original media").unwrap();
            let previous = import_background_file(Some(&source), kind, &directory).unwrap().unwrap();
            let entries = std::fs::read_dir(&directory).unwrap().count();
            assert!(import_background_file(None, kind, &directory).unwrap().is_none());
            assert!(import_background_file(Some(&root.path().join(format!("missing.{extension}"))), kind, &directory).is_err());
            // 注入已读到部分字节后的错误，确保临时文件不会作为半成品留在目录。
            struct FailingReader(bool);
            impl Read for FailingReader {
                fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                    if !self.0 {
                        self.0 = true;
                        buffer[..4].copy_from_slice(b"part");
                        Ok(4)
                    } else {
                        Err(std::io::Error::other("injected read failure"))
                    }
                }
            }
            assert!(copy_background_file(&mut FailingReader(false), kind, extension, &directory).is_err());
            assert_eq!(std::fs::read(&previous).unwrap(), b"original media");
            assert_eq!(std::fs::read_dir(&directory).unwrap().count(), entries);
        }
    }

    #[test]
    fn selecting_same_video_reuses_path_and_changed_content_gets_a_new_path() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("selected.mp4");
        let directory = root.path().join("backgrounds");
        std::fs::write(&source, b"first video").unwrap();
        let first = import_background_file(Some(&source), BackgroundKind::Video, &directory).unwrap().unwrap();
        let duplicate = import_background_file(Some(&source), BackgroundKind::Video, &directory).unwrap().unwrap();
        assert_eq!(first, duplicate);
        let same_file = import_background_file(Some(&first), BackgroundKind::Video, &directory).unwrap().unwrap();
        assert_eq!(first, same_file);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        std::fs::write(&source, b"replacement video").unwrap();
        let replacement = import_background_file(Some(&source), BackgroundKind::Video, &directory).unwrap().unwrap();
        assert_ne!(first, replacement);
        assert_eq!(std::fs::read(&first).unwrap(), b"first video");
        assert_eq!(std::fs::read(&replacement).unwrap(), b"replacement video");
    }

    #[test]
    fn destination_failures_preserve_existing_files_and_remove_temporary_copies() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("selected.mp4");
        let directory = root.path().join("backgrounds");
        std::fs::write(&source, b"first video").unwrap();
        let previous = import_background_file(Some(&source), BackgroundKind::Video, &directory).unwrap().unwrap();
        std::fs::write(&source, b"second video").unwrap();
        let blocked = directory.join(format!("background_video_{:x}.mp4", Sha256::digest(b"second video")));
        std::fs::create_dir(&blocked).unwrap();
        assert!(import_background_file(Some(&source), BackgroundKind::Video, &directory).is_err());
        assert_eq!(std::fs::read(&previous).unwrap(), b"first video");
        assert!(blocked.is_dir());
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 2);
        let invalid_directory = root.path().join("file-instead-of-directory");
        std::fs::write(&invalid_directory, b"existing file").unwrap();
        assert!(import_background_file(Some(&source), BackgroundKind::Video, &invalid_directory).is_err());
        assert_eq!(std::fs::read(&invalid_directory).unwrap(), b"existing file");
    }

    #[test]
    fn failed_settings_save_keeps_previous_video_and_local_preferences() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("selected.mp4");
        let directory = root.path().join("backgrounds");
        std::fs::write(&source, b"first video").unwrap();
        let first = import_background_file(Some(&source), BackgroundKind::Video, &directory).unwrap().unwrap();
        let store = Store::in_memory();
        let mut settings = store.get();
        settings.custom_background_video = Some(first.to_string_lossy().into_owned());
        settings.prevent_sleep = true;
        settings.sources.nodejs_source = crate::sources::NodejsSource::Nju;
        store.set(&settings).unwrap();
        let previous = serde_json::to_value(store.get()).unwrap();
        std::fs::write(&source, b"replacement video").unwrap();
        let replacement = import_background_file(Some(&source), BackgroundKind::Video, &directory).unwrap().unwrap();
        settings.custom_background_video = Some(replacement.to_string_lossy().into_owned());
        settings.audio_enabled = true;
        settings.prevent_sleep = false;
        settings.sources.proxy = Some("file:///invalid-proxy".into());
        assert!(store.set(&settings).is_err());
        assert_eq!(serde_json::to_value(store.get()).unwrap(), previous);
        assert_eq!(std::fs::read(&first).unwrap(), b"first video");
        assert_eq!(std::fs::read(&replacement).unwrap(), b"replacement video");
    }
}
