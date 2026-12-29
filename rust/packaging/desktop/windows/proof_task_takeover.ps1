# Prove on Windows that the task of the helper of an earlier Desktop version does not bring it back
# when the app takes over: the task gets the definition of this version while the old helper runs,
# then the old helper is ended with an error. The old definition asks for a new start one minute
# after a failure, three times. A second task keeps that definition and is ended the same way. When
# its helper does not come back either, nothing was proved, and this script fails with INCONCLUSIVE.
# Before that it shows the sign-in (the logon session) of each helper and of itself. The app takes
# over only from a helper of its own sign-in, so they have to be the same. For this the script has to
# be started as a user starts the app: from the desktop and not as an administrator.
# Run it only on a computer or in an account made for the test: it registers tasks, and its clean-up
# ends processes by their number.
# Runs under PowerShell 7 and Windows PowerShell 5.1.
$ErrorActionPreference = 'Stop'

$rand = -join ((48..57) + (97..122) | Get-Random -Count 8 | ForEach-Object { [char]$_ })
$workDir = Join-Path $env:RUNNER_TEMP "cp-takeover-$rand"
$user = "$env:USERDOMAIN\$env:USERNAME"
$tasks = @{ taken = "TakeoverProof-$rand"; kept = "KeptProof-$rand" }
$old = @{}

$running = 259

# Each start of a helper leaves one file with its process ID in the name.
function Get-Starts([string]$name) {
    Get-ChildItem -LiteralPath $workDir -Filter "start-$name.*" | ForEach-Object { [int]$_.Name.Split('.')[1] }
}

# The helper finds its folder by itself, so its text has no path and is plain ASCII.
function Get-Arguments([string]$name) {
    $helper = Join-Path $workDir "helper-$name.ps1"
    Set-Content -LiteralPath $helper -Encoding Ascii -Value @"
`$file = 'start-$name.' + `$PID + '.' + [guid]::NewGuid().ToString('N')
New-Item -ItemType File -Path (Join-Path `$PSScriptRoot `$file) | Out-Null
Start-Sleep -Seconds 900
"@
    "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$helper`""
}

# The helpers of this proof that run, whoever started them. The name of the folder is only theirs.
function Get-Helpers {
    @(Get-CimInstance Win32_Process -Filter "Name = 'powershell.exe'" -ErrorAction Stop |
        Where-Object { $_.CommandLine -and $_.CommandLine.Contains("cp-takeover-$rand") })
}

function Get-Code($process) {
    [uint32]$code = 0
    if (-not [CashPilotProof.Native]::GetExitCodeProcess($process.Handle, [ref]$code)) { throw 'a helper cannot be asked for its end' }
    $code
}

# The authentication ID in the token of a process: which sign-in it belongs to.
function Get-SignIn($process) {
    $token = [IntPtr]::Zero
    # 8 is TOKEN_QUERY.
    if (-not [CashPilotProof.Native]::OpenProcessToken($process.Handle, 8, [ref]$token)) { throw "the token of process $($process.Id) cannot be opened" }
    try {
        # 10 is TokenStatistics: 56 bytes, and the ID is the second value of 8 bytes.
        $statistics = New-Object byte[] 56
        $filled = 0
        if (-not [CashPilotProof.Native]::GetTokenInformation($token, 10, $statistics, 56, [ref]$filled) -or $filled -ne 56) {
            throw "the token of process $($process.Id) cannot be read"
        }
        '0x{0:X}' -f [BitConverter]::ToInt64($statistics, 8)
    } finally { $null = [CashPilotProof.Native]::CloseHandle($token) }
}

# The desktop of the same Windows session. It starts what the user opens.
function Get-DesktopSignIn([int]$session) {
    try {
        $desktop = @(Get-Process -Name explorer -ErrorAction Stop | Where-Object { $_.SessionId -eq $session })
        if ($desktop.Count -eq 0) { return 'no desktop runs' }
        @($desktop | ForEach-Object { Get-SignIn $_ } | Select-Object -Unique) -join ' '
    } catch { "not known: $_" }
}

