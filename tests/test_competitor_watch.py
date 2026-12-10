"""The weekly rival-catalogue watcher (scripts/competitor_watch.py).

The fixture in tests/fixtures/competitor_watch/ is five rival catalogues in
the layouts the watcher reads. Every provider in it is ours, known or not a
provider at all, except one: InternetIncome's "Shinynet". The watcher must
raise exactly that one, once, and never a second time.
"""

from __future__ import annotations

import importlib.util
import json
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests" / "fixtures" / "competitor_watch"

_spec = importlib.util.spec_from_file_location("competitor_watch", ROOT / "scripts" / "competitor_watch.py")
watch = importlib.util.module_from_spec(_spec)
sys.modules[_spec.name] = watch  # dataclasses look their module up there
_spec.loader.exec_module(watch)


def _findings():
    source = watch.FixtureSource(FIXTURES)
    names, shas = {}, {}
    for rival in watch.RIVALS:
        shas[rival.key], names[rival.key] = watch.read_rival(rival, source)
    catalog = watch.load_catalog(ROOT / "services")
    return watch.classify(names, catalog, watch.load_aliases()), shas, catalog


def test_each_rival_layout_is_read():
    source = watch.FixtureSource(FIXTURES)
    read = {rival.key: watch.read_rival(rival, source)[1] for rival in watch.RIVALS}
    assert read["m4b"] == ["HONEYGAIN", "MYSTNODE", "NETYIELD"]
    assert read["igm"] == ["HONEYGAIN", "PAWNS", "honeygain", "watchtower-igm"]  # compose tags such as !override parse
    assert read["ii"] == ["Honeygain", "Shinynet", "Watchtower"]
    assert read["cf"] == ["Honeygain", "Portainer"]
    assert read["ha"] == ["honeygain"]  # a folder without a config file is not an add-on


def test_a_rival_adding_a_provider_opens_one_issue():
    findings, _, _ = _findings()
    new = watch.new_providers(findings)
    assert [item.key for item in new] == ["shinynet"]
    assert watch.decide(new, already=set()) == new


def test_an_issue_is_never_opened_twice():
    findings, _, _ = _findings()
    assert watch.decide(watch.new_providers(findings), already={"shinynet"}) == []


def test_spellings_of_one_of_ours_are_one_row():
    findings, _, _ = _findings()
    honeygain = [f for f in findings.values() if f.ours == "honeygain"]
    assert len(honeygain) == 1 and set(honeygain[0].rivals) == {"m4b", "igm", "ii", "cf", "ha"}
    assert findings["mysterium"].rivals == {"m4b": "MYSTNODE"}  # an alias
    assert findings["iproyal"].ours == "iproyal"  # IGM's PAWNS is our dead IPRoyal entry


def test_known_and_infrastructure_names_raise_nothing():
    findings, _, _ = _findings()
    assert findings["netyield"].known and findings["netyield"].ours is None
    assert "watchtower" not in findings and "portainer" not in findings


def test_the_table_pins_each_rival_commit():
    findings, shas, catalog = _findings()
    table = watch.overlap_table(findings, shas, catalog)
    for rival in watch.RIVALS:
        assert f"https://github.com/{rival.repo}/tree/{shas[rival.key]}" in table
    assert "| Shinynet | **new: not reviewed** |" in table


def test_the_issue_body_carries_the_dedup_marker_and_the_pinned_link():
    findings, shas, _ = _findings()
    body = watch.issue_body(findings["shinynet"], shas)
    assert watch.MARKER_RE.findall(body) == ["shinynet"]
    assert f"engageub/InternetIncome/tree/{shas['ii']}/internetIncome.sh" in body


def _cli(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "competitor_watch.py"), "--fixtures", str(FIXTURES), *args],
        capture_output=True,
        text=True,
        env={"PATH": "/usr/bin:/bin"},  # no token: a fixture run never reaches GitHub
    )


def test_the_dry_run_reports_the_open_issue_decision():
    """The negative control the workflow's fixture dry run shows on GitHub."""
    result = _cli()
    assert result.returncode == 0, result.stderr
    assert "OPEN ISSUE: Shinynet (ii)" in result.stdout


def test_the_dry_run_says_already_raised_once_opened(tmp_path):
    opened = tmp_path / "opened.json"
    opened.write_text(json.dumps(["shinynet"]), encoding="utf-8")
    result = _cli("--issues-from", str(opened))
    assert "already raised: Shinynet" in result.stdout and "OPEN ISSUE" not in result.stdout


def test_an_unreadable_rival_fails_the_run(tmp_path):
    for rival in watch.RIVALS:
        (tmp_path / rival.key).mkdir()
    result = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "competitor_watch.py"), "--fixtures", str(tmp_path)],
        capture_output=True,
        text=True,
    )
    assert result.returncode == 1
    assert "Could not read money4band" in result.stdout


def test_every_alias_target_is_a_real_entry():
    catalog = watch.load_catalog(ROOT / "services")
    for label, slugs in watch.load_aliases()["same"].items():
        for slug in slugs:
            assert slug in catalog.status, f"{label} points at {slug}, which has no catalog entry"


def test_one_container_running_two_of_ours_counts_for_both():
    catalog = watch.load_catalog(ROOT / "services")
    findings = watch.classify({"ii": ["Depin Chrome Extensions", "MystNode"]}, catalog, watch.load_aliases())
    assert findings["grass"].rivals == {"ii": "Depin Chrome Extensions"}
    assert findings["gradient"].rivals == {"ii": "Depin Chrome Extensions"}
    assert findings["mysterium"].ours == "mysterium" and "grass" not in findings["mysterium"].rivals


