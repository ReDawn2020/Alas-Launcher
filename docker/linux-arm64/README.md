# Alas / ReDawnUI：Linux ARM64 Docker

这是在 64 位 ARM Linux 上构建并运行 Alas / ReDawnUI 的工程，通过浏览器访问，无需桌面窗口。当前版本面向 **Python 3.14、uv.lock 和 ONNX Runtime** 后端。交付物是构建源码包；尚未构建或导出镜像。

首次构建、资源边界与排错见 [构建说明](BUILD.md)。归档内的 `verification/README.md` 索引本次重跑测试和历史证据；`VALIDATION.md` 保留上一轮验证记录，其中的测试耗时不能当作本次结果。

后端仓库必须包含 `gui.py`、`module/api/app.py`、`pyproject.toml`、`uv.lock`、ReDawnUI `frontend/package-lock.json` 及原有五套 ONNX OCR 模型。请填写自己的后端仓库地址与实际分支，不能填写桌面启动器仓库。旧版只有 `requirements.txt` 的后端会明确停止准备，不会自动转换或修改其依赖文件。

## 首次使用

在 Linux ARM64 主机安装 Docker Engine 与 Compose v2，将本目录完整复制过去，执行：

```bash
cp .env.example .env
```

编辑 `.env`，填写真实仓库、分支和访问密码，例如：

```dotenv
ALAS_REPO_URL=https://你的Git服务器/你的账号/你的Alas仓库.git
ALAS_REPO_BRANCH=main
ALAS_AUTO_UPDATE=true
ALAS_BIND_ADDRESS=127.0.0.1
ALAS_PORT=22267
ALAS_WEBUI_PASSWORD=自己设置的访问密码
```

`main` 只是示例；实际使用 `master` 或其他分支时必须相应修改。然后：

```bash
docker compose up -d --build
docker compose logs -f alas
```

默认浏览器访问 `http://127.0.0.1:22267`。从其他电脑访问时，将 `ALAS_BIND_ADDRESS` 改为 ARM 主机的局域网 IP 或 `0.0.0.0`，设置密码并执行 `docker compose up -d --force-recreate`，再访问 `http://ARM主机IP:22267`。

镜像构建需要下载 Python/Node 基础镜像、Debian 软件包和固定摘要的 uv wheel；首次启动还会下载后端、同步 Python 依赖并构建前端。日志出现五模型探针成功与“准备完成，启动 ReDawnUI”后，使用 `docker compose ps` 查看健康状态。Dockerfile 的 20 分钟是健康检查启动宽限，不是构建/启动时长保证，也不证明 `starting` 期间没有错误；进度和失败原因以日志为准。镜像体积、最低磁盘/内存和首次准备耗时尚无本机实测。

密码通过子进程环境传给 ASGI 工厂，读取后从后端环境移除，不会自动拼到进程命令行。未设置环境密码时，沿用后端部署配置中的密码。显式传入 `--key`（包括显式空值）优先于环境密码；`--run 实例名` 可选择启动实例。高级部署可另加只读 secret 挂载和 `ALAS_WEBUI_PASSWORD_FILE` 环境变量，内容在 bootstrap 中读取，优先于 `ALAS_WEBUI_PASSWORD`；默认 Compose 未配置该挂载。

## 更新与覆盖升级

**更新后端代码**：将修改推送到指定后端分支，待任务适合停止时执行：

```bash
docker compose restart alas
docker compose logs -f alas
```

每次启动会按以下顺序准备：

1. 空目录首次克隆；已有干净、非游离且历史可快进的仓库才更新。有未提交或未跟踪文件、分叉或游离 HEAD 时跳过更新。远端不可用时继续使用已有代码。
2. 根据后端项目文件、镜像入口与解释器身份选择私有环境，并始终执行 `uv sync --locked`，使用项目自己的 override 和索引，排除 dev/default groups。保留 uv 默认隔离构建，禁止自动下载另一套 Python。
3. 每次启动都重新导入主要模块，检查 OpenCV/PyAV 往返、Pydantic 2，并对五个原始 ONNX 模型各执行一次 CPU 推理。失败时停止，不用旧 `.ready` 跳过检查。
4. 前端有变化时，将源码复制到私有目录，运行 `npm ci --include=dev` 和 `npm run build`。静态资源从该私有产物提供，避免构建改脏后端已跟踪文件。已有完整且指纹相同的前端会复用。

