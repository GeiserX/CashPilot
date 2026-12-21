$desc = 'CashPilot Secure VM. cashpilot-owner=' + $in.owner
$rs = @(Get-NetFirewallRule -Group $in.group -ErrorAction SilentlyContinue | Where-Object { $_.Name -ceq $in.id -and $_.Description -ceq $desc })
if ($rs.Count -ne 1 -or -not $in.identity -or (Get-FirewallIdentity $rs[0]) -cne $in.identity) {
  throw 'The recorded firewall rule changed or could not be verified.'
}
$desired = if ($in.on) { 'True' } else { 'False' }
if ($rs[0].Enabled.ToString() -ne $desired) { Set-NetFirewallRule -InputObject $rs[0] -Enabled $desired }
Write-Doc ([ordered]@{ ok = $true })
