"""The Unraid templates install the same security default as docker-compose.yml.

Only cashpilot-socket-proxy holds the host's Docker socket, read-only. The
worker reaches Docker through the proxy's filtered socket in a host folder both
templates mount, carries the proxy's owner label, and fences its earners off
the LAN by default. Unraid templates cannot carry the proxy's policy inline, so
the proxy reads it from a file that the worker image writes (the command is in
the proxy template's Overview); the worker starts with the policy's fingerprint.

These templates are copied byte for byte to GeiserX/docker-templates, which
Community Applications reads, so each TemplateURL points there, on main.
"""

from __future__ import annotations

import re
import shlex
import subprocess
import xml.etree.ElementTree as ET
from pathlib import Path

import pytest
import yaml

from app import orchestrator, socket_policy

ROOT = Path(__file__).resolve().parent.parent
UNRAID = ROOT / "unraid"
PINNED = yaml.safe_load((ROOT / "docker-compose.yml").read_text())["services"]["cashpilot-socket-proxy"]["image"]
SOCKET = f"unix://{orchestrator.PROXY_SOCKET_DIR}/docker.sock"


def _load(name: str) -> ET.Element:
    return ET.parse(UNRAID / name).getroot()


def _paths(t: ET.Element) -> dict[str, tuple[str, str]]:
    """Container path -> (host path, mode) for every Path config."""
    return {c.get("Target"): (c.get("Default"), c.get("Mode")) for c in t.findall("Config") if c.get("Type") == "Path"}


def _vars(t: ET.Element) -> dict[str, str]:
    return {c.get("Target"): c.get("Default") for c in t.findall("Config") if c.get("Type") == "Variable"}


def problems(proxy: ET.Element, worker: ET.Element) -> list[str]:
    """Every way the pair falls short of the compose file's security default."""
    found = []
    wpaths, ppaths, wvars = _paths(worker), _paths(proxy), _vars(worker)
    if any(h == "/var/run/docker.sock" or t == "/var/run/docker.sock" for t, (h, _) in wpaths.items()):
        found.append("the worker mounts the raw Docker socket")
    if wvars.get("DOCKER_HOST") != SOCKET:
        found.append(f"the worker's DOCKER_HOST is not {SOCKET}")
    if ppaths.get("/var/run/docker.sock") != ("/var/run/docker.sock", "ro"):
        found.append("the proxy does not mount the host socket read-only")
    shared = orchestrator.PROXY_SOCKET_DIR
    if shared not in wpaths or wpaths[shared][0] != ppaths.get(shared, (None,))[0]:
        found.append(f"the worker and the proxy do not share one host folder at {shared}")
    if proxy.findtext("Repository") != PINNED:
        found.append(f"the proxy image is not {PINNED}, the one docker-compose.yml pins")
    if proxy.findtext("Network") != "none":
        found.append("the proxy has a network")
    extra = shlex.split(proxy.findtext("ExtraParams") or "")
    for flag in ("--cap-drop", "ALL", "no-new-privileges:true"):
        if flag not in extra:
            found.append(f"the proxy runs without {flag}")
    label = f"{socket_policy.OWNER_LABEL}={socket_policy.OWNER}"
    if label not in shlex.split(worker.findtext("ExtraParams") or ""):
        found.append(f"the worker lacks the owner label {label}")
    if wvars.get("CASHPILOT_ISOLATION") != "auto":
        found.append("LAN isolation is not the worker's default")
    if wvars.get("CASHPILOT_PROXY_POLICY") != socket_policy.digest():
        found.append("the worker's policy fingerprint is not this release's (run scripts/socket_proxy_policy.py)")
    return found


def test_the_pair_matches_the_compose_security_default():
    assert problems(_load("cashpilot-socket-proxy.xml"), _load("cashpilot-worker.xml")) == []


def test_the_check_can_fail():
    """CONTROL: the old worker template, which mounted the raw socket, fails."""
    worker = _load("cashpilot-worker.xml")
    for c in list(worker.findall("Config")):
        if c.get("Target") in (orchestrator.PROXY_SOCKET_DIR, "DOCKER_HOST"):
            worker.remove(c)
    ET.SubElement(
        worker, "Config", Type="Path", Target="/var/run/docker.sock", Default="/var/run/docker.sock", Mode="rw"
    )
    found = problems(_load("cashpilot-socket-proxy.xml"), worker)
    assert "the worker mounts the raw Docker socket" in found
    assert len(found) >= 3, found


