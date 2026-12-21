$a = Get-RecordedVMAdapter $in.vm $in.owner $in.adapter $true
$out = @()
foreach ($remote in @($in.remotes)) {
  $ip, $bits = $remote.Split('/')
  $type = if ($ip.Contains(':')) { 3 } else { 2 }
  $names = @()
  $features = @(foreach ($direction in @(1, 2)) {
    $f = Get-VMSystemSwitchExtensionPortFeature -FeatureId $aclFeature
    $s = $f.SettingData
    if (-not $s) { throw 'Hyper-V did not return the port ACL feature.' }
    $s.Name = $in.owner + [guid]::NewGuid().ToString('N')
    $names += $s.Name
    $s.Action = [byte]$in.action
    $s.Direction = [byte]$direction
    $s.Applicability = [byte]2
    $s.AclType = [byte]$type
    $s.RemoteAddress = $ip
    $s.RemoteAddressPrefixLength = [byte]$bits
    $f
  })
  Add-VMSwitchExtensionPortFeature -VMNetworkAdapter $a -VMSwitchExtensionFeature $features | Out-Null
  $added = @(Get-PortACLs $a | Where-Object { $names -ccontains [string]$_.SettingData.Name })
  if ($added.Count -ne 2) { throw 'Hyper-V did not return both new ACL identities.' }
  $out += @($added | ForEach-Object { Export-PortACL $_ })
}
Write-Doc ([ordered]@{ rows = $out })
