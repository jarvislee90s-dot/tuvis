param(
    [Parameter(Mandatory=$true)][string]$Root,
    [Parameter(Mandatory=$true)][string]$Out
)
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Stop'

function File-Record([string]$Base, [string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force
    $hash = $null
    if (-not $item.PSIsContainer -and $item.Length -le 10485760) {
        try { $hash = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash } catch { $hash = "ERR:$($_.Exception.Message)" }
    }
    [pscustomobject]@{
        Path     = $Path.Substring($Base.Length).TrimStart('\')
        Type     = if ($item.PSIsContainer) { 'dir' } else { 'file' }
        Length   = if ($item.PSIsContainer) { $null } else { $item.Length }
        Modified = $item.LastWriteTimeUtc.ToString('o')
        LinkType = $item.LinkType
        Target   = if ($item.Target) { @($item.Target) -join ';' } else { $null }
        SHA256   = $hash
    }
}

$records = New-Object System.Collections.Generic.List[object]

if (Test-Path -LiteralPath $Root) {
    $rootItem = Get-Item -LiteralPath $Root -Force
    $records.Add((File-Record $Root $Root))

    $selected = @('package.json','pnpm-lock.yaml','cordis.patch.yml','pnpm-workspace.yaml','compatibility.json','.npmrc')
    foreach ($name in $selected) {
        $p = Join-Path $Root $name
        if (Test-Path -LiteralPath $p) { $records.Add((File-Record $Root $p)) }
    }

    $nm = Join-Path $Root 'node_modules'
    if (Test-Path -LiteralPath $nm) {
        $records.Add((File-Record $Root $nm))
        Get-ChildItem -LiteralPath $nm -Force | ForEach-Object {
            $records.Add((File-Record $Root $_.FullName))
        }
        $pkgJson = Join-Path $nm 'dsh-tuvis-probe-bundle\package.json'
        if (Test-Path -LiteralPath $pkgJson) { $records.Add((File-Record $Root $pkgJson)) }
        $modulesYaml = Join-Path $nm '.modules.yaml'
        if (Test-Path -LiteralPath $modulesYaml) { $records.Add((File-Record $Root $modulesYaml)) }
    }

    $pm = Join-Path $Root '.plugin-manager'
    if (Test-Path -LiteralPath $pm) {
        Get-ChildItem -LiteralPath $pm -Recurse -Force | ForEach-Object {
            $records.Add((File-Record $Root $_.FullName))
        }
    }

    # Remaining top-level entries not covered above (profiles package, lock files, etc.)
    Get-ChildItem -LiteralPath $Root -Force | Where-Object {
        $_.Name -notin @('package.json','pnpm-lock.yaml','cordis.patch.yml','pnpm-workspace.yaml','compatibility.json','.npmrc','node_modules','.plugin-manager')
    } | ForEach-Object {
        $records.Add((File-Record $Root $_.FullName))
    }
}

$records | ConvertTo-Json -Depth 6 | Out-File -LiteralPath $Out -Encoding utf8
Write-Output "snapshot $Root -> $Out ($($records.Count) records)"
