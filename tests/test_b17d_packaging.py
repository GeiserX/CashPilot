"""Packaging verification tests for 4.0 compose, store templates, installer, and release pin scripts."""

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
    assert "CASHPILOT_EARNER_SECRETS=${CASHPILOT_EARNER_SECRETS:-}" in worker_env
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
    assert "CASHPILOT_EARNER_SECRETS=${CASHPILOT_EARNER_SECRETS:-}" in worker_env
    assert "CASHPILOT_COMPOSE_DIR=${CASHPILOT_COMPOSE_DIR:-}" in worker_env
    assert "CASHPILOT_PROXY_BIND_MOUNTS=${CASHPILOT_PROXY_BIND_MOUNTS:-}" in worker_env


def test_worker_compose_proxy_and_worker_share_bind_env_vars(tmp_path: Path) -> None:
    """P1-7: proxy and worker receive identical CASHPILOT_COMPOSE_DIR and CASHPILOT_PROXY_BIND_MOUNTS."""
    import os

    compose_file = tmp_path / "docker-compose.worker.yml"
    shutil.copy2(ROOT / "docker-compose.worker.yml", compose_file)

    def _render(extra_env: dict[str, str] | None = None, env_file: Path | None = None) -> dict:
        cmd = ["docker", "compose", "-f", str(compose_file)]
        if env_file is not None:
            cmd.extend(["--env-file", str(env_file)])
        cmd.append("config")
        env = {k: v for k, v in os.environ.items() if k not in ("CASHPILOT_COMPOSE_DIR", "CASHPILOT_PROXY_BIND_MOUNTS")}
        if extra_env:
            env.update(extra_env)
        proc = subprocess.run(cmd, cwd=tmp_path, env=env, capture_output=True, text=True, check=False)
        assert proc.returncode == 0, proc.stderr
        return yaml.safe_load(proc.stdout)["services"]

    # 1. Defaults (neither exported nor in .env)
    svcs = _render()
    for var in ("CASHPILOT_COMPOSE_DIR", "CASHPILOT_PROXY_BIND_MOUNTS"):
        assert svcs["cashpilot-socket-proxy"]["environment"][var] == ""
        assert svcs["cashpilot-worker"]["environment"][var] == ""

    # 2. Shell exports with no .env
    svcs = _render({"CASHPILOT_COMPOSE_DIR": "/srv/cp", "CASHPILOT_PROXY_BIND_MOUNTS": "/mnt/storj"})
    for svc in ("cashpilot-socket-proxy", "cashpilot-worker"):
        assert svcs[svc]["environment"]["CASHPILOT_COMPOSE_DIR"] == "/srv/cp"
        assert svcs[svc]["environment"]["CASHPILOT_PROXY_BIND_MOUNTS"] == "/mnt/storj"

    # 3. --env-file
    ef = tmp_path / "custom.env"
    ef.write_text("CASHPILOT_COMPOSE_DIR=/opt/cp\nCASHPILOT_PROXY_BIND_MOUNTS=/data/a,/data/b\n", encoding="utf-8")
    svcs = _render(env_file=ef)
    for svc in ("cashpilot-socket-proxy", "cashpilot-worker"):
        assert svcs[svc]["environment"]["CASHPILOT_COMPOSE_DIR"] == "/opt/cp"
        assert svcs[svc]["environment"]["CASHPILOT_PROXY_BIND_MOUNTS"] == "/data/a,/data/b"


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
    assert w_configs["CASHPILOT_EARNER_SECRETS"]["Default"] == "env"
    assert "192.168.1.100" not in w_configs["CASHPILOT_UI_URL"]["Default"]
    assert "CASHPILOT_PROXY_POLICY" not in w_configs
    assert "CASHPILOT_COMPOSE_DIR" not in w_configs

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
    assert "CASHPILOT_EARNER_SECRETS=env" in casaos["services"]["cashpilot-worker"]["environment"]

    tipi_cfg = json.loads((ROOT / "contrib/app-stores/runtipi/cashpilot/config.json").read_text(encoding="utf-8"))
    assert tipi_cfg["port"] == 8514
    admin_field = next(f for f in tipi_cfg["form_fields"] if f["env_variable"] == "CASHPILOT_ADMIN_API_KEY")
    assert admin_field["type"] == "password"
    assert admin_field["required"] is False

    tipi = yaml.safe_load(
        (ROOT / "contrib/app-stores/runtipi/cashpilot/docker-compose.yml").read_text(encoding="utf-8")
    )
    assert "cashpilot-migrate" not in tipi["services"]
    assert tipi["services"]["cashpilot-socket-proxy"]["image"].startswith("drumsergio/cashpilot-socket-proxy:")
    assert (
        "CASHPILOT_EARNER_SECRETS=${CASHPILOT_EARNER_SECRETS:-env}"
        in tipi["services"]["cashpilot-worker"]["environment"]
    )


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
    cfg_before = json.loads((ROOT / "contrib/app-stores/runtipi/cashpilot/config.json").read_text())
    cfg_after = json.loads((tmp_path / "contrib/app-stores/runtipi/cashpilot/config.json").read_text())
    assert cfg_after["version"] == "9.8.7"
    assert cfg_after["tipi_version"] == int(cfg_before["tipi_version"]) + 1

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


