function Get-OwnedGuardTask {
  $t = @(try { Get-ScheduledTask -TaskPath $in.taskPath -TaskName $in.taskName -ErrorAction Stop } catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } })
  if ($t.Count -eq 0) { return }
  if ($t.Count -ne 1 -or $t[0].Description -cne ('CashPilot Secure VM guard. cashpilot-owner=' + $in.owner)) {
    throw 'The scheduled task was not made by this install.'
  }
  return $t[0]
}
$t = Get-OwnedGuardTask
if ($t -and $t.State.ToString() -eq 'Running') {
  Stop-ScheduledTask -InputObject $t | Out-Null
  for ($i = 0; $i -lt 30; $i++) {
    $t = Get-OwnedGuardTask
    if (-not $t -or $t.State.ToString() -ne 'Running') { break }
    Start-Sleep -Seconds 1
  }
}
$t = Get-OwnedGuardTask
if ($t) {
  if ($t.State.ToString() -eq 'Running') { throw 'The guard task did not stop.' }
  Unregister-ScheduledTask -InputObject $t -Confirm:$false
}
Write-Doc ([ordered]@{ ok = $true })
