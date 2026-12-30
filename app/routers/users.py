"""User management routes (list, role update, delete) — owner only.

The change-password routes (Task 4 / H4) deliberately stay in ``app.main`` to
avoid the direct-import problem. Handlers reference shared state through
``app.main`` so test patches on ``app.database.*`` continue to land.
"""

from __future__ import annotations

import time
from typing import Any

from fastapi import APIRouter, HTTPException, Request
from pydantic import BaseModel

from app import auth as auth_module
from app import database, deps, step_up
from app.i18n import t

router = APIRouter()


def _is_signed_in_user(user: dict[str, Any]) -> bool:
    """A real account's session, not the admin API key (which resolves to uid 0)."""
    uid = user.get("uid")
    return isinstance(uid, int) and not isinstance(uid, bool) and uid > 0


@router.get("/api/users")
async def api_list_users(request: Request) -> list[dict[str, Any]]:
    deps._require_owner(request)
    return await database.list_users()


class UserRoleUpdate(BaseModel):
    role: str
    # The signed-in owner's password, needed to make somebody an owner.
    step_up_password: str | None = None


@router.patch("/api/users/{user_id}")
async def api_update_user_role(request: Request, user_id: int, body: UserRoleUpdate) -> dict[str, str]:
    current = deps._require_owner(request)
    if body.role not in ("viewer", "writer", "owner"):
        raise HTTPException(status_code=400, detail=t("api.role_must_viewer_writer_owner"))
    user = await database.get_user_by_id(user_id)
    if not user:
        raise HTTPException(status_code=404, detail=t("api.user_not_found"))
    if body.role == "owner" and not _is_signed_in_user(current):
        # The admin API key must not mint an owner: an owner session reads the
        # claimable device ids and passes the password step-ups, which the key
        # alone is refused (issue #740). Promote someone from the dashboard.
        raise HTTPException(status_code=403, detail=t("api.sign_dashboard_owner_make_someone"))
    if body.role == "owner":
        await deps.confirm_owner(request, body.step_up_password, action=step_up.ACTION_MAKE_OWNER, user_id=user_id)
    if current["uid"] == user_id and body.role != "owner":
        raise HTTPException(status_code=400, detail=t("api.cannot_demote_yourself"))
    if user["role"] == "owner" and body.role != "owner":
        all_users = await database.list_users()
        owner_count = sum(1 for u in all_users if u["role"] == "owner")
        if owner_count <= 1:
            raise HTTPException(status_code=400, detail=t("api.cannot_remove_last_owner"))
    # Revoke outstanding sessions BEFORE applying the role change, so there is no
    # window where the demotion has committed but the old higher-privilege cookie
    # is still valid (a crash between the two writes must not leave it usable).
    # Persist the revocation durably (survives a UI restart) AND bump the in-memory
    # epoch (immediate effect); a fresh login re-mints a token with the new role.
    revoked_at = time.time()
    await database.revoke_user_sessions(user_id, revoked_at)
    auth_module.set_user_pwd_epoch(user_id, revoked_at)
    await database.update_user_role(user_id, body.role)
    return {"status": "updated"}


@router.delete("/api/users/{user_id}")
async def api_delete_user(request: Request, user_id: int) -> dict[str, str]:
    current = deps._require_owner(request)
    if current["uid"] == user_id:
        raise HTTPException(status_code=400, detail=t("api.cannot_delete_yourself"))
    user = await database.get_user_by_id(user_id)
    if not user:
        raise HTTPException(status_code=404, detail=t("api.user_not_found"))
    # Revoke outstanding sessions BEFORE deleting the row, so there is never a
    # window where the account is gone but its cookie is still honored. The
    # revocation is keyed by uid with no FK to users, so persisting it ahead of the
    # delete is valid and it outlives the deleted row; it is restored at startup,
    # so the deleted account's still-valid 30-day cookie keeps being rejected
    # across UI restarts instead of regaining access once the in-memory epoch resets.
    revoked_at = time.time()
    await database.revoke_user_sessions(user_id, revoked_at)
    auth_module.set_user_pwd_epoch(user_id, revoked_at)
    await database.delete_user(user_id)
    return {"status": "deleted"}
