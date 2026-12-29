"""The Desktop screens under rust/apps/desktop: where each file came from, and its texts.

ORIGIN lists every file of the TypeScript screens with the SHA-256 of its original, so a
file that was changed without saying so fails here. The locale files are the one source
of the texts the Rust side embeds.
"""

import hashlib
import json
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DESKTOP = ROOT / "rust" / "apps" / "desktop"
ORIGIN = DESKTOP / "frontend" / "ORIGIN"
LOCALES = DESKTOP / "frontend" / "src" / "locales"
MESSAGES = ROOT / "rust" / "crates" / "desktop-app" / "locales" / "desktop_messages.json"
GENERATOR = MESSAGES.with_name("generate_desktop_messages.py")
# The sign-up link and code of every service. Not one letter may change.
REFERRALS = ROOT / "tests" / "desktop_referrals.json"
# Licences a development package of the screens may have.
LICENCES = {"MIT", "Apache-2.0", "MPL-2.0", "ISC", "BSD-3-Clause"}


def git_files(*paths: str) -> list[str]:
    """Tracked files, and new ones that are not ignored, relative to the repository."""
    out = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", *paths],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return [p for p in out.split("\0") if p and (ROOT / p).is_file()]


def read_origin() -> dict[str, tuple[str, str]]:
    entries: dict[str, tuple[str, str]] = {}
    for line in ORIGIN.read_text(encoding="utf-8").splitlines():
        if not line or line.startswith("#"):
            continue
        state, digest, path = line.split(maxsplit=2)
        assert path not in entries, f"ORIGIN lists {path} twice"
        entries[path] = (state, digest)
    return entries


def test_every_copied_file_is_the_original_or_says_that_it_was_edited():
    entries = read_origin()
    assert entries, "ORIGIN lists no file"
    prefix = DESKTOP.relative_to(ROOT).as_posix() + "/"
    present = {p.removeprefix(prefix) for p in git_files(f"{prefix}frontend", f"{prefix}i18n")}
    wrong = [f"{path}: not listed in ORIGIN" for path in sorted(present - entries.keys() - {"frontend/ORIGIN"})]
    for path, (state, digest) in entries.items():
        if path not in present:
            wrong.append(f"{path}: listed in ORIGIN, but the file is gone")
        elif state == "new":
            if digest != "-":
                wrong.append(f"{path}: a new file has no original hash")
        elif state not in ("same", "edited"):
            wrong.append(f"{path}: unknown state {state}")
        elif not re.fullmatch(r"[0-9a-f]{64}", digest):
            wrong.append(f"{path}: no SHA-256")
        else:
            same = hashlib.sha256((DESKTOP / path).read_bytes()).hexdigest() == digest
            if same != (state == "same"):
                wrong.append(f"{path}: listed as {state}, but it {'equals' if same else 'differs from'} the original")
    assert not wrong, "\n".join(wrong)


