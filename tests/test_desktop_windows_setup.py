"""The Windows setup never says that it is installed while the old program file is still there.

NSIS goes on after a file that it cannot write, and in a silent setup nobody sees it. So the setup
and the uninstaller look at what they did, and stop with a code and a sentence. These checks read
the script. installer_check.ps1 runs the setup itself on Windows.
"""

import json
import re
from pathlib import Path

RUST = Path(__file__).resolve().parent.parent / "rust"
WINDOWS = RUST / "packaging/desktop/windows"
MESSAGES = RUST / "crates/desktop-app/locales/desktop_messages.json"


def script() -> list[str]:
    """The commands of project.nsi, one per line, without comments."""
    lines = (WINDOWS / "installer/project.nsi").read_text(encoding="utf-8").splitlines()
    return [line.strip() for line in lines if line.strip() and not line.lstrip().startswith("#")]


def block(start: str, end: str) -> list[str]:
    lines = script()
    assert lines.count(start) == 1, f"project.nsi has no {start}"
    first = lines.index(start) + 1
    return lines[first : lines.index(end, first)]


def first(lines: list[str], start: str) -> int:
    return next((i for i, line in enumerate(lines) if line.startswith(start)), len(lines))


def test_nobody_can_ignore_a_file_that_was_not_written():
    lines = script()
    files = [i for i, line in enumerate(lines) if line.startswith("File ")]
    assert files
    assert "AllowSkipFiles off" in lines[: files[0]], "NSIS offers Ignore, and takes it in a silent setup"
    assert "AllowSkipFiles on" not in lines
    assert not [line for line in lines if re.search(r"MB_\w*IGNORE", line)], "a box with an Ignore button"


def after(lines: list[str], *wanted: str) -> None:
    """These lines are there once each, in this order."""
    places = []
    for line in wanted:
        assert lines.count(line) == 1, f"{line} is there {lines.count(line)} times"
        places.append(lines.index(line))
    assert places == sorted(places), f"wrong order: {wanted}"


GIVE_UP = '!insertmacro GiveUp ${EXIT_FILE_BLOCKED} "$(FILEBLOCKED)"'
PROGRAM = '"${PRODUCT_EXECUTABLE}"'
UNINSTALLER = '"uninstall.exe"'


def test_nothing_changes_before_the_copies_are_stopped_and_checked():
    changes = ("Delete ", "RMDir ", "DeleteReg", "WriteReg", "CreateShortcut ", "Rename ")
    for name, sentence in (("Section", "STILLRUNNING"), ('Section "uninstall"', "STILLRUNNINGUNINSTALL")):
        own = block(name, "SectionEnd")
        stop = own.index("!insertmacro StopInstalledCopies")
        assert own[stop + 1] == f'!insertmacro StopIfStillInUse "$({sentence})"', (
            f"{name}: nobody looks if a copy still runs"
        )
        assert not [line for line in own[: stop + 1] if line.startswith(changes)], f"{name}: changes something first"
        assert own.index(f'!insertmacro OnlyOneAtATime "$({sentence})"') < first(own, "!insertmacro TidyUp ")
    # Before that only what an interrupted setup left goes, and never the last old program.
    tidy = block("!macro TidyUp NAME", "!macroend")
    assert [line for line in tidy if line.startswith("Delete ")] == [
        'Delete "$INSTDIR\\${NAME}.new"',
        'Delete "$INSTDIR\\${NAME}.old"',
    ]
    at = tidy.index('Delete "$INSTDIR\\${NAME}.old"')
    assert tidy[at - 3 : at] == [
        '${IfNot} ${FileExists} "$INSTDIR\\${NAME}"',
        '!insertmacro Rename "${NAME}.old" "${NAME}"',
        "${Else}",
    ]


def test_the_copies_are_ended_and_looked_for_again():
    stop = " ".join(block("!macro StopInstalledCopies", "!macroend"))
    for part in ("foreach ($$look in 0, 1)", "$$f -ieq $$p", "$$c.Kill()", "$$r = 3", "$$r = 4", "exit $$r"):
        assert part in stop, f"the stop lost {part}"


def test_powershell_has_a_limit_and_needs_no_command_from_a_module():
    lines = script()
    assert len([line for line in lines if "powershell.exe" in line]) == 1
    run = next(line for line in lines if "powershell.exe" in line)
    assert run.startswith("nsExec::ExecToLog /TIMEOUT=${LIMIT} ")
    uses = [line for line in lines if re.match(r"!insertmacro (PowerShell|WithHelperTask) ", line)]
    assert len(uses) == 6
    for line in [run, *uses]:
        code = line.split(' "', 1)[1]
        assert not re.search(r"\b[A-Z][a-z]+-[A-Z]\w+", code.replace("-Command", "")), f"looks for a module: {line}"
        assert re.search(r"/TIMEOUT=|(PowerShell|WithHelperTask) (\$R8|10000|\"\$\{LIMIT\}\") ", line), line
    assert "IntOp $StopEnd $R8 + 30000" in lines


