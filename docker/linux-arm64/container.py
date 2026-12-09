"""Headless Alas/ReDawnUI container bootstrap. Python 3.7+, stdlib only.

All generated files live under /data. Backend source, origin, requirements and
emulator/scheduler modules are never rewritten by this adapter.
"""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import urllib.parse
import urllib.request


HERE = Path(__file__).resolve().parent
# Keep CnOCR 1.x and its MXNet interface. ARM64 builds need newer numerical
# wheels than the original 2021 x86-only lock. Changes affect a private copy.
COMPATIBLE = {
    "numpy": "numpy==1.19.5",
    "scipy": "scipy==1.7.3",
    "pandas": "pandas==1.3.5",
    "pillow": "pillow==9.5.0",
    "matplotlib": "matplotlib==3.5.3",
    "mxnet": "mxnet==1.5.1",
    "lxml": "lxml==4.9.4",
    "pyyaml": "PyYAML==6.0.1",
    "requests": "requests==2.22.0",
    "urllib3": "urllib3==1.25.11",
    "idna": "idna==2.8",
}
PROBE = """
import importlib
for name in ('uvicorn', 'starlette', 'numpy', 'mxnet', 'cnocr', 'av', 'cv2',
             'scipy', 'pandas', 'PIL', 'adbutils', 'pydantic', 'yaml', 'rich', 'psutil'):
    importlib.import_module(name)
import mxnet as mx
assert float(mx.nd.array([1., 2., 3.]).sum().asscalar()) == 6.0
import av
import cv2
import numpy as np
pixels = np.arange(12, dtype=np.uint8).reshape(2, 2, 3)
rgb = cv2.cvtColor(pixels, cv2.COLOR_BGR2RGB)
frame = av.VideoFrame.from_ndarray(rgb, format='rgb24')
assert np.array_equal(frame.to_ndarray(format='rgb24'), rgb)
"""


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


def git_text(root, *args):
    result = git(root, *args)
    if result.returncode:
        raise BootstrapError("无法读取或更新 Git 状态；现有文件已保留")
    return result.stdout.decode("utf-8", "replace").strip()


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
    """Clone an empty destination or fast-forward a clean attached worktree."""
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
    status = git_text(root, "status", "--porcelain=v1", "--untracked-files=all")
    if status:
        return "dirty"
    attached = git(root, "symbolic-ref", "--quiet", "--short", "HEAD")
    if attached.returncode:
        return "detached"
    current = attached.stdout.decode().strip()
    if not url:
        url = git_text(root, "remote", "get-url", "origin")
    if not branch:
        branch = current
    validate_selection(url, branch)
    initial = git_text(root, "rev-parse", "HEAD")
    fetched = git(root, "-c", "fetch.recurseSubmodules=false", "fetch", "--no-tags",
                  "--no-recurse-submodules", "--", url, branch)
    if fetched.returncode:
        return "offline"
    if (git_text(root, "status", "--porcelain=v1", "--untracked-files=all")
            or git_text(root, "rev-parse", "HEAD") != initial):
        return "dirty"
    target = git_text(root, "rev-parse", "FETCH_HEAD")
    if git(root, "merge-base", "--is-ancestor", "HEAD", "FETCH_HEAD").returncode:
        return "diverged"
    if current != branch:
        ref = "refs/heads/" + branch
        if git(root, "show-ref", "--verify", "--quiet", ref).returncode == 0:
            if git(root, "merge-base", "--is-ancestor", ref, "FETCH_HEAD").returncode:
                return "diverged"
            git_text(root, "checkout", "--no-overwrite-ignore", branch)
        else:
            git_text(root, "checkout", "--no-overwrite-ignore", "-b", branch, "FETCH_HEAD")
    git_text(root, "merge", "--ff-only", "--no-edit", "FETCH_HEAD")
    return "current" if initial == target and current == branch else "updated"


def compatible_requirements(text):
    if not re.search(r"(?im)^\s*mxnet\s*==\s*1\.6\.0(?:\s|$)", text):
        raise BootstrapError("此镜像适配 MXNet 1.6/CnOCR 1.x 版 Alas；后端依赖迁移后需重建对应镜像")
    output = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            output.append(line)
            continue
        match = re.match(r"^([\w.-]+)(?:\[[^\]]+\])?\s*==", stripped)
        if not match:
            raise BootstrapError("依赖清单包含非固定版本项；请为新依赖调整 Docker 镜像")
        name = match.group(1).lower().replace("_", "-")
        if name in ("pywin32", "opencv-python", "opencv-python-headless"):
            continue
        output.append(COMPATIBLE.get(name, line))
    return "\n".join(output) + "\n"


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


