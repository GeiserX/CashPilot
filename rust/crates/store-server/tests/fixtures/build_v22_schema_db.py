#!/usr/bin/env python3
"""Build a real CashPilot 3.x v22 SQLite database from app/database.py _SCHEMA.

Uses only Python's standard library (ast + sqlite3) so it runs in any CI
environment without third-party dependencies.
"""

from __future__ import annotations

import ast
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
            elif name == "SCHEMA_VERSION" and isinstance(node.value, ast.Constant) and isinstance(node.value.value, int):
                version = node.value.value
    if schema is None or version is None:
        raise RuntimeError(f"Could not extract _SCHEMA and SCHEMA_VERSION from {database_py}")
    return schema, version


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        sys.stderr.write("usage: build_v22_schema_db.py <output-db-path>\n")
        return 2
    out_path = pathlib.Path(argv[1])
    out_path.parent.mkdir(parents=True, exist_ok=True)
    repo_root = pathlib.Path(__file__).resolve().parents[5]
    database_py = repo_root / "app" / "database.py"
    schema, version = load_3x_schema(database_py)
    if version != 22:
        raise RuntimeError(f"Expected 3.x SCHEMA_VERSION 22, got {version}")

    conn = sqlite3.connect(str(out_path))
    try:
        conn.executescript(schema)
        conn.execute(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_earnings_platform_source_account_date "
            "ON earnings(platform, source, account_id, date)"
        )
        conn.execute(f"PRAGMA user_version = {int(version)}")
        conn.commit()
    finally:
        conn.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
