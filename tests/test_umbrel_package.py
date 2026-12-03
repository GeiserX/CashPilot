"""Umbrel installs the dashboard and leaves Docker access to remote workers."""

import os
import re
import subprocess
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
PACKAGE = ROOT / "contrib/app-stores/umbrel/cashpilot"


def test_umbrel_dashboard_has_no_docker_privileges():
    services = yaml.safe_load((PACKAGE / "docker-compose.yml").read_text())["services"]
    assert set(services) == {"app_proxy", "ui"}
    assert set(services["app_proxy"]) == {"environment"}
    ui = services["ui"]
    assert ui["user"] == "1000:1000"
    assert ui["cap_drop"] == ["ALL"]
    assert ui["security_opt"] == ["no-new-privileges:true"]
    assert ui["volumes"] == ["${APP_DATA_DIR}/data/ui:/data"]
    forbidden = {
        "ports",
        "privileged",
        "network_mode",
        "devices",
        "cap_add",
        "volumes_from",
        "pid",
        "ipc",
        "userns_mode",
        "group_add",
    }
    assert forbidden.isdisjoint(ui)
    assert "DOCKER_HOST" not in ui["environment"]
    assert services["app_proxy"]["environment"] == {
        "APP_HOST": "cashpilot_ui_1",
        "APP_PORT": 8080,
        "PROXY_AUTH_WHITELIST": "/api/workers/heartbeat,/api/workers/earnings-import,/api/workers/retire",
    }


def test_umbrel_pins_its_listed_version_and_exposes_the_setup_token():
    manifest = yaml.safe_load((PACKAGE / "umbrel-app.yml").read_text())
    ui = yaml.safe_load((PACKAGE / "docker-compose.yml").read_text())["services"]["ui"]
    tag = re.escape(manifest["version"])
    assert re.fullmatch(rf"drumsergio/cashpilot:{tag}@sha256:[0-9a-f]{{64}}", ui["image"])
    assert manifest["deterministicPassword"] is True
    assert ui["environment"]["CASHPILOT_UMBREL_SETUP_TOKEN"].startswith("${APP_PASSWORD:")
    assert ui["environment"]["CASHPILOT_API_KEY"].startswith("${APP_CASHPILOT_FLEET_KEY:")
    assert (PACKAGE / "data/ui/.gitkeep").exists()


def test_umbrel_bootstrap_rearms_setup_for_the_current_app_password(tmp_path):
    data = tmp_path / "data"
    command = yaml.safe_load((PACKAGE / "docker-compose.yml").read_text())["services"]["ui"]["command"][2]
    seed = command.split("python - <<'PY'\n", 1)[1].split("\nPY\n", 1)[0]
    read_token = """
async def assert_setup_token():
    try:
        assert await database.get_config("_setup_token") == os.environ["CASHPILOT_UMBREL_SETUP_TOKEN"]
    finally:
        await database.close_shared()

asyncio.run(assert_setup_token())
"""
    env = {**os.environ, "CASHPILOT_DATA_DIR": str(data)}
    for password in ("test-umbrel-password-first", "test-umbrel-password-second", "test-umbrel-password-second"):
        subprocess.run(
            [sys.executable, "-c", seed + "\n" + read_token],
            cwd=ROOT,
            env={**env, "CASHPILOT_UMBREL_SETUP_TOKEN": password},
            check=True,
            timeout=15,
        )
