"""B17d packaging verification tests (Matrix rows 1, 10, 14, 15, 16; §7 #1, #2, #5, #9, #10, #20, #23, #24, #46; D2, D6, D12, Q1, Q3)."""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent


def test_compose_merge_env_file_worker_isolation_and_fleet_port_off(tmp_path: Path) -> None:
    """D2, Q3, §7 #1, #2, #5: fleet.yml removed; UI uses env_file; worker excludes UI secrets; FLEET_PORT=off valid."""
    assert not (ROOT / "docker-compose.fleet.yml").exists()

    compose_path = ROOT / "docker-compose.yml"
    doc = yaml.safe_load(compose_path.read_text(encoding="utf-8"))
    services = doc["services"]
    assert "cashpilot-migrate" not in services
    assert "configs" not in doc

    ui = services["cashpilot-ui"]
    assert ui["env_file"] == [{"path": ".env", "required": False}]

    proxy = services["cashpilot-socket-proxy"]
    assert proxy["image"].startswith("drumsergio/cashpilot-socket-proxy:")
    assert ":latest" not in proxy["image"]

    worker_env = "\n".join(services["cashpilot-worker"]["environment"])
    assert "CASHPILOT_EARNER_SECRETS=${CASHPILOT_EARNER_SECRETS:-file}" in worker_env
    for ui_secret in ("CASHPILOT_SECRET_KEY", "CASHPILOT_ENCRYPTION_KEY", "CASHPILOT_ADMIN_API_KEY"):
        assert ui_secret not in worker_env, f"UI secret {ui_secret} leaked into worker"

    # Q3 (§7 #5): CASHPILOT_FLEET_PORT=off in .env must leave `docker compose config` valid.
    shutil.copy2(compose_path, tmp_path / "docker-compose.yml")
    (tmp_path / ".env").write_text("CASHPILOT_FLEET_PORT=off\n", encoding="utf-8")
    res = subprocess.run(
        ["docker", "compose", "-f", str(tmp_path / "docker-compose.yml"), "config"],
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr


def test_worker_compose_honours_isolation_drift_and_drops_server_a_placeholder() -> None:
    """§7 #9, #10, D2, D6."""
    text = (ROOT / "docker-compose.worker.yml").read_text(encoding="utf-8")
    assert "server-a" not in text
    assert "server-b" not in text
    doc = yaml.safe_load(text)
    services = doc["services"]
    assert "cashpilot-migrate" not in services
    assert services["cashpilot-socket-proxy"]["image"].startswith("drumsergio/cashpilot-socket-proxy:")
    worker = services["cashpilot-worker"]
    assert worker["env_file"] == [{"path": ".env", "required": False}]
    worker_env = "\n".join(worker["environment"])
    assert "CASHPILOT_ISOLATION=${CASHPILOT_ISOLATION:-auto}" in worker_env
    assert "CASHPILOT_DRIFT_WARNINGS=${CASHPILOT_DRIFT_WARNINGS:-true}" in worker_env
    assert "CASHPILOT_EARNER_SECRETS=${CASHPILOT_EARNER_SECRETS:-file}" in worker_env


def test_unraid_templates_and_xml_to_docker_run_translation() -> None:
    """Matrix rows 10, 14; §7 #23, D6."""
    ui = ET.parse(ROOT / "unraid/cashpilot.xml").getroot()
    worker = ET.parse(ROOT / "unraid/cashpilot-worker.xml").getroot()
    proxy = ET.parse(ROOT / "unraid/cashpilot-socket-proxy.xml").getroot()

    assert ui.findtext("Repository", "").startswith("drumsergio/cashpilot:")
    assert ":latest" not in ui.findtext("Repository", "")
    assert "--init" in ui.findtext("ExtraParams", "")
    assert "no-new-privileges:true" in ui.findtext("ExtraParams", "")
    ui_configs = {c.attrib["Target"]: c.attrib for c in ui.findall("Config")}
    assert "/fleet" in ui_configs
    assert ui_configs["CASHPILOT_API_KEY"]["Required"] == "false"
    assert ui_configs["TZ"]["Default"] == "UTC"

    # §7 #23: worker must NOT publish 8081 on all interfaces via Type="Port".
    worker_ports = [c for c in worker.findall("Config") if c.attrib.get("Type") == "Port"]
    assert not worker_ports, "Unraid worker must bind 8081 to loopback via ExtraParams, not 0.0.0.0 Port"
    assert "-p 127.0.0.1:8081:8081" in worker.findtext("ExtraParams", "")
    w_configs = {c.attrib["Target"]: c.attrib for c in worker.findall("Config")}
    assert w_configs["TZ"]["Default"] == "UTC"
    assert w_configs["CASHPILOT_EARNER_SECRETS"]["Default"] == "file"
    assert "192.168.1.100" not in w_configs["CASHPILOT_UI_URL"]["Default"]
    assert "CASHPILOT_PROXY_POLICY" not in w_configs

    assert proxy.findtext("Repository", "").startswith("drumsergio/cashpilot-socket-proxy:")
    assert proxy.find("PostArgs") is None
    assert "app.socket_policy" not in proxy.findtext("Overview", "")


def test_casaos_and_runtipi_contrib_templates() -> None:
    """Matrix row 15; §7 #20, D6, D12."""
    casaos_text = (ROOT / "contrib/app-stores/casaos/CashPilot/docker-compose.yml").read_text(encoding="utf-8")
    assert "${" not in casaos_text
    casaos = yaml.safe_load(casaos_text)
    assert "cashpilot-migrate" not in casaos["services"]
    assert casaos["services"]["cashpilot-socket-proxy"]["image"].startswith("drumsergio/cashpilot-socket-proxy:")
    assert "CASHPILOT_EARNER_SECRETS=file" in casaos["services"]["cashpilot-worker"]["environment"]

    tipi_cfg = json.loads((ROOT / "contrib/app-stores/runtipi/cashpilot/config.json").read_text(encoding="utf-8"))
    assert tipi_cfg["port"] == 8514
    admin_field = next(f for f in tipi_cfg["form_fields"] if f["env_variable"] == "CASHPILOT_ADMIN_API_KEY")
    assert admin_field["type"] == "password"
    assert admin_field["required"] is False

    tipi = yaml.safe_load((ROOT / "contrib/app-stores/runtipi/cashpilot/docker-compose.yml").read_text(encoding="utf-8"))
    assert "cashpilot-migrate" not in tipi["services"]
    assert tipi["services"]["cashpilot-socket-proxy"]["image"].startswith("drumsergio/cashpilot-socket-proxy:")
    assert "CASHPILOT_EARNER_SECRETS=${CASHPILOT_EARNER_SECRETS:-file}" in tipi["services"]["cashpilot-worker"]["environment"]


def test_pin_stores_and_pin_unraid_bump_placeholders(tmp_path: Path) -> None:
    """§5.5: release pin scripts bump compose, Unraid, CasaOS, and Runtipi cleanly."""
    for rel in (
        "unraid/cashpilot.xml",
        "unraid/cashpilot-worker.xml",
        "unraid/cashpilot-socket-proxy.xml",
        "contrib/app-stores/casaos/CashPilot/docker-compose.yml",
        "contrib/app-stores/runtipi/cashpilot/config.json",
        "contrib/app-stores/runtipi/cashpilot/docker-compose.yml",
    ):
        dst = tmp_path / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / rel, dst)

    res_stores = subprocess.run(
        [sys.executable, str(ROOT / ".github/scripts/pin-stores.py"), "v9.8.7", "--root", str(tmp_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_stores.returncode == 0, res_stores.stderr
    assert "drumsergio/cashpilot-socket-proxy:9.8.7" in (
        tmp_path / "contrib/app-stores/casaos/CashPilot/docker-compose.yml"
    ).read_text(encoding="utf-8")
    assert json.loads((tmp_path / "contrib/app-stores/runtipi/cashpilot/config.json").read_text())["version"] == "9.8.7"

    res_unraid = subprocess.run(
        [sys.executable, str(ROOT / ".github/scripts/pin-unraid.py"), "v9.8.7"],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_unraid.returncode == 0, res_unraid.stderr
    assert "<Repository>drumsergio/cashpilot-socket-proxy:9.8.7</Repository>" in (
        tmp_path / "unraid/cashpilot-socket-proxy.xml"
    ).read_text(encoding="utf-8")


def test_readme_installer_requires_compose_224_and_backs_up_modified_compose() -> None:
    """D2, §7 #24."""
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    assert "2.24.0" in readme
    assert "backups/pre-4.0.0" in readme
    assert "CASHPILOT_COMPOSE_DIR=" in readme
    assert "CASHPILOT_EARNER_SECRETS=file" in readme
    assert "check --upgrade" in readme
    assert not re.search(r"drumsergio/cashpilot(?:-[a-z-]+)?:4\.[0-9]", readme)


def test_no_sockguard_env_or_postargs_in_compose_or_templates_and_docs_updated() -> None:
    """D2 Part2: no SOCKGUARD_* or Unraid PostArgs in shipped compose/templates; FAQ & UPGRADING updated."""
    for rel in (
        "docker-compose.yml",
        "docker-compose.worker.yml",
        "docker-compose.build.yml",
        "unraid/cashpilot-socket-proxy.xml",
        "contrib/app-stores/casaos/CashPilot/docker-compose.yml",
        "contrib/app-stores/runtipi/cashpilot/docker-compose.yml",
    ):
        text = (ROOT / rel).read_text(encoding="utf-8")
        assert "SOCKGUARD_" not in text, f"{rel} still contains SOCKGUARD_*"
        assert "serve --config /config/sockguard.yaml" not in text, f"{rel} still contains 3.x PostArgs"
        assert "<PostArgs>" not in text or "<PostArgs/>" in text, f"{rel} has non-empty PostArgs"

    faq = (ROOT / "docs/faq.md").read_text(encoding="utf-8")
    assert "SOCKGUARD_UPSTREAM_SOCKET=/host-run/docker.sock" in faq
    assert "docker-compose.fleet.yml" not in faq

    upgrading = (ROOT / "UPGRADING.md").read_text(encoding="utf-8")
    assert "serve --config /config/sockguard.yaml" in upgrading
    assert "Post Arguments" in upgrading
    assert "CASHPILOT_PROXY_BIND_MOUNTS" in upgrading
