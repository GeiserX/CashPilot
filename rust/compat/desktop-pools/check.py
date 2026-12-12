"""Replay the Desktop #553 pool store and income export against Rust offline."""

import argparse
import csv
import io
import json
import os
import shutil
import sqlite3
import subprocess
from contextlib import closing
from datetime import UTC, date, datetime
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
PIN = "968759f19db9b2c45f8f99561a05dea6d0df57ad"
DIGEST = "43a15e30060cac29fd29cf85a003f8aff6b971df87cfe4a3bf09078f5ad0daaa"
PACKAGES = (
    "store",
    "config",
    "filelock",
    "miners",
    "statebackup",
    "linuxvm/allow",
    "engineid",
    "exchange",
    "incomeexport",
)
DATABASE = "cashpilot-desktop.db"
COLUMNS = "id,platform,account_id,pool_address_hash,created_at,balance,currency,fx_rate_usd,error"
A = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
B = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
LABELS = ("red", "blue", "", "absent")
# All pool identities are opaque labels. Reuse them across providers and accounts.
ROWS = [
    (1, "supportxmr", A, "red", "2025-03-01T12:00:00Z", 10, "XMR", 2, ""),
    (2, "supportxmr", B, "red", "2025-03-01T12:00:00Z", 40, "XMR", 3, ""),
    (3, "supportxmr", "", "", "2025-03-01T16:00:00Z", 6, "XMR", None, ""),
    (4, "ocean", A, "red", "2025-03-01T00:00:00Z", 2, "BTC", 10, ""),
    (5, "supportxmr", A, "red", "2025-03-02T22:00:00Z", 12, "XMR", 8, ""),
    (6, "supportxmr", A, "blue", "2025-03-02T13:00:00Z", 0, "XMR", None, ""),
    (7, "supportxmr", B, "red", "2025-03-02T14:00:00Z", 43, "XMR", 4, ""),
    (8, "supportxmr", A, "blue", "2025-03-02T15:00:00Z", 4, "XMR", 5, ""),
    # Returning to red wins by insert ID despite its earlier timestamp.
    (9, "supportxmr", A, "red", "2025-03-02T01:00:00Z", 11.25, "XMR", 2.5, ""),
    (10, "supportxmr", A, "red", "2025-03-02T23:00:00Z", 999, "XMR", 7, "offline"),
    (11, "supportxmr", "", "", "2025-03-02T23:30:00Z", 8, "XMR", 0, ""),
    (12, "ocean", A, "red", "2025-03-03T00:30:00+01:00", 2.5, "BTC", 12, ""),
    (13, "supportxmr", A, "blue", "2025-03-03T12:00:00Z", 6.5, "XMR", 7, ""),
    (14, "supportxmr", B, "red", "2025-03-03T12:00:00Z", 38, "XMR", 3, ""),
    (15, "ocean", A, "blue", "2025-03-03T12:00:00Z", 0, "BTC", None, ""),
    (16, "supportxmr", A, "red", "2025-03-04T12:00:00Z", 17, "XMR", 4, ""),
    (17, "supportxmr", B, "red", "2025-03-04T12:00:00Z", 41, "XMR", 6, ""),
    (18, "ocean", A, "red", "2025-03-04T12:00:00Z", 3.5, "BTC", 16, ""),
    (19, "supportxmr", A, "blue", "2025-03-04T13:00:00Z", 888, "XMR", 9, "offline"),
    (20, "supportxmr", A, "red", "2025-03-05T12:00:00Z", 100, "KAS", 1, ""),
    (21, "supportxmr", B, "red", "2025-03-05T12:00:00Z", 45, "XMR", 7, ""),
    (22, "ocean", A, "blue", "2025-03-05T12:00:00Z", 2, "BTC", 20, ""),
    (23, "supportxmr", A, "blue", "2025-03-05T12:00:00Z", 8, "XMR", 3, ""),
    (24, "supportxmr", "", "red", "2025-03-05T15:00:00Z", 90, "XMR", 2, ""),
    # A late insert closes March 3, never March 5. The next day is outside every request.
    (29, "supportxmr", A, "blue", "2025-03-03T01:00:00Z", 7.5, "XMR", -1, ""),
    (30, "supportxmr", A, "blue", "2025-03-06T00:00:00Z", 777, "XMR", 2, ""),
]


