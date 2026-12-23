
function Open-CPDVMFolder([string]$path, [string]$owner) {
  $lease = [CpdDirectory]::Pin($path)
  try {
    $acl = Get-Acl -LiteralPath $path
    $private = @('S-1-5-18', 'S-1-5-32-544')
    $hyperV = @('S-1-3-0', 'S-1-5-83-0', 'S-1-15-3-1024-2268835264-3721307629-241982045-173645152-1490879176-104643441-2915960892-1612460704')
    $rules = @($acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]))
    $inherit = [Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit'
    $base = @($rules | Where-Object {
      $_.IdentityReference.Value -in $private -and $_.AccessControlType -eq 'Allow' -and $_.FileSystemRights -eq 'FullControl' -and
      $_.InheritanceFlags -eq $inherit -and $_.PropagationFlags -eq 'None'
    })
    if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $private -or -not $acl.AreAccessRulesProtected -or
        @($base | ForEach-Object { $_.IdentityReference.Value } | Select-Object -Unique).Count -ne 2 -or
        @($rules | Where-Object { $_.AccessControlType -ne 'Allow' -or $_.IsInherited -or $_.IdentityReference.Value -notin ($private + $hyperV) }).Count) {
      throw ('The VM folder has untrusted access rules: ' + $path)
    }
    $record = Join-Path $path '.cashpilot-directory'
    $null = [CpdDirectory]::FileID($record)
    if ([IO.File]::ReadAllText($record) -cne ($owner + ':' + $lease.Id)) { throw ('The directory identity was not recorded: ' + $path) }
    return $lease
  } catch {
    $lease.Dispose()
    throw
  }
}