def test_readme_installer_requires_compose_224_and_f8_fresh_only_earner_secrets() -> None:
    """Verify Compose 2.24+ check, fresh-only earner secrets, no CASHPILOT_COMPOSE_DIR auto-write, and 3.x template defaults."""
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    assert "2.24.0" in readme
    assert "backups/pre-4.0.0-$(date" in readme
    assert "CASHPILOT_COMPOSE_DIR=" not in readme
    assert "CASHPILOT_EARNER_SECRETS=file" in readme
    assert 'if [[ "$fresh" -eq 1 ]]; then' in readme
    # The 3.x UI image has no /usr/local/bin/cashpilot; the upgrade check joins the
    # installer when the UI image is the Rust one (B18).
    assert "check --upgrade" not in readme
    assert not re.search(r"drumsergio/cashpilot(?:-[a-z-]+)?:4(?:\.[0-9]+)?(?:[^0-9]|$)", readme)

    # Compose files and store templates keep the 3.x earner-secrets default.
    for rel in (
        "docker-compose.yml",
        "docker-compose.worker.yml",
        "unraid/cashpilot-worker.xml",
        "contrib/app-stores/casaos/CashPilot/docker-compose.yml",
        "contrib/app-stores/runtipi/cashpilot/docker-compose.yml",
    ):
        text = (ROOT / rel).read_text(encoding="utf-8")
        assert ":-file" not in text, f"{rel} must not default CASHPILOT_EARNER_SECRETS to file"
        assert 'Default="file"' not in text, f'{rel} must not set Default="file"'
        assert "CASHPILOT_EARNER_SECRETS=file" not in text, f"{rel} must not hardcode file"


def test_no_sockguard_env_or_postargs_in_compose_or_templates_and_docs_updated() -> None:
    """Verify no SOCKGUARD_* or 3.x PostArgs remain in compose/templates and upgrade docs cover all 4.0 steps."""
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
    assert "drumsergio/cashpilot-socket-proxy:<4.x>" in upgrading
    assert "serve --config /config/sockguard.yaml" in upgrading
    assert "Post Arguments" in upgrading
    assert "/config" in upgrading and "unused" in upgrading
    assert "configs:" in upgrading and "codeswhat/sockguard" in upgrading
    assert "8443" in upgrading and "lost" in upgrading
    assert "--env-file" in upgrading and "cp -p /path/to/custom.env .env" in upgrading
    assert "CASHPILOT_PROXY_BIND_MOUNTS" in upgrading
    assert "CASHPILOT_EARNER_SECRETS=file" in upgrading


