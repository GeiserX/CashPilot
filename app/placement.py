"""Where each service runs, read from the workers' own heartbeats.

The ``deployments`` table says what CashPilot once deployed. It does not say
where that service runs today: a container removed by hand, a box rebuilt, or a
deploy that never finished all leave the row behind, and every screen that
reads the row then reports a service that runs nowhere as deployed. The
workers' heartbeats are the only record of what is running now, so this module
answers "where does it run" from them, and "what was CashPilot told is
deployed but no box runs" by comparing the two.

Pure functions over rows the caller already read, so the rules can be tested
without a database or a fleet.
"""

from __future__ import annotations

import json
from datetime import UTC, datetime, timedelta
from typing import Any

from app import proxies
from app.constants import STALE_WORKER_SECONDS


def _json(raw: Any, fallback: Any) -> Any:
    if isinstance(raw, list | dict):
        return raw
    try:
        value = json.loads(raw or "")
    except (TypeError, ValueError):
        return fallback
    return value if isinstance(value, type(fallback)) else fallback


def system_info(worker: dict[str, Any]) -> dict[str, Any]:
    return _json(worker.get("system_info"), {})


def is_android(info: dict[str, Any]) -> bool:
    """A phone, by either field the Android client has sent.

    The client is meant to send ``device_type: android``, but CashPilot-android
    0.3.0 sends only ``os: Android``. Reading ``device_type`` alone made every
    phone look like a Docker host that cannot read its socket, which switched
    the missing-container check off for the whole fleet.
    """
    return info.get("device_type") == "android" or str(info.get("os") or "").strip().lower() == "android"


def is_desktop(info: dict[str, Any]) -> bool:
    """A paired CashPilot Desktop. It reports what it runs in ``containers`` and
    sends no ``docker_available``, so a missing flag says nothing about it."""
    return info.get("device_type") == "desktop"


def is_blind(worker: dict[str, Any], *, info: dict[str, Any] | None = None) -> bool:
    """A non-phone, non-Desktop worker that cannot prove Docker container absence
    (``docker_available`` is False or missing).

    Used by ``inventory_state``, placement, and eligibility so an enrolment row
    or a worker that omits ``docker_available`` never proves a Docker earner is
    absent. Differs from ``docker_lost``, which requires an explicit
    ``docker_available: false`` so missing metadata does not raise a Docker
    alert or block a fleet-wide removal record.
    """
    resolved = system_info(worker) if info is None else info
    return not is_android(resolved) and not is_desktop(resolved) and not resolved.get("docker_available", False)


def docker_lost(worker: dict[str, Any]) -> bool:
    """A non-phone, non-Desktop worker that explicitly reported ``docker_available: false``.

    Used by Docker outage alerts (``_sync_docker_alerts``) and fleet-wide
    removal checks (``database._worker_is_blind``) so an enrolment row with
    ``system_info: '{}'`` or a worker that omits ``docker_available`` does not
    raise a false alert or block removals forever. Differs from ``is_blind``,
    which also treats a missing flag as unable to prove absence.
    """
    info = system_info(worker)
    return not is_android(info) and not is_desktop(info) and info.get("docker_available") is False


def can_see_docker(worker: dict[str, Any]) -> bool:
    """Whether a missing container on this worker is evidence of anything."""
    info = system_info(worker)
    return not is_android(info) and bool(info.get("docker_available", False))


def _proxied_malformed(info: dict[str, Any]) -> bool:
    """Whether ``system_info['proxied']`` is present with an invalid shape or malformed row."""
    if "proxied" not in info:
        return False
    entries = info["proxied"]
    if not isinstance(entries, list):
        return True
    return any(
        not isinstance(e, dict)
        or (e.get("slug") is not None and not isinstance(e.get("slug"), str))
        or (e.get("service") is not None and not isinstance(e.get("service"), str))
        for e in entries
    )


def heartbeat_partial(info: dict[str, Any]) -> bool:
    """Whether a worker's heartbeat said it could not list everything: its
    containers, its proxied copies, or which of those are routed services."""
    return (
        info.get("containers_listed") is False
        or info.get("proxied_listed") is False
        or _proxied_malformed(info)
        or info.get("routes_read") is False
    )


