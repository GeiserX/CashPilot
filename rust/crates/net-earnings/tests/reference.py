"""Compare synthetic Tower reports against selected CashPilot c3c833f4 functions."""

from __future__ import annotations

import ast
import asyncio
import hashlib
import json
import math
import sys
from pathlib import Path
from types import ModuleType, SimpleNamespace
from unittest.mock import AsyncMock

DIGESTS = {
    "main": "d2d593c8f67890282205e374e85e5f32c3c9cd4c3f148f3b8bc0692226a23c87",
    "power": "5e091d0b5c2ab47e28f0071015f9f6efde7316c41d618e95076d26c1c29b8430",
    "machine_economics": "1a1e2af81c392417bce75b20b7d7cdfb18b684f4f40577caf628e687305b5dbd",
    "egress": "3019b4dc4438737614833010427562d7babbe63c7e0a0da6e57d232a4b83335a",
    "catalog": "e5780a8f3675056aa9c2a93324592ef0f85276a222e0e76cda8c3e3fcecfea15",
    "exchange_rates": "6834439ecae8d3129fedcf3ba1bc984e46de380b52081505eececa6fc6347c97",
    "database": "8a905afc24f3de4cb26d57ec4a0ba49344bdce30e8dfdc49bf2b63cf53f9ef3a",
}


# 3.x renamed the product to CashPilotClub after this pin. Only this exact text may differ.
UNREACHABLE = "CashPilot could not reach its workers. Costs that need worker readings are unknown, not zero."


def select(module, names, **bindings):
    """Compile named functions and constants only. Never import the application."""
    path = Path(sys.argv[1]) / "app" / f"{module}.py"
    source = path.read_bytes()
    if hashlib.sha256(source).hexdigest() != DIGESTS[module]:
        raise ValueError(f"expected {module}.py at c3c833f4")
    tree = ast.parse(source)
    selected = []
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name in names:
            node.decorator_list = []
            selected.append(node)
        elif isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name):
            key = node.targets[0].id
            if key in names:
                bindings[key] = ast.literal_eval(node.value)
    tree.body = selected
    exec(compile(tree, str(path), "exec"), bindings)  # noqa: S102
    return SimpleNamespace(**{name: bindings[name] for name in names})


power = select(
    "power",
    {
        "DEFAULT_HOST_TDP_WATTS",
        "IDLE_FRACTION",
        "ESTIMATED",
        "estimate_watts",
        "energy_cost",
        "net_for_service",
        "is_metered",
        "summarise",
    },
)
catalog = select("catalog", {"draws_device_power", "mining_facts"})
fiat, crypto = {}, {}
rates = select("exchange_rates", {"to_usd"}, _fiat_rates=fiat, _crypto_usd=crypto)
database = select("database", {"_TRUTHY"})
# _config_flag imports the truthy set locally.
sys.modules["app"] = ModuleType("app")
sys.modules["app.database"] = database
statuses = AsyncMock()
main = select(
    "main",
    {
        "api_earnings_net",
        "_tariff_price",
        "_safe_json",
        "_config_flag",
        "_worker_is_metered",
        "_worker_config_key",
        "_worker_watts",
        "_gross_basis",
        "_device_watts",
    },
    _require_auth_api=lambda _: None,
    database=database,
    power=power,
    catalog=catalog,
    exchange_rates=rates,
    egress=select("egress", {"container_slug"}),
    machine_economics=select(
        "machine_economics",
        {"per_service_is_meaningful", "SMART_PLUG_RESOLUTION_WATTS"},
    ),
    logger=SimpleNamespace(warning=lambda *_: None),
    _get_all_worker_containers=statuses,
    json=json,
    math=math,
)


async def compare(case):
    async def earned(days, measured):
        if days != max(1, case["days"]):
            raise AssertionError(days)
        measured.update(k for k, v in case["earned"].items() if v["measured"])
        return {k: v["usd"] for k, v in case["earned"].items()}

    database.get_earned_by_platform = earned
    database.get_config = AsyncMock(return_value=case["config"])
    database.get_deployments = AsyncMock(
        return_value=[
            {"slug": slug, "status": "external"} for slug, flags in case["services"].items() if flags["external"]
        ]
    )
    catalog.get_service = {
        slug: {
            "category": "mining" if flags["mining_category"] else "other",
            "mining": {"fee": 1} if flags["miner"] else None,
            "requirements": {"gpu": flags["gpu"]},
            "collector": {"accrual": "pool" if flags["accrued"] else None},
        }
        for slug, flags in case["services"].items()
    }.get
    inventory = case["inventory"]
    statuses.side_effect = RuntimeError("synthetic outage") if inventory is None else None
    statuses.return_value = (inventory or {}).get("containers", [])
    database.list_workers = AsyncMock(
        return_value=[
            {
                "id": worker["id"],
                "client_id": worker["client_id"],
                "system_info": json.dumps(worker),
            }
            for worker in (inventory or {}).get("workers", [])
        ]
    )
    fiat.clear()
    fiat.update(case["fiat"])
    crypto.clear()
    crypto.update(case["crypto"])
    actual = await main.api_earnings_net(None, days=case["days"])
    if actual.get("cost_unavailable_reason") == UNREACHABLE:
        actual["cost_unavailable_reason"] = UNREACHABLE.replace("CashPilot", "CashPilotClub", 1)
    if actual != case["expected"]:
        raise AssertionError((actual, case["expected"]))


async def run():
    matched = 0
    for case in json.load(sys.stdin):
        await compare(case)
        matched += 1
    json.dump(matched, sys.stdout)


asyncio.run(run())
