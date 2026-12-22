$n = @(Get-NetNat -ErrorAction Stop)
$nat = $null
foreach ($candidate in $n) {
  if ($nat -or -not (Test-RecordedNAT $candidate $in)) {
    $prefix = [string]$candidate.InternalIPInterfaceAddressPrefix
    if (-not $prefix) { $prefix = 'an unknown prefix' }
    throw ('A NAT network named "{0}" already exists on {1}. Windows supports only one NAT network. CashPilotClub will not change or remove it. If you no longer need it, remove it yourself. Otherwise, keep it and skip Secure VM.' -f $candidate.Name, $prefix)
  }
  $nat = $candidate
}
if (-not $nat) {
  $journal = Open-CPDFileJournal $in.journal
  $nat = New-NetNat -Name $in.nat -InternalIPInterfaceAddressPrefix $in.prefix
  try { Write-CPDMade $journal $in.owner 'nat' ([string]$nat.InstanceID) }
  catch { Remove-NetNat -InputObject $nat -Confirm:$false; throw }
}
Write-Doc ([ordered]@{ id = [string]$nat.InstanceID })
