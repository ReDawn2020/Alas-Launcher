"""Headless Alas/ReDawnUI bootstrap for a locked Python 3.14 uv project.

Generated environments and frontend output live under /data/state. Backend
source, origin, dependency files and emulator/scheduler modules are not patched.
"""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.parse
import urllib.request


HERE = Path(__file__).resolve().parent
UV = Path("/usr/local/bin/uv")
PROJECT_FILES = ("pyproject.toml", "uv.lock", "uv.toml", ".python-version")


class BootstrapError(RuntimeError):
    pass


def log(message):
    print("[alas-docker] " + message, flush=True)


def boolean(value):
    value = value.strip().lower()
    if value in ("1", "true", "yes", "on"):
        return True
    if value in ("0", "false", "no", "off"):
        return False
    raise BootstrapError("布尔设置只接受 true/false 或 1/0")


def git(root, *args):
    try:
        return subprocess.run(
            ["git", "-c", "core.hooksPath=", "-C", str(root)] + list(args),
            env=dict(os.environ, GIT_TERMINAL_PROMPT="0", GCM_INTERACTIVE="never"),
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            timeout=300,
        )
    except (OSError, subprocess.TimeoutExpired):
        # Git output can contain credentials; do not echo the command or stderr.
        raise BootstrapError("Git 执行失败或超时；现有代码已保留") from None


def git_output(root, *args):
    result = git(root, *args)
    if result.returncode:
        raise BootstrapError("无法读取或更新 Git 状态；现有文件已保留")
    return result.stdout


def git_text(root, *args):
    return git_output(root, *args).decode("utf-8", "replace").strip()


def git_paths(root, *args):
    # NUL separation preserves filenames containing tabs, newlines or non-UTF-8 bytes.
    return set(filter(None, git_output(root, *args).split(b"\0")))


def check_untracked_paths(root, target_paths):
    # Do not add --exclude-standard: ignored files need the same protection.
    untracked = git_paths(root, "ls-files", "--others", "-z")
    ignore_case = git(root, "config", "--bool", "core.ignorecase").stdout.strip() == b"true"

    def key(path):
        path = path.rstrip(b"/")
        return os.fsencode(os.fsdecode(path).casefold()) if ignore_case else path

    target = {key(path) for path in target_paths}
    parents = set()
    for path in target:
        parts = path.split(b"/")
        parents.update(b"/".join(parts[:index]) for index in range(1, len(parts)))
    for path in sorted(untracked):
        candidate = key(path)
        parts = candidate.split(b"/")
        if (candidate in target or candidate in parents
                or any(b"/".join(parts[:index]) in target for index in range(1, len(parts)))):
            raise BootstrapError("未跟踪或忽略路径与所选分支冲突：" + repr(os.fsdecode(path))
                                 + "；现有工作区未改动，请先备份并移开冲突路径")
    return untracked


