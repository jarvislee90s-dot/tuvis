[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Stop'

$procs = Get-CimInstance Win32_Process | Where-Object {
    $_.Name -match 'DeepSeek|dsh' -or ($_.CommandLine -and $_.CommandLine -match 'dsh')
}

$rows = foreach ($p in $procs) {
    [pscustomobject]@{
        PID         = $p.ProcessId
        PPID        = $p.ParentProcessId
        Name        = $p.Name
        Created     = $p.CreationDate.ToString('yyyy-MM-dd HH:mm:ss')
        Exe         = $p.ExecutablePath
        CmdLine     = $p.CommandLine
    }
}
$rows | Sort-Object PID | Format-List

Write-Output '=== LISTENERS (all loopback) ==='
$listen = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue |
    Where-Object { $_.LocalAddress -in @('127.0.0.1', '::1', '0.0.0.0', '::') }
$listen | Sort-Object LocalPort | Select-Object LocalAddress, LocalPort, OwningProcess, State | Format-Table -AutoSize

Write-Output '=== OWNER OF EACH LISTENER (DSH only) ==='
$owners = @(
    foreach ($l in $listen) {
        $owner = $procs | Where-Object { $_.ProcessId -eq $l.OwningProcess }
        if ($owner) {
            [pscustomobject]@{
                Port = $l.LocalPort
                Addr = $l.LocalAddress
                PID  = $l.OwningProcess
                Name = $owner.Name
                Exe  = $owner.ExecutablePath
            }
        }
    }
)
$owners | Format-Table -AutoSize

Write-Output '=== INSTALL DIR / VERSION ==='
$exeCandidates = $procs | ForEach-Object { $_.ExecutablePath } | Where-Object { $_ } | Sort-Object -Unique
foreach ($exe in $exeCandidates) {
    if (Test-Path -LiteralPath $exe) {
        $vi = (Get-Item -LiteralPath $exe).VersionInfo
        [pscustomobject]@{
            Exe             = $exe
            FileVersion     = $vi.FileVersion
            ProductVersion  = $vi.ProductVersion
            CompanyName     = $vi.CompanyName
            FileDescription = $vi.FileDescription
        } | Format-List
    }
}
