"""Every Unraid install and its policy generator use the same exact release."""

import re
import shutil
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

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
    proxy = (UNRAID / "cashpilot-socket-proxy.xml").read_text(encoding="utf-8")
    assert re.findall(r"drumsergio/cashpilot-worker:([^ ]+) ", proxy) == [tag]


def test_release_updates_all_three_references_and_leaves_the_proxy_digest(tmp_path):
    target = tmp_path / "unraid"
    shutil.copytree(UNRAID, target)
    before = template_images(target)
    subprocess.run([sys.executable, PIN_SCRIPT, "v9.8.7"], cwd=tmp_path, check=True)

    assert template_images(target) == {
        "cashpilot.xml": "drumsergio/cashpilot:9.8.7",
        "cashpilot-worker.xml": "drumsergio/cashpilot-worker:9.8.7",
        "cashpilot-socket-proxy.xml": before["cashpilot-socket-proxy.xml"],
    }
    pinned = {p.name: p.read_bytes() for p in target.glob("*.xml")}
    assert b"drumsergio/cashpilot-worker:9.8.7 " in pinned["cashpilot-socket-proxy.xml"]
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
