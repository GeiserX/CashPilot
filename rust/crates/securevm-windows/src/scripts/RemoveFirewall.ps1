$rs = @(try { Get-NetFirewallRule -Group $in.group -ErrorAction Stop } catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } })
$rs = @($rs |
  Where-Object { $_.Name -ceq $in.id -and (Get-Owner ([string]$_.Description)) -ceq $in.owner })
if ($rs.Count -gt 0) {
  $identity = ''
  if ($rs.Count -eq 1) {
    $identity = Get-FirewallIdentity $rs[0]
    # Removing the switch makes Windows rewrite the rule's interface to the
    # GUID of the deleted vNIC. Only then, compare with the alias it had.
    if ($identity -cne $in.identity -and $in.alias) {
      $ifs = @((Get-NetFirewallInterfaceFilter -AssociatedNetFirewallRule $rs[0]).InterfaceAlias)
      $g = [guid]::Empty
      if ($ifs.Count -eq 1 -and [guid]::TryParse([string]$ifs[0], [ref]$g) -and
          @(Get-NetAdapter -IncludeHidden -ErrorAction Stop | Where-Object { $x = [guid]::Empty; [guid]::TryParse([string]$_.InterfaceGuid, [ref]$x) -and $x -eq $g }).Count -eq 0) {
        $identity = Get-FirewallIdentity $rs[0] $in.alias
      }
    }
  }
  if ($rs.Count -ne 1 -or -not $in.identity -or $identity -cne $in.identity -or $rs[0].Enabled.ToString() -ne 'True') {
    Write-Doc @{ kept = 'the firewall rule differs from Setup' }; exit 0
  }
  Remove-NetFirewallRule -InputObject $rs[0]
}
Write-Doc @{ kept = '' }
