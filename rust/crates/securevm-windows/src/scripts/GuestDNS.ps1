param([string]$json)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$a = $json | ConvertFrom-Json
$ans = @()
try { $ans = @(Resolve-DnsName -Name $a.name -Server $a.server -Type A -DnsOnly -QuickTimeout -NoHostsFile -ErrorAction Stop | Where-Object { $_.IPAddress } | ForEach-Object { [string]$_.IPAddress }) } catch { }
ConvertTo-Json -Compress -InputObject ([ordered]@{ answers = @($ans) })
