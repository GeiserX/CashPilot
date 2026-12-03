"""Umbrel installs the dashboard and leaves Docker access to remote workers."""

import re
from pathlib import Path

import yaml

PACKAGE = Path(__file__).resolve().parents[1] / "contrib/app-stores/umbrel/cashpilot"


def test_umbrel_dashboard_has_no_docker_privileges():
    services = yaml.safe_load((PACKAGE / "docker-compose.yml").read_text())["services"]
    assert set(services) == {"app_proxy", "ui"}
    ui = services["ui"]
    assert ui["user"] == "1000:1000"
    assert ui["cap_drop"] == ["ALL"]
    assert ui["security_opt"] == ["no-new-privileges:true"]
    assert ui["volumes"] == ["${APP_DATA_DIR}/data/ui:/data"]
    assert {"ports", "privileged", "network_mode", "devices", "cap_add"}.isdisjoint(ui)
    assert "DOCKER_HOST" not in ui["environment"]
    assert services["app_proxy"]["environment"] == {
        "APP_HOST": "cashpilot_ui_1",
        "APP_PORT": 8080,
        "PROXY_AUTH_WHITELIST": "/api/workers/heartbeat",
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
