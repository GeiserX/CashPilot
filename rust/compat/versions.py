"""Replay the version warning against the running checkout's Python implementation."""

import itertools
import runpy
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
VERSIONS = (
    "",
    "dev",
    "latest",
    "1",
    "v1.11.15",
    "1.11.2",
    "1.4.4",
    "1.04.4",
    "vv1.11.0",
    "1.2.3-rc1",
    "3.5.²",
    "3.٤.1",
    "1..2",
    "1.2.",
    "1.2.1234567890",
    "1.2.999999999",
    "\x1cv1.2\x1f",
    "  v1.2.3.4\n",
)


def main(binary: str) -> None:
    version = runpy.run_path(str(ROOT / "app/version.py"))
    for reference, reported in itertools.product(VERSIONS, repeat=2):
        warn = version["skewed"](reference, reported)
        known = all(version["series"](s) and version["release_tuple"](s) for s in (reference, reported))
        expected = "skewed" if warn else "same-series" if known else "unknown"
        result = subprocess.run([binary, "skew", reference, reported], capture_output=True, text=True, timeout=5)
        if (result.returncode, result.stdout, result.stderr) != (int(warn), expected + "\n", ""):
            raise SystemExit(f"{reference!r} vs {reported!r} expected {expected}, got {result}")
    print(f"Matched {len(VERSIONS) ** 2} release pairs")


if __name__ == "__main__":
    main(sys.argv[1])
