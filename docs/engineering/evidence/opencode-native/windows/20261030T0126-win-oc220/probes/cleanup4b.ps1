param([string]$LogDir,[int[]]$Pids,[int]$UserPort,[int]$TestPort)
$ErrorActionPreference='Continue'
function Clean($s) { if ($null -eq $s) { return '' } return (($s -replace '\s+',' ') -replace '[^ -~]','?') }
$log = @()
foreach ($t in $Pids) {
  # only PIDs whose command line is this round's isolated service on the test port
  $p = Get-CimInstance Win32_Process -Filter "ProcessId=$t" -ErrorAction SilentlyContinue
  if ($null -eq $p) { $log += "PID $t already gone"; continue }
  $cl = Clean $p.CommandLine
  $ownsTestPort = [bool](Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -eq $TestPort -and $_.OwningProcess -eq $t })
  if ($cl -match 'serve --service' -and $ownsTestPort) {
    $out = & taskkill.exe /PID $t /F 2>&1 | Out-String
    $log += "killed $t (serve --service owning port $TestPort) -> " + $out.Trim()
  } else {
    $log += "SKIPPED ${t} - not the isolated service on port ${TestPort}"
  }
}
Start-Sleep -Seconds 2
$listen = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -in $UserPort,$TestPort } | ForEach-Object { [pscustomobject]@{ port=$_.LocalPort; pid=$_.OwningProcess } }
$procs = Get-CimInstance Win32_Process -Filter "Name='opencode.exe'" | ForEach-Object { [pscustomobject]@{ pid=$_.ProcessId; ppid=$_.ParentProcessId; cmd=(Clean $_.CommandLine) } }
$rec = [pscustomobject]@{
  ranAt=(Get-Date).ToUniversalTime().ToString('o')
  requested=$Pids
  log=$log
  listenersNow=$listen
  userPortListening = [bool](@($listen | Where-Object { $_.port -eq $UserPort }).Count -gt 0)
  testPortListening = [bool](@($listen | Where-Object { $_.port -eq $TestPort }).Count -gt 0)
  processesNow=$procs
}
$rec | ConvertTo-Json -Depth 5 | Tee-Object -FilePath (Join-Path $LogDir 'cleanup4b_process.json')
