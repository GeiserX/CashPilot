"""Seed a private account-history fixture and read it through the pinned ASGI app."""

import asyncio
import json
import os
import runpy
import sys
from contextlib import redirect_stdout
from datetime import UTC, datetime
from pathlib import Path
from unittest.mock import AsyncMock, patch

HERE = Path(__file__).resolve().parent
HISTORY = runpy.run_path(str(HERE.parent / "account-history/reference.py"))


async def observe(case, paths):
    import httpx

    from app import auth, catalog, database, exchange_rates, main

    services = {HISTORY["PLATFORM"]: {"name": "Fixture", "cashout": {"currency": "USD", "min_amount": 20}}}
    replies = []
    try:
        await database.init_db()
        db = await database._get_db()
        config = {}
        if case == "priced-zero":
            config[f"{HISTORY['PLATFORM']}_signup_bonus"] = "2"
            for source, rate in (("server", 2), ("desktop", 4)):
                await HISTORY["insert"](0, 0, source, currency="XMR", fx_rate_usd=rate)
        elif case == "partial-bonus":
            config[f"{HISTORY['PLATFORM']}_signup_bonus"] = "4"
            await HISTORY["insert"](0, 10, "server", currency="MYST", fx_rate_usd=0.1)
            await HISTORY["insert"](0, 10, "desktop", currency="MYST")
        elif case == "window":
            await HISTORY["seed"](db, "linked")
            # Keep both sides of the inclusive week cutoff, with no extra gains.
            for source in HISTORY["ACCOUNTS"]:
                for offset in (-8, -7):
                    await HISTORY["insert"](offset, 10, source)
        else:
            await HISTORY["seed"](db, case)
        await db.execute("PRAGMA query_only = ON")

        # No lifespan or listener. Only the viewer and non-earnings inputs are synthetic.
        with (
            patch.object(auth, "get_current_user", return_value={"uid": 7, "u": "fixture", "r": "viewer"}),
            patch.object(database, "get_config", AsyncMock(return_value=config)),
            patch.object(main, "_get_all_worker_containers", AsyncMock(return_value=[])),
            patch.object(main, "_node_totals", AsyncMock(return_value={})),
            patch.object(catalog, "get_service", services.get),
            patch.object(exchange_rates, "_crypto_usd", {}),
            patch.object(exchange_rates, "_fiat_rates", {}),
        ):
            transport = httpx.ASGITransport(app=main.app)
            async with httpx.AsyncClient(
                transport=transport, base_url="http://fixture.invalid", trust_env=False
            ) as client:
                for path in paths:
                    response = await client.get(path, headers={"Accept-Language": "en"})
                    replies.append([response.status_code, response.headers["content-type"], response.content.decode()])
        today = HISTORY["TODAY"]
        if datetime.now(UTC).date() != today:
            raise RuntimeError("UTC date changed during the fixture, rerun the comparison")
        return {"today": (today - HISTORY["EPOCH"]).days, "replies": replies}
    finally:
        await database.close_shared()


if __name__ == "__main__":
    work = Path(sys.argv[1]).resolve()
    HISTORY["isolate"](work)
    os.environ.update(
        TMPDIR=str(work),
        CASHPILOT_ISOLATION="off",
        CASHPILOT_FLEET_PORT="off",
        CASHPILOT_IP_CHECKS="off",
        CASHPILOT_IP_REPUTATION_URL="",
        CASHPILOT_METRICS_ENABLED="0",
        DOCKER_HOST=f"unix://{work}/absent.sock",
    )
    sys.path.insert(0, str(Path.cwd()))
    with redirect_stdout(sys.stderr):
        result = asyncio.run(observe(sys.argv[2], sys.argv[3:]))
    json.dump(result, sys.stdout, allow_nan=False)
