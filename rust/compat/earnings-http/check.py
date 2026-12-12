"""Compare pinned FastAPI earnings responses with the offline Axum replay binary."""

import argparse
import json
import runpy
import subprocess
import sys
from datetime import UTC, date, datetime
from decimal import Decimal
from itertools import groupby
from operator import itemgetter
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
SERVER = runpy.run_path(str(HERE.parent / "server-http/check.py"))
PIN = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
NOW = datetime(2024, 3, 1, 0, 0, 1, tzinfo=UTC)
TODAY = (NOW.date() - date(1970, 1, 1)).days
BASE = "/api/earnings/"
ROUTES = {"summary": 200, "daily": 200, "breakdown": 200, "history": 200}


def close(platform, offset, balance, currency="USD", fx=None, *, source="server", earned=None):
    return dict(
        platform=platform,
        source=source,
        day=TODAY + offset,
        balance=balance,
        currency=currency,
        fx_rate_usd=fx,
        earned=earned,
    )


def payment(amount, currency="USD", fx=None, *, confirmed=True):
    return dict(amount=amount, currency=currency, fx_rate_usd=fx, confirmed=confirmed)


def fixture(rows, *, active=0, payouts=(), services=None, extra=None):
    requests = {BASE + path: status for path, status in (ROUTES | (extra or {})).items()}
    return requests, dict(
        now=int(NOW.timestamp()),
        requests=list(requests),
        rows=rows,
        active_services=active,
        payouts=payouts,
        services=services or {},
        crypto_usd={"TOK": 0.25},
        fiat={"EUR": 0.8},
    )


