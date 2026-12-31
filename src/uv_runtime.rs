//! 锁定的 uv 引导与项目环境；不写入脚本仓库或旧 toolkit。
use anyhow::{anyhow, bail, Context, Result};
use crate::{components, launcher::ensure_not_cancelled, sources::{Preferences, PythonSource}};
use sha2::{Digest, Sha256};
use std::{env, fs::{self, File}, io::{Read, Write}, path::{Path, PathBuf}, process::{Command, Stdio}, sync::{atomic::AtomicBool, Arc}};
use tracing::info;

const UV_VERSION: &str = "0.13.5";
const MAX_UV_BINARY: u64 = 100 * 1024 * 1024;

struct UvPackage {
    path: &'static str,
    digest: &'static str,
}

// 固定版本的官方 PyPI wheel 及 SHA-256：https://pypi.org/pypi/uv/0.13.5/json 。
// wheel 是 ZIP，直接解出独立 uv 二进制即可引导，无需已有 Python 或安装脚本。
fn package(os: &str, arch: &str) -> Result<UvPackage> {
    let (path, digest) = match (os, arch) {
        ("windows", "x86_64") => ("32/ea/771744a784b16aa21d195cb5d5d5a2878d72fa00fc26f11ea3f9646994fe/uv-0.13.5-py3-none-win_amd64.whl", "1fb29fc46ba12033e2ef95a95ac79d649e71bbb1358419bbbcbd19d86026ef2f"),
        ("windows", "aarch64") => ("52/67/1f31243f75ece410f2db1afdfc9a9f9722fdee2385e4a347c3ca1dee6d13/uv-0.13.5-py3-none-win_arm64.whl", "0548460d46c8667488b1f089e936f29f0edfb1cc753f9152ffbd8bc84a46aa20"),
        ("macos", "x86_64") => ("e3/2a/dcae794203261e49564bb9ff7c4b64a093f69ac73476cc8ce54c1deed3a1/uv-0.13.5-py3-none-macosx_10_12_x86_64.whl", "337a14829bb499e114989df4f908f134ff37f1fb6c33497541cfb05b28080e39"),
        ("macos", "aarch64") => ("d2/26/9ac45211123244ea68be852775093af487a64debc13621a2de239f8ebe73/uv-0.13.5-py3-none-macosx_11_0_arm64.whl", "a42c85fa8156e1e5e2cecdbc77bb818ea1dcf5f78b8e2a8f84c7fe4f16f0702e"),
        ("linux", "x86_64") => ("3a/ad/3c2a81d66d1839063662e5b6c0002ec31f8ee987dbc5295747627ca6160a/uv-0.13.5-py3-none-manylinux_2_17_x86_64.manylinux2014_x86_64.whl", "fa8d26e08e34c29c0c4e820cf3181757086d547240b4f4d31ff1d8bd810ca946"),
        ("linux", "aarch64") => ("e8/2e/5bf9acf9d11fb790420e258a875e13bba36bc890858350642aca185efe0e/uv-0.13.5-py3-none-manylinux_2_17_aarch64.manylinux2014_aarch64.musllinux_1_1_aarch64.whl", "2386c2dc9b59fc1d39b1c500e4319d71d3268232eb3b38e29cd6775d6269e8d4"),
        _ => bail!(rust_i18n::t!("uv_runtime.unsupported_arch").to_string()),
    };
    Ok(UvPackage { path, digest })
}

fn package_urls(package: &UvPackage, sources: &Preferences) -> Vec<String> {
    let index = sources.pypi_source.index(sources.download_source);
    let base = index.strip_suffix("simple/").unwrap_or("https://pypi.org/");
    let primary = if base == "https://pypi.org/" { "https://files.pythonhosted.org/" } else { base };
    let mut urls = vec![format!("{primary}packages/{}", package.path)];
    let official = format!("https://files.pythonhosted.org/packages/{}", package.path);
    if urls[0] != official { urls.push(official); }
    urls
}

