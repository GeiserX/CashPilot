"""Compare Python and Rust v21 to v22 upgrades on independent synthetic SQLite backups."""

import argparse
import os
import re
import sqlite3
import subprocess
import sys
from contextlib import closing
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from storage import check as storage  # noqa: E402

LEGACY = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
MAPPING = "254ec122f98d9f741be9c400f5fe8b3c86693400"
DIGESTS = {
    LEGACY: "7f57ae8e4f32eb4c09f4d17276db130e4be6e6460bcceb53fb1b79f13f01524b",
    MAPPING: "ac4ff28927bc4a8e8ae4ca0c42db1bbc982e8a7fba6759d206a97df378529783",
}


def verify(source, revision):
    digest = sha256()
    files = [source / "pyproject.toml", source / "uv.lock"]
    files.extend(sorted(path for path in (source / "app").rglob("*") if path.suffix in {".py", ".json"}))
    for path in files:
        digest.update(path.relative_to(source).as_posix().encode() + b"\0")
        digest.update(sha256(path.read_bytes()).digest())
    storage.require(digest.hexdigest() == DIGESTS[revision], f"expected Python source and dependencies from {revision}")


def run(path, command, label):
    work = str(path.parent)
    # A subprocess failure must never print registry IDs, config or a SQL dump.
    result = subprocess.run(
        command,
        cwd=work,
        env={"HOME": work, "TMPDIR": work, "CASHPILOT_DATA_DIR": work, "CASHPILOT_FLEET_DIR": work + "/fleet"},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=45,
    )
    storage.require(result.returncode == 0, f"{label} exited {result.returncode}")


def python(path, source, action):
    run(path, [sys.executable, "-IB", HERE / "reference.py", source, action], f"Python {action} in {path.parent.name}")


def backup(source, directory):
    storage.require(source.is_file() and not source.is_symlink(), "missing backup source")
    directory.mkdir()
    dest = directory / "cashpilot.db"
    with (
        closing(sqlite3.connect(source.as_uri() + "?mode=ro", uri=True)) as reader,
        closing(sqlite3.connect(dest)) as writer,
    ):
        reader.backup(writer)
    return dest


def snapshot(path):
    state = storage.snapshot(path)
    # PRAGMAs cover column metadata, keys, collation, sort order and FK actions.
    # Also compare the pinned DDL including CHECK clauses and each trigger body.
    # Ignore layout between tokens while retaining whitespace inside literals.
    with closing(sqlite3.connect(path)) as db:
        for kind, name, sql in db.execute("SELECT type,name,sql FROM sqlite_schema WHERE sql IS NOT NULL"):
            state[kind, name, "ddl"] = re.findall(r"--[^\n]*|'(?:''|[^'])*'|\w+|\S", sql)
    return state


def upgraded(path, before):
    state = snapshot(path)
    storage.require(state["user_version"] == 22, "missing v22 stamp")
    for key in ("journal_mode", "auto_vacuum"):
        storage.require(state[key] == before[key], "storage settings changed")
    for kind, table, _ in before["objects"]:
        if kind == "table" and table != "earnings":
            storage.require(state[table, "data"] == before[table, "data"], f"legacy data changed in {table}")

    with closing(sqlite3.connect(path)) as db:
        rows = db.execute("SELECT * FROM earnings").fetchall()
        storage.require(all(row[-1] == "" for row in rows), "expected untagged legacy readings")
        storage.require(sorted(repr(row[:-1]) for row in rows) == before["earnings", "data"], "legacy readings changed")
        registry = db.execute("SELECT id,platform,source,account_id,retired FROM source_accounts").fetchall()
        streams = sorted(row[1:] for row in registry)
        expected = db.execute(
            "SELECT DISTINCT platform,source,account_id,0 FROM earnings ORDER BY platform,source,account_id"
        ).fetchall()
        storage.require(len(streams) == 3 and streams == expected, "incorrect stream registration")
        ids = {row[0] for row in registry}
        storage.require(
            len(ids) == len(streams) and all(isinstance(key, str) and re.fullmatch("[0-9a-f]{32}", key) for key in ids),
            "expected distinct opaque registry keys",
        )

    # Only cross-engine comparison omits random keys. The unmodified snapshot
    # binds every exact key to its stream on the second run and Python reopen.
    comparable = state.copy()
    comparable["source_accounts", "data"] = streams
    return state, comparable


