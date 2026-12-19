"""Tests for scripts/verify_security_controls.py."""

from __future__ import annotations

import json
import sys
from pathlib import Path

from scripts import verify_security_controls as vsc


def test_configured_controls_cover_all_five_defaults():
    expected = {
        "socket_proxy",
        "lan_fence",
        "min_capabilities",
        "digest_pinning",
        "encrypted_logins",
    }
    assert expected.issubset(vsc.CONTROL_TESTS.keys())
    for control, test_ids in vsc.CONTROL_TESTS.items():
        assert test_ids, f"{control} has no test_ids"
        for node_id in test_ids:
            test_file = vsc.REPO_ROOT / node_id.split("::", 1)[0]
            assert test_file.is_file(), f"Missing test file for {control}: {test_file}"


def test_passing_control_writes_valid_stamp(tmp_path: Path):
    test_file = tmp_path / "test_ok.py"
    test_file.write_text("def test_passes():\n    assert 1 + 1 == 2\n", encoding="utf-8")

    results, failed = vsc.verify_all(
        {"demo_control": [f"{test_file}::test_passes"]},
        repo_root=tmp_path,
        python_exe=sys.executable,
        commit="a" * 40,
        verified_at="2026-12-09",
    )

    assert failed == []
    assert results == {
        "demo_control": {
            "test_ids": [f"{test_file}::test_passes"],
            "passed": True,
            "verified_at": "2026-12-09",
            "commit": "a" * 40,
        }
    }


def test_broken_control_turns_red_and_records_passed_false(tmp_path: Path):
    test_file = tmp_path / "test_broken.py"
    test_file.write_text("def test_fails():\n    assert False, 'deliberate breakage'\n", encoding="utf-8")

    results, failed = vsc.verify_all(
        {"broken_control": [f"{test_file}::test_fails"]},
        repo_root=tmp_path,
        python_exe=sys.executable,
        commit="b" * 40,
        verified_at="2026-12-09",
    )

    assert failed == ["broken_control"]
    assert results["broken_control"]["passed"] is False
    assert results["broken_control"]["commit"] == "b" * 40


def test_missing_node_id_is_never_stamped_passed(tmp_path: Path):
    test_file = tmp_path / "test_empty.py"
    test_file.write_text("def test_other():\n    assert True\n", encoding="utf-8")

    results, failed = vsc.verify_all(
        {"missing_control": [f"{test_file}::test_does_not_exist"]},
        repo_root=tmp_path,
        python_exe=sys.executable,
        commit="c" * 40,
        verified_at="2026-12-09",
    )

    assert failed == ["missing_control"]
    assert results["missing_control"]["passed"] is False


def test_cli_exits_nonzero_on_failure_and_writes_json(tmp_path: Path, monkeypatch):
    test_file = tmp_path / "test_cli_fail.py"
    test_file.write_text("def test_boom():\n    assert False\n", encoding="utf-8")
    out = tmp_path / "verified.json"

    monkeypatch.setattr(vsc, "CONTROL_TESTS", {"boom": [f"{test_file}::test_boom"]})
    rc = vsc.main(["--output", str(out), "--commit", "d" * 40])

    assert rc == 1
    data = json.loads(out.read_text(encoding="utf-8"))
    assert data["boom"]["passed"] is False
    assert data["boom"]["commit"] == "d" * 40


def test_a_skipped_test_is_never_stamped_passed(tmp_path: Path):
    # pytest exits 0 when one test passes and another is skipped. The control
    # was not fully run, so it must not be stamped as verified.
    test_file = tmp_path / "test_skip.py"
    test_file.write_text(
        "import pytest\n\n"
        "def test_runs():\n    assert True\n\n"
        "@pytest.mark.skip(reason='not run')\n"
        "def test_skipped():\n    assert True\n",
        encoding="utf-8",
    )

    results, failed = vsc.verify_all(
        {"skip_control": [f"{test_file}::test_runs", f"{test_file}::test_skipped"]},
        repo_root=tmp_path,
        python_exe=sys.executable,
        commit="e" * 40,
        verified_at="2026-12-09",
    )

    assert failed == ["skip_control"]
    assert results["skip_control"]["passed"] is False


def test_summary_counts_reads_every_outcome_that_means_not_run():
    line = "3 passed, 1 skipped, 2 deselected, 1 xfailed, 1 xpassed, 2 errors, 4 warnings in 1.20s"
    assert vsc.summary_counts("noise\n" + line + "\n") == {
        "passed": 3,
        "skipped": 1,
        "deselected": 2,
        "xfailed": 1,
        "xpassed": 1,
        "error": 2,
    }
    assert vsc.summary_counts("12 passed, 2 warnings in 99.44s (0:01:39)") == {"passed": 12}
    assert vsc.summary_counts("ERROR: not found: tests/x.py::nope") == {}