入口不执行 `reset --hard`、`clean` 或 `stash`，不改已有 origin、deploy 脚本、依赖声明、模拟器或任务调度源码。旧 WebUI 更新按钮与更新定时器通过进程内适配提示从宿主重启容器，不调用原强制更新器。后端正常初始化仍按自身流程读写业务配置。

**修改 `.env`**（包括仓库、分支、密码、端口）后执行：

```bash
docker compose up -d --force-recreate
```

`restart` 不重新加载 Compose 环境变量。切换分支仍要求快进，不丢弃本地提交。

**覆盖升级本工程**：先停止容器并备份 `.env` 和整个 `data/`，解压新版工程到原目录。发行包不含 `.env` 或 `data/`，保留这两个路径后执行：

```bash
docker compose build --pull
docker compose up -d --force-recreate
docker compose logs -f alas
```

从旧 Python 3.7/MXNet Docker 工程升级时，先确保选中的后端已有新版 uv 锁和 ONNX 模型。新环境使用 `uv-` 指纹目录，保留旧环境和配置，旧环境不会复用。旧工程的四个 Conda/MXNet 专用文件已从新版移除；覆盖解压不会自动删除本地遗留文件，新 Dockerfile 也不引用它们，无需运行旧脚本。

工程未发布镜像仓库，`docker compose pull` 不能代替本地构建。仅更新兼容的后端业务脚本一般无需重建镜像；后端 Python 范围不再包含 3.14.9 或需要新系统运行库时应取得相应新版工程。

## 持久化与迁移

| 宿主路径 | 内容 |
| --- | --- |
| `data/repository/` | 独立后端 Git 仓库与正常运行的 `config/`、`log/` 等数据 |
| `data/state/runtimes/uv-<指纹>/` | 按项目文件与镜像身份隔离的 Python 环境及就绪标记 |
| `data/state/frontends/<指纹>/source/` | 私有前端源码副本、node_modules 和 dist |
| `data/state/container.lock` | 跨准备与运行阶段保持的单实例锁 |
| `data/cache/` | uv、npm 下载缓存 |
| `data/home/` | 容器工具用户目录及 ADB 密钥等 |

默认将 `./data` 绑定到 `/data`。停止、删除、重建容器不会清空该目录。迁移设备前先 `docker compose down`，备份完整数据与 `.env`，再在目标 Linux ARM64 主机恢复。数据卷权限须适合目标机的容器身份、用户命名空间和挂载方式，入口不自动 chown，也没有要求将全部文件递归改为 root。每个实例使用独立的数据目录和端口，不同时共享数据卷。容器运行时不要从外部修改仓库。

迁移配置时只复制自己的实例配置及必要的部署设置到 `data/repository/config/`，不要复制 Windows `.venv`、`toolkit` 或旧解释器。主进程及 Python 3.14 forkserver/spawn 重载的任务子进程均会安装内存适配，使用容器原生 Git/ADB/Python 路径，不将这些覆盖值写入部署文件。保留数据卷中的原配置与旧环境有助于恢复，但旧环境不会因停止或准备失败自动删除。

## 设备与 ADB

镜像安装 Debian 原生 ARM64 ADB。Alas 通过网络连接实际 Android 设备或另一台机器的模拟器；镜像本身不提供 Android 模拟器。

```bash
docker compose exec alas adb connect 192.168.1.20:5555
docker compose exec alas adb devices
```

在 ReDawnUI 填写同样的 IP 与端口。容器内的 `127.0.0.1` 是容器本身，不能表示其他电脑的 MuMu。迁移 Windows 专用截图/控制模式后，需在界面选择目标设备支持的方式。默认 Compose 不挂载 USB，不使用特权模式。