def equal(label, actual, expected):
    if actual != expected:
        raise SystemExit(f"{label}: expected {expected!r}, got {actual!r}")


def build_reference(source, root):
    module = root / "module"
    paths = ["go.mod", "go.sum", "app.go", "income_export.go"] + sorted(
        path.relative_to(source).as_posix()
        for package in PACKAGES
        for path in (source / "internal" / package).glob("*.go")
        if not path.name.endswith("_test.go")
    )
    digest = sha256()
    for name in paths:
        data = (source / name).read_bytes()
        digest.update(name.encode() + b"\0")
        digest.update(sha256(data).digest())
        dest = module / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
    equal(f"Desktop sources at {PIN}", digest.hexdigest(), DIGEST)

    store = module / "internal/store"
    original = store / "store.go"
    code = original.read_text()
    clock = "WHERE platform = ? AND error = '' AND date(created_at) >= date('now', ?)"
    equal("pool clock occurrences", code.count(clock), 1)
    frozen = root / "store.go"
    frozen.write_text(code.replace(clock, clock.replace("'now'", "'2025-03-05'")))
    test = HERE / "reference_test.go"
    branch = 'if err == nil && hash != "" && row.PoolAddressHash == hash { activePool[slug] = row }'
    for path in (module / "app.go", test):
        equal(f"active selection in {path.name}", " ".join(path.read_text().split()).count(branch), 1)
    overlay = root / "overlay.json"
    overlay.write_text(
        json.dumps(
            {
                "Replace": {
                    str(original): str(frozen),
                    str(store / "pool_fixture.go"): str(HERE / "overlay/fixture.go"),
                    str(module / "internal/incomeexport/reference_test.go"): str(test),
                }
            }
        )
    )
    gopath = os.environ.get("GOPATH", str(Path.home() / "go")).split(os.pathsep)[0]
    binary = root / "incomeexport.test"
    subprocess.run(
        [
            "go",
            "test",
            "-c",
            "-mod=readonly",
            "-vet=off",
            "-overlay",
            overlay,
            "-o",
            binary,
            "./internal/incomeexport",
        ],
        cwd=module,
        env={
            "PATH": os.environ["PATH"],
            "HOME": str(root),
            "TMPDIR": str(root),
            "GOMODCACHE": os.environ.get("GOMODCACHE", str(Path(gopath) / "pkg/mod")),
            "GOCACHE": str(root / "build-cache"),
            "GOENV": "off",
            "GOWORK": "off",
            "GOTOOLCHAIN": "local",
            "CGO_ENABLED": "0",
            "GOPROXY": "off",
            "GOSUMDB": "off",
            "GOVCS": "*:off",
        },
        stdin=subprocess.DEVNULL,
        check=True,
        timeout=300,
    )
    return binary


def run(work, command):
    result = subprocess.run(
        command,
        cwd=work,
        env={"HOME": str(work), "TMPDIR": str(work)},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        timeout=30,
    )
    if result.returncode:
        raise SystemExit(f"{command} exited {result.returncode}: {result.stdout!r}")
    if work.name == "go":
        if not result.stdout.endswith(b"PASS\n"):
            raise SystemExit(f"Go replay did not report success: {result.stdout!r}")
        return result.stdout.removesuffix(b"PASS\n")
    return result.stdout


