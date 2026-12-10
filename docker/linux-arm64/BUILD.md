# 构建说明（Linux ARM64 Docker 源码包）

本包用于在 Linux ARM64 上构建 `alas-redawnui:linux-arm64` 并通过浏览器运行 Alas / ReDawnUI。操作步骤与当前 Dockerfile、Compose 和容器入口对应；尚未完成镜像构建或镜像运行验收。

本包包含构建文件、容器适配脚本、许可证和验证证据。后端源码、模型、Python/npm 依赖、镜像、`.env`、`data/`、密钥和账号配置均不随包提供。

## 1. 目标机与资源要求

| 项目 | 依据与要求 |
| --- | --- |
| 目标架构 | `linux/arm64`；Compose 固定该平台，Dockerfile 检查 `TARGETARCH=arm64`。 |
| 宿主 | 已有可用的 Docker Engine、Compose v2 和 Linux 容器运行能力；先确认 `docker info`、`docker compose version` 正常。本工程没有验证宿主发行版、Docker 最低版本或 cgroup 版本矩阵。 |
| 磁盘、内存 | 没有实测的最低值或镜像体积。为基础镜像、后端、缓存、Python 环境、npm 构建和模型留足空间；监控实际消耗。Compose 的 `shm_size: 256mb` 只配置共享内存，不代表整机最低内存。 |
| 网络 | 构建需要基础镜像、Debian apt 软件包和固定摘要的 uv wheel；首次启动还需要所选后端仓库、其 uv 锁指定的依赖源及 npm 锁指定的资源。 |

跨架构主机需要已有可用的跨架构执行能力才能运行 ARM64 构建步骤；本包不安装或配置 QEMU/binfmt，本轮也未验证跨架构构建。源码中的 `TARGETARCH` 断言只检查目标架构，不提供模拟器。直接在 ARM64 主机构建可避免这项额外前提。

构建耗时、镜像体积、峰值内存均未实测，不承诺固定数值。Dockerfile 的 `--start-period=20m` 是健康检查启动宽限，不是构建或首次启动耗时保证。

## 2. 包内文件与证据

| 文件 | 用途 |
| --- | --- |
| `Dockerfile` | Python 3.14.9、Node 24、uv 0.13.5、Debian ADB 与图形运行库。 |
| `compose.yaml` / `.env.example` | 平台、仓库选择、端口、密码和 `./data:/data` 绑定。模板中的仓库地址为空，分支须按自己的后端填写。 |
| `container.py` | 安全快进更新、`uv sync --locked`、私有前端构建、数据卷锁与健康检查。 |
| `headless.py` | 无桌面 ASGI 工厂、静态资源和进程内工具/更新适配。 |
| `probe_runtime.py` | 主要模块导入、图像往返及五套 ONNX 模型 CPU 推理探针。 |
| `runtime.json` / `uv-bootstrap.txt` | 环境指纹输入与带 SHA-256 的 uv 引导依赖。 |
| `.dockerignore` | 构建上下文白名单，只允许 Dockerfile 和镜像实际使用的脚本/运行说明/uv 引导文件。 |
| `README.md` / `BUILD.md` | 使用、更新、迁移与目标机验收说明。 |
| `VALIDATION.md` | 上一轮工程验证记录；其中测试统计和耗时属于历史。 |
| `verification/README.md` | 本包证据索引，区分本次重跑结果与历史审计。 |
| `verification/python-tests.json` / `verification/python-tests.log` | 本次真实离线测试统计与逐项日志。 |
| `verification/offline-validation.json` | 本次源码、Compose YAML、许可证和既有审计一致性检查。静态 YAML 检查不等于 `docker compose config`。 |
| `SHA256SUMS` | 所有其他包内文件的 SHA-256；不包含自身，避免自引用。 |
| `LICENSE` | 与仓库根 GPL-3.0 许可证逐字节一致。 |

源码包只按明确文件白名单归档。压缩包外的同名 `.sha256` 校验 ZIP/TAR.GZ；该摘要用于完整性校验，不是发布者签名。

## 3. 首次构建与启动

以下步骤在目标 Linux ARM64 主机执行。先解压新源码包，进入 `alas-redawnui-linux-arm64` 目录：

```bash
sha256sum -c SHA256SUMS
cp .env.example .env
vi .env
```

填写自己的后端仓库和真实分支，不能填桌面启动器仓库。`main` 仅为示例：

```dotenv
ALAS_REPO_URL=https://你的Git服务器/账号/你的Alas仓库.git
ALAS_REPO_BRANCH=main
ALAS_AUTO_UPDATE=true
ALAS_BIND_ADDRESS=127.0.0.1
ALAS_PORT=22267
ALAS_WEBUI_PASSWORD=自己设置的访问密码
TZ=Asia/Shanghai
```

