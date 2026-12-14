"""Compare account-aware earnings GETs against the pinned Python v22 application."""

import argparse
import runpy
import sys
from datetime import date, timedelta
from decimal import Decimal
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
HISTORY = runpy.run_path(str(HERE.parent / "account-history/check.py"))
HTTP = runpy.run_path(str(HERE.parent / "server-http/check.py"))
BASE = "/api/earnings/"
PATHS = tuple(
    BASE + route for route in ("summary", "daily", "daily?days=2", "breakdown", "history", "history?period=all")
)

# Native current balance, priced gains in the last seven days, distinct history dates.
CASES = {
    "separate": (24, 4, 3),
    "linked": (12, 2, 3),
    "legacy": (12, 4, 3),
    "legacy-linked": (12, 2, 3),
    "legacy-tie": (22, 4, 3),
    "pending": (24, 4, 3),
    "join-today": (13, 5, 4),
    "split-today": (26, 4, 4),
    "backfill": (12, 3, 4),
    "retired": (12, 4, 3),
    "counter-gap": (1, 2, 3),
    "quote-gap": (5, 13, 5),
    "window": (12, 2, 5),
    "priced-zero": (0, 0, 1),
    "partial-bonus": (20, 0, 1),
}


def check_fixture(case, day, bodies):
    balance, gain, dates = CASES[case]
    today = date(1970, 1, 1) + timedelta(days=day)
    summary = bodies["summary"]
    daily = bodies["daily"]
    breakdown = bodies["breakdown"]
    history = bodies["history?period=all"]
    week = bodies["history"]
    headline = {"quote-gap": 65, "partial-bonus": 1}.get(case, balance)
    if summary["latest_reading"] != today.isoformat() or summary["total"] != headline:
        raise AssertionError(f"{case} unexpected headline {summary}")
    if len(daily) != 7 or sum(row["amount"] for row in daily) != gain or bodies["daily?days=2"] != daily[-2:]:
        raise AssertionError(f"{case} unexpected daily gains {daily}")
    if len(breakdown) != 1 or breakdown[0]["balance"] != balance:
        raise AssertionError(f"{case} unexpected holdings {breakdown}")
    transition_delta = {"join-today": 1, "split-today": 2}
    if case in transition_delta and breakdown[0]["delta"] != transition_delta[case]:
        raise AssertionError(f"{case} unexpected first-day balance delta {breakdown}")
    if case == "priced-zero" and (summary["total_bonus"] != 8 or summary["unpriced_platforms"]):
        raise AssertionError(f"{case} unexpected pricing of the signup bonus {summary}")
    if case == "partial-bonus" and (summary["total_bonus"], summary["total_adjusted"], summary["earned_all_time"]) != (
        Decimal("0.2"),
        Decimal("0.8"),
        Decimal("0.8"),
    ):
        raise AssertionError(f"{case} unexpected partial bonus or lifetime {summary}")
    eligible = None if case in {"quote-gap", "priced-zero", "partial-bonus"} else case == "legacy-tie"
    if breakdown[0]["cashout"]["eligible"] is not eligible:
        raise AssertionError(f"{case} unexpected individual cashout eligibility {breakdown}")
    if (
        len(history) != dates
        or len({row["date"] for row in history}) != dates
        or history[0]["date"] != today.isoformat()
    ):
        raise AssertionError(f"{case} unexpected historical balances {history}")
    if case == "window":
        if week != history[:-1] or week[-1]["date"] != (today - timedelta(days=7)).isoformat():
            raise AssertionError(f"{case} incorrect week cutoff {week}")
    elif week != history:
        raise AssertionError(f"{case} expected every date in the week {week}")


def replay(source, candidate, case):
    with TemporaryDirectory(prefix="account-views-") as directory:
        work = Path(directory).resolve() / "fixture"
        python = [sys.executable, "-IB", HERE / "reference.py", work, case, *PATHS]
        result = HISTORY["run"](python, source)
        before = HISTORY["fingerprint"](work)
        bonus = {"priced-zero": "2", "partial-bonus": "4"}.get(case, "0")
        actual = HISTORY["run"]([candidate, str(result["today"]), bonus, *PATHS], work)
        if HISTORY["fingerprint"](work) != before:
            raise SystemExit(f"{case} replay changed the database or its directory")

    expected = result["replies"]
    for side, replies in (("ASGI", expected), ("Tower", actual)):
        if not isinstance(replies, list) or len(replies) != len(PATHS):
            raise SystemExit(f"{case} expected {len(PATHS)} ordered responses from {side}")
    bodies = {}
    for path, reference, rust in zip(PATHS, expected, actual, strict=True):
        request = HTTP["Case"](case, path)
        try:
            left = HTTP["body"]("ASGI", request, reference)
            right = HTTP["body"]("Tower", request, rust)
            HTTP["compare"](left, right)
        except (ValueError, TypeError) as exc:
            raise SystemExit(f"{case} GET {path} failed: {exc}") from exc
        bodies[path.removeprefix(BASE)] = left
    check_fixture(case, result["today"], bodies)
    print(f"{case} matched {len(PATHS)} account earnings responses", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    HISTORY["verify"](source)
    print(f"Checking Python {HISTORY['PIN']} against {candidate}", flush=True)
    failures = []
    for case in CASES:
        try:
            replay(source, candidate, case)
        except (SystemExit, AssertionError, ValueError) as exc:
            failures.append(case)
            print(f"{case} failed: {exc}", file=sys.stderr, flush=True)
    if failures:
        raise SystemExit(f"{len(failures)}/{len(CASES)} fixtures failed: {', '.join(failures)}")
    print(f"{len(CASES) * len(PATHS)} matching account-view GETs. No baseline HTTP coverage credit.")


if __name__ == "__main__":
    main()
