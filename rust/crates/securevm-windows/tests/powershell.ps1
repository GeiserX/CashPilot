# Parse the actual assembled scripts, then exercise their providers in memory.
$ErrorActionPreference = 'Stop'
$src = Join-Path $PSScriptRoot '../src'
$dir = Join-Path $src 'scripts'
function Check-Syntax($name, $body) {
    $parseErrors = $null
    $null = [Management.Automation.Language.Parser]::ParseInput($body, [ref]$null, [ref]$parseErrors)
    if ($parseErrors) { throw "$name $parseErrors" }
}
$files = @(Get-ChildItem $dir -Filter '*.ps1')
foreach ($f in $files) { Check-Syntax $f.Name (Get-Content $f.FullName -Raw) }
# Every script shared with the production proof is pinned. A pin changes only with its script.
$expected = @{}
foreach ($line in (Get-Content "$PSScriptRoot/fixtures/script-pins.txt")) {
    $hash,$name = $line -split '  ',2
    $expected[$name] = $hash
}
$seen = @{}
function Check-Pin($name,$body) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { $hash = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($body.Replace("`r`n","`n")))).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
    if ($hash -cne $expected[$name]) { throw "pinned script changed: $name" }
    $seen[$name] = $true
}
$guests = @{FirstSession='first-session';GuestPing='ping';GuestDNS='probe-dns';GuestEgress='probe-egress';GuestHVSock='probe-hvsock';GuestNeighbor='probe-neighbor';GuestTCP='probe-tcp'}
foreach ($file in $guests.Keys) {
    Check-Pin ("guest " + $guests[$file]) (Get-Content "$dir/$file.ps1" -Raw)
}
$count = 0
foreach ($file in 'host.rs','runner.rs','capture.rs') {
    $source = Get-Content (Join-Path $src $file) -Raw
    foreach ($call in [regex]::Matches($source, 'script!\(([^)]*)\)')) {
        $body = Get-Content "$dir/hvPrelude.ps1" -Raw
        foreach ($name in [regex]::Matches($call.Value, '"(\w+)"')) {
            $body += Get-Content (Join-Path $dir ($name.Groups[1].Value + '.ps1')) -Raw
        }
        Check-Syntax $call.Value $body
        $method = $name.Groups[1].Value
        if ($expected.ContainsKey("host Prober.$method")) { $method = "Prober.$method" }
        if ($method -notin 'Echo','Pdh','Vmbus') { Check-Pin "host $method" $body }
        $count++
    }
}
if ($seen.Count -ne $expected.Count) { throw 'unverified Go scripts' }
"Matched $($seen.Count) pinned Go script digests"
if ($count -lt 32) { throw 'missing script bodies' }
"Parsed $($files.Count) sources and $count assembled scripts"
foreach ($name in 'Pdh','Vmbus','GuestHVSock') {
    $source = Get-Content "$dir/$name.ps1" -Raw
    $cs = [regex]::Match($source,"(?s)Add-Type -TypeDefinition @'\s*(.*?)\r?\n'@")
    if (!$cs.Success) { throw "missing $name definition" }
    Add-Type -TypeDefinition $cs.Groups[1].Value
}
'Compiled counter and host/guest socket helpers'
$env:CPD_HV_ARG = 'e30='
. "$dir/hvPrelude.ps1"
. "$dir/firewallIdentityPS.ps1"
. "$dir/natOwnershipPrelude.ps1"
$nat = @{Name='CashPilot-VM';InstanceID='CashPilot-VM;0';InternalIPInterfaceAddressPrefix='172.31.250.0/29'}
$record = @{nat=$nat.Name;id=$nat.InstanceID;prefix=$nat.InternalIPInterfaceAddressPrefix}
if (!(Test-RecordedNAT $nat $record)) { throw 'matching NAT was rejected' }
$record.id = $record.id.ToLowerInvariant()
if (Test-RecordedNAT $nat $record) { throw 'NAT identity must match exactly' }
$token = [guid]::NewGuid().ToString('N')
$note = "CashPilot Secure VM. cashpilot-owner=$token"
if ((Get-Owner $note) -cne $token -or (Get-Owner "cashpilot-owner:$token") -or (Get-Owner "$note bad")) {
    throw 'owner extraction failed'
}
function Write-Doc($o) { $script:doc = $o }
function Get-HostVNIC { @{Name='vEthernet (CashPilot-VM)'} }
function Get-NetFirewallRule { if ($script:existing) { $script:existing } }
function New-NetFirewallRule {
    param($Name,$Group,$Direction,$Action,$Description)
    $script:existing = @{InstanceID='provider';Name=$Name;Group=$Group;Direction=$Direction;Action=$Action;Description=$Description;Enabled=$true}
    $script:existing
}
function Get-NetFirewallAddressFilter { @{LocalAddress='Any';RemoteAddress='Any'} }
function Get-NetFirewallPortFilter { @{Protocol='Any';LocalPort=$script:port;RemotePort='Any'} }
function Get-NetFirewallInterfaceFilter { @{InterfaceAlias='vEthernet (CashPilot-VM)'} }
function Get-NetFirewallApplicationFilter { @{Program='Any'} }
function Get-NetFirewallServiceFilter { @{Service='Any'} }
function Get-NetFirewallInterfaceTypeFilter { @{InterfaceType='Any'} }
function Get-NetFirewallSecurityFilter { @{Authentication='NotRequired'} }
$existing = $null
$port = 'Any'
$in = @{id="CashPilotVM-block-in-$token";group='CashPilotVM';owner=$token}
. "$dir/EnsureFirewall.ps1"
if ($doc.identity -cnotmatch '^[0-9a-f]{64}$') { throw 'invalid firewall digest' }
$in.identity = $doc.identity
. "$dir/EnsureFirewall.ps1"
if ($doc.identity -cne $in.identity) { throw 'repair changed identity' }
$port = '443'
if ((Get-FirewallIdentity $existing) -ceq $in.identity) { throw 'changed filter was missed' }
function Get-EtwTraceSession { @{LocalFilePath='proof/capture.etl'} }
function Test-Path { $false }
$existing = $null
. "$dir/ClearProof.ps1"
if (!$doc.unverifiedCapture -or $doc.left.Count -ne 1) { throw 'capture not retained' }
function Test-Path { $true }
$in = @{disk=@{path='busy.vhdx';folderId=''}}
. "$dir/RemoveVM.ps1"
if ($doc.left[0] -cne 'busy.vhdx') { throw 'disk not retained' }
. "$dir/portACLPrelude.ps1"
function Get-RecordedVMAdapter { 'adapter' }
function Get-VMSystemSwitchExtensionPortFeature { @{SettingData=@{InstanceID=[guid]::NewGuid().ToString()}} }
function Add-VMSwitchExtensionPortFeature { param($VMSwitchExtensionFeature) $script:features = $VMSwitchExtensionFeature }
function Get-VMSwitchExtensionPortFeature { $script:features }
function Remove-VMSwitchExtensionPortFeature { param($VMSwitchExtensionFeature) $script:deleted = $VMSwitchExtensionFeature }
$in = @{owner=$token;remotes=@('192.0.2.1/32');action=2}
. "$dir/AddPortACLs.ps1"
if ($doc.rows.Count -ne 2 -or $doc.rows[0].direction -eq $doc.rows[1].direction) { throw 'missing directional ACL identities' }
$in.rows = @($doc.rows[0])
. "$dir/RemovePortACLs.ps1"
if ($deleted.Count -ne 1 -or $deleted[0].SettingData.InstanceID -ne $in.rows[0].id) { throw 'unowned ACL removed' }
'Owner, NAT, firewall create/repair, disk, capture and ACL checks passed'
