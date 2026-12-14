"""Compare a pinned Python report with Rust reopening the same private SQLite file."""

import argparse
import json
import subprocess
import sys
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

PIN = "2391fbcf78073e44a4550a60c1a745b3553a98a5"
SOURCE_DIGEST = "9984c271f515762c5a751d3befa21dd114271ae6fc37a335a23ac76fe73e762f"
REFERENCE = Path(__file__).resolve().with_name("reference.py")

# Latest native balance, accrued USD, number of physical daily closes.
CASES = {
    "separate": (24, 4, 6),
    "linked": (12, 2, 6),
    "legacy": (12, 4, 6),
    "legacy-tie": (22, 4, 6),
    "legacy-linked": (12, 2, 6),
    "pending": (24, 4, 6),
    "join-today": (13, 5, 8),
    "split-today": (26, 4, 8),
    "backfill": (12, 3, 8),
    "retired": (12, 4, 6),
    "counter-gap": (1, 2, 3),
    "quote-gap": (5, 13, 10),
    "late-split": (42, 22, 4),
    "late-split-purged": (42, 22, 3),
    "split-two-anchors": (43, 23, 4),
    "split-quote-gap": (None, None, 4),
    "observer-purged": (12, 2, 2),
    "retired-winner": (102, 2, 5),
    "legacy-id": (12, None, 2),
    "legacy-id-linked": (10, None, 2),
    "tagged-cutover": (22, None, 3),
    "legacy-resumed": (23, 0, 4),
    "points": (10, None, 1),
}


def verify(source):
    digest = sha256()
    files = [source / "pyproject.toml", source / "uv.lock"]
    files.extend(sorted(path for path in (source / "app").rglob("*") if path.suffix in {".py", ".json"}))
    for path in files:
        digest.update(path.relative_to(source).as_posix().encode() + b"\0")
        digest.update(sha256(path.read_bytes()).digest())
    if digest.hexdigest() != SOURCE_DIGEST:
        raise SystemExit(f"Expected Python sources and dependency inputs from {PIN} in {source}")


def run(command, cwd):
    output = subprocess.check_output(command, cwd=cwd, env={}, stdin=subprocess.DEVNULL, timeout=45)
    return json.loads(output)


def fingerprint(work):
    path = work / "cashpilot.db"
    if set(work.glob("cashpilot.db*")) != {path}:
        raise RuntimeError("Expected one closed database without SQLite sidecars")
    info = path.stat()
    return info.st_ino, info.st_mtime_ns, info.st_ctime_ns, work.stat().st_mtime_ns, sha256(path.read_bytes()).digest()


def check_boundaries(case, report, today):
    if case in {"late-split", "late-split-purged", "split-two-anchors"}:
        steps = [[today - 1, today - 2, "USD", 20, 1], [today, today - 2, "USD", 2, 1]]
        if case == "split-two-anchors":
            steps.append([today, today - 1, "USD", 1, 1])
            today_gain = 3
            service = ["USD", 43, 40, 3, 31, today]
        else:
            today_gain = 2
            service = ["USD", 42, 20, 22, 30, today]
        if report["steps"] != sorted(steps, key=json.dumps) or report["today_usd"] != today_gain:
            raise SystemExit(f"{case} unexpected split intervals or daily gain")
        if report["services"] != [service]:
            raise SystemExit(f"{case} expected the last comparable close for each current account")
    if case == "split-quote-gap" and (
        report["steps"] != [[today, today - 2, "XMR", 2, 1]] or report["total"]["unpriced"] != ["grass"]
    ):
        raise SystemExit("Expected a native XMR gain with no priced opening balance")
    if case == "points" and report["total"]["unpriced"]:
        raise SystemExit("Points must not be flagged as missing a price")
    if case == "observer-purged" and report["steps"] != [[today, today - 1, "USD", 2, 1]]:
        raise SystemExit("Purge lost the previous observer's winning close")
    if case == "retired-winner" and report["services"] != [["USD", 102, 10, 2, 90, today]]:
        raise SystemExit("Expected the prior group balance and no delta on the new holding")


def replay(source, candidate, case):
    with TemporaryDirectory(prefix="account-history-") as directory:
        work = Path(directory).resolve() / "fixture"
        reference = run([sys.executable, "-IB", REFERENCE, work, case], source)
        expected = reference["report"]
        before = fingerprint(work)
        actual = run([candidate, str(reference["today"])], work)
        if fingerprint(work) != before:
            raise SystemExit(f"{case} replay changed the database or its directory")

    # Registry IDs are random, so compare same-day export steps as a multiset.
    for report in (expected, actual):
        report["steps"].sort(key=json.dumps)
    if expected.keys() != actual.keys():
        raise SystemExit(f"{case} different fields, Python {expected.keys()}, Rust {actual.keys()}")
    for field, value in expected.items():
        if actual[field] != value:
            raise SystemExit(f"{case}/{field} Python {value!r}, Rust {actual[field]!r}")
    observed = expected["latest"], expected["accrued_usd"], len(expected["raw"])
    if observed != CASES[case]:
        raise SystemExit(f"{case} expected balance, USD gain and close count {CASES[case]}, got {observed}")
    dashboard = {"quote-gap": 0, "split-quote-gap": 30, "points": 0}.get(case, observed[0])
    if expected["dashboard_usd"] != dashboard:
        raise SystemExit(f"{case} expected a USD dashboard balance of {dashboard}")
    if case == "pending" and expected["groups"] != [[None, None], [None, None], [0, 0]]:
        raise SystemExit("Expected both streams to become linked tomorrow")
    check_boundaries(case, expected, reference["today"])
    print(f"{case} matched balance {observed[0]}, USD gain {observed[1]}, {observed[2]} raw closes", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    verify(source)
    print(f"Checking Python {PIN} against {candidate}", flush=True)
    failures = []
    for case in CASES:
        try:
            replay(source, candidate, case)
        except (SystemExit, AssertionError, ValueError) as exc:
            failures.append(case)
            print(f"{case} failed: {exc}", file=sys.stderr, flush=True)
    if failures:
        raise SystemExit(f"{len(failures)}/{len(CASES)} fixtures failed: {', '.join(failures)}")


if __name__ == "__main__":
    main()
