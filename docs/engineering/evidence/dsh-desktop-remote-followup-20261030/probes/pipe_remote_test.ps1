[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

$name = 'tuvis_pipe_remote_' + $PID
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
    finally {
        if ($client) { $client.Dispose() }
    }
}

$results = New-Object System.Collections.Generic.List[object]
$results.Add((Try-Connect '.' $name 1000))
$results.Add((Try-Connect '127.0.0.1' $name 1500))
$results.Add((Try-Connect 'localhost' $name 1500))
if ($lan) { $results.Add((Try-Connect $lan $name 2000)) } else { $results.Add([pscustomobject]@{ target = 'LAN'; result = 'skipped'; exception = 'no non-loopback IPv4' }) }

$server.Dispose()

# Second pipe: PipeOptions.CurrentUserOnly
$name2 = 'tuvis_pipe_currentuser_' + $PID
$server2 = New-Object System.IO.Pipes.NamedPipeServerStream(
    $name2,
    [System.IO.Pipes.PipeDirection]::InOut,
    1,
    [System.IO.Pipes.PipeTransmissionMode]::Byte,
    ([System.IO.Pipes.PipeOptions]::Asynchronous -bor [System.IO.Pipes.PipeOptions]::CurrentUserOnly)
)
$results.Add((Try-Connect '.' $name2 1000))
$results.Add((Try-Connect '127.0.0.1' $name2 1500))
if ($lan) { $results.Add((Try-Connect $lan $name2 2000)) }
$server2.Dispose()

[pscustomobject]@{
    pipeName = $name
    pipeNameCurrentUserOnly = $name2
    lanIp = $lan
    userSid = $sid.Value
    results = $results
} | ConvertTo-Json -Depth 6
