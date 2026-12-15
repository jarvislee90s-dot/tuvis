param([string]$Label)
$ErrorActionPreference='Continue'
$Root='E:\LLMproject\oc-probe-20261030T1045-sa'
$Proj='E:\LLMproject\oc-probe-20261030T1045-sa\测试 项目\proj-sa'
$LogDir='E:\LLMproject\Github\tuvis-worktree3\docs\engineering\evidence\opencode-native\windows\20261030T0126-win-oc220\logs'
$env:XDG_CONFIG_HOME = Join-Path $Root 'xdg-config'
$env:XDG_DATA_HOME = Join-Path $Root 'xdg-data'
$env:XDG_STATE_HOME = Join-Path $Root 'xdg-state'
$env:XDG_CACHE_HOME = Join-Path $Root 'xdg-cache'
$env:TEMP = Join-Path $Root 'tmp'
$env:TMP = Join-Path $Root 'tmp'
$env:OPENCODE_DISABLE_AUTOUPDATE = '1'
New-Item -ItemType Directory -Force -Path $Proj | Out-Null
$p = Start-Process -FilePath 'cmd.exe' -ArgumentList @('/k','opencode --standalone') -WorkingDirectory $Proj -PassThru
[pscustomobject]@{label=$Label;cmdPid=$p.Id;root=$Root;proj=$Proj;startedUtc=(Get-Date).ToUniversalTime().ToString('o')} | ConvertTo-Json | Tee-Object -FilePath (Join-Path $LogDir ('standalone_' + $Label + '.json'))
