$vm = Get-OwnedVM $in.vm $in.owner
foreach ($d in @($in.dvds)) {
  $vm = Get-OwnedVM $in.vm $in.owner
  $matched = @(Get-VMDvdDrive -VM $vm | Where-Object { [string]$_.Id -eq $d.id -and [string]$_.Path -eq $d.path })
  if ($matched.Count -eq 1) {
    $null = Get-OwnedVM $in.vm $in.owner
    Remove-VMDvdDrive -VMDvdDrive $matched[0]
  }
}
Write-Doc ([ordered]@{ left = @(Get-VMDvdDrive -VM $vm).Count })
