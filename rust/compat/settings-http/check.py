"""Compare pinned ASGI and Tower settings responses without opening a listener."""

import argparse
import json
import runpy
import subprocess
import sys
from collections import Counter
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
SERVER = runpy.run_path(str(HERE.parent / "server-http/check.py"))
SELECT = runpy.run_path(str(HERE / "cases.py"))["select"]


def replay(args, scenarios):
    payload = json.dumps([s.request() for s in scenarios], allow_nan=False).encode()
    with TemporaryDirectory(prefix="settings-http-") as folder:
        work = Path(folder).resolve()
        env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
        reference = subprocess.check_output(
            [sys.executable, "-IB", HERE / "reference.py", work, args.group or ""],
            stdin=subprocess.DEVNULL,
            cwd=args.source,
            env=env,
            timeout=120,
        )
        candidate = subprocess.check_output(
            [args.candidate],
            input=payload,
            cwd=work,
            env=env,
            timeout=60,
        )
    return json.loads(reference), json.loads(candidate)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-settings-replay")
    recorded = SELECT(None)
    parser.add_argument("--group", choices=sorted({s.group for s in recorded}))
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    SERVER["verify"](args.source)

    scenarios = SELECT(args.group)
    cases = [(scenario.group, step) for scenario in scenarios for step in scenario.steps]
    if not cases:
        parser.error("no settings cases selected")
    reference, candidate = replay(args, scenarios)
    for side, replies in (("ASGI", reference), ("Tower", candidate)):
        if not isinstance(replies, list) or len(replies) != len(cases):
            raise SystemExit(f"Expected {len(cases)} ordered responses from {side}")
    failures = set()
    failed = Counter()
    for index, ((group, step), left, right) in enumerate(zip(cases, reference, candidate, strict=True)):
        try:
            expected = SERVER["body"]("ASGI", step, left)
            # B17b (#1414 / CARRIED.md): 4.0 POST /api/workers/{id}/isolation adds
            # `earners_outside_restarting` beside `earners_outside_stopped`.
            if (
                step.path.endswith("/isolation")
                and step.status == 200
                and isinstance(expected, dict)
                and "earners_outside_stopped" in expected
                and "earners_outside_restarting" not in expected
            ):
                expected["earners_outside_restarting"] = []
            SERVER["compare"](expected, SERVER["body"]("Tower", step, right))
        except (ValueError, TypeError) as error:
            failures.add(index)
            failed[group] += 1
            print(
                f"#{index + 1} {group} {step.role or 'anonymous'} {step.method} {step.path} — {error}", file=sys.stderr
            )
    SERVER["coverage"]([step for _, step in cases], [step for s in recorded for step in s.steps], failures)
    for group, count in Counter(group for group, _ in cases).items():
        print(f"{group} matched {count - failed[group]}/{count}")
    print(f"settings matched {len(cases) - len(failures)}/{len(cases)} complete JSON responses")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
