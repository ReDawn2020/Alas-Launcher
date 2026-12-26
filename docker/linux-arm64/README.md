# Linux ARM64 Docker

本目录提供 `linux/arm64` 的默认 Compose，也保存 ARM64/x86_64 共用的 Dockerfile、Python 入口和构建脚本。x86_64 在仓库中使用相邻 `../linux-amd64/compose.yaml`，生成的独立构建包内 Compose 已指向本地文件。

```bash
cp .env.example .env
# 编辑 .env：填写后端仓库、实际分支和访问密码
docker compose config --quiet
docker compose up -d --build
docker compose logs -f alas
```

浏览器默认访问 `http://127.0.0.1:22267`，持久化到 `./data`。

## 升级 OCR 探针

探针随镜像打包，更新后端仓库不会替换旧探针。若启动时出现 `AlOcr` 缺少 `_session` 或识别结果类型不兼容，先确认已使用本版构建文件，再用原 Compose 项目、`.env` 和 `./data` 挂载执行 `docker compose up -d --build`。无需删除实例配置和旧的 Python 环境。ARM64 和 x86_64 共用这段检查。

每次启动都用一张合成白图分别调用 `azur_lane`、`azur_lane_jp`、`cnocr`、`jp`、`tw` 五个识别入口。旧版 CnOCR 应返回字符列表，新版 AlOcr 应返回字符串。新版探针使用独立的 ONNX Runtime CPU 设置和默认语言模型，不读取或修改实例的加速选项。探针从实际完成识别的会话读取 `CPUExecutionProvider`，任何一项失败就停止启动；五项 `inference: passed` 只说明本地模型能够推理，不代表实机识别准确率或 RK3588 NPU 可用。

独立归档内完整步骤见 [构建说明](BUILD.md)，仓库中双架构说明见 [Docker 使用说明](../README.md)。本目录现已支持 `linux/amd64` 构建，名称保留以兼容既有 ARM64 配置与数据路径。构建源码包和已构建镜像是不同交付物，当前验证结果见 [验证记录](VALIDATION.md)。
