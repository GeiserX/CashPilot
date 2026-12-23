"""The Desktop screens under rust/apps/desktop: where each file came from, and its texts.

ORIGIN lists every file of the TypeScript screens with the SHA-256 of its original, so a
file that was changed without saying so fails here. The locale files are the one source
of the texts the Rust side embeds.
"""

import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

import yaml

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


def test_every_language_has_every_text():
    codes = {p.stem for p in LOCALES.glob("*.json")}
    assert len(codes) == 20
    assert {p.stem for p in (DESKTOP / "i18n" / "source-hashes").glob("*.json")} == codes - {"en"}
    targets = sorted(str(p) for p in LOCALES.glob("*.json") if p.stem != "en")
    run = subprocess.run(
        [
            sys.executable,
            str(ROOT / "scripts" / "i18n_check.py"),
            "--flat-json",
            str(LOCALES / "en.json"),
            *targets,
            "--hashes-dir",
            str(DESKTOP / "i18n" / "source-hashes"),
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    # A stale translation is no error: the app shows the English for it. One without a
    # source hash would stay when its English changes, and an extra one is never shown.
    problems = [line for line in run.stdout.splitlines() if re.match(r"\s*(?!stale\b)[a-z]+ {2,}\S", line)]
    assert run.returncode == 0 and not problems, "\n".join(problems) + "\n" + run.stderr


def test_the_embedded_texts_come_from_the_locale_files():
    run = subprocess.run([sys.executable, str(GENERATOR), "--check"], capture_output=True, text=True)
    assert run.returncode == 0, run.stdout + run.stderr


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


def test_the_window_knows_the_text_that_rust_sends_while_it_starts():
    """With another text the window shows an error page during a normal start."""
    rust = (ROOT / "rust/crates/desktop-app/src/events.rs").read_text(encoding="utf-8")
    screens = (DESKTOP / "frontend" / "src" / "render" / "boot.ts").read_text(encoding="utf-8")
    sent = re.findall(r'pub const ERR_STILL_STARTING: &str = ("[^"]+");', rust)
    known = re.findall(r'export const STILL_STARTING = ("[^"]+");', screens)
    assert len(sent) == 1 and sent == known
