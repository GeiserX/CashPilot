$o = [ordered]@{}
$vm = @(Find-OurVM $in.vm)
if ($vm.Count -ne 1) { throw 'The VM was not found.' }
$vm = $vm[0]
$o.cpuPercent = [int]$vm.CPUUsage
$o.memoryBytes = [uint64]$vm.MemoryAssigned
$o.uptimeSeconds = [uint64][math]::Floor($vm.Uptime.TotalSeconds)
$d = [uint64]0
foreach ($h in @(Get-VMHardDiskDrive -VM $vm)) { if ($h.Path) { $d += [uint64](Get-VHD -Path $h.Path).FileSize } }
$o.diskBytes = $d
try {
  $a = @(Get-VMNetworkAdapter -VM $vm)
  if ($a.Count -eq 1) {
    $suffix = '*_' + $in.vm + '--' + ($a[0].Id -split '\\')[-1]
    $n = @(Get-CimInstance -ClassName Win32_PerfRawData_NvspNicStats_HyperVVirtualNetworkAdapter | Where-Object { $_.Name -like $suffix })
    if ($n.Count -eq 1) { $o.bytesSent = [uint64]$n[0].BytesSentPersec }
  }
} catch { }
Write-Doc $o
