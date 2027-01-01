"""Every text that a user of the Desktop reads says CashPilotClub.

Program files, folders, scheduled tasks, firewall rules, containers and package ids keep the
old name, because upgrades and running installations find them by it. ALLOWED is the whole
list of them, each with its reason. A new text with the old name fails here.
"""

import json
import re
from pathlib import Path

import yaml

RUST = Path(__file__).resolve().parent.parent / "rust"
DESKTOP = RUST / "apps/desktop"

# "joinCashPilot" and "notCashPilot" are names in the code, so a letter before it is no text.
OLD_NAME = re.compile(r"(?<![A-Za-z])Cash ?Pilot(?!Club)")

# What a text may hold, and why. Each one is cut out before the text is searched.
ALLOWED = {
    r"(github\.com/(repos/)?GeiserX|geiserx\.github\.io|githubusercontent\.com/GeiserX)/CashPilot\b(?!-)": "address of the project",
    r"CashPilot-Desktop-(?=$|[a-z$])": "download file names",
    r"(?<![\w-])CashPilot-Desktop-SHA256SUMS(?![\w-])": "file with the checksums of the downloads",
    r"\bGeiserX\.CashPilotDesktop\b|(?<=ProductCode: )CashPilotDesktop|(?<=NAME \")CashPilotDesktop": "package id and its key in the Apps list",
    r"CashPilot Desktop(?=\.exe|\.lnk)|(?<=mainBinaryName\": \")CashPilot Desktop|(?<=755 \")CashPilot Desktop|(?<=\.app/Contents/MacOS/)CashPilot Desktop(?=\"$)": "program file, and the shortcuts that setup replaces",
    r"(?<=INFO_PRODUCTNAME \")CashPilot Desktop": "folder of the program in setup",
    r"(?<=\$\\\")CashPilot Desktop:(?=\$\\\")": "entries in the Windows Credential Manager, as setup names them",
    r"C:(\\\\?)ProgramData\1CashPilot(-SecureVM-)?(?=$|[^A-Za-z-])": "folder of the Secure VM on Windows",
    r"/Library/(Application Support|Caches)/CashPilot(?=/)|Library/Caches/CashPilot(?=\"|$)": "folders on macOS",
    r"\\?CashPilot(\\\\?)(Helper|VMGuard)\b|(?<=GetFolder\(')\\CashPilot(?=')": "tasks in Task Scheduler",
    r"\bCashPilot-(VM|guard\.exe)": "virtual machine and its guard program",
    r"^CashPilotVM(-\{slug\})?$": "firewall group of the Secure VM",
    r"^CashPilot\.Desktop\.ServerCommands$|^Global\\\\CashPilotServerCommandsFirewall$|^CashPilot server commands; folder $": "id, lock and owner mark of the firewall rule",
    r"^CashPilot: (server commands \(TCP|block \{slug\} from private networks)": "firewall rules, as Windows Firewall lists them",
    r"The CashPilot server commands (firewall )?rule": "the message names that firewall rule",
    r"!?CashPilotResumeSetup|\$?CashPilotUserSid": "RunOnce value and variable of the Windows setup",
    r"^CashPilot: \{\} payout|^CashPilot: \{slug\} \{what\}": "Koinly export, the same bytes as from the server",
    r"^# CashPilot Desktop metrics": "answer for a monitoring program",
}