def validate_selection(url, branch):
    if not url or url.startswith("-") or len(url) > 4096 or any(ord(c) < 32 for c in url):
        raise BootstrapError("请在 .env 中填写 ALAS_REPO_URL")
    if "://" in url:
        try:
            parsed = urllib.parse.urlsplit(url)
        except ValueError:
            raise BootstrapError("仓库地址格式无效") from None
        if parsed.scheme not in ("https", "http", "ssh", "file", "git"):
            raise BootstrapError("不支持此仓库地址协议")
        if parsed.query or parsed.fragment:
            raise BootstrapError("仓库地址不能带查询参数或片段")
        if parsed.password or (parsed.scheme in ("http", "https") and parsed.username):
            raise BootstrapError("请通过 Git 凭据或 SSH 认证，不要把密码/令牌写进仓库 URL")
        if parsed.scheme != "file" and not parsed.hostname:
            raise BootstrapError("仓库地址缺少主机名")
    elif not Path(url).is_absolute() and not re.fullmatch(r"[^\s/:]+(?::)[^\s]+", url):
        raise BootstrapError("请填写完整 Git URL 或 SSH 地址")
    if "::" in url and "://" not in url:
        raise BootstrapError("不支持 Git remote helper 地址")
    if not branch or branch.startswith("-") or len(branch) > 240:
        raise BootstrapError("请填写 ALAS_REPO_BRANCH")
    result = subprocess.run(["git", "check-ref-format", "refs/heads/" + branch],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if result.returncode:
        raise BootstrapError("Git 分支名称无效")


def update_repository(root, state, url, branch, auto_update=True):
    """Fetch and align tracked files; never clean or overwrite untracked paths."""
    root, state = Path(root), Path(state)
    state.mkdir(parents=True, exist_ok=True)
    root.parent.mkdir(parents=True, exist_ok=True)
    if not root.exists() or not any(root.iterdir()):
        validate_selection(url, branch)
        with tempfile.TemporaryDirectory(prefix="clone-", dir=str(state)) as temporary:
            staged = Path(temporary) / "repository"
            result = git(state, "clone", "--single-branch", "--branch", branch, "--", url, str(staged))
            if result.returncode or not (staged / "gui.py").is_file():
                raise BootstrapError("克隆失败或所选分支没有 gui.py；请检查仓库、分支和认证")
            if root.exists():
                # Only remove an empty destination; never overwrite user files.
                root.rmdir()
            staged.rename(root)
        return "cloned"
    if not auto_update:
        return "disabled"
    if not (root / ".git").exists():
        return "not-git"
    attached = git(root, "symbolic-ref", "--quiet", "--short", "HEAD")
    current = attached.stdout.decode("utf-8", "replace").strip() if attached.returncode == 0 else ""
    if not url:
        url = git_text(root, "remote", "get-url", "origin")
    if not branch:
        branch = current
    validate_selection(url, branch)
    initial = git_text(root, "rev-parse", "HEAD")
    status_args = ("status", "--porcelain=v1", "--untracked-files=all", "--ignored=matching", "-z")
    status = git_output(root, *status_args)
    diff_args = ("diff", "--binary", "--no-ext-diff", "--no-textconv", "HEAD", "--")
    tracked_changes = git_output(root, *diff_args)
    try:
        fetched = git(root, "-c", "fetch.recurseSubmodules=false", "fetch", "--no-tags",
                      "--no-recurse-submodules", "--", url, branch)
    except BootstrapError:
        return "offline"
    if fetched.returncode:
        return "offline"
    target = git_text(root, "rev-parse", "FETCH_HEAD")
    target_paths = git_paths(root, "ls-tree", "-r", "--name-only", "-z", "FETCH_HEAD")
    gui_entry = git_output(root, "ls-tree", "-z", "FETCH_HEAD", "--", "gui.py")
    if b"gui.py" not in target_paths or gui_entry.split(b" ", 1)[0] not in (b"100644", b"100755"):
        raise BootstrapError("所选分支没有可用的 gui.py；现有工作区未改动")
    untracked = check_untracked_paths(root, target_paths)
    # A fetch can take minutes. Refuse to discard edits made while it was running.
    latest_branch = git(root, "symbolic-ref", "--quiet", "--short", "HEAD")
    latest = latest_branch.stdout.decode("utf-8", "replace").strip() if latest_branch.returncode == 0 else ""
    if (git_text(root, "rev-parse", "HEAD") != initial or latest != current
            or git_output(root, *status_args) != status
            or git_output(root, *diff_args) != tracked_changes
            or git_paths(root, "ls-files", "--others", "-z") != untracked):
        raise BootstrapError("更新期间工作区发生变化；未强制对齐，请停止外部修改后重试")
    # Match deploy.git without changing origin or removing user-owned files.
    git_text(root, "checkout", "-f", "-B", branch, "FETCH_HEAD")
    return "current" if initial == target and current == branch else "updated"


def run(command, cwd=None, env=None):
    result = subprocess.run(command, cwd=str(cwd) if cwd else None, env=env,
                            stdin=subprocess.DEVNULL)
    if result.returncode:
        raise BootstrapError("环境或前端构建失败；请查看上方输出，修正后重新启动，现有数据已保留")


def fingerprint(paths, root):
    digest = hashlib.sha256()
    for path in sorted(paths):
        if path.is_file():
            digest.update(path.relative_to(root).as_posix().encode())
            digest.update(b"\0")
            digest.update(path.read_bytes())
    return digest.hexdigest()


def frontend_fingerprint(root):
    frontend = root / "frontend"
    paths = []
    for directory, directories, filenames in os.walk(str(frontend)):
        directories[:] = sorted(name for name in directories if name not in ("node_modules", "dist", ".git", ".cache"))
        paths.extend(Path(directory) / name for name in filenames if not name.endswith(".tsbuildinfo"))
    return fingerprint(paths, root)


def atomic_text(path, content):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=str(path.parent), delete=False) as temporary:
        temporary.write(content)
        temporary.flush()
        os.fsync(temporary.fileno())
        source = Path(temporary.name)
    try:
        os.replace(str(source), str(path))
    finally:
        if source.exists():
            source.unlink()


