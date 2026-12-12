# 本地 Alas 适配说明

本文档说明启动器如何把一个已有的 Alas / ReDawnUI 仓库跑起来，以及环境准备、代码更新和兼容策略。启动器不改写 Alas 的任务配置、模拟器与调度代码、`requirements.txt` 或 `origin`；仓库代码按启动时的 Git 更新对齐（见下节）。

## 仓库定位

启动器按以下顺序确定要运行的 Alas 目录：

1. 命令行参数 `--repo-dir <目录>`（相对路径以启动目录为基准）；
2. 环境变量 `ALAS_REPO_DIR`，其次 `AZURPILOT_REPO_DIR`；
3. 可执行文件所在目录本身、相邻的 `Alas` 子目录；macOS 还检查可执行文件的 `../Alas`；
4. debug 构建额外尝试启动器源码根目录相邻的 `../Alas`。

自动命中条件是目录下存在 `gui.py`。都未命中时回退到可执行文件相邻的 `Alas` 子目录，供填写地址后克隆。显式传入的目录直接作为目标，不泛搜当前目录或其他磁盘。

设置页新增「安装目录」：可以浏览指定一个文件夹，启动器会在其中使用 `.alas`（运行数据、Python 环境、设置）和 `Alas`（源码仓库），不再在 exe 同目录安装任何东西。**浏览选中后会自动保存**；保存后请直接关闭整个设置窗口，启动器会自动重启让新目录生效（平时该分组保持折叠，首次启动时自动展开）。选定后它就是权威目标，`--repo-dir` 与 `ALAS_REPO_DIR`/`AZURPILOT_REPO_DIR` 仍然优先。

- 安装目录不再以 exe 旁的 `portable-root.txt` 保存：Windows 写入当前用户注册表 `HKCU\Software\ReDawn\ALASLauncher` 的 `InstallRoot`，其它平台写入用户配置目录（不在 exe 旁）。旧版 `portable-root.txt` 会在首次读取时自动迁移并删除。
- 第一次启动**不会**在磁盘上创建 `.alas` / `Alas`；选好安装目录并点「启动」后才创建并安装。首次运行的启动器设置暂时保存在系统数据目录，选定安装目录时会复制到 `<安装目录>\.alas`。
- 已保存的安装目录当前不可用（被移动、磁盘或网络位置未连接）时，数据暂存系统数据目录并给出提示，**不会**回退到 exe 同目录；启动时会明确提示重新选择安装目录。
- 没有选安装目录时，启动器仍会按 `gui.py` 优先顺序自动发现已有仓库，找不到才用 exe 相邻 `Alas` 按默认仓库克隆。
- 如果目标 `Alas` 只有 `gui.py`、缺依赖清单（`pyproject.toml`/`uv.lock` 或 `requirements.txt`）或 `module/` 源码，设置页会直接提示“目录不完整”，启动时也会提前报错并提示换目录或清空安装目录。

## 私有数据目录

选中安装目录时使用 `<安装目录>\.alas`；未选择时优先沿用已有便携安装的 exe 相邻 `.alas`（兼容老版本），否则使用系统本地数据目录，不会新建 exe 相邻的 `.alas`。可由 `ALAS_LAUNCHER_DATA_DIR` 指定独立目录。以下以 `<data>` 表示该目录。

## 代码仓库设置

设置页的“代码仓库”可编辑仓库地址与分支，保存在
`<data>/repositories/<key>.json`（`<key>` 为仓库路径的 SHA-256 前 20 位），
**不写入** `.git/config`。已有仓库可继续读取原 origin 和当前分支；未保存地址时界面保持空白。

