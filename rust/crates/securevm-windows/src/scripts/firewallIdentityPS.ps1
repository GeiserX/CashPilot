function Get-FirewallIdentity($r, $iface = $null) {
  if (-not $r.InstanceID) { throw 'The firewall rule did not return a provider ID.' }
  $a = Get-NetFirewallAddressFilter -AssociatedNetFirewallRule $r
  $p = Get-NetFirewallPortFilter -AssociatedNetFirewallRule $r
  $i = Get-NetFirewallInterfaceFilter -AssociatedNetFirewallRule $r
  $app = Get-NetFirewallApplicationFilter -AssociatedNetFirewallRule $r
  $svc = Get-NetFirewallServiceFilter -AssociatedNetFirewallRule $r
  $it = Get-NetFirewallInterfaceTypeFilter -AssociatedNetFirewallRule $r
  $sec = Get-NetFirewallSecurityFilter -AssociatedNetFirewallRule $r
  if (-not $a -or -not $p -or -not $i -or -not $app -or -not $svc -or -not $it -or -not $sec) {
    throw 'Could not read the complete firewall rule.'
  }
  $shape = [ordered]@{
    id = [string]$r.InstanceID; name = [string]$r.Name; group = [string]$r.Group; desc = [string]$r.Description
    direction = [string]$r.Direction; action = [string]$r.Action; profile = [string]$r.Profile
    edge = [string]$r.EdgeTraversalPolicy; loose = [string]$r.LooseSourceMapping; localOnly = [string]$r.LocalOnlyMapping
    local = @($a.LocalAddress | Sort-Object); remote = @($a.RemoteAddress | Sort-Object)
    protocol = [string]$p.Protocol; localPort = @($p.LocalPort | Sort-Object); remotePort = @($p.RemotePort | Sort-Object)
    icmp = @($p.IcmpType | Sort-Object); dynamicTarget = [string]$p.DynamicTarget
    iface = @(if ($null -ne $iface) { $iface } else { $i.InterfaceAlias | Sort-Object }); ifaceType = [string]$it.InterfaceType
    program = [string]$app.Program; package = [string]$app.Package; service = [string]$svc.Service
    auth = [string]$sec.Authentication; encryption = [string]$sec.Encryption; override = [string]$sec.OverrideBlockRules
    localUser = [string]$sec.LocalUser; remoteUser = [string]$sec.RemoteUser; remoteMachine = [string]$sec.RemoteMachine
  }
  $j = ConvertTo-Json -InputObject $shape -Compress -Depth 4
  $sha = [Security.Cryptography.SHA256]::Create()
  try { [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($j))).Replace('-', '').ToLowerInvariant() }
  finally { $sha.Dispose() }
}