fn extract_binary(archive: &Path, output: &Path, cancel: &AtomicBool) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    let entry = format!("uv-{UV_VERSION}.data/scripts/{}", if cfg!(windows) { "uv.exe" } else { "uv" });
    let mut binary = zip.by_name(&entry).context(rust_i18n::t!("uv_runtime.archive_invalid").to_string())?;
    if binary.is_dir() || binary.size() == 0 || binary.size() > MAX_UV_BINARY
        || binary.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
        bail!(rust_i18n::t!("uv_runtime.archive_invalid").to_string());
    }
    let mut target = File::create(output)?;
    let mut copied = 0;
    let mut bytes = [0u8; 64 * 1024];
    loop {
        ensure_not_cancelled(cancel)?;
        let count = binary.read(&mut bytes)?;
        if count == 0 { break; }
        copied += count as u64;
        if copied > MAX_UV_BINARY { bail!(rust_i18n::t!("uv_runtime.archive_invalid").to_string()); }
        target.write_all(&bytes[..count])?;
    }
    if copied != binary.size() { bail!(rust_i18n::t!("uv_runtime.archive_invalid").to_string()); }
    target.sync_all()?;
    components::set_executable(output)
}

fn ensure_uv(sources: &Preferences, cancel: Arc<AtomicBool>, offline: bool) -> Result<PathBuf> {
    ensure_not_cancelled(&cancel)?;
    let package = package(env::consts::OS, env::consts::ARCH)?;
    let root = components::secure_target(&components::tools_dir(), &format!("tools/uv/{UV_VERSION}"))?;
    fs::create_dir_all(&root)?;
    let target = components::secure_target(&root, if cfg!(windows) { "uv.exe" } else { "uv" })?;
    // 保留已校验的 wheel 作为摘要锚点。每次复用前同时检查包摘要和程序内容，
    // 不接受 PATH/UV 中版本不明的程序，也不信任可被单独改写的本地安装记录。
    let archive = components::secure_target(&root, "uv.whl")?;
    let valid_archive = archive.is_file()
        && format!("{:x}", Sha256::digest(fs::read(&archive)?)) == package.digest;
    if !valid_archive && offline { bail!(rust_i18n::t!("launcher.offline_incomplete").to_string()); }
    if !valid_archive {
        let mut downloaded = false;
        for url in package_urls(&package, sources) {
            ensure_not_cancelled(&cancel)?;
            let temporary = tempfile::NamedTempFile::new_in(&root)?;
            if components::download_file(&url, Some(package.digest), temporary.path(), cancel.clone(), sources.normalized_proxy().as_deref()).is_ok() {
                temporary.persist(&archive).map_err(|error| error.error)?;
                downloaded = true;
                break;
            }
            ensure_not_cancelled(&cancel)?;
        }
        if !downloaded { bail!(rust_i18n::t!("uv_runtime.download_failed").to_string()); }
    }
    // 经固定摘要的 0.13.5 wheel 解出的 Windows x64 文件。命中时免解压、写盘和二次读取。
    if cfg!(all(windows, target_arch = "x86_64")) && UV_VERSION == "0.13.5"
        && target.is_file() && target.metadata()?.len() == 31_899_952
        && format!("{:x}", Sha256::digest(fs::read(&target)?)) == "f45d1cb9d9140ca6d3f4005fdfc0ebeccf849fd04d1dc85804155cb923f1597b" {
        return Ok(target);
    }
    let temporary = tempfile::NamedTempFile::new_in(&root)?;
    extract_binary(&archive, temporary.path(), &cancel)?;
    if !target.is_file() || Sha256::digest(fs::read(&target)?) != Sha256::digest(fs::read(temporary.path())?) {
        temporary.persist(&target).map_err(|error| error.error)?;
        info!("Installed a verified private uv {UV_VERSION}");
    }
    Ok(target)
}

pub(crate) fn is_project(root: &Path) -> bool {
    root.join("pyproject.toml").is_file() && root.join("uv.lock").is_file()
}

pub(crate) fn fingerprint(root: &Path) -> String {
    let mut digest = Sha256::new();
    // 文件名和长度定界，避免不同文件内容拼接后恰好相同；解释器请求也属于环境契约。
    for name in ["pyproject.toml", "uv.lock", "uv.toml", ".python-version"] {
        digest.update(name.as_bytes());
        match fs::read(root.join(name)) {
            Ok(bytes) => { digest.update([1]); digest.update((bytes.len() as u64).to_le_bytes()); digest.update(bytes); }
            Err(_) => digest.update([0]),
        }
    }
    format!("{:x}", digest.finalize())
}