- 保存只更新启动器自己的设置，**不立即拉取**；下次启动时才应用。
- **首次部署**：构建时可用 `AZURPILOT_DEFAULT_REPOSITORY` / `AZURPILOT_DEFAULT_BRANCH` 指定默认仓库。没有保存过设置、目标目录也还是空的时候，启动器会直接按这个默认值克隆（老启动器的做法），不再要求先手动填写；未指定默认值时仍会引导填写。
- 保存时会把仓库地址与分支同步写入仓库 `config/deploy.yaml` 的 `Deploy.Git.Repository` / `Deploy.Git.Branch`（只改这两行，其余配置、注释与缩进原样保留），之后每次启动更新前也会校准；这样 WebUI 的部署设置不需要再填一次。写不进去时保存会直接报错，避免两处配置分叉。
- 启动器保存的仓库选择是权威来源；`deploy.yaml` 里的代理、Python、`AutoUpdate` 等其它配置不会被改动。
- 还没在启动器里保存过仓库设置时，更新沿用仓库 `config/deploy.yaml` 的 `Git.Repository` / `Git.Branch`（与上游 `deploy.git` 同源，也是老启动器读取的配置）；两者都缺失时才退回 `.git/config` 的 origin 与当前分支。
- 更新语义与上游 `deploy.git` 一致：fetch 所选分支后把**仓库跟踪的文件**强制对齐到该分支（等价 `git reset --hard` 加分支切换）。只覆盖仓库跟踪的文件，**绝不清理未跟踪文件**，也不会 `git clean` 或改写 `origin`；因此用户自己放进仓库的文件、`config/` 下未跟踪的实例配置都会保留，而未提交的跟踪文件修改与本地提交会被丢弃。
- 更新前会清掉上次异常中断残留的 `index.lock` / `HEAD.lock`；fetch 失败时不动现有文件，继续用本地代码启动。
- 仓库地址中的用户名密码、查询参数和片段会从界面/日志/落盘中剥离；私有仓库请使用系统 Git 凭据管理或 SSH key，不要把令牌嵌入地址。

## 环境准备

启动器在 `<data>` 下保存工具、Python 环境与兼容依赖，不污染系统，也不向 Alas 仓库写入引导文件。

### 运行工具（Git / ADB）

优先复用：`ALAS_GIT` / `ALAS_ADB` 环境变量、`config/deploy.yaml` 中配置的路径、仓库 `toolkit/`、SourceTree 内置 git 与系统 PATH。都不可用时，Git 从 git-for-windows 官方发行、ADB 从 Android 官方 platform-tools 下载，SHA-256 校验后放入私有工具目录。Windows 上 git 的常见位置为
`C:\Users\<用户>\AppData\Local\Atlassian\SourceTree\git_local\cmd\git.exe`。

### Python 与依赖

仓库同时存在 `pyproject.toml` 和 `uv.lock` 时使用 uv 模式：

- 自动下载固定版本 uv 0.13.5，校验 wheel 的 SHA-256 后提取独立程序，放入 `<data>/tools/uv/0.13.5/`。不依赖系统 Python、PATH 中的 uv 或原 Python 3.7 toolkit。
- Python 下载与缓存分别放入 `<data>/tools/python/`、`<data>/tools/uv-cache/`。
- 环境位于 `<data>/environments/<仓库标识>/uv-<依赖指纹>/`，指纹包含 `pyproject.toml`、`uv.lock`、可选 `uv.toml` 与 `.python-version`。不使用或改装仓库 `.venv`。
- 每次启动运行 `uv sync --locked --no-dev --no-default-groups`。uv 验证完整的 `requires-python` 范围，包括补丁版本；旧锁文件或范围外解释器会导致准备失败。`ALAS_PYTHON` 可指定解释器，但仍须符合项目约束，依赖同步到私有环境。
- 同步后执行实际导入检查。对当前 Alas，先加载现有设备兼容层，再检查 Web 服务、图像和 OCR 依赖；不依赖 MXNet。
- 失败或取消保留已有环境、缓存和源码；显式修复会先归档对应的私有环境，再重新同步。
- 基础 Python 提供解释器和标准库，私有虚拟环境保存该项目的依赖，并引用基础解释器；二者不要求目录名相同，实际版本必须满足项目约束。不要手工重命名 `cpython-*`，也不要只改 `pyvenv.cfg`：Windows 的 uv Python 入口还可能内嵌旧解释器路径。
- 路径始终从当前启动器数据目录和所选仓库推导，不绑定盘符。启动前会实际检查已有虚拟环境；入口缺失、启动失败或基础解释器失效时，先将该私有环境保留为同级 `uv-<依赖指纹>-backup-<时间戳>`，再由 locked sync 选择兼容解释器并恢复依赖。读取环境配置、访问路径或创建检查进程时发生的文件系统错误会原样返回；取消不执行归档，同步失败不删除备份和缓存。
- 仓库标识包含仓库的绝对路径。整个便携目录搬迁后，新位置使用新的私有环境目录，从当前数据目录内复用 uv 管理的 Python 与依赖缓存；旧位置的环境、记录和仓库设置会保留，不会自动认领或删除。显式设置的 `ALAS_PYTHON` 或 `ALAS_LAUNCHER_DATA_DIR` 仍以用户配置为准，搬迁时需要一起检查。

没有上述项目文件的仓库保留原 requirements 兼容模式：按 `ALAS_PYTHON`、仓库配置、`toolkit/python.exe`、`.venv`、私有运行时的顺序查找解释器，并实际导入依赖。兼容解释器直接复用，不改装已安装的包。没有可用解释器时，用私有 micromamba 创建环境：普通 requirements 项目使用 Python 3.11；旧版 Alas（含 `mxnet==1.6` 或 `numpy==1.16`）使用 Python 3.7，并适配 NumPy、av 和 requests 版本。旧 MXNet 无原生 ARM 包。