所选后端须包含 `gui.py`、`module/api/app.py`、`pyproject.toml`、`uv.lock`、ReDawnUI `frontend/package-lock.json` 和原有五套 ONNX 模型。只有 `requirements.txt` 的旧后端会停止准备，不会自动转换依赖文件。

```bash
docker compose up -d --build
docker compose logs -f alas
```

日志中五个模型应各出现 `"inference": "passed"`，随后出现“准备完成，启动 ReDawnUI”。再检查：

```bash
docker compose ps
docker compose exec alas python /opt/alas-container/container.py healthcheck
```

默认从宿主浏览器访问 `http://127.0.0.1:22267`。`healthy` 只说明 `/healthz` 返回成功，仍须完成第 8 节设备和业务验收。

## 4. 镜像准备与离线边界

Dockerfile 使用 `node:24-bookworm-slim` 和 `python:3.14.9-slim-bookworm`，并通过 `# syntax=docker/dockerfile:1` 指定 BuildKit frontend。这些标签没有锁定镜像 digest；Python 补丁版本由构建时断言检查，uv wheel 使用固定摘要。不能把标签视为完全可重现构建保证。

只搬运基础镜像不足以完全离线：镜像构建还要取得 apt 软件包和 uv wheel；首次容器启动还要取得后端、Python 依赖、npm 依赖及后端包含的模型。严格离线部署需要另外设计并验证这些资源的供应方式，本包不提供已验证的离线 Dockerfile。

在已成功构建并验收的机器上，可将应用镜像转交另一台 Linux ARM64 主机：

```bash
docker image save alas-redawnui:linux-arm64 | gzip > alas-redawnui-linux-arm64-image.tar.gz
# 在另一台目标机加载
docker load -i alas-redawnui-linux-arm64-image.tar.gz
```

目标机仍需本工程的 Compose、自己保管的 `.env` 和持久化数据；空数据卷的首次启动仍需上述后端与依赖资源。本次交付没有该镜像 tar。

## 5. 每次启动的行为

1. 空目标目录首次克隆；已有仓库只在干净、非游离且历史可快进时更新。未提交或未跟踪文件、分叉和游离 HEAD 会阻止更新；远端 fetch 失败时保留并使用现有代码。`ALAS_AUTO_UPDATE=false` 可关闭已有仓库更新。入口不执行 `reset --hard`、`clean` 或 `stash`，不改 origin。
2. 按项目文件、镜像入口、解释器和架构指纹选择私有环境，始终执行 `uv sync --locked`，排除 dev/default groups，不自动下载另一套 Python。锁或版本不兼容时停止准备。
3. 每次启动重新导入模块、检查 OpenCV/PyAV 图像往返与 Pydantic 2，对五套原始 ONNX 模型各执行一次 CPU 推理。成功后才写 `.ready`；该标记不会跳过下次探针。
4. 前端指纹变化时复制到私有目录，运行 `npm ci --include=dev` 与 `npm run build`；已有完整、指纹相同的产物会复用。不会把构建产物写回后端已跟踪文件。

工具路径、热重载和 WebUI 更新入口仅在内存中适配。适配器不修补后端源文件；后端自身的正常初始化和业务配置读写仍由后端负责。

## 6. 端口与密码

- 默认 `ALAS_BIND_ADDRESS=127.0.0.1` 控制宿主发布地址；ASGI 在容器内监听 `0.0.0.0:22267`。本机浏览器可经映射访问，其他电脑默认不能访问。
- 需要局域网访问时，将发布地址改为宿主局域网 IP 或 `0.0.0.0`，设置密码，然后执行 `docker compose up -d --force-recreate`。
- `ALAS_PORT` 只改变宿主端口，容器内端口仍为 22267。容器内 `127.0.0.1` 代表容器自己。
- 修改任意 Compose 环境变量后需要重新创建容器；`docker compose restart` 不重新加载 `.env`。
- 密码通过子进程环境传入工厂，读取后从后端环境移除，不拼接到命令行；显式 `--key` 优先。高级密码文件用法见 README。

## 7. 更新、备份与迁移

```bash
# 更新兼容的后端代码并重新检查依赖/前端（受 ALAS_AUTO_UPDATE 和安全快进规则约束）
docker compose restart alas
# 重建基础运行镜像
docker compose build --pull
# 应用新的镜像或 .env
docker compose up -d --force-recreate
```

持久化数据位于 `./data`，包括 `repository/`、`state/runtimes/uv-*`、`state/frontends/*`、`cache/`、`home/` 和单实例锁。停止、删除或重建容器不会自动清空绑定目录。

