[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

$base       = 'C:\Temp\dsh-win-followup-20261030'
$serverPs1  = Join-Path $base 'probes\pipe_server.ps1'
$clientJs   = Join-Path $base 'probes\pipe_client.js'
$nodeExe    = (Get-Command node.exe).Source
$name       = 'tuvis_pipe_probe_' + $PID
$nonce      = [Guid]::NewGuid().ToString('N')
$readyFile  = Join-Path $base 'logs\pipe_ready.json'
$resultFile = Join-Path $base 'logs\pipe_server_result.json'
$clientOut  = Join-Path $base 'logs\pipe_client_result.json'

Remove-Item -LiteralPath $readyFile,$resultFile,$clientOut -Force -ErrorAction SilentlyContinue

Write-Output "PIPE=$name"
Write-Output "NODE=$nodeExe"
Write-Output "NONCE=$nonce"

$job = Start-Job -ScriptBlock {
    param($serverScript, $pipeName, $ready, $result, $client, $node, $nonceValue)
    & $serverScript $pipeName $ready $result $client $node $nonceValue *>&1
} -ArgumentList $serverPs1,$name,$readyFile,$resultFile,$clientJs,$nodeExe,$nonce

$deadline = (Get-Date).AddSeconds(15)
while (-not (Test-Path -LiteralPath $readyFile) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
if (-not (Test-Path -LiteralPath $readyFile)) {
    Write-Output 'SERVER DID NOT BECOME READY'
    Receive-Job -Id $job.Id | Out-String | Write-Output
    Stop-Job -Id $job.Id -ErrorAction SilentlyContinue
    Remove-Job -Id $job.Id -Force -ErrorAction SilentlyContinue
    exit 1
}

Write-Output '=== READY ==='
Get-Content -LiteralPath $readyFile -Raw -Encoding utf8

Write-Output '=== NODE CLIENT ==='
$clientOutput = & $nodeExe $clientJs $name $nonce 2>&1 | Out-String
$clientCode = $LASTEXITCODE
$clientOutput | Out-File -LiteralPath $clientOut -Encoding utf8
Write-Output $clientOutput
Write-Output "NODE_EXIT: $clientCode"

Write-Output '=== WAIT SERVER ==='
$finished = Wait-Job -Id $job.Id -Timeout 30
Write-Output "server finished: $($finished -ne $null) state=$((Get-Job -Id $job.Id).State)"
Receive-Job -Id $job.Id | Out-String | Write-Output
Remove-Job -Id $job.Id -Force -ErrorAction SilentlyContinue

if (Test-Path -LiteralPath $resultFile) {
    Write-Output '=== SERVER RESULT ==='
    Get-Content -LiteralPath $resultFile -Raw -Encoding utf8
} else {
    Write-Output 'NO SERVER RESULT FILE'
}
