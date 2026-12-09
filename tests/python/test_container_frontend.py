"""Offline frontend contracts: temporary Git, build doubles and in-memory ASGI.

Run: python -B -m unittest discover -s tests/python -p test_container_frontend.py -v
Only local Git runs. npm, backend imports, network and device startup are forbidden.
Route tests use existing Starlette/httpx, or skip when those dependencies are absent.
"""
import contextlib
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import types
import unittest
from unittest import mock
from urllib.parse import quote


ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "docker" / "linux-arm64"


def load_subject(name, filename):
    spec = importlib.util.spec_from_file_location(name, str(SCRIPTS / filename))
    subject = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(subject)
    return subject


container = load_subject("launcher_frontend_container_test_subject", "container.py")
headless = load_subject("launcher_frontend_headless_test_subject", "headless.py")

try:
    import httpx
    from starlette.applications import Starlette
    from starlette.responses import JSONResponse, PlainTextResponse
    from starlette.routing import Route, WebSocketRoute
    from starlette.testclient import TestClient
except ModuleNotFoundError as exc:
    TestClient = None
    ROUTE_SKIP_REASON = "existing Starlette/httpx dependencies unavailable: " + str(exc)
else:
    ROUTE_SKIP_REASON = ""


class TemporaryTestCase(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="alas-container-frontend-")
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name).resolve()

    @staticmethod
    def write(root, relative, content):
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content.encode("utf-8") if isinstance(content, str) else content)
        return path


