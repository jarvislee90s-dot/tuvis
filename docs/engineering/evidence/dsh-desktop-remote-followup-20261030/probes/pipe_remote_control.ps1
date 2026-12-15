[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

$lan = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
    Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' -and $_.IPAddress -notlike '0.*' } |
    Select-Object -First 1 -ExpandProperty IPAddress

function Try-Connect([string]$ServerName, [string]$PipeName, [int]$TimeoutMs) {
    $client = $null
    try {
        $client = New-Object System.IO.Pipes.NamedPipeClientStream($ServerName, $PipeName, [System.IO.Pipes.PipeDirection]::InOut)
        $client.Connect($TimeoutMs)
        return [pscustomobject]@{ target = $ServerName; result = 'connected'; exception = $null }
    }
    catch {
        return [pscustomobject]@{ target = $ServerName; result = 'failed'; exception = $_.Exception.GetType().FullName + ': ' + $_.Exception.Message }
    }
    finally { if ($client) { $client.Dispose() } }
}

function New-OpenPipe([string]$PipeName) {
    $everyone = New-Object Security.Principal.SecurityIdentifier('S-1-1-0')
    $ps = New-Object System.IO.Pipes.PipeSecurity
    $ps.SetAccessRuleProtection($true, $false)
    $ps.AddAccessRule((New-Object System.IO.Pipes.PipeAccessRule($everyone, [System.IO.Pipes.PipeAccessRights]::FullControl, [System.Security.AccessControl.AccessControlType]::Allow)))
    return New-Object System.IO.Pipes.NamedPipeServerStream(
        $PipeName,
        [System.IO.Pipes.PipeDirection]::InOut,
        1,
        [System.IO.Pipes.PipeTransmissionMode]::Byte,
        [System.IO.Pipes.PipeOptions]::Asynchronous,
        4096,
        4096,
        $ps
    )
}

$name = 'tuvis_pipe_open_' + $PID
$server = New-OpenPipe $name
$results = New-Object System.Collections.Generic.List[object]
$results.Add((Try-Connect '.' $name 1000))
$results.Add((Try-Connect '127.0.0.1' $name 1500))
if ($lan) { $results.Add((Try-Connect $lan $name 2000)) }
$server.Dispose()

[pscustomobject]@{ pipeName = $name; lanIp = $lan; control = 'Allow Everyone FullControl'; results = $results } | ConvertTo-Json -Depth 6
