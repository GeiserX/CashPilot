"""Compare the pinned ASGI income download with the standalone Tower route."""

import argparse
import csv
import io
import json
import runpy
import subprocess
import sys
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
SERVER = runpy.run_path(str(HERE.parent / "server-http/check.py"))
BASE = "/api/earnings/income.csv"
TODAY = "2026-01-15"
SERVICES = {
    "cash": {"category": "bandwidth", "pool": False},
    "pool": {"category": "mining", "pool": True},
    "token": {"category": "depin", "pool": False},
    "points": {"category": "", "pool": False},
}


@dataclass(frozen=True)
class Case:
    name: str
    query: str = ""
    status: int = 200
    role: str | None = "owner"
    rows: int | None = None
    contains: str = ""

    @property
    def path(self):
        return BASE + self.query


def close(platform, date, balance, currency="USD", fx=None, earned=None):
    return {
        "platform": platform,
        "date": date,
        "balance": balance,
        "currency": currency,
        "fx_rate_usd": fx,
        "earned": earned,
    }


def payment(platform, stamp, amount, currency="USD", fx=None, method="", confirmed=True):
    return {
        "platform": platform,
        "detected_at": stamp,
        "amount": amount,
        "currency": currency,
        "fx_rate_usd": fx,
        "confirmed": confirmed,
        "method": method,
    }


def cases():
    yield Case(
        "default",
        rows=10,
        contains="2026-01-15,2025-12-02,earned,cash,USD,2,1,2,USD,1,2,\r\n",
    )
    yield Case(
        "blank",
        "?start=&end=",
        rows=10,
        contains="2025-11-18,2025-11-15,earned,token,TOK,3,,,USD,1,,",
    )
    yield Case("admin", "?currency=bad&cur%72ency=U%53D&unused=1", role="admin", rows=10)
    yield Case(
        "weekend",
        "?start=2025-11-15&end=2025-11-17&currency=EUR",
        rows=6,
        contains="2025-11-15,2025-11-13,accrued,pool,BTC,0.000125,80000,10,EUR,0.9,9,",
    )
    yield Case(
        "escaping",
        "?start=2025-12-01&end=2025-12-01",
        rows=1,
        contains='pool,\'=COIN,8,,,USD,1,,"\'  ＝café,""card""\nline"\r\n',
    )
    yield Case(
        "cash",
        "?format=koinly-cash&currency=EUR",
        rows=3,
        contains="2025-11-17 12:34:56,,,8,TOK,,,1.84,EUR,reward,CashPilot: token payout via transfer,",
    )
    yield Case(
        "accrual",
        "?format=koinly-accrual&start=2025-11-19&end=2026-01-15&currency=EUR",
        rows=4,
        contains='2025-11-30 00:00:00,,,3,USD,,,2.72,EUR,other income,"CashPilot: cash earnings,',
    )
    yield Case("retention", "?format=koinly-accrual", rows=4, contains="5,TOK,,,,,reward,")
    for fmt in ("cashpilot", "koinly-cash", "koinly-accrual"):
        yield Case(f"empty-{fmt}", f"?end=2025-10-31&currency=ZZZ&format={fmt}", rows=0)
    for role in (None, "viewer", "writer", "reader", "fleet"):
        yield Case(role or "anonymous", "?format=bad&role=owner", 403 if role else 401, role)
    for name, query in (
        ("format-first", "format=koinly&start=bad"),
        ("blank-format", "format="),
        ("start-shape", "start=2025-11-15%0A"),
        ("end-shape", "end=+2025-11-15"),
        ("start-date", "start=0000-01-01&end=bad"),
        ("end-date", "end=2025-02-29"),
        ("future-first", "end=2026-01-16&currency=eur"),
        ("blank-currency", "currency="),
        ("currency-first", "currency=usd&start=2025-11-17&end=2025-11-13"),
        ("reversed", "start=2025-11-17&end=2025-11-13"),
        ("unfinished", "format=koinly-accrual&start=2026-01-01"),
        ("expired", "format=koinly-accrual&end=2024-12-31"),
        ("unknown-fiat", "currency=ZZZ"),
    ):
        yield Case(name, "?" + query, 400)
    yield Case("empty-quotes", "?currency=GBP", 502)
    yield Case("late-opening", "?currency=CHF&format=koinly-cash", 502)
    yield Case("invalid-quote", "?currency=JPY&format=koinly-accrual", 502)


