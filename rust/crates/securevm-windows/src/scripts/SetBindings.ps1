$na = Get-HostVNIC $in.switchId $in.owner $in.managementId ([int]$in.ifIndex)
if ($in.expected) {
  if (-not (Test-HostBindings $na $in.expected)) { throw 'The management adapter bindings changed and were left in place.' }
} else {
  foreach ($c in @($in.off)) {
    $b = @(Get-HostBinding $c)
    if ($b.Count -eq 1 -and $b[0].Enabled) { Disable-NetAdapterBinding -InputObject $b[0] }
  }
}
Write-Doc @{ bindings = (Export-HostBindings $na) }