def probe(path):
    """Exercise the replacement daily key and all five triggers, then roll back."""
    insert = """INSERT INTO earnings(platform,source,date,balance,account_id,created_at)
                VALUES ('pool','server','2025-01-02',4,'local','2025-01-02')"""
    registry = """SELECT retired FROM source_accounts
                  WHERE platform='pool' AND source='server' AND account_id='local'"""
    changes = {
        "insert": "INSERT INTO config(key,value) VALUES ('fixture_rotation','first')",
        "update": "UPDATE config SET value='second' WHERE key='fixture_rotation'",
        "delete": "DELETE FROM config WHERE key='fixture_rotation'",
    }
    with closing(sqlite3.connect(path)) as db:
        db.execute("PRAGMA foreign_keys=ON")
        db.execute("BEGIN")
        db.execute(insert)
        try:
            db.execute(insert)
        except sqlite3.IntegrityError:
            pass
        else:
            raise ValueError("duplicate same-account reading accepted")
        for event, sql in changes.items():
            db.execute("SAVEPOINT rotation")
            if event != "insert":
                db.execute(changes["insert"])
            db.execute("INSERT INTO collector_accounts VALUES ('pool','local','fixture_rotation')")
            db.execute("UPDATE config SET value=value WHERE key='fixture_rotation'")
            storage.require(db.execute(registry).fetchall() == [(0,)], "registration or unchanged setting")
            db.execute(sql)
            storage.require(db.execute(registry).fetchall() == [(1,)], f"missing retirement on {event}")
            storage.require(not db.execute("SELECT 1 FROM collector_accounts").fetchall(), "stale collector")
            storage.require(
                db.execute("SELECT sum(retired) FROM source_accounts").fetchone() == (1,), "extra retirement"
            )
            db.execute("ROLLBACK TO rotation")
            db.execute("RELEASE rotation")
        db.rollback()


def compare(root, legacy, mapping, candidate):
    original = root / "legacy" / "cashpilot.db"
    original.parent.mkdir()
    python(original, legacy, "seed")
    before = snapshot(original)
    storage.require(
        (before["user_version"], before["journal_mode"], before["auto_vacuum"]) == (21, "wal", 2), "expected v21 WAL"
    )
    daily_key = before["idx_earnings_platform_source_date", "index"]
    storage.require(
        [column[2] for column in daily_key if column[5]] == ["platform", "source", "date"],
        "expected legacy daily key",
    )
    saved = backup(original, root / "backup")
    storage.same(before, snapshot(saved), "v21 backup")
    print("PASS pinned v21 initialization and SQLite backup", flush=True)
    try:
        reference = backup(saved, root / "python")
        rust = backup(saved, root / "rust")
        for path in (reference, rust):
            storage.same(before, snapshot(path), "initial copy")
        initial = None
        for attempt in (1, 2):
            python(reference, mapping, "mapping")
            run(rust, [candidate], f"Rust upgrade {attempt}")
            python_state, expected = upgraded(reference, before)
            rust_state, actual = upgraded(rust, before)
            storage.same(expected, actual, f"upgrade {attempt}")
            if initial is None:
                initial = python_state, rust_state
            else:
                storage.same(initial[0], python_state, "Python replay")
                storage.same(initial[1], rust_state, "Rust replay")
            print(f"PASS upgrade {attempt}, schema, triggers, rows and three legacy streams", flush=True)
        for path, state in ((reference, python_state), (rust, rust_state)):
            probe(path)
            storage.same(state, snapshot(path), "trigger probe rollback")
        python(rust, mapping, "mapping")
        storage.same(rust_state, snapshot(rust), "v22 Python reopen after Rust")
        print("PASS daily key, registration, collector rotation, rollback and v22 Python reopen", flush=True)
    finally:
        storage.same(before, snapshot(saved), "untouched backup")
        restored = backup(saved, root / "restored")
        storage.same(before, snapshot(restored), "restored backup")
        python(restored, legacy, "restore")
        storage.same(before, snapshot(restored), "v21 restore and reopen")
        storage.same(before, snapshot(original), "untouched original")
        print("PASS v21 recovery and Python reads from independent restore", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy", type=Path, required=True)
    parser.add_argument("--mapping", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    legacy = args.legacy.resolve(strict=True)
    mapping = args.mapping.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    verify(legacy, LEGACY)
    verify(mapping, MAPPING)
    os.umask(0o077)
    with TemporaryDirectory(prefix="cashpilot-account-upgrade-", dir="/tmp") as directory:
        compare(Path(directory), legacy, mapping, candidate)


if __name__ == "__main__":
    try:
        main()
    except ValueError as error:
        sys.exit(f"FAIL account upgrade: {error}")
    except (OSError, sqlite3.Error, subprocess.SubprocessError) as error:
        sys.exit(f"FAIL account upgrade: {type(error).__name__}")
