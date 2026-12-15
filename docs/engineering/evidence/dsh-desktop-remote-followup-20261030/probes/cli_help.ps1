[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

$cli = 'D:\Program Files\Deepseek-Harness\resources\runtime\cli\bin\dsh.cmd'
$shadow = 'E:\LLMproject\dsh-followup-20261030\影子 Home 空格'
New-Item -ItemType Directory -Force -Path $shadow | Out-Null
$env:DSH_HOME = $shadow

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
Run-Cli -CliArgs @('--version') -Label 'dsh --version'
Run-Cli -CliArgs @('--help') -Label 'dsh --help'
Run-Cli -CliArgs @('plugin','--help') -Label 'dsh plugin --help'
Run-Cli -CliArgs @('plugin','add','--help') -Label 'dsh plugin add --help'
Run-Cli -CliArgs @('plugin','list','--help') -Label 'dsh plugin list --help'
Run-Cli -CliArgs @('plugin','remove','--help') -Label 'dsh plugin remove --help'

Write-Output '=== SHADOW HOME TREE ==='
if (Test-Path -LiteralPath $shadow) {
    Get-ChildItem -LiteralPath $shadow -Force -Recurse -Depth 2 |
        Select-Object Mode, LastWriteTime, Length, FullName | Format-Table -AutoSize
}
