param([string]$json)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$a = $json | ConvertFrom-Json
$ip = ([string](Invoke-RestMethod -Uri 'https://api.ipify.org' -TimeoutSec 10 -UseBasicParsing)).Trim()
ConvertTo-Json -Compress -InputObject ([ordered]@{ ip = $ip })
