"""IP checks API: the per-egress quality score (app/ip_quality.py, docs/ip-quality.md).

Reading scores needs a signed-in user, like the fleet page that shows them.
The settings view and a refresh are owner only. A refresh is a POST: the
session cookie is SameSite=lax and still rides a cross-site GET.

Like the other routers, handlers reach shared state through ``app.deps`` and
``app.database``, never ``app.main``.
"""

from __future__ import annotations

import asyncio
import json
import os
from typing import Any

from fastapi import APIRouter, HTTPException, Request
from pydantic import BaseModel

from app import database, deps, egress, ip_quality, ipgeo
from app.i18n import t

router = APIRouter()


def _info(raw: Any) -> dict[str, Any]:
    if isinstance(raw, dict):
        return raw
    try:
        info = json.loads(raw or "{}")
    except (TypeError, ValueError):
        return {}
    return info if isinstance(info, dict) else {}


def _is_phone(info: dict[str, Any]) -> bool:
    return info.get("device_type") == "android" or str(info.get("os") or "").strip().lower() == "android"


async def known_egresses() -> dict[str, str | None]:
    """Every egress the UI knows: each box's own line (with its hint) and each proxy's exit."""
    hints: dict[str, set[str]] = {}
    for w in await database.list_workers():
        info = _info(w.get("system_info"))
        if _is_phone(info):
            continue
        ip = egress.public_ip(info.get("egress_ip"))
        if ip:
            hints.setdefault(ip, set()).add(egress.normalise_network_type(info.get("egress_network_type")))
    # Boxes on one address that disagree about it: no hint, not the last one read.
    items: dict[str, str | None] = {ip: ip_quality.shared_hint(found) for ip, found in hints.items()}
    for p in await database.list_proxies():
        ip = egress.public_ip((p.get("state") or {}).get("last_exit_ip"))
        if ip and ip not in items:
            items[ip] = None
    return items


@router.get("/api/ip-scores")
async def api_ip_scores(request: Request) -> dict[str, Any]:
    deps._require_auth_api(request)
    config = await database.get_config() or {}
    found = await ip_quality.scores(await known_egresses(), config)
    return {"scores": found, "mode": ip_quality.mode(config)}


class RefreshBody(BaseModel):
    ip: str


@router.post("/api/ip-scores/refresh")
async def api_ip_scores_refresh(request: Request, body: RefreshBody) -> dict[str, Any]:
    """Queue a lookup for one known egress now, and return what is known so far.

    It skips the 24 h answer cache at most once per address per 10 minutes,
    never a pause, a daily cap or a failure backoff (ip_quality.queue).
    """
    deps._require_owner(request)
    ip = egress.public_ip(body.ip)
    known = await known_egresses()
    # Only an address the fleet uses: this must never become a way to make the
    # UI send any address someone types to a third party.
    if ip is None or ip not in known:
        raise HTTPException(status_code=404, detail=t("api.ipq.unknown_egress"))
    config = await database.get_config() or {}
    ip_quality.note_config(config)
    ip_quality.queue(ip, force=True)
    found = await ip_quality.scores({ip: known[ip]}, config, refresh=False)
    return found[ip]


@router.get("/api/ip-checks")
async def api_ip_checks(request: Request) -> dict[str, Any]:
    """What Settings shows: the mode, the lists and their age, each online source and its use today."""
    deps._require_owner(request)
    config = await database.get_config() or {}
    # Each of these opens SQLite files (and source_status takes a lock), so they
    # run in threads: a slow disk must not stall the event loop.
    used, lists, network_table = await asyncio.gather(
        asyncio.to_thread(ip_quality.source_status),
        asyncio.to_thread(ip_quality.lists_status),
        asyncio.to_thread(ipgeo.status),
    )
    sources = []
    for sid, src in ip_quality.SOURCES.items():
        key_set = bool(str(config.get(ip_quality.KEY_CONFIG[sid]) or "").strip())
        sources.append(
            {
                "id": sid,
                "host": src.host,
                "key_set": key_set,
                "key_required": src.cap_keyless == 0,
                "daily_cap": src.cap_keyed if key_set else src.cap_keyless,
                "used_today": used.get(sid, {}).get("used_today", 0),
                "paused_for": used.get(sid, {}).get("paused_for", 0),
            }
        )
    env = os.getenv("CASHPILOT_IP_CHECKS", "").strip().lower()
    return {
        "mode": ip_quality.mode(config),
        "mode_from_env": env in ip_quality.MODES,
        "lists": lists,
        "network_table": network_table,
        "sources": sources,
        "custom_host": ip_quality.custom_host(),
    }
