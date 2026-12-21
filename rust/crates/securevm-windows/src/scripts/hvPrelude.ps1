$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
trap { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }
$in = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($env:CPD_HV_ARG)) | ConvertFrom-Json
function Write-Doc($o) {
  $j = ConvertTo-Json -InputObject $o -Compress -Depth 8
  [Console]::Out.Write([Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($j)))
}
function Get-Owner([string]$s) {
  if ($s -cmatch '(?:^| )cashpilot-owner=([0-9a-f]{32})$') { return $Matches[1] }
  return ''
}
function Find-OurVM($id) { Get-VM | Where-Object { $_.Id.ToString() -eq $id } }
function Get-OwnedVM([string]$id, [string]$owner) {
  $vm = @(Find-OurVM $id)
  if (-not $owner -or $vm.Count -ne 1 -or (Get-Owner ([string]$vm[0].Notes)) -cne $owner) { throw 'The owned VM was not found.' }
  $vm[0]
}
function Get-RecordedVMAdapter([string]$id, [string]$owner, [string]$adapterId, [bool]$only) {
  $vm = Get-OwnedVM $id $owner
  $all = @(Get-VMNetworkAdapter -VM $vm)
  $a = @($all | Where-Object { (($_.Id -split '\\')[-1]) -eq $adapterId })
  if (-not $adapterId -or $a.Count -ne 1) { throw 'The recorded VM adapter was not found and was left unchanged.' }
  if ($only -and $all.Count -ne 1) { throw 'The VM has another adapter and was left unchanged.' }
  $a[0]
}
function Find-ManagementAdapter($mo) {
  $dev = ([string]$mo.DeviceId).Trim('{}')
  $guid = ([string]$mo.InterfaceGuid).Trim('{}')
  @(Get-NetAdapter -IncludeHidden | Where-Object {
    ($dev -and (([string]$_.DeviceId).Trim('{}') -eq $dev -or ([string]$_.InterfaceGuid).Trim('{}') -eq $dev)) -or
    ($guid -and ([string]$_.InterfaceGuid).Trim('{}') -eq $guid)
  })
}
