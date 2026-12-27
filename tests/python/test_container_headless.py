"""Headless container contract tests; stdlib doubles and temporary data only.

Run: python -B -m unittest discover -s tests/python -p test_container_headless.py -v
No real backend imports, dependency installation, network or emulator startup.
Doubles follow ReDawnUI's module/api/app.py argument parser, UpdateService's
public methods/status, and module/webui/config.py's write-on-change behavior.
"""
import builtins
import contextlib
import importlib.util
import json
import os
from pathlib import Path
import runpy
import sys
import tempfile
import types
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "docker" / "linux-arm64"


def load_subject(name, filename):
    spec = importlib.util.spec_from_file_location(name, str(SCRIPTS / filename))
    subject = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(subject)
    return subject


headless = load_subject("launcher_headless_test_subject", "headless.py")
container = load_subject("launcher_headless_container_test_subject", "container.py")


def backend_modules():
    """Replace the backend, including its required first-import compatibility shim."""
    names = ("module", "module.device", "module.device.pkg_resources", "module.api", "module.api.app")
    modules = {name: types.ModuleType(name) for name in names}
    for name in ("module", "module.device", "module.api"):
        modules[name].__path__ = []
    return modules


def invoke_factory(argv, environment):
    """Run the real headless factory with harmless backend and frontend doubles."""
    modules = backend_modules()

    def create_app(password=None, runs=None):
        return types.SimpleNamespace(password=password, runs=runs,
                                     environment=dict(os.environ), argv=list(sys.argv))

    def install_frontend(application, directory):
        application.frontend_directory = directory
        return application

    factory = mock.Mock(side_effect=create_app)
    frontend = mock.Mock(side_effect=install_frontend)
    modules["module.api.app"].create_app = factory
    with mock.patch.dict(sys.modules, modules), mock.patch.dict(
        os.environ, environment, clear=True
    ), mock.patch.object(sys, "argv", list(argv)), mock.patch.object(
        headless, "install_frontend", frontend
    ):
        application = headless.app()
    factory.assert_called_once()
    if environment.get("ALAS_FRONTEND_DIR"):
        frontend.assert_called_once_with(application, environment["ALAS_FRONTEND_DIR"])
    else:
        frontend.assert_not_called()
    return application


class MemoryTests(unittest.TestCase):
    def test_host_and_container_pressure(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            host = root / 'meminfo'
            host.write_text('MemTotal: 8000000 kB\nMemAvailable: 500000 kB\n')
            (root / 'memory.max').write_text('max\n')
            self.assertFalse(headless.memory_low(host, root))
            (root / 'memory.max').write_text(str(1024**3))
            (root / 'memory.current').write_text(str(800 * 1024**2))
            self.assertTrue(headless.memory_low(host, root))
            (root / 'memory.current').write_text('0')
            self.assertFalse(headless.memory_low(host, root))
            host.write_text('MemTotal: 8000000 kB\nMemAvailable: 390000 kB\n')
            self.assertTrue(headless.memory_low(host, root))

    def test_cleanup_only_under_pressure(self):
        stop = mock.Mock()
        stop.wait.side_effect = [False, False, True]
        with mock.patch.object(headless, 'memory_low', side_effect=[False, True]), \
                mock.patch('ctypes.CDLL') as libc, mock.patch('gc.collect') as collect:
            headless.memory_watchdog(stop)
            collect.assert_called_once_with()
            libc.return_value.malloc_trim.assert_called_once_with(0)


class PersistingDeployConfig:
    """Changing a saved uppercase setting normally writes deploy.yaml."""

    def __init__(self, path, language="en"):
        saved = {
            "AdbExecutable": "toolkit/adb/adb.exe",
            "GitExecutable": "toolkit/Git/bin/git.exe",
            "PythonExecutable": "toolkit/python.exe",
            "EnableReload": True,
            "Language": language,
            "Password": "saved-deploy-password",
            "Run": "Alas",
        }
        object.__setattr__(self, "file", path)
        object.__setattr__(self, "config", dict(saved))
        object.__setattr__(self, "writes", 0)
        for name, value in saved.items():
            object.__setattr__(self, name, value)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(saved, ensure_ascii=False), encoding="utf-8")

    def __setattr__(self, name, value):
        object.__setattr__(self, name, value)
        if name in self.config and self.config[name] != value:
            self.config[name] = value
            self.write()

    def write(self):
        object.__setattr__(self, "writes", self.writes + 1)
        self.file.write_text(json.dumps(self.config, ensure_ascii=False), encoding="utf-8")


