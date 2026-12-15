[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

Write-Output "NOW=$([DateTime]::Now.ToString('o'))"
Write-Output "OS=$([Environment]::OSVersion.VersionString)"
Write-Output "USER=$env:USERNAME HOST=$env:COMPUTERNAME"
Write-Output "DSH_HOME_ENV=$($env:DSH_HOME) TUVIS_HOME_ENV=$($env:TUVIS_HOME)"

Write-Output '=== STRICT DSH PROCESSES ==='
$procs = Get-CimInstance Win32_Process | Where-Object {
    ($_.ExecutablePath -and $_.ExecutablePath -match 'Deepseek-Harness|dsh-desktop-host') -or
    ($_.Name -eq 'DeepSeek Harness.exe')
}
if ($procs) { $procs | Select-Object ProcessId,ParentProcessId,Name,ExecutablePath,CreationDate,CommandLine | Format-List }
else { Write-Output 'NONE' }

Write-Output '=== DSH TCP LISTENERS ==='
$listen = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue
$dshPids = @($procs | ForEach-Object { $_.ProcessId })
$dshListen = $listen | Where-Object { $dshPids -contains $_.OwningProcess }
if ($dshListen) { $dshListen | Select-Object LocalAddress,LocalPort,OwningProcess | Format-Table -AutoSize }
else { Write-Output 'NONE' }

Write-Output '=== KNOWN PORTS ==='
$known = $listen | Where-Object { $_.LocalPort -in @(3080,5214,19387) } | Select-Object LocalAddress,LocalPort,OwningProcess
if ($known) { $known | Format-Table -AutoSize } else { Write-Output 'NONE (3080/5214/19387)' }

Write-Output '=== REAL DSH PROFILE FILES (metadata only) ==='
$profile = Join-Path $env:USERPROFILE '.dsh\profiles\desktop'
foreach ($name in @('package.json','cordis.patch.yml','cordis.yml','pnpm-workspace.yaml')) {
    $p = Join-Path $profile $name
    if (Test-Path -LiteralPath $p) {
        $i = Get-Item -LiteralPath $p
        [pscustomobject]@{
            File = $name
            Length = $i.Length
            LastWriteTime = $i.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss')
            SHA256 = (Get-FileHash -LiteralPath $p -Algorithm SHA256).Hash
        } | Format-List
    }
}

Write-Output '=== REAL DSH HOME METADATA ==='
Get-Item -LiteralPath (Join-Path $env:USERPROFILE '.dsh') | Select-Object FullName,LastWriteTime | Format-List
Get-Item -LiteralPath (Join-Path $env:USERPROFILE '.tuvis') | Select-Object FullName,LastWriteTime | Format-List

Write-Output '=== OUR PROBE PROCESSES / JOBS ==='
Get-Process node,powershell -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and ($_.Path -match 'nodejs|WindowsPowerShell') } |
    Select-Object Id,ProcessName,StartTime,Path | Sort-Object Id | Format-Table -AutoSize

Write-Output '=== OUR NAMED PIPES ==='
$pipes = [IO.Directory]::GetFiles('\\.\pipe\')
$pipes | Where-Object { $_ -match 'tuvis_pipe' } | ForEach-Object { Write-Output $_ }
Write-Output '=== END ==='
