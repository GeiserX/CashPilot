Unicode true

####
## The CashPilotClub Desktop installer and uninstaller for Windows (ledger L27).
##
## Ported from CashPilot-Desktop build/windows/installer/project.nsi at 9aeb83bc,
## with the Wails macros replaced by plain NSIS. Compile it from this folder:
##   makensis -DARG_ARCH=amd64 -DARG_BINARY="<path>\CashPilot Desktop.exe" -DINFO_PRODUCTVERSION=4.0.0 ^
##            -DOUTFILE="<path>\CashPilot-Desktop-windows-amd64-setup.exe" project.nsi
##
## The install is per user, with no admin prompt: the app goes to
## %LOCALAPPDATA%\Programs\CashPilot Desktop and its Apps & Features entry to HKCU,
## the same folder and entry as 2.x, so the 4.0 setup installs over a 2.x install.
## It asks the new application first if it may (StopUnlessMayReplace).
## The new files are written beside the old ones, and take their place only when no copy
## runs any more. The old ones stay beside them until Windows lists the new version. So a setup
## that cannot finish leaves the installed version as it was, and the next setup repairs what an
## interrupted one left.
## The app keeps its data in %APPDATA%\CashPilot Desktop whichever copy runs, so a
## user of the portable exe keeps everything after installing.
##
## The uninstaller runs the app with --uninstall-cleanup first. That removes the
## background helper's Scheduled Task and the RunOnce value and, when the user asks,
## the earners (with their firewall rules) and the data. Then it removes the files,
## the shortcuts and the entry. installer_check.ps1 checks it on a CI runner.
##
## WebView2: like the Tauri configuration (webviewInstallMode skip), setup does not
## install it. Windows 11 ships it, and current Windows 10 gets it from Windows Update.
####
!define INFO_COMPANYNAME "GeiserX"
!define INFO_PRODUCTNAME "CashPilot Desktop"
## The name people read. INFO_PRODUCTNAME stays "CashPilot Desktop" on purpose: it
## names the install folder, and changing it would leave the old folder behind.
!define DISPLAY_NAME "CashPilot Club Desktop"
!define PRODUCT_EXECUTABLE "CashPilot Desktop.exe"
!define UNINST_KEY_NAME "CashPilotDesktop"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINST_KEY_NAME}"
## The exit code when the earlier version stays. winget shows a page for it (manifests/winget).
!define EXIT_EARLIER_VERSION_STAYS 66
## The application's exit code when the data are in use (uninstall.rs), and the one of the setup
## and the uninstaller when CashPilotClub is still open or cannot be closed.
!define CLEANUP_IN_USE 4
!define EXIT_STILL_OPEN 67
## The setup or the uninstaller could not write, replace or remove a program file.
!define EXIT_FILE_BLOCKED 68
!define INFO_COPYRIGHT "GeiserX, GPL-3.0-or-later"
## The Tauri identifier in rust/apps/desktop/tauri.conf.json. WebView2 keeps the Rust
## app's browser data in %LOCALAPPDATA%\<identifier>, shared by the installed and
## the portable copy (the CI check compares the two).
!define TAURI_IDENTIFIER "com.wails.cashpilot-desktop"

!ifndef ARG_BINARY
    !error "Pass -DARG_BINARY=<path to CashPilot Desktop.exe>"
!endif
!ifndef INFO_PRODUCTVERSION
    !error "Pass -DINFO_PRODUCTVERSION=<MAJOR.MINOR.PATCH>"
!endif
!ifndef ARG_ARCH
    !error "Pass -DARG_ARCH=amd64 or -DARG_ARCH=arm64, the processor ARG_BINARY is built for"
!endif
!if "${ARG_ARCH}" == "amd64"
    !define IS_THIS_PC "IsNativeAMD64"
    !define PROCESSOR "x64"
!else if "${ARG_ARCH}" == "arm64"
    !define IS_THIS_PC "IsNativeARM64"
    !define PROCESSOR "Arm64"
!else
    !error "ARG_ARCH is ${ARG_ARCH}, expected amd64 or arm64"
!endif
!ifndef OUTFILE
    !define OUTFILE "CashPilot-Desktop-windows-${ARG_ARCH}-setup.exe"
!endif

RequestExecutionLevel user

!include "LogicLib.nsh"
!include "nsDialogs.nsh"
!include "x64.nsh"
!include "FileFunc.nsh"

# The version information must consist of 4 parts.
VIProductVersion "${INFO_PRODUCTVERSION}.0"
VIFileVersion    "${INFO_PRODUCTVERSION}.0"

VIAddVersionKey "CompanyName"     "${INFO_COMPANYNAME}"
VIAddVersionKey "FileDescription" "${DISPLAY_NAME} Installer"
VIAddVersionKey "ProductVersion"  "${INFO_PRODUCTVERSION}"
VIAddVersionKey "FileVersion"     "${INFO_PRODUCTVERSION}"
VIAddVersionKey "LegalCopyright"  "${INFO_COPYRIGHT}"
VIAddVersionKey "ProductName"     "${DISPLAY_NAME}"