def inventory_state(worker: dict[str, Any], *, info: dict[str, Any] | None = None) -> str:
    """Docker placement-host inventory state for an online worker.

    Used by ``fleet_inventory`` to decide whether the fleet's Docker placement
    targets sent a complete container listing. Phones and Desktops are not
    Docker placement targets, so both return ``"not_docker"``.

    Returns one of:
    - ``"not_docker"``: phone or Desktop (not a Docker placement host)
    - ``"blind"``: non-phone, non-Desktop worker without ``docker_available=True``
    - ``"partial"``: Docker worker with an incomplete listing (explicit partial
      flag, or older worker with no ``containers_listed`` and empty containers)
    - ``"complete"``: Docker worker whose container inventory is complete
    """
    resolved = system_info(worker) if info is None else info
    if is_android(resolved) or is_desktop(resolved):
        return "not_docker"
    if is_blind(worker, info=resolved):
        return "blind"
    containers = _json(worker.get("containers"), [])
    # Older workers return an empty list on listing failure, too.
    flag = resolved.get("containers_listed")
    containers_complete = flag is True or (flag is None and isinstance(containers, list) and bool(containers))
    if not containers_complete or heartbeat_partial(resolved):
        return "partial"
    return "complete"


def eligibility_inventory_incomplete(worker: dict[str, Any], *, info: dict[str, Any] | None = None) -> bool:
    """Whether an online worker's listing cannot prove Docker-earner absence.

    Separates eligibility trust from Docker placement targeting
    (``inventory_state`` / ``fleet_inventory``): Desktops are not placement
    targets, but they DO run Docker earners and send ``heartbeat_partial``
    flags (``containers_listed=false``, ``proxied=null``, ``routes_read=false``)
    when a live read fails. Phones never run Docker earners, so they are always
    trusted here.
    """
    resolved = system_info(worker) if info is None else info
    if is_android(resolved):
        return False
    if is_desktop(resolved):
        return heartbeat_partial(resolved)
    return inventory_state(worker, info=resolved) in ("blind", "partial")


def fleet_inventory(workers: list[dict[str, Any]]) -> tuple[bool, list[dict[str, Any]], list[dict[str, Any]]]:
    """Whether the fleet's online Docker workers sent a complete container inventory.

    Returns ``(complete, blind, partial)``. ``complete`` is True only when at
    least one online worker can read Docker and no online Docker host is blind
    or sent a partial inventory (containers, proxied copies, or routes).
    """
    online = [w for w in workers if w.get("status") == "online"]
    docker_online = []
    blind = []
    partial = []
    for worker in online:
        state = inventory_state(worker)
        if state == "not_docker":
            continue
        if state == "blind":
            blind.append(worker)
        elif state == "partial":
            docker_online.append(worker)
            partial.append(worker)
        else:
            docker_online.append(worker)
    return bool(docker_online) and not blind and not partial, blind, partial


def _android_status(running: Any) -> str:
    if running is None:
        return "unknown"
    return "running" if running else "stopped"


