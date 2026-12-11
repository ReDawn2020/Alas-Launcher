#!/usr/bin/env bash
# Usage: bash build-image.sh [arm64|amd64|all] [export-directory]
set -euo pipefail
context=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
requested=${1:-native}
export_dir=${2:-}
case "$requested" in
    native)
        case "$(uname -m)" in
            aarch64|arm64) targets=(arm64) ;;
            x86_64|amd64) targets=(amd64) ;;
            *) echo 'Supported hosts: ARM64 and x86_64; specify a target explicitly.' >&2; exit 2 ;;
        esac ;;
    arm64|amd64) targets=("$requested") ;;
    all) targets=(arm64 amd64) ;;
    *) echo 'Usage: bash build-image.sh [arm64|amd64|all] [export-directory]' >&2; exit 2 ;;
esac
command -v docker >/dev/null 2>&1 || { echo 'Docker is required.' >&2; exit 1; }
docker info >/dev/null
docker buildx version
if [[ -n "$export_dir" ]]; then
    command -v gzip >/dev/null 2>&1 || { echo 'gzip is required for export.' >&2; exit 1; }
    mkdir -p "$export_dir"
    export_dir=$(CDPATH= cd -- "$export_dir" && pwd)
    for arch in "${targets[@]}"; do
        output="$export_dir/alas-redawnui-linux-$arch-image.tar.gz"
        [[ ! -e "$output" ]] || { echo "Output already exists: $output" >&2; exit 1; }
    done
fi
for arch in "${targets[@]}"; do
    image="alas-redawnui:linux-$arch"
    docker buildx build --platform "linux/$arch" --load --tag "$image" "$context"
    actual=$(docker image inspect "$image" --format '{{.Os}}/{{.Architecture}}')
    [[ "$actual" == "linux/$arch" ]] || { echo "Unexpected image platform: $actual" >&2; exit 1; }
    # Start only base tools, with no repository/data mount or backend process.
    docker run --rm --platform "linux/$arch" --entrypoint /bin/sh "$image" -ec \
        'python --version; uv --version; node --version; npm --version; adb version'
    if [[ -n "$export_dir" ]]; then
        output="$export_dir/alas-redawnui-linux-$arch-image.tar.gz"
        # Publish only after the entire pipeline and gzip integrity check pass.
        # A failed export leaves a clearly named .partial file for inspection.
        partial=$(mktemp "$export_dir/alas-redawnui-linux-$arch-image.tar.gz.partial.XXXXXX")
        docker image save "$image" | gzip > "$partial"
        gzip -t "$partial"
        mv -n -- "$partial" "$output"
        [[ ! -e "$partial" ]] || { echo "Output appeared during export: $output" >&2; exit 1; }
        echo "Exported: $output"
    fi
done
