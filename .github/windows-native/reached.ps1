# Trial branch only. Proves that the node reached nobody: the rule still blocks its path after the
# run, and Windows noted no connection of it that left this computer.
$ErrorActionPreference = 'Stop'
$rule = 'Trial: no network for the node'
$path = '*\real-node *\native\mysterium\myst.exe'
$from = [datetime]::Parse($env:REAL_NODE_FROM, $null, 'RoundtripKind').ToLocalTime()
$until = Get-Date

# First the rule, because this needs no log. The same call as before the run, at the same path.
$exe = Join-Path $env:REAL_NODE_DIR 'native\mysterium\myst.exe'
New-Item -ItemType Directory -Force -Path (Split-Path $exe) | Out-Null
Copy-Item -Force -LiteralPath "$env:SystemRoot\System32\curl.exe" -Destination $exe
function Test-Call([int[]]$wanted) {
    foreach ($try in 1..5) {
        & $exe -sS -o NUL --connect-timeout 5 --max-time 10 'https://github.com/' | Out-Host
        if ($LASTEXITCODE -in $wanted) { return $true }
        Start-Sleep -Seconds 1
    }
    return $false
}
# One call that gets through is enough to say no, so this one is not tried again.
& $exe -sS -o NUL --connect-timeout 5 --max-time 10 'https://github.com/'
if ($LASTEXITCODE -notin 7, 28) { throw "after the run the rule does not block: curl ended with $LASTEXITCODE" }
Disable-NetFirewallRule -DisplayName $rule
if (-not (Test-Call 0)) { throw "without the rule curl ended with $LASTEXITCODE, so the block above shows nothing" }
Remove-NetFirewallRule -DisplayName $rule
Remove-Item -LiteralPath $env:REAL_NODE_DIR -Recurse -Force
'After the run the rule still blocked the path of the node, and only the rule did.' |
    Tee-Object -FilePath $env:GITHUB_STEP_SUMMARY -Append

# Then the log. Only "no such events" is an answer, any other error is one.
try {
    $all = @(Get-WinEvent -FilterHashtable @{ LogName = 'Security'; Id = 5156, 5157; StartTime = $from.AddMinutes(-10) })
} catch {
    if ($_.FullyQualifiedErrorId -notlike 'NoMatchingEventsFound*') { throw }
    $all = @()
}
$calls = @(foreach ($entry in $all) {
    if ($entry.TimeCreated -gt $until) { continue }
    $data = @{}
    foreach ($d in ([xml]$entry.ToXml()).Event.EventData.Data) { $data[$d.Name] = $d.'#text' }
    if ($data.Application -notlike $path -or $data.Direction -ne '%%14593') { continue }
    [pscustomobject]@{
        Before = $entry.TimeCreated -le $from
        Allowed = $entry.Id -eq 5156
        Local = $data.DestAddress -like '127.*' -or $data.DestAddress -eq '::1'
        To = "$($data.DestAddress):$($data.DestPort) protocol $($data.Protocol)"
    }
})

function Stop-WithoutLog([string]$why) {
    Write-Host "Window: $($from.AddMinutes(-10).ToString('o')) to $($until.ToString('o')), node from $($from.ToString('o'))"
    Write-Host "Events 5156 and 5157 in it: $($all.Count), of the program: $($calls.Count)"
    auditpol /get '/subcategory:{0CCE9226-69AE-11D9-BED3-505054503030}' | Out-Host
    Get-WinEvent -ListLog Security | Format-List IsEnabled, LogMode, RecordCount, FileSize, MaximumSizeInBytes | Out-Host
    $all | Group-Object Id | Format-Table Name, Count -AutoSize | Out-Host
    $texts = @($all | ForEach-Object { $_.ToXml() })
    @($texts | Where-Object { $_ -like '*myst*' }) + $texts | Select-Object -First 3 | Out-Host
    throw $why
}

# The same file name was curl before: if its two calls are not in the log, the log shows nothing.
$before = @($calls | Where-Object Before)
if (-not ($before | Where-Object { $_.Allowed -and -not $_.Local })) { Stop-WithoutLog 'the log does not have the call that was allowed' }
if (-not ($before | Where-Object { -not $_.Allowed })) { Stop-WithoutLog 'the log does not have the call that was blocked' }

$node = @($calls | Where-Object { -not $_.Before })
if (-not ($node | Where-Object { $_.Allowed -and $_.Local })) { Stop-WithoutLog 'the log does not have the node and its stand-in' }
$node | Group-Object Allowed, Local, To | Sort-Object Name | Format-Table Count, Name -AutoSize | Out-String -Width 200 | Write-Host
$out = @($node | Where-Object { $_.Allowed -and -not $_.Local })
if ($out) { throw "the node reached: $(($out.To | Sort-Object -Unique) -join ', ')" }
$tried = @($node | Where-Object { -not $_.Allowed }).Count
"The node reached nobody outside this computer. Windows blocked $tried tries." |
    Tee-Object -FilePath $env:GITHUB_STEP_SUMMARY -Append
