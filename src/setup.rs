//! 为本地 Alas 准备环境，所有安装记录与兼容依赖均位于启动器私有目录。
//! 不调用上游 deploy 安装器，不修改 origin、config 或 Python requirements。
use anyhow::{anyhow, bail, Context, Result};
use crate::{components, launcher::ensure_not_cancelled, progress::SplashUpdate, repository, settings::Settings,
    sources::{Preferences, PythonSource}, task_process::TaskChild, window_util::CreateNoWindow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{env, fs, io::Read, path::{Path, PathBuf}, process::{Command, ExitStatus, Stdio},
    sync::{atomic::AtomicBool, Arc, OnceLock, Mutex, mpsc}, thread, time::{Duration, Instant}};
use tracing::{info, warn};

static REPOSITORY: OnceLock<PathBuf> = OnceLock::new();
static PYTHON: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn azurpilot_repo_dir() -> PathBuf {
    REPOSITORY.get_or_init(|| {
        let arguments: Vec<_> = env::args_os().collect();
        let explicit = arguments.windows(2).find(|pair| pair[0] == "--repo-dir").map(|pair| PathBuf::from(&pair[1]))
            .or_else(|| env::var_os("ALAS_REPO_DIR").or_else(|| env::var_os("AZURPILOT_REPO_DIR")).map(PathBuf::from));
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if let Some(path) = explicit { return if path.is_absolute() { path } else { cwd.join(path) }; }
        // 设置页选过安装目录时，它就是权威目标（`<安装目录>\Alas`），不再猜别的目录。
        // 即使该目录当前不可用也继续使用：启动流程会给出明确提示，绝不回退到 exe 同目录。
        if let Some(root) = crate::repository::stored_portable_root() { return root.join("Alas"); }
        let exe = env::current_exe().ok().and_then(|path| path.parent().map(Path::to_owned)).unwrap_or_else(|| cwd.clone());
        // 没有安装目录时优先使用已经存在 `gui.py` 的完整目录（exe 所在目录、相邻的
        // `Alas` 等）；都没有时才退回老启动器方案：用 exe 相邻的 `Alas` 作为默认仓库
        // 的克隆目标，不再要求用户先手动填写仓库设置。
        let mut candidates = vec![exe.clone(), exe.join("Alas")];
        #[cfg(debug_assertions)]
        candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../Alas"));
        #[cfg(target_os = "macos")]
        candidates.push(exe.join("../Alas"));
        candidates.iter()
            .find(|path| path.join("gui.py").is_file() && repo_dependencies_ready(path))
            .or_else(|| candidates.iter().find(|path| path.join("gui.py").is_file()))
            .cloned()
            .unwrap_or_else(|| exe.join("Alas"))
    }).clone()
}

/// 目录是否具备启动所需的依赖清单与源码，用于在候选目录中优先选完整仓库。
fn repo_dependencies_ready(root: &Path) -> bool {    let uv = root.join("pyproject.toml").is_file() && root.join("uv.lock").is_file();
    let legacy = root.join("requirements.txt").is_file();
    (uv || legacy) && root.join("module").is_dir()
}

/// 路径比较：容忍 Windows 的 `\\?\` 前缀与大小写差异。
pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    let normalize = |path: &Path| path.to_string_lossy().trim_start_matches(r"\\?\").replace('/', "\\").to_lowercase();
    #[cfg(not(windows))]
    let normalize = |path: &Path| path.to_string_lossy().replace("//", "/");
    normalize(left) == normalize(right)
}

/// 有 `gui.py` 但明显不完整时给出可读原因，避免走到依赖检查才报晦涩错误。
fn repo_incomplete_reason(root: &Path) -> Option<&'static str> {
    if !root.join("gui.py").is_file() { return None; }
    let uv = root.join("pyproject.toml").is_file() && root.join("uv.lock").is_file();
    let legacy = root.join("requirements.txt").is_file();
    if !uv && !legacy { return Some("缺少 pyproject.toml + uv.lock 或 requirements.txt 依赖清单"); }
    if !root.join("module").is_dir() { return Some("缺少 module/ 源码目录"); }
    None
}

/// 设置页/启动错误用：目录不完整时返回可直接展示的中文提示。
pub(crate) fn repository_warning(root: &Path) -> Option<String> {
    repo_incomplete_reason(root).map(|reason| format!(
        "目录 {} 不是完整的 Alas：{}。请选择完整目录，或清空「安装目录」让启动器按默认仓库克隆。",
        root.display(),
        reason
    ))
}