def test_a_name_with_a_pipe_or_a_line_break_stays_in_its_cell():
    catalog = watch.load_catalog(ROOT / "services")
    findings = watch.classify({"igm": ["North | Net\nTwo"]}, catalog, watch.load_aliases())
    table = watch.overlap_table(findings, {"igm": "a" * 40}, catalog)
    row = next(line for line in table.splitlines() if line.startswith("| North"))
    assert row == "| North \\| Net Two | **new: not reviewed** | ✓ |"


def test_a_quoted_marker_is_not_issue_history():
    """Only the marker issue_body ends with counts, not one quoted in a discussion."""
    issues = watch.Issues("token", "owner/repo")
    pages = [
        [
            {"title": "x", "body": "Like <!-- competitor-watch:quoted --> this.\n\nMore text."},
            {"title": "x", "body": "Opened by the watcher.\n\n<!-- competitor-watch:real -->\n"},
            {"title": "x", "body": "Opened.\r\n\r\n<!-- competitor-watch:crlf -->\r\n\r\nUpdate: a note added later."},
        ],
        [],
    ]
    issues._call = lambda method, url, payload=None: pages.pop(0)
    assert issues.opened_keys() == {"real", "crlf"}


def test_a_broken_rival_layout_is_a_read_failure_not_a_crash(tmp_path):
    import shutil

    rival = {r.key: r for r in watch.RIVALS}
    shutil.copytree(FIXTURES, tmp_path / "f")
    root = tmp_path / "f"
    (root / "igm" / "apps.json").write_text("null", encoding="utf-8")
    (root / "cf" / "docker-compose.yml").write_text("services:\n  1234:\n    image: x\n", encoding="utf-8")
    for key in ("igm", "cf"):
        try:
            watch.read_rival(rival[key], watch.FixtureSource(root))
        except ValueError as exc:
            assert "layout changed" in str(exc)
        else:
            raise AssertionError(f"{key} read a broken layout as fine")


def test_a_missing_catalogue_folder_is_refused(tmp_path):
    result = _cli("--services", str(tmp_path / "no-such-folder"))
    assert result.returncode == 2 and "not a catalogue folder" in result.stderr
    try:
        watch.load_catalog(tmp_path / "no-such-folder")
    except ValueError:
        pass
    else:
        raise AssertionError("an empty catalogue would raise every provider")


def test_issue_history_from_a_file_never_goes_with_a_live_run(tmp_path):
    opened = tmp_path / "opened.json"
    opened.write_text("[]", encoding="utf-8")
    result = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "competitor_watch.py"), "--issues-from", str(opened)],
        capture_output=True,
        text=True,
        env={"PATH": "/usr/bin:/bin", "GITHUB_TOKEN": "unused"},
    )
    assert result.returncode == 2 and "--issues-from only goes with" in result.stderr


def test_a_failed_read_keeps_the_last_overlap_page(tmp_path, monkeypatch):
    page = tmp_path / "overlap.md"
    page.write_text("last complete table\n", encoding="utf-8")
    monkeypatch.setattr(watch, "OVERLAP_DOC", page)
    monkeypatch.setattr(watch, "ROOT", tmp_path)
    monkeypatch.delenv("GITHUB_STEP_SUMMARY", raising=False)  # keep the fake report out of CI's job summary
    for rival in watch.RIVALS:
        (tmp_path / "f" / rival.key).mkdir(parents=True)
    rc = watch.run(["--fixtures", str(tmp_path / "f"), "--services", str(ROOT / "services"), "--write"])
    assert rc == 1
    assert page.read_text(encoding="utf-8") == "last complete table\n"


def test_a_rival_reading_only_non_providers_is_a_layout_change():
    aliases = watch.load_aliases()
    assert watch.providers_only(["Watchtower", "Portainer"], aliases) == []
    assert watch.providers_only(["Watchtower", "Honeygain"], aliases) == ["Honeygain"]


def test_accented_and_non_latin_labels_keep_a_key():
    assert watch.fold("Grâss") == "grass"
    key = watch.fold("树木")
    assert key.startswith("u") and key == watch.fold("树木") and key != watch.fold("森林")


def test_an_issue_still_counts_without_its_label_or_marker():
    """opened_keys reads every issue: a removed label or an edited body never
    brings the provider back; a pull request never counts."""
    issues = watch.Issues("token", "owner/repo")
    pages = [
        [
            {"title": "x", "body": "<!-- competitor-watch:shinynet -->"},
            {"title": "Rival catalogue ships Other Net, which CashPilotClub does not list", "body": "edited"},
            {"title": "x", "body": "<!-- competitor-watch:fromapr -->", "pull_request": {}},
        ],
        [],
    ]
    calls = []
    issues._call = lambda method, url, payload=None: (calls.append(url), pages.pop(0))[1]
    assert issues.opened_keys() == {"shinynet", "othernet"}
    assert "labels=" not in calls[0]


def test_income_generator_needs_both_of_its_sources(tmp_path):
    import shutil

    for drop in ("compose", "apps.json"):
        root = tmp_path / drop
        shutil.copytree(FIXTURES, root)
        target = root / "igm" / drop
        if target.is_dir():
            shutil.rmtree(target)
            target.mkdir()
        else:
            target.write_text("[]", encoding="utf-8")
        rival = next(r for r in watch.RIVALS if r.key == "igm")
        try:
            watch.read_rival(rival, watch.FixtureSource(root))
        except ValueError as exc:
            assert "layout changed" in str(exc)
        else:
            raise AssertionError(f"income-generator without {drop} read as fine")
