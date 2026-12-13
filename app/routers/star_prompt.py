"""The one-time GitHub star note on the Dashboard.

After the first payout someone confirms with "Yes, I was paid", the Dashboard
shows one small note asking for a star on GitHub. That is the moment the app
has just proved it works. The note shows once per install: its state is one
config value, and a click on the link or on Dismiss ends it for good.

The note links directly to the repository. When local storage is available, the
browser keeps a pending click or dismissal for this base path until the server
accepts it. The dashboard retries on the next load if the request fails.

No module may import main (tests/test_login_rate_limit.py), so main calls
:func:`arm` after a confirmation and includes the router.
"""

from __future__ import annotations

import logging
from typing import Any

from fastapi import APIRouter, HTTPException, Request

from app import database, deps

logger = logging.getLogger(__name__)

router = APIRouter()

#: The config key. Missing: never shown. "armed": show it. "clicked" or
#: "dismissed": done, never again.
STATE_KEY = "star_prompt"
ARMED = "armed"
DONE = ("clicked", "dismissed")


async def arm() -> bool:
    """Arm the note after a confirmed payout, once per install.

    Returns whether the note should show now. Never raises: a failure here
    must not turn a recorded payout into an error.
    """
    try:
        state = await database.get_config(STATE_KEY)
        if state is None:
            # Another confirmation and a dismissal can both finish before this write.
            await database.set_config_if_absent(STATE_KEY, ARMED)
            state = await database.get_config(STATE_KEY)
        return state == ARMED
    except Exception as exc:  # noqa: BLE001 - the payout is already recorded
        logger.warning("Could not arm the star note: %s", exc)
        return False


@router.get("/api/star-prompt")
async def api_star_prompt(request: Request) -> dict[str, Any]:
    """Whether the Dashboard shows the note. Only people who confirm payouts see it."""
    deps._require_writer(request)
    return {"show": await database.get_config(STATE_KEY) == ARMED}


@router.post("/api/star-prompt")
async def api_star_prompt_done(request: Request) -> dict[str, Any]:
    """End the note for this install: the link was clicked or the note dismissed."""
    deps._require_writer(request)
    try:
        body = await request.json()
    except ValueError:
        body = None
    action = body.get("action") if isinstance(body, dict) else None
    if action not in DONE:
        raise HTTPException(status_code=400, detail="action must be clicked or dismissed")
    await database.set_config(STATE_KEY, action)
    return {"show": False}
