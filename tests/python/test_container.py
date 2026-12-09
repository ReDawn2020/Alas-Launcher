"""Container bootstrap tests using only temporary local repositories.

Run: python -B -m unittest discover -s tests/python -p test_container.py -v
No backend, emulator, dependency installation or network service is started.
"""
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "launcher_container_test_subject", str(ROOT / "docker" / "linux-arm64" / "container.py")
)
container = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(container)


class TemporaryTestCase(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="alas-container-test-")
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name)

    @staticmethod
    def write(root, relative, content):
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content.encode("utf-8"))
        return path


@unittest.skipUnless(shutil.which("git"), "Git is required for local repository tests")
class RepositoryUpdateTests(TemporaryTestCase):
    def setUp(self):
        super().setUp()
        environment = mock.patch.dict(os.environ, {
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_COUNT": "0",
            "GIT_TERMINAL_PROMPT": "0",
            "GIT_AUTHOR_NAME": "Container Test",
            "GIT_AUTHOR_EMAIL": "container-test@example.invalid",
            "GIT_COMMITTER_NAME": "Container Test",
            "GIT_COMMITTER_EMAIL": "container-test@example.invalid",
        })
        environment.start()
        self.addCleanup(environment.stop)
        self.remote = self.base / "remote.git"
        self.seed = self.base / "seed"
        self.repository = self.base / "data" / "repository"
        self.state = self.base / "data" / "state"
        self.remote.mkdir()
        self.seed.mkdir()
        self.git(self.remote, "init", "--bare", "--initial-branch=main")
        self.git(self.seed, "init", "--initial-branch=main")
        self.write(self.seed, "gui.py", "# isolated backend fixture\n")
        self.write(self.seed, "tracked.txt", "initial\n")
        self.commit(self.seed, "initial")
        self.git(self.seed, "remote", "add", "origin", str(self.remote))
        self.git(self.seed, "push", "origin", "main")

    def git(self, root, *arguments):
        result = subprocess.run(
            ["git", "-c", "core.hooksPath=", "-C", str(root)] + list(arguments),
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stderr.decode("utf-8", "replace"))
        return result.stdout.decode("utf-8", "replace").strip()

    def commit(self, root, message):
        self.git(root, "add", "--all")
        self.git(root, "commit", "-m", message)
        return self.git(root, "rev-parse", "HEAD")

    def clone(self):
        self.assertEqual(self.update(), "cloned")
        return self.git(self.repository, "rev-parse", "HEAD")

    def update(self, url=None, branch="main", auto_update=True):
        return container.update_repository(
            self.repository, self.state,
            str(self.remote) if url is None else url, branch, auto_update,
        )

    def publish(self, relative="incoming.txt", content="remote change\n", branch="main", remote="origin"):
        self.write(self.seed, relative, content)
        revision = self.commit(self.seed, "publish " + relative)
        self.git(self.seed, "push", remote, "HEAD:refs/heads/" + branch)
        return revision

    def snapshot(self):
        return (
            self.git(self.repository, "rev-parse", "HEAD"),
            self.git(self.repository, "status", "--porcelain=v1", "--untracked-files=all"),
            (self.repository / ".git" / "config").read_bytes(),
        )

    def test_first_clone_accepts_an_existing_empty_destination(self):
        self.repository.mkdir(parents=True)
        self.assertEqual(self.update(), "cloned")
        self.assertEqual((self.repository / "gui.py").read_text(encoding="utf-8"),
                         "# isolated backend fixture\n")
        self.assertEqual(self.git(self.repository, "branch", "--show-current"), "main")
        self.assertEqual(self.git(self.repository, "remote", "get-url", "origin"), str(self.remote))
        self.assertEqual(self.git(self.repository, "status", "--porcelain"), "")

    def test_missing_destination_is_cloned_and_current_origin_can_be_reused(self):
        revision = self.clone()
        self.assertEqual(self.update(url="", branch=""), "current")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), revision)

    def test_failed_initial_clone_without_gui_preserves_empty_destination(self):
        self.git(self.seed, "checkout", "-b", "not-alas")
        (self.seed / "gui.py").unlink()
        self.commit(self.seed, "remove backend entry")
        self.git(self.seed, "push", "origin", "not-alas")
        self.repository.mkdir(parents=True)
        with self.assertRaises(container.BootstrapError):
            self.update(branch="not-alas")
        self.assertTrue(self.repository.is_dir())
        self.assertEqual(list(self.repository.iterdir()), [])

    def test_clean_fast_forward_from_selected_remote_preserves_origin(self):
        self.clone()
        before_config = (self.repository / ".git" / "config").read_bytes()
        alternate = self.base / "alternate.git"
        alternate.mkdir()
        self.git(alternate, "init", "--bare", "--initial-branch=main")
        self.git(self.seed, "remote", "add", "alternate", str(alternate))
        expected = self.publish(remote="alternate")
        self.assertEqual(self.update(url=str(alternate)), "updated")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), expected)
        self.assertEqual((self.repository / "incoming.txt").read_text(encoding="utf-8"), "remote change\n")
        self.assertEqual((self.repository / ".git" / "config").read_bytes(), before_config)
        self.assertEqual(self.git(self.repository, "remote", "get-url", "origin"), str(self.remote))
        self.assertEqual(self.update(url=str(alternate)), "current")

    def test_tracked_local_changes_skip_update_without_overwriting(self):
        self.clone()
        self.publish(relative="tracked.txt", content="remote tracked change\n")
        local = self.write(self.repository, "tracked.txt", "my unfinished changes\n")
        before = self.snapshot()
        self.assertEqual(self.update(), "dirty")
        self.assertEqual(self.snapshot(), before)
        self.assertEqual(local.read_text(encoding="utf-8"), "my unfinished changes\n")

    def test_untracked_local_changes_skip_update_without_deleting(self):
        self.clone()
        self.publish()
        local = self.write(self.repository, "personal/new.txt", "untracked work\n")
        before = self.snapshot()
        self.assertEqual(self.update(), "dirty")
        self.assertEqual(self.snapshot(), before)
        self.assertEqual(local.read_text(encoding="utf-8"), "untracked work\n")
        self.assertFalse((self.repository / "incoming.txt").exists())

    def test_diverged_history_preserves_local_commits(self):
        self.clone()
        self.write(self.repository, "local.txt", "committed local work\n")
        self.commit(self.repository, "local development")
        self.publish()
        before = self.snapshot()
        self.assertEqual(self.update(), "diverged")
        self.assertEqual(self.snapshot(), before)
        self.assertTrue((self.repository / "local.txt").is_file())
        self.assertFalse((self.repository / "incoming.txt").exists())

    def test_detached_head_skips_update(self):
        revision = self.clone()
        self.git(self.repository, "checkout", "--detach", revision)
        self.publish()
        before = self.snapshot()
        self.assertEqual(self.update(), "detached")
        self.assertEqual(self.snapshot(), before)
        self.assertEqual(self.git(self.repository, "branch", "--show-current"), "")

    def test_unavailable_remote_returns_offline_and_keeps_checkout(self):
        self.clone()
        before = self.snapshot()
        unavailable = self.base / "does-not-exist.git"
        self.assertFalse(unavailable.exists())
        self.assertEqual(self.update(url=str(unavailable)), "offline")
        self.assertEqual(self.snapshot(), before)
        self.assertTrue((self.repository / "gui.py").is_file())

    def test_switch_to_new_branch_only_when_it_fast_forwards_current_head(self):
        original = self.clone()
        self.git(self.seed, "checkout", "-b", "feature")
        target = self.publish(relative="feature.txt", branch="feature")
        before_config = (self.repository / ".git" / "config").read_bytes()
        self.assertEqual(self.update(branch="feature"), "updated")
        self.assertEqual(self.git(self.repository, "branch", "--show-current"), "feature")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), target)
        self.assertEqual(self.git(self.repository, "rev-parse", "main"), original)
        self.assertEqual((self.repository / ".git" / "config").read_bytes(), before_config)
        self.assertTrue((self.repository / "feature.txt").is_file())

    def test_switch_to_existing_target_branch_fast_forwards_without_resetting_main(self):
        original = self.clone()
        self.git(self.repository, "branch", "feature")
        self.git(self.seed, "checkout", "-b", "feature")
        expected = self.publish(relative="feature.txt", branch="feature")
        before_config = (self.repository / ".git" / "config").read_bytes()
        self.assertEqual(self.update(branch="feature"), "updated")
        self.assertEqual(self.git(self.repository, "branch", "--show-current"), "feature")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), expected)
        self.assertEqual(self.git(self.repository, "rev-parse", "main"), original)
        self.assertEqual((self.repository / ".git" / "config").read_bytes(), before_config)

    def test_branch_switch_refuses_to_discard_current_branch_commits(self):
        self.clone()
        self.git(self.seed, "checkout", "-b", "feature")
        self.publish(relative="feature.txt", branch="feature")
        self.write(self.repository, "local.txt", "local main commit\n")
        self.commit(self.repository, "keep local main")
        before = self.snapshot()
        self.assertEqual(self.update(branch="feature"), "diverged")
        self.assertEqual(self.snapshot(), before)
        self.assertEqual(self.git(self.repository, "branch", "--show-current"), "main")
        self.assertFalse((self.repository / "feature.txt").exists())

    def test_existing_target_branch_with_diverged_local_commits_is_not_reset(self):
        self.clone()
        self.git(self.repository, "checkout", "-b", "feature")
        self.write(self.repository, "local-feature.txt", "unfinished feature\n")
        local_feature = self.commit(self.repository, "local feature")
        self.git(self.repository, "checkout", "main")
        self.git(self.seed, "checkout", "-b", "feature")
        self.publish(relative="remote-feature.txt", branch="feature")
        before = self.snapshot()
        self.assertEqual(self.update(branch="feature"), "diverged")
        self.assertEqual(self.snapshot(), before)
        self.assertEqual(self.git(self.repository, "branch", "--show-current"), "main")
        self.assertEqual(self.git(self.repository, "rev-parse", "feature"), local_feature)

    def test_non_git_nonempty_directory_is_not_overwritten(self):
        existing = self.write(self.repository, "gui.py", "# user-owned checkout\n")
        personal = self.write(self.repository, "config/personal.txt", "keep my settings\n")
        self.assertEqual(self.update(), "not-git")
        self.assertEqual(existing.read_text(encoding="utf-8"), "# user-owned checkout\n")
        self.assertEqual(personal.read_text(encoding="utf-8"), "keep my settings\n")
        self.assertFalse((self.repository / ".git").exists())
        self.assertFalse((self.repository / "tracked.txt").exists())

    def test_disabled_updates_preserve_existing_checkout(self):
        self.clone()
        self.publish()
        before = self.snapshot()
        self.assertEqual(self.update(auto_update=False), "disabled")
        self.assertEqual(self.snapshot(), before)

    def test_credential_url_is_rejected_before_fetch_and_checkout_is_preserved(self):
        self.clone()
        before = self.snapshot()
        with self.assertRaises(container.BootstrapError):
            self.update(url="https://user:secret@example.invalid/private.git")
        self.assertEqual(self.snapshot(), before)


