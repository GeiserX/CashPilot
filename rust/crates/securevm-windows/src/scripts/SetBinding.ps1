$b = @(Get-HostBinding $in.component)
if ($b.Count -ne 1) { throw 'The host vNIC binding was not found.' }
$null = Get-HostVNIC $in.switchId $in.owner $in.managementId ([int]$in.ifIndex)
if ($in.on) { Enable-NetAdapterBinding -InputObject $b[0] } else { Disable-NetAdapterBinding -InputObject $b[0] }
Write-Doc ([ordered]@{ ok = $true })