# What kind of sign-in a process has: the logon type of its session, and the groups in its token
# that say how the program was started. Trial branch only.
function Get-SignInKind($process) {
    [long]$id = [Convert]::ToInt64((Get-SignIn $process).Substring(2), 16)
    $data = [IntPtr]::Zero
    $status = [CashPilotProof.Native]::LsaGetLogonSessionData([ref]$id, [ref]$data)
    $kind = if ($status -ne 0) { 'type not known (0x{0:X8})' -f $status } else {
        try {
            # SECURITY_LOGON_SESSION_DATA of a 64-bit program: the logon type is at 64.
            $type = [Runtime.InteropServices.Marshal]::ReadInt32($data, 64)
            $names = @{ 2 = 'interactive'; 3 = 'network'; 4 = 'batch'; 5 = 'service'; 7 = 'unlock'; 10 = 'remote interactive'; 11 = 'cached interactive' }
            $name = if ($names.ContainsKey($type)) { $names[$type] } else { 'other' }
            "$name (type $type)"
        } finally { $null = [CashPilotProof.Native]::LsaFreeReturnBuffer($data) }
    }
    $token = [IntPtr]::Zero
    # TOKEN_QUERY and TOKEN_DUPLICATE.
    if (-not [CashPilotProof.Native]::OpenProcessToken($process.Handle, 10, [ref]$token)) { return "$kind, groups not known" }
    try {
        $groups = @((New-Object System.Security.Principal.WindowsIdentity $token).Groups | ForEach-Object { $_.Value })
        $said = @{ 'S-1-5-2' = 'NETWORK'; 'S-1-5-3' = 'BATCH'; 'S-1-5-4' = 'INTERACTIVE'; 'S-1-5-6' = 'SERVICE' }
        $started = @($said.Keys | Where-Object { $groups -contains $_ } | ForEach-Object { $said[$_] } | Sort-Object) -join '+'
        # 18 is TokenElevationType: 1 has no second token, 2 is the administrator one, 3 the limited one.
        $elevation = New-Object byte[] 4
        $filled = 0
        $limits = if ([CashPilotProof.Native]::GetTokenInformation($token, 18, $elevation, 4, [ref]$filled)) { [BitConverter]::ToInt32($elevation, 0) } else { 'not known' }
        "$kind, groups $started, elevation type $limits"
    } finally { $null = [CashPilotProof.Native]::CloseHandle($token) }
}

