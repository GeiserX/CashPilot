$o = [ordered]@{}
$o.vms = @(Get-VM | Where-Object { ($_.Name -eq $in.vm) -or ($in.vmId -and ($_.Id.ToString() -eq $in.vmId)) -or
  (-not $in.vmId -and $in.owner -and (Get-Owner ([string]$_.Notes)) -ceq $in.owner) } | ForEach-Object { [ordered]@{ id = $_.Id.ToString(); owner = (Get-Owner ([string]$_.Notes)) } })
$o.guardianVms = @(Get-VM | Where-Object { Test-GuardianUser $_ } | ForEach-Object { $_.Id.ToString() })
$o.switches = @(Get-VMSwitch | Where-Object { ($_.Name -eq $in.switch) -or ($in.switchId -and ($_.Id.ToString() -eq $in.switchId)) -or
  (-not $in.switchId -and $in.owner -and (Get-Owner ([string]$_.Notes)) -ceq $in.owner) } | ForEach-Object {
  $sw = $_
  $ports = @(Get-VMNetworkAdapter -All | Where-Object { (-not $_.IsManagementOs) -and ($_.SwitchId -eq $sw.Id) } | ForEach-Object { $_.VMId.ToString() } | Select-Object -Unique)
  [ordered]@{ id = $sw.Id.ToString(); owner = (Get-Owner ([string]$sw.Notes)); ports = @($ports) }
})
$o.nats = @(Get-NetNat -ErrorAction Stop | ForEach-Object { [ordered]@{ id = [string]$_.InstanceID; name = [string]$_.Name; prefix = [string]$_.InternalIPInterfaceAddressPrefix } })
# A search that fails is an error here. Only an object that is not there is absent.
$rules = @(try { Get-NetFirewallRule -Group $in.group -ErrorAction Stop } catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } })
$o.firewall = @($rules | ForEach-Object { [ordered]@{ id = [string]$_.Name; owner = (Get-Owner ([string]$_.Description)) } })
$t = @(try { Get-ScheduledTask -TaskPath $in.taskPath -TaskName $in.taskName -ErrorAction Stop } catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } })
$o.task = $null
if ($t.Count -eq 1) { $o.task = [ordered]@{ id = [string]$t[0].TaskPath + [string]$t[0].TaskName; owner = (Get-Owner ([string]$t[0].Description)) } }
$guardian = @(try { Get-HgsGuardian -Name 'UntrustedGuardian' -ErrorAction Stop } catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } })
$o.guardian = $guardian.Count -gt 0
if ($guardian.Count -eq 1) { $o.guardianId = Get-GuardianIdentity $guardian[0] }
$o.hypervAdmin = $false
if ($in.sid) { $o.hypervAdmin = ((Get-GroupSids 'S-1-5-32-578') -contains $in.sid) }
$o.enhancedSession = [bool](Get-VMHost).EnableEnhancedSessionMode
$g = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices'
if (Test-Path -LiteralPath $g) { $o.gcs = @(Get-ChildItem -LiteralPath $g | ForEach-Object { $_.PSChildName.ToUpper() }) } else { $o.gcs = @() }
$cv = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$o.hostBuild = [string]$cv.CurrentBuild + '.' + [string]$cv.UBR
$o.installedRam = [uint64](Get-CimInstance -ClassName Win32_ComputerSystem).TotalPhysicalMemory
$o.freeRam = [uint64](Get-CimInstance -ClassName Win32_OperatingSystem).FreePhysicalMemory * 1024
Write-Doc $o
