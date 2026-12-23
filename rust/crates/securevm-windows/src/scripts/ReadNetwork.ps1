$o = [ordered]@{}
$best = $null
$bm = [uint64]::MaxValue
foreach ($r in @(Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' -PolicyStore ActiveStore -ErrorAction SilentlyContinue)) {
  if ([string]$r.NextHop -eq '0.0.0.0') { continue }
  $im = [uint64]::MaxValue / 2
  try { $im = [uint64]@(Get-NetIPInterface -AddressFamily IPv4 -InterfaceIndex $r.ifIndex)[0].InterfaceMetric } catch { }
  $m = [uint64]$r.RouteMetric + $im
  if ($m -lt $bm) { $bm = $m; $best = $r }
}
if ($best) {
  try {
    $n = @(Get-NetNeighbor -IPAddress $best.NextHop -InterfaceIndex $best.ifIndex -ErrorAction SilentlyContinue)
    if ($n.Count -eq 1) { $o.gatewayMac = [string]$n[0].LinkLayerAddress }
  } catch { }
  try { $o.profileId = [string](Get-NetConnectionProfile -InterfaceIndex $best.ifIndex).InstanceID } catch { }
}
try {
  $null = [Windows.Networking.Connectivity.NetworkInformation, Windows.Networking.Connectivity, ContentType = WindowsRuntime]
  $cp = [Windows.Networking.Connectivity.NetworkInformation]::GetInternetConnectionProfile()
  if ($cp) {
    $c = $cp.GetConnectionCost()
    $o.cost = $c.NetworkCostType.ToString()
    $o.roaming = [bool]$c.Roaming
    $o.overDataLimit = [bool]$c.OverDataLimit
  }
} catch { }
Write-Doc $o
