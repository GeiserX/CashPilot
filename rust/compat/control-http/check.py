"""Compare isolated control routes with the pinned CashPilot ASGI app."""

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
# Keep the server manifest, numeric semantics and first-difference paths identical.
SERVER = runpy.run_path(str(HERE.parent / "server-http/check.py"))
CASES = runpy.run_path(str(HERE / "cases.py"))
EXTRA = {
    "app/importers/sources.yml": "ba9f330264c0ff300202fea0c68c4eff9ae3c84bc2234324670bc0c22f042a84",
    "app/static/favicon.svg": "2cc64e50a0f15bb6de21c0689c80bbcc21c120333e0737e55bd6c3cc9324ee0b",
    "app/static/js/i18n.js": "a6d401f12bbb53fb06300f4696fad1393957d184550d0f308d276978c5d7aaa2",
    "app/static/js/app.js": "a852e473c4fb39f75ae4b15be378cc3c59a205d5371c5db19072a495d2ccbc6a",
    "app/static/css/style.css": "b0b27d8460960ab6f898805073b7a437ac54d576da56adadae49e37ce87f6d61",
    "app/i18n/es.json": "bd8844c72e5ed531ba4cb4aff58fc568f5e32539d3397fa312804598f6bd9c6e",
    "app/i18n/ar.json": "9d98937ee49b19545d20593bc7ba526d3b927bc3089de342fd1394ed6097f46f",
    "app/i18n/fr.json": "d4a26f102346b848ec5bd8efede519b5cff8be04990bb2a975bd7678cc8baa88",
}
# The product name got a space after this pin. Only these exact messages may
# differ, each on its own request, so any other difference still fails.
RENAMED = {
    "POST /api/claims/sample/check": (
        "CashPilotClub cannot claim this one. Open the provider's page instead.",
        "CashPilot Club cannot claim this one. Open the provider's page instead.",
    ),
    "PUT /api/claims/sample/auto": (
        "CashPilotClub does not claim this for you: the terms of Sample forbid any access other than their own site or app.",
        "CashPilot Club does not claim this for you: the terms of Sample forbid any access other than their own site or app.",
    ),
}
# The pin returned the whole claim on disable. Later 3.x and Rust acknowledge only the new setting.
PINNED_AUTO_OFF = {
    "slug": "sample",
    "name": "Sample",
    "what": "Daily reward",
    "how": "Open the panel",
    "window": "day",
    "hours": None,
    "claim": "dashboard",
    "url": "https://fixture.invalid/",
    "manual": "open",
    "due": True,
    "state": "due",
    "next_window_at": None,
    "amount": None,
    "currency": None,
    "last": None,
    "opened_at": None,
    "auto": {
        "offered": False,
        "reason": "forbidden",
        "enabled": False,
        "paused": None,
        "verdict": "forbidden",
        "clause": None,
        "source": None,
        "checked": None,
        "next_attempt_at": None,
    },
}


def verify(source):
    SERVER["verify"](source)
    for name, digest in EXTRA.items():
        if sha256((source / name).read_bytes()).hexdigest() != digest:
            raise SystemExit(f"{name} differs from CashPilot {SERVER['PIN']}")


def candidate_request(case, source):
    request = case.request()
    if case.path.startswith("/static/"):
        name = case.path.removeprefix("/static/")
        relative = f"app/static/{name}"
        if relative in EXTRA:
            # Only the same pinned, public input bytes as StaticFiles reads.
            # The router selects its own MIME, range, status and body.
            request["fixture"] = {"assets": {name: (source / relative).read_bytes().decode()}}
    elif case.path.startswith("/i18n/"):
        # Send raw catalog inputs, never a pre-rendered reference response.
        path = case.path.partition("?")[0]
        locales = ["en"]
        for locale in ("es", "ar", "fr"):
            if path == f"/i18n/{locale}.js":
                locales.append(locale)
        request["fixture"] = {
            "catalogs": {code: json.loads((source / "app/i18n" / f"{code}.json").read_bytes()) for code in locales}
        }
    return request


