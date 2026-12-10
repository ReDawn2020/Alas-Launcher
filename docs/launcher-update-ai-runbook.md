# 启动器更新发布 Runbook（供 AI/自动化直接执行）

本文件是**确定性步骤**：按顺序执行即可发布一个新版启动器。所有命令均为 PowerShell（Windows 5.1+）。
占位符只有一个：`<VERSION>`（如 `3.1.4-redawn.2`）。

## 0. 常量（不要改）

| 名称 | 值 |
|---|---|
| Gitea | `http://47.100.100.150:3000` |
| 更新仓库 | `ReDawn/alas-launcher`（**必须保持 public**） |
| 清单文件 | `win-x64.json`（仓库默认分支 `main`） |
| 清单匿名地址 | `http://47.100.100.150:3000/ReDawn/alas-launcher/raw/branch/main/win-x64.json` |
| Release 下载地址模板 | `http://47.100.100.150:3000/ReDawn/alas-launcher/releases/download/v<VERSION>/ALASLauncher.exe` |
| 启动器源码 | `C:\Users\Administrator\Documents\AzurPilotLauncher` |
| 构建产物 | `target\release\ALASLauncher.exe` |

## 1. 前置检查（AI 必须先做）

```powershell
# 1) 有写权限 token（Gitea → 设置 → 应用，勾选 write:repository）
if (-not $env:GITEA_TOKEN) { throw '缺少 GITEA_TOKEN' }

# 2) 读取当前清单，确认新版本更大
$m = Invoke-RestMethod 'http://47.100.100.150:3000/ReDawn/alas-launcher/raw/branch/main/win-x64.json'
$m.version
```

**判定规则**：

- 清单返回的是 JSON（含 `version/url/sha256`）→ 继续；如果返回 HTML 登录页 → 停止，仓库不是 public 或 Gitea `REQUIRE_SIGNIN_VIEW` 被打开了。
- `<VERSION>` 必须大于当前 `$m.version`（按 semver：先比数字核心，再比 `-redawn.N` 后缀），否则**停止**，不要发布。
- 同一版本号不能重复发布。

## 2. 改版本号（三处，必须一致）

- `Cargo.toml` → `[package]` 下 `version = "<VERSION>"`
- `tauri.conf.json` → `"version": "<VERSION>"`
- `CHANGELOG.md` → 顶部加一条 `<VERSION> - YYYY-MM-DD`

## 3. 构建

```powershell
Set-Location 'C:\Users\Administrator\Documents\AzurPilotLauncher'
$env:AZURPILOT_DEFAULT_REPOSITORY='http://47.100.100.150:3000/ReDawn/alas.git'
$env:AZURPILOT_DEFAULT_BRANCH='ReDawnUI'
$env:AZURPILOT_LAUNCHER_UPDATE_URL='http://47.100.100.150:3000/ReDawn/alas-launcher/raw/branch/main/win-x64.json'

npm --prefix frontend run build
cargo build --locked --release --features custom-protocol
```

产物：`target\release\ALASLauncher.exe`。

## 4. 计算 SHA-256（必须小写 64 位十六进制）

```powershell
$exe  = 'C:\Users\Administrator\Documents\AzurPilotLauncher\target\release\ALASLauncher.exe'
$hash = (Get-FileHash $exe -Algorithm SHA256).Hash.ToLower()
$hash
```

## 5. 创建 Gitea Release 并上传 exe

```powershell
$server = 'http://47.100.100.150:3000'
$repo   = 'ReDawn/alas-launcher'
$api    = "$server/api/v1/repos/$repo"
$headers = @{ Authorization = "token $env:GITEA_TOKEN"; 'Content-Type' = 'application/json' }

$release = Invoke-RestMethod -Method Post -Uri "$api/releases" -Headers $headers -Body (@{
  tag_name = "v<VERSION>"
  name     = "v<VERSION>"
  body     = '启动器更新'
} | ConvertTo-Json)

# 上传附件（curl.exe 随 Windows 自带；PowerShell 5.1 没有 -Form）
curl.exe -sS -H "Authorization: token $env:GITEA_TOKEN" `
  -F "attachment=@$exe" "$api/releases/$($release.id)/assets?name=ALASLauncher.exe"
```

## 6. 更新清单（Gitea Contents API）

```powershell
$contentsUrl = "$api/contents/win-x64.json"
$current = Invoke-RestMethod -Uri $contentsUrl -Headers @{ Authorization = "token $env:GITEA_TOKEN" }

$manifest = @{
  version = '<VERSION>'
  url     = "http://47.100.100.150:3000/ReDawn/alas-launcher/releases/download/v<VERSION>/ALASLauncher.exe"
  sha256  = $hash
  notes   = '本次更新内容'
} | ConvertTo-Json -Compress

$body = @{
  content = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($manifest))
  sha     = $current.sha
  message = "release v<VERSION>"
} | ConvertTo-Json

Invoke-RestMethod -Method Put -Uri $contentsUrl -Headers @{ Authorization = "token $env:GITEA_TOKEN" } `
  -Body $body -ContentType 'application/json'
```

## 7. 验收（AI 必须逐条检查，全部通过才算完成）

```powershell
# 7.1 清单匿名可读且版本正确（不能是登录页）
$m = Invoke-RestMethod 'http://47.100.100.150:3000/ReDawn/alas-launcher/raw/branch/main/win-x64.json'
$m.version -eq '<VERSION>'

# 7.2 安装包匿名可下载，大小与本地一致
$head = Invoke-WebRequest $m.url -Method Head -UseBasicParsing
$head.StatusCode -eq 200
[int]$head.Headers['Content-Length'] -eq (Get-Item $exe).Length

# 7.3 清单里的 sha256 与本地 exe 一致
$m.sha256 -eq $hash
```

**失败处理**：

- 7.1 返回 HTML → 仓库不是 public / `REQUIRE_SIGNIN_VIEW=true`；
- 7.2 404 → Release 附件名不是 `ALASLauncher.exe` 或 tag 与 URL 不一致；
- 7.3 不一致 → 重新算哈希、重传附件后再改清单。

## 8. 回滚

- 清单回滚：把 `win-x64.json` 的 `version/url/sha256/notes` 改回上一个版本（Contents API 同上，用当前 sha）。
- 删除错误 Release：`DELETE $api/releases/<id>`。
- 不要删除已发布且仍有用户使用的 Release。

## 9. 禁止事项（AI 必须遵守）

- 不得把 token、密码、私钥写入仓库、清单、exe 或日志。
- 不得把 exe 提交进 git（只放 Release）。
- 不得把仓库改成 private；`DEFAULT_PRIVATE = private` 不能当作本仓库的兜底。
- 不得跳过第 7 步验收。
- 不得在版本号未递增时发布。
- 现在托管是 **HTTP**：SHA-256 能防损坏，但不防中间人同时篡改清单；不要向用户宣称这是“安全签名更新”。

## 10. 一键脚本（可选）

仓库里的 `tools/publish-launcher-update.ps1` 把第 3–7 步串起来了：

```powershell
$env:GITEA_TOKEN = '<你的 token>'
.\tools\publish-launcher-update.ps1 -Version '3.1.4-redawn.2' -Notes '本次更新内容'
```

脚本只做发布与验收，**不改版本号**；版本号仍需按第 2 步手动同步三处。
