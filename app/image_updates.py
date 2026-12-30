"""Automatic app image updates (UI side).

Every catalog earner image the worker can deploy is pinned by digest
(``tests/test_catalog_image_pins.py`` fails when one is not), and a
CashPilotClub release moves those pins. This check is for the copies that
still run a tag (``:latest``, ``:lite``, no tag): a custom service or an
image the owner set by hand. The provider ships a new build under the same
tag. A copy deployed before its catalog entry was pinned is checked and
reported, but never updated by itself: its redeploy would run the pinned
digest, so the blocker skips it. Before this, such an earner got a new build
only when its owner redeployed it.

How it works, once a day at the owner's hour, one box at a time per worker:

1. The worker pulls the tag its copies run and says whether the build moved
   (``POST /api/containers/{slug}/image-check``, orchestrator.check_image).
   The socket proxy lets it pull and inspect images and nothing more, so the
   check is a pull. An unchanged build is a no-op: nothing is recreated.
2. A moved build is either reported ("Notify only") or deployed ("Update
   automatically") through the dashboard's own blank redeploy (main._deploy),
   which rebuilds the container from its deployment record: env, volumes,
   identity, network and fence, runtime, labels and limits all come from the
   same code a manual Redeploy runs. Only a copy the redeploy would rebuild
   exactly as it runs (no drift, the same image reference, running, direct)
   is updated by itself.
3. The worker watches the new container for SETTLE_SECONDS before it removes
   the old one (orchestrator.deploy_raw ``settle_seconds``). One that stops,
   restarts, turns unhealthy or logs a catalog failure signal is undone: the
   old container, with its old image, runs again. That build is then held:
   it is never tried again on that box, only a newer one is, so a build that
   fails after every recreate cannot loop. When the old container does not
   start again either, the result is ``restore_failed``: the build is held
   the same way and the owner is told the service needs them.

Images pinned by digest in the catalog are not checked: a CashPilot release
moves them.
"""

from __future__ import annotations

import asyncio
import itertools
import json
import logging
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from datetime import datetime
from typing import Any

logger = logging.getLogger(__name__)

CONFIG_KEY = "image_updates"
OFF, NOTIFY, AUTO = "off", "notify", "auto"
MODES = (OFF, NOTIFY, AUTO)
#: The local hour the daily check runs at, unless the owner picks another.
DEFAULT_HOUR = 4
#: How long a new container must stay healthy before the old one is removed.
SETTLE_SECONDS = 120
#: The pause after each real update on a box, so updates are spread out.
GAP_SECONDS = 60
#: The worker feature that says it takes the check and settle_seconds.
FEATURE = "image_updates"

#: Results kept in the image_updates table.
UPDATED, ROLLED_BACK, FAILED, AVAILABLE, SKIPPED = "updated", "rolled_back", "failed", "available", "skipped"
#: The new build failed its check and the old container did not start again.
RESTORE_FAILED = "restore_failed"
RESULTS = (UPDATED, ROLLED_BACK, FAILED, AVAILABLE, SKIPPED, RESTORE_FAILED)
#: The results that hold a build back on that box for good.
HOLDS = (ROLLED_BACK, RESTORE_FAILED)


def default_settings(fresh_install: bool) -> dict[str, Any]:
    """What an install starts with: a new one updates by itself, an upgraded one is offered it."""
    if fresh_install:
        return {"mode": AUTO, "hour": DEFAULT_HOUR}
    return {"mode": OFF, "hour": DEFAULT_HOUR, "offer": True}


def parse_settings(raw: Any) -> dict[str, Any]:
    """The stored settings, with anything unreadable replaced by a safe value (off)."""
    try:
        data = json.loads(raw) if isinstance(raw, str) else (raw if isinstance(raw, dict) else {})
    except ValueError:
        data = {}
    if not isinstance(data, dict):
        data = {}
    mode = data.get("mode") if data.get("mode") in MODES else OFF
    hour = data.get("hour")
    hour = hour if isinstance(hour, int) and not isinstance(hour, bool) and 0 <= hour <= 23 else DEFAULT_HOUR
    workers = _overrides(data.get("workers"))
    services = _overrides(data.get("services"))
    out: dict[str, Any] = {"mode": mode, "hour": hour, "workers": workers, "services": services}
    if data.get("offer") is True:
        out["offer"] = True
    if isinstance(data.get("last_run"), str):
        out["last_run"] = data["last_run"]
    return out


