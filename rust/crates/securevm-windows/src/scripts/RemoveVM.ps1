$vm = @()
if ($in.vm) { $vm = @(Find-OurVM $in.vm) }
if ($vm.Count -gt 1) { throw 'More than one VM has the recorded ID.' }
$disks = @()
if ($vm.Count -eq 1) {
  $vm = $vm[0]
  if ((Get-Owner ([string]$vm.Notes)) -cne $in.owner) { throw 'The VM was not made by this install.' }
  $a = Get-RecordedVMAdapter $in.vm $in.owner $in.adapter $true
  if ((Get-PortACLDigest $a) -cne $in.aclDigest -or @(Get-VMNetworkAdapterExtendedAcl -VMNetworkAdapter $a).Count -ne 0) {
    throw 'The VM has independent port ACLs and was left in place.'
  }
  if (@(Get-VMSnapshot -VM $vm -ErrorAction Stop).Count -ne 0) { throw 'The VM has checkpoints, so it was left in place.' }
  $disks = @(Get-VMHardDiskDrive -VM $vm | Where-Object { $_.Path } | ForEach-Object { [string]$_.Path })
  if ($vm.State.ToString() -ne 'Off') { Stop-VM -VM (Get-OwnedVM $in.vm $in.owner) -TurnOff -Force }
  Remove-VM -VM (Get-OwnedVM $in.vm $in.owner) -Force
}
$left = @()
if ($in.disk) {
  $path = $in.disk.path
  $deleted = $false
  $lease = $null
  if ($in.disk.folderId -and (Test-Path -LiteralPath $path)) {
    try {
      $lease = Open-CPDVMFolder ([IO.Path]::GetDirectoryName($path)) $in.owner
      if ($lease.Id -ceq $in.disk.folderId -and -not (Test-DiskInUse $in.disk.id)) {
        $deleted = [CpdDisk]::DeleteOwned($path, $in.disk.id)
      }
    } catch { $deleted = $false }
    finally { if ($lease) { $lease.Dispose() } }
  }
  if ($deleted) { $disks = @($disks | Where-Object { $_ -ne $path }) }
  elseif (Test-Path -LiteralPath $path) { $disks += $path }
}
$left = @($disks | Select-Object -Unique)
Write-Doc ([ordered]@{ left = @($left) })
