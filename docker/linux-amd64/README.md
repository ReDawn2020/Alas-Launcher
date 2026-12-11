# Linux x86_64 Docker

本目录是 `linux/amd64`（x86_64）的 Compose 入口，运行文件共用相邻的 `../linux-arm64/` 目录。直接使用仓库时请保留完整 `docker/`；打包工具生成的 x86_64 构建包会包含全部运行文件，可独立复制。

```bash
cp .env.example .env
# 编辑 .env：填写后端仓库地址、实际分支和访问密码
docker compose config --quiet
docker compose up -d --build
docker compose logs -f alas
```

浏览器默认访问 `http://127.0.0.1:22267`。持久化目录为本目录下的 `data/`。

完整操作、双架构镜像导出和验证范围见 [Docker 使用说明](../README.md) 与 [构建说明](../linux-arm64/BUILD.md)。
