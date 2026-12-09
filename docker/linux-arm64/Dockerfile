# syntax=docker/dockerfile:1
# Build on a 64-bit ARM Linux machine: docker compose build
FROM node:24-bookworm-slim AS node

FROM debian:bookworm-slim AS native
ARG TARGETARCH
ENV DEBIAN_FRONTEND=noninteractive MAMBA_ROOT_PREFIX=/tmp/mamba
RUN test "$TARGETARCH" = arm64 \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl bzip2 libgl1 libglib2.0-0 libgomp1 libx11-6 libxext6 libxrender1 libsm6 libice6 libegl1 libopengl0 \
    && rm -rf /var/lib/apt/lists/*
# Same pinned official bootstrap release as the desktop launcher.
RUN curl -fL --retry 3 \
      https://github.com/mamba-org/micromamba-releases/releases/download/2.10.0-0/micromamba-linux-aarch64 \
      -o /usr/local/bin/micromamba \
    && echo '3bb56786e21b9b24024f599fe9185b4a59dc3f9f59937a42311ee583adbbb23c  /usr/local/bin/micromamba' | sha256sum -c - \
    && chmod 755 /usr/local/bin/micromamba
COPY conda-linux-aarch64.lock /tmp/environment.lock
# @EXPLICIT includes the entire ARM64 dependency closure and SHA-256 hashes.
RUN micromamba create --yes --no-rc --prefix /opt/alas-python --file /tmp/environment.lock \
    && LD_LIBRARY_PATH=/opt/alas-python/lib MXNET_LIBRARY_PATH=/opt/alas-python/lib/libmxnet.so \
      /opt/alas-python/bin/python -c "import mxnet, cv2, numpy; print(mxnet.__version__, cv2.__version__, numpy.__version__)" \
    && micromamba clean --all --yes

FROM debian:bookworm-slim
ARG TARGETARCH
ENV DEBIAN_FRONTEND=noninteractive \
    PATH=/opt/alas-python/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    LD_LIBRARY_PATH=/opt/alas-python/lib \
    MXNET_LIBRARY_PATH=/opt/alas-python/lib/libmxnet.so \
    PYTHONNOUSERSITE=1 PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1 PYTHONUTF8=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1 \
    CC=/usr/bin/gcc CXX=/usr/bin/g++ AR=/usr/bin/ar \
    LDSHARED="/usr/bin/gcc -shared" \
    PIP_CACHE_DIR=/data/cache/pip npm_config_cache=/data/cache/npm \
    ALAS_DATA_DIR=/data HOME=/data/home \
    ALAS_ADB=/usr/bin/adb ADBUTILS_ADB_PATH=/usr/bin/adb \
    OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 MXNET_CPU_WORKER_NTHREADS=1 \
    TZ=Asia/Shanghai
RUN test "$TARGETARCH" = arm64 \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
      ca-certificates tzdata git adb openssh-client tini lsof \
      libgl1 libglib2.0-0 libgomp1 libx11-6 libxext6 libxrender1 libsm6 libice6 libegl1 libopengl0 \
      build-essential pkg-config \
      libavformat-dev libavcodec-dev libavdevice-dev libavutil-dev \
      libswscale-dev libswresample-dev libavfilter-dev \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data/home /opt/alas-wheels /opt/alas-native /opt/alas-container
COPY --from=native /opt/alas-python /opt/alas-python
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules/npm /usr/local/lib/node_modules/npm
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
    && ln -s /opt/alas-python/bin/python /usr/local/bin/python \
    && ln -s /opt/alas-python/bin/python /usr/local/bin/python3 \
    && /opt/alas-python/bin/python -m pip install --no-cache-dir \
      pip==23.1.2 setuptools==67.8.0 wheel==0.41.3 Cython==0.29.37
COPY prepare_native.py verify_compiler.py /tmp/
RUN python /tmp/prepare_native.py \
    && python /tmp/verify_compiler.py
# av 10 has no compatible cp37 ARM64 wheel. Build once against the system
# FFmpeg headers; keep Conda's FFmpeg intact for MXNet/OpenCV's shared closure.
RUN LD_LIBRARY_PATH= PKG_CONFIG_PATH=/usr/lib/aarch64-linux-gnu/pkgconfig \
      python -m pip wheel --no-cache-dir --no-deps --no-build-isolation \
        --wheel-dir /opt/alas-wheels av==10.0.0 \
    && node --version && npm --version && adb version
COPY container.py headless.py requirements.lock conda-linux-aarch64.lock /opt/alas-container/
# Runtime creates a clean venv, installs the backend's compatible private lock,
# imports all important modules and executes an MXNet tensor before serving UI.
WORKDIR /data
EXPOSE 22267
HEALTHCHECK --interval=30s --timeout=5s --start-period=20m --retries=5 \
  CMD ["/opt/alas-python/bin/python", "/opt/alas-container/container.py", "healthcheck"]
ENTRYPOINT ["/usr/bin/tini", "-g", "--", "/opt/alas-python/bin/python", "/opt/alas-container/container.py"]