class UpdateServiceDouble:
    """Keep the real status contract, with traps on legacy update entry points."""

    def __init__(self):
        self.saved_git_settings = {
            "exe": "toolkit/Git/bin/git.exe",
            "repository": "https://old.example.invalid/alas.git",
            "branch": "old-branch",
            "proxy": "http://proxy.example.invalid:8080",
            "sslVerify": False,
            "autoUpdate": True,
            "enableReload": True,
            "interval": 30,
            "autoTime": "03:00",
        }
        self.settings_reads = 0
        self.status_reads = 0
        self._state = {
            "state": "available", "message": "legacy update pending", "restarting": True,
            "commits": [{"short": "1234567"}], "local": None, "behind": 1,
        }
        self._thread = None
        self._scheduler = None
        self._commit = mock.Mock(return_value={"sha": "local-fixture-sha", "short": "local"})
        self.legacy = {}
        for name in ("check", "apply", "restart", "start_scheduler"):
            self.legacy[name] = mock.Mock(
                side_effect=AssertionError("legacy updater entered: " + name)
            )

    def _git_settings(self):
        self.settings_reads += 1
        return dict(self.saved_git_settings)

    def _set(self, **values):
        self._state.update(values)

    def status(self):
        # Real status() may read the local commit; it does not fetch or update.
        self.status_reads += 1
        settings = self._git_settings()
        data = dict(self._state)
        data["commits"] = list(self._state["commits"])
        for name in ("branch", "autoUpdate", "interval", "autoTime"):
            data[name] = settings[name]
        if data["local"] is None:
            data["local"] = self._commit("HEAD")
        return data

    def check(self):
        return self.legacy["check"]()

    def apply(self):
        return self.legacy["apply"]()

    def restart(self):
        return self.legacy["restart"]()

    def start_scheduler(self):
        return self.legacy["start_scheduler"]()


def new_update_service():
    # install_adapters mutates a class. A fresh subclass avoids stacked patches
    # leaking between tests or between language cases.
    service_type = type("IsolatedUpdateService", (UpdateServiceDouble,), {})
    return service_type, service_type()


class TemporaryTestCase(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="alas-headless-test-")
        self.addCleanup(temporary.cleanup)
        # Restore cwd before TemporaryDirectory cleanup, including on Windows.
        self.addCleanup(os.chdir, os.getcwd())
        self.base = Path(temporary.name).resolve()

    def deploy_config(self, language="en"):
        return PersistingDeployConfig(self.base / "config" / "deploy.yaml", language)

    def assert_no_legacy_updates(self, service):
        for name, method in service.legacy.items():
            with self.subTest(legacy_method=name):
                method.assert_not_called()
        self.assertIsNone(service._thread)
        self.assertIsNone(service._scheduler)


