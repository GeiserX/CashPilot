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
    for label, slug in watch.load_aliases()["same"].items():
        assert slug in catalog.status, f"{label} points at {slug}, which has no catalog entry"
