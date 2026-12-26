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
!define DISPLAY_NAME "CashPilotClub Desktop"
!define PRODUCT_EXECUTABLE "CashPilot Desktop.exe"
!define UNINST_KEY_NAME "CashPilotDesktop"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${UNINST_KEY_NAME}"
!define HELPER_TASK "CashPilot\Helper"
## The exit code when the earlier version stays. winget shows a page for it (manifests/winget).
!define EXIT_EARLIER_VERSION_STAYS 66
## The application's exit code when the data are in use (uninstall.rs), and the uninstaller's own.
!define CLEANUP_IN_USE 4
!define EXIT_STILL_OPEN 67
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
# in each, from rust/crates/desktop-app/locales/desktop_messages.json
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

# 1 when the user asks the uninstaller to remove the earners, or the data.
Var RemoveEarners
Var DeleteData
Var RemoveEarnersBox
Var DeleteDataBox

# Stops every copy of the app that runs from the install folder, so its files can be
# replaced or deleted. It matches the full path, so a portable copy elsewhere keeps
# running. PowerShell reads the folder from an environment variable, so no character
# in the path can break the command.
!macro StopInstalledCopies
    System::Call 'Kernel32::SetEnvironmentVariable(t "CPD_SETUP_INSTDIR", t "$INSTDIR")'
    ${DisableX64FSRedirection}
    nsExec::Exec `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "$$p = Join-Path $$env:CPD_SETUP_INSTDIR '${PRODUCT_EXECUTABLE}'; Get-CimInstance Win32_Process | Where-Object { $$_.ExecutablePath -and $$_.ExecutablePath -ieq $$p } | ForEach-Object { Stop-Process -Id $$_.ProcessId -Force -ErrorAction SilentlyContinue; Wait-Process -Id $$_.ProcessId -Timeout 10 -ErrorAction SilentlyContinue }"`
    Pop $0
    ${EnableX64FSRedirection}
!macroend

# Removes the helper task when it starts the exe the uninstaller is about to delete.
# Cleanup keeps a task that serves another data folder, but with its exe gone it
# could start nothing. A task that starts another copy (the portable exe) stays.
!macro RemoveTaskOnThisCopy
    System::Call 'Kernel32::SetEnvironmentVariable(t "CPD_SETUP_INSTDIR", t "$INSTDIR")'
    ${DisableX64FSRedirection}
    nsExec::ExecToLog `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "$$p = Join-Path $$env:CPD_SETUP_INSTDIR '${PRODUCT_EXECUTABLE}'; $$t = Get-ScheduledTask -TaskPath '\CashPilot\' -TaskName 'Helper' -ErrorAction SilentlyContinue; if ($$t -and @($$t.Actions | Where-Object { $$_.Execute -and $$_.Execute.Trim([char]34) -ieq $$p }).Count -gt 0) { Unregister-ScheduledTask -TaskPath '\CashPilot\' -TaskName 'Helper' -Confirm:$$false }"`
    Pop $0
    ${EnableX64FSRedirection}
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
# that fails, a minute without an end. It is asked each time, because this setup cannot see an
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
    nsExec::Exec /TIMEOUT=60000 '"$PLUGINSDIR\check.exe" --check --upgrade --answer "$PLUGINSDIR\answer.txt"'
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

Section
    SetShellVarContext current

    !insertmacro StopUnlessMayReplace

    DetailPrint "$(CLOSING)"
    !insertmacro StopInstalledCopies

    SetOutPath $INSTDIR
    File "/oname=${PRODUCT_EXECUTABLE}" "${ARG_BINARY}"

    # The shortcuts carry the name people read. Installs before the rename made them
    # under INFO_PRODUCTNAME, so an upgrade removes those first.
    Delete "$SMPROGRAMS\${INFO_PRODUCTNAME}.lnk"
    Delete "$DESKTOP\${INFO_PRODUCTNAME}.lnk"
    CreateShortcut "$SMPROGRAMS\${DISPLAY_NAME}.lnk" "$INSTDIR\${PRODUCT_EXECUTABLE}"
    CreateShortcut "$DESKTOP\${DISPLAY_NAME}.lnk" "$INSTDIR\${PRODUCT_EXECUTABLE}"

    WriteUninstaller "$INSTDIR\uninstall.exe"

    SetRegView 64
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "DisplayName" "${DISPLAY_NAME}"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "DisplayVersion" "${INFO_PRODUCTVERSION}"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "Publisher" "${INFO_COMPANYNAME}"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${PRODUCT_EXECUTABLE}"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "URLInfoAbout" "https://github.com/GeiserX/CashPilot"
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
    WriteRegStr ${UNINST_ROOT} "${UNINST_KEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
    WriteRegDWORD ${UNINST_ROOT} "${UNINST_KEY}" "NoModify" 1
    WriteRegDWORD ${UNINST_ROOT} "${UNINST_KEY}" "NoRepair" 1
    ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
    IntFmt $0 "0x%08X" $0
    WriteRegDWORD ${UNINST_ROOT} "${UNINST_KEY}" "EstimatedSize" "$0"

    # An update stops a running background helper to replace the exe. Start it
    # again; with no helper registered, nothing happens.
    nsExec::Exec '"$SYSDIR\schtasks.exe" /query /tn "${HELPER_TASK}"'
    Pop $0
    ${If} $0 == 0
        nsExec::Exec '"$SYSDIR\schtasks.exe" /run /tn "${HELPER_TASK}"'
        Pop $0
    ${EndIf}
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
    ${NSD_CreateLabel} 12u 87u -12u 26u "$(OPTIONS_DELETEDATAHELP)"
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

    DetailPrint "$(CLOSING)"
    !insertmacro StopInstalledCopies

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
    # CashPilot is open from another folder, and it works on the data that were to go. They are
    # still there, so the application stays too: the user closes it and uninstalls again.
    ${If} $0 == ${CLEANUP_IN_USE}
        !insertmacro ReadAnswer
        ${If} $1 == ""
            StrCpy $1 "CashPilotClub is still open, so its data were kept. Close it, also its icon beside the clock, and then uninstall again."
        ${EndIf}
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

    !insertmacro RemoveTaskOnThisCopy
    Delete "$INSTDIR\${PRODUCT_EXECUTABLE}"
    Delete "$INSTDIR\uninstall.exe"
    # Not /r: the folder can be one the user picked, with other files in it.
    RMDir "$INSTDIR"

    Delete "$SMPROGRAMS\${DISPLAY_NAME}.lnk"
    Delete "$DESKTOP\${DISPLAY_NAME}.lnk"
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

    SetRegView 64
    DeleteRegKey ${UNINST_ROOT} "${UNINST_KEY}"
SectionEnd
