"""Compare pinned ASGI and Tower metadata responses without opening a listener."""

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
    with TemporaryDirectory(prefix="metadata-http-") as folder:
        work = Path(folder).resolve()
        env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
        reference = subprocess.check_output(
            [sys.executable, "-IB", HERE / "reference.py", args.group or "", args.suite],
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


def decode(side, group, step, reply):
    if group != "compose" or step.status != 200:
        return SERVER["body"](side, step, reply)
    if (
        not isinstance(reply, list)
        or len(reply) != 3
        or reply[:2] != [200, "text/plain; charset=utf-8"]
        or not isinstance(reply[2], str)
        or not reply[2]
    ):
        raise ValueError(f"{side} expected HTTP 200 and a nonempty UTF-8 text/plain response")
    return reply[2].encode("utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-metadata-replay")
    parser.add_argument("--suite", choices=("ready", "incomplete", "all"), default="all")
    recorded = SELECT(None, "all")
    parser.add_argument("--group", choices=sorted({s.group for s in recorded}))
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    SERVER["verify"](args.source)

    scenarios = SELECT(args.group, args.suite)
    cases = [(scenario.group, step) for scenario in scenarios for step in scenario.steps]
    if not cases:
        parser.error("no metadata cases selected")
    reference, candidate = replay(args, scenarios)
    for side, replies in (("ASGI", reference), ("Tower", candidate)):
        if not isinstance(replies, list) or len(replies) != len(cases):
            raise SystemExit(f"Expected {len(cases)} ordered responses from {side}")
    failures = set()
    failed = Counter()
    for index, ((group, step), left, right) in enumerate(zip(cases, reference, candidate, strict=True)):
        try:
            expected = decode("ASGI", group, step, left)
            actual = decode("Tower", group, step, right)
            if isinstance(expected, bytes) and expected != actual:
                offset = next(
                    (i for i, (a, b) in enumerate(zip(expected, actual, strict=False)) if a != b),
                    min(len(expected), len(actual)),
                )
                raise ValueError(f"Compose first differs at byte {offset} (ASGI {len(expected)}, Tower {len(actual)})")
            SERVER["compare"](expected, actual)
        except (ValueError, TypeError) as error:
            failures.add(index)
            failed[group] += 1
            print(
                f"#{index + 1} {group}/{step.name} {step.role or 'anonymous'} {step.method} {step.path} — {error}",
                file=sys.stderr,
            )
    SERVER["coverage"]([step for _, step in cases], [step for s in recorded for step in s.steps], failures)
    for group, count in Counter(group for group, _ in cases).items():
        print(f"{group} matched {count - failed[group]}/{count}")
    print(f"metadata matched {len(cases) - len(failures)}/{len(cases)} complete responses")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