# The same for texts that only these files may hold. Anywhere else they are a title or a label.
ALLOWED_IN = {
    ("crates/desktop-app/src/traits/keychain.rs", r"^CashPilot Desktop$"): "folder of the keychain lock",
    (
        "crates/desktop-app/src/links.rs",
        r"^https://github\.com/GeiserX/CashPilot-Club/?$",
    ): "address of the project after a rename",
    (
        "crates/desktop-app/src/links.rs",
        r"^https://geiserx\.github\.io/CashPilot-Club/$",
    ): "address of the documentation after a rename",
    ("crates/desktop-fleet/src/hub.rs", r"^CashPilot Desktop$"): "mark that a server knows the Desktop by",
    (
        "crates/desktop-runtime/src/handover/texts.rs",
        r"^https://github\.com/GeiserX/CashPilot-Desktop/releases/latest$",
    ): "page of the earlier releases",
    ("crates/desktop-runtime/src/keychain.rs", r"^CashPilot Desktop$"): "keychain service",
    ("crates/desktop-runtime/src/paths.rs", r"^CashPilot Desktop$"): "data folder on Windows",
    (
        "crates/desktop-shell/src/release.rs",
        r"^https://github\.com/GeiserX/CashPilot-Club/releases/$",
    ): "address of the releases after a rename",
    (
        "crates/desktop-shell/src/release.rs",
        r"^GeiserX/CashPilot(-Club)?$",
    ): "repository in the answer of GitHub, before and after a rename",
    ("crates/securevm-windows/src/passwords.rs", r"^CashPilot Desktop$"): "keychain service",
    ("crates/collectors-live/src/transport.rs", r" CashPilot/4\.0$"): "User-Agent for the providers",
    ("../services/bandwidth/proxyrack.yml", r"CashPilotClub\|CashPilot"): "finds the lines of old containers too",
}

# Messages that name a thing the user finds under the old name. Each language may hold the name
# once, in these words, and nowhere else.
FIREWALL_RULE = {
    "ar": "قاعدة CashPilot",
    "de": "CashPilot-Regel",
    "en": "The CashPilot rule",
    "es": "La regla de CashPilot",
    "fil": "ang rule ng CashPilot",
    "fr": "La règle CashPilot",
    "hi": "CashPilot नियम",
    "id": "Aturan CashPilot",
    "it": "La regola di CashPilot",
    "ja": "CashPilot のルール",
    "ko": "CashPilot 규칙",
    "nl": "CashPilot-regel",
    "pl": "Reguła CashPilot",
    "pt-BR": "A regra do CashPilot",
    "ru": "Правило CashPilot",
    "th": "กฎของ CashPilot",
    "tr": "CashPilot kuralı",
    "uk": "Правило CashPilot",
    "vi": "Quy tắc của CashPilot",
    "zh-Hans": "CashPilot 规则",
}
TASK_FOLDER = {
    "ar": "جدولة المهام»، ثم CashPilot",
    "de": "Aufgabenplanungsbibliothek, CashPilot",
    "en": "Task Scheduler Library, CashPilot",
    "es": "Programador de tareas, CashPilot",
    "fil": "Task Scheduler Library, CashPilot",
    "fr": "Planificateur de tâches, CashPilot",
    "hi": "(Task Scheduler Library), CashPilot",
    "id": "Pustaka Penjadwal Tugas, CashPilot",
    "it": "Utilità di pianificazione, CashPilot",
    "ja": "「タスク スケジューラ ライブラリ」、CashPilot",
    "ko": "작업 스케줄러 라이브러리, CashPilot",
    "nl": "Taakplannerbibliotheek, CashPilot",
    "pl": "Harmonogramu zadań, CashPilot",
    "pt-BR": "Agendador de Tarefas, CashPilot",
    "ru": "планировщика заданий», CashPilot",
    "th": "Task Scheduler Library, CashPilot",
    "tr": "Görev Zamanlayıcı Kitaplığı, CashPilot",
    "uk": "планувальника завдань», CashPilot",
    "vi": "(Task Scheduler Library), CashPilot",
    "zh-Hans": "“任务计划程序库”、CashPilot",
}
ALLOWED_KEYS = {
    "go.app.firewall.cleanupPending": FIREWALL_RULE,
    # The keys in the Windows Credential Manager are listed as "CashPilot Desktop:...".
    "installer.options.deleteDataHelp": dict.fromkeys(FIREWALL_RULE, '"CashPilot Desktop:"'),
    "go.winvm.engine.failed": dict.fromkeys(FIREWALL_RULE, r"C:\ProgramData\CashPilot"),
    "end_the_helper_windows": TASK_FOLDER,
    "registration_unreadable_windows": TASK_FOLDER,
    "turn_earning_off_windows": TASK_FOLDER,
}


def old_name_in_message(language: str, key: str, text: str) -> bool:
    if key in ALLOWED_KEYS:
        text = text.replace(ALLOWED_KEYS[key][language], "", 1)
    return OLD_NAME.search(text) is not None


