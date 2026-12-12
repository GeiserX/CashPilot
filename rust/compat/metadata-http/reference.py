"""Private child for the pinned, definition-only FastAPI reference."""

import ast
import asyncio
import json
import math
import os
import re
import runpy
import sys
import time
import unicodedata
from collections.abc import Iterable
from contextlib import redirect_stdout
from datetime import UTC, datetime
from functools import cache
from pathlib import Path
from types import SimpleNamespace as NS
from typing import Any
from unittest.mock import AsyncMock, Mock

import httpx
from fastapi import Depends, FastAPI, HTTPException, Request
from fastapi.encoders import jsonable_encoder
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse, PlainTextResponse
from pydantic import BaseModel

HERE = Path(__file__).resolve().parent
HEARTBEAT = runpy.run_path(str(HERE.parent / "heartbeat-http/reference.py"))


def offline(event, args):
    HEARTBEAT["offline"](event, args)
    if event == "open" and args[2] & (os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC | os.O_APPEND):
        raise PermissionError("Read-only reference")
    if event in {"os.mkdir", "os.rmdir", "os.remove", "os.rename", "os.truncate", "os.chmod",
                 "os.link", "os.symlink", "os.exec", "os.posix_spawn", "os.fork"}:
        raise PermissionError(event)


@cache
def source(filename):
    path = Path("app", filename)
    return ast.parse(path.read_bytes(), filename=str(path)).body


def definitions(filename, names, **bindings):
    # Like heartbeat-http, retain the original decorators, annotations and function bodies.
    # Also allow named constants used by pure functions. Never run module initialization.
    from app.i18n import t

    wanted = set(names.split())
    nodes = []
    for node in source(filename):
        if isinstance(node, ast.Assign) and len(node.targets) == 1:
            name = getattr(node.targets[0], "id", None)
        else:
            name = getattr(node, "name", None)
        if name in wanted:
            nodes.append(node)
            wanted.remove(name)
    if wanted:
        raise ValueError(f"{filename} missing {sorted(wanted)}")
    scope = dict(__name__=__name__, Any=Any, Iterable=Iterable, BaseModel=BaseModel, Request=Request,
                 HTTPException=HTTPException, Depends=Depends, PlainTextResponse=PlainTextResponse,
                 RequestValidationError=RequestValidationError, JSONResponse=JSONResponse,
                 jsonable_encoder=jsonable_encoder, math=math, json=json, os=os, re=re, time=time,
                 asyncio=asyncio, t=t, UTC=UTC, datetime=datetime)
    scope.update(bindings)
    exec(compile(ast.Module(body=nodes, type_ignores=[]), filename, "exec"), scope)
    return NS(**{name: scope[name] for name in names.split()})


def proxy_inputs(fixture):
    from app import egress, placement, proxies

    rows = {p["id"]: p for p in fixture.get("proxies", [])}
    workers = fixture.get("workers", [])

    def copies(pid=None):
        return [dict(row, proxy_id=i) for i, item in rows.items() if pid in (None, i)
                for row in item.get("copies", [])]

    async def no_scores(items, *args, **kwargs):
        if items:
            raise AssertionError("Unexpected exit")
        return {}

    db = NS(list_proxies=AsyncMock(side_effect=lambda: [rows[i] for i in sorted(rows)]),
            list_workers=AsyncMock(side_effect=lambda: [dict(w) for w in workers]),
            list_proxied_copies=AsyncMock(side_effect=copies), get_config=AsyncMock(return_value={}),
            get_proxy=AsyncMock(side_effect=rows.get), delete_proxy=AsyncMock(side_effect=rows.pop))
    return ("api_list_proxies api_create_proxy api_import_proxies api_update_proxy api_delete_proxy "
            "_proxy_or_404 _proxy_state_lock _parse_worker_json _safe_json _fallback_ip_quality"), dict(
        database=db, placement=placement, proxies=proxies, egress=egress,
        ip_quality=NS(config_version=lambda: 0, mode=lambda config: "local"),
        _proxy_state_locks={}, _drop_copy_device_links=AsyncMock(), _ip_scores=no_scores,
    )


def compose_inputs(fixture):
    from app import arch, compose_generator, gpu, placement

    services = {s["slug"]: s for s in fixture.get("services", [])}
    workers = {w["id"]: w for w in fixture.get("workers", [])}
    compose_generator.get_services = lambda: list(services.values())
    compose_generator.get_service = services.get
    return ("ComposeMultiRequest api_compose_single api_compose_multi api_compose_all _compose_arch "
            "_compose_gpu_host _decoded_worker _parse_worker_json _safe_json"), dict(
        compose_generator=compose_generator, arch=arch, gpu=gpu, placement=placement,
        catalog=NS(get_service=services.get), database=NS(get_worker=AsyncMock(side_effect=workers.get)),
    )


