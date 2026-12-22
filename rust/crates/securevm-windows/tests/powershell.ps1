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
        if ($method -notin 'Echo','Pdh','Vmbus','CanaryRule') { Check-Pin "host $method" $body }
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
# The journal in memory. Every file has the identity 'id', and $Fail names the record
# that cannot be written.
Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.IO; using System.Text; using Microsoft.Win32.SafeHandles;
public static class CpdJournal {
  public static List<string> Lines = new List<string>(); public static string Fail = "";
  public static void Append(string path, string root, byte[] line) {
    string s = Encoding.UTF8.GetString(line).TrimEnd();
    if (s == "") { return; }
    if (Fail != "" && s.Contains(Fail)) { throw new IOException("record not written"); }
    Lines.Add(s);
  }
  public static string Identify(SafeFileHandle file) { return "id"; }
}
public static class CpdDirectory {
  public static string FileID(string path) { return "id"; }
  public static bool DeleteOwned(string path, string id) {
    if (Directory.Exists(path)) { Directory.Delete(path); } else { File.Delete(path); }
    return id == "id";
  }
}
public static class CpdDisk {
  public static string Identify(string path) { return File.Exists(path) ? "disk-id" : null; }
  public static bool DeleteOwned(string path, string id) { File.Delete(path); return id == "disk-id"; }
}
public static class CpdHeld { public static string FinalPath(SafeFileHandle file) { return @"\\?\C:\Win11.iso"; } }
public static class CpdIso {
  public static bool Fail;
  public static void Write(object image, Stream f) { f.WriteByte(1); if (Fail) { throw new IOException("disk full"); } }
}
'@
$real = [regex]::Match((Get-Content "$dir/files.ps1" -Raw),"(?s)Add-Type -TypeDefinition @'\s*(.*?)\r?\n'@").Groups[1].Value
Add-Type -TypeDefinition $real.Replace('CpdJournal','CpdJournalReal')
. "$dir/files.ps1"
$data = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString('N'))
$null = [IO.Directory]::CreateDirectory($data)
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
$in = @{id="CashPilotVM-block-in-$token";group='CashPilotVM';owner=$token;journal=$data}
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
$in = @{owner=$token;remotes=@('192.0.2.1/32');action=2;journal=$data}
. "$dir/AddPortACLs.ps1"
if ($doc.rows.Count -ne 2 -or $doc.rows[0].direction -eq $doc.rows[1].direction) { throw 'missing directional ACL identities' }
$in.rows = @($doc.rows[0])
. "$dir/RemovePortACLs.ps1"
if ($deleted.Count -ne 1 -or $deleted[0].SettingData.InstanceID -ne $in.rows[0].id) { throw 'unowned ACL removed' }
'Owner, NAT, firewall create/repair, disk, capture and ACL checks passed'
# An unanswered canary goes by its name, group and description alone.
function Remove-NetFirewallRule { $script:existing = $null }
function Test-Throws($message, [scriptblock]$run) {
    $thrown = $false
    try { . $run } catch { $thrown = $true }
    if (!$thrown) { throw $message }
}
$in = @{id='canary';group='proof';desc="canary $token";port=45000;remote='172.31.250.2/32';program='C:\cp.exe';add=$true}
function New-CanaryRule {
    $script:existing = @{InstanceID='canary';Name='canary';Group='proof';Direction='Inbound';Action='Allow';Description="canary $token";Enabled=$true}
}
New-CanaryRule
$in.add = $false
Test-Throws 'canary without an identity removed' { . "$dir/CanaryRule.ps1" }
$in.identity = '0' * 64
Test-Throws 'changed canary removed' { . "$dir/CanaryRule.ps1" }
$in.identity = Get-FirewallIdentity $existing
. "$dir/CanaryRule.ps1"
if ($existing) { throw 'known canary left' }
. "$dir/CanaryRule.ps1"
New-CanaryRule
$in.identity = $null
$in.unanswered = $true
$existing.Description = 'other'
Test-Throws 'foreign canary removed' { . "$dir/CanaryRule.ps1" }
if (!$existing) { throw 'foreign canary not kept' }
New-CanaryRule
. "$dir/CanaryRule.ps1"
if ($existing) { throw 'unanswered canary left' }
. "$dir/CanaryRule.ps1"
# A search that fails is not a rule that is absent. The old way to ask, which hides
# the failure, must fail this check.
$existing = $null
$fault = $null
function Get-NetFirewallRule {
    [CmdletBinding()] param($Name,$Group)
    if ($script:fault) { Write-Error 'search failed' -Category $script:fault; return }
    if ($script:existing) { $script:existing }
}
function Get-EtwTraceSession { [CmdletBinding()] param($Name) if ($script:fault) { Write-Error 'search failed' -Category $script:fault } }
function Test-SearchFailure($file) {
    $text = Get-Content "$dir/$file.ps1" -Raw
    $hidden = $text.Replace('-ErrorAction Stop','-ErrorAction SilentlyContinue')
    if ($hidden -ceq $text) { throw "$file does not ask for errors" }
    $script:fault = 'ConnectionError'
    Test-Throws "$file hid a failed search" { . ([scriptblock]::Create($text)) }
    . ([scriptblock]::Create($hidden))
    $script:fault = 'ObjectNotFound'
    $script:doc = $null
    . ([scriptblock]::Create($text))
    if (!$script:doc) { throw "$file takes an absent rule for an error" }
    $script:fault = $null
}
New-CanaryRule
Test-SearchFailure 'CanaryRule'
if (!$existing) { throw 'canary removed without a search' }
$existing = $null
function Test-Path { $false }
Test-SearchFailure 'ClearProof'
'A failed search is never an absent rule'
# The undo removes only the key of this run, named or not yet named.
$undo = [regex]::Match((Get-Content "$dir/Vmbus.ps1" -Raw),'(?s)^.*?\r?\n  exit 0\r?\n}').Value.Replace('exit 0','')
$in = @{service=[guid]::NewGuid().ToString();element='proof';remove=$true}
function Test-Path { $null -ne $script:key0 }
function Get-Item {
    param($LiteralPath)
    if (!$LiteralPath.EndsWith($in.service.ToUpperInvariant())) { throw 'wrong key' }
    $script:key0 | Add-Member -PassThru -Force ScriptMethod GetValue { param($n) $this.Element }
}
function Remove-Item { $script:key0 = $null }
foreach ($element in 'proof',$null) {
    $key0 = [pscustomobject]@{Element=$element}
    $doc = $null
    . ([scriptblock]::Create($undo))
    if ($key0 -or !$doc.ok) { throw 'proof key left' }
}
. ([scriptblock]::Create($undo))
if (!$doc.ok) { throw 'missing proof key is an error' }
$key0 = [pscustomobject]@{Element='other'}
Test-Throws 'foreign key removed' { . ([scriptblock]::Create($undo)) }
if (!$key0) { throw 'foreign key not kept' }
'Canary and registration undo checks passed'
# A capture that stopped is reported as stopped, whatever could not be read around it.
$stop = (Get-Content "$dir/PktmonStop.ps1" -Raw).Replace('& $pm stop | Out-Null','Stop-FakeCapture').Replace('[CpdDisk]::Identify($in.etl)','(Get-FakeID)')
if ($stop -notmatch 'Stop-FakeCapture' -or $stop -notmatch 'Get-FakeID') { throw 'PktmonStop has another shape' }
# The script only joins this path, and its call is the fake.
if (!$env:SystemRoot) { $env:SystemRoot = '/' }
function Stop-FakeCapture { $script:stops++; $global:LASTEXITCODE = $script:stopCode }
function Get-FakeID { 'id' }
function Get-EtwTraceSession { @{LocalFilePath=$script:running} }
function Get-NICPackets { if ($script:noCounters) { throw 'no counters' }; @{} }
function Get-WinEvent { throw 'no events' }
$running = 'C:\proof\capture.etl'
$stopCode = 0
foreach ($noCounters in $false,$true) {
    foreach ($known in 'id','') {
        $stops = 0
        $doc = $null
        $in = @{etl=$running;etlId=$known}
        . ([scriptblock]::Create($stop))
        if ($stops -ne 1 -or $doc.problem -notmatch 'no events' -or !$doc.filtered) { throw 'a stopped capture was not reported' }
    }
}
$stops = 0
$in = @{etl=$running;etlId='other'}
Test-Throws 'a replaced trace was accepted' { . ([scriptblock]::Create($stop)) }
$in = @{etl='C:\other\capture.etl';etlId=''}
Test-Throws 'a foreign capture was stopped' { . ([scriptblock]::Create($stop)) }
if ($stops -ne 0) { throw 'a foreign capture was stopped' }
$stopCode = 1
$in = @{etl=$running;etlId='id'}
Test-Throws 'a failed stop was hidden' { . ([scriptblock]::Create($stop)) }
$global:LASTEXITCODE = 0
'Capture stop checks passed'

