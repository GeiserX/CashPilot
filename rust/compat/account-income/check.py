"""Compare v22 account income downloads from the pinned ASGI app and Tower."""

import argparse
import csv
import io
import json
import runpy
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
HISTORY = runpy.run_path(str(HERE.parent / "account-history/check.py"))
INCOME = runpy.run_path(str(HERE.parent / "income-http/check.py"))
HTTP = INCOME["SERVER"]
Case = INCOME["Case"]
PIN = "2391fbcf78073e44a4550a60c1a745b3553a98a5"
TODAY = "2026-12-15"
MONTH = "?start=2026-11-01&end=2026-11-30"

# Expected native grass gain. Each exported step in these examples is one unit.
CASES = {
    "separate": 4,
    "preview": 4,
    "linked": 2,
    "legacy": 4,
    "legacy-linked": 2,
    "backfill": 3,
    "counter-gap": 2,
    "quote-gap": 3,
    "mixed": 2,
}


def probes(name):
    gain = CASES[name]
    extra = int(name == "mixed")
    yield Case("cashpilot", MONTH + "&format=cashpilot", rows=gain + extra + 1)
    yield Case("accrual", MONTH + "&format=koinly-accrual", rows=1 + extra)
    yield Case(
        "cash",
        MONTH + "&format=koinly-cash",
        rows=1,
        contains="2026-11-30 12:34:56,,,11,USD,,,11,USD,reward,CashPilot: grass payout via transfer,\r\n",
    )
    if name == "mixed":
        yield Case("snap", "?start=2026-11-30&end=2026-12-15&format=koinly-accrual", rows=2)
        yield Case(
            "opening",
            "?start=2026-11-30&end=2026-11-30&format=cashpilot",
            rows=3,
            contains="2026-11-30,2026-11-29,earned,grass,USD,1,1,1,USD,1,1,\r\n",
        )
        yield Case("unfinished", "?start=2026-12-01&format=koinly-accrual", 400)
        yield Case("missing-fiat", MONTH + "&currency=GBP", 502)


def check_rows(name, probe, body):
    if probe.name not in {"cashpilot", "accrual", "snap"}:
        return
    rows = list(csv.reader(io.StringIO(body, newline=""), strict=True))[1:]
    gap = name == "quote-gap"
    coin = "XMR" if gap else "USD"
    gain = CASES[name]
    if probe.name == "cashpilot":
        expected = []
        days = [29, 29, 30, 30] if gain == 4 else range(31 - gain, 31)
        for day in days:
            rate = {28: "", 29: "12", 30: "13"}[day] if gap else "1"
            expected.append(
                [f"2026-11-{day}", f"2026-11-{day - 1}", "earned", "grass", coin, "1", rate, rate, "USD", "1", rate, ""]
            )
        if name == "mixed":
            expected.append(
                ["2026-11-30", "2026-11-29", "accrued", "pool", "XMR", "2", "10", "20", "USD", "1", "20", ""]
            )
        expected.append(["2026-11-30", "", "payout", "grass", "USD", "11", "1", "11", "USD", "1", "11", "transfer"])
    else:
        # One missing daily price must suppress the whole month's worth.
        worth = ["", ""] if gap else [str(gain), "USD"]
        stamp = "2026-11-30 00:00:00"
        span = "2026-11-01 to 2026-11-30"
        expected = [
            [stamp, "", "", str(gain), coin, "", "", *worth, "reward", f"CashPilot: grass earnings, {span}", ""]
        ]
        if name == "mixed":
            expected.append(
                [
                    stamp,
                    "",
                    "",
                    "2",
                    "XMR",
                    "",
                    "",
                    "20",
                    "USD",
                    "mining",
                    f"CashPilot: pool accrued pool credit, {span}",
                    "",
                ]
            )
    if rows != expected:
        raise ValueError(f"unexpected ASGI records {rows!r}, expected {expected!r}")


def run(command, cwd, count):
    data = subprocess.check_output(command, cwd=cwd, env={}, stdin=subprocess.DEVNULL, timeout=90)
    replies = json.loads(data, object_pairs_hook=HTTP["unique"], parse_constant=HTTP["invalid_number"])
    if not isinstance(replies, list) or len(replies) != count:
        raise ValueError(f"expected {count} ordered responses from {command[0]}")
    return replies


def replay(source, candidate, name):
    requests = list(probes(name))
    paths = [probe.path for probe in requests]
    with TemporaryDirectory(prefix="account-income-") as directory:
        work = Path(directory).resolve() / "fixture"
        python = [sys.executable, "-IB", HERE / "reference.py", work, name, TODAY, *paths]
        expected = run(python, source, len(paths))
        before = HISTORY["fingerprint"](work)
        actual = run([candidate, TODAY, *paths], work, len(paths))
        if HISTORY["fingerprint"](work) != before:
            raise SystemExit(f"{name} replay changed the database or its directory")

    for probe, left, right in zip(requests, expected, actual, strict=True):
        try:
            check_rows(name, probe, left["body"])
            INCOME["compare"](probe, left, right)
        except (KeyError, TypeError, ValueError, AttributeError, csv.Error) as exc:
            raise SystemExit(f"{name} GET {probe.path} failed: {exc}") from exc
    print(f"{name} matched {len(paths)} responses, grass native gain {CASES[name]}", flush=True)
    return len(paths)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    if HISTORY["PIN"] != PIN:
        raise SystemExit("Account history reference changed. Review the income fixtures before advancing the pin.")
    HISTORY["verify"](source)
    print(f"Checking Python {PIN} against {candidate}", flush=True)
    matched = sum(replay(source, candidate, name) for name in CASES)
    if matched != 31:
        raise SystemExit(f"Expected 31 account income requests, got {matched}")
    print(f"{matched} matching account income GETs. No baseline HTTP coverage credit.")


if __name__ == "__main__":
    main()
