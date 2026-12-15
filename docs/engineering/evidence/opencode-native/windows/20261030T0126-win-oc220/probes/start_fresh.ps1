param([string]$Root,[string]$Proj,[string]$LogDir)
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
$set = & opencode service set port 28932 2>&1 | Out-String
Start-Sleep -Milliseconds 500
$p = Start-Process -FilePath 'cmd.exe' -ArgumentList @('/k','opencode') -WorkingDirectory $Proj -PassThru
$rec = [pscustomobject]@{ startedUtc=(Get-Date).ToUniversalTime().ToString('o'); cmdPid=$p.Id; proj=$Proj; setPortOutput=$set.Trim(); disableAutoupdate=$env:OPENCODE_DISABLE_AUTOUPDATE; xdgConfig=$env:XDG_CONFIG_HOME }
$rec | ConvertTo-Json -Depth 3 | Tee-Object -FilePath (Join-Path $LogDir 'fresh_launch.json')