# Whatever fails after an object was made, its record holds the identity. And an object
# without a record is taken back by the call that made it.
Microsoft.PowerShell.Management\Remove-Item function:Test-Path, function:Get-Item, function:Remove-Item
. "$dir/buildPrelude.ps1"
. "$dir/portACLPrelude.ps1"
function Get-Made($kind) {
    foreach ($line in [CpdJournal]::Lines) { $r = $line | ConvertFrom-Json; if ($r.path -ceq "made\$token\$kind") { $r.id } }
}
function Test-Made($kind, $id, [scriptblock]$run, [scriptblock]$there) {
    [CpdJournal]::Lines.Clear()
    $script:late = $true
    Test-Throws "$kind ignored the late failure" $run
    $script:late = $false
    if (!(. $there)) { throw "$kind did not reach the late failure" }
    if (@(Get-Made $kind)[-1] -cne $id) { throw "$kind has no record after a late failure" }
    $script:live = $null
    [CpdJournal]::Fail = $kind
    Test-Throws "$kind ignored a record that was not written" $run
    [CpdJournal]::Fail = ''
    if (. $there) { throw "$kind stayed without a record" }
}
$live = $null
$isThere = { $null -ne $script:live }
function Get-VMSwitch { if ($script:live) { $script:live } }
function New-VMSwitch { param($Name,$SwitchType,$Notes) $script:live = [pscustomobject]@{Id='switch-1';Name=$Name;Notes=$Notes;SwitchType=$SwitchType}; $script:live }
function Remove-VMSwitch { param($VMSwitch,[switch]$Force) $script:live = $null }
function Get-ManagementPort { if ($script:late) { throw 'no port' }; if ($script:port1) { $script:port1 } }
$in = [pscustomobject]@{switch='CashPilot-VM';switchId='';managementId='';owner=$token;mac='';journal=$data}
Test-Made 'switch' 'switch-1' { . "$dir/EnsureSwitch.ps1" } $isThere

