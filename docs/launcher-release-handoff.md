# ALAS++ 启动器：后续构建 / 发布 / 命名 / 自更新说明（2026-12-17 交接）

> 旧文档 `docs/launcher-update-ai-runbook.md` 里的 `C:\Users\Administrator\Documents\AzurPilotLauncher`
> 路径和 `3.1.4-redawn.N` 命名已经过时；以本文件为准。旧的 `3.1.4-redawn.*` 发布已全部清空。

## 1. 在哪

| 用途 | 路径 |
|---|---|
| 启动器源码（分支必须 `Alas-Launcher`） | `C:\Users\Administrator\Documents\Alas-Launcher` |
| 本机安装的启动器 | `C:\ALAS++\ALASLauncher.exe` |
| 构建产物 | `C:\Users\Administrator\Documents\Alas-Launcher\target\release\ALASLauncher.exe` |
| Gitea 更新仓库（public） | `http://47.100.100.150:3000/ReDawn/alas-launcher` |
| 更新清单（main 分支） | `http://47.100.100.150:3000/ReDawn/alas-launcher/raw/branch/main/win-x64.json` |
| Release 下载地址模板 | `http://47.100.100.150:3000/ReDawn/alas-launcher/releases/download/v<版本>/ALASLauncher.exe` |

本机旧 exe 备份：`C:\ALAS++\ALASLauncher.exe.bak-0.1.0-RedawnUI`（可回退到 `0.1.0-RedawnUI`）。

## 2. 构建前置（都在本机）

- **Node 24**（系统 Node 是 16，不能用）：`D:\DSH_Build\alas-launcher\tools\node24\node.exe`（v24.23.0），
  构建前把它加到 PATH 最前。
- **Rust**：`%USERPROFILE%\.cargo\bin\cargo.exe` / `rustc.exe`（rustup，stable 1.100.1）。
  crates 走中科大镜像：`%USERPROFILE%\.cargo\config.toml` 已有
  `[source.crates-io] replace-with="ustc"` / `[source.ustc] registry="sparse+https://mirrors.ustc.edu.cn/crates.io-index/"`
  和 `[http] proxy=""`。不要删这个文件；直连 crates.io / static.rust-lang.org 在这台机器上不稳（IPv6 失败，`curl -4` 才通）。
- **MSVC Build Tools 2019 + Windows SDK 10.0.19041.0** 已装（在 `C:\Program Files (x86)\Microsoft Visual Studio\2019\BuildTools`）。
- 全局 git config 里有失效的 `http.proxy=127.0.0.1:10809`，不要用它。
- 装 Rust 的方法（已做过）：rustup-init 用 `-y --default-toolchain stable --profile minimal --no-modify-path`，
  加 `RUSTUP_DIST_SERVER=https://mirrors.ustc.edu.cn/rust-static`、`RUSTUP_UPDATE_ROOT=https://mirrors.ustc.edu.cn/rust-static/rustup`。

## 3. 怎么构建

```powershell
$env:Path = "$env:USERPROFILE\.cargo\bin;D:\DSH_Build\alas-launcher\tools\node24;" + $env:Path
$env:AZURPILOT_DEFAULT_REPOSITORY = 'http://47.100.100.150:3000/ReDawn/alas.git'
$env:AZURPILOT_DEFAULT_BRANCH = 'ReDawnUI'
$env:AZURPILOT_LAUNCHER_UPDATE_URL = 'http://47.100.100.150:3000/ReDawn/alas-launcher/raw/branch/main/win-x64.json'
Set-Location 'C:\Users\Administrator\Documents\Alas-Launcher'

npm --prefix frontend ci --include=dev --include=optional --no-audit --no-fund
npm --prefix frontend run build
cargo build --locked --release --features custom-protocol
```

- **这三个 `AZURPILOT_*` 环境变量必须在 `cargo build` 的同一个进程里设置**：它们被编进 exe（默认仓库、分支、自更新清单地址）。
  少了 `AZURPILOT_LAUNCHER_UPDATE_URL` 时，设置页会显示「未配置更新源」，启动也不会检查更新
  （3.1.4-redawn.16 就是这么发的，已作废）。
- 改版本号后 `--locked` 会报 “cannot update the lock file”，因为 `Cargo.lock` 里 `azurpilot` 的 version 也要改；
  把 `Cargo.lock` 里的 `name = "azurpilot"` 那段 version 同步即可（或先 `cargo metadata --format-version 1` 一次）。
- 已修过的坑：`src/process_conflict.rs` 的 `read_process_identity()` 里 `windows_process_created(pid)?` 会在
  Windows 报 E0308（`created` 字段是 `Option<u64>`）；已改回 `let created = windows_process_created(pid);`，不要再加回 `?`。
- 验证（2026-12-21 发布 `0.1.0-RedawnUI.1`）：`npm --prefix frontend test`（60/60）、Rust 设置测试（10/10）、自更新版本比较测试（1/1）；历史上 2026-12-17 已通过 `cargo test --locked --all-targets --features custom-protocol`。
  本机 Python 3.9 跑 `tests/python` 会因缺 `tomllib` 等报失败，是环境问题，与改动无关。
