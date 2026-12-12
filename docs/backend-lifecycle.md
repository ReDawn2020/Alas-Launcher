# 后端进程生命周期

`ManagedBackend` 管理 `gui.py` 及其工作进程，退出启动器时应保留已经启动的模拟器。
模拟器显式关闭、定时重启和故障恢复仍由 AzurPilot 的相应功能决定。

## 环境变量兼容

启动器同时设置以下两套环境变量，新后端可读取 `AP_` 名称，现有后端继续读取 `ALAS_` 别名：

| 用途 | 新名称 | 兼容名称 |
| --- | --- | --- |
| 子进程归属 | `AP_LAUNCHER_PID` | `ALAS_LAUNCHER_PID` |
| 启动器启动时间 | `AP_LAUNCHER_START` | `ALAS_LAUNCHER_START` |
| 数据目录身份 | `AP_LAUNCHER_INSTALL` | `ALAS_LAUNCHER_INSTALL` |
| 仓库标识 | `AP_LAUNCHER_REPOSITORY` | `ALAS_LAUNCHER_REPOSITORY` |
| 本次会话 | `AP_LAUNCHER_SESSION` | `ALAS_LAUNCHER_SESSION` |
| Windows Job 脱离能力 | `AP_LAUNCHER_JOB_BREAKAWAY` | `ALAS_LAUNCHER_JOB_BREAKAWAY` |
| WebUI 免密信任密钥 | `AP_WEBUI_TRUST_SECRET` | `ALAS_WEBUI_TRUST_SECRET` |

归属、会话和信任字段仅注入对应子命令，不写入启动器的全局环境；准备任务的线程作用域与每次后端启动使用独立会话。完整归属字段须与当前数据目录/仓库组内 `.runtime-sessions/` 的凭证匹配。清除任一字段后不再允许凭会话强杀；若进程仍实际执行私有环境内的 Python，则继续阻止环境修改。普通 native 进程单纯继承环境变量不构成回收依据。
后端启动独立模拟器时应清除两套 PID、启动时间、安装、仓库和会话标记，以及 Job 能力和信任密钥；兼容桥在生成 breakaway 子进程时移除这些私有字段。

停止时固定待回收的运行时身份，不把后来出现的新会话纳入旧回收线程。后台清理在派发前登记完成凭据，确认目标退出、释放环境租约之后才通知；启动/修复先作五秒可取消等待，超时保留环境并报占用。身份不可读继续等待，确认已复用的 PID 则结束旧目标。

启动前只恢复本安装、当前仓库组内且 owner 已确认退出的旧运行时；目标环境检查在部署/更新前执行，端口检查在后端启动前执行。其他安装、未知归属和已脱离的独立进程均不强杀。Windows 重新核对原始创建时间后在固定句柄上终止；Unix 保留 PID/秒级启动时间复核，存在极小复用竞态。详见 [本地运行说明](local-alas.md#自身残留运行时的恢复)。

## Windows Job 与模拟器

Windows 会将 Job 归属传给后代；即使 AzurPilot 使用短命的 `cmd /c start` 断开进程树，
模拟器也仍在原来的 Job 中。因此 `TerminateJobObject` 会连带关闭它。
此外，模拟器若同时继承 `AP_LAUNCHER_PID` 和 `ALAS_LAUNCHER_PID`，也会命中启动器的环境标记兜底清理。

`src/backend_process.rs` 创建后端 Job，设置以下限制：

- `JOB_OBJECT_LIMIT_BREAKAWAY_OK`：允许子进程显式请求脱离。
- `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`：最后一个 Job 句柄关闭时回收普通 worker，包括根进程提前退出后的后代。

不能使用 `JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK`，否则普通 Python worker 也会自动脱离。
Python 根进程先以挂起状态创建，登记到 Job 后再恢复；登记或恢复失败时终止并回收根进程，避免启动竞态和残留。
Job 句柄由 `OwnedHandle` 持有，初始化失败、正常退出及错误展开均会释放。
显式终止后除等待根进程外，还查询 Job 的活动进程数，最多等待 5 秒确认普通 worker 全部退出；
超时或查询失败返回错误，避免把后端根进程退出误报为整组清理完成。

启动器向后端同时注入 `AP_LAUNCHER_JOB_BREAKAWAY=1` 和 `ALAS_LAUNCHER_JOB_BREAKAWAY=1` 作为能力声明。配套 AzurPilot 的
`PlatformWindows.execute(wait=False)` 为启动 cmd 增加 `CREATE_BREAKAWAY_FROM_JOB`，
并从复制的环境中移除 `ALAS_LAUNCHER_PID`、`ALAS_LAUNCHER_JOB_BREAKAWAY` 和
`ALAS_WEBUI_TRUST_SECRET`。模拟器及其后代因此既不属于后端 Job，也不会被残留进程扫描误杀。
该能力变量是双方协议，不能只更新一边就声称修复；旧 AzurPilot 不请求脱离，旧启动器不允许脱离。
Unix 仍使用现有进程组逻辑。

## 验证

`cargo test --locked backend_process::tests` 使用测试程序自身充当后端、worker 和模拟器，
检查显式终止、丢弃句柄及根进程提前退出三条路径：根进程与普通 worker 退出，显式脱离的模拟器继续存活。
测试通过已打开的专用进程句柄清理伪模拟器，不操作真实模拟器。
AzurPilot 侧的 `tests.test_emulator_process_lifetime` 验证能力判断、环境清理、同步管理命令与失败分支。

启动器的 Windows 清单要求管理员权限，未提权时完整测试程序会因错误 740 无法启动。
可在临时 Cargo 测试项目中通过 `#[path]` 加载原始 `backend_process.rs` 与 `window_util.rs`
运行同一组生命周期测试；这只隔离测试壳，不修改生产清单。完整项目编译另用
`cargo check --locked --all-targets` 验证，不能把测试壳通过当作全部启动器测试通过。

系统语义参考：[Microsoft Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)。
