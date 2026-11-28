"""Settings > Notifications: what interrupts the household, and when.

``GET /api/notifications`` and ``PUT /api/notifications`` are owner only, like
the whole Settings page. The choices apply to everyone who uses this CashPilot,
as reminder mutes do. The rules are app/notify_prefs.py.

No module may import main (tests/test_login_rate_limit.py), so main hands in
``now``: the owner's local time, the one quiet hours are judged in.
"""

from __future__ import annotations

import json
from collections.abc import Awaitable, Callable
from datetime import datetime
from typing import Any

from fastapi import APIRouter, HTTPException, Request

from app import database, deps, notify, notify_prefs

router = APIRouter()

#: Set by app.main: the local now quiet hours use.
now: Callable[[], Awaitable[datetime]] | None = None


async def _view() -> dict[str, Any]:
    local = await now() if now else None
    return {
        "settings": notify_prefs.current(),
        "groups": [
            {"id": g.id, "family": g.family, "bell": g.bell, "label": g.label(), "example": g.example()}
            for g in notify_prefs.GROUPS
        ],
        # Names only: a channel's address and token never leave the server.
        "channels": notify.configured_targets(),
        "timezone": str(local.tzinfo) if local else "UTC",
        "quiet_now": notify_prefs.in_quiet_hours(local) if local else False,
    }


@router.get("/api/notifications")
async def api_get_notifications(request: Request) -> dict[str, Any]:
    deps._require_owner(request)
    return await _view()


@router.put("/api/notifications")
async def api_put_notifications(request: Request) -> dict[str, Any]:
    user = deps._require_owner(request)
    try:
        body = await request.json()
        settings = notify_prefs.normalize(body)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    await database.set_config(notify_prefs.CONFIG_KEY, json.dumps(settings, sort_keys=True))
    notify_prefs.set_current(settings)
    await database.add_audit_event("notifications_saved", "notifications", "ok", actor=user)
    return await _view()
