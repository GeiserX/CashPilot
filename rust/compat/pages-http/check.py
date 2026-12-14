"""Compare pinned page decisions and partial HTML projections in separate suites."""

import argparse
import json
import runpy
import subprocess
import sys
from collections import Counter
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
SERVER = runpy.run_path(str(HERE.parent / "server-http/check.py"))
SELECT = runpy.run_path(str(HERE / "cases.py"))["select"]
PROJECT = runpy.run_path(str(HERE / "dom.py"))["project"]
PAGE_DIGEST = "8056b2f57dd9e48f5d1a172dac844977df4914fb68314fca4a591b2a24d4e1db"


def verify(source):
    SERVER["verify"](source)
    app = source / "app"
    paths = [app / "themes.json", *(app / "i18n").glob("*.json"), *(app / "templates").glob("*.html")]
    manifest = sha256()
    for path in sorted(paths):
        digest = sha256(path.read_bytes()).hexdigest()
        manifest.update(f"{digest}  {path.relative_to(source).as_posix()}\n".encode())
    if manifest.hexdigest() != PAGE_DIGEST:
        raise SystemExit(f"Templates, themes or languages differ from CashPilot {SERVER['PIN']}")


def replay(args, cases):
    payload = json.dumps([case.request() for case in cases], allow_nan=False).encode()
    with TemporaryDirectory(prefix="pages-http-") as folder:
        work = Path(folder).resolve()
        env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
        reference = subprocess.check_output(
            [sys.executable, "-IB", HERE / "reference.py", work, args.suite],
            stdin=subprocess.DEVNULL,
            cwd=args.source,
            env=env,
            timeout=120,
        )
        candidate = subprocess.check_output(
            [args.candidate, "--resources", args.source / "app"],
            input=payload,
            cwd=work,
            env=env,
            timeout=90,
        )
    return json.loads(reference), json.loads(candidate)


def observed(side, case, reply):
    if not isinstance(reply, list) or len(reply) != 5 or not isinstance(reply[4], str):
        raise ValueError(f"{side} malformed reply")
    media, location, cache = None, None, None
    if case.status == 200:
        media = "text/html; charset=utf-8"
    elif case.status == 403:
        media = "application/json"
    elif case.status == 307:
        location, cache = case.base + "/settings#set-import", "no-store"
    elif case.status == 303:
        location = case.base + "/login"
    else:
        raise ValueError("unknown page expectation")
    expected = [case.status, media, location, cache]
    if type(reply[0]) is not int or reply[:4] != expected:
        raise ValueError(f"{side} expected {expected!r}, got {reply[:4]!r}")

    body = reply[4]
    if case.suite == "dom":
        return PROJECT(side, case, body)
    if case.status == 403:
        error = SERVER["body"](side, case, [case.status, media, body])
        if (
            not isinstance(error, dict)
            or set(error) != {"detail"}
            or not isinstance(error["detail"], str)
            or not error["detail"]
        ):
            raise ValueError(f"{side} expected an owner denial")
    elif body:
        raise ValueError(f"{side} redirect must have an empty body")
    return body


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-pages-replay")
    parser.add_argument("--suite", choices=("exact", "dom", "all"), default="all")
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    verify(args.source)
    cases = SELECT(args.suite)
    if not cases:
        parser.error("no page cases selected")
    reference, candidate = replay(args, cases)
    for side, replies in (("ASGI", reference), ("Tower", candidate)):
        if not isinstance(replies, list) or len(replies) != len(cases):
            raise SystemExit(f"Expected {len(cases)} ordered responses from {side}")

    failed = Counter()
    for i, (case, left, right) in enumerate(zip(cases, reference, candidate, strict=True), 1):
        try:
            SERVER["compare"](observed("ASGI", case, left), observed("Tower", case, right))
        except (TypeError, ValueError) as error:
            failed[case.suite] += 1
            print(f"#{i} {case.suite} {case.role} GET {case.base}{case.path} — {error}", file=sys.stderr)

    # Do not call server-http coverage() here. A matching projection must never
    # give an operation a successful or complete HTML response.
    for suite, label in (
        ("exact", "exact HTTP responses (redirects and denials)"),
        ("dom", "partial DOM checks (no full HTML credit)"),
    ):
        total = sum(case.suite == suite for case in cases)
        if total:
            print(f"pages {label} matched {total - failed[suite]}/{total}")
    return int(bool(failed))


if __name__ == "__main__":
    raise SystemExit(main())
