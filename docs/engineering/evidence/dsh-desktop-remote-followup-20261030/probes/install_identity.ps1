[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

Write-Output '=== CANDIDATE INSTALL ROOTS ==='
$roots = @(
    'D:\Program Files\Deepseek-Harness',
    'C:\Program Files\Deepseek-Harness',
    "$env:LOCALAPPDATA\Programs\Deepseek-Harness",
    "$env:LOCALAPPDATA\Deepseek-Harness",
    "$env:ProgramFiles\Deepseek-Harness",
    "${env:ProgramFiles(x86)}\Deepseek-Harness"
)
foreach ($r in $roots) {
    if (Test-Path -LiteralPath $r) {
        Write-Output "EXISTS: $r"
        Get-ChildItem -LiteralPath $r -Force | Select-Object Mode, LastWriteTime, Length, Name | Format-Table -AutoSize
    } else {
        Write-Output "MISSING: $r"
    }
}

Write-Output '=== MAIN EXE VERSION ==='
$exe = 'D:\Program Files\Deepseek-Harness\DeepSeek Harness.exe'
if (Test-Path -LiteralPath $exe) {
    $item = Get-Item -LiteralPath $exe
    $vi = $item.VersionInfo
    [pscustomobject]@{
        Path            = $item.FullName
        Length          = $item.Length
        LastWriteTime   = $item.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss')
        FileVersion     = $vi.FileVersion
        ProductVersion  = $vi.ProductVersion
        CompanyName     = $vi.CompanyName
        FileDescription = $vi.FileDescription
        ProductName     = $vi.ProductName
    } | Format-List
} else { Write-Output "MISSING EXE: $exe" }

Write-Output '=== UPDATE FEED / VERSIONS ==='
$appUpdate = 'D:\Program Files\Deepseek-Harness\resources\app-update.yml'
if (Test-Path -LiteralPath $appUpdate) { Get-Content -LiteralPath $appUpdate -Raw }
$versions = 'D:\Program Files\Deepseek-Harness\resources\runtime\versions.json'
if (Test-Path -LiteralPath $versions) { Get-Content -LiteralPath $versions -Raw }

Write-Output '=== BUNDLED CLI ==='
$cliCmd = 'D:\Program Files\Deepseek-Harness\resources\runtime\cli\bin\dsh.cmd'
if (Test-Path -LiteralPath $cliCmd) {
    $ci = Get-Item -LiteralPath $cliCmd
    [pscustomobject]@{ Path=$ci.FullName; Length=$ci.Length; LastWriteTime=$ci.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss') } | Format-List
    Write-Output '--- content ---'
    Get-Content -LiteralPath $cliCmd -Raw
} else { Write-Output "MISSING CLI: $cliCmd" }
$cliJs = 'D:\Program Files\Deepseek-Harness\resources\app.asar\dsh\node_modules\@deepseek-ai\dsh-desktop-host\lib\cli.js'
Write-Output "CLI JS literal-path exists (asar virtual path likely false): $(Test-Path -LiteralPath $cliJs)"

Write-Output '=== ENV VARS (current process) ==='
Get-ChildItem Env: | Where-Object { $_.Name -match 'DSH|TUVIS|DEEPSEEK' } | Sort-Object Name | Format-Table -AutoSize

Write-Output '=== ENV VARS (user registry) ==='
$userEnv = Get-ItemProperty -Path 'HKCU:\Environment' -ErrorAction SilentlyContinue
$userEnv.PSObject.Properties | Where-Object { $_.Name -match 'DSH|TUVIS|DEEPSEEK' } | ForEach-Object {
    [pscustomobject]@{ Name=$_.Name; Value=$_.Value }
} | Format-Table -AutoSize

Write-Output '=== ENV VARS (machine registry) ==='
$machEnv = Get-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment' -ErrorAction SilentlyContinue
$machEnv.PSObject.Properties | Where-Object { $_.Name -match 'DSH|TUVIS|DEEPSEEK' } | ForEach-Object {
    [pscustomobject]@{ Name=$_.Name; Value=$_.Value }
} | Format-Table -AutoSize

Write-Output '=== UNINSTALL ENTRIES ==='
$keys = @(
    'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
    'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
    'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
)
Get-ItemProperty $keys -ErrorAction SilentlyContinue |
    Where-Object { $_.DisplayName -match 'DeepSeek|DSH|Harness' } |
    Select-Object DisplayName, DisplayVersion, InstallLocation, Publisher, UninstallString |
    Format-List

Write-Output '=== DSH HOME ROOT ==='
$dshHome = Join-Path $env:USERPROFILE '.dsh'
if (Test-Path -LiteralPath $dshHome) {
    Get-Item -LiteralPath $dshHome | Select-Object FullName, CreationTime, LastWriteTime | Format-List
    Get-ChildItem -LiteralPath $dshHome -Force | Select-Object Mode, LastWriteTime, Length, Name | Format-Table -AutoSize
    $profiles = Join-Path $dshHome 'profiles'
    if (Test-Path -LiteralPath $profiles) {
        Write-Output '--- profiles ---'
        Get-ChildItem -LiteralPath $profiles -Force | Select-Object Mode, LastWriteTime, Name | Format-Table -AutoSize
    }
} else { Write-Output "MISSING DSH HOME: $dshHome" }

Write-Output '=== RUNNING DSH-LIKE PROCESSES (strict) ==='
Get-CimInstance Win32_Process | Where-Object {
    ($_.ExecutablePath -and $_.ExecutablePath -match 'Deepseek-Harness|dsh-desktop-host') -or
    ($_.Name -match 'DeepSeek Harness')
} | Select-Object ProcessId, ParentProcessId, Name, ExecutablePath, CreationDate, CommandLine | Format-List
