"""Compare a stateful payout sequence on pinned ASGI and candidate Tower handlers."""

import argparse
import json
import runpy
import subprocess
import sys
from decimal import Decimal
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
SERVER = runpy.run_path(str(HERE.parent / "server-http/check.py"))
PIN = "c6eef498f8992372a1fd7d544fd7b52e05a6845d"
NOW = "2024-03-01T19:05:47Z"
STAMP = "2024-03-01 19:05:47"
BASE = "/api/earnings/payouts"
PROGRESS = "/api/services/demo/payout-progress"
# The product name got a space after this pin. Only these exact messages may
# differ, each in its own step, so any other difference still fails.
RENAMED = {
    "conflict": (
        "CashPilotClub detected a cash-out for this service that is waiting in the alerts. Confirm or reject it first, so the same cash-out is not counted twice.",
        "CashPilot Club detected a cash-out for this service that is waiting in the alerts. Confirm or reject it first, so the same cash-out is not counted twice.",
    ),
    "unit-required": (
        "Say which currency this earlier cash-out was paid in. CashPilotClub assumes NEW only for a cash-out dated today.",
        "Say which currency this earlier cash-out was paid in. CashPilot Club assumes NEW only for a cash-out dated today.",
    ),
}


def step(name, method, path, status=200, *, role="writer", body=None):
    content = "" if body is None else json.dumps(body, allow_nan=False)
    return name, status, {"method": method, "path": path, "role": role, "body": content}


def sequence():
    manual = {"platform": "demo", "amount": 4}
    earlier = {"platform": "points", "amount": "1.5", "date": "2024-02-29"}
    yield step("anonymous", "GET", BASE + "?role=owner", 401, role=None)
    yield step("reader", "GET", BASE, 403, role="reader")
    yield step("fleet", "GET", PROGRESS, 403, role="fleet")
    yield step("viewer-add", "POST", BASE, 403, role="viewer", body=manual)
    yield step("viewer-confirm", "POST", BASE + "/1/confirm", 403, role="viewer")
    yield step("viewer-reject", "POST", BASE + "/2/reject", 403, role="viewer")
    yield step("viewer-delete", "DELETE", BASE + "/3", 403, role="viewer")
    yield step("bad-id", "POST", BASE + "/bad/confirm", 422, role=None)
    yield step("zero", "POST", BASE, 422, body=dict(manual, amount=0))
    yield step("future", "POST", BASE, 422, body=dict(manual, date="2024-03-02"))
    yield step("unknown", "POST", BASE, 404, body=dict(manual, platform="missing"))
    yield step("unknown-progress", "GET", "/api/services/missing/payout-progress", 404)
    yield step("conflict", "POST", BASE, 409, body=manual)
    yield step("pending-delete", "DELETE", BASE + "/1", 404)
    yield step("unchanged", "GET", BASE, role="viewer")
    yield step("before", "GET", PROGRESS, role="viewer")

    yield step("reject", "POST", BASE + "/2/reject", role="owner")
    yield step("reject-again", "POST", BASE + "/2/reject", 404)
    yield step("confirm-rejected", "POST", BASE + "/2/confirm", 404)
    yield step("rejected", "GET", BASE + "?platform=points")
    yield step("unit-required", "POST", BASE, 400, body=earlier)
    yield step("past", "POST", BASE, body=dict(earlier, currency=" old ", method="  card  "))
    yield step("today", "POST", BASE, body=dict(earlier, date="2024-03-01"))
    yield step("manual-dates", "GET", BASE + "?platform=demo&platform=points")
    yield step("separate-units", "GET", "/api/services/points/payout-progress")

    yield step("confirm", "POST", BASE + "/1/confirm?method=ignored&method=+Cash%2BCard+")
    yield step("confirm-again", "POST", BASE + "/1/confirm?method=changed", 404)
    yield step("reject-confirmed", "POST", BASE + "/1/reject", 404)
    yield step("confirmed", "GET", BASE + "?platform=demo")
    yield step("after", "GET", PROGRESS, role="viewer")
    yield step("delete", "DELETE", BASE + "/1")
    yield step("delete-again", "DELETE", BASE + "/1", 404)
    yield step("reverted", "GET", PROGRESS)
    yield step("implicit-date", "POST", BASE, body=manual)
    yield step("all", "GET", BASE + "?platform=", role="viewer")
    yield step("delete-manual", "DELETE", BASE + "/6")
    yield step("final", "GET", BASE)


def verify(source):
    def git(*args):
        return subprocess.check_output(
            ["git", "--no-optional-locks", "-C", source, *args], text=True, timeout=30
        ).strip()

    if git("rev-parse", "HEAD") != PIN or git("rev-parse", "--show-prefix"):
        raise SystemExit(f"Expected checkout root at {PIN} in {source}")
    git("diff", "--no-ext-diff", "--quiet", "HEAD", "--", "app", "pyproject.toml", "uv.lock")
    if git("ls-files", "--others", "--exclude-standard", "--", "app"):
        raise SystemExit(f"Unexpected untracked app files under {source}")


