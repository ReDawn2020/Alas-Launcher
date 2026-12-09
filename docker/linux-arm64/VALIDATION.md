# Linux ARM64 Docker 工程验证记录

更新时间：2026-12-10（Asia/Shanghai）。本记录适用于 Python 3.14 / uv.lock / ONNX 新版工程；旧 Python 3.7 / Conda / MXNet 的测试和求解结果不作为本版通过依据。

## 实际完成的验证

### 运行依赖与模型静态审计

审计对象是当前本地 Alas 后端的项目文件和锁，Python 范围为 `>=3.14.6,<3.14.14`，目标是 Linux aarch64 普通 GIL CPython 3.14.9、Debian bookworm glibc 2.36。

- 非 dev 运行依赖闭包共 **90 包**：**87 包**有匹配 wheel；另外 **3 包**为锁内 sdist，没有缺少目标发行包的条目。包含 uvicorn `standard` extra，排除 dev、Windows marker 和不兼容的 cp314t，正确接受稳定 ABI 的 abi3 wheel。
- `adbutils==0.11.0`、`apkutils2==1.0.0`、`pywebio==1.8.4` 三个 sdist 已实际下载并核对锁内 SHA-256，总计 1,668,265 字节。没有 C/C++ 源码或原生二进制，声明为 Python 打包；未执行这些源码包的安装。adbutils 使用 setuptools/pbr，保留 uv 默认构建隔离。
- 五个 ONNX 与五份原字典均存在；已只读核对模型名、epoch、字典 SHA-256 和输出类别数。5/5 一致，全部为 IR 8 / opset 17。该步骤没有执行模型推理。
- `uiautomator2` 要求 `packaging~=20.3`，而后端明确 override 为 `packaging==24.2`。入口遵循项目 uv override，不以普通 `pip check` 的该项已知差异作为无差别失败门槛。
- 已复用现有 uv 0.13.5 进行版本确认；审计没有另行安装 uv 或同步依赖。

### 自动测试

本轮最终全套：**108 项，103 通过、5 跳过、0 失败、0 错误，48.000 秒，exit 0**。5 个跳过项均为未启用的可选真实 Gateway 导入测试；8 项真实内存路由测试全部运行并通过，没有跳过。

实际使用 DSH Python 3.12.14，向测试进程的模块搜索路径追加现有 Alas site-packages，再执行 `unittest.defaultTestLoader.discover(..., pattern="test_*.py")`。使用 Starlette 0.49.1 / httpx 0.28.1。完整统计和逐项日志分别随归档放在 `verification/python-tests.json` 和 `verification/python-tests.log`。

测试仅使用临时目录、本地 Git、受控模块/子进程替身和内存 ASGI 应用，不连接设备、不启动真实后端、不下载依赖。

覆盖范围：

- 克隆、只允许快进、origin 保留，以及脏工作区、分叉、游离 HEAD 和断网保护。
- uv 项目文件存在性与内容指纹、隔离环境、locked sync 参数、旧环境保留；同步或探针失败不能保留 `.ready`。
- 生产探针控制流程：兼容层先加载，Pydantic 2、图像往返、五模型与 CPU provider/返回值均被检查。原生库与推理用替身，不计为实际 ONNX 执行。
- 访问密码消费、密码文件及显式 `--key` / `--run` 优先级、五语言和别名、私有前端路径传递。
- 私有前端构建与缓存、失败不写就绪标记、损坏缓存重建失败不复用部分产物；后端已跟踪产物和 Git 工作区不被构建改写。
- 真实 Starlette/httpx 内存路由的 GET/HEAD、SPA 回退、目录越界防护、原 API/WebSocket 与生命周期保留。
- `__mp_main__` 重载重新安装内存工具覆盖、保留磁盘部署配置且不启动 Web 服务。此项模拟重载入口，不冒充实际 Linux forkserver 或游戏 worker 运行。

宿主现有 Alas Python 3.14.9 在独立 `tempfile.gettempdir()` 检查中也返回 `No usable temporary directory found`；其 `os.open` 对临时目录报 errno 13，而 DSH Python 3.12 在相同目录可正常运行。未修改该解释器、系统 ACL 或后端环境。最终契约测试改用 DSH Python 3.12.14，复用现成纯 Python Starlette 0.49.1 / httpx 0.28.1 路由依赖，不安装依赖。

### 真实前端副本构建