pub(crate) fn environment(private: &Path, fingerprint: &str) -> PathBuf {
    private.join(format!("uv-{}", &fingerprint[..20]))
}

pub(crate) fn python(environment: &Path) -> PathBuf {
    environment.join(if cfg!(windows) { "Scripts/python.exe" } else { "bin/python" })
}

fn python_mirrors(sources: &Preferences) -> Vec<Option<&'static str>> {
    let primary = match sources.python_source {
        PythonSource::Auto if sources.download_source.prefer_cnb() => PythonSource::Npmmirror.mirror(),
        other => other.mirror(),
    };
    if primary.is_some() { vec![primary, None] } else { vec![None] }
}

fn isolate_uv_environment(command: &mut Command) {
    // Windows 的环境键不区分大小写；同时清理父进程和已配置命令中的覆盖项。
    let mut keys = env::vars_os().map(|(key, _)| key).collect::<Vec<_>>();
    keys.extend(command.get_envs().map(|(key, _)| key.to_owned()));
    for key in keys {
        if key.to_string_lossy().to_ascii_uppercase().starts_with("UV_") { command.env_remove(key); }
    }
    command.env("UV_PYTHON_INSTALL_BIN", "0").env("UV_PYTHON_INSTALL_REGISTRY", "0")
        .env("UV_PYTHON_DOWNLOADS", "automatic").env("UV_LINK_MODE", "copy")
        .env("UV_HTTP_TIMEOUT", "60").env("UV_HTTP_RETRIES", "2");
}

fn sync_command(uv: &Path, root: &Path, environment: &Path, tools: &Path,
    sources: &Preferences, mirror: Option<&str>, preferred_python: Option<&Path>) -> Command {
    let mut command = Command::new(uv);
    // sync 自身负责 PEP 440 requires-python 的完整范围检查，不能用 major.minor 探针替代。
    command.args(["sync", "--locked", "--no-dev", "--no-default-groups", "--no-install-project", "--no-install-workspace", "--no-progress", "--color", "never", "--project"])
        .arg(root).current_dir(root);
    for key in ["PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV", "CONDA_PREFIX", "CONDA_DEFAULT_ENV"] { command.env_remove(key); }
    // 外部 UV_* 不能把 locked sync 改成 frozen、active 或写到系统/用户环境。
    // 项目配置和索引凭据仍由 uv 读取，不用未支持的环境变量假装禁用系统配置。
    isolate_uv_environment(&mut command);
    command.env("UV_PROJECT_ENVIRONMENT", environment)
        .env("UV_PYTHON_INSTALL_DIR", tools.join("tools/python"))
        .env("UV_CACHE_DIR", tools.join("tools/uv-cache"))
        .env("PYTHONNOUSERSITE", "1").env("PYTHONDONTWRITEBYTECODE", "1").env("PYTHONUTF8", "1");
    if let Some(python) = preferred_python { command.arg("--python").arg(python); }
    else { command.arg("--managed-python"); }
    if let Some(mirror) = mirror { command.env("UV_PYTHON_INSTALL_MIRROR", mirror); }
    // 锁文件中的索引和下载摘要属于项目契约。不能通过 --index-url 改写，
    // 否则 --locked 将要求重新生成锁文件；运行时联网仍应用启动器的代理。
    crate::setup::apply_proxy_env(&mut command, sources);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    command
}

pub(crate) fn configure_python_child(command: &mut Command, environment: &Path) {
    let tools = components::tools_dir();
    isolate_uv_environment(command);
    command.env("UV_PROJECT_ENVIRONMENT", environment)
        .env("UV_PYTHON_INSTALL_DIR", tools.join("tools/python"))
        .env("UV_CACHE_DIR", tools.join("tools/uv-cache"))
        .env("ALAS_UV", tools.join(format!("tools/uv/{UV_VERSION}/{}", if cfg!(windows) { "uv.exe" } else { "uv" })));
}

