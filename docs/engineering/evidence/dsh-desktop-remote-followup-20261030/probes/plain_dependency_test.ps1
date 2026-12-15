[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'
$cli = 'D:\Program Files\Deepseek-Harness\resources\runtime\cli\bin\dsh.cmd'
$shadow = 'E:\LLMproject\dsh-followup-20261030\影子 Home 空格'
$profile = Join-Path $shadow 'profiles\tuvisprobe'
$plugin = 'E:\LLMproject\dsh-followup-20261030\测试 插件\dsh-tuvis-probe-plain'
$env:DSH_HOME = $shadow

function Run([string[]]$a) {
    & $cli @a 2>&1 | Out-String | Write-Output
    Write-Output "EXIT: $LASTEXITCODE"
}

Write-Output '=== ADD plain dependency (no dsh.bundle) ==='
Run @('plugin','--profile','tuvisprobe','add','--offline',$plugin)
Write-Output '=== PACKAGE.JSON ==='
Get-Content -LiteralPath (Join-Path $profile 'package.json') -Raw -Encoding utf8
Write-Output '=== DUMP-CONFIG filtered ==='
$d = & $cli --profile tuvisprobe --dump-config 2>&1 | Out-String
($d -split "`n") | Where-Object { $_ -match 'tuvis-probe|dsh-tuvis' } | Select-Object -First 20
Write-Output "DUMP_EXIT: $LASTEXITCODE"

Write-Output '=== REMOVE plain dependency ==='
Run @('plugin','--profile','tuvisprobe','remove','dsh-tuvis-probe-plain')
Write-Output '=== PACKAGE.JSON AFTER REMOVE ==='
Get-Content -LiteralPath (Join-Path $profile 'package.json') -Raw -Encoding utf8
