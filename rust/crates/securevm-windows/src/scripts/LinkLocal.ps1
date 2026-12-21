$ll = @(Get-NetIPAddress -InterfaceIndex ([int]$in.ifIndex) -AddressFamily IPv6 -ErrorAction SilentlyContinue | Where-Object { ([string]$_.IPAddress).StartsWith('fe80') } | ForEach-Object { ([string]$_.IPAddress) -replace '%.*$', '' })
Write-Doc ([ordered]@{ addrs = @($ll) })
