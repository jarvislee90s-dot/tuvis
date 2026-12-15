param([string]$Label)
$ErrorActionPreference='Continue'
$Root='E:\LLMproject\oc-probe-20261030T1045'
$Proj='E:\LLMproject\oc-probe-20261030T1045\测试 项目\proj-a'
$LogDir='E:\LLMproject\Github\tuvis-worktree3\docs\engineering\evidence\opencode-native\windows\20261030T0126-win-oc220\logs'
$env:XDG_CONFIG_HOME = Join-Path $Root 'xdg-config'
$env:XDG_DATA_HOME = Join-Path $Root 'xdg-data'
$env:XDG_STATE_HOME = Join-Path $Root 'xdg-state'
$env:XDG_CACHE_HOME = Join-Path $Root 'xdg-cache'
$env:TEMP = Join-Path $Root 'tmp'
$env:TMP = Join-Path $Root 'tmp'
$env:OPENCODE_DISABLE_AUTOUPDATE = '1'
$p = Start-Process -FilePath 'cmd.exe' -ArgumentList @('/k','opencode') -WorkingDirectory $Proj -PassThru
$rec = [pscustomobject]@{ label=$Label; startedUtc=(Get-Date).ToUniversalTime().ToString('o'); cmdPid=$p.Id; proj=$Proj }
$rec | ConvertTo-Json | Tee-Object -FilePath (Join-Path $LogDir ('tui_' + $Label + '.json'))
