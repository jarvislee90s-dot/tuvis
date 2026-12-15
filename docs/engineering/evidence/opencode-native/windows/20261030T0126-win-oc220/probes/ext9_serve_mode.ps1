param([string]$Root,[string]$Proj,[string]$LogDir,[int]$Port,[string]$Exe)
$ErrorActionPreference='Continue'
$env:XDG_CONFIG_HOME = Join-Path $Root 'xdg-config'
$env:XDG_DATA_HOME = Join-Path $Root 'xdg-data'
$env:XDG_STATE_HOME = Join-Path $Root 'xdg-state'
$env:XDG_CACHE_HOME = Join-Path $Root 'xdg-cache'
$env:TEMP = Join-Path $Root 'tmp'
$env:TMP = Join-Path $Root 'tmp'
$env:OPENCODE_DISABLE_AUTOUPDATE = '1'
New-Item -ItemType Directory -Force -Path $Proj | Out-Null

function Clean($s) { if ($null -eq $s) { return '' } return (($s -replace '\s+',' ') -replace '[^ -~]','?') }

$stateFile = Join-Path $Root 'xdg-state\opencode\service.json'
$configFile = Join-Path $Root 'xdg-config\opencode\service.json'
$stateBefore = if (Test-Path $stateFile) { Get-Content $stateFile -Raw } else { $null }
$configBefore = if (Test-Path $configFile) { Get-Content $configFile -Raw } else { $null }

# throwaway password for this standalone server only; never written to output
$servePw = -join ((48..57)+(97..122) | Get-Random -Count 40 | ForEach-Object {[char]$_})
$env:OPENCODE_SERVER_PASSWORD = $servePw

$p = Start-Process -FilePath $Exe -ArgumentList @('serve','--port',$Port,'--hostname','127.0.0.1') -WorkingDirectory $Proj -PassThru -WindowStyle Hidden
Start-Sleep -Seconds 12

function Probe($url,$header,$label) {
  try {
    if ($header) { $r = Invoke-WebRequest -Uri $url -Headers @{ authorization = $header } -UseBasicParsing -TimeoutSec 15 }
    else { $r = Invoke-WebRequest -Uri $url -UseBasicParsing -TimeoutSec 15 }
    $c = Clean $r.Content
    return [pscustomobject]@{ label=$label; status=[int]$r.StatusCode; body=$c.Substring(0,[Math]::Min(240,$c.Length)) }
  } catch {
    $st = $null
    if ($_.Exception.Response) { $st = [int]$_.Exception.Response.StatusCode }
    $m = Clean $_.Exception.Message
    return [pscustomobject]@{ label=$label; status=$st; body=$m.Substring(0,[Math]::Min(180,$m.Length)) }
  }
}

$b64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("opencode:$servePw"))
$badB64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("opencode:definitely-wrong"))
$results = @()
$results += Probe "http://127.0.0.1:$Port/api/info" "Basic $b64" 'with-env-password'
$results += Probe "http://127.0.0.1:$Port/api/info" $null 'no-auth'
$results += Probe "http://127.0.0.1:$Port/api/info" "Basic $badB64" 'wrong-password'
$results += Probe "http://127.0.0.1:$Port/openapi.json" $null 'openapi-no-auth'

$managedPw = $null
if (Test-Path $stateFile) { $managedPw = (Get-Content $stateFile -Raw | ConvertFrom-Json).password }
$mB64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("opencode:$managedPw"))
$managed = Probe "http://127.0.0.1:28933/api/info" "Basic $mB64" 'managed-service-still-ok'

$stateAfter = if (Test-Path $stateFile) { Get-Content $stateFile -Raw } else { $null }
$configAfter = if (Test-Path $configFile) { Get-Content $configFile -Raw } else { $null }

$listen = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -eq $Port } | Select-Object -First 1
$procs = Get-CimInstance Win32_Process -Filter "Name='opencode.exe'" | ForEach-Object {
  $cl = Clean $_.CommandLine
  [pscustomobject]@{ pid=$_.ProcessId; ppid=$_.ParentProcessId; cmd=$cl.Substring(0,[Math]::Min(130,$cl.Length)) }
}

$rec = [pscustomobject]@{
  startedUtc = (Get-Date).ToUniversalTime().ToString('o')
  servePid = $p.Id
  port = $Port
  passwordLength = $servePw.Length
  listenOnPort = ($null -ne $listen)
  listenOwningPid = if ($listen) { $listen.OwningProcess } else { $null }
  probes = $results
  managedServiceProbe = $managed
  stateFileChanged = ($stateBefore -ne $stateAfter)
  configFileChanged = ($configBefore -ne $configAfter)
  processes = $procs
}

# stop only the process this script started
if ($p -and $p.Id) { & taskkill.exe /PID $p.Id /F | Out-Null }
Start-Sleep -Seconds 2
$afterKill = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { $_.LocalPort -eq $Port }
$rec | Add-Member -NotePropertyName portReleasedAfterKill -NotePropertyValue ($null -eq $afterKill)
$rec | ConvertTo-Json -Depth 5 | Tee-Object -FilePath (Join-Path $LogDir 'ext9_serve_mode.json')
