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
        for name in ("runtime.json", "container.py", "probe_runtime.py"):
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


class ProbeRuntimeTests(unittest.TestCase):
    """Execute the production probe; fake modules stand in for native libraries."""
    MODELS = ("azur_lane", "azur_lane_jp", "cnocr", "jp", "tw")

    def setUp(self):
        spec = importlib.util.spec_from_file_location("launcher_uv_probe_test_subject", str(SCRIPTS / "probe_runtime.py"))
        self.probe = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.probe)
        temporary = tempfile.TemporaryDirectory(prefix="alas-onnx-probe-")
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name).resolve()
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(self.base)

    def execute_probe(self, *, missing_module=None, bad_model=None, model_error=None, modern=False,
                      wrong_output=None, providers=None, bad_session=False, image_roundtrip=True,
                      pydantic_version="2.13.4"):
        pixels, rgb, sample = object(), object(), object()
        np = types.SimpleNamespace(
            uint8=object(),
            arange=mock.Mock(return_value=types.SimpleNamespace(reshape=mock.Mock(return_value=pixels))),
            array_equal=mock.Mock(side_effect=lambda actual, expected: actual is expected),
            full=mock.Mock(return_value=sample),
        )
        cv2 = types.SimpleNamespace(COLOR_BGR2RGB=object(), __version__="5.0.0",
                                   cvtColor=mock.Mock(return_value=rgb))
        frame = types.SimpleNamespace(to_ndarray=mock.Mock(return_value=rgb if image_roundtrip else object()))
        av = types.SimpleNamespace(VideoFrame=types.SimpleNamespace(from_ndarray=mock.Mock(return_value=frame)))
        imports, inferred = [], []
        models = types.SimpleNamespace()

        class InferenceSession:
            pass

        def new_model(name):
            model = types.SimpleNamespace()

            def infer(image):
                self.assertIs(image, sample)
                inferred.append(name)
                if name == bad_model and model_error:
                    raise model_error
                session = types.SimpleNamespace() if name == bad_model and bad_session else InferenceSession()
                session.get_providers = mock.Mock(
                    return_value=providers if name == bad_model and providers is not None else ["CPUExecutionProvider"])
                if modern:
                    engine = types.SimpleNamespace(session=session)
                    model.model = types.SimpleNamespace(text_rec=types.SimpleNamespace(session=engine))
                else:
                    model._session = session
                if name == bad_model and wrong_output is not None:
                    return wrong_output
                return "12" if modern else ["1", "2"]

            model.atomic_ocr_for_single_line = mock.Mock(side_effect=infer)
            return model

        for name in self.MODELS:
            setattr(models, name, new_model(name))
        modules = {name: types.SimpleNamespace() for name in (
            "module.device.pkg_resources", "uvicorn", "starlette", "scipy", "pandas", "PIL", "adbutils",
            "uiautomator2", "yaml", "rich", "psutil", "module.api.app",
        )}
        modules.update({"numpy": np, "cv2": cv2, "av": av,
                        "pydantic": types.SimpleNamespace(__version__=pydantic_version),
                        "onnxruntime": types.SimpleNamespace(__version__="1.27.0", InferenceSession=InferenceSession),
                        "module.ocr.models": types.SimpleNamespace(OCR_MODEL=models)})
        if modern:
            def cpu_models(*, config):
                self.assertEqual(config.Optimization_OcrBackend, "onnxruntime")
                self.assertEqual(config.Optimization_OcrDevice, "cpu")
                self.assertIs(config.Optimization_OcrWindowsMlVendorEp, False)
                return models

            modules["module.ocr.models"] = types.SimpleNamespace(
                OCR_MODEL=types.SimpleNamespace(config=None), OcrModel=cpu_models)
            modules["module.ocr.settings"] = types.SimpleNamespace(OcrConfig=lambda config: config)

        def import_module(name):
            imports.append(name)
            if name == missing_module:
                raise ImportError("isolated missing package: " + name)
            if name in ("adbutils", "uiautomator2", "module.api.app"):
                self.assertEqual(imports[0], "module.device.pkg_resources")
            if name not in modules:
                raise AssertionError("unexpected real or legacy import: " + name)
            return modules[name]

        with mock.patch.object(self.probe.importlib, "import_module", side_effect=import_module), mock.patch.object(sys, "path", list(sys.path)):
            result = self.probe.run_probe()
        return types.SimpleNamespace(result=result, imports=imports, inferred=inferred,
                                     models=models, np=np, cv2=cv2, av=av, frame=frame, rgb=rgb, pixels=pixels)

    def test_probe_loads_device_compatibility_then_api_and_infers_all_five_cpu_models(self):
        checked = self.execute_probe()
        self.assertEqual(checked.imports[0], "module.device.pkg_resources")
        self.assertLess(checked.imports.index("module.api.app"), checked.imports.index("module.ocr.models"))
        self.assertNotIn("mxnet", checked.imports)
        self.assertNotIn("cnocr", checked.imports)
        self.assertEqual(checked.inferred, list(self.MODELS))
        self.assertEqual(set(checked.result["models"]), set(self.MODELS))
        for name in self.MODELS:
            self.assertEqual(checked.result["models"][name]["inference"], "passed")
            self.assertIn("CPUExecutionProvider", checked.result["models"][name]["providers"])
            getattr(checked.models, name).atomic_ocr_for_single_line.assert_called_once()
        checked.np.full.assert_called_once_with((32, 96), 255, dtype=checked.np.uint8)
        checked.cv2.cvtColor.assert_called_once_with(checked.pixels, checked.cv2.COLOR_BGR2RGB)
        checked.av.VideoFrame.from_ndarray.assert_called_once_with(checked.rgb, format="rgb24")
        checked.frame.to_ndarray.assert_called_once_with(format="rgb24")

    def test_configurable_probe_reads_each_recognition_session_after_inference(self):
        checked = self.execute_probe(modern=True)
        self.assertEqual(checked.inferred, list(self.MODELS))
        for name in self.MODELS:
            model = getattr(checked.models, name)
            model.atomic_ocr_for_single_line.assert_called_once()
            model.model.text_rec.session.session.get_providers.assert_called_once_with()
            self.assertEqual(checked.result["models"][name],
                             {"inference": "passed", "providers": ["CPUExecutionProvider"]})

    def test_configurable_model_rejects_missing_cpu_or_wrong_output_contract(self):
        with self.assertRaisesRegex(RuntimeError, "CPU provider missing: jp"):
            self.execute_probe(modern=True, bad_model="jp", providers=["CUDAExecutionProvider"])
        for invalid in (["1", "2"], 12, b"12"):
            with self.subTest(output=invalid), self.assertRaisesRegex(RuntimeError, "incompatible type: tw"):
                self.execute_probe(modern=True, bad_model="tw", wrong_output=invalid)

    def test_provider_shaped_object_cannot_replace_an_onnx_session(self):
        for modern in (False, True):
            with self.subTest(modern=modern), self.assertRaisesRegex(RuntimeError, "session unavailable: cnocr"):
                self.execute_probe(modern=modern, bad_model="cnocr", bad_session=True)

    def test_missing_required_runtime_or_compatibility_module_aborts_probe(self):
        for name in ("module.device.pkg_resources", "onnxruntime", "module.api.app"):
            with self.subTest(missing_module=name), self.assertRaises(ImportError):
                self.execute_probe(missing_module=name)

    def test_image_roundtrip_or_pydantic_one_aborts_probe(self):
        with self.assertRaisesRegex(RuntimeError, "roundtrip"):
            self.execute_probe(image_roundtrip=False)
        with self.assertRaisesRegex(RuntimeError, "Pydantic 2"):
            self.execute_probe(pydantic_version="1.10.2")

    def test_any_missing_or_invalid_model_aborts_instead_of_reporting_import_only_success(self):
        for modern in (False, True):
            for name in self.MODELS:
                with self.subTest(model=name, modern=modern), self.assertRaisesRegex(RuntimeError, "model unavailable"):
                    self.execute_probe(modern=modern, bad_model=name, model_error=RuntimeError("model unavailable"))

    def test_each_model_requires_cpu_provider_and_list_of_string_output(self):
        for name in self.MODELS:
            with self.subTest(model=name, reason="CPU"), self.assertRaisesRegex(RuntimeError, "CPU provider"):
                self.execute_probe(bad_model=name, providers=["CUDAExecutionProvider"])
            for invalid in ("12", [1, 2], ["1", None]):
                with self.subTest(model=name, output=invalid), self.assertRaisesRegex(RuntimeError, "incompatible type"):
                    self.execute_probe(bad_model=name, wrong_output=invalid)


if __name__ == "__main__":
    unittest.main()