ManifestDPIAware true

# NSIS offers "Ignore" for a file that it cannot write, and takes it in a silent setup. The
# setup would go on without the file and say that it is installed.
AllowSkipFiles off

!include "MUI2.nsh"

!define MUI_ICON "${__FILEDIR__}\..\..\..\..\apps\desktop\icons\icon.ico"
!define MUI_UNICON "${__FILEDIR__}\..\..\..\..\apps\desktop\icons\icon.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${PRODUCT_EXECUTABLE}"
!define MUI_FINISHPAGE_RUN_TEXT "$(FINISHRUN)"
!define MUI_UNFINISHPAGE_NOAUTOCLOSE

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

UninstPage custom un.OptionsPage un.OptionsPageLeave
!insertmacro MUI_UNPAGE_INSTFILES

# Every language NSIS has of the 20 the app ships, and the installer's own strings
# in each, from the messages compiled into the Desktop app
# (cargo run -p cashpilot-desktop-shell --bin desktop-nsis-i18n). NSIS picks the
# Windows display language, and English when it has no match.
!include "${__FILEDIR__}\i18n.nsh"

Name "${DISPLAY_NAME}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\${INFO_PRODUCTNAME}"
# An upgrade goes to the folder the last install recorded, so a custom folder is
# updated in place and keeps its Apps & Features entry. The page can still change it.
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
ShowInstDetails show
ShowUninstDetails show
BrandingText "${DISPLAY_NAME} ${INFO_PRODUCTVERSION}"

!define UNINST_ROOT HKCU

# The names of the files beside the installed ones. Nobody else gives a file such a name, so what
# has it is from this setup.
!define KEPT "cashpilot-setup-old"
!define NEW "cashpilot-setup-new"

# 1 when the user asks the uninstaller to remove the earners, or the data.
Var RemoveEarners
Var DeleteData
Var RemoveEarnersBox
Var DeleteDataBox

# The one setup or uninstaller that works: the handle of the mutex.
Var OneAtATime
# 1 when this setup writes into the install folder.
Var Staged
# The texts of the entry that this setup writes, all but the version, which comes last.
!macro EachText DO
    !insertmacro ${DO} "DisplayName"
    !insertmacro ${DO} "Publisher"
    !insertmacro ${DO} "DisplayIcon"
    !insertmacro ${DO} "InstallLocation"
    !insertmacro ${DO} "URLInfoAbout"
    !insertmacro ${DO} "UninstallString"
    !insertmacro ${DO} "QuietUninstallString"
!macroend
# What they were before. OldUninstallString is empty when nothing was installed.
!macro KeepRoom TEXT
    Var Old${TEXT}
!macroend
!insertmacro EachText KeepRoom
Var OldDisplayVersion
# The time at which stopping the copies has to be over.
Var StopEnd
# The helper task that starts the program in the install folder, before this run touched it:
# 10 it waits, 12 it waits and is switched on, 11 and 13 the same while the helper runs.
# Anything else: there is no such task, or nobody knows.
Var Helper
# 1 when the uninstaller switched the task off.
Var HelperOff

# A second setup or uninstaller would take away the files of the first one. Windows forgets the
# mutex when the program that has it ends, whatever ends it.
!macro OnlyOneAtATime STILL_RUNNING
    System::Call 'Kernel32::CreateMutex(p 0, i 0, t "${UNINST_KEY_NAME}Setup") p.r1 ?e'
    Pop $2
    # 183 is ERROR_ALREADY_EXISTS.
    ${If} $1 == 0
    ${OrIf} $2 == 183
        System::Call 'Kernel32::CloseHandle(p r1)'
        !insertmacro GiveUp ${EXIT_STILL_OPEN} "${STILL_RUNNING}"
    ${EndIf}
    StrCpy $OneAtATime $1
!macroend

# All steps that stop the copies have 30 seconds together. $R8 is what is left, MOST at most.
!macro StartStopTime
    System::Call 'Kernel32::GetTickCount() i.R8'
    IntOp $StopEnd $R8 + 30000
!macroend
!macro StopTimeLeft MOST
    System::Call 'Kernel32::GetTickCount() i.R8'
    IntOp $R8 $StopEnd - $R8
    ${If} $R8 > ${MOST}
        StrCpy $R8 ${MOST}
    ${ElseIf} $R8 < 1
        StrCpy $R8 1
    ${EndIf}
!macroend

# Runs a line of PowerShell, for LIMIT milliseconds at most. $0 is its exit code. The folder is in
# an environment variable, so no character in the path can break the line. The lines use no
# PowerShell command, only .NET: for the first command PowerShell can look through every
# installed module, and that took 22 to 31 seconds on a PC with an Arm processor.
!macro PowerShell LIMIT LINE
    System::Call 'Kernel32::SetEnvironmentVariable(t "CPD_SETUP_INSTDIR", t "$INSTDIR")'
    ${DisableX64FSRedirection}
    nsExec::ExecToLog /TIMEOUT=${LIMIT} `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "$$p = [IO.Path]::Combine($$env:CPD_SETUP_INSTDIR, '${PRODUCT_EXECUTABLE}'); ${LINE}"`
    Pop $0
    ${EnableX64FSRedirection}