def test_only_a_file_that_opens_for_writing_proves_that_nothing_runs():
    look = block("!macro LookIfFree NAME", "!macroend")
    assert look[0] == 'StrCpy $4 "in use"', "without a proof a copy counts as running"
    probe = first(look, "System::Call 'Kernel32::CreateFile(")
    # GENERIC_WRITE is what Windows refuses for a running program. DELETE alone it allows.
    assert int(re.search(r"i (0x[0-9a-f]+), i 7, p 0, i 3,", look[probe])[1], 16) & 0x40000000
    assert look[probe + 1 : probe + 12] == [
        "Pop $2",
        "${If} $1 != -1",
        "System::Call 'Kernel32::CloseHandle(p r1)'",
        "StrCpy $2 0",
        "${EndIf}",
        "${If} $2 == 0",
        "${OrIf} $2 == 2",
        "${OrIf} $2 == 3",
        'StrCpy $4 "free"',
        "${ExitFor}",
        "${EndIf}",
    ]
    assert look.count('StrCpy $4 "free"') == 1
    stop = block("!macro StopIfStillInUse STILL_RUNNING", "!macroend")
    assert stop[:6] == [
        "StrCpy $6 $0",
        'StrCpy $4 "in use"',
        "${If} $6 != 3",
        f"!insertmacro LookIfFree {PROGRAM}",
        "${EndIf}",
        '${If} $4 != "free"',
    ]
    assert stop.count('${If} $4 != "free"') == 2 and 'StrCpy $4 "free"' not in stop
    assert f"!insertmacro LookIfFree {UNINSTALLER}" in stop


def test_the_new_files_take_their_place_only_when_they_are_whole():
    own = block("Section", "SectionEnd")
    written = own.index("ClearErrors")
    assert own[written : written + 9] == [
        "ClearErrors",
        "SetOverwrite try",
        'File "/oname=$INSTDIR\\${PRODUCT_EXECUTABLE}.new" "${ARG_BINARY}"',
        "SetOverwrite on",
        'WriteUninstaller "$INSTDIR\\uninstall.exe.new"',
        "${If} ${Errors}",
        GIVE_UP,
        "${EndIf}",
        "SetRegView 64",
    ], "nobody looks if the new files were written"
    after(
        own,
        "SetErrorLevel ${EXIT_FILE_BLOCKED}",
        "SetOverwrite try",
        "!insertmacro StopInstalledCopies",
        f"!insertmacro PutInPlace {PROGRAM}",
        f"!insertmacro PutInPlace {UNINSTALLER}",
        "!insertmacro PutBackAndGiveUp",
        'Delete "$INSTDIR\\${PRODUCT_EXECUTABLE}.old"',
        'Delete "$INSTDIR\\uninstall.exe.old"',
        "SetErrorLevel 0",
    )
    assert own[-1] == "SetErrorLevel 0"
    # Directly after the check, so that nobody starts the old program in between.
    check = own.index('!insertmacro StopIfStillInUse "$(STILLRUNNING)"')
    assert own[check + 1] == f"!insertmacro PutInPlace {PROGRAM}"
    assert block("!macro PutInPlace NAME", "!macroend")[-3:] == [
        "${If} $0 == 0",
        "!insertmacro PutBackAndGiveUp",
        "${EndIf}",
    ]
    back = block("!macro PutBackAndGiveUp", "!macroend")
    assert back[:2] == [f"!insertmacro PutBack {PROGRAM}", f"!insertmacro PutBack {UNINSTALLER}"]
    assert back[-1] == GIVE_UP


def test_the_setup_reads_the_entry_before_it_says_that_it_is_installed():
    own = block("Section", "SectionEnd")
    entry = own[own.index('StrCpy $4 ""') - 10 : own.index("!insertmacro PutBackAndGiveUp")]
    assert entry[0] == "ClearErrors" and all(line.startswith("WriteReg") for line in entry[1:10])
    assert not [line for line in entry[1:10] if "DisplayVersion" in line], "the version comes last"
    assert entry[10:12] == ['StrCpy $4 ""', "${IfNot} ${Errors}"]
    read = [line.split()[-1].strip('"') for line in entry if line.startswith("ReadRegStr ")]
    assert read == ["DisplayVersion", "InstallLocation", "UninstallString"]
    compared = entry[-7:-3]
    assert [line.split()[1] for line in compared[:3]] == ["$0", "$1", "$2"] and compared[3] == 'StrCpy $4 "listed"'
    assert entry[-1] == '${If} $4 != "listed"'


