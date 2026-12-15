param([string]$Root,[string]$Proj,[string]$LogDir,[string]$ServerUrl)
$ErrorActionPreference='Continue'
$env:XDG_CONFIG_HOME = Join-Path $Root 'xdg-config'
$env:XDG_DATA_HOME = Join-Path $Root 'xdg-data'
$env:XDG_STATE_HOME = Join-Path $Root 'xdg-state'
$env:XDG_CACHE_HOME = Join-Path $Root 'xdg-cache'
$env:TEMP = Join-Path $Root 'tmp'
$env:TMP = Join-Path $Root 'tmp'
$env:OPENCODE_DISABLE_AUTOUPDATE = '1'
New-Item -ItemType Directory -Force -Path $Proj | Out-Null

# credential is read from the isolated registration and passed via environment only
$stateFile = Join-Path $Root 'xdg-state\opencode\service.json'
$pw = $null
if (Test-Path $stateFile) { $pw = (Get-Content $stateFile -Raw | ConvertFrom-Json).password }
if ($pw) { $env:OPENCODE_SERVER_PASSWORD = $pw }

$before = $null
if (Test-Path $stateFile) { $before = Get-Content $stateFile -Raw }

$help = & opencode --help 2>&1 | Out-String
$helpLines = ($help -split "`r?`n") | Where-Object { $_ -match 'server|standalone|port|password' }

$p = Start-Process -FilePath 'cmd.exe' -ArgumentList @('/k',"opencode --server $ServerUrl") -WorkingDirectory $Proj -PassThru
Start-Sleep -Seconds 14

$after = $null
if (Test-Path $stateFile) { $after = Get-Content $stateFile -Raw }

$procs = Get-CimInstance Win32_Process -Filter "Name='opencode.exe'" | ForEach-Object {
  $cl = $_.CommandLine
  if ($cl -and $cl.Length -gt 150) { $cl = $cl.Substring(0,150) }
  [pscustomobject]@{ pid = $_.ProcessId; ppid = $_.ParentProcessId; cmd = $cl }
}

$rec = [pscustomobject]@{
  startedUtc = (Get-Date).ToUniversalTime().ToString('o')
  cmdPid = $p.Id
  proj = $Proj
  serverUrl = $ServerUrl
  passwordProvidedViaEnv = [bool]$pw
  helpServerLines = $helpLines
  stateChanged = ($before -ne $after)
  stateAfter = ($after | ConvertFrom-Json | ForEach-Object { [pscustomobject]@{ url=$_.url; pid=$_.pid; version=$_.version; idPrefix=$_.id.Substring(0,10) } })
  processes = $procs
}
$rec | ConvertTo-Json -Depth 5 | Tee-Object -FilePath (Join-Path $LogDir 'ext8_server.json')