def replay(source, candidate, steps):
    payload = json.dumps(
        {"now": NOW, "fiat": {"USD": 1, "EUR": 0.8}, "crypto_usd": {"NEW": 0.25}, "requests": [s[2] for s in steps]},
        allow_nan=False,
    ).encode()

    def run(command, cwd, work, timeout):
        env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
        output = subprocess.check_output(command, env=env, input=payload, cwd=cwd, timeout=timeout)
        replies = json.loads(output)
        if not isinstance(replies, list) or len(replies) != len(steps):
            raise AssertionError(f"Expected {len(steps)} replies from {command[0]}")
        return replies

    with TemporaryDirectory(prefix="payout-asgi-") as folder:
        work = Path(folder).resolve()
        reference = run([sys.executable, "-IB", HERE / "reference.py", work], source, work, 90)
    with TemporaryDirectory(prefix="payout-tower-") as folder:
        work = Path(folder).resolve()
        return reference, run([candidate], work, work, 30)


def fixture_facts(name, body):
    # Independent checks on the reference catch a lost memory database or an unfrozen clock.
    if name in {"before", "after", "reverted"}:
        facts = (
            body["confirmed_payout_count"],
            body["lifetime_earned"],
            body["min_amount"],
            body["projection"]["days"],
        )
        return facts == ((2, 13, 10, 7) if name == "after" else (1, 5, 20, 17))
    if name == "unchanged":
        return [row["id"] for row in body["confirmed"]] == [3] and [
            (row["id"], row["currency"]) for row in body["probable"]
        ] == [(2, "NEW"), (1, "EUR")]
    if name == "rejected":
        return body == {"confirmed": [], "probable": []}
    if name == "manual-dates":
        today, past = body["confirmed"]
        return (
            today["detected_at"] == "2024-03-01 12:00:00"
            and past["detected_at"] == "2024-02-29 12:00:00"
            and today["confirmed_at"] == past["confirmed_at"] == STAMP
            and today["fx_rate_usd"] == Decimal("0.25")
            and past["fx_rate_usd"] is None
            and past["method"] == "card"
        )
    if name == "separate-units":
        return body["lifetime_earned"] is None and body["confirmed_payout_count"] == 2 and not body["comparable"]
    if name == "confirmed":
        row = body["confirmed"][0]
        return (
            not body["probable"]
            and row["id"] == 1
            and row["detected_at"] == "2024-02-28 09:08:07"
            and row["confirmed_at"] == STAMP
            and row["method"] == " Cash+Card "
            and row["fx_rate_usd"] == Decimal("1.1")
        )
    if name in {"all", "final"}:
        rows = body["confirmed"]
        if name == "all" and (rows[0]["detected_at"] != STAMP or rows[0]["fx_rate_usd"] != Decimal("1.25")):
            return False
        return not body["probable"] and [row["id"] for row in rows] == ([6, 5, 4, 3] if name == "all" else [5, 4, 3])
    return True


def unique(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("Duplicate JSON field")
    return obj


def invalid_number(token):
    raise ValueError(f"Invalid JSON number {token}")


def typed(value):
    if isinstance(value, dict):
        return {key: typed(item) for key, item in value.items()}
    if isinstance(value, list):
        return [typed(item) for item in value]
    return type(value), value  # Keep JSON true distinct from the integer confirmed flag.


def decode(reply, status):
    if not isinstance(reply, list) or len(reply) != 3:
        raise ValueError("Malformed payout response")
    code, content_type, body = reply
    if type(code) is not int or (code, content_type) != (status, "application/json"):
        raise ValueError(f"Expected HTTP {status} application/json")
    return json.loads(
        body, parse_int=Decimal, parse_float=Decimal, parse_constant=invalid_number, object_pairs_hook=unique
    )


def renamed(name, body):
    """The pinned answer with the new product name, for the messages in RENAMED alone."""
    old, new = RENAMED.get(name, (None, None))
    if old and isinstance(body, dict) and body.get("detail") == old:
        return {**body, "detail": new}
    return body


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="trusted pinned server checkout")
    parser.add_argument("--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-payout-http-replay")
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    verify(source)
    steps = list(sequence())
    if len(steps) != 37 or len({name for name, _, _ in steps}) != len(steps):
        raise SystemExit("Expected 37 uniquely named payout requests")
    print(f"Checking Python {PIN} against {candidate} at {NOW}", flush=True)
    reference, actual = replay(source, candidate, steps)
    cases = []
    failures = set()
    for index, ((name, status, request), asgi, tower) in enumerate(zip(steps, reference, actual, strict=True)):
        cases.append(SERVER["Case"](name, request["path"], status=status, method=request["method"]))
        label = f"{name} {request['method']} {request['path']}"
        try:
            expected = decode(asgi, status)
            if not fixture_facts(name, expected):
                raise ValueError("Unexpected ASGI fixture state")
            if typed(renamed(name, expected)) != typed(decode(tower, status)):
                raise ValueError("JSON bodies differ")
        except (ValueError, TypeError, KeyError, IndexError) as exc:
            failures.add(index)
            print(f"FAILED {label} ({exc})\nASGI {asgi}\nTower {tower}", file=sys.stderr)
    SERVER["coverage"](cases, cases, failures)
    if failures:
        raise SystemExit(f"{len(failures)} of {len(steps)} payout requests failed")
    print(f"Matched all {len(steps)} payout requests across six operations.")


if __name__ == "__main__":
    main()