def reported(workers: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """One row per service copy a worker last reported, online or not.

    An offline worker's last report is kept and marked: its containers may well
    still be running, and leaving them out would say the service runs nowhere.
    """
    out: list[dict[str, Any]] = []
    for w in workers:
        android = is_android(system_info(w))
        online = w.get("status") == "online"
        if android:
            for app in _json(w.get("apps"), []):
                if isinstance(app, dict) and app.get("slug"):
                    out.append(
                        {
                            "slug": app["slug"],
                            "worker_id": w.get("id"),
                            "worker": w.get("name") or str(w.get("id")),
                            "online": online,
                            "android": True,
                            "status": _android_status(app.get("running")),
                        }
                    )
            continue
        for c in _json(w.get("containers"), []):
            if isinstance(c, dict) and c.get("slug") and c.get("status") != "missing":
                out.append(
                    {
                        "slug": c["slug"],
                        "worker_id": w.get("id"),
                        "worker": w.get("name") or str(w.get("id")),
                        "online": online,
                        "android": False,
                        "status": str(c.get("status") or "unknown"),
                    }
                )
        # A service routed through a proxy from its deploy runs as a proxied
        # copy only (app/route_gate.py); it runs on this worker all the same.
        for e in proxies.routed_entries(w):
            # The tunnel may still exist after its earner has gone.
            if e.get("status") == "missing":
                continue
            out.append(
                {
                    "slug": str(e.get("slug")),
                    "worker_id": w.get("id"),
                    "worker": w.get("name") or str(w.get("id")),
                    "online": online,
                    "android": False,
                    "status": str(e.get("status") or "unknown"),
                    "routed": True,
                }
            )
    return out


def runs_on(workers: list[dict[str, Any]]) -> dict[str, list[dict[str, Any]]]:
    """slug -> the workers that report it, one entry per worker, sorted by name.

    Several copies on one worker collapse to that worker, with the best status
    (running wins), because the question is which machines, not how many copies.
    """
    by_slug: dict[str, dict[Any, dict[str, Any]]] = {}
    for row in reported(workers):
        seen = by_slug.setdefault(row["slug"], {})
        current = seen.get(row["worker_id"])
        if current is None or (current["status"] != "running" and row["status"] == "running"):
            seen[row["worker_id"]] = {
                "worker_id": row["worker_id"],
                "name": row["worker"],
                "online": row["online"],
                "android": row["android"],
                "status": row["status"],
            }
    return {slug: sorted(rows.values(), key=lambda r: str(r["name"]).lower()) for slug, rows in by_slug.items()}


#: How long a deployment may be missing from every heartbeat before it is an
#: alert. A deploy, a redeploy or an update removes and recreates the container,
#: and a worker reports every minute; half an hour covers that with room left.
MISSING_GRACE = timedelta(minutes=30)


def _sqlite_time(value: Any) -> datetime | None:
    """SQLite's ``datetime('now')`` text (UTC, no zone) as a datetime."""
    if not isinstance(value, str) or len(value) < 19:
        return None
    try:
        return datetime.fromisoformat(value[:19].replace(" ", "T")).replace(tzinfo=UTC)
    except ValueError:
        return None


def assess_missing(
    deployments: list[dict[str, Any]],
    specs: list[dict[str, Any]],
    workers: list[dict[str, Any]],
) -> tuple[dict[tuple[str, Any], datetime | None], set[tuple[str, Any]], dict[str, list[dict[str, Any]]]] | None:
    """Read-only inventory and placement assessment for missing alerts.

    Returns ``(candidates, held, where)`` when the fleet has
    a complete Docker inventory, else ``None``. Never mutates alert timers.
    """
    complete, _, _ = fleet_inventory(workers)
    if not complete:
        return None

    where = runs_on(workers)
    by_id = {w.get("id"): w for w in workers}
    candidates: dict[tuple[str, Any], datetime | None] = {}
    held: set[tuple[str, Any]] = set()

    # Offline Docker hosts whose last report is older than a deploy cannot have
    # listed it yet: that deployment may be running there.
    offline_since = [
        _sqlite_time(w.get("last_heartbeat"))
        for w in workers
        if w.get("status") != "online" and not is_android(system_info(w))
    ]

    for d in deployments:
        slug = d.get("slug")
        if not slug or (d.get("status") or "") == "external" or slug in where:
            continue
        deployed_at = _sqlite_time(d.get("deployed_at"))
        if deployed_at is not None and any(seen is not None and seen < deployed_at for seen in offline_since):
            held.add((slug, None))
            continue
        candidates[(slug, None)] = deployed_at

    for s in specs:
        slug, wid = s.get("slug"), s.get("worker_id")
        w = by_id.get(wid)
        if not slug or w is None:
            continue
        if w.get("status") != "online" or not can_see_docker(w):
            # Cannot look right now. A verdict already reached stands until it can.
            held.add((slug, wid))
            continue
        if any(r["worker_id"] == wid for r in where.get(slug, [])):
            continue
        candidates[(slug, wid)] = _sqlite_time(s.get("deployed_at"))

    return candidates, held, where


def routed_moves(worker: dict[str, Any], cutoff: datetime | None = None) -> set[str]:
    """Deployments whose earner is parked while its proxy route changes."""
    if cutoff is not None:
        seen = _sqlite_time(worker.get("last_heartbeat"))
        if worker.get("status") != "online" or seen is None or seen < cutoff:
            return set()
    copies = system_info(worker).get("proxied")
    if not isinstance(copies, list):
        return set()
    return {e["slug"] for e in copies if isinstance(e, dict) and e.get("slug") and e.get("routed_move") is True}


def inventory_time(worker: dict[str, Any], cutoff: datetime | None) -> datetime | None:
    """Timestamp of an explicitly complete inventory, optionally requiring freshness."""
    info = system_info(worker)
    if (
        (cutoff is not None and worker.get("status") != "online")
        or info.get("docker_available") is not True
        or info.get("containers_listed") is not True
        or not isinstance(info.get("proxied"), list)
        or info.get("proxied_listed") is not True
        or info.get("routes_read") is not True
    ):
        return None
    seen = _sqlite_time(worker.get("last_heartbeat"))
    return seen if seen is not None and (cutoff is None or seen >= cutoff) else None


def missing_deployments(
    deployments: list[dict[str, Any]],
    specs: list[dict[str, Any]],
    workers: list[dict[str, Any]],
    *,
    now: datetime,
    grace: timedelta = MISSING_GRACE,
) -> set[str]:
    """Managed deployment slugs with fresh, complete inventory from their workers.

    Legacy deployments without a recorded worker need proof from every possible
    Docker host. This check never updates alert timers.
    """
    complete, _, _ = fleet_inventory(workers)
    if not complete:
        return set()

    docker_workers: set[Any] = set()
    inventory_times: dict[Any, datetime] = {}
    present = {row["slug"] for row in reported(workers)}
    cutoff = now - timedelta(seconds=STALE_WORKER_SECONDS)
    for worker in workers:
        info = system_info(worker)
        if is_android(info) or is_desktop(info):
            continue
        wid = worker["id"]
        docker_workers.add(wid)
        present.update(routed_moves(worker, cutoff))
        if (confirmed := inventory_time(worker, cutoff)) is not None:
            inventory_times[wid] = confirmed

    if not inventory_times:
        return set()
    placements: dict[str, list[tuple[Any, datetime | None]]] = {}
    for spec in specs:
        placements.setdefault(spec["slug"], []).append((spec.get("worker_id"), _sqlite_time(spec.get("deployed_at"))))

    missing_slugs: set[str] = set()
    for deployment in deployments:
        slug = deployment.get("slug")
        if not slug or deployment.get("status") == "external" or slug in present:
            continue
        deployed_at = _sqlite_time(deployment.get("deployed_at"))
        if deployed_at is None or now - deployed_at < grace:
            continue
        targets = placements.get(slug) or [(wid, deployed_at) for wid in docker_workers]
        if all(
            placed_at is not None
            and now - placed_at >= grace
            and (seen := inventory_times.get(wid)) is not None
            and seen > max(deployed_at, placed_at)
            for wid, placed_at in targets
        ):
            missing_slugs.add(slug)
    return missing_slugs


def missing(
    deployments: list[dict[str, Any]],
    specs: list[dict[str, Any]],
    workers: list[dict[str, Any]],
    *,
    now: datetime,
    first_missing: dict[tuple[str, Any], datetime],
    grace: timedelta = MISSING_GRACE,
    alerted: set[Any] | frozenset[Any] = frozenset(),
) -> dict[str, dict[str, Any]] | None:
    """Deployments CashPilot records that no worker runs, past the grace period.

    Two cases, one answer per service:

    * a container deployment (status other than ``external``) that no worker
      reports at all, online or offline: CashPilot says it is deployed and it
      runs nowhere;
    * a deployment recorded for one worker (``specs``: slug, worker_id,
      deployed_at) that the worker, online and able to read Docker, no longer
      reports.

    ``external`` rows are credentials-only tracking: the service runs on a phone,
    a desktop app or a browser extension CashPilot never deployed, so a worker
    not listing it says nothing.

    Returns None when the fleet cannot tell: no online Docker worker, or an
    online Docker host that cannot read its socket or sent a partial inventory
    (it may be the one running it). The caller then neither raises nor clears
    anything.

    ``first_missing`` remembers when each (slug, worker_id or None) was first
    seen missing and is updated in place. After the call its keys are exactly
    what is still missing or cannot be judged right now (its box went offline
    or blind): the caller keeps an alert while any key of that service remains,
    and clears it only once none does. ``alerted`` holds what stored alerts
    already cover, as the same keys, or a bare slug for an alert whose boxes are
    unknown: those skip the grace period, so a restart, which empties
    ``first_missing``, neither clears nor re-pushes them. A box newly missing
    beside an alerted one still waits out its own grace.
    """
    assessed = assess_missing(deployments, specs, workers)
    if assessed is None:
        return None
    candidates, held, where = assessed
    by_id = {w.get("id"): w for w in workers}

    for key in set(first_missing) - set(candidates) - held:
        first_missing.pop(key, None)

    out: dict[str, dict[str, Any]] = {}
    for (slug, wid), deployed_at in sorted(candidates.items(), key=lambda kv: (kv[0][0], str(kv[0][1]))):
        since = first_missing.setdefault((slug, wid), now)
        # A fresh deploy gets the full grace period from the deploy itself, so
        # a slow first pull is not reported while it is still downloading.
        start = max(since, deployed_at) if deployed_at else since
        if (slug, wid) not in alerted and slug not in alerted and now - start < grace:
            continue
        item = out.setdefault(
            slug,
            {
                "everywhere": False,
                "boxes": [],
                "still_on": [r["name"] for r in where.get(slug, [])],
            },
        )
        if wid is None:
            item["everywhere"] = True
        else:
            item["boxes"].append({"worker_id": wid, "name": by_id[wid].get("name") or str(wid)})
    return out