# Code that the Desktop runs or will run. The rest of its crates belongs to the server.
CRATES = ("desktop-*", "securevm-*", "docker-engine", "income-export", "collectors-live")

# Files that setup, the system or a package manager shows, and what a comment starts with.
SHOWN = {
    "apps/desktop/tauri.conf.json": None,
    "apps/desktop/tauri.macos.conf.json": None,
    "apps/desktop/Info.plist": None,
    "apps/desktop/InfoPlist.strings": None,
    "apps/desktop/frontend/index.html": None,
    "packaging/desktop/windows/installer/project.nsi": "#",
    "packaging/desktop/windows/installer/i18n.nsh": "#",
    "packaging/desktop/manifests/aur/PKGBUILD": "#",
    "packaging/desktop/manifests/aur/cashpilot-desktop.desktop": "#",
    "packaging/desktop/manifests/homebrew/cashpilotclub.rb": "#",
    "packaging/desktop/manifests/winget/GeiserX.CashPilotDesktop.yaml": "#",
    "packaging/desktop/manifests/winget/GeiserX.CashPilotDesktop.installer.yaml": "#",
    "packaging/desktop/manifests/winget/GeiserX.CashPilotDesktop.locale.en-US.yaml": "#",
}

# The app shows the texts of the catalog. The new notes of these two come with the server release;
# remove the lines when it is in the tree.
CATALOG_LATER: set[str] = set()

EXCEPTIONS = [(None, pattern) for pattern in ALLOWED] + list(ALLOWED_IN)
used: set[tuple[str | None, str]] = set()


def old_name(text: str, place: str = "") -> bool:
    for only_in, pattern in EXCEPTIONS:
        if only_in in (None, place):
            text, n = re.subn(pattern, "", text)
            if n:
                used.add((only_in, pattern))
    return OLD_NAME.search(text) is not None


TOKEN = re.compile(
    r"""(?P<comment>//[^\n]*|/\*.*?\*/)
      | (?P<raw>\b[bc]?r(?P<hashes>\#*)"(?P<raw_text>.*?)"(?P=hashes))
      | (?P<string>"(?P<text>(?:[^"\\]|\\.)*)")
      | (?P<char>'(?:[^'\\]|\\(?:u\{[^}]*\}|x..|.))')
      | (?P<code>[^/"'brc]+|.)""",
    re.S | re.X,
)
CFG = re.compile(r"#\[cfg\((.*?)\)\]", re.S)


def next_test_only(code: str, at: int) -> re.Match | None:
    """The next #[cfg(...)] that needs a test build: `test` alone or in all(...), not in any or not."""
    for found in CFG.finditer(code, at):
        condition, n = found[1], 1
        while n:
            condition, n = re.subn(r"(\w+)\(([^()]*)\)", lambda m: m[2] if m[1] == "all" else "", condition)
        if "test" in re.split(r"[\s,]+", condition):
            return found
    return None


def rust_texts(source: str) -> tuple[list[tuple[int, str]], list[str]]:
    """The strings of the product, with their lines, and the modules that only tests have."""
    texts, code, strings, line = [], "", [], 1
    for token in TOKEN.finditer(source):
        if token["code"]:
            code += token["code"]
        elif token["string"] or token["raw"]:
            text = token["raw_text"] if token["raw"] else re.sub(r"\\\n\s*", "", token["text"])
            strings.append((len(code), line, text))
            code += '""'
        line += token[0].count("\n")
    # What follows #[cfg(test)] ends with its block, or with a semicolon before any block.
    skipped, modules, found = [], [], next_test_only(code, 0)
    while found:
        at, end, depth = found.start(), found.end(), 0
        while end < len(code):
            depth += {"{": 1, "(": 1, "[": 1, "}": -1, ")": -1, "]": -1}.get(code[end], 0)
            end += 1
            if depth == 0 and (code[end - 1] == ";" or code[end - 1] == "}"):
                break
        skipped.append((at, end))
        if module := re.search(r"\bmod (\w+);$", code[at:end]):
            modules.append(module[1])
        found = next_test_only(code, end)
    texts = [(line, text) for pos, line, text in strings if not any(a <= pos < b for a, b in skipped)]
    return texts, modules