!macroend

# Does something with the helper task ($t in the folder $f), when it starts the program in the
# install folder. A task that starts another copy (the portable exe) is not touched.
!macro WithHelperTask LIMIT DO
    !insertmacro PowerShell "${LIMIT}" "try { $$s = [Activator]::CreateInstance([type]::GetTypeFromProgID('Schedule.Service')); $$s.Connect(); $$f = $$s.GetFolder('\CashPilot'); $$t = $$f.GetTask('Helper'); foreach ($$a in $$t.Definition.Actions) { if (([string]$$a.Path).Trim([char]34) -ieq $$p) { ${DO}; exit 0 } } } catch { exit 1 }; exit 0"
!macroend

!macro LookAtHelper
    !insertmacro StopTimeLeft 10000
    # 4 is TASK_STATE_RUNNING.
    !insertmacro WithHelperTask $R8 "exit (10 + [int]($$t.State -eq 4) + 2 * [int]$$t.Enabled)"
    StrCpy $Helper $0
!macroend

# The task starts the helper again every few minutes, and the uninstaller needs longer than that
# with many earners.
!macro SwitchHelperOff
    ${If} $Helper == 12
    ${OrIf} $Helper == 13
        StrCpy $HelperOff 1
        !insertmacro StopTimeLeft 10000
        !insertmacro WithHelperTask $R8 "$$t.Enabled = $$false; $$t.Stop(0)"
    ${EndIf}
!macroend

# The helper is as it was before: its task switched on, and running when this run stopped it. A
# task that the user switched off stays off, and Windows does not start it.
!macro HelperAsBefore
    StrCpy $R7 ""
    ${If} $HelperOff == 1
        StrCpy $R7 "$$t.Enabled = $$true; "
    ${EndIf}
    ${If} $Helper == 11
    ${OrIf} $Helper == 13
        StrCpy $R7 "$R7[void]$$t.Run($$null)"
    ${EndIf}
    ${If} $R7 != ""
        !insertmacro WithHelperTask 10000 "$R7"
    ${EndIf}
!macroend

# Stops every copy of the app that runs from the install folder, so its files can be
# replaced or deleted. It matches the full path, so a portable copy elsewhere keeps
# running. Then it looks again. $0 is 0 only when no copy runs, 3 when a copy still runs, 4 when a
# program with the name of the app does not show its folder. Anything else is a PowerShell that
# failed or took too long.
!macro StopInstalledCopies
    !insertmacro StopTimeLeft 30000
    # The task may already be stopping the helper. Give it a second even if its path is gone
    # or Kill throws. Only a successful Kill gets the full ten seconds.
    !insertmacro PowerShell $R8 "foreach ($$look in 0, 1) { $$r = 0; foreach ($$c in [Diagnostics.Process]::GetProcessesByName([IO.Path]::GetFileNameWithoutExtension($$p))) { $$f = ''; try { $$f = $$c.MainModule.FileName } catch { }; if ($$look -eq 0) { $$ms = 1000; if ($$f -ieq $$p) { try { $$c.Kill(); $$ms = 10000 } catch { } } elseif ($$f) { continue }; try { [void]$$c.WaitForExit($$ms) } catch { } } elseif ($$f -ieq $$p) { $$r = 3 } elseif (-not $$f -and $$r -eq 0) { $$r = 4 } } }; exit $$r"
    # A silent run has no details window. Let installer_check.ps1 read this step's own result.
    ReadEnvStr $1 CPD_SETUP_CHECK_STOP
    ${If} $1 == 1
        System::Call 'Kernel32::GetCurrentProcessId() i.r1'
        FileOpen $2 "$TEMP\cashpilot-stop-$1.txt" w
        FileWrite $2 "$0"
        FileClose $2
    ${EndIf}
!macroend

# Puts "free" into $4 when a file can be replaced and removed. Windows opens the file of a running
# program for nobody who wants to write, whoever started it. So for the program this is the proof
# that no copy runs, also when StopInstalledCopies does not know. Nothing is written to it. A
# virus scanner can hold a file for a moment, so this waits up to 10 seconds.
!macro LookIfFree NAME
    StrCpy $4 "in use"
    # A file that is only marked read-only is not in use. The mark comes back after the look.
    System::Call 'Kernel32::GetFileAttributes(t "$INSTDIR\${NAME}") i.r5'
    SetFileAttributes "$INSTDIR\${NAME}" NORMAL
    ${For} $3 1 20
        # GENERIC_WRITE and DELETE, shared with everybody, only an existing file.
        System::Call 'Kernel32::CreateFile(t "$INSTDIR\${NAME}", i 0x40010000, i 7, p 0, i 3, i 0, p 0) p.r1 ?e'
        Pop $2
        ${If} $1 != -1
            System::Call 'Kernel32::CloseHandle(p r1)'
            StrCpy $2 0
        ${EndIf}
        # 2 and 3: there is no such file or folder.
        ${If} $2 == 0
        ${OrIf} $2 == 2
        ${OrIf} $2 == 3
            StrCpy $4 "free"
            ${ExitFor}
        ${EndIf}
        !insertmacro StopTimeLeft 500
        ${If} $R8 < 500
            ${ExitFor}
        ${EndIf}
        Sleep 500
    ${Next}
    ${If} $5 != -1
        System::Call 'Kernel32::SetFileAttributes(t "$INSTDIR\${NAME}", i r5)'
    ${EndIf}
