"""Offline uv container contracts; no dependency downloads or real backend imports.

Run: python -B -m unittest discover -s tests/python -p test_container_uv.py -v
Subprocesses are replaced at the container.run boundary. Real local Git safety
coverage remains in test_container.py; these tests protect the environment
migration and execute the production OCR probe with controlled module doubles.
"""
import contextlib
import importlib.util
import os
from pathlib import Path
import sys
import tempfile
import types
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "docker" / "linux-arm64"
SPEC = importlib.util.spec_from_file_location("launcher_uv_container_test_subject", str(SCRIPTS / "container.py"))
container = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(container)


class RuntimeTestCase(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="alas-container-uv-")
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name).resolve()
        self.repository = self.base / "data" / "repository"
        self.state = self.base / "data" / "state"
        self.image = self.base / "image"
        self.repository.mkdir(parents=True)
        self.image.mkdir()
        self.write(self.repository, "pyproject.toml", '[project]\nname="runtime-fixture"\nversion="0.1.0"\nrequires-python=">=3.14.6,<3.14.14"\ndependencies=["onnxruntime==1.27.0"]\n')
        self.write(self.repository, "uv.lock", 'version=1\nrevision=5\nrequires-python=">=3.14.6, <3.14.14"\n')
        self.write(self.image, "runtime.json", '{"python": ">=3.14.6,<3.14.14", "uv": "0.13.5"}\n')
        self.write(self.image, "container.py", "# image bootstrap fixture\n")
        self.write(self.image, "probe_runtime.py", "# image probe fixture\n")
        self.addCleanup(mock.patch.stopall)
        mock.patch.object(container, "HERE", self.image).start()
        mock.patch.object(container.platform, "machine", return_value="aarch64").start()

    @staticmethod
    def write(root, relative, text):
        destination = root / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(text.encode("utf-8"))
        return destination

    @staticmethod
    def contents(root):
        return {path.relative_to(root).as_posix(): path.read_bytes() for path in root.rglob("*") if path.is_file()}

    @staticmethod
    def python_path(environment):
        return environment / ("Scripts/python.exe" if os.name == "nt" else "bin/python")

    def fingerprint(self):
        return container.runtime_fingerprint(self.repository)

    def run_runtime(self, fail=None, environment=None, before_run=None):
        """Stand in for uv creating an environment, then run the real pipeline."""
        calls = []

        def run(command, cwd=None, env=None):
            entry = types.SimpleNamespace(command=list(command), cwd=Path(cwd) if cwd else None, environment=dict(env or {}))
            calls.append(entry)
            if len(calls) == 1:
                destination = Path(entry.environment["UV_PROJECT_ENVIRONMENT"])
                self.python_path(destination).parent.mkdir(parents=True, exist_ok=True)
                self.python_path(destination).write_bytes(b"isolated-python-fixture")
            if before_run:
                before_run(entry, len(calls))
            if fail == len(calls):
                raise container.BootstrapError("isolated sync/probe failure")

        with mock.patch.dict(os.environ, environment or {}, clear=True), mock.patch.object(container, "run", side_effect=run), mock.patch.object(container, "log"):
            result = container.prepare_runtime(self.repository, self.state)
        return result, calls