# A string or a regular expression is read as a whole, so "//" in it starts no comment.
TS_TOKEN = re.compile(
    r"""(?P<comment>//[^\n]*|/\*.*?\*/)
      | "(?:[^"\\\n]|\\.)*" | '(?:[^'\\\n]|\\.)*'
      | (?:(?<=[(,=:\[!&|?{};>+])|(?<![\w$.])(?:return|case|throw|typeof|yield|await|in|of)\b)\s*/(?![*/])(?:[^/\\\n\[]|\\.|\[(?:[^\]\\\n]|\\.)*\])+/
      | .""",
    re.S | re.X,
)
TS_TEMPLATE = re.compile(r"(?:[^`\\$]|\\.|\$(?!\{))*(`|\$\{)", re.S)


def ts_without_comments(source: str) -> str:
    out, at, inside = [], 0, []  # inside: the open braces of each ${ that is not closed yet
    while at < len(source):
        token = TS_TOKEN.match(source, at)
        at, text = token.end(), token[0]
        if token["comment"]:
            out.append("\n" * text.count("\n"))
            continue
        out.append(text)
        if inside and text in "{}":
            inside[-1] += 1 if text == "{" else -1
        if text == "`" or (inside and inside[-1] == 0):
            if text == "}":
                inside.pop()
            rest = TS_TEMPLATE.match(source, at)
            at = rest.end()
            out.append(rest[0])
            if rest[1] == "${":
                inside.append(1)
    return "".join(out)


def yaml_texts(value: object) -> list[str]:
    if isinstance(value, dict):
        return [text for pair in value.items() for part in pair for text in yaml_texts(part)]
    if isinstance(value, list):
        return [text for part in value for text in yaml_texts(part)]
    return [value] if isinstance(value, str) else []


def rust_files() -> list[Path]:
    roots = [DESKTOP / "src", *(crate / "src" for name in CRATES for crate in sorted(RUST.glob(f"crates/{name}")))]
    return [file for root in roots for file in sorted(root.rglob("*.rs"))]


def test_the_reader_of_rust_sees_texts_and_skips_tests_and_comments():
    source = r"""
// "in a comment"
const A: &str = "one \"two\"";
fn f<'a>(x: &'a str) -> char { g(r#"three "four""#, b"five"); '"' }
#[cfg(test)]
mod tests { const T: &str = "in a test }"; }
#[cfg(all(test, target_os = "linux"))]
mod other;
#[cfg(any(test, unix))]
const Y: &str = "also in the product";
const Z: &str = "last \
    line";
"""
    texts, modules = rust_texts(source)
    assert [text for _, text in texts] == [r"one \"two\"", 'three "four"', "five", "also in the product", "last line"]
    assert texts[0][0] == 3 and modules == ["other"]
    assert old_name("CashPilot is closing") and old_name("the CashPilot Desktop data") and old_name("Cash Pilot")
    assert not old_name("CashPilotClub is closing") and not old_name(r"C:\ProgramData\CashPilot")


def test_the_reader_of_rust_skips_only_what_is_built_for_tests_alone():
    for condition, only_tests in {
        "test": True,
        "all(test, unix)": True,
        "all(unix, test)": True,
        'all(feature = "x", test)': True,
        'all(not(feature = "x"), all(unix, test))': True,
        "not(test)": False,
        "all(unix, not(test))": False,
        "any(unix, test)": False,
        "all(any(unix, test), windows)": False,
        'all(feature = "test", unix)': False,
    }.items():
        texts, _ = rust_texts(f'#[cfg({condition})]\nconst A: &str = "a";\nconst B: &str = "b";')
        assert [text for _, text in texts if text in ("a", "b")] == (["b"] if only_tests else ["a", "b"]), condition