function Get-NetNat { if ($script:live) { $script:live } }
function New-NetNat { param($Name,$InternalIPInterfaceAddressPrefix) $script:live = @{Name=$Name;InstanceID="$Name;0";InternalIPInterfaceAddressPrefix=$InternalIPInterfaceAddressPrefix}; $script:live }
function Remove-NetNat { param($InputObject,[switch]$Confirm) $script:live = $null }
function Write-Doc($o) { if ($script:late) { throw 'no answer' }; $script:doc = $o }
$in = [pscustomobject]@{nat='CashPilot-VM';prefix='172.31.250.0/29';id='';owner=$token;journal=$data}
$live = $null
Test-Made 'nat' 'CashPilot-VM;0' { . "$dir/EnsureNAT.ps1" } $isThere

function Get-NetFirewallRule { if ($script:live) { $script:live } }
function New-NetFirewallRule { param($Name,$Description) $script:live = @{InstanceID='rule';Name=$Name;Description=$Description;Enabled=$true}; $script:live }
function Remove-NetFirewallRule { param($InputObject) $script:live = $null }
function Get-FirewallIdentity { 'rule-1' }
function Get-HostVNIC { @{Name='vEthernet (CashPilot-VM)';ifIndex=7} }
$in = [pscustomobject]@{id='rule';group='CashPilotVM';owner=$token;journal=$data}
$live = $null
Test-Made 'firewall' 'rule-1' { . "$dir/EnsureFirewall.ps1" } $isThere

