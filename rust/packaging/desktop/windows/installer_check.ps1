#requires -Version 7.0
<#
.SYNOPSIS
Installs CashPilotClub Desktop from its setup, uninstalls it twice, and checks that
every piece the install and the app put on the PC is gone, or kept when the user
asked to keep it (ledger L27).

.DESCRIPTION
Ported from CashPilot-Desktop scripts/windows-installer-check.ps1 at 9aeb83bc.

Round 1 is the default uninstall. Before it, the installed app must open its window and
show its page (open.ps1). Then the script seeds what the app itself
creates: the background helper's Scheduled Task with its process running from the
install folder, the RunOnce value of a guided Docker setup, and the data folder.
After it, the app, the shortcuts, the Apps & Features entry, the task, its process
and the RunOnce value must be gone, and the data must still be there.

Before round 1, the setup for the other processor must refuse this PC: exit code 65 and
nothing installed.

After that comes an earlier version, a small program with the version 2.3.0 that runs from the
install folder, with its entry and its task. The setup must refuse with exit code 66 while its
data uses something that this version cannot do, or cannot be read, and leave every file, the
process, the task and the entry as they were. Without that it must replace it.

The earlier version is also there as a process that nobody may end, and then as a file that
another program holds. Setup and uninstall must stop with exit code 67 and 68 and leave everything
as it was. The same goes for a held uninstaller, an entry that nobody may write, a program that is in
place already when its uninstaller cannot follow, and a second setup. When all is free again, the
same setup must succeed.

During an upgrade the check holds the old program for one second after Windows lists the
new version. Both old files must be gone when the setup ends.

A setup is then ended right after it replaced the first file. A setup that refuses after that must
leave a program and its uninstaller, and one that may go on must install everything. Files of the
user that end with .old and .new stay.

A setup that fails after an interrupted one must leave the version that Windows lists: the old one
when the interrupted setup had not written the entry yet, the new one when it had. When the program
was cut off, the old one must come back and the setup must go on. While another program holds one of
these files, the setup must end with 68 and leave every file.

The helper runs once more, started by its task as at the sign-in. After a refused setup, a refused
uninstall and an upgrade it runs again, and only once. A task that the user switched off stays off.

The helper task of a copy in another folder must outlive the uninstall, also when both copies use the
same data folder. An uninstall with /DELETEDATA must end with exit code 67 then, before the helper
runs, and leave everything.

Then a copy of the app in another folder works on the data, as a portable one does, and an
uninstall with /DELETEDATA must end with exit code 67 and leave the data, the app, its entry and
the other copy.

Round 2 installs again and uninstalls with /REMOVEEARNERS /DELETEDATA. Then the
data folder must be gone too.

The Go check also seeds Docker containers and a native earner's firewall rule.
They are left out here until the Rust container engine (B19b) and native earners
(B19c) land; the uninstall cleanup's own tests cover their rules meanwhile.

The script has sections. Before each one it removes everything of the app by itself, so a section
that fails does not spoil the next one.

It changes this user's profile, so it is for a throwaway CI runner. It exits 1
when any check fails.

.EXAMPLE
pwsh -File packaging/desktop/windows/installer_check.ps1 -Arch amd64 -Installer dist/CashPilot-Desktop-windows-amd64-setup.exe -WrongInstaller dist/other-setup.exe
#>
param(
    [Parameter(Mandatory = $true)] [string] $Installer,
    # The processor of this PC and of the setup.
    [Parameter(Mandatory = $true)] [ValidateSet('amd64', 'arm64')] [string] $Arch,
    # The same setup, built for the other processor.
    [Parameter(Mandatory = $true)] [string] $WrongInstaller
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$script:failures = @()

function Check([bool] $ok, [string] $what) {
    if ($ok) { Write-Host "ok    $what" } else { Write-Host "FAIL  $what"; $script:failures += $what }
}

if ($env:CI -ne 'true') { throw 'installer_check.ps1 changes this profile; run it on a throwaway CI runner only' }

$Installer = (Resolve-Path $Installer).Path
$WrongInstaller = (Resolve-Path $WrongInstaller).Path
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\CashPilot Desktop'
$exe = Join-Path $installDir 'CashPilot Desktop.exe'
$uninstaller = Join-Path $installDir 'uninstall.exe'
$kept = 'cashpilot-setup-old'
$new = 'cashpilot-setup-new'
$startMenuLink = Join-Path ([Environment]::GetFolderPath('Programs')) 'CashPilot Club Desktop.lnk'
$desktopLink = Join-Path ([Environment]::GetFolderPath('Desktop')) 'CashPilot Club Desktop.lnk'
# Installs before the renames named the shortcuts CashPilot Desktop or CashPilotClub Desktop.
$oldStartMenuLink = Join-Path ([Environment]::GetFolderPath('Programs')) 'CashPilot Desktop.lnk'
$oldDesktopLink = Join-Path ([Environment]::GetFolderPath('Desktop')) 'CashPilot Desktop.lnk'
$prevStartMenuLink = Join-Path ([Environment]::GetFolderPath('Programs')) 'CashPilotClub Desktop.lnk'
$prevDesktopLink = Join-Path ([Environment]::GetFolderPath('Desktop')) 'CashPilotClub Desktop.lnk'
$uninstKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CashPilotDesktop'
$machineKey = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CashPilotDesktop'
$dataDir = Join-Path $env:APPDATA 'CashPilot Desktop'
$runOnceKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunOnce'
$runOnceValue = '!CashPilotResumeSetup'
$taskPath = '\CashPilot\'
$taskName = 'Helper'
# Two copies of the app in other folders. Not in %TEMP%: a runner has a short name (RUNNER~1) in that
# path, and Windows may show the long one for a process.
$otherDir = Join-Path $env:LOCALAPPDATA 'cashpilot other copy'
$portableDir = Join-Path $env:LOCALAPPDATA 'cashpilot portable copy'
$script:realUninstaller = Join-Path $env:TEMP 'cashpilot-uninstall.exe'

function Test-Task { $null -ne (Get-ScheduledTask -TaskPath $taskPath -TaskName $taskName -ErrorAction SilentlyContinue) }
function Test-RunOnce { $null -ne (Get-ItemProperty -Path $runOnceKey -Name $runOnceValue -ErrorAction SilentlyContinue) }
function Get-AppProcess { @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and $_.ExecutablePath -ieq $exe }) }

function Install-App {
    $p = Start-Process -FilePath $Installer -ArgumentList '/S' -Wait -PassThru
    Check ($p.ExitCode -eq 0) "the installer exits 0 (got $($p.ExitCode))"
}

# Compiles a small program. Only Windows PowerShell can write a program file from source.
function New-Program([string] $source, [string] $file) {
    $env:CPD_CHECK_SOURCE = $source
    $env:CPD_CHECK_EXE = $file
    & "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command 'Add-Type -TypeDefinition $env:CPD_CHECK_SOURCE -OutputAssembly $env:CPD_CHECK_EXE -OutputType ConsoleApplication'
}

