param([string]$Root,[string]$Proj,[string]$LogDir,[string]$Port)
$ErrorActionPreference='Continue'
$env:XDG_CONFIG_HOME = Join-Path $Root 'xdg-config'
$env:XDG_DATA_HOME = Join-Path $Root 'xdg-data'
$env:XDG_STATE_HOME = Join-Path $Root 'xdg-state'
$env:XDG_CACHE_HOME = Join-Path $Root 'xdg-cache'
$env:TEMP = Join-Path $Root 'tmp'
$env:TMP = Join-Path $Root 'tmp'
$env:OPENCODE_DISABLE_AUTOUPDATE = '1'
New-Item -ItemType Directory -Force -Path $Proj | Out-Null
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
$paths = & opencode debug paths 2>&1 | Out-String
$set = & opencode service set port $Port 2>&1 | Out-String
Start-Sleep -Milliseconds 400
$p = Start-Process -FilePath 'cmd.exe' -ArgumentList @('/k','opencode') -WorkingDirectory $Proj -PassThru
$rec = [pscustomobject]@{
  startedUtc = (Get-Date).ToUniversalTime().ToString('o')
  cmdPid = $p.Id
  proj = $Proj
  root = $Root
  port = $Port
  debugPaths = $paths.Trim()
  setPort = $set.Trim()
  disableAutoupdate = '1'
  xdgConfig = $env:XDG_CONFIG_HOME
}
$rec | ConvertTo-Json -Depth 3 | Tee-Object -FilePath (Join-Path $LogDir 'ext_launch.json')
