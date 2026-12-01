#!/usr/bin/env pwsh
# start.ps1 —— 本目录 = 自包含部署单元（模式 C，services-only）
# ─────────────────────────────────────────────────────────────────────────────
# 用法：
#   ./start.ps1             # 默认 prod 片；自动检测：仓内 → --build，远程 → --no-build
#   ./start.ps1 -Remote     # 跨主机片 + 自动 --no-build
#   ./start.ps1 -Build      # 强制 build（覆盖自动检测）
#   ./start.ps1 -NoBuild    # 强制跳过 build（覆盖自动检测）
#   ./start.ps1 -ForceRecreate  # 透传其余 docker compose up 参数
#
# env 加载（后者覆盖前者，仅同目录）：
#   1. .env      —— 环境配置（IP / 口令 / 拓扑）
#   2. .env.prod —— 运维覆盖层（可选：服务器真实口令；缺失不阻塞）
#   3. .image.env —— **镜像钉版**（发布即固化，机器生成），最后加载 → 权威
# compose 的 image: 只引用 ${IMAGE_*}，值来自 .image.env；
# 缺变量时 compose 直接报错，本脚本也会在启动前拦下。
# ─────────────────────────────────────────────────────────────────────────────
[CmdletBinding()]
param(
    [switch]$Remote,
    [switch]$Prod,
    [switch]$Build,
    [switch]$NoBuild,
    [switch]$ForceRecreate,
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$ExtraArgs
)

$ErrorActionPreference = "Stop"

$Dir     = $PSScriptRoot
$Project = "superpowers-svc"
$Base    = "docker-compose-services"
$Overlay = if ($Remote) { "remote" } else { "prod" }

# ── log / die ────────────────────────────────────────────────────────────────
function Write-Log {
    param([string]$Msg)
    Write-Host "[start:$Project] $Msg"
}

function Write-Fatal {
    param([string]$Msg)
    Write-Host "[start:$Project] FATAL: $Msg" -ForegroundColor Red
    exit 10
}

# ── env 配置判定（WP-LMMS-CONSUMER-BOOTSTRAP-FIX2 P2-02，与 start.sh 一致）──
# 统一语义：未设置 / 已设置但空串 → 未配置（$false）；非空 → 已配置（$true）。
# （旧实现 Test-Path "env:$v" 对"存在但为空"返回 True，与 Bash 的空判不一致。）
function Test-EnvConfigured {
    param([string]$Name)
    $val = [Environment]::GetEnvironmentVariable($Name)
    return ($null -ne $val -and $val.Length -gt 0)
}

# ── 基础文件校验 ─────────────────────────────────────────────────────────────
if (-not (Test-Path "$Dir/$Base.yml")) {
    Write-Fatal "$Base.yml not found next to start.ps1"
}
if (-not (Test-Path "$Dir/$Base.$Overlay.yml")) {
    Write-Fatal "overlay $Base.$Overlay.yml not found"
}

# ── 镜像钉版文件（.image.env）必须在 ─────────────────────────────────────────
$ImageEnv = "$Dir/.image.env"
if (-not (Test-Path $ImageEnv)) {
    Write-Fatal ".image.env not found in $Dir (generate: node scripts/update-image-env.js -v <ver>)"
}

# ── 自动 build / image 模式检测 ──────────────────────────────────────────────
# 判断依据：build.context 指向的服务 Dockerfile 是否存在。
# 仓内开发：$Dir/../../services/file-service/Dockerfile 存在 → --build
# 远程部署：该路径不存在（目录被拷贝出仓） → --no-build（用 registry 镜像）
if ($Build -and $NoBuild) {
    Write-Fatal "-Build and -NoBuild are mutually exclusive"
}
if (-not $Build -and -not $NoBuild) {
    $repoDockerfile = Join-Path $Dir "../../services/file-service/Dockerfile"
    if (Test-Path $repoDockerfile) { $Build = $true } else { $NoBuild = $true }
}
$BuildArg = if ($Build) { "--build" } elseif ($NoBuild) { "--no-build" } else { "" }
Write-Log "mode: $BuildArg (overlay: $Overlay)"

# ── env 分层加载 ─────────────────────────────────────────────────────────────
function Load-EnvFile {
    param([string]$File)
    if (-not (Test-Path $File)) { return }
    foreach ($line in (Get-Content $File)) {
        $trimmed = $line.Trim()
        if (-not $trimmed -or $trimmed.StartsWith("#")) { continue }
        $eq = $trimmed.IndexOf("=")
        if ($eq -lt 1) { continue }
        $key   = $trimmed.Substring(0, $eq).Trim()
        $value = $trimmed.Substring($eq + 1).Trim()
        if (($value.StartsWith('"') -and $value.EndsWith('"')) -or
            ($value.StartsWith("'") -and $value.EndsWith("'"))) {
            $value = $value.Substring(1, $value.Length - 2)
        }
        Set-Item -Path "env:$key" -Value $value
    }
    Write-Log "env: $File"
}

# 1) 环境配置
Load-EnvFile "$Dir/.env"
# 2) 运维覆盖层（可选）
Load-EnvFile "$Dir/.env.prod"
# 3) 镜像钉版（最后加载 → 权威，.env 不能改掉已发布版本）
Load-EnvFile $ImageEnv

