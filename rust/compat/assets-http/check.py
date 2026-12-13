"""Compare the pinned ASGI and Tower asset responses, including binary bodies."""

import argparse
import gzip
import json
import os
import runpy
import subprocess
import sys
import zlib
from collections import Counter
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
SERVER = runpy.run_path(str(HERE.parent / "server-http/check.py"))
CASES = runpy.run_path(str(HERE / "cases.py"))


def stage(work):
    # Only the fixed local fixture names below can reach the filesystem.
    for name, body in CASES["FILES"].items():
        path = work / "static" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(body.encode() if isinstance(body, str) else bytes(body))
        os.utime(path, (1445412480, 1445412480))
    (work / "i18n").mkdir()
    for locale, catalog in CASES["CATALOGS"].items():
        (work / "i18n" / f"{locale}.json").write_text(json.dumps(catalog), encoding="utf-8")
    return CASES["assets_at"](work)


def replay(args):
    with TemporaryDirectory(prefix="assets-http-") as folder:
        work = Path(folder).resolve()
        assets = stage(work)
        recorded = list(CASES["recorded"](assets))
        cases = [case for case in recorded if not args.group or case.group == args.group]
        if not cases:
            raise SystemExit("No asset cases selected")
        payload = json.dumps([case.request(assets) for case in cases], allow_nan=False).encode()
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
    return recorded, cases, json.loads(reference), json.loads(candidate)


def unpack(side, case, reply):
    if not isinstance(reply, list) or len(reply) != 4:
        raise ValueError(f"{side} malformed response")
    status, media, body, headers = reply
    if type(status) is not int or status != case.status or media != case.media:
        raise ValueError(f"{side} expected HTTP {case.status} {case.media!r}, got HTTP {status} {media!r}")
    if not isinstance(body, list) or any(type(value) is not int or not 0 <= value <= 255 for value in body):
        raise ValueError(f"{side} invalid response bytes")
    if not isinstance(headers, dict) or not all(isinstance(v, str) for v in headers.values()):
        raise ValueError(f"{side} malformed response headers")
    raw = bytes(body)
    if case.method == "HEAD" or status in (304, 416):
        if raw:
            raise ValueError(f"{side} unexpected body of {len(raw)} bytes")
    elif not raw:
        raise ValueError(f"{side} empty body")
    if headers.get("content-encoding") != ("gzip" if case.compressed else None):
        raise ValueError(f"{side} unexpected Content-Encoding")
    if case.compressed:
        # gzip streams can differ by timestamp and compressor implementation.
        if headers.pop("content-length", None) != str(len(raw)):
            raise ValueError(f"{side} wrong compressed length")
        raw = gzip.decompress(raw)
        if not raw:
            raise ValueError(f"{side} empty gzip payload")
    # An empty Tower body may carry a framework-generated zero length.
    elif status == 304 and headers.pop("content-length", "0") != "0":
        raise ValueError(f"{side} unexpected 304 length")
    return headers, raw


def compare(case, left, right):
    expected_headers, expected = unpack("ASGI", case, left)
    actual_headers, actual = unpack("Tower", case, right)
    SERVER["compare"](expected_headers, actual_headers, "headers")
    if expected != actual:
        offset = next(
            (i for i, (a, b) in enumerate(zip(expected, actual, strict=False)) if a != b),
            min(len(expected), len(actual)),
        )
        raise ValueError(f"body differs at byte {offset} (lengths {len(expected)}, {len(actual)})")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-assets-replay")
    parser.add_argument("--group", choices=("static", "i18n", "disabled-docs"))
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    SERVER["verify"](args.source)

    recorded, cases, reference, candidate = replay(args)
    for side, replies in (("ASGI", reference), ("Tower", candidate)):
        if not isinstance(replies, list) or len(replies) != len(cases):
            raise SystemExit(f"Expected {len(cases)} ordered responses from {side}")
    failures = set()
    failed = Counter()
    for index, (case, left, right) in enumerate(zip(cases, reference, candidate, strict=True)):
        try:
            compare(case, left, right)
        except (TypeError, ValueError, OSError, EOFError, zlib.error) as error:
            failures.add(index)
            failed[case.group] += 1
            print(
                f"#{index + 1} {case.group} {case.role or 'anonymous'} {case.method} {case.path} — {error}",
                file=sys.stderr,
            )
    SERVER["coverage"](cases, recorded, failures)
    for group, count in Counter(case.group for case in cases).items():
        print(f"{group} matched {count - failed[group]}/{count}")
    print(f"assets matched {len(cases) - len(failures)}/{len(cases)} complete responses")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
