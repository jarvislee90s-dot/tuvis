[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

$cli     = 'D:\Program Files\Deepseek-Harness\resources\runtime\cli\bin\dsh.cmd'
$shadow  = 'E:\LLMproject\dsh-followup-20261030\影子 Home 空格'
$profile = Join-Path $shadow 'profiles\tuvisprobe'
$plugin  = 'E:\LLMproject\dsh-followup-20261030\测试 插件\dsh-tuvis-probe-bundle'
$evid    = 'C:\Temp\dsh-win-followup-20261030'
$snap    = Join-Path $evid 'probes\snapshot.ps1'
$env:DSH_HOME = $shadow

function Snapshot([string]$Name) {
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $snap -Root $profile -Out (Join-Path $evid "logs\$Name.json") | Out-Null
    Write-Output "SNAPSHOT $Name"
}

function Copy-KeyFiles([string]$Dest) {
    New-Item -ItemType Directory -Force -Path $Dest | Out-Null
    foreach ($name in @('package.json','pnpm-lock.yaml','cordis.patch.yml','pnpm-workspace.yaml','compatibility.json')) {
        $p = Join-Path $profile $name
        if (Test-Path -LiteralPath $p) { Copy-Item -LiteralPath $p -Destination (Join-Path $Dest $name) -Force }
    }
    $nm = Join-Path $profile 'node_modules\.modules.yaml'
    if (Test-Path -LiteralPath $nm) { Copy-Item -LiteralPath $nm -Destination (Join-Path $Dest 'node_modules.modules.yaml') -Force }
    $pm = Join-Path $profile '.plugin-manager'
    if (Test-Path -LiteralPath $pm) {
        $logDest = Join-Path $Dest 'plugin-manager'
        New-Item -ItemType Directory -Force -Path $logDest | Out-Null
        Get-ChildItem -LiteralPath $pm -Recurse -File | ForEach-Object {
            $rel = $_.FullName.Substring($pm.Length).TrimStart('\')
            $target = Join-Path $logDest ($rel -replace '[\\/:*?"<>|]', '_')
            Copy-Item -LiteralPath $_.FullName -Destination $target -Force
        }
    }
    Write-Output "COPIED $Dest"
}

function Run-Cli {
    param([string[]]$CliArgs, [string]$Label)
    Write-Output "===== $Label ====="
    Write-Output ("CMD: `"$cli`" " + ($CliArgs -join ' '))
    $out = & $cli @CliArgs 2>&1 | Out-String
    $code = $LASTEXITCODE
    Write-Output $out
    Write-Output "EXIT: $code"
    Write-Output ''
}

Write-Output "DSH_HOME=$($env:DSH_HOME)"
Write-Output "PROFILE=$profile"
Write-Output "PLUGIN=$plugin"

if (-not (Test-Path -LiteralPath (Join-Path $profile 'package.json'))) {
    Write-Output 'Profile missing; run add once to initialize.'
}

Snapshot 'cap_00_before'
Copy-KeyFiles (Join-Path $evid 'evidence\profile_before')

Run-Cli -CliArgs @('plugin','--profile','tuvisprobe','add','--offline',$plugin) -Label 'ADD bundle plugin'
Snapshot 'cap_01_after_add'
Copy-KeyFiles (Join-Path $evid 'evidence\profile_after_add')

Write-Output '===== PACKAGE.JSON AFTER ADD ====='
Get-Content -LiteralPath (Join-Path $profile 'package.json') -Raw
Write-Output '===== CORDIS.PATCH.YML AFTER ADD (head) ====='
Get-Content -LiteralPath (Join-Path $profile 'cordis.patch.yml') -TotalCount 40
Write-Output '===== NODE_MODULES TOP ====='
Get-ChildItem -LiteralPath (Join-Path $profile 'node_modules') -Force | Select-Object Mode, Name, LinkType, Target | Format-Table -AutoSize

Write-Output '===== DUMP-CONFIG AFTER ADD ====='
$dump1 = & $cli --profile tuvisprobe --dump-config 2>&1 | Out-String
$dump1 | Out-File -LiteralPath (Join-Path $evid 'logs\cap_dump_after_add.txt') -Encoding utf8
($dump1 -split "`n") | Where-Object { $_ -match 'tuvis-probe|dsh-tuvis' } | Select-Object -First 20
Write-Output "DUMP_EXIT: $LASTEXITCODE"
Write-Output ''

Run-Cli -CliArgs @('plugin','--profile','tuvisprobe','remove','dsh-tuvis-probe-bundle') -Label 'REMOVE bundle plugin'
Snapshot 'cap_02_after_remove'
Copy-KeyFiles (Join-Path $evid 'evidence\profile_after_remove')

Write-Output '===== PACKAGE.JSON AFTER REMOVE ====='
Get-Content -LiteralPath (Join-Path $profile 'package.json') -Raw
Write-Output '===== NODE_MODULES TOP AFTER REMOVE ====='
Get-ChildItem -LiteralPath (Join-Path $profile 'node_modules') -Force | Select-Object Mode, Name, LinkType, Target | Format-Table -AutoSize

Write-Output '===== DUMP-CONFIG AFTER REMOVE ====='
$dump2 = & $cli --profile tuvisprobe --dump-config 2>&1 | Out-String
$dump2 | Out-File -LiteralPath (Join-Path $evid 'logs\cap_dump_after_remove.txt') -Encoding utf8
($dump2 -split "`n") | Where-Object { $_ -match 'tuvis-probe|dsh-tuvis' } | Select-Object -First 20
Write-Output "DUMP_EXIT: $LASTEXITCODE"
Write-Output ''
