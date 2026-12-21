$aclFeature = '998BEF4A-5D55-492A-9C43-8B2F5EAE9F2B'
function Get-PortACLs($adapter) {
  Get-VMSwitchExtensionPortFeature -VMNetworkAdapter $adapter -FeatureId $aclFeature
}
function Export-PortACL($row) {
  $s = $row.SettingData
  [ordered]@{ id = [string]$s.InstanceID; name = [string]$s.Name
    direction = [int]$s.Direction; action = [int]$s.Action; applicability = [int]$s.Applicability; type = [int]$s.AclType
    local = [string]$s.LocalAddress; localBits = [int]$s.LocalAddressPrefixLength
    remote = [string]$s.RemoteAddress; remoteBits = [int]$s.RemoteAddressPrefixLength }
}
function Get-PortACLDigest($adapter) {
  [string[]]$keys = @(Get-PortACLs $adapter | ForEach-Object { ConvertTo-Json -InputObject (Export-PortACL $_) -Compress })
  [Array]::Sort($keys, [StringComparer]::Ordinal)
  $sha = [Security.Cryptography.SHA256]::Create()
  try { [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes(($keys -join "`n")))).Replace('-', '').ToLowerInvariant() }
  finally { $sha.Dispose() }
}
function Test-PortACL($live, $record) {
  foreach ($k in $live.Keys) { if ($live[$k] -cne $record.$k) { return $false } }
  return $true
}
