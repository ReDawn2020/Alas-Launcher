# Alas / ReDawnUI Linux Docker

支持 **ARM64 (`linux/arm64`)** 和 **x86_64 (`linux/amd64`)**。容器直接运行 Python 后端并在浏览器提供 ReDawnUI，不需要图形桌面。两种架构使用相同 Dockerfile 和适配脚本，平台入口分别位于 `linux-arm64/` 与 `linux-amd64/`。

## 从仓库启动

在具有 Docker Engine、Buildx 和 Compose v2 的 Linux 主机执行，选择与宿主一致的目录：

```bash
# ARM64
cd docker/linux-arm64
# x86_64 则使用：cd docker/linux-amd64
cp .env.example .env
```

编辑 `.env`，填写 **Alas / ReDawnUI 后端仓库**（不是本启动器仓库）、实际分支和访问密码，然后运行：

```bash
docker compose config --quiet
docker compose up -d --build
docker compose logs -f alas
```

默认浏览器访问 `http://127.0.0.1:22267`。局域网访问请设置 `ALAS_BIND_ADDRESS=0.0.0.0` 或宿主局域网 IP，并设置 `ALAS_WEBUI_PASSWORD`；修改 `.env` 后用 `docker compose up -d --force-recreate` 应用。

后端必须提供 `gui.py`、`module/api/app.py`、`pyproject.toml`、`uv.lock`、`frontend/package-lock.json` 以及五套 ONNX OCR 模型。只有旧 `requirements.txt` / MXNet 环境的后端需要先升级。Python 版本范围须包含镜像的 **3.14.9**。

## 构建两种镜像

在仓库根目录执行：

```bash
# 分别构建并加载到当前 Docker Engine
bash docker/linux-arm64/build-image.sh arm64
bash docker/linux-arm64/build-image.sh amd64
# 一次构建两种架构，并分别导出可 docker load 的镜像归档
bash docker/linux-arm64/build-image.sh all dist/docker-images
```

镜像标签分别为 `alas-redawnui:linux-arm64` 与 `alas-redawnui:linux-amd64`。脚本会检查镜像架构并运行 Python/uv/Node/npm/ADB 冒烟检查；首次启动的后端依赖同步、模型推理与 HTTP 验收另行执行。跨架构构建和冒烟检查需要 Buildx builder 已具备对应原生节点或 QEMU/binfmt；脚本不安装系统模拟器。也可在两台原生主机分别构建。

如需发布单个自动选择平台的镜像标签，在已有镜像仓库权限与多平台 builder 的机器上执行（替换为自己的镜像地址）：

```bash
docker buildx build --platform linux/arm64,linux/amd64 \
  -t registry.example.com/your-name/alas-redawnui:latest \
  --push docker/linux-arm64
```

该命令是自行发布的用法示例，本工程未执行推送。

## 数据、更新与设备

每个入口将自己目录下的 `./data` 挂载到 `/data`；其中包含后端仓库、配置、运行环境、前端产物、下载缓存和 ADB 密钥。重建镜像、停止或删除容器不会自动清空数据。备份/迁移前先停止容器，保存完整 `data/` 和 `.env`。不要同时让两个容器共享同一运行数据目录。在同一宿主运行两份工程时，使用不同项目名（如 `docker compose -p alas-arm64 up -d` 与 `docker compose -p alas-amd64 up -d`）及不同宿主端口。

`ALAS_AUTO_UPDATE=true` 时，每次启动先 fetch，再将**跟踪文件和分支强制对齐到所选远端提交**。未提交的跟踪文件修改及本地提交会被覆盖。未跟踪/忽略文件保留，若其路径与目标跟踪文件冲突则停止更新并提示，不执行 `clean`，不改 origin。关闭更新可设为 `false`；远端不可用时继续使用已有代码。随后执行 `uv sync --locked`、五模型 CPU 探针，并在私有目录准备前端。探针每次启动都会运行，失败时保留已有数据以便排错。

网络 ADB 用法：

```bash
docker compose exec alas adb connect 192.168.1.20:5555
docker compose exec alas adb devices
```

在 ReDawnUI 中填写实际 Android 设备或远程模拟器地址；容器本身不含 Android 模拟器，容器的 `127.0.0.1` 也不代表宿主或另一台电脑。

## 分发构建包

在仓库根目录使用 Python 3.11+ 运行：

```bash
python tools/package_docker.py --output-dir dist/docker
```

输出 ARM64 与 x86_64 两个独立构建源码包及摘要。每包均包含完整 Dockerfile、对应 Compose、配置模板、运行脚本、构建脚本和许可证，解压后可在目标机执行 `docker compose up -d --build`。源码包不包含已编译 Docker 镜像；已构建镜像请用上面的 `build-image.sh` 导出，在目标机 `docker load -i <镜像归档>`。

详细配置、密码文件、迁移与验收见 [构建说明](linux-arm64/BUILD.md)。验证状态见 [验证记录](linux-arm64/VALIDATION.md)。本轮 Windows 主机未发现 Docker，WSL 未能提供 Linux 运行环境；可在此检查源文件、依赖下载与契约测试，真实镜像构建和设备任务仍需在具备 Docker 的目标机验收。
