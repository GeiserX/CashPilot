$na = Get-HostVNIC $in.switchId $in.owner $in.managementId ([int]$in.ifIndex)
$have = @(Get-NetNeighbor -InterfaceIndex ([int]$na.ifIndex) -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.IPAddress -eq $in.ip })
if ($have.Count -eq 0) {
  $na = Get-HostVNIC $in.switchId $in.owner $in.managementId ([int]$in.ifIndex)
  New-NetNeighbor -InterfaceIndex ([int]$na.ifIndex) -IPAddress $in.ip -LinkLayerAddress $in.mac -State Permanent | Out-Null
} elseif ($have.Count -ne 1 -or $have[0].State.ToString() -ne 'Permanent' -or $have[0].LinkLayerAddress -ne $in.mac) {
  throw 'The existing neighbour entry conflicts with setup and was left in place.'
}
Write-Doc ([ordered]@{ ok = $true })
