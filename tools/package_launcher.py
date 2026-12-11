"""Package a release launcher after checking its target architecture.

Only launcher files are included; backend code, settings and runtime environments
are deliberately excluded. Run on the target OS after building the static UI and
`cargo build --locked --release --features custom-protocol --target <target>`.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import plistlib
import re
import stat
import struct
import tarfile
import tempfile
import tomllib
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGETS = {
    "x86_64-pc-windows-msvc": ("Windows", "x86_64", "ALASLauncher.exe"),
    "aarch64-apple-darwin": ("macOS", "ARM64", "ALASLauncher"),
    "aarch64-unknown-linux-gnu": ("Linux", "ARM64", "ALASLauncher"),
    "x86_64-unknown-linux-gnu": ("Linux", "x86_64", "ALASLauncher"),
}


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def check_architecture(path: Path, target: str) -> None:
    """Reject a wrong OS/architecture before it can be labelled as a release."""
    with path.open("rb") as stream:
        header = stream.read(64)
        if target.endswith("windows-msvc"):
            if len(header) < 64 or header[:2] != b"MZ":
                raise ValueError(f"{path.name}: expected PE x86_64")
            stream.seek(struct.unpack_from("<I", header, 60)[0])
            pe = stream.read(26)
            if (len(pe) < 26 or pe[:4] != b"PE\0\0"
                    or struct.unpack_from("<H", pe, 4)[0] != 0x8664
                    or struct.unpack_from("<H", pe, 24)[0] != 0x20B):
                raise ValueError(f"{path.name}: expected PE32+ x86_64")
        elif target.endswith("apple-darwin"):
            if header[:8] != b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01":
                raise ValueError(f"{path.name}: expected Mach-O ARM64")
        else:
            machine = 183 if target.startswith("aarch64") else 62
            if (len(header) < 64 or header[:6] != b"\x7fELF\x02\x01"
                    or struct.unpack_from("<H", header, 18)[0] != machine):
                raise ValueError(f"{path.name}: expected ELF64 {target}")


def uv_runtime_info(root: Path) -> dict:
    source = (root / "src/uv_runtime.rs").read_text(encoding="utf-8")
    version = re.search(r'const UV_VERSION: &str = "([^\"]+)";', source)
    if not version:
        raise ValueError("Private uv runtime version is missing")
    return {"version": version[1], "embedded": False,
            "installation": "verified wheel downloaded on demand by src/uv_runtime.rs"}


def package_release(root: Path, target: str, binary: Path,
                    output_dir: Path, archive_format: str | None = None) -> Path:
    os_name, arch, executable_name = TARGETS[target]
    cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    version = cargo["package"]["version"]
    config = json.loads((root / "tauri.conf.json").read_text(encoding="utf-8"))
    if version != config["version"] or not re.fullmatch(r"[0-9A-Za-z.+-]+", version):
        raise ValueError("Cargo and Tauri versions must match and be safe for filenames")
    check_architecture(binary, target)
    uv_info = uv_runtime_info(root)
    archive_format = archive_format or ("zip" if os_name == "Windows" else "tar.gz")
    stem = f"ALASLauncher-{version}-{os_name}-{arch}"
    output_dir.mkdir(parents=True, exist_ok=True)
    destination = output_dir / f"{stem}.{archive_format}"
    checksum_path = output_dir / f"{destination.name}.sha256"
    validation_path = output_dir / f"{destination.name}.validation.json"
    for path in (destination, checksum_path, validation_path):
        if path.exists():
            raise FileExistsError(f"Refusing to overwrite {path.name}")

    with tempfile.TemporaryDirectory(prefix="alas-launcher-package-") as temporary:
        stage = Path(temporary) / stem
        stage.mkdir()
        if os_name == "macOS":
            contents = stage / "ALAS++.app" / "Contents"
            executable = contents / "MacOS" / executable_name
            executable.parent.mkdir(parents=True)
            resources = contents / "Resources"
            resources.mkdir()
            (resources / "icon.icns").write_bytes((root / "icons/icon.icns").read_bytes())
            plist = plistlib.loads((root / "Info.plist").read_bytes())
            plist.update({
                "CFBundleDisplayName": config["productName"],
                "CFBundleName": config["productName"],
                "CFBundleExecutable": executable_name,
                "CFBundleIdentifier": config["identifier"],
                "CFBundleShortVersionString": version.split("-", 1)[0].split("+", 1)[0],
                "CFBundleVersion": version.split("-", 1)[0].split("+", 1)[0],
                "ReDawnLauncherVersion": version,
                "LSMinimumSystemVersion": "11.0",
            })
            plist.pop("LSRequiresCarbon", None)
            (contents / "Info.plist").write_bytes(plistlib.dumps(plist))
        else:
            executable = stage / executable_name
        executable.write_bytes(binary.read_bytes())
        executable.chmod(0o755)
        (stage / "LICENSE").write_bytes((root / "LICENSE").read_bytes())
        (stage / "README-zh-CN.md").write_text(
            f"# ALAS++ / ReDawnUI 启动器 {version}\n\n"
            f"目标：{os_name} {arch} (`{target}`)。\n\n"
            "解压整个目录后运行启动器。Windows 可放在后端仓库根目录，"
            "也可用 `ALASLauncher.exe --repo-dir C:\\path\\to\\Alas` 指定仓库；"
            "macOS/Linux 可设置 `ALAS_REPO_DIR=/path/to/Alas` 后运行。"
            "仓库地址和分支也可在设置中编辑。macOS 请把 ALAS++.app 放在可写目录中，"
            "用同一终端的 open 命令或直接运行 Contents/MacOS/ALASLauncher 来传入环境变量。\n\n"
            "这是便携启动器；后端源码、Python、Git/ADB、Node.js、私有 uv 和依赖"
            "在首次部署或启动时按需联网准备。uv 由运行代码按固定版本与 SHA-256 校验下载，"
            "不依赖系统安装的 uv。离线机器不能靠本包完成首次部署。"
            "已有 Python 可通过 ALAS_PYTHON 指定。自动更新仅更新用户选择的后端仓库，"
            "拉取后把跟踪文件强制对齐到所选分支，保留未跟踪文件；"
            "未提交的跟踪文件修改和本地提交会被覆盖。\n\n"
            "Windows 需要 WebView2 Runtime，程序会请求管理员权限。Linux 需要图形桌面、"
            "WebKitGTK 4.1、GTK3、libayatana-appindicator3 和 libxdo；"
            "应在与构建系统兼容的 glibc 发行版运行。本包不是 Docker 镜像。"
            "macOS ARM64 最低为 macOS 11，实际最低版本也受构建 SDK 与系统 WebKit 约束。\n\n"
            "本次归档未附加代码签名或 Apple 公证。是否完成编译、测试和实机启动验收，"
            "以随交付提供的验证报告为准；归档完整性校验不代表跨平台运行验收。"
            "不要停用系统安全保护来绕过来源检查。\n\n"
            "SHA256SUMS 用于逐文件完整性核对，外部 .sha256 用于整个归档核对。\n",
            encoding="utf-8", newline="\n",
        )
        manifest = {
            "name": "ALAS++", "brand": "ReDawnUI", "version": version,
            "target": target, "os": os_name, "architecture": arch,
            "binary": executable.relative_to(stage).as_posix(),
            "binary_sha256": sha256(executable.read_bytes()), "private_uv": uv_info,
            "code_signing_added_by_packager": False,
            "backend_included": False, "first_deployment_requires_network": True,
        }
        (stage / "build-info.json").write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        checksums = "".join(
            f"{sha256(path.read_bytes())}  {path.relative_to(stage).as_posix()}\n"
            for path in sorted(stage.rglob("*")) if path.is_file()
        )
        (stage / "SHA256SUMS").write_text(checksums, encoding="utf-8", newline="\n")
        expected = {path.relative_to(stage.parent).as_posix(): path.read_bytes()
                    for path in stage.rglob("*") if path.is_file()}
        if archive_format == "zip":
            with zipfile.ZipFile(destination, "x", compression=zipfile.ZIP_DEFLATED) as archive:
                for name, data in sorted(expected.items()):
                    entry = zipfile.ZipInfo(name)
                    entry.create_system = 3
                    mode = 0o755 if name == executable.relative_to(stage.parent).as_posix() else 0o644
                    entry.external_attr = (stat.S_IFREG | mode) << 16
                    archive.writestr(entry, data, compress_type=zipfile.ZIP_DEFLATED)
            with zipfile.ZipFile(destination) as archive:
                actual = {name: archive.read(name) for name in archive.namelist()}
                if archive.testzip() is not None:
                    raise ValueError("ZIP CRC validation failed")
        else:
            executable_member = executable.relative_to(stage.parent).as_posix()

            def tar_metadata(member: tarfile.TarInfo) -> tarfile.TarInfo:
                # Windows chmod cannot represent POSIX execution bits. Set archive
                # metadata explicitly so every extraction host receives the same modes.
                member.mode = 0o755 if member.isdir() or member.name == executable_member else 0o644
                member.uid = member.gid = 0
                member.uname = member.gname = ""
                return member

            with destination.open("xb") as stream, tarfile.open(fileobj=stream, mode="w:gz") as archive:
                archive.add(stage, arcname=stage.name, filter=tar_metadata)
            with tarfile.open(destination, "r:gz") as archive:
                actual = {entry.name: archive.extractfile(entry).read()
                          for entry in archive.getmembers() if entry.isfile()}
                for entry in archive.getmembers():
                    expected_mode = 0o755 if entry.isdir() or entry.name == executable_member else 0o644
                    if entry.mode & 0o777 != expected_mode:
                        raise ValueError("TAR permission validation failed")
        if actual != expected:
            raise ValueError("Archive read-back differs from packaged files")
        if sha256(binary.read_bytes()) != manifest["binary_sha256"]:
            raise ValueError("Input binary changed during packaging")
        digest = sha256(destination.read_bytes())
        checksum_path.write_text(f"{digest}  {destination.name}\n", encoding="utf-8", newline="\n")
        validation_path.write_text(json.dumps({
            "archive": destination.name, "sha256": digest, "bytes": destination.stat().st_size,
            "file_count": len(expected), "readback_identical": True,
            "architecture_checked": True, "private_uv": uv_info,
            "target": target, "version": version,
        }, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return destination


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=TARGETS, required=True)
    parser.add_argument("--binary", type=Path, help="Defaults to target/<target>/release/ALASLauncher[.exe]")
    parser.add_argument("--output-dir", type=Path, default=ROOT / "dist")
    parser.add_argument("--format", choices=("zip", "tar.gz"))
    args = parser.parse_args()
    binary = args.binary or ROOT / "target" / args.target / "release" / TARGETS[args.target][2]
    print(package_release(ROOT, args.target, binary, args.output_dir, args.format))


if __name__ == "__main__":
    main()