!macroend

# Ends with STILL_RUNNING when a copy runs after StopInstalledCopies, before anything is changed.
!macro StopIfStillInUse STILL_RUNNING
    StrCpy $6 $0
    StrCpy $4 "in use"
    ${If} $6 != 3
        !insertmacro LookIfFree "${PRODUCT_EXECUTABLE}"
    ${EndIf}
    ${If} $4 != "free"
        # 4 may be a helper that was still ending. Ten seconds later it can be gone, and then
        # another program holds the file.
        ${If} $6 == 4
            !insertmacro StopInstalledCopies
            StrCpy $6 $0
        ${EndIf}
        !insertmacro HelperAsBefore
        ${If} $6 == 0
            !insertmacro GiveUp ${EXIT_FILE_BLOCKED} "$(FILEBLOCKED)"
        ${Else}
            !insertmacro GiveUp ${EXIT_STILL_OPEN} "${STILL_RUNNING}"
        ${EndIf}
    ${EndIf}
    # With "_?=" the uninstaller runs from the install folder itself, and its file stays there.
    ${If} $EXEPATH != "$INSTDIR\uninstall.exe"
        !insertmacro LookIfFree "uninstall.exe"
        ${If} $4 != "free"
            !insertmacro HelperAsBefore
            !insertmacro GiveUp ${EXIT_FILE_BLOCKED} "$(FILEBLOCKED)"
        ${EndIf}
    ${EndIf}
!macroend

!macro GiveUp CODE TEXT
    DetailPrint "${TEXT}"
    SetErrorLevel ${CODE}
    ${IfNot} ${Silent}
        MessageBox MB_ICONSTOP|MB_OK "${TEXT}"
    ${EndIf}
    Abort
!macroend

# Renames a file in the install folder, over the one that has the name. $0 is 0 when it could not.
!macro Rename FROM TO
    ${For} $3 1 4
        # 1 is MOVEFILE_REPLACE_EXISTING.
        System::Call 'Kernel32::MoveFileEx(t "$INSTDIR\${FROM}", t "$INSTDIR\${TO}", i 1) i.r0'
        ${If} $0 != 0
            ${ExitFor}
        ${EndIf}
        Sleep 500
    ${Next}
!macroend

# A scanner can still hold the old file. Once the upgrade or removal is complete, a file
# that stays until the next setup does not change the result.
!macro DeleteKept NAME
    ${For} $3 1 4
        ClearErrors
        Delete "$INSTDIR\${NAME}.${KEPT}"
        ${IfNot} ${Errors}
        ${OrIf} $3 == 4
            ${ExitFor}
        ${EndIf}
        Sleep 500
    ${Next}
    ClearErrors
!macroend

# A setup that was interrupted left its files here. What it had not installed yet goes, and a file
# that it took away comes back.
!macro Repair NAME
    Delete "$INSTDIR\${NAME}.${NEW}"
    ${IfNot} ${FileExists} "$INSTDIR\${NAME}"
    ${AndIf} ${FileExists} "$INSTDIR\${NAME}.${KEPT}"
        !insertmacro Rename "${NAME}.${KEPT}" "${NAME}"
    ${EndIf}
!macroend

# The kept files of an interrupted setup, when no copy runs any more. They go only when that setup
# had finished: both files are there, and Windows lists the version of the program that stands here.
# The version of this setup says nothing about that: it can be a later one. Otherwise the kept files
# come back, so that PutBack never has only half of an earlier version. The program comes back
# last: as long as it is the new one, its version says that the rest has to come back too.
# A setup that finished leaves a whole program. One without a version was cut off while it was
# written, so the kept files come back then too.
!macro TidyUp
    ${If} ${FileExists} "$INSTDIR\${PRODUCT_EXECUTABLE}.${KEPT}"
    ${OrIf} ${FileExists} "$INSTDIR\uninstall.exe.${KEPT}"
        StrCpy $4 ""
        ${If} ${FileExists} "$INSTDIR\${PRODUCT_EXECUTABLE}"
            !insertmacro InstalledVersion
            ReadRegStr $0 ${UNINST_ROOT} "${UNINST_KEY}" "DisplayVersion"
            ReadRegStr $1 ${UNINST_ROOT} "${UNINST_KEY}" "InstallLocation"
            ${If} $5 != ""
            ${AndIf} $0 == $5
            ${AndIf} $1 == "$INSTDIR"
            ${AndIf} ${FileExists} "$INSTDIR\uninstall.exe"
                StrCpy $4 "finished"
            ${EndIf}
        ${EndIf}
        !insertmacro TidyUpFile "uninstall.exe"
        !insertmacro TidyUpFile "${PRODUCT_EXECUTABLE}"
    ${EndIf}
