"""Read web and effective Desktop service definitions from one snapshot.

Desktop overlay coverage via ``services/_desktop/`` is forward-compatible and
activates automatically once the Desktop catalog overlay lands in this
repository. Until that monorepo migration lands, ``CashPilot-Desktop`` maintains
``catalog-overlay/`` in its sibling repository, so Desktop-only pins are out of
scope for this gate and are not checked here.
"""

from __future__ import annotations

import hashlib
import re
from pathlib import PurePosixPath

import yaml

# Forward-compatible Desktop overlay path: absent on main until the Desktop
# catalog overlay moves from the sibling CashPilot-Desktop repo
# (catalog-overlay/) into services/_desktop/. When absent, only web services/
# definitions are checked.
DESKTOP = "services/_desktop/"
PINS = DESKTOP + "image-pins.yml"
HOLDS = DESKTOP + "holds.yml"
RETIRED = {"dead", "dropped", "broken"}


def service_yaml(path: str) -> bool:
    parts = PurePosixPath(path).parts
    return (
        len(parts) > 1
        and parts[0] == "services"
        and path.endswith((".yml", ".yaml"))
        and not any(part.startswith("_") for part in parts[1:])
    )


def deployments(files: dict[str, str]) -> dict[tuple[str, str], tuple[str, dict]]:
    """Index by deployment and slug so renames and overlay transitions keep their baseline."""
    web = {path: text for path, text in files.items() if service_yaml(path)}
    desktop = web.copy()
    paths = {path: path for path in web}
    holds = yaml.safe_load(files.get(HOLDS, "holds: {}"))["holds"]
    pins = yaml.safe_load(files.get(PINS, "pins: {}"))["pins"]
    if not isinstance(holds, dict) or not isinstance(pins, dict):
        raise ValueError("Desktop holds and pins must be mappings")
    for path, hold in holds.items():
        source = DESKTOP + "hold/" + path
        if path not in web or source not in files:
            raise ValueError(f"missing web or held service for {path}")
        digest = hashlib.sha256(web[path].replace("\r\n", "\n").encode()).hexdigest()
        if hold["web_sha256"] != digest:
            raise ValueError(f"{path}: reconcile the Desktop hold and review web_sha256 ({digest})")
        desktop[path], paths[path] = files[source], source
    for source, text in files.items():
        if source.startswith(DESKTOP + "hold/") and source.removeprefix(DESKTOP + "hold/") not in holds:
            raise ValueError(f"unregistered Desktop hold: {source}")
        if source.startswith(DESKTOP + "append/"):
            path = "services/" + source.removeprefix(DESKTOP + "append/")
            if service_yaml(path):
                desktop[path] = desktop.get(path, "") + "\n\n" + text
                paths.setdefault(path, source)

    result = {}
    for kind, catalog in [("web", web), ("desktop", desktop)]:
        for path, text in catalog.items():
            data = yaml.safe_load(text)
            if not isinstance(data, dict):
                raise ValueError(f"{path}: expected a service mapping")
            slug = data.get("slug") or PurePosixPath(path).stem
            source = path if kind == "web" else paths[path]
            if kind == "desktop" and slug in pins:
                pin = pins.pop(slug)["image"]
                docker = data["docker"]
                upstream = docker["image"]
                if docker.get("tag") and ":" not in upstream.rsplit("/", 1)[-1]:
                    upstream += ":" + str(docker["tag"])
                if (
                    data.get("status") in RETIRED
                    or not upstream
                    or "@" in upstream
                    or not re.fullmatch(re.escape(upstream) + r"@sha256:[0-9a-f]{64}", pin)
                ):
                    raise ValueError(f"{PINS}: {slug} must pin the live floating upstream repository and tag")
                docker["image"], source = pin, PINS
            if kind == "desktop" and PINS in files and data.get("status") not in RETIRED:
                image = (data.get("docker") or {}).get("image")
                if image and not re.search(r"@sha256:[0-9a-f]{64}$", image):
                    raise ValueError(f"{PINS}: missing Desktop pin for {slug}")
            if (kind, slug) in result:
                raise ValueError(f"duplicate service slug: {slug}")
            result[kind, slug] = source, data
    if pins:
        raise ValueError(f"unknown Desktop service pins: {sorted(pins)}")
    return result
