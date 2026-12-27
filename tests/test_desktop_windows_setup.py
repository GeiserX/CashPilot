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


def section(name: str) -> list[str]:
    """The commands of a section, with those of the macros that it uses."""
    lines = block(name, "SectionEnd")
    while uses := [i for i, line in enumerate(lines) if line.startswith("!insertmacro ")]:
        at = uses[0]
        macro = lines[at].split()[1]
        start = next(line for line in script() if re.match(rf"!macro {macro}\b", line))
        lines[at : at + 1] = block(start, "!macroend")
    return lines


def first(lines: list[str], start: str) -> int:
    return next((i for i, line in enumerate(lines) if line.startswith(start)), len(lines))


def test_nobody_can_ignore_a_file_that_was_not_written():
    lines = script()
    files = [i for i, line in enumerate(lines) if line.startswith("File ")]
    assert files
    assert "AllowSkipFiles off" in lines[: files[0]], "NSIS offers Ignore, and takes it in a silent setup"
    assert "AllowSkipFiles on" not in lines
    assert not [line for line in lines if re.search(r"MB_\w*IGNORE", line)], "a box with an Ignore button"


def test_the_answer_of_the_stop_is_used_before_anything_changes():
    changes = ("Delete ", "RMDir ", "DeleteReg", "WriteReg", "CreateShortcut ")
    for name, sentence in (("Section", "STILLRUNNING"), ('Section "uninstall"', "STILLRUNNINGUNINSTALL")):
        own = block(name, "SectionEnd")
        stop = own.index("!insertmacro StopInstalledCopies")
        assert own[stop + 1] == f'!insertmacro StopIfStillInUse "$({sentence})"', (
            f"{name}: nobody looks if a copy still runs"
        )
        whole = section(name)
        given_up = first(whole, "Abort")
        assert min(first(whole, change) for change in changes) > given_up, f"{name}: changes something first"


def test_only_a_file_that_opens_for_writing_proves_that_nothing_runs():
    look = block("!macro StopIfStillInUse STILL_RUNNING", "!macroend")
    assert look[0] == 'StrCpy $4 "in use"', "without a proof a copy counts as running"
    free = look.index('StrCpy $4 "free"')
    probe = first(look, "System::Call 'Kernel32::CreateFile(")
    # GENERIC_WRITE is what Windows refuses for a running program. DELETE alone it allows.
    assert int(re.search(r"i (0x[0-9a-f]+), i 7, p 0, i 3,", look[probe])[1], 16) & 0x40000000
    assert probe < free and look.count('StrCpy $4 "free"') == 1
    assert look[free - 3 : free] == ["${If} $2 == 0", "${OrIf} $2 == 2", "${OrIf} $2 == 3"]
    assert "!insertmacro StartHelperAgain" in look, "the helper that was stopped starts again"


def test_the_new_program_takes_its_place_only_when_it_is_whole():
    own = block("Section", "SectionEnd")
    written = own.index('File "/oname=$INSTDIR\\${PRODUCT_EXECUTABLE}.new" "${ARG_BINARY}"')
    stop = own.index("!insertmacro StopInstalledCopies")
    placed = own.index('!insertmacro PutInPlace "${PRODUCT_EXECUTABLE}"')
    assert own.index("SetErrorLevel ${EXIT_FILE_BLOCKED}") < written, "a full disk ends the setup with this code"
    assert "${If} ${Errors}" in own[written:stop], "nobody looks if the new files were written"
    assert written < stop < placed < first(own, "WriteRegStr ")
    assert own[-1] == "SetErrorLevel 0"
    place = block("!macro PutInPlace NAME", "!macroend")
    assert place[first(place, "System::Call 'Kernel32::MoveFileEx(") + 1] == "${If} $0 == 0"
    remove = block('Section "uninstall"', "SectionEnd")
    at = remove.index('Delete "$INSTDIR\\${PRODUCT_EXECUTABLE}"')
    assert remove[at - 1] == "ClearErrors" and remove[at + 1] == "${If} ${Errors}"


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
    assert re.search(r"(?m)^    Check-CannotReplace\n    Install-App$", check)
    assert "Check-Blocked 67 " in check and "Check-Blocked 68 " in check
