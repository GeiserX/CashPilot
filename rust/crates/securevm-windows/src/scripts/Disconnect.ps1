$a = Get-RecordedVMAdapter $in.vm $in.owner $in.adapter $false
Disconnect-VMNetworkAdapter -VMNetworkAdapter $a
$vm = Get-OwnedVM $in.vm $in.owner
$all = @(Get-VMNetworkAdapter -VM $vm)
$left = @($all | Where-Object { $_.SwitchName }).Count
Write-Doc ([ordered]@{ adapters = $all.Count; connected = $left })
