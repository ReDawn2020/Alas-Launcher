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
        files = {}
        for directory, directories, names in os.walk(self.repository, followlinks=False):
            if Path(directory) == self.repository:
                directories[:] = [name for name in directories if name != ".git"]
            for name in directories + names:
                path = Path(directory) / name
                relative = path.relative_to(self.repository).as_posix()
                if path.is_symlink():
                    files[relative] = ("symlink", os.readlink(path))
                elif path.is_file():
                    files[relative] = ("file", path.read_bytes())
                else:
                    files[relative] = ("directory", None)
        return (
            self.git(self.repository, "rev-parse", "HEAD"),
            self.git(self.repository, "branch", "--show-current"),
            self.git(self.repository, "status", "--porcelain=v1", "--untracked-files=all", "--ignored=matching"),
            self.git(self.repository, "diff", "--cached", "--binary", "--no-ext-diff"),
            (self.repository / ".git" / "config").read_bytes(),
            files,
        )

    def symlink(self, path, target, directory=False):
        try:
            path.symlink_to(target, target_is_directory=directory)
        except (OSError, NotImplementedError) as exc:
            self.skipTest("This host cannot create symlinks: " + str(exc))

    def assert_conflict_preserves_checkout(self):
        before = self.snapshot()
        with self.assertRaisesRegex(container.BootstrapError, "未跟踪或忽略路径.*冲突"):
            self.update()
        self.assertEqual(self.snapshot(), before)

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

    def test_tracked_local_changes_are_overwritten_and_origin_is_preserved(self):
        self.clone()
        expected = self.publish(relative="tracked.txt", content="remote tracked change\n")
        local = self.write(self.repository, "tracked.txt", "my unfinished changes\n")
        self.git(self.repository, "add", "tracked.txt")
        self.write(self.repository, "tracked.txt", "unstaged changes after staging\n")
        added = self.write(self.repository, "staged-only.txt", "new staged file\n")
        self.git(self.repository, "add", "staged-only.txt")
        before_config = (self.repository / ".git" / "config").read_bytes()
        self.assertEqual(self.update(), "updated")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), expected)
        self.assertEqual(local.read_text(encoding="utf-8"), "remote tracked change\n")
        self.assertFalse(added.exists())
        self.assertEqual(self.git(self.repository, "status", "--porcelain"), "")
        self.assertEqual((self.repository / ".git" / "config").read_bytes(), before_config)

    def test_current_commit_still_restores_modified_and_deleted_tracked_files(self):
        revision = self.clone()
        self.write(self.repository, "tracked.txt", "local tracked change\n")
        (self.repository / "gui.py").unlink()
        self.assertEqual(self.update(), "current")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), revision)
        self.assertEqual((self.repository / "tracked.txt").read_text(encoding="utf-8"), "initial\n")
        self.assertTrue((self.repository / "gui.py").is_file())

    def test_untracked_and_ignored_files_are_preserved_while_updating(self):
        self.write(self.seed, ".gitignore", "cache/\n")
        self.publish()
        self.clone()
        expected = self.publish(relative="tracked.txt", content="remote tracked change\n")
        personal = self.write(self.repository, "personal/new.txt", "untracked work\n")
        ignored = self.write(self.repository, "cache/download.bin", "ignored data\n")
        self.assertEqual(self.update(), "updated")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), expected)
        self.assertEqual(personal.read_text(encoding="utf-8"), "untracked work\n")
        self.assertEqual(ignored.read_text(encoding="utf-8"), "ignored data\n")
        self.assertTrue((self.repository / "incoming.txt").is_file())

    def test_diverged_history_is_aligned_to_selected_remote_branch(self):
        self.clone()
        self.write(self.repository, "local.txt", "committed local work\n")
        self.commit(self.repository, "local development")
        personal = self.write(self.repository, "personal.txt", "untracked personal work\n")
        expected = self.publish()
        self.assertEqual(self.update(), "updated")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), expected)
        self.assertFalse((self.repository / "local.txt").exists())
        self.assertTrue((self.repository / "incoming.txt").exists())
        self.assertEqual(personal.read_text(encoding="utf-8"), "untracked personal work\n")

    def test_detached_head_is_aligned_and_reattached_to_selected_branch(self):
        revision = self.clone()
        self.git(self.repository, "checkout", "--detach", revision)
        self.write(self.repository, "tracked.txt", "detached unfinished work\n")
        expected = self.publish()
        self.assertEqual(self.update(), "updated")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), expected)
        self.assertEqual(self.git(self.repository, "branch", "--show-current"), "main")
        self.assertEqual((self.repository / "tracked.txt").read_text(encoding="utf-8"), "initial\n")

    def test_unavailable_remote_returns_offline_and_preserves_dirty_checkout(self):
        self.clone()
        self.write(self.repository, "tracked.txt", "unfinished local changes\n")
        self.write(self.repository, ".gitignore", "cache/\n")
        self.write(self.repository, "cache/keep", "ignored data\n")
        self.write(self.repository, "personal.txt", "untracked data\n")
        before = self.snapshot()
        unavailable = self.base / "does-not-exist.git"
        self.assertFalse(unavailable.exists())
        self.assertEqual(self.update(url=str(unavailable)), "offline")
        self.assertEqual(self.snapshot(), before)
        self.assertTrue((self.repository / "gui.py").is_file())

    def test_fetch_timeout_returns_offline_and_preserves_dirty_checkout(self):
        self.clone()
        self.write(self.repository, "tracked.txt", "local work before timeout\n")
        before = self.snapshot()
        original_git = container.git

        def timeout_fetch(root, *args):
            if "fetch" in args:
                raise container.BootstrapError("Git 执行失败或超时；现有代码已保留")
            return original_git(root, *args)

        with mock.patch.object(container, "git", side_effect=timeout_fetch):
            self.assertEqual(self.update(), "offline")
        self.assertEqual(self.snapshot(), before)

    def test_switch_to_new_branch_preserves_previous_branch_and_origin(self):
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

    def test_switch_to_existing_target_branch_preserves_previous_branch(self):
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

    def test_branch_switch_aligns_even_when_current_branch_has_local_commits(self):
        self.clone()
        self.git(self.seed, "checkout", "-b", "feature")
        target = self.publish(relative="feature.txt", branch="feature")
        self.write(self.repository, "local.txt", "local main commit\n")
        local_main = self.commit(self.repository, "keep local main branch")
        self.assertEqual(self.update(branch="feature"), "updated")
        self.assertEqual(self.git(self.repository, "branch", "--show-current"), "feature")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), target)
        self.assertEqual(self.git(self.repository, "rev-parse", "main"), local_main)
        self.assertFalse((self.repository / "local.txt").exists())
        self.assertTrue((self.repository / "feature.txt").exists())

    def test_existing_target_branch_with_diverged_local_commits_is_reset(self):
        original = self.clone()
        self.git(self.repository, "checkout", "-b", "feature")
        self.write(self.repository, "local-feature.txt", "unfinished feature\n")
        self.commit(self.repository, "local feature")
        self.git(self.repository, "checkout", "main")
        self.git(self.seed, "checkout", "-b", "feature")
        target = self.publish(relative="remote-feature.txt", branch="feature")
        self.assertEqual(self.update(branch="feature"), "updated")
        self.assertEqual(self.git(self.repository, "branch", "--show-current"), "feature")
        self.assertEqual(self.git(self.repository, "rev-parse", "feature"), target)
        self.assertEqual(self.git(self.repository, "rev-parse", "main"), original)
        self.assertFalse((self.repository / "local-feature.txt").exists())

    def test_missing_gui_in_fetched_target_preserves_dirty_checkout(self):
        self.clone()
        (self.seed / "gui.py").unlink()
        self.publish(relative="tracked.txt", content="not a backend anymore\n")
        self.write(self.repository, "tracked.txt", "local changes\n")
        before = self.snapshot()
        with self.assertRaisesRegex(container.BootstrapError, "所选分支没有可用的 gui.py"):
            self.update()
        self.assertEqual(self.snapshot(), before)

    def test_untracked_exact_path_conflict_preserves_all_local_files(self):
        self.clone()
        self.publish(relative="personal.txt", content="remote tracked file\n")
        self.write(self.repository, "personal.txt", "untracked personal work\n")
        self.write(self.repository, "tracked.txt", "keep these changes if conflict\n")
        self.assert_conflict_preserves_checkout()

    def test_ignored_exact_path_conflict_preserves_local_file(self):
        self.write(self.seed, ".gitignore", "personal.txt\n")
        self.publish()
        self.clone()
        self.write(self.repository, "personal.txt", "ignored personal work\n")
        self.write(self.seed, "personal.txt", "remote tracked file\n")
        self.git(self.seed, "add", "--force", "personal.txt")
        self.commit(self.seed, "track previously ignored path")
        self.git(self.seed, "push", "origin", "main")
        self.assert_conflict_preserves_checkout()

    def test_untracked_file_blocks_target_directory_without_being_removed(self):
        self.clone()
        self.publish(relative="personal/data.txt")
        self.write(self.repository, "personal", "untracked file blocks directory\n")
        self.assert_conflict_preserves_checkout()

    def test_untracked_descendant_blocks_target_file_without_being_removed(self):
        self.clone()
        self.publish(relative="personal", content="remote file replaces directory\n")
        self.write(self.repository, "personal/data.txt", "untracked descendant\n")
        self.assert_conflict_preserves_checkout()

    def test_ignored_descendant_blocks_target_file_without_being_removed(self):
        self.write(self.seed, ".gitignore", "personal/\n")
        self.publish()
        self.clone()
        self.write(self.repository, "personal/data.txt", "ignored descendant\n")
        self.publish(relative="personal", content="remote file replaces ignored directory\n")
        self.assert_conflict_preserves_checkout()

    def test_untracked_path_with_unicode_and_spaces_is_not_split(self):
        self.clone()
        relative = "personal space/猫 data.txt"
        self.publish(relative=relative, content="remote tracked file\n")
        self.write(self.repository, relative, "untracked personal work\n")
        self.assert_conflict_preserves_checkout()

    def test_untracked_directory_symlink_blocks_target_descendant(self):
        self.clone()
        outside = self.base / "outside"
        outside.mkdir()
        self.write(outside, "keep.txt", "outside data\n")
        self.symlink(self.repository / "personal", outside, directory=True)
        self.publish(relative="personal/data.txt")
        self.assert_conflict_preserves_checkout()
        self.assertEqual((outside / "keep.txt").read_text(encoding="utf-8"), "outside data\n")
        self.assertFalse((outside / "data.txt").exists())

    def test_untracked_file_symlink_blocks_target_exact_path(self):
        self.clone()
        outside = self.write(self.base, "outside.txt", "outside data\n")
        self.symlink(self.repository / "personal.txt", outside)
        self.publish(relative="personal.txt")
        self.assert_conflict_preserves_checkout()
        self.assertEqual(outside.read_text(encoding="utf-8"), "outside data\n")

    def test_dangling_symlink_blocks_target_path(self):
        self.clone()
        self.symlink(self.repository / "personal.txt", self.base / "missing.txt")
        self.publish(relative="personal.txt")
        self.assert_conflict_preserves_checkout()
        self.assertTrue((self.repository / "personal.txt").is_symlink())

    def test_remote_symlink_cannot_replace_directory_with_untracked_files(self):
        self.clone()
        outside = self.base / "outside"
        outside.mkdir()
        self.symlink(self.seed / "personal", outside, directory=True)
        self.commit(self.seed, "target replaces a directory with a symlink")
        self.git(self.seed, "push", "origin", "main")
        self.write(self.repository, "personal/keep.txt", "untracked child\n")
        self.assert_conflict_preserves_checkout()

    def test_unrelated_untracked_symlink_is_preserved_while_updating(self):
        self.clone()
        outside = self.write(self.base, "outside.txt", "outside data\n")
        link = self.repository / "personal.txt"
        self.symlink(link, outside)
        original_target = os.readlink(link)
        expected = self.publish()
        self.assertEqual(self.update(), "updated")
        self.assertEqual(self.git(self.repository, "rev-parse", "HEAD"), expected)
        self.assertTrue(link.is_symlink())
        self.assertEqual(os.readlink(link), original_target)
        self.assertEqual(outside.read_text(encoding="utf-8"), "outside data\n")

    def test_local_edit_during_fetch_aborts_before_checkout(self):
        self.clone()
        self.publish(relative="tracked.txt", content="remote tracked changes\n")
        self.write(self.repository, "tracked.txt", "pre-existing local changes\n")
        original_git = container.git
        expected_snapshot = []

        def git_during_edit(root, *args):
            result = original_git(root, *args)
            if "fetch" in args:
                self.write(self.repository, "tracked.txt", "concurrent local changes\n")
                expected_snapshot.append(self.snapshot())
            return result

        with mock.patch.object(container, "git", side_effect=git_during_edit):
            with self.assertRaisesRegex(container.BootstrapError, "更新期间工作区发生变化"):
                self.update()
        self.assertEqual(self.snapshot(), expected_snapshot[0])

    def test_case_insensitive_exact_path_conflict_is_protected(self):
        self.clone()
        self.git(self.repository, "config", "core.ignorecase", "true")
        self.publish(relative="PERSONAL.txt")
        self.write(self.repository, "personal.txt", "untracked case alias\n")
        self.assert_conflict_preserves_checkout()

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


class GitPathParsingTests(unittest.TestCase):
    def test_nul_delimited_paths_keep_tabs_newlines_and_non_utf8_bytes(self):
        paths = {b"space name", b"tab\tname", b"newline\nname", b"byte\xffname"}
        result = subprocess.CompletedProcess([], 0, stdout=b"\0".join(sorted(paths)) + b"\0")
        with mock.patch.object(container, "git", return_value=result):
            self.assertEqual(container.git_paths(Path("unused"), "ls-files", "--others", "-z"), paths)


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
