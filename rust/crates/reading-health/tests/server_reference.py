"""Replay selected pinned server functions without importing or starting the app."""

from __future__ import annotations

import ast
import asyncio
import contextlib
import hashlib
import json
import sqlite3
import sys
from datetime import UTC, datetime, timedelta
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

DIGESTS = {
    "database": "8a905afc24f3de4cb26d57ec4a0ba49344bdce30e8dfdc49bf2b63cf53f9ef3a",
    "main": "d2d593c8f67890282205e374e85e5f32c3c9cd4c3f148f3b8bc0692226a23c87",
}


def functions(module, names, **bindings):
    path = Path(sys.argv[1]) / "app" / f"{module}.py"
    source = path.read_bytes()
    if hashlib.sha256(source).hexdigest() != DIGESTS[module]:
        raise ValueError(f"expected {module}.py at c3c833f4")
    tree = ast.parse(source)
    selected = []
    for node in tree.body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id.startswith("FLATLINE_"):
                    bindings[target.id] = ast.literal_eval(node.value)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name in names:
            node.decorator_list = []
            selected.append(node)
    tree.body = selected
    exec(compile(tree, str(path), "exec"), bindings)  # noqa: S102 - pinned hashes above
    return SimpleNamespace(**{name: bindings[name] for name in names})


async def compare(connection, data):
    fixed = datetime.fromisoformat(data["now"])

    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return fixed.astimezone(tz)

    async def execute(sql, params=()):
        # Bind the fixture time to the existing SQLite date and datetime calls.
        if sql.count("'now'") != 1:
            raise ValueError("expected a single SQLite clock read")
        rows = connection.execute(sql.replace("'now'", "?"), (fixed.strftime("%Y-%m-%d %H:%M:%S"), *params)).fetchall()
        return SimpleNamespace(fetchall=AsyncMock(return_value=rows))

    db = functions(
        "database",
        {
            "_compute_health_scores",
            "get_flatlined_services",
            "_days_between",
            "quiet_verdict",
        },
        _get_db=AsyncMock(return_value=SimpleNamespace(execute=execute, close=AsyncMock())),
        UTC=UTC,
        datetime=Clock,
        timedelta=timedelta,
    )
    db.get_health_scores = db._compute_health_scores
    services = {slug: {"slug": slug, "name": name} for slug, name in data["names"].items()}
    for slug, quiet_days in data["quiet_days"].items():
        services.setdefault(slug, {"slug": slug, "name": slug})["collector"] = {"quiet_days": quiet_days}
    api = functions(
        "main",
        {"api_health_scores", "api_earnings_flatlines", "_quiet_days_by_platform"},
        database=db,
        catalog=SimpleNamespace(get_service=services.get, get_services=services.values),
        contextlib=contextlib,
        _require_reader=lambda _: None,
        _require_auth_api=lambda _: None,
    )
    matched_scores = 0
    for case in data["scores"]:
        actual = await api.api_health_scores(None, case["days"])
        if actual != case["rows"]:
            raise AssertionError((case, actual))
        matched_scores += 1
    actual = await api.api_earnings_flatlines(None)
    if actual != data["flatlines"]:
        raise AssertionError((data["flatlines"], actual))
    return matched_scores, 1  # One complete flatlines response, regardless of row count.


def main():
    data = json.load(sys.stdin)
    with contextlib.closing(sqlite3.connect(":memory:")) as connection:
        connection.row_factory = sqlite3.Row
        schema = Path(__file__).resolve().parents[2] / "store-server" / "src" / "schema.sql"
        connection.executescript(schema.read_text(encoding="utf-8"))
        seed = Path(__file__).parent / "support" / "seed.sql"
        connection.executescript(seed.read_text(encoding="utf-8"))
        matched = asyncio.run(compare(connection, data))
    json.dump(matched, sys.stdout)


if __name__ == "__main__":
    main()