fn base_home_exists(environment: &Path) -> Result<bool> {
    let config = match fs::read_to_string(environment.join("pyvenv.cfg")) {
        Ok(config) => config,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let home = config.lines().filter_map(|line| line.split_once('='))
        .find_map(|(key, value)| (key.trim() == "home").then(|| PathBuf::from(value.trim())));
    // 固定 uv 写入绝对 home；不能按启动器的工作目录猜测相对值。
    let Some(home) = home.filter(|home| home.is_absolute()) else { return Ok(false); };
    match fs::metadata(home) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// uv 在发现失效环境时可能直接移除并重建；先保留原目录，失败和取消也能找回。
/// Windows 的 uv trampoline 还可能内嵌基础解释器路径，不能仅改 pyvenv.cfg。
fn preserve_unusable_environment(private: &Path, name: &str, cancel: &AtomicBool, force: bool) -> Result<Option<PathBuf>> {
    ensure_not_cancelled(cancel)?;
    let environment = components::secure_target(private, name)?;
    match fs::metadata(&environment) {
        Ok(_) => {},
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let executable = python(&environment);
    let executable_exists = if !force && base_home_exists(&environment)? {
        match fs::metadata(&executable) {
            Ok(metadata) => metadata.is_file(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        }
    } else { false };
    if executable_exists {
        let mut probe = Command::new(&executable);
        probe.args(["-I", "-B", "-c", "import os,sys; raise SystemExit(sys.prefix == sys.base_prefix or not os.path.isfile(sys._base_executable) or not os.path.samefile(sys.prefix, sys.argv[1]))"])
            .arg(&environment);
        for key in ["PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV", "CONDA_PREFIX", "CONDA_DEFAULT_ENV"] { probe.env_remove(key); }
        // 无法创建进程（如权限不足）应原样报错；只有实际启动失败或超时才归档。
        if crate::setup::capture(&mut probe, cancel, std::time::Duration::from_secs(10))?.is_some() {
            return Ok(None);
        }
    }
    ensure_not_cancelled(cancel)?;
    let backup = components::secure_target(private, &format!("{name}-backup-{}", chrono::Local::now().format("%Y%m%d%H%M%S%f")))?;
    fs::rename(&environment, &backup)?;
    info!(forced = force, "Preserved a private uv environment before rebuilding it");
    Ok(Some(backup))
}

pub(crate) fn check_cached(root: &Path, private: &Path, sources: &Preferences, cancel: Arc<AtomicBool>) -> Result<()> {
    let env = environment(private, &fingerprint(root));
    let uv = ensure_uv(sources, cancel.clone(), true)?;
    let mut command = sync_command(&uv, root, &env, &components::tools_dir(), sources, None, Some(&python(&env)));
    command.args(["--offline", "--check", "--no-python-downloads"]);
    if !crate::setup::run_status_command(&mut command, &cancel)?.success() {
        bail!(rust_i18n::t!("launcher.offline_incomplete").to_string());
    }
    Ok(())
}

pub(crate) fn prepare(root: &Path, private: &Path, fingerprint: &str, usage: &crate::environment_cleanup::EnvironmentUse, sources: &Preferences,
    cancel: Arc<AtomicBool>, force: bool) -> Result<PathBuf> {
    let uv = ensure_uv(sources, cancel.clone(), false)?;
    let name = format!("uv-{}", &fingerprint[..20]);
    let environment = components::secure_target(private, &name)?;
    fs::create_dir_all(private)?;
    usage.ensure_modifiable()?;
    let preferred = env::var_os("ALAS_PYTHON").map(PathBuf::from);
    if !force && preferred.is_none() && python(&environment).is_file() && base_home_exists(&environment)? {
        let mut check = sync_command(&uv, root, &environment, &components::tools_dir(), sources, None, Some(&python(&environment)));
        check.args(["--offline", "--check", "--no-python-downloads"]);
        if crate::setup::run_status_command(&mut check, &cancel)?.success() {
            info!("Reusing verified private environment after locked offline check");
            return Ok(python(&environment));
        }
        ensure_not_cancelled(&cancel)?;
    }
    preserve_unusable_environment(private, &name, &cancel, force)?;
    let tools = components::tools_dir();
    // 每次启动都做 locked sync，才能让 uv 拒绝范围外的已有解释器和过期锁文件。
    // 失败或取消留下私有环境与缓存；不删除或修改 toolkit/仓库 .venv。
    for mirror in python_mirrors(sources) {
        ensure_not_cancelled(&cancel)?;
        let mut command = sync_command(&uv, root, &environment, &tools, sources, mirror, preferred.as_deref());
        usage.ensure_modifiable()?;
        if crate::setup::run_status_command(&mut command, &cancel)?.success() {
            let python = python(&environment);
            if !python.is_file() { bail!(rust_i18n::t!("uv_runtime.missing_python").to_string()); }
            return Ok(python);
        }
        ensure_not_cancelled(&cancel)?;
    }
    Err(anyhow!(rust_i18n::t!("uv_runtime.sync_failed").to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_desktop_bootstraps_have_fixed_hashes_and_official_fallbacks() {
        let sources = Preferences::default();
        for os in ["windows", "macos", "linux"] {
            for arch in ["x86_64", "aarch64"] {
                let package = package(os, arch).unwrap();
                assert_eq!(package.digest.len(), 64);
                assert!(package.digest.bytes().all(|b| b.is_ascii_hexdigit()));
                let urls = package_urls(&package, &sources);
                assert!(urls.last().unwrap().starts_with("https://files.pythonhosted.org/packages/"));
                assert!(urls.iter().all(|url| url.ends_with(package.path)));
            }
        }
    }

    #[test]
    fn lock_and_project_changes_select_distinct_private_environments() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("pyproject.toml"), "requires-python='>=3.14.6,<3.14.14'").unwrap();
        assert!(!is_project(temp.path()));
        fs::write(temp.path().join("uv.lock"), "first lock").unwrap();
        assert!(is_project(temp.path()));
        let first = fingerprint(temp.path());
        fs::write(temp.path().join("uv.lock"), "second lock").unwrap();
        let second = fingerprint(temp.path());
        assert_ne!(first, second);
        fs::write(temp.path().join("pyproject.toml"), "requires-python='>=3.14.7,<3.14.14'").unwrap();
        let third = fingerprint(temp.path());
        assert_ne!(second, third);
        assert_ne!(environment(temp.path(), &first), environment(temp.path(), &third));
    }

    #[test]
    fn base_home_check_uses_configured_absolute_directory() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base Python #=copy");
        fs::create_dir(&base).unwrap();
        fs::write(temp.path().join("pyvenv.cfg"), format!("home = {}\nimplementation = CPython\n", base.display())).unwrap();
        assert!(base_home_exists(temp.path()).unwrap());
        fs::write(temp.path().join("pyvenv.cfg"), format!("home = {}\n", base.join("missing").display())).unwrap();
        assert!(!base_home_exists(temp.path()).unwrap());
        fs::write(temp.path().join("pyvenv.cfg"), "home = relative-base\n").unwrap();
        assert!(!base_home_exists(temp.path()).unwrap());
    }

    #[test]
    fn incomplete_private_environment_is_backed_up_without_losing_files() {
        let temp = tempfile::tempdir().unwrap();
        let environment = temp.path().join("uv-incomplete");
        fs::create_dir_all(&environment).unwrap();
        fs::write(environment.join("keep"), "partially installed dependencies").unwrap();
        fs::write(environment.join("pyvenv.cfg"), "home = /missing/python\n").unwrap();
        let backup = preserve_unusable_environment(temp.path(), "uv-incomplete", &AtomicBool::new(false), false).unwrap().unwrap();
        assert!(!environment.exists());
        assert_eq!(fs::read_to_string(backup.join("keep")).unwrap(), "partially installed dependencies");
        assert!(backup.join("pyvenv.cfg").is_file());
        assert!(preserve_unusable_environment(temp.path(), "uv-incomplete", &AtomicBool::new(false), false).unwrap().is_none());
    }

    #[test]
    fn cancelled_environment_check_leaves_original_directory_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let environment = temp.path().join("uv-existing");
        fs::create_dir_all(&environment).unwrap();
        fs::write(environment.join("keep"), "existing environment").unwrap();
        assert!(preserve_unusable_environment(temp.path(), "uv-existing", &AtomicBool::new(true), true).is_err());
        assert_eq!(fs::read_to_string(environment.join("keep")).unwrap(), "existing environment");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    #[ignore = "uses an explicitly supplied uv/Python to test locked sync without downloads"]
    fn real_uv_sync_preserves_project_and_rejects_out_of_range_python() {
        let uv = PathBuf::from(env::var_os("ALAS_UV_TEST_EXE").expect("ALAS_UV_TEST_EXE"));
        let python = PathBuf::from(env::var_os("ALAS_UV_TEST_PYTHON").expect("ALAS_UV_TEST_PYTHON"));
        let temp = match env::var_os("ALAS_UV_TEST_TEMP") {
            Some(parent) => tempfile::tempdir_in(parent),
            None => tempfile::tempdir(),
        }.unwrap();
        let project = temp.path().join("project");
        let private = temp.path().join("private");
        fs::create_dir_all(project.join("toolkit")).unwrap();
        fs::write(project.join("toolkit/keep"), "legacy toolkit").unwrap();
        let mut version = Command::new(&python);
        version.args(["-I", "-B", "-c", "import sys; print('.'.join(map(str, sys.version_info[:3])))"]);
        let output = crate::setup::capture(&mut version, &AtomicBool::new(false), std::time::Duration::from_secs(10)).unwrap().unwrap();
        let version = String::from_utf8(output).unwrap();
        let parts = version.trim().split('.').map(|part| part.parse::<u32>().unwrap()).collect::<Vec<_>>();
        let range = format!(">={}.{}.{},<{}.{}.{}", parts[0], parts[1], parts[2], parts[0], parts[1], parts[2]+1);
        let project_text = format!("[project]\nname='locked-fixture'\nversion='0.1.0'\nrequires-python='{range}'\ndependencies=[]\n[tool.uv]\npackage=false\n");
        fs::write(project.join("pyproject.toml"), &project_text).unwrap();
        let sources = Preferences::default();
        let command = sync_command(&uv, &project, &private, temp.path(), &sources, None, Some(&python));
        let mut lock = Command::new(&uv);
        lock.args(["lock", "--offline", "--python"]).arg(&python).current_dir(&project)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit());
        for (key, value) in command.get_envs() {
            if let Some(value) = value { lock.env(key, value); } else { lock.env_remove(key); }
        }
        assert!(crate::setup::run_status_command(&mut lock, &AtomicBool::new(false)).unwrap().success());
        let locked = fs::read(project.join("uv.lock")).unwrap();
        let mut sync = sync_command(&uv, &project, &private, temp.path(), &sources, None, Some(&python));
        sync.arg("--offline");
        assert!(crate::setup::run_status_command(&mut sync, &AtomicBool::new(false)).unwrap().success());
        assert!(self::python(&private).is_file());
        assert_eq!(fs::read(project.join("uv.lock")).unwrap(), locked);
        assert_eq!(fs::read_to_string(project.join("pyproject.toml")).unwrap(), project_text);
        assert!(!project.join(".venv").exists());
        assert!(preserve_unusable_environment(temp.path(), "private", &AtomicBool::new(false), false).unwrap().is_none());
        fs::write(private.join("keep"), "dependencies before relocation").unwrap();
        let config = private.join("pyvenv.cfg");
        let relocated = fs::read_to_string(&config).unwrap().lines().map(|line| {
            if line.starts_with("home = ") { format!("home = {}", temp.path().join("missing-base-python").display()) }
            else { line.to_owned() }
        }).collect::<Vec<_>>().join("\n") + "\n";
        fs::write(config, &relocated).unwrap();
        let backup = preserve_unusable_environment(temp.path(), "private", &AtomicBool::new(false), false).unwrap().unwrap();
        assert_eq!(fs::read_to_string(backup.join("keep")).unwrap(), "dependencies before relocation");
        assert_eq!(fs::read_to_string(backup.join("pyvenv.cfg")).unwrap(), relocated);
        let mut restored = sync_command(&uv, &project, &private, temp.path(), &sources, None, Some(&python));
        restored.arg("--offline");
        assert!(crate::setup::run_status_command(&mut restored, &AtomicBool::new(false)).unwrap().success());
        assert!(preserve_unusable_environment(temp.path(), "private", &AtomicBool::new(false), false).unwrap().is_none());
        assert_eq!(fs::read(project.join("uv.lock")).unwrap(), locked);
        fs::write(project.join("pyproject.toml"), project_text.replace("0.1.0", "0.2.0")).unwrap();
        let mut stale = sync_command(&uv, &project, &private, temp.path(), &sources, None, Some(&python));
        stale.arg("--offline");
        assert!(!crate::setup::run_status_command(&mut stale, &AtomicBool::new(false)).unwrap().success());
        assert_eq!(fs::read(project.join("uv.lock")).unwrap(), locked);
        fs::write(project.join("pyproject.toml"), &project_text).unwrap();
        fs::write(private.join("keep"), "private environment").unwrap();
        let incompatible = format!(">={}.{}.{},<{}.{}.{}", parts[0], parts[1], parts[2]+1, parts[0], parts[1], parts[2]+2);
        fs::write(project.join("pyproject.toml"), project_text.replace(&range, &incompatible)).unwrap();
        fs::write(project.join("uv.lock"), String::from_utf8(locked).unwrap().replace(&range, &incompatible)).unwrap();
        let mut sync = sync_command(&uv, &project, &private, temp.path(), &sources, None, Some(&python));
        sync.arg("--offline");
        assert!(!crate::setup::run_status_command(&mut sync, &AtomicBool::new(false)).unwrap().success());
        assert_eq!(fs::read_to_string(private.join("keep")).unwrap(), "private environment");
        assert_eq!(fs::read_to_string(project.join("toolkit/keep")).unwrap(), "legacy toolkit");
    }

    #[test]
    fn configured_children_clear_external_uv_overrides() {
        let temp = tempfile::tempdir().unwrap();
        let mut command = Command::new("python");
        for key in ["Uv_Frozen", "uv_offline", "UV_CONFIG_FILE"] { command.env(key, "external"); }
        configure_python_child(&mut command, &temp.path().join("uv-current"));
        let variables = command.get_envs().collect::<std::collections::HashMap<_, _>>();
        for key in ["Uv_Frozen", "uv_offline", "UV_CONFIG_FILE"] {
            assert_eq!(variables.get(std::ffi::OsStr::new(key)), Some(&None));
        }
        assert_eq!(variables.get(std::ffi::OsStr::new("UV_PYTHON_INSTALL_REGISTRY")), Some(&Some(std::ffi::OsStr::new("0"))));
        assert!(variables.get(std::ffi::OsStr::new("UV_PROJECT_ENVIRONMENT")).unwrap().is_some());
    }

    #[test]
    fn sync_is_locked_private_and_leaves_legacy_environment_out() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let private = temp.path().join("private");
        let tools = temp.path().join("tools");
        let sources = Preferences { use_proxy: true, proxy: Some("http://127.0.0.1:10809".into()), ..Preferences::default() };
        let command = sync_command(Path::new("uv"), &project, &private, &tools, &sources, Some("https://mirror.example/"), None);
        let arguments = command.get_args().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>();
        for argument in ["--locked", "--no-dev", "--no-default-groups", "--managed-python"] { assert!(arguments.iter().any(|value| value == argument)); }
        for argument in ["--active", "--frozen", "--upgrade"] { assert!(!arguments.iter().any(|value| value == argument)); }
        let variables = command.get_envs().filter_map(|(key, value)| value.map(|value| (key.to_owned(), value.to_owned()))).collect::<std::collections::HashMap<_, _>>();
        assert_eq!(variables.get(std::ffi::OsStr::new("UV_PROJECT_ENVIRONMENT")), Some(&private.into_os_string()));
        assert_eq!(variables.get(std::ffi::OsStr::new("HTTPS_PROXY")), Some(&"http://127.0.0.1:10809".into()));
        assert_eq!(variables.get(std::ffi::OsStr::new("UV_PYTHON_INSTALL_MIRROR")), Some(&"https://mirror.example/".into()));
    }
}
