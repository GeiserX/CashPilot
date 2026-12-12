"""Settings > About: the optional supporter key (app/supporter_key.py).

Owner only, like the whole Settings page. The key is checked offline and only
decides whether About shows a thank-you mark; nothing else reads it.
"""

from __future__ import annotations

import logging
from typing import Any

from fastapi import APIRouter, HTTPException, Request

from app import database, deps, supporter_key
from app.i18n import t

router = APIRouter()
logger = logging.getLogger(__name__)


async def _audit_change(action: str, user: dict[str, Any]) -> None:
    try:
        await database.add_audit_event(action, supporter_key.CONFIG_KEY, "ok", actor=user)
    except Exception as exc:  # noqa: BLE001 - the change is already committed
        logger.warning("Could not write supporter key audit event %s (%s)", action, type(exc).__name__)


async def _view() -> dict[str, Any]:
    stored = await database.get_config(supporter_key.CONFIG_KEY)
    return supporter_key.view(stored if isinstance(stored, str) else None)


@router.get("/api/supporter-key")
async def api_get_supporter_key(request: Request) -> dict[str, Any]:
    deps._require_owner(request)
    return await _view()


@router.put("/api/supporter-key")
async def api_put_supporter_key(request: Request) -> dict[str, Any]:
    user = deps._require_owner(request)
    try:
        body = await request.json()
    except ValueError:
        body = None
    key = body.get("key") if isinstance(body, dict) else None
    if supporter_key.verify(key) is None:
        raise HTTPException(status_code=400, detail=t("api.supporter_key_invalid"))
    await database.set_config(supporter_key.CONFIG_KEY, supporter_key.normalize(key))
    await _audit_change("supporter_key_saved", user)
    return await _view()


@router.delete("/api/supporter-key")
async def api_delete_supporter_key(request: Request) -> dict[str, Any]:
    user = deps._require_owner(request)
    await database.delete_config_keys([supporter_key.CONFIG_KEY])
    await _audit_change("supporter_key_removed", user)
    return await _view()
