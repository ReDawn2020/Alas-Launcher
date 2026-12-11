# Alas Launcher 本地适配版

这个版本基于 AzurPilotLauncher 3.1.4，适配已有的 Alas / ReDawnUI 仓库。启动器独立维护桌面设置和运行工具，兼容桥不修改 Alas 的脚本、任务配置或模拟器调度代码。

## 保留的功能

- Windows、macOS、Linux 桌面窗口；全部五种语言（简中、繁中、英语、日语、猫娘语）。
- 启动、停止、托盘与调度器控制、系统通知、日志导出、开机自启和防睡眠。
- 静态背景、自定义图片、主题强调色与减弱动画。
- 自动准备 Python、Git、ADB、Node.js 和依赖；有 `pyproject.toml` 和 `uv.lock` 的项目使用私有 uv 锁定同步，旧版继续复用兼容环境。
- 启动时更新脚本仓库；设置中可独立编辑仓库地址和分支。

已移除原项目启动器自更新、金丝雀通道、Mirror 酱、背景视频与音乐，以及测试到期限制。

## 使用

把编译好的启动器放在 Alas 根目录，或用参数指定：

```text
ALASLauncher.exe --repo-dir C:\path\to\Alas
```

也支持 `ALAS_REPO_DIR` / `AZURPILOT_REPO_DIR`，需要指定已有 Python 时可用 `ALAS_PYTHON`。也可以在设置页的「安装目录」里浏览指定一个文件夹（其中放 `.alas` 运行数据和 `Alas` 源码；浏览选中即自动保存，关闭设置窗口后自动重启生效；设置保存在注册表/用户配置目录，不会在 exe 旁生成文件；命令行参数与上述环境变量优先）。源码开发运行时会识别相邻的 `Alas` 目录。

“代码仓库”设置默认读取本地 origin 和当前分支；若还没在启动器里保存过设置，第一次启动会使用构建时写入的默认仓库（`AZURPILOT_DEFAULT_REPOSITORY` / `AZURPILOT_DEFAULT_BRANCH`）直接克隆，没有默认值时才引导填写；已有仓库则沿用其 `config/deploy.yaml` 的 `Git.Repository` / `Git.Branch`（与老启动器一致）。保存会同时写入 `config/deploy.yaml` 的这两行（其余配置不动），下次启动才拉取代码。更新沿用上游 `deploy.git` 的语义：把仓库跟踪的文件强制对齐到所选分支（等价 `reset --hard`），你额外放进仓库的未跟踪文件不会被清理，启动器也不改写 origin；未提交的跟踪文件修改和本地提交会被丢弃。每次启动若仓库更新到了新提交，启动器会删除本地前端构建产物并完整重建一次。不要把登录令牌嵌入仓库地址；私有仓库请使用 Git 凭据管理或 SSH。

运行环境的兼容策略与平台限制见 [本地 Alas 适配说明](docs/local-alas.md)。

Linux ARM64 与 x86_64 的 Docker 构建、浏览器运行及镜像导出见 [Docker 使用说明](docker/README.md)。两种架构分别使用 `docker/linux-arm64` 与 `docker/linux-amd64` 的 Compose；可用 `python tools/package_docker.py --output-dir dist/docker` 生成独立构建包。

## 构建与验证

Node.js 24、Rust stable；Windows 还需要 C++ Build Tools 和 Windows SDK；Linux 需要 Tauri 2 的 WebKitGTK 等依赖。

```text
npm --prefix frontend ci
npm --prefix frontend test
npm --prefix frontend run build
python -m unittest discover -s tests/python -p "test_*.py"
cargo check --locked --all-targets --features custom-protocol
cargo test --locked --all-targets --features custom-protocol
cargo build --locked --release --features custom-protocol
```

首页资源由 Tauri 内嵌，发布程序不需要本地 Vite。启动器运行与构建都不再需要原项目的证书、更新服务器或发布密钥。该仓库保留 GPL-3.0 许可证和上游版权信息。