def test_the_uninstaller_removes_the_entry_last_and_only_when_the_files_are_gone():
    own = block('Section "uninstall"', "SectionEnd")
    program = own.index('Delete "$INSTDIR\\${PRODUCT_EXECUTABLE}"')
    assert own[program - 1 : program + 5] == [
        "ClearErrors",
        own[program],
        "${If} ${Errors}",
        "!insertmacro HelperAsBefore",
        GIVE_UP,
        "${EndIf}",
    ]
    at = own.index('Delete "$INSTDIR\\uninstall.exe"')
    assert own[at - 1 :] == [
        "ClearErrors",
        own[at],
        "${If} ${Errors}",
        '${AndIf} $EXEPATH != "$INSTDIR\\uninstall.exe"',
        GIVE_UP,
        "${EndIf}",
        'RMDir "$INSTDIR"',
        "SetRegView 64",
        'DeleteRegKey ${UNINST_ROOT} "${UNINST_KEY}"',
        'ReadRegStr $0 ${UNINST_ROOT} "${UNINST_KEY}" "UninstallString"',
        '${If} $0 != ""',
        GIVE_UP,
        "${EndIf}",
    ]


def test_the_helper_is_as_it_was_before_when_the_setup_gives_up():
    own = block('Section "uninstall"', "SectionEnd")
    after(
        own,
        "!insertmacro StartStopTime",
        "!insertmacro LookAtHelper",
        "!insertmacro SwitchHelperOff",
        "!insertmacro StopInstalledCopies",
        '!insertmacro StopIfStillInUse "$(STILLRUNNINGUNINSTALL)"',
    )
    in_use = own.index("${If} $0 == ${CLEANUP_IN_USE}")
    assert "!insertmacro HelperAsBefore" in own[in_use : own.index("Abort")]
    # Only a helper that this run stopped starts again: 11 and 13 say that it ran.
    back = block("!macro HelperAsBefore", "!macroend")
    run = first(back, 'StrCpy $R7 "$R7[void]$$t.Run(')
    assert back[run - 2 : run] == ["${If} $Helper == 11", "${OrIf} $Helper == 13"]
    assert not [line for line in script() if "/run" in line]
    stop = block("!macro StopIfStillInUse STILL_RUNNING", "!macroend")
    assert stop.count("!insertmacro HelperAsBefore") == 2


def test_giving_up_says_why_and_ends_with_a_code():
    assert block("!macro GiveUp CODE TEXT", "!macroend") == [
        'DetailPrint "${TEXT}"',
        "SetErrorLevel ${CODE}",
        "${IfNot} ${Silent}",
        'MessageBox MB_ICONSTOP|MB_OK "${TEXT}"',
        "${EndIf}",
        "Abort",
    ]
    lines = script()
    assert "!define EXIT_STILL_OPEN 67" in lines and "!define EXIT_FILE_BLOCKED 68" in lines
    messages = json.loads(MESSAGES.read_text(encoding="utf-8"))
    assert len(messages) == 20
    for key in ("stillRunning", "stillRunningUninstall", "fileBlocked"):
        texts = [table[f"installer.{key}"] for table in messages.values()]
        assert len(set(texts)) == 20, f"{key} is not translated everywhere"
        assert all("{dir}" in text if key == "fileBlocked" else "CashPilotClub" in text for text in texts)


def test_windows_runs_the_setup_against_a_copy_that_cannot_be_replaced():
    check = (WINDOWS / "installer_check.ps1").read_text(encoding="utf-8")
    assert re.search(r"(?m)^    Check-CannotReplace\n    Install-App\n    Check-Installed\n    Check-NewFiles$", check)
    for part in (
        "Check-Blocked 67 'a copy cannot be ended'",
        "Check-Blocked 68 'another program holds the file'",
        "Check-RegisteredBlocked 'another program holds the file'",
        "Check-Blocked 68 'another program holds the uninstaller'",
        "Check-Blocked 67 'another setup works'",
        "        Check-EntryBlocked\n",
        "        Check-SecondFileBlocked\n",
        "    Check-TwoSetups\n    Check-HelperTask\n",
        "QuietUninstallString) + $flags",
    ):
        assert part in check, f"installer_check.ps1 lost {part}"
