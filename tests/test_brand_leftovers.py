"""The product name a user reads outside the translated UI strings.

The import page, an API refusal, an alert hint and a console help text all
carry English-only text. Each must say CashPilotClub, not the old name.
"""

import re
from pathlib import Path

from app import main, state_backup
from tests.test_mysterium_health_probe import _clean_hints, _no_carried_turn  # noqa: F401  (autouse resets)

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


def _words(text: str) -> str:
    """argparse wraps help at the terminal width; compare word by word."""
    return " ".join(text.split())


def _backup_cli(*args: str) -> str:
    """Run the real ``python -m app.state_backup`` the way a user does."""
    import subprocess
    import sys

    res = subprocess.run(
        [sys.executable, "-m", "app.state_backup", *args],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=120,
        check=True,
        env={"COLUMNS": "80", "PATH": "/usr/bin:/bin"},
    )
    return res.stdout


def test_state_backup_help_output_uses_the_product_name():
    out = _words(_backup_cli("--help"))
    assert "give CashPilotClub the public one" in out
    assert "run it from the CashPilotClub image" in out
    assert not OLD.search(out)


def test_state_backup_keygen_output_uses_the_product_name():
    out = _backup_cli("keygen")
    assert "public key (paste this into CashPilotClub): " in out
    assert not OLD.search(out)


def test_key_removal_endpoint_refusal_uses_the_product_name():
    from unittest.mock import patch

    from fastapi.testclient import TestClient

    from app import database, deps

    status = {
        "source": "data",
        "file": None,
        "data_file": "/data/.fernet_key",
        "data_copy": "same",
        "env_same": False,
        "outside": False,
        "removable": False,
    }
    with (
        patch.object(deps, "_require_owner", lambda r: {"uid": 1, "u": "owner", "r": "owner"}),
        patch.object(database, "encryption_key_status", lambda: status),
        patch.object(database, "remove_data_folder_key") as remove,
    ):
        res = TestClient(main.app).post(
            "/api/settings/encryption-key/remove-data-copy", json={"step_up_password": "pw"}
        )
    assert res.status_code == 409
    assert res.json()["detail"] == (
        "The key file in the data folder is the only copy of a key CashPilotClub needs, so it was not deleted."
    )
    remove.assert_not_called()


def test_version_skew_hint_says_the_product_name_throughout():
    from unittest.mock import patch

    from tests.test_mysterium_health_probe import _row, _sweep

    _sweep([_row([])])
    later = main.time.time() + main.PROBE_STALE_SECONDS + 3600
    with patch("app.main.time.time", return_value=later):
        hints, _ = _sweep([_row([], definition="another")])
    assert hints == [
        "CashPilotClub has not been able to read this node's own API on attic-nas (the worker runs another version"
        " of CashPilotClub, for 25 hours), so part of what it checks on the node is unchecked. Update CashPilotClub"
        " on attic-nas and here to the same version."
    ]


# --- In process, so coverage sees every renamed line ---------------------------


def test_state_backup_cli_help_in_process(capsys):
    import pytest

    with pytest.raises(SystemExit) as done:
        state_backup._cli(["--help"])
    assert done.value.code == 0
    out = _words(capsys.readouterr().out)
    assert "give CashPilotClub the public one" in out
    assert "run it from the CashPilotClub image" in out
    assert not OLD.search(out)


def test_state_backup_cli_keygen_in_process(capsys):
    assert state_backup._cli(["keygen"]) == 0
    out = capsys.readouterr().out
    assert "public key (paste this into CashPilotClub): " in out
    assert not OLD.search(out)


def test_every_bad_bundle_error_uses_the_product_name():
    import json

    import pytest

    def framed(header: bytes) -> bytes:
        return len(header).to_bytes(4, "big") + header

    bad = {
        "shorter than the length field": b"\x00\x01",
        "a length past the end": (100).to_bytes(4, "big") + b"{}",
        "a header that is not JSON": framed(b"\xff\xfe not json"),
        "a header without the magic": framed(json.dumps({"magic": "other"}).encode()),
    }
    for why, bundle in bad.items():
        with pytest.raises(state_backup.BackupError) as err:
            state_backup.read_header(bundle)
        assert str(err.value) == "Not a CashPilotClub backup bundle.", why


def test_key_removal_refusal_in_the_database_layer():
    from unittest.mock import patch

    import pytest

    from app import database

    with (
        patch.object(database, "encryption_key_status", lambda: {"removable": False}),
        pytest.raises(ValueError) as err,
    ):
        database.remove_data_folder_key()
    assert "only copy of a key CashPilotClub needs" in str(err.value)


def test_key_reveal_prompt_uses_the_product_name():
    from unittest.mock import AsyncMock, patch

    from fastapi.testclient import TestClient

    from app import database, deps

    with (
        patch.object(deps, "_require_owner", lambda r: {"uid": 1, "u": "owner", "r": "owner"}),
        patch.object(database, "add_audit_event", AsyncMock()),
    ):
        res = TestClient(main.app).post("/api/settings/encryption-key/reveal", json={})
    assert res.status_code == 403
    assert res.json()["detail"]["message"] == (
        "The key decrypts every credential CashPilotClub stores. Enter your password to show it."
    )


def test_deploy_target_refusal_names_the_desktop_app_in_its_message():
    import asyncio
    from unittest.mock import AsyncMock, patch

    import pytest
    from fastapi import HTTPException

    send = AsyncMock(return_value={"container_id": "x"})
    with (
        patch.object(main, "_worker_deploy_target", AsyncMock(return_value=("b" * 12, False))),
        patch.object(main, "_worker_is_desktop", AsyncMock(return_value=True)),
        patch.object(main, "_proxy_to_worker", send),
        pytest.raises(HTTPException) as refused,
    ):
        asyncio.run(
            main._send_worker_deploy(1, "honeygain", {"image": "honeygain/honeygain:latest"}, expected="a" * 12)
        )
    assert refused.value.status_code == 409
    assert refused.value.detail["error"] == "deploy_target_changed"
    assert "CashPilotClub Desktop" in refused.value.detail["message"]
    assert not OLD.search(refused.value.detail["message"])
    send.assert_not_awaited()
