$sw = @(Get-VMSwitch | Where-Object { $_.Id.ToString() -eq $in.switchId })
if ($sw.Count -eq 0) { Write-Doc @{ kept = '' }; exit 0 }
$sw = Get-OwnedSwitch $in.switchId $in.owner
if (@(Get-VMNetworkAdapter -All | Where-Object { (-not $_.IsManagementOs) -and ($_.SwitchId -eq $sw.Id) }).Count -gt 0) {
  Write-Doc @{ kept = 'a VM still has an adapter on it' }; exit 0
}
# A switch that Setup made and never finished has only its own ID on record. Its host
# adapter may be missing or still have the settings Windows gives a new one.
$unfinished = -not $in.mac
$ports = @(Get-ManagementPort $sw)
if ($ports.Count -gt 1 -or (-not $unfinished -and ($ports.Count -ne 1 -or -not $in.managementId -or [string]$ports[0].Id -ne $in.managementId))) {
  Write-Doc @{ kept = 'the management port inventory differs from Setup' }; exit 0
}
if ($unfinished -and ($ports.Count -eq 0 -or @(Find-ManagementAdapter $ports[0]).Count -eq 0)) {
  Remove-VMSwitch -VMSwitch (Get-OwnedSwitch $in.switchId $in.owner) -Force
  Write-Doc @{ kept = '' }; exit 0
}
$managementId = [string]$ports[0].Id
$na = Get-HostVNIC $in.switchId $in.owner $managementId
$idx = [int]$na.ifIndex
$ipif = Get-NetIPInterface -InterfaceIndex $idx -AddressFamily IPv4
if (-not $unfinished -and ((Get-EffectiveManagementMAC $ports[0] $na) -cne $in.mac -or $ipif.Dhcp.ToString() -ne 'Disabled')) {
  Write-Doc @{ kept = 'the recorded management port MAC or DHCP setting changed' }; exit 0
}
$addresses = @(Get-NetIPAddress -InterfaceIndex $idx | Where-Object {
  -not ($_.IPAddress -eq $in.gateway -and [int]$_.PrefixLength -eq [int]$in.prefixLen) -and
  -not (($_.IPAddress -like 'fe80:*' -or ($unfinished -and $_.IPAddress -like '169.254.*')) -and $_.SuffixOrigin.ToString() -eq 'Link')
})
# Windows adds Permanent entries of its own: IPv4 multicast (224.0.0.0/4),
# the limited and the subnet broadcast, and IPv6 multicast.
$neighbors = @(Get-NetNeighbor -InterfaceIndex $idx | Where-Object {
  $ip = [string]$_.IPAddress
  $_.State.ToString() -eq 'Permanent' -and
  -not ($ip -eq $in.guest -and [string]$_.LinkLayerAddress -eq $in.guestMac) -and
  $ip -notmatch '^(22[4-9]|23[0-9])\.' -and
  $ip -ne '255.255.255.255' -and
  -not ($ip -eq $in.broadcast -and [string]$_.LinkLayerAddress -eq 'FF-FF-FF-FF-FF-FF') -and
  $ip -notlike 'ff*'
})
if ($addresses.Count -gt 0 -or $neighbors.Count -gt 0 -or (-not $unfinished -and -not (Test-HostBindings $na $in.bindings))) {
  Write-Doc @{ kept = 'the management port has independent addresses, neighbours or bindings' }; exit 0
}
$null = Get-HostVNIC $in.switchId $in.owner $managementId $idx $in.mac
Remove-VMSwitch -VMSwitch $sw -Force
Write-Doc @{ kept = '' }
