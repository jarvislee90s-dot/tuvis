param([string]$OutFile)
$ErrorActionPreference='Continue'
$me = [Security.Principal.WindowsIdentity]::GetCurrent()
$mySid = $me.User.Value
$myGroups = @{}
foreach($g in $me.Groups){ $myGroups[$g.Value] = $true }
$wellKnown = @{
 'S-1-5-18'='SYSTEM'; 'S-1-5-19'='LOCAL_SERVICE'; 'S-1-5-20'='NETWORK_SERVICE';
 'S-1-5-32-544'='<USER>istrators'; 'S-1-5-32-545'='Users'; 'S-1-5-32-546'='Guests';
 'S-1-5-11'='Authenticated Users'; 'S-1-1-0'='Everyone'; 'S-1-3-4'='OWNER RIGHTS';
 'S-1-3-0'='CREATOR OWNER'; 'S-1-5-90-0'='Window Manager'; 'S-1-2-0'='INTERACTIVE';
 'S-1-5-4'='INTERACTIVE'; 'S-1-5-6'='SERVICE'; 'S-1-5-7'='ANONYMOUS'; 'S-1-5-2'='NETWORK'
}
function ToSid($id){
  try { if($id -is [Security.Principal.SecurityIdentifier]){ return $id.Value } ; return ([Security.Principal.NTAccount][string]$id).Translate([Security.Principal.SecurityIdentifier]).Value } catch { return '' }
}
function Classify($id){
  $sid = ToSid $id
  if($sid -eq $mySid){ return 'CURRENT_USER' }
  if($myGroups.ContainsKey($sid)){ if($wellKnown.ContainsKey($sid)){ return 'CURRENT_USER_GROUP:' + $wellKnown[$sid] } else { return 'CURRENT_USER_GROUP:OTHER' } }
  if($wellKnown.ContainsKey($sid)){ return 'WELL_KNOWN:' + $wellKnown[$sid] }
  if($sid -match '^S-1-5-21-'){ return 'OTHER_LOCAL_OR_DOMAIN_SID' }
  if($sid -eq ''){ return 'UNRESOLVED' }
  return 'OTHER_SID:' + ($sid -replace '[0-9]+$','<n>')
}
function AclOf($p){
  if(-not (Test-Path -LiteralPath $p)){ return [pscustomobject]@{ path=$p; exists=$false } }
  $a = Get-Acl -LiteralPath $p
  $rules = @()
  $otherRead = $false
  foreach($r in $a.Access){
    $cls = Classify $r.IdentityReference
    $rights = [string]$r.FileSystemRights
    $isRead = ($rights -match 'Read')
    if($isRead -and $cls -notlike 'CURRENT_USER*' -and $cls -ne 'WELL_KNOWN:SYSTEM' -and $cls -ne 'WELL_KNOWN:<USER>istrators' -and $cls -ne 'WELL_KNOWN:OWNER RIGHTS' -and $cls -ne 'WELL_KNOWN:CREATOR OWNER'){ $otherRead = $true }
    $rules += [pscustomobject]@{ class=$cls; type=[string]$r.AccessControlType; rights=$rights; inherited=$r.IsInherited; inheritance=[string]$r.InheritanceFlags; propagation=[string]$r.PropagationFlags }
  }
  return [pscustomobject]@{ path=$p; exists=$true; ownerClass=(Classify $a.Owner); daclProtected=$a.AreAccessRulesProtected; otherPrincipalCanRead=$otherRead; rules=$rules }
}
$paths = @(
  'E:\LLMproject\oc-probe-20261030T0126\xdg-state\opencode\service.json',
  'E:\LLMproject\oc-probe-20261030T0126\xdg-config\opencode\service.json',
  (Join-Path $env:USERPROFILE '.local\state\opencode\service.json'),
  (Join-Path $env:USERPROFILE '.local\state\opencode'),
  (Join-Path $env:USERPROFILE '.local\share\opencode'),
  (Join-Path $env:USERPROFILE '.config\opencode'),
  $env:USERPROFILE
)
$out=@(); foreach($p in $paths){ $out += AclOf $p }
$out | ConvertTo-Json -Depth 6 | Out-File -FilePath $OutFile -Encoding utf8
foreach($e in $out){ if($e.exists){ Write-Output ('=== ' + $e.path); Write-Output ('owner=' + $e.ownerClass + ' daclProtected=' + $e.daclProtected + ' otherPrincipalCanRead=' + $e.otherPrincipalCanRead); foreach($r in $e.rules){ Write-Output ('  ' + $r.type + ' ' + $r.class + ' ' + $r.rights + ' inherited=' + $r.inherited + ' inh=' + $r.inheritance) } } else { Write-Output ('=== ' + $e.path + ' MISSING') } }