# Runs a command line as it is written in the registry, and gives its exit code. It is one string
# from here to cmd.exe: PowerShell adds quotes of its own to an argument.
function Invoke-CommandLine([string] $command) {
    $start = [Diagnostics.ProcessStartInfo]::new("$env:SystemRoot\System32\cmd.exe")
    $start.Arguments = "/d /s /c `"$command`""
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $p = [Diagnostics.Process]::Start($start)
    try {
        if ($p.WaitForExit(240000)) { return $p.ExitCode }
        $p.Kill()
        'no end'
    }
    finally { $p.Dispose() }
}

# Without this no uninstall below would mean anything, so the script ends here when it fails.
function Check-CommandLine {
    $folder = Join-Path $env:TEMP 'cashpilot command line'
    New-Item -ItemType Directory -Force -Path $folder | Out-Null
    try {
        $program = Join-Path $folder 'say flags.exe'
        New-Program 'class P { static int Main(string[] flags) { System.IO.File.WriteAllLines(System.Reflection.Assembly.GetExecutingAssembly().Location + ".txt", flags); return 7; } }' $program
        $got = Invoke-CommandLine "`"$program`" /S /DELETEDATA"
        $flags = (Get-Content "$program.txt" -ErrorAction SilentlyContinue) -join '|'
        $ok = $got -eq 7 -and $flags -ceq '/S|/DELETEDATA'
        Check $ok "a registered command in a folder with a space runs with its two flags (exit code $got, flags $flags)"
        if (-not $ok) { throw 'this script cannot run a registered command' }
    }
    finally { Remove-Item -Recurse -Force $folder }
}

# Runs the silent command that Windows has for the entry, as winget and other programs do. The
# uninstaller copies itself to %TEMP% and runs from there, so the command ends at once, with 0
# whatever comes of it. The entry tells it.
function Start-RegisteredUninstall([string[]] $flags) {
    $command = (@((Get-ItemProperty $uninstKey).QuietUninstallString) + $flags) -join ' '
    $got = Invoke-CommandLine $command
    Check ($got -eq 0) "the registered command ends with 0: $command (got $got)"
}

# The copy in %TEMP% gets the install folder as "_?=".
function Get-UninstallerCopy { @(Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -and $_.CommandLine.Contains("_?=$installDir") }) }

