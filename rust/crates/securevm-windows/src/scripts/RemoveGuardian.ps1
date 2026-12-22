$g = @(try { Get-HgsGuardian -Name 'UntrustedGuardian' -ErrorAction Stop } catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } })
if ($g.Count -gt 0) {
  if ($g.Count -ne 1 -or (Get-GuardianIdentity $g[0]) -cne $in.id) { throw 'The guardian changed since inventory.' }
  if (@(Get-VM | Where-Object { Test-GuardianUser $_ }).Count -gt 0) { throw 'A VM still needs the guardian.' }
  # Remove-HgsGuardian warns that it leaves the guardian's two certificates.
  # A non-interactive PowerShell prints the warning on standard output, where
  # only the answer document may go. The certificates stay: a copy or backup
  # of the VM needs them to start, and Remove reports them as kept.
  $null = Remove-HgsGuardian -InputObject $g[0] -Confirm:$false -WarningAction SilentlyContinue
}
Write-Doc ([ordered]@{ ok = $true })
