"""Package self-contained Linux ARM64/AMD64 Docker build projects, not images.

Only explicitly listed source files are included. User .env, data, credentials,
backend code, caches and old dist files are never collected recursively.
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
from pathlib import Path
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
ARCHITECTURES = ("arm64", "amd64")
COMMON_FILES = (
    ".dockerignore", "Dockerfile", "BUILD.md", "LICENSE", "VALIDATION.md",
    "build-image.sh", "container.py", "headless.py", "probe_runtime.py",
    "runtime.json", "uv-bootstrap.txt", "rknn-runtime.md", "compose.rk3588.yaml",
    "compose.redroid.yaml", "redroid_bridge.py",
)
VERIFICATION_FILES = ("REPORT.md", "tests.log", "tests.json", "inputs.json")


def digest(content: bytes) -> str:
    return hashlib.sha256(content).hexdigest()


def package(root: Path, arch: str, output: Path, verification: Path | None = None) -> Path:
    if arch not in ARCHITECTURES:
        raise ValueError("Supported architectures: arm64, amd64")
    shared = root / "docker/linux-arm64"
    platform = root / "docker" / ("linux-" + arch)
    content = {name: (shared / name).read_bytes() for name in COMMON_FILES}
    content[".env.example"] = (platform / ".env.example").read_bytes()
    compose = (platform / "compose.yaml").read_text(encoding="utf-8")
    # Repository AMD64 uses the shared sibling context; archives are independent.
    compose = compose.replace("context: ../linux-arm64", "context: .")
    content["compose.yaml"] = compose.replace("\r\n", "\n").encode("utf-8")
    content["README.md"] = (
        f"# Alas / ReDawnUI Linux {arch} Docker 构建包\n\n"
        f"目标平台：`linux/{arch}`，镜像标签：`alas-redawnui:linux-{arch}`。\n\n"
        "本包是可独立使用的构建源码，**不包含已构建 Docker 镜像**。"
        "在同架构且有 Docker/Buildx/Compose v2 的主机执行：\n\n"
        "```bash\nsha256sum -c SHA256SUMS\ncp .env.example .env\n"
        "# 编辑 .env，填写后端仓库地址、实际分支和访问密码\n"
        "docker compose config --quiet\ndocker compose up -d --build\n"
        "docker compose logs -f alas\n```\n\n"
        "浏览器默认访问 `http://127.0.0.1:22267`，持久化到 `./data`。"
        "升级前停止容器，备份 `.env` 与完整 `data/`。\n\n"
        "启用自动更新会覆盖后端跟踪文件的本地改动及本地提交，保留未跟踪文件。"
        "默认分支为 `ReDawnUI`，已有配置按原值使用。主服务随 Docker 启动。\n\n"
        "如需错峰唤醒和关闭同机 ReDroid，请按 [BUILD.md](BUILD.md) 填写网络及允许控制的容器名，"
        "启用 `compose.redroid.yaml`，并在网页上配置轮换组。默认不会连接 Docker 控制接口。\n\n"
        "完整用法、镜像导出与验收步骤见 [BUILD.md](BUILD.md)。"
        "当前验证范围见 [VALIDATION.md](VALIDATION.md)"
        + (" 和 [本轮报告](verification/REPORT.md)。\n" if verification else "。\n")
    ).encode("utf-8")
    if (shared / "LICENSE").read_bytes() != (root / "LICENSE").read_bytes():
        raise ValueError("Container LICENSE differs from repository LICENSE")
    if verification:
        for name in VERIFICATION_FILES:
            content["verification/" + name] = (verification / name).read_bytes()
    version = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    content["build-info.json"] = (json.dumps({
        "kind": "docker-build-source", "launcher_version": version,
        "platform": "linux/" + arch, "image": "alas-redawnui:linux-" + arch,
        "image_included": False, "backend_included": False,
        "first_start_requires_network": True,
    }, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    content["SHA256SUMS"] = "".join(
        f"{digest(data)}  {name}\n" for name, data in sorted(content.items())
    ).encode("utf-8")
    stem = "alas-redawnui-linux-" + arch + "-build"
    output.mkdir(parents=True, exist_ok=True)
    destination = output / (stem + ".tar.gz")
    checksum = destination.with_name(destination.name + ".sha256")
    for path in (destination, checksum):
        if path.exists():
            raise FileExistsError("Refusing to overwrite " + str(path))
    # Avoid platform-specific permissions, timestamps, owners and user paths.
    with destination.open("xb") as stream, tarfile.open(fileobj=stream, mode="w:gz") as archive:
        for name, data in sorted(content.items()):
            member = tarfile.TarInfo(stem + "/" + name)
            member.size = len(data)
            member.mode = 0o755 if name.endswith(".sh") else 0o644
            archive.addfile(member, io.BytesIO(data))
    with tarfile.open(destination, "r:gz") as archive:
        actual = {}
        for member in archive.getmembers():
            if not member.isfile() or member.name.startswith("/") or ".." in Path(member.name).parts:
                raise ValueError("Unexpected archive member")
            name = member.name.removeprefix(stem + "/")
            actual[name] = archive.extractfile(member).read()
            if member.mode != (0o755 if name.endswith(".sh") else 0o644):
                raise ValueError("Unexpected archive permissions")
    if actual != content:
        raise ValueError("Archive read-back differs from source files")
    for line in actual["SHA256SUMS"].decode().splitlines():
        expected, name = line.split("  ", 1)
        if digest(actual[name]) != expected:
            raise ValueError("Archive member checksum mismatch")
    checksum.write_text(f"{digest(destination.read_bytes())}  {destination.name}\n", encoding="utf-8", newline="\n")
    return destination


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=ARCHITECTURES, nargs="+", default=list(ARCHITECTURES))
    parser.add_argument("--output-dir", type=Path, default=ROOT / "dist/docker")
    parser.add_argument("--verification-dir", type=Path)
    args = parser.parse_args()
    for arch in args.arch:
        print(package(ROOT, arch, args.output_dir, args.verification_dir))


if __name__ == "__main__":
    main()
