# Linux ARM64 Docker 工程验证记录

更新时间：2026-12-09（Asia/Shanghai）

## 本机已实际执行

工作目录：`C:\Users\Administrator\Documents\AzurPilotLauncher`。本机为 Windows x64，没有可用 Docker Engine，`wsl --status` 未提供可用发行版；因此以下是源码、锁文件和测试验证，不是 ARM64 容器运行结果。

1. `python -B -m unittest discover -s tests/python -p 'test_*.py' -v`
   - 本轮最终实际结果：**72 项，67 通过、5 跳过，42.199 秒，exit 0**。
   - 5 个跳过项均为未启用的可选真实 Gateway 导入测试。
   - 其中 [容器测试](../../tests/python/test_container.py) 24 项全部通过，使用临时本地 Git 仓库验证克隆、快进、origin 保留、脏工作区/分叉/游离状态/断网保护、依赖清单与前端指纹。
   - 新增 [无桌面入口测试](../../tests/python/test_container_headless.py) 17 项全部通过，验证配置覆盖不落盘、旧更新入口隔离、五语言提示、真实工厂函数的密码消费与 `--key`/`--run` 优先级、密码文件读失败时不启动。
   - 这些测试不下载依赖，不连接模拟器，不启动真实后端。
2. `python -B dist/docker-checks/validate_engineering.py`
   - 通过。
   - 4 个 Docker Python 脚本均可按 Python 3.7 语法解析。
   - 显式 Conda 锁共 114 个固定包，合计 462,145,260 bytes。
   - 已保存的完整求解结果和显式锁 dry-run 结果均为 `success: true`，114 个文件名及 SHA-256 完全一致。
   - Compose YAML 静态解析通过：`linux/arm64`、绑定 `./data:/data`、`unless-stopped`、60 秒停止宽限、本机默认绑定均符合设计；不是实际 `docker compose config` 验证。
   - [许可证](LICENSE) 与根目录许可证逐字节一致。
3. `git diff --check`
   - 本轮 exit 0，无空白错误；仅提示其他并行工作中的 Rust 文件下次经 Git 写入会转换为 CRLF。
   - 新增未跟踪文件另以离线脚本检查行末空白和归档完整性，结果随交付包记录。

此前的 Conda 初次求解失败已经查明：所用频道不提供 `requests==2.22.0`。最终基础 Conda 环境改用频道可用版本，后端旧依赖通过隔离 venv 安装自己的兼容锁，避免混用 Conda 的 Python 包元数据；最终完整求解和显式锁 dry-run 均成功。此前失败不计为成功记录。

## 镜像内、但当前无法在本机执行的门槛

[Dockerfile](Dockerfile) 和启动入口在 ARM64 主机的镜像构建及首次启动阶段设置以下门槛：

- 用固定 SHA-256 的 micromamba 和 `@EXPLICIT` 锁安装原生 Python 3.7、MXNet、OpenCV 及完整共享库闭包。
- 用系统 `/usr/bin/gcc`、`g++`、`ar` 和 `LDSHARED` 编译并导入真实 CPython C 扩展，先验证编译器、Python 头文件和链接器配置。
- 用系统 FFmpeg 头文件构建 PyAV 10.0.0；启动前在同一进程导入 `mxnet`、`cv2`、`av` 和主要后端模块，并执行 MXNet 张量求和及 OpenCV/PyAV 图像往返转换。
- 执行 `pip check`、主要模块检查和前端构建后才启动 ASGI；容器启动后的 Docker 健康检查验证 `/healthz`。

这些步骤没有被 Windows 单元测试替代或冒充已成功。

## 目标 ARM64 主机验收

```bash
cp .env.example .env
# 编辑 .env：填写后端仓库 URL、真实分支和密码

docker compose up -d --build
docker compose ps
docker compose exec alas python /opt/alas-container/container.py healthcheck
docker compose logs --tail=100 alas
```

通过健康检查后，浏览器打开 `http://127.0.0.1:22267`；若改为局域网绑定，必须设置访问密码并使用 ARM 主机地址。随后应实际验证 ADB 连接、截图、OCR 和一个短游戏任务。健康检查只证明 WebUI 进程可用，不证明模拟器、OCR 模型或任务调度已经在目标设备上工作。

## 已知限制

- 尚未生成镜像 tar、未完成真实 `docker build`、未在 ARM64 运行容器、未执行 HTTP 浏览器访问、OCR 推理或游戏任务。
- Dockerfile 中的启动门槛和锁文件会在目标构建时捕获这些问题；若失败，应保留日志，不绕过 `pip check`/导入检查。
- 后端仓库必须包含 `gui.py`、`module/api/app.py` 和 ReDawnUI `frontend/`；`.env` 中不能填写桌面启动器仓库。
- 旧 WebUI 更新入口被进程内适配器改为提示宿主执行 `docker compose restart alas`；后端正常初始化仍可能按自身逻辑补写缺失业务配置。适配器不会持久化 Git/ADB/Python 工具覆盖值，也不修改 Alas/MuMu 源码。
- `ALAS_WEBUI_PASSWORD_FILE` 只在容器 bootstrap 读取；密码内容通过子进程环境传给 ASGI 工厂后立即移除，不拼入自动生成的命令行。显式 `--key` 仍优先于环境密码。
