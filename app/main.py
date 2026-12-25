"""CashPilot — FastAPI application.

Self-hosted passive income dashboard: service catalog, Docker container
management, and earnings tracking.
"""

from __future__ import annotations

import asyncio
import base64
import collections
import contextlib
import contextvars
import dataclasses
import hashlib
import hmac
import ipaddress
import json
import logging
import math
import os
import re
import secrets
import socket
import time
import urllib.parse
import weakref
from collections.abc import AsyncIterator, Awaitable, Callable, Collection, Iterable, Mapping
from contextlib import asynccontextmanager
from datetime import UTC, date, datetime, timedelta
from typing import Any, Literal

import httpx
from apscheduler.events import EVENT_JOB_ERROR, EVENT_JOB_MISSED
from apscheduler.schedulers.asyncio import AsyncIOScheduler
from fastapi import Depends, FastAPI, HTTPException, Request, Response
from fastapi.encoders import jsonable_encoder
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse, PlainTextResponse, StreamingResponse
from fastapi.staticfiles import StaticFiles
from pydantic import BaseModel, ConfigDict, Field, StrictBool, ValidationError, field_validator, model_validator
from starlette.applications import Starlette
from starlette.middleware.base import BaseHTTPMiddleware
from starlette.middleware.gzip import GZipMiddleware
from starlette.routing import Route

from app import (
    activity_ui,
    arch,
    auth,
    base_path,
    bearer,
    captcha,
    catalog,
    compose_generator,
    constants,
    credential_expiry,
    credential_test,
    custom_services,
    database,
    disclosure,
    drift,
    earning_accounts,
    egress,
    enrollment,
    exchange_rates,
    fleet_key,
    fleet_tls,
    gpu,
    health_probe,
    i18n,
    image_updates,
    income_export,
    ip_quality,
    ipgeo,
    lan_isolation,
    layers_ui,
    log_redaction,
    login_rate_limit,
    machine_economics,
    metrics,
    miner_read,
    net_activity,
    network_stats,
    notify,
    notify_prefs,
    obligations,
    onchain,
    orchestrator,
    payout_findings,
    payout_receipts,
    payout_registry,
    payouts,
    placement,
    power,
    preflight,
    producer_state,
    proxies,
    proxy_import,
    ratings,
    setup_token,
    state_backup,
    step_up,
    traffic_stall,
    update_check,
    usage,
    version,
    vpn_config,
    wallet_seed,
)
from app.collectors.base import REGISTER_PENDING
from app.i18n import t
from app.worker_proxy import _pin_url_to_ip, _validate_worker_url, plain_http_refusal

logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s [%(levelname)s] %(name)s: %(message)s",
)
# httpx logs every request URL at INFO; secrets ride in some of them.
log_redaction.install()
logger = logging.getLogger(__name__)

scheduler = AsyncIOScheduler()

# In-memory store for the latest collector alerts (errors from last run)
_collector_alerts: list[dict[str, str]] = []
#: Held by a login clear for the whole clear, and by a collection while it
#: reads its deployments and config (_read_collection_config). An asyncio.Lock
#: hands itself on in FIFO order, so overlapping clears run one after the other
#: and a waiting read gets its turn between them. Never held across a provider
#: call.
_login_clear_lock = asyncio.Lock()
#: Each service's earnings-login generation, one count per clear, bumped under
#: _login_clear_lock. A collection reads it together with its config and drops
#: what it holds for a service whose generation moved since that read: the
#: reading and the alerts came from a login that no longer exists, and storing
#: or publishing them put the cleared alerts back.
_login_clears: collections.Counter[str] = collections.Counter()
# Activity alerts of the last day, rebuilt from the alerts table, so the bell
# keeps them across the hourly wholesale rebuild of _collector_alerts.
_activity_bell: list[dict[str, str]] = []
# Whether a collection has ever COMPLETED here. An empty alert list means
# "nothing is wrong" only once something has looked; before that it means
# "nothing has been checked", and the bell used to render both as "All
# collectors healthy" (CashPilot-tb5). Restored on startup from durable state so
# a restart does not reset the claim to "never ran" while data exists.
_collection_has_run: bool = False
# Monotonic time the collection machinery last COMPLETED a run (success or
# failure — this measures aliveness, not outcome; the success timestamp is a
# metric). Initialized to process start so boot gets a grace window, exactly
# like the worker's heartbeat stamp. A dead scheduler, a wedged collection
# lock, or a blocked event loop all freeze this — and they used to freeze
# every other signal green with them.
_last_collection_finished: float = time.monotonic()
# When this process started, in SQLite's datetime('now') format, and whether a
# collection has finished since. Unlike _collection_has_run, neither survives a
# restart: right after one, workers that have not heartbeated yet cannot say
# which nodes they run, so a node they did not report proves nothing.
_PROCESS_STARTED = datetime.now(UTC).strftime("%Y-%m-%d %H:%M:%S")
_collected_since_start: bool = False
# Node id -> name of the worker that last read it, for the unread-node wording.
_node_reader: dict[str, str] = {}
_collection_lock = asyncio.Lock()
_collection_lock_skips: int = 0
# First skip can be a legitimate overlap (e.g. manual "Collect now" during a
# scheduled tick); two or more consecutive skips mean a prior run is holding
# the lock across ticks and must escalate to error + metric + bell.
_COLLECTION_LOCK_SKIP_ERROR_THRESHOLD = 2
_collection_semaphore = asyncio.Semaphore(8)

# Fire-and-forget background tasks (e.g. triggered collection runs). Keeping a
# reference prevents the task from being garbage-collected mid-run and lets us
# retrieve/log any exception it raised (bare `asyncio.create_task(...)` drops
# the reference and silently swallows exceptions).
_background_tasks: set[asyncio.Task] = set()


def _spawn(coro) -> asyncio.Task:
    """Fire-and-forget a coroutine while keeping a reference and logging errors."""
    # Detached from the request's language: what the task writes is background text.
    task = asyncio.create_task(coro, context=i18n.detached())
    _background_tasks.add(task)

    def _on_done(task: asyncio.Task) -> None:
        _background_tasks.discard(task)
        if not task.cancelled():
            exc = task.exception()
            if exc is not None:
                logger.error("Background task failed: %s", exc, exc_info=exc)

    task.add_done_callback(_on_done)
    return task


def _queue_ip_quality(ip: str | None) -> None:
    """Start a background quality lookup for an egress address the UI has just learned.

    Nothing is sent unless IP checks are known to be ``online``: in ``off`` and
    ``local``, and before the UI has read its config once since start, no
    address leaves the UI, not even to ``CASHPILOT_IP_REPUTATION_URL``. A page
    load, a Settings save or the hourly IP checks job (first run 2 min 15 s
    after start) reads it; until then a heartbeat queues nothing, and a later
    one queues the address again. Nothing happens either
    for a private address, for one with a cached verdict, or for one already
    being looked up. Never blocks and never raises: the page reads the cache.
    """
    try:
        if ip_quality.online() is not True:
            return
        addr = ipgeo.claim_lookup(egress.public_ip(ip))
    except Exception as exc:  # noqa: BLE001
        logger.debug("Could not queue an IP quality lookup: %s", type(exc).__name__)
        return
    if addr:
        _spawn(ipgeo.classify_ip_in_thread(addr, require_online=True))
    # The per-egress score's own sources (app/ip_quality.py).
    ip_quality.queue(ip)


_custom_rep_sem: asyncio.Semaphore | None = None


async def _run_custom_reputation_batch(addrs: list[str]) -> None:
    """Run claimed custom-URL reputation lookups with bounded concurrency off the request path."""
    global _custom_rep_sem
    if _custom_rep_sem is None:
        _custom_rep_sem = asyncio.Semaphore(4)
    sem = _custom_rep_sem

    async def _one(addr: str) -> None:
        async with sem:
            await ipgeo.classify_ip_in_thread(addr, require_online=True)

    await asyncio.gather(*(_one(a) for a in addrs), return_exceptions=True)


# Login rate limiting moved to app.login_rate_limit (bead sux) — it was the last
# thing the routers genuinely needed from this module, and extracting it is what
# breaks the main -> routers -> main import cycle.
#
# Re-exported by REFERENCE, not copied: tests patch app.main._check_login_rate
# and a conftest fixture clears app.main._login_attempts between tests. Binding a
# copy here would leave both pointing at an object nothing reads, and the fixture
# would silently stop isolating tests.
_login_attempts = login_rate_limit._login_attempts
_LOGIN_MAX_ATTEMPTS = login_rate_limit.MAX_ATTEMPTS
_LOGIN_WINDOW_SECONDS = login_rate_limit.WINDOW_SECONDS
_check_login_rate = login_rate_limit.check_login_rate
_record_failed_login = login_rate_limit.record_failed_login


def _safe_json(raw: str, fallback: Any = None) -> Any:
    """Parse JSON with a fallback so one malformed DB row doesn't 500 the fleet."""
    try:
        return json.loads(raw)
    except (json.JSONDecodeError, TypeError):
        return fallback if fallback is not None else []


def _decoded_worker(worker: dict[str, Any]) -> dict[str, Any]:
    """A worker row with its JSON-TEXT columns decoded into real structures.

    ``list_workers``/``get_worker`` return raw rows, so ``containers`` and
    ``system_info`` arrive as strings. Passing one of those straight to code
    expecting a mapping is an AttributeError at request time, so every caller
    that reads inside them goes through here.
    """
    decoded = dict(worker)
    # Deliberately delegates rather than repeating the three _safe_json calls:
    # a second copy of the decoding is how one caller ends up forgetting it.
    _parse_worker_json(decoded)
    return decoded


# Previous network counter reading per (worker, slug), for turning Docker's
# CUMULATIVE totals into a rate. In memory on purpose: losing it on restart
# costs one unknown reading, whereas persisting a stale baseline across a
# restart risks pairing it with counters that reset in the meantime.
_net_baselines: dict[tuple[Any, str], tuple[int, float]] = {}


def _traffic_state(slug: str, containers: list[dict[str, Any]]) -> str | None:
    """MOVING/SILENT/UNKNOWN for a service, from two counter readings.

    Returns None when there is nothing to say at all, so the caller can leave
    the signal out entirely rather than assert "unknown" about a service whose
    containers were never seen.
    """
    now = time.monotonic()
    rates: list[float] = []
    measured = False

    for container in containers:
        total = net_activity.totals(container)
        if total is None:
            continue
        measured = True
        key = (container.get("_worker_id"), slug)
        previous = _net_baselines.get(key)
        _net_baselines[key] = (total, now)
        if previous is None:
            continue
        value = net_activity.rate(previous[0], total, now - previous[1])
        if value is not None:
            rates.append(value)

    if not measured:
        return None
    if not rates:
        # Counters exist but no usable interval yet — first sight of this
        # container, or its counters reset. Saying "unknown" is the point.
        return net_activity.UNKNOWN
    # Any instance moving data means the service is not silent.
    return net_activity.classify(max(rates))


def _parse_worker_containers(workers: list[dict[str, Any]], *, online_only: bool = True) -> list[dict[str, Any]]:
    """Parse container/app rows from workers' heartbeat data without touching DB or network."""
    result: list[dict[str, Any]] = []
    for w in workers:
        if not isinstance(w, dict):
            continue
        if online_only and w.get("status") != "online":
            continue
        raw_sys_info = _safe_json(w.get("system_info", "{}"), {})
        sys_info = raw_sys_info if isinstance(raw_sys_info, dict) else {}
        worker_has_docker = sys_info.get("docker_available", False)
        is_android = placement.is_android(sys_info)
        # Whether this box takes container commands (start, stop, restart, logs).
        # A joined Desktop never reports docker_available: it takes commands when
        # it reports a command URL, and only reports what runs there when it does not.
        is_desktop = placement.is_desktop(sys_info)
        worker_can_command = bool(w.get("url")) if is_desktop else bool(worker_has_docker)
        desktop_report_only = is_desktop and not worker_can_command
        worker_name = w.get("name", "worker")

        # Docker containers (from Docker-based workers only — skip for Android)
        if not is_android:
            raw_containers = _safe_json(w.get("containers", "[]"))
            containers = raw_containers if isinstance(raw_containers, list) else []
            for c in containers:
                if not isinstance(c, dict):
                    continue
                slug = c.get("slug", "")
                if isinstance(slug, str) and slug.strip():
                    result.append(
                        {
                            "slug": slug,
                            "name": c.get("name", slug),
                            "status": c.get("status", "unknown"),
                            "image": c.get("image", ""),
                            "cpu_percent": c.get("cpu_percent", 0),
                            "memory_mb": c.get("memory_mb", 0),
                            "net_rx_bytes": c.get("net_rx_bytes"),
                            "net_tx_bytes": c.get("net_tx_bytes"),
                            "category": "",
                            # The WORKER's answer, not the node name. The image
                            # matcher sets "external" for a container it found by
                            # image rather than by CashPilot's own label — one the
                            # user started themselves. Overwriting it here meant
                            # that container appeared as an ordinary managed
                            # service with live Restart/Stop/Logs buttons, and
                            # every one of them answered "404 Container not
                            # found" for a row the same screen called Running.
                            # The node name is already carried by _node.
                            "deployed_by": c.get("deployed_by") or worker_name,
                            # Which copy on that worker. Without it every copy
                            # reads as #1 and its buttons act on the first one.
                            "instance": c.get("instance") or 1,
                            # The dial-back address the worker read from the ONE
                            # env var the service's catalog entry declares. None
                            # when undeclared/unreported — this dict is a key
                            # allowlist, so without this line the field the
                            # mismatch check depends on would be silently
                            # dropped right here.
                            "advertised_address": c.get("advertised_address"),
                            # When and how a stopped container stopped, for the
                            # container-down alert. Absent on a running one.
                            "finished_at": c.get("finished_at"),
                            "exit_code": c.get("exit_code"),
                            "restart_policy": c.get("restart_policy"),
                            # What the provider said when it refused to run the
                            # client (an account_disabled health signal), read by the
                            # worker from a stopped or crash-looping container.
                            "fatal": c.get("fatal"),
                            # When that refused run ended, to tell a refusal
                            # older than the last balance read (stale) apart.
                            "fatal_at": c.get("fatal_at"),
                            # Why the worker's fence guard keeps this copy stopped, and
                            # what brings it back (lan_fence.guard). Absent when it does not.
                            # In the reader's language when the worker sent its key (i18n.reword).
                            "held": i18n.reword(c.get("held"), c.get("held_reason")),
                            # What the container was created with, for the drift
                            # check (app/drift.py). None from a worker too old to send it.
                            "shape": c.get("shape"),
                            "_arch": sys_info.get("arch"),
                            # The layers this copy really got: behind the LAN fence or
                            # not, and runc or gVisor (app/layers_ui.py). None = not reported.
                            "_layers": {
                                "fence": layers_ui.fence(c, sys_info),
                                "runtime": layers_ui.kind(c.get("runtime"), sys_info.get("layers")),
                            },
                            # The worker's isolation mode, for the drift advice on
                            # a fence-gated node still on the host's network.
                            "_isolation_mode": (
                                (sys_info.get("isolation") or {}) if isinstance(sys_info.get("isolation"), dict) else {}
                            ).get("mode"),
                            "_node": worker_name,
                            "_worker_id": w.get("id"),
                            "_has_docker": worker_has_docker,
                            "_can_command": worker_can_command,
                            "_desktop_report_only": desktop_report_only,
                            "_is_android": False,
                        }
                    )
            # A service routed through a proxy from its deploy (app/route_gate.py)
            # runs only as a proxied copy, which the containers list leaves out.
            # It is this box's copy of the service all the same.
            for e in proxies.routed_entries({"system_info": sys_info}):
                if not isinstance(e, dict):
                    continue
                rslug = e.get("slug")
                if not isinstance(rslug, str) or not rslug.strip():
                    continue
                result.append(
                    {
                        "slug": rslug,
                        "name": str(e.get("name") or e.get("slug")),
                        "status": str(e.get("status") or "unknown"),
                        # A worker older than the field sends none.
                        "image": str(e.get("image") or ""),
                        # Unknown, not idle, until the worker measures it: a 0
                        # counts as a measured copy in the services table and
                        # the running-costs card.
                        "cpu_percent": e.get("cpu_percent"),
                        "memory_mb": e.get("memory_mb"),
                        "net_rx_bytes": e.get("net_rx_bytes"),
                        "net_tx_bytes": e.get("net_tx_bytes"),
                        "category": "",
                        "deployed_by": worker_name,
                        "instance": 1,
                        "route": {
                            "proxy_id": e.get("proxy_id"),
                            "exit_ip": e.get("exit_ip"),
                            "exit_country": e.get("exit_country"),
                            "tunnel_status": e.get("tunnel_status"),
                            # Stopped by the owner or the cap and kept so (proxy_tunnel.status).
                            "held": e.get("held"),
                        },
                        "_arch": sys_info.get("arch"),
                        "_node": worker_name,
                        "_worker_id": w.get("id"),
                        "_has_docker": worker_has_docker,
                        "_can_command": worker_can_command,
                        "_desktop_report_only": desktop_report_only,
                        "_is_android": False,
                    }
                )

        # Android apps (from Android workers)
        if is_android:
            raw_apps = _safe_json(w.get("apps", "[]"))
            apps = raw_apps if isinstance(raw_apps, list) else []
            for a in apps:
                if not isinstance(a, dict):
                    continue
                slug = a.get("slug", "")
                if isinstance(slug, str) and slug.strip():
                    result.append(
                        {
                            "slug": slug,
                            "name": a.get("slug", slug),
                            # Three-valued, matching what the Android client
                            # now sends. `running` is None when the phone could
                            # not determine it -- every detection signal degrades
                            # to false when its permissions are denied -- and
                            # `"running" if a.get("running") else "stopped"`
                            # turned that into a confident "stopped", so the
                            # fleet page stated the user's earning apps had died
                            # when the device simply could not see them.
                            "status": _android_app_status(a.get("running")),
                            "image": "",
                            "cpu_percent": 0,
                            "memory_mb": 0,
                            "category": "",
                            # Android apps are enumerated by the worker itself and
                            # are never CashPilot-managed containers, so there is
                            # no external/managed distinction to preserve here.
                            "deployed_by": worker_name,
                            "_node": worker_name,
                            "_worker_id": w.get("id"),
                            "_has_docker": False,
                            "_is_android": True,
                            "_net_tx_24h": a.get("net_tx_24h", 0),
                            "_net_rx_24h": a.get("net_rx_24h", 0),
                        }
                    )
    return result


async def _get_all_worker_containers(workers: list[dict[str, Any]] | None = None) -> list[dict[str, Any]]:
    """Collect container/app data from all online workers' heartbeat data in DB.

    ``workers`` lets a caller that has ALREADY fetched the worker list hand it
    in rather than causing a second `SELECT *` and a second full JSON decode of
    every row in the same request. Everyone else keeps calling this with no
    arguments and gets the fetch for free.
    """
    if workers is None:
        workers = await database.list_workers()
    return _parse_worker_containers(workers)


async def _resolve_worker_id(worker_id: int | None) -> int:
    """Auto-select a worker only when one online Docker worker has a command URL.

    A joined Desktop that takes commands has a URL too, but it is picked only by
    its id: a deploy that names no worker keeps going where it went before.
    """
    if worker_id is not None:
        return worker_id
    workers = await database.list_workers()
    online = [
        w
        for w in workers
        if w["status"] == "online" and w.get("url") and not placement.is_desktop(placement.system_info(w))
    ]
    if len(online) == 1:
        return online[0]["id"]
    if len(online) == 0:
        raise HTTPException(status_code=503, detail=t("api.no_workers_online_can_receive"))
    raise HTTPException(
        status_code=400,
        detail=t("api.worker_id_required_multiple_workers"),
    )


# ---------------------------------------------------------------------------
# Periodic collection job
# ---------------------------------------------------------------------------


async def _run_health_check() -> None:
    """Check health of all deployed containers and record events.

    Deduplicates by slug: if *any* instance of a service is running,
    record a single check_ok for that slug (avoids penalising services
    deployed on multiple nodes where one may be stopped).

    A service that vanishes from the heartbeat entirely (container removed
    outside CashPilot, crash-removed, worker's Docker daemon down) previously
    got no health event at all — it just stopped appearing, so its score
    stayed frozen wherever it last was (often green) forever. Any known
    Docker-backed deployment missing from every online worker's current data
    now gets an explicit check_down. Scoped to "at least one worker online"
    so a fully-offline fleet (no heartbeat data to trust either way) never
    triggers false check_downs; "external" deployments (e.g. Grass, Bytelixir)
    have no container and are excluded since no worker ever reports them.
    """
    try:
        # One read of the workers for both the statuses and the completeness
        # checks below: a heartbeat landing between two reads would pair an
        # older, partial list with a newer, complete flag.
        async with _account_disabled_lock:
            workers = await database.list_workers()
            statuses = await _get_all_worker_containers(workers)
            disabled = await _account_disabled_check(statuses)
            await _container_down_check(statuses, disabled)
        # Aggregate: slug -> best status (running wins)
        slug_best: dict[str, str] = {}
        for s in statuses:
            slug = s["slug"]
            status = s.get("status", "unknown")
            # A phone that cannot look (no usage or notification access) reports
            # its apps as unknown. That says nothing about the app, so it takes
            # no part here: it neither records downtime on its own nor hides a
            # stopped container another box reports for the same service.
            if s.get("_is_android") and status == "unknown":
                continue
            if slug_best.get(slug) != "running":
                slug_best[slug] = status
        # Collect every event for this cycle and write them in a single transaction
        # rather than one fsync'd commit per service (see database.record_health_events).
        events: list[tuple[str, str, str]] = []
        for slug, status in slug_best.items():
            if status == "running":
                events.append((slug, "check_ok", ""))
            else:
                events.append((slug, "check_down", status))

        complete, blind, partial = placement.fleet_inventory(workers)
        _report_blind_workers(blind, partial)
        if complete:
            deployments = await database.get_deployments()
            for d in deployments:
                slug = d["slug"]
                if d.get("status") == "external" or slug in slug_best:
                    continue
                events.append((slug, "check_down", "missing from heartbeat"))

        await database.record_health_events(events)
        await _missing_deployment_check(workers)
        await _proxied_copy_check(workers)
        await _traffic_stall_check(workers, statuses)
        await _worker_docker_check(workers)
    except Exception as exc:
        logger.warning("Health check skipped: %s", exc)


_heartbeat_partial = placement.heartbeat_partial


def _now_utc() -> datetime:
    return datetime.now(UTC)


# The blind and the partial workers the last warning named. The health check
# runs every five minutes, so warning on each run repeated one fact hundreds of
# times a day; it now speaks when either set changes and once when every worker
# sends a whole list again.
_blind_workers_logged: tuple[frozenset[str], frozenset[str]] | None = None


def _report_blind_workers(blind: list[dict[str, Any]], partial: list[dict[str, Any]]) -> None:
    """Say, by name, which workers turn the missing-container check off for the whole fleet."""
    global _blind_workers_logged

    def names_of(workers: list[dict[str, Any]]) -> frozenset[str]:
        return frozenset(str(w.get("name") or w.get("id")) for w in workers)

    names = (names_of(blind), names_of(partial))
    if names == (_blind_workers_logged or (frozenset(), frozenset())):
        return
    _blind_workers_logged = names
    if names[0]:
        logger.warning(
            "Not recording missing-container downtime: %d online worker(s) cannot read Docker (%s). "
            "Their containers may be running; recording them as down would be a guess.",
            len(names[0]),
            ", ".join(sorted(names[0])),
        )
    if names[1]:
        logger.warning(
            "Not recording missing-container downtime: %d online worker(s) sent a heartbeat that does not list "
            "everything (%s): their containers, their proxied copies or which of those are routed could not be "
            "read. A container their list leaves out may be running; recording it as down would be a guess.",
            len(names[1]),
            ", ".join(sorted(names[1])),
        )
    if not any(names):
        logger.info(
            "Every online worker can read Docker again and lists everything; missing-container downtime is "
            "recorded again."
        )


# How long a managed container may stay exited before it is an alert. Long
# enough for a deploy, an update or a manual restart to finish; short enough
# that a node which exited cleanly and stayed down (restart policy "no") is
# news within the hour instead of after days of check_down rows nobody reads.
CONTAINER_DOWN_GRACE = timedelta(minutes=30)
# When each stopped container was first seen down, for a worker too old to
# report Docker's own FinishedAt. Keyed by (worker id, container name).
_container_first_seen_down: dict[tuple[Any, str], datetime] = {}
# The bell entries the check currently stands behind, re-added after every
# collection, which replaces the bell list wholesale.
_container_down_bell: dict[str, dict[str, str]] = {}
_RESTARTING_POLICIES = ("unless-stopped", "always")


def _docker_time(value: Any) -> datetime | None:
    """Docker's FinishedAt (RFC 3339 in UTC, nanoseconds) as a datetime."""
    if not isinstance(value, str) or len(value) < 19:
        return None
    try:
        timestamp = datetime.fromisoformat(value)
        return timestamp if timestamp.tzinfo else timestamp.replace(tzinfo=UTC)
    except ValueError:
        return None


@i18n.owner_text
async def _container_down_check(statuses: list[dict[str, Any]], account_disabled: Collection[str] = ()) -> None:
    """Alert when a CashPilot-managed container has stayed exited past the grace period.

    A check_down event alone does not alert the owner. An exited container can
    stay down with no restart policy until somebody starts it again. One alert
    per service, cleared when no managed copy of it is down any more. A stop or
    removal the user made from CashPilot keeps a copy quiet for as long as it is
    the latest action CashPilot sent for that service to that worker. Never raises.
    """
    global _collector_alerts
    try:
        now = datetime.now(UTC)
        down: dict[str, list[dict[str, Any]]] = {}
        seen_keys: set[tuple[Any, str]] = set()
        for s in statuses:
            if s.get("_is_android") or s.get("deployed_by") == "external":
                continue
            if s.get("status") not in ("exited", "dead"):
                continue
            # The provider refused it (account disabled): starting it again
            # cannot help, and the account-disabled alert says so instead.
            if s.get("fatal"):
                continue
            # A routed copy the owner or the cap stopped writes no lifecycle event
            # here, so this check cannot tell; _proxied_copy_check judges it instead.
            if (s.get("route") or {}).get("held") is True:
                continue
            key = (s.get("_worker_id"), str(s.get("name") or s.get("slug")))
            seen_keys.add(key)
            since = _docker_time(s.get("finished_at")) or _container_first_seen_down.setdefault(key, now)
            down.setdefault(s["slug"], []).append({**s, "_down_since": since})
        for key in set(_container_first_seen_down) - seen_keys:
            _container_first_seen_down.pop(key, None)

        alerting: dict[str, str] = {}
        # Services whose every down copy was stopped or removed from CashPilot.
        stopped_here: set[str] = set()
        for slug, copies in down.items():
            if slug in account_disabled or _is_dead_service(slug):
                continue
            stopped_on: set[tuple[Any, int]] = set()
            for wid, copy in {(c.get("_worker_id"), _copy_number(c)) for c in copies}:
                if copy is None:
                    continue  # An unreadable copy number never counts as stopped, so it still alerts.
                last = await database.get_last_lifecycle_event(slug, wid, copy)
                if last and last[0] in ("stop", "remove"):
                    stopped_on.add((wid, copy))
            unexplained = [c for c in copies if (c.get("_worker_id"), _copy_number(c)) not in stopped_on]
            if not unexplained:
                stopped_here.add(slug)
            long_down = [c for c in unexplained if now - c["_down_since"] >= CONTAINER_DOWN_GRACE]
            if long_down:
                alerting[slug] = _container_down_message(slug, long_down)

        # Recovery: nothing of that service is down any more, or only copies
        # the user stopped from CashPilot. A copy that is down but still inside
        # the grace period is neither raised nor cleared, so a UI restart cannot
        # clear an alert just because it forgot when an old worker's container
        # went down.
        listed = {s.get("slug") for s in statuses}
        for slug in await database.get_alert_subjects("container"):
            if _is_dead_service(slug):
                cause = "is discontinued"
            elif slug in account_disabled:
                cause = "has an account-disabled alert"
            elif slug in down and slug not in stopped_here:
                continue
            elif slug in stopped_here:
                cause = "was stopped or removed from CashPilotClub"
            elif slug in listed:
                cause = "is running again"
            else:
                cause = "is no longer listed on any worker (removed, or its worker stopped reporting)"
            await database.clear_alerts("container", slug)
            logger.info("%s %s; cleared its container-down alert", slug, cause)
        for slug in list(_container_down_bell):
            if slug not in alerting:
                _container_down_bell.pop(slug)

        for slug, message in alerting.items():
            _container_down_bell[slug] = {"kind": "container", "platform": slug, "error": message}
            if alert_id := await database.record_alert("container", slug, message):
                _spawn(_push_alert("container", slug, t("alert.title.stopped", name=slug), message, alert_id))

        _collector_alerts = [a for a in _collector_alerts if a.get("kind") != "container"]
        _collector_alerts.extend(_container_down_bell.values())
    except Exception as exc:  # noqa: BLE001 - a diagnostic must not break the health check
        logger.warning("Container-down check failed: %s", exc)


def _copy_number(container: dict[str, Any]) -> int | None:
    """Which copy a heartbeat entry or deploy spec names: 1 when it says none, None when unreadable."""
    raw = container.get("instance") or 1
    if isinstance(raw, float) and not raw.is_integer():
        return None  # 1.5 is no copy; int() would make it copy 1.
    try:
        return int(raw)
    except (TypeError, ValueError, OverflowError):
        return None


def _container_down_message(slug: str, copies: list[dict[str, Any]]) -> str:
    name = (catalog.get_service(slug) or {}).get("name") or slug
    since = min(c["_down_since"] for c in copies).strftime("%Y-%m-%d %H:%M")
    nodes = ", ".join(sorted({str(c.get("_node") or "?") for c in copies}))
    codes = sorted({c["exit_code"] for c in copies if isinstance(c.get("exit_code"), int)})
    if codes:
        message = t(
            "alert.container.down_exit",
            name=name,
            since=since,
            nodes=nodes,
            codes=", ".join(str(code) for code in codes),
        )
    else:
        message = t("alert.container.down", name=name, since=since, nodes=nodes)
    if catalog.fence_gated(catalog.get_service(slug)):
        # What the worker's guard says holds it; a reason only a redeploy clears
        # must reach the operator here, not only on the Fleet page.
        if held := sorted({str(c["held"]) for c in copies if c.get("held")}):
            return message + " " + t("alert.container.held", reasons="; ".join(held))
        # No restart policy on purpose: the worker starts it once the LAN fence is confirmed.
        return message + " " + t("alert.container.fence_wait")
    policies = sorted({str(c["restart_policy"]) for c in copies if c.get("restart_policy")} - set(_RESTARTING_POLICIES))
    if policies:
        message += " " + t("alert.container.restart_policy", policies=", ".join(policies))
    return message + " " + t("alert.container.start_it")


# Services whose provider has disabled the account: slug -> the message shown.
# One alert per service, whatever number of boxes crash-loop on it.
_account_disabled: dict[str, str] = {}
_account_disabled_lock = asyncio.Lock()
_account_disabled_clear_failed: set[str] = set()
# Platforms whose collector said, on its last run, that the account is disabled.
_collector_says_disabled: dict[str, datetime | None] = {}
# Per service, each copy's last refusal and whether its crash loop was still renewing it.
_disabled_by_logs: dict[str, dict[tuple[int | None, str], tuple[datetime | None, bool]]] = {}
# Old rows have a service but no copy identity.
_UNKNOWN_REFUSING_COPY: tuple[int | None, str] = (None, "")
# Restored rows do not say which source raised them. Keep them while a
# configured collector has yet to give a conclusive result.
_restored_account_disabled: set[str] = set()
# Platforms whose collector read a balance on its last run. A balance read means
# the account works again, whatever an old container log still says.
_collected_ok_last_run: set[str] = set()
# The hashrate each pool reported on its last good read: slug -> (H/s, when).
# Only for the expected-earnings estimate on the Fleet page; filled by the
# first collection, which runs at startup.
_pool_hashrate: dict[str, tuple[float, str]] = {}
# When the collector last read a balance for a service that declares an
# account_disabled signal, kept in the config table so it survives a restart.
# A refusal from a run that ended before it is history: a stopped copy keeps
# the old refusal in its log after the account is restored, and without this a
# later 429 or UI restart raised the alert and pushed again.
_BALANCE_READ_KEY = "_balance_read_at:"
_balance_reads: dict[str, datetime] = {}
# The alert stays one alert for as long as the account stays disabled: it is
# cleared, and so armed again, only when the account comes back.
_ACCOUNT_DISABLED_COOLDOWN_HOURS = 24 * 365


def _account_disabled_message(slug: str) -> str:
    name = (catalog.get_service(slug) or {}).get("name") or slug
    return t("alert.account_disabled", name=name)


def _declares_account_disabled(slug: str) -> bool:
    signals = ((catalog.get_service(slug) or {}).get("docker") or {}).get("health_signals")
    return isinstance(signals, list) and any(
        isinstance(s, dict) and s.get("state") == catalog.ACCOUNT_DISABLED for s in signals
    )


async def _record_balance_reads(balance_reads: dict[str, datetime]) -> None:
    """Remember when a balance was read, for the services whose refusal the worker can report."""
    for slug, read_at in balance_reads.items():
        if _declares_account_disabled(slug):
            _balance_reads[slug] = max(read_at, _balance_reads.get(slug, read_at))
            try:
                await database.set_config(_BALANCE_READ_KEY + slug, read_at.isoformat())
            except Exception as exc:  # noqa: BLE001 - losing the stamp only keeps an alert up
                logger.warning("Could not record the %s balance read: %s", slug, exc)


async def _balance_read_at(slug: str) -> datetime | None:
    observed = _balance_reads.get(slug)
    try:
        saved = _docker_time(await database.get_config(_BALANCE_READ_KEY + slug))
    except Exception:  # noqa: BLE001 - the latest successful in-process read is still evidence
        return observed
    return max((at for at in (observed, saved) if at is not None), default=None)


async def _account_disabled_evidence(
    statuses: list[dict[str, Any]],
) -> tuple[dict[str, dict[tuple[int | None, str], tuple[datetime | None, bool]]], set[str]]:
    """Evaluate the current snapshot without changing alert state."""
    refusals = {slug: copies.copy() for slug, copies in _disabled_by_logs.items()}
    observed: set[str] = set()
    refusing: set[str] = set()
    recent = _now_utc() - timedelta(seconds=constants.STALE_WORKER_SECONDS)
    for status in statuses:
        if status.get("deployed_by") == "external" or status.get("_is_android"):
            continue
        if status.get("status") in ("missing", "unknown"):
            continue
        slug = status["slug"]
        copy = (status.get("_worker_id"), status.get("name") or slug)
        if status.get("fatal") == catalog.ACCOUNT_DISABLED:
            observed.add(slug)
            refusing.add(slug)
            copies = refusals.setdefault(slug, {})
            refused_at = _docker_time(status.get("fatal_at"))
            previous_at, _ = copies.get(copy, (None, False))
            renewing = (
                refused_at is not None and refused_at >= recent and status.get("status") in ("running", "restarting")
            )
            if previous_at is None or (refused_at is not None and refused_at >= previous_at):
                copies[copy] = (refused_at, renewing)
        else:
            observed.add(slug)
            if slug in refusals:
                refusals[slug].pop(copy, None)

    # An old row without a copy ID was never attributable to a missing worker.
    # A fresh healthy snapshot settles it; a different refusal can only replace
    # its unknown timestamp, not a known newer observation.
    for slug in observed & refusals.keys():
        legacy = refusals[slug].get(_UNKNOWN_REFUSING_COPY)
        if legacy is not None and (slug not in refusing or legacy[0] is None):
            refusals[slug].pop(_UNKNOWN_REFUSING_COPY)

    collected_ok = _collected_ok_last_run
    already_alerting = _account_disabled.keys() - _account_disabled_clear_failed
    from_other_sources = _collector_says_disabled.keys() | (_restored_account_disabled - collected_ok)
    from_logs = {}
    for slug, copies in refusals.items():
        read_at = await _balance_read_at(slug) if any(at is not None for at, _ in copies.values()) else None
        active = {
            copy: (at, renewing)
            for copy, (at, renewing) in copies.items()
            if (renewing and slug in already_alerting)
            or (at is not None and read_at is not None and at > read_at)
            or (slug not in collected_ok and (at is None or read_at is None))
        }
        if active:
            from_logs[slug] = active
    return from_logs, from_logs.keys() | from_other_sources


def _is_dead_service(slug: str) -> bool:
    """True when the catalog marks ``slug`` as discontinued (status == 'dead')."""
    svc = catalog.get_service(slug)
    return bool(svc and svc.get("status") == "dead")


@i18n.owner_text
async def _account_disabled_check(statuses: list[dict[str, Any]]) -> set[str]:
    """Raise one alert per service whose provider disabled the account; clear it when the account is back.

    Two sources say so: a worker that matched an account_disabled health signal
    in a crash-looping or stopped container, and a collector whose login was
    refused as a disabled account. A balance read supersedes older refusals
    once the container stops reporting fresh refusals. Never raises.
    """
    global _collector_alerts, _disabled_by_logs
    disabled = set(_account_disabled)
    try:
        raw_by_logs, raw_disabled = await _account_disabled_evidence(statuses)
        _disabled_by_logs = {slug: copies for slug, copies in raw_by_logs.items() if not _is_dead_service(slug)}
        disabled = {slug for slug in raw_disabled if not _is_dead_service(slug)}
        for slug in (_account_disabled.keys() - disabled) | _account_disabled_clear_failed:
            try:
                await database.clear_alerts("account_disabled", slug)
            except Exception as exc:  # noqa: BLE001 - retain the entry so the next check can retry
                _account_disabled_clear_failed.add(slug)
                logger.warning("Could not clear the %s account-disabled alert: %s", slug, exc)
            else:
                _account_disabled.pop(slug, None)
                _account_disabled_clear_failed.discard(slug)
                for alert_id, subject in list(_account_disabled_push_sent.items()):
                    if subject == slug:
                        _account_disabled_push_sent.pop(alert_id, None)
                logger.info("%s: cleared the previous account-disabled alert", slug)
        for slug in sorted(disabled - _account_disabled_clear_failed):
            message = _account_disabled_message(slug)
            # Store which source must show recovery after a restart. Legacy
            # rows have no source and stay pending until collection resolves it.
            source = None
            if slug in _collector_says_disabled:
                source = "collector"
            elif slug not in _restored_account_disabled:
                source = "log"
            collector_at = _collector_says_disabled.get(slug)
            copies = _disabled_by_logs.get(slug, {})
            refused_at = max((at for at, _ in copies.values() if at is not None), default=None)
            try:
                alert_id = await database.record_alert(
                    "account_disabled",
                    slug,
                    message,
                    category=source,
                    refused_at=refused_at,
                    account_evidence={
                        "collector_at": collector_at.isoformat() if collector_at is not None else None,
                        "copies": [
                            [wid, name, at.isoformat() if at is not None else None, renewing]
                            for (wid, name), (at, renewing) in copies.items()
                        ],
                    },
                    cooldown_hours=_ACCOUNT_DISABLED_COOLDOWN_HOURS,
                )
            except Exception as exc:  # noqa: BLE001 - retain an existing container warning and retry
                logger.warning("Could not save the %s account-disabled alert: %s", slug, exc)
                continue
            _account_disabled[slug] = message
            if alert_id:
                name = (catalog.get_service(slug) or {}).get("name") or slug
                _spawn(
                    _push_account_disabled_alert(
                        "account_disabled", slug, t("alert.title.account_disabled", name=name), message, alert_id
                    )
                )
        _collector_alerts = _with_account_disabled(_collector_alerts)
    except Exception as exc:  # noqa: BLE001 - a diagnostic must not break the health check
        logger.warning("Account-disabled check failed: %s", exc)
    return set(_account_disabled)


async def _restore_account_disabled(alert: dict[str, Any]) -> bool:
    """Restore the evidence that still supports this account-disabled row."""
    slug = alert["subject"]
    if _is_dead_service(slug):
        _account_disabled_clear_failed.add(slug)
        return False
    category = alert.get("category")
    try:
        evidence = json.loads(alert.get("account_evidence") or "null")
    except (ValueError, TypeError):
        evidence = None
    collector_at = _docker_time(evidence.get("collector_at")) if isinstance(evidence, dict) else None
    if collector_at is None and category == "collector":
        collector_at = _docker_time(alert.get("created_at"))
    read_at = await _balance_read_at(slug)
    collector_active = category == "collector" and (collector_at is None or read_at is None or collector_at >= read_at)
    copies = {}
    saved_copies = evidence.get("copies") if isinstance(evidence, dict) else None
    if isinstance(saved_copies, list):
        for item in saved_copies:
            if not isinstance(item, list) or len(item) != 4:
                continue
            worker, name, timestamp, renewing = item
            if (worker is not None and not isinstance(worker, int)) or not isinstance(name, str):
                continue
            at = _docker_time(timestamp)
            if renewing is True or at is None or read_at is None or at > read_at:
                copies[worker, name] = (at, renewing is True)
    elif category == "log" or alert.get("refused_at"):
        at = _docker_time(alert.get("refused_at"))
        if at is None or read_at is None or at > read_at:
            copies[_UNKNOWN_REFUSING_COPY] = (at, False)
    if collector_active:
        _collector_says_disabled[slug] = collector_at
    if copies:
        _disabled_by_logs[slug] = copies
    if category is None:
        _restored_account_disabled.add(slug)
    elif not collector_active and not copies:
        _account_disabled_clear_failed.add(slug)
        return False
    _account_disabled.setdefault(slug, alert["message"])
    return True


def _with_account_disabled(alerts: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """The bell list with one account-disabled entry per such service in place of its symptoms.

    A disabled account also fails the collector (often as a rate limit, from the
    crash loop's logins) and stops the container; those entries point at the
    wrong fixes, so they give way to the one that names the cause.
    """
    kept = [
        a
        for a in alerts
        if a.get("kind") != "account_disabled"
        and not (a.get("platform") in _account_disabled and a.get("kind", "collector") in ("collector", "container"))
    ]
    for slug, msg in _account_disabled.items():
        svc = catalog.get_service(slug) or {}
        kept.append(
            {
                "kind": "account_disabled",
                "platform": slug,
                "error": msg,
                # The dashboard may have no deployment left to take these from.
                "name": svc.get("name", slug),
                "support_url": svc.get("support_url", ""),
            }
        )
    return kept


# When each recorded deployment was first seen missing from every heartbeat
# (key: slug and worker id, or None for "no box at all"). See placement.missing.
_deployment_first_missing: dict[tuple[str, Any], datetime] = {}
# The bell entries the missing-deployment check stands behind, re-added after
# every collection like the container-down ones.
_missing_bell: dict[str, dict[str, Any]] = {}


@i18n.owner_text
async def _missing_deployment_check(workers: list[dict[str, Any]] | None = None) -> None:
    """Alert when CashPilot records a deployment that no worker runs any more.

    The deployments table outlives a container removed by hand or a rebuilt box,
    and every screen that read it went on calling the service deployed. One
    alert per service, after placement.MISSING_GRACE, through the usual
    push path; it clears when a worker reports the service again, or when the
    record is forgotten (DELETE /api/deployments/{slug}). When the fleet
    cannot tell (no worker online, or a Docker host that cannot read its
    socket), nothing is raised or cleared. Never raises.
    """
    global _collector_alerts
    try:
        if workers is None:
            workers = await database.list_workers()
        stored = await database.get_alert_subjects("missing")
        scopes = {slug: _missing_scope(slug) for slug in stored}
        found = placement.missing(
            [d for d in await database.get_deployments() if not _is_dead_service(d["slug"])],
            [p for p in await database.list_deployment_placements() if not _is_dead_service(p["slug"])],
            workers,
            now=datetime.now(UTC),
            first_missing=_deployment_first_missing,
            alerted=set().union(*scopes.values()) if scopes else set(),
        )
        if found is None:
            return
        by_id = {w.get("id"): w for w in workers}
        where = placement.runs_on(workers)
        for slug in set(stored) | set(_missing_bell):
            if slug in found:
                continue
            # What the alert covered and is still absent, or sits on a box that
            # cannot be looked at right now: that much of it stands.
            scope = scopes.get(slug) or _missing_scope(slug)
            left = [wid for s, wid in _deployment_first_missing if s == slug and ((s, wid) in scope or s in scope)]
            if not left:
                if slug in stored:
                    await database.clear_alerts("missing", slug)
                    logger.info("%s is no longer recorded on a box that does not run it; cleared its alert", slug)
                _missing_bell.pop(slug, None)
                continue
            entry = _missing_bell.get(slug)
            if entry is not None and "everywhere" in entry:
                kept = {
                    "everywhere": None in left,
                    "boxes": [
                        {"worker_id": wid, "name": (by_id.get(wid) or {}).get("name") or str(wid)}
                        for wid in sorted(w for w in left if w is not None)
                    ],
                    "still_on": [r["name"] for r in where.get(slug, [])],
                }
                entry.update(
                    everywhere=kept["everywhere"],
                    boxes=kept["boxes"],
                    error=_missing_deployment_message(slug, kept),
                )
        for slug, item in found.items():
            message = _missing_deployment_message(slug, item)
            _missing_bell[slug] = {
                "kind": "missing",
                "platform": slug,
                "name": (catalog.get_service(slug) or {}).get("name") or slug,
                "error": message,
                # What Forget acts on: the whole record, or one box's.
                "everywhere": item["everywhere"],
                "boxes": item["boxes"],
            }
            if alert_id := await database.record_alert("missing", slug, message):
                name = (catalog.get_service(slug) or {}).get("name") or slug
                title = (
                    t("alert.title.missing_everywhere", name=name)
                    if item["everywhere"]
                    else t("alert.title.missing_box", name=name)
                )
                _spawn(_push_alert("missing", slug, title, message, alert_id))
        _collector_alerts = [a for a in _collector_alerts if a.get("kind") != "missing"]
        _collector_alerts.extend(_missing_bell.values())
    except Exception as exc:  # noqa: BLE001 - a diagnostic must not break the health check
        logger.warning("Missing-deployment check failed: %s", exc)


def _missing_scope(slug: str) -> set[Any]:
    """What a stored missing alert of ``slug`` covers, as placement.missing keys.

    A bare slug means the whole service: an alert restored at startup, whose
    boxes are not known until the next check names them.
    """
    entry = _missing_bell.get(slug)
    if entry is None or "everywhere" not in entry:
        return {slug}
    keys: set[Any] = {(slug, b["worker_id"]) for b in entry.get("boxes") or []}
    if entry["everywhere"]:
        keys.add((slug, None))
    return keys


def _missing_deployment_message(slug: str, item: dict[str, Any]) -> str:
    name = (catalog.get_service(slug) or {}).get("name") or slug
    boxes = ", ".join(b["name"] for b in item["boxes"])
    if item["everywhere"]:
        if boxes:
            return t("alert.missing.everywhere_on", name=name, boxes=boxes)
        return t("alert.missing.everywhere", name=name)
    still = ", ".join(item["still_on"])
    if still:
        return t("alert.missing.boxes_still", name=name, boxes=boxes, n=len(item["boxes"]), still=still)
    return t("alert.missing.boxes", name=name, boxes=boxes, n=len(item["boxes"]))


# When each proxied-copy fault was first seen, keyed by alert subject. See _proxied_copy_check.
_proxied_first_seen: dict[str, datetime] = {}
# The bell entries the proxied-copy check stands behind, re-added after every
# collection like the container-down ones.
_proxied_bell: dict[str, dict[str, Any]] = {}
_LIVE_STATES = ("running", "restarting")


def _proxied_subject(container: str, worker_id: Any) -> str:
    """One proxied-copy alert: a container name on one box (``name@worker_id``)."""
    return f"{container}@{worker_id}"


def _proxied_subject_worker(subject: str) -> str:
    return subject.rpartition("@")[2]


def _proxied_reportable(worker: dict[str, Any] | None) -> list[dict[str, Any]] | None:
    """What a worker last said about its proxied copies, or None when that says nothing.

    None for a box that is offline, cannot read Docker, is too old to run
    proxied copies, or could not read them on its last heartbeat: a copy it
    does not list may still be running there.
    """
    if worker is None or worker.get("status") != "online" or not placement.can_see_docker(worker):
        return None
    info = placement.system_info(worker)
    features = info.get("features")
    if not isinstance(features, list) or "proxy_tunnel" not in features:
        return None
    entries = info.get("proxied")
    if not isinstance(entries, list) or info.get("proxied_listed") is False:
        return None
    return [e for e in entries if isinstance(e, dict)]


@i18n.owner_text
async def _proxied_copy_check(workers: list[dict[str, Any]] | None = None) -> None:
    """Alert when a proxied copy or its tunnel that CashPilot expects is gone or down.

    The status report the container-down and missing-deployment checks read
    leaves proxied copies and their tunnels out (orchestrator.is_proxied), so a
    copy or a shared tunnel removed or dead outside CashPilot told nobody. This
    reads the proxied_copies records against each worker's ``proxied`` report.

    Quiet for what CashPilot did on purpose: a copy being removed, one the cap
    stopped or whose proxy is capped, one the owner stopped (the worker reports
    it as held), and a service whose account the provider disabled. Staged and
    aside containers of a deploy or a move are never in the report, and a
    deploy or a move ends well inside CONTAINER_DOWN_GRACE. A box that cannot
    tell (offline, blind, too old, or a failed read) neither raises nor clears.
    A missing or stopped tunnel is one alert naming the copies that leave
    through it. Copies in the staged tunnel of a change the worker could not
    finish (``tunnel_change``) are one alert saying the change is stuck and
    why, not that their tunnel is gone. Never raises.
    """
    global _collector_alerts
    try:
        if workers is None:
            workers = await database.list_workers()
        now = datetime.now(UTC)
        by_id = {w.get("id"): w for w in workers}
        proxy_rows = {p["id"]: p for p in await database.list_proxies()}
        stored = await database.get_alert_subjects("proxied")
        faults: dict[str, dict[str, Any]] = {}
        unjudged: set[str] = set()
        tunnel_faults: dict[str, dict[str, Any]] = {}
        # A copy runs with its service's settings on that box; once the service
        # is removed there, its copies went with it (worker remove_all), even
        # when a partial failure kept their records. A deployment made before
        # specs were kept per box has no placement; the box still reporting
        # the service is what says it is deployed there.
        placed = {(p["slug"], p["worker_id"]) for p in await database.list_deployment_placements()}
        reported = {(r["slug"], r["worker_id"]) for r in placement.reported(workers)}
        for copy in await database.list_proxied_copies():
            pid, wid, slug = copy["proxy_id"], copy["worker_id"], copy["slug"]
            proxy = proxy_rows.get(pid)
            if (
                proxy is None
                or copy.get("removing_since")
                or (copy.get("stopped_by_cap") and (pid, wid, slug) not in _proxy_start_needs_approval)
                or (proxy.get("state") or {}).get("capped_at")
                or slug in _account_disabled
                or _is_dead_service(slug)
            ):
                continue
            entries = _proxied_reportable(by_id.get(wid))
            # A box that cannot tell comes before the legacy placement test: its
            # empty report does not say the service left, so a stored alert stays.
            if entries is None:
                unjudged.add(str(wid))
                continue
            entry = next(
                (e for e in entries if e.get("proxy_id") == pid and egress.container_slug(e) == slug),
                None,
            )
            routed = entry is not None and entry.get("routed") is True
            if (slug, wid) not in placed and (slug, wid) not in reported and not routed:
                continue
            box = str((by_id.get(wid) or {}).get("name") or wid)
            pname = str((proxy.get("definition") or {}).get("name") or f"proxy {pid}")
            svc = (catalog.get_service(slug) or {}).get("name") or slug
            earner = f"{constants.CONTAINER_PREFIX}{slug}-p{pid}"
            base = {"svc": svc, "box": box, "proxy": pname, "earner": earner, "created_at": copy.get("created_at")}
            if copy.get("stopped_by_cap"):
                # The cap no longer holds, but the worker refused to start the copy again without approval.
                faults[_proxied_subject(earner, wid)] = {**base, "what": "start_needs_approval"}
                continue
            if entry is None or entry.get("status") == "missing":
                if routed and slug in _missing_bell:
                    scope = _missing_scope(slug)
                    if slug in scope or (slug, None) in scope or (slug, wid) in scope:
                        # The placement alert already covers this missing earner.
                        continue
                faults[_proxied_subject(earner, wid)] = {**base, "what": "copy_missing"}
                continue
            if reason := entry.get("recovery_skipped"):
                faults[_proxied_subject(earner, wid)] = {
                    **base,
                    "what": "recovery_skipped",
                    "reason": str(i18n.reword(reason, entry.get("recovery_skipped_wire")) or "")[:300],
                }
                continue
            # A copy the owner or the cap stopped: its tunnel may be down with it.
            # An older worker does not say; then only what is gone counts.
            held = entry.get("held")
            tunnel_status = str(entry.get("tunnel_status") or "")
            change = entry.get("tunnel_change")
            if tunnel_status == "missing" and isinstance(change, dict):
                # The copy lives in the staged tunnel of a change the worker
                # could not finish: not gone, stuck. One alert per tunnel.
                staged = f"{constants.CONTAINER_PREFIX}tunnel-p{pid}-next"
                fault = tunnel_faults.setdefault(
                    _proxied_subject(staged, wid),
                    {
                        **base,
                        "what": "tunnel_stuck",
                        "tunnel": staged,
                        "age": change.get("age_seconds"),
                        "reason": str(i18n.reword(change.get("reason"), change.get("reason_wire")) or "")[:300],
                        "copies": [],
                    },
                )
                fault["copies"].append(earner)
                continue
            if tunnel_status == "missing" or (held is False and tunnel_status not in _LIVE_STATES):
                shared = entry.get("tunnel_shared") or tunnel_status == "missing"
                tunnel = (
                    f"{constants.CONTAINER_PREFIX}tunnel-p{pid}"
                    if shared
                    else f"{constants.CONTAINER_PREFIX}tunnel-{slug}-p{pid}"
                )
                # One alert per tunnel, however many copies leave through it.
                fault = tunnel_faults.setdefault(
                    _proxied_subject(tunnel, wid),
                    {**base, "what": "tunnel", "tunnel": tunnel, "gone": tunnel_status == "missing", "copies": []},
                )
                fault["copies"].append(earner)
                continue
            if held is False and str(entry.get("status") or "") not in _LIVE_STATES:
                faults[_proxied_subject(earner, wid)] = {**base, "what": "copy_down"}
        faults.update(tunnel_faults)

        for subject in faults:
            _proxied_first_seen.setdefault(subject, now)
        for subject in list(_proxied_first_seen):
            if subject not in faults and _proxied_subject_worker(subject) not in unjudged:
                _proxied_first_seen.pop(subject)

        alerting: dict[str, tuple[str, str]] = {}
        for subject, fault in faults.items():
            start = _proxied_first_seen[subject]
            # A fresh copy gets the whole grace from its record, so a slow first pull is not news.
            created = placement._sqlite_time(fault.get("created_at"))
            if created is not None and fault["what"] not in ("tunnel", "tunnel_stuck"):
                start = max(start, created)
            if subject not in stored and now - start < CONTAINER_DOWN_GRACE:
                continue
            alerting[subject] = _proxied_alert_text(fault, _proxied_first_seen[subject])

        for subject in stored:
            if subject in faults or _proxied_subject_worker(subject) in unjudged:
                continue
            await database.clear_alerts("proxied", subject)
            logger.info("%s is back, or no longer expected; cleared its alert", subject)
        for subject in list(_proxied_bell):
            if subject not in alerting and (subject in faults or _proxied_subject_worker(subject) not in unjudged):
                _proxied_bell.pop(subject)

        for subject, (title, message) in alerting.items():
            _proxied_bell[subject] = {
                "kind": "proxied",
                "platform": subject.rpartition("@")[0],
                "error": message,
                "focus_target": subject,
            }
            if alert_id := await database.record_alert("proxied", subject, message):
                _spawn(_push_alert("proxied", subject, title, message, alert_id))
        _collector_alerts = [a for a in _collector_alerts if a.get("kind") != "proxied"]
        _collector_alerts.extend(_proxied_bell.values())
    except Exception as exc:  # noqa: BLE001 - a diagnostic must not break the health check
        logger.warning("Proxied-copy check failed: %s", exc)


def _proxied_alert_text(fault: dict[str, Any], since: datetime) -> tuple[str, str]:
    """The push title and the message of one proxied-copy fault."""
    svc, box, proxy = fault["svc"], fault["box"], fault["proxy"]
    if fault["what"] == "recovery_skipped":
        reason = fault["reason"].strip().rstrip(".") or t("alert.proxied.no_reason")
        return (
            t("alert.proxied.recovery_skipped_title", svc=svc, box=box),
            t("alert.proxied.recovery_skipped_detail", svc=svc, proxy=proxy, box=box, reason=reason),
        )
    if fault["what"] == "start_needs_approval":
        earner = fault["earner"]
        return (
            t("alert.proxied.needs_approval_title", svc=svc, box=box),
            t("alert.proxied.needs_approval", proxy=proxy, svc=svc, earner=earner, box=box),
        )
    if fault["what"] == "tunnel_stuck":
        tunnel, copies = fault["tunnel"], ", ".join(sorted(fault["copies"]))
        try:
            minutes = max(int(fault.get("age") or 0), 0) // 60
        except (TypeError, ValueError):
            minutes = 0
        if minutes >= 60:
            age = t("alert.proxied.age_hours", h=minutes // 60, m=minutes % 60)
        else:
            age = t("alert.proxied.age_minutes", m=minutes)
        # The message ends the reason with its own full stop, in its own script.
        reason = fault.get("reason", "").strip().rstrip(".") or t("alert.proxied.no_reason")
        return (
            t("alert.proxied.tunnel_stuck_title", proxy=proxy, box=box),
            t("alert.proxied.tunnel_stuck", proxy=proxy, box=box, age=age, reason=reason, tunnel=tunnel, copies=copies),
        )
    if fault["what"] == "tunnel":
        tunnel, copies = fault["tunnel"], ", ".join(sorted(fault["copies"]))
        if fault["gone"]:
            return (
                t("alert.proxied.tunnel_gone_title", tunnel=tunnel, box=box),
                t("alert.proxied.tunnel_gone", tunnel=tunnel, proxy=proxy, box=box, copies=copies),
            )
        return (
            t("alert.proxied.tunnel_down_title", tunnel=tunnel),
            t(
                "alert.proxied.tunnel_down",
                tunnel=tunnel,
                proxy=proxy,
                box=box,
                since=f"{since:%Y-%m-%d %H:%M}",
                copies=copies,
            ),
        )
    earner = fault["earner"]
    if fault["what"] == "copy_missing":
        return (
            t("alert.proxied.copy_missing_title", earner=earner, box=box),
            t("alert.proxied.copy_missing", svc=svc, proxy=proxy, earner=earner, box=box),
        )
    return (
        t("alert.proxied.copy_down_title", earner=earner),
        t("alert.proxied.copy_down", svc=svc, proxy=proxy, earner=earner, since=f"{since:%Y-%m-%d %H:%M}", box=box),
    )


# The bell entries the traffic-stall check stands behind, keyed by alert subject
# (container@worker id) and re-added after every collection like the
# container-down ones.
_stall_bell: dict[str, dict[str, Any]] = {}
# One push per stall. The row is cleared when the copy carries traffic again or
# no longer runs, and that is what re-arms it.
_STALL_COOLDOWN_HOURS = 24 * 365 * 10
# What "no longer runs" means for a copy its box still lists, as for the
# container-down check. Restarting is not stopped: a crash loop lists the copy
# as restarting between runs, and clearing there re-armed a push on each run.
_STALL_STOPPED_STATES = ("exited", "dead")


def _stall_text(name: str, box: str, stall: traffic_stall.Stall, hours: int) -> tuple[str, str]:
    """The push title and the message of one stalled copy.

    What to do comes before the last sentence: the bell shows only the first
    _MAX_ALERT_ERROR_LEN characters.
    """

    def mb(rate: float) -> str:
        if rate < 0.1 * traffic_stall.MB:
            return t("alert.stall.under_tenth_mb", mb=i18n.decimal(0.1))
        return t("alert.stall.mb", mb=i18n.decimal(rate / traffic_stall.MB))

    return (
        t("alert.stall.title", name=name, box=box),
        t("alert.stall", name=name, box=box, sent=mb(stall.sent), hours=hours, peers=mb(stall.peers)),
    )


@i18n.owner_text
async def _traffic_stall_check(workers: list[dict[str, Any]], statuses: list[dict[str, Any]]) -> None:
    """Alert when a running copy carries almost no traffic while the service's other copies are busy.

    Only for services whose catalog entry declares docker.traffic_stall
    (app/traffic_stall.py). The container is up and the account still earns
    from the other copies, so no other check sees it. Alerts only: it never
    restarts anything. An alert clears when its copy carries traffic again,
    is stopped or gone from its box, its box is removed, or its service no
    longer declares the check. A copy that cannot be judged neither raises nor
    clears: its box is offline, cannot read Docker or sent a partial list, Docker
    lists it as restarting (a crash loop would otherwise push on every run), an
    hour has no reading, or the other copies are quiet too. Never raises.
    """
    global _collector_alerts
    try:
        specs = {
            svc["slug"]: spec
            for svc in catalog.get_services()
            if not _is_dead_service(svc["slug"]) and (spec := traffic_stall.spec_of(svc))
        }
        now = time.time()
        stalled: dict[traffic_stall.Copy, tuple[str, traffic_stall.Stall, int]] = {}
        carrying: set[traffic_stall.Copy] = set()
        if specs:
            longest = max(spec.hours for spec in specs.values())
            rows = await database.get_usage_hourly(traffic_stall.last_whole_hour(now) - 3600 * (longest - 1))
            for slug, spec in specs.items():
                found, busy = traffic_stall.judge([r for r in rows if r.get("slug") == slug], spec, now)
                stalled.update({copy: (slug, stall, spec.hours) for copy, stall in found.items()})
                carrying |= busy
        boxes = {str(w.get("id")): w for w in workers}
        online = {wid: w for wid, w in boxes.items() if w.get("status") == "online"}
        # A box whose list may leave out a copy that still runs there.
        unsure = {
            wid for wid, w in online.items() if placement.is_blind(w) or _heartbeat_partial(placement.system_info(w))
        }
        running = {
            (s.get("_worker_id"), str(s.get("name"))): s.get("slug") for s in statuses if s.get("status") == "running"
        }
        listed = {(s.get("_worker_id"), str(s.get("name"))): s.get("slug") for s in statuses}
        stopped = {
            (s.get("_worker_id"), str(s.get("name"))) for s in statuses if s.get("status") in _STALL_STOPPED_STATES
        }

        alerting: dict[str, tuple[str, str]] = {}
        for (wid, container), (slug, stall, hours) in stalled.items():
            if running.get((wid, container)) != slug or str(wid) not in online:
                continue
            name = (catalog.get_service(slug) or {}).get("name") or slug
            box = str(online[str(wid)].get("name") or wid)
            alerting[f"{container}@{wid}"] = _stall_text(name, box, stall, hours)

        for subject in await database.get_alert_subjects("stall") | set(_stall_bell):
            if subject in alerting:
                continue
            container, _, wid_text = subject.rpartition("@")
            worker = boxes.get(wid_text)
            if worker is not None:
                if wid_text not in online or wid_text in unsure:
                    continue  # Its box is offline or cannot list what runs: it cannot say.
                copy = (worker.get("id"), container)
                if running.get(copy) in specs and copy not in carrying:
                    continue  # Still running and still quiet, or undecided.
                if listed.get(copy) in specs and copy not in running and copy not in stopped:
                    continue  # Restarting (a crash loop) or caught mid-start: not stopped.
            await database.clear_alerts("stall", subject)
            _stall_bell.pop(subject, None)
            logger.info("%s carries traffic again, stopped or is gone; cleared its stall alert", subject)

        for subject, (title, message) in alerting.items():
            _stall_bell[subject] = {
                "kind": "stall",
                "platform": subject.rpartition("@")[0],
                "error": message,
                "focus_target": subject,
            }
            if alert_id := await database.record_alert("stall", subject, message, cooldown_hours=_STALL_COOLDOWN_HOURS):
                _spawn(_push_alert("stall", subject, title, message, alert_id))
        _collector_alerts = [a for a in _collector_alerts if a.get("kind") != "stall"]
        _collector_alerts.extend(_stall_bell.values())
    except Exception as exc:  # noqa: BLE001 - a diagnostic must not break the health check
        logger.warning("Traffic-stall check failed: %s", exc)


# When each worker was first seen unable to reach Docker, keyed by client_id.
_docker_first_seen: dict[str, datetime] = {}
# The bell entries the Docker check stands behind, keyed by client_id and
# re-added after every collection like the container-down ones.
_docker_bell: dict[str, dict[str, str]] = {}
#: Where the alert sends the owner for the cause and the lasting fix.
DOCKER_LOST_DOC = "https://geiserx.github.io/CashPilot/faq/#worker-lost-docker"


@i18n.owner_text
async def _worker_docker_check(workers: list[dict[str, Any]] | None = None) -> None:
    """Alert when an online worker has not been able to reach Docker for CONTAINER_DOWN_GRACE.

    Such a worker heartbeats on time and stays green on the fleet page, while
    it can start, stop or see nothing: on 2026-11-17 one ran like that for 17
    hours after a Docker update replaced the socket its proxy had bound, and the
    only trace was a log line here (_report_blind_workers). One alert per
    worker, keyed by client_id, cleared when it reports Docker again or is
    removed. An offline worker has its own alert and its last heartbeat says
    nothing about now, so it neither raises nor clears. A phone or a Desktop
    has no Docker to lose. Never raises.
    """
    global _collector_alerts
    try:
        if workers is None:
            workers = await database.list_workers()
        now = datetime.now(UTC)
        stored_at = await database.get_alert_first_times("docker")
        stored = set(stored_at)
        blind: dict[str, dict[str, Any]] = {}
        unjudged: set[str] = set()
        for w in workers:
            cid = str(w.get("client_id") or w.get("name"))
            if w.get("status") != "online":
                unjudged.add(cid)
            elif placement.docker_lost(w):
                blind[cid] = w
        for cid, w in blind.items():
            # The worker's own clock wins when it reports one: it runs on through
            # a UI restart and starts over when Docker came back and failed
            # again between two checks, so a new outage gets its own grace.
            reported = _docker_reported_start(w)
            if reported is not None:
                _docker_first_seen[cid] = reported
            elif cid not in _docker_first_seen:
                _docker_first_seen[cid] = _docker_outage_start(stored_at.get(cid), now)
        for cid in list(_docker_first_seen):
            if cid not in blind and cid not in unjudged:
                _docker_first_seen.pop(cid)

        alerting: dict[str, tuple[str, str, str]] = {}
        for cid, w in blind.items():
            # A stored alert (a UI restart) stands at once; a new outage waits out the grace.
            if cid not in stored and now - _docker_first_seen[cid] < CONTAINER_DOWN_GRACE:
                continue
            name = str(w.get("name") or cid)
            alerting[cid] = (name, *_docker_alert_text(name, w, _docker_first_seen[cid]))

        for cid in stored:
            if cid in blind or cid in unjudged:
                continue
            await database.clear_alerts("docker", cid)
            logger.info("Worker %s reaches Docker again, or is gone; cleared its Docker alert", cid)
        for cid in list(_docker_bell):
            if cid not in alerting and cid not in unjudged:
                _docker_bell.pop(cid)

        for cid, (name, title, message) in alerting.items():
            _docker_bell[cid] = {"kind": "docker", "platform": name, "client_id": cid, "error": message}
            if alert_id := await database.record_alert("docker", cid, message):
                _spawn(_push_alert("docker", cid, title, message, alert_id))
        _collector_alerts = [a for a in _collector_alerts if a.get("kind") != "docker"]
        _collector_alerts.extend(_docker_bell.values())
    except Exception as exc:  # noqa: BLE001 - a diagnostic must not break the health check
        logger.warning("Worker Docker check failed: %s", exc)


def _docker_reported_start(worker: dict[str, Any]) -> datetime | None:
    """When the worker says its outage began: its last heartbeat less the seconds it reported.

    The worker's own clock, so a UI restart does not start the grace again.
    None for a worker from before docker_unreachable_for.
    """
    seconds = placement.system_info(worker).get("docker_unreachable_for")
    at = placement._sqlite_time(worker.get("last_heartbeat"))
    if at is None or isinstance(seconds, bool) or not isinstance(seconds, int) or seconds < 0:
        return None
    with contextlib.suppress(OverflowError):
        return at - timedelta(seconds=seconds)
    return None


def _docker_outage_start(alerted_at: str | None, now: datetime) -> datetime:
    """When an outage this check first sees began.

    A new one began now. One that already holds a stored alert is one the UI
    forgot by restarting: it was alerted at the first check past the grace, so
    it began a grace before that, not at the restart.
    """
    with contextlib.suppress(TypeError, ValueError):
        return datetime.strptime(str(alerted_at), "%Y-%m-%d %H:%M:%S").replace(tzinfo=UTC) - CONTAINER_DOWN_GRACE
    return now


def _docker_alert_text(name: str, worker: dict[str, Any], since: datetime) -> tuple[str, str]:
    """The push title and the message for a worker that cannot reach Docker.

    The fix comes first: the bell shows only the first _MAX_ALERT_ERROR_LEN
    characters, and the push carries the rest. The link follows the fix, before
    the optional cause: notify cuts a push at its own limit, and a link at the
    end lost its tail for a long worker name.
    """
    access = placement.system_info(worker).get("docker_access")
    cause = " " + t("alert.docker.cause")
    if access == "socket":
        fix = t("alert.docker.fix_socket")
        cause = ""
    elif access in ("proxy", "proxy_and_socket"):
        fix = t("alert.docker.fix_proxy")
    else:
        # A worker from before docker_access: a compose install has the proxy
        # since 2026-11-06, an Unraid or older one holds the socket itself.
        fix = t("alert.docker.fix_either")
    return (
        t("alert.docker.title", name=name),
        t("alert.docker", name=name, since=f"{since:%Y-%m-%d %H:%M}", fix=fix, doc=DOCKER_LOST_DOC) + cause,
    )


_account_disabled_pushes: set[int] = set()
_account_disabled_push_sent: dict[int, str] = {}


@i18n.owner_text
async def _push_account_disabled_alert(kind: str, subject: str, title: str, message: str, alert_id: int) -> None:
    if alert_id in _account_disabled_pushes:
        return
    _account_disabled_pushes.add(alert_id)
    try:
        # The dedupe refresh may have returned an ID read before acknowledgement.
        if await database.alert_push_pending(alert_id):
            if alert_id not in _account_disabled_push_sent:
                if not await _push_alert(kind, subject, title, message, alert_id):
                    return
                _account_disabled_push_sent[alert_id] = subject
            await database.acknowledge_alert_push(alert_id)
        _account_disabled_push_sent.pop(alert_id, None)
    finally:
        _account_disabled_pushes.discard(alert_id)


def _release_push_floor(subject: str) -> None:
    """Release a worker's offline push floor, under the install id too if the phone moved while the push was out."""
    _worker_last_offline_push.pop(subject, None)
    if moved := _moved_worker_ids.get(subject):
        _worker_last_offline_push.pop(moved, None)


async def _push_alert(
    kind: str,
    subject: str,
    title: str,
    message: str,
    alert_id: int,
    *,
    urgent: bool | None = None,
    local: datetime | None = None,
) -> bool:
    """Push an alert out-of-band, and make a total delivery failure retryable.

    Return False when the next cycle should try the push again. Most kinds
    re-arm by deleting their dedupe row. Account-disabled alerts retain their
    evidence row and keep its delivery pending until acknowledged.

    Settings > Notifications decides first (app/notify_prefs.py). A push the
    household turned off, or one quiet hours hold back, is dropped and its row
    stands: deleting it would push it again on the next cycle, which is the
    retry path for a delivery that failed, not for one nobody wanted. The bell
    still lists it. ``urgent`` is for quiet hours set to "Urgent problems
    only"; None means the kind decides (notify_prefs.URGENT_KINDS). ``local``
    is the owner's local time when the caller already has it.

    The dedupe row is committed BEFORE this runs, so a failed delivery used to
    disarm the alert for the whole cooldown window: ntfy unreachable in the
    minute a collector broke meant one WARNING in a container log and 24 silent
    hours — the push path's own failure was the one failure it could not
    report. When no target accepts the message, the row THIS delivery owns
    (record_alert's returned id) is deleted so the next collection cycle
    records-and-pushes again — by id, never by (kind, subject), because a
    recovery and a fresh failure can insert a newer row while this push was in
    flight, and taking that row's dedupe with ours would double-notify. The
    outcome feeds a metric either way so dead delivery is visible to
    Prometheus instead of indistinguishable from health.
    """
    if urgent is None:
        urgent = kind in notify_prefs.URGENT_KINDS
    if local is None and notify_prefs.needs_clock(kind):
        local = await _obligations_now()
    if not notify_prefs.should_push(kind, local, urgent=urgent):
        logger.info("Not pushing the %s alert for %s: Settings > Notifications holds it back", kind, subject)
        if kind == "worker":
            # Nothing was pushed, so the floor armed at spawn must not hold back
            # the next outage of this box, which the settings may let through.
            _release_push_floor(subject)
        if kind in notify_prefs.WAITS and local is not None and notify_prefs.in_quiet_hours(local):
            # A waiting reminder reached during quiet hours must go out after
            # quiet hours end; keeping its row would suppress it for the full cooldown.
            with contextlib.suppress(Exception):
                await database.delete_alert(alert_id)
            return False
        return True
    try:
        delivered = await notify.send(title, message, kind=kind, subject=subject)
    except Exception as exc:  # noqa: BLE001 - a notifier crash must never kill collection
        logger.warning("Alert push for %s/%s crashed: %s", kind, subject, notify.redact(str(exc)))
        delivered = 0
    if not notify.is_enabled():
        # Nothing is configured: the bell is the only channel, the row must
        # stand (clearing it would re-insert every cycle and churn the bell),
        # and delivery metrics would only count an absence.
        return True
    metrics.record_notify_delivery(bool(delivered))
    if not delivered:
        if kind == "account_disabled":
            logger.warning("No notification target accepted the account-disabled alert for %s; will retry", subject)
            return False
        # The worker push floor is armed at spawn time, before the outcome is
        # known — a TOTAL delivery failure must release it, or the un-dedupe
        # retry below would be suppressed for the whole floor window and the
        # "will retry on the next cycle" promise becomes false.
        if kind == "worker":
            _release_push_floor(subject)
        try:
            undeduped = await database.delete_alert(alert_id)
        except Exception as exc:  # noqa: BLE001
            undeduped = False
            logger.warning("Could not un-dedupe alert %s after failed delivery: %s", alert_id, exc)
        # A row that carries push_pending (database.PUSH_PENDING_KINDS) and
        # survived still retries: record_alert hands its id back.
        retries = undeduped or kind in database.PUSH_PENDING_KINDS
        if retries:
            logger.warning(
                "No notification target accepted the %s alert for %s — will retry on the next cycle",
                kind,
                subject,
            )
        else:
            # Saying "will retry" when the dedupe row survived would be false.
            logger.warning(
                "No notification target accepted the %s alert for %s, and the dedupe row could "
                "not be released — the next push waits out the cooldown window",
                kind,
                subject,
            )
        return not retries
    return True


@i18n.owner_text
async def _detect_payout(
    result: Any, *, account: database.PayoutAccount | None = None, previous: float | None | Literal["lookup"] = "lookup"
) -> dict[str, str] | None:
    """Notice a balance drop that looks like a cashout, and ask.

    Never records income on its own. A balance also falls for a provider
    correction or a reset session, and an unconfirmed guess written as earnings
    corrupts lifetime-earned permanently and invisibly.

    Returns the alert to show the user, or None. It has to be RETURNED rather
    than filed and forgotten: the bell renders one in-memory list built during
    the collection run, and this function runs in the success branch that never
    touched that list — so a detected payout was written to the database and
    then never shown to anybody, which defeats the point of asking.
    """
    account_args = {"account": account} if account is not None else {}
    try:
        # Another currency means the user switched coins: no drop to compare.
        # A balance read before the account changed belongs to its old tier.
        # Collection supplies the pre-write snapshot, including explicit
        # None for the very first reading. Direct callers still look it up.
        if previous == "lookup":
            if account_key := catalog.payout_account_key(result.platform):
                previous = await database.get_latest_balance(result.platform, result.currency, account_key=account_key)
            else:
                previous = await database.get_latest_balance(result.platform, result.currency)
        if previous is None:
            return None
        try:
            regained = payouts.balance_change(previous, result.balance)
            withdrawn = await database.withdraw_recovered_payout(
                result.platform, regained, currency=result.currency, **account_args
            )
        except Exception as exc:  # noqa: BLE001 - must never block detecting a new payout
            withdrawn = False
            logger.warning("Could not check %s for a recovered payout: %s", result.platform, exc)
        if withdrawn:
            # The drop was one bad reading, not a cashout: the question is taken back.
            logger.info("%s balance recovered; withdrew the probable payout question", result.platform)
            return None
        probable = payouts.detect(
            previous,
            result.balance,
            catalog.get_service(result.platform),
            result.currency,
            threshold=getattr(result, "payout_threshold", None),
        )
        if not probable:
            return None
        payout_id = await database.record_probable_payout(
            platform=result.platform,
            amount=probable["amount"],
            currency=result.currency,
            fx_rate_usd=exchange_rates.to_usd(1.0, result.currency),
            **account_args,
        )
        if payout_id is None:
            # One already pending for this platform; a second prompt for the
            # same event teaches the user to dismiss them.
            return None
        if alert_id := await database.record_alert("payout", result.platform, probable["reason"]):
            # The one alert that asks a QUESTION — unanswered, the payout never
            # counts toward lifetime earnings, so the headline number stays
            # wrong until a human replies. It was the only pushable kind that
            # never pushed: recorded, belled, and then waiting for someone to
            # happen to open the UI. The record_alert gate was already here,
            # its boolean just went unread.
            _spawn(
                _push_alert(
                    "payout",
                    result.platform,
                    t("alert.title.payout", name=result.platform),
                    probable["reason"],
                    alert_id,
                )
            )
        return {"kind": "payout", "platform": result.platform, "error": probable["reason"]}
    except Exception as exc:
        # Earnings collection must not fail because payout detection did.
        logger.warning("Payout detection failed for %s: %s", getattr(result, "platform", "?"), exc)
    return None


async def _pending_payout_alerts(seen: set[str] | None = None) -> list[dict[str, str]]:
    """One alert per payout still waiting for a yes or no.

    The question outlives the collection run that noticed it. Rebuilding the
    bell only from what was just detected made the prompt disappear on the next
    run, which is the one thing a prompt must not do — an unanswered payout is
    unanswered until the user answers it.
    """
    seen = seen or set()
    try:
        rows = await database.get_payouts()
    except Exception as exc:
        logger.warning("Could not load pending payouts for the alert bell: %s", exc)
        return []
    pending: list[dict[str, str]] = []
    for row in rows:
        platform = row.get("platform", "")
        if row.get("confirmed") or platform in seen:
            continue
        seen.add(platform)
        amount = row.get("amount")
        currency = row.get("currency") or ""
        pending.append(
            {
                "kind": "payout",
                "platform": platform,
                "error": (
                    t("alert.payout.pending", amount=payouts.format_amount(amount, currency), currency=currency)
                    if currency.strip()
                    else t("alert.payout.pending_no_unit", amount=payouts.format_amount(amount, currency))
                )
                if isinstance(amount, int | float)
                else t("alert.payout.pending_unknown"),
            }
        )
    return pending


async def _collect_bounded(collector) -> Any:
    """Run a single collector's `collect()` under the shared concurrency limit.

    A raised exception is converted into an EarningsResult HERE, while the
    collector -- and with it the platform name -- is still in hand. It used to
    propagate to the gather(), where the platform was unrecoverable: the
    failure was logged as an anonymous line and produced no alert, no bell
    entry and no metric. A collector that raised was invisible to the user
    (CashPilot-5bdm).
    """
    from app.collectors import base as collectors_base

    async with _collection_semaphore:
        try:
            result = await collector.collect()
            # The UTC day the provider answered, not the day the run gets to
            # writing it: a reading taken at 23:59 belongs to that day.
            with contextlib.suppress(AttributeError, TypeError):
                observed_at = datetime.now(UTC)
                result.observed_on = observed_at.strftime("%Y-%m-%d")
                result.observed_at = observed_at
            return result
        except Exception as exc:
            collectors_base.log_failure(logger, collector.platform or type(collector).__name__, exc)
            return collectors_base.EarningsResult(
                platform=collector.platform or type(collector).__name__,
                balance=0.0,
                error=collectors_base.describe_exception(exc),
                error_kind=collectors_base.classify_exception(exc),
                observed_at=datetime.now(UTC),
            )


async def _offline_worker_alerts() -> list[dict[str, str]]:
    """Bell entries for every worker currently marked offline.

    Derived from the workers table on each rebuild rather than carried in
    memory: the collection loop replaces _collector_alerts wholesale every
    hour, and an entry that lived only in the list would be dropped there —
    silently un-reporting a machine that is still down. Recovery needs no
    bookkeeping either: the next heartbeat flips the row back to online and
    the entry stops being derived.
    """
    try:
        workers = await database.list_workers()
    except Exception as exc:  # noqa: BLE001 - the bell must not take down collection
        logger.warning("Could not derive offline-worker alerts: %s", exc)
        return []
    entries: list[dict[str, str]] = []
    for w in workers:
        if w.get("status") == "offline" and w.get("last_heartbeat"):
            entries.append(
                {
                    "kind": "worker",
                    "platform": w["name"],
                    # Identity travels beside the display name: recovery and
                    # dedupe match on client_id, because two hosts can share a
                    # hostname and hostnames churn across recreates.
                    "client_id": w.get("client_id") or w["name"],
                    "error": t("alert.worker.offline_since", since=w["last_heartbeat"]),
                }
            )
    return entries


def _quiet_days_by_platform() -> dict[str, int]:
    """Each catalog entry's collector.quiet_days, for the services that declare one."""
    out: dict[str, int] = {}
    for svc in catalog.get_services():
        raw = (svc.get("collector") or {}).get("quiet_days")
        with contextlib.suppress(TypeError, ValueError):
            if raw is not None and int(raw) > 0:
                out[svc["slug"]] = int(raw)
    return out


def _flatline_message(flat: dict[str, Any]) -> str:
    name = (catalog.get_service(flat["platform"]) or {}).get("name") or flat["platform"]
    days = flat.get("days_flat")
    span = " " + t("alert.flatline.span", days=days) if days else ""
    if flat.get("last_increase") is None:
        if flat.get("since"):
            return t("alert.flatline.never_since", name=name, since=str(flat["since"]), span=span)
        return t("alert.flatline.never", name=name, span=span)
    gap = flat.get("usual_gap_days")
    rhythm = t("alert.flatline.rhythm", gap=gap) if gap else t("alert.flatline.rhythm_rare")
    return t("alert.flatline.quiet", name=name, last=flat["last_increase"], span=span, rhythm=rhythm)


# One push per quiet spell. The default 24 h cooldown would repeat the push
# every day the balance stays flat; the alert row is cleared when the balance
# grows, and that is what re-arms it.
_FLATLINE_COOLDOWN_HOURS = 24 * 365 * 10


@i18n.owner_text
async def _flatline_check(
    collected: set[str] | None = None,
    deployments: list[dict[str, Any]] | None = None,
    statuses: list[dict[str, Any]] | None = None,
    unlinked: set[str] | None = None,
) -> list[dict[str, str]]:
    """Give a heads-up on a service whose balance has stopped growing.

    A container can be up and a collector can authenticate happily while the
    balance never moves. Every other view of the system looks healthy, so
    nothing else would surface it.

    Soft evidence, so it is held back unless everything else is fine: the
    collector succeeded this run (``collected``), and a service with a container
    has a copy running on an online worker (``statuses`` only lists online
    workers). A container that is down has its own alert, and an offline worker
    its own. When a precondition fails the alert is neither raised nor cleared;
    it clears only when the balance grows, so a payout or a restart cannot
    re-arm it into a second push.

    Never raises: this is a diagnostic, and a diagnostic must not be able to
    take down the collection run it is diagnosing.
    """
    bell: list[dict[str, str]] = []
    try:
        first_deployed = {d["slug"]: d.get("deployed_at") or "" for d in deployments or []}
        flat_services = await database.get_flatlined_services(
            quiet_days=_quiet_days_by_platform(), first_deployed=first_deployed
        )
        flat_now = {f["platform"] for f in flat_services}

        # Clear the row for anything that has started earning again, so its
        # next quiet spell notifies instead of being deduped into silence.
        for recovered in await database.get_alert_subjects("flatline") - flat_now:
            await database.clear_alerts("flatline", recovered)
            logger.info("%s is earning again; cleared its flatline alert", recovered)

        has_container = {d["slug"] for d in deployments or [] if d.get("status") != "external"}
        running = {s["slug"] for s in statuses or [] if s.get("status") == "running"}
        for flat in flat_services:
            platform = flat["platform"]
            if collected is not None and platform not in collected:
                continue
            # A collector found a deployed device that is not on the account,
            # and its notice already names that cause; a vaguer heads-up for
            # the same service would only repeat it.
            if unlinked and platform in unlinked:
                continue
            if statuses is not None and platform in has_container and platform not in running:
                continue
            message = _flatline_message(flat)
            # Built for EVERY flatlined service, not only the ones that clear
            # record_alert's cooldown. The cooldown exists to stop repeat
            # NOTIFICATIONS; the bell is a standing statement of what is true
            # right now.
            bell.append({"kind": "flatline", "platform": platform, "error": message})
            if alert_id := await database.record_alert(
                "flatline", platform, message, cooldown_hours=_FLATLINE_COOLDOWN_HOURS
            ):
                name = (catalog.get_service(platform) or {}).get("name") or platform
                _spawn(_push_alert("flatline", platform, t("alert.title.flatline", name=name), message, alert_id))
    except Exception as exc:
        logger.warning("Flatline check failed: %s", exc)
        # The check's own failure must not render as health: an empty return
        # here is indistinguishable from "nothing is flatlined", so a broken
        # query would silently retire the only detector this class of fault has.
        bell.append(
            {
                "kind": "flatline",
                "platform": "flatline check",
                "error": "The flatline check itself failed — earning anomalies are NOT being watched. See server logs.",
            }
        )
    return bell


async def _warm_collector_alerts() -> None:
    """Restore persisted collector alerts into the in-memory list the UI bell reads.

    Without this, a restart clears the bell while the collector is still broken, and
    the operator is told everything is fine until the next hourly run.
    """
    global _collector_alerts, _collection_has_run
    alert_read_failed = False
    try:
        stored = await database.list_alerts(limit=100)
    except Exception as exc:
        logger.warning("Could not restore persisted alerts: %s", exc)
        stored = []
        alert_read_failed = True
    # Newest-first, keeping only the most recent row per subject: a normal run puts
    # exactly one entry per failing platform in this list, and the restored bell must
    # look the same rather than showing one row per historical message.
    seen: set[str] = set()
    restored: list[dict[str, str]] = []
    for alert in stored:
        # Payouts belong here too. Dropping every non-collector kind meant a
        # detected payout was recorded and then never shown, so the prompt the
        # user is supposed to answer never appeared. Dedup by kind AND subject:
        # a platform can legitimately have both a failing collector and a
        # pending payout, and they are different things to tell someone.
        # flatline belongs here for the same reason payout does: it is recorded,
        # and without this it is dropped on the way to the bell, so a restart
        # silently clears a warning about a service that is still not earning.
        # worker likewise: an offline machine must survive a UI restart. And
        # notice: #326 made notices durable and deduped, but a restart dropped
        # them from the bell while their 24h push-dedupe survived — so a
        # recovery inside the gap skipped clear_alerts and the stale row
        # swallowed the next genuine warning.
        if alert["kind"] not in (
            "collector",
            "payout",
            "flatline",
            "worker",
            "notice",
            "container",
            "missing",
            "account_disabled",
            "proxied",
            "docker",
            "stall",
            "retention",
        ):
            continue
        key = f"{alert['kind']}:{alert['subject']}"
        if key in seen:
            continue
        seen.add(key)
        if alert["kind"] == "account_disabled" and not await _restore_account_disabled(alert):
            continue
        message = alert["message"]
        if alert["kind"] == "notice":
            # A row stored before notices masked device ids holds the full id
            # and claim link; every role reads the bell, so mask it on the way in.
            message = notify.redact(await _mask_service_device_ids(alert["subject"], message))
        entry = {"kind": alert["kind"], "platform": alert["subject"], "error": message}
        if alert.get("category"):
            entry["category"] = alert["category"]
        restored.append(entry)
    # Worker alerts are stored under client_id (the identity); the bell shows
    # people a NAME. Resolve display names in one pass, keeping the client_id
    # beside it for recovery matching. A worker deleted since the alert was
    # stored keeps the raw id — still actionable, never wrong.
    worker_entries = [e for e in restored if e["kind"] in ("worker", "docker")]
    if worker_entries:
        with contextlib.suppress(Exception):
            names = {w.get("client_id"): w["name"] for w in await database.list_workers()}
            for e in worker_entries:
                e["client_id"] = e["platform"]
                e["platform"] = names.get(e["platform"], e["platform"])
    # A capped proxy is restored from the proxies table, which says whether the
    # cap still holds; the alerts table only says it once did.
    restored.extend(await _proxy_cap_alerts())
    _collector_alerts = _with_account_disabled(restored)
    if alert_read_failed:
        _collector_alerts.append({"platform": "alerts", "error": "Could not restore saved alerts. See server logs."})
    # The collection rebuild re-adds _missing_bell, not the restored list, so a
    # restored missing alert goes there too, with no scope: until the next
    # health check names its boxes, the bell offers no Forget for it.
    for e in restored:
        if e["kind"] == "missing":
            name = (catalog.get_service(e["platform"]) or {}).get("name") or e["platform"]
            _missing_bell.setdefault(e["platform"], {**e, "name": name})
    # A stopped data retention, so the hourly rebuild keeps it until a purge succeeds.
    for e in restored:
        if e["kind"] == "retention":
            _retention_bell.setdefault(e["platform"], e)
    # And a worker's Docker alert, under its client_id, so the next check owns it.
    for e in restored:
        if e["kind"] == "docker":
            _docker_bell.setdefault(e.get("client_id") or e["platform"], e)
    # Likewise a proxied-copy or a traffic-stall alert, under the container name its subject carries.
    for e in restored:
        if e["kind"] in ("proxied", "stall"):
            subject = e["platform"]
            e["platform"] = subject.rpartition("@")[0] or subject
            e["focus_target"] = subject
            (_proxied_bell if e["kind"] == "proxied" else _stall_bell).setdefault(subject, e)
    # Keep the bell's checked state across restarts, including runs with no
    # earnings or alerts. Older databases can still infer it from either.
    try:
        last_attempt = await database.last_collection_attempt()
        if last_attempt is not None:
            _collection_has_run = True
            if not last_attempt:
                _set_collection_bell_alert("Collection run failed — see server logs")
            return
    except Exception as exc:  # noqa: BLE001 - fall back to earnings
        logger.warning("Could not restore the last collection attempt: %s", exc)
    if restored:
        _collection_has_run = True
        return
    try:
        _collection_has_run = bool(await database.get_earnings_summary())
    except Exception as exc:  # noqa: BLE001 - a warm-up must not block startup
        logger.warning("Could not tell whether a collection has run before: %s", exc)


async def _track_fully_configured_services() -> int:
    """Give every fully-credentialled service a deployment row, so it is collected.

    Collection iterates DEPLOYMENT ROWS (``make_collectors``), so a service with
    no row is never collected however complete its credentials are. Saving
    credentials has created that row since the fix in #187 — but only at save
    time, and nothing has ever repaired a database written before it.

    That leaves the upgrade path in exactly the state the fix was meant to end:
    credentials stored under an older version show the green "Configured" badge,
    no collector is ever built for them, and no earnings arrive. Nothing prompts
    the user to re-save, because as far as the UI is concerned everything is
    already correct. So this runs once per start and is idempotent — a slug that
    already has a row of any status is left exactly as it is, because that row
    may carry a real container id and spec that must not be replaced with an
    empty placeholder.

    Returns the number of rows created, for the log line and the tests.
    """
    from app.collectors import fully_configured_slugs

    try:
        config = await database.get_config() or {}
        if not isinstance(config, dict):
            return 0
        existing = {d.get("slug") for d in await database.get_deployments()}
        # Removed from the whole fleet by the user: saved credentials are not a
        # reason to bring it back. Deploying it, or saving a changed value or a
        # retyped secret for it in Settings, lifts this (api_set_config,
        # database.save_deployment).
        removed = await database.removed_slugs()
        # An imported login waits for its deploy or a save in Settings (api_set_config).
        waiting = await database.import_waiting_slugs()
        tracked = 0
        for slug in sorted(fully_configured_slugs(config)):
            svc = catalog.get_service(slug)
            if slug in existing or slug in removed or slug in waiting or not svc or svc.get("status") == "dead":
                continue
            await database.save_deployment(slug=slug, container_id="", status="external")
            tracked += 1
        if tracked:
            logger.info(
                "Started tracking %d service(s) whose credentials were stored before "
                "saving them began tracking; their earnings will be collected from now on",
                tracked,
            )
        return tracked
    except Exception as exc:  # noqa: BLE001 - bookkeeping must never block startup
        logger.warning("Could not backfill tracking for stored credentials: %s", exc)
        return 0


#: A pending registration is retried this long after the first refusal, then
#: twice as long each time, up to the cap; after the give-up it is the user's.
DEVICE_LINK_FIRST_RETRY = timedelta(minutes=6)
DEVICE_LINK_MAX_RETRY = timedelta(hours=4)
DEVICE_LINK_GIVE_UP = timedelta(hours=24)


def _db_time(when: datetime) -> str:
    """The format SQLite's datetime('now') writes, so stored times compare as text."""
    return when.astimezone(UTC).strftime("%Y-%m-%d %H:%M:%S")


def _device_name(device_id: str, env: dict[str, Any]) -> str:
    name = str(env.get("DEVICE_NAME") or "").strip()
    if not name or "${" in name:  # an unfilled catalog default is not a name
        name = f"cashpilot-{device_id[:8]}"
    return name


async def _try_register(slug: str, device_id: str, name: str) -> bool | str:
    """One registration attempt: True, False or REGISTER_PENDING. Never raises."""
    from app.collectors import build_collector

    try:
        collector = build_collector(slug, await database.get_config() or {})
    except Exception:
        return False
    if collector is None:
        return False
    try:
        result = await asyncio.wait_for(collector.register_device(device_id, name), 20)
        return result if result == REGISTER_PENDING else bool(result)
    except Exception as exc:
        logger.warning("Could not add the %s device to the account: %s", slug, notify.redact(str(exc)))
        return False
    finally:
        await collector.close()


async def _register_device(slug: str, device_id: str, env: dict[str, Any]) -> bool | None:
    """Add a deployed device to the user's account with the stored collector credentials.

    Only where the provider's API can do it and the credentials are saved; anything
    else is False, and the deploy form shows the manual step instead. None when
    the provider has not seen the new device yet: the registration is stored and
    retried by the scheduler (_retry_device_links). Never fails the deploy, which
    has already happened.
    """
    result = await _try_register(slug, device_id, _device_name(device_id, env))
    if result == REGISTER_PENDING:
        now = datetime.now(UTC)
        try:
            await database.save_pending_device_link(
                slug, device_id, _device_name(device_id, env), _db_time(now + DEVICE_LINK_FIRST_RETRY)
            )
        except Exception as exc:
            logger.warning("Could not store the %s registration to retry: %s", slug, exc)
            return False
        return None
    return bool(result)


async def _device_still_deployed(slug: str, device_id: str) -> bool:
    """Whether ``device_id`` still runs: a deployment's id, or a proxied copy's derived one."""
    if _is_dead_service(slug):
        return False
    link = (catalog.get_service(slug) or {}).get("device_link") or {}
    if not link.get("id_env"):
        return False
    deployed = await database.get_deployed_env_values(slug, link["id_env"])
    if device_id in deployed:
        return True
    for copy in await database.list_proxied_copies():
        if copy["slug"] != slug or copy.get("removing_since"):
            continue
        for original in deployed:
            try:
                if proxies.copy_device_id(original, copy["proxy_id"]) == device_id:
                    return True
            except ValueError:
                continue
    return False


@i18n.owner_text
async def _retry_device_links() -> None:
    """Retry the registrations a provider asked to try again later, with backoff."""
    now = datetime.now(UTC)
    for row in await database.list_pending_device_links():
        if row["gave_up"] or row["next_at"] > _db_time(now):
            continue
        slug, device_id = row["slug"], row["device_id"]
        if not await _device_still_deployed(slug, device_id):
            await database.delete_pending_device_link(slug, device_id)
            continue
        result = await _try_register(slug, device_id, row["name"])
        if result is True:
            await database.delete_pending_device_link(slug, device_id)
            await database.record_health_event(slug, "device_linked", f"{device_id} added to the account")
            logger.info(
                "Added the %s device %s to the account after %d retries", slug, device_id[:8], row["attempts"] + 1
            )
            continue
        attempts = row["attempts"] + 1
        first = datetime.strptime(row["first_at"], "%Y-%m-%d %H:%M:%S").replace(tzinfo=UTC)
        if now - first >= DEVICE_LINK_GIVE_UP:
            await database.update_pending_device_link(
                slug, device_id, attempts=attempts, next_at=row["next_at"], gave_up=True
            )
            svc = catalog.get_service(slug) or {}
            # Masked, with no link: this message is stored and pushed off-box
            # (_unlinked_devices_warning says why). The next collection puts
            # the device in the owner's bell with its full id and link.
            message = (
                t("alert.device.gave_up", name=svc.get("name") or slug, device=notify.mask_device_id(device_id))
                + " "
                + _device_id_in_bell()
            )
            if alert_id := await database.record_alert("notice", slug, message):
                _spawn(
                    _push_alert(
                        "notice",
                        slug,
                        t("alert.title.device", name=svc.get("name") or slug),
                        message,
                        alert_id,
                    )
                )
            continue
        wait = min(DEVICE_LINK_FIRST_RETRY * (2**attempts), DEVICE_LINK_MAX_RETRY)
        await database.update_pending_device_link(
            slug, device_id, attempts=attempts, next_at=_db_time(now + wait), gave_up=False
        )


async def _retrying_device_ids() -> dict[str, set[str]]:
    """Per slug, the device ids _retry_device_links is still adding to the account.

    Only inside the retry window: a row the retry job never got to mark as given
    up (the job failing every time) must not hide the notice for ever. A failed
    read answers {}: the plain notice then shows, as it did before.
    """
    try:
        rows = await database.list_pending_device_links()
    except Exception as exc:
        logger.warning("Could not read the device registrations being retried: %s", exc)
        return {}
    window_start = _db_time(datetime.now(UTC) - DEVICE_LINK_GIVE_UP)
    retrying: dict[str, set[str]] = {}
    for row in rows:
        if not row["gave_up"] and str(row.get("first_at") or "") > window_start:
            retrying.setdefault(row["slug"], set()).add(row["device_id"])
    return retrying


async def _mask_service_device_ids(slug: str, text: str) -> str:
    """``text`` with the claimable device ids of ``slug`` masked, for anyone but the owner.

    The deployed ids of a service with a ``device_link``, its copies' derived
    ids by their catalog id_shape, and every catalog claim link and unique shape
    anywhere. A failed read of the deployed ids still masks by shape.
    """
    link = (catalog.get_service(slug) or {}).get("device_link")
    known: set[str] = set()
    if isinstance(link, dict) and link.get("id_env"):
        try:
            known = await database.get_deployed_env_values(slug, link["id_env"])
        except Exception as exc:
            logger.warning("Could not read the deployed %s device ids to mask: %s", slug, exc)
    return notify.mask_device_ids(text, known, slug=slug)


async def _gave_up_device_ids(slug: str) -> set[str]:
    """The ids of ``slug`` the app gave up adding that still run.

    A proxied copy's derived id is in no deployment record, so without these
    the collection never checks it and the owner's bell never shows it, while
    the give-up notice says the bell does. Once the device is on the account the
    check stops listing it. A row past the retry window counts even before the
    retry job marks it given up: _retrying_device_ids no longer lists it, so it
    must be checked here or it is in neither set.
    """
    ids: set[str] = set()
    window_start = _db_time(datetime.now(UTC) - DEVICE_LINK_GIVE_UP)
    for row in await database.list_pending_device_links():
        expired = row["gave_up"] or str(row.get("first_at") or "") <= window_start
        if row["slug"] == slug and expired and await _device_still_deployed(slug, row["device_id"]):
            ids.add(row["device_id"])
    return ids


def _build_deploy_devices(docker_conf: dict[str, Any], env: dict[str, str]) -> list[str] | None:
    """Build the device list for a deploy spec from catalog config and opt-in serial device."""
    devices = list(docker_conf.get("devices") or [])
    if docker_conf.get("serial_devices") is True:
        serial_dev = str(env.get("SERIAL_DEVICE") or "").strip()
        if serial_dev:
            devices.append(f"{serial_dev}:{serial_dev}:rw")
    return devices or None


def _unlinked_devices(result: Any, retrying: set[str] | frozenset[str] = frozenset()) -> list[dict[str, str]]:
    """The deployed devices the provider says are not on the account, each with its link.

    The full id and the link that adds it are for the owner's bell only
    (api_collector_alerts): while a device is unlinked, its id claims its
    earnings for whoever adds it first. A device in ``retrying`` is left out:
    the app is still adding it, so asking the user to add it by hand is wrong,
    and the notice would take the day's push from the give-up message that
    follows if the retries fail.
    """
    ids = sorted(set(getattr(result, "unlinked_devices", None) or []) - set(retrying))
    svc = catalog.get_service(result.platform) or {}
    id_env = (svc.get("device_link") or {}).get("id_env")
    devices = []
    for device_id in ids:
        step = catalog.device_link_step(svc, {id_env: device_id}) or {}
        devices.append({"id": device_id, "masked": notify.mask_device_id(device_id), "url": step.get("url", "")})
    return devices


#: Said in place of the id and its link wherever a notice leaves the owner's bell.
def _device_id_in_bell() -> str:
    return t("alert.device.in_bell")


def _unlinked_devices_warning(result: Any, retrying: set[str] | frozenset[str] = frozenset()) -> str:
    """The notice for deployed devices the provider says are not on the account.

    It names each device by a masked suffix and carries no link: this text is
    logged, stored, shown to every role and pushed to ntfy, Telegram and
    webhooks, and an unlinked device's id claims its earnings. The owner gets
    the full ids and links beside it (_unlinked_devices).
    """
    devices = _unlinked_devices(result, retrying)
    if not devices:
        return ""
    svc = catalog.get_service(result.platform) or {}
    name = svc.get("name") or result.platform
    masked = ", ".join(d["masked"] for d in devices)
    return t("alert.device.unlinked", n=len(devices), name=name, masked=masked) + " " + _device_id_in_bell()


def _collector_failed_title(platform: str, kind: str | None) -> str:
    """The push title of a failed collection, naming the cause when it is known.

    The push is the only channel an unattended install has, so the taxonomy
    must reach it too: "rotate your cookie" and "provider hiccup" are
    different asks.
    """
    if kind == "auth":
        return t("alert.title.collector_auth", name=platform)
    if kind == "transient":
        return t("alert.title.collector_transient", name=platform)
    if kind == "shape":
        return t("alert.title.collector_shape", name=platform)
    return t("alert.title.collector", name=platform)


def _set_collection_bell_alert(message: str) -> None:
    """Record a collection-level alert in the bell while keeping per-platform entries."""
    global _collector_alerts
    # Keep the per-platform entries: the next run derives "which platforms were
    # failing" from this list, so clobbering it would make every platform
    # permanently unrecoverable — its stored alert would never be cleared and
    # its next real failure would be deduped into silence.
    _collector_alerts = [
        *(a for a in _collector_alerts if a.get("platform") != "collection"),
        {"platform": "collection", "error": message},
    ]


async def _read_collection_config() -> tuple[list[dict[str, Any]], dict[str, Any], collections.Counter[str]]:
    """The deployments and config a collection uses, with the login generation they reflect.

    Read under _login_clear_lock, so no clear is half done: a clear counts
    against a run only if it came after what the run read. One that came
    before is already in the read, and a login saved after it is the run's own.
    """
    async with _login_clear_lock:
        deployments = await database.get_deployments()
        config = await database.get_config() or {}
        return deployments, config if isinstance(config, dict) else {}, _login_clears.copy()


async def _kept_unless_cleared(kind: str, platform: str, cleared_since_start: Callable[[str], bool]) -> bool:
    """After a collection stored an alert: False, and the row deleted again, when the login was cleared meanwhile.

    The clear deletes the stored alerts first (api_clear_service_config), so a
    row this run wrote after that would outlive it and return on a restart.
    """
    if not cleared_since_start(platform):
        return True
    await database.clear_alerts(kind, platform)
    return False


@i18n.owner_text
async def _run_collection() -> None:
    """Collect earnings from all deployed services that have collectors."""
    global _collector_alerts, _collected_ok_last_run, _collector_says_disabled, _collected_since_start
    global _collection_lock_skips
    if _collection_lock.locked():
        _collection_lock_skips += 1
        metrics.record_collection_lock_skip()
        if _collection_lock_skips >= _COLLECTION_LOCK_SKIP_ERROR_THRESHOLD:
            logger.error(
                "Collection already in progress (%d consecutive skips); previous run may be stuck",
                _collection_lock_skips,
            )
            metrics.record_collection_error("collection")
            _set_collection_bell_alert(
                f"Collection skipped {_collection_lock_skips} times in a row — previous run still holds the lock"
            )
        else:
            logger.info("Collection already in progress, skipping")
        return
    async with _collection_lock:
        # Until the config is read, nothing this run holds came from a login.
        read_generation: collections.Counter[str] | None = None

        def cleared_since_start(platform: str) -> bool:
            return read_generation is not None and _login_clears[platform] != read_generation[platform]

        # Clear any earlier success before starting. A failed or interrupted run
        # can then be restored even if SQLite cannot accept another write.
        try:
            await database.record_collection_attempt(False)
        except Exception as exc:  # noqa: BLE001 - skip collection if its start cannot be saved
            logger.warning("Could not save the start of collection: %s", type(exc).__name__)
            _set_collection_bell_alert("Collection could not start — see server logs")
            return

        success = True
        start_time = 0.0
        # Set before the try: a cancel is not an Exception, so neither branch
        # below sets it, and the finally block still reads it.
        platforms_ok = 0
        collectors: list = []
        timeout_sec = _collection_timeout_seconds()
        timeout_cm = asyncio.timeout(timeout_sec)
        try:
            start_time = metrics.record_collection_start()
            async with timeout_cm:
                deployments, config, read_generation = await _read_collection_config()
                from app.collectors import _close_stale, account_setting, make_collectors

                collectors = make_collectors(deployments, config)
                await _close_stale()
                for c in collectors:
                    try:
                        await _attach_node_readings(c)
                    except Exception as exc:  # noqa: BLE001 - the collector reports the empty read
                        logger.warning("Could not read node figures for %s: %s", getattr(c, "platform", "?"), exc)
                # Platforms whose collector was asked to check deployed device ids.
                device_checked: set[str] = set()
                payout_accounts: dict[str, database.PayoutAccount] = {}
                streams: dict[str, str | None] = {}
                for c in collectors:
                    slug = getattr(c, "platform", "")
                    if setting := account_setting(slug, config):
                        streams[slug] = await database.collector_account(slug, setting, config.get(setting, ""))
                        c.account_id = streams[slug]
                    if account_key := catalog.payout_account_key(slug):
                        account = await database.payout_account(account_key)
                        if account and account.value == config.get(account_key):
                            payout_accounts[slug] = account
                    link = (catalog.get_service(slug) or {}).get("device_link") if slug else None
                    if not isinstance(link, dict):
                        continue
                    try:
                        c.device_ids = await database.get_deployed_env_values(slug, link["id_env"])
                    except Exception as exc:
                        # Only this service's device check is lost, never the run.
                        logger.warning("Could not read the deployed %s device ids: %s", slug, exc)
                        continue
                    try:
                        c.device_ids |= await _gave_up_device_ids(slug)
                    except Exception as exc:
                        logger.warning("Could not read the %s devices the app gave up adding: %s", slug, exc)
                    if c.device_ids:
                        device_checked.add(slug)
                results = await asyncio.gather(*(_collect_bounded(c) for c in collectors), return_exceptions=True)
                # Only once the collectors have run: they are what the settling
                # hold is for, so a run that aborted before them has not used it.
                _collected_since_start = True
                retrying = await _retrying_device_ids()
                alerts: list[dict[str, str]] = []
                # Platforms that were already failing before this run: used to detect a
                # recovery, so a service that breaks again later notifies again rather
                # than being deduped into silence forever.
                previously_alerting = {a["platform"] for a in _collector_alerts}
                # Notices tracked separately: a warning-free success is a notice's
                # recovery, and conflating the two would clear the wrong kind.
                previously_noticing = {a["platform"] for a in _collector_alerts if a.get("kind") == "notice"}
                platforms_ok = 0
                balance_reads: dict[str, datetime] = {}
                disabled_now: dict[str, datetime] = {}
                unlinked_ok: set[str] = set()

                def keep_unverified_alerts(platform: str) -> None:
                    # A stale sample proves neither a recovery nor a new failure.
                    alerts.extend(
                        a
                        for a in _collector_alerts
                        if a.get("platform") == platform and a.get("kind") in ("collector", "notice")
                    )

                for result in results:
                    if not isinstance(result, Exception) and cleared_since_start(result.platform):
                        # Its login was cleared while this ran: nothing it says
                        # is about a login that exists now (api_clear_service_config).
                        logger.info("Skipped the %s result: its login was cleared during collection", result.platform)
                        continue
                    if isinstance(result, Exception):
                        # Redacted BEFORE it is logged. A collector exception is
                        # usually an httpx error that embeds the offending header,
                        # which for several providers IS the live credential.
                        logger.warning("Collector raised exception: %s", notify.redact(str(result)))
                        success = False
                        continue
                    stream = streams.get(result.platform)
                    if result.platform in streams and stream is None:
                        keep_unverified_alerts(result.platform)
                        continue
                    account = payout_accounts.get(result.platform)
                    if (account_key := catalog.payout_account_key(result.platform)) and (
                        account is None or await database.payout_account(account_key) != account
                    ):
                        # The account setting is missing or changed while this
                        # collection ran. Say so, without the account itself, so a
                        # catalog key the collector never reads is not a silent gap.
                        logger.info(
                            "Skipped the %s reading: its account setting is missing or changed since collection started",
                            result.platform,
                        )
                        keep_unverified_alerts(result.platform)
                        continue
                    account_args = {"account": account} if account is not None else {}
                    if result.error:
                        # Redact FIRST. The comment below explains why the alert is
                        # sanitised; this line used to log the raw string one step
                        # earlier and put the credential in the container log
                        # anyway, defeating the whole exercise.
                        logger.warning("Collection error for %s: %s", result.platform, notify.redact(result.error))
                        # Redact ONCE, here, so the same sanitized string is what gets shown,
                        # stored and sent. Collector errors are usually str(exc), and an httpx
                        # exception embeds the offending header or URL — which for several
                        # providers is a live credential. The alert is now durable and readable
                        # by any authenticated role, so it must never hold a secret.
                        safe_error = notify.redact(result.error)
                        # No good read, no current hashrate: an old one would pass
                        # for today's on the Fleet estimate.
                        _pool_hashrate.pop(result.platform, None)
                        error_kind = getattr(result, "error_kind", None)
                        says_disabled = credential_test.classify(safe_error) == credential_test.ACCOUNT_DISABLED
                        if says_disabled:
                            at = getattr(result, "observed_at", None) or _now_utc()
                            disabled_now[result.platform] = max(at, disabled_now.get(result.platform, at))
                        entry = {"kind": "collector", "platform": result.platform, "error": safe_error}
                        if error_kind:
                            entry["category"] = error_kind
                        alerts.append(entry)
                        metrics.record_collection_error(result.platform)
                        # Push out-of-band only the FIRST time this failure appears — a
                        # collector broken for a week must not notify every single hour.
                        # A disabled account has its own alert (_account_disabled_check);
                        # a "collector failed" push beside it would point at the
                        # credentials, which are fine.
                        if says_disabled or result.platform in _account_disabled:
                            pass
                        elif (
                            alert_id := await database.record_alert(
                                "collector", result.platform, safe_error, category=error_kind
                            )
                        ) and await _kept_unless_cleared("collector", result.platform, cleared_since_start):
                            # The push is the only channel an unattended install
                            # has, so the taxonomy must reach it too: "rotate your
                            # cookie" and "provider hiccup" are different asks.
                            _spawn(
                                _push_alert(
                                    "collector",
                                    result.platform,
                                    _collector_failed_title(result.platform, error_kind),
                                    safe_error,
                                    alert_id,
                                    # A refused login stops collection until someone acts.
                                    urgent=error_kind == "auth",
                                )
                            )
                    else:
                        earned = None
                        previous = None
                        if getattr(result, "nodes", None) is not None:
                            # Read node by node (issue #488): the balance is every
                            # known node's unsettled amount, and it falls by itself
                            # each time a node settles, so it is never asked about
                            # as a payout. The running total carries the earnings.
                            totals = await database.record_node_figures(result.platform, result.nodes, result.currency)
                            result.balance = totals["balance"]
                            earned = totals["earned"]
                        else:
                            # Compare against the last reading BEFORE writing the new
                            # one: a payout is only visible as the step between two
                            # snapshots.
                            try:
                                previous = await database.get_latest_balance(
                                    result.platform,
                                    result.currency,
                                    account_id=stream,
                                    account_key=catalog.payout_account_key(result.platform),
                                )
                            except Exception as exc:
                                logger.warning("Could not check previous balance for %s: %s", result.platform, exc)
                        accepted = await database.upsert_earnings(
                            platform=result.platform,
                            balance=result.balance,
                            currency=result.currency,
                            # Snapshot the rate now. to_usd(1.0, cur) is the cur -> USD
                            # rate (1.0 for USD, None if unknown); rates are only cached
                            # live, so this is the only chance to record what this reading
                            # was actually worth.
                            fx_rate_usd=exchange_rates.to_usd(1.0, result.currency),
                            earned=earned,
                            payout_address=getattr(result, "payout_address", None),
                            date=getattr(result, "observed_on", None),
                            **({"account_id": stream, "collector": True} if stream else {}),
                            **account_args,
                        )
                        if accepted is False:
                            logger.info("Discarded %s reading after account change", result.platform)
                            keep_unverified_alerts(result.platform)
                            continue
                        if getattr(result, "nodes", None) is None:
                            payout_alert = await _detect_payout(result, previous=previous, **account_args)
                            if payout_alert:
                                alerts.append(payout_alert)
                        # A caveat on a SUCCESSFUL reading. It is shown, because the
                        # figure is partial and the user should know, but it is not
                        # a failure: the reading has already been stored.
                        platform_retrying = retrying.get(result.platform, set())
                        if unlinked := _unlinked_devices_warning(result, platform_retrying):
                            result.warning = f"{result.warning} {unlinked}" if result.warning else unlinked
                        if getattr(result, "warning", None):
                            safe_warning = notify.redact(result.warning)
                            logger.info("Collector notice for %s: %s", result.platform, safe_warning)
                            notice: dict[str, Any] = {
                                "kind": "notice",
                                "platform": result.platform,
                                "error": safe_warning,
                            }
                            if devices := _unlinked_devices(result, platform_retrying):
                                # In memory only, never record_alert: the owner's
                                # bell is the one place the full ids are shown.
                                notice["devices"] = devices
                                linked = catalog.localized_service(
                                    catalog.get_service(result.platform) or {}, i18n.current()
                                )
                                notice["device_steps"] = str(
                                    (linked.get("device_link") or {}).get("steps") or ""
                                ).strip()
                            alerts.append(notice)
                            # Push out-of-band only once the notice holds across
                            # two consecutive collections: a single bad reading
                            # (one missed worker reply or one stale QUIC check)
                            # clears on the next run and must not page the owner.
                            if (
                                result.platform in previously_noticing
                                and (alert_id := await database.record_alert("notice", result.platform, safe_warning))
                                and await _kept_unless_cleared("notice", result.platform, cleared_since_start)
                            ):
                                _spawn(
                                    _push_alert(
                                        "notice",
                                        result.platform,
                                        t("alert.title.notice", name=result.platform),
                                        safe_warning,
                                        alert_id,
                                    )
                                )
                        elif (
                            result.platform in previously_noticing
                            and result.platform in device_checked
                            and getattr(result, "unlinked_devices", None) is None
                        ):
                            # The device check could not finish (provider error, rate
                            # limit): that proves nothing, so the notice stays rather
                            # than being cleared now and pushed again next hour.
                            alerts.extend(
                                a
                                for a in _collector_alerts
                                if a.get("kind") == "notice" and a["platform"] == result.platform
                            )
                        elif result.platform in previously_noticing:
                            # A warning-free success is the notice's recovery: drop
                            # the stored row so the NEXT warning pushes again rather
                            # than being deduped into silence forever.
                            await database.clear_alerts("notice", result.platform)
                        logger.info("Collected %s: %.4f %s", result.platform, result.balance, result.currency)
                        if getattr(result, "hashrate", None) is not None:
                            _pool_hashrate[result.platform] = (float(result.hashrate), datetime.now(UTC).isoformat())
                        else:
                            _pool_hashrate.pop(result.platform, None)
                        platforms_ok += 1
                        balance_reads[result.platform] = getattr(result, "observed_at", None) or datetime.now(UTC)
                        if getattr(result, "unlinked_devices", None):
                            unlinked_ok.add(result.platform)
                        if result.platform in previously_alerting:
                            # Recovered — drop the stored alert so a future failure counts
                            # as new and notifies again.
                            await database.clear_alerts("collector", result.platform)
                # Re-add every payout still awaiting an answer, not just ones
                # detected on THIS run. `record_probable_payout` returns None while
                # one is already pending, so a freshly detected payout produced an
                # alert once and then vanished from the bell on the very next
                # collection — before the user had a chance to confirm or reject
                # it. The pending rows in the database are the real source of
                # truth for "there is still a question outstanding", so the bell is
                # rebuilt from them rather than from what happened to be noticed in
                # the last few seconds.
                alerts.extend(
                    await _pending_payout_alerts(seen={a["platform"] for a in alerts if a.get("kind") == "payout"})
                )
                # Flatline is the one failure mode nothing else can surface — the
                # container is up and the collector authenticates fine. It reached
                # the database and the notifier, but never this list, and on a
                # default install no notifier is configured (docker-compose.yml sets
                # none of the NTFY/WEBHOOK/TELEGRAM variables), so the only place the
                # user would ever see it was the one place it never went. The bell
                # said "All collectors healthy".
                collected_ok = set(balance_reads)
                # Sticky until a balance is read: a disabled account's later logins
                # often come back as a rate limit, which says nothing new. A service
                # the user removed has no collector to read that balance, so it
                # leaves here instead, or its bell entry stayed until a restart.
                async with _account_disabled_lock:
                    try:
                        fleet = await _get_all_worker_containers()
                    except Exception as exc:  # noqa: BLE001 - preserve evidence when fleet data is unavailable
                        logger.warning("Could not read the fleet for collection alerts: %s", exc)
                        fleet = []
                    await _record_balance_reads(balance_reads)
                    _collected_ok_last_run = collected_ok
                    deployed = {d["slug"] for d in deployments}
                    _collector_says_disabled = {
                        slug: at
                        for slug, at in (_collector_says_disabled | disabled_now).items()
                        if slug in deployed
                        and (slug not in balance_reads or (at is not None and at >= balance_reads[slug]))
                    }
                    for slug in _disabled_by_logs.keys() - deployed:
                        del _disabled_by_logs[slug]
                    _restored_account_disabled.intersection_update(deployed)
                    _restored_account_disabled.difference_update(collected_ok, _collector_says_disabled)
                    collector_slugs = {getattr(c, "platform", "") for c in collectors}
                    for slug in _restored_account_disabled - collector_slugs:
                        # With no collector configured, a managed heartbeat can settle it.
                        _disabled_by_logs.setdefault(slug, {})[_UNKNOWN_REFUSING_COPY] = (None, False)
                        _restored_account_disabled.remove(slug)
                    await _account_disabled_check(fleet)
                alerts.extend(await _flatline_check(collected_ok, deployments, fleet, unlinked=unlinked_ok))
                # Offline workers re-derived every rebuild, or the hourly wholesale
                # replacement of this list would silently un-report a dead machine.
                alerts.extend(await _offline_worker_alerts())
                alerts.extend(await _proxy_cap_alerts())
                # Kept by the health check, which runs every five minutes; without
                # this the hourly rebuild would drop a down container from the bell.
                # Read after the last await and assigned with none in between: the
                # health check can clear an entry while this coroutine waits, and a
                # copy taken before the wait would put the cleared alert back.
                alerts.extend(_container_down_bell.values())
                alerts.extend(_missing_bell.values())
                alerts.extend(_proxied_bell.values())
                alerts.extend(_stall_bell.values())
                alerts.extend(_docker_bell.values())
                alerts.extend(_image_update_bell.values())
                alerts.extend(_activity_bell)
                alerts.extend(_retention_bell.values())
                # A login cleared during this run took its collector and notice
                # alerts with it; this run's copies must not put them back.
                alerts = [
                    a
                    for a in alerts
                    if not (a.get("kind") in ("collector", "notice") and cleared_since_start(a.get("platform") or ""))
                ]
                _collector_alerts = _with_account_disabled(alerts)
                if collectors and platforms_ok == 0:
                    # A run in which EVERY collector failed used to be recorded as
                    # a SUCCESS: _collect_bounded converts exceptions into
                    # EarningsResult.error, so the isinstance branch above never
                    # fired and nothing else touched the flag. That refreshed
                    # collection_last_success_timestamp hourly through a total
                    # outage — both documented Prometheus alerts (CollectionFailing,
                    # EarningsStale) were structurally unable to fire, proven by
                    # execution. A PARTIAL failure stays a success: one chronically
                    # broken collector must not freeze the staleness stamp and
                    # false-alarm while fourteen others are collecting fine, and an
                    # install with no collectors has nothing to be stale about.
                    success = False
            _collection_lock_skips = 0
        except TimeoutError:
            success = False
            platforms_ok = 0
            if timeout_cm.expired():
                logger.error("Collection run timed out after %.1fs", timeout_sec)
                metrics.record_collection_timeout()
                metrics.record_collection_error("collection")
                _set_collection_bell_alert(
                    f"Collection run timed out after {int(round(timeout_sec))}s — see server logs"
                )
            else:
                logger.error("Collection run failed: timed out")
                _set_collection_bell_alert("Collection run failed — see server logs")
        except Exception as exc:
            logger.error("Collection run failed: %s", exc)
            success = False
            platforms_ok = 0
            _set_collection_bell_alert("Collection run failed — see server logs")
        except asyncio.CancelledError:
            # A cancelled run never completed: recording it as a success would
            # refresh the last-success stamp and hold off the staleness alerts.
            success = False
            raise
        finally:
            metrics.record_collection_end(start_time, success, platforms_ok, len(collectors))
            # Set even on a failed run: the bell's question is "has anything
            # looked", and a run that tried and failed HAS looked — its failure
            # is in the alert list the bell is about to show.
            global _collection_has_run, _last_collection_finished
            _collection_has_run = True
            # "The machinery ran", success or not — /api/health and the bell
            # measure staleness of THIS stamp. A run that wedges on the
            # collection lock returns early above and never reaches here, so
            # the age keeps growing through exactly the failure the skip line
            # used to disguise as routine.
            _last_collection_finished = time.monotonic()
            if success:
                try:
                    await database.record_collection_attempt(True)
                except Exception as exc:  # noqa: BLE001 - the in-memory result still stands
                    logger.warning("Could not save the successful collection attempt: %s", type(exc).__name__)


# ---------------------------------------------------------------------------
# App lifecycle
# ---------------------------------------------------------------------------


# The bell's warning that data retention stopped (database.RetentionRefused),
# by the provider whose report a purge would have changed. Re-added after
# every collection; the next purge that succeeds clears it.
_retention_bell: dict[str, dict[str, str]] = {}


@i18n.owner_text
async def _run_data_retention() -> None:
    """Purge data older than 400 days, or warn in the bell that retention stopped."""
    global _collector_alerts
    try:
        deleted = await database.purge_old_data()
    except database.RetentionRefused as refused:
        # Nothing was deleted, and every later run refuses the same way until
        # the cause is fixed, so the database grows: the owner must see it.
        logger.warning("Data retention stopped: %s", refused)
        message = t("alert.retention", platform=refused.platform, figure=refused.figure, day=refused.date or "none")
        _retention_bell.clear()
        _retention_bell[refused.platform] = {"kind": "retention", "platform": refused.platform, "error": message}
        try:
            await database.clear_alerts("retention")
            await database.record_alert("retention", refused.platform, message)
        except Exception as exc:  # noqa: BLE001 - the bell entry above still shows it
            logger.warning("Could not store the data retention warning: %s", exc)
    except database.RetentionDeferred as exc:
        # Nothing ran to the end, so an earlier warning still stands.
        logger.warning("Data retention put off: %s", exc)
        return
    except Exception as exc:
        logger.warning("Data retention error: %s", exc)
        return
    else:
        if deleted:
            logger.info("Data retention: purged %d old rows", deleted)
        _retention_bell.clear()
        try:
            await database.clear_alerts("retention")
        except Exception as exc:  # noqa: BLE001 - a stored warning only comes back after a restart
            logger.warning("Could not clear the data retention warning: %s", exc)
    _collector_alerts = [a for a in _collector_alerts if a.get("kind") != "retention"]
    _collector_alerts.extend(_retention_bell.values())


async def _run_rate_backfill() -> None:
    """Price readings stored before rates were recorded, each at its own day's rate.

    Without a rate a token reading is left out of every total, and nothing else
    ever fills an old NULL: a collection writes the rate of the day it reads.
    Runs at startup and then daily. The daily run is what guarantees the fill
    when the startup attempt met a firewall or a rate limit, on an install that
    does not restart; with nothing missing it is one SELECT and no request.
    """
    try:
        missing = await database.currencies_missing_rates(exchange_rates.CRYPTO_IDS)
        filled: dict[str, int] = {}
        for currency in sorted(missing):
            prices = await exchange_rates.fetch_daily_usd_prices(currency)
            if prices and (count := await database.fill_missing_rates(currency, prices)):
                filled[currency] = count
        # The totals are computed from the table on every request and nothing
        # caches them, so the filled rows count from the next page load.
        if filled:
            logger.info(
                "Filled the missing USD rate of %d readings from their own day's price (%s)",
                sum(filled.values()),
                ", ".join(filled),
            )
    except Exception as exc:
        logger.warning("Rate backfill error: %s", str(exc) or type(exc).__name__)


#: Config key holding when the last VACUUM finished (ISO 8601, UTC).
_LAST_VACUUM_KEY = "_last_vacuum_at"
_VACUUM_EVERY = timedelta(days=7)


async def _run_vacuum() -> None:
    """Reclaim disk left by retention deletes (SQLite does not auto-shrink).

    Runs at startup and on a weekly timer, but only when the last VACUUM is more
    than a week old. The timer alone counts from process start, and every
    release recreates this container, so an install that restarts more than
    once a week never reached it. The stamp is what makes a startup run cheap:
    a restart soon after a VACUUM does not rewrite the whole file again.
    """
    try:
        last = datetime.fromisoformat(str(await database.get_config(_LAST_VACUUM_KEY)))
        if datetime.now(UTC) - last < _VACUUM_EVERY:
            return
    except Exception:
        pass  # no stamp yet, or an unreadable one: vacuum rather than never
    try:
        await database.vacuum_database()
        await database.set_config(_LAST_VACUUM_KEY, datetime.now(UTC).isoformat())
        logger.info("Database VACUUM complete")
    except Exception as exc:
        logger.warning("Database VACUUM error: %s", exc)


# A recovery re-arms the offline alert only after this many CONSECUTIVE sweeps
# online. One heartbeat is not a recovery: an Android phone in Doze wakes every
# ~12 minutes, heartbeats once and sleeps again — and when that single beat
# cleared the alert row immediately, every nap became a "new" offline episode
# with its own push. Seven identical Telegram messages in ~80 minutes, live.
# Two sweeps (~4 minutes online) is enough to tell a recovery from a blip while
# a genuinely recovered server re-arms almost immediately. In-memory on
# purpose: a UI restart forgets streaks, which at worst re-arms one alert
# early — the 24h record cooldown still caps the damage.
_SUSTAINED_RECOVERY_SWEEPS = 2
#: Sentinel streak value: this recovery's durable clear SUCCEEDED — stop
#: clearing until the next offline episode resets the streak.
_STREAK_CLEARED = -1
_worker_online_streak: dict[str, int] = {}

#: Floor between offline PUSHES for one worker, independent of episodes.
#: Sustained-recovery damping alone was defeated by a phone whose NORMAL duty
#: cycle is 7-10 minutes awake, 2-3 minutes dozing: every wake window passed
#: the sustained bar, re-armed the alert, and the next nap pushed — eight
#: pushes in two hours, live, AFTER the episode damping shipped. A worker
#: whose ordinary operation is rhythmic flapping can never be rate-limited by
#: episode detection, so the cap sits on the notification itself: the first
#: offline push is immediate, repeats for the same worker wait out the floor.
#: The bell and dashboard stay real-time; only the phone-buzz is capped.
#: In-memory on purpose — a restart forgets the floor, which at worst costs
#: one early push.
_WORKER_OFFLINE_PUSH_COOLDOWN_S = 6 * 3600
_worker_last_offline_push: dict[str, float] = {}


async def _check_stale_workers() -> None:
    """Mark workers as offline if stale, and purge never-enrolled workers offline > 1 hour.

    A worker that HAS enrolled a per-worker key (``api_key_enc`` set) is never
    auto-deleted here, even after a long outage: the host persists that same
    key locally and re-presents it on its next heartbeat. Deleting the row
    would leave no match for that key, and since a confirmed worker's shared
    bootstrap key is refused too, it would be rejected forever with no way to
    re-enroll — a permanent fleet lockout after a reboot/maintenance window.
    Only a worker that never completed enrollment is purged automatically;
    removing an enrolled worker is a deliberate action via the UI.

    This sweep is also the ONLY place the offline alert is cleared — see the
    sustained-recovery branch. The heartbeat route deliberately does not clear.
    """
    try:
        workers = await database.list_workers()
    except Exception as exc:
        logger.warning("Stale worker check error: %s", exc)
        return
    now = datetime.now(UTC)
    purge_cutoff = now - timedelta(hours=1)
    global _collector_alerts
    for w in workers:
        try:
            last_hb = w.get("last_heartbeat")
            if not last_hb:
                continue
            cid = w.get("client_id") or w["name"]
            last = datetime.fromisoformat(last_hb).replace(tzinfo=UTC)
            cutoff = now - timedelta(seconds=_stale_after_seconds(w))
            if w["status"] == "online" and last < cutoff:
                _worker_online_streak.pop(cid, None)
                # Conditional on the heartbeat the decision was based on: a
                # recovery heartbeat landing between this sweep's read and its
                # write must win, or the worker would be alerted offline at its
                # exact moment of coming back.
                if not await database.mark_worker_offline_if_unchanged(w["id"], last_hb):
                    continue
                logger.info("Worker '%s' marked offline (last heartbeat: %s)", w["name"], last_hb)
                # The 42-hour incident, UI side: this transition used to be the
                # log line above and nothing else — the UI KNEW and told nobody.
                # Same alert/push/recovery pattern as a failing collector.
                await _raise_worker_offline_alert(w)
            elif w["status"] == "offline":
                _worker_online_streak.pop(cid, None)
                if last < purge_cutoff and not w.get("api_key_enc"):
                    await database.delete_worker(w["id"])
                    logger.info("Purged stale unenrolled worker '%s' (offline since %s)", w["name"], last_hb)
                else:
                    # Still offline: re-attempt the durable alert. record_alert
                    # dedupes inside its window, so this is a no-op two minutes
                    # after a SUCCESSFUL insert — but an insert or push that
                    # FAILED at transition time (DB blip, notifier down) gets
                    # retried instead of being lost to the already-offline
                    # state, which used to make the miss permanent.
                    await _raise_worker_offline_alert(w)
            elif w["status"] == "online":
                # Sustained recovery, and the ONLY place the offline alert is
                # cleared. Clearing re-arms the next push, so a clear on the
                # FIRST heartbeat turned every Doze nap of a phone worker into
                # a fresh alerted episode (~5 pushes/hour, live). The retry
                # state lives in the streak itself: at or past the threshold
                # the clear runs every sweep until it SUCCEEDS (a raise lands
                # in this loop's per-worker handler and the streak stays
                # armed), and only success parks the streak on the sentinel —
                # so a failed durable clear cannot be stranded by the hourly
                # bell rebuild dropping the in-memory entry.
                streak = _worker_online_streak.get(cid, 0)
                if streak == _STREAK_CLEARED:
                    continue
                streak += 1
                _worker_online_streak[cid] = streak
                if streak >= _SUSTAINED_RECOVERY_SWEEPS:
                    await database.clear_alerts("worker", cid)
                    had_bell = any(a.get("kind") == "worker" and a.get("client_id") == cid for a in _collector_alerts)
                    _collector_alerts = [
                        a for a in _collector_alerts if not (a.get("kind") == "worker" and a.get("client_id") == cid)
                    ]
                    _worker_online_streak[cid] = _STREAK_CLEARED
                    if had_bell:
                        logger.info("Cleared offline alert for recovered worker '%s'", w["name"])
        except Exception as exc:
            logger.warning("Stale worker check error for worker '%s': %s", w.get("name", w.get("id")), exc)


#: Windowed health signals that currently hold, per running copy:
#: (slug, worker_id, instance) -> the rendered ``means`` of each one. Rebuilt by
#: every sweep, so a problem that went away clears on the next one. In memory on
#: purpose: a restart forgets it for at most one sweep.
_windowed_hints: dict[tuple[str, int, int], list[str]] = {}
# The startup sweep and the scheduled one must not overlap: the older would
# finish last and put back stale hints.
_windowed_lock = asyncio.Lock()
#: The part of _windowed_hints that came from the log signals, per copy, so a
#: log read that fails keeps its last verdict without holding back the probe.
_signal_hints: dict[tuple[str, int, int], list[str]] = {}
#: The part that came from a node's health probe (docker.health_probe), per
#: copy, kept when the sweep could not get to the probe at all.
_probe_hints: dict[tuple[str, int, int], list[str]] = {}
#: Per copy, per probe check: (whether it held, when it was last read). A check
#: never read gets (False, when the worker first reported it unreadable). A
#: last verdict outlives an unread check by at most PROBE_STALE_SECONDS; after
#: that it is dropped, and a copy the worker keeps reporting as unreadable gets
#: a hint saying so instead.
#: Kept with the fingerprint of the probe definition it was read against
#: (health_probe.fingerprint): after a catalog change an old index could name
#: another check, so state from another definition is dropped, not reused.
_probe_state: dict[tuple[str, int, int], tuple[str, dict[int, tuple[bool, float]]]] = {}
PROBE_STALE_SECONDS = 24 * 3600
# Why a probe went unread when the worker's catalog differs from this one.
PROBE_OTHER_VERSION = "the worker runs another version of CashPilotClub"


_DOCKER_POOLS = ipaddress.ip_network("172.16.0.0/12")


def _private_ipv4(url: str) -> str | None:
    """The host of a worker URL when it looks like the box's LAN address, else None.

    A worker on Docker's bridge network auto-detects its CONTAINER address
    (172.17.x and the rest of Docker's 172.16.0.0/12 pools), which no router
    can forward to, so that range is never named.
    """
    host = urllib.parse.urlparse(url or "").hostname or ""
    try:
        addr = ipaddress.ip_address(host)
    except ValueError:
        return None
    if addr.version != 4 or not addr.is_private or addr.is_loopback or addr in _DOCKER_POOLS:
        return None
    return host


async def _render_signal_means(signal: dict[str, Any], slug: str, worker: dict[str, Any] | None) -> str:
    """The signal's ``means`` with ${VAR} filled from what this copy was deployed with.

    ${HOST_ADDRESS} is the box's LAN address when the worker reports one, so the
    hint can name the exact router rule to create.
    """
    service = catalog.get_service(slug) or {}
    env = {var["key"]: str(var.get("default", "")) for var in (service.get("docker") or {}).get("env", [])}
    wid = (worker or {}).get("id")
    recorded = await database.get_deployment_spec(slug, worker_id=wid) if wid is not None else None
    recorded_env = {k: str(v) for k, v in ((recorded or {}).get("env") or {}).items() if str(v)}
    env.update(recorded_env)
    env["HOST_ADDRESS"] = _private_ipv4((worker or {}).get("url", "")) or "this machine's LAN address"
    env["WORKER_NAME"] = str((worker or {}).get("name") or "this machine")
    text = " ".join(str(signal.get("means") or "").split())
    # A copy deployed before a setting existed does not run with its default yet
    # (Mysterium without UDP_PORTS picks from 10000:60000), so naming the default
    # alone would send the operator to forward a range the node does not use.
    used = set(re.findall(r"\$\{(\w+)\}", text)) - {"HOST_ADDRESS", "WORKER_NAME"}
    if recorded is not None and any(key not in recorded_env for key in used):
        text = (
            "This copy was deployed before CashPilotClub set these values, so it does not use them yet: "
            "redeploy it from the dashboard first. " + text
        )
    return re.sub(r"\$\{(\w+)\}", lambda m: env.get(m.group(1), m.group(0)), text)


async def _check_windowed_signals() -> None:
    """Judge every windowed health signal of every running copy (producer_state.is_windowed).

    A copy whose read fails keeps its last verdict rather than losing it to a
    blip; a copy no longer running, or no longer declaring the signal, drops it.
    """
    async with _windowed_lock:
        await _sweep_windowed_signals()


async def _health_probe_rows(wid: int, cache: dict[int, list[dict[str, Any]] | None]) -> list[dict[str, Any]] | None:
    """What a worker's /api/health-probes says, asked once per sweep; None when it did not answer.

    A worker from before the endpoint answers 404, which is no verdict.
    """
    if wid not in cache:
        try:
            result = await _proxy_to_worker(wid, "GET", "/api/health-probes", timeout=60)
            rows = result.get("probes") if isinstance(result, dict) else None
            cache[wid] = rows if isinstance(rows, list) else None
        except Exception as exc:  # noqa: BLE001 - one worker never fails the sweep
            logger.info("Health probes unread on worker %s: %s", wid, exc)
            cache[wid] = None
    return cache[wid]


def _probe_step(
    spec: dict[str, Any], mine: list[dict[str, Any]], last: dict[int, tuple[bool, float]], now: float
) -> tuple[dict[int, tuple[bool, float]], list[int], str | None]:
    """Fold one sweep's worker rows for a copy into its per-check probe state.

    ``mine`` holds the worker's rows for this copy (empty when the worker did
    not answer). Returns the new state, the indexes of the checks to show, and,
    when a check has gone unread for PROBE_STALE_SECONDS while the worker kept
    reporting it unreadable, why it could not be read.
    """
    checks = spec["checks"]
    row = next((r for r in mine if isinstance(r.get("hits"), list)), None)
    reason = None
    if row is not None and row.get("definition") != health_probe.fingerprint(spec):
        # Another catalog version on the worker: its indexes may point at
        # other checks here, so it is no verdict, empty hits included.
        reason = PROBE_OTHER_VERSION
        row = None

    def _indexes(values: Any) -> set[int]:
        """The valid check indexes in a worker list; anything else is ignored."""
        return {i for i in values or [] if isinstance(i, int) and not isinstance(i, bool) and 0 <= i < len(checks)}

    read: dict[int, bool] = {}
    if row is not None:
        unread = _indexes(row.get("unread"))
        hits = _indexes(row["hits"])
        read = {i: i in hits for i in range(len(checks)) if i not in unread}
        if unread:
            reason = "the node did not answer every read"
    elif reason is None:
        reason = next((str(r.get("error")) for r in mine if r.get("error")), None)
    state: dict[int, tuple[bool, float]] = {}
    for i in range(len(checks)):
        if i in read:
            state[i] = (read[i], now)
        elif i in last:
            state[i] = last[i]
        elif reason is not None:
            state[i] = (False, now)
    held = [i for i, (hit, since) in sorted(state.items()) if hit and now - since < PROBE_STALE_SECONDS]
    stale = [since for i, (_, since) in state.items() if i not in read and now - since >= PROBE_STALE_SECONDS]
    if reason is None or not stale:
        return state, held, None
    return state, held, f"{reason}, for {int((now - min(stale)) // 3600)} hours"


def _kept_probe(
    key: tuple[str, int, int], spec: dict[str, Any] | None, now: float
) -> tuple[tuple[str, dict[int, tuple[bool, float]]] | None, list[str]]:
    """A copy's last probe state and hints, for a sweep that could not redo them.

    Nothing when the catalog's probe changed since: the old indexes may point
    at other checks. The state stays while its timestamps age; its hints are
    dropped once a check they show has gone PROBE_STALE_SECONDS unread, so a
    failing sweep cannot keep showing a verdict longer than a working one.
    """
    if spec is None:
        return None, []
    definition, state = _probe_state.get(key, (None, {}))
    if definition != health_probe.fingerprint(spec) or not state:
        return None, []
    if any(hit and now - since >= PROBE_STALE_SECONDS for hit, since in state.values()):
        return (definition, state), []
    return (definition, state), _probe_hints.get(key, [])


async def _sweep_windowed_signals() -> None:
    """Re-read every running copy's windowed log signals and health probe.

    Each part fails on its own: a log read that fails keeps the last log
    verdicts and still lets the probe update, and the other way round.
    """
    global _windowed_hints, _signal_hints, _probe_hints, _probe_state
    listed_at = time.time()
    try:
        listed = await database.list_workers()
        containers = await _get_all_worker_containers(listed)
    except Exception as exc:
        logger.warning("Windowed signal check skipped: %s", exc)
        return
    hints: dict[tuple[str, int, int], list[str]] = {}
    signal_hints: dict[tuple[str, int, int], list[str]] = {}
    probe_hints: dict[tuple[str, int, int], list[str]] = {}
    probe_state: dict[tuple[str, int, int], tuple[str, dict[int, tuple[bool, float]]]] = {}
    probe_rows: dict[int, list[dict[str, Any]] | None] = {}
    workers: dict[int, dict[str, Any] | None] = {}
    copies = [(c, _routed_proxy_id(c), int(c.get("instance") or 1)) for c in containers] + _proxied_copies(listed)
    for c, proxy_id, instance in copies:
        slug = egress.container_slug(c)
        wid = c.get("_worker_id")
        if not slug or wid is None or str(c.get("status", "")).lower() != "running":
            continue
        service = catalog.get_service(slug)
        signals = [s for s in producer_state.signals_for(service) if producer_state.is_windowed(s)]
        probe = ((service or {}).get("docker") or {}).get("health_probe")
        spec = probe if isinstance(probe, dict) and not health_probe.spec_errors(probe) else None
        if instance >= PROXIED_COPY_KEY:
            # No page shows a proxied copy's hints, so only a signal that restarts
            # it is worth hours of its logs; and the worker probes only the
            # service's own copies (health_probe.read_all).
            signals = [s for s in signals if s.get("restart") is True]
            spec = None
        if not signals and spec is None:
            continue
        key = (slug, wid, instance)

        def _keep(k: tuple[str, int, int] = key, probe_spec: dict[str, Any] | None = spec) -> None:
            """Carry this copy's last log verdicts over, and its probe verdicts while they still apply."""
            if k in _signal_hints:
                signal_hints[k] = _signal_hints[k]
            kept_probe, kept_hints = _kept_probe(k, probe_spec, time.time())
            if kept_probe is not None:
                probe_state[k] = kept_probe
            if kept_hints:
                probe_hints[k] = kept_hints

        try:
            if wid not in workers:
                workers[wid] = await database.get_worker(wid)
        except Exception as exc:
            logger.warning("Windowed signal check failed for %s on worker %s: %s", slug, wid, exc)
            _keep()
            kept = [*signal_hints.get(key, []), *probe_hints.get(key, [])]
            if kept:
                hints[key] = kept
            continue
        logged: list[str] = []
        restart_due = False
        try:
            for signal in signals:
                params: dict[str, Any] = {
                    "lines": 1000,
                    "match": producer_state.window_filter(signal),
                    "since_hours": float(signal["window_hours"]),
                }
                path = f"/api/containers/{slug}/logs"
                if proxy_id is not None:
                    # A proxied copy is not a container of the service: the
                    # worker's container routes answer 404 for it.
                    path = f"/api/proxied/{slug}/{proxy_id}/logs"
                elif instance > 1:
                    params["instance"] = instance
                # Hours of a chatty node's logs: seconds on a fast box, more on a Pi.
                resp = await _proxy_to_worker(wid, "GET", path, params=params, timeout=120)
                # A worker older than the filter returns the plain tail, which is
                # not the window: no verdict from it.
                if not resp.get("filtered"):
                    continue
                if producer_state.windowed_hit(resp.get("logs", ""), signal):
                    logged.append(await _render_signal_means(signal, slug, workers[wid]))
                    restart_due = restart_due or signal.get("restart") is True
        except Exception as exc:
            logger.warning("Windowed log check failed for %s on worker %s: %s", slug, wid, exc)
            logged = _signal_hints.get(key, [])
        if logged:
            signal_hints[key] = logged
        # A proxied copy is always CashPilot's own; a routed one's row names the node in deployed_by.
        if restart_due and (
            proxy_id is not None or c.get("deployed_by") in constants.CASHPILOT_DEPLOYED or c.get("route")
        ):
            await _auto_restart(key, logged, listed_at, proxy_id)
        probed: list[str] = []
        if spec is not None:
            definition = health_probe.fingerprint(spec)
            kept_definition, kept_state = _probe_state.get(key, (None, {}))
            if kept_definition != definition:
                kept_state = {}
            try:
                rows = await _health_probe_rows(wid, probe_rows)
                mine = [
                    r
                    for r in rows or []
                    if isinstance(r, dict) and r.get("slug") == slug and r.get("instance") == instance
                ]
                state, held, unreadable = _probe_step(spec, mine, kept_state, time.time())
                probed = [await _render_signal_means(spec["checks"][i], slug, workers[wid]) for i in held]
                if unreadable:
                    worker_name = str((workers[wid] or {}).get("name") or "this machine")
                    # A refusal by the socket proxy names its own fix, and a version
                    # skew is fixed by updating CashPilot; in neither is the node the problem.
                    if "socket proxy" in unreadable:
                        advice = ""
                    elif unreadable.startswith(PROBE_OTHER_VERSION):
                        advice = f" Update CashPilotClub on {worker_name} and here to the same version."
                    else:
                        advice = " Check that the node runs normally and look at its logs."
                    probed.append(
                        f"CashPilotClub has not been able to read this node's own API on {worker_name} "
                        f"({unreadable}), so part of what it checks on the node is unchecked.{advice}"
                    )
                if state:
                    probe_state[key] = (definition, state)
            except Exception as exc:
                logger.warning("Health probe check failed for %s on worker %s: %s", slug, wid, exc)
                kept_probe, probed = _kept_probe(key, spec, time.time())
                if kept_probe is not None:
                    probe_state[key] = kept_probe
            if probed:
                probe_hints[key] = probed
        if logged or probed:
            hints[key] = [*logged, *probed]
    _windowed_hints = hints
    _signal_hints = signal_hints
    _probe_hints = probe_hints
    _probe_state = probe_state
    # Only the cooldown is kept: a log read that failed once must not let the
    # next pass restart a copy again within it.
    now = time.time()
    for key, at in list(_auto_restarted_at.items()):
        if now - at >= AUTO_RESTART_COOLDOWN_S:
            _auto_restarted_at.pop(key, None)
    # A stop only matters to the sweep that was running when it came.
    for key, at in list(_owner_stopped_at.items()):
        if at < listed_at:
            _owner_stopped_at.pop(key, None)


#: Seconds between two automatic restarts of one copy (a health signal with ``restart: true``).
AUTO_RESTART_COOLDOWN_S = 6 * 3600
#: (slug, worker id, copy) -> time.time() of the last automatic restart.
_auto_restarted_at: dict[tuple[str, int, int], float] = {}
#: (slug, worker id, copy) -> time.time() of the owner's last Stop, so an automatic
#: restart of a copy listed as running before that Stop does not start it again.
_owner_stopped_at: dict[tuple[str, int, int], float] = {}
#: Orders the owner's Stop and an automatic restart of the same copy.
_copy_locks: dict[tuple[str, int, int], asyncio.Lock] = {}


def _copy_lock(key: tuple[str, int, int]) -> asyncio.Lock:
    return _copy_locks.setdefault(key, asyncio.Lock())


#: The sweep keys a proxied copy (slug, worker id, PROXIED_COPY_KEY + proxy id), apart
#: from the service's own copies, which count from 1. A routed service's copy keeps
#: copy 1: it is the service on that box, and its dashboard row reads that key.
PROXIED_COPY_KEY = 1000


def _routed_proxy_id(row: dict[str, Any]) -> int | None:
    """The proxy a routed service's row (_get_all_worker_containers) runs through; None for any other row."""
    route = row.get("route")
    proxy_id = route.get("proxy_id") if isinstance(route, dict) else None
    return proxy_id if isinstance(proxy_id, int) and not isinstance(proxy_id, bool) else None


def _proxied_copies(workers: list[dict[str, Any]]) -> list[tuple[dict[str, Any], int, int]]:
    """Each running proxied copy the online workers' heartbeats list, as (row, proxy id, copy key) for the sweep.

    Not a routed service's copy, which the containers list already holds, and
    not one its owner or the traffic cap stopped (``held``).
    """
    out: list[tuple[dict[str, Any], int, int]] = []
    for w in workers:
        if w.get("status") != "online" or w.get("id") is None:
            continue
        info = _safe_json(w.get("system_info", "{}"), {})
        if info.get("routes_read") is False:
            # The worker could not say which entries are a routed service, so a
            # routed one would be keyed apart from its copy-1 cooldown and could
            # restart twice in one. Wait for a heartbeat that read its routes.
            continue
        for e in proxies.proxied_entries({"system_info": info}):
            pid = e.get("proxy_id")
            if e.get("routed") is True or e.get("held") is True or not isinstance(pid, int) or isinstance(pid, bool):
                continue
            row = {"slug": egress.container_slug(e), "status": e.get("status"), "_worker_id": w["id"]}
            out.append((row, pid, PROXIED_COPY_KEY + pid))
    return out


async def _restart_proxied(proxy_id: int, worker_id: int, slug: str, *, report_stopped: bool = False) -> dict[str, Any]:
    """Restart a proxied copy where it is (worker: proxy_tunnel.restart), under the lock its Stop and Start take.

    Never a stop and a start: a start that failed after the stop would leave
    the copy stopped for good. The worker refuses a copy its owner or the cap
    stopped. A manual restart requests a structured refusal so the dashboard
    can ask for checked Start if the copy is stopped.
    """
    proxy = await _proxy_or_404(proxy_id)
    async with _proxy_copy_lock(proxy_id, worker_id, slug):
        return await _proxy_worker_call(
            worker_id,
            "POST",
            f"/api/proxied/{slug}/{proxy_id}/restart",
            proxy["definition"],
            json={"report_stopped": True} if report_stopped else None,
            timeout=90,
        )


async def _auto_restart(
    key: tuple[str, int, int], means: list[str], listed_at: float, proxy_id: int | None = None
) -> None:
    """Restart a running copy stuck in a state its catalog says a restart clears. Never raises.

    A ProxyBase client that could not find a relay at its start keeps dialing a
    dead default one forever, and earns nothing until it is restarted. At most
    one restart per copy every AUTO_RESTART_COOLDOWN_S, so a copy a restart does
    not help (the box has no internet) is not restarted over and over. A copy
    the owner stopped after the sweep listed it as running is left stopped: the
    Stop and this restart take the same lock, so a Stop that comes during the
    restart runs after it. A proxied copy (``proxy_id``, a routed service's
    too) restarts where it is (_restart_proxied).
    """
    slug, wid, instance = key
    copy = f"copy {instance}" if instance < PROXIED_COPY_KEY else f"copy through proxy {instance - PROXIED_COPY_KEY}"
    async with _copy_lock(key):
        stopped_at = _owner_stopped_at.get(key)
        if stopped_at is not None and stopped_at >= listed_at:
            logger.info("Left %s %s on worker %s stopped: the owner stopped it", slug, copy, wid)
            return
        now = time.time()
        last = _auto_restarted_at.get(key)
        if last is not None and now - last < AUTO_RESTART_COOLDOWN_S:
            return
        _auto_restarted_at[key] = now
        try:
            if proxy_id is None:
                await _command_and_record(wid, "restart", slug, instance)
            else:
                try:
                    await _restart_proxied(proxy_id, wid, slug)
                except HTTPException as exc:
                    # A 504: the worker got it and may have restarted the copy, so
                    # record it as _command_and_record does, or an older stop stays
                    # the copy's last event and a later crash is never alerted.
                    if exc.status_code == 504 and instance < PROXIED_COPY_KEY:
                        await database.record_health_event(slug, "restart", worker_id=wid, instance=instance)
                    raise
                if instance < PROXIED_COPY_KEY:
                    # A routed service's copy is the service's copy 1: recorded as its Restart button records it.
                    await database.record_health_event(slug, "restart", worker_id=wid, instance=instance)
        except Exception as exc:  # noqa: BLE001 - the next try comes after the cooldown
            logger.warning("Could not restart %s %s on worker %s by itself: %s", slug, copy, wid, exc)
            return
    metrics.record_container_lifecycle("restart", slug)
    logger.warning("Restarted %s %s on worker %s by itself: %s", slug, copy, wid, " ".join(means)[:300])


async def _worker_id_now(w: dict[str, Any], cid: str) -> str:
    """The id worker row ``w`` has now, its alerts moved to it if it changed.

    The sweep works from a snapshot. A phone can move to its install id
    (``_move_phone``) after the snapshot and before the alert is stored, and an
    alert left under the old id would never clear. Read after the write: the
    move either ran after it and moved the alert itself, or ran before this read.
    """
    if w.get("id") is None:
        return cid
    row = await database.get_worker(w["id"])
    now = (row or {}).get("client_id")
    if not now or now == cid:
        return cid
    await database.move_worker_alerts(cid, now)
    return now


@i18n.owner_text
async def _raise_worker_offline_alert(w: dict[str, Any]) -> None:
    """Record + push + bell an offline worker, keyed by client_id.

    client_id is the identity, per this codebase's own rule: workers.name is
    the container hostname, cosmetic, mutable across recreates, and shareable
    by two hosts — keying alerts on it would let one worker suppress or clear
    another's. The display name travels in the message and title only.
    """
    cid = w.get("client_id") or w["name"]
    msg = t("alert.worker.offline", name=w["name"], minutes=_stale_after_seconds(w) // 60)
    alert_id = await database.record_alert("worker", cid, msg)
    cid = await _worker_id_now(w, cid)
    if alert_id:
        # The push floor, checked only on a FRESH row (a deduped record never
        # gets here): a new episode inside the floor keeps its row and bell
        # entry — the dashboard tells the truth — but does not buzz the phone
        # again. Deliberately never reset on recovery; resetting there is
        # exactly the re-arm loop this exists to end.
        now = time.monotonic()
        last_push = _worker_last_offline_push.get(cid)
        if last_push is None or now - last_push >= _WORKER_OFFLINE_PUSH_COOLDOWN_S:
            _worker_last_offline_push[cid] = now
            _spawn(
                _push_alert(
                    "worker",
                    cid,
                    t("alert.title.worker_offline", name=w["name"]),
                    msg,
                    alert_id,
                )
            )
        else:
            logger.info(
                "Offline push for worker '%s' suppressed by the per-worker floor (%.0f min since last)",
                w["name"],
                (now - last_push) / 60,
            )
    # Into the bell NOW (the sweep runs every 2 min); the hourly collection
    # rebuild re-derives it from the workers table.
    if not any(a.get("kind") == "worker" and a.get("client_id") == cid for a in _collector_alerts):
        _collector_alerts.append({"kind": "worker", "platform": w["name"], "client_id": cid, "error": msg})


FLEET_API_KEY = fleet_key.resolve_fleet_key()
HOSTNAME_PREFIX = os.getenv("CASHPILOT_HOSTNAME_PREFIX", "cashpilot")
COLLECT_INTERVAL_MIN = int(os.getenv("CASHPILOT_COLLECT_INTERVAL", "60"))
_RAW_COLLECTION_TIMEOUT = os.getenv("CASHPILOT_COLLECT_TIMEOUT", "").strip()
COLLECTION_TIMEOUT_SEC: float | None = float(_RAW_COLLECTION_TIMEOUT) if _RAW_COLLECTION_TIMEOUT else None


def _collection_timeout_seconds() -> float:
    """Overall deadline for one collection run, always strictly below the interval."""
    interval_sec = max(1.0, float(COLLECT_INTERVAL_MIN) * 60.0)
    if COLLECTION_TIMEOUT_SEC is not None and COLLECTION_TIMEOUT_SEC > 0:
        return min(float(COLLECTION_TIMEOUT_SEC), interval_sec * 0.9)
    # Cap at 10 minutes for long intervals and stay at 80% of short ones so a
    # wedged run is cancelled and releases _collection_lock before the next tick.
    return min(600.0, interval_sec * 0.8)


STALE_WORKER_SECONDS = constants.STALE_WORKER_SECONDS
# A phone reports from Android's WorkManager, whose shortest period is 15
# minutes, so 180 s would show every phone offline between two reports.
# Three missed periods, the same rule as the 60 s Docker workers.
STALE_ANDROID_WORKER_SECONDS = 45 * 60


def _stale_after_seconds(w: dict[str, Any]) -> int:
    """How long this worker may stay silent before it is marked offline."""
    info = w.get("system_info") or {}
    if not isinstance(info, dict):  # raw DB rows carry it as JSON text
        info = _safe_json(info, {})
    if placement.is_android(info):
        return STALE_ANDROID_WORKER_SECONDS
    return STALE_WORKER_SECONDS


async def _warm_session_epochs() -> None:
    """Restore the in-memory per-user session-epoch cache from durable state.

    Two sources are merged, taking the later timestamp per user:
      - ``users.password_changed_at`` — a password change invalidates older sessions.
      - ``session_revocations.revoked_before`` — a delete/demote invalidates older
        sessions and survives the users row being deleted.

    This runs at startup so those invalidations survive a UI restart. Without the
    revocation half, a delete/demote (which only bumps the in-memory epoch) would be
    forgotten on the next restart and the account's still-valid cookie would be
    honored again with its old role — the bug this fixes.
    """
    epochs: dict[int, float] = {}
    for _u in await database.list_users_with_pwd_epoch():
        changed = _u.get("password_changed_at") or 0.0
        if changed:
            epochs[_u["id"]] = changed
    for _r in await database.list_session_revocations():
        uid = _r["user_id"]
        epochs[uid] = max(epochs.get(uid, 0.0), _r["revoked_before"] or 0.0)
    for uid, ts in epochs.items():
        auth.set_user_pwd_epoch(uid, ts)


async def _load_notification_prefs() -> None:
    """Settings > Notifications, read once at start; a save updates it in place."""
    try:
        stored = await database.get_config(notify_prefs.CONFIG_KEY)
    except Exception as exc:  # noqa: BLE001 - the defaults are today's behaviour
        logger.warning("Could not read the notification settings, using the defaults: %s", exc)
        stored = None
    notify_prefs.load(stored if isinstance(stored, str) else None)


async def _restore_background_locale() -> None:
    """Write alerts in the owner's language from the first collection on, not English until they visit."""
    try:
        saved = await database.get_config(i18n.BACKGROUND_KEY)
    except Exception as exc:  # noqa: BLE001 - English alerts are the safe default
        logger.warning("Could not read the owner's language for alerts: %s", type(exc).__name__)
        return
    if isinstance(saved, str) and saved:
        i18n.set_background(saved)


@asynccontextmanager
async def lifespan(app: FastAPI):
    # Startup
    # Before anything touches credentials: refuse to run when the encryption key
    # cannot survive a restart. Continuing would encrypt every credential entered
    # during this run under a key that dies with the process.
    database.verify_encryption_key_persisted()
    # And refuse a key that reads none of the credentials already stored: a
    # restore without its key, or a secret file holding another install's key.
    database.verify_encryption_key_matches()
    # A sign-in CAPTCHA the operator asked for but that cannot work refuses the
    # start the same way, rather than running with sign-in unprotected.
    captcha.check_startup()
    await database.init_db()
    await database.connect_shared()
    # Initialize the IP-check mode before accepting requests so one-shot proxy
    # tests can trigger custom lookups immediately; stays fail-closed on error.
    try:
        await ip_quality.read_config()
    except Exception as exc:  # noqa: BLE001
        logger.warning("IP checks could not read the config at startup: %s", type(exc).__name__)
    await _restore_background_locale()
    await _load_notification_prefs()
    # Warm the per-user session-epoch cache (password changes + delete/demote
    # revocations) so invalidated sessions are rejected without a DB hit in the
    # request path — and, crucially, so those invalidations survive a restart.
    await _warm_session_epochs()
    # Restore the collector alerts persisted by earlier runs, so a restart doesn't
    # silently clear the notification bell while the underlying collector is still
    # broken (previously these lived only in memory).
    await _warm_collector_alerts()
    await _refresh_activity_bell()
    # Credentials saved before saving them began creating a tracking row are
    # otherwise inert forever, while Settings shows them as "Configured".
    await _track_fully_configured_services()
    # First-run setup token: while no users exist, require a one-time token
    # (printed below) for /register so a proxy-exposed instance cannot be seized
    # by the first public visitor. Persisted in config so it survives restarts;
    # cleared once the owner account is created.
    if not await database.has_any_users():
        _tok = await database.get_config("_setup_token")
        if not _tok:
            _tok = setup_token.generate()
            await database.set_config("_setup_token", _tok)
        setup_token.set_active(_tok)
        setup_token.announce(logger, _tok)
    if not notify.is_enabled():
        # The push path exists so problems reach someone when nobody is
        # watching the dashboard — and a default install has never armed it.
        # Say so once, loudly, in the same place the setup token announces
        # itself; anything quieter and this line is its own counterexample.
        logger.warning(
            "No notification channel configured — alerts will only appear in the UI bell, "
            "which somebody has to open. Set CASHPILOT_NTFY_URL, CASHPILOT_WEBHOOK_URL or "
            "the CASHPILOT_TELEGRAM_* variables to get collector failures, offline workers "
            "and payout prompts pushed out-of-band."
        )

    catalog.load_services()
    catalog.register_sighup()
    # Deployments from before the identity ledger (issue #740) show in it too.
    await _backfill_identities()
    # Backup files uploaded for a restore before this start: none can be used now.
    _restore_sweep()

    def _on_job_event(event):
        logger.error("Scheduler job %s failed or missed", event.job_id, exc_info=getattr(event, "exception", None))

    scheduler.add_listener(_on_job_event, EVENT_JOB_ERROR | EVENT_JOB_MISSED)
    scheduler.add_job(
        _run_collection,
        "interval",
        minutes=COLLECT_INTERVAL_MIN,
        id="collect",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    scheduler.add_job(
        _retry_device_links,
        "interval",
        minutes=3,
        id="retry_device_links",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    scheduler.add_job(
        _run_health_check,
        "interval",
        minutes=5,
        # Every other job runs on whole minutes from start, so on the hour five
        # of them started in the same millisecond as this one, and its write
        # found the database locked about one run in twelve: that run recorded
        # no health events and sent no alerts. Half a minute out of step, it
        # never starts beside another job.
        start_date=datetime.now(UTC) + timedelta(minutes=5, seconds=30),
        id="health_check",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    scheduler.add_job(
        _check_stale_workers,
        "interval",
        minutes=2,
        id="stale_workers",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    scheduler.add_job(
        _check_windowed_signals,
        "interval",
        minutes=30,
        id="windowed_signals",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    scheduler.add_job(
        _run_data_retention,
        "interval",
        hours=24,
        id="data_retention",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    scheduler.add_job(
        _run_rate_backfill,
        "interval",
        hours=24,
        id="rate_backfill",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    # Activity (docs/activity.md): the raw-address purge, the spike check and
    # the network table refresh. Hourly, so no address outlives a day by more
    # than an hour even when no heartbeat arrives to purge on ingest.
    scheduler.add_job(
        _run_activity_hourly,
        "interval",
        hours=1,
        id="activity_hourly",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    # IP checks (docs/ip-quality.md): refresh the downloaded lists when due and
    # purge old answers. First run two minutes after start, so a restart in
    # "online" mode starts looking up again without waiting an hour.
    scheduler.add_job(
        _run_ip_checks_hourly,
        "interval",
        hours=1,
        start_date=datetime.now(UTC) + timedelta(minutes=2, seconds=15),
        id="ip_checks_hourly",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    scheduler.add_job(
        _run_vacuum,
        "interval",
        weeks=1,
        id="db_vacuum",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    # Frequent tick, daily fetch: refresh() asks GitHub once a day after a check
    # that worked and an hour after one that failed, so a rate-limited startup
    # check no longer leaves the release unknown for a whole day. A tick that
    # is not due fetches nothing. Every failure mode inside refresh() lands on
    # UNKNOWN, so a firewalled install produces no noise at all.
    scheduler.add_job(
        update_check.refresh,
        "interval",
        seconds=update_check.SCHEDULER_TICK_SECONDS,
        id="update_check",
        max_instances=1,
        coalesce=True,
        # 300 like every other job here rather than a carve-out. A missed daily
        # check simply happens tomorrow; that is not worth an exception to a
        # convention a test enforces uniformly.
        misfire_grace_time=300,
    )
    # The Android client's own release track, on the same cadence and with
    # the same failure contract. Separate job rather than folded into the one
    # above so a GitHub hiccup fetching one cannot suppress the other.
    scheduler.add_job(
        update_check.refresh_android,
        "interval",
        seconds=update_check.SCHEDULER_TICK_SECONDS,
        id="update_check_android",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    # Which recent releases fix a security problem, so the banner can show one
    # at once instead of after its weekly pause (issue #715). Its own job so a
    # failure reading the list cannot touch the newest-release tag above.
    scheduler.add_job(
        update_check.refresh_security,
        "interval",
        seconds=update_check.SCHEDULER_TICK_SECONDS,
        id="update_check_security",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    # Proxy traffic caps that reset on a day of the month (app/proxies.py).
    scheduler.add_job(
        _run_proxy_cap_resets,
        "interval",
        hours=1,
        id="proxy_cap_resets",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    # Money waiting (app/obligations.py): store new clock starts and push each
    # reminder once per stage. No startup run, so a restart never bursts pushes.
    scheduler.add_job(
        _run_obligations,
        "interval",
        minutes=60,
        id="obligations",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    scheduler.add_job(
        exchange_rates.refresh,
        "interval",
        minutes=15,
        id="exchange_rates",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    # App image updates (app/image_updates.py): each tick starts the daily
    # run once the owner's hour has come. Not run at startup.
    scheduler.add_job(
        _image_update_tick,
        "interval",
        minutes=5,
        id="image_updates",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    # Daily rewards auto-claim (app/routers/claims.py, docs/daily-rewards.md).
    # The tick only compares each service's next_attempt_at, where the jitter
    # lives, and acts for none until the owner switches one on. Two minutes and
    # 45 seconds out of step with the whole-minute jobs, as the health check is,
    # so its writes never meet theirs. Not run at startup.
    scheduler.add_job(
        claims_router.claims_tick,
        "interval",
        minutes=30,
        start_date=datetime.now(UTC) + timedelta(minutes=2, seconds=45),
        id="claims_tick",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    # A backup file uploaded for a restore and then left goes at
    # RESTORE_UPLOAD_TTL on its own timer (_restore_expire); this sweep also
    # deletes a file in the folder no upload of this process knows.
    scheduler.add_job(
        _run_restore_sweep,
        "interval",
        minutes=5,
        id="restore_sweep",
        max_instances=1,
        coalesce=True,
        misfire_grace_time=300,
    )
    scheduler.start()
    # Kick the release checks NOW rather than waiting out the first 24-hour
    # interval. APScheduler's interval trigger does not fire on start, and this
    # container is recreated on every deploy -- so on an install that ships more
    # often than daily the check would never run at all, and the update banner
    # would sit permanently at known=false. Spawned, not awaited: a slow or
    # unreachable GitHub must not delay startup, and every failure inside these
    # already lands on UNKNOWN.
    _spawn(update_check.refresh())
    _spawn(update_check.refresh_android())
    _spawn(update_check.refresh_security())
    # Retention too, for the same reason: its 24-hour interval counts from
    # process start, so an install that restarts more than once a day (every
    # release recreates this container) never purged anything at all.
    _spawn(_run_data_retention())
    # Filling missing rates calls CoinGecko, so it is spawned: a blocked egress
    # must not delay startup.
    _spawn(_run_rate_backfill())
    # And VACUUM, which has the same trap on a weekly interval; it checks its
    # own last run, so this rewrites the file at most once a week.
    _spawn(_run_vacuum())
    # The Activity purge too: its hourly timer restarts with the process, so a
    # UI restarted more often than hourly would keep addresses past a day.
    _spawn(_run_activity_purge())
    # And the proxy cap reset: its hourly timer restarts with the process too, so
    # a UI restarted more often than hourly would leave a capped proxy's copies
    # stopped past its reset day.
    _spawn(_run_proxy_cap_resets())

    # Exchange rates are spawned too: an egress firewall that drops the request
    # held startup for the client's 15 s timeout. The first collection waits
    # for them, because it stores the fx rate of each balance it records.
    async def _rates_then_first_collection() -> None:
        await exchange_rates.refresh()
        await _run_collection()

    _spawn(_rates_then_first_collection())
    _spawn(_check_windowed_signals())
    # The fleet port (docs/fleet-transport.md, step 2a): the two box routes over
    # TLS 1.3 with this UI's own key, beside the dashboard. It never raises: a
    # broken key file or a busy port closes that port only, and the Fleet page
    # says why. Its blocking setup runs in a thread, and the wait is bounded
    # (fleet_tls.SETUP_TIMEOUT, STARTUP_TIMEOUT), so the dashboard always starts.
    fleet_listener = fleet_tls.FleetListener(app)
    await fleet_listener.start()
    logger.info("CashPilotClub UI started (container ops via workers)")

    yield

    # Shutdown
    await fleet_listener.stop()
    scheduler.shutdown(wait=False)
    # Before the database closes: the IP checks consumer may be reading the config.
    try:
        await ip_quality.stop()
    except Exception as exc:  # noqa: BLE001
        logger.warning("IP checks: could not stop the lookup queue (%s)", type(exc).__name__)
    await database.close_shared()
    from app.collectors import close_all_collectors

    await close_all_collectors()
    logger.info("CashPilotClub stopped")


app = FastAPI(
    title="CashPilotClub",
    version=version.current(),
    lifespan=lifespan,
    # Off by default. FastAPI serves these unauthenticated, and this app's
    # schema is a map of its own admin surface — every route, parameter and
    # body shape, including the worker and payout endpoints. The owner gets
    # the schema at /api/openapi.json and /api/docs (app/routers/api_docs.py).
    docs_url=None,
    redoc_url=None,
    openapi_url=None,
)
metrics.setup(app)


# Whether a trusted reverse proxy sits in front (opt-in). Only then do we believe an
# X-Forwarded-Proto header for deciding HTTPS (matches app.deps._TRUST_PROXY semantics;
# read here directly to avoid importing deps into the middleware).
_HSTS_TRUST_PROXY = os.getenv("CASHPILOT_TRUSTED_PROXY", "").strip().lower() in ("1", "true", "yes", "on")


# The one third-party script the pages load (app/templates/base.html).
_CHART_JS_URL = "https://cdn.jsdelivr.net/npm/chart.js@4.4.8/dist/chart.umd.min.js"

_UNSAFE_METHODS = frozenset({"POST", "PUT", "PATCH", "DELETE"})


def _without_default_port(netloc: str) -> str:
    netloc = netloc.strip().lower()
    for port in (":80", ":443"):
        if netloc.endswith(port):
            return netloc[: -len(port)]
    return netloc


def _is_same_origin(request: Request) -> bool:
    """Did a browser send this request from a CashPilot page, or is it not a browser?

    Sec-Fetch-Site comes from the browser and cannot be set by a page, so it wins
    when present. Browsers send it only to HTTPS and localhost addresses, so
    plain-HTTP access (a LAN IP and port, a proxy without TLS) and old browsers
    send only Origin; compare it with the Host the request came in on, or with
    any X-Forwarded-Host entry. Trusting X-Forwarded-Host here is safe without
    CASHPILOT_TRUSTED_PROXY: a cross-site form cannot set it, and a cross-site
    fetch that sets it needs a CORS preflight this app never grants. A request
    with neither header is not from a browser (the Desktop and Android clients,
    curl, Home Assistant), so it passes.
    """
    site = request.headers.get("sec-fetch-site")
    if site is not None:
        return site in ("same-origin", "none")
    origin = request.headers.get("origin")
    if origin is None:
        return True
    netloc = _without_default_port(urllib.parse.urlsplit(origin).netloc)
    hosts = {_without_default_port(request.headers.get("host", ""))}
    hosts.update(_without_default_port(h) for h in request.headers.get("x-forwarded-host", "").split(","))
    return bool(netloc) and netloc in hosts


class _SameOriginMiddleware(BaseHTTPMiddleware):
    """Refuse a state-changing request that carries the session cookie from another site.

    SameSite=Lax still sends the cookie from a same-site page: another service on
    the same host on another port, or a sibling subdomain. Such a page could
    otherwise stop containers, reject payouts or add users as the owner.
    Requests with no session cookie (Bearer API keys, worker heartbeats, the
    Desktop and Android clients) are not affected.
    """

    async def dispatch(self, request, call_next):
        if (
            request.method in _UNSAFE_METHODS
            and auth.session_cookie_name(request) in request.cookies
            and not _is_same_origin(request)
        ):
            return JSONResponse(
                {
                    "detail": t("api.cross_site_request_refused"),
                    "hint": t("api.behind_reverse_proxy_pass_original"),
                },
                status_code=403,
            )
        return await call_next(request)


app.add_middleware(_SameOriginMiddleware)


# Security headers middleware
def _content_security_policy(
    nonce: str, extra: dict[str, tuple[str, ...]] | None = None, framed_by_self: bool = False
) -> str:
    """The CSP for one response. ``extra`` adds origins per directive.

    Without ``extra`` there is no frame-src, so frames fall back to
    default-src 'self'. With a frame-src origin, 'self' stays in it, so adding
    an origin never takes that fallback away. ``framed_by_self`` lets a page of
    the same origin frame this one: Home Assistant shows an add-on's dashboard
    in a frame on its own page (app/base_path.py), and only such a request gets it.
    """
    extra = extra or {}

    def more(directive: str) -> str:
        return "".join(f" {origin}" for origin in extra.get(directive, ()))

    frame_src = f"frame-src 'self'{more('frame-src')}; " if extra.get("frame-src") else ""
    return (
        "default-src 'self'; "
        # Only the one CDN file the pages load (chart.js, with SRI in
        # base.html). The whole jsdelivr host would let an injected
        # <script src> load any npm package or GitHub file.
        f"script-src 'self' {_CHART_JS_URL} 'nonce-{nonce}'{more('script-src')}; "
        f"style-src 'self' https://fonts.googleapis.com 'unsafe-inline'{more('style-src')}; "
        "font-src 'self' https://fonts.gstatic.com; "
        "img-src 'self' data:; "
        f"connect-src 'self'{more('connect-src')}; "
        f"{frame_src}"
        f"frame-ancestors {"'self'" if framed_by_self else "'none'"}; "
        "base-uri 'none'; "
        "object-src 'none'; "
        "form-action 'self'"
    )


class _SecurityHeadersMiddleware(BaseHTTPMiddleware):
    async def dispatch(self, request, call_next):
        # A fresh nonce per response. Templates read it via request.state so the
        # value in the header and the value in the markup can never disagree —
        # if they did, every inline script would be blocked and the UI would
        # simply stop working.
        nonce = secrets.token_urlsafe(16)
        request.state.csp_nonce = nonce
        response = await call_next(request)
        response.headers["X-Content-Type-Options"] = "nosniff"
        # A request that came through a trusted prefix proxy (Home Assistant's
        # ingress, app/base_path.py) is shown in a frame on that proxy's page,
        # which has the same origin. Every other request may not be framed.
        framed = bool(base_path.of(request))
        response.headers["X-Frame-Options"] = "SAMEORIGIN" if framed else "DENY"
        response.headers["Referrer-Policy"] = "strict-origin-when-cross-origin"
        response.headers["Permissions-Policy"] = "camera=(), microphone=(), geolocation=()"
        # script-src no longer allows 'unsafe-inline' (bead guw). Inline event
        # handlers are gone — every control goes through one delegated listener —
        # and the few remaining inline <script> blocks carry a per-response
        # nonce. That matters because this UI renders provider-supplied strings:
        # with 'unsafe-inline', any markup an attacker gets into one of those
        # executes.
        #
        # style-src keeps 'unsafe-inline' for now: the templates carry inline
        # style= attributes, which a nonce cannot cover, and a style injection
        # cannot execute script. Narrower than script, and honest about staying.
        #
        # base-uri/object-src/form-action are additive hardening that costs
        # nothing: block <base> hijack of relative script URLs, disallow plugins,
        # and stop a form POSTing credentials off-origin if an XSS is ever found.
        #
        # The sign-in page alone, and only while a CAPTCHA is configured, adds
        # that one provider's origins (app/captcha.py). The route marks the
        # response by setting request.state.captcha; every other page, and the
        # login page with the CAPTCHA off, gets the policy unchanged.
        captcha_cfg = getattr(request.state, "captcha", None)
        response.headers["Content-Security-Policy"] = _content_security_policy(
            nonce, captcha_cfg.provider.csp if captcha_cfg is not None else None, framed_by_self=framed
        )
        # HSTS only when the request is actually HTTPS, so plain-HTTP local dev is never
        # pinned to https (which would hard-break it). Behind a trusted proxy that
        # terminates TLS the app sees http, so honor X-Forwarded-Proto there.
        proto = request.headers.get("x-forwarded-proto") if _HSTS_TRUST_PROXY else request.url.scheme
        if proto == "https":
            response.headers["Strict-Transport-Security"] = "max-age=63072000; includeSubDomains"
        return response


app.add_middleware(_SecurityHeadersMiddleware)
# Outermost, so every request, its error pages included, knows its language.
app.add_middleware(i18n.LocaleMiddleware)
# Outside even that: the prefix a trusted proxy names (Home Assistant's ingress)
# must be in the scope before anything routes, redirects or renders a link.
app.add_middleware(base_path.BasePathMiddleware)


@app.exception_handler(RequestValidationError)
async def _validation_error_handler(request: Request, exc: RequestValidationError) -> JSONResponse:
    """FastAPI's 422 body echoes the offending input, and some inputs cannot be
    encoded — so the rejection itself became a 500.

    JSON has no ``NaN`` or ``Infinity``. Python's parser accepts them anyway, so
    a client can put one in a float field; pydantic correctly rejects it, and
    then the default handler tries to serialise ``{"input": nan}`` and Starlette's
    encoder raises "Out of range float values are not JSON compliant". The client
    gets an opaque 500 for what is squarely a bad request, and the log fills with
    a traceback that names the encoder rather than the cause.

    Non-finite floats are therefore rendered as their names. That keeps the
    message diagnostic ("we saw NaN") instead of dropping the field, and it fixes
    the whole class rather than the one endpoint that happens to take a float
    today. Every other error is passed through byte-for-byte, so the response
    shape callers already parse is unchanged.
    """
    # jsonable_encoder FIRST, exactly as FastAPI's own handler does: a custom
    # validator's error carries the raised ValueError OBJECT in ctx, which is not
    # serialisable either. Encoding then sanitising fixes both without changing
    # the body for any error that was already fine.
    errors = exc.errors()
    # The route path, not the browser's: under a proxy's prefix (Home
    # Assistant's ingress) the browser's path starts with that prefix.
    path = base_path.route_path(request)
    if path.startswith(("/api/proxies", "/api/deploy/", "/api/workers/", "/api/services/")):
        # A proxy body carries its password or auth key, a deploy its env and
        # a wallet seed phrase, a reveal the password, and the default 422
        # echoes the rejected input.
        errors = [{k: v for k, v in err.items() if k not in ("input", "ctx")} for err in errors]
        if path.startswith("/api/deploy/"):
            for error in errors:
                loc = error.get("loc", ())
                if len(loc) > 2 and loc[:2] == ("body", "env"):
                    error["loc"] = (*loc[:2], "<environment key>")

    return JSONResponse(status_code=422, content={"detail": _json_safe(jsonable_encoder(errors))})


def _json_safe(value: Any) -> Any:
    """Recursively replace values the JSON encoder refuses — currently only
    non-finite floats.

    Deliberately narrow. ``bool`` needs no special case: it subclasses ``int``,
    not ``float``, so the check below never sees it. An earlier version guarded
    for it anyway, with a comment that was simply wrong; a negative control
    showed removing the guard changed nothing, so it went.
    (``test_booleans_survive_as_booleans`` still pins the guarantee.)
    """
    if isinstance(value, dict):
        return {k: _json_safe(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_json_safe(v) for v in value]
    if isinstance(value, float) and not math.isfinite(value):
        return repr(value)  # "nan", "inf", "-inf"
    return value


class _VersionedStaticFiles(StaticFiles):
    """Static files; a ``?v=<release>`` URL is cached for a year without a revalidation.

    base.html puts the release on every own asset (test_static_assets_are_versioned),
    so a new release is a new URL. Only the running release's own ``?v=`` gets
    that: a source build renders ``?v=dev`` on every rebuild, and a year-long
    cache would keep the old app.js against the new pages. Anything else keeps
    the default revalidation by ETag.
    """

    async def get_response(self, path: str, scope: Any) -> Response:
        response = await super().get_response(path, scope)
        if response.status_code == 200 and version.series(version.current()):
            asked = urllib.parse.parse_qs((scope.get("query_string") or b"").decode("latin-1")).get("v", [])
            if version.display() in asked:
                response.headers["Cache-Control"] = "public, max-age=31536000, immutable"
        return response


# Static files, gzipped: app.js and style.css are about 366 KB raw, 95 KB gzipped.
# Only here, not app-wide: pages carry a CSRF token next to reflected input.
app.mount("/static", GZipMiddleware(_VersionedStaticFiles(directory="app/static"), minimum_size=1024), name="static")


async def _i18n_bundle(request: Request) -> Response:
    """A locale's strings for app/static/js/i18n.js, as ``window.CP_I18N``.

    Public, like /static: the sign-in page needs its strings before anyone signs
    in, and the strings are the same for everyone. Cached like the static files,
    a year on the running release's own ``?v=``.
    """
    asked = request.path_params["locale"]
    if asked not in i18n.available():
        return PlainTextResponse("Unknown locale", status_code=404)
    body = i18n.bundle_js(asked)
    etag = '"' + hashlib.sha256(body.encode("utf-8")).hexdigest()[:16] + '"'
    headers = {"ETag": etag, "Cache-Control": "no-cache"}
    if version.series(version.current()) and version.display() in request.query_params.getlist("v"):
        headers["Cache-Control"] = "public, max-age=31536000, immutable"
    if request.headers.get("if-none-match") == etag:
        return Response(status_code=304, headers=headers)
    return Response(body, media_type="text/javascript; charset=utf-8", headers=headers)


# Gzipped like /static: the strings carry no secret and no reflected input.
app.mount(
    "/i18n",
    GZipMiddleware(Starlette(routes=[Route("/{locale}.js", _i18n_bundle)]), minimum_size=1024),
    name="i18n",
)


# ---------------------------------------------------------------------------
# Auth helpers + templates (shared, defined in app.deps).
#
# Imported here so ``app.main._require_owner`` / ``app.main.templates`` keep
# resolving for tests and for the split router groups, which reference them
# through the ``app.main`` namespace (e.g. ``main._require_owner``).
# ---------------------------------------------------------------------------
from app.deps import (  # noqa: E402
    _login_redirect,  # noqa: F401  (re-exported for app.main.* test/router surface)
    _require_auth_api,
    _require_first_run_access,  # noqa: F401  (re-exported for app.main.* router surface)
    _require_owner,
    _require_private_network,  # noqa: F401  (re-exported for app.main.* router surface)
    _require_reader,
    _require_writer,
    client_ip,  # noqa: F401  (re-exported for app.main.* router surface)
    require_step_up,
    templates,  # noqa: F401  (re-exported for app.main.* router/test surface)
    unauthorized,
)

# ---------------------------------------------------------------------------
# API: Services
# ---------------------------------------------------------------------------


@app.get("/api/mode")
async def api_mode(request: Request) -> dict[str, Any]:
    """Return CashPilot operating mode and Docker availability."""
    _require_auth_api(request)
    return {"docker": False, "mode": "ui"}


@app.get("/api/services")
async def api_list_services(request: Request) -> list[dict[str, Any]]:
    _require_auth_api(request)
    locale = i18n.current()
    return [catalog.localized_service(svc, locale) for svc in catalog.get_services()]


def _collector_needs_setup(slug: str, config: dict[str, str]) -> bool:
    """True if `slug` has an earnings collector whose required config is unset.

    A service can be deployed and earning while CashPilot still can't read its
    balance because the (separate) collector credentials haven't been entered.
    This distinguishes that "not set up yet" state from a real collector error.
    """
    from app.collectors import _COLLECTOR_ARGS, COLLECTOR_MAP

    if slug not in COLLECTOR_MAP:
        return False
    svc = catalog.get_service(slug)
    if svc and svc.get("status") == "dead":
        return False
    for arg in _COLLECTOR_ARGS.get(slug, []):
        if arg.startswith("?"):  # optional arg — not required for setup
            continue
        if not config.get(f"{slug}_{arg}", ""):
            return True
    return False


# Catalog statuses a service must never be deployed with. Shared by the catalog
# listing (which hides them) and the deploy gate (which refuses them) so the two
# can't drift apart again — previously the listing hid all three but deploy only
# refused "dead", so a direct link or a stale page could still deploy a broken or
# dropped service and then silently earn nothing.
from app.constants import MAX_INSTANCES  # noqa: E402
from app.constants import UNDEPLOYABLE_STATUSES as _UNDEPLOYABLE_STATUSES  # noqa: E402 - single source, see constants

# One definition each, shared with custom services (app/custom_services.py).
_split_image = custom_services.split_image


# The architecture table and the per-arch image resolver live in app/arch.py so
# the preflight, the compose export and the deploy proxy reason in one vocabulary.
_ARCH_FAMILY = arch.MACHINE_FAMILY
_image_for_arch = arch.image_for


def _image_outdated(deployed: str, catalog_image: str) -> bool:
    """True when a running container's image no longer matches the catalog entry.

    Flags the case a provider changed its image path (the ProxyBase migration) or the
    catalog re-pinned to a new digest — so the dashboard can prompt a re-deploy instead
    of showing a healthy-looking container that is silently running a retired image.
    Deliberately conservative: unknown/empty images and a pure tag-vs-digest difference
    of the same repository are NOT flagged.
    """
    if not deployed or not catalog_image:
        return False
    # A bare image ID: the image has neither a tag nor a digest (loaded or built
    # locally), so there is no repository to compare. Unknown, not outdated.
    if deployed.startswith("sha256:"):
        return False
    d_repo, _, d_digest = _split_image(deployed)
    c_repo, _, c_digest = _split_image(catalog_image)
    if d_repo != c_repo:
        return True
    return bool(c_digest and d_digest and c_digest != d_digest)


def _docker_hub_short(ref: str) -> str:
    """docker.io/library/busybox:1 as Docker reports it back: busybox:1."""
    for prefix in (
        "docker.io/library/",
        "index.docker.io/library/",
        "registry-1.docker.io/library/",
        "docker.io/",
        "index.docker.io/",
        "registry-1.docker.io/",
        "library/",
    ):
        if ref.startswith(prefix):
            return ref[len(prefix) :]
    return ref


def _custom_image_outdated(deployed: str, wanted: str) -> bool:
    """Whether a box runs another image than the custom service's definition.

    Stricter than _image_outdated, which ignores a tag change of the same
    repository on purpose: a custom service's reference is the user's own
    choice, so any edit (a tag, a digest, a switch between the two) shows the
    redeploy prompt. Docker Hub spellings are compared in their short form, and
    no tag reads as "latest", which is what Docker pulls and reports. A bare
    image ID tells nothing, so it is never flagged.
    """
    deployed, wanted = _docker_hub_short(deployed), _docker_hub_short(wanted)
    if not deployed or not wanted or deployed.startswith("sha256:"):
        return False
    d_repo, d_tag, d_digest = _split_image(deployed)
    w_repo, w_tag, w_digest = _split_image(wanted)
    if d_repo != w_repo or bool(d_digest) != bool(w_digest):
        return True
    if w_digest:
        return d_digest != w_digest
    return (d_tag or "latest") != (w_tag or "latest")


def _apply_service_meta(entry: dict[str, Any], svc: dict[str, Any] | None, in_use: Eligibility) -> None:
    """Attach the catalog-derived cashout / referral / website fields to a deployed
    entry. Shared by the container-backed and external paths; a no-op when the catalog
    no longer lists the deployed slug."""
    if not svc:
        return
    cashout = svc.get("cashout", {})
    if cashout:
        entry["cashout"] = cashout
    referral = svc.get("referral", {})
    if referral:
        entry["referral_url"] = referral.get("signup_url", "")
        entry["referral"] = {"code": referral.get("code", ""), "signup_url": referral.get("signup_url", "")}
    # Deployed is not always in use: a node whose account is not saved yet keeps
    # its referral signup (_eligibility, referral.account_fields). None:
    # unknown, so neither the signup nor the account links show.
    entry["in_use"] = in_use.state(entry["slug"])
    entry["website"] = svc.get("website", "")
    # An account link (_eligibility): only while the service is surely in use.
    entry["support_url"] = svc.get("support_url", "") if in_use.link_shown(entry["slug"]) else ""


#: Config key holding the muted drift warnings: {"<slug>|<worker id>": catalog fingerprint}.
_DRIFT_IGNORED_KEY = "drift_ignored"
# The map is read, extended and written back whole; two Ignores at once must not drop one.
_drift_ignore_lock = asyncio.Lock()


def _drift_ignored(config: dict[str, Any]) -> dict[str, str]:
    raw = _safe_json(config.get(_DRIFT_IGNORED_KEY) or "{}", {})
    return {str(k): str(v) for k, v in raw.items()} if isinstance(raw, dict) else {}


@app.post("/api/services/{slug}/drift/ignore")
async def api_drift_ignore(
    request: Request, slug: str, worker_id: int, _auth: dict[str, Any] = Depends(_require_owner)
) -> dict[str, str]:
    """Mute the drift warning of ``slug`` on one worker until the catalog changes it.

    For a container the owner changed on purpose. The mute is tied to the
    catalog's fingerprint of the judged fields, so a later catalog fix to this
    service shows again instead of hiding behind an old decision.
    """
    svc = catalog.get_service(slug)
    if not svc:
        raise HTTPException(status_code=404, detail=t("api.service_not_found", slug=slug))
    async with _drift_ignore_lock:
        cfg = await database.get_config()
        ignored = _drift_ignored(cfg if isinstance(cfg, dict) else {})
        ignored[f"{slug}|{worker_id}"] = drift.catalog_fingerprint(svc)
        await database.set_config(_DRIFT_IGNORED_KEY, json.dumps(ignored, sort_keys=True))
    return {"status": "ignored"}


async def _instance_drift(
    svc: dict[str, Any] | None,
    slug: str,
    inst: dict[str, Any],
    custom_image: str | None,
    specs: dict[tuple[str, int], dict[str, Any] | None],
) -> tuple[list[str], bool, dict[str, Any] | None]:
    """How this running copy differs from what a redeploy would build, whether it has a record, and the move advice.

    Never raises: a record that cannot be read leaves the copy judged on the
    catalog alone, and a check that fails says nothing rather than blanking
    the dashboard.
    """
    wid = inst.get("_worker_id")
    try:
        if wid is not None and (slug, wid) not in specs:
            specs[(slug, wid)] = await database.get_deployment_spec(slug, worker_id=wid)
    except Exception as exc:
        logger.warning("Could not read the deployment record of %s on worker %s: %s", slug, wid, exc)
        specs[(slug, wid)] = None
    recorded = specs.get((slug, wid)) if wid is not None else None
    try:
        found = drift.container_drift(
            svc, inst.get("shape"), recorded, custom_image=custom_image, worker_arch=inst.get("_arch")
        )
        move = drift.move_advice(svc, inst.get("shape"), recorded, inst.get("_isolation_mode")) if found else None
    except Exception as exc:
        logger.warning("Drift check failed for %s on worker %s: %s", slug, wid, exc)
        return [], False, None
    return found, recorded is not None, move


@app.get("/api/services/deployed")
async def api_services_deployed(request: Request) -> list[dict[str, Any]]:
    """Return deployed services with container status, balance, CPU, memory.

    Multiple containers for the same slug (multi-node) are aggregated into a
    single row with summed CPU/memory, an instance count, and per-instance
    details for the expandable sub-row UI.
    """
    user = _require_reader(request)
    # The read-only key feeds Grafana and Home Assistant widgets. A route's
    # exit IP can be a home WAN address (a Tailscale exit node), so that key
    # never sees it; a signed-in user already reads it on the workers page.
    show_route = (user or {}).get("r") != "reader"
    # One read of the workers for both real container rows and the missing-row
    # inventory check below, so the two never judge different heartbeat snapshots.
    workers = await database.list_workers()
    statuses: list[dict[str, Any]] = await _get_all_worker_containers(workers)
    # A routed entry can describe a tunnel with no earner. Its "missing"
    # status needs the same inventory proof as a deployment with no entry.
    statuses = [status for status in statuses if status.get("status") != "missing"]
    _, account_disabled = await _account_disabled_evidence(statuses)
    account_disabled |= _account_disabled_clear_failed
    in_use = await _eligibility(containers=statuses, workers=workers)

    # Get latest earnings per platform for balance display
    earnings = await database.get_earnings_summary()
    balance_map = {e["platform"]: e["balance"] for e in earnings}
    currency_map = {e["platform"]: e["currency"] for e in earnings}

    # Get health scores
    health_scores = await database.get_health_scores(7)
    health_map = {h["slug"]: h for h in health_scores}

    # Slugs whose balance could not be read, shown as "can't read balance".
    # Only a collector alert means that. Every other kind rides on a reading
    # that SUCCEEDED or is about something else: a payout question exists
    # because the balance was read and dropped, a flatline because it was read
    # and did not move, a notice is shown on the row as itself, a down
    # container has its own alert, and a worker alert names a worker, not a
    # service. Listing the exceptions let each new kind leak in as a failure.
    alert_slugs = {a["platform"] for a in _collector_alerts if a.get("kind", "collector") == "collector"}
    notice_map = {a["platform"]: a.get("error", "") for a in _collector_alerts if a.get("kind") == "notice"}

    # Config (decrypted) to detect collectors whose credentials aren't set yet.
    # A config-read failure must not blank the dashboard — degrade to "unknown".
    config: dict[str, str] = {}
    try:
        cfg = await database.get_config()
        if isinstance(cfg, dict):
            config = cfg
    except Exception as exc:
        logger.warning("Could not load config for collector-setup check: %s", exc)

    # Aggregate by slug: one row per service
    # "unknown" ranks LAST on purpose: best_status picks the lowest number, so a
    # service that is running on one worker and unknown on another reports
    # running -- a known fact beats a blind spot. It only wins when nothing else
    # is known, which is the honest answer at that point.
    # "stopped" is what _android_app_status emits; Docker's own word is "exited".
    # It MUST be listed: an unlisted status falls through to .get(cur, 9), and
    # with unknown ranked 5 a blind spot would have beaten a definite stopped --
    # the exact inverse of the rule below. (CodeRabbit, PR #252.)
    #
    # "unknown" ranks LAST on purpose: best_status picks the lowest number, so a
    # service running on one worker and unknown on another reports running -- a
    # known fact beats a blind spot. It only wins when nothing else is known.
    _STATUS_PRIORITY = {
        "running": 0,
        "restarting": 1,
        "exited": 2,
        "stopped": 2,
        "created": 3,
        "dead": 4,
        "unknown": 5,
    }
    slug_agg: dict[str, dict[str, Any]] = {}
    for s in statuses:
        slug = s["slug"]
        if slug not in slug_agg:
            slug_agg[slug] = {
                "instances": [],
                "total_cpu": 0.0,
                "total_mem": 0.0,
                "best_status": s.get("status", "unknown"),
                "image": s.get("image", ""),
            }
        agg = slug_agg[slug]
        agg["instances"].append(s)
        # Unknown instances are counted separately rather than summed as zero:
        # averaging a failed stats read into the total drags the figure toward
        # zero and makes a busy service look idle. `.get(key, 0)` does not help
        # here — the key EXISTS with value None, so the default never applies.
        cpu, mem = s.get("cpu_percent"), s.get("memory_mb")
        if cpu is None or mem is None:
            agg["unknown_stats"] = agg.get("unknown_stats", 0) + 1
        else:
            agg["total_cpu"] += float(cpu)
            agg["total_mem"] += float(mem)
            agg["measured"] = agg.get("measured", 0) + 1
        cur = s.get("status", "unknown")
        if _STATUS_PRIORITY.get(cur, 9) < _STATUS_PRIORITY.get(agg["best_status"], 9):
            agg["best_status"] = cur

    deployments = await database.get_deployments()
    missing_slugs: set[str] = set()
    if any(d.get("status") != "external" and d.get("slug") not in slug_agg for d in deployments):
        try:
            placement_specs = await database.list_deployment_placements()
        except Exception as exc:
            logger.warning("Could not load deployment placements for the dashboard: %s", exc)
        else:
            missing_slugs = placement.missing_deployments(deployments, placement_specs, workers, now=_now_utc())

    result = []
    # Custom definitions, read only when a custom container is on the fleet or
    # missing from it, so a dashboard without one asks the database nothing new.
    customs: dict[str, dict[str, Any]] = {}
    if any(custom_services.is_custom_slug(slug) for slug in (*slug_agg, *missing_slugs)):
        try:
            customs = {row["slug"]: row["definition"] for row in await database.list_custom_services()}
        except Exception as exc:
            logger.warning("Could not load custom services for the dashboard: %s", exc)
    # Deployment records read for the drift check, one per (slug, worker).
    specs: dict[tuple[str, int], dict[str, Any] | None] = {}
    drift_on = constants.drift_warnings_enabled()
    drift_ignored = _drift_ignored(config) if drift_on else {}
    for slug, agg in slug_agg.items():
        svc = catalog.get_service(slug)
        is_dead = _is_dead_service(slug)
        health = health_map.get(slug, {})
        custom_images = await database.get_custom_images(slug) if svc else {}

        # Build per-instance detail list (local first)
        instance_details = []
        for inst in agg["instances"]:
            detail = {
                "node": inst.get("_node", "unknown"),
                "worker_id": inst.get("_worker_id"),
                "status": inst.get("status", "unknown"),
                # None reaches the UI as null, which renders as an em dash. A
                # formatted "0.00" would be indistinguishable from a real idle
                # container.
                "cpu": None if inst.get("cpu_percent") is None else f"{float(inst['cpu_percent']):.2f}",
                "memory": None if inst.get("memory_mb") is None else f"{float(inst['memory_mb']):.1f} MB",
                "container_name": inst.get("name", ""),
                "has_docker": inst.get("_has_docker", False),
                # Whether its box takes start, stop, restart and logs: a Docker
                # worker with Docker, or a joined Desktop that reports a command URL.
                "can_command": inst.get("_can_command", False),
                # A joined Desktop that only reports, so the UI can say why its
                # buttons are off.
                "desktop_report_only": inst.get("_desktop_report_only", False),
                "is_android": inst.get("_is_android", False),
                # Started outside CashPilot: it has no CashPilot label, so the
                # container commands cannot target it and the UI must not offer
                # them.
                "unmanaged": inst.get("deployed_by") == "external",
                # Which copy on that worker; the UI labels copies 2+ as "#N".
                "instance": inst.get("instance") or 1,
                "custom_image": custom_images.get(inst.get("_worker_id")),
                # What a windowed health signal says is wrong with this copy.
                "hints": _windowed_hints.get((slug, inst.get("_worker_id"), int(inst.get("instance") or 1)), []),
                "fatal": inst.get("fatal"),
                "held": inst.get("held"),
                # Fence and runtime, for the badge on the row; external copies get none.
                "layers": None if inst.get("deployed_by") == "external" else inst.get("_layers"),
            }
            # A copy routed through a proxy from its deploy: the row shows
            # the exit IP and country it leaves from.
            if show_route and inst.get("route"):
                detail["route"] = inst["route"]
            # Only containers CashPilot made (constants.CASHPILOT_DEPLOYED): a
            # container the user runs by hand is theirs to shape, even when it
            # carries CashPilot's labels or a catalog image.
            if (
                drift_on
                and not is_dead
                and isinstance(inst.get("shape"), dict)
                and inst.get("deployed_by") in constants.CASHPILOT_DEPLOYED
                and drift_ignored.get(f"{slug}|{inst.get('_worker_id')}") != drift.catalog_fingerprint(svc)
            ):
                drift_found, has_record, move = await _instance_drift(
                    svc, slug, inst, custom_images.get(inst.get("_worker_id")), specs
                )
                if drift_found:
                    detail["drift"] = drift_found
                    detail["drift_has_record"] = has_record
                    if move:
                        detail["drift_move"] = move
            if inst.get("_is_android"):
                detail["net_tx_24h"] = inst.get("_net_tx_24h", 0)
                detail["net_rx_24h"] = inst.get("_net_rx_24h", 0)
            instance_details.append(detail)
        # Sort: local first, then alphabetically by node name
        instance_details.sort(key=lambda x: (0 if x["node"] == "local" else 1, x["node"]))

        entry = {
            "slug": slug,
            "name": svc["name"] if svc else slug,
            "container_status": agg["best_status"],
            # True only when EVERY instance was started outside CashPilot. With
            # a mix, the managed one can still be controlled, so the row keeps
            # its buttons and the per-instance flag marks the odd one out.
            "unmanaged": bool(agg["instances"]) and all(i.get("deployed_by") == "external" for i in agg["instances"]),
            # None, not 0.0, when CashPilot has never read this service.
            #
            # A missing earnings row means "no reading", and rendering it as
            # $0.00 told the user a service was running and earning nothing —
            # when the truth was that nothing had ever looked. Neither
            # suppressor fires in that state: collector_disconnected needs an
            # alert (none was raised, because no collector ran) and
            # collector_needs_setup only checks whether config keys are filled.
            # The flatline detector cannot catch it either: it skips rows whose
            # max balance is 0.
            #
            # This is the same defect filed three times by the audit
            # (CashPilot-vp6, -ikh, -7qk) from three different areas.
            "balance": balance_map.get(slug),
            "balance_known": slug in balance_map,
            "currency": currency_map.get(slug, "USD"),
            # None when NOTHING could be measured. A row whose every instance
            # failed its stats read must not show 0.00 — that is the same
            # fabricated idle as the per-instance case. When some instances were
            # readable the total is real, and stats_unknown says how many were
            # left out of it.
            "cpu": f"{agg['total_cpu']:.2f}" if agg.get("measured") else None,
            "memory": f"{agg['total_mem']:.1f} MB" if agg.get("measured") else None,
            "stats_unknown": agg.get("unknown_stats", 0),
            "image": agg["image"],
            # The container's label, else the catalog's: a container created
            # without the label (an older worker, an external one) still sorts.
            "category": agg["instances"][0].get("category") or ((svc or {}).get("category") or ""),
            "health_score": health.get("score"),
            "uptime_pct": health.get("uptime_pct"),
            "restarts_7d": health.get("restarts", 0),
            "crashes_7d": health.get("crashes", 0),
            # "unstable" flags a service that has crashed repeatedly in the health window
            # so the dashboard can surface it at a glance (not just via the score number).
            "unstable": health.get("crashes", 0) >= 3,
            "instances": len(agg["instances"]),
            "instance_details": instance_details,
            "discontinued": is_dead,
            "collector_disconnected": False if is_dead else (slug in alert_slugs and slug not in account_disabled),
            "collector_needs_setup": False
            if is_dead
            else (slug not in alert_slugs and _collector_needs_setup(slug, config)),
            # The provider turned the account off: one cause for every box and
            # for the missing balance, shown as itself (_account_disabled_check).
            "account_disabled": False if is_dead else (slug in account_disabled),
            "collector_notice": "" if is_dead else notice_map.get(slug, ""),
            # True when the running container's image no longer matches the catalog
            # (provider migrated / re-pinned) — the dashboard prompts a re-deploy so a
            # retired image doesn't keep looking healthy while it silently stops earning.
            "image_outdated": False,
        }
        _apply_service_meta(entry, svc, in_use)
        if svc and not is_dead:
            # Each instance against the image it was deployed from: the catalog's,
            # or the one the operator chose for that worker, which is not drift.
            catalog_image = (svc.get("docker") or {}).get("image", "")
            entry["image_outdated"] = any(
                _image_outdated(inst.get("image", ""), custom_images.get(inst.get("_worker_id")) or catalog_image)
                for inst in agg["instances"]
            )
        elif slug in customs:
            # The user's own service: named and categorised from its definition
            # (the container's category label is the worker's default), no
            # collector, and outdated when the definition's image was edited.
            definition = customs[slug]
            entry["name"] = definition.get("name") or slug
            entry["category"] = "custom"
            entry["custom"] = True
            entry["image_outdated"] = any(
                _custom_image_outdated(inst.get("image", ""), definition.get("image", "")) for inst in agg["instances"]
            )
        result.append(entry)

    # Include external services (no Docker container, e.g. Grass, Bytelixir)
    # and managed deployments confirmed absent from a complete fleet inventory.
    seen_slugs = {r["slug"] for r in result}
    for d in deployments:
        slug = d["slug"]
        if slug in seen_slugs:
            continue
        is_external = d.get("status") == "external"
        if not is_external and slug not in missing_slugs:
            continue
        svc = catalog.get_service(slug)
        is_dead = _is_dead_service(slug)
        health = health_map.get(slug, {})
        entry = {
            "slug": slug,
            "name": svc["name"] if svc else slug,
            "container_status": "external" if is_external else "missing",
            # None, not 0.0, when CashPilot has never read this service.
            #
            # A missing earnings row means "no reading", and rendering it as
            # $0.00 told the user a service was running and earning nothing —
            # when the truth was that nothing had ever looked. Neither
            # suppressor fires in that state: collector_disconnected needs an
            # alert (none was raised, because no collector ran) and
            # collector_needs_setup only checks whether config keys are filled.
            # The flatline detector cannot catch it either: it skips rows whose
            # max balance is 0.
            #
            # This is the same defect filed three times by the audit
            # (CashPilot-vp6, -ikh, -7qk) from three different areas.
            "balance": balance_map.get(slug),
            "balance_known": slug in balance_map,
            "currency": currency_map.get(slug, "USD"),
            "cpu": "" if is_external else None,
            "memory": "" if is_external else None,
            "image": "" if is_external else ((svc.get("docker") or {}).get("image", "") if svc else ""),
            "category": svc.get("category", "") if svc else "",
            "health_score": None if is_external else health.get("score"),
            "uptime_pct": None if is_external else health.get("uptime_pct"),
            "restarts_7d": 0 if is_external else health.get("restarts", 0),
            "crashes_7d": 0 if is_external else health.get("crashes", 0),
            "unstable": False if is_external else health.get("crashes", 0) >= 3,
            "instances": 0,
            "instance_details": [],
            "discontinued": is_dead,
            "collector_disconnected": False if is_dead else (slug in alert_slugs and slug not in account_disabled),
            "collector_needs_setup": False
            if is_dead
            else (slug not in alert_slugs and _collector_needs_setup(slug, config)),
            # The provider turned the account off: one cause for every box and
            # for the missing balance, shown as itself (_account_disabled_check).
            "account_disabled": False if is_dead else (slug in account_disabled),
            "collector_notice": "" if is_dead else notice_map.get(slug, ""),
        }
        _apply_service_meta(entry, svc, in_use)
        if not is_external and not svc and slug in customs:
            definition = customs[slug]
            entry["name"] = definition.get("name") or slug
            entry["category"] = "custom"
            entry["custom"] = True
            entry["image"] = definition.get("image", "")
        result.append(entry)

    # Discontinued services whose main container was already removed while a
    # proxied copy (or legacy per-service tunnel) is still reported by an online
    # worker keep a row so the dashboard's Discontinued card and Remove button
    # stay visible without changing running counts, totals, or alerts.
    seen_slugs = {r["slug"] for r in result}
    proxied_dead_slugs: set[str] = set()
    for w in workers:
        if w.get("status") != "online":
            continue
        info = placement.system_info(w)
        raw_proxied = info.get("proxied")
        if not isinstance(raw_proxied, list):
            continue
        for entry_p in raw_proxied:
            if not isinstance(entry_p, dict):
                continue
            p_slug = egress.container_slug(entry_p)
            if not p_slug or p_slug in seen_slugs or not _is_dead_service(p_slug):
                continue
            st = str(entry_p.get("status") or "").lower()
            tunnel_left = (
                entry_p.get("tunnel_shared") is False
                and bool(entry_p.get("tunnel_status"))
                and str(entry_p.get("tunnel_status")).lower() != "missing"
            )
            if st != "missing" or tunnel_left:
                proxied_dead_slugs.add(p_slug)
    for slug in sorted(proxied_dead_slugs):
        svc = catalog.get_service(slug)
        health = health_map.get(slug, {})
        entry = {
            "slug": slug,
            "name": svc["name"] if svc else slug,
            "container_status": "stopped",
            "balance": balance_map.get(slug),
            "balance_known": slug in balance_map,
            "currency": currency_map.get(slug, "USD"),
            "cpu": None,
            "memory": None,
            "image": (svc.get("docker") or {}).get("image", "") if svc else "",
            "category": svc.get("category", "") if svc else "",
            "health_score": health.get("score"),
            "uptime_pct": health.get("uptime_pct"),
            "restarts_7d": health.get("restarts", 0),
            "crashes_7d": health.get("crashes", 0),
            "unstable": health.get("crashes", 0) >= 3,
            "instances": 0,
            "instance_details": [],
            "discontinued": True,
            "collector_disconnected": False,
            "collector_needs_setup": False,
            "account_disabled": False,
            "collector_notice": "",
        }
        _apply_service_meta(entry, svc, in_use)
        result.append(entry)

    return result


@app.get("/api/services/available")
async def api_services_available(request: Request) -> list[dict[str, Any]]:
    """Return available services from catalog, enriched with deployment status."""
    _require_auth_api(request)
    services = catalog.get_services()
    # Imported here rather than at module scope: app.collectors pulls in every
    # collector module.
    from app.collectors import COLLECTOR_MAP as collector_map

    # Check worker containers before reading deployments so a tracking deployment
    # saved concurrently with a container-omitting heartbeat is never missed.
    workers = await database.list_workers()
    worker_containers = await _get_all_worker_containers(workers)
    worker_slugs: set[str] = set()
    worker_node_counts: dict[str, set[str]] = {}
    for c in worker_containers:
        slug = c.get("slug", "")
        if slug:
            worker_slugs.add(slug)
            node = c.get("_node", "unknown")
            if slug not in worker_node_counts:
                worker_node_counts[slug] = set()
            worker_node_counts[slug].add(node)

    recorded_routes = await _recorded_routes()
    worker_specs = await database.list_worker_specs()
    deployments = await database.get_deployments()
    deployed_slugs = {d["slug"] for d in deployments}
    in_use = await _eligibility(deployments, worker_containers, workers=workers)
    locale = i18n.current()
    available = []
    for svc in services:
        if svc.get("status") in _UNDEPLOYABLE_STATUSES:
            continue  # Known non-functional — hide completely
        # The page's language, before the grade below copies the cons.
        svc = catalog.localized_service(svc, locale)
        docker_conf = svc.get("docker", {})
        has_image = bool(docker_conf and docker_conf.get("image"))
        slug = svc.get("slug", "")
        svc["deployed"] = slug in deployed_slugs or slug in worker_slugs
        # Account links (dashboard, daily reward, device link, support) show only
        # from here on: before it, a referral provider's card offers only its
        # referral link (accountLink() in app.js). Same rule as the reminders.
        svc["in_use"] = in_use.state(slug)
        svc["manual_only"] = not has_image
        svc["third_party_image"] = catalog.is_third_party_image(svc)
        svc["requires_third_party_secret_ack"] = catalog.requires_third_party_secret_ack(svc)
        svc["node_count"] = len(worker_node_counts.get(slug, set()))
        # The setup wizard reads this endpoint, and it needs to know whether
        # earnings tracking takes a SECOND set of credentials — the service
        # detail view already says so, and the wizard is the screen a new user
        # actually sees (CashPilot-p6s).
        svc["has_collector"] = slug in collector_map
        # The grade and its top cons, computed from the published criteria.
        svc["rating_result"] = ratings.for_service(svc)
        # The wizard's Route box, as on the detail page (api_get_service).
        svc["route_refusal"] = proxies.refusal(svc, routed=True)
        svc["route_needs"] = proxies.acknowledgements(svc)
        svc["route_udp"] = proxies._udp(docker_conf or {})
        svc["routes"] = recorded_routes.get(slug, {})
        svc["route_acks_missing"] = _route_acks_missing(svc, slug, worker_specs)
        available.append(svc)
    return available


@app.get("/api/services/{slug}")
async def api_get_service(request: Request, slug: str) -> dict[str, Any]:
    user = _require_auth_api(request)
    svc = catalog.get_service(slug) or await _custom_service(slug, reveal=False)
    if not svc:
        raise HTTPException(status_code=404, detail=t("api.service_not_found", slug=slug))
    if svc.get("custom") and not auth.require_role(user, "owner"):
        # Plain-text variables and the command are the owner's, as /api/config is.
        svc = custom_services.redacted(svc)
    svc = catalog.localized_service(svc, i18n.current())

    # Enrich with deployment status (same logic as /api/services/available):
    # read workers and containers before deployments so a tracking deployment
    # saved concurrently with a container-omitting heartbeat is never missed.
    workers = await database.list_workers()
    worker_containers = await _get_all_worker_containers(workers)
    worker_slugs = {c["slug"] for c in worker_containers if c.get("slug")}
    worker_nodes: set[str] = set()
    for c in worker_containers:
        if c.get("slug") == slug:
            worker_nodes.add(c.get("_node", "unknown"))

    deployments = await database.get_deployments()
    deployed_slugs = {d["slug"] for d in deployments}

    svc["deployed"] = slug in deployed_slugs or slug in worker_slugs
    svc["in_use"] = (await _eligibility(deployments, worker_containers, workers=workers)).state(slug)
    svc["third_party_image"] = catalog.is_third_party_image(svc)
    svc["requires_third_party_secret_ack"] = catalog.requires_third_party_secret_ack(svc)
    svc["node_count"] = len(worker_nodes)

    # Flag whether earnings tracking uses separate credentials (entered in
    # Settings → Collectors), so the deploy UI can tell users the container
    # credentials alone won't populate the in-dashboard balance.
    from app.collectors import COLLECTOR_MAP

    svc["has_collector"] = slug in COLLECTOR_MAP
    # The deploy form's Instances box: its ceiling, and why it is 1 when it is.
    svc["max_instances"], svc["max_instances_reason"] = scaling_limit(svc)
    # Its copies each mount their own volume, which only a copy_volumes worker takes.
    svc["copies_need_volumes"] = catalog.volume_per_copy(svc)
    # Worker id -> the image chosen instead of the catalog's, for the deploy
    # form's Image box and the custom-image badge. Absent workers use the catalog.
    svc["custom_images"] = {str(wid): image for wid, image in (await database.get_custom_images(slug)).items()}
    # Only catalog services are graded; a service a user added is not reviewed.
    svc["rating_result"] = ratings.for_service(None if svc.get("custom") else svc)
    # The deploy form's Route box: why it must stay direct, and the worker id ->
    # proxy id of each box where it is recorded as routed.
    svc["route_refusal"] = proxies.refusal(svc, routed=True)
    # What the Route box asks the owner to acknowledge (proxies.ACK_KEYS), and
    # whether a SOCKS5 or HTTP proxy cannot carry it (UDP).
    svc["route_needs"] = proxies.acknowledgements(svc)
    svc["route_udp"] = proxies._udp(svc.get("docker") or {})
    svc["routes"] = (await _recorded_routes(slug)).get(slug, {})
    svc["route_acks_missing"] = _route_acks_missing(svc, slug, await database.list_worker_specs(slug))
    return svc


def _route_acks_missing(svc: dict[str, Any], slug: str, rows: list[dict[str, Any]]) -> dict[str, list[str]]:
    """Worker id -> the ticks its recorded route of ``slug`` lacks (one recorded
    before its service needed them): the Route box asks for them under "Keep" too,
    and frees that box to send them. ``rows`` are list_worker_specs rows."""
    return {
        str(row["worker_id"]): missing
        for row in rows
        if row["slug"] == slug
        and proxies.route_of(row["spec"]) is not None
        and (
            missing := proxies.missing_acknowledgements(
                svc, ((row["spec"] or {}).get("route") or {}).get("acknowledged")
            )
        )
    }


async def _recorded_routes(slug: str | None = None) -> dict[str, dict[str, int]]:
    """slug -> worker id -> proxy id, from the deploy records.

    The record, not the heartbeat: a deploy that sends no route keeps the
    recorded one (api_deploy), so this is what the Route box's default does.
    """
    found: dict[str, dict[str, int]] = {}
    for row in await database.list_worker_specs(slug):
        if (proxy_id := proxies.route_of(row["spec"])) is not None:
            found.setdefault(row["slug"], {})[str(row["worker_id"])] = proxy_id
    return found


# ---------------------------------------------------------------------------
# API: Custom services (app/custom_services.py)
# ---------------------------------------------------------------------------


async def _custom_service(slug: str, *, reveal: bool) -> dict[str, Any] | None:
    """The catalog-shaped dict of a custom service, or None.

    ``reveal=True`` carries decrypted env values and is for api_deploy only;
    nothing built with it may reach a response.
    """
    if not custom_services.is_custom_slug(slug):
        return None
    definition = await database.get_custom_service(slug)
    if definition is None:
        return None
    return custom_services.as_service(slug, definition, reveal=reveal)


class CustomServiceBody(BaseModel):
    name: str
    image: str
    env: list[dict[str, Any]] = []
    command: str = ""
    data_path: str = ""
    mem_limit: str = ""


async def _custom_deployed_on(slug: str) -> list[str]:
    """Where a custom service still runs or is recorded: box names, or ids."""
    workers = await database.list_workers()
    names = {r["name"] for r in placement.runs_on(workers).get(slug, [])}
    by_id = {w.get("id"): str(w.get("name") or w.get("id")) for w in workers}
    for row in await database.list_deployment_placements():
        if row["slug"] == slug:
            names.add(by_id.get(row["worker_id"], f"worker {row['worker_id']}"))
    if not names and await database.get_deployment(slug) is not None:
        names.add("a box CashPilotClub has a record for")
    return sorted(names)


@app.get("/api/custom-services")
async def api_list_custom_services(request: Request) -> list[dict[str, Any]]:
    """Every custom service, secrets masked.

    Non-secret values and the command are the owner's alone, as /api/config is:
    a viewer or a writer gets the variable names only, and the read-only token
    (_require_auth_api refuses it) gets nothing.
    """
    user = _require_auth_api(request)
    owner = auth.require_role(user, "owner")
    out = []
    for row in await database.list_custom_services():
        svc = custom_services.as_service(row["slug"], row["definition"], reveal=False)
        out.append(svc if owner else custom_services.redacted(svc))
    return out


@app.post("/api/custom-services")
async def api_create_custom_service(
    request: Request, body: CustomServiceBody, _auth: dict[str, Any] = Depends(_require_owner)
) -> dict[str, Any]:
    try:
        definition, warnings = custom_services.validate(body.model_dump())
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from None
    slug = custom_services.make_slug(definition["name"], await database.custom_service_slugs())
    await database.save_custom_service(slug, definition)
    logger.info("Custom service %s added from %s", slug, definition["image"])
    return {"slug": slug, "warnings": warnings}


@app.put("/api/custom-services/{slug}")
async def api_update_custom_service(
    request: Request, slug: str, body: CustomServiceBody, _auth: dict[str, Any] = Depends(_require_owner)
) -> dict[str, Any]:
    previous = await database.get_custom_service(slug) if custom_services.is_custom_slug(slug) else None
    if previous is None:
        raise HTTPException(status_code=404, detail=t("api.custom_service_not_found", slug=slug))
    try:
        definition, warnings = custom_services.validate(body.model_dump(), previous)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from None
    if definition["data_path"]:
        # A data path allows one copy per box (scaling_limit), and a redeploy
        # reuses each box's recorded copy count, so saving it while a box runs
        # several would leave every redeploy refused.
        for row in await database.list_deployment_placements():
            if row["slug"] != slug:
                continue
            recorded = await database.get_deployment_spec(slug, worker_id=row["worker_id"])
            if int((recorded or {}).get("instances") or 1) > 1:
                raise HTTPException(
                    status_code=409,
                    detail=(t("api.runs_several_copies_box_service", name=definition["name"])),
                )
    await database.save_custom_service(slug, definition)
    logger.info("Custom service %s updated (image %s)", slug, definition["image"])
    # A running container keeps the old definition until it is redeployed.
    return {"warnings": warnings, "deployed": bool(await _custom_deployed_on(slug))}


@app.delete("/api/custom-services/{slug}")
async def api_delete_custom_service(
    request: Request, slug: str, _auth: dict[str, Any] = Depends(_require_owner)
) -> dict[str, str]:
    """Delete a definition, refused while any box runs or records it, or a deploy of it is in flight."""
    # Before any await, so no deploy can start between this check and the delete.
    if _custom_deploying.get(slug):
        raise HTTPException(status_code=409, detail=t("api.being_deployed_right_now_try", slug=slug))
    _custom_deleting[slug] += 1
    try:
        if not custom_services.is_custom_slug(slug) or await database.get_custom_service(slug) is None:
            raise HTTPException(status_code=404, detail=t("api.custom_service_not_found", slug=slug))
        where = await _custom_deployed_on(slug)
        if where:
            raise HTTPException(
                status_code=409,
                detail=t("api.still_deployed_remove_every_box", slug=slug, where=", ".join(where)),
            )
        await database.delete_custom_service(slug)
    finally:
        _custom_deleting[slug] -= 1
        if not _custom_deleting[slug]:
            del _custom_deleting[slug]
    logger.info("Custom service %s deleted", slug)
    return {"status": "deleted"}


# ---------------------------------------------------------------------------
# API: Container management
# ---------------------------------------------------------------------------


@app.get("/api/status")
async def api_status(request: Request) -> list[dict[str, Any]]:
    """Return container statuses from all workers."""
    _require_auth_api(request)
    return await _get_all_worker_containers()


class WalletSeedChoice(BaseModel):
    """The deploy form's wallet choice for a service that keeps its seed in a file (app/wallet_seed.py).

    generate: a new wallet, made on the worker and shown once; import: this
    phrase. Neither is stored here: the phrase goes to the worker that runs the
    node, into the node's own volume.
    """

    mode: Literal["generate", "import"]
    phrase: str | None = None


class DeployRequest(BaseModel):
    env: dict[str, str] = {}
    # Ask the dashboard to show the current targets. Only their IDs authorize a replacement.
    replace_existing: StrictBool = False
    expected_containers: dict[str, str] | None = None
    hostname: str | None = None
    # How many copies of the service this worker runs. None (left out) keeps
    # the number this worker's deployment already has, 1 for a new one.
    instances: int | None = None
    # The image to run instead of the catalog's. None (the field left out) keeps
    # whatever this worker's deployment already uses, so a redeploy from a form
    # that never showed the box cannot drop a choice. "" goes back to the
    # catalog image; anything else must be a plain image reference.
    image: str | None = None
    # Give a deployment that still runs under the old shared device name
    # ("cashpilot-cashpilot") the name of its own box. Off unless asked: a new
    # name is a new device to the provider, so the operator confirms it first
    # (POST /api/deploy/{slug}/device-names lists what would change).
    rename_devices: bool = False
    # The owner's password, re-entered for this one deploy. Asked for only when
    # the image is not the catalog's on a service that keeps a wallet or node
    # identity (app/step_up.py); never stored, never sent to a worker.
    step_up_password: str | None = None
    # Where the service runs from on this worker: the id of one of the owner's
    # proxies, or 0 for the worker's own IP. None (left out) keeps what this
    # worker's deployment already has, the worker's own IP for a new one, so a
    # redeploy from a form or a script that never showed the choice cannot move
    # a routed service onto the box's own IP (docs/proxies.md).
    route: int | None = None
    # What the owner acknowledged lowers the routed service's isolation
    # (proxies.ACK_KEYS). None keeps what its route record says.
    route_acknowledged: list[str] | None = None
    # The owner saw that a device id in this deploy already runs on another
    # box and deploys anyway (see _refuse_shared_device_ids).
    allow_shared_identity: bool = False
    # A service whose catalog keeps its wallet seed in a file: a new wallet or
    # the owner's own. Left out, a deployment keeps the wallet its node has.
    wallet_seed: WalletSeedChoice | None = None


# repository[:tag][@sha256:digest]; see custom_services.IMAGE_REF.
_IMAGE_REF = custom_services.IMAGE_REF


def _custom_image(requested: str | None, recorded: dict[str, Any] | None) -> str:
    """The image this deploy uses instead of the catalog's, or "" for the catalog's.

    An image the operator typed wins; a box left out of the request keeps the
    one this worker's record already has. A typed value that is not an image
    reference is refused before any worker is contacted.
    """
    if requested is None:
        kept = (recorded or {}).get("custom_image")
        return kept if isinstance(kept, str) else ""
    image = requested.strip()
    if image and (len(image) > custom_services.IMAGE_MAX_LEN or not _IMAGE_REF.fullmatch(image)):
        raise HTTPException(status_code=400, detail=t("api.image_not_valid_image_reference"))
    return image


def _instance_param(instance: int) -> int:
    if not 1 <= instance <= MAX_INSTANCES:
        raise HTTPException(status_code=400, detail=t("api.instance_must_between_1", max_instances=MAX_INSTANCES))
    return instance


def scaling_limit(svc: dict[str, Any]) -> tuple[int, str]:
    """How many copies of ``svc`` one worker may run, and why not more.

    One per worker where the provider allows one device per IP (a second copy
    behind the same address earns nothing), where the service has host
    volumes or published ports (copies would share the directories and fight
    over the ports), where it reads a USB receiver (``serial_devices``), and
    where a typed device id (``device_link``) names the
    device, since every copy would carry the same one. Otherwise the ceiling is MAX_INSTANCES. The reason is ""
    when more than one is allowed. The deploy form shows the same answer.
    """
    docker_conf = svc.get("docker") or {}
    name = svc.get("name") or svc.get("slug") or "This service"
    if egress.devices_per_ip_limit(svc) == 1:
        return 1, t("api.allows_one_device_per_ip", name=name)
    if gpu.spec_of(svc):
        return 1, t("api.uses_machine_s_gpu_which", name=name)
    if docker_conf.get("serial_devices") is True:
        # One receiver: two copies would split its byte stream between them.
        return 1, t("api.reads_machine_s_receiver_which", name=name)
    # docker.volume_per_copy gives each copy its own named volume, so the
    # copies share nothing (catalog.copy_volume_name).
    if docker_conf.get("volumes") and not catalog.volume_per_copy(svc):
        return 1, t("api.keeps_data_volume_host_directory", name=name)
    if docker_conf.get("ports"):
        return 1, t("api.publishes_port_host_which_two", name=name)
    if reason := orchestrator.device_link_limit_reason(svc):
        return 1, reason
    return MAX_INSTANCES, ""


#: What a device name CashPilot builds itself may hold. The name reaches a
#: provider's command line (IPRoyal's -device-name and -device-id, Honeygain's
#: -device, Traffmonetizer's --device-name, ProxyBase's argument), where the
#: worker splits a command string on whitespace.
_DEVICE_NAME_UNSAFE = re.compile(r"[^a-z0-9-]+")


def device_name_suffix(client_id: str) -> str:
    """The part of a device name that tells this worker's boxes from every other's.

    Eight hex characters of a hash of the worker's ``client_id``: the id the UI
    keys the worker on, which survives a rename, a recreate of the worker
    container and a rebuilt UI database. The worker's name is not used: the
    shipped defaults (local, server-b, unraid) are the same on every install,
    and the worker chooses it freely. Hashing also means nothing the worker
    sends ever reaches a provider's command line.
    """
    return hashlib.sha256(f"cashpilot-device-name:{client_id}".encode()).hexdigest()[:8]


def _device_hostname(worker: dict[str, Any] | None, worker_id: int) -> str:
    """What ``{hostname}`` becomes on this worker when the deploy names no host.

    ``CASHPILOT_HOSTNAME_PREFIX`` plus the worker's own suffix, so two boxes
    never register one device name. Only ``[a-z0-9-]``, the prefix included.
    """
    prefix = _DEVICE_NAME_UNSAFE.sub("-", HOSTNAME_PREFIX.lower()).strip("-")[:32].strip("-") or "cashpilot"
    identity = str((worker or {}).get("client_id") or f"worker-id:{worker_id}")
    return f"{prefix}-{device_name_suffix(identity)}"


async def _device_names(
    slug: str,
    docker_conf: dict[str, Any],
    body: DeployRequest,
    worker_id: int,
    recorded: dict[str, Any] | None,
) -> tuple[str, list[dict[str, str]]]:
    """What ``{hostname}`` becomes for this deploy, and the device names it would rename.

    Before this, every deploy from the dashboard filled ``{hostname}`` with the
    bare prefix, so every box registered as "cashpilot-cashpilot" and the
    providers that count devices by name saw one device. A new deployment now
    gets its worker's own name (:func:`_device_hostname`). A running one keeps
    the name it has: a new name is a new device to the provider, so it changes
    only when the deploy says ``rename_devices``. The list is what would change,
    one entry per variable (key, label, old, new), and only for a name CashPilot
    filled in itself: a name the operator typed, now or before, is never offered.
    """
    if body.hostname:
        return body.hostname, []
    worker = await database.get_worker(worker_id)
    own = _device_hostname(worker, worker_id)
    # Never a secret: its value must not reach the list this returns.
    templated = [
        var
        for var in docker_conf.get("env", [])
        if "{hostname}" in str(var.get("default", "")) and not var.get("secret")
    ]
    if not templated:
        return own, []
    # No record, but the worker runs it: made before records were kept, or by
    # hand. It most likely carries the old shared name, so that is its "old".
    running_unrecorded = recorded is None and any(
        isinstance(c, dict) and c.get("slug") == slug for c in _safe_json((worker or {}).get("containers"), [])
    )
    recorded_env = (recorded or {}).get("env") if recorded is not None else None
    renames: list[dict[str, str]] = []
    for var in templated:
        key, template = var["key"], str(var.get("default", ""))
        posted = str((body.env or {}).get(key, "")).strip()
        if posted and posted != template:
            continue
        legacy = template.replace("{hostname}", HOSTNAME_PREFIX)
        if isinstance(recorded_env, dict):
            old = recorded_env.get(key)
            # The old shared name, or the literal template an older form sent.
            if old not in (legacy, template):
                continue
        elif running_unrecorded:
            old = legacy
        else:
            continue
        new = template.replace("{hostname}", own)
        if old != new:
            renames.append({"key": key, "label": str(var.get("label") or key), "old": str(old), "new": new})
    return own, renames


def _missing_required(
    docker_conf: dict[str, Any], posted_env: dict[str, Any] | None, recorded_env: dict[str, Any]
) -> list[str]:
    """The labels of required values a deploy with ``posted_env`` would still lack.

    A value counts when it is posted, the catalog default, or recorded for the
    deployment on this worker. A blank posted box is not a value.
    """
    env = {var["key"]: str(var.get("default", "")) for var in docker_conf.get("env", [])}
    env.update({key: str(value).strip() for key, value in (posted_env or {}).items() if str(value).strip()})
    return [
        var.get("label", var["key"])
        for var in docker_conf.get("env", [])
        if var.get("required")
        and not env.get(var["key"], "").strip()
        and not str(recorded_env.get(var["key"], "")).strip()
    ]


def _instance_spec(spec: dict[str, Any], instance: int, docker_conf: dict[str, Any]) -> dict[str, Any]:
    """The spec of copy ``instance``: the first copy's, under its own names.

    The env values the catalog derives from {hostname} are device names the
    provider counts by, so each copy gets its own (cashpilot-box-2), and so are
    the ids it marks ``per_device``: each copy gets its own, derived from the
    original and the copy number as CashPilot Desktop does. Nothing else
    differs: same image, credentials, capabilities and limits. Raises
    ValueError when a device id cannot be derived: the copy is refused.
    """
    named = {var["key"] for var in docker_conf.get("env", []) if "{hostname}" in str(var.get("default", ""))}
    env = {
        key: (f"{value}-{instance}" if key in named and value else value)
        for key, value in (spec.get("env") or {}).items()
    }
    rename = proxies.device_id_renamer(env, docker_conf, str(instance))
    env = {key: rename(value) for key, value in env.items()}
    copy = {**spec, "env": env, "instance": instance, "moved_mounts": []}
    if catalog.volume_per_copy({"docker": docker_conf}):
        # Each copy keeps its own state: copy N mounts <volume>-N, the same
        # name on every redeploy, so its device id survives recreates. Named
        # from the catalogue, never from ``spec``, which may be copy N's record.
        copy["volumes"] = catalog.per_copy_volumes(docker_conf, instance)
    copy["hostname"] = f"{spec['hostname']}-{instance}" if spec.get("hostname") else None
    # A command that carries a device name (Traffmonetizer's --device-name) is
    # filled again from this copy's env, or every copy registers as the first.
    if spec.get("command") and docker_conf.get("command"):
        copy["command"] = orchestrator.filled_catalog_command(docker_conf["command"], env)
    elif spec.get("command"):
        copy["command"] = rename(spec["command"])
    return copy


@app.post("/api/deploy/{slug}")
async def api_deploy(
    request: Request,
    slug: str,
    body: DeployRequest,
    worker_id: int | None = None,
    _auth: dict[str, Any] = Depends(_require_owner),
) -> dict[str, Any]:
    """Validate the effective service configuration and deploy it to the selected worker."""
    if not custom_services.is_custom_slug(slug):
        return await _deploy(slug, body, worker_id, request=request)
    # A custom deploy holds its slug until it is recorded, so a delete cannot
    # remove the definition while the worker is still pulling and starting it,
    # which would leave a container running that no definition describes.
    # Checked and taken with no await in between: one event loop, one UI process.
    if slug in _custom_deleting:
        raise HTTPException(status_code=409, detail=t("api.being_deleted", slug=slug))
    _custom_deploying[slug] += 1
    try:
        return await _deploy(slug, body, worker_id, request=request)
    finally:
        _custom_deploying[slug] -= 1
        if not _custom_deploying[slug]:
            del _custom_deploying[slug]


#: Custom slugs with deploys in flight, and with deletes in flight (how many of each).
#: See api_deploy and api_delete_custom_service.
_custom_deploying: collections.Counter[str] = collections.Counter()
_custom_deleting: collections.Counter[str] = collections.Counter()


async def _deploy(
    slug: str,
    body: DeployRequest,
    worker_id: int | None,
    request: Request | None = None,
    restore: dict[str, Any] | None = None,
    confirm_proxied: bool = False,
    settle_seconds: int = 0,
    expect_image: str = "",
    checked_svc: dict[str, Any] | None = None,
) -> dict[str, Any]:
    # ``checked_svc``: the definition the caller already checked
    # (_image_update_deploy): the catalog's, or a custom service's revealed one,
    # so the deploy builds from that one and not from one read later.
    # ``settle_seconds``: an image update (app/image_updates.py); each copy must
    # stay healthy that long on its worker, or the worker undoes it.
    # ``expect_image``: the build its check found, the only one it may install.
    # dict[str, Any], not dict[str, str]: kept_from_previous_deployment is a
    # list, and FastAPI validates the response against this annotation AFTER
    # the deploy has run and persisted — a stricter type turns the successful
    # deployments that had something to report into 500s.
    svc = checked_svc or catalog.get_service(slug) or await _custom_service(slug, reveal=True)
    if not svc:
        raise HTTPException(status_code=404, detail=t("api.service_not_found", slug=slug))
    # A custom service is deployed from its stored definition and nothing else:
    # the image and the variables are edited there, so a deploy that tries to
    # change them is refused rather than silently ignored.
    is_custom = bool(svc.get("custom"))
    if is_custom:
        if (body.image or "").strip():
            raise HTTPException(status_code=400, detail=t("api.change_image_editing_custom_service"))
        if any(str(v).strip() for v in (body.env or {}).values()):
            raise HTTPException(status_code=400, detail=t("api.edit_custom_service_change_variables"))
    status = svc.get("status")
    if status in _UNDEPLOYABLE_STATUSES:
        # 410 for a service that is permanently gone, 409 for one that is merely
        # broken right now and may come back. Both are hidden from the catalog
        # listing, so reaching here means a direct link, a stale page or an API client.
        raise HTTPException(
            status_code=409 if status == "broken" else 410,
            detail=t("api.service_no_longer_available_deployment", slug=slug, status=status),
        )

    worker_id = await _resolve_worker_id(worker_id)
    docker_conf = svc.get("docker", {})
    image = docker_conf.get("image")
    if not image:
        raise HTTPException(status_code=400, detail=t("api.service_has_no_docker_image", slug=slug))

    # Build full env: YAML defaults + user overrides + {hostname} substitution.
    #
    # The substitution runs LAST, over the merged result, because it used to run
    # only over the defaults — and the setup wizard prefills each input with the
    # raw default, so the browser posts "cashpilot-{hostname}" back as a USER
    # value. A user value wins over the default, so the placeholder was never
    # substituted and the literal string shipped as the device name. Providers
    # count devices by that name, so every host deployed through the wizard
    # registered under one identical name.
    #
    # Applying it to overrides too is also the right reading of a value someone
    # typed by hand: nobody means the eight characters "{hostname}".
    #
    # Which name {hostname} becomes is decided per worker: see _device_names.
    # THIS worker's record: another machine's carries another machine's env.
    recorded = await database.get_deployment_spec(slug, worker_id=worker_id)
    hn, device_renames = await _device_names(slug, docker_conf, body, worker_id, recorded)
    env: dict[str, str] = {}
    for var in docker_conf.get("env", []):
        env[var["key"]] = str(var.get("default", ""))
    # A box left blank is not a value. The form posts "" for every field the
    # operator did not fill, including the {hostname} templates it shows as a
    # placeholder precisely so the server fills them in - and "" overriding the
    # default sent an empty device name on a first deploy.
    env.update({key: str(value).strip() for key, value in (body.env or {}).items() if str(value).strip()})
    env = {k: v.replace("{hostname}", hn) if isinstance(v, str) else v for k, v in env.items()}

    # What this service was ACTUALLY deployed with, if anything. Loaded before
    # the required-field check because a redeploy must not demand values the
    # deployment already has: rejecting here would mean the operator has to
    # retype Storj's IDENTITY_DIR/STORAGE_DIR on every redeploy, which is
    # precisely what recording the spec exists to avoid. (`recorded` is loaded
    # above, with the device names.)
    recorded_env = (recorded or {}).get("env") or {}
    custom_image = "" if is_custom else _custom_image(body.image, recorded)
    recorded_route = proxies.route_of(recorded)
    asked_route = getattr(body, "route", None)
    if not isinstance(asked_route, int) or isinstance(asked_route, bool):
        asked_route = None
    elif asked_route < 0:
        raise HTTPException(status_code=400, detail=t("api.route_proxy_id_0_worker"))
    route = recorded_route if asked_route is None else (asked_route or None)
    route_acks = getattr(body, "route_acknowledged", None)
    recorded_acks = ((recorded or {}).get("route") or {}).get("acknowledged") if route == recorded_route else None
    recorded_acks = [str(a) for a in recorded_acks] if isinstance(recorded_acks, list) else []
    # "Keep" sends no route: the route on record runs on, with the ticks on record.
    kept = asked_route is None and route is not None
    if route_acks is None:
        route_acks = recorded_acks
    elif kept:
        # A tick given under "Keep" (a route recorded before its service needed
        # one) adds to the ticks on record; it takes none of them back.
        route_acks = sorted({*recorded_acks, *(str(a) for a in route_acks)})

    # What the operator actually TYPED on this deploy. The dashboard has no
    # separate redeploy action: it posts the deploy form, and the form posts
    # every field - the ones left blank, and the ones still showing the catalog
    # default. Neither is a decision. Treating them as one let an empty box
    # overwrite a recorded credential and let a prefilled path count as the
    # operator relocating a mount, which is how a redeploy moves a node off the
    # directory that holds its identity.
    catalog_defaults = {var["key"]: str(var.get("default", "")) for var in docker_conf.get("env", [])}
    # Mining forms show public defaults as placeholders. A posted value for
    # one of these controls was entered, even when it resets to the default.
    miner_defaults = {
        var["key"]
        for var in docker_conf.get("env", [])
        if catalog.mining_facts(svc)
        and var.get("default")
        and "{hostname}" not in str(var["default"])
        and not (var.get("secret") or var.get("identifier") or var.get("per_device"))
    }
    # Stripped once and used stripped: "/mnt/s " is not a different path from
    # "/mnt/s", and sent as typed it becomes a host directory with a space in it.
    posted_env = {key: str(value).strip() for key, value in (body.env or {}).items()}
    typed_env = {
        key: value
        for key, value in posted_env.items()
        if value and (key in miner_defaults or value != catalog_defaults.get(key, "").strip())
    }

    # A wallet seed kept in a file in the node's own volume (app/wallet_seed.py):
    # taken out of the env here, so it is never recorded or sent as a variable.
    seed_key, wallet_wanted = await _wallet_choice(svc, body, worker_id, posted_env, recorded_env, restore)
    required_conf = docker_conf
    if wallet_wanted is not None or (seed_key and restore is not None):
        for held_env in (env, posted_env, typed_env):
            held_env.pop(seed_key, None)
        required_conf = {**docker_conf, "env": [v for v in docker_conf.get("env", []) if v.get("key") != seed_key]}

    # Validate required env vars are not blank.
    if missing := _missing_required(required_conf, body.env, recorded_env):
        raise HTTPException(status_code=400, detail=t("api.missing_required_fields", missing=", ".join(missing)))

    # How many copies this worker runs, decided before anything is deployed.
    instances = body.instances if body.instances is not None else int((recorded or {}).get("instances") or 1)
    _instance_param(instances)
    if route is not None:
        await _check_route(slug, svc, worker_id, route, recorded_route, instances, acknowledged=route_acks, kept=kept)
    expected = body.expected_containers or {}
    if body.replace_existing and body.expected_containers is None and restore is None:
        keys = [f"p{route}"] if route is not None else [str(n) for n in range(1, instances + 1)]
        if confirm_proxied or (device_renames and body.rename_devices):
            keys.extend(await _proxied_rebuild_targets(slug, worker_id, route))
        await _confirm_deploy_targets(worker_id, slug, keys)
    # Read only when copies are involved, so a plain deploy asks the worker
    # record nothing it did not ask before. A service limited to one copy is
    # always read: a scale-down whose removal failed has already saved the lower
    # count, and its leftover copies (a GPU miner's would share the one GPU) go
    # on this deploy.
    # A joined Desktop takes one copy per service from here, and any copy it added
    # itself stays its own: the server neither sends copy 2+ nor removes them.
    copies_involved = body.instances is not None or (recorded or {}).get("instances") or scaling_limit(svc)[0] == 1
    to_desktop = await _worker_is_desktop(worker_id) if copies_involved else False
    running_copies = await _worker_instances(worker_id, slug) if copies_involved and not to_desktop else set()
    if instances > 1:
        # The Desktop answer first: it tells the owner where more copies can go,
        # which the generic scaling message does not.
        if to_desktop:
            raise HTTPException(
                status_code=409,
                detail=t("api.cashpilot_desktop_runs_one_copy"),
            )
        limit, why = scaling_limit(svc)
        if instances > limit:
            raise HTTPException(status_code=400, detail=why)
        features = await _worker_features(worker_id)
        # A worker without copy_volumes refuses a copy with volumes; it would
        # never run copies on one shared volume, but say so before deploying.
        if "instances" not in features or (catalog.volume_per_copy(svc) and "copy_volumes" not in features):
            raise HTTPException(
                status_code=409,
                detail=t("api.worker_too_old_run_service"),
            )
    if grant := gpu.spec_of(svc):
        if custom_image:
            raise HTTPException(status_code=400, detail=t("api.uses_gpu_runs_only_catalog", slug=slug))
        worker = _decoded_worker(await database.get_worker(worker_id) or {})
        info = worker.get("system_info")
        grants = info.get("gpu_grants") if isinstance(info, dict) else None
        if not isinstance(grants, dict) or grants.get(slug) != grant:
            raise HTTPException(
                status_code=409,
                detail=t("api.worker_did_not_report_catalog", name=svc.get("name") or slug),
            )

    # Ports — key is "container_port/protocol" per Docker SDK. A mapping with a
    # host address ("127.0.0.1:9980:9980") becomes [address, port]: a web UI
    # that controls a wallet must not be published on every interface. The
    # worker turns the pair into the (address, port) tuple Docker expects.
    ports: dict[str, int | list[str | int]] = {}
    for mapping in docker_conf.get("ports", []):
        try:
            key, binding = catalog.parse_port(mapping)
        except ValueError as exc:
            # The loader rejects these, so only a hand-edited cache gets here.
            raise HTTPException(status_code=400, detail=t("api.invalid_catalog_port", slug=slug, exc=exc)) from exc
        ports[key] = binding

    # Volumes: resolve ${VAR} in host paths using env
    volumes: dict[str, dict[str, str]] = {}
    for mapping in docker_conf.get("volumes", []):
        if ":" in str(mapping):
            parts = str(mapping).split(":")
            host_path = re.sub(r"\$\{(\w+)\}", lambda m: env.get(m.group(1), m.group(0)), parts[0])
            container_path = parts[1]
            mode = parts[2] if len(parts) > 2 else "rw"
            volumes[host_path] = {"bind": container_path, "mode": mode}

    spec: dict[str, Any] = {
        "image": image,
        "env": env,
        "hostname": body.hostname,
        "ports": ports,
        "volumes": volumes,
        "network_mode": docker_conf.get("network_mode") or None,
        "cap_add": docker_conf.get("cap_add") or None,
        # Some services need a device, not just a capability: Mysterium cannot
        # carry wireguard traffic without /dev/net/tun, and without it the node
        # starts, registers and earns nothing. Opt-in sensor services may also
        # pass through a configured serial device (/dev/ttyUSB* or /dev/ttyACM*).
        "devices": _build_deploy_devices(docker_conf, env),
        "privileged": docker_conf.get("privileged", False),
    }

    # The command template; its ${VAR} placeholders are filled in below, AFTER
    # the recorded spec is merged, so they see the env this deployment really has.
    raw_command = docker_conf.get("command") or None

    # Durable resource limits (mem_limit / mem_reservation / oom_score_adj /
    # cpu_shares), declared in the service YAML. Only forwarded when present.
    resources = docker_conf.get("resources")
    if resources:
        spec["resources"] = resources

    # An existing deployment is rebuilt from what it actually ran, not from the
    # catalog - see _merge_recorded_spec. `recorded` was loaded above, before the
    # required-field check.
    divergence: list[str] = []
    # Which env vars feed which mount, so a relocation applies only to the
    # mount it actually names.
    keys_by_target: dict[str, set[str]] = {}
    for mapping in docker_conf.get("volumes", []):
        raw = str(mapping)
        if ":" not in raw:
            continue
        host_part, target = raw.split(":")[0], raw.split(":")[1]
        keys_by_target.setdefault(target, set()).update(m.group(1) for m in re.finditer(r"\$\{(\w+)\}", host_part))
    # Not for a custom service: its definition is the only source, so an edit
    # to it always reaches the redeploy instead of losing to the record.
    if recorded and not is_custom:
        merge_from = recorded
        if catalog.volume_per_copy(svc):
            # Copy 1 mounts the catalogue's volumes, whatever the record holds:
            # a raw deploy of copy N saves copy N's <volume>-N as the record,
            # and copy 1 must never start on another copy's device id.
            merge_from = {**recorded, "volumes": catalog.per_copy_volumes(docker_conf, 1)}
        spec, divergence = _merge_recorded_spec(spec, merge_from, typed_env, keys_by_target)
        # Old or imported records may have a blank port range. Use the default
        # for both the command and the published ports in that case.
        for var in docker_conf.get("env", []):
            key = var["key"]
            if var.get("port_range") and var.get("default") and not str(spec["env"].get(key, "")).strip():
                spec["env"][key] = env[key]
        # The record can bring back another SERIAL_DEVICE than the form's
        # default: map the device the merged env names, not the default.
        spec["devices"] = _build_deploy_devices(docker_conf, spec.get("env") or {})
    # A running deployment keeps the device name it has unless the operator
    # chose to give it its own. Set here, after the record is merged, so it
    # holds for a deployment with no record and for a custom service too. The
    # extra copies follow, since they are named from this spec. The proxied
    # copies are separate containers this deploy does not replace: after a
    # confirmed rename they are redeployed below (_refresh_proxied_copies).
    if device_renames:
        pick = "new" if body.rename_devices else "old"
        spec["env"] = {**(spec.get("env") or {}), **{r["key"]: r[pick] for r in device_renames}}
    if seed_key and (wallet_wanted is not None or restore is not None):
        # The record of a deployment from before the seed file still holds the
        # phrase, and the merge brought it back: it goes to the worker as the
        # wallet (_wallet_choice), never as a variable.
        spec["env"] = {k: v for k, v in (spec.get("env") or {}).items() if k != seed_key}

    # The command always comes from the catalog, filled from the MERGED env.
    #
    # Nobody types a command: the form has no field for one, so a recorded
    # command is only ever an older catalog template filled with that
    # deployment's values. Keeping it protected no decision and froze two
    # things that must change. A catalog fix to the command never reached a
    # running service (Mysterium kept publishing its UI and API on 0.0.0.0 after
    # the catalog bound them to loopback), and a password retyped on redeploy
    # never reached a service that takes it on the command line (Honeygain,
    # IPRoyal, Traffmonetizer), because the old command still carried the old one.
    #
    # Filling it from the merged env is what makes that safe: a blank redeploy
    # gets the recorded credentials, where the pre-merge env had only the form's
    # values and left the placeholders unfilled, which is why the record had to
    # win before.
    merged_env = spec.get("env") or {}
    # A value the catalog constrains must match before anything is deployed:
    # it may land on the command line, where "127.0.0.1, 10.0.0.1" becomes two
    # arguments and the service refuses to start. Checked on the MERGED env,
    # so a recorded value is held to a constraint added after it was stored
    # (a Repocket password saved as RP_API_KEY would otherwise ride every blank
    # redeploy into another restart loop). A blank optional value is not a
    # value, so it is not checked. The rejected value is never echoed: it may
    # be a credential.
    invalid = [
        var.get("label", var["key"])
        for var in docker_conf.get("env", [])
        if (
            var.get("pattern")
            and str(merged_env.get(var["key"], ""))
            and not re.fullmatch(var["pattern"], str(merged_env.get(var["key"], "")))
        )
        or (var.get("port_range") and not _is_port_range(str(merged_env.get(var["key"], ""))))
    ]
    if invalid:
        raise HTTPException(status_code=400, detail=t("api.invalid_value", invalid=", ".join(invalid)))
    if catalog.fence_gated(svc):
        spec = await _fence_gated_spec(spec, docker_conf, merged_env, worker_id, slug, divergence, custom_image)

    if raw_command:
        try:
            spec["command"] = orchestrator.filled_catalog_command(raw_command, merged_env)
        except ValueError:
            raise HTTPException(
                status_code=400, detail=t("api.invalid_value", invalid=t("app.custom.command"))
            ) from None
    else:
        spec.pop("command", None)
    if is_custom:
        # What the worker labels the container with, so it reads as user-supplied
        # wherever it shows up. _instance_spec carries it to every copy.
        spec["labels"] = {constants.LABEL_CUSTOM: "true"}
    elif (
        recorded
        and "command" in recorded
        and not drift.same_docker_command(
            recorded.get("command"), orchestrator.filled_catalog_command(raw_command, recorded_env)
        )
    ):
        # Only a catalog command that changed since the last deploy. Compared
        # with the current template filled from the RECORDED env, so a value on
        # the command line that changed on purpose (a device name, a retyped
        # password) is not reported as a different command.
        # Never the command itself: it carries credentials.
        divergence.append("command: using the catalog's current command; this service last ran a different one")
    # The image is the catalog's unless the operator chose another; the choice is
    # recorded with the spec, so the next redeploy on this worker keeps it.
    # Capabilities, devices, the entrypoint and the stop timeout still come from
    # the worker's own catalog entry, so a different image gains nothing the
    # service does not already have.
    if custom_image:
        spec["image"] = custom_image
        spec["custom_image"] = custom_image
    else:
        spec.pop("custom_image", None)
    if divergence:
        logger.info("Redeploying %s from its recorded spec: %s", slug, "; ".join(divergence))

    # The worker keeps every mount of the container it replaces where it is now,
    # except the ones named here: a path the operator typed on THIS deploy is a
    # move they asked for. The record above cannot settle this on its own - it
    # is one row per service for the whole fleet, and a container made or edited
    # by hand has no record at all - so the running container has the last word.
    moved_mounts = sorted(target for target, keys in keys_by_target.items() if keys & set(typed_env))

    # Every extra copy must be able to get its own device id before anything is
    # replaced, or the first copy would be redeployed and the rest refused.
    for n in range(2, instances + 1):
        try:
            _instance_spec(spec, n, docker_conf)
        except ValueError as exc:
            raise HTTPException(
                status_code=400, detail=t("api.copy", name=svc.get("name") or slug, n=n, exc=exc)
            ) from exc

    # Each extra copy runs an id derived from the first's, which another box may
    # already run, or be deploying, as its own.
    copy_envs = [merged_env] + [_instance_spec(spec, n, docker_conf)["env"] for n in range(2, instances + 1)]
    # Every copy's ids, held from the check until the last copy's row is written,
    # so a second deploy of one of them to another box at the same time waits
    # and then sees it. A routed deploy too: its copy runs the deploy's own ids.
    async with _device_id_claim(slug, svc, *([] if body.allow_shared_identity else copy_envs)):
        if not body.allow_shared_identity:
            for env in copy_envs:
                await _refuse_shared_device_ids(slug, svc, env, worker_id)

        options: dict[str, Any] = {}
        # The proxies whose routed copy this deploy removed before it went out
        # from the worker's own IP: a refusal after that must say so.
        left_routes: list[int] = []
        password = getattr(body, "step_up_password", None)
        if restore is not None:
            # A restore (api_restore) builds the spec exactly as a deploy does, and
            # only the last step differs: the worker creates the container, writes
            # the backup into it, checks it and only then starts it. Its own
            # step-up was taken by the caller; a custom image is never restored.
            if custom_image or instances != 1:
                raise HTTPException(status_code=400, detail=t("api.restore_runs_one_copy_catalog"))
        else:
            # A service that keeps a wallet or node identity runs as the catalog says,
            # or with the owner's password now, not just a session: whatever runs in its
            # container can take the wallet. The worker checks the approval this
            # produces against the exact spec it receives; see _step_up_critical.
            # A recorded device id rides every redeploy (the merge above), so an image
            # the caller picks now could carry it off: that takes the owner's password
            # too, which an API key cannot give. Keeping the image the record already
            # has asks nothing new.
            new_image = bool(custom_image) and custom_image != (recorded or {}).get("custom_image")
            carries_id = new_image and any(str(merged_env.get(k) or "").strip() for k in _per_device_keys(svc))
            approve = await _step_up_critical(request, slug, svc, custom_image, password, device_id=carries_id)
            # Passed only when set, so the plain call keeps its three-argument shape.
            options = {"approve": True} if approve else {}
            if route is not None:
                return await _deploy_routed(
                    slug,
                    svc,
                    spec,
                    worker_id,
                    route,
                    merged_env,
                    divergence,
                    rename_copies=bool(device_renames and body.rename_devices),
                    expected=expected,
                    request=request,
                    acknowledged=route_acks,
                    moved_mounts=moved_mounts,
                    approve=approve,
                )
            # An image update (app/image_updates.py) asks each copy to pass a check period.
            if settle_seconds:
                options["settle_seconds"] = settle_seconds
                if expect_image:
                    options["expect_image"] = expect_image
            # A service routed through a proxy on this worker leaves the route only with
            # the owner's password, and its routed copy goes first: both run the same
            # device. The worker refuses the direct deploy without that confirmation.
            if recorded_route is not None:
                await _refuse_direct_on_proxied_only(svc, slug, worker_id)
                await _confirm_leave_route(request, svc, slug, worker_id, password)
                # A runtime choice the worker cannot take refuses the deploy: ask
                # before the routed copy goes, so a refusal stops nothing. The
                # choice checked here is the one sent: no second lookup after the
                # removal can refuse with the routed copy already gone.
                options["runtime_choice"] = await _runtime_choice_for(
                    worker_id, slug, network_mode=_spec_network_mode(spec)
                )
                await _remove_routed_copies(worker_id, slug, [recorded_route])
                left_routes = [recorded_route]
                options["leave_route"] = True
        try:
            held = await _reserve_pending_identities(slug, worker_id, 1, spec.get("env"))
        except HTTPException as exc:
            await _say_route_left(exc, svc, slug, left_routes)
            raise
        try:
            result: dict[str, Any] | None = None
            try:
                if restore is not None:
                    result = await _proxy_worker_restore(worker_id, slug, spec, restore)
                else:
                    result = await _proxy_worker_deploy(
                        worker_id,
                        slug,
                        {**spec, "moved_mounts": moved_mounts, **_wallet_field(wallet_wanted)},
                        **({"expected_container": expected["1"]} if "1" in expected else {}),
                        **options,
                    )
            except HTTPException as exc:
                # A restore is never retried off a route: its worker refuses it
                # with its own answer. A route this UI has no record of (a lost
                # record, a worker enrolled again): the worker remembers it and
                # refuses a deploy. Same confirmation as above.
                if restore is not None:
                    raise
                if _worker_error(exc) != "route_locked" or options.get("leave_route"):
                    await _audit_worker_refusal(request, exc, slug, worker_id)
                    raise
            if result is None:
                await _refuse_direct_on_proxied_only(svc, slug, worker_id)
                await _confirm_leave_route(request, svc, slug, worker_id, password)
                # A routed copy the box still reports goes first, as above, after
                # the runtime choice is checked and kept for the deploy.
                if leaving := await _routes_on(worker_id, slug):
                    options["runtime_choice"] = await _runtime_choice_for(
                        worker_id, slug, network_mode=_spec_network_mode(spec)
                    )
                    await _remove_routed_copies(worker_id, slug, leaving)
                    left_routes = list(leaving)
                options["leave_route"] = True
                try:
                    result = await _proxy_worker_deploy(
                        worker_id,
                        slug,
                        {**spec, "moved_mounts": moved_mounts, **_wallet_field(wallet_wanted)},
                        **({"expected_container": expected["1"]} if "1" in expected else {}),
                        **options,
                    )
                except HTTPException as exc:
                    await _audit_worker_refusal(request, exc, slug, worker_id)
                    raise
        except HTTPException as exc:
            # A restore's worker marks each answer of its own, so only a missing
            # one leaves the outcome open there (_proxy_to_worker).
            unknown = isinstance(exc, _WorkerNoAnswer) if restore is not None else _outcome_unknown(exc)
            if not unknown:
                # The worker answered no, or nothing was sent. With no answer it
                # may still finish it, so the hold stays and a deploy waiting on
                # it is asked first.
                await _release_pending_identities(slug, worker_id, held)
            await _say_route_left(exc, svc, slug, left_routes)
            raise
        container_id = result.get("container_id", "remote")
        # Reported, deliberately NOT recorded. The worker reads the running container
        # on every deploy, so the record does not need the kept source - and writing
        # it there made the next redeploy send a host path the worker's bind-path
        # rules refuse (403), and handed one worker's path to every other worker,
        # since the record is one row per service for the whole fleet.
        raw_kept = result.get("kept_mounts")
        for k in raw_kept if isinstance(raw_kept, list) else []:
            if isinstance(k, dict):
                divergence.append(
                    f"mounts: {k.get('target')} stays on {k.get('kept')}, where the running container keeps it, "
                    f"instead of {k.get('requested')}"
                )
        if instances > 1:
            spec["instances"] = instances
        else:
            spec.pop("instances", None)
        wallet = result.get("wallet") if isinstance(result.get("wallet"), dict) else None
        if wallet_wanted is not None:
            # The public address only, for the payouts page; the phrase is never recorded.
            address = (wallet or {}).get("address") or (recorded or {}).get("wallet_address")
            if isinstance(address, str) and address:
                spec["wallet_address"] = address
        # Read before the save moves the record on: what each replaced copy ran.
        # Bookkeeping: a failed read leaves the proof to the old record alone.
        old_prior: dict[str, Any] | None = None
        try:
            old_prior = await database.prior_deployment_spec(slug, worker_id) if recorded else None
        except Exception:  # noqa: BLE001
            logger.warning("Could not read the prior spec of %s on worker %s", slug, worker_id, exc_info=True)
        await _record_replaced_copy(slug, worker_id, recorded, old_prior, 1, result, docker_conf)
        await database.save_deployment(slug=slug, container_id=container_id, spec=spec, worker_id=worker_id)
        if seed_key and wallet_wanted is not None:
            # The node holds the wallet now: no record on this worker keeps the phrase.
            await database.forget_env_value(slug, worker_id, seed_key)
        _forget_checked_copies(worker_id, slug)
        # The identity ledger follows what each copy really runs: a copy is recorded
        # once its own deploy succeeded, and one being dropped is retired once its
        # removal did, so a failure halfway never marks an id that is not running.
        await _record_deploy_identities(slug, worker_id, spec, [1], docker_conf, scope="given")
        # Answered: the hold ends whether or not that row was written. The deploy
        # record holds copy 1's ids, and the heartbeats repair a missing row
        # (_record_unrecorded_copies); a hold left here would outlive a removal.
        await _release_pending_identities(slug, worker_id, held)
        # Each copy's start is recorded as its deploy is attempted: one that fails
        # must not leave an older stop as its latest action, which would hide its
        # crash, and a copy the deploy never reaches keeps the stop it had.
        await database.record_health_event(
            slug, "start", f"deployed to worker {worker_id}", worker_id=worker_id, instance=1
        )
        # The extra copies, after the save: if one fails, the next redeploy still
        # knows how many this worker should run and tries again.
        for n in range(2, instances + 1):
            # Before its start: a copy whose hold cannot be written is never sent.
            held = await _reserve_pending_identities(slug, worker_id, n, copy_envs[n - 1], copy_note=n)
            # A start that cannot be written sends nothing, so it ends the hold.
            sent = False
            try:
                await database.record_health_event(
                    slug, "start", f"deployed to worker {worker_id}", worker_id=worker_id, instance=n
                )
                sent = True
                answer = await _proxy_worker_deploy(
                    worker_id,
                    slug,
                    _instance_spec(spec, n, docker_conf),
                    **({"expected_container": expected[str(n)]} if str(n) in expected else {}),
                    **options,
                )
            except HTTPException as exc:
                if not _outcome_unknown(exc):
                    await _release_pending_identities(slug, worker_id, held)
                raise
            except BaseException:
                if not sent:
                    await _release_pending_identities(slug, worker_id, held)
                raise
            await _record_replaced_copy(slug, worker_id, recorded, old_prior, n, answer, docker_conf)
            await _record_deploy_identities(slug, worker_id, spec, [n], docker_conf, scope="given")
            await _release_pending_identities(slug, worker_id, held)
    deleted: set[int] = set()
    # A copy's own volume Docker kept when the copy went (docker.volume_per_copy):
    # the copy is gone, so this answer is the last thing that names it.
    stayed: list[str] = []
    for n in sorted(c for c in running_copies if c > instances):
        try:
            removed = await _proxy_to_worker(worker_id, "DELETE", f"/api/containers/{slug}/instances/{n}")
        except HTTPException as exc:
            # The worker looked and has no such copy: the heartbeat that listed
            # it is older than its removal (a scale-down that went through, a
            # copy removed by hand), so it is gone, as a removal would leave it.
            # Only its own copy_not_found says so. Any other 404 (no worker
            # record, an older worker without the route, a proxy) proves
            # nothing, so the deploy fails and the copy stays recorded.
            if not _worker_copy_not_found(exc):
                raise
            removed = None
        deleted.add(n)
        if isinstance(removed, dict) and isinstance(removed.get("failed_volumes"), list):
            stayed.extend(str(v) for v in removed["failed_volumes"])
        # Confirmed gone: keep the id it ran with, even if its row was never
        # written, when the worker's digest proves which one that was.
        digest = removed.get("identity_digest") if isinstance(removed, dict) else None
        if isinstance(digest, str):
            await _record_unrecorded_copies(slug, worker_id, recorded or spec, digests={n: digest})
        await _record_deploy_identities(slug, worker_id, {}, [n], docker_conf, scope="given")
    # Every copy now runs this spec, so the one it replaced proves nothing more,
    # unless it describes a copy above the new count that may still run it: one
    # no DELETE confirmed (a stale heartbeat hid it) and no row records.
    try:
        prior = await database.prior_deployment_spec(slug, worker_id)
        above = {n for n in _spec_copies(prior) if n > instances} - deleted if prior else set()
        have = await database.active_identity_copies(slug, worker_id) if above else set()
        if all(str(n) in have for n in above):
            await database.prior_deployment_spec(slug, worker_id, clear=True)
    except Exception:  # noqa: BLE001
        logger.warning("Could not forget the prior spec of %s on worker %s", slug, worker_id, exc_info=True)
    # No sweep of the other copies' rows here: running_copies comes from the last
    # heartbeat, which may predate a copy, so only a confirmed removal retires one.
    if device_renames and body.rename_devices:
        divergence.extend(
            await _refresh_proxied_copies(
                slug, worker_id, svc, docker_conf, spec, expected=expected, approve=bool(options.get("approve"))
            )
        )
    metrics.record_container_lifecycle("deploy", slug)
    _spawn(_run_collection())
    response: dict[str, Any] = {"status": "deployed", "container_id": container_id}
    # From the merged env: a redeploy with a blank form still runs the recorded id.
    if link := catalog.device_link_step(svc, merged_env):
        registered = await _register_device(slug, link["id"], merged_env)
        link["registered"] = registered is True
        link["retrying"] = registered is None
        response["device_link"] = _device_link_for(auth.get_current_user(request) if request else None, link)
    await _stamp_in_use(response, slug)
    if stayed:
        response["failed_volumes"] = stayed
        divergence.append(f"volumes: Docker kept {', '.join(stayed)} of the copies removed; delete it by hand")
    if divergence:
        response["kept_from_previous_deployment"] = divergence
    if settle_seconds and isinstance(result.get("image_update"), dict):
        response["image_update"] = result["image_update"]
    if restore is not None:
        response["restored"] = {key: result.get(key) for key in ("files", "targets", "started")}
    if wallet:
        # A new wallet's phrase travels to this one response and nowhere else:
        # the page shows it once, and nothing here logs or records it.
        response["wallet"] = {k: wallet.get(k) for k in ("created", "address", "phrase") if wallet.get(k) is not None}
    return response


def _desktop_wallet_refusal(svc: dict[str, Any] | None, *, recovery: str = "") -> HTTPException:
    service = svc or {}
    name = service.get("name") or service.get("slug") or "This service"
    return HTTPException(
        status_code=409,
        detail=t("api.runs_only_machine_holds_wallet", name=name) + recovery,
    )


async def _wallet_choice(
    svc: dict[str, Any],
    body: DeployRequest,
    worker_id: int,
    posted_env: dict[str, str],
    recorded_env: dict[str, Any],
    restore: dict[str, Any] | None,
) -> tuple[str | None, dict[str, Any] | None]:
    """The seed variable of a seed-file service, and the wallet this deploy asks its worker for.

    (None, None) for every other service. A wallet: the worker writes the
    file and the variable goes nowhere. (key, None) goes the old way, with the
    variable: a worker too old to keep the seed in the file that already runs
    a deployment with the phrase in its record, which keeps working as it did
    until the worker is updated. A new wallet on such a worker is refused: it
    would put the phrase back in CashPilot's record and the container's
    settings. A restore whose volume brings the file is (key, None) too, and
    _deploy drops the variable; one from before the file is (None, None).
    """
    if svc.get("custom"):
        return None, None
    key = wallet_seed.seed_key(svc)
    if not key:
        return None, None
    choice = body.wallet_seed
    if await _worker_is_desktop(worker_id):
        if restore is not None:
            raise _desktop_wallet_refusal(svc)
        # Legacy records do not prove that the owner saw the phrase. The
        # import field is filled by the owner, so a match proves they have it.
        confirmed = wallet_seed.normalize(choice.phrase) if choice is not None and choice.mode == "import" else ""
        removed, retained = await database.forget_env_value(
            svc["slug"], worker_id, key, confirmed_wallet_seed=confirmed
        )
        recovery = ""
        if retained:
            recovery = (
                " CashPilotClub kept a saved seed phrase because it could be your only copy."
                ' If the wallet is in CashPilotClub Desktop, use "Reveal seed phrase" there to see it.'
                ' To clear the saved copy, choose "Use a wallet I already have" and enter the phrase.'
            )
        elif removed:
            recovery = " CashPilotClub cleared the saved seed phrase that you supplied."
        raise _desktop_wallet_refusal(svc, recovery=recovery)
    capable = wallet_seed.FEATURE in await _worker_features(worker_id)
    posted = wallet_seed.normalize(posted_env.get(key))
    legacy = wallet_seed.normalize(recorded_env.get(key))
    if restore is not None:
        # The restored volume brings the file. A record from before the file
        # means a backup that may not hold one either, so that restore keeps
        # the variable, as before, and the next redeploy moves it into the file.
        return (key, None) if capable and not legacy else (None, None)
    if not capable:
        if choice is None and (posted or legacy):
            return key, None
        raise HTTPException(
            status_code=409,
            detail=t("api.worker_too_old_keep_wallet"),
        )
    # The owner's own phrase: picked in the form, or posted as the variable by
    # an API client that predates the choice.
    own = wallet_seed.normalize(choice.phrase) if choice is not None and choice.mode == "import" else posted
    wanted: dict[str, Any]
    if legacy:
        # Recorded before the seed file, so the node runs this wallet now: the
        # worker moves it into the file. A new wallet would abandon it, so
        # "generate" keeps it too, and another phrase is refused.
        if own and own != legacy:
            raise HTTPException(
                status_code=409,
                detail={
                    "error": "wallet_exists",
                    "message": t("api.node_already_runs_another_wallet"),
                },
            )
        wanted = {"mode": "migrate", "phrase": legacy}
    elif own:
        wanted = {"mode": "import", "phrase": own}
    elif choice is not None:
        wanted = {"mode": choice.mode}
    else:
        wanted = {"mode": "keep"}
    if wanted["mode"] == "import" and (problem := wallet_seed.phrase_problem(wanted.get("phrase") or "")):
        # Never echoed: the message names word positions, not words.
        raise HTTPException(
            status_code=400, detail={"error": "wallet_phrase", "message": t("api.nothing_deployed", problem=problem)}
        )
    return key, wanted


def _wallet_field(wanted: dict[str, Any] | None) -> dict[str, Any]:
    """The deploy body's wallet_seed, only when there is one: an old worker's spec gains nothing."""
    return {"wallet_seed": wanted} if wanted is not None else {}


@app.post("/api/deploy/{slug}/device-names")
async def api_deploy_device_names(
    slug: str,
    body: DeployRequest,
    worker_id: int | None = None,
    _auth: dict[str, Any] = Depends(_require_owner),
) -> dict[str, Any]:
    """The device names a deploy of ``slug`` with this body could rename on this worker.

    Asked by the deploy form before it deploys, by the redeploy buttons, and
    when the service page opens for the boxes that already run it, so the
    operator sees each name (old -> new) and chooses: confirm sends
    ``rename_devices``, and anything else keeps the names the deployment has.
    Changes nothing.
    """
    worker_id = await _resolve_worker_id(worker_id)
    svc = catalog.get_service(slug) or await _custom_service(slug, reveal=True)
    if not svc:
        raise HTTPException(status_code=404, detail=t("api.service_not_found", slug=slug))
    recorded = await database.get_deployment_spec(slug, worker_id=worker_id)
    docker_conf = svc.get("docker") or {}
    _, renames = await _device_names(slug, docker_conf, body, worker_id, recorded)
    # A deploy with this body that would stop at "Missing required fields":
    # the rename cannot be applied from here, so the page says what is missing
    # instead of offering a button that fails.
    missing = _missing_required(docker_conf, body.env, (recorded or {}).get("env") or {}) if renames else []
    # The box's name, so the confirm says which box each line is about.
    worker = await database.get_worker(worker_id)
    return {
        "worker": str((worker or {}).get("name") or f"node {worker_id}"),
        "renames": renames,
        "missing": missing,
        "copies": await _copies_to_rename(slug, worker_id),
    }


async def _copies_to_rename(slug: str, worker_id: int) -> list[str]:
    """The proxied copies of ``slug`` on this worker still on the old device name after a confirmed rename."""
    route = proxies.route_of(await database.get_deployment_spec(slug, worker_id=worker_id))
    return [
        f"proxied copy p{c['proxy_id']}"
        for c in await database.list_proxied_copies()
        if c["worker_id"] == worker_id
        and c["slug"] == slug
        and c["proxy_id"] != route
        and c.get("rename_pending")
        and not c.get("removing_since")
    ]


@app.post("/api/deploy/{slug}/device-names/copies")
async def api_rename_proxied_copies(
    request: Request,
    slug: str,
    body: DeployRequest | None = None,
    worker_id: int | None = None,
    _auth: dict[str, Any] = Depends(_require_owner),
) -> dict[str, Any]:
    """Rebuild only the proxied copies a confirmed rename left on the old device name.

    The original is already renamed, so it is not redeployed: each pending copy
    goes through the same rebuild as the rename (_refresh_proxied_copies), so a
    stopped, capped or removed copy is still never started. Returns the notes
    of the copies that kept their old name again.
    """
    worker_id = await _resolve_worker_id(worker_id)
    svc = catalog.get_service(slug) or await _custom_service(slug, reveal=True)
    if not svc:
        raise HTTPException(status_code=404, detail=t("api.service_not_found", slug=slug))
    recorded = await database.get_deployment_spec(slug, worker_id=worker_id)
    if not recorded:
        raise HTTPException(status_code=409, detail=t("api.not_deployed_worker", name=svc.get("name") or slug))
    if body and body.replace_existing and body.expected_containers is None:
        keys = await _proxied_rebuild_targets(slug, worker_id, proxies.route_of(recorded), pending_only=True)
        await _confirm_deploy_targets(worker_id, slug, keys)
    # Each copy keeps its own wallet or node identity: on another image it is
    # rebuilt only with the owner's password, as its copy-add asked.
    approve = await _step_up_critical(
        request, slug, svc, recorded.get("custom_image") or "", body.step_up_password if body else None
    )
    notes = await _refresh_proxied_copies(
        slug,
        worker_id,
        svc,
        svc.get("docker") or {},
        recorded,
        pending_only=True,
        expected=body.expected_containers if body else None,
        approve=approve,
    )
    return {"status": "renamed", "kept_from_previous_deployment": notes}


_is_port_range = catalog.is_port_range


def _worker_error(exc: HTTPException) -> str | None:
    """The ``error`` code of a structured worker refusal, else None."""
    return exc.detail.get("error") if isinstance(exc.detail, dict) else None


async def _check_route(
    slug: str,
    svc: dict[str, Any],
    worker_id: int,
    route: int,
    recorded_route: int | None,
    instances: int,
    *,
    acknowledged: list[str] | None = None,
    kept: bool = False,
) -> None:
    """Refuse a deploy through ``route`` that cannot run as one routed service on this worker.

    ``kept``: the deploy keeps the route on record (no route sent). A route
    recorded before its service needed a tick has none, and the deploys that
    send no Route choice (an identity change, a restore) cannot give one, so
    the refusal says where to give it."""
    name = svc.get("name") or slug
    if why := proxies.refusal(svc, routed=True):
        raise HTTPException(status_code=400, detail=why)
    if missing := proxies.missing_acknowledgements(svc, acknowledged):
        raise _acknowledge_refusal(name, missing, kept=kept)
    if f"-{slug}".endswith(("-next", "-moving")):
        # Its own tunnel would be cashpilot-tunnel-p<id>-<slug>, which reads as a
        # staged or aside tunnel (proxy_tunnel.STAGED_SUFFIX, MOVING_SUFFIX) and
        # could be removed under it. New slugs never end so (custom_services.
        # make_slug, catalog._validate); a custom service added before that can.
        raise HTTPException(
            status_code=400,
            detail=t("api.has_id_ending_next_moving", name=name),
        )
    if instances != 1:
        raise HTTPException(
            status_code=400,
            detail=t("api.runs_once_per_worker_through", name=name),
        )
    if await _worker_is_desktop(worker_id):
        # A joined Desktop serves no /api/proxied routes: it adds a copy through a
        # proxy only in its own window. It is not too old, so it gets its own answer.
        raise HTTPException(
            status_code=409,
            detail=t("api.cashpilot_desktop_adds_copies_run", name=name),
        )
    if recorded_route is not None and recorded_route != route:
        raise HTTPException(
            status_code=409,
            detail=t("api.runs_through_another_proxy_worker", name=name),
        )
    # What the box reports, not the record: a direct deploy that failed after
    # its routed copy went leaves a record without a route and nothing running,
    # and the owner must be able to go back through the proxy. The worker checks
    # its live containers again before it makes the copy.
    if await _worker_instances(worker_id, slug):
        raise HTTPException(
            status_code=409,
            detail=t("api.already_runs_worker_s_own", name=name),
        )
    proxy = await _proxy_or_404(route)
    if proxy["state"].get("capped_at"):
        raise HTTPException(status_code=409, detail=proxy["state"].get("cap_reason") or t("api.proxy_reached_cap"))
    if why := proxies.refusal(svc, routed=True, kind=(proxy.get("definition") or {}).get("kind")):
        raise HTTPException(status_code=400, detail=why)
    features = await _worker_features(worker_id)
    if "route_at_deploy" not in features:
        raise HTTPException(
            status_code=409,
            detail=t("api.worker_too_old_deploy_service"),
        )
    _require_kind_feature((proxy.get("definition") or {}).get("kind"), features)
    await _require_isolation_feature(svc, features)
    await _require_one_wireguard_tunnel(proxy, worker_id, slug, svc, routed=True)


def _acknowledge_refusal(name: str, missing: list[str], *, kept: bool = False) -> HTTPException:
    """The 400 a deploy or a copy gets without an acknowledgement it needs; the form lists ``needs``.

    ``kept``: for a route kept from its record, which names where the ticks are."""
    return HTTPException(
        status_code=400,
        detail={
            "error": "acknowledge_reduced_isolation",
            "needs": missing,
            "message": t("api.route_kept_needs_tick", name=name)
            if kept
            else t("api.lowers_isolation_tick_each", name=name),
        },
    )


async def _require_isolation_feature(svc: dict[str, Any], features: Any) -> None:
    """A service with volumes, or one that needs an acknowledgement, runs behind a proxy only on a worker that can."""
    docker_conf = svc.get("docker") or {}
    # The account risk asks a worker nothing new to run it. An older worker
    # takes it on this UI's check alone; an updated one checks the tick too, and
    # tells a dashboard older than it, which cannot send the tick, to update.
    isolation = [key for key in proxies.acknowledgements(svc) if key != "account_risk"]
    if (docker_conf.get("volumes") or isolation) and "proxied_isolation" not in features:
        raise HTTPException(
            status_code=409,
            detail=t("api.worker_too_old_isolation", name=svc.get("name") or svc.get("slug") or ""),
        )


async def _deploy_routed(
    slug: str,
    svc: dict[str, Any],
    spec: dict[str, Any],
    worker_id: int,
    proxy_id: int,
    merged_env: dict[str, Any],
    divergence: list[str],
    *,
    rename_copies: bool = False,
    expected: dict[str, str] | None = None,
    request: Request | None = None,
    acknowledged: list[str] | None = None,
    moved_mounts: list[str] | None = None,
    approve: bool = False,
) -> dict[str, Any]:
    """Deploy ``slug`` on a worker through one of the owner's proxies, never from the worker's own IP.

    The service runs as the proxy's copy of it, from its first start: the
    worker creates no direct container, and records the route so that no
    other deploy path starts it from its own IP (app/route_gate.py). Its
    device ids are the deploy's own (proxies.routed_spec), so the device the
    provider is asked to link is the one that runs. In the identity ledger
    they are the service's own copy (``1``), as on the direct path: held
    before the worker is asked, recorded once it answered, and retired with
    the deployment record (database._forget_deployment).
    """
    docker_conf = svc.get("docker") or {}
    earner = proxies.routed_spec({**spec, "moved_mounts": moved_mounts or []})
    if not spec.get("custom_image") and isinstance(docker_conf.get("image_by_arch"), dict):
        worker = await database.get_worker(worker_id) or {}
        arch_image = _image_for_arch(docker_conf, _safe_json(worker.get("system_info", "{}"), {}).get("arch"))
        if arch_image:
            earner["image"] = arch_image
    # As api_add_proxied_copy: the copy's record goes in first, under the
    # proxy's lock, so a deploy that times out is still under the cap and listed.
    # All under the copy's lock, which a removal takes too (_remove_copy): one
    # that starts meanwhile waits, so it can never finish first and leave the
    # earner this deploy makes running without its record.
    async with _proxy_copy_lock(proxy_id, worker_id, slug), _routing_now(proxy_id, worker_id, slug):
        async with _proxy_state_lock(proxy_id):
            fresh = await _proxy_or_404(proxy_id)
            if fresh["state"].get("capped_at"):
                raise HTTPException(
                    status_code=409, detail=fresh["state"].get("cap_reason") or t("api.proxy_reached_traffic_cap")
                )
            # Again under the lock the adds save under (_check_route ran before it).
            await _require_one_wireguard_tunnel(fresh, worker_id, slug, svc, routed=True)
            definition = fresh["definition"]
            had_record = any(
                c["worker_id"] == worker_id and c["slug"] == slug for c in await database.list_proxied_copies(proxy_id)
            )
            await database.save_proxied_copy(proxy_id, worker_id, slug, acknowledged, runs_alone=True)
        # As on the direct path: the ids are held before the worker can start
        # anything, and a hold that cannot be written sends nothing.
        try:
            held = await _reserve_pending_identities(slug, worker_id, 1, earner.get("env"))
        except BaseException:
            if not had_record:
                await database.delete_proxied_copy(proxy_id, worker_id, slug)
            raise
        # A redeploy is one whose record already routes it through this proxy;
        # a plain copy through it leaves a copy record too, but no such route.
        redeploy = proxies.route_of(await database.get_deployment_spec(slug, worker_id=worker_id)) == proxy_id
        acks = sorted(set(acknowledged or []))
        record = {**spec, "route": {"proxy_id": proxy_id, **({"acknowledged": acks} if acks else {})}}
        record.pop("instances", None)
        try:
            # A wallet or node identity on a spec other than the catalog's goes
            # out with the owner's approval, as on the direct path
            # (_step_up_critical); the worker checks it against this exact earner.
            # Signed by _send_worker_deploy, just before the send.
            result = await _send_worker_deploy(
                worker_id,
                slug,
                {
                    "earner": earner,
                    "proxy": proxies.worker_proxy_spec(definition),
                    "routed": True,
                    **({"acknowledged": acks} if acks else {}),
                },
                expected=(expected or {}).get(f"p{proxy_id}", "none"),
                proxy_id=proxy_id,
                definition=definition,
                timeout=180,
                sign_earner=approve,
            )
        except HTTPException as exc:
            if _outcome_unknown(exc) or _worker_error(exc) == "routed_copy_may_exist":
                # The worker may still finish it, or found the earner of a new
                # routed copy still there after the failure. The copy record
                # stays whether or not it was there before, so the earner stays
                # capped and listed, and a removal's cleanup keeps the deployment
                # record it may run under (remove_unkept_routed_deployment). A new
                # deployment gets its record too, so its route is kept and it can
                # be stopped or removed. A redeploy keeps the record it had, after
                # a timeout too: the earner may be the old one, on the old settings.
                if not redeploy:
                    await database.save_deployment(slug=slug, container_id="remote", spec=record, worker_id=worker_id)
            else:
                # The worker said no: its earner does not run, so its ids are not
                # held, and a copy record this deploy added goes again.
                await _release_pending_identities(slug, worker_id, held)
                if not had_record:
                    await database.delete_proxied_copy(proxy_id, worker_id, slug)
            raise
        container_id = str(result.get("container_id") or "remote")
        await database.save_deployment(slug=slug, container_id=container_id, spec=record, worker_id=worker_id)
        # Built from this deploy's own names, so a rename mark left from when it
        # was a copy (a direct rename while it was being removed) no longer holds.
        await database.set_proxied_copy_rename_pending(proxy_id, worker_id, slug, False)
        _forget_checked_copies(worker_id, slug)
        # The ledger follows what runs: the service's own ids, and no longer
        # those of a plain copy this proxy ran before (the worker replaced it).
        # Under the copy's lock, so a rename rebuild cannot write in between.
        try:
            await database.record_identities(
                slug, worker_id, {"1": dict(earner.get("env") or {}), f"p{int(proxy_id)}": {}}, scope="given"
            )
        except Exception:  # noqa: BLE001 - bookkeeping never fails a deploy that happened
            logger.exception("Could not record the device ids of %s on worker %s", slug, worker_id)
        # Answered: the hold ends whether or not that row was written, as on the
        # direct path: the deploy record holds the ids.
        await _release_pending_identities(slug, worker_id, held)
    await database.record_health_event(
        slug, "start", f"deployed to worker {worker_id} through proxy {proxy_id}", worker_id=worker_id, instance=1
    )
    if rename_copies:
        # A confirmed rename reaches its plain copies through other proxies too,
        # as on the direct path: rebuilt, or marked for the retry. The routed
        # copy itself was just built from the new names.
        divergence.extend(
            await _refresh_proxied_copies(slug, worker_id, svc, docker_conf, record, expected=expected, approve=approve)
        )
    metrics.record_container_lifecycle("deploy", slug)
    _spawn(_run_collection())
    exit_info = result.get("exit") if isinstance(result.get("exit"), dict) else {}
    exit_ip = egress.public_ip(exit_info.get("ip"))
    response: dict[str, Any] = {
        "status": "deployed",
        "container_id": container_id,
        "route": {
            "proxy_id": proxy_id,
            "name": definition.get("name") or "",
            "exit_ip": exit_ip,
            "country": exit_info.get("country") or None,
        },
    }
    workers = await database.list_workers()
    for w in workers:
        _parse_worker_json(w)
    if others := proxies.same_exit_copies(workers, slug, exit_ip, itself=(worker_id, proxy_id)):
        limit = egress.devices_per_ip_limit(svc)
        response["warning"] = f"{svc.get('name') or slug} already leaves from {exit_ip} on {', '.join(others)}. " + (
            "Its provider allows one device per IP, so this one earns nothing there."
            if limit == 1
            else "Devices on one IP share its bandwidth, and the provider may limit devices per IP."
        )
    if link := catalog.device_link_step(svc, merged_env):
        registered = await _register_device(slug, link["id"], merged_env)
        link["registered"] = registered is True
        link["retrying"] = registered is None
        response["device_link"] = _device_link_for(auth.get_current_user(request) if request else None, link)
    await _stamp_in_use(response, slug)
    if divergence:
        response["kept_from_previous_deployment"] = divergence
    return response


async def _routes_on(worker_id: int, slug: str) -> list[int]:
    """The proxies ``slug`` is routed through on this worker, by its last heartbeat."""
    found: set[int] = set()
    worker = await database.get_worker(worker_id)
    if worker:
        _parse_worker_json(worker)
        for entry in proxies.routed_entries(worker, slug):
            if isinstance(entry.get("proxy_id"), int):
                found.add(entry["proxy_id"])
    return sorted(found)


async def _refuse_direct_on_proxied_only(svc: dict[str, Any], slug: str, worker_id: int) -> None:
    """Refuse leaving a route on a worker set to run services only through a proxy.

    Its worker refuses the direct deploy anyway (app/route_gate.py), so asked
    here, before the routed copy is removed: otherwise the service would stop
    and lose its route for a deploy that never comes. Asked of the worker
    itself, not read from its last heartbeat: one restarted proxied-only since
    would still lose its copy. A worker that cannot say refuses too.
    """
    worker = await database.get_worker(worker_id) or {}
    box = worker.get("name") or f"worker {worker_id}"
    name = svc.get("name") or slug
    try:
        status = await _proxy_to_worker(worker_id, "GET", "/api/status")
    except HTTPException as exc:
        raise HTTPException(
            status_code=503,
            detail=t("api.could_not_ask_whether_runs", box=box, detail=exc.detail, name=name),
        ) from None
    proxied_only = status.get("proxied_only") if isinstance(status, dict) else None
    if not isinstance(proxied_only, bool):
        raise HTTPException(
            status_code=503,
            detail=t("api.did_not_say_whether_runs", box=box, name=name),
        )
    if proxied_only:
        raise HTTPException(
            status_code=403,
            detail={
                "error": "proxied_only",
                "message": t("api.runs_services_only_through_proxy", box=box, name=name),
            },
        )


async def _confirm_leave_route(
    request: Request | None, svc: dict[str, Any], slug: str, worker_id: int, password: Any
) -> None:
    """The owner's password before a routed service runs from the worker's own IP.

    Without one the answer is 403 ``step_up_required``, which the dashboard
    turns into a password prompt that names the IP the service would then show.
    """
    if request is None or not (isinstance(password, str) and password):
        worker = await database.get_worker(worker_id) or {}
        ip = egress.public_ip(_safe_json(worker.get("system_info", "{}"), {}).get("egress_ip"))
        box = worker.get("name") or f"worker {worker_id}"
        raise HTTPException(
            status_code=403,
            detail={
                "error": "step_up_required",
                "message": t(
                    "api.runs_through_proxy_running_s",
                    name=svc.get("name") or slug,
                    box=box,
                    value=f" ({ip})" if ip else "",
                ),
            },
        )
    await require_step_up(request, password, action=step_up.ACTION_LEAVE_ROUTE, target=f"{slug}|{worker_id}")


async def _remove_routed_copies(worker_id: int, slug: str, proxy_ids: list[int]) -> None:
    """Remove the routed copies of ``slug`` before it runs from the worker's own IP.

    They run the same device ids, so the direct one never starts beside them.
    Anything but a confirmed removal stops the switch: nothing is deployed.
    Each removal holds the copy's lock, as _remove_copy does: a routed
    redeploy through that proxy (_deploy_routed) then finishes first and this
    removes what it made, or starts after and the worker refuses the direct
    deploy beside it. Never a routed earner left without its copy record.
    """
    for proxy_id in proxy_ids:
        proxy = await database.get_proxy(proxy_id)
        async with _proxy_copy_lock(proxy_id, worker_id, slug):
            try:
                await _proxy_worker_call(
                    worker_id,
                    "DELETE",
                    f"/api/proxied/{slug}/{proxy_id}",
                    (proxy or {}).get("definition") or {},
                    timeout=COPY_REMOVE_TIMEOUT,
                )
            except HTTPException as exc:
                raise HTTPException(
                    status_code=409,
                    detail=t("api.copy_through_proxy_could_not", slug=slug, proxy_id=proxy_id, detail=exc.detail),
                ) from None
            await _finish_copy_removal(proxy_id, worker_id, slug, leaving_route=True)


async def _say_route_left(exc: HTTPException, svc: dict[str, Any], slug: str, proxy_ids: list[int]) -> None:
    """Make a failure after a route was left say that its routed copy is gone, and how to bring it back.

    The worker's own refusal ("nothing was deployed", "the running container
    was not touched") covers only the deploy from its own IP: the copy through
    the proxy was removed before it. The record stays without the route
    (_finish_copy_removal), and nothing of the service runs there now, so a
    deploy with the route set again is allowed. The exception keeps its type
    and status: a worker that did not answer may still start the deploy, and
    callers tell that apart (_outcome_unknown).
    """
    if not proxy_ids:
        return
    names = []
    for proxy_id in proxy_ids:
        # Best effort: a failed read must not replace the failure being explained.
        try:
            proxy = await database.get_proxy(proxy_id)
        except Exception:  # noqa: BLE001
            logger.warning("Could not read the name of proxy %s", proxy_id, exc_info=True)
            proxy = None
        names.append(((proxy or {}).get("definition") or {}).get("name") or t("app.route.proxy_n", id=proxy_id))
    detail = exc.detail.get("message") if isinstance(exc.detail, dict) else exc.detail
    key = "api.route_left_no_answer" if _outcome_unknown(exc) else "api.route_left_then_refused"
    message = t(  # i18n-keys: api.route_left_no_answer, api.route_left_then_refused
        key,
        service=svc.get("name") or slug,
        detail=str(detail or "").strip(),
        proxy=", ".join(names),
    )
    if isinstance(exc.detail, dict):
        exc.detail = {**exc.detail, "message": message, "route_left": proxy_ids}
    else:
        exc.detail = message


# Deploys in flight per (slug, key, sha256 of the value): see _device_id_claim.
_DEVICE_ID_CLAIMS: dict[tuple[str, str, str], tuple[asyncio.Lock, int]] = {}


@asynccontextmanager
async def _device_id_claim(slug: str, svc: dict[str, Any], *envs: dict[str, Any]):
    """Hold each ``per_device`` id in ``envs`` (one per copy) while one deploy checks it and records it.

    The shared-id check reads the ledger, and the row it reads is written only
    after the worker answers, which takes minutes on an image pull. Without
    this, two deploys of one id to two boxes at once both pass. Per id, so
    deploys of different ids never wait for each other; taken in sorted order,
    so two deploys that share several ids cannot each hold one. The id itself
    is never kept, only its hash (of any letter case, as identity_in_use
    compares), and an entry goes with its last holder.
    """
    keys = sorted(
        {
            (slug, key, hashlib.sha256(value.casefold().encode()).hexdigest())
            for env in envs
            for key in _per_device_keys(svc)
            if (value := str(env.get(key) or "").strip())
        }
    )
    counted: list[tuple[str, str, str]] = []
    held: list[asyncio.Lock] = []
    try:
        for key in keys:
            lock, holders = _DEVICE_ID_CLAIMS.get(key) or (asyncio.Lock(), 0)
            _DEVICE_ID_CLAIMS[key] = (lock, holders + 1)
            counted.append(key)
            await lock.acquire()
            held.append(lock)
        yield
    finally:
        for lock in reversed(held):
            lock.release()
        for key in counted:
            lock, holders = _DEVICE_ID_CLAIMS[key]
            if holders > 1:
                _DEVICE_ID_CLAIMS[key] = (lock, holders - 1)
            else:
                del _DEVICE_ID_CLAIMS[key]


def _per_device_keys(svc: dict[str, Any]) -> list[str]:
    """The env keys the catalog marks ``per_device``: the id the provider knows one device by."""
    return [
        var["key"]
        for var in (svc.get("docker") or {}).get("env") or []
        if isinstance(var, dict) and var.get("per_device") is True and not var.get("secret")
    ]


async def _refuse_shared_device_ids(slug: str, svc: dict[str, Any], env: dict[str, Any], worker_id: int) -> None:
    """Refuse, until the owner confirms, a device id that already runs on another box.

    Only the ``per_device`` keys: the id the provider knows one device by. Two
    boxes on one id look to the provider like one device on two connections,
    which it merges or bans. Answers 409 ``identity_in_use``; the dashboard
    asks once and sends the deploy again with ``allow_shared_identity``. The
    message names the boxes and the field, never the id.
    """
    for key in _per_device_keys(svc):
        value = str(env.get(key) or "").strip()
        if not value:
            continue
        others = await database.identity_in_use(slug, key, value, except_worker=worker_id)
        if not others:
            continue
        names = await _worker_names(others)
        label = catalog.identity_keys(svc).get(key, key)
        raise HTTPException(
            status_code=409,
            detail={
                "error": "identity_in_use",
                "message": t(
                    "api.already_runs_two_boxes_one",
                    label=label,
                    name=svc.get("name") or slug,
                    names=i18n.join_and(names),
                ),
            },
        )


async def _worker_names(worker_ids: list[int]) -> list[str]:
    """Display names of these workers; one that was deleted reads "a removed worker (#id)"."""
    known = {w["id"]: str(w.get("name") or f"worker {w['id']}") for w in await database.list_workers()}
    return [known.get(wid, f"a removed worker (#{wid})") for wid in worker_ids]


async def _record_deploy_identities(
    slug: str,
    worker_id: int,
    spec: dict[str, Any],
    copies: Iterable[int],
    docker_conf: dict[str, Any],
    *,
    scope: str = "copies",
    if_record: dict[str, Any] | None = None,
) -> bool:
    """Put the device names and ids these copies run with in the identity ledger.

    Each copy's own values, from the same _instance_spec the copies are deployed
    with, so the ledger shows what the provider sees; an empty ``spec`` retires
    the copies named. ``scope`` and ``if_record`` are record_identities'.
    Bookkeeping: a failure is logged and never fails a deploy that already
    happened; False says it failed, or that ``if_record`` was no longer the
    record and nothing was written, so a caller that retries tries again.
    """
    try:
        values: dict[str, dict[str, Any]] = {}
        for n in copies:
            copy_spec = spec if n == 1 or not spec else _instance_spec(spec, n, docker_conf)
            values[str(n)] = dict(copy_spec.get("env") or {})
        if await database.record_identities(slug, worker_id, values, scope=scope, if_record=if_record):
            return True
        logger.info("The deploy record of %s on worker %s moved on; its device ids are checked again", slug, worker_id)
        return False
    except Exception:  # noqa: BLE001
        logger.exception("Could not record the device ids of %s on worker %s", slug, worker_id)
        return False


def _spec_copies(spec: dict[str, Any]) -> set[int]:
    """The copies a deploy record describes: its count, or the one copy a raw deploy named."""
    own = database.spec_copy_number(spec)
    if own > 1:
        return {own}
    try:
        count = int(spec.get("instances") or 1)
    except (TypeError, ValueError):
        count = 1
    return set(range(1, max(1, min(count, 32)) + 1))


async def _record_unrecorded_copies(
    slug: str,
    worker_id: int,
    spec: dict[str, Any] | None,
    *,
    trusted: Iterable[int] = (),
    digests: Mapping[int, str] | None = None,
    have: Collection[str] | None = None,
    prior: dict[str, Any] | None = None,
    current_only: Collection[int] = (),
    if_record: dict[str, Any] | None = None,
) -> set[int] | None:
    """Record each copy with no active ledger row whose ids are proven, as its deploy derived them.

    The one path that repairs a copy whose ledger write failed. Proof is either
    ``trusted`` (the record's own copy: a record is saved only after that copy's
    deploy succeeded) or a match in ``digests``: the worker's hash of the ids a
    container really runs with (orchestrator._identity_entry) against the hash of
    the ids this record derives for that copy. A copy number alone proves
    nothing: an older copy whose replacement failed still runs older ids, and the
    record holds the count asked for, saved before the extra copies deploy. No
    proof, no row. A record of one copy (a raw deploy names ``instance``) holds
    that copy's own env. ``current_only`` copies are proven against the current
    record alone, never the spec it replaced. ``if_record`` is record_identities'.
    Bookkeeping: never raises. Returns the copies proven and written, or None
    when a write failed or found ``if_record`` no longer the record.
    """
    try:
        svc = catalog.get_service(slug)
        if not isinstance(spec, dict) or not svc or not catalog.identity_keys(svc):
            return set()
        docker_conf = svc.get("docker") or {}
        digests = digests or {}
        trusted = set(trusted)

        described = _spec_copies

        def runs(source: dict[str, Any] | None, n: int, keys: list[str]) -> bool:
            """Whether copy ``n`` of ``source`` derives the ids the worker's digest names.

            Any copy number, not only those the saved count declares: a scale-down
            saves the lower count even when a stale heartbeat kept the copy above it
            running, and _instance_spec derives from the number alone. The digest is
            the proof. A record of one copy describes only that copy.
            """
            own = database.spec_copy_number(source) if source else 0
            if not source or not 1 <= n <= 32 or (own > 1 and n != own):
                return False
            try:
                ids = (source if n == own else _instance_spec(source, n, docker_conf)).get("env")
            except ValueError:
                return False
            return any(hmac.compare_digest(catalog.identity_digest(svc, ids, k) or "", digests[n]) for k in keys)

        candidates = (trusted & described(spec)) | set(digests)
        if have is None and candidates:
            have = await database.active_identity_copies(slug, worker_id)
        # Each proven copy, with the spec it is proven to run: the current one,
        # or, for a copy whose replacement failed, the one that spec replaced.
        proven: dict[int, dict[str, Any]] = {}
        keys: list[str] | None = None
        # ``prior`` from a caller that read it before the record moved on.
        prior_read = prior is not None
        for n in sorted(c for c in candidates if str(c) not in (have or ())):
            if n in trusted:
                proven[n] = spec
                continue
            if keys is None:
                keys = await _identity_digest_keys(worker_id)
            if runs(spec, n, keys):
                proven[n] = spec
                continue
            if n in current_only:
                continue
            if not prior_read:
                prior, prior_read = await database.prior_deployment_spec(slug, worker_id), True
            if prior and runs(prior, n, keys):
                proven[n] = prior
        for source in {id(v): v for v in proven.values()}.values():
            copies = [n for n, v in proven.items() if v is source]
            own = database.spec_copy_number(source)
            if own > 1:
                env = source.get("env")
                if not await database.record_identities(
                    slug,
                    worker_id,
                    {str(own): env if isinstance(env, dict) else {}},
                    scope="given",
                    if_record=if_record,
                ):
                    return None
            elif not await _record_deploy_identities(
                slug, worker_id, source, copies, docker_conf, scope="given", if_record=if_record
            ):
                return None
        return set(proven)
    except Exception:  # noqa: BLE001
        logger.warning("Could not record the device ids of %s on worker %s", slug, worker_id, exc_info=True)
        return None


async def _identity_digest_keys(worker_id: int) -> list[str]:
    """The keys a worker's identity_digest may be keyed with: its own, and the fleet key.

    The worker keys it with the key it authenticates with, its own once
    enrolled and the fleet key before; a digest that matches under either is
    the worker's.
    """
    worker = await database.get_worker(worker_id) or {}
    cid = worker.get("client_id")
    own = await database.get_worker_key(cid) if cid else None
    return [k for k in (own, FLEET_API_KEY) if k]


def _digest_proves(svc: dict[str, Any] | None, ids: Any, digest: str | None, keys: list[str]) -> bool:
    """Whether a copy's ``digest``, keyed with one of ``keys``, is that of ``ids``."""
    return bool(svc and digest and ids) and any(
        hmac.compare_digest(catalog.identity_digest(svc, ids, k) or "", digest or "") for k in keys
    )


def _listed_copies(containers: Any, slug: str) -> set[int]:
    """The copies of ``slug`` a heartbeat lists, with a digest or without one."""
    entries = containers if isinstance(containers, list) else []
    return {
        n
        for entry in entries
        if isinstance(entry, dict) and entry.get("slug") == slug and (n := _copy_number(entry)) is not None and n >= 1
    }


def _copy_digests(containers: Any, slug: str) -> dict[int, str]:
    """The ``identity_digest`` a heartbeat reported for each copy of ``slug``, by copy number.

    A copy listed twice with two digests (a redeploy keeps the old container
    aside under the same copy until the new one runs) proves neither: left out.
    So is one also listed without a digest (a direct copy read before its
    removal beside the routed earner that replaces it, which reports none): that
    listing proves nothing, so the other digest may not be the copy's.
    """
    digests: dict[int, str] = {}
    twice: set[int] = set()
    for entry in containers if isinstance(containers, list) else []:
        if not isinstance(entry, dict) or entry.get("slug") != slug:
            continue
        n = _copy_number(entry)
        if n is None or n < 1:
            continue
        digest = entry.get("identity_digest")
        if not isinstance(digest, str) or not digest or digests.get(n, digest) != digest:
            twice.add(n)
        else:
            digests[n] = digest
    return {n: d for n, d in digests.items() if n not in twice}


async def _standing_rows(slug: str, worker_id: int, digests: Mapping[int, str]) -> tuple[set[str], set[int]]:
    """The copies of ``slug`` whose active row stands, and the copies whose row is stale.

    A row is stale when the copy's digest proves it runs other ids (a
    replacement whose write failed). It says nothing about what the copy runs,
    so the copy counts as having no row: the heartbeat, a removal and a
    replacement each record what the digest proves instead of skipping it.
    """
    active = await database.active_identity_values(slug, worker_id)
    stale: set[int] = set()
    if any(str(n) in active for n in digests):
        svc = catalog.get_service(slug)
        keys = await _identity_digest_keys(worker_id)
        stale = {
            n
            for n in digests
            if str(n) in active
            and not any(
                hmac.compare_digest(catalog.identity_digest(svc, active[str(n)], k) or "", digests[n]) for k in keys
            )
        }
    return {i for i in active if not (i.isdigit() and int(i) in stale)}, stale


async def _stored_copy_digests(worker_id: int, slug: str) -> dict[int, str]:
    """The digests of ``slug``'s copies in the worker's last stored heartbeat."""
    worker = await database.get_worker(worker_id) or {}
    return _copy_digests(_safe_json(worker.get("containers", "[]"), []), slug)


async def _stored_proxied_digests(worker_id: int, slug: str) -> dict[int, str]:
    """The digest of each proxied copy of ``slug`` in the worker's last stored heartbeat, by proxy id."""
    worker = await database.get_worker(worker_id) or {}
    info = _safe_json(worker.get("system_info", "{}"), {})
    entries = info.get("proxied") if isinstance(info, dict) else None
    digests: dict[int, str] = {}
    for entry in entries if isinstance(entries, list) else []:
        if (
            isinstance(entry, dict)
            and entry.get("slug") == slug
            and isinstance(entry.get("proxy_id"), int)
            and isinstance(entry.get("identity_digest"), str)
        ):
            digests[entry["proxy_id"]] = entry["identity_digest"]
    return digests


async def _record_proven_proxied_copy(
    slug: str,
    worker_id: int,
    copy: Mapping[str, Any],
    digest: Any,
    spec: dict[str, Any] | None,
    keys: list[str],
    *,
    if_record: dict[str, Any] | None = None,
) -> bool:
    """Record proxied copy ``copy``'s ids when its box's ``digest`` proves it runs what ``spec`` derives.

    A copy is built from the record of when it was added, and a later redeploy
    of the main copy does not rebuild it: only its box's digest of what it runs
    proves this record still derives it. A rename-pending copy was not rebuilt:
    it still runs its old ids, which the renamed record no longer derives, so a
    rebuild records it. A routed service's earner is its copy 1
    (_ledger_containers), never a copy of its own. No proof, no row.
    ``if_record`` is record_identities'. False only when that write found
    ``if_record`` no longer the record; raises on a failed read or write.
    """
    svc = catalog.get_service(slug)
    proxy_id = int(copy["proxy_id"])
    if (
        not svc
        or not isinstance(spec, dict)
        or not isinstance(digest, str)
        or not digest
        or copy.get("rename_pending")
        or proxies.route_of(spec) == proxy_id
    ):
        return True
    try:
        env = proxies.earner_spec(spec, svc.get("docker") or {}, proxy_id)["env"]
    except ValueError:
        return True
    if not _digest_proves(svc, env, digest, keys):
        return True
    return await database.record_identities(slug, worker_id, {f"p{proxy_id}": env}, scope="given", if_record=if_record)


async def _record_removed_proxied_copies(worker_id: int, slug: str, proxy_id: int | None = None) -> None:
    """Before proxied copies of ``slug`` are removed: record each with no row that its last heartbeat proves.

    ``proxy_id``'s copy, or every copy of ``slug`` on the worker. Called before
    the worker is asked, while the last heartbeat still lists the copy: by the
    time a slow removal is confirmed, it may not. The removal then retires the
    rows with the records (delete_proxied_copy, delete_proxied_copies_of), so
    the ledger keeps the ids the copies ran with and a later deploy elsewhere
    is asked about them. Written only while the service's record is the one
    read: a service removal in between (which does not take the copy's lock)
    has retired the copies, and a row written after it would stay active with
    nothing left to retire it. With no ``proxy_id`` (a service removal), each
    copy is read again under its lock: its own removal may have retired it
    meanwhile. With one, the caller holds that copy's lock (not reentrant).
    Bookkeeping: never raises.
    """
    try:
        have = await database.active_identity_copies(slug, worker_id)
        copies = [
            c
            for c in await database.list_proxied_copies(proxy_id)
            if c["worker_id"] == worker_id and c["slug"] == slug and f"p{int(c['proxy_id'])}" not in have
        ]
        if not copies:
            return
        digests = await _stored_proxied_digests(worker_id, slug)
        if not any(digests.get(int(c["proxy_id"])) for c in copies):
            return
        spec = await database.get_deployment_spec(slug, worker_id=worker_id)
        keys = await _identity_digest_keys(worker_id)
    except Exception:  # noqa: BLE001
        logger.warning("Could not read the proxied copies of %s on worker %s", slug, worker_id, exc_info=True)
        return
    for copy in copies:
        pid = int(copy["proxy_id"])
        try:
            if proxy_id is not None:
                # The caller holds this copy's lock.
                await _record_proven_proxied_copy(slug, worker_id, copy, digests.get(pid), spec, keys, if_record=spec)
                continue
            # A service removal holds no copy's lock: the copy's own removal may
            # have finished and retired its row since the read above.
            async with _proxy_copy_lock(pid, worker_id, slug):
                fresh = next(
                    (
                        c
                        for c in await database.list_proxied_copies(pid)
                        if c["worker_id"] == worker_id and c["slug"] == slug
                    ),
                    None,
                )
                if fresh is None or f"p{pid}" in await database.active_identity_copies(slug, worker_id):
                    continue
                await _record_proven_proxied_copy(slug, worker_id, fresh, digests.get(pid), spec, keys, if_record=spec)
        except Exception:  # noqa: BLE001
            logger.warning("Could not record the %s copy through proxy %s", slug, pid, exc_info=True)


async def _record_removed_copies(slug: str, worker_id: int, result: Any) -> None:
    """Before a removal retires a service's rows: record each removed copy that has none.

    The first copy goes with the service and its record is its proof. An extra
    copy needs its digest: from the worker's answer (``identity_digests``, read
    before it removed them), else from its last heartbeat. The proxied copies
    were recorded before the worker was asked (_record_removed_proxied_copies).
    """
    try:
        spec = await database.get_deployment_spec(slug, worker_id=worker_id)
        digests = await _stored_copy_digests(worker_id, slug)
        answered = result.get("identity_digests") if isinstance(result, dict) else None
        for copy, digest in (answered if isinstance(answered, dict) else {}).items():
            if str(copy).isdigit() and isinstance(digest, str):
                digests[int(copy)] = digest
        have, stale = await _standing_rows(slug, worker_id, digests)
    except Exception:  # noqa: BLE001
        logger.warning("Could not read the deploy record of %s on worker %s", slug, worker_id, exc_info=True)
        return
    await _record_unrecorded_copies(slug, worker_id, spec, trusted={1}, digests=digests, have=have, current_only=stale)


async def _record_replaced_copy(
    slug: str,
    worker_id: int,
    old_spec: dict[str, Any] | None,
    old_prior: dict[str, Any] | None,
    n: int,
    answer: Any,
    docker_conf: dict[str, Any],
) -> None:
    """A redeploy replaced copy ``n``: keep the ids the old container ran, as a removal does.

    Only for a copy with no active row that stands (its write failed and nothing
    recorded it since, _standing_rows); one whose row stands is retired by the
    new copy's own write. The worker's
    ``replaced_identity_digest`` is the proof, checked against the record the
    old container was deployed from and the spec that record replaced. Matched,
    the ids go in and are retired at once: that container is gone. Unmatched,
    nothing is written or retired, as on a heartbeat: the digest may match no
    key because the UI and the worker mark different identity keys, and the
    new copy may run the same ids, so retiring the row before its write could
    leave a running id with no row if that write failed.
    """
    digest = answer.get("replaced_identity_digest") if isinstance(answer, dict) else None
    if not isinstance(digest, str) or not isinstance(old_spec, dict):
        return
    try:
        have, _ = await _standing_rows(slug, worker_id, {n: digest})
    except Exception:  # noqa: BLE001
        logger.warning("Could not read the device ids of %s on worker %s", slug, worker_id, exc_info=True)
        return
    if str(n) in have:
        return
    proven = await _record_unrecorded_copies(slug, worker_id, old_spec, digests={n: digest}, have=have, prior=old_prior)
    if proven and n in proven:
        await _record_deploy_identities(slug, worker_id, {}, [n], docker_conf, scope="given")


# (slug, copy, container id, digest) per worker whose ledger row a heartbeat
# already found, wrote or could not prove, so a steady heartbeat reads nothing.
# Pruned to what the last heartbeat listed, so it never outgrows the fleet.
_IDENTITIES_CHECKED: dict[int, set[tuple[str, int, str, str]]] = {}
# (slug, copy) per worker that the last heartbeat listed with a digest, so the
# next one sees which copies went away (_retire_dropped_copies).
_IDENTITIES_LISTED: dict[int, set[tuple[str, int]]] = {}


# (slug, proxy id, container id, digest) per worker of the proxied copies a
# heartbeat already found, wrote or could not prove, as _IDENTITIES_CHECKED.
_PROXIED_CHECKED: dict[int, set[tuple[str, int, str, str]]] = {}


def _forget_checked_copies(worker_id: int, slug: str) -> None:
    """A new record for ``slug`` on this worker: its copies are checked again on the next heartbeat."""
    for checked in (_IDENTITIES_CHECKED, _PROXIED_CHECKED):
        if worker_id in checked:
            checked[worker_id] = {k for k in checked[worker_id] if k[0] != slug}


#: How long an unanswered deploy's ids stay claimed with no proof (database.PENDING_IDENTITY_SECONDS).
PENDING_IDENTITY_SECONDS = database.PENDING_IDENTITY_SECONDS


async def _reserve_pending_identities(
    slug: str, worker_id: int, copy: int, env: Any, *, copy_note: int | None = None
) -> tuple[str, Mapping[str, Any]] | None:
    """Before a deploy of copy ``copy`` goes to the worker: hold the ids it sends as in use on that box, unconfirmed.

    Beside the copy's own row (``u<copy>``, database.PENDING_COPY_PREFIX), not
    in it: a worker that never answers may still land it, and until a heartbeat
    shows the new ids the old container may be what still runs, so both count
    as in use there. Written first, so the hold is in the ledger before the
    worker can start anything, across a UI restart too: a write that fails
    refuses the deploy before the worker sees it (``copy_note``: the extra copy
    of a deploy whose earlier copies were already sent). A second unanswered
    deploy with other ids is held beside the first, not over it. The worker's
    answer ends the hold this created (_release_pending_identities); with none,
    _settle_pending_identities makes its ids the copy's row once a heartbeat
    proves them, keeping the hold until PENDING_IDENTITY_SECONDS pass, or
    retires it once they pass with no proof.
    """
    if not isinstance(env, Mapping):
        return None
    try:
        instance = await database.hold_pending_identities(slug, worker_id, copy, env)
    except Exception as exc:
        logger.exception("Could not record the device ids of %s on worker %s", slug, worker_id)
        copy_text = str(copy_note) if copy_note else "none"
        raise HTTPException(status_code=503, detail=t("api.device_ids_deploy_sends_could", copy=copy_text)) from exc
    return (instance, dict(env)) if instance else None


async def _release_pending_identities(slug: str, worker_id: int, held: tuple[str, Mapping[str, Any]] | None) -> None:
    """The worker answered a deploy: end the hold _reserve_pending_identities created for it.

    Called after a refusal, or once the worker confirmed the deploy. Bookkeeping:
    never raises; a hold that stays is settled by the heartbeats as an
    unanswered one is.
    """
    if held is None:
        return
    try:
        await database.release_pending_identities(slug, worker_id, *held)
    except Exception:  # noqa: BLE001
        logger.warning("Could not end the held device ids of %s on worker %s", slug, worker_id, exc_info=True)


async def _settle_pending_identities(worker_id: int, containers: Any, *, complete: bool, deadline: bool) -> None:
    """Confirm or drop the unconfirmed ids of a deploy the worker did not answer (_reserve_pending_identities).

    A copy this heartbeat lists with their digest runs them: they become its
    row, and the hold stays beside it until the worker answers or, past
    PENDING_IDENTITY_SECONDS, the deploy is over: a removal keeps the hold and
    the deploy may still land after it. Past that time, a full list retires
    them when it shows the copy gone, or running the ids its active row
    records; a copy listed
    with no digest, twice, or with one that proves neither proves nothing, so
    the hold stays. Only from a worker that ends every deploy by its deadline
    (``deadline``, its ``deploy_deadline`` feature). One without it may still be
    pulling hours later, so its holds stay until it runs a release with the
    deadline (the restart ended the old process's deploy), until the
    owner forgets the id (database.delete_identity), or until the box is
    deleted. A copy still showing its old ids proves nothing before that:
    the worker may still be pulling. Read on every heartbeat (one indexed
    SELECT), never cached: a deploy that times out during the read must still
    be settled by the next one. Bookkeeping: never raises.
    """
    try:
        pending = await database.pending_identities(worker_id)
        keys = await _identity_digest_keys(worker_id) if pending else []
        for entry in pending:
            slug, copy, env = entry["slug"], entry["copy"], entry["env"]
            svc = catalog.get_service(slug)
            digest = _copy_digests(containers, slug).get(copy)
            runs = _digest_proves(svc, env, digest, keys)
            over = deadline and entry["age"] >= PENDING_IDENTITY_SECONDS
            expired = complete and over
            if expired and not runs and copy in _listed_copies(containers, slug):
                # Listed: retired only when it proves the ids the copy's row records.
                active = await database.active_identity_values(slug, worker_id)
                expired = _digest_proves(svc, active.get(str(copy)), digest, keys)
            if runs or expired:
                await database.settle_pending_identities(slug, worker_id, entry["instance"], env, runs=runs, over=over)
                _forget_checked_copies(worker_id, slug)
    except Exception:  # noqa: BLE001
        logger.warning("Could not settle the unconfirmed device ids on worker %s", worker_id, exc_info=True)


def _ledger_containers(containers: Any, info: Mapping[str, Any]) -> Any:
    """A heartbeat's containers, with each routed service's copy as the copy 1 the ledger knows it by.

    A service routed at deploy has no container of its own: it runs as its
    copy through its route, which the worker lists under ``proxied``, flagged
    ``routed`` (worker_api._mark_routed), with the digest of the ids it runs.
    Its ledger row and its unconfirmed hold are copy 1's (_deploy_routed), so
    the same digest proof confirms or repairs them as for a direct copy. One
    listed with no digest is still listed: it may run its ids, so it proves
    nothing either way. One whose earner is missing (only its tunnel is left)
    runs nothing, so it is not listed.
    """
    if not isinstance(containers, list):
        return containers
    proxied = info.get("proxied")
    entries = proxied if isinstance(proxied, list) else []
    routed = [
        {
            "slug": entry["slug"],
            "instance": 1,
            "container_id": str(entry.get("container_id") or ""),
            "identity_digest": entry.get("identity_digest"),
        }
        for entry in entries
        if isinstance(entry, dict)
        and entry.get("routed") is True
        and isinstance(entry.get("slug"), str)
        and entry.get("status") != "missing"
    ]
    return containers + routed if routed else containers


async def _reconcile_running_identities(
    worker_id: int, containers: Any, *, complete: bool = True, deadline: bool = False
) -> None:
    """Make the ledger match the ids a heartbeat proves each copy runs.

    A copy whose ledger write failed at deploy still runs, so its box reports
    it with the digest of the ids it runs with. A copy with no active row gets
    one when the digest proves its ids. A copy whose active row is not what it
    runs (a replacement whose write failed) has that row retired and the ids it
    runs recorded, but only when the current record proves them; unproven, the
    row stays, and the copy is checked again once its record, container or
    digest changes. An extra copy above the record's count that a heartbeat
    stops listing is retired (_retire_dropped_copies). Only a copy with a
    digest counts: an older worker sends none. ``complete`` False (the box could
    not list every container) keeps the repair and skips the retirement: a
    copy the list leaves out may still run. One indexed read per service on a
    container not seen before, and a write only on a proven miss.
    """
    await _settle_pending_identities(worker_id, containers, complete=complete, deadline=deadline)
    listed: set[tuple[str, int, str, str]] = set()
    present: set[tuple[str, int]] = set()
    for entry in containers if isinstance(containers, list) else []:
        if not isinstance(entry, dict) or not isinstance(entry.get("slug"), str):
            continue
        n = _copy_number(entry)
        digest = entry.get("identity_digest")
        if n is not None and n >= 1:
            present.add((entry["slug"], n))
        if n is not None and n >= 1 and isinstance(digest, str) and digest:
            listed.add((entry["slug"], n, str(entry.get("container_id") or ""), digest))
    checked = _IDENTITIES_CHECKED.get(worker_id, set()) & listed
    _IDENTITIES_CHECKED[worker_id] = checked
    copies = {(slug, n) for slug, n, _, _ in listed}
    previous = _IDENTITIES_LISTED.get(worker_id)
    if not complete:
        # Nothing is gone, and the last full list stays what the next one
        # compares against, with what this one lists: a copy it proves again
        # (a late list from before a scale-down) is gone once a full one leaves it out.
        if previous is not None:
            _IDENTITIES_LISTED[worker_id] = previous | copies
        previous = set()
    elif previous is None:
        # The first heartbeat since the UI started: what the last one listed is
        # gone with the process, so the extra copies the ledger holds active
        # stand in for it, of every service, listed now or not. Otherwise a
        # copy a scale-down removed, brought back by a heartbeat or the startup
        # backfill just before a restart, would stay active for good. One read,
        # once per worker.
        previous = await database.active_extra_copies(worker_id)
    gone = previous - present
    if complete:
        _IDENTITIES_LISTED[worker_id] = copies
    for slug in sorted({slug for slug, n in gone if n > 1}):
        dropped = {n for s, n in gone if s == slug}
        if not await _retire_dropped_copies(slug, worker_id, dropped):
            # Kept as listed, so the next heartbeat tries again.
            _IDENTITIES_LISTED[worker_id] = _IDENTITIES_LISTED.get(worker_id, set()) | {(slug, n) for n in dropped}
    fresh: dict[str, set[tuple[str, int, str, str]]] = {}
    for key in listed - checked:
        fresh.setdefault(key[0], set()).add(key)
    for slug, keys in fresh.items():
        # A copy listed twice with two digests is left for a later heartbeat.
        digests = {n: d for n, d in _copy_digests(containers, slug).items() if any(k[1] == n for k in keys)}
        keys = {k for k in keys if k[1] in digests}
        if not digests:
            continue
        have, stale = await _standing_rows(slug, worker_id, digests)
        if all(str(n) in have for n in digests):
            checked.update(keys)
            continue
        spec = await database.get_deployment_spec(slug, worker_id=worker_id)
        # Checked, with a record or not: until the record changes
        # (_forget_checked_copies, which a deploy that is still saving it also
        # calls) or the container or its digest does, nothing could prove it
        # otherwise, so a digest that never matches (a UI and a worker whose
        # catalogs mark other identity keys, or a copy with no record) costs one
        # read, not one per heartbeat. The write holds only while ``spec`` is
        # still the record: a removal in between keeps the ids it retired.
        if spec is not None:
            proven = await _record_unrecorded_copies(
                slug, worker_id, spec, digests=digests, have=have, current_only=stale, if_record=spec
            )
            if proven is None:
                continue
        checked.update(keys)


async def _reconcile_proxied_identities(worker_id: int, info: Mapping[str, Any]) -> None:
    """Record each proxied copy a heartbeat proves runs ids the ledger has no active row for.

    The same proof as the startup backfill (_record_proven_proxied_copy), from
    the digest the box reports for each copy under ``proxied``. A routed
    service is its copy 1 and is checked with the containers
    (_ledger_containers). A copy whose removal or deploy holds its lock is
    left for the next heartbeat; under the lock, its record is read again, so a
    removal that finished meanwhile keeps the ids it retired. A copy whose
    removal waits for its worker still runs until it confirms: it is recorded,
    and the removal retires the row. A copy found, written or not proven is not
    read again until its container, its digest or the record changes
    (_forget_checked_copies). Only copies recorded on this worker are read,
    once per heartbeat (as _account_proxy_traffic): an entry with no record
    costs no lock and no read. Bookkeeping: never raises.
    """
    entries = info.get("proxied")
    listed = {
        (e["slug"], e["proxy_id"], str(e.get("container_id") or ""), e["identity_digest"])
        for e in (entries if isinstance(entries, list) else [])
        if isinstance(e, dict)
        and e.get("routed") is not True
        and isinstance(e.get("slug"), str)
        and isinstance(e.get("proxy_id"), int)
        and not isinstance(e.get("proxy_id"), bool)
        and isinstance(e.get("identity_digest"), str)
        and e["identity_digest"]
    }
    checked = _PROXIED_CHECKED.get(worker_id, set()) & listed
    _PROXIED_CHECKED[worker_id] = checked
    unchecked = listed - checked
    if not unchecked:
        return
    try:
        recorded = {
            (c["proxy_id"], c["slug"]) for c in await database.list_proxied_copies() if c["worker_id"] == worker_id
        }
    except Exception:  # noqa: BLE001
        logger.warning("Could not read the proxied copies of worker %s", worker_id, exc_info=True)
        return
    keys: list[str] | None = None
    for key in sorted(unchecked):
        slug, proxy_id, _, digest = key
        if (proxy_id, slug) not in recorded:
            continue
        try:
            lock = _proxy_copy_lock(proxy_id, worker_id, slug)
            if lock.locked():
                continue
            async with lock:
                copy = next(
                    (
                        c
                        for c in await database.list_proxied_copies(proxy_id)
                        if c["worker_id"] == worker_id and c["slug"] == slug
                    ),
                    None,
                )
                if copy is None or f"p{proxy_id}" in await database.active_identity_copies(slug, worker_id):
                    checked.add(key)
                    continue
                spec = await database.get_deployment_spec(slug, worker_id=worker_id)
                if keys is None:
                    keys = await _identity_digest_keys(worker_id)
                if await _record_proven_proxied_copy(slug, worker_id, copy, digest, spec, keys, if_record=spec):
                    checked.add(key)
        except Exception:  # noqa: BLE001
            logger.warning("Could not check the %s copy through proxy %s", slug, proxy_id, exc_info=True)


async def _retire_dropped_copies(slug: str, worker_id: int, gone: set[int]) -> bool:
    """Retire the rows of extra copies the last heartbeat listed and this one does not, above the record's count.

    A heartbeat built before a scale-down's DELETE can arrive after it and
    prove the removed copy again (any copy number is proven by its digest).
    Once a heartbeat no longer lists it, and the record does not describe it,
    nothing runs it. A copy the record describes is never retired here: one
    missing from one heartbeat may be in a replacement. Should the copy come
    back, the next heartbeat that lists it proves it again. Bookkeeping: never
    raises; False says a read or the write failed.
    """
    try:
        spec = await database.get_deployment_spec(slug, worker_id=worker_id)
        if spec is None:
            return True
        drop = sorted(n for n in gone if n > 1 and n not in _spec_copies(spec))
        have = await database.active_identity_copies(slug, worker_id) if drop else set()
        drop = [n for n in drop if str(n) in have]
        # Only while ``spec`` is still the record: a deploy in between may have
        # raised the count and recorded these copies again.
        return not drop or await _record_deploy_identities(slug, worker_id, {}, drop, {}, scope="given", if_record=spec)
    except Exception:  # noqa: BLE001
        logger.warning("Could not retire the removed copies of %s on worker %s", slug, worker_id, exc_info=True)
        return False


async def _backfill_identities() -> None:
    """Put the device ids of deployments from before the ledger in it, once.

    Run at startup. Each copy of a deploy record with no active ledger row gets
    recorded as a deploy would; a copy that has rows is left alone, so this is
    idempotent and never overrides what a deploy recorded. A proxied copy with
    no row is recorded from the same derivation its deploy used, once its box's
    last heartbeat proves it runs those ids (proxy_tunnel.status's digest); a
    worker too old to send one leaves it to the copy's next rebuild.
    """
    try:
        targets = await database.identity_backfill_specs()
    except Exception:  # noqa: BLE001 - bookkeeping never stops a start
        logger.exception("Could not read the deploy records for the identity ledger")
        return
    proxied: list[dict[str, Any]] = []
    try:
        proxied = await database.list_proxied_copies()
    except Exception:  # noqa: BLE001
        logger.exception("Could not read the proxied copies for the identity ledger")
    for target in targets:
        slug, worker_id, spec, have = target["slug"], target["worker_id"], target["spec"], target["instances"]
        svc = catalog.get_service(slug)
        if not svc or not catalog.identity_keys(svc):
            continue
        # The record's own copy ran: its record is saved after its deploy. An
        # extra copy needs the proof the heartbeat gives (_record_unrecorded_copies);
        # one with none yet is written by a later heartbeat.
        try:
            digests = await _stored_copy_digests(worker_id, slug)
        except Exception:  # noqa: BLE001
            logger.warning("Could not read the copies of %s that run", slug, exc_info=True)
            digests = {}
        # Only the copies the record describes: the stored heartbeat may predate
        # a scale-down that removed and retired a copy above the count. One that
        # still runs there is proven by the next heartbeat instead.
        digests = {n: d for n, d in digests.items() if n in _spec_copies(spec)}
        await _record_unrecorded_copies(
            slug, worker_id, spec, trusted={database.spec_copy_number(spec)}, digests=digests, have=have
        )
        proxied_digests: dict[int, str] | None = None
        keys: list[str] = []
        for copy in proxied:
            if (copy.get("slug"), copy.get("worker_id")) != (slug, worker_id) or f"p{copy['proxy_id']}" in have:
                continue
            try:
                if proxied_digests is None:
                    proxied_digests = await _stored_proxied_digests(worker_id, slug)
                    keys = await _identity_digest_keys(worker_id)
                reported = proxied_digests.get(int(copy["proxy_id"]))
                await _record_proven_proxied_copy(slug, worker_id, copy, reported, spec, keys)
            except Exception:  # noqa: BLE001
                logger.warning(
                    "Could not record the %s copy through proxy %s", slug, copy.get("proxy_id"), exc_info=True
                )


async def _step_up_critical(
    request: Request | None,
    slug: str,
    svc: dict[str, Any],
    custom_image: str,
    password: Any,
    *,
    device_id: bool = False,
) -> bool:
    """Whether this deploy goes out with a signed approval, after the password check.

    Only for a service whose YAML declares ``critical_volumes``, as on the
    worker. A custom image always needs the password: no password answers 403
    ``step_up_required``, which the dashboard turns into a password prompt and
    a retry. Anything else the worker may still find different from its own
    catalog (an env key the catalog does not declare, or a UI and a worker on
    different releases with different pinned images or commands); the worker
    then answers ``step_up_required`` itself, and the retry carries the
    password, so a password in the request is checked and the spec signed
    whatever the reason.

    ``device_id``: this deploy moves a recorded ``per_device`` id to an image
    the caller just chose. That needs the password too, checked here only: the
    worker has nothing to check, so nothing is signed.
    """
    critical = not svc.get("custom") and bool(catalog.critical_volume_targets(slug))
    if not critical and not device_id:
        return False
    has_password = isinstance(password, str) and bool(password)
    if not has_password and not custom_image:
        return False
    if request is None or not has_password:
        raise HTTPException(
            status_code=403,
            detail={
                "error": "step_up_required",
                "message": (
                    t("api.running_another_image_identity", name=svc.get("name") or slug)
                    if critical
                    else t("api.running_another_image_device_id", name=svc.get("name") or slug)
                ),
            },
        )
    image = custom_image or (svc.get("docker") or {}).get("image") or ""
    await require_step_up(request, password, action=step_up.ACTION_CUSTOM_IMAGE, target=f"{slug}|{image}")
    return critical


async def _approve_spec(worker_id: int, slug: str, spec: dict[str, Any]) -> dict[str, Any]:
    """``spec`` with the signed approval the worker checks, keyed with that worker's own key.

    Signed over the exact spec sent (step_up.deploy_target), so it is minted
    last, per request: each copy gets its own and none is ever recorded. A
    worker still on the shared fleet key cannot check one, so it is refused here.
    """
    target = step_up.deploy_target(
        slug, spec.get("image") or "", spec.get("command"), spec.get("env"), spec.get("volumes")
    )
    return {**spec, "approval": await _sign_for_worker(worker_id, step_up.ACTION_CUSTOM_IMAGE, target)}


async def _sign_for_worker(worker_id: int, action: str, target: str) -> str:
    """A step-up approval for ``action`` on ``target``, keyed with that worker's own key."""
    worker = await database.get_worker(worker_id) or {}
    key = await _confirmed_worker_key(worker.get("client_id") or "")
    if not key:
        raise HTTPException(
            status_code=409,
            detail=t("api.worker_has_not_finished_enrolling"),
        )
    return step_up.sign(key, action, target)


async def _audit_worker_refusal(request: Request | None, exc: HTTPException, slug: str, worker_id: int) -> None:
    """Write a worker's critical-volume or step-up refusal to the audit table."""
    detail = exc.detail if isinstance(exc.detail, dict) else {}
    error = detail.get("error")
    if error not in ("critical_volume_mount", "step_up_required", "step_up_rejected", "route_locked", "proxied_only"):
        return
    actor = auth.get_current_user(request) if request is not None else None
    await _audit(
        "deploy", slug, f"refused: {error}", actor=actor, worker_id=worker_id, detail=str(detail.get("message"))
    )


async def _audit(action: str, target: str, outcome: str, **kwargs: Any) -> None:
    """One audit row for something that already happened, or a log line when it cannot be written.

    Best effort on purpose: the action (a refusal, a removal, a reveal) has
    happened, and a database hiccup must not turn it into an error. The step-up
    itself (deps.require_step_up) writes its rows without this, so a failed
    write there stops the action instead.
    """
    try:
        await database.add_audit_event(action, target, outcome, **kwargs)
    except Exception:  # noqa: BLE001
        logger.exception("Could not write the audit row %s %s %s", action, target, outcome)


def fence_gated_ports(docker_conf: dict[str, Any], env: dict[str, Any]) -> dict[str, Any]:
    """The ports of a fence-gated service, always from the catalog and the env.

    The catalog's static ports, the WebUI port on each address ``ui_port.env``
    lists (one binding, or several), and the UDP range ``udp_port_range.env``
    names, published 1:1. Raises ValueError naming what is wrong.
    """
    ports: dict[str, Any] = {}
    for mapping in docker_conf.get("ports") or []:
        key, binding = catalog.parse_port(mapping)
        ports[key] = binding
    ui = docker_conf.get("ui_port")
    if isinstance(ui, dict):
        bindings = catalog.ui_bindings(str(env.get(ui["env"]) or "127.0.0.1"), int(ui["port"]))
        # One binding travels as [address, port], which every worker reads; a
        # list of them only to a worker that can publish one port several times.
        ports[f"{int(ui['port'])}/tcp"] = bindings[0] if len(bindings) == 1 else bindings
    rng = docker_conf.get("udp_port_range")
    if isinstance(rng, dict):
        ports.update(
            catalog.expand_udp_range(str(env.get(rng["env"]) or ""), int(rng.get("max_ports") or catalog.MAX_UDP_PORTS))
        )
    return ports


async def _fence_gated_spec(
    spec: dict[str, Any],
    docker_conf: dict[str, Any],
    env: dict[str, Any],
    worker_id: int,
    slug: str,
    divergence: list[str],
    custom_image: str,
) -> dict[str, Any]:
    """Where a fence-gated service's network namespace lives is the catalog's alone.

    The record wins for an ordinary service's network mode and ports, so a
    redeploy reproduces them. Here they are the fence: a node recorded on the
    host network (every Mysterium through 2.0.6) must move onto the fenced
    bridge on its next redeploy, with its ports rebuilt for it, or the redeploy
    would carry NET_ADMIN back into the host's namespace. The identity volume is
    a mount, so it is kept as before.
    """
    if custom_image:
        raise HTTPException(
            status_code=400,
            detail=t("api.runs_only_image_catalog_pins", slug=slug),
        )
    if "fence_gated" not in await _worker_features(worker_id):
        raise HTTPException(
            status_code=409,
            detail=(t("api.worker_too_old_run_behind", slug=slug)),
        )
    try:
        ports = fence_gated_ports(docker_conf, env)
    except ValueError as exc:
        # Refused before the worker is asked: a node already running keeps
        # running as it is, whatever range it has.
        raise HTTPException(
            status_code=400,
            detail=t("api.invalid_value_nothing_deployed_running", slug=slug, exc=exc),
        ) from None
    merged = dict(spec)
    # The record's network mode and ports do not win here, so saying they were kept would be false.
    divergence[:] = [d for d in divergence if not d.startswith(("network_mode: keeping", "ports: keeping"))]
    if (merged.get("network_mode") or None) != (docker_conf.get("network_mode") or None):
        divergence.append("network_mode: moving to the fenced bridge the catalog declares now")
    merged["network_mode"] = docker_conf.get("network_mode") or None
    merged["ports"] = ports
    return merged


def _merge_recorded_spec(
    catalog_spec: dict[str, Any],
    recorded: dict[str, Any],
    user_env: dict[str, str],
    volume_env_keys_by_target: dict[str, set[str]] | None = None,
) -> tuple[dict[str, Any], list[str]]:
    """Rebuild an EXISTING deployment from what it actually ran.

    The catalog describes what a NEW deployment looks like. It does not describe
    what this one looks like: the running container may sit on a bind mount
    where the catalog declares a named volume, or on a host path that only
    existed because of an env substitution. Rebuilding from the catalog silently
    produces a different container, and the worker destroys the old one before
    anything can compare them - which is how a node identity gets orphaned.

    So for an existing service the record wins, with deliberate exceptions:
    the image, the capabilities and the command always come from the catalog
    (otherwise upgrades and fixes to them could never land; the command is
    filled by the caller, from the env merged here), and anything the user
    explicitly typed on this deploy wins over the stored value (otherwise a
    credential could never be corrected).

    Returns the merged spec and a list of human-readable divergences, which are
    information for the operator rather than something to resolve silently.
    """
    merged = dict(catalog_spec)
    divergence: list[str] = []

    # Ports define the container's identity on the network. Reproduce them.
    stored_ports = recorded.get("ports")
    if stored_ports:
        if stored_ports != catalog_spec.get("ports"):
            divergence.append(
                "ports: keeping the ports this service was deployed with; the catalog now declares different ports"
            )
        merged["ports"] = stored_ports

    # Mounts are decided PER MOUNT, not for the volumes block as a whole.
    #
    # If the operator typed a value this deploy that the catalog substitutes into
    # a host path - Storj's ${IDENTITY_DIR}, say - they are moving that data on
    # purpose and the new path wins. Every OTHER mount is still reproduced from
    # the record: a service can have several independent path variables (Storj
    # has IDENTITY_DIR and STORAGE_DIR), and supplying one must not silently
    # reset the others.
    #
    # The trigger is the volume-substituting keys alone. Retyping a password must
    # never cost a service its mounts, which is the bug this function exists to
    # fix in the first place.
    stored_volumes = recorded.get("volumes")
    if stored_volumes:
        by_target = volume_env_keys_by_target or {}
        catalog_volumes = catalog_spec.get("volumes") or {}
        catalog_by_target = {spec.get("bind"): (host, spec) for host, spec in catalog_volumes.items()}
        recorded_targets = {spec.get("bind") for spec in stored_volumes.values()}

        merged_volumes: dict[str, Any] = {}
        moved: list[str] = []
        kept = False

        for host, spec in stored_volumes.items():
            target = spec.get("bind")
            if set(user_env) & by_target.get(target, set()):
                new_host, new_spec = catalog_by_target.get(target, (host, spec))
                merged_volumes[new_host] = new_spec
                moved.append(target)
            else:
                merged_volumes[host] = spec
                if catalog_by_target.get(target, (host, spec)) != (host, spec):
                    kept = True

        # Mounts the catalog has added since this service was deployed.
        for target, (host, spec) in catalog_by_target.items():
            if target not in recorded_targets:
                merged_volumes[host] = spec

        if moved:
            divergence.append(f"mounts: using the paths you supplied this deploy for {', '.join(sorted(moved))}")
        if kept:
            divergence.append(
                "mounts: keeping the mounts this service was deployed with; the catalog now declares different mounts"
            )
        merged["volumes"] = merged_volumes

    # Runtime shape that the catalog may since have changed underneath a
    # running service. hostname is included because several bandwidth services
    # key their device identity to the container hostname: on a redeploy where
    # the operator leaves the hostname field empty, catalog_spec["hostname"] is
    # None, and rebuilding from that would silently give the service a new
    # identity. As with env, a hostname the operator typed THIS deploy still
    # wins - a non-empty catalog_spec value is what they just asked for.
    # command is not here: the caller rebuilds it from the catalog template and
    # the merged env, and reports the change itself (see api_deploy).
    for field in ("network_mode",):
        if field in recorded and recorded.get(field) != catalog_spec.get(field):
            divergence.append(f"{field}: keeping the deployed value")
            merged[field] = recorded[field]

    # cap_add is NOT reproduced from the record; like the image, it comes from
    # the catalog. Capabilities carry no deployment identity, the operator cannot
    # set them, and the worker only accepts what its own catalog declares for the
    # slug. Recorded-wins made a capability fix unreachable for every deployed
    # service: mysterium gained SETUID/SETGID in the catalog and a redeploy kept
    # rebuilding the container with the list that was broken. It failed the other
    # way too, since a capability the catalog had dropped came back from the record
    # and the worker refused the deploy.
    def _caps(spec: dict[str, Any]) -> set[str]:
        return {str(cap).upper() for cap in spec.get("cap_add") or []}

    if "cap_add" in recorded and _caps(recorded) != _caps(catalog_spec):
        divergence.append("cap_add: using the capabilities the catalog declares now, not the ones it was deployed with")

    # resources: the catalog wins for every key it declares, like cap_add and the
    # command. Nobody types a limit (the deploy form and DeployRequest have no
    # field for one), so a recorded limit is only an older catalog value, and
    # the catalog is where a limit gets fixed. Recorded-wins kept every such
    # fix away from deployed services: EarnFM's cap went from 128m to 256m after
    # the kernel killed it at 128m, and a redeploy kept 128m; before that a new
    # key (cpu_shares) never landed, and the only escape was remove-and-redeploy,
    # which for storj is the identity-loss operation the recorded spec exists
    # to prevent. A key only the record has (the catalog dropped it) is kept, so
    # a cap is never removed silently. CashPilot-Desktop applies the catalog's
    # limits on every deploy too.
    stored_res = recorded.get("resources")
    if isinstance(stored_res, dict):
        catalog_res = catalog_spec.get("resources")
        catalog_res = catalog_res if isinstance(catalog_res, dict) else {}
        merged_res = {**stored_res, **catalog_res}
        if any(k in catalog_res and stored_res[k] != catalog_res[k] for k in stored_res):
            divergence.append("resources: using the limits the catalog declares now, not the ones it was deployed with")
        if any(k not in catalog_res for k in stored_res):
            divergence.append("resources: keeping a limit the catalog no longer declares")
        if merged_res:
            merged["resources"] = merged_res

    stored_hostname = recorded.get("hostname")
    if stored_hostname and not catalog_spec.get("hostname") and stored_hostname != catalog_spec.get("hostname"):
        divergence.append("hostname: keeping the hostname this service was deployed with")
        merged["hostname"] = stored_hostname

    # env: catalog defaults provide any newly added keys, the record provides
    # what this deployment actually used, and an explicit entry from the user
    # overrides both.
    stored_env = recorded.get("env")
    if isinstance(stored_env, dict):
        env = dict(catalog_spec.get("env") or {})
        for key, value in stored_env.items():
            if key not in user_env:
                env[key] = value
        merged["env"] = env

    return merged, divergence


# The stop/restart/remove lifecycle actions each have two public routes — the flat
# /api/{action}/{slug} and the service-scoped /api/services/{slug}/... — with identical
# behavior. Both sets of routes delegate to these helpers so the writer-guard, worker
# resolution, proxy, and bookkeeping live in exactly one place per action.
async def _seed_to_keep(slug: str, worker_id: int, *, delete_volumes: bool) -> str | None:
    """The wallet seed key a removal from a Desktop keeps the phrase of, or None.

    Read before the worker is asked: a worker row deleted while the removal
    runs must not make its phrase look like a Docker worker's."""
    seed_key = wallet_seed.seed_key(catalog.get_service(slug))
    return seed_key if seed_key and not delete_volumes and await _worker_is_desktop(worker_id) else None


async def _forget_removed_deployment(slug: str, worker_id: int, *, keep_wallet_seed: str | None) -> None:
    if keep_wallet_seed:
        await database.remove_deployment(slug, worker_id=worker_id, keep_wallet_seed=keep_wallet_seed)
    else:
        await database.remove_deployment(slug, worker_id=worker_id)


async def _route_on(worker_id: int, slug: str) -> int | None:
    """The proxy ``slug`` is routed through on this worker by its record, or None."""
    try:
        return proxies.route_of(await database.get_deployment_spec(slug, worker_id=worker_id))
    except Exception as exc:  # noqa: BLE001 - only asked after a 404, which then stands
        logger.warning("Could not read the route of %s on worker %s: %s", slug, worker_id, exc)
        return None


async def _or_routed(
    worker_id: int,
    slug: str,
    instance: int,
    direct: Callable[[], Awaitable[Any]],
    routed: Callable[[int], Awaitable[Any]],
) -> Any:
    """``direct()``, or ``routed(proxy_id)`` when the worker has no such container and the service is routed.

    A service routed through a proxy at deploy has no container of its own on
    the worker: its proxied copy is the service, and the worker's container
    routes answer 404 for it. Its buttons then act on that copy, with the
    proxy's current settings and its traffic cap, as the Proxies page does.
    """
    try:
        return await direct()
    except HTTPException as exc:
        if exc.status_code != 404 or instance != 1:
            raise
        proxy_id = await _route_on(worker_id, slug)
        if proxy_id is None:
            raise
    return await routed(proxy_id)


async def _routed_command(worker_id: int, slug: str, command: str, proxy_id: int) -> dict[str, Any]:
    """Stop, start or restart a routed service through its proxied copy."""
    if command == "restart":
        try:
            return await _restart_proxied(proxy_id, worker_id, slug, report_stopped=True)
        except HTTPException as exc:
            if exc.status_code != 409 or _worker_error(exc) != "proxied_copy_stopped":
                raise
        command = "start"
    try:
        return await _proxied_command(proxy_id, worker_id, slug, command)
    except HTTPException as exc:
        if command != "start" or not _start_needs_approval(exc):
            raise
        # Only the Fleet page can show the containers and send the owner's approval.
        # A redeploy would recreate the copy, which is what this refusal protects.
        raise HTTPException(
            status_code=409,
            detail=t("api.starting_would_replace_container_worker", slug=slug),
        ) from None


async def _remove_routed(worker_id: int, slug: str) -> dict[str, Any]:
    """Remove a routed service: every proxied copy of it on the worker, as a direct removal does."""
    removed: list[str] = []
    pending: list[int] = []
    route = await _route_on(worker_id, slug)
    copies = [c for c in await database.list_proxied_copies() if c["worker_id"] == worker_id and c["slug"] == slug]
    # The copy through the route goes last: its confirmation drops the record
    # only once no other copy is still being removed (_finish_copy_removal),
    # so the others are already marked or gone by then.
    for copy in sorted(copies, key=lambda c: c["proxy_id"] == route):
        result = await _remove_copy(copy["proxy_id"], worker_id, slug)
        if isinstance(result, JSONResponse):
            pending.append(copy["proxy_id"])
        elif isinstance(result, dict):
            removed += [str(c) for c in result.get("containers") or []]
    out: dict[str, Any] = {"status": "removed", "containers": removed}
    if pending:
        out["status"] = "removing"
        out["note"] = (
            "The worker has not confirmed yet. CashPilotClub asks it again with each of its heartbeats and drops "
            "the copy once it confirms."
        )
    return out


async def _svc_stop(request: Request, slug: str, worker_id: int | None, instance: int = 1) -> dict[str, Any]:
    _require_writer(request)
    worker_id = await _resolve_worker_id(worker_id)
    key = (slug, worker_id, instance)
    async with _copy_lock(key):
        _owner_stopped_at[key] = time.time()
        result = await _or_routed(
            worker_id,
            slug,
            instance,
            lambda: _proxy_worker_command(worker_id, "stop", slug, instance=instance),
            lambda pid: _routed_command(worker_id, slug, "stop", pid),
        )
    await database.record_health_event(slug, "stop", worker_id=worker_id, instance=instance)
    metrics.record_container_lifecycle("stop", slug)
    return result


async def _command_and_record(worker_id: int, command: str, slug: str, instance: int) -> dict[str, Any]:
    """Start or restart one copy and record it, also when the worker may have done it unanswered.

    A 504 means the worker got the request and did not answer in time. A start
    it carried out must still replace the copy's older stop, or a later crash of
    that copy is never alerted.
    """
    try:
        result = await _or_routed(
            worker_id,
            slug,
            instance,
            lambda: _proxy_worker_command(worker_id, command, slug, instance=instance),
            lambda pid: _routed_command(worker_id, slug, command, pid),
        )
    except HTTPException as exc:
        if exc.status_code == 504:
            await database.record_health_event(slug, command, worker_id=worker_id, instance=instance)
        raise
    await database.record_health_event(slug, command, worker_id=worker_id, instance=instance)
    return result


async def _svc_restart(request: Request, slug: str, worker_id: int | None, instance: int = 1) -> dict[str, Any]:
    _require_writer(request)
    worker_id = await _resolve_worker_id(worker_id)
    result = await _command_and_record(worker_id, "restart", slug, instance)
    metrics.record_container_lifecycle("restart", slug)
    return result


async def _confirm_critical_delete(request: Request, slug: str, worker_id: int) -> None:
    """The owner's password before a node identity or wallet on ``worker_id`` is deleted for good.

    Restoring one (which only creates) already asks for it; destroying one must
    not be the easier action for a stolen session. The password comes in the
    JSON body as ``step_up_password``. Without one the answer is 403
    ``step_up_required``, which the dashboard turns into a password prompt; the
    step-up writes its own audit row (deps.require_step_up).
    """
    try:
        body = await request.json()
    except Exception:  # noqa: BLE001 - no body, or not JSON: no password
        body = None
    password = body.get("step_up_password") if isinstance(body, dict) else None
    if not isinstance(password, str) or not password:
        worker = await database.get_worker(worker_id) or {}
        box = worker.get("name") or f"worker {worker_id}"
        raise HTTPException(
            status_code=403,
            detail={
                "error": "step_up_required",
                "message": t("api.deleting_data_destroys_any_node", slug=slug, box=box),
            },
        )
    await require_step_up(request, password, action=step_up.ACTION_DELETE_CRITICAL, target=f"{slug}|{worker_id}")


async def _svc_remove(
    request: Request,
    slug: str,
    worker_id: int | None,
    delete_volumes: bool,
    allow_delete_critical: bool = False,
    only_if_restore_unfinished: bool = False,
    critical_set: str | None = None,
) -> dict[str, Any]:
    _require_writer(request)
    if allow_delete_critical:
        # Overriding the critical-volume guard destroys state with no server-side
        # copy - a node identity, a generated wallet. Deploying already requires
        # owner; permanently destroying the money must not be the easier action.
        _require_owner(request)
    worker_id = await _resolve_worker_id(worker_id)
    approval: dict[str, str] | None = None
    if not (delete_volumes and allow_delete_critical):
        critical_set = None
    if delete_volumes and allow_delete_critical:
        await _confirm_critical_delete(request, slug, worker_id)
        # The worker checks this too (worker_api._check_critical_delete_approval),
        # so its own key, not the shared fleet key, is what lets the delete go.
        # critical_set, the volumes the owner reviewed in the worker's refusal,
        # is in the approval: the worker deletes those or nothing.
        client_id = (await database.get_worker(worker_id) or {}).get("client_id") or ""
        approval = {
            step_up.APPROVAL_HEADER: await _sign_for_worker(
                worker_id, step_up.ACTION_DELETE_CRITICAL, step_up.delete_target(slug, client_id, critical_set)
            )
        }
    params: dict[str, str] | None = None
    if delete_volumes:
        params = {"delete_volumes": "true"}
        if allow_delete_critical:
            params["allow_delete_critical"] = "true"
        if critical_set is not None:
            params["critical_set"] = critical_set
    if only_if_restore_unfinished:
        # The delete the owner agreed to is of a partial restore: the worker
        # refuses it once that restore is gone (a later one may have succeeded).
        params = {**(params or {}), "only_if_restore_unfinished": "true"}
    keep_wallet_seed = await _seed_to_keep(slug, worker_id, delete_volumes=delete_volumes)
    # Before the worker is asked: once it removes the proxied copies, its next
    # heartbeat no longer lists them to prove their ids. A failed removal
    # leaves them running, so the rows this writes stay right.
    await _record_removed_proxied_copies(worker_id, slug)
    try:
        result = await _proxy_worker_command(worker_id, "remove", slug, params=params, headers=approval)
    except HTTPException as exc:
        if isinstance(exc.detail, dict) and exc.detail.get("error") == "restore_unfinished":
            # The data delete the dashboard then offers must reach this box and
            # no other, even when the box was picked because it was the only
            # one online, so the refusal names it.
            worker = await database.get_worker(worker_id)
            exc.detail = {**exc.detail, "worker_id": worker_id, "worker_name": (worker or {}).get("name") or ""}
            raise
        # The delete of a partial restore removes that and nothing else, never a routed copy.
        if only_if_restore_unfinished or exc.status_code != 404 or await _route_on(worker_id, slug) is None:
            raise
        # A routed service: no container of its own and no volumes, its copy is the service.
        result = await _remove_routed(worker_id, slug)
        if result.get("status") != "removing":
            # Not yet while the worker has not confirmed: its saved route and
            # settings stay, and _finish_copy_removal drops them once it does.
            await database.remove_deployment(slug, worker_id=worker_id)
        await database.record_health_event(slug, "remove", worker_id=worker_id)
        metrics.record_container_lifecycle("remove", slug)
        return result
    # The list the worker reported when it confirmed. A heartbeat after this
    # one is newer than the removal, so forget_reported_service leaves it alone.
    try:
        worker_row = await database.get_worker(worker_id) or {}
        reported = worker_row.get("containers")
        reported_info = worker_row.get("system_info")
    except Exception as exc:  # noqa: BLE001 - the removal itself happened
        logger.warning("Removed %s, but could not read worker %s's container list: %s", slug, worker_id, exc)
        reported = None
        reported_info = None
    if delete_volumes and allow_delete_critical:
        answer = result if isinstance(result, dict) else {}
        # "deleted" only when a volume went and none stayed: a removal that
        # found no volume to delete removed no identity either.
        if answer.get("failed_volumes") or answer.get("replaced_volumes"):
            outcome = "partial"
        elif answer.get("deleted_volumes"):
            outcome = "deleted"
        else:
            outcome = "none_deleted"
        await _audit(
            "delete_critical_volumes",
            slug,
            outcome,
            actor=auth.get_current_user(request),
            worker_id=worker_id,
        )
    await _record_removed_copies(slug, worker_id, result)
    await _forget_removed_deployment(slug, worker_id, keep_wallet_seed=keep_wallet_seed)
    try:
        # The worker said it removed every copy, so it no longer counts as running
        # them; its next heartbeat would say the same a minute from now.
        await database.forget_reported_service(worker_id, slug, reported)
    except Exception as exc:  # noqa: BLE001 - the removal itself happened
        logger.warning("Removed %s, but could not update worker %s's container list: %s", slug, worker_id, exc)
    # The worker removed the service's proxied copies with it (worker_api
    # remove_all), so their records go too. The removal itself already
    # happened; a failure here must not report it as failed.
    try:
        if isinstance(result, dict) and result.get("proxied_error"):
            # Some proxied copies survived; their records stay so they can be removed.
            logger.warning("Removed %s, but some proxied copies remain: %s", slug, result["proxied_error"])
        else:
            await database.delete_proxied_copies_of(worker_id, slug)
            await database.forget_reported_proxied_copy(worker_id, None, slug, reported_info)
    except Exception as exc:  # noqa: BLE001
        logger.warning("Removed %s, but could not drop its proxied copy records: %s", slug, exc)
    await database.record_health_event(slug, "remove", worker_id=worker_id)
    metrics.record_container_lifecycle("remove", slug)
    return result


@app.post("/api/stop/{slug}")
async def api_stop(request: Request, slug: str, worker_id: int | None = None) -> dict[str, Any]:
    return await _svc_stop(request, slug, worker_id)


@app.post("/api/restart/{slug}")
async def api_restart(request: Request, slug: str, worker_id: int | None = None) -> dict[str, Any]:
    return await _svc_restart(request, slug, worker_id)


@app.delete("/api/remove/{slug}")
async def api_remove(
    request: Request,
    slug: str,
    worker_id: int | None = None,
    delete_volumes: bool = False,
    allow_delete_critical: bool = False,
    only_if_restore_unfinished: bool = False,
    critical_set: str | None = None,
) -> dict[str, Any]:
    return await _svc_remove(
        request, slug, worker_id, delete_volumes, allow_delete_critical, only_if_restore_unfinished, critical_set
    )


@app.delete("/api/deployments/{slug}")
async def api_forget_deployment(request: Request, slug: str, worker_id: int | None = None) -> dict[str, str]:
    """Forget a deployment that no box runs: the way out of the missing alert.

    Removing a container through a worker needs the container to exist, so a
    record whose container is already gone had no way to be dropped. This only
    touches CashPilot's records, never a worker. With ``worker_id`` it forgets
    that box's record; without, every record of the service. Refused while a box
    still reports the service or a worker it could run on cannot confirm absence.
    """
    _require_writer(request)
    placements = {row["worker_id"]: row for row in await database.list_deployment_placements() if row["slug"] == slug}
    workers = await database.list_workers()
    running = placement.runs_on(workers).get(slug, [])
    if worker_id is None and running:
        names = ", ".join(r["name"] for r in running)
        raise HTTPException(status_code=409, detail=t("api.still_runs_remove_there_instead", slug=slug, names=names))
    if worker_id is not None and any(r["worker_id"] == worker_id for r in running):
        raise HTTPException(status_code=409, detail=t("api.still_runs_box_remove_there", slug=slug))

    deployment = await database.get_deployment(slug)
    managed = deployment is not None and deployment.get("status") != "external"
    legacy = managed and not placements
    if legacy and running:
        names = ", ".join(r["name"] for r in running)
        raise HTTPException(status_code=409, detail=t("api.still_runs_remove_there_instead", slug=slug, names=names))
    deployed_at = (
        placement._sqlite_time(deployment.get("deployed_at")) if managed and (worker_id is None or legacy) else None
    )
    targets = placements.keys() if worker_id is None else {worker_id}
    locks = _worker_deploy_locks.get(asyncio.get_running_loop(), {})
    if any(
        locked_slug == slug and (worker_id is None or legacy or wid == worker_id) and lock.locked()
        for (wid, locked_slug), lock in locks.items()
    ):
        raise HTTPException(status_code=409, detail=t("app.attn.no_missing_check"))
    now = _now_utc()
    cutoff = now - timedelta(seconds=constants.STALE_WORKER_SECONDS)
    for worker in workers:
        wid = worker.get("id")
        if (worker_id is None or legacy or wid == worker_id) and slug in placement.routed_moves(worker):
            raise HTTPException(status_code=409, detail=t("app.attn.no_missing_check"))
        if not legacy and wid not in targets:
            continue
        info = placement.system_info(worker)
        if placement.is_android(info) or placement.is_desktop(info):
            continue
        online = worker.get("status") == "online"
        if online and placement.is_blind(worker):
            name = str(worker.get("name") or wid)
            raise HTTPException(status_code=409, detail=t("api.cannot_read_docker_right_now", names=name, slug=slug))

        # A box that went offline may still have confirmed absence after the
        # deploy. An incomplete inventory or one from before a redeploy cannot.
        seen = placement.inventory_time(worker, cutoff if online else None)
        placed_at = placement._sqlite_time(placements.get(wid, {}).get("deployed_at"))
        if seen is None or any(
            stamp is not None and (seen <= stamp or now - stamp < placement.MISSING_GRACE)
            for stamp in (deployed_at, placed_at)
        ):
            raise HTTPException(status_code=409, detail=t("app.attn.no_missing_check"))
    if worker_id is None and (managed or placements):
        # A worker outside the recorded placements can still have the earner
        # if it was moved. Its incomplete report cannot confirm absence.
        _, blind, partial = placement.fleet_inventory(workers)
        if blind or partial:
            raise HTTPException(status_code=409, detail=t("app.attn.no_missing_check"))
    conflict = await database.forget_deployment_if_unchanged(slug, worker_id, deployment, placements, workers)
    if conflict is not None:
        message = {
            "changed": t("app.attn.no_missing_check"),
            "pending_proxy_removal": t("api.worker_has_not_confirmed_yet"),
            "routed_copy": t("api.remove_copies_running_through_proxy"),
        }[conflict]
        raise HTTPException(status_code=409, detail=message)
    logger.info("Forgot the %s deployment record%s", slug, "" if worker_id is None else f" on worker {worker_id}")
    still_recorded = await database.get_deployment(slug) is not None or any(
        s["slug"] == slug for s in await database.list_deployment_placements()
    )
    if not still_recorded:
        # Nothing is left to be missing, so the alert goes now, even on a fleet
        # where the check below cannot tell (a blind Docker host elsewhere).
        await _drop_missing_alert(slug)
    await _missing_deployment_check(workers)
    return {"status": "forgotten"}


async def _drop_missing_alert(slug: str) -> None:
    global _collector_alerts
    await database.clear_alerts("missing", slug)
    _missing_bell.pop(slug, None)
    for key in [k for k in _deployment_first_missing if k[0] == slug]:
        _deployment_first_missing.pop(key, None)
    _collector_alerts = [a for a in _collector_alerts if not (a.get("kind") == "missing" and a["platform"] == slug)]


# ---------------------------------------------------------------------------
# Helpers: proxy commands / logs to worker nodes
# ---------------------------------------------------------------------------


async def _get_verified_worker_url(worker: dict[str, Any]) -> tuple[str, dict[str, str]]:
    """Validate a worker record and return (url, headers).

    When the worker URL is a hostname, the returned URL is pinned to the IP that
    passed validation and a ``Host`` header preserves the original name — closing
    the DNS-rebinding TOCTOU between validation and the httpx request.
    """
    if not worker:
        raise HTTPException(status_code=404, detail=t("api.worker_not_found"))
    if not worker.get("url"):
        raise HTTPException(
            status_code=503,
            detail=(t("api.device_only_reports_cashpilot_server")),
        )
    if worker["status"] != "online":
        raise HTTPException(status_code=503, detail=t("api.worker_offline"))
    url, pinned_ip = await asyncio.to_thread(_validate_worker_url, worker["url"])
    host_header: str | None = None
    if pinned_ip:
        url, host_header = _pin_url_to_ip(url, pinned_ip)
    # Authenticate to the worker with ITS OWN key once enrolled; fall back to the
    # shared bootstrap key only for workers that have not enrolled yet. Post-cutover
    # an enrolled worker rejects the shared key, so the UI must present its own.
    cid = worker.get("client_id") or ""
    # Use the per-worker key only once the worker has CONFIRMED it.
    #
    # get_worker_key discards the confirmed flag, so the UI signed outbound
    # commands with a key the worker may never have received — reachable
    # whenever _save_worker_key failed on the worker ("staying on shared key").
    # The worker then read as online from its heartbeats while every deploy,
    # start, stop, restart and logs call failed 401, with nothing connecting
    # the two symptoms.
    auth_key = await _confirmed_worker_key(cid)
    if not auth_key and placement.is_desktop(placement.system_info(worker)):
        # A joined Desktop takes only the key this server issued to it, never the
        # shared one, so the shared key is not sent to it at all.
        raise HTTPException(
            status_code=503,
            detail=t("api.desktop_has_not_finished_joining"),
        )
    if not auth_key and cid and not await database.shared_key_may_sign(worker.get("id"), cid):
        # It enrolled with a one-time token and never held the shared key, so
        # the shared key is not sent to it: it waits for its own to be confirmed.
        # The same answer when its row is gone: it was removed after this
        # command read it, and the removal unbound its token.
        raise HTTPException(status_code=503, detail=t("api.worker_still_joining"))
    auth_key = auth_key or FLEET_API_KEY
    headers: dict[str, str] = {}
    if auth_key:
        headers["Authorization"] = f"Bearer {auth_key}"
    if host_header:
        headers["Host"] = host_header
    return url, headers


# Worker error bodies are not forwarded verbatim: they can carry internal paths
# and hostnames. Only errors the worker deliberately structures for the operator
# are passed through, and only the fields we expect.
_FORWARDABLE_WORKER_ERRORS = {"critical_volume"}
#: A refusal's critical_set longer than this is cut, so it binds nothing and the worker refuses the delete.
_CRITICAL_SET_MAX = 4096


def _safe_worker_detail(resp: Any) -> dict[str, Any] | None:
    """Return a worker error detail that is safe to show, or None.

    A refusal to destroy irreplaceable data is useless to the operator without
    the reason - "409" alone does not say which volume, or what is in it - so
    that specific shape is forwarded. Everything else stays generic.
    """
    try:
        detail = (resp.json() or {}).get("detail")
    except (ValueError, AttributeError):
        return None
    error = detail.get("error") if isinstance(detail, dict) else None
    # error comes from a remote worker body; a list/dict would make the `not in`
    # test raise TypeError and turn a 409 into a 500. Require a string.
    if not isinstance(error, str):
        return None
    if error == "confirm_proxy_start_targets":
        targets = detail.get("expected_containers")
        proof = detail.get("group_approval")
        if (
            isinstance(proof, str)
            and re.fullmatch(r"[0-9a-f]{64}", proof)
            and isinstance(targets, dict)
            and targets
            and all(
                re.fullmatch(r"[a-z0-9][a-z0-9_-]*", slug)
                and isinstance(cid, str)
                and re.fullmatch(r"[0-9a-f]{64}", cid)
                for slug, cid in targets.items()
            )
        ):
            return {
                "error": error,
                "message": t("api.starting_copy_requires_replacing_containers"),
                "expected_containers": targets,
                "group_approval": proof,
            }
        return None
    if error == "proxied_copy_stopped":
        return {"error": error, "message": t("api.proxied_copy_stopped")}
    if error == "acknowledge_reduced_isolation":
        # A worker that asks for a tick this dashboard did not send: the form lists
        # ``needs``, so only tick keys pass, and a key this version does not know
        # still does (the worker is newer). Without needs it is no such refusal.
        needs = detail.get("needs")
        if not isinstance(needs, list):
            return None
        needs = [n for n in needs if isinstance(n, str) and re.fullmatch(r"[a-z_]{1,32}", n)]
        if not needs:
            return None
        return {"error": error, "needs": needs, "message": str(detail.get("message") or "")[:_WORKER_TEXT_MAX]}
    if error == "deploy_target_changed":
        actual = detail.get("current_container")
        if isinstance(actual, str) and _DEPLOY_TARGET_ID.fullmatch(actual):
            return {
                "error": error,
                "message": t("api.container_changed_needs_approval_review"),
                "current_container": actual,
            }
        return None
    # The self-update refusal is the second forwardable shape: a fixed,
    # worker-authored instruction string ("not compose-managed, run these
    # commands instead"). Without this, the sanitizer replaced it with the
    # generic "Worker request failed" and the promised manual instructions
    # never reached the operator.
    # The isolation check's "already running" and "no Docker socket" answers
    # are fixed worker-authored strings too; without them the card read
    # "Worker request failed" and busy looked the same as broken.
    if error in (
        "self_update_unavailable",
        "isolation_check_busy",
        "isolation_check_unavailable",
        # The gVisor check's own answers (app/gvisor_check.py).
        "gvisor_check_busy",
        "gvisor_check_unavailable",
        # A deploy refused for a wallet or identity volume (app/step_up.py).
        "critical_volume_mount",
        "step_up_required",
        "step_up_rejected",
        # Remove refused: a restore that did not finish left half-written data.
        "restore_unfinished",
        # The delete of that data refused: no such restore is on the box now.
        "restore_cleared",
        # A deploy refused from the worker's own IP (app/route_gate.py).
        "route_locked",
        "proxied_only",
        "route_not_tunnel",
        "route_unknown",
        # A failed routed deploy whose earner may still run (app/worker_api.py).
        "routed_copy_may_exist",
        "proxy_recovery_conflict",
        "invalid_proxy_start_approval",
        # The traffic cap's start refused: the copy's tunnel watchdog holds it.
        "tunnel_tripped",
        # The scale-down found no such copy on the box (app/worker_api.py).
        "copy_not_found",
        # An app image update the worker undid after its check period (app/image_updates.py).
        "image_update_rolled_back",
        # The same, but the old container did not start again: the owner is needed.
        "image_update_restore_failed",
        "image_update_restore_failed_unverified",
        # Docker could not show how the new container did; it was undone, and the
        # build is tried again the next day.
        "image_update_unverified",
        # A worker too old for the check period (_send_worker_deploy).
        "image_update_unsupported",
        # The pull of an app image check failed; the worker redacted the reason.
        "image_check_failed",
    ):
        return {"error": error, "message": str(detail.get("message") or "")}
    if error not in _FORWARDABLE_WORKER_ERRORS:
        return None
    blocked = detail.get("blocked")
    if not isinstance(blocked, list):
        return None
    reviewed = detail.get("critical_set")
    return {
        "error": detail["error"],
        "message": str(detail.get("message") or ""),
        "hint": str(detail.get("hint") or ""),
        # The volumes the owner reviews here: their confirm sends it back, bound in the approval.
        "critical_set": reviewed[:_CRITICAL_SET_MAX] if isinstance(reviewed, str) else "",
        "blocked": [
            {
                "volume": str(b.get("volume", "")),
                "target": str(b.get("target", "")),
                "holds": str(b.get("holds", "")),
            }
            for b in blocked
            if isinstance(b, dict)
        ],
    }


# A plain-string worker refusal is shown only for the statuses where the worker
# writes the text itself: its spec checks (400/403: blocked capabilities, a
# volume outside the allowed roots, a bad memory limit), the missing copy (404),
# the operator settings it cannot use (409: network, runtime, an init-system
# image) and the daemon it cannot reach (503). A 500 is an unhandled failure
# whose text nobody vetted, and a 422 is FastAPI echoing the request body
# (env values included), so both stay generic.
_FORWARDABLE_WORKER_TEXT_STATUSES = {400, 403, 404, 409, 503}
_WORKER_TEXT_MAX = 400
# Env values shorter than this are not masked: a PUID of 1000 or a mode of
# "host" would otherwise garble the worker's own numbers and words, and no
# provider credential is that short.
_MASK_MIN_LEN = 8
# FastAPI's own answer for a route the worker does not have, which says less
# than the status does.
_FASTAPI_NOT_FOUND = "Not Found"


def _worker_refusal_text(resp: Any, sent: dict[str, Any] | None) -> str | None:
    """The worker's own one-line refusal reason, cleaned for display, or None."""
    if resp.status_code not in _FORWARDABLE_WORKER_TEXT_STATUSES:
        return None
    try:
        detail = (resp.json() or {}).get("detail")
    except (ValueError, AttributeError):
        return None
    if not isinstance(detail, str) or detail == _FASTAPI_NOT_FOUND:
        return None
    text = detail
    # The worker never echoes env values in these messages, but the deploy spec
    # carries live credentials, so a value that slipped in is masked anyway.
    env = sent.get("env") if isinstance(sent, dict) else None
    if isinstance(env, dict):
        for value in sorted((str(v) for v in env.values() if v is not None), key=len, reverse=True):
            if len(value) >= _MASK_MIN_LEN:
                text = text.replace(value, "***")
    text = " ".join(text.split())  # one line: newlines and tabs collapse
    text = "".join(ch for ch in text if ch.isprintable())
    if not text:
        return None
    if len(text) > _WORKER_TEXT_MAX:
        text = text[: _WORKER_TEXT_MAX - 1].rstrip() + "\u2026"
    return text


def _worker_copy_not_found(exc: HTTPException) -> bool:
    """The worker's own answer that it has no such copy of the service."""
    detail = exc.detail
    return exc.status_code == 404 and isinstance(detail, dict) and detail.get("error") == "copy_not_found"


def _worker_failure_text(status: int) -> str:
    """What the dashboard says when the worker's answer has no reason it can show."""
    if status == 404:
        return "The worker does not know this request (HTTP 404); it may be older than the UI, so update it"
    return f"Worker request failed (HTTP {status}); the worker's log has the reason"


def _worker_texts(key: str, **params: Any) -> tuple[str, str]:
    """The message ``key`` as a worker can word it.

    A worker answers in the language it is asked in, but a worker older than
    its translations answers in English, so both count.
    """
    return t(key, **params), i18n.format_message(i18n.source()[key], params)  # i18n-keys: err.proxy_tunnel.no_proxied_copy_through_proxy, err.orchestrator.instance_not_found, err.orchestrator.container_not_found, api.worker_not_found  # fmt: skip


def _worker_says(detail: Any, key: str, **params: Any) -> bool:
    """Whether a worker's answer is the message ``key``."""
    return detail in _worker_texts(key, **params)


def _worker_refused_our_key() -> str:
    """The 503 detail when the worker refused our key, in the request's language.

    A caller compares a detail with this, so both sides use the same language.
    """
    return t("api.worker_refused_our_key")


async def _confirmed_worker_key(cid: str) -> str | None:
    """The worker's own key once it has confirmed it, else None."""
    key_state = await database.get_worker_key_state(cid) if cid else (None, False)
    stored_key, key_confirmed = key_state if isinstance(key_state, tuple) else (key_state, False)
    return stored_key if (stored_key and key_confirmed) else None


#: Answers only something between the UI and a worker gives (the worker never
#: does): a gateway that timed out waiting on it, or lost it mid-request
#: (Cloudflare's 520 and 524). The request may have reached the worker.
_GATEWAY_NO_ANSWER = frozenset({502, 504, 520, 524})


class _WorkerNoAnswer(HTTPException):
    """The request may have reached the worker, but its answer never came back.

    Also a restore the worker could not fully undo: what it made may be on the box.
    """


def _outcome_unknown(exc: HTTPException) -> bool:
    """Whether the worker may still carry out the request this failure ended: it did not say no."""
    return isinstance(exc, _WorkerNoAnswer) or exc.status_code in _GATEWAY_NO_ANSWER


def _worker_restore_answer(resp: Any) -> dict[str, Any]:
    try:
        body = resp.json()
    except (ValueError, AttributeError):
        return {}
    return body if isinstance(body, dict) else {}


def _worker_restored_nothing(resp: Any) -> bool:
    """Whether this error is the worker's own answer to a restore it refused or undid (``"restored": false``)."""
    return _worker_restore_answer(resp).get("restored") is False


def _worker_left_restore(resp: Any) -> bool:
    """Whether the worker says its undo of a restore left something on the box (``"left"``)."""
    return bool(_worker_restore_answer(resp).get("left"))


# Stop accidental recovery phrase leaks to CashPilot Desktop. Decode and match
# saved words across values in request order. Check pasted phrases by checksum
# across common separators and encodings within each field.
async def _refuse_desktop_wallet_payload(path: str, *payloads: dict[str, Any] | None) -> None:
    """Check the final request and fields that may be stripped before the send."""
    svc = None
    slug = None
    match path.split("/"):
        case ["", "api", "containers", slug, "deploy" | "deploy-checked" | "restore"]:
            svc = catalog.get_service(slug)
        case ["", "api", "proxied", slug, _, "deploy"]:
            svc = catalog.get_service(slug)
    if wallet_seed.seed_key(svc):
        raise _desktop_wallet_refusal(svc)

    # Raw commands can carry seed fields for another service. Ignore case and
    # separators so env vars and JSON field names follow the same rule.
    wallet_fields = dict.fromkeys(("walletseed", "seedphrase", "recoveryphrase", "mnemonic"))
    for service in catalog.get_services():
        if key := wallet_seed.seed_key(service):
            wallet_fields[wallet_seed.field_name(key)] = service

    keys = {slug} if slug else set()

    def string_values(payload: dict[str, Any]) -> Iterable[tuple[tuple[str | int, ...], str]]:
        pending: list[tuple[tuple[str | int, ...], Any]] = [((), payload)]
        while pending:
            field_path, value = pending.pop()
            key = field_path[-1] if field_path else None
            if isinstance(key, str):
                field = wallet_seed.field_name(key)
                if field in wallet_fields:
                    raise _desktop_wallet_refusal(wallet_fields[field])
                keys.add(key)
            if isinstance(value, dict):
                pending.extend(((*field_path, name), child) for name, child in reversed(value.items()))
            elif isinstance(value, (list, tuple)):
                pending.extend(((*field_path, i), value[i]) for i in reversed(range(len(value))))
            elif isinstance(value, str):
                yield field_path, value

    value_groups = [tuple(string_values(payload)) for payload in payloads if payload is not None]
    if any(wallet_seed.contains_pasted_phrase(key) for key in keys):
        raise _desktop_wallet_refusal(None)
    for values in value_groups:
        for field_path, value in values:
            if wallet_seed.contains_pasted_phrase(value):
                # Field names have also been checked. Only display ordinary env names or known schema keys.
                root = field_path[0]
                if (
                    root == "env"
                    and len(field_path) > 1
                    and isinstance(key := field_path[1], str)
                    and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]{0,63}", key)
                ):
                    location = f"environment variable {key}"
                elif root in ("image", "command", "entrypoint", "slug", "name"):
                    location = f"the {root} field"
                else:
                    location = "a deploy field"
                raise _desktop_wallet_refusal(
                    None, recovery=f" Words in {location} match a recovery phrase. Change that field and try again."
                )

    known = {
        f" {' '.join(words)} "
        for phrase in await database.get_saved_wallet_phrases(wallet_fields)
        if (words := wallet_seed.phrase_words(wallet_seed.decode_phrase_text(phrase)))
    }
    if not known:
        return

    def matches_saved(text: str) -> bool:
        words = f" {' '.join(wallet_seed.phrase_words(text))} "
        return any(phrase in words for phrase in known)

    if any(matches_saved(wallet_seed.decode_phrase_text(key)) for key in keys):
        raise _desktop_wallet_refusal(None)
    for values in value_groups:
        decoded = [wallet_seed.decode_phrase_text(value) for _, value in values]
        # A value boundary can separate two words or fall inside a word.
        if matches_saved(" ".join(decoded)) or matches_saved("".join(decoded)):
            raise _desktop_wallet_refusal(None)


class _DesktopDeploySpec(BaseModel):
    """The JSON fields CashPilot Desktop's workerDeploySpec reads."""

    model_config = ConfigDict(extra="forbid", strict=True)

    image: str
    env: dict[str, str] = Field(default_factory=dict)
    instance: int = 1


async def _desktop_deploy_body(path: str, spec: dict[str, Any], desktop_json: dict[str, Any] | None) -> dict[str, Any]:
    # Only the checked route: the old one replaces whatever holds the name,
    # including a container no CashPilot made (_worker_deploy_target).
    deploy_path = re.fullmatch(r"/api/containers/[a-z0-9][a-z0-9_.-]*/deploy-checked", path)
    body = None
    expected = spec.get("expected_container")
    if deploy_path and isinstance(expected, str) and _DEPLOY_TARGET_ID.fullmatch(expected):
        # Validation errors carry submitted values, including credentials.
        with contextlib.suppress(ValidationError):
            body = _DesktopDeploySpec.model_validate(spec if desktop_json is None else desktop_json).model_dump(
                exclude_unset=True
            )
            body["expected_container"] = expected
    # Walk the serialized body too. Model field order can differ from the raw
    # request, and projection can remove fields between two parts of a phrase.
    await _refuse_desktop_wallet_payload(path, spec, desktop_json, body)
    if not deploy_path:
        raise HTTPException(status_code=409, detail=t("api.cashpilot_desktop_cannot_take_request"))
    if body is None:
        raise HTTPException(status_code=422, detail=t("api.invalid_cashpilot_desktop_deploy_request"))
    return body


_WORKER_SLUG_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]*", re.ASCII)
_WORKER_LIFECYCLE_COMMANDS = frozenset({"stop", "restart", "start", "remove"})


def _validate_worker_slug(slug: str) -> str:
    """Refuse any slug that could alter a worker URL path or query string."""
    if not isinstance(slug, str) or not _WORKER_SLUG_RE.fullmatch(slug):
        raise HTTPException(status_code=400, detail="Invalid service slug")
    return slug


def _validate_worker_path(path: str) -> str:
    """Refuse any non-canonical worker path before it reaches httpx."""
    if (
        not isinstance(path, str)
        or not path.startswith("/")
        or path.startswith("//")
        or any(ch in path for ch in ("?", "#", "\\", "%"))
        or any(ord(ch) < 0x20 or ord(ch) == 0x7F or ch.isspace() for ch in path)
    ):
        raise HTTPException(status_code=400, detail="Invalid worker path")
    segments = path.split("/")[1:]
    if not segments or any(seg in ("", ".", "..") for seg in segments):
        raise HTTPException(status_code=400, detail="Invalid worker path")
    return path


async def _proxy_to_worker(
    worker_id: int,
    method: str,
    path: str,
    *,
    json: dict[str, Any] | None = None,
    params: dict[str, str] | None = None,
    timeout: float = 30,
    marked: bool = False,
    allow_plain_http: bool = True,
    headers: dict[str, str] | None = None,
    desktop_json: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Proxy one request to a worker's REST API and return its parsed JSON.

    Single home for the fetch-worker -> verified-URL+auth-header -> httpx call ->
    error-mapping sequence the deploy/command/logs paths all repeated. Dispatch uses
    the concrete httpx verbs (never client.request) so per-verb test mocks keep
    landing; the caller owns the timeout (deploy needs 60s, the rest 30s) and any
    query params (the logs line clamp, remove's delete_volumes). ``marked`` is
    for a route that marks every answer of its own (the restore), see below.
    ``allow_plain_http=False`` refuses to send to an http:// worker: decided on
    the URL this call sends to, not one read earlier (the restore's passphrase).
    """
    _validate_worker_path(path)
    worker = await database.get_worker(worker_id)
    if json is not None and worker and placement.is_desktop(placement.system_info(worker)):
        json = await _desktop_deploy_body(path, json, desktop_json)
    extra = headers
    url, headers = await _get_verified_worker_url(worker)
    # The worker words its answers in the language this page shows.
    headers = {**headers, "Accept-Language": i18n.current(), **(extra or {})}
    if not allow_plain_http and urllib.parse.urlparse(url).scheme.lower() != "https":
        raise HTTPException(
            status_code=400,
            detail={
                "error": "restore_plain_http",
                "message": t("api.reached_over_plain_http_now", name=worker.get("name") or t("api.this_worker")),
            },
        )
    # An https worker named by hostname is reached at its pinned IP. httpx takes
    # SNI and the certificate check from the URL's host, so without this the
    # handshake names the IP and every call to the worker fails. The name is
    # the one that passed validation; the IP stays pinned.
    tls: dict[str, Any] = {}
    if url.startswith("https://") and "Host" in headers:
        tls["extensions"] = {"sni_hostname": urllib.parse.urlparse(worker["url"]).hostname}

    try:
        from app import http_client

        async with http_client.async_client(httpx.AsyncClient, timeout=timeout) as client:
            verb = method.upper()
            if verb == "GET":
                resp = await client.get(f"{url}{path}", params=params, headers=headers, **tls)
            elif verb == "DELETE":
                resp = await client.delete(f"{url}{path}", params=params, headers=headers, **tls)
            else:
                resp = await client.post(f"{url}{path}", json=json, params=params, headers=headers, **tls)
            if resp.status_code >= 400:
                # NOT resp.text at warning level: withholding the raw body from the
                # caller (see _safe_worker_detail) is pointless if it goes straight
                # into the log instead. A deploy failure can echo env values, which
                # for several providers are live credentials.
                safe: dict[str, Any] | str | None = _safe_worker_detail(resp) or _worker_refusal_text(resp, json)
                logger.warning("worker proxy error (%s): %s", resp.status_code, safe or "unstructured error body")
                logger.debug("worker proxy error body (%s): %s", resp.status_code, resp.text)
                # A route that marks every answer of its own (``marked``, the
                # restore: "restored": false, or "left" when its undo left
                # something on the box) tells a gateway's error from its own, so
                # an unmarked 503 there is a gateway's too, and the worker may
                # still finish it. Elsewhere _outcome_unknown reads the status.
                if resp.status_code == 401:
                    # The worker refused the key this server signs with for it. Passed on
                    # as a 401, an API client reads it as its own key being wrong.
                    raise HTTPException(status_code=503, detail=_worker_refused_our_key())
                gateway = resp.status_code in _GATEWAY_NO_ANSWER or resp.status_code == 503
                unknown = marked and ((gateway and not _worker_restored_nothing(resp)) or _worker_left_restore(resp))
                err = (_WorkerNoAnswer if unknown else HTTPException)(
                    status_code=resp.status_code,
                    detail=safe or _worker_failure_text(resp.status_code),
                )
                # Only these words are the worker's own, so only they can echo
                # something it was sent: _proxy_worker_call masks them, never ours.
                err.worker_text = bool(safe)
                raise err
            return resp.json()
    except (
        httpx.ConnectError,
        httpx.ConnectTimeout,
        httpx.PoolTimeout,
        httpx.ProxyError,
        httpx.UnsupportedProtocol,
        httpx.LocalProtocolError,
    ) as exc:
        # The request never reached the worker, so "it may still be working on
        # it" would be wrong.
        logger.warning("worker proxy error: %s", exc)
        raise HTTPException(status_code=503, detail=t("api.worker_communication_failed"))
    except httpx.TimeoutException as exc:
        logger.warning("worker proxy timeout after %ss: %s", timeout, exc)
        raise _WorkerNoAnswer(
            status_code=504,
            detail=f"The worker did not answer within {timeout:g} s. It may still be working on it; check the worker.",
        )
    except httpx.TransportError as exc:
        # The connection dropped after the request went out (a read error, a
        # reset): the worker may have it all and carry it out, so callers treat
        # it as a timeout and keep the records and holds of what it may create.
        logger.warning("worker proxy connection lost: %s", exc)
        raise _WorkerNoAnswer(
            status_code=504,
            detail="The connection to the worker dropped before it answered. "
            "It may still be working on it; check the worker.",
        )
    except httpx.HTTPError as exc:
        logger.warning("worker proxy error: %s", exc)
        raise HTTPException(status_code=503, detail=t("api.worker_communication_failed"))


async def _proxy_worker_command(
    worker_id: int,
    command: str,
    slug: str,
    *,
    params: dict[str, str] | None = None,
    instance: int = 1,
    headers: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Forward a container command (restart/stop/start/remove) to a worker.

    ``instance`` picks one copy of a service that runs more than once; the first
    copy is addressed without it, so an older worker sees the request it always did.
    ``headers`` go with a remove only: the owner's approval of a critical delete.
    """
    _validate_worker_slug(slug)
    if command not in _WORKER_LIFECYCLE_COMMANDS:
        raise HTTPException(status_code=400, detail=t("api.unknown_command", command=command))
    # A stop, restart or removal waits for the container to stop cleanly (300 s
    # for storj). Cut off sooner, a stop that went through answers 504 and is
    # never recorded, so the copy raises a container-down alert.
    timeout = 30 + _catalog_stop_timeout(slug) if command in ("stop", "restart", "remove") else 30
    if command in ("stop", "restart"):
        # The worker stops or restarts every copy under the route lock a redeploy
        # holds (orchestrator.stop_service, restart_service), and an image update
        # holds it through its check period, so one sent during it waits for all of it first.
        timeout += _deploy_timeout(slug) + _image_update_wait(slug, image_updates.SETTLE_SECONDS)
    if command == "remove":
        if catalog.fence_gated(catalog.get_service(slug)):
            # The worker bounds its wait for the fence lock just as it bounds Stop.
            timeout += _deploy_timeout(slug) + _image_update_wait(slug, image_updates.SETTLE_SECONDS)
        try:
            copies = sum(
                c["worker_id"] == worker_id and c["slug"] == slug for c in await database.list_proxied_copies()
            )
        except Exception as exc:  # noqa: BLE001 - the timeout estimate must not block cleanup
            logger.warning("Could not count proxied copies before removing %s: %s", slug, type(exc).__name__)
        else:
            # The worker also stops each proxied copy and its tunnel in sequence.
            timeout += (_catalog_stop_timeout(slug) + constants.SIDECAR_STOP_SECONDS) * copies
        return await _proxy_to_worker(
            worker_id, "DELETE", f"/api/containers/{slug}", params=params, timeout=timeout, headers=headers
        )
    return await _proxy_to_worker(
        worker_id,
        "POST",
        f"/api/containers/{slug}/{command}",
        params={"instance": str(instance)} if instance > 1 else None,
        timeout=timeout,
    )


async def _worker_features(worker_id: int) -> set[str]:
    """What the worker said it can do in its last heartbeat."""
    worker = await database.get_worker(worker_id) or {}
    features = _safe_json(worker.get("system_info", "{}"), {}).get("features")
    return {str(f) for f in features} if isinstance(features, list) else set()


async def _worker_instances(worker_id: int, slug: str) -> set[int]:
    """The copies of ``slug`` the worker's last heartbeat listed."""
    worker = await database.get_worker(worker_id) or {}
    copies: set[int] = set()
    for entry in _safe_json(worker.get("containers", "[]"), []):
        if isinstance(entry, dict) and entry.get("slug") == slug:
            try:
                copies.add(max(1, int(entry.get("instance") or 1)))
            except (TypeError, ValueError):
                copies.add(1)
    return copies


def _catalog_stop_timeout(slug: str) -> int:
    """The seconds the worker waits for ``slug`` to stop cleanly, read as the worker reads it.

    orchestrator._parse_stop_timeout: unset, unreadable, zero or negative all mean 30.
    """
    raw = ((catalog.get_service(slug) or {}).get("docker") or {}).get("stop_timeout")
    try:
        timeout = int(raw)
    except (TypeError, ValueError):
        return 30
    return timeout if timeout > 0 else 30


def _deploy_timeout(slug: str) -> int:
    """How long a deploy of ``slug`` may take on the worker.

    It stops the old container first, and a start Docker is slow to answer is
    waited out for up to START_SETTLE_SECONDS (orchestrator._await_start).
    """
    return 60 + _catalog_stop_timeout(slug) + constants.START_SETTLE_SECONDS


def _image_update_wait(slug: str, settle_seconds: int) -> int:
    """What an image update adds to a deploy's wait on the worker.

    Its check period with the 30 s grace, then, when the check fails, the
    clean stop of the new container before the old one runs again
    (orchestrator._roll_back; 300 s for storj).
    """
    return settle_seconds + 30 + _catalog_stop_timeout(slug)


_DEPLOY_TARGET_ID = re.compile(r"none|[0-9a-f]{12,64}")
_worker_deploy_locks: weakref.WeakKeyDictionary[asyncio.AbstractEventLoop, dict[tuple[int, str], asyncio.Lock]] = (
    weakref.WeakKeyDictionary()
)


async def _worker_deploy_target(
    worker_id: int, slug: str, instance: int = 1, proxy_id: int | None = None
) -> tuple[str, bool]:
    """Read the live deploy target, with a compatibility check for old workers."""
    _validate_worker_slug(slug)
    desktop = proxy_id is None and await _worker_is_desktop(worker_id)
    base = f"/api/containers/{slug}" if proxy_id is None else f"/api/proxied/{slug}/{proxy_id}"
    params = {"instance": str(instance)} if proxy_id is None else None
    endpoint = "deploy-checked" if proxy_id is None else "deploy"
    state = {}
    try:
        state = await _proxy_to_worker(worker_id, "GET", f"{base}/{endpoint}", params=params)
    except HTTPException as exc:
        if exc.status_code not in (404, 405):
            raise
    if isinstance(state, dict):
        target = state.get("expected_container")
        if isinstance(target, str) and _DEPLOY_TARGET_ID.fullmatch(target):
            return target, True
    # A Desktop's container list holds only the containers it labelled, so a
    # container no CashPilot made under its name reads as "none" there, and the
    # old route deletes it. Without the checked lookup nothing is sent.
    if desktop:
        raise HTTPException(status_code=409, detail=await _desktop_needs_checked_route(worker_id))

    # Old inventory can be cached. A live existence probe prevents a stale
    # empty inventory (or heartbeat) from being mistaken for a first deploy.
    # The worker's own words for "not there".
    missing_key, missing_args = (
        ("err.proxy_tunnel.no_proxied_copy_through_proxy", {"slug": slug, "proxy_id": proxy_id})
        if proxy_id is not None
        else ("err.orchestrator.instance_not_found", {"instance": instance, "slug": slug})
        if instance > 1
        else ("err.orchestrator.container_not_found", {"slug": slug})
    )
    if not (isinstance(state, dict) and state.get("exists") is True):
        if isinstance(state, dict) and state.get("exists") is False:
            return "none", False
        try:
            await _proxy_to_worker(worker_id, "GET", f"{base}/logs", params={**(params or {}), "lines": "1"})
        except HTTPException as exc:
            if exc.status_code == 404 and _worker_says(exc.detail, missing_key, **missing_args):
                return "none", False
            raise HTTPException(
                status_code=409,
                detail=t("api.worker_could_not_check_deploy"),
            ) from None

    if proxy_id is None:
        rows = await _proxy_to_worker(worker_id, "GET", "/api/containers")
    else:
        rows = _proxied_reportable(await database.get_worker(worker_id))
    for row in rows if isinstance(rows, list) else []:
        if not isinstance(row, dict) or egress.container_slug(row) != slug:
            continue
        if (_copy_number(row) if proxy_id is None else row.get("proxy_id")) != (
            instance if proxy_id is None else proxy_id
        ):
            continue
        target = row.get("container_id")
        if isinstance(target, str) and target != "none" and _DEPLOY_TARGET_ID.fullmatch(target):
            return target, False
    raise HTTPException(
        status_code=409,
        detail=t("api.container_already_exists_update_worker"),
    )


async def _desktop_needs_checked_route(worker_id: int) -> str:
    """Why a deploy to this Desktop was not sent: it has no checked deploy route."""
    worker = await database.get_worker(worker_id) or {}
    name = worker.get("name") or f"worker {worker_id}"
    reported = placement.system_info(worker).get("version")
    known = isinstance(reported, str) and version.release_tuple(reported) is not None
    runs = f"CashPilotClub Desktop {reported.strip().removeprefix('v')}" if known else "a CashPilotClub Desktop"
    return (
        f"{name} runs {runs} that cannot check which container a deploy would replace, so nothing was deployed. "
        "Update CashPilotClub Desktop on that computer to 2.0.0 or newer, then deploy again."
    )


async def _ask_deploy_confirmation(worker_id: int, slug: str, targets: dict[str, str], *, old: bool) -> None:
    worker = await database.get_worker(worker_id) or {}
    name = worker.get("name") or t("api.confirm_targets.worker", id=worker_id)
    copies = [
        t("api.confirm_targets.proxied", key=key, id=target[:12])
        if key.startswith("p")
        else t("api.confirm_targets.instance", key=key, id=target[:12])
        for key, target in targets.items()
        if target != "none"
    ]
    message = t("api.confirm_targets.question", slug=slug, name=name) + "\n\n" + "\n".join(copies)
    if old:
        desktop = placement.is_desktop(placement.system_info(worker))
        message += "\n\n" + t("api.confirm_targets.old")
        if desktop:
            message += "\n\n" + t("api.confirm_targets.update_desktop")
        else:
            message += "\n\n" + t("api.confirm_targets.update_worker")
    raise HTTPException(
        status_code=409,
        detail={"error": "confirm_deploy_targets", "message": message, "expected_containers": targets},
    )


async def _confirm_deploy_targets(worker_id: int, slug: str, keys: list[str]) -> None:
    targets = {}
    old = False
    for key in dict.fromkeys(keys):
        target, checked = await _worker_deploy_target(
            worker_id, slug, 1 if key.startswith("p") else int(key), int(key[1:]) if key.startswith("p") else None
        )
        targets[key] = target
        old |= not checked
    if any(target != "none" for target in targets.values()):
        await _ask_deploy_confirmation(worker_id, slug, targets, old=old)


async def _runtime_choice_for(
    worker_id: int, slug: str, *, routed: bool = False, network_mode: Any = layers_ui.CATALOG
) -> str | None:
    """The runtime choice a deploy of ``slug`` sends to this worker, or None for Docker's default.

    Refused when a choice is stored but the worker cannot take it: deploying
    under Docker's default instead would show the owner a layer the earner
    does not have. A copy routed through a proxy takes no choice (the worker
    runs it under Docker's default), so an earner set to gVisor is refused there.
    """
    worker = await database.get_worker(worker_id) or {}
    info = placement.system_info(worker)
    if placement.is_desktop(info) or placement.is_android(info):
        return None
    if routed:
        stored = (await layers_ui.choices(worker))["earners"].get(slug)
        # A choice the catalog or an env pin overrules is not the earner's runtime: no refusal.
        if stored == layers_ui.GVISOR and not layers_ui.overruled(slug, info, stored):
            raise HTTPException(
                status_code=409, detail=t("api.runtime_choice_routed", worker=worker.get("name") or f"#{worker_id}")
            )
        return None
    choice = await layers_ui.for_new_deploy(worker, slug, network_mode)
    if choice and layers_ui.FEATURE not in (info.get("features") or []):
        raise HTTPException(
            status_code=409,
            detail=t("api.runtime_choice_worker_too_old", runtime=choice, worker=worker.get("name") or f"#{worker_id}"),
        )
    if choice == layers_ui.GVISOR and (why := layers_ui.locked(slug, info, choice, network_mode)):
        raise HTTPException(
            status_code=409,
            detail=t("api.runtime_choice_cannot", worker=worker.get("name") or f"#{worker_id}", why=why),
        )
    return choice


#: ``runtime_choice`` not given to a deploy: it looks the owner's choice up itself.
_LOOKUP = object()


def _spec_network_mode(spec: dict[str, Any]) -> Any:
    """The network mode a deploy sends, which can be a recorded one; the catalog's when it sends none."""
    return spec.get("network_mode", layers_ui.CATALOG)


async def _send_worker_deploy(
    worker_id: int,
    slug: str,
    spec: dict[str, Any],
    *,
    expected: str = "none",
    proxy_id: int | None = None,
    definition: dict[str, Any] | None = None,
    timeout: float = 30,
    desktop_json: dict[str, Any] | None = None,
    runtime_choice: Any = _LOOKUP,
    sign_earner: bool = False,
) -> dict[str, Any]:
    """Send the exact expectation on every deploy. Serialize the legacy fallback on this dashboard.

    ``runtime_choice``: a choice already checked before something was removed
    (a route left); it is sent as it is, never looked up a second time.

    ``sign_earner``: the owner's password was checked (_step_up_critical), so the
    proxied ``earner`` goes out with its signed approval (_approve_spec). It is
    minted here, after this deploy lock and the target lookup, just before the
    send: another deploy of the service on this worker can hold the lock for
    minutes, and an approval minted before that wait could expire.
    """
    if not isinstance(expected, str) or not _DEPLOY_TARGET_ID.fullmatch(expected):
        raise HTTPException(status_code=422, detail=t("api.expected_container_id_none"))
    _validate_worker_slug(slug)
    instance = _copy_number(spec) or 1
    body = {**spec, "expected_container": expected}
    body.pop("replace_existing", None)

    async def send(*, checked: bool) -> dict[str, Any]:
        if proxy_id is not None:
            return await _proxy_worker_call(
                worker_id,
                "POST",
                f"/api/proxied/{slug}/{proxy_id}/deploy",
                definition or {},
                json=body,
                timeout=timeout,
            )
        route = "deploy-checked" if checked else "deploy"
        return await _proxy_to_worker(
            worker_id, "POST", f"/api/containers/{slug}/{route}", json=body, timeout=timeout, desktop_json=desktop_json
        )

    locks = _worker_deploy_locks.setdefault(asyncio.get_running_loop(), {})
    async with locks.setdefault((worker_id, slug), asyncio.Lock()):
        # The owner's runtime choice for this earner on this worker (app/layers_ui.py),
        # picked and recorded under this lock: a second deploy of the earner reads
        # what the first one recorded, never a default changed in between.
        record = proxy_id is None
        if proxy_id is not None:
            await _runtime_choice_for(worker_id, slug, routed=True)
        elif body.get("runtime"):
            # The request names its runtime outright: no inherited default rides
            # next to it (the worker would refuse the two), and nothing is recorded.
            record = False
        elif runtime_choice is not _LOOKUP:
            if runtime_choice:
                body["runtime_choice"] = runtime_choice
        elif "runtime_choice" not in body:
            choice = await _runtime_choice_for(worker_id, slug, network_mode=_spec_network_mode(body))
            if choice:
                body["runtime_choice"] = choice
        sent = body.get("runtime_choice")
        # A Desktop's lookup answers checked or refuses: it never falls back to the old route.
        current, checked = await _worker_deploy_target(worker_id, slug, instance, proxy_id)
        if not checked and current != expected:
            key = str(instance) if proxy_id is None else f"p{proxy_id}"
            if current != "none" and expected == "none":
                await _ask_deploy_confirmation(worker_id, slug, {key: current}, old=True)
            product = "CashPilotClub Desktop" if await _worker_is_desktop(worker_id) else "the worker"
            raise HTTPException(
                status_code=409,
                detail={
                    "error": "deploy_target_changed",
                    "message": t("api.deploy_target_changed_review_again", product=product),
                    "current_container": current,
                },
            )
        if (spec.get("settle_seconds") or spec.get("expect_image")) and (
            not checked or image_updates.FEATURE not in await _worker_features(worker_id)
        ):
            # The old route ignores both: the container would be replaced with no
            # check period and with whatever build the tag names now. So does a
            # worker with the checked route that predates image updates, as its
            # latest heartbeat says (one rolled back since the run listed it).
            raise HTTPException(
                status_code=409,
                detail={
                    "error": "image_update_unsupported",
                    "message": "This box's worker is too old for an image update with a check. Update the worker.",
                },
            )
        if not checked and current != "none" and proxy_id is None:
            # The intermediate worker protocol also requires this flag.
            body["replace_existing"] = True
        if sign_earner:
            body["earner"] = await _approve_spec(worker_id, slug, body["earner"])
        result = await send(checked=checked)
        # The worker took it: what it runs under is now the earner's own (app/layers_ui.py).
        if record:
            await _remember_runtime_choice(worker_id, slug, sent)
    return result


async def _remember_runtime_choice(worker_id: int, slug: str, choice: Any) -> None:
    """Record the choice a deploy the worker took was sent with. Never fails the deploy.

    The earner already runs: a failed write only means a later change of the
    worker default can move it, so it is logged and the deploy's own
    bookkeeping goes on.
    """
    try:
        worker = await database.get_worker(worker_id)
        info = placement.system_info(worker or {})
        if worker and not placement.is_desktop(info) and not placement.is_android(info):
            await layers_ui.remember(worker, slug, choice)
    except Exception as exc:
        logger.warning(
            "Could not record the runtime choice of %s on worker %s: %s", slug, worker_id, type(exc).__name__
        )


async def _proxy_worker_deploy(
    worker_id: int,
    slug: str,
    spec: dict[str, Any],
    *,
    approve: bool = False,
    leave_route: bool = False,
    expected_container: str = "none",
    runtime_choice: Any = _LOOKUP,
    settle_seconds: int = 0,
    expect_image: str = "",
) -> dict[str, Any]:
    """Forward a deploy command with full spec to a worker.

    The worker stops the container it replaces with the catalog's stop timeout
    (300 s for storj) before it pulls and starts the new one, so the wait has to
    cover that stop. With a flat 60 s the dashboard reported a failed deploy
    while the worker was still shutting the old node down cleanly.
    """
    spec = await _image_for_worker(worker_id, slug, spec)
    if settle_seconds:
        # An image update: the worker watches the new container this long
        # before it removes the old one, so the answer comes that much later.
        spec = {**spec, "settle_seconds": settle_seconds}
        if expect_image:
            spec["expect_image"] = expect_image
    if approve:
        # After the image is final: the approval covers the spec as sent.
        spec = await _approve_spec(worker_id, slug, spec)
    if leave_route:
        # Only after _confirm_leave_route checked the owner's password.
        spec = {**spec, "route_approval": await _sign_for_worker(worker_id, step_up.ACTION_LEAVE_ROUTE, slug)}
    result = await _send_worker_deploy(
        worker_id,
        slug,
        spec,
        expected=expected_container,
        timeout=_deploy_timeout(slug) + (_image_update_wait(slug, settle_seconds) if settle_seconds else 0),
        # Desktop gets its runtime settings from its own catalog.
        desktop_json={key: spec[key] for key in _DesktopDeploySpec.model_fields if key in spec},
        runtime_choice=runtime_choice,
    )
    if settle_seconds and (answer := _image_update_answer.get()) is not None:
        # The worker's own answer, kept for the update's row (_image_update_deploy).
        answer["result"] = result
    return result


async def _image_for_worker(worker_id: int, slug: str, spec: dict[str, Any]) -> dict[str, Any]:
    """``spec`` with the image this worker runs, and without ``custom_image``.

    Which build THIS worker runs is decided here, at the edge, from the
    architecture in its heartbeat. The deployment record stays on the
    catalog's default image: it is one row for the whole fleet, and a
    Raspberry Pi's tag must not be replayed onto an x86 box.
    A custom image is the operator's choice for this worker and is sent as is.
    """
    docker_conf = (catalog.get_service(slug) or {}).get("docker") or {}
    spec = dict(spec)
    custom = spec.pop("custom_image", None)
    if not custom and isinstance(docker_conf.get("image_by_arch"), dict):
        worker = await database.get_worker(worker_id) or {}
        arch = _safe_json(worker.get("system_info", "{}"), {}).get("arch")
        image = _image_for_arch(docker_conf, arch)
        if image:
            spec["image"] = image
    return spec


async def _proxy_worker_restore(
    worker_id: int, slug: str, spec: dict[str, Any], restore: dict[str, Any]
) -> dict[str, Any]:
    """Send a restore to the worker: the deploy spec, the file, its passphrase and a signed approval.

    The approval is minted here, after the owner's password was checked, keyed
    with that worker's own key and bound to this service, this worker and the
    file's SHA-256 (step_up.restore_target); the worker recomputes the hash
    from the bytes it gets. The passphrase goes in this one request body and
    nowhere else.
    """
    spec = await _image_for_worker(worker_id, slug, spec)
    worker = await database.get_worker(worker_id) or {}
    client_id = worker.get("client_id") or ""
    key = await _confirmed_worker_key(client_id)
    if not key:
        raise HTTPException(
            status_code=409,
            detail=t("api.worker_has_not_finished_enrolling"),
        )
    target = step_up.restore_target(slug, client_id, restore["sha256"])
    locks = _worker_deploy_locks.setdefault(asyncio.get_running_loop(), {})
    # Picked and recorded under the deploy lock, as a deploy does (_send_worker_deploy).
    async with locks.setdefault((worker_id, slug), asyncio.Lock()):
        # A restore recreates the earner: it keeps the runtime the owner chose, as a
        # deploy does. Looked up first, so the approval below loses none of its life.
        choice = spec.get("runtime_choice")
        if "runtime_choice" not in spec and not spec.get("runtime"):
            choice = await _runtime_choice_for(worker_id, slug, network_mode=_spec_network_mode(spec))
        # Signed last, once the lock is held: a deploy ahead of it can run for minutes,
        # and the approval's lifetime must start when the request goes out.
        body = {
            **spec,
            "bundle_b64": restore["bundle_b64"],
            "passphrase": restore["passphrase"],
            "approval": step_up.sign(key, step_up.ACTION_RESTORE, target),
        }
        if choice:
            body["runtime_choice"] = choice
        # The worker pulls the image, creates the container and writes and reads
        # the backup back before it answers; a deploy's time plus the copy.
        result = await _proxy_to_worker(
            worker_id,
            "POST",
            f"/api/containers/{slug}/restore",
            json=body,
            timeout=_deploy_timeout(slug) + 120,
            marked=True,
            # The owner's yes to plain HTTP, checked against the URL the passphrase goes to.
            allow_plain_http=restore.get("allow_plain_http") is True,
        )
        # The worker restored it: whatever fails after this, the restore happened.
        restore["answered"] = True
        restore["state_id"] = result.get("state_id") if isinstance(result, dict) else None
        if not spec.get("runtime"):
            await _remember_runtime_choice(worker_id, slug, body.get("runtime_choice"))
    return result


async def _proxy_worker_logs(worker_id: int, slug: str, lines: int = 50, instance: int = 1) -> dict[str, str]:
    """Forward a logs request to a worker."""
    _validate_worker_slug(slug)
    params = {"lines": min(lines, 1000)}
    if instance > 1:
        params["instance"] = instance
    return await _proxy_to_worker(worker_id, "GET", f"/api/containers/{slug}/logs", params=params)


# ---------------------------------------------------------------------------
# API: Proxies and proxied copies (app/proxies.py, docs/proxies.md)
# ---------------------------------------------------------------------------


class ProxyCopyRequest(BaseModel):
    worker_id: int
    slug: str
    expected_containers: dict[str, str] | None = None
    # What the owner acknowledged lowers this copy's isolation (proxies.ACK_KEYS).
    acknowledged: list[str] = []
    # The owner's password, re-entered for a copy of a wallet or node-identity
    # service the worker would refuse without a signed approval (_step_up_critical).
    step_up_password: str | None = None


async def _proxy_or_404(proxy_id: int) -> dict[str, Any]:
    proxy = await database.get_proxy(proxy_id)
    if not proxy:
        raise HTTPException(status_code=404, detail=t("api.no_such_proxy"))
    return proxy


_PROXIED_COPY_PATH = re.compile(r"/api/proxied/([^/?]+)/(\d+)(?:[/?]|$)")


def _mask(text: Any, secrets_: list[str]) -> Any:
    if isinstance(text, dict):
        # A refusal's "error" is the worker's own fixed code, never a secret: a
        # short login inside it would turn it into a code the UI does not know.
        # Its "needs" are tick keys, checked as such (_safe_worker_detail), for the same
        # reason: only a key that is a whole secret is masked, never one that holds a part.
        return {
            key: value
            if key == "error"
            else [("***" if n in secrets_ else n) for n in value]
            if key == "needs" and isinstance(value, list)
            else _mask(value, secrets_)
            for key, value in text.items()
        }
    if isinstance(text, list):
        return [_mask(value, secrets_) for value in text]
    if not isinstance(text, str):
        return text
    for value in sorted(secrets_, key=len, reverse=True):
        if value:
            # A secret put into a proxy URL comes back quoted, as proxy_tunnel.redact knows.
            text = text.replace(value, "***").replace(urllib.parse.quote(value, safe=""), "***")
    return text


async def _proxy_worker_call(
    worker_id: int, method: str, path: str, definition: dict[str, Any], *, json: Any = None, timeout: float = 30
) -> dict[str, Any]:
    """_proxy_to_worker for the proxy routes, with every proxy secret masked
    out of whatever the worker answers."""
    try:
        return await _proxy_to_worker(worker_id, method, path, json=json, timeout=timeout)
    except HTTPException as exc:
        # Only the worker's own words can echo a proxy secret. Our fixed texts
        # carry none, and a short login masked inside one changes it: the key
        # refusal would stop reading as one (_copy_removal_pending).
        if not getattr(exc, "worker_text", False):
            raise
        # The worker's answer for a copy that is gone repeats the slug and proxy
        # id this call asked about, our own words. Masked, a short login such as
        # "copy" would hide that it is gone. Any other text is masked.
        asked = _PROXIED_COPY_PATH.match(path)
        if asked and _worker_says(
            exc.detail, "err.proxy_tunnel.no_proxied_copy_through_proxy", slug=asked.group(1), proxy_id=asked.group(2)
        ):
            raise
        if _worker_error(exc) in ("deploy_target_changed", "confirm_proxy_start_targets", "proxied_copy_stopped"):
            raise  # _safe_worker_detail checked the fields and supplies the message.
        raise HTTPException(status_code=exc.status_code, detail=_mask(exc.detail, proxies.secret_values(definition)))


async def _require_proxy_feature(worker_id: int, kind: str | None = None) -> None:
    features = await _worker_features(worker_id)
    if "proxy_tunnel" not in features:
        raise HTTPException(
            status_code=409,
            detail=t("api.worker_too_old_run_copies"),
        )
    _require_kind_feature(kind, features)


#: Routed deploys on their way (proxy id, worker id, slug). Their copy record
#: goes in before the worker is asked, and the route in the deployment record
#: only once it answered: meanwhile the copy runs alone all the same.
_ROUTING_NOW: set[tuple[int, int, str]] = set()


@contextlib.asynccontextmanager
async def _routing_now(proxy_id: int, worker_id: int, slug: str) -> AsyncIterator[None]:
    key = (int(proxy_id), int(worker_id), slug)
    _ROUTING_NOW.add(key)
    try:
        yield
    finally:
        _ROUTING_NOW.discard(key)


async def _wireguard_copy_tunnels(proxy_id: int) -> list[tuple[int, str, bool]]:
    """Each recorded copy through ``proxy_id`` as (worker id, slug, runs alone),
    for proxies.wireguard_tunnels."""
    out = []
    for c in await database.list_proxied_copies(proxy_id):
        svc = catalog.get_service(c["slug"]) or await _custom_service(c["slug"], reveal=False) or {}
        recorded = await database.get_deployment_spec(c["slug"], worker_id=c["worker_id"])
        # What the copy was built as (save_proxied_copy), and what its record
        # says now: a direct redeploy changes the record, not the copy.
        alone = (
            bool(c.get("runs_alone"))
            or proxies.runs_alone(recorded, svc)
            or proxies.route_of(recorded) == proxy_id
            or (int(proxy_id), int(c["worker_id"]), c["slug"]) in _ROUTING_NOW
        )
        out.append((c["worker_id"], c["slug"], alone))
    return out


#: WireGuard proxies a Test runs for now (api_test_proxy): its throwaway tunnel
#: holds the key, so no copy starts meanwhile.
_WG_TESTING: set[int] = set()
#: After a Test that got no answer, how long the key stays held: the worker
#: removes its throwaway tunnel when its own wait ends (proxy_tunnel.test).
_WG_TEST_GRACE = 30.0


def _release_wireguard_test(proxy_id: int, after: float) -> None:
    if after <= 0:
        _WG_TESTING.discard(proxy_id)
        return
    asyncio.get_running_loop().call_later(after, _WG_TESTING.discard, proxy_id)


#: Orders the WireGuard file checks of creates and edits (_require_own_wireguard_file).
_WG_FILE_LOCK = asyncio.Lock()


def _wireguard_key(definition: dict[str, Any] | None) -> str:
    """The private key of a WireGuard definition, or "" for any other kind."""
    if (definition or {}).get("kind") != "wireguard":
        return ""
    try:
        return vpn_config.parse_wireguard(str((definition or {}).get("wg_config") or "")).private_key
    except vpn_config.VpnConfigError:
        return ""


async def _require_own_wireguard_file(definition: dict[str, Any], proxy_id: int | None = None) -> None:
    """One file is one tunnel, across proxies too: a second proxy with the same
    private key would run a second tunnel with it. Run under _WG_FILE_LOCK."""
    if definition.get("kind") != "wireguard":
        return
    mine = vpn_config.parse_wireguard(str(definition.get("wg_config") or "")).private_key
    for other in await database.list_proxies():
        theirs = other.get("definition") or {}
        if other["id"] == proxy_id or theirs.get("kind") != "wireguard":
            continue
        try:
            key = vpn_config.parse_wireguard(str(theirs.get("wg_config") or "")).private_key
        except vpn_config.VpnConfigError:
            continue
        if hmac.compare_digest(key.encode(), mine.encode()):
            raise HTTPException(
                status_code=409,
                detail=t("api.wireguard_file_in_use", proxy=theirs.get("name") or f"#{other['id']}"),
            )


async def _require_one_wireguard_tunnel(
    proxy: dict[str, Any],
    worker_id: int,
    slug: str,
    svc: dict[str, Any],
    *,
    routed: bool,
    recorded: dict[str, Any] | None = None,
) -> None:
    """One WireGuard file is one peer on the VPN server. Two tunnels with its
    key knock each other off: the server answers only the last one it heard.
    So a WireGuard proxy carries the copies of one tunnel: those that share
    it on one box, or one copy that runs alone."""
    if (proxy.get("definition") or {}).get("kind") != "wireguard":
        return
    if int(proxy["id"]) in _WG_TESTING:
        raise HTTPException(status_code=409, detail=t("api.wireguard_test_running"))
    copies = [c for c in await _wireguard_copy_tunnels(proxy["id"]) if (c[0], c[1]) != (worker_id, slug)]
    copies.append((worker_id, slug, routed or proxies.runs_alone(recorded, svc)))
    if len(proxies.wireguard_tunnels(copies)) > 1:
        raise HTTPException(
            status_code=409,
            detail=t(
                "api.wireguard_one_tunnel",
                name=svc.get("name") or slug,
                proxy=(proxy.get("definition") or {}).get("name") or f"#{proxy['id']}",
            ),
        )


def _require_kind_feature(kind: str | None, features: list[str] | set[str]) -> None:
    """A worker older than a proxy kind refuses it only as an unknown type: say why instead."""
    if kind == "wireguard" and "proxy_wireguard" not in features:
        raise HTTPException(status_code=409, detail=t("api.worker_too_old_wireguard"))


@app.get("/api/proxies")
async def api_list_proxies(request: Request, _auth: dict[str, Any] = Depends(_require_owner)) -> dict[str, Any]:
    """Every proxy, without its secrets, and running copies grouped by exit IP."""
    items = await database.list_proxies()
    copies = await database.list_proxied_copies()
    workers = await database.list_workers()
    for w in workers:
        _parse_worker_json(w)
    rotating = {p["id"] for p in items if (p.get("definition") or {}).get("rotating")}
    views = []
    for p in items:
        view = proxies.public_view(p, [c for c in copies if c["proxy_id"] == p["id"]])
        # The boxes whose own line is this proxy's exit: a copy of a service that
        # already runs there gains nothing. A rotating exit has no one IP.
        view["same_as_lines"] = [] if p["id"] in rotating else proxies.lines_on(workers, view["last_exit_ip"])
        views.append(view)
    # The exit as seen inside the tunnel, never the box's own line. A rotating
    # proxy is scored from its last test exit only (cache-only, no auto-queue).
    ver = ip_quality.config_version()
    config = await database.get_config() or {}
    current_mode = ip_quality.mode(config)
    static_items: dict[str, str | None] = {}
    rotating_items: dict[str, str | None] = {}
    target_ips: list[str | None] = []
    for p, view in zip(items, views, strict=True):
        if p["id"] in rotating:
            tip = egress.public_ip((p.get("state") or {}).get("last_test_exit_ip"))
            target_ips.append(tip)
            if tip:
                rotating_items[tip] = None
        else:
            tip = egress.public_ip(view.get("last_exit_ip"))
            target_ips.append(tip)
            if tip:
                static_items[tip] = None
    for tip in static_items:
        rotating_items.pop(tip, None)
    found = await _ip_scores(static_items, config, config_ver=ver)
    if rotating_items:
        rot_found = await _ip_scores(rotating_items, config, refresh=False, config_ver=ver)
        found = {**rot_found, **found}
    for view, tip in zip(views, target_ips, strict=True):
        score = found.get(tip or "")
        view["ip_score"] = score
        view["ip_quality"] = ip_quality.legacy(score) if score else _fallback_ip_quality(tip, current_mode)
    return {
        "proxies": views,
        "exits": proxies.proxy_exits(workers, rotating),
        # Each box's own public IP, or None when it does not know it: the page
        # says "another IP" only where the worker can check that it is one.
        "box_ips": {str(w["id"]): egress.egress_of(w) for w in workers},
    }


@app.post("/api/proxies")
async def api_create_proxy(request: Request, _auth: dict[str, Any] = Depends(_require_owner)) -> dict[str, Any]:
    try:
        body = await request.json()
        definition = proxies.clean_definition(body if isinstance(body, dict) else {})
    except proxies.ProxyInputError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from None
    except ValueError:
        raise HTTPException(status_code=400, detail=t("api.send_proxy_json_object")) from None
    async with _WG_FILE_LOCK:
        await _require_own_wireguard_file(definition)
        proxy_id = await database.create_proxy(definition)
    if definition.get("reset_day"):
        # The first period starts now; with no start the first hourly sweep
        # would take it for a missed reset and zero what was counted so far.
        await database.update_proxy_state(proxy_id, proxies.reset_state({}, datetime.now(UTC).date()))
    return proxies.public_view(await _proxy_or_404(proxy_id))


#: Settings one paste shares across its proxies; the rest come from each line.
_IMPORT_SHARED = ("rotating", "cap_gb", "cap_threshold_pct", "reset_day")
_IMPORT_LOCK = asyncio.Lock()


@app.post("/api/proxies/import")
async def api_import_proxies(request: Request, _auth: dict[str, Any] = Depends(_require_owner)) -> dict[str, Any]:
    """Read a pasted list of proxies (app/proxy_import.py) and, unless it is a
    dry run, add every line that is ready in one transaction.

    A dry run is the default, so a client that leaves ``dry_run`` out gets the
    preview, never a list of proxies it did not confirm. The answer never holds
    a user, a password or a line's text: only what the preview table shows."""
    try:
        body = await request.json()
    except ValueError:
        raise HTTPException(status_code=400, detail=t("api.send_proxy_json_object")) from None
    if not isinstance(body, dict) or not isinstance(body.get("text"), str):
        raise HTTPException(status_code=400, detail=t("api.proxy_import.send_text"))
    try:
        lines = proxy_import.parse(body["text"], str(body.get("default_kind") or "socks5"))
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from None
    shared = {k: body[k] for k in _IMPORT_SHARED if k in body}
    # The shared settings are checked once, on a stand-in, so a bad cap is one
    # error for the request rather than the same error on every line.
    try:
        proxies.clean_definition({**shared, "name": "x", "kind": "socks5", "host": "example.net", "port": 1})
    except proxies.ProxyInputError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from None
    # One import at a time: two Adds that overlapped would each read the stored
    # list before the other wrote it, and both would add every line.
    async with _IMPORT_LOCK:
        stored = {p["id"]: p["definition"] for p in await database.list_proxies()}
        proxy_import.mark_stored(lines, proxy_import.existing_keys(stored))
        taken = {str(d.get("name") or "") for d in stored.values()}
        names = proxy_import.names(lines, str(body.get("name_prefix") or ""), taken)
        ready: list[tuple[proxy_import.Line, dict[str, Any]]] = []
        for line in lines:
            if not line.ok:
                continue
            try:
                ready.append(
                    (line, proxies.clean_definition(proxy_import.definition(line, names[line.number], shared)))
                )
            except proxies.ProxyInputError as exc:
                line.error = str(exc)
        added: list[dict[str, int]] = []
        if body.get("dry_run", True) is False and ready:
            today = datetime.now(UTC).date()
            # As for one proxy: a reset day starts its first period now.
            items = [(d, proxies.reset_state({}, today) if d.get("reset_day") else {}) for _, d in ready]
            ids = await database.create_proxies(items)
            added = [{"line": line.number, "id": pid} for (line, _), pid in zip(ready, ids, strict=True)]
    return {
        "lines": [line.view() for line in lines],
        "added": added,
        "counts": {
            "ok": len(ready),
            "duplicate": sum(1 for x in lines if x.duplicate_of_line or x.duplicate_of_proxy),
            "error": sum(1 for x in lines if x.error),
            "added": len(added),
        },
    }


@app.patch("/api/proxies/{proxy_id}")
async def api_update_proxy(
    request: Request, proxy_id: int, _auth: dict[str, Any] = Depends(_require_owner)
) -> dict[str, Any]:
    await _proxy_or_404(proxy_id)
    try:
        body = await request.json()
    except ValueError:
        raise HTTPException(status_code=400, detail=t("api.send_proxy_json_object")) from None
    async with _proxy_state_lock(proxy_id):
        # Read again under the lock, so a heartbeat or reset that ran while the
        # body was parsed is neither lost nor allowed to undo this change.
        current = await _proxy_or_404(proxy_id)
        try:
            definition = proxies.clean_definition(body if isinstance(body, dict) else {}, current["definition"])
        except proxies.ProxyInputError as exc:
            raise HTTPException(status_code=400, detail=str(exc)) from None
        # The copies' tunnels run the old key until each is started again, so
        # the key stays this proxy's while it has copies: no new key, and no
        # other kind, which would free the old one for another proxy.
        if (
            _wireguard_key(current["definition"])
            and _wireguard_key(current["definition"]) != _wireguard_key(definition)
            and await database.list_proxied_copies(proxy_id)
        ):
            raise HTTPException(status_code=409, detail=t("api.wireguard_key_in_use"))
        # A proxy made WireGuard keeps its copies: they must already fit in one
        # tunnel (_require_one_wireguard_tunnel).
        if (
            definition.get("kind") == "wireguard"
            and (current["definition"] or {}).get("kind") != "wireguard"
            and len(proxies.wireguard_tunnels(await _wireguard_copy_tunnels(proxy_id))) > 1
        ):
            raise HTTPException(status_code=409, detail=t("api.wireguard_one_tunnel_edit"))
        async with _WG_FILE_LOCK:
            await _require_own_wireguard_file(definition, proxy_id)
            await database.update_proxy_definition(proxy_id, definition)
        # A cap turned on starts a fresh period; one turned off or raised above
        # this period's use lifts the stop and starts the copies it stopped.
        state, release = proxies.cap_change(
            current["definition"], definition, current["state"], datetime.now(UTC).date()
        )
        if state != current["state"]:
            await database.update_proxy_state(proxy_id, state)
        current = {**current, "definition": definition}
    if release:
        await _release_capped_copies({**current, "state": state})
    return proxies.public_view(await _proxy_or_404(proxy_id), await database.list_proxied_copies(proxy_id))


@app.delete("/api/proxies/{proxy_id}")
async def api_delete_proxy(proxy_id: int, _auth: dict[str, Any] = Depends(_require_owner)) -> dict[str, str]:
    await _proxy_or_404(proxy_id)
    # Under the lock a copy being added records itself first, so it is either
    # seen here or finds the proxy gone.
    async with _proxy_state_lock(proxy_id):
        if copies := await database.list_proxied_copies(proxy_id):
            if all(c.get("removing_since") for c in copies):
                raise HTTPException(
                    status_code=409,
                    detail=t("api.copies_through_proxy_still_being"),
                )
            raise HTTPException(status_code=409, detail=t("api.remove_copies_running_through_proxy"))
        await database.delete_proxy(proxy_id)
    await _drop_copy_device_links(proxy_id)
    return {"status": "deleted"}


@app.post("/api/proxies/{proxy_id}/test")
async def api_test_proxy(
    proxy_id: int, worker_id: int | None = None, _auth: dict[str, Any] = Depends(_require_owner)
) -> dict[str, Any]:
    """Bring up a throwaway tunnel on a worker and report the exit IP and country it gets."""
    proxy = await _proxy_or_404(proxy_id)
    worker_id = await _resolve_worker_id(worker_id)
    definition = proxy["definition"]
    await _require_proxy_feature(worker_id, definition.get("kind"))
    # A test is a second tunnel with the same WireGuard key. The VPN server
    # answers only the last peer it heard, so the copies would lose theirs.
    # Checked and reserved under the lock the adds check under, so no copy
    # starts while the test runs, and no second test either.
    worker = await database.get_worker(worker_id) or {}
    box = str(worker.get("name") or f"worker {worker_id}")
    wireguard = definition.get("kind") == "wireguard"
    if wireguard:
        async with _proxy_state_lock(proxy_id):
            if await database.list_proxied_copies(proxy_id):
                raise HTTPException(status_code=409, detail=t("api.wireguard_test_in_use"))
            if proxy_id in _WG_TESTING:
                raise HTTPException(status_code=409, detail=t("api.wireguard_test_running"))
            _WG_TESTING.add(proxy_id)
    settled = False
    try:
        result = await _proxy_worker_call(
            worker_id,
            "POST",
            "/api/proxy-test",
            definition,
            json={"proxy": proxies.worker_proxy_spec(definition)},
            timeout=90,
        )
        # The worker answered, so its throwaway tunnel is gone (proxy_tunnel.test).
        settled = True
    except HTTPException as exc:
        # The worker said why, so it removed its tunnel too. A timeout or no
        # answer may leave it running for a while yet.
        settled = exc.status_code < 500
        # Kept on the proxy, so the reason outlives the toast that showed it.
        await _patch_proxy_state(
            proxy_id,
            {
                "last_test": {
                    "ok": False,
                    "at": datetime.now(UTC).isoformat(timespec="seconds"),
                    "worker": box,
                    "error": str(exc.detail)[:400],
                }
            },
        )
        raise
    finally:
        if wireguard:
            _release_wireguard_test(proxy_id, 0 if settled else _WG_TEST_GRACE)
    now_iso = datetime.now(UTC).isoformat(timespec="seconds")
    exit_ip = egress.public_ip(result.get("exit_ip"))
    country = str(result.get("country") or "") or None
    await _patch_proxy_state(
        proxy_id,
        {
            "last_exit_ip": exit_ip,
            "last_test_exit_ip": exit_ip,
            "last_country": country,
            "last_checked_at": now_iso,
            "last_test": {"ok": True, "at": now_iso, "worker": box, "error": ""},
        },
    )
    # The test is the one place a rotating proxy's exit is looked up.
    _queue_ip_quality(exit_ip)
    return {"exit_ip": exit_ip, "country": country, "ms": result.get("ms"), "worker": box}


async def _patch_proxy_state(proxy_id: int, changes: dict[str, Any]) -> None:
    """Set some keys of a proxy's state on a fresh read.

    A test runs for up to 90 s; writing back the state read before it would
    undo whatever the heartbeats counted meanwhile, a cap hit included.
    """
    async with _proxy_state_lock(proxy_id):
        proxy = await database.get_proxy(proxy_id)
        if proxy:
            await database.update_proxy_state(proxy_id, {**proxy["state"], **changes})


# One lock per proxy, per event loop, around every read-modify-write of
# proxies.state. Heartbeats from several workers, the hourly reset job, a
# manual reset, an edit and a proxy test all write that one JSON column; two
# that overlap across an await would otherwise lose one write (a reset undone,
# a heartbeat's bytes dropped). Keyed by loop because an asyncio.Lock binds to
# the loop it first waits on.
_proxy_state_locks: weakref.WeakKeyDictionary[asyncio.AbstractEventLoop, dict[int, asyncio.Lock]] = (
    weakref.WeakKeyDictionary()
)


def _proxy_state_lock(proxy_id: int) -> asyncio.Lock:
    locks = _proxy_state_locks.setdefault(asyncio.get_running_loop(), {})
    return locks.setdefault(proxy_id, asyncio.Lock())


# One lock per copy, held by the owner's start or stop and by the cap's own starts
# from the mark check to the mark update, so a start the cap decided on can never
# land after the owner's stop.
_proxy_copy_locks: weakref.WeakKeyDictionary[asyncio.AbstractEventLoop, dict[tuple[int, int, str], asyncio.Lock]] = (
    weakref.WeakKeyDictionary()
)


def _proxy_copy_lock(proxy_id: int, worker_id: int, slug: str) -> asyncio.Lock:
    locks = _proxy_copy_locks.setdefault(asyncio.get_running_loop(), {})
    return locks.setdefault((proxy_id, worker_id, slug), asyncio.Lock())


async def _copy_marked_by_cap(proxy_id: int, worker_id: int, slug: str) -> bool:
    return any(
        c["worker_id"] == worker_id and c["slug"] == slug and c.get("stopped_by_cap")
        for c in await database.list_proxied_copies(proxy_id)
    )


async def _proxied_earner(
    recorded: dict[str, Any], docker_conf: dict[str, Any], worker_id: int, proxy_id: int
) -> dict[str, Any]:
    """The earner spec of a proxied copy on ``worker_id``, in the image for its arch.

    Raises proxies.CopyRefused (a ValueError) when the copy cannot get device ids of its own.
    """
    earner = proxies.earner_spec(recorded, docker_conf, proxy_id)
    if not recorded.get("custom_image") and isinstance(docker_conf.get("image_by_arch"), dict):
        worker = await database.get_worker(worker_id) or {}
        arch_image = _image_for_arch(docker_conf, _safe_json(worker.get("system_info", "{}"), {}).get("arch"))
        if arch_image:
            earner["image"] = arch_image
    return earner


async def _proxied_rebuild_targets(
    slug: str, worker_id: int, route: int | None, *, pending_only: bool = False
) -> list[str]:
    return [
        f"p{copy['proxy_id']}"
        for copy in await database.list_proxied_copies()
        if copy["worker_id"] == worker_id
        and copy["slug"] == slug
        and copy["proxy_id"] != route
        and not (copy.get("removing_since") or copy.get("stopped_by_cap"))
        and (not pending_only or copy.get("rename_pending"))
    ]


async def _refresh_proxied_copies(
    slug: str,
    worker_id: int,
    svc: dict[str, Any],
    docker_conf: dict[str, Any],
    recorded: dict[str, Any],
    *,
    pending_only: bool = False,
    expected: dict[str, str] | None = None,
    approve: bool = False,
) -> list[str]:
    """Redeploy this worker's proxied copies of ``slug`` after a confirmed device rename.

    ``approve``: the caller checked the owner's password for this service
    (_step_up_critical), so each copy goes out with its own signed approval, as
    the worker asks of a wallet or node-identity service on another image.

    Each copy is named from its original (``<name>-p<proxy id>``), so a renamed
    original leaves its copies on the old shared name until they are rebuilt
    from the new record. Each goes through the worker's copy deploy, under the
    copy's lock, the way the owner's start does. A redeploy starts the copy, so
    only a copy last reported running is sent, and the worker replaces it only
    if it still runs and nobody stopped it (``only_if_running``, checked under
    the worker's own stop lock): a stop that lands after the report wins. A
    copy the owner stopped, the cap stopped, one being removed, one whose box
    cannot say whether it runs or is too old to check keeps its old name, and
    the note says so. Never raises: the original is already renamed. Returns
    the notes.

    Each copy is marked ``rename_pending`` first and cleared once it is
    rebuilt, so one that kept its old name stays on the service page and a
    later retry (``pending_only``) rebuilds only those.
    """
    # The routed copy IS the service: a routed deploy renames it from its own
    # ids (proxies.routed_spec), never this copy rebuild, which would give it
    # a copy's names.
    route = proxies.route_of(recorded)
    try:
        copies = [
            c
            for c in await database.list_proxied_copies()
            if c["worker_id"] == worker_id and c["slug"] == slug and c["proxy_id"] != route
        ]
        if pending_only:
            copies = [c for c in copies if c.get("rename_pending")]
        else:
            for copy in copies:
                await database.set_proxied_copy_rename_pending(copy["proxy_id"], worker_id, slug, True)
        if not copies:
            return []
        entries = _proxied_reportable(await database.get_worker(worker_id))
    except Exception:  # noqa: BLE001 - the original already runs its new id: report, never raise
        logger.exception("Could not look up the proxied copies of %s on worker %s to rebuild them", slug, worker_id)
        return ["proxied copies on this box: could not be looked up, so some may keep their old device name or id"]
    notes: list[str] = []
    for copy in copies:
        pid = copy["proxy_id"]
        label = f"proxied copy p{pid}"
        entry = next(
            (e for e in entries or [] if e.get("proxy_id") == pid and egress.container_slug(e) == slug),
            None,
        )
        held = (entry or {}).get("held")
        if (
            copy.get("removing_since")
            or copy.get("stopped_by_cap")
            or held is True
            or (held is False and str(entry.get("status") or "") not in _LIVE_STATES)
        ):
            notes.append(f"{label}: stopped, so it keeps its old device name or id; add it again to change it")
            continue
        if entry is None or held is not False:
            notes.append(f"{label}: its box did not report it, so it keeps its old device name or id; add it again")
            continue
        try:
            if why := proxies.refusal(svc):
                raise ValueError(why)
            if missing := proxies.missing_acknowledgements(svc, copy.get("acknowledged")):
                raise ValueError(
                    f"it now needs an acknowledgement it does not have ({', '.join(missing)}); add it again"
                )
            features = await _worker_features(worker_id)
            if "proxied_if_running" not in features:
                raise ValueError(t("api.worker_too_old_rebuild_without"))
            try:
                _require_kind_feature(((await _proxy_or_404(pid))["definition"] or {}).get("kind"), features)
            except HTTPException as exc:
                raise ValueError(exc.detail) from None
            earner = await _proxied_earner(recorded, docker_conf, worker_id, pid)
            # Its new ids are held from the shared-id check until the ledger row is
            # written, and taken before the copy lock, as a deploy takes them.
            async with _device_id_claim(slug, svc, earner["env"]), _proxy_copy_lock(pid, worker_id, slug):
                # Under the lock, as a start: the record read above is older
                # than a removal or a cap stop that took this lock since. A
                # removal the worker has not confirmed keeps the record, marked.
                proxy = await _proxy_or_404(pid)
                current = next(
                    (
                        c
                        for c in await database.list_proxied_copies(pid)
                        if c["proxy_id"] == pid and c["worker_id"] == worker_id and c["slug"] == slug
                    ),
                    None,
                )
                if current is None or current.get("removing_since"):
                    raise ValueError(t("api.removed_meanwhile"))
                # A routed deploy through this proxy that finished while this
                # waited made this copy the service's own earner, named from its
                # own ids: rebuilt as a copy, it would run the copy's ids instead.
                if proxies.route_of(await database.get_deployment_spec(slug, worker_id=worker_id)) == pid:
                    continue
                if proxy["state"].get("capped_at") or current.get("stopped_by_cap"):
                    raise ValueError(t("api.proxy_reached_traffic_cap_2"))
                # Its id is made from the original's new one, so it can match an
                # id another box runs: refused, as a deploy refuses a shared one.
                for key in _per_device_keys(svc):
                    if others := await database.identity_in_use(
                        slug, key, str(earner["env"].get(key) or ""), except_worker=worker_id
                    ):
                        raise ValueError(
                            t("api.new_device_id_already_runs", value=", ".join(await _worker_names(others)))
                        )
                approved = (expected or {}).get(f"p{pid}", "none")
                if approved == "none":
                    raise ValueError(t("api.current_container_needs_replacement_approval"))
                # Built from the new record, the copy may need a tunnel of its own now.
                await _require_one_wireguard_tunnel(proxy, worker_id, slug, svc, routed=False, recorded=recorded)
                await _send_worker_deploy(
                    worker_id,
                    slug,
                    {
                        "earner": earner,
                        "proxy": proxies.worker_proxy_spec(proxy["definition"]),
                        "only_if_running": True,
                        **({"acknowledged": copy["acknowledged"]} if copy.get("acknowledged") else {}),
                    },
                    expected=approved,
                    proxy_id=pid,
                    definition=proxy["definition"],
                    timeout=180,
                    # Signed just before the send, so it never expires waiting.
                    sign_earner=approve,
                )
                # Still under the lock, so no other deploy of this copy lands
                # between this one and its mark. Cleared only if ``recorded``
                # is still the record; a newer one means this rebuild left
                # the copy on the old name, and it is marked.
                await database.settle_proxied_copy_rename_pending(pid, worker_id, slug, recorded)
                if proxies.runs_alone(recorded, svc):
                    await database.mark_proxied_copy_alone(pid, worker_id, slug)
                # The copy runs its new device name now: the ledger retires the old
                # one. Under the lock, so a later deploy of this copy writes after it.
                try:
                    await database.record_identities(slug, worker_id, {f"p{int(pid)}": earner["env"]}, scope="given")
                except Exception:  # noqa: BLE001 - bookkeeping never fails a rebuilt copy
                    logger.exception("Could not record the device ids of the %s copy through proxy %s", slug, pid)
        except (HTTPException, ValueError) as exc:
            detail = exc.detail if isinstance(exc, HTTPException) else str(exc)
            notes.append(f"{label}: keeps its old device name or id ({detail})")
            continue
        if step := catalog.device_link_step(svc, earner["env"]):
            await _register_device(slug, step["id"], earner["env"])
    return notes


@app.get("/api/proxies/{proxy_id}/copies/needs")
async def api_proxied_copy_needs(
    proxy_id: int, slug: str, _auth: dict[str, Any] = Depends(_require_owner), worker_id: int | None = None
) -> dict[str, Any]:
    """What the copy form shows for ``slug`` through this proxy: why it cannot run, or
    what lowers its isolation (each a checkbox) and the volumes of its own it gets.

    ``worker_id`` is the box the copy is for: its volumes come from that box's
    record, as the copy's do (api_add_proxied_copy), and from the catalog
    when there is no box or no record."""
    proxy = await _proxy_or_404(proxy_id)
    svc = catalog.get_service(slug) or await _custom_service(slug, reveal=False)
    if not svc:
        raise HTTPException(status_code=404, detail=t("api.service_not_found", slug=slug))
    refusal = proxies.refusal(svc, kind=(proxy.get("definition") or {}).get("kind"))
    volumes: list[str] = []
    if not refusal:
        recorded = await database.get_deployment_spec(slug, worker_id=worker_id) if worker_id is not None else None
        if recorded:
            # The refusal is read, not caught: an exception's text is not ours to
            # show, and a malformed record's may carry its values, so only its
            # type is logged.
            try:
                if why := proxies.copy_volumes_refusal(recorded, proxy_id):
                    refusal = f"{svc.get('name') or slug}: {why}"
                else:
                    volumes = list(proxies.copy_volumes(recorded, proxy_id))
            except Exception as exc:  # noqa: BLE001 - a malformed record
                logger.warning(
                    "Could not read the volumes of %s's record on worker %s (%s)", slug, worker_id, type(exc).__name__
                )
                refusal = t("api.deploy_worker_first_proxied_copy", name=svc.get("name") or slug)
        else:
            volumes = proxies.copy_volume_names(svc, proxy_id)
    risk = (svc.get("requirements") or {}).get("proxy_risk")
    # Where this service already leaves from the proxy's last seen exit, before
    # Run: the deploy warns about the same thing only after the copy is up.
    same_exit: list[dict[str, Any]] = []
    if not refusal and not (proxy.get("definition") or {}).get("rotating"):
        workers = await database.list_workers()
        for w in workers:
            _parse_worker_json(w)
        itself = (worker_id, proxy_id) if worker_id is not None else None
        same_exit = proxies.same_exit_sources(workers, slug, (proxy.get("state") or {}).get("last_exit_ip"), itself)
    return {
        "refusal": refusal,
        "needs": [] if refusal else proxies.acknowledgements(svc),
        "volumes": [] if refusal else volumes,
        # For the account risk's line: whose terms, and where they are.
        "name": svc.get("name") or slug,
        "risk_source": str(risk.get("source") or "") if isinstance(risk, dict) else "",
        "same_exit": same_exit,
        "devices_per_ip": egress.devices_per_ip_limit(svc),
    }


@app.post("/api/proxies/{proxy_id}/copies")
async def api_add_proxied_copy(
    request: Request, proxy_id: int, body: ProxyCopyRequest, _auth: dict[str, Any] = Depends(_require_owner)
) -> dict[str, Any]:
    """Run a copy of a service already deployed on a worker through this proxy.

    The copy is built from that deployment's own record, so it carries the
    same image, credentials and limits, under its own device names.
    """
    proxy = await _proxy_or_404(proxy_id)
    definition, state = proxy["definition"], proxy["state"]
    if state.get("capped_at"):
        raise HTTPException(status_code=409, detail=state.get("cap_reason") or t("api.proxy_reached_traffic_cap"))
    slug = body.slug
    svc = catalog.get_service(slug) or await _custom_service(slug, reveal=True)
    if not svc:
        raise HTTPException(status_code=404, detail=t("api.service_not_found", slug=slug))
    if svc.get("status") in _UNDEPLOYABLE_STATUSES:
        raise HTTPException(status_code=409, detail=t("api.service_no_longer_available_deployment_2", slug=slug))
    if wallet_seed.seed_key(svc) and await _worker_is_desktop(body.worker_id):
        raise _desktop_wallet_refusal(svc)
    if why := proxies.refusal(svc, kind=definition.get("kind")):
        raise HTTPException(status_code=400, detail=why)
    if missing := proxies.missing_acknowledgements(svc, body.acknowledged):
        raise _acknowledge_refusal(svc.get("name") or slug, missing)
    # Only what this service needs is kept: a stale tick from another service never travels.
    acknowledged = [key for key in proxies.acknowledgements(svc) if key in set(body.acknowledged)]
    worker_id = await _resolve_worker_id(body.worker_id)
    await _require_proxy_feature(worker_id, definition.get("kind"))
    await _require_isolation_feature(svc, await _worker_features(worker_id))
    recorded = await database.get_deployment_spec(slug, worker_id=worker_id)
    if not recorded:
        raise HTTPException(
            status_code=409,
            detail=t("api.deploy_worker_first_proxied_copy", name=svc.get("name") or slug),
        )
    await _require_one_wireguard_tunnel(proxy, worker_id, slug, svc, routed=False, recorded=recorded)
    if proxies.route_of(recorded) == proxy_id:
        raise HTTPException(
            status_code=409, detail=t("api.already_runs_through_proxy_worker", name=svc.get("name") or slug)
        )
    docker_conf = svc.get("docker") or {}
    try:
        earner = await _proxied_earner(recorded, docker_conf, worker_id, proxy_id)
    except proxies.CopyRefused as exc:
        raise HTTPException(status_code=400, detail=f"{svc.get('name') or slug}: {exc}") from exc
    except ValueError as exc:
        # A malformed record: its text is not ours to show, and may carry its
        # values, so only its type is logged.
        logger.warning(
            "Could not build the copy of %s from its record on worker %s (%s)", slug, worker_id, type(exc).__name__
        )
        raise HTTPException(
            status_code=400, detail=t("api.deploy_worker_first_proxied_copy", name=svc.get("name") or slug)
        ) from None
    # A copy keeps its own wallet or node identity once it has run, so the worker
    # checks it as a direct deploy (_validate_critical_spec): on another image it
    # runs only with the owner's password, asked here before anything is recorded.
    # The approval itself is signed by _send_worker_deploy, after the copy's lock,
    # its deploy lock and the target lookup, so no wait can let it expire.
    approve = await _step_up_critical(request, slug, svc, recorded.get("custom_image") or "", body.step_up_password)
    # The record goes in before the worker is asked, under the proxy's lock: a
    # deploy that times out may still finish on the worker, and a copy with no
    # record would be outside the cap and the delete guard.
    async with _proxy_state_lock(proxy_id):
        fresh = await database.get_proxy(proxy_id)
        if not fresh:
            raise HTTPException(status_code=404, detail=t("api.no_such_proxy"))
        if fresh["state"].get("capped_at"):
            raise HTTPException(
                status_code=409, detail=fresh["state"].get("cap_reason") or t("api.proxy_reached_traffic_cap")
            )
        definition = fresh["definition"]
        # Again under the lock the other adds and routed deploys save under, so
        # two at once cannot both pass on the same list.
        await _require_one_wireguard_tunnel(fresh, worker_id, slug, svc, routed=False, recorded=recorded)
        had_record = any(
            c["worker_id"] == worker_id and c["slug"] == slug for c in await database.list_proxied_copies(proxy_id)
        )
        await database.save_proxied_copy(
            proxy_id, worker_id, slug, acknowledged, runs_alone=proxies.runs_alone(recorded, svc)
        )
    # Under the copy's lock, as a rename's rebuild of it: whichever deploy
    # reaches the worker last also sets the mark last. Built from the record
    # read above, so a copy a rename left on the old device name is on the new
    # one now, unless the record changed meanwhile: then this copy has an old
    # name and is marked. A failed deploy leaves the mark as it was.
    async with _proxy_copy_lock(proxy_id, worker_id, slug):
        # Again under the lock, as a start: a removal or a cap stop that held
        # it while this waited wins, so no copy runs without its record.
        fresh = await database.get_proxy(proxy_id)
        current = next(
            (
                c
                for c in await database.list_proxied_copies(proxy_id)
                if c["worker_id"] == worker_id and c["slug"] == slug
            ),
            None,
        )
        if not fresh or current is None or current.get("removing_since"):
            raise HTTPException(status_code=409, detail=t("api.copy_removed_meanwhile_add_again"))
        # A routed deploy through this proxy that finished while this waited made
        # this copy its earner, and the copy record is its own now: it stays.
        if proxies.route_of(await database.get_deployment_spec(slug, worker_id=worker_id)) == proxy_id:
            raise HTTPException(
                status_code=409, detail=t("api.already_runs_through_proxy_worker", name=svc.get("name") or slug)
            )
        if fresh["state"].get("capped_at") or current.get("stopped_by_cap"):
            # Nothing reached the worker: a new copy's record goes, as on a failed deploy.
            if not had_record:
                await database.delete_proxied_copy(proxy_id, worker_id, slug)
            raise HTTPException(
                status_code=409, detail=fresh["state"].get("cap_reason") or t("api.proxy_reached_traffic_cap")
            )
        # An edit made while this waited (a rotated password) is what the copy gets.
        definition = fresh["definition"]
        try:
            result = await _send_worker_deploy(
                worker_id,
                slug,
                {
                    "earner": earner,
                    "proxy": proxies.worker_proxy_spec(definition),
                    **({"acknowledged": acknowledged} if acknowledged else {}),
                },
                expected=(body.expected_containers or {}).get(f"p{proxy_id}", "none"),
                proxy_id=proxy_id,
                definition=definition,
                timeout=180,
                sign_earner=approve,
            )
        except HTTPException as exc:
            # A 504 says the worker may still be deploying: the record stays, so
            # the copy is listed and can be removed. Any other answer is final.
            if exc.status_code != 504 and not had_record:
                await database.delete_proxied_copy(proxy_id, worker_id, slug)
            if body.expected_containers is None and _worker_error(exc) == "deploy_target_changed":
                actual = exc.detail.get("current_container")
                if actual and actual != "none":
                    await _ask_deploy_confirmation(worker_id, slug, {f"p{proxy_id}": actual}, old=False)
            raise
        await database.settle_proxied_copy_rename_pending(proxy_id, worker_id, slug, recorded)
        # Under the lock, so a rename rebuild of this copy cannot write between
        # this deploy and its ledger row.
        try:
            await database.record_identities(slug, worker_id, {f"p{int(proxy_id)}": earner["env"]}, scope="given")
        except Exception:  # noqa: BLE001 - bookkeeping never fails a copy that runs
            logger.exception("Could not record the device ids of the %s copy through proxy %s", slug, proxy_id)
    exit_info = result.get("exit") if isinstance(result.get("exit"), dict) else {}
    exit_ip = egress.public_ip(exit_info.get("ip"))
    workers = await database.list_workers()
    for w in workers:
        _parse_worker_json(w)
    response: dict[str, Any] = {"status": "deployed", "exit_ip": exit_ip, "country": exit_info.get("country") or None}
    # Preflight after the fact: the exit IP is only known once the tunnel is up.
    others = proxies.same_exit_copies(workers, slug, exit_ip, itself=(worker_id, proxy_id))
    if others:
        limit = egress.devices_per_ip_limit(svc)
        response["warning"] = f"{svc.get('name') or slug} already leaves from {exit_ip} on {', '.join(others)}. " + (
            "Its provider allows one device per IP, so this copy earns nothing there."
            if limit == 1
            else "Copies on one IP share its bandwidth, and the provider may limit devices per IP."
        )
    # The copy is a new device: add it to the account as a deploy does, or show the step.
    if step := catalog.device_link_step(svc, earner["env"]):
        registered = await _register_device(slug, step["id"], earner["env"])
        step["registered"] = registered is True
        step["retrying"] = registered is None
        response["device_link"] = _device_link_for(_auth, step)
    await _stamp_in_use(response, slug)
    return response


class ProxiedCopyCommand(BaseModel):
    expected_container: str | None = None
    expected_containers: dict[str, str] | None = None
    group_approval: str | None = None


@app.post("/api/proxies/{proxy_id}/copies/{worker_id}/{slug}/{command}")
async def api_proxied_copy_command(
    proxy_id: int,
    worker_id: int,
    slug: str,
    command: str,
    _auth: dict[str, Any] = Depends(_require_owner),
    body: ProxiedCopyCommand | None = None,
) -> dict[str, Any]:
    if command not in ("start", "stop"):
        raise HTTPException(status_code=400, detail=t("api.command_start_stop"))
    return await _proxied_command(
        proxy_id,
        worker_id,
        slug,
        command,
        expected=body.expected_container if body else None,
        expected_containers=body.expected_containers if body else None,
        group_approval=body.group_approval if body else None,
    )


async def _proxied_command(
    proxy_id: int,
    worker_id: int,
    slug: str,
    command: str,
    *,
    expected: str | None = None,
    expected_containers: dict[str, str] | None = None,
    group_approval: str | None = None,
) -> dict[str, Any]:
    """Start or stop one proxied copy, with the proxy's current settings and its cap."""
    proxy = await _proxy_or_404(proxy_id)
    if command == "start" and proxy["state"].get("capped_at"):
        raise HTTPException(status_code=409, detail=proxy["state"].get("cap_reason") or t("api.proxy_reached_cap"))
    async with _proxy_copy_lock(proxy_id, worker_id, slug):
        if command == "start":
            # Again under the lock: the cap may have stopped the copy while this waited.
            proxy = await _proxy_or_404(proxy_id)
            if proxy["state"].get("capped_at"):
                raise HTTPException(
                    status_code=409, detail=proxy["state"].get("cap_reason") or t("api.proxy_reached_cap")
                )
            approval = (
                {"expected_containers": expected_containers, "group_approval": group_approval}
                if expected_containers is not None
                else {}
            )
            result = await _start_proxied_copy(proxy, worker_id, slug, expected=expected, **approval)
        else:
            result = await _proxy_worker_call(
                worker_id, "POST", f"/api/proxied/{slug}/{proxy_id}/stop", proxy["definition"], timeout=90
            )
        # A start or stop by hand is the owner's decision; a later reset must not undo it.
        await database.set_proxied_copy_capped(proxy_id, worker_id, slug, False)
        _proxy_start_needs_approval.discard((proxy_id, worker_id, slug))
    if isinstance(result, dict) and result.get("warning_wire"):
        # A worker warning with its message key reads in the reader's language (i18n.reword).
        result["warning"] = i18n.reword(result.get("warning"), result["warning_wire"])
    return result


#: Seconds the dashboard waits for a worker to remove a copy: the earner's stop
#: timeout plus the tunnel's 10 s. A removal that takes longer stays pending.
COPY_REMOVE_TIMEOUT = 90

#: Worker answers that leave a removal pending: the worker timed out (it may
#: still be removing) or could not be reached. Any other answer is the worker's
#: own, and final.
_COPY_REMOVE_PENDING = (503, 504)


def _copy_removal_pending(exc: HTTPException) -> bool:
    """Whether a failed copy removal may still happen on the worker.

    A refused key comes back as a 503 (_proxy_to_worker), but the worker
    refused before it acted, so that removal is not pending: it failed.
    """
    return exc.status_code in _COPY_REMOVE_PENDING and exc.detail != _worker_refused_our_key()


#: Copies whose pending removal a heartbeat is finishing right now, so the
#: next heartbeat does not send a second request while the first runs.
_copy_removals_running: set[tuple[int, int, str]] = set()


async def _finish_copy_removal(
    proxy_id: int,
    worker_id: int,
    slug: str,
    *,
    leaving_route: bool = False,
) -> None:
    """The worker confirmed the copy is gone: drop its record and its device's pending link.

    The ids the copy ran with stay in the identity ledger, retired: one with no
    row gets it first when its last heartbeat proves them (_record_removed_proxied_copies).

    A service routed at deploy runs only as its copy through its route, so
    its deployment record goes too once that copy is gone and no other copy
    of it on the worker is still being removed: a removal still waiting for
    another copy keeps it, and the heartbeat's retry that confirms that copy
    (_resume_copy_removals) drops it. A plain copy through another proxy that
    nobody is removing does not keep it: nothing routed runs there any more.
    With ``leaving_route`` the service is about to run from the worker's own
    IP (_deploy): its record stays, without the route, so a direct deploy
    that fails can be tried again with the same settings.
    """
    try:
        reported_info = (await database.get_worker(worker_id) or {}).get("system_info")
    except Exception as exc:  # noqa: BLE001 - the removal itself happened
        logger.warning(
            "Removed %s through proxy %s, but could not read worker %s's system_info: %s",
            slug,
            proxy_id,
            worker_id,
            exc,
        )
        reported_info = None
    await _record_removed_proxied_copies(worker_id, slug, proxy_id)
    await database.delete_proxied_copy(proxy_id, worker_id, slug)
    if leaving_route:
        spec = await database.get_deployment_spec(slug, worker_id=worker_id)
        if spec is not None and proxies.route_of(spec) == proxy_id:
            direct = {k: v for k, v in spec.items() if k != "route"}
            await database.save_deployment(slug=slug, container_id="remote", spec=direct, worker_id=worker_id)
    else:
        await database.remove_unkept_routed_deployment(slug, worker_id)
    try:
        await database.forget_reported_proxied_copy(worker_id, proxy_id, slug, reported_info)
    except Exception as exc:  # noqa: BLE001 - the removal itself happened
        logger.warning(
            "Removed %s through proxy %s, but could not update worker %s's proxied list: %s",
            slug,
            proxy_id,
            worker_id,
            exc,
        )
    await _drop_copy_device_links(proxy_id, slug)


async def _drop_copy_device_links(proxy_id: int, slug: str | None = None) -> None:
    """Drop the pending device links of copies through ``proxy_id`` that no longer run.

    A copy's device id is derived from its original's (proxies.copy_device_id),
    so each pending link is matched against the ids every recorded original of
    its service would get through this proxy. A link whose device still runs,
    the original's own or another copy's, is left alone.
    """
    for row in await database.list_pending_device_links():
        if slug is not None and row["slug"] != slug:
            continue
        link = (catalog.get_service(row["slug"]) or {}).get("device_link") or {}
        if not link.get("id_env"):
            continue
        derived = set()
        for original in await database.get_deployed_env_values(row["slug"], link["id_env"]):
            try:
                derived.add(proxies.copy_device_id(original, proxy_id))
            except ValueError:
                continue
        if row["device_id"] in derived and not await _device_still_deployed(row["slug"], row["device_id"]):
            await database.delete_pending_device_link(row["slug"], row["device_id"])


@app.delete("/api/proxies/{proxy_id}/copies/{worker_id}/{slug}")
async def api_remove_proxied_copy(
    proxy_id: int, worker_id: int, slug: str, _auth: dict[str, Any] = Depends(_require_owner)
) -> Any:
    """Remove a copy and its tunnel on the worker, then its record.

    The record is marked as being removed before the worker is asked. If the
    worker times out or cannot be reached, the mark stays and the answer is 202
    "removing": every heartbeat from that worker asks again until it confirms
    (_resume_copy_removals), so the record never outlives the containers and
    never disappears while they still run.
    """
    return await _remove_copy(proxy_id, worker_id, slug)


async def _remove_copy(proxy_id: int, worker_id: int, slug: str) -> Any:
    """api_remove_proxied_copy without the route: a dict, or a 202 JSONResponse while pending."""
    proxy = await _proxy_or_404(proxy_id)
    if not await database.get_worker(worker_id):
        # The box was deleted or enrolled again under a new id: there is no
        # worker to ask, and keeping the row would also block deleting the proxy.
        await _finish_copy_removal(proxy_id, worker_id, slug)
        return {
            "status": "removed",
            "containers": [],
            "note": t("api.worker_no_longer_exists_only"),
        }
    async with _proxy_copy_lock(proxy_id, worker_id, slug):
        await _record_removed_proxied_copies(worker_id, slug, proxy_id)
        await database.set_proxied_copy_removing(proxy_id, worker_id, slug, True)
        try:
            result = await _proxy_worker_call(
                worker_id, "DELETE", f"/api/proxied/{slug}/{proxy_id}", proxy["definition"], timeout=COPY_REMOVE_TIMEOUT
            )
        except HTTPException as exc:
            if _copy_removal_pending(exc):
                return JSONResponse(
                    status_code=202,
                    content={
                        "status": "removing",
                        "note": t("api.worker_has_not_confirmed_yet"),
                    },
                )
            await database.set_proxied_copy_removing(proxy_id, worker_id, slug, False)
            # A final failure clears the pending mark, which may have been all
            # that kept a record whose routed copy is already gone.
            await database.remove_unkept_routed_deployment(slug, worker_id)
            raise
        await _finish_copy_removal(proxy_id, worker_id, slug)
    return result


async def _resume_copy_removals(copies: list[tuple[int, int, str]]) -> None:
    """Ask a worker again to remove the copies it has not confirmed, and finish each it confirms."""
    for key in copies:
        proxy_id, worker_id, slug = key
        try:
            async with _proxy_copy_lock(*key):
                fresh = [
                    c
                    for c in await database.list_proxied_copies(proxy_id)
                    if c["worker_id"] == worker_id and c["slug"] == slug and c.get("removing_since")
                ]
                proxy = await database.get_proxy(proxy_id)
                if not fresh:
                    continue
                if not proxy:
                    await _finish_copy_removal(proxy_id, worker_id, slug)
                    continue
                # This heartbeat may be the last to list the copy (_remove_copy).
                await _record_removed_proxied_copies(worker_id, slug, proxy_id)
                try:
                    await _proxy_worker_call(
                        worker_id,
                        "DELETE",
                        f"/api/proxied/{slug}/{proxy_id}",
                        proxy["definition"],
                        timeout=COPY_REMOVE_TIMEOUT,
                    )
                except HTTPException as exc:
                    if _copy_removal_pending(exc):
                        continue
                    # The worker answered and could not remove it: the copy is
                    # still there, so it is listed again with its buttons.
                    await database.set_proxied_copy_removing(proxy_id, worker_id, slug, False)
                    await database.remove_unkept_routed_deployment(slug, worker_id)
                    logger.warning(
                        "Worker %s could not remove the copy of %s through proxy %s: %s",
                        worker_id,
                        slug,
                        proxy_id,
                        exc.detail,
                    )
                    continue
                await _finish_copy_removal(proxy_id, worker_id, slug)
                logger.info("Worker %s confirmed the removal of %s through proxy %s", worker_id, slug, proxy_id)
        except Exception as exc:  # noqa: BLE001 - one copy's failure must not strand the others
            logger.warning(
                "Could not resume the removal of %s through proxy %s on worker %s (the next heartbeat tries again): %s",
                slug,
                proxy_id,
                worker_id,
                exc,
            )
        finally:
            _copy_removals_running.discard(key)


async def _queue_copy_removals(worker_id: int) -> None:
    """On a heartbeat: resume this worker's removals that are still waiting for its confirmation."""
    pending = [
        (c["proxy_id"], c["worker_id"], c["slug"])
        for c in await database.list_proxied_copies()
        if c["worker_id"] == worker_id and c.get("removing_since")
    ]
    pending = [key for key in pending if key not in _copy_removals_running]
    if pending:
        _copy_removals_running.update(pending)
        _spawn(_resume_copy_removals(pending))


@app.post("/api/proxies/{proxy_id}/reset-usage")
async def api_reset_proxy_usage(proxy_id: int, _auth: dict[str, Any] = Depends(_require_owner)) -> dict[str, Any]:
    """Start a new traffic period by hand, and start the copies the cap stopped."""
    proxy = await _proxy_or_404(proxy_id)
    started = await _reset_proxy(proxy)
    return {"status": "reset", "started": started}


async def _reset_proxy(proxy: dict[str, Any]) -> list[str]:
    async with _proxy_state_lock(proxy["id"]):
        fresh = await database.get_proxy(proxy["id"]) or proxy
        state = proxies.reset_state(fresh["state"], datetime.now(UTC).date())
        await database.update_proxy_state(proxy["id"], state)
    return await _release_capped_copies({**fresh, "state": state})


async def _release_capped_copies(proxy: dict[str, Any]) -> list[str]:
    """The cap no longer holds: clear its alert and start the copies it stopped."""
    await database.clear_alerts(kind="proxy_cap", subject=str(proxy["id"]))
    _drop_proxy_cap_bell(proxy["id"])
    started: list[str] = []
    for copy in await database.list_proxied_copies(proxy["id"]):
        key = (proxy["id"], copy["worker_id"], copy["slug"])
        if not copy.get("stopped_by_cap") or copy.get("removing_since") or key in _proxy_cap_starting:
            continue
        _proxy_cap_starting.add(key)
        try:
            async with _proxy_copy_lock(*key):
                # The owner may have started or stopped it since the list was read,
                # and a heartbeat may have capped the proxy again.
                async with _proxy_state_lock(proxy["id"]):
                    fresh = await database.get_proxy(proxy["id"])
                    marked = await _copy_marked_by_cap(*key)
                if not fresh or fresh["state"].get("capped_at"):
                    return started
                if not marked:
                    continue
                try:
                    await _start_proxied_copy(fresh, copy["worker_id"], copy["slug"], by_cap=True)
                except HTTPException as exc:
                    if await _cap_start_tripped(proxy["id"], copy["worker_id"], copy["slug"], exc):
                        continue
                    raise
                # The cap may have come back while the start ran: then the mark
                # stays, so the next heartbeat stops it and the next reset starts it.
                async with _proxy_state_lock(proxy["id"]):
                    again = await database.get_proxy(proxy["id"])
                    if again and not again["state"].get("capped_at"):
                        await database.set_proxied_copy_capped(proxy["id"], copy["worker_id"], copy["slug"], False)
            started.append(f"{copy['slug']} on worker {copy['worker_id']}")
        except HTTPException as exc:
            logger.warning(
                "Could not restart %s through proxy %s after a reset (its box's next heartbeat tries again): %s",
                copy["slug"],
                proxy["id"],
                exc.detail,
            )
        finally:
            _proxy_cap_starting.discard(key)
    return started


# Copies whose Start without an approval the worker refused, because it would
# replace a container the worker cannot match to its saved ID. A copy the cap
# stopped stays down until the owner approves it, so _proxied_copy_check says so.
_proxy_start_needs_approval: set[tuple[int, int, str]] = set()


def _start_needs_approval(exc: HTTPException) -> bool:
    """The worker's refusal of a Start that only the owner's approval of the containers can clear."""
    return exc.status_code == 409 and _worker_error(exc) in ("deploy_target_changed", "confirm_proxy_start_targets")


async def _start_proxied_copy(
    proxy: dict[str, Any],
    worker_id: int,
    slug: str,
    *,
    expected: str | None = None,
    expected_containers: dict[str, str] | None = None,
    group_approval: str | None = None,
    by_cap: bool = False,
) -> dict[str, Any]:
    """Start one copy with the current settings and its saved or approved container ID.

    Without ``expected`` the worker compares against its own saved ID, which is
    fresher than the last heartbeat. A worker older than this UI has no checked
    Start and never compared IDs, so it gets the plain Start it always had.

    ``by_cap``: the traffic cap's start, which the worker refuses with
    ``tunnel_tripped`` while the copy's tunnel watchdog holds it (_cap_start_tripped).
    A worker older than that ignores the field and starts it, as before."""
    pid = proxy["id"]
    if expected is not None and expected != "none" and not re.fullmatch(r"[0-9a-f]{64}", expected):
        raise HTTPException(status_code=422, detail=t("api.expected_full_docker_container_id"))
    # Start, a cap reset and a release all come here: a proxy edited to
    # WireGuard after its copies were added must not reach an older worker.
    _require_kind_feature(proxy["definition"].get("kind"), await _worker_features(worker_id))
    body: dict[str, Any] = {"proxy": proxies.worker_proxy_spec(proxy["definition"]), "expected_container": expected}
    if expected_containers is not None:
        body["expected_containers"] = expected_containers
        body["group_approval"] = group_approval
    if by_cap:
        body["unless_tripped"] = True
    try:
        result = await _proxy_worker_call(
            worker_id,
            "POST",
            f"/api/proxied/{slug}/{pid}/start-checked",
            proxy["definition"],
            json=body,
            timeout=90,
        )
    except HTTPException as exc:
        if exc.status_code == 405 or (exc.status_code == 404 and exc.detail == _worker_failure_text(404)):
            result = await _proxy_worker_call(
                worker_id,
                "POST",
                f"/api/proxied/{slug}/{pid}/start",
                proxy["definition"],
                json={"proxy": body["proxy"]},
                timeout=90,
            )
        else:
            if expected is None and expected_containers is None and _start_needs_approval(exc):
                _proxy_start_needs_approval.add((pid, worker_id, slug))
            raise
    _proxy_start_needs_approval.discard((pid, worker_id, slug))
    if isinstance(result, dict) and result.get("durable") is False:
        logger.warning("Started %s through proxy %s: %s", slug, pid, result.get("warning"))
    return result


async def _cap_start_tripped(proxy_id: int, worker_id: int, slug: str, exc: HTTPException) -> bool:
    """Whether the worker refused the cap's start of a copy its tunnel watchdog holds.

    Then the cap lets go of it: the mark is cleared, so neither the next
    heartbeat nor the next reset starts it, and only the owner's Start does."""
    if not (exc.status_code == 409 and _worker_error(exc) == "tunnel_tripped"):
        return False
    await database.set_proxied_copy_capped(proxy_id, worker_id, slug, False)
    logger.warning(
        "Left %s through proxy %s stopped after the cap: its tunnel watchdog stopped it, so it waits for Start",
        slug,
        proxy_id,
    )
    return True


async def _run_proxy_cap_resets() -> None:
    """Scheduler job: start a new period for every proxy whose reset day has come."""
    today = datetime.now(UTC).date()
    for proxy in await database.list_proxies():
        if proxies.reset_due(proxy["definition"], proxy["state"], today):
            await _reset_proxy(proxy)


# Copies a capped proxy could not stop yet, per proxy: (worker_id, slug) -> why.
# Every heartbeat that still reports one running tries again.
_proxy_cap_unstopped: dict[int, dict[tuple[int, str], str]] = {}
# Stops already on their way, so a slow worker is not sent a second one.
_proxy_cap_stopping: set[tuple[int, int, str]] = set()
# Starts of copies the cap stopped (by a reset or a heartbeat retry) on their way,
# so the two paths never send a second start for the same copy.
_proxy_cap_starting: set[tuple[int, int, str]] = set()


def _running(entry: dict[str, Any]) -> bool:
    return str(entry.get("status")) in ("running", "restarting") or str(entry.get("tunnel_status")) in (
        "running",
        "restarting",
    )


async def _account_proxy_traffic(worker_id: int, entries: list[Any]) -> None:
    """Add one heartbeat's tunnel traffic to each proxy, and hold its copies at the cap.

    Heartbeats arrive every 60 s, so the copies can run up to a minute past the
    threshold; the 90% default leaves room for that (docs/proxies.md). While a
    proxy stays capped, every heartbeat that still reports one of its copies
    running stops it again, so a box that was unreachable at the crossing, or
    a copy the UI has no record of, cannot keep spending the allowance.
    """
    by_proxy: dict[int, list[dict[str, Any]]] = {}
    for entry in entries:
        if isinstance(entry, dict) and isinstance(entry.get("proxy_id"), int):
            by_proxy.setdefault(entry["proxy_id"], []).append(entry)
    if not by_proxy:
        return
    # Only traffic of copies the UI recorded on this worker counts, so a worker
    # cannot spend, or cap, a proxy it runs nothing through.
    copies = [c for c in await database.list_proxied_copies() if c["worker_id"] == worker_id]
    recorded = {(c["proxy_id"], c["slug"]) for c in copies}
    # A copy being removed is never started again by the cap.
    held_by_cap = {
        (c["proxy_id"], c["slug"]) for c in copies if c.get("stopped_by_cap") and not c.get("removing_since")
    }
    now = time.time()
    for proxy_id, items in by_proxy.items():
        counted = [e for e in items if (proxy_id, egress.container_slug(e)) in recorded]
        async with _proxy_state_lock(proxy_id):
            proxy = await database.get_proxy(proxy_id)
            if not proxy:
                continue
            state, crossed = proxies.account(proxy["state"], proxy["definition"], worker_id, counted, now)
            await database.update_proxy_state(proxy_id, state)
        # A proxy's exit, seen from inside its tunnel. Derived from reported exits
        # on recorded copies independently of traffic counters. A rotating proxy has
        # a new exit on every reading, so it is looked up only when tested.
        if not (proxy["definition"] or {}).get("rotating"):
            for exit_ip in dict.fromkeys(ip for e in counted if (ip := egress.public_ip(e.get("exit_ip")))):
                _queue_ip_quality(exit_ip)
        if not state.get("capped_at"):
            # A reset whose start failed leaves the copy marked as the cap's and
            # down; while the proxy stays uncapped, every heartbeat tries again.
            retry = {
                slug
                for e in items
                if not _running(e)
                and (proxy_id, slug := egress.container_slug(e)) in held_by_cap
                and (proxy_id, worker_id, slug) not in _proxy_cap_starting
            }
            if retry:
                _proxy_cap_starting.update((proxy_id, worker_id, slug) for slug in retry)
                _spawn(_restart_capped_copies(proxy_id, worker_id, retry))
            continue
        targets = {(worker_id, egress.container_slug(e)) for e in items if _running(e)}
        if crossed:
            # Every recorded copy, on every worker, is asked to stop. Only those
            # that were running are marked as stopped by the cap (see
            # _stop_capped_proxy), so one the owner stopped stays stopped.
            targets |= {(c["worker_id"], c["slug"]) for c in await database.list_proxied_copies(proxy_id)}
        targets = {pair for pair in targets if pair[1] and (proxy_id, *pair) not in _proxy_cap_stopping}
        if targets or crossed:
            _proxy_cap_stopping.update((proxy_id, *pair) for pair in targets)
            _spawn(_stop_capped_proxy({**proxy, "state": state}, targets))


async def _restart_capped_copies(proxy_id: int, worker_id: int, slugs: set[str]) -> None:
    """Start copies the cap stopped and a reset could not start, unless the cap is back."""
    try:
        for slug in sorted(slugs):
            async with _proxy_copy_lock(proxy_id, worker_id, slug):
                async with _proxy_state_lock(proxy_id):
                    fresh = await database.get_proxy(proxy_id)
                    # The owner may have started or stopped it since the heartbeat; that
                    # clears the mark, and the owner's decision stands. The copy lock
                    # keeps that true until this start has landed.
                    marked = await _copy_marked_by_cap(proxy_id, worker_id, slug)
                if not fresh or fresh["state"].get("capped_at"):
                    return
                if not marked:
                    continue
                try:
                    await _start_proxied_copy(fresh, worker_id, slug, by_cap=True)
                except HTTPException as exc:
                    if not await _cap_start_tripped(proxy_id, worker_id, slug, exc):
                        logger.warning(
                            "Could not restart %s through proxy %s after a reset: %s", slug, proxy_id, exc.detail
                        )
                    continue
                # The cap may have come back while the start ran. Then the mark stays, so
                # the next heartbeat stops the copy again and the next reset starts it.
                async with _proxy_state_lock(proxy_id):
                    again = await database.get_proxy(proxy_id)
                    if again and not again["state"].get("capped_at"):
                        await database.set_proxied_copy_capped(proxy_id, worker_id, slug, False)
    finally:
        _proxy_cap_starting.difference_update((proxy_id, worker_id, slug) for slug in slugs)


@i18n.owner_text
async def _stop_capped_proxy(proxy: dict[str, Any], targets: set[tuple[int, str]]) -> None:
    pid = proxy["id"]
    unstopped = _proxy_cap_unstopped.setdefault(pid, {})
    try:
        for worker_id, slug in sorted(targets):
            # The owner's start or stop of this copy waits, so its mark is never overwritten.
            async with _proxy_copy_lock(pid, worker_id, slug):
                try:
                    answer = await _proxy_worker_call(
                        worker_id, "POST", f"/api/proxied/{slug}/{pid}/stop", proxy["definition"], timeout=60
                    )
                    unstopped.pop((worker_id, slug), None)
                    # Stopped, but the worker could not make its record durable: still a stop.
                    if isinstance(answer, dict) and answer.get("durable") is False:
                        logger.warning("Stopped %s at proxy %s's cap: %s", slug, pid, answer.get("warning"))
                    # An older worker does not say; it is taken as running, as before.
                    if isinstance(answer, dict) and answer.get("was_running") is False:
                        continue
                    # A reset or a cap change may have lifted the cap while the stop
                    # was on its way; then the copy goes back up instead.
                    async with _proxy_state_lock(pid):
                        fresh = await database.get_proxy(pid)
                        still_capped = bool(fresh and fresh["state"].get("capped_at"))
                        if still_capped:
                            await database.set_proxied_copy_capped(pid, worker_id, slug, True)
                    if not still_capped and fresh:
                        try:
                            await _start_proxied_copy(fresh, worker_id, slug, by_cap=True)
                        except HTTPException as exc:
                            if await _cap_start_tripped(pid, worker_id, slug, exc):
                                continue
                            # Marked, so the box's next heartbeat starts it.
                            await database.set_proxied_copy_capped(pid, worker_id, slug, True)
                            logger.warning("Could not start %s again through proxy %s: %s", slug, pid, exc.detail)
                except HTTPException as exc:
                    gone = (
                        *_worker_texts("err.proxy_tunnel.no_proxied_copy_through_proxy", slug=slug, proxy_id=pid),
                        *_worker_texts("api.worker_not_found"),
                    )
                    if exc.status_code == 404 and any(text in str(exc.detail) for text in gone):
                        # Already gone from that box, or the box itself is gone: nothing left to stop.
                        unstopped.pop((worker_id, slug), None)
                        continue
                    unstopped[(worker_id, slug)] = str(exc.detail)[:200]
                    logger.warning("Could not stop %s at proxy %s's cap: %s", slug, pid, exc.detail)
    finally:
        _proxy_cap_stopping.difference_update((pid, *pair) for pair in targets)
    message = await _proxy_cap_message(proxy)
    if alert_id := await database.record_alert("proxy_cap", str(pid), message):
        name = (proxy.get("definition") or {}).get("name") or t("alert.proxy_cap.proxy", id=pid)
        _spawn(_push_alert("proxy_cap", str(pid), t("alert.title.proxy_cap", name=name), message, alert_id))
    _set_proxy_cap_bell(pid, (proxy.get("definition") or {}).get("name") or t("alert.proxy_cap.proxy", id=pid), message)


async def _proxy_cap_message(proxy: dict[str, Any]) -> str:
    reason = (proxy.get("state") or {}).get("cap_reason") or t("alert.proxy_cap.reason")
    unstopped = _proxy_cap_unstopped.get(proxy["id"]) or {}
    if not unstopped:
        return t("alert.proxy_cap.stopped", reason=reason)
    names: dict[int, str] = {}
    with contextlib.suppress(Exception):
        names = {w["id"]: w["name"] for w in await database.list_workers()}
    still = ", ".join(
        t("alert.proxy_cap.on", slug=slug, worker=names[wid] if wid in names else t("alert.proxy_cap.worker", id=wid))
        for wid, slug in sorted(unstopped)
    )
    return t("alert.proxy_cap.unstopped", reason=reason, still=still)


def _set_proxy_cap_bell(proxy_id: int, name: str, message: str) -> None:
    global _collector_alerts
    _collector_alerts = [
        *(a for a in _collector_alerts if not (a.get("kind") == "proxy_cap" and a.get("proxy_id") == proxy_id)),
        {"kind": "proxy_cap", "platform": name, "proxy_id": proxy_id, "error": message},
    ]


def _drop_proxy_cap_bell(proxy_id: int) -> None:
    global _collector_alerts
    _proxy_cap_unstopped.pop(proxy_id, None)
    _collector_alerts = [
        a for a in _collector_alerts if not (a.get("kind") == "proxy_cap" and a.get("proxy_id") == proxy_id)
    ]


async def _proxy_cap_alerts() -> list[dict[str, Any]]:
    """Bell entries for every proxy that is capped right now, from the proxies table.

    Derived like _offline_worker_alerts, so neither the hourly rebuild of the
    bell nor a restart can drop a cap that still holds.
    """
    try:
        items = await database.list_proxies()
    except Exception as exc:  # noqa: BLE001 - the bell must not take down collection
        logger.warning("Could not derive proxy cap alerts: %s", exc)
        return []
    out: list[dict[str, Any]] = []
    for proxy in items:
        if (proxy.get("state") or {}).get("capped_at"):
            name = (proxy.get("definition") or {}).get("name") or f"proxy {proxy['id']}"
            out.append(
                {
                    "kind": "proxy_cap",
                    "platform": name,
                    "proxy_id": proxy["id"],
                    "error": await _proxy_cap_message(proxy),
                }
            )
    return out


# ---------------------------------------------------------------------------
# API: Service management (new-style routes matching frontend)
# ---------------------------------------------------------------------------


@app.post("/api/services/{slug}/restart")
async def api_service_restart(
    request: Request, slug: str, worker_id: int | None = None, instance: int = 1
) -> dict[str, Any]:
    return await _svc_restart(request, slug, worker_id, _instance_param(instance))


@app.post("/api/services/{slug}/stop")
async def api_service_stop(
    request: Request, slug: str, worker_id: int | None = None, instance: int = 1
) -> dict[str, Any]:
    return await _svc_stop(request, slug, worker_id, _instance_param(instance))


@app.post("/api/services/{slug}/start")
async def api_service_start(
    request: Request, slug: str, worker_id: int | None = None, instance: int = 1
) -> dict[str, Any]:
    _require_writer(request)
    worker_id = await _resolve_worker_id(worker_id)
    instance = _instance_param(instance)
    result = await _command_and_record(worker_id, "start", slug, instance)
    metrics.record_container_lifecycle("start", slug)
    return result


@app.get("/api/services/{slug}/logs")
async def api_service_logs(
    request: Request, slug: str, lines: int = 50, worker_id: int | None = None, instance: int = 1
) -> dict[str, str]:
    user = _require_writer(request)
    worker_id = await _resolve_worker_id(worker_id)
    copy = _instance_param(instance)
    resp = await _or_routed(
        worker_id,
        slug,
        copy,
        lambda: _proxy_worker_logs(worker_id, slug, lines, instance=copy),
        lambda pid: _proxy_to_worker(
            worker_id, "GET", f"/api/proxied/{slug}/{pid}/logs", params={"lines": max(1, min(lines, 1000))}
        ),
    )
    if not _signed_in_owner(user) and isinstance(resp.get("logs"), str):
        # EarnApp prints its device id and claim link at every start: a writer
        # who restarts it and reads the log, or an API key, must not get what
        # the bell masks.
        resp = {**resp, "logs": await _mask_service_device_ids(slug, resp["logs"])}
    return resp


@app.delete("/api/services/{slug}")
async def api_service_remove(
    request: Request,
    slug: str,
    worker_id: int | None = None,
    delete_volumes: bool = False,
    allow_delete_critical: bool = False,
    only_if_restore_unfinished: bool = False,
    critical_set: str | None = None,
) -> dict[str, Any]:
    return await _svc_remove(
        request, slug, worker_id, delete_volumes, allow_delete_critical, only_if_restore_unfinished, critical_set
    )


# ---------------------------------------------------------------------------
# API: Compose export
# ---------------------------------------------------------------------------


@app.get("/api/compose/{slug}", response_class=PlainTextResponse)
async def api_compose_single(request: Request, slug: str, arch: str | None = None, worker_id: int | None = None):
    """Export a docker-compose.yml for a single service."""
    _require_auth_api(request)
    svc = catalog.get_service(slug)
    if not svc:
        raise HTTPException(status_code=404, detail=t("api.service_not_found", slug=slug))
    gpu_host = await _compose_gpu_host(worker_id)
    try:
        return compose_generator.generate_compose_single(slug, arch=_compose_arch(arch), gpu_host=gpu_host)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc))


class ComposeMultiRequest(BaseModel):
    slugs: list[str]
    # amd64, arm64 or arm (a raw machine name such as aarch64 is accepted too).
    # Absent means the catalog's default image, which is the amd64 build.
    arch: str | None = None
    # The worker the file is for: an AMD or Intel GPU entry names its render node.
    worker_id: int | None = None


async def _compose_gpu_host(worker_id: int | None) -> dict[str, Any] | None:
    """The GPU read of the worker an export is for, from its last heartbeat; None without one."""
    if worker_id is None:
        return None
    worker = await database.get_worker(worker_id)
    if not worker:
        raise HTTPException(status_code=404, detail=t("api.worker_not_found"))
    info = _decoded_worker(worker).get("system_info")
    return gpu.host_from_report(info.get("gpu") if isinstance(info, dict) else None)


def _compose_arch(value: str | None) -> str | None:
    """Validate the export's target architecture; None means the default image."""
    if value is None or not str(value).strip():
        return None
    fam = arch.family(value)
    if fam is None:
        raise HTTPException(
            status_code=400,
            detail=t("api.unknown_architecture_use_one", value=value, families=", ".join(sorted(arch.FAMILIES))),
        )
    return fam


@app.post("/api/compose", response_class=PlainTextResponse)
async def api_compose_multi(
    request: Request,
    body: ComposeMultiRequest,
    _auth: dict[str, Any] = Depends(_require_auth_api),
):
    """Export a docker-compose.yml for multiple services."""
    try:
        return compose_generator.generate_compose_multi(
            body.slugs, arch=_compose_arch(body.arch), gpu_host=await _compose_gpu_host(body.worker_id)
        )
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc))


@app.get("/api/compose", response_class=PlainTextResponse)
async def api_compose_all(request: Request, arch: str | None = None, worker_id: int | None = None):
    """Export a docker-compose.yml for ALL services with Docker images."""
    _require_auth_api(request)
    gpu_host = await _compose_gpu_host(worker_id)
    try:
        return compose_generator.generate_compose_all(arch=_compose_arch(arch), gpu_host=gpu_host)
    except ValueError as exc:
        raise HTTPException(status_code=400, detail=str(exc))


# ---------------------------------------------------------------------------
# API: Earnings
# ---------------------------------------------------------------------------


@app.get("/api/earnings")
async def api_earnings(request: Request) -> list[dict[str, Any]]:
    _require_auth_api(request)
    return await database.get_earnings_summary()


@app.get("/api/earnings/summary")
async def api_earnings_summary(request: Request) -> dict[str, Any]:
    """Aggregated earnings stats for the dashboard."""
    _require_reader(request)
    summary = await database.get_earnings_dashboard_summary()

    # Load config for signup bonus offsets
    all_config = await database.get_config()
    if not isinstance(all_config, dict):
        all_config = {}

    # Include non-USD balances converted to USD in the total.
    # Compute total_adjusted as the sum of clamped per-service adjusted
    # balances (converted to USD) so it always matches the breakdown view.
    all_earnings = await database.get_earnings_summary()
    total_bonus_usd = 0.0
    total_adjusted = 0.0
    # CashPilot-oj4: the count was computed deep in database.py and only ever
    # logged. A total that silently omits holdings is indistinguishable from a
    # correct one, so the number of omissions has to reach the response.
    unpriced_platforms: list[str] = []
    for e in all_earnings:
        slug = e.get("platform", "")
        balance = float(e["balance"])
        currency = e["currency"]

        bonus = 0.0
        with contextlib.suppress(ValueError, TypeError):
            bonus = float(all_config.get(f"{slug}_signup_bonus", "0") or "0")
        adjusted = max(0.0, balance - bonus)

        if currency != "USD":
            # Fall back to the rate the reading was RECORDED at.
            #
            # to_usd consults only the live caches, so a crypto whose rate
            # lookup is merely stale was dropped from the headline total
            # entirely — silently, with nothing on screen saying the figure was
            # incomplete. upsert_earnings preserves fx_rate_usd on every row
            # precisely so a later reader is not left guessing.
            #
            # A stored rate is imperfect (it is the rate at collection time,
            # not now) but it is enormously better than omitting the holding,
            # and the count below says how many rows needed it.
            stored_rate = database._usd_rate(currency, e.get("fx_rate_usd"))
            usd_val = _to_usd_with_stored(balance, currency, stored_rate)
            if usd_val is not None:
                summary["total"] = round(summary["total"] + usd_val, 2)
            elif currency.upper() not in exchange_rates.UNPRICED_BY_DESIGN:
                # Points are not money, so leaving them out does not make the
                # Total partial; the card shows them in their own units.
                unpriced_platforms.append(slug)
                # One account can lack a rate while another holds a priced
                # balance in the same currency. Keep the known portion.
                partial = float(e.get("priced_usd") or 0)
                summary["total"] = round(summary["total"] + partial, 2)
                if balance > 0:
                    adjusted_partial = partial * adjusted / balance
                    total_adjusted += adjusted_partial
                    total_bonus_usd += partial - adjusted_partial
            adj_usd = _to_usd_with_stored(adjusted, currency, stored_rate)
            if adj_usd is not None:
                total_adjusted += adj_usd
            bonus_usd = _to_usd_with_stored(bonus, currency, stored_rate) if bonus > 0 else 0.0
            if bonus_usd is not None:
                total_bonus_usd += bonus_usd
        else:
            total_adjusted += adjusted
            total_bonus_usd += bonus

    # Count active (running) services from worker data.
    #
    # None, not 0, when the count could not be taken. _get_all_worker_containers
    # opens SQLite, so a locked or busy database — or a JSON-decode failure on a
    # worker row — lands here while containers are in fact running, and "0"
    # reads as "nothing is running". Logged at WARNING rather than DEBUG: DEBUG
    # is off in production, so the only two places that could have said anything
    # both said nothing (CashPilot-45k).
    active: int | None = None
    try:
        worker_containers = await _get_all_worker_containers()
        active = sum(1 for s in worker_containers if s.get("status") == "running")
    except Exception as exc:
        logger.warning("Could not count active services, reporting it as unknown: %s", exc)
    summary["active_services"] = active
    # A total that silently omits holdings is indistinguishable from a correct
    # one. The count was already being computed in database.py and only logged;
    # it now reaches the caller so the card can say the figure is partial.
    # Whether anything has ever been read at all. Without this the payload is
    # identical on a fresh install and on an install whose collection has
    # silently stopped — an expired cookie, deleted credentials, a wedged
    # scheduler — and the dashboard states "$0.00" as a measurement in both.
    # A new user's very first view of CashPilot asserted three zero balances in
    # the same typeface those cards will later carry real money in.
    summary["has_readings"] = bool(all_earnings)
    # The day of the newest reading (UTC, YYYY-MM-DD). Every balance keeps its
    # last reading, so a collection that stopped still shows a full total; the
    # card says how old it is rather than present it as current.
    summary["latest_reading"] = max((str(e["date"]) for e in all_earnings if e.get("date")), default=None)
    summary["unpriced_platforms"] = sorted(set(unpriced_platforms))
    summary["total_bonus"] = round(total_bonus_usd, 2)
    summary["total_adjusted"] = round(total_adjusted, 2)
    # The balance total drops every time the user cashes out, so on its own it
    # says how much is waiting, never how much the services have made. Confirmed
    # payouts, valued at the rate they landed at, are the rest of that answer.
    # None, not 0, when the payouts could not be read: 0 would claim nothing was
    # ever cashed out. The base is the figure the balance card shows, so promo
    # credit the card subtracts is not counted back in here.
    paid_out: float | None = None
    unpriced_payouts = 0
    try:
        node_totals = await _node_totals()
        # A provider read node by node has its settlements in the node totals
        # below, which include any payout confirmed before (from the old
        # balance-drop question), so those are left out rather than counted twice.
        paid_out = sum(
            total
            for platform, total in (await database.get_confirmed_payout_totals()).items()
            if platform not in node_totals
        )
        unpriced_payouts = await database.count_unpriced_confirmed_payouts(exclude=set(node_totals))
        # What nodes settled on their own (Mysterium, issue #488) is a payout
        # too: it left the balance and reached the wallet, less the provider's
        # fee. Priced at today's rate, the only one there is for a total that
        # no single day owns. With the fee unknown it is left out and counted
        # like an unpriced payout, so the card says the total is low.
        for node_total in node_totals.values():
            if node_total["settled_gross"] <= 0:
                continue
            settled = node_total["settled"]
            settled_usd = None if settled is None else exchange_rates.to_usd(settled, node_total["currency"])
            if settled_usd is None:
                unpriced_payouts += 1
            else:
                paid_out += settled_usd
    except Exception as exc:  # noqa: BLE001 - the balance cards must still render
        logger.warning("Could not total confirmed payouts, reporting them as unknown: %s", exc)
    balance_shown = summary["total_adjusted"] if summary["total_bonus"] > 0 else summary["total"]
    summary["paid_out"] = None if paid_out is None else round(paid_out, 2)
    summary["earned_all_time"] = None if paid_out is None else round(balance_shown + paid_out, 2)
    # Payouts in a token with no recorded rate are left out of paid_out, so the
    # all-time figure is an understatement by that many; the card says so.
    summary["unpriced_payouts"] = unpriced_payouts
    return summary


@app.get("/api/earnings/daily")
async def api_earnings_daily(request: Request, days: int = 7) -> list[dict[str, Any]]:
    """Daily earnings for charting."""
    _require_auth_api(request)
    if days < 1 or days > 365:
        raise HTTPException(status_code=400, detail=t("api.days_must_between_1_365"))
    return await database.get_daily_earnings(days)


async def _after_first_payout_for_account(slug: str, confirmed: list[dict[str, Any]]) -> bool:
    """Use payouts observed after the account email was set."""
    if not confirmed:
        return False

    stamps = await database.get_config_updated_at()
    since = stamps.get(f"{slug}_email")
    # Both stamps are UTC SQLite timestamps. An older record may belong to a
    # previous account, and a stamp at the same second cannot establish order.
    return bool(since and any((payout.get("detected_at") or "") > since for payout in confirmed))


@app.get("/api/earnings/breakdown")
async def api_earnings_breakdown(request: Request) -> list[dict[str, Any]]:
    """Per-service earnings breakdown with cashout eligibility."""
    _require_reader(request)
    rows = await database.get_earnings_per_service()

    # Load config for per-service signup bonus offsets
    all_config = await database.get_config()
    if not isinstance(all_config, dict):
        all_config = {}

    # The payout dialog's dashboard link is an account link: a removed referral
    # service gets none (Eligibility.link_shown).
    in_use = await _eligibility()
    result = []
    for row in rows:
        slug = row["platform"]
        svc = catalog.get_service(slug)
        cashout = (svc.get("cashout", {}) if svc else {}) or {}
        after_first = cashout.get("min_after_first") is not None and await _after_first_payout_for_account(
            slug, await database.get_payouts(slug, confirmed_only=True)
        )
        min_amount = payouts.min_payout(svc, after_first=after_first)
        balance = float(row["balance"])
        projection_balance = float(row.get("largest_balance", balance))
        eligible, comparable_min = payouts.cashout_eligibility(
            projection_balance, svc, row.get("currency"), after_first=after_first
        )
        prev_balance = float(row.get("prev_balance", 0))
        delta = row.get("delta", balance - prev_balance)

        # Signup bonus offset (stored in config as {slug}_signup_bonus)
        signup_bonus = 0.0
        with contextlib.suppress(ValueError, TypeError):
            signup_bonus = float(all_config.get(f"{slug}_signup_bonus", "0") or "0")
        # Twelve decimals (one piconero), like payouts.detect: four showed a
        # 0.01599128 BTC balance as 0.016, more than the user has, and turned a
        # small daily mining gain into "no change".
        balance_adjusted = round(max(0.0, balance - signup_bonus), 12)

        entry = {
            "platform": slug,
            "name": svc["name"] if svc else slug,
            "balance": round(balance, 12),
            "balance_adjusted": balance_adjusted,
            "signup_bonus": round(signup_bonus, 12),
            "currency": row["currency"],
            "last_updated": row["date"],
            "delta": round(delta, 12),
            "cashout": {
                "eligible": eligible,
                "projection_balance": round(projection_balance, 12),
                "min_amount": min_amount,
                "min_amount_exclusive": cashout.get("min_exclusive") is True,
                # The threshold in the same unit as the balance above, or None
                # when the two cannot be reconciled. Eligibility is decided on
                # this one; min_amount stays as the catalog declares it so the
                # provider's own wording is still available to the UI.
                "min_amount_comparable": comparable_min,
                "min_amount_currency": payouts.min_payout_currency(svc),
                "method": cashout.get("method", "redirect"),
                "dashboard_url": cashout.get("dashboard_url", "") if in_use.link_shown(slug) else "",
                "notes": catalog.translate(f"{slug}.cashout.notes", cashout.get("notes", ""), i18n.current()),
            },
        }
        result.append(entry)
    return result


@app.get("/api/earnings/history")
async def api_earnings_history(request: Request, period: str = "week") -> list[dict[str, Any]]:
    _require_auth_api(request)
    if period not in ("week", "month", "year", "all"):
        raise HTTPException(status_code=400, detail=t("api.period_must_week_month_year"))
    return await database.get_earnings_history(period)


@app.get("/api/health/scores")
async def api_health_scores(request: Request, days: int = 7) -> list[dict[str, Any]]:
    """Health scores for all services."""
    _require_reader(request)
    if days < 1 or days > 90:
        raise HTTPException(status_code=400, detail=t("api.days_must_between_1_90"))
    scores = await database.get_health_scores(days)
    # Enrich with service names
    for s in scores:
        svc = catalog.get_service(s["slug"])
        s["name"] = svc["name"] if svc else s["slug"]
    return scores


@app.post("/api/collect")
async def api_collect(request: Request) -> dict[str, str]:
    _require_writer(request)
    _spawn(_run_collection())
    return {"status": "collection_started"}


_MAX_ALERT_ERROR_LEN = 200


@app.get("/api/earnings/flatlines")
async def api_earnings_flatlines(request: Request) -> list[dict[str, Any]]:
    """Services that are running but whose balance has stopped moving."""
    _require_auth_api(request)
    return await database.get_flatlined_services(quiet_days=_quiet_days_by_platform())


async def _credential_report() -> list[dict[str, Any]]:
    """The credential health rows (app/credential_expiry.report) from stored config.

    The values are decrypted so a JWT's own expiry can be read. They stay
    inside this call: the rows carry dates, never the value.
    """
    updated = await database.get_config_updated_at()
    try:
        values = await database.get_config()
    except Exception:  # noqa: BLE001 - a value-less report is still a report
        values = {}
    if not isinstance(values, dict):
        values = {}
    rows = credential_expiry.report(updated, values, _rejected_credentials())
    # An imported login nobody has tried yet has no health: its saved date
    # would read as "in date" with no provider ever asked.
    waiting = await database.import_waiting_slugs()
    return [
        row for row in rows if row.get("service") not in waiting and not _is_dead_service(str(row.get("service") or ""))
    ]


def _rejected_credentials() -> set[str]:
    """Services whose latest collection the provider REJECTED.

    That is evidence about the credential, where its age is only a guess, so it
    wins over both the lifetime table and a JWT's own claim.
    """
    return {
        a.get("platform")
        for a in _collector_alerts
        if a.get("kind", "collector") == "collector"
        and a.get("category") == "auth"
        and not _is_dead_service(str(a.get("platform") or ""))
    }


# --- Money waiting (app/obligations.py, docs/reminders.md) ---

#: Above this many pushes in one run, one summary push goes out instead.
OBLIGATION_SUMMARY_OVER = 3


def _obligation_zone(name: str | None) -> Any:
    """A tzinfo for an IANA name, or None when it is unset or unknown here."""
    from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

    if not name or name.strip().upper() == "UTC":
        return None
    try:
        return ZoneInfo(name.strip())
    except (ZoneInfoNotFoundError, ValueError):
        return None


async def _obligations_now() -> datetime:
    """Now, in the first owner's timezone, then the container's TZ, then UTC.

    "Today" decides which day a deadline falls on, and the push hours are the
    owner's waking hours, not the server's.
    """
    try:
        owner = await database.get_owner_timezone()
    except Exception:  # noqa: BLE001 - a missing preference is not a failure
        owner = None
    zone = _obligation_zone(owner) or _obligation_zone(os.environ.get("TZ")) or UTC
    return datetime.now(zone)


def _readings_by_day(history: list[dict[str, Any]], currency: str | None) -> list[tuple[Any, float]]:
    """One reading per day in the current unit, oldest first; the newest of a day wins."""
    by_day: dict[Any, float] = {}
    for row in history:
        if currency and str(row.get("currency") or "USD").upper() != currency.upper():
            continue
        try:
            day = datetime.fromisoformat(str(row["date"])[:10]).date()
            by_day[day] = float(row["balance"])
        except (KeyError, TypeError, ValueError):
            continue
    return sorted(by_day.items())


@dataclasses.dataclass(frozen=True)
class Eligibility:
    """One read of what this install uses: the in-use decision every surface reads.

    The service API's ``in_use``, the reminders (docs/reminders.md), the daily
    rewards, the claims panel and the bell's account links all come from one
    snapshot per request (_eligibility). A referral provider's account links
    show only for a slug in ``in_use``, its referral signup only for a slug
    that is surely not in use (``state`` False). A slug whose inputs could not
    be read is unknown (``state`` None) and shows neither.
    """

    in_use: frozenset[str] = frozenset()
    #: Slugs that may be in use but an input could not be read.
    unknown: frozenset[str] = frozenset()
    #: Every slug not in use is unknown: deployments, workers or balances failed.
    all_unknown: bool = False
    #: In use or holding a balance: the reminders and the inactivity clocks.
    #: A removed service keeps its balance reminders here, never its links.
    money: frozenset[str] = frozenset()
    #: Strict in-use view without unverified tracking-only rows, for claims bell.
    claims_in_use: frozenset[str] | None = None
    claims_unknown: frozenset[str] | None = None

    def for_claims(self) -> Eligibility:
        """Strict eligibility view for Daily rewards/bell without re-reading the DB."""
        if self.claims_in_use is None:
            return self
        return Eligibility(
            in_use=self.claims_in_use,
            unknown=self.claims_unknown if self.claims_unknown is not None else self.unknown,
            all_unknown=self.all_unknown,
            money=self.money,
        )

    def state(self, slug: str) -> bool | None:
        if slug in self.in_use:
            return True
        if self.all_unknown or slug in self.unknown:
            return None
        return False

    def link_shown(self, slug: str) -> bool:
        """Whether an account link of ``slug`` may show: always for a provider
        without a referral link, else only while the service is surely in use."""
        return not _is_referral(slug) or slug in self.in_use


def _is_referral(slug: str) -> bool:
    ref = (catalog.get_service(slug) or {}).get("referral") or {}
    return bool(ref.get("code") and ref.get("signup_url"))


def _docker_slugs() -> set[str]:
    """Catalog slugs deployable on a Docker host (reusing catalog docker.image)."""
    return {
        svc["slug"]
        for svc in catalog.get_services()
        if svc.get("slug") and str((svc.get("docker") or {}).get("image") or "").strip()
    }


def _android_slugs() -> set[str]:
    """Catalog slugs that can run on an Android phone (reusing catalog platforms)."""
    return {
        svc["slug"] for svc in catalog.get_services() if svc.get("slug") and "android" in (svc.get("platforms") or [])
    }


def _parse_json_strict(raw: Any, expected: type) -> tuple[Any, bool]:
    """Decode a worker JSON column; return (value, ok). ok is False on bad JSON or wrong type."""
    if isinstance(raw, expected):
        return raw, True
    if not isinstance(raw, str):
        return expected(), False
    try:
        parsed = json.loads(raw)
    except (json.JSONDecodeError, TypeError):
        return expected(), False
    if not isinstance(parsed, expected):
        return expected(), False
    return parsed, True


def _worker_unknown_slugs(worker: Any) -> tuple[set[str], bool]:
    """Slugs a worker row leaves unproven: ``(slugs, all_unknown)``.

    Delegates inventory trust to ``placement.eligibility_inventory_incomplete``
    (which shares ``heartbeat_partial`` and ``inventory_state`` with
    ``fleet_inventory``), and adds malformed-shape handling on top. An offline
    transition does not make a previously incomplete inventory complete. Blank
    string slugs (``""``) from pre-upgrade rows are skipped rather than treated
    as malformed.
    """
    if not isinstance(worker, dict):
        return set(), True
    info, info_ok = _parse_json_strict(worker.get("system_info", "{}"), dict)
    if not info_ok:
        return set(), True
    is_android = placement.is_android(info)
    field = "apps" if is_android else "containers"
    items, items_ok = _parse_json_strict(worker.get(field, "[]"), list)
    malformed = not items_ok or any(_is_malformed_heartbeat_entry(entry) for entry in items)
    if malformed:
        return (_android_slugs(), False) if is_android else (_docker_slugs(), False)
    if is_android and info.get("apps_listed") is False:
        return _android_slugs(), False
    if placement.eligibility_inventory_incomplete(worker, info=info):
        return _docker_slugs(), False
    return set(), False


def _worker_presence_slugs(worker: Any) -> tuple[set[str], set[str], bool]:
    """Presence-only reader for one worker row: ``(present_slugs, unknown_slugs, all_unknown)``.

    Avoids display-only parsers (such as ``layers_ui.fence`` and ``i18n.reword``)
    so malformed display fields on one worker can never discard valid presence
    evidence on that worker or another box.
    """
    if not isinstance(worker, dict):
        return set(), set(), True
    info, info_ok = _parse_json_strict(worker.get("system_info", "{}"), dict)
    if not info_ok:
        return set(), set(), True
    is_android = placement.is_android(info)
    present: set[str] = set()
    unknown: set[str] = set()
    if is_android:
        apps, apps_ok = _parse_json_strict(worker.get("apps", "[]"), list)
        if not apps_ok:
            return set(), _android_slugs(), False
        for a in apps:
            if not isinstance(a, dict):
                continue
            slug = a.get("slug")
            if isinstance(slug, str) and slug.strip():
                present.add(slug)
        return present, unknown, False
    containers, containers_ok = _parse_json_strict(worker.get("containers", "[]"), list)
    if not containers_ok:
        unknown |= _docker_slugs()
    else:
        for c in containers:
            if not isinstance(c, dict):
                continue
            slug = c.get("slug")
            if isinstance(slug, str) and slug.strip() and c.get("status") != "missing":
                present.add(slug)
    try:
        for e in proxies.routed_entries({"system_info": info}):
            if not isinstance(e, dict):
                continue
            rslug = e.get("slug")
            if isinstance(rslug, str) and rslug.strip() and e.get("status") != "missing":
                present.add(rslug)
    except Exception as exc:  # noqa: BLE001 - unreadable routed data degrades to unknown, never raises
        logger.warning("In use: could not read worker routed entries: %s", type(exc).__name__)
        unknown |= _docker_slugs()
    return present, unknown, False


def _offline_worker_slugs(worker: Any) -> tuple[set[str], bool]:
    """Presence-only reader for an offline worker's last reported slugs: ``(slugs, all_unknown)``.

    Avoids display-only parsers (such as ``layers_ui.fence``) so malformed
    display fields on an offline worker can never fail eligibility or a
    completed deploy. Any unreadable field preserves uncertainty for that worker.
    """
    present, unknown, all_unknown = _worker_presence_slugs(worker)
    return present | unknown, all_unknown


async def _eligibility(
    deployments: list[dict[str, Any]] | None = None,
    containers: list[dict[str, Any]] | None = None,
    workers: list[dict[str, Any]] | None = None,
    *,
    tracking_rows: bool = True,
) -> Eligibility:
    """Read every input of the in-use decision once and decide it (Eligibility).

    In use: a deployment row (``external`` ones included: saving a complete
    credential set creates one, and a removal deletes it while the
    credentials stay), a worker reporting it (containers and phone apps; a
    ``missing`` entry is a row the worker no longer runs, so it is not), or a
    latest balance above 0 in any currency. A removal from the whole fleet
    (database.removed_slugs) beats a balance: the account and signup links
    follow the removal, while the balance still drives the reminders
    (``money``). Callers that already read the deployments, containers or
    workers pass them in.

    A service whose catalog names account_fields (a node that runs before it
    is on an account, such as MystNodes) is in use only once every one of them
    is saved (_off_account): until then its card keeps the referral signup.

    Services that share one provider account (referral.account_group) are in
    use together: a Kryptex coin in use puts the account of every Kryptex coin
    in use.

    Any input that cannot be read makes the slugs it decides unknown, never
    "not in use": an unknown slug shows no account link and no signup. Slugs
    reported only by an offline worker are unknown until another input proves
    them in use.

    ``tracking_rows=False`` is the daily rewards' rule (_claims_in_use): an
    ``external`` row only says a login is saved, and a login that never worked
    (an older import, a typo) would make a reward due for an account nobody
    has. Such a row counts once the provider has answered for it, a reading of
    any balance.
    """
    all_unknown = False
    tracking: set[str] = set()
    unknown: set[str] = set()
    try:
        if workers is None:
            workers = await database.list_workers()
    except Exception as exc:  # noqa: BLE001 - an unread input makes the rest unknown
        logger.warning("In use: could not read workers: %s", type(exc).__name__)
        workers, all_unknown = [], True
    online_present: set[str] = set()
    if containers is None:
        containers = []
        for w in workers:
            if not isinstance(w, dict):
                all_unknown = True
                continue
            if w.get("status") != "online":
                continue
            try:
                w_present, w_unknown, w_all = _worker_presence_slugs(w)
                online_present |= w_present
                unknown |= w_unknown
                if w_all:
                    all_unknown = True
            except Exception as exc:  # noqa: BLE001 - isolate malformed worker without dropping others
                logger.warning("In use: could not read online worker presence: %s", type(exc).__name__)
                all_unknown = True
    try:
        if deployments is None:
            deployments = await database.get_deployments()
    except Exception as exc:  # noqa: BLE001
        logger.warning("In use: could not read deployments: %s", type(exc).__name__)
        deployments, all_unknown = [], True
    running: set[str] = set(online_present)
    strict_running: set[str] = set(online_present)
    for d in deployments:
        if not isinstance(d, dict):
            all_unknown = True
            continue
        slug = d.get("slug")
        if isinstance(slug, str) and slug.strip():
            if d.get("status") == "external":
                tracking.add(slug)
                if tracking_rows:
                    running.add(slug)
            else:
                running.add(slug)
                strict_running.add(slug)
        elif slug is not None:
            all_unknown = True
    for c in containers:
        if not isinstance(c, dict):
            all_unknown = True
            continue
        slug = c.get("slug")
        if slug is not None and not isinstance(slug, str):
            all_unknown = True
            continue
        if isinstance(slug, str) and slug.strip() and c.get("status") != "missing":
            running.add(slug)
            strict_running.add(slug)
    try:
        # Every row, not one per platform: a platform with two currencies has two.
        summary = await database.get_earnings_summary()
        holding = {r["platform"] for r in summary if (r.get("balance") or 0) > 0}
        # A tracking-only row counts once the provider has answered for it.
        answered = tracking & {r["platform"] for r in summary}
        running |= answered
        strict_running |= answered
    except Exception as exc:  # noqa: BLE001
        logger.warning("In use: could not read balances: %s", type(exc).__name__)
        holding, all_unknown = set(), True
    try:
        removed = await database.removed_slugs()
    except Exception as exc:  # noqa: BLE001
        logger.warning("In use: could not read removals: %s", type(exc).__name__)
        removed = set()
        unknown |= holding - running
    in_use = running | (holding - removed - unknown)
    claims_in_use = strict_running | (holding - removed - unknown)
    money = running | holding
    # By design: every removed Docker slug (with or without a balance) becomes
    # unknown (None) while a Docker/Desktop inventory is incomplete, because an
    # untrusted worker could be running it again.
    for w in workers:
        w_unknown, w_all = _worker_unknown_slugs(w)
        unknown |= w_unknown
        if w_all:
            all_unknown = True
    # Slugs last reported by an offline worker are unknown unless another input proves them in use.
    for w in workers:
        if not isinstance(w, dict) or w.get("status") == "online":
            continue
        try:
            o_unknown, o_all = _offline_worker_slugs(w)
            unknown |= o_unknown
            if o_all:
                all_unknown = True
        except Exception as exc:  # noqa: BLE001 - preserve uncertainty instead of failing the caller
            logger.warning("In use: could not read offline worker slugs: %s", type(exc).__name__)
            all_unknown = True
    account_read_ok = True
    unreadable_accounts: set[str] = set()
    try:
        off, unreadable_accounts = await _off_account(in_use | money)
    except Exception as exc:  # noqa: BLE001
        logger.warning("In use: could not read the account fields: %s", type(exc).__name__)
        account_read_ok = False
        off = {slug for slug in in_use | money if _account_fields(slug)}
        unknown |= off & in_use
    if unreadable_accounts:
        unknown |= unreadable_accounts & in_use
    in_use -= off | unreadable_accounts
    claims_in_use -= off | unreadable_accounts
    claims_unknown = set(unknown)
    # A balance keeps reminders even when the service is removed or its login is cleared.
    # When the account read failed (or a required credential could not be decrypted),
    # keep deployed slugs in money so due reminders still display (with unknown link
    # eligibility, so without a URL).
    if account_read_ok:
        money -= off - holding
    for members in _account_groups().values():
        if members & in_use:
            in_use |= members
        elif all_unknown or members & unknown:
            unknown |= members
        if members & claims_in_use:
            claims_in_use |= members
        elif all_unknown or members & claims_unknown:
            claims_unknown |= members
    return Eligibility(
        in_use=frozenset(in_use),
        unknown=frozenset(unknown - in_use),
        all_unknown=all_unknown,
        money=frozenset(money),
        claims_in_use=frozenset(claims_in_use),
        claims_unknown=frozenset(claims_unknown - claims_in_use),
    )


def _account_groups() -> dict[str, set[str]]:
    """referral.account_group -> its catalog slugs (services/_schema.yml)."""
    groups: dict[str, set[str]] = {}
    for svc in catalog.get_services():
        group = ((svc.get("referral") or {}).get("account_group") or "").strip()
        if group and svc.get("slug"):
            groups.setdefault(group, set()).add(svc["slug"])
    return groups


def _account_fields(slug: str) -> list[str]:
    """The catalog's referral.account_fields of ``slug`` (services/_schema.yml)."""
    ref = (catalog.get_service(slug) or {}).get("referral") or {}
    return [str(name) for name in ref.get("account_fields") or []]


async def _off_account(slugs: set[str]) -> tuple[set[str], set[str]]:
    """Classify ``slugs`` with catalog ``account_fields`` as ``(off, unreadable)``.

    Each name is a collector credential, saved in Settings as ``<slug>_<name>``.
    A genuinely missing or blank value puts the slug in ``off``; an encrypted
    value that could not be decrypted with the current key puts the slug in
    ``unreadable`` so eligibility treats it as unknown rather than missing.
    A slug without ``account_fields`` is in neither set.
    """
    marked = {slug: fields for slug in slugs if (fields := _account_fields(slug))}
    if not marked:
        return set(), set()
    config = await database.get_config() or {}
    unreadable_keys: frozenset[str] = getattr(config, "unreadable_keys", frozenset())
    off: set[str] = set()
    unreadable: set[str] = set()
    for slug, fields in marked.items():
        keys = [f"{slug}_{name}" for name in fields]
        if any(k not in unreadable_keys and not str(config.get(k) or "").strip() for k in keys):
            off.add(slug)
        elif any(k in unreadable_keys for k in keys):
            unreadable.add(slug)
    return off, unreadable


async def _obligation_facts(now: datetime, snapshot: Eligibility) -> dict[str, obligations.ServiceFacts]:
    """What the engine needs, for every catalog service this install uses or holds a balance at
    (Eligibility.money: a removed service keeps its inactivity clocks)."""
    from app.collectors import COLLECTOR_MAP

    summary = {r["platform"]: r for r in await database.get_earnings_summary()}
    in_use = snapshot.money

    credentials: dict[str, list[dict[str, Any]]] = {}
    updated = await database.get_config_updated_at()
    rejected = _rejected_credentials()
    for row in await _credential_report():
        due = None
        if row.get("expires_at"):
            due = datetime.fromisoformat(row["expires_at"]).astimezone(now.tzinfo).date()
        elif row.get("expected_lifetime_hours") is not None:
            left = float(row["expected_lifetime_hours"]) - float(row.get("age_hours") or 0)
            due = (now + timedelta(hours=left)).date()
        credentials.setdefault(row["service"], []).append(
            {
                "field": row["field"],
                "status": row["status"],
                "due": due,
                "occurrence": updated.get(f"{row['service']}_{row['field']}", ""),
                "rejected": row["service"] in rejected,
            }
        )

    facts: dict[str, obligations.ServiceFacts] = {}
    for slug in sorted(in_use):
        svc = catalog.get_service(slug)
        if not svc or svc.get("status") == "dead":
            continue
        row = summary.get(slug) or {}
        currency = str(row.get("currency") or "").upper() or None
        balance = float(row["balance"]) if row.get("balance") is not None else None
        balance_usd = None
        if balance is not None and currency:
            balance_usd = balance if currency == "USD" else exchange_rates.to_usd(balance, currency)
        service_facts = obligations.ServiceFacts(
            balance=balance,
            currency=currency,
            balance_usd=balance_usd,
            minimum=payouts.min_payout_in(svc, currency) if currency else None,
            collected=slug in COLLECTOR_MAP,
            credentials=credentials.get(slug, []),
        )
        # History only for a service with a clock rule: 5 of them today.
        if balance is not None and any("since" in r["when"] for r in svc.get("obligations") or []):
            history = await database.get_balance_history(slug, days=database.RETENTION_DAYS + 1)
            service_facts.readings = _readings_by_day(history, currency)
            service_facts.payouts = sorted(
                d
                for p in await database.get_payouts(slug)
                if (d := obligations.as_date(p.get("detected_at"))) is not None
            )
        facts[slug] = service_facts
    return facts


def _drop_account_links(items: list[obligations.Item], snapshot: Eligibility) -> None:
    """A reminder of a referral provider not surely in use (removed with a
    balance left, or unknown) keeps its text and loses its link."""
    for item in items:
        if not snapshot.link_shown(item.slug):
            item.url = ""


async def _evaluate_obligations() -> tuple[obligations.Evaluation, datetime]:
    """Evaluate every reminder now, and store the clock starts seen for the first time.

    The panel calls this on each request and the hourly job on each run, so
    there is no cache to go stale and nothing to restore after a restart.
    """
    now = await _obligations_now()
    snapshot = await _eligibility()
    facts = await _obligation_facts(now, snapshot)
    state = await database.get_obligation_state()
    # The panel reads it in the page's language, the hourly push in the owner's.
    locale = i18n.current()
    services = [catalog.localized_service(svc, locale) for svc in catalog.get_services()]
    evaluation = obligations.evaluate(services, facts, state, now.date())
    _drop_account_links(evaluation.items, snapshot)
    if evaluation.anchors:
        await database.set_obligation_anchors(evaluation.anchors)
    return evaluation, now


@i18n.owner_text
async def _run_obligations() -> None:
    """Hourly: push each reminder that reached a new stage, once.

    Through the alert pipeline every other push uses: one alerts row per stage
    (the dedupe), a delivery that reached no channel releases its row so the
    next run retries. These alerts rows never reach the bell: "obligation" is
    not in the restore allowlist and nothing adds it to _collector_alerts. The
    bell shows fixed-date reminders on its own, worked out on each read as
    kind "reminder" (_reminder_bell). No startup run: a
    restart must not burst pushes, and the lifespan test must not hang on it.

    The yearly tax reminder goes first and on its own: it needs no catalog
    evaluation, so a failed one must not hold it back.
    """
    now = await _obligations_now()
    if notify_prefs.should_push("reminder", now):
        try:
            await _push_tax_reminder(now)
        except Exception as exc:  # noqa: BLE001 - the catalog reminders still go out
            logger.warning("Reminders: could not check the tax export reminder: %s", type(exc).__name__)
    try:
        evaluation, now = await _evaluate_obligations()
    except Exception as exc:  # noqa: BLE001 - a scheduler job must not die
        logger.warning("Reminders: could not evaluate: %s", exc)
        return
    # Quiet hours (Settings > Notifications, 21:00 to 09:00 by default): a
    # stage reached overnight goes out at the first run after they end. The
    # same check stops every reminder push when the household turned them off.
    if not notify_prefs.should_push("obligation", now):
        return
    due: list[tuple[obligations.Item, str, str, int]] = []
    for item in evaluation.items:
        if not obligations.pushable(item):
            continue
        title, body = obligations.push_text(item)
        alert_id = await database.record_alert(
            "obligation", obligations.push_subject(item), body, cooldown_hours=_FLATLINE_COOLDOWN_HOURS
        )
        if alert_id:
            due.append((item, title, body, alert_id))
    if len(due) > OBLIGATION_SUMMARY_OVER:
        await _push_obligation_summary([d[0] for d in due], [d[3] for d in due], now)
        return
    for item, title, body, alert_id in due:
        await _push_alert("obligation", obligations.push_subject(item), title, body, alert_id, local=now)


async def _push_obligation_summary(items: list[obligations.Item], alert_ids: list[int], now: datetime) -> None:
    """One push in place of many. Every per-item row stays recorded; when the
    summary reaches no channel they are all released, so the next run retries."""
    if not notify_prefs.should_push("obligation", now):
        return
    title, body = obligations.summary_text(items)
    try:
        delivered = await notify.send(title, body, kind="obligation", subject="summary")
    except Exception as exc:  # noqa: BLE001
        logger.warning("Reminder summary push crashed: %s", notify.redact(str(exc)))
        delivered = 0
    if not notify.is_enabled():
        return
    metrics.record_notify_delivery(bool(delivered))
    if delivered:
        return
    for alert_id in alert_ids:
        with contextlib.suppress(Exception):
            await database.delete_alert(alert_id)
    logger.warning("No notification target accepted the reminder summary; will retry on the next run")


# --- Reminders in the bell (docs/reminders.md, docs/income-export.md) ---

#: Where the yearly tax reminder points. The export form sits under this
#: heading whatever formats it offers.
TAX_EXPORT_PAGE = "/payouts#income-export-title"
TAX_EXPORT_DOC = "https://geiserx.github.io/CashPilot/income-export/"


async def _tax_reminder(today: date) -> int | None:
    """The tax year of the active reminder if the install had income that year."""
    done_on = obligations.as_date(await database.get_config(income_export.TAX_REMINDER_KEY))
    year = income_export.tax_reminder(today, done_on)
    if year is None or not await database.has_income_in_year(year):
        return None
    return year


def _tax_reminder_text(year: int) -> str:
    return t("reminders.tax.closed", year=year)


async def _reminder_bell(owner: bool, snapshot: Eligibility | None = None) -> list[dict[str, Any]]:
    """The bell entries of kind ``reminder``, worked out on each read.

    ``deadline``: a catalog rule with a fixed date (``obligations:`` in the
    service YAML), for a service in use, from its first warning until the date
    passes. Every role sees it, as on Money waiting, and Done there or here
    hides it for the household. ``tax_export``: the yearly income-export
    reminder, to the owner only, because only the owner can download it.
    ``claim``: an auto-claim that stopped and needs the owner
    (claims_router.bell), to the owner only, because only the owner can
    press Resume.
    """
    now = await _obligations_now()
    today = now.date()
    if snapshot is None:
        snapshot = await _eligibility()
    in_use = set(snapshot.money)
    locale = i18n.current()
    dated = [
        catalog.localized_service(svc, locale)
        for svc in catalog.get_services()
        if svc.get("slug") in in_use and any("date" in r["when"] for r in svc.get("obligations") or [])
    ]
    entries: list[dict[str, Any]] = []
    if dated:
        state = await database.get_obligation_state()
        due = obligations.deadlines(dated, in_use, state, today)
        _drop_account_links(due, snapshot)
        for item in due:
            entries.append(
                {
                    "kind": "reminder",
                    "category": "deadline",
                    "platform": item.name,
                    "error": item.title,
                    "slug": item.slug,
                    "rule": item.rule,
                    "occurrence": item.occurrence,
                    "stage": item.stage,
                    "due": item.due.isoformat() if item.due else None,
                    "closes": item.closes.isoformat() if item.closes else None,
                    "days_left": item.days_left,
                    "url": item.url,
                    "can_done": item.can_done,
                }
            )
    if owner:
        # Auto-claim stopped and waits for Resume: listed here even when the
        # push failed, waits for quiet hours or is switched off. Reuse the
        # request's single snapshot with its strict claims view so the bell
        # agrees with the panel without re-reading the DB.
        try:
            entries.extend(await claims_router.bell(locale, eligibility=snapshot.for_claims()))
        except Exception as exc:  # noqa: BLE001 - the other reminders still show
            logger.warning("Bell: could not check auto-claim: %s", type(exc).__name__)
    if owner and (year := await _tax_reminder(today)) is not None:
        entries.append(
            {
                "kind": "reminder",
                "category": "tax_export",
                "platform": t("payouts.income.title"),
                "error": _tax_reminder_text(year),
                "year": year,
                "phase": "closed",
                "url": TAX_EXPORT_PAGE,
                "doc": TAX_EXPORT_DOC,
            }
        )
    return entries


@i18n.owner_text
async def _push_tax_reminder(now: datetime) -> None:
    """One push per tax year, through the alert pipeline."""
    year = await _tax_reminder(now.date())
    if year is None:
        return
    # Keep the January alert subject so upgrades do not resend a recorded push.
    subject = f"tax-export:{year}:closed"
    body = f"{_tax_reminder_text(year)}\n{TAX_EXPORT_DOC}"
    alert_id = await database.record_alert("reminder", subject, body, cooldown_hours=_FLATLINE_COOLDOWN_HOURS)
    if alert_id:
        await _push_alert("reminder", subject, t("reminders.tax.push_title", year=year), body, alert_id, local=now)


@app.post("/api/reminders/tax-export/done")
async def api_tax_reminder_done(request: Request) -> dict[str, Any]:
    """Dismiss the income-export reminder for this January."""
    user = _require_owner(request)
    today = (await _obligations_now()).date().isoformat()
    await database.set_config(income_export.TAX_REMINDER_KEY, today)
    await database.add_audit_event("tax_reminder_done", income_export.TAX_REMINDER_KEY, "ok", actor=user, detail=today)
    return {"done_on": today}


@app.get("/api/credentials/health")
async def api_credential_health(request: Request) -> list[dict[str, Any]]:
    """Report how old each stored credential is and when it is expected to die.

    Never returns credential VALUES - only which key it is, how old, and what
    that means. The point is that "this will stop working tonight" is visible
    BEFORE it happens, rather than the user discovering it because earnings
    quietly stopped being recorded.
    """
    _require_auth_api(request)
    return await _credential_report()


@app.get("/api/services/{slug}/preflight")
async def api_service_preflight(
    request: Request,
    slug: str,
    worker_id: int | None = None,
    planned: str | None = None,
    instances: int | None = None,
) -> dict[str, Any]:
    """What this service will realistically do for THIS user, before deploying.

    Never blocks a deploy: the goal is informed consent, not a nanny.
    ``instances`` is the number of copies the deploy asks this worker for; left
    out, the deploy keeps the recorded count, so a running service is replaced.
    """
    _require_auth_api(request)
    service = catalog.get_service(slug)
    if not service:
        raise HTTPException(status_code=404, detail=t("api.unknown_service", slug=slug))

    # What is already running on the SAME machine is what makes a per-IP limit
    # checkable at all, so scope to that worker when we know which one.
    if worker_id is None:
        deployed = await database.get_deployments()
        return preflight.assess(service, already_deployed_slugs={d["slug"] for d in deployed})

    # Only ONLINE workers count as peers. A worker that is merely switched off
    # keeps its row forever once enrolled (the purge spares enrolled rows), and
    # its last heartbeat still lists every container as running — so a retired
    # machine would fabricate a conflict against a live one. This module
    # promises the opposite failure direction: a missed conflict, never an
    # invented one. The worker being deployed to is looked up separately so a
    # freshly-restarted one can still be assessed.
    all_workers = [_decoded_worker(w) for w in await database.list_workers()]
    workers = [w for w in all_workers if w.get("status") == "online"]
    worker = next((w for w in all_workers if w.get("id") == worker_id), None)
    if worker is None:
        raise HTTPException(status_code=404, detail=t("api.unknown_worker", worker_id=worker_id))

    # The other workers receiving this service in the SAME wizard action. The
    # cross-machine check otherwise only sees what is already RUNNING, so
    # ticking two boxes behind one connection produced no warning: neither
    # worker had the service yet, so neither counted against the other. The
    # warning arrived on the next deploy, after the account was already at risk
    # (CashPilot-3tr).
    planned_ids: set[int] = set()
    for part in (planned or "").split(","):
        part = part.strip()
        if part.isdigit():
            planned_ids.add(int(part))
    planned_ids.discard(worker_id)

    # A deploy to a worker that already runs the service replaces those copies
    # (a redeploy, the Fleet move, an imported draft) unless it asks for more of
    # them. The copies it replaces are not a second device on this IP.
    running_here = sum(
        1
        for c in worker.get("containers") or []
        if isinstance(c, dict) and egress.container_slug(c) == slug and str(c.get("status", "")).lower() == "running"
    )
    if instances is None and running_here:
        # The count the deploy itself uses: a record of two copies with one
        # running starts the second one, which is a new device.
        recorded = await database.get_deployment_spec(slug, worker_id=worker_id)
        try:
            instances = int((recorded or {}).get("instances") or 1)
        except (TypeError, ValueError):
            instances = 1
    replacing = running_here > 0 and (instances is None or instances <= running_here)

    return preflight.assess(
        service,
        already_deployed_slugs=egress.running_slugs(worker),
        system_info=worker.get("system_info") or {},
        # The cross-machine half: providers cap per IP, so a sibling worker
        # behind the same public address is the case a single-host tool cannot
        # see at all.
        worker=worker,
        fleet_workers=workers,
        also_deploying_to=planned_ids,
        replacing=replacing,
    )


@app.get("/api/fleet/egress-groups")
async def api_fleet_egress_groups(request: Request, check_ip_quality: bool = False) -> dict[str, Any]:
    """The fleet grouped by the public address providers actually see.

    The normal fleet view is by machine, which is the wrong unit: two machines
    in one house are two rows here and one customer to every provider.
    """
    _require_auth_api(request)
    workers = [_decoded_worker(w) for w in await database.list_workers()]
    groups = egress.group_by_egress(workers)
    ver = ip_quality.config_version()
    config = await database.get_config() or {}
    current_mode = ip_quality.mode(config)
    # Exclude phone-only egress groups from scoring and lookups; a group shared
    # with any non-phone worker remains eligible using non-phone hints.
    eligible: dict[str, str | None] = {}
    for g in groups:
        ip = g["egress_ip"]
        if not ip:
            continue
        non_phone = [w for w in g["workers"] if not _is_phone(w.get("system_info") or {})]
        if non_phone:
            eligible[ip] = ip_quality.shared_hint({egress.network_type_of(w) for w in non_phone})
    # The operator's own URL gets an address only when IP checks are online.
    # Run claimed lookups in bounded background work without delaying the response.
    if check_ip_quality and current_mode == "online":
        claimed = [a for a in {ipgeo.claim_lookup(ip) for ip in eligible} if a]
        if claimed:
            _spawn(_run_custom_reputation_batch(claimed))
    found = await _ip_scores(eligible, config, config_ver=ver)
    return {
        "groups": [
            {
                "egress_ip": g["egress_ip"],
                "known": g["known"],
                "network_type": g["network_type"],
                "ip_quality": (
                    ip_quality.legacy(found[g["egress_ip"]])
                    if g["egress_ip"] in found
                    else _fallback_ip_quality(g["egress_ip"], current_mode, fallback_network_type=g["network_type"])
                ),
                "ip_score": found.get(g["egress_ip"] or ""),
                "shared": g["shared"],
                "worker_count": g["worker_count"],
                "workers": [
                    {"id": w.get("id"), "name": w.get("name"), "client_id": w.get("client_id")} for w in g["workers"]
                ],
            }
            for g in groups
        ],
        "shared_groups": sum(1 for g in groups if g["shared"]),
        # Reported separately and never folded into the groups above: these are
        # machines whose exit we could not determine, not machines we checked.
        "undetermined": sum(g["worker_count"] for g in groups if not g["known"]),
    }


@app.get("/api/earnings/net")
async def api_earnings_net(request: Request, days: int = 30) -> dict[str, Any]:
    """Gross, estimated electricity cost, and net per service.

    Reports net ALONGSIDE gross, never instead of it, and every cost carries
    whether it was estimated or measured. With no tariff configured it reports
    gross and says the cost is unknown, rather than charging zero and quietly
    presenting gross as if it were profit.
    """
    _require_auth_api(request)

    cfg = await database.get_config()
    try:
        price = _tariff_price(cfg)
    except (TypeError, ValueError):
        price = 0.0
    currency = _tariff_currency(cfg.get("power_currency")) or "EUR"
    try:
        host_tdp = float(cfg.get("power_host_tdp_watts") or power.DEFAULT_HOST_TDP_WATTS)
    except (TypeError, ValueError):
        host_tdp = power.DEFAULT_HOST_TDP_WATTS

    # Whether the power side of this endpoint has any input at all. An empty
    # `statuses` from a FAILURE is not the same fact as an empty one from a
    # fleet with nothing running, and the difference decides whether a net
    # figure exists (CashPilot-c6u).
    watts_known = True
    try:
        statuses = await _get_all_worker_containers()
        worker_meta = {w.get("id"): w for w in await database.list_workers()}
    except Exception as exc:
        # A worker status problem must not take out the earnings figures, which
        # come from the database and are still perfectly reportable.
        logger.warning("Worker status unavailable for the power estimate: %s", exc)
        statuses = []
        worker_meta = {}
        watts_known = False
    # Only RUNNING containers. A stopped one draws nothing, and counting it
    # inflates a worker's container count, which shrinks every running service's
    # share of that host's idle floor and understates the fleet's real cost.
    # egress.container_slug, NOT c["service"].
    #
    # _get_all_worker_containers emits "slug"; this filtered on "service" and so
    # matched NOTHING in production, every time. The consequence was not a
    # missing panel — it was that every service was charged 0 W, so cost came
    # out 0.00 and net was reported EQUAL TO GROSS with cost_known: true. The
    # endpoint's own docstring promises it never presents gross as profit, and
    # that is exactly what it did.
    #
    # This is the second time this key has bitten the project. container_slug()
    # exists because of the first time and accepts both spellings; its docstring
    # says code reading "service" matched nothing in production while its tests
    # passed, which is precisely what happened here again.
    running = [c for c in statuses if egress.container_slug(c) and str(c.get("status", "")).lower() == "running"]
    running_slugs = {egress.container_slug(container) for container in running}
    running_miners = {slug for slug in running_slugs if slug and catalog.mining_facts(catalog.get_service(slug) or {})}

    # Group by WORKER and keep it that way through the watt calculation. Each
    # host pays its own idle draw, so collapsing a multi-host fleet into one
    # count charges a single idle floor for the whole estate. Keeping the group
    # is also the only way power.is_metered can be applied: a VPS bill does not
    # move with CPU, and billing it like a home server invents a cost.
    by_worker: dict[Any, list[dict[str, Any]]] = {}
    for c in running:
        by_worker.setdefault(c.get("_worker_id"), []).append(c)

    hours = max(1, int(days)) * 24.0
    # Earned OVER THE WINDOW, not the latest balance: subtracting a window's
    # electricity from a running total would be meaningless arithmetic.
    measured: set[str] = set()
    earned = await database.get_earned_by_platform(max(1, int(days)), measured=measured)
    # Include running miners even when a separate pool reports their earnings.
    platforms = [*earned, *sorted(running_miners - earned.keys())]
    services = {platform: catalog.get_service(platform) or {} for platform in platforms}
    deployed_in_containers = {egress.container_slug(c) for c in statuses}
    external: set[str] = set()
    if any(
        platform not in deployed_in_containers and catalog.draws_device_power(service)
        for platform, service in services.items()
    ):
        external = {
            d["slug"]
            for d in await database.get_deployments()
            if d["status"] == "external" and d["slug"] not in deployed_in_containers
        }

    watts_by_service: dict[str, float] = {}
    metered_services: set[str] = set()
    unmetered_services: set[str] = set()
    unread_metered_services: set[str] = set()
    for wid, containers in by_worker.items():
        meta = worker_meta.get(wid) or {}
        info = _safe_json(meta.get("system_info", "{}"), {})
        metered = _worker_is_metered(cfg, meta, info)
        # The draw the user typed for this machine on the Fleet page comes
        # first. It is the only figure here anyone checked against the box;
        # the fleet card already charged it while this endpoint split a 65 W
        # guess. Both now start from the typed draw, though the CPU-share split
        # below and the request window keep the two from matching exactly.
        typed = _worker_watts(cfg, meta) if meta else None
        try:
            tdp = typed if typed and typed > 0 else float(info.get("host_tdp_watts") or host_tdp)
        except (TypeError, ValueError):
            tdp = host_tdp
        count = max(1, len(containers))
        host_watts: dict[str, float] = {}
        for c in containers:
            svc = egress.container_slug(c)
            if not metered:
                # No marginal power cost to the user on this host, so charge
                # nothing rather than computing watts and multiplying by zero.
                unmetered_services.add(svc)
                continue
            metered_services.add(svc)
            # A container whose CPU could not be read contributes no estimate
            # rather than an estimate built from a fabricated 0%. `or 0.0` below
            # would silently turn "unmeasurable" into "idle", which is how a
            # busy service ends up costing nothing on the running-costs card.
            if c.get("cpu_percent") is None:
                unread_metered_services.add(svc)
                continue
            host_watts[svc] = host_watts.get(svc, 0.0) + power.estimate_watts(
                float(c.get("cpu_percent") or 0.0), host_tdp_watts=tdp, container_count=count
            )
        # Docker reports cpu_percent per core (800% for eight saturated cores),
        # so the shares can add up to several times the host's draw. When the
        # user typed that draw, it is a measured ceiling: scale this machine's
        # shares down so together they never charge more than it.
        total = sum(host_watts.values())
        if typed and typed > 0 and total > typed:
            host_watts = {svc: w * typed / total for svc, w in host_watts.items()}
        for svc, w in host_watts.items():
            watts_by_service[svc] = watts_by_service.get(svc, 0.0) + w

    # Only metered copies land in unread_metered_services, so a miner on a
    # fixed-price worker is never here: it costs nothing, reading or not.
    miners_without_cpu = unread_metered_services & running_miners
    # A GPU miner is charged its entered device watts, so only a miner priced
    # from its CPU share makes the cost unknown here.
    cpu_miner_cost_unknown = False
    rows = []
    break_even: dict[str, float] = {}
    for platform, service in services.items():
        gross = earned.get(platform)
        gross_basis = _gross_basis(service)
        uses_device_power = catalog.draws_device_power(service) and (
            platform in external or (service.get("requirements") or {}).get("gpu") is True
        )
        unmetered_only = platform in unmetered_services and platform not in metered_services
        watts: float | None = watts_by_service.get(platform, 0.0)
        watts_source = "cpu_share" if platform in watts_by_service else None
        if gross_basis == "accrued" and platform not in external and platform not in deployed_in_containers:
            # Earnings history survives untracking. A leftover setting cannot
            # tell us how long the equipment ran in the historical window.
            watts = None
        elif unmetered_only:
            watts = 0.0
        elif uses_device_power:
            if platform in unmetered_services:
                # One entered draw can cover several GPU copies. There is no
                # measured split to charge only the metered copies.
                watts = None
            else:
                watts = _device_watts(cfg, platform)
                watts_source = "entered" if watts is not None else None
        elif platform in unmetered_services and platform in unread_metered_services:
            # The hosting copy has no per-kWh bill. The metered copy's
            # missing CPU reading still leaves the combined cost unknown.
            watts = None
            cpu_miner_cost_unknown = cpu_miner_cost_unknown or platform in running_miners
        elif platform in miners_without_cpu:
            # A running miner draws power whether or not a pool has paid yet.
            # Without its CPU reading on a metered machine the cost is unknown,
            # never the 0 W that a missing reading would otherwise produce.
            watts = None
            cpu_miner_cost_unknown = True
        elif not watts_known:
            watts = None
        if watts is None:
            watts_source = None
        cost_attributable = watts_source == "entered" or machine_economics.per_service_is_meaningful(watts)
        # Whole-device watts can be charged directly. A CPU share below smart
        # plug resolution gives no per-service break-even. USD per kWh.
        if gross is not None and cost_attributable and watts and platform in measured:
            break_even[platform] = round(float(gross) / (watts / 1000.0 * hours), 4)
        rows.append(
            {
                "platform": platform,
                "gross": None
                if (uses_device_power or gross_basis == "accrued") and platform not in measured
                else gross,
                "watts": watts,
                "watts_source": watts_source,
                "unmetered": unmetered_only,
                "hours": hours,
                "gross_basis": gross_basis,
                "cost_quality": power.ESTIMATED,
                # Whether a PER-SERVICE cost means anything, as opposed to
                # whether the machine costs anything. A bandwidth container adds
                # roughly 1-3 W to a host that is already on, which is below
                # what a consumer smart plug can resolve, so the share-out is
                # arithmetic rather than measurement.
                #
                # The cost itself is still reported and still counted in the
                # fleet total — the machine really does draw that power, and
                # dropping it would understate what the fleet costs. What is
                # unreliable is which service to blame, so that is what gets
                # flagged. machine_economics has held this rule since it was
                # written and nothing had ever asked it.
                "cost_attributable": cost_attributable,
            }
        )

    # Convert the TARIFF into USD, rather than the gross into the tariff currency.
    #
    # gross comes from get_earned_by_platform, which is USD by contract, while
    # the tariff is whatever power_currency says. Subtracting one from the other
    # produced a number in neither, labelled with the tariff currency — at
    # ~1.08 USD/EUR an 8% error, in the direction that flatters the result, on
    # the figure that decides whether a machine is worth running.
    #
    # Converting the PRICE keeps this endpoint canonical USD like every other
    # money figure in the API, and the frontend's display-currency layer renders
    # it in whatever the user reads in. Converting the gross the other way would
    # have made this one endpoint the exception.
    price_usd = price
    fx_ok = True
    if price and currency != "USD":
        converted = exchange_rates.to_usd(price, currency)
        if converted is None:
            fx_ok = False
        else:
            price_usd = converted

    # No rate means the tariff cannot be expressed in the same unit as the
    # earnings, so there is no honest net. Reporting gross alone is what this
    # module already does when no tariff is set at all: "a zero cost would
    # render gross as net and quietly overstate earnings."
    #
    # An inventory failure affects worker estimates. Entered device draw is
    # independent of those estimates and still usable (CashPilot-c6u).
    can_price = fx_ok and (watts_known or any(row["watts"] is not None for row in rows))
    result = power.summarise(rows, price_per_kwh=price_usd if can_price else 0.0, currency="USD")
    for row, source in zip(result["services"], rows, strict=True):
        row.update(
            watts=source["watts"],
            watts_source=source["watts_source"],
            unmetered=source["unmetered"],
            gross_basis=source["gross_basis"],
        )
        if row["platform"] in break_even:
            row["break_even_price_per_kwh"] = break_even[row["platform"]]
    if cpu_miner_cost_unknown:
        result["cost_unavailable_reason"] = "A running miner has no CPU reading, so its electricity cost is unknown."
    if not watts_known:
        result["watts_unavailable"] = True
        result["cost_unavailable_reason"] = (
            "CashPilotClub could not reach its workers. Costs that need worker readings are unknown, not zero."
        )
    if not fx_ok:
        result["cost_known"] = False
        result["fx_unavailable"] = True
        result["tariff_currency"] = currency
        result["cost_unavailable_reason"] = (
            f"Your tariff is in {currency} and earnings are recorded in USD. No "
            f"{currency}-to-USD rate is available right now, so a net figure would be "
            "two different currencies subtracted from each other."
        )
    result["window_days"] = max(1, int(days))
    result["host_tdp_watts"] = host_tdp
    return result


#: Hostname shape a resolver should ever be asked about. advertised_address is
#: WORKER-SUPPLIED text: without this gate a rogue worker could drive the hub's
#: resolver with arbitrary strings (and an IDNA-invalid label does not even
#: raise the OSError family — see _resolve_advertised_host).
_HOSTNAME_RE = re.compile(r"^[A-Za-z0-9]([A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$")


async def _advertised_address_mismatch(matches: list[dict[str, Any]], worker_id: int | None = None) -> str | None:
    """Is the network dialling an address this machine no longer has?

    Compares the advertised_address a worker reported (the ONE env var the
    service's catalog entry declares, see advertised_address_env in
    services/_schema.yml) against that worker's detected egress IP. This is
    the check that catches a stale advertised IP the day the ISP re-provisions
    it, instead of days later via the provider's offline emails.

    Every failure to gather either side returns None — no claim — because a
    wrong "your address is stale" sends the operator to fix DNS that is fine.
    Only a definitive NXDOMAIN counts as a resolution verdict; a timeout or a
    transient resolver error is indistinguishable from OUR network having a
    bad moment, which says nothing about the record.
    """
    # Judge only what is actually RUNNING, and only on the node the caller
    # asked about: an exited container elsewhere in the fleet carries the env
    # of its LAST run, and judging that produced a finding about a machine the
    # page was not even showing.
    candidates = [c for c in matches if str(c.get("status", "")).lower() == "running"]
    if worker_id is not None:
        candidates = [c for c in candidates if c.get("_worker_id") == worker_id]
    reported = next((c for c in candidates if c.get("advertised_address") and c.get("_worker_id") is not None), None)
    if reported is None:
        return None
    row = await database.get_worker(reported["_worker_id"])
    if row is None:
        return None
    egress_ip = egress.egress_of(_decoded_worker(row))

    host = egress.advertised_host(reported["advertised_address"])
    resolved: set[str] | None = None
    if host and egress_ip:
        try:
            ipaddress.ip_address(host)
        except ValueError:
            if not _HOSTNAME_RE.fullmatch(host):
                return None
            resolved = await _resolve_advertised_host(host)
    reason = egress.advertised_address_verdict(reported["advertised_address"], egress_ip, resolved)
    # Name the node: on a fleet the bare reason says "this machine" with no
    # way to tell WHICH machine, which is a finding nobody can act on.
    if reason and (node := reported.get("_node")):
        return f"On {node}: {reason}"
    return reason


#: host -> (monotonic stamp, result). One entry per advertised hostname (one
#: service per fleet declares one today), so this stays tiny; the TTL exists so
#: a blackholed resolver costs one executor thread per window, not one per
#: request — wait_for abandons the await but the thread blocks on for the full
#: OS resolver timeout.
_RESOLVE_CACHE: dict[str, tuple[float, set[str] | None]] = {}
_RESOLVE_CACHE_TTL = 60.0
#: The keys are worker-supplied hostnames, so the table must be bounded: a
#: worker rotating its advertised address must not grow hub memory forever.
_RESOLVE_CACHE_MAX = 256


async def _resolve_advertised_host(host: str) -> set[str] | None:
    """Resolve a hostname the way the dialling network would.

    Three-valued by contract: a non-empty set of addresses, an EMPTY set only
    for a definitive does-not-exist answer (EAI_NONAME/EAI_NODATA), and None
    for everything transient — timeout, EAI_AGAIN, resolver trouble — because
    OUR resolver having a bad moment says nothing about the record.

    UnicodeError is in the transient clause because getaddrinfo raises it (a
    ValueError, NOT an OSError) for an IDNA-invalid label — uncaught, it
    escaped to the route's umbrella handler and silently disabled the log-
    signal scan that shares the same try block.
    """
    cached = _RESOLVE_CACHE.get(host)
    if cached and time.monotonic() - cached[0] < _RESOLVE_CACHE_TTL:
        return cached[1]
    try:
        infos = await asyncio.wait_for(asyncio.get_running_loop().getaddrinfo(host, None, type=socket.SOCK_STREAM), 3.0)
        result: set[str] | None = {addr[4][0] for addr in infos}
    except socket.gaierror as exc:
        definitive = {socket.EAI_NONAME, getattr(socket, "EAI_NODATA", socket.EAI_NONAME)}
        result = set() if exc.errno in definitive else None
    except (TimeoutError, OSError, UnicodeError):
        result = None
    now = time.monotonic()
    # Purge expired entries on every write, then cap: without eviction each
    # distinct worker-supplied name would be a permanent key.
    for stale in [k for k, (stamp, _) in _RESOLVE_CACHE.items() if now - stamp >= _RESOLVE_CACHE_TTL]:
        del _RESOLVE_CACHE[stale]
    while len(_RESOLVE_CACHE) >= _RESOLVE_CACHE_MAX:
        del _RESOLVE_CACHE[min(_RESOLVE_CACHE, key=lambda k: _RESOLVE_CACHE[k][0])]
    _RESOLVE_CACHE[host] = (now, result)
    return result


@app.get("/api/services/{slug}/producer-state")
async def api_producer_state(request: Request, slug: str, worker_id: int | None = None) -> dict[str, Any]:
    """Is this service actually EARNING, as distinct from merely running?

    Container health is computed from restarts and crashes, so a service that
    has produced nothing for a month still scores full marks. This is a separate
    verdict, and it says "unknown" rather than guessing when the earnings cannot
    be seen at all.
    """
    _require_auth_api(request)
    service = catalog.get_service(slug)
    if not service:
        raise HTTPException(status_code=404, detail=t("api.unknown_service", slug=slug))

    from app.collectors import COLLECTOR_MAP

    has_collector = slug in COLLECTOR_MAP

    earned_recently: bool | None = None
    if has_collector:
        # A zero here has three possible causes and only one of them is "idle".
        #
        # get_earned_by_platform sums DELTAS, so a service with a single reading
        # contributes nothing — within an hour of a healthy first install this
        # reported "Recorded earnings have not moved recently" about a service
        # that had produced one perfectly good reading and had had no chance to
        # move. And the sum is in USD, so a platform whose readings cannot be
        # priced sums to zero forever: a MystNodes balance climbing 40 -> 55 ->
        # 70 MYST with no rate available was reported idle indefinitely.
        #
        # Both are "we cannot see", not "it is not earning" — and this module's
        # own docstring says reporting the second when the truth is the first is
        # exactly the false confidence it exists to remove.
        history = await database.get_balance_history(slug, days=7)
        if len(history) >= 2:
            priceable = all(
                str(row.get("currency") or "USD").upper() == "USD" or row.get("fx_rate_usd") for row in history
            )
            if priceable:
                earned = await database.get_earned_by_platform(days=7)
                earned_recently = float(earned.get(slug) or 0.0) > 0

    # None, not True. If the container lookup below throws, this value is what
    # survives, and claiming "running" on no evidence is exactly the assumption
    # this whole module exists to refuse: assess() would skip its unknown path
    # and, on a still-cached earnings figure, report the service as PRODUCING
    # at a moment when we cannot tell whether the container is even up.
    running: bool | None = None
    log_hits: list[dict[str, str]] = []
    traffic: str | None = None
    address_mismatch: str | None = None
    signals = producer_state.signals_for(service)
    try:
        containers = await _get_all_worker_containers()
        # Heartbeat entries key the service as "slug"; matching on "service"
        # here found nothing in production while the tests, which hand-fed
        # the wrong shape, passed.
        matches = [c for c in containers if egress.container_slug(c) == slug]
        running = any(str(c.get("status", "")).lower() == "running" for c in matches)
        traffic = _traffic_state(slug, matches)
        if running:
            # Own guard, not just the outer umbrella: an exception here would
            # otherwise abandon the whole try block and silently zero the
            # log-signal scan below — the address check disabling the very
            # detection (#318) that shares this block. No claim, ever, at the
            # cost of the rest of the verdict.
            with contextlib.suppress(Exception):
                address_mismatch = await _advertised_address_mismatch(matches, worker_id)
        # A health probe's verdicts ride in the same sweep hints as the windowed log signals.
        probed = bool(((service or {}).get("docker") or {}).get("health_probe"))
        if (signals or probed) and running:
            wid = worker_id if worker_id is not None else (matches[0].get("_worker_id") if matches else None)
            if wid is not None:
                # The sweep's verdicts first, so a failed tail read below cannot drop them.
                up = {
                    int(c.get("instance") or 1)
                    for c in matches
                    if c.get("_worker_id") == wid and str(c.get("status", "")).lower() == "running"
                }
                log_hits = [
                    {"pattern": "", "means": means, "state": producer_state.FAILING}
                    for (s_slug, s_wid, s_instance), hints in _windowed_hints.items()
                    if s_slug == slug and s_wid == wid and s_instance in up
                    for means in hints
                ]
                logs = (await _proxy_worker_logs(wid, slug, lines=200)).get("logs", "")
                log_hits += producer_state.match_log_signals(logs, signals)
    except Exception as exc:
        # Never let a log or worker problem turn "is it earning?" into a 500;
        # the earnings signal alone is still worth reporting.
        logger.warning("Producer-state signals unavailable for %s: %s", slug, exc)

    return producer_state.assess(
        slug=slug,
        has_collector=has_collector,
        earned_recently=earned_recently,
        log_hits=log_hits,
        traffic=traffic,
        container_running=running,
        address_mismatch=address_mismatch,
    )


@app.get("/api/services/{slug}/disclosure")
async def api_service_disclosure(request: Request, slug: str) -> dict[str, Any]:
    """What this service does with your machine, and what nobody has answered yet."""
    _require_auth_api(request)
    service = catalog.get_service(slug)
    if not service:
        raise HTTPException(status_code=404, detail=t("api.unknown_service", slug=slug))
    return disclosure.for_service(service)


@app.post("/api/services/{slug}/test-credentials")
async def api_test_credentials(request: Request, slug: str) -> dict[str, Any]:
    """Check the saved credentials for one service, right now.

    Without this a user waits up to a full collection interval — an hour — to
    find out a pasted token had a typo, and learns it from a notification bell.

    The response deliberately has no field that could carry a secret: outcomes
    are classified, and neither the credential nor the provider's raw body is
    returned. A failed provider login frequently echoes the submitted payload.
    """
    from app import collectors
    from app.collectors import COLLECTOR_MAP
    from app.collectors.base import classify_exception, describe_exception

    # Owner, not merely authenticated: this fires an authenticated login to a
    # third party using the OWNER's stored credentials and reads the balance
    # back. /api/collectors/meta already requires owner for the same material,
    # and POST /api/collect — which is strictly less privileged — requires
    # writer. A viewer must not be able to reach any of it.
    _require_owner(request)
    service = catalog.get_service(slug)
    if not service:
        raise HTTPException(status_code=404, detail=t("api.unknown_service", slug=slug))
    name = service.get("name") or slug

    if slug not in COLLECTOR_MAP:
        return credential_test.result(credential_test.UNSUPPORTED, name)

    remaining = credential_test.cooldown_remaining(slug)
    if remaining > 0:
        # Retrying a rejected login in a tight loop is how accounts get flagged,
        # and a button invites exactly that.
        return credential_test.result(credential_test.RATE_LIMITED, name, retry_after=math.ceil(remaining))

    config = await database.get_config() or {}
    collector, missing = collectors.build_one(slug, config)
    if missing is None:
        return credential_test.result(credential_test.CHECK_FAILED, name)
    if collector is None:
        outcome = credential_test.NOT_CONFIGURED if missing else credential_test.UNSUPPORTED
        return credential_test.result(outcome, name)

    # Re-check immediately before claiming the slot. The first check above is
    # separated from this point by `await database.get_config()`, and an await
    # is where the event loop can run the other request: two clicks could both
    # pass the cooldown, both build a collector, and both reach the provider.
    # Hammering a provider with repeated logins is what gets accounts flagged,
    # which is the entire reason the cooldown exists. `build_one` is
    # synchronous, so re-check and claim are adjacent with no await between
    # them and the window is closed without needing a lock.
    remaining = credential_test.cooldown_remaining(slug)
    if remaining > 0:
        return credential_test.result(credential_test.RATE_LIMITED, name, retry_after=math.ceil(remaining))
    credential_test.note_attempt(slug)
    try:
        await _attach_node_readings(collector)
        result = await collector.collect()
    except Exception as exc:
        outcome = credential_test.classify(describe_exception(exc), classify_exception(exc))
        # Provider exception text can contain a credential even after redaction.
        # The type and internal outcome are enough to explain the failed test.
        logger.warning("Credential test for %s raised %s: %s", slug, type(exc).__name__, outcome)
        return credential_test.result(outcome, name)
    finally:
        with contextlib.suppress(Exception):
            await collector.close()

    # The collector's own mark first: "Session expired" or a 503 carry it
    # where their text matches nothing the classifier knows.
    outcome = credential_test.classify(result.error, result.error_kind)
    if outcome == credential_test.OK:
        # An OK with an error (the login worked, no figure could be read) has
        # no balance to report: its 0.0 is a placeholder, not a reading.
        balance = None if result.error else result.balance
        return credential_test.result(outcome, name, balance=balance, currency=result.currency)
    # Provider text can echo a credential in a shape redaction does not know.
    # The internal outcome carries the useful failure without that exposure.
    logger.warning("Credential test for %s failed: %s", slug, outcome)
    # A pool read by public payout address, whether or not CashPilot also
    # deploys its miner: there is no cookie or password to expire.
    from app.collectors import _COLLECTOR_ARGS

    payout_address = "address" in _COLLECTOR_ARGS.get(slug, [])
    return credential_test.result(outcome, name, payout_address=payout_address)


@app.get("/api/earnings/payouts")
async def api_payouts(request: Request, platform: str | None = None) -> dict[str, Any]:
    """Payouts, split into confirmed income and drops still awaiting a human."""
    _require_auth_api(request)
    rows = await database.get_payouts(platform=platform)
    slugs = {row.get("platform") for row in rows}
    services = {slug: catalog.get_service(slug) for slug in slugs if slug}
    for row in rows:
        if (service := services.get(row.get("platform"))) and (currency := row.get("currency")):
            row["currency"] = payouts.payout_currency(service, currency)
    return {
        "confirmed": [r for r in rows if r.get("confirmed")],
        "probable": [r for r in rows if not r.get("confirmed")],
    }


async def _payout_platform(payout_id: int) -> str | None:
    """Which platform a payout row belongs to, before it is deleted."""
    try:
        rows = await database.get_payouts()
    except Exception as exc:  # noqa: BLE001 - answering the payout must not 500 on the lookup
        # Silent None here left the bell entry standing forever with no trace
        # of why; the operator "answered" the prompt and it never went away.
        logger.warning("Could not resolve payout %s to a platform; its bell entry stays: %s", payout_id, exc)
        return None
    for row in rows:
        if row.get("id") == payout_id:
            return row.get("platform")
    return None


async def _retire_payout_alert(payout_id: int, platform: str | None = None) -> None:
    """Drop the bell entry for a payout that has now been answered."""
    global _collector_alerts
    if platform is None:
        platform = await _payout_platform(payout_id)
    if not platform:
        return
    try:
        await database.clear_alerts("payout", platform)
    except Exception as exc:  # noqa: BLE001
        # Do NOT prune the in-memory bell when the durable delete failed: the
        # two stores would diverge on a financial record — the operator sees
        # the prompt disappear, believes it answered, and the surviving row
        # resurrects it after the next restart.
        logger.warning("Could not clear the stored payout alert for %s; keeping it in the bell: %s", platform, exc)
        return
    _collector_alerts = [
        a for a in _collector_alerts if not (a.get("kind") == "payout" and a.get("platform") == platform)
    ]


class ManualPayout(BaseModel):
    """A cash-out the user records by hand."""

    platform: str = Field(min_length=1, max_length=64)
    amount: float = Field(gt=0, allow_inf_nan=False)
    #: Defaults to the catalog's payout unit when specified for manual records, then to the balance unit.
    currency: str | None = Field(default=None, max_length=12)
    method: str = Field(default="", max_length=40)
    #: YYYY-MM-DD; defaults to today.
    date: str | None = None

    @field_validator("date")
    @classmethod
    def _past_iso_date(cls, value: str | None) -> str | None:
        if value in (None, ""):
            return None
        value = value.strip()
        if not _ISO_DATE.match(value):
            raise ValueError(t("api.date_must_yyyy_mm_dd"))
        try:
            day = datetime.strptime(value, "%Y-%m-%d").date()  # noqa: DTZ007 -- a calendar date
        except ValueError as exc:
            raise ValueError(t("api.date_must_real_calendar_date")) from exc
        if day > datetime.now(UTC).date():
            raise ValueError(t("api.date_cannot_future"))
        return value


@app.post("/api/earnings/payouts")
async def api_add_payout(request: Request, body: ManualPayout) -> dict[str, Any]:
    """Record a cash-out CashPilot did not detect, so lifetime earnings keep it."""
    _require_writer(request)
    service = catalog.get_service(body.platform)
    if not service:
        raise HTTPException(status_code=404, detail=t("api.unknown_service_2", platform=body.platform))
    currency = (body.currency or "").strip().upper()
    declared = payouts.min_payout_currency(service)
    if not currency:
        if (service.get("cashout") or {}).get("prefer_payout_currency"):
            if body.date and body.date != datetime.now(UTC).date().isoformat():
                # The declared unit is the CURRENT claim's. An earlier cash-out may
                # have been paid in another unit, so it must say which.
                raise HTTPException(
                    status_code=400,
                    detail=t("api.past_payout_needs_currency", currency=declared),
                )
            currency = declared
        if not currency:
            history = await database.get_balance_history(body.platform, days=3650)
            currency = (history[-1].get("currency") if history else None) or declared or "USD"
    currency = payouts.payout_currency(service, currency)
    fx = 1.0 if currency == "USD" else exchange_rates.to_usd(1.0, currency)
    if currency != "USD" and body.date and body.date != datetime.now(UTC).date().isoformat():
        # Only today's quote exists. A past cash-out priced at it would be restated
        # by today's price, so it stays unpriced and is counted as such.
        fx = None
    try:
        payout_id = await database.add_manual_payout(
            platform=body.platform,
            amount=body.amount,
            currency=currency,
            fx_rate_usd=fx,
            method=body.method.strip(),
            paid_on=body.date,
        )
    except database.PendingPayoutError as exc:
        raise HTTPException(
            status_code=409,
            detail=t("api.cashpilot_detected_cash_out_service"),
        ) from exc
    return {"ok": True, "id": payout_id, "currency": currency, "priced": fx is not None}


@app.delete("/api/earnings/payouts/{payout_id}")
async def api_delete_payout(request: Request, payout_id: int) -> dict[str, Any]:
    """Remove a confirmed payout recorded by mistake."""
    _require_writer(request)
    if not await database.delete_confirmed_payout(payout_id):
        raise HTTPException(status_code=404, detail=t("api.no_confirmed_payout_id"))
    return {"ok": True, "id": payout_id, "removed": True}


@app.post("/api/earnings/payouts/{payout_id}/confirm")
async def api_confirm_payout(request: Request, payout_id: int, method: str = "") -> dict[str, Any]:
    """Confirm a drop really was a payout. Only a human reaches this."""
    # Writer, not viewer: this mutates financial records, and rejection is a
    # hard DELETE. A read-only account must not be able to destroy them.
    _require_writer(request)
    # Forward `method`. The endpoint has always accepted it and the database
    # has always had a column for it, but it was never passed along, so every
    # confirmation recorded an empty method however the caller was paid.
    if not await database.confirm_payout(payout_id, method=method):
        raise HTTPException(status_code=404, detail=t("api.no_unconfirmed_payout_id"))
    # The question has been answered, so retire the prompt. Left behind, the
    # stored alert would be restored on the next restart and ask again about a
    # payout the user already confirmed.
    await _retire_payout_alert(payout_id)
    # The first confirmed payout arms the one-time star note (app/routers/star_prompt.py).
    star_prompt = await star_prompt_router.arm()
    return {"ok": True, "id": payout_id, "confirmed": True, "star_prompt": star_prompt}


@app.post("/api/earnings/payouts/{payout_id}/reject")
async def api_reject_payout(request: Request, payout_id: int) -> dict[str, Any]:
    """This drop was not a payout — forget it entirely."""
    # Writer, not viewer: this mutates financial records, and rejection is a
    # hard DELETE. A read-only account must not be able to destroy them.
    _require_writer(request)
    platform = await _payout_platform(payout_id)
    if not await database.reject_payout(payout_id):
        raise HTTPException(status_code=404, detail=t("api.no_unconfirmed_payout_id"))
    await _retire_payout_alert(payout_id, platform=platform)
    return {"ok": True, "id": payout_id, "removed": True}


async def _income_fiat_rates(currency: str, start: str, end: str) -> dict[str, float]:
    """Daily USD-to-fiat rates for the income download, or the HTTP error to answer."""
    try:
        fiat = await exchange_rates.fetch_daily_fiat_rates(currency, start, end)
    except exchange_rates.UnknownFiat:
        raise HTTPException(
            status_code=400,
            detail=t("api.no_daily_ecb_rate_date", currency=currency),
        )
    if fiat is None:
        raise HTTPException(
            status_code=502,
            detail=t("api.could_not_get_daily_exchange"),
        )
    return fiat


@app.get("/api/earnings/income.csv")
async def api_income_csv(
    request: Request,
    start: str | None = None,
    end: str | None = None,
    currency: str = "USD",
    format: str = "cashpilot",
) -> StreamingResponse:
    """Download earnings and confirmed payouts with their historical rates.

    ``format`` picks the CashPilot CSV or a Koinly Universal file for one
    accounting basis: ``koinly-cash`` (payouts) or ``koinly-accrual`` (earnings).
    """
    user = _require_owner(request)
    if format not in income_export.FORMATS:
        raise HTTPException(
            status_code=400, detail=t("api.income_format_unknown", formats=", ".join(income_export.FORMATS))
        )
    # Date inputs in the Payouts form send empty strings when left blank.
    for name, value in (("start", start), ("end", end)):
        if value:
            if not _ISO_DATE.fullmatch(value):
                raise HTTPException(status_code=400, detail=t("api.must_use_yyyy_mm_dd", name=name))
            try:
                date.fromisoformat(value)
            except ValueError:
                raise HTTPException(status_code=400, detail=t("api.must_real_calendar_date", name=name))

    today_date = income_export.utc_today()
    today = today_date.isoformat()
    end = end or today
    if end > today:
        raise HTTPException(status_code=400, detail=t("api.end_date_cannot_future_utc"))
    if not re.fullmatch(r"[A-Z]{3}", currency):
        raise HTTPException(status_code=400, detail=t("api.currency_must_have_three_uppercase"))
    if start and start > end:
        raise HTTPException(status_code=400, detail=t("api.start_date_must_before_end"))
    if format == "koinly-accrual":
        # Whole, finished months only, so a later export repeats each row's date, coin and amount.
        window = income_export.koinly_months_window(start or "", end, today_date)
        if window is None:
            raise HTTPException(status_code=400, detail=t("api.koinly_no_finished_month", days=database.RETENTION_DAYS))
        start, end = window

    first_day = None

    async def rates_from(day: str) -> dict[str, float]:
        nonlocal first_day
        first_day = day
        return await _income_fiat_rates(currency, day, end)

    # Blank start means all history. The first chunk fetches the rates, so a
    # rate failure still answers with an error status rather than a cut file.
    chunks = income_export.stream_csv(start or "", end, currency, rates_from, format)
    try:
        first = await anext(chunks)
        start = start or first_day or end
        detail = currency if format == "cashpilot" else f"{currency} {format}"
        await database.add_audit_event("income_export", f"{start}..{end}", "exported", actor=user, detail=detail)
    except BaseException:
        await chunks.aclose()
        raise
    name = "income" if format == "cashpilot" else format
    # The brand goes in the filename only, never in a row: a comment or footer
    # row breaks importers that read every line as data (Koinly's Universal
    # template, KOINLY_HEADER in app/income_export.py).
    return StreamingResponse(
        income_export.resume(first, chunks),
        media_type="text/csv; charset=utf-8",
        headers={
            "Content-Disposition": f'attachment; filename="{name}-{start}_{end}-{currency}-cashpilotclub.csv"',
            "Cache-Control": "no-store",
        },
    )


@app.get("/api/services/{slug}/payout-progress")
async def api_payout_progress(request: Request, slug: str) -> dict[str, Any]:
    """Current balance, lifetime earned, and how far off the payout is.

    These are three different questions and were previously one number that went
    DOWN when the user got paid. The projection is the answer to the most
    demotivating unknown in this category — a 20 USD minimum can be months on
    one device, and not knowing that is what makes people give up.
    """
    _require_auth_api(request)
    service = catalog.get_service(slug)
    if not service:
        raise HTTPException(status_code=404, detail=t("api.unknown_service", slug=slug))

    balance = await database.get_latest_balance(slug)
    history = await database.get_balance_history(slug, days=30)
    # The unit the balance is recorded in, taken from the newest reading we
    # already fetched rather than a second query. None when nothing has ever
    # been collected, which min_payout_in reads as "cannot reconcile" and so
    # leaves the declared minimum alone.
    balance_currency = (history[-1].get("currency") if history else None) or None
    confirmed = await database.get_payouts(platform=slug, confirmed_only=True)
    cashout = service.get("cashout") or {}
    after_first = cashout.get("min_after_first") is not None and await _after_first_payout_for_account(slug, confirmed)
    declared_currency = payouts.min_payout_currency(service)
    record_currency = declared_currency if cashout.get("prefer_payout_currency") else None
    if balance_currency:
        balance_currency = payouts.payout_currency(service, balance_currency)
    separate_payout_unit = bool(record_currency and balance_currency != record_currency)
    comparable_payouts = confirmed
    if balance_currency and not separate_payout_unit:
        comparable_payouts = [
            p
            for p in confirmed
            if payouts.payout_currency(service, p.get("currency") or "USD").upper() == balance_currency.upper()
        ]
    # A provider read node by node reports its own lifetime, settlements
    # included (issue #488); balance plus confirmed payouts would miss every
    # settlement, since none is ever asked about.
    node_total = (await _node_totals()).get(slug)

    known = balance is not None
    current = float(balance or 0.0)
    lifetime = None
    # Providers such as Grass may collect points under a historical token
    # ticker. Their signed-off cash-outs each keep their own currency.
    if not separate_payout_unit and (known or comparable_payouts):
        lifetime = payouts.lifetime_earned(current, comparable_payouts)
    # The card renders every figure here in ONE unit and asks the user to compare
    # them against the provider's minimum. The balance is in whatever the
    # collector reports and the minimum in whatever the provider cashes out in;
    # for Storj and anyone-protocol those differ, so "3.50 STORJ" was really
    # $3.50 and "0.50 to go" counted down to a threshold in another unit.
    # Expressing the minimum in the BALANCE's unit keeps the comparison honest
    # and leaves the balance itself untouched.
    minimum = payouts.min_payout_in(service, balance_currency, after_first=after_first)
    multiple = bool(history and "largest_balance" in history[-1])
    comparable = not multiple and (minimum is not None or payouts.min_payout(service) is None)
    projection_balance = history[-1]["largest_balance"] if multiple and known else current
    return {
        "slug": slug,
        "current_balance": round(current, 12) if known else None,
        "projection_balance": round(projection_balance, 12) if known else None,
        # What the numbers above are actually in, so nothing has to assume.
        "balance_currency": balance_currency,
        "record_currency": record_currency,
        "min_amount": minimum,
        "min_amount_exclusive": cashout.get("min_exclusive") is True,
        # Falls back to the DECLARED unit when nothing has been collected: with
        # no balance currency, min_payout_in returns the catalog figure at face
        # value, and labelling that with None leaves the consumer holding a
        # threshold it cannot attribute to any unit.
        "min_amount_currency": (balance_currency if (minimum is not None and balance_currency) else declared_currency),
        # A pooled balance is not directly comparable to a single minimum.
        # Use projection_balance for progress in the balance currency.
        "comparable": comparable,
        # Lifetime counts CONFIRMED payouts only. A probable one folded in here
        # would let a single misread drop inflate earnings forever, invisibly.
        #
        # None when the balance is unknown AND nothing has been paid out:
        # `float(balance or 0.0)` folded "never read" into a real zero, so the
        # card stated a definite 0.00 lifetime for a service nothing had ever
        # looked at. Confirmed payouts are still a real lower bound, so they
        # keep a figure.
        "lifetime_earned": node_total["lifetime"] if node_total else lifetime,
        "confirmed_payout_count": len(comparable_payouts),
        "balance_known": known,
        # Projection stays. payouts.project already returns an explicit
        # NOT_ENOUGH_DATA state, which is a more useful answer than null — it
        # says WHY there is no estimate. Nulling it discarded that and pushed a
        # null-check onto every caller. The misleading part was never this
        # field; it was the card rendering a 0%-of-minimum bar from it, which
        # is fixed where the card is drawn.
        "projection": payouts.project(
            projection_balance, service, [] if multiple else history, balance_currency, after_first=after_first
        ),
    }


def _lan_miner_estimates(workers: list[dict[str, Any]], price: float | None) -> list[dict[str, Any]]:
    """Report fresh device readings as estimates outside the assessed totals."""
    now = datetime.now(UTC)
    estimates = []
    for worker in workers:
        if worker.get("status") != "online":
            continue
        snapshot = miner_read.sanitize_snapshot((worker.get("system_info") or {}).get("miners"))
        for device in snapshot["devices"] if snapshot else ():
            watts = device["watts"]
            age = (now - datetime.fromisoformat(device["read_at"])).total_seconds()
            if watts is not None and 0 <= age <= miner_read.STALE_AFTER:
                estimates.append(
                    {
                        "worker": worker.get("name") or f"worker {worker.get('id')}",
                        "target": device["target"],
                        "watts": watts,
                        "monthly_cost": machine_economics.monthly_cost(watts, price) if price else None,
                        "quality": "device-reported",
                    }
                )
    return estimates


@app.get("/api/fleet/economics")
async def api_fleet_economics(request: Request) -> dict[str, Any]:
    """Is each machine worth keeping powered on for what it earns?

    Deliberately per-MACHINE. Adding a bandwidth container to a box that is
    already on costs 1-3 W — below what a consumer smart plug can measure — so a
    per-service net figure would be fabricated precision. The machine-level
    question is the one with an answer: a dedicated 65 W node at 0.20/kWh costs
    about 9.50 a month against a typical 3-6 gross.

    Nothing is ever stopped or throttled on the strength of this. The
    electricity is the operator's and so is the decision.
    """
    _require_auth_api(request)
    config = await database.get_config() or {}
    try:
        # Two features shipped in one release reading DIFFERENT keys for the
        # same tariff, so setting one left the other reporting "cost unknown"
        # forever — and both unknown-paths are deliberately quiet, which is
        # exactly what hid it. power_price_per_kwh is canonical (it shipped
        # first); the newer name is honoured so nobody's existing config breaks.
        price = _tariff_price(config)
    except (TypeError, ValueError):
        price = 0.0

    # The tariff is in the user's own currency; every gross here comes from
    # get_earned_by_platform, which is USD by contract. Subtracting one from the
    # other produced a "losing money — turning it off would save that" verdict
    # off by the whole FX spread, on a payload that carried no currency label at
    # all. Convert the TARIFF, so the endpoint stays canonical USD like the rest
    # of the API and the frontend's display-currency layer can render it.
    tariff_currency = _tariff_currency(config.get("power_currency")) or "EUR"
    # The tariff as typed, kept for the break-even line, which reads against it.
    tariff_local = price
    fx_ok = True
    if price and tariff_currency != "USD":
        converted = exchange_rates.to_usd(price, tariff_currency)
        if converted is None:
            fx_ok = False
        else:
            price = converted

    # Fetched once and reused: this used to query the worker table here and
    # then again inside _get_all_worker_containers, decoding every row twice
    # to build the same list in a single request.
    raw_workers = await database.list_workers()
    workers = [_decoded_worker(w) for w in raw_workers]
    # Which platforms had a priced reading at all. Without it a service with no
    # collector, no credentials or no FX price contributes 0.0, and a machine
    # hosting only such services would get a 0.0 break-even tariff and "loses
    # money at any electricity price" on a gross nobody ever read.
    measured: set[str] = set()
    # The days each platform's credit really covers, for the expected-earnings
    # comparison on device rows.
    covered: dict[str, int] = {}
    earned = await database.get_earned_by_platform(days=30, measured=measured, covered_days=covered)
    containers = await _get_all_worker_containers(raw_workers)

    # Attribute each service's gross to the worker running it. A service on two
    # machines splits evenly: without per-node earnings there is no better
    # answer, and pretending otherwise would be invented precision again.
    per_worker_gross: dict[Any, float] = {}
    hosts: dict[str, list[Any]] = {}
    # Workers hosting at least one service, and those with at least one whose
    # earnings were actually read. A worker in the first set and not the second
    # has a gross of 0.0 that is missing data, not a measured zero.
    hosting: set[Any] = set()
    read: set[Any] = set()
    for container in containers:
        slug = egress.container_slug(container)
        if slug:
            hosts.setdefault(slug, []).append(container.get("_worker_id"))
    devices = {}
    for deployment in await database.get_deployments():
        slug = deployment["slug"]
        if deployment["status"] != "external" or slug in hosts:
            continue
        service = catalog.get_service(slug)
        if service and catalog.draws_device_power(service):
            devices[slug] = service
    for slug, worker_ids in hosts.items():
        share = float(earned.get(slug) or 0.0) / max(1, len(worker_ids))
        for worker_id in worker_ids:
            per_worker_gross[worker_id] = per_worker_gross.get(worker_id, 0.0) + share
            hosting.add(worker_id)
            if slug in measured:
                read.add(worker_id)

    # The heating share counts calendar months, so it uses the local date.
    today = datetime.now(UTC).astimezone().date()
    assessed = []
    for worker in workers:
        worker_id = worker.get("id")
        info = worker.get("system_info") or {}
        # Keyed on client_id, not the autoincrement row id.
        #
        # delete_worker removes the row and nothing else, so a host that is
        # removed and re-enrols gets a fresh id — orphaning its watts and
        # dedicated settings silently, while the old keys linger forever. The
        # id is also read from the row-id fallback for volumes written before
        # this change.
        watts = _worker_watts(config, worker)
        heat_prefix = f"worker_{_worker_config_key(worker)}"
        heat = _heat_setting(config, heat_prefix, tariff_currency)
        # The rent is typed in the tariff's currency and every figure here is
        # USD, so it converts the way the tariff does. No rate means the cost
        # is unknown, never that the machine is free to run.
        rent_local = _worker_rent(config, worker)
        # A rent is read in the currency it was typed in, never in whatever
        # the tariff says now: changing the tariff currency must not change it.
        rent_currency = _worker_rent_currency(config, worker) or tariff_currency
        rent = None
        if rent_local is not None:
            rent = rent_local if rent_currency == "USD" else exchange_rates.to_usd(rent_local, rent_currency)
        assessed.append(
            machine_economics.assess_machine(
                name=worker.get("name") or f"worker {worker.get('id')}",
                # None, not 0.0, when this worker's containers were never
                # counted. per_worker_gross is built only from ONLINE workers
                # (_get_all_worker_containers skips the rest), so defaulting an
                # offline machine to zero earnings is what produced the
                # "turn it off" advice about a host we cannot see.
                monthly_gross=(
                    per_worker_gross.get(worker_id, 0.0) if str(worker.get("status") or "") == "online" else None
                ),
                watts=watts,
                # No rate means the tariff cannot be expressed in the same unit
                # as the earnings, so there is no honest cost. None is already
                # this module's "unknown", and it reports that rather than
                # inventing a net.
                price_per_kwh=(price or None) if fx_ok else None,
                metered=_worker_is_metered(config, worker, info),
                dedicated=_worker_flag(config, worker, "dedicated"),
                # An empty list counts as zero only when the worker could
                # reach Docker and read its whole inventory.
                gross_measured=(
                    worker_id in read
                    if worker_id in hosting
                    else not placement.is_blind(worker) and not _heartbeat_partial(info)
                ),
                heat=heat,
                heating_share=_heating_share(heat, today),
                rent=rent,
                rent_unpriced=rent_local is not None and rent is None,
                price_unpriced=bool(price) and not fx_ok,
            )
        )
        assessed[-1]["kind"] = "machine"
        # The Boxes row this machine's watts are typed in, and what was typed there.
        assessed[-1]["client_id"] = str(worker.get("client_id") or worker.get("id"))
        assessed[-1].setdefault("watts", watts)
        assessed[-1]["break_even_tariff"] = _break_even_local(
            assessed[-1].get("break_even_price_per_kwh"), tariff_currency
        )
        _add_heat_fields(assessed[-1], config, heat_prefix, tariff_currency)

    for slug, service in devices.items():
        watts = _device_watts(config, slug)
        heat_prefix = f"power_device_{slug}"
        heat = _heat_setting(config, heat_prefix, tariff_currency)
        device = machine_economics.assess_machine(
            name=service["name"],
            monthly_gross=earned.get(slug, 0.0) if slug in measured else None,
            watts=watts,
            price_per_kwh=(price or None) if fx_ok else None,
            price_unpriced=bool(price) and not fx_ok,
            dedicated=True,
            heat=heat,
            heating_share=_heating_share(heat, today),
        )
        gross_basis = _gross_basis(service)
        if gross_basis == "accrued" and device["monthly_gross"] is not None:
            device["summary"] += " Earnings accrued at the pool during this period."
        device.update(
            kind="device",
            slug=slug,
            watts=watts,
            gross_basis=gross_basis,
            break_even_tariff=_break_even_local(device.get("break_even_price_per_kwh"), tariff_currency),
            expected=await _expected_earnings(
                slug, service, credited_days=covered.get(slug) if device["monthly_gross"] is not None else None
            ),
        )
        _add_heat_fields(device, config, heat_prefix, tariff_currency)
        assessed.append(device)

    summary = machine_economics.fleet_summary(assessed)
    lan_miners = _lan_miner_estimates(workers, price if fx_ok and price > 0 else None)
    costs = [device["monthly_cost"] for device in lan_miners if device["monthly_cost"] is not None]
    summary["lan_miners"] = lan_miners
    summary["lan_miners_monthly_cost"] = round(sum(costs), 4) if costs else None
    # Every figure in this payload is USD. It previously carried no currency at
    # all, so fleet.html printed bare numbers the user could not attribute to a
    # unit — and the numbers themselves mixed two.
    summary["currency"] = "USD"
    # Always, not only on an FX failure: each machine's break_even_tariff is in
    # this currency, and the page compares the two before printing "you pay".
    summary["tariff_currency"] = tariff_currency
    summary["tariff_price_per_kwh"] = tariff_local if tariff_local > 0 else None
    if not fx_ok:
        summary["fx_unavailable"] = True
        summary["cost_unavailable_reason"] = (
            f"Your electricity tariff is in {tariff_currency} and earnings are recorded in "
            f"USD. No {tariff_currency}-to-USD rate is available right now, so a running "
            "cost would be two different currencies subtracted from each other."
        )
    return summary


def _is_phone(system_info: dict[str, Any] | None) -> bool:
    """An Android worker, by either field a client sets.

    The current Android client reports ``os: "Android"`` and no device_type, so
    checking device_type alone let phones into the usage table as rows of
    nothing but dashes: a phone has no Docker stats to give.
    """
    return placement.is_android(system_info or {})


def _usage_point(rows: list[dict[str, Any]]) -> dict[str, Any]:
    """One point (an hour, or 6 on 30 days) of one server or of one container.

    CPU and memory are each container's average while it was read, weighted by
    the share of the point it ran (its heartbeats over the most any container
    had), then added up: a container that ran one hour of six adds a sixth of
    its load, not all of it. A running container whose stats read failed leaves
    the sum a floor (``cpu_partial`` / ``memory_partial``), never a silent drop.
    Traffic is each container's bytes over the seconds its deltas cover, added
    up as a rate. Unknown stays None: an hour with no rows is a gap, and a
    container with no counters (host network) leaves the traffic a floor
    (``traffic_partial``), never a total that silently misses it.
    """
    point: dict[str, Any] = {
        "cpu_percent": None,
        "memory_mb": None,
        "rx_rate": None,
        "tx_rate": None,
        "rx_bytes": None,
        "tx_bytes": None,
        "traffic_partial": False,
        "cpu_partial": False,
        "memory_partial": False,
    }

    def add(key: str, value: Any) -> None:
        if value is not None:
            point[key] = value if point[key] is None else point[key] + value

    full = max((r["beats"] for r in rows), default=0)
    for r in rows:
        share = r["beats"] / full if full else 1.0
        if r["cpu_n"]:
            add("cpu_percent", r["cpu_sum"] / r["cpu_n"] * share)
        if r["mem_n"]:
            add("memory_mb", r["mem_sum"] / r["mem_n"] * share)
        if r["cpu_n"] < r["beats"]:
            point["cpu_partial"] = True
        if r["mem_n"] < r["beats"]:
            point["memory_partial"] = True
        rx_rate = usage.rate(r["rx_bytes"], r["net_seconds"])
        tx_rate = usage.rate(r["tx_bytes"], r["net_seconds"])
        if rx_rate is None or tx_rate is None or r["no_counters"] or r["traffic_lost"]:
            point["traffic_partial"] = True
        add("rx_rate", rx_rate)
        add("tx_rate", tx_rate)
        if rx_rate is not None and tx_rate is not None:
            add("rx_bytes", r["rx_bytes"])
            add("tx_bytes", r["tx_bytes"])
    for key in ("cpu_percent", "rx_rate", "tx_rate"):
        if point[key] is not None:
            point[key] = round(point[key], 2)
    if point["memory_mb"] is not None:
        point["memory_mb"] = round(point["memory_mb"], 1)
    return point


@app.get("/api/usage")
async def api_usage(
    request: Request, days: int = 7, worker_id: int | None = None, container: str | None = None
) -> dict[str, Any]:
    """Hourly CPU, memory and traffic of one server, or of one of its containers.

    ``servers`` feeds the two pickers: every server (phones left out, they have
    no Docker stats) and the containers it reported in the window. ``hours``
    is the start of every point in the window, oldest first: one per hour on
    7 days, one per ``step`` (6 hours) on 30, where 720 hourly points would be
    noise on a small chart. Each series has one value per point; None is "no
    reading", drawn as a gap, never as 0.
    """
    _require_auth_api(request)
    days = min(max(int(days), 1), 30)
    step = 3600 if days <= 7 else 6 * 3600
    now_point = int(time.time() // step) * step
    hours = [now_point - i * step for i in range(days * 86400 // step - 1, -1, -1)]
    workers = {
        w["id"]: w for w in await database.list_workers() if not _is_phone(_safe_json(w.get("system_info", "{}"), {}))
    }
    rows = [r for r in await database.get_usage_hourly(hours[0]) if r["worker_id"] in workers]

    by_worker: dict[int, dict[str, dict[str, Any]]] = {}
    for r in rows:
        seen = by_worker.setdefault(r["worker_id"], {}).setdefault(
            r["container"], {"name": r["container"], "slug": r["slug"], "no_counters": False}
        )
        seen["slug"] = r["slug"]
        seen["no_counters"] = seen["no_counters"] or bool(r["no_counters"])
    servers = []
    for wid, w in sorted(workers.items(), key=lambda kv: (kv[1].get("name") or "").lower()):
        containers = sorted(by_worker.get(wid, {}).values(), key=lambda c: c["name"])
        for c in containers:
            c["service"] = (catalog.get_service(c["slug"]) or {}).get("name") or c["slug"]
        servers.append(
            {
                "worker_id": wid,
                "name": w.get("name") or f"worker {wid}",
                "status": w.get("status"),
                "containers": containers,
            }
        )
    if worker_id not in workers:
        with_data = [s for s in servers if s["containers"]]
        worker_id = (with_data or servers or [{"worker_id": None}])[0]["worker_id"]
    if container is not None and container not in by_worker.get(worker_id, {}):
        container = None

    # One merged row per container and point: sums and counts add, so a 6-hour
    # point is the average over the hours that had readings.
    merged: dict[tuple[int, str], dict[str, Any]] = {}
    for r in rows:
        if r["worker_id"] != worker_id or (container is not None and r["container"] != container):
            continue
        point = r["hour"] // step * step
        m = merged.get((point, r["container"]))
        if m is None:
            merged[(point, r["container"])] = dict(r)
            continue
        for key in ("beats", "cpu_sum", "cpu_n", "mem_sum", "mem_n", "net_seconds", "no_counters", "traffic_lost"):
            m[key] += r[key]
        for key in ("rx_bytes", "tx_bytes"):
            if r[key] is not None:
                m[key] = r[key] if m[key] is None else m[key] + r[key]
    per_hour: dict[int, list[dict[str, Any]]] = {}
    for (point, _), m in merged.items():
        per_hour.setdefault(point, []).append(m)
    points = [_usage_point(per_hour[h]) if h in per_hour else None for h in hours]
    keys = (
        "cpu_percent",
        "memory_mb",
        "rx_rate",
        "tx_rate",
        "rx_bytes",
        "tx_bytes",
        "traffic_partial",
        "cpu_partial",
        "memory_partial",
    )
    series = {k: [None if p is None else p[k] for p in points] for k in keys}
    return {
        "days": days,
        "step": step,
        "hours": hours,
        "servers": servers,
        "worker_id": worker_id,
        "container": container,
        "series": series,
    }


@app.get("/api/services/{slug}/deploy-risk")
async def api_deploy_risk(request: Request, slug: str) -> dict[str, Any]:
    """What the user should know BEFORE deploying this, in plain words.

    The documented risk of proxyware is not container escape — it is that
    someone else's traffic exits the user's address and is attributed to them.
    That belongs at the deploy step, not buried in an FAQ: a self-hosting
    audience is persuaded by a project that owns the downside.

    The notice is driven by the service's own disclosure entry, so it fires
    where strangers really do route through the user's IP and stays silent for a
    storage node, where it would be false and would train people to click past
    warnings that matter.
    """
    _require_auth_api(request)
    service = catalog.get_service(slug)
    if not service:
        raise HTTPException(status_code=404, detail=t("api.unknown_service", slug=slug))

    return {
        "slug": slug,
        "attribution": lan_isolation.attribution_notice(service),
        "isolation": lan_isolation.assess(service),
        "mining": catalog.mining_facts(service),
    }


@app.get("/api/fleet/isolation-guide")
async def api_isolation_guide(request: Request) -> dict[str, Any]:
    """Which services can be LAN-isolated, and what each one needs allowed.

    Returns the recipe rather than applying it. Creating bridges and firewall
    rules on someone's host is a change with real blast radius, and several
    services break in ways that cost money when the exceptions are missed.
    """
    _require_auth_api(request)
    assessed = [lan_isolation.assess(s) for s in catalog.get_services()]
    return {
        "network_name": lan_isolation.DEFAULT_NETWORK_NAME,
        "blocked_destinations": list(lan_isolation.RFC1918 + lan_isolation.LINK_LOCAL),
        "compose_snippet": lan_isolation.compose_snippet(),
        "isolatable": [a["slug"] for a in assessed if a["verdict"] == lan_isolation.ISOLATABLE],
        "needs_exceptions": [a for a in assessed if a["verdict"] == lan_isolation.NEEDS_EXCEPTIONS],
        "not_isolatable": [a for a in assessed if a["verdict"] == lan_isolation.NOT_ISOLATABLE],
    }


@app.get("/api/disclosure/coverage")
async def api_disclosure_coverage(request: Request) -> dict[str, Any]:
    """How much of the catalog is documented, and which services are not.

    Deliberately reports the gap: presenting the documented subset without
    saying what is missing would imply a completeness the catalog does not have.
    """
    _require_auth_api(request)
    return disclosure.coverage(catalog.get_services())


@app.get("/api/payout-registry")
async def api_payout_registry(request: Request) -> dict[str, Any]:
    """Where every service pays out (CashPilot-luj, tier 1).

    OWNER-ONLY, deliberately. The addresses themselves are public data, but this
    response maps one person to all of their wallets at once -- exactly the
    correlation an ordinary viewer has no business being handed.
    """
    _require_owner(request)
    return await payout_registry.registry(read_addresses=_read_payout_addresses)


async def _backup_box(slug: str, worker_id: Any) -> dict[str, Any]:
    """The box running ``slug`` that a backup confirmation or export is about.

    Refuses a service whose catalog declares nothing irreplaceable, and a box
    that does not report the service: a confirmation for either would be a
    confirmation of nothing.
    """
    svc = catalog.get_service(slug)
    if not svc or not payout_registry.critical_state(svc):
        raise HTTPException(status_code=404, detail=t("api.service_keeps_no_irreplaceable_state"))
    if isinstance(worker_id, bool) or not isinstance(worker_id, int):
        raise HTTPException(status_code=400, detail=t("api.worker_id_must_number"))
    workers = await database.list_workers()
    for row in placement.runs_on(workers).get(slug, []):
        if row["worker_id"] == worker_id and not row["android"]:
            return {"worker_id": worker_id, "name": row["name"], "workers": workers}
    raise HTTPException(status_code=404, detail=t("api.box_does_not_run_service"))


async def _json_object(request: Request) -> dict[str, Any]:
    """The request body as a JSON object.

    Read by hand rather than through a pydantic model: a 422 from a model echoes
    the offending input, and the input here can be a passphrase.
    """
    try:
        body = await request.json()
    except ValueError:
        body = None
    if not isinstance(body, dict):
        raise HTTPException(status_code=400, detail=t("api.expected_json_object"))
    return body


@app.post("/api/payout-registry/{slug}/backup-confirm")
async def api_backup_confirm(slug: str, request: Request) -> dict[str, Any]:
    """The owner says this box's copy of ``slug`` is backed up.

    Recorded with the state fingerprint the box reports now, so a new volume
    later voids it. OWNER-ONLY, like the page.
    """
    _require_owner(request)
    body = await _json_object(request)
    box = await _backup_box(slug, body.get("worker_id"))
    current = payout_registry.state_ids(box["workers"]).get((box["worker_id"], slug))
    await database.confirm_state_backup(slug, box["worker_id"], current, "manual")
    return {"ok": True}


@app.delete("/api/payout-registry/{slug}/backup-confirm")
async def api_backup_unconfirm(slug: str, request: Request) -> dict[str, Any]:
    """Take a confirmation back: the box shows as not backed up again.

    ``worker_id`` is read after the owner check, so an anonymous caller gets
    401 rather than a validation error.
    """
    _require_owner(request)
    try:
        worker_id = int(request.query_params.get("worker_id", ""))
    except ValueError:
        raise HTTPException(status_code=400, detail=t("api.worker_id_must_number")) from None
    await database.clear_state_backup(slug, worker_id)
    return {"ok": True}


@app.post("/api/payout-registry/{slug}/backup-export")
async def api_backup_export(slug: str, request: Request) -> dict[str, Any]:
    """Download an encrypted backup of ``slug``'s irreplaceable state on one box.

    The worker reads only the catalog's ``critical_volumes`` and encrypts there,
    to the recipient public key or passphrase the owner gives here; this
    installation keeps neither, so it cannot open what it exports. The bundle
    comes back in this response and goes nowhere else. A successful export
    counts as a confirmed backup of that box.

    Never logs or echoes the passphrase: the body is read by hand, and the only
    errors returned are the worker's own, which never contain it.
    """
    _require_owner(request)
    body = await _json_object(request)
    passphrase = body.get("passphrase")
    recipient = body.get("recipient_public_key")
    if not isinstance(passphrase, str | None) or not isinstance(recipient, str | None):
        raise HTTPException(status_code=400, detail=t("api.passphrase_public_key_must_text"))
    if bool(passphrase) == bool(recipient):
        raise HTTPException(status_code=400, detail=t("api.give_either_passphrase_recipient_public"))
    if passphrase:
        # A typo would give a file nobody can open, and the export below marks
        # the box as backed up. Compared, never echoed.
        repeat = body.get("passphrase_repeat")
        if not isinstance(repeat, str) or not secrets.compare_digest(repeat.encode(), passphrase.encode()):
            raise HTTPException(status_code=400, detail=t("api.two_passphrases_differ_type_again"))
    box = await _backup_box(slug, body.get("worker_id"))
    worker_id = box["worker_id"]

    update = t("api.backup_worker_too_old")
    if "state_backup" not in await _worker_features(worker_id):
        raise HTTPException(status_code=409, detail=update)
    try:
        result = await _proxy_to_worker(
            worker_id,
            "POST",
            f"/api/containers/{slug}/backup",
            json={"passphrase": passphrase} if passphrase else {"recipient_public_key": recipient},
            timeout=180,
        )
    except HTTPException as exc:
        if exc.status_code == 404:
            raise HTTPException(status_code=409, detail=update) from exc
        raise
    bundle = result.get("bundle_b64") if isinstance(result, dict) else None
    if not isinstance(bundle, str) or not bundle:
        raise HTTPException(status_code=502, detail=t("api.worker_answered_without_backup"))

    archived = result.get("state_id")
    fingerprint = (
        archived
        if isinstance(archived, str) and archived
        else payout_registry.state_ids(box["workers"]).get((worker_id, slug))
    )
    await database.confirm_state_backup(slug, worker_id, fingerprint, "export")
    try:
        # A restore of this file needs no typed confirmation: this CashPilot made it.
        digest = hashlib.sha256(base64.b64decode(bundle, validate=True)).hexdigest()
        # Only the worker's own answer names the volume it read. The heartbeat's
        # guess is the last container of the slug, which may be another one of
        # the image or a volume swapped since: no volume is the safe answer.
        here = database.backup_origin(worker_id, archived)
        # A node this box got from a restore keeps the origin it had: one node, one origin.
        origin = await database.backup_lineage(slug, worker_id, here) or here
        await database.record_backup(slug, worker_id, digest, "export", origin, here)
    except Exception:  # noqa: BLE001 - the file is good; only the ledger row is missing
        logger.warning("Could not record the backup of %s from worker %s in the ledger", slug, worker_id, exc_info=True)
    box_name = re.sub(r"[^A-Za-z0-9._-]+", "-", str(box["name"])).strip("-") or str(worker_id)
    return {
        "filename": f"cashpilot-{slug}-{box_name}-{datetime.now(UTC):%Y%m%d}.cpbackup",
        "bytes": result.get("bytes"),
        "targets": result.get("targets") or [],
        "bundle_b64": bundle,
    }


async def _read_payout_addresses(worker_id: int) -> list[dict[str, Any]]:
    """Addresses set inside one worker's containers (its /api/payout-addresses).

    A worker from before this endpoint answers 404, which the registry shows as
    "not checked", never as "not set".
    """
    result = await _proxy_to_worker(worker_id, "GET", "/api/payout-addresses", timeout=15)
    rows = result.get("addresses") if isinstance(result, dict) else None
    return rows if isinstance(rows, list) else []


async def _read_node_figures(slug: str, unreached: list[str] | None = None) -> list[dict[str, Any]]:
    """What each node of ``slug`` says about its own earnings (issue #488).

    Asks every online worker that runs the service (its /api/node-earnings).
    A worker that does not answer, or one from before the endpoint (404), adds
    nothing: its node keeps the figures it last reported. The names of the
    workers that did not answer go into ``unreached``, so the collector can say
    a node was missed because its worker was busy, not because it moved.
    """
    try:
        where = placement.runs_on(await database.list_workers())
    except Exception as exc:  # noqa: BLE001 - no fleet means no readings, not a crash
        logger.warning("Could not read the workers for the %s node read: %s", slug, exc)
        return []
    rows_for = [r for r in where.get(slug, []) if r["online"] and not r["android"] and r["status"] == "running"]
    names = {r["worker_id"]: str(r.get("name") or r["worker_id"]) for r in rows_for}
    targets = sorted(names, key=str)

    async def _one(worker_id: Any) -> list[dict[str, Any]]:
        try:
            result = await _proxy_to_worker(worker_id, "GET", "/api/node-earnings", timeout=20)
        except Exception as exc:  # noqa: BLE001 - one worker never fails the read
            logger.info("Could not read %s node figures from worker %s: %s", slug, worker_id, exc)
            if unreached is not None:
                unreached.append(names[worker_id])
            return []
        rows = result.get("nodes") if isinstance(result, dict) else None
        found = [r for r in rows or [] if isinstance(r, dict) and r.get("slug") == slug and not r.get("error")]
        for r in found:
            r["worker_id"] = worker_id
            if r.get("node"):
                _node_reader[str(r["node"]).lower()] = names[worker_id]
        await _record_node_identities(slug, worker_id, [(r.get("node"), r.get("instance")) for r in found])
        return found

    readings: list[dict[str, Any]] = []
    for rows in await asyncio.gather(*(_one(wid) for wid in targets)):
        for row in rows:
            try:
                balance, lifetime = float(row["balance"]), float(row["lifetime"])
            except (KeyError, TypeError, ValueError):
                continue
            if not (math.isfinite(balance) and math.isfinite(lifetime) and 0 <= balance <= lifetime):
                continue
            reading: dict[str, Any] = {"node": str(row.get("node") or ""), "balance": balance, "lifetime": lifetime}
            if "account_id" in row:
                if not isinstance(row["account_id"], str) or not re.fullmatch(
                    earning_accounts.UUID4_PATTERN, row["account_id"]
                ):
                    continue
                reading.update(account_id=row["account_id"], worker_id=row["worker_id"])
            # The settlement sums are optional: a node whose history could not
            # be read still counts, it only adds nothing to the fee share.
            try:
                net, fees = float(row["settled_net"]), float(row["settled_fees"])
            except (KeyError, TypeError, ValueError):
                net = fees = -1.0
            if math.isfinite(net) and math.isfinite(fees) and net >= 0 and fees >= 0:
                reading.update(settled_net=net, settled_fees=fees)
            readings.append(reading)
    return [r for r in readings if r["node"]]


async def _record_node_identities(slug: str, worker_id: int, nodes: list[tuple[Any, Any]]) -> None:
    """Keep the node identities a worker reported in the identity ledger, marked as reported.

    Each is a (node identity, copy) pair. The value comes from inside the node
    (a hostile image says what it likes), so only a plain token is kept, one
    per copy (a new one retires the old), it is labelled as reported by the
    node in the Identities list, and nothing ever offers it for reuse.
    Bookkeeping: a failure is logged, never raised into the earnings read.
    """
    try:
        for node, instance in nodes:
            await database.record_node_identity(slug, int(worker_id), str(node or ""), instance or 1)
    except Exception:  # noqa: BLE001
        logger.warning("Could not record the %s node identities of worker %s", slug, worker_id, exc_info=True)


async def _node_totals() -> dict[str, dict[str, Any]]:
    """Per-node totals (issue #488), or none when they cannot be read.

    Only Mysterium has any, so a failed read must not cost every other
    service its figures: without them the totals fall back to balance plus
    confirmed payouts, as before.
    """
    try:
        return await database.get_node_totals()
    except Exception as exc:  # noqa: BLE001 - the cards must still render
        logger.warning("Could not read the per-node totals: %s", exc)
        return {}


async def _attach_node_readings(collector: Any) -> None:
    """Hand a collector its nodes' own figures, when its catalog entry reads them."""
    slug = getattr(collector, "platform", "")
    if not hasattr(collector, "node_readings"):
        return
    if not isinstance(((catalog.get_service(slug) or {}).get("collector") or {}).get("node_read"), dict):
        return
    unreached: list[str] = []
    collector.node_readings = await _read_node_figures(slug, unreached)
    collector.unreached_workers = unreached
    collector.node_readers = dict(_node_reader)
    try:
        collector.known_nodes = await database.get_node_ids(slug)
        workers = await database.list_workers()
    except Exception as exc:  # noqa: BLE001 - a failed read is no empty history
        logger.warning("Could not read the known %s nodes: %s", slug, exc)
        # Without the history every unread node would look never read, and the
        # "runs on no worker" notice could fire for a node read many times.
        # Held back like the first collection after a start.
        collector.workers_settling = True
        return
    # The first collection after a start runs before some workers have
    # heartbeated: a node only they run is unread for no reason the user can act on.
    collector.workers_settling = not _collected_since_start and any(
        w.get("status") == "online" and str(w.get("last_heartbeat") or "") < _PROCESS_STARTED for w in workers
    )


@app.get("/api/payout-balances")
async def api_payout_balances(request: Request) -> dict[str, Any]:
    """What is actually AT each payout address (CashPilot-dv6, tier 2).

    OWNER-ONLY, same reasoning as the registry it builds on.

    A SEPARATE endpoint from /api/payout-registry on purpose. The registry is a
    local join and answers instantly; these are network reads against public
    RPCs that can take seconds or time out. Folding them together would make the
    whole payout table hostage to the slowest chain, so the page renders the
    table first and fills these in afterwards.

    Only addresses we actually hold are queried -- an `internal`, `minted` or
    `unknown` service has no address, and asking a public RPC about nothing is
    both pointless and rude.
    """
    _require_owner(request)
    registry = await payout_registry.registry(read_addresses=_read_payout_addresses)

    wanted = [
        row
        for row in registry["entries"]
        if row.get("model") in ("external", "minted")
        and row.get("address")
        and (row.get("chain") in onchain.CHAINS or row.get("chain") in onchain.PRIVATE_CHAINS)
    ]
    results = await onchain.balances([(row["chain"], row["address"]) for row in wanted])

    balances: dict[str, Any] = {}
    for row, result in zip(wanted, results, strict=True):
        # Decimal does not survive JSON. str() keeps every digit, which is the
        # whole reason the reader uses Decimal in the first place -- a float here
        # would undo it at the last step.
        amount = result.get("amount")
        pending = result.get("pending")
        balances[row["slug"]] = {
            **result,
            "amount": None if amount is None else str(amount),
            "pending": None if pending is None else str(pending),
        }

    return {
        "balances": balances,
        # Named so the UI can say "3 of 5 addresses could not be checked"
        # instead of quietly showing fewer rows than it did a moment ago.
        "checked": sum(row["chain"] in onchain.CHAINS for row in wanted),
        "unreadable": sum(r.get("state") in (onchain.UNREACHABLE, onchain.INVALID) for r in results),
    }


@app.get("/api/payout-receipts")
async def api_payout_receipts(request: Request) -> dict[str, Any]:
    """Whether anything has ever ARRIVED at each payout address (CashPilot-l09j),
    and the one warning those facts can support: a payout that looks overdue
    (CashPilot-ftrt).

    OWNER-ONLY, like the registry. A separate endpoint for the same reason as
    /api/payout-balances: these are explorer reads that can be slow, so the
    page fills them in after the table renders.

    ``receipts`` are facts about each address, never a judgement of the
    service: a low balance is what withdrawing looks like. ``findings`` holds
    only the rows where every input of app/payout_findings.py is sound.
    """
    _require_owner(request)
    registry = await payout_registry.registry(read_addresses=_read_payout_addresses)
    receipts = await payout_receipts.for_entries(registry["entries"])
    # Before the receipts are sent: a re-read made for a warning replaces them.
    findings = await payout_findings.for_entries(registry["entries"], receipts)
    return {"receipts": receipts, "findings": findings}


@app.get("/api/update-status")
async def api_update_status(request: Request) -> dict[str, Any]:
    """Whether a newer CashPilot has been released (CashPilot-w0ss).

    Reads the cached result only -- it never fetches on the request path, so a
    slow or unreachable GitHub cannot make a page load slowly. The scheduler
    refreshes it once a day.

    ``known`` is the honest field. False means we do not know, which is NOT the
    same as up to date, and the UI must not render it as reassurance.
    ``security`` says a newer release fixes a security problem; the banner shows
    that one at once rather than after its weekly pause (issue #715).
    """
    _require_auth_api(request)
    return update_check.state()


# How stale the collection stamp may grow before it is a problem: 2.5x the
# interval tolerates one slow run and one missed slot before declaring the
# machinery dead — the same flap-resistance reasoning as the worker's window.
_COLLECTION_STALE_FACTOR = 2.5


@app.get("/api/health")
async def api_health(response: Response) -> dict[str, Any]:
    """Health of the UI process itself (no auth — the Docker healthcheck asks).

    Reports whether this process can still DO ITS JOB, not merely whether the
    port answers. The container healthcheck used to be a TCP connect, which the
    kernel's listen backlog completes for a wedged uvicorn, a dead scheduler or
    an unwritable database — every internal failure rendered as "healthy". A
    check that cannot fail for the failure you actually have is not a check.

    Three concrete questions, each a distinct operational failure an operator
    can act on: is the scheduler running, has the collection machinery
    completed a run recently (a wedged collection lock freezes this stamp —
    the skip line used to disguise that as routine), and can the database be
    read. Values are deliberately generic state names, no secrets.
    """
    problems: list[str] = []
    if not scheduler.running:
        problems.append("scheduler stopped")
    stale_after = _COLLECTION_STALE_FACTOR * COLLECT_INTERVAL_MIN * 60
    age = time.monotonic() - _last_collection_finished
    if age > stale_after:
        problems.append(f"no collection completed in {int(age // 60)} minutes")
    try:
        await database.get_config()
    except Exception:  # noqa: BLE001 - the reason goes to the body, not a 500
        problems.append("database unreadable")
    body: dict[str, Any] = {"status": "ok"}
    if problems:
        response.status_code = 503
        body["status"] = "degraded"
        body["problems"] = problems
    return body


_DISCONTINUED_ALERT_KINDS = frozenset(
    {"", "collector", "account_disabled", "notice", "flatline", "container", "missing", "proxied", "stall"}
)
_PROXIED_TUNNEL_SLUG_RE = re.compile(r"^cashpilot-tunnel-(.+)-p\d+$")
_PROXIED_COPY_SLUG_RE = re.compile(r"^cashpilot-(.+)-p\d+$")
_COPY_SUFFIX_RE = re.compile(r"-(?:p)?\d+$")


def _alert_service_slug(kind: str, raw: str) -> str | None:
    """Resolve the exact catalog slug an alert subject names, never by prefix."""
    base = raw.rpartition("@")[0] if "@" in raw else raw
    if not base:
        return None
    if kind == "proxied":
        if base.startswith("cashpilot-tunnel-"):
            m = _PROXIED_TUNNEL_SLUG_RE.match(base)
            return m.group(1) if m else None
        if base.startswith("cashpilot-"):
            m = _PROXIED_COPY_SLUG_RE.match(base)
            return m.group(1) if m else None
        return base if catalog.get_service(base) is not None else None
    if kind in ("container", "stall"):
        stem = base.removeprefix("cashpilot-")
        if catalog.get_service(stem) is not None:
            return stem
        trimmed = _COPY_SUFFIX_RE.sub("", stem)
        if trimmed != stem and catalog.get_service(trimmed) is not None:
            return trimmed
        return None
    return base


@app.get("/api/collector-alerts")
async def api_collector_alerts(request: Request) -> dict[str, Any]:
    """The bell: collector errors and notices from the last run, the dated
    reminders (kind ``reminder``, _reminder_bell), and whether a run has
    happened and is recent (``collected``, ``collection_stale``).

    Reminders are not collection results. A client that wants errors only
    filters on ``kind``. Neither a reminder nor any entry says that collection
    works: the bell shows the stale and never-ran lines whatever the list holds.

    The bell rendered an empty list as "All collectors healthy". On a fresh
    install — or after a restart, before the first hourly collection — nothing
    has been checked, so that affirmative is unearned: it is the same
    absent-equals-true shape this codebase rejects everywhere else. The bell's
    own FAILURE path is written correctly ("Alerts unavailable" rather than
    healthy), which makes the never-ran case the outlier (CashPilot-tb5).

    Returning an object rather than a bare list so "no alerts" and "nothing has
    run" can be told apart at all. The UI is the only consumer and ships with
    this.
    """
    user = _require_auth_api(request)
    # Activity alerts name a box's LAN probing; the Activity page is owner
    # only, so its alerts are too. So are image updates: the Fleet page shows
    # them to the owner only, and only the owner can act on one.
    owner = auth.require_role(user, "owner")
    sanitized: list[dict[str, Any]] = []
    # Checked on every read, never cached with the alert: a removed referral
    # service loses its account links at once (Eligibility.link_shown).
    in_use = await _eligibility()
    for alert in _collector_alerts:
        kind = str(alert.get("kind", ""))
        if not owner and (kind.startswith("activity_") or kind == "image_update"):
            continue
        if kind in _DISCONTINUED_ALERT_KINDS:
            slug = _alert_service_slug(kind, str(alert.get("platform", "")))
            if slug and _is_dead_service(slug):
                continue
        error_msg = alert.get("error", "")
        clean = error_msg[:_MAX_ALERT_ERROR_LEN]
        if len(error_msg) > _MAX_ALERT_ERROR_LEN:
            clean += "..."
        # `kind` is additive and defaults to "collector", so a frontend that
        # does not read it behaves exactly as before. `category` is the failure
        # TAXONOMY (auth/transient/shape) and is only present when a collector
        # actually classified it -- absent is unknown, never transient.
        entry = {"kind": alert.get("kind", "collector"), "platform": alert["platform"], "error": clean}
        target = alert.get("focus_target") or alert.get("client_id")
        if target:
            # Two boxes can report the same alert for the same app. Keep their
            # controls distinct across polls without exposing internal ids.
            entry["focus_id"] = hashlib.sha256(f"{kind}:{target}".encode()).hexdigest()
        if alert.get("category"):
            entry["category"] = alert["category"]
        if _signed_in_owner(user) and alert.get("devices"):
            # An unlinked device's full id and the link that adds it: while it
            # is unlinked the id claims its earnings, so only a signed-in owner
            # gets them, never an API key. Every other caller, and every push,
            # has the masked text.
            shown = in_use.link_shown(alert["platform"])
            entry["devices"] = [
                {"id": d["id"], "masked": d["masked"], "url": d["url"] if shown else ""} for d in alert["devices"]
            ]
            entry["device_steps"] = alert.get("device_steps", "")
        if alert.get("kind") == "missing" and "everywhere" in alert:
            # What the dashboard's Forget buttons act on. Absent on an entry
            # restored at startup until the next health check rebuilds it.
            entry["everywhere"] = bool(alert["everywhere"])
            entry["name"] = alert.get("name") or alert["platform"]
            entry["boxes"] = [{"worker_id": b["worker_id"], "name": b["name"]} for b in alert.get("boxes") or []]
        if kind == "account_disabled":
            # With no deployment left, the dashboard's Contact link comes from
            # these catalog fields on the alert itself.
            entry["name"] = alert.get("name") or alert["platform"]
            shown = in_use.link_shown(alert["platform"])
            entry["support_url"] = alert.get("support_url", "") if shown else ""
        sanitized.append(entry)
    # Reminders (_reminder_bell) are worked out on each read, so Done clears
    # them at once. A failed check drops only them: Money waiting says
    # "Could not check" for the same failure. They are never collector
    # errors: an empty list of errors with reminders in it is still "no
    # errors", and staleness is reported apart from the list below.
    try:
        sanitized.extend(await _reminder_bell(owner, in_use))
    except Exception as exc:  # noqa: BLE001 - the rest of the bell must still answer
        logger.warning("Bell: could not check the reminders: %s", type(exc).__name__)
    # The staleness flag is what keeps "All collectors healthy" honest: the
    # collected latch below is permanent once set, so after a scheduler death
    # the bell would affirm health forever on the strength of a collection
    # that stopped happening. Decided server-side so the frontend never has
    # to know the interval.
    age = int(time.monotonic() - _last_collection_finished)
    return {
        "alerts": sanitized,
        # Settings > Notifications: kinds the bell number leaves out. The list
        # above keeps them, so the bell still shows every problem.
        "badge_off": notify_prefs.badge_off_kinds(),
        "collected": _collection_has_run,
        "last_run_age_seconds": age,
        "collection_stale": age > _COLLECTION_STALE_FACTOR * COLLECT_INTERVAL_MIN * 60,
    }


@app.get("/api/exchange-rates")
async def api_exchange_rates(request: Request) -> dict[str, Any]:
    """Return current exchange rates (fiat + crypto) for frontend conversion."""
    _require_auth_api(request)
    return exchange_rates.get_all()


@app.get("/api/services/{slug}/per-node-earnings")
async def api_per_node_earnings(request: Request, slug: str) -> list[dict[str, Any]]:
    """Return per-node earnings for services that support it (e.g. MystNodes).

    Owner only: each row names a node's identity and its LAN address, which are
    not a viewer's or writer's to read. No page calls this yet; the reader key
    must never be opted in here.
    """
    _require_owner(request)
    config = await database.get_config() or {}
    if not isinstance(config, dict):
        config = {}

    # Driven by the catalog, not by a slug comparison. This used to read
    # `if slug == "mysterium"` and import that collector class by name — two
    # pieces of service-specific knowledge in app/, where the repo's own rule
    # says neither belongs. Adding a second service that reports per-node
    # figures meant editing this function; now it means one line of YAML.
    service = catalog.get_service(slug)
    declares_per_node = bool((service.get("collector") or {}).get("per_node_earnings")) if service else False
    if not declares_per_node:
        return []

    # Imported here, matching api_test_credentials: app.collectors pulls in every
    # collector module, and importing it at module scope would drag that whole
    # tree into any process that imports app.main.
    from app import collectors

    collector, missing = collectors.build_one(slug, config)
    if collector is None or missing:
        return []
    try:
        # The capability is declared in YAML, so a service can claim it without
        # its collector implementing it yet. Refuse rather than 500.
        getter = getattr(collector, "get_per_node_earnings", None)
        if getter is None:
            logger.warning("%s declares per_node_earnings but its collector does not implement it", slug)
            return []
        try:
            return await getter()
        except Exception as exc:
            # This call reaches a THIRD-PARTY API: it times out, rate-limits,
            # and returns HTML instead of JSON on a bad day. None of that is a
            # fault in CashPilot, and none of it should reach the user as a raw
            # 500 — every other collector call in this file degrades instead.
            # An empty per-node breakdown alongside the account total is a
            # smaller loss than a broken page.
            logger.warning("Per-node earnings unavailable for %s: %s", slug, exc)
            return []
    finally:
        with contextlib.suppress(Exception):
            await collector.close()


def _config_flag(config: dict[str, Any], key: str) -> bool:
    """A stored config value read as a boolean.

    Config values are TEXT. `bool("false")` is True, so a user who set a flag
    to "false", "0" or "no" got the opposite of what they asked for. Uses the
    same truthy set as database.set_config so a value written by one half of
    the app means the same thing to the other.
    """
    from app.database import _TRUTHY

    return str(config.get(key, "") or "").strip().lower() in _TRUTHY


def _rent_currency(config: dict[str, Any]) -> str | None:
    """The currency a typed rent is read in, or None when nothing has set it.

    A rent uses the tariff's currency. With no currency saved, a stored tariff
    price is read as EUR, as api_fleet_economics reads it, so its rent is too.
    With neither, the Fleet page saves the viewer's display currency with the
    rent, so a VPS-only owner never has their rent read as EUR by default.
    """
    try:
        has_price = _tariff_price(config) > 0
    except (TypeError, ValueError):
        has_price = False
    return _tariff_currency(config.get("power_currency")) or ("EUR" if has_price else None)


def _tariff_price(config: dict[str, Any]) -> float:
    """The electricity price per kWh, honouring the legacy key name.

    `electricity_price_per_kwh` was renamed to `power_price_per_kwh`. One
    endpoint accepted both and the other accepted only the new name, so an
    upgrading user who had set the old key saw running costs on the fleet page
    and "cost unknown" on the dashboard, from the same stored value. Both now
    resolve through here.
    """
    return float(config.get("power_price_per_kwh") or config.get("electricity_price_per_kwh") or 0.0)


def _to_usd_with_stored(amount: float, currency: str, stored_rate: float | None) -> float | None:
    """Convert to USD, falling back to the rate the reading was RECORDED at.

    ``exchange_rates.to_usd`` consults only the live caches, so a crypto whose
    rate lookup is merely stale was dropped from the dashboard total entirely —
    silently, with nothing on screen saying the headline figure was incomplete.

    This is not a new rule. ``get_earnings_dashboard_summary`` and
    ``get_earned_by_platform`` already price rows this way, and
    ``upsert_earnings`` stores ``fx_rate_usd`` on every row specifically so
    "the USD value of a historical non-USD reading cannot be reconstructed
    later" without it. The Total was the one figure applying a stricter rule
    than the cards beside it, which is why they disagreed.

    A stored rate is the rate at collection time rather than now — imperfect,
    and much better than omitting the holding. Callers count what still cannot
    be priced so the response can say so.

    Module-level rather than a closure: defined inside the loop it captured
    ``currency`` late, so every conversion would have used the LAST currency
    seen (ruff B023).
    """
    live = exchange_rates.to_usd(amount, currency)
    if live is not None:
        return live
    return amount * stored_rate if stored_rate is not None else None


def _worker_flag(config: dict[str, Any], worker: dict[str, Any], suffix: str) -> bool:
    """A per-worker boolean setting, read by client_id with a row-id fallback.

    Two problems in one place. Config values are TEXT, so ``bool("false")`` is
    True and a user who set a flag to "false" got the opposite of what they
    asked for; ``database._TRUTHY`` is the parser the rest of the app already
    uses. And the key was built from the AUTOINCREMENT row id, which changes
    when a host is removed and re-enrolled — silently orphaning the setting —
    so ``client_id`` is preferred, with the old id-based key still honoured for
    volumes written before this change.
    """
    for key in (f"worker_{_worker_config_key(worker)}_{suffix}", f"worker_{worker.get('id')}_{suffix}"):
        if str(config.get(key, "") or "").strip():
            return _config_flag(config, key)
    return False


def _worker_is_metered(config: dict[str, Any], worker: dict[str, Any], info: dict[str, Any]) -> bool:
    key = f"worker_{_worker_config_key(worker)}_unmetered"
    # This setting has no legacy row-id key. A numeric client ID can match
    # another worker's row ID, so only look up the key the Fleet page saves.
    if str(config.get(key) or "").strip():
        return not _config_flag(config, key)
    return power.is_metered(info)


def _worker_config_key(worker: dict[str, Any]) -> str:
    """The stable identifier for per-worker config keys.

    The row id is an AUTOINCREMENT primary key and ``delete_worker`` deletes the
    row without touching config, so a host removed and re-enrolled comes back
    under a new id — silently orphaning its watts and dedicated settings while
    the old keys linger. ``client_id`` is UNIQUE and survives re-enrolment,
    which is what these settings should have been keyed on.
    """
    return str(worker.get("client_id") or worker.get("id") or "")


def _worker_watts(config: dict[str, Any], worker: dict[str, Any]) -> float | None:
    """The wall draw the user typed for this machine, or None.

    Read client_id first, then the row id for values written before that
    changed. One reader for every consumer: the fleet economics card, the
    per-service net figures and the fleet list's input box all used to build
    this lookup inline, and three copies of a lookup drift apart.
    """
    raw = config.get(f"worker_{_worker_config_key(worker)}_watts") or config.get(f"worker_{worker.get('id')}_watts")
    try:
        value = float(raw) if raw else None
    except (TypeError, ValueError):
        return None
    # 'nan' and 'inf' parse as floats, but JSONResponse refuses to render them,
    # so one bad stored value would take down GET /api/workers and with it the
    # input box the user needs to correct it.
    return value if value is not None and math.isfinite(value) else None


def _worker_rent_currency(config: dict[str, Any], worker: dict[str, Any]) -> str | None:
    """The currency this machine's rent is read in, or None when nothing has set it.

    The Fleet page stores the currency it showed next to the rent with the
    rent itself, so the rent keeps the unit the owner typed it in. A rent
    saved without one falls back to the tariff's currency (_rent_currency).
    """
    own = str(config.get(f"worker_{_worker_config_key(worker)}_rent_currency") or "").strip().upper()
    return own or _rent_currency(config)


def _worker_rent(config: dict[str, Any], worker: dict[str, Any]) -> float | None:
    """The monthly rent the owner typed for this machine, in _worker_rent_currency.

    None when it is empty, not a number, not finite or not above zero. Keyed on
    client_id only, as the billing setting is: this key never had a row-id form.
    """
    raw = str(config.get(f"worker_{_worker_config_key(worker)}_rent") or "").strip()
    try:
        value = float(raw) if raw else None
    except ValueError:
        return None
    return value if value is not None and math.isfinite(value) and value > 0 else None


def _device_watts(config: dict[str, Any], slug: str) -> float | None:
    try:
        watts = float(config.get(f"power_device_{slug}_watts", ""))
    except (TypeError, ValueError):
        return None
    # Match the Fleet field's 1 W minimum, including values saved through the API.
    return watts if math.isfinite(watts) and watts >= 1 else None


async def _expected_earnings(
    slug: str, service: dict[str, Any], *, credited_days: int | None = None
) -> dict[str, Any] | None:
    """What the pool's reported hashrate should earn in 30 days, on average.

    An ESTIMATE from the network's difficulty and recent block rewards, before
    the pool's fee and luck. It is shown next to what the pool credited, never
    as money owed. Bitcoin pools only, and only when the pool's own answer
    carried a hashrate. None when there is nothing to estimate from; a network
    read that failed says so rather than estimating 0.

    The credited figure sums only the priced deltas inside the window, so a pool
    tracked for 3 days has 3 days of credit, and days around an unpriced reading
    have none. ``credited_days`` is the number of days those deltas cover (from
    ``get_earned_by_platform``), and ``credited_days_coin`` / ``_usd`` the
    estimate for as many days, so the two figures on the row always cover the
    same length of time.
    """
    reading = _pool_hashrate.get(slug)
    currency = str((service.get("payment") or {}).get("currency") or "").upper()
    if reading is None or currency != "BTC":
        return None
    hashrate, measured_at = reading
    out: dict[str, Any] = {"estimate": True, "currency": "BTC", "hashrate_hs": hashrate, "measured_at": measured_at}
    stats = await network_stats.bitcoin()
    if stats["state"] != network_stats.KNOWN:
        return out | {"state": stats["state"], "detail": stats.get("detail")}
    per_day = network_stats.expected_btc_per_day(hashrate, stats["difficulty"], stats["reward_btc_per_block"])

    def priced(coin: float) -> dict[str, Any]:
        usd = exchange_rates.to_usd(coin, "BTC")
        return {"coin": round(coin, 8), "usd": round(usd, 4) if usd is not None else None}

    month = priced(per_day * 30)
    out |= {
        "state": network_stats.KNOWN,
        "monthly_coin": month["coin"],
        "monthly_usd": month["usd"],
        "source": stats["source"],
        "credited_days": None,
    }
    if credited_days is not None and credited_days >= 1:
        period = priced(per_day * credited_days)
        out |= {
            "credited_days": credited_days,
            "credited_days_coin": period["coin"],
            "credited_days_usd": period["usd"],
        }
    return out


def _gross_basis(service: dict[str, Any]) -> str:
    return "accrued" if (service.get("collector") or {}).get("accrual") == "pool" else "earned"


def _break_even_local(usd_per_kwh: float | None, tariff_currency: str) -> dict[str, Any] | None:
    """A USD break-even tariff, expressed in the currency the user's tariff is in.

    It is a price per kWh to read against an electricity bill, so it belongs in
    the bill's currency. With no rate it stays in USD and says so: a USD value
    labelled USD is still true, a USD value labelled EUR would not be.
    """
    if usd_per_kwh is None:
        return None
    local = exchange_rates.from_usd(usd_per_kwh, tariff_currency)
    if local is None:
        return {"price_per_kwh": usd_per_kwh, "currency": "USD"}
    return {"price_per_kwh": round(local, 4), "currency": tariff_currency}


_HEAT_SUFFIXES = ("heat", "heat_cop", "heat_price", "heat_months")


def _heat_setting(config: dict[str, Any], prefix: str, tariff_currency: str) -> dict[str, Any] | None:
    """The parsed heat setting under ``prefix``, with a fuel price in USD.

    The fuel price is typed in the tariff's currency and every figure here is
    USD. With no rate there is no credit: converting it by guess would be the
    two-currency subtraction this endpoint already refuses for the tariff.
    """
    heat = machine_economics.parse_heat(config, prefix)
    if heat is None or heat["source"] != "fuel" or tariff_currency == "USD":
        return heat
    usd = exchange_rates.to_usd(heat["price"], tariff_currency)
    return None if usd is None else {**heat, "price": usd}


def _heating_share(heat: dict[str, Any] | None, today: Any) -> float:
    return machine_economics.heating_share(heat["months"], today) if heat else 0.0


def _add_heat_fields(row: dict[str, Any], config: dict[str, Any], prefix: str, tariff_currency: str) -> None:
    """The keys the Fleet heat form posts to, what is stored there, and the
    heating-months break-even in the tariff's currency."""
    row["heat_prefix"] = prefix
    settings = {suffix: str(config.get(f"{prefix}_{suffix}") or "").strip() for suffix in _HEAT_SUFFIXES}
    # Shown the way the credit reads them, so "Resistive" or "01,11" stored by
    # an import or a raw API call does not show the form as something else.
    settings["heat"] = settings["heat"].lower()
    months = machine_economics.parse_heat_months(settings["heat_months"])
    if months is not None:
        settings["heat_months"] = ",".join(str(month) for month in sorted(months))
    row["heat_settings"] = settings
    row["break_even_tariff_heating"] = _break_even_local(row.get("break_even_price_per_kwh_heating"), tariff_currency)


_HEAT_KEY = re.compile(r"^((?:worker_|power_device_).+)_heat(?:_months)?$")


def _refuse_heat_without_months(sanitized: dict[str, str], before: dict[str, Any]) -> None:
    """Saving a heat source with no months is refused, never filled in.

    Users are worldwide, and the southern hemisphere heats in June, so no
    month list is a safe default. A credit with none would be a guess. Judged
    on the merged config, so clearing the months of a saved source is refused
    too.
    """
    merged = {**before, **sanitized}
    for key in sanitized:
        match = _HEAT_KEY.match(key)
        if not match:
            continue
        prefix = match.group(1)
        source = str(merged.get(f"{prefix}_heat") or "").strip().lower()
        if source in ("", "none"):
            continue
        if machine_economics.parse_heat_months(merged.get(f"{prefix}_heat_months")) is None:
            raise HTTPException(status_code=400, detail=t("api.pick_months_you_heat"))


# ---------------------------------------------------------------------------
# API: User Preferences (onboarding state)
# ---------------------------------------------------------------------------


@app.get("/api/preferences")
async def api_get_preferences(request: Request) -> dict[str, Any]:
    user = _require_auth_api(request)
    prefs = await database.get_user_preferences(user["uid"])
    if not prefs:
        return {
            "setup_mode": "fresh",
            "selected_categories": "[]",
            "timezone": "UTC",
            "setup_completed": False,
            "theme": None,
            "language": None,
        }
    return prefs


THEMES = database.THEMES


class PreferencesUpdate(BaseModel):
    setup_mode: str | None = None
    selected_categories: str | None = None
    timezone: str | None = None
    setup_completed: bool | None = None
    theme: str | None = None
    # A locale from app/i18n, or "auto" to go back to the browser's language.
    language: str | None = None


@app.post("/api/preferences")
async def api_set_preferences(
    request: Request, body: PreferencesUpdate, user: dict[str, Any] = Depends(_require_auth_api)
) -> dict[str, str]:
    if body.setup_mode is not None and body.setup_mode not in ("fresh", "monitoring", "mixed"):
        raise HTTPException(status_code=400, detail=t("api.setup_mode_must_fresh_monitoring"))
    if body.theme is not None and body.theme not in THEMES:
        raise HTTPException(status_code=400, detail=t("api.theme_must_one", themes=", ".join(THEMES)))
    if body.language is not None and body.language != "auto" and body.language not in i18n.available():
        raise HTTPException(status_code=400, detail=t("api.language_must_auto_one", i18n=", ".join(i18n.available())))

    # API keys resolve to uid 0, which has no users row, so the save would fail
    # the foreign key and return a 500. Refuse it plainly, as the password route does.
    if user["uid"] == 0:
        raise HTTPException(status_code=400, detail=t("api.api_key_sessions_have_no"))
    # Only the fields that were sent are written (one upsert, no read first),
    # so a theme click racing the wizard's POST cannot undo either.
    await database.save_user_preferences(
        user["uid"],
        setup_mode=body.setup_mode,
        selected_categories=body.selected_categories,
        timezone=body.timezone,
        setup_completed=body.setup_completed,
        theme=body.theme,
        language=body.language,
    )
    # Saving the preference is a viewer-safe act; triggering a fleet-wide
    # collection is not. /api/collect gates the identical call behind
    # _require_writer, so this was the same side effect through a weaker door —
    # a viewer could hit every provider API on demand.
    #
    # The preference itself still saves for any authenticated user; only the
    # collection is gated, so a viewer completing setup is not blocked.
    if body.setup_completed and auth.require_role(user, "owner", "writer"):
        _spawn(_run_collection())
    return {"status": "saved"}


# ---------------------------------------------------------------------------
# API: Environment Info
# ---------------------------------------------------------------------------


# --- Self-update surface (issue #342) ------------------------------------
#
# The daily release check (app/update_check.py, CashPilot-w0ss) already knows
# the newest published release; these routes add what an operator can DO about
# it. `behind` from update_check.state() is deliberately series-based; the
# update button's semantic is different — it installs the newest PATCH of the
# series the compose file pins — so patch_available is computed separately.


@app.get("/api/update-info")
async def api_update_info(request: Request, worker_id: int | None = None) -> dict[str, Any]:
    """Everything the settings card needs: versions + what an update would do."""
    _require_owner(request)
    wid = await _resolve_worker_id(worker_id)
    await _refuse_desktop_update(wid)
    info = await _proxy_to_worker(wid, "GET", "/api/update/info")
    worker = await database.get_worker(wid) or {}
    info["upgrade_mode"] = _worker_upgrade_mode(await database.get_config() or {}, worker)
    info["client_id"] = _upgrade_mode_id(worker)
    # The card describes the WORKER: its own heartbeat says which image it runs.
    # The dashboard's version is the wrong answer whenever the two differ, which
    # is exactly when an update matters. A worker that never said stays "dev".
    reported = placement.system_info(worker).get("version")
    current = reported.strip() if isinstance(reported, str) and reported.strip() else version.UNKNOWN
    # Only a clean release is compared: "1.35.²" has a readable series but no
    # patch, and judging it would claim "up to date" or "behind" with no basis.
    judged = current if version.release_tuple(current) is not None else version.UNKNOWN
    check = update_check.state(judged)
    latest = check.get("latest")
    same_series = version.series(latest) is not None and version.series(latest) == version.series(judged)
    info.update(
        {
            "current": current,
            "current_display": version.display(current),
            "latest": latest,
            "known": check.get("known", False),
            "behind": check.get("behind", False),
            # True only when the documented `compose pull` would actually land a
            # newer image on a series-pinned install.
            "patch_available": same_series and version.is_newer(latest, judged),
        }
    )
    return info


@app.post("/api/update")
async def api_update(request: Request, worker_id: int | None = None) -> dict[str, Any]:
    """Run the documented update on the selected worker's install.

    The worker refuses with instructions (409) when the install is not
    compose-managed; that detail passes through to the caller verbatim. The
    long timeout covers the helper-image pull on a slow line.
    """
    _require_owner(request)
    wid = await _resolve_worker_id(worker_id)
    await _refuse_desktop_update(wid)
    await _refuse_unmanaged_update(wid)
    return await _proxy_to_worker(wid, "POST", "/api/update/self", timeout=120)


async def _refuse_unmanaged_update(worker_id: int) -> None:
    """Ask a worker to update only when the owner set it to managed.

    The default is announce-only: CashPilot shows the release and leaves the
    update to the operator.
    """
    worker = await database.get_worker(worker_id) or {}
    if _worker_upgrade_mode(await database.get_config() or {}, worker) != "managed":
        raise HTTPException(status_code=409, detail=t("api.update_announce_only"))
    # The worker's own CASHPILOT_UPGRADE_MODE is checked by the worker, live.
    # The last heartbeat may predate a recreate that lifted it.


async def _worker_is_desktop(worker_id: int) -> bool:
    """Whether this worker row is a joined CashPilot Desktop."""
    worker = await database.get_worker(worker_id) or {}
    return placement.is_desktop(placement.system_info(worker))


async def _refuse_desktop_update(worker_id: int) -> None:
    """A joined Desktop takes deploys and stops, but it updates itself from its own app."""
    if await _worker_is_desktop(worker_id):
        raise HTTPException(
            status_code=409,
            detail=t("api.cashpilot_desktop_updates_itself_own"),
        )


@app.get("/api/env-info")
async def api_env_info(request: Request) -> list[dict[str, Any]]:
    _require_owner(request)
    # (key, label, secret, read_only, default, description)
    env_defs = [
        ("CASHPILOT_API_KEY", "Fleet API Key", True, False, "", "Bearer token for worker-to-UI authentication"),
        # The two dashboard API keys (auth.get_current_user): presence only,
        # and read-only, since a stored value would never be read.
        (
            "CASHPILOT_ADMIN_API_KEY",
            t("api.env.admin_key"),
            True,
            True,
            "",
            t("api.env.admin_key_desc"),
        ),
        (
            "CASHPILOT_READONLY_API_KEY",
            t("api.env.readonly_key"),
            True,
            True,
            "",
            t("api.env.readonly_key_desc"),
        ),
        (
            "CASHPILOT_SECRET_KEY",
            "Session Secret Key",
            True,
            False,
            "changeme-generate-a-random-secret",
            "Secret for JWT session tokens — change from default for security",
        ),
        (
            "CASHPILOT_HOSTNAME_PREFIX",
            "Hostname Prefix",
            False,
            False,
            "cashpilot",
            "Containers named {prefix}-{service}",
        ),
        (
            "CASHPILOT_COLLECT_INTERVAL",
            "Collect Interval (min)",
            False,
            False,
            "60",
            "Minutes between automatic earnings collection",
        ),
        ("CASHPILOT_DATA_DIR", "Data Directory", False, True, "/data", "Directory containing the SQLite database"),
        ("TZ", "System Timezone", False, False, "", "Container timezone in IANA format (e.g. Europe/Madrid)"),
    ]
    result = []
    for key, label, secret, read_only, default, desc in env_defs:
        # The fleet key goes through the one reader every other path uses, so a
        # key of spaces reads as unset here too.
        raw = fleet_key.env_key() if key == "CASHPILOT_API_KEY" else os.getenv(key, "")
        entry: dict[str, Any] = {
            "key": key,
            "label": label,
            "secret": secret,
            "read_only": read_only,
            "description": desc,
            "set_via_env": bool(raw),
        }
        if key == "CASHPILOT_SECRET_KEY":
            # Auth always resolves a key at runtime (env, persisted, or generated),
            # so it is effectively always set; never expose its value and treat as
            # read-only in the UI.
            entry["is_set"] = True
            entry["read_only"] = True
        elif secret:
            # Drop the value for secrets — only report presence.
            entry["is_set"] = bool(raw)
        else:
            entry["value"] = raw or default
        result.append(entry)
    return result


# ---------------------------------------------------------------------------
# API: Collectors Metadata
# ---------------------------------------------------------------------------


@app.get("/api/collectors/meta")
async def api_collectors_meta(request: Request) -> list[dict[str, Any]]:
    _require_owner(request)
    from app.collectors import _COLLECTOR_ARGS, COLLECTOR_MAP

    # Single-sourced from database.SECRET_CONFIG_KEYS so this endpoint can never
    # disagree with the encryption-at-rest / masking logic about which config
    # keys are secret (a hand-maintained duplicate here previously missed
    # `remember_web` and `xsrf_token`, unmasking them).
    secret_args = database.SECRET_CONFIG_KEYS
    # Credential hints live in the service YAML (collector.credential_hint),
    # not here. They are per-service prose about where to find a token in a
    # provider's UI, which is exactly the service-specific knowledge the
    # catalog exists to hold — 'never hardcode service-specific logic in
    # app/'. Kept in app/ they also drifted out of reach of anyone editing
    # the service they describe.
    meta = []
    saved: dict[str, str] | None = None
    deployed: set[str] = set()
    # Imported logins nobody has tried yet: the card says when collection starts.
    waiting = await database.import_waiting_slugs()
    for slug in sorted(COLLECTOR_MAP.keys()):
        args = _COLLECTOR_ARGS.get(slug, [])
        svc = catalog.get_service(slug)
        if svc and svc.get("status") in _UNDEPLOYABLE_STATUSES:
            # Hide new setups only. Dashboard and Fleet still need the fields
            # to repair a deployed collector after its login has been cleared.
            if saved is None:
                saved = await database.get_config() or {}
                # An "external" row is a login-only placeholder. A worker
                # can also report a real container without a deployment row.
                deployed = {d["slug"] for d in await database.get_deployments() if d.get("status") != "external"}
                deployed.update(c["slug"] for c in await _get_all_worker_containers())
            if slug not in deployed and not any(saved.get(f"{slug}_{arg.lstrip('?')}") for arg in args):
                continue
        name = svc.get("name", slug) if svc else slug
        fields = []
        for arg in args:
            optional = arg.startswith("?")
            arg_name = arg.lstrip("?")
            config_key = f"{slug}_{arg_name}"
            fields.append(
                {
                    "key": config_key,
                    "label": arg_name.replace("_", " ").title(),
                    "secret": arg_name in secret_args,
                    "required": not optional,
                }
            )
        # Payment currency for bonus offset labeling
        payment = (svc.get("payment", {}) if svc else {}) or {}
        pay_currency = payment.get("currency", "USD")

        entry: dict[str, Any] = {"slug": slug, "name": name, "fields": fields, "currency": pay_currency}
        hint = (svc.get("collector") or {}).get("credential_hint") if svc else None
        if hint:
            entry["hint"] = hint
        if slug in waiting:
            entry["waiting"] = True
        meta.append(entry)
    return meta


# ---------------------------------------------------------------------------
# API: Config
# ---------------------------------------------------------------------------


@app.get("/api/config")
async def api_get_config(request: Request) -> dict[str, Any]:
    _require_owner(request)
    # Masked read path: non-secret values plus a {secret_key: is_set} map under
    # "_secrets". Stored credentials never cross the wire in plaintext.
    return await database.get_config_masked()


class ExpectedTariff(BaseModel):
    price: str
    currency: str


class ConfigUpdate(BaseModel):
    data: dict[str, str]
    expected_tariff: ExpectedTariff | None = None


def _sanitize_credential(value: str) -> str:
    """Clean common copy-paste artifacts from credential values."""
    from urllib.parse import unquote

    v = value.strip()
    if v.startswith('"') and v.endswith('"'):
        v = v[1:-1]
    if v.startswith("'") and v.endswith("'"):
        v = v[1:-1]
    if "%3D" in v or "%3d" in v or "%2F" in v or "%2f" in v or "%2B" in v or "%2b" in v:
        v = unquote(v)
    return v


_CURRENCY_CODE = re.compile(r"[A-Z]{3}")


#: The currency symbols that name one currency only. "$" and "¥" name several,
#: so they are refused like any other text that is not a code.
_CURRENCY_SYMBOLS = {"€": "EUR", "£": "GBP"}


def _tariff_currency(value: Any) -> str:
    """The tariff currency as a code: a lone unambiguous symbol becomes its code.

    Read and written through this, so a tariff saved as "€" before the save
    refused symbols is still read as EUR.
    """
    typed = str(value or "").strip()
    return _CURRENCY_SYMBOLS.get(typed, typed.upper())


def _check_power_currency(data: dict[str, str]) -> None:
    """Save the tariff currency as a code the exchange rates can convert.

    "€" was saved as typed, and every cost then read as unknown, because the
    rates are looked up by code. Before the rates load, the code is checked
    against the list Frankfurter prices: a rate that is down is not a
    currency that does not exist, but "ABC" never had a rate.
    """
    if "power_currency" not in data:
        return
    code = _tariff_currency(data["power_currency"])
    if code and (not _CURRENCY_CODE.fullmatch(code) or not exchange_rates.is_supported_fiat(code)):
        raise HTTPException(
            status_code=400, detail=t("api.power_currency_invalid", value=str(data["power_currency"]).strip())
        )
    data["power_currency"] = code


def _pair_rent_currencies(data: dict[str, str]) -> None:
    """Keep each rent and the currency it was typed in together.

    The Fleet page sends ``worker_<id>_rent_currency`` with a rent: the unit
    its label showed. It must be a three-letter code. A cleared rent clears
    its currency, so a later rent never inherits a stale one.
    """
    for key in [k for k in data if k.startswith("worker_") and k.endswith("_rent_currency")]:
        code = data[key].strip().upper()
        if code and not _CURRENCY_CODE.fullmatch(code):
            raise HTTPException(status_code=400, detail=t("api.rent_currency_invalid"))
        data[key] = code
    for key in [k for k in data if k.startswith("worker_") and k.endswith("_rent")]:
        if not data[key].strip():
            data[f"{key}_currency"] = ""


#: Per-worker update mode (docs/research/fleet-upgrades-and-onboarding.md).
#: "announce" (the default) shows new releases and never asks the worker to
#: update; "managed" lets the owner run the in-app update on that worker.
UPGRADE_MODES = ("announce", "managed")


def _check_upgrade_modes(data: dict[str, str]) -> None:
    """Refuse a per-worker update mode that is neither announce nor managed."""
    for key in [k for k in data if k.startswith("worker_") and k.endswith("_upgrade_mode")]:
        mode = data[key].strip().lower()
        if mode not in UPGRADE_MODES:
            raise HTTPException(status_code=400, detail=t("api.upgrade_mode_invalid"))
        data[key] = mode


def _worker_upgrade_mode(config: dict[str, Any], worker: dict[str, Any]) -> str:
    """The worker's update mode: "managed" only when the owner chose it.

    Keyed by client_id only, like the unmetered setting: a numeric client_id can
    match another worker's row id, and a stray legacy key must never turn a
    worker to managed.
    """
    cid = _upgrade_mode_id(worker)
    if not cid:
        return "announce"
    value = str(config.get(f"worker_{cid}_upgrade_mode") or "").strip().lower()
    return "managed" if value == "managed" else "announce"


def _upgrade_mode_id(worker: dict[str, Any]) -> str:
    """The id the update mode is stored under: the client_id, never the row id.

    A row with no client_id has no mode of its own, so it stays announce and the
    card offers no switch: a row-id key could be another worker's client_id.
    """
    cid = worker.get("client_id")
    return cid if isinstance(cid, str) else ""


def _worker_upgrade_lock(info: dict[str, Any]) -> bool | None:
    """CASHPILOT_UPGRADE_MODE as the worker reported it; None when it did not say.

    Only an exact "upgrade_lock" entry in a features LIST and a boolean value
    count: a heartbeat is JSON from the worker, and a string features value
    would match by substring, a number would raise.
    """
    features = info.get("features")
    lock = info.get("upgrade_lock")
    if not isinstance(features, list) or "upgrade_lock" not in features or not isinstance(lock, bool):
        return None
    return lock


#: Set while the import route stores an earnings login through api_set_config,
#: so the login waits instead of being tracked (database.IMPORT_WAITING_PREFIX).
_importing_login: contextvars.ContextVar[bool] = contextvars.ContextVar("_importing_login", default=False)


@app.post("/api/config")
async def api_set_config(
    request: Request, body: ConfigUpdate, _auth: dict[str, Any] = Depends(_require_owner)
) -> dict[str, str | bool]:
    # Checked before the credential clean-up, which strips quotes: '"managed"' is
    # not a mode.
    _check_upgrade_modes(dict(body.data))
    sanitized = {k: _sanitize_credential(v) for k, v in body.data.items()}
    if ip_quality.CONFIG_KEY in sanitized:
        try:
            sanitized[ip_quality.CONFIG_KEY] = ip_quality.clean_mode(sanitized[ip_quality.CONFIG_KEY])
        except ValueError:
            raise HTTPException(status_code=400, detail=t("api.ipq.bad_mode")) from None
    before = await database.get_config() or {}
    _pair_rent_currencies(sanitized)
    _check_power_currency(sanitized)
    _check_upgrade_modes(sanitized)
    _refuse_heat_without_months(sanitized, before)
    clears_tariff = all(sanitized.get(key) == "" for key in database.TARIFF_PRICE_KEYS)
    expected = body.expected_tariff.model_dump() if body.expected_tariff is not None else None
    checks_tariff = expected is not None and (
        not sanitized or any(key in sanitized for key in database.TARIFF_CONFIG_KEYS)
    )
    response = {"status": "saved"}
    if clears_tariff or checks_tariff:
        wait_slugs, end_wait_slugs = _login_wait_changes(sanitized, before)
        if wait_slugs or end_wait_slugs:
            response = await database.set_tariff_config(sanitized, expected, wait=wait_slugs, end_wait=end_wait_slugs)
        else:
            response = await database.set_tariff_config(sanitized, expected)
        if response["status"] == "conflict":
            return {**response, "saved": False}
        if not sanitized:
            return response
    else:
        await _write_config(sanitized, before)
    # Settings posts every prefilled field on the page, so a removed service's
    # unchanged email would bring it back as "balance only". A value that
    # changed counts as the user adding it again, and so does any secret: the
    # page never prefills those, so one in the request was typed.

    # Auto-create "external" deployment records for manual-only services
    # whose collector credentials were just saved.  Without a deployment
    # row, _run_collection() will never instantiate the collector.
    from app.collectors import fully_configured_slugs

    # Completeness is judged against the MERGED config, not this request.
    #
    # set_config_bulk UPSERTS, so a credential set can legitimately arrive
    # across several requests — email now, password a moment later. Checking
    # only `sanitized` meant neither request ever saw a complete set, so both
    # values landed in the database and no deployment row was ever created:
    # credentials stored, collection still dead, and nothing to indicate why.
    #
    # Still scoped to the slugs this request touched, so saving one service's
    # credentials does not sweep the whole catalog.
    #
    # The completeness rule itself lives in collectors.fully_configured_slugs,
    # shared with the startup backfill so the two can never disagree about which
    # services are ready to collect.
    stored = await database.get_config() or {}
    removed = {k[len(database._REMOVED_PREFIX) :] for k in stored if k.startswith(database._REMOVED_PREFIX)}
    for slug in fully_configured_slugs(stored):
        if not any(k.startswith(f"{slug}_") for k in sanitized):
            continue
        # An imported login waits: _write_config stored it with its wait.
        if _importing_login.get():
            continue
        if slug in removed and not any(
            k.startswith(f"{slug}_") and v and (v != before.get(k) or database._is_secret_key(k))
            for k, v in sanitized.items()
        ):
            continue
        svc = catalog.get_service(slug)
        if not svc or svc.get("status") == "dead":
            continue
        # No has_image gate. Collection is driven by DEPLOYMENT ROWS
        # (make_collectors iterates deployments), so a service with no row is
        # never collected no matter how complete its credentials are. Skipping
        # image-backed services here meant that for 12 of the 15 collectors,
        # saving credentials did nothing at all — while Settings promised
        # "You don't need to deploy containers through CashPilot — just add
        # your credentials." The badge flipped to Configured and no earnings
        # ever arrived.
        #
        # Creating the row is safe for a user who later deploys through
        # CashPilot: api_deploy calls save_deployment with the real container
        # id and status, replacing this placeholder.
        existing = await database.get_deployment(slug)
        if not existing:
            await database.save_deployment(slug=slug, container_id="", status="external")
            logger.info("Tracking %s from stored credentials (no container deployed by CashPilotClub)", slug)

    if any(k == ip_quality.CONFIG_KEY or k in ip_quality.KEY_CONFIG.values() for k in sanitized):
        ip_quality.note_config(stored, is_save=True)
    await _recheck_claim_consent()
    return response


def _login_wait_changes(data: dict[str, str], before: dict[str, str]) -> tuple[set[str], set[str]]:
    """Return ``(wait, end_wait)`` slugs for earnings logins touched by ``data``."""
    from app.collectors import _COLLECTOR_ARGS, fully_configured_slugs

    logins = {slug for slug in _COLLECTOR_ARGS if any(k.startswith(f"{slug}_") for k in data)}
    if not logins:
        return set(), set()
    if _importing_login.get():
        return logins & fully_configured_slugs({**before, **data}), set()
    return set(), logins


async def _write_config(data: dict[str, str], before: dict[str, str]) -> None:
    """Store a config update; an earnings login goes in one write with its wait.

    A login an import stored waits, on the login itself, until the owner saves
    it here or deploys the service (database.IMPORT_WAITING_PREFIX). Tracked at
    once, it read on the dashboard as running outside the fleet and made its
    daily reward due while nothing ran. A Save in Settings ends the wait of the
    logins it sends, and only those: the card sends its own fields.
    """
    wait_slugs, end_wait_slugs = _login_wait_changes(data, before)
    if not wait_slugs and not end_wait_slugs:
        await database.set_config_bulk(data)
    elif wait_slugs:
        await database.set_earnings_login(data, wait=wait_slugs)
    else:
        await database.set_earnings_login(data, end_wait=end_wait_slugs)


async def _recheck_claim_consent() -> None:
    """A login removed or changed to another account ends auto-claim consent now, not at the next tick.

    Best effort: the settings are already saved, and the tick and the claims
    panel check the same again (claims_router.items).
    """
    try:
        await claims_router.recheck_consent()
    except Exception as exc:  # noqa: BLE001 - never fail a settings save over it
        logger.warning("Daily rewards: could not recheck auto-claim consent: %s", type(exc).__name__)


@app.delete("/api/config/{slug}")
async def api_clear_service_config(request: Request, slug: str) -> dict[str, str]:
    """Remove all stored credentials (and signup bonus) for a service."""
    _require_owner(request)
    from app.collectors import _COLLECTOR_ARGS

    arg_keys = _COLLECTOR_ARGS.get(slug)
    if not arg_keys:
        raise HTTPException(status_code=404, detail=t("api.unknown_service_3"))

    global _collector_alerts
    # One clear at a time, and never while a collection reads its config
    # (_read_collection_config); async with lets go on an error or a cancel.
    async with _login_clear_lock:
        # First, before any delete: a collection that read the config before
        # this clear drops what it holds for this service instead of storing or
        # publishing it, including a result it checks while the delete runs.
        _login_clears[slug] += 1
        config_keys = [f"{slug}_{a.lstrip('?')}" for a in arg_keys]
        config_keys.append(f"{slug}_signup_bonus")
        # No login left to wait: one typed later is the owner's and is tracked.
        config_keys.append(database.import_waiting_key(slug))
        # Commit credential removal, placeholder removal, and stored alert
        # cleanup together so a partial failure leaves the login available to
        # retry; prune the in-memory bell only after the transaction commits.
        async with database.atomic():
            await database.delete_config_keys(config_keys)

            # Remove the row only if it is the placeholder we auto-created.
            #
            # Gated on status == "external", NOT on whether the service has an image.
            # Clearing credentials must never undeploy a container the user actually
            # deployed through CashPilot — that row has a real container id and a
            # status of its own, and removing it would orphan a running container from
            # the dashboard.
            existing = await database.get_deployment(slug)
            if existing and (existing.get("status") or "") == "external":
                await database.remove_deployment(slug)

            # What the collector said about the login just removed. Stored, a
            # restart would bring it back.
            await database.clear_alerts("collector", slug)
            await database.clear_alerts("notice", slug)

        # Left in the bell, it offered "Fix credential" for a login that no
        # longer exists until the next collection rebuilt the list.
        _collector_alerts = [
            a for a in _collector_alerts if not (a.get("platform") == slug and a.get("kind") in ("collector", "notice"))
        ]

    await _recheck_claim_consent()
    logger.info("Cleared credentials for %s", slug)
    return {"status": "cleared"}


# ---------------------------------------------------------------------------
# API: Users — change password (owner-reset + self-service).
#
# User list/role/delete routes live in app.routers.users. The password routes
# stay here to avoid the direct-import problem (no test imports them directly).
# ---------------------------------------------------------------------------


class PasswordChange(BaseModel):
    current_password: str
    new_password: str


class AdminPasswordSet(BaseModel):
    new_password: str


@app.post("/api/users/me/password")
async def api_change_own_password(
    request: Request, body: PasswordChange, user: dict[str, Any] = Depends(_require_auth_api)
) -> JSONResponse:
    """Change the authenticated user's own password (verifies current password)."""
    uid = user["uid"]
    if uid == 0:
        raise HTTPException(status_code=400, detail=t("api.api_key_sessions_cannot_change"))
    record = await database.get_user_by_id(uid)
    if not record:
        raise HTTPException(status_code=404, detail=t("api.user_not_found"))
    if not await auth.verify_password_async(body.current_password, record["password"]):
        raise HTTPException(status_code=403, detail=t("api.current_password_incorrect"))
    if len(body.new_password) < 10:
        raise HTTPException(status_code=400, detail=t("api.password_must_least_10_characters"))
    if body.new_password == body.current_password:
        raise HTTPException(status_code=400, detail=t("api.new_password_must_differ_current"))

    hashed = await auth.hash_password_async(body.new_password)
    await database.update_user_password(uid, hashed)
    changed = await database.get_user_by_id(uid)
    auth.set_user_pwd_epoch(uid, changed["password_changed_at"])
    # Re-mint the session cookie so the caller stays logged in after the epoch bump.
    # The name comes from the row, not the old cookie, so a rename shows up here.
    token = auth.create_session_token(uid, record["username"], user["r"])
    return auth.set_session_cookie(JSONResponse({"status": "password_changed"}), token, request)


@app.post("/api/users/{user_id}/password")
async def api_admin_set_password(
    request: Request, user_id: int, body: AdminPasswordSet, _auth: dict[str, Any] = Depends(_require_owner)
) -> dict[str, str]:
    """Owner resets another user's password (no current-password check, no re-mint)."""
    target = await database.get_user_by_id(user_id)
    if not target:
        raise HTTPException(status_code=404, detail=t("api.user_not_found"))
    uid = _auth.get("uid")
    admin_key = not isinstance(uid, int) or uid <= 0
    owner_refused = HTTPException(status_code=403, detail=t("api.sign_dashboard_set_owner_s"))
    if target.get("role") == "owner" and admin_key:
        # With an owner's new password the admin API key would become an owner
        # session, which reads the claimable device ids and passes the password
        # step-ups the key alone is refused (issue #740).
        raise owner_refused
    if len(body.new_password) < 10:
        raise HTTPException(status_code=400, detail=t("api.password_must_least_10_characters"))
    hashed = await auth.hash_password_async(body.new_password)
    # The check above ran before the bcrypt await; an owner may have promoted the
    # account since. The write itself refuses an owner row for the key (issue #762).
    if not await database.update_user_password(user_id, hashed, unless_owner=admin_key):
        if await database.get_user_by_id(user_id) is None:
            raise HTTPException(status_code=404, detail=t("api.user_not_found"))
        raise owner_refused
    changed = await database.get_user_by_id(user_id)
    auth.set_user_pwd_epoch(user_id, changed["password_changed_at"])
    return {"status": "password_set"}


# ---------------------------------------------------------------------------
# API: Fleet (Workers)
# ---------------------------------------------------------------------------


def _bearer_token(request: Request) -> str:
    """Extract the bearer token from an Authorization header (empty if absent)."""
    return bearer.token(request.headers.get("Authorization"))


WORKER_KEY_CONFIRM_WINDOW = timedelta(hours=24)


def _humanize_window() -> str:
    hours = WORKER_KEY_CONFIRM_WINDOW.total_seconds() / 3600
    return f"more than {hours:g} hours" if hours >= 1 else f"more than {WORKER_KEY_CONFIRM_WINDOW.total_seconds():g}s"


def enrollment_state(key_issued_at: str | None, confirmed: bool, now: datetime | None = None) -> str:
    """``"confirmed"``, ``"pending"`` (still inside the window) or ``"incomplete"``.

    Pure, so the heartbeat guard and the fleet page cannot disagree about which
    workers are still enrolling and which have stalled.

    An UNPARSEABLE or missing timestamp reads as ``"pending"``. That is the safe
    direction: reading unknown as expired would lock out a worker on the
    strength of a value nobody wrote.
    """
    if confirmed:
        return "confirmed"
    if not key_issued_at:
        return "pending"
    try:
        issued = datetime.fromisoformat(key_issued_at).replace(tzinfo=UTC)
    except (TypeError, ValueError):
        logger.warning(
            "Worker key issue time %r is unparseable; treating enrollment as still in progress", key_issued_at
        )
        return "pending"
    return "pending" if (now or datetime.now(UTC)) - issued <= WORKER_KEY_CONFIRM_WINDOW else "incomplete"


def is_worker_locked_out(worker: dict[str, Any], now: datetime | None = None) -> bool:
    """Whether this worker's shared key is actively refused past the confirm window.

    True when ``key_confirmed`` is 0 and ``key_issued_at`` is older than
    ``WORKER_KEY_CONFIRM_WINDOW`` — the exact condition
    ``_authenticate_worker_heartbeat`` refuses with 401.
    """
    return enrollment_state(worker.get("key_issued_at"), bool(worker.get("key_confirmed")), now=now) == "incomplete"


async def _enrollment_window_open(cid: str) -> bool:
    """Whether the shared key may still be honoured for this enrolled worker.

    A second read of the same row, rather than widening ``get_worker_key_state``.
    It is reached only on the rare branch — a worker that has a key, has never
    used it, and is presenting the shared key. Every steady-state heartbeat
    returns "ok" before this line, so this is not on the hot path.
    """
    return enrollment_state(await database.get_worker_key_issued_at(cid), confirmed=False) == "pending"


async def _authenticate_worker_heartbeat(request: Request, cid: str) -> str:
    """Authenticate a heartbeat and classify it. Returns one of:

    - ``"enroll"``  — worker has no key yet and presented the shared key: mint one.
    - ``"reissue"`` — worker has a key that is NOT yet confirmed and presented the
      shared key: it likely lost the enrollment response, so re-deliver the SAME
      key. Until confirmed, the shared key still works for this one worker — a
      window that closes on the worker's first own-key heartbeat OR after
      ``WORKER_KEY_CONFIRM_WINDOW`` from the key being minted, whichever comes
      first.

    That second bound is the whole point of this function. The window used to
    close only on confirmation, so a worker that CANNOT persist its key — a
    pre-1.0.0 image, a read-only /data, an ephemeral container — never closed it
    at all. The security cutover the per-worker keys exist for silently never
    completed: anyone holding CASHPILOT_API_KEY could impersonate that worker
    indefinitely, and the UI re-sent the key to them every 60 seconds while
    logging "not yet confirmed" once a minute forever.
    - ``"ok"``      — worker presented its own key: authenticated; confirm it so the
      shared key is refused from now on (the cutover finalizes).

    Raises 401 otherwise — notably, a confirmed worker presenting the shared key is
    rejected, which is what stops shared-key holders from impersonating a worker.
    """
    if not FLEET_API_KEY:
        raise HTTPException(
            status_code=503,
            detail=t("api.fleet_key_not_configured_set"),
        )
    token = _bearer_token(request)
    row_id, key, confirmed = await database.get_worker_auth_state(cid) if cid else (None, None, False)
    # The row this decision was made on. The heartbeat writes to it alone, so a
    # worker removed and enrolled again meanwhile keeps its own data and key.
    request.state.auth_row = row_id
    shared_ok = bool(token) and hmac.compare_digest(token.encode(), FLEET_API_KEY.encode())
    if key is None:
        if shared_ok:
            if cid and await database.worker_enrolled_by_token(cid):
                # Its stored key is gone (a new encryption key, a restore). The
                # shared key never belonged to it, so it cannot mint a new one.
                raise unauthorized(t("api.invalid_missing_per_worker_key"))
            return "enroll"
        raise unauthorized(t("api.invalid_api_key"))
    if token and hmac.compare_digest(token.encode(), key.encode()):
        return "ok"
    if not confirmed and shared_ok:
        if await database.worker_enrolled_by_token(cid):
            # A token enrolled it, so the shared key never belonged to it. A
            # reissue here would hand its key to anyone holding the shared key.
            raise unauthorized(t("api.invalid_missing_per_worker_key"))
        if await _enrollment_window_open(cid):
            # The key this decision was made on: the reply delivers it, never a
            # key read later, which could belong to a worker that replaced this one.
            request.state.reissue_key = key
            return "reissue"
        # Past the window. Refusing here is the cutover finally completing for a
        # worker that could never complete it itself. Said plainly, because the
        # operator's next question is why a worker that was working stopped.
        logger.warning(
            "Worker '%s' presented the SHARED key %s after enrolling and has never used its own key. "
            "The shared key is no longer accepted for it: a worker that cannot persist "
            "/data/.worker_key would otherwise keep the shared key valid for its identity forever. "
            "Upgrade that worker to 1.0.0+, give it a writable and PERSISTENT /data, then remove it "
            "in the fleet page so it can enroll again.",
            cid,
            _humanize_window(),
        )
        raise unauthorized(t("api.enrollment_never_completed_worker_shared"))
    raise unauthorized(t("api.invalid_missing_per_worker_key"))


def _is_malformed_heartbeat_entry(item: Any) -> bool:
    """Whether a heartbeat container/app row is malformed (distinct from intentionally ignored blank slugs)."""
    return not isinstance(item, dict) or (item.get("slug") is not None and not isinstance(item.get("slug"), str))


class WorkerHeartbeat(BaseModel):
    name: str
    url: str = ""
    client_id: str = ""
    containers: list[dict[str, Any]] = []
    apps: list[dict[str, Any]] = []
    system_info: dict[str, Any] = {}
    # One Activity window (app/activity.py), sent only by a worker the owner
    # switched on. Declared, or pydantic would drop it silently.
    activity: dict[str, Any] | None = None
    #: A phone still known by its old name (``client_id`` empty) sends its
    #: random install id here; see ``_phone_move_target``. An older server
    #: ignores it, so the phone keeps the old name there.
    new_client_id: str = ""

    @model_validator(mode="before")
    @classmethod
    def _mark_filtered_partial(cls, data: Any) -> Any:
        if not isinstance(data, dict):
            return data
        raw_containers = data.get("containers")
        raw_apps = data.get("apps")
        bad_containers = isinstance(raw_containers, list) and any(
            _is_malformed_heartbeat_entry(item) for item in raw_containers
        )
        bad_apps = isinstance(raw_apps, list) and any(_is_malformed_heartbeat_entry(item) for item in raw_apps)
        if not bad_containers and not bad_apps:
            return data
        raw_sys_info = data.get("system_info")
        if "system_info" in data and not isinstance(raw_sys_info, dict):
            return data
        sys_info = dict(raw_sys_info) if isinstance(raw_sys_info, dict) else {}
        if bad_containers:
            sys_info["containers_listed"] = False
        if bad_apps:
            sys_info["apps_listed"] = False
        return {**data, "system_info": sys_info}

    @field_validator("containers", "apps", mode="before")
    @classmethod
    def _sanitize_entries(cls, items: Any) -> Any:
        if not isinstance(items, list):
            return items
        return [
            item
            for item in items
            if isinstance(item, dict) and isinstance(item.get("slug"), str) and item["slug"].strip()
        ]


def _android_app_status(running: object) -> str:
    """How an Android app's three-valued ``running`` reads as a container status.

    ``None`` is UNKNOWN and must not become ``"stopped"``. The phone reports it
    when it cannot see -- notification-listener and usage access are what make
    detection possible at all, and without them every signal reads false. A
    worker on an older client that never sends null is unaffected.
    """
    if running is None:
        return "unknown"
    return "running" if running else "stopped"


async def _earnings_for_worker(body: WorkerHeartbeat, days: int = 30) -> dict[str, Any] | None:
    """What the platforms on THIS worker have earned, for the client to display.

    Returned in the heartbeat response rather than from a new endpoint, because
    the heartbeat is the ONE call a worker is already authenticated for. Every
    earnings route goes through ``_require_auth_api``, which needs a user
    session; a per-worker key cannot read any of them, and handing a phone an
    owner-level credential so it can show a number would be a bad trade.

    THE HONESTY CONSTRAINT, which shapes the whole payload:

    Earnings are collected per PLATFORM, from the provider's account. They are
    not, and cannot be, attributed to a device. If two machines both run Grass,
    the provider reports one balance and nothing can split it. So this never
    says "this device earned X" — it says "the platforms this device is running
    earned X on your account", and it flags each platform that is running on
    more than one worker so the client can say so too.

    Returns None when the figures cannot be produced at all. None means unknown;
    a caller must not render it as zero.
    """
    slugs = {
        str(entry.get("slug") or "").strip()
        for entry in (body.apps or []) + (body.containers or [])
        if str(entry.get("slug") or "").strip()
    }
    if not slugs:
        return None

    # A platform gets a 0.0 start as soon as it has a reading in the window, so
    # one reading alone, or readings that cannot be priced, would come back as
    # 0.0. Only a priced delta measures anything; the rest is unknown.
    measured: set[str] = set()
    try:
        earned = await database.get_earned_by_platform(days, measured=measured)
        workers = await database.list_workers()
    except Exception as exc:  # noqa: BLE001 - a heartbeat must never fail on this
        logger.warning("Could not attach earnings to the heartbeat response: %s", exc)
        return None

    # Which platforms run on more than one worker. Counted across the fleet, not
    # just this device, because that is what makes a per-device claim false.
    running_on: dict[str, int] = {}
    for worker in workers:
        _parse_worker_json(worker)
        seen: set[str] = set()
        for entry in (worker.get("apps") or []) + (worker.get("containers") or []):
            slug = str(entry.get("slug") or "").strip()
            if slug and slug not in seen:
                seen.add(slug)
                running_on[slug] = running_on.get(slug, 0) + 1

    platforms = []
    for slug in sorted(slugs):
        # A platform with no measurement is UNKNOWN, not zero. Absent from
        # `measured` means no priced delta in the window: nothing collected at
        # all (no collector, or no credentials), a single reading, or readings
        # with no rate.
        value = earned.get(slug) if slug in measured else None
        platforms.append(
            {
                "slug": slug,
                "usd": round(value, 4) if value is not None else None,
                "shared_with_other_workers": running_on.get(slug, 0) > 1,
            }
        )

    known = [p["usd"] for p in platforms if p["usd"] is not None]
    return {
        "window_days": max(1, int(days)),
        "currency": "USD",
        "platforms": platforms,
        # Only sums what is actually known. A total that silently treats unknown
        # as zero is the same lie in aggregate.
        "total_usd": round(sum(known), 4) if known else None,
        "platforms_without_readings": [p["slug"] for p in platforms if p["usd"] is None],
    }


#: The exact shape ``upsert_earnings`` writes and both delta readers ORDER BY.
#: A date in any other shape would sort into the wrong place in its own series,
#: so the readings either side of it difference against the wrong neighbour --
#: silently, and only for the client that sent it.
_ISO_DATE = re.compile(r"^\d{4}-\d{2}-\d{2}$")


class EarningsReading(BaseModel):
    """One historical balance reading from a paired client."""

    slug: str
    account_id: str | None = Field(default=None, pattern=earning_accounts.UUID4_PATTERN)

    @field_validator("account_id")
    @classmethod
    def _optional_uuid(cls, value: str | None) -> str:
        if value is None:
            raise ValueError("Omit account_id for a legacy reading")
        return value

    #: allow_inf_nan=False because JSON's `NaN` and `Infinity` -- which Python's
    #: parser accepts even though the spec does not -- are otherwise stored
    #: verbatim. One NaN balance poisons every delta taken from that series
    #: (NaN - x is NaN, and every comparison against it is False, so the clamp
    #: silently misbehaves), the account total becomes NaN, and serialising that
    #: back out emits a bare `NaN` that JSON.parse rejects. So a single bad
    #: reading from one client breaks the dashboard for everyone.
    balance: float = Field(allow_inf_nan=False)
    date: str
    currency: str = "USD"
    fx_rate_usd: float | None = Field(default=None, allow_inf_nan=False)

    @field_validator("date")
    @classmethod
    def _iso_date(cls, value: str) -> str:
        value = (value or "").strip()
        if not _ISO_DATE.match(value):
            raise ValueError(t("api.date_must_yyyy_mm_dd"))
        # Reject 2026-02-30 and friends: the pattern above only proves shape.
        try:
            day = datetime.strptime(value, "%Y-%m-%d").date()  # noqa: DTZ007 -- a calendar date
        except ValueError as exc:
            raise ValueError(t("api.date_must_real_calendar_date")) from exc
        if day > datetime.now(UTC).date():
            raise ValueError(t("api.date_cannot_future"))
        return value


class EarningsImport(BaseModel):
    """A client pushing the history it collected before it was paired.

    Deliberately carries NO source field. The source is taken from the
    AUTHENTICATED worker, never from the body -- otherwise any enrolled client
    could write into the 'server' series, or into another machine's, and
    overwrite readings it never took.
    """

    client_id: str
    #: Bounded so one authenticated client cannot hand the server an
    #: arbitrarily large body to parse and then write row by row. 2000 is
    #: comfortably above a real import -- the server keeps 400 days, and a
    #: client chunks anything larger -- while staying a body the process can
    #: hold. An unbounded list here is a denial of service that needs only one
    #: compromised worker.
    readings: list[EarningsReading] = Field(default_factory=list, max_length=2000)


@app.post("/api/workers/earnings-import")
async def api_worker_earnings_import(request: Request, body: EarningsImport) -> dict[str, Any]:
    """Accept a paired client's historical earnings under its own source.

    The raw upsert key is provider, authenticated source, source-local
    account and UTC day. Only owner-approved rules can combine streams
    when reading totals. Repeated uploads update the same daily snapshot.
    """
    cid = (body.client_id or "").strip()
    if not cid:
        raise HTTPException(status_code=400, detail=t("api.client_id_required"))

    state = await _authenticate_worker_heartbeat(request, cid)
    # Only a CONFIRMED worker may import. "enroll" and "reissue" both mean the
    # caller presented the SHARED key, which every worker holds -- accepting it
    # here would let anyone with that token write a history for any client_id
    # they cared to name. A heartbeat is idempotent status; this is durable
    # money data, so it gets the stricter bar.
    if state != "ok" or cid == "server":
        raise HTTPException(
            status_code=403,
            detail=(t("api.importing_earnings_requires_worker_s")),
        )

    known = {s["slug"] for s in catalog.get_services()}
    # DISTINCT slugs, not one entry per skipped reading. A client pushing 400
    # days of a platform this server does not know would otherwise get the same
    # name back 400 times -- a response that grows with the request, echoing
    # client-supplied strings, and tells the reader nothing the set does not.
    skipped: set[str] = set()
    rows: list[dict[str, Any]] = []
    for reading in body.readings:
        slug = (reading.slug or "").strip()
        # An unknown slug is dropped rather than stored: it would create a
        # platform the catalog cannot render, name or ever collect for again.
        if not slug or slug not in known:
            skipped.add(slug or "(blank)")
            continue
        rows.append(
            {
                "platform": slug,
                "balance": float(reading.balance),
                "currency": (reading.currency or "USD").upper(),
                "date": reading.date,
                "fx_rate_usd": reading.fx_rate_usd,
                "source": cid,
                **({"account_id": reading.account_id} if reading.account_id else {}),
            }
        )

    # ONE transaction for the whole batch. Writing row by row committed once per
    # reading, and every commit is an fsync that takes SQLite's write lock -- so
    # a thousand-reading import serialised a thousand disk syncs against this
    # server's own collector, and latency tracked sync cost rather than row
    # count. It also makes the import all-or-nothing: a failure part-way leaves
    # the client's history exactly as it was rather than half-applied, and the
    # import is idempotent so retrying costs a round trip. (CodeRabbit, PR #256.)
    written = await database.upsert_earnings_many(rows)

    logger.info(
        "Imported %d earnings reading(s) from worker '%s' (%d unknown platform(s) skipped)",
        written,
        cid,
        len(skipped),
    )
    return {"status": "ok", "imported": written, "skipped": sorted(skipped), "source": cid}


async def _uses_enroll_token(bearer: str, cid: str) -> bool:
    """Whether this heartbeat presents a one-time enrollment token (app/enrollment.py).

    Not when the bearer is the shared key or this worker's own key, whatever
    they look like: an operator may have chosen a shared key that starts with
    the token prefix, and those two keep their own path.
    """
    if not enrollment.looks_like_token(bearer):
        return False
    if FLEET_API_KEY and hmac.compare_digest(bearer.encode(), FLEET_API_KEY.encode()):
        return False
    own, _ = await database.get_worker_key_state(cid) if cid else (None, False)
    return not (own and hmac.compare_digest(bearer.encode(), own.encode()))


async def _claim_enroll_token(bearer: str, body: WorkerHeartbeat) -> tuple[str, int]:
    """The key and the worker row of a worker that presents a token, or 401.

    Only a client id of the shape a current worker makes is enrolled, never a
    name standing in for one: a token must not take over an existing identity.
    """
    cid = body.client_id
    refused = unauthorized(t("api.enroll_token_refused"))
    if not enrollment.client_id_ok(cid):
        raise refused
    claimed = await database.claim_enrollment_token(
        enrollment.token_hash(bearer),
        cid,
        body.name,
        secrets.token_urlsafe(32),
        int(WORKER_KEY_CONFIRM_WINDOW.total_seconds()),
    )
    if claimed is None:
        logger.warning("Worker '%s' presented an enrollment token that is not valid for it", cid)
        raise refused
    key, first, worker_id = claimed
    if first:
        logger.info("Worker '%s' enrolled with a one-time token: per-worker key issued (awaiting confirmation)", cid)
    else:
        logger.info("Worker '%s' re-issued its per-worker key with its token (not yet confirmed)", cid)
    return key, worker_id


def _phone_move_target(body: WorkerHeartbeat) -> str:
    """The install id a phone asks to move its worker to, or "".

    The Android app up to 1.1.0 named a phone "<maker> <model> (<first 8 of
    the Android ID>)", and that name is its client id here. Later versions make
    a random install id. A phone that paired before keeps sending the
    old name, with no ``client_id``, and sends the install id as
    ``new_client_id``. Only a phone, only with no ``client_id``, and only an id
    of the shape the app makes.
    """
    new = body.new_client_id
    if body.client_id or not new or new == body.name or not enrollment.client_id_ok(new):
        return ""
    return new if _is_phone(body.system_info) else ""


async def _phone_move_start(body: WorkerHeartbeat, cid: str) -> tuple[str, str]:
    """The id to look the report up under, and the install id to move it to ("" for none).

    When no worker has the old name, there is nothing to move: the phone moved
    already and lost the reply, or its worker was removed. It goes on under its
    install id, and never makes a second worker under the old name.
    """
    move_to = _phone_move_target(body)
    if move_to and await database.get_worker_id(cid) is None:
        return move_to, ""
    return cid, move_to


async def _phone_moved_meanwhile(exc: HTTPException, cid: str, move_to: str) -> tuple[str, str]:
    """After a refused report that asked to move: go on under the install id if another report moved it meanwhile.

    Two reports can overlap: the phone gave up on one and sent the next. When
    the first moves the worker after the second looked it up by its old name,
    the second finds no key under that name. Refusing it would make the phone
    drop its own key, and the shared key cannot win it back. Anything else is
    refused as before.
    """
    if exc.status_code != 401 or not await _phone_moved_meanwhile_ok(cid, move_to):
        raise exc
    return move_to, ""


async def _phone_moved_meanwhile_ok(cid: str, move_to: str) -> bool:
    """Whether the worker this report looked up as ``cid`` has moved to ``move_to`` since."""
    if not move_to:
        return False
    return await database.get_worker_id(cid) is None and await database.get_worker_id(move_to) is not None


#: Old client id -> install id, for each phone moved in this process. A push
#: spawned under the old id releases its floor under the new one on failure.
_moved_worker_ids: dict[str, str] = {}


def _rename_phone_in_memory(old: str, new: str) -> None:
    """Carry what this process holds about a worker under its old id over to the new one."""
    _moved_worker_ids[old] = new
    for held in (_worker_online_streak, _worker_last_offline_push, _docker_first_seen, _docker_bell):
        if old in held:
            held[new] = held.pop(old)
    for entry in _docker_bell.values():
        if entry.get("client_id") == old:
            entry["client_id"] = new
    for entry in _collector_alerts:
        if entry.get("kind") == "worker" and entry.get("client_id") == old:
            entry["client_id"] = new


async def _move_phone(row: int, old: str, new: str) -> str:
    """Move worker ``row`` from ``old`` to ``new``; the id the report goes on under.

    Called only once the worker's own key matched: the shared key, which every
    worker holds, cannot move a worker. The row, its key and its history stay;
    only the id changes. When the move cannot happen (a worker with the install
    id exists already), the phone stays under its old name and the reply says so.
    """
    try:
        if await database.move_worker_client_id(row, old, new):
            logger.info("Phone worker %s now reports under its install id", row)
            _rename_phone_in_memory(old, new)
            return new
    except Exception as exc:  # noqa: BLE001
        logger.warning("Could not move phone worker %s to its install id: %s", row, type(exc).__name__)
    return old


@app.post("/api/workers/heartbeat")
async def api_worker_heartbeat(request: Request, body: WorkerHeartbeat) -> dict[str, Any]:
    """Receive a heartbeat from a worker. Registers or updates the worker."""
    # Use client_id for identity; fall back to name for backward compat
    cid = body.client_id or body.name
    if not cid:
        raise HTTPException(status_code=400, detail=t("api.worker_name_client_id_required"))
    cid, move_to = await _phone_move_start(body, cid)
    token_key = None
    matched_row = None
    if await _uses_enroll_token(_bearer_token(request), cid):
        if not FLEET_API_KEY:
            # Every heartbeat after the claim needs it. Refused before the claim,
            # the token stays usable once the fleet key is back.
            raise HTTPException(status_code=503, detail=t("api.fleet_key_not_configured_set"))
        token_key, matched_row = await _claim_enroll_token(_bearer_token(request), body)
        state = "token"
    else:
        request.state.auth_row = None
        try:
            state = await _authenticate_worker_heartbeat(request, cid)
        except HTTPException as exc:
            cid, move_to = await _phone_moved_meanwhile(exc, cid, move_to)
            state = await _authenticate_worker_heartbeat(request, cid)
        if state == "enroll" and await _phone_moved_meanwhile_ok(cid, move_to):
            # Its old name is free only because the worker moved: never enrol a
            # second worker under it. The install id decides, as for any report.
            cid, move_to = move_to, ""
            state = await _authenticate_worker_heartbeat(request, cid)
        matched_row = request.state.auth_row
    if move_to and state == "ok" and matched_row is not None:
        cid = await _move_phone(matched_row, cid, move_to)
    if "miners" in body.system_info:
        body.system_info["miners"] = miner_read.sanitize_snapshot(body.system_info["miners"])
    # Pre-upsert state: upsert_worker unconditionally writes 'online', so the
    # offline -> online recovery is only observable here, before it runs.
    # Best-effort on purpose: this read failing must never reject a heartbeat
    # (the upsert below is the loud path if the DB is really broken); the cost
    # is one missed immediate alert-clear, which the 24h cooldown self-heals.
    previous = None
    try:
        previous = await database.get_worker_status_and_name(cid)
    except Exception as exc:  # noqa: BLE001
        logger.debug("Could not read pre-heartbeat worker state for %s: %s", cid, exc)
    worker_id = await database.upsert_worker(
        client_id=cid,
        name=body.name,
        url=body.url,
        containers=json.dumps(body.containers),
        apps=json.dumps(body.apps),
        system_info=json.dumps(body.system_info),
        # The row the claim or the key check matched. Only that row is updated:
        # a removed one is not brought back without its key, and a worker
        # enrolled under the same client id since keeps its own address. A
        # first contact creates its row and never takes over one made meanwhile.
        only_row=matched_row,
        only_new=state == "enroll" and matched_row is None,
    )
    if worker_id is None:
        if state == "token":
            raise unauthorized(t("api.enroll_token_refused"))
        raise unauthorized(t("api.invalid_missing_per_worker_key"))
    metrics.record_heartbeat(body.name)
    # The box's own line: look up its quality once per new address, in the
    # background. A phone is skipped: its carrier address moves with it.
    if isinstance(body.system_info, dict) and not _is_phone(body.system_info):
        _queue_ip_quality(body.system_info.get("egress_ip"))
    # Hourly CPU, memory and traffic per container for the dashboard's usage
    # graphs. Never allowed to reject a heartbeat: losing one sample costs a
    # minute of data.
    if not _is_phone(body.system_info) and body.containers:
        try:
            await database.record_usage(worker_id, body.containers)
        except Exception as exc:  # noqa: BLE001
            logger.warning("Could not record resource usage for worker %s: %s", worker_id, exc)
    # Traffic through each proxy, for its cap. Never allowed to reject a
    # heartbeat: a missed reading is one minute of uncounted traffic.
    proxied = (body.system_info or {}).get("proxied") if isinstance(body.system_info, dict) else None
    if isinstance(proxied, list) and proxied:
        try:
            await _account_proxy_traffic(worker_id, proxied)
        except Exception as exc:  # noqa: BLE001
            logger.warning("Could not count proxy traffic for worker %s: %s", worker_id, exc)
    # A copy removal this worker did not confirm in time: ask it again now that
    # it is reporting. Never allowed to reject a heartbeat.
    try:
        await _queue_copy_removals(worker_id)
    except Exception as exc:  # noqa: BLE001
        logger.warning("Could not resume copy removals for worker %s: %s", worker_id, exc)
    # The identity ledger: a running copy with no row (its write failed at
    # deploy) gets one now. Never allowed to reject a heartbeat. A box that
    # could not list every container retires nothing: a copy its list leaves
    # out would read as gone while it still runs. An older worker sends no
    # containers_listed and an empty list when its Docker list fails, so an
    # empty list without the flag is not proof either.
    try:
        info = body.system_info if isinstance(body.system_info, dict) else {}
        flag = info.get("containers_listed")
        complete = flag is True or (flag is None and bool(body.containers))
        # A box that could not read its proxied copies (None) lists no routed
        # service, whose copy 1 may still run: the list is not whole. Nor one
        # that could not read which of them are routed services.
        if _heartbeat_partial(info):
            complete = False
        features = info.get("features")
        deadline = isinstance(features, list) and "deploy_deadline" in features
        await _reconcile_running_identities(
            worker_id, _ledger_containers(body.containers, info), complete=complete, deadline=deadline
        )
        await _reconcile_proxied_identities(worker_id, info)
    except Exception as exc:  # noqa: BLE001
        logger.warning("Could not check the device ids of worker %s: %s", worker_id, type(exc).__name__)
    # Activity: the switch is read on every heartbeat, because the reply is
    # how the worker learns it. Never allowed to reject a heartbeat, and the
    # log line never carries the exception text, which could quote an address.
    # ``stored`` tells the worker it may drop the window; it is False only when
    # the write failed, so the worker sends the window again.
    activity_on: bool | None = None
    activity_stored: bool | None = None
    if not _is_phone(body.system_info):
        try:
            activity_on = activity_ui.enabled(await database.get_config() or {}, {"client_id": cid, "id": worker_id})
            if activity_on and body.activity is not None:
                activity_stored = False
                await _ingest_activity(worker_id, cid, body.name, body.activity)
                activity_stored = True
        except Exception as exc:  # noqa: BLE001
            logger.warning("Could not record activity for worker %s (%s)", worker_id, type(exc).__name__)
    if previous is not None and previous[0] == "offline":
        # Deliberately NO alert clearing here. This used to drop the stored
        # alert on the first heartbeat after offline — which re-armed the push
        # on every single beat, so a phone worker waking from Android Doze
        # every ~12 minutes produced an identical offline push per nap (seven
        # in 80 minutes, live). The stale-worker sweep now owns clearing, and
        # only after the worker stays online for _SUSTAINED_RECOVERY_SWEEPS
        # consecutive sweeps — a real recovery re-arms in ~4 minutes, a Doze
        # blip never does, and the 24h record cooldown keeps one push per
        # episode.
        logger.info("Worker '%s' is back online", previous[1])
    resp: dict[str, Any] = {"status": "ok", "worker_id": worker_id}
    if body.new_client_id:
        # Any report that asks gets an answer, even when the move is refused.
        # The id this report was stored under: the phone learns here that it
        # moved (its install id) or did not (its old name).
        resp["client_id"] = cid
    if state == "enroll":
        # First contact: mint this worker's own key and hand it back once. Stored
        # unconfirmed until the worker proves receipt by using it (see "ok").
        new_key = secrets.token_urlsafe(32)
        if not await database.set_worker_key(cid, new_key, row_id=worker_id):
            # Removed between the upsert and here: the key would belong to no row.
            raise unauthorized(t("api.invalid_missing_per_worker_key"))
        resp["worker_key"] = new_key
        logger.info("Worker '%s' enrolled — per-worker key issued (awaiting confirmation)", cid)
    elif state == "reissue":
        # The worker still holds the shared key, so it never received/persisted its
        # own key — re-deliver the same one so a dropped enrollment response can't
        # lock it out.
        existing = getattr(request.state, "reissue_key", None)
        if existing:
            resp["worker_key"] = existing
        logger.info("Worker '%s' re-issued its per-worker key (not yet confirmed)", cid)
    elif state == "token":
        # Its key, from the claim that created its row (or the same key again
        # while unconfirmed). Confirmed like any other on its first own-key heartbeat.
        resp["worker_key"] = token_key
    elif state == "ok":
        # The worker authenticated with its own key: finalize the cutover so the
        # shared key is refused from now on.
        await database.confirm_worker_key(cid, row_id=worker_id)

    # What the platforms on this worker have earned, so a client can show money
    # without needing a second, broader credential. Absent when it cannot be
    # produced -- the key is omitted rather than sent as an empty object, so a
    # client can tell "unknown" from "nothing earned" (CashPilot-android-35t).
    resp["earnings_account_ids"] = True
    earnings = await _earnings_for_worker(body)
    if earnings is not None:
        resp["earnings"] = earnings
    if activity_on is not None:
        resp["activity"] = {"enabled": activity_on}
        if activity_stored is not None:
            resp["activity"]["stored"] = activity_stored
    if not _is_phone(body.system_info):
        # None (could not read the fleet) goes out as null: the worker keeps its
        # list. A missing key means a UI from before this list.
        resp["fleet_exits"] = await _fleet_exits()
        # A joined Desktop reports its command URL only to a server that lists
        # desktop_commands. web 2.10.x lists nothing, yet took that URL as a command
        # target and deployed there without the owner's approval of a replacement
        # or the recovery phrase guard (CashPilot-Desktop upstream.TakesCommands).
        resp["features"] = ["desktop_commands"]
    return resp


#: Each box's last public IPv4 exit, by worker id. A failed lookup reports no
#: address for an hour or so, and the line is the same line all the same: its
#: drop must stay on the other boxes. A new address replaces the old one, and a
#: removed box takes its address with it.
_last_fleet_exit: dict[int, str] = {}


async def _fleet_exits() -> list[str] | None:
    """Every box's public IPv4 exit, so each worker's fence drops the owner's other lines too.

    A port forward on another of the owner's lines answers an earner's connect
    like any from the internet, so the fence (app/lan_fence.py) drops those
    addresses as it drops the box's own. Phones are left out: a phone on mobile
    data reports its carrier's address, which moves with it. None when the
    fleet cannot be read, so the worker keeps the list it has. Never raises.
    """
    try:
        workers = await database.list_workers()
    except Exception as exc:  # noqa: BLE001
        logger.warning("Could not read the fleet's exits: %s", type(exc).__name__)
        return None
    found = set()
    present = set()
    for w in workers:
        info = _safe_json(w.get("system_info") or "{}", {})
        if not isinstance(info, dict) or _is_phone(info):
            continue
        wid = w.get("id")
        present.add(wid)
        ip = egress.public_ip(info.get("egress_ip"))
        if ip and ipaddress.ip_address(ip).version == 4:
            _last_fleet_exit[wid] = ip
        elif wid in _last_fleet_exit:
            ip = _last_fleet_exit[wid]
        else:
            continue
        found.add(ip)
    for gone in set(_last_fleet_exit) - present:
        del _last_fleet_exit[gone]
    return sorted(found)


@i18n.owner_text
async def _ingest_activity(worker_id: int, cid: str, name: str, payload: dict[str, Any]) -> None:
    """Store one Activity window and raise its alerts. Raises on a database failure."""
    if len(json.dumps(payload, separators=(",", ":"))) > activity_ui.MAX_PAYLOAD_BYTES:
        logger.warning("Activity window from worker %s ignored: over the size limit", worker_id)
        return
    window = activity_ui.sanitise(payload, time.time())
    if window is None:
        logger.warning("Activity window from worker %s ignored: not a version this UI reads", worker_id)
        return
    activity_ui.LAST_STATUS[worker_id] = {
        "worker_status": window["worker_status"],
        "leftover_probes": window["leftover_probes"],
        "window_end": window["window_end"],
    }
    public = [d["ip"] for s in window["samples"] for d in s["out"] + s["in"] if d["class"] == "public"]
    geo = await asyncio.to_thread(ipgeo.lookup, public) if public else {}
    keys = (activity_ui.flag_key({"client_id": cid, "id": worker_id}), f"worker_{worker_id}_{activity_ui.FLAG_SUFFIX}")
    if not await database.record_activity(worker_id, window, geo, flag_keys=keys):
        # Nothing stored: the switch went off (or the box was removed) after the
        # heartbeat read it, or this window was stored already. Either way its
        # alerts are not raised again.
        return
    raised = False
    for f in activity_ui.alert_findings(window):
        subject = f"{cid}:{f['container']}" + (f":{f['detail']}" if f["detail"] else "")
        cooldown = activity_ui.MAIL_COOLDOWN_HOURS if f["kind"] == "activity_mail" else activity_ui.LAN_COOLDOWN_HOURS
        message = t("alert.activity.on", name=name, message=f["message"])
        if alert_id := await database.record_alert(f["kind"], subject, message, cooldown_hours=cooldown):
            raised = True
            title = (
                t("alert.title.activity_mail", name=f["container"])
                if f["kind"] == "activity_mail"
                else t("alert.title.activity_lan", name=f["container"])
            )
            _spawn(_push_alert(f["kind"], subject, title, message, alert_id))
    if raised:
        await _refresh_activity_bell()


async def _refresh_activity_bell() -> None:
    """Put the last day's Activity alerts in the bell, one per subject."""
    global _activity_bell, _collector_alerts
    try:
        stored = await database.list_alerts(limit=500)
    except Exception as exc:  # noqa: BLE001
        logger.warning("Could not read activity alerts: %s", type(exc).__name__)
        return
    cutoff = (datetime.now(UTC) - timedelta(days=1)).strftime("%Y-%m-%d %H:%M:%S")
    seen: set[str] = set()
    bell = []
    for a in stored:
        if not str(a.get("kind", "")).startswith("activity_") or str(a.get("created_at", "")) < cutoff:
            continue
        if a["subject"] in seen:
            continue
        seen.add(a["subject"])
        parts = a["subject"].split(":")
        bell.append(
            {"kind": a["kind"], "platform": parts[1] if len(parts) > 1 else a["subject"], "error": a["message"]}
        )
    _activity_bell = bell
    _collector_alerts = [a for a in _collector_alerts if not str(a.get("kind", "")).startswith("activity_")] + bell


@i18n.owner_text
async def _activity_spikes(workers: list[dict[str, Any]], now: float | None = None) -> None:
    """Bell-only alerts for an hour far above a container's usual one.

    Bytes come from usage_hourly (no second byte counter), connections from
    the Activity windows. Each needs SPIKE_MIN_HOURS of history; unknown hours
    are skipped, never read as zero.
    """
    now = time.time() if now is None else now
    last_hour = int(now // 3600) * 3600 - 3600
    since = last_hour - 7 * 86400
    opens = await database.get_activity_opens_hourly(since)
    for w in workers:
        cid = str(w.get("client_id") or w["id"])
        per: dict[tuple[str, str], dict[int, float | None]] = {}
        for r in await database.get_usage_hourly(since, w["id"]):
            per.setdefault((r["container"], "received"), {})[r["hour"]] = r["rx_bytes"]
            per.setdefault((r["container"], "sent"), {})[r["hour"]] = r["tx_bytes"]
        for r in opens:
            if r["worker_id"] == w["id"]:
                per.setdefault((r["container"], "opens"), {})[r["hour"]] = r["opens"]
        for (container, what), hours in per.items():
            latest = hours.get(last_hour)
            history = [v for h, v in hours.items() if h < last_hour]
            floor = activity_ui.SPIKE_OPENS_FLOOR if what == "opens" else activity_ui.SPIKE_BYTES_FLOOR
            if not activity_ui.spike(history, latest, floor):
                continue
            message = t(
                "alert.activity.spike",
                box=w.get("name") or cid,
                container=container,
                what=what,
                count=int(latest or 0),
                amount=activity_ui.human_bytes(latest or 0),
                ratio=activity_ui.SPIKE_RATIO,
            )
            await database.record_alert(
                "activity_spike",
                f"{cid}:{container}:{'opens' if what == 'opens' else 'bytes'}",
                message,
                cooldown_hours=activity_ui.SPIKE_COOLDOWN_HOURS,
            )


async def _run_activity_purge() -> None:
    """Purge raw addresses past a day and the rows of removed boxes. Never raises."""
    try:
        purged = await database.purge_activity_raw()
        if purged:
            logger.info("Activity: purged %d rows (raw addresses past a day, removed boxes)", purged)
    except Exception as exc:  # noqa: BLE001
        logger.warning("Activity purge failed: %s", type(exc).__name__)


async def _run_activity_hourly() -> None:
    """Purge raw addresses, check for spikes, refresh the network table when due."""
    await _run_activity_purge()
    try:
        config = await database.get_config() or {}
        opted = [
            w
            for w in await database.list_workers()
            if not _is_phone(_safe_json(w.get("system_info", "{}"), {})) and activity_ui.enabled(config, w)
        ]
    except Exception as exc:  # noqa: BLE001
        logger.warning("Activity check could not read the workers: %s", type(exc).__name__)
        return
    if opted:
        try:
            await _activity_spikes(opted)
        except Exception as exc:  # noqa: BLE001
            logger.warning("Activity spike check failed: %s", type(exc).__name__)
        if ipgeo.needs_refresh():
            try:
                rows = await asyncio.to_thread(ipgeo.download)
                logger.info("Activity: network table refreshed (%d ranges)", rows)
            except Exception as exc:  # noqa: BLE001
                logger.warning("Activity: network table download failed (%s)", type(exc).__name__)
    await _refresh_activity_bell()


async def _run_ip_checks_hourly() -> None:
    """Refresh the IP-check lists and the network table when due; purge old answers. Never raises."""
    try:
        config = await ip_quality.read_config()
    except Exception as exc:  # noqa: BLE001
        logger.warning("IP checks could not read the config: %s", type(exc).__name__)
        return
    if ip_quality.mode(config) != "off":

        def _refresh_lists_if_due() -> dict[str, Any]:
            due = ip_quality.lists_due()
            return ip_quality.refresh_lists(due) if due else {}

        def _refresh_ipgeo_if_due() -> int | None:
            return ipgeo.download() if ipgeo.needs_refresh() else None

        try:
            done = await asyncio.to_thread(_refresh_lists_if_due)
            if done:
                logger.info("IP checks: lists refreshed %s", done)
            rows = await asyncio.to_thread(_refresh_ipgeo_if_due)
            if rows is not None:
                logger.info("IP checks: network table refreshed (%d ranges)", rows)
        except Exception as exc:  # noqa: BLE001
            logger.warning("IP checks: refresh failed (%s)", type(exc).__name__)
    # Retention cleanup runs independently of mode (30-day deletion guarantee),
    # while keeping answers for egresses that are still active in the fleet.
    try:
        known = await ip_checks_router.known_egresses()
        await asyncio.to_thread(ip_quality.purge, None, list(known))
    except Exception as exc:  # noqa: BLE001
        logger.warning("IP checks: cache purge failed (%s)", type(exc).__name__)


@app.get("/api/workers")
async def api_list_workers(request: Request) -> list[dict[str, Any]]:
    """List all registered workers."""
    user = _require_auth_api(request)
    workers = await database.list_workers()
    placements_by_worker: dict[int, set[str]] = {}
    for row in await database.list_deployment_placements():
        if row.get("slug"):
            placements_by_worker.setdefault(row["worker_id"], set()).add(row["slug"])
    # A copy behind a proxy can be all that is left of a service on a box.
    for copy in await database.list_proxied_copies():
        placements_by_worker.setdefault(copy["worker_id"], set()).add(copy["slug"])
    ver = ip_quality.config_version()
    config = await database.get_config() or {}
    ui_version = version.current()
    for w in workers:
        _parse_worker_json(w)
        w["ui_version"] = ui_version
        # Android and Desktop ship on their OWN release tracks, so the UI version is the
        # wrong yardstick for them. A phone is compared with the newest CashPilot-android
        # release. Desktop has no cached latest release here, so it gets no reference.
        # Unknown reference -> no skew: version.skewed() returns False when either side
        # is unknown, so a GitHub outage never flags every phone or Desktop.
        si = w.get("system_info") or {}
        _public_worker_miners(si, show_pool_user=auth.require_role(user, "owner"))
        if _is_phone(si):
            reference = update_check.android_latest()
        elif placement.is_desktop(si):
            reference = None
        else:
            reference = ui_version
        w["reference_version"] = reference
        w["version_skew"] = version.skewed(reference, si.get("version"))
        # The newest release on this worker's own track, next to the skew
        # against the UI: a worker can match the UI and still be behind.
        if _is_phone(si):
            latest = update_check.android_latest()
        elif placement.is_desktop(si):
            latest = None
        else:
            latest = update_check.state().get("latest")
        w["latest_version"] = latest
        w["update_available"] = bool(latest) and version.is_newer(latest, si.get("version"))
        w["upgrade_mode"] = _worker_upgrade_mode(config, w)
        w["upgrade_lock"] = _worker_upgrade_lock(si)
        # The per-machine power settings the running-costs card needs, read the
        # SAME way api_fleet_economics reads them — client_id first, row id as
        # the fallback for values written before that changed. Returning them
        # here is what lets the fleet page show the current value in its input
        # rather than an empty box that silently overwrites what is stored.
        w["watts"] = _worker_watts(config, w)
        w["dedicated"] = _worker_flag(config, w, "dedicated")
        w["unmetered"] = not _worker_is_metered(config, w, si)
        w["rent"] = _worker_rent(config, w)
        w["rent_currency"] = _worker_rent_currency(config, w)
        # Whether this worker ever finished the per-worker-key cutover. Without
        # it the only trace was a UI log line once a minute, which nobody reads,
        # so a worker still authenticating with the SHARED key looked identical
        # to a fully enrolled one on the fleet page.
        w["enrollment"] = enrollment_state(w.get("key_issued_at"), bool(w.get("key_confirmed")))
        w["locked_out"] = w["enrollment"] == "incomplete"
        # Why this box gets no commands at all: its address is plain http to a
        # public host (worker_proxy.plain_http_refusal). None when it is fine.
        w["url_refused"] = plain_http_refusal(w["url"]) if w.get("url") else None
        w["deployed_slugs"] = sorted(placements_by_worker.get(w.get("id"), ()))
    # How good each box's own line is for earning (app/ip_quality.py). Never for
    # a phone: its carrier address moves with it. Reads only, never waits.
    lines: dict[str, set[str]] = {}
    for w in workers:
        si = w.get("system_info") or {}
        if not _is_phone(si) and (ip := egress.egress_of(w)):
            lines.setdefault(ip, set()).add(egress.network_type_of(w))
    found = await _ip_scores({ip: ip_quality.shared_hint(hints) for ip, hints in lines.items()}, config, config_ver=ver)
    for w in workers:
        ip = None if _is_phone(w.get("system_info") or {}) else egress.egress_of(w)
        w["egress_score"] = found.get(ip) if ip else None
    return workers


async def _ip_scores(
    items: dict[str, str | None],
    config: dict[str, Any] | None = None,
    *,
    refresh: bool = True,
    config_ver: int | None = None,
) -> dict[str, dict[str, Any]]:
    """ip_quality.scores, never raising: a broken list file must not break a page."""
    if not items:
        return {}
    try:
        return await ip_quality.scores(items, config, refresh=refresh, config_ver=config_ver)
    except Exception as exc:  # noqa: BLE001
        logger.warning("IP checks: could not score egresses (%s)", type(exc).__name__)
        return {}


def _fallback_ip_quality(
    ip: str | None,
    current_mode: str,
    *,
    fallback_network_type: str = egress.UNKNOWN,
) -> dict[str, Any]:
    """Fallback legacy ip_quality that respects the selected IP-check mode."""
    if current_mode == "off":
        return ip_quality.legacy(ip_quality.score(ip, local=None, answers=None, current_mode="off"))
    return egress.classify_egress_ip(
        ip,
        fallback_network_type=fallback_network_type,
        lookup=False,
        allow_remote=(current_mode == "online"),
    )


def _public_worker_miners(info: dict[str, Any], *, show_pool_user: bool) -> None:
    if "miners" in info:
        snapshot = miner_read.sanitize_snapshot(info["miners"])
        if snapshot and not show_pool_user:
            for device in snapshot["devices"]:
                device["pool_user"] = None
        info["miners"] = snapshot


def _parse_worker_json(w: dict[str, Any]) -> None:
    """Parse stored JSON columns and compute counts for a worker dict.

    Also drops the worker's encrypted fleet key, because ``list_workers`` is a
    ``SELECT *`` and every path that renders a worker to a client goes through
    here. The key is a credential: it is what a worker authenticates with, and
    it has no use in a dashboard. Encrypted at rest is not a reason to hand the
    ciphertext to every logged-in viewer — it makes the Fernet key the only
    thing standing between a read-only account and the whole fleet's
    credentials, when nothing needed to publish it at all.

    Stripped here rather than in ``list_workers`` on purpose: the stale-worker
    purge legitimately reads ``api_key_enc`` to tell an enrolled worker from one
    that never enrolled, and it does not go through this function.
    """
    w.pop("api_key_enc", None)
    w["containers"] = _safe_json(w.get("containers", "[]"))
    w["apps"] = _safe_json(w.get("apps", "[]"))
    w["system_info"] = _safe_json(w.get("system_info", "{}"), {})
    is_android = placement.is_android(w["system_info"])
    if is_android:
        w["container_count"] = len(w["apps"])
        w["running_count"] = sum(1 for a in w["apps"] if a.get("running"))
    else:
        w["container_count"] = len(w["containers"])
        w["running_count"] = sum(1 for c in w["containers"] if c.get("status") == "running")


@app.get("/api/workers/{worker_id}")
async def api_get_worker(request: Request, worker_id: int) -> dict[str, Any]:
    """Get details for a specific worker."""
    user = _require_auth_api(request)
    worker = await database.get_worker(worker_id)
    if not worker:
        raise HTTPException(status_code=404, detail=t("api.worker_not_found"))
    _parse_worker_json(worker)
    _public_worker_miners(worker.get("system_info") or {}, show_pool_user=auth.require_role(user, "owner"))
    worker["enrollment"] = enrollment_state(worker.get("key_issued_at"), bool(worker.get("key_confirmed")))
    worker["locked_out"] = worker["enrollment"] == "incomplete"
    return worker


@app.post("/api/workers/{worker_id}/isolation-check")
async def api_worker_isolation_check(request: Request, worker_id: int) -> dict[str, Any]:
    """What an earner on this worker's host can reach (issue #451).

    Owner only: the worker starts two short-lived probe containers on its
    host, one of them on host networking, to answer. POST, because it starts
    containers: the session cookie is SameSite=lax, which still rides a
    cross-site GET navigation.
    """
    _require_owner(request)
    # Two probes of up to 30 s each, plus starting and removing them.
    return await _proxy_to_worker(worker_id, "POST", "/api/isolation-check", timeout=120)


@app.post("/api/workers/{worker_id}/secure-vm/selftest")
async def api_worker_secure_vm_selftest(request: Request, worker_id: int) -> dict[str, Any]:
    """Ask a Secure VM's host to run its self-test (scripts/cashpilot-vm).

    Owner only. The worker leaves the request for the host's guard, which runs
    the probes within a minute; the result arrives with a later heartbeat in
    system_info.secure_vm.selftest.
    """
    _require_owner(request)
    return await _proxy_to_worker(worker_id, "POST", "/api/secure-vm/selftest", timeout=15)


@app.post("/api/workers/{worker_id}/gvisor-check")
async def api_worker_gvisor_check(request: Request, worker_id: int) -> dict[str, Any]:
    """Does gVisor really protect the earners on this worker's host? (app/gvisor_check.py)

    Owner only, and POST: the worker starts a short probe container per gVisor
    runtime an earner would get.
    """
    _require_owner(request)
    return await _proxy_to_worker(worker_id, "POST", "/api/layers/gvisor-check", timeout=180)


@app.post("/api/workers/{worker_id}/isolation")
async def api_worker_isolation(request: Request, worker_id: int) -> dict[str, Any]:
    """Turn LAN isolation on for an upgraded worker (app/lan_fence.py).

    Owner only, POST for the same reasons as the isolation check: the worker
    creates a network and writes a firewall table on its host. It answers with
    the earners still on Docker's default bridge; the fleet page redeploys them.
    There is no off switch here on purpose: CASHPILOT_ISOLATION=off on the
    worker is the one way out, so a click cannot take the fence down.
    """
    _require_owner(request)
    return await _proxy_to_worker(worker_id, "POST", "/api/isolation", json={"enable": True}, timeout=60)


class WorkerRetire(BaseModel):
    client_id: str


@app.post("/api/workers/retire")
async def api_worker_retire(request: Request, body: WorkerRetire) -> dict[str, str]:
    """A Linux Secure VM's worker asks to be forgotten, as ``cashpilot-vm remove`` deletes the VM.

    Only with the worker's own key: the shared key every worker holds would let
    anyone delete any worker. And only from a worker whose last heartbeat said
    it is a Secure VM (``system_info.secure_vm``), so no other worker can use
    this to drop itself out of the fleet page.
    """
    cid = (body.client_id or "").strip()
    if not cid:
        raise HTTPException(status_code=400, detail="client_id required")
    if await _authenticate_worker_heartbeat(request, cid) != "ok":
        raise HTTPException(status_code=403, detail="Retiring a worker requires its own key")
    worker_id = await database.get_worker_id(cid)
    worker = await database.get_worker(worker_id) if worker_id is not None else None
    if not worker:
        raise HTTPException(status_code=404, detail="Worker not found")
    try:
        info = json.loads(worker.get("system_info") or "{}")
    except (TypeError, ValueError):
        info = {}
    if not isinstance(info, dict) or not isinstance(info.get("secure_vm"), dict):
        raise HTTPException(status_code=403, detail="Only a Secure VM's worker can retire itself")
    await database.delete_worker(worker_id)
    logger.info("Secure VM worker '%s' retired itself (cashpilot-vm remove)", worker.get("name"))
    return {"status": "deleted"}


# --- Automatic app image updates (app/image_updates.py) ---------------------

#: One run at a time: the daily one and an owner's "Check now" never overlap.
_image_update_lock = asyncio.Lock()
#: Held over each read and save of the settings, so a run's last_run stamp and
#: an owner's save never overwrite each other. Never held during a check.
_image_update_settings_lock = asyncio.Lock()
_image_update_bell_lock = asyncio.Lock()
#: The definition each blocker judged, by (worker id, slug), for its deploy: the
#: catalog's, or a custom service's without its values (_custom_judged).
_image_update_checked: dict[tuple[int, str], dict[str, Any]] = {}
#: Set by an image update while it deploys: the worker's answer lands in it, so an
#: update the worker carried out is recorded even when the bookkeeping after it fails.
_image_update_answer: contextvars.ContextVar[dict[str, Any] | None] = contextvars.ContextVar(
    "image_update_answer", default=None
)
#: Outcomes of the last run whose bell rebuild failed, by worker id and slug:
#: the next rebuild still answers the rows they answer.
_image_update_unanswered: dict[int, dict[str, str]] = {}
#: Config key of the bell rows a later check answered: "<worker id>|<slug>" ->
#: the row id. It keeps a cleared row out of the bell after a restart too.
_IMAGE_UPDATE_CLEARED_KEY = "image_updates_cleared"
#: The row each bell entry last pushed, by "worker|slug", so a row is pushed once, not once a day.
_IMAGE_UPDATE_PUSHED_KEY = "image_updates_pushed"
#: The bell's entries, keyed "<worker id>|<slug>": a build that failed and was
#: undone, a deploy that failed, or a new build waiting for the owner.
_image_update_bell: dict[str, dict[str, Any]] = {}
_image_update_bell_loaded = False


async def _image_update_settings() -> dict[str, Any]:
    return image_updates.parse_settings(await database.get_config(image_updates.CONFIG_KEY))


async def _save_image_update_settings(settings: dict[str, Any]) -> None:
    await database.set_config(image_updates.CONFIG_KEY, json.dumps(settings, sort_keys=True))


def _image_update_targets(worker: dict[str, Any]) -> list[str] | None:
    """The services this worker's last heartbeat lists as CashPilot's own copies, or None when it cannot update."""
    info = placement.system_info(worker)
    if worker.get("status") != "online" or placement.is_desktop(info):
        return None
    features = info.get("features") if isinstance(info.get("features"), list) else []
    if image_updates.FEATURE not in features:
        return None
    slugs = {
        egress.container_slug(entry)
        for entry in _safe_json(worker.get("containers", "[]"), [])
        if isinstance(entry, dict) and entry.get("deployed_by") in constants.CASHPILOT_DEPLOYED
    }
    return sorted(s for s in slugs if s and not _is_dead_service(s))


async def _image_update_check(worker_id: int, slug: str) -> dict[str, Any]:
    # The check pulls the tag, which can take minutes on a slow line.
    try:
        answer = await _proxy_to_worker(worker_id, "POST", f"/api/containers/{slug}/image-check", timeout=960)
    except HTTPException as exc:
        # The worker's own reason, such as the registry refusing the pull, for the log.
        reason = exc.detail.get("message") if isinstance(exc.detail, dict) else exc.detail
        raise RuntimeError(f"the image check failed (HTTP {exc.status_code}): {reason}") from None
    return answer if isinstance(answer, dict) else {}


_CUSTOM_UNSAVED = "a saved setting of it was not deployed yet; redeploy it to apply it"


async def _custom_values_unsaved(
    slug: str, recorded: dict[str, Any], worker_id: int, revealed: dict[str, Any] | None = None
) -> bool:
    """Whether the saved definition of a custom service holds a value its deployment does not.

    A custom service's saved definition is the only source of a redeploy
    (_deploy), so a saved value not deployed yet would arrive with an update.
    ``revealed``: the definition to judge, when the caller deploys that one.
    """
    if revealed is None:
        revealed = await _custom_service(slug, reveal=True) or {}
    docker_conf = revealed.get("docker") or {}
    saved = {str(v["key"]): str(v.get("default") or "") for v in docker_conf.get("env") or []}
    deployed = {str(k): str(v or "") for k, v in (recorded.get("env") or {}).items()}
    if set(saved) != set(deployed):
        return True
    if any("{hostname}" in value for value in saved.values()):
        # Filled in as the blank redeploy fills it (_deploy), then compared: a
        # device that still has the old shared name keeps it, since a blank
        # redeploy never renames.
        name, renames = await _device_names(slug, docker_conf, DeployRequest(env={}), worker_id, recorded)
        saved = {key: value.replace("{hostname}", name) for key, value in saved.items()}
        saved.update({r["key"]: r["old"] for r in renames})
    return any(deployed[key] != value for key, value in saved.items())


async def _image_update_blocker(worker_id: int, slug: str, answer: dict[str, Any]) -> str:
    """Why the blank redeploy would not rebuild this service exactly as it runs, so it is not updated by itself."""
    is_custom = custom_services.is_custom_slug(slug)
    svc = await _custom_service(slug, reveal=False) if is_custom else catalog.get_service(slug)
    if not svc:
        return "it is no longer in the catalog"
    # The definition judged here is the one the update deploys (_image_update_deploy).
    _image_update_checked[(worker_id, slug)] = svc
    if svc.get("status") in _UNDEPLOYABLE_STATUSES:
        return "the catalog no longer deploys it"
    recorded = await database.get_deployment_spec(slug, worker_id=worker_id)
    if not recorded:
        return "this box has no deployment record of it, so a redeploy cannot rebuild it"
    if proxies.route_of(recorded) is not None:
        return "it runs through a proxy, and a copy behind a proxy is not updated by itself yet"
    if int(recorded.get("instances") or 1) > 1:
        # A redeploy rebuilds every recorded copy, one by one, even one that is
        # not running now, so a later copy that fails would leave two builds.
        return (
            f"it is deployed as {int(recorded['instances'])} copies here, and only a single copy is updated by itself"
        )
    if is_custom and await _custom_values_unsaved(slug, recorded, worker_id):
        return _CUSTOM_UNSAVED
    if is_custom and recorded.get("hostname"):
        # The blank redeploy sends no hostname, and a custom service's record is
        # not merged back into it, so the new container would lose this one.
        return "it was deployed with its own hostname, and a redeploy would not keep it"
    docker_conf = svc.get("docker") or {}
    custom_image = None if is_custom else (_custom_image(None, recorded) or None)
    asked = {"image": custom_image or docker_conf.get("image") or ""}
    if custom_image:
        asked["custom_image"] = custom_image
    wanted = (await _image_for_worker(worker_id, slug, asked))["image"]
    running = str(answer.get("ref") or "")
    if _docker_hub_short(running) != _docker_hub_short(str(wanted)):
        return f"it runs {running}, and a redeploy would run {wanted}"
    worker = await database.get_worker(worker_id) or {}
    arch_name = placement.system_info(worker).get("arch")
    entries = [
        entry
        for entry in _safe_json(worker.get("containers", "[]"), [])
        if isinstance(entry, dict) and egress.container_slug(entry) == slug and entry.get("container_id")
    ]
    # Judged on the report of the very containers the check found, and the
    # update replaces: the box sends a short ID, the check the full one.
    live = [str(c.get("container_id") or "") for c in answer.get("containers") or [] if isinstance(c, dict)]
    reported = []
    for full in live:
        match = next((e for e in entries if full and full.startswith(str(e["container_id"]))), None)
        if match is None:
            return "this box's last report does not describe the container that runs now; the next run checks it again"
        reported.append(match)
    for entry in reported:
        if not isinstance(entry.get("shape"), dict):
            return "this box did not report how it was created"
        # A custom service is judged against its saved definition: an edit is kept
        # until the owner redeploys (api_update_custom_service), so an update
        # must not be the deploy that brings in a new command or data path.
        found = drift.container_drift(svc, entry["shape"], recorded, custom_image=custom_image, worker_arch=arch_name)
        if found:
            return "it differs from what a redeploy builds (" + "; ".join(found) + ")"
        if is_custom:
            # A folder outside its data path (an image VOLUME) is an anonymous
            # volume: the new container gets an empty one, and the old one is
            # removed with the old container (orchestrator._remove_container).
            kept = drift._volume_targets(docker_conf.get("volumes")) | drift._volume_targets(recorded.get("volumes"))
            if loose := sorted(set(entry["shape"].get("mounts") or []) - kept):
                return (
                    f"it keeps data at {', '.join(loose)} outside its data path, "
                    "and a new container would start that folder empty"
                )
    return ""


def _custom_judged(svc: dict[str, Any]) -> dict[str, Any]:
    """What the blocker compares of a custom service, with or without its values: image, command, volumes, limits."""
    return {key: value for key, value in (svc.get("docker") or {}).items() if key != "env"}


async def _image_update_deploy(worker_id: int, slug: str, expected: dict[str, str], new_image: str) -> dict[str, Any]:
    """The dashboard's own blank redeploy, with the check period, as the Redeploy button runs it."""
    body = DeployRequest(env={}, replace_existing=True, expected_containers=expected)
    custom = custom_services.is_custom_slug(slug)
    if custom:
        # Held against a delete while it runs, as api_deploy holds it.
        if slug in _custom_deleting:
            raise image_updates.DeployRefused(f"{slug} is being deleted", rolled_back=False)
        _custom_deploying[slug] += 1
    # The definition the blocker compared, so a catalog reloaded since, or a
    # custom service saved since, cannot bring in a command it never looked at.
    judged = _image_update_checked.pop((worker_id, slug), None)
    snapshot = None if custom else judged
    answer: dict[str, Any] = {}
    token = _image_update_answer.set(answer)
    try:
        if custom:
            # Again here, on the one copy of the definition the deploy then sends:
            # a value saved since the blocker's look, or during this one, must
            # not arrive with the update.
            snapshot = await _custom_service(slug, reveal=True)
            if not snapshot:
                raise image_updates.DeployRefused("it is no longer saved", rolled_back=False)
            if judged is None or _custom_judged(snapshot) != _custom_judged(judged):
                raise image_updates.DeployRefused(
                    "it was saved again during its check; the next run checks it", rolled_back=False
                )
            recorded = await database.get_deployment_spec(slug, worker_id=worker_id) or {}
            if await _custom_values_unsaved(slug, recorded, worker_id, snapshot):
                raise image_updates.DeployRefused(_CUSTOM_UNSAVED, rolled_back=False)
        # The owner can change the choice while the check runs: the one saved
        # when the deploy starts decides. Nothing is awaited between the two.
        async with _image_update_settings_lock:
            mode = image_updates.effective_mode(await _image_update_settings(), worker_id, slug)
        if mode != image_updates.AUTO:
            raise image_updates.ModeChanged(mode)
        return await _deploy(
            slug,
            body,
            worker_id,
            settle_seconds=image_updates.SETTLE_SECONDS,
            expect_image=new_image,
            checked_svc=snapshot,
        )
    except Exception as exc:
        if isinstance(answer.get("result"), dict):
            # The worker replaced the container and said so; only the dashboard's
            # own records after it failed. The update happened, so it is recorded.
            logger.warning("Image update of %s on worker %s: its records failed after it: %s", slug, worker_id, exc)
            return answer["result"]
        if not isinstance(exc, HTTPException):
            raise
        detail = exc.detail
        message = str(detail.get("message") or detail) if isinstance(detail, dict) else str(detail)
        # It goes into the update history: an older worker sends a pull error unredacted.
        message = log_redaction.redact_urls(message)
        error = _worker_error(exc)
        raise image_updates.DeployRefused(
            message,
            # Held: the worker judged the new build bad.
            rolled_back=error in ("image_update_rolled_back", "image_update_restore_failed"),
            restore_failed=error in ("image_update_restore_failed", "image_update_restore_failed_unverified"),
            # Replaced and put back, but Docker never said how the build did.
            changed=error == "image_update_unverified",
        ) from None
    finally:
        _image_update_answer.reset(token)
        if custom:
            _custom_deploying[slug] -= 1
            if not _custom_deploying[slug]:
                del _custom_deploying[slug]


def _image_update_hooks() -> image_updates.Hooks:
    return image_updates.Hooks(
        check=_image_update_check,
        blocker=_image_update_blocker,
        deploy=_image_update_deploy,
        record=database.record_image_update,
        seen=database.image_update_seen,
        latest=database.newest_image_update,
        mode=_image_update_mode_now,
    )


async def _image_update_mode_now(worker_id: int, slug: str) -> str:
    async with _image_update_settings_lock:
        return image_updates.effective_mode(await _image_update_settings(), worker_id, slug)


def _image_update_alert_text(row: dict[str, Any], worker_name: str) -> str:
    detail = str(row.get("detail") or "").strip()
    if row["result"] == image_updates.RESTORE_FAILED:
        if not row.get("new_image"):
            # Nobody judged the new build (image_update_restore_failed_unverified).
            return (
                f"An update on {worker_name} left the old container stopped. Start it from the dashboard. {detail}"
            ).strip()
        return (
            f"A new build failed on {worker_name}, and the old container did not start again. "
            f"Start it from the dashboard. {detail}"
        ).strip()
    if row["result"] == image_updates.ROLLED_BACK:
        return f"On {worker_name}: {detail}" if detail else f"A new build failed on {worker_name} and was undone."
    if row["result"] == image_updates.FAILED:
        return f"The update on {worker_name} did not go through. {detail}".strip()
    if row["result"] == image_updates.SKIPPED:
        return f"A new build is out, but it was not installed on {worker_name}: {detail}."
    return f"A new build is out for {worker_name}. Redeploy it from the dashboard to install it."


@i18n.owner_text
async def _push_image_update(key: str, row_id: int, title: str, text: str, alert_id: int) -> None:
    """Push one image update alert, then mark its row pushed if the push stands.

    A push nothing took has its alert row deleted (_push_alert), and the row
    stays unmarked, so the next bell rebuild records and pushes it again. The
    bell is marked not loaded for that, so the next tick rebuilds it
    (_image_update_tick), as after a rebuild that failed.
    """
    global _image_update_bell_loaded
    if not await _push_alert("image_update", key, title, text, alert_id):
        # Under the lock: the rebuild that spawned this push sets the flag when it ends.
        async with _image_update_bell_lock:
            _image_update_bell_loaded = False
        return
    try:
        async with _image_update_bell_lock:
            try:
                pushed = json.loads(await database.get_config(_IMAGE_UPDATE_PUSHED_KEY) or "{}")
            except ValueError:
                pushed = {}
            if not isinstance(pushed, dict):
                pushed = {}
            pushed[key] = row_id
            await database.set_config(_IMAGE_UPDATE_PUSHED_KEY, json.dumps(pushed, sort_keys=True))
    except Exception as exc:  # noqa: BLE001 - the alert row still dedupes it for the cooldown
        logger.warning("Could not mark the image update alert for %s pushed: %s", key, exc)


@i18n.owner_text
async def _refresh_image_update_bell(outcomes: dict[int, dict[str, str]] | None = None) -> None:
    """Rebuild the bell's image update entries from the newest row of each service on each box. Never raises."""
    global _collector_alerts, _image_update_bell_loaded
    # One at a time: a rebuild after a settings save must not write the answered
    # rows back over the ones a run's rebuild just wrote.
    async with _image_update_bell_lock:
        # A run's outcomes wait here until a rebuild has used them, so a rebuild
        # that fails once does not lose the rows they answer. A newer run's win.
        for wid, done in (outcomes or {}).items():
            _image_update_unanswered.setdefault(wid, {}).update(done)
        outcomes = _image_update_unanswered
        try:
            # The newest row of each service, however old: a "needs you" row stays
            # in the bell when newer history of other apps is long.
            rows = await database.list_newest_image_updates()
            try:
                cleared = json.loads(await database.get_config(_IMAGE_UPDATE_CLEARED_KEY) or "{}")
            except ValueError:
                cleared = {}
            if not isinstance(cleared, dict):
                cleared = {}
            try:
                pushed = json.loads(await database.get_config(_IMAGE_UPDATE_PUSHED_KEY) or "{}")
            except ValueError:
                pushed = {}
            if not isinstance(pushed, dict):
                pushed = {}
            names = {w["id"]: str(w.get("name") or w["id"]) for w in await database.list_workers()}
            custom_names = {row["slug"]: row["definition"].get("name") for row in await database.list_custom_services()}
            settings = await _image_update_settings()
            newest: dict[tuple[int, str], dict[str, Any]] = {}
            for row in rows:
                newest.setdefault((row["worker_id"], row["slug"]), row)
            # A row stays pushed while it is the newest, even while Off hides it.
            pushed_now: dict[str, int] = {
                f"{wid}|{slug}": row["id"]
                for (wid, slug), row in newest.items()
                if pushed.get(f"{wid}|{slug}") == row["id"]
            }
            bell: dict[str, dict[str, Any]] = {}
            answered: dict[str, int] = {}
            for (wid, slug), row in newest.items():
                key = f"{wid}|{slug}"
                outcome = (outcomes or {}).get(wid, {}).get(slug)
                # A check that found the box up to date (or updated it) answers the older row,
                # and it stays answered across a restart. A check that sees the build
                # again (the tag went back and forth) opens it again.
                # A held build answers its own undo: the check saw the old build back.
                # A restore failure is held only once every copy runs again
                # (image_updates.update_service answers needs_owner before that).
                # Off is no answer: the Off filter below hides the entry while it lasts.
                if outcome in ("current", "updated", "pinned", "held") or (
                    cleared.get(key) == row["id"] and outcome not in ("available", "skipped")
                ):
                    answered[key] = row["id"]
                    continue
                if row["result"] == image_updates.UPDATED or wid not in names or _is_dead_service(slug):
                    continue
                # Off for it now: no notice, and the history stays.
                if image_updates.effective_mode(settings, wid, slug) == image_updates.OFF:
                    continue
                text = _image_update_alert_text(row, names[wid])
                name = custom_names.get(slug) or (catalog.get_service(slug) or {}).get("name") or slug
                entry = {"kind": "image_update", "platform": name, "error": text, "focus_target": key}
                if row["result"] in (image_updates.AVAILABLE, image_updates.SKIPPED):
                    entry["category"] = "notice"
                bell[key] = entry
                if row["result"] not in (*image_updates.HOLDS, image_updates.FAILED):
                    continue
                # Pushed once per row, not each time the alert cooldown runs out.
                # The row is marked pushed only once a push stands
                # (_push_image_update): one nothing took is pushed again.
                if pushed.get(key) != row["id"] and (
                    alert_id := await database.record_alert("image_update", key, text)
                ):
                    what = {
                        image_updates.ROLLED_BACK: "update undone",
                        image_updates.RESTORE_FAILED: "needs you, it did not start again",
                    }.get(row["result"], "update failed")
                    _spawn(_push_image_update(key, row["id"], f"{name}: {what}", text, alert_id))
            if answered != cleared:
                await database.set_config(_IMAGE_UPDATE_CLEARED_KEY, json.dumps(answered, sort_keys=True))
            if pushed_now != pushed:
                await database.set_config(_IMAGE_UPDATE_PUSHED_KEY, json.dumps(pushed_now, sort_keys=True))
            _image_update_bell.clear()
            _image_update_bell.update(bell)
            _image_update_bell_loaded = True
            _image_update_unanswered.clear()
            _collector_alerts = [a for a in _collector_alerts if a.get("kind") != "image_update"]
            _collector_alerts.extend(_image_update_bell.values())
        except Exception as exc:  # noqa: BLE001 - the bell must not break a run
            logger.warning("Could not rebuild the image update alerts: %s", exc)
            # The next tick tries the rebuild again, with the outcomes kept above.
            _image_update_bell_loaded = False


async def _run_image_updates(*, force: bool = False) -> dict[int, dict[str, str]]:
    """The daily run (or the owner's Check now): every box at once, one service at a time on each."""
    # Check now waits for a run in progress and then checks; a tick does not.
    if not force and _image_update_lock.locked():
        return {}
    async with _image_update_lock:
        # Rows a failed write left in memory are written on every tick, even with
        # every app Off, so a restart cannot lose a "needs you" row. One written
        # reaches the bell at once, not at the next daily run.
        if await image_updates.flush_all(_image_update_hooks()):
            await _refresh_image_update_bell()
        # The owner's day and hour, as the docs say, not the server's.
        now = (await _obligations_now()).replace(tzinfo=None)
        async with _image_update_settings_lock:
            settings = await _image_update_settings()
            if not force and not (image_updates.anything_on(settings) and image_updates.due(settings, now)):
                return {}
        targets = [
            (int(w["id"]), slugs)
            for w in await database.list_workers()
            if (slugs := _image_update_targets(w)) is not None
        ]
        logger.info("Image update run on %d worker(s)", len(targets))
        hooks = _image_update_hooks()
        done = await asyncio.gather(*(image_updates.run_worker(hooks, settings, wid, slugs) for wid, slugs in targets))
        outcomes = {wid: result for (wid, _), result in zip(targets, done, strict=True)}
        # The day counts once its run is done, so a run that broke off is run
        # again on the next tick. Check now does not count as the day's run.
        try:
            if not force:
                async with _image_update_settings_lock:
                    current = await _image_update_settings()
                    current["last_run"] = now.date().isoformat()
                    await _save_image_update_settings(current)
        finally:
            # The run's answers reach the bell even when the day's stamp could not
            # be saved; the day then stays due.
            await _refresh_image_update_bell(outcomes)
        return outcomes


async def _image_update_tick() -> None:
    """Every few minutes: start the daily run once its hour has come. Never raises."""
    try:
        # Under the run's lock: a run in progress rebuilds the bell when it ends,
        # and this older read must not overwrite it.
        if not _image_update_bell_loaded and not _image_update_lock.locked():
            async with _image_update_lock:
                if not _image_update_bell_loaded:
                    await _refresh_image_update_bell()
        await _run_image_updates()
    except Exception as exc:  # noqa: BLE001 - a failed tick waits for the next one
        logger.warning("Image update run failed: %s", exc)


class ImageUpdateSettingsBody(BaseModel):
    mode: Literal["off", "notify", "auto"]
    hour: int = Field(ge=0, le=23)
    # None (or a missing key) follows the fleet's choice.
    workers: dict[str, Literal["off", "notify", "auto"] | None] = {}
    services: dict[str, Literal["off", "notify", "auto"] | None] = {}


@app.get("/api/image-updates")
async def api_image_updates(response: Response, _auth: dict[str, Any] = Depends(_require_owner)) -> dict[str, Any]:
    """The update settings, the boxes and services they apply to, and what the updates did. Owner only."""
    # Owner data: the browser keeps no copy after a logout or a role change.
    response.headers["Cache-Control"] = "no-store"
    settings = await _image_update_settings()
    workers = []
    services: dict[str, str] = {}
    custom_names = {row["slug"]: row["definition"].get("name") for row in await database.list_custom_services()}

    def name_of(slug: str) -> str:
        return custom_names.get(slug) or (catalog.get_service(slug) or {}).get("name") or slug

    for w in await database.list_workers():
        info = placement.system_info(w)
        targets = _image_update_targets({**w, "status": "online"})
        workers.append(
            {
                "id": w["id"],
                "name": w.get("name") or str(w["id"]),
                "online": w.get("status") == "online",
                "desktop": placement.is_desktop(info),
                "supported": targets is not None,
                # A current worker drops the feature while it cannot reach Docker:
                # that box needs Docker back, not a newer worker.
                "docker": info.get("docker_available") is not False,
            }
        )
        for slug in targets or []:
            services[slug] = name_of(slug)
    names = {w["id"]: w["name"] for w in workers}
    history = [
        {
            **{k: row[k] for k in ("created_at", "worker_id", "slug", "result", "old_digest", "new_digest", "detail")},
            "worker": names.get(row["worker_id"], str(row["worker_id"])),
            "service": name_of(row["slug"]),
        }
        for row in await database.list_image_updates(200)
    ]
    return {
        "settings": settings,
        "settle_seconds": image_updates.SETTLE_SECONDS,
        "workers": workers,
        "services": [{"slug": k, "name": v} for k, v in sorted(services.items(), key=lambda kv: kv[1].lower())],
        "history": history,
        "running": _image_update_lock.locked(),
    }


@app.put("/api/image-updates")
async def api_set_image_updates(
    body: ImageUpdateSettingsBody, _auth: dict[str, Any] = Depends(_require_owner)
) -> dict[str, Any]:
    """Save the fleet's choice, its hour and the per-box and per-service overrides. Owner only."""
    settings = {
        "mode": body.mode,
        "hour": body.hour,
        "workers": {k: v for k, v in body.workers.items() if v},
        "services": {k: v for k, v in body.services.items() if v},
    }
    async with _image_update_settings_lock:
        current = await _image_update_settings()
        if "last_run" in current:
            settings["last_run"] = current["last_run"]
        await _save_image_update_settings(settings)
    # A notice of a service now Off goes at once, not at the next run.
    await _refresh_image_update_bell()
    return {"settings": image_updates.parse_settings(settings)}


@app.post("/api/image-updates/run")
async def api_run_image_updates(_auth: dict[str, Any] = Depends(_require_owner)) -> dict[str, str]:
    """Check every box now, as the daily run does. Owner only; one run at a time."""
    if _image_update_lock.locked():
        raise HTTPException(status_code=409, detail="A check is already running.")
    _spawn(_run_image_updates(force=True))
    return {"status": "started"}


@app.delete("/api/workers/{worker_id}")
async def api_delete_worker(request: Request, worker_id: int) -> dict[str, str]:
    """Remove a registered worker."""
    _require_owner(request)
    worker = await database.get_worker(worker_id)
    if not worker:
        raise HTTPException(status_code=404, detail=t("api.worker_not_found"))
    await database.delete_worker(worker_id)
    return {"status": "deleted"}


async def _recordable_raw_spec(slug: str, worker_id: int, spec: dict[str, Any]) -> dict[str, Any]:
    """A raw deploy's spec without the wallet choice or the approval to replace this container.

    A worker that keeps a catalog seed_file wallet takes the phrase out of the
    env before the container sees it (app/wallet_seed.py), so the record drops
    it too. On an older worker the container still runs with it, and the record
    keeps it, as before, for the next redeploy there.
    """
    recorded = {k: v for k, v in spec.items() if k not in {"wallet_seed", "replace_existing", "expected_container"}}
    key = wallet_seed.seed_key(catalog.get_service(slug))
    env = recorded.get("env")
    if key and isinstance(env, dict) and key in env and wallet_seed.FEATURE in await _worker_features(worker_id):
        recorded["env"] = {k: v for k, v in env.items() if k != key}
    return recorded


class WorkerCommand(BaseModel):
    command: str  # deploy, stop, restart, start, remove
    slug: str = ""
    spec: dict[str, Any] = {}
    # As DeployRequest's: the owner's yes to a device id that runs on another box.
    allow_shared_identity: bool = False
    # As DeployRequest's: a device id on an image the caller chose needs it.
    step_up_password: str | None = None


@app.post("/api/workers/{worker_id}/command")
async def api_worker_command(request: Request, worker_id: int, body: WorkerCommand) -> dict[str, Any]:
    """Send a command to a worker by proxying to its REST API."""
    raw_svc = catalog.get_service(body.slug) if body.command == "deploy" else None
    raw_env = body.spec.get("env") if raw_svc and not body.allow_shared_identity else None
    # As /api/deploy's: held from the shared-id check until the row is written.
    async with _device_id_claim(body.slug, raw_svc or {}, raw_env if isinstance(raw_env, dict) else {}):
        return await _worker_command(request, worker_id, body)


async def _worker_command(request: Request, worker_id: int, body: WorkerCommand) -> dict[str, Any]:
    """api_worker_command, inside its device id claim."""
    # Deploy is owner-gated everywhere else (see /api/deploy/{slug}); a writer
    # must not be able to bypass that gate by sending command="deploy" here.
    if body.command == "deploy":
        _require_owner(request)
    else:
        _require_writer(request)

    if body.command not in ("deploy", "stop", "restart", "start", "remove"):
        raise HTTPException(status_code=400, detail=t("api.unknown_command", command=body.command))
    _validate_worker_slug(body.slug)

    if body.command == "deploy":
        # This is a THIRD deploy path. Without the same status gate, a broken or
        # dropped service could still be deployed here — and this route then runs the
        # full bookkeeping below, so it would look deployed while earning nothing.
        # An unknown slug is left alone: this raw route is not catalog-only.
        deploy_status = (catalog.get_service(body.slug) or {}).get("status")
        if deploy_status in _UNDEPLOYABLE_STATUSES:
            raise HTTPException(
                status_code=409 if deploy_status == "broken" else 410,
                detail=t("api.service_no_longer_available_deployment_3", slug=body.slug, deploy_status=deploy_status),
            )
        # An approval comes only from the password step-up of /api/deploy; one
        # pasted into a raw spec is dropped, so this route can never run another
        # image than the catalog's on a service with critical volumes.
        # The dashboard consumes the container approval before sending the Desktop spec.
        expected = body.spec.get("expected_container", "none")
        original_spec = {key: value for key, value in body.spec.items() if key != "expected_container"}
        body.spec.pop("approval", None)
        # The same for leaving a route, and a route this spec claims is not
        # one it deploys: this route runs on the worker's own IP only.
        body.spec.pop("route_approval", None)
        body.spec.pop("route", None)
        # Only the image updater sends a check period and an expected build: a raw
        # spec that carries them would run a held or rolled-back update by hand.
        if any(key in body.spec for key in ("settle_seconds", "expect_image")):
            raise HTTPException(
                status_code=400, detail="settle_seconds and expect_image are set by the image updater only."
            )
        # The same refusal /api/deploy gives a device id that runs on another box.
        raw_svc = catalog.get_service(body.slug)
        raw_env = body.spec.get("env")
        if raw_svc and isinstance(raw_env, dict) and not body.allow_shared_identity:
            await _refuse_shared_device_ids(body.slug, raw_svc, raw_env, worker_id)
        # As /api/deploy's: a per_device id sent to an image the caller chose,
        # other than the catalog's and this box's record's, needs the owner's
        # password. The worker has no rule for it to check.
        if raw_svc and isinstance(raw_env, dict):
            image = body.spec.get("image")
            image = image if isinstance(image, str) and image != (raw_svc.get("docker") or {}).get("image") else ""
            if image and any(str(raw_env.get(k) or "").strip() for k in _per_device_keys(raw_svc)):
                recorded = await database.get_deployment_spec(body.slug, worker_id=worker_id)
                if image != (recorded or {}).get("image"):
                    await _step_up_critical(request, body.slug, raw_svc, image, body.step_up_password, device_id=True)
        # As /api/deploy's: held before the worker can start it.
        copy = _copy_number(body.spec)
        held = await _reserve_pending_identities(body.slug, worker_id, copy if copy and copy > 0 else 1, raw_env)
        try:
            # The Desktop schema must also reject fields the Docker route strips.
            result = await _send_worker_deploy(
                worker_id, body.slug, body.spec, expected=expected, desktop_json=original_spec
            )
        except HTTPException as exc:
            await _audit_worker_refusal(request, exc, body.slug, worker_id)
            if not _outcome_unknown(exc):
                await _release_pending_identities(body.slug, worker_id, held)
            raise
    elif body.command in ("stop", "restart", "start"):
        command = body.command
        result = await _or_routed(
            worker_id,
            body.slug,
            1,
            # The canonical proxy: a Stop waits for a deploy and its check period.
            lambda: _proxy_worker_command(worker_id, command, body.slug),
            lambda pid: _routed_command(worker_id, body.slug, command, pid),
        )
    elif body.command == "remove":
        # This route's removal never sends delete_volumes, so the volumes stay.
        keep_wallet_seed = await _seed_to_keep(body.slug, worker_id, delete_volumes=False)
        # As in _svc_remove: before the worker removes the proxied copies.
        await _record_removed_proxied_copies(worker_id, body.slug)
        result = await _or_routed(
            worker_id,
            body.slug,
            1,
            lambda: _proxy_worker_command(worker_id, "remove", body.slug),
            lambda pid: _remove_routed(worker_id, body.slug),
        )
    else:
        raise HTTPException(status_code=400, detail=t("api.unknown_command", command=body.command))

    # The primary lifecycle routes (/api/deploy, /api/stop, ...) all run bookkeeping
    # after a successful proxy. Without it a deploy through this raw command route never
    # creates a deployments row — so the service earns $0 forever — and a remove leaks
    # the row. Mirror the canonical routes exactly, keyed on the command, on success only.
    slug = body.slug
    if body.command == "deploy":
        container_id = result.get("container_id", "remote")
        # The worker deploys the one copy the spec names, so a start of copy 2 says
        # nothing about a stopped copy 1.
        copy = _copy_number(body.spec) if isinstance(body.spec, dict) else 1
        # As /api/deploy: keep the ids the replaced container ran, read before
        # the save moves the record on. Bookkeeping: a failed read records nothing.
        try:
            recorded = await database.get_deployment_spec(slug, worker_id=worker_id)
            old_prior = await database.prior_deployment_spec(slug, worker_id) if recorded else None
        except Exception:  # noqa: BLE001
            logger.warning("Could not read the deploy record of %s on worker %s", slug, worker_id, exc_info=True)
            recorded = old_prior = None
        await _record_replaced_copy(
            slug,
            worker_id,
            recorded,
            old_prior,
            copy if copy and copy > 0 else 1,
            result,
            (catalog.get_service(slug) or {}).get("docker") or {},
        )
        # Record the spec this route actually deployed. It is supplied raw by the
        # caller rather than built from the catalog, so it is the only description
        # of this container that will ever exist.
        await database.save_deployment(
            slug=slug,
            container_id=container_id,
            spec=await _recordable_raw_spec(slug, worker_id, body.spec) if isinstance(body.spec, dict) else None,
            worker_id=worker_id,
        )
        _forget_checked_copies(worker_id, slug)
        # The device ids it now runs with go in the identity ledger as a deploy's
        # do, so a raw redeploy with a new id retires the old one (issue #740).
        try:
            env = body.spec.get("env") if isinstance(body.spec, dict) else None
            await database.record_identities(
                slug,
                worker_id,
                {str(copy if copy and copy > 0 else 1): env if isinstance(env, dict) else {}},
                scope="given",
            )
        except Exception:  # noqa: BLE001 - bookkeeping never fails a deploy that happened
            logger.exception("Could not record the device ids of %s on worker %s", slug, worker_id)
        # Answered, so the hold ends whether or not that row was written: the
        # deploy record holds the ids, and the heartbeats repair a missing row.
        await _release_pending_identities(slug, worker_id, held)
        await database.record_health_event(
            slug, "start", f"deployed to worker {worker_id}", worker_id=worker_id, instance=copy or 1
        )
        metrics.record_container_lifecycle("deploy", slug)
        _spawn(_run_collection())
    elif body.command == "stop":
        # The worker's plain container route acts on the first copy.
        await database.record_health_event(slug, "stop", worker_id=worker_id, instance=1)
        metrics.record_container_lifecycle("stop", slug)
    elif body.command == "restart":
        # The worker's plain container route acts on the first copy.
        await database.record_health_event(slug, "restart", worker_id=worker_id, instance=1)
        metrics.record_container_lifecycle("restart", slug)
    elif body.command == "start":
        # The worker's plain container route acts on the first copy.
        await database.record_health_event(slug, "start", worker_id=worker_id, instance=1)
        metrics.record_container_lifecycle("start", slug)
    elif body.command == "remove":
        if not (isinstance(result, dict) and result.get("status") == "removing"):
            # As in _svc_remove: a routed removal the worker has not confirmed
            # keeps the record until _finish_copy_removal drops it.
            await _record_removed_copies(slug, worker_id, result)
            await _forget_removed_deployment(slug, worker_id, keep_wallet_seed=keep_wallet_seed)
        # As in _svc_remove: the worker removed the proxied copies with the service.
        # The removal already happened; a failure here must not report it as failed.
        try:
            if isinstance(result, dict) and result.get("proxied_error"):
                logger.warning("Removed %s, but some proxied copies remain: %s", slug, result["proxied_error"])
            elif isinstance(result, dict) and result.get("status") == "removing":
                # A routed service whose copy the worker has not confirmed gone
                # (_remove_routed): its record stays, so each heartbeat asks again.
                pass
            else:
                await database.delete_proxied_copies_of(worker_id, slug)
        except Exception as exc:  # noqa: BLE001
            logger.warning("Removed %s, but could not drop its proxied copy records: %s", slug, exc)
        await database.record_health_event(slug, "remove", worker_id=worker_id)
        metrics.record_container_lifecycle("remove", slug)
    return result


@app.get("/api/fleet/summary")
async def api_fleet_summary(request: Request) -> dict[str, Any]:
    """Aggregate fleet stats across local + all workers."""
    _require_reader(request)

    workers = await database.list_workers()
    total_services = 0
    total_running = 0
    online_workers = 0

    # Containers on workers that are NOT online. They are still running and
    # still earning -- an unreachable worker is a reporting gap, not a stopped
    # one -- so the fleet page can say how much of the estate these cards leave
    # out instead of letting a reboot read as containers lost (CashPilot-wij).
    # Every such worker counts, also one whose last report listed nothing: a
    # worker that lost Docker reports no containers and then goes quiet, and
    # it is exactly the one whose services the page must not drop in silence.
    unreachable_containers = 0
    unreachable_workers = 0
    locked_out_containers = 0
    locked_out_workers = 0

    for w in workers:
        _parse_worker_json(w)
        locked_out = is_worker_locked_out(w)
        if w["status"] != "online":
            if locked_out:
                locked_out_workers += 1
                locked_out_containers += w["container_count"]
            else:
                unreachable_workers += 1
                unreachable_containers += w["container_count"]
            continue
        if locked_out:
            locked_out_workers += 1
        online_workers += 1
        total_services += w["container_count"]
        total_running += w["running_count"]

    return {
        "total_workers": len(workers),
        "online_workers": online_workers,
        "total_containers": total_services,
        "running_containers": total_running,
        "unreachable_containers": unreachable_containers,
        "unreachable_workers": unreachable_workers,
        "locked_out_containers": locked_out_containers,
        "locked_out_workers": locked_out_workers,
    }


@app.get("/api/fleet/api-key")
async def api_fleet_api_key(request: Request) -> dict[str, Any]:
    """Report whether a fleet API key is configured (owner only).

    Never returns the key value — use POST /api/fleet/api-key/reveal for that.
    """
    _require_owner(request)
    source = "env" if fleet_key.env_key() else ("file" if FLEET_API_KEY else "none")
    return {"is_set": bool(FLEET_API_KEY), "source": source}


@app.post("/api/fleet/api-key/reveal")
async def api_fleet_api_key_reveal(request: Request) -> dict[str, str]:
    """Reveal the configured fleet API key (owner only, audit-logged)."""
    user = _require_owner(request)
    # Fail closed, unlike _audit: the key has not left yet, so no audit row
    # means no key (a write that fails answers 500 and reveals nothing).
    await database.add_audit_event("fleet_key_reveal", "", "revealed", actor=user)
    logger.warning("Fleet key revealed by uid=%s", user.get("uid"))
    return {"api_key": FLEET_API_KEY or ""}


class EnrollmentTokenCreate(BaseModel):
    name: str
    ui_url: str
    address: str
    hostname: str = ""
    upgrade_mode: str = "announce"


def _enrollment_token_view(row: dict[str, Any]) -> dict[str, Any]:
    """A token row for the page: its state in one word, never its hash."""
    if row.get("revoked_at"):
        state = "revoked"
    elif row.get("used_at"):
        state = "used"
    else:
        try:
            expires = datetime.fromisoformat(str(row.get("expires_at"))).replace(tzinfo=UTC)
            state = "live" if expires > datetime.now(UTC) else "expired"
        except ValueError:
            state = "expired"
    return {
        "id": row["id"],
        "name": row["name"],
        "upgrade_mode": row["upgrade_mode"],
        "created_at": row["created_at"],
        "expires_at": row["expires_at"],
        "used_at": row["used_at"],
        "client_id": row["client_id"],
        "state": state,
    }


@app.post("/api/fleet/enrollment-tokens")
async def api_create_enrollment_token(request: Request, body: EnrollmentTokenCreate) -> dict[str, Any]:
    """Make a one-time token and the command that enrols a new server with it (owner only).

    The token is shown once, in this reply. Only its SHA-256 is stored, and the
    reply goes out only after an audit row records who made it.
    """
    user = _require_owner(request)
    if not FLEET_API_KEY:
        # Every heartbeat after the first needs it, so the token would be spent for nothing.
        raise HTTPException(status_code=503, detail=t("api.fleet_key_not_configured_set"))
    if body.upgrade_mode not in UPGRADE_MODES:
        raise HTTPException(status_code=400, detail=t("api.upgrade_mode_invalid"))
    try:
        name = enrollment.check_name(body.name)
        ui_url = enrollment.check_ui_url(body.ui_url)
        bind_ip = enrollment.check_bind_ip(body.address)
        worker_host = enrollment.check_worker_host(body.hostname, bind_ip)
    except enrollment.InvalidField as exc:
        messages = {
            "name": t("api.enroll_invalid_name"),
            "ui_url": t("api.enroll_invalid_ui_url"),
            "address": t("api.enroll_invalid_address"),
            "hostname": t("api.enroll_invalid_hostname"),
        }
        raise HTTPException(status_code=400, detail={"field": exc.field, "message": messages[exc.field]}) from None
    token = enrollment.new_token()
    uid = user.get("uid")
    row = await database.create_enrollment_token(
        enrollment.token_hash(token),
        name,
        body.upgrade_mode,
        uid if isinstance(uid, int) else None,
        int(enrollment.TOKEN_TTL.total_seconds()),
        enrollment.MAX_LIVE_TOKENS,
    )
    if row is None:
        raise HTTPException(status_code=409, detail=t("api.enroll_too_many_tokens", count=enrollment.MAX_LIVE_TOKENS))
    try:
        await database.add_audit_event("enroll_token_create", name, "created", actor=user, detail=f"token {row['id']}")
    except Exception:
        # Fail closed: no audit row, no token. Revoked before the error goes out.
        await database.revoke_enrollment_token(row["id"])
        raise
    command = enrollment.build_command(
        token=token,
        name=name,
        ui_url=ui_url,
        bind_ip=bind_ip,
        worker_host=worker_host,
        managed=body.upgrade_mode == "managed",
        ref=enrollment.compose_ref(),
    )
    return {**_enrollment_token_view(row), "token": token, "command": command}


@app.get("/api/fleet/enrollment-tokens")
async def api_list_enrollment_tokens(request: Request) -> list[dict[str, Any]]:
    """The newest enrollment tokens and what became of each (owner only). Never a token value."""
    _require_owner(request)
    return [_enrollment_token_view(row) for row in await database.list_enrollment_tokens()]


@app.get("/api/fleet/enrollment-tokens/{token_id}")
async def api_get_enrollment_token(request: Request, token_id: int, probe: bool = False) -> dict[str, Any]:
    """One token, with the enrolment state of the worker it enrolled (owner only).

    With ``probe``, a confirmed worker is also asked for its status, so the Add
    a box panel can say whether this dashboard reaches it: its heartbeats prove
    only the other direction.
    """
    _require_owner(request)
    row = await database.get_enrollment_token(token_id)
    if row is None:
        raise HTTPException(status_code=404, detail=t("api.enroll_token_not_found"))
    view = _enrollment_token_view(row)
    view["worker"] = None
    if row.get("client_id"):
        worker_id = await database.get_worker_id(row["client_id"])
        worker = await database.get_worker(worker_id) if worker_id is not None else None
        if worker:
            view["worker"] = {
                "id": worker["id"],
                "name": worker["name"],
                "status": worker["status"],
                "enrollment": enrollment_state(worker.get("key_issued_at"), bool(worker.get("key_confirmed"))),
            }
            if probe and view["worker"]["enrollment"] == "confirmed":
                try:
                    answer = await _proxy_to_worker(worker["id"], "GET", "/api/status", timeout=5)
                    # Every worker names its client id there. Another service, or
                    # another worker, at the reported address does not prove this one.
                    if not isinstance(answer, dict) or answer.get("client_id") != row["client_id"]:
                        raise ValueError("not this worker")
                    view["worker"]["reachable"] = True
                except HTTPException as exc:
                    view["worker"]["reachable"] = False
                    view["worker"]["url"] = worker.get("url") or ""
                    detail = exc.detail.get("message") if isinstance(exc.detail, dict) else exc.detail
                    view["worker"]["error"] = str(detail or exc.status_code)
                except ValueError:
                    # A 200 that is not JSON, or not this worker's answer.
                    view["worker"]["reachable"] = False
                    view["worker"]["url"] = worker.get("url") or ""
                    view["worker"]["error"] = t("api.worker_communication_failed")
    return view


@app.delete("/api/fleet/enrollment-tokens/{token_id}")
async def api_revoke_enrollment_token(request: Request, token_id: int) -> dict[str, str]:
    """Revoke a token nobody has used yet (owner only). A used token enrolled a worker: remove the worker instead."""
    user = _require_owner(request)
    row = await database.get_enrollment_token(token_id)
    if row is None:
        raise HTTPException(status_code=404, detail=t("api.enroll_token_not_found"))
    if not await database.revoke_enrollment_token(token_id):
        raise HTTPException(status_code=409, detail=t("api.enroll_token_not_revocable"))
    # The revoke is done: a failed audit write is logged, never reported as a failed revoke.
    await _audit("enroll_token_revoke", row["name"], "revoked", actor=user, detail=f"token {token_id}")
    return {"status": "revoked"}


@app.get("/api/audit")
async def api_audit(request: Request, limit: int = 100) -> list[dict[str, Any]]:
    """The newest owner-action audit rows (app/step_up.py), owner only."""
    _require_owner(request)
    return await database.get_audit_events(limit)


# ---------------------------------------------------------------------------
# Identity ledger (issue #740): the device names and ids CashPilot deployed with
# ---------------------------------------------------------------------------


def _require_owner_session(request: Request) -> dict[str, Any]:
    """A signed-in owner, never an API key.

    Device ids such as EarnApp's let whoever holds them claim the device, so
    they are read only in the dashboard: the admin API key (uid 0) may sit in a
    script or a dashboard tile, and the read-only key never gets here at all.
    """
    user = _require_owner(request)
    if not _signed_in_owner(user):
        raise HTTPException(status_code=403, detail=t("api.sign_dashboard_owner_see_device"))
    return user


def _signed_in_owner(user: dict[str, Any] | None) -> bool:
    """Whether ``user`` is an owner's dashboard session: the one caller that reads a full device id."""
    uid = (user or {}).get("uid")
    return auth.require_role(user, "owner") and isinstance(uid, int) and not isinstance(uid, bool) and uid > 0


async def _stamp_in_use(response: dict[str, Any], slug: str) -> None:
    """A deploy answer's ``in_use`` (Eligibility.state, read after the deploy),
    so the page swaps the signup for the account links in one step. Its device
    link keeps its url only when an account link of ``slug`` may show."""
    snapshot = await _eligibility()
    response["in_use"] = snapshot.state(slug)
    link = response.get("device_link")
    if isinstance(link, dict) and not snapshot.link_shown(slug):
        response["device_link"] = {**link, "url": ""}


def _device_link_for(user: dict[str, Any] | None, link: dict[str, Any]) -> dict[str, Any]:
    """A deploy answer's device_link: the id and the link that embeds it only for a signed-in owner."""
    if _signed_in_owner(user):
        return link
    return {**{k: v for k, v in link.items() if k != "url"}, "id": notify.mask_device_id(str(link.get("id") or ""))}


def _identity_view(row: dict[str, Any], names: dict[int, str], labels: dict[str, dict[str, str]]) -> dict[str, Any]:
    slug = row["slug"]
    svc = catalog.get_service(slug) or {}
    instance = str(row.get("instance") or "1")
    pending = database.pending_copy_number(instance)
    if instance.startswith("p"):
        copy = f"through proxy {instance[1:]}"
    elif pending is not None:
        copy = "deploy not confirmed" if pending == 1 else f"copy {pending}, deploy not confirmed"
    elif instance != "1":
        copy = f"copy {instance}"
    else:
        copy = ""
    if row.get("kind") == "node":
        label = "Node identity"
    elif row.get("kind") == "backup":
        label = "Backup file (SHA-256)"
    else:
        label = labels.get(slug, {}).get(row["name"], row["name"])
    return {
        "id": row["id"],
        "slug": slug,
        "service": svc.get("name") or slug,
        "worker_id": row["worker_id"],
        "worker": names.get(row["worker_id"], f"a removed worker (#{row['worker_id']})"),
        "copy": copy,
        "kind": row.get("kind") or "env",
        "key": row["name"],
        "label": label,
        "masked": notify.mask_device_id(row.get("value") or ""),
        "readable": bool(row.get("value")),
        "source": row.get("source") or "deploy",
        "status": row.get("status") or "active",
        # A deploy the worker never answered: the owner may forget its hold
        # once its deploy can no longer land (database.delete_identity).
        "pending": pending is not None,
        "forgettable": _identity_forgettable(row, pending is not None),
        "changeable": _identity_changeable(row, labels),
        "first_seen": row.get("first_seen"),
        "last_seen": row.get("last_seen"),
        "retired_at": row.get("retired_at"),
    }


def _identity_forgettable(row: dict[str, Any], pending: bool) -> bool:
    """Whether database.delete_identity would delete ``row``: what the Forget button reads."""
    if row.get("status") == "retired" or row.get("kind") in ("node", "manual"):
        return True
    if row.get("kind") == "backup" and row.get("source") != "pending":
        return True
    # A deploy's or a restore's hold the worker never answered: once it can no longer land.
    held = pending or row.get("kind") == "backup"
    return held and float(row.get("age") or 0) >= PENDING_IDENTITY_SECONDS


def _identity_changeable(row: dict[str, Any], labels: dict[str, dict[str, str]]) -> bool:
    """Whether the owner may change ``row``'s value on its box: what the Change button reads.

    Only an id a deploy set that the box's own copy runs now (not a proxied
    copy's or an extra copy's, which are made from it, nor an unconfirmed
    hold), for a field the catalog marks as an identifier of a catalog service
    it still deploys: _deploy refuses a broken, dead or dropped one, so its
    button could only fail. ``labels`` is _identity_context's: the catalog's
    identity keys per service.
    """
    slug = row.get("slug") or ""
    if (row.get("kind"), row.get("source"), row.get("status"), str(row.get("instance") or "")) != (
        "env",
        "deploy",
        "active",
        "1",
    ):
        return False
    if row.get("name") not in labels.get(slug, {}):
        return False
    return (catalog.get_service(slug) or {}).get("status") not in _UNDEPLOYABLE_STATUSES


async def _identity_context() -> tuple[dict[int, str], dict[str, dict[str, str]]]:
    names = {w["id"]: str(w.get("name") or f"worker {w['id']}") for w in await database.list_workers()}
    labels = {svc["slug"]: catalog.identity_keys(svc) for svc in catalog.get_services() if svc.get("slug")}
    return names, labels


@app.get("/api/identities")
async def api_identities(request: Request) -> list[dict[str, Any]]:
    """Every device name and id in the ledger, masked. Owner, signed in, only."""
    _require_owner_session(request)
    names, labels = await _identity_context()
    return [_identity_view(r, names, labels) for r in await database.list_identities()]


async def _json_body(request: Request) -> dict[str, Any]:
    """The JSON object a request carries, read after its auth check; {} for none or anything else."""
    try:
        body = await request.json()
    except Exception:  # noqa: BLE001 - no body, or not JSON
        return {}
    return body if isinstance(body, dict) else {}


@app.post("/api/identities")
async def api_identity_add(request: Request) -> dict[str, Any]:
    """Keep an id the owner types in: one CashPilot did not deploy with. Owner, signed in, only.

    The body names the service (``slug``), the box (``worker_id``), the copy
    (``copy``, 1 when left out), the field (``label``) and the ``value``. It is
    kept as kind 'manual': shown and offered in the deploy form's "use one this
    service had before" for that field, never counted as running on a box.
    """
    user = _require_owner_session(request)
    body = await _json_body(request)
    slug, worker_id, copy = body.get("slug"), body.get("worker_id"), body.get("copy")
    label, value = body.get("label"), body.get("value")
    if not isinstance(slug, str) or not isinstance(label, str) or not isinstance(value, str):
        raise HTTPException(status_code=400, detail=t("api.give_service_field_name_id"))
    if not isinstance(worker_id, int) or isinstance(worker_id, bool):
        raise HTTPException(status_code=400, detail=t("api.pick_box"))
    if copy in (None, ""):
        copy = 1
    if not isinstance(copy, int) or isinstance(copy, bool) or not 1 <= copy <= database.NODE_IDENTITY_MAX_COPY:
        raise HTTPException(
            status_code=400, detail=t("api.copy_must_1", node_identity_max_copy=database.NODE_IDENTITY_MAX_COPY)
        )
    label, value = label.strip(), value.strip()
    problem = database.manual_identity_error(label, value)
    if problem:
        raise HTTPException(status_code=400, detail=problem)
    svc = catalog.get_service(slug)
    if not (svc or await _custom_service(slug, reveal=False)):
        raise HTTPException(status_code=404, detail=t("api.no_such_service"))
    # The list and the form name a field by its label ('Node UUID'), the reuse
    # picker by its env key: keep a field the owner names either way, in any
    # letter case, under its key, or "use one this service had before" never finds it.
    wanted = " ".join(label.split()).casefold()
    for key, key_label in catalog.identity_keys(svc).items():
        if wanted in (key.casefold(), " ".join(key_label.split()).casefold()):
            label = key
            break
    if not await database.get_worker(worker_id):
        raise HTTPException(status_code=404, detail=t("api.no_such_box"))
    row_id = await database.add_manual_identity(slug, worker_id, str(copy), label, value)
    if row_id is None:
        raise HTTPException(status_code=409, detail=t("api.id_already_list_service_box"))
    await _audit("identity_add", f"{slug}|{label}|copy {copy}", "added", actor=user, worker_id=worker_id)
    return {"id": row_id}


@app.post("/api/identities/export")
async def api_identity_export(request: Request) -> JSONResponse:
    """Every row of the ledger with its full value, as a download. Owner, signed in, with the password.

    The password comes in the JSON body as ``step_up_password``; without one
    the answer is 403 ``step_up_required``, which the dashboard turns into a
    password prompt. Fails closed like a reveal: no audit row, no body.
    """
    user = _require_owner_session(request)
    password = (await _json_body(request)).get("step_up_password")
    if not isinstance(password, str) or not password:
        raise HTTPException(
            status_code=403,
            detail={
                "error": "step_up_required",
                "message": t("api.download_holds_every_device_id"),
            },
        )
    await require_step_up(request, password, action=step_up.ACTION_EXPORT_IDENTITIES, target="device ids")
    names, labels = await _identity_context()
    rows = []
    for row in await database.list_identities():
        view = _identity_view(row, names, labels)
        rows.append(
            {
                "service": view["service"],
                "slug": view["slug"],
                "field": view["label"],
                "key": view["key"],
                "value": row.get("value") or "",
                "worker": view["worker"],
                "worker_id": view["worker_id"],
                "copy": view["copy"],
                "kind": view["kind"],
                "source": view["source"],
                "status": view["status"],
                "first_seen": view["first_seen"],
                "last_seen": view["last_seen"],
                "retired_at": view["retired_at"],
            }
        )
    # Before the body leaves, and not best effort: a failed write answers 500.
    await database.add_audit_event("identity_export", "device ids", "exported", actor=user, detail=f"{len(rows)} rows")
    return JSONResponse(
        {"exported_at": datetime.now(UTC).strftime("%Y-%m-%d %H:%M:%S"), "identities": rows},
        headers={"Cache-Control": "no-store"},
    )


@app.post("/api/identities/{identity_id}/reveal")
async def api_identity_reveal(request: Request, identity_id: int) -> dict[str, str]:
    """One full value, for the owner's Show or Copy. Every reveal is an audit row first."""
    user = _require_owner_session(request)
    row = await database.get_identity(identity_id)
    if not row or not row.get("value"):
        raise HTTPException(status_code=404, detail=t("api.no_such_device_id"))
    # Fail closed, like the fleet-key reveal: no audit row, no value.
    await database.add_audit_event(
        "identity_reveal",
        f"{row['slug']}|{row['name']}|copy {row['instance']}",
        "revealed",
        actor=user,
        worker_id=row["worker_id"],
    )
    return {"value": row["value"]}


class WalletRevealRequest(BaseModel):
    step_up_password: str | None = None


#: Reveals of a wallet seed per owner, and how many fit in the window.
_WALLET_REVEALS: dict[str, list[float]] = {}
WALLET_REVEAL_LIMIT = 5
WALLET_REVEAL_WINDOW = 3600


@app.post("/api/services/{slug}/wallet-seed/reveal")
async def api_wallet_seed_reveal(
    request: Request, slug: str, body: WalletRevealRequest, worker_id: int | None = None
) -> JSONResponse:
    """The seed phrase a node keeps in its own file, read back from its worker (app/wallet_seed.py).

    The owner's password first (step_up.ACTION_REVEAL_WALLET_SEED), and a few
    reveals an hour at most. The worker checks the approval with its own key.
    Every reveal is an audit row, never with the phrase, and nothing here keeps it.
    """
    user = _require_owner_session(request)
    if wallet_seed.seed_var(catalog.get_service(slug)) is None:
        raise HTTPException(status_code=404, detail=t("api.keeps_no_wallet_seed", slug=slug))
    worker_id = await _resolve_worker_id(worker_id)
    if wallet_seed.FEATURE not in await _worker_features(worker_id):
        raise HTTPException(
            status_code=409,
            detail=t("api.worker_too_old_keep_seed"),
        )
    who = str(user.get("u") or user.get("uid"))
    now = time.time()
    recent = [when for when in _WALLET_REVEALS.get(who, []) if now - when < WALLET_REVEAL_WINDOW]
    if len(recent) >= WALLET_REVEAL_LIMIT:
        raise HTTPException(status_code=429, detail=t("api.too_many_seed_reveals_try"))
    if not body.step_up_password:
        raise HTTPException(
            status_code=403,
            detail={
                "error": "step_up_required",
                "message": t("api.whoever_sees_seed_phrase_can"),
            },
        )
    await require_step_up(
        request, body.step_up_password, action=step_up.ACTION_REVEAL_WALLET_SEED, target=f"{slug}|{worker_id}"
    )
    _WALLET_REVEALS[who] = [*recent, now]
    client_id = (await database.get_worker(worker_id) or {}).get("client_id") or ""
    approval = await _sign_for_worker(
        worker_id, step_up.ACTION_REVEAL_WALLET_SEED, step_up.reveal_target(slug, client_id)
    )
    result = await _proxy_to_worker(
        worker_id, "POST", f"/api/containers/{slug}/wallet-seed", headers={step_up.APPROVAL_HEADER: approval}
    )
    phrase = result.get("phrase") if isinstance(result, dict) else None
    if not isinstance(phrase, str) or not phrase:
        raise HTTPException(status_code=502, detail=t("api.worker_did_not_return_seed"))
    # Fail closed, like the identity reveal: no audit row, no phrase.
    await database.add_audit_event("wallet_seed_reveal", slug, "revealed", actor=user, worker_id=worker_id)
    return JSONResponse({"phrase": phrase}, headers={"Cache-Control": "no-store"})


@app.delete("/api/identities/{identity_id}")
async def api_identity_forget(request: Request, identity_id: int) -> dict[str, str]:
    """Forget one retired device id, one a node reported, or an unconfirmed deploy's hold past its time.

    One a box is known to run with cannot be forgotten, nor a hold whose deploy may still land.
    """
    user = _require_owner_session(request)
    row = await database.get_identity(identity_id)
    if not row:
        raise HTTPException(status_code=404, detail=t("api.no_such_device_id"))
    if not await database.delete_identity(identity_id):
        hours = PENDING_IDENTITY_SECONDS // 3600
        if row.get("kind") == "backup" and row.get("source") == "pending":
            raise HTTPException(
                status_code=409,
                detail=t("api.worker_did_not_answer_restore", hours=hours),
            )
        if database.pending_copy_number(str(row.get("instance") or "")) is not None:
            raise HTTPException(
                status_code=409,
                detail=t("api.worker_did_not_confirm_deploy", hours=hours),
            )
        raise HTTPException(status_code=409, detail=t("api.box_still_runs_id_remove"))
    await _audit(
        "identity_forget",
        f"{row['slug']}|{row['name']}|copy {row['instance']}",
        "deleted",
        actor=user,
        worker_id=row["worker_id"],
    )
    return {"status": "deleted"}


@app.post("/api/identities/{identity_id}/change")
async def api_identity_change(request: Request, identity_id: int) -> dict[str, Any]:
    """Give one box's running service a new device id or name. Owner, signed in, only.

    Docker fixes a container's env when it is made, so the change is a redeploy
    of that one service on that one box with ``{key: value}`` typed, through
    the deploy path: the record, the route, the image, the fence, the ledger
    and the shared-id check all apply as on any redeploy, and nothing else on
    the box moves. The body carries ``value`` and the owner's ``replace_existing``
    confirmation and the targets they approved. If another box runs that id, the owner must also give
    ``allow_shared_identity``. The proxied copies on that box take ids from
    the new one: running copies are
    rebuilt now and the rest are marked, as after a device rename
    (_refresh_proxied_copies), so none changes id later unseen. Answers what
    the deploy answers, its notes included.
    """
    user = _require_owner_session(request)
    body = await _json_body(request)
    row = await database.get_identity(identity_id)
    if not row:
        raise HTTPException(status_code=404, detail=t("api.no_such_device_id"))
    _, labels = await _identity_context()
    if not _identity_changeable(row, labels):
        raise HTTPException(
            status_code=409,
            detail=t("api.only_id_deploy_set_box"),
        )
    slug, key, worker_id = row["slug"], row["name"], int(row["worker_id"])
    svc = catalog.get_service(slug) or {}
    var = next((v for v in (svc.get("docker") or {}).get("env", []) if v.get("key") == key), {})
    label = str(var.get("label") or key)
    value = body.get("value")
    value = value.strip() if isinstance(value, str) else ""
    # One word: a device name reaches the provider's command line, which the
    # worker splits on whitespace. Then the catalog's own shape, as on a deploy.
    # A {hostname} template or the catalog default would not count as typed
    # (_deploy's typed_env), so the record would win and nothing would change.
    if (
        not value
        or database.manual_identity_error(key, value)
        or (var.get("pattern") and not re.fullmatch(var["pattern"], value))
        or value == str(var.get("default", "")).strip()
    ):
        raise HTTPException(status_code=400, detail=t("api.invalid_value_2", label=label))
    if value == row.get("value"):
        raise HTTPException(status_code=400, detail=t("api.box_already_runs", label=label))
    recorded = await database.get_deployment_spec(slug, worker_id=worker_id)
    if not recorded:
        raise HTTPException(status_code=409, detail=t("api.not_deployed_box_any_more", name=svc.get("name") or slug))
    allow = body.get("allow_shared_identity") is True
    if not allow and (others := await database.identity_in_use(slug, key, value, except_worker=worker_id)):
        raise HTTPException(
            status_code=409,
            detail={
                "error": "identity_in_use",
                "message": t(
                    "api.already_runs_two_boxes_one_2",
                    label=label,
                    name=svc.get("name") or slug,
                    value=i18n.join_and(await _worker_names(others)),
                ),
            },
        )
    expected = body.get("expected_containers")
    if expected is not None and (
        not isinstance(expected, dict) or any(not isinstance(target, str) for target in expected.values())
    ):
        raise HTTPException(status_code=422, detail=t("api.expected_container_ids_indexed_instance"))
    # The password too: _deploy asks for it before the service leaves a route
    # the worker remembers (route_locked), and api() sends it with the change again.
    password = body.get("step_up_password")
    deploy = DeployRequest(
        env={key: value},
        replace_existing=body.get("replace_existing") is True,
        expected_containers=expected,
        allow_shared_identity=allow,
        step_up_password=password if isinstance(password, str) else None,
    )
    response = await _deploy(slug, deploy, worker_id, request=request, confirm_proxied=True)
    await _audit("identity_change", f"{slug}|{key}|copy 1", "changed", actor=user, worker_id=worker_id)
    # The proxied copies' ids are made from this one: rebuilt from the new record
    # now. The new id already runs, so a failure here is a note, never an error.
    try:
        fresh = await database.get_deployment_spec(slug, worker_id=worker_id)
        # _deploy checked the password of a wallet or node-identity service
        # (_step_up_critical), so its copies go out signed too.
        approve = (
            bool(deploy.step_up_password) and not svc.get("custom") and bool(catalog.critical_volume_targets(slug))
        )
        notes = (
            await _refresh_proxied_copies(
                slug,
                worker_id,
                svc,
                svc.get("docker") or {},
                fresh,
                expected=deploy.expected_containers,
                approve=approve,
            )
            if fresh
            else []
        )
    except Exception:  # noqa: BLE001 - the change already deployed
        logger.exception("Could not rebuild the proxied copies of %s on worker %s after a change", slug, worker_id)
        notes = ["proxied copies on this box: could not be rebuilt, so some may keep their old device name or id"]
    if notes:
        response["kept_from_previous_deployment"] = [*response.get("kept_from_previous_deployment", []), *notes]
    return response


@app.get("/api/identities/reuse/{slug}")
async def api_identity_reuse(
    request: Request, slug: str, key: str = "", worker_id: int | None = None
) -> list[dict[str, Any]]:
    """The retired values of one field of ``slug`` the deploy form may offer again, masked.

    Only values CashPilot itself deployed with or the owner typed in for this
    field (never a node-reported one), and
    for each the boxes that run with it now (``in_use_on``), ``worker_id`` (the
    box being deployed to) left out, so the form can warn before two boxes
    share one device.
    """
    _require_owner_session(request)
    svc = catalog.get_service(slug)
    if not svc or key not in catalog.identity_keys(svc):
        raise HTTPException(status_code=404, detail=t("api.field_keeps_no_device_ids"))
    names, labels = await _identity_context()
    seen: set[str] = set()
    offers: list[dict[str, Any]] = []
    for row in await database.list_identities():
        # A removed id CashPilot deployed with, or one the owner typed in for this field.
        if (row["slug"], row["name"]) != (slug, key) or (row["kind"], row["source"], row["status"]) not in (
            ("env", "deploy", "retired"),
            ("manual", "manual", "manual"),
        ):
            continue
        value = row.get("value") or ""
        if not value or value in seen:
            continue
        seen.add(value)
        view = _identity_view(row, names, labels)
        in_use = await database.identity_in_use(slug, key, value, except_worker=worker_id)
        view["in_use_on"] = await _worker_names(in_use)
        offers.append(view)
    return offers


# ---------------------------------------------------------------------------
# Restore from a backup file (issue #741; docs/backup.md)
#
# Two steps, so the file never travels with the secrets and the owner sees what
# will happen first. POST /api/restore/upload streams the .cpbackup into a
# private file under the data folder, capped, and answers what the restore
# would create where. POST /api/restore then takes the passphrase and the
# owner's password for that one file on one worker, and the worker does the
# rest (worker_api.api_restore). The file is deleted once used, or after
# RESTORE_UPLOAD_TTL. Only the plaintext-free bundle is ever on this disk.
# ---------------------------------------------------------------------------

#: The largest file the dashboard takes: the worker's export cap
#: (orchestrator.MAX_BACKUP_BYTES, 64 MB) plus room for the header and the
#: encryption. Anything bigger was not made by an export.
RESTORE_UPLOAD_MAX = 65 * 1024 * 1024
#: How long an uploaded file waits for its restore before it is deleted.
RESTORE_UPLOAD_TTL = 15 * 60
#: Files waiting at once, for the whole installation.
RESTORE_UPLOAD_MAX_PENDING = 4
#: The longest wait for the next piece of an upload. A connection that stalls
#: (a laptop asleep mid-upload) would otherwise hold its slot until a restart.
RESTORE_UPLOAD_IDLE = 60
#: The longest header a bundle may declare; the real one is a few hundred bytes.
_RESTORE_HEADER_MAX = 64 * 1024

_restore_uploads: dict[str, dict[str, Any]] = {}
#: SHA-256 of the file a restore is sending now. One restore at a time for the
#: whole installation: two exports of one node are two files, and a second
#: restore checked while the first is between its check and its ledger row
#: could otherwise put that node on two boxes.
_restore_inflight: set[str] = set()
#: Paths of uploads still streaming in, which the sweep must not delete.
_restore_receiving: set[str] = set()


def _restore_dir() -> str:
    return os.path.join(str(database.DB_DIR), "restore-uploads")


def _restore_forget(upload_id: str) -> None:
    entry = _restore_uploads.pop(upload_id, None)
    path = entry["path"] if entry else os.path.join(_restore_dir(), upload_id)
    with contextlib.suppress(OSError):
        os.remove(path)


def _restore_sweep() -> None:
    """Delete expired uploads, and any file in the folder this process does not know (one from before a restart).

    An upload a restore is sending now stays, as in _restore_expire: that
    restore deletes it once it used it, and the next sweep or the upload's
    timer deletes one it refused.
    """
    now = time.time()
    for upload_id, entry in list(_restore_uploads.items()):
        if entry["sha256"] in _restore_inflight:
            continue
        if now - entry["created"] > RESTORE_UPLOAD_TTL or not os.path.exists(entry["path"]):
            _restore_forget(upload_id)
    known = {entry["path"] for entry in _restore_uploads.values()} | _restore_receiving
    try:
        names = os.listdir(_restore_dir())
    except OSError:
        return
    for name in names:
        path = os.path.join(_restore_dir(), name)
        if path not in known:
            with contextlib.suppress(OSError):
                os.remove(path)


def _restore_expire(upload_id: str) -> None:
    """Delete an upload no restore used, RESTORE_UPLOAD_TTL after it arrived (api_restore_upload's timer).

    A restore sending that file now deletes it itself once it used it; one it
    refused before that leaves it, so the check comes back each second until
    no restore holds it.
    """
    entry = _restore_uploads.get(upload_id)
    if entry is None:
        return
    if entry["sha256"] in _restore_inflight:
        asyncio.get_running_loop().call_later(1, _restore_expire, upload_id)
        return
    _restore_forget(upload_id)


async def _run_restore_sweep() -> None:
    """_restore_sweep on the event loop, where the upload and restore routes change what it reads."""
    _restore_sweep()


def _restore_service(slug: Any) -> tuple[dict[str, Any], dict[str, str]]:
    """The catalog service a backup file is for, and its critical target -> volume map. 400 otherwise."""
    svc = catalog.get_service(slug) if isinstance(slug, str) else None
    if not svc or svc.get("custom"):
        raise HTTPException(status_code=400, detail=t("api.backup_not_service_cashpilot_s"))
    docker_conf = svc.get("docker") or {}
    targets = state_backup.restore_volumes(docker_conf)
    if not targets:
        name = svc.get("name") or slug
        if docker_conf.get("critical_volumes"):
            raise HTTPException(
                status_code=400,
                detail=t("api.keeps_state_host_folder_more", name=name),
            )
        raise HTTPException(status_code=400, detail=t("api.keeps_nothing_backup_restores", name=name))
    return svc, targets


def _read_bundle_header(path: str) -> dict[str, Any]:
    """The bundle's header, read from the start of the file only."""
    with open(path, "rb") as fh:
        start = fh.read(4)
        length = int.from_bytes(start, "big") if len(start) == 4 else 0
        if not 0 < length <= _RESTORE_HEADER_MAX:
            raise state_backup.BackupError(t("api.not_cashpilot_backup_bundle"))
        return state_backup.read_header(start + fh.read(length))


async def _runs_on(slug: str, worker_id: int, workers: list[dict[str, Any]]) -> bool:
    """Whether ``slug`` has a container on ``worker_id``: in its last report, or in a deploy record."""
    if any(row["worker_id"] == worker_id for row in placement.runs_on(workers).get(slug, [])):
        return True
    return await database.get_deployment_spec(slug, worker_id=worker_id) is not None


async def _restore_preview(entry: dict[str, Any]) -> dict[str, Any]:
    """What a restore of this upload would create, where it may go, and what is known about the file.

    Where the file was made comes only from this CashPilot's ledger, never from
    the file's own header: anyone with the passphrase can write a header. The
    identity counts as live on a box where the ledger puts this file, or any
    other file of the same origin (another export of the same node), and the
    box runs the service; on the box it was exported from, only while the box
    still runs that same state; and on a box a restore of it was sent to with
    no answer yet, running or not. The header is used only to refuse more: a
    file the ledger does not know (made before it) names its box there, and
    when that box runs the service now, the file may hold the very identity it
    runs. Sets ``entry["origin"]``, which a restore of it records.

    One node keeps one origin however often it moved: an export from a box
    whose node came from a restore takes that restore's origin
    (database.backup_lineage). An export or a restore row holds the identity
    on its box until a heartbeat sent after it shows that box on another volume.
    """
    slug = entry["slug"]
    svc, targets = _restore_service(slug)
    workers = await database.list_workers()
    names = {w["id"]: str(w.get("name") or f"worker {w['id']}") for w in workers}
    running = [w["id"] for w in workers if await _runs_on(slug, w["id"], workers)]
    own = [r for r in await database.backup_records(entry["sha256"]) if r["slug"] == slug]
    origins = {r["origin"] for r in own if r["origin"]}
    linked = await database.backup_records(entry["sha256"], slug, origins) if origins else own
    entry["origin"] = min(origins) if origins else None
    shown = {"export": "made here", "restore": "restored here", "pending": "restore sent here, no answer yet"}
    history = [
        {
            "what": shown.get(r["source"], r["source"])
            if r["file"]
            else f"another backup of this node {shown.get(r['source'], r['source'])}",
            "worker": names.get(r["worker_id"], f"a removed worker (#{r['worker_id']})"),
            "when": r["first_seen"],
        }
        for r in linked
    ]
    states = payout_registry.all_state_ids(workers)
    beats = {w["id"]: placement._sqlite_time(w.get("last_heartbeat")) for w in workers}
    partial = {w["id"]: _heartbeat_partial(placement.system_info(w)) for w in workers}
    live_ids: set[int] = set()
    for r in linked:
        w = r["worker_id"]
        if w not in names:
            continue
        if r["source"] == "pending":
            # The worker may still finish it, and a box still pulling the image
            # reports no container yet.
            live_ids.add(w)
        elif w in running or partial.get(w, True):
            # A box whose heartbeat could not list every container may run the
            # service with no container of it listed and no deploy record: only
            # a whole list, or a later volume (below), lets its row go.
            # Every container of the slug on that box counts: one more of the
            # same image (a copy, an unmanaged node) must not hide this one,
            # and one with no fingerprint (None) may be this very volume.
            now = states.get((w, slug))
            # A heartbeat that could not list every container may leave out the
            # very one on this volume: only a whole list shows it gone.
            if (
                not partial.get(w, True)
                and r["here"]
                and now
                and None not in now
                and r["here"] not in {database.backup_origin(w, s) for s in now}
            ):
                # Only a heartbeat sent after this row says what the box runs
                # now: an older one still shows the node it ran before.
                seen = placement._sqlite_time(r["last_seen"])
                if beats.get(w) and seen and beats[w] > seen:
                    continue  # that box runs another volume now: a node made since, not this one
            live_ids.add(w)
    if not any(r["source"] != "pending" for r in own):
        live_ids |= {w for w in running if names[w] == entry.get("made_on")}
    live = sorted(live_ids, key=lambda w: names[w])
    boxes = []
    for w in workers:
        info = placement.system_info(w)
        if placement.is_android(info) or placement.is_desktop(info):
            continue
        why = ""
        if w.get("status") != "online":
            why = "offline"
        elif "state_restore" not in await _worker_features(w["id"]):
            why = "its worker is too old to restore; update it"
        elif w["id"] in running:
            why = f"it already runs {svc.get('name') or slug}"
        elif elsewhere := [names[x] for x in live if x != w["id"]]:
            why = f"this identity already runs on {', '.join(elsewhere)}"
        boxes.append(
            {
                "id": w["id"],
                "name": names[w["id"]],
                "ok": not why,
                "why": why,
                # The passphrase travels to the worker in this request.
                "plain_http": str(w.get("url") or "").lower().startswith("http://"),
            }
        )
    return {
        "upload_id": entry["id"],
        "slug": slug,
        "service": svc.get("name") or slug,
        "bytes": entry["size"],
        "sha256": entry["sha256"],
        "known": any(r["source"] != "pending" for r in own),
        "history": history,
        "live_on": [names[w] for w in live],
        "live_ids": live,
        # Where the service runs now, whatever the file holds: named for a file
        # this CashPilot does not know, which may be a backup of one of them.
        "runs_on": sorted(names[w] for w in running),
        "container": f"{constants.CONTAINER_PREFIX}{slug}",
        "creates": [{"target": path, "volume": v} for path, v in sorted(targets.items())],
        "workers": boxes,
    }


class _RestoreStream:
    """request.stream(), with a deadline on each piece: a stalled upload ends with 408 and gives its slot back."""

    def __init__(self, request: Request) -> None:
        self._chunks = request.stream().__aiter__()

    def __aiter__(self) -> _RestoreStream:
        return self

    async def __anext__(self) -> bytes:
        try:
            async with asyncio.timeout(RESTORE_UPLOAD_IDLE):
                return await anext(self._chunks)
        except TimeoutError:
            raise HTTPException(status_code=408, detail=t("api.file_stopped_arriving_not_kept")) from None


@app.post("/api/restore/upload")
async def api_restore_upload(request: Request) -> dict[str, Any]:
    """Take a .cpbackup file (the raw request body) and say what restoring it would do. Owner, signed in, only.

    Streamed to a private file and counted as it arrives: more than
    RESTORE_UPLOAD_MAX is refused without being kept. A file sealed to a key
    is refused here, before any secret is asked for: its private key never
    goes through the dashboard.
    """
    user = _require_owner_session(request)
    _restore_sweep()
    # Files still streaming in hold a slot too: each can keep RESTORE_UPLOAD_MAX
    # on disk. No await between this check and the add to _restore_receiving
    # below, nor between its release and the add to _restore_uploads, so on
    # the one event loop the count is never passed.
    if len(_restore_uploads) + len(_restore_receiving) >= RESTORE_UPLOAD_MAX_PENDING:
        raise HTTPException(status_code=429, detail=t("api.too_many_backup_files_waiting"))
    declared = request.headers.get("content-length", "")
    if declared.isdigit() and int(declared) > RESTORE_UPLOAD_MAX:
        raise HTTPException(status_code=413, detail=t("api.file_larger_than_any_backup"))
    os.makedirs(_restore_dir(), mode=0o700, exist_ok=True)
    upload_id = secrets.token_urlsafe(18)
    path = os.path.join(_restore_dir(), upload_id)
    digest = hashlib.sha256()
    size = 0
    _restore_receiving.add(path)
    try:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as fh:
            async for chunk in _RestoreStream(request):
                size += len(chunk)
                if size > RESTORE_UPLOAD_MAX:
                    raise HTTPException(status_code=413, detail=t("api.file_larger_than_any_backup"))
                digest.update(chunk)
                fh.write(chunk)
        header = _read_bundle_header(path)
        if header.get("mode") != state_backup.MODE_PASSPHRASE:
            raise HTTPException(
                status_code=400,
                detail=t("api.file_sealed_key_not_passphrase"),
            )
        slug = (header.get("metadata") or {}).get("slug")
        made_on = (header.get("metadata") or {}).get("worker")
        _restore_service(slug)
    except state_backup.BackupError as exc:
        with contextlib.suppress(OSError):
            os.remove(path)
        raise HTTPException(status_code=400, detail=str(exc)) from None
    except BaseException:
        with contextlib.suppress(OSError):
            os.remove(path)
        raise
    finally:
        _restore_receiving.discard(path)
    entry = {
        "id": upload_id,
        "path": path,
        "uid": user.get("uid"),
        "slug": slug,
        "size": size,
        "sha256": digest.hexdigest(),
        "made_on": made_on if isinstance(made_on, str) else None,
        "created": time.time(),
    }
    _restore_uploads[upload_id] = entry
    # Deleted at the TTL on its own timer, not at the next sweep: the backup
    # guide promises the file waits no longer than that.
    asyncio.get_running_loop().call_later(RESTORE_UPLOAD_TTL, _restore_expire, upload_id)
    return await _restore_preview(entry)


#: Refusals the step-up itself writes to the audit table (deps.require_step_up),
#: or that only ask for the password; the restore route does not write them twice.
_STEP_UP_ERRORS = frozenset({"step_up_required", "step_up_failed", "step_up_api_key"})


@app.post("/api/restore")
async def api_restore(request: Request) -> dict[str, Any]:
    """Restore an uploaded backup file into a new container on one worker. Owner, signed in, with the password.

    Refused when the service already has a container on that worker (export
    it, remove it with its data, then restore), and when the file's identity
    already runs on another box per the ledger, naming that box. A file this
    CashPilot did not make needs the service's name typed. Every attempt and
    outcome is an audit row. The passphrase is passed to the worker in this one
    request and kept nowhere; the uploaded file is deleted once the restore
    was tried. To a worker on plain HTTP only with ``allow_plain_http``, the
    owner's yes to the passphrase crossing the network unencrypted. One
    restore at a time (_restore_inflight).
    """
    user = _require_owner_session(request)
    body = await _json_object(request)
    _restore_sweep()
    upload_id = body.get("upload_id")
    entry = _restore_uploads.get(upload_id) if isinstance(upload_id, str) else None
    if not entry or entry["uid"] != user.get("uid"):
        raise HTTPException(status_code=404, detail=t("api.backup_file_no_longer_here"))
    sha = entry["sha256"]
    if _restore_inflight:
        worker_id = body.get("worker_id")
        detail = "A backup is already being restored. Wait for that restore to end, then try again."
        await _audit(
            "restore",
            f"{entry['slug']}|worker {worker_id}|{sha[:16]}",
            "refused",
            actor=user,
            worker_id=worker_id if isinstance(worker_id, int) and not isinstance(worker_id, bool) else None,
            detail=detail,
        )
        raise HTTPException(status_code=409, detail=t("api.restore_in_flight"))
    _restore_inflight.add(sha)
    try:
        return await _restore_upload(request, user, body, entry)
    finally:
        _restore_inflight.discard(sha)


async def _restore_upload(
    request: Request, user: dict[str, Any], body: dict[str, Any], entry: dict[str, Any]
) -> dict[str, Any]:
    """api_restore for one file, while it is marked in flight."""
    slug, sha = entry["slug"], entry["sha256"]
    worker_id = body.get("worker_id")
    target = f"{slug}|worker {worker_id}|{sha[:16]}"
    consumed = False
    try:
        if isinstance(worker_id, bool) or not isinstance(worker_id, int):
            raise HTTPException(status_code=400, detail=t("api.worker_id_must_number"))
        preview = await _restore_preview(entry)
        box = next((w for w in preview["workers"] if w["id"] == worker_id), None)
        if box is None:
            raise HTTPException(status_code=404, detail=t("api.no_such_worker_cannot_run"))
        elsewhere = [n for i, n in zip(preview["live_ids"], preview["live_on"], strict=True) if i != worker_id]
        if elsewhere:
            raise HTTPException(
                status_code=409,
                detail=t("api.backup_s_identity_already_runs", elsewhere=", ".join(elsewhere)),
            )
        if not box["ok"]:
            raise HTTPException(status_code=409, detail=t("api.cannot_restore", name=box["name"], why=box["why"]))
        if box["plain_http"] and body.get("allow_plain_http") is not True:
            raise HTTPException(
                status_code=400,
                detail={
                    "error": "restore_plain_http",
                    "message": t("api.reached_over_plain_http_passphrase", name=box["name"]),
                },
            )
        if not preview["known"]:
            typed = str(body.get("confirm_name") or "").strip().casefold()
            if typed not in {preview["service"].casefold(), slug.casefold()}:
                raise HTTPException(
                    status_code=400,
                    detail={
                        "error": "restore_confirm_required",
                        "message": t("api.cashpilot_did_not_make_file", service=preview["service"]),
                    },
                )
        passphrase = body.get("passphrase")
        if not isinstance(passphrase, str) or not passphrase:
            raise HTTPException(status_code=400, detail=t("api.enter_passphrase_backup_made"))
        password = body.get("step_up_password")
        if not isinstance(password, str) or not password:
            raise HTTPException(
                status_code=403,
                detail={
                    "error": "step_up_required",
                    "message": t(
                        "api.restoring_puts_node_identity_wallet", service=preview["service"], name=box["name"]
                    ),
                },
            )
        await require_step_up(request, password, action=step_up.ACTION_RESTORE, target=target)
        consumed = True
        with open(entry["path"], "rb") as fh:
            bundle = fh.read(RESTORE_UPLOAD_MAX + 1)
        if hashlib.sha256(bundle).hexdigest() != sha:
            raise HTTPException(status_code=409, detail=t("api.uploaded_file_changed_disk_choose"))
        # Written before anything is sent, and kept unless the restore surely did
        # not happen there: a worker that gets it may finish it whatever the
        # dashboard sees (no answer, a dropped connection, this process gone),
        # and until then it reports no container. While the row is 'pending'
        # a restore of this node on any other box is refused.
        pending = await database.record_backup(slug, worker_id, sha, "pending", entry.get("origin"))
        restore = {
            "sha256": sha,
            "bundle_b64": base64.b64encode(bundle).decode("ascii"),
            "passphrase": passphrase,
            "allow_plain_http": body.get("allow_plain_http") is True,
        }
        del bundle, passphrase
        try:
            result = await _deploy(
                slug, DeployRequest(image="", instances=1), worker_id, request=request, restore=restore
            )
        except BaseException as exc:
            answered = restore.get("answered") is True
            # Refused before it was sent, or by the worker itself, which undoes a
            # failed restore before it answers. Anything else may have happened.
            refused = isinstance(exc, HTTPException) and not isinstance(exc, _WorkerNoAnswer) and not answered
            if answered or refused:
                with contextlib.suppress(Exception):
                    landed = database.backup_origin(worker_id, restore.get("state_id"))
                    await database.settle_backup(pending, applied=answered, here=landed)
            raise
        finally:
            # The volume the restore created, which an export from it later inherits the origin by.
            landed = database.backup_origin(worker_id, restore.get("state_id"))
            restore.clear()
        del restore
        try:
            await database.settle_backup(pending, applied=True, here=landed)
            # An earlier try of this file on this box that got no answer is settled by this one.
            for row in await database.backup_records(sha):
                if row["source"] == "pending" and row["worker_id"] == worker_id and row["id"] != pending:
                    await database.settle_backup(row["id"], applied=False)
        except Exception:  # noqa: BLE001 - the row stays 'pending', which refuses as much
            logger.warning("Could not record the restore of %s on worker %s", slug, worker_id, exc_info=True)
    except HTTPException as exc:
        detail = exc.detail if isinstance(exc.detail, dict) else {"message": exc.detail}
        if detail.get("error") not in _STEP_UP_ERRORS:
            outcome = "failed" if consumed else "refused"
            await _audit(
                "restore",
                target,
                outcome,
                actor=user,
                worker_id=worker_id if isinstance(worker_id, int) else None,
                detail=str(detail.get("message") or "")[:300],
            )
        raise
    except Exception:
        await _audit(
            "restore", target, "failed", actor=user, worker_id=worker_id if isinstance(worker_id, int) else None
        )
        raise
    finally:
        if consumed:
            _restore_forget(entry["id"])
    restored = result.get("restored") or {}
    await _audit(
        "restore",
        target,
        "restored",
        actor=user,
        worker_id=worker_id,
        detail=f"{restored.get('files')} files; {'started' if restored.get('started') else 'waits for the LAN fence'}"
        + ("; passphrase sent over plain HTTP, as the owner accepted" if box["plain_http"] else ""),
    )
    return {"status": "restored", "service": preview["service"], "worker": box["name"], **restored}


# ---------------------------------------------------------------------------
# Router groups (auth / pages / users)
#
# Imported and included LAST, after ``app`` and every shared symbol above is
# defined, so the handlers (which reference state via ``app.main.*``) resolve
# correctly. Kept here to preserve the public ``app.main`` test surface while
# splitting the low-regression route groups into app.routers.
# ---------------------------------------------------------------------------
from app.routers import activity as activity_router  # noqa: E402
from app.routers import api_docs as api_docs_router  # noqa: E402
from app.routers import auth as auth_router  # noqa: E402
from app.routers import claims as claims_router  # noqa: E402
from app.routers import credential_storage as credential_storage_router  # noqa: E402
from app.routers import earning_accounts as account_router  # noqa: E402
from app.routers import importers as importers_router  # noqa: E402
from app.routers import ip_checks as ip_checks_router  # noqa: E402
from app.routers import layers as layers_router  # noqa: E402
from app.routers import notifications as notifications_router  # noqa: E402
from app.routers import obligations as obligations_router  # noqa: E402
from app.routers import pages as pages_router  # noqa: E402
from app.routers import secure_vm as secure_vm_router  # noqa: E402
from app.routers import star_prompt as star_prompt_router  # noqa: E402
from app.routers import supporter as supporter_router  # noqa: E402
from app.routers import users as users_router  # noqa: E402

app.include_router(activity_router.router)
app.include_router(layers_router.router)
app.include_router(secure_vm_router.router)
app.include_router(auth_router.router)
app.include_router(pages_router.router)
app.include_router(users_router.router)
app.include_router(importers_router.router)
app.include_router(ip_checks_router.router)
app.include_router(obligations_router.router)
app.include_router(claims_router.router)
app.include_router(account_router.router)
app.include_router(notifications_router.router)
app.include_router(credential_storage_router.router)
app.include_router(api_docs_router.router)
app.include_router(supporter_router.router)
app.include_router(star_prompt_router.router)
# The router may not import main (tests/test_login_rate_limit.py), so main
# hands in the evaluation, which reads main's worker and alert state. Looked
# up at call time, so a test that patches app.main._evaluate_obligations lands.
obligations_router.evaluate = lambda: _evaluate_obligations()
notifications_router.now = lambda: _obligations_now()
claims_router.local_now = lambda: _obligations_now()
# Alert kind "claim" (notify_prefs "reminders"): a claim the job made, or a
# pause that needs the owner. Looked up at call time, as the lines above.
claims_router.push = lambda *args, **kwargs: _push_alert(*args, **kwargs)


async def _claims_in_use() -> Eligibility:
    return await _eligibility(tracking_rows=False)


claims_router.in_use = lambda: _claims_in_use()


# The two import routes that need api_set_config and api_deploy. Their logic
# lives in app/routers/importers.py; they are declared here because no module
# may import main.
@app.post("/api/import/apply")
async def api_import_apply(request: Request, user: dict[str, Any] = Depends(_require_owner)) -> dict[str, Any]:
    async def set_collector_config(data: dict[str, str]) -> None:
        token = _importing_login.set(True)
        try:
            await api_set_config(request, ConfigUpdate(data=data), _auth=user)
        finally:
            _importing_login.reset(token)

    return await importers_router.apply(request, set_collector_config)


class ImportDeployRequest(BaseModel):
    """What the import page may add to a draft's deploy: the owner's answers to its questions."""

    expected_containers: dict[str, str] | None = None

    # As DeployRequest's: the owner saw the id already runs on another box.
    allow_shared_identity: bool = False
    step_up_password: str | None = None


@app.post("/api/import/drafts/{slug}/deploy")
async def api_import_draft_deploy(
    request: Request,
    slug: str,
    body: ImportDeployRequest | None = None,
    worker_id: int | None = None,
    user: dict[str, Any] = Depends(_require_owner),
) -> dict[str, Any]:
    """Deploy an imported service through the normal deploy route, which does every check."""
    env = await importers_router.draft_env(slug)
    answers = (body or ImportDeployRequest()).model_dump()
    deploy = DeployRequest(env=env, **answers)
    return await api_deploy(request, slug, deploy, worker_id=worker_id, _auth=user)