class SelectionValidationTests(unittest.TestCase):
    def test_credentials_query_tokens_and_remote_helpers_are_rejected(self):
        values = (
            "https://user:secret@example.invalid/repo.git",
            "https://token@example.invalid/repo.git",
            "ssh://git:secret@example.invalid/repo.git",
            "https://example.invalid/repo.git?access_token=secret",
            "https://example.invalid/repo.git#secret",
            "ext::arbitrary-helper",
        )
        for value in values:
            with self.subTest(url=value), self.assertRaises(container.BootstrapError):
                container.validate_selection(value, "main")


class CompatibleRequirementsTests(TemporaryTestCase):
    def test_private_compatibility_copy_preserves_source_and_ocr_api(self):
        original = (
            "# user dependency lock\n"
            "mxnet==1.6.0              # original version\n"
            "cnocr==1.2.2\n"
            "numpy==1.16.6\n"
            "requests==2.18.4\n"
            "opencv-python==4.5.3.56\n"
            "opencv-python-headless==4.5.3.56\n"
            "pywin32==301\n"
            "uvicorn[standard]==0.17.6 # preserve extras\n"
            "onepush==1.4.0\n"
        )
        source = self.write(self.base, "requirements.txt", original)
        before = source.read_bytes()
        result = container.compatible_requirements(source.read_text(encoding="utf-8"))
        self.assertEqual(source.read_bytes(), before)
        self.assertEqual(original, before.decode("utf-8"))
        self.assertIn("mxnet==1.5.1\n", result)
        self.assertIn("cnocr==1.2.2\n", result)
        self.assertIn("numpy==1.19.5\n", result)
        self.assertIn("requests==2.22.0\n", result)
        self.assertIn("uvicorn[standard]==0.17.6 # preserve extras\n", result)
        self.assertIn("onepush==1.4.0\n", result)
        self.assertIn("# user dependency lock\n", result)
        self.assertNotIn("pywin32", result.lower())
        self.assertNotIn("opencv-python", result.lower())

    def test_unsupported_ocr_lock_requires_explicit_image_update(self):
        for content in ("cnocr==2.0.0\nmxnet==1.9.1\n", "numpy==1.19.5\n"):
            with self.subTest(content=content), self.assertRaises(container.BootstrapError):
                container.compatible_requirements(content)

    def test_non_fixed_requirements_are_rejected(self):
        for requirement in ("custom-package>=1", "-r another-file.txt", "custom-package @ file:///tmp/package"):
            with self.subTest(requirement=requirement), self.assertRaises(container.BootstrapError):
                container.compatible_requirements("mxnet==1.6.0\n" + requirement + "\n")


