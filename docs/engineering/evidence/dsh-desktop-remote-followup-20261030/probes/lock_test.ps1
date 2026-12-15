[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

$cli     = 'D:\Program Files\Deepseek-Harness\resources\runtime\cli\bin\dsh.cmd'
$shadow  = 'E:\LLMproject\dsh-followup-20261030\影子 Home 空格'
$profile = Join-Path $shadow 'profiles\desktop'
$evid    = 'C:\Temp\dsh-win-followup-20261030'
$env:DSH_HOME = $shadow

New-Item -ItemType Directory -Force -Path $profile | Out-Null
$pkgPath = Join-Path $profile 'package.json'
if (-not (Test-Path -LiteralPath $pkgPath)) {
    $manifest = @'
{
  "name": "dsh-profile-desktop",
  "private": true,
  "dependencies": {},
  "dsh": { "profile": { "bundles": ["@deepseek-ai/dsh-base"] } }
}
'@
    [IO.File]::WriteAllText($pkgPath, $manifest, (New-Object Text.UTF8Encoding($false)))
}

function Run-Cli {
    param([string[]]$CliArgs, [string]$Label)
    Write-Output "===== $Label ====="
    Write-Output ("CMD: `"$cli`" " + ($CliArgs -join ' '))
    $out = & $cli @CliArgs 2>&1 | Out-String
    $code = $LASTEXITCODE
    Write-Output $out
    Write-Output "EXIT: $code"
    Write-Output ''
}

Write-Output "DSH_HOME=$($env:DSH_HOME)"
Write-Output "PROFILE=$profile"
Write-Output "=== BASELINE desktop plugin list ==="
Run-Cli -CliArgs @('plugin','--profile','desktop','list') -Label 'desktop list baseline'

Write-Output '=== STALE package.json.lock (PID 999999) ==='
[IO.File]::WriteAllText((Join-Path $profile 'package.json.lock'), "999999`n", (New-Object Text.UTF8Encoding($false)))
Get-Item -LiteralPath (Join-Path $profile 'package.json.lock') | Select-Object FullName, Length, LastWriteTime | Format-List
Run-Cli -CliArgs @('plugin','--profile','desktop','list') -Label 'desktop list with stale lock'
Write-Output "lock exists after stale test: $(Test-Path -LiteralPath (Join-Path $profile 'package.json.lock'))"

Write-Output '=== LIVE package.json.lock (current PowerShell PID) ==='
$lockPath = Join-Path $profile 'package.json.lock'
[IO.File]::WriteAllText($lockPath, "$PID`n", (New-Object Text.UTF8Encoding($false)))
$outFile = Join-Path $evid 'logs\lock_live_job_out.txt'
$job = Start-Job -ScriptBlock {
    param($cliPath, $dest)
    $env:DSH_HOME = 'E:\LLMproject\dsh-followup-20261030\影子 Home 空格'
    & $cliPath plugin --profile desktop list *>&1 | Out-File -LiteralPath $dest -Encoding utf8
    "JOB_EXIT=$LASTEXITCODE"
} -ArgumentList $cli, $outFile
Start-Sleep -Seconds 3
$jobState = (Get-Job -Id $job.Id).State
Write-Output "job state after 3s with live lock: $jobState (expected Running if it waits)"
Write-Output "lock still present: $(Test-Path -LiteralPath $lockPath)"
if (Test-Path -LiteralPath $lockPath) { Write-Output "lock content: $((Get-Content -LiteralPath $lockPath -Raw).Trim())" }
Write-Output 'releasing lock now...'
Remove-Item -LiteralPath $lockPath -Force
$finished = Wait-Job -Id $job.Id -Timeout 60
Write-Output "job finished within 60s: $($finished -ne $null) state=$((Get-Job -Id $job.Id).State)"
Receive-Job -Id $job.Id | Out-String | Write-Output
Remove-Job -Id $job.Id -Force
if (Test-Path -LiteralPath $outFile) { Write-Output '--- job output ---'; Get-Content -LiteralPath $outFile -Raw -Encoding utf8 }

Write-Output '=== LIVE <profile>\lock (Desktop startup lock namespace) ==='
$desktopLock = Join-Path $profile 'lock'
[IO.File]::WriteAllText($desktopLock, "$PID`n", (New-Object Text.UTF8Encoding($false)))
$sw = [Diagnostics.Stopwatch]::StartNew()
Run-Cli -CliArgs @('plugin','--profile','desktop','list') -Label 'desktop list with live <profile>\lock'
$sw.Stop()
Write-Output "elapsed_ms=$($sw.ElapsedMilliseconds) (fast => CLI did not use <profile>\lock)"
Write-Output "lock still present: $(Test-Path -LiteralPath $desktopLock)"
Remove-Item -LiteralPath $desktopLock -Force

Write-Output '=== PROFILE FILES ==='
Get-ChildItem -LiteralPath $profile -Force | Select-Object Mode, LastWriteTime, Length, Name | Format-Table -AutoSize
