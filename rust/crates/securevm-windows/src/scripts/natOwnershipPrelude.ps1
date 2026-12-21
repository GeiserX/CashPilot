function Test-RecordedNAT($nat, $recorded) {
  $id = [string]$recorded.id
  if (-not $id -or [Text.Encoding]::UTF8.GetByteCount($id) -gt 260 -or $id -match '\p{Cc}') { return $false }
  # Windows keys a NAT's InstanceID by its name and store ("name;0"), so the ID
  # cannot tell a same-name replacement apart. Ownership is the exact record
  # Setup made, and Setup records only a NAT it created.
  return ($nat.Name -eq $recorded.nat -and [string]$nat.InstanceID -ceq $id -and
    [string]$nat.InternalIPInterfaceAddressPrefix -eq $recorded.prefix)
}
