[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class PipeNative {
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool GetNamedPipeClientProcessId(IntPtr pipe, out uint pid);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool GetProcessTimes(IntPtr h, out long creation, out long exit, out long kernel, out long user);
    [DllImport("kernel32.dll")]
    public static extern bool CloseHandle(IntPtr h);
}
'@

$Name       = $args[0]
$ReadyFile  = $args[1]
$ResultFile = $args[2]
$ClientJs   = $args[3]
$NodeExe    = $args[4]
$Nonce      = $args[5]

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

$rules = @($ps.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) | ForEach-Object {
    [pscustomobject]@{
        Identity = $_.IdentityReference.Value
        Type = $_.AccessControlType.ToString()
        Rights = $_.PipeAccessRights.ToString()
        Inherited = $_.IsInherited
    }
})

$server = New-Object System.IO.Pipes.NamedPipeServerStream(
    $Name,
    [System.IO.Pipes.PipeDirection]::InOut,
    1,
    [System.IO.Pipes.PipeTransmissionMode]::Byte,
    [System.IO.Pipes.PipeOptions]::Asynchronous,
    4096,
    4096,
    $ps
)

$ready = [pscustomobject]@{
    pipeName = $Name
    serverPid = $PID
    userSid = $sid.Value
    rules = $rules
    createdUtc = [DateTime]::UtcNow.ToString('o')
}
$ready | ConvertTo-Json -Depth 6 | Out-File -LiteralPath $ReadyFile -Encoding utf8

$results = New-Object System.Collections.Generic.List[object]

function Read-Line([System.IO.StreamReader]$Reader) {
    return $Reader.ReadLine()
}

function Get-ClientPid([System.IO.Pipes.NamedPipeServerStream]$Server) {
    [uint32]$clientPid = 0
    $ok = [PipeNative]::GetNamedPipeClientProcessId($Server.SafePipeHandle.DangerousGetHandle(), [ref]$clientPid)
    if (-not $ok) { throw "GetNamedPipeClientProcessId failed: $([Runtime.InteropServices.Marshal]::GetLastWin32Error())" }
    return [int]$clientPid
}

function Get-ProcessIdentity([int]$ClientPid) {
    $proc = Get-CimInstance Win32_Process -Filter "ProcessId=$ClientPid"
    $startUtc = $null
    $h = [PipeNative]::OpenProcess(0x1000, $false, [uint32]$ClientPid)
    if ($h -ne [IntPtr]::Zero) {
        [long]$creation = 0; [long]$exit = 0; [long]$kernel = 0; [long]$user = 0
        if ([PipeNative]::GetProcessTimes($h, [ref]$creation, [ref]$exit, [ref]$kernel, [ref]$user)) {
            $startUtc = [DateTime]::FromFileTimeUtc($creation)
        }
        [void][PipeNative]::CloseHandle($h)
    }
    [pscustomobject]@{
        pid = $ClientPid
        executablePath = $proc.ExecutablePath
        commandLine = $proc.CommandLine
        wmiCreationDate = if ($proc) { $proc.CreationDate.ToString('o') } else { $null }
        processTimesStartUtc = if ($startUtc) { $startUtc.ToString('o') } else { $null }
        alive = [bool]$proc
    }
}

