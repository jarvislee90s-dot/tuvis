param([string]$LogDir,[int]$CmdPid,[int]$TestPort)
$ErrorActionPreference='Continue'
function Clean($s) { if ($null -eq $s) { return '' } return (($s -replace '\s+',' ') -replace '[^ -~]','?') }

$log = @()
# 1) this round's cmd window (and its child TUI/service)
if ($CmdPid -gt 0) {
  $p = Get-CimInstance Win32_Process -Filter "ProcessId=$CmdPid" -ErrorAction SilentlyContinue
  if ($null -eq $p) { $log += "cmd $CmdPid already gone" }
  elseif ((Clean $p.CommandLine) -notmatch 'cmd\.exe') { $log += "SKIPPED $CmdPid - not a cmd.exe window" }
  else { $log += "taskkill /T cmd $CmdPid -> " + (Clean (& taskkill.exe /PID $CmdPid /T /F 2>&1 | Out-String)) }
}
Start-Sleep -Seconds 3

# 2) if the isolated service survived as an orphan, kill it only when it is verifiably ours
$listen = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -eq $TestPort } | Select-Object -First 1
if ($listen) {
  $sp = Get-CimInstance Win32_Process -Filter "ProcessId=$($listen.OwningProcess)" -ErrorAction SilentlyContinue
  $cl = Clean $sp.CommandLine
  if ($cl -match 'serve --service') { $log += "orphan service $($listen.OwningProcess) on $TestPort verified -> " + (Clean (& taskkill.exe /PID $listen.OwningProcess /F 2>&1 | Out-String)) }
  else { $log += "NOT KILLED listener $($listen.OwningProcess): command line is not 'serve --service'" }
} else { $log += "no listener on $TestPort" }

Start-Sleep -Seconds 2
$listen2 = @(Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in 28894,$TestPort } | ForEach-Object { [pscustomobject]@{ port=$_.LocalPort; pid=$_.OwningProcess } })
$procs = @(Get-CimInstance Win32_Process -Filter "Name='opencode.exe'" | ForEach-Object { [pscustomobject]@{ pid=$_.ProcessId; ppid=$_.ParentProcessId; cmd=(Clean $_.CommandLine) } })

$rec = [pscustomobject]@{
  ranAt=(Get-Date).ToUniversalTime().ToString('o')
  requestedCmd=$CmdPid
  testPort=$TestPort
  log=$log
  listenersNow=$listen2
  testPortReleased = -not (@($listen2 | Where-Object { $_.port -eq $TestPort }).Count -gt 0)
  userListerner28894Alive = (@($listen2 | Where-Object { $_.port -eq 28894 }).Count -gt 0)
  processesNow=$procs
}
$rec | ConvertTo-Json -Depth 5 | Tee-Object -FilePath (Join-Path $LogDir 'cleanup5_process.json')