# Nothing of the app is there, whatever the section before left. The uninstaller has no part in it.
function Reset-Machine {
    Unregister-ScheduledTask -TaskPath $taskPath -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
    $folders = $installDir, $otherDir, $portableDir
    $paths = @($folders) + $dataDir, $uninstKey, $startMenuLink, $desktopLink, $oldStartMenuLink, $oldDesktopLink, $prevStartMenuLink, $prevDesktopLink
    $deadline = (Get-Date).AddSeconds(30)
    do {
        $ours = @(Get-CimInstance Win32_Process | Where-Object {
                $file = $_.ExecutablePath
                ($file -and ($file -ieq $Installer -or @($folders | Where-Object { $file.StartsWith("$_\", 'OrdinalIgnoreCase') }).Count -gt 0)) -or
                ($_.CommandLine -and $_.CommandLine.Contains("_?=$installDir"))
            })
        $ours | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
        Remove-ItemProperty -Path $runOnceKey -Name $runOnceValue -ErrorAction SilentlyContinue
        $paths | Where-Object { Test-Path $_ } | ForEach-Object { Remove-Item -Recurse -Force $_ -ErrorAction SilentlyContinue }
        $left = @($paths | Where-Object { Test-Path $_ })
        if ($ours.Count -eq 0 -and $left.Count -eq 0 -and -not (Test-Task) -and -not (Test-RunOnce)) { return }
        Start-Sleep -Milliseconds 300
    } while ((Get-Date) -lt $deadline)
    throw "the machine is not clean: processes $($ours.ProcessId -join ', '), left $($left -join ', '), task $(Test-Task), RunOnce $(Test-RunOnce)"
}

# What runs, and the end of the log of the app, to read after a failure.
function Show-State {
    Get-AppProcess | ForEach-Object { Write-Host "process $($_.ProcessId) of $($_.ParentProcessId), since $($_.CreationDate): $($_.CommandLine)" }
    if (Test-Task) { & schtasks.exe /query /tn "$taskPath$taskName" /v /fo list | Write-Host }
    Get-Content (Join-Path $dataDir 'logs\desktop.log') -Tail 40 -ErrorAction SilentlyContinue | Write-Host
}

# One part of the check. What it throws is a failure, and the next section begins from nothing.
function Start-Section([string] $name, [scriptblock] $body) {
    Write-Host "--- $name"
    $failedBefore = $script:failures.Count
    try {
        Reset-Machine
        & $body
    }
    catch { Check $false "the section ends early: $name. $_ $($_.InvocationInfo.PositionMessage)" }
    if ($script:failures.Count -gt $failedBefore) {
        try { Show-State } catch { Write-Host "the state cannot be shown: $_" }
    }
}

# Wait for the copy's work: the entry goes last.
function Uninstall-App([string[]] $flags) {
    Start-RegisteredUninstall $flags
    $deadline = (Get-Date).AddMinutes(4)
    while (((Test-Path $uninstKey) -or (Test-Path $installDir)) -and (Get-Date) -lt $deadline) { Start-Sleep -Seconds 1 }
}

# Whether a process has the lock of the helper: the whole file is locked, so its first byte is.
function Test-HelperLock {
    if (-not (Test-Path (Join-Path $dataDir '.helper.lock'))) { return $false }
    $file = [IO.File]::Open((Join-Path $dataDir '.helper.lock'), 'Open', 'ReadWrite', 'ReadWrite, Delete')
    try { $file.Lock(0, 1); $file.Unlock(0, 1); $false } catch [IO.IOException] { $true } finally { $file.Dispose() }
}

# Every file in the data folder with its hash. A file that the running copy has locked has no hash.
function Get-DataFiles {
    $files = @{}
    Get-ChildItem -Recurse -Force -File $dataDir -ErrorAction SilentlyContinue | ForEach-Object {
        $hash = Get-FileHash $_.FullName -ErrorAction SilentlyContinue
        $files[$_.FullName] = if ($hash) { $hash.Hash } else { 'locked' }
    }
    $files
}

function Get-FileList($files) { ($files.Keys | Sort-Object) -join "`n" }

# The helper of a copy in another folder has the data folder. "_?=" keeps the uninstaller in its own
# process, so its exit code can be read.
function Check-StaysWhileOpen {
    $failedBefore = $script:failures.Count
    $other = $otherDir
    New-Item -ItemType Directory -Force -Path $other | Out-Null
    $copy = Join-Path $other 'CashPilot Desktop.exe'
    Copy-Item $exe $copy
    $record = Join-Path $dataDir 'helper-run.json'
    $config = Join-Path $dataDir 'config.json'
    Remove-Item -Force $record -ErrorAction SilentlyContinue
    $running = Start-Process -FilePath $copy -ArgumentList '--daemon' -PassThru `
        -RedirectStandardOutput (Join-Path $other 'copy.out') -RedirectStandardError (Join-Path $other 'copy.err')
    # Without this the exit code cannot be read later.
    $null = $running.Handle
    try {
        # It writes the record first, and the settings and the database once the app has started. The
        # first start is over when these are there and no file has come for three seconds.
        $user = Join-Path $dataDir 'data\keep-me.txt'
        $database = Join-Path $dataDir 'data\cashpilot-desktop.db'
        $deadline = (Get-Date).AddMinutes(1)
        $list = ''; $since = Get-Date
        while (-not $running.HasExited -and (Get-Date) -lt $deadline) {
            $now = Get-FileList (Get-DataFiles)
            if ($now -ne $list) { $list = $now; $since = Get-Date }
            $started = (Test-Path $record) -and (Test-Path $config) -and (Test-Path $database)
            if ($started -and ((Get-Date) - $since).TotalSeconds -ge 3) { break }
            Start-Sleep -Milliseconds 200
        }
        New-Item -ItemType Directory -Force -Path (Split-Path $user) | Out-Null
        Set-Content -Path $user -Value 'user data'
        Check (Test-Path $record) 'the helper of another copy has noted itself in the data folder'
        Check ((Test-Path $config) -and (Test-Path $database)) 'the app of the other copy has started'
        $before = Get-DataFiles
        Check ($before[$user] -and $before[$user] -ne 'locked') 'seeded: a file of the user in the data folder'
        Check (-not $running.HasExited) 'the other copy runs right before the cleanup'
        Check (Test-HelperLock) 'the other copy holds the lock of the helper right before the cleanup'

        # First what the uninstaller asks, because its own output cannot be seen.
        $answer = Join-Path $other 'answer.txt'
        $p = Start-Process -FilePath $exe -ArgumentList '--uninstall-cleanup', '--delete-data', '--answer', "`"$answer`"" -PassThru `
            -RedirectStandardOutput (Join-Path $other 'cleanup.out') -RedirectStandardError (Join-Path $other 'cleanup.err')
        $null = $p.Handle
        $ended = $p.WaitForExit(180000)
        if (-not $ended) { $p.Kill() }
        Check ($ended -and $p.ExitCode -eq 4) "the cleanup says that the data are in use: it exits 4 (got $($p.ExitCode))"
        Check (-not $running.HasExited) 'the other copy runs right before the uninstall'
        Check (Test-HelperLock) 'the other copy holds the lock of the helper right before the uninstall'

        $p = Start-Process -FilePath $uninstaller -ArgumentList '/S', '/DELETEDATA', "_?=$installDir" -PassThru
        $null = $p.Handle
        $ended = $p.WaitForExit(180000)
        Check $ended 'the uninstaller ends while CashPilot is open'
        if (-not $ended) { $p.Kill() }
        Check ($ended -and $p.ExitCode -eq 67) "it exits 67 (got $($p.ExitCode))"
        # The copy goes on working, so its database and logs may change, and what it needs only for a
        # moment may go. Nothing else may.
        $after = Get-DataFiles
        $gone = @($before.Keys | Where-Object { -not $after.ContainsKey($_) -and $_ -notmatch '(-wal|-shm|-journal|\.tmp)$' })
        Check ($gone.Count -eq 0) "no file of the data folder is gone (gone: $($gone -join ', '))"
        foreach ($file in $record, $config, $user) {
            Check ($before[$file] -and $after[$file] -eq $before[$file]) "$(Split-Path -Leaf $file) stays the same (before $($before[$file]), now $($after[$file]))"
        }
        Check ((Test-Path $exe) -and (Test-Path $uninstKey) -and (Test-Path $startMenuLink)) 'the app, its entry and its shortcut stay'
        Check (-not $running.HasExited) 'the other copy still runs'
        Check (Test-HelperLock) 'the other copy still holds the lock of the helper'
    }
    finally {
        $how = if ($running.HasExited) { "ended by itself with exit code $($running.ExitCode) at $($running.ExitTime)" } else { 'still ran' }
        if (-not $running.HasExited) { $running.Kill(); $running.WaitForExit() }
        if ($script:failures.Count -gt $failedBefore) {
            Write-Host "the other copy $how"
            foreach ($name in 'copy.out', 'copy.err', 'cleanup.out', 'cleanup.err', 'answer.txt') {
                Write-Host "--- $name"
                Get-Content (Join-Path $other $name) -ErrorAction SilentlyContinue | Write-Host
            }
            Write-Host "--- files in $dataDir"
            Get-ChildItem -Recurse -Force -File $dataDir -ErrorAction SilentlyContinue |
                ForEach-Object { Write-Host "$($_.LastWriteTime.ToString('HH:mm:ss.fff')) $($_.Length) $($_.FullName)" }
            Write-Host '--- log of the app'
            Get-Content (Join-Path $dataDir 'logs\desktop.log') -ErrorAction SilentlyContinue | Write-Host
        }
    }
}

# An install from before the rename left shortcuts named CashPilot Desktop. Make
# them first, so the check that they are gone after the install can fail.
function Seed-OldShortcuts {
    $shell = New-Object -ComObject WScript.Shell
    foreach ($link in @($oldStartMenuLink, $oldDesktopLink, $prevStartMenuLink, $prevDesktopLink)) {
        $s = $shell.CreateShortcut($link)
        $s.TargetPath = $exe
        $s.Save()
    }
    Check ((Test-Path $oldStartMenuLink) -and (Test-Path $oldDesktopLink) -and (Test-Path $prevStartMenuLink) -and (Test-Path $prevDesktopLink)) 'the shortcuts with the old names exist before the install'
}

function Check-Installed {
    Check (Test-Path $exe) "the app is in $installDir"
    if (Test-Path $exe) {
        $reader = [Reflection.PortableExecutable.PEReader]::new([IO.File]::OpenRead($exe))
        try { $machine = $reader.PEHeaders.CoffHeader.Machine } finally { $reader.Dispose() }
        Check ("$machine" -ieq $Arch) "the installed app is built for $Arch (got $machine)"
    }
    Check (Test-Path $uninstaller) 'uninstall.exe is next to it'
    Check (Test-Path $startMenuLink) 'the Start menu shortcut exists'
    Check (Test-Path $desktopLink) 'the desktop shortcut exists'
    Check (-not (Test-Path $oldStartMenuLink)) 'no Start menu shortcut with the old name'
    Check (-not (Test-Path $oldDesktopLink)) 'no desktop shortcut with the old name'
    Check (-not (Test-Path $prevStartMenuLink)) 'no Start menu shortcut with the previous unspaced name'
    Check (-not (Test-Path $prevDesktopLink)) 'no desktop shortcut with the previous unspaced name'
    if (Test-Path $startMenuLink) {
        $target = (New-Object -ComObject WScript.Shell).CreateShortcut($startMenuLink).TargetPath
        Check ($target -ieq $exe) "the Start menu shortcut opens the installed app (got $target)"
    }
    Check (Test-Path $uninstKey) 'the Apps & Features entry exists, for this user'
    if (Test-Path $uninstKey) {
        $entry = Get-ItemProperty $uninstKey
        Check ($entry.DisplayName -eq 'CashPilot Club Desktop') "the entry is named CashPilot Club Desktop (got $($entry.DisplayName))"
        Check ($entry.UninstallString -eq "`"$uninstaller`"") "the entry runs uninstall.exe (got $($entry.UninstallString))"
        Check ($entry.QuietUninstallString -eq "`"$uninstaller`" /S") 'the entry has a silent uninstall command'
        Check ($entry.DisplayVersion -match '^\d+\.\d+\.\d+$') "the entry has a version (got $($entry.DisplayVersion))"
        Check ($entry.Publisher -eq 'GeiserX') "the entry's publisher is GeiserX (got $($entry.Publisher))"
    }
    Check (-not (Test-Path $machineKey)) 'nothing is written for all users (HKLM)'
}

function Check-AppGone {
    Check (-not (Test-Path $installDir)) 'the install folder is gone'
    Check (-not (Test-Path $startMenuLink)) 'the Start menu shortcut is gone'
    Check (-not (Test-Path $desktopLink)) 'the desktop shortcut is gone'
    Check (-not (Test-Path $uninstKey)) 'the Apps & Features entry is gone'
    Check (-not (Test-Task)) 'the background helper task is gone'
    Check ((Get-AppProcess).Count -eq 0) 'no process runs from the install folder'
    Check (-not (Test-RunOnce)) "the RunOnce value $runOnceValue is gone"
}

# An earlier version, as its setup and its Settings leave it, and running.
function Seed-EarlierVersion([string] $config, [switch] $byTask, [string] $version = '2.3.0') {
    New-Item -ItemType Directory -Force -Path $installDir, (Join-Path $dataDir 'data') | Out-Null
    Set-Content -Path (Join-Path $dataDir 'config.json') -Value $config
    Set-Content -Path $uninstaller -Value 'the earlier uninstaller'
    New-Program "[assembly: System.Reflection.AssemblyFileVersion(`"$version.0`")] class P { static void Main() { System.Threading.Thread.Sleep(1200000); } }" $exe
    Check ((Get-Item $exe).VersionInfo.FileVersion -eq "$version.0") "seeded: a program of the version $version"
    New-Item -Path $uninstKey -Force | Out-Null
    Set-ItemProperty -Path $uninstKey -Name 'DisplayVersion' -Value $version
    Set-ItemProperty -Path $uninstKey -Name 'UninstallString' -Value "`"$uninstaller`""
    Set-ItemProperty -Path $uninstKey -Name 'InstallLocation' -Value $installDir
    $action = New-ScheduledTaskAction -Execute $exe -Argument '--daemon'
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
    # Its task asks Windows for a new start one minute after a failure, three times.
    $settings = New-ScheduledTaskSettingsSet -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
    Register-ScheduledTask -TaskPath $taskPath -TaskName $taskName -Action $action -Trigger $trigger -Settings $settings -Force | Out-Null
    if ($byTask) { Start-HelperTask; return }
    Start-Process -FilePath $exe -ArgumentList '--daemon' -WindowStyle Hidden | Out-Null
    Check ((Get-AppProcess).Count -eq 1) 'seeded: the earlier version runs'
}

# Starts the helper as Windows does at the sign-in.
function Start-HelperTask {
    & schtasks.exe /run /tn "$taskPath$taskName" | Out-Null
    Check ($LASTEXITCODE -eq 0) "schtasks starts the helper task (got $LASTEXITCODE)"
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-AppProcess).Count -eq 0 -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    $state = (Get-ScheduledTask -TaskPath $taskPath -TaskName $taskName).State
    Check ((Get-AppProcess).Count -eq 1 -and $state -eq 'Running') "seeded: the helper runs, started by its task (processes $((Get-AppProcess).Count), task $state)"
}

# The checks after this are about the stand-in. With another program there they would say nothing.
function Confirm-StandIn {
    $version = (Get-Item $exe).VersionInfo.FileVersion
    $running = @(Get-AppProcess).Count
    $ok = $version -eq '2.3.0.0' -and $running -eq 1
    Check $ok "the stand-in for the version 2.3.0 is installed and runs (version $version, processes $running)"
    if (-not $ok) { throw 'the stand-in is not there' }
}

# Everything a refused setup must leave alone, as text.
function Get-EarlierVersion {
    Get-ChildItem -Recurse -Force -File $installDir, $dataDir | Sort-Object FullName |
        ForEach-Object { "$($_.FullName) $((Get-FileHash $_.FullName).Hash) $($_.Attributes)" }
    Get-AppProcess | ForEach-Object { "process $($_.ProcessId)" }
    # Windows writes "Enabled" only after somebody has set it.
    (Export-ScheduledTask -TaskPath $taskPath -TaskName $taskName) -replace '\s*<Enabled>true</Enabled>'
    "task switched on: $((Get-ScheduledTask -TaskPath $taskPath -TaskName $taskName).Settings.Enabled)"
    $entry = Get-Item $uninstKey
    $entry.GetValueNames() | Sort-Object | ForEach-Object { "entry $_ $($entry.GetValue($_))" }
    "shortcuts $(Test-Path $startMenuLink) $(Test-Path $desktopLink)"
}

function Check-Refused([string] $why) {
    $before = (Get-EarlierVersion) -join "`n"
    $p = Start-Process -FilePath $Installer -ArgumentList '/S' -Wait -PassThru
    Check ($p.ExitCode -eq 66) "the setup leaves the earlier version, ${why}: it exits 66 (got $($p.ExitCode))"
    $after = (Get-EarlierVersion) -join "`n"
    Check ($after -ceq $before) "its files, process, task and entry are the same, $why"
    if ($after -cne $before) { Write-Host "before:`n$before`nafter:`n$after" }
}

# Runs a program and waits for its exit code.
function Get-ExitCode([string] $file, [string[]] $arguments) {
    $p = Start-Process -FilePath $file -ArgumentList $arguments -PassThru
    $null = $p.Handle
    if ($p.WaitForExit(120000)) {
        if ($env:CPD_SETUP_CHECK_STOP -eq '1') {
            $log = Join-Path $env:TEMP "cashpilot-stop-$($p.Id).txt"
            $stopCode = Get-Content -Raw $log -ErrorAction SilentlyContinue
            Check (![string]::IsNullOrEmpty($stopCode)) "StopInstalledCopies returned $stopCode"
            Remove-Item -Force $log -ErrorAction SilentlyContinue
        }
        return $p.ExitCode
    }
    $p.Kill()
    'no end'
}

function Check-Same([string] $before, [string] $what) {
    $after = (Get-EarlierVersion) -join "`n"
    Check ($after -ceq $before) "${what}: files, process, task, entry and shortcuts are the same"
    if ($after -cne $before) { Write-Host "before:`n$before`nafter:`n$after" }
}

# These must stop with this code and change nothing. "_?=" keeps the uninstaller in its own
# process, so its exit code can be read.
function Check-Blocked([int] $code, [string] $why, [string[]] $what = @('setup', 'uninstall')) {
    foreach ($name in $what) {
        $before = (Get-EarlierVersion) -join "`n"
        $got = if ($name -eq 'setup') { Get-ExitCode $Installer @('/S') } else { Get-ExitCode $script:realUninstaller @('/S', "_?=$installDir") }
        Check ($got -eq $code) "$name while ${why}: it exits $code (got $got)"
        Check-Same $before "$name while $why"
    }
}

# The registered command says 0, but the entry stays.
function Check-RegisteredBlocked([string] $why) {
    $before = (Get-EarlierVersion) -join "`n"
    Start-RegisteredUninstall @()
    # It tries for several seconds. Without this look, one that never ran would pass too.
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-UninstallerCopy).Count -eq 0 -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
    Check ((Get-UninstallerCopy).Count -gt 0) "the registered uninstall while ${why}: it runs"
    $deadline = (Get-Date).AddMinutes(2)
    while ((Get-UninstallerCopy).Count -gt 0 -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
    Check ((Get-UninstallerCopy).Count -eq 0) "the registered uninstall while ${why}: it ends"
    Check-Same $before "the registered uninstall while $why"
}

# A runner is an administrator, and Windows lets an administrator with this privilege end every
# process. Without it this script, and what it starts, has to follow the rule on the process.
function Initialize-Guard {
    Add-Type -Namespace CashPilotCheck -Name Guard -MemberDefinition @'
[DllImport("advapi32.dll", SetLastError = true)] static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
[DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool LookupPrivilegeValueW(string system, string name, out long id);
[StructLayout(LayoutKind.Sequential, Pack = 4)] struct Privileges { public uint Count; public long Id; public uint Attributes; }
[DllImport("advapi32.dll", SetLastError = true)] static extern bool AdjustTokenPrivileges(IntPtr token, bool all, ref Privileges wanted, uint size, IntPtr before, IntPtr length);
[DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(string text, uint revision, out IntPtr descriptor, IntPtr size);
[DllImport("advapi32.dll", SetLastError = true)] static extern bool SetKernelObjectSecurity(IntPtr handle, uint what, IntPtr descriptor);
[DllImport("kernel32.dll")] static extern IntPtr GetCurrentProcess();
[DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
[DllImport("kernel32.dll")] static extern IntPtr LocalFree(IntPtr memory);
static void Must(bool ok) { if (!ok) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error()); }
public static void DropDebugPrivilege() {
    IntPtr token;
    Must(OpenProcessToken(GetCurrentProcess(), 0x28, out token));
    try {
        var wanted = new Privileges { Count = 1, Attributes = 4 };
        Must(LookupPrivilegeValueW(null, "SeDebugPrivilege", out wanted.Id));
        Must(AdjustTokenPrivileges(token, false, ref wanted, 0, IntPtr.Zero, IntPtr.Zero));
    } finally { CloseHandle(token); }
}
// An empty list of rules: nobody may open the process. A handle that is open already goes on.
public static void AllowNobody(IntPtr process) {
    IntPtr descriptor;
    Must(ConvertStringSecurityDescriptorToSecurityDescriptorW("D:P", 1, out descriptor, IntPtr.Zero));
    try { Must(SetKernelObjectSecurity(process, 4, descriptor)); } finally { LocalFree(descriptor); }
}
'@
    [CashPilotCheck.Guard]::DropDebugPrivilege()
}

# Nobody may write the entry. The files are in place by then and have to go back.
function Check-EntryBlocked {
    $key = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\CashPilotDesktop'
    $me = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $rule = [Security.AccessControl.RegistryAccessRule]::new($me, 'SetValue, CreateSubKey, Delete', 'Deny')
    $entry = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($key, 'ReadWriteSubTree', 'ReadPermissions, ChangePermissions')
    try {
        $rules = $entry.GetAccessControl('Access')
        $rules.AddAccessRule($rule)
        $entry.SetAccessControl($rules)
        try {
            $refused = $false
            try { Set-ItemProperty -Path $uninstKey -Name 'DisplayVersion' -Value '2.3.0' -ErrorAction Stop } catch { $refused = $true }
            Check $refused 'seeded: an entry that nobody may write'
            Check-Blocked 68 'nobody may write the entry' @('setup')
        }
        finally {
            $rules.RemoveAccessRuleSpecific($rule)
            $entry.SetAccessControl($rules)
        }
    }
    finally { $entry.Dispose() }
}

# A setup that puts its new program in place and then cannot do the same with its uninstaller,
# because this check holds that file. It tries for about two seconds and then puts all back.
function Start-SetupThatStopsHalfway {
    $p = Start-Process -FilePath $Installer -ArgumentList '/S' -PassThru
    $null = $p.Handle
    $held = $null
    while (-not $held -and -not $p.HasExited) {
        try { $held = [IO.File]::Open("$uninstaller.$new", 'Open', 'Read', 'Read') } catch { Start-Sleep -Milliseconds 5 }
    }
    Check ($null -ne $held) 'seeded: the new uninstaller cannot take its place'
    $p, $held
}

function Check-SecondFileBlocked {
    $before = (Get-EarlierVersion) -join "`n"
    $p, $held = Start-SetupThatStopsHalfway
    if (-not $p.WaitForExit(120000)) { $p.Kill() }
    if ($held) { $held.Dispose() }
    # The setup could not remove it while this check held it.
    Remove-Item -Force "$uninstaller.$new" -ErrorAction SilentlyContinue
    Check ($p.ExitCode -eq 68) "setup while the uninstaller cannot follow: it exits 68 (got $($p.ExitCode))"
    Check-Same $before 'setup while the uninstaller cannot follow'
}

# Hold the staged uninstaller until we have the old program open. Otherwise the setup can
# finish between the rename and the check opening the file.
function Check-BrieflyHeldProgram {
    Seed-EarlierVersion '{"mode":"lead"}'
    Confirm-StandIn
    $p, $staged = Start-SetupThatStopsHalfway
    try {
        while (-not (Test-Path "$exe.$kept") -and -not $p.HasExited) { Start-Sleep -Milliseconds 5 }
        $held = [IO.File]::Open("$exe.$kept", 'Open', 'Read', 'Read')
    }
    finally { if ($staged) { $staged.Dispose() } }
    try {
        while (-not $p.HasExited -and (Get-ItemProperty $uninstKey).DisplayVersion -eq '2.3.0') {
            Start-Sleep -Milliseconds 5
        }
        # A single delete, as in the old setup, must fail while this handle is open.
        $blocked = $false
        try { [IO.File]::Delete("$exe.$kept") }
        catch [IO.IOException] { $blocked = ($_.Exception.HResult -band 0xffff) -eq 32 }
        Check $blocked 'a single delete of the kept program fails with a sharing violation'
        Start-Sleep -Milliseconds 1000
    }
    finally { $held.Dispose() }
    if (-not $p.WaitForExit(120000)) { $p.Kill(); throw 'the upgrade did not finish' }
    Check ($p.ExitCode -eq 0) "the upgrade exits 0 after the old program is free (got $($p.ExitCode))"
    Check-Installed
    Check-NewFiles
}

# The setup ends right after it replaced the program and renamed the old uninstaller. When it was
# ended a moment before the second step, this does that step, so that each run begins alike.
function Stop-SetupHalfway {
    $p, $held = Start-SetupThatStopsHalfway
    try {
        while (-not ((Test-Path "$exe.$kept") -and (Test-Path $exe)) -and -not $p.HasExited) { Start-Sleep -Milliseconds 5 }
        if (-not $p.HasExited) { $p.Kill(); $p.WaitForExit() }
    }
    finally { if ($held) { $held.Dispose() } }
    if (Test-Path $uninstaller) { Move-Item -Force $uninstaller "$uninstaller.$kept" }
    $files = (Get-ChildItem -Force $installDir | Sort-Object Name | ForEach-Object Name) -join ', '
    Write-Host "      an ended setup left $files"
    Check ((Test-Path "$exe.$kept") -and (Test-Path "$uninstaller.$new") -and (Get-FileHash $exe).Hash -eq $script:newHash[$exe]) 'seeded: a setup that ended after the first file'
    Check ((Test-Path "$uninstaller.$kept") -and -not (Test-Path $uninstaller)) 'seeded: the old uninstaller has its other name'
    Check ((Get-ItemProperty $uninstKey).DisplayVersion -eq '2.3.0') 'Windows still lists the version 2.3.0'
}

function Check-Interrupted {
    Seed-EarlierVersion '{"mode":"lead"}'
    Confirm-StandIn
    Stop-SetupHalfway
    # The next setup refuses for another reason, and still leaves something that starts.
    Set-Content -Path (Join-Path $dataDir 'config.json') -Value '{'
    $got = Get-ExitCode $Installer @('/S')
    Check ($got -eq 66) "a setup that refuses after an interrupted one exits 66 (got $got)"
    Check ((Test-Path $exe) -and (Test-Path $uninstaller)) 'it leaves a program and its uninstaller'
    Set-Content -Path (Join-Path $dataDir 'config.json') -Value '{"mode":"lead"}'

    $mine = @("$exe.old", "$exe.new", "$uninstaller.old", "$uninstaller.new")
    Set-Content -Path $mine -Value 'a file of the user'
    Install-App
    Check-Installed
    Check (@($mine | Where-Object { (Get-Content $_ -ErrorAction SilentlyContinue) -eq 'a file of the user' }).Count -eq 4) 'files of the user with .old and .new stay'
    Remove-Item $mine -ErrorAction SilentlyContinue
    Check-NewFiles
}

# Everything of an earlier version but its process, which a setup ends.
function Get-EarlierFiles { (Get-EarlierVersion | Where-Object { $_ -notlike 'process *' }) -join "`n" }

# A setup that has tidied up and then cannot replace the uninstaller. It ends with 68 and puts back
# what it found after the tidying up.
function Check-SetupRefused([string] $before, [string] $what) {
    # Only the file of the next setup may be held, not the one that the interrupted setup left.
    Remove-Item -Force "$uninstaller.$new" -ErrorAction SilentlyContinue
    $p, $held = Start-SetupThatStopsHalfway
    if (-not $p.WaitForExit(120000)) { $p.Kill() }
    if ($held) { $held.Dispose() }
    Remove-Item -Force "$uninstaller.$new" -ErrorAction SilentlyContinue
    Check ($p.ExitCode -eq 68) "${what}: the next setup exits 68 (got $($p.ExitCode))"
    $after = Get-EarlierFiles
    Check ($after -ceq $before) "${what}: files, task, entry and shortcuts are the right ones"
    if ($after -cne $before) { Write-Host "before:`n$before`nafter:`n$after" }
}

# The setup ended before Windows listed its version. The old files come back.
function Check-InterruptedThenRefused {
    Seed-EarlierVersion '{"mode":"lead"}'
    Confirm-StandIn
    $before = Get-EarlierFiles
    Stop-SetupHalfway
    Check-SetupRefused $before 'after a setup that ended before the entry'
    Install-App
    Check-NewFiles
}

# A setup of another version finished, and ended right before it removed the files of 2.3.0. This
# one is no reason to bring them back.
function Check-FinishedThenRefused {
    Seed-EarlierVersion '{"mode":"lead"}' -version '3.9.7'
    $before = Get-EarlierFiles
    New-Program '[assembly: System.Reflection.AssemblyFileVersion("2.3.0.0")] class P { static void Main() { } }' "$otherDir.exe"
    try { Copy-Item "$otherDir.exe" "$exe.$kept" } finally { Remove-Item -Force "$otherDir.exe" -ErrorAction SilentlyContinue }
    Set-Content -Path "$uninstaller.$kept" -Value 'the uninstaller of 2.3.0'
    Check ((Get-Item "$exe.$kept").VersionInfo.FileVersion -eq '2.3.0.0') 'seeded: the files of 2.3.0 beside a finished 3.9.7'
    Check-SetupRefused $before 'after a setup that ended after the entry'
    Check ((Get-Item $exe).VersionInfo.FileVersion -eq '3.9.7.0') 'the program is still the version 3.9.7'
    Install-App
    Check-NewFiles
}

# Whether the file has this name and these bytes.
function Check-File([string] $path, [string] $hash, [string] $what) {
    $got = if (Test-Path $path) { (Get-FileHash $path).Hash } else { 'no file' }
    Check ($got -eq $hash) "$what has its name and the same bytes (SHA-256 $got)"
}

# A setup that ended while it wrote the program: the first part of the real file, beside the kept one.
function Set-CutOffProgram([string] $oldUninstaller) {
    Stop-SetupHalfway
    # The next setup removes this one first of all, so it is no part of what has to stay. It also
    # gives the old uninstaller its name back before it looks at the program, so that is done here.
    Remove-Item -Force "$uninstaller.$new" -ErrorAction SilentlyContinue
    Move-Item "$uninstaller.$kept" $uninstaller
    Check-File $uninstaller $oldUninstaller 'seeded: the old uninstaller'
    $file = [IO.File]::Open($exe, 'Open', 'ReadWrite', 'None')
    try { $file.SetLength(1MB) } finally { $file.Dispose() }
    $version = (Get-Item $exe).VersionInfo.FileVersion
    Check (-not $version) "seeded: a program that was cut off has no version (got '$version')"
    Check (Test-Path "$exe.$kept") 'seeded: the program of 2.3.0 is beside it'
}

# A setup cannot use a file that another program holds. It ends with 68 and every file is there.
function Check-HeldFile([string] $path, [string] $what) {
    $before = Get-EarlierFiles
    $held = [IO.File]::Open($path, 'Open', 'Read', 'None')
    try { $got = Get-ExitCode $Installer @('/S') } finally { $held.Dispose() }
    Check ($got -eq 68) "a setup while $what is held exits 68 (got $got)"
    $after = Get-EarlierFiles
    Check ($after -ceq $before) "a setup while $what is held loses no file and changes none"
    if ($after -cne $before) { Write-Host "before:`n$before`nafter:`n$after" }
}

# A program that was cut off never keeps the user from an installation: the kept one comes back.
function Check-CutOffProgram {
    Seed-EarlierVersion '{"mode":"lead"}'
    Confirm-StandIn
    $before = Get-EarlierFiles
    $oldUninstaller = (Get-FileHash $uninstaller).Hash
    $oldProgram = (Get-FileHash $exe).Hash
    Set-CutOffProgram $oldUninstaller
    Check-HeldFile $exe 'the program'
    # Here the look at the program is good, and putting back the kept one is what fails.
    Check-HeldFile "$exe.$kept" 'the kept program'
    Check-File $uninstaller $oldUninstaller 'after both: the old uninstaller'
    Check-File "$exe.$kept" $oldProgram 'after both: the kept program'
    Check-SetupRefused $before 'after a program that was cut off'
    Check-File $uninstaller $oldUninstaller 'put back: the old uninstaller'
    Check-File $exe $oldProgram 'put back: the old program'

    Set-CutOffProgram $oldUninstaller
    Install-App
    Check-Installed
    Check-NewFiles
}

# Two setups at once: one installs. The other one stops, or comes after it.
function Check-TwoSetups {
    $both = foreach ($i in 1, 2) { Start-Process -FilePath $Installer -ArgumentList '/S' -PassThru }
    $both | ForEach-Object { $null = $_.Handle }
    $both | ForEach-Object { if (-not $_.WaitForExit(180000)) { $_.Kill() } }
    $codes = @($both | ForEach-Object { $_.ExitCode })
    Check ($codes -contains 0 -and @($codes | Where-Object { $_ -notin 0, 67 }).Count -eq 0) "two setups at once: one exits 0, the other 0 or 67 (got $($codes -join ' and '))"
    Check-NewFiles
}

# Another helper than $old runs, started by the task, and for so many seconds it is the only one.
function Check-HelperBack([int] $old, [string] $what, [int] $seconds) {
    $failedBefore = $script:failures.Count
    $deadline = (Get-Date).AddSeconds(30)
    do {
        Start-Sleep -Milliseconds 200
        $new = @(Get-AppProcess | Where-Object { $_.ProcessId -ne $old })
    } while ($new.Count -eq 0 -and (Get-Date) -lt $deadline)
    Check ($new.Count -eq 1) "${what}: the helper runs again (got $($new.Count))"
    $first = @($new | ForEach-Object ProcessId) -join ', '
    $seen = @{ $first = $true }
    $deadline = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $deadline) {
        $seen[(@(Get-AppProcess | ForEach-Object ProcessId | Sort-Object) -join ', ')] = $true
        Start-Sleep -Seconds 1
    }
    Check ($seen.Count -eq 1) "${what}: it stays the only one for $seconds seconds (seen: $(($seen.Keys | Sort-Object) -join ' | '))"
    $state = (Get-ScheduledTask -TaskPath $taskPath -TaskName $taskName).State
    Check ($state -eq 'Running') "${what}: its task runs (got $state)"
    if ($script:failures.Count -gt $failedBefore) { Show-State }
}

function Check-HelperTask {
    Seed-EarlierVersion '{"mode":"lead"}' -byTask
    Confirm-StandIn
    $held = [IO.File]::Open($exe, 'Open', 'Read', 'Read')
    try {
        $env:CPD_SETUP_CHECK_STOP = '1'
        foreach ($name in 'setup', 'uninstall') {
            $what = "$name while another program holds the file and the helper runs"
            $old = (Get-AppProcess)[0].ProcessId
            # The helper is another process afterwards.
            $before = (Get-EarlierVersion | Where-Object { $_ -notlike 'process *' }) -join "`n"
            $got = if ($name -eq 'setup') { Get-ExitCode $Installer @('/S') } else { Get-ExitCode $script:realUninstaller @('/S', "_?=$installDir") }
            Check ($got -eq 68) "${what}: it exits 68 (got $got)"
            Check-HelperBack $old $what 5
            $after = (Get-EarlierVersion | Where-Object { $_ -notlike 'process *' }) -join "`n"
            Check ($after -ceq $before) "${what}: files, task, entry and shortcuts are the same"
            if ($after -cne $before) { Write-Host "before:`n$before`nafter:`n$after" }
        }
    }
    finally {
        Remove-Item Env:CPD_SETUP_CHECK_STOP -ErrorAction SilentlyContinue
        $held.Dispose()
    }

    $old = (Get-AppProcess)[0].ProcessId
    Install-App
    Check-NewFiles
    # Longer than the minute after which Windows starts an ended helper again.
    Check-HelperBack $old 'after the upgrade' 90

    # First off, then stopped: Windows starts a task that is on again after its helper has ended.
    Disable-ScheduledTask -TaskPath $taskPath -TaskName $taskName | Out-Null
    Stop-ScheduledTask -TaskPath $taskPath -TaskName $taskName
    $deadline = (Get-Date).AddSeconds(20)
    while ((Get-AppProcess).Count -gt 0 -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    Check ((Get-AppProcess).Count -eq 0) 'seeded: the user switched the helper task off'
    Install-App
    Start-Sleep -Seconds 5
    $on = (Get-ScheduledTask -TaskPath $taskPath -TaskName $taskName).Settings.Enabled
    Check (-not $on -and (Get-AppProcess).Count -eq 0) "a helper task that was switched off stays off (switched on: $on, processes $((Get-AppProcess).Count))"

    # The uninstall after this finds a helper that its task has started.
    Enable-ScheduledTask -TaskPath $taskPath -TaskName $taskName | Out-Null
    Start-HelperTask
}

# The files of this setup, whole, and nothing beside them.
function Check-NewFiles {
    $files = (Get-ChildItem -Force $installDir | Sort-Object Name | ForEach-Object Name) -join ', '
    Check ($files -eq 'CashPilot Desktop.exe, uninstall.exe') "only the program and its uninstaller are in the folder (got $files)"
    foreach ($file in $exe, $uninstaller) {
        Check ((Get-FileHash $file).Hash -eq $script:newHash[$file]) "$(Split-Path -Leaf $file) is the one of this setup"
    }
}

# The task of the other copy waits, and Windows can start it at any time. So an uninstall that is to
# delete the data ends before it removes anything, and says which copy it is.
function Check-OtherTaskKeepsData([string] $copy) {
    New-Item -ItemType Directory -Force -Path (Join-Path $dataDir 'data'), (Join-Path $dataDir 'native') | Out-Null
    Set-Content -Path (Join-Path $dataDir 'config.json') -Value '{}'
    Set-Content -Path (Join-Path $dataDir 'native\state.json') -Value '{}'
    Set-Content -Path (Join-Path $dataDir 'data\keep-me.txt') -Value 'user data'
    $before = Get-DataFiles
    $answer = Join-Path $portableDir 'answer.txt'
    $got = Get-ExitCode $exe @('--uninstall-cleanup', '--delete-data', '--answer', "`"$answer`"")
    Check ($got -eq 4) "the cleanup leaves the data of another copy: it exits 4 (got $got)"
    $said = Get-Content -Raw -Encoding unicode $answer -ErrorAction SilentlyContinue
    Check ($said -and $said.Contains($copy)) "it names the other copy (said: $said)"
    $got = Get-ExitCode $uninstaller @('/S', '/DELETEDATA', "_?=$installDir")
    Check ($got -eq 67) "the uninstall leaves the data of another copy: it exits 67 (got $got)"
    $after = Get-DataFiles
    foreach ($file in $before.Keys) {
        Check ($after[$file] -eq $before[$file]) "$($file.Substring($dataDir.Length + 1)) stays while the task of another copy uses it"
    }
    Check ((Test-Path $exe) -and (Test-Path $uninstKey) -and (Test-Task)) 'the app, its entry and the task of the other copy stay'
    Remove-Item -Recurse -Force $dataDir
}

# The task starts a copy in another folder, which uses the same data folder.
function Check-OtherHelperStays {
    $other = $portableDir
    New-Item -ItemType Directory -Force -Path $other | Out-Null
    $copy = Join-Path $other 'CashPilot Desktop.exe'
    Copy-Item $exe $copy
    function Get-Copy { @(Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -and $_.ExecutablePath -ieq $copy } | ForEach-Object ProcessId) }
    try {
        $action = New-ScheduledTaskAction -Execute $copy -Argument '--daemon'
        $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
        Register-ScheduledTask -TaskPath $taskPath -TaskName $taskName -Action $action -Settings $settings -Force | Out-Null
        Check-OtherTaskKeepsData $copy
        & schtasks.exe /run /tn "$taskPath$taskName" | Out-Null
        $deadline = (Get-Date).AddSeconds(30)
        # The database comes last, when the app in the helper has started.
        $database = Join-Path $dataDir 'data\cashpilot-desktop.db'
        while (-not ((Test-HelperLock) -and (Test-Path $database)) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
        $before = (Get-Copy) -join ', '
        Check ($before -and (Test-HelperLock)) 'seeded: the helper of a copy in another folder runs'
        Uninstall-App @()
        Check (-not (Test-Path $installDir) -and -not (Test-Path $uninstKey)) 'the installed app is gone'
        Check (Test-Task) 'the helper task of the other copy stays'
        $after = (Get-Copy) -join ', '
        Check ($after -eq $before) "the helper of the other copy still runs (before $before, now $after)"
    }
    finally {
        Unregister-ScheduledTask -TaskPath $taskPath -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
        Get-Copy | ForEach-Object { Stop-Process -Id $_ -Force -ErrorAction SilentlyContinue; Wait-Process -Id $_ -Timeout 20 -ErrorAction SilentlyContinue }
    }
}

# The copy ends after the uninstaller has looked for it. What stays in the way is the file.
function Check-LateEnd($running) {
    $env:CPD_SETUP_CHECK_STOP = '1'
    try {
        $p = Start-Process -FilePath $script:realUninstaller -ArgumentList '/S', "_?=$installDir" -PassThru
        $null = $p.Handle
        $log = Join-Path $env:TEMP "cashpilot-stop-$($p.Id).txt"
        $deadline = (Get-Date).AddSeconds(30)
        do {
            Start-Sleep -Milliseconds 100
            $first = Get-Content -Raw $log -ErrorAction SilentlyContinue
        } while (-not $first -and (Get-Date) -lt $deadline)
        Check ($first -eq '4') "the uninstaller cannot tell whose copy runs (got $first)"
        # The handle from before the rule may still end it.
        $running.Kill()
        $running.WaitForExit()
        if (-not $p.WaitForExit(60000)) { $p.Kill() }
        Check ($p.ExitCode -eq 68) "uninstall while a copy ends late and another program holds the file: it exits 68 (got $($p.ExitCode))"
        Remove-Item -Force $log -ErrorAction SilentlyContinue
    }
    finally { Remove-Item Env:CPD_SETUP_CHECK_STOP -ErrorAction SilentlyContinue }
}

function Check-CannotReplace {
    # The earlier version is a program that only sleeps, so the uninstaller of this setup stands
    # beside it, from the install before.
    Copy-Item -Force $script:realUninstaller $uninstaller
    Set-ItemProperty -Path $uninstKey -Name 'UninstallString' -Value "`"$uninstaller`""
    Set-ItemProperty -Path $uninstKey -Name 'QuietUninstallString' -Value "`"$uninstaller`" /S"
    # Its task is there and switched on, but it did not start the program that runs. So nobody may
    # start the helper after a refusal: it would be one more process.
    $running = Get-Process -Id (Get-AppProcess)[0].ProcessId
    $held = $null
    try {
        [CashPilotCheck.Guard]::AllowNobody($running.Handle)
        $refused = $false
        try { Stop-Process -Id $running.Id -Force -ErrorAction Stop } catch { $refused = $true }
        Check ($refused -and -not $running.HasExited) 'seeded: a process that nobody may end'
        $failedBefore = $script:failures.Count
        Check-Blocked 67 'a copy cannot be ended'
        Check (-not $running.HasExited) 'the copy that cannot be ended still runs'
        if ($script:failures.Count -gt $failedBefore) {
            $end = if ($running.HasExited) { "ended with $($running.ExitCode) at $($running.ExitTime.ToString('HH:mm:ss.fff'))" } else { 'still runs' }
            Write-Host "the copy that cannot be ended: process $($running.Id) $end. It is $(Get-Date -Format 'HH:mm:ss.fff')"
            Show-State
        }
        # Others may read it, as this check does, and nobody may write or remove it.
        $held = [IO.File]::Open($exe, 'Open', 'Read', 'Read')
        Check-LateEnd $running
        Check-Blocked 68 'another program holds the file'
        Check-RegisteredBlocked 'another program holds the file'
        $held.Dispose()

        $held = [IO.File]::Open($uninstaller, 'Open', 'Read', 'Read')
        Check-Blocked 68 'another program holds the uninstaller'
        $held.Dispose()

        $held = [Threading.Mutex]::new($false, 'CashPilotDesktopSetup')
        Check-Blocked 67 'another setup works'
        $held.Dispose()
        $held = $null
        Check-EntryBlocked
        Check-SecondFileBlocked
    }
    finally {
        if ($held) { $held.Dispose() }
        if (-not $running.HasExited) { $running.Kill(); $running.WaitForExit() }
    }
    Check ((Get-Item $exe).VersionInfo.FileVersion -eq '2.3.0.0') 'the program is still the version 2.3.0'
    # The next setup replaces a copy that runs and can be ended.
    Start-Process -FilePath $exe -ArgumentList '--daemon' -WindowStyle Hidden | Out-Null
    Check ((Get-AppProcess).Count -eq 1) 'the earlier version runs again'
}

# The installer asks for no admin rights: its manifest says asInvoker.
$manifest = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Installer))
Check ($manifest -match 'requestedExecutionLevel\s+level="asInvoker"') 'the installer asks for no admin rights (asInvoker)'

Check-CommandLine

try {
    Start-Section 'round 1: install, then the default uninstall (keep earners and data)' {
        Check (-not (Test-Path $uninstKey)) 'nothing is installed before the test'
        $p = Start-Process -FilePath $WrongInstaller -ArgumentList '/S' -Wait -PassThru
        Check ($p.ExitCode -eq 65) "the setup for the other processor exits 65 (got $($p.ExitCode))"
        Check (-not (Test-Path $installDir) -and -not (Test-Path $uninstKey)) 'the setup for the other processor installs nothing'
        Seed-OldShortcuts
        Install-App
        Check-Installed
        Copy-Item -Force $uninstaller $script:realUninstaller
        $script:newHash = @{ $exe = (Get-FileHash $exe).Hash; $uninstaller = (Get-FileHash $uninstaller).Hash }
        # The installed app shows its page (it throws when it does not).
        & (Join-Path $PSScriptRoot 'open.ps1') -Application $exe

        New-Item -ItemType Directory -Force -Path (Join-Path $dataDir 'data') | Out-Null
        Set-Content -Path (Join-Path $dataDir 'config.json') -Value '{"firstRunComplete":true}'
        Set-Content -Path (Join-Path $dataDir 'data\keep-me.txt') -Value 'user data'
        # A fresh profile may have no RunOnce key yet; the app creates it the same way.
        if (-not (Test-Path $runOnceKey)) { New-Item -Path $runOnceKey -Force | Out-Null }
        Set-ItemProperty -Path $runOnceKey -Name $runOnceValue -Value "`"$exe`" --resume-setup"
        $action = New-ScheduledTaskAction -Execute $exe -Argument '--daemon'
        $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
        Register-ScheduledTask -TaskPath $taskPath -TaskName $taskName -Action $action -Trigger $trigger -Force | Out-Null
        Start-ScheduledTask -TaskPath $taskPath -TaskName $taskName
        $deadline = (Get-Date).AddSeconds(20)
        while ((Get-AppProcess).Count -eq 0 -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
        if ((Get-AppProcess).Count -eq 0) {
            # A logon task may not start in a CI session with no desktop. What the
            # uninstaller must deal with is the helper process itself, so start it the
            # way the task would.
            Write-Host 'note  the task did not start here; starting the helper directly'
            Start-Process -FilePath $exe -ArgumentList '--daemon' | Out-Null
            $deadline = (Get-Date).AddSeconds(20)
            while ((Get-AppProcess).Count -eq 0 -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
        }
        Check (Test-Task) 'seeded: the background helper task'
        Check ((Get-AppProcess).Count -gt 0) 'seeded: the helper runs from the install folder'
        Check (Test-RunOnce) "seeded: the RunOnce value $runOnceValue"

        Uninstall-App @()
        Check-AppGone
        Check (Test-Path (Join-Path $dataDir 'config.json')) 'the settings stay (the default keeps the data)'
        Check (Test-Path (Join-Path $dataDir 'data\keep-me.txt')) 'the data folder stays'
    }

    Start-Section 'an earlier version stays when the new one cannot do everything' {
        Seed-EarlierVersion '{"mode":"follower","pairingRevision":"r1"}'
        Confirm-StandIn
        Check-Refused 'its server gives it commands'
        Set-Content -Path (Join-Path $dataDir 'config.json') -Value '{'
        Confirm-StandIn
        Check-Refused 'its settings cannot be read'
    }

    Start-Section 'an earlier version that cannot be replaced, and then can' {
        Seed-EarlierVersion '{"mode":"lead"}'
        Confirm-StandIn
        Initialize-Guard
        Check-CannotReplace
        Install-App
        Check-Installed
        Check-NewFiles
        Check-TwoSetups
    }

    Start-Section 'the old program stays open briefly after the upgrade' {
        Check-BrieflyHeldProgram
    }

    Start-Section 'a setup that was ended halfway' {
        Check-Interrupted
    }

    Start-Section 'a setup that was ended halfway, and one that fails after it' {
        Check-InterruptedThenRefused
    }

    Start-Section 'a setup that finished and left the old files, and one that fails after it' {
        Check-FinishedThenRefused
    }

    Start-Section 'a program that was cut off, beside the old one' {
        Check-CutOffProgram
    }

    Start-Section 'the helper that its task started' {
        Check-HelperTask
        Uninstall-App @('/DELETEDATA')
        Check-AppGone
    }

    Start-Section 'the helper of a copy in another folder' {
        Install-App
        Check-OtherHelperStays
    }

    Start-Section 'round 2: install again, then uninstall with /REMOVEEARNERS /DELETEDATA' {
        Seed-OldShortcuts
        Install-App
        Check-Installed

        Check-StaysWhileOpen
        Uninstall-App @('/REMOVEEARNERS', '/DELETEDATA')
        Check-AppGone
        Check (-not (Test-Path $dataDir)) 'the data folder is gone (asked to delete the data)'
    }
}
finally {
    # The next step of the job begins from nothing too.
    try { Reset-Machine } catch { Check $false "after the last section: $_" }
    Remove-Item -Force $script:realUninstaller -ErrorAction SilentlyContinue
}

if ($script:failures.Count -gt 0) {
    Write-Host ''
    Write-Host "$($script:failures.Count) check(s) failed:"
    $script:failures | ForEach-Object { Write-Host "  - $_" }
    exit 1
}
Write-Host ''
Write-Host 'Every installer check passed.'
