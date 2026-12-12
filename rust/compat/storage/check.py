#!/usr/bin/env python3
"""Compare pinned storage definitions and exercise server migrations on synthetic SQLite files."""

from __future__ import annotations

import argparse
import ast
import asyncio
import hashlib
import json
import logging
import os
import re
import sqlite3
import subprocess
import tempfile
from contextlib import closing
from pathlib import Path
from types import SimpleNamespace

HERE = Path(__file__).resolve().parent
ROOT = Path(__file__).resolve().parents[3]
SERVER = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
DESKTOP = "26eaf87ae58ee6db7867257ef38bd1bbe07abf74"
CASES = ("fresh", "legacy", "old-index", "v20", "unstamped", "current", "failed-seed")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def git(repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args], text=True, encoding="utf-8")


def read(repo, rev, path):
    if rev:
        require(re.fullmatch(r"[0-9a-fA-F]{7,40}", rev), "expected a Git SHA")
        return git(repo, "show", f"{rev}:{path}")
    return (repo / path).read_text(encoding="utf-8")


def fixture(name):
    return (HERE / name).read_text(encoding="utf-8")


def compare(name, actual):
    expected = fixture(name).splitlines()
    lines = actual.splitlines()
    if lines != expected:
        pos = next(
            (i for i, (a, b) in enumerate(zip(lines, expected, strict=False)) if a != b), min(len(lines), len(expected))
        )
        raise ValueError(f"{name} differs at line {pos + 1}")


def compact(sql):
    return " ".join(re.sub(r"--[^\n]*", "", sql).split())


def desktop_ddl(repo, rev):
    if rev:
        require(re.fullmatch(r"[0-9a-fA-F]{7,40}", rev), "expected a Desktop Git SHA")
        paths = git(repo, "ls-tree", "-r", "--name-only", rev, "internal/store").splitlines()
    else:
        paths = [p.relative_to(repo).as_posix() for p in (repo / "internal/store").glob("*.go")]
    statements = []
    for path in sorted(paths):
        if not path.endswith(".go") or path.endswith("_test.go"):
            continue
        code = read(repo, rev, path)
        if path == "internal/store/store.go":
            for marker in (
                '"cashpilot-desktop.db"',
                "busy_timeout(250)",
                "PRAGMA journal_mode=WAL",
                "PRAGMA foreign_keys=ON",
                "PARTITION BY kind, name ORDER BY last_seen DESC, id DESC",
                "SET generation = lower(hex(randomblob(8)))",
                "cipher.NewGCM",
            ):
                require(marker in code, f"Desktop store changed at {marker}")
        statements.extend(
            compact(s)
            for s in re.findall(
                r"CREATE (?:UNIQUE )?(?:TABLE|INDEX) (?:IF NOT EXISTS )?[^\s;]+\s*(?:\(|ON\b)[^;]+;", code
            )
        )
        statements.extend(re.findall(r'ALTER TABLE \w+ ADD COLUMN [^"`\n]+', code))
    return "\n".join(statements) + "\n"


def extract(code, names):
    tree = ast.parse(code)
    parts = {}
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            key = node.name
        elif isinstance(node, ast.Assign):
            key = ast.unparse(node.targets[0])
        else:
            continue
        if key in names:
            parts[key] = ast.get_source_segment(code, node)
    return {name: parts[name] for name in names}


def sources(repo, rev):
    db = extract(
        read(repo, rev, "app/database.py"),
        [
            "_SCHEMA",
            "SCHEMA_VERSION",
            "PAYOUT_EVIDENCE_SINCE",
            "_get_db",
            "_image_updates_seed",
            "_dedupe_earnings_before_indexing",
            "init_db",
            "_encrypt_legacy_plaintext_credentials",
        ],
    )
    images = extract(
        read(repo, rev, "app/image_updates.py"),
        [
            "CONFIG_KEY",
            "(OFF, NOTIFY, AUTO)",
            "DEFAULT_HOUR",
            "default_settings",
        ],
    )
    return db, images


def manifest(db, images):
    return "".join(
        f"{hashlib.sha256(source.encode()).hexdigest()}  {name}\n" for name, source in {**db, **images}.items()
    )


def schema_sql(db):
    ddl = ast.literal_eval(ast.parse(db["_SCHEMA"]).body[0].value)
    (index,) = (
        node.value
        for node in ast.walk(ast.parse(db["init_db"]))
        if isinstance(node, ast.Constant)
        and isinstance(node.value, str)
        and node.value.startswith("CREATE UNIQUE INDEX")
    )
    return compact(ddl).replace("; ", ";\n") + "\n" + index + ";\n"


