"""Replay only the pinned CashPilot c3c833f4 pricing functions with synthetic inputs."""

import ast
import asyncio
import contextlib
import hashlib
import json
import math
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

DIGESTS = {
    "exchange_rates": "6834439ecae8d3129fedcf3ba1bc984e46de380b52081505eececa6fc6347c97",
    "main": "d2d593c8f67890282205e374e85e5f32c3c9cd4c3f148f3b8bc0692226a23c87",
    "database": "8a905afc24f3de4cb26d57ec4a0ba49344bdce30e8dfdc49bf2b63cf53f9ef3a",
}


def functions(module, names, **bindings):
    """Verify the source before compiling just the requested functions, without routes or imports."""
    path = Path(sys.argv[1]) / "app" / f"{module}.py"
    source = path.read_bytes()
    if hashlib.sha256(source).hexdigest() != DIGESTS[module]:
        raise ValueError(f"expected {module}.py at c3c833f4")
    tree = ast.parse(source)
    tree.body = [
        node for node in tree.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name in names
    ]
    for node in tree.body:
        node.decorator_list = []
    exec(compile(tree, str(path), "exec"), bindings)  # noqa: S102 - pinned hashes above
    return SimpleNamespace(**{name: bindings[name] for name in names})


async def check(data):
    fx = functions(
        "exchange_rates",
        ["to_usd", "from_usd"],
        _fiat_rates=data["fiat"],
        _crypto_usd=data["crypto"],
    )
    fx.UNPRICED_BY_DESIGN = {"GRASS"}
    db = functions("database", ["_usd_rate"], Any=object, math=math)
    db.get_confirmed_payout_totals = AsyncMock(return_value={})
    db.count_unpriced_confirmed_payouts = AsyncMock(return_value=0)
    db.get_config = AsyncMock(return_value={"a_signup_bonus": "4"})
    handler = functions(
        "main",
        ["_to_usd_with_stored", "api_earnings_summary"],
        Request=object,
        Any=object,
        contextlib=contextlib,
        database=db,
        exchange_rates=fx,
        _require_reader=lambda _: None,
        _get_all_worker_containers=AsyncMock(return_value=[]),
        _node_totals=AsyncMock(return_value={}),
    )
    for unit, expected in data["conversions"].items():
        actual = [fx.to_usd(4.0, unit), fx.from_usd(4.0, unit)]
        if actual != expected:
            raise AssertionError((unit, actual, expected))
    for case in data["cases"]:
        rows = case["rows"]
        usd = sum(r["balance"] for r in rows if r["currency"] == "USD")
        db.get_earnings_dashboard_summary = AsyncMock(return_value={"total": round(usd, 2)})
        db.get_earnings_summary = AsyncMock(return_value=rows)
        result = await handler.api_earnings_summary(None)
        actual = {key: result[key] for key in ("total", "has_readings", "unpriced_platforms")}
        if actual != case["expected"]:
            raise AssertionError((actual, case))


asyncio.run(check(json.load(sys.stdin)))