!macroend

# Puts the version of the program in the install folder into $5, as the entry has it: 4.0.0. The
# file has four numbers, and the last one is always 0. "" when it cannot be read.
!macro InstalledVersion
    StrCpy $5 ""
    ClearErrors
    GetDLLVersion "$INSTDIR\${PRODUCT_EXECUTABLE}" $0 $1
    ${IfNot} ${Errors}
        IntOp $2 $0 >> 16
        IntOp $2 $2 & 0xFFFF
        IntOp $3 $0 & 0xFFFF
        IntOp $1 $1 >> 16
        IntOp $1 $1 & 0xFFFF
        StrCpy $5 "$2.$3.$1"
    ${EndIf}
!macroend

!macro TidyUpFile NAME
    ${If} ${FileExists} "$INSTDIR\${NAME}.${KEPT}"
        ${If} $4 == "finished"
            Delete "$INSTDIR\${NAME}.${KEPT}"
        ${Else}
            !insertmacro Rename "${NAME}.${KEPT}" "${NAME}"
        ${EndIf}
        ${If} ${FileExists} "$INSTDIR\${NAME}.${KEPT}"
            !insertmacro HelperAsBefore
            !insertmacro GiveUp ${EXIT_FILE_BLOCKED} "$(FILEBLOCKED)"
        ${EndIf}
    ${EndIf}
!macroend

# Puts the new file in the place of the old one, which stays beside it.
!macro PutInPlace NAME
    StrCpy $0 1
    ${If} ${FileExists} "$INSTDIR\${NAME}"
        !insertmacro Rename "${NAME}" "${NAME}.${KEPT}"
    ${EndIf}
    ${If} $0 != 0
        !insertmacro Rename "${NAME}.${NEW}" "${NAME}"
    ${EndIf}
    ${If} $0 == 0
        !insertmacro PutBackAndGiveUp
    ${EndIf}
!macroend

# The old file again, or no file when there was none. A file that stands beside its new one was not
# replaced.
!macro PutBack NAME
    ${If} ${FileExists} "$INSTDIR\${NAME}"
    ${AndIf} ${FileExists} "$INSTDIR\${NAME}.${NEW}"
        # Nothing to do.
    ${ElseIf} ${FileExists} "$INSTDIR\${NAME}.${KEPT}"
        !insertmacro Rename "${NAME}.${KEPT}" "${NAME}"
    ${Else}
        Delete "$INSTDIR\${NAME}"
    ${EndIf}
!macroend

!macro ReadText TEXT
    ReadRegStr $Old${TEXT} ${UNINST_ROOT} "${UNINST_KEY}" "${TEXT}"
!macroend
!macro TextBack TEXT
    ${If} $Old${TEXT} == ""
        DeleteRegValue ${UNINST_ROOT} "${UNINST_KEY}" "${TEXT}"
    ${Else}
        WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "${TEXT}" "$Old${TEXT}"
    ${EndIf}
!macroend

# Everything as it was before this setup: the entry, the files and the helper. In this order, and
# the program after its uninstaller, TidyUp goes on with it when it is interrupted.
!macro PutBackAndGiveUp
    ${If} $OldUninstallString == ""
        DeleteRegKey ${UNINST_ROOT} "${UNINST_KEY}"
    ${Else}
        !insertmacro TextBack "DisplayVersion"
        !insertmacro EachText TextBack
    ${EndIf}
    !insertmacro PutBack "uninstall.exe"
    !insertmacro PutBack "${PRODUCT_EXECUTABLE}"
    !insertmacro HelperAsBefore
    !insertmacro GiveUp ${EXIT_FILE_BLOCKED} "$(FILEBLOCKED)"
!macroend

# Puts the text that the application wrote for the user into $1. "" when there is none.
!macro ReadAnswer
    StrCpy $1 ""
    ClearErrors
    FileOpen $2 "$PLUGINSDIR\answer.txt" r
    ${IfNot} ${Errors}
        FileReadUTF16LE $2 $1
        FileClose $2
    ${EndIf}
!macroend

# An earlier version keeps this PC when it does something that this one cannot do yet. The
# application itself knows that, so it is asked from the setup's own temporary folder, before a
# copy is stopped and before anything is written. No answer counts as "no": a crash, a start
# that fails, two minutes without an end. It is asked each time, because this setup cannot see an
# earlier version that was never installed: somebody can open its program from any folder.
!macro StopUnlessMayReplace
    InitPluginsDir
    File "/oname=$PLUGINSDIR\check.exe" "${ARG_BINARY}"
    !insertmacro AskIfMayReplace
    # What this version does not have yet, for the user who changes to it.
    !insertmacro ReadAnswer
    ${If} $1 != ""
        DetailPrint "$1"
        ${If} ${Cmd} `MessageBox MB_ICONINFORMATION|MB_OKCANCEL "$1" /SD IDOK IDCANCEL`
            SetErrorLevel 1
            Abort
        ${EndIf}
        # The earlier version ran while the user read this, and can have changed something.
        ${IfNot} ${Silent}
            !insertmacro AskIfMayReplace
        ${EndIf}
    ${EndIf}
