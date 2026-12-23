function Get-OwnedSwitch([string]$id, [string]$owner) {
  $sw = @(Get-VMSwitch | Where-Object { $_.Id.ToString() -eq $id })
  if (-not $owner -or $sw.Count -ne 1 -or (Get-Owner ([string]$sw[0].Notes)) -cne $owner -or $sw[0].SwitchType.ToString() -ne 'Internal') {
    throw 'The owned Internal switch was not found.'
  }
  $sw[0]
}
function Get-ManagementPort($sw) {
  Get-VMNetworkAdapter -ManagementOS | Where-Object { $_.SwitchId -eq $sw.Id }
}
function Get-RecordedManagementPort($sw, [string]$managementId) {
  $mo = @(Get-ManagementPort $sw)
  if (-not $managementId -or $mo.Count -ne 1 -or [string]$mo[0].Id -ne $managementId) {
    throw 'The recorded management adapter is missing or the switch has another management port. The ports were left in place.'
  }
  $mo[0]
}
function Get-EffectiveManagementMAC($port, $adapter) {
  $assigned = (([string]$port.MacAddress) -replace '-', '').ToUpperInvariant()
  $effective = (([string]$adapter.MacAddress) -replace '-', '').ToUpperInvariant()
  if ($effective -cmatch '^[0-9A-F]{12}$' -and $assigned -ceq $effective) { return $effective }
  return ''
}
function Get-HostVNIC([string]$id, [string]$owner, [string]$managementId, [int]$index = 0, [string]$mac = '') {
  $sw = Get-OwnedSwitch $id $owner
  $mo = Get-RecordedManagementPort $sw $managementId
  $na = @(Find-ManagementAdapter $mo)
  if ($na.Count -ne 1 -or ($index -and $na[0].ifIndex -ne $index)) { throw 'The host vNIC identity could not be verified.' }
  if ($mac -and (Get-EffectiveManagementMAC $mo $na[0]) -cne $mac) {
    throw 'The recorded management adapter MAC changed and was left in place.'
  }
  $na[0]
}
function Get-HostBindings($na) {
  $name = [System.Management.Automation.WildcardPattern]::Escape($na.Name)
  Get-NetAdapterBinding -Name $name -IncludeHidden -AllBindings | Where-Object { $_.Name -eq $na.Name }
}
function Export-HostBindings($na) {
  $out = @{}
  foreach ($b in @(Get-HostBindings $na)) {
    $id = ([string]$b.ComponentID).ToLowerInvariant()
    if ($out.ContainsKey($id)) { throw 'A binding on the recorded management adapter is ambiguous.' }
    $out[$id] = [bool]$b.Enabled
  }
  if ($out.Count -eq 0) { throw 'Could not read the management adapter bindings.' }
  $out
}
function Test-HostBindings($na, $expected) {
  if (-not $expected) { return $false }
  $live = Export-HostBindings $na
  $settings = @($expected.PSObject.Properties)
  if ($live.Count -ne $settings.Count) { return $false }
  foreach ($s in $settings) {
    if (-not $live.ContainsKey($s.Name) -or $live[$s.Name] -ne [bool]$s.Value) { return $false }
  }
  return $true
}
function Get-HostBinding([string]$component) {
  $na = Get-HostVNIC $in.switchId $in.owner $in.managementId ([int]$in.ifIndex)
  $b = @(Get-HostBindings $na | Where-Object { $_.ComponentID -eq $component })
  if ($b.Count -gt 1) { throw 'The host vNIC binding could not be identified.' }
  $b
}
function Get-GroupSids([string]$sid) {
  $g = Get-LocalGroup -SID $sid
  $adsi = [ADSI]('WinNT://./' + $g.Name + ',group')
  @($adsi.Invoke('Members') | ForEach-Object {
    $b = [byte[]]$_.GetType().InvokeMember('objectSid', 'GetProperty', $null, $_, $null)
    (New-Object Security.Principal.SecurityIdentifier($b, 0)).Value
  })
}
function Test-GuardianUser($v) {
  if ($v.Generation -ne 2) { return $false }
  try {
    $s = Get-VMSecurity -VM $v
    if ($s.TpmEnabled -or $s.EncryptStateAndVmMigrationTraffic -or $s.Shielded) { return $true }
    # A VM with no key protector holds the 4-byte empty one.
    return (@(Get-VMKeyProtector -VM $v).Count -gt 4)
  } catch { return $true }
}
function ConvertTo-GuardianCertificateBase64($certificate, [string]$role) {
  if ($certificate -is [Security.Cryptography.X509Certificates.X509Certificate]) {
    return [Convert]::ToBase64String($certificate.GetRawCertData())
  }
  if ($certificate -is [byte[]]) { return [Convert]::ToBase64String($certificate) }
  throw ('The guardian ' + $role + ' certificate has unsupported type ' + $certificate.GetType().FullName + '.')
}
function Get-GuardianIdentity($g) {
  if ($null -eq $g.SigningCertificate -or $null -eq $g.EncryptionCertificate) { return '' }
  $signing = ConvertTo-GuardianCertificateBase64 $g.SigningCertificate 'signing'
  $encryption = ConvertTo-GuardianCertificateBase64 $g.EncryptionCertificate 'encryption'
  if (-not $signing -or -not $encryption) { return '' }
  $pair = $signing + ':' + $encryption
  $sha = [Security.Cryptography.SHA256]::Create()
  try { return [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::ASCII.GetBytes($pair))).Replace('-', '').ToLowerInvariant() }
  finally { $sha.Dispose() }
}
