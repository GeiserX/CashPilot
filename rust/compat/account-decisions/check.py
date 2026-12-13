"""Compare the pinned Python approval handlers and the Rust SQLite decision service."""

import argparse
import json
import shutil
import sqlite3
import sys
from contextlib import closing
from datetime import date, timedelta
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "account-history"))
import check as history  # noqa: E402

TEST_DIGEST = "972d74d6c39bd30553de0cea079335028e7b7e4bbc9a61f641a687db1db14077"
CASES = ("history", "legacy", "future", "split", "stale", "rollback")


def equal(label, actual, expected):
    if isinstance(expected, dict) and isinstance(actual, dict):
        if actual.keys() != expected.keys():
            raise SystemExit(f"{label} different fields {actual.keys()} vs {expected.keys()}")
        for key, value in expected.items():
            equal(f"{label}/{key}", actual[key], value)
    elif isinstance(expected, list) and isinstance(actual, list):
        if len(actual) != len(expected):
            raise SystemExit(f"{label} expected {len(expected)} items, got {len(actual)}")
        for index, (item, value) in enumerate(zip(actual, expected, strict=True)):
            equal(f"{label}[{index}]", item, value)
    elif actual != expected or isinstance(actual, bool) != isinstance(expected, bool):
        raise SystemExit(f"{label} expected {expected!r}, got {actual!r}")


def normalize(output):
    for key, value in output.items():
        reports = [value] if key == "boundary" else value.values()
        for report in reports:
            if isinstance(report, dict) and "steps" in report:
                # Registry order is random within a day. Keep duplicate steps.
                report["steps"].sort(key=json.dumps)


def validate(case, result, today):
    initial = result["initial"]
    preview = result["preview"]
    scheduled = case in ("future", "split")
    equal("preview preservation", result["previewed"], initial)
    equal("before", preview["before"], initial["total"])
    equal("effective date", preview["effective_date"], today + 1 if scheduled else today - 2)
    if scheduled:
        equal("pending figures", preview["after"], preview["before"])
        equal("pending changes", preview["changes"], [])
    else:
        equal("separate holdings", initial["dashboard_usd"], 12 if case == "legacy" else 24)
        equal("separate accrual", initial["accrued_usd"], 4)
        equal("linked holdings", preview["after"]["balances"], {"USD": 12})
        equal("linked accrual", preview["after"]["accrued_usd"], 2)
        if case != "legacy":
            equal("changed days", [row["date"] for row in preview["changes"]], list(range(today - 2, today + 1)))
    if case == "history":
        equal("owner requirement", result["roles"], [401, 403, 403])
        equal("duplicate selection", result["duplicate"], 422)
        equal("refusals", result["refusals"], [409, 409, 409, 422])
        equal("refusal preservation", result["refused"], initial)
    if case == "stale":
        equal("stale decision", result["stale"], 409)
    elif case == "rollback":
        equal("failed insertion", result["rollback"], True)
        equal("rollback preservation", result["final"], initial)
    else:
        equal("approved", result["approved"], True)
        equal("confirmed figures", result["confirmed"]["total"], preview["after"])
        equal("single use", result["reuse"], 409)
        equal("reuse preservation", result["final"], result["confirmed"])


def prepare(seed, case):
    with closing(sqlite3.connect(seed)) as db, db:
        # Avoid the random registry-prefix fallback in the worker display label.
        db.execute("INSERT INTO workers(id,client_id) VALUES (8,'desktop'),(9,'third')")
        if case == "rollback":
            db.execute("""CREATE TRIGGER fail_second BEFORE INSERT ON account_rules
                          WHEN EXISTS (SELECT 1 FROM account_rules)
                          BEGIN SELECT RAISE(ABORT,'second rule'); END""")
        raw = db.execute("SELECT * FROM earnings ORDER BY id").fetchall()
        equal("initial close count", len(raw), 6)
        return raw


def inspect(path, case, raw, tomorrow):
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        cursor = db.execute("SELECT * FROM earnings ORDER BY id")
        rows = cursor.fetchall()
        if rows[: len(raw)] != raw:
            raise SystemExit(f"{case}/{path.name} changed original earnings columns")
        extra = {"future": 2, "split": 2, "stale": 1}.get(case, 0)
        equal("close count", len(rows), len(raw) + extra)
        # New rows are written at different wall times on the two copies.
        columns = [i for i, column in enumerate(cursor.description) if column[0] != "created_at"]
        additions = [tuple(row[i] for i in columns) for row in rows[len(raw) :]]
        groups = {}
        rules = [
            (source, effective, groups.setdefault(key, len(groups)))
            for source, effective, key in db.execute("""
                SELECT a.source, r.effective, r.canonical FROM account_rules r
                LEFT JOIN source_accounts a ON a.id=r.stream ORDER BY a.source, r.effective
            """)
        ]
    start = tomorrow if case == "future" else "0001-01-01"
    expected = [] if case in ("stale", "rollback") else [("desktop", start, 0), ("server", start, 0)]
    if case == "split":
        expected.append(("server", tomorrow, 1))
    equal(f"{case}/{path.name}/stored rules", rules, expected)
    return additions


def replay(source, candidate, case, root):
    fixture = root / "seed"
    base = "legacy" if case == "legacy" else "separate"
    python = [sys.executable, "-IB"]
    today = history.run([*python, history.REFERENCE, fixture, base], source)["today"]
    seed = fixture / "cashpilot.db"
    raw = prepare(seed, case)
    before = history.fingerprint(fixture)
    reference, rust = root / "python", root / "rust"
    rust.mkdir()
    target = rust / "decision-fixture.sqlite"
    shutil.copyfile(seed, target)
    expected = history.run([*python, HERE / "decisions.py", reference, seed, case, str(today)], source)
    actual = history.run([candidate, case, str(today)], rust)
    if history.fingerprint(fixture) != before:
        raise SystemExit("Replay changed the seed")

    normalize(expected)
    normalize(actual)
    equal(case, actual, expected)
    validate(case, expected["decision"], today)
    if case == "split":
        validate("history", expected["link"], today)
        equal("split begins linked", expected["decision"]["initial"], expected["link"]["final"])
    if case in ("future", "split"):
        boundary = expected["boundary"]
        balance, gain = (13, 5) if case == "future" else (26, 4)
        equal("effective day", boundary["days"][-1][0], today + 1)
        equal("effective balance", boundary["days"][-1][1]["balances"], {"USD": balance})
        equal("effective accrual", boundary["accrued_usd"], gain)
        equal("exported gain", sum(step[3] for step in boundary["steps"]), gain)
    tomorrow = (date(1970, 1, 1) + timedelta(days=today + 1)).isoformat()
    python_rows = inspect(reference / "cashpilot.db", case, raw, tomorrow)
    rust_rows = inspect(target, case, raw, tomorrow)
    equal(f"{case}/added closes", rust_rows, python_rows)
    print(f"{case} matched reports, outcomes and stored rules with all six original closes intact", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--candidate", required=True, type=Path)
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    history.verify(source)
    if sha256((source / "tests/test_account_mapping.py").read_bytes()).hexdigest() != TEST_DIGEST:
        raise SystemExit(f"Expected account mapping tests from {history.PIN}")
    print(f"Comparing owner decisions against Python {history.PIN}", flush=True)
    for case in CASES:
        with TemporaryDirectory(prefix="account-decisions-") as directory:
            replay(source, candidate, case, Path(directory).resolve())


if __name__ == "__main__":
    main()
