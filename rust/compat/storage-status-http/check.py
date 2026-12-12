"""Compare complete storage status responses from ASGI and Tower."""

import argparse
import json
import runpy
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
SERVER = runpy.run_path(str(HERE.parent / "server-http/check.py"))
SELECT = runpy.run_path(str(HERE / "cases.py"))["select"]


def replay(args, cases):
    payload = json.dumps([dict(path=c.path, role=c.role, fixture=c.fixture) for c in cases], allow_nan=False).encode()
    with TemporaryDirectory(prefix="storage-status-http-") as folder:
        env = {"HOME": folder, "TMPDIR": folder, "TZ": "UTC", "LC_ALL": "C"}
        reference = subprocess.check_output(
            [sys.executable, "-IB", HERE / "reference.py", args.suite],
            cwd=args.source,
            stdin=subprocess.DEVNULL,
            env=env,
            timeout=60,
        )
        candidate = subprocess.check_output([args.candidate], cwd=folder, input=payload, env=env, timeout=60)
    return json.loads(reference), json.loads(candidate)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument(
        "--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-storage-status-replay"
    )
    parser.add_argument("--suite", choices=("ready", "all"), default="all")
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    cases = SELECT(args.suite)
    reference, candidate = replay(args, cases)
    for side, replies in (("ASGI", reference), ("Tower", candidate)):
        if not isinstance(replies, list) or len(replies) != len(cases):
            raise SystemExit(f"Expected {len(cases)} ordered responses from {side}")
    failures = set()
    for index, (case, left, right) in enumerate(zip(cases, reference, candidate, strict=True)):
        try:
            SERVER["compare"](SERVER["body"]("ASGI", case, left), SERVER["body"]("Tower", case, right))
        except (ValueError, TypeError) as error:
            failures.add(index)
            print(f"#{index + 1} {case.role or 'anonymous'} GET {case.path} — {error}", file=sys.stderr)
    SERVER["coverage"](cases, SELECT("all"), failures)
    print(f"storage-status matched {len(cases) - len(failures)}/{len(cases)} complete JSON responses")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
