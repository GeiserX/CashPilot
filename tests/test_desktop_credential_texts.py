"""A text that says which entries of the Windows Credential Manager to delete also says which to keep.

An uninstall keeps the Secure VM, and so it keeps the passwords of that VM (keychain.rs). Their
entries start with the same name as the other ones of the app. Who deletes everything with that
name cannot sign in to the kept VM any more.
"""

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUST = ROOT / "rust"
ENTRIES = "CashPilot Desktop:"
RUNTIME = RUST / "crates/desktop-runtime"
LOCALES = RUST / "apps/desktop/frontend/src/locales"


def kept_entry() -> str:
    code = (RUNTIME / "src/keychain.rs").read_text(encoding="utf-8")
    return re.search(r'^pub const ACCOUNT_SECUREVM_PASSWORDS: &str = "(.+)";$', code, re.M)[1]


def texts() -> dict[str, list[str]]:
    """The texts that name the entries, for each file and language that has to have one."""
    places = {f"screens {file.stem}": json.loads(file.read_text("utf-8")).values() for file in LOCALES.glob("*.json")}
    built_in = json.loads((RUST / "crates/desktop-app/locales/desktop_messages.json").read_text("utf-8"))
    places |= {f"app {language}": table.values() for language, table in built_in.items()}
    setup = (RUST / "packaging/desktop/windows/installer/i18n.nsh").read_text("utf-8-sig")
    for language in re.findall(r"^LangString OPTIONS_TITLE \$\{LANG_(\w+)\} ", setup, re.M):
        places[f"setup {language}"] = re.findall(rf"^LangString \w+ \$\{{LANG_{language}\}} (.+)$", setup, re.M)
    places["UPGRADING.md"] = (ROOT / "UPGRADING.md").read_text("utf-8").splitlines()
    return {place: [text for text in all_of_it if ENTRIES in text] for place, all_of_it in places.items()}


def test_every_language_says_which_entries_to_keep():
    kept, found = kept_entry(), texts()
    # 20 languages, and NSIS has no Filipino.
    count = [len([place for place in found if place.startswith(start)]) for start in ("screens ", "app ", "setup ")]
    assert count == [20, 20, 19]
    assert [place for place, named in found.items() if not named] == [], "the text about the entries is gone"
    assert [place for place, named in found.items() for text in named if kept not in text] == []


def test_no_other_text_leaves_the_kept_entries_out():
    """The places above are all there are. A new one has to name the kept entries too."""
    kept = kept_entry()
    others = [RUNTIME / "locales/takeover_messages.json", ROOT / "README.md", *(ROOT / "docs").rglob("*.md")]
    others += (RUST / "packaging/desktop").rglob("*.md")
    for file in others:
        for line in file.read_text(encoding="utf-8").splitlines():
            assert ENTRIES not in line or kept in line, f"{file.relative_to(ROOT)}: {line[:200]}"
