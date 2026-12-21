$t = @(Get-ScheduledTask -TaskPath $in.taskPath -TaskName $in.taskName -ErrorAction SilentlyContinue)
if ($t.Count -ne 1 -or $t[0].Description -cne ('CashPilot Secure VM guard. cashpilot-owner=' + $in.owner)) {
  throw 'The owned guard task was not found.'
}
Start-ScheduledTask -InputObject $t[0] | Out-Null
Write-Doc ([ordered]@{ ok = $true })