class RuntimeFingerprintTests(RuntimeTestCase):
    def test_uv_project_requires_both_declaration_and_lock_even_when_legacy_file_exists(self):
        self.write(self.repository, "requirements.txt", "mxnet==1.6.0\n")
        for required in ("pyproject.toml", "uv.lock"):
            with self.subTest(required=required):
                source = self.repository / required
                original = source.read_bytes()
                source.unlink()
                with mock.patch.object(container, "run", side_effect=AssertionError("must not install legacy dependencies")):
                    with self.assertRaises(container.BootstrapError):
                        container.prepare_runtime(self.repository, self.state)
                source.write_bytes(original)

    def test_declaration_and_lock_content_changes_select_new_fingerprints(self):
        original = self.fingerprint()
        for name in ("pyproject.toml", "uv.lock"):
            with self.subTest(file=name):
                path = self.repository / name
                before = path.read_bytes()
                path.write_bytes(before + b"# dependency changed\n")
                self.assertNotEqual(self.fingerprint(), original)
                path.write_bytes(before)
                self.assertEqual(self.fingerprint(), original)

    def test_optional_uv_config_and_python_request_presence_and_contents_are_hashed(self):
        for name in ("uv.toml", ".python-version"):
            with self.subTest(file=name):
                absent = self.fingerprint()
                path = self.write(self.repository, name, "")
                empty = self.fingerprint()
                self.assertNotEqual(empty, absent, "missing and empty project files differ")
                path.write_bytes(b"first-request\n")
                first = self.fingerprint()
                self.assertNotEqual(first, empty)
                path.write_bytes(b"second-request\n")
                self.assertNotEqual(self.fingerprint(), first)
                path.unlink()
                self.assertEqual(self.fingerprint(), absent)

    def test_image_runtime_contract_and_probe_changes_invalidate_environment(self):
        original = self.fingerprint()
        (self.image / "container.py").write_text("# log changes only")
        self.assertEqual(self.fingerprint(), original)
        for name in ("runtime.json", "probe_runtime.py"):
            with self.subTest(file=name):
                path = self.image / name
                before = path.read_bytes()
                path.write_bytes(before + b"\n")
                self.assertNotEqual(self.fingerprint(), original)
                path.write_bytes(before)
                self.assertEqual(self.fingerprint(), original)

    def test_architecture_interpreter_identity_and_version_are_part_of_fingerprint(self):
        original = self.fingerprint()
        with mock.patch.object(container.platform, "machine", return_value="x86_64"):
            self.assertNotEqual(self.fingerprint(), original)
        alternate = self.write(self.base, "another-python", "another interpreter\n")
        with mock.patch.object(container.sys, "executable", str(alternate)):
            self.assertNotEqual(self.fingerprint(), original)
        with mock.patch.object(container.sys, "version", "3.14.10 (new image build)"):
            self.assertNotEqual(self.fingerprint(), original)

    def test_legacy_requirements_and_user_sources_do_not_drive_modern_environment(self):
        original = self.fingerprint()
        self.write(self.repository, "requirements.txt", "mxnet==1.6.0\n")
        self.write(self.repository, "module/task.py", "# user source\n")
        self.write(self.repository, ".venv/keep", "old user environment\n")
        self.assertEqual(self.fingerprint(), original)
        self.write(self.repository, "requirements.txt", "unused and not valid requirements\n")
        self.assertEqual(self.fingerprint(), original)


class UvEnvironmentTests(RuntimeTestCase):
    def test_sync_environment_clears_external_uv_and_python_overrides(self):
        destination = self.state / "runtimes" / "uv-private"
        external = {
            "UV_FROZEN": "1", "uv_offline": "1", "Uv_Project_Environment": "external-venv",
            "UV_CONFIG_FILE": "external.toml", "UV_PYTHON": "wrong-python",
            "UV_PYTHON_INSTALL_DIR": "system-python", "UV_INDEX_URL": "unrelated-index",
            "PYTHONHOME": "system-home", "PYTHONPATH": "system-path", "VIRTUAL_ENV": "active-env",
            "CONDA_PREFIX": "old-conda", "CONDA_DEFAULT_ENV": "old-default",
            "HTTPS_PROXY": "http://proxy.example.invalid:1080", "KEEP_SETTING": "keep-me",
        }
        with mock.patch.dict(os.environ, external, clear=True):
            before = dict(os.environ)
            result = container.uv_environment(destination)
            self.assertEqual(dict(os.environ), before, "must not mutate the bootstrap process environment")
        for name in ("UV_FROZEN", "UV_OFFLINE", "UV_CONFIG_FILE", "UV_PYTHON", "UV_INDEX_URL"):
            self.assertNotIn(name, {key.upper() for key in result})
        for name in ("PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV", "CONDA_PREFIX", "CONDA_DEFAULT_ENV"):
            self.assertNotIn(name, result)
        self.assertEqual(result["UV_PROJECT_ENVIRONMENT"], str(destination))
        self.assertEqual(result["UV_PYTHON_DOWNLOADS"], "never")
        self.assertEqual(result["UV_PYTHON_INSTALL_BIN"], "0")
        self.assertEqual(result["UV_PYTHON_INSTALL_REGISTRY"], "0")
        self.assertEqual(result["UV_LINK_MODE"], "copy")
        self.assertEqual(result["HTTPS_PROXY"], external["HTTPS_PROXY"])
        self.assertEqual(result["KEEP_SETTING"], "keep-me")
        cache = Path(result["UV_CACHE_DIR"]).resolve()
        self.assertIn((self.base / "data").resolve(), cache.parents)
        self.assertNotIn(self.repository, cache.parents)


