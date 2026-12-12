"""Compare pinned FastAPI notification responses with the offline Axum replay binary."""

import argparse
import json
import runpy
import subprocess
import sys
from datetime import UTC, datetime, timedelta
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
SERVER = runpy.run_path(str(HERE.parent / "server-http/check.py"))
PIN = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
NOW = datetime(2024, 3, 1, 1, 30, tzinfo=UTC)  # Friday, inside Thursday's overnight window.
SETTINGS = "/api/notifications"
BELL = "/api/collector-alerts"


def alert(kind, subject, message, *, category=None, age=0):
    return dict(
        kind=kind,
        subject=subject,
        message=message,
        category=category,
        created_at=(NOW - timedelta(seconds=age)).strftime("%Y-%m-%d %H:%M:%S"),
    )


def get(path, *, role="owner", status=200, **facts):
    return dict(method="GET", path=path, role=role, body=""), status, facts


def put(value, *, role="owner", status=200, **facts):
    return dict(method="PUT", path=SETTINGS, role=role, body=json.dumps(value)), status, facts


def scenario(*steps, age=1500, succeeded=None, alerts=()):
    return dict(
        now=NOW.isoformat(),
        interval=10,
        age=age,
        succeeded=succeeded,
        alerts=alerts,
        requests=[probe for probe, _, _ in steps],
    ), [(status, facts) for _, status, facts in steps]


def fixtures():
    defaults = dict(quiet_now=True, timezone="UTC", channels=[], settings={"kinds": {"payouts": {"badge": True}}})
    yield (
        "fresh",
        scenario(
            get(SETTINGS, **defaults),
            get(BELL, collected=False, alerts=[], badge_off=[], last_run_age_seconds=1500, collection_stale=False),
            get(SETTINGS, role="viewer", status=403),
            put({}, role="viewer", status=403),
        ),
    )
    yield (
        "checked-empty",
        scenario(
            get(BELL, collected=True, alerts=[], collection_stale=False, last_run_age_seconds=1500),
            succeeded=True,
        ),
    )

    payouts = {"badge": False, "push": False}
    update = {
        "kinds": {"payouts": payouts},
        "quiet": {"days": [6, 4, 6], "let_through": "urgent"},
        "unknown": "ignored",
    }
    saved = dict(quiet_now=False, settings={"kinds": {"payouts": payouts}, "quiet": {"days": [4, 6]}})
    yield (
        "replace",
        scenario(
            put(update, **saved),
            get(SETTINGS, **saved),
            get(
                BELL,
                role="viewer",
                collected=True,
                badge_off=["payout"],
                alerts=[{"kind": "payout", "platform": "demo", "error": "review"}],
            ),
            put(None, status=400, detail="settings must be an object"),
            put({"kinds": {"payouts": {"push": 1}}}, status=400, detail="kinds.payouts.push must be true or false"),
            put({"quiet": {"from": "9:00"}}, status=400, detail="quiet.from must be HH:MM"),
            put({"quiet": {"days": [True]}}, status=400, detail="quiet.days must be a list of weekday numbers"),
            get(SETTINGS, **saved),
            get(BELL, badge_off=["payout"]),
            put({}, **defaults),
            get(SETTINGS, **defaults),
            get(BELL, badge_off=[]),
            alerts=[alert("payout", "demo", "review")],
        ),
    )

    yield (
        "restored",
        scenario(
            get(BELL, collected=True, collection_stale=True, last_run_age_seconds=1501),
            get(BELL, role="viewer", collected=True, collection_stale=True, last_run_age_seconds=1501),
            age=1501,
            succeeded=False,
            alerts=[
                alert("activity_mail", "box:expired", "old", age=86401),
                alert("activity_lan", "box:demo", "at cutoff", age=86400),
                alert("collector", "demo", "superseded", age=20),
                alert("payout", "demo", "review", age=10),
                alert("collector", "demo", "ñ" * 201, category="auth"),
                alert("stall", "demo@1", "first"),
                alert("stall", "demo@2", "second"),
            ],
        ),
    )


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


