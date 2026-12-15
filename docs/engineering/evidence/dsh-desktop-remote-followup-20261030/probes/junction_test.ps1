[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

$link = 'E:\LLMproject\dsh-followup-20261030\中文 安装 路径'
$target = 'D:\Program Files\Deepseek-Harness'
if (Test-Path -LiteralPath $link) { Remove-Item -LiteralPath $link -Force -Recurse }
$j = New-Item -ItemType Junction -Path $link -Target $target
Write-Output "JUNCTION: $($j.FullName) -> $($j.Target)"
$cli = Join-Path $link 'resources\runtime\cli\bin\dsh.cmd'
Write-Output "CLI: $cli"
Write-Output "CLI exists: $(Test-Path -LiteralPath $cli)"

$env:DSH_HOME = 'E:\LLMproject\dsh-followup-20261030\影子 Home 空格'

Write-Output '=== version through Chinese junction ==='
& $cli --version 2>&1 | Out-String | Write-Output
Write-Output "EXIT: $LASTEXITCODE"

Write-Output '=== plugin list through Chinese junction (new profile) ==='
& $cli plugin --profile junctionprobe list 2>&1 | Out-String | Write-Output
Write-Output "EXIT: $LASTEXITCODE"

Write-Output '=== profile dirs ==='
Get-ChildItem -LiteralPath (Join-Path $env:DSH_HOME 'profiles') -Force | Select-Object Mode, LastWriteTime, Name | Format-Table -AutoSize
