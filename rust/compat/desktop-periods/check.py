"""Compare synthetic Desktop earnings periods with pinned Go #553 offline."""

import argparse
import json
import os
import subprocess
from datetime import date, timedelta
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
PIN = "968759f19db9b2c45f8f99561a05dea6d0df57ad"
DIGESTS = {
    "app.go": "dd40c6d9426ce37cd3ecfc2ddef955066476fd7ec83a952465a1cb7c9cfb4170",
    "internal/store/store.go": "d297de706c006d13a05d5559d288018d2b83926e07ce622ba598271ec137bceb",
    "internal/exchange/exchange.go": "ef942310d80fcaf52c8551bd860b6daf8ef30028572b52ab043907b15b139c62",
}
A = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
B = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
EPOCH = date(1970, 1, 1)


def excerpt(source, name):
    data = (source / name).read_bytes()
    if sha256(data).hexdigest() != DIGESTS[name]:
        raise SystemExit(f"{name} does not match Desktop {PIN}")
    lines = data.decode().splitlines(keepends=True)

    def select(first, last):
        return "".join(lines[first - 1 : last])

    return select


def reference_files(source):
    app = excerpt(source, "app.go")
    store = excerpt(source, "internal/store/store.go")
    exchange = excerpt(source, "internal/exchange/exchange.go")
    # Inclusive source lines. Keep the original date, conversion, accumulation
    # and percentage expressions. Pool membership comes from the fixture.
    projection = "".join(
        [
            'package main\nimport (\n"sort"\n"time"\n"replay/store"\n)\n',
            app(632, 638),  # AccountBalance
            app(680, 683),  # DailyPoint
            "func (a *App) computeEarningsSummary(now time.Time) periods {\n",
            app(1008, 1013),  # Display default
            "summary := periods{}\n",
            app(1026, 1126),  # Window, closes, asOf, balanceDelta, platformDelta, sumDelta
            app(1138, 1145),  # Latest day and per-account pool histories
            "if _, pool := a.store.pools[slug]; !pool { continue }\n",
            app(1149, 1152),
            app(1155, 1157),
            app(1161, 1170),  # Close pool loops and find latest day across all series
            "_ = plat // Current holdings are outside this projection.\n}\n",
            app(1215, 1289),  # Original periodDelta, Today, Month, changes and Daily
            "return summary\n}\n",
        ]
    )
    return {
        "periods.go": projection,
        "rates.go": "package main\n" + exchange(253, 268) + exchange(295, 320),
        "store/balance.go": "package store\n" + store(88, 96),
    }


def build_reference(source, root):
    files = reference_files(source)
    module = root / "module"
    (module / "store").mkdir(parents=True)
    (module / "go.mod").write_text("module replay\n\ngo 1.26.0\n")
    replacements = {str(module / "fixture.go"): str(HERE / "fixture.go")}
    for name, code in files.items():
        path = root / Path(name).name
        path.write_text(code)
        replacements[str(module / name)] = str(path)
    overlay = root / "overlay.json"
    overlay.write_text(json.dumps({"Replace": replacements}))
    binary = root / "reference"
    subprocess.run(
        ["go", "build", "-overlay", overlay, "-buildvcs=false", "-mod=readonly", "-o", binary, "."],
        cwd=module,
        env={
            "PATH": os.environ["PATH"],
            "HOME": str(root),
            "TMPDIR": str(root),
            "GOCACHE": str(root / "cache"),
            "GOENV": "off",
            "GOWORK": "off",
            "GOTOOLCHAIN": "local",
            "GOPROXY": "off",
            "GOSUMDB": "off",
            "GOVCS": "*:off",
            "CGO_ENABLED": "0",
        },
        stdin=subprocess.DEVNULL,
        check=True,
        timeout=300,
    )
    return binary


def day(text):
    return (date.fromisoformat(text) - EPOCH).days


def close(at, balance, currency="USD", platform="alpha", account=None, pool_hash=""):
    return {
        "platform": platform,
        "account": account,
        "pool_hash": pool_hash,
        "day": day(at),
        "balance": balance,
        "currency": currency,
        # Periods must use balances and current rates, even when these are set.
        "earned": 1000 + 3 * balance,
        "fx_rate_usd": 99,
    }