for ($i = 0; $i -lt 3; $i++) {
    $record = [ordered]@{ index = $i; connected = $false }
    try {
        $wait = $server.WaitForConnectionAsync()
        if (-not $wait.Wait(15000)) { $record.error = 'WaitForConnection timeout'; $results.Add($record); break }
        $record.connected = $true
        $reader = New-Object System.IO.StreamReader($server, [Text.Encoding]::UTF8, $false, 4096, $true)
        $writer = New-Object System.IO.StreamWriter($server, (New-Object Text.UTF8Encoding($false)), 4096, $true)
        $writer.AutoFlush = $true
        $line = Read-Line $reader
        $record.helloRaw = $line
        $hello = $line | ConvertFrom-Json
        $record.type = $hello.type
        $record.helloPid = $hello.pid
        $clientPid = Get-ClientPid $server
        $record.kernelPid = $clientPid
        $record.pidMatch = ($clientPid -eq [int]$hello.pid)
        $record.identity = Get-ProcessIdentity $clientPid
        $record.nonce = $hello.nonce
        $record.nonceMatch = ($hello.nonce -eq $Nonce)

        if ($hello.type -eq 'hello') {
            $writer.WriteLine(([pscustomobject]@{
                type = 'hello-ack'
                serverPid = $PID
                kernelPid = $clientPid
                pidMatch = $record.pidMatch
                nonce = $hello.nonce
                startUtc = $record.identity.processTimesStartUtc
                exe = $record.identity.executablePath
            } | ConvertTo-Json -Compress))
            $echoLine = Read-Line $reader
            $record.echoRaw = $echoLine
            $echo = $echoLine | ConvertFrom-Json
            $writer.WriteLine(([pscustomobject]@{ type = 'echo-ack'; payload = $echo.payload } | ConvertTo-Json -Compress))
            $record.isConnectedBeforeEof = $server.IsConnected
            $eof = Read-Line $reader
            $record.eofLine = $eof
            $record.eofObserved = ($null -eq $eof)
            $record.isConnectedAfterEof = $server.IsConnected
        }
        elseif ($hello.type -eq 'idle') {
            $writer.WriteLine(([pscustomobject]@{ type = 'idle-ack'; serverPid = $PID; kernelPid = $clientPid } | ConvertTo-Json -Compress))
            $buf = New-Object byte[] 256
            $cts = New-Object System.Threading.CancellationTokenSource
            $cts.CancelAfter(800)
            $sw = [Diagnostics.Stopwatch]::StartNew()
            try {
                $task = $server.ReadAsync($buf, 0, $buf.Length, $cts.Token)
                $completed = $task.Wait(3000)
                $sw.Stop()
                $record.cancelElapsedMs = $sw.ElapsedMilliseconds
                if (-not $completed) {
                    $record.cancelObserved = $false
                    $record.cancelNote = 'ReadAsync still pending after 3000ms'
                } else {
                    $record.cancelObserved = $false
                    $record.cancelNote = "ReadAsync completed with $($task.Result) bytes"
                }
            }
            catch [System.OperationCanceledException] {
                $sw.Stop()
                $record.cancelObserved = $true
                $record.cancelElapsedMs = $sw.ElapsedMilliseconds
                $record.cancelNote = 'OperationCanceledException'
            }
            catch {
                $sw.Stop()
                $record.cancelObserved = $false
                $record.cancelElapsedMs = $sw.ElapsedMilliseconds
                $record.cancelNote = $_.Exception.GetType().FullName + ': ' + $_.Exception.Message
            }
            try {
                $writer.WriteLine(([pscustomobject]@{ type = 'cancel-result'; cancelled = $record.cancelObserved } | ConvertTo-Json -Compress))
            } catch { $record.cancelWriteError = $_.Exception.Message }
        }
        elseif ($hello.type -eq 'wait-close') {
            $writer.WriteLine(([pscustomobject]@{ type = 'close-ack'; serverPid = $PID } | ConvertTo-Json -Compress))
            $record.serverClosing = $true
        }
        else {
            $record.error = "unknown type: $($hello.type)"
        }

        if ($hello.type -ne 'wait-close') {
            try { $writer.Dispose() } catch {}
            try { $reader.Dispose() } catch {}
        }
        if ($hello.type -eq 'wait-close') {
            try { $writer.Dispose() } catch {}
            try { $reader.Dispose() } catch {}
            $server.Dispose()
            $record.disposed = $true
            break
        }
        $server.Disconnect()
        $record.disconnected = $true
    }
    catch {
        $record.error = $_.Exception.GetType().FullName + ': ' + $_.Exception.Message
    }
    $results.Add($record)
}

if (-not $server.IsClosed) { try { $server.Dispose() } catch {} }

$results | ConvertTo-Json -Depth 10 | Out-File -LiteralPath $ResultFile -Encoding utf8
