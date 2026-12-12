"""Private ASGI adapter. check.py verifies the source before starting this process."""

import ast
import asyncio
import json
import logging
import sys
from collections.abc import Mapping
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import AsyncMock, Mock

import httpx
from fastapi import FastAPI, HTTPException, Request
from pydantic import BaseModel


def offline(event, args):
    if event in {
        "socket.bind",
        "socket.connect",
        "socket.getaddrinfo",
        "socket.gethostbyname",
        "socket.gethostbyaddr",
        "socket.sendto",
        "socket.sendmsg",
        "sqlite3.connect",
        "subprocess.Popen",
        "os.system",
    }:
        raise PermissionError(event)


def definitions(filename, names, **dependencies):
    # Importing main initializes secret material. Compile only the original
    # definitions, including the route decorator, without executing module setup.
    path = Path("app", filename)
    tree = ast.parse(path.read_bytes(), filename=str(path))
    nodes = [node for node in tree.body if getattr(node, "name", None) in names]
    if sorted(node.name for node in nodes) != sorted(names):
        raise ValueError(f"Expected one definition of each of {names}")
    scope = dict(__name__=__name__, Any=Any, Mapping=Mapping, json=json, **dependencies)
    exec(compile(ast.Module(body=nodes, type_ignores=[]), str(path), "exec"), scope)
    return SimpleNamespace(**{name: scope[name] for name in names})


class Inventory:
    """Keep ID allocation across requests and expose only the current report and a fixed peer."""

    def __init__(self, scenario):
        self.ids = {}
        self.first_id = scenario["first_worker_id"]
        self.account = scenario["account"]
        self.row = None

    async def upsert_worker(self, **row):
        self.row = row
        return self.ids.setdefault(row["client_id"], self.first_id + len(self.ids))

    async def list_workers(self):
        peer = [{"slug": slug} for slug in self.account["shared"]]
        return [self.row.copy(), {"containers": json.dumps(peer)}]

    async def get_earned_by_platform(self, days, *, measured):
        if days != 30:
            raise ValueError("Expected a 30-day window")
        amounts = self.account["measured_usd"]
        measured.update(slug for slug, value in amounts.items() if value is not None)
        # A single reading can produce a numeric placeholder without a priced delta.
        return {slug: 0.0 if value is None else value for slug, value in amounts.items()}


async def observe(scenario):
    from app import activity_ui, version
    from app.i18n import t

    placement = definitions("placement.py", {"is_android", "is_desktop", "heartbeat_partial"})
    inventory = Inventory(scenario)
    config = AsyncMock()
    ingest = AsyncMock()
    reconcile = AsyncMock()
    app = FastAPI()

    async def caller_decision(request, cid):
        caller = request.app.state.caller
        if caller is None:
            raise HTTPException(401)
        if caller != cid:
            raise HTTPException(403)
        return "ok"

    definitions(
        "main.py",
        {
            "WorkerHeartbeat",
            "api_worker_heartbeat",
            "_phone_move_start",
            "_phone_move_target",
            "_phone_moved_meanwhile",
            "_phone_moved_meanwhile_ok",
            "_is_phone",
            "_safe_json",
            "_parse_worker_json",
            "_earnings_for_worker",
            "_ledger_containers",
        },
        app=app,
        Request=Request,
        HTTPException=HTTPException,
        BaseModel=BaseModel,
        logger=logging.getLogger("heartbeat"),
        t=t,
        placement=placement,
        activity_ui=activity_ui,
        database=SimpleNamespace(
            get_worker_status_and_name=AsyncMock(return_value=None),
            upsert_worker=inventory.upsert_worker,
            list_workers=inventory.list_workers,
            get_earned_by_platform=inventory.get_earned_by_platform,
            get_config=config,
            confirm_worker_key=AsyncMock(),
            record_usage=AsyncMock(),
        ),
        _bearer_token=Mock(return_value=None),
        _uses_enroll_token=AsyncMock(return_value=False),
        _authenticate_worker_heartbeat=caller_decision,
        metrics=SimpleNamespace(record_heartbeat=Mock()),
        _queue_ip_quality=Mock(),
        _queue_copy_removals=AsyncMock(),
        _heartbeat_partial=placement.heartbeat_partial,
        _reconcile_running_identities=reconcile,
        _reconcile_proxied_identities=AsyncMock(),
        _ingest_activity=ingest,
        _fleet_exits=AsyncMock(return_value=[]),
    )

    replies = []
    async with httpx.AsyncClient(
        transport=httpx.ASGITransport(app=app), base_url="http://fixture.invalid", trust_env=False
    ) as client:
        for probe in scenario["requests"]:
            app.state.caller = probe["caller"]
            mode = probe["activity"]
            config.return_value = {} if mode == "disabled" else {f"worker_{app.state.caller}_activity": "on"}
            ingest.side_effect = RuntimeError("fixture write failure") if mode == "retry" else None
            inventory.row = None
            reconcile.reset_mock()
            response = await client.post(
                "/api/workers/heartbeat", content=probe["body"].encode(), headers={"Content-Type": "application/json"}
            )
            receipt = None
            if response.is_success:
                reconcile.assert_awaited_once()
                row = inventory.row
                info = json.loads(row["system_info"])
                # Match the box/Desktop reference selection in api_list_workers.
                reference = None if placement.is_desktop(info) else scenario["ui_version"]
                receipt = dict(
                    client_id=row["client_id"],
                    complete=reconcile.await_args.kwargs["complete"],
                    reference_version=reference,
                    version_skew=version.skewed(reference, info.get("version")),
                )
            elif inventory.row is not None or reconcile.called:
                raise ValueError("Rejected report reached the inventory")
            replies.append([response.status_code, response.headers.get("content-type"), response.text, receipt])
    return replies


if __name__ == "__main__":
    sys.addaudithook(offline)
    sys.path.insert(0, str(Path.cwd()))
    json.dump(asyncio.run(observe(json.load(sys.stdin))), sys.stdout, allow_nan=False)