requirements 模式使用私有目录内临时生成的 `requirements-compatible.txt`，不修改原 `requirements.txt`。uv 模式只读取项目声明和锁文件，不自动改锁。

### 自身残留运行时的恢复

启动和环境修复先等待本进程的旧后端清理完成，再在部署/更新前检查当前仓库组的历史私有环境。准备任务和每次后端启动各有独立会话凭证，包含数据目录身份、仓库标识、随机令牌及启动器 PID/启动时间；凭证记录保存在该组 `.runtime-sessions/`，供异常退出后的核对，当前不自动删除这些小记录。

只有旧启动器已确认退出、双协议会话字段与本地凭证全部一致，而且 Python 确实执行于目标私有环境，或 uv 正在对它执行有明确目标的项目 `sync` / 显式解释器动作，才恢复残留运行时。`uv run`（包括独立环境和 PEP 723 脚本）以及 `uv sync --script` 不凭继承的项目变量终止；目标不明确时只保守阻止环境修改。读取失败、其他安装、仍活跃的启动器及残缺标记均不强杀。旧协议兼容仅认私有 Python、当前仓库工作目录、私有兼容桥脚本、双 PID 和双密钥同时成立且旧 owner 已退出的组合。监听端口本身不构成归属证明。

每次终止都重查固定 PID、启动时间、会话和运行时类型。Windows 还用原始创建时间核对并在同一内核句柄上终止；Unix 使用 PID/秒级启动时间复核，仍有极小的 PID 复用竞态，未宣称同等内核身份保证。回收或退出等待最多五秒并可取消，未确认完成则停止本次准备并保留环境。旧后端的回收目标在停止时固定，等待期间继续持有环境租约；信息无法确认时宁可继续等待。

普通模拟器或外部 Python 单纯继承 `UV_PROJECT_ENVIRONMENT`、`VIRTUAL_ENV`、`CONDA_PREFIX` 不表示仍使用私有环境；独立 `uvx`、`uv cache`、版本/帮助命令也不凭这些变量回收。清除会话标记但仍执行私有 Python 的进程依然阻止环境修改。路径比较兼容 Windows 长短文件名及扩展路径前缀；无法确定的相对解释器和不可读运行时仍可能保守阻止已有环境的准备。

### 成功启动后的自动清理

依赖同步、实际导入检查和前端构建成功后，启动器仍先保留旧环境；只有本次托管后端进入运行态、根进程仍存活、既有认证 WS 完成 `session.hello` 并持续就绪至少两秒、回环 HTTP 首页返回 200 且为 HTML 时，才启动一次后台清理。没有通过全部条件、只执行环境修复、启动失败或用户取消时不清理。HTTP 就绪探测有两秒总期限并响应停止。清理结果记录在启动器日志，清理失败不会将已运行的服务改为失败。本次选中外部 Python、toolkit 或仓库 `.venv` 时，保守跳过该仓库组的私有环境清理。

- 仅扫描当前 `<data>/environments/<仓库标识>/` 的直接子目录，识别 `uv-<20 位小写十六进制指纹>`、对应 `-backup-<时间戳>`、`runtime` 与 `runtime-backup-<时间戳>`。实际选中的当前环境始终保留，不按后来变化的锁文件重新猜测。
- 准备与清理共用维护锁；每个选中环境从安装前开始持有跨进程使用锁，交给后端及其工作进程回收流程保管。锁文件位于环境外并保留，以免删除锁文件造成并发操作绕过互斥。
- 同步、重建或归档已有私有环境前也检查旧版/手工进程，确认占用或无法确认时停止准备并原样保留。删除前尝试取得候选环境锁，并检查进程命令行、解释器、工作目录及消费项目环境的 uv 动作，兼容没有使用锁的旧版或手工进程；不把普通进程继承的环境变量当作实际占用。相对解释器路径、相关进程信息不可读或扫描失败均保守保留。对历史修复备份还检查旧进程对归档前原目录的引用；仅本次完整会话匹配的后端在该原名检查中排除，其对候选备份本身的引用仍会阻止删除。后续成功启动再尝试；不会为释放空间杀进程。
- 当前环境、其他仓库组、未知名称、记录、npm/uv 下载缓存、共享基础 Python、用户配置的外部 Python、toolkit 和仓库 `.venv` 均不属于清理范围。uv 仍按原锁文件执行精确同步，不通过修改依赖声明来裁剪环境。
- 数据根以上的正常系统路径别名在开始准备时解析并固定；数据根、`environments`、仓库组和候选目录拒绝符号链接或 Windows reparse point。旧环境内部的链接只移除链接本身，保留目标文件。删除前复查路径和会话，停止/退出时取消剩余清理；已删除的过期依赖不会回滚。

