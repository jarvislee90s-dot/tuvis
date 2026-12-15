param([string]$Root,[string]$Proj,[string]$LogDir)
$ErrorActionPreference='Continue'
$env:XDG_CONFIG_HOME = Join-Path $Root 'xdg-config'
$env:XDG_DATA_HOME = Join-Path $Root 'xdg-data'
$env:XDG_STATE_HOME = Join-Path $Root 'xdg-state'
$env:XDG_CACHE_HOME = Join-Path $Root 'xdg-cache'
$env:TEMP = Join-Path $Root 'tmp'
$env:TMP = Join-Path $Root 'tmp'
New-Item -ItemType Directory -Force -Path $Proj | Out-Null
$p = Start-Process -FilePath 'cmd.exe' -ArgumentList @('/k','opencode') -WorkingDirectory $Proj -PassThru
$rec = [pscustomobject]@{ startedUtc=(Get-Date).ToUniversalTime().ToString('o'); cmdPid=$p.Id; proj=$Proj; xdgConfig=$env:XDG_CONFIG_HOME }
$rec | ConvertTo-Json | Tee-Object -FilePath (Join-Path $LogDir 'launch_tui.json')