已复制当前后端的前端源码和现有 Windows node_modules 到启动器的私有 dist 检查目录，使用现有 **Node 24.21.0** 执行项目构建脚本对应的 `tsc -b` 与 `vite build --configLoader native`：

- 两条命令均 exit 0，生成 `dist/index.html`；共耗时 23.172 秒（含复制）。
- 构建前后原前端文件 SHA-256（排除 node_modules）与后端 Git 状态均完全一致。
- Vite 给出已有 CSS `@import` 顺序和超过 500 kB chunk 的非致命提示；没有修改后端源码处理这些提示。
- 首轮复制检查曾因验证脚本错误排除了依赖包内部 dist 而报缺模块；修正复制规则后的重跑通过。失败记录保留，未将首轮记为成功。

这证明当前前端可在 Windows 私有副本使用已有依赖完成构建。**没有执行 npm ci，没有验证 ARM64 原生 Node 插件或 Linux 构建。** 容器启动时仍要求从锁执行真实 npm ci 与生产构建。

### 源码与发行包检查

发行前离线检查包括：三个当前容器 Python 脚本可解析；Dockerfile 的 Python/uv/Node 声明与运行说明一致；COPY 文件齐全；构建上下文白名单不包含数据、密码或后端；Compose YAML 的 ARM64 平台、绑定卷、默认本机端口、重启策略及 60 秒停止宽限符合设计；许可证与根 GPL-3.0 逐字节一致；旧方案四个专用文件已移除。

本轮离线检查通过（exit 0），保存的审计项目和 uv 锁摘要与当前后端一致，三个已下载 sdist 的字节数和 SHA-256 复核通过。发行归档使用明确文件白名单，不含 `.env`、`data/`、secrets、后端源码或旧 Conda/MXNet 四文件；归档内 `SHA256SUMS` 可核对文件内容。归档复核要求 ZIP/TAR.GZ 的文件集合和每一文件字节都与本轮源码/证据一致。YAML 静态解析不等于 `docker compose config` 或 Docker 构建。

## 当前未执行的验证

本机 Windows 没有 Docker 或 Podman 命令；`wsl --status` exit 1，没有可用 Linux ARM64 执行环境。因此未启动镜像构建，也未通过安装系统 Docker/WSL 来扩大本轮范围。

尚未完成：

- 基础镜像拉取及真实 `docker build`，没有生成镜像 tar 或桌面 ARM64 启动器。
- Linux ARM64 实际 uv sync、原生共享库加载、完整 ELF 外部库闭包和五模型推理。
- 实际容器 HTTP、浏览器访问、Docker 健康状态及停止信号处理。
- ADB 真机/模拟器连接、截图、真实截图 OCR 和游戏任务。

源码包和静态审计不能替代这些验证。遇到失败应保留日志并处理原因，不跳过 locked sync、导入或 OCR 启动探针。

## 目标 ARM64 主机验收

完整使用与覆盖升级步骤见 [使用说明](README.md)。首次在解压目录执行：

```bash
cp .env.example .env
# 编辑 .env：填写真实后端仓库 URL、分支和密码

docker compose up -d --build
docker compose logs -f alas
docker compose ps
docker compose exec alas python /opt/alas-container/container.py healthcheck
```

镜像构建断言 ARM64 与 Python 3.14.9；每次启动同步后端 uv 锁、先加载设备兼容层、检查主要模块与 OpenCV/PyAV 往返、要求 Pydantic 2，再实际运行五个原始 ONNX 模型并确认 CPU provider。全部成功才写运行环境 `.ready`，然后从私有副本构建/提供前端并启动 ASGI。健康检查访问 `/healthz`。

浏览器默认打开 `http://127.0.0.1:22267`；局域网访问使用配置的主机地址与密码。健康后仍需实际测试 ADB、截图、真实图像 OCR 和短任务。白图启动探针只检查模型执行，不衡量实际识别质量。

覆盖升级先停止并备份 `.env` 与整个 `data/`，解压新版到工程目录，保留两者后执行：

```bash
docker compose build --pull
docker compose up -d --force-recreate
```

仅更新兼容的后端代码可使用 `docker compose restart alas`；修改 `.env` 后必须重新创建容器。新镜像使用 `uv-` 私有环境目录，保留旧环境但不读取旧 requirements/Conda 覆盖锁。不修改原 origin、deploy、依赖文件、Alas/MuMu 模拟器或调度源码。
