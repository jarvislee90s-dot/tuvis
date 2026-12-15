param([string]$OutFile)
$ErrorActionPreference='Continue'
function Sanitize($id){
  $s = [string]$id
  if($s -match '^S-1-5-21-'){ return '<SID>' }
  switch($s){
    'NT AUTHORITY\SYSTEM' { return 'NT AUTHORITY\SYSTEM' }
    'NT AUTHORITY\LOCAL SERVICE' { return 'NT AUTHORITY\LOCAL SERVICE' }
    'NT AUTHORITY\NETWORK SERVICE' { return 'NT AUTHORITY\NETWORK SERVICE' }
    'NT AUTHORITY\Authenticated Users' { return 'NT AUTHORITY\Authenticated Users' }
    'BUILTIN\<USER>istrators' { return 'BUILTIN\<USER>istrators' }
    'BUILTIN\Users' { return 'BUILTIN\Users' }
    'Everyone' { return 'Everyone' }
    'CREATOR OWNER' { return 'CREATOR OWNER' }
    default { return '<LOCAL_OR_DOMAIN_PRINCIPAL>' }
  }
}
function SanitizeSddl($s){
  $x = [string]$s
  $x = [regex]::Replace($x,'S-1-5-21-[0-9-]+','<SID>')
  return $x
}
function AclOf($p){
  if(-not (Test-Path -LiteralPath $p)){ return [pscustomobject]@{ path=$p; exists=$false } }
  $a = Get-Acl -LiteralPath $p
  $rules = @()
  foreach($r in $a.Access){ $rules += [pscustomobject]@{ identity=(Sanitize $r.IdentityReference); type=[string]$r.AccessControlType; rights=[string]$r.FileSystemRights; inherited=$r.IsInherited; inheritance=[string]$r.InheritanceFlags; propagation=[string]$r.PropagationFlags } }
  return [pscustomobject]@{ path=$p; exists=$true; owner=(Sanitize $a.Owner); group=(Sanitize $a.Group); daclProtected=$a.AreAccessRulesProtected; sddl=(SanitizeSddl $a.Sddl); rules=$rules }
}
$paths = @(
  'E:\LLMproject\oc-probe-20261030T0126\xdg-state\opencode\service.json',
  'E:\LLMproject\oc-probe-20261030T0126\xdg-config\opencode\service.json',
  'E:\LLMproject\oc-probe-20261030T0126\xdg-state\opencode',
  'E:\LLMproject\oc-probe-20261030T0126\xdg-config\opencode',
  'E:\LLMproject\oc-probe-20261030T0126',
  (Join-Path $env:USERPROFILE '.local\state\opencode'),
  (Join-Path $env:USERPROFILE '.local\state\opencode\service.json'),
  (Join-Path $env:USERPROFILE '.config\opencode'),
  (Join-Path $env:USERPROFILE '.local\share\opencode'),
  $env:USERPROFILE
)
$out = @(); foreach($p in $paths){ $out += AclOf $p }
$out | ConvertTo-Json -Depth 6 | Out-File -FilePath $OutFile -Encoding utf8
$out | ForEach-Object { if($_.exists){ Write-Output ('=== ' + $_.path); Write-Output ('owner=' + $_.owner + ' group=' + $_.group + ' daclProtected=' + $_.daclProtected); foreach($r in $_.rules){ Write-Output ('  ' + $r.type + ' ' + $r.identity + ' ' + $r.rights + ' inherited=' + $r.inherited + ' inh=' + $r.inheritance) } } else { Write-Output ('=== ' + $_.path + ' MISSING') } }