def runtime_fingerprint(root):
    root = Path(root)
    if not all((root / name).is_file() for name in PROJECT_FILES[:2]):
        raise BootstrapError("此镜像需要新版后端的 pyproject.toml 和 uv.lock；旧源码已保留，请先安全更新后端")
    digest = hashlib.sha256()
    for name in PROJECT_FILES:
        path = root / name
        digest.update(name.encode() + b"\0")
        if path.is_file():
            content = path.read_bytes()
            digest.update(b"1" + len(content).to_bytes(8, "big") + content)
        else:
            digest.update(b"0")
    for name in ("runtime.json", "container.py", "probe_runtime.py"):
        digest.update(name.encode() + b"\0" + (HERE / name).read_bytes())
    for value in (Path(sys.executable).resolve().as_posix(), sys.version, platform.machine()):
        digest.update(b"\0" + value.encode())
    return digest.hexdigest()


def uv_environment(environment):
    clean = {name: value for name, value in os.environ.items()
             if not name.upper().startswith("UV_") and name.upper() not in
             ("PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV", "CONDA_PREFIX", "CONDA_DEFAULT_ENV")}
    clean.update(UV_PROJECT_ENVIRONMENT=str(environment),
                 UV_CACHE_DIR=str(environment.parents[2] / "cache" / "uv"),
                 UV_PYTHON_DOWNLOADS="never", UV_PYTHON_INSTALL_BIN="0",
                 UV_PYTHON_INSTALL_REGISTRY="0", UV_LINK_MODE="copy",
                 UV_HTTP_TIMEOUT="60", UV_HTTP_RETRIES="2")
    return clean


def prepare_runtime(root, state):
    environment = state / "runtimes" / ("uv-" + runtime_fingerprint(root)[:24])
    python = environment / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    marker = environment / ".ready"
    if marker.exists():
        marker.unlink()
    log("按 uv.lock 同步隔离 Python 环境；保留旧环境和后端依赖文件")
    run([str(UV), "sync", "--locked", "--no-dev", "--no-default-groups",
         "--no-install-project", "--no-install-workspace", "--no-python-downloads",
         "--python", sys.executable, "--project", str(root)], cwd=root,
        env=uv_environment(environment))
    if not python.is_file():
        raise BootstrapError("uv 同步后未找到私有解释器；请查看 Python 版本范围及构建日志")
    # Always probe: a cached .ready must not hide missing packages or new models.
    run([str(python), "-B", str(HERE / "probe_runtime.py")], cwd=root,
        env=child_environment(python))
    atomic_text(marker, "ready\n")
    return python


def child_environment(python):
    environment = uv_environment(python.parent.parent)
    environment["PATH"] = str(python.parent) + os.pathsep + environment.get("PATH", "")
    environment["VIRTUAL_ENV"] = str(python.parent.parent)
    environment["ALAS_PYTHON"] = str(python)
    environment["ALAS_UV"] = str(UV)
    return environment