class AdapterTests(TemporaryTestCase):
    def test_tool_overrides_do_not_persist_or_change_saved_business_settings(self):
        config = self.deploy_config("zh-neko")
        before_file, before_config = config.file.read_bytes(), dict(config.config)
        service_type, _ = new_update_service()

        headless.install_adapters(config, service_type)

        self.assertEqual(config.AdbExecutable, "/usr/bin/adb")
        self.assertEqual(config.GitExecutable, "/usr/bin/git")
        self.assertEqual(config.PythonExecutable, sys.executable)
        self.assertIs(config.EnableReload, False)
        self.assertEqual(config.writes, 0)
        self.assertEqual(config.config, before_config)
        self.assertEqual(config.file.read_bytes(), before_file)
        for name in ("Language", "Password", "Run"):
            self.assertEqual(getattr(config, name), before_config[name])

    def test_git_settings_use_container_selection_and_keep_proxy_and_tls_settings(self):
        config = self.deploy_config()
        service_type, service = new_update_service()
        original = dict(service.saved_git_settings)
        selection = {
            "ALAS_REPO_URL": "https://selected.example.invalid/alas.git",
            "ALAS_REPO_BRANCH": "selected-branch",
        }
        with mock.patch.dict(os.environ, selection, clear=True):
            headless.install_adapters(config, service_type)
            settings = service._git_settings()

        self.assertEqual(settings["exe"], "/usr/bin/git")
        self.assertEqual(settings["repository"], selection["ALAS_REPO_URL"])
        self.assertEqual(settings["branch"], selection["ALAS_REPO_BRANCH"])
        self.assertIs(settings["autoUpdate"], False)
        self.assertIs(settings["enableReload"], False)
        self.assertEqual(settings["interval"], 0)
        self.assertIsNone(settings["autoTime"])
        self.assertEqual(settings["proxy"], original["proxy"])
        self.assertEqual(settings["sslVerify"], original["sslVerify"])
        self.assertEqual(service.settings_reads, 1)
        self.assertEqual(service.saved_git_settings, original)
        self.assertEqual(config.writes, 0)
        self.assert_no_legacy_updates(service)

    def test_check_and_apply_return_status_without_entering_legacy_updater(self):
        for action in ("check", "apply"):
            with self.subTest(action=action), mock.patch.dict(os.environ, {
                "ALAS_REPO_BRANCH": "container-main",
            }, clear=True):
                service_type, service = new_update_service()
                headless.install_adapters(self.deploy_config(), service_type)

                result = getattr(service, action)()

                self.assertEqual(result["state"], "idle")
                self.assertIs(result["restarting"], False)
                self.assertIn("docker compose restart alas", result["message"])
                self.assertEqual(result["branch"], "container-main")
                self.assertIs(result["autoUpdate"], False)
                self.assertEqual(result["interval"], 0)
                self.assertIsNone(result["autoTime"])
                self.assertEqual(result["local"]["sha"], "local-fixture-sha")
                self.assertEqual(service.status_reads, 1)
                service._commit.assert_called_once_with("HEAD")
                self.assert_no_legacy_updates(service)

    def test_restart_and_update_scheduler_do_not_request_restart_or_start_threads(self):
        service_type, service = new_update_service()
        headless.install_adapters(self.deploy_config(), service_type)

        result = service.restart()
        self.assertIsNone(service.start_scheduler())
        self.assertIsNone(service.start_scheduler())

        self.assertIs(result["restarting"], False)
        self.assertIn("docker compose restart alas", result["message"])
        self.assertEqual(service.status_reads, 0)
        service._commit.assert_not_called()
        self.assert_no_legacy_updates(service)

    def test_all_five_languages_localize_the_external_update_notice(self):
        # Check language-specific wording through public methods, not MESSAGES.
        cases = {"zh-CN": "宿主", "zh-TW": "主機", "zh-neko": "喵",
                 "ja": "ホスト", "en": "externally"}
        messages = []
        for language, marker in cases.items():
            with self.subTest(language=language):
                service_type, service = new_update_service()
                headless.install_adapters(self.deploy_config(language), service_type)
                checked, applied, restarted = service.check(), service.apply(), service.restart()
                message = checked["message"]
                self.assertIn(marker, message)
                self.assertIn("docker compose restart alas", message)
                self.assertEqual(applied["message"], message)
                self.assertEqual(restarted["message"], message)
                self.assert_no_legacy_updates(service)
                messages.append(message)
        self.assertEqual(len(set(messages)), 5)

    def test_backend_locale_aliases_and_unknown_language_have_expected_fallbacks(self):
        messages = {}
        for language in ("en", "ja", "zh-neko", "en-US", "ja-JP", "zh-CN-neko", "unknown-language"):
            service_type, service = new_update_service()
            headless.install_adapters(self.deploy_config(language), service_type)
            messages[language] = service.check()["message"]
        self.assertEqual(messages["en-US"], messages["en"])
        self.assertEqual(messages["ja-JP"], messages["ja"])
        self.assertEqual(messages["zh-CN-neko"], messages["zh-neko"])
        self.assertIn("喵", messages["zh-CN-neko"])
        self.assertEqual(messages["unknown-language"], messages["en"])
        service_type, service = new_update_service()
        headless.install_adapters(types.SimpleNamespace(), service_type)
        self.assertEqual(service.check()["message"], messages["en"])