!macroend

!macro AskIfMayReplace
    # The wait below can be long, and nothing else in the list says what happens.
    DetailPrint "$(CHECKING)"
    nsExec::Exec /TIMEOUT=120000 '"$PLUGINSDIR\check.exe" --check --upgrade --answer "$PLUGINSDIR\answer.txt"'
    Pop $0
    ${If} $0 != 0
        StrCpy $1 ""
        ${If} $0 == 3
            !insertmacro ReadAnswer
        ${EndIf}
        ${If} $1 == ""
            StrCpy $1 "This setup could not find out if this version can do everything that your earlier version does here (result: $0). Nothing was changed. Start the setup again."
        ${EndIf}
        DetailPrint "$1"
        SetErrorLevel ${EXIT_EARLIER_VERSION_STAYS}
        ${IfNot} ${Silent}
            MessageBox MB_ICONSTOP|MB_OK "$1"
        ${EndIf}
        Abort
    ${EndIf}
!macroend

Function .onInit
    # Each setup accepts only the processor it is built for. Windows on Arm would run the
    # x64 application too, but slowly, and it has a setup of its own.
    ${IfNot} ${${IS_THIS_PC}}
        ${IfNot} ${Silent}
            MessageBox MB_ICONSTOP|MB_OK "This setup is for a Windows PC with an ${PROCESSOR} processor. Download the setup for this PC from https://github.com/GeiserX/CashPilot/releases"
        ${EndIf}
        SetErrorLevel 65
        Abort
    ${EndIf}
    SetRegView 64
FunctionEnd

# A setup that ended early leaves no new file and no empty folder. One that never began to write
# leaves the folder alone: the files can belong to another setup.
Function .onInstFailed
    ${If} $Staged == 1
        Delete "$INSTDIR\${PRODUCT_EXECUTABLE}.${NEW}"
        Delete "$INSTDIR\uninstall.exe.${NEW}"
        RMDir "$INSTDIR"
    ${EndIf}
FunctionEnd

Section
    SetShellVarContext current

    !insertmacro OnlyOneAtATime "$(STILLRUNNING)"
    # First of all, so that a program is there also when this setup then refuses.
    !insertmacro Repair "${PRODUCT_EXECUTABLE}"
    !insertmacro Repair "uninstall.exe"
    !insertmacro StopUnlessMayReplace

    # Before a copy is stopped, so a full disk stops nothing. NSIS ends the setup by itself when
    # it cannot write the whole file, with this code.
    SetErrorLevel ${EXIT_FILE_BLOCKED}
    StrCpy $Staged 1
    CreateDirectory "$INSTDIR"
    ClearErrors
    SetOverwrite try
    File "/oname=$INSTDIR\${PRODUCT_EXECUTABLE}.${NEW}" "${ARG_BINARY}"
    SetOverwrite on
    WriteUninstaller "$INSTDIR\uninstall.exe.${NEW}"
    ${If} ${Errors}
        !insertmacro GiveUp ${EXIT_FILE_BLOCKED} "$(FILEBLOCKED)"
    ${EndIf}

    SetRegView 64
    !insertmacro EachText ReadText
    !insertmacro ReadText "DisplayVersion"

    DetailPrint "$(CLOSING)"
    !insertmacro StartStopTime
    !insertmacro LookAtHelper
    !insertmacro StopInstalledCopies
    !insertmacro StopIfStillInUse "$(STILLRUNNING)"
    !insertmacro TidyUp
    !insertmacro PutInPlace "${PRODUCT_EXECUTABLE}"
    !insertmacro PutInPlace "uninstall.exe"

    # The version comes last. While something is missing, Windows goes on listing the old one.
    ClearErrors
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "DisplayName" "${DISPLAY_NAME}"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "Publisher" "${INFO_COMPANYNAME}"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${PRODUCT_EXECUTABLE}"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "URLInfoAbout" "https://github.com/GeiserX/CashPilot"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
    WriteRegDWORD ${UNINST_ROOT} "${UNINST_KEY}" "NoModify" 1
    WriteRegDWORD ${UNINST_ROOT} "${UNINST_KEY}" "NoRepair" 1
    StrCpy $4 ""
    ${IfNot} ${Errors}
        WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "DisplayVersion" "${INFO_PRODUCTVERSION}"
        ReadRegStr $0 ${UNINST_ROOT} "${UNINST_KEY}" "DisplayVersion"
        ReadRegStr $1 ${UNINST_ROOT} "${UNINST_KEY}" "InstallLocation"
        ReadRegStr $2 ${UNINST_ROOT} "${UNINST_KEY}" "UninstallString"
        ${If} $0 == "${INFO_PRODUCTVERSION}"
        ${AndIf} $1 == "$INSTDIR"
        ${AndIf} $2 == "$\"$INSTDIR\uninstall.exe$\""
            StrCpy $4 "listed"
        ${EndIf}
    ${EndIf}
    ${If} $4 != "listed"
        !insertmacro PutBackAndGiveUp
    ${EndIf}

    # From here on the new version is installed.
    !insertmacro DeleteKept "${PRODUCT_EXECUTABLE}"
    !insertmacro DeleteKept "uninstall.exe"
    ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
    IntFmt $0 "0x%08X" $0
    WriteRegDWORD ${UNINST_ROOT} "${UNINST_KEY}" "EstimatedSize" "$0"

    # The shortcuts start the app in this folder.
    SetOutPath $INSTDIR

    # The shortcuts carry the name people read. Earlier installs made them under
    # INFO_PRODUCTNAME (2.x) or CashPilotClub Desktop (4.0.x), so an upgrade removes both first.
    Delete "$SMPROGRAMS\${INFO_PRODUCTNAME}.lnk"
    Delete "$DESKTOP\${INFO_PRODUCTNAME}.lnk"
    Delete "$SMPROGRAMS\CashPilotClub Desktop.lnk"
    Delete "$DESKTOP\CashPilotClub Desktop.lnk"
    CreateShortcut "$SMPROGRAMS\${DISPLAY_NAME}.lnk" "$INSTDIR\${PRODUCT_EXECUTABLE}"
    CreateShortcut "$DESKTOP\${DISPLAY_NAME}.lnk" "$INSTDIR\${PRODUCT_EXECUTABLE}"

    !insertmacro HelperAsBefore
    System::Call 'Kernel32::CloseHandle(p $OneAtATime)'
    SetErrorLevel 0