function Get-HgsGuardian { if ($script:live) { $script:live } }
function New-HgsGuardian { $script:live = @{Name='UntrustedGuardian'}; $script:live }
function Remove-HgsGuardian { $script:live = $null }
function Get-GuardianIdentity { 'guardian-1' }
$live = $null
Test-Made 'guardian' 'guardian-1' { . "$dir/EnsureGuardian.ps1" } $isThere

# The first prefix is complete. The second one fails.
$features = @()
function Get-VMSystemSwitchExtensionPortFeature { @{SettingData=@{InstanceID=[guid]::NewGuid().ToString()}} }
function Get-VMSwitchExtensionPortFeature { $script:features }
function Add-VMSwitchExtensionPortFeature {
    param($VMSwitchExtensionFeature)
    $script:features += $VMSwitchExtensionFeature
    if ($script:late -and $script:features.Count -gt 2) { throw 'the second prefix failed' }
}
function Remove-VMSwitchExtensionPortFeature {
    param($VMSwitchExtensionFeature)
    $gone = @($VMSwitchExtensionFeature | ForEach-Object { $_.SettingData.InstanceID })
    $script:features = @($script:features | Where-Object { $_.SettingData.InstanceID -notin $gone })
}
$in = [pscustomobject]@{vm='vm';owner=$token;adapter='adapter';action=2;remotes=@('192.0.2.1/32','192.0.2.2/32');journal=$data}
[CpdJournal]::Lines.Clear()
$late = $true
Test-Throws 'a failed prefix was ignored' { . "$dir/AddPortACLs.ps1" }
$late = $false
$rows = @(Get-Made 'acl' | ForEach-Object { $_ | ConvertFrom-Json } | ForEach-Object { $_ })
if ($rows.Count -ne 2 -or $features.Count -ne 2) { throw "rows on record: $($rows.Count), rows that stay: $($features.Count)" }
foreach ($f in $features) {
    if (!(Test-PortACL (Export-PortACL $f) ($rows | Where-Object { $_.id -ceq $f.SettingData.InstanceID }))) { throw 'the record is not the row' }
}
$features = @()
[CpdJournal]::Fail = 'acl'
Test-Throws 'rows without a record were accepted' { . "$dir/AddPortACLs.ps1" }
[CpdJournal]::Fail = ''
if ($features.Count) { throw 'rows stayed without a record' }