pub fn setup_environment() -> Result<()> {
    let root = azurpilot_repo_dir();
    // 首次启动、还没选安装目录时不要创建 `.alas` / `Alas`；等用户点「启动」
    // 由 setup_azurpilot_repo 创建。
    if !root.is_dir() { return Ok(()); }
    env::set_current_dir(&root)?;
    Ok(())
}
pub fn get_deploy_config() -> Option<Value> {
    serde_yaml::from_str(&fs::read_to_string(azurpilot_repo_dir().join("config/deploy.yaml")).ok()?).ok()
}
fn private_root() -> PathBuf { private_root_for(&azurpilot_repo_dir()) }
fn private_root_for(root: &Path) -> PathBuf { repository::data_dir().join("environments").join(repository::repository_key(root)) }
fn runtime_python(prefix: &Path) -> PathBuf { prefix.join(if cfg!(windows) { "python.exe" } else { "bin/python" }) }
fn runtime_record() -> PathBuf { private_root().join("runtime.json") }
#[derive(Serialize, Deserialize)]
struct RuntimeRecord { python: PathBuf, fingerprint: String }
pub fn venv_python() -> PathBuf {
    if let Some(path) = PYTHON.lock().unwrap().clone() { return path; }
    let root = azurpilot_repo_dir();
    // 新版不读取旧 runtime.json 或候选列表，避免将 toolkit/过期依赖误当作项目环境。
    // 实际启动前 prepare_python 必须完成 locked sync，uv 会检查 requires-python。
    if crate::uv_runtime::is_project(&root) {
        return crate::uv_runtime::python(&crate::uv_runtime::environment(&private_root(), &fingerprint(&root)));
    }
    if let Ok(bytes) = fs::read(runtime_record()) {
        if let Ok(record) = serde_json::from_slice::<RuntimeRecord>(&bytes) { if record.python.is_file() { return record.python; } }
    }
    candidates(&root).into_iter().find(|path| path.is_file()).unwrap_or_else(|| runtime_python(&private_root().join("runtime")))
}
fn candidates(root: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    paths.extend(env::var_os("ALAS_PYTHON").map(PathBuf::from));
    paths.extend(components::configured_path(root, "Python", "PythonExecutable"));
    if let Ok(bytes) = fs::read(runtime_record()) { if let Ok(record) = serde_json::from_slice::<RuntimeRecord>(&bytes) { paths.push(record.python); } }
    paths.extend([root.join("toolkit/python.exe"), root.join(".venv/Scripts/python.exe"), root.join(".venv/bin/python"), runtime_python(&private_root().join("runtime"))]);
    // 便携运行库：用户可把现成 Python 环境（含依赖）放到启动器数据目录下的 toolkit，
    // 与源码目录隔离，随 exe 一起分发。
    paths.push(repository::data_dir().join("toolkit/python.exe"));

    paths.extend(components::find_on_path(if cfg!(windows) { "python.exe" } else { "python3" }));
    let mut unique = std::collections::HashSet::new();
    paths.retain(|path| path.is_file() && unique.insert(path.clone()));
    paths
}
pub fn isolate_python_child_environment(command: &mut Command) {
    let root = azurpilot_repo_dir();
    isolate_python_child_environment_for(command, &root, &venv_python(), &private_root_for(&root));
}

fn isolate_python_child_environment_for(command: &mut Command, root: &Path, python: &Path, private: &Path) {
    for key in ["PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV", "CONDA_PREFIX", "CONDA_DEFAULT_ENV"] { command.env_remove(key); }
    command.env("PYTHONNOUSERSITE", "1").env("PYTHONDONTWRITEBYTECODE", "1").env("PYTHONUTF8", "1");
    command.current_dir(root);
    if crate::uv_runtime::is_project(root) {
        let environment = python.parent().and_then(Path::parent).unwrap_or(private);
        crate::uv_runtime::configure_python_child(command, environment);
        enable_private_bytecode(command, environment);
    }
    let mut paths = Vec::new();
    if let Some(parent) = python.parent() {
        paths.extend([parent.to_owned(), parent.join("Scripts"), parent.join("Library/bin")]);
    }
    for id in ["git", "adb"] { if let Some(tool) = components::available_tool(root, id) { if let Some(parent) = tool.parent() { paths.push(parent.to_owned()); } } }
    if let Some(path) = env::var_os("PATH") { paths.extend(env::split_paths(&path)); }
    if let Ok(path) = env::join_paths(paths) { command.env("PATH", path); }
}

/// 可取消的安装命令；丢弃命令行与子进程输出，避免凭据进入日志。
pub(crate) fn run_status_command(command: &mut Command, cancel: &AtomicBool) -> Result<ExitStatus> {
    command.create_no_window();
    let mut child = TaskChild::spawn(command).context("无法启动安装子进程")?;
    let deadline = Instant::now() + Duration::from_secs(30 * 60);
    loop {
        ensure_not_cancelled(cancel)?;
        if let Some(status) = child.try_wait()? { return Ok(status); }
        if Instant::now() >= deadline { bail!("安装步骤超时，环境已保留，可以重试"); }
        thread::sleep(Duration::from_millis(25));
    }
}
fn checked(command: &mut Command, cancel: &AtomicBool, message: &str) -> Result<()> {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).create_no_window();
    if !run_status_command(command, cancel)?.success() { bail!("{message}"); }
    Ok(())
}
pub(crate) fn capture(command: &mut Command, cancel: &AtomicBool, timeout: Duration) -> Result<Option<Vec<u8>>> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).create_no_window();
    let mut child = TaskChild::spawn(command)?;
    let stdout = child.take_stdout().ok_or_else(|| anyhow!("无法读取环境检查结果"))?;
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::spawn(move || { let mut bytes = Vec::new(); let _ = stdout.take(256 * 1024).read_to_end(&mut bytes); let _ = sender.send(bytes); });
    let deadline = Instant::now() + timeout;
    loop {
        ensure_not_cancelled(cancel)?;
        if let Some(status) = child.try_wait()? {
            return Ok(if status.success() { receiver.recv_timeout(Duration::from_secs(2)).ok() } else { None });
        }
        if Instant::now() >= deadline { return Ok(None); }
        thread::sleep(Duration::from_millis(25));
    }
}
fn legacy(root: &Path) -> bool {
    fs::read_to_string(root.join("requirements.txt")).is_ok_and(|text| text.contains("mxnet==1.6") || text.contains("numpy==1.16"))
}
const LEGACY_PROBE: &str = "import sys,json,importlib; names=['uvicorn','starlette','numpy','mxnet','pydantic','av','cv2','scipy','PIL','adbutils','cnocr','yaml','rich','psutil']; [importlib.import_module(n) for n in names]; print(json.dumps({'version':list(sys.version_info[:2])}))";
const PROJECT_PROBE: &str = r#"import sys,json,importlib,importlib.util,pathlib
if pathlib.Path('module/device/pkg_resources/__init__.py').is_file():
    importlib.import_module('module.device.pkg_resources')
names=['uvicorn','starlette','numpy','pydantic','av','cv2','scipy','PIL','adbutils','yaml','rich','psutil']
names += [n for n in ['onnxruntime','rapidocr','ncnn'] if importlib.util.find_spec(n) is not None]
[importlib.import_module(n) for n in names]
print(json.dumps({'version':list(sys.version_info[:3])}))"#;
fn enable_private_bytecode(command: &mut Command, environment: &Path) {
    command.env_remove("PYTHONDONTWRITEBYTECODE").env("PYTHONPYCACHEPREFIX", environment.join(".alas-pycache"));
}