def translation_problems(locales: Path, hashes: Path) -> list[str]:
    """What is wrong with the translations in locales, one line each.

    A stale translation is no problem: the app shows the English for it. Its placeholders
    are those of the old English, so they count only for a translation that is not stale.
    One without a source hash would stay when its English changes, and an extra one is
    never shown.
    """
    run = subprocess.run(
        [
            sys.executable,
            str(ROOT / "scripts" / "i18n_check.py"),
            "--flat-json",
            str(locales / "en.json"),
            *sorted(str(p) for p in locales.glob("*.json") if p.stem != "en"),
            "--hashes-dir",
            str(hashes),
            "--max-listed",
            "1000000",
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    found: list[tuple[str, str, str]] = []
    language = ""
    for line in run.stdout.splitlines():
        if item := re.match(r"  ([a-z]+) +(\S+?)(?=: |$)", line):
            found.append((language, item[1], item[2]))
        elif target := re.match(r".*?([^/\\]+)\.json: ", line):
            language = target[1]
    stale = {(code, key) for code, kind, key in found if kind == "stale"}
    problems = [
        f"{code}: {kind} {key}"
        for code, kind, key in found
        if kind != "stale" and not (kind == "placeholder" and (code, key) in stale)
    ]
    # The check fails for the placeholders left out above too, but never without a finding.
    if run.returncode not in (0, 1) or (run.returncode == 1 and not found):
        problems.append(f"i18n_check.py ended with {run.returncode}: {run.stderr}")
    return problems


def test_every_language_has_every_text():
    codes = {p.stem for p in LOCALES.glob("*.json")}
    assert len(codes) == 20
    assert {p.stem for p in (DESKTOP / "i18n" / "source-hashes").glob("*.json")} == codes - {"en"}
    problems = translation_problems(LOCALES, DESKTOP / "i18n" / "source-hashes")
    assert not problems, "\n".join(problems)


def test_other_placeholders_count_only_in_a_translation_that_is_not_stale(tmp_path):
    locales, hashes = tmp_path / "locales", tmp_path / "hashes"
    locales.mkdir()
    hashes.mkdir()

    def problems(spanish_from: str, german: dict[str, str], german_from: str) -> list[str]:
        english = "Quit {app}"
        for code, texts in {"en": {"quit": english}, "es": {"quit": "Salir"}, "de": german}.items():
            (locales / f"{code}.json").write_text(json.dumps(texts), encoding="utf-8")
        for code, source in {"es": spanish_from, "de": german_from}.items():
            digest = hashlib.sha256(source.encode()).hexdigest()[:12]
            (hashes / f"{code}.json").write_text(json.dumps({"quit": digest}), encoding="utf-8")
        return translation_problems(locales, hashes)

    fresh, good = "Quit {app}", {"quit": "{app} beenden"}
    assert problems("Quit", good, fresh) == []
    assert problems(fresh, good, fresh) == ["es: placeholder quit"]
    # A stale text in one language excuses nothing in another one.
    assert problems("Quit", {"quit": "Beenden"}, fresh) == ["de: placeholder quit"]
    assert problems("Quit", {}, fresh) == ["de: missing quit"]
    (locales / "es.json").write_text("{", encoding="utf-8")
    assert "ended with 2" in translation_problems(locales, hashes)[-1]


def test_the_embedded_texts_come_from_the_locale_files():
    run = subprocess.run([sys.executable, str(GENERATOR), "--check"], capture_output=True, text=True)
    assert run.returncode == 0, run.stdout + run.stderr


def test_the_generator_refuses_a_value_that_is_not_a_text(tmp_path):
    for folder in ("frontend/src/locales", "i18n/source-hashes"):
        shutil.copytree(DESKTOP / folder, tmp_path / folder)
    out = tmp_path / "out.json"

    def generate() -> subprocess.CompletedProcess[str]:
        command = [sys.executable, str(GENERATOR), "--desktop", str(tmp_path), "--out", str(out)]
        return subprocess.run(command, capture_output=True, text=True)

    assert generate().returncode == 0
    assert out.read_bytes() == MESSAGES.read_bytes()
    out.unlink()
    for code in ("en", "ko"):
        path = tmp_path / "frontend" / "src" / "locales" / f"{code}.json"
        before = path.read_text(encoding="utf-8")
        texts = json.loads(before)
        key = sorted(texts)[0]
        path.write_text(json.dumps(texts | {key: 7}), encoding="utf-8")
        run = generate()
        assert run.returncode != 0
        assert f"{code}: not a text: {key}" in run.stderr
        assert not out.exists()
        path.write_text(before, encoding="utf-8")


def test_every_text_the_rust_desktop_asks_for_exists():
    messages = json.loads(MESSAGES.read_text(encoding="utf-8"))
    english = messages["en"]
    assert len(messages) == 20
    asked: dict[str, str] = {}
    for path in git_files("rust/crates", "rust/apps/desktop/src"):
        if not path.endswith(".rs") or "/tests/" in path:
            continue
        source = (ROOT / path).read_text(encoding="utf-8")
        for match in re.finditer(r'"(go\.[A-Za-z0-9_.-]+)(["{])', source):
            # "go.x.{kind}" is built at run time, so only its beginning can be checked.
            asked[match[1] + ("*" if match[2] == "{" else "")] = path
    assert len(asked) > 300, "the search for keys no longer finds them"
    missing = [
        f"{key} ({path})"
        for key, path in sorted(asked.items())
        if not (any(k.startswith(key[:-1]) for k in english) if key.endswith("*") else key in english)
    ]
    assert not missing, "\n".join(missing)


def test_the_lockfile_names_only_known_packages_from_the_npm_registry():
    lock = json.loads((DESKTOP / "frontend" / "package-lock.json").read_text(encoding="utf-8"))
    packages = {name: entry for name, entry in lock["packages"].items() if name}
    assert packages, "the lockfile lists no package"
    wrong = []
    for name, entry in packages.items():
        if not entry.get("resolved", "").startswith("https://registry.npmjs.org/"):
            wrong.append(f"{name}: comes from {entry.get('resolved')}")
        if not entry.get("integrity", "").startswith("sha512-"):
            wrong.append(f"{name}: no SHA-512 hash")
        if entry.get("license") not in LICENCES:
            wrong.append(f"{name}: licence {entry.get('license')}")
        if not (entry.get("dev") or entry.get("devOptional")):
            wrong.append(f"{name}: ships with the app")
    assert not wrong, "\n".join(wrong)


def test_no_referral_link_or_code_changes_unnoticed():
    """A wanted change edits tests/desktop_referrals.json in the same pull request."""
    # Here and not at the top: a workflow step imports this file before any package is there.
    import yaml

    catalog = {}
    for path in sorted((ROOT / "services").glob("[!_]*/*.yml")):
        service = yaml.safe_load(path.read_text(encoding="utf-8"))
        referral = service.get("referral") or {}
        catalog[service["slug"]] = {k: referral[k] for k in ("signup_url", "code", "code_entry") if referral.get(k)}
    frozen = json.loads(REFERRALS.read_text(encoding="utf-8"))
    wrong = [
        f"{slug}: {frozen.get(slug)} became {catalog.get(slug)}"
        for slug in sorted(frozen.keys() | catalog.keys())
        if frozen.get(slug) != catalog.get(slug)
    ]
    assert not wrong, "\n".join(wrong)


def test_the_support_links_of_the_screens_stay_the_same():
    source = (DESKTOP / "frontend" / "src" / "render" / "settings.ts").read_text(encoding="utf-8")
    links = re.findall(r'"(https://(?:github\.com/sponsors|www\.buymeacoffee\.com)/[^"]*)"', source)
    assert links == ["https://github.com/sponsors/GeiserX", "https://www.buymeacoffee.com/geiser"]


def test_the_screens_call_the_rust_commands_by_their_names_and_arguments():
    """Tauri finds an argument by its name, so a wrong name fails only when somebody clicks."""
    adapter = (DESKTOP / "frontend" / "src" / "bridge" / "app.ts").read_text(encoding="utf-8")
    calls = {
        names[0]: names[1:]
        for line in re.findall(r"^export const \w+ = command<.*>\(([^()]*)\);$", adapter, re.M)
        if (names := re.findall(r'"(\w+)"', line))
    }
    assert len(calls) == adapter.count("= command<") > 100, "a call is missing or named twice"
    commands = {}
    for path in git_files("rust/apps/desktop/src"):
        source = (ROOT / path).read_text(encoding="utf-8")
        for name, params in re.findall(
            r"#\[tauri::command\]\s*(?:pub(?:\([^)]*\))? )?(?:async )?fn (\w+)\((.*?)\)\s*(?:->|\{)", source, re.S
        ):
            pairs = re.findall(r"(\w+):\s*((?:[^,<]|<[^>]*>)+)", params)
            values = [arg for arg, kind in pairs if not kind.startswith(("State<", "AppHandle", "WebviewWindow"))]
            commands[name] = [re.sub(r"_(\w)", lambda m: m[1].upper(), arg) for arg in values]
    both = calls.keys() & commands.keys()
    assert len(both) >= 20, "the search for commands no longer finds them"
    wrong = [
        f"{name}: the screens send {calls[name]}, Rust takes {commands[name]}"
        for name in sorted(both)
        if calls[name] != commands[name]
    ]
    assert not wrong, "\n".join(wrong)
    allowed = set(
        re.findall(r'"(\w+)"', (DESKTOP / "permissions" / "local.toml").read_text().split("commands.allow")[1])
    )
    assert not (calls.keys() & allowed) - commands.keys(), "the window may call a command that does not exist"


def test_the_window_may_call_only_what_a_screen_uses():
    screens = DESKTOP / "frontend" / "src"
    adapter = (screens / "bridge" / "app.ts").read_text(encoding="utf-8")
    calls = dict(re.findall(r'^export const (\w+) = command<.*>\("(\w+)"', adapter, re.M))
    others = [path for path in screens.rglob("*.ts") if path.name not in ("app.ts", "wails.d.ts")]
    words = {word for path in others for word in re.findall(r"\w+", path.read_text(encoding="utf-8"))}
    used = {command for call, command in calls.items() if call in words}
    allowed = set(
        tomllib.loads((DESKTOP / "permissions" / "local.toml").read_text())["permission"][0]["commands"]["allow"]
    )
    assert len(used) > 100 and len(allowed) > 20
    assert allowed - used == set(), "a permitted command that no screen calls"


def test_the_window_knows_the_text_that_rust_sends_while_it_starts():
    """With another text the window shows an error page during a normal start."""
    rust = (ROOT / "rust/crates/desktop-app/src/events.rs").read_text(encoding="utf-8")
    screens = (DESKTOP / "frontend" / "src" / "render" / "boot.ts").read_text(encoding="utf-8")
    sent = re.findall(r'pub const ERR_STILL_STARTING: &str = ("[^"]+");', rust)
    known = re.findall(r'export const STILL_STARTING = ("[^"]+");', screens)
    assert len(sent) == 1 and sent == known


def test_the_window_checks_wait_for_texts_that_the_window_shows():
    """These checks run only on the build machines, so a changed text would fail there first."""
    scripts = ROOT / "rust/packaging/desktop"
    texts = json.loads((LOCALES / "en.json").read_text(encoding="utf-8"))
    german = json.loads((LOCALES / "de.json").read_text(encoding="utf-8"))
    takeover = json.loads((ROOT / "rust/crates/desktop-runtime/locales/takeover_messages.json").read_text("utf-8"))
    known = [*texts.items(), *german.items(), *takeover["en"].items()]

    waits = {
        "window.sh": r"^ *expect_text (.+)$",
        "linux/page.sh": r"^for words in (.+); do$",
        "macos/page.sh": r"for \(const words of \[(.+)\]\)",
        "windows/page.ps1": r"^\$words = (.+)$",
    }
    used = set()
    for name, pattern in waits.items():
        lines = re.findall(pattern, (scripts / name).read_text(encoding="utf-8"), re.M)
        words = [word.strip("^$").lower() for line in lines for word in re.findall(r"'([^']+)'", line)]
        assert words, f"{name} waits for no text"
        for word in words:
            keys = {key for key, text in known if word in text.lower()}
            assert keys, f"{name} waits for a text that no message has: {word}"
            used |= keys

    # A message can stay in the files after its last use. These are shown only while a part is
    # missing, so they go when the part comes: the names of NOT-READY.md.
    table = (DESKTOP / "NOT-READY.md").read_text(encoding="utf-8").split("\n## Not ready\n")[1].split("\n## ")[0]
    missing = set(re.findall(r"^\| `(\w+)` \|", table, re.M))
    shown = {
        "notReady.short": "stateBackups" in missing,
        "notReady.docker": "runtime" in missing,
        "notReady.dockerSteps": "runtime" in missing,
    }
    assert {key for key in used if key.startswith("notReady.")} <= shown.keys()
    gone = sorted(key for key in used if not shown.get(key, True))
    assert not gone, f"a window check waits for texts that the window no longer shows: {gone}"


def test_the_window_check_reads_a_text_across_blanks_and_lines_and_still_fails_without_it(tmp_path):
    """The reader puts blanks into words, and a longer note breaks its lines at other words."""
    script = (ROOT / "rust/packaging/desktop/window.sh").read_text(encoding="utf-8")
    wait = re.search(r"^expect_text\(\) \{\n.*?^\}$", script, re.M | re.S)[0]

    def finds(page: str, *wanted: str) -> bool:
        # The tools of the display are functions here, and no second passes between two looks.
        tools = 'ffmpeg() { :; }; sleep() { :; }; tesseract() { printf %s "$page"; }; app=$$; scratch=.; DISPLAY=:0'
        run = subprocess.run(
            ["bash", "-c", f'set -euo pipefail\npage=$1; shift\n{tools}\n{wait}\nexpect_text "$@"', "-", page, *wanted],
            cwd=tmp_path,
            capture_output=True,
            text=True,
        )
        assert run.returncode == 0 or "did not render" in run.stderr, run.stderr
        return run.returncode == 0

    assert finds("Menu\nWelcome to Cash PilotClub\n", "welcome to cashpilotclub")
    assert finds("It is set up to start another\ncopy of CashPilot: here\n", "start another copy of cashpilot")
    assert not finds("Menu\nWelcome to another app\n", "welcome to cashpilotclub")
    assert not finds("", "welcome to cashpilotclub")
    # A whole line stays a whole line, and the text of the other page still counts against it.
    assert finds("Menu\nLaufzeit umgebung\n", "^laufzeitumgebung$", "womit die apps")
    assert not finds("Die Laufzeitumgebung hier\n", "^laufzeitumgebung$")
    assert not finds("Laufzeitumgebung\nWomit die\nApps laufen\n", "^laufzeitumgebung$", "womit die apps")


def test_the_window_check_moves_to_the_key_before_it_looks_for_it():
    """The field is below the first screen, so its text shows only when the page follows the focus."""
    script = (ROOT / "rust/packaging/desktop/window.sh").read_text(encoding="utf-8")
    steps = [line for line in script.splitlines() if re.match(r"(tab_to|xdotool|expect_text|if .*cmp) ?", line)]
    look = steps.index("expect_text 'use copy to get it'")
    assert steps[look - 1] == "tab_to 22 shift+Tab shift+Tab shift+Tab"
    assert steps[look + 1 : look + 3] == ["xdotool key Return", "expect_text 'key is in the clipboard'"]
    # The copied key is compared with the file, silently.
    assert "cmp -s <(timeout 5s xclip -selection clipboard -out)" in steps[look + 3]


def test_the_screens_and_rust_use_the_same_names_for_secrets():
    """A wrong name shows only when somebody clicks Copy, or when Remove keeps the key."""
    rust = ROOT / "rust/crates/desktop-app/src"
    settings = (rust / "settings.rs").read_text(encoding="utf-8")
    copy = (rust / "secret_copy.rs").read_text(encoding="utf-8")
    frontend = DESKTOP / "frontend" / "src"
    types = (frontend / "wails.d.ts").read_text(encoding="utf-8")
    drawing = (frontend / "render" / "settings.ts").read_text(encoding="utf-8")

    for kind in ("SecretName", "Copied"):
        variants = re.search(rf"pub enum {kind} \{{(.*?)\n\}}", copy, re.S)[1]
        names = re.findall(r"^    (\w+),$", variants, re.M)
        in_rust = [re.sub(r"(?<=.)([A-Z])", r"-\1", name).lower() for name in names]
        in_screens = re.findall(r'"([a-z-]+)"', re.search(rf"export type {kind} = ([^;]+);", types)[1])
        assert len(in_rust) >= 2 and in_screens == in_rust

    rows = re.findall(r'EnvSetting::secret\(\s*"(\w+)"', settings)
    assert rows == ["fleetApiKey", "upstreamKey", "earnfmSupabaseAnonKey", "repocketFirebaseKey"]
    # A secret row can only come from the constructor that takes no value.
    assert settings.count("secret: true") == 1
    clears = dict(re.findall(r'^  (\w+): "(clear\w+)",$', drawing, re.M))
    assert clears.keys() == set(rows) - {"fleetApiKey", "upstreamKey"}
    for name in clears.values():
        assert f'"{name}"' in settings.replace("`", '"'), f"Rust does not know {name}"


def test_the_look_at_the_first_page_allows_a_misread_name_and_nothing_else(tmp_path):
    """Tesseract reads the heading as "Welcome to Cash PilotClub" or "Welcome to CashPilptClub"."""
    page = tmp_path / "page.txt"
    # The tools of the display. The colour is the one of the style sheet, or another one.
    tools = {
        "ffmpeg": ":",
        "tesseract": f"cat '{page}'",
        "od": 'for i in 1 2 3; do echo " $COLOUR"; done',
        "mktemp": f"echo '{tmp_path}/large.png'",
        "realpath": 'echo "$1"',
    }
    for name, line in tools.items():
        (tmp_path / name).write_text(f"#!/bin/sh\n{line}\n", encoding="utf-8")
        (tmp_path / name).chmod(0o755)
    style = (DESKTOP / "frontend" / "src" / "style.css").read_text(encoding="utf-8")
    colour = re.search(r"--bg-primary: *#([0-9a-f]{6});", style)[1]

    def look(text: str, colour: str = " ".join(re.findall("..", colour))) -> str:
        page.write_text(text, encoding="utf-8")
        run = subprocess.run(
            ["bash", str(ROOT / "rust/packaging/desktop/linux/page.sh"), "picture.png"],
            env={"PATH": f"{tmp_path}:/usr/bin:/bin", "COLOUR": colour},
            capture_output=True,
            text=True,
        )
        assert (run.returncode == 0) == (not run.stderr), run.stderr
        return run.stderr

    assert look("Welcome to CashPilotClub\nLet it earn\nGet started\n") == ""
    assert look("Welcome to Cash PilotClub\nLet it earn\nGet\nstart ed\n") == ""
    assert look("Welcome to CashPilptClub\nLet it earn\nGet started\n") == ""
    assert 'does not show "Welcome to"' in look("CashPilotClub\nWelcome\nGet started\n")
    assert 'does not show "Get started"' in look("Welcome to Cash PilotClub\nLet it earn\n")
    assert 'does not show "Welcome to"' in look("")
    assert "has the colour ffffff" in look("Welcome to CashPilotClub\nGet started\n", "ff ff ff")


def test_the_link_table_covers_every_fixed_link_of_rust():
    table = json.loads((ROOT / "tests" / "desktop_links.json").read_text(encoding="utf-8"))
    source = (ROOT / "rust/crates/desktop-app/src/links.rs").read_text(encoding="utf-8")
    exact, ours = (
        re.findall(r'"(https?://[^"]+)"', part) for part in re.findall(r"&\[&str\] = &\[(.*?)\];", source, re.S)
    )
    assert len(exact) == 7 and len(ours) == 2
    assert set(exact) <= set(table["opens"])
    assert all(any(link.startswith(start) and link != start for link in table["opens"]) for start in ours)


def test_rust_opens_every_link_to_our_own_pages_that_the_screens_write():
    """Rust refuses an address it does not know, so a wrong one shows only on a click."""
    table = json.loads((ROOT / "tests" / "desktop_links.json").read_text(encoding="utf-8"))
    written = {}
    for path in git_files("rust/apps/desktop/frontend/src"):
        if path.endswith(".ts"):
            text = (ROOT / path).read_text(encoding="utf-8")
            for link in re.findall(r"""["'`](https://(?:github\.com|geiserx\.github\.io)/[^"'`\s$]*)["'`]""", text):
                written[link] = path
    assert len(written) >= 4, "the search for links no longer finds them"
    wrong = [f"{link} ({path})" for link, path in sorted(written.items()) if link not in table["opens"]]
    assert not wrong, "\n".join(wrong)
