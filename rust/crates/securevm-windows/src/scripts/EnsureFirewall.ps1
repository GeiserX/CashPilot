$rs = @(try { Get-NetFirewallRule -Group $in.group -ErrorAction Stop } catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } })
$na = Get-HostVNIC $in.switchId $in.owner $in.managementId ([int]$in.ifIndex)
$alias = [System.Management.Automation.WildcardPattern]::Escape($na.Name)
if ($rs.Count -eq 0) {
  $journal = Open-CPDFileJournal $in.journal
  $r = New-NetFirewallRule -Name $in.id -DisplayName ($in.group + ' block inbound') -Group $in.group -Direction Inbound -Action Block -InterfaceAlias $alias -Enabled True -Description ('CashPilot Secure VM. cashpilot-owner=' + $in.owner)
  try {
    $identity = Get-FirewallIdentity $r
    Write-CPDMade $journal $in.owner 'firewall' $identity
  } catch { Remove-NetFirewallRule -InputObject $r; throw }
} elseif ($rs.Count -eq 1 -and $rs[0].Name -ceq $in.id -and (Get-Owner ([string]$rs[0].Description)) -ceq $in.owner) {
  $r = $rs[0]
  $identity = Get-FirewallIdentity $r
  if ($identity -cne $in.identity -or $r.Enabled.ToString() -ne 'True') { throw 'The firewall rule differs from Setup and was left in place.' }
} else { throw 'The firewall group has a rule without a recorded identity.' }
Write-Doc ([ordered]@{ identity = $identity })
