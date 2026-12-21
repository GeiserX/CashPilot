$o = [ordered]@{}
$vm = @(Find-OurVM $in.vm)
if ($vm.Count -eq 1) { $o.vmName = [string]$vm[0].Name }
try {
  $suffix = '*_' + $in.vm + '--' + $in.adapter
  $o.instances = @(Get-CimInstance -ClassName Win32_PerfRawData_NvspNicDropReasonsStats_HyperVVirtualNetworkAdapterDropReasons | Where-Object { $_.Name -like $suffix } | ForEach-Object { [ordered]@{ name = [string]$_.Name; out = [uint64]$_.OutgoingFailedSecurityPolicy; in = [uint64]$_.IncomingFailedSecurityPolicy } })
} catch { }
Write-Doc $o
