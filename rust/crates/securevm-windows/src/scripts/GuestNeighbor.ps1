param([string]$json)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$a = $json | ConvertFrom-Json
$nic = @(Get-NetAdapter | Where-Object { $_.Status -eq 'Up' })
if ($nic.Count -ne 1) { throw ('the guest has ' + $nic.Count + ' network adapters up') }
$nic = $nic[0]
Get-NetNeighbor -InterfaceIndex $nic.ifIndex -IPAddress $a.ip -ErrorAction SilentlyContinue | Remove-NetNeighbor -Confirm:$false
New-NetNeighbor -InterfaceIndex $nic.ifIndex -IPAddress $a.ip -LinkLayerAddress $a.mac -State Permanent | Out-Null
ConvertTo-Json -Compress -InputObject ([ordered]@{ ok = $true })
