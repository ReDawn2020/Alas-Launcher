# Linux ARM64 / x86_64 Docker 验证记录

日期：2026-12-11（Asia/Shanghai）。当前版本共用 Dockerfile 与运行脚本，分别提供 `linux/arm64`、`linux/amd64` 的 Compose 和独立构建源码包。**没有生成或验收已构建的 Docker 镜像。**

## 本轮实际验证

- 官方 Docker Compose **v2.40.3** 便携程序已下载，其 SHA-256 与同版本官方校验文件一致：`4c864dd7f879dd40366e087e68a8a02cbcf018be0128867b13369898e67e1532`。两份 Compose 的 `config --quiet` 均成功，再以 `config --format json` 检查各自 image/platform、共享 build context 与独立 data 挂载。
- uv **0.13.5** 的两个指定 wheel 均实际下载，与 PyPI 发布元数据和配置 SHA-256 一致；解开 wheel 检查内含 uv 为 ELF64，ARM64 `e_machine=183`、x86_64 `e_machine=62`。本步未执行 Linux 二进制。
- ARM64 wheel：17,784,583 字节，SHA-256 `2386c2dc9b59fc1d39b1c500e4319d71d3268232eb3b38e29cd6775d6269e8d4`。
- x86_64 wheel：17,211,825 字节，SHA-256 `fa8d26e08e34c29c0c4e820cf3181757086d547240b4f4d31ff1d8bd810ca946`。
- 最终全套 Python 回归：**128 项，123 通过、0 失败、0 错误、5 跳过**；测试框架耗时 115.461 秒，含发现阶段的 runner 总耗时 116.172 秒。跳过项均为未启用可选真实 Gateway 导入的 5 项测试，不是 Linux 后端实测。
- Python 测试使用 Windows AMD64 上的 DSH Python **3.12.14**；Starlette 0.48.0、httpx 0.28.1、anyio 4.16.0 等路由测试依赖只安装到启动器私有 `dist/docker-validation/python-deps/`。回归覆盖本地临时 Git 仓库、强制对齐与文件保护、uv 环境隔离、探针控制流程、密码与五语言、私有前端、真实内存 ASGI/HTTP/WebSocket 路由、两平台构建包白名单与摘要。
- 构建包测试核对平台、独立 context、许可证、逐文件及整包摘要、Linux shell 权限、已有归档不覆盖，以及不会混入 `.env`、data、secrets 或缓存。最终测试统计与逐项结果随交付保存在 `verification/tests.json` 与 `verification/tests.log`，报告见 `verification/REPORT.md`。
- Python 源码解析、构建脚本 `bash -n`、shell LF 换行及 `git diff --check` 均已检查；额外运行桌面启动器打包测试，5 项通过。

基线容器测试最初为 77 项，其中 8 项路由测试因缺少 httpx 跳过；安装私有测试依赖后最终全套重新运行。Git 测试首轮有两项 Windows 夹具差异（非法制表符文件名、符号链接绝对路径格式），已修正并重新执行；旧失败结果没有计为通过。

## 未完成的验证

本机没有 Docker/Podman 命令或可用 Docker daemon；`wsl --list --verbose` 退出 1 并显示安装帮助，未提供 Linux 容器环境。本轮只下载私有便携 Compose 做配置检查，未安装 Docker、WSL、QEMU 或系统服务。

Docker Hub `auth.docker.io` 连接超时（WinError 10060），Hub 标签接口 TLS 被重置（WinError 10054），因此未完成基础镜像标签与多架构 manifest 在线核验。输入报告显式记录该项跳过，不能当作镜像拉取成功。

尚未执行：

- 两架构真实镜像拉取、`docker buildx build`、镜像加载/导出及镜像内工具冒烟检查。
- Linux 上真实 `uv sync --locked`、`npm ci` / 前端构建、原生共享库加载与五模型推理。
- 真实容器 HTTP、浏览器访问、Docker healthcheck、停止信号及 Linux forkserver 进程行为。
- ADB 实际设备连接、截图、真实 OCR 与游戏任务。

单元测试中的原生依赖/模型采用受控替身，内存 HTTP 测试不运行真实 Alas 后端。历史 ARM64 后端依赖静态审计不代表当前两架构安装或运行成功。

## 目标机验收

按 [构建说明](BUILD.md) 在对应架构且具有 Docker 的主机构建并启动：

```bash
cp .env.example .env
# 填写后端 URL、实际分支和密码
docker compose config --quiet
docker compose up -d --build
docker compose logs -f alas
docker compose ps
docker compose exec alas python /opt/alas-container/container.py healthcheck
```

再检查镜像平台与五模型探针，验证浏览器、ADB 截图、真实 OCR 和短任务。可用 `bash build-image.sh <arm64|amd64> ./images` 在成功构建及工具检查后导出镜像归档。本轮交付的 `*-build.tar.gz` 是源码构建包，不能用 `docker load` 加载。

## 官方输入来源

- uv wheel 发布元数据：https://pypi.org/pypi/uv/0.13.5/json
- Compose 程序及校验文件：https://github.com/docker/compose/releases/tag/v2.40.3

验证工具：仓库根 `tools/verify_docker_inputs.py`；打包工具：`tools/package_docker.py`。这些工具不连接原启动器更新服务器，也不修改 Alas/MuMu 源码、依赖文件或 origin。
