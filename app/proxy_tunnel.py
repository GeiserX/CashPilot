"""Proxied copies of a service: earners that can only leave through a proxy.

Runs inside the worker. Every copy through one proxy on this worker shares one
tunnel:

* a **tunnel** container from our own pinned image (Dockerfile.tunnel), one per
  proxy on this worker (``cashpilot-tunnel-p<id>``). Its entrypoint drops every
  packet that is not tunnel traffic before it starts the tunnel, so the proxy
  is the only way out of its network namespace;
* one **earner** per copy, created with ``network_mode=container:<tunnel>``.
  It has no interface of its own. If the proxy, the tunnel process or the
  tunnel container dies, it has nowhere to send a packet.

Copies through one proxy already share its exit IP, so they gain nothing from a
tunnel each, and a tunnel costs more memory than most earners (tailscaled holds
about 20 MB of heap whatever the traffic). Workers older than this ran one
tunnel per copy (``cashpilot-tunnel-<slug>-p<id>``); those "legacy" pairs keep
working, and ``migrate_legacy`` moves them into the shared tunnel. An earner's
tunnel is always the container its NetworkMode names, never a name lookup.

A service routed through a proxy from its first deploy (app/route_gate.py) is
the one exception: it gets a tunnel of its own (``cashpilot-tunnel-p<id>-<slug>``,
``own_tunnel``). Earners in one namespace share its loopback and its /proc/net,
so one provider's client could reach another's local ports, take a port first
or read its connections. Direct earners are kept apart on the bridge
(enable_icc off), and a routed service, which runs in place of a direct one,
keeps that separation. Its tunnel works exactly as a shared one with one copy.

A copy that holds NET_ADMIN or NET_RAW (its owner acknowledged it) never shares
a namespace with a tunnel's firewall. Its tunnel is **isolated**: the container
the earner joins (cp-inner) sits only on an internal network of its own, and
its one way out is a **gate** beside it, a cp-tunnel that forwards into the
proxy. See "Isolated tunnels" below.

A copy the owner (or the cap) stopped is written down in ``HELD_MARKER``: its
tunnel may stay up for the other copies, so a stopped earner beside a ready
tunnel no longer means "stopped by a reboot or a crash", and the heartbeat
must not start it.

docs/proxies.md explains the model and scripts/proxy_leak_test.sh proves the
fail-closed part against a real daemon.

Secrets: the proxy URL or Tailscale auth key goes into the sidecar as files in
an anonymous volume, written with put_archive between create and start. They
are never in a label, the environment or the command Docker records, so
``docker inspect`` shows only the mount. Nothing here logs a proxy spec, and
errors pass through ``redact`` before they leave this module.
"""

from __future__ import annotations

import contextlib
import errno
import hashlib
import io
import ipaddress
import json
import logging
import os
import re
import socket
import tarfile
import threading
import time
import uuid
from collections.abc import Callable
from dataclasses import dataclass
from datetime import UTC, datetime
from functools import partial
from types import SimpleNamespace
from typing import Any
from urllib.parse import quote, unquote

import requests
from docker.errors import APIError, DockerException, NotFound
from docker.types import Mount

from app import egress, gpu, lan_fence, orchestrator, route_gate, secret_env, version, vpn_config
from app.constants import (
    CONTAINER_PREFIX,
    DEPLOY_DEADLINE_SECONDS,
    LABEL_CATEGORY,
    LABEL_DEPLOYED_BY,
    LABEL_MANAGED,
    LABEL_PROXY,
    LABEL_ROLE,
    LABEL_SERVICE,
    LABEL_VERSION,
    PROXIED_FORBIDDEN_CAPS,
    PROXIED_ISOLATED_CAPS,
    PROXIED_ISOLATED_DEVICES,
    ROLE_TUNNEL,
    SIDECAR_STOP_SECONDS,
    TUNNEL_PREFIX,
)
from app.i18n import Reason, t, wire

logger = logging.getLogger(__name__)

PROXY_KINDS = ("socks5", "http", "tailscale", "wireguard")

#: The worker's own tunnel image, the same release as the worker. A deploy
#: request can never choose it.
TUNNEL_REPOSITORY = "drumsergio/cashpilot-tunnel"
#: Seconds to wait for the sidecar to prove an exit through the tunnel.
READY_TIMEOUT = 45.0
SECRET_DIR = "/run/cashpilot-secret"
_FLOATING_TAGS = {"", "latest", "stable", "edge", "main", "master"}
#: A redeploy starts the new sidecar under its tunnel name plus this suffix, next
#: to the copy that runs now, and gives it the final name only once the old pair
#: is gone. The heartbeat (status()) never reports a staged sidecar.
STAGED_SUFFIX = "-next"
#: An earner being moved into another tunnel keeps its container under its name
#: plus this suffix until its clone runs (see _clone_into), so a worker that dies
#: midway never leaves a copy with no container at all.
MOVING_SUFFIX = "-moving"
#: A deploy that takes a new tunnel image for its only copy keeps the old tunnel
#: under its name plus this suffix, with the old earner still inside, until the
#: new earner runs (see _ensure_tunnel's ``keep``). A failed deploy gives it the
#: name back; the heartbeat removes one left empty. A dot, which no slug holds
#: (only ``[a-z0-9-]``), so the retired name of one tunnel is never the name of
#: another service's own tunnel (``...-p<id>-<slug>``), whatever its slug ends in.
RETIRED_SUFFIX = ".old"
# deploy() swapping the old pair for the staged one, and status(), take turns: a
# heartbeat must not start an earner that is being removed, or read a half swap.
_swap_lock = threading.Lock()
# One operation per proxy at a time: the copies through a proxy share its
# tunnel (the route mark is guarded by route_gate.deploying, taken first), so a second deploy would take the first one's staged tunnel for a
# leftover, and a stop, start or removal that ran during a deploy could stop or
# remove the tunnel the deploy is putting a copy into.
_deploy_locks: dict[int, threading.Lock] = {}
_deploy_locks_guard = threading.Lock()
#: A staged sidecar older than this is a leftover: a deploy is past its ready
#: timeout by then. Younger ones may belong to a deploy still running.
STAGED_STALE_SECONDS = 300


def _deploy_lock(proxy_id: int) -> threading.Lock:
    with _deploy_locks_guard:
        return _deploy_locks.setdefault(int(proxy_id), threading.Lock())


#: The service label of a shared tunnel: it belongs to a proxy, not to a service.
#: A routed service's own tunnel carries the same, plus LABEL_TUNNEL_FOR naming it.
SHARED_SLUG = "proxy-tunnel"
LABEL_TUNNEL_FOR = "cashpilot.tunnel-for"

#: Earners the owner or the cap stopped, one container name per line. Their
#: tunnel may keep running for the other copies, so without this the heartbeat
#: would take a stopped earner beside a ready tunnel for one a reboot stopped,
#: and start it again.
HELD_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".proxied_held")
_held_lock = threading.Lock()
#: Of those, the earners a tunnel watchdog trip held. The hold above does not say
#: who stopped a copy, and another copy's Start restarts a shared tunnel, which
#: clears its trip exit code; this record stays until the copy's own Start or
#: deploy clears its hold (_set_held), so the cap never starts it (_start).
TRIPPED_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".proxied_tripped")
#: Trip holds the disk refused to record, the stop (HELD_MARKER) or the trip
#: (TRIPPED_MARKER), in _hold_for_trip. Kept here until a beat writes both
#: (_record_unrecorded_trips), and they count as both meanwhile (held(),
#: tripped_copies()): the heartbeat stops them, and the cap never starts them.
#: A clear of the hold drops them (_clear_trip_record). Memory only, as the
#: disk just refused it: a worker restart before a beat writes it loses it.
_trips_unrecorded: set[str] = set()
# A Start keeps the watchdog reason in the held record until clearing both markers.
# A cap move keeps it there while it verifies that the source did not trip.
_WATCHDOG_CLEAR_SUFFIX = "@clearing-watchdog-hold"
#: Replacements a failed redeploy left that Docker would not remove, one
#: container id per line. While one holds the copy's name, the old earner
#: deploy_raw kept aside (``<name>-replaced``) is the copy, whatever state the
#: failed one is in: one that started and exited is no proof the deploy went
#: through, and taking it for the copy would remove the old earner.
FAILED_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".proxied_failed")
#: Ids of previous copies a redeploy moves aside until it records the outcome.
KEPT_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".proxied_kept")
#: Names of unfinished first deploys, or the specific holders a legacy marker
#: was bound to. These intent markers cannot authorize removal on their own.
NEW_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".proxied_new")
# Only successful deploys and checked moves write these full Docker IDs.
# An inventory read never gives a container permission to be replaced.
CONTAINER_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".proxied_containers")

# Full IDs from Docker's create response. The older intent markers alone
# cannot prove that the container currently under a name belongs to a deploy.
CREATED_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".proxied_created")
MOVE_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".proxied_moves")
PROMOTION_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".proxied_tunnel_promotions")


def _read_names(path: str) -> set[str]:
    """The names in the marker at ``path``; none when it does not exist. Raises OSError when it cannot be read."""
    try:
        with open(path, encoding="utf-8") as fh:
            return {line.strip() for line in fh if line.strip()}
    except FileNotFoundError:
        return set()
    except UnicodeDecodeError as exc:
        # A garbled marker is one that cannot be read: every caller handles OSError.
        raise OSError(t("err.proxy_tunnel.not_text", path=os.path.basename(path), reason=exc.reason)) from None


def half_done_changes() -> list[str]:
    """The copies and tunnels whose move or promotion is recorded as half done.

    A worker from 3.4.0 or older cannot read these records, so it cannot finish
    them (orchestrator.spawn_self_update refuses that downgrade). Raises OSError
    when a record cannot be read."""
    pending = {record.split("@", 1)[0] for path in (MOVE_MARKER, PROMOTION_MARKER) for record in _read_names(path)}
    return sorted(pending | _watchdog_clears())


#: An update to a worker that cannot read those records: no copy move or tunnel
#: promotion starts while it runs. (monotonic time it was set; whether its
#: updater started), or None. Docker holds the rest: the updater carries
#: orchestrator.DOWNGRADE_LABEL, so the hold outlives this process and a start
#: whose answer was lost (_downgrade_running).
_downgrade: tuple[float, bool] | None = None
#: How long a hold stands on its own before its updater is known to exist.
DOWNGRADE_START_SECONDS = 120


def _unfinished_replacements() -> list[str]:
    """Shared tunnels a replacement left with copies under a name before 3.4.0
    did not use: its backup name (promoted, copies not all moved yet) or its
    staged one. No record says so, and the heartbeat of this worker finishes
    them (_replace_restarting_tunnels); a worker from 3.4.0 or older does not.
    Docker not answering is not "none": then every shared tunnel is named."""
    try:
        client = orchestrator._get_client()
        found = client.containers.list(all=True, filters={"label": [f"{LABEL_MANAGED}=true"]})
        names = set()
        for tunnel in found:
            pid = _labels(tunnel).get(LABEL_PROXY, "")
            if not pid.isdigit() or not _is_shared(tunnel, int(pid)):
                continue
            final = shared_tunnel_name(int(pid), _own_key(tunnel))
            name = str(tunnel.name)
            if name in (_replacement_backup_name(final, tunnel), final + STAGED_SUFFIX) and _members(client, tunnel):
                names.add(final)
        return sorted(names)
    except Exception as exc:  # noqa: BLE001 - unread is not "none"
        logger.warning("Could not list the shared tunnels: %s", type(exc).__name__)
        return [f"{TUNNEL_PREFIX}p*"]


def hold_changes_for_downgrade() -> list[str]:
    """Stop new copy moves and tunnel promotions, unless one is half done: then name them, and hold nothing.

    Half done is a recorded one, any change running now on a proxy (it holds
    the proxy's lock, and may be between two records: a tunnel promoted, its
    copies not moved yet), or one such a change left unfinished
    (_unfinished_replacements). So the hold is set only while no change runs,
    and a change that starts after it is refused at its first record, before
    it moved anything (_record_pair). Raises OSError when a record cannot be
    read, and holds nothing then either."""
    global _downgrade
    taken: list[threading.Lock] = []
    # The guard too: a proxy's first change cannot make its lock meanwhile.
    with _deploy_locks_guard:
        try:
            busy = []
            for pid, lock in sorted(_deploy_locks.items()):
                if lock.acquire(blocking=False):
                    taken.append(lock)
                else:
                    busy.append(shared_tunnel_name(pid))
            if busy:
                return busy
            # Under every proxy's lock: no change can leave one meanwhile.
            unfinished = _unfinished_replacements()
            if unfinished:
                return unfinished
            with _held_lock:
                pending = half_done_changes()
                if not pending:
                    _downgrade = (time.monotonic(), False)
                return pending
        finally:
            for lock in taken:
                lock.release()


def downgrade_started(started: bool | None) -> None:
    """Whether the hold's updater started (Docker now holds it), was refused
    (nothing to wait for), or None: the start got no answer, so it may still
    start, and the hold stands a start window from now."""
    global _downgrade
    with _held_lock:
        _downgrade = None if started is False else (time.monotonic(), bool(started))


def _downgrade_starting(hold: tuple[float, bool] | None) -> bool:
    """Whether ``hold``'s updater may not exist yet, or its start is still on its way."""
    if hold is None or hold[1]:
        return False
    return orchestrator._self_update_lock.locked() or time.monotonic() - hold[0] < DOWNGRADE_START_SECONDS


def _downgrade_running() -> bool | None:
    """Whether an update to a worker that cannot read the change records still
    runs, or None when Docker cannot say.

    Docker is asked every time, not only while this worker holds one: the
    updater outlives a restart of this worker, and a start whose answer was
    lost (a timeout, a gateway error) may still have made it. Asked outside
    _held_lock, which every marker write takes: a slow answer holds up only
    this change."""
    global _downgrade
    with _held_lock:
        hold = _downgrade
    if _downgrade_starting(hold):
        return True
    try:
        updater = orchestrator._get_client().containers.get(orchestrator.UPDATER_NAME)
        running = (updater.labels or {}).get(orchestrator.DOWNGRADE_LABEL) == "true" and (
            updater.status == "running" or _start_may_follow(updater)
        )
    except NotFound:
        running = False  # it removes itself when done (remove=True)
    except Exception as exc:  # noqa: BLE001 - unread is not "none runs"
        logger.warning("Could not read the self-update helper's state: %s", type(exc).__name__)
        return True if hold is not None else None
    if not running:
        with _held_lock:
            if _downgrade is hold:  # not one set meanwhile
                _downgrade = None
    return running


def _start_may_follow(updater: Any) -> bool:
    """Whether a "created" updater may still be started: made within the start
    window, by Docker's own clock, so a restart of this worker does not forget
    it. One older, or of unknown age, was never started, pulls nothing, and stays
    "created" for good."""
    if updater.status != "created":
        return False
    made = orchestrator._docker_epoch((getattr(updater, "attrs", None) or {}).get("Created"))
    return made is not None and time.time() - made < DOWNGRADE_START_SECONDS


def _refuse_during_downgrade(name: str) -> None:
    """Refuse a copy move or tunnel promotion of ``name`` while a downgrade may run.

    Not under _held_lock (_downgrade_running); _record_pair checks again under
    it for a hold set meanwhile."""
    running = _downgrade_running()
    if running is None:
        raise ProxyTunnelError(t("err.proxy_tunnel.update_state_unread", name=name))
    if running:
        raise ProxyTunnelError(t("err.proxy_tunnel.downgrade_running", name=name))


def _write_names(path: str, names: set[str]) -> None:
    """Replace the marker at ``path`` with ``names``, on disk before it returns. Raises OSError."""
    tmp = f"{path}.tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        fh.write("".join(f"{n}\n" for n in sorted(names)))
        fh.flush()
        os.fsync(fh.fileno())
    os.replace(tmp, path)
    # And the rename itself, or a power cut can bring the old list back. A
    # failure raises (_sync_folder): a stop or a deploy is acknowledged only
    # once its record is on disk. The marker already holds the new list, so a
    # retry that finds it there flushes the folder again (_flush_unchanged).
    _sync_folder(path)


#: What a folder flush answers on a filesystem that cannot flush a folder at
#: all (some network and VM shared folders). It always will, and nothing more
#: can be done there, so the rename stands as written and is logged once, as
#: PostgreSQL's fsync_fname does. Any other error (EIO) means the rename may be
#: lost, and raises.
_NO_FOLDER_FLUSH = frozenset({errno.EINVAL, errno.ENOTSUP, errno.EOPNOTSUPP, errno.EBADF})
_no_folder_flush_logged: set[str] = set()


class _NotFlushed(OSError):
    """The marker holds the new list, but its folder could not be flushed: the rename may not survive a power cut."""


def _sync_folder(path: str) -> None:
    """Flush the folder of the marker at ``path``, so its last rename survives a power cut. Raises _NotFlushed."""
    folder_path = os.path.dirname(path) or "."
    folder = None
    try:
        # Opened inside the mapping too: the rename is already done, so a folder
        # that cannot be opened (EMFILE) is one that was not flushed, never a
        # write that failed (a stop goes ahead on _NotFlushed, see _stop).
        folder = os.open(folder_path, os.O_RDONLY)
        os.fsync(folder)
    except OSError as exc:
        if exc.errno not in _NO_FOLDER_FLUSH:
            raise _NotFlushed(exc.errno, f"the data folder could not be flushed: {exc.strerror or exc}") from None
        if folder_path not in _no_folder_flush_logged:
            _no_folder_flush_logged.add(folder_path)
            logger.warning(
                "The filesystem of %s cannot flush a folder (%s); markers are written without it", folder_path, exc
            )
    finally:
        if folder is not None:
            # A close error (EINTR) after the fsync undoes no flush, and the fd is gone either way.
            with contextlib.suppress(OSError):
                os.close(folder)


def _recorded_containers() -> dict[str, str]:
    try:
        return dict(line.split("@", 1) for line in _read_names(CONTAINER_MARKER) if "@" in line)
    except OSError as exc:
        logger.warning("Could not read the saved proxied container IDs: %s", exc)
        return {}


def _saved_container(name: str, container_id: str) -> bool:
    """Save ``container_id`` as the copy ``name`` and read it back: whether it was saved."""
    _record_container(name, container_id)
    return _recorded_containers().get(name) == container_id


def _record_container(name: str, container_id: str | None) -> None:
    """Save the container ID of ``name``, or with None drop it (the copy was removed)."""
    try:
        with _held_lock:
            records = _read_names(CONTAINER_MARKER)
            kept = {entry for entry in records if not entry.startswith(f"{name}@")}
            if container_id is not None:
                _write_names(CONTAINER_MARKER, kept | {f"{name}@{container_id}"})
            elif kept != records:
                _write_names(CONTAINER_MARKER, kept)
    except OSError as exc:
        # The deploy, move or removal has committed. A lost or stale record makes
        # later moves ask for approval (or skip), so it is safe to report success.
        logger.warning("Could not save the container ID of %s: %s", name, exc)


def _forget_container(name: str) -> None:
    _record_container(name, None)


def _flush_unchanged(path: str) -> None:
    """For a write that finds the marker already says so: flush its folder anyway.

    The write that said so may not have flushed it, in this process or in one
    before a restart, so the retry is acknowledged only once it is on disk. No
    marker means no rename to flush."""
    if os.path.exists(path):
        _sync_folder(path)


def held() -> set[str]:
    """The earners recorded as stopped, including pending watchdog checks. Raises OSError when the marker exists
    but cannot be read: an empty answer then would restart every stopped copy.

    A trip hold the disk has not taken yet (_trips_unrecorded) counts too, read
    first: a beat writes it to disk before it drops it from memory."""
    unrecorded = set(_trips_unrecorded)
    return {name.removesuffix(_WATCHDOG_CLEAR_SUFFIX) for name in _read_names(HELD_MARKER)} | unrecorded


def _watchdog_clears() -> set[str]:
    return {
        name.removesuffix(_WATCHDOG_CLEAR_SUFFIX)
        for name in _read_names(HELD_MARKER)
        if name.endswith(_WATCHDOG_CLEAR_SUFFIX)
    }


def tripped_copies() -> set[str]:
    """The earners a tunnel watchdog trip held (TRIPPED_MARKER, or _trips_unrecorded). Raises OSError as held() does."""
    with _held_lock:
        return _read_names(TRIPPED_MARKER) | _watchdog_clears() | _trips_unrecorded


def _clear_trip_record(name: str, *, strict: bool = False) -> None:
    """Drop ``name`` from TRIPPED_MARKER once its hold is cleared: the copy's own Start,
    deploy or removal. One left behind only keeps the cap from starting it (fail closed)."""
    _trips_unrecorded.discard(name)
    try:
        if name in (trips := _read_names(TRIPPED_MARKER)):
            _write_names(TRIPPED_MARKER, trips - {name})
    except OSError as exc:
        if strict:
            raise
        logger.warning("Could not clear the watchdog hold of %s: %s", name, exc)


def _hold_for_trip(name: str) -> None:
    """Hold ``name`` for a trip of its tunnel: stopped, and recorded as the watchdog's, both strict."""
    try:
        _set_held(name, True, strict=True)
    except ProxyTunnelError:
        with _held_lock:
            # Kept in memory: the beats write both records and stop it (_record_unrecorded_trips).
            _trips_unrecorded.add(name)
        raise
    with _held_lock:
        try:
            names = _read_names(TRIPPED_MARKER)
            if name in names:
                _flush_unchanged(TRIPPED_MARKER)  # the write that said so may not be on disk yet
            else:
                _write_names(TRIPPED_MARKER, names | {name})
            pending = name + _WATCHDOG_CLEAR_SUFFIX
            stops = _read_names(HELD_MARKER)
            if pending in stops:
                _write_names(HELD_MARKER, stops - {pending})
        except OSError as exc:
            # Held, but maybe nothing on disk says by a trip: a beat writes it (_record_unrecorded_trips).
            _trips_unrecorded.add(name)
            raise ProxyTunnelError(
                t("err.proxy_tunnel.could_not_record_left", name=name, stopped="yes", exc=exc)
            ) from None


def _trip_held(name: str) -> bool:
    """Whether a trip holds ``name``: memory first, so a record the disk cannot
    read hides no trip kept there. Raises OSError as tripped_copies() does."""
    return name in _trips_unrecorded or name in tripped_copies()


def _record_unrecorded_trips() -> set[str]:
    """Write the holds and trip records _hold_for_trip could not (_trips_unrecorded). A failure waits for the next beat.

    The names whose records are written now. They stay in memory until the
    beat confirms their copies are stopped (_status): a stop Docker refuses
    is retried from memory, whatever the records read like then."""
    recorded: set[str] = set()
    with _held_lock:
        for name in sorted(_trips_unrecorded):
            try:
                stopped = _read_names(HELD_MARKER)
                if name in stopped:
                    _flush_unchanged(HELD_MARKER)
                else:
                    _write_names(HELD_MARKER, stopped | {name})
                names = _read_names(TRIPPED_MARKER)
                if name in names:
                    _flush_unchanged(TRIPPED_MARKER)
                else:
                    _write_names(TRIPPED_MARKER, names | {name})
            except OSError as exc:
                logger.warning("Could not record the watchdog hold of %s: %s", name, exc)
            else:
                recorded.add(name)
    return recorded


def _drop_cleared_trips() -> None:
    """Drop the trip records whose hold was cleared: a Start or deploy that
    cleared the stop but not the record (logged, _clear_trip_record) left the
    cap refusing a copy its owner runs. A hold always goes on disk before its
    trip record (_hold_for_trip, _record_unrecorded_trips), so one without its
    hold, on disk or in memory, holds nothing. A failure waits for the next beat."""
    with _held_lock:
        try:
            trips = _read_names(TRIPPED_MARKER)
            if not trips:
                return
            holds = {name.removesuffix(_WATCHDOG_CLEAR_SUFFIX) for name in _read_names(HELD_MARKER)}
            kept = trips & (holds | _trips_unrecorded)
            if kept != trips:
                _write_names(TRIPPED_MARKER, kept)
        except OSError as exc:
            logger.warning("Could not drop the cleared watchdog holds: %s", exc)


def _created_key(name: str, previous: str, container_id: str) -> str:
    return f"{name}@{previous}@{container_id}"


def _record_pair(path: str, name: str, previous: str, container_id: str, *, phase: str = "") -> None:
    # The first record of a tunnel promotion or copy move is refused while a
    # downgrade may run: nothing of it was changed yet. Its later records never
    # are, or a move would stop half done; nor is one recovery writes again for
    # a change already recorded. A promotion asks Docker here; a move asked
    # before it made its clone (_clone_into), which a refusal here, if its
    # removal failed, would leave unrecorded.
    first = path == PROMOTION_MARKER or (path == MOVE_MARKER and phase == "created")
    if first:
        with contextlib.suppress(OSError):  # unread: a first, and the write below raises
            first = not any(line.startswith(f"{name}@") for line in _read_names(path))
    if first and path == PROMOTION_MARKER:
        _refuse_during_downgrade(name)
    with _held_lock:
        if first and _downgrade is not None:
            # Once Docker said none runs, no hold is left (_downgrade_running):
            # this one was set since (hold_changes_for_downgrade, under this lock).
            raise ProxyTunnelError(t("err.proxy_tunnel.downgrade_running", name=name))
        try:
            records = _read_names(path)
            records = {line for line in records if not line.startswith(f"{name}@")}
            key = _created_key(name, previous, container_id)
            _write_names(path, records | {f"{key}@{phase}" if phase else key})
        except OSError as exc:
            raise ProxyTunnelError(t("err.proxy_tunnel.could_not_record_created_container", name=name)) from exc


def _record_created(name: str, previous: str, container_id: str) -> None:
    _record_pair(CREATED_MARKER, name, previous, container_id)


def _move_record(name: str) -> tuple[str, str, str, str]:
    markers = [key for key in _read_names(MOVE_MARKER) if key.startswith(f"{name}@")]
    fields = markers[0].split("@") if len(markers) == 1 else []
    if len(fields) not in (3, 4):
        raise RecoveryConflict(t("err.proxy_tunnel.recovery_skipped_move_record_cannot", name=name))
    _, old_id, clone_id, *phases = fields
    return markers[0], old_id, clone_id, phases[0] if phases else ""


def _flush_move_commit() -> None:
    with _held_lock:
        _flush_unchanged(MOVE_MARKER)


def _move_ids_are_absent(client: Any, old_id: str, clone_id: str) -> bool:
    return (
        old_id != clone_id
        and bool(re.fullmatch(r"[0-9a-f]{64}", old_id))
        and bool(re.fullmatch(r"[0-9a-f]{64}", clone_id))
        and _get(client, old_id) is None
        and _get(client, clone_id) is None
    )


def _forget_removed_copy(name: str) -> None:
    with _held_lock:
        # Gone: no beat writes its trip hold back, whatever the disk does below.
        _trips_unrecorded.discard(name)
    _set_held(name, False)
    _forget_container(name)
    with _held_lock:
        try:
            records = _read_names(MOVE_MARKER)
            kept = {record for record in records if not record.startswith(f"{name}@")}
            if kept == records:
                return
            if (
                not {name, name + _WATCHDOG_CLEAR_SUFFIX} & _read_names(HELD_MARKER)
                and name not in _read_names(TRIPPED_MARKER)
                and not any(key.startswith(f"{name}@") for key in _read_names(CONTAINER_MARKER))
            ):
                _write_names(MOVE_MARKER, kept)
        except OSError as exc:
            logger.warning("Could not clear the removed move of %s: %s", name, exc)


def _committed_move(client: Any, name: str, clone: Any, original: Any) -> str | None:
    """The phase of a named, verified clone whose original can no longer be the copy."""
    if clone is None or original is None or original.status not in ("exited", "dead", "removing"):
        return None
    try:
        if _get(client, name + STAGED_SUFFIX) is not None:
            return None
        _, old_id, clone_id, phase = _move_record(name)
    except (OSError, RecoveryConflict, DockerException, requests.exceptions.RequestException):
        return None
    if (
        old_id != clone_id
        and original.id == old_id
        and clone.id == clone_id
        and (phase == "committed" or (phase == "started-and-ready" and _going(original)))
    ):
        return phase
    return None


def _forget_created(name: str, previous: str, container_id: str) -> None:
    _set_id(CREATED_MARKER, _created_key(name, previous, container_id), False)


def _created_by_deploy(holder: Any, previous: str = "none") -> bool:
    return _created_key(str(holder.name), previous, str(holder.id)) in _read_names(CREATED_MARKER)


def _aside_is_copy(holder: Any, aside: Any) -> bool:
    """An unfinished redeploy can restore its old copy only over the replacement it created."""
    return (
        not _going(aside)
        and _created_by_deploy(holder, str(aside.id))
        and (str(aside.id) in _read_names(KEPT_MARKER) or _recorded_failed(holder))
    )


def _require_resolved_deploy(holder: Any, aside: Any | None) -> None:
    """Refuse to touch a name holder that an interrupted deploy cannot identify."""
    name = str(holder.name)
    previous = str(aside.id) if aside is not None else "none"
    if (aside is not None or _recorded_failed(holder)) and not _created_by_deploy(holder, previous):
        raise RecoveryConflict(t("err.proxy_tunnel.recovery_skipped_deploy_record_cannot", name=name))


def _committed_aside(holder: Any, aside: Any) -> bool:
    """Whether ``aside`` is the old earner of a redeploy of ``holder`` that went through.

    Its IDs are recorded (CREATED_MARKER), the old earner is no longer kept as
    the copy (_commit cleared KEPT_MARKER) and ``holder`` is no failed deploy's:
    only Docker's refused removal left it. Raises OSError when a record cannot
    be read."""
    return (
        _created_by_deploy(holder, str(aside.id))
        and str(aside.id) not in _read_names(KEPT_MARKER)
        and not _recorded_failed(holder)
    )


def _committed_leftover(client: Any, member: Any) -> bool:
    """Whether ``member`` is the old earner a committed redeploy left aside.

    It never moves: it stays where it is until _settle_replaced retires it,
    once the copy runs in a ready tunnel. Any other aside is the copy's own
    problem, and refuses the move (_require_settled_deploy)."""
    name = str(member.name)
    canonical = name.removesuffix(orchestrator.REPLACED_SUFFIX)
    if canonical == name or not _is_aside_of(member, canonical):
        return False
    holder = _get(client, canonical)
    return holder is not None and _committed_aside(holder, member)


def _going(container: Any | None) -> bool:
    """Gone, or past return: Docker never starts or renames a container it is removing or left dead."""
    return container is None or getattr(container, "status", "") in ("removing", "dead")


def _new_key(name: str, container_id: str) -> str:
    """The NEW_MARKER record of the container ``container_id`` under ``name``: Docker names never hold an ``@``."""
    return f"{name}@{container_id}"


def _recorded_failed(container: Any) -> bool:
    """Whether ``container`` is a deploy's that failed or never said it went through.

    One a failed deploy recorded (FAILED_MARKER), one under a name whose first
    deploy is still recorded (NEW_MARKER), or the container such a record was
    bound to. Raises OSError when a marker cannot be read."""
    cid, name = str(getattr(container, "id", "")), str(getattr(container, "name", ""))
    new = _read_names(NEW_MARKER)
    return cid in _read_names(FAILED_MARKER) or name in new or _new_key(name, cid) in new


def _set_failed(container_id: str, on: bool) -> bool:
    """Record, or forget, a failed deploy's replacement. A failure is logged only. Whether it was done."""
    return _set_id(FAILED_MARKER, container_id, on)


def _set_kept(container_id: str, on: bool, *, strict: bool = False) -> bool:
    """Record, or forget, an old earner a redeploy moves aside. ``strict`` raises ProxyTunnelError on a failure."""
    return _set_id(KEPT_MARKER, container_id, on, strict=strict)


def _set_new(name: str, on: bool, *, strict: bool = False) -> bool:
    """Record, or forget, a first deploy of the copy ``name``. ``strict`` raises ProxyTunnelError on a failure."""
    return _set_id(NEW_MARKER, name, on, strict=strict)


def _bind_new(name: str, container_id: str) -> None:
    """Bind the record of a dead first deploy of ``name`` to ``container_id``, what it left. ProxyTunnelError when it cannot.

    The record still says that container is not the copy, but no longer
    whatever holds the name: a replacement whose deploy then fails to clear it
    is never taken for a failed first deploy and removed."""
    with _held_lock:
        try:
            keys = _read_names(NEW_MARKER)
            _write_names(NEW_MARKER, (keys - {name}) | {_new_key(name, container_id)})
        except OSError as exc:
            raise ProxyTunnelError(t("err.proxy_tunnel.could_not_record_deploy_disk", exc=exc)) from None


def _set_id(path: str, key: str, on: bool, *, strict: bool = False) -> bool:
    with _held_lock:
        try:
            keys = _read_names(path)
            if (key in keys) == on:
                _flush_unchanged(path)
                return True
            _write_names(path, keys | {key} if on else keys - {key})
            return True
        except OSError as exc:
            if strict:
                raise ProxyTunnelError(t("err.proxy_tunnel.could_not_record_deploy_disk", exc=exc)) from None
            logger.warning("Could not update %s for %s: %s", os.path.basename(path), key[:40], exc)
            return False


def _set_held(name: str, on: bool, *, strict: bool = False, rewrite: bool = False, strict_trip: bool = False) -> None:
    """Record or clear a stop. ``strict`` raises when it cannot be done.

    A stop that is not recorded is undone by the next heartbeat, and a copy
    started while still recorded is never restarted after a reboot, so a stop
    and a start are both strict. A removal is not: its container is gone.
    ``rewrite`` writes the marker even when it already says so: the proof a
    deploy takes that it can clear the stop once its earner runs.
    """
    with _held_lock:
        try:
            names = _read_names(HELD_MARKER)
            pending = name + _WATCHDOG_CLEAR_SUFFIX
            flush_trip = None
            clear_trip_first = not on and strict and name in names and (strict_trip or pending in names)
            if clear_trip_first:
                # If this worker dies after clearing the trip marker, the held
                # record still says who stopped the copy. Its final write
                # clears that reason and the hold together.
                if name in _read_names(TRIPPED_MARKER):
                    try:
                        if pending in names:
                            _flush_unchanged(HELD_MARKER)
                        else:
                            _write_names(HELD_MARKER, names | {pending})
                    except _NotFlushed as exc:
                        raise OSError(str(exc)) from exc  # the clear has not started
                    names.add(pending)
                try:
                    _clear_trip_record(name, strict=True)
                except _NotFlushed as exc:
                    flush_trip = exc
            if (name in names) == on and not rewrite and (on or pending not in names):
                _flush_unchanged(HELD_MARKER)
            else:
                _write_names(HELD_MARKER, names | {name} if on else names - {name, pending})
            if not on and not clear_trip_first:
                _clear_trip_record(name)
            if flush_trip is not None:
                raise flush_trip
        except OSError as exc:
            if not on and isinstance(exc, _NotFlushed):
                # The stop is cleared on disk, only not flushed yet, and the
                # Start goes on (_clear_held_for_start): a trip kept in memory
                # goes with it, or a beat would write it back and stop the copy.
                _trips_unrecorded.discard(name)
            if strict:
                stopped = "yes" if on else "no"
                if isinstance(exc, _NotFlushed):
                    raise _RecordNotFlushed(
                        t("err.proxy_tunnel.could_not_record_good", name=name, stopped=stopped, exc=exc)
                    ) from None
                raise ProxyTunnelError(
                    t("err.proxy_tunnel.could_not_record_left", name=name, stopped=stopped, exc=exc)
                ) from None
            logger.warning("Could not clear the stop of %s: %s", name, exc)


def _age_seconds(container: Any) -> float:
    """Seconds since the container was created; 0 when Docker does not say."""
    raw = str((getattr(container, "attrs", None) or {}).get("Created") or "")
    return _seconds_since(raw)


def _seconds_since(raw: str) -> float:
    try:
        timestamp = datetime.fromisoformat(re.sub(r"(\.\d{6})\d+", r"\1", raw).replace("Z", "+00:00"))
        return (datetime.now(UTC) - timestamp).total_seconds()
    except (TypeError, ValueError):
        return 0.0


class ProxyTunnelError(RuntimeError):
    """A proxied copy could not be set up; the message is safe to show."""

    def __init__(self, message: str, status_code: int = 409) -> None:
        super().__init__(message)
        self.status_code = status_code


class _RecordNotFlushed(ProxyTunnelError):
    """A stop or start is in the marker, but its folder could not be flushed (_NotFlushed)."""


class RecoveryConflict(ProxyTunnelError):
    """Docker's name holder cannot be tied to the unfinished operation."""


class _MoveCommitPending(ProxyTunnelError):
    """The worker could not persist the decision to retire the original."""


class CopyNotRunning(ProxyTunnelError):
    """In-place Restart refused a stopped copy before taking any action."""


class TunnelTripped(ProxyTunnelError):
    """A start that is nobody's Start (the traffic cap's) refused: the copy's tunnel
    watchdog stopped it, and only the owner's Start may run it again."""


class _MoveCommittedTrip(TunnelTripped):
    """A source trip detected after the clone became the copy."""


class _StartUnanswered(Exception):  # noqa: N818 - not an error: a start still settling
    """A heartbeat start Docker did not answer: ``settle()`` waits for it and then
    reads the tunnel's run again (_start_in_ready_run), under the proxy's lock."""

    def __init__(self, name: str, settle: Any) -> None:
        super().__init__(f"Docker did not answer the start of {name}")
        self.settle = settle


def tunnel_image() -> str:
    """The pinned tunnel image this worker uses.

    ``CASHPILOT_TUNNEL_IMAGE`` lets an operator (or a test rig) point at a
    mirror, but only with an exact tag or a digest: a floating tag would let
    the image change under a running worker.
    """
    override = (os.getenv("CASHPILOT_TUNNEL_IMAGE") or "").strip()
    if override:
        if "@sha256:" in override:
            return override
        tag = override.rsplit(":", 1)[1] if ":" in override.rsplit("/", 1)[-1] else ""
        if tag.lower() in _FLOATING_TAGS:
            raise ProxyTunnelError(t("err.proxy_tunnel.cashpilot_tunnel_image_give_exact", override=repr(override)))
        return override
    current = version.current()
    # An unversioned build reports "dev", or "latest" when it was dispatched
    # without a version; neither names a tunnel image anyone published.
    if current == version.UNKNOWN or current.lower().removeprefix("v") in _FLOATING_TAGS:
        raise ProxyTunnelError(t("err.proxy_tunnel.worker_development_build_has_no"))
    return f"{TUNNEL_REPOSITORY}:{current.removeprefix('v')}"


def tunnel_name(slug: str, proxy_id: int) -> str:
    """A legacy tunnel: one per copy, from workers older than the shared tunnel."""
    return f"{TUNNEL_PREFIX}{slug}-p{proxy_id}"


def shared_tunnel_name(proxy_id: int, slug: str | None = None) -> str:
    """The one tunnel every copy through ``proxy_id`` on this worker joins, or with
    ``slug`` the routed service's own tunnel through it."""
    return f"{TUNNEL_PREFIX}p{proxy_id}" + (f"-{slug}" if slug else "")


def shared_label(proxy_id: int, slug: str | None = None) -> str:
    """What names the tunnel inside the tunnel (its tailnet host name)."""
    return f"{slug}-p{proxy_id}" if slug else f"p{proxy_id}"


def earner_name(slug: str, proxy_id: int) -> str:
    return f"{CONTAINER_PREFIX}{slug}-p{proxy_id}"


_URL_USERINFO = re.compile(r"([a-zA-Z][a-zA-Z0-9+.-]*://)[^/\s'\"]*@")


def redact(text: str, secrets: list[str] | tuple[str, ...] = ()) -> str:
    """Strip URL credentials and any known secret value from a message."""
    out = _URL_USERINFO.sub(r"\1", str(text))
    for secret in secrets:
        if secret:
            out = out.replace(secret, "***")
            out = out.replace(quote(secret, safe=""), "***")
    return out


def resolve_proxy_ip(host: str) -> str:
    """The proxy's IPv4 address, resolved here so the sidecar does no DNS before the tunnel is up."""
    try:
        return str(ipaddress.IPv4Address(host))
    except ValueError:
        pass
    try:
        infos = socket.getaddrinfo(host, None, family=socket.AF_INET, type=socket.SOCK_STREAM)
    except (socket.gaierror, UnicodeError) as exc:
        raise ProxyTunnelError(
            t("err.proxy_tunnel.cannot_resolve_proxy_host_worker", host=repr(host), exc=exc)
        ) from None
    for info in infos:
        return str(info[4][0])
    raise ProxyTunnelError(t("err.proxy_tunnel.proxy_host_has_no_ipv4", host=repr(host)))


#: Every file cp-tunnel reads. A rewrite writes them all, the ones the new
#: settings do not use as empty files, so nothing of the old settings (a login
#: server, a host) is left for cp-tunnel to pick up.
SECRET_KEYS = (
    "kind",
    "own_ip",
    "auth_key",
    "exit_node",
    "hostname",
    "login_server",
    "proxy_host",
    "proxy_ip",
    "proxy_port",
    "proxy_scheme",
    "proxy_auth",
    "wg_conf",
    "wg_peer_pub",
    "wg_address",
    "wg_mtu",
    "wg_dns",
    "settings",
)


def secret_files(proxy: dict[str, Any], own_ip: str | None, label: str) -> dict[str, str]:
    """The files written into the sidecar's secret volume, one value per file.

    ``settings`` is a digest of everything but ``own_ip``, so a start can tell
    whether the proxy was edited since the tunnel last read its files.
    """
    return _with_digest(_secret_files(proxy, own_ip, label))


def _with_digest(files: dict[str, str]) -> dict[str, str]:
    files = {k: v for k, v in files.items() if k != "settings"}
    digest_of = {k: v for k, v in files.items() if k not in ("own_ip", "proxy_ip") and v != ""}
    files["settings"] = hashlib.sha256(json.dumps(digest_of, sort_keys=True).encode()).hexdigest()
    return files


def _ts_hostname(label: str) -> str:
    return re.sub(r"[^a-z0-9-]", "-", f"cashpilot-{label}".lower())[:63]


def _secret_files(proxy: dict[str, Any], own_ip: str | None, label: str) -> dict[str, str]:
    kind = proxy.get("kind")
    if kind not in PROXY_KINDS:
        raise ProxyTunnelError(t("err.proxy_tunnel.unknown_proxy_type", kind=repr(kind)), status_code=400)
    files = {"kind": kind, "own_ip": own_ip or ""}
    if kind == "tailscale":
        if not proxy.get("auth_key") or not proxy.get("exit_node"):
            raise ProxyTunnelError(t("err.proxy_tunnel.tailscale_proxy_needs_auth_key"), status_code=400)
        files["auth_key"] = str(proxy["auth_key"])
        files["exit_node"] = str(proxy["exit_node"])
        files["hostname"] = _ts_hostname(label)
        if proxy.get("login_server"):
            files["login_server"] = str(proxy["login_server"])
        return files
    if kind == "wireguard":
        try:
            wg = vpn_config.parse_wireguard(str(proxy.get("wg_config") or ""))
        except vpn_config.VpnConfigError as exc:
            # Ours, and it names a key or a line, never a value.
            raise ProxyTunnelError(str(exc), status_code=400) from None
        # The server's address is resolved here, and again before each start
        # (refresh_proxy_ip): wg_conf holds no Endpoint, cp-tunnel adds it.
        files["proxy_host"] = wg.endpoint_host
        files["proxy_ip"] = resolve_proxy_ip(wg.endpoint_host)
        files["proxy_port"] = str(wg.endpoint_port)
        files["wg_conf"] = wg.setconf()
        files["wg_peer_pub"] = wg.peer_public_key
        files["wg_address"] = wg.address
        files["wg_mtu"] = str(wg.mtu)
        files["wg_dns"] = wg.dns
        return files
    host = str(proxy.get("host") or "").strip()
    port = int(proxy.get("port") or 0)
    if not host or not 1 <= port <= 65535:
        raise ProxyTunnelError(t("err.proxy_tunnel.proxy_needs_host_port_between"), status_code=400)
    files["proxy_host"] = host
    files["proxy_ip"] = resolve_proxy_ip(host)
    files["proxy_port"] = str(port)
    # tun2proxy dials the address resolved above, so the sidecar never needs DNS
    # outside the tunnel. The URL is put together in cp-tunnel from these parts,
    # so a start can swap in a fresh address without the credentials.
    files["proxy_scheme"] = "socks5" if kind == "socks5" else "http"
    files["proxy_auth"] = proxy_auth(str(proxy.get("username") or ""), str(proxy.get("password") or ""))
    return files


def _file_secrets(files: dict[str, str]) -> list[str]:
    """What a tunnel's own files give away: the Tailscale key, the proxy login,
    and the keys in a WireGuard wg_conf. For files read back from a tunnel,
    where no proxy definition is at hand."""
    return [
        files.get("auth_key", ""),
        *_auth_secrets(files.get("proxy_auth", "")),
        *vpn_config.secret_values(files.get("wg_conf", "")),
    ]


def _auth_secrets(auth: str) -> list[str]:
    """What a proxy_auth value (``user:password@``, URL-encoded) gives away."""
    password = auth.rstrip("@").partition(":")[2]
    return [v for v in (auth, password, unquote(password)) if v]


def proxy_auth(username: str, password: str) -> str:
    """The ``user:password@`` part of the proxy URL, percent-encoded, or empty."""
    if not (username or password):
        return ""
    return f"{quote(username, safe='')}:{quote(password, safe='')}@"


def _read_secret_file(container: Any, name: str) -> str | None:
    """One file of a sidecar's secret volume; works on a stopped container."""
    try:
        return _read_secret_file_or_raise(container, name)
    except Exception:  # noqa: BLE001 - unreadable: nothing to refresh
        return None


def _read_secret_file_or_raise(container: Any, name: str) -> str | None:
    """As _read_secret_file, but None only for a file that is not there; any
    other failure raises. A SOCKS tunnel, for one, has no Tailscale files."""
    try:
        stream, _ = container.get_archive(f"{SECRET_DIR}/{name}")
    except NotFound:
        return None
    with tarfile.open(fileobj=io.BytesIO(b"".join(stream))) as tar:
        member = tar.next()
        handle = tar.extractfile(member) if member is not None else None
        return handle.read().decode().strip() if handle is not None else None


def refresh_proxy_ip(container: Any) -> None:
    """Resolve the proxy host again before a start, so a provider that moved its
    gateway to a new address does not leave the copy dialing the old one.

    A host that no longer resolves stops the start: the old address may belong
    to someone else by now, and cp-tunnel would hand it the proxy login."""
    host = _read_secret_file_or_raise(container, "proxy_host")
    if not host:
        return
    fresh = resolve_proxy_ip(host)
    if fresh != _read_secret_file(container, "proxy_ip"):
        container.put_archive(SECRET_DIR, _secret_tar({"proxy_ip": fresh}))
        logger.info("The proxy of %s moved to a new address; the tunnel will use it", container.name)


def _secret_tar(files: dict[str, str]) -> bytes:
    """A tar of the files, owned by root and readable by root only.

    Root in the sidecar has no CAP_DAC_OVERRIDE, so the files must be owned by
    uid 0 to be readable at all.
    """
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tar:
        for name, value in files.items():
            data = value.encode()
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = 0o400
            info.uid = info.gid = 0
            info.mtime = int(time.time())
            tar.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def _secret_values(proxy: dict[str, Any]) -> list[str]:
    """What a message must never show: the secret fields, and each private or
    preshared key of a WireGuard file on its own, as setconf writes them too."""
    found = [str(proxy.get(k) or "") for k in ("password", "auth_key", "username")]
    return found + vpn_config.secret_values(str(proxy.get("wg_config") or ""))


#: The service label of a throwaway Test tunnel.
TEST_SLUG = "proxy-test"


def secret_mount() -> Mount:
    """The tunnel's settings volume: anonymous, removed with the tunnel."""
    return Mount(SECRET_DIR, None, type="volume")


def sidecar_kwargs(
    name: str, slug: str, proxy_id: int | None, network: str | None, hostname: str, tunnel_for: str | None = None
) -> dict[str, Any]:
    """Everything the sidecar is created with. No secret appears here.

    ``tunnel_for`` names the service whose copy the tunnel carries.

    No tunnel gets a restart policy. Docker would start one again on its own
    (after a crash, a reboot or a daemon restart), and a new run's namespace
    has its interface and default route before cp-tunnel's first command
    loads the drop-all table: an earner starting into it in that moment
    sends from the box's own address. Without one, only the worker starts a
    tunnel, under the proxy's lock, which every earner start also holds, and
    an earner starts only after reading that the run is ready
    (_start_in_ready_run). So no earner ever starts into a run nobody proved.
    The heartbeat starts a tunnel that is down while a copy in it should run
    (_start_down_tunnel), and its copies once it is ready.

    Older workers gave every tunnel ``unless-stopped``, and the worker cannot
    take it away: the socket proxy refuses a container update on purpose
    (docs/security-defaults.md). A shared tunnel that still has it is replaced
    instead, by the first deploy, start or heartbeat that can
    (_restarts_by_itself), and no earner starts in it until then. The same
    holds for an isolated tunnel v3.2.1 made without its own resolver
    (_lacks_inner_dns, _replaced_before_use). Nor in a
    legacy pair's tunnel, which keeps it: the pair moves into the shared
    tunnel when its copy must start (_start_legacy, _replace_restarting_tunnels).

    A Test tunnel left behind by a worker that died during the test does not
    come back either: sweep_test_tunnels removes it.
    """
    labels = {
        LABEL_MANAGED: "true",
        LABEL_ROLE: ROLE_TUNNEL,
        LABEL_SERVICE: slug,
        LABEL_DEPLOYED_BY: "worker",
    }
    if proxy_id is not None:
        labels[LABEL_PROXY] = str(proxy_id)
    if tunnel_for:
        labels[LABEL_TUNNEL_FOR] = tunnel_for
    return {
        "image": tunnel_image(),
        "name": name,
        "labels": labels,
        "network": network,
        # The isolated bridge's resolvers, as every earner on it gets them: its
        # rules refuse the daemon's LAN resolver. None on the default bridge.
        "dns": orchestrator.container_dns(network),
        "hostname": hostname,
        "cap_drop": ["ALL"],
        "cap_add": ["NET_ADMIN"],
        "devices": ["/dev/net/tun"],
        "privileged": False,
        "security_opt": ["no-new-privileges:true"],
        "pids_limit": 64,
        "read_only": True,
        "tmpfs": {"/run": "size=8m,mode=0755"},
        # An anonymous volume as a Mount, never as volumes=[SECRET_DIR]: docker-py
        # writes that as a Binds entry with no source, and Docker 29 brings such
        # a container back from a daemon restart as "get: no such volume", for
        # good. The Mount form comes back with its files.
        "mounts": [secret_mount()],
        "init": True,
        "sysctls": {
            "net.ipv6.conf.all.disable_ipv6": "1",
            "net.ipv6.conf.default.disable_ipv6": "1",
            # DNS sent to Docker's resolver is redirected into the tunnel and
            # keeps a loopback source until it is rewritten; see cp-tunnel.
            "net.ipv4.conf.all.route_localnet": "1",
        },
        "restart_policy": {"Name": "no"},
        # tun2proxy runs at warn, so this log holds errors, never the sites the
        # earner reaches; the bound keeps even a noisy failure off the box disk.
        "log_config": {"type": "json-file", "config": {"max-size": "1m", "max-file": "2"}},
        "detach": True,
    }


def _wait_ready(container: Any, timeout: float = READY_TIMEOUT) -> dict[str, Any]:
    """Wait for /run/ready; returns the probe result {"ip", "country"}."""
    deadline = time.monotonic() + timeout
    fenced = False
    while time.monotonic() < deadline:
        container.reload()
        if container.status not in ("running", "created", "restarting"):
            break
        if container.status == "running":
            if not fenced:
                # Its bridge address exists only now: the fence lets it reach a
                # proxy or exit node on one of the owner's own exits (lan_fence.tunnel_allows).
                fenced = True
                lan_fence.tunnel_started()
            code, out = container.exec_run(["cat", "/run/ready"], demux=False)
            if code == 0 and out:
                try:
                    result = json.loads(out.decode().strip().splitlines()[-1])
                except (ValueError, IndexError):
                    result = None
                if isinstance(result, dict) and _is_ip(result.get("ip")):
                    return {"ip": str(result["ip"]), "country": str(result.get("country") or "")}
        time.sleep(1)
    tail = ""
    with contextlib.suppress(Exception):  # the log is only a hint
        raw = container.logs(tail=5)
        tail = raw.decode("utf-8", "replace") if isinstance(raw, bytes) else str(raw)
    reason = " ".join(tail.split())[-300:]
    raise ProxyTunnelError(
        t("err.proxy_tunnel.tunnel_did_not_reach_internet", timeout=int(timeout))
        + (f" Tunnel log: {reason}" if reason else "")
    )


def _ready_with_gate(client: Any, container: Any) -> dict[str, Any]:
    """_wait_ready, and for an isolated tunnel a gate that still runs after it.

    An inner's /run/ready outlives its gate: one that went down during the
    wait leaves a ready file and no way out."""
    try:
        # The wait reads the tunnel too, so a failed read there is a tunnel that
        # did not come up, and the callers' rollback must run for it as well.
        exit_info = _wait_ready(container)
        gate_up = not is_isolated(container) or _gate_running(client, container)
    except (DockerException, requests.exceptions.RequestException) as exc:
        # Unread is down: the callers undo a change on ProxyTunnelError only. A
        # stalled daemon or a restarted socket proxy fails as requests, not APIError.
        logger.warning("Could not read the tunnel or gate of %s: %s", container.name, redact(str(exc)))
        gate_up = False
    if not gate_up:
        raise ProxyTunnelError(t("err.proxy_tunnel.tunnel_did_not_reach_internet", timeout=int(READY_TIMEOUT)))
    return exit_info


def _is_ip(value: Any) -> bool:
    """cp-probe keeps only IP characters of what an echo site answered, so an
    error page can still come through as "e"; only a real address counts."""
    try:
        ipaddress.ip_address(str(value or ""))
    except ValueError:
        return False
    return True


def _remove_quietly(
    container: Any, stop_timeout: int = SIDECAR_STOP_SECONDS, *, volumes: bool = True, stop: bool = True
) -> None:
    # A failed stop is no reason to keep the container; the removal is what matters.
    if stop:
        with contextlib.suppress(Exception):
            container.stop(timeout=stop_timeout)
    secrets_volume = secret_env.volume_of(container)
    with contextlib.suppress(NotFound):
        container.remove(force=True, v=volumes)
    # A proxied copy's credentials volume (app/secret_env.py) is a named one, which v leaves.
    # It goes even when the data volumes stay: each deploy makes a new one, so nothing
    # reuses it, and Docker refuses to remove it while another container still uses it.
    if secrets_volume:
        secret_env.remove_volume(container.client, secrets_volume)
    if tag := _labels(container).get(LABEL_GATE):
        # An isolated tunnel's gate and network go with it: nothing else uses them.
        _drop_gate(orchestrator._get_client(), tag)


# ---------------------------------------------------------------------------
# Isolated tunnels
# ---------------------------------------------------------------------------
#
# A copy that holds NET_ADMIN or NET_RAW could rewrite or bypass a firewall in
# its own namespace (it could flush nft, or send raw frames past it), so it
# never joins one that holds a tunnel's firewall. Its tunnel container (the
# one the earner joins, which the rest of this module treats as any tunnel)
# runs cp-inner and sits only on an internal macvlan network with no parent:
# Docker gives it a dummy interface that drops everything sent to it, so that
# network reaches neither the host, nor its LAN, nor any other container. The
# one other container on it is the tunnel's gate, a cp-tunnel with its
# firewall in its own namespace, which forwards what arrives from the copy
# into the proxy and nowhere else. Whatever the copy does to its own
# namespace, its packets reach the gate or nothing.
#
# The gate is made fresh, from the tunnel's own settings files, every time
# the tunnel starts (_gate_up), and goes with it (_remove_quietly). Both carry
# LABEL_GATE's tag, and the gate and the network are named after it, so a
# rename of the tunnel (staged, retired) never loses them.

#: On an isolated tunnel: the tag of its gate and network.
LABEL_GATE = "cashpilot.gate"
#: On a gate: the tag of the tunnel it serves.
LABEL_GATE_OF = "cashpilot.gate-of"
#: The service label of every gate.
GATE_SLUG = "proxy-gate"
#: The key of a copy's own isolated tunnel (never shared with another copy):
#: the service's slug plus this.
ISOLATED_SUFFIX = ".own"
#: The exit status cp-tunnel and cp-inner end with when cp-watch tripped.
TRIP_EXIT = 86
#: The resolver an isolated tunnel is created with, the same one cp-inner
#: sends lookups to (its DNS_TARGET). With no resolver of its own, an engine
#: before 25.0.5 forwards a lookup from an internal network through the host
#: when the host's resolver is a loopback address (CVE-2024-29018), from the
#: box's own address. With one set, an older engine forwards from the
#: container's namespace, which leads only to the gate, even after a copy with
#: NET_ADMIN flushed cp-inner's rules; a fixed engine (25.0.5, 26.0.0 and later,
#: 23.0.11) does not forward for a container on an internal network at all.
INNER_DNS = "1.1.1.1"


def gate_name(tag: str) -> str:
    """The gate's container name, and its network's. Under TUNNEL_PREFIX, so it counts as a tunnel."""
    return f"{TUNNEL_PREFIX}gate-{tag}"


def is_isolated(tunnel: Any | None) -> bool:
    return bool(_labels(tunnel).get(LABEL_GATE))


def needs_isolation(cap_add: Any, devices: Any = None) -> bool:
    """Whether an earner with these capabilities and devices runs only in an isolated tunnel."""
    caps = {str(c).upper().removeprefix("CAP_") for c in cap_add or []}
    return bool(caps & PROXIED_ISOLATED_CAPS) or bool(devices)


def _member_needs_isolation(member: Any) -> bool:
    hc = (getattr(member, "attrs", None) or {}).get("HostConfig") or {}
    return needs_isolation(hc.get("CapAdd"), hc.get("Devices"))


def _gate_of(client: Any, tunnel: Any) -> Any | None:
    tag = _labels(tunnel).get(LABEL_GATE)
    gate = _get(client, gate_name(tag)) if tag else None
    return gate if gate is not None and _labels(gate).get(LABEL_GATE_OF) == tag else None


def _exited_tripped(container: Any | None) -> bool:
    state = ((getattr(container, "attrs", None) or {}).get("State") or {}) if container is not None else {}
    # A dead one (a removal Docker could not finish) keeps the exit it ended with.
    return getattr(container, "status", "") in ("exited", "dead") and state.get("ExitCode") == TRIP_EXIT


def _exited_killed(container: Any | None) -> bool:
    """Whether a sidecar ended some way cp-tunnel did not choose: a kill, an out-of-memory,
    a crash. It traps SIGTERM and exits 0, or 86 after a trip, and exit 1 is a failure
    with no /run/tripped. Any other exit can come after cp-watch wrote that file."""
    state = ((getattr(container, "attrs", None) or {}).get("State") or {}) if container is not None else {}
    code = state.get("ExitCode")
    return getattr(container, "status", "") in ("exited", "dead") and code not in (None, 0, 1, TRIP_EXIT)


def tripped(client: Any, tunnel: Any | None) -> bool:
    """Whether cp-watch stopped this tunnel (or its gate): its firewall changed, or it left from the box's own IP."""
    if tunnel is None:
        return False
    return _exited_tripped(tunnel) or (is_isolated(tunnel) and _exited_tripped(_gate_of(client, tunnel)))


def _hold_others_if_tripped(client: Any, tunnel: Any | None, chosen: str | None) -> None:
    """Before a tripped ``tunnel`` runs again for copy ``chosen``: hold and stop every other copy in it.

    A deploy or a Start of one copy is no Start of the others, and the
    heartbeat, which holds them (_hold_tripped), may not have seen the trip yet.
    With no ``chosen`` (a migration, which is nobody's Start) every copy is held."""
    if not tripped(client, tunnel):
        return
    _hold_others(client, tunnel, chosen)


def _source_tripped(client: Any, source: Any, *, live_gate_id: str | None = None) -> bool:
    """The last watchdog state of ``source``, a tunnel copies just moved out of.

    When no copy left in it should run, it is stopped first, an isolated one's
    gate too: a stopped tunnel can trip no more, so this read is the last, and
    its caller can remove it on this answer. One with a copy that should still
    run (a move that failed put it back) is only read. One that cannot be
    stopped or read counts as tripped. So does an isolated one's gate seen
    up and then gone, or gone while its inner ran: it never showed how it
    stopped."""
    try:
        source.reload()
        isolated = is_isolated(source)
        # Each read of the gate counts: a trip one read shows is kept when the
        # gate is gone by the next.
        gate = _gate_of(client, source) if isolated else None
        if live_gate_id is not None and getattr(gate, "id", None) != live_gate_id:
            return True  # the gate seen before stopping the inner never showed a clean exit
        ran = getattr(source, "status", "") in _LIVE
        # Read each sidecar before any stop of ours: one that has to kill it
        # leaves no exit 86, so only its own read that found no /run/tripped
        # first makes that kill no trip. The copies left before this read.
        # A gate can still run beside an inner already stopped (_finish_staged).
        found, unread, clean = False, False, set()
        for sidecar in (source, gate):
            if sidecar is None or getattr(sidecar, "status", "") != "running":
                continue
            seen = _trip_file(sidecar)
            found, unread = found or seen is True, unread or seen is None
            if seen is False:
                clean.add(sidecar.id)
        stopped = held()
        if not any(str(m.name) not in stopped and not _committed_leftover(client, m) for m in _members(client, source)):
            # One that will not stop could still trip before its removal, which
            # would take the trip with it: it counts as tripped, as a failed read.
            if getattr(source, "status", "") in _LIVE:
                with contextlib.suppress(DockerException, requests.exceptions.RequestException):
                    source.stop(timeout=SIDECAR_STOP_SECONDS)
            _stop_gate(client, source)
            source.reload()
            last = _gate_of(client, source) if isolated else None
            # Paused, restarting or removing shows no exit: it never stopped as far as Docker says.
            settled = ("exited", "created", "dead")
            if getattr(source, "status", "") not in settled or (
                last is not None and getattr(last, "status", "") not in settled
            ):
                logger.warning("%s did not stop after its copies moved; holding them as for a trip", source.name)
                return True
        else:
            source.reload()  # its state now, not as it was before the members were read
            last = _gate_of(client, source) if isolated else None
            # One that still runs shows no exit: its /run/tripped read above is
            # all there is, and one it could not read is not ruled out.
            if unread:
                logger.warning("Could not read %s for a trip after its copies moved; holding them", source.name)
                return True
        if found or _exited_tripped(gate) or _exited_tripped(source) or _exited_tripped(last):
            return True
        if any(_exited_killed(c) and getattr(c, "id", None) not in clean for c in (gate, source, last)):
            logger.warning("%s or its gate was killed and never showed how it stopped; holding its copies", source.name)
            return True
        # A gate seen up, or missing beside an inner that ran (_gate_up makes it
        # first), and gone by the last read never showed how it stopped.
        if isolated and (
            (gate is None and ran)
            or (
                getattr(gate, "status", "") not in ("", "exited", "created", "dead")
                and getattr(last, "id", None) != getattr(gate, "id", None)
            )
        ):
            logger.warning("The gate of %s went before it was seen stopped; holding its copies", source.name)
            return True
        # The isolated inner can trip while Docker answers about its gate.
        if isolated:
            source.reload()
            return _exited_tripped(source) or (_exited_killed(source) and source.id not in clean)
        return False
    except Exception as exc:  # noqa: BLE001 - not known is tripped (fail closed)
        logger.warning("Could not stop or read %s after the move: %s", source.name, redact(str(exc)))
        return True


def _held_by_watchdog(name: str) -> bool:
    """Whether a trip holds ``name``. Not known counts as held (fail closed)."""
    try:
        return name in tripped_copies()
    except OSError:
        return True


def _hold_moved_if_tripped(
    client: Any, source: Any, new: Any, moved: list[str], exempt: str | None, *, live_gate_id: str | None = None
) -> bool:
    """A trip of ``source``, before or during a move, holds and stops the copies
    that moved from it to ``new``, and no other copy there. Whether it tripped.

    ``exempt`` is the copy an owner's Start is for, which runs whatever tripped.
    Never a deploy's own copy: its hold stays until the deploy succeeds (_deploy
    clears it once its new earner runs), or a deploy that fails later would leave
    it running past the trip. Nor the cap's, whose Start is nobody's."""
    trip = _source_tripped(client, source, live_gate_id=live_gate_id)
    if trip:
        _hold_and_stop([m for m in _members(client, new) if str(m.name) in moved and str(m.name) != exempt])
    return trip


def _hold_and_stop(members: list[Any]) -> None:
    """Hold every one of ``members`` for a trip, then stop the ones that run.

    A hold or a stop that fails never skips the others: each is tried, each
    failure logged, and the first raised once all were. A copy whose stop
    failed keeps its hold, so nothing starts it again but its owner."""
    first: Exception | None = None
    for member in members:
        try:
            _hold_for_trip(str(member.name))
        except Exception as exc:  # noqa: BLE001 - raised below, once every copy was tried
            logger.warning("Could not hold %s after its tunnel tripped: %s", member.name, redact(str(exc)))
            first = first or exc
    for member in members:
        if getattr(member, "status", "") in _LIVE:
            try:
                member.stop(timeout=orchestrator._get_stop_timeout(_labels(member).get(LABEL_SERVICE) or ""))
            except Exception as exc:  # noqa: BLE001 - raised below, once every copy was tried
                logger.warning("Could not stop %s after its tunnel tripped: %s", member.name, redact(str(exc)))
                first = first or exc
    if first is not None:
        raise first


def _hold_others(client: Any, tunnel: Any, chosen: str | None) -> None:
    """Hold and stop every copy in ``tunnel`` but ``chosen`` (every one when None)."""
    _hold_and_stop([m for m in _members(client, tunnel) if str(m.name) != chosen])


def _gate_running(client: Any, tunnel: Any) -> bool:
    gate = _gate_of(client, tunnel)
    return gate is not None and getattr(gate, "status", "") == "running"


def _drop_gate(client: Any, tag: str) -> None:
    gate = _get(client, gate_name(tag))
    if gate is not None and _labels(gate).get(LABEL_GATE_OF) == tag:
        with contextlib.suppress(Exception):
            gate.stop(timeout=SIDECAR_STOP_SECONDS)
        with contextlib.suppress(NotFound):
            gate.remove(force=True, v=True)
    with contextlib.suppress(Exception):
        net = client.networks.get(gate_name(tag))
        if (net.attrs.get("Labels") or {}).get(LABEL_GATE_OF) == tag:
            net.remove()


def _gate_network(client: Any, tag: str) -> Any:
    name = gate_name(tag)
    try:
        net = client.networks.get(name)
    except NotFound:
        # No parent: Docker gives an internal macvlan network a dummy one, which
        # drops what it is sent. The host has no address on it, and a macvlan
        # child never reaches its parent's host: the copy reaches the gate only.
        return client.networks.create(
            name,
            driver="macvlan",
            internal=True,
            labels={LABEL_MANAGED: "true", LABEL_DEPLOYED_BY: "worker", LABEL_GATE_OF: tag},
        )
    if (net.attrs.get("Labels") or {}).get(LABEL_GATE_OF) != tag:
        raise ProxyTunnelError(t("err.proxy_tunnel.network_named_cashpilot_did_not", name=name))
    return net


# A failed new gate whose stop could not be confirmed, keyed by its inner ID.
_failed_gates: dict[str, str] = {}
# Retry these watchdog stops without removing their gates. None means Docker
# has not identified the gate yet. A new gate invalidates that pending stop.
_pending_gate_stops: dict[str, str | None] = {}


def _retire_failed_gate(gate: Any) -> bool:
    """Stop a failed gate and remove it only once Docker confirms an ordinary exit."""
    with contextlib.suppress(Exception):
        gate.stop(timeout=SIDECAR_STOP_SECONDS)
    try:
        gate.reload()
        exit_code = ((gate.attrs or {}).get("State") or {}).get("ExitCode")
        if gate.status in ("exited", "dead") and exit_code == TRIP_EXIT:
            return True  # leave the watchdog evidence for its inner
        if gate.status not in ("created", "exited", "dead"):
            return False  # it can still trip while it runs
        gate.remove(v=True)
    except NotFound:
        pass
    return True


def _retry_failed_gate(client: Any, tunnel: Any, gate_id: str) -> None:
    try:
        gate = _get(client, gate_id)
        tag = _labels(tunnel).get(LABEL_GATE)
        if gate is None or _labels(gate).get(LABEL_GATE_OF) != tag or _retire_failed_gate(gate):
            _failed_gates.pop(tunnel.id, None)
    except (DockerException, requests.exceptions.RequestException) as exc:
        logger.warning("Could not retire the failed gate for %s: %s", tunnel.name, type(exc).__name__)


def _retry_failed_gates(client: Any, tunnels: list[Any], found_ids: set[str]) -> None:
    pending = _failed_gates.keys() | _pending_gate_stops.keys()
    for tid in pending - found_ids:
        # An orphaned gate and network are handled by _sweep_gates.
        with contextlib.suppress(DockerException, requests.exceptions.RequestException):
            if _get(client, tid) is None:
                _failed_gates.pop(tid, None)
                _pending_gate_stops.pop(tid, None)
    for tunnel in tunnels:
        pid = _labels(tunnel).get(LABEL_PROXY, "")
        if tunnel.id not in pending or not pid.isdigit():
            continue
        lock = _deploy_lock(int(pid))
        if not lock.acquire(blocking=False):
            continue
        try:
            if tunnel.id in _pending_gate_stops:
                _retry_watchdog_gate_stop(client, tunnel, _pending_gate_stops[tunnel.id])
            if gate_id := _failed_gates.get(tunnel.id):
                _retry_failed_gate(client, tunnel, gate_id)
        finally:
            lock.release()


def _gate_up(
    client: Any, tunnel: Any, *, keep_trip: bool = False, retry_gate: str | None = None, cap_copy: str | None = None
) -> None:
    """Before an isolated ``tunnel`` starts: a new gate on its settings, ready, and its address in the tunnel.

    Nothing for a tunnel that is not isolated. The tunnel must be stopped: the
    gate's address it reads (gate_ip) is written here. An ordinary startup
    failure removes the gate and leaves the tunnel down. A new watchdog trip
    is retained for the heartbeat to hold its copies.

    ``keep_trip`` checks the previous gate after stopping it and keeps it
    if the watchdog tripped. An owner retry may replace the specific gate
    identified by ``retry_gate`` whose trip the worker has already seen."""
    tag = _labels(tunnel).get(LABEL_GATE)
    if not tag:
        return
    secrets: list[str] = []
    # A Docker error here, the read of the settings just written included, is a
    # gate that could not start, as one below is: the caller rolls back to the
    # old settings on it (_in_place), never mistakes it for a broken tunnel.
    try:
        files = {key: _read_secret_file_or_raise(tunnel, key) or "" for key in SECRET_KEYS}
        files["gate"] = "1"
        secrets = _file_secrets(files)
        old = _get(client, gate_name(tag))
        if old is not None:
            if _labels(old).get(LABEL_GATE_OF) != tag:
                raise ProxyTunnelError(t("err.proxy_tunnel.container_named_cashpilot_did_not", final=gate_name(tag)))
            preserve_trip = keep_trip and old.id != retry_gate
            try:
                old.stop(timeout=SIDECAR_STOP_SECONDS)
                if preserve_trip:
                    old.reload()
            except (DockerException, requests.exceptions.RequestException):
                if cap_copy is None:
                    raise
                _hold_copies_and_stop_gate(client, tunnel, cap_copy)
                raise TunnelTripped(f"{cap_copy}: {t('fleet.copy.tripped')}", 409) from None
            if preserve_trip:
                if cap_copy is not None and (_exited_tripped(old) or _exited_killed(old) or old.status in _LIVE):
                    # A killed gate took its /run with it. Keep the gate and hold the copy.
                    _hold_copies_and_stop_gate(client, tunnel, cap_copy)
                    raise TunnelTripped(f"{cap_copy}: {t('fleet.copy.tripped')}", 409)
                if _exited_tripped(old):
                    raise ProxyTunnelError(
                        t("err.proxy_tunnel.gate_could_not_start", detail=f"{old.name} tripped its watchdog")
                    )
            old.remove(force=True, v=True)
        net = _gate_network(client, tag)
        network = orchestrator.container_network("bridge")
        kwargs = sidecar_kwargs(gate_name(tag), GATE_SLUG, None, network, hostname=_hostname(gate_name(tag)))
        kwargs.pop("detach")
        kwargs["labels"][LABEL_GATE_OF] = tag
        kwargs["sysctls"]["net.ipv4.ip_forward"] = "1"
        gate = client.containers.create(**kwargs)
        _pending_gate_stops.pop(tunnel.id, None)
    except ProxyTunnelError:
        raise
    except Exception as exc:
        detail = orchestrator.proxy_refusal(exc) or str(exc)
        raise ProxyTunnelError(redact(t("err.proxy_tunnel.gate_could_not_start", detail=detail), secrets)) from None
    try:
        net.connect(gate)
        if not gate.put_archive(SECRET_DIR, _secret_tar(files)):
            raise ProxyTunnelError(t("err.proxy_tunnel.could_not_hand_gate_settings"))
        gate.start()
        _wait_ready(gate)
        gate.reload()
        nets = ((gate.attrs or {}).get("NetworkSettings") or {}).get("Networks") or {}
        address = str((nets.get(gate_name(tag)) or {}).get("IPAddress") or "")
        if not _is_ip(address):
            raise ProxyTunnelError(t("err.proxy_tunnel.gate_got_no_address"))
        if not tunnel.put_archive(SECRET_DIR, _secret_tar({"gate_ip": address})):
            raise ProxyTunnelError(t("err.proxy_tunnel.could_not_hand_gate_address"))
    except Exception as exc:
        try:
            if not _retire_failed_gate(gate):
                _failed_gates[tunnel.id] = gate.id
                logger.warning("Could not confirm %s stopped; will retry", gate_name(tag))
        except Exception as cleanup:  # noqa: BLE001 - the next heartbeat retries the cleanup
            _failed_gates[tunnel.id] = gate.id
            logger.warning("Could not remove the gate %s: %s", gate_name(tag), redact(str(cleanup), secrets))
        if isinstance(exc, ProxyTunnelError):
            raise ProxyTunnelError(redact(str(exc), secrets), exc.status_code) from None
        detail = orchestrator.proxy_refusal(exc) or str(exc)
        raise ProxyTunnelError(redact(t("err.proxy_tunnel.gate_could_not_start", detail=detail), secrets)) from None


def _sweep_gates(client: Any) -> None:
    """Remove a gate whose tunnel is gone (a worker that died between the two), with its network."""
    try:
        gates = client.containers.list(all=True, filters={"label": [f"{LABEL_GATE_OF}"]})
        tags = {_labels(c).get(LABEL_GATE) for c in client.containers.list(all=True, filters={"label": [LABEL_GATE]})}
    except Exception:  # noqa: BLE001 - the next heartbeat looks again
        return
    for gate in gates:
        tag = _labels(gate).get(LABEL_GATE_OF)
        if tag and tag not in tags and _age_seconds(gate) >= STAGED_STALE_SECONDS:
            # One that cannot go never stops the heartbeat: the next one tries again.
            try:
                _drop_gate(client, tag)
            except Exception as exc:  # noqa: BLE001
                logger.warning("Could not remove the orphan gate %s: %s", gate_name(tag), redact(str(exc)))
    # A gate network whose tunnel and gate are both gone (a worker that died
    # between creating it and creating the tunnel). Not a young one, which a
    # deploy may be filling.
    gated = {_labels(g).get(LABEL_GATE_OF) for g in gates}
    try:
        networks = client.networks.list(filters={"label": [LABEL_GATE_OF]})
    except Exception:  # noqa: BLE001 - the next heartbeat looks again
        return
    for net in networks:
        attrs = getattr(net, "attrs", None) or {}
        tag = (attrs.get("Labels") or {}).get(LABEL_GATE_OF)
        if (
            tag
            and tag not in tags
            and tag not in gated
            and net.name == gate_name(tag)
            and _age_seconds(net) >= STAGED_STALE_SECONDS
        ):
            with contextlib.suppress(Exception):
                net.remove()


def _get(client: Any, name: str) -> Any | None:
    try:
        return client.containers.get(name)
    except NotFound:
        return None


def start_sidecar(
    client: Any,
    name: str,
    slug: str,
    proxy_id: int | None,
    proxy: dict[str, Any] | None,
    own_ip: str | None,
    hostname: str | None = None,
    *,
    label: str | None = None,
    files: dict[str, str] | None = None,
    tunnel_for: str | None = None,
    deadline: float | None = None,
    isolated: bool = False,
) -> tuple[Any, dict[str, Any]]:
    """Create, provision and start a tunnel, then wait for its exit. Removed on any failure.

    ``isolated`` makes it an isolated tunnel, with a gate ("Isolated tunnels").

    ``label`` names the tunnel on the tailnet (``cashpilot-<label>``).
    ``files`` hands over settings already read from another tunnel (the
    migration of a legacy pair), instead of building them from ``proxy``.
    ``deadline`` (a deploy's, time.monotonic()) bounds the image pull, which
    has no overall timeout of its own (orchestrator._pull_until).
    """
    network = orchestrator.container_network("bridge")
    if files is None:
        if label is None:
            label = f"{slug}-p{proxy_id}" if proxy_id is not None else slug
        files = secret_files(proxy or {}, own_ip, label)
    # Files read from another tunnel (a migration) carry the password only
    # inside proxy_auth, so its decoded form is redacted too.
    secrets = [*_secret_values(proxy or {}), *_file_secrets(files)]
    image = tunnel_image()
    if deadline is not None:
        if (refused := orchestrator._pull_until(client, image, deadline)) is not None:
            logger.warning("Could not pull %s: %s (trying the local copy)", image, refused)
    else:
        try:
            client.images.pull(image)
        except APIError as exc:
            logger.warning("Could not pull %s: %s (trying the local copy)", image, exc)
    kwargs = sidecar_kwargs(name, slug, proxy_id, network, hostname=hostname or _hostname(name), tunnel_for=tunnel_for)
    kwargs.pop("detach")
    if isolated:
        # On its gate's network only, and needing no tunnel device of its own.
        tag = uuid.uuid4().hex[:12]
        kwargs.update(network=_gate_network(client, tag).name, dns=[INNER_DNS], devices=[])
        kwargs["labels"][LABEL_GATE] = tag
        files = {**files, "role": "inner"}
    try:
        container = client.containers.create(**kwargs)
    except Exception:
        if isolated:
            _drop_gate(client, tag)
        raise
    try:
        if not container.put_archive(SECRET_DIR, _secret_tar(files)):
            raise ProxyTunnelError(t("err.proxy_tunnel.could_not_hand_proxy_settings"))
        _gate_up(client, container)
        container.start()
        exit_info = _ready_with_gate(client, container)
    except Exception as exc:
        _remove_quietly(container, SIDECAR_STOP_SECONDS)
        if isinstance(exc, ProxyTunnelError):
            raise ProxyTunnelError(redact(str(exc), secrets), exc.status_code) from None
        detail = orchestrator.proxy_refusal(exc) or str(exc)
        raise ProxyTunnelError(redact(f"The tunnel could not start: {detail}", secrets)) from None
    return container, exit_info


def _routed_here(slug: str, proxy_id: int) -> bool:
    """Whether ``slug`` is routed through ``proxy_id`` on this worker (app/route_gate.py).

    Raises when the marker cannot be read: "not routed" would put a routed
    earner in the proxy's shared tunnel, beside the other services' earners.
    """
    try:
        return route_gate.routed().get(slug) == int(proxy_id)
    except (OSError, ValueError) as exc:
        raise ProxyTunnelError(t("err.proxy_tunnel.could_not_read_which_services", exc=exc, slug=slug), 503) from None


def copy_name(slug: str, proxy_id: int) -> str | None:
    """The name of the copy of ``slug`` through ``proxy_id`` on this worker, or None. Raises when Docker cannot answer."""
    earner = _get(orchestrator._get_client(), earner_name(slug, proxy_id))
    return earner.name if _is_ours(earner, slug, proxy_id) else None


def routed_copies(slug: str, marked: int | None) -> list[tuple[int, str]]:
    """(proxy id, name) of every routed copy of ``slug`` on this worker, through any proxy.

    A routed copy is an earner in a tunnel of its own. One whose tunnel is gone
    counts only when ``marked`` (the proxy the route mark names) is its proxy:
    _start brings it back in a tunnel of its own then, and in the proxy's
    shared tunnel otherwise. Raises when Docker cannot answer.
    """
    client = orchestrator._get_client()
    found = client.containers.list(
        all=True, filters={"label": [f"{LABEL_SERVICE}={slug}", f"{LABEL_MANAGED}=true", LABEL_PROXY]}
    )
    copies: list[tuple[int, str]] = []
    for earner in found:
        pid = _labels(earner).get(LABEL_PROXY, "")
        if not (_is_earner(earner) and _labels(earner).get(LABEL_SERVICE) == slug and pid.isdigit()):
            continue
        tunnel_id = _tunnel_id_of(earner)
        tunnel = _get(client, tunnel_id) if tunnel_id else None
        if (tunnel is None and marked is not None and int(pid) == int(marked)) or (
            tunnel is not None and _own_key(tunnel) == slug
        ):
            copies.append((int(pid), str(earner.name)))
    return sorted(copies)


def _hostname(name: str) -> str:
    return name.removeprefix(CONTAINER_PREFIX)[:63]


# ---------------------------------------------------------------------------
# Who is whose: earners, shared tunnels and legacy tunnels
# ---------------------------------------------------------------------------


def _labels(container: Any | None) -> dict[str, str]:
    labels = getattr(container, "labels", None) if container is not None else None
    return labels if isinstance(labels, dict) else {}


def _is_ours(container: Any | None, slug: str, proxy_id: int) -> bool:
    """An earner of ``slug`` through ``proxy_id``, or that copy's legacy tunnel."""
    labels = _labels(container)
    return (
        labels.get(LABEL_MANAGED) == "true"
        and labels.get(LABEL_SERVICE) == slug
        and labels.get(LABEL_PROXY) == str(proxy_id)
    )


def _is_tunnel(container: Any | None, proxy_id: int | None = None) -> bool:
    """A proxy's tunnel. Never one deploy_raw made: it sets LABEL_VERSION on every
    container, and a direct deploy once kept any other label it was given (see
    orchestrator.is_tunnel_sidecar)."""
    labels = _labels(container)
    return (
        labels.get(LABEL_MANAGED) == "true"
        and labels.get(LABEL_ROLE) == ROLE_TUNNEL
        and LABEL_VERSION not in labels
        and LABEL_PROXY in labels
        and (proxy_id is None or labels.get(LABEL_PROXY) == str(proxy_id))
    )


def _is_shared(container: Any | None, proxy_id: int | None = None) -> bool:
    """A tunnel the shared-tunnel code made: a proxy's shared one or a routed service's own."""
    return _is_tunnel(container, proxy_id) and _labels(container).get(LABEL_SERVICE) == SHARED_SLUG


def _is_tunnel_for(container: Any | None, proxy_id: int, slug: str | None) -> bool:
    """The proxy's shared tunnel (``slug`` None), or the routed service ``slug``'s own."""
    return _is_shared(container, proxy_id) and _labels(container).get(LABEL_TUNNEL_FOR) == slug


def _own_key(tunnel: Any | None) -> str | None:
    """Whose own tunnel this is: the routed service's slug, or None for a shared one."""
    return _labels(tunnel).get(LABEL_TUNNEL_FOR) or None


def _is_earner(container: Any | None) -> bool:
    labels = _labels(container)
    return labels.get(LABEL_MANAGED) == "true" and LABEL_PROXY in labels and labels.get(LABEL_ROLE) != ROLE_TUNNEL


def _tunnel_id_of(earner: Any) -> str:
    """The id of the container whose namespace the earner lives in, or ""."""
    mode = str(((getattr(earner, "attrs", None) or {}).get("HostConfig") or {}).get("NetworkMode") or "")
    return mode.removeprefix("container:") if mode.startswith("container:") else ""


def _image_of(container: Any) -> str:
    return str(((getattr(container, "attrs", None) or {}).get("Config") or {}).get("Image") or "")


def _members(client: Any, tunnel: Any) -> list[Any]:
    """Every earner (running or not) that lives in ``tunnel``'s namespace."""
    proxy_id = _labels(tunnel).get(LABEL_PROXY, "")
    found = client.containers.list(all=True, filters={"label": [f"{LABEL_MANAGED}=true", f"{LABEL_PROXY}={proxy_id}"]})
    return [c for c in found if _is_earner(c) and _tunnel_id_of(c) == tunnel.id]


def _tunnel_of(client: Any, earner: Any | None, slug: str, proxy_id: int) -> Any | None:
    """The earner's tunnel: the container its NetworkMode names, else the copy's legacy tunnel."""
    if earner is not None and (tid := _tunnel_id_of(earner)):
        found = _get(client, tid)
        if found is not None and _is_tunnel(found, proxy_id):
            return found
    legacy = _get(client, tunnel_name(slug, proxy_id))
    return legacy if _is_ours(legacy, slug, proxy_id) and _is_tunnel(legacy, proxy_id) else None


# ---------------------------------------------------------------------------
# The shared tunnel of a proxy, and moving earners into it
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class _StartApproval:
    selected: str
    expected: dict[str, str]
    grouped: bool = False
    clear_hold: Callable[[], _RecordNotFlushed | None] | None = None
    unless_tripped: bool = False


class StartTargetsChanged(ProxyTunnelError):
    def __init__(self, targets: dict[str, str]):
        super().__init__("Starting this copy requires replacing the listed containers in its shared tunnel.")
        self.targets = targets


def _require_settled_move(client: Any, name: str) -> None:
    """A staged or aside container is never a target the owner can approve."""
    canonical = name.removesuffix(STAGED_SUFFIX).removesuffix(MOVING_SUFFIX).removesuffix(orchestrator.REPLACED_SUFFIX)
    if canonical != name:
        raise RecoveryConflict(
            t("err.proxy_tunnel.recovery_skipped_container_still_holds", canonical=canonical, name=name)
        )
    for suffix in (STAGED_SUFFIX, MOVING_SUFFIX):
        if _get(client, name + suffix) is not None:
            raise RecoveryConflict(
                t("err.proxy_tunnel.recovery_skipped_container_still_holds_2", name=name, value=name + suffix)
            )


def _move_expected(client: Any, member: Any, target: _StartApproval | None) -> str:
    name = str(member.name)
    _require_settled_move(client, name)
    saved = _recorded_containers().get(name, "none") if target is None or not target.grouped else "none"
    expected = target.expected.get(name, saved) if target is not None else saved
    current = orchestrator.deploy_target(client, name)
    orchestrator.require_deploy_target(expected, current)
    orchestrator.require_deploy_target(expected, member)
    _require_settled_deploy(client, member)
    return expected


def _require_settled_deploy(client: Any, member: Any) -> None:
    """A copy whose redeploy is not settled is never moved, nor offered for approval.

    Its old earner aside (KEPT_MARKER may make it the copy) and the recorded
    pair are what the heartbeat settles it by (_settle_replaced). A clone of
    the replacement would match neither."""
    name = str(member.name)
    aside = _get(client, name + orchestrator.REPLACED_SUFFIX)
    _require_resolved_deploy(member, aside)
    # One whose redeploy went through moves, its record with it (_clone_into),
    # or the copy could never start again in an obsolete tunnel.
    if _recorded_failed(member) or (aside is not None and not _committed_aside(member, aside)):
        raise RecoveryConflict(t("err.proxy_tunnel.recovery_skipped_previous_deploy_has", name=name))


def _check_move_targets(
    client: Any, members: list[Any], target: _StartApproval | None, chosen: str | None = None
) -> None:
    members = [m for m in members if not _committed_leftover(client, m)]  # never moved (_move_members)
    if target is None:
        # No Start approves a group: only the copies _move_members moves are
        # checked, so a held one (it stays, but for ``chosen``) never blocks the rest.
        stopped = held()
        members = [m for m in members if str(m.name) not in stopped or str(m.name) == chosen]
    try:
        for member in members:
            _move_expected(client, member, target)
    except orchestrator.DeployTargetChanged:
        if target is None or not members:
            raise
        affected = {str(member.name): member for member in members}
        if target.selected not in affected:
            selected = orchestrator.deploy_target(client, target.selected)
            if selected is None:
                raise
            affected[target.selected] = selected
        if len(affected) == 1:
            raise
        approvals = {}
        for name, member in sorted(affected.items()):
            _require_settled_move(client, name)
            current = orchestrator.deploy_target(client, name)
            orchestrator.require_deploy_target(member.id, current)
            _require_settled_deploy(client, member)
            approvals[_labels(member)[LABEL_SERVICE]] = str(member.id)
        raise StartTargetsChanged(approvals) from None


def _clone_into(
    client: Any,
    member: Any,
    tunnel: Any,
    *,
    target: _StartApproval | None = None,
    cap_start: bool = False,
    source: Any | None = None,
    chosen: str | None = None,
    live_gate_id: str | None = None,
) -> Any | None:
    """Recreate ``member`` inside ``tunnel``'s namespace, from what Docker recorded.

    A container's network namespace is fixed when it is created, so moving an
    earner to another tunnel means a new container. The worker rebuilds it from
    ``inspect`` without contacting the UI. The original is stopped and
    renamed aside, then the clone takes its name and starts in a ready run.
    The move record keeps the clone and original IDs until that start is
    proven and the original is removed. Recovery uses those IDs and phases.

    A member with host devices or a capability that reaches its tunnel's
    firewall (PROXIED_FORBIDDEN_CAPS) is never moved (_refuse_unmovable):
    the worker API gives a proxied copy neither. The clone gets what every
    proxied copy gets, whatever the member recorded: every capability dropped
    but its own CapAdd, and no-new-privileges.

    Callers leave held copies in their original tunnel until their own Start,
    which moves one: its stop is cleared after the clone's checked start and
    before the original goes, so a clear that fails leaves it held and stopped.
    A peer held during a group move stays in the source, and the move returns None.
    """
    member.reload()
    attrs = member.attrs or {}
    cfg = attrs.get("Config") or {}
    hc = attrs.get("HostConfig") or {}
    name = str(member.name)
    expected = _move_expected(client, member, target)
    service = _labels(member).get(LABEL_SERVICE)
    was_running = getattr(member, "status", "") in _LIVE
    # A held copy is moved only by its own Start (callers leave the others).
    holding = name in held()
    try:
        # Whose hold it is, for a clear that only half went through (its trip
        # record refused): a watchdog hold must come back as one.
        watchdog = holding and name in tripped_copies()
    except OSError:
        watchdog = holding  # fail closed
    isolated = is_isolated(tunnel)
    _refuse_unmovable(member, isolated=isolated)
    staged = name + STAGED_SUFFIX
    aside = name + MOVING_SUFFIX
    optional = {
        "entrypoint": cfg.get("Entrypoint"),
        "command": cfg.get("Cmd"),
        "user": cfg.get("User") or None,
        "working_dir": cfg.get("WorkingDir") or None,
        "stop_signal": cfg.get("StopSignal") or None,
        "stop_timeout": cfg.get("StopTimeout"),
        "runtime": hc.get("Runtime") or None,
        "init": hc.get("Init"),
        "pids_limit": hc.get("PidsLimit") or None,
        "mem_limit": hc.get("Memory") or None,
        "mem_reservation": hc.get("MemoryReservation") or None,
        "oom_score_adj": hc.get("OomScoreAdj") or None,
        "cpu_shares": hc.get("CpuShares") or None,
        "log_config": hc.get("LogConfig") or None,
        # Volumes the image declares (an earner may keep its device id in
        # one) go with the copy: a fresh one would make it a new device. So do
        # host folders, which a routed service may keep (proxies.refusal): left
        # behind, it would start empty, as a new node. One entry per
        # destination, as _keep_live_mounts keeps them: a source mounted twice
        # keeps both places.
        "volumes": [
            f"{m['Name'] if m.get('Type') == 'volume' else m['Source']}:{m['Destination']}:"
            f"{'rw' if m.get('RW', True) else 'ro'}"
            for m in attrs.get("Mounts") or []
            if m.get("Destination")
            and (
                (m.get("Type") == "volume" and m.get("Name"))
                or (m.get("Type") == "bind" and str(m.get("Source") or "").startswith("/"))
            )
        ]
        or None,
        # Only into an isolated tunnel, and only /dev/net/tun (_refuse_unmovable).
        "devices": [
            f"{d['PathOnHost']}:{d.get('PathInContainer') or d['PathOnHost']}:{d.get('CgroupPermissions') or 'rwm'}"
            for d in hc.get("Devices") or []
        ]
        if isolated
        else None,
    }
    # Older copies may have inherited NVIDIA settings from their image. A
    # replacement must explicitly hide NVIDIA devices like a fresh deploy.
    environment = [entry for entry in cfg.get("Env") or [] if not entry.upper().startswith(gpu.ENV_PREFIX)]
    environment.extend(f"{key}={value}" for key, value in gpu.VOID_ENV.items())
    run_kwargs = dict(
        image=cfg.get("Image") or _image_of(member),
        name=staged,
        environment=environment,
        labels=dict(cfg.get("Labels") or _labels(member)),
        network_mode=f"container:{tunnel.id}",
        # As orchestrator.deploy_raw does for every proxied copy: every
        # capability dropped, then the member's own CapAdd, which
        # _refuse_unmovable checked against PROXIED_FORBIDDEN_CAPS only (the
        # catalog allowlist gated it when the copy was deployed; a move never
        # adds a capability the copy did not hold). A recorded partial CapDrop is never
        # carried: it would keep Docker's default NET_RAW, which can send
        # frames past the tunnel's firewall. Nor is a recorded
        # seccomp=unconfined or apparmor=unconfined.
        cap_drop=["ALL"],
        cap_add=hc.get("CapAdd") or None,
        security_opt=["no-new-privileges:true"],
        privileged=False,
        # Never started by Docker on its own: see orchestrator.deploy_raw.
        restart_policy={"Name": "no"},
        **{k: v for k, v in optional.items() if v is not None},
    )
    # Before the clone exists: one a refused record leaves behind (its
    # removal can fail) would block this copy's next Start.
    _refuse_during_downgrade(name)
    # The ID from Docker's create answer, recorded before the SDK's inspect:
    # one that times out leaves a clone recover_moves can identify.
    clone_id = orchestrator._create_container_id(client, run_kwargs)
    ids = (name, str(member.id), clone_id)
    try:
        _record_pair(MOVE_MARKER, *ids, phase="created")
        clone = client.containers.get(clone_id)
        orchestrator.require_deploy_target(expected, orchestrator.deploy_target(client, name))
    except Exception:
        # By its ID, never its name. One Docker keeps is settled by the move record.
        with contextlib.suppress(Exception):
            client.api.remove_container(clone_id, force=True, v=False)
        raise
    try:
        with contextlib.suppress(Exception):
            member.stop(timeout=orchestrator._get_stop_timeout(service or ""))
        member.reload()
        if getattr(member, "status", "") not in ("created", "exited", "dead"):
            # Never two of one copy at once: the provider would see one device twice.
            # Proof it is down, not just not running: a paused one can be unpaused.
            raise ProxyTunnelError(t("err.proxy_tunnel.did_not_stop_not_moved", name=name))
        member.rename(aside)
    except Exception:
        _undo_clone(client, clone, member, name, was_running)
        raise
    carried = None
    held_during_move = source_trip = False
    try:
        clone.rename(name)
        _record_pair(MOVE_MARKER, *ids, phase="renamed")
        if source is not None and (name != chosen or cap_start):
            # The original's stop may have taken long enough for the source to trip.
            held_during_move = True  # leave the original stopped if the hold read fails
            source_trip = _trip_seen(client, source, source=True, live_gate_id=live_gate_id) is not False
            if source_trip:
                if cap_start:
                    raise TunnelTripped(f"{name}: {t('fleet.copy.tripped')}", 409)
                _hold_for_trip(name)
            held_during_move = source_trip or (not cap_start and name in held())
        if not held_during_move:
            _started_or_raise(clone, tunnel, service or "")
            # Before the stop is cleared: a record that fails leaves the copy held.
            carried = _carry_redeploy(client, name, str(member.id), clone_id)
    except Exception as exc:
        if carried:
            _set_id(CREATED_MARKER, _created_key(name, carried, clone_id), False)
        if source_trip or _clone_ran_behind_a_trip(client, tunnel, clone) is not False:
            raise _undo_after_a_trip(client, clone, member, name, ids, exc) from exc
        _undo_clone(client, clone, member, name, was_running and not held_during_move)
        try:
            _settle_undone_move(client, name, str(member.id), clone_id)
        except Exception as settle:  # noqa: BLE001 - recover_moves settles the record (_settle_move)
            logger.warning("Could not close the record of the undone move of %s: %s", name, redact(str(settle)))
        raise
    if held_during_move:
        _undo_clone(client, clone, member, name, False)
        try:
            _settle_undone_move(client, name, str(member.id), clone_id)
        except Exception as exc:  # noqa: BLE001 - recover_moves settles the record (_settle_move)
            logger.warning("Could not close the record of the undone move of %s: %s", name, redact(str(exc)))
        return None
    try:
        # Its stop is cleared inside the move, after the clone proved ready and
        # before the original goes (_remove_original).
        clear_hold = target.clear_hold if target is not None and target.selected == name else None
        check_source = cap_start or (target is not None and target.selected == name and target.unless_tripped)
        finished = _finish_copy_move(
            client,
            member,
            clone,
            ids,
            recovery_source_id=_tunnel_id_of(member) if check_source else "",
            clear_hold=(clear_hold or partial(_clear_held_for_start, name, strict_trip=True)) if holding else None,
        )
    except _MoveCommittedTrip:
        raise
    except _MoveCommitPending:
        # Keep both IDs recoverable and stop a clone whose Start could not commit.
        if holding:
            _restore_start_hold(name, watchdog)
            with contextlib.suppress(Exception):
                clone.stop(timeout=orchestrator._get_stop_timeout(service or ""))
        raise
    except ProxyTunnelError as exc:
        # The clone never proved ready, or its stop could not be cleared: the
        # original comes back held. Its stop was not cleared, unless the clear
        # failed past the marker, so this puts back at most that.
        source_tripped = isinstance(exc, TunnelTripped)
        if source_tripped:
            _hold_move_for_trip(name, member, clone)
        elif holding:
            _restore_start_hold(name, watchdog)
        if carried:
            _set_id(CREATED_MARKER, _created_key(name, carried, clone_id), False)
        if _clone_ran_behind_a_trip(client, tunnel, clone) is not False:
            raise _undo_after_a_trip(client, clone, member, name, ids, exc) from None
        _undo_clone(client, clone, member, name, was_running and not source_tripped)
        try:
            # The check may have recorded the clone as the copy already.
            _settle_undone_move(client, name, str(member.id), clone_id)
        except Exception as exc:  # noqa: BLE001 - recover_moves settles the record (_settle_move)
            logger.warning("Could not close the record of the undone move of %s: %s", name, redact(str(exc)))
        raise
    if finished and carried:
        _forget_carried(client, name, carried, str(member.id))
    return clone


def _restore_start_hold(name: str, watchdog: bool) -> None:
    if watchdog:
        try:
            _hold_for_trip(name)
        except ProxyTunnelError as exc:
            logger.warning("Could not restore the watchdog hold of %s: %s", name, exc)
    else:
        _set_held(name, True)


def _settle_undone_move(client: Any, name: str, old_id: str, clone_id: str) -> bool:
    """Close the record of a move that was undone, and save the original as the copy again.

    Only once the original holds the name and nothing else of the move is
    left (no clone, nothing aside or staged): otherwise the record stays for
    recover_moves. Whether it closed it."""
    holder = _get(client, name)
    if (
        holder is None
        or holder.id != old_id
        or old_id == clone_id
        or _get(client, clone_id) is not None
        or _get(client, name + MOVING_SUFFIX) is not None
        or _get(client, name + STAGED_SUFFIX) is not None
    ):
        return False
    if not _saved_container(name, old_id):
        return False  # the record stays, and recovery tries again
    return all(
        _set_id(MOVE_MARKER, key, False)
        for key in _read_names(MOVE_MARKER)
        if key.split("@")[:3] == [name, old_id, clone_id]
    )


def _carry_redeploy(client: Any, name: str, old_id: str, new_id: str) -> str | None:
    """Link the old earner a committed redeploy of ``name`` left aside to ``new_id``, the clone of ``old_id``.

    Written beside the original's link, before the original goes: whichever
    of the two keeps the name, _settle_replaced finds its record, and retires
    the aside once that one runs in a ready tunnel. Returns the aside's ID, or
    None when there is no committed redeploy to carry. ProxyTunnelError when
    the record cannot be written."""
    leftover = _get(client, name + orchestrator.REPLACED_SUFFIX)
    if leftover is None or not _is_aside_of(leftover, name):
        return None
    if not _committed_aside(SimpleNamespace(id=old_id, name=name), leftover):
        return None
    _set_id(CREATED_MARKER, _created_key(name, str(leftover.id), new_id), True, strict=True)
    return str(leftover.id)


def _forget_carried(client: Any, name: str, aside_id: str, old_id: str) -> None:
    """Drop the original's link once the original is gone; its clone's carries the redeploy now.

    Cleanup after the move committed: a failure is logged, never the move's
    result. A link left names a container that is gone, which nothing reads."""
    try:
        if _get(client, old_id) is None:
            _forget_created(name, aside_id, old_id)
    except Exception as exc:  # noqa: BLE001 - the move is done
        logger.warning("Could not drop the old redeploy record of %s: %s", name, redact(str(exc)))


def _stop_quietly(container: Any) -> bool:
    """Stop ``container`` if it runs. Whether Docker confirmed it is down; a stop
    it refuses is logged (its removal kills it)."""
    try:
        container.reload()
        if getattr(container, "status", "") in _LIVE:
            try:
                container.stop(timeout=orchestrator._get_stop_timeout(_labels(container).get(LABEL_SERVICE) or ""))
            except NotFound:
                return True
            except (DockerException, requests.exceptions.RequestException) as exc:
                logger.warning("Could not stop %s: %s", container.name, redact(str(exc)))
            # The stop may have gone through even if Docker's reply was lost.
            container.reload()
        return getattr(container, "status", "") in ("created", "exited", "dead")
    except NotFound:
        return True
    except Exception as exc:  # noqa: BLE001 - a removal follows
        logger.warning("Could not stop %s: %s", container.name, redact(str(exc)))
        return False


def _clone_ran_behind_a_trip(client: Any, tunnel: Any, clone: Any) -> bool | None:
    """Before a failed move drops a clone that ran in ``tunnel``: stop the clone,
    then read whether that tunnel tripped while it ran (_trip_seen). Docker may
    not report it yet: cp-watch writes /run/tripped before the exit 86. False
    for a clone Docker never started."""
    try:
        clone.reload()
    except NotFound:
        pass  # gone already: whether it ran is not known
    except (DockerException, requests.exceptions.RequestException):
        pass
    else:
        if not _ever_started(clone):
            return False
    if not _stop_quietly(clone):
        return None  # the clone can still be running when the watchdog trips
    return _trip_seen(client, tunnel)


#: Recovery passes a move waits for a destination trip file it cannot read.
UNREAD_TRIP_PASSES = 3
_unread_trip_passes: dict[str, int] = {}


def _restorable(original: Any) -> bool:
    """Whether ``original`` is still there to put back: not gone, not being removed."""
    try:
        original.reload()
    except Exception:  # noqa: BLE001 - not known is not there (its clone is kept)
        return False
    return getattr(original, "status", "") not in ("removing", "dead")


def _undo_after_a_trip(
    client: Any, clone: Any, member: Any, name: str, ids: tuple[str, str, str], cause: BaseException
) -> TunnelTripped:
    """Undo a move whose clone ran behind a tunnel that tripped (or may have):
    the copy is held as the watchdog's first and put back stopped. A hold that
    cannot be written leaves the move (clone stopped, or removed when Docker will
    not stop it; original aside) for recover_moves, which holds it before
    anything goes. The error to raise."""
    error = TunnelTripped(f"{name}: {t('fleet.copy.tripped')}", 409)
    try:
        _hold_for_trip(name)
    except ProxyTunnelError as exc:
        logger.warning("Could not record the watchdog hold of %s; recovery settles its move: %s", name, exc)
        # The move record says the hold is owed, so recovery holds the copy
        # before anything else and never starts the clone again, even once
        # the trip it read is gone. A record the disk refuses too leaves the
        # clone stopped until a pass can write one of them.
        recorded = False
        with contextlib.suppress(ProxyTunnelError):
            _record_pair(MOVE_MARKER, *ids, phase="tripped")
            recorded = True
        if not _stop_quietly(clone) and recorded and _restorable(member):
            # Never left running behind the trip: the removal kills it. The
            # original stays aside, stopped, for recovery to hold and put back.
            # Only once the record is on disk (the clone is the last sign of the
            # trip, its destination, a restarted worker could read), and while
            # the original is there to put back.
            try:
                _remove_quietly(clone, 2, volumes=False, stop=False)
            except Exception as exc:  # noqa: BLE001 - recover_moves removes it, held first
                logger.warning("Could not remove the clone of %s after a trip: %s", name, redact(str(exc)))
        error.__cause__ = cause
        return error
    _undo_clone(client, clone, member, name, False)
    try:
        _settle_undone_move(client, name, ids[1], ids[2])
    except Exception as exc:  # noqa: BLE001 - recover_moves settles the record (_settle_move)
        logger.warning("Could not close the record of the undone move of %s: %s", name, redact(str(exc)))
    error.__cause__ = cause
    return error


def _undo_clone(client: Any, clone: Any, member: Any, name: str, was_running: bool) -> None:
    """Remove the clone of a move that failed, then give ``member`` its name back.

    A removal Docker refuses neither hides why the move failed nor skips the
    put back. While the clone still holds the name, the put back's rename is
    refused, and the original stays aside under the move record, which
    recover_moves settles. Once the name is free, the original takes it back.
    """
    try:
        _remove_quietly(clone, 2, volumes=False)
    except Exception as exc:  # noqa: BLE001 - the move record keeps both IDs for recover_moves
        logger.warning("Could not remove the clone of %s after its move failed: %s", name, redact(str(exc)))
    _put_back(client, member, name, was_running)


def _finish_copy_move(
    client: Any,
    original: Any,
    clone: Any,
    ids: tuple[str, str, str],
    *,
    recovery_source_id: str = "",
    clear_hold: Callable[[], _RecordNotFlushed | None] | None = None,
    committed: bool = False,
) -> bool:
    """Commit the checked start and leave the record if Docker keeps the original. Whether the original went.
    ``clear_hold`` clears a held copy when this move is its Start (_remove_original)."""
    try:
        _remove_original(
            client,
            original,
            clone,
            move=ids,
            recovery_source_id=recovery_source_id,
            clear_hold=clear_hold,
            committed=committed,
        )
    except ProxyTunnelError:
        raise
    except Exception as exc:  # noqa: BLE001 - recover_moves retries the removal
        logger.warning("Could not remove %s after it moved: %s", original.name, redact(str(exc)))
        return False
    name, _, clone_id = ids
    try:
        if _recorded_containers().get(name) == clone_id:
            _set_id(MOVE_MARKER, f"{_created_key(*ids)}@original-removed", False)
    except OSError as exc:  # the move is done; recover_moves finishes its record (_settle_move)
        logger.warning("Could not close the move record of %s: %s", name, exc)
    return True


def _refuse_unmovable(member: Any, *, isolated: bool = False) -> None:
    """Refuse to move ``member`` into a tunnel when it holds what a proxied copy never gets.

    The worker API gives a proxied copy no host devices and none of
    PROXIED_FORBIDDEN_CAPS (_validate_proxied in app/worker_api.py), so one
    that has any was not made through it. In a tunnel's namespace they could
    change or bypass its firewall, for every copy that shares it. The move is
    refused before anything changed, and the copy stays as it is. So do the
    other copies in its tunnel, which move only with it: the owner removes
    that copy, and deploys it again if they want it."""
    hc = (getattr(member, "attrs", None) or {}).get("HostConfig") or {}
    name = str(member.name)
    held, caps = "", ""
    forbidden = PROXIED_FORBIDDEN_CAPS - PROXIED_ISOLATED_CAPS if isolated else PROXIED_FORBIDDEN_CAPS
    devices = hc.get("Devices") or []
    if devices and not (
        isolated and all(isinstance(d, dict) and d.get("PathOnHost") in PROXIED_ISOLATED_DEVICES for d in devices)
    ):
        held = "devices"
    elif hc.get("DeviceRequests"):
        held = "requests"
    elif gpu.grant(_labels(member).get(LABEL_SERVICE)):
        held = "gpu"
    elif risky := sorted({str(c).upper().removeprefix("CAP_") for c in hc.get("CapAdd") or []} & forbidden):
        held, caps = "caps", ", ".join(risky)
    if held:
        raise ProxyTunnelError(t("err.proxy_tunnel.holds_which_proxied_copy_never", name=name, held=held, caps=caps))


def _put_back(client: Any, member: Any, name: str, was_running: bool) -> None:
    """Give a member whose move failed its name back, running if it ran, in a ready run of its own tunnel."""
    with contextlib.suppress(Exception):
        member.reload()
        if str(member.name) != name:
            member.rename(name)
        if was_running and getattr(member, "status", "") not in _LIVE:
            home = _get(client, tid) if (tid := _tunnel_id_of(member)) else None
            if _is_tunnel(home):
                _start_in_ready_run(member, home, _labels(member).get(LABEL_SERVICE, ""))


def _move_members(
    client: Any,
    old: Any,
    new: Any,
    *,
    target: _StartApproval | None = None,
    chosen: str | None = None,
    moved: list[str] | None = None,
    tried: list[str] | None = None,
    cap_copy: str | None = None,
    live_gate_id: str | None = None,
) -> list[str]:
    """Move copies that should run. A held original moves only on its own Start.

    Returns the names moved; ``moved``, when given, is filled as each move
    completes, so the caller still knows them when a later move fails.
    ``tried`` gets each name before its move starts: a move can commit and
    still raise after (a record it could not close).
    """
    stopped = held()
    members = [
        m
        for m in _members(client, old)
        if (str(m.name) not in stopped or str(m.name) == chosen) and not _committed_leftover(client, m)
    ]
    _check_move_targets(client, members, target, chosen)
    if moved is None:
        moved = []
    for member in members:
        # A trip of ``old`` during the move holds the copies still in it (but
        # the Start's own) before any of them starts in ``new``.
        with contextlib.suppress(Exception):
            old.reload()
        _hold_others_if_tripped(client, old, chosen)
        name = str(member.name)  # the original is renamed aside by the move
        if name != chosen and name in held():
            continue
        if tried is not None:
            tried.append(name)
        clone = _clone_into(
            client,
            member,
            new,
            target=target,
            cap_start=name == cap_copy,
            source=old,
            chosen=chosen,
            live_gate_id=live_gate_id,
        )
        if clone is not None:
            moved.append(name)
    return moved


def _move_checked(
    client: Any,
    source: Any,
    new: Any,
    moved: list[str],
    exempt: str | None,
    target: _StartApproval | None,
    chosen: str | None,
    *,
    cap_copy: str | None = None,
    live_gate_id: str | None = None,
) -> bool:
    """Move ``source``'s copies to ``new``, then hold the ones that moved if
    ``source`` tripped, on success and on a failed later move alike. Every move
    of copies out of a tunnel goes through here (or _move_copy_checked for one
    copy), so no trip of the tunnel they leave is lost. Whether it tripped."""
    tried: list[str] = []
    try:
        _move_members(
            client,
            source,
            new,
            target=target,
            chosen=chosen,
            moved=moved,
            tried=tried,
            cap_copy=cap_copy,
            live_gate_id=live_gate_id,
        )
    except Exception:
        try:
            # Only the ones in ``new``: one whose move failed is back in ``source``.
            _hold_moved_if_tripped(client, source, new, tried, exempt, live_gate_id=live_gate_id)
        except Exception as exc:  # noqa: BLE001 - keep the move's own error
            logger.warning("Could not hold the copies moved from %s: %s", source.name, redact(str(exc)))
        raise
    return _hold_moved_if_tripped(client, source, new, moved, exempt, live_gate_id=live_gate_id)


def _source_tunnel(client: Any, earner: Any, proxy_id: int) -> Any | None:
    """The tunnel of this proxy whose namespace ``earner`` joined; None for any other container, or none."""
    tid = _tunnel_id_of(earner)
    source = _get(client, tid) if tid else None
    return source if _is_tunnel(source, proxy_id) else None


def _move_copy_checked(
    client: Any, member: Any, source: Any | None, new: Any, *, target: _StartApproval | None, exempt: str | None
) -> None:
    """Move the one copy ``member`` out of ``source`` into ``new``, as _move_checked does for a group.

    A trip of ``source`` holds and stops the moved copy, unless it is
    ``exempt`` (an owner's Start), and raises TunnelTripped: the Start that
    moved it (the cap's) is refused, and ``source`` is not removed."""
    name = str(member.name)
    try:
        _clone_into(
            client,
            member,
            new,
            target=target,
            source=source,
            chosen=exempt,
            cap_start=bool(target and target.unless_tripped),
        )
    except Exception:
        if source is not None:
            try:
                # Held only if it is in ``new``: a move that failed put it back.
                _hold_moved_if_tripped(client, source, new, [name], exempt)
            except Exception as exc:  # noqa: BLE001 - keep the move's own error
                logger.warning("Could not hold %s after its move: %s", name, redact(str(exc)))
        raise
    if source is not None and _hold_moved_if_tripped(client, source, new, [name], exempt) and name != exempt:
        raise TunnelTripped(f"{name}: {t('fleet.copy.tripped')}", 409)


def _ensure_tunnel(
    client: Any,
    proxy_id: int,
    proxy: dict[str, Any] | None,
    own_ip: str | None,
    *,
    files: dict[str, str] | None = None,
    upgrade: bool = False,
    slug: str | None = None,
    deadline: float | None = None,
    keep: str | None = None,
    expected_container: str | None = None,
    move_target: _StartApproval | None = None,
    isolated: bool | None = None,
    starting: str | None = None,
    cap_copy: str | None = None,
) -> tuple[Any, dict[str, Any]]:
    """The proxy's shared tunnel, running on the given settings and ready; with
    ``slug``, the routed service's own tunnel through the proxy instead (or a
    copy's own isolated one, "<slug>.own").

    ``isolated`` asks for an isolated tunnel or for one that is not; None keeps
    what the current one is (a new one is isolated only for an "<slug>.own"
    key). A tunnel that is the other kind is replaced, as for a new image.

    Its earners are never recreated for a settings change. A container's state
    lives in its writable layer (proxied copies have no volumes), and several
    earners keep their device id there, so a recreated copy is a new device to
    its provider. So:

    * running on the same settings: used as it is; restarted in place when it
      has no exit;
    * running on other settings: the new settings first prove an exit in a
      throwaway Test tunnel, which costs the running copies nothing when it
      fails. Then they are written into this tunnel, which restarts in place;
    * stopped: the settings are written over and it starts in place.

    In place means the same container id, so every earner keeps its
    NetworkMode and is restarted into the new namespace (here, by the caller
    or by the heartbeat). A new tunnel image does not replace a tunnel that
    copies live in; ``upgrade`` (a deploy with no other copy in it) does.

    A new tunnel under a staged name, with every earner recreated inside it,
    is the way only when there is none yet, for an upgrade, when Docker
    cannot start this one at all (its container is broken), or when an older
    worker made it, so Docker would restart it on its own (_restarts_by_itself).

    ``keep`` names the earner the caller replaces itself (a deploy). When it
    is the only one in the tunnel being replaced, it is not recreated: that
    would lose its writable layer before the deploy can fail. The old tunnel
    keeps running with it inside, under RETIRED_SUFFIX, until the caller
    removes it once the new earner runs, or gives it its name back
    (_restore_retired).
    """
    label = shared_label(proxy_id, slug)
    files, secrets = _tunnel_settings(proxy, own_ip, label, files)
    image = tunnel_image()
    final = shared_tunnel_name(proxy_id, slug)
    staged = final + STAGED_SUFFIX
    _recover_tunnel_promotion(client, proxy_id, slug, final)
    _reclaim_retired(client, proxy_id, slug, final)
    current = _get(client, final)
    if current is not None and not _is_tunnel_for(current, proxy_id, slug):
        raise ProxyTunnelError(t("err.proxy_tunnel.container_named_cashpilot_did_not", final=final))
    if isolated is None:
        isolated = is_isolated(current) if current is not None else bool(slug and slug.endswith(ISOLATED_SUFFIX))
    leftover = _get(client, staged)
    if current is not None:
        _require_no_moves(client, current, leftover)
    staged_original = None
    if (
        _is_tunnel_for(leftover, proxy_id, slug)
        and _age_seconds(leftover) >= STAGED_STALE_SECONDS
        and _members(client, leftover)
    ):
        if expected_container is not None:
            raise ProxyTunnelError(t("err.proxy_tunnel.wait_worker_recover_previous_tunnel"))
        if _replaced_before_use(leftover):
            _require_no_moves(client, leftover, current)
            _check_move_targets(client, _members(client, leftover), move_target, starting)
            staged_original = leftover
        else:
            with _swap_lock:
                try:
                    current = _finish_staged(
                        client, leftover, current, final, target=move_target, chosen=starting, keep=starting
                    )
                except _StagedUnusable:
                    # Neither tunnel can take the staged copies: both stay, and
                    # a successor proves its exit on these settings before any moves.
                    _check_move_targets(client, _members(client, leftover), move_target, starting)
                    staged_original = leftover
                else:
                    leftover = _get(client, staged)
                    if leftover is not None and _members(client, leftover):
                        staged_original = leftover
    # A tunnel its watchdog stopped holds its copies until their owner starts
    # each one (_hold_tripped), and the heartbeat may not have seen the trip
    # yet. A deploy of one copy is no Start of the others: their holds go in
    # before this tunnel runs again. ``starting`` is the copy the owner's Start
    # is for, which is no Start of the others either. A deploy's own copy
    # (``keep``) is held too: no Start of the owner's runs it, and a deploy that
    # fails later would leave it running past the trip. The deploy clears that
    # hold once its new earner runs (_deploy).
    tripped_before = tripped(client, current)
    if cap_copy is not None and tripped_before:
        _hold_others(client, current, None)
        raise TunnelTripped(f"{cap_copy}: {t('fleet.copy.tripped')}", 409)
    _hold_others_if_tripped(client, current, starting)
    broken = False
    # An older worker's tunnel, which Docker restarts on its own, is never used
    # as it is: replaced before any earner starts in it (_restarts_by_itself).
    # Nor is an isolated one made without its own resolver (_lacks_inner_dns).
    if (
        current is not None
        and (staged_original is None or not _replaced_before_use(staged_original))
        and not _replaced_before_use(current)
        and (_image_of(current) == image or not upgrade)
        and is_isolated(current) == isolated
    ):
        try:
            return _in_place(
                client,
                current,
                proxy,
                own_ip,
                files,
                secrets,
                deadline=deadline,
                chosen=starting,
                cap_copy=cap_copy,
            )
        except _Broken as exc:
            # Not refused for a retired name in the way, as below: the tunnel is
            # down now and Docker cannot start it, so its earners run again only
            # recreated in a new tunnel (a start would recreate them too).
            logger.warning("The tunnel of proxy %s cannot start in place (%s); replacing it", proxy_id, exc)
            broken = True
    elif current is not None:
        _refuse_foreign_retired_name(client, current, final, keep, proxy_id, slug)
    if current is not None:
        members = _members(client, current)
        if keep is None or any(str(m.name) != keep for m in members):
            # Refused before a new tunnel is pulled, started and logged in: a
            # copy that can never move (_refuse_unmovable) would only have it
            # thrown away, on every try.
            for member in members:
                if not _committed_leftover(client, member):  # it stays (_move_members)
                    _refuse_unmovable(member, isolated=isolated)
            if expected_container is None:
                _check_move_targets(client, members, move_target, starting)
        # Before anything changes: the replacement must carry the recorded address.
        files = _carry_own_ip(current, files, replacing=True, broken=broken)
    if staged_original is not None:
        # The stale staged tunnel may hold the recorded address the final one
        # lacks, or is the only tunnel left (its name free). A Start's own
        # address and one carried above still come first.
        files = _carry_own_ip(staged_original, files, replacing=True)
    # Left by a deploy that died midway, on this name only if it is ours. A young
    # one can belong to a deploy another worker on this daemon is running.
    if staged_original is not None:
        staged_original.rename(_replacement_backup_name(final, staged_original))
    elif (leftover := _get(client, staged)) is not None:
        if not _is_tunnel_for(leftover, proxy_id, slug):
            raise ProxyTunnelError(t("err.proxy_tunnel.container_named_cashpilot_did_not", final=staged))
        if _age_seconds(leftover) < STAGED_STALE_SECONDS:
            raise ProxyTunnelError(
                t("err.proxy_tunnel.another_change_proxy_s_tunnel", leftover=int(_age_seconds(leftover)))
            )
        _remove_quietly(leftover, SIDECAR_STOP_SECONDS)
    try:
        new, exit_info = start_sidecar(
            client,
            staged,
            SHARED_SLUG,
            proxy_id,
            proxy,
            own_ip,
            hostname=_hostname(final),
            label=label,
            files=files,
            tunnel_for=slug,
            deadline=deadline,
            isolated=isolated,
        )
    except Exception:
        _restore_tunnel_name(client, staged_original, staged)
        raise
    retired = False
    with _swap_lock:
        try:
            if current is None:
                new.rename(final)
            else:
                # A trip of the old tunnel while start_sidecar proved the new
                # one: this deploy holds the proxy's lock, so the heartbeat could
                # not hold the other copies (_hold_tripped), and the move below
                # would start them in the new tunnel. Held first, as in place.
                with contextlib.suppress(APIError):
                    current.reload()
                if not tripped_before and tripped(client, current):
                    _hold_others(client, current, starting)
                members = _members(client, current)
                if expected_container is not None and any(m.id != expected_container for m in members):
                    raise ProxyTunnelError(t("err.proxy_tunnel.deploy_cannot_replace_other_containers"))
                if _keep_aside(client, current, new, final, keep, proxy_id, slug):
                    retired = True
                    current.rename(final + RETIRED_SUFFIX)
                    new.rename(final)
                else:
                    if expected_container is not None and members:
                        raise ProxyTunnelError(t("err.proxy_tunnel.could_not_keep_approved_container"))
                    retired = True
                    _promote_tunnel(client, new, current, final)
                    # A trip of the old tunnel before or during the move: the
                    # copies that moved are held before it goes, or nothing
                    # would show it. Also when a later move fails, as the ones
                    # done stay in new. A deploy's own copy too (``keep``): only
                    # an owner's Start runs a copy past a trip, and the deploy
                    # clears that hold once its new earner runs.
                    from_current: list[str] = []
                    _move_checked(client, current, new, from_current, starting, move_target, starting)
                    _remove_original(client, current, new)
            if staged_original is not None:
                _hold_others_if_tripped(client, staged_original, starting)
                # As for current above, and only the copies that moved from it:
                # one from current never tripped.
                from_staged: list[str] = []
                _move_checked(client, staged_original, new, from_staged, starting, move_target, starting)
                _remove_original(client, staged_original, new)
        except Exception:
            try:
                if not (new.name == staged and _promotion_pending(final)) and not _members(client, new):
                    _remove_quietly(new, SIDECAR_STOP_SECONDS)
            except Exception as exc:  # noqa: BLE001 - keep the original replacement error
                logger.warning("Could not clean up %s: %s", new.name, redact(str(exc), secrets))
            finally:
                if retired:
                    _restore_tunnel_name(client, current, final)
                _restore_tunnel_name(client, staged_original, staged)
            raise
    return new, exit_info


def _tunnel_settings(
    proxy: dict[str, Any] | None, own_ip: str | None, label: str, files: dict[str, str] | None = None
) -> tuple[dict[str, str], list[str]]:
    """The files a tunnel gets for ``proxy`` (or ``files``, already read), and every secret value to redact."""
    if files is None:
        try:
            files = secret_files(proxy or {}, own_ip, label)
        except ProxyTunnelError as exc:
            raise ProxyTunnelError(redact(str(exc), _secret_values(proxy or {})), exc.status_code) from None
    secrets = [*_secret_values(proxy or {}), *_file_secrets(files)]
    return files, secrets


def _refuse_foreign_retired_name(
    client: Any, current: Any, final: str, keep: str | None, proxy_id: int, slug: str | None
) -> None:
    """Refuse, before anything changes, a replacement whose only earner ``keep`` cannot be kept aside.

    That happens when a container CashPilot did not make holds the retired
    name: _keep_aside could not rename the tunnel there, so the earner the
    caller replaces would be recreated in the new tunnel and lose its
    writable layer before the deploy can fail."""
    members = _members(client, current)
    if keep is None or not members or any(str(m.name) != keep for m in members):
        return
    in_way = _get(client, final + RETIRED_SUFFIX)
    if in_way is not None and not _is_tunnel_for(in_way, proxy_id, slug):
        raise ProxyTunnelError(t("err.proxy_tunnel.container_named_cashpilot_did_not_2", name=in_way.name, keep=keep))


def _keep_aside(
    client: Any, current: Any, new: Any, final: str, keep: str | None, proxy_id: int, slug: str | None
) -> bool:
    """Whether ``current`` stays, under RETIRED_SUFFIX, with ``keep`` inside: its only earner, which the caller replaces.

    A leftover of this same tunnel under that name with no earner left in it
    goes first; one that still holds an earner (a worker died in a deploy), or
    any other container there, is left, and this tunnel is replaced the old way."""
    members = _members(client, current)
    if keep is None or not members or any(str(m.name) != keep for m in members):
        return False
    if (leftover := _get(client, final + RETIRED_SUFFIX)) is not None:
        if not _is_tunnel_for(leftover, proxy_id, slug) or _members(client, leftover):
            return False
        _remove_original(client, leftover, new)
    return True


def _replacement_backup_name(final: str, tunnel: Any) -> str:
    """The old tunnel's name during replacement, even when a redeploy left another retiree."""
    return f"{final}-{tunnel.id}{RETIRED_SUFFIX}"


def _restore_tunnel_name(client: Any, tunnel: Any | None, name: str) -> None:
    if tunnel is not None:
        with contextlib.suppress(Exception):
            if _get(client, name) is None:
                tunnel.rename(name)


def _promote_tunnel(client: Any, staged: Any, current: Any | None, final: str) -> None:
    """Free the final name without stopping its holder. Restore it if promotion fails."""
    record = None
    if current is not None and staged.name == final + STAGED_SUFFIX:
        _record_pair(PROMOTION_MARKER, final, str(current.id), str(staged.id))
        record = _created_key(final, str(current.id), str(staged.id))
    try:
        if current is not None:
            client.containers.get(current.id).rename(_replacement_backup_name(final, current))
        staged.rename(final)
    except Exception:
        _restore_tunnel_name(client, current, final)
        if record is not None:
            with contextlib.suppress(Exception):
                if getattr(_get(client, final), "id", None) == current.id:
                    _set_id(PROMOTION_MARKER, record, False)
        raise
    if record is not None:
        _set_id(PROMOTION_MARKER, record, False)


def _promotion_pending(final: str) -> bool:
    try:
        return any(record.startswith(f"{final}@") for record in _read_names(PROMOTION_MARKER))
    except OSError:
        return True  # Keep staged tunnels until their promotion records can be read.


def _recover_tunnel_promotion(client: Any, proxy_id: int, slug: str | None, final: str) -> bool:
    """Give the final name to the recorded ready tunnel, or restore the original. The proxy lock is held."""
    records = [record for record in _read_names(PROMOTION_MARKER) if record.startswith(f"{final}@")]
    if not records:
        return False
    fields = records[0].split("@") if len(records) == 1 else []
    if len(fields) != 3 or not fields[1] or not fields[2] or fields[1] == fields[2]:
        raise RecoveryConflict(t("err.proxy_tunnel.recovery_skipped_move_record_cannot", name=final))
    _, old_id, staged_id = fields
    with _swap_lock:
        current = _get(client, final)
        if current is not None and (
            current.id not in (old_id, staged_id) or not _is_tunnel_for(current, proxy_id, slug)
        ):
            raise RecoveryConflict(t("err.proxy_tunnel.recovery_skipped_move_record_cannot", name=final))
        staged = _get(client, staged_id) if current is None or current.id == old_id else None
        if (
            current is not None
            and current.id == staged_id
            and not _members(client, current)
            and _promoted_lost_exit(client, current)
        ):
            # Both renames happened, the clear did not. The successor proved its
            # exit before them, not since: one that lost it, while no copy has
            # moved into it yet, gives the name back to the original. One that
            # holds a copy keeps the name: its own restart recovers it.
            _undo_promotion(client, current, old_id, proxy_id, slug, final)
        elif (
            _is_tunnel_for(staged, proxy_id, slug)
            and staged.name == final + STAGED_SUFFIX
            and _ready_run(staged) is not None
        ):
            if current is not None:
                _promote_tunnel(client, staged, current, final)  # its own clear is not checked: the one below is
            else:
                staged.rename(final)
        elif current is None:
            original = _get(client, old_id)
            if _is_tunnel_for(original, proxy_id, slug) and original.name == _replacement_backup_name(final, original):
                original.rename(final)
            elif staged is not None or original is not None:
                raise RecoveryConflict(t("err.proxy_tunnel.recovery_skipped_move_record_cannot", name=final))
        # Cleared strictly: a record left behind names a promotion that no longer
        # stands, and the steps after this one (a reclaim) must not run on it.
        _set_id(PROMOTION_MARKER, records[0], False, strict=True)
    return True


def _promoted_lost_exit(client: Any, successor: Any) -> bool:
    """Whether the successor that holds the final name answered that it has no exit now.

    Only a definite answer counts: it is not running, its run says /run/ready is
    not there, or an isolated one's gate is down. A read Docker does not answer
    raises, so the record stays and the next recovery reads it again."""
    successor.reload()
    if successor.status != "running":
        return True
    code, _ = successor.exec_run(["cat", "/run/ready"], demux=False)  # not answered: raises
    if code == 1:
        return True
    return is_isolated(successor) and not _gate_running(client, successor)


def _undo_promotion(client: Any, successor: Any, old_id: str, proxy_id: int, slug: str | None, final: str) -> None:
    """Give the final name back to the original by its recorded ID, the successor its staged name again.

    Raises, the record kept, when that cannot finish safely: a rename Docker
    refuses puts the successor back under the final name."""
    original = _get(client, old_id)
    if original is None:
        return  # Nothing to give it back to: the successor is the only tunnel left.
    if not _is_tunnel_for(original, proxy_id, slug) or original.name != _replacement_backup_name(final, original):
        raise RecoveryConflict(t("err.proxy_tunnel.recovery_skipped_move_record_cannot", name=final))
    if _get(client, final + STAGED_SUFFIX) is not None:
        raise RecoveryConflict(t("err.proxy_tunnel.recovery_skipped_move_record_cannot", name=final))
    successor.rename(final + STAGED_SUFFIX)
    try:
        original.rename(final)
    except Exception:
        _restore_tunnel_name(client, successor, final)
        raise
    logger.warning("%s: the replacement tunnel lost its exit before its promotion was recorded; restored", final)


def _reclaim_retired(client: Any, proxy_id: int, slug: str | None, final: str, *, retired: Any | None = None) -> None:
    """A tunnel left under RETIRED_SUFFIX with a copy still inside gets its name back, when that name is free or empty.

    A deploy that failed while Docker kept its failed earner, or a worker that
    died between the retirement and the new earner, leaves the old earner in
    its old tunnel under the other name. Without this, the next start or
    deploy would make a new tunnel and recreate that earner inside it, losing
    its writable layer. The caller holds the proxy's lock.
    """
    if retired is None or str(retired.name) != _replacement_backup_name(final, retired):
        retired = _get(client, final + RETIRED_SUFFIX)
    if not _is_tunnel_for(retired, proxy_id, slug) or not _members(client, retired):
        return
    current = _get(client, final)
    if current is not None and (not _is_tunnel_for(current, proxy_id, slug) or _members(client, current)):
        return
    with _swap_lock:
        _promote_tunnel(client, retired, current, final)
        if current is not None:
            with contextlib.suppress(ProxyTunnelError):
                _remove_original(client, current, retired)
    logger.info("%s, kept aside by a redeploy that did not finish, has its name back", final)


def _restore_retired(client: Any, retired: Any, tunnel: Any) -> None:
    """After a failed deploy, the old tunnel _ensure_tunnel kept (``keep``) gets its name back, the new one goes.

    The old earner is back inside the old tunnel (deploy_raw puts it back), so
    the new tunnel is empty unless Docker refused to remove the failed earner;
    then both stay as they are, the old one still working under its other
    name, and the heartbeat removes the new one once it is empty."""
    final = str(retired.name).removesuffix(RETIRED_SUFFIX)
    try:
        with _swap_lock:
            _drop_if_empty(client, tunnel)
            if final != str(retired.name) and _get(client, final) is None:
                retired.rename(final)
    except Exception as exc:  # noqa: BLE001 - the deploy's own error is the one reported
        logger.warning("Could not give %s its name back after a failed deploy: %s", final, redact(str(exc)))


class _Broken(Exception):
    """Docker cannot write to or start this tunnel container at all."""


def _in_place(
    client: Any,
    current: Any,
    proxy: dict[str, Any] | None,
    own_ip: str | None,
    files: dict[str, str],
    secrets: list[str],
    *,
    deadline: float | None = None,
    chosen: str | None = None,
    cap_copy: str | None = None,
) -> tuple[Any, dict[str, Any]]:
    """Bring ``current`` up on ``files`` without replacing the container. See _ensure_tunnel.

    Raises _Broken when Docker refuses the container itself (a daemon restart
    can leave one that cannot start), so the caller replaces it. ``chosen`` is
    the copy this deploy or Start is for (see _hold_others_if_tripped).
    ``cap_copy`` identifies an automatic Start that must preserve a trip.
    """
    current.reload()
    running = current.status == "running"
    gate = _gate_of(client, current) if cap_copy is None else None
    retry_gate = gate.id if gate is not None and _exited_tripped(gate) else None
    files = _carry_own_ip(current, files)
    # The container's log spans every setting it ever ran on (it is restarted
    # in place), so the old credentials are redacted from errors too.
    if old := _read_secret_file(current, "auth_key"):
        secrets = [*secrets, old]
    if old := _read_secret_file(current, "proxy_auth"):
        secrets = [*secrets, *_auth_secrets(old)]
    if old := _read_secret_file(current, "wg_conf"):
        secrets = [*secrets, *vpn_config.secret_values(old)]
    # The digest leaves own_ip out, but the leak guard reads it when the tunnel
    # starts: a new address restarts the tunnel as a settings change does. An
    # empty one (the worker could not tell its address) is no news:
    # _carry_own_ip put the recorded one in the files written below, or left
    # it out when it could not be read, so its file stays as it is.
    same = _read_secret_file(current, "settings") == files["settings"] and (
        not files.get("own_ip") or _read_secret_file(current, "own_ip") == files["own_ip"]
    )
    if running and same:
        # An isolated tunnel's /run/ready outlives its gate: reused only while the gate runs.
        if not is_isolated(current) or _gate_running(client, current):
            with contextlib.suppress(ProxyTunnelError):
                return current, _ready_with_gate(client, current)
            logger.warning("The tunnel %s runs but has no exit; restarting it", current.name)
        else:
            logger.warning("The gate of %s is down; restarting the tunnel with a new gate", current.name)
        previous = None
    elif running:
        # A proof is a second tunnel. With the WireGuard key the running one
        # holds, the two would knock each other off the VPN server: the start
        # below proves the new settings instead, and a failed one puts the old
        # ones back. Read before the proof: a key that could not be read is
        # not a different key, so an unreadable file refuses the change.
        try:
            previous = {key: _read_secret_file_or_raise(current, key) or "" for key in SECRET_KEYS}
            # A first read above may have failed where this one worked.
            secrets = [*secrets, *_file_secrets(previous)]
        except Exception as exc:  # noqa: BLE001 - without them the old settings could not be put back
            raise ProxyTunnelError(
                t("err.proxy_tunnel.could_not_read_tunnel_s", exc=redact(str(exc), secrets))
            ) from None
        if not _same_wireguard_key(previous["wg_conf"], files.get("wg_conf", "")):
            _prove(client, proxy, own_ip, files, deadline=deadline)
    else:
        previous = None
    if running:
        with contextlib.suppress(APIError):
            current.stop(timeout=SIDECAR_STOP_SECONDS)
        current.reload()
        if current.status == "running":
            # Files written under a running tunnel would be recorded as its
            # settings while it still runs on the old ones.
            raise ProxyTunnelError(t("err.proxy_tunnel.docker_did_not_stop_settings", name=current.name))
    # The tunnel may have tripped while the new settings were being proved.
    # The heartbeat needs the same lock, so check again before restarting it.
    if tripped(client, current):
        _hold_others(client, current, chosen)
        if cap_copy is not None:
            raise TunnelTripped(f"{cap_copy}: {t('fleet.copy.tripped')}", 409)
    # Replacing the tunnel recreates every copy in it (a new device to each
    # provider), so a Docker error gets a second try first: only a container
    # Docker refuses twice is taken for broken.
    start_failure: ProxyTunnelError | None = None
    for attempt in (1, 2):
        before_start = _started_at(current)
        try:
            # An own_ip _carry_own_ip left out could not be read: its file stays as it is.
            written = {key: files.get(key, "") for key in SECRET_KEYS if key != "own_ip" or "own_ip" in files}
            if not current.put_archive(SECRET_DIR, _secret_tar(written)):
                raise _Broken(t("err.proxy_tunnel.docker_did_not_take_settings"))
        except (APIError, _Broken) as exc:
            if attempt == 2:
                raise _Broken(redact(str(exc), secrets)) from None
            logger.warning("Could not write settings for %s: %s", current.name, redact(str(exc), secrets))
            time.sleep(2)
            continue
        try:
            _gate_up(client, current, keep_trip=True, retry_gate=retry_gate, cap_copy=cap_copy)
        except ProxyTunnelError as exc:
            # The new gate failed. Restore settings without replacing the tunnel.
            start_failure = exc
            break

        try:
            current.start()
        except (DockerException, requests.exceptions.RequestException) as exc:
            detail = redact(str(exc), secrets)
            unanswered = orchestrator._outcome_unknown(exc)
            if attempt == 1:
                logger.warning("Docker did not confirm starting %s: %s", current.name, detail)
                time.sleep(2)
            try:
                current.reload()
                if unanswered and _started_at(current) == before_start and current.status != "running":
                    # A lost reply can arrive before Docker finishes the start.
                    # Recheck before deciding whether its gate may be replaced.
                    current.reload()
            except (DockerException, requests.exceptions.RequestException):
                name = cap_copy or chosen
                _hold_copies_and_stop_gate(client, current, name)
                with contextlib.suppress(DockerException, requests.exceptions.RequestException):
                    current.stop(timeout=SIDECAR_STOP_SECONDS)
                start_failure = TunnelTripped(f"{name or current.name}: {t('fleet.copy.tripped')}", 409)
                break
            started = _started_at(current) != before_start
            started_or_running = started or current.status == "running"
            unconfirmed = unanswered and not started_or_running
            verdict = (
                _trip_seen(client, current, after_stop=started_or_running)
                if started_or_running or cap_copy is not None
                else False
            )
            if unconfirmed or verdict is not False:
                _hold_copies_and_stop_gate(client, current, cap_copy or chosen)
                if unconfirmed:
                    with contextlib.suppress(DockerException, requests.exceptions.RequestException):
                        current.stop(timeout=SIDECAR_STOP_SECONDS)
                name = cap_copy or chosen or current.name
                start_failure = TunnelTripped(f"{name}: {t('fleet.copy.tripped')}", 409)
                break
            if current.status == "running":
                break  # readiness checks the run that Docker already started
            if attempt == 2:
                if not started and isinstance(exc, APIError):
                    raise _Broken(detail) from None
                start_failure = ProxyTunnelError(detail)
                break
        else:
            break
    try:
        if start_failure is not None:
            raise start_failure
        exit_info = _ready_with_gate(client, current)
    except ProxyTunnelError as exc:
        try:
            if previous is not None:
                # Restore the prior settings even if the cap cannot confirm
                # the watchdog state and has to leave the tunnel stopped.
                current.stop(timeout=SIDECAR_STOP_SECONDS)
                if cap_copy is None and not isinstance(exc, TunnelTripped):
                    with contextlib.suppress(APIError):
                        current.reload()
                    _hold_others_if_tripped(client, current, chosen)
                current.put_archive(SECRET_DIR, _secret_tar(previous))
            if isinstance(exc, TunnelTripped):
                raise exc
            if cap_copy is not None:
                current.reload()
                if tripped(client, current):
                    _hold_copies_and_stop_gate(client, current, cap_copy)
                    raise TunnelTripped(f"{cap_copy}: {t('fleet.copy.tripped')}", 409) from None
            if previous is not None:
                _gate_up(client, current, keep_trip=True, retry_gate=retry_gate, cap_copy=cap_copy)
                current.start()
                _ready_with_gate(client, current)
                _restart_members(client, current)
            elif not running:
                # Release the proxy session or tailnet device with the tunnel.
                current.stop(timeout=SIDECAR_STOP_SECONDS)
                _stop_gate(client, current)
            else:
                # Keep the gate only if another copy should run.
                _stop_if_unwanted(client, current)
        except TunnelTripped:
            raise
        except Exception as undo:  # noqa: BLE001 - the tunnel stays down, failing closed
            logger.warning("Could not put the old settings back into %s: %s", current.name, redact(str(undo), secrets))
        if isinstance(exc, TunnelTripped):
            raise
        raise ProxyTunnelError(redact(str(exc), secrets), exc.status_code) from None
    _restart_members(client, current)
    return current, exit_info


def _hold_copies_and_stop_gate(client: Any, tunnel: Any, known_copy: str | None) -> None:
    try:
        members = _members(client, tunnel)
    except Exception as exc:  # noqa: BLE001 - the heartbeat retries failed holds and stops
        logger.warning("Could not list copies of %s after a watchdog trip: %s", tunnel.name, redact(str(exc)))
        if known_copy is not None:
            # A failed write is retained in memory for the heartbeat to retry.
            with contextlib.suppress(ProxyTunnelError):
                _hold_for_trip(known_copy)
    else:
        try:
            _hold_and_stop(members)
        except Exception as exc:  # noqa: BLE001 - the heartbeat retries failed holds and stops
            logger.warning("Could not hold every copy of %s after a watchdog trip: %s", tunnel.name, redact(str(exc)))
    if is_isolated(tunnel):
        _retry_watchdog_gate_stop(client, tunnel, _pending_gate_stops.get(tunnel.id))


def _retry_watchdog_gate_stop(client: Any, tunnel: Any, gate_id: str | None) -> None:
    """Under the proxy lock, stop only the gate of the failed run and retain its evidence."""
    try:
        gate = _gate_of(client, tunnel)
        if gate is not None and gate_id in (None, gate.id):
            gate_id = gate.id
            if _failed_gates.get(tunnel.id) == gate_id:
                _failed_gates.pop(tunnel.id)
            if gate.status in (*_LIVE, "paused"):
                gate.stop(timeout=SIDECAR_STOP_SECONDS)
                gate.reload()
                if gate.status not in ("created", "exited", "dead"):
                    _pending_gate_stops[tunnel.id] = gate_id
                    return
    except (DockerException, requests.exceptions.RequestException) as exc:
        _pending_gate_stops[tunnel.id] = gate_id
        logger.warning("Could not stop the gate of %s after a watchdog trip: %s", tunnel.name, redact(str(exc)))
    else:
        _pending_gate_stops.pop(tunnel.id, None)


def _carry_own_ip(
    current: Any, files: dict[str, str], *, replacing: bool = False, broken: bool = False
) -> dict[str, str]:
    """``files``, with the own_ip ``current`` has when they carry none.

    An empty own_ip means the worker could not tell its address this time. It
    must never replace a known one: cp-tunnel's leak guard lets any exit
    through when own_ip is empty, the box's own address too.

    A recorded address that cannot be read:

    * written into ``current`` itself (_in_place), is left out of the files,
      so its own_ip file stays as it is, never empty;
    * for a new tunnel ``replacing`` it, refuses the change before anything
      is changed: the old tunnel holds the address, and a later try (the
      read again, or a start that knows the address) carries it;
    * except when ``current`` is ``broken`` (Docker can neither start nor read
      it) and the worker never knows its address (CASHPILOT_EGRESS_DETECT=off).
      No try would ever carry it then, and refusing would keep its copies down
      for good. The new tunnel starts with no address to compare, as a first
      deploy with the address unknown does (docs/proxies.md).
    """
    if files.get("own_ip"):
        return files
    try:
        stored = _read_secret_file_or_raise(current, "own_ip")
    except Exception as exc:  # noqa: BLE001 - any failure but "not there" is unknown
        why = redact(str(exc))
        if replacing and not (broken and egress.detection_off()):
            raise ProxyTunnelError(
                t("err.proxy_tunnel.could_not_read_address_recorded", name=current.name, why=why)
            ) from None
        logger.warning(
            "Could not read the address %s recorded for this box (%s), and the worker cannot tell its own address "
            "now; %s",
            current.name,
            why,
            "its replacement starts with none to compare" if replacing else "keeping the recorded one where it is",
        )
        return {key: value for key, value in files.items() if key != "own_ip"}
    return {**files, "own_ip": stored} if stored else files


_WG_PRIVATE_KEY = re.compile(r"^\s*PrivateKey\s*=\s*(\S+)", re.I | re.M)


def _same_wireguard_key(old: str | None, new: str | None) -> bool:
    """Whether two wg setconf files hold the same private key (none is no key)."""
    found = [_WG_PRIVATE_KEY.search(conf or "") for conf in (old, new)]
    return all(found) and found[0].group(1) == found[1].group(1)  # type: ignore[union-attr]


def _prove(
    client: Any,
    proxy: dict[str, Any] | None,
    own_ip: str | None,
    files: dict[str, str],
    *,
    deadline: float | None = None,
) -> None:
    """Start a throwaway Test tunnel on ``files`` and wait for its exit; it never stays."""
    trial = dict(files)
    if trial.get("kind") == "tailscale":
        trial["hostname"] = _ts_hostname(TEST_SLUG)
    name = f"{TUNNEL_PREFIX}test-{uuid.uuid4().hex[:10]}"
    sidecar, _ = start_sidecar(client, name, TEST_SLUG, None, proxy, own_ip, files=trial, deadline=deadline)
    _remove_quietly(sidecar, SIDECAR_STOP_SECONDS)


def _restart_members(client: Any, tunnel: Any) -> None:
    """Restart the running, not held earners of a tunnel that restarted in place,
    so they join its new namespace now rather than at the next heartbeat."""
    try:
        stopped = held()
    except OSError as exc:
        logger.warning("Could not read which copies are stopped (%s); restarting none", exc)
        return
    for member in _members(client, tunnel):
        if str(member.name) in stopped or getattr(member, "status", "") not in _LIVE:
            continue
        try:
            _start_in_ready_run(member, tunnel, _labels(member).get(LABEL_SERVICE, ""), restart=True)
        except Exception as exc:  # noqa: BLE001 - the heartbeat tries again
            logger.warning("Could not restart %s into its tunnel: %s", member.name, exc)


def _ready_run(tunnel: Any, *, check_gate: bool = True) -> str | None:
    """The current tunnel run when it can accept a copy."""
    tunnel.reload()
    if not _replaced_before_use(tunnel) and _read_exit(tunnel, check_gate=check_gate) is not None:
        return _started_at(tunnel)
    return None


def _successor_ready(
    client: Any,
    original: Any,
    replacement: Any,
    replacing_tunnel: bool,
    move: tuple[str, str, str] | None,
    recovery_source_id: str,
    *,
    committed: bool = False,
) -> Any:
    """Check that ``replacement`` runs in a ready tunnel, as _remove_original needs, and
    record a move as started. Whether ``original``, a tunnel, still holds copies."""
    if replacing_tunnel:
        tunnel = replacement
    else:
        replacement.reload()
        tunnel = _get(client, _tunnel_id_of(replacement))
    run = _ready_run(tunnel) if _is_tunnel(tunnel) else None
    if (
        run is None
        or not _gate_serves(client, tunnel)
        or (not replacing_tunnel and (replacement.status != "running" or earner_action(replacement, tunnel, True)))
    ):
        raise ProxyTunnelError(t("err.proxy_tunnel.not_started_tunnel_not_ready", name=replacement.name))
    remaining = replacing_tunnel and _members(client, original)
    if move is not None:
        if not committed:
            _record_pair(MOVE_MARKER, *move, phase="started-and-ready")
        _record_container(move[0], move[2])
        # The source can trip during the writes. Then recheck the destination,
        # since its run or gate can change while Docker answers about the source.
        _check_move_tunnel_trip(client, recovery_source_id, move[0])
    # Read again after the records, right before the deletion: an isolated
    # tunnel's /run/ready outlives its gate, so its run alone is no way out.
    if not _same_run(tunnel, run) or not _gate_serves(client, tunnel):
        raise ProxyTunnelError(t("err.proxy_tunnel.not_started_tunnel_not_ready", name=replacement.name))
    if not replacing_tunnel:
        # And the successor itself: it may have exited while the records were written.
        replacement.reload()
        if (
            replacement.status != "running"
            or earner_action(replacement, tunnel, True)
            or not _gate_serves(client, tunnel)
        ):
            raise ProxyTunnelError(t("err.proxy_tunnel.not_started_tunnel_not_ready", name=replacement.name))
    return remaining


def _check_move_tunnel_trip(client: Any, tunnel_id: str, name: str, *, check_running: bool = False) -> None:
    tunnel = _get(client, tunnel_id) if tunnel_id else None
    # The isolated inner can trip while Docker answers about its gate.
    trip = tripped(client, tunnel) or (is_isolated(tunnel) and _exited_tripped(_get(client, tunnel_id)))
    if not trip and check_running and _is_tunnel(tunnel):
        gate = _gate_of(client, tunnel) if is_isolated(tunnel) else None
        # The watchdog writes its marker before Docker reports the exit.
        trip = _exited_tripped(gate) or any(_trip_file(container) is not False for container in (tunnel, gate))
    if trip:
        raise TunnelTripped(f"{name}: {t('fleet.copy.tripped')}")


def _remove_original(
    client: Any,
    original: Any,
    replacement: Any,
    *,
    move: tuple[str, str, str] | None = None,
    recovery_source_id: str = "",
    clear_hold: Callable[[], _RecordNotFlushed | None] | None = None,
    committed: bool = False,
) -> bool:
    """Discard a replaced container only while its successor runs in a ready tunnel.

    ``clear_hold`` clears the stop of a held copy once the successor proved
    ready, right before the original goes."""
    replacing_tunnel = _is_tunnel(original)
    try:
        remaining = _successor_ready(
            client, original, replacement, replacing_tunnel, move, recovery_source_id, committed=committed
        )
    except (DockerException, requests.exceptions.RequestException) as exc:
        # A successor Docker cannot show never proved it is ready: the caller
        # undoes the change as for one that exited, and never commits it.
        logger.warning("Could not check %s before removing %s: %s", replacement.name, original.name, redact(str(exc)))
        raise ProxyTunnelError(t("err.proxy_tunnel.not_started_tunnel_not_ready", name=replacement.name)) from exc
    if remaining:
        _stop_if_unwanted(client, original)
        return False
    if move is None:
        stop_timeout = SIDECAR_STOP_SECONDS if replacing_tunnel else 2
        with contextlib.suppress(Exception):
            original.stop(timeout=stop_timeout)
        # The stop takes seconds, and the read above says nothing about the
        # successor (or an isolated tunnel's gate) after it: read again before
        # the DELETE. A failed read keeps the original, stopped (an empty
        # tunnel, or an earner its caller puts back).
        try:
            if _successor_ready(client, original, replacement, replacing_tunnel, None, ""):
                return False  # a copy is in it again: never removed with it
        except (DockerException, requests.exceptions.RequestException) as exc:
            raise ProxyTunnelError(t("err.proxy_tunnel.not_started_tunnel_not_ready", name=replacement.name)) from exc
        # No second stop: one that took seconds would reopen the gap read above.
        # The forced DELETE ends one the first stop could not.
        _remove_quietly(original, stop_timeout, volumes=replacing_tunnel, stop=False)
    else:
        pending_check = move[0] + _WATCHDOG_CLEAR_SUFFIX
        try:
            if recovery_source_id:
                # Preserve the check across a worker exit or a failed hold write.
                _set_id(HELD_MARKER, pending_check, True, strict=True)
            if committed:
                _flush_move_commit()
            else:
                # A lost DELETE reply can outlive an inspect that still sees
                # the original. Persist the decision while the hold is in place.
                _record_pair(MOVE_MARKER, *move, phase="committed")
        except ProxyTunnelError as exc:
            if recovery_source_id and not committed:
                with contextlib.suppress(OSError, RecoveryConflict):
                    if _move_record(move[0])[-1] == "started-and-ready":
                        _set_id(HELD_MARKER, pending_check, False)
            raise _MoveCommitPending(str(exc), exc.status_code) from exc
        except OSError as exc:
            logger.warning("Could not flush the move of %s: %s", move[0], exc)
            raise _MoveCommitPending(t("err.proxy_tunnel.could_not_record_created_container", name=move[0])) from exc
        try:
            try:
                _successor_ready(client, original, replacement, False, None, "")
            except (DockerException, requests.exceptions.RequestException) as exc:
                raise ProxyTunnelError(
                    t("err.proxy_tunnel.not_started_tunnel_not_ready", name=replacement.name)
                ) from exc
            if clear_hold and not recovery_source_id:
                # Clearing an owner's hold ends the Start. The heartbeat repairs
                # a tunnel that goes down during that write, as after the DELETE.
                clear_hold()
        except ProxyTunnelError as exc:
            # No DELETE was sent. Only a first commit can be undone, and
            # only after the former phase is back on disk.
            if not committed:
                try:
                    _record_pair(MOVE_MARKER, *move, phase="started-and-ready")
                except ProxyTunnelError as pending:
                    raise _MoveCommitPending(str(exc), exc.status_code) from pending
                if recovery_source_id:
                    # Rollback can remove the destination and its trip evidence.
                    # Keep the pending hold until a trip is ruled out or saved.
                    try:
                        _check_move_tunnel_trip(client, _tunnel_id_of(replacement), move[0], check_running=True)
                    except (DockerException, requests.exceptions.RequestException):
                        raise TunnelTripped(f"{move[0]}: {t('fleet.copy.tripped')}", 409) from None
                    _set_id(HELD_MARKER, pending_check, False)
            raise
        # The clone inherits the original's volumes, including its secrets.
        deletion_error = None
        try:
            original.remove(force=True, v=False)
        except NotFound:
            pass
        except Exception as deletion:
            try:
                original_left = _get(client, move[1]) is not None
            except (DockerException, requests.exceptions.RequestException):
                original_left = True
            if original_left:
                deletion_error = deletion
            else:
                logger.warning("Docker removed %s without a successful reply: %s", original.name, redact(str(deletion)))
        if recovery_source_id:
            source_tripped = False
            try:
                _check_move_tunnel_trip(client, recovery_source_id, move[0], check_running=True)
            except TunnelTripped:
                source_tripped = True
            except (DockerException, requests.exceptions.RequestException) as exc:
                logger.warning("Could not read the old tunnel after moving %s: %s", move[0], redact(str(exc)))
                source_tripped = True
            if source_tripped:
                try:
                    _hold_move_for_trip(move[0], original, replacement)
                except Exception as exc:  # noqa: BLE001 - still report the trip without rolling back
                    logger.warning("Could not hold %s after its source tripped: %s", move[0], redact(str(exc)))
                raise _MoveCommittedTrip(f"{move[0]}: {t('fleet.copy.tripped')}", 409) from None
            try:
                if clear_hold is None:
                    _set_id(HELD_MARKER, pending_check, False, strict=True)
                else:
                    clear_hold()
            except ProxyTunnelError as exc:
                raise _MoveCommitPending(str(exc), exc.status_code) from exc
        if deletion_error is not None:
            raise deletion_error
        try:
            _record_pair(MOVE_MARKER, *move, phase="original-removed")
        except ProxyTunnelError as exc:
            # The original is gone and the clone runs: the committed
            # record left lets recover_moves finish the record.
            logger.warning("Could not record the removal of %s: %s", original.name, redact(str(exc)))
    return True


def _gate_serves(client: Any, tunnel: Any, *, retry_transient: bool = False) -> bool:
    """Whether ``tunnel`` has a way out past its firewall: always for a shared
    one, only while its gate runs for an isolated one. Unread is down."""
    try:
        return not is_isolated(tunnel) or _gate_running(client, tunnel)
    except Exception as exc:  # noqa: BLE001 - an unreadable gate is unproven
        if not retry_transient or not orchestrator._outcome_unknown(exc):
            return False
    # One lost Docker response says nothing about the gate. Bound the retry
    # to one inspect, and stop on an observed failure or a second lost read.
    return _gate_serves(client, tunnel)


def _same_run(tunnel: Any, run: str) -> bool:
    try:
        tunnel.reload()
        return tunnel.status == "running" and _started_at(tunnel) == run
    except Exception:  # noqa: BLE001 - an unreadable run is unproven
        return False


def _start_in_ready_run(
    earner: Any, tunnel: Any, slug: str, *, restart: bool = False, client: Any = None, wait: bool = True
) -> bool:
    """Start (or restart) ``earner`` in ``tunnel``'s current run, only when that run is ready. Returns whether it did.

    Every earner start goes through here under the proxy's lock. This
    includes a new earner started by deploy_raw. Ready is read again here
    for the current run: an earner that joins a new run before its firewall is loaded
    could send from the box's own address. A shared tunnel this worker made
    has no restart policy (sidecar_kwargs) and the worker starts one only
    under that lock, so the run read here is the run the earner joins. A
    tunnel an older worker made (a shared one, or a legacy pair's) still has
    one, which the worker cannot take away, so nothing is started in it: a
    shared one is replaced first (_replace_restarting) and a legacy pair moves
    into the shared tunnel (_migrate_proxy), and the earner starts there. The
    run and isolated gate are still read again after every start (a person may
    start a tunnel by hand, or a gate may exit while the start is awaited), and
    when either fails, the earner is stopped again, and the heartbeat starts it
    once the run it is in is ready.

    ``wait`` False (the heartbeat's recovery, which holds _swap_lock for every
    proxy) never waits for a start Docker did not answer here: it raises
    _StartUnanswered, whose ``settle`` does that wait and the run check after
    it. _recover runs it in the background while still holding the proxy's
    lock, so no tunnel restarts before the start settles.
    """
    timeout = orchestrator._get_stop_timeout(slug)
    isolated = is_isolated(tunnel)

    def gate_up() -> bool:
        if not isolated:
            return True
        try:
            resolved = client if client is not None else orchestrator._get_client()
        except Exception:  # noqa: BLE001 - an unreadable gate is unproven
            return False
        return _gate_serves(resolved, tunnel, retry_transient=True)

    # Check the gate explicitly with a retry, after reading the inner's ready file.
    run = _ready_run(tunnel, check_gate=False)
    if _replaced_before_use(tunnel):
        logger.warning("The tunnel of %s is one %s; not starting it", earner.name, _why_replaced(tunnel))
        return False
    if run is None or not gate_up() or (isolated and not _same_run(tunnel, run)):
        logger.warning("The tunnel of %s is not ready; not starting it", earner.name)
        return False

    def check() -> bool:
        same = _same_run(tunnel, run)
        if same and isolated:
            same = gate_up() and _same_run(tunnel, run)
        if not same:
            logger.warning(
                "The tunnel of %s restarted while it started, or its gate stopped, or could not be read; stopping it",
                earner.name,
            )
            earner.stop(timeout=timeout)
        return same

    began = time.monotonic()
    try:
        if restart:
            earner.restart(timeout=timeout)
        else:
            earner.start()
    except Exception as exc:
        # No answer is not a refusal (orchestrator._outcome_unknown): Docker
        # may have started it. Watched by its own ID until it runs, and kept
        # only when the run read again after it is still this ready one. A
        # restart is not watched: it may be read running before its stop.
        if restart or not orchestrator._outcome_unknown(exc):
            check()
            raise

        def settle(cause: BaseException = exc) -> bool:
            try:
                orchestrator._await_start(None, str(earner.name), earner, began, cause)
            finally:
                same = check()
            return same

        if not wait:
            raise _StartUnanswered(str(earner.name), settle) from exc
        return settle()
    except BaseException:
        check()
        raise
    return check()


def _moving(client: Any, tunnel: Any, other: Any | None = None) -> list[str]:
    """Names of unfinished copy moves with a container in either tunnel."""
    proxy_id = _labels(tunnel).get(LABEL_PROXY, "")
    found = client.containers.list(all=True, filters={"label": [f"{LABEL_MANAGED}=true", f"{LABEL_PROXY}={proxy_id}"]})
    ids = {tunnel.id, getattr(other, "id", None)}
    names = {
        str(c.name): str(c.name).removesuffix(STAGED_SUFFIX).removesuffix(MOVING_SUFFIX) for c in found if _is_earner(c)
    }
    related = {names[str(c.name)] for c in found if str(c.name) in names and _tunnel_id_of(c) in ids}
    return [name for name, canonical in names.items() if name != canonical and canonical in related]


def _require_no_moves(client: Any, tunnel: Any, other: Any | None = None) -> None:
    if half := _moving(client, tunnel, other):
        raise RecoveryConflict(
            t(
                "err.proxy_tunnel.recovery_skipped_still_being_moved",
                half=", ".join(sorted(half)),
                n=len(half),
            )
        )


def _finish_staged(
    client: Any,
    staged: Any,
    current: Any | None,
    final: str,
    *,
    target: _StartApproval | None = None,
    chosen: str | None = None,
    keep: str | None = None,
) -> Any:
    """Finish a tunnel change a worker died in: the staged tunnel had proved its
    exit before any copy moved into it, so the copies left in ``current`` move
    across and it takes the final name. Returns the tunnel under ``final``.
    A staged tunnel that cannot prove its exit while ``current`` runs is undone
    instead (see _undo_staged).

    Refused while a copy in either tunnel is still half moved: recover_moves must
    settle it first, or its container aside would be taken for a copy.

    ``keep`` is the copy a deploy or Start is for (_hold_others_if_tripped):
    when a tunnel tripped, every other copy in it is held. ``chosen`` is the
    one an owner's Start is for, the only held copy that moves (_move_members):
    a deploy replaces its copy, so moving it would start it for nothing."""
    _require_no_moves(client, staged, current)
    members = _members(client, current) if current is not None else []
    _check_move_targets(client, members, target, chosen)
    if tripped(client, staged):
        if current is not None and not _replaced_before_use(current):
            _hold_others(client, staged, None)
            return _undo_staged(client, staged, current, f"The new tunnel of {final} tripped its watchdog")
        # Nothing to go back to, or one its copies cannot start in (an older
        # worker's): it starts and proves its exit below, which clears its trip
        # exit code. The trip is recorded on its copies first, so only their
        # owners' Starts run them (``keep`` is one).
        _hold_others(client, staged, keep)
    if _replaced_before_use(staged):
        raise ProxyTunnelError(t("err.proxy_tunnel.replaced_once_runs_worker_s", name=staged.name, final=final))
    run = getattr(staged, "status", "") == "running"
    before_start = _started_at(staged)
    attempted_start = False
    try:
        if not run:
            _gate_up(client, staged)
            attempted_start = True
            staged.start()
        _ready_with_gate(client, staged)
    except Exception:  # noqa: BLE001 - the detail may hold the proxy's secrets
        # Read the run that may have started here before cleanup can erase its watchdog file.
        staged_trip = False
        if is_isolated(staged) and (run or attempted_start):
            try:
                staged.reload()
                started = run or staged.status in _LIVE or _started_at(staged) != before_start
                staged_trip = started and _trip_seen(client, staged, after_stop=True) is not False
            except (DockerException, requests.exceptions.RequestException):
                staged_trip = True
        with contextlib.suppress(Exception):
            staged.stop(timeout=SIDECAR_STOP_SECONDS)
            staged.reload()
            if is_isolated(staged) and (run or (attempted_start and _started_at(staged) != before_start)):
                staged_trip |= _exited_killed(staged)
        with contextlib.suppress(Exception):
            if staged.status not in _LIVE:
                # Its gate must not hold the proxy session for an inner that is down.
                _stop_gate(client, staged)
        why = "runs but has no exit" if run else "could not start"
        if staged_trip or tripped(client, staged):
            _hold_others(client, staged, None)
        if current is None or _replaced_before_use(current):
            # Nothing to move back to (a heartbeat drops an empty final tunnel),
            # or its copies could not start there either: they stay where they
            # are, for a tunnel the caller's settings prove (_ensure_tunnel).
            logger.warning(
                "The new tunnel of %s %s, and %s",
                final,
                why,
                f"{current.name} is one {_why_replaced(current)}"
                if current is not None
                else f"no tunnel holds {final}",
            )
            raise _StagedUnusable(t("err.proxy_tunnel.staged_tunnel_unusable", final=final)) from None
        return _undo_staged(client, staged, current, f"The new tunnel of {final} {why}")
    ready_run = _ready_run(staged)
    if ready_run is None:
        raise ProxyTunnelError(t("err.proxy_tunnel.not_started_tunnel_not_ready", name=staged.name))
    _promote_tunnel(client, staged, current, final)
    if current is not None:
        if not _same_run(staged, ready_run):
            raise ProxyTunnelError(t("err.proxy_tunnel.not_started_tunnel_not_ready", name=staged.name))
        # A proven, promoted run now exists. Stop the old tunnel before
        # reading its final watchdog state so a late trip cannot be lost.
        live_gate_id = None
        try:
            gate = _gate_of(client, current)
            trip = _exited_tripped(gate) or _exited_killed(gate)
            if gate is not None and gate.status not in ("created", "exited", "dead"):
                live_gate_id = gate.id
            current.stop(timeout=SIDECAR_STOP_SECONDS)
            current.reload()
            gate = _gate_of(client, current)
            trip = (
                trip
                or _exited_tripped(current)
                or _exited_tripped(gate)
                or _exited_killed(current)
                or _exited_killed(gate)
                or (live_gate_id is not None and getattr(gate, "id", None) != live_gate_id)
            )
            if gate is not None and gate.status in ("created", "exited", "dead") and not trip:
                live_gate_id = None  # this gate already showed a clean stop
        except (DockerException, requests.exceptions.RequestException) as exc:
            logger.warning("Could not stop or read %s: %s", current.name, redact(str(exc)))
            trip = True
        if trip:
            _hold_others(client, current, keep)
        # An isolated tunnel's gate is no part of that stop and can still trip
        # while the copies move: the ones that moved are held then.
        _move_checked(client, current, staged, [], chosen, target, chosen, live_gate_id=live_gate_id)
        _remove_original(client, current, staged)
    logger.info("Finished moving the copies of %s into its new tunnel", final)
    return staged


class _StagedUnusable(ProxyTunnelError):
    """A staged tunnel that cannot prove its exit beside a final one its copies cannot start in (_finish_staged)."""


def _undo_staged(client: Any, staged: Any, current: Any, why: str) -> Any:
    """Undo a tunnel change whose staged tunnel never proved its exit, while
    ``current`` runs: the copies already in the staged tunnel go
    back into ``current`` and the staged tunnel goes. Returns ``current``.

    Retrying the staged tunnel on its own settings can fail for good (a login
    that no longer works), and a deploy's new settings are written only into
    ``current``. Moved back, every copy has an exit and a deploy can fix it."""
    try:
        # Its gate can still trip while the copies move back.
        _move_checked(client, staged, current, [], None, None, None)
    except Exception as exc:  # noqa: BLE001 - the detail may hold the proxy's secrets
        raise ProxyTunnelError(
            t("err.proxy_tunnel.copies_could_not_move_back", why=why, name=current.name, exc=redact(str(exc)))
        ) from None
    if _remove_original(client, staged, current):
        logger.warning("%s; its copies moved back into %s", why, current.name)
    return current


def _drop_if_empty(client: Any, tunnel: Any | None) -> list[str]:
    """Remove a shared tunnel, and its secret volume, once no earner lives in it."""
    if tunnel is None or not _is_shared(tunnel) or _members(client, tunnel):
        return []
    _remove_quietly(tunnel, SIDECAR_STOP_SECONDS)
    return [str(tunnel.name)]


# ---------------------------------------------------------------------------
# Deploy, stop, start, remove
# ---------------------------------------------------------------------------


def deploy(
    slug: str,
    proxy_id: int,
    earner: dict[str, Any],
    proxy: dict[str, Any],
    own_ip: str | None,
    *,
    only_if_running: bool = False,
    expected_container: str | None = None,
    deadline: float | None = None,
) -> dict:
    """Deploy (or replace) the proxied copy of ``slug`` through proxy ``proxy_id``.

    The proxy's shared tunnel is made ready first (see _ensure_tunnel): a
    second copy through a proxy that already has a ready tunnel on these
    settings creates only its earner and touches no other copy. Then the old
    earner of this copy goes (with its tunnel, when it is a legacy pair), and
    the new one is created inside the shared tunnel's namespace. A tunnel that
    cannot start therefore costs nothing.

    A routed service (the route mark names this proxy) gets a tunnel of its
    own instead; a tunnel it leaves goes once no copy is left in it. The mark
    is read under the lock that chooses the tunnel, so a routed deploy that
    finished while this one waited is seen, and its copy never lands in the
    proxy's shared tunnel beside other services.

    ``only_if_running`` replaces only a copy that runs and that the owner or
    the cap did not stop, and changes nothing otherwise (409). It is checked
    under the lock a stop takes, so a stop that came first always wins.

    The service's lock (route_gate.deploying) is held from the mark read to
    the earner, as every route change holds it: a route can never move while
    a copy built by the old one is still being made.

    ``deadline`` (time.monotonic(); by default DEPLOY_DEADLINE_SECONDS from
    now) is counted by the worker API from the request's arrival, as a direct
    deploy's is: past it, no earner is created and the running copy is not
    touched, however long the locks above or the tunnel's pull took. The UI
    holds the copy's ids for an unanswered deploy only that long and a few
    hours more (database.PENDING_IDENTITY_SECONDS).
    """
    if deadline is None:
        deadline = time.monotonic() + DEPLOY_DEADLINE_SECONDS
    with route_gate.deploying(slug), _deploy_lock(proxy_id):
        # The waits for both locks have no bound of their own.
        orchestrator._refuse_past(deadline, str(earner.get("image") or slug))
        if only_if_running:
            _require_running(slug, proxy_id)
        return _deploy(
            slug,
            proxy_id,
            earner,
            proxy,
            own_ip,
            own_tunnel=_routed_here(slug, proxy_id),
            deadline=deadline,
            expected_container=expected_container,
        )


def _routed_by_volumes(earner: Any, proxy_id: int) -> bool | None:
    """Whether ``earner`` ran as the routed service (True) or as a copy (False), by its mounts.

    A copy's named volumes are each ``<name>-p<proxy id>`` (proxies.copy_volumes),
    the service's own are not, and a copy never gets a host folder: a bind with
    no named volume is the routed service. None when it has no mounts at all,
    or named volumes of both kinds."""
    mounts = (getattr(earner, "attrs", None) or {}).get("Mounts") or []
    names = [str(m.get("Name")) for m in mounts if m.get("Type") == "volume" and m.get("Name")]
    if not names:
        return True if any(m.get("Type") == "bind" and m.get("Source") for m in mounts) else None
    copy = [name.endswith(f"-p{proxy_id}") for name in names]
    if any(copy) and not all(copy):
        return None
    return not copy[0]


def _require_running(slug: str, proxy_id: int) -> None:
    name = earner_name(slug, proxy_id)
    earner = _get(orchestrator._get_client(), name)
    try:
        stopped = name in held()
    except OSError as exc:
        raise ProxyTunnelError(t("err.proxy_tunnel.could_not_read_which_copies", exc=exc, name=name)) from None
    if not _is_ours(earner, slug, proxy_id) or stopped or getattr(earner, "status", "") not in _LIVE:
        raise ProxyTunnelError(t("err.proxy_tunnel.not_running_left", name=name))


def _deploy(
    slug: str,
    proxy_id: int,
    earner: dict[str, Any],
    proxy: dict[str, Any],
    own_ip: str | None,
    *,
    own_tunnel: bool = False,
    expected_container: str | None = None,
    deadline: float,
) -> dict:
    client = orchestrator._get_client()
    # A copy that holds NET_ADMIN or NET_RAW gets a namespace of its own, never
    # the proxy's shared one ("Isolated tunnels"). A routed service already has
    # its own tunnel; it is made isolated, or back, to match.
    isolated = needs_isolation(earner.get("cap_add"), earner.get("devices"))
    key = slug if own_tunnel else (slug + ISOLATED_SUFFIX if isolated else None)
    # Checked first: settings that cannot work (a host that does not resolve,
    # no tunnel image) fail fast, before a tunnel is created.
    secret_files(proxy, own_ip, shared_label(proxy_id, key))
    tunnel_image()
    name = earner_name(slug, proxy_id)
    if expected_container is not None:
        _require_settled_move(client, name)
        orchestrator.require_deploy_target(expected_container, orchestrator.deploy_target(client, name))
    # Pull before settling any old move or touching its tunnel. A timed-out
    # pull or a missing image leaves the old copy and both move IDs in place.
    image = str(earner["image"])
    if (refused := orchestrator._pull_until(client, image, deadline)) is not None:
        logger.warning("Failed to pull image %s: %s (trying local)", image, refused)
        try:
            client.images.get(image)
        except DockerException:
            raise orchestrator.ContainerRuntimeError(
                t("err.proxy_tunnel.not_available_worker_running_copy", image=image, refused=refused)
            ) from None
    if expected_container is None and any(
        _get(client, name + suffix) is not None for suffix in (STAGED_SUFFIX, MOVING_SUFFIX)
    ):
        with _swap_lock:
            orchestrator._refuse_past(deadline, image)
            _settle_move(client, name, 0)
    _require_settled_move(client, name)
    if expected_container is not None:
        orchestrator.require_deploy_target(expected_container, orchestrator.deploy_target(client, name))
    _settle_before_deploy(client, name, slug, proxy_id)
    # A new tunnel image is taken only when no other copy would be recreated
    # for it (see _ensure_tunnel): this copy's own earner is replaced anyway.
    # Including a staged tunnel's copies, which _ensure_tunnel may finish first.
    others = [
        m
        for tunnel_item in (
            _get(client, shared_tunnel_name(proxy_id, key)),
            _get(client, shared_tunnel_name(proxy_id, key) + STAGED_SUFFIX),
            # And one a failed redeploy left retired: _ensure_tunnel gives it its name back first.
            _get(client, shared_tunnel_name(proxy_id, key) + RETIRED_SUFFIX),
        )
        if _is_tunnel_for(tunnel_item, proxy_id, key)
        for m in _members(client, tunnel_item)
        if str(m.name) != name
    ]
    old = _get(client, name)
    old_tunnel = _tunnel_of(client, old if _is_ours(old, slug, proxy_id) else None, slug, proxy_id)
    # A route that replaces a copy, or a copy that replaces a route: the old
    # earner's live mounts are the other one's identity (the copy's <vol>-p<id>,
    # the service's own <vol>), so none is kept, and the spec's volumes are
    # mounted (deploy_raw keep_targets). With its tunnel gone, the old earner's
    # mounts tell (_routed_by_volumes); when they cannot, none is kept.
    switched = old_tunnel is not None and (_own_key(old_tunnel) == slug) != own_tunnel
    if old_tunnel is None and _is_ours(old, slug, proxy_id):
        was_routed = _routed_by_volumes(old, proxy_id)
        switched = was_routed is None or was_routed != own_tunnel
    if expected_container is not None:
        orchestrator.require_deploy_target(expected_container, orchestrator.deploy_target(client, name))
    tunnel, exit_info = _ensure_tunnel(
        client,
        proxy_id,
        proxy,
        own_ip,
        upgrade=not others,
        slug=key,
        deadline=deadline,
        keep=name,
        expected_container=expected_container,
        isolated=isolated,
    )
    # The old tunnel a new tunnel image left running with the old earner inside
    # (keep): removed below once the new earner runs, renamed back on a failure.
    retired = _get(client, shared_tunnel_name(proxy_id, key) + RETIRED_SUFFIX)
    if retired is None or old_tunnel is None or retired.id != old_tunnel.id or retired.id == tunnel.id:
        retired = None
    # Past the deadline (a slow tunnel start), the old copy is left as it was.
    try:
        orchestrator._refuse_past(deadline, image)
        try:
            # A stopped copy stays recorded as stopped until its replacement
            # runs: a worker that dies on the way never starts the old earner.
            was_held = name in held()
        except OSError as exc:
            raise ProxyTunnelError(t("err.proxy_tunnel.could_not_read_which_copies", exc=exc, name=name)) from None
        # The old earner is not removed here: deploy_raw replaces it, keeping it
        # aside until the new one runs and putting it back if the deadline passes
        # while it stops or the new one fails. Its legacy tunnel goes only after.
        previous = _get(client, name)
        orchestrator.require_deploy_target(expected_container, previous)
        if was_held:
            # The stop is cleared once the new earner runs; a marker the disk
            # will not take refuses the deploy now, before anything changes.
            _set_held(name, True, strict=True, rewrite=True)
        first = previous is None or not _is_ours(previous, slug, proxy_id)
        if not first:
            # Read now, while a failure changes nothing: a name a dead first
            # deploy left there is bound to the earner it left, before the
            # replacement exists, so it keeps saying that earner is not the
            # copy (a rollback puts it back) and never names the replacement,
            # even when clearing it after the deploy fails.
            try:
                stale_new = name in _read_names(NEW_MARKER)
            except OSError as exc:
                raise ProxyTunnelError(
                    t("err.proxy_tunnel.could_not_read_which_deploys_2", exc=exc, name=name)
                ) from None
            if stale_new:
                _bind_new(name, str(previous.id))
            # On disk before deploy_raw moves it aside: until this deploy says
            # how it ended, the old earner aside is the copy (_aside_is_copy).
            _set_kept(str(previous.id), True, strict=True)
        else:
            # No old earner to keep: until this deploy says how it ended, what
            # it creates is not the copy (_recorded_failed).
            _set_new(name, True, strict=True)
    except Exception:
        if retired is not None:
            _restore_retired(client, retired, tunnel)
        else:
            _drop_if_empty(client, tunnel)
        raise
    previous_id = "none" if first else str(previous.id)
    created_id = None

    def on_created(container_id: str) -> None:
        nonlocal created_id
        created_id = container_id
        _record_created(name, previous_id, container_id)

    def start_created(container: Any) -> None:
        _started_or_raise(container, tunnel, slug, client=client)

    def retire_replaced(original: Any, replacement: Any) -> None:
        try:
            _remove_original(client, original, replacement)
        except ProxyTunnelError:
            raise
        except Exception as exc:  # noqa: BLE001 - the successfully started copy can keep running
            logger.warning("Could not remove %s after deployment: %s", original.name, redact(str(exc)))

    try:
        container_id = orchestrator.deploy_raw(
            slug=slug,
            image=earner["image"],
            env=earner.get("env") or {},
            network_mode=f"container:{tunnel.id}",
            # Named volumes only, each the copy's own (app/proxies.earner_spec).
            volumes=earner.get("volumes") or None,
            moved_mounts=earner.get("moved_mounts") or None,
            keep_targets=set() if switched else None,
            cap_add=earner.get("cap_add"),
            devices=earner.get("devices"),
            command=earner.get("command"),
            labels={**(earner.get("labels") or {}), LABEL_PROXY: str(proxy_id)},
            resources=earner.get("resources"),
            category=(earner.get("labels") or {}).get(LABEL_CATEGORY, "bandwidth"),
            name=name,
            deadline=deadline,
            pulled=True,
            expected_container=expected_container,
            on_created=on_created,
            start_created=start_created,
            retire_replaced=retire_replaced,
        )
        # Recorded as done before it is reported, or undone below: a record
        # left saying otherwise would have the heartbeat undo it.
        _commit(client, name, None if first else previous, clear_new=first)
        _record_container(name, str(container_id))
        if first:
            _forget_created(name, previous_id, str(container_id))
    except Exception as exc:
        # docker-py's run leaves the container created when only its start
        # fails; the heartbeat would start it later, outside the owner's view.
        # Never the old earner deploy_raw put back. A removal Docker refuses
        # neither hides the deploy's own error nor skips the put back:
        # _settle_replaced tries it again, and _start_when_ready never starts a
        # failed one while the old earner is aside.
        # The failed one is recorded first, whatever state it is in (one whose
        # start got no answer can be "exited"): while Docker keeps it, the old
        # earner aside stays the copy, here and in every later heartbeat.
        # A read or a record that fails here (the daemon that did not answer the
        # start may not answer this either) skips neither the put back nor the
        # tunnel restore: the old earner aside stays the copy through KEPT_MARKER.
        # On a redeploy the new earner goes only while the old one is still
        # here to be put back: once deploy_raw has removed it (a commit that
        # failed after), or while Docker is removing it, the new one is the
        # only copy left. Not known: kept.
        try:
            left = _get(client, name)
            if (
                not isinstance(exc, orchestrator.DeployTargetChanged)
                and left is not None
                and left.id == created_id
                and (first or not _going(_get(client, str(previous.id))))
            ):
                _set_failed(str(left.id), True)
                with contextlib.suppress(Exception):
                    _remove_quietly(left, 2)
                    _set_failed(str(left.id), False)
                    left = None
            if first and (left is None or isinstance(exc, orchestrator.DeployTargetChanged)):
                _set_new(name, False)
            if created_id and (left is None or left.id != created_id):
                _forget_created(name, previous_id, created_id)
        except Exception as exc:  # noqa: BLE001 - the deploy's own error is the one reported
            logger.warning("Could not check what the failed deploy of %s left: %s", name, redact(str(exc)))
        with contextlib.suppress(Exception):
            _put_old_back(client, name, slug, proxy_id, was_held)
            if previous is not None and _get(client, name + orchestrator.REPLACED_SUFFIX) is None:
                _set_kept(str(previous.id), False)
        if retired is not None:
            _restore_retired(client, retired, tunnel)
        else:
            _drop_if_empty(client, tunnel)
        raise
    # The new earner runs, so the stop is cleared now, never before: a copy
    # left running while recorded as stopped is only not restarted after a
    # reboot, where one started while the owner or the cap stopped it earns
    # past the stop. A failure here is logged; the deploy is done.
    if was_held:
        # The trip record first: a stop and a trip both still recorded have the
        # heartbeat stop the new earner (_stop_watchdog_held), so one write the
        # disk refuses here must never leave both. Under the lock every marker
        # write takes: a trip another proxy records meanwhile is kept.
        with _held_lock:
            _clear_trip_record(name)
        _set_held(name, False)
    if not first and stale_new:
        # Names the old earner, which is gone: one left behind names nothing.
        _set_new(_new_key(name, str(previous.id)), False)
    # The volumes its image declared went with the old earner when it was
    # removed before its replacement: the new copy starts on fresh ones.
    if previous is not None and previous.id != container_id and _is_ours(previous, slug, proxy_id):
        _remove_anonymous_volumes(client, previous)
    # The old copy's legacy tunnel, now that no earner needs its namespace.
    # The new earner already runs: a Docker error here leaves a tunnel with no
    # copy behind, and never reports the deploy as failed.
    try:
        legacy = _get(client, tunnel_name(slug, proxy_id))
    except Exception as exc:  # noqa: BLE001 - logged; the deploy is done
        logger.warning("Could not look for the legacy tunnel of %s: %s", name, redact(str(exc)))
        legacy = None
    for candidate in {
        tunnel_item.id: tunnel_item
        for tunnel_item in (old_tunnel, legacy)
        if tunnel_item is not None and tunnel_item.id != tunnel.id
    }.values():
        if _is_tunnel(candidate, proxy_id) and (_is_shared(candidate) or _is_ours(candidate, slug, proxy_id)):
            try:
                with _swap_lock:
                    _remove_original(client, candidate, tunnel)
            except Exception as exc:  # noqa: BLE001 - logged; the deploy is done
                logger.warning(
                    "Could not remove %s, the legacy tunnel of %s: %s", candidate.name, name, redact(str(exc))
                )
    return {"container_id": container_id, "tunnel_id": tunnel.id, "exit": exit_info}


def _commit(client: Any, name: str, previous: Any | None, *, clear_new: bool) -> None:
    """Record that the deploy of ``name`` went through, before it is reported. ProxyTunnelError when it cannot.

    The heartbeat undoes the earner of a first deploy still recorded
    (NEW_MARKER), and the earner beside an old earner still recorded aside
    (KEPT_MARKER). So the first record is cleared (``clear_new``: this deploy
    wrote it; one a redeploy found is bound to the old earner), and the second is cleared or its
    old earner is gone, before the deploy is reported as done. When that
    cannot be done the caller undoes the deploy: the old earner is never lost,
    and a deploy reported as done is never undone.
    """
    if clear_new and not _set_new(name, False):
        raise ProxyTunnelError(t("err.proxy_tunnel.not_deployed_worker_could_not", name=name))
    if previous is None or _set_kept(str(previous.id), False):
        return
    # deploy_raw removes the old earner once the new one runs, so one gone (by
    # id, whatever its name) leaves a record that names nothing: done. One
    # Docker would not remove then is a leftover now: it goes before the
    # deploy is reported.
    try:
        aside = _get(client, str(previous.id))
    except Exception as exc:  # noqa: BLE001 - reported; the caller keeps the new earner (not known gone)
        raise ProxyTunnelError(
            t("err.proxy_tunnel.may_not_have_been_replaced", name=name, exc=redact(str(exc)))
        ) from None
    if aside is None or str(aside.name) == name:
        return
    try:
        _remove_original(client, aside, _get(client, name))
    except Exception as exc:  # noqa: BLE001 - reported, and the deploy undone
        # A removal can take effect and still error (a timed-out DELETE): one
        # gone after all, or one Docker is still removing (it can never run or
        # be put back again), is a success, never a failure reported over the
        # new copy, which is then the only one left.
        with contextlib.suppress(Exception):
            if _going(_get(client, str(previous.id))):
                return
        raise ProxyTunnelError(
            t("err.proxy_tunnel.not_replaced_worker_could_not", name=name, exc=redact(str(exc)))
        ) from None


def _put_old_back(client: Any, name: str, slug: str, proxy_id: int, was_held: bool) -> None:
    """After a failed redeploy, the old earner deploy_raw kept: under its name, held if it was, running if it should.

    deploy_raw leaves it aside when the failed container still held the name
    (removed since), and never starts it itself (see orchestrator._start_again):
    it is started here only once its tunnel says it is ready, as the heartbeat
    would. The caller holds the proxy's lock.
    """
    if was_held:
        # The deploy keeps the stop until its earner runs; recorded again in
        # case it went, first, so no step below that fails can skip it: the
        # heartbeat would then give the old earner its name back and start it.
        _set_held(name, True)
    if (aside := _get(client, name + orchestrator.REPLACED_SUFFIX)) is not None:
        _settle_replaced(client, aside)
    if was_held:
        return
    old = _get(client, name)
    if old is None or not _is_ours(old, slug, proxy_id):
        return
    sidecar = _tunnel_of(client, old, slug, proxy_id)
    if sidecar is not None and _read_exit(sidecar) is not None:
        _start_when_ready(old, sidecar, slug, ready=True)


def _settle_before_deploy(
    client: Any, name: str, slug: str, proxy_id: int, *, expected: str | None = None, for_start: bool = False
) -> None:
    """Settle an old earner a failed redeploy left aside, before a deploy or a start touches anything.

    deploy_raw takes a ``<name>-replaced`` of the same copy for a leftover and
    removes it (orchestrator._move_aside). After a failed redeploy whose
    container Docker would not remove, that aside is the real copy: it is put
    back first, and while the failed container still holds the name the deploy
    (or start, which would run the failed one) is refused. The caller holds the
    proxy's lock.
    """
    aside_name = name + orchestrator.REPLACED_SUFFIX
    aside = _get(client, aside_name)
    if not _is_aside_of(aside, name):
        return  # none, or not this copy's old earner: deploy_raw's to handle, as before
    try:
        _settle_replaced(client, aside, expected=expected)
    except (RecoveryConflict, orchestrator.DeployTargetChanged):
        raise
    except Exception as exc:  # noqa: BLE001 - what is left is checked below
        logger.warning("Could not settle %s before a deploy: %s", aside_name, redact(str(exc)))
    current = _get(client, name)
    if not _is_aside_of(aside := _get(client, aside_name), name):
        return
    if not (_is_ours(current, slug, proxy_id) and _is_earner(current)):
        # The name is free and the aside could not get it back: it is the copy,
        # and a deploy now would be undone by the heartbeat that settles it.
        raise ProxyTunnelError(t("err.proxy_tunnel.left_previous_copy_could_not", name=name, aside_name=aside_name))
    try:
        failed = _aside_is_copy(current, aside)
    except OSError:
        failed = True  # not known: the copy aside is never taken for a leftover
    if not failed and not for_start and _held_with_committed_aside(current, aside):
        # Its owner stopped the committed copy: no start proves it ready, and
        # none should. The records prove the redeploy went through (_commit),
        # so the aside is no one's rollback target, and waiting for a start
        # would refuse every Redeploy. It goes; the Redeploy replaces the held copy.
        _remove_quietly(aside, 2, volumes=False)
        _remove_anonymous_volumes(client, aside)
        _forget_created(name, str(aside.id), str(current.id))
        return
    if failed or not for_start:
        raise ProxyTunnelError(t("err.proxy_tunnel.left_docker_has_not_yet", name=name, aside_name=aside_name))


def _held_with_committed_aside(current: Any, aside: Any) -> bool:
    try:
        return str(current.name) in held() and _committed_aside(current, aside)
    except OSError:
        return False  # not known: the aside stays, and the deploy is refused as before


def _settle_replaced(client: Any, aside: Any, *, expected: str | None = None) -> str | None:
    """Settle a redeploy using the IDs it recorded, under the proxy's lock."""
    aside_name = str(aside.name)
    name = aside_name.removesuffix(orchestrator.REPLACED_SUFFIX)
    if name == aside_name or not _is_aside_of(aside, name):
        return None
    if any(_get(client, name + suffix) is not None for suffix in (STAGED_SUFFIX, MOVING_SUFFIX)):
        # The copy is half moved (a free name is the move's to finish, never
        # this older aside's): recover_moves settles the move first, as a
        # deploy waits for it (_require_settled_move).
        return None
    current = orchestrator.deploy_target(client, name)
    orchestrator.require_deploy_target(expected, current)
    if current is None:
        aside.rename(name)
        _set_kept(str(aside.id), False)
        return f"restored {name}"
    if current.id == aside.id:
        return None  # one container under both names: a stale read of one already restored
    _require_resolved_deploy(current, aside)
    try:
        failed = _aside_is_copy(current, aside)
    except OSError as exc:
        # Not known whether the deploy went through: both stay as they are.
        logger.warning("Could not read which replacements failed (%s); %s is left aside", exc, aside_name)
        return None
    if failed:
        # deploy_raw keeps the old one aside for exactly this: the failed one
        # goes first (a refusal raises, and both stay as they are).
        _remove_quietly(current, 2)
        _set_failed(str(current.id), False)
        aside.rename(name)
        _set_kept(str(aside.id), False)
        _forget_created(name, str(aside.id), str(current.id))
        return f"restored {name}"
    # The committed copy may have since exited. Give it the same checked
    # start that the heartbeat would before collecting the original.
    current.reload()
    tunnel = _get(client, _tunnel_id_of(current))
    if _is_tunnel(tunnel) and name not in held():
        action = earner_action(current, tunnel, True)
        if action in ("start", "restart"):
            _started_or_raise(current, tunnel, _labels(current).get(LABEL_SERVICE, ""), restart=action == "restart")
    _remove_original(client, aside, current)
    _remove_anonymous_volumes(client, aside)
    _forget_created(name, str(aside.id), str(current.id))
    return f"removed {aside_name}"


def _is_aside_of(aside: Any | None, name: str) -> bool:
    """Whether ``aside`` is the copy ``name``'s own earner (by its labels), so one _settle_replaced handles."""
    labels = _labels(aside)
    pid = labels.get(LABEL_PROXY, "")
    return (
        aside is not None
        and _is_earner(aside)
        and pid.isdigit()
        and name == earner_name(labels.get(LABEL_SERVICE, ""), int(pid))
    )


_LIVE = ("running", "restarting")
_ANONYMOUS_VOLUME = re.compile(r"[0-9a-f]{64}")


def _remove_anonymous_volumes(client: Any, container: Any) -> None:
    """The anonymous volumes a removed ``container`` had, as ``remove(v=True)`` would have taken them."""
    for mount in (getattr(container, "attrs", None) or {}).get("Mounts") or []:
        name = str(mount.get("Name") or "")
        if mount.get("Type") == "volume" and _ANONYMOUS_VOLUME.fullmatch(name):
            # One still in use or already gone is left: a leftover volume only.
            with contextlib.suppress(Exception):
                client.volumes.get(name).remove()


def stop(slug: str, proxy_id: int) -> dict[str, Any]:
    """Stop one copy. The answer says whether it was running (``was_running``).

    Docker answers a stop of a stopped container with success, so the cap asks
    this to tell a copy it stopped from one the owner had already stopped.
    A stop whose record may not survive a power cut still answers, as a start
    does (_started): ``durable`` False and a ``warning``.

    The stop is written down first (HELD_MARKER), so a stop that fails halfway
    is never undone by the heartbeat. The shared tunnel stops too once no copy
    that should run is left in it. A legacy pair stops as before: tunnel first.
    """
    with _deploy_lock(proxy_id):
        return _stop(slug, proxy_id)


def _stop(slug: str, proxy_id: int) -> dict[str, Any]:
    client = orchestrator._get_client()
    name = earner_name(slug, proxy_id)
    earner = _get(client, name)
    earner = earner if _is_ours(earner, slug, proxy_id) else None
    tunnel = _tunnel_of(client, earner, slug, proxy_id)
    # A worker that died mid-move (_clone_into) may leave the copy only as its
    # two halves, aside and staged, with no tunnel of its own to find it by, and
    # a failed redeploy only as its old earner aside (<name>-replaced). The
    # heartbeat gives one of them the name later (recover_moves,
    # _settle_replaced) and would start it: the stop is written down for it all
    # the same, and they stop.
    halves = tuple(
        c
        for c in (
            _get(client, name + MOVING_SUFFIX),
            _get(client, name + STAGED_SUFFIX),
            _get(client, name + orchestrator.REPLACED_SUFFIX),
        )
        if _is_ours(c, slug, proxy_id) and _is_earner(c)
    )
    if earner is None and tunnel is None and not halves:
        raise ValueError(t("err.proxy_tunnel.no_proxied_copy_through_proxy", slug=slug, proxy_id=proxy_id))
    try:
        was_held = name in held()
    except OSError as exc:
        raise ProxyTunnelError(t("err.proxy_tunnel.could_not_read_which_copies", exc=exc, name=name)) from None
    tunnel_live = tunnel is not None and getattr(tunnel, "status", "") in _LIVE
    # was_running is "the owner wanted this copy running", for the cap to mark
    # it for its reset. A copy the owner never stopped is wanted in any form
    # and state: down for its tunnel, after a reboot, or left as a half or an
    # aside, the heartbeat would start it. A held one is not, unless it still
    # runs: a stop that failed halfway (an error, so the cap did not mark it)
    # and is tried again must still be marked. A named earner outside a
    # shared tunnel (in its own legacy tunnel, or one that is gone) is the
    # exception: an older worker's stop left no marker, the heartbeat never
    # starts it, and Docker restarts a legacy tunnel unless its owner stopped
    # it (_status), so down and unheld means stopped by its owner. So is a
    # legacy tunnel left with no earner. They count only live, or the tunnel
    # live and the copy not held. A copy with halves or an aside keeps the
    # rule, named earner or not: migrate_legacy moves only a pair that was
    # wanted running.
    live = any(getattr(c, "status", "") in _LIVE for c in (earner, *halves) if c is not None)
    if not halves and not _is_shared(tunnel):  # a named earner or a legacy tunnel: _stop raised on neither
        was_running = live or (tunnel_live and not was_held)
    else:
        was_running = not was_held or live
    try:
        _set_held(name, True, strict=True)
    except _RecordNotFlushed as exc:
        # The marker says stopped, but a power cut may lose it: the copy is
        # stopped all the same, the safe way, and the answer says so. Never an
        # error: the cap would read it as "could not stop" and never mark the
        # copy, and a second stop finds it held (was_running False), so its
        # reset would never start it again.
        ran, half_failure, gate_failure = _halt(client, slug, earner, tunnel, tunnel_live, was_running, halves)
        warning = Reason("reason.tunnel.stop_not_durable", name=name, error=str(exc))
        return _stopped(name, ran, half_failure, warning, durable=False, gate_failure=gate_failure)
    ran, half_failure, gate_failure = _halt(client, slug, earner, tunnel, tunnel_live, was_running, halves)
    return _stopped(name, ran, half_failure, gate_failure=gate_failure)


def _stopped(
    name: str,
    was_running: bool,
    half_failure: Exception | None,
    warning: str | None = None,
    *,
    durable: bool = True,
    gate_failure: Exception | None = None,
) -> dict[str, Any]:
    """The answer of a stop that stopped the copy: ``was_running``, and ``durable`` False and a ``warning`` when due.

    A half of an interrupted move, or an old earner aside, that could not stop (_halt) is a warning, never
    an error: the copy and its tunnel are down and the stop is in the marker, so
    an error would make the cap read "could not stop" and never mark the copy,
    and a second stop finds it held (was_running False), so its reset would
    never start it again. A gate that could not stop (``gate_failure``) is a warning for the same reason."""
    out: dict[str, Any] = {"was_running": was_running}
    notes = [warning] if warning else []
    if half_failure is not None:
        notes.append(
            f"{name} was stopped, but what an interrupted move or redeploy left of it could not be stopped ({half_failure}). "
            "Stop it again."
        )
    if gate_failure is not None:
        notes.append(
            f"{name} was stopped, but the gate of its tunnel could not be stopped ({redact(str(gate_failure))}). "
            "Stop it again."
        )
    if not durable:
        out["durable"] = False
    if notes:
        out["warning"] = " ".join(notes)
        if len(notes) == 1 and isinstance(notes[0], Reason):
            # The UI rewords it for its reader (i18n.reword); the English stays for logs and old UIs.
            out["warning_wire"] = wire(notes[0])
    return out


def _halt(
    client: Any, slug: str, earner: Any, tunnel: Any, tunnel_live: bool, was_running: bool, halves: tuple[Any, ...] = ()
) -> tuple[bool, Exception | None, Exception | None]:
    """_stop's work once the stop is in the marker: the earner down, and its tunnel when no copy in it should run.

    ``halves`` are what a move a worker died in, or a failed redeploy, left of the copy (_stop): down too.
    A half that cannot stop never keeps the earner and its tunnel up. One that
    was down (the usual case: the member stops before its rename, and a clone
    is not started) never makes the stop an error: its first failure is
    returned with ``was_running``, for the answer's warning (_stopped). One
    that still runs is raised once the earner and the tunnel are down, as a
    failure to stop the earner is: the copy still runs, so the cap must retry.

    A gate that cannot stop is returned third, for a warning, never raised: the
    copy and its tunnel are down, and an error would make the cap's retry find
    the copy down and never mark it for its reset."""
    half_failure = None
    gate_failure = None
    live_failure = None
    for half in halves:
        was_live = getattr(half, "status", "") in _LIVE
        try:
            half.stop(timeout=orchestrator._get_stop_timeout(slug))
        except NotFound:
            pass
        except Exception as exc:  # noqa: BLE001 - a warning, or raised once the earner and the tunnel are down
            if was_live:
                live_failure = live_failure or exc
            else:
                half_failure = half_failure or exc
    if tunnel is not None and not _is_shared(tunnel):
        tunnel.stop(timeout=SIDECAR_STOP_SECONDS)
        try:
            _stop_gate(client, tunnel, strict=True)
        except Exception as exc:  # noqa: BLE001 - a warning; the earner still stops
            gate_failure = exc
        if earner is not None:
            earner.stop(timeout=orchestrator._get_stop_timeout(slug))
        if live_failure is not None:
            raise live_failure
        return was_running, half_failure, gate_failure
    failure = live_failure
    if earner is not None:
        try:
            earner.stop(timeout=orchestrator._get_stop_timeout(slug))
        except Exception as exc:  # noqa: BLE001 - raised below, after the tunnel
            failure = failure or exc
    if tunnel is not None:
        # Also when the earner did not stop: with no copy that should run left,
        # stopping the tunnel cuts the earner's way out all the same. The gate
        # stops also when its tunnel already exited.
        try:
            stopped = held()
        except OSError:
            stopped = None  # the tunnel keeps running: safe, and the next stop tries again
        if stopped is not None and not any(str(m.name) not in stopped for m in _members(client, tunnel)):
            if tunnel_live:
                tunnel.stop(timeout=SIDECAR_STOP_SECONDS)
            try:
                _stop_gate(client, tunnel, strict=True)
            except Exception as exc:  # noqa: BLE001 - a warning, as above
                gate_failure = exc
    if failure is not None:
        raise failure
    return was_running, half_failure, gate_failure


def start(
    slug: str,
    proxy_id: int,
    proxy: dict[str, Any] | None = None,
    own_ip: str | None = None,
    *,
    expected_container: str | None = None,
    expected_containers: dict[str, str] | None = None,
    unless_tripped: bool = False,
) -> dict[str, Any]:
    """Start one copy: its tunnel ready first, then the earner.

    ``proxy`` is the proxy as it is stored now, so an edit (a new password,
    port, auth key or exit node) reaches the tunnel on this start; see
    _ensure_tunnel for how a tunnel on other settings is replaced. A legacy
    pair is moved into the shared tunnel on the way. Without ``proxy`` (a UI
    older than this worker) the tunnel is only started, its proxy address
    looked up again.

    The earner is restarted rather than started when it is still running in a
    namespace the tunnel left behind. It holds the service's lock as a
    deploy does: a copy whose tunnel is gone is rebuilt by the route it reads.

    ``unless_tripped``: the traffic cap's start, which is nobody's Start. It is
    refused (TunnelTripped) when the copy's tunnel watchdog stopped the tunnel,
    before the copy's hold is touched: the hold stays until the owner's Start.
    """
    with route_gate.deploying(slug), _deploy_lock(proxy_id):
        try:
            approval: dict[str, Any] = {}
            if expected_containers is not None:
                approval["expected_containers"] = expected_containers
            if unless_tripped:
                approval["unless_tripped"] = True
            return _start(slug, proxy_id, proxy, own_ip, expected_container, **approval)
        except orchestrator.PastDeadline:
            # Only a start's tunnel image pull has a deadline here (_pull_deadline):
            # not the deploy limit the error names, nor a setting to fix.
            raise ProxyTunnelError(
                t(
                    "err.proxy_tunnel.not_started_tunnel_image_took",
                    slug=earner_name(slug, proxy_id),
                    replace_pull_seconds=REPLACE_PULL_SECONDS,
                ),
                503,
            ) from None


def _start(
    slug: str,
    proxy_id: int,
    proxy: dict[str, Any] | None,
    own_ip: str | None,
    expected_container: str | None,
    *,
    expected_containers: dict[str, str] | None = None,
    unless_tripped: bool = False,
) -> dict[str, Any]:
    client = orchestrator._get_client()
    name = earner_name(slug, proxy_id)
    if expected_containers is not None:
        if slug not in expected_containers or any(
            not re.fullmatch(r"[a-z0-9][a-z0-9_-]*", copy_slug) or not re.fullmatch(r"[0-9a-f]{64}", cid)
            for copy_slug, cid in expected_containers.items()
        ):
            raise ProxyTunnelError(t("err.proxy_tunnel.expected_full_docker_ids_all"), 422)
        expected_container = expected_containers[slug]
    elif expected_container == "none":
        # A Start needs its earner, so "none" can never be the container meant.
        # It says only that the caller saw no saved ID: this worker's own record applies.
        expected_container = None
    # The old earner a failed redeploy left aside is the copy, never the
    # failed container under its name.
    earner = orchestrator.deploy_target(client, name)
    move_aside = None
    move_phase = None
    try:
        _require_settled_move(client, name)
    except RecoveryConflict:
        move_aside = _get(client, name + MOVING_SUFFIX)
        move_phase = _committed_move(client, name, earner, move_aside)
        if move_phase is None or (unless_tripped and move_phase != "committed"):
            raise
    if expected_container is not None:
        orchestrator.require_deploy_target(expected_container, earner)
    if earner is not None:
        _require_resolved_deploy(earner, _get(client, name + orchestrator.REPLACED_SUFFIX))
    _settle_before_deploy(client, name, slug, proxy_id, expected=expected_container, for_start=True)
    earner = orchestrator.deploy_target(client, name)
    not_durable = None
    hold_cleared = False

    def clear_start_hold(*, for_move: bool = False, cap_tunnel_id: str = "") -> _RecordNotFlushed | None:
        nonlocal not_durable, hold_cleared
        if cap_tunnel_id:
            try:
                _check_move_tunnel_trip(client, cap_tunnel_id, name, check_running=True)
            except (DockerException, requests.exceptions.RequestException):
                raise TunnelTripped(f"{name}: {t('fleet.copy.tripped')}", 409) from None
        not_durable = _clear_held_for_start(name, strict_trip=True) if for_move else _clear_held_for_start(name)
        hold_cleared = True
        return not_durable

    clear_move_hold = partial(clear_start_hold, for_move=True)
    if not _is_ours(earner, slug, proxy_id):
        raise ValueError(t("err.proxy_tunnel.no_proxied_copy_through_proxy", slug=slug, proxy_id=proxy_id))
    # One a deploy that failed or never said it went through left is never the
    # copy: never started, as the heartbeat never starts it (it removes it).
    try:
        unfinished = _recorded_failed(earner)
    except OSError as exc:
        raise ProxyTunnelError(t("err.proxy_tunnel.could_not_read_which_deploys", exc=exc, name=name)) from None
    if unfinished:
        raise ProxyTunnelError(t("err.proxy_tunnel.not_started_deploy_did_not", name=name))
    tunnel = _tunnel_of(client, earner, slug, proxy_id)
    # The cap's start: refused while the tunnel holds its trip exit code, or the
    # copy its own watchdog hold (another copy's Start clears the exit code).
    if unless_tripped:
        try:
            # The tunnel's exit code is gone once another copy's Start ran it again; the record is not.
            trip = tripped(client, tunnel) or name in tripped_copies()
        except OSError:
            trip = True  # not known: the cap waits, the owner's Start still runs it
        if trip:
            raise TunnelTripped(f"{name}: {t('fleet.copy.tripped')}", 409)
    # The copy a trip seen from here on leaves free to start. A cap's start is
    # nobody's Start, so such a trip holds its copy too, and it is refused below.
    chosen: str | None = None if unless_tripped else name
    if tunnel is not None and not _is_shared(tunnel) and proxy is None:
        return _start_legacy(slug, earner, tunnel, name, cap=unless_tripped)
    obsolete = tunnel is not None and _replaced_before_use(tunnel)
    missing_destination = proxy is not None and (tunnel is None or _tunnel_id_of(earner) != tunnel.id)
    if move_phase == "committed" and (obsolete or missing_destination):
        with _swap_lock:
            retired_move = _retire_committed_move_original(client, name, move_aside)
        if not retired_move:
            raise ProxyTunnelError(t("err.proxy_tunnel.not_started_not_tunnel_proved", name=name))
        move_phase = None
    if expected_containers is None:
        saved = expected_container if expected_container is not None else _recorded_containers().get(name, "none")
        target = _StartApproval(name, {name: saved}, clear_hold=clear_move_hold, unless_tripped=unless_tripped)
    else:
        target = _StartApproval(
            name,
            {earner_name(copy_slug, proxy_id): cid for copy_slug, cid in expected_containers.items()},
            grouped=True,
            clear_hold=clear_move_hold,
            unless_tripped=unless_tripped,
        )
    if proxy is not None and move_phase is not None:
        # A move already owns this copy. Apply supplied settings to its actual
        # tunnel without starting a second move while the original is aside.
        key = _own_key(tunnel)
        final = shared_tunnel_name(proxy_id, key)
        if (
            not _is_tunnel_for(tunnel, proxy_id, key)
            or _replaced_before_use(tunnel)
            or str(tunnel.name) != final
            or _promotion_pending(final)
        ):
            raise ProxyTunnelError(t("err.proxy_tunnel.not_started_not_tunnel_proved", name=name))
        files, secrets = _tunnel_settings(proxy, own_ip, shared_label(proxy_id, key))
        try:
            shared, exit_info = _in_place(
                client,
                tunnel,
                proxy,
                own_ip,
                files,
                secrets,
                deadline=_pull_deadline(),
                chosen=chosen,
                cap_copy=name if unless_tripped else None,
            )
        except _Broken as exc:
            retired_move = False
            if move_phase == "committed":
                with _swap_lock:
                    retired_move = _retire_committed_move_original(client, name, move_aside)
            if retired_move:
                return _start(
                    slug,
                    proxy_id,
                    proxy,
                    own_ip,
                    earner.id,
                    expected_containers=expected_containers,
                    unless_tripped=unless_tripped,
                )
            raise ProxyTunnelError(
                t("err.proxy_tunnel.docker_could_not_start_not", name=tunnel.name, exc=exc, name2=name)
            ) from None
    elif proxy is not None:
        cap_copy = name if unless_tripped else None
        # A routed service keeps its own tunnel; anything else is a shared copy,
        # or one with an isolated tunnel of its own when it holds NET_ADMIN or NET_RAW.
        isolated = _member_needs_isolation(earner)
        if _is_shared(tunnel):
            key = _own_key(tunnel)
        elif _routed_here(slug, proxy_id):
            key = slug
        else:
            key = slug + ISOLATED_SUFFIX if isolated else None
        final = shared_tunnel_name(proxy_id, key)
        # A recorded promotion first, as _ensure_tunnel does: the reclaim
        # would give the final name to a third tunnel the record cannot name.
        _recover_tunnel_promotion(client, proxy_id, key, final)
        _reclaim_retired(client, proxy_id, key, final)
        retired = _get(client, final + RETIRED_SUFFIX)
        held_in = _get(client, name)
        if (
            _is_tunnel_for(retired, proxy_id, key)
            and not _replaced_before_use(retired)
            and held_in is not None
            and _tunnel_id_of(held_in) == retired.id
        ):
            # An earner a failed redeploy left in its old tunnel under the retired
            # name, which could not get its name back (another copy holds it):
            # that tunnel takes the settings and starts in place, and the earner
            # starts there, never recreated, which would lose its writable layer.
            # Not an older worker's tunnel, where no earner starts: its earner
            # is recreated in the tunnel under the name instead, below.
            # In place rewrites every file (own_ip too, which the leak guard
            # reads; an unknown one keeps the recorded address) and redacts the
            # old and new credentials from its errors.
            # The tunnel gets its name back once that name is free; a deploy
            # replaces both.
            files, secrets = _tunnel_settings(proxy, own_ip, shared_label(proxy_id, key))
            try:
                shared, exit_info = _in_place(
                    client,
                    retired,
                    proxy,
                    own_ip,
                    files,
                    secrets,
                    deadline=_pull_deadline(),
                    chosen=chosen,
                    cap_copy=cap_copy,
                )
            except _Broken as exc:
                raise ProxyTunnelError(
                    t("err.proxy_tunnel.docker_could_not_start_not", name=retired.name, exc=exc, name2=name)
                ) from None
        else:
            if _tunnel_id_of(earner) != getattr(_get(client, final), "id", None):
                _move_expected(client, earner, target)
            shared, exit_info = _ensure_tunnel(
                client,
                proxy_id,
                proxy,
                own_ip,
                slug=key,
                deadline=_pull_deadline(),
                move_target=target,
                isolated=isolated,
                starting=chosen,
                cap_copy=cap_copy,
            )
    else:
        if tunnel is None:
            raise ProxyTunnelError(t("err.proxy_tunnel.tunnel_gone_start_dashboard_current", name=name))
        tunnel.reload()
        final = shared_tunnel_name(proxy_id, _own_key(tunnel))
        if _is_shared(tunnel) and (
            _replaced_before_use(tunnel)
            or str(tunnel.name) == _replacement_backup_name(final, tunnel)
            or _promotion_pending(final)
        ):
            # Finish an interrupted promotion or use the tunnel's saved settings
            # to replace it before starting its copies.
            tunnel, exit_info = _replace_restarting(
                client, tunnel, deadline=_pull_deadline(), move_target=target, chosen=chosen
            )
            earner = _get(client, name)
            if earner is None:
                raise ProxyTunnelError(t("err.proxy_tunnel.disappeared_while_tunnel_replaced", name=name))
            if unless_tripped and _tunnel_id_of(earner) != tunnel.id:
                # The cap held its own copy, and a cap's start is nobody's
                # Start, so the replacement left it in the old tunnel
                # (_move_members). It moves here, as with sent settings below,
                # once no trip holds it: a trip during the replacement did.
                source = _source_tunnel(client, earner, proxy_id)
                try:
                    trip = name in tripped_copies() or (source is not None and tripped(client, source))
                except OSError:
                    trip = True
                if trip:
                    raise TunnelTripped(f"{name}: {t('fleet.copy.tripped')}", 409)
                with _swap_lock:
                    # And during the move: a trip of the old tunnel before it
                    # goes holds the copy and refuses this start.
                    _move_copy_checked(client, earner, source, tunnel, target=target, exempt=None)
                    if source is not None:
                        try:
                            _remove_original(client, source, tunnel)
                        except ProxyTunnelError:
                            raise
                        except Exception as exc:  # noqa: BLE001 - the copy runs; the heartbeat retires the old tunnel
                            logger.warning(
                                "Could not remove %s after %s moved: %s", source.name, name, redact(str(exc))
                            )
                earner = _get(client, name)
                if earner is None:
                    raise ProxyTunnelError(t("err.proxy_tunnel.disappeared_while_tunnel_replaced", name=name))
            if _tunnel_id_of(earner) != tunnel.id:
                # The ready run read below must be the one the earner joins.
                raise ProxyTunnelError(t("err.proxy_tunnel.not_started_not_tunnel_proved", name=name))
        else:
            if tunnel.status == "running" and is_isolated(tunnel) and not _gate_running(client, tunnel):
                # An isolated tunnel's /run/ready outlives its gate (as in
                # _in_place): a new run with a new gate, never the old file.
                logger.warning("The gate of %s is down; restarting the tunnel with a new gate", tunnel.name)
                with contextlib.suppress(APIError):
                    tunnel.stop(timeout=SIDECAR_STOP_SECONDS)
                tunnel.reload()
                if tunnel.status == "running":
                    raise ProxyTunnelError(t("err.proxy_tunnel.docker_did_not_stop_gate_down", name=tunnel.name))
            if tunnel.status != "running":
                _hold_others_if_tripped(client, tunnel, chosen)
                refresh_proxy_ip(tunnel)
                if unless_tripped and move_phase is not None:
                    try:
                        _gate_up(client, tunnel, keep_trip=True)
                    except ProxyTunnelError as gate_error:
                        try:
                            gate_tripped = tripped(client, tunnel)
                        except (DockerException, requests.exceptions.RequestException):
                            raise gate_error from None
                        if gate_tripped:
                            _restore_start_hold(name, watchdog=True)
                            raise TunnelTripped(f"{name}: {t('fleet.copy.tripped')}", 409) from None
                        raise
                else:
                    _gate_up(client, tunnel)
                try:
                    tunnel.start()
                except Exception:
                    # As the heartbeat does: the new gate holds a proxy session
                    # or a tailnet device, so it goes down again unless the
                    # inner runs after all (a start that timed out).
                    with contextlib.suppress(Exception):
                        tunnel.reload()
                        if tunnel.status not in _LIVE:
                            _stop_gate(client, tunnel)
                    raise
            try:
                exit_info = _ready_with_gate(client, tunnel)
            except ProxyTunnelError:
                # As below: down again with its gate unless another copy in it should run.
                _stop_if_unwanted(client, tunnel)
                raise
    current = shared if proxy is not None else tunnel
    try:
        if unless_tripped:
            try:
                trip = name in tripped_copies()
                if not trip and proxy is not None:
                    # The copy may still be in another tunnel (a legacy one or
                    # a backup) that tripped meanwhile; the heartbeat cannot
                    # record that while this start holds the lock.
                    moving = _get(client, name)
                    if moving is not None and _tunnel_id_of(moving) != shared.id:
                        trip = tripped(client, _get(client, _tunnel_id_of(moving)))
                if not trip and move_phase is not None:
                    trip = tripped(client, current)
            except (OSError, DockerException):
                trip = True
            if trip:  # the tunnel tripped while it came up for the cap's start
                raise TunnelTripped(f"{name}: {t('fleet.copy.tripped')}", 409)
        if move_phase is not None:
            holder_was_held = name in held()
            watchdog = holder_was_held
            with contextlib.suppress(OSError):
                watchdog = holder_was_held and name in tripped_copies()
            clear_resume_hold = (
                partial(clear_start_hold, for_move=True, cap_tunnel_id=current.id)
                if unless_tripped
                else clear_move_hold
            )
            try:
                earner.reload()
                if earner.status != "running" or earner_action(earner, current, True) == "restart":
                    _started_or_raise(earner, current, slug, restart=earner.status == "running")
                _finish_copy_move(
                    client,
                    move_aside,
                    earner,
                    (name, move_aside.id, earner.id),
                    clear_hold=clear_resume_hold,
                    committed=move_phase == "committed",
                )
            except (
                ProxyTunnelError,
                DockerException,
                requests.exceptions.RequestException,
                orchestrator.ContainerRuntimeError,
            ) as exc:
                watchdog = watchdog or (unless_tripped and isinstance(exc, TunnelTripped))
                if holder_was_held or watchdog:
                    _restore_start_hold(name, watchdog)
                    with contextlib.suppress(Exception):
                        earner.stop(timeout=orchestrator._get_stop_timeout(slug))
                raise
            if not unless_tripped:
                _pending_gate_stops.pop(current.id, None)
            return _started(exit_info, name, not_durable)
        if proxy is not None:
            earner = _get(client, name)
            if earner is not None and _tunnel_id_of(earner) != shared.id:
                # A legacy pair, or a copy whose tunnel is gone: a namespace is
                # fixed at create, so its earner is recreated in the shared
                # tunnel (a routed service's in its own). A legacy tunnel goes
                # with it.
                with _swap_lock:
                    # A trip of the tunnel it leaves, before that tunnel goes,
                    # holds it: only its owner's Start runs it past one.
                    source = _source_tunnel(client, earner, proxy_id)
                    _move_copy_checked(client, earner, source, shared, target=target, exempt=chosen)
                    if tunnel is not None:
                        try:
                            _remove_original(client, tunnel, shared)
                        except ProxyTunnelError:
                            raise
                        except Exception as exc:  # noqa: BLE001 - the copy runs; the heartbeat retires the old tunnel
                            logger.warning(
                                "Could not remove %s after %s moved: %s", tunnel.name, name, redact(str(exc))
                            )
                earner = _get(client, name)
            if earner is None:
                raise ProxyTunnelError(t("err.proxy_tunnel.disappeared_while_tunnel_replaced", name=name))
        if not hold_cleared:
            clear_start_hold()
    except Exception:
        # The tunnel was started for this copy, which stays stopped: down
        # again unless another copy in it should run.
        _stop_if_unwanted(client, current)
        raise
    earner.reload()
    if earner.status == "running":
        if earner_action(earner, current, True) == "restart":
            _started_or_raise(earner, current, slug, restart=True)
    else:
        _started_or_raise(earner, current, slug)
    if not unless_tripped:
        # A successful owner Start can reuse a gate the failed cleanup had queued.
        _pending_gate_stops.pop(current.id, None)
    return _started(exit_info, name, not_durable)


def _retire_committed_move_original(client: Any, name: str, original: Any) -> bool:
    """Clear a verified leftover so the committed copy can move to a new tunnel."""
    try:
        _flush_move_commit()
    except OSError as exc:
        logger.warning("Could not flush the move of %s: %s", name, exc)
        return False
    try:
        with contextlib.suppress(NotFound):
            original.remove(force=True, v=False)
    except (DockerException, requests.exceptions.RequestException) as exc:
        logger.warning("Could not remove the original of %s: %s", name, type(exc).__name__)
    try:
        if _get(client, original.id) is None:
            _settle_move(client, name, 0)
            return True
    except (DockerException, requests.exceptions.RequestException, OSError, ProxyTunnelError) as exc:
        logger.warning("Could not settle the move of %s: %s", name, type(exc).__name__)
    return False


def _pull_deadline() -> float:
    """The deadline of a start's tunnel image pull. A start holds the proxy's lock,
    so a Stop of any copy through that proxy (the traffic cap's too) waits for it:
    a pull past REPLACE_PULL_SECONDS fails the start, and Docker finishes it for the next."""
    return time.monotonic() + REPLACE_PULL_SECONDS


def _clear_held_for_start(name: str, *, strict_trip: bool = False) -> _RecordNotFlushed | None:
    """Clear the stop of ``name`` for a start; the error when the marker says so but may not survive a power cut.

    The marker then already says the copy runs, so the heartbeat would start it
    anyway: the start goes ahead, as a stop does (_stop), and reports it after
    (_started), never a failure for a copy that runs."""
    try:
        if strict_trip:
            _set_held(name, False, strict=True, strict_trip=True)
        else:
            _set_held(name, False, strict=True)
    except _RecordNotFlushed as exc:
        return exc
    return None


def _started(exit_info: dict[str, Any], name: str, not_durable: _RecordNotFlushed | None) -> dict[str, Any]:
    """The answer of a start that went ahead. One whose record may not survive a power cut (_RecordNotFlushed)
    still says it started, never a failure: ``durable`` False and a ``warning`` the UI shows. An error would have
    the UI keep it recorded as stopped (by the cap, too) while it runs."""
    if not_durable is None:
        return {"exit": exit_info}
    warning = Reason("reason.tunnel.start_not_durable", name=name, error=str(not_durable))
    return {"exit": exit_info, "durable": False, "warning": warning, "warning_wire": wire(warning)}


def _stop_if_unwanted(client: Any, tunnel: Any, *, retired_member: str = "", confirm: bool = False) -> bool:
    """Stop an unused tunnel. When settling a move, confirm the stop before clearing its recovery record."""
    try:
        stopped = held()
        if not any(str(m.name) not in stopped and m.id != retired_member for m in _members(client, tunnel)):
            tunnel.stop(timeout=SIDECAR_STOP_SECONDS)
            _stop_gate(client, tunnel, strict=confirm)
            if confirm:
                tunnel.reload()
                return tunnel.status in ("created", "exited", "dead", "removing") and not _gate_running(client, tunnel)
        return True
    except Exception as exc:  # noqa: BLE001 - a failed Start still reports its own error
        if confirm:
            logger.warning("Could not stop the unused tunnel %s: %s", tunnel.name, redact(str(exc)))
        return False


def _started_or_raise(earner: Any, tunnel: Any, slug: str, *, restart: bool = False, client: Any = None) -> None:
    """_start_in_ready_run for a start the owner asked for: one it did not do is an error, never a success."""
    if not _start_in_ready_run(earner, tunnel, slug, restart=restart, client=client):
        raise ProxyTunnelError(t("err.proxy_tunnel.not_started_tunnel_not_ready", name=earner.name))


def _start_legacy(slug: str, earner: Any, sidecar: Any, name: str, *, cap: bool = False) -> dict[str, Any]:
    """A pair from an older worker, started by a UI that sends no settings.

    The ``cap``'s start is nobody's Start: a trip of the old tunnel while its
    copy moves holds that copy too, and the start is refused.

    Its tunnel has Docker's restart policy, so no earner starts in it
    (_start_in_ready_run): it is started for its settings, and the pair moves
    into the proxy's shared tunnel first (a routed service's into its own,
    _migrate_proxy), where the earner starts."""
    client = orchestrator._get_client()
    sidecar.reload()
    if sidecar.status != "running":
        refresh_proxy_ip(sidecar)
    sidecar.start()
    legacy = sidecar
    try:
        exit_info = _wait_ready(sidecar)
        moved = _restarts_by_itself(sidecar)
        if moved:
            proxy_id = int(_labels(sidecar).get(LABEL_PROXY, ""))
            _migrate_proxy(client, proxy_id, [sidecar], deadline=_pull_deadline(), chosen=name, cap=cap)
            if cap and _held_by_watchdog(name):
                raise TunnelTripped(f"{name}: {t('fleet.copy.tripped')}", 409)
            earner = _get(client, name)
            sidecar = _tunnel_of(client, earner, slug, proxy_id)
            if earner is None or not _is_shared(sidecar):
                raise ProxyTunnelError(t("err.proxy_tunnel.not_started_tunnel_made_older", name=name))
            exit_info = _read_exit(sidecar) or exit_info
        not_durable = _clear_held_for_start(name)
    except Exception:
        # Started for this copy, which stays stopped: down again, as _start
        # does, or it holds the proxy's login (or an online node) for nothing.
        # The same for a shared tunnel it moved into.
        for tunnel in {
            id(tunnel_item): tunnel_item for tunnel_item in (legacy, sidecar) if tunnel_item is not None
        }.values():
            _stop_if_unwanted(client, tunnel)
        raise
    earner.reload()
    if earner.status != "running":
        _started_or_raise(earner, sidecar, slug)
    elif not moved or earner_action(earner, sidecar, True) == "restart":
        _started_or_raise(earner, sidecar, slug, restart=True)
    if not cap:
        _pending_gate_stops.pop(sidecar.id, None)
    return _started(exit_info, name, not_durable)


def _earner_or_raise(client: Any, slug: str, proxy_id: int) -> Any:
    """The copy's earner. ValueError when there is no such copy."""
    earner = _get(client, earner_name(slug, proxy_id))
    if not _is_ours(earner, slug, proxy_id) or not _is_earner(earner):
        raise ValueError(t("err.proxy_tunnel.no_proxied_copy_through_proxy", slug=slug, proxy_id=proxy_id))
    return earner


def logs(slug: str, proxy_id: int, lines: int = 50) -> str:
    """The last ``lines`` log lines of the copy's earner. ValueError when there is no such copy."""
    earner = _earner_or_raise(orchestrator._get_client(), slug, proxy_id)
    return earner.logs(tail=lines, timestamps=True).decode("utf-8", errors="replace")


def grep_logs(slug: str, proxy_id: int, match: re.Pattern[str], since_hours: float, lines: int = 1000) -> str:
    """The earner's log lines of the past ``since_hours`` that match ``match``, as orchestrator.grep_service_logs
    reads a direct copy's: for the UI's windowed health signals (main._sweep_windowed_signals)."""
    earner = _earner_or_raise(orchestrator._get_client(), slug, proxy_id)
    return orchestrator.grep_container_logs(earner, match, since_hours, lines)


def restart(slug: str, proxy_id: int) -> dict[str, Any]:
    """Restart one running copy where it is, for a health signal a restart clears (main._auto_restart).

    Never a stop and a start: a stop writes the copy down as held, so a start
    that then failed would leave it stopped for good. This writes no marker.
    It refuses a copy its owner or the traffic cap stopped (held), one that is
    not running, and one a deploy that did not finish left. The earner
    restarts only into a tunnel run that is ready, and is stopped again if
    the tunnel restarted meanwhile (_start_in_ready_run); the heartbeat then
    starts it once the tunnel is ready, as after a reboot. Under the proxy's
    lock, as a stop, a start and a deploy are.
    """
    with _deploy_lock(proxy_id):
        client = orchestrator._get_client()
        earner = _earner_or_raise(client, slug, proxy_id)
        name = str(earner.name)
        try:
            stopped = name in held()
            unfinished = _recorded_failed(earner)
        except OSError as exc:
            raise ProxyTunnelError(t("err.proxy_tunnel.could_not_read_which_copies", exc=exc, name=name)) from None
        if unfinished:
            raise ProxyTunnelError(t("err.proxy_tunnel.left_deploy_did_not_finish", name=name))
        if stopped:
            raise CopyNotRunning(t("err.proxy_tunnel.stopped_owner_traffic_cap_left", name=name))
        state = getattr(earner, "status", "")
        if state != "running":
            error = CopyNotRunning if state in ("created", "exited") else ProxyTunnelError
            raise error(t("err.proxy_tunnel.not_running_left", name=name))
        tunnel = _tunnel_of(client, earner, slug, proxy_id)
        if tunnel is None or not _start_in_ready_run(earner, tunnel, slug, restart=True):
            raise ProxyTunnelError(
                t("err.proxy_tunnel.not_restarted_tunnel_gone_not", name=name),
                503,
            )
    return {"restarted": name}


def remove(slug: str, proxy_id: int) -> list[str]:
    """Remove the earner; then its tunnel and the tunnel's secret volume, once no
    other copy lives in it."""
    with _deploy_lock(proxy_id):
        return _remove(slug, proxy_id)


def _remove(slug: str, proxy_id: int, *, drop_shared: bool = True) -> list[str]:
    client = orchestrator._get_client()
    removed: list[str] = []
    name = earner_name(slug, proxy_id)
    earner = _get(client, name)
    earner = earner if _is_ours(earner, slug, proxy_id) else None
    # And the old earner a redeploy left aside (see _settle_replaced), and both
    # halves of a move a worker died in (see recover_moves), each with the
    # tunnel it lives in: left behind, recover_moves would give one of them the
    # name back and the heartbeat would start the removed copy again.
    asides = [
        aside
        for suffix in (orchestrator.REPLACED_SUFFIX, MOVING_SUFFIX, STAGED_SUFFIX)
        if _is_ours(aside := _get(client, name + suffix), slug, proxy_id) and _is_earner(aside)
    ]
    tunnels = [_tunnel_of(client, earner, slug, proxy_id)]
    tunnels += [_tunnel_of(client, aside, slug, proxy_id) for aside in asides]
    for container in (earner, *asides):
        if container is not None:
            _remove_quietly(container, orchestrator._get_stop_timeout(slug))
            removed.append(container.name)
    _forget_removed_copy(name)
    # A legacy tunnel of this copy, even when the earner was already moved out.
    legacy = _get(client, tunnel_name(slug, proxy_id))
    for candidate in {
        tunnel_item.id: tunnel_item for tunnel_item in (*tunnels, legacy) if tunnel_item is not None
    }.values():
        if _is_tunnel(candidate, proxy_id) and not _is_shared(candidate) and _is_ours(candidate, slug, proxy_id):
            _remove_quietly(candidate, SIDECAR_STOP_SECONDS)
            removed.append(candidate.name)
        elif drop_shared and _is_shared(candidate, proxy_id):
            removed += _drop_if_empty(client, candidate)
    return removed


def remove_all(slug: str) -> list[str]:
    """Every proxied copy of ``slug``, its legacy tunnels, and each shared tunnel
    left with no copy, when the service is removed.

    One proxy at a time, under its lock, and listed again inside it: a move or
    a migration of that proxy (both under the same lock) cannot then create a
    copy beside the deletion."""
    client = orchestrator._get_client()

    def listing() -> list[Any]:
        return client.containers.list(
            all=True, filters={"label": [f"{LABEL_SERVICE}={slug}", f"{LABEL_MANAGED}=true", LABEL_PROXY]}
        )

    def canonical(container: Any) -> str:
        # The saved ID is kept under the copy's own name, never a half-moved one's.
        name = str(container.name)
        for suffix in (orchestrator.REPLACED_SUFFIX, MOVING_SUFFIX, STAGED_SUFFIX):
            name = name.removesuffix(suffix)
        return name

    removed: list[str] = []
    left: list[str] = []
    for pid in sorted({_labels(c).get(LABEL_PROXY, "") for c in listing()}):
        with _deploy_lock(int(pid)) if pid.isdigit() else contextlib.nullcontext():
            found = [c for c in listing() if _labels(c).get(LABEL_PROXY, "") == pid]
            shared_ids = {tid for c in found if _is_earner(c) and (tid := _tunnel_id_of(c))}
            # Earners first, so no tunnel is removed under a running earner.
            found.sort(key=lambda c: _labels(c).get(LABEL_ROLE) == ROLE_TUNNEL)
            gone: set[str] = set()
            kept: set[str] = set()
            for container in found:
                _remove_quietly(container)
                try:
                    container.reload()
                except NotFound:
                    removed.append(container.name)
                    if _is_earner(container):
                        gone.add(canonical(container))
                else:
                    left.append(container.name)
                    if _is_earner(container):
                        kept.add(canonical(container))
            # Only once no container of that copy is left: a survivor keeps its record.
            for name in sorted(gone - kept):
                _forget_removed_copy(name)
            if pid.isdigit():
                for tid in sorted(shared_ids):
                    tunnel = _get(client, tid)
                    if _is_shared(tunnel, int(pid)):
                        removed += _drop_if_empty(client, tunnel)
    # A previous removal may have deleted both halves before clearing their
    # markers. This explicit removal can revisit those names without a Docker list entry.
    recorded = set()
    with contextlib.suppress(OSError):
        recorded = {entry.partition("@")[0] for entry in _read_names(MOVE_MARKER)}
    for name in sorted(recorded):
        if match := re.fullmatch(rf"{re.escape(CONTAINER_PREFIX + slug)}-p([0-9]+)", name):
            with (
                _deploy_lock(int(match[1])),
                contextlib.suppress(OSError, DockerException, requests.exceptions.RequestException, RecoveryConflict),
            ):
                _, old_id, clone_id, _ = _move_record(name)
                if _move_ids_are_absent(client, old_id, clone_id) and not any(
                    _get(client, name + suffix) is not None
                    for suffix in ("", MOVING_SUFFIX, STAGED_SUFFIX, orchestrator.REPLACED_SUFFIX)
                ):
                    _forget_removed_copy(name)
    if left:
        # Said out loud, so the UI keeps the records of copies that still exist.
        raise ProxyTunnelError(t("err.proxy_tunnel.docker_did_not_remove", left=", ".join(left)), status_code=409)
    return removed


def sweep_test_tunnels(min_age: float = 0.0) -> list[str]:
    """Remove Test tunnels a worker that stopped mid-test left behind, and staged
    tunnels of a deploy it stopped in.

    Run at worker start, when no test of this worker can be in flight. A worker
    that started without Docker runs it once Docker answers, with the API
    already serving: it passes ``min_age``, the seconds since it started, so a
    Test tunnel younger than that (a test of this worker, in flight) is kept.
    """
    client = orchestrator._get_client()
    found = client.containers.list(
        all=True,
        filters={"label": [f"{LABEL_MANAGED}=true", f"{LABEL_ROLE}={ROLE_TUNNEL}", f"{LABEL_SERVICE}={TEST_SLUG}"]},
    )
    swept: list[str] = []
    for container in found:
        if LABEL_PROXY in (container.labels or {}):
            continue
        if min_age and _age_seconds(container) < min_age:
            continue
        _remove_quietly(container, SIDECAR_STOP_SECONDS)
        swept.append(container.name)
    # And staged tunnels of a deploy that died: they hold the proxy login, and
    # the heartbeat never reports them. Only stale ones, so a deploy another
    # worker on this daemon is running keeps its tunnel, and never one that
    # copies still live in.
    staged = client.containers.list(
        all=True, filters={"label": [f"{LABEL_MANAGED}=true", f"{LABEL_ROLE}={ROLE_TUNNEL}", LABEL_PROXY]}
    )
    for container in staged:
        if (
            str(container.name).endswith(STAGED_SUFFIX)
            and _age_seconds(container) >= STAGED_STALE_SECONDS
            and not _promotion_pending(str(container.name).removesuffix(STAGED_SUFFIX))
            and not _members(client, container)
        ):
            _remove_quietly(container, SIDECAR_STOP_SECONDS)
            swept.append(container.name)
    return swept


def recover_moves(
    min_age: float | None = None, *, conflicts: dict[str, str] | None = None, listed: list[Any] | None = None
) -> list[str]:
    """Finish interrupted moves whose original and staged Docker IDs are in the move record."""
    if min_age is None:
        min_age = STAGED_STALE_SECONDS
    client = orchestrator._get_client()
    if listed is None:
        listed = client.containers.list(all=True, filters={"label": [f"{LABEL_MANAGED}=true", LABEL_PROXY]})
    recorded_moves = set()
    with contextlib.suppress(OSError):
        # A rollback can restore the original's name before saving its ID,
        # leaving the record as the only trace of the move.
        recorded_moves = {
            marker.split("@", 1)[0]
            for marker in _read_names(MOVE_MARKER)
            if marker.count("@") == 2
            or marker.endswith(
                ("@created", "@renamed", "@started-and-ready", "@committed", "@original-removed", "@tripped")
            )
        }
    names = {
        str(c.name).removesuffix(MOVING_SUFFIX).removesuffix(STAGED_SUFFIX): _labels(c).get(LABEL_PROXY, "")
        for c in listed
        if _is_earner(c) and (str(c.name).endswith((MOVING_SUFFIX, STAGED_SUFFIX)) or str(c.name) in recorded_moves)
    }
    for name in recorded_moves - names.keys():
        if match := re.fullmatch(rf"{re.escape(CONTAINER_PREFIX)}[a-z0-9][a-z0-9_-]*-p([0-9]+)", name):
            names[name] = match[1]
    done = []
    for name, pid in sorted(names.items()):
        if not pid.isdigit():
            continue
        lock = _deploy_lock(int(pid))
        if not lock.acquire(blocking=False):
            continue
        try:
            result = _settle_move(client, name, min_age)
        except RecoveryConflict as exc:
            if conflicts is not None:
                conflicts[name] = str(exc)
            logger.warning("%s", exc)
            continue
        except Exception as exc:  # noqa: BLE001 - the next pass tries again
            logger.warning("Could not recover the move of %s: %s", name, redact(str(exc)))
            continue
        finally:
            lock.release()
        if isinstance(result, tuple):
            tunnel, clone_id = result
            _start_down_tunnel(tunnel, pid, name, move_clone_id=clone_id)
        elif result:
            done.append(result)
            logger.info("Recovered an interrupted move: %s", result)
    return done


def _trip_file(container: Any | None) -> bool | None:
    """Whether cp-watch wrote /run/tripped in a running ``container``: it does so
    before it removes /run/ready and before the exit 86 Docker reports. None when
    it cannot be read; False when the container does not run, as its exit says the
    rest. A paused, restarting or removing one cannot be read and shows no exit yet."""
    status = getattr(container, "status", "") if container is not None else "exited"
    if status in ("created", "exited", "dead"):
        return False
    if status != "running":
        return None
    try:
        code, _ = container.exec_run(["test", "-e", "/run/tripped"], demux=False)
    except (DockerException, requests.exceptions.RequestException) as exc:
        logger.warning("Could not read the watchdog of %s: %s", container.name, redact(str(exc)))
        return None
    return {0: True, 1: False}.get(code)


def _trip_seen(
    client: Any, tunnel: Any | None, *, source: bool = False, after_stop: bool = False, live_gate_id: str | None = None
) -> bool | None:
    """Whether ``tunnel`` or its gate tripped: an exit 86, or /run/tripped, which
    cp-watch writes before that exit. False only when every sign was read;
    None when a trip cannot be ruled out, as for a tunnel that is gone."""
    if tunnel is None:
        return None
    try:
        tunnel.reload()
        if source and tunnel.status == "created":
            return False  # no copy has run in this source's namespace yet
        source_was_running = source and tunnel.status in _LIVE
        gate = _gate_of(client, tunnel) if is_isolated(tunnel) else None
        if gate is not None:
            gate.reload()
    except (DockerException, requests.exceptions.RequestException) as exc:
        logger.warning("Could not read %s for a trip: %s", tunnel.name, redact(str(exc)))
        return None

    def unknown() -> bool:
        if (source or after_stop) and _exited_killed(tunnel):
            return True
        if live_gate_id is not None and getattr(gate, "id", None) != live_gate_id:
            return True
        if source and not source_was_running and gate is None and tunnel.status in ("exited", "dead"):
            return False  # a source already stopped cleanly may have retired its gate
        # A gate that is gone took its /run with it: whether it tripped is not
        # known. So did a gate killed (_exited_killed). An inner killed is not:
        # the stop that kills it comes after its /run/tripped was read
        # (_stop_and_read_trip), and recovery keeps that read.
        return is_isolated(tunnel) and (gate is None or _exited_killed(gate))

    if _exited_tripped(tunnel) or _exited_tripped(gate):
        return True
    files = [_trip_file(tunnel), _trip_file(gate)]
    if True in files:
        return True
    if None not in files and not unknown():
        return False
    try:
        # An exec can fail as the container exits: its exit says more.
        tunnel.reload()
        if gate is not None:
            gate.reload()
    except (DockerException, requests.exceptions.RequestException):
        return None
    if _exited_tripped(tunnel) or _exited_tripped(gate):
        return True
    # A read that failed as its container stopped: the exit it stopped with
    # tells (0 and 1 come with no /run/tripped), but not a kill, which can
    # come after that file was written. Every file is read again: one read
    # clean before may hold a trip by now.
    if any(f is None and _exited_killed(c) for f, c in zip(files, (tunnel, gate), strict=True)):
        return None
    files = [_trip_file(tunnel), _trip_file(gate)]
    if True in files:
        return True
    if None not in files and not unknown():
        return False
    # A /run/ready still there proves nothing: cp-watch removes it only after
    # it wrote /run/tripped. So the caller holds (fails closed).
    return None


def _stop_and_read_trip(client: Any, tunnel: Any, seen: list[bool | None]) -> bool | None:
    """Stop ``tunnel`` and its gate, and say whether either tripped. ``seen`` is
    what /run/tripped said in each before the stop. True for a trip file or an
    exit 86, kept when the stop or a read then fails; False when both stopped
    with neither; None when that is not known (a file not read, a container
    still running, a call that fails)."""
    tripped_before = True in seen
    try:
        gate = _gate_of(client, tunnel) if is_isolated(tunnel) else None
        tunnel.stop(timeout=SIDECAR_STOP_SECONDS)
        tunnel.reload()
        _stop_gate(client, tunnel)
        if gate is not None:
            gate.reload()
        # The gate read before the stop counts too: it can be gone by tripped()'s own lookup.
        if tripped_before or tripped(client, tunnel) or _exited_tripped(gate):
            return True
        # Stopped as far as Docker says: an exit to show. A paused one is not,
        # and an isolated one's gate that is gone never showed how it stopped.
        settled = ("exited", "created", "dead")
        stopped = getattr(tunnel, "status", "") in settled and (
            getattr(gate, "status", "") in settled if gate is not None else not is_isolated(tunnel)
        )
        return False if stopped and None not in seen else None
    except (DockerException, requests.exceptions.RequestException) as exc:
        logger.warning("Could not stop or read %s: %s", tunnel.name, redact(str(exc)))
        return True if tripped_before else None


def _hold_trip_in(client: Any, tunnel: Any, name: str, original: Any, clone: Any, *, others: bool) -> None:
    """Hold the moving copy ``name`` (when its clone ever ran) and, with
    ``others``, every other copy in ``tunnel`` for its trip. Each is tried; the
    first failure is raised once both were."""
    error: Exception | None = None
    if _ever_started(clone):
        try:
            _hold_move_for_trip(name, original, clone)
        except Exception as exc:  # noqa: BLE001 - raised below, once the others were tried
            error = exc
    if others:
        try:
            _hold_others(client, tunnel, name)
        except Exception as exc:  # noqa: BLE001 - raised below
            error = error or exc
    if error is not None:
        raise error


def _ever_started(container: Any) -> bool:
    """Whether Docker ever started ``container`` (one never started has no StartedAt, or year 1)."""
    started = _started_at(container)
    return bool(started) and not started.startswith("0001-")


def _hold_move_for_trip(name: str, original: Any, clone: Any | None, *, strict_stop: bool = True) -> None:
    # Status skips unfinished moves. Record the hold under the canonical name
    # and stop both halves, even when the original cannot be restored. Without
    # ``strict_stop`` a stop of the clone Docker refuses once the hold is on
    # disk is logged: the caller removes the clone next, which kills it.
    error: Exception | None = None
    try:
        _hold_for_trip(name)
    except ProxyTunnelError as exc:
        error = exc
    timeout = orchestrator._get_stop_timeout(_labels(original).get(LABEL_SERVICE, ""))
    for half in (clone, original):
        if half is None:
            continue
        try:
            half.reload()
        except NotFound:
            continue
        except Exception as exc:  # noqa: BLE001 - a failed inspect should not prevent the stop
            if error is None:
                error = exc
            else:
                logger.warning("Could not read %s after a watchdog trip: %s", half.name, redact(str(exc)))
        else:
            if half.status not in _LIVE:
                continue
        try:
            half.stop(timeout=timeout)
        except NotFound:
            continue
        except Exception as exc:  # noqa: BLE001 - still attempt to stop the other half
            # A hold not on disk is the error already. The original is never
            # restored running: its stop error always counts.
            if error is None and (strict_stop or half is not clone):
                error = exc
            else:
                logger.warning("Could not stop %s after a watchdog trip: %s", half.name, redact(str(exc)))
    if error is not None:
        raise error


def _hold_owed(name: str, original: Any, clone: Any | None, ids: tuple[str, str, str], phase: str) -> None:
    """Recovery's hold for a trip (_hold_move_for_trip; a committed clone's stop
    error counts). One the disk refuses is kept in the move record ("tripped")
    for the next pass, as a live move's is (_undo_after_a_trip), then raised."""
    try:
        _hold_move_for_trip(name, original, clone, strict_stop=phase == "committed")
    except ProxyTunnelError:
        if phase != "committed":
            with contextlib.suppress(ProxyTunnelError):
                _record_pair(MOVE_MARKER, *ids, phase="tripped")
        raise


def _settle_move(client: Any, name: str, min_age: float) -> str | tuple[Any, str] | None:
    """Settle a copy move or return the tunnel and clone ID to start recovery after releasing the proxy lock."""
    holder = _get(client, name)
    aside = _get(client, name + MOVING_SUFFIX)
    staged = _get(client, name + STAGED_SUFFIX)
    if any(c is not None and _age_seconds(c) < min_age for c in (holder, staged)):
        return None
    marker, old_id, clone_id, phase = _move_record(name)
    if holder is None and aside is None and staged is None and _move_ids_are_absent(client, old_id, clone_id):
        # An explicit removal clears the saved ID and hold first. Missing
        # Docker containers alone are insufficient evidence to clear either.
        if (
            name not in held()
            and name not in tripped_copies()
            and not any(key.startswith(f"{name}@") for key in _read_names(CONTAINER_MARKER))
            and _set_id(MOVE_MARKER, marker, False)
        ):
            return f"cleared removed move {name}"
        return None
    if name in _watchdog_clears():
        _hold_for_trip(name)  # restore the reason before this move can be retired
    if aside is None and staged is None:
        # The worker died after DELETE. Verify which ID survived before
        # finishing the record. No Docker mutation is needed here.
        if (
            phase in ("started-and-ready", "committed", "original-removed")
            and holder is not None
            and holder.id == clone_id
            and clone_id != old_id
            and _get(client, old_id) is None
        ):
            # The record goes only once the saved ID names the clone.
            if not _saved_container(name, clone_id) or not _set_id(MOVE_MARKER, marker, False):
                return None
            return f"finished {name}"
        if phase in ("", "created", "renamed", "started-and-ready", "tripped") and _settle_undone_move(
            client, name, old_id, clone_id
        ):
            return f"undid {name}"
        return None
    if (
        not old_id
        or not clone_id
        or old_id == clone_id
        or phase not in ("", "created", "renamed", "started-and-ready", "committed", "tripped")
        or (phase == "committed" and (staged is not None or holder is None or aside is None))
        or (aside is not None and aside.id != old_id)
        or (staged is not None and staged.id != clone_id)
        or (holder is not None and holder.id != (clone_id if aside is not None else old_id))
    ):
        raise RecoveryConflict(t("err.proxy_tunnel.recovery_skipped_move_record_cannot", name=name))

    ids = (name, old_id, clone_id)
    clone = holder if holder is not None and aside is not None else staged
    # The record already proves the trip. Persist its hold and stop both halves
    # even when Docker will not let this pass inspect either tunnel.
    if aside is not None and phase == "tripped":
        _hold_owed(name, aside, clone, ids, phase)
    source_id = _tunnel_id_of(aside)
    recovery_source_id = "" if phase == "committed" else source_id
    source_error: Exception | None = None
    try:
        source = _get(client, source_id) if source_id else None
    except (DockerException, requests.exceptions.RequestException) as exc:
        if recovery_source_id:
            # A pending move still needs to check the source for a trip, but
            # never before a known trip of the destination is held (below).
            source_error = exc
        source = None
    destination_id = _tunnel_id_of(clone)
    destination = _get(client, destination_id) if destination_id else None
    # A clone Docker never started ran behind no destination.
    clone_started = aside is not None and clone is not None and _ever_started(clone)
    destination_tripped = clone_started and destination is None
    if clone_started and destination is not None:
        for attempt in range(2):
            try:
                destination_tripped = tripped(client, destination)
                break
            except (DockerException, requests.exceptions.RequestException) as exc:
                # A gate Docker cannot read twice is a trip not ruled out
                # (_trip_seen): held and undone below, never read again every pass.
                logger.warning("Could not read %s for a trip: %s", destination_id, redact(str(exc)))
                destination_tripped = attempt == 1
    # The destination first: a source Docker cannot read never keeps a known
    # trip of it from its hold.
    # A move whose record says a hold is owed ("tripped") was held above.
    if source_error is not None and not (aside is not None and (destination_tripped or phase == "tripped")):
        # A trip the destination wrote but Docker has not reported yet counts too.
        if not clone_started or _trip_seen(client, destination) is not True:
            raise source_error
        destination_tripped = True
    if (
        aside is not None
        and phase != "tripped"
        and (destination_tripped or (recovery_source_id and tripped(client, source)))
    ):
        # One Docker will not stop is removed below once held (a committed one is kept).
        _hold_owed(name, aside, clone, ids, phase)
    wants_start = name not in held()
    if phase == "committed" and aside.status not in ("exited", "dead", "removing"):
        # The original was stopped before commit. If it came back, stop that
        # exact container again before letting the clone start beside it.
        aside.stop(timeout=orchestrator._get_stop_timeout(_labels(aside).get(LABEL_SERVICE, "")))
        aside.reload()
        if aside.status not in ("exited", "dead", "removing"):
            return None
    if (
        phase == "committed"
        and _is_tunnel(source)
        and _labels(source).get(LABEL_PROXY) == _labels(aside).get(LABEL_PROXY)
    ):
        _stop_if_unwanted(client, source, retired_member=aside.id)
    if aside is not None and not wants_start and (phase == "committed" or _going(aside)):
        if clone is not None:
            clone.reload()
            if clone.status in (*_LIVE, "paused"):
                clone.stop(timeout=orchestrator._get_stop_timeout(_labels(clone).get(LABEL_SERVICE, "")))
                clone.reload()
            if clone.status not in ("created", "exited", "dead", "removing"):
                return None
        if phase == "committed":
            if _is_tunnel(destination) and _labels(destination).get(LABEL_PROXY) == _labels(holder).get(LABEL_PROXY):
                inspect_trip = clone_started and not destination_tripped
                if inspect_trip and _trip_seen(client, destination) is not False:
                    _hold_owed(name, aside, clone, ids, phase)
                    inspect_trip = False
                if not _stop_if_unwanted(client, destination, confirm=True):
                    return None
                if inspect_trip and _trip_seen(client, destination, after_stop=True) is not False:
                    _hold_owed(name, aside, clone, ids, phase)
            return f"removed {aside.name}" if _retire_committed_move_original(client, name, aside) else None
        return None
    if (
        holder is None
        and staged is not None
        and (
            aside is None
            or (
                wants_start
                and (phase == "created" or source is None)
                and _is_tunnel(destination)
                and _ready_run(destination) is not None
            )
        )
    ):
        staged.rename(name)
        if aside is None:
            _record_container(name, clone_id)
            _set_id(MOVE_MARKER, marker, False)
            return f"finished {name}"
        holder, staged = staged, None
        _record_pair(MOVE_MARKER, *ids, phase="renamed")
        phase = "renamed"
    # Restore the original when the clone or its tunnel cannot be started.
    can_finish = holder is not None and aside is not None and wants_start and not _going(holder) and phase != "tripped"
    if can_finish and destination is None and destination_id and not clone_started and phase != "committed":
        can_finish = False  # the clone never ran, so the missing tunnel owes no trip hold
    # Set when this pass read the destination clean before its own stop: a
    # gate that stop killed is no trip then (_stop_and_read_trip).
    destination_clean = False
    if can_finish:
        if not _is_tunnel(destination):
            raise RecoveryConflict(t("err.proxy_tunnel.not_started_not_tunnel_proved", name=name))
        obsolete = _replaced_before_use(destination)
        if (
            obsolete
            and phase == "committed"
            and _labels(destination).get(LABEL_PROXY) == _labels(holder).get(LABEL_PROXY)
        ):
            return f"removed {aside.name}" if _retire_committed_move_original(client, name, aside) else None
        if obsolete and _going(aside):
            return None
        can_finish = not obsolete
    if can_finish:
        gate_down = (
            destination.status == "running" and is_isolated(destination) and not _gate_running(client, destination)
        )
        down = gate_down or destination.status == "exited"
        # An ordinary failed run can exit before the next heartbeat every
        # time. Its restart resets StartedAt, but not the age of this move.
        # Exit 1 is the tunnel scripts' startup failure. An interrupted stop
        # can return a signal's exit code, and watchdog exits were handled above.
        exit_code = ((destination.attrs or {}).get("State") or {}).get("ExitCode")
        failed_run = destination.status == "exited" and exit_code == 1 and _age_seconds(holder) >= STAGED_STALE_SECONDS
        if down and not failed_run:
            if not _ever_started(holder) or _trip_seen(client, destination) is False:
                return destination, clone_id
            # A trip of the run the clone ran in is not ruled out (a gate that
            # is gone took its /run/tripped): held and undone below, never
            # restarted with a new gate. A committed move is held here.
            if phase == "committed":
                _hold_move_for_trip(name, aside, holder)
            can_finish = False
    if can_finish:
        run = _started_at(destination)
        # The tunnel keeps probing after the deploy's shorter readiness wait.
        if failed_run or (_seconds_since(run) >= STAGED_STALE_SECONDS and _ready_missing(destination)):
            # Keep a clone that already proved its start or was saved as the
            # copy by an older worker.
            if (
                phase in ("started-and-ready", "committed")
                or _going(aside)
                or f"{name}@{clone_id}" in _read_names(CONTAINER_MARKER)
                or (not down and not _same_run(destination, run))
            ):
                return (destination, clone_id) if down else None
            if not down:
                if _read_exit(destination) is not None:
                    return None  # cat exits 1 on a read it could not make too: ready on this read
                # cp-watch writes /run/tripped and removes /run/ready before the
                # tunnel exits 86, so a missing file may be a trip Docker has not
                # reported yet. A run with no exit for this long holds no copy that
                # earns: stop it and its gate (the heartbeat starts both again for
                # the copies that should run there). A trip, or one that cannot be
                # ruled out, holds the copy whose clone ran behind it.
                gate = _gate_of(client, destination) if is_isolated(destination) else None
                # One already killed shows no file to read: not known, never clean.
                seen = [
                    None if c is not None and c.status != "running" and _exited_killed(c) else _trip_file(c)
                    for c in (destination, gate)
                ]
                if True in seen:
                    # Every copy there ran behind the trip. Its holds go to disk
                    # before the stop: a stop that has to kill the tunnel leaves no
                    # exit 86, so a worker that exits in between would lose it.
                    _hold_trip_in(client, destination, name, aside, holder, others=True)
                trip = _stop_and_read_trip(client, destination, seen)
                destination_clean = trip is False
                if trip is not False and True not in seen:
                    _hold_trip_in(client, destination, name, aside, holder, others=bool(trip))
            can_finish = False
    verdict = _trip_seen(client, destination) if can_finish and _ever_started(holder) else False
    if verdict is None and phase != "committed":
        # Never committed through a trip file it could not read (readiness
        # alone says nothing of it): read again next pass, nothing held yet.
        # Unread for UNREAD_TRIP_PASSES passes it is not ruled out: held and
        # undone below, so the move (and the owner's Start) never waits for good.
        _unread_trip_passes[name] = _unread_trip_passes.get(name, 0) + 1
        if _unread_trip_passes[name] < UNREAD_TRIP_PASSES:
            logger.warning("Could not read %s for a trip; settling the move of %s next pass", destination_id, name)
            return None
        verdict = True
    _unread_trip_passes.pop(name, None)
    if verdict is True:
        # The clone ran behind a trip cp-watch wrote but Docker has not
        # reported yet: never started again, but held and undone below. A
        # committed move is not undone here: held now, settled by the trip.
        if phase == "committed":
            _hold_move_for_trip(name, aside, holder)
        can_finish = False
    if can_finish:
        holder.reload()
        if (
            phase not in ("started-and-ready", "committed")
            or holder.status != "running"
            or earner_action(holder, destination, True)
        ):
            # A worker can exit after starting the clone but before recording readiness.
            # Restart it to verify its start in the current ready tunnel run before removing the original.
            try:
                _started_or_raise(
                    holder, destination, _labels(holder).get(LABEL_SERVICE, ""), restart=holder.status == "running"
                )
            except APIError as exc:
                # A clone Docker says lacks what it needs ("get: no such volume")
                # is refused every pass, with the original aside: undone below,
                # with the trip check. Any other refusal is tried again.
                # An unanswered call (a gateway's "no such host") may still start it.
                text = str(exc).lower()
                missing = isinstance(exc, NotFound) or any(
                    f"no such {what}" in text for what in ("container", "volume", "image")
                )
                if phase == "committed" or orchestrator._outcome_unknown(exc) or not missing:
                    raise
                logger.warning("Docker refused to start %s; undoing its move: %s", name, redact(str(exc)))
                can_finish = False
    if can_finish:
        try:
            _check_move_tunnel_trip(client, recovery_source_id, name)
            carried = _carry_redeploy(client, name, old_id, clone_id)
            finished = _finish_copy_move(
                client, aside, holder, ids, recovery_source_id=recovery_source_id, committed=phase == "committed"
            )
        except _MoveCommittedTrip:
            return None
        except TunnelTripped:
            _hold_move_for_trip(name, aside, holder)
            if phase == "committed" or _going(aside):
                return None
        else:
            if not finished:
                return None
            if carried:
                _forget_carried(client, name, carried, old_id)
            return f"removed {aside.name}"

    if phase == "committed":
        return None
    rejected = staged if staged is not None else holder if aside is not None else None
    if (
        aside is not None
        and rejected is not None
        and _ever_started(rejected)
        and (not _stop_quietly(rejected) or (not destination_clean and _trip_seen(client, destination) is not False))
    ):
        # A held copy skips the readiness check above, but its clone ran behind
        # the destination all the same, which may have tripped with no exit 86
        # reported yet (cp-watch writes /run/tripped first). Its hold goes on
        # record as the watchdog's before the clone goes, or the cap's start
        # would run the copy again. One that cannot be ruled out holds it too.
        # (Never "read again later": a file that stays unreadable would keep
        # the move, and the owner's Start, waiting for good.)
        # Stopped first: a trip from then on no longer concerns the copy (one
        # Docker cannot confirm stopped is not ruled out). A hold that cannot
        # be written raises, and nothing goes this pass; a stop Docker refuses
        # once it is written does not, and the removal kills the clone.
        _hold_owed(name, aside, rejected, ids, phase)
    elif aside is not None and recovery_source_id and _trip_seen(client, source) is True:
        # The source can trip after the first read of this pass (a start
        # Docker refused in between), /run/tripped before any exit: the
        # original ran behind it.
        _hold_owed(name, aside, rejected, ids, phase)
    if aside is not None:
        # The original must still be there to put back before its clone goes:
        # one gone or being removed meanwhile leaves the held clone for the next pass.
        aside.reload()
        if aside.status in ("removing", "dead"):
            raise RecoveryConflict(t("err.proxy_tunnel.recovery_skipped_move_record_cannot", name=name))
    if rejected is not None:
        _remove_quietly(rejected, 2, volumes=False)
    if aside is not None:
        aside.rename(name)
    # The move may have recorded the clone just before the source tripped.
    if not _settle_undone_move(client, name, old_id, clone_id):
        return None
    return f"restored {name}" if aside is not None else f"removed {staged.name}"


def _finish_stale_staged(client: Any, staged: Any) -> str | None:
    """A staged shared tunnel copies still live in, past any change's timeout:
    finish that change, unless one of this proxy is running now.

    Returns why the change is not finished, for the heartbeat to report (the
    UI alerts on a change stuck this way), or None when it finished or the
    tunnel is not a shared one."""
    pid = _labels(staged).get(LABEL_PROXY, "")
    if not pid.isdigit() or not _is_shared(staged, int(pid)):
        return None
    lock = _deploy_lock(int(pid))
    if not lock.acquire(blocking=False):
        return Reason("reason.tunnel.busy")
    # The name the staged tunnel was made for: the proxy's shared one, or a
    # routed service's own.
    key = _own_key(staged)
    final = shared_tunnel_name(int(pid), key)
    try:
        current = _get(client, final)
        if current is not None and not _is_tunnel_for(current, int(pid), key):
            return Reason("reason.tunnel.name_taken", name=final)
        if half := _moving(client, staged, current):
            # recover_moves settles those first, at a later heartbeat
            return Reason("reason.tunnel.half_moved", names=", ".join(sorted(half)), count=len(half))
        if _replaced_before_use(staged):
            failure = _own_replacement_failure(staged.id) or (
                _own_replacement_failure(current.id) if current is not None else None
            )
            return failure.reason if failure else Reason("reason.tunnel.busy")
        _finish_staged(client, staged, current, final)
        return None
    except Exception as exc:  # noqa: BLE001 - the next heartbeat tries again
        logger.warning("Could not finish the tunnel change of proxy %s: %s", pid, exc)
        # A ProxyTunnelError is written to be shown; anything else gets the
        # same redaction as every other Docker error the worker passes on.
        text = str(exc) if isinstance(exc, ProxyTunnelError) else redact(str(exc))
        return text[:300] or type(exc).__name__  # never blank: a blank reason is not reported
    finally:
        lock.release()


def _settle_replaced_unless_busy(client: Any, aside: Any) -> str | None:
    """_settle_replaced under the proxy's lock; skipped while a change to that proxy runs (its own aside)."""
    pid = _labels(aside).get(LABEL_PROXY, "")
    if not pid.isdigit():
        return None
    lock = _deploy_lock(int(pid))
    if not lock.acquire(blocking=False):
        return None
    try:
        # Read again under the lock: the listing is from before it, and a deploy
        # that held it may have given this container its name back since.
        aside.reload()
        if done := _settle_replaced(client, aside):
            logger.info("An old earner a redeploy left aside: %s", done)
    except RecoveryConflict as exc:
        logger.warning("%s", exc)
        return str(exc)
    except NotFound:
        pass
    except Exception as exc:  # noqa: BLE001 - the next heartbeat tries again
        logger.warning("Could not settle %s: %s", aside.name, exc)
    finally:
        lock.release()
    return None


def _drop_empty_shared(client: Any, tunnel: Any) -> None:
    """Remove a shared tunnel with no copy, under its proxy's lock (skipped when held)."""
    pid = _labels(tunnel).get(LABEL_PROXY, "")
    if not pid.isdigit():
        return
    lock = _deploy_lock(int(pid))
    if not lock.acquire(blocking=False):
        return
    try:
        current = _get(client, str(tunnel.name))
        if current is None or _members(client, current):
            return
        key = _own_key(current)
        final = shared_tunnel_name(int(pid), key)
        if str(current.name) == _replacement_backup_name(final, current):
            replacement = _get(client, final)
            if replacement is None and not _promotion_pending(final):
                # Its replacement went with the service, and nothing moves back
                # into an empty backup: it goes, with its gate if isolated.
                _remove_quietly(current, SIDECAR_STOP_SECONDS)
                return
            if not _is_tunnel_for(replacement, int(pid), key):
                return
            try:
                _remove_original(client, current, replacement)
            except ProxyTunnelError:
                # Kept while its replacement is not ready, but down: an empty
                # backup and its gate must not hold the proxy session meanwhile.
                _stop_if_unwanted(client, current)
                raise
        else:
            if str(current.name) == final:
                if _promotion_pending(final):
                    return  # what a pending promotion goes back to (_recover_tunnel_promotion)
                # A copy move can roll back to a backup after the final name
                # has changed hands. Keep its destination for the next try.
                backups = client.containers.list(
                    all=True,
                    filters={"label": [f"{LABEL_MANAGED}=true", f"{LABEL_ROLE}={ROLE_TUNNEL}", f"{LABEL_PROXY}={pid}"]},
                )
                if any(
                    _is_tunnel_for(backup, int(pid), key)
                    and str(backup.name) == _replacement_backup_name(final, backup)
                    and _members(client, backup)
                    for backup in backups
                ):
                    return
            if dropped := _drop_if_empty(client, current):
                logger.info("Removed %s: no copy lives in it", ", ".join(dropped))
    except Exception as exc:  # noqa: BLE001 - the next heartbeat tries again
        logger.warning("Could not remove the empty tunnel %s: %s", tunnel.name, exc)
    finally:
        lock.release()


def _read_all_files(container: Any) -> dict[str, str]:
    """Every settings file but the digest. A file that is not there reads as
    empty; any other read error raises, so a migration never runs on half of them."""
    return {key: _read_secret_file_or_raise(container, key) or "" for key in SECRET_KEYS if key != "settings"}


def migrate_legacy() -> list[str]:
    """Move the copies of older workers, one tunnel each, into one shared tunnel per proxy.

    Run at worker start. Per proxy, the settings come from its shared tunnel
    when one is ready, else from a running, ready legacy tunnel (its secret
    files, read back; nothing is asked of the UI). A proxy with neither is left
    alone: its legacy pairs keep working and move on their next start. Any
    failure leaves the pairs not moved yet as they are: each one is valid and
    fails closed. A pair whose legacy tunnel is stopped (and did not fail to
    start) is left as it is, and moves on its next start.
    Running it again does nothing once every pair has moved.
    """
    client = orchestrator._get_client()
    found = client.containers.list(
        all=True, filters={"label": [f"{LABEL_MANAGED}=true", f"{LABEL_ROLE}={ROLE_TUNNEL}", LABEL_PROXY]}
    )
    legacy: dict[int, list[Any]] = {}
    for c in found:
        pid = _labels(c).get(LABEL_PROXY, "")
        slug = _labels(c).get(LABEL_SERVICE, "")
        if (
            str(c.name).endswith(STAGED_SUFFIX)
            or slug in (SHARED_SLUG, TEST_SLUG)
            or not pid.isdigit()
            or not _is_tunnel(c)
        ):
            continue
        legacy.setdefault(int(pid), []).append(c)
    moved: list[str] = []
    for proxy_id, tunnels in sorted(legacy.items()):
        with _deploy_lock(proxy_id):
            try:
                # Bounded like a start's pull (_pull_deadline): a Stop through
                # this proxy, the traffic cap's too, waits for this lock.
                moved += _migrate_proxy(client, proxy_id, tunnels, deadline=_pull_deadline())
            except Exception as exc:  # noqa: BLE001 - the pairs left are valid; the next start tries again
                logger.warning("Could not move the copies of proxy %s into one tunnel: %s", proxy_id, redact(str(exc)))
    return moved


def _migrate_proxy(
    client: Any,
    proxy_id: int,
    tunnels: list[Any],
    *,
    deadline: float | None = None,
    chosen: str | None = None,
    cap: bool = False,
) -> list[str]:
    """Move the legacy pairs ``tunnels`` of the proxy into its shared tunnel. ``deadline`` bounds the image pull.

    A routed service's pair moves into that service's own tunnel through the
    proxy instead, as a start with settings does: a routed earner never joins
    the shared tunnel (_routed_here)."""
    groups: dict[str | None, list[Any]] = {}
    for tunnel in tunnels:
        slug = _labels(tunnel).get(LABEL_SERVICE, "")
        groups.setdefault(slug if _routed_here(slug, proxy_id) else None, []).append(tunnel)
    moved: list[str] = []
    for key, group in groups.items():
        moved += _migrate_into(client, proxy_id, group, key, deadline=deadline, chosen=chosen, cap=cap)
    return moved


def _migrate_into(
    client: Any,
    proxy_id: int,
    tunnels: list[Any],
    key: str | None,
    *,
    deadline: float | None = None,
    chosen: str | None = None,
    cap: bool = False,
) -> list[str]:
    """Move the legacy pairs ``tunnels`` into the proxy's shared tunnel, or with ``key`` that routed service's own.

    ``chosen`` moves even while held; a trip spares it only when its owner's
    Start made the move, not the ``cap``'s."""
    for tunnel in tunnels:
        for member in _members(client, tunnel):
            _move_expected(client, member, None)
    current = _get(client, shared_tunnel_name(proxy_id, key))
    ready = None
    sources = [
        tunnel_item
        for tunnel_item in tunnels
        if getattr(tunnel_item, "status", "") == "running" and _read_exit(tunnel_item) is not None
    ]
    if _is_tunnel_for(current, proxy_id, key):
        proven = getattr(current, "status", "") == "running" and _read_exit(current) is not None
        if _replaced_before_use(current) and (proven or not sources):
            # The incoming copy needs a replacement even when all the copies
            # in the old tunnel are held. Keep the destination's saved settings
            # while they prove an exit, or nothing else does. Otherwise a ready
            # legacy tunnel's settings make the new shared tunnel below.
            if not _settled(client, current, require_wanted=False):
                logger.info("Proxy %s's tunnel is replaced first; its other copies move on their next start", proxy_id)
                return []
            ready = _replace_restarting(client, current, deadline=deadline)
        elif not _replaced_before_use(current) and (exit_info := _read_exit(current)) is not None:
            ready = current, exit_info
    if ready is None:
        if not sources:
            logger.info(
                "Proxy %s has no running tunnel to copy settings from; its copies move on their next start", proxy_id
            )
            return []
        sources.sort(key=_started_at, reverse=True)
        files = _read_all_files(sources[0])
        if files.get("kind") == "tailscale":
            files["hostname"] = _ts_hostname(shared_label(proxy_id, key))
        files = _with_digest(files)
        ready = _ensure_tunnel(
            client, proxy_id, None, files.get("own_ip") or None, files=files, slug=key, deadline=deadline
        )
    shared, _ = ready
    moved: list[str] = []
    for tunnel in tunnels:
        try:
            tunnel.reload()  # read under the proxy's lock, not from the listing
        except NotFound:
            continue
        was_up = getattr(tunnel, "status", "") in _LIVE
        # A pair down because Docker could not start its tunnel (State.Error,
        # e.g. after a daemon restart) moves, unheld, so the heartbeat starts it
        # in the shared tunnel. Any other stopped pair may be one the owner
        # stopped or one Docker has yet to restart: nothing tells them apart, so
        # it stays as it is, valid and closed, and moves on its next start.
        failed = bool(((getattr(tunnel, "attrs", None) or {}).get("State") or {}).get("Error"))
        if not was_up and not failed:
            _retire_stopped_legacy(client, tunnel, proxy_id)
            continue
        with _swap_lock:
            # A trip of the legacy tunnel before or during the move holds its
            # copies: the ones still in it, and the ones that moved.
            copies: list[str] = []
            try:
                _move_checked(
                    client,
                    tunnel,
                    shared,
                    copies,
                    None if cap else chosen,
                    None,
                    chosen,
                    cap_copy=chosen if cap else None,
                )
            finally:
                moved += copies
            _remove_original(client, tunnel, shared)
    if moved:
        logger.info(
            "Moved %d cop%s of proxy %s into %s",
            len(moved),
            "y" if len(moved) == 1 else "ies",
            proxy_id,
            shared_tunnel_name(proxy_id, key),
        )
    return moved


def _retire_stopped_legacy(client: Any, original: Any, proxy_id: int) -> bool:
    """Retry a legacy tunnel retirement after its copy moved but its successor could not be rechecked."""
    slug = _labels(original).get(LABEL_SERVICE, "")
    if not slug or original.status != "exited" or str(original.name) != tunnel_name(slug, proxy_id):
        return False
    name = earner_name(slug, proxy_id)
    try:
        clone = _get(client, name)
        if (
            not _is_earner(clone)
            or not _is_ours(clone, slug, proxy_id)
            or (tid := _tunnel_id_of(clone)) == original.id
            or not tid
            or _recorded_containers().get(name) != clone.id
            or _recorded_failed(clone)
        ):
            return False
        _require_settled_move(client, name)
        successor = _get(client, tid)
        key = _own_key(successor)
        if (
            not _is_tunnel_for(successor, proxy_id, key)
            or key not in (None, slug, slug + ISOLATED_SUFFIX)
            or str(successor.name) != shared_tunnel_name(proxy_id, key)
            or _ready_run(successor) is None
            or _members(client, original)
        ):
            return False
        return _remove_original(client, original, successor)
    except (OSError, DockerException, requests.exceptions.RequestException, ProxyTunnelError) as exc:
        # An optional cleanup must not interrupt migration of the other pairs.
        logger.warning("Could not retire legacy tunnel %s: %s", original.name, redact(str(exc)))
        return False


def _started_at(container: Any) -> str:
    state = (container.attrs or {}).get("State") or {}
    return str(state.get("StartedAt") or "")


def _read_exit(sidecar: Any, *, check_gate: bool = True) -> dict[str, Any] | None:
    if sidecar.status != "running":
        return None
    try:
        # An isolated tunnel's /run/ready stays after its gate is gone: no exit
        # then, nor when the gate cannot be read.
        if check_gate and is_isolated(sidecar) and not _gate_running(orchestrator._get_client(), sidecar):
            return None
        code, out = sidecar.exec_run(["cat", "/run/ready"], demux=False)
    except Exception:  # noqa: BLE001 - unknown is the honest answer
        return None
    if code != 0 or not out:
        return None
    try:
        result = json.loads(out.decode().strip().splitlines()[-1])
    except (ValueError, IndexError):
        return None
    return result if isinstance(result, dict) and _is_ip(result.get("ip")) else None


def _gate_stale(sidecar: Any | None) -> bool:
    """Whether an isolated copy's gate says its WireGuard server went quiet.

    The gate runs cp-wg-hold, since it owns wg0; the copy's own tunnel writes
    /run/ready once and never marks it. Unknown reads as not stale."""
    if sidecar is None or not is_isolated(sidecar):
        return False
    try:
        gate = _gate_of(orchestrator._get_client(), sidecar)
    except Exception:  # noqa: BLE001 - unknown is not stale
        return False
    info = _read_exit(gate, check_gate=False) if gate is not None else None
    return bool((info or {}).get("stale"))


def _ready_missing(sidecar: Any) -> bool:
    """Whether the running tunnel answered that /run/ready is not there. An exec that fails is not known: False."""
    if sidecar.status != "running":
        return False
    try:
        code, _ = sidecar.exec_run(["cat", "/run/ready"], demux=False)
    except Exception:  # noqa: BLE001 - not known is not "not there"
        return False
    return code == 1


def _recover(earner: Any, sidecar: Any, slug: str, proxy_id: str, *, ready: bool) -> None:
    """Start or restart an earner inside its ready tunnel, for the heartbeat.

    Under the proxy's lock, with the stop marker and the earner read again
    inside it: a stop records itself and stops the earner under that lock, so
    a stop that returned is never undone here. A lock someone holds, or a
    marker that cannot be read, means nothing is done until the next beat.
    """
    lock = _deploy_lock(int(proxy_id)) if str(proxy_id).isdigit() else None
    if lock is not None and not lock.acquire(blocking=False):
        return
    handed = False
    try:
        _start_when_ready(earner, sidecar, slug, ready=ready, wait=False)
    except _StartUnanswered as pending:
        # Waited for in the background, so status() lets go of _swap_lock; the
        # proxy's lock goes with it until the start settles, so no tunnel
        # restarts meanwhile and a late start never joins a run nobody proved.
        logger.warning("%s; settling it in the background", pending)
        try:
            # Not a daemon: a clean shutdown waits for it, as it waited for the
            # heartbeat's own thread (asyncio.to_thread) when the wait ran there.
            threading.Thread(
                target=_settle_start, args=(pending, lock), name=f"settle-{earner.name}", daemon=False
            ).start()
            handed = True
        except RuntimeError:  # no thread to be had: settled here, as before
            _settle_start(pending, None)
    finally:
        if lock is not None and not handed:
            lock.release()


def _settle_start(pending: _StartUnanswered, lock: threading.Lock | None) -> None:
    """_recover's start Docker did not answer, settled with the proxy's lock it hands over."""
    try:
        pending.settle()
    except Exception as exc:  # noqa: BLE001 - the next heartbeat reads the copy again
        logger.warning("%s, and it did not settle: %s", pending, exc)
    finally:
        if lock is not None:
            lock.release()


def _start_when_ready(earner: Any, sidecar: Any, slug: str, *, ready: bool, wait: bool = True) -> None:
    """_recover's work, for a caller that holds the proxy's lock.

    ``ready`` is whether the caller saw ``sidecar`` write /run/ready. A failed
    deploy's earner is removed either way; nothing is started or restarted
    unless it is True, so the earner never enters a tunnel that could leak.
    ``wait`` False is only for the heartbeat (_recover), which holds
    _swap_lock: a start Docker did not answer raises _StartUnanswered for it
    to settle. A failed redeploy's rollback (_put_old_back) waits for it here.
    """
    try:
        try:
            if str(earner.name) in held():
                return
        except OSError as exc:
            logger.warning("Could not read which copies are stopped (%s); starting none", exc)
            return
        listed = str(earner.name)
        earner.reload()
        if str(earner.name) != listed:
            return  # moved aside (or back) since it was listed: the next beat sees it as it is
        aside = _get(orchestrator._get_client(), f"{earner.name}{orchestrator.REPLACED_SUFFIX}")
        try:
            _require_resolved_deploy(earner, aside)
            failed = _aside_is_copy(earner, aside) if aside is not None else _recorded_failed(earner)
        except RecoveryConflict as exc:
            logger.warning("%s", exc)
            return
        except OSError as exc:
            logger.warning("Could not read which replacements failed (%s); not starting %s", exc, earner.name)
            return  # not known: nothing is started, nothing removed
        if failed and aside is not None:
            # A failed replacement Docker would not remove: the old earner
            # aside is the copy, and _settle_replaced gives it the name back.
            logger.warning("Not starting %s: a failed deploy left it, and the copy it replaced is aside", earner.name)
            return
        if failed:
            # A first deploy that failed and that Docker would not remove: it
            # never was the copy (the UI dropped its record), so it goes.
            logger.warning("Not starting %s: a failed deploy left it; removing it", earner.name)
            _remove_quietly(earner, 2)
            _set_failed(str(earner.id), False)
            _set_new(str(earner.name), False)
            _set_new(_new_key(str(earner.name), str(earner.id)), False)
            _forget_created(str(earner.name), "none", str(earner.id))
            return
        if ready:
            # Read again under the lock: what the caller saw may describe a run
            # of the tunnel that has ended since (/run is a tmpfs, so a fresh
            # read is the current run's). False is never read again into True.
            sidecar.reload()
            ready = _read_exit(sidecar) is not None
        action = earner_action(earner, sidecar, ready)
        if action == "stop":
            # ``ready`` False may come from a read that failed, or from a run
            # that has ended since: only the current run answering that it has
            # no /run/ready (written once per run; only a trip or a dead watchdog removes it) stops it.
            sidecar.reload()
            run = _started_at(sidecar)
            missing = _ready_missing(sidecar)
            sidecar.reload()
            if not missing or _started_at(sidecar) != run or earner_action(earner, sidecar, False) != "stop":
                return
            logger.warning("%s runs in a run of its tunnel that has not proved an exit; stopping it", earner.name)
            earner.stop(timeout=orchestrator._get_stop_timeout(slug))
            return
        if action not in ("start", "restart"):
            return
        if _start_in_ready_run(earner, sidecar, slug, restart=action == "restart", wait=wait):
            earner.reload()
            logger.info("Started %s inside its tunnel, which is ready", earner.name)
    except _StartUnanswered:
        raise  # _recover settles it
    except Exception as exc:  # noqa: BLE001 - the next heartbeat tries again
        logger.warning("Could not start %s inside its tunnel: %s", earner.name, exc)


def earner_action(earner: Any, sidecar: Any, ready: bool) -> str | None:
    """What the heartbeat does to an earner: "restart", "start", "stop" or nothing.

    Nothing happens until the tunnel is running and has written /run/ready,
    which it does only after its firewall is loaded and an exit through the
    tunnel was seen. So an earner never enters a namespace that could still
    leak, including after a reboot or a daemon restart (Docker does not start
    a proxied earner on its own; see orchestrator.deploy_raw).

    A running earner whose tunnel started after it sits in the old namespace,
    which has no way out: it does not leak, it just stops earning until it is
    restarted into the new one. An earner that is not running while its
    tunnel is up was stopped by a reboot or by its own crash; one the owner or
    the cap stopped is held (HELD_MARKER), and status() never asks about it.

    A running earner that started in the tunnel's current run while that run
    has not written /run/ready is stopped: it joined a namespace nobody proved
    (a start that raced a restart of the tunnel), and it starts again once the
    run is ready. Started before the run, it sits in the old namespace and is
    left as it is. A False ``ready`` may be a read that failed, so the caller
    stops it only when the current run answers it has no /run/ready
    (_start_when_ready).
    """
    if getattr(sidecar, "status", "") != "running":
        return None
    status = getattr(earner, "status", "")
    if not ready:
        in_this_run = status == "running" and _started_at(earner) >= _started_at(sidecar)
        return "stop" if in_this_run else None
    if status == "running":
        return "restart" if _started_at(sidecar) > _started_at(earner) else None
    if status in ("exited", "created"):
        return "start"
    return None


def status(collect_stats: bool = True) -> list[dict[str, Any]]:
    """One entry per proxied copy on this worker."""
    return status_with_inventory(collect_stats)[0]


def status_with_inventory(collect_stats: bool = True) -> tuple[list[dict[str, Any]], bool]:
    """One entry per proxied copy on this worker, for the heartbeat.

    Also reports whether the inventory was complete. Older observations can
    still supply traffic counters even if the final Docker list failed.

    Traffic is the tunnel's: the earner has no interface of its own, so its
    stats carry no network counters, and every byte it moves crosses the
    tunnel's eth0. Copies that share a tunnel report the same counters and the
    same tunnel id; the UI's cap counts one tunnel id once (proxies.account).
    """
    _replace_soon()
    # A change that holds _swap_lock longer (a replacement stopping copy after
    # copy) costs this reading, never the heartbeat: the worker sends it with
    # its copies not known, which the UI never takes for gone.
    if not _swap_lock.acquire(timeout=STATUS_SWAP_WAIT):
        raise ProxyTunnelError(t("err.proxy_tunnel.change_proxy_s_tunnel_moving"))
    try:
        return _status(collect_stats)
    finally:
        _swap_lock.release()


#: Seconds status() waits for a tunnel change to let go of _swap_lock.
STATUS_SWAP_WAIT = 20


def _status(collect_stats: bool) -> tuple[list[dict[str, Any]], bool]:
    try:
        client = orchestrator._get_client()
        found = client.containers.list(all=True, filters={"label": [f"{LABEL_MANAGED}=true", LABEL_PROXY]})
    except Exception as exc:  # noqa: BLE001 - the heartbeat says it could not look
        raise ProxyTunnelError(t("err.proxy_tunnel.could_not_list_proxied_copies", exc=redact(str(exc)))) from None
    conflicts: dict[str, str] = {}
    # Moves a worker died in come first: a copy aside or staged is still a copy.
    with contextlib.suppress(Exception):
        if recover_moves(conflicts=conflicts, listed=found):
            found = client.containers.list(all=True, filters={"label": [f"{LABEL_MANAGED}=true", LABEL_PROXY]})
    # An old earner a redeploy left aside, with no deploy of its proxy running:
    # removed beside its replacement, or the copy again when the name is free.
    if any(str(getattr(c, "name", "")).endswith(orchestrator.REPLACED_SUFFIX) and _is_earner(c) for c in found):
        for aside in [c for c in found if str(getattr(c, "name", "")).endswith(orchestrator.REPLACED_SUFFIX)]:
            name = str(aside.name).removesuffix(orchestrator.REPLACED_SUFFIX)
            if conflict := _settle_replaced_unless_busy(client, aside):
                conflicts[name] = conflict
        with contextlib.suppress(Exception):
            found = client.containers.list(all=True, filters={"label": [f"{LABEL_MANAGED}=true", LABEL_PROXY]})
    # A staged tunnel past any change's timeout: one copies live in (staged or
    # aside ones included) is a change to finish; an empty one is a leftover
    # holding the proxy login, removed here, since the startup sweep skips those
    # still young when the worker starts.
    # A change it could not finish is reported on the copies already in the
    # staged tunnel, which the report below cannot pair with any tunnel.
    stuck: dict[str, dict[str, Any]] = {}
    every_earner = [c for c in found if _labels(c).get(LABEL_ROLE) != ROLE_TUNNEL]
    for container in found:
        if (
            str(getattr(container, "name", "")).endswith(STAGED_SUFFIX)
            and _labels(container).get(LABEL_ROLE) == ROLE_TUNNEL
            and _age_seconds(container) >= STAGED_STALE_SECONDS
            and not _promotion_pending(str(container.name).removesuffix(STAGED_SUFFIX))
        ):
            if any(_tunnel_id_of(e) == container.id for e in every_earner):
                if (reason := _finish_stale_staged(client, container)) is not None:
                    stuck[container.id] = {
                        "tunnel": str(container.name),
                        "age_seconds": int(_age_seconds(container)),
                        "reason": reason,
                        "reason_wire": wire(reason),
                    }
            else:
                _remove_quietly(container, SIDECAR_STOP_SECONDS)
    # The earlier list still supplies traffic samples for the caps. Recovery
    # and deploys can change it, so it cannot prove any copy absent.
    listed = True
    try:
        found = client.containers.list(all=True, filters={"label": [f"{LABEL_MANAGED}=true", LABEL_PROXY]})
    except Exception as exc:  # noqa: BLE001 - preserve available traffic samples
        listed = False
        logger.warning("Could not refresh the proxied-copy inventory: %s", redact(str(exc)))
    # Include staged tunnels here. They are left out of the status pairing
    # below, but their service's own tunnel label still identifies its copy.
    tunnel_owners = {c.id: _own_key(c) for c in found if _is_shared(c)}
    tunnels: dict[str, Any] = {}
    earners: list[Any] = []
    asides: dict[tuple[str, str], Any] = {}
    halves: dict[tuple[str, str], Any] = {}
    for container in found:
        if str(getattr(container, "name", "")).endswith((STAGED_SUFFIX, MOVING_SUFFIX)):
            if _is_earner(container):
                # A half of a move recover_moves left alone (still young, or it
                # failed): the aside one first, the copy recover_moves restores.
                labels = _labels(container)
                key = (labels.get(LABEL_SERVICE, ""), labels.get(LABEL_PROXY, ""))
                if key not in halves or str(container.name).endswith(MOVING_SUFFIX):
                    halves[key] = container
            continue
        if _labels(container).get(LABEL_ROLE) == ROLE_TUNNEL:
            tunnels[container.id] = container
        elif not str(getattr(container, "name", "")).endswith(orchestrator.REPLACED_SUFFIX):
            earners.append(container)
        elif _is_earner(container):
            # An old earner kept aside until its replacement runs: by a deploy
            # still running, or one settling could not give its name back.
            labels = _labels(container)
            asides[(labels.get(LABEL_SERVICE, ""), labels.get(LABEL_PROXY, ""))] = container
    pairs: dict[tuple[str, str], tuple[Any | None, Any | None]] = {}
    used: set[str] = set()
    for earner in earners:
        labels = _labels(earner)
        tunnel = tunnels.get(_tunnel_id_of(earner))
        if tunnel is None:
            # An earner whose NetworkMode names no tunnel we know: its legacy
            # tunnel by name, if any (an older worker, or an older docker-py).
            tunnel = next(
                (
                    tunnel_item
                    for tunnel_item in tunnels.values()
                    if tunnel_item.name == tunnel_name(labels.get(LABEL_SERVICE, ""), labels.get(LABEL_PROXY, ""))
                ),
                None,
            )
        if tunnel is not None:
            used.add(tunnel.id)
        pairs[(labels.get(LABEL_SERVICE, ""), labels.get(LABEL_PROXY, ""))] = (earner, tunnel)
    # While the name is free or held by a failed replacement, the old earner
    # aside is the copy, and may still run its ids: it is listed, never
    # started here, and with no digest, so the UI neither takes the failed
    # one's ids for the copy's nor lets go of a hold because the copy looks gone.
    unproven: set[tuple[str, str]] = set()
    for key, aside in asides.items():
        holder = pairs.get(key, (None, None))[0]
        try:
            # The rule settlement and start recovery use: the copy reported, and
            # its identity proof, are always the one they keep.
            replaced = holder is None or (holder.id != aside.id and _aside_is_copy(holder, aside))
        except OSError:
            replaced = True
        if replaced:
            tunnel = tunnels.get(_tunnel_id_of(aside))
            if tunnel is not None:
                used.add(tunnel.id)
            pairs[key] = (aside, tunnel)
            unproven.add(key)
    # While a move has an original aside, keep it as the copy and leave
    # starts to recover_moves. The holder may only have been renamed.
    for key, half in halves.items():
        holder = pairs.get(key, (None, None))[0]
        moving = str(half.name).endswith(MOVING_SUFFIX)
        if moving and _committed_move(client, str(half.name).removesuffix(MOVING_SUFFIX), holder, half) == "committed":
            continue
        if moving or holder is None:
            tunnel = tunnels.get(_tunnel_id_of(half))
            if tunnel is not None:
                used.add(tunnel.id)
            pairs[key] = (half, tunnel)
            unproven.add(key)
    for tunnel in list(tunnels.values()):
        # A shared tunnel no copy lives in holds the proxy login (and a tailnet
        # device) for nothing. Not a young one, which a deploy may be filling.
        if tunnel.id not in used and _is_shared(tunnel) and _age_seconds(tunnel) >= STAGED_STALE_SECONDS:
            _drop_empty_shared(client, tunnel)
            continue
        # A legacy tunnel whose earner is gone still reports, so the UI sees it.
        if tunnel.id not in used and not _is_shared(tunnel):
            labels = _labels(tunnel)
            pairs.setdefault((labels.get(LABEL_SERVICE, ""), labels.get(LABEL_PROXY, "")), (None, tunnel))
    # A tunnel cp-watch stopped (its firewall changed while it ran, or a probe
    # left from the box's own IP) holds its copies stopped, so nothing starts
    # them again until their owner does. An isolated tunnel whose gate went
    # down otherwise is stopped, so the heartbeat starts both again together.
    trips: set[str] = set()
    recorded = _record_unrecorded_trips()
    _drop_cleared_trips()
    # Memory first: a trip record the disk cannot read hides none kept there.
    watchdog_held: set[str] = set(_trips_unrecorded)
    with contextlib.suppress(OSError):
        watchdog_held |= tripped_copies()
    for key, (earner, sidecar) in pairs.items():
        if sidecar is None or key in unproven:
            continue
        try:
            if tripped(client, sidecar) and _hold_tripped(sidecar, earner, key[1]):
                trips.add(sidecar.id)
            elif is_isolated(sidecar) and sidecar.status == "running" and not _gate_running(client, sidecar):
                _stop_gateless(sidecar, key[1])
        except Exception as exc:  # noqa: BLE001 - the next beat looks again
            logger.warning("Could not check the watchdog of %s: %s", sidecar.name, redact(str(exc)))
    # A copy a trip held that still runs (its stop failed): stopped, whatever
    # its tunnel and whatever the checks above did, a half of a move too.
    if watchdog_held:
        _stop_watchdog_held(client, [c for c in found if _is_earner(c)], watchdog_held)
    if recorded:
        # On disk now, and no container of theirs runs: memory lets them go.
        running = {_watchdog_name(c) for c in found if _is_earner(c) and getattr(c, "status", "") in _LIVE}
        with _held_lock:
            _trips_unrecorded.difference_update(recorded - running)
    _sweep_gates(client)
    # Which copies the owner or the cap stopped, so the UI can tell them from
    # ones that died. Unreadable: not said, and the UI alerts on what is gone only.
    try:
        stopped: set[str] | None = held()
    except OSError:
        stopped = None
    # Docker never starts a shared tunnel this worker made on its own
    # (sidecar_kwargs): one that is down while a copy in it should run is
    # started here, and its copies on a later beat, once it is ready. One an
    # older worker made is replaced (_replace_restarting_tunnels, in the
    # background), and is never started as it is. A copy
    # whose stop marker cannot be read starts no tunnel. A legacy pair is left
    # to Docker as it was: a stop by an older worker left no marker, so only
    # Docker knows whether its owner stopped it, and its next start moves it
    # into a shared tunnel.
    for key, (earner, sidecar) in pairs.items():
        if (
            stopped is not None
            and earner is not None
            and _is_shared(sidecar)
            and not _replaced_before_use(sidecar)
            and key not in unproven
            and str(earner.name) not in conflicts
            and getattr(sidecar, "status", "") == "exited"
            and str(earner.name) not in stopped
            and not _failed_or_unknown(earner)
        ):
            _start_down_tunnel(sidecar, key[1], str(earner.name))
    live = {tunnel_item.id: tunnel_item for _, tunnel_item in pairs.values() if tunnel_item is not None}
    stats = orchestrator._collect_stats_bulk(list(live.values())) if collect_stats else {}
    exits = {tid: _read_exit(tunnel_item) for tid, tunnel_item in live.items()}
    out: list[dict[str, Any]] = []
    recorded = _recorded_containers()
    for (slug, proxy_id), (earner, sidecar) in sorted(pairs.items()):
        exit_info = exits.get(sidecar.id) if sidecar is not None else None
        aside = (slug, proxy_id) in unproven
        # A deploy that failed or never said it went through left this earner:
        # it is not the copy, so it proves no ids, and recovery removes it.
        failed = False
        if not aside and earner is not None:
            try:
                failed = _recorded_failed(earner)
            except OSError:
                failed = True  # not known; _start_when_ready reads it again and does nothing
        name = str(earner.name) if earner is not None and not aside else earner_name(slug, proxy_id)
        conflict = conflicts.get(name)
        if earner is not None and not aside and conflict is None and failed:
            try:
                _require_resolved_deploy(earner, None)
            except RecoveryConflict as exc:
                conflict = str(exc)
                logger.warning("%s", conflict)
            except OSError:
                pass
        if (
            not conflict
            and not aside
            and earner is not None
            and (failed or earner_action(earner, sidecar, exit_info is not None) is not None)
        ):
            _recover(earner, sidecar, slug, proxy_id, ready=exit_info is not None)
        _, _, rx, tx = stats.get(sidecar.id, (None, None, None, None)) if sidecar is not None else (None,) * 4
        try:
            pid = int(proxy_id)
        except ValueError:
            continue
        out.append(
            {
                "slug": slug,
                "proxy_id": pid,
                "name": earner.name if earner is not None and not aside else earner_name(slug, pid),
                "status": earner.status if earner is not None else "missing",
                "container_id": earner.short_id if earner is not None else "",
                # What a routed service runs, for the UI's outdated-image notice.
                "image": _image_of(earner) if earner is not None else "",
                "tunnel_status": sidecar.status if sidecar is not None else "missing",
                "tunnel_container_id": sidecar.short_id if sidecar is not None else "",
                "tunnel_started_at": _started_at(sidecar) if sidecar is not None else "",
                "tunnel_shared": bool(sidecar is not None and _is_shared(sidecar)),
                # Its own namespace behind a gate (it holds NET_ADMIN or NET_RAW).
                "isolated": is_isolated(sidecar),
                # cp-watch stopped its tunnel; it stays stopped until its owner starts it.
                # Its watchdog's hold outlives the trip exit code another copy's Start clears.
                "tripped": (sidecar is not None and sidecar.id in trips) or name in watchdog_held,
                "net_rx_bytes": rx,
                "net_tx_bytes": tx,
                "exit_ip": (exit_info or {}).get("ip"),
                "exit_country": (exit_info or {}).get("country"),
                # A WireGuard server that has not answered for 3 minutes
                # (tunnel/cp-wg-hold), in the tunnel's own /run/ready or, for
                # an isolated copy, in its gate's, which owns wg0.
                "exit_stale": exit_info is not None and (bool(exit_info.get("stale")) or _gate_stale(sidecar)),
            }
        )
        if aside and tunnel_owners.get(_tunnel_id_of(earner)) == slug:
            out[-1]["routed_move"] = True
        if conflict:
            out[-1]["recovery_skipped"] = conflict
            if wired := wire(conflict):
                out[-1]["recovery_skipped_wire"] = wired
        elif sidecar is not None and (
            failure := _own_replacement_failure(sidecar.id)
            or _own_replacement_failure(_replace_waiting.get(sidecar.id, ""))
        ):
            out[-1]["recovery_skipped"] = failure.reason
            if wired := wire(failure.reason):
                out[-1]["recovery_skipped_wire"] = wired
        saved = recorded.get(str(earner.name)) if earner is not None else None
        identity_proven = not aside
        if identity_proven and earner is not None and saved != earner.id:
            try:
                _, _, clone_id, phase = _move_record(str(earner.name))
            except RecoveryConflict:
                pass
            except OSError:
                identity_proven = False
            else:
                if earner.id == clone_id and phase in ("started-and-ready", "committed", "original-removed"):
                    identity_proven = False
        if identity_proven and saved:
            out[-1]["recorded_container"] = saved
        if stopped is not None and earner is not None:
            out[-1]["held"] = out[-1]["name"] in stopped
        if earner is not None and identity_proven and not failed and not conflict:
            # The keyed hash of the device ids it runs with, never the ids: the
            # UI's proof before it records this copy in the identity ledger.
            out[-1].update(orchestrator._identity_entry(earner, slug))
        if sidecar is None and earner is not None and (change := stuck.get(_tunnel_id_of(earner))):
            out[-1]["tunnel_change"] = dict(change)
    return out, listed


def _hold_tripped(tunnel: Any, earner: Any | None, proxy_id: str) -> bool:
    """Hold the copy of a tripped tunnel stopped, and stop what still runs of both. Under the proxy's lock.

    False when the tunnel, read again under the lock, is no longer tripped (its
    owner's Start got there first). True otherwise, also when the lock is busy
    and nothing was done this beat."""
    lock = _deploy_lock(int(proxy_id)) if proxy_id.isdigit() else None
    if lock is None or not lock.acquire(blocking=False):
        return True
    try:
        tunnel.reload()
        client = orchestrator._get_client()
        if not tripped(client, tunnel):
            return False
        # The beat listed this earner before the lock: a deploy may have
        # replaced it since, under the same name, in another tunnel. The hold
        # is for this container in this tunnel only.
        if earner is not None:
            try:
                earner.reload()
            except NotFound:
                earner = None
            else:
                if _tunnel_id_of(earner) != tunnel.id:
                    earner = None
        if earner is not None:
            name = str(earner.name)
            # Recorded as the watchdog's even when already held: the cap's or the
            # owner's stop may have written that hold, and only this one keeps the cap off.
            try:
                was_held = name in held()
            except OSError:
                was_held = True  # only what the log says
            try:
                _hold_for_trip(name)
            except ProxyTunnelError:
                # Kept in memory (_trips_unrecorded): it still stops now.
                earner.reload()
                if earner.status in _LIVE:
                    earner.stop(timeout=orchestrator._get_stop_timeout(_labels(earner).get(LABEL_SERVICE) or ""))
                raise
            if not was_held:
                logger.warning(
                    "%s was stopped: the watchdog of its tunnel %s tripped (its firewall changed, or traffic left "
                    "from this box's own address). It starts again only when its owner starts it.",
                    name,
                    tunnel.name,
                )
            earner.reload()
            if earner.status in _LIVE:
                earner.stop(timeout=orchestrator._get_stop_timeout(_labels(earner).get(LABEL_SERVICE) or ""))
                # docker-py keeps the status it read until a reload: this beat reports it too.
                earner.reload()
        tunnel.reload()
        if tunnel.status in _LIVE:
            tunnel.stop(timeout=SIDECAR_STOP_SECONDS)
            tunnel.reload()
        _stop_gate(client, tunnel)
        return True
    finally:
        lock.release()


def _watchdog_name(container: Any) -> str:
    """The copy ``container`` is, or is a half or an aside of."""
    name = str(container.name)
    for suffix in (STAGED_SUFFIX, MOVING_SUFFIX, orchestrator.REPLACED_SUFFIX):
        name = name.removesuffix(suffix)
    return name


def _stop_watchdog_held(client: Any, earners: list[Any], watchdog_held: set[str]) -> None:
    """Stop every container of a copy a tunnel trip held that still runs. Under each proxy's lock.

    _hold_and_stop records every hold before it stops anything, so a stop
    Docker refused leaves the copy held but running, in a tunnel that may
    never trip again, where nothing else looks at it. Both records are read
    again under the lock: an owner's Start or deploy that cleared them first
    keeps its copy running. A lock someone holds, a record that cannot be read
    or a stop that fails leaves it to the next beat."""
    by_proxy: dict[str, list[Any]] = {}
    for earner in earners:
        if getattr(earner, "status", "") in _LIVE and _watchdog_name(earner) in watchdog_held:
            by_proxy.setdefault(_labels(earner).get(LABEL_PROXY, ""), []).append(earner)
    for proxy_id, running in by_proxy.items():
        lock = _deploy_lock(int(proxy_id)) if proxy_id.isdigit() else None
        if lock is None or not lock.acquire(blocking=False):
            continue
        try:
            for earner in running:
                name = _watchdog_name(earner)
                try:
                    try:
                        earner.reload()
                    except NotFound:
                        continue
                    except Exception as exc:  # noqa: BLE001 - the listing said it runs: stopped by its ID
                        logger.warning("Could not read %s, held by a trip: %s", earner.name, redact(str(exc)))
                    else:
                        if earner.status not in _LIVE:
                            continue
                    try:
                        trip = _trip_held(name)
                    except OSError:
                        trip = True  # it was this beat: a clear needs the record read
                    if not trip:
                        continue
                    if name not in _trips_unrecorded and name not in held():
                        continue  # its owner's Start cleared the stop
                    logger.warning("%s runs though the watchdog of its tunnel held it; stopping it", earner.name)
                    earner.stop(timeout=orchestrator._get_stop_timeout(_labels(earner).get(LABEL_SERVICE) or ""))
                    # docker-py keeps the status it read until a reload: this beat reports it too.
                    earner.reload()
                except NotFound:
                    continue
                except Exception as exc:  # noqa: BLE001 - the next beat tries again
                    logger.warning("Could not stop %s, held by a trip: %s", earner.name, redact(str(exc)))
        finally:
            lock.release()


def _stop_gate(client: Any, tunnel: Any, *, strict: bool = False) -> None:
    """Stop the gate of an isolated ``tunnel``, so it holds no proxy session while the tunnel is down.

    Its network stays: the next start makes a new gate on it (_gate_up). A gate
    that does not stop is logged, and raised when ``strict`` (a Stop, which says so)."""
    gate = _gate_of(client, tunnel) if is_isolated(tunnel) else None
    if gate is not None and getattr(gate, "status", "") in _LIVE:
        try:
            gate.stop(timeout=SIDECAR_STOP_SECONDS)
        except Exception as exc:
            logger.warning("Could not stop the gate of %s: %s", tunnel.name, redact(str(exc)))
            if strict:
                raise


def _stop_gateless(tunnel: Any, proxy_id: str) -> None:
    """Stop an isolated tunnel whose gate is down, so the next start brings both up. Under the proxy's lock."""
    lock = _deploy_lock(int(proxy_id)) if proxy_id.isdigit() else None
    if lock is None or not lock.acquire(blocking=False):
        return
    try:
        tunnel.reload()
        if tunnel.status == "running" and not _gate_running(orchestrator._get_client(), tunnel):
            logger.warning("The gate of %s is down; stopping it so both start again together", tunnel.name)
            tunnel.stop(timeout=SIDECAR_STOP_SECONDS)
            # docker-py keeps the status it read until a reload: this beat starts it again.
            tunnel.reload()
    finally:
        lock.release()


def _failed_or_unknown(earner: Any) -> bool:
    try:
        return _recorded_failed(earner)
    except OSError:
        return True


def _restarts_by_itself(container: Any) -> bool:
    """Whether Docker starts ``container`` again on its own: the restart policy older workers gave every tunnel.

    The worker cannot take the policy away: the socket proxy refuses a
    container update on purpose (docs/security-defaults.md). So a shared
    tunnel that has it is replaced (_replace_restarting), and no earner starts
    in it meanwhile (_start_in_ready_run)."""
    policy = (((getattr(container, "attrs", None) or {}).get("HostConfig") or {}).get("RestartPolicy") or {}).get(
        "Name"
    )
    return str(policy or "no") != "no"


def _lacks_inner_dns(container: Any) -> bool:
    """Whether ``container`` is an isolated tunnel made without a resolver of its own (by v3.2.1).

    Such a tunnel leaves its copy's lookups to Docker's resolver, which an
    engine before 25.0.5 forwards through the host (INNER_DNS). A container's
    resolvers cannot change, so it is replaced, as one that restarts by itself
    is: on the next start or deploy (_ensure_tunnel), and by the heartbeat
    once its copies are settled (_replace_restarting_tunnels). Until then
    nothing starts it, or a copy in it, as it is (_replaced_before_use)."""
    dns = ((getattr(container, "attrs", None) or {}).get("HostConfig") or {}).get("Dns")
    return is_isolated(container) and list(dns or []) != [INNER_DNS]


def _replaced_before_use(container: Any) -> bool:
    """Whether ``container`` is an older worker's tunnel that no copy may run in as it is.

    That is one Docker restarts by itself (_restarts_by_itself), or an isolated
    one made without its own resolver (_lacks_inner_dns). Nothing starts it, or
    a copy in it, unchanged: it is replaced first (_replace_restarting)."""
    return _restarts_by_itself(container) or _lacks_inner_dns(container)


def _why_replaced(container: Any) -> str:
    """Why _replaced_before_use holds for ``container``, for the log."""
    if _restarts_by_itself(container):
        return "which an older worker made to restart by itself"
    return "which an older worker made without a resolver of its own"


def _replace_restarting(
    client: Any,
    tunnel: Any,
    *,
    deadline: float | None = None,
    move_target: _StartApproval | None = None,
    chosen: str | None = None,
) -> tuple[Any, dict[str, Any]]:
    """Replace ``tunnel``, a shared tunnel an older worker made, with one Docker never restarts on its own.

    Returns the tunnel its copies live in now, ready. On the settings it holds,
    read back as migrate_legacy reads them, with the proxy's address looked up
    again as a start would. It goes through _ensure_tunnel's staged
    replacement: the new tunnel proves its exit and takes the final name
    first. Then each copy is recreated with its settings and volumes, and a
    copy that was running starts in the new tunnel. The old tunnel goes once
    no copy lives in it.

    A failure before the copies move leaves the originals as they were.
    During a move, the original copy stays until its clone can start
    (_clone_into). The original stays stopped if it had to stop for the move.
    Copies already moved keep running in the new tunnel. The heartbeat
    retries the copies still in the old one after STAGED_STALE_SECONDS.

    One kept under RETIRED_SUFFIX gets its name back when that name is free
    (_reclaim_retired). If a current replacement already has the name, its
    copies move into that tunnel once it is ready, even if it is still empty.
    Either way the copies end up in the tunnel this returns.

    ``deadline`` bounds the image pull (start_sidecar). The caller holds the
    proxy's lock, never _swap_lock."""
    why = _why_replaced(tunnel)
    _check_move_targets(client, _members(client, tunnel), move_target, chosen)
    pid = int(_labels(tunnel).get(LABEL_PROXY, ""))
    key = _own_key(tunnel)
    final = shared_tunnel_name(pid, key)
    if _recover_tunnel_promotion(client, pid, key, final):
        tunnel.reload()
    staged = str(tunnel.name) == final + STAGED_SUFFIX
    target = _get(client, final) if str(tunnel.name) != final else None
    if (
        str(tunnel.name) != final
        and not staged
        and (target is None or (_replaced_before_use(target) and not _members(client, target)))
    ):
        # A free final name, or one an empty obsolete tunnel holds: nothing in
        # that one drives its replacement, so this one's copies take the name
        # (_reclaim_retired), and the tunnel is replaced below as the final one.
        _reclaim_retired(client, pid, key, final, retired=tunnel)
        tunnel.reload()
        target = _get(client, final) if str(tunnel.name) != final else None
    if str(tunnel.name) != final and not (staged and (target is None or _replaced_before_use(target))):
        if not _is_tunnel_for(target, pid, key) or _replaced_before_use(target):
            raise ProxyTunnelError(t("err.proxy_tunnel.replaced_once_runs_worker_s", name=tunnel.name, final=final))
        _require_no_moves(client, tunnel, target)
        for member in _members(client, tunnel):
            if not _committed_leftover(client, member):  # it stays (_move_members)
                _refuse_unmovable(member, isolated=is_isolated(target))  # before the target is started for them
        # The source's watchdog may have stopped it before any heartbeat held its
        # copies (_hold_tripped): they are held here, under the proxy's lock,
        # before any is picked to move and start; only a Start's own copy moves.
        tunnel.reload()
        _hold_others_if_tripped(client, tunnel, chosen)
        target.reload()
        retry_inner = _exited_tripped(target)
        gate = _gate_of(client, target)
        retry_gate = gate.id if gate is not None and _exited_tripped(gate) else None
        retry_trip = retry_inner or retry_gate is not None
        # An owner can retry a tripped destination once it is empty.
        if retry_trip and (chosen is None or _members(client, target)):
            _hold_others(client, target, None)
            raise ProxyTunnelError(t("err.proxy_tunnel.replaced_once_ready", name=tunnel.name, final=final))
        gate_down = (
            target.status == "running"
            and is_isolated(target)
            and not _gate_running(client, target)
            and not _members(client, target)
        )
        if (retry_trip or gate_down) and target.status in _LIVE:
            # The ready file can outlive a gate. Replace it on a stopped inner.
            target.stop(timeout=SIDECAR_STOP_SECONDS)
            target.reload()
            if target.status in _LIVE:
                raise ProxyTunnelError(t("err.proxy_tunnel.replaced_once_ready", name=tunnel.name, final=final))
        if target.status != "running":
            # Down, as when every copy in it was stopped: started on the
            # settings it holds, as a start does, since a copy moving in should
            # run. Nothing else starts it, so the move would wait for good.
            refresh_proxy_ip(target)
            if (not retry_inner and _exited_tripped(target)) or (not retry_trip and tripped(client, target)):
                _hold_others(client, target, None)
                raise ProxyTunnelError(t("err.proxy_tunnel.replaced_once_ready", name=tunnel.name, final=final))
            _gate_up(client, target, keep_trip=True, retry_gate=retry_gate)
            try:
                target.start()
            except Exception:
                # Its new gate holds a proxy session or a tailnet device: down
                # again unless the start went through after all (one that timed out).
                with contextlib.suppress(Exception):
                    target.reload()
                    if target.status not in _LIVE:
                        _stop_gate(client, target)
                raise
            try:
                _wait_ready(target)
            except Exception:
                _stop_if_unwanted(client, target)
                raise
        if (exit_info := _read_exit(target)) is None:
            raise ProxyTunnelError(t("err.proxy_tunnel.replaced_once_ready", name=tunnel.name, final=final))
        with _swap_lock:
            # Again: the target's start and wait gave the source time to trip.
            tunnel.reload()
            _hold_others_if_tripped(client, tunnel, chosen)
            # And during the move: the copies that moved are held then, as they
            # are out of every other tunnel (_move_checked).
            _move_checked(client, tunnel, target, [], chosen, move_target, chosen)
            _remove_original(client, tunnel, target)
        logger.info("Moved the copies of %s into %s", tunnel.name, final)
        return target, exit_info
    try:
        files = _read_all_files(tunnel)
    except Exception as exc:  # noqa: BLE001 - the detail may hold the proxy's secrets
        raise ProxyTunnelError(
            t("err.proxy_tunnel.could_not_read_settings", name=tunnel.name, exc=redact(str(exc)))
        ) from None
    if host := files.get("proxy_host"):
        files["proxy_ip"] = resolve_proxy_ip(host)
    files = _with_digest(files)
    replaced = _ensure_tunnel(
        client,
        pid,
        None,
        files.get("own_ip") or None,
        files=files,
        slug=key,
        deadline=deadline,
        move_target=move_target,
        # A routed isolated copy's key is its slug, with no ".own" to say so.
        isolated=is_isolated(tunnel),
        starting=chosen,
    )
    logger.info("Replaced %s, %s", tunnel.name, why)
    return replaced


@dataclass(frozen=True)
class _ReplacementFailure:
    attempted_at: float
    source_id: str
    reason: str


#: Tunnel ID -> last failed replacement. The target keeps the shared cooldown.
_replace_failed: dict[str, _ReplacementFailure] = {}
#: Legacy tunnel ID -> ID of the shared tunnel whose replacement its copy waits on
#: (when every copy in that one is held), so the copy reports that attempt's failure.
_replace_waiting: dict[str, str] = {}


def _own_replacement_failure(tunnel_id: str) -> _ReplacementFailure | None:
    failure = _replace_failed.get(tunnel_id)
    return failure if failure is not None and failure.source_id == tunnel_id else None


RECOVERY_SKIPPED = Reason("reason.tunnel.recovery_skipped_target_changed")
#: Seconds an image pull under the proxy's lock waits for the tunnel image: the
#: heartbeat's replacement (_replace_restarting_tunnels) and a start (_pull_deadline).
REPLACE_PULL_SECONDS = 60
#: Held while the heartbeat's replacement runs, so a beat starts no second one (_replace_soon).
_replacing = threading.Lock()


def _in_background(work: Any) -> None:
    """Run ``work`` in a thread of its own. Tests run it in place (tests/conftest.py)."""
    threading.Thread(target=work, name="tunnel-replacement", daemon=True).start()


def _replace_soon() -> None:
    """Start _replace_restarting_tunnels in the background, unless a try is still running.

    One try can take minutes: an image pull, the new tunnel's exit
    (READY_TIMEOUT), then each copy's stop (its stop timeout). Run in the
    heartbeat, it held the heartbeat past the UI's offline threshold."""
    if not _replacing.acquire(blocking=False):
        return

    def work() -> None:
        try:
            _replace_restarting_tunnels()
        finally:
            _replacing.release()

    try:
        _in_background(work)
    except BaseException:
        if _replacing.locked():
            _replacing.release()
        raise


def _replace_restarting_tunnels() -> None:
    """Replace, for the heartbeat, a tunnel an older worker made that a copy in it should run in.

    That is one Docker restarts by itself (_restarts_by_itself), or an isolated
    one made without its own resolver (_lacks_inner_dns).

    In the background (_replace_soon), one try per beat. Tunnels that haven't
    had a try go first, oldest first. The rest wait STAGED_STALE_SECONDS
    after failure and retry in order of least recent attempt; legacy copies
    that wait on one shared tunnel share its wait, and take turns.
    The image pull waits REPLACE_PULL_SECONDS at most, since it holds the
    proxy's lock (a Stop waits for it): a pull past that fails the try before
    anything changed, and Docker finishes it for the next. Under the proxy's
    lock (one someone holds means the next beat), and only once its copies
    are settled: none
    half moved, aside or left by a deploy that did not finish, since
    recreating one would lose the record that tells it apart. A running one
    with no exit is left: a new one on its settings would have none either.
    One whose copies are all stopped is left for the start that brings one
    back, which replaces it (_ensure_tunnel).

    A shared tunnel is replaced (_replace_restarting), also one kept under
    RETIRED_SUFFIX. A legacy pair's tunnel moves its copy into the shared
    tunnel (_migrate_proxy), only once that copy must start or restart, when
    its tunnel is ready: until then it runs where it is, and is not recreated."""
    try:
        client = orchestrator._get_client()
        found = client.containers.list(
            all=True, filters={"label": [f"{LABEL_MANAGED}=true", f"{LABEL_ROLE}={ROLE_TUNNEL}", LABEL_PROXY]}
        )
    except Exception:  # noqa: BLE001 - _status reports a listing that fails
        return
    found_ids = {tunnel.id for tunnel in found}
    if _failed_gates or _pending_gate_stops:
        _retry_failed_gates(client, found, found_ids)
    for tid in _replace_failed.keys() - found_ids:
        del _replace_failed[tid]
    for tid, waited in list(_replace_waiting.items()):
        if tid not in found_ids or waited not in found_ids:
            del _replace_waiting[tid]
    by_name = {str(tunnel.name): tunnel for tunnel in found}

    def attempted_at(tunnel: Any) -> float:
        failure = _replace_failed.get(tunnel.id)
        return failure.attempted_at if failure is not None else float("-inf")

    def order(tunnel: Any) -> tuple[float, float, float]:
        # A legacy copy waits on its shared destination's cooldown, and among
        # those the one tried least recently goes first, or the oldest that
        # keeps failing would take every turn.
        attempted = own = attempted_at(tunnel)
        pid = _labels(tunnel).get(LABEL_PROXY, "")
        if _replace_failed and pid.isdigit() and not _is_shared(tunnel) and _replaced_before_use(tunnel):
            with contextlib.suppress(ProxyTunnelError):
                destination = by_name.get(_legacy_destination_name(tunnel, int(pid)))
                if _is_tunnel(destination, int(pid)) and _replaced_before_use(destination):
                    attempted = max(attempted, attempted_at(destination))
        return attempted, own, -_age_seconds(tunnel)

    for tunnel in sorted(found, key=order):
        pid = _labels(tunnel).get(LABEL_PROXY, "")
        if not pid.isdigit() or not _is_tunnel(tunnel, int(pid)):
            continue
        shared = _is_shared(tunnel, int(pid))
        key = _own_key(tunnel) if shared else None
        final = shared_tunnel_name(int(pid), key)
        name = str(tunnel.name)
        backup = shared and name == _replacement_backup_name(final, tunnel)
        staged = name == final + STAGED_SUFFIX
        promoting = shared and name == final and final + STAGED_SUFFIX in by_name and _promotion_pending(final)
        stopping_legacy = not shared and tunnel.status == "exited"
        if not (_replaced_before_use(tunnel) or backup or promoting or stopping_legacy):
            continue
        if shared and name not in (final, final + RETIRED_SUFFIX, final + STAGED_SUFFIX) and not backup:
            continue
        if staged and _age_seconds(tunnel) < STAGED_STALE_SECONDS:
            continue
        failure = _replace_failed.get(tunnel.id)
        if failure is not None and time.monotonic() - failure.attempted_at < STAGED_STALE_SECONDS:
            continue
        lock = _deploy_lock(int(pid))
        if not lock.acquire(blocking=False):
            continue
        try:
            tunnel.reload()  # read under the lock, not from the listing
            if stopping_legacy and _retire_stopped_legacy(client, tunnel, int(pid)):
                return
            if not (_replaced_before_use(tunnel) or backup or promoting):
                continue
            if not _settled(client, tunnel):
                # The staged tunnel can already hold every copy. Recover its
                # name even when the backup has no copy that needs to move.
                if backup or promoting:
                    _recover_tunnel_promotion(client, int(pid), key, final)
                continue
            current = _get(client, final)
            # An obsolete final tunnel and its staged replacement are one change.
            # The final tunnel owns the retry while it still has wanted copies,
            # unless it runs with no exit: it skips then (below), and this one drives it.
            if (
                staged
                and current is not None
                and _replaced_before_use(current)
                and _settled(client, current)
                and (current.status != "running" or _read_exit(current) is not None)
            ):
                continue
            ready = tunnel.status == "running" and _read_exit(tunnel) is not None
            if tunnel.status == "running" and not ready and not (backup or staged or promoting):
                continue
            retry_id = tunnel.id
            if not shared:
                if not (ready and _must_start(client, tunnel)):
                    continue
                # A shared tunnel that can replace itself owns the retry. If it
                # has only held copies, the waiting legacy copy drives the same retry.
                destination = _get(client, _legacy_destination_name(tunnel, int(pid)))
                if _is_tunnel(destination, int(pid)) and _replaced_before_use(destination):
                    if _settled(client, destination) and (
                        destination.status != "running" or _read_exit(destination) is not None
                    ):
                        continue
                    retry_id = destination.id
                    _replace_waiting[tunnel.id] = retry_id
                    failure = _replace_failed.get(retry_id)
                    if failure is not None and time.monotonic() - failure.attempted_at < STAGED_STALE_SECONDS:
                        continue
            try:
                deadline = time.monotonic() + REPLACE_PULL_SECONDS
                if shared:
                    _replace_restarting(client, tunnel, deadline=deadline)
                elif not _migrate_proxy(client, int(pid), [tunnel], deadline=deadline):
                    raise ProxyTunnelError(t("err.proxy_tunnel.copy_could_not_move_into"))
                _replace_failed.pop(retry_id, None)
                _replace_failed.pop(tunnel.id, None)
                _replace_waiting.pop(tunnel.id, None)
            except orchestrator.DeployTargetChanged:
                _replace_failed[retry_id] = _replace_failed[tunnel.id] = _ReplacementFailure(
                    time.monotonic(), tunnel.id, RECOVERY_SKIPPED
                )
                logger.warning("%s Tunnel: %s", RECOVERY_SKIPPED, tunnel.name)
            except Exception as exc:  # noqa: BLE001 - it stays as it is, and no earner starts in it
                reason = redact(str(exc)).strip()[:300] or type(exc).__name__
                _replace_failed[retry_id] = _replace_failed[tunnel.id] = _ReplacementFailure(
                    time.monotonic(), tunnel.id, reason
                )
                logger.warning("Could not replace %s, %s: %s", tunnel.name, _why_replaced(tunnel), reason)
            return
        except NotFound:
            pass
        except Exception as exc:  # noqa: BLE001 - the next beat looks again
            logger.warning("Could not look at %s, %s: %s", tunnel.name, _why_replaced(tunnel), redact(str(exc)))
        finally:
            lock.release()


def _must_start(client: Any, tunnel: Any) -> bool:
    """Whether a copy in ``tunnel``, which is ready, is one the heartbeat would start or restart. Raises OSError."""
    stopped = held()
    return any(
        str(m.name) not in stopped and earner_action(m, tunnel, True) in ("start", "restart")
        for m in _members(client, tunnel)
    )


def _legacy_destination_name(tunnel: Any, proxy_id: int) -> str:
    slug = _labels(tunnel).get(LABEL_SERVICE, "")
    return shared_tunnel_name(proxy_id, slug if _routed_here(slug, proxy_id) else None)


def _settled(client: Any, tunnel: Any, *, require_wanted: bool = True) -> bool:
    """Whether every copy is settled and, when required, at least one wants to run."""
    members = _members(client, tunnel)
    if (require_wanted and not members) or _moving(client, tunnel):
        return False
    try:
        stopped = held()
        # The old earner a committed redeploy left aside stays behind (_move_members).
        members = [m for m in members if not _committed_leftover(client, m)]
        if any(
            str(m.name).endswith((STAGED_SUFFIX, MOVING_SUFFIX, orchestrator.REPLACED_SUFFIX)) or _recorded_failed(m)
            for m in members
        ):
            return False
    except OSError:
        return False
    return not require_wanted or any(str(m.name) not in stopped for m in members)


def _start_down_tunnel(tunnel: Any, proxy_id: str, name: str, *, move_clone_id: str | None = None) -> None:
    """Start a tunnel that is down while the copy ``name`` in it should run, for the heartbeat; never waited for.

    Under the proxy's lock, as every tunnel and earner start: a lock someone
    holds means the next beat. The stop marker is read again under that lock,
    since a stop takes it to record itself: a stop that landed after the
    caller read the marker is never undone here. Nothing starts its copies
    here; the heartbeat does once the run says it is ready."""
    lock = _deploy_lock(int(proxy_id)) if str(proxy_id).isdigit() else None
    if lock is None or not lock.acquire(blocking=False):
        return
    handed = False
    try:
        try:
            if name in held():
                return
        except OSError as exc:
            logger.warning("Could not read which copies are stopped (%s); not starting %s", exc, tunnel.name)
            return
        tunnel.reload()
        if _replaced_before_use(tunnel):
            return
        final = shared_tunnel_name(int(proxy_id), _own_key(tunnel))
        if move_clone_id is None and str(tunnel.name) == _replacement_backup_name(final, tunnel):
            return  # _replace_restarting_tunnels resumes the move of its copies.
        client = orchestrator._get_client()
        clone = None
        if move_clone_id is not None:
            clone = _get(client, name)
            # A recorded move can own a staged destination. It needs a ready
            # run before the move can settle and the staged tunnel can promote.
            if (
                not _is_shared(tunnel, int(proxy_id))
                or getattr(clone, "id", None) != move_clone_id
                or _tunnel_id_of(clone) != tunnel.id
            ):
                return
        restart_inner = (
            clone is not None
            and tunnel.status == "running"
            and is_isolated(tunnel)
            and not _gate_running(client, tunnel)
        )
        # Tripped: only its owner's Start brings it back.
        if (tunnel.status != "exited" and not restart_inner) or tripped(client, tunnel):
            return

        # In the background, holding the lock until done: an isolated tunnel's
        # gate is waited for (_gate_up, up to READY_TIMEOUT), which would hold
        # the heartbeat's status pass past its interval.
        def work() -> None:
            started = False
            try:
                if restart_inner:
                    clone.reload()
                    if clone.status in _LIVE:
                        clone.stop(timeout=orchestrator._get_stop_timeout(_labels(clone).get(LABEL_SERVICE, "")))
                    tunnel.stop(timeout=SIDECAR_STOP_SECONDS)
                    tunnel.reload()
                    if tunnel.status != "exited" or tripped(client, tunnel):
                        return
                refresh_proxy_ip(tunnel)
                _gate_up(client, tunnel, keep_trip=True)
                tunnel.start()
                started = True
                logger.info("Started %s, which was down while a copy in it should run", tunnel.name)
            except Exception as exc:  # noqa: BLE001 - the next beat tries again
                logger.warning("Could not start %s: %s", tunnel.name, redact(str(exc)))
                # The gate made for it holds a proxy session or a tailnet device:
                # down again unless the inner runs after all (a start that timed out).
                with contextlib.suppress(Exception):
                    tunnel.reload()
                    if tunnel.status not in _LIVE:
                        _stop_gate(client, tunnel)
            finally:
                lock.release()
            if started:
                # Its bridge address is new: give it its exception to an exit node or
                # proxy on one of the owner's lines now, as _wait_ready does for a deploy.
                lan_fence.tunnel_started()

        # The work releases the lock; a thread that did not start never ran it.
        _in_background(work)
        handed = True
    except Exception as exc:  # noqa: BLE001 - the next beat tries again
        logger.warning("Could not start %s: %s", tunnel.name, redact(str(exc)))
    finally:
        if not handed:
            lock.release()


def test(proxy: dict[str, Any], own_ip: str | None) -> dict[str, Any]:
    """Start a throwaway sidecar, read the exit IP it gets, and remove it on every path."""
    client = orchestrator._get_client()
    name = f"{TUNNEL_PREFIX}test-{uuid.uuid4().hex[:10]}"
    began = time.monotonic()
    sidecar, exit_info = start_sidecar(client, name, TEST_SLUG, None, proxy, own_ip)
    try:
        return {**exit_info, "ms": int((time.monotonic() - began) * 1000)}
    finally:
        _remove_quietly(sidecar, SIDECAR_STOP_SECONDS)
