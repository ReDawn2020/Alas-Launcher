"""Verify Docker source packages contain correct platforms and no user data."""
import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("package_docker_subject", ROOT / "tools/package_docker.py")
packager = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(packager)


class DockerPackageTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="alas-docker-package-")
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name)
        self.root = self.base / "repository"
        for arch in ("arm64", "amd64"):
            destination = self.root / "docker" / ("linux-" + arch)
            destination.mkdir(parents=True)
            source = ROOT / "docker" / ("linux-" + arch)
            for name in ("compose.yaml", ".env.example"):
                shutil.copyfile(source / name, destination / name)
        shared = self.root / "docker/linux-arm64"
        for name in packager.COMMON_FILES:
            shutil.copyfile(ROOT / "docker/linux-arm64" / name, shared / name)
        shutil.copyfile(ROOT / "LICENSE", self.root / "LICENSE")
        shutil.copyfile(ROOT / "Cargo.toml", self.root / "Cargo.toml")
        # These files must never enter an artifact, even when present in context.
        for relative in (".env", "data/repository/config/accounts.json", "secrets/key", "__pycache__/cache.pyc"):
            path = shared / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"PRIVATE TEST SENTINEL")
        self.output = self.base / "packages"

    def test_both_archives_are_independent_and_exclude_local_data(self):
        for arch in ("arm64", "amd64"):
            with self.subTest(arch=arch):
                path = packager.package(self.root, arch, self.output)
                with tarfile.open(path) as archive:
                    entries = {member.name.split("/", 1)[1]: archive.extractfile(member).read()
                               for member in archive.getmembers()}
                    executable = next(member for member in archive.getmembers() if member.name.endswith("build-image.sh"))
                    self.assertEqual(executable.mode, 0o755)
                info = json.loads(entries["build-info.json"])
                self.assertEqual(info["platform"], "linux/" + arch)
                self.assertFalse(info["image_included"])
                env = dict(line.split("=", 1) for line in entries[".env.example"].decode().splitlines()
                           if line and not line.startswith("#"))
                self.assertEqual(env["ALAS_REPO_BRANCH"], "ReDawnUI")
                self.assertEqual(env["ALAS_WEBUI_PASSWORD"], "")
                self.assertEqual(env["ALAS_BIND_ADDRESS"], "127.0.0.1")
                self.assertNotIn("REDROID_NAMES", env)
                self.assertIn(b"restart: always", entries["compose.yaml"])
                overlay = entries["compose.redroid.yaml"]
                for required in (b"REDROID_NETWORK:", b"REDROID_NAMES:", b"/var/run/docker.sock",
                                 b"/run/alas-redroid/docker.sock", b"create_host_path: false"):
                    self.assertIn(required, overlay)
                for removed in (b"redroid-control", b"healthcheck", b"depends_on", b"redroid_bridge"):
                    self.assertNotIn(removed, overlay)
                self.assertIn(("platform: linux/" + arch).encode(), entries["compose.yaml"])
                self.assertIn(b"context: .\n", entries["compose.yaml"])
                self.assertNotIn(b"../linux-arm64", entries["compose.yaml"])
                self.assertNotIn("redroid_bridge.py", entries)
                self.assertNotIn(b"alas-redroid/control.sock", entries["container.py"])
                self.assertNotIn(b"docker.sock", entries["compose.yaml"])
                for name, data in entries.items():
                    self.assertNotIn(b"PRIVATE TEST SENTINEL", data, name)
                for line in entries["SHA256SUMS"].decode().splitlines():
                    expected, name = line.split("  ", 1)
                    self.assertEqual(hashlib.sha256(entries[name]).hexdigest(), expected)
                expected = path.with_name(path.name + ".sha256").read_text().split()[0]
                self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), expected)

    def test_existing_archives_are_never_overwritten(self):
        path = packager.package(self.root, "arm64", self.output)
        original = path.read_bytes()
        with self.assertRaises(FileExistsError):
            packager.package(self.root, "arm64", self.output)
        self.assertEqual(path.read_bytes(), original)

    def test_unknown_architecture_and_changed_license_are_rejected(self):
        with self.assertRaises(ValueError):
            packager.package(self.root, "386", self.output)
        (self.root / "docker/linux-arm64/LICENSE").write_text("unexpected license")
        with self.assertRaisesRegex(ValueError, "LICENSE"):
            packager.package(self.root, "amd64", self.output)


if __name__ == "__main__":
    unittest.main()
