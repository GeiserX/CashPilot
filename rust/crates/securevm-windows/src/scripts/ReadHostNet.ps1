$o = [ordered]@{}
$phys = @(Get-NetAdapter -Physical | ForEach-Object { [int]$_.ifIndex })
$o.physical = $phys
$physG = @{}
foreach ($a in @(Get-NetAdapter -Physical)) { $physG[([string]$a.InterfaceGuid).Trim('{}').ToLower()] = $true }
$mos = @{}
$sws = @{}
try {
  foreach ($m in @(Get-VMNetworkAdapter -ManagementOS)) {
    if ($m.SwitchId) {
      $na = @(Find-ManagementAdapter $m)
      if ($na.Count -eq 1) { $mos[[int]$na[0].ifIndex] = $m.SwitchId.ToString() }
    }
  }
  foreach ($s in @(Get-VMSwitch)) { $sws[$s.Id.ToString()] = $s }
} catch { }
$types = @{}
try {
  foreach ($n in [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()) {
    $p = $n.GetIPProperties().GetIPv4Properties()
    if ($p) { $types[[int]$p.Index] = [int]$n.NetworkInterfaceType }
  }
} catch { }
$seen = @{}
$ifs = @()
foreach ($a in @(Get-NetAdapter -IncludeHidden)) {
  $seen[[int]$a.ifIndex] = $true
  $sid = ''
  $st = ''
  $ext = $false
  if ($mos.ContainsKey([int]$a.ifIndex)) { $sid = $mos[[int]$a.ifIndex] }
  if ($sid) {
    if ($sws.ContainsKey($sid)) {
      $s = $sws[$sid]
      $st = $s.SwitchType.ToString()
      if ($st -eq 'External') {
        foreach ($gd in @($s.NetAdapterInterfaceGuid)) { if ($gd -and $physG.ContainsKey($gd.ToString().ToLower())) { $ext = $true } }
      }
    }
  }
  $ifs += [ordered]@{ ifIndex = [int]$a.ifIndex; ifType = [uint32]$a.InterfaceType; physicalMedium = [uint32]$a.NdisPhysicalMedium; hardwareInterface = [bool]$a.HardwareInterface; connectorPresent = [bool]$a.ConnectorPresent; hidden = [bool]$a.Hidden; componentId = [string]$a.ComponentID; description = [string]$a.InterfaceDescription; vmSwitchId = $sid; switchType = $st; externalOverPhysical = $ext }
}
foreach ($i in @(Get-NetIPInterface -AddressFamily IPv4)) {
  $x = [int]$i.ifIndex
  if (-not $seen.ContainsKey($x)) {
    $seen[$x] = $true
    $t = 0
    if ($types.ContainsKey($x)) { $t = $types[$x] }
    $ifs += [ordered]@{ ifIndex = $x; ifType = [uint32]$t; hidden = $true; description = [string]$i.InterfaceAlias }
  }
}
$o.interfaces = @($ifs)
$o.routes = @(Get-NetRoute -AddressFamily IPv4 -PolicyStore ActiveStore | ForEach-Object { [ordered]@{ prefix = [string]$_.DestinationPrefix; ifIndex = [int]$_.ifIndex; nextHop = [string]$_.NextHop; metric = [uint32]$_.RouteMetric } })
$eg = @()
foreach ($s in @($in.samples)) {
  try {
    $r = @(Find-NetRoute -RemoteIPAddress $s | Where-Object { $_.DestinationPrefix })
    if ($r.Count -ge 1) { $eg += [ordered]@{ dest = [string]$s; ifIndex = [int]$r[0].ifIndex } }
  } catch { }
}
$o.egress = @($eg)
$o.addrs = @(Get-NetIPAddress -AddressFamily IPv4 | ForEach-Object { [string]$_.IPAddress + '/' + [string]$_.PrefixLength })
Write-Doc $o
