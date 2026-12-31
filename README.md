# Alas Launcher 本地适配版

这个版本基于 AzurPilotLauncher 3.1.4，适配已有的 Alas / ReDawnUI 仓库。启动器独立维护桌面设置和运行工具，兼容桥不修改 Alas 的脚本、任务配置或模拟器调度代码。

## 保留的功能

- Windows、macOS、Linux 桌面窗口；全部五种语言（简中、繁中、英语、日语、猫娘语）。
- 启动、停止、托盘与调度器控制、系统通知、日志导出、开机自启和防睡眠。
- 后端开启错峰调度时，托盘会显示独立运行、轮换中、排队中、临时豁免和等待任务。点击排队中的实例仍可停止调度器。分组、名额和待机选项由 ReDawnUI 管理。
- 内置循环背景视频、自定义视频与图片、背景音乐开关、主题强调色与减弱动画。
- 自动准备 Python、Git、ADB 和依赖。仅需本地构建 WebUI 时才准备 Node.js。有 `pyproject.toml` 和 `uv.lock` 的项目使用私有 uv 锁定同步，旧版继续复用兼容环境。
- 启动时更新脚本仓库；设置中可独立编辑仓库地址和分支。

保留自建 Gitea 的启动器更新（发布见 `docs/launcher-update-ai-runbook.md`）；原项目更新服务器、金丝雀通道、Mirror 酱与测试到期限制保持移除。

在设置的「界面」分组选择「自定义背景视频」，可导入 MP4、WebM、M4V、MOV 或 OGV（实际播放取决于系统 WebView 的编解码器，推荐 H.264/AAC MP4）。「播放背景音乐」控制视频自身音轨，默认关闭；「关闭背景视频」切回自定义背景图或内置静态图。清除自定义视频后恢复内置视频；选择自定义图片会自动关闭视频，立即显示该图片。开启启动器中的减弱动态效果，或将首页隐藏、最小化时，视频与声音都会暂停；关闭该开关后允许播放，系统减少动画偏好不会覆盖这一选择。

Windows 任务栏托盘图标右键使用明石源的 Fluent 自绘样式（圆角、阴影、图标，跟随系统深浅主题），可打开「首页」、切换「显示 / 隐藏」或「退出」。服务运行时显隐切换针对 WebUI；未运行时针对首页。启动、修复等任务期间退出会先确认取消。

## 使用

把编译好的启动器放在 Alas 根目录，或用参数指定：

```text
ALASLauncher.exe --repo-dir C:\path\to\Alas
```

也支持 `ALAS_REPO_DIR` / `AZURPILOT_REPO_DIR`，需要指定已有 Python 时可用 `ALAS_PYTHON`。也可以在设置页的「安装目录」里浏览指定一个文件夹（其中放 `.alas` 运行数据和 `Alas` 源码；浏览选中即自动保存，关闭设置窗口后自动重启生效；设置保存在注册表/用户配置目录，不会在 exe 旁生成文件；命令行参数与上述环境变量优先）。源码开发运行时会识别相邻的 `Alas` 目录。

“代码仓库”设置默认读取本地 origin 和当前分支；若还没在启动器里保存过设置，第一次启动会使用构建时写入的默认仓库（`AZURPILOT_DEFAULT_REPOSITORY` / `AZURPILOT_DEFAULT_BRANCH`）直接克隆，没有默认值时才引导填写；已有仓库则沿用其 `config/deploy.yaml` 的 `Git.Repository` / `Git.Branch`（与老启动器一致）。保存会同时写入 `config/deploy.yaml` 的这两行（其余配置不动），下次启动才拉取代码。更新沿用上游 `deploy.git` 的语义：把仓库跟踪的文件强制对齐到所选分支（等价 `reset --hard`），你额外放进仓库的未跟踪文件不会被清理，启动器也不改写 origin；对齐前，启动器会把跟踪文件改动和可能失去引用的本地提交保存在本机的 `refs/alas-recovery/`。默认每次启动都会先拉取所选分支。本地改动、分叉提交和恢复点数量都不会让启动器跳过拉取。新版新增的文件与本地未跟踪的普通文件同名时，原文件会按相对路径备份到 Git 目录的 `alas-files-*` 下。遇到活动 Git 锁、目录与文件互相冲突、链接冲突或备份失败，启动器会提示处理，防止丢失数据。不要把登录令牌嵌入仓库地址；私有仓库请使用 Git 凭据管理或 SSH。

### 跳过更新与临时离线启动

- 在「设置 → 启动与运行」开启「启动时不更新 ALAS」，下次手动启动和自动启动都会直接使用当前本地代码。ReDawnUI 本次进程的自动更新调度也会暂停。关闭开关后恢复正常更新。首次安装请保持关闭，环境修复和缺失依赖的安装可能仍需联网。
- 「启动器更新」分组可单独开启「启动时不检查启动器更新」，仍可手动检查。两个开关默认都关闭。
- 拉取仓库失败时，若本地代码、网页资源与上次验证的解释器均匹配，点击「临时离线启动」即可仅本次跳过更新和下载。程序还会在本地检查依赖和实际导入结果。若文件不全或依赖损坏，请联网重试或修复。此选项不改变永久设置，游戏及联网任务仍需要网络。
- 用 `git for-each-ref refs/alas-recovery/` 查看本地恢复点，用 `git show <恢复点>` 检查内容。对工作区修改，可在干净的独立工作目录中使用 `git stash apply --index <恢复点>` 恢复。对本地提交，可用 `git branch <新分支名> <恢复点>` 保留。恢复点不随普通推送上传。
- 新版启动器发起更新时会验证摘要和平台，在同一目录内准备临时文件。新版未能在 60 秒内完成首页初始化时，旧版副本会尝试恢复并跳过一次自动检查。旧版发起的首次升级仍沿用旧流程。现有 HTTP 清单与同源摘要不提供独立的来源认证。


「设置 → 启动与运行 → 本地构建前端」默认关闭。下次启动或修复时优先使用仓库自带的 WebUI，缺失且无法从本地提交恢复时才回退到本机构建。开启可恢复原有按提交和源码指纹构建的行为。开关只影响 WebUI，不影响启动器自身打包。

运行环境的兼容策略与平台限制见 [本地 Alas 适配说明](docs/local-alas.md)。

WebUI 端口被占用时，首页的占用确认框会列出监听进程和 PID；只有用户同意后，启动器才会重新核对进程身份并终止允许的占用进程，再继续启动。未知归属程序不会被自动结束。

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