def identity_inputs(fixture):
    from app import catalog, constants

    workers = [{"id": int(i), "name": name} for i, name in fixture["workers"].items()]
    services = {
        slug: dict(slug=slug, name=s["name"], status="active" if s["deployable"] else "dead",
                   docker={"env": [dict(key=k, label=v, identifier=True) for k, v in s["fields"].items()]})
        for slug, s in fixture["services"].items()
    }
    rows = {r["id"]: dict(r, instance=r.get("instance", "1"), name=r["key"], source="deploy")
            for r in fixture["rows"]}

    def ordered():
        return sorted(rows.values(), key=lambda r: (r["status"], r["slug"], r["worker_id"], r["instance"], -r["id"]))

    def delete(i):
        # These two observations cover only retained active and deletable retired rows.
        if rows[i]["status"] != "retired":
            return False
        del rows[i]
        return True

    db = definitions("database.py", "pending_copy_number PENDING_COPY_PREFIX PENDING_IDENTITY_SECONDS")
    db.list_workers = AsyncMock(return_value=workers)
    db.list_identities = AsyncMock(side_effect=ordered)
    db.get_identity = AsyncMock(side_effect=rows.get)
    db.delete_identity = AsyncMock(side_effect=delete)
    return ("_require_owner_session _signed_in_owner _identity_context _identity_view _identity_changeable "
            "_identity_forgettable _json_body api_identities api_identity_add api_identity_forget api_identity_reuse"), dict(
        database=db, _audit=AsyncMock(), notify=definitions("notify.py", "mask_device_id"),
        catalog=NS(get_service=services.get, get_services=lambda: list(services.values()),
                   identity_keys=catalog.identity_keys),
        _UNDEPLOYABLE_STATUSES=constants.UNDEPLOYABLE_STATUSES,
        PENDING_IDENTITY_SECONDS=db.PENDING_IDENTITY_SECONDS,
    )


def enrollment_inputs(fixture):
    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return cls.fromtimestamp(fixture["now"], tz)

    def stamp(at):
        return datetime.fromtimestamp(at, UTC).strftime("%Y-%m-%d %H:%M:%S") if at is not None else None

    rows = {}
    for row in fixture.get("records", []):
        cid = row.get("client_id")
        rows[row["id"]] = dict(row, client_id=f"client-{cid}" if cid else None,
                               created_at=stamp(row["created_at"]), used_at=stamp(row.get("used_at")),
                               revoked_at=stamp(fixture["now"]) if row.get("revoked") else None,
                               upgrade_mode=row.get("upgrade_mode", "announce"))
    workers = {w["id"]: dict(id=w["id"], name=f"worker-{w['id']}", key_confirmed=w["confirmed"],
                             status="online" if w["online"] else "offline") for w in fixture.get("workers", [])}
    ids = {f"client-{w['client_id']}": w["id"] for w in fixture.get("workers", [])}

    def revoke(i):
        row = rows[i]
        if row["used_at"] or row["revoked_at"]:
            return False
        row["revoked_at"] = stamp(fixture["now"])
        return True

    db = NS(get_worker=AsyncMock(side_effect=workers.get), get_worker_id=AsyncMock(side_effect=ids.get),
            list_enrollment_tokens=AsyncMock(side_effect=lambda: [rows[i] for i in sorted(rows, reverse=True)[:50]]),
            get_enrollment_token=AsyncMock(side_effect=rows.get), revoke_enrollment_token=AsyncMock(side_effect=revoke))
    return ("api_fleet_api_key EnrollmentTokenCreate UPGRADE_MODES api_create_enrollment_token "
            "_enrollment_token_view api_list_enrollment_tokens api_get_enrollment_token "
            "api_revoke_enrollment_token enrollment_state"), dict(
        database=db, datetime=Clock, _audit=AsyncMock(), FLEET_API_KEY=fixture.get("configured", False),
        fleet_key=NS(env_key=lambda: fixture.get("from_env", False)),
        enrollment=definitions("enrollment.py", "_NAME InvalidField check_name"),
    )


def supporter_routes(fixture, **bindings):
    # The only stored input is a presence label. The verification boundary supplies
    # public observations, and the original view() decides which fields are shown.
    observation = fixture.get("initial")
    present = AsyncMock(return_value="present" if observation else None)

    def remove(_):
        present.return_value = None

    def verified(label):
        if label != "present" or not observation or not observation["verified"]:
            return None
        name = profile.tidy_name(observation.get("name", ""))[:profile.MAX_NAME_CHARS] or None
        return NS(name=name, issued=observation["issued"])

    profile = definitions("supporter_key.py", "view tidy_name MAX_NAME_CHARS", verify=verified,
                          unicodedata=unicodedata)
    profile.verify = verified
    profile.CONFIG_KEY = "preference"
    db = NS(get_config=present, delete_config_keys=AsyncMock(side_effect=remove),
            add_audit_event=AsyncMock())
    definitions("routers/supporter.py", "_audit_change _view api_get_supporter_key api_put_supporter_key "
                "api_delete_supporter_key", supporter_key=profile, database=db, **bindings)


