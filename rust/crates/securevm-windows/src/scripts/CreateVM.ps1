if (-not ('CpdHeld' -as [type])) { Add-Type -TypeDefinition @'
using System; using System.ComponentModel; using System.Runtime.InteropServices; using System.Text; using Microsoft.Win32.SafeHandles;
public static class CpdHeld {
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  private static extern uint GetFinalPathNameByHandle(SafeFileHandle file, StringBuilder path, uint size, uint flags);
  public static string FinalPath(SafeFileHandle file) {
    var path = new StringBuilder(32768);
    uint size = GetFinalPathNameByHandle(file, path, (uint)path.Capacity, 0);
    if (size == 0 || size >= path.Capacity) { throw new Win32Exception(Marshal.GetLastWin32Error()); }
    return path.ToString();
  } }
'@ }
if (@(Get-VM | Where-Object { $_.Name -eq $in.vm }).Count -gt 0) { throw 'A VM with this name exists.' }
$dataLease = Open-CPDDirectory $in.dataDir $false 'cashpilot-data'
$folderLease = $null
$iso = $null
$journal = Open-CPDFileJournal $in.dataDir
try {
# The VM gets the path of the file that is held open here, wherever the given path led.
$iso = [IO.File]::Open($in.iso, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
$isoPath = [CpdHeld]::FinalPath($iso.SafeFileHandle)
if ($isoPath -notmatch '^\\\\\?\\[A-Za-z]:\\.+\.iso$') { throw 'The Windows ISO must be an .iso file on a local drive.' }
$isoPath = $isoPath.Substring(4)
$folder = Join-Path $in.dataDir ('vm-' + [guid]::NewGuid().ToString('N'))
$folderLease = Open-CPDDirectory $folder $true $in.owner
$disk = Join-Path $folder ($in.vm + '.vhdx')
$vm = $null
$diskID = $null
try {
  $createdDisk = New-VHD -Path $disk -Dynamic -SizeBytes ([uint64]$in.diskBytes)
  $diskID = [CpdDisk]::Identify($disk)
  if (-not $diskID) { throw 'Could not verify the created disk.' }
  Write-CPDMade $journal $in.owner 'disk' ([ordered]@{ path = $disk; id = $diskID; folderId = $folderLease.Id } | ConvertTo-Json -Compress)
  if (-not $createdDisk -or [IO.Path]::GetFullPath($createdDisk.Path) -ne [IO.Path]::GetFullPath($disk)) { throw 'The disk creation did not return the requested file.' }
  $vm = New-VM -Name $in.vm -Generation 2 -MemoryStartupBytes ([uint64]$in.memory) -VHDPath $disk -Path $folder
  # The owner tag first, in its own call: it is what makes a rerun adopt the VM.
  Set-VM -VM $vm -Notes ('CashPilot Secure VM. cashpilot-owner=' + $in.owner)
  $id = $vm.Id.ToString()
  $a = @(Get-VMNetworkAdapter -VM $vm)
  if ($a.Count -ne 1) { throw 'The new VM does not have exactly one network adapter.' }
  Write-CPDMade $journal $in.owner 'vm' ([ordered]@{ vmId = $id; adapterId = ($a[0].Id -split '\\')[-1]; diskId = $diskID } | ConvertTo-Json -Compress)
  Set-VM -VM (Get-OwnedVM $id $in.owner) -ProcessorCount ([int]$in.procCount) -StaticMemory -CheckpointType Disabled -AutomaticStartAction Nothing -AutomaticStopAction ShutDown
  Set-VMProcessor -VM (Get-OwnedVM $id $in.owner) -Maximum ([int]$in.procMax) -RelativeWeight ([int]$in.procWeight) -ExposeVirtualizationExtensions $false
  if ($a[0].SwitchName) { $null = Get-OwnedVM $id $in.owner; Disconnect-VMNetworkAdapter -VMNetworkAdapter $a[0] }
  $null = Get-OwnedVM $id $in.owner
  Set-VMNetworkAdapter -VMNetworkAdapter $a[0] -StaticMacAddress $in.mac -DhcpGuard On -RouterGuard On -MacAddressSpoofing Off -DeviceNaming Off
  Set-VMFirmware -VM (Get-OwnedVM $id $in.owner) -EnableSecureBoot On -SecureBootTemplate MicrosoftWindows
  Set-VMKeyProtector -VM (Get-OwnedVM $id $in.owner) -NewLocalKeyProtector
  Enable-VMTPM -VM (Get-OwnedVM $id $in.owner)
  $boot = Add-VMDvdDrive -VM (Get-OwnedVM ($vm.Id.ToString()) $in.owner) -Path $isoPath -Passthru
  $answer = Add-VMDvdDrive -VM (Get-OwnedVM ($vm.Id.ToString()) $in.owner) -Path $in.answer -Passthru
  $dvds = @(foreach ($d in @($boot, $answer)) {
    if (-not $d.Id -or -not $d.Path) { throw 'The attached DVD did not return an identity.' }
    @{ id = [string]$d.Id; path = [string]$d.Path }
  })
  Set-VMFirmware -VM (Get-OwnedVM ($vm.Id.ToString()) $in.owner) -FirstBootDevice $boot
} catch {
  $failure = $_
  # New-VM returned this VM, so it goes by its ID, with or without the owner tag. It
  # never started. What stays here has its record, and the next Setup or Remove takes it.
  try {
    if ($vm) { Find-OurVM ($vm.Id.ToString()) | ForEach-Object { Remove-VM -VM $_ -Force } }
    # This call made the folder too, so a disk without an identity yet is also its own.
    if (-not $diskID) { $diskID = [CpdDisk]::Identify($disk) }
    if ($diskID -and -not (Test-DiskInUse $diskID)) { [CpdDisk]::DeleteOwned($disk, $diskID) | Out-Null }
  } catch { }
  throw $failure
}
Write-Doc ([ordered]@{ vmId = $vm.Id.ToString(); adapterId = ($a[0].Id -split '\\')[-1]; disk = @{ path = $disk; id = $diskID; folderId = $folderLease.Id }; dvds = $dvds })
} finally {
  if ($iso) { $iso.Dispose() }
  if ($folderLease) { $folderLease.Dispose() }
  $dataLease.Dispose()
}