## 私有仓库

公开 HTTPS 仓库直接填 URL。私有仓库可使用 SSH deploy key，将专用密钥和已经确认的 `known_hosts` 只读挂载到 `/data/home/.ssh/`，或配置 Git 凭据文件。不要把令牌或密码放进仓库 URL。构建包不包含后端源码、现有配置、用户密钥或登录信息。

## 运行环境与当前验证边界

- 镜像使用 `python:3.14.9-slim-bookworm`、Node 24 和固定 SHA-256 引导的 uv 0.13.5，限制目标 `linux/arm64`。依赖以所选后端的 `pyproject.toml`/`uv.lock` 为准。
- 历史静态审计所针对的后端要求 `>=3.14.6,<3.14.14`。Linux aarch64 普通 GIL CPython 3.14 的 90 个运行依赖中，87 个有匹配 wheel，3 个使用已下载并核对锁摘要的纯 Python sdist。该结论是对应项目/锁的静态发行包审计，不是成功安装记录。本次检查发现当前后端项目与锁使用 CRLF，原始 SHA-256 不同；仅将 CRLF 标准化为 LF 后与历史审计输入摘要一致。标准化只在校验内存中进行，未改后端文件；详细摘要见新离线报告。
- 后端有意 override `uiautomator2` 的 `packaging~=20.3` 为 `24.2`，因此不把普通 `pip check` 的这条已知元数据差异当作无差别失败门槛；实际 `uv sync --locked`、导入与模型推理仍必须通过。
- 五模型文件与原字典的名称、epoch、字典摘要、输出类别数已只读核对；实际 ARM64 推理由目标机启动探针执行，当前尚未完成。完整 OpenCV 所需图形共享库保留；ELF 外部共享库闭包尚未验证。
- 当前 Windows 检查未找到可用 Docker 命令，`wsl --status` 未成功（离线检查记录的原始退出码为 50）；没有执行真实镜像构建、`docker compose config`、容器 HTTP、Linux ARM64 依赖安装、实际模型推理或游戏任务。本次重跑结果见归档内 `verification/README.md`，历史结果见 [验证记录](VALIDATION.md)。本轮未安装系统 Docker/WSL/QEMU。

目标机启动后执行：

```bash
docker compose ps
docker compose exec alas python /opt/alas-container/container.py healthcheck
docker compose logs --tail=100 alas
```

健康检查通过后，再实际验证浏览器、ADB 截图、真实图像 OCR 和一个短任务。启动探针的白图推理只检验模型执行，不评价真实截图识别质量。

若要给另一台 ARM64 主机传递镜像，需先在构建成功的机器导出：

```bash
docker image save alas-redawnui:linux-arm64 | gzip > alas-redawnui-linux-arm64-image.tar.gz
```

目标机 `docker load -i alas-redawnui-linux-arm64-image.tar.gz`，仍需本工程 Compose、`.env` 与持久化数据。这是目标机操作说明，当前包不包含镜像 tar。

## 工程文件

- [构筑说明](BUILD.md)：目标机要求、构筑/离线构筑、验收清单与排错。
- [Dockerfile](Dockerfile)：Python/Node/uv 与系统运行库镜像。
- [Compose](compose.yaml) / [环境配置示例](.env.example)：仓库、端口及持久化。
- [启动入口](container.py)：快进更新、locked sync、私有前端、密码与数据卷锁。
- [无桌面入口](headless.py)：ASGI 工厂、静态资源及内存适配。
- [运行探针](probe_runtime.py)：主要导入、图像转换与五模型 CPU 推理。
- [运行环境说明](runtime.json) / [uv 引导摘要](uv-bootstrap.txt)：环境指纹输入与固定引导包。
- [验证记录](VALIDATION.md)：真实结果与未执行事项。
- [许可证](LICENSE)：本工程 GPL-3.0；依赖及基础镜像各遵循上游许可证。
