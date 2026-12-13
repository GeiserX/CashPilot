"""Emit full response pairs for scenario.json, using c3c833f handler bodies.

Run separately with Python 3.11+ and a local copy of the pinned server. Only
the pure engines and named functions run. No server, framework or adapter is
imported. The real worker, config and database are never opened.
"""

import ast
import asyncio
import json
import sys
from datetime import datetime, timedelta
from pathlib import Path
from types import ModuleType
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock

ROOT = Path(sys.argv[1]) / "app"
CASE = json.loads(Path(__file__).with_name("scenario.json").read_text())
FIX = CASE["fixture"]
NOW = datetime.fromisoformat(FIX["now"])
LOCAL = datetime.fromisoformat(FIX["local_now"])
TEXT = json.loads((ROOT / "i18n/en.json").read_text())
SERVICES = {svc["slug"]: svc for svc in FIX["services"]}
OBS = FIX["observations"]


def t(key, **kwargs):
    return TEXT[key].format(**kwargs)


def pure(name):
    module = ModuleType(name)
    sys.modules[name] = module
    module.t = t
    path = ROOT / f"{name}.py"
    tree = ast.parse(path.read_text())
    tree.body = [node for node in tree.body if not (isinstance(node, ast.ImportFrom) and node.module == "app.i18n")]
    exec(compile(tree, str(path), "exec"), vars(module))
    return module


claims = pure("claims")
obligations = pure("obligations")
state, reminders, log = {}, {}, []


class HTTPException(Exception):
    def __init__(self, status_code, detail):
        self.response = [status_code, {"detail": detail}]


async def put_claim(slug, **values):
    state.setdefault(slug, {}).update(values)


async def put_reminder(slug, rule, **values):
    reminders.setdefault((slug, rule), {}).update(values)


async def add_log(slug, **row):
    log.insert(0, (slug, {k: row[k] for k in ("at", "trigger", "result", "amount", "currency", "detail")}))


async def get_log(slug, limit):
    return [entry for key, entry in log if key == slug][:limit]


async def marks(now, config):
    # This trace has one account, no future rows, and equal times in insertion order.
    result = {}
    for slug, entry in log:
        item = result.setdefault(slug, {"last": entry})
        if entry["result"] in claims.SATISFIED:
            item.setdefault("last_satisfied", entry["at"])
        if entry["result"] == "opened":
            item.setdefault("last_opened", entry["at"])
    return result


async def evaluate():
    facts = {slug: obligations.ServiceFacts() for slug in FIX["in_use"]}
    return obligations.evaluate(FIX["services"], facts, reminders, LOCAL.date()), LOCAL


def account(slug, config):
    return OBS.get(slug, {}).get("account")


async def synthetic(slug, action):
    data = OBS[slug][action]
    out = NS(**data, detail="")
    await handlers["store_status"](slug, out, account(slug, {}))
    return out


def identity(request):
    return {"r": request, "uid": 4}


handlers = dict(
    auth=NS(require_role=lambda user, role: user["r"] == role),
    deps=NS(_require_reader=identity, _require_writer=identity, _require_owner=identity),
    catalog=NS(
        get_service=SERVICES.get, get_services=lambda: FIX["services"], localized_service=lambda svc, locale: svc
    ),
    database=NS(
        add_audit_event=AsyncMock(),
        get_claim_state=AsyncMock(return_value=state),
        set_claim_state=put_claim,
        get_obligation_state=AsyncMock(return_value=reminders),
        set_obligation_action=put_reminder,
        get_config=AsyncMock(return_value={}),
        add_claim_log=add_log,
        get_claim_log=get_log,
    ),
    t=t,
    HTTPException=HTTPException,
    claims=claims,
    obligations=obligations,
    i18n=NS(current=lambda: "en"),
    _now=lambda: NOW,
    _marks=marks,
    login_fingerprint=account,
    has_credentials=lambda slug, config: account(slug, config) is not None,
    _in_use=AsyncMock(return_value=set(FIX["in_use"])),
    _evaluate=evaluate,
    claim_adapters=NS(has_adapter=lambda slug: OBS.get(slug, {}).get("adapter", False)),
    claim_lock=asyncio.Lock(),
    run_adapter=synthetic,
    timedelta=timedelta,
)


def load(name, helpers, constants):
    path = ROOT / "routers" / f"{name}.py"
    tree = ast.parse(path.read_text())
    selected = [ast.ImportFrom(module="__future__", names=[ast.alias(name="annotations")], level=0)]
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and (
            node.name in helpers or node.name.startswith("api_")
        ):
            node.decorator_list = []
            selected.append(node)
        elif isinstance(node, ast.Assign) and getattr(node.targets[0], "id", None) in constants:
            selected.append(node)
    tree.body = selected
    exec(compile(ast.fix_missing_locations(tree), str(path), "exec"), handlers)


load(
    "claims",
    {
        "items",
        "_login_changed",
        "_status_for",
        "_item",
        "record",
        "close_claim_reminders",
        "store_status",
        "_uid",
        "held",
        "_paused",
        "_window_satisfied",
        "_locked_state",
        "pause_on",
    },
    {"MARKS", "CHECK_COOLDOWN", "OFFER_REASONS"},
)
load("obligations", {"_known_rule", "_done_for"}, {"ACTIONS", "SNOOZE_DAYS"})


async def run():
    rows = []
    for role, method, path, body, code, pointer, expected in CASE["requests"]:
        _, _, group, *rest = path.split("/")
        kwargs = {"request": role}
        if rest:
            kwargs["slug"], action = rest
            if group == "obligations":
                fn = "api_obligation_action"
                kwargs["rule"] = action
            else:
                fn = "api_claim" if action == "claim" else "api_claim_" + action
        else:
            fn = "api_" + group
        if body is not None:
            kwargs["body"] = NS(
                days=body.get("days"),
                occurrence=body.get("occurrence"),
                **{k: v for k, v in body.items() if k not in ("days", "occurrence")},
            )
        try:
            pair = [200, await handlers[fn](**kwargs)]
        except HTTPException as error:
            pair = error.response
        actual = pair[1]
        for key in pointer.strip("/").split("/"):
            actual = actual[int(key) if isinstance(actual, list) else key]
        assert (pair[0], actual) == (code, expected), (method, path, pair)
        rows.append(pair)
    print(json.dumps(rows))


asyncio.run(run())
