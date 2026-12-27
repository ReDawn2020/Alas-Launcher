# syntax=docker/dockerfile:1
# Shared runtime for Linux ARM64 and x86_64 (Docker calls x86_64 "amd64").
FROM node:24-bookworm-slim AS node
FROM python:3.14.9-slim-bookworm
ARG TARGETARCH
ENV DEBIAN_FRONTEND=noninteractive \
    PYTHONNOUSERSITE=1 PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1 PYTHONUTF8=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1 npm_config_cache=/data/cache/npm \
    ALAS_DATA_DIR=/data HOME=/data/home \
    ALAS_ADB=/usr/bin/adb ADBUTILS_ADB_PATH=/usr/bin/adb \
    OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 TZ=Asia/Shanghai
RUN case "$TARGETARCH" in arm64|amd64) ;; *) echo "Supported targets: linux/arm64, linux/amd64" >&2; exit 1 ;; esac \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
      ca-certificates tzdata git adb openssh-client tini lsof \
      libgl1 libglib2.0-0 libgomp1 libx11-6 libxext6 libxrender1 libsm6 libice6 \
      build-essential pkg-config libffi-dev \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data/home /opt/alas-container
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules/npm /usr/local/lib/node_modules/npm
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx
COPY uv-bootstrap.txt /tmp/uv-bootstrap.txt
# Explicit wheel URLs avoid pip choosing a newer manylinux tag on ARM64.
# --only-binary prevents a source build when the target is not supported.
RUN python -m pip install --no-cache-dir --no-deps --only-binary=:all: --require-hashes -r /tmp/uv-bootstrap.txt \
    && python -c "import platform, sys; assert sys.version_info[:3] == (3, 14, 9); assert platform.machine() == {'arm64': 'aarch64', 'amd64': 'x86_64'}[sys.argv[1]]" "$TARGETARCH" \
    && uv --version && node --version && npm --version && adb version
COPY container.py headless.py probe_runtime.py runtime.json /opt/alas-container/
COPY rknn-runtime.* /tmp/rknn-runtime/
ARG ALAS_RKNN_RUNTIME=off
RUN if [ "$TARGETARCH" = arm64 ] && [ "$ALAS_RKNN_RUNTIME" = local ]; then \
      cd /tmp/rknn-runtime && echo '4b6cc575bedf8952b13db4b1190fa3b3d2ac213f00be774ff6ccd19d651970c0  rknn-runtime.so' | sha256sum -c - && \
      install -m 755 rknn-runtime.so /usr/local/lib/librknnrt.so && ldconfig; \
    fi
# The backend repository owns its exact dependency lock and original ONNX files.
# First startup syncs a clean private venv and tests all five OCR models.
WORKDIR /data
EXPOSE 22267
HEALTHCHECK --interval=30s --timeout=5s --start-period=20m --retries=5 \
  CMD ["/usr/local/bin/python", "/opt/alas-container/container.py", "healthcheck"]
ENTRYPOINT ["/usr/bin/tini", "-g", "--", "/usr/local/bin/python", "/opt/alas-container/container.py"]
