# 启动器自更新：发布与维护说明

本文说明 ALAS++ 启动器自更新的**托管位置**、**每次发版怎么做**、以及客户端自更新目前的接线状态。

## 一、托管位置

全部在 `47.100.100.150` 的 Gitea 上，**公开仓库**，匿名可访问：

| 用途 | 地址 |
|---|---|
| 更新仓库（公开） | <http://47.100.100.150:3000/ReDawn/alas-launcher> |
| Windows x64 清单 | <http://47.100.100.150:3000/ReDawn/alas-launcher/raw/branch/main/win-x64.json> |
| 当前安装包（示例） | <http://47.100.100.150:3000/ReDawn/alas-launcher/releases/download/v3.1.4-redawn.2/ALASLauncher.exe> |

- 仓库里只放 `README.md` 和清单 `win-x64.json`；
- 安装包（exe）放 **Releases**，tag 用 `v<版本号>`，**不要提交进 git**，避免仓库体积膨胀；
- 仓库必须保持 **public**；私有仓库匿名会 401。

服务器侧做过一次配置调整（2026-12-11）：

- Gitea 原来 `REQUIRE_SIGNIN_VIEW = true`（匿名看什么都跳登录），已改为 `false`，否则公开仓库的 raw/Release 也无法匿名下载；
- 原配置备份：`/etc/gitea/app.ini.bak-20261211003308`（需要回滚时复制回去并 `systemctl restart gitea`）；
- 影响范围：**只影响 public 仓库的匿名可见性**，私有仓库仍然需要登录；`DEFAULT_PRIVATE = private` 未变，新建仓库默认仍是私有。

## 二、每次发版流程

### 1. 改版本号（三处必须一致）

- 启动器仓库 `Cargo.toml` 的 `[package] version`
- `tauri.conf.json` 的 `version`
- `CHANGELOG.md` 顶部

版本号必须比用户当前版本大，支持 `3.1.4-redawn.2` 这种后缀（客户端按 semver 规则比较）。

### 2. 构建 Windows x64 exe

在启动器仓库根目录（PowerShell）：

```powershell
$env:AZURPILOT_DEFAULT_REPOSITORY='http://47.100.100.150:3000/ReDawn/alas.git'
$env:AZURPILOT_DEFAULT_BRANCH='ReDawnUI'
$env:AZURPILOT_LAUNCHER_UPDATE_URL='http://47.100.100.150:3000/ReDawn/alas-launcher/raw/branch/main/win-x64.json'

npm --prefix frontend run build
cargo build --locked --release --features custom-protocol
```

产物：`target\release\ALASLauncher.exe`。

### 3. 算 SHA-256

```powershell
(Get-FileHash 'target\release\ALASLauncher.exe' -Algorithm SHA256).Hash.ToLower()
```

### 4. 在 Gitea 建 Release

仓库页 → **Releases** → **New Release**：

- Tag：`v<版本号>`，例如 `v3.1.4-redawn.2`
- 标题随意
- 附件上传 exe，**文件名保持 `ALASLauncher.exe`**

### 5. 更新清单 `win-x64.json`

把版本、下载地址、哈希、说明填进去，例如：

```json
{
  "version": "3.1.4-redawn.2",
  "url": "http://47.100.100.150:3000/ReDawn/alas-launcher/releases/download/v3.1.4-redawn.2/ALASLauncher.exe",
  "sha256": "第 3 步得到的哈希",
  "notes": "本次更新内容"
}
```

字段说明：

| 字段 | 说明 |
|---|---|
| `version` | 新版本号，必须大于用户当前版本 |
| `url` | exe 的匿名下载地址（Release 附件地址） |
| `sha256` | exe 的 SHA-256（64 位小写十六进制），不匹配客户端拒绝更新 |
| `notes` | 更新说明，可空 |

### 6. 提交清单

在仓库里编辑 `win-x64.json` 并提交（网页编辑或 clone 后 push 均可）。

> 用命令行推送需要一个**有写权限的 token**：Gitea → 右上角头像 → 设置 → 应用 → 生成令牌（勾选 `write:repository`）。不要把这个 token 写进仓库、exe 或聊天记录。
> 本次初始化用的临时 token 已经删除，不会被复用。

### 7. 完成后

用户下次启动启动器（或在设置页点「检查启动器更新」）就会看到新版本；确认后客户端会：

1. 下载 exe 到 `<数据目录>\updates\`；
2. 校验 SHA-256；
3. 把当前 exe 改名 `.old`、新 exe 放回原路径；
4. 启动新 exe 并退出当前进程（下次启动清理 `.old`）。

## 三、其它平台

现在是 Windows x64 一份清单。以后要支持 macOS / Linux / ARM64：

- 各建一份清单，例如 `mac-arm64.json`、`linux-x64.json`；
- 对应平台的构建把 `AZURPILOT_LAUNCHER_UPDATE_URL` 指向自己的清单；
- 清单格式相同，`url` 指向对应平台的安装包。

## 四、客户端自更新状态

- 自更新已接线（`3.1.4-redawn.2` 起）：
  1. 启动后后台检查清单，有新版本弹原生对话框确认；
  2. 设置页新增「启动器更新」：当前版本、最新版本、检查更新、立即更新；
  3. 构建时把 `AZURPILOT_LAUNCHER_UPDATE_URL` 指到上面的清单地址（当前构建已内置）。
- 更新流程：下载到 `<数据目录>\updates\` → 校验 SHA-256 → 当前 exe 改名 `.old` → 新 exe 放回原路径 → 启动新 exe 并退出当前进程；下次启动清理 `.old`。失败自动回滚。
- 只允许启动器空闲（没有运行中的后端/任务）时手动更新；启动自动检查可在运行中提示，确认后同样会重启启动器。
- 未配置该环境变量时，自更新完全关闭，保持原行为。
- 当前线上版本：`3.1.4-redawn.2`（清单 `win-x64.json` 指向它）；想验证升级链路，需要再发一个版本号更大的 Release（例如 `3.1.4-redawn.3`），旧版启动器才会弹更新。

## 五、安全与注意事项

- 清单和安装包目前走 **HTTP**（Gitea 未上 TLS）：`sha256` 能防文件损坏，但无法防中间人同时篡改清单。若要更安全，建议给 Gitea 配域名 + HTTPS（或前面加 Cloudflare）。
- `sha256` 必须和 exe 完全一致，否则客户端拒绝更新、保留旧版本。
- 版本号务必递增，否则客户端不会提示。
- 不要把 token、密码、私钥写进公开仓库或 exe。
- 安装包只放 Releases；仓库 git 历史里不要提交 exe。
- 回滚：把 `/etc/gitea/app.ini.bak-20261211003308` 覆盖回 `/etc/gitea/app.ini`，`systemctl restart gitea`。