def prepare_runtime(root, state):
    requirements = root / "requirements.txt"
    if not requirements.is_file():
        raise BootstrapError("仓库缺少 requirements.txt")
    content = compatible_requirements(requirements.read_text(encoding="utf-8"))
    digest = hashlib.sha256(content.encode())
    digest.update((HERE / "requirements.lock").read_bytes())
    digest.update((HERE / "conda-linux-aarch64.lock").read_bytes())
    digest.update(Path(sys.executable).resolve().as_posix().encode())
    digest.update(sys.version.encode())
    digest.update(os.uname().machine.encode())
    digest.update((HERE / "container.py").read_bytes())
    environment = state / "runtimes" / digest.hexdigest()[:24]
    python = environment / "bin" / "python"
    marker = environment / ".ready"
    if not marker.is_file():
        log("准备隔离 Python 环境；不修改后端 requirements.txt")
        run([sys.executable, "-m", "venv", str(environment)])
        private = environment / "requirements-compatible.txt"
        atomic_text(private, content)
        # Native MXNet/OpenCV and their complete shared-library closure come
        # from the image. Keep pip metadata out of the overlay to avoid conda
        # packages (pyOpenSSL etc.) conflicting with the backend's old lock.
        site = next((environment / "lib").glob("python*/site-packages"))
        atomic_text(site / "alas-native.pth", "/opt/alas-native\n")
        run([str(python), "-m", "pip", "install", "--disable-pip-version-check",
             "pip==23.1.2", "setuptools==67.8.0", "wheel==0.41.3", "Cython==0.29.37"])
        run([str(python), "-m", "pip", "install", "--disable-pip-version-check", "--prefer-binary",
             "--no-build-isolation", "--find-links", "/opt/alas-wheels", "-r", str(private)])
        run([str(python), "-m", "pip", "check"])
        run([str(python), "-B", "-c", PROBE], cwd=root)
        atomic_text(marker, "ready\n")
    return python


def child_environment(python):
    environment = dict(os.environ)
    for name in ("PYTHONHOME", "PYTHONPATH", "CONDA_PREFIX", "CONDA_DEFAULT_ENV"):
        environment.pop(name, None)
    environment["PATH"] = str(python.parent) + os.pathsep + environment.get("PATH", "")
    environment["VIRTUAL_ENV"] = str(python.parent.parent)
    environment["ALAS_PYTHON"] = str(python)
    return environment


def prepare_frontend(root, state, python):
    current = frontend_fingerprint(root)
    marker = state / "frontend-fingerprint.txt"
    if ((root / "frontend" / "dist" / "index.html").is_file()
            and marker.is_file() and marker.read_text(encoding="utf-8").strip() == current):
        return
    if not (root / "frontend" / "package-lock.json").is_file():
        raise BootstrapError("所选仓库缺少 ReDawnUI frontend/package-lock.json")
    log("构建 ReDawnUI，首次运行或前端源码变化时会执行 npm ci")
    environment = child_environment(python)
    run(["npm", "ci", "--include=dev", "--no-audit", "--no-fund"], root / "frontend", environment)
    run(["npm", "run", "build"], root / "frontend", environment)
    if not (root / "frontend" / "dist" / "index.html").is_file():
        raise BootstrapError("前端构建没有生成 dist/index.html")
    atomic_text(marker, current + "\n")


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
            messages = {"cloned": "仓库首次克隆完成", "updated": "仓库已安全快进更新", "current": "仓库已是最新版本",
                        "dirty": "存在本地修改，跳过更新并保留现有文件", "diverged": "本地与远端分叉，跳过更新",
                        "detached": "游离提交状态，跳过更新", "disabled": "启动更新已关闭",
                        "not-git": "使用已有非 Git 源码，不自动更新", "offline": "远端暂不可用，继续使用已有代码"}
            log(messages[outcome])
            if not (root / "gui.py").is_file():
                raise BootstrapError("当前目录没有 gui.py")
            python = prepare_runtime(root, state)
            prepare_frontend(root, state, python)
            command = [str(python), "-u", str(HERE / "headless.py")]
            password = os.environ.get("ALAS_WEBUI_PASSWORD", "")
            password_file = os.environ.get("ALAS_WEBUI_PASSWORD_FILE", "")
            if password_file:
                password = Path(password_file).read_text(encoding="utf-8").rstrip("\r\n")
            command.extend(arguments)
            environment = child_environment(python)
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