def _overrides(raw: Any) -> dict[str, str]:
    """The valid entries of one override map; anything that is not a map is none."""
    if not isinstance(raw, dict):
        return {}
    return {str(k): v for k, v in raw.items() if isinstance(v, str) and v in MODES}


def effective_mode(settings: dict[str, Any], worker_id: int, slug: str) -> str:
    """The mode for one service on one box: the service's own, else the box's, else the fleet's."""
    return (
        settings.get("services", {}).get(slug)
        or settings.get("workers", {}).get(str(worker_id))
        or settings.get("mode")
        or OFF
    )


def due(settings: dict[str, Any], now: datetime) -> bool:
    """Whether the daily run should start now: the owner's hour has come and today's run has not happened."""
    return now.hour >= settings.get("hour", DEFAULT_HOUR) and settings.get("last_run") != now.date().isoformat()


def anything_on(settings: dict[str, Any]) -> bool:
    """Whether any service on any box could be checked: not every choice is off."""
    return any(m != OFF for m in (settings.get("mode"), *settings["workers"].values(), *settings["services"].values()))


@dataclass
class Hooks:
    """What a run needs from the dashboard (app/main.py), passed in so this module stays testable."""

    #: Ask the worker to check: (worker_id, slug) -> the worker's answer.
    check: Callable[[int, str], Awaitable[dict[str, Any]]]
    #: Why the dashboard will not update this service by itself, or "" when it may.
    blocker: Callable[[int, str, dict[str, Any]], Awaitable[str]]
    #: Run the blank redeploy with the check period: (worker_id, slug, expected containers, checked image ID)
    #: -> the deploy's answer.
    deploy: Callable[[int, str, dict[str, str], str], Awaitable[dict[str, Any]]]
    #: Write one result row.
    record: Callable[..., Awaitable[None]]
    #: Whether a row with this result already names this new image on this box.
    seen: Callable[[int, str, str, tuple[str, ...]], Awaitable[bool]]
    #: Sleep between updates (asyncio.sleep, replaced in tests).
    sleep: Callable[[float], Awaitable[Any]] = asyncio.sleep
    #: The newest row of this service on this box, or None: the one the bell shows.
    latest: Callable[[int, str], Awaitable[dict[str, Any] | None]] | None = None
    #: The choice saved now for this service on this box, read before each check, or None to use the run's.
    mode: Callable[[int, str], Awaitable[str]] | None = None


class DeployRefused(Exception):
    """The deploy did not go through.

    ``rolled_back`` when the worker undid an update whose new build failed its
    check: that build is held. ``restore_failed`` when the old container did not
    start again: the owner is needed, with or without ``rolled_back``.
    ``changed`` when the worker replaced the container and put the old one back
    without judging the build: the box pauses, and the build is tried again the
    next day. Any other refusal changed nothing and is tried again the next day.
    """

    def __init__(self, message: str, *, rolled_back: bool, restore_failed: bool = False, changed: bool = False) -> None:
        super().__init__(message)
        self.rolled_back = rolled_back
        self.restore_failed = restore_failed
        self.changed = changed


class ModeChanged(Exception):
    """The owner chose another mode for the service while its check ran: nothing is deployed."""

    def __init__(self, mode: str) -> None:
        super().__init__(mode)
        self.mode = mode


#: Rows of a deploy that changed a container, which could not be written yet,
#: by (worker_id, slug, new image ID, result, attempt): the row's facts. One per
#: attempt, so two never overwrite each other. A hold among them keeps its
#: build held in this process while each check tries the write again.
_unsaved_rows: dict[tuple[int, str, str, str, int], dict[str, str]] = {}
_attempts = itertools.count()


async def _record_change(hooks: Hooks, worker_id: int, slug: str, result: str, facts: dict[str, str]) -> None:
    """Write the row of a deploy that changed a container. Never raises: a row that fails waits for a later check."""
    key = (worker_id, slug, facts["new_image"], result, next(_attempts))
    _unsaved_rows[key] = facts
    # Behind any older row of this service still unsaved, so the rows reach the
    # database in the order they happened and the newest one is the latest result.
    await _flush_rows(hooks, worker_id, slug)