def test_the_proxy_reads_its_policy_from_its_policy_folder():
    proxy = _load("cashpilot-socket-proxy.xml")
    args = shlex.split(proxy.findtext("PostArgs") or "")
    assert args[0] == "serve" and "--config" in args, args
    config = args[args.index("--config") + 1]
    folder = str(Path(config).parent)
    assert _paths(proxy).get(folder, (None, None))[1] == "ro", f"{folder} is not a read-only Path of the proxy"
    assert "policy()" in proxy.findtext("Overview"), "the Overview no longer says how to write the policy"


@pytest.mark.parametrize("path", sorted(UNRAID.glob("*.xml")), ids=lambda p: p.name)
def test_the_template_url_is_the_docker_templates_copy_on_main(path):
    url = ET.parse(path).getroot().findtext("TemplateURL")
    assert url == f"https://raw.githubusercontent.com/GeiserX/docker-templates/main/drumsergio/{path.name}", url


def test_the_policy_command_pulls_and_writes_beside_the_live_policy():
    """The Overview uses the same worker image as the template."""
    overview = _load("cashpilot-socket-proxy.xml").findtext("Overview")
    folder = orchestrator.UNRAID_POLICY_DIR
    live = f"{folder}/sockguard.yaml"
    tag = _load("cashpilot-worker.xml").findtext("Repository").rsplit(":", 1)[1]
    command = orchestrator.unraid_policy_command(tag)
    assert command in overview
    assert "--pull always" in command
    assert f"[ -f '{live}.new' ] && [ -s '{live}.new' ] && mv -f '{live}.new' '{live}'" in overview
    assert f"diff '{live}' '{live}.new'" in overview


def test_both_documented_policy_installs_require_a_nonempty_file():
    docs = (ROOT / "docs" / "app-stores.md").read_text(encoding="utf-8")
    install = "[ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'"
    assert docs.count(install) == 2


def test_failed_policy_generation_removes_a_previous_candidate(monkeypatch, tmp_path):
    monkeypatch.setattr(orchestrator, "UNRAID_POLICY_DIR", str(tmp_path))
    live = tmp_path / "sockguard.yaml"
    candidate = tmp_path / "sockguard.yaml.new"
    old_policy = socket_policy.policy()
    live.write_text(old_policy, encoding="utf-8")
    candidate.write_text(old_policy + "\n# Candidate from an earlier run\n", encoding="utf-8")

    command = orchestrator.unraid_policy_command("missing")
    # Fail the pull without requiring a Docker daemon in CI.
    result = subprocess.run(["sh", "-c", f"docker() {{ return 125; }}\n{command}"], check=False)

    assert result.returncode == 125
    assert live.read_text(encoding="utf-8") == old_policy
    assert list(tmp_path.iterdir()) == [live]


def test_the_overview_commands_support_a_policy_folder_with_spaces(tmp_path):
    folder = tmp_path / "Proxy policy"
    overview = _load("cashpilot-socket-proxy.xml").findtext("Overview")
    commands = [
        cmd.replace(orchestrator.UNRAID_POLICY_DIR, str(folder))
        for cmd in re.findall(r"\[code\](.*?)\[/code\]", overview)
    ]
    generate = commands[0]
    review = next(cmd for cmd in commands if cmd.startswith("diff "))
    promote = next(cmd for cmd in commands if cmd.startswith("[ "))
    candidate = folder / "sockguard.yaml.new"
    live = folder / "sockguard.yaml"

    subprocess.run(["sh", "-c", f"docker() {{ printf 'policy: new\\n'; }}\n{generate}"], check=True)
    assert candidate.read_text(encoding="utf-8") == "policy: new\n"
    live.write_text("policy: live\n", encoding="utf-8")
    result = subprocess.run(["sh", "-c", review], capture_output=True, text=True, check=False)
    assert result.returncode == 1
    assert "policy: live" in result.stdout and "policy: new" in result.stdout
    assert live.read_text(encoding="utf-8") == "policy: live\n"
    subprocess.run(["sh", "-c", promote], check=True)
    assert live.read_text(encoding="utf-8") == "policy: new\n"
    assert not candidate.exists()