def specs(constructor):
    # Keep source order and limits, without evaluating service locations or callbacks.
    for node in source("ip_quality.py"):
        if isinstance(node, ast.AnnAssign) and isinstance(node.value, ast.DictComp):
            for call in node.value.generators[0].iter.elts:
                if isinstance(call, ast.Call) and getattr(call.func, "id", None) == constructor:
                    yield call.args


def score_routes(fixture, **bindings):
    from app import egress

    labels = {"exit-blue", "exit-mobile", "exit-green", "exit-amber", "exit-violet", "exit-unknown"}
    public = NS(public_ip=lambda value: value if value in labels else None,
                normalise_network_type=egress.normalise_network_type,
                RESIDENTIAL=egress.RESIDENTIAL, HOSTING=egress.HOSTING)
    lists = {a[0].value: NS(id=a[0].value, source=a[-1].value) for a in specs("ListSpec")}
    sources = {a[0].value: NS(host=f"source-{a[0].value}", cap_keyless=a[2].value, cap_keyed=a[3].value)
               for a in specs("Source")}
    absent = NS(is_file=lambda: False)
    quality = definitions("ip_quality.py", "MODES DEFAULT_MODE CONFIG_KEY KEY_CONFIG mode shared_hint score "
                          "_merge _clamp band_score PENALTY lists_status source_status",
                          egress=public, LISTS=lists, list_path=lambda _: absent, cache_path=lambda: absent)
    quality.SOURCES = sources
    quality.config_version = lambda: 0
    quality.custom_host = lambda: ""
    quality.note_config = Mock()
    quality.queue = Mock()

    async def scores(items, config, **kwargs):
        # Score the worker hint and absence of other observations in the source.
        # The Rust fixture's historical assessment is never a reference response.
        return {label: quality.score(label, local=None, answers=None, hint=hint,
                                     current_mode=quality.mode(config), now=0) for label, hint in items.items()}

    quality.scores = scores
    geo = definitions("ipgeo.py", "status", db_path=lambda: absent, source_url=lambda: "")
    db = NS(list_workers=AsyncMock(return_value=fixture.get("workers", [])),
            list_proxies=AsyncMock(return_value=fixture.get("proxies", [])),
            get_config=AsyncMock(return_value=fixture.get("config", {})))
    definitions("routers/ip_checks.py", "_info _is_phone known_egresses_split known_egresses RefreshBody "
                "api_ip_scores api_ip_scores_refresh api_ip_checks",
                egress=public, ip_quality=quality, ipgeo=geo, database=db, **bindings)


def application(scenario):
    from app import base_path

    app = FastAPI(openapi_url=None)
    auth = definitions("auth.py", "require_role")
    auth.get_current_user = lambda request: request.app.state.caller
    deps = definitions("deps.py", "_require_auth_api _refuse_fleet_key _require_owner", auth=auth)
    names, extra = "", {}
    if scenario.group == "score-history":
        score_routes(scenario.fixture, router=app, deps=deps)
    elif scenario.group == "supporter":
        supporter_routes(scenario.fixture, router=app, deps=deps)
    else:
        prepare = {"proxy-directory": proxy_inputs, "compose": compose_inputs,
                   "identity-metadata": identity_inputs, "enrollment": enrollment_inputs}
        names, extra = prepare[scenario.group](scenario.fixture)
    definitions("main.py", "_validation_error_handler _json_safe " + names,
                app=app, auth=auth, base_path=base_path, **vars(deps), **extra)
    return app


async def observe(scenarios):
    import app

    # The generator only needs the pure init decision for these two public images.
    app.orchestrator = definitions("orchestrator.py", "_OWN_INITS _main_program _brings_own_init")
    replies = []
    for scenario in scenarios:
        api = application(scenario)
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=api, client=("fixture", 0)), base_url="http://fixture.invalid",
            headers={"Accept-Language": "en", "Accept-Encoding": "identity"},
            trust_env=False, follow_redirects=False,
        ) as client:
            for step in scenario.steps:
                api.state.caller = {"uid": 1, "r": step.role} if step.role else None
                response = await client.request(step.method, step.path, json=step.body)
                replies.append([response.status_code, response.headers.get("content-type"), response.content.decode()])
    return replies


if __name__ == "__main__":
    selected = runpy.run_path(str(HERE / "cases.py"))["select"](sys.argv[1], sys.argv[2])
    sys.addaudithook(offline)
    sys.path.insert(0, str(Path.cwd()))
    with redirect_stdout(sys.stderr):
        result = asyncio.run(observe(selected))
    json.dump(result, sys.stdout, allow_nan=False)
