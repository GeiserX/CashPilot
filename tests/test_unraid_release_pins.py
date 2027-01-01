"""The Unraid templates and Helm chart pin the same exact server release."""

import re
import shutil
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
UNRAID = ROOT / "unraid"
PIN_SCRIPT = ROOT / ".github" / "scripts" / "pin-unraid.py"


def template_images(folder):
    return {path.name: ET.parse(path).getroot().findtext("Repository") for path in sorted(folder.glob("*.xml"))}


def test_unraid_images_and_policy_are_pinned_to_the_same_exact_release():
    images = template_images(UNRAID)
    match = re.fullmatch(r"drumsergio/cashpilot:([0-9]+\.[0-9]+\.[0-9]+)", images["cashpilot.xml"])
    assert match, "Community Applications must install an exact UI release"
    tag = match[1]
    assert images["cashpilot-worker.xml"] == f"drumsergio/cashpilot-worker:{tag}"
    assert images["cashpilot-socket-proxy.xml"] == f"drumsergio/cashpilot-socket-proxy:{tag}"
    chart = yaml.safe_load((ROOT / "charts/cashpilot/Chart.yaml").read_text(encoding="utf-8"))
    assert chart["appVersion"] == tag, "Helm appVersion must match the server image"
    assert chart["version"] == tag, "Helm chart version must match the server release"


def test_release_updates_all_three_templates_idempotently(tmp_path):
    target = tmp_path / "unraid"
    shutil.copytree(UNRAID, target)
    subprocess.run([sys.executable, PIN_SCRIPT, "v9.8.7"], cwd=tmp_path, check=True)

    assert template_images(target) == {
        "cashpilot.xml": "drumsergio/cashpilot:9.8.7",
        "cashpilot-worker.xml": "drumsergio/cashpilot-worker:9.8.7",
        "cashpilot-socket-proxy.xml": "drumsergio/cashpilot-socket-proxy:9.8.7",
    }
    pinned = {p.name: p.read_bytes() for p in target.glob("*.xml")}
    subprocess.run([sys.executable, PIN_SCRIPT, "v9.8.7"], cwd=tmp_path, check=True)
    assert {p.name: p.read_bytes() for p in target.glob("*.xml")} == pinned


def test_invalid_template_refuses_to_update_the_other_templates(tmp_path):
    target = tmp_path / "unraid"
    shutil.copytree(UNRAID, target)
    worker = target / "cashpilot-worker.xml"
    worker.write_text(worker.read_text().replace("drumsergio/cashpilot-worker:", "invalid:"), encoding="utf-8")
    before = {p.name: p.read_bytes() for p in target.glob("*.xml")}

    result = subprocess.run([sys.executable, PIN_SCRIPT, "v9.8.7"], cwd=tmp_path, capture_output=True, check=False)

    assert result.returncode != 0
    assert b"cashpilot-worker.xml" in result.stderr
    assert {p.name: p.read_bytes() for p in target.glob("*.xml")} == before


def test_unraid_docs_upgrade_baked_socket_proxy_before_worker():
    """4.0 bakes the policy into drumsergio/cashpilot-socket-proxy; no sockguard.yaml.new flow remains."""
    docs = ROOT / "docs"
    en_text = (docs / "app-stores.md").read_text(encoding="utf-8").split("\n### TrueNAS SCALE", 1)[0]
    assert "sockguard.yaml.new" not in en_text
    upgrade = en_text.split("To upgrade:", 1)[1]
    assert "drumsergio/cashpilot-socket-proxy:X.Y.Z" in upgrade
    assert upgrade.index("drumsergio/cashpilot-socket-proxy:X.Y.Z") < upgrade.index("drumsergio/cashpilot-worker:X.Y.Z")
    for path in docs.glob("i18n/*/app-stores.md"):
        assert "sockguard.yaml.new" not in path.read_text(encoding="utf-8"), path
