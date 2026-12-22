$left = @()
# A search that failed is an error. Only what is not there is absent.
$rules = @()
try { $rules = @(Get-NetFirewallRule -Group $in.group -ErrorAction Stop) }
catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } }
foreach ($r in $rules) {
  $left += 'the proof firewall rule ' + [string]$r.Name + ' (ownership could not be verified)'
}
$k = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices'
if (Test-Path -LiteralPath $k) {
  foreach ($c in @(Get-ChildItem -LiteralPath $k)) {
    $element = [string]$c.GetValue('ElementName')
    if ($element.StartsWith($in.elementPrefix, [StringComparison]::Ordinal)) {
      $left += 'the unverified proof hv_sock key ' + [string]$c.PSChildName
    }
  }
}
$s = @()
try { $s = @(Get-EtwTraceSession -Name 'PktMon' -ErrorAction Stop) }
catch { if ($_.CategoryInfo.Category -ne 'ObjectNotFound') { throw } }
if ($s.Count -gt 0) {
  $left += 'the running pktmon session at ' + [string]$s[0].LocalFilePath + ' (ownership could not be verified)'
}
Write-Doc ([ordered]@{ cleared = @(); left = @($left); unverifiedCapture = ($s.Count -gt 0) })
