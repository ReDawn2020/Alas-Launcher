# Alas / ReDawnUI：Linux ARM64 Docker

这是**构建工程**，用于在 Linux ARM64 上运行当前 Alas / ReDawnUI 后端，通过浏览器访问。没有桌面启动器窗口。仓库地址、分支、配置和运行库与容器镜像分开保存；不接入原启动器的自更新、证书或发布服务器。

当前版本适配 `requirements.txt` 中包含 `mxnet==1.6.0`、`cnocr==1.2.2` 的后端。必须填写**包含 `gui.py`、`module/api/app.py` 和 ReDawnUI `frontend/` 的后端仓库**，不能填写桌面启动器源码地址。

## 首次使用

在 64 位 ARM Linux 主机上安装 Docker Engine 与 Compose v2，将本目录完整复制过去，然后执行：

```bash
cp .env.example .env
```

编辑 `.env`，填写自己的仓库地址和实际分支：

```dotenv
ALAS_REPO_URL=https://你的Git服务器/你的账号/你的Alas仓库.git
ALAS_REPO_BRANCH=main
ALAS_AUTO_UPDATE=true
ALAS_BIND_ADDRESS=127.0.0.1
ALAS_PORT=22267
ALAS_WEBUI_PASSWORD=自己设置的访问密码
```

分支不是 `main` 时要改为真实分支，例如 `master`。然后：

```bash
docker compose up -d --build
docker compose logs -f alas
```

本机浏览器打开 `http://127.0.0.1:22267`。如果从另一台电脑访问 ARM 主机，先把 `ALAS_BIND_ADDRESS` 改为该主机的局域网 IP 或 `0.0.0.0`，设置密码，再运行 `docker compose up -d`，浏览器访问 `http://ARM主机IP:22267`。

首次构建会下载约 462 MB 的 Conda 压缩依赖及系统包；首次启动还会安装后端依赖、构建前端，耗时取决于设备和网络。看到“准备完成，启动 ReDawnUI”且健康检查通过后再访问。可以用 `docker compose ps` 查看状态。

访问密码经子进程环境传入，由 ASGI 工厂读取后移除，不会被自动拼入进程命令行。环境密码为空时沿用后端已有的部署密码；高级用法中显式传入 `--key` 会优先于环境密码，`--run 实例名` 可在启动时选择实例。

## 更新方式

**更新自己的 Alas / ReDawnUI 代码**：把修改推送到 `.env` 指定的后端仓库分支，待任务适合停止时，在宿主执行：

```bash
docker compose restart alas
docker compose logs -f alas
```

启动入口会：

1. 首次向空数据目录克隆指定分支。
2. 后续只在工作区干净且历史可快进时更新；有未提交或未跟踪修改、游离 HEAD、分叉时跳过。
3. 网络临时不可用时保留并使用已有代码；首次克隆仍需要联网。
4. 依赖指纹变化时新建独立 Python 环境；前端源码变化时执行 `npm ci` 和生产构建。

不会执行 `reset --hard`、`clean`、`stash` 或改写已有 origin。容器中的 WebUI 旧更新按钮及自动更新任务由进程内适配器接管，提示从宿主重启容器；它不会调用原有的强制重置更新器。**游戏任务调度器不受此适配器修改。**

修改 `.env` 的仓库地址、分支或密码后，应执行 `docker compose up -d --force-recreate`；单纯 `restart` 不会重新加载 Compose 环境变量。切换分支同样必须满足快进要求，不会丢弃本地提交。

**更新 Docker 运行环境或启动入口**：取得新版构建工程，保留当前 `.env` 与 `data/`，执行：

```bash
docker compose build --pull
docker compose up -d --force-recreate
```

本方案没有预先发布到镜像仓库，因此 `docker compose pull` 不能代替本地构建。仅更新 Python 业务脚本通常无需重新构建镜像；迁移到新 OCR、Python 或不再兼容的依赖栈时需要相应的新镜像。

## 持久化和迁移

当前目录的 `data/` 绑定到容器 `/data`：

| 宿主路径 | 内容 |
| --- | --- |
| `data/repository/` | 独立后端 Git 仓库，包含正常运行产生的 `config/`、`log/` 和前端构建产物 |
| `data/state/runtimes/` | 各依赖版本对应的隔离 Python 环境、私有兼容清单和就绪标记 |
| `data/state/` | 前端指纹及单实例锁 |
| `data/cache/` | pip / npm 下载缓存 |
| `data/home/` | 容器工具用户目录、ADB 密钥等 |

停止、删除或重建容器不会清空这个绑定目录。迁移设备时先 `docker compose down`，备份整个 `data/` 和 `.env`，再在另一台 Linux ARM64 主机恢复。不同实例必须使用独立的目录和端口，不能同时共享同一数据卷。不要在容器运行期间从外部修改仓库。

已有配置可在容器停止后复制到 `data/repository/config/`。请只迁移自己的实例配置和必要的部署设置，勿把 Windows 的 `.venv`、`toolkit` 或整个旧 Python 环境复制进容器。启动适配器仅在内存中改用容器原生 Git / ADB / Python 路径，不覆盖迁移后的部署文件。ReDawnUI 自身仍会按原有流程读写业务配置。

