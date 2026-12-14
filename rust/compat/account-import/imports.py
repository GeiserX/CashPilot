"""Run the pinned handler on a private v22 copy and observe committed state."""

import asyncio
import json
import shutil
import sqlite3
import sys
from contextlib import closing
from functools import partial
from pathlib import Path
from unittest.mock import patch


def snapshot(path):
    # A separate reader sees committed changes only. Keep row ids for legacy tie
    # order. Wall times and random registry keys differ between the two writers.
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        if db.execute("PRAGMA user_version").fetchone() != (22,):
            raise RuntimeError("Expected account schema v22")
        db.row_factory = sqlite3.Row
        closes = [dict(row) for row in db.execute("SELECT * FROM earnings ORDER BY id")]
        for row in closes[6:]:
            del row["created_at"]
        streams = db.execute("""
            SELECT platform, source, account_id, retired FROM source_accounts
            ORDER BY platform, source, account_id
        """)
        return {"closes": closes, "streams": [dict(row) for row in streams]}


async def replay(path, requests):
    from app import database, fleet_key

    # Import the actual handler without starting the application or provisioning a fleet.
    with patch.object(fleet_key, "resolve_fleet_key", return_value=""):
        from app import main

    async def confirmed(source, request, client):
        if request is not None or client != source or source not in {"desktop", "second"}:
            raise RuntimeError("Unexpected caller for the synthetic import")
        return "ok"

    results = []
    try:
        with patch.object(main.catalog, "get_services", return_value=[{"slug": "grass"}]):
            for source, payload in requests:
                body = main.EarningsImport.model_validate_json(payload)
                with patch.object(main, "_authenticate_worker_heartbeat", partial(confirmed, source)):
                    response = await main.api_worker_earnings_import(None, body)
                results.append({"response": response, **snapshot(path)})
    finally:
        await database.close_shared()
    return results


if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "account-history"))
    import reference as history

    work, seed, requests = sys.argv[1:]
    history.isolate(Path(work))
    path = Path(work) / "cashpilot.db"
    shutil.copyfile(seed, path)
    sys.path.insert(0, str(Path.cwd()))
    json.dump(asyncio.run(replay(path, json.loads(requests))), sys.stdout, allow_nan=False)