fn usable_python(path: &Path, root: &Path, cancel: &AtomicBool) -> Result<bool> {
    let project = crate::uv_runtime::is_project(root);
    let mut command = Command::new(path);
    if let Some(environment) = path.parent().and_then(Path::parent).filter(|p| project && p.join("pyvenv.cfg").is_file()) {
        enable_private_bytecode(&mut command, environment);
    } else { command.arg("-B"); }
    command.args(["-c", if project { PROJECT_PROBE } else { LEGACY_PROBE }]).current_dir(root)
        .env_remove("PYTHONHOME").env_remove("PYTHONPATH").env("PYTHONNOUSERSITE", "1");
    let output = match capture(&mut command, cancel, Duration::from_secs(90)) { Ok(Some(output)) => output, Ok(None) => return Ok(false), Err(error) => { ensure_not_cancelled(cancel)?; warn!("Python candidate could not be probed: {error}"); return Ok(false); } };
    let Some(value) = String::from_utf8_lossy(&output).lines().rev().find_map(|line| serde_json::from_str::<Value>(line).ok()) else { return Ok(false); };
    // uv 项目到达此处前必须已完成 locked sync；它验证完整的补丁版本范围。
    Ok(project || !legacy(root) || value["version"] == serde_json::json!([3,7]))
}
fn fingerprint(root: &Path) -> String {
    if crate::uv_runtime::is_project(root) { crate::uv_runtime::fingerprint(root) }
    else { format!("{:x}", Sha256::digest(fs::read(root.join("requirements.txt")).unwrap_or_default())) }
}
fn save_python(path: PathBuf, root: &Path) -> Result<()> {
    *PYTHON.lock().unwrap() = Some(path.clone());
    let record = RuntimeRecord { python: path, fingerprint: fingerprint(root) };
    let location = runtime_record();
    let directory = crate::fs_util::ensure_parent_dir(&location)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    use std::io::Write;
    temporary.write_all(&serde_json::to_vec_pretty(&record)?)?;
    temporary.persist(location).map_err(|error| error.error)?;
    Ok(())
}
fn conda_channels(sources: &Preferences) -> Vec<&'static str> {
    let primary = match sources.python_source {
        PythonSource::Nju => "https://mirror.nju.edu.cn/anaconda/cloud/conda-forge",
        PythonSource::Ustc => "https://mirrors.ustc.edu.cn/anaconda/cloud/conda-forge",
        _ => "https://conda.anaconda.org/conda-forge",
    };
    let mut channels = vec![primary];
    if primary != "https://conda.anaconda.org/conda-forge" { channels.push("https://conda.anaconda.org/conda-forge"); }
    channels
}
struct PreparedPython {
    path: PathBuf,
    usage: Option<crate::environment_cleanup::EnvironmentUse>,
}