## 设备和 ADB

镜像安装 Debian 原生 ARM64 ADB。ARM 主机运行 Alas，通过网络连接实际 Android 设备或另一台机器上的模拟器；此镜像不提供 Android 模拟器。

可先测试网络 ADB：

```bash
docker compose exec alas adb connect 192.168.1.20:5555
docker compose exec alas adb devices
```

然后在 ReDawnUI 的设备配置中填写同样的 IP 与端口。容器内的 `127.0.0.1` 指向容器本身，不能用它表示别的电脑上的 MuMu。若迁移了 Windows 专用截图/控制模式，也需在界面选择目标设备支持的方式。默认 Compose 不挂载 USB、不需要特权模式。

## 私有仓库

公开 HTTPS 仓库直接填 URL。私有仓库可使用 SSH deploy key，将专用密钥及已确认的 `known_hosts` 只读挂载到 `/data/home/.ssh/`；或者配置 Git 凭据文件。不要把访问令牌放进 Git URL。本工程不包含你的仓库代码、密钥、现有配置或登录信息。

## ARM64 依赖兼容说明

- Python 使用官方 Anaconda Linux ARM64 3.7.16，保留旧后端 Python 3.7 兼容性。
- 当前后端原锁是 MXNet 1.6，但它没有官方 PyPI ARM64 二进制。镜像采用官方 Anaconda **MXNet 1.5.1** 和对应共享库，仍在 CnOCR 1.2.2 声明的 `>=1.5,<1.7` 范围内。没有迁移到 CnOCR 2.x，也没有更换模型格式。
- NumPy 改为 1.19.5；SciPy / pandas / Pillow / matplotlib 等仅在**容器私有依赖副本**中使用相应 ARM64 版本。原始 `requirements.txt` 不改动。
- 原生 OpenCV 与 MXNet 共享库由同一份 Conda 锁提供，避免同时安装两套 cv2。PyAV 10.0.0 使用 Cython 0.29.37 从源码构建；psutil 等无 ARM64 wheel 的包由镜像内编译工具构建。`CC` / `CXX` / `AR` / `LDSHARED` 显式使用系统 GCC 工具，构建时先编译并导入一个真实 CPython 扩展，检查 Python 头文件及工具链。
- Conda 完整闭包为 114 个固定文件，`conda-linux-aarch64.lock` 包含 SHA-256；micromamba 引导程序也校验固定 SHA-256。依赖分别适用其上游许可证和频道条款。
- 每个新运行环境必须通过 `pip check`、主要模块同进程导入、MXNet 张量计算及 OpenCV/PyAV 图像转换才会启动网页。**这些启动检查不等于实际游戏任务与 OCR 模型推理验证。**

## 当前验证状态

工程在 Windows 宿主准备，此机器没有可用的 Docker / WSL / Linux ARM64 执行环境，且 Docker 官方镜像站连接被远端重置。因此当前交付物不是已构建的镜像 tar，未完成真实 `docker build`、容器 HTTP 启动或目标设备 OCR 推理测试。

已完成：官方 ARM64 Python / MXNet / OpenCV 完整依赖求解、显式锁读取验证；原生 MXNet 文件 ARM64 ELF 架构检查；仓库快进更新、改动保护、指纹、兼容清单、无桌面入口、密码和更新隔离等自动测试。最终验证记录见 [VALIDATION.md](VALIDATION.md)。

在 ARM64 主机上构建和启动后，可执行：

```bash
docker compose ps
docker compose exec alas python /opt/alas-container/container.py healthcheck
docker compose logs --tail=100 alas
```

确认健康后，在 ReDawnUI 中完成 ADB 截图、OCR 和一个短任务的实际验证。不要仅凭健康检查认为全部模拟器与任务都已验证。

如要传给不方便构建的另一台 ARM64 主机，可在已构建成功的机器上导出：

```bash
docker image save alas-redawnui:linux-arm64 | gzip > alas-redawnui-linux-arm64-image.tar.gz
```

目标机使用 `docker load -i alas-redawnui-linux-arm64-image.tar.gz`，仍需保留本目录的 Compose、`.env` 和数据卷。

## 文件

- [Dockerfile](Dockerfile)：Linux ARM64 镜像构建。
- [compose.yaml](compose.yaml) / [.env.example](.env.example)：启动与仓库配置。
- [container.py](container.py)：安全更新、私有环境、前端构建、健康检查与单实例锁。
- [headless.py](headless.py)：直接启动 ASGI，并以进程内适配禁用旧强制更新入口。
- [prepare_native.py](prepare_native.py)：暴露 ARM64 原生包及其真实元数据，避免 pip 误装 x86 wheel。
- [verify_compiler.py](verify_compiler.py)：在镜像构建中编译并导入原生 CPython 扩展。
- [conda-linux-aarch64.lock](conda-linux-aarch64.lock) / [requirements.lock](requirements.lock)：固定的基础运行库和兼容版本记录。
- [VALIDATION.md](VALIDATION.md)：实际检查结果及目标主机验收步骤。
- [LICENSE](LICENSE)：启动器工程沿用的 GPL-3.0 许可证。
