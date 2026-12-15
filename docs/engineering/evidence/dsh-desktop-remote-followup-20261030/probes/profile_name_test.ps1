[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:DSH_HOME = 'E:\LLMproject\dsh-followup-20261030\影子 Home 空格'
$cli = 'D:\Program Files\Deepseek-Harness\resources\runtime\cli\bin\dsh.cmd'

Write-Output '=== Chinese/space profile name ==='
& $cli plugin --profile '测试 配置' list 2>&1 | Out-String | Write-Output
Write-Output "EXIT: $LASTEXITCODE"

Write-Output '=== Path-like profile name (absolute) ==='
& $cli plugin --profile 'E:\evil' list 2>&1 | Out-String | Write-Output
Write-Output "EXIT: $LASTEXITCODE"

Write-Output '=== Path-like profile name (slash) ==='
& $cli plugin --profile 'a/b' list 2>&1 | Out-String | Write-Output
Write-Output "EXIT: $LASTEXITCODE"
