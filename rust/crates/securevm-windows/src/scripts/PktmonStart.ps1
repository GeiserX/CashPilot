if (Get-EtwTraceSession -Name 'PktMon' -ErrorAction SilentlyContinue) { throw 'A pktmon session is already running.' }
$pm = Join-Path $env:SystemRoot 'System32\PktMon.exe'
& $pm start --capture --comp nics --pkt-size 128 -f $in.etl | Out-Null
if ($LASTEXITCODE -ne 0) { throw ('pktmon start failed: ' + $LASTEXITCODE) }
Start-Sleep -Seconds 3
# Read inside the capture, so a counted packet is one pktmon could log.
$stats = Get-NICPackets
Write-Doc ([ordered]@{ ok = $true; stats = $stats })
