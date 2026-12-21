$a = Get-RecordedVMAdapter $in.vm $in.owner $in.adapter $true
$rows = @(Get-PortACLs $a)
$remove = @(foreach ($record in @($in.rows)) {
  $found = @($rows | Where-Object { [string]$_.SettingData.InstanceID -ceq $record.id })
  if ($found.Count -eq 0) { continue }
  if ($found.Count -ne 1 -or -not (Test-PortACL (Export-PortACL $found[0]) $record)) {
    throw 'A recorded port ACL has changed and was left in place.'
  }
  $found[0]
})
if ($remove.Count -gt 0) {
  Remove-VMSwitchExtensionPortFeature -VMNetworkAdapter $a -VMSwitchExtensionFeature $remove -Confirm:$false
}
Write-Doc ([ordered]@{ ok = $true })
