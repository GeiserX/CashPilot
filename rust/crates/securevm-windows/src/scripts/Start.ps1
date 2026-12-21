$vm = Get-OwnedVM $in.vm $in.owner
if ($vm.State.ToString() -ne 'Running') { Start-VM -VM $vm }
$vm = Get-OwnedVM $in.vm $in.owner
Write-Doc ([ordered]@{ state = $vm.State.ToString() })