def prepare_frontend(root, state, python):
    current = frontend_fingerprint(root)
    build = state / "frontends" / current
    source = build / "source"
    dist = source / "dist"
    marker = build / ".ready"
    if marker.is_file() and (dist / "index.html").is_file():
        return dist
    if marker.exists():
        marker.unlink()
    if not (root / "frontend" / "package-lock.json").is_file():
        raise BootstrapError("所选仓库缺少 ReDawnUI frontend/package-lock.json")
    log("在私有目录构建 ReDawnUI，不改写后端仓库的已跟踪前端产物")
    # Merge on retry, keeping npm's cached tree. The source hash selects a new
    # directory for additions/removals, so old files cannot leak across versions.
    shutil.copytree(root / "frontend", source, dirs_exist_ok=True,
                    ignore=shutil.ignore_patterns("node_modules", "dist", ".git", ".cache", "*.tsbuildinfo"))
    # tsc also checks the OCR and translation tests, which import ../module/config JSON.
    # Keep the repository layout in the private build without copying the Python tree.
    config = root / "module" / "config"
    for schema in [config / "argument" / "args.json", *(config / "i18n").glob("*.json")]:
        if schema.is_file():
            target = build / schema.relative_to(root)
            if not target.resolve().is_relative_to(build.resolve()):
                continue  # Older board builds already link module to the live repository.
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(schema, target)
    environment = child_environment(python)
    run(["npm", "ci", "--include=dev", "--no-audit", "--no-fund"], source, environment)
    run(["npm", "run", "build"], source, environment)
    if not (dist / "index.html").is_file():
        raise BootstrapError("前端构建没有生成 dist/index.html")
    atomic_text(marker, "ready\n")
    return dist


@contextlib.contextmanager
def data_lock(state):
    import fcntl
    state.mkdir(parents=True, exist_ok=True)
    with (state / "container.lock").open("a") as handle:
        try:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise BootstrapError("另一个容器正在使用同一数据卷；每个实例必须使用独立数据卷") from None
        # Keep the lock across exec into headless.py, not only during installation.
        os.set_inheritable(handle.fileno(), True)
        yield


def healthcheck():
    try:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open("http://127.0.0.1:22267/healthz", timeout=4) as response:
            return 0 if response.status == 200 and json.load(response).get("ok") is True else 1
    except (OSError, ValueError):
        return 1


def main(arguments=None):
    arguments = list(sys.argv[1:] if arguments is None else arguments)
    if arguments == ["healthcheck"]:
        return healthcheck()
    data = Path(os.environ.get("ALAS_DATA_DIR", "/data")).resolve()
    root, state = data / "repository", data / "state"
    try:
        with data_lock(state):
            Path.home().mkdir(parents=True, exist_ok=True)
            outcome = update_repository(root, state, os.environ.get("ALAS_REPO_URL", "").strip(),
                                        os.environ.get("ALAS_REPO_BRANCH", "").strip(),
                                        boolean(os.environ.get("ALAS_AUTO_UPDATE", "true")))
            messages = {"cloned": "仓库首次克隆完成", "updated": "仓库跟踪文件已对齐到所选分支",
                        "current": "仓库已对齐到所选分支的最新提交", "disabled": "启动更新已关闭",
                        "not-git": "使用已有非 Git 源码，不自动更新", "offline": "远端暂不可用，继续使用已有代码"}
            log(messages[outcome])
            if not (root / "gui.py").is_file():
                raise BootstrapError("当前目录没有 gui.py")
            python = prepare_runtime(root, state)
            frontend = prepare_frontend(root, state, python)
            command = [str(python), "-u", str(HERE / "headless.py")]
            password = os.environ.get("ALAS_WEBUI_PASSWORD", "")
            password_file = os.environ.get("ALAS_WEBUI_PASSWORD_FILE", "")
            if password_file:
                password = Path(password_file).read_text(encoding="utf-8").rstrip("\r\n")
            command.extend(arguments)
            environment = child_environment(python)
            environment["ALAS_FRONTEND_DIR"] = str(frontend)
            environment.pop("ALAS_WEBUI_PASSWORD", None)
            environment.pop("ALAS_WEBUI_PASSWORD_FILE", None)
            if password:
                environment["ALAS_WEBUI_PASSWORD"] = password
            os.chdir(str(root))
            log("准备完成，启动 ReDawnUI，容器端口 22267")
            os.execve(str(python), command, environment)
    except (BootstrapError, OSError) as exc:
        # OSError filenames may include private paths; no Git output is included.
        log(str(exc) if isinstance(exc, BootstrapError) else "文件或进程操作失败，请检查数据卷权限和剩余空间")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
