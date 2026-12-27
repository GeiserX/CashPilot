# Trial branch only. Reads what Windows noted about the connections of the node.
$ErrorActionPreference = 'Stop'
$path = '*\real-node\native\mysterium\myst.exe'
$from = [datetime]::Parse($env:REAL_NODE_FROM, $null, 'RoundtripKind').ToLocalTime()

function Get-Connections([hashtable]$when) {
    $all = Get-WinEvent -ErrorAction SilentlyContinue -FilterHashtable (@{ LogName = 'Security'; Id = 5156, 5157 } + $when)
    foreach ($event in $all) {
        $data = @{}
        foreach ($d in ([xml]$event.ToXml()).Event.EventData.Data) { $data[$d.Name] = $d.'#text' }
        if ($data.Application -notlike $path -or $data.Direction -ne '%%14593') { continue }
        $local = $data.DestAddress -like '127.*' -or $data.DestAddress -eq '::1'
        [pscustomobject]@{
            Allowed = $event.Id -eq 5156; Local = $local
            To = "$($data.DestAddress):$($data.DestPort) protocol $($data.Protocol)"
        }
    }
}

# The same file name was curl before: if its two calls are not in the log, the log shows nothing.
$before = @(Get-Connections @{ EndTime = $from })
if (-not ($before | Where-Object { $_.Allowed -and -not $_.Local })) { throw 'the log does not have the call that was allowed' }
if (-not ($before | Where-Object { -not $_.Allowed })) { throw 'the log does not have the call that was blocked' }

$node = @(Get-Connections @{ StartTime = $from })
if (-not ($node | Where-Object { $_.Allowed -and $_.Local })) { throw 'the log does not have the node and its stand-in' }
$node | Group-Object Allowed, Local, To | Sort-Object Name | Format-Table Count, Name -AutoSize | Out-String -Width 200 | Write-Host
$out = @($node | Where-Object { $_.Allowed -and -not $_.Local })
if ($out) { throw "the node reached: $(($out.To | Sort-Object -Unique) -join ', ')" }
$tried = @($node | Where-Object { -not $_.Allowed }).Count
"The node reached nobody outside this computer. Windows blocked $tried tries." |
    Tee-Object -FilePath $env:GITHUB_STEP_SUMMARY -Append