# Only the digest-checked functions below run. Never import the app or open its data folder.
class Cursor:
    def __init__(self, cursor):
        self.cursor = cursor

    async def fetchone(self):
        return self.cursor.fetchone()

    async def fetchall(self):
        return self.cursor.fetchall()


class Connection:
    def __init__(self, db):
        self.db = db

    async def execute(self, sql):
        return Cursor(self.db.execute(sql))

    async def executescript(self, sql):
        self.db.executescript(sql)

    async def commit(self):
        self.db.commit()

    async def rollback(self):
        self.db.rollback()

    async def close(self):
        pass  # init_db borrows its connection. The caller closes the actual handle.


def reference(repo, rev):
    db, images = sources(repo, rev)
    compare("server.sha256", manifest(db, images))
    compare("server.sql", schema_sql(db))
    settings = {}
    exec("\n".join(images.values()), settings)
    logger = logging.getLogger("storage-check")
    logger.disabled = True
    scope = {"_logger": logger, "json": json, "image_updates": SimpleNamespace(**settings)}
    seed = db["_image_updates_seed"].replace("    from app import image_updates", "")
    exec(
        "\n".join(
            [
                db["_SCHEMA"],
                db["SCHEMA_VERSION"],
                db["PAYOUT_EVIDENCE_SINCE"],
                seed,
                db["_dedupe_earnings_before_indexing"],
                db["init_db"],
            ]
        ),
        scope,
    )

    async def no_credentials(_db):
        return 0

    def migrate(path):
        with closing(sqlite3.connect(path)) as conn:
            conn.row_factory = sqlite3.Row
            if conn.execute("PRAGMA page_count").fetchone()[0] == 0:
                conn.execute("PRAGMA auto_vacuum=INCREMENTAL")
            conn.executescript(
                "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000; PRAGMA synchronous=NORMAL;"
            )

            async def get_db():
                return Connection(conn)

            scope.update(_get_db=get_db, _encrypt_legacy_plaintext_credentials=no_credentials)
            asyncio.run(scope["init_db"]())

    return migrate


def prepare(path, case):
    if case == "fresh":
        return
    with closing(sqlite3.connect(path)) as db:
        if case == "failed-seed":
            db.executescript("""
                CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT);
                INSERT INTO config VALUES ('display', 'synthetic', NULL);
                CREATE TRIGGER reject_seed BEFORE INSERT ON config WHEN NEW.key='image_updates'
                BEGIN SELECT RAISE(ABORT, 'synthetic seed failure'); END;
            """)
            return
        db.executescript(fixture("server.sql"))
        if case in ("legacy", "old-index"):
            db.executescript(fixture("legacy.sql"))
            if case == "legacy":
                db.executescript("""
                    INSERT INTO earnings VALUES (5, 'legacy', 999, 'XYZ', '2020-01-01', '2020-01-01');
                    DROP TABLE workers;
                    CREATE TABLE workers_new (partial TEXT);
                    CREATE TABLE workers (
                        id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, url TEXT NOT NULL,
                        status TEXT NOT NULL, containers TEXT NOT NULL, system_info TEXT NOT NULL,
                        last_heartbeat TEXT, registered_at TEXT NOT NULL
                    );
                    INSERT INTO workers VALUES (7, 'old-worker', '', 'offline', '[]', '{}', NULL, '2020-01-01');
                """)
            else:
                db.executescript("""
                    CREATE UNIQUE INDEX idx_earnings_platform_date ON earnings(platform, date);
                    INSERT INTO workers (id, client_id, name, registered_at)
                    VALUES (7, 'old-worker', 'renamed', '2020-01-01');
                    INSERT INTO config VALUES ('image_updates', '{"mode":"notify","hour":7}');
                """)
            return
        db.executescript(fixture("rows.sql"))
        db.execute("INSERT INTO config VALUES ('image_updates', ?, NULL)", ('{"mode":"notify","hour":7}',))
        if case == "unstamped":
            db.executescript("""
                DROP INDEX idx_earnings_platform_source_date;
                INSERT INTO earnings (id, platform, source, date, balance, created_at)
                VALUES (50, 'demo', '42', '2025-01-02', 999, '2025-01-02');
            """)
        else:
            db.execute("PRAGMA user_version=20" if case == "v20" else "PRAGMA user_version=21")
        db.commit()


