$fresh = -not $in.switchId
if ($fresh) {
  if (@(Get-VMSwitch | Where-Object { $_.Name -eq $in.switch }).Count -gt 0) { throw 'A switch with this name exists without a recorded ID.' }
  $journal = Open-CPDFileJournal $in.journal
  $sw = New-VMSwitch -Name $in.switch -SwitchType Internal -Notes ('CashPilot Secure VM. cashpilot-owner=' + $in.owner)
  try { Write-CPDMade $journal $in.owner 'switch' ($sw.Id.ToString()) }
  catch { Remove-VMSwitch -VMSwitch $sw -Force; throw }
  $ports = @(Get-ManagementPort $sw)
  if ($ports.Count -ne 1 -or -not $ports[0].Id) { throw 'The new switch did not return its management adapter ID.' }
  $managementId = [string]$ports[0].Id
} else {
  $sw = Get-OwnedSwitch $in.switchId $in.owner
  $managementId = $in.managementId
}
$switchId = $sw.Id.ToString()
$na = $null
for ($i = 0; $i -lt 30; $i++) {
  $mo = Get-RecordedManagementPort (Get-OwnedSwitch $switchId $in.owner) $managementId
  $match = @(Find-ManagementAdapter $mo)
  if ($match.Count -eq 1) { $na = $match[0]; break }
  Start-Sleep -Seconds 1
}
if (-not $na) { throw 'The host vNIC did not appear with its device identity.' }
$mac = Get-EffectiveManagementMAC $mo $na
if (-not $fresh -and $mac -cne $in.mac) {
  throw 'The recorded management adapter MAC changed and was left in place.'
}
if (-not $mac) { throw 'The management adapter MAC does not match the Hyper-V port MAC.' }
if ($fresh -and $mac -cnotmatch '^00155D[0-9A-F]{6}$') {
  throw 'Hyper-V did not assign the management adapter a MAC with the 00-15-5D prefix.'
}
$idx = [int]$na.ifIndex
$int = @(Get-NetIPInterface -InterfaceIndex $idx -AddressFamily IPv4)
if ($int.Count -ne 1) { throw 'Could not verify DHCP on the recorded management adapter.' }
if ($int[0].Dhcp.ToString() -ne 'Disabled') {
  if (-not $fresh) { throw 'DHCP is enabled on the recorded management adapter and was left in place.' }
  $null = Get-HostVNIC $switchId $in.owner $managementId $idx $mac
  Set-NetIPInterface -InputObject $int[0] -Dhcp Disabled
}
$have = @(Get-NetIPAddress -InterfaceIndex $idx -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.IPAddress -eq $in.gateway })
if ($have.Count -eq 0) {
  $na = Get-HostVNIC $switchId $in.owner $managementId $idx $mac
  $int = @(Get-NetIPInterface -InterfaceIndex $idx -AddressFamily IPv4)
  if ($int.Count -ne 1 -or $int[0].Dhcp.ToString() -ne 'Disabled') { throw 'DHCP must already be disabled on the recorded management adapter.' }
  New-NetIPAddress -InterfaceIndex $na.ifIndex -IPAddress $in.gateway -PrefixLength ([int]$in.prefixLen) | Out-Null
} elseif ($have.Count -ne 1 -or [int]$have[0].PrefixLength -ne [int]$in.prefixLen) {
  throw 'The existing gateway address has a different prefix and was left in place.'
}
if ($sw.Name -ne $in.switch) {
  if (@(Get-VMSwitch | Where-Object { $_.Name -eq $in.switch }).Count -gt 0) { throw 'Another switch has this name.' }
  $null = Get-HostVNIC $switchId $in.owner $managementId $idx $mac
  Rename-VMSwitch -VMSwitch $sw -NewName $in.switch
}
$null = Get-HostVNIC $switchId $in.owner $managementId $idx $mac
Write-Doc ([ordered]@{ switchId = $switchId; managementId = $managementId; mac = $mac; ifIndex = $idx })