- 产物：`target\release\ALASLauncher.exe`。

## 4. 后续怎么命名（2026-12-17 起的新编号）

- 旧编号 `3.1.4-redawn.*` **全部清空、不再使用**。第一个新发布号：**`0.1.0-RedawnUI`**。
- 下一版依次为：`0.1.0-RedawnUI.1`、`0.1.0-RedawnUI.2`、`0.1.0-RedawnUI.3` …（只递增最后一段数字）。
- 规则：
  - 必须是合法 semver。**不要写 `0.1.0-RedawnUI.000`**（前导零会被 Cargo 拒绝：
    `invalid leading zero in pre-release identifier`）。首版就是不带后缀的 `0.1.0-RedawnUI`。
  - 前缀大小写要固定为 `RedawnUI`（`compare_versions` 是 ASCII 大小写敏感比较，拼法变了会判成更小）。
  - 想开新大版本：`0.2.0-RedawnUI` → `0.2.0-RedawnUI.1` …。
  - 每版必改四处（保持一致）：`Cargo.toml` `[package] version`、`tauri.conf.json` `"version"`、
    `Cargo.lock` 的 `azurpilot` 条目、`CHANGELOG.md` 顶部标题 `## <版本> - YYYY-MM-DD`。
- 注意 `compare_versions` 先比数字核心：`0.1.0` < 旧 `3.1.4`，所以旧 `3.1.4-redawn.*` 不会自动提示升到新号，
  首版要**手动换一次 exe**；从 `0.1.0-RedawnUI` 升 `0.1.0-RedawnUI.1` 的自动更新比较已经验证可行。
- Release tag 用 `v` + 版本，例如 `v0.1.0-RedawnUI`；附件名保持 `ALASLauncher.exe`。
- `win-x64.json` 的 `version` 必须和版本字符串完全一致。

## 5. 怎么发布（自更新）

清单格式（`win-x64.json`，main 分支，必须匿名可读）：

```json
{"version":"0.1.0-RedawnUI","url":"http://47.100.100.150:3000/ReDawn/alas-launcher/releases/download/v0.1.0-RedawnUI/ALASLauncher.exe","sha256":"<64位小写sha256>","notes":"更新说明"}
```

发布步骤（PowerShell）：

1. 改好版本号、构建出 exe，算 `(Get-FileHash target\release\ALASLauncher.exe -Algorithm SHA256).Hash.ToLower()`。
2. 取得写权限 token（不要写进仓库/清单/exe/日志）：
   SSH 到 47.100.100.150（root 凭据向用户要，本机 `C:\tools\sshx.py` 可复用），以 git 用户执行
   `su git -c "gitea admin user generate-access-token --config /etc/gitea/app.ini -u ReDawn -t <临时名> --scopes write:repository --raw"`；
   用完在 `/var/lib/gitea/data/gitea.db` 的 `access_token` 表按 name 删除该行（临时 token 不保留）。
3. 建 Release：`POST http://47.100.100.150:3000/api/v1/repos/ReDawn/alas-launcher/releases`
   `{"tag_name":"v<版本>","name":"v<版本>","body":"<说明>"}` → 拿 `id`；
   上传附件：`curl.exe -sS -f -H "Authorization: token $token" -F "attachment=@$exe" "<api>/releases/<id>/assets?name=ALASLauncher.exe"`。
4. 更新清单：`GET <api>/contents/win-x64.json` 取 `sha` → `PUT` 同一地址，body
   `{content: Base64(UTF8(新 JSON)), sha: 旧 sha, message: "release v<版本>"}`。
5. 匿名验收三条（缺一不可）：raw 清单是 JSON 且 version 正确（不是登录页）；`HEAD $m.url` 200 且
   `Content-Length` 等于本地 exe 大小；`$m.sha256` 等于本地 exe 的 SHA-256。
6. 需要时把本机 `C:\ALAS++\ALASLauncher.exe` 换成新 exe（先备份成 `.bak-<旧版本>`）。
7. 可参考 `tools/publish-launcher-update.ps1`（它只做发布+验收，不改版本号；受旧路径/旧编号影响的地方以本文件为准）。

## 6. 当前线上状态（2026-12-21 更新）

- Gitea `ReDawn/alas-launcher` 的旧 Release/tag（v3.1.4-redawn.1 ~ .17，共 16 个）**已全部删除**。
- 当前 Release/tag：`v0.1.0-RedawnUI`（id 79）和 `v0.1.0-RedawnUI.1`（id 80）；最新附件 `ALASLauncher.exe` 24,431,616 字节。
- `win-x64.json`：`version = 0.1.0-RedawnUI.1`，`sha256 = cc8677c775b4ebb246b8b72857e8d08607ced6755b09144915213c23018ed588`。
- 本机 `C:\ALAS++\ALASLauncher.exe` 已换成 `0.1.0-RedawnUI.1`（内嵌更新源）；旧版备份在 `C:\ALAS++\ALASLauncher.exe.bak-0.1.0-RedawnUI`。