def scenarios():
    rows = [
        close("cash", "2025-11-13", 7),
        close("cash", "2025-11-15", 9),
        close("cash", "2025-11-17", 10),
        close("cash", "2025-12-02", 11),
        close("cash", TODAY, 13),
        close("token", "2025-11-14", 8, "TOK", 0.2, 8),
        close("token", "2025-11-15", 2, "TOK", 0.25, 10),
        close("token", "2025-11-18", 5, "TOK", None, 13),
        close("pool", "2025-11-13", 0, "BTC"),
        close("pool", "2025-11-15", 0.000125, "BTC", 80000),
        close("points", "2025-11-13", 7, "GRASS"),
        close("points", "2025-11-15", 10, "GRASS"),
    ]
    stamp = "2025-11-17T12:34:56.789Z"
    payouts = [
        payment("cash", "2025-10-05", 99, confirmed=False),
        payment("token", stamp, 8, "TOK", 0.25, "transfer"),
        payment("cash", stamp, 12.5, method="card"),
        payment("pool", "2025-12-01", 8, "=COIN", method='  ＝café,"card"\nline'),
        payment("cash", "2026-01-16", 40),
    ]
    fx = {
        "EUR": {"2025-11-13": 0, "2025-11-14": 0.9, "2025-11-17": 0.92, "2025-12-01": 0.95},
        "GBP": {},
        "CHF": {"2025-11-17": 0.8},
        "JPY": {"2025-11-14": 100, "2025-11-17": 0},
    }
    yield list(cases()), {"rows": rows, "payouts": payouts, "fx": fx, "fail_audit": False}
    batch = [payment("cash", stamp, i) for i in range(1, 502)]
    yield (
        [
            Case(
                "chunk-tail",
                rows=501,
                contains="payout,cash,USD,501,1,501,USD,1,501,\r\n",
            )
        ],
        {"rows": [], "payouts": batch, "fx": {}, "fail_audit": False},
    )
    yield (
        [Case("audit-failure", status=500)],
        {"rows": [], "payouts": payouts, "fx": {}, "fail_audit": True},
    )


def replay(args, probes, data):
    requests = [{"path": case.path, "role": case.role} for case in probes]
    payload = json.dumps(dict(data, requests=requests, today=TODAY, services=SERVICES), allow_nan=False).encode()

    def run(reference):
        with TemporaryDirectory(prefix="income-http-") as folder:
            work = Path(folder).resolve()
            env = {"HOME": str(work), "TMPDIR": str(work), "TZ": "UTC", "LC_ALL": "C"}
            command = [sys.executable, "-IB", HERE / "reference.py", work] if reference else [args.candidate]
            output = subprocess.check_output(
                command,
                input=payload,
                env=env,
                cwd=args.source if reference else work,
                timeout=90 if reference else 30,
            )
            replies = json.loads(
                output,
                object_pairs_hook=SERVER["unique"],
                parse_constant=SERVER["invalid_number"],
            )
            if not isinstance(replies, list) or len(replies) != len(probes):
                raise SystemExit(f"Expected {len(probes)} ordered responses from {command[0]}")
            return replies

    return run(True), run(False)


def check_reference(case, reply):
    if reply["status"] != case.status or len(reply["audit"]) != int(case.status in (200, 500)):
        raise ValueError(f"expected HTTP {case.status}, got {reply['status']} with audit {reply['audit']}")
    body = reply["body"]
    if case.status == 200:
        if reply["type"] != "text/csv; charset=utf-8" or reply["cache"] != "no-store" or not reply["disposition"]:
            raise ValueError("missing download headers")
        rows = list(csv.reader(io.StringIO(body, newline=""), strict=True))
        if len(rows) != case.rows + 1 or any(len(row) != 12 for row in rows) or not body.endswith("\r\n"):
            raise ValueError(f"expected a header and {case.rows} complete CSV records")
        if case.contains not in body:
            raise ValueError(f"missing CSV fragment {case.contains!r}")
    elif reply["disposition"] is not None or reply["cache"] is not None:
        raise ValueError("unexpected download headers on an error")
    elif case.status == 500:
        if reply["type"] != "text/plain; charset=utf-8" or body != "Internal Server Error":
            raise ValueError("unexpected audit failure response")
    elif reply["type"] != "application/json" or not json.loads(body)["detail"]:
        raise ValueError("missing JSON error detail")


def compare(case, left, right):
    check_reference(case, left)
    # UTF-8 is lossless here. Keep the CSV's line endings, quoting, spacing and order.
    expected = left.pop("body").encode("utf-8")
    actual = right.pop("body").encode("utf-8")
    SERVER["compare"](left, right)
    if expected != actual:
        offset = next(
            (i for i, (a, b) in enumerate(zip(expected, actual, strict=False)) if a != b),
            min(len(expected), len(actual)),
        )
        raise ValueError(
            f"byte {offset}: ASGI {expected[offset : offset + 80]!r}, Tower {actual[offset : offset + 80]!r}"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument(
        "--candidate",
        type=Path,
        default=HERE.parents[1] / "target/debug/cashpilot-income-http-replay",
    )
    args = parser.parse_args()
    args.source = args.source.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    SERVER["verify"](args.source)
    print(f"Checking Python {SERVER['PIN']} against {args.candidate}", flush=True)
    batches = list(scenarios())
    selected = [case for probes, _ in batches for case in probes]
    counts = Counter(case.status for case in selected)
    if counts != {200: 12, 400: 13, 401: 1, 403: 4, 500: 1, 502: 3}:
        raise SystemExit(f"Unexpected income fixture counts {counts}")
    failures = set()
    offset = 0
    for probes, data in batches:
        reference, candidate = replay(args, probes, data)
        for index, (case, left, right) in enumerate(zip(probes, reference, candidate, strict=True), offset):
            try:
                compare(case, left, right)
            except (KeyError, TypeError, ValueError, AttributeError, csv.Error) as exc:
                failures.add(index)
                print(f"FAILED {case.name} GET {case.path} — {exc}", file=sys.stderr)
        offset += len(probes)
    SERVER["coverage"](selected, selected, failures)
    print(f"Matched {len(selected) - len(failures)}/{len(selected)} complete income responses")
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