def snapshot(path):
    """Compare schema metadata, index ordering, FK actions and every synthetic cell, including sequences."""
    require(path.is_file() and not path.is_symlink(), "missing regular database file")
    with closing(sqlite3.connect(path)) as db:
        require(db.execute("PRAGMA integrity_check").fetchall() == [("ok",)], "integrity_check")
        require(not db.execute("PRAGMA foreign_key_check").fetchall(), "foreign_key_check")
        result = {p: db.execute(f"PRAGMA {p}").fetchone()[0] for p in ("user_version", "journal_mode", "auto_vacuum")}
        result["objects"] = db.execute("SELECT type,name,tbl_name FROM sqlite_master ORDER BY type,name").fetchall()
        for kind, name, _ in result["objects"]:
            if kind not in ("table", "index"):
                continue
            require(re.fullmatch(r"\w+", name), "unexpected SQLite object name")
            if kind == "index":
                result[name, "index"] = db.execute(f'PRAGMA index_xinfo("{name}")').fetchall()
                continue
            result[name, "columns"] = db.execute(f'PRAGMA table_xinfo("{name}")').fetchall()
            result[name, "fk"] = db.execute(f'PRAGMA foreign_key_list("{name}")').fetchall()
            result[name, "indexes"] = sorted(row[1:] for row in db.execute(f'PRAGMA index_list("{name}")'))
            result[name, "data"] = sorted(map(repr, db.execute(f'SELECT * FROM "{name}"')))
        return result


def same(expected, actual, label):
    for key in expected.keys() | actual.keys():
        require(expected.get(key) == actual.get(key), f"{label} changed {key}")


def exercise(path, case):
    with closing(sqlite3.connect(path)) as db:
        db.execute("PRAGMA foreign_keys=ON")
        require(db.execute("PRAGMA user_version").fetchone() == (21,), "expected schema version 21")
        require(db.execute("PRAGMA journal_mode").fetchone() == ("wal",), "WAL missing")
        if case == "fresh":
            require(db.execute("PRAGMA auto_vacuum").fetchone() == (2,), "expected incremental vacuum")
        settings = json.loads(db.execute("SELECT value FROM config WHERE key='image_updates'").fetchone()[0])
        expected = {"mode": "notify", "hour": 7}
        if case == "fresh":
            expected = {"mode": "auto", "hour": 4}
        elif case in ("legacy", "failed-seed"):
            expected = {"mode": "off", "hour": 4, "offer": True}
        require(settings == expected, "image update settings")
        if case in ("legacy", "old-index"):
            require(
                db.execute("SELECT id, balance, source FROM earnings").fetchall() == [(8, 1e-8, "server")],
                "legacy earnings dedupe or default source",
            )
            require(
                db.execute("SELECT id, client_id, apps FROM workers").fetchall() == [(7, "old-worker", "[]")],
                "legacy worker identity",
            )
            require(
                db.execute("SELECT id, value_encrypted, holders FROM device_identities").fetchall()
                == [(3, "opaque-old", 1)],
                "legacy identity",
            )
            require(
                not db.execute(
                    "SELECT 1 FROM sqlite_master WHERE name IN "
                    "('usage_daily', 'workers_new', 'idx_earnings_platform_date')"
                ).fetchall(),
                "obsolete objects remained",
            )
        if case in ("fresh", "legacy", "old-index", "failed-seed"):
            db.executescript(fixture("rows.sql"))
        # A blank payout address means a day with conflicting addresses.
        # Only the v20 rollback migration invalidates both rows' evidence.
        evidence = (None, None) if case == "v20" else ("example", 0.1)
        conflicting = None if case == "v20" else ""
        require(
            db.execute(
                "SELECT id,source,balance,fx_rate_usd,earned,payout_address,daily_low "
                "FROM earnings WHERE platform='demo' ORDER BY id"
            ).fetchall()
            == [(51, "server", 0.123456789, 1e-8, 19.75, *evidence), (52, "42", 0.0, None, None, conflicting, None)],
            "balance, FX, source or payout evidence",
        )
        require(
            db.execute("SELECT id,amount,currency,fx_rate_usd,confirmed FROM payouts ORDER BY id").fetchall()
            == [(75, 7.005, "EUR", 1.125, 1), (76, 1e-8, "XYZ", None, 0)],
            "payouts",
        )
        require(
            db.execute(
                "SELECT id,worker_id,instance,value_encrypted,status,holders FROM device_identities "
                "WHERE slug='demo' ORDER BY id"
            ).fetchall()
            == [
                (80, 42, "1", "opaque-a", "active", 1),
                (81, 43, "1", "opaque-b", "retired", 1),
                (82, 42, "u2", "opaque-c", "pending", 2),
            ],
            "device identity preservation",
        )


