# 构建与部署 Alas / ReDawnUI Linux Docker

支持 Linux ARM64 和 x86_64。镜像内使用 Python 3.14.9、Node.js 24、uv 0.13.5 与 Debian 原生 ADB；直接提供浏览器 WebUI，无需桌面。后端源码、依赖、模型及业务配置由你自己的后端仓库和数据目录提供。

## 首次启动

目标主机须有可用的 Docker Engine、Buildx、Compose v2，以及下载基础镜像、Debian 软件包、后端 Git 仓库、PyPI/npm 依赖的网络。磁盘、内存和首次耗时未实测，请为镜像、模型、独立 Python 环境及 npm 编译缓存留足空间。

独立源码包先执行 `sha256sum -c SHA256SUMS`。从仓库启动时，ARM64 进入 `docker/linux-arm64`，x86_64 进入 `docker/linux-amd64`；独立包直接进入解压后的目录。

```bash
cp .env.example .env
```

填写可访问的后端仓库地址并设置访问密码。新安装默认选择 `ReDawnUI` 分支，已有 `.env` 中指定的分支优先。

```dotenv
ALAS_REPO_URL=https://你的Git服务器/账号/你的Alas仓库.git
ALAS_REPO_BRANCH=ReDawnUI
ALAS_AUTO_UPDATE=true
ALAS_BIND_ADDRESS=127.0.0.1
ALAS_PORT=22267
ALAS_WEBUI_PASSWORD=自己设置的访问密码
TZ=Asia/Shanghai
```

后端须包含 `gui.py`、`module/api/app.py`、`pyproject.toml`、`uv.lock`、`frontend/package-lock.json` 和五套 ONNX OCR 模型，Python 版本范围须包含 3.14.9。不要填写启动器仓库，也不要把认证令牌嵌入 URL。只有旧 `requirements.txt` 的后端会明确失败，不自动改写依赖文件。

```bash
docker compose config --quiet
docker compose up -d --build
docker compose logs -f alas
```

浏览器默认访问 `http://127.0.0.1:22267`。若在其他机器访问，将 `ALAS_BIND_ADDRESS` 改为宿主局域网 IP 或 `0.0.0.0`，并设置密码。修改 `.env` 后执行 `docker compose up -d --force-recreate`；`restart` 不重新加载环境变量。

## 架构与镜像导出

| 机器 | Compose 平台 | 镜像标签 | uv wheel |
| --- | --- | --- | --- |
| Linux ARM64 / aarch64 | `linux/arm64` | `alas-redawnui:linux-arm64` | aarch64 manylinux，固定文件 URL 与 SHA-256 |
| Linux x86_64 | `linux/amd64` | `alas-redawnui:linux-amd64` | x86_64 manylinux，固定文件 URL 与 SHA-256 |

Dockerfile 依据 BuildKit 的 `TARGETARCH` 接受两个架构，并检查 Python 版本与解释器架构。Node 来自同目标平台的 Node 基础镜像，不把构建宿主的 Node 复制到另一架构镜像。uv 按目标解释器的架构标记选择固定 wheel；基础镜像标签尚未固定 digest。

在包含 Dockerfile 的目录执行：

```bash
# 自动识别当前 Linux 主机，构建、加载并检查工具
bash build-image.sh
# 指定架构；导出可供 docker load 的镜像归档
bash build-image.sh arm64 ./images
bash build-image.sh amd64 ./images
# 构建两种架构并分别导出
bash build-image.sh all ./images
```

仓库中的 x86_64 Compose 目录没有该脚本，运行 `bash ../linux-arm64/build-image.sh amd64 ./images`；独立包已包含脚本。跨架构 RUN 和工具检查要求 builder 已具备原生节点或 QEMU/binfmt。也可分别在原生 ARM64、x86_64 主机构建。脚本检查镜像架构和 Python/uv/Node/npm/ADB，不等同于后端运行验收。

目标机器加载镜像后，在同架构 Compose 目录启动：

```bash
docker load -i alas-redawnui-linux-amd64-image.tar.gz
# ARM64 使用其对应文件
docker compose up -d --no-build
```

空数据目录首次启动仍需联网克隆后端并安装依赖。只传基础镜像或应用镜像不等于完整离线部署。源码构建包不能用于 `docker load`。