SectionEnd

Function un.onInit
    StrCpy $RemoveEarners 0
    StrCpy $DeleteData 0
    # /REMOVEEARNERS and /DELETEDATA set the two answers for a silent uninstall (/S).
    # Without them a silent uninstall keeps the earners and the data.
    ${GetParameters} $R0
    ClearErrors
    ${GetOptions} $R0 "/REMOVEEARNERS" $R1
    ${IfNot} ${Errors}
        StrCpy $RemoveEarners 1
    ${EndIf}
    ClearErrors
    ${GetOptions} $R0 "/DELETEDATA" $R1
    ${IfNot} ${Errors}
        StrCpy $DeleteData 1
    ${EndIf}
FunctionEnd

# The one question the uninstaller asks: what to remove besides the app. Both boxes
# start empty, so the default keeps the earners and the data.
Function un.OptionsPage
    !insertmacro MUI_HEADER_TEXT "$(OPTIONS_TITLE)" "$(OPTIONS_SUBTITLE)"
    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
        Abort
    ${EndIf}
    # Arabic lays the page out right to left; $(^RTL) is 0 for the other languages.
    nsDialogs::SetRTL $(^RTL)

    ${NSD_CreateLabel} 0 0 100% 24u "$(OPTIONS_INTRO)"
    Pop $0

    ${NSD_CreateCheckbox} 0 30u 100% 12u "$(OPTIONS_REMOVEEARNERS)"
    Pop $RemoveEarnersBox
    ${NSD_CreateLabel} 12u 43u -12u 26u "$(OPTIONS_REMOVEEARNERSHELP)"
    Pop $0
    ${If} $RemoveEarners == 1
        ${NSD_Check} $RemoveEarnersBox
    ${EndIf}

    ${NSD_CreateCheckbox} 0 74u 100% 12u "$(OPTIONS_DELETEDATA)"
    Pop $DeleteDataBox
    ${NSD_CreateLabel} 12u 87u -12u 52u "$(OPTIONS_DELETEDATAHELP)"
    Pop $0
    ${If} $DeleteData == 1
        ${NSD_Check} $DeleteDataBox
    ${EndIf}

    # This page is the last one before the removal starts.
    GetDlgItem $0 $HWNDPARENT 1
    SendMessage $0 ${WM_SETTEXT} 0 "STR:$(OPTIONS_UNINSTALL)"

    nsDialogs::Show
FunctionEnd

Function un.OptionsPageLeave
    ${NSD_GetState} $RemoveEarnersBox $0
    ${If} $0 == ${BST_CHECKED}
        StrCpy $RemoveEarners 1
    ${Else}
        StrCpy $RemoveEarners 0
    ${EndIf}
    ${NSD_GetState} $DeleteDataBox $0
    ${If} $0 == ${BST_CHECKED}
        StrCpy $DeleteData 1
    ${Else}
        StrCpy $DeleteData 0
    ${EndIf}
FunctionEnd

