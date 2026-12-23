param([string]$json)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$a = $json | ConvertFrom-Json
ConvertTo-Json -Compress -InputObject ([ordered]@{ ok = $true })