def test_the_migration_command_pulls_the_image():
    """A stale local copy of the tag would run an older owner_migrate."""
    docs = (ROOT / "docs" / "app-stores.md").read_text(encoding="utf-8")
    block = docs[docs.index("```sh", docs.index("Label what the old worker made")) :]
    block = block[: block.index("```", 5)]
    assert "app.owner_migrate" in block and "--pull always" in block


def test_the_guide_waits_for_a_clean_migration_before_the_proxy():
    """A failed owner_migrate leaves unlabelled volumes the proxy refuses; the next step must not start."""
    docs = (ROOT / "docs" / "app-stores.md").read_text(encoding="utf-8")
    step = docs[docs.index("Label what the old worker made") : docs.index("Install `cashpilot-socket-proxy` as above")]
    assert "echo $?" in step
    assert "run the\n   same command again" in step
    assert "Do not install\n   the proxy until the command exits with `0`" in step


def test_the_guide_reads_migration_warnings_that_still_exit_0():
    """owner_migrate exits 0 when it leaves a shared volume or network alone; the guide must catch that too."""
    docs = (ROOT / "docs" / "app-stores.md").read_text(encoding="utf-8")
    step = docs[docs.index("Label what the old worker made") : docs.index("Install `cashpilot-socket-proxy` as above")]
    code = (ROOT / "app" / "owner_migrate.py").read_text(encoding="utf-8")
    # The two last lines the guide quotes are the ones the migration logs.
    assert '"Migration complete: everything the worker uses carries' in code
    assert '"Migration done, with %d thing(s) left as they were (above)."' in code
    flat = " ".join(step.split())
    assert "*Migration complete*" in flat
    assert "*Migration done, with N thing(s) left as they were*" in flat
    assert "until the last line says *Migration complete*" in flat


def test_every_policy_instruction_names_the_one_fixed_policy_folder():
    """The Policy field is editable, but every command uses one folder.

    So the template, the guide and the worker's update steps all say to keep
    the default. A changed folder would leave the proxy with no policy and an
    update that looks applied while the proxy keeps the old one.
    """
    proxy = _load("cashpilot-socket-proxy.xml")
    field = next(c for c in proxy.findall("Config") if c.get("Name") == "Policy")
    assert field.get("Default") == orchestrator.UNRAID_POLICY_DIR
    assert "Keep this default" in field.get("Description")
    assert "Keep the Policy folder at that default" in proxy.findtext("Requires")
    guide = " ".join((ROOT / "docs" / "app-stores.md").read_text().split())
    assert f"Keep the proxy's **Policy** folder at its default, `{orchestrator.UNRAID_POLICY_DIR}`." in guide
    fix = {"kind": "unraid", "release": "3.2.1", "command": "c", "recreate": "r", "promote": "p", "url": "u"}
    assert f"default Policy folder, {orchestrator.UNRAID_POLICY_DIR}" in orchestrator.proxy_policy_fix_text(fix)


def _catalog_counts() -> dict[str, int]:
    import sys

    sys.path.insert(0, str(ROOT / "scripts"))
    import generate_readme_tables as gen

    return gen.counts()


def test_the_listing_counts_match_the_catalog():
    """The Community Applications listing states catalog counts in plain text.

    An XML comment marker would not survive the listing, so the numbers are
    typed, and this check fails when the catalog moves. Update the numbers
    here and in GeiserX/docker-templates in the same change.
    """
    values = _catalog_counts()
    groups = sum(values[c] > 0 for c in ("bandwidth", "depin", "compute", "storage", "mining", "sensors"))
    ui = " ".join(_load("cashpilot.xml").findtext("Overview").split())
    worker = " ".join(_load("cashpilot-worker.xml").findtext("Overview").split())
    assert f"It covers {values['live']} earners in {groups} groups" in ui
    assert f"starts the {values['docker']} that run in Docker" in ui
    assert f"any of the {values['docker']} earners in the catalog that run in Docker" in worker


def test_the_listing_does_not_promise_the_fence_on_unraid():
    """The fence is tested on Linux Docker only (docs/isolation-check.md), not on Unraid."""
    table = (ROOT / "docs" / "isolation-check.md").read_text(encoding="utf-8")
    assert "| Unraid, Synology, QNAP | not tested |" in table
    for name in ("cashpilot.xml", "cashpilot-worker.xml"):
        overview = " ".join(_load(name).findtext("Overview").split())
        assert "LAN fence (tested on Linux Docker, not yet on Unraid)" in overview, name
        assert "fences the earners off" not in overview, name
