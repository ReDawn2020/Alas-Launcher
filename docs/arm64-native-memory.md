# ARM64 容器：原生直连与内存回收

入口为 `docker/linux-arm64/headless.py`。只在 Linux 服务主进程启一个 `alas-memory` 线程，每 60 秒检查宿主机 MemAvailable 和 cgroup v2 有限额度余量。任一余量不超过 256 MiB 或对应总量的 5% 时，执行本进程的 `gc.collect()`，并在 libc 支持时执行 `malloc_trim(0)`。不回收模拟器或其他 Python 进程，不清系统缓存。设置 `ALAS_MEMORY_WATCHDOG=false` 并重建 ALAS 服务可关闭。

按原构建流程更新镜像。旧部署保留 /data、网络、原生 WebUI 密码和端口；移除旧 Gyre 挂载、注入用 PYTHONPATH、ALASGATE_ALASPP 和 ALAS_GYRE_*。使用原生 `/healthz`、`/api/v1/ws`，无需额外 API Token。切换前记录实例状态并备份 Compose，重建后核对健康、实例和 ADB。若需回滚启动器，使用原镜像和已去除旧挂载的 Compose，仅恢复 image 字段；不要覆盖用户数据或恢复旧 Token。

测试：`python -B -m unittest discover -s tests/python -p test_container_headless.py`。