## 启动与更新行为

1. 空目录首次克隆；已有 Git 仓库在 `ALAS_AUTO_UPDATE=true` 时 fetch 所选分支，然后强制将跟踪文件与分支对齐到该提交。未提交的跟踪文件改动与本地提交会被覆盖；未跟踪/忽略文件保留，有路径碰撞则停止并报错，不 `clean`、不 `stash`、不改 origin。远端 fetch 失败则继续使用现有代码。非 Git 目录不更新。
2. 依据项目文件、镜像入口、解释器和架构指纹选择 `/data/state/runtimes/uv-*` 私有环境，每次执行 `uv sync --locked`。不下载另一套 Python，不改后端的项目文件、锁和 override/index 配置。
3. 每次启动检查主要导入、OpenCV/PyAV 图像往返、Pydantic 2，并对五个 OCR 入口各执行一次 ONNX CPU 推理。旧版检查 CnOCR 的字符列表，新版检查 AlOcr 的字符串；两者都核对实际识别会话的 CPU 提供程序。失败时停止且保留环境，不借 `.ready` 跳过检查。
4. 前端源码变化时复制到 `/data/state/frontends/<指纹>/source`，运行 `npm ci --include=dev` 与 `npm run build`。相同指纹的完整构建可复用，不改后端已跟踪的前端产物。
5. 在内存中覆盖 Git/ADB/Python 路径和 WebUI 更新入口，然后启动 ASGI 服务。后端源码、模拟器和调度器模块不打补丁；业务配置由后端正常读写。

```bash
# 更新后端并重新检查依赖/模型；先确保任务适合停止
docker compose restart alas
# 更新基础镜像与系统运行环境
docker compose build --pull
docker compose up -d --force-recreate
```

## 持久化、迁移与密码

| 宿主路径 | 内容 |
| --- | --- |
| `data/repository/` | 后端 Git 仓库、`config/`、`log/` 等运行数据 |
| `data/state/runtimes/uv-*/` | 按项目、镜像及 CPU 架构隔离的 Python 环境 |
| `data/state/frontends/*/` | 私有前端源码副本、node_modules 与 dist |
| `data/state/container.lock` | 准备和后端运行期间保持的单实例锁 |
| `data/cache/` | uv/npm 下载缓存 |
| `data/home/` | 工具用户目录、ADB 密钥等 |

停止/重建容器不会自动删除 `data/`。备份或迁移前先 `docker compose down`，备份完整 `data/` 与 `.env`，恢复后检查数据卷权限适合目标 Docker 身份。更换 CPU 架构会创建新的 Python 环境；旧环境与配置保留。不要迁入 Windows `.venv` / toolkit。不同实例须使用独立数据目录、项目名（`docker compose -p 名称`）和宿主端口，同一数据卷不同时运行两个容器。

密码通过子进程环境传给 ASGI 工厂，读取后移除，不自动放进命令行。未设置环境密码时沿用后端配置；显式 `--key`（包括空值）优先。可在自定义 Compose 中只读挂载 secret 文件，并设置 `ALAS_WEBUI_PASSWORD_FILE`，其内容优先于环境密码。私有 Git 仓库可挂载专用 SSH 密钥和经确认的 `known_hosts` 到 `/data/home/.ssh/`，或使用 Git 凭据文件。发行包不包含这些凭据。

## 设备连接与验收

镜像不含 Android 模拟器，默认不挂载 USB、不用特权模式。连接网络设备或另一台机器的模拟器：

```bash
docker compose exec alas adb connect 192.168.1.20:5555
docker compose exec alas adb devices
```

在 ReDawnUI 填写同一地址；容器内 `127.0.0.1` 表示容器本身。Windows 专用截图/控制方式需要改为目标设备支持的方式。

```bash
docker image inspect alas-redawnui:linux-amd64 --format '{{.Os}}/{{.Architecture}}'
# ARM64 对应标签应显示 linux/arm64
docker compose ps
docker compose exec alas python /opt/alas-container/container.py healthcheck
docker compose logs --tail=100 alas
```