覆盖升级前先 `docker compose down`，备份 `.env` 和整个 `data/`，解压新源码包并保留这两个路径，再构建和重新创建。迁移设备前也先停止，恢复到目标机后确认数据卷读写权限适合该机的 Docker UID 映射、rootless/user namespace 和文件系统设置；没有“一律递归 chown 为 root”的要求。每个实例使用独立数据目录和端口，不同时共享运行中的数据卷。

## 8. 目标机验收

| 检查项 | 命令或操作 | 应检查的结果 |
| --- | --- | --- |
| 包完整性 | `sha256sum -c SHA256SUMS` | 所有列出的文件 `OK`。 |
| 镜像架构 | `docker image inspect alas-redawnui:linux-arm64 --format '{{.Os}}/{{.Architecture}}'` | `linux/arm64`。`docker images` 列表本身不显示架构。 |
| 容器状态 | `docker compose ps` | 容器运行且健康；不以仍处于 `starting` 自动判定正常。 |
| 健康入口 | `docker compose exec alas python /opt/alas-container/container.py healthcheck` | 退出码 0。 |
| 启动日志 | `docker compose logs --tail=100 alas` | 五模型探针通过及准备完成日志；必要时查看完整日志。 |
| 网页 | 浏览器访问配置的宿主地址与端口 | ReDawnUI 页面、密码保护和静态资源正常。 |
| 网络 ADB | `docker compose exec alas adb connect 设备IP:端口`，再执行 `docker compose exec alas adb devices` | 目标设备可连接。 |
| 业务 | 目标设备截图、真实截图 OCR、一个短任务 | 图像与控制方式适配，业务日志无异常。 |

白图 OCR 探针只检查模型能否执行，不评价真实截图识别质量；HTTP 健康检查不代表设备或游戏任务通过。

## 9. 排错

| 现象 | 检查方法与处理 |
| --- | --- |
| `exec format error` | 检查宿主与镜像架构，以及 Docker 是否已有可用的跨架构执行能力；可在原生 ARM64 主机重新构建。本包未验证 QEMU 配置。 |
| 拉取、apt 或 uv 引导失败 | 保留失败步骤和完整日志，检查该资源来源的网络及缓存；仅导入基础镜像不能解决所有下载。 |
| Python 3.14.9 断言失败 | 核对实际 Dockerfile 和基础镜像；不要跳过断言。 |
| 持续 `starting` / 变为 `unhealthy` | 看日志判断同步、探针、前端和 ASGI 进展；20 分钟只是健康启动宽限。宽限结束后也不代表入口会自动停止。 |
| `uv sync --locked` 失败 | 检查后端项目、锁、Python 范围、依赖源与完整报错；不要通过改写后端依赖文件绕过。 |
| 前端构建失败 | 检查后端前端锁、完整 npm 日志和镜像内 Node 版本。 |
| `TypeError: 'NoneType' object is not iterable` | 必须按完整堆栈定位对象和后端配置；当前容器入口没有证据证明由 UpdateServer 为空引起，不应填任意地址或恢复旧更新服务器。 |
| Git/数据卷权限错误 | 检查挂载目录、文件所有者、Docker 用户命名空间和实际容器身份；入口不会自动 chown。先备份并确定原因后仅调整必要路径权限。 |
| ADB 截图或控制失败 | 检查容器到设备的网络、ADB 状态及所选截图/控制方式。源码没有为 `ADB_nc` 失败提供“必定降级成功”的保证，host 网络也未在本机验收。 |
| 端口占用 | 改宿主 `ALAS_PORT` 并重新创建容器。 |

## 10. 本次验证边界

本次在 Windows 使用指定 DSH Python 重跑离线契约测试，并检查源码、Compose YAML、既有审计一致性和压缩包字节。最新结果以随包 `verification/README.md`、`python-tests.json`、逐项日志及 `offline-validation.json` 为准；`VALIDATION.md` 保留前一轮记录。

本机没有可用 Docker 命令，WSL 状态检查未成功，未安装系统组件。因此没有执行镜像构建、`docker compose config`、容器 HTTP、Linux ARM64 依赖安装、真实模型推理、ADB 或游戏任务验收。历史 90 个运行依赖/模型的静态审计只说明对应的锁与文件被核对，不等于安装或推理成功。

## 11. 凭据与交付

本包不包含用户凭据；自行生成的 `.env`、Git 凭据、SSH/ADB 密钥和 `data/` 需要私下保管。默认 Compose 不挂载 USB，也不使用特权模式。不要将已运行的数据卷直接当作源码包转发。