# A program started like the window of the user: the running desktop is asked to open a shortcut.
function Start-LikeTheWindow {
    $link = Join-Path $workDir 'window.lnk'
    $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($link)
    $shortcut.TargetPath = (Get-Command powershell.exe).Source
    $shortcut.Arguments = Get-Arguments 'window'
    $shortcut.Save()
    Start-Process -FilePath (Join-Path $env:SystemRoot 'explorer.exe') -ArgumentList "`"$link`""
    $late = (Get-Date).AddSeconds(60)
    while (@(Get-Starts 'window').Count -lt 1) {
        if ((Get-Date) -gt $late) { throw 'the program that the desktop had to open did not start' }
        Start-Sleep -Milliseconds 250
    }
    $process = Get-Process -Id @(Get-Starts 'window')[0]
    $null = $process.Handle
    $process
}

function Register-Task([string]$name, [string]$xml) {
    $file = Join-Path $workDir 'task.xml'
    [System.IO.File]::WriteAllText($file, $xml, [System.Text.Encoding]::Unicode)
    & schtasks /create /tn "CashPilot\$($tasks[$name])" /xml $file /f | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "schtasks /create $name failed ($LASTEXITCODE)" }
}

# What Windows says about the task now: which helper it starts, and how often after a failure.
function Assert-Definition([string]$name, [string]$helper, [int]$restarts) {
    $task = Get-ScheduledTask -TaskPath '\CashPilot\' -TaskName $tasks[$name]
    $actions = @($task.Actions)
    if ($actions.Count -ne 1 -or $actions[0].Execute -ne 'powershell.exe' -or -not $actions[0].Arguments.Contains("helper-$helper.ps1")) {
        throw "the task '$name' does not start the helper '$helper': $($actions.Execute) $($actions.Arguments)"
    }
    $count = [int]$task.Settings.RestartCount
    $interval = [string]$task.Settings.RestartInterval
    $expected = if ($restarts -gt 0) { 'PT1M' } else { '' }
    if ($count -ne $restarts -or $interval -ne $expected) {
        throw "the task '$name' starts again $count times after '$interval', not $restarts times after '$expected'"
    }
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
$cleanupErrors = @()
try {
    New-Item -ItemType Directory -Path $workDir -Force | Out-Null
    Add-Type -Namespace CashPilotProof -Name Native -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError = true)]
public static extern bool TerminateProcess(IntPtr process, uint code);
[DllImport("kernel32.dll", SetLastError = true)]
public static extern bool GetExitCodeProcess(IntPtr process, out uint code);
[DllImport("advapi32.dll", SetLastError = true)]
public static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
[DllImport("advapi32.dll", SetLastError = true)]
public static extern bool GetTokenInformation(IntPtr token, int what, byte[] into, int length, out int filled);
[DllImport("kernel32.dll", SetLastError = true)]
public static extern bool CloseHandle(IntPtr handle);
[DllImport("secur32.dll")]
public static extern uint LsaGetLogonSessionData(ref long id, out IntPtr data);
[DllImport("secur32.dll")]
public static extern uint LsaFreeReturnBuffer(IntPtr data);
'@
    $began = Get-Date
    foreach ($name in $tasks.Keys) {
        Register-Task $name (Get-OldXml $name)
        Assert-Definition $name $name 3
        & schtasks /run /tn "CashPilot\$($tasks[$name])" | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "schtasks /run $name failed ($LASTEXITCODE)" }
    }
    $late = (Get-Date).AddSeconds(60)
    foreach ($name in $tasks.Keys) {
        while (@(Get-Starts $name).Count -lt 1) {
            if ((Get-Date) -gt $late) { throw "the old helper '$name' did not start" }
            Start-Sleep -Milliseconds 250
        }
        # The handle is open from here to the end, so the ID stays with this process.
        $process = Get-Process -Id @(Get-Starts $name)[0]
        $null = $process.Handle
        $old[$name] = $process
        if ($process.ProcessName -ne 'powershell' -or $process.StartTime -lt $began -or (Get-Code $process) -ne $running) {
            throw "process $($process.Id) is not the old helper '$name'"
        }
    }
    Write-Host 'step1: two old helpers run'

    $me = [System.Diagnostics.Process]::GetCurrentProcess()
    $mine = Get-SignIn $me
    Write-Host "sign-in: this script $mine (Windows session $($me.SessionId)), the desktop there $(Get-DesktopSignIn $me.SessionId)"
    $theirs = @{}
    foreach ($name in $tasks.Keys) {
        $theirs[$name] = Get-SignIn $old[$name]
        Write-Host "sign-in: the helper '$name' that its task started $($theirs[$name]) (Windows session $($old[$name].SessionId))"
    }
    Write-Host "kind: this script: $(Get-SignInKind $me)"
    foreach ($name in $tasks.Keys) { Write-Host "kind: the helper '$name' that its task started: $(Get-SignInKind $old[$name])" }
    try {
        $desktops = @(Get-Process -Name explorer -ErrorAction SilentlyContinue)
        foreach ($desktop in $desktops) { Write-Host "kind: the desktop $($desktop.Id) in Windows session $($desktop.SessionId): sign-in $(Get-SignIn $desktop), $(Get-SignInKind $desktop)" }
        $window = Start-LikeTheWindow
        $its = Get-SignIn $window
        $parent = (Get-CimInstance Win32_Process -Filter "ProcessId = $($window.Id)").ParentProcessId
        $byDesktop = @($desktops | ForEach-Object { $_.Id }) -contains $parent
        Write-Host "kind: the program opened by the desktop: sign-in $its (Windows session $($window.SessionId), parent $parent, the desktop from before: $byDesktop), $(Get-SignInKind $window)"
        foreach ($name in $tasks.Keys) {
            $word = if ($theirs[$name] -eq $its) { 'EQUAL' } else { 'NOT EQUAL' }
            Write-Host "RESULT: the helper '$name' and the program opened like the window: $word ($($theirs[$name]) and $its)"
        }
        if (-not $byDesktop) { Write-Host 'RESULT: NOT SHOWN HERE: no desktop of a user ran before, so this is a MUST-PASS for a real computer' }
        Stop-Process -Id $window.Id -Force
    } catch { Write-Host "RESULT: NOT SHOWN HERE, a MUST-PASS for a real computer: $_" }
    if (@($theirs.Values | Where-Object { $_ -ne $mine }).Count -ne 0) {
        throw 'the helpers do not have the sign-in of this script, so an app started like this script would refuse them'
    }
    Write-Host 'sign-in: the helpers have the one of this script'

    Register-Task 'taken' (Get-NewXml 'new')
    Assert-Definition 'taken' 'new' 0
    Assert-Definition 'kept' 'kept' 3
    foreach ($name in $tasks.Keys) {
        if ((Get-Code $old[$name]) -ne $running) { throw "the old helper '$name' ended before the app ended it" }
    }
    # The app ends a process this way, with exit code 1.
    foreach ($name in $tasks.Keys) {
        if (-not [CashPilotProof.Native]::TerminateProcess($old[$name].Handle, 1)) { throw "the old helper '$name' could not be ended" }
    }
    foreach ($name in $tasks.Keys) {
        if (-not $old[$name].WaitForExit(30000)) { throw "the old helper '$name' does not end" }
        if ((Get-Code $old[$name]) -ne 1) { throw "the old helper '$name' ended with $(Get-Code $old[$name]), not 1" }
    }
    Write-Host 'step2: one task has the new definition, and both old helpers ended with an error'

    # Longer than the three starts of the old definition.
    $late = (Get-Date).AddSeconds(240)
    while ((Get-Date) -lt $late -and @(Get-Starts 'taken').Count -eq 1) { Start-Sleep -Seconds 2 }
    $taken = @(Get-Starts 'taken').Count
    $kept = @(Get-Starts 'kept').Count
    Write-Host "step3: starts of the old helper: $taken with the new definition, $kept with the old one. Starts of the new helper: $(@(Get-Starts 'new').Count)"
    if ($taken -ne 1) { throw 'the task brought the old helper back after the takeover' }
    if ($kept -lt 2) { throw 'INCONCLUSIVE: the old definition did not bring its helper back either, so this shows nothing about the takeover' }
    Assert-Definition 'taken' 'new' 0
    Write-Host 'PASS: the task does not bring the old helper back after the takeover'
} catch {
    $proofError = $_
    Write-Host "failed: $_"
    foreach ($name in $tasks.Keys) { & schtasks /query /tn "CashPilot\$($tasks[$name])" /v /fo list }
    foreach ($name in 'taken', 'kept', 'new') { Write-Host "$name starts: $(@(Get-Starts $name) -join ' ')" }
} finally {
    # In Windows PowerShell 5.1 the error output of a program would end the clean-up otherwise.
    # Each step has its own try, so one that fails does not stop the next.
    $ErrorActionPreference = 'Continue'
    $PSNativeCommandUseErrorActionPreference = $false
    foreach ($name in $tasks.Keys) {
        try { & schtasks /end /tn "CashPilot\$($tasks[$name])" 2>$null | Out-Null } catch { $cleanupErrors += "schtasks /end ${name}: $_" }
        try {
            & schtasks /delete /tn "CashPilot\$($tasks[$name])" /f 2>$null | Out-Null
            if ($LASTEXITCODE -ne 0) { $cleanupErrors += "schtasks /delete $name failed ($LASTEXITCODE)" }
        } catch { $cleanupErrors += "schtasks /delete ${name}: $_" }
    }
    # The tasks are gone, so nothing starts a helper any more. Only what a fresh list names is ended.
    $late = (Get-Date).AddSeconds(30)
    do {
        $helpers = @()
        $problem = $null
        try { $helpers = @(Get-Helpers) } catch { $problem = "the processes could not be listed: $_" }
        foreach ($helper in $helpers) { Stop-Process -Id $helper.ProcessId -Force -ErrorAction SilentlyContinue }
        if ($helpers.Count -gt 0) { $problem = "helpers of this proof still run: $($helpers.ProcessId -join ' ')" }
        if ($problem) { Start-Sleep -Seconds 1 }
    } while ($problem -and (Get-Date) -lt $late)
    if ($problem) { $cleanupErrors += $problem }
    foreach ($process in $old.Values) {
        try {
            if ((Get-Code $process) -eq $running) { $cleanupErrors += "the old helper $($process.Id) still runs" }
        } catch { $cleanupErrors += "an old helper: $_" }
        try { $process.Dispose() } catch { $cleanupErrors += "the handle of an old helper: $_" }
    }
    try { Remove-Item -LiteralPath $workDir -Recurse -Force -ErrorAction Stop } catch { $cleanupErrors += "${workDir}: $_" }
}

foreach ($message in $cleanupErrors) { Write-Host "clean-up: $message" }
if ($null -ne $proofError) { Write-Host "::error::$proofError" }
if ($null -ne $proofError -or $cleanupErrors.Count -gt 0) { exit 1 }