日志应出现五个模型 `inference: passed` 与“准备完成，启动 ReDawnUI”，HTTP `/healthz` 应成功，再验证浏览器登录、静态资源、ADB 截图、真实截图 OCR 和一个短任务。20 分钟健康启动宽限不是首次启动完成时间保证；白图探针不评价真实识别质量，HTTP 健康不代表设备任务通过。

## 可选的同机 ReDroid 管理

ALAS 默认随 Docker 启动，按需管理本机 ReDroid。希望由错峰调度决定设备何时开机时，请将对应 ReDroid 容器的重启策略设为 `no`，并在部署配置中保持一致。重启策略只管容器开机，ALAS 仍会恢复已启用的调度器。

在网页的「错峰运行」中把实例加入轮换组并指定普通名额。排队或空闲时，ALAS 可以关闭独占的本机 ReDroid。获得名额或执行豁免任务后，调度器按需唤醒它。独立运行沿用各实例自己的待机设置。不要让不同实例共用一个需要自动关机的设备。


仅用于与 ALAS 位于同一台 Docker 主机的实例。独立构建包已经包含可选的 `compose.redroid.yaml`。如果直接使用仓库中的 amd64 目录，请先从相邻的 linux-arm64 目录将该文件复制到 compose.yaml 旁。

将实际的 Docker 网络名及允许管理的容器名写入本地 `.env`，并设置强 WebUI 密码。例如

```dotenv
REDROID_NETWORK=android
REDROID_NAMES=ReDroid-1,ReDroid-2
```

```bash
docker compose -f compose.yaml -f compose.redroid.yaml config --quiet
docker compose -f compose.yaml -f compose.redroid.yaml up -d
```

启用 RK3588 时在上述两个文件之间加入 `-f compose.rk3588.yaml`。后续更新继续使用同一组文件。ALAS 模拟器设置中选择 ReDroid，填 `ReDroid-1:5555` 或留为 auto 并点击自动探测。多台设备时从列表选择，保存后再启停。仅有远程 ADB 的连接仍可操作游戏，无法管理远端容器。

**权限说明**　此选项将宿主机 Docker 套接字只读挂载到 ALAS。只读挂载仍允许向 Docker 发送管理命令。请仅使用受信任的后端仓库和分支，设置强密码并限制面板访问。ALAS 按名称白名单和网络校验容器，只有探测或启停时才访问本机接口。默认部署不挂载套接字，也无需安装 Docker 客户端。普通 ADB 连接可跳过此选项。

**旧部署迁移**　先升级到支持直管的 ReDawnUI。沿用原网络和容器名单，替换可选 Compose 文件并重新创建 `alas` 服务。确认原有实例可探测、错峰启停正常后，单独移除旧 `redroid-control` 容器和对应的空通信卷。自定义 Compose 需同步移除旧服务、`depends_on` 和通信卷，保留设备、网络和数据挂载。无需重建安卓实例。旧部署继续使用旧接口，直管配置错误时不会自动改用其他接口。禁用时先停止自动启停，再去掉可选文件并重新创建 `alas`。

## 排错与验证范围

- `exec format error`：检查镜像平台、宿主 CPU、builder 节点和跨架构执行支持，必要时在原生目标主机重建。
- Python/uv/npm/apt 失败：保留完整日志，检查下载源、磁盘、后端 Python 范围、项目锁与前端锁；不要用修改后端依赖文件绕过。
- 更新路径冲突：先备份并移开日志中指示的未跟踪/忽略路径，再重启；不要盲目清理整个数据目录。
- `starting` / `unhealthy`：查看日志定位同步、探针、前端或 ASGI 所处阶段。探针失败不会自动删除环境。
- 权限失败：核对挂载路径、实际 UID 映射和文件所有权，只修正必要路径，入口不自动递归 chown。
- 端口占用：修改宿主 `ALAS_PORT` 并重新创建容器。

本轮在 Windows 检查构建输入和容器契约测试；本机没有 Docker，WSL 未提供可用 Linux 环境，因此未完成真实镜像构建、容器 HTTP、两架构依赖安装、原生模型推理或设备任务。随交付的验证报告明确记录实测结果。历史 ARM64 发行包/模型审计不等于当前两架构运行验收。源码包中的 `SHA256SUMS` 与外部 `.sha256` 用于完整性校验，不是发布者签名。