@unittest.skipUnless(shutil.which("git"), "local Git is unavailable")
class PrepareFrontendTests(TemporaryTestCase):
    """The real preparation pipeline writes only a temporary state checkout."""

    def setUp(self):
        super().setUp()
        self.repository = self.base / "repository"
        self.state = self.base / "state"
        self.frontend = self.repository / "frontend"
        self.python = self.state / "runtimes" / "fixture" / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
        tracked = {
            ".gitignore": "frontend/node_modules/\nfrontend/.cache/\n",
            "gui.py": "# backend fixture; never imported\n",
            "frontend/package.json": '{"name":"frontend-fixture","scripts":{"build":"fixture-only"}}\n',
            "frontend/package-lock.json": '{"name":"frontend-fixture","lockfileVersion":3}\n',
            "frontend/src/main.ts": "export const label = 'source fixture';\n",
            "frontend/src/removed.ts": "export const obsolete = true;\n",
            "frontend/index.html": "<html>source template</html>\n",
            "frontend/tsconfig.app.tsbuildinfo": "tracked upstream build metadata\n",
            "frontend/dist/index.html": "<html>tracked upstream distribution</html>\n",
            "frontend/dist/assets/app.js": "tracked upstream bundle\n",
            "module/webui/config.py": "# unrelated backend fixture\n",
        }
        for name, content in tracked.items():
            self.write(self.repository, name, content)
        self.git("init", "--quiet")
        self.git("add", "--all")
        self.git("commit", "--quiet", "-m", "frontend fixture")
        self.write(self.frontend, "node_modules/upstream-cache/keep", "do not copy upstream dependencies\n")
        self.write(self.frontend, ".cache/keep", "do not copy upstream cache\n")
        self.write(self.frontend, ".git/keep", "do not copy nested Git internals\n")
        self.assertEqual(self.status(), b"")

    def git(self, *arguments):
        environment = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                           GIT_TERMINAL_PROMPT="0", GCM_INTERACTIVE="never")
        command = ["git", "-c", "core.hooksPath=", "-c", "core.autocrlf=false",
                   "-c", "commit.gpgSign=false", "-c", "user.name=Frontend Fixture",
                   "-c", "user.email=fixture@example.invalid", "-C", str(self.repository)]
        result = subprocess.run(command + list(arguments), env=environment,
                                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace"))
        return result.stdout

    def status(self):
        return self.git("status", "--porcelain=v1", "--untracked-files=all")

    def tracked_contents(self):
        paths = self.git("ls-files", "-z").decode("utf-8").split("\0")
        return {name: (self.repository / name).read_bytes() if (self.repository / name).is_file() else None
                for name in paths if name}

    def build_directory(self, state=None):
        return (state or self.state) / "frontends" / container.frontend_fingerprint(self.repository)

    @contextlib.contextmanager
    def build_double(self, *, fail_step=None, produce_index=True):
        """Replace the command boundary; never execute an npm command."""
        calls = []

        def run(command, cwd=None, env=None):
            entry = types.SimpleNamespace(command=list(command), cwd=Path(cwd).resolve(), environment=dict(env or {}))
            calls.append(entry)
            self.assertIn(self.base, entry.cwd.parents)
            self.assertNotIn(self.repository, entry.cwd.parents)
            if entry.command == ["npm", "ci", "--include=dev", "--no-audit", "--no-fund"]:
                existing_asset = entry.cwd / "dist" / "assets" / "app.js"
                if existing_asset.is_file():
                    self.assertNotEqual(existing_asset.read_bytes(), b"tracked upstream bundle\n")
                self.assertFalse((entry.cwd / "node_modules" / "upstream-cache").exists())
                self.assertFalse((entry.cwd / ".git").exists())
                self.write(entry.cwd, "node_modules/private-cache/keep", "private cached install\n")
                self.write(entry.cwd, ".cache/private-build", "private build cache\n")
            elif entry.command == ["npm", "run", "build"]:
                self.write(entry.cwd, "tsconfig.app.tsbuildinfo", "private generated build metadata\n")
                self.write(entry.cwd, "dist/assets/app.js", "private generated bundle\n")
                if produce_index:
                    self.write(entry.cwd, "dist/index.html", "<html>private generated application</html>\n")
            else:
                raise AssertionError("unexpected build command: " + repr(entry.command))
            if fail_step == len(calls):
                raise container.BootstrapError("isolated frontend command failure")

        with mock.patch.object(container, "run", side_effect=run), mock.patch.object(
            container, "log"
        ), mock.patch.object(container.subprocess, "run", side_effect=AssertionError("unexpected real subprocess")), mock.patch.object(
            container.urllib.request, "build_opener", side_effect=AssertionError("unexpected network access")
        ):
            yield calls

    def test_builds_state_copy_without_dirtying_tracked_backend_artifacts(self):
        before, status = self.tracked_contents(), self.status()
        build = self.build_directory()
        copied_files = {}

        def inspect_before_ci(command, cwd=None, env=None):
            source = Path(cwd)
            copied_files.update({"metadata": (source / "tsconfig.app.tsbuildinfo").exists(),
                                 "cache": (source / ".cache").exists(),
                                 "dist": (source / "dist").exists()})

        original_copytree = container.shutil.copytree

        def inspect_copy(*args, **kwargs):
            result = original_copytree(*args, **kwargs)
            if Path(args[0]) == self.frontend:
                inspect_before_ci([], cwd=args[1])
            return result

        with mock.patch.object(container.shutil, "copytree", side_effect=inspect_copy), self.build_double() as calls:
            directory = container.prepare_frontend(self.repository, self.state, self.python)
        self.assertEqual(directory, build / "source" / "dist")
        self.assertEqual(copied_files, {"metadata": False, "cache": False, "dist": False})
        self.assertEqual([call.command[1] for call in calls], ["ci", "run"])
        self.assertTrue(all(call.cwd == build / "source" for call in calls))
        self.assertTrue(all(call.environment["ALAS_PYTHON"] == str(self.python) for call in calls))
        self.assertEqual((build / ".ready").read_text(encoding="utf-8").strip(), "ready")
        self.assertIn(b"private generated", (directory / "index.html").read_bytes())
        self.assertEqual(self.tracked_contents(), before)
        self.assertEqual(self.status(), status)
        self.assertEqual(status, b"")

    def test_ready_cache_reuses_the_state_distribution_without_running_commands(self):
        with self.build_double():
            first = container.prepare_frontend(self.repository, self.state, self.python)
        before = self.tracked_contents()
        self.write(first.parent, "cached-local-note", "keep cached source\n")
        with mock.patch.object(container, "run", side_effect=AssertionError("ready cache must not rebuild")), mock.patch.object(
            container.shutil, "copytree", side_effect=AssertionError("ready cache must not recopy source")
        ):
            again = container.prepare_frontend(self.repository, self.state, self.python)
        self.assertEqual(again, first)
        self.assertEqual((first.parent / "cached-local-note").read_bytes(), b"keep cached source\n")
        self.assertEqual(self.tracked_contents(), before)
        self.assertEqual(self.status(), b"")

    def test_generated_backend_outputs_do_not_invalidate_the_cached_source_hash(self):
        with self.build_double():
            first = container.prepare_frontend(self.repository, self.state, self.python)
        for relative in ("dist/index.html", "node_modules/upstream-cache/keep", ".cache/keep",
                         ".git/keep", "tsconfig.app.tsbuildinfo"):
            with self.subTest(generated=relative):
                self.write(self.frontend, relative, "changed generated artifact\n")
                before, status = self.tracked_contents(), self.status()
                with mock.patch.object(container, "run", side_effect=AssertionError("generated files must not trigger a rebuild")):
                    again = container.prepare_frontend(self.repository, self.state, self.python)
                self.assertEqual(again, first)
                self.assertEqual(self.tracked_contents(), before)
                self.assertEqual(self.status(), status)

    def test_changed_source_gets_a_new_copy_without_deleted_files_or_mutating_prior_cache(self):
        with self.build_double():
            first = container.prepare_frontend(self.repository, self.state, self.python)
        old_index = (first / "index.html").read_bytes()
        self.write(self.frontend, "src/main.ts", "export const label = 'updated source';\n")
        removed = self.frontend / "src" / "removed.ts"
        self.assertIn(self.base, removed.resolve().parents)
        removed.unlink()
        self.write(self.frontend, "src/new.ts", "export const added = true;\n")
        before, status = self.tracked_contents(), self.status()
        with self.build_double() as calls:
            second = container.prepare_frontend(self.repository, self.state, self.python)
        self.assertNotEqual(second, first)
        self.assertEqual(len(calls), 2)
        self.assertFalse((second.parent / "src" / "removed.ts").exists())
        self.assertTrue((second.parent / "src" / "new.ts").is_file())
        self.assertTrue((first.parent / "src" / "removed.ts").is_file())
        self.assertEqual((first / "index.html").read_bytes(), old_index)
        self.assertTrue((first.parent.parent / ".ready").is_file())
        self.assertTrue((second.parent.parent / ".ready").is_file())
        self.assertEqual(self.tracked_contents(), before)
        self.assertEqual(self.status(), status)

    def test_failed_install_or_build_has_no_ready_and_keeps_cache_for_retry(self):
        before = self.tracked_contents()
        for step in (1, 2):
            with self.subTest(failed_command=step):
                state = self.state / ("failure-" + str(step))
                build = self.build_directory(state)
                with self.build_double(fail_step=step) as calls, self.assertRaises(container.BootstrapError):
                    container.prepare_frontend(self.repository, state, self.python)
                self.assertEqual(len(calls), step)
                self.assertFalse((build / ".ready").exists())
                cached = build / "source" / "node_modules" / "private-cache" / "keep"
                self.assertEqual(cached.read_bytes(), b"private cached install\n")
                with self.build_double() as retry:
                    directory = container.prepare_frontend(self.repository, state, self.python)
                self.assertEqual(len(retry), 2)
                self.assertEqual(directory, build / "source" / "dist")
                self.assertTrue((build / ".ready").is_file())
                self.assertEqual(cached.read_bytes(), b"private cached install\n")
                self.assertEqual(self.tracked_contents(), before)
                self.assertEqual(self.status(), b"")

    def test_incomplete_ready_cache_failure_cannot_make_partial_output_reusable(self):
        with self.build_double():
            directory = container.prepare_frontend(self.repository, self.state, self.python)
        build, index = directory.parent.parent, directory / "index.html"
        self.assertTrue((build / ".ready").is_file())
        self.assertIn(self.base, index.resolve().parents)
        index.unlink()
        with self.build_double(fail_step=2), self.assertRaises(container.BootstrapError):
            container.prepare_frontend(self.repository, self.state, self.python)
        self.assertTrue(index.is_file(), "failed build deliberately left a partial index")
        self.assertFalse((build / ".ready").exists(), "stale ready must be removed before a failed rebuild")
        with self.build_double() as retry:
            rebuilt = container.prepare_frontend(self.repository, self.state, self.python)
        self.assertEqual(rebuilt, directory)
        self.assertEqual(len(retry), 2, "partial index from a failed build must never satisfy the cache")
        self.assertTrue((build / ".ready").is_file())
        self.assertEqual(self.status(), b"")

    def test_successful_commands_without_index_do_not_mark_ready(self):
        before = self.tracked_contents()
        with self.build_double(produce_index=False) as calls, self.assertRaises(container.BootstrapError):
            container.prepare_frontend(self.repository, self.state, self.python)
        self.assertEqual(len(calls), 2)
        self.assertFalse((self.build_directory() / ".ready").exists())
        self.assertEqual(self.tracked_contents(), before)
        self.assertEqual(self.status(), b"")

    def test_missing_lock_fails_before_any_install_or_ready(self):
        lock = self.frontend / "package-lock.json"
        self.assertIn(self.base, lock.resolve().parents)
        lock.unlink()
        before, status = self.tracked_contents(), self.status()
        with self.build_double() as calls, self.assertRaises(container.BootstrapError):
            container.prepare_frontend(self.repository, self.state, self.python)
        self.assertEqual(calls, [])
        self.assertFalse((self.build_directory() / ".ready").exists())
        self.assertEqual(self.tracked_contents(), before)
        self.assertEqual(self.status(), status)


@unittest.skipUnless(TestClient is not None, ROUTE_SKIP_REASON)
class FrontendRouteTests(TemporaryTestCase):
    """Exercise production route installation with real Starlette in memory."""

    def setUp(self):
        super().setUp()
        self.dist = self.base / "dist"
        self.index = b"<!doctype html><title>isolated frontend</title>"
        self.asset = b"console.log('isolated bundle');\n"
        self.write(self.dist, "index.html", self.index)
        self.write(self.dist, "assets/app.js", self.asset)
        self.secret = b"PRIVATE OUTSIDE FRONTEND MUST NEVER BE SERVED"
        self.private = self.write(self.base, "private.txt", self.secret)
        self.sibling_secret = self.write(self.base, "dist-private/secret.txt", self.secret)
        self.events = []

    def application(self):
        events = self.events

        @contextlib.asynccontextmanager
        async def lifespan(application):
            events.append("startup")
            application.state.started = True
            yield {"lifespan_marker": "retained"}
            events.append("shutdown")

        async def legacy(request):
            return PlainTextResponse("obsolete backend frontend")

        async def api(request):
            return JSONResponse({"ok": True, "method": request.method,
                                 "lifespan": getattr(request.state, "lifespan_marker", None)})

        async def websocket(connection):
            await connection.accept()
            await connection.send_json({"websocket": "retained", "started": connection.app.state.started})
            await connection.close()

        original = [Route("/", legacy), Route("/healthz", api),
                    Route("/api/echo", api, methods=["GET", "POST"]),
                    WebSocketRoute("/ws/events", websocket), Route("/{path:path}", legacy)]
        application = Starlette(routes=original, lifespan=lifespan)
        application.state.token = object()
        return application, original

    def install(self):
        application, original = self.application()
        result = headless.install_frontend(application, str(self.dist))
        self.assertIs(result, application)
        return application, original

    def assert_index(self, response, method="GET"):
        self.assertEqual(response.status_code, 200)
        self.assertEqual(response.content, self.index if method == "GET" else b"")
        self.assertEqual(response.headers["content-length"], str(len(self.index)))
        self.assertTrue(response.headers["content-type"].startswith("text/html"))
        self.assertEqual(response.headers["cache-control"], "no-cache")

    def test_get_and_head_serve_index_and_static_files(self):
        application, _ = self.install()
        with TestClient(application) as client:
            for method in ("GET", "HEAD"):
                with self.subTest(method=method):
                    self.assert_index(client.request(method, "/"), method)
                    response = client.request(method, "/assets/app.js?v=fixture")
                    self.assertEqual(response.status_code, 200)
                    self.assertEqual(response.content, self.asset if method == "GET" else b"")
                    self.assertEqual(response.headers["content-length"], str(len(self.asset)))
                    self.assertIn("javascript", response.headers["content-type"])

    def test_spa_fallback_includes_deep_links_missing_files_and_directories(self):
        application, _ = self.install()
        with TestClient(application) as client:
            for path in ("/settings/accounts/Alas", "/missing.js", "/assets/", "/assets", "/settings?language=zh-CN-neko"):
                for method in ("GET", "HEAD"):
                    with self.subTest(path=path, method=method):
                        self.assert_index(client.request(method, path), method)

    def test_existing_api_websocket_state_and_lifespan_are_preserved(self):
        application, original = self.application()
        router, routes = application.router, application.router.routes
        lifespan, state = router.lifespan_context, application.state
        token = state.token
        self.assertIs(headless.install_frontend(application, str(self.dist)), application)
        self.assertIs(application.router, router)
        self.assertIs(application.router.routes, routes)
        self.assertIs(router.lifespan_context, lifespan)
        self.assertIs(application.state, state)
        self.assertIs(application.state.token, token)
        for route in original[1:-1]:
            self.assertIn(route, routes)
        self.assertNotIn(original[0], routes)
        self.assertNotIn(original[-1], routes)
        with TestClient(application) as client:
            self.assertEqual(self.events, ["startup"])
            for path, method in (("/healthz", "GET"), ("/api/echo", "GET"), ("/api/echo", "POST")):
                with self.subTest(path=path, method=method):
                    response = client.request(method, path)
                    self.assertEqual(response.status_code, 200)
                    self.assertEqual(response.json(), {"ok": True, "method": method, "lifespan": "retained"})
            with client.websocket_connect("/ws/events") as websocket:
                self.assertEqual(websocket.receive_json(), {"websocket": "retained", "started": True})
            self.assert_index(client.get("/"))
        self.assertEqual(self.events, ["startup", "shutdown"])
        self.assertIs(application.state.token, token)

    def test_non_get_frontend_requests_do_not_mask_api_methods(self):
        application, _ = self.install()
        with TestClient(application) as client:
            for path in ("/", "/assets/app.js", "/settings/deep"):
                with self.subTest(path=path):
                    response = client.post(path)
                    self.assertEqual(response.status_code, 405)
                    self.assertEqual(set(response.headers["allow"].replace(" ", "").split(",")), {"GET", "HEAD"})
            self.assertEqual(client.post("/api/echo").json()["method"], "POST")

    def test_encoded_parent_absolute_and_sibling_paths_cannot_escape_distribution(self):
        application, _ = self.install()
        absolute = "/" + quote(self.private.as_posix(), safe="")
        paths = ("/%2e%2e/private.txt", "/%2e%2e%2fprivate.txt", "/..%5cprivate.txt",
                 "/assets/%2e%2e/%2e%2e/private.txt", "/%2e%2e/dist-private/secret.txt",
                 "/%2e%2e%2fdist-private%2fsecret.txt", absolute)
        with TestClient(application) as client:
            for path in paths:
                for method in ("GET", "HEAD"):
                    with self.subTest(path=path, method=method):
                        response = client.request(method, path)
                        self.assert_index(response, method)
                        self.assertNotIn(self.secret, response.content)

    def test_symlink_files_and_directories_cannot_escape_distribution(self):
        file_link, directory_link = self.dist / "outside.txt", self.dist / "outside"
        try:
            file_link.symlink_to(self.private)
            directory_link.symlink_to(self.sibling_secret.parent, target_is_directory=True)
        except (NotImplementedError, OSError) as exc:
            self.skipTest("symlink creation unavailable: " + str(exc))
        application, _ = self.install()
        with TestClient(application) as client:
            for path in ("/outside.txt", "/outside/secret.txt"):
                for method in ("GET", "HEAD"):
                    with self.subTest(path=path, method=method):
                        self.assert_index(client.request(method, path), method)

    def test_missing_distribution_fails_without_mutating_existing_application(self):
        application, _ = self.application()
        routes = list(application.router.routes)
        with self.assertRaises(RuntimeError):
            headless.install_frontend(application, str(self.base / "missing"))
        self.assertEqual(application.router.routes, routes)
        self.assertEqual(self.events, [])

    def test_installing_twice_replaces_only_spa_routes_without_duplication(self):
        application, original = self.install()
        self.assertIs(headless.install_frontend(application, str(self.dist)), application)
        paths = [getattr(route, "path", None) for route in application.router.routes]
        self.assertEqual(paths.count("/"), 1)
        self.assertEqual(paths.count("/{path:path}"), 1)
        for route in original[1:-1]:
            self.assertIn(route, application.router.routes)
        with TestClient(application) as client:
            self.assert_index(client.get("/deep/link"))
            self.assertTrue(client.get("/healthz").json()["ok"])
        self.assertEqual(self.events, ["startup", "shutdown"])


if __name__ == "__main__":
    unittest.main()
