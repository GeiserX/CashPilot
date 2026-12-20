"""Compare the pinned metrics registry and refresh with inert fixture adapters."""

import ast
import contextlib
import hashlib
import json
import re
import sys
from importlib.metadata import version
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

from prometheus_client import CONTENT_TYPE_LATEST, enable_created_metrics, generate_latest

if version("prometheus-client") != "0.26.0":
    raise ValueError("expected the server lockfile's prometheus-client 0.26.0")

source = Path(sys.argv[1]) / "app" / "metrics.py"
raw = source.read_bytes()
if hashlib.sha256(raw).hexdigest() != "75159d9f895fe2aa344ab2efcb2d47aaaf15a85deb5789be75595357c58a9544":
    raise ValueError("expected app/metrics.py at 1e104ddb")

tree = ast.parse(raw)
tree.body = [
    node
    for node in tree.body
    if getattr(node, "name", None) in {"_init_metrics", "_refresh_gauges", "_normalize_path"}
    or (isinstance(node, ast.Assign) and node.targets[0].id in {"_PATH_SLUG_RE", "_WORKER_ID_RE", "_KNOWN_PREFIXES"})
    or (isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name) and node.target.id == "_REFRESH_TTL")
]
collector = compile(tree, str(source), "exec")


def render(data):
    env = dict(
        contextlib=contextlib,
        re=re,
        _metrics={},
        _last_refresh=-100,
        time=SimpleNamespace(time=lambda: data.get("now", 0)),
    )
    exec(collector, env)
    db = SimpleNamespace(
        list_workers=AsyncMock(return_value=data.get("workers", [])),
        get_earnings_summary=AsyncMock(return_value=data.get("earnings_summary", [])),
        get_deployments=AsyncMock(return_value=data.get("deployments", [])),
        get_health_scores=AsyncMock(return_value=data.get("health_scores", [])),
    )
    app = SimpleNamespace(
        database=db,
        exchange_rates=SimpleNamespace(
            to_usd=lambda amount, currency: amount if currency == "USD" else None,
            UNPRICED_BY_DESIGN=frozenset({"GRASS"}),
        ),
    )
    catalog = SimpleNamespace(get_services=lambda: [None] * data.get("services_available_total", 0))
    with (
        patch.dict(sys.modules, {"app": app, "app.catalog": catalog}),
        patch("time.time", return_value=data.get("created_at", 0)),
    ):
        env["_init_metrics"]()
        metrics = env["_metrics"]
        metrics["build_info"].info({"title": "CashPilotClub", "version": data.get("version", "dev")})
        metrics["uptime_seconds"].set(data.get("uptime_seconds", 0))
        for group, op in (("counters", "inc"), ("observations", "observe")):
            for entry in data.get(group, []):
                metric = metrics[entry["name"]]
                labels = entry.get("labels", {})
                if "path" in labels:
                    labels["path"] = env["_normalize_path"](labels["path"])
                if labels:
                    metric = metric.labels(**labels)
                getattr(metric, op)(entry["value"])
        # The async database stubs complete inline, without an event loop or listener.
        refresh = env["_refresh_gauges"]()
        try:
            refresh.send(None)
        except StopIteration:
            pass
        else:
            raise RuntimeError("unexpected pending I/O in fixture")
        return generate_latest(env["_registry"]).decode()


enable_created_metrics()
json.dump([CONTENT_TYPE_LATEST, [render(row) for row in json.load(sys.stdin)]], sys.stdout)
