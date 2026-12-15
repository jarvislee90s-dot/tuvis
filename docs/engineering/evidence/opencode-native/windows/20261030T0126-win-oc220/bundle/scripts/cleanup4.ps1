param([string]$LogDir)
$ErrorActionPreference='Continue'
function Clean($s) { if ($null -eq $s) { return '' } return (($s -replace '\s+',' ') -replace '[^ -~]','?') }

# snapshot BEFORE teardown
$procs = Get-CimInstance Win32_Process -Filter "Name='opencode.exe' OR Name='cmd.exe'" | ForEach-Object {
  $cl = Clean $_.CommandLine
  [pscustomobject]@{ pid=$_.ProcessId; ppid=$_.ParentProcessId; name=$_.Name; cmd=$cl.Substring(0,[Math]::Min(150,$cl.Length)) }
}
$listenBefore = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in 28894,28932,28933,28934 } | ForEach-Object { [pscustomobject]@{ port=$_.LocalPort; pid=$_.OwningProcess } }

# roots of the trees created by this probe round (isolated TUI + --server TUI launched from cmd)
$killTargets = @(43956, 28568)
$log = @()
foreach ($t in $killTargets) {
  $p = Get-CimInstance Win32_Process -Filter "ProcessId=$t" -ErrorAction SilentlyContinue
  if ($null -eq $p) { $log += "PID $t not present"; continue }
  $out = & taskkill.exe /PID $t /T /F 2>&1 | Out-String
  $log += "taskkill $t -> " + (Clean $out).Trim()
}

Start-Sleep -Seconds 3
$procsAfter = Get-CimInstance Win32_Process -Filter "Name='opencode.exe'" | ForEach-Object {
  $cl = Clean $_.CommandLine
  [pscustomobject]@{ pid=$_.ProcessId; ppid=$_.ParentProcessId; cmd=$cl.Substring(0,[Math]::Min(150,$cl.Length)) }
}
$listenAfter = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in 28894,28932,28933,28934 } | ForEach-Object { [pscustomobject]@{ port=$_.LocalPort; pid=$_.OwningProcess } }

$rec = [pscustomobject]@{
  ranAt=(Get-Date).ToUniversalTime().ToString('o')
  killTargets=$killTargets
  killLog=$log
  processesBefore=$procs
  processesAfter=$procsAfter
  listenBefore=$listenBefore
  listenAfter=$listenAfter
  userStillServed = [bool](($listenAfter | Where-Object { $_.port -eq 28894 }).Count -gt 0)
}
$rec | ConvertTo-Json -Depth 5 | Tee-Object -FilePath (Join-Path $LogDir 'cleanup4_process.json')
