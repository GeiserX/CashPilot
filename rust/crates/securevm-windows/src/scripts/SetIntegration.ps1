$vm = Get-OwnedVM $in.vm $in.owner
foreach ($p in $in.want.PSObject.Properties) {
  $s = @(Get-VMIntegrationService -VM $vm | Where-Object { (($_.Id -split '\\')[-1]).ToUpper() -eq $p.Name })
  foreach ($x in $s) { $null = Get-OwnedVM $in.vm $in.owner; if ($p.Value) { Enable-VMIntegrationService -VMIntegrationService $x } else { Disable-VMIntegrationService -VMIntegrationService $x } }
}
Write-Doc ([ordered]@{ ok = $true })