Section "uninstall"
    SetShellVarContext current

    !insertmacro OnlyOneAtATime "$(STILLRUNNINGUNINSTALL)"
    !insertmacro Repair "${PRODUCT_EXECUTABLE}"
    !insertmacro Repair "uninstall.exe"

    DetailPrint "$(CLOSING)"
    !insertmacro StartStopTime
    !insertmacro LookAtHelper
    !insertmacro SwitchHelperOff
    !insertmacro StopInstalledCopies
    !insertmacro StopIfStillInUse "$(STILLRUNNINGUNINSTALL)"

    # What only the app knows about: the background helper, the RunOnce value, and
    # the earners and data when asked.
    StrCpy $1 '"$INSTDIR\${PRODUCT_EXECUTABLE}" --uninstall-cleanup'
    # The box promises the containers Desktop made go too. Their labels name no data
    # folder, so that is the daemon-wide choice, as Go's --remove-earners was.
    ${If} $RemoveEarners == 1
        StrCpy $1 "$1 --remove-earners --remove-all-desktop-containers"
    ${EndIf}
    ${If} $DeleteData == 1
        InitPluginsDir
        StrCpy $1 '$1 --delete-data --answer "$PLUGINSDIR\answer.txt"'
    ${EndIf}
    ${If} ${FileExists} "$INSTDIR\${PRODUCT_EXECUTABLE}"
        nsExec::ExecToLog $1
        Pop $0
    ${Else}
        StrCpy $0 "missing"
    ${EndIf}
    # CashPilot is open from another folder, or the helper task of another copy works on the data that
    # were to go. They are still there, so the application stays too. The answer says what to do.
    ${If} $0 == ${CLEANUP_IN_USE}
        !insertmacro ReadAnswer
        ${If} $1 == ""
            StrCpy $1 "CashPilot Club is still open, or another copy of it uses the same data, so the data were kept. Close it, also its icon beside the clock, and uninstall any other copy. Then uninstall again. Or uninstall without deleting the data."
        ${EndIf}
        StrCpy $6 $1
        !insertmacro HelperAsBefore
        StrCpy $1 $6
        DetailPrint "$1"
        SetErrorLevel ${EXIT_STILL_OPEN}
        ${IfNot} ${Silent}
            MessageBox MB_ICONEXCLAMATION|MB_OK "$1"
        ${EndIf}
        Abort
    ${EndIf}
    ${If} $0 != 0
        DetailPrint "$(CLEANUPFAILED)"
        SetErrorLevel 2
        ${IfNot} ${Silent}
            MessageBox MB_ICONEXCLAMATION|MB_OK "$(SOMEPARTSLEFT)"
        ${EndIf}
    ${EndIf}

    # While the program is there, its uninstaller and its entry stay, to try again.
    ClearErrors
    Delete "$INSTDIR\${PRODUCT_EXECUTABLE}"
    ${If} ${Errors}
        !insertmacro HelperAsBefore
        !insertmacro GiveUp ${EXIT_FILE_BLOCKED} "$(FILEBLOCKED)"
    ${EndIf}
    # Cleanup keeps a task that serves another data folder, but with its exe gone it could start
    # nothing.
    !insertmacro WithHelperTask 10000 "$$f.DeleteTask('Helper', 0)"
    # What an interrupted setup kept.
    !insertmacro DeleteKept "${PRODUCT_EXECUTABLE}"
    !insertmacro DeleteKept "uninstall.exe"

    Delete "$SMPROGRAMS\${DISPLAY_NAME}.lnk"
    Delete "$DESKTOP\${DISPLAY_NAME}.lnk"
    Delete "$SMPROGRAMS\CashPilotClub Desktop.lnk"
    Delete "$DESKTOP\CashPilotClub Desktop.lnk"
    Delete "$SMPROGRAMS\${INFO_PRODUCTNAME}.lnk"
    Delete "$DESKTOP\${INFO_PRODUCTNAME}.lnk"

    # 2.x WebView2 kept its cache in %APPDATA%\<exe name>. The app stores nothing
    # there, so the installed copy's cache always goes. The portable copy's goes with
    # the data, and so does the 4.0 browser data both copies share.
    # Never with an empty profile folder: the path would start at the drive root.
    ${If} $APPDATA != ""
        RMDir /r "$APPDATA\${PRODUCT_EXECUTABLE}"
        ${If} $DeleteData == 1
            RMDir /r "$APPDATA\CashPilot-Desktop-windows-amd64.exe"
            RMDir /r "$APPDATA\CashPilot-Desktop-windows-arm64.exe"
        ${EndIf}
    ${EndIf}
    ${If} $LOCALAPPDATA != ""
    ${AndIf} $DeleteData == 1
        RMDir /r "$LOCALAPPDATA\${TAURI_IDENTIFIER}"
    ${EndIf}

    # The uninstaller and the entry go last. Who finds the entry knows that something is left.
    ClearErrors
    Delete "$INSTDIR\uninstall.exe"
    ${If} ${Errors}
    ${AndIf} $EXEPATH != "$INSTDIR\uninstall.exe"
        !insertmacro GiveUp ${EXIT_FILE_BLOCKED} "$(FILEBLOCKED)"
    ${EndIf}
    # Not /r: the folder can be one the user picked, with other files in it.
    RMDir "$INSTDIR"
    SetRegView 64
    DeleteRegKey ${UNINST_ROOT} "${UNINST_KEY}"
    ReadRegStr $0 ${UNINST_ROOT} "${UNINST_KEY}" "UninstallString"
    ${If} $0 != ""
        !insertmacro GiveUp ${EXIT_FILE_BLOCKED} "$(FILEBLOCKED)"
    ${EndIf}
SectionEnd
