$vm = Get-OwnedVM $in.vm $in.owner
$want = @($in.want.PSObject.Properties)
$all = @(Get-VMIntegrationService -VM $vm)
foreach ($p in $want) {
  if (@($all | Where-Object { (($_.Id -split '\\')[-1]) -eq $p.Name }).Count -eq 0) { throw ('The VM has no integration service with this ID: ' + $p.Name) }
}
foreach ($p in $want) {
  $s = @(Get-VMIntegrationService -VM $vm | Where-Object { (($_.Id -split '\\')[-1]).ToUpper() -eq $p.Name })
  foreach ($x in $s) { $null = Get-OwnedVM $in.vm $in.owner; if ($p.Value) { Enable-VMIntegrationService -VMIntegrationService $x } else { Disable-VMIntegrationService -VMIntegrationService $x } }
}
Write-Doc ([ordered]@{ ok = $true })