async def _write_row(hooks: Hooks, key: tuple[int, str, str, str, int]) -> bool:
    worker_id, slug, _, result, _ = key
    try:
        await hooks.record(worker_id, slug, result, **_unsaved_rows[key])
    except Exception as exc:  # noqa: BLE001 - kept in memory, written on a later check
        logger.warning("Could not save the %s row of %s on worker %s yet: %s", result, slug, worker_id, exc)
        return False
    _unsaved_rows.pop(key, None)
    return True


async def _flush_rows(hooks: Hooks, worker_id: int, slug: str) -> int:
    """Write the unsaved rows of this service on this box, oldest first, whatever the tag names now. How many.

    It stops at the first write that fails: a newer row is never written before an older one.
    """
    written = 0
    for key in sorted((k for k in _unsaved_rows if k[:2] == (worker_id, slug)), key=lambda k: k[4]):
        if not await _write_row(hooks, key):
            break
        written += 1
    return written


async def flush_all(hooks: Hooks) -> int:
    """Write every row still unsaved; how many were. Each scheduled tick runs it, even with every app Off. Never raises."""
    written = 0
    for worker_id, slug in sorted({k[:2] for k in _unsaved_rows}):
        written += await _flush_rows(hooks, worker_id, slug)
    return written


async def _record_now(hooks: Hooks, worker_id: int, slug: str, result: str, facts: dict[str, str]) -> bool:
    """Write a row of a check that changed no container, never ahead of an older unsaved row of this service.

    Behind one that still cannot be saved, a notice (AVAILABLE, SKIPPED) is
    not written: the next check announces it again. A FAILED row is not, so it
    waits in memory behind the older rows (_record_change). False when the
    row was left for later: a notice not written must not answer the bell.
    """
    await _flush_rows(hooks, worker_id, slug)
    if any(k[:2] == (worker_id, slug) for k in _unsaved_rows):
        if result == FAILED:
            await _record_change(hooks, worker_id, slug, result, facts)
        return False
    await hooks.record(worker_id, slug, result, **facts)
    return True


async def _announced(hooks: Hooks, worker_id: int, slug: str, new_id: str, result: str) -> bool:
    """Whether the bell already names this build with this result: the service's newest row does.

    An older row of the same build is not enough. After the tag went back to it,
    the newest row can name another build, and the bell shows the newest row.
    """
    if hooks.latest is None:
        return await hooks.seen(worker_id, slug, new_id, (result,))
    row = await hooks.latest(worker_id, slug)
    return bool(row) and row.get("result") == result and row.get("new_image") == new_id


async def _needs_owner(hooks: Hooks, worker_id: int, slug: str) -> bool:
    """Whether this service's latest result on this box is a restore failure: an update left it down."""
    keys = [k for k in _unsaved_rows if k[:2] == (worker_id, slug)]
    if keys:
        return max(keys, key=lambda k: k[4])[3] == RESTORE_FAILED
    if hooks.latest is None:
        return False
    row = await hooks.latest(worker_id, slug)
    return bool(row) and row.get("result") == RESTORE_FAILED


def _short(digest: str) -> str:
    return digest.split(":", 1)[-1][:12] if digest else ""