def pool(at, balance, label, account=A, currency="XMR", platform="supportxmr"):
    return close(at, balance, currency, platform, account, label)


def fixture(today, rows=(), pools=(), display="USD"):
    def ordered(items, start):
        indexed = [dict(item, id=i) for i, item in enumerate(items, start)]
        return sorted(indexed, key=lambda r: (r["day"], r["id"]))

    return {
        "today": day(today),
        "display": display,
        "fiat": {"EUR": 2, "CHF": 3},
        "crypto_usd": {"XMR": 4, "BTC": 8, "ZERO": 0},
        "rows": ordered(rows, 1),
        "pools": ordered(pools, len(rows) + 1),
    }


def cases():
    # The last argument spot-checks the Go result independently of Rust.
    yield "empty", fixture("2025-01-01"), {"today": 0, "month": 0}

    rows = [close("2024-01-31", 100)]
    for i in range(31):
        at = date(2024, 2, 1) + timedelta(days=i)
        rows.append(close(at.isoformat(), 100 + i * (i + 1) // 2))
    yield (
        "leap day and 30 distinct gains",
        fixture("2024-03-02", rows),
        {"today": 30, "month": 59, "amounts": list(range(1, 31))},
    )

    rows = [
        close("2024-11-30", 10),
        close("2024-12-30", 20),
        close("2024-12-31", 30),
        close("2025-01-01", 35),
    ]
    yield (
        "year rollover",
        fixture("2025-01-01", rows, display=""),
        {"today": 5, "today_change": -50, "month": 5, "month_change": -75},
    )

    # March's lower bound is Jan 24. Only A has a retained January close.
    rows = [
        close("2025-01-23", 1, account=B),
        close("2025-01-24", 10, account=A),
        close("2025-02-28", 14, account=A),
        close("2025-02-28", 100, account=B),
        close("2025-03-05", 18, account=A),
        close("2025-03-05", 102, account=B),
    ]
    yield (
        "inclusive cutoff and gaps",
        fixture("2025-03-05", rows),
        {"today": 6, "today_change": 0, "month": 6, "month_change": 50},
    )

    rows = [
        close("2025-02-28", 10, account=A),
        close("2025-02-28", 50, account=B),
        close("2025-03-04", 20, account=A),
        close("2025-03-04", 40, account=B),
        close("2025-03-05", 16, account=A),
        close("2025-03-05", 45, account=B),
        close("2025-03-05", 600),  # No earlier unassigned close
    ]
    yield (
        "account dips and recovery",
        fixture("2025-03-05", rows),
        {"today": 5, "today_change": -50, "month": 6, "month_change": 0},
    )

    rows = [
        close("2025-02-28", 1),
        close("2025-03-04", 100, "EUR"),
        close("2025-03-05", 104, "EUR"),
        close("2025-02-28", 2, "XMR", "beta"),
        close("2025-03-05", 3, "XMR", "beta"),
        close("2025-02-28", 1, "LOST", "gamma"),
        close("2025-03-05", 900, "LOST", "gamma"),
        close("2025-02-28", 2, "ZERO", "delta"),
        close("2025-03-05", 800, "ZERO", "delta"),
    ]
    yield (
        "unit change and missing quotes",
        fixture("2025-03-05", rows, display="EUR"),
        {"today": 12, "month": 8},
    )
    yield ("token display", fixture("2025-03-05", rows, display="BTC"), {"today": 0.75, "month": 0.5})
    yield (
        "unknown display",
        fixture("2025-03-05", rows, display="LOST"),
        {"today": 0, "month": 0, "amounts": [0] * 30},
    )

    # Dividing the native gain by three gives a different floating-point
    # result from converting both balances before subtracting.
    rows = [close("2025-02-28", 10, "CHF"), close("2025-03-01", 11, "CHF")]
    yield "conversion before subtraction", fixture("2025-03-01", rows), {"today": 0.33333333333333304}

    pools = [
        pool("2025-02-28", 10, "red"),
        pool("2025-02-28", 100, "red", B),
        pool("2025-03-04", 12, "red"),
        pool("2025-03-04", 103, "red", B),
        pool("2025-03-05", 13, "red"),
        pool("2025-03-05", 1, "blue", currency="BTC"),
        pool("2025-03-05", 98, "red", B),
        pool("2025-03-05", 3, "blue", currency="BTC"),
        pool("2025-03-05", 50, "red"),
        pool("2025-03-05", 52, "red"),
        pool("2025-03-05", 1, "red", A, "BTC", "ocean"),
        pool("2025-03-05", 2, "red", A, "BTC", "ocean"),
    ]
    # Today: red 4 + blue 16 + red 8 + ocean 8. Month also retains
    # the first account's 8 from yesterday, but B's overall gain is zero.
    yield (
        "intraday switches and return",
        fixture("2025-03-05", pools=pools),
        {"today": 36, "today_change": 80, "month": 44},
    )

    pools = [
        pool("2025-03-01", 5, "", None),
        pool("2025-03-01", 9, "", None),
        pool("2025-03-01", 10, "p", None),
        pool("2025-03-01", 11, "p", None),
        pool("2025-03-01", 20, "q", currency=""),
        pool("2025-03-01", 22, "q"),
        pool("2025-03-01", 1, "r", B, "LOST"),
        pool("2025-03-01", 9, "r", B, "LOST"),
        pool("2025-03-01", 20, "s", B),
        pool("2025-03-01", 21, "s", B),
    ]
    yield (
        "legacy opening and unpriced period",
        fixture("2025-03-01", pools=pools),
        {"today": 16, "month": 16},
    )

    pools = [
        pool("2025-01-23", 1, "p", None),
        pool("2025-01-24", 10, "p"),
        pool("2025-02-28", 11, "p"),
        pool("2025-02-28", 100, "p", None),
        pool("2025-03-04", 12, "p"),
        pool("2025-03-04", 102, "p", None),
    ]
    yield (
        "pool cutoff and stale latest day",
        fixture("2025-03-05", pools=pools),
        {"today": 0, "today_change": -100, "month": 12, "month_change": 200},
    )

    rows = [close("2025-02-28", 10), close("2025-03-05", 13), close("2025-03-06", 15)]
    pools = [pool("2025-03-05", 1, "p"), pool("2025-03-07", 3, "p")]
    yield ("month through latest close", fixture("2025-03-05", rows, pools), {"today": 3, "month": 13})


def run(binary, payload, work):
    result = subprocess.run(
        [binary],
        cwd=work,
        env={"HOME": str(work), "TMPDIR": str(work)},
        input=payload,
        stdout=subprocess.PIPE,
        check=True,
        timeout=15,
    )
    return json.loads(result.stdout)


def equal(path, actual, expected):
    if actual != expected:
        raise SystemExit(f"{path}: expected {expected!r}, got {actual!r}")


def compare(path, actual, expected):
    if isinstance(expected, dict):
        if not isinstance(actual, dict):
            raise SystemExit(f"{path}: expected an object, got {actual!r}")
        equal(path, actual.keys(), expected.keys())
        for key, value in expected.items():
            compare(f"{path}.{key}", actual[key], value)
    elif isinstance(expected, list):
        if not isinstance(actual, list):
            raise SystemExit(f"{path}: expected a list, got {actual!r}")
        equal(f"{path} length", len(actual), len(expected))
        for index, value in enumerate(expected):
            compare(f"{path}[{index}]", actual[index], value)
    else:
        # Multi-series gains are small multiples of 1/8, so Go map
        # order cannot affect their sums. Require exact numeric equality, excluding bool.
        if isinstance(actual, bool):
            raise SystemExit(f"{path}: unexpected boolean")
        equal(path, actual, expected)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    with TemporaryDirectory(prefix="cashpilot-desktop-periods-") as directory:
        root = Path(directory).resolve()
        reference = build_reference(source, root)
        go, rust = root / "go-run", root / "rust-run"
        go.mkdir()
        rust.mkdir()
        print(f"Checking Desktop {PIN} against {candidate}", flush=True)
        for name, data, checks in cases():
            payload = json.dumps(data, allow_nan=False).encode()
            expected = run(reference, payload, go)
            equal(f"{name} Go daily count", len(expected["daily"]), 30)
            for key, want in checks.items():
                value = [p["amount"] for p in expected["daily"]] if key == "amounts" else expected[key]
                equal(f"{name} Go {key}", value, want)
            compare(name, run(candidate, payload, rust), expected)
            print(f"{name} matched all periods and 30 daily points", flush=True)


if __name__ == "__main__":
    main()
