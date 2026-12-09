# 本地 Alas 适配说明

本文档说明启动器如何把一个已有的 Alas / ReDawnUI 仓库跑起来，以及环境准备、代码更新和兼容策略。启动器只负责启动，不改写 Alas 的源码、任务配置、模拟器与调度代码、`deploy/` 脚本、`requirements.txt` 或 `origin`。

## 仓库定位

启动器按以下顺序确定要运行的 Alas 目录：

1. 命令行参数 `--repo-dir <目录>`（相对路径以启动目录为基准）；
2. 环境变量 `ALAS_REPO_DIR`，其次 `AZURPILOT_REPO_DIR`；
3. 可执行文件相邻的 `Alas`、`../Alas`、当前目录、当前目录下的 `Alas`；
4. debug 构建额外尝试仓库根目录相邻的 `../Alas`。

命中条件是目录下存在 `gui.py`。都未命中时回退到启动器私有目录的 `backend` 子目录（通常为空，用于引导用户填写仓库地址）。

## 代码仓库设置

设置页的“代码仓库”可编辑仓库地址与分支，保存在启动器私有目录
`%LOCALAPPDATA%\AlasLauncher\repositories\<key>.json`（`<key>` 为仓库路径的 SHA-256 前 20 位），
**不写入** `.git/config`。首次打开时默认读取本地 `origin` 与当前分支。

- 保存只更新启动器自己的设置，**不立即拉取**；下次启动时才应用。
- 更新只允许 **fast-forward**；检测到工作区有未提交或未跟踪改动、游离提交、或本地与目标分支分叉时自动跳过，绝不 `reset` 或覆盖本地提交。
- 仓库地址中的用户名密码、查询参数和片段会从界面/日志/落盘中剥离；私有仓库请使用系统 Git 凭据管理或 SSH key，不要把令牌嵌入地址。

## 环境准备

启动器在私有目录 `%LOCALAPPDATA%\AlasLauncher` 下保存工具、Python 环境与兼容依赖，不污染系统，也不向 Alas 仓库写入引导文件。

### 运行工具（Git / ADB）

优先复用：`ALAS_GIT` / `ALAS_ADB` 环境变量、`config/deploy.yaml` 中配置的路径、仓库 `toolkit/`、SourceTree 内置 git 与系统 PATH。都不可用时，Git 从 git-for-windows 官方发行、ADB 从 Android 官方 platform-tools 下载，SHA-256 校验后放入私有工具目录。Windows 上 git 的常见位置为
`C:\Users\<用户>\AppData\Local\Atlassian\SourceTree\git_local\cmd\git.exe`。

### Python 与依赖

按 `ALAS_PYTHON`、仓库配置、`toolkit/python.exe`、`.venv`、私有运行时的顺序查找可用解释器，并通过一次导入探针验证 `uvicorn`、`numpy`、`av`、`cnocr` 等依赖是否就绪。命中兼容解释器则直接复用，不改装已安装的包。

没有可用解释器时，用私有目录内的 `micromamba` 创建隔离环境：

- 新版 Alas：`python=3.11` + `pip`；
- 旧版 Alas（`requirements.txt` 含 `mxnet==1.6` 或 `numpy==1.16`）：`python=3.7`，并把 `numpy` 钉到 `1.18.5`、`av` 钉到 `8.1.0`、`requests` 钉到 `2.22.0`，用 conda 装 `numpy`/`av` 后 pip 其余。旧版 MXNet 依赖无原生 ARM 包，仅支持 x86_64。

依赖安装使用临时生成的兼容清单 `requirements-compatible.txt`（位于私有目录），**不修改**原 `requirements.txt`。所有版本约束只改内存，不写回仓库。

### 前端构建

依赖/源码更新会改变指纹；指纹未变且已有 `frontend/dist/index.html` 时直接复用。否则用私有目录内的 Node.js 24 便携包，通过仓库自带的 `prepare_frontend(rebuild=True)` 构建，不覆盖源码。

## 本地代理

设置页提供「使用本地代理」开关与代理地址输入框。打开开关并填入地址后，启动器在需要联网下载 Git/ADB 组件、Python 与依赖、Node.js 便携包以及 **Git 拉取/克隆/抓取源码**时都经该代理出网（如 `http://127.0.0.1:10809`）。

- 只接受 `http` / `https` / `socks5` / `socks5h` 协议的地址，拒绝内嵌用户名密码、控制字符与过长内容；地址末尾斜杠会被忽略。
- 只保存代理地址本身，不含任何凭据，也不进日志。
- 开关关闭即直连；关闭开关不会清除已保存的地址，下次开启即可复用。
- 保存代理**不触发仓库更新**，下次启动时才生效。
- 代理通过 `HTTP_PROXY` / `HTTPS_PROXY` 环境变量注入 micromamba、pip 与 Git 子进程；Git 的 SSH 传输不经过 HTTP 代理。`NO_PROXY` 固定排除 `127.0.0.1` 与 `localhost`，避免干扰本机服务。
- 留空即直连，等同未设置。

## 下载源

设置页可分别选择 Git/ADB 组件、Python、Node.js、PyPI 的来源；默认 `自动` 在“系统简体中文 + 北京时间”时优先国内镜像（CNB / npmmirror / 阿里云），否则走官方源。所有来源共用同一组 SHA-256 摘要，失败时按顺序回退。

## 兼容桥

`python/bridge.py` 是运行时注入的 ReDawnUI 适配桥（Python 3.7+，仅标准库），由 Rust 内嵌后写入私有运行目录再执行。它只做内存级 patch：

- 把启动器 WS 通道（`/api/v2/launcher/ws`）与旧版 `/api/v1/ws` 的免密信任登录、自启控制、通知桥接接入后端，不落地任何密码；
- 拦截 `subprocess.Popen`，让带 `AP_LAUNCHER_JOB_BREAKAWAY=1`（或别名 `ALAS_...`）的显式独立子进程脱离 Job，其余 Python worker 随后端回收；
- 不写任何仓库文件，退出即失效。

测试位于 `tests/python/`，运行 `python -m unittest discover -s tests/python -p "test_*.py"`。

## 平台限制

| 项 | Windows | macOS | Linux |
|---|---|---|---|
| 窗口/托盘/通知 | 原生 Win32 托盘菜单 | 原生菜单，隐藏 Dock 图标 | 隐藏窗口 |
| Python 自动安装 | micromamba（x64 可用旧版 3.7） | 同上 | 同上 |
| 旧版 Alas（MXNet 3.7） | 仅 x86_64 | 不支持 | 仅 x86_64 |

三平台均可通过 `ALAS_PYTHON` 指定已有兼容解释器，绕过自动安装。

## 启动 / 停止

- 启动流程：定位仓库 → 检查并补齐 Git/ADB →（可选）fast-forward 更新 → 准备 Python 与依赖 → 构建前端 → 启动 `gui.py`（WebUI 端口 22267）。
- 停止只回收当前后端会话及其 Python worker，不连带关闭已显式脱离的模拟器，也不删除环境文件。
- 环境修复只重装启动器自己的工具并重建私有 Python 环境，保留源码、配置、origin 与用户改动。

## 构建验证

见仓库根 `README.md` 的“构建与验证”一节。要点：生产构建需先
`npm --prefix frontend run build`，再 `cargo build --release --features custom-protocol`；
Windows 构建的 manifest 要求管理员权限，本地会弹 UAC。