class FrontendFingerprintTests(TemporaryTestCase):
    def setUp(self):
        super().setUp()
        self.write(self.base, "frontend/package.json", '{"name":"isolated-ui"}\n')
        self.write(self.base, "frontend/package-lock.json", '{"lockfileVersion":3}\n')
        self.source = self.write(self.base, "frontend/src/main.tsx", "export const value = 1;\n")

    def fingerprint(self):
        return container.frontend_fingerprint(self.base)

    def test_source_content_changes_invalidate_fingerprint(self):
        original = self.fingerprint()
        self.source.write_text("export const value = 2;\n", encoding="utf-8")
        self.assertNotEqual(self.fingerprint(), original)

    def test_source_additions_removals_and_names_affect_fingerprint(self):
        original = self.fingerprint()
        added = self.write(self.base, "frontend/src/new.ts", "export {};\n")
        self.assertNotEqual(self.fingerprint(), original)
        added.unlink()
        self.assertEqual(self.fingerprint(), original)
        self.source.rename(self.source.with_name("renamed.tsx"))
        self.assertNotEqual(self.fingerprint(), original)

    def test_dependency_lock_changes_invalidate_fingerprint(self):
        original = self.fingerprint()
        self.write(self.base, "frontend/package-lock.json", '{"lockfileVersion":3,"changed":true}\n')
        self.assertNotEqual(self.fingerprint(), original)

    def test_node_modules_and_dist_do_not_change_source_fingerprint(self):
        original = self.fingerprint()
        paths = (
            "frontend/node_modules/example/index.js",
            "frontend/dist/index.html",
            "frontend/dist/assets/app.js",
            "frontend/packages/other/node_modules/example/index.js",
        )
        for relative in paths:
            self.write(self.base, relative, "generated initial\n")
        self.assertEqual(self.fingerprint(), original)
        for relative in paths:
            self.write(self.base, relative, "generated change\n")
        self.assertEqual(self.fingerprint(), original)


if __name__ == "__main__":
    unittest.main()