def rollback_probe(path):
    with closing(sqlite3.connect(path)) as db:
        db.execute("PRAGMA foreign_keys=ON")
        db.execute("BEGIN")
        db.execute("UPDATE payouts SET amount=0")
        db.execute("DELETE FROM device_identities")
        db.execute("DELETE FROM users WHERE id=12")
        require(not db.execute("SELECT 1 FROM user_preferences WHERE user_id=12").fetchall(), "missing cascade")
        # An existing status row must not mask a missing CHECK with a duplicate ID.
        db.execute("DELETE FROM collection_status")
        for sql in (
            "INSERT INTO user_preferences(user_id) VALUES (999)",
            "INSERT INTO workers(client_id) VALUES ('fixture-42')",
            "INSERT INTO earnings(platform,source,date,balance) VALUES ('demo','42','2025-01-02',1)",
            "INSERT INTO collection_status(id,succeeded) VALUES (1,2)",
            "INSERT INTO collection_status(id,succeeded) VALUES (2,1)",
            "INSERT INTO activity_hourly(worker_id,container,hour,dim,value) VALUES (42,'demo',1,'bad','x')",
        ):
            try:
                db.execute(sql)
            except sqlite3.IntegrityError:
                continue
            raise ValueError(f"missing constraint on {sql.split('(')[0]}")
        db.rollback()


def candidate(binary, path):
    directory = str(path.parent)
    result = subprocess.run(
        [binary, "compat", "storage", "migrate", "--database", path],
        cwd=directory,
        timeout=30,
        stdin=subprocess.DEVNULL,
        env={"HOME": directory, "TMPDIR": directory, "CASHPILOT_DATA_DIR": directory, "PATH": os.defpath},
    )
    require(result.returncode >= 0, "candidate terminated by signal")
    return result.returncode


def run_case(path, case, migrate, binary=None, expected=None):
    path.parent.mkdir()
    prepare(path, case)

    def boot(failure=False):
        if binary:
            code = candidate(binary, path)
            require(code == (1 if failure else 0), f"{case} unexpected candidate exit {code}")
        else:
            try:
                migrate(path)
            except sqlite3.IntegrityError as exc:
                if not failure or str(exc) != "synthetic seed failure":
                    raise
            else:
                require(not failure, "seed failure was ignored")

    if case == "failed-seed":
        before = snapshot(path)
        boot(failure=True)
        after = snapshot(path)
        # Opening the DB can switch it to WAL outside the rolled-back DDL transaction.
        before["journal_mode"] = after["journal_mode"]
        same(before, after, "failed migration")
        with closing(sqlite3.connect(path)) as db:
            db.execute("DROP TRIGGER reject_seed")
    previous = snapshot(path) if case in ("current", "v20", "unstamped") else {}
    boot()
    initial = snapshot(path)
    for key, value in previous.items():
        if isinstance(key, tuple) and key[1] == "data" and (case == "current" or key[0] != "earnings"):
            require(initial.get(key) == value, f"{case} migration changed data in {key[0]}")
    if expected:
        same(expected[0], initial, f"{case} first migration")
    exercise(path, case)
    populated = snapshot(path)
    if expected:
        same(expected[1], populated, f"{case} synthetic writes")
    rollback_probe(path)
    same(populated, snapshot(path), f"{case} rollback")
    boot()
    same(populated, snapshot(path), f"{case} second migration")
    if binary:
        migrate(path)
        same(populated, snapshot(path), f"{case} Python reopen after candidate")
    return initial, populated


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=ROOT, help="server source root (default: checkout)")
    parser.add_argument("--revision", help=f"read server from git show instead of working files (baseline {SERVER})")
    parser.add_argument("--desktop", type=Path, help="also compare the Desktop Go store at this checkout")
    parser.add_argument("--desktop-revision", help=f"read Desktop from git show (baseline {DESKTOP})")
    parser.add_argument("--candidate", type=Path, help="executable implementing the storage migration contract")
    args = parser.parse_args()
    if args.desktop_revision and not args.desktop:
        parser.error("--desktop-revision requires --desktop")
    binary = args.candidate.resolve(strict=True) if args.candidate else None
    migrate = reference(args.source, args.revision)
    print("STATIC server schema, connection settings and migration sources match", SERVER)
    if args.desktop:
        compare("desktop.txt", desktop_ddl(args.desktop, args.desktop_revision))
        print("STATIC Desktop DDL and migration markers match", DESKTOP)
    else:
        print("SKIP Desktop source comparison")
    require(sqlite3.sqlite_version_info >= (3, 35, 0), "SQLite 3.35+ required for synthetic legacy shapes")
    with tempfile.TemporaryDirectory(prefix="cashpilot-storage-") as tmp:
        for case in CASES:
            expected = run_case(Path(tmp) / case / "cashpilot.db", case, migrate)
            print("EXECUTED SQLite with extracted Python migration functions", case)
            if binary:
                run_case(Path(tmp) / (case + "-candidate") / "cashpilot.db", case, migrate, binary, expected)
                print("EXECUTED candidate migration and Python reopen", case)
    if not binary:
        print("SKIP candidate binary (pass --candidate PATH)")


if __name__ == "__main__":
    main()