### 前端构建

每次启动先检查仓库：若本次把仓库跟踪的代码对齐到了**新的提交**（`Updated`），启动器会**删除本地 `frontend/dist` 与构建指纹**，再完整重建，避免旧 chunk 被复用。没有更新时，只有完整构建指纹匹配且 `frontend/dist/index.html` 存在才直接复用，不重新安装依赖或运行构建。依赖文件（`package-lock.json` 等）或 `frontend/src` 变化同样会改变指纹并触发重建。

重建分为两个阶段：先在仓库的 `frontend/` 目录执行 `npm ci --include=dev --include=optional --no-audit --no-fund`，按已有锁文件重新安装包含开发依赖的构建环境；成功后再调用原有 Python helper `prepare_frontend(rebuild=True)`。这解决了旧 `node_modules` 缺少 `pinyin-pro`、而该依赖已经存在于锁文件中的情况，无须修改 Alas 的源码、依赖声明或锁文件。构建要求 Node.js 24 或更新版本：达标工具可以复用，不足时使用启动器私有目录内的 Node.js 24 便携包，不修改系统 Node.js。

重建前先使旧成功记录失效；只有依赖安装与构建均成功退出、且确认 `frontend/dist/index.html` 存在后，才原子写入新的成功记录。入口未生成时明确报错并保持记录无效，不能仅凭 helper 返回成功就复用产物。

两个阶段均使用可取消的 `TaskChild`，每阶段超时 30 分钟；标准输出与标准错误分别采集，各保留最多 32 KiB 的日志尾部并脱敏。错误提示区分 `npm ci` 依赖安装、Python helper 构建或入口输出缺失，提示查看启动器日志；失败或取消时保留源码和诊断日志。

## 本地代理

设置页提供「使用本地代理」开关与代理地址输入框。打开开关并填入地址后，启动器在需要联网下载 Git/ADB 组件、Python 与依赖、Node.js 便携包以及 **Git 拉取/克隆/抓取源码**时都经该代理出网（如 `http://127.0.0.1:10809`）。

- 只接受 `http` / `https` / `socks5` / `socks5h` 协议的地址，拒绝内嵌用户名密码、控制字符与过长内容；地址末尾斜杠会被忽略。
- 只保存代理地址本身，不含任何凭据，也不进日志。
- 开关关闭即直连；关闭开关不会清除已保存的地址，下次开启即可复用。
- 保存代理**不触发仓库更新**，下次启动时才生效。
- 代理通过 `HTTP_PROXY` / `HTTPS_PROXY` 环境变量注入 micromamba、pip 与 Git 子进程；Git 的 SSH 传输不经过 HTTP 代理。`NO_PROXY` 固定排除 `127.0.0.1` 与 `localhost`，避免干扰本机服务。
- 留空即直连，等同未设置。

## 下载源

设置页可分别选择 Git/ADB 组件、Python、Node.js、PyPI 的来源；默认 `自动` 在“系统简体中文 + 北京时间”时优先国内镜像（CNB / npmmirror / 阿里云），否则走官方源。带摘要的工具下载使用同一组 SHA-256，失败时回退。

uv 引导包使用所选 PyPI 镜像并回退官方源，Python 下载使用所选 Python 镜像并回退官方源。uv 项目的包索引与下载地址由项目配置和锁文件决定，启动器的 PyPI 选择不会改写它们；切换项目索引需要开发者显式重锁。已配置的本地代理仍应用于同步进程。

## 兼容桥

`python/bridge.py` 是运行时注入的 ReDawnUI 适配桥（Python 3.7+，仅标准库），由 Rust 内嵌后写入私有运行目录再执行。它只做内存级 patch：

- 把启动器 WS 通道（`/api/v2/launcher/ws`）与旧版 `/api/v1/ws` 的免密信任登录、自启控制、通知桥接接入后端，不落地任何密码；
- 拦截 `subprocess.Popen`，让带 `AP_LAUNCHER_JOB_BREAKAWAY=1`（或别名 `ALAS_...`）的显式独立子进程脱离 Job，其余 Python worker 随后端回收；
- 不写任何仓库文件，退出即失效。

测试位于 `tests/python/`，运行 `python -m unittest discover -s tests/python -p "test_*.py"`。

## 背景视频与音乐

