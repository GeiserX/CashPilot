"""Settings > About: the optional supporter key (app/supporter_key.py).

Owner only, like the whole Settings page. The key is checked offline and only
decides whether About shows a thank-you mark; nothing else reads it.
"""

from __future__ import annotations

from typing import Any

from fastapi import APIRouter, HTTPException, Request

from app import database, deps, supporter_key
from app.i18n import t

router = APIRouter()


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
    await database.add_audit_event("supporter_key_saved", "supporter_key", "ok", actor=user)
    return await _view()


@router.delete("/api/supporter-key")
async def api_delete_supporter_key(request: Request) -> dict[str, Any]:
    user = deps._require_owner(request)
    await database.delete_config_keys([supporter_key.CONFIG_KEY])
    await database.add_audit_event("supporter_key_removed", "supporter_key", "ok", actor=user)
    return await _view()
