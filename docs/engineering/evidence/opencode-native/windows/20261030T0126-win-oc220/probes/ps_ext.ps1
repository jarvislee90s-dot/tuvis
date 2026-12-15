Get-CimInstance Win32_Process -Filter "Name='opencode.exe'" | ForEach-Object {
  $cl = $_.CommandLine
  if ($cl.Length -gt 160) { $cl = $cl.Substring(0,160) }
  "PID=$($_.ProcessId) PPID=$($_.ParentProcessId) CMD=$cl"
}
"--- TCP 2889x ---"
Get-NetTCPConnection -State Listen | Where-Object { $_.LocalPort -ge 28890 -and $_.LocalPort -le 28940 } | ForEach-Object { "PORT=$($_.LocalPort) PID=$($_.OwningProcess)" }
