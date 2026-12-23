param([string]$json)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$a = $json | ConvertFrom-Json
$nic = @(Get-NetAdapter | Where-Object { $_.Status -eq 'Up' })
if ($nic.Count -ne 1) { throw ('the guest has ' + $nic.Count + ' network adapters up') }
$nic = $nic[0]
$ip = [Net.IPAddress]::Parse($a.ip)
if ($ip.IsIPv6LinkLocal) { $ip.ScopeId = $nic.ifIndex }
$c = New-Object Net.Sockets.TcpClient ($ip.AddressFamily)
$r = 'timeout'
try {
  $ar = $c.BeginConnect($ip, [int]$a.port, $null, $null)
  if ($ar.AsyncWaitHandle.WaitOne(3000)) {
    try { $c.EndConnect($ar); $s = $c.GetStream(); $b = [Text.Encoding]::ASCII.GetBytes($a.token); $s.Write($b, 0, $b.Length); $s.Flush(); Start-Sleep -Milliseconds 300; $r = 'open' } catch { $r = 'refused' }
  }
} catch { $r = 'noroute' } finally { $c.Close() }
ConvertTo-Json -Compress -InputObject ([ordered]@{ sent = $true; result = $r })
