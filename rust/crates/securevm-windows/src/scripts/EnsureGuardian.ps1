$id = ''
$gs = @(try { Get-HgsGuardian -Name 'UntrustedGuardian' -ErrorAction Stop } catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } })
if ($gs.Count -gt 1) { throw 'More than one UntrustedGuardian matched.' }
if ($gs.Count -eq 0) {
  $journal = Open-CPDFileJournal $in.journal
  $g = New-HgsGuardian -Name 'UntrustedGuardian' -GenerateCertificates
  try {
    $id = Get-GuardianIdentity $g
    if (-not $id) { throw 'The new guardian did not return both certificates.' }
    Write-CPDMade $journal $in.owner 'guardian' $id
  } catch {
    $null = Remove-HgsGuardian -InputObject $g -Confirm:$false -WarningAction SilentlyContinue
    throw
  }
}
Write-Doc ([ordered]@{ id = $id })