设置页「界面」支持自定义背景图、背景视频、「播放背景音乐」和「关闭背景视频」。默认循环播放内置视频且静音；背景音乐来自当前视频的音轨，不额外下载音频。选择图片会自动关闭背景视频，选择视频会自动取消「关闭背景视频」，清除视频会恢复内置视频；关闭视频后显示自定义背景图，没有图片时使用内置静态图。

- 视频选择支持 MP4、WebM、M4V、MOV、OGV；推荐 H.264/AAC 编码的 MP4，实际解码能力由系统 WebView 决定。自定义视频无法播放时回退内置背景，并在设置页提示。
- 图片和视频复制到 `<data>/backgrounds/`，使用文件内容摘要区分文件名；移动、删除原文件后仍可使用。取消选择、复制失败或设置保存失败不会覆盖原设置与媒体文件。
- 五种语言的设置即时生效并持久保存。背景视频以启动器「减弱动态效果」开关为准，不受系统减少动画偏好覆盖；开启该开关、首页隐藏与最小化时暂停视频和音轨，关闭开关或恢复可见后按偏好继续。
- Windows 托盘右键参考明石源使用 Fluent 自绘菜单（圆角、阴影、图标、深浅主题），始终提供「首页 / 显示或隐藏 / 退出」。页面就绪后显示，Esc、失焦或点击动作后收起；方向键/Home/End/Tab 可选菜单项，长实例列表在工作区内滚动。「首页」唤起启动首页；「显示或隐藏」在运行中切换 WebUI，未运行时切换首页。任务进行中退出先确认取消，服务正常运行时退出沿用后端及其工作进程的回收规则。
- Alas 后端运行后，托盘通过本机 `/api/v1/ws?channel=control` 的 `instances.list` 读取实例，点击实例调用 `scheduler.start` / `scheduler.stop`，与 WebUI 使用同一调度器。支持单个实例启停和「全部启动 / 全部停止」；全部启动只处理已停止或错误的实例，全部停止只处理运行中的实例，更新中的实例保持原状。启停后会重新读取状态。使用访问密码时沿用当前后端部署配置认证。

## 平台限制

| 项 | Windows | macOS | Linux |
|---|---|---|---|
| 窗口/托盘/通知 | Fluent 自绘托盘菜单 | 原生菜单，隐藏 Dock 图标 | 隐藏窗口 |
| Python 自动安装 | uv 项目按锁文件；旧版用 micromamba | 同左 | 同左 |
| 旧版 Alas（MXNet 3.7） | 仅 x86_64 | 不支持 | 仅 x86_64 |

uv 引导支持三平台的 x64 / ARM64；项目能否安装仍取决于锁定依赖是否提供对应平台的发行包。三平台均可通过 `ALAS_PYTHON` 指定解释器；uv 模式仍需符合项目版本范围并同步私有环境。

## 启动 / 停止

- 启动流程：定位仓库 → 检查并补齐 Git/ADB →（可选）把仓库跟踪的文件对齐到所选分支 → 准备 Python 与依赖 → 构建前端 → 启动 `gui.py`（WebUI 端口 22267）。
- 停止只回收当前后端会话及其 Python worker，不连带关闭已显式脱离的模拟器，也不删除环境文件。
- 环境修复只重装启动器自己的工具并重建私有 Python 环境，保留源码、配置、origin 与用户改动。

## 构建验证

见仓库根 `README.md` 的“构建与验证”一节。要点：生产构建需先
`npm --prefix frontend run build`，再 `cargo build --release --features custom-protocol`；
Windows 构建的 manifest 要求管理员权限，本地会弹 UAC。

需要单独验证 uv 项目环境时，可显式运行以下 ignored 测试。先选择真实开发仓库与独立的数据目录；该入口仅准备 Python 和前端，不更新仓库、不启动 `gui.py` 或游戏任务。

```powershell
$env:ALAS_REPO_DIR = 'C:\path\to\Alas'
$env:ALAS_LAUNCHER_DATA_DIR = 'C:\path\to\isolated-launcher-data'
cargo test --locked --features custom-protocol --bin ALASLauncher setup::tests::prepare_local_uv_project_without_launching_backend -- --ignored --exact --test-threads=1
```

另有 `uv_runtime::tests::real_uv_sync_preserves_project_and_rejects_out_of_range_python`，显式指定 `ALAS_UV_TEST_EXE` 和 `ALAS_UV_TEST_PYTHON` 后可离线验证私有环境、过期锁和解释器范围检查。若宿主不允许子进程写入系统临时目录，可将 `ALAS_UV_TEST_TEMP` 指向工作区内已创建的独立测试目录。
