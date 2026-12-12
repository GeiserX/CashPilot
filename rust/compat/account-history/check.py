"""Compare a pinned Python report with Rust reopening the same private SQLite file."""

import argparse
import json
import subprocess
import sys
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

PIN = "49bbadf50d295894797844cd0e37ea1b253a7355"
SOURCE_DIGEST = "63c3fad733e0667cc31ab78823fce7122c09794e101015227ae2cfcbab6cee2e"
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
    if case != "quote-gap" and expected["dashboard_usd"] != observed[0]:
        raise SystemExit(f"{case} expected the USD dashboard to match the latest balance")
    if case == "pending" and expected["groups"] != [[None, None], [None, None], [0, 0]]:
        raise SystemExit("Expected both streams to become linked tomorrow")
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
    for case in CASES:
        replay(source, candidate, case)


if __name__ == "__main__":
    main()
