$o = [ordered]@{}
$vm = @(Find-OurVM $in.vm)
$o.vmExists = ($vm.Count -eq 1)
if ($vm.Count -ne 1) { Write-Doc $o; exit 0 }
$vm = $vm[0]
try { $o.vmState = $vm.State.ToString() } catch { }
try {
  $o.adapters = @(Get-VMNetworkAdapter -VM $vm | ForEach-Object {
    $sid = ''
    if ($_.SwitchId) { $sid = $_.SwitchId.ToString() }
    [ordered]@{ id = ($_.Id -split '\\')[-1]; switchId = $sid; mac = [string]$_.MacAddress; dynamicMac = [bool]$_.DynamicMacAddressEnabled; dhcpGuard = $_.DhcpGuard.ToString(); routerGuard = $_.RouterGuard.ToString(); macSpoofing = $_.MacAddressSpoofing.ToString() }
  })
} catch { }
try {
  $o.acls = @(Get-VMNetworkAdapterAcl -VM $vm | ForEach-Object {
    [ordered]@{ action = $_.Action.ToString(); direction = $_.Direction.ToString(); remote = [string]$_.RemoteAddress; local = [string]$_.LocalAddress }
  })
} catch { }
try {
  $o.portAcls = @(Get-VMNetworkAdapter -VM $vm | ForEach-Object { Get-PortACLs $_ } | ForEach-Object { Export-PortACL $_ })
} catch { }
try { $o.extAcls = @(Get-VMNetworkAdapterExtendedAcl -VM $vm).Count } catch { }
try {
  $p = Get-VMProcessor -VM $vm
  $o.procCount = [int]$p.Count
  $o.procMax = [int]$p.Maximum
  $o.procWeight = [int]$p.RelativeWeight
  $o.exposeVirt = [bool]$p.ExposeVirtualizationExtensions
} catch { }
try {
  $m = Get-VMMemory -VM $vm
  $o.memoryBytes = [uint64]$m.Startup
  $o.dynamicMemory = [bool]$m.DynamicMemoryEnabled
} catch { }
try { $o.checkpoints = $vm.CheckpointType.ToString() } catch { }
try { $o.autoStart = $vm.AutomaticStartAction.ToString() } catch { }
try {
  $is = @{}
  foreach ($s in @(Get-VMIntegrationService -VM $vm)) { $is[(($s.Id -split '\\')[-1]).ToUpper()] = [bool]$s.Enabled }
  $o.integration = $is
} catch { }
try { $o.dvds = @(Get-VMDvdDrive -VM $vm).Count } catch { }
try { $o.disks = @(Get-VMHardDiskDrive -VM $vm).Count } catch { }
$pt = @()
foreach ($c in @('Get-VMGpuPartitionAdapter', 'Get-VMAssignableDevice')) {
  if (Get-Command $c -ErrorAction SilentlyContinue) {
    try { if (@(& $c -VM $vm).Count -gt 0) { $pt += $c } } catch { $pt += 'unread:' + $c }
  }
}
try { foreach ($p in @(Get-VMComPort -VM $vm)) { if ($p.Path) { $pt += 'com:' + $p.Path } } } catch { $pt += 'unread:Get-VMComPort' }
$o.passthrough = @($pt)
$idx = 0
try {
  $sw = @(Get-VMSwitch | Where-Object { $_.Id.ToString() -eq $in.switchId })
  if ($sw.Count -eq 1) {
    $sw = $sw[0]
    $o.switchType = $sw.SwitchType.ToString()
    $o.switchPorts = @(Get-VMNetworkAdapter -All | Where-Object { (-not $_.IsManagementOs) -and ($_.SwitchId -eq $sw.Id) }).Count
    $mo = @(Get-VMNetworkAdapter -ManagementOS | Where-Object { $_.SwitchId -eq $sw.Id })
    if ($mo.Count -eq 1) {
      $na = @(Find-ManagementAdapter $mo[0])
      if ($na.Count -eq 1) {
        $idx = [int]$na[0].ifIndex
        $o.managementAdapterId = [string]$mo[0].Id
        $ipif = @(Get-NetIPInterface -InterfaceIndex $idx -AddressFamily IPv4)
        $o.managementDhcp = ($ipif.Count -ne 1 -or $ipif[0].Dhcp.ToString() -ne 'Disabled')
        $o.vnicIfIndex = $idx
        $o.vnicMac = [string]$na[0].MacAddress
      }
    }
  }
} catch { }
if ($idx -ne 0) {
  try {
    $na = @(Find-ManagementAdapter $mo[0])[0]
    $name = [System.Management.Automation.WildcardPattern]::Escape($na.Name)
    $b = @(Get-NetAdapterBinding -Name $name -IncludeHidden -AllBindings | Where-Object { $_.Name -eq $na.Name })
    $bm = @{}
    foreach ($x in $b) { $bm[([string]$x.ComponentID).ToLower()] = [bool]$x.Enabled }
    $o.bindings = $bm
    $nt = @(Get-NetTransComponents)
    if ($nt.Count -gt 0) { $o.protocolsOn = @($b | Where-Object { $_.Enabled -and ($nt -contains $_.ComponentID) } | ForEach-Object { ([string]$_.ComponentID).ToLower() }) }
  } catch { }
  try {
    $o.neighbors = @(Get-NetNeighbor -InterfaceIndex $idx -AddressFamily IPv4 -ErrorAction SilentlyContinue | Where-Object { $_.State.ToString() -eq 'Permanent' } | ForEach-Object { [ordered]@{ ip = [string]$_.IPAddress; mac = [string]$_.LinkLayerAddress; state = $_.State.ToString() } })
  } catch { }
}
try { $o.nats = @(Get-NetNat -ErrorAction SilentlyContinue | ForEach-Object { [ordered]@{ id = [string]$_.InstanceID; name = [string]$_.Name; prefix = [string]$_.InternalIPInterfaceAddressPrefix } }) } catch { }
try {
  $o.firewall = @(Get-NetFirewallRule -Group $in.group -ErrorAction SilentlyContinue | ForEach-Object {
    $r = $_
    $fi = 0
    $f = @(Get-NetFirewallInterfaceFilter -AssociatedNetFirewallRule $r)
    if ($f.Count -eq 1) {
      $al = @($f[0].InterfaceAlias)
      if ($al.Count -eq 1) {
        $na = @(Get-NetAdapter -IncludeHidden | Where-Object { $_.Name -eq $al[0] })
        if ($na.Count -eq 1) { $fi = [int]$na[0].ifIndex }
      }
    }
    [ordered]@{ direction = $r.Direction.ToString(); action = $r.Action.ToString(); enabled = ($r.Enabled.ToString() -eq 'True'); ifIndex = $fi; identity = (Get-FirewallIdentity $r) }
  })
} catch { }
try { $o.enhancedSession = [bool](Get-VMHost).EnableEnhancedSessionMode } catch { }
try {
  $g = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices'
  if (Test-Path -LiteralPath $g) { $o.gcs = @(Get-ChildItem -LiteralPath $g | ForEach-Object { $_.PSChildName.ToUpper() }) } else { $o.gcs = @() }
} catch { }
try {
  $cv = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
  $o.hostBuild = [string]$cv.CurrentBuild + '.' + [string]$cv.UBR
} catch { }
Write-Doc $o