class HeadlessMainTests(TemporaryTestCase):
    def serve(self, environment=None, arguments=()):
        repository = self.base / "data" / "repository"
        repository.mkdir(parents=True, exist_ok=True)
        config = self.deploy_config("en-US")
        before_deploy = config.file.read_bytes()
        service_type, _ = new_update_service()
        captured = types.SimpleNamespace()
        argv = [str(SCRIPTS / "headless.py")] + list(arguments)
        environment = dict(environment or {}, ALAS_DATA_DIR=str(repository.parent))
        modules = backend_modules()
        for name in ("module.webui", "module.webui.setting", "module.api.update_service", "uvicorn"):
            modules[name] = types.ModuleType(name)
        modules["module.webui"].__path__ = []
        modules["module.webui.setting"].State = types.SimpleNamespace(deploy_config=config)
        modules["module.api.update_service"].UpdateService = service_type
        application = object()

        def create_app(password=None, runs=None):
            # The real backend creates its UpdateService after adapters install.
            captured.service = service_type()
            captured.password, captured.runs = password, runs
            captured.argv, captured.environment = list(sys.argv), dict(os.environ)
            captured.cwd, captured.first_import_path = Path.cwd(), sys.path[0]
            captured.git, captured.update = config.GitExecutable, captured.service.check()
            return application

        def serve(asgi_factory, **options):
            self.assertTrue(options["factory"])
            self.assertTrue(callable(asgi_factory))
            captured.argv_at_uvicorn = list(sys.argv)
            captured.application = asgi_factory()

        modules["module.api.app"].create_app = mock.Mock(side_effect=create_app)
        modules["uvicorn"].run = mock.Mock(side_effect=serve)
        with mock.patch.dict(sys.modules, modules), mock.patch.dict(
            os.environ, environment, clear=True
        ), mock.patch.object(sys, "argv", list(argv)), mock.patch.object(
            sys, "path", list(sys.path)
        ), mock.patch.object(headless, "install_frontend", return_value=application) as frontend:
            headless.main()
            self.assertEqual(sys.argv, argv)
            self.assertNotIn("ALAS_WEBUI_PASSWORD", os.environ)

        if environment.get("ALAS_FRONTEND_DIR"):
            frontend.assert_called_once_with(application, environment["ALAS_FRONTEND_DIR"])
        else:
            frontend.assert_not_called()
        captured.frontend = frontend
        captured.uvicorn = modules["uvicorn"].run
        captured.uvicorn.assert_called_once_with(
            headless.app, host="0.0.0.0", port=22267,
            factory=True, proxy_headers=False,
        )
        modules["module.api.app"].create_app.assert_called_once_with(
            password=captured.password, runs=captured.runs,
        )
        self.assertIs(captured.application, application)
        self.assertEqual(captured.argv_at_uvicorn, argv)
        self.assertEqual(captured.argv, argv)
        self.assertNotIn("ALAS_WEBUI_PASSWORD", captured.environment)
        self.assertEqual(captured.cwd, repository)
        self.assertEqual(captured.first_import_path, str(repository))
        self.assertEqual(captured.git, "/usr/bin/git")
        self.assertEqual(captured.update["state"], "idle")
        self.assertEqual(config.file.read_bytes(), before_deploy)
        self.assertEqual(config.writes, 0)
        self.assert_no_legacy_updates(captured.service)
        return captured

    def test_multiprocessing_entry_reinstalls_adapters_without_starting_service_or_persisting_config(self):
        repository = self.base / "data" / "repository"
        repository.mkdir(parents=True)
        config = self.deploy_config("zh-CN-neko")
        before_file, before_config = config.file.read_bytes(), dict(config.config)
        service_type, service = new_update_service()
        modules = backend_modules()
        for name in ("module.webui", "module.webui.setting", "module.api.update_service", "uvicorn"):
            modules[name] = types.ModuleType(name)
        modules["module.webui"].__path__ = []
        modules["module.webui.setting"].State = types.SimpleNamespace(deploy_config=config)
        modules["module.api.update_service"].UpdateService = service_type
        modules["module.api.app"].create_app = mock.Mock(side_effect=AssertionError("worker must not create backend app"))
        modules["uvicorn"].run = mock.Mock(side_effect=AssertionError("worker must not start uvicorn"))
        with mock.patch.dict(sys.modules, modules), mock.patch.dict(
            os.environ, {"ALAS_DATA_DIR": str(repository.parent)}, clear=True
        ), mock.patch.object(sys, "path", list(sys.path)):
            runpy.run_path(str(SCRIPTS / "headless.py"), run_name="__mp_main__")
            self.assertEqual(Path.cwd(), repository)
            self.assertEqual(sys.path[0], str(repository))
            self.assertEqual(config.AdbExecutable, "/usr/bin/adb")
            self.assertEqual(config.GitExecutable, "/usr/bin/git")
            self.assertEqual(config.PythonExecutable, sys.executable)
            self.assertIs(config.EnableReload, False)
            self.assertEqual(service.check()["state"], "idle")
            self.assertIn("喵", service.check()["message"])
            self.assertIsNone(service.start_scheduler())
        modules["module.api.app"].create_app.assert_not_called()
        modules["uvicorn"].run.assert_not_called()
        self.assertEqual(config.writes, 0)
        self.assertEqual(config.config, before_config)
        self.assertEqual(config.file.read_bytes(), before_file)
        self.assert_no_legacy_updates(service)

    def test_factory_imports_pkg_resources_before_importing_backend_app(self):
        modules = backend_modules()
        application = object()
        modules["module.api.app"].create_app = mock.Mock(return_value=application)
        events = []
        original_import = builtins.__import__

        def compatibility_import(name):
            self.assertEqual(name, "module.device.pkg_resources")
            events.append("pkg_resources")
            return modules[name]

        def guarded_import(name, *args, **kwargs):
            if name == "module.api.app":
                self.assertEqual(events, ["pkg_resources"], "the compatibility shim must run before backend imports")
                events.append("api_app")
            return original_import(name, *args, **kwargs)

        with mock.patch.dict(sys.modules, modules), mock.patch.dict(
            os.environ, {}, clear=True
        ), mock.patch.object(sys, "argv", ["headless.py"]), mock.patch.object(
            headless.importlib, "import_module", side_effect=compatibility_import
        ) as compatibility, mock.patch.object(builtins, "__import__", new=guarded_import):
            self.assertIs(headless.app(), application)
        compatibility.assert_called_once_with("module.device.pkg_resources")
        self.assertEqual(events, ["pkg_resources", "api_app"])
        modules["module.api.app"].create_app.assert_called_once_with(password=None, runs=None)

    def test_factory_returns_frontend_installer_result_for_the_exact_directory(self):
        modules = backend_modules()
        application, installed = object(), object()
        modules["module.api.app"].create_app = mock.Mock(return_value=application)
        directory = str(self.base / "state 副本" / "frontends" / "fixture" / "source" / "dist")
        with mock.patch.dict(sys.modules, modules), mock.patch.dict(
            os.environ, {"ALAS_FRONTEND_DIR": directory}, clear=True
        ), mock.patch.object(sys, "argv", ["headless.py"]), mock.patch.object(
            headless, "install_frontend", return_value=installed
        ) as frontend:
            self.assertIs(headless.app(), installed)
        frontend.assert_called_once_with(application, directory)

    def test_uvicorn_factory_preserves_frontend_directory(self):
        directory = str(self.base / "state 副本" / "source" / "dist")
        captured = self.serve({"ALAS_FRONTEND_DIR": directory})
        self.assertEqual(captured.environment["ALAS_FRONTEND_DIR"], directory)
        self.assertEqual(captured.frontend.call_args.args[1], directory)

    def test_uvicorn_factory_preserves_explicit_password_and_run_argv_after_adapters(self):
        environment_password = "environment-secret-must-not-win"
        captured = self.serve({"ALAS_WEBUI_PASSWORD": environment_password}, [
            "--key", "p a$$ 密码", "--run", "Alas", "Nightly", "--unknown-option", "keep-me",
        ])
        self.assertEqual(captured.password, "p a$$ 密码")
        self.assertEqual(captured.runs, ["Alas", "Nightly"])
        self.assertNotIn(environment_password, str(captured.uvicorn.call_args))
        self.assertNotIn(environment_password, captured.argv_at_uvicorn)

    def test_uvicorn_factory_consumes_environment_password_without_command_line_exposure(self):
        password = "  environment p a$$ 密码  "
        captured = self.serve({"ALAS_WEBUI_PASSWORD": password}, ["--run", "Alas", "Nightly"])
        self.assertEqual(captured.password, password)
        self.assertEqual(captured.runs, ["Alas", "Nightly"])
        self.assertNotIn(password, str(captured.uvicorn.call_args))
        self.assertNotIn(password, captured.argv_at_uvicorn)
        self.assertNotIn("--key", captured.argv_at_uvicorn)

    def test_factory_cli_key_alias_and_explicit_empty_key_override_environment(self):
        for option, password in (("--key", "explicit-password"), ("-k", "alias-password"), ("--key", "")):
            with self.subTest(option=option, password=password):
                argv = ["headless.py", option, password, "--run", "Alas"]
                application = invoke_factory(argv, {"ALAS_WEBUI_PASSWORD": "environment-secret"})
                self.assertEqual(application.password, password)
                self.assertEqual(application.runs, ["Alas"])
                self.assertEqual(application.argv, argv)
                self.assertNotIn("ALAS_WEBUI_PASSWORD", application.environment)

    def test_factory_missing_or_empty_environment_password_uses_deploy_password_fallback(self):
        for environment in ({}, {"ALAS_WEBUI_PASSWORD": ""}):
            with self.subTest(environment=environment):
                application = invoke_factory(["headless.py"], environment)
                self.assertIsNone(application.password)
                self.assertIsNone(application.runs)
                self.assertNotIn("ALAS_WEBUI_PASSWORD", application.environment)


