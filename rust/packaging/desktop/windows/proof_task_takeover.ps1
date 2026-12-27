# Prove on Windows that the task of the helper of an earlier Desktop version does not bring it back
# when the app takes over: the task gets the definition of this version while the old helper runs,
# then the old helper is ended with an error. The old definition asks for a new start one minute
# after a failure, three times. A second task keeps that definition and is ended the same way. It
# shows whether the old definition does bring a helper back that was ended so.
$ErrorActionPreference = 'Stop'

$rand = -join ((48..57) + (97..122) | Get-Random -Count 8 | ForEach-Object { [char]$_ })
$workDir = Join-Path $env:RUNNER_TEMP "cp-takeover-$rand"
New-Item -ItemType Directory -Path $workDir -Force | Out-Null
$user = "$env:USERDOMAIN\$env:USERNAME"
$tasks = @{ taken = "CashPilot\TakeoverProof-$rand"; kept = "CashPilot\KeptProof-$rand" }

# The app ends a process this way, with exit code 1.
Add-Type -Namespace CashPilotProof -Name Native -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError = true)]
public static extern bool TerminateProcess(IntPtr process, uint code);
'@

function Get-StartFile([string]$name) { Join-Path $workDir "$name.txt" }

# The IDs of the helpers that this name has started so far.
function Get-Starts([string]$name) {
    $file = Get-StartFile $name
    if (Test-Path -LiteralPath $file) { @(Get-Content -LiteralPath $file) } else { @() }
}

function Get-Arguments([string]$name) {
    $helper = Join-Path $workDir "$name.ps1"
    Set-Content -LiteralPath $helper -Value @"
Add-Content -LiteralPath '$(Get-StartFile $name)' -Value `$PID
Start-Sleep -Seconds 900
"@
    "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$helper`""
}

function Register-Task([string]$task, [string]$xml) {
    $file = Join-Path $workDir 'task.xml'
    [System.IO.File]::WriteAllText($file, $xml, [System.Text.Encoding]::Unicode)
    & schtasks /create /tn $task /xml $file /f | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "schtasks /create $task failed ($LASTEXITCODE)" }
}

function Get-OldXml([string]$name) {
    $arguments = [System.Security.SecurityElement]::Escape((Get-Arguments $name))
    $account = [System.Security.SecurityElement]::Escape($user)
@"
<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>CashPilot proof</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>$account</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>$account</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>3</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>powershell.exe</Command>
      <Arguments>$arguments</Arguments>
    </Exec>
  </Actions>
</Task>
"@
}

function Get-NewXml([string]$name) {
    $xml = [System.IO.File]::ReadAllText((Join-Path $PSScriptRoot 'helper_task.xml'))
    $values = @{
        '@DESCRIPTION@' = 'CashPilot proof'
        '@USER@' = $user
        '@COMMAND@' = 'powershell.exe'
        '@ARGUMENTS@' = Get-Arguments $name
    }
    foreach ($key in $values.Keys) {
        $xml = $xml.Replace($key, [System.Security.SecurityElement]::Escape($values[$key]))
    }
    $xml
}

$proofError = $null
try {
    foreach ($name in $tasks.Keys) {
        Register-Task $tasks[$name] (Get-OldXml $name)
        & schtasks /run /tn $tasks[$name] | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "schtasks /run $name failed ($LASTEXITCODE)" }
    }
    $late = (Get-Date).AddSeconds(60)
    foreach ($name in $tasks.Keys) {
        while (@(Get-Starts $name).Count -lt 1) {
            if ((Get-Date) -gt $late) { throw "the old helper '$name' did not start" }
            Start-Sleep -Milliseconds 250
        }
    }
    Write-Host 'step1: two old helpers run'

    Register-Task $tasks.taken (Get-NewXml 'new')
    foreach ($name in $tasks.Keys) {
        $process = Get-Process -Id ([int]@(Get-Starts $name)[0])
        if (-not [CashPilotProof.Native]::TerminateProcess($process.Handle, 1)) {
            throw "the old helper '$name' could not be ended"
        }
    }
    Write-Host 'step2: one task has the new definition, and both old helpers were ended with an error'

    # Longer than the three starts of the old definition.
    $late = (Get-Date).AddSeconds(240)
    while ((Get-Date) -lt $late) {
        if (@(Get-Starts 'taken').Count -ne 1) { throw 'the task brought the old helper back after the takeover' }
        Start-Sleep -Seconds 2
    }
    $again = @(Get-Starts 'kept').Count - 1
    Write-Host "step3: in 4 minutes the old definition started its helper again $again times, and the taken over task 0 times"
    if ($again -eq 0) { Write-Host 'note: also without a takeover the old helper does not come back after such an end' }
    Write-Host "the taken over task started the new helper $(@(Get-Starts 'new').Count) times"
    Write-Host 'PASS: the task does not bring the old helper back after the takeover'
} catch {
    $proofError = $_
    foreach ($name in $tasks.Keys) { & schtasks /query /tn $tasks[$name] /v /fo list }
    foreach ($name in 'taken', 'kept', 'new') { Write-Host "$name starts: $(@(Get-Starts $name) -join ' ')" }
} finally {
    $PSNativeCommandUseErrorActionPreference = $false
    $left = @()
    foreach ($name in $tasks.Keys) {
        & schtasks /end /tn $tasks[$name] 2>$null | Out-Null
        & schtasks /delete /tn $tasks[$name] /f 2>$null | Out-Null
        if ($LASTEXITCODE -ne 0) { $left += $tasks[$name] }
    }
    Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction SilentlyContinue
}
if ($null -ne $proofError) { throw $proofError }
if ($left.Count -gt 0) { throw "schtasks /delete failed: $($left -join ', ')" }
