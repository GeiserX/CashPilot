"""Pin CasaOS and Runtipi contrib store packages (and optional external store checkouts) to one release."""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

VERSION_RE = r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}"
IMAGE_RE = re.compile(
    rf"(drumsergio/cashpilot(?:-worker|-socket-proxy)?):(?:{VERSION_RE})"
)


def pin_compose_images(path: Path, version: str, expected_count: int = 3) -> bool:
    original = path.read_text(encoding="utf-8")
    updated, count = IMAGE_RE.subn(rf"\g<1>:{version}", original)
    if count != expected_count:
        raise ValueError(
            f"{path}: expected {expected_count} cashpilot image pins, found {count}"
        )
    updated = re.sub(
        rf'(?m)^(  version:\s*"){VERSION_RE}(")$',
        rf"\g<1>{version}\g<2>",
        updated,
    )
    if updated != original:
        path.write_text(updated, encoding="utf-8")
        return True
    return False


def pin_runtipi_config(path: Path, version: str) -> bool:
    original = path.read_text(encoding="utf-8")
    doc = json.loads(original)
    if doc.get("version") == version:
        return False
    doc["version"] = version
    doc["tipi_version"] = int(doc.get("tipi_version", 0)) + 1
    path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")
    return True


def pin_in_repo(version: str, root: Path = Path(".")) -> list[Path]:
    changed: list[Path] = []
    casaos = root / "contrib/app-stores/casaos/CashPilot/docker-compose.yml"
    if pin_compose_images(casaos, version, expected_count=3):
        changed.append(casaos)

    runtipi_compose = root / "contrib/app-stores/runtipi/cashpilot/docker-compose.yml"
    if pin_compose_images(runtipi_compose, version, expected_count=3):
        changed.append(runtipi_compose)

    runtipi_cfg = root / "contrib/app-stores/runtipi/cashpilot/config.json"
    if pin_runtipi_config(runtipi_cfg, version):
        changed.append(runtipi_cfg)

    return changed


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag", help="Release tag vX.Y.Z")
    parser.add_argument("--root", type=Path, default=Path("."))
    parser.add_argument("--runtipi-live", type=Path, help="Optional path to runtipi-appstore checkout")
    args = parser.parse_args(argv)

    if not re.fullmatch(rf"v{VERSION_RE}", args.tag):
        print(f"Usage: pin-stores.py vX.Y.Z (got {args.tag!r})", file=sys.stderr)
        return 2
    version = args.tag[1:]
    try:
        pin_in_repo(version, args.root)
        if args.runtipi_live:
            pin_compose_images(
                args.runtipi_live / "apps/cashpilot/docker-compose.yml",
                version,
                expected_count=3,
            )
            pin_runtipi_config(args.runtipi_live / "apps/cashpilot/config.json", version)
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        print(str(exc), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
