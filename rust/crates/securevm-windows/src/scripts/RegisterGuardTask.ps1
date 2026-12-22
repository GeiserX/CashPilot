$t = @(try { Get-ScheduledTask -TaskPath $in.taskPath -TaskName $in.taskName -ErrorAction Stop } catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } })
if ($t.Count -gt 1) { throw 'More than one scheduled task matched.' }
if ($t.Count -eq 1) {
  if ($t[0].Description -cne ('CashPilot Secure VM guard. cashpilot-owner=' + $in.owner)) { throw 'A scheduled task with this name was not made by this install.' }
  if ($t[0].State.ToString() -eq 'Running') {
    Stop-ScheduledTask -InputObject $t[0] | Out-Null
    for ($i = 0; $i -lt 30; $i++) {
      if ((Get-ScheduledTask -TaskPath $in.taskPath -TaskName $in.taskName).State.ToString() -ne 'Running') { break }
      Start-Sleep -Seconds 1
    }
  }
}
$action = New-ScheduledTaskAction -Execute $in.exe -Argument ('--vm-guard "' + $in.dir + '"')
$boot = New-ScheduledTaskTrigger -AtStartup
$rep = New-ScheduledTaskTrigger -Once -At ((Get-Date).AddSeconds([int]$in.delay)) -RepetitionInterval (New-TimeSpan -Minutes 5)
$cls = Get-CimClass -Namespace Root/Microsoft/Windows/TaskScheduler -ClassName MSFT_TaskEventTrigger
$resume = New-CimInstance -CimClass $cls -ClientOnly
$resume.Enabled = $true
$resume.Subscription = '<QueryList><Query Id="0" Path="System"><Select Path="System">*[System[Provider[@Name=''Microsoft-Windows-Power-Troubleshooter''] and EventID=1]]</Select></Query></QueryList>'
$set = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
$pr = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest
$replace = $t.Count -eq 1
if ($replace) {
  $live = @(Get-ScheduledTask -TaskPath $in.taskPath -TaskName $in.taskName -ErrorAction SilentlyContinue)
  if ($live.Count -ne 1 -or $live[0].Description -cne ('CashPilot Secure VM guard. cashpilot-owner=' + $in.owner) -or $live[0].State.ToString() -eq 'Running') {
    throw 'The guard task changed before registration.'
  }
}
Register-ScheduledTask -TaskPath $in.taskPath -TaskName $in.taskName -Action $action -Trigger @($boot, $rep, $resume) -Settings $set -Principal $pr -Description ('CashPilot Secure VM guard. cashpilot-owner=' + $in.owner) -Force:$replace | Out-Null
Write-Doc ([ordered]@{ ok = $true })