# The VM and its disk go by the identities this call got, with or without the owner tag.
function Open-CPDDirectory($path,$create,$owner) {
    if ($create) { $null = [IO.Directory]::CreateDirectory($path) }
    [pscustomobject]@{Id='id'} | Add-Member -PassThru ScriptMethod Dispose { }
}
function Test-DiskInUse { $null -ne $script:live }
function Get-VM { if ($script:live) { $script:live } }
function New-VHD { param($Path) [IO.File]::WriteAllText($Path,'disk'); $script:disk = $Path; @{Path=$Path} }
function New-VM { param($Name) $script:live = [pscustomobject]@{Id='vm-1';Name=$Name;Notes=''}; $script:live }
function Set-VM { param($VM,$Notes) if ($Notes) { if ($script:untagged) { throw 'no tag' }; $VM.Notes = $Notes } }
function Stop-VM { }
function Set-VMProcessor { if ($script:late) { throw 'late' } }
function Get-VMNetworkAdapter { @{Id='x\adapter-1';SwitchName=''} }
function Remove-VM { if ($script:stuck) { throw 'VM in use' }; $script:live = $null }
[IO.File]::WriteAllText("$data/Win11.iso",'iso')
$in = [pscustomobject]@{vm='CashPilot-VM';owner=$token;dataDir=$data;iso="$data/Win11.iso";diskBytes=1;memory=1;procCount=1;procMax=1;procWeight=1}
$create = { . "$dir/CreateVM.ps1" }
foreach ($case in 'late','untagged') {
    $live = $null
    Set-Variable $case $true
    Test-Throws "$case failure ignored" $create
    Set-Variable $case $false
    if ($live -or [IO.File]::Exists($disk)) { throw "a VM or disk stayed after the $case failure" }
}
[CpdJournal]::Lines.Clear()
$late = $stuck = $true
Test-Throws 'late failure ignored' $create
$late = $stuck = $false
$made = Get-Made 'vm' | ConvertFrom-Json
if (!$live -or $made.vmId -cne 'vm-1' -or $made.adapterId -cne 'adapter-1' -or $made.diskId -cne 'disk-id') { throw 'a VM that stays has no record' }
$made = Get-Made 'disk' | ConvertFrom-Json
if ($made.path -cne $disk -or $made.id -cne 'disk-id' -or $made.folderId -cne 'id') { throw 'a disk that stays has no record' }
foreach ($kind in 'disk','vm') {
    $live = $null
    [CpdJournal]::Fail = "\\$kind"
    Test-Throws "$kind without a record accepted" $create
    [CpdJournal]::Fail = ''
    if ($live -or [IO.File]::Exists($disk)) { throw "a $kind stayed without a record" }
}
'Objects are on record before a later step can fail'

# A file has its record before its content, and a part of a file does not stay.
$journal = Open-CPDFileJournal $data
[CpdJournal]::Fail = '"id":"id"'
Test-Throws 'new file without a record' { Write-CPDNewFile $journal 'new' ([byte[]](1,2)) }
Test-Throws 'copy without a record' { Copy-CPDFile $journal 'copy' "$data/Win11.iso" }
[CpdJournal]::Fail = ''
if ((Test-Path "$data/new") -or (Test-Path "$data/copy")) { throw 'a file stayed without a record' }
$fill = { param($f) $f.WriteByte(1); if ([CpdJournal]::Lines[-1] -cnotmatch '"path":"part","id":"id"') { throw 'content before the record' }; throw 'disk full' }
try { New-CPDFile $journal 'part' $fill; throw 'failed write ignored' } catch { if ("$_" -cne 'disk full') { throw } }
if (Test-Path "$data/part") { throw 'a part of a file stayed' }
if ((Write-CPDNewFile $journal 'new' ([byte[]](1,2))) -cne 'id' -or [IO.File]::ReadAllBytes("$data/new").Length -ne 2) { throw 'new file' }
if ((Copy-CPDFile $journal 'copy' "$data/Win11.iso") -cne 'id' -or [IO.File]::ReadAllText("$data/copy") -cne 'iso') { throw 'copied file' }
# answer.iso has its name only when it is complete.
function New-Object {
    $root = [pscustomobject]@{} | Add-Member -PassThru ScriptMethod AddTree { }
    [pscustomobject]@{FileSystemsToCreate=0;VolumeName='';Root=$root} | Add-Member -PassThru ScriptMethod CreateResultImage { @{ImageStream='image'} }
}
$in = [pscustomobject]@{path="$data/answer.iso";xml='AAAA'}
[CpdIso]::Fail = $true
Test-Throws 'failed ISO write ignored' { . "$dir/WriteAnswerISO.ps1" }
[CpdIso]::Fail = $false
if (@(Get-ChildItem $data -Force -Filter '*answer*' | Where-Object { !$_.PSIsContainer }).Count) { throw 'a part of the ISO stayed' }
. "$dir/WriteAnswerISO.ps1"
if ([IO.File]::ReadAllBytes("$data/answer.iso").Length -ne 1 -or !([CpdJournal]::Lines -match '"path":"answer.iso","id":"id"')) { throw 'answer.iso is not on record' }
Microsoft.PowerShell.Management\Remove-Item function:New-Object
[IO.Directory]::Delete($data,$true)
'Files are on record before their content'

