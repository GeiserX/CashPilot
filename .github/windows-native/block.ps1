# Trial branch only. Blocks every outgoing connection of the program that the engine will install,
# at its later path, and proves the rule with a program that does reach the internet without it.
$ErrorActionPreference = 'Stop'
# Like a user folder with an accent and with a letter that no code page of Western Europe has.
$dir = Join-Path $env:RUNNER_TEMP "real-node Bego$([char]0xF1)a $([char]0x141)ukasz"
$exe = Join-Path $dir 'native\mysterium\myst.exe'
$url = 'https://github.com/'
if (Test-Path -LiteralPath $dir) { throw "$dir is there already" }

# A block that a switched off firewall ignores would prove nothing.
Set-NetFirewallProfile -All -Enabled True
# Windows notes each connection that it allows or blocks, with the program and the address.
wevtutil sl Security /ms:268435456
if ($LASTEXITCODE -ne 0) { throw 'the security log cannot grow' }
auditpol /set '/subcategory:{0CCE9226-69AE-11D9-BED3-505054503030}' /success:enable /failure:enable
if ($LASTEXITCODE -ne 0) { throw 'auditpol failed' }

New-Item -ItemType Directory -Path (Split-Path $exe) | Out-Null
Copy-Item -LiteralPath "$env:SystemRoot\System32\curl.exe" -Destination $exe
& $exe -sS -o NUL --max-time 30 $url
if ($LASTEXITCODE -ne 0) { throw "without the rule it has to reach $url, but it ended with $LASTEXITCODE" }

New-NetFirewallRule -DisplayName 'Trial: no network for the node' -Direction Outbound `
    -Program $exe -Action Block -Profile Any | Out-Null
$blocked = $false
foreach ($try in 1..5) {
    & $exe -sS -o NUL --connect-timeout 5 --max-time 10 $url
    # 7: no connection. 28: no answer in time.
    if ($LASTEXITCODE -in 7, 28) { $blocked = $true; break }
    Start-Sleep -Seconds 1
}
if (-not $blocked) { throw "with the rule it still ended with $LASTEXITCODE" }
Write-Host "The rule works: curl at $exe reached $url without it, and not with it."

# A service of Windows asks DNS for each program, so the rule does not cover that.
Add-DnsClientNrptRule -Namespace '.mysterium.network' -NameServers '127.0.0.1'
Clear-DnsClientCache
$found = Resolve-DnsName -Name discovery.mysterium.network -Type A -QuickTimeout -ErrorAction SilentlyContinue
if ($found) { throw 'the name of a Mysterium server still has an address' }
if (-not (Resolve-DnsName -Name github.com -Type A)) { throw 'DNS is broken for everything' }

Remove-Item -LiteralPath $dir -Recurse
"REAL_NODE_DIR=$dir" >> $env:GITHUB_ENV
"REAL_NODE_FROM=$((Get-Date).ToUniversalTime().ToString('o'))" >> $env:GITHUB_ENV
exit 0
