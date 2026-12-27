# RK3588 / RK3588S 可选镜像

复用容器内 ALAS 的 Python 3.14 和 NumPy，通过 ctypes 调用瑞芯微 C Runtime。无需额外 Python、RKNN Lite、宿主服务或网络端口。需要启用 RKNPU 驱动，使用含 module/ocr/rknn_native.py 与进程管理的 ReDawnUI。普通镜像不要求 NPU。不要同时挂载旧服务目录 /run/alas-ocr，否则继续使用原有服务。

自用构建：确认符合 [Rockchip SDK 许可](https://github.com/airockchip/rknn-toolkit2/blob/2c723177a94fac65cbc036d722907ddbc91980cf/LICENSE)，将已有授权的 AArch64 librknnrt.so 2.5.0 复制到本构建目录，命名为 rknn-runtime.so（构建校验 SHA256，源码包不含此二进制）。不需要在新主机重新安装运行库：可用 docker save/load 迁移已构建的自用镜像。不要将运行库或镜像公开再分发，除非已确认许可。

```sh
readlink -f /sys/class/drm/card1/device/driver  # 必须是 RKNPU，否则调整 ALAS_RKNN_CARD
cp /usr/lib/librknnrt.so ./rknn-runtime.so
docker compose -f compose.yaml -f compose.rk3588.yaml up -d --build
```

部署现成镜像时改用 `up -d --no-build`。在独立 OCR 服务或实例本地设置选择 RK3588 NPU。日志应包含 `[RKNN] Python 3.14`，首次识别后有 `[RKNN] Loaded`。ALAS 主库管理工作进程，更新推理代码无需重建镜像。工作进程异常退出后 15 秒重启，ALAS 连接故障时回退 CPU。恢复时先将推理设备切回 auto，使用原通用 Compose 重建 ALAS 即可，保留数据卷。不要给容器 privileged 权限。