def replay(args, case):
    payload = json.dumps(case, allow_nan=False).encode()
    with TemporaryDirectory(prefix="notifications-http-") as folder:
        work = Path(folder).resolve()
        reference_dir = work / "asgi"
        env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
        subprocess.run(
            [sys.executable, "-IB", HERE / "reference.py", reference_dir],
            input=payload,
            env=env,
            cwd=args.source,
            timeout=90,
            check=True,
        )
        reference = json.loads((reference_dir / "responses.json").read_text(encoding="utf-8"))
        candidate = subprocess.check_output([args.candidate], input=payload, env=env, cwd=work, timeout=30)
        return reference, json.loads(candidate)


def unique_object(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("Duplicate response key")
    return result


def unexpected_number(raw):
    # These routes have only integral numeric fields.
    raise ValueError(f"Unexpected JSON number {raw}")


def decode(raw):
    return json.loads(
        raw, object_pairs_hook=unique_object, parse_float=unexpected_number, parse_constant=unexpected_number
    )


def same_json(left, right):
    # Keep booleans distinct from integers even inside arrays.
    return json.dumps(left, sort_keys=True) == json.dumps(right, sort_keys=True)


def matches(value, facts):
    if isinstance(facts, dict):
        return isinstance(value, dict) and all(k in value and matches(value[k], v) for k, v in facts.items())
    return same_json(value, facts)


def check_reference(name, probe, body, facts):
    if not matches(body, facts):
        return False
    if name == "restored":
        rows = body["alerts"]
        kinds = ["stall", "stall", "collector", "payout", "collector"]
        if probe["role"] == "owner":
            kinds.append("activity_lan")
        return (
            [row["kind"] for row in rows] == kinds
            and rows[0]["focus_id"] != rows[1]["focus_id"]
            and rows[2]["error"] == "ñ" * 200 + "..."
            and rows[2]["category"] == "auth"
            and rows[4]["platform"] == "collection"
        )
    return True


def compare(name, probe, status, facts, expected, actual):
    for reply in (expected, actual):
        if not isinstance(reply, list) or len(reply) != 3 or not same_json(reply[:2], [status, "application/json"]):
            return False
    body = decode(expected[2])
    return check_reference(name, probe, body, facts) and same_json(body, decode(actual[2]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="trusted pinned server checkout")
    parser.add_argument(
        "--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-notifications-http-replay"
    )
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    verify(args.source)
    print(f"Checking Python {PIN} against {args.candidate}", flush=True)
    cases = []
    failures = set()
    expected_cases = {"fresh": 4, "checked-empty": 1, "replace": 12, "restored": 2}
    for name, (case, checks) in fixtures():
        if expected_cases.pop(name, None) != len(checks):
            raise SystemExit(f"Unexpected notification scenario or request count for {name}")
        reference, candidate = replay(args, case)
        for side, replies in (("ASGI", reference), ("Tower", candidate)):
            if not isinstance(replies, list) or len(replies) != len(checks):
                raise SystemExit(f"{name} expected {len(checks)} ordered responses from {side}")
        steps = zip(case["requests"], checks, reference, candidate, strict=True)
        for index, (probe, (status, facts), expected, actual) in enumerate(steps, start=1):
            cases.append(SERVER["Case"](name, probe["path"], status=status, method=probe["method"]))
            label = f"{name} #{index} {probe['role']} {probe['method']} {probe['path']}"
            try:
                matched = compare(name, probe, status, facts, expected, actual)
            except (ValueError, TypeError, KeyError, IndexError) as exc:
                print(f"{label} invalid reply: {exc}", file=sys.stderr)
                matched = False
            if not matched:
                failures.add(len(cases) - 1)
                print(
                    f"FAILED {label} (expected {status}, facts {facts})\nASGI {expected}\nTower {actual}",
                    file=sys.stderr,
                )
            else:
                print(f"Matched {label} ({status})")
    if expected_cases:
        raise SystemExit(f"Missing notification scenarios: {sorted(expected_cases)}")
    SERVER["coverage"](cases, cases, failures)
    if failures:
        raise SystemExit(f"{len(failures)} of {len(cases)} notification requests failed")
    print(f"Matched all {len(cases)} notification requests.")


if __name__ == "__main__":
    main()
