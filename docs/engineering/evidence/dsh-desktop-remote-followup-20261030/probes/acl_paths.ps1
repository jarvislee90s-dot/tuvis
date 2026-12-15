[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ErrorActionPreference = 'Continue'

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$paths = @(
    (Join-Path $env:USERPROFILE '.tuvis'),
    (Join-Path $env:USERPROFILE '.tuvis\tuvis.db'),
    (Join-Path $env:USERPROFILE '.tuvis\events'),
    (Join-Path $env:USERPROFILE '.dsh'),
    (Join-Path $env:USERPROFILE '.dsh\profiles\desktop'),
    (Join-Path $env:USERPROFILE '.dsh\.credentials.yaml'),
    'E:\LLMproject\dsh-followup-20261030',
    'E:\LLMproject\dsh-followup-20261030\影子 Home 空格',
    'E:\LLMproject\dsh-followup-20261030\影子 Home 空格\profiles\tuvisprobe'
)

$report = [ordered]@{
    user = $identity.Name
    userSid = $identity.User.Value
    computer = $env:COMPUTERNAME
    env = [ordered]@{
        TUVIS_HOME = $env:TUVIS_HOME
        DSH_HOME = $env:DSH_HOME
        DSH_AGENTS_HOME = $env:DSH_AGENTS_HOME
    }
    paths = @()
}

foreach ($p in $paths) {
    if (-not (Test-Path -LiteralPath $p)) {
        $report.paths += [pscustomobject]@{ path = $p; exists = $false }
        continue
    }
    $acl = Get-Acl -LiteralPath $p
    $rules = @($acl.Access | ForEach-Object {
        [pscustomobject]@{
            identity = $_.IdentityReference.Value
            type = $_.AccessControlType.ToString()
            rights = $_.FileSystemRights.ToString()
            inherited = $_.IsInherited
            propagation = $_.PropagationFlags.ToString()
        }
    })
    $report.paths += [pscustomobject]@{
        path = $p
        exists = $true
        owner = $acl.Owner
        group = $acl.Group
        sddl = $acl.Sddl
        rules = $rules
    }
}

$report | ConvertTo-Json -Depth 8
