"""Check release archive safety and contents without building foreign binaries.

Foreign-platform byte fixtures below only exercise archive metadata and header
rejection. They are not executable launchers and are never saved to dist.
"""
import hashlib
import importlib.util
import json
import plistlib
import struct
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

MODULE_PATH = Path(__file__).with_name("package_launcher.py")
SPEC = importlib.util.spec_from_file_location("package_launcher", MODULE_PATH)
PACKAGER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PACKAGER)


def fixture_binary(target):
    if target.endswith("windows-msvc"):
        data = bytearray(256)
        data[:2] = b"MZ"
        struct.pack_into("<I", data, 60, 128)
        data[128:132] = b"PE\0\0"
        struct.pack_into("<H", data, 132, 0x8664)
        struct.pack_into("<H", data, 152, 0x20B)
    elif target.endswith("apple-darwin"):
        data = bytearray(64)
        data[:8] = b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01"
    else:
        data = bytearray(64)
        data[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<H", data, 18, 183 if target.startswith("aarch64") else 62)
    return bytes(data) + b"TEST FIXTURE ONLY - NOT AN EXECUTABLE\n"


class LauncherPackageTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        (self.root / "src").mkdir()
        (self.root / "src/uv_runtime.rs").write_text('const UV_VERSION: &str = "0.13.5";\n')
        (self.root / "Cargo.toml").write_text('[package]\nname="azurpilot"\nversion="3.1.4-redawn.1"\n')
        (self.root / "tauri.conf.json").write_text(json.dumps({
            "version": "3.1.4-redawn.1", "productName": "ALAS++",
            "identifier": "local.redawn.alaslauncher"}))
        (self.root / "LICENSE").write_bytes(b"license fixture\n")
        (self.root / "Info.plist").write_bytes(plistlib.dumps({
            "CFBundleVersion": "3.0.9", "CFBundleExecutable": "AzurPilot",
            "LSRequiresCarbon": True}))
        (self.root / "icons").mkdir()
        (self.root / "icons/icon.icns").write_bytes(b"icns fixture")

    def binary(self, target):
        binary = self.root / "input" / target / PACKAGER.TARGETS[target][2]
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_bytes(fixture_binary(target))
        return binary

    def package(self, target, fmt=None):
        return PACKAGER.package_release(self.root, target, self.binary(target),
                                        self.root / "output", fmt)

    def check_sums(self, files):
        root = next(iter(files)).split("/", 1)[0] + "/"
        lines = files[root + "SHA256SUMS"].decode().splitlines()
        self.assertEqual(len(lines), len(files) - 1)
        for line in lines:
            digest, name = line.split("  ", 1)
            self.assertEqual(hashlib.sha256(files[root + name]).hexdigest(), digest)
        return root

    def test_each_target_rejects_every_other_architecture_before_writing(self):
        for actual in PACKAGER.TARGETS:
            for requested in PACKAGER.TARGETS:
                if requested == actual:
                    continue
                with self.subTest(actual=actual, requested=requested):
                    with self.assertRaises(ValueError):
                        PACKAGER.package_release(self.root, requested, self.binary(actual),
                                                self.root / "rejected")
                    self.assertFalse((self.root / "rejected").exists())

    def test_windows_archive_contains_only_launcher_docs_and_checksums(self):
        (self.root / ".env").write_text("do not package")
        (self.root / "data").mkdir()
        (self.root / "data/private").write_text("do not package")
        archive_path = self.package("x86_64-pc-windows-msvc")
        with zipfile.ZipFile(archive_path) as archive:
            self.assertIsNone(archive.testzip())
            files = {name: archive.read(name) for name in archive.namelist()}
        prefix = self.check_sums(files)
        self.assertEqual({name.removeprefix(prefix) for name in files}, {
            "ALASLauncher.exe", "LICENSE", "README-zh-CN.md", "build-info.json", "SHA256SUMS"})
        info = json.loads(files[prefix + "build-info.json"])
        self.assertEqual(info["brand"], "ReDawnUI")
        self.assertFalse(info["private_uv"]["embedded"])
        self.assertIn("按需联网准备", files[prefix + "README-zh-CN.md"].decode())
        digest = archive_path.with_name(archive_path.name + ".sha256").read_text().split()[0]
        self.assertEqual(digest, hashlib.sha256(archive_path.read_bytes()).hexdigest())

    def test_existing_archive_and_sidecars_are_never_overwritten(self):
        target = "x86_64-pc-windows-msvc"
        archive = self.package(target)
        before = {path.name: path.read_bytes() for path in archive.parent.iterdir()}
        with self.assertRaises(FileExistsError):
            self.package(target)
        self.assertEqual(before, {path.name: path.read_bytes() for path in archive.parent.iterdir()})

    def test_inconsistent_versions_do_not_create_a_release(self):
        (self.root / "tauri.conf.json").write_text(json.dumps({"version": "9.0.0"}))
        with self.assertRaises(ValueError):
            self.package("x86_64-pc-windows-msvc")
        self.assertFalse((self.root / "output").exists())

    def test_unix_archives_preserve_executable_and_traversable_directories(self):
        for target in PACKAGER.TARGETS:
            if target.endswith("windows-msvc"):
                continue
            with self.subTest(target=target):
                archive_path = self.package(target)
                with tarfile.open(archive_path) as archive:
                    members = archive.getmembers()
                    files = {member.name: archive.extractfile(member).read()
                             for member in members if member.isfile()}
                    prefix = self.check_sums(files)
                    executable_path = prefix + ("ALAS++.app/Contents/MacOS/ALASLauncher"
                                                if target.endswith("apple-darwin") else "ALASLauncher")
                    executable = archive.getmember(executable_path)
                    self.assertEqual(executable.mode & 0o777, 0o755)
                    for directory in (member for member in members if member.isdir()):
                        self.assertEqual(directory.mode & 0o555, 0o555)
                    if target.endswith("apple-darwin"):
                        plist = plistlib.loads(files[prefix + "ALAS++.app/Contents/Info.plist"])
                        self.assertEqual(plist["CFBundleExecutable"], "ALASLauncher")
                        self.assertEqual(plist["CFBundleIdentifier"], "local.redawn.alaslauncher")
                        self.assertEqual(plist["CFBundleVersion"], "3.1.4")
                        self.assertEqual(plist["ReDawnLauncherVersion"], "3.1.4-redawn.1")
                        self.assertNotIn("LSRequiresCarbon", plist)


if __name__ == "__main__":
    unittest.main(verbosity=2)
