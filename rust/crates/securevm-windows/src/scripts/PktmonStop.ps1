$s = @(Get-EtwTraceSession -Name 'PktMon' -ErrorAction SilentlyContinue)
if ($s.Count -ne 1 -or [string]$s[0].LocalFilePath -ne $in.etl -or [CpdDisk]::Identify($in.etl) -cne $in.etlId) { throw 'The running pktmon capture is not the one this proof started.' }
$pm = Join-Path $env:SystemRoot 'System32\PktMon.exe'
$stats = Get-NICPackets
& $pm stop | Out-Null
if ($LASTEXITCODE -ne 0) { throw ('pktmon stop failed: ' + $LASTEXITCODE) }
# Windows PowerShell 5.1 can return no matches for the ETL when the
# hashtable includes ProviderName. Check the publisher GUID on the results.
$pktmonProvider = [guid]'4d4f80d9-c8bd-4d73-bb5b-19c90402c5ac'
$metadata = @(Get-WinEvent -FilterHashtable @{ Path = $in.etl; Id = @(20, 30, 100, 110) } -Oldest -ErrorAction Stop |
  Where-Object { $_.ProviderId -eq $pktmonProvider })
if ($metadata.Count -eq 0) { throw 'The capture has no pktmon metadata.' }
$indices = @{}
foreach ($event in @($metadata | Where-Object { $_.Id -eq 30 })) {
  $p = $event.Properties
  if ([int]$p[1].Value -ne 1) { continue } # PktMon IfIndex property
  $id = [int]$p[0].Value
  $value = [int]$p[2].Value
  if ($indices.ContainsKey($id) -and $indices[$id] -ne $value) { throw 'A pktmon interface index changed during capture.' }
  $indices[$id] = $value
}
$components = @(foreach ($event in @($metadata | Where-Object { $_.Id -eq 20 })) {
  $p = $event.Properties
  $id = [int]$p[0].Value
  # Event 20 holds the ID, the type, the driver file and a description.
  $name = ''; if ($p.Count -gt 3) { $name = [string]$p[3].Value }
  @{ id = $id; type = [int]$p[1].Value; driver = [string]$p[2].Value; name = $name; ifIndex = [int]$indices[$id] }
})
Write-Doc ([ordered]@{
  components = $components
  filtered = [bool]($metadata | Where-Object { $_.Id -eq 100 -or $_.Id -eq 110 } | Select-Object -First 1)
  stats = $stats
})
