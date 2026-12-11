"""Verify Docker build inputs and Compose configurations without a daemon.

Checks registry platform manifests and downloads each pinned uv wheel to verify
its SHA-256 and ELF architecture. This does not build or execute Linux images.
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parents[1]


def fetch(url: str, headers: dict | None = None) -> bytes:
    request = urllib.request.Request(url, headers=dict(headers or {}, **{"User-Agent": "Alas-Docker-Input-Check/1"}))
    with urllib.request.urlopen(request, timeout=60) as response:
        return response.read()


def registry_platforms(repository: str, tag: str) -> dict:
    index = json.loads(fetch("https://hub.docker.com/v2/repositories/library/" + repository + "/tags/" + tag))
    manifests = {}
    for member in index.get("images", []):
        if member.get("os") == "linux" and member.get("architecture") in ("arm64", "amd64"):
            manifests["linux/" + member["architecture"]] = member["digest"]
    if set(manifests) != {"linux/arm64", "linux/amd64"}:
        raise ValueError("Base image does not provide both targets: " + repository + ":" + tag)
    return {"image": repository + ":" + tag, "platforms": manifests}


def uv_wheels() -> list:
    metadata = json.loads(fetch("https://pypi.org/pypi/uv/0.13.5/json"))
    artifacts = {entry["url"]: entry for entry in metadata["urls"]}
    source = (ROOT / "docker/linux-arm64/uv-bootstrap.txt").read_text(encoding="utf-8")
    results = []
    for line in source.splitlines():
        match = re.fullmatch(r"uv @ (https://\S+) ; .*platform_machine == '(aarch64|x86_64)' --hash=sha256:([0-9a-f]{64})", line)
        if not match:
            continue
        url, machine, expected = match.groups()
        if url not in artifacts or artifacts[url]["digests"]["sha256"] != expected:
            raise ValueError("Pinned wheel differs from PyPI metadata")
        data = fetch(url)
        if hashlib.sha256(data).hexdigest() != expected:
            raise ValueError("Downloaded wheel checksum mismatch")
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            binary = archive.read("uv-0.13.5.data/scripts/uv")
            actual = struct.unpack_from("<H", binary, 18)[0]
            if binary[:6] != b"\x7fELF\x02\x01" or actual != {"aarch64": 183, "x86_64": 62}[machine]:
                raise ValueError("Wheel binary architecture mismatch")
        results.append({"machine": machine, "filename": artifacts[url]["filename"],
                        "bytes": len(data), "sha256": expected, "elf_machine": actual})
    if {entry["machine"] for entry in results} != {"aarch64", "x86_64"}:
        raise ValueError("Both pinned architecture wheels must be present")
    return results


def compose_configs(executable: Path) -> list:
    results = []
    environment = {key: value for key, value in os.environ.items() if not key.startswith("ALAS_")}
    for arch in ("arm64", "amd64"):
        directory = ROOT / "docker" / ("linux-" + arch)
        command = [str(executable), "--env-file", str(directory / ".env.example"),
                   "-f", str(directory / "compose.yaml"), "config", "--format", "json"]
        checked = subprocess.run(command, cwd=directory, env=environment, capture_output=True, text=True, check=True)
        service = json.loads(checked.stdout)["services"]["alas"]
        if service["platform"] != "linux/" + arch or service["image"] != "alas-redawnui:linux-" + arch:
            raise ValueError("Compose image/platform mismatch")
        if Path(service["build"]["context"]).resolve() != (ROOT / "docker/linux-arm64").resolve():
            raise ValueError("Compose build context mismatch")
        bind = next(mount for mount in service["volumes"] if mount["target"] == "/data")
        if Path(bind["source"]).resolve() != (directory / "data").resolve():
            raise ValueError("Compose persistent data directory mismatch")
        results.append({"platform": service["platform"], "image": service["image"],
                        "build_context": "docker/linux-arm64", "data": "docker/linux-" + arch + "/data",
                        "compose_config": "passed"})
    return results


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--compose", type=Path)
    parser.add_argument("--skip-base-images", action="store_true",
                        help="Record base images as unchecked; still verify wheels and Compose")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    result = {"base_images": "not checked: explicitly skipped" if args.skip_base_images else
              [registry_platforms("python", "3.14.9-slim-bookworm"),
               registry_platforms("node", "24-bookworm-slim")],
              "uv_wheels": uv_wheels(),
              "compose": compose_configs(args.compose) if args.compose else "not checked",
              "image_build": "not run: no Docker daemon", "image_runtime": "not run"}
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
