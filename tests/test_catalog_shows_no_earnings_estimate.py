"""Nothing CashPilot serves shows or carries the catalog's monthly earnings estimate.

What a service pays changes too often for a fixed "$low-$high / month" to stay
true, so the UI does not show one and the server does not build or send one.
The catalog YAML and its schema keep the ``earnings.monthly_low``,
``monthly_high`` and ``per`` fields for now, and ``catalog.get_services()``
still holds them. ``catalog.localized_service``, the copy every services route
sends, leaves them out. What the user's own nodes report (balances, history,
machine economics) is not this estimate and is not affected.

Three checks:

* no browser script or template reads the fields;
* no server module reads them, except the one line in ``app/catalog.py`` that
  names them so the served copy can leave them out;
* the services API sends neither the fields nor anything built from them.
"""

from __future__ import annotations

import json
import re
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import AsyncMock, patch

import pytest
from fastapi.testclient import TestClient

from app import catalog, main

ROOT = Path(__file__).resolve().parents[1]
OWNER = {"uid": 1, "u": "admin", "r": "owner"}

# monthly_low / monthly_high in any form, and the estimate's unit, earnings.per
# (also earnings?.per, earnings['per'] and earnings.get("per")).
ESTIMATE = re.compile(
    r"""monthly_(?:low|high)"""
    r"""|earnings\??\.per\b"""
    r"""|earnings\b[^\n]*(?:\[|\.get\()\s*['"]per['"]"""
)
# The one server line allowed to name the fields: the list the served copy drops.
DEFINITION = re.compile(r"""^ESTIMATE_FIELDS = \("monthly_low", "monthly_high", "per"\)$""")


def _hits(paths: list[Path], allowed=lambda path, line: False) -> list[str]:
    found = []
    for path in paths:
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if ESTIMATE.search(line) and not allowed(path, line):
                found.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()[:120]}")
    return found


def test_no_ui_source_reads_the_catalog_earnings_estimate():
    paths = sorted((ROOT / "app/static/js").glob("*.js"))
    paths += [p for p in sorted((ROOT / "app/templates").rglob("*")) if p.is_file()]
    found = _hits(paths)
    assert not found, (
        "the UI reads the catalog's earnings estimate again; it goes stale, so it must not be shown:\n"
        + "\n".join(found)
    )


def test_no_server_module_builds_anything_from_the_estimate():
    paths = sorted((ROOT / "app").rglob("*.py"))
    found = _hits(paths, lambda path, line: path == ROOT / "app/catalog.py" and DEFINITION.match(line))
    # The list of fields is for leaving them out, nothing else.
    for path in paths:
        if path == ROOT / "app/catalog.py":
            continue
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if "ESTIMATE_FIELDS" in line:
                found.append(f"{path.relative_to(ROOT)}:{number}: {line.strip()[:120]}")
    assert not found, (
        "the server reads the catalog's earnings estimate again; it goes stale, so nothing may be built from it:\n"
        + "\n".join(found)
    )


def test_the_guard_sees_every_form_of_the_estimate():
    for line in (
        "svc.earnings.monthly_low",
        "{{ service.earnings.monthly_high }}",
        "per: svc.earnings.per || 'month'",
        "svc.earnings?.per",
        "service.earnings['per']",
        'lo, hi = earnings.get("monthly_low"), earnings.get("monthly_high")',
        'unit = earnings.get("per")',
    ):
        assert ESTIMATE.search(line), line
    for line in ("perNode", "earnings.period", "earnings per day", "svc.earnings.notes", 'earnings.get("notes")'):
        assert not ESTIMATE.search(line), line


@asynccontextmanager
async def _noop_lifespan(a):
    yield


def _get(path: str):
    with (
        patch.object(main.app.router, "lifespan_context", _noop_lifespan),
        patch("app.main.auth.get_current_user", return_value=OWNER),
        patch("app.main.database.get_deployments", new_callable=AsyncMock, return_value=[]),
        patch("app.main._get_all_worker_containers", new_callable=AsyncMock, return_value=[]),
        patch("app.main.database.get_custom_images", new_callable=AsyncMock, return_value={}),
        patch("app.main.database.list_worker_specs", new_callable=AsyncMock, return_value=[]),
        TestClient(main.app, raise_server_exceptions=False) as c,
    ):
        response = c.get(path)
    assert response.status_code == 200, response.text
    return response.json()


def _keys(node) -> set[str]:
    if isinstance(node, dict):
        return set(node) | {k for v in node.values() for k in _keys(v)}
    if isinstance(node, list):
        return {k for v in node for k in _keys(v)}
    return set()


# A service whose catalog entry has a range, so there is something to leak.
WITH_RANGE = next(
    s["slug"]
    for s in catalog.get_services()
    if (s.get("earnings") or {}).get("monthly_high") and (s.get("earnings") or {}).get("per")
)


@pytest.mark.parametrize("path", ["/api/services", "/api/services/available", f"/api/services/{WITH_RANGE}"])
def test_the_services_api_sends_no_estimate(path):
    body = _get(path)
    services = body if isinstance(body, list) else [body]
    assert any(s.get("slug") == WITH_RANGE for s in services)
    keys = _keys(body)
    assert not keys & {"monthly_low", "monthly_high"}, sorted(keys & {"monthly_low", "monthly_high"})
    # Nothing built from the range under another name either: an estimate, an
    # expected or projected figure, a low/high pair.
    built = sorted(k for k in keys if re.search(r"estimate|expected|projected|monthly", k, re.IGNORECASE))
    assert not built, built
    for svc in services:
        earnings = svc.get("earnings")
        if isinstance(earnings, dict):
            assert not set(earnings) & {"per", "low", "high"}, (svc["slug"], earnings)
    # And no "$low-$high" text from the catalog's own numbers.
    text = json.dumps(body)
    for svc in catalog.get_services():
        e = svc.get("earnings") or {}
        if e.get("monthly_high"):
            assert f"{e.get('monthly_low')}-{e['monthly_high']} / {e.get('per')}" not in text, svc["slug"]


def test_the_catalog_itself_keeps_the_fields():
    """The YAML and the loaded catalog keep them; only what is served drops them."""
    earnings = catalog.get_service(WITH_RANGE)["earnings"]
    assert {"monthly_low", "monthly_high", "per"} <= set(earnings)


@pytest.mark.parametrize("locale", ["en", "es"])
def test_localized_service_removes_only_the_estimate(locale):
    earnings = {"monthly_low": 0, "monthly_high": 7, "per": "device", "currency": "USD", "notes": "Paid weekly."}
    service = {"slug": "demo", "earnings": earnings.copy()}

    served = catalog.localized_service(service, locale)

    assert served["earnings"] == {"currency": "USD", "notes": "Paid weekly."}
    assert service["earnings"] == earnings