class ExecRequested(Exception):
    """Stop at execve without starting a process or pretending execve returned."""


class ContainerMainTests(TemporaryTestCase):
    def setUp(self):
        super().setUp()
        self.data = self.base / "data"
        self.repository = self.data / "repository"
        self.state = self.data / "state"
        self.repository.mkdir(parents=True)
        (self.repository / "gui.py").write_text("# isolated backend fixture\n", encoding="utf-8")
        self.python = self.state / "runtimes" / "fixture" / "bin" / "python"
        self.frontend = self.state / "frontends" / "fixture" / "source" / "dist"

    def launch(self, environment=None, arguments=(), from_sys_argv=False):
        environment = dict(environment or {}, ALAS_DATA_DIR=str(self.data))
        captured = types.SimpleNamespace(executed=False, returncode=None)
        pipeline = mock.Mock()

        def execve(executable, argv, child_environment):
            captured.executed = True
            captured.executable, captured.argv = executable, list(argv)
            captured.environment = dict(child_environment)
            captured.parent_environment = dict(os.environ)
            captured.cwd = Path.cwd()
            raise ExecRequested()

        with contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.dict(os.environ, environment, clear=True))
            stack.enter_context(mock.patch.object(sys, "argv", ["container.py"] + list(arguments)))
            stack.enter_context(mock.patch.object(container.Path, "home", return_value=self.base / "home"))
            stack.enter_context(mock.patch.object(container, "data_lock", side_effect=lambda _: contextlib.nullcontext()))
            captured.update = stack.enter_context(mock.patch.object(container, "update_repository", return_value="current"))
            captured.runtime = stack.enter_context(mock.patch.object(container, "prepare_runtime", return_value=self.python))
            captured.frontend = stack.enter_context(mock.patch.object(container, "prepare_frontend", return_value=self.frontend))
            captured.execve = stack.enter_context(mock.patch.object(container.os, "execve", side_effect=execve))
            captured.log = stack.enter_context(mock.patch.object(container, "log"))
            stack.enter_context(mock.patch.object(container.subprocess, "run", side_effect=AssertionError("unexpected real subprocess")))
            stack.enter_context(mock.patch.object(container.urllib.request, "build_opener", side_effect=AssertionError("unexpected network request")))
            for name in ("update", "runtime", "frontend", "execve"):
                pipeline.attach_mock(getattr(captured, name), name)
            try:
                captured.returncode = container.main(None if from_sys_argv else list(arguments))
            except ExecRequested:
                pass
        captured.pipeline = pipeline.mock_calls
        return captured

    def assert_executed(self, captured):
        self.assertTrue(captured.executed, captured.log.mock_calls)
        captured.execve.assert_called_once()
        self.assertEqual(captured.executable, str(self.python))
        self.assertEqual(captured.argv[:3], [str(self.python), "-u", str(SCRIPTS / "headless.py")])
        self.assertEqual(captured.cwd, self.repository)
        self.assertNotIn("ALAS_WEBUI_PASSWORD_FILE", captured.environment)
        self.assertEqual(captured.environment["ALAS_FRONTEND_DIR"], str(self.frontend))

    @staticmethod
    def factory_arguments(captured):
        return invoke_factory(captured.argv[2:], captured.environment)

    def test_prepares_then_executes_headless_with_explicit_startup_arguments(self):
        arguments = ["--run", "Alas", "Nightly", "--unknown-option", "preserved"]
        environment = {
            "ALAS_REPO_URL": "  https://selected.example.invalid/alas.git  ",
            "ALAS_REPO_BRANCH": "  selected-branch  ",
            "ALAS_AUTO_UPDATE": "false",
        }
        captured = self.launch(environment, arguments)
        self.assert_executed(captured)
        self.assertEqual(captured.argv[3:], arguments)
        captured.update.assert_called_once_with(
            self.repository, self.state, "https://selected.example.invalid/alas.git",
            "selected-branch", False,
        )
        captured.runtime.assert_called_once_with(self.repository, self.state)
        captured.frontend.assert_called_once_with(self.repository, self.state, self.python)
        self.assertEqual([call[0] for call in captured.pipeline], ["update", "runtime", "frontend", "execve"])
        self.assertEqual(self.factory_arguments(captured).runs, ["Alas", "Nightly"])

    def test_environment_password_uses_child_environment_without_command_line_injection(self):
        password = "  p a$$ 密码  "
        captured = self.launch({
            "ALAS_WEBUI_PASSWORD": password,
            "ALAS_WEBUI_PASSWORD_FILE": "",
            "ALAS_REPO_BRANCH": "container-main",
            "KEEP_SETTING": "keep-me",
            "PATH": "original-tools",
            "PYTHONHOME": "host-python-home",
            "PYTHONPATH": "host-python-path",
            "CONDA_PREFIX": "host-conda",
            "CONDA_DEFAULT_ENV": "host-environment",
        }, ["--run", "Alas"])
        self.assert_executed(captured)
        self.assertEqual(captured.argv[3:], ["--run", "Alas"])
        self.assertNotIn(password, captured.argv)
        self.assertEqual(captured.environment["ALAS_WEBUI_PASSWORD"], password)
        application = self.factory_arguments(captured)
        self.assertEqual(application.password, password)
        self.assertEqual(application.runs, ["Alas"])
        self.assertNotIn("ALAS_WEBUI_PASSWORD", application.environment)
        self.assertEqual(captured.parent_environment["ALAS_WEBUI_PASSWORD"], password)
        self.assertEqual(captured.environment["KEEP_SETTING"], "keep-me")
        self.assertEqual(captured.environment["ALAS_REPO_BRANCH"], "container-main")
        for name in ("PYTHONHOME", "PYTHONPATH", "CONDA_PREFIX", "CONDA_DEFAULT_ENV"):
            self.assertNotIn(name, captured.environment)
        self.assertEqual(captured.environment["VIRTUAL_ENV"], str(self.python.parent.parent))
        self.assertEqual(captured.environment["ALAS_PYTHON"], str(self.python))
        self.assertEqual(captured.environment["PATH"], str(self.python.parent) + os.pathsep + "original-tools")
        self.assertNotIn(password, str(captured.log.mock_calls))

    def test_password_file_overrides_environment_and_preserves_spaces_and_unicode(self):
        password_file = self.base / "password.txt"
        original = "  file p äss 密码  \r\n\r\n".encode("utf-8")
        password_file.write_bytes(original)
        captured = self.launch({
            "ALAS_WEBUI_PASSWORD": "environment-password-must-not-win",
            "ALAS_WEBUI_PASSWORD_FILE": str(password_file),
        }, ["--run", "Alas", "Nightly"])
        self.assert_executed(captured)
        self.assertEqual(captured.argv[3:], ["--run", "Alas", "Nightly"])
        self.assertEqual(captured.environment["ALAS_WEBUI_PASSWORD"], "  file p äss 密码  ")
        application = self.factory_arguments(captured)
        self.assertEqual(application.password, "  file p äss 密码  ")
        self.assertEqual(application.runs, ["Alas", "Nightly"])
        self.assertNotIn("ALAS_WEBUI_PASSWORD", application.environment)
        self.assertNotIn("environment-password-must-not-win", captured.environment.values())
        self.assertEqual(captured.parent_environment["ALAS_WEBUI_PASSWORD_FILE"], str(password_file))
        self.assertEqual(password_file.read_bytes(), original)
        self.assertNotIn("file p äss", str(captured.log.mock_calls))

    def test_empty_password_file_takes_precedence_over_environment_without_injecting_key(self):
        password_file = self.base / "empty-password.txt"
        password_file.write_bytes(b"\r\n\n")
        captured = self.launch({
            "ALAS_WEBUI_PASSWORD": "environment-password-must-not-win",
            "ALAS_WEBUI_PASSWORD_FILE": str(password_file),
        })
        self.assert_executed(captured)
        self.assertEqual(captured.argv[3:], [])
        self.assertNotIn("ALAS_WEBUI_PASSWORD", captured.environment)
        application = self.factory_arguments(captured)
        # None lets create_app select deploy.yaml's Password; an empty password
        # file suppresses the environment password without disabling auth.
        self.assertIsNone(application.password)
        self.assertNotIn("ALAS_WEBUI_PASSWORD", application.environment)

    def test_absent_or_empty_password_preserves_sys_argv_and_backend_password_fallback(self):
        for environment in ({}, {"ALAS_WEBUI_PASSWORD": ""}):
            with self.subTest(environment=environment):
                arguments = ["--run", "Alas", "Nightly"]
                captured = self.launch(environment, arguments, from_sys_argv=True)
                self.assert_executed(captured)
                self.assertEqual(captured.argv[3:], arguments)
                application = self.factory_arguments(captured)
                self.assertIsNone(application.password)
                self.assertEqual(application.runs, ["Alas", "Nightly"])
                self.assertNotIn("ALAS_WEBUI_PASSWORD", captured.environment)
                self.assertNotIn("ALAS_WEBUI_PASSWORD", application.environment)

    def test_explicit_cli_key_is_forwarded_and_overrides_environment_in_factory(self):
        environment_password = "environment-password-must-not-win"
        arguments = ["--key", "explicit-cli-password", "--run", "Alas", "Nightly"]
        captured = self.launch({"ALAS_WEBUI_PASSWORD": environment_password}, arguments)
        self.assert_executed(captured)
        self.assertEqual(captured.argv[3:], arguments)
        self.assertNotIn(environment_password, captured.argv)
        application = self.factory_arguments(captured)
        self.assertEqual(application.password, "explicit-cli-password")
        self.assertEqual(application.runs, ["Alas", "Nightly"])
        self.assertNotIn("ALAS_WEBUI_PASSWORD", application.environment)

    def test_prepared_frontend_directory_overrides_inherited_directory_without_mutation(self):
        inherited = "unrelated-host-frontend"
        captured = self.launch({"ALAS_FRONTEND_DIR": inherited})
        self.assert_executed(captured)
        self.assertEqual(captured.parent_environment["ALAS_FRONTEND_DIR"], inherited)
        application = self.factory_arguments(captured)
        self.assertEqual(application.frontend_directory, str(self.frontend))
        self.assertEqual(application.environment["ALAS_FRONTEND_DIR"], str(self.frontend))

    def test_cli_password_and_explicit_empty_key_override_both_secret_file_and_environment(self):
        password_file = self.base / "password.txt"
        password_file.write_bytes(b"secret-file-password\r\n")
        cases = [(["--key", "cli-password"], "cli-password"),
                 (["-k", "alias-password"], "alias-password"),
                 (["--key=equals-password"], "equals-password"),
                 (["--key", ""], "")]
        for options, expected in cases:
            with self.subTest(options=options):
                arguments = options + ["--run", "Alas", "Nightly"]
                captured = self.launch({
                    "ALAS_WEBUI_PASSWORD": "environment-password",
                    "ALAS_WEBUI_PASSWORD_FILE": str(password_file),
                }, arguments)
                self.assert_executed(captured)
                self.assertEqual(captured.argv[3:], arguments)
                self.assertEqual(captured.environment["ALAS_WEBUI_PASSWORD"], "secret-file-password")
                application = self.factory_arguments(captured)
                self.assertEqual(application.password, expected)
                self.assertEqual(application.runs, ["Alas", "Nightly"])
                self.assertNotIn("ALAS_WEBUI_PASSWORD", application.environment)
                self.assertEqual(password_file.read_bytes(), b"secret-file-password\r\n")

    def test_unreadable_password_file_fails_without_exec_or_environment_password_fallback(self):
        missing = self.base / "private" / "missing-password.txt"
        password = "environment-password-must-not-be-used"
        captured = self.launch({
            "ALAS_WEBUI_PASSWORD": password,
            "ALAS_WEBUI_PASSWORD_FILE": str(missing),
        })
        self.assertFalse(captured.executed)
        self.assertEqual(captured.returncode, 1)
        captured.execve.assert_not_called()
        self.assertNotIn(password, str(captured.log.mock_calls))
        self.assertNotIn(str(missing), str(captured.log.mock_calls))


if __name__ == "__main__":
    unittest.main()