# A switch that was never finished has no other values on record. A finished one keeps
# them, and any difference keeps the switch.
$port1 = [pscustomobject]@{Id='port-1';MacAddress='00155DAABBCC'}
function Find-ManagementAdapter { if ($script:adapter) { $script:adapter } }
function Get-HostVNIC { $script:adapter }
function Get-HostBindings { @{ComponentID='ms_tcpip';Enabled=$true} }
function Get-NetIPInterface { @{Dhcp='Enabled'} }
function Get-NetNeighbor { }
function Get-NetIPAddress { @{IPAddress=$script:address;PrefixLength=16;SuffixOrigin='Link'} }
function Get-VMNetworkAdapter { }
$remove = [scriptblock]::Create((Get-Content "$dir/RemoveSwitch.ps1" -Raw).Replace('exit 0','return'))
function Test-Switch($mac, $address, $adapter) {
    $script:live = [pscustomobject]@{Id='switch-1';Notes=$note;SwitchType='Internal'}
    $script:address = $address
    $script:adapter = $adapter
    $script:in = [pscustomobject]@{switchId='switch-1';owner=$token;managementId=$(if ($mac) { 'port-1' });mac=$mac;gateway='172.31.250.1';prefixLen=29}
    . $remove
    $null -eq $script:live
}
$adapter1 = @{ifIndex=7;MacAddress='00155DAABBCC';Name='v'}
if (!(Test-Switch '' '169.254.1.2' $adapter1) -or !(Test-Switch '' '' $null)) { throw 'an unfinished switch was kept' }
if (Test-Switch '' '192.0.2.9' $adapter1) { throw 'a switch with an address of its user was removed' }
if (Test-Switch '00155DAABBCC' '169.254.1.2' $adapter1) { throw 'a changed switch was removed' }

$services = @([pscustomobject]@{Id='x\A';On=$false})
function Get-VMIntegrationService { $services }
function Enable-VMIntegrationService { param($VMIntegrationService) $VMIntegrationService.On = $true }
function Get-OwnedVM { 'vm' }
$in = [pscustomobject]@{want=[pscustomobject]@{A=$true;B=$true}}
Test-Throws 'a missing service was skipped' { . "$dir/SetIntegration.ps1" }
if ($services[0].On) { throw 'a service changed although another one is missing' }
$in = [pscustomobject]@{want=[pscustomobject]@{A=$true}}
. "$dir/SetIntegration.ps1"
if (!$services[0].On) { throw 'the service did not change' }

# Each search of the inventory that fails is an error, and so is one of a removal.
$live = $null
$fault = $null
function Search($name) { if ($script:fault -and $script:faulty -ceq $name) { Write-Error 'search failed' -Category $script:fault } }
function Get-NetFirewallRule { [CmdletBinding()] param($Group) Search 'rule' }
function Get-ScheduledTask { [CmdletBinding()] param($TaskPath,$TaskName) Search 'task' }
function Get-HgsGuardian { [CmdletBinding()] param($Name) Search 'guardian' }
function Get-VMHost { @{EnableEnhancedSessionMode=$false} }
function Test-Path { $false }
function Get-ItemProperty { @{CurrentBuild='1';UBR='2'} }
function Get-CimInstance { @{TotalPhysicalMemory=1;FreePhysicalMemory=1} }
$in = [pscustomobject]@{vm='v';switch='s';group='g';taskPath='\';taskName='t';owner=$token}
foreach ($faulty in 'rule','task','guardian') { Test-SearchFailure 'Inventory' }
$faulty = 'rule'
Test-SearchFailure 'RemoveFirewall'
$faulty = 'task'
Test-SearchFailure 'UnregisterGuardTask'
$faulty = 'guardian'
Test-SearchFailure 'RemoveGuardian'
'Unfinished switch, missing service and failed search checks passed'
