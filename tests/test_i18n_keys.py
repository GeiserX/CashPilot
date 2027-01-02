"""Every string key the UI asks for exists in app/i18n/en.json, and every key there is asked for.

A key the code asks for but en.json lacks renders as the bare key on the page.
A key en.json has but nothing asks for is a string that 19 translators would
translate for nothing. Both directions are checked over the templates, the
browser scripts (app/static/js) and the server (app/**/*.py).

A key must be a literal string at its call site, so this test can see it. A
call that builds its key at runtime names every key it can produce on the same
line, in a comment: ``i18n-keys: a.one, a.two``.

The same scan refuses a local variable or parameter named ``t`` in the browser
code: it would hide the global t() inside its scope, and the call there would
throw instead of showing text.
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EN = json.loads((ROOT / "app/i18n/en.json").read_text(encoding="utf-8"))

# t('key', ...) or t("key", ...): the Jinja global, the browser global and
# app.i18n.t. A preceding letter, digit, _ or $ means another identifier.
CALL = re.compile(r"""(?<![\w$])t\(\s*(['"])([^'"]+)\1\s*(?=[,)])""")
# A worker's reason (app.i18n.Reason, lan_fence._reason): its key is a literal too.
REASON_CALL = re.compile(r"""(?<![\w$])_?[Rr]eason\(\s*(['"])(reason\.[^'"]+)\1\s*(?=[,)])""")
# Rust worker held/block reasons (HeldReason::coded("reason....", ...)).
RUST_REASON_CALL = re.compile(r"""HeldReason::coded\(\s*"(reason\.[^"]+)"\s*,""")
# Nested API keys share a prefix with the two provider hostnames in ip_checks.rs.
RUST_SERVER_API_KEY = re.compile(r'"(api\.(?!(?:ipapi\.is|abuseipdb\.com)")[a-z0-9_]+(?:\.[a-z0-9_]+)*)"')
# Keys the Rust worker's isolation check asks for.
RUST_ISOLATION_KEY = re.compile(r'"(isolation_check\.[a-z0-9_]+(?:\.[a-z0-9_]+)*)"')
# Keys the browsers page and the browser routes ask for. A key built with format! is listed beside it.
RUST_DESKTOPS_KEY = re.compile(r'"(desktops\.(?!css")[a-z_]+(?:\.[a-z_]+)*)"')
RUST_DESKTOPS_BUILT = re.compile(r'format!\("desktops\.')
# Any t( that is not a lone literal key: t(key), t(`a.${b}`), t('a.' ~ b), t('a' + b).
ANY_CALL = re.compile(r"""(?<![\w$])t\((?!\s*\))(?!\s*(['"])[^'"]+\1\s*[,)])""")
LISTED = re.compile(r"i18n-keys:\s*([\w.\-]+(?:\s*,\s*[\w.\-]+)*)")
# A local named t: `const t =`, `let t,`, `(t) =>`, `t =>`, `function f(a, t)`, `for (const t of`.
SHADOW = re.compile(
    r"""(?:\b(?:const|let|var)\s+t\b(?!\w))"""
    r"""|(?:(?<![\w$.])t\s*=>)"""
    r"""|(?:\(\s*t\s*\)\s*=>)"""
    r"""|(?:\bfunction\b[^(]*\([^)]*(?<![\w$])t(?![\w$])[^)]*\))"""
)


def _sources() -> list[Path]:
    files = sorted((ROOT / "app/templates").rglob("*.html"))
    files += sorted((ROOT / "app/static/js").glob("*.js"))
    files += sorted((ROOT / "app").rglob("*.py"))
    return files


def _scan() -> tuple[set[str], list[str]]:
    used: set[str] = set()
    dynamic: list[str] = []
    for path in _sources():
        rel = path.relative_to(ROOT)
        text = path.read_text(encoding="utf-8")
        lines = text.splitlines()
        # The whole file, not line by line: a formatter can put the key on the line after t(.
        used.update(m.group(2) for m in CALL.finditer(text))
        used.update(m.group(2) for m in REASON_CALL.finditer(text))
        listed_lines = set()
        for number, line in enumerate(lines, 1):
            listed = LISTED.search(line)
            if listed:
                used.update(k.strip() for k in listed.group(1).split(","))
                listed_lines.add(number)
        if path.name == "i18n.js" or rel.as_posix() == "app/i18n/__init__.py":
            continue  # the implementation: t(key, params) is its own signature
        for m in ANY_CALL.finditer(text):
            number = text.count("\n", 0, m.start()) + 1
            line = lines[number - 1]
            if number in listed_lines or line.lstrip().startswith(("#", "//", "*", "{#")):
                continue
            dynamic.append(f"{rel}:{number}: {line.strip()[:120]}")
    for path in sorted((ROOT / "rust/apps/worker/src").rglob("*.rs")):
        text = path.read_text(encoding="utf-8")
        used.update(m.group(1) for m in RUST_REASON_CALL.finditer(text))
        used.update(m.group(1) for m in RUST_ISOLATION_KEY.finditer(text))
    for folder in ("rust/apps/server/src", "rust/crates/pages-api/src"):
        for path in sorted((ROOT / folder).rglob("*.rs")):
            text = path.read_text(encoding="utf-8")
            used.update(m.group(1) for m in RUST_SERVER_API_KEY.finditer(text))
    for crate in ("desktops-ui", "desktop-instances-api"):
        text = (ROOT / f"rust/crates/{crate}/src/lib.rs").read_text(encoding="utf-8")
        used.update(m.group(1) for m in RUST_DESKTOPS_KEY.finditer(text))
        lines = text.splitlines()
        for number, line in enumerate(lines):
            if not RUST_DESKTOPS_BUILT.search(line):
                continue
            listed = LISTED.search(lines[number - 1]) if number else None
            if listed:
                used.update(k.strip() for k in listed.group(1).split(","))
            else:
                dynamic.append(f"{crate}:{number + 1}: {line.strip()[:120]}")
    return used, dynamic


def test_rust_api_keys_include_nested_messages_but_exclude_hostnames():
    text = (
        '"api.env.admin_key" "api.env.new.missing_key" "api.worker_key_unreadable" "api.ipapi.is" "api.abuseipdb.com"'
    )
    assert RUST_SERVER_API_KEY.findall(text) == [
        "api.env.admin_key",
        "api.env.new.missing_key",
        "api.worker_key_unreadable",
    ]


def test_every_key_asked_for_exists_and_every_key_is_asked_for():
    used, _ = _scan()
    missing = sorted(used - set(EN))
    unused = sorted(set(EN) - used)
    assert not missing, f"asked for but not in app/i18n/en.json: {missing[:20]}"
    assert not unused, f"in app/i18n/en.json but nothing asks for it: {unused[:20]}"


def test_a_built_key_names_the_keys_it_can_produce():
    _, dynamic = _scan()
    assert not dynamic, "t() with a key built at runtime, and no i18n-keys comment:\n" + "\n".join(dynamic[:20])


def test_nothing_in_the_browser_code_hides_the_global_t():
    found = []
    for path in sorted((ROOT / "app/static/js").glob("*.js")) + sorted((ROOT / "app/templates").rglob("*.html")):
        if path.name == "i18n.js":
            continue
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if SHADOW.search(line):
                found.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()[:120]}")
    assert not found, "a local named t hides the global t():\n" + "\n".join(found)


# An attribute that code reads, holding a message: data-action="wizard{{ t('setup.next') }}"
# reads wizardNext in English and names no handler in French.
CODE_ATTR = re.compile(r"""\b(?:data-action|data-a\d|id|class|name|value|href|for|type)="[^"]*(?:\{\{\s*t\(|\$\{t\()""")


def test_no_message_sits_inside_an_attribute_that_code_reads():
    found = []
    for path in sorted((ROOT / "app/templates").rglob("*.html")) + sorted((ROOT / "app/static/js").glob("*.js")):
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if CODE_ATTR.search(line):
                found.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()[:120]}")
    assert not found, "a translated word inside an attribute that code reads:\n" + "\n".join(found)
    assert CODE_ATTR.search("""<button data-action="wizard{{ t('setup.next') }}">""")
    assert CODE_ATTR.search("""`<a class="x ${t('a.b')}">`""")
    assert not CODE_ATTR.search("""<button title="{{ t('a.b') }}" data-action="go">""")