class PrepareRuntimeTests(RuntimeTestCase):
    def test_modern_sync_never_reads_legacy_requirements_and_preserves_source_and_old_environments(self):
        legacy = self.repository / "requirements.txt"
        legacy.write_bytes(b"\xff\xfe\x00not-a-modern-lock")
        self.write(self.repository, "module/unfinished.py", "# user development\n")
        self.write(self.repository, "toolkit/python/keep", "legacy toolkit\n")
        self.write(self.repository, ".venv/keep", "developer environment\n")
        old = self.state / "runtimes" / "legacy-environment"
        self.write(old, "keep", "previous runtime and cache\n")
        before = self.contents(self.repository)
        old_before = self.contents(old)
        read_bytes, read_text = Path.read_bytes, Path.read_text

        def guarded_bytes(path, *args, **kwargs):
            if path == legacy:
                raise AssertionError("legacy requirements must not be read")
            return read_bytes(path, *args, **kwargs)

        def guarded_text(path, *args, **kwargs):
            if path == legacy:
                raise AssertionError("legacy requirements must not be read")
            return read_text(path, *args, **kwargs)

        with mock.patch.object(Path, "read_bytes", autospec=True, side_effect=guarded_bytes), mock.patch.object(Path, "read_text", autospec=True, side_effect=guarded_text):
            python, calls = self.run_runtime()
        self.assertEqual(self.contents(self.repository), before)
        self.assertEqual(self.contents(old), old_before)
        self.assertTrue(python.is_file())
        self.assertIn(self.state / "runtimes", python.parents)
        self.assertTrue(python.parent.parent.name.startswith("uv-"))
        self.assertEqual(len(calls), 2)

    def test_locked_sync_uses_project_python_and_private_environment_before_probe(self):
        observed_markers = []

        def inspect_call(entry, count):
            destination = Path(entry.environment["UV_PROJECT_ENVIRONMENT"]) if count == 1 else Path(entry.command[0]).parent.parent
            observed_markers.append((destination / ".ready").exists())

        python, calls = self.run_runtime(before_run=inspect_call)
        sync, probe = calls
        self.assertEqual(Path(sync.command[0]), container.UV)
        self.assertEqual(sync.command[1], "sync")
        for option in ("--locked", "--no-dev", "--no-default-groups", "--no-install-project", "--no-install-workspace", "--no-python-downloads"):
            self.assertIn(option, sync.command)
        for forbidden in ("--frozen", "--active", "--upgrade", "pip", "requirements.txt"):
            self.assertNotIn(forbidden, sync.command)
        self.assertEqual(sync.command[sync.command.index("--python") + 1], sys.executable)
        self.assertEqual(Path(sync.command[sync.command.index("--project") + 1]), self.repository)
        self.assertEqual(sync.cwd, self.repository)
        destination = python.parent.parent
        self.assertEqual(Path(sync.environment["UV_PROJECT_ENVIRONMENT"]), destination)
        self.assertEqual(probe.command, [str(python), "-B", str(self.image / "probe_runtime.py")])
        self.assertEqual(probe.cwd, self.repository)
        self.assertEqual(probe.environment["VIRTUAL_ENV"], str(destination))
        self.assertEqual(probe.environment["ALAS_PYTHON"], str(python))
        self.assertEqual(observed_markers, [False, False], "ready must not exist before both gates pass")
        self.assertEqual((destination / ".ready").read_text(encoding="utf-8").strip(), "ready")

    def test_ready_runtime_still_syncs_locked_dependencies_and_reexecutes_probe(self):
        python, _ = self.run_runtime()
        marker = python.parent.parent / ".ready"
        self.assertTrue(marker.is_file())
        seen = []
        again, calls = self.run_runtime(before_run=lambda entry, count: seen.append(marker.exists()))
        self.assertEqual(again, python)
        self.assertEqual(len(calls), 2)
        self.assertEqual(seen, [False, False])
        self.assertTrue(marker.is_file())

    def test_sync_or_probe_failure_removes_ready_marker_without_deleting_existing_runtime(self):
        for step in (1, 2):
            with self.subTest(failing_gate=step):
                python, _ = self.run_runtime()
                destination = python.parent.parent
                marker = destination / ".ready"
                sentinel = self.write(destination, "user-cache/keep", "preserve incomplete runtime\n")
                with self.assertRaises(container.BootstrapError):
                    self.run_runtime(fail=step)
                self.assertFalse(marker.exists())
                self.assertTrue(python.exists())
                self.assertEqual(sentinel.read_text(encoding="utf-8"), "preserve incomplete runtime\n")

    def test_new_lock_selects_new_runtime_and_leaves_previous_environment_intact(self):
        previous, _ = self.run_runtime()
        sentinel = self.write(previous.parent.parent, "cache/keep", "previous installed packages\n")
        self.write(self.repository, "uv.lock", 'version=1\n# updated lock contents\n')
        current, _ = self.run_runtime()
        self.assertNotEqual(current, previous)
        self.assertTrue(previous.is_file())
        self.assertTrue((previous.parent.parent / ".ready").is_file())
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "previous installed packages\n")


if __name__ == "__main__":
    unittest.main()
