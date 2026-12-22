$name = $in.id
# A search that failed says nothing about the rule. Only a rule that is not there is absent.
$matches = @()
try { $matches = @(Get-NetFirewallRule -Name $name -ErrorAction Stop) }
catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } }
$identity = ''
if ($in.add) {
  if ($matches.Count -ne 0) { throw 'A canary rule with this name already exists.' }
  $r = New-NetFirewallRule -Name $name -DisplayName $name -Group $in.group -Direction Inbound -Action Allow -Protocol TCP -LocalPort ([int]$in.port) -RemoteAddress ([string]$in.remote) -Program $in.program -Description $in.desc
  $identity = Get-FirewallIdentity $r
} elseif ($matches.Count -gt 0) {
  if ($matches.Count -ne 1 -or $matches[0].Group -ne $in.group -or $matches[0].Description -cne $in.desc -or
      (-not $in.unanswered -and (-not $in.identity -or (Get-FirewallIdentity $matches[0]) -cne $in.identity)) -or $matches[0].Enabled.ToString() -ne 'True') {
    throw 'The canary firewall rule changed and was left in place.'
  }
  Remove-NetFirewallRule -InputObject $matches[0]
}
Write-Doc @{ identity = $identity }