def test_the_fleet_key_never_holds_a_translated_word():
    """A failed reveal's "(error)" in another language need not start with "(", so it must never be the key."""
    fleet = (ROOT / "app/templates/fleet.html").read_text(encoding="utf-8")
    assigned = re.findall(r"\b_apiKey = ([^;]*);", fleet)
    assert assigned, "the key is no longer assigned where this test looks"
    assert not [a for a in assigned if re.search(r"(?<![\w$])t\(", a)], assigned


def _python_shadows(source: str) -> list[int]:
    """Lines where a module binds a local t: an argument, an assignment or a loop name."""
    tree = ast.parse(source)
    return sorted(
        {
            n.lineno
            for n in ast.walk(tree)
            if (isinstance(n, ast.Name) and n.id == "t" and isinstance(n.ctx, ast.Store))
            or (isinstance(n, ast.arg) and n.arg == "t")
        }
    )


def test_nothing_in_the_server_code_hides_t():
    """A module that imports t must not also bind t: a message there would call the local."""
    found = []
    for path in sorted(p for p in (ROOT / "app").rglob("*.py") if p.parent.name != "i18n"):
        source = path.read_text(encoding="utf-8")
        if re.search(r"^from app\.i18n import .*\bt\b", source, re.M):
            found += [f"{path.relative_to(ROOT)}:{n}" for n in _python_shadows(source)]
    assert not found, "a local named t hides app.i18n.t:\n" + "\n".join(found)
    assert _python_shadows("x = [t for t in y]") == [1] and _python_shadows("def f(t): pass") == [1]
    assert _python_shadows("x = t('a')") == []