fn prepare_python(root: &Path, sources: &Preferences, cancel: Arc<AtomicBool>, progress: &mut impl FnMut(SplashUpdate), force: bool) -> Result<PreparedPython> {
    let preparation = crate::environment_cleanup::Preparation::acquire(&repository::data_dir(), &repository::repository_key(root))?;
    if crate::uv_runtime::is_project(root) {
        let fingerprint = fingerprint(root);
        let environment = crate::uv_runtime::environment(&private_root_for(root), &fingerprint);
        let usage = preparation.use_environment_cancellable(environment.file_name().and_then(|name| name.to_str()).ok_or_else(|| anyhow!("missing environment name"))?, &cancel)?;
        progress(SplashUpdate::loading(rust_i18n::t!("setup.preparing_env"), rust_i18n::t!("setup.uv_parsing"), 45));
        let started = Instant::now();
        let python = crate::uv_runtime::prepare(root, &private_root_for(root), &fingerprint, &usage, sources, cancel.clone(), force)?;
        info!(elapsed_ms = started.elapsed().as_millis() as u64, "Locked environment checked");
        let probe = Instant::now();
        if !usable_python(&python, root, &cancel)? { bail!(rust_i18n::t!("uv_runtime.probe_failed").to_string()); }
        info!(elapsed_ms = probe.elapsed().as_millis() as u64, "Python native imports checked");
        save_python(python.clone(), root)?;
        info!("Prepared a locked private uv project environment");
        return Ok(PreparedPython { path: python, usage: Some(usage) });
    }
    if !force {
        for candidate in candidates(root) {
            let usage = preparation.use_python(&candidate)?;
            progress(SplashUpdate::loading(rust_i18n::t!("setup.checking_env"), rust_i18n::t!("setup.checking_python"), 35));
            if usable_python(&candidate, root, &cancel)? {
                info!("Reusing a compatible Python runtime without changing installed packages");
                save_python(candidate.clone(), root)?;
                return Ok(PreparedPython { path: candidate, usage });
            }
        }
    }
    if legacy(root) && env::consts::ARCH != "x86_64" { bail!("此旧版 Alas 的 MXNet/Python 3.7 依赖没有原生 ARM 安装包。请通过 ALAS_PYTHON 指定兼容解释器，或在 x64 系统安装；启动器三平台界面不受影响。"); }
    progress(SplashUpdate::loading(rust_i18n::t!("setup.preparing_env"), rust_i18n::t!("setup.downloading_python_title"), 45));
    let mamba = components::ensure_micromamba(cancel.clone(), sources.normalized_proxy().as_deref())?;
    let environment = private_root().join("runtime");
    let usage = preparation.use_environment_cancellable("runtime", &cancel)?;
    usage.ensure_modifiable()?;
    fs::create_dir_all(private_root())?;
    if environment.exists() {
        if fs::symlink_metadata(&environment).is_ok_and(|meta| crate::fs_util::is_symlink_or_reparse_point(&meta)) { bail!("拒绝修复目录链接中的 Python 环境"); }
        // 确认修复时先备份旧私有环境。用户已有解释器和仓库不在这里。
        let backup = private_root().join(format!("runtime-backup-{}", chrono::Local::now().format("%Y%m%d%H%M%S")));
        fs::rename(&environment, backup)?;
    }
    let mut installed = false;
    for channel in conda_channels(sources) {
        let mut command = Command::new(&mamba);
        let action = if environment.join("conda-meta").is_dir() { "install" } else { "create" };
        command.args([action,"--yes","--no-rc","--override-channels","--channel",channel,"--prefix"]).arg(&environment)
            .env("MAMBA_ROOT_PREFIX", components::tools_dir().join("mamba-cache"));
        apply_proxy_env(&mut command, sources);
        if legacy(root) { command.args(["python=3.7", "pip=23.0.1", "numpy=1.18.5", "av=8.1.0", "openssl=1.1"]); }
        else { command.args(["python=3.11", "pip"]); }
        if checked(&mut command, &cancel, "无法自动准备 Python，请检查网络或用 ALAS_PYTHON 指定已有兼容环境").is_ok() { installed = true; break; }
        ensure_not_cancelled(&cancel)?;
    }
    if !installed { bail!("Python 自动安装未完成，现有源码和用户环境已保留。可重试或指定 ALAS_PYTHON。"); }
    let python = runtime_python(&environment);
    *PYTHON.lock().unwrap() = Some(python.clone());
    install_dependencies(&python, root, sources, &cancel)?;
    if !usable_python(&python, root, &cancel)? { bail!("新 Python 环境未通过实际导入检查，请查看依赖安装结果或指定已有环境"); }
    save_python(python.clone(), root)?;
    Ok(PreparedPython { path: python, usage: Some(usage) })
}
fn compatible_requirements(text: &str, legacy: bool, windows: bool) -> String {
    text.lines().filter_map(|line| {
        let name = line.trim().split(['=', ' ', ';']).next().unwrap_or("");
        if !windows && name == "pywin32" { return None; }
        if legacy { match name {
            "numpy" => return Some("numpy==1.18.5".to_owned()),
            "requests" => return Some("requests==2.22.0".to_owned()),
            "av" => return Some("av==8.1.0".to_owned()),
            _ => {},
        }}
        Some(line.to_owned())
    }).collect::<Vec<_>>().join("\n") + "\n"
}
fn install_dependencies(python: &Path, root: &Path, sources: &Preferences, cancel: &AtomicBool) -> Result<()> {
    let requirements = root.join("requirements.txt");
    if !requirements.is_file() { bail!("仓库缺少 requirements.txt；当前适配器需要 Alas 依赖清单"); }
    let content = compatible_requirements(&fs::read_to_string(requirements)?, legacy(root), cfg!(windows));
    let private = private_root().join("requirements-compatible.txt");
    fs::write(&private, content)?;
    let mut command = Command::new(python);
    command.args(["-m","pip","install","--disable-pip-version-check","--prefer-binary","--timeout","30","--retries","2","-r"]).arg(private)
        .args(["--index-url", sources.pypi_source.index(sources.download_source)]);
    isolate_python_child_environment(&mut command);
    apply_proxy_env(&mut command, sources);
    checked(&mut command, cancel, "依赖安装失败。未改动仓库依赖文件，可选择其他 PyPI 源后重试。")?;
    let mut check = Command::new(python);
    check.args(["-m","pip","check"]);
    isolate_python_child_environment(&mut check);
    apply_proxy_env(&mut check, sources);
    checked(&mut check, cancel, "新环境依赖存在冲突，未标记为安装成功；请检查兼容依赖清单。")
}

/// 把用户配置的本地代理注入子进程（micromamba/pip/git 等走自身网络栈的工具）。
/// 同时注入大写与小写变量名，兼容不同工具对代理环境变量的识别。
pub(crate) fn apply_proxy_env(command: &mut Command, sources: &Preferences) {
    if let Some(proxy) = sources.normalized_proxy() {
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
            command.env(key, &proxy);
        }
        command.env("NO_PROXY", "127.0.0.1,localhost");
        command.env("no_proxy", "127.0.0.1,localhost");
    }
}

