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

独立归档内完整步骤见 [构建说明](BUILD.md)，仓库中双架构说明见 [Docker 使用说明](../README.md)。本目录现已支持 `linux/amd64` 构建，名称保留以兼容既有 ARM64 配置与数据路径。构建源码包和已构建镜像是不同交付物，当前验证结果见 [验证记录](VALIDATION.md)。