def test_en_json_is_sorted_so_parallel_edits_merge():
    """Fix with: python3 -c "import json,sys;p='app/i18n/en.json';d=json.load(open(p));json.dump(dict(sorted(d.items())),open(p,'w'),ensure_ascii=False,indent=2);open(p,'a').write('\\n')" """
    keys = list(EN)
    assert keys == sorted(keys), "app/i18n/en.json keys are not sorted; see this test's docstring"


def test_the_scan_sees_a_call_a_built_key_and_a_shadow():
    """The scan itself can fail: each pattern matches what it is meant to."""
    assert [m.group(2) for m in CALL.finditer("""{{ t('a.b') }} x t("c.d", {n}) CPI18N.t('e')""")] == [
        "a.b",
        "c.d",
        "e",
    ]
    assert not CALL.search("t('a.' ~ b)") and ANY_CALL.search("t('a.' ~ b)") and ANY_CALL.search("t('a' + b)")
    assert not CALL.search("const at('x'); format('y')")
    assert ANY_CALL.search("t(`status.${x}`)") and ANY_CALL.search("t(key)")
    assert not ANY_CALL.search("t('a')") and not ANY_CALL.search("calls t() first")
    wrapped = 't(\n    "a.b",\n    name=x,\n)'
    assert [m.group(2) for m in CALL.finditer(wrapped)] == ["a.b"] and not ANY_CALL.search(wrapped)
    for bad in ["const t = 1", "items.map(t => t.id)", "(t) => x", "function f(a, t) {", "for (const t of xs)"]:
        assert SHADOW.search(bad), bad
    for good in ["const tab = 1", "x.t => 1", "function f(text) {", "t('a')", "const total = t('a')"]:
        assert not SHADOW.search(good), good


#: Files whose source runs where no app package exists: the activity probe runs
#: procnet.py with ``python -c`` inside an earner's namespace, and an operator
#: runs state_backup.py with ``python -I`` to read a backup.
STANDALONE = ["app/procnet.py", "app/state_backup.py"]


