"""Run ReDawnUI directly, without a desktop window or legacy hard-reset updater.

Only process-local adapters are installed. This adapter does not persist its
Git/ADB/Python overrides. Backend initialization and normal configuration
writes remain owned by ReDawnUI itself.
"""
import argparse
import importlib
import os
from pathlib import Path
import sys


MESSAGES = {
    "zh-CN": "容器由外部管理更新；请在宿主运行 docker compose restart alas。",
    "zh-TW": "容器由外部管理更新；請在主機執行 docker compose restart alas。",
    "zh-neko": "容器更新交给主人管理喵；请在宿主运行 docker compose restart alas。",
    "ja": "更新はコンテナ側で管理します。ホストで docker compose restart alas を実行してください。",
    "en": "Container updates are managed externally. Run docker compose restart alas on the host.",
}


def install_adapters(config, update_service):
    # Use native container tools without changing a migrated Windows deploy.yaml.
    for name, value in {"AdbExecutable": "/usr/bin/adb", "GitExecutable": "/usr/bin/git",
                        "PythonExecutable": sys.executable, "EnableReload": False}.items():
        object.__setattr__(config, name, value)
    language = str(getattr(config, "Language", "en"))
    language = {"en-US": "en", "ja-JP": "ja", "zh-CN-neko": "zh-neko"}.get(language, language)
    message = MESSAGES.get(language, MESSAGES["en"])
    original_settings = update_service._git_settings

    def git_settings(self):
        data = original_settings(self)
        data.update(exe="/usr/bin/git", repository=os.environ.get("ALAS_REPO_URL", ""),
                    branch=os.environ.get("ALAS_REPO_BRANCH", ""), autoUpdate=False,
                    enableReload=False, interval=0, autoTime=None)
        return data

    def external_update(self):
        self._set(state="idle", message=message, restarting=False)
        return self.status()

    update_service._git_settings = git_settings
    update_service.check = external_update
    update_service.apply = external_update
    update_service.start_scheduler = lambda self: None
    update_service.restart = lambda self: {"restarting": False, "message": message}


def install_frontend(application, directory):
    from starlette.responses import FileResponse
    from starlette.routing import Route
    dist = Path(directory).resolve()
    if not (dist / "index.html").is_file():
        raise RuntimeError("Container frontend is not built")

    async def serve(request):
        relative = request.path_params.get("path", "")
        candidate = (dist / relative).resolve()
        if relative and dist in candidate.parents and candidate.is_file():
            return FileResponse(str(candidate))
        return FileResponse(str(dist / "index.html"), headers={"Cache-Control": "no-cache"})

    # Keep API/WebSocket routes, startup/shutdown hooks and application state.
    routes = application.router.routes
    routes[:] = [route for route in routes if getattr(route, "path", None) not in
                 ("/", "/{path:path}")]
    routes.extend([Route("/", serve, methods=["GET", "HEAD"]),
                   Route("/{path:path}", serve, methods=["GET", "HEAD"])])
    return application


def app():
    # Read the Compose/secret password only in the backend process, never from
    # a generated command line. Explicit --key keeps the backend's CLI behavior.
    password = os.environ.pop("ALAS_WEBUI_PASSWORD", "") or None
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("-k", "--key", default=None)
    parser.add_argument("--run", nargs="+", default=None)
    args, _ = parser.parse_known_args()
    importlib.import_module("module.device.pkg_resources")
    from module.api.app import create_app
    application = create_app(password=args.key if args.key is not None else password, runs=args.run)
    directory = os.environ.get("ALAS_FRONTEND_DIR")
    return install_frontend(application, directory) if directory else application


def prepare_backend():
    root = Path(os.environ.get("ALAS_DATA_DIR", "/data")) / "repository"
    os.chdir(str(root))
    sys.path.insert(0, str(root))
    importlib.import_module("module.device.pkg_resources")
    from module.webui.setting import State
    from module.api.update_service import UpdateService
    install_adapters(State.deploy_config, UpdateService)


def memory_low(meminfo=Path('/proc/meminfo'), cgroup=Path('/sys/fs/cgroup')):
    # Linux reports host memory in KiB, but cgroup v2 reports bytes.
    stats = {line.split(':')[0]: int(line.split()[1]) * 1024
             for line in meminfo.read_text().splitlines()
             if line.startswith(('MemTotal:', 'MemAvailable:'))}
    def low(free, total):
        return free <= max(256 * 1024**2, total // 20)

    if low(stats['MemAvailable'], stats['MemTotal']):
        return True
    limit = cgroup / 'memory.max'
    if not limit.exists():
        return False
    raw = limit.read_text().strip()
    if raw == 'max':
        return False
    total = int(raw)
    return low(total - int((cgroup / 'memory.current').read_text()), total)


def memory_watchdog(stop):
    import ctypes
    import gc
    import logging
    log = logging.getLogger('alas.memory')
    trim = getattr(ctypes.CDLL(None), 'malloc_trim', None)
    while not stop.wait(60):
        try:
            if memory_low():
                collected = gc.collect()
                trimmed = bool(trim and trim(0))
                log.info('Low memory: collected=%d trimmed=%s', collected, trimmed)
        except (OSError, ValueError, KeyError) as error:
            log.warning('Memory check failed: %s', error)


def main():
    prepare_backend()
    import threading
    import uvicorn
    # Only the server process owns this thread, never forkserver workers.
    stop = threading.Event()
    enabled = os.environ.get('ALAS_MEMORY_WATCHDOG', 'true').lower() not in ('0', 'false', 'off', 'no')
    if sys.platform == 'linux' and enabled:
        print('[ALAS] Memory watchdog enabled (60s)', flush=True)
        threading.Thread(target=memory_watchdog, args=(stop,), name='alas-memory', daemon=True).start()
    try:
        uvicorn.run(app, host="0.0.0.0", port=22267, factory=True,
                    proxy_headers=False)
    finally:
        stop.set()


if __name__ == "__main__":
    main()
elif __name__ == "__mp_main__":
    # Python 3.14 uses forkserver on Linux. Spawn/forkserver re-import this file
    # without running main(), so workers must reapply their in-memory tool paths.
    prepare_backend()
