$a = Get-RecordedVMAdapter $in.vm $in.owner $in.adapter $true
$sw = @(Get-VMSwitch | Where-Object { $_.Id.ToString() -eq $in.switchId })
if ($sw.Count -ne 1 -or (Get-Owner ([string]$sw[0].Notes)) -cne $in.owner) { throw 'The owned switch was not found.' }
if ($sw[0].SwitchType.ToString() -ne 'Internal') { throw 'The switch is not an Internal switch.' }
Connect-VMNetworkAdapter -VMNetworkAdapter $a -VMSwitch $sw[0]
Write-Doc ([ordered]@{ switchId = $sw[0].Id.ToString() })
