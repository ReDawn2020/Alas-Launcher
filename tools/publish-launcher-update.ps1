# 发布一个 ALAS++ 启动器更新：构建 -> 校验 -> 创建 Gitea Release -> 更新清单 -> 验收
#
# 用法（PowerShell 5.1+）：
#   $env:GITEA_TOKEN = '<write:repository token>'
#   .\tools\publish-launcher-update.ps1 -Version '3.1.4-redawn.2' -Notes '本次更新内容'
#
# 只做发布与验收，不改版本号；请先同步 Cargo.toml / tauri.conf.json / CHANGELOG.md。
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$Notes = '启动器更新',
    [string]$Exe = 'target\release\ALASLauncher.exe',
    [string]$Server = 'http://47.100.100.150:3000',
    [string]$Repo = 'ReDawn/alas-launcher',
    [string]$Manifest = 'win-x64.json',
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$token = $env:GITEA_TOKEN
if (-not $token) { throw '缺少环境变量 GITEA_TOKEN（Gitea → 设置 → 应用，勾选 write:repository）' }
if ($Version -notmatch '^\d+\.\d+\.\d+(-[A-Za-z0-9.]+)?$') { throw "版本号格式不正确：$Version" }

function Get-VersionParts([string]$value) {
    $core, $suffix = $value -split '-', 2
    $coreParts = @($core -split '\.' | ForEach-Object { [int]$_ })
    $suffixParts = @()
    if ($suffix) { $suffixParts = @($suffix -split '[\.\-]' | Where-Object { $_ }) }
    [pscustomobject]@{ Core = $coreParts; Suffix = $suffixParts }
}

function Compare-Versions([string]$left, [string]$right) {
    $a = Get-VersionParts $left
    $b = Get-VersionParts $right
    $count = [Math]::Max($a.Core.Count, $b.Core.Count)
    for ($i = 0; $i -lt $count; $i++) {
        $x = if ($i -lt $a.Core.Count) { $a.Core[$i] } else { 0 }
        $y = if ($i -lt $b.Core.Count) { $b.Core[$i] } else { 0 }
        if ($x -ne $y) { return [Math]::Sign($x - $y) }
    }
    if ($a.Suffix.Count -eq 0 -and $b.Suffix.Count -gt 0) { return 1 }
    if ($a.Suffix.Count -gt 0 -and $b.Suffix.Count -eq 0) { return -1 }
    $count = [Math]::Max($a.Suffix.Count, $b.Suffix.Count)
    for ($i = 0; $i -lt $count; $i++) {
        if ($i -ge $a.Suffix.Count) { return -1 }
        if ($i -ge $b.Suffix.Count) { return 1 }
        $x = $a.Suffix[$i]; $y = $b.Suffix[$i]
        $xn = 0; $yn = 0
        $xIsNum = [int]::TryParse($x, [ref]$xn)
        $yIsNum = [int]::TryParse($y, [ref]$yn)
        if ($xIsNum -and $yIsNum -and $xn -ne $yn) { return [Math]::Sign($xn - $yn) }
        if ($xIsNum -and -not $yIsNum) { return -1 }
        if (-not $xIsNum -and $yIsNum) { return 1 }
        $cmp = [string]::CompareOrdinal($x, $y)
        if ($cmp -ne 0) { return [Math]::Sign($cmp) }
    }
    return 0
}

# ---------- 1. 前置检查 ----------
$manifestUrl = "$Server/$Repo/raw/branch/main/$Manifest"
Write-Host "[1/7] 读取当前清单..."
$current = Invoke-RestMethod -Uri $manifestUrl -TimeoutSec 20
if (-not $current.version) { throw '清单格式无效（可能返回了登录页），请确认仓库是 public 且 REQUIRE_SIGNIN_VIEW=false' }
Write-Host "      当前版本：$($current.version)，目标版本：$Version"
if ((Compare-Versions $Version $current.version) -le 0) { throw "目标版本必须大于当前版本（$($current.version)）" }