def test_f8b_installer_sets_earner_secrets_only_on_fresh_install_and_refuses_modified_compose(
    tmp_path: Path,
) -> None:
    """Fresh install (no compose, no .env, no cashpilot compose volumes) writes
    CASHPILOT_EARNER_SECRETS=file without CASHPILOT_COMPOSE_DIR; existing .env,
    existing compose volumes, or volume-list failure do not opt in; appending to
    an unterminated .env inserts a newline first; modified compose is refused.
    """
    import hashlib

    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    m = re.search(r"bash <<'CASHPILOT_INSTALL'\n(.*?)\nCASHPILOT_INSTALL", readme, re.S)
    assert m is not None
    script = m.group(1)

    asset_content = b"services:\n  cashpilot-ui:\n    image: drumsergio/cashpilot:3.7\n"
    asset_hash = hashlib.sha256(asset_content).hexdigest()
    script_test = re.sub(r"^checksum=[0-9a-f]{64}$", f"checksum={asset_hash}", script, flags=re.M)

    asset_file = tmp_path / "asset.yml"
    asset_file.write_bytes(asset_content)

    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    curl_stub = bin_dir / "curl"
    curl_stub.write_text(
        f'#!/bin/sh\nout=""\nwhile [ $# -gt 0 ]; do\n'
        f'  if [ "$1" = "--output" ]; then out="$2"; shift 2; continue; fi\n'
        f'  shift\ndone\ncp "{asset_file}" "$out"\n'
    )
    curl_stub.chmod(0o755)
    docker_stub = bin_dir / "docker"
    docker_stub.write_text(
        "#!/bin/sh\n"
        'if [ "$1" = "compose" ] && [ "$2" = "version" ]; then echo "v2.33.0"; exit 0; fi\n'
        'if [ "$1" = "volume" ] && [ "$2" = "ls" ]; then\n'
        '  if [ -n "${STUB_VOL_FAIL:-}" ]; then exit 1; fi\n'
        '  if [ -n "${STUB_VOLS:-}" ]; then printf "%s\\n" "$STUB_VOLS"; fi\n'
        "  exit 0\n"
        "fi\n"
        "exit 0\n"
    )
    docker_stub.chmod(0o755)

    env = {"PATH": f"{bin_dir}:/usr/bin:/bin"}

    # 1. Truly fresh install -> writes CASHPILOT_EARNER_SECRETS=file and NOT CASHPILOT_COMPOSE_DIR.
    fresh_dir = tmp_path / "fresh"
    fresh_dir.mkdir()
    res_fresh = subprocess.run(
        ["bash", "-c", script_test],
        cwd=fresh_dir,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_fresh.returncode == 0, res_fresh.stderr
    fresh_env = (fresh_dir / "cashpilot" / ".env").read_text(encoding="utf-8")
    assert fresh_env == "CASHPILOT_EARNER_SECRETS=file\n"
    assert "CASHPILOT_COMPOSE_DIR" not in fresh_env

    # 2. Existing .env (even with no docker-compose.yml yet) -> NOT fresh, does not opt in.
    env_only_dir = tmp_path / "env_only"
    (env_only_dir / "cashpilot").mkdir(parents=True)
    (env_only_dir / "cashpilot" / ".env").write_text("CASHPILOT_UI_PORT=8088", encoding="utf-8")
    res_env_only = subprocess.run(
        ["bash", "-c", script_test],
        cwd=env_only_dir,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_env_only.returncode == 0, res_env_only.stderr
    assert (env_only_dir / "cashpilot" / ".env").read_text(encoding="utf-8") == "CASHPILOT_UI_PORT=8088"

    # 3. Existing cashpilot compose-project volume -> NOT fresh, does not opt in.
    vol_dir = tmp_path / "has_vol"
    vol_dir.mkdir()
    res_vol = subprocess.run(
        ["bash", "-c", script_test],
        cwd=vol_dir,
        env={**env, "STUB_VOLS": "cashpilot_cashpilot_data"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_vol.returncode == 0, res_vol.stderr
    assert not (vol_dir / "cashpilot" / ".env").exists()

    # 4. docker volume ls failure ("can't tell") -> does NOT opt in.
    vol_fail_dir = tmp_path / "vol_fail"
    vol_fail_dir.mkdir()
    res_vol_fail = subprocess.run(
        ["bash", "-c", script_test],
        cwd=vol_fail_dir,
        env={**env, "STUB_VOL_FAIL": "1"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_vol_fail.returncode == 0, res_vol_fail.stderr
    assert not (vol_fail_dir / "cashpilot" / ".env").exists()

    # 5. Trailing-newline guard: appending to a non-empty .env without trailing newline inserts '\n' first.
    append_block = re.search(
        r"if ! grep -q \'\^CASHPILOT_EARNER_SECRETS=\' \.env; then\n(.*?)\n    fi",
        script,
        re.S,
    )
    assert append_block is not None
    nl_dir = tmp_path / "no_trailing_nl"
    nl_dir.mkdir()
    (nl_dir / ".env").write_text("CASHPILOT_UI_PORT=8088", encoding="utf-8")
    res_nl = subprocess.run(
        ["bash", "-eu", "-c", append_block.group(0)],
        cwd=nl_dir,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_nl.returncode == 0, res_nl.stderr
    assert (nl_dir / ".env").read_text(encoding="utf-8") == "CASHPILOT_UI_PORT=8088\nCASHPILOT_EARNER_SECRETS=file\n"

    # 6. Existing modified compose: refused with non-zero exit, original file untouched.
    mod_dir = tmp_path / "modified"
    (mod_dir / "cashpilot").mkdir(parents=True)
    (mod_dir / "cashpilot" / "docker-compose.yml").write_text("# custom compose\n", encoding="utf-8")
    res_mod = subprocess.run(
        ["bash", "-c", script_test],
        cwd=mod_dir,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_mod.returncode != 0
    assert "Existing docker-compose.yml differs" in res_mod.stderr
    assert (mod_dir / "cashpilot" / "docker-compose.yml").read_text(encoding="utf-8") == "# custom compose\n"
