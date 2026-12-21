$id = ''
$gs = @(Get-HgsGuardian -Name 'UntrustedGuardian' -ErrorAction SilentlyContinue)
if ($gs.Count -gt 1) { throw 'More than one UntrustedGuardian matched.' }
if ($gs.Count -eq 0) {
  $g = New-HgsGuardian -Name 'UntrustedGuardian' -GenerateCertificates
  $id = Get-GuardianIdentity $g
  if (-not $id) { throw 'The new guardian did not return both certificates.' }
}
Write-Doc ([ordered]@{ id = $id })
