# Prove on Windows that the task of the background helper starts it again after each end, also
# after more than three ends with an error, and that a helper that runs gets no second one.
# helper_task.xml is the task that the app registers (a Rust test compares them). Here its rounds
# come every minute instead of every five.
$ErrorActionPreference = 'Stop'

$rand = -join ((48..57) + (97..122) | Get-Random -Count 8 | ForEach-Object { [char]$_ })
$taskName = "CashPilot\RestartProof-$rand"
# Only a GitHub runner sets RUNNER_TEMP.
$temp = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
$workDir = Join-Path $temp "cp-restart-$rand"
New-Item -ItemType Directory -Path $workDir -Force | Out-Null
$starts = Join-Path $workDir 'starts.txt'
$helper = Join-Path $workDir 'helper.ps1'
$taskFile = Join-Path $workDir 'task.xml'
$failures = 5

# The first five end with 1, as after an update or a step that hangs. The sixth stays.
Set-Content -LiteralPath $helper -Value @"
Add-Content -LiteralPath '$starts' -Value (Get-Date -Format o)
if (@(Get-Content -LiteralPath '$starts').Count -le $failures) { exit 1 }
Start-Sleep -Seconds 600
"@

function Get-Starts {
    if (Test-Path -LiteralPath $starts) { @(Get-Content -LiteralPath $starts).Count } else { 0 }
}

$proofError = $null
try {
    $xml = [System.IO.File]::ReadAllText((Join-Path $PSScriptRoot 'helper_task.xml'))
    $rounds = '<Interval>PT5M</Interval>'
    if (-not $xml.Contains($rounds)) { throw "helper_task.xml has no $rounds" }
    $values = @{
        '@DESCRIPTION@' = 'CashPilot proof'
        '@USER@' = "$env:USERDOMAIN\$env:USERNAME"
        '@COMMAND@' = 'powershell.exe'
        '@ARGUMENTS@' = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$helper`""
    }
    foreach ($name in $values.Keys) {
        $xml = $xml.Replace($name, [System.Security.SecurityElement]::Escape($values[$name]))
    }
    $xml = $xml.Replace($rounds, '<Interval>PT1M</Interval>')
    [System.IO.File]::WriteAllText($taskFile, $xml, [System.Text.Encoding]::Unicode)
    & schtasks /create /tn $taskName /xml $taskFile /f | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "schtasks /create failed ($LASTEXITCODE)" }
    # The user turned the helper on in a session that began before.
    & schtasks /run /tn $taskName | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "schtasks /run failed ($LASTEXITCODE)" }

    $late = (Get-Date).AddMinutes($failures + 3)
    while ((Get-Starts) -le $failures) {
        if ((Get-Date) -gt $late) { throw "only $(Get-Starts) starts after $($failures + 3) minutes" }
        Start-Sleep -Seconds 2
    }
    Write-Host "step1: started again after each of $failures ends with an error"

    # More than two rounds.
    Start-Sleep -Seconds 130
    $now = Get-Starts
    if ($now -ne $failures + 1) { throw "a second one was started beside a helper that runs ($now starts)" }
    Write-Host 'step2: no second one beside a helper that runs'
    Write-Host 'PASS: the task starts an ended helper again'
} catch {
    $proofError = $_
    & schtasks /query /tn $taskName /v /fo list
    if (Test-Path -LiteralPath $starts) { Get-Content -LiteralPath $starts }
} finally {
    $PSNativeCommandUseErrorActionPreference = $false
    & schtasks /end /tn $taskName 2>$null | Out-Null
    & schtasks /delete /tn $taskName /f 2>$null | Out-Null
    $left = $LASTEXITCODE
    Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction SilentlyContinue
}
if ($null -ne $proofError) { throw $proofError }
if ($left -ne 0) { throw "schtasks /delete failed ($left)" }
