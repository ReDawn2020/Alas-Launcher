# syntax=docker/dockerfile:1
# Build on a Linux ARM64 machine: docker compose up -d --build
FROM node:24-bookworm-slim AS node
FROM python:3.14.9-slim-bookworm
ARG TARGETARCH
ENV DEBIAN_FRONTEND=noninteractive \
    PYTHONNOUSERSITE=1 PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1 PYTHONUTF8=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1 npm_config_cache=/data/cache/npm \
    ALAS_DATA_DIR=/data HOME=/data/home \
    ALAS_ADB=/usr/bin/adb ADBUTILS_ADB_PATH=/usr/bin/adb \
    OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 TZ=Asia/Shanghai
RUN test "$TARGETARCH" = arm64 \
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
RUN python -m pip install --no-cache-dir --no-deps --require-hashes -r /tmp/uv-bootstrap.txt \
    && python -c "import sys; assert sys.version_info[:3] == (3, 14, 9)" \
    && uv --version && node --version && npm --version && adb version
COPY container.py headless.py probe_runtime.py runtime.json /opt/alas-container/
# The backend repository owns its exact dependency lock and original ONNX files.
# First startup syncs a clean private venv and tests all five OCR models.
WORKDIR /data
EXPOSE 22267
HEALTHCHECK --interval=30s --timeout=5s --start-period=20m --retries=5 \
  CMD ["/usr/local/bin/python", "/opt/alas-container/container.py", "healthcheck"]
ENTRYPOINT ["/usr/bin/tini", "-g", "--", "/usr/local/bin/python", "/opt/alas-container/container.py"]
