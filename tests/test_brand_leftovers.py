"""The product name a user reads outside the translated UI strings.

The import page, an API refusal, an alert hint and a console help text all
carry English-only text. Each must say CashPilotClub, not the old name.
"""

import re
from pathlib import Path

from app import main, state_backup

OLD = re.compile(r"CashPilot(?!Club)(?![-\w])")
ROOT = Path(__file__).resolve().parent.parent


def test_import_reasons_use_the_product_name():
    lines = (ROOT / "app/importers/sources.yml").read_text(encoding="utf-8").splitlines()
    shown = [line for line in lines if not line.lstrip().startswith("#")]
    assert any("CashPilotClub" in line for line in shown)
    assert [line for line in shown if OLD.search(line)] == []


def test_version_skew_hint_uses_the_product_name():
    assert main.PROBE_OTHER_VERSION.endswith("CashPilotClub")


def test_state_backup_help_uses_the_product_name():
    assert "CashPilotClub image" in state_backup._cli.__doc__
    assert not OLD.search(state_backup._cli.__doc__)


def test_key_removal_refusal_uses_the_product_name():
    source = (ROOT / "app/database.py").read_text(encoding="utf-8")
    assert "only copy of a key CashPilotClub needs" in source
    assert "only copy of a key CashPilot needs" not in source


def test_deploy_target_refusal_names_the_desktop_app():
    source = (ROOT / "app/main.py").read_text(encoding="utf-8")
    assert 'product = "CashPilotClub Desktop" if' in source
    assert '"CashPilot-Desktop" if' not in source