/// 判断能否复用现有前端构建：强制重建、产物缺失或指纹不一致时都必须构建。
fn reuse_frontend_build(force: bool, index: &Path, record: &Path, fingerprint: &str) -> bool {
    !force && index.is_file() && fs::read_to_string(record).is_ok_and(|old| old == fingerprint)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrontendStage { Dependencies, Build }

/// 一次完整的重建事务。失败留下的部分产物不能沿用上一次的成功标记。
fn frontend_build_steps(
    dist: &Path, record: &Path, fingerprint: &str, force: bool, cancel: &AtomicBool,
    mut run: impl FnMut(FrontendStage) -> Result<()>,
) -> Result<()> {
    ensure_not_cancelled(cancel)?;
    let index = dist.join("index.html");
    if reuse_frontend_build(force, &index, record, fingerprint) {
        info!(directory = %dist.display(), "Reusing the completed frontend build");
        return Ok(());
    }
    // 在任何安装/编译前失效，包括旧指纹仍匹配但 index 缺失的普通重建。
    match fs::remove_file(record) {
        Ok(()) => {},
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Err(error) => return Err(error.into()),
    }
    if force {
        crate::fs_util::remove_dir_all_with_retry(dist, cancel)?;
        info!(directory = %dist.display(), "Removed the generated frontend build after repository update");
    }
    run(FrontendStage::Dependencies)?;
    ensure_not_cancelled(cancel)?;
    run(FrontendStage::Build)?;
    ensure_not_cancelled(cancel)?;
    if !index.is_file() { bail!(rust_i18n::t!("errors.frontend_output_missing").to_string()); }
    let directory = crate::fs_util::ensure_parent_dir(record)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    use std::io::Write;
    temporary.write_all(fingerprint.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary.persist(record).map_err(|error| error.error)?;
    info!(directory = %dist.display(), "Recorded a completed frontend build");
    Ok(())
}

fn frontend_fingerprint(root: &Path) -> Result<String> {
    let mut digest = Sha256::new();
    // 旧版本会在构建不完整时保留成功标记，升级后先完成一次锁文件同步。
    digest.update(b"launcher-frontend-locked-ci-v1\0");
    digest.update(fingerprint(root).as_bytes());
    for path in ["frontend/package-lock.json", "frontend/package.json", "frontend/index.html", "gui.py", "module/webui/frontend.py"] {
        if let Ok(bytes) = fs::read(root.join(path)) { digest.update(path.as_bytes()); digest.update(bytes); }
    }
    fn source_hash(path: &Path, digest: &mut Sha256) -> Result<()> {
        if !path.is_dir() { return Ok(()); }
        let mut entries = fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let kind = entry.file_type()?;
            if !kind.is_dir() && !kind.is_file() { continue; }
            digest.update(entry.file_name().to_string_lossy().as_bytes());
            digest.update([0]);
            if kind.is_dir() { source_hash(&entry.path(), digest)?; } else { digest.update(fs::read(entry.path())?); }
            digest.update([0]);
        }
        Ok(())
    }
    for directory in ["frontend/src", "frontend/public"] { source_hash(&root.join(directory), &mut digest)?; }
    // TypeScript/Vite 配置在源码目录之外，也会改变产物。
    if let Ok(entries) = fs::read_dir(root.join("frontend")) {
        let mut paths = entries.collect::<std::io::Result<Vec<_>>>()?;
        paths.sort_by_key(|entry| entry.file_name());
        for entry in paths {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if entry.file_type()?.is_file() && ((name.starts_with("tsconfig") && name.ends_with(".json")) || name.starts_with("vite.config")) {
                digest.update(name.as_bytes());
                digest.update(fs::read(entry.path())?);
            }
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn build_frontend_at(
    root: &Path, private: &Path, tools: &Path, python: &Path, sources: &Preferences,
    cancel: Arc<AtomicBool>, progress: &mut impl FnMut(SplashUpdate), force: bool,
) -> Result<()> {
    let dist = root.join("frontend/dist");
    let record = private.join("frontend-fingerprint.txt");
    let fingerprint = frontend_fingerprint(root)?;
    let mut selected_node = None;
    frontend_build_steps(&dist, &record, &fingerprint, force, &cancel, |stage| {
        let cwd = if stage == FrontendStage::Dependencies { root.join("frontend") } else { root.to_owned() };
        let stage_name = if stage == FrontendStage::Dependencies { "dependencies" } else { "build" };
        let _stage = tracing::info_span!("frontend", stage = stage_name, directory = %cwd.display()).entered();
        match stage {
            FrontendStage::Dependencies => {
                let node = crate::nodejs::ensure(tools, python, cancel.clone(), sources, &mut *progress)?;
                crate::nodejs::log_versions(&node, &cancel)?;
                progress(SplashUpdate::loading(rust_i18n::t!("setup.installing_frontend_dependencies"), rust_i18n::t!("setup.installing_frontend_dependencies_detail"), 89));
                let mut command = crate::nodejs::npm_command(&node)?;
                command.args(["ci", "--include=dev", "--include=optional", "--no-audit", "--no-fund"]);
                isolate_python_child_environment_for(&mut command, root, python, private);
                command.current_dir(&cwd).env("npm_config_cache", private.join("npm-cache"));
                crate::nodejs::configure_command(&mut command, &node)?;
                apply_proxy_env(&mut command, sources);
                crate::build_command::checked(&mut command, &cancel, &rust_i18n::t!("errors.frontend_dependencies_failed"))?;
                selected_node = Some(node);
            }
            FrontendStage::Build => {
                progress(SplashUpdate::loading(rust_i18n::t!("setup.building_frontend"), rust_i18n::t!("setup.building_frontend_detail"), 91));
                let mut command = Command::new(python);
                command.args(["-B", "-u", "-c", "from module.webui.frontend import prepare_frontend; prepare_frontend(rebuild=True)"]);
                isolate_python_child_environment_for(&mut command, root, python, private);
                crate::nodejs::configure_command(&mut command, selected_node.as_ref().expect("dependencies selected Node"))?;
                apply_proxy_env(&mut command, sources);
                crate::build_command::checked(&mut command, &cancel, &rust_i18n::t!("errors.frontend_build_failed"))?;
            }
        }
        Ok(())
    })
}

fn prepare_frontend(python: &Path, settings: &Settings, cancel: Arc<AtomicBool>, progress: &mut impl FnMut(SplashUpdate), updated: bool) -> Result<()> {
    let root = azurpilot_repo_dir();
    if !settings.build_frontend && repository::use_bundled_frontend(&root, &cancel)? {
        info!("Using the bundled frontend; skipping local build and Node.js setup");
        return Ok(());
    }
    let private = private_root_for(&root);
    if !repository::frontend_ready(&root.join("frontend/dist")) {
        // 即使源码指纹没变，缺失的资源也不能沿用旧的构建成功记录。
        let record = private.join("frontend-fingerprint.txt");
        if record.is_file() { fs::remove_file(record)?; }
    }
    build_frontend_at(&root, &private, &components::tools_dir(), python, &settings.sources, cancel, progress, updated && settings.build_frontend)
}
// 仅接受本仓库上次验证过的运行环境。失败时绝不回退到系统 Python 或联网安装。
fn cached_python(root: &Path, private: &Path) -> Option<PathBuf> {
    if !root.join("gui.py").is_file() || !repo_dependencies_ready(root)
        || !repository::frontend_ready(&root.join("frontend/dist")) { return None; }
    let record: RuntimeRecord = serde_json::from_slice(&fs::read(private.join("runtime.json")).ok()?).ok()?;
    let expected = fingerprint(root);
    if record.fingerprint != expected || !record.python.is_file() { return None; }
    if crate::uv_runtime::is_project(root) {
        let path = crate::uv_runtime::python(&crate::uv_runtime::environment(private, &expected));
        if !same_path(&path, &record.python) { return None; }
    }
    Some(record.python)
}

pub(crate) fn offline_ready() -> bool {
    let root = azurpilot_repo_dir();
    cached_python(&root, &private_root_for(&root)).is_some()
}

fn local_environment(root: &Path, cancel: Arc<AtomicBool>, settings: &Settings) -> Result<Option<crate::environment_cleanup::EnvironmentUse>> {
    let preparation = crate::environment_cleanup::Preparation::acquire(&repository::data_dir(), &repository::repository_key(root))?;
    let private = private_root_for(root);
    let python = cached_python(root, &private).ok_or_else(|| anyhow!(rust_i18n::t!("launcher.offline_incomplete").to_string()))?;
    let usage = preparation.use_python(&python)?;
    ensure_not_cancelled(&cancel)?;
    if crate::uv_runtime::is_project(root) {
        crate::uv_runtime::check_cached(root, &private, &settings.sources, cancel.clone())?;
    }
    if !usable_python(&python, root, &cancel)? { bail!(rust_i18n::t!("launcher.offline_incomplete").to_string()); }
    *PYTHON.lock().unwrap() = Some(python);
    Ok(usage)
}

pub fn setup_azurpilot_repo(mut progress: impl FnMut(SplashUpdate), cancel: Arc<AtomicBool>, skip: bool, offline: bool, settings: &Settings) -> Result<Option<crate::environment_cleanup::EnvironmentUse>> {
    let root = azurpilot_repo_dir();
    // 安装目录在本次进程中改过（还没重启）：提示重启，避免装到旧位置。
    if let Some(base) = crate::repository::stored_portable_root() {
        if !base.is_dir() {
            bail!(
                "安装目录 {} 当前不可用（可能被移动，或所在磁盘/网络位置未连接）。请重新选择安装目录后再启动。",
                base.display()
            );
        }
        if !same_path(&base.join("Alas"), &root) {
            bail!("安装目录已更改，请重启启动器后再启动。");
        }
    }
    if (offline || skip) && (!root.join("gui.py").is_file() || !repo_dependencies_ready(&root)) {
        bail!(rust_i18n::t!("launcher.offline_incomplete").to_string());
    }
    // 点「启动」时才创建安装目录下的 `Alas`（首次启动前保持磁盘干净）。
    fs::create_dir_all(&root)?;
    let _session = crate::runtime_ownership::Scope::enter(crate::runtime_ownership::Session::create(&repository::data_dir(), &repository::repository_key(&root))?);
    crate::environment_cleanup::recover_previous_sessions(&repository::data_dir(), &repository::repository_key(&root), &cancel)?;
    env::set_current_dir(&root)?;
    progress(SplashUpdate::loading(rust_i18n::t!("setup.preparing_workspace"), rust_i18n::t!("setup.checking_env"), 5));
    if skip || offline {
        progress(SplashUpdate::loading(rust_i18n::t!("setup.checking_env"), rust_i18n::t!("launcher.local_start"), 25));
    }
    if offline {
        let usage = local_environment(&root, cancel.clone(), settings)?;
        ensure_not_cancelled(&cancel)?;
        info!("Verified local runtime for a single offline launch");
        return Ok(usage);
    }
    if components::deployment_required(&root) { components::deploy(&root, &mut progress, cancel.clone(), false, &settings.sources)?; }
    let mut repository_updated = false;
    if !skip {
        let outcome = repository::update(&root, &cancel, settings.sources.normalized_proxy().as_deref())?;
        repository_updated = outcome == repository::UpdateOutcome::Updated;
        info!("{}", outcome.detail());
        progress(SplashUpdate::loading(rust_i18n::t!("setup.code_update"), outcome.detail(), 25));
    }
    if !root.join("gui.py").is_file() {
        bail!("未找到 Alas 的 gui.py。请在设置 →「安装目录」里选择完整目录、填写仓库地址，或清空安装目录后让启动器按默认仓库克隆。");
    }
    if let Some(reason) = repo_incomplete_reason(&root) {
        bail!(
            "目录 {} 看起来不是完整的 Alas：{}。请在设置 →「安装目录」里选择完整目录，或清空后重启让启动器按默认仓库克隆。",
            root.display(),
            reason
        );
    }
    let prepared = prepare_python(&root, &settings.sources, cancel.clone(), &mut progress, false)?;
    let frontend_started = Instant::now();
    prepare_frontend(&prepared.path, settings, cancel.clone(), &mut progress, repository_updated)?;
    info!(elapsed_ms = frontend_started.elapsed().as_millis() as u64, "Frontend ready");
    progress(SplashUpdate::loading(rust_i18n::t!("setup.finishing"), rust_i18n::t!("setup.ready_to_launch"), 94));
    Ok(prepared.usage)
}
pub fn repair_environment(mut progress: impl FnMut(SplashUpdate), cancel: Arc<AtomicBool>, settings: &Settings) -> Result<()> {
    let sources = &settings.sources;
    let root = azurpilot_repo_dir();
    let _session = crate::runtime_ownership::Scope::enter(crate::runtime_ownership::Session::create(&repository::data_dir(), &repository::repository_key(&root))?);
    crate::environment_cleanup::recover_previous_sessions(&repository::data_dir(), &repository::repository_key(&root), &cancel)?;
    components::repair(&root, &mut progress, cancel.clone(), sources)?;
    let prepared = prepare_python(&root, sources, cancel.clone(), &mut progress, true)?;
    prepare_frontend(&prepared.path, settings, cancel, &mut progress, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_requires_matching_runtime_and_complete_web_assets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let private = root.join("private");
        fs::create_dir_all(root.join("module")).unwrap();
        fs::create_dir_all(root.join("frontend/dist/assets")).unwrap();
        for file in ["gui.py", "pyproject.toml", "uv.lock"] { fs::write(root.join(file), "test").unwrap(); }
        let fingerprint = fingerprint(root);
        let python = crate::uv_runtime::python(&crate::uv_runtime::environment(&private, &fingerprint));
        fs::create_dir_all(python.parent().unwrap()).unwrap();
        fs::write(&python, "test").unwrap();
        fs::write(private.join("runtime.json"), serde_json::to_vec(&RuntimeRecord { python: python.clone(), fingerprint }).unwrap()).unwrap();
        fs::write(root.join("frontend/dist/index.html"), r#"<script src="/assets/a.js"></script>"#).unwrap();
        assert!(cached_python(root, &private).is_none());
        fs::write(root.join("frontend/dist/assets/a.js"), "x").unwrap();
        assert_eq!(cached_python(root, &private), Some(python));
        fs::write(root.join("uv.lock"), "changed").unwrap();
        assert!(cached_python(root, &private).is_none());
    }
    #[test]
    fn legacy_requirements_are_adapted_without_changing_original_text() {
        let text = "numpy==1.16.6 # old\nrequests==2.18.4\nav==10.0.0\npywin32==301\njellyfish==0.11.2\n";
        let linux = compatible_requirements(text,true,false);
        assert!(linux.contains("numpy==1.18.5\nrequests==2.22.0\nav==8.1.0"));
        assert!(!linux.contains("pywin32"));
        assert!(linux.contains("jellyfish==0.11.2"));
        assert!(text.contains("av==10.0.0"));
        assert!(compatible_requirements(text,true,true).contains("pywin32==301"));
    }
    #[test]
    #[ignore = "imports dependencies from an explicitly supplied local uv project"]
    fn real_modern_project_probe_loads_runtime_compatibility_layer() {
        let python = PathBuf::from(env::var_os("ALAS_UV_TEST_PYTHON").expect("ALAS_UV_TEST_PYTHON"));
        let root = PathBuf::from(env::var_os("ALAS_UV_TEST_PROJECT").expect("ALAS_UV_TEST_PROJECT"));
        assert!(crate::uv_runtime::is_project(&root));
        assert!(usable_python(&python, &root, &AtomicBool::new(false)).unwrap());
    }

    #[test]
    #[ignore = "prepares the explicitly selected local project without launching its backend"]
    fn prepare_local_uv_project_without_launching_backend() {
        let root = azurpilot_repo_dir();
        assert!(crate::uv_runtime::is_project(&root));
        assert!(env::var_os("ALAS_LAUNCHER_DATA_DIR").is_some());
        let cancel = Arc::new(AtomicBool::new(false));
        let sources = Preferences::default();
        let prepared = prepare_python(&root, &sources, cancel.clone(), &mut |_| {}, false).unwrap();
        prepare_frontend(&prepared.path, &Settings { sources, ..Default::default() }, cancel, &mut |_| {}, false).unwrap();
        assert!(prepared.path.is_file());
        assert!(runtime_record().is_file());
    }

    #[test]
    fn incomplete_repository_is_reported_before_dependency_setup() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("gui.py"), "").unwrap();
        assert!(repo_incomplete_reason(root).is_some());
        fs::create_dir_all(root.join("module")).unwrap();
        fs::write(root.join("requirements.txt"), "").unwrap();
        assert!(repo_incomplete_reason(root).is_none());
        assert!(repo_dependencies_ready(root));
        fs::write(root.join("pyproject.toml"), "").unwrap();
        fs::write(root.join("uv.lock"), "").unwrap();
        assert!(repo_incomplete_reason(root).is_none());
        assert!(repo_dependencies_ready(root));
    }
    #[test]
    fn frontend_build_is_reused_only_when_fingerprint_matches_and_not_forced() {
        let temp = tempfile::tempdir().unwrap();
        let index = temp.path().join("dist/index.html");
        let record = temp.path().join("frontend-fingerprint.txt");
        assert!(!reuse_frontend_build(false, &index, &record, "x"));
        fs::create_dir_all(index.parent().unwrap()).unwrap();
        fs::write(&index, "html").unwrap();
        assert!(!reuse_frontend_build(false, &index, &record, "x"));
        fs::write(&record, "x").unwrap();
        assert!(reuse_frontend_build(false, &index, &record, "x"));
        assert!(!reuse_frontend_build(false, &index, &record, "y"));
        assert!(!reuse_frontend_build(true, &index, &record, "x"));
    }

    #[test]
    fn frontend_rebuild_syncs_existing_dependencies_before_build_and_keeps_sources() {
        let temp = tempfile::tempdir().unwrap();
        let frontend = temp.path().join("frontend");
        let dist = frontend.join("dist");
        let record = temp.path().join("private/frontend-fingerprint.txt");
        fs::create_dir_all(frontend.join("node_modules")).unwrap();
        fs::write(frontend.join("node_modules/stale"), "old dependencies").unwrap();
        for file in ["package.json", "package-lock.json", "source.ts"] { fs::write(frontend.join(file), "keep source").unwrap(); }
        let mut stages = Vec::new();
        frontend_build_steps(&dist, &record, "new", false, &AtomicBool::new(false), |stage| {
            assert!(!record.exists(), "success marker must not exist during install/build");
            stages.push(stage);
            if stage == FrontendStage::Build {
                fs::create_dir_all(&dist)?;
                fs::write(dist.join("index.html"), "complete")?;
            }
            Ok(())
        }).unwrap();
        assert_eq!(stages, [FrontendStage::Dependencies, FrontendStage::Build]);
        assert_eq!(fs::read_to_string(&record).unwrap(), "new");
        for file in ["package.json", "package-lock.json", "source.ts"] { assert_eq!(fs::read_to_string(frontend.join(file)).unwrap(), "keep source"); }
        assert_eq!(fs::read_to_string(frontend.join("node_modules/stale")).unwrap(), "old dependencies");
        frontend_build_steps(&dist, &record, "new", false, &AtomicBool::new(false), |_| panic!("matching build must not run npm or Python")).unwrap();
    }

    #[test]
    fn frontend_failed_ci_stops_before_build_and_invalidates_old_success() {
        let temp = tempfile::tempdir().unwrap();
        let dist = temp.path().join("dist");
        let record = temp.path().join("record");
        fs::create_dir(&dist).unwrap();
        fs::write(dist.join("index.html"), "old output").unwrap();
        fs::write(&record, "old").unwrap();
        let mut stages = Vec::new();
        let result = frontend_build_steps(&dist, &record, "new", false, &AtomicBool::new(false), |stage| {
            stages.push(stage);
            bail!("ci fixture failed")
        });
        assert!(result.unwrap_err().to_string().contains("ci fixture failed"));
        assert_eq!(stages, [FrontendStage::Dependencies]);
        assert!(!record.exists());
        assert!(!reuse_frontend_build(false, &dist.join("index.html"), &record, "old"));
    }

    #[test]
    fn frontend_partial_index_after_failed_rebuild_is_not_reused() {
        let temp = tempfile::tempdir().unwrap();
        let dist = temp.path().join("dist");
        let record = temp.path().join("record");
        // 旧指纹匹配，但 index 丢失；失败构建可能留下一个不完整的新 index。
        fs::write(&record, "same").unwrap();
        assert!(frontend_build_steps(&dist, &record, "same", false, &AtomicBool::new(false), |stage| {
            if stage == FrontendStage::Build {
                fs::create_dir(&dist)?;
                fs::write(dist.join("index.html"), "partial")?;
                bail!("build fixture failed");
            }
            Ok(())
        }).is_err());
        assert!(dist.join("index.html").is_file());
        assert!(!record.exists());
        let mut stages = Vec::new();
        frontend_build_steps(&dist, &record, "same", false, &AtomicBool::new(false), |stage| {
            stages.push(stage);
            if stage == FrontendStage::Build { fs::write(dist.join("index.html"), "complete")?; }
            Ok(())
        }).unwrap();
        assert_eq!(stages, [FrontendStage::Dependencies, FrontendStage::Build]);
        assert!(reuse_frontend_build(false, &dist.join("index.html"), &record, "same"));
    }

    #[test]
    fn frontend_missing_output_and_cancellation_do_not_record_success() {
        let temp = tempfile::tempdir().unwrap();
        let dist = temp.path().join("dist");
        let record = temp.path().join("record");
        assert!(frontend_build_steps(&dist, &record, "new", false, &AtomicBool::new(false), |_| Ok(())).is_err());
        assert!(!record.exists());
        let cancel = AtomicBool::new(false);
        let mut stages = Vec::new();
        assert!(frontend_build_steps(&dist, &record, "new", false, &cancel, |stage| {
            stages.push(stage);
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }).is_err());
        assert_eq!(stages, [FrontendStage::Dependencies]);
        assert!(!record.exists());
    }

    #[test]
    fn forced_frontend_rebuild_removes_only_generated_output_before_install() {
        let temp = tempfile::tempdir().unwrap();
        let dist = temp.path().join("frontend/dist");
        let record = temp.path().join("record");
        fs::create_dir_all(&dist).unwrap();
        fs::write(&record, "same").unwrap();
        fs::write(dist.join("index.html"), "old").unwrap();
        fs::write(temp.path().join("frontend/source.ts"), "keep").unwrap();
        assert!(frontend_build_steps(&dist, &record, "same", true, &AtomicBool::new(false), |_| {
            assert!(!dist.exists());
            assert!(!record.exists());
            bail!("stop after invalidation")
        }).is_err());
        assert_eq!(fs::read_to_string(temp.path().join("frontend/source.ts")).unwrap(), "keep");
    }

    #[test]
    fn frontend_fingerprint_tracks_build_inputs_but_not_generated_artifacts() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("frontend/src")).unwrap();
        fs::write(temp.path().join("frontend/src/main.ts"), "source").unwrap();
        let original = frontend_fingerprint(temp.path()).unwrap();
        fs::write(temp.path().join("frontend/tsconfig.app.tsbuildinfo"), "generated cache").unwrap();
        fs::create_dir_all(temp.path().join("frontend/dist")).unwrap();
        fs::write(temp.path().join("frontend/dist/index.html"), "generated HTML").unwrap();
        assert_eq!(frontend_fingerprint(temp.path()).unwrap(), original);
        fs::write(temp.path().join("frontend/vite.config.ts"), "changed input").unwrap();
        assert_ne!(frontend_fingerprint(temp.path()).unwrap(), original);
    }

    #[test]
    #[ignore = "builds only an explicitly prepared isolated frontend snapshot"]
    fn real_frontend_pipeline_on_isolated_snapshot() {
        let root = PathBuf::from(env::var_os("AZURPILOT_FRONTEND_TEST_ROOT").expect("isolated snapshot root"));
        let private = PathBuf::from(env::var_os("AZURPILOT_FRONTEND_TEST_PRIVATE").expect("isolated private directory"));
        let tools = PathBuf::from(env::var_os("AZURPILOT_FRONTEND_TEST_TOOLS").expect("isolated tools directory"));
        let python = PathBuf::from(env::var_os("AZURPILOT_FRONTEND_TEST_PYTHON").expect("test Python"));
        assert!(root.is_absolute() && private.is_absolute() && tools.is_absolute());
        assert!(root.join(".launcher-isolated-frontend-test").is_file(), "refuse a repository not explicitly marked as a test snapshot");
        let file = fs::File::create(private.with_extension("log")).unwrap();
        let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(Mutex::new(file)).finish();
        let _trace = tracing::subscriber::set_default(subscriber);
        let sources = Preferences::default();
        let mut progress = |_| {};
        build_frontend_at(&root, &private, &tools, &python, &sources, Arc::new(AtomicBool::new(false)), &mut progress, false).unwrap();
        let record = private.join("frontend-fingerprint.txt");
        let completed_record = fs::metadata(&record).unwrap().modified().unwrap();
        let completed_index = fs::metadata(root.join("frontend/dist/index.html")).unwrap().modified().unwrap();
        // 第二次必须在环境选择与 npm/Python 子进程之前直接复用。
        build_frontend_at(&root, &private, Path::new("unavailable tools"), Path::new("unavailable Python"), &sources, Arc::new(AtomicBool::new(false)), &mut progress, false).unwrap();
        assert_eq!(fs::metadata(record).unwrap().modified().unwrap(), completed_record);
        assert_eq!(fs::metadata(root.join("frontend/dist/index.html")).unwrap().modified().unwrap(), completed_index);
    }

    #[test]
    fn normal_requirements_keep_project_versions() {
        assert_eq!(compatible_requirements("numpy==2.0\nrequests==2.32",false,false),"numpy==2.0\nrequests==2.32\n");
    }
}
