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

import shlex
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


def test_both_documented_policy_installs_require_a_nonempty_file():
    docs = (ROOT / "docs" / "app-stores.md").read_text(encoding="utf-8")
    install = "[ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'"
    assert docs.count(install) == 2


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
