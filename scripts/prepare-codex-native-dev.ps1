# 专用 Codex Native Dev 环境准备（只创建隔离目录，绝不触碰日用实例）
#
# 用法：
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\prepare-codex-native-dev.ps1 -ThreadId <UUID> -DeviceId <32位hex> [-ListenIp 127.0.0.1] [-DryRun]

param(
    [Parameter(Mandatory = $true)][string] $ThreadId,
    [Parameter(Mandatory = $true)][string] $DeviceId,
    [string] $ListenIp = '127.0.0.1',
    [switch] $DryRun
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$DevIdentifier = 'com.jarvis.tuvis.windows-codex-native-dev'
$Base      = Join-Path $env:LOCALAPPDATA 'Tuvis\CodexNativeDev'
$Runtime   = Join-Path $Base 'runtime'
$StateDir  = Join-Path $Runtime '.tuvis'
$DbPath    = Join-Path $StateDir 'tuvis.db'
$Approved  = Join-Path $StateDir 'codex-native-dev-approved-device'
$Owner     = Join-Path $Runtime '.tuvis-windows-codex-native-dev-owner'
$Profile   = Join-Path $Base 'profile.json'

function Stop-With([string] $failCode, [string] $detail) {
    Write-Output ("PREPARE_FAILED code={0} detail={1}" -f $failCode, $detail)
    exit 1
}

if ($ThreadId -cnotmatch '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$') {
    Stop-With 'thread_id_invalid' '必须是 36 位小写 UUID（不 trim、不折大小写）'
}
if ($DeviceId -cnotmatch '^[0-9a-f]{32}$') {
    Stop-With 'device_id_invalid' '必须是 32 位小写十六进制'
}

$parts = $ListenIp.Split('.')
if ($parts.Length -ne 4) { Stop-With 'listen_ip_invalid' '必须是 IPv4 点分四段' }
$vals = @()
foreach ($p in $parts) {
    if ($p -notmatch '^\d{1,3}$') { Stop-With 'listen_ip_invalid' '每段必须是十进制数字' }
    $v = [int] $p
    if ($v -lt 0 -or $v -gt 255) { Stop-With 'listen_ip_invalid' '每段必须在 0..255' }
    $vals += $v
}
$a = $vals[0]; $b = $vals[1]
$isLoopback = ($a -eq 127)
$isPrivate  = ($a -eq 10) -or ($a -eq 192 -and $b -eq 168) -or ($a -eq 172 -and $b -ge 16 -and $b -le 31)
if (-not ($isLoopback -or $isPrivate)) {
    Stop-With 'listen_ip_not_allowed' '只允许回环或 RFC1918（0.0.0.0 / 公网一律拒绝）'
}

Write-Output ("PREPARE_TARGET base={0}" -f $Base)
Write-Output ("PREPARE_PROFILE thread={0} listen_ip={1}" -f $ThreadId, $ListenIp)

if ($DryRun) {
    Write-Output 'PREPARE_DRYRUN=YES'
    Write-Output ("WOULD_WRITE {0}" -f $Profile)
    Write-Output ("WOULD_WRITE {0}" -f $Owner)
    Write-Output ("WOULD_WRITE {0}" -f $Approved)
    Write-Output ("WOULD_TOUCH {0}" -f $DbPath)
    exit 0
}

New-Item -ItemType Directory -Force -Path $Base, $Runtime, $StateDir | Out-Null

$utf8 = New-Object System.Text.UTF8Encoding($false)

# profile.json：严格四字段，version 逐字整数 1。
$json = '{"version":1,"enabled":true,"listenIp":"' + $ListenIp + '","threadId":"' + $ThreadId + '"}'
[System.IO.File]::WriteAllText($Profile, $json, $utf8)
Write-Output ("PREPARE_PROFILE=OK path={0}" -f $Profile)

# 归属标记：内容逐字等于专用 identifier。
[System.IO.File]::WriteAllText($Owner, $DevIdentifier, $utf8)
Write-Output ("PREPARE_OWNER=OK path={0}" -f $Owner)

# 批准设备：单行设备 ID。
[System.IO.File]::WriteAllText($Approved, $DeviceId, $utf8)
Write-Output ("PREPARE_APPROVED_DEVICE=OK path={0}" -f $Approved)

# 5) 专用库：已存在则沿用；不存在则用**日用库的 DDL 结构**建空库并只登记批准设备。
#
# 为什么不复制日用库文件：那会把 99 张表的真实数据（会话缓存、设置、审计等）
# 带进专用实例，既无必要也是泄露面。这里只取 sqlite_master 的 DDL 在空库重放。
if (Test-Path $DbPath) {
    Write-Output ("PREPARE_STORE=EXISTS path={0}" -f $DbPath)
} else {
    $daily = Join-Path $env:USERPROFILE '.tuvis\tuvis.db'
    if (-not (Test-Path $daily)) {
        Stop-With 'daily_store_missing' ("找不到日用库 " + $daily)
    }
    $initScript = Join-Path $PSScriptRoot 'init_native_dev_store.py'
    if (-not (Test-Path $initScript)) {
        Stop-With 'init_script_missing' ("缺少 " + $initScript)
    }
    $out = & python -I $initScript $daily $DbPath $DeviceId 2>&1
    if ($LASTEXITCODE -ne 0) {
        Stop-With 'store_init_failed' ($out -join ' ')
    }
    Write-Output ("PREPARE_STORE=CREATED {0}" -f ($out -join ' '))
}

Write-Output 'PREPARE_DONE=YES'
