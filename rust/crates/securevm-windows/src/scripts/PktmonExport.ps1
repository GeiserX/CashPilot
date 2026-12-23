$pm = Join-Path $env:SystemRoot 'System32\PktMon.exe'
$out = @()
foreach ($c in @($in.components)) {
  $p = Join-Path $in.dir ('c' + [string]$c + '.pcapng')
  if (Test-Path -LiteralPath $p) { throw ('A pktmon export already exists: ' + $p) }
  & $pm etl2pcap $in.etl --out $p --component-id ([int]$c) | Out-Null
  if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $p)) { $out += [ordered]@{ id = [int]$c; path = $p } }
}
Write-Doc ([ordered]@{ files = @($out) })