async def update_service(hooks: Hooks, worker_id: int, slug: str, mode: str) -> str:
    """Check one service on one box and act on the mode. Returns what happened, for the log and the tests."""
    await _flush_rows(hooks, worker_id, slug)
    if mode == OFF:
        return "off"
    answer = await hooks.check(worker_id, slug)
    if not answer.get("floating"):
        return "pinned"
    latest = answer.get("latest") or {}
    new_id, new_digest = str(latest.get("id") or ""), str(latest.get("digest") or "")
    copies = [c for c in answer.get("containers") or [] if isinstance(c, dict)]
    if not new_id or not copies:
        return "unknown"
    # A copy that runs under its set-aside name (orchestrator.check_image
    # "set_aside") has not got its name back. An older worker does not say.
    if any(c.get("status") != "running" or c.get("set_aside") for c in copies) and await _needs_owner(
        hooks, worker_id, slug
    ):
        # An update left it down and the owner has not started it yet: its
        # "Needs you" row stays the latest, and nothing is announced over it.
        return "needs_owner"
    stale = [c for c in copies if c.get("image_id") != new_id]
    if not stale:
        return "current"
    old_id, old_digest = str(stale[0].get("image_id") or ""), str(stale[0].get("digest") or "")
    facts = {"old_image": old_id, "new_image": new_id, "old_digest": old_digest, "new_digest": new_digest}
    # A build that already failed here is never tried again; a newer one is.
    if any(k[:3] == (worker_id, slug, new_id) and k[3] in HOLDS for k in _unsaved_rows):
        return "held"
    if await hooks.seen(worker_id, slug, new_id, HOLDS):
        return "held"
    if mode == NOTIFY:
        if not await _announced(hooks, worker_id, slug, new_id, AVAILABLE) and not await _record_now(
            hooks, worker_id, slug, AVAILABLE, facts
        ):
            # Not written: the bell keeps what it shows, and the next check announces it.
            return "deferred"
        return "available"
    why = await hooks.blocker(worker_id, slug, answer)
    if not why and any(c.get("status") != "running" for c in copies):
        why = "not every copy of it is running, and an update would start it"
    if not why and any(c.get("set_aside") for c in copies):
        why = "a copy of it runs under its set-aside name (-replaced), so give it back its name first"
    if not why and len(copies) > 1:
        # Copies are replaced one by one, so a later copy that fails would leave
        # the box running two builds of it under one undone result.
        why = f"it runs {len(copies)} copies here, and only a single copy is updated by itself"
    if why:
        if not await _announced(hooks, worker_id, slug, new_id, SKIPPED) and not await _record_now(
            hooks, worker_id, slug, SKIPPED, {**facts, "detail": why}
        ):
            return "deferred"
        return "skipped"
    expected = {str(c.get("instance") or 1): str(c.get("container_id") or "") for c in copies}
    try:
        # The checked build, and only it: a tag that moved since is refused by
        # the worker, so the build undone and held is the one named here.
        result = await hooks.deploy(worker_id, slug, expected, new_id)
    except ModeChanged as exc:
        if exc.mode != NOTIFY:
            return "off"
        # Notify only now: the build is announced as Notify only announces it.
        if not await _announced(hooks, worker_id, slug, new_id, AVAILABLE) and not await _record_now(
            hooks, worker_id, slug, AVAILABLE, facts
        ):
            return "deferred"
        return "available"
    except DeployRefused as exc:
        result = RESTORE_FAILED if exc.restore_failed else ROLLED_BACK
        if exc.rolled_back:
            await _record_change(hooks, worker_id, slug, result, {**facts, "detail": str(exc)})
            return result
        if exc.restore_failed:
            # The owner is needed, but nobody judged the build: no image ID, so no hold.
            await _record_change(hooks, worker_id, slug, RESTORE_FAILED, {**facts, "new_image": "", "detail": str(exc)})
            return result
        if exc.changed:
            # Replaced and put back, build not judged: tried again the next day, after a pause.
            await _record_change(hooks, worker_id, slug, FAILED, {**facts, "detail": str(exc)})
            return "unverified"
        await _record_now(hooks, worker_id, slug, FAILED, {**facts, "detail": str(exc)})
        return "failed"
    done = result.get("image_update") if isinstance(result.get("image_update"), dict) else {}
    kept = str(done.get("old_kept") or "")
    detail = f"The old image stays on disk: {kept}." if kept else ""
    await _record_change(
        hooks, worker_id, slug, UPDATED, {**facts, "detail": detail, "new_image": str(done.get("new_image") or new_id)}
    )
    logger.info("Updated %s on worker %s from %s to %s", slug, worker_id, _short(old_digest), _short(new_digest))
    return "updated"


async def run_worker(hooks: Hooks, settings: dict[str, Any], worker_id: int, slugs: list[str]) -> dict[str, str]:
    """Check each service on one box in turn; a pause follows each real update. Never raises."""
    outcomes: dict[str, str] = {}
    for slug in slugs:
        try:
            # Saved now, not when the run began: an app the owner turned Off
            # while an earlier one ran its check period is not checked.
            mode = await hooks.mode(worker_id, slug) if hooks.mode else effective_mode(settings, worker_id, slug)
            outcomes[slug] = await update_service(hooks, worker_id, slug, mode)
        except Exception as exc:  # noqa: BLE001 - one service's failure never stops the others
            logger.warning("Image check of %s on worker %s failed: %s", slug, worker_id, exc)
            outcomes[slug] = "error"
        if outcomes[slug] in ("updated", "unverified", ROLLED_BACK, RESTORE_FAILED):
            await hooks.sleep(GAP_SECONDS)
    return outcomes
