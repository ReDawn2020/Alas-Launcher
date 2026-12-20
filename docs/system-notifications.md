# 系统通知总开关

设置页中的「系统通知」控制启动器显示的全部原生 Toast，默认开启以兼容已有安装。
关闭后，库任务通知、后端异常退出通知和托盘调度操作失败通知均不会显示；不影响库内通知逻辑，也不会清除通知中心中已有记录。

设置值保存在启动器 `settings` 数据库的 `systemNotifications` 键中。旧数据库缺少该键时按开启处理。
`src/notify.rs` 是主要通知入口，`src/tray_menu.rs` 的调度失败反馈单独检查同一设置。

前端设置契约位于 `frontend/src/types.ts` 和 `frontend/src/settings.ts`，文案需同步维护 `locales/` 下五种语言。
