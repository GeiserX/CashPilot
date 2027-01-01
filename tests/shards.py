"""Split the suite into CI shards, and prove the shards ran all of it.

CI runs the suite as several jobs at once (``.github/workflows/test.yml``),
because one job took 17 minutes. Each job sets ``CASHPILOT_TEST_SHARD=i/n``
and runs ``pytest tests/`` as usual: every job collects the whole suite, then
keeps only the modules this split gives its shard. A module stays in one
shard, so its module-scoped fixtures still run once.

Each job also writes what it collected and kept to
``CASHPILOT_TEST_SHARD_REPORT``. ``.github/scripts/test-shards-check.py``
reads every report and fails unless each collected test ran in exactly one
shard. A shard that stops running, or a split that loses a module, turns the
``test`` check red instead of making the suite quietly smaller.
"""

from __future__ import annotations

import json
import os
import re
from collections import Counter
from pathlib import Path

SHARD_ENV = "CASHPILOT_TEST_SHARD"
REPORT_ENV = "CASHPILOT_TEST_SHARD_REPORT"

# The split counts tests, and a usual test takes about 0.06 s in CI. These
# modules take about 11 and 9 minutes with far fewer tests, so each counts as
# many usual tests. Without this, both can land in one shard, which then
# reaches the time limit of its job.
SLOW = {
    "tests/test_cashpilot_vm.py": 10_000,
    "tests/test_desktop_publish.py": 8_000,
}


def parse_shard(value: str) -> tuple[int, int]:
    """``"2/4"`` -> ``(2, 4)``. Anything else is an error, never "run it all"."""
    match = re.fullmatch(r"\s*(\d+)\s*/\s*(\d+)\s*", value)
    if not match:
        raise ValueError(f"{SHARD_ENV} must look like 2/4, not {value!r}")
    index, count = int(match.group(1)), int(match.group(2))
    if count < 1 or not 1 <= index <= count:
        raise ValueError(f"{SHARD_ENV}={value!r}: the shard must be between 1 and the count")
    return index, count


def module_of(nodeid: str) -> str:
    return nodeid.split("::", 1)[0]


def assign(weights: dict[str, int], count: int) -> dict[str, int]:
    """Give each module one shard (1-based), heaviest module first, to the lightest shard.

    The same modules and weights always give the same split, on every job.
    """
    loads = [0] * count
    out: dict[str, int] = {}
    for module in sorted(weights, key=lambda m: (-weights[m], m)):
        shard = min(range(count), key=lambda s: (loads[s], s))
        loads[shard] += weights[module]
        out[module] = shard + 1
    return out


def select(nodeids: list[str], index: int, count: int) -> list[bool]:
    """For each test, whether shard ``index`` of ``count`` runs it."""
    tests = Counter(module_of(n) for n in nodeids)
    weights = {module: max(n, SLOW.get(module, 0)) for module, n in tests.items()}
    shard_of = assign(weights, count)
    return [shard_of[module_of(n)] == index for n in nodeids]


def write_report(path: str | Path, index: int, count: int, collected: list[str], kept: list[str]) -> None:
    Path(path).write_text(
        json.dumps(
            {"shard": index, "count": count, "collected": sorted(collected), "kept": sorted(kept)},
            indent=0,
        ),
        encoding="utf-8",
    )


def check_reports(reports: list[dict]) -> list[str]:
    """Problems with a set of shard reports; empty when every test ran exactly once."""
    if not reports:
        return ["no shard reports were found"]
    problems = []
    counts = {r["count"] for r in reports}
    if len(counts) != 1:
        return [f"the shards disagree on how many shards there are: {sorted(counts)}"]
    (count,) = counts
    seen = Counter(r["shard"] for r in reports)
    missing = [i for i in range(1, count + 1) if i not in seen]
    if missing:
        problems.append(f"no report from shard(s) {missing} of {count}")
    twice = sorted(i for i, n in seen.items() if n > 1)
    if twice:
        problems.append(f"more than one report from shard(s) {twice}")
    collected = {tuple(r["collected"]) for r in reports}
    if len(collected) != 1:
        problems.append("the shards did not collect the same tests, so the split cannot be trusted")
    everything = set().union(*(set(r["collected"]) for r in reports))
    runs = Counter(n for r in reports for n in r["kept"])
    never = sorted(everything - set(runs))
    if never:
        problems.append(f"{len(never)} collected test(s) ran in no shard, first: {never[:5]}")
    again = sorted(n for n, k in runs.items() if k > 1)
    if again:
        problems.append(f"{len(again)} test(s) ran in more than one shard, first: {again[:5]}")
    return problems


def keep_this_shard(config, items) -> None:
    """The collection hook: drop every test of another shard. No variable, no change."""
    value = os.environ.get(SHARD_ENV)
    if value is None:
        return
    # Imported here: the check script reads this module on a Python with
    # only the standard library, where pytest is not installed.
    import pytest

    try:
        index, count = parse_shard(value)
    except ValueError as exc:
        raise pytest.UsageError(str(exc)) from exc
    nodeids = [item.nodeid for item in items]
    keep = select(nodeids, index, count)
    kept = [item for item, k in zip(items, keep, strict=True) if k]
    dropped = [item for item, k in zip(items, keep, strict=True) if not k]
    report = os.environ.get(REPORT_ENV)
    if report:
        write_report(report, index, count, nodeids, [item.nodeid for item in kept])
    if dropped:
        config.hook.pytest_deselected(items=dropped)
    items[:] = kept
