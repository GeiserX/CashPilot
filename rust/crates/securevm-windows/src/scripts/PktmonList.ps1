$pm = Join-Path $env:SystemRoot 'System32\PktMon.exe'
$list = (& $pm list --json) -join [Environment]::NewLine
if ($LASTEXITCODE -ne 0) { throw ('pktmon list failed: ' + $LASTEXITCODE) }
Write-Doc ([ordered]@{ list = $list })
