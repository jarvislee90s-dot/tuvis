[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Stop'

$name = 'tuvis_pipe_close_' + $PID
$resultFile = 'C:\Temp\dsh-win-followup-20261030\logs\pipe_close_result.json'
$clientJs = 'C:\Temp\dsh-win-followup-20261030\probes\pipe_idle_client.js'
$node = (Get-Command node.exe).Source

$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
$systemSid = New-Object Security.Principal.SecurityIdentifier('S-1-5-18')
$adminsSid = New-Object Security.Principal.SecurityIdentifier('S-1-5-32-544')
$networkSid = New-Object Security.Principal.SecurityIdentifier('S-1-5-2')
$ps = New-Object System.IO.Pipes.PipeSecurity
$ps.SetAccessRuleProtection($true, $false)
$ps.AddAccessRule((New-Object System.IO.Pipes.PipeAccessRule($sid, [System.IO.Pipes.PipeAccessRights]::FullControl, [System.Security.AccessControl.AccessControlType]::Allow)))
$ps.AddAccessRule((New-Object System.IO.Pipes.PipeAccessRule($systemSid, [System.IO.Pipes.PipeAccessRights]::FullControl, [System.Security.AccessControl.AccessControlType]::Allow)))
$ps.AddAccessRule((New-Object System.IO.Pipes.PipeAccessRule($adminsSid, [System.IO.Pipes.PipeAccessRights]::FullControl, [System.Security.AccessControl.AccessControlType]::Allow)))
$ps.AddAccessRule((New-Object System.IO.Pipes.PipeAccessRule($networkSid, [System.IO.Pipes.PipeAccessRights]::FullControl, [System.Security.AccessControl.AccessControlType]::Deny)))

$server = New-Object System.IO.Pipes.NamedPipeServerStream(
    $name,
    [System.IO.Pipes.PipeDirection]::InOut,
    1,
    [System.IO.Pipes.PipeTransmissionMode]::Byte,
    [System.IO.Pipes.PipeOptions]::Asynchronous,
    4096,
    4096,
    $ps
)

$proc = Start-Process -FilePath $node -ArgumentList @($clientJs, $name) -NoNewWindow -PassThru -RedirectStandardOutput 'C:\Temp\dsh-win-followup-20261030\logs\pipe_idle_client_out.txt' -RedirectStandardError 'C:\Temp\dsh-win-followup-20261030\logs\pipe_idle_client_err.txt'
$wait = $server.WaitForConnectionAsync()
if (-not $wait.Wait(10000)) { throw 'WaitForConnection timeout' }

$reader = New-Object System.IO.StreamReader($server, [Text.Encoding]::UTF8, $false, 4096, $true)
$helloLine = $reader.ReadLine()
$buf = New-Object byte[] 256
$readTask = $server.ReadAsync($buf, 0, $buf.Length)
Start-Sleep -Milliseconds 300
$server.Dispose()
$completed = $readTask.Wait(3000)
$status = if ($completed) { 'completed' } else { 'pending-after-close' }
$outcome = $null
if ($completed) {
    try {
        $outcome = "result=$($readTask.Result)"
    }
    catch {
        $inner = $_.Exception.InnerException
        if ($inner -ne $null) { $outcome = $_.Exception.GetType().FullName + ': ' + $inner.GetType().FullName + ': ' + $inner.Message }
        else { $outcome = $_.Exception.GetType().FullName + ': ' + $_.Exception.Message }
    }
}
$proc.WaitForExit(6000) | Out-Null
$proc.Refresh()
$clientOut = if (Test-Path 'C:\Temp\dsh-win-followup-20261030\logs\pipe_idle_client_out.txt') { [IO.File]::ReadAllText('C:\Temp\dsh-win-followup-20261030\logs\pipe_idle_client_out.txt', [Text.Encoding]::UTF8) } else { $null }
$clientErr = if (Test-Path 'C:\Temp\dsh-win-followup-20261030\logs\pipe_idle_client_err.txt') { [IO.File]::ReadAllText('C:\Temp\dsh-win-followup-20261030\logs\pipe_idle_client_err.txt', [Text.Encoding]::UTF8) } else { $null }

[pscustomobject]@{
    pipeName = $name
    hello = $helloLine
    readTaskStatus = $status
    readOutcome = $outcome
    clientExitCode = $proc.ExitCode
    clientStdout = $clientOut
    clientStderr = $clientErr
} | ConvertTo-Json -Depth 5 | Out-File -LiteralPath $resultFile -Encoding utf8
Get-Content -LiteralPath $resultFile -Raw -Encoding utf8