$cargo = Join-Path $root 'Cargo.toml'
if (Test-Path $cargo) {
    $cargoVersion = [regex]::Match((Get-Content $cargo -Raw), '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
    if ($cargoVersion -ne $Version) { throw "Cargo.toml 版本是 $cargoVersion，和 $Version 不一致；请先同步版本号" }
}
$conf = Join-Path $root 'tauri.conf.json'
if (Test-Path $conf) {
    $confVersion = (Get-Content $conf -Raw | ConvertFrom-Json).version
    if ($confVersion -ne $Version) { throw "tauri.conf.json 版本是 $confVersion，和 $Version 不一致" }
}

# ---------- 2. 构建 ----------
$exePath = if ([IO.Path]::IsPathRooted($Exe)) { $Exe } else { Join-Path $root $Exe }
if (-not $SkipBuild) {
    Write-Host '[2/7] 构建前端与 exe...'
    $env:AZURPILOT_DEFAULT_REPOSITORY = 'http://47.100.100.150:3000/ReDawn/alas.git'
    $env:AZURPILOT_DEFAULT_BRANCH = 'ReDawnUI'
    $env:AZURPILOT_LAUNCHER_UPDATE_URL = $manifestUrl
    Push-Location $root
    try {
        & npm --prefix frontend run build
        if ($LASTEXITCODE -ne 0) { throw '前端构建失败' }
        & cargo build --locked --release --features custom-protocol
        if ($LASTEXITCODE -ne 0) { throw 'cargo 构建失败' }
    } finally { Pop-Location }
} else {
    Write-Host '[2/7] 跳过构建（-SkipBuild）'
}
if (-not (Test-Path $exePath)) { throw "找不到构建产物：$exePath" }

# ---------- 3. 哈希 ----------
Write-Host '[3/7] 计算 SHA-256...'
$hash = (Get-FileHash $exePath -Algorithm SHA256).Hash.ToLower()
$size = (Get-Item $exePath).Length
Write-Host "      sha256=$hash size=$size"

# ---------- 4. 创建 Release ----------
$api = "$Server/api/v1/repos/$Repo"
$auth = @{ Authorization = "token $token" }
Write-Host "[4/7] 创建 Release v$Version..."
$release = Invoke-RestMethod -Method Post -Uri "$api/releases" -Headers ($auth + @{ 'Content-Type' = 'application/json' }) `
    -Body (@{ tag_name = "v$Version"; name = "v$Version"; body = $Notes } | ConvertTo-Json -Compress)
$releaseId = $release.id
Write-Host "      release id=$releaseId"

Write-Host '      上传安装包...'
& curl.exe -sS -f -H "Authorization: token $token" -F "attachment=@$exePath" `
    "$api/releases/$releaseId/assets?name=ALASLauncher.exe" | Out-Null
if ($LASTEXITCODE -ne 0) { throw '上传安装包失败' }

# ---------- 5. 更新清单 ----------
Write-Host '[5/7] 更新清单...'
$contentsUrl = "$api/contents/$Manifest"
$existing = Invoke-RestMethod -Uri $contentsUrl -Headers $auth
$manifestJson = @{
    version = $Version
    url     = "$Server/$Repo/releases/download/v$Version/ALASLauncher.exe"
    sha256  = $hash
    size    = $size
    platform = "win-x64"
    notes   = $Notes
} | ConvertTo-Json -Compress
$body = @{
    content = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($manifestJson))
    sha     = $existing.sha
    message = "发布 Windows 启动器 v$Version"
} | ConvertTo-Json -Compress
Invoke-RestMethod -Method Put -Uri $contentsUrl -Headers $auth -Body $body -ContentType 'application/json' | Out-Null

# ---------- 6. 验收 ----------
Write-Host '[6/7] 匿名验收...'
Start-Sleep -Seconds 1
$remote = Invoke-RestMethod -Uri $manifestUrl -TimeoutSec 20
if ($remote.version -ne $Version) { throw "清单版本未更新：$($remote.version)" }
if ($remote.sha256 -ne $hash) { throw '清单 sha256 与本地不一致' }
$head = Invoke-WebRequest -Uri $remote.url -Method Head -UseBasicParsing -TimeoutSec 60
if ($head.StatusCode -ne 200) { throw "安装包匿名下载失败：HTTP $($head.StatusCode)" }
$remoteSize = [int64]$head.Headers['Content-Length']
if ($remoteSize -ne $size) { throw "安装包大小不一致：远端 $remoteSize / 本地 $size" }

# ---------- 7. 完成 ----------
Write-Host '[7/7] 发布完成'
Write-Host "      版本：$Version"
Write-Host "      清单：$manifestUrl"
Write-Host "      安装包：$($remote.url)"