# ── REQUIRED 环境变量校验 ────────────────────────────────────────────────────
$requiredEnv = @(
    "DATABASE_URL", "RABBITMQ_DEFAULT_PASS",
    "IAM_DEV_BT", "TOKEN_DEV_BT", "NOTIFICATION_DEV_BT", "AUDIT_DEV_BT",
    "PRUE_DEV_BT", "GATEWAY_DEV_BT", "FILE_DEV_BT"
)
foreach ($v in $requiredEnv) {
    if (-not (Test-EnvConfigured $v)) { Write-Fatal "env var $v empty (set in .env)" }
    if (([Environment]::GetEnvironmentVariable($v)) -eq "__SET_BY_OPS__") {
        Write-Fatal "env var $v still __SET_BY_OPS__ placeholder"
    }
}

$requiredImage = @(
    "IMAGE_API_GATEWAY", "IMAGE_TOKEN_SERVICE", "IMAGE_IAM_SERVICE",
    "IMAGE_NOTIFICATION_SERVICE", "IMAGE_FILE_SERVICE", "IMAGE_AUDIT_SERVICE",
    "IMAGE_PRUE_BACKEND"
)
foreach ($v in $requiredImage) {
    if (-not (Test-EnvConfigured $v)) { Write-Fatal "env var $v empty (set in .image.env)" }
}

# ── 服务身份 seed 预检（WP-LMMS-CONSUMER-BOOTSTRAP-FIX1，fail-closed）────────
$seedFile = Join-Path $Dir "config/token-service/service-bootstrap.json"
if (-not (Test-Path $seedFile)) {
    Write-Fatal ("service bootstrap seed file missing: $seedFile`n" +
        "  -> copy config/token-service/service-bootstrap.json.example and fill strong random tokens`n" +
        "     (iam/notification values must equal IAM_DEV_BT / NOTIFICATION_DEV_BT in .env)`n" +
        "     rules: see config/token-service/README.md")
}

# ── seed 内容预检（FIX2，fail-fast 早失败）───────────────────────────────────
# 权威校验在 token-service 启动时（is_placeholder_token / parse_seed_file）；
# 这里用同一清单做部署前置拦截。消息绝不回显 token 值。
$seedJson = Get-Content $seedFile -Raw
$tokenValues = @([regex]::Matches($seedJson, '"token"\s*:\s*"([^"]*)"') |
    ForEach-Object { $_.Groups[1].Value })
$placeholderFound = $tokenValues | Where-Object {
    $_ -match '(?i)^change_me' -or $_ -ieq '__SET_BY_OPS__'
}
if ($placeholderFound) {
    Write-Fatal ("service bootstrap seed file still contains a placeholder token`n" +
        "  -> replace every token with an independently generated strong random value`n" +
        "     (see config/token-service/README.md)")
}
$sharedToken = $tokenValues | Group-Object | Where-Object { $_.Count -gt 1 }
if ($sharedToken) {
    Write-Fatal ("service bootstrap seed file has multiple owners sharing one token`n" +
        "  -> every owner must use its own independently generated secret`n" +
        "     (see config/token-service/README.md)")
}

foreach ($v in @("SERVICE_BOOTSTRAP_TOKENS", "SERVICE_BOOTSTRAP_OWNERS")) {
    # 语义（与 start.sh / token-service SeedConfig 一致）：
    # 未设置、已设置但空串 → 未配置（放行）；非空 → 已配置（拒绝）。
    if (Test-EnvConfigured $v) {
        Write-Fatal ("legacy env $v is set but no longer read (superseded by SERVICE_BOOTSTRAP_FILE since PR #30)`n" +
            "  -> migrate the CSV pairs 1:1 into $seedFile and remove both CSV envs from .env")
    }
}

# ── 组装 docker compose 参数 ────────────────────────────────────────────────
# 进程环境已由上面的 Load-EnvFile 注入（优先级高于 --env-file），这里只是兜底：
# 让直接跑 `docker compose ... config` 时也能拿到同样的变量。
$dockerArgs = @("-p", $Project)

foreach ($f in @("$Dir/.env", "$Dir/.env.prod", $ImageEnv)) {
    if (Test-Path $f) { $dockerArgs += "--env-file"; $dockerArgs += $f }
}

# services-only 单元：直接用 $Base.yml + overlay
$dockerArgs += "-f"; $dockerArgs += "$Base.yml"
$dockerArgs += "-f"; $dockerArgs += "$Base.$Overlay.yml"

# ── 启动 ─────────────────────────────────────────────────────────────────────
docker network create superpowers 2>$null | Out-Null

Set-Location $Dir

Write-Log "up (overlay: $Overlay, $BuildArg)..."

$upArgs = @("up", "-d")
if ($BuildArg) { $upArgs += $BuildArg }
if ($ForceRecreate) { $upArgs += "--force-recreate" }
if ($ExtraArgs) { $upArgs += $ExtraArgs }

& docker @dockerArgs @upArgs
if ($LASTEXITCODE -ne 0) { Write-Fatal "up failed (exit $LASTEXITCODE)" }

$n = (& docker @dockerArgs ps --services 2>$null | Measure-Object -Line).Lines
Write-Log "running: $n services — api-gateway :3000 (health: curl http://<host>:3000/health)"
