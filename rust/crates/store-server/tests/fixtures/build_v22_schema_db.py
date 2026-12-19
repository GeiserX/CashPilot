#!/usr/bin/env python3
"""Build a real CashPilot 3.x v22 SQLite database from app/database.py + app/earning_accounts.py.

Prefers running the real 3.x `app.database.init_db()` when third-party Python
dependencies are installed; otherwise falls back to stdlib `sqlite3` running
`_SCHEMA + earning_accounts.SCHEMA` and the real `app/earning_accounts.py:migrate`
so `idx_earnings_platform_source_date` and all triggers are always present even
in minimal CI environments (such as Windows Rust runners).
"""

from __future__ import annotations

import ast
import asyncio
import importlib.util
import os
import pathlib
import sqlite3
import sys


def load_3x_schema(database_py: pathlib.Path) -> tuple[str, int]:
    tree = ast.parse(database_py.read_text(encoding="utf-8"), filename=str(database_py))
    schema: str | None = None
    version: int | None = None
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            name = node.targets[0].id
            if name == "_SCHEMA" and isinstance(node.value, ast.Constant) and isinstance(node.value.value, str):
                schema = node.value.value
            elif (
                name == "SCHEMA_VERSION" and isinstance(node.value, ast.Constant) and isinstance(node.value.value, int)
            ):
                version = node.value.value
    if schema is None or version is None:
        raise RuntimeError(f"Could not extract _SCHEMA and SCHEMA_VERSION from {database_py}")
    return schema, version


def _load_earning_accounts(repo_root: pathlib.Path):
    path = repo_root / "app" / "earning_accounts.py"
    spec = importlib.util.spec_from_file_location("earning_accounts", path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class _AsyncCursor:
    def __init__(self, cur: sqlite3.Cursor) -> None:
        self._cur = cur

    async def fetchall(self):
        return self._cur.fetchall()


class _AsyncConn:
    def __init__(self, conn: sqlite3.Connection) -> None:
        self._conn = conn

    async def execute(self, sql: str, params=()):
        return _AsyncCursor(self._conn.execute(sql, params))


def _try_real_init_db(repo_root: pathlib.Path, out_path: pathlib.Path) -> bool:
    if str(repo_root) not in sys.path:
        sys.path.insert(0, str(repo_root))
    os.environ["CASHPILOT_DATA_DIR"] = str(out_path.parent)
    try:
        import app.database as db
    except Exception:
        return False

    if db.SCHEMA_VERSION != 22:
        raise RuntimeError(f"Expected 3.x SCHEMA_VERSION 22, got {db.SCHEMA_VERSION}")

    async def _run() -> None:
        db.DB_DIR = out_path.parent
        db.DB_PATH = out_path
        try:
            await db.init_db()
        finally:
            await db.close_shared()

    asyncio.run(_run())
    return True


def _build_stdlib(repo_root: pathlib.Path, out_path: pathlib.Path) -> None:
    database_py = repo_root / "app" / "database.py"
    schema, version = load_3x_schema(database_py)
    if version != 22:
        raise RuntimeError(f"Expected 3.x SCHEMA_VERSION 22, got {version}")
    earning_accounts = _load_earning_accounts(repo_root)

    conn = sqlite3.connect(str(out_path))
    conn.row_factory = sqlite3.Row
    try:
        conn.executescript(schema + earning_accounts.SCHEMA)
        cols = {row["name"] for row in conn.execute("PRAGMA table_info(earnings)").fetchall()}
        asyncio.run(earning_accounts.migrate(_AsyncConn(conn), cols, []))
        conn.execute(f"PRAGMA user_version = {int(version)}")
        conn.commit()
    finally:
        conn.close()


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        sys.stderr.write("usage: build_v22_schema_db.py <output-db-path>\n")
        return 2
    out_path = pathlib.Path(argv[1]).resolve()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    repo_root = pathlib.Path(__file__).resolve().parents[5]
    if not _try_real_init_db(repo_root, out_path):
        _build_stdlib(repo_root, out_path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
