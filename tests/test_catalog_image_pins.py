"""Guard that every active/beta catalog Docker image (and speedshare) is pinned by @sha256: digest."""

from __future__ import annotations

import re
from pathlib import Path

import pytest
import yaml

ROOT = Path(__file__).resolve().parent.parent
SERVICES_DIR = ROOT / "services"
DIGEST_RE = re.compile(r"@sha256:[0-9a-f]{64}$")


def _active_or_beta_with_docker() -> list[Path]:
    paths: list[Path] = []
    for yml in sorted(SERVICES_DIR.rglob("*.yml")):
        if any(part.startswith("_") for part in yml.relative_to(SERVICES_DIR).parts):
            continue
        data = yaml.safe_load(yml.read_text(encoding="utf-8"))
        if data.get("status") not in ("active", "beta"):
            continue
        docker = data.get("docker") or {}
        if docker.get("image") or docker.get("image_by_arch"):
            paths.append(yml)
    return paths


ACTIVE_DOCKER_YAMLS = _active_or_beta_with_docker()


@pytest.mark.parametrize("yml_path", ACTIVE_DOCKER_YAMLS, ids=lambda p: p.stem)
def test_active_and_beta_catalog_images_are_digest_pinned(yml_path: Path):
    """No active or beta service may ship an untagged or floating-only image reference."""
    data = yaml.safe_load(yml_path.read_text(encoding="utf-8"))
    docker = data.get("docker") or {}
    image = docker.get("image")
    if image:
        assert DIGEST_RE.search(image), (
            f"{yml_path.name}: docker.image must be pinned by @sha256: digest, got {image!r}"
        )
    for arch, arch_image in (docker.get("image_by_arch") or {}).items():
        assert DIGEST_RE.search(arch_image), (
            f"{yml_path.name}: docker.image_by_arch[{arch!r}] must be pinned by @sha256: digest, got {arch_image!r}"
        )


def test_speedshare_image_is_pinned():
    """SpeedShare previously shipped an untagged third-party reference; keep it pinned."""
    path = SERVICES_DIR / "bandwidth" / "speedshare.yml"
    data = yaml.safe_load(path.read_text(encoding="utf-8"))
    image = data["docker"]["image"]
    assert DIGEST_RE.search(image), f"speedshare.yml image must be digest-pinned, got {image!r}"