def fixtures():
    yield "unavailable", fixture([], active=None, payouts=None)
    yield "measured-zero", fixture([close("zero", -1, 0)])
    yield (
        "pricing",
        fixture(
            [
                close("cash", -2, 0),
                close("cash", -1, 2),
                close("cash", 0, 3),
                close("token", -1, 10, "TOK", 2),
                close("token", 0, 14, "TOK", 0.5),
                close("stored", 0, 10, "OLD", 0.25),
                close("fiat", 0, 8, "EUR"),
                close("z-missing", 0, 21, "ZZZ", -1),
                close("a-missing", 0, 22, "AAA"),
                close("points", 0, 400, "GRASS"),
                close("tiny", -1, 0.01598128, "BTC", 100),
                close("tiny", 0, 0.01599128, "BTC", 100),
            ],
            active=2,
            payouts=[payment(5), payment(2, "TOK", 0.5), payment(1, "TOK"), payment(99, confirmed=False)],
            services={
                "cash": {
                    "name": "Cash",
                    "signup_bonus": "8",
                    "cashout": {
                        "currency": "TOK",
                        "min_amount": 10,
                        "min_exclusive": True,
                        "method": "api",
                        "dashboard_url": "https://example.invalid/desk?a=1&b=2",
                        "notes": "Weekly",
                    },
                },
                "token": {"name": "Token", "signup_bonus": "4", "cashout": {"min_amount": 14, "min_exclusive": True}},
                "stored": {"name": "Stored", "signup_bonus": "2", "cashout": {"currency": "USD", "min_amount": 1}},
                "fiat": {"name": "Fiat", "signup_bonus": "bad", "cashout": {"min_amount": 0}},
            },
            extra={"daily?days=2": 200},
        ),
    )
    yield (
        "sources",
        fixture(
            [
                close("multi", -1, 12),
                close("multi", 0, 1),
                close("multi", -1, 3, source="desktop"),
                close("multi", 0, 6, source="desktop"),
                close("node", -1, 8, earned=8),
                close("node", 0, 2, earned=10),
                close("gap", -2, 10, "OLD", 1),
                close("gap", -1, 20, "OLD"),
                close("gap", 0, 30, "OLD", 1),
                close("switch", -1, 50),
                close("switch", 0, 70, "TOK", 1),
            ],
            extra={"history?period=all": 200, "daily?days=1": 200},
        ),
    )
    yield (
        "windows",
        fixture(
            [close("z", 0, 1)] + [close("a", -day, day + 2) for day in (0, 7, 8, 30, 31, 365, 366)],
            extra={
                "history?period=week": 200,
                "history?period=month": 200,
                "history?period=year": 200,
                "history?period=all": 200,
                "history?period=bad&period=%77eek": 200,
                "history?period=Week": 400,
                "history?period=": 400,
                "daily?days=365": 200,
                "daily?other=3": 200,
                "daily?days=wrong&%64ays=%2B2.0": 200,
                "daily?days=0": 400,
                "daily?days=-1": 400,
                "daily?days=366": 400,
                "daily?days=1000000000000000000000": 400,
                "daily?days=": 422,
                "daily?days=2.5": 422,
                "daily?days=1&days=bad%20value": 422,
            },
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
    with TemporaryDirectory(prefix="earnings-http-") as folder:
        work = Path(folder).resolve()
        env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
        subprocess.run(
            [sys.executable, "-IB", HERE / "reference.py", work],
            input=payload,
            env=env,
            cwd=args.source,
            timeout=90,
            check=True,
        )
        reference = json.loads((work / "responses.json").read_text(encoding="utf-8"))
        candidate = subprocess.check_output([args.candidate], input=payload, env=env, cwd=work, timeout=30)
        return reference, json.loads(candidate)


def typed(value):
    # Python equates True and 1. Tag scalar types while treating JSON 0 and 0.0 as the same number.
    if isinstance(value, dict):
        return {key: typed(item) for key, item in value.items()}
    if isinstance(value, list):
        return [typed(item) for item in value]
    return type(value), value


def ties(rows, key, secondary):
    # Preserve every group in its original position, including repeated rows.
    return [row for _, group in groupby(rows, key) for row in sorted(group, key=secondary)]


def check_fixture(name, path, body):
    # Guard against an empty or misdated fixture passing on both implementations.
    route = path.removeprefix(BASE)
    if route == "summary":
        facts = {
            "unavailable": dict(
                has_readings=False, latest_reading=None, active_services=None, paid_out=None, earned_all_time=None
            ),
            "measured-zero": dict(
                has_readings=True, latest_reading="2024-02-29", active_services=0, paid_out=0, earned_all_time=0
            ),
            "pricing": dict(
                active_services=2, unpriced_platforms=["a-missing", "z-missing"], unpriced_payouts=1, paid_out=6
            ),
            "sources": dict(today=5, month=5, total=106.5, total_adjusted=55.5),
        }.get(name, {})
        if any(body[field] != value for field, value in facts.items()):
            raise AssertionError(f"{name} unexpected ASGI summary {body}")
    if route == "daily" and (len(body) != 7 or [row["date"] for row in body[-2:]] != ["Feb 29", "Mar 01"]):
        raise AssertionError(f"{name} unexpected UTC window {body}")
    if (
        name == "sources"
        and route.startswith("history")
        and (len(body) != 11 or any(set(row) != {"date", "platform", "balance", "currency"} for row in body))
    ):
        raise AssertionError(f"Unexpected multi-source history {body}")
    if (
        name == "sources"
        and route == "breakdown"
        and sorted(row["delta"] for row in body if row["platform"] == "multi") != [-11, -6, -2, 3]
    ):
        raise AssertionError(f"Unexpected previous-date join {body}")
    if name == "windows":
        counts = {
            "history": 3,
            "history?period=month": 5,
            "history?period=year": 7,
            "history?period=all": 8,
            "daily?days=365": 365,
        }
        if route in counts and len(body) != counts[route]:
            raise AssertionError(f"Unexpected window for {route}, got {len(body)} rows")


def compare(name, path, status, reference, candidate, strict):
    label = f"{name} GET {path}"
    for source, reply in (("ASGI", reference), ("Tower", candidate)):
        if not isinstance(reply, list) or len(reply) != 3:
            raise ValueError(f"{source} malformed response")
        code, content_type, _ = reply
        if type(code) is not int or (code, content_type) != (status, "application/json"):
            raise AssertionError(
                f"{label} expected {status} JSON, got {source} {code} {content_type} {source_body(reference, candidate)}"
            )
    expected, actual = [
        json.loads(
            reply[2],
            parse_float=Decimal,
            parse_int=Decimal,
            object_pairs_hook=SERVER["unique"],
            parse_constant=SERVER["invalid_number"],
        )
        for reply in (reference, candidate)
    ]
    check_fixture(name, path, expected)
    if typed(expected) == typed(actual):
        print(f"Matched {label} ({status})")
        return False

    # SQLite has no tie-breaker for same-day closes of one platform or for
    # previous rows joined to one latest balance. Surface even these differences.
    if name == "sources" and not strict:
        route = path.split("?")[0]
        keys = {
            BASE + "history": (itemgetter("date", "platform"), itemgetter("balance")),
            BASE + "breakdown": (itemgetter("balance", "platform"), itemgetter("delta")),
        }
        if route in keys and typed(ties(expected, *keys[route])) == typed(ties(actual, *keys[route])):
            print(f"SQL tie order differs for {label}\n{source_body(reference, candidate)}")
            return True
    raise AssertionError(f"{label}\n{source_body(reference, candidate)}")


def source_body(reference, candidate):
    return f"ASGI {reference[2]}\nTower {candidate[2]}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path, help="trusted pinned server checkout")
    parser.add_argument(
        "--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-earnings-http-replay"
    )
    parser.add_argument("--strict-order", action="store_true", help="fail even on unordered SQL ties")
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    verify(args.source)
    print(f"Checking Python {PIN} against {args.candidate}", flush=True)
    cases = []
    failures = set()
    reordered = set()
    counts = {"unavailable": 4, "measured-zero": 4, "pricing": 5, "sources": 6, "windows": 21}
    for name, (requests, case) in fixtures():
        if counts.pop(name, None) != len(requests):
            raise SystemExit(f"Unexpected earnings scenario or request count for {name}")
        reference, candidate = replay(args, case)
        for side, replies in (("ASGI", reference), ("Tower", candidate)):
            if not isinstance(replies, list) or len(replies) != len(requests):
                raise SystemExit(f"{name} expected {len(requests)} ordered responses from {side}")
        for (path, status), expected, actual in zip(requests.items(), reference, candidate, strict=True):
            index = len(cases)
            cases.append(SERVER["Case"](name, path, status=status))
            try:
                if compare(name, path, status, expected, actual, args.strict_order):
                    reordered.add(index)
            except (AssertionError, KeyError, TypeError, ValueError, IndexError) as exc:
                failures.add(index)
                print(f"FAILED {name} GET {path}: {exc}", file=sys.stderr)
    if counts:
        raise SystemExit(f"Missing earnings scenarios: {sorted(counts)}")
    # Tolerated SQL ties still differ from the reference's exact array order.
    SERVER["coverage"](cases, cases, failures | reordered)
    total = len(cases)
    if failures:
        raise SystemExit(f"{len(failures)} of {total} earnings requests failed")
    print(
        f"{total} GETs checked, {total - len(reordered)} exact JSON matches, {len(reordered)} SQL tie order differences."
    )


if __name__ == "__main__":
    main()