def typed(pool, slug, end):
    # Go's DailyBalance omits the ID. Associate each success with one unique
    # fixture observation, then independently check the complete day/ID order.
    ids = {}
    for ident, platform, account, label, at, balance, currency, _, error in ROWS:
        day = datetime.fromisoformat(at).astimezone(UTC).date().isoformat()
        if platform == slug and not error and day <= end:
            key = (day, account, label, balance, currency)
            if key in ids:
                raise SystemExit(f"ambiguous fixture observation {key}")
            ids[key] = ident

    def convert(row):
        if row is None:
            return None
        day, account, label = row["Day"], row["AccountID"], row["PoolAddressHash"]
        key = (day, account, label, row["Balance"], row["Currency"])
        return {
            "id": ids[key],
            "platform": row["Platform"],
            "source": "desktop",
            "account": account or None,
            "pool": label,
            "day": (date.fromisoformat(day) - date(1970, 1, 1)).days,
            "balance": row["Balance"],
            "currency": row["Currency"],
            "earned": None,
            "rate": row["FxRateUSD"],
        }

    rows = [convert(row) for row in pool["rows"]]
    order = sorted((key[0], ident) for key, ident in ids.items())
    equal(f"{slug} observations through {end}", [r["id"] for r in rows], [i for _, i in order])
    active = {label: convert(pool["active"][label]) for label in LABELS}
    return {"rows": rows, "active": active}


def check_data(work):
    with closing(sqlite3.connect((work / DATABASE).as_uri() + "?mode=ro", uri=True)) as db:
        actual = db.execute(f"SELECT {COLUMNS} FROM earnings ORDER BY id").fetchall()
        equal(f"{work.name} stored readings", actual, ROWS)


def exercise(root, binary, candidate):
    go, rust = root / "go", root / "rust"
    go.mkdir()
    rust.mkdir()
    reference = [binary, "-test.run=^TestDesktopPoolsReplay$", "--"]
    run(go, [*reference, "seed"])
    with closing(sqlite3.connect(go / DATABASE)) as db, db:
        db.executemany(f"INSERT INTO earnings({COLUMNS}) VALUES(?,?,?,?,?,?,?,?,?)", ROWS)
    equal("closed fixture files", list(go.glob(DATABASE + "*")), [go / DATABASE])
    shutil.copyfile(go / DATABASE, rust / DATABASE)

    # Expected accrued amounts in CSV order. Guard against vacuous success or
    # accidentally using the full intraday sequence to compute daily income.
    for start, end, amounts in [
        ("", "2025-03-01", []),
        ("", "2025-03-02", ["0.5", "3", "1.25", "2"]),
        ("2025-03-03", "2025-03-03", ["3.5"]),
        ("2025-03-04", "2025-03-04", ["1", "5.75", "3"]),
        ("2025-03-05", "2025-03-05", ["2", "4", "0.5"]),
        ("", "2025-03-05", ["0.5", "3", "1.25", "2", "3.5", "1", "5.75", "3", "2", "4", "0.5"]),
    ]:
        args = [start, end, *LABELS]
        expected = json.loads(run(go, [*reference, *args]))
        actual = json.loads(run(rust, [candidate, *args]))
        for work in (go, rust):
            check_data(work)
        label = f"{start or 'all history'} through {end}"
        equal(label, actual["pools"].keys(), expected["pools"].keys())
        for slug, pool in expected["pools"].items():
            want = typed(pool, slug, end)
            for field in ("rows", "active"):
                equal(f"{label} {slug} {field}", actual["pools"][slug][field], want[field])
        lines = csv.DictReader(io.StringIO(expected["csv"], newline=""))
        equal(
            f"{label} Go accruals",
            [(r["kind"], r["amount"]) for r in lines],
            [("accrued", amount) for amount in amounts],
        )
        equal(f"{label} CSV bytes", actual["csv"].encode(), expected["csv"].encode())
        print(f"{label} matched observations, active selections and {len(amounts)} accruals", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    with TemporaryDirectory(prefix="cashpilot-desktop-pools-", dir="/tmp") as directory:
        root = Path(directory).resolve()
        binary = build_reference(source, root)
        print(f"Checking Desktop {PIN} against {candidate}", flush=True)
        exercise(root, binary, candidate)


if __name__ == "__main__":
    main()
