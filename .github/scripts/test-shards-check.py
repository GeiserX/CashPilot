"""Fail unless every test the CI shards collected ran in exactly one of them.

Usage: python -I .github/scripts/test-shards-check.py DIR

DIR holds one shard-report-*.json per shard (tests/shards.py writes them).
Exit 0 when the split is whole, 1 with the problems listed when it is not,
2 when DIR has no reports at all, so a missing download can never pass.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from tests.shards import check_reports  # noqa: E402


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    paths = sorted(Path(argv[1]).glob("**/shard-report-*.json"))
    if not paths:
        print(f"no shard reports under {argv[1]}", file=sys.stderr)
        return 2
    reports = [json.loads(p.read_text(encoding="utf-8")) for p in paths]
    problems = check_reports(reports)
    for problem in problems:
        print(f"::error::{problem}")
    if problems:
        return 1
    total = len(reports[0]["collected"])
    sizes = ", ".join(f"{r['shard']}: {len(r['kept'])}" for r in sorted(reports, key=lambda r: r["shard"]))
    print(f"all {total} collected tests ran in exactly one of {len(reports)} shards ({sizes})")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