def _app_imports(source: str) -> list[str]:
    """The app modules that a source imports, at any depth."""
    found = []
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.ImportFrom) and node.module and node.level == 0:
            names = [node.module]
        elif isinstance(node, ast.Import):
            names = [a.name for a in node.names]
        else:
            continue
        found += [n for n in names if n == "app" or n.startswith("app.")]
    return found


def test_code_that_runs_outside_the_app_imports_nothing_from_it():
    """A t() in these files would fail where they run, so their words stay English."""
    sources = {rel: (ROOT / rel).read_text(encoding="utf-8") for rel in STANDALONE}
    found = {rel: _app_imports(src) for rel, src in sources.items() if _app_imports(src)}
    assert not found, f"standalone code imports the app: {found}"
    assert _app_imports("from app.i18n import t") == ["app.i18n"]
    assert _app_imports("def f():\n    import app.x") == ["app.x"] and _app_imports("from . import x") == []


def test_a_server_message_is_a_sentence_and_never_a_code():
    """A one-word value is a code that some caller compares (a reason, a route state), not words to translate."""
    server = ("api.", "worker.", "err.", "preflight.")
    codes = {k: v for k, v in EN.items() if k.startswith(server) and not re.search(r"\s", v)}
    assert not codes, f"these server messages look like codes: {codes}"


def _outside_plurals(parts) -> str:
    """The literal text of a parsed message that no plural form holds."""
    text = ""
    for part in parts:
        if isinstance(part, str):
            text += part
        elif part[0] == "select":
            text += "".join(_outside_plurals(option) for option in part[2].values())
    return text


def test_a_count_is_a_plural_and_never_an_s_in_parentheses():
    """ "{n} service(s)" cannot be translated: a count takes a plural, where each language writes its forms.

    Inside a plural form the English may keep "(s)" when a test pins that wording.
    """
    from app import i18n

    found = sorted(k for k, v in EN.items() if re.search(r"\w\((?:s|es)\)", _outside_plurals(i18n.parse(v))))
    assert not found, f"use {{n, plural, one {{...}} other {{...}}}} instead of (s): {found}"


def test_the_page_holds_an_unconfirmed_id_as_long_as_the_server():
    """The forget hint names the hours; the page's constant mirrors database.PENDING_IDENTITY_SECONDS."""
    from app import database

    found = re.search(
        r"const PENDING_IDENTITY_HOURS = (\d+);", (ROOT / "app/static/js/app.js").read_text(encoding="utf-8")
    )
    assert found, "app.js no longer defines PENDING_IDENTITY_HOURS"
    assert int(found.group(1)) * 3600 == database.PENDING_IDENTITY_SECONDS


def _shows_count(parts, name) -> bool:
    for part in parts:
        if isinstance(part, str):
            continue
        if part[0] == "#" or part == ("arg", name):
            return True
        if part[0] == "select" and part[2] and all(_shows_count(o, name) for o in part[2].values()):
            return True
    return False


def _silent_ones(parts, found):
    for part in parts:
        if isinstance(part, str) or part[0] in ("#", "arg"):
            continue
        kind, name, options = part
        if kind == "plural" and "one" in options and not _shows_count(options["one"], name):
            found.append(name)
        for sub in options.values():
            _silent_ones(sub, found)
    return found


def test_a_plural_that_hides_its_number_names_exactly_one_with_eq_1():
    """ "one" also covers 21 in Russian and 0 in French: a form that says "it" or "that box" names exactly one with =1."""
    from app import i18n

    found = sorted(k for k, v in EN.items() if _silent_ones(i18n.parse(v), []))
    assert not found, f"use =1, or show the number with #, in the one form of: {found}"
    assert _silent_ones(i18n.parse("{n, plural, one {it} other {them}}"), []) == ["n"]
    assert _silent_ones(i18n.parse("{n, plural, =1 {it} other {them}}"), []) == []
    # =1 takes exactly one, but 21 still picks "one" in Russian.
    assert _silent_ones(i18n.parse("{n, plural, =1 {it} one {that box} other {# boxes}}"), []) == ["n"]
