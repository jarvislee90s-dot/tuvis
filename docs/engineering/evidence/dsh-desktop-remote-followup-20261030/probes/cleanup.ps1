[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

$root = 'E:\LLMproject\dsh-followup-20261030'
$link = Join-Path $root '中文 安装 路径'
$shadow = Join-Path $root '影子 Home 空格'
$plugins = Join-Path $root '测试 插件'
$pathTest = Join-Path $root '路径 空格 中文'

Write-Output '=== BEFORE CLEANUP ==='
Get-ChildItem -LiteralPath $root -Force -ErrorAction SilentlyContinue | Select-Object Mode,Name,LinkType,Target | Format-Table -AutoSize

if (Test-Path -LiteralPath $link) {
    $item = Get-Item -LiteralPath $link -Force
    Write-Output "REMOVING JUNCTION $link -> $($item.Target)"
    Remove-Item -LiteralPath $link -Force
}
Write-Output "junction exists after: $(Test-Path -LiteralPath $link)"
Write-Output "install target exe exists: $(Test-Path -LiteralPath 'D:\Program Files\Deepseek-Harness\DeepSeek Harness.exe')"

if (Test-Path -LiteralPath $shadow) { Write-Output "REMOVING SHADOW $shadow"; Remove-Item -LiteralPath $shadow -Recurse -Force }
if (Test-Path -LiteralPath $plugins) { Write-Output "REMOVING PLUGINS $plugins"; Remove-Item -LiteralPath $plugins -Recurse -Force }
if (Test-Path -LiteralPath $pathTest) { Write-Output "REMOVING PATH TEST $pathTest"; Remove-Item -LiteralPath $pathTest -Recurse -Force }

$remaining = @(Get-ChildItem -LiteralPath $root -Force -ErrorAction SilentlyContinue)
if ($remaining.Count -eq 0 -and (Test-Path -LiteralPath $root)) {
    Write-Output "REMOVING EMPTY ROOT $root"
    Remove-Item -LiteralPath $root -Force
}

Write-Output '=== AFTER CLEANUP ==='
Write-Output "root exists: $(Test-Path -LiteralPath $root)"
Write-Output "shadow exists: $(Test-Path -LiteralPath $shadow)"
Write-Output "junction exists: $(Test-Path -LiteralPath $link)"

Write-Output '=== DSH PROCESSES ==='
$procs = Get-CimInstance Win32_Process | Where-Object {
    ($_.ExecutablePath -and $_.ExecutablePath -match 'Deepseek-Harness|dsh-desktop-host') -or
    ($_.Name -eq 'DeepSeek Harness.exe')
}
if ($procs) { $procs | Select-Object ProcessId,Name,ExecutablePath | Format-Table -AutoSize } else { Write-Output 'NONE' }

Write-Output '=== DSH LISTENERS ==='
$dshPids = @($procs | ForEach-Object { $_.ProcessId })
$dshListen = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $dshPids -contains $_.OwningProcess }
if ($dshListen) { $dshListen | Format-Table -AutoSize } else { Write-Output 'NONE' }

Write-Output '=== OUR PIPES ==='
$pipes = [IO.Directory]::GetFiles('\\.\pipe\')
$ours = @($pipes | Where-Object { $_ -match 'tuvis_pipe' })
if ($ours.Count -gt 0) { $ours } else { Write-Output 'NONE' }

Write-Output '=== REAL PROFILE METADATA ==='
$profile = Join-Path $env:USERPROFILE '.dsh\profiles\desktop'
foreach ($name in @('package.json','cordis.patch.yml','cordis.yml','pnpm-workspace.yaml')) {
    $p = Join-Path $profile $name
    if (Test-Path -LiteralPath $p) {
        $i = Get-Item -LiteralPath $p
        Write-Output ("{0} len={1} mtime={2} sha256={3}" -f $name,$i.Length,$i.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss'),(Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash)
    }
}
Get-Item -LiteralPath (Join-Path $env:USERPROFILE '.dsh') | Select-Object FullName,LastWriteTime | Format-List
Get-Item -LiteralPath (Join-Path $env:USERPROFILE '.tuvis') | Select-Object FullName,LastWriteTime | Format-List
Write-Output "current shell DSH_HOME=${env:DSH_HOME} TUVIS_HOME=${env:TUVIS_HOME}"
