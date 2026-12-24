# ALAS++ 启动器语言联动与恢复

基线：`Alas-Launcher` 的 `51c238183`。配套网页见主仓库 `ReDawnUI` 的 `docs/redawnui-language-titlebar-2026-12-24.md`。

## 同步规则

- 启动、打开设置或窗口重新获得焦点时，`src/settings.rs` 通过已有部署配置读取函数获取 `Deploy.Webui.Language`（兼容根级 `Language`）。已部署的有效网页语言优先于旧启动器偏好。启动器和网页切回各自窗口时刷新，不持续轮询。
- 启动器选择后自动保存。运行中由 `src/control_api.rs` 复用本机控制连接发送 `settings.patch`，只传 `values.Language`。请求失败时本地保存事务回滚，设置弹窗显示错误。启动器不自行改写 YAML。
- SQLite 沿用现有 `settings` 表。`language` 缺省表示跟随系统；新增键 `languageSync` 记录上次同步的网页语言，`pending` 表示未送达。离线选择或初次无语言配置时，`src/launcher.rs` 在后端端口就绪后、打开网页前发送一次。启动阶段发送失败会记日志并保留待同步状态，下次启动后端重试。
- 跟随系统时向网页传实际语言；网页仍为上次同步值时保留自动模式，系统语言变化在下次启动时同步。网页选了不同语言则改为显式选择。`launcher_context` 提供系统语言而非上次覆盖值，避免切回自动模式仍显示旧语言。`frontend/src/App.tsx` 和 `SettingsDialog.tsx` 同步首页与已打开的设置弹窗。
- 启动器 → 网页：`zh-CN` → `zh-CN`，`zh-TW` → `zh-TW`，`en` → `en-US`，`ja` → `ja-JP`，`zh-neko` → `zh-CN-neko`。

## 验证与恢复

在仓库根目录执行 `cargo test --locked --bin ALASLauncher language_sync`，使用内存数据库和临时本机 WebSocket；在 `frontend` 执行 `npm run build`、`npm test -- src/launcher.test.tsx -t language`。不连接实际客户端。正式分发需按原打包流程重建并替换启动器，仅更新网页不能更新内嵌界面或 Rust 逻辑。

恢复前保存未提交改动并记录当前语言。在本分支 `git revert <本次启动器提交>` 后重新打包，或换回旧启动器；无需删除设置库或部署配置。旧版忽略 `languageSync`，已保存的语言不会自动回退。如需恢复原偏好，在相应界面重新选择即可。