def test_an_exception_holds_only_where_it_belongs():
    assert old_name("CashPilot Desktop") and old_name("CashPilot Desktop", "apps/desktop/src/gui.rs")
    assert not old_name("CashPilot Desktop", "crates/desktop-runtime/src/paths.rs")
    assert old_name("Mozilla/5.0 CashPilot/4.0", "crates/desktop-fleet/src/hub.rs")
    key = "go.app.firewall.cleanupPending"
    assert not old_name_in_message("en", key, "The CashPilot rule is still there.")
    assert old_name_in_message("en", key, "The CashPilot rule is still there. Open CashPilot.")
    assert old_name_in_message("en", key, "The CashPilot rule and The CashPilot rule")


def test_the_reader_of_typescript_keeps_texts_and_skips_comments():
    source = r"""
a("x // one"); b('/* two */'); c(`three // ${f("}", { g: `// four ${1}` })} // five`); // gone
/* gone */ d(e.replace(/["'`/]/g, "// six"), 8 / 2, "https://seven"); // gone "gone"
"""
    code = ts_without_comments(source)
    assert "gone" not in code and code.count("\n") == source.count("\n")
    assert all(word in code for word in ("one", "two", "three", "four", "five", "six", "seven"))
    # After a word like "return", a slash starts a regular expression too.
    for word in ("return", "case", "throw", "typeof", "yield", "await", "in", "of"):
        for text in (rf'{word} /[//]/.test(x) ? "kept" : "";', f'{word} /\\/*/;\nconst s = "kept";\n/* end */'):
            assert "kept" in ts_without_comments(text), text
    assert "gone" not in ts_without_comments("return /a/g; // gone\nindex / 2; // gone")


def test_every_language_says_the_new_name():
    files = sorted((DESKTOP / "frontend/src/locales").glob("*.json"))
    tables = [(file.stem, json.loads(file.read_text(encoding="utf-8"))) for file in files]
    for name in ("desktop-app/locales/desktop_messages.json", "desktop-runtime/locales/takeover_messages.json"):
        tables += json.loads((RUST / "crates" / name).read_text(encoding="utf-8")).items()
    assert len(tables) == 60
    texts = [(language, key, text) for language, table in tables for key, text in table.items()]
    assert [place for *place, text in texts if old_name_in_message(*place, text)] == []
    named = {(language, key) for language, key, text in texts if OLD_NAME.search(text)}
    allowed = {(language, key) for key, phrases in ALLOWED_KEYS.items() for language in phrases}
    assert named == allowed, "an exception that no message needs"


def test_every_text_in_the_code_and_the_packages_says_the_new_name():
    used.clear()
    files, read, tests = rust_files(), {}, set()
    for file in files:
        read[file], modules = rust_texts(file.read_text(encoding="utf-8"))
        folder = file.parent if file.name in ("lib.rs", "main.rs", "mod.rs") else file.with_suffix("")
        tests |= {folder / f"{name}.rs" for name in modules}
    assert len(files) > 150 and sum(map(len, read.values())) > 10_000
    found = [
        f"{file.relative_to(RUST)}:{line}: {text}"
        for file, texts in read.items()
        if file not in tests
        for line, text in texts
        if old_name(text, file.relative_to(RUST).as_posix())
    ]
    for name, comment in SHOWN.items():
        for line, text in enumerate((RUST / name).read_text(encoding="utf-8-sig").splitlines(), 1):
            if not (comment and text.lstrip().startswith(comment)) and old_name(text):
                found.append(f"{name}:{line}: {text.strip()}")
    catalog = sorted((RUST.parent / "services").rglob("*.yml"))
    assert len(catalog) > 80
    for file in catalog:
        name = f"../{file.relative_to(RUST.parent).as_posix()}"
        if name not in CATALOG_LATER:
            loader = getattr(yaml, "CSafeLoader", yaml.SafeLoader)
            texts = yaml_texts(yaml.load(file.read_text(encoding="utf-8"), loader))
            found += [f"{name}: {text.strip()}" for text in texts if old_name(text, name)]
    # The screens take their words from the language files. A text beside them is found here.
    for file in sorted((DESKTOP / "frontend/src").rglob("*.ts")):
        code = ts_without_comments(file.read_text(encoding="utf-8"))
        found += [f"{file.relative_to(RUST)}: {text.strip()}" for text in code.splitlines() if old_name(text)]
    assert found == []
    assert set(EXCEPTIONS) - used == set(), "an exception that no text needs"