def replay(args, cases):
    payload = json.dumps([candidate_request(case, args.source) for case in cases]).encode()
    with TemporaryDirectory(prefix="control-http-") as folder:
        work = Path(folder).resolve()
        env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
        # The ASGI process regenerates only the fixed cases. It never accepts
        # arbitrary request bodies, paths or methods from stdin.
        reference = subprocess.check_output(
            [sys.executable, "-IB", HERE / "reference.py", work, args.suite, args.group or ""],
            stdin=subprocess.DEVNULL,
            cwd=args.source,
            env=env,
            timeout=120,
        )
        # The deployment simulation loads this catalog once per replay process.
        candidate = subprocess.check_output(
            [args.candidate, "--deployment-services", str((args.source / "services").resolve())],
            input=payload,
            cwd=work,
            env=env,
            timeout=90,
        )
    return json.loads(reference), json.loads(candidate)


def renamed(case, body):
    """The pinned answer with the new product name, for the messages in RENAMED alone."""
    old, new = RENAMED.get(f"{case.method} {case.path}", (None, None))
    if old and isinstance(body, dict) and body.get("detail") == old:
        return {**body, "detail": new}
    return body


def compare(case, left, right):
    for side, reply in (("ASGI", left), ("Tower", right)):
        if not isinstance(reply, list) or len(reply) != 3 or not isinstance(reply[2], str):
            raise ValueError(f"{side} malformed reply")
        if reply[0] != case.status:
            raise ValueError(f"{side} expected HTTP {case.status}, got {reply[0]} {reply[2][:140]}")
    if case.group != "assets":
        expected = SERVER["body"]("ASGI", case, left)
        if (
            case.group == "claims"
            and case.role == "owner"
            and case.method == "PUT"
            and case.path == "/api/claims/sample/auto"
            and case.status == 200
            and case.request()["body"] == '{"enabled":false}'
        ):
            SERVER["compare"](PINNED_AUTO_OFF, expected)
            expected = {"slug": "sample", "auto": {"enabled": False}}
        SERVER["compare"](renamed(case, expected), SERVER["body"]("Tower", case, right))
        return
    if not left[1] or left[1] != right[1]:
        raise ValueError(f"Content-Type ASGI {left[1]!r}, Tower {right[1]!r}")
    if case.method == "HEAD" and left[2]:
        raise ValueError("ASGI returned a HEAD body")
    if case.method == "GET" and case.status == 200 and not left[2]:
        raise ValueError("empty reference asset")
    if left[2] != right[2]:
        offset = next(
            (i for i, (a, b) in enumerate(zip(left[2], right[2], strict=False)) if a != b),
            min(len(left[2]), len(right[2])),
        )
        raise ValueError(f"asset differs at character {offset} (lengths {len(left[2])}, {len(right[2])})")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-control-replay")
    parser.add_argument("--suite", choices=("ready", "incomplete", "all"), default="ready")
    parser.add_argument("--group", choices=sorted(CASES["GROUPS"]))
    args = parser.parse_args()
    cases = CASES["select"](args.suite, args.group)
    if not cases:
        parser.error("no cases for this suite and group")
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    verify(args.source)
    reference, candidate = replay(args, cases)
    for side, replies in (("ASGI", reference), ("Tower", candidate)):
        if not isinstance(replies, list) or len(replies) != len(cases):
            raise SystemExit(f"Expected {len(cases)} ordered responses from {side}")
    failures = set()
    failed = Counter()
    for i, (case, left, right) in enumerate(zip(cases, reference, candidate, strict=True), 1):
        try:
            compare(case, left, right)
        except (TypeError, ValueError) as error:
            failures.add(i - 1)
            failed[case.group] += 1
            print(f"#{i} {case.group} {case.role or 'anonymous'} {case.method} {case.path} — {error}", file=sys.stderr)
    SERVER["coverage"](cases, CASES["select"]("all", None), failures)
    for group, total in Counter(case.group for case in cases).items():
        subset = [case for case in cases if case.group == group]
        success = sum(case.status == 200 for case in subset)
        validation = sum(case.status == 422 for case in subset)
        print(f"{group} matched {total - failed[group]}/{total} (expected {success} HTTP 200, {validation} HTTP 422)")
    print(f"{args.suite} matched {len(cases) - failed.total()}/{len(cases)} complete responses")
    return int(bool(failed))


if __name__ == "__main__":
    raise SystemExit(main())
