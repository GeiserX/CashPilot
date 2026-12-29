# C1b OS proof (Windows): prove that redefining a Scheduled Task with
# `schtasks /create /xml /f` WITHOUT `/end` updates the task definition on disk
# while keeping the already-running instance alive.
$ErrorActionPreference = 'Stop'

$rand = -join ((48..57) + (97..122) | Get-Random -Count 8 | ForEach-Object { [char]$_ })
$taskPath = "\CashPilot\"
$taskLeaf = "C1bProof-$rand"
$taskName = "CashPilot\$taskLeaf"
# Only a GitHub runner sets RUNNER_TEMP.
$temp = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
$workDir = Join-Path $temp "cp-c1b-win-$rand"
New-Item -ItemType Directory -Path $workDir -Force | Out-Null
$v1File = Join-Path $workDir "v1.pid"
$v2File = Join-Path $workDir "v2.pid"
$xmlV1 = Join-Path $workDir "v1.xml"
$xmlV2 = Join-Path $workDir "v2.xml"
$userId = "$env:USERDOMAIN\$env:USERNAME"

function Write-TaskXml([string]$outPath, [string]$pidFile) {
    $argStr = "-NoProfile -NonInteractive -WindowStyle Hidden -Command `"Set-Content -LiteralPath '$pidFile' -Value `$PID; Start-Sleep -Seconds 120`""
    $escapedArgs = [System.Security.SecurityElement]::Escape($argStr)
    $escapedUser = [System.Security.SecurityElement]::Escape($userId)
    $xml = @"
<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>$escapedUser</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>$escapedUser</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>powershell.exe</Command>
      <Arguments>$escapedArgs</Arguments>
    </Exec>
  </Actions>
</Task>
"@
    [System.IO.File]::WriteAllText($outPath, $xml, [System.Text.Encoding]::Unicode)
}

$proofError = $null
try {
    # Step 1: Register v1 and start it
    Write-TaskXml -outPath $xmlV1 -pidFile $v1File
    & schtasks /create /tn $taskName /xml $xmlV1 /f | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "schtasks /create v1 failed ($LASTEXITCODE)" }
    & schtasks /run /tn $taskName | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "schtasks /run v1 failed ($LASTEXITCODE)" }

    # Wait for a readable positive PID, not just the file: a file that exists but is
    # still empty would read as PID 0, which names the Idle process.
    # A busy machine can take more than 10 seconds to start PowerShell, so wait up to 60.
    [int]$pidV1 = 0
    for ($i = 0; $i -lt 240; $i++) {
        $raw = Get-Content -LiteralPath $v1File -Raw -ErrorAction SilentlyContinue
        if ($raw -and [int]::TryParse($raw.Trim(), [ref]$pidV1) -and $pidV1 -gt 0) { break }
        $pidV1 = 0
        Start-Sleep -Milliseconds 250
    }
    if ($pidV1 -le 0) { throw "v1 task did not write a positive PID to $v1File" }
    $stateBefore = [int](Get-ScheduledTask -TaskPath $taskPath -TaskName $taskLeaf).State
    if ($stateBefore -ne 4) { throw "expected State=4 (Running), got $stateBefore" }
    Write-Host "step1: v1 started pid=$pidV1 numericState=$stateBefore task=$taskName"

    # Step 2: Redefine task to v2 WITHOUT calling /end
    Write-TaskXml -outPath $xmlV2 -pidFile $v2File
    & schtasks /create /tn $taskName /xml $xmlV2 /f | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "schtasks /create v2 failed ($LASTEXITCODE)" }
    Start-Sleep -Seconds 1

    # Verify v1 process is STILL alive, task State is still 4, v2 has NOT started, and definition updated
    $proc = Get-Process -Id $pidV1 -ErrorAction Stop
    if ($proc.HasExited) { throw "v1 process $pidV1 exited after task rewrite" }
    if (Test-Path -LiteralPath $v2File) { throw "v2 started unexpectedly during rewrite" }
    $taskAfter = Get-ScheduledTask -TaskPath $taskPath -TaskName $taskLeaf
    $stateAfter = [int]$taskAfter.State
    $argsAfter = $taskAfter.Actions[0].Arguments
    if ($stateAfter -ne 4) { throw "expected State=4 after rewrite, got $stateAfter" }
    if ($argsAfter -notlike "*v2.pid*") { throw "task definition did not update to v2: $argsAfter" }
    Write-Host "step2: v1 pid=$pidV1 still alive, numericState=$stateAfter, definition updated to v2"
    Write-Host "PASS: Windows Scheduled Task rewrite proof succeeded"
} catch {
    $proofError = $_
} finally {
    # Each cleanup command checks $LASTEXITCODE itself; a throwing native command would
    # skip the rest of the cleanup.
    $PSNativeCommandUseErrorActionPreference = $false
    $cleanupErrors = @()
    & schtasks /end /tn $taskName 2>$null | Out-Null
    $endExit = $LASTEXITCODE
    if ($endExit -ne 0) {
        $cleanupErrors += "schtasks /end failed with exit code $endExit"
    }
    & schtasks /delete /tn $taskName /f 2>$null | Out-Null
    $delExit = $LASTEXITCODE
    if ($delExit -ne 0) {
        $cleanupErrors += "schtasks /delete failed with exit code $delExit"
    }
    try {
        Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction Stop
    } catch {
        $cleanupErrors += "removing $workDir failed: $($_.Exception.Message)"
    }
    # A failed proof keeps its own error; cleanup errors are reported beside it.
    if ($null -ne $proofError) {
        foreach ($e in $cleanupErrors) { Write-Warning "cleanup: $e" }
        throw $proofError
    }
    if ($cleanupErrors.Count -gt 0) {
        throw ($cleanupErrors -join "; ")
    }
}
