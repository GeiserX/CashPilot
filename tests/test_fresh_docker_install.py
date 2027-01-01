"""The release moves the install command of the README to the file it published."""

import hashlib
import os
import shutil
import subprocess
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
README = ROOT / "README.md"
COMPOSE = "services: {}\n"


def test_release_moves_the_installer_to_the_asset_it_published(tmp_path):
    readme = tmp_path / "README.md"
    readme.write_bytes(README.read_bytes())
    asset = tmp_path / "assets" / "docker-compose.yml"
    asset.parent.mkdir()
    asset.write_text(COMPOSE, encoding="utf-8")
    script = Path(".github/scripts/pin-install-readme.py")
    (tmp_path / script.parent).mkdir(parents=True)
    shutil.copy(ROOT / script, tmp_path / script)
    workflow = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"))
    run = next(
        step["run"]
        for job in workflow["jobs"].values()
        for step in job.get("steps", [])
        if step.get("name") == "Refresh the README installer"
    )
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True)
    args = ["bash", "-euo", "pipefail", "-c", run]
    environment = {**os.environ, "TAG": "v9.8.7", "RUNNER_TEMP": str(tmp_path)}
    subprocess.run(args, cwd=tmp_path, env=environment, check=True)

    digest = hashlib.sha256(COMPOSE.encode()).hexdigest()
    expected = readme.read_text(encoding="utf-8")
    assert f"release=v9.8.7\nchecksum={digest}\n" in expected
    assert subprocess.check_output(["git", "show", ":README.md"], cwd=tmp_path, text=True) == expected
    subprocess.run(args, cwd=tmp_path, env=environment, check=True)
    assert readme.read_text(encoding="utf-8") == expected
