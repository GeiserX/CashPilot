"""Docker container orchestrator for CashPilot.

Runs inside the CashPilot Worker, which has the Docker socket mounted.
Manages container lifecycle (deploy, stop, restart, remove) and status
inspection for cashpilot-managed containers via the Docker SDK.
"""

from __future__ import annotations

import collections
import contextlib
import functools
import hashlib
import inspect
import ipaddress
import logging
import os
import re
import secrets
import shlex
import threading
import time
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor, as_completed
from datetime import UTC, datetime
from types import SimpleNamespace
from typing import Any

import docker
import requests
from docker.errors import APIError, DockerException, ImageNotFound, NotFound
from docker.utils import convert_volume_binds

# docker-py's run() and create() refuse stop_timeout although the Engine API and
# the low-level create_container() accept it, so a container could only ever
# carry Docker's default of 10 seconds. That default governs every stop that
# does not pass its own timeout: a plain `docker stop`, Docker Desktop quitting,
# a host shutting down. Registering the key lets run() forward it.
if "stop_timeout" not in docker.models.containers.RUN_CREATE_KWARGS:
    docker.models.containers.RUN_CREATE_KWARGS.append("stop_timeout")

try:
    from app.catalog import (
        copy_volume_name,
        critical_volume_targets,
        get_service,
        get_services,
        identity_digest,
        identity_keys,
        volume_per_copy,
    )
except ImportError:
    # Defensive fallback if the catalog module isn't importable in some context.
    # (The worker image does ship catalog.py + services/, so this normally no-ops.)
    get_service = None  # type: ignore[assignment]
    get_services = None  # type: ignore[assignment]
    critical_volume_targets = None  # type: ignore[assignment]
    identity_digest = None  # type: ignore[assignment]
    identity_keys = None  # type: ignore[assignment]
    copy_volume_name = None  # type: ignore[assignment]
    volume_per_copy = None  # type: ignore[assignment]

logger = logging.getLogger(__name__)

from app import custom_services, gpu, layers, route_gate, secret_env, socket_policy, version  # noqa: E402
from app.constants import (  # noqa: E402
    CASHPILOT_DEPLOYED,
    CONTAINER_PREFIX,
    DEPLOY_DEADLINE_SECONDS,
    LABEL_CATEGORY,
    LABEL_DEPLOYED_BY,
    LABEL_INSTANCE,
    LABEL_MANAGED,
    LABEL_PROXY,
    LABEL_RESTORE,
    LABEL_ROLE,
    LABEL_SERVICE,
    LABEL_STATE_CREATED,
    LABEL_VERSION,
    ROLE_TUNNEL,
    START_SETTLE_SECONDS,
    TUNNEL_PREFIX,
    drift_warnings_enabled,
)
from app.i18n import Reason, say, t, wire  # noqa: E402

# Cached Docker availability (checked once at startup, refreshed on demand)
_docker_available: bool | None = None
# When the current Docker outage began (time.monotonic()), None while Docker
# answers. /api/health reads it to tell a blip from a worker gone blind.
_docker_unreachable_since: float | None = None
# Set from a failed container listing until a listing works again. A daemon
# that answers /_ping but cannot list containers (containerd wedged) would
# otherwise have its outage cleared by the next ping, once a minute. The value
# is the listing that failed: "managed" (the fence's labeled list) or "status"
# (get_status and get_status_light, which also list and read every external
# candidate). Only a listing of the same scope or wider ends it.
_docker_listing_failed: str | None = None

# In-memory status cache — populated by health check, served instantly to UI
_status_cache: list[dict[str, Any]] = []
_status_cache_time: float = 0.0
# Whether the last get_status listed every container it reports on (status_listed).
_status_listed = False


def _mark_docker_unavailable(reason: str, exc: BaseException) -> None:
    """Flip the availability memo to False, saying so LOUDLY on the transition.

    Docker going away mid-life used to be a logger.debug — invisible at the
    default INFO level — so a worker silently degraded to monitor-only, every
    deploy 503'd, and `docker logs` contained no reason at all. The transition
    is the loud moment; a persisting outage stays quiet (the caller's per-call
    debug covers it) so a dead daemon does not warn once per probe forever.
    Only True -> False warns: None -> False is startup discovering a
    monitor-only worker, which lifespan already announces.

    The outage clock starts at the first failure, at startup too, and only a
    successful call stops it, so a repeated failure does not move it.
    """
    global _docker_available, _docker_unreachable_since
    # Warn once per outage: a ping that works between two failed listings
    # flips the memo back to True, and must not repeat the warning each minute.
    if _docker_available is True and _docker_unreachable_since is None:
        logger.warning(
            "Docker became unreachable (%s): %s — degrading to monitor-only until it returns",
            reason,
            exc,
        )
    if _docker_unreachable_since is None:
        _docker_unreachable_since = time.monotonic()
    _docker_available = False


def _mark_listing_failed(exc: BaseException, scope: str = "status") -> None:
    """A container listing failed: an outage that only a working listing of that scope ends."""
    global _docker_listing_failed
    _mark_docker_unavailable("container listing failed", exc)
    if _docker_listing_failed != "status":
        _docker_listing_failed = scope


def _mark_docker_listed(scope: str = "status") -> None:
    """A container listing worked: the outage is over, unless a wider listing still fails.

    The fence lists only the managed containers. Its success says nothing of
    the external listing or an image read in get_status, so it does not end
    an outage one of those recorded: the next heartbeat's get_status does.
    """
    global _docker_listing_failed, _docker_unreachable_since
    if scope == "managed" and _docker_listing_failed == "status":
        return
    if _docker_listing_failed:
        logger.warning("Docker lists containers again — container management restored")
    _docker_listing_failed = None
    _docker_unreachable_since = None


def _docker_read_failed(exc: BaseException) -> bool:
    """Whether a per-container read failed because Docker did not answer: a timeout or a dropped connection.

    That is the daemon, not the container, so the listing counts as failed.
    An answer with an error (an APIError, NotFound included) is about that
    one container: get_status skips it and marks its list partial
    (status_listed), so the UI records no copy as down from it. Counting
    such an answer as an outage made one container with broken image
    metadata, even one that is not CashPilot's, a worker-wide outage that
    never ended.
    """
    return isinstance(exc, requests.exceptions.RequestException) and not isinstance(exc, requests.exceptions.HTTPError)


def _container_gone(exc: BaseException) -> bool:
    """Whether a per-container read failed because the container itself is gone.

    Only that leaves a status list whole when the container is skipped.
    ImageNotFound is a NotFound too, but it says the IMAGE lookup failed
    (Container.image calls images.get): the container is still there and may
    be a copy, so skipping it makes the list partial.
    """
    return isinstance(exc, NotFound) and not isinstance(exc, ImageNotFound)


def _mark_docker_available() -> None:
    """Flip the availability memo to True, announcing a recovery.

    A working ping ends a ping outage. It does not end a listing outage
    (_mark_listing_failed): there the daemon answers the ping and still cannot
    list a container, and only a working listing ends it (_mark_docker_listed).
    """
    global _docker_available, _docker_unreachable_since
    if not _docker_listing_failed:
        if _docker_available is False:
            logger.warning("Docker is reachable again — container management restored")
        _docker_unreachable_since = None
    _docker_available = True


def docker_unreachable_for() -> float | None:
    """Seconds Docker has failed every call without a break, or None while it answers.

    Memory only, never a call to Docker, so /api/health can ask it while the
    socket hangs. The heartbeat (every minute) and the fence check (every five)
    call Docker for real, which keeps the answer current.
    """
    since = _docker_unreachable_since
    return None if since is None else time.monotonic() - since


def docker_available() -> bool:
    """Check whether the Docker socket is accessible.

    Only the positive result is memoized. A negative/unknown result is
    re-probed on every call so a transient daemon blip self-heals. The memo is
    invalidated by any code path that catches a live Docker failure (see
    _mark_docker_unavailable), so a daemon that dies AFTER a successful probe
    is re-discovered rather than reported available forever.
    """
    if _docker_available:
        return True
    client = None
    try:
        client = docker.from_env()
        client.ping()
        _mark_docker_available()
    except Exception as exc:
        logger.debug("Docker ping failed: %s", exc)
        _mark_docker_unavailable("ping failed", exc)
    finally:
        # A ping that RAISED used to leak the half-built client and its pool.
        if client is not None:
            with contextlib.suppress(Exception):
                client.close()
    return bool(_docker_available)


def _get_client() -> docker.DockerClient:
    """Return a Docker client, raising a clear error if the socket is missing."""
    try:
        client = docker.from_env()
        client.ping()
        _mark_docker_available()
        return client
    except DockerException as exc:
        _mark_docker_unavailable("client connect failed", exc)
        raise RuntimeError(_docker_unreachable_text()) from exc


def _docker_unreachable_text() -> str:
    """What to do when Docker cannot be reached: fixed text, nothing of Docker's own answer."""
    if proxied():
        return (
            "The Docker socket proxy is not answering. Check that the "
            f"{PROXY_SERVICE} container is running (docker compose ps) and "
            f"read its log (docker logs {PROXY_SERVICE}). If the log says the "
            "upstream Docker socket is unreachable, Docker replaced its socket "
            f"(a Docker update does this): docker restart {PROXY_SERVICE}."
        )
    return (
        "Docker socket not available. Mount /var/run/docker.sock to "
        "enable container management. If it is mounted, Docker may have "
        "replaced it (a Docker update does this): restart this worker."
    )


# ---------------------------------------------------------------------------
# Docker socket proxy
#
# The shipped compose files give the worker no Docker socket. A pinned
# sockguard container holds it and serves a filtered copy as a unix socket in
# the named volume below; DOCKER_HOST points every docker.from_env() at it.
# The proxy reads request bodies, so it refuses a privileged container, a bind
# of / or of the socket, an added capability outside the catalog's, and exec
# of anything but the catalog's readers. The policy comes with the compose
# file: inline, or in cashpilot-socket-policy.yaml next to it.
# ---------------------------------------------------------------------------

#: Where the proxy's socket is mounted, in the worker and in the update helper.
PROXY_SOCKET_DIR = "/run/cashpilot-docker"
#: The named volume that carries it. Fixed name (`name:` in compose), so the
#: update helper can mount it whatever the compose project is called. It
#: carries the proxy's owner label, so the helper may mount it; the name moved
#: from cashpilot-docker-api because Compose never relabels a volume.
PROXY_VOLUME = "cashpilot-docker-api-owned"
#: Every name the socket volume has had. A worker on this image whose compose
#: file is older still uses the first one, so neither may go to a container.
PROXY_VOLUMES = (PROXY_VOLUME, "cashpilot-docker-api")
#: The proxy's compose service and container name.
PROXY_SERVICE = "cashpilot-socket-proxy"
#: Host paths the proxy lets the worker bind, as the compose file passes them.
COMPOSE_DIR_ENV = "CASHPILOT_COMPOSE_DIR"
BIND_MOUNTS_ENV = "CASHPILOT_PROXY_BIND_MOUNTS"


def proxied() -> bool:
    """True when the worker reaches Docker through the socket proxy."""
    return os.getenv("DOCKER_HOST", "").strip().startswith(f"unix://{PROXY_SOCKET_DIR}/")


#: The host's raw Docker socket, as the compose files and templates mount it.
RAW_SOCKET = "/var/run/docker.sock"


def raw_socket_mounted() -> bool:
    """True when the host's raw Docker socket is in this container."""
    import stat

    try:
        return stat.S_ISSOCK(os.stat(RAW_SOCKET).st_mode)
    except OSError:
        return False


def raw_socket_usable() -> bool:
    """True when the raw socket is in this container and this process may open it.

    A Unix socket answers connect() to whoever may write to its file, so the
    file's owner, group and mode decide. A Home Assistant add-on always has the
    host's socket (root, the docker group, 0660) at this path, while the worker
    runs as a user outside that group and reaches Docker through the proxy.
    Only the write bit is tested: a socket the user may write but not read
    still connects (unix(7)), so asking for read too would call it unusable.
    """
    return raw_socket_mounted() and os.access(RAW_SOCKET, os.W_OK)


def docker_access() -> str:
    """How the worker reaches Docker, for the status page and the heartbeat.

    "proxy" or "socket"; "proxy_and_socket" when DOCKER_HOST points at the proxy
    but the worker's user can still open the raw socket. The worker does not use
    that socket, but anything running as its user could, so the proxy protects
    nothing yet. A raw socket the worker's user cannot open is reported as
    "proxy", and the status page adds a note. That is the case on an Unraid
    worker edited for the proxy that kept its Docker Socket path (the entrypoint
    gives the worker's user no group for it) and on the Home Assistant add-on.
    """
    if not proxied():
        return "socket"
    return "proxy_and_socket" if raw_socket_usable() else "proxy"


_policy_digest: str | None = None


def proxy_policy_current() -> bool | None:
    """Whether the proxy's policy is the one this worker image was built for.

    The policy sits with the operator's compose file (inline, or in the policy
    file next to it), which an image update never rewrites, while the catalog
    in the image can need new exec readers, capabilities or Docker calls. The
    compose file gives the worker the policy's fingerprint
    (CASHPILOT_PROXY_POLICY); a different one means the proxy runs an older
    (or newer) policy than the image expects. None when not proxied.
    """
    global _policy_digest
    if not proxied():
        return None
    if _policy_digest is None:
        _policy_digest = socket_policy.digest()
    return os.getenv("CASHPILOT_PROXY_POLICY", "").strip() == _policy_digest


#: Compose does not recreate a container when only its config's content
#: changes, so the proxy is named: a plain `up -d` can leave it on the old policy.
PROXY_RECREATE = f"docker compose up -d --force-recreate {PROXY_SERVICE} cashpilot-worker"


#: Where the Unraid template keeps the proxy's policy file. The template's
#: Policy field must stay at this default (unraid/cashpilot-socket-proxy.xml
#: says so): every command here, in the overview and in the guide names it.
UNRAID_POLICY_DIR = "/mnt/user/appdata/cashpilot-socket-proxy"


def unraid_policy_command(tag: str) -> str:
    """The Unraid template's policy command: the worker image ``tag`` writes sockguard.yaml.new.

    It discards any previous candidate and publishes a new one only after the
    container writes a nonempty policy. The operator reviews it before promotion.
    --pull always, or a stale local copy of the tag writes an old policy.
    """
    live = f"{UNRAID_POLICY_DIR}/sockguard.yaml"
    candidate = f"'{live}.new'"
    return (
        f"(rm -f {candidate} && tmp=$(mktemp '{live}.tmp.XXXXXX') && "
        "trap 'rm -f \"$tmp\"' EXIT && "
        f"docker run --rm --pull always --network none --entrypoint python drumsergio/cashpilot-worker:{tag} "
        '-c "import sys; from app.socket_policy import policy, digest; sys.stdout.write(policy()); '
        "print('Proxy policy fingerprint:', digest(), file=sys.stderr)\" "
        f'> "$tmp" && [ -s "$tmp" ] && mv -f "$tmp" {candidate})'
    )


_compose_managed: bool | None = None


def _worker_compose_managed() -> bool:
    """Whether this worker was started by Docker Compose, read from its own labels.

    The same label owner_migrate reads. An Unraid template starts the worker
    with docker run, so it has none. Read once: a container's labels never
    change. When Docker cannot be asked, assume Compose, the shipped install.
    """
    global _compose_managed
    if _compose_managed is None:
        try:
            me = _self_container(_get_client())
        except Exception:  # noqa: BLE001 - unknown: keep the compose steps, do not cache
            return True
        if me is None:
            return True
        _compose_managed = bool(_compose_project(me)["project"])
    return _compose_managed


#: Where the stale-policy fix writes the new policy file, next to the live one.
_NEW_POLICY_FILE = "cashpilot-socket-policy.new.yaml"


def proxy_policy_fix() -> dict[str, str] | None:
    """How to bring the proxy's policy up to this image's, or None when it is.

    The worker never rewrites the policy itself: it is what the policy
    restricts (app/socket_policy.py). It names this release and the steps for
    how this worker was installed: a compose file, or the Unraid templates.
    """
    if proxy_policy_current() is not False:
        return None
    current = version.current()
    # Only a plain X.Y.Z is a published tag and image; dev, latest or a custom
    # build string links main and the latest image instead.
    release = re.fullmatch(r"\d+\.\d+\.\d+", current) is not None
    tag = current if release else "latest"
    ref = f"v{current}" if release else "main"
    if not _worker_compose_managed():
        live = f"{UNRAID_POLICY_DIR}/sockguard.yaml"
        return {
            "kind": "unraid",
            "release": version.display(),
            "command": unraid_policy_command(tag),
            # Older dashboards copy command and recreate together. Keep the move out of that block.
            "recreate": f"diff '{live}' '{live}.new'",
            "promote": (
                f"[ -f '{live}.new' ] && [ -s '{live}.new' ] && mv -f '{live}.new' '{live}'"
                f" && docker restart {PROXY_SERVICE}"
            ),
            "url": f"https://github.com/GeiserX/CashPilot/blob/{ref}/docs/app-stores.md#unraid-community-applications",
        }
    image = f"drumsergio/cashpilot-worker:{tag}"
    return {
        "kind": "compose",
        "release": version.display(),
        # Two filters, one line: the compose file's fingerprints (and an older
        # file's inline policy), then the policy file a newer compose file
        # reads (socket_policy.POLICY_FILE). Neither touches the live files.
        "command": (
            f"docker run --rm -i --network none {image} "
            "python -m app.socket_policy < docker-compose.yml > docker-compose.new.yml && "
            f"docker run --rm --network none {image} "
            f"python -m app.socket_policy --policy-file > {_NEW_POLICY_FILE}"
        ),
        "url": f"https://github.com/GeiserX/CashPilot/blob/{ref}/docker-compose.worker.yml",
        "recreate": PROXY_RECREATE,
    }


def proxy_policy_fix_text(fix: dict[str, str]) -> str:
    """The fix as one sentence for the log and the status page."""
    if fix.get("kind") == "unraid":
        return (
            f"its policy is not the one this worker image ({fix['release']}) expects, so some calls may be "
            f"refused. These steps use the proxy's default Policy folder, {UNRAID_POLICY_DIR}. "
            f"From the Unraid terminal, run `{fix['command']}`. If generation fails, stop. "
            f"Review the output of `{fix['recreate']}` before running `{fix['promote']}` separately. "
            "After promotion succeeds, put the fingerprint from the first command in the worker's Proxy policy "
            f"fingerprint field and apply to restart the worker. Steps: {fix['url']}"
        )
    return (
        f"its policy is not the one this worker image ({fix['release']}) expects, so some calls may be "
        "refused. An image update never changes the policy: it lives with your compose file, inline or in "
        f"{socket_policy.POLICY_FILE} next to it. Update it with `{fix['command']}`, check the diffs, use "
        f"docker-compose.new.yml in place of your compose file and, if your compose file reads "
        f"{socket_policy.POLICY_FILE}, {_NEW_POLICY_FILE} in place of that file, then run "
        f"`{PROXY_RECREATE}` (with your -f if you use one). "
        f"For a manual update, copy the CASHPILOT_PROXY_POLICY lines from {fix['url']} and download "
        f"{socket_policy.POLICY_FILE} from the same release next to your compose file. If the policy is "
        "inline, replace the entire `content:` block under `configs.cashpilot_socket_policy` with "
        f"`file: ./{socket_policy.POLICY_FILE}`. Then run the same recreate command."
    )


def proxy_refusal(exc: BaseException) -> str | None:
    """The proxy's reason for refusing a call, as a sentence, or None.

    sockguard answers a refused call with 403 and a JSON body whose ``reason``
    names the rule. docker-py keeps only the body's ``message`` (the generic
    "request denied by sockguard policy") as the explanation, so the reason is
    read from the response. Anything that is not the proxy's 403, Docker's own
    errors included, returns None and keeps its existing handling.
    """
    if getattr(exc, "status_code", None) != 403:
        return None
    response = getattr(exc, "response", None)
    try:
        body = response.json() if response is not None else None
    except Exception:  # noqa: BLE001 - not JSON: not the proxy
        return None
    if not isinstance(body, dict):
        return None
    message = " ".join(str(body.get("message") or "").split())
    if "sockguard" not in message and "policy denied" not in message:
        return None
    reason = " ".join(str(body.get("reason") or message).split())[:300]
    text = t("worker.socket_proxy_refused", reason=reason)
    if "bind" in reason.lower() or "mount" in reason.lower():
        text += " " + t("worker.socket_proxy_bind_hint", env=BIND_MOUNTS_ENV)
    return text


def _container_name(slug: str, instance: int = 1) -> str:
    base = f"{CONTAINER_PREFIX}{slug}"
    return base if instance <= 1 else f"{base}-{instance}"


def deploy_target(client: Any, name: str) -> Any | None:
    """Read the exact Docker name a deploy would replace, even if stopped."""
    try:
        return client.containers.get(name)
    except NotFound:
        return None
    except DockerException as exc:
        raise ContainerRuntimeError(t("err.orchestrator.could_not_look_up_deploy"), 503) from exc


def require_deploy_target(expected: str | None, container: Any | None) -> None:
    """Compare IDs while the caller holds the deploy lock."""
    if expected is not None:
        actual = "none" if container is None else container.id
        if actual != expected:
            raise DeployTargetChanged(actual)


def _instance_of(container: Any) -> int:
    """Which copy of its service a container is; 1 when unlabelled."""
    try:
        return max(1, int((container.labels or {}).get(LABEL_INSTANCE) or 1))
    except (TypeError, ValueError):
        return 1


def _stop_facts(container: Any) -> dict[str, Any]:
    """When a stopped container stopped, how, and whether Docker will start it again.

    Only for an exited or dead container, so a running fleet's heartbeat does
    not grow. The UI uses these to alert on a container that has stayed down:
    the timestamp says for how long, and a restart policy of "no" is why a
    clean exit stayed down for days instead of being restarted.
    """
    if getattr(container, "status", "") not in ("exited", "dead"):
        return {}
    attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
    state = attrs.get("State") if isinstance(attrs.get("State"), dict) else {}
    host = attrs.get("HostConfig") if isinstance(attrs.get("HostConfig"), dict) else {}
    policy = host.get("RestartPolicy") if isinstance(host.get("RestartPolicy"), dict) else None
    facts: dict[str, Any] = {}
    finished = state.get("FinishedAt")
    # Docker's zero time means "never finished", which is not a date.
    if isinstance(finished, str) and finished and not finished.startswith("0001-"):
        facts["finished_at"] = finished
    if isinstance(state.get("ExitCode"), int):
        facts["exit_code"] = state["ExitCode"]
    if policy is not None:
        # An empty name is Docker's "no".
        facts["restart_policy"] = str(policy.get("Name") or "no")
    return facts


# The fatal-pattern check reads up to 20 log records and searches their last
# 4 KB. Docker has no byte limit on a log read, so a record can be up to 16 KB
# and the read up to 320 KB. For a stopped or restarting copy, StartedAt is
# the lower bound when available. For a running copy, it is the upper bound,
# so the tail can include more than one prior run.
_FATAL_LOG_LINES = 20
_FATAL_LOG_CHARS = 4096


def match_fatal(logs: str, signals: Any) -> str | None:
    """``"account_disabled"`` when such a catalog health signal matches ``logs``, else None.

    pawns-cli prints "user is disabled" with no newline on every start, so the
    text is searched as a whole, never line by line. A bad entry is skipped.
    """
    if not logs or not isinstance(signals, list):
        return None
    tail = logs[-_FATAL_LOG_CHARS:]
    for item in signals:
        if not isinstance(item, dict) or item.get("state") != "account_disabled" or not item.get("pattern"):
            continue
        try:
            if re.search(str(item["pattern"]), tail, re.IGNORECASE):
                return "account_disabled"
        except re.error:
            continue
    return None


# A running copy younger than this has not yet shown the provider accepts it:
# a refused pawns-cli lives 0.4 to 1.8 s, and a heartbeat that lands in that
# window must not read as a recovery.
_FATAL_PROVEN_AFTER_S = 120


def _docker_epoch(value: Any) -> float | None:
    """Docker's StartedAt/FinishedAt (RFC 3339, UTC, nanoseconds) as a Unix time; None for its zero time."""
    if not isinstance(value, str) or len(value) < 19 or value.startswith("0001-"):
        return None
    try:
        whole = datetime.fromisoformat(value[:19]).replace(tzinfo=UTC).timestamp()
    except ValueError:
        return None
    frac = value[19:].split("Z")[0].split("+")[0]
    if frac.startswith(".") and frac[1:].isdigit():
        whole += float("0." + frac[1:7])
    return whole


def _fatal_entry(container: Any, slug: str) -> dict[str, Any]:
    """``{"fatal": "account_disabled", "fatal_at": <FinishedAt>}`` when the log tail shows a refusal.

    Only for a service whose catalog entry declares an account_disabled
    ``docker.health_signals`` entry, so a healthy fleet costs no log read.

    - Restarting, exited or dead: the tail since StartedAt, when available.
    - Running for under two minutes: the tail before this start, which can
      include more than one prior run. A crash loop is "running" for about a
      second per minute, and that second is not a recovery.
    - Running longer: nothing to say, no log read.

    ``fatal_at`` is when Docker says the last run ended. The UI compares it
    with the balance read. Never raises if the log cannot be read.
    """
    status = getattr(container, "status", "")
    if status not in ("running", "restarting", "exited", "dead") or not get_service:
        return {}
    signals = ((get_service(slug) or {}).get("docker") or {}).get("health_signals")
    if not isinstance(signals, list) or not any(
        isinstance(s, dict) and s.get("state") == "account_disabled" for s in signals
    ):
        return {}
    attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
    state = attrs.get("State") if isinstance(attrs.get("State"), dict) else {}
    started = _docker_epoch(state.get("StartedAt"))
    finished = state.get("FinishedAt")
    if _docker_epoch(finished) is None:
        # Never finished a run: nothing was refused yet.
        return {}
    window: dict[str, float] = {}
    if status == "running":
        if started is None or time.time() - started >= _FATAL_PROVEN_AFTER_S:
            return {}
        window["until"] = started
    elif started is not None:
        window["since"] = started
    try:
        raw = container.logs(tail=_FATAL_LOG_LINES, **window)
    except Exception as exc:  # noqa: BLE001 - an unreadable log is no finding
        logger.debug("Could not read the log of %s for its fatal patterns: %s", getattr(container, "name", "?"), exc)
        return {}
    text = raw.decode("utf-8", errors="replace") if isinstance(raw, bytes) else str(raw or "")
    kind = match_fatal(text, signals)
    return {"fatal": kind, "fatal_at": finished} if kind else {}


def _held_entries(container: Any) -> dict[str, Any]:
    """``held`` and ``held_reason`` for a container the fence guard keeps stopped (lan_fence.guard), else nothing.

    The guard's last pass, so the dashboard can say on the service itself why
    the node is down and what brings it back, not only on the Fleet page.
    ``held_reason`` is the reason's key and arguments beside its English, so
    the UI words it in its reader's language. Both come from one read of the
    guard, so a guard pass that lands in between cannot pair one pass's
    English with the next pass's key.
    """
    from app import lan_fence

    why = (lan_fence._state.get("guard") or {}).get(getattr(container, "name", None))
    if not why:
        return {}
    entry: dict[str, Any] = {"held": str(why)}
    if wired := wire(why):
        entry["held_reason"] = wired
    return entry


def _shape(container: Any) -> dict[str, Any]:
    """What a container was created with, on the settings that decide whether it works.

    The UI compares this with what a redeploy would build from the current
    catalog (app/drift.py), so a container made before a catalog fix is not left
    broken in silence. Bitping ran three months without NET_RAW, added to the
    catalog after its containers were made, with every probe failing.

    Names only, never values: env keys without their values, mount targets
    without their sources. The command is not here at all, since it carries
    credentials; the UI judges it from the deployment record instead.
    """
    attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
    config = attrs.get("Config") if isinstance(attrs.get("Config"), dict) else {}
    host = attrs.get("HostConfig") if isinstance(attrs.get("HostConfig"), dict) else {}
    devices = host.get("Devices") if isinstance(host.get("Devices"), list) else []
    mounts = attrs.get("Mounts") if isinstance(attrs.get("Mounts"), list) else []
    entrypoint = config.get("Entrypoint")
    env_keys = {str(item).split("=", 1)[0] for item in config.get("Env") or []}
    secrets_file = secret_env.is_shimmed(attrs)
    if secrets_file:
        # Its own entrypoint and the variables kept in its file, not the shim's.
        entrypoint, in_file = secret_env.logical_view(attrs)
        env_keys |= set(in_file)
    return {
        "image": str(config.get("Image") or ""),
        "cap_add": sorted({str(cap).upper().removeprefix("CAP_") for cap in host.get("CapAdd") or []}),
        "privileged": bool(host.get("Privileged")),
        "network_mode": str(host.get("NetworkMode") or ""),
        "devices": sorted(
            {str(d.get("PathInContainer") or "").rstrip("/") for d in devices if isinstance(d, dict)} - {""}
        ),
        "ports": sorted(str(key) for key in (host.get("PortBindings") or {})),
        "mounts": sorted({str(m.get("Destination") or "").rstrip("/") for m in mounts if isinstance(m, dict)} - {""}),
        "env_keys": sorted(env_keys),
        "entrypoint": [str(part) for part in entrypoint] if isinstance(entrypoint, list) else None,
        # Its credentials are in a file, not in Docker's config (app/secret_env.py).
        "secrets_file": secrets_file,
        # It keeps a credential in Docker's config that file mode would move:
        # the rule earner_secrets_report counts by, so Settings counts alike
        # (an optional secret left blank is no credential). A yes or no, never a value.
        "secrets_in_config": secret_env.in_config(attrs, get_service),
        "restart_policy": str((host.get("RestartPolicy") or {}).get("Name") or "no"),
        # The drivers of its GPU device requests (the GPU grant, app/gpu.py).
        "gpu": sorted(
            {str(r.get("Driver") or "") for r in host.get("DeviceRequests") or [] if isinstance(r, dict)} - {""}
        ),
    }


def _layer_entry(container: Any) -> dict[str, Any]:
    """The layers a container really got, for the UI's per-earner status (app/layers.py).

    ``runtime`` is the runtime Docker started it under (None when Docker does
    not say, an older daemon) and ``network`` its network mode, which is the
    network's name for a user-defined bridge such as cashpilot-isolated.
    Read from the container's own record, so no extra Docker call.
    """
    attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
    host = attrs.get("HostConfig") if isinstance(attrs.get("HostConfig"), dict) else {}
    return {"runtime": str(host.get("Runtime") or "") or None, "network": str(host.get("NetworkMode") or "") or None}


def _shape_entry(container: Any) -> dict[str, Any]:
    """``{"shape": ...}`` for a container CashPilot's worker made, else nothing.

    The cashpilot labels alone do not make a container CashPilot's: a compose
    file exported from CashPilot carries them too, and the user runs and edits
    that by hand. Only CashPilot's own deploys write the values in
    CASHPILOT_DEPLOYED. A hand-made
    container is never judged against the catalog, and neither is anything
    when CASHPILOT_DRIFT_WARNINGS is off.
    """
    labels = getattr(container, "labels", None) or {}
    if labels.get(LABEL_DEPLOYED_BY) not in CASHPILOT_DEPLOYED or not drift_warnings_enabled():
        return {}
    return {"shape": _shape(container)}


def is_proxied(container: Any) -> bool:
    """A proxied copy or its tunnel sidecar (app/proxy_tunnel.py).

    Neither is "copy N" of its service. A proxied copy carries no instance
    label, so without this check _instance_of() reads it as copy 1, and
    stopping or removing copy 1 could hit it instead.

    Judged by what the container is, not by its labels alone: a copy runs in
    another container's network namespace and a tunnel has a tunnel's name
    (is_tunnel_sidecar).
    A direct earner made before deploy_raw stripped those labels may carry
    them, and it must still count as the service's own container wherever
    that keeps it off this box's IP (the routed deploy's refusal beside a
    direct one, the LAN fence).
    """
    try:
        labels = container.labels
        if not isinstance(labels, dict):
            return False
        if is_tunnel_sidecar(container):
            return True
        return bool(labels.get(LABEL_PROXY)) and _network_mode(container).startswith("container:")
    except Exception:  # noqa: BLE001 - an unreadable container is handled by the caller's own guard
        return False


def service_instances(slug: str, client: Any = None) -> list[Any]:
    """Every managed container of ``slug`` on this worker, first copy first.

    Proxied copies and tunnels are not copies of the service; see is_proxied.
    ``client`` lets a caller list on its own client, with its own timeout.
    """
    client = client or _get_client()
    found = client.containers.list(all=True, filters={"label": [f"{LABEL_SERVICE}={slug}", f"{LABEL_MANAGED}=true"]})
    return sorted((c for c in found if not is_proxied(c)), key=_instance_of)


class ContainerNotFoundError(ValueError):
    """No managed container is this copy of the service (from _find_container).

    A ValueError, so every caller that catches one still does. The scale-down
    route tells it apart, so the UI can retire a copy only when the worker
    itself looked and found nothing.
    """


def _find_container(slug: str, instance: int = 1):
    """Find a MANAGED container by name, falling back to label-based lookup.

    The name match must verify the cashpilot.managed label, not just the
    prefix: the platform's own containers are named cashpilot-worker and
    cashpilot-ui, so slug "worker" name-matched the worker's OWN container
    and a writer-role command could force-remove it -- the worker deleting
    itself, unrecoverable remotely (CashPilot-o4uw). A name hit without the
    label is treated exactly like NotFound.
    """
    client = _get_client()
    name = _container_name(slug, instance)
    try:
        container = client.containers.get(name)
        if (
            (container.labels or {}).get(LABEL_MANAGED) == "true"
            and not is_proxied(container)
            and _instance_of(container) == instance
        ):
            return container
    except NotFound:
        pass
    # Fallback: find by label (handles renamed containers). Only the copy asked
    # for: with several copies running, "the first match" would stop or remove
    # whichever one Docker happened to list first.
    matches = client.containers.list(
        all=True,
        filters={
            "label": [
                f"{LABEL_SERVICE}={slug}",
                f"{LABEL_MANAGED}=true",
            ]
        },
    )
    for match in matches:
        if not is_proxied(match) and _instance_of(match) == instance:
            return match
    raise ContainerNotFoundError(
        t("err.orchestrator.container_not_found", slug=slug)
        if instance <= 1
        else t("err.orchestrator.instance_not_found", instance=instance, slug=slug)
    )


def _normalize_resources(resources: Any) -> dict[str, Any]:
    """Coerce a resources spec (Pydantic model, dict, or None) into a plain dict.

    Only non-None values are kept, so callers can splat the result into
    ``containers.run`` without clobbering Docker's own defaults.
    """
    if resources is None:
        return {}
    if hasattr(resources, "model_dump"):
        data = resources.model_dump()
    elif isinstance(resources, dict):
        data = dict(resources)
    else:
        return {}
    return {k: v for k, v in data.items() if v is not None}


# A hostile or runaway image must not be able to exhaust the host's PID namespace.
# Generous for a real earner (these run a single process tree); raise it with
# CASHPILOT_PIDS_LIMIT if a service legitimately needs more.
_PIDS_LIMIT_DEFAULT = 512


def _read_pids_limit() -> int:
    """Parse CASHPILOT_PIDS_LIMIT, falling back to the default on bad input.

    This is read at import time, so a bare int() would turn a typo like "512m"
    into a ValueError that stops the worker from starting at all — a container
    limit knob must never be able to take the whole worker down. A non-positive
    value is also rejected: Docker reads 0/-1 as "unlimited", which would
    silently disable the very limit this exists to enforce.
    """
    raw = os.getenv("CASHPILOT_PIDS_LIMIT")
    if not raw:
        return _PIDS_LIMIT_DEFAULT
    try:
        value = int(raw)
    except ValueError:
        logger.warning("Invalid CASHPILOT_PIDS_LIMIT=%r (not an integer); using %d", raw, _PIDS_LIMIT_DEFAULT)
        return _PIDS_LIMIT_DEFAULT
    if value <= 0:
        logger.warning("CASHPILOT_PIDS_LIMIT=%d would disable the PID limit; using %d", value, _PIDS_LIMIT_DEFAULT)
        return _PIDS_LIMIT_DEFAULT
    return value


_PIDS_LIMIT = _read_pids_limit()


def available_runtimes() -> set[str] | None:
    """Runtimes the local Docker daemon actually reports, or None if unaskable.

    The allowlist is derived from the daemon rather than hardcoded, because a
    runtime CashPilot has heard of but the host has not installed would fail at
    container-create time with a Docker error the user cannot act on. Asking the
    daemon means the only runtimes offered are ones that exist here.

    None, not an empty set, when the daemon cannot be asked: "no runtimes
    installed here" is a caller mistake (400), "daemon unreachable" is an
    outage (503), and collapsing them told the operator to fix the wrong
    thing. The probe uses its OWN short-timeout client — the shared client
    keeps the SDK's long default because deploys legitimately take minutes,
    but a validation probe hanging 60s per call could pile onto the executor.
    """
    client = None
    try:
        client = docker.from_env(timeout=5)
        info = client.info()
    except Exception as exc:
        logger.warning("Could not read Docker runtimes (daemon unreachable?): %s", exc)
        return None
    finally:
        if client is not None:
            with contextlib.suppress(Exception):
                client.close()
    runtimes = info.get("Runtimes")
    return set(runtimes) if isinstance(runtimes, dict) else set()


#: Seconds gpu_runtime_facts keeps its answer: the heartbeat runs every minute,
#: and a toolkit install needs a Docker restart, which this notices in time.
GPU_FACTS_TTL = 600.0
_gpu_facts: tuple[float, dict[str, Any]] | None = None


def gpu_runtime_facts() -> dict[str, Any]:
    """What Docker's /info says about passing in an NVIDIA GPU, cached for GPU_FACTS_TTL.

    ``nvidia_toolkit`` is True when /info lists an ``nvidia`` runtime or a CDI
    ``nvidia.com/gpu`` device, and None otherwise, never False: Docker can find
    the toolkit's hook on its PATH with no sign of it in /info.
    ``default_runtime`` is the runtime a container gets when none is named.
    Empty when the daemon cannot be asked.
    """
    global _gpu_facts
    now = time.monotonic()
    if _gpu_facts is not None and now - _gpu_facts[0] < GPU_FACTS_TTL:
        return dict(_gpu_facts[1])
    client = None
    try:
        client = docker.from_env(timeout=5)
        info = client.info()
    except Exception as exc:  # noqa: BLE001 - unknown is an answer here
        logger.debug("Could not read Docker's GPU facts: %s", exc)
        return {}
    finally:
        if client is not None:
            with contextlib.suppress(Exception):
                client.close()
    runtimes = info.get("Runtimes") if isinstance(info.get("Runtimes"), dict) else {}
    discovered = info.get("DiscoveredDevices") if isinstance(info.get("DiscoveredDevices"), list) else []
    cdi_nvidia = any(isinstance(d, dict) and str(d.get("ID") or "").startswith("nvidia.com/gpu") for d in discovered)
    facts = {
        "nvidia_toolkit": True if "nvidia" in runtimes or cdi_nvidia else None,
        "default_runtime": str(info.get("DefaultRuntime") or "") or None,
    }
    _gpu_facts = (now, facts)
    return dict(facts)


#: A user-defined bridge the operator created for the earners, so their host
#: firewall rules can name one interface (docs/home-network-security.md).
#: Empty means Docker's default bridge, as before.
_CONTAINER_NETWORK = os.getenv("CASHPILOT_CONTAINER_NETWORK", "").strip()


class ContainerNetworkError(RuntimeError):
    """CASHPILOT_CONTAINER_NETWORK names a network this worker cannot use."""


def container_network(network_mode: str | None) -> str | None:
    """The network a new container joins, or None for Docker's default bridge.

    Only a container that would otherwise land on the default bridge moves: host
    or none networking is the service's own choice. With CASHPILOT_CONTAINER_NETWORK
    set the worker never creates the network (or any firewall rule); a network
    that is missing, or is not a bridge, is refused here, BEFORE anything is
    removed, so a typo cannot take a running service down.
    """
    # "default" is Docker's other name for the default bridge, so it moves too.
    if (network_mode or "bridge") not in ("bridge", "default"):
        return None
    if not _CONTAINER_NETWORK:
        # No network of the operator's: CashPilot's own fenced bridge, unless
        # isolation is off or this is an upgraded install not switched yet
        # (app/lan_fence.py). Raises ContainerNetworkError when the fence
        # cannot be applied, which is also before anything is touched.
        from app import lan_fence

        return lan_fence.network_for_deploy()
    try:
        network = _get_client().networks.get(_CONTAINER_NETWORK)
    except NotFound:
        raise ContainerNetworkError(
            t(
                "err.orchestrator.cashpilot_container_network_no_network",
                container_network=repr(_CONTAINER_NETWORK),
                container_network2=_CONTAINER_NETWORK,
            )
        ) from None
    attrs = network.attrs or {}
    if (attrs.get("Name") or getattr(network, "name", "")) == "bridge" or (attrs.get("Options") or {}).get(
        "com.docker.network.bridge.default_bridge"
    ) == "true":
        raise ContainerNetworkError(t("err.orchestrator.cashpilot_container_network_names_docker"))
    driver = attrs.get("Driver")
    if driver != "bridge":
        raise ContainerNetworkError(
            t(
                "err.orchestrator.cashpilot_container_network_network_only",
                container_network=repr(_CONTAINER_NETWORK),
                driver=repr(driver),
            )
        )
    return _CONTAINER_NETWORK


#: Resolvers for containers on an isolated bridge (CashPilot's own or
#: CASHPILOT_CONTAINER_NETWORK). Docker's embedded
#: resolver forwards their lookups from inside that network, so a daemon whose
#: list starts with a LAN or tailnet resolver gets refused by the very rules
#: that isolate the bridge, and every lookup waits about 4 s before Docker
#: falls through to the next server. Empty keeps the daemon's own list.
_CONTAINER_DNS = os.getenv("CASHPILOT_CONTAINER_DNS", "1.1.1.1,9.9.9.9")


def container_dns(network: str | None) -> list[str] | None:
    """The resolvers a new container gets, or None for the daemon's own.

    Only a container joined to the operator's isolated bridge gets them; every
    other container, and the host, keep Docker's default. A setting that is not
    a list of IP addresses is refused here, before the running container is
    touched, for the same reason as container_network.
    """
    if not network:
        return None
    servers = [entry.strip() for entry in _CONTAINER_DNS.split(",") if entry.strip()]
    for server in servers:
        try:
            ipaddress.ip_address(server)
        except ValueError:
            raise ContainerNetworkError(
                t("err.orchestrator.cashpilot_container_dns_has_takes", server=repr(server))
            ) from None
    return servers or None


#: The runtime for containers on bridge networking when the deploy request
#: names none, e.g. a gVisor runtime registered in daemon.json. Empty means
#: Docker's default, as before. CashPilot never picks one for the operator.
_CONTAINER_RUNTIME = os.getenv("CASHPILOT_CONTAINER_RUNTIME", "").strip()
#: Per-service exceptions, "slug=runtime,slug=runtime": a service that needs
#: raw sockets gets a runtime registered with --net-raw, and "runc" runs one
#: under the runtime Docker ships with.
_CONTAINER_RUNTIME_OVERRIDES = os.getenv("CASHPILOT_CONTAINER_RUNTIME_OVERRIDES", "").strip()


class ContainerRuntimeError(RuntimeError):
    """The runtime settings name a runtime this worker cannot use.

    ``status_code`` is what the worker API answers: 409 for a setting the
    operator has to fix, 503 when the daemon cannot be asked at all.
    """

    def __init__(self, message: str, status_code: int = 409) -> None:
        super().__init__(message)
        self.status_code = status_code


class DeployTargetChanged(ContainerRuntimeError):
    def __init__(self, actual: str):
        super().__init__(
            "The container on this worker no longer matches the deploy request. "
            "Review the current container and use Redeploy to confirm a replacement.",
            409,
        )
        self.actual = actual


class WalletSeedRefused(ContainerRuntimeError):
    """The wallet step of a deploy said no (app/wallet_seed.py); nothing was touched.

    ``code`` names why for the UI (wallet_exists, wallet_missing, wallet_phrase, ...).
    """

    def __init__(self, message: str, code: str, status_code: int = 409) -> None:
        super().__init__(message, status_code)
        self.code = code


class RestoreUnfinishedError(ContainerRuntimeError):
    """Remove without data refused: a restore that did not finish left a half-written volume.

    The worker API answers it as ``restore_unfinished``, so the dashboard's
    Remove can offer to delete that data (an owner-only, audited critical delete).
    """


class RestoreClearedError(ContainerRuntimeError):
    """The delete of a half-written restore was refused: no restore that did not finish is on this box now.

    The worker API answers it as ``restore_cleared``. The owner agreed to delete
    a partial restore; data restored or deployed since then is not that.
    """


def _runtime_overrides() -> dict[str, str]:
    overrides: dict[str, str] = {}
    for entry in _CONTAINER_RUNTIME_OVERRIDES.split(","):
        if not entry.strip():
            continue
        slug, sep, runtime = entry.partition("=")
        if not sep or not slug.strip() or not runtime.strip():
            raise ContainerRuntimeError(
                t("err.orchestrator.cashpilot_container_runtime_overrides_has", entry=repr(entry.strip()))
            )
        overrides[slug.strip()] = runtime.strip()
    return overrides


def _proxy_allows_runtime(slug: str, runtime: str) -> str:
    """Refuse, before anything is touched, a runtime the socket proxy would refuse.

    The daemon may offer more runtimes (io.containerd.runc.v2, nvidia, crun,
    kata) than the proxy policy allows; a create the proxy refuses comes after
    the old container is gone, so it is caught here instead.
    """
    if proxied() and runtime not in socket_policy.ALLOWED_RUNTIMES:
        raise ContainerRuntimeError(
            t(
                "err.orchestrator.would_run_under_runtime_docker",
                slug=slug,
                runtime=repr(runtime),
                allowed_runtimes=", ".join(socket_policy.ALLOWED_RUNTIMES),
            )
        )
    return runtime


def runtime_pins() -> dict[str, Any]:
    """What CASHPILOT_CONTAINER_RUNTIME and its overrides pin, for the heartbeat (app/layers.py).

    The variables win over the UI's choice, so the UI shows a pinned earner
    locked. ``error`` carries a malformed overrides setting, which refuses
    every deploy until it is fixed.
    """
    try:
        overrides = _runtime_overrides()
    except ContainerRuntimeError as exc:
        return {"default": _CONTAINER_RUNTIME or None, "overrides": {}, "error": str(exc)}
    return {"default": _CONTAINER_RUNTIME or None, "overrides": overrides}


def _catalog_caps(slug: str) -> set[str]:
    if not get_service:
        return set()
    caps = ((get_service(slug) or {}).get("docker") or {}).get("cap_add") or []
    return {str(c).upper().removeprefix("CAP_") for c in caps}


def _check_choice(slug: str, choice: str | None, runtime: str, why: str, facts: list[dict[str, Any]] | None) -> None:
    """Refuse a runtime choice that a catalog requirement or an environment variable overrules."""
    if choice and layers.kind(runtime, facts) != choice:
        raise ContainerRuntimeError(
            f"{service_name(slug)} cannot run under {_CHOICE_NAMES.get(choice, choice)} here: {why} "
            f"The running container was not touched."
        )


_CHOICE_NAMES = {layers.RUNC: "the standard runtime (runc)", layers.GVISOR: "gVisor"}


def container_runtime(
    slug: str, network_mode: str | None, requested: str | None, choice: str | None = None
) -> str | None:
    """The runtime a new container runs under, or None for Docker's default.

    A runtime the service's catalog entry requires wins over everything.
    Mysterium's requires runc: a TUN device works under gVisor, but
    iptables-nft and kernel WireGuard do not. Next a runtime named in the
    deploy request (the advanced ``runtime`` field); the worker API has already
    checked it against the daemon. Next the environment: the service's
    override, or for bridge networking the worker's default. Last the owner's
    ``choice`` from the UI (app/layers.py), ``runc`` or ``gvisor``. A choice
    that the catalog or the environment overrules is refused with the reason,
    never silently swapped, so what the UI shows is what the earner got.

    Like container_network, a runtime that cannot be used is refused here,
    BEFORE the running container is stopped, so a typo in the compose file
    cannot take a service down.
    """
    facts = layers.daemon_runtimes(fresh=True) if choice else None
    if choice and choice not in layers.CHOICES:
        raise ContainerRuntimeError(
            t("err.layers.not_a_choice", choice=repr(choice), choices=", ".join(layers.CHOICES)), 400
        )
    if required := catalog_runtime(slug):
        # The service's own catalog entry names the one runtime it works under
        # (Mysterium: runc, since gVisor has no iptables-nft or kernel WireGuard).
        # Neither the request nor the operator's default can change it.
        _check_choice(slug, choice, required, f"its catalog entry requires the {required!r} runtime.", facts)
        return _proxy_allows_runtime(slug, required)
    if requested:
        # The advanced ``runtime`` field names the runtime outright; a choice that
        # disagrees with it is refused, never silently dropped.
        _check_choice(slug, choice, requested, f"the deploy names the {requested!r} runtime.", facts)
        return _proxy_allows_runtime(slug, requested)
    # The environment covers bridge networking only: host and none networking
    # keep Docker's default unless the owner chooses, since a sandbox gains
    # little on the host's own network stack.
    bridge = (network_mode or "bridge") in ("bridge", "default")
    overrides = _runtime_overrides() if bridge else {}
    if slug in overrides:
        runtime = overrides[slug]
        why = f"CASHPILOT_CONTAINER_RUNTIME_OVERRIDES on this worker sets {slug}={runtime}."
    elif bridge and _CONTAINER_RUNTIME:
        runtime = _CONTAINER_RUNTIME
        why = f"CASHPILOT_CONTAINER_RUNTIME on this worker is {runtime}."
    elif choice:
        allowed = socket_policy.ALLOWED_RUNTIMES if proxied() else None
        try:
            return layers.pick(
                choice,
                slug,
                facts,
                net_raw="NET_RAW" in _catalog_caps(slug),
                allowed=allowed,
                service=service_name(slug),
            )
        except layers.ChoiceRefused as exc:
            raise ContainerRuntimeError(t("err.layers.not_touched", reason=str(exc))) from None
    else:
        return None
    _check_choice(slug, choice, runtime, why + " Change or remove it to choose here.", facts)
    _proxy_allows_runtime(slug, runtime)
    available = available_runtimes()
    if available is None:
        raise ContainerRuntimeError(
            t("err.orchestrator.cannot_check_runtime_docker_daemon", runtime=repr(runtime)), status_code=503
        )
    if runtime not in available:
        raise ContainerRuntimeError(
            t(
                "err.orchestrator.runtime_settings_give_runtime_which",
                slug=slug,
                runtime=repr(runtime),
                available=sorted(available) or t("worker.none_reported"),
            )
        )
    return runtime


#: Held while deploy_raw replaces a fence-gated container (Mysterium). The
#: guard (lan_fence.guard) takes it for each pass, and while a deploy holds it
#: the guard only stops: it starts nothing and reads no identity. Otherwise a
#: pass could start the old node between its stop and its removal, or read the
#: old node's identity, match the record deploy_raw just wrote, and delete it,
#: so the new node would never be compared.
GATED_DEPLOY_LOCK = threading.Lock()


class PastDeadline(ContainerRuntimeError):
    """A deploy (or a pull bounded by a deadline) that was abandoned at its deadline (_past_deadline)."""


def _past_deadline(image: str) -> ContainerRuntimeError:
    return PastDeadline(t("err.orchestrator.deploy_past_deadline", image=image, minutes=DEPLOY_DEADLINE_SECONDS // 60))


def _refuse_past(deadline: float, image: str) -> None:
    """Abandon a deploy at its deadline, before its container is created."""
    if time.monotonic() >= deadline:
        raise _past_deadline(image)


#: The check's pull running for each image, with when it began, so the next check joins it (_pull_until).
_PULLS: dict[str, tuple[threading.Thread, dict[str, BaseException], float]] = {}
_PULLS_LOCK = threading.Lock()
#: A check's pull still running this long after it began is taken as stuck: the next check starts its own.
_PULL_JOIN_SECONDS = 3600


def _pull_until(client: Any, image: str, deadline: float, *, strict: bool = False) -> APIError | None:
    """Pull ``image``, waiting no later than ``deadline``; the registry's refusal, if it refused.

    docker-py's pull has no overall deadline, only one per read, so a slow pull
    could run for hours. It runs in its own thread: past the deadline the deploy
    is abandoned (_refuse_past) and the pull may finish on its own, which only
    leaves an image behind.

    ``strict`` (an image check) also takes an error Docker reports in the pull's
    stream after its progress lines. docker-py's own pull drains that stream
    without reading it, and then answers with the local tag, which a deploy
    falls back to but a check must not report as the newest build.
    """
    outcome: dict[str, BaseException] = {}

    def pull() -> None:
        try:
            if not strict:
                client.images.pull(image)
                return
            repository, tag = docker.utils.parse_repository_tag(image)
            for line in client.api.pull(repository, tag=tag or "latest", stream=True, decode=True):
                if isinstance(line, dict) and line.get("error"):
                    raise APIError(str(line.get("error")))
        except BaseException as exc:  # noqa: BLE001 - handed to the deploy below
            outcome["error"] = exc

    # One check's pull of an image at a time: a pull left past an earlier
    # deadline may still run (a stream Docker keeps open), and the next check
    # waits for that one rather than adding another thread beside it. One
    # running for an hour is stuck, and a new pull replaces it, so a stream
    # Docker never closes costs one thread an hour, not every later check.
    with _PULLS_LOCK:
        running = _PULLS.get(image) if strict else None
        if running is not None and running[0].is_alive() and time.monotonic() - running[2] < _PULL_JOIN_SECONDS:
            worker, outcome = running[0], running[1]
        else:
            worker = threading.Thread(target=pull, name=f"pull {image}", daemon=True)
            if strict:
                _PULLS[image] = (worker, outcome, time.monotonic())
            worker.start()
    worker.join(max(0.0, deadline - time.monotonic()))
    if worker.is_alive():
        raise _past_deadline(image)
    error = outcome.get("error")
    if error is None or isinstance(error, APIError):
        return error
    raise error


#: Slugs a restore (restore_state) is creating now, and how many deploy_raw
#: calls run per slug, both under _SLUG_WORK_LOCK. A deploy replaces the
#: container of its slug and keeps its volumes, so one that met a restore's
#: created container would start a node on a half-written volume. Each refuses
#: while the other runs; restore_state calls deploy_raw.__wrapped__, which
#: skips this. ``_removing`` counts remove_service calls per slug: a restore
#: and a deploy refuse while one runs, so the helper and volumes a removal read
#: and deletes are never those of a restore that started after its check, and
#: no deploy starts on a volume it is about to delete; a removal refuses while
#: a deploy, start, restart or export runs, so it never deletes the volume a
#: deploy found. ``_operating`` counts the start, restart and export calls per
#: slug (_holds_slug): a restore refuses while one runs, so none of them meets
#: the container a restore created.
#: Each registers before its own check and holds the slug to its last Docker
#: action.
_SLUG_WORK_LOCK = threading.Lock()
_restoring: set[str] = set()
_deploying: dict[str, int] = {}
_removing: dict[str, int] = {}
_operating: dict[str, int] = {}


def _release_slug(registry: dict[str, int], slug: str) -> None:
    with _SLUG_WORK_LOCK:
        registry[slug] -= 1
        if not registry[slug]:
            del registry[slug]


def _claim_slug(registry: dict[str, int], slug: str, action: str) -> None:
    """Count one more call in ``registry`` for ``slug``, or raise 409 while a restore or a removal of it runs."""
    with _SLUG_WORK_LOCK:
        if slug in _restoring:
            raise ContainerRuntimeError(
                t("err.orchestrator.restore_running_box_try_again", slug=slug, action=action), 409
            )
        if _removing.get(slug):
            raise ContainerRuntimeError(
                t("err.orchestrator.removal_running_box_try_again", slug=slug, action=action), 409
            )
        registry[slug] = registry.get(slug, 0) + 1


def _holds_slug(action: str) -> Any:
    """Start, restart and export hold their slug from their check to their last Docker action."""

    def decorate(fn: Any) -> Any:
        @functools.wraps(fn)
        def wrapper(slug: str, *args: Any, **kwargs: Any) -> Any:
            _claim_slug(_operating, slug, action)
            try:
                return fn(slug, *args, **kwargs)
            finally:
                _release_slug(_operating, slug)

        return wrapper

    return decorate


def _holds_gated_lock(fn: Any) -> Any:
    @functools.wraps(fn)
    def wrapper(*args: Any, **kwargs: Any) -> Any:
        slug = str(kwargs.get("slug", args[0] if args else ""))
        _claim_slug(_deploying, slug, "deploy")
        try:
            if kwargs.get("start", True):
                # A restore that did not finish left a half-written volume, which
                # this deploy would keep and start; _restoring is empty after a
                # worker restart, so only its record on disk tells. Checked once
                # this deploy holds the slug, so no restore ends half-way between.
                _refuse_mid_restore(slug, "deploy")
            if not fence_gated(slug):
                return fn(*args, **kwargs)
            with GATED_DEPLOY_LOCK:
                return fn(*args, **kwargs)
        finally:
            _release_slug(_deploying, slug)

    return wrapper


def _holds_route_lock(fn: Any) -> Any:
    """A direct deploy holds route_gate.deploying from its check to its container's start.

    An earner joined to a tunnel does not: the routed deploy that creates it
    already holds the lock, from another call.
    """
    params = inspect.signature(fn)

    @functools.wraps(fn)
    def wrapper(*args: Any, **kwargs: Any) -> Any:
        bound = params.bind_partial(*args, **kwargs).arguments
        if str(bound.get("network_mode") or "").startswith("container:"):
            return fn(*args, **kwargs)
        with route_gate.deploying(str(bound.get("slug", ""))):
            return fn(*args, **kwargs)

    return wrapper


_SERIAL_DEVICE_RE = re.compile(r"^/dev/tty(?:USB|ACM)[0-9]$")
_SERIAL_DEVICE_PERMS = frozenset({"r", "w"})


def serial_receiver_mismatch(env: dict[str, str] | None, devices: list[str] | None) -> str | None:
    """For a ``docker.serial_devices`` service: what is wrong when its mapping is not SERIAL_DEVICE.

    The service reads the receiver that ``SERIAL_DEVICE`` names, and the deploy
    maps that one device (main._build_deploy_devices). A request that maps
    another device, maps one while naming none, or names one while mapping
    none would deploy a service that cannot read its receiver. Returns None
    when they agree, else the mapped devices and the setting, for the refusal.
    """
    raw = str((env or {}).get("SERIAL_DEVICE") or "")
    chosen = raw.strip()
    mapped = [h for d in devices or [] if _SERIAL_DEVICE_RE.fullmatch(h := str(d).split(":")[0])]
    if raw == chosen and mapped == ([chosen] if chosen else []):
        return None
    return f"{', '.join(mapped) or '-'} (SERIAL_DEVICE={raw or '-'})"


def _validate_runtime_devices(
    devices: list[str],
    slug: str,
    gpu_devices: list[str] | None = None,
    instance: int = 1,
    env: dict[str, str] | None = None,
) -> None:
    """Defense-in-depth device ceiling in the orchestrator before containers.run.

    Allows `/dev/net/tun` when declared by the catalog entry, GPU render/KFD
    devices granted by app.gpu, and opt-in serial devices (`/dev/ttyUSB<n>`,
    `/dev/ttyACM<n>`) ONLY when the catalog entry sets `docker.serial_devices: true`.
    Always rejects path traversal, arbitrary host devices, and `mknod` perms. A
    serial device must keep its host path inside and spell out r/w permissions,
    and only the first copy may take one: two copies would split its stream.
    The serial device mapped must be the one ``SERIAL_DEVICE`` in ``env`` names.
    """
    svc = (get_service(slug) if get_service else None) or {}
    docker_conf = svc.get("docker") or {}
    allow_serial = bool(docker_conf.get("serial_devices") is True)
    allowed_fixed = {str(d).split(":")[0].rstrip("/") for d in (docker_conf.get("devices") or [])} & {"/dev/net/tun"}
    for g in gpu_devices or []:
        allowed_fixed.add(str(g).split(":")[0].rstrip("/"))

    blocked: list[str] = []
    serial_seen = False
    for entry in devices:
        raw = str(entry)
        if not raw or "\x00" in raw or any(ch.isspace() for ch in raw):
            blocked.append(raw or "<empty>")
            continue
        parts = raw.split(":")
        if len(parts) > 3:
            blocked.append(raw)
            continue
        host = parts[0]
        container = parts[1] if len(parts) >= 2 else None
        perms = parts[2] if len(parts) == 3 else None
        if ".." in host.split("/") or (container is not None and ".." in container.split("/")):
            blocked.append(host)
            continue
        if allow_serial and _SERIAL_DEVICE_RE.fullmatch(host):
            if instance > 1:
                raise ContainerRuntimeError(t("api.reads_machine_s_receiver_which", name=service_name(slug)), 400)
            if container != host:
                blocked.append(raw)
                continue
            if not perms or not set(perms) <= _SERIAL_DEVICE_PERMS:
                blocked.append(raw)
                continue
            if serial_seen:
                # One receiver per service: the deploy maps the one chosen.
                blocked.append(raw)
                continue
            serial_seen = True
            continue
        if host.rstrip("/") in allowed_fixed:
            if container is not None and container.rstrip("/") not in allowed_fixed:
                blocked.append(raw)
                continue
            continue
        blocked.append(host)
    if allow_serial and not blocked and (mismatch := serial_receiver_mismatch(env, devices)):
        blocked.append(mismatch)

    if blocked:
        raise ContainerRuntimeError(
            t("worker.blocked_devices", blocked_devices=", ".join(sorted(set(blocked)))),
            403,
        )


def resolve_earner_secrets(client: Any) -> str:
    """secret_env.resolve over this worker's managed containers; returns the mode.

    Never raises: the deploy calls it after the old earner is stopped. A list
    Docker refuses leaves the mode as it was, which is "env" until resolved.
    """
    if secret_env.decided():
        return secret_env.mode()
    try:
        containers = client.containers.list(all=True, filters={"label": f"{LABEL_MANAGED}=true"})
    except Exception as exc:  # noqa: BLE001 - see above
        logger.warning("Could not list the earners to choose where their credentials go: %s", exc)
        return secret_env.mode()
    return secret_env.resolve(containers, get_service)


def earner_secrets_report(client: Any) -> dict[str, Any]:
    """The mode, where it came from, and the earners that still keep a credential in Docker's config.

    ``in_config`` are the services whose own containers all run: a redeploy
    from the dashboard moves each one. ``in_config_stopped`` move the next time
    they are deployed, and so does a service with any stopped copy, because a
    redeploy rebuilds and starts every copy. ``in_config_copies`` (proxied
    copies) move when the copy is rebuilt from its proxy.
    """
    running: set[str] = set()
    stopped: set[str] = set()
    copies: set[str] = set()
    has_stopped: set[str] = set()
    for container in client.containers.list(all=True, filters={"label": f"{LABEL_MANAGED}=true"}):
        labels = container.labels or {}
        if not labels.get(LABEL_PROXY) and container.status != "running" and labels.get(LABEL_SERVICE):
            has_stopped.add(str(labels.get(LABEL_SERVICE)))
        attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
        if not secret_env.in_config(attrs, get_service):
            continue
        if labels.get(LABEL_PROXY):
            copies.add(str(container.name))
        elif container.status == "running":
            running.add(str(labels.get(LABEL_SERVICE)))
        else:
            stopped.add(str(labels.get(LABEL_SERVICE)))
    return {
        "mode": secret_env.mode() if secret_env.shim_available() else "unavailable",
        "source": secret_env.source(),
        "in_config": sorted(running - has_stopped),
        "in_config_stopped": sorted((stopped | running) - (running - has_stopped)),
        "in_config_copies": sorted(copies),
    }


def switch_earner_secrets() -> dict[str, Any]:
    """The owner's one-click switch to "file" (secret_env.switch_to_file), then the report.

    Raises secret_env.SwitchRefused, OSError when /data cannot record it, and
    Docker's errors for the list.
    """
    secret_env.switch_to_file()
    return earner_secrets_report(_get_client())


@_holds_route_lock
@_holds_gated_lock
def deploy_raw(
    slug: str,
    image: str,
    env: dict[str, str] | None = None,
    ports: dict[str, int | tuple[str, int]] | None = None,
    volumes: dict[str, dict[str, str]] | None = None,
    network_mode: str | None = None,
    cap_add: list[str] | None = None,
    devices: list[str] | None = None,
    command: str | None = None,
    hostname: str | None = None,
    labels: dict[str, str] | None = None,
    resources: Any = None,
    category: str = "bandwidth",
    runtime: str | None = None,
    runtime_choice: str | None = None,
    moved_mounts: list[str] | None = None,
    kept_mounts: list[dict[str, str]] | None = None,
    keep_targets: set[str] | None = None,
    instance: int = 1,
    name: str | None = None,
    leave_route: bool = False,
    replaced_identity: dict[str, str] | None = None,
    expected_container: str | None = None,
    deadline: float | None = None,
    start: bool = True,
    pulled: bool = False,
    wallet_seed: dict[str, Any] | None = None,
    wallet: dict[str, Any] | None = None,
    on_created: Callable[[str], None] | None = None,
    start_created: Callable[[Any], None] | None = None,
    retire_replaced: Callable[[Any, Any], None] | None = None,
    settle_seconds: float = 0,
    image_update: dict[str, Any] | None = None,
    expect_image: str = "",
) -> str:
    """Deploy a container from a raw spec (no catalog lookup).

    ``start=False`` is for a restore (restore_state): the container is created
    and left unstarted, and only where none of that name exists. Nothing is
    replaced, so nothing is moved aside or kept.

    A container being REPLACED keeps the mounts it has now — see
    ``_keep_live_mounts``. ``moved_mounts`` names the targets the operator
    relocated on purpose this deploy; ``keep_targets`` limits keeping to the
    targets the caller vouches for; ``kept_mounts``, when given, is filled with
    what was kept so the caller can report it. ``replaced_identity``, when
    given, gets the ``identity_digest`` of the container being replaced, read
    before it goes, so the UI can keep the ids it ran (identity ledger).
    ``deadline`` (time.monotonic(); by default DEPLOY_DEADLINE_SECONDS from
    now): past it, no new container is created. Up to the volume setup the
    running container is not touched; a deadline passed after that (a slow
    volume setup or stop) puts the stopped container back and starts it again
    (one inside a proxy tunnel's namespace is left to app/proxy_tunnel.py).

    A service whose catalog keeps its wallet seed in a file (``seed_file``)
    gets the file ready before the running container is touched, and its seed
    variable never reaches the new container (app/wallet_seed.py):
    ``wallet_seed`` is the deploy's choice (None migrates a phrase still in
    ``env``, or keeps the file), and ``wallet``, when given, is filled with the
    outcome, the phrase of a wallet made on this deploy included.

    ``network_mode="container:<id>"``, ``name`` and ``pulled`` are for
    app/proxy_tunnel.py only (``pulled``: it pulled the image itself, before it
    touched the copy's tunnel, so the deadline cannot pass in a second pull).
    The worker API refuses a container: network mode from any caller.
    A container that joins another's namespace gets no ports, resolvers or
    hostname of its own, because Docker refuses them there. The proxy caller
    records the new ID with ``on_created``, starts it with ``start_created``,
    and uses ``retire_replaced`` to check readiness again before removal.

    Used by CashPilot Worker when the UI sends a full container spec.
    ``resources`` (mem_limit / mem_reservation / oom_score_adj / cpu_shares)
    makes the container's cgroup limits durable across recreates. Returns the
    container ID.

    Every earner this worker creates passes here, so this is where a service
    routed through a proxy, or a proxied-only worker, refuses to run from the
    box's own IP (route_gate.check). ``leave_route`` is set only by the worker
    API, after it checked the owner's password approval for that switch.

    ``settle_seconds`` is for an image update (the UI's app/image_updates.py):
    a replacement must stay healthy that long (_settle) before the previous
    container is removed, or it is undone like a failed start and
    ImageUpdateFailed is raised. Once it passed, the image the previous
    container ran is deleted when nothing else uses it; ``image_update``, when
    given, is filled with the old and new image IDs and why an old one stayed.
    ``expect_image`` is the build the UI's check found (an image ID): a tag
    that moved again since then is refused, so the build that is watched and
    held is the one the check named. With a check period, a copy that is not
    running is refused too: the owner stopped it, and an update must not start it.
    """
    if deadline is None:
        deadline = time.monotonic() + DEPLOY_DEADLINE_SECONDS
    try:
        client = _get_client()
    except RuntimeError as exc:
        raise ContainerRuntimeError(str(exc), 503) from exc
    name = name or _container_name(slug, instance)
    if expected_container is not None:
        require_deploy_target(expected_container, deploy_target(client, name))
    # A copy: the wallet step takes the seed variable out of it.
    env = dict(env or {})
    # Plain from here on, so the kept-mount comparison and every check see the
    # spelling Docker gets. Two spellings of one path stay a dict until the
    # create, where they become strings (the kept-mount step needs a dict).
    if isinstance(plain := _plain_bind_sources(volumes), dict):
        volumes = plain
    if name.startswith(TUNNEL_PREFIX):
        # Only a tunnel is named so, and is_tunnel_sidecar trusts the name: an
        # earner under it would run from this box's own IP as if it were one.
        raise ContainerRuntimeError(t("err.orchestrator.proxy_tunnel_s_name_cannot", name=name, slug=slug))
    joined = (network_mode or "").startswith("container:")
    # First, before anything is pulled or replaced: a refused earner costs the
    # running one nothing.
    route_gate.check(slug, network_mode, client, leave_route=leave_route)
    # A proxied copy of a fence-gated service (Mysterium) has no network of its
    # own to fence: it joins its tunnel's namespace, whose only way out is the
    # tunnel, and the LAN fence's guard never holds it (lan_fence._gated).
    gated = fence_gated(slug) and not joined

    # Decided before the old container is touched: a network or runtime that
    # cannot be used must fail the deploy while the running service is still running.
    # The resolvers are checked here for the same reason.
    network = container_network(network_mode)
    runtime = container_runtime(slug, network_mode, runtime, runtime_choice)
    dns = container_dns(network)
    # The GPU this worker's own catalog gives the service (app/gpu.py), never
    # the request's choice. A proxied copy gets none. Every container without
    # an NVIDIA grant gets NVIDIA_VISIBLE_DEVICES=void, so a CUDA image cannot
    # take the GPU through a host whose default runtime is nvidia.
    gpu_grant = gpu_grant_for_deploy(slug, image, instance)
    if gpu_grant and joined:
        raise ContainerRuntimeError(t("err.orchestrator.needs_machine_s_gpu_which", slug=service_name(slug)), 400)
    try:
        gpu_kwargs = gpu.docker_kwargs(gpu_grant)
    except gpu.GpuRefused as exc:
        raise ContainerRuntimeError(
            t("err.orchestrator.nothing_deployed_running_container_not", exc=exc), 409
        ) from None
    if gpu_kwargs["devices"]:
        devices = [*(devices or []), *gpu_kwargs["devices"]]
    if devices or env.get("SERIAL_DEVICE"):
        _validate_runtime_devices(devices or [], slug, gpu_kwargs["devices"], instance, env)
    env.update(gpu.env_for(gpu_grant))
    # Another service's wallet or identity volume is never this container's,
    # whoever asks (the worker API checks it first; this is the backstop).
    refuse_critical_mounts(slug, volumes, client)
    if gated:
        from app import lan_fence

        # A mode that cannot run it at all (off, legacy) is refused here too,
        # while the running node is still running.
        gated_mode = lan_fence.resolve_mode(client)
        if problem := lan_fence.mode_problem(gated_mode, service_name(slug)):
            raise ContainerNetworkError(
                t("err.orchestrator.not_deployed_running_container_not", slug=slug, problem=problem)
            )

    # The pull is on this side of the line for the same reason: a registry outage
    # or a typo'd image must not cost the running container. And once the image
    # is here, what it would run as PID 1 is known, so an image that cannot run
    # under this worker's hardening is refused now, not left to loop.
    pull_error = None
    if not pulled:
        logger.info("Pulling image %s", image)
        pull_error = _pull_until(client, image, deadline)
    if pull_error is not None:
        logger.warning("Failed to pull image %s: %s (trying local)", image, pull_error)
    try:
        pulled_image = client.images.get(image)
        image_config = pulled_image.attrs.get("Config") or {}
    except DockerException as exc:
        # No local copy after a failed pull, or a daemon that cannot describe
        # the image it just pulled: either way there is nothing to run, and
        # removing the old container first would only make that worse.
        raise ContainerRuntimeError(
            t("err.orchestrator.not_available_worker_running_container", image=image, pull_error=pull_error or exc)
        ) from None
    if expect_image and getattr(pulled_image, "id", "") != expect_image:
        raise ContainerRuntimeError(
            f"The tag {image} moved to another build after the check. Nothing changed; the next check tries it.", 409
        )
    entrypoint = _get_entrypoint(slug)
    _refuse_init_image(image, image_config, entrypoint, command)
    _refuse_past(deadline, image)

    # Replace any existing container with the same name. It is stopped and
    # moved aside, not removed, until its replacement runs: Docker can still
    # refuse the new one (a host port another program holds), and then the old
    # one goes back as it was (_roll_back).
    replaced = None
    replaced_running = False
    already: frozenset[str] | None = frozenset()
    identity_before = _identity_snapshot(name)
    held_before = _MISMATCH_HELD.get(name)
    stopped_before = name in user_stopped()
    old = deploy_target(client, name)
    require_deploy_target(expected_container, old)
    if settle_seconds > 0 and old is not None and getattr(old, "status", "") != "running":
        # Checked under the route lock, which Stop takes too (stop_service).
        raise ContainerRuntimeError(
            f"{name} was stopped after the check, and an update would start it. Nothing changed.", 409
        )
    try:
        if old is None:
            raise NotFound(name)
        if not start:
            raise ContainerRuntimeError(t("err.orchestrator.already_exists_nothing_restored_restore", name=name), 409)
        # The name alone is not proof the container is this copy of this
        # service: copy 2 of "foo" and copy 1 of a service slugged "foo-2" are
        # both cashpilot-foo-2. Replacing another service's container would
        # stop it and start this one under its name, so that is refused.
        old_labels = old.labels if isinstance(getattr(old, "labels", None), dict) else {}
        old_slug = old_labels.get(LABEL_SERVICE)
        if (old_slug and old_slug != slug) or (old_slug == slug and _instance_of(old) != instance):
            raise ContainerRuntimeError(
                t(
                    "err.orchestrator.already_belongs_copy_not_copy",
                    name=name,
                    old_slug=old_slug,
                    old=_instance_of(old),
                    instance=instance,
                    slug=slug,
                )
            )
        if problem := _aside_taken(client, old, name, slug):
            raise ContainerRuntimeError(problem)
        if retire_replaced is not None and _leftover_aside(client, old, name) is not None:
            # _move_aside would refuse it only after the running copy stopped.
            raise _aside_not_free(name)
        if replaced_identity is not None:
            replaced_identity.update(_identity_entry(old, slug))
        volumes, kept = _keep_live_mounts(old, volumes, moved_mounts, keep_targets)
        if kept:
            # A kept mount is the old container's own: one made before this
            # check existed must not carry another service's volume forward.
            refuse_critical_mounts(slug, volumes, client)
        for entry in kept:
            logger.warning(
                "%s keeps %s at %s; the spec asked for %s",
                name,
                entry["kept"],
                entry["target"],
                entry["requested"],
            )
        if kept_mounts is not None:
            kept_mounts.extend(kept)
        # A kept mount is the running container's own, never checked against
        # the proxy's folders by the worker API. One the proxy will not bind
        # would otherwise be found only after the running node is gone.
        refused = _outside_proxy_roots(volumes)
        if refused:
            raise ContainerRuntimeError(
                t(
                    "err.orchestrator.keeps_data_worker_does_not_bind",
                    name=name,
                    refused=", ".join(src for src, _ in refused),
                    reasons="; ".join(
                        t("err.orchestrator.bind_refused_source_why", source=src, why=why) for src, why in refused
                    ),
                )
            )
        _ensure_volumes(client, volumes)
        _prepare_wallet(client, slug, name, image, env, volumes, wallet_seed, wallet, start and not joined)
        # Stop it the way stop and restart do, with the catalog's timeout, before
        # removing it. remove(force=True) alone is SIGKILL: a storage node gets no
        # chance to flush (storj declares 300 s for that reason) and pays for it
        # with an unclean-shutdown recovery. A stop that fails is not a reason to
        # abandon the deploy - the forced removal below is what ran before.
        if gated:
            # A deploy is the owner's way out of a hold, written down or not.
            _MISMATCH_HELD.pop(name, None)
        if gated and not _pending_identity(name):
            # Read while it still runs; the guard compares the new one with it.
            # A redeploy over a stopped node clears the record instead. A record
            # still pending is kept: the container being replaced is itself a
            # replacement whose identity was never confirmed, so this retry is
            # compared with the node as it was before the first redeploy.
            running = getattr(old, "status", "") == "running"
            identity = read_node_identity(old, slug) if running else None
            if running and identity is None and _reads_identity(slug):
                # Without it the new node could run on another keystore unchecked.
                # Nothing is replaced, so the hold popped above comes back. Only
                # the memory moved: the record on disk is left as it is, and a
                # hold set meanwhile is newer than the one popped, so it stays.
                if held_before is not None:
                    _MISMATCH_HELD.setdefault(name, held_before)
                raise ContainerRuntimeError(t("err.orchestrator.not_replaced_identity_could_not", name=name))
            _remember_identity(name, identity)
        replaced_running = getattr(old, "status", "") == "running"
        if settle_seconds > 0 and replaced_running:
            # What the running build already logs is the box's, not the new build's.
            already = _signals_already(old, slug)
        try:
            old.stop(timeout=_get_stop_timeout(slug))
        except NotFound:
            raise
        except Exception as exc:  # noqa: BLE001 - a timeout is no proof it stopped either
            logger.warning("Could not stop %s cleanly before replacing it: %s", name, exc)
            if _still_running(old):
                # Its replacement would run beside it on the same identity volume.
                _restore_identity(name, identity_before, held_before)
                raise ContainerRuntimeError(
                    t("err.orchestrator.could_not_stopped_not_replaced", name=name, exc=exc),
                    409,
                ) from exc
        try:
            replaced = _move_aside(client, old, name, slug, require_free=retire_replaced is not None)
        except NotFound:
            raise
        except Exception as exc:  # noqa: BLE001 - whatever failed, the old node must run again
            # A rename that timed out may still have happened: give it its name back.
            with contextlib.suppress(Exception):
                old.reload()
                if str((old.attrs or {}).get("Name") or "").lstrip("/") != name:
                    old.rename(name)
            _restore_identity(name, identity_before, held_before)
            again: dict[str, bool] = {"restored": True}
            restored = "The previous container was not replaced and " + _start_again(
                client, old, replaced_running, gated, name, joined=joined, outcome=again, watch=settle_seconds > 0
            )
            # Put back means under its own name too: one left as <name>-replaced is
            # one the dashboard cannot find, so the owner has to step in.
            current = ""
            with contextlib.suppress(Exception):
                old.reload()
                current = str((old.attrs or {}).get("Name") or getattr(old, "name", "") or "").lstrip("/")
            if current != name:
                again["restored"] = False
                restored += f" It could not be given back its name {name}."
            if settle_seconds > 0 and not again["restored"]:
                # An update that left the old container down needs the owner. No
                # new build ran, so none is held.
                raise ImageUpdateFailed(
                    f"{_deploy_failure(exc, restored, slug)}", 409, verified=False, restored=False
                ) from exc
            raise _deploy_failure(exc, restored, slug) from exc
    except NotFound:
        if old is not None:
            require_deploy_target(expected_container, deploy_target(client, name))
            if expected_container is not None:
                raise DeployTargetChanged(old.id) from None
        _ensure_volumes(client, volumes)
        _prepare_wallet(client, slug, name, image, env, volumes, wallet_seed, wallet, start and not joined)

    all_labels = {
        LABEL_SERVICE: slug,
        LABEL_MANAGED: "true",
        LABEL_VERSION: "1",
        LABEL_CATEGORY: category,
        LABEL_DEPLOYED_BY: "worker",
    }
    if labels:
        all_labels.update(labels)
        # What the guard, the owner checks and every lookup find a container by:
        # never the caller's to change.
        all_labels[LABEL_SERVICE] = slug
        all_labels[LABEL_MANAGED] = "true"
        if not joined:
            # What is_proxied skips a copy or a tunnel by: a direct earner
            # carrying them would hide from the routed deploy's own-IP check
            # and from the proxied-only hold.
            all_labels.pop(LABEL_PROXY, None)
            all_labels.pop(LABEL_ROLE, None)
    if instance > 1:
        all_labels[LABEL_INSTANCE] = str(instance)

    # Durable resource limits (only passed when explicitly set, so Docker
    # defaults are preserved otherwise). memswap is deliberately left unset:
    # at create time mem_limit alone avoids the cgroup-v2 swap validation issue.
    res = _normalize_resources(resources)
    resource_kwargs = {
        key: res[key]
        for key in ("mem_limit", "mem_reservation", "oom_score_adj", "cpu_shares")
        if res.get(key) is not None
    }

    # The resource kwargs are logged because the deploy response only says
    # "deployed" — nothing echoes which limits were applied, and a worker whose
    # ResourceSpec predates a key silently drops it (Pydantic ignores extras).
    # This line makes `docker logs cashpilot-worker` state what THIS worker
    # applied, so an operator comparing against the catalog can see the gap.
    logger.info("Creating container %s from %s (resources: %s)", name, image, resource_kwargs or "docker defaults")
    # CASHPILOT_EARNER_SECRETS=file: the secret variables go into a file in the
    # earner's own volume instead of its config (app/secret_env.py). Without
    # the setting, a new install's first deploy decides "file" here.
    resolve_earner_secrets(client)
    secrets_plan = secret_env.plan(
        slug, get_service(slug) if get_service else None, env, command, entrypoint, image_config
    )
    if secrets_plan is not None:
        env = secrets_plan.env
        all_labels.update(secrets_plan.labels())
    # A fence-gated container is created, then started only once the fence is
    # confirmed again: containers.run would start it in the same call.
    run_kwargs: dict[str, Any] = dict(
        image=image,
        name=name,
        environment=env or {},
        ports=ports if ports and network_mode != "host" and not joined else None,
        volumes=_plain_bind_sources(volumes) if volumes else None,
        # docker-py refuses network and network_mode together; a container moved
        # onto the operator's bridge is joined to it and nothing else.
        network_mode=None if network else network_mode,
        network=network,
        # Only set on the isolated bridge; see container_dns.
        dns=dns,
        # These images are third-party and closed-source, so they get the minimum
        # kernel surface: every capability dropped, then only the ones the service's
        # own catalog entry declares added back (docs/fleet.md lists them; most
        # services are plain outbound TCP clients and add nothing). Without this
        # they ran as in-container root with Docker's full default set, which
        # includes NET_RAW (ARP/DNS spoofing on the bridge), MKNOD, SETUID and
        # SYS_CHROOT.
        devices=devices or None,
        # Only a catalog GPU grant fills it (app/gpu.py); never the request.
        device_requests=gpu_kwargs["device_requests"] or None,
        cap_drop=["ALL"],
        cap_add=cap_add or None,
        # no-new-privileges blocks privilege escalation via setuid binaries; privileged
        # is hardcoded off so the dangerous state is unrepresentable here rather than
        # merely refused upstream by the worker's spec validation.
        security_opt=["no-new-privileges:true"],
        privileged=False,
        pids_limit=_PIDS_LIMIT,
        # Docker's init (tini) as PID 1, so orphans are reaped. Without it the
        # earner is PID 1, and most never wait on children they did not start:
        # each `timeout` watchdog our health probe leaves behind through docker
        # exec stays a zombie, and Mysterium filled pids_limit at two an hour.
        # An image that starts its own init already reaps (see _brings_own_init),
        # and a catalog entry may opt out with docker.init: false (see _get_init).
        init=_get_init(slug) and not _brings_own_init(image_config, entrypoint, command),
        # From the worker's own catalog (see _get_entrypoint), like the stop
        # timeout below: neither is something the deploy request can set.
        entrypoint=secrets_plan.entrypoint if secrets_plan else entrypoint,
        command=secrets_plan.command if secrets_plan else (command if command else None),
        # The container keeps the catalog's grace for every stop, not only the
        # ones this worker sends with an explicit timeout.
        stop_timeout=_get_stop_timeout(slug),
        labels=all_labels,
        hostname=None if joined else (hostname or name),
        # A container inside another's namespace is never started by Docker on
        # its own: after a reboot or a daemon restart it would join the tunnel's
        # namespace before the tunnel's firewall is loaded. The worker starts it
        # once the tunnel says it is ready (proxy_tunnel.status).
        # A fence-gated one (Mysterium) neither: Docker would start it after a
        # reboot before this worker has put the fence back. The worker's guard
        # starts it once the fence is confirmed (lan_fence.guard).
        restart_policy={"Name": "no"} if joined or gated else {"Name": "unless-stopped"},
        # None means Docker's default runtime. See container_runtime for when
        # the operator's CASHPILOT_CONTAINER_RUNTIME applies instead.
        runtime=runtime or None,
        **resource_kwargs,
    )
    if secrets_plan is not None:
        run_kwargs["mounts"] = [secret_env.mount(secrets_plan)]
    created = None
    created_id: str | None = None
    began = time.monotonic()
    # A second early, so a log line written as the container starts is inside.
    began_wall = time.time() - 1
    try:
        # Again here: the volumes and the old container's stop come after the
        # check above, and can take long. Past it, the old one is put back.
        _refuse_past(deadline, image)
        if secrets_plan is not None:
            secret_env.create_volume(client, secrets_plan, name)
        try:
            if on_created is not None or start_created is not None or expect_image:
                # The ID from Docker's create answer, before the SDK's follow-up
                # inspect: one that times out must not hide a container that exists.
                # An image update is created, checked, then started: Docker reads
                # the tag again at create time, and the checked build is the only
                # one that may run against the app's volumes.
                created_id = _create_container_id(client, run_kwargs)
                if on_created is not None:
                    on_created(created_id)
                container = client.containers.get(created_id)
            else:
                container = (
                    client.containers.create(**run_kwargs)
                    if gated or not start or secrets_plan is not None
                    else client.containers.run(detach=True, **run_kwargs)
                )
            created = container
            if expect_image and str((getattr(container, "attrs", None) or {}).get("Image") or "") != expect_image:
                # Another pull moved the tag since the check above. Undone and
                # not held: nobody tried this build, and it never started.
                raise ContainerRuntimeError(
                    f"The tag {image} moved to another build after the check. The previous container was put "
                    "back; the next check tries the new build.",
                    409,
                )
            if secrets_plan is not None:
                # Between create and start: the earner never runs without its file.
                secret_env.provision(container, secrets_plan)
            if not start:
                # Restore: the caller writes the data, checks it, then starts it.
                logger.info("Container %s created, not started: %s", name, container.short_id)
                return container.id
            if gated:
                _mark_stopped(name, False)
                # Left created, not started, when the fence is not confirmed: the guard
                # starts it as soon as it is, and nothing runs before that.
                _require_fence(slug)
            if start_created is not None:
                start_created(container)
            elif gated or on_created is not None or secrets_plan is not None or (expect_image and start):
                container.start()
        except ContainerNetworkError:
            raise
        except Exception as exc:
            # No answer is not a refusal: Docker may still be starting it. A
            # create-only (restore) or gated create that got none was never
            # started, so there is nothing to wait for.
            if (
                start_created is not None
                or not _outcome_unknown(exc)
                or not start
                or (created is None and (gated or on_created is not None or expect_image))
            ):
                raise
            container = created = _await_start(client, name, created, began, exc)
        if gated:
            from app import lan_fence

            if problem := lan_fence._started_unattached(container, gated_mode):
                raise ContainerRuntimeError(t("err.orchestrator.did_not_come_up_network", name=name, problem=problem))
        if settle_seconds > 0 and replaced is not None and start and not joined:
            _settle(container, slug, settle_seconds, began_wall, name, already=already)
        if replaced is not None and retire_replaced is not None:
            retire_replaced(replaced, container)
    except ContainerNetworkError as exc:
        if not (settle_seconds > 0 and replaced is not None):
            # The fence went between the checks above and the start: the new node is
            # created and the guard starts it once the fence reads complete.
            if gated:
                _mark_failed(name, False)
            _remove_replaced(replaced, name, slug)
            raise
        # An image update: a build nobody checked must never wait for the guard
        # to start it. The previous container goes back, and the guard starts it
        # once the fence is safe (_start_again).
        failure: BaseException = exc
    except Exception as exc:
        failure = exc
    else:
        failure = None
    if failure is not None:
        exc = failure
        conflict = (
            expected_container is not None
            and created is None
            and created_id is None
            and isinstance(exc, APIError)
            and exc.status_code == 409
        )
        undo: dict[str, bool] = {"restored": True}
        restored = _roll_back(
            client,
            name,
            slug,
            replaced,
            replaced_running,
            identity_before,
            stopped_before,
            held_before=held_before,
            created=created if created is not None or created_id is None else SimpleNamespace(id=created_id),
            # An explicit create (as chosen above) that raised made nothing of ours.
            create_only=not start or conflict or on_created is not None or start_created is not None,
            gated=gated,
            joined=joined,
            outcome=undo,
            # An image update reports the old container back only once it stays up.
            watch=settle_seconds > 0,
        )
        if isinstance(exc, ImageUpdateFailed) and not undo["restored"]:
            exc.restored = False
        if secrets_plan is not None:
            # The refused container is gone (_roll_back), so its credentials go too.
            secret_env.remove_volume(client, secrets_plan.volume)
        if (
            not isinstance(exc, ImageUpdateFailed)
            and settle_seconds > 0
            and replaced is not None
            and not undo["restored"]
        ):
            # Any other failure of an update that left the old container down needs
            # the owner too. Nobody judged the new build, so it is not held.
            raise ImageUpdateFailed(
                f"{_deploy_failure(exc, restored, slug)}", 409, verified=False, restored=False
            ) from exc
        if conflict and (current := deploy_target(client, name)) is not None and current.id != expected_container:
            raise DeployTargetChanged(current.id) from None
        raise _deploy_failure(exc, restored, slug) from exc
    if gated:
        _mark_failed(name, False)
    old_image = str((getattr(replaced, "attrs", None) or {}).get("Image") or "") if replaced is not None else ""
    if retire_replaced is None:
        _remove_replaced(replaced, name, slug)
    if settle_seconds > 0 and replaced is not None:
        new_image = str((getattr(container, "attrs", None) or {}).get("Image") or "")
        kept = _remove_old_image(client, old_image) if old_image and new_image and old_image != new_image else None
        if image_update is not None:
            image_update.update({"old_image": old_image, "new_image": new_image, "old_kept": kept or ""})
    logger.info("Container %s started: %s", name, container.short_id)
    return container.id


def _create_container_id(client: Any, run_kwargs: dict[str, Any]) -> str:
    """Create the container as ``containers.create`` does, and return Docker's ID without inspecting it."""
    kwargs = {"command": None, **run_kwargs, "version": client.api._version}
    return str(client.api.create_container(**docker.models.containers._create_container_args(kwargs))["Id"])


def _prepare_wallet(
    client: Any,
    slug: str,
    name: str,
    image: str,
    env: dict[str, str],
    volumes: Any,
    wanted: dict[str, Any] | None,
    out: dict[str, Any] | None,
    run: bool,
) -> None:
    """deploy_raw's wallet step: the seed file ready, the seed variable out of ``env`` (app/wallet_seed.py).

    Run while the container being replaced still runs, so a refusal costs it
    nothing. Not for a restore or a proxied copy (``run`` False): a restore's
    volume is written from the backup after the create, and a proxied copy
    has no volume of its own.
    """
    from app import wallet_seed

    if not run:
        return
    svc = get_service(slug) if get_service else None
    try:
        result = wallet_seed.prepare(
            client, svc, name, image, env, volumes if isinstance(volumes, dict) else None, wanted
        )
    except wallet_seed.WalletSeedError as exc:
        raise WalletSeedRefused(str(exc), exc.code, exc.status) from None
    if out is not None and result:
        out.update(result)


#: Suffix of a container moved aside while its replacement is created.
REPLACED_SUFFIX = "-replaced"


def _leftover_aside(client: Any, old: Any, name: str) -> Any | None:
    """The container other than ``old`` under the name ``old`` is moved aside to, or None."""
    try:
        leftover = client.containers.get(f"{name}{REPLACED_SUFFIX}")
    except NotFound:
        return None
    if leftover is old or getattr(leftover, "id", None) == getattr(old, "id", None):
        return None
    return leftover


def _aside_not_free(name: str) -> ContainerRuntimeError:
    return ContainerRuntimeError(f"The previous replacement of {name} is still being settled.", 409)


def _move_aside(client: Any, old: Any, name: str, slug: str, *, require_free: bool = False) -> Any | None:
    """Rename the stopped ``old`` aside. The proxy caller settles its own leftovers first."""
    aside = f"{name}{REPLACED_SUFFIX}"
    # One left by a deploy that did not finish is older than ``old``.
    if (leftover := _leftover_aside(client, old, name)) is not None:
        if require_free:
            raise _aside_not_free(name)
        with contextlib.suppress(NotFound):
            _remove_container(leftover, slug)
    # A rename Docker refuses raises: the old one keeps its name and is never
    # removed before its replacement runs.
    old.rename(aside)
    logger.info("Moved %s aside as %s until its replacement runs", name, aside)
    return old


def _aside_taken(client: Any, old: Any, name: str, slug: str) -> str | None:
    """Why the name ``old`` would be moved aside to belongs to another container, or None."""
    aside = f"{name}{REPLACED_SUFFIX}"
    if (leftover := _leftover_aside(client, old, name)) is None:
        return None
    labels = leftover.labels if isinstance(getattr(leftover, "labels", None), dict) else {}
    if labels.get(LABEL_SERVICE) == slug and _instance_of(leftover) == _instance_of(old):
        return None
    return (
        f"{name} was not replaced: {aside}, the name it is moved aside to while its replacement starts, belongs to "
        f"{labels.get(LABEL_SERVICE) or 'a container CashPilot did not deploy'}. The running container was not "
        "touched; remove or rename that container, then redeploy."
    )


def _still_running(container: Any) -> bool:
    try:
        container.reload()
    except NotFound:
        return False
    except Exception:  # noqa: BLE001 - not known stopped is treated as running
        return True
    return getattr(container, "status", "") == "running"


def _remove_replaced(replaced: Any | None, name: str, slug: str) -> None:
    """Remove the old container once its replacement is in place; a failure leaves a leftover only."""
    if replaced is None:
        return
    try:
        _remove_container(replaced, slug)
    except Exception as exc:  # noqa: BLE001 - the guard never starts it, and the next deploy removes it
        logger.warning("Could not remove %s%s after its replacement was created: %s", name, REPLACED_SUFFIX, exc)


def _start_again(
    client: Any,
    old: Any,
    was_running: bool,
    gated: bool,
    name: str,
    *,
    joined: bool = False,
    outcome: dict[str, bool] | None = None,
    watch: bool = False,
) -> str:
    """Start the previous container again if it ran, a gated one only behind a complete fence. Says how it is.

    One inside a proxy tunnel's namespace (``joined``) is never started here:
    the tunnel may have restarted meanwhile and not loaded its firewall yet.
    app/proxy_tunnel.py starts it once the tunnel says it is ready.
    ``watch`` (an image update's undo) looks at it for a few seconds after the
    start: one that stops or restarts at once is not back (_stays_running).
    """
    if not was_running:
        return "is stopped as it was."
    if joined:
        return "is stopped until its proxy tunnel is ready; the worker starts it then."
    if gated and not predates_fence(old):
        from app import lan_fence

        try:
            fence = lan_fence.fence_problem(client)
        except Exception as exc:  # noqa: BLE001 - not confirmed is not complete
            fence = f"the fence could not be checked ({exc})"
        if fence:
            logger.warning("Not starting %s again yet: %s", name, fence)
            return f"is kept stopped until the LAN fence is complete again ({fence}); the worker starts it then."
    try:
        old.start()
    except Exception as exc:  # noqa: BLE001 - reported to the caller
        logger.warning("Could not start %s again: %s", name, exc)
        if outcome is not None:
            outcome["restored"] = False
        return f"could not be started again ({exc})."
    if watch and (problem := _stays_running(old)):
        logger.warning("%s was started again but %s", name, problem)
        if outcome is not None:
            outcome["restored"] = False
        return f"was started again but {problem}."
    return "is running again."


#: Looks at a previous container started again by an image update's undo, and
#: the seconds before each one (_stays_running).
_RESTART_LOOKS = 4
_RESTART_LOOK_STEP_SECONDS = 2.5


def _stays_running(container: Any) -> str | None:
    """Why ``container``, just started, is not running a few seconds later, or None when it is.

    It must run at each look, and Docker must not have restarted it between
    two looks. A look Docker does not answer is not counted; none answered is
    not confirmed.
    """

    def restarts() -> int:
        attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
        try:
            return int(attrs.get("RestartCount") or 0)
        except (TypeError, ValueError):
            return 0

    def stopped() -> str | None:
        attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
        state = attrs.get("State") if isinstance(attrs.get("State"), dict) else {}
        status = str(getattr(container, "status", "") or state.get("Status") or "")
        if status != "running" or state.get("Restarting") is True:
            return f"stopped again ({status or 'state unknown'})"
        return None

    # The count right after the start: a restart before the first look counts too.
    try:
        container.reload()
    except NotFound:
        return "is gone"
    except Exception:  # noqa: BLE001 - the count from before the start is the best known
        pass
    else:
        # Already down or being restarted by Docker: the count it shows is not a baseline.
        if why := stopped():
            return why
    base = restarts()
    answered = False
    for _ in range(_RESTART_LOOKS):
        time.sleep(_RESTART_LOOK_STEP_SECONDS)
        try:
            container.reload()
        except NotFound:
            return "is gone"
        except Exception:  # noqa: BLE001 - the next look tries again
            continue
        answered = True
        if why := stopped():
            return why
        if restarts() > base:
            return "Docker restarted it, so it does not stay up"
    return None if answered else "Docker did not show it running"


def _roll_back(
    client: Any,
    name: str,
    slug: str,
    replaced: Any | None,
    was_running: bool,
    identity_before: str | None,
    stopped_before: bool,
    *,
    held_before: str | None = None,
    created: Any | None = None,
    create_only: bool = False,
    gated: bool,
    joined: bool = False,
    outcome: dict[str, bool] | None = None,
    watch: bool = False,
) -> str:
    """Undo a deploy whose new container could not be created or started. Says what was put back.

    ``outcome``, when given, gets ``restored`` False when the previous
    container is not back as it was: kept aside, or not started again.

    The half-made container goes, the old one gets its name back and runs
    again if it ran, and the identity and stop records are as they were. A
    leftover that cannot be removed is marked, so the guard never starts it.
    ``create_only`` is a restore's create (start=False): with no ``created``,
    that call made nothing, so a container under the name is another client's.
    """
    leftover_gone = True
    taken = False
    try:
        current = client.containers.get(name)
        # Only what this deploy made: its own container, or (when Docker
        # failed inside the create-and-start call) one that is not running.
        # A running one there is another deploy's, and it is left alone. A
        # restore's create that raised returned nothing of ours: any container
        # there, stopped or not, is another client's, and the restore's own
        # record holds the slug (restore_state).
        if created is not None:
            ours = getattr(current, "id", None) == getattr(created, "id", None)
        elif create_only:
            ours = False
        else:
            ours = getattr(current, "status", "") != "running"
        if ours:
            if getattr(current, "status", "") == "running":
                # A replacement undone after its check period ran has been writing
                # to the app's volumes: it gets the catalog's clean stop first,
                # as the container it replaced did (storj needs 300 s).
                try:
                    current.stop(timeout=_get_stop_timeout(slug))
                except Exception as exc:  # noqa: BLE001 - the forced removal below still runs
                    logger.warning("Could not stop %s cleanly before removing it: %s", name, exc)
            _remove_container(current, slug)
        else:
            leftover_gone, taken = False, True
    except NotFound:
        pass
    except Exception as exc:  # noqa: BLE001 - reported below
        leftover_gone = False
        logger.warning("Could not remove the container the failed deploy of %s left: %s", name, exc)
    _restore_identity(name, identity_before, held_before)
    _mark_stopped(name, stopped_before)
    if gated and not leftover_gone and not taken:
        _mark_failed(name, True)
    if replaced is None:
        return "No container ran under that name before, so nothing was put back."
    if outcome is not None and (taken or not leftover_gone):
        outcome["restored"] = False
    if taken:
        return (
            f"Another deploy took the name meanwhile, so the previous container is kept, stopped, as "
            f"{name}{REPLACED_SUFFIX}."
        )
    if not leftover_gone:
        return (
            f"The previous container is kept, stopped, as {name}{REPLACED_SUFFIX}: the failed one still holds "
            "the name. Remove it, then redeploy."
        )
    try:
        replaced.rename(name)
    except Exception as exc:  # noqa: BLE001 - reported to the caller
        logger.warning("Could not put %s back: %s", name, exc)
        if outcome is not None:
            outcome["restored"] = False
        return f"The previous container could not be put back ({exc}); it is kept as {name}{REPLACED_SUFFIX}."
    logger.info("Put the previous %s back after a failed deploy", name)
    return "The previous container was put back and " + _start_again(
        client, replaced, was_running, gated, name, joined=joined, outcome=outcome, watch=watch
    )


class ImageUpdateFailed(ContainerRuntimeError):
    """A replacement that did not stay healthy for its check period (deploy_raw ``settle_seconds``).

    deploy_raw undoes it as it undoes a failed start: the new container goes
    and the previous one, with its own image, gets its name back and runs again.
    ``verified`` is False when Docker never described the replacement, so
    nobody knows the build is bad: it is not held, and the next run tries it.
    ``restored`` is False when the previous container is not back as it was:
    the owner has to act (worker_api answers image_update_restore_failed).
    """

    def __init__(self, message: str, status_code: int = 409, *, verified: bool = True, restored: bool = True) -> None:
        super().__init__(message, status_code)
        self.verified = verified
        self.restored = restored


#: Seconds between two looks at a replacement during its check period.
_SETTLE_POLL_SECONDS = 5.0


def floating_ref(ref: str) -> bool:
    """Whether an image reference follows a tag a registry can move: not a digest, not a bare image ID."""
    ref = (ref or "").strip()
    return bool(ref) and "@" not in ref and not ref.startswith("sha256:")


def _signal_hit(logs: str, signal: dict[str, Any]) -> bool:
    """Whether one catalog health signal holds on ``logs``: its pattern matches and its ``unless`` does not."""
    try:
        if not re.search(str(signal.get("pattern") or "(?!)"), logs, re.IGNORECASE):
            return False
        unless = signal.get("unless")
        return not (unless and re.search(str(unless), logs, re.IGNORECASE))
    except re.error:
        return False


#: Seconds a check period runs on when Docker cannot describe the replacement at its end.
_SETTLE_GRACE_SECONDS = 30.0
#: How late the last look may start after the grace: the sleep's own overshoot.
_SETTLE_LOOK_SLACK = 0.5


class _SettleUnreadable(Exception):
    """Docker did not describe the replacement on one look."""


class _SettleStarting(_SettleUnreadable):
    """The replacement's own health check has not answered yet, on a look after the period."""


def _settle_state(container: Any, *, final: bool) -> str | None:
    """Why the replacement's state is not healthy now, or None. Raises _SettleUnreadable on a look Docker did not answer.

    On a ``final`` look, a health check that is still starting has not passed
    yet: that look does not count, and the next one decides.
    """
    try:
        container.reload()
    except NotFound:
        return "is gone"
    except Exception as exc:  # noqa: BLE001 - not readable now is looked at again
        raise _SettleUnreadable(str(exc)) from None
    attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
    state = attrs.get("State") if isinstance(attrs.get("State"), dict) else {}
    status = getattr(container, "status", "") or str(state.get("Status") or "")
    if status == "paused" or state.get("Paused") is True:
        # A backup pauses a container while it reads its volumes: not a stop of
        # the build. Not a pass either, so a pause that lasts undoes it unjudged.
        raise _SettleUnreadable("it is paused")
    if status != "running":
        why = state.get("Error") or (f"exit code {state['ExitCode']}" if isinstance(state.get("ExitCode"), int) else "")
        return f"stopped ({why})" if why else f"is {status or 'not running'}"
    if int(attrs.get("RestartCount") or 0) > 0:
        return f"crashed and was restarted by Docker ({attrs['RestartCount']}x)"
    health = state.get("Health") if isinstance(state.get("Health"), dict) else {}
    if health.get("Status") == "unhealthy":
        return "is reported unhealthy by its image's own health check"
    if final and health.get("Status") == "starting":
        raise _SettleStarting("its health check has not answered yet")
    return None


def _signals_already(container: Any, slug: str) -> frozenset[str] | None:
    """The patterns of the catalog's failing signals the running ``container`` already logs.

    Read before an update stops it, over the last hour: a fault of the box,
    such as a node no satellite can dial back, shows in every build, so it is
    not held against the new one. None when the log could not be read: then a
    failure line in the new build's log is not proof against it (_settle).
    """
    signals = ((get_service(slug) or {}).get("docker") or {}).get("health_signals") if get_service else None
    if not isinstance(signals, list) or not signals:
        return frozenset()
    try:
        raw = container.logs(since=int(time.time()) - _SIGNALS_ALREADY_SECONDS, tail=_SIGNALS_ALREADY_LINES)
    except Exception as exc:  # noqa: BLE001 - nothing read, nothing excused
        logger.warning("Could not read the log of %s before its update: %s", slug, exc)
        return None
    text = raw.decode("utf-8", errors="replace") if isinstance(raw, bytes) else str(raw or "")
    return frozenset(
        str(signal.get("pattern"))
        for signal in signals
        if isinstance(signal, dict)
        and str(signal.get("state") or "failing").lower() != "idle"
        and _signal_hit(text, signal)
    )


#: How far back, and how many lines, of the running container's log an update reads first.
_SIGNALS_ALREADY_SECONDS = 3600
_SIGNALS_ALREADY_LINES = 5000


def _settle_problem(
    container: Any, slug: str, since: float, *, logs: bool = True, already: frozenset[str] | None = frozenset()
) -> str | None:
    """Why a replacement is not healthy now, or None while it looks well.

    It must run, must not have been restarted by Docker, must not report an
    unhealthy Docker health check, and its log since ``since`` must show none
    of the catalog's failing or account_disabled health signals (an idle one
    is not a fault). The whole log since ``since`` is read, never a tail, so a
    failure line is not pushed out by the lines after it, and an ``unless``
    line anywhere in the period still counts. A log Docker does not return,
    for a service with signals to look for, is an unreadable look. ``logs``
    False judges the state alone: the log is judged once the period is over,
    and that final look reads the state again after the log, since the
    container can stop while its log is read.
    """
    problem = _settle_state(container, final=logs)
    if problem:
        return problem
    signals = ((get_service(slug) or {}).get("docker") or {}).get("health_signals") if get_service else None
    if not logs or not isinstance(signals, list) or not signals:
        return None
    try:
        raw = container.logs(since=int(since))
    except Exception as exc:  # noqa: BLE001 - not readable now is looked at again
        raise _SettleUnreadable(str(exc)) from None
    text = raw.decode("utf-8", errors="replace") if isinstance(raw, bytes) else str(raw or "")
    for signal in signals:
        if not isinstance(signal, dict) or str(signal.get("state") or "failing").lower() == "idle":
            continue
        if str(signal.get("pattern")) in (already or ()):
            # The build it replaced logged it too (_signals_already).
            continue
        if _signal_hit(text, signal):
            means = " ".join(str(signal.get("means") or "").split())
            return f"logged a known failure ({means})" if means else "logged a known failure"
    return _settle_state(container, final=True)


def _settle(
    container: Any,
    slug: str,
    seconds: float,
    since: float,
    name: str,
    *,
    already: frozenset[str] | None = frozenset(),
) -> None:
    """Watch a replacement for ``seconds``; raise ImageUpdateFailed as soon as it is not healthy.

    ``already`` names the signals the replaced build logged too: they do not fail this one.
    None means the replaced build's log could not be read.
    """
    logger.info("Watching %s for %d s before the previous container is removed", name, int(seconds))
    end = time.monotonic() + seconds
    cutoff = end + _SETTLE_GRACE_SECONDS
    unreadable: _SettleUnreadable | None = None
    while True:
        # Passing needs a look that started once the period was over: one that
        # began earlier can miss a stop that came while Docker answered it.
        started = time.monotonic()
        # A look that began after the grace cannot pass: the grace is the limit.
        late = started > cutoff + _SETTLE_LOOK_SLACK
        # A stop, a restart or an unhealthy check fails at once. The log is judged
        # on a look after the period, so an unless line written later still counts.
        final = started >= end
        try:
            problem, seen = _settle_problem(container, slug, since, logs=final, already=already), True
            unreadable = None
        except _SettleUnreadable as exc:
            # Passing needs a look that worked: the last one must have read the
            # container and, when it has signals to look for, its log.
            problem, seen, unreadable = None, False, exc
        if problem:
            logger.warning("%s failed its check after the update: it %s", name, problem)
            if fence := _fence_broken(slug, container, since):
                # The guard stops every gated node while the LAN fence is broken:
                # the fence's fault, not the build's. Undone, and tried again.
                raise ImageUpdateFailed(
                    f"The new {name} {problem} within its {int(seconds)} s check while the LAN fence was "
                    f"not complete ({fence}), so it was undone.",
                    verified=False,
                )
            if already is None and problem.startswith("logged a known failure"):
                # The old build's log could not be read first: it may log the
                # same line, a fault of the box. Undone, and tried again.
                raise ImageUpdateFailed(
                    f"The new {name} {problem} within its {int(seconds)} s check, so it was undone. The log "
                    "of the build it replaced could not be read to compare, so it is tried again.",
                    verified=False,
                )
            raise ImageUpdateFailed(f"The new {name} {problem} within its {int(seconds)} s check, so it was undone.")
        now = time.monotonic()
        # The look must also end within the grace: Docker can take long to answer one.
        if final and seen and not late and now <= cutoff:
            return
        if late or now >= cutoff:
            if isinstance(unreadable, _SettleStarting):
                # Docker answered the last look: the build's own check had not passed in time.
                # Even an answer that came late proves it: Docker's health status never
                # goes back to "starting", so it was still starting at the cutoff too.
                raise ImageUpdateFailed(
                    f"The new {name} had not passed its own health check by the end of its "
                    f"{int(seconds)} s check, so it was undone."
                )
            # Docker did not answer the last look, or answered it too late: nobody
            # knows whether the build is bad. Undone, and tried again later.
            raise ImageUpdateFailed(
                f"Docker did not describe the new {name} in time at the end of its {int(seconds)} s check, "
                "so it was undone.",
                verified=False,
            )
        # Never past the grace: the last look starts at its end at the latest.
        time.sleep(min(_SETTLE_POLL_SECONDS, cutoff - now))


def _fence_broken(slug: str, container: Any = None, since: float = 0.0) -> str:
    """Why the LAN fence of a fence-gated ``slug`` is not complete now, or "" (also when it cannot be read).

    A guard stop of ``container`` since wall time ``since`` counts too: the
    fence can be complete again by the time the check looks.
    """
    if not fence_gated(slug):
        return ""
    from app import lan_fence

    if container is not None and lan_fence.guard_stopped_since(str(getattr(container, "id", "") or ""), since):
        return "its guard stopped the container"
    try:
        return str(lan_fence.fence_problem(_get_client()) or "")
    except Exception:  # noqa: BLE001 - unknown is not broken
        return ""


def _remove_old_image(client: Any, image_id: str) -> str | None:
    """Delete the image a replaced container ran, never forced; None when it went, else why it stayed.

    Docker refuses to delete an image any container still uses, so a shared
    image stays. The shipped socket proxy refuses every image delete (owner
    isolation cannot tell whose an image is), so there it stays on disk too.
    """
    try:
        client.images.remove(image_id)
    except ImageNotFound:
        return None
    except APIError as exc:
        if proxy_refusal(exc) or getattr(exc, "status_code", None) == 403:
            return "the Docker socket proxy does not let CashPilot delete images"
        # A 409 is a container that still uses it, or another tag that names it:
        # Docker's own reason says which.
        return " ".join(str(exc.explanation or exc).split())[:200]
    except Exception as exc:  # noqa: BLE001 - a leftover image is reported, never fatal
        return str(exc)[:200]
    logger.info("Removed the replaced image %s", image_id[:19])
    return None


def _repo_name(name: str) -> str:
    """A repository name as Docker Hub spells it in full, so two spellings of one repository compare equal."""
    parts = name.split("/")
    # Docker's own old name for Docker Hub.
    if parts[0] == "index.docker.io":
        parts[0] = "docker.io"
    # A first part with no dot, colon or "localhost" is a Docker Hub namespace, not a registry.
    if len(parts) == 1 or ("." not in parts[0] and ":" not in parts[0] and parts[0] != "localhost"):
        parts = ["docker.io", *parts]
    if parts[0] == "docker.io" and len(parts) == 2:
        parts = ["docker.io", "library", parts[1]]
    return "/".join(parts)


def _repo_digest(image: Any, ref: str) -> str:
    """The registry digest (sha256:...) ``image`` was pulled as for the repository of ``ref``, or ""."""
    attrs = image.attrs if isinstance(getattr(image, "attrs", None), dict) else {}
    digests = [str(d) for d in attrs.get("RepoDigests") or [] if "@" in str(d)]
    repo = ref.rsplit(":", 1)[0] if ref.rfind(":") > ref.rfind("/") else ref
    for entry in digests:
        if _repo_name(entry.split("@", 1)[0]) == _repo_name(repo):
            return entry.split("@", 1)[1]
    # Another repository's digest is not this one's: no digest beats a wrong one.
    return ""


def check_image(slug: str, timeout: float = 900) -> dict[str, Any]:
    """Whether a newer build of the tag ``slug``'s copies run exists, pulling it to find out.

    The socket proxy lets the worker pull and inspect images and nothing else,
    so the check is a pull: Docker fetches the tag's manifest and only the
    layers it does not have. Copies pinned to a digest or an image ID are not
    checked (``floating`` False): a CashPilot release moves those.
    """
    try:
        client = _get_client()
    except RuntimeError as exc:
        raise ContainerRuntimeError(str(exc), 503) from exc
    # A previous container that a cleanup could not remove is not a copy: it is
    # stopped and keeps the old build, and would hold every later update back.
    found = [c for c in service_instances(slug, client) if not _is_set_aside(c, slug)]
    if not found:
        raise ContainerNotFoundError(f"Container for {slug} not found")
    refs = {str(((c.attrs or {}).get("Config") or {}).get("Image") or "") for c in found}
    if len(refs) != 1:
        return {"floating": False, "reason": "its copies run different images"}
    ref = refs.pop()
    if not floating_ref(ref):
        return {"floating": False, "ref": ref}
    logger.info("Checking %s for a newer build of %s", slug, ref)
    try:
        error = _pull_until(client, ref, time.monotonic() + timeout, strict=True)
    except PastDeadline:
        error = f"the pull took longer than {int(timeout)} s"
    if error is not None:
        # Whole, not cut: the worker redacts logins and signed queries first, then
        # cuts it (worker_api.api_image_check). A cut here could split a login.
        reason = " ".join(str(getattr(error, "explanation", None) or error).split())
        raise ContainerRuntimeError(f"Could not check {ref}: {reason}", 502)
    latest = client.images.get(ref)
    copies = []
    for c in found:
        image_id = str((c.attrs or {}).get("Image") or "")
        digest = ""
        with contextlib.suppress(Exception):
            digest = _repo_digest(client.images.get(image_id), ref)
        copy = {
            "instance": _instance_of(c),
            "container_id": c.id,
            "status": getattr(c, "status", ""),
            "image_id": image_id,
            "digest": digest,
        }
        if str(getattr(c, "name", "") or "") == _container_name(slug, copy["instance"]) + REPLACED_SUFFIX:
            # Running under its set-aside name: started by hand after an update
            # could not give it its name back. The app is not restored yet.
            copy["set_aside"] = True
        copies.append(copy)
    return {
        "floating": True,
        "ref": ref,
        "latest": {"id": latest.id, "digest": _repo_digest(latest, ref)},
        "containers": copies,
    }


def _is_set_aside(container: Any, slug: str) -> bool:
    """Whether ``container`` is the previous container a deploy set aside: stopped, under its copy's set-aside name."""
    name = str(getattr(container, "name", "") or "")
    return name == _container_name(slug, _instance_of(container)) + REPLACED_SUFFIX and (
        getattr(container, "status", "") != "running"
    )


def _deploy_failure(exc: BaseException, restored: str, slug: str = "") -> ContainerRuntimeError:
    """The error a failed create or start answers with, after the roll-back."""
    if isinstance(exc, ImageUpdateFailed):
        return ImageUpdateFailed(f"{exc} {restored}", exc.status_code, verified=exc.verified, restored=exc.restored)
    if isinstance(exc, ContainerRuntimeError):
        return ContainerRuntimeError(f"{exc} {restored}", exc.status_code)
    if isinstance(exc, RuntimeError) and isinstance(status := getattr(exc, "status_code", None), int):
        # A caller's refusal from start_created or retire_replaced (the proxy
        # caller's ProxyTunnelError) says its own status, as it does elsewhere.
        return ContainerRuntimeError(f"{exc} {restored}", status)
    refusal = proxy_refusal(exc) if isinstance(exc, APIError) else None
    if refusal:
        if "device" in refusal and proxy_policy_current() is False and (fix := proxy_policy_fix()):
            # A GPU grant the proxy's older policy does not know yet.
            refusal = f"{refusal} The socket proxy is behind this worker: {proxy_policy_fix_text(fix)}"
        return ContainerRuntimeError(f"{refusal} {restored}", 403)
    if isinstance(exc, APIError):
        reason = " ".join(str(exc.explanation or exc).split())[:300]
        return ContainerRuntimeError(
            f"Docker refused the container: {reason}{_ephemeral_hint(reason, slug)}{gpu.failure_hint(reason)} "
            f"{restored}"
        )
    return ContainerRuntimeError(f"The container could not be created: {exc}. {restored}", 500)


#: What the socket proxy answers when it stopped waiting for Docker (sockguard
#: cuts a call whose answer has not begun after 30 s): Docker may still be at it.
_GATEWAY_STATUSES = frozenset({502, 504})
#: Seconds between two looks at a container whose start got no answer.
_START_POLL_SECONDS = 2.0


def _outcome_unknown(exc: BaseException) -> bool:
    """Whether a Docker call that raised may still have done its work: no answer, rather than a refusal.

    docker-py's own read timeout or a dropped connection, or the socket proxy's
    gateway answer. A refusal (a taken port, a proxy rule, a bad spec) is an
    answer, and is not waited on.
    """
    # APIError first: docker-py derives it from requests' HTTPError, and it is Docker's answer.
    if isinstance(exc, APIError):
        return getattr(exc, "status_code", None) in _GATEWAY_STATUSES
    return isinstance(exc, requests.exceptions.RequestException)


def _await_start(client: Any, name: str, created: Any | None, began: float, exc: BaseException) -> Any:
    """The container under ``name`` once Docker has started it; raises when it did not.

    For a create or start whose call ended without Docker's answer: Docker goes
    on starting the container after the proxy or docker-py stopped waiting, and
    each published port slows the start (a node with 1,000 UDP ports took about
    51 s). Removing it then, as a refused start is, took down a node Docker was
    still bringing up. Looks until it runs, Docker reports the start failed, or
    START_SETTLE_SECONDS from the create call have passed.
    """
    logger.warning(
        "Docker did not answer the start of %s (%s); waiting up to %d s for it to come up",
        name,
        exc,
        START_SETTLE_SECONDS,
    )
    deadline = began + START_SETTLE_SECONDS
    while True:
        try:
            current = created if created is not None else client.containers.get(name)
            # Docker answers an inspect only once the start lets go of the container.
            current.reload()
        except NotFound:
            raise ContainerRuntimeError(
                t("err.orchestrator.gone_docker_did_not_start", name=name, exc=exc), 500
            ) from exc
        except Exception as poll_exc:  # noqa: BLE001 - not known yet; looked at again below
            logger.debug("Could not read %s while it starts: %s", name, poll_exc)
        else:
            attrs = current.attrs if isinstance(getattr(current, "attrs", None), dict) else {}
            state = attrs.get("State") if isinstance(attrs.get("State"), dict) else {}
            status = getattr(current, "status", "")
            if status == "running":
                logger.info("%s came up %.0f s after its create call", name, time.monotonic() - began)
                return current
            if status in ("exited", "dead") or (status == "created" and state.get("Error")):
                why = state.get("Error") or f"it is {status}"
                raise ContainerRuntimeError(t("err.orchestrator.did_not_start", name=name, why=why), 500) from exc
        if time.monotonic() >= deadline:
            # 500, not 504: the deploy is rolled back by the time this is answered,
            # and a 504 tells a caller the worker may still be at it (main keeps a
            # proxied copy's record on one).
            raise ContainerRuntimeError(
                t(
                    "err.orchestrator.not_running_s_after_docker",
                    name=name,
                    start_settle_seconds=START_SETTLE_SECONDS,
                    exc=exc,
                ),
                500,
            ) from exc
        time.sleep(_START_POLL_SECONDS)


from app.constants import EPHEMERAL_PORTS  # noqa: E402 - Linux's default ephemeral range


def _ephemeral_hint(reason: str, slug: str = "") -> str:
    """Why a taken UDP port in Linux's ephemeral range failed the start, and what to do.

    The setting to change and its default come from the service's catalog
    entry (``udp_port_range``); a service without one gets the general advice.
    """
    if "already" not in reason:
        return ""
    for port in re.findall(r":(\d+)/udp", reason):
        if EPHEMERAL_PORTS[0] <= int(port) <= EPHEMERAL_PORTS[1]:
            why = (
                f" UDP port {port} is in Linux's ephemeral range ({EPHEMERAL_PORTS[0]}-{EPHEMERAL_PORTS[1]}), where "
                "any program on the host can hold a port for a moment, and one taken port fails the whole start."
            )
            docker_conf = ((get_service(slug) if get_service and slug else None) or {}).get("docker") or {}
            rng = docker_conf.get("udp_port_range")
            key = str(rng.get("env") or "") if isinstance(rng, dict) else ""
            if not key:
                return why + f" Publish it on a port below {EPHEMERAL_PORTS[0]} instead."
            default = next(
                (str(v.get("default") or "") for v in docker_conf.get("env") or [] if v.get("key") == key), ""
            )
            shown = f" (the default is {default})" if default else ""
            return why + (
                f" Set {key} to a range below {EPHEMERAL_PORTS[0]}{shown} and forward that range on your router "
                "instead."
            )
    return ""


def _named_volumes(volumes: dict[str, Any] | list[str] | None) -> list[str]:
    """The named volumes (not host folders) a deploy mounts."""
    if not volumes:
        return []
    sources = [str(v).split(":", 1)[0] for v in volumes] if isinstance(volumes, list) else [str(v) for v in volumes]
    return [src for src in sources if src and not src.startswith("/")]


def _ensure_volumes(client: Any, volumes: dict[str, Any] | list[str] | None) -> None:
    """Create each named volume the deploy mounts, before any container is touched.

    Behind the proxy's owner isolation a container may only name a volume that
    exists and carries the owner label, and Docker's own create-on-first-use
    makes one without it. A volume made through the proxy gets the label; one
    an older release made without it (its migration has not run) is refused
    here, with the reason, while the running container is still running.
    """
    for vol in _named_volumes(volumes):
        try:
            client.volumes.get(vol)
        except NotFound:
            try:
                client.volumes.create(name=vol)
            except APIError as exc:
                # A proxy from an older compose file refuses the call, and has
                # no owner isolation either: Docker makes the volume with the
                # container, as it always did.
                if proxy_refusal(exc) is None:
                    raise
        except APIError as exc:
            refusal = proxy_refusal(exc)
            if refusal is None:
                raise
            raise ContainerRuntimeError(
                t("err.orchestrator.volume_not_made_worker_docker", vol=vol, refusal=refusal)
            ) from None


# The main process of an image built to boot like a machine. Almost always
# systemd, which needs a privileged container with the host's cgroup tree;
# under the capability drop every deploy gets here it exits 255 at once, with
# nothing in the logs, and Docker's restart policy starts it again forever.
# /sbin/init is BusyBox init on Alpine, which has no more business as PID 1 of
# an earner, so the path is refused without naming the implementation.
_INIT_SYSTEMS = frozenset(
    {"/sbin/init", "/usr/sbin/init", "/lib/systemd/systemd", "/usr/lib/systemd/systemd", "systemd"}
)


def _main_program(image_config: dict[str, Any], entrypoint: list[str] | None, command: str | None) -> str:
    """The first word of what the container runs as its main process.

    The catalog's entrypoint, when it declares one, replaces the image's; the
    request's command replaces the image's CMD but never its ENTRYPOINT.
    """
    if entrypoint:
        return entrypoint[0]
    if image_config.get("Entrypoint"):
        return str(image_config["Entrypoint"][0])
    if command and command.split():
        return command.split()[0]
    cmd = image_config.get("Cmd") or []
    return str(cmd[0]) if cmd else ""


def _boots_init_system(image_config: dict[str, Any], entrypoint: list[str] | None, command: str | None) -> bool:
    """True when the container would start an init system as PID 1."""
    return _main_program(image_config, entrypoint, command) in _INIT_SYSTEMS


# Small inits an image may start as its own main process. Each one already
# reaps orphans, and s6-overlay's /init (linuxserver images, and any custom
# service built on them) exits at once when it is not PID 1, so these images
# do not get Docker's init in front of them.
_OWN_INITS = frozenset({"tini", "tini-static", "dumb-init", "s6-svscan"})


def _brings_own_init(image_config: dict[str, Any], entrypoint: list[str] | None, command: str | None) -> bool:
    """True when the image starts an init of its own (s6-overlay, tini, dumb-init) as PID 1."""
    first = _main_program(image_config, entrypoint, command)
    return first == "/init" or first.rsplit("/", 1)[-1] in _OWN_INITS


def _refuse_init_image(
    image: str, image_config: dict[str, Any], entrypoint: list[str] | None, command: str | None
) -> None:
    """Fail the deploy of an image that boots an init system, before anything runs.

    Raised as a 409 like the network and runtime settings: the message says
    what to do instead.
    """
    if _boots_init_system(image_config, entrypoint, command):
        raise ContainerRuntimeError(t("err.orchestrator.runs_init_system_main_process", image=image))


def _parse_stop_timeout(value: Any) -> int:
    """Parse a stop_timeout value, returning 30 on invalid input."""
    try:
        timeout = int(value)
    except (TypeError, ValueError):
        return 30
    return timeout if timeout > 0 else 30


def _get_entrypoint(slug: str) -> list[str] | None:
    """The entrypoint override the catalog declares for ``slug``, if any.

    Read from the worker's OWN catalog, never from the deploy request: an
    entrypoint decides what runs as root inside the container, so the caller
    must not be able to choose it.
    """
    if not get_service:
        return None
    svc = get_service(slug)
    raw = (svc or {}).get("docker", {}).get("entrypoint")
    if isinstance(raw, list) and raw and all(isinstance(part, str) for part in raw):
        return list(raw)
    return None


def _get_init(slug: str) -> bool:
    """Whether the catalog allows Docker's init (tini) as PID 1 for ``slug``."""
    if not get_service:
        return True
    svc = get_service(slug)
    return ((svc or {}).get("docker") or {}).get("init") is not False


def _get_stop_timeout(slug: str) -> int:
    """Return the stop timeout from the catalog, or 30s default."""
    if get_service:
        svc = get_service(slug)
        if svc:
            return _parse_stop_timeout(svc.get("docker", {}).get("stop_timeout"))
    return 30


def fence_gated(slug: str) -> bool:
    """Whether this worker's own catalog starts ``slug`` only behind a confirmed fence."""
    if not get_service:
        return False
    return ((get_service(slug) or {}).get("docker") or {}).get("fence_gated") is True


def catalog_runtime(slug: str) -> str | None:
    """The runtime this worker's own catalog requires for ``slug``, if any."""
    if not get_service:
        return None
    runtime = ((get_service(slug) or {}).get("docker") or {}).get("runtime")
    return runtime.strip() if isinstance(runtime, str) and runtime.strip() else None


def device_link_limit_reason(svc: dict[str, Any] | None) -> str:
    """Explain the one-copy limit for services with a device ID in the env."""
    svc = svc or {}
    link = svc.get("device_link")
    if not isinstance(link, dict) or not (key := link.get("id_env")):
        return ""
    name = svc.get("name") or svc.get("slug") or "This service"
    variables = (svc.get("docker") or {}).get("env") or []
    label = next((var.get("label") or key for var in variables if var.get("key") == key), key)
    return t("api.knows_each_device_which_two", name=name, label=label)


#: Names of the fence-gated containers the owner stopped. Docker restarts none
#: of them (restart policy "no"), so the worker's guard starts each one that is
#: not running, except these: a Stop from the dashboard must stay a stop.
STOPPED_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".fence_gated_stopped")


def user_stopped() -> set[str]:
    try:
        with open(STOPPED_MARKER, encoding="utf-8") as fh:
            return {line.strip() for line in fh if line.strip()}
    except OSError:
        return set()


def _mark_stopped(name: str, stopped: bool, *, strict: bool = False) -> None:
    """Record or clear an owner's Stop. ``strict`` raises when it cannot be written.

    A Stop that is not recorded is undone by the guard's next pass, so Stop is
    strict. A Start or a deploy that cannot clear the record only leaves the
    node stopped, which is safe, so they log it.
    """
    names = user_stopped()
    if (name in names) == stopped:
        return
    names = names | {name} if stopped else names - {name}
    try:
        with open(STOPPED_MARKER, "w", encoding="utf-8") as fh:
            fh.write("".join(f"{n}\n" for n in sorted(names)))
    except OSError as exc:
        if strict:
            raise ContainerRuntimeError(t("err.orchestrator.not_stopped_stop_could_not", name=name, exc=exc)) from None
        logger.warning("Could not record that %s was %s: %s", name, "stopped" if stopped else "started", exc)


#: Fence-gated containers a failed deploy left that could not be removed. The
#: guard never starts one; the next deploy that succeeds clears it.
FAILED_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".fence_gated_failed")


#: The last mark the file could not take, by container name. A deploy that
#: worked must lift the mark even when /data cannot be written, or the guard
#: would keep stopping the node the owner just redeployed.
_FAILED_UNWRITTEN: dict[str, bool] = {}


def _read_failed() -> set[str]:
    """The failed marks on disk. No file is none; any other read error raises OSError."""
    try:
        with open(FAILED_MARKER, encoding="utf-8") as fh:
            return {line.strip() for line in fh if line.strip()}
    except FileNotFoundError:
        return set()


def _failed_on_disk() -> set[str]:
    try:
        return _read_failed()
    except OSError:
        return set()


class FailedMarksUnreadable(ContainerRuntimeError):
    """The failed marks are there but cannot be read: any fence-gated container may be one a failed deploy left."""

    def __init__(self) -> None:
        super().__init__(t("err.orchestrator.failed_marks_unreadable"), 503)


def deploy_failed() -> set[str]:
    """The container names a failed deploy holds stopped.

    Raises FailedMarksUnreadable when the file is there but cannot be read: an
    empty answer would let the guard start a half-written node.
    """
    try:
        names = _read_failed()
    except OSError as exc:
        logger.warning("Could not read the failed marks: %s", exc)
        raise FailedMarksUnreadable() from None
    for name, failed in _FAILED_UNWRITTEN.items():
        names = names | {name} if failed else names - {name}
    return names


def _mark_failed(name: str, failed: bool) -> None:
    try:
        names = _read_failed()
    except OSError as exc:
        # Never rewrite the file from a read that failed: that would drop every
        # other container's mark. This one is kept in this process instead.
        _FAILED_UNWRITTEN[name] = failed
        logger.warning("Could not read the failed marks, so %s's was kept in memory only: %s", name, exc)
        return
    if (name in names) == failed:
        _FAILED_UNWRITTEN.pop(name, None)
        return
    names = names | {name} if failed else names - {name}
    try:
        with open(FAILED_MARKER, "w", encoding="utf-8") as fh:
            fh.write("".join(f"{n}\n" for n in sorted(names)))
        _FAILED_UNWRITTEN.pop(name, None)
    except OSError as exc:
        _FAILED_UNWRITTEN[name] = failed
        logger.warning(
            "Could not record that the last deploy of %s %s: %s", name, "failed" if failed else "worked", exc
        )


def predates_fence(container: Any) -> bool:
    """A fence-gated service's container from 2.0.6 or earlier: on the host's network.

    Every Mysterium through 2.0.6 runs this way, and keeps running exactly as
    it is until its owner redeploys it: the guard neither stops nor starts it,
    and Start, Stop and Restart treat it as before. Drift and the isolation
    check flag it, and the redeploy moves it onto the fenced bridge.
    """
    attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
    host = attrs.get("HostConfig") if isinstance(attrs.get("HostConfig"), dict) else {}
    return str(host.get("NetworkMode") or "") == "host"


def _gated_container(slug: str, container: Any) -> bool:
    return fence_gated(slug) and not predates_fence(container)


def service_name(slug: str) -> str:
    """The catalog's display name for ``slug``, or the slug itself."""
    return str(((get_service(slug) if get_service else None) or {}).get("name") or slug)


#: The check period of an image update (app/image_updates.py SETTLE_SECONDS).
_IMAGE_UPDATE_SETTLE_SECONDS = 120


def _stop_wait_seconds(slug: str) -> float:
    """How long a Stop waits for a deploy of ``slug``: one that stops, starts and checks its container.

    A check that fails stops the new container cleanly too before the old one
    runs again (_roll_back), so the catalog's stop timeout counts twice.
    The dashboard gives a Stop this much and more (app/main.py
    _proxy_worker_command), so a Stop it gave up on is never carried out later.
    """
    return 60 + 2 * _get_stop_timeout(slug) + START_SETTLE_SECONDS + _IMAGE_UPDATE_SETTLE_SECONDS


def stop_service(slug: str, instance: int = 1) -> None:
    """Stop the container for a service."""
    # For a fence-gated service the container is looked up under the lock too: a
    # redeploy holds it while the old node sits renamed aside and the new one
    # starts, so a lookup made before would stop the old node, or one the
    # redeploy then removes, and leave the new node running.
    # Every Stop also waits for a deploy of the service that holds the route
    # lock, so it cannot land inside an image update's check period, which
    # would read the stop as a failure and start the old container again.
    # A deploy that holds it longer, such as one still pulling a big image, gets
    # the Stop refused: nothing is stopped after the dashboard stopped waiting.
    route = route_gate.deploying(slug)
    if not route.acquire(timeout=_stop_wait_seconds(slug)):
        raise ContainerRuntimeError(t("err.orchestrator.stop_waits_for_deploy", slug=slug), 409)
    try:
        with GATED_DEPLOY_LOCK if fence_gated(slug) else contextlib.nullcontext():
            container = _find_container(slug, instance)
            if _gated_container(slug, container):
                # Recorded before the stop, under the guard's lock: a guard pass that
                # read the records before this Stop would otherwise start it after.
                _mark_stopped(container.name, True, strict=True)
            container.stop(timeout=_get_stop_timeout(slug))
    finally:
        route.release()
    logger.info("Stopped container %s", container.name)


def _network_mode(container: Any) -> str:
    attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
    host = attrs.get("HostConfig") if isinstance(attrs.get("HostConfig"), dict) else {}
    return str(host.get("NetworkMode") or "")


def _require_route(container: Any, slug: str) -> None:
    """Refuse Start or Restart of a container that would run from this box's own IP when it must not.

    The same rule as a deploy (route_gate.check): a worker set to
    CASHPILOT_PROXIED_ONLY, or a service routed through a proxy here. A
    container created before either was set is held to it all the same.
    """
    route_gate.check(slug, _network_mode(container), _get_client())


def restart_service(slug: str, instance: int = 1) -> None:
    """Restart the container for a service."""
    # As a Stop does (stop_service): a restart inside an image update's check
    # period would read as a failure, so it waits for the deploy, for a bounded
    # time, before it claims the slug.
    route = route_gate.deploying(slug)
    if not route.acquire(timeout=_stop_wait_seconds(slug)):
        raise ContainerRuntimeError(t("err.orchestrator.restart_waits_for_deploy", slug=slug), 409)
    try:
        _restart_service(slug, instance)
    finally:
        route.release()


@_holds_slug("start")
def _restart_service(slug: str, instance: int) -> None:
    _refuse_mid_restore(slug, "start")
    container = _find_container(slug, instance)
    _require_route(container, slug)
    if _gated_container(slug, container):
        _require_startable(container, slug)
        _mark_stopped(container.name, False)
    container.restart(timeout=_get_stop_timeout(slug))
    logger.info("Restarted container %s", container.name)


#: The node identity a fence-gated container had before a redeploy replaced
#: it, one file per container name. The guard reads the new container's
#: identity until it matches, then deletes the file; a different identity
#: holds the node stopped (lan_fence.guard), since its data volume is not the
#: one it ran on.
IDENTITY_DIR = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".fence_gated_identity")


def read_node_identity(container: Any, slug: str) -> str | None:
    """The node's own identity from inside it (collector.node_read), or None.

    Mysterium answers its TequilAPI identity on the node's loopback; the
    command and the pattern are the catalog's, the same the earnings read uses.
    """
    svc = (get_service(slug) if get_service else None) or {}
    spec = (svc.get("collector") or {}).get("node_read") or {}
    command, pattern = spec.get("command"), spec.get("node")
    if not (isinstance(command, list) and command and isinstance(pattern, str)):
        return None
    try:
        code, output = container.exec_run(command)
        match = re.search(pattern, (output or b"").decode(errors="replace")) if code == 0 else None
    except Exception as exc:  # noqa: BLE001 - unknown, not different
        logger.debug("Could not read the identity of %s: %s", getattr(container, "name", "?"), exc)
        return None
    return match.group(1) if match else None


def _reads_identity(slug: str) -> bool:
    """Whether the catalog says how to read this service's node identity (collector.node_read)."""
    svc = (get_service(slug) if get_service else None) or {}
    spec = (svc.get("collector") or {}).get("node_read") or {}
    return isinstance(spec.get("command"), list) and bool(spec.get("command")) and isinstance(spec.get("node"), str)


def _identity_file(name: str) -> str:
    return os.path.join(IDENTITY_DIR, re.sub(r"[^A-Za-z0-9_.-]", "_", name))


#: Mismatch holds by container name, kept in memory as well as on disk: a hold
#: whose record could not be written must still hold, or the stopped node
#: would read as unchecked and the guard would start it again every pass.
_MISMATCH_HELD: dict[str, str] = {}


def _identity_snapshot(name: str) -> str | None:
    """The identity record exactly as it is, or None when there is none."""
    try:
        with open(_identity_file(name), encoding="utf-8") as fh:
            return fh.read()
    except OSError:
        return None


def _restore_identity(name: str, snapshot: str | None, held: str | None = None) -> None:
    """Put the identity record back as _identity_snapshot found it, and a hold kept only in memory."""
    path = _identity_file(name)
    try:
        if snapshot is None:
            if os.path.exists(path):
                os.remove(path)
        else:
            os.makedirs(IDENTITY_DIR, exist_ok=True)
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(snapshot)
    except OSError as exc:
        logger.warning("Could not restore the identity record of %s: %s", name, exc)
    word, _, reason = (snapshot or "").strip().partition(" ")
    if held is not None:
        _MISMATCH_HELD[name] = held
    elif word == "MISMATCH":
        _MISMATCH_HELD[name] = reason
    else:
        _MISMATCH_HELD.pop(name, None)


def _pending_identity(name: str) -> str | None:
    """The identity a replacement still has to match, or None (no record, or a held mismatch)."""
    try:
        with open(_identity_file(name), encoding="utf-8") as fh:
            recorded = fh.read().strip()
    except OSError:
        return None
    return None if not recorded or recorded.startswith("MISMATCH ") else recorded


def _remember_identity(name: str, identity: str | None) -> None:
    if not str(identity or "").startswith("MISMATCH "):
        # A deploy rewrites the record: the owner's way out of a hold.
        _MISMATCH_HELD.pop(name, None)
    path = _identity_file(name)
    try:
        if identity:
            os.makedirs(IDENTITY_DIR, exist_ok=True)
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(identity)
        elif os.path.exists(path):
            os.remove(path)
    except OSError as exc:
        logger.warning("Could not record the identity of %s: %s", name, exc)


#: The English a mismatch record holds (reason.identity.mismatch), read back for its two identities.
_MISMATCH_TEXT = re.compile(
    r"its identity is (?P<current>\S+), not (?P<expected>\S+) as before the redeploy, so it is not running on the "
    r"data volume that holds its keystore\. It stays stopped: restore that volume, then redeploy"
)


def identity_problem(container: Any) -> str | None:
    """Why a fence-gated node must stop: a different identity than before its redeploy.

    None while there is nothing to compare (no record, or the node not
    answering yet) and once it matches, when the record is deleted.
    """
    if held_reason := _MISMATCH_HELD.get(container.name):
        return held_reason
    path = _identity_file(container.name)
    try:
        with open(path, encoding="utf-8") as fh:
            expected = fh.read().strip()
    except OSError:
        return None
    held, _, rest = expected.partition(" ")
    if held == "MISMATCH":
        # Sticky until the next deploy rewrites the record: a stopped node
        # reads no identity, and must not be started again because of that.
        # The record keeps the English, as older releases wrote it; the two
        # identities in it are read back so the UI can word it.
        if m := _MISMATCH_TEXT.fullmatch(rest):
            return Reason("reason.identity.mismatch", current=m["current"], expected=m["expected"])
        return rest
    if getattr(container, "status", "") != "running":
        return None
    slug = str((getattr(container, "labels", None) or {}).get(LABEL_SERVICE) or "")
    current = read_node_identity(container, slug)
    if current is None:
        return None
    if current.lower() == expected.lower():
        _remember_identity(container.name, None)
        logger.info("%s kept its identity %s across the redeploy", container.name, current)
        return None
    reason = Reason("reason.identity.mismatch", current=current, expected=expected)
    _MISMATCH_HELD[container.name] = reason
    _remember_identity(container.name, f"MISMATCH {reason}")
    return reason


def _require_fence(slug: str) -> None:
    """Refuse to start a fence-gated service unless the fence is confirmed now.

    Raises ContainerNetworkError with the reason. Outside ``on`` mode there is
    no fence of ours to wait for: the operator's network carries their own
    rules, and ``off`` or ``legacy`` was the owner's choice.
    """
    from app import lan_fence

    problem = lan_fence.fence_problem(_get_client(), service_name(slug))
    if problem:
        raise ContainerNetworkError(t("err.orchestrator.not_started", slug=slug, problem=say(problem)))


def _require_startable(container: Any, slug: str) -> None:
    """Refuse Start or Restart of an existing fence-gated container the guard would stop.

    The fence first, then what the guard also holds against the container
    itself: its shape (host network, privileged, a capability, an image or a
    restart policy the catalog does not give it) and a different identity
    than before its last redeploy. Without this the dashboard reported it
    started, and it ran until the guard's next pass stopped it again.
    """
    from app import lan_fence

    _require_fence(slug)
    try:
        mode = lan_fence.resolve_mode(_get_client())
    except RuntimeError as exc:
        raise ContainerNetworkError(
            t("err.orchestrator.not_started_isolation_mode_could", slug=slug, exc=exc)
        ) from None
    problem = (
        (lan_fence.FAILED_DEPLOY if getattr(container, "name", None) in deploy_failed() else None)
        or gated_spec_problem(container, mode)
        or identity_problem(container)
    )
    if problem:
        raise ContainerNetworkError(t("err.orchestrator.not_started", slug=slug, problem=say(problem)))


def gated_spec_problem(container: Any, mode: str | None = None) -> str | None:
    """Why a fence-gated container must not run as it is, or None.

    Read from the live container, so a container someone recreated by hand, or
    a worker of an older release made, is judged on what it is: on the host
    network, privileged, with a capability its catalog entry does not grant,
    started by Docker on its own, or on an image other than the pinned one.
    """
    labels = getattr(container, "labels", None) or {}
    slug = str(labels.get(LABEL_SERVICE) or "")
    svc = (get_service(slug) if get_service else None) or {}
    docker_conf = svc.get("docker") or {}
    attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
    host = attrs.get("HostConfig") if isinstance(attrs.get("HostConfig"), dict) else {}
    config = attrs.get("Config") if isinstance(attrs.get("Config"), dict) else {}
    network_mode = str(host.get("NetworkMode") or "")
    if network_mode == "host":
        return Reason("reason.spec.host_network")
    if host.get("Privileged"):
        return Reason("reason.spec.privileged")
    want_caps = {str(c).upper().removeprefix("CAP_") for c in docker_conf.get("cap_add") or []}
    have_caps = {str(c).upper().removeprefix("CAP_") for c in host.get("CapAdd") or []}
    if extra := sorted(have_caps - want_caps):
        return Reason("reason.spec.extra_caps", caps=", ".join(extra))
    policy = str((host.get("RestartPolicy") or {}).get("Name") or "no")
    if policy != "no":
        return Reason("reason.spec.restart_policy", policy=policy)
    pinned = {docker_conf.get("image")} | set((docker_conf.get("image_by_arch") or {}).values())
    pinned -= {None, ""}
    if pinned and str(config.get("Image") or "") not in pinned:
        if not config.get("Image"):
            return Reason("reason.spec.unknown_image")
        return Reason("reason.spec.image", image=config["Image"])
    from app import lan_fence

    if mode == lan_fence.MODE_ON and network_mode != lan_fence.NETWORK_NAME:
        return Reason("reason.spec.not_on_fence", network=lan_fence.NETWORK_NAME)
    if mode == lan_fence.MODE_OPERATOR and network_mode != _CONTAINER_NETWORK:
        return Reason("reason.spec.not_on_operator", network=_CONTAINER_NETWORK)
    if mode in (lan_fence.MODE_ON, lan_fence.MODE_OPERATOR):
        settings = attrs.get("NetworkSettings") if isinstance(attrs.get("NetworkSettings"), dict) else {}
        attached = settings.get("Networks") if isinstance(settings.get("Networks"), dict) else {}
        if network_mode not in attached:
            return Reason("reason.spec.not_attached", network=network_mode)
        if extra := sorted(set(attached) - {network_mode}):
            return Reason("reason.spec.also_attached", networks=", ".join(extra))
        bindings = host.get("PortBindings") if isinstance(host.get("PortBindings"), dict) else {}
        ui = docker_conf.get("ui_port")
        if isinstance(ui, dict) and f"{ui.get('port')}/tcp" not in bindings:
            return Reason("reason.spec.no_ui_port", port=ui.get("port"))
        rng = docker_conf.get("udp_port_range")
        if isinstance(rng, dict):
            wanted = _env_port_range(config, str(rng.get("env") or ""))
            if wanted is None and not any(k.endswith("/udp") for k in bindings):
                return Reason("reason.spec.no_udp")
            if wanted is not None:
                missing = [p for p in range(wanted[0], wanted[1] + 1) if f"{p}/udp" not in bindings]
                if missing:
                    return Reason(
                        "reason.spec.udp_missing",
                        port=missing[0],
                        more=len(missing) - 1,
                        start=wanted[0],
                        end=wanted[1],
                    )
    return None


def _env_port_range(config: dict[str, Any], key: str) -> tuple[int, int] | None:
    """The start:end range the container's own env sets in ``key``, or None when it sets none it can read."""
    if not key:
        return None
    for entry in config.get("Env") or []:
        name, _, value = str(entry).partition("=")
        if name == key:
            m = re.fullmatch(r"\s*(\d{1,5}):(\d{1,5})\s*", value)
            if m and int(m[1]) <= int(m[2]) <= 65535:
                return int(m[1]), int(m[2])
            return None
    return None


def _keep_live_mounts(
    old: Any,
    volumes: dict[str, dict[str, str]] | None,
    moved_mounts: list[str] | None = None,
    keep_targets: set[str] | None = None,
) -> tuple[dict[str, dict[str, str]] | list[str] | None, list[dict[str, str]]]:
    """Where a running container keeps its data is a fact; the spec is a guess.

    A deploy that replaces a container mounts, at every target the two have in
    common, what the container has mounted NOW. Otherwise a container whose data
    lives somewhere the spec does not know about — created or edited by hand,
    deployed before specs were recorded, or described by a record that belongs
    to another worker — comes back on the catalog's volume. For mysterium, storj
    and every service that keeps an identity on disk, that is a different node:
    seen live, a redeploy moved a node from its bind-mounted directory onto the
    ``mysterium-data`` volume and it came up with another identity.

    Two limits. A target in ``moved_mounts`` is left to the spec: the operator
    typed a new path for it on this deploy, so the move is what they asked for.
    And when ``keep_targets`` is given, only those targets are kept — the worker
    passes the ones its own catalog declares for the slug, because the kept
    source is not re-checked against the bind-path rules and the spec's targets
    are caller-supplied.

    A target whose host side has no path variable (mysterium's) can never be in
    ``moved_mounts``, so the dashboard cannot move it: that is intended, and the
    way to move such a mount is to recreate the container by hand.

    A mount that was read-only stays read-only. When anything is kept the result
    is a list of ``source:target:mode`` strings rather than a dict keyed by
    source: two targets can share one source (a directory mounted twice, or a
    kept source that equals another requested one), and a dict would silently
    drop one of them — bringing that target up empty, which is the very loss
    this exists to prevent.
    """
    if not volumes:
        return volumes, []
    moved = {_norm_mount(target) for target in moved_mounts or []}
    allowed = None if keep_targets is None else {_norm_mount(target) for target in keep_targets}
    live: dict[str, tuple[str, bool]] = {}
    for mount in (getattr(old, "attrs", None) or {}).get("Mounts") or []:
        source = mount.get("Name") if mount.get("Type") == "volume" else mount.get("Source")
        if source and mount.get("Destination"):
            live[_norm_mount(mount["Destination"])] = (source, mount.get("RW") is False)

    binds: list[str] = []
    kept: list[dict[str, str]] = []
    for host, spec in volumes.items():
        bind = str((spec or {}).get("bind") or "")
        mode = str((spec or {}).get("mode") or "rw")
        target = _norm_mount(bind)
        source, read_only = live.get(target, ("", False))
        keepable = bool(source) and target not in moved and (allowed is None or target in allowed)
        # Same source but read-only now and read-write in the spec is a change
        # too: the replacement could write to data that was protected.
        if keepable and (source != host or (read_only and mode != "ro")):
            binds.append(f"{source}:{bind}:{'ro' if read_only else mode}")
            kept.append(
                {"target": target, "kept": source if source != host else f"{source} (read-only)", "requested": host}
            )
        else:
            binds.append(f"{host}:{bind}:{mode}")
    if not kept:
        return volumes, []
    return binds, kept


def _remove_container(container: Any, slug: str) -> None:
    """Force-remove a container of ``slug``; a custom service's anonymous volumes go with it.

    Only for a custom service (a ``custom-`` slug, which catalog._validate
    refuses for any catalog entry). An image that declares VOLUME and has no
    data path gets a fresh anonymous volume with every container, and nothing
    ever mounts the old one again (_catalog_volume_targets keeps no mount for a
    custom slug), so without ``v`` each redeploy or scale-down leaves one
    behind. Docker's ``v`` removes anonymous volumes only, never a named one,
    so the data path (cashpilot-custom-<name>-data) stays. A catalog service is
    removed exactly as before: its data is never touched here.
    """
    volume = secret_env.volume_of(container)
    if slug.startswith("custom-"):
        container.remove(force=True, v=True)
    else:
        container.remove(force=True)
    secret_env.remove_volume(getattr(container, "client", None) or _get_client(), volume)


def _norm_mount(path: str) -> str:
    """Normalise a container mount path for comparison.

    Only a trailing slash is stripped (root "/" is left alone). Docker reports
    destinations without one, but a hand-written catalog entry might include it,
    and an exact-string mismatch on this comparison fails OPEN on the only
    irreversible operation in the codebase.
    """
    return path.rstrip("/") or "/"


class CriticalVolumeError(Exception):
    """Raised when a delete would destroy state the catalog marks irreplaceable.

    Carries the blocked mounts so the caller can tell the operator exactly what
    would have been lost, rather than just refusing.
    """

    def __init__(
        self,
        slug: str,
        blocked: list[dict[str, str]],
        critical_set: str = "",
        changed: bool = False,
        unreadable: bool = False,
    ) -> None:
        self.slug = slug
        self.blocked = blocked
        # What the owner's approval must name to delete these (critical_set).
        self.critical_set = critical_set
        targets = ", ".join(b["target"] for b in blocked) or "none now"
        if unreadable:
            super().__init__(
                f"Docker did not say when it made the critical volume(s) of {slug} ({targets}), or made one in "
                "the last 2 seconds, so the worker cannot tell they are the ones you confirmed. Nothing was "
                "removed. Try again."
            )
        elif changed:
            super().__init__(
                f"The critical data of {slug} changed since you confirmed its delete (critical volume(s) now: "
                f"{targets}). Nothing was removed. Review it and confirm again."
            )
        else:
            super().__init__(f"Refusing to delete critical volume(s) for {slug}: {targets}")


#: Docker gives CreatedAt to the second, so a volume removed and made again
#: under its name within the second the first one was made reads the same time.
#: A time younger than this binds nothing (_volume_created): a replacement the
#: review could not tell apart would have to be made in that second, after the
#: read, so the owner's review and the delete wait until it has passed.
_CREATED_BINDS_AFTER_S = 2


def _volume_created(client: Any, name: str) -> str | None:
    """When Docker made the volume ``name`` (its CreatedAt): "" when no volume has the name, None when not known.

    A time less than _CREATED_BINDS_AFTER_S old is not known either: another
    volume made under the name in the same second would read the same.
    """
    try:
        value = (getattr(client.volumes.get(name), "attrs", None) or {}).get("CreatedAt")
    except NotFound:
        return ""
    except Exception:  # noqa: BLE001 - not known
        return None
    if not (isinstance(value, str) and value):
        return None
    try:
        made = datetime.fromisoformat(value)
    except ValueError:
        return value  # Docker gives RFC 3339; another form is compared as it is.
    if made.tzinfo is not None and (datetime.now(UTC) - made).total_seconds() < _CREATED_BINDS_AFTER_S:
        return None
    return value


def _critical_entries(blocked: list[dict[str, str]]) -> dict[str, str | None]:
    """Each volume of ``blocked`` with the time Docker created it ("" when gone), None where that cannot be read."""
    if not blocked:
        return {}
    try:
        client: Any = _get_client()
    except Exception:  # noqa: BLE001 - no time can be read
        client = None
    return {
        entry["volume"]: _volume_created(client, entry["volume"]) if client is not None else None for entry in blocked
    }


def _entries_set(entries: dict[str, str | None]) -> str:
    # "?" for a time not known: shown to the owner, and the delete refuses it.
    return ",".join(sorted(f"{name}@{'?' if created is None else created}" for name, created in entries.items()))


def critical_set(blocked: list[dict[str, str]]) -> str:
    """The critical volumes of ``blocked`` as the string an owner's approval of their delete binds.

    Each volume's name with the time Docker created it, sorted: Docker keeps no
    other identity for a volume, so one removed and made again under the name
    since the owner's review reads differently. A volume that is gone reads
    with no time, so one made under the name since reads differently too. A
    time that cannot be read is "?", and the delete then refuses
    (_remove_service): the same unknown on both sides would bind nothing.
    """
    return _entries_set(_critical_entries(blocked))


def _critical_volume_targets(slug: str) -> dict[str, str] | None:
    """Look up critical mounts, returning None when it cannot be determined.

    The worker image ships the catalog, but a trimmed build might not. Import
    failure is treated as "unknown", which the caller refuses on, so a missing
    catalog can never quietly permit an irreversible delete.
    """
    if critical_volume_targets is None:
        return None
    try:
        return critical_volume_targets(slug)
    except Exception:  # pragma: no cover - defensive
        logger.exception("Could not resolve critical volumes for %s", slug)
        return None


# ---------------------------------------------------------------------------
# Critical volumes stay with their own service
#
# A critical volume (``critical_volumes`` in a service's YAML) holds a wallet or
# a node identity. Any container that mounts it can read it or replace it, so
# the worker lets only that service's own containers mount it, and only on the
# catalog's image unless the owner confirmed another with their password
# (app/step_up.py, checked in app/worker_api.py). Which volumes count comes from
# the YAML, never from a list of names here.
# ---------------------------------------------------------------------------


class CriticalMountError(ContainerRuntimeError):
    """A container would mount another service's critical volume. Always 403."""

    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=403)


def critical_slugs() -> dict[str, set[str]]:
    """slug -> the container paths its YAML marks critical, for every service that marks any."""
    if get_services is None:
        return {}
    found: dict[str, set[str]] = {}
    for svc in get_services():
        entries = (svc.get("docker") or {}).get("critical_volumes") or []
        targets = {_norm_mount(str(e["target"])) for e in entries if isinstance(e, dict) and e.get("target")}
        if targets and svc.get("slug"):
            found[str(svc["slug"])] = targets
    return found


def _catalog_critical_named_volumes(critical: dict[str, set[str]]) -> dict[str, str]:
    """Named volume -> owning slug, from the YAML's own ``volumes`` lines.

    Only literal names count. A ``${VAR}`` source is a host folder the operator
    picks at deploy time; the running container says where it is (see
    critical_sources).
    """
    owners: dict[str, str] = {}
    for svc in get_services() if get_services is not None else []:
        slug = svc.get("slug")
        if slug not in critical:
            continue
        for mapping in (svc.get("docker") or {}).get("volumes") or []:
            parts = str(mapping).split(":")
            if len(parts) < 2 or _norm_mount(parts[1]) not in critical[slug]:
                continue
            source = parts[0]
            if source and not source.startswith(("/", "$", ".", "~")):
                owners[source] = slug
    return owners


def critical_sources(client: Any = None) -> tuple[dict[str, set[str]], dict[str, set[str]]]:
    """Where critical state lives on this host: (named volume -> slugs, host folder -> slugs).

    The catalog's named volumes, plus what each critical service's containers
    have mounted at a critical path right now: a bind-mounted Storj identity, a
    node moved off its catalog volume by hand. A folder or volume is learned
    only while a container of its service exists; one left behind by a removed
    container is no longer known to be critical.

    Every owner of a key is kept: host_path_key folds case, so on a
    case-sensitive host ``/mnt/user/Wallet`` and ``/mnt/user/wallet`` can be two
    services' folders under one key, and keeping only the first would let the
    first service mount the second's.

    Raises DockerException when the containers cannot be listed: the caller
    refuses rather than guess.
    """
    critical = critical_slugs()
    named: dict[str, set[str]] = {name: {slug} for name, slug in _catalog_critical_named_volumes(critical).items()}
    binds: dict[str, set[str]] = {}
    if not critical:
        return named, binds
    client = client or _get_client()
    for container in client.containers.list(all=True, filters={"label": f"{LABEL_MANAGED}=true"}):
        labels = getattr(container, "labels", None)
        slug = labels.get(LABEL_SERVICE) if isinstance(labels, dict) else None
        if slug not in critical:
            continue
        attrs = getattr(container, "attrs", None)
        mounts = attrs.get("Mounts") if isinstance(attrs, dict) else None
        for mount in mounts if isinstance(mounts, list) else []:
            if not isinstance(mount, dict) or _norm_mount(str(mount.get("Destination") or "")) not in critical[slug]:
                continue
            if mount.get("Type") == "volume" and mount.get("Name"):
                named.setdefault(str(mount["Name"]), set()).add(slug)
            elif mount.get("Type") == "bind" and str(mount.get("Source") or "").startswith("/"):
                binds.setdefault(host_path_key(str(mount["Source"])), set()).add(slug)
    return named, binds


def host_path_key(path: str) -> str:
    """One spelling per host folder, for comparing a requested bind with a known folder.

    ``os.path.normpath`` alone keeps exactly two leading slashes on POSIX, so
    ``//mnt/user/node`` would not equal ``/mnt/user/node`` although the kernel
    mounts the same folder. Every leading slash collapses to one, then ``.``,
    ``..`` and trailing slashes go. Case is folded too: a host on a
    case-insensitive filesystem mounts ``/Mnt/User/Node`` as the same folder,
    and on a case-sensitive one the only cost is a refusal of a lookalike name.
    Only for deny checks: folding case would widen an allow list.
    """
    return os.path.normpath("/" + path.lstrip("/")).casefold()


def _mount_sources(volumes: Any) -> list[str]:
    """The host side of each mount, from a spec dict or a ``source:target:mode`` list."""
    if isinstance(volumes, dict):
        return [str(source) for source in volumes]
    if isinstance(volumes, list):
        return [str(entry).split(":", 1)[0] for entry in volumes]
    return []


#: A proxied copy's own volume: the original's name, then -p<proxy id>.
_COPY_VOLUME_RE = re.compile(r"(.+)-p[0-9]+")


def critical_mount_conflicts(slug: str, volumes: Any, client: Any = None) -> list[tuple[str, str]]:
    """(source, owning slug) for each mount in ``volumes`` that holds another service's critical state.

    A host folder conflicts when it is a critical folder, lies inside one, or
    contains one: binding a parent hands over everything under it. Folders are
    compared as written, after host_path_key; a symlink to a critical folder is
    not seen here (the worker cannot see the host's filesystem).
    """
    sources = _mount_sources(volumes)
    if not sources:
        return []
    named, binds = critical_sources(client)
    found: list[tuple[str, str]] = []
    for source in sources:
        if not source.startswith("/"):
            # A proxied copy's own volume (<volume>-p<proxy id>, app/proxies.copy_volumes)
            # belongs to the service whose volume it copies, by its name alone: it
            # stays that service's after the copy's container is gone.
            copied = _COPY_VOLUME_RE.fullmatch(source)
            owners = named.get(source) or (named.get(copied.group(1), set()) if copied else set())
            others = sorted(owners - {slug})
            if others:
                found.append((source, others[0]))
            continue
        path = host_path_key(source)
        for folder, owners in binds.items():
            others = sorted(owners - {slug})
            if not others:
                continue
            if path == folder or path.startswith(folder.rstrip("/") + "/") or folder.startswith(path.rstrip("/") + "/"):
                found.append((source, others[0]))
                break
    return found


def refuse_critical_mounts(slug: str, volumes: Any, client: Any = None) -> None:
    """Raise CriticalMountError when ``volumes`` reaches another service's critical state."""
    conflicts = critical_mount_conflicts(slug, volumes, client)
    if conflicts:
        what = ", ".join(f"{source} ({owner})" for source, owner in conflicts)
        raise CriticalMountError(t("err.orchestrator.cannot_mount_holds_another_service", slug=slug, what=what))


_DEFAULT_REGISTRIES = ("docker.io/", "index.docker.io/", "registry-1.docker.io/")


def _split_image(ref: str) -> tuple[str, str, str]:
    """(repository, tag, digest) of an image reference; tag and digest may be ""."""
    ref = ref.strip()
    digest = ""
    if "@" in ref:
        ref, digest = ref.split("@", 1)
    tag = ""
    slash = ref.rfind("/")
    colon = ref.rfind(":")
    if colon > slash:
        ref, tag = ref[:colon], ref[colon + 1 :]
    repo = ref.lower()
    for prefix in _DEFAULT_REGISTRIES:
        if repo.startswith(prefix):
            repo = repo[len(prefix) :]
            break
    repo = repo.removeprefix("library/")
    return repo, tag, digest.lower()


def catalog_image_matches(slug: str, image: str) -> bool:
    """Whether ``image`` is the image this worker's catalog runs ``slug`` on.

    Same repository, and the same tag and digest wherever the catalog pins one:
    an untagged catalog image (``storjlabs/storagenode``) accepts any tag of that
    repository, a pinned one only itself. Any build in ``image_by_arch`` counts.
    """
    docker_conf = ((get_service(slug) if get_service is not None else None) or {}).get("docker") or {}
    candidates = [docker_conf.get("image")] + list((docker_conf.get("image_by_arch") or {}).values())
    repo, tag, digest = _split_image(str(image or ""))
    for candidate in candidates:
        if not isinstance(candidate, str) or not candidate.strip():
            continue
        c_repo, c_tag, c_digest = _split_image(candidate)
        if repo == c_repo and (not c_tag or tag == c_tag) and (not c_digest or digest == c_digest):
            return True
    return False


def gpu_grant_for_deploy(slug: str | None, image: str, instance: int) -> dict[str, Any] | None:
    """Allow a GPU only for the pinned catalog image and only on the first copy."""
    grant = gpu.grant(slug)
    if not slug or not grant:
        return None
    if instance != 1:
        raise ContainerRuntimeError(t("err.orchestrator.uses_machine_s_gpu_can", slug=service_name(slug)), 400)
    if not catalog_image_matches(slug, image):
        raise ContainerRuntimeError(
            t("err.orchestrator.uses_machine_s_gpu_runs", slug=service_name(slug)),
            403,
        )
    return grant


def catalog_command_tokens(template: str, env: dict[str, Any]) -> list[str]:
    """The arguments the catalog's command becomes once its ``${VAR}`` are filled from ``env``.

    Split the template before substitution so each value stays in the intended
    argument, including values that contain spaces, quotes or backslashes.
    """
    return [
        re.sub(r"\$\{(\w+)\}", lambda m: str(env.get(m.group(1), m.group(0))), token) for token in shlex.split(template)
    ]


def filled_catalog_command(template: str | None, env: dict[str, Any]) -> str | None:
    """Fill a command template and quote each argument for Docker's string API."""
    if not template or "${" not in template:
        return template or None
    return shlex.join(catalog_command_tokens(template, env))


def critical_spec_deviations(
    slug: str, image: str, command: str | None, env: dict[str, Any] | None, volumes: Any
) -> list[str]:
    """How a deploy of ``slug`` differs from what this worker's catalog runs; [] when it does not.

    Only for a service with critical volumes: whatever runs in its container can
    read or replace its wallet or identity. So the image, the command, the env
    keys and the mount targets must be the catalog's, or the owner must have
    confirmed the difference with their password (app/step_up.py). Each of
    these alone is enough to take the wallet with the catalog's own image: a
    shell as the command, ``LD_PRELOAD`` or an import variable in the env, a
    volume of the caller's mounted over the image's binaries. Env values are
    the operator's settings and are not compared, except where they land on the
    command line (see catalog_command_tokens).
    """
    docker_conf = ((get_service(slug) if get_service is not None else None) or {}).get("docker") or {}
    found: list[str] = []
    if not catalog_image_matches(slug, image):
        pinned = str(docker_conf.get("image") or "")
        if _split_image(pinned)[0] == _split_image(str(image or ""))[0]:
            found.append(
                f"the image {image} is not the {pinned} this worker's catalog pins. If the UI was updated and "
                "this worker was not, update the worker"
            )
        else:
            found.append(f"the image {image} is not the catalog's")
    template = str(docker_conf.get("command") or "")
    try:
        expected = catalog_command_tokens(template, env or {}) if template else []
        sent = shlex.split(command) if command else []
    except ValueError:
        expected, sent = [], ["<unparseable>"]
    if sent != expected:
        found.append("the command is not the catalog's")
    declared = {str(var.get("key")) for var in docker_conf.get("env") or [] if isinstance(var, dict)}
    if extra := sorted(set(env or {}) - declared):
        found.append(f"the env sets {', '.join(extra)}, which the catalog does not declare")
    targets = {_norm_mount(str(m).split(":")[1]) for m in docker_conf.get("volumes") or [] if ":" in str(m)}
    mounted = (
        [str((m or {}).get("bind") or "") for m in volumes.values()]
        if isinstance(volumes, dict)
        else [str(entry).split(":")[1] if ":" in str(entry) else "" for entry in volumes or []]
    )
    if strange := sorted({_norm_mount(mount_path) for mount_path in mounted} - targets):
        found.append(f"it mounts {', '.join(strange)}, which the catalog does not")
    return found


#: The largest state ``read_critical_state`` will hold in memory. Node identities,
#: keystores and wallets are kilobytes to a few megabytes; anything near this is a
#: storage directory, which is not something to carry in one HTTP response. The
#: bundle is held several times over on its way out (chunks, payload, ciphertext,
#: base64, JSON), so the peak is a multiple of this.
MAX_BACKUP_BYTES = 64 * 1024 * 1024


def state_id(container: Any, targets: dict[str, str] | list[str] | None, client: Any = None) -> str | None:
    """A short fingerprint of WHERE a service's irreplaceable state lives.

    Built from each critical mount's type and source, plus a named volume's
    creation time (the replaced volume's, for one the owner migration moved). It changes when the state can have changed under the user:
    the volume was removed and made again (same name, new creation time), the
    service now points at another volume or host path, or the state sits in the
    container's own layer and the container was replaced. It does NOT change
    when a container is recreated over the same volume, which every image
    update does, so a confirmed backup survives updates.

    Never reads the files: the fingerprint is metadata only, cheap enough for
    every heartbeat and free of key material. A change made inside the same
    volume (a new identity generated in place) is not seen; the UI's time limit
    covers that. None when the service declares nothing critical.
    """
    if not targets:
        return None
    mounts = {
        str(m.get("Destination") or "").rstrip("/"): m
        for m in ((getattr(container, "attrs", None) or {}).get("Mounts") or [])
        if isinstance(m, dict)
    }
    parts: list[str] = []
    for target in sorted(str(mount_path).rstrip("/") for mount_path in targets):
        mount = mounts.get(target)
        if mount is None:
            # Not mounted: the state lives in the container itself and dies
            # with it, so the container IS its identity.
            parts.append(f"{target}|container|{getattr(container, 'id', '')}")
            continue
        kind = str(mount.get("Type") or "")
        if kind == "volume":
            name = str(mount.get("Name") or "")
            created = ""
            try:
                attrs = (client or _get_client()).volumes.get(name).attrs or {}
                # The owner migration copies a volume's data onto a new one of the
                # same name and keeps the old creation time in this label.
                created = str((attrs.get("Labels") or {}).get(LABEL_STATE_CREATED) or attrs.get("CreatedAt") or "")
            except Exception as exc:  # noqa: BLE001 - unknown, not a change
                logger.debug("Could not read volume %s for the state fingerprint: %s", name, exc)
                return None
            parts.append(f"{target}|volume|{name}|{created}")
        else:
            parts.append(f"{target}|{kind}|{mount.get('Source') or ''}")
    return hashlib.sha256("\n".join(parts).encode("utf-8")).hexdigest()[:16]


def _state_id_entry(container: Any, slug: str, client: Any) -> dict[str, str]:
    """``{"state_id": ...}`` for a service with critical volumes, else nothing."""
    if critical_volume_targets is None:
        return {}
    try:
        targets = critical_volume_targets(slug)
    except Exception:  # noqa: BLE001 - pragma: no cover - defensive
        return {}
    found = state_id(container, targets, client) if targets else None
    return {"state_id": found} if found else {}


@_holds_slug("backup")
def read_critical_state(slug: str) -> tuple[bytes, list[str], str | None]:
    """Read a service's irreplaceable state as a deterministic tar archive.

    Returns ``(tar_bytes, targets, state_id)``. The fingerprint (state_id) is
    taken from the same container, before it is unpaused and while this call
    holds the slug, so it names the volume the archive came from: one read
    later could name a volume that replaced it meanwhile. Only the mounts the catalog marks
    ``critical_volumes`` are read — never the whole container. That list is the
    same inventory the delete guard refuses on, so "what is irreplaceable" has
    one definition rather than two that can drift apart.

    The container is PAUSED for the duration when it is running. A keystore or
    sqlite file copied while it is being written produces a backup that opens
    perfectly and restores a corrupt node — the worst possible outcome, because
    it fails only when it is finally needed. Pause is used rather than stop so a
    node does not lose its uptime score for a backup.

    Refused while a restore of the service writes, or after one left its data
    half-written (_refuse_mid_restore): that file would hold half a node.
    """
    targets = _critical_volume_targets(slug)
    if not targets:
        raise ValueError(t("err.orchestrator.declares_no_critical_volumes_there", slug=slug))
    _refuse_mid_restore(slug, "backup")
    # A deploy holds the route lock, an image update through its check period: a
    # backup would pause the new container there, which reads as a failed build.
    # Held to the unpause, so a deploy cannot start while the container is paused.
    route = route_gate.deploying(slug)
    if not route.acquire(blocking=False):
        raise ContainerRuntimeError(t("err.orchestrator.backup_waits_for_deploy", slug=slug), 409)
    try:
        return _read_critical_state(slug, targets)
    finally:
        route.release()


def _read_critical_state(slug: str, targets: Any) -> tuple[bytes, list[str], str | None]:
    """read_critical_state's read, under the route lock of ``slug``."""
    container = _find_container(slug)
    was_running = container.status == "running"
    chunks: list[bytes] = []
    read: list[str] = []
    size = 0

    if was_running:
        container.pause()
    read_failure: BaseException | None = None
    fingerprint: str | None = None
    try:
        for target in sorted(targets):
            stream, _stat = container.get_archive(target)
            try:
                for chunk in stream:
                    size += len(chunk)
                    if size > MAX_BACKUP_BYTES:
                        # Storj and Sia mark their whole storage directory critical.
                        # Reading terabytes into memory, with the node paused, would
                        # take the worker and the node down for nothing.
                        raise ValueError(
                            t(
                                "err.orchestrator.s_state_larger_than_mb",
                                slug=slug,
                                value=MAX_BACKUP_BYTES // (1024 * 1024),
                                target=target,
                            )
                        )
                    chunks.append(chunk)
            finally:
                # Close it before the unpause below. An archive stream left open
                # (the raise above keeps it alive through the traceback) holds the
                # container, so Docker never answers the unpause: the earner stays
                # PAUSED and earns nothing. Proven on Docker 29.5: unpause timed
                # out with the stream open, returned at once once it was closed.
                close = getattr(stream, "close", None)
                if callable(close):
                    close()
            read.append(target)
        try:
            fingerprint = state_id(container, targets)
        except Exception as exc:  # noqa: BLE001 - unknown is fine: the UI falls back to a time limit
            logger.info("Could not fingerprint %s's state during a backup: %s", slug, exc)
    except BaseException as exc:
        read_failure = exc
        raise
    finally:
        if was_running:
            # Unpause even if the read failed: leaving a paused earner behind
            # would silently stop the income this feature exists to protect.
            try:
                container.unpause()
            except Exception as exc:
                # Never silent. A paused container renders normally and earns
                # nothing, and nothing else in the system reports that state,
                # so an unlogged failure here is an invisible revenue stop.
                logger.error(
                    "CRITICAL: %s is still PAUSED — unpause failed (%s). It is earning "
                    "NOTHING until it is unpaused by hand: docker unpause %s",
                    slug,
                    exc,
                    container.name,
                )
                # Only swallow this while a read error is already on its way
                # up, where re-raising would replace the real cause with a
                # downstream symptom. When the read SUCCEEDED, staying quiet is
                # worse than losing the archive: the caller would hand back a
                # perfectly good backup, verification would report success, and
                # the container would sit paused indefinitely with nothing
                # anywhere contradicting the green result. The backup can be
                # taken again; an unnoticed paused earner just stops paying.
                if read_failure is None:
                    raise

    return b"".join(chunks), read, fingerprint


# ---------------------------------------------------------------------------
# Restore from the dashboard (issue #741)
#
# Only into nothing: a new container on a new volume, written before the
# container ever runs, read back and compared, then started. Never over a live
# identity, and nothing half-restored is left behind. The bundle is opened and
# its archives checked by the caller (worker_api), outside any lock.
#
# The write goes through a helper container that is created and never
# started: it mounts the fresh volume at the one folder the socket proxy lets
# the worker write into (RESTORE_WRITE_DIR, the tunnel sidecar's folder), so a
# restore needs no wider proxy rule. A compromised worker gains nothing it did
# not have: it could already create a container on any volume it owns.
# ---------------------------------------------------------------------------

#: Where the helper writes. The socket proxy allows archive writes into this
#: folder only (app/socket_policy.py container_archive).
RESTORE_WRITE_DIR = "/run/cashpilot-secret"
#: The folder in RESTORE_WRITE_DIR where the helper mounts the volume being
#: restored. One level down, so the archive names the volume's root by this
#: name and Docker gives it the backup's owner and mode: an entry for the
#: folder written into itself (".") is skipped, which left the image's.
RESTORE_ROOT = "volume"
#: Suffix of the helper's name. A dot, so no service's container name can match.
RESTORE_HELPER_SUFFIX = ".restore"
#: Where the helper mounts the other volumes of a restore, which it only holds
#: (marks as half-written), never writes: it never starts.
RESTORE_HOLD_DIR = "/run/cashpilot-restore-held"
#: One restore at a time on this worker. Held, a helper found under its name
#: was left by a worker that died mid-restore, so it is removed, not refused.
_RESTORE_LOCK = threading.Lock()

#: Slugs whose restore did not finish, one per line, each followed by the
#: volumes that restore writes, each as ``name:nonce`` with the LABEL_RESTORE
#: nonce the restore creates it with (a volume under the name without it is not
#: the restore's, see _restore_owned): written before a restore makes anything,
#: removed once its data read back as the backup, or once a removal or the
#: restore's own undo confirmed every volume it wrote is gone. It outlives the
#: worker and the helper both (a crash before the helper exists, a helper
#: Docker would not create again), so _refuse_mid_restore holds a service no
#: failed mark covers (ProxyBase, Anyone).
RESTORE_MARKER = os.path.join(os.getenv("CASHPILOT_DATA_DIR", "/data"), ".restore_unfinished")
#: A hold the file could not take, by slug: kept in this process only. A clear
#: the file could not take is never kept here: the file still holds the slug,
#: and so does this process, until a clear reaches the disk.
_RESTORE_MARK_UNWRITTEN: dict[str, bool] = {}
_RESTORE_MARK_LOCK = threading.Lock()


class RestoreRecordUnreadable(ContainerRuntimeError):
    """The record of restores that did not finish is there but cannot be read: every slug counts as held."""

    def __init__(self) -> None:
        super().__init__(t("err.orchestrator.restore_record_unreadable"), 503)


def _restore_marks_on_disk() -> dict[str, list[str]]:
    """slug -> the volumes its restore writes. No file is none; any other read error raises OSError."""
    try:
        with open(RESTORE_MARKER, encoding="utf-8") as fh:
            return {parts[0]: parts[1:] for parts in (line.split() for line in fh) if parts}
    except FileNotFoundError:
        return {}


def _read_restore_marks() -> dict[str, list[str]]:
    try:
        return _restore_marks_on_disk()
    except OSError as exc:
        logger.warning("Could not read the record of restores that did not finish: %s", exc)
        raise RestoreRecordUnreadable() from None


def restore_marks() -> set[str]:
    """The slugs a restore that did not finish holds, as recorded on disk.

    Raises RestoreRecordUnreadable when the record is there but cannot be read:
    an empty answer would let a half-written service start.
    """
    with _RESTORE_MARK_LOCK:
        names = set(_read_restore_marks())
        for slug, held in _RESTORE_MARK_UNWRITTEN.items():
            names = names | {slug} if held else names - {slug}
    return names


def _mark_entries(entries: Any) -> dict[str, str | None]:
    """``name`` or ``name:nonce`` entries -> name -> nonce (None when the entry has none). Docker names hold no colon."""
    found: dict[str, str | None] = {}
    for entry in entries:
        name, _, nonce = str(entry).partition(":")
        found[name] = nonce or found.get(name)
    return found


def _restore_mark_nonces(slug: str) -> dict[str, str | None]:
    """The volumes the record says a restore of ``slug`` writes, each with the nonce it was created with."""
    with _RESTORE_MARK_LOCK:
        return _mark_entries(_read_restore_marks().get(slug, []))


def _restore_mark_volumes(slug: str) -> list[str]:
    """The volumes the record says a restore of ``slug`` writes."""
    return list(_restore_mark_nonces(slug))


def _mark_restore_unfinished(slug: str, held: bool, volumes: Any = ()) -> bool:
    """Record on disk whether a restore of ``slug`` (writing ``volumes``) did not finish. True when the file says so now."""
    with _RESTORE_MARK_LOCK:
        try:
            marks = _restore_marks_on_disk()
        except OSError as exc:
            # Never rewrite the file from a read that failed: that would drop
            # every other slug's record, the only hold of a half-written volume.
            logger.warning(
                "Could not read the record of restores that did not finish, so it was left as it is: %s", exc
            )
            return False
        if held:
            # A nonce given now wins; a bare name keeps the nonce on record.
            merged = _mark_entries([*marks.get(slug, []), *volumes])
            wanted = sorted(f"{n}:{nonce}" if nonce else n for n, nonce in merged.items())
            if marks.get(slug) == wanted:
                _RESTORE_MARK_UNWRITTEN.pop(slug, None)
                return True
            marks[slug] = wanted
        else:
            if slug not in marks:
                _RESTORE_MARK_UNWRITTEN.pop(slug, None)
                return True
            del marks[slug]
        try:
            os.makedirs(os.path.dirname(RESTORE_MARKER) or ".", exist_ok=True)
            temp = f"{RESTORE_MARKER}.tmp"
            with open(temp, "w", encoding="utf-8") as fh:
                fh.write("".join(" ".join([n, *marks[n]]) + "\n" for n in sorted(marks)))
                fh.flush()
                os.fsync(fh.fileno())
            os.replace(temp, RESTORE_MARKER)
            _RESTORE_MARK_UNWRITTEN.pop(slug, None)
            return True
        except OSError as exc:
            if held:
                _RESTORE_MARK_UNWRITTEN[slug] = True
            else:
                # The file still holds it, so this process does too: a hold lifted
                # here only would come back after a restart over a fresh node.
                _RESTORE_MARK_UNWRITTEN.pop(slug, None)
            logger.warning(
                "Could not record that a restore of %s %s: %s", slug, "did not finish" if held else "ended", exc
            )
            return False


class RestoreError(ContainerRuntimeError):
    """A restore that was refused or undone. The message is safe to show and names no secret.

    Every message is fixed text plus names this worker controls (the service,
    its container and volumes, paths in the backup). Docker's own answer and
    any other exception's text go to the worker log only: the owner reads
    ``detail``, which is that message.

    ``left`` names what the undo could not remove (a container, a volume):
    then the restored data may still be on the box.
    """

    def __init__(self, message: str, status_code: int = 409, left: list[str] | None = None) -> None:
        super().__init__(message, status_code=status_code)
        self.detail = message
        self.left = list(left or [])


#: Said where Docker's own answer would go: that text stays in the worker log.
def _docker_answer_in_log() -> str:
    return t("err.orchestrator.docker_answer_in_log")


def _worker_log_says_why() -> str:
    return t("err.orchestrator.worker_log_says_why")


def restore_targets(slug: str) -> dict[str, str] | None:
    """critical target -> named volume for ``slug`` from this worker's catalog, or None.

    None when the service keeps its state anywhere a restore cannot create new
    (a host folder: Storj, Sia) or declares nothing critical.
    """
    svc = (get_service(slug) if get_service is not None else None) or {}
    from app import state_backup

    return state_backup.restore_volumes(svc.get("docker") or {})


def _restore_refusal(client: Any, slug: str, name: str, volumes: dict[str, str]) -> str | None:
    """Why ``slug`` cannot be restored on this box now, or None.

    Any container of the service (any copy, any state, a moved-aside one) or
    of its name refuses, and so does any of its critical volumes existing at
    all: a restore never writes over something that is there. A volume the
    proxy will not show counts as there.
    """
    labelled = client.containers.list(all=True, filters={"label": f"{LABEL_SERVICE}={slug}"})
    if labelled:
        return t("err.orchestrator.restore_has_container", slug=slug, container=labelled[0].name)
    for candidate in (name, name + REPLACED_SUFFIX, name + RESTORE_HELPER_SUFFIX):
        try:
            found = client.containers.get(candidate)
        except NotFound:
            continue
        labels = found.labels if isinstance(getattr(found, "labels", None), dict) else {}
        if candidate.endswith(RESTORE_HELPER_SUFFIX) and labels.get(LABEL_RESTORE) == "helper":
            # Never started, and no restore runs (_RESTORE_LOCK): a dead worker's leftover.
            # While a volume it mounts is there, it is that half-written volume's only
            # mark (_refuse_mid_restore): removing it would let a deploy start on it.
            mounts = (getattr(found, "attrs", None) or {}).get("Mounts") or []
            for held in [m["Name"] for m in mounts if m.get("Type") == "volume" and m.get("Name")]:
                try:
                    client.volumes.get(held)
                except NotFound:
                    continue
                except Exception:  # noqa: BLE001 - a volume that cannot be checked counts as there
                    pass
                return t("err.orchestrator.restore_unfinished_volume", slug=slug, volume=held)
            try:
                found.remove(force=True)
            except NotFound:
                pass
            except Exception as exc:  # noqa: BLE001 - said to the owner, Docker's text in the log
                logger.warning("Could not remove %s, left by a restore that did not finish: %s", candidate, exc)
                return t("err.orchestrator.restore_leftover_not_removed", name=candidate, log=_docker_answer_in_log())
            logger.warning("Removed %s, left by a restore that did not finish", candidate)
            continue
        return t("err.orchestrator.restore_name_taken", name=candidate)
    try:
        recorded = _restore_mark_volumes(slug) if slug in restore_marks() else None
    except RestoreRecordUnreadable as exc:
        return str(exc)
    if recorded is not None:
        # Its helper is gone (above) but the record stays: a restore that did
        # not finish, whose volume may be half-written, unless none is here.
        candidates = sorted(set(volumes.values()) | set(recorded))
        held = [v for v in candidates if _volume_exists(client, v)]
        if held:
            return t("err.orchestrator.restore_unfinished_volume", slug=slug, volume=held[0])
    for volume in volumes.values():
        try:
            client.volumes.get(volume)
        except NotFound:
            continue
        except APIError as exc:
            refusal = proxy_refusal(exc)
            if not refusal:
                logger.warning("Could not check the volume %s for a restore: %s", volume, exc)
            return t(
                "err.orchestrator.restore_volume_unchecked", volume=volume, refusal=refusal or _docker_answer_in_log()
            )
        return t("err.orchestrator.restore_volume_exists", volume=volume)
    return None


def _restore_helper(slug: str) -> Any | None:
    """The helper container a restore of ``slug`` left behind, or None.

    It exists only while a restore writes, so outside one it means the worker
    died mid-write: the volume may be half-written.
    """
    try:
        found = _get_client().containers.get(_container_name(slug) + RESTORE_HELPER_SUFFIX)
    except NotFound:
        return None
    labels = found.labels if isinstance(getattr(found, "labels", None), dict) else {}
    return found if labels.get(LABEL_RESTORE) == "helper" else None


def unfinished_restores() -> list[str]:
    """The slugs on this box that a restore that did not finish left a helper or a record for, sorted.

    The heartbeat sends them, because such a box may hold only the half-written
    volume and its helper: no container of the service is listed, so without
    this the dashboard would draw no row, and no Remove, for that box. A
    restore that runs now is left out: its helper goes when it ends.
    """
    found = _get_client().containers.list(all=True, filters={"label": f"{LABEL_RESTORE}=helper"})
    with _SLUG_WORK_LOCK:
        running = set(_restoring)
    # A restore's record on disk names it too: one that died before its helper
    # existed, or whose helper Docker would not create again.
    try:
        slugs = restore_marks() - running
    except RestoreRecordUnreadable:
        # Said in the log by the read; the helpers below are still reported,
        # and every start, deploy and removal refuses until it reads again.
        slugs = set()
    for container in found:
        name = str(getattr(container, "name", "") or "")
        if name.startswith(CONTAINER_PREFIX) and name.endswith(RESTORE_HELPER_SUFFIX):
            slug = name[len(CONTAINER_PREFIX) : -len(RESTORE_HELPER_SUFFIX)]
            if slug and slug not in running:
                slugs.add(slug)
    return sorted(slugs)


def _refuse_mid_restore(slug: str, action: str) -> None:
    """Raise unless ``slug`` may start: no restore of it runs, and none left a half-written volume.

    A fence-gated service is also held by its failed mark on disk; this covers
    the others (ProxyBase, Anyone), which nothing else marks: the restore's
    record on disk (restore_marks), and its helper, which a worker from before
    that record leaves alone.
    """
    with _SLUG_WORK_LOCK:
        running = slug in _restoring
    if running:
        raise ContainerRuntimeError(t("err.orchestrator.restore_running_box_not_try", slug=slug, action=action), 409)
    try:
        marked = slug in restore_marks()
    except RestoreRecordUnreadable:
        raise ContainerRuntimeError(
            t("err.orchestrator.worker_could_not_read_record", slug=slug, action=action),
            503,
        ) from None
    if marked or _restore_helper(slug) is not None:
        raise ContainerRuntimeError(
            t("err.orchestrator.restore_did_not_finish_data", slug=slug, action=action),
            409,
        )


def _created_new(client: Any, volume: str, nonce: str | None = None) -> str | None:
    """Create ``volume`` with ``nonce`` (fresh when None): the nonce when Docker made it new, None when it handed back one that was there."""
    nonce = nonce or secrets.token_hex(16)
    created = client.volumes.create(name=volume, labels={LABEL_RESTORE: nonce})
    return nonce if _restore_nonce(created) == nonce else None


def _restore_nonce(volume: Any) -> str | None:
    labels = (getattr(volume, "attrs", None) or {}).get("Labels") or {}
    return labels.get(LABEL_RESTORE)


def _create_restore_volume(client: Any, volume: str, nonce: str) -> str:
    """Create ``volume`` new with ``nonce`` and return it, or raise RestoreError when Docker handed back one that was there."""
    nonce = _created_new(client, volume, nonce)
    if nonce is None:
        # Docker returns the existing volume for a name that exists. One the
        # proxy hid from the check above is still somebody's data.
        raise RestoreError(t("err.orchestrator.volume_already_existed_hidden_worker", volume=volume))
    return nonce


def _require_made(client: Any, made: dict[str, str]) -> None:
    """Raise RestoreError unless each volume of ``made`` still carries the nonce this restore created it with.

    Docker names a volume, it keeps no other identity: an unused volume can be
    removed by another client and one of its own created under the name. A
    container that mounts a volume holds it only while that container exists,
    and another client can remove the container too. So this is read after the
    service container is created, and again for each volume right before a
    helper writes into it (_write_through_helper): that helper mounts it then,
    so the volume it writes is the one that read carried the nonce.
    """
    for volume, nonce in made.items():
        if _restore_nonce(client.volumes.get(volume)) != nonce:
            raise RestoreError(t("err.orchestrator.another_client_replaced_volume_after", volume=volume))


def _restore_cleanup(
    client: Any, containers: list[Any], created_volumes: dict[str, str], written: list[str] | None = None
) -> tuple[list[str], list[str], list[str]]:
    """Remove the containers this restore made, and keep its volumes.

    Returns (what could not be removed, kept, replaced).

    Docker deletes a volume by name only, and has no delete that holds only
    while the volume is still the one this restore made: once no container of
    ours mounts it, another client can remove it and make its own under the
    name between any check and the delete. So the undo never deletes a volume.
    Each one this restore made that still carries its nonce (``created_volumes``
    maps each to it) is kept and returned, and the restore's record holds the
    slug until the owner removes the service with its data. One that no longer
    carries its nonce is another client's, under the same name: it is never
    deleted as this restore's. If it is in ``written`` it is returned in
    ``replaced``, because the backup may have been written into it, so the
    record still holds the slug and the restore reports it as left.

    Only ``containers``, the objects this restore created, never a container
    found by name: one under that name it did not make is another deploy's.
    A volume of ``written`` that stays gets its helper back, as remove_service
    does: that helper is the only mark of a half-written volume.
    """
    left: list[str] = []
    # The helper first (made last): it holds the volumes too.
    for container in reversed(containers):
        try:
            secrets_volume = secret_env.volume_of(container)
            container.remove(force=True)
            secret_env.remove_volume(getattr(container, "client", None) or _get_client(), secrets_volume)
        except NotFound:
            pass
        except Exception as exc:  # noqa: BLE001 - keep going: the volumes must be read too
            logger.error("Restore cleanup could not remove %s: %s", container.name, exc)
            left.append(container.name)
    kept: list[str] = []
    replaced: list[str] = []
    for volume, nonce in created_volumes.items():
        try:
            if _restore_nonce(client.volumes.get(volume)) != nonce:
                logger.warning("Restore cleanup left the volume %s alone: another client replaced it", volume)
                if volume in (written or []):
                    replaced.append(volume)
                continue
        except NotFound:
            continue
        except Exception as exc:  # noqa: BLE001 - not known, so it is held as ours
            logger.error("Restore cleanup could not read the volume %s: %s", volume, exc)
        kept.append(volume)
    service = containers[0] if containers else None
    stayed = [v for v in written or [] if v in kept] if service is not None else []
    helper = service.name + RESTORE_HELPER_SUFFIX if service is not None else ""
    # Unless the helper itself stayed, still mounting them.
    if stayed and helper not in left:
        try:
            image = (getattr(service, "attrs", None) or {}).get("Image") or service.image.id
            _create_restore_helper(client, image, helper, stayed)
        except Exception as exc:  # noqa: BLE001 - said in the log; the record still holds the volume
            logger.error(
                "The half-written volume(s) %s stay, and their restore mark could not be put back: %s",
                ", ".join(stayed),
                exc,
            )
    return left, kept, replaced


def _read_back(container: Any, target: str) -> bytes:
    """Docker's archive of ``target`` in the created container, capped like an export."""
    stream, _stat = container.get_archive(target)
    chunks: list[bytes] = []
    size = 0
    try:
        for chunk in stream:
            size += len(chunk)
            if size > MAX_BACKUP_BYTES:
                raise RestoreError(t("err.orchestrator.reads_back_larger_than_backup", target=target))
            chunks.append(chunk)
    finally:
        close = getattr(stream, "close", None)
        if callable(close):
            close()
    return b"".join(chunks)


def _create_restore_helper(client: Any, image: str, name: str, volumes: list[str]) -> Any:
    """A created, never started container mounting ``volumes``: nothing to run, no network, no capabilities.

    The first is at RESTORE_ROOT in RESTORE_WRITE_DIR, where a write goes; any other is only held, under RESTORE_HOLD_DIR.
    """
    from docker.types import Mount

    mounts = [Mount(f"{RESTORE_WRITE_DIR}/{RESTORE_ROOT}", volumes[0], type="volume")]
    mounts += [Mount(f"{RESTORE_HOLD_DIR}/{n}", v, type="volume") for n, v in enumerate(volumes[1:], 1)]
    return client.containers.create(
        image=image,
        name=name,
        command=["true"],
        network_mode="none",
        mounts=mounts,
        labels={LABEL_RESTORE: "helper"},
        cap_drop=["ALL"],
        security_opt=["no-new-privileges:true"],
    )


def _write_through_helper(
    client: Any,
    container: Any,
    writes: list[tuple[str, bytes]],
    made: list[Any],
    written: list[str],
    nonces: dict[str, str],
) -> Any:
    """Write each ``(volume, payload)`` of ``writes`` through helpers that are created and never started.

    A helper runs the restored container's own image (already here, so no
    pull), with no network, no capabilities and nothing to run: Docker writes
    into a created container's mounts without starting it, as the tunnel
    sidecar's settings are written. The one named for the restore
    (``<container>.restore``) mounts every volume before the first write and is
    returned, not removed: it is the mark of a half-written volume
    (_restore_helper), so it stays until every volume read back as the backup,
    and restore_state removes it right before the start. A worker that dies
    before that leaves it, and the volumes stay held. Another volume is written
    through a helper of its own, removed once its write returns: the first one
    still holds that volume. Each helper is in ``made`` while it exists, so the
    cleanup removes it; each volume goes in ``written`` before its write.
    Right before each write, with the helper that writes it mounting it, the
    volume must still carry the nonce of ``nonces`` (_require_made), or nothing
    is written into it.
    """
    image = (getattr(container, "attrs", None) or {}).get("Image") or container.image.id
    name = container.name + RESTORE_HELPER_SUFFIX
    mark = _create_restore_helper(client, image, name, [volume for volume, _payload in writes])
    made.append(mark)
    for n, (volume, payload) in enumerate(writes):
        written.append(volume)
        writer = mark if n == 0 else _create_restore_helper(client, image, f"{name}-{n}", [volume])
        if writer is not mark:
            made.append(writer)
        try:
            _require_made(client, {volume: nonces[volume]})
            if not writer.put_archive(RESTORE_WRITE_DIR, payload):
                raise RestoreError(t("err.orchestrator.docker_did_not_write_volume", volume=volume))
        finally:
            if writer is not mark:
                writer.remove(force=True)
                made.remove(writer)
    return mark


def restore_state(slug: str, archives: dict[str, bytes], deploy: dict[str, Any]) -> dict[str, Any]:
    """Create ``slug`` from ``deploy`` with ``archives`` in its critical volumes, then start it.

    ``archives`` is split_archives' output, keyed by each critical folder's
    last path component, and must name exactly this worker's catalog targets.
    ``deploy`` is deploy_raw's keyword arguments, already validated by the
    worker API like any deploy. In order: refuse unless nothing of the service
    is here; create its critical volumes new; create the container without
    starting it (deploy_raw, so every deploy check applies); write each archive
    into its volume through a helper that never starts (_write_through_helper);
    read each folder back from the restored container and compare every file,
    link, owner and permission with the backup, the folder's own owner and
    permissions included (the write sets them); start. Any failure removes the containers
    this call made and keeps every volume it made, with its record on disk holding
    the slug until the owner removes the service with its data (_restore_cleanup
    says why). A fence-gated service holds
    GATED_DEPLOY_LOCK throughout, and is marked failed on disk before it is
    created until its data reads back right, so the guard never starts it
    half-written: not while this runs, nor after a worker that died midway.
    """
    from app import state_backup

    targets = restore_targets(slug)
    if not targets:
        raise RestoreError(t("err.orchestrator.keeps_state_host_folder_keeps", slug=slug))
    by_folder = {target.rstrip("/").rsplit("/", 1)[-1]: target for target in targets}
    if len(by_folder) != len(targets) or set(archives) != set(by_folder):
        want = ", ".join(sorted(by_folder))
        have = ", ".join(sorted(archives)) or "nothing"
        raise RestoreError(t("err.orchestrator.backup_holds_but_keeps_not", have=have, slug=slug, want=want), 400)
    expected = {by_folder[f]: state_backup.tree_manifest(data) for f, data in archives.items()}
    payloads = {by_folder[f]: state_backup.relative_archive(data, RESTORE_ROOT) for f, data in archives.items()}

    gated = fence_gated(slug)
    lock = GATED_DEPLOY_LOCK if gated else contextlib.nullcontext()
    try:
        client = _get_client()
    except RuntimeError as exc:
        logger.warning("Restore of %s: Docker cannot be reached: %s", slug, exc)
        raise RestoreError(
            t("err.orchestrator.nothing_restored_2", docker_unreachable_text=_docker_unreachable_text()), 503
        ) from None
    name = _container_name(slug)
    if not _RESTORE_LOCK.acquire(blocking=False):
        raise RestoreError(t("err.orchestrator.nothing_restored_another_restore_running"))
    try:
        with _SLUG_WORK_LOCK:
            if _deploying.get(slug):
                raise RestoreError(t("err.orchestrator.nothing_restored_deploy_running_box", slug=slug))
            if _removing.get(slug):
                raise RestoreError(t("err.orchestrator.nothing_restored_removal_running_box", slug=slug))
            if _operating.get(slug):
                raise RestoreError(t("err.orchestrator.nothing_restored_start_restart_backup", slug=slug))
            _restoring.add(slug)
        try:
            # The route lock a direct deploy holds (route_gate.deploying), from
            # this check to the start: no route of slug moves in between, so the
            # container is never started from this box's own IP when it must not
            # be. Taken before the gated lock, as deploy_raw does.
            with route_gate.deploying(slug):
                try:
                    route_gate.check(slug, str(deploy.get("network_mode") or ""), client)
                except route_gate.RouteRefused as exc:
                    # Before anything is made, so nothing needs undoing.
                    raise RestoreError(t("err.orchestrator.nothing_restored", value=str(exc)), 403) from None
                with lock:
                    return _restore_locked(client, slug, name, gated, targets, expected, payloads, deploy)
        finally:
            with _SLUG_WORK_LOCK:
                _restoring.discard(slug)
    finally:
        _RESTORE_LOCK.release()


def _restore_locked(
    client: Any,
    slug: str,
    name: str,
    gated: bool,
    targets: dict[str, str],
    expected: dict[str, Any],
    payloads: dict[str, bytes],
    deploy: dict[str, Any],
) -> dict[str, Any]:
    """restore_state's steps, under its locks."""
    from app import state_backup

    try:
        why = _restore_refusal(client, slug, name, targets)
    except APIError as exc:
        # Nothing is made before this check, so nothing needs undoing.
        refusal = proxy_refusal(exc)
        if not refusal:
            logger.warning("Restore of %s: Docker refused to list the box: %s", slug, exc)
        raise RestoreError(
            t("err.orchestrator.nothing_restored_docker_refused_show", refusal=refusal or _docker_answer_in_log())
        ) from None
    if why:
        raise RestoreError(t("err.orchestrator.nothing_restored", value=why))
    before = set(_named_volumes(deploy.get("volumes")))
    # Each volume this restore made, with the nonce it was created with.
    made: dict[str, str] = {}
    containers: list[Any] = []
    written: list[str] = []
    try:
        failed_before = gated and name in deploy_failed()
    except FailedMarksUnreadable as exc:
        raise RestoreError(t("err.orchestrator.nothing_restored_3", exc=exc), 503) from None
    files = 0
    # Chosen before the record is written, so the record names each volume with
    # the nonce it carries if it is this restore's, even after a worker crash.
    nonces = {volume: secrets.token_hex(16) for volume in targets.values()}
    try:
        # On disk before anything is made, until the data reads back: a worker
        # that dies midway, before or after its helper exists, leaves a slug
        # nothing starts, deploys or exports (_refuse_mid_restore).
        if not _mark_restore_unfinished(slug, True, [f"{v}:{n}" for v, n in nonces.items()]):
            raise RestoreError(t("err.orchestrator.worker_could_not_record_restore", slug=slug))
        if gated:
            # On disk before the container exists: a worker that dies before the
            # read-back leaves a node the guard never starts (lan_fence.guard).
            _mark_failed(name, True)
            if name not in _failed_on_disk():
                raise RestoreError(t("err.orchestrator.worker_could_not_record_not", name=name))
        for volume in targets.values():
            made[volume] = _create_restore_volume(client, volume, nonces[volume])
        # The other volumes the service mounts (Anyone's config): this restore
        # creates the missing ones itself, so the record names only a volume it
        # proved it made (its nonce came back), which the undo keeps and the
        # owner's Remove may delete. One another client made first, after the
        # check, is used as a deploy would use it, and never removed.
        for volume in sorted(before - set(made)):
            if not _volume_exists(client, volume) and (nonce := _created_new(client, volume)):
                made[volume] = nonce
        # The undecorated deploy_raw: this call already holds every lock its
        # decorators take, and their restore check would refuse this restore.
        container = client.containers.get(inspect.unwrap(deploy_raw)(slug=slug, **deploy, start=False))
        containers.append(container)
        if getattr(container, "status", "created") != "created":
            raise RestoreError(t("err.orchestrator.not_newly_created_not_written", name=name, status=container.status))
        # The container mounts them now, but another client can remove it and
        # then a volume: each one is read again right before its write.
        _require_made(client, made)
        writes = [(targets[target], payload) for target, payload in sorted(payloads.items())]
        mark = _write_through_helper(client, container, writes, containers, written, made)
        for target in sorted(targets):
            found = state_backup.tree_manifest(_read_back(container, target))
            diff = state_backup.manifest_differences(expected[target], found)
            if diff:
                shown = "; ".join(diff[:5]) + (f"; and {len(diff) - 5} more" if len(diff) > 5 else "")
                raise RestoreError(t("err.orchestrator.does_not_read_back_backup", target=target, shown=shown))
            files += sum(1 for entry in found.values() if entry[0] == "file")
        container.reload()
        if container.status != "created":
            raise RestoreError(t("err.orchestrator.started_before_restore_finished_undone", name=name))
        # Every volume read back as the backup: its half-written marks go now, right before the start.
        # A record left on disk would hold this good node after a worker restart and offer to
        # delete its data, so a record that will not go undoes the restore (the file still has it).
        if not _mark_restore_unfinished(slug, False):
            raise RestoreError(t("err.orchestrator.worker_could_not_record_restore_2", slug=slug))
        with contextlib.suppress(NotFound):
            mark.remove(force=True)
        containers.remove(mark)
        started = _start_restored(slug, container)
    except BaseException as exc:
        left, kept, replaced = _restore_cleanup(client, containers, made, written)
        # Anything this restore made that stayed keeps the record: every volume
        # it made (the undo never deletes one, see _restore_cleanup), whether or
        # not a written one's helper could be put back, a container it could not
        # remove, or a container deploy_raw's roll-back left under the name,
        # which mounts a volume this restore made. The record goes only when the
        # undo left none of it; it names the volumes it holds.
        present = _container_present(client, name)
        taken = present is not False
        recorded = {**nonces, **{v: made[v] for v in kept}}
        _mark_restore_unfinished(
            slug, bool(left or kept or replaced) or taken, [f"{v}:{n}" for v, n in recorded.items()]
        )
        # Named with what stayed that may hold the backup (a container, or a
        # volume written into), so the worker answers "left", never "restored":
        # false, and the dashboard holds the identity there. A volume made and
        # never written holds none of it: the record holds it on this box only.
        held = taken and name not in left
        if gated:
            # Any container left under the name stays held (ours that could not
            # be removed, or one deploy_raw's roll-back left), and so does a
            # written volume that stayed: the guard never starts unchecked data.
            # A free name with nothing written left gets its mark back as it was.
            half_written = bool(replaced) or any(v in kept for v in written)
            _mark_failed(name, failed_before or half_written or taken)
        # Each note is a whole sentence of its own, put after the message with a space.
        note = " " + t("err.orchestrator.restore_note.left", names=", ".join(left), n=len(left)) if left else ""
        if kept:
            note += " " + t("err.orchestrator.restore_note.kept", names=", ".join(kept), n=len(kept), slug=slug)
            left = [*left, *(v for v in kept if v in written)]
        if replaced:
            # Possibly written: the dashboard must hold the identity here, never
            # settle it as not restored.
            note += " " + t(
                "err.orchestrator.restore_note.replaced", names=", ".join(replaced), n=len(replaced), slug=slug
            )
            left = [*left, *replaced]
        if held and present:
            note += " " + t("err.orchestrator.restore_note.present", name=name, slug=slug)
            left = [*left, name]
        elif held:
            note += " " + t("err.orchestrator.restore_note.unread", name=name, slug=slug)
            left = [*left, name]
        if isinstance(exc, RestoreError):
            raise RestoreError(
                t("err.orchestrator.containers_made_were_removed", detail=exc.detail, note=note), exc.status_code, left
            )
        if isinstance(exc, ContainerRuntimeError):
            # deploy_raw's refusal can carry Docker's text: the log has it, the
            # owner gets the proxy's allowlisted reason when that was the cause.
            logger.warning("Restore of %s: %s could not be created: %s", slug, name, exc)
            refusal = proxy_refusal(exc.__cause__) if exc.__cause__ is not None else None
            raise RestoreError(
                t(
                    "err.orchestrator.docker_could_not_create_worker",
                    name=name,
                    refusal=refusal or _worker_log_says_why(),
                    note=note,
                ),
                exc.status_code,
                left,
            ) from None
        if isinstance(exc, APIError):
            refusal = proxy_refusal(exc)
            if not refusal:
                logger.warning("Restore of %s: Docker refused it: %s", slug, exc)
            raise RestoreError(
                t(
                    "err.orchestrator.docker_refused_restore_undone",
                    refusal=refusal or _docker_answer_in_log(),
                    note=note,
                ),
                left=left,
            ) from None
        if isinstance(exc, Exception):
            logger.exception("Restore of %s failed", slug)
            raise RestoreError(t("err.orchestrator.restore_failed_undone", note=note), 500, left) from None
        raise
    logger.info("Restored %s from a backup: %d files in %s", slug, files, ", ".join(sorted(targets)))
    return {
        "container_id": container.id,
        "targets": sorted(targets),
        "files": files,
        "started": started,
        # The new volume's fingerprint: the UI links an export from it later to this backup's node.
        "state_id": state_id(container, targets, client),
    }


def _container_present(client: Any, name: str) -> bool | None:
    """Whether a container holds ``name``: None when Docker could not be read."""
    try:
        client.containers.get(name)
    except NotFound:
        return False
    except Exception:  # noqa: BLE001
        return None
    return True


def _volume_exists(client: Any, volume: str) -> bool:
    try:
        client.volumes.get(volume)
    except NotFound:
        return False
    except APIError:
        return True
    return True


def _start_restored(slug: str, container: Any) -> bool:
    """Start the restored container. False when a fence-gated one waits for its fence.

    A fence-gated node starts only behind a confirmed fence, as on a deploy;
    left created, the guard starts it once the fence holds. Its data is already
    checked, so waiting is safe.
    """
    if fence_gated(slug):
        # The data just read back as the backup: an identity record or hold
        # from the node this replaces (a MISMATCH the owner fixed by removing
        # it and restoring) no longer applies, and would stop it at once.
        _remember_identity(container.name, None)
        _mark_stopped(container.name, False)
        # Last: from here the guard may start it once the fence holds.
        _mark_failed(container.name, False)
        try:
            _require_fence(slug)
        except ContainerNetworkError as exc:
            logger.info("Restored %s waits for the LAN fence: %s", slug, exc)
            return False
    container.start()
    return True


def remove_instance(slug: str, instance: int) -> dict[str, Any]:
    """Remove one extra copy of a service (scaling down). Never the first.

    Extra copies are refused for services with volumes (see the deploy route),
    except for a docker.volume_per_copy service, whose copy N has its own
    ``<volume>-N``: that volume holds only this copy's device id, so it goes
    with the copy. Copy 1's volume and anything not named for this copy stay.
    """
    if instance <= 1:
        raise ValueError(t("err.orchestrator.first_instance_removed_service_not"))
    container = _find_container(slug, instance)
    # Read before it goes: the UI keeps the ids this copy ran with (identity ledger).
    identity = _identity_entry(container, slug)
    try:
        container.stop(timeout=_get_stop_timeout(slug))
    except APIError as exc:
        logger.warning("Could not stop %s cleanly before removing it: %s", container.name, exc)
    own = _own_copy_volumes(container, slug, instance)
    _remove_container(container, slug)
    logger.info("Removed container %s", container.name)
    report: dict[str, list[str]] = {}
    for name in own:
        _remove_copy_volume(_get_client(), name, container.name, report)
    # The container is gone, so nothing names a volume that stayed but this answer.
    return {"container": container.name, **identity, **report}


def _remove_copy_volume(client: Any, name: str, owner: str, report: dict[str, list[str]]) -> None:
    """Delete one copy's own volume; add it to ``report["deleted_volumes"]`` or ``["failed_volumes"]``.

    As the primary volumes' removal: a volume already gone counts as deleted,
    and any other error, Docker's or the transport's, leaves it on disk and
    says so, without stopping the cleanup that follows.
    """
    try:
        client.volumes.get(name).remove()
        logger.info("Removed volume %s of %s", name, owner)
    except NotFound:
        pass  # already gone: nothing stayed on disk
    except Exception as exc:  # noqa: BLE001 - an APIError or a transport error: the volume stays
        logger.warning("Could not remove volume %s of %s: %s", name, owner, exc)
        report.setdefault("failed_volumes", []).append(name)
        return
    report.setdefault("deleted_volumes", []).append(name)


def _own_copy_volumes(container: Any, slug: str, instance: int) -> list[str]:
    """The named volumes of copy ``instance`` that belong to it alone (catalog.copy_volume_name)."""
    if instance <= 1 or get_service is None or volume_per_copy is None:
        return []
    svc = get_service(slug)
    if not volume_per_copy(svc):
        return []
    sources = [str(m).split(":", 1)[0] for m in (svc.get("docker") or {}).get("volumes") or []]
    own = {copy_volume_name(src, instance) for src in sources}
    mounts = (getattr(container, "attrs", None) or {}).get("Mounts") or []
    return [m["Name"] for m in mounts if m.get("Type") == "volume" and m.get("Name") in own]


def remove_extra_instances(
    slug: str, delete_volumes: bool = False, report: dict[str, list[str]] | None = None
) -> list[str]:
    """Remove every copy of ``slug`` after the first; returns their names.

    Called when a service is removed from a worker, or the extra copies would
    keep running unmanaged once the UI forgets the deployment. With
    ``delete_volumes`` (the owner chose to delete the data), each copy's own
    docker.volume_per_copy volumes go too; otherwise they stay, as copy 1's do.
    Each one is added to ``report["deleted_volumes"]`` or, when Docker refuses,
    ``report["failed_volumes"]``, so the owner is told what stayed on disk.
    """
    removed: list[str] = []
    for extra in service_instances(slug):
        if (n := _instance_of(extra)) > 1:
            # Not _remove_container: this is whole-service removal, where the
            # operator decides about data, and the first copy keeps its volumes.
            # Its credentials volume is no data: it goes with it.
            volume = secret_env.volume_of(extra)
            own = _own_copy_volumes(extra, slug, n) if delete_volumes else []
            client = getattr(extra, "client", None) or _get_client()
            extra.remove(force=True)
            secret_env.remove_volume(client, volume)
            for name in own:
                _remove_copy_volume(client, name, extra.name, report if report is not None else {})
            logger.info("Removed container %s", extra.name)
            removed.append(extra.name)
    return removed


def remove_service(
    slug: str,
    delete_volumes: bool = False,
    allow_delete_critical: bool = False,
    only_if_restore_unfinished: bool = False,
    approved_critical: str | None = None,
) -> dict[str, Any]:
    """Stop and remove the container for a service.

    When delete_volumes is True, also remove named volumes that were
    mounted into the container. Bind mounts and anonymous volumes are skipped.

    Volumes the catalog marks as critical are refused unless
    ``allow_delete_critical`` is set. This is the only irreversible path in the
    codebase: the data behind these mounts — node identities, keystores,
    generated wallets — has no server-side copy and no backup, so a mistake here
    cannot be undone by redeploying.

    ``only_if_restore_unfinished`` is the dashboard's delete of a half-written
    restore: it removes nothing unless that restore's helper is still here, so a
    restore that succeeded meanwhile is never deleted on the owner's earlier yes.

    ``approved_critical`` is the set of critical volumes the owner reviewed
    (critical_set of the refusal they saw): the override deletes those and
    nothing else, and removes nothing when the critical volumes now differ.
    None reviewed nothing, so the override then deletes no critical volume.
    """
    with _SLUG_WORK_LOCK:
        if slug in _restoring:
            raise ContainerRuntimeError(t("err.orchestrator.restore_running_box_nothing_removed", slug=slug), 409)
        # A deploy keeps the volumes it finds and creates the missing ones: a
        # data delete during its pull would leave it to start a new identity on
        # an empty volume. A start, restart or backup reads the same container.
        if _deploying.get(slug):
            raise ContainerRuntimeError(t("err.orchestrator.deploy_running_box_nothing_removed", slug=slug), 409)
        if _operating.get(slug):
            raise ContainerRuntimeError(
                t("err.orchestrator.start_restart_backup_running_box", slug=slug),
                409,
            )
        # From the check to the last delete: a restore of this slug refuses meanwhile (restore_state).
        _removing[slug] = _removing.get(slug, 0) + 1
    try:
        return _remove_service(
            slug, delete_volumes, allow_delete_critical, only_if_restore_unfinished, approved_critical
        )
    finally:
        with _SLUG_WORK_LOCK:
            _removing[slug] -= 1
            if not _removing[slug]:
                del _removing[slug]


def _restore_owned(slug: str, recorded: dict[str, str | None]) -> tuple[list[str], list[str]]:
    """The volumes of ``recorded`` (name -> nonce) that are there, as (still the restore's, replaced).

    Still the restore's: it carries the nonce the restore made it with.
    Replaced: it is there without that nonce, so another client made it under
    the name. Docker names a volume and keeps no other identity: once nothing
    mounts one, any client can remove it and create its own under the name.
    The nonce is the only proof it is still the restore's; a name with no
    nonce on record proves nothing and is in neither list. A volume that
    cannot be read refuses the removal.
    """
    client = _get_client() if recorded else None
    owned: list[str] = []
    replaced: list[str] = []
    for volume, nonce in recorded.items():
        if not nonce:
            continue
        try:
            found = client.volumes.get(volume)
        except NotFound:
            continue
        except Exception as exc:  # noqa: BLE001 - unknown, so nothing is removed
            logger.warning("Could not read the volume %s a restore of %s made: %s", volume, slug, exc)
            raise ContainerRuntimeError(
                t("err.orchestrator.worker_could_not_read_volume", volume=volume, slug=slug),
                503,
            ) from None
        if _restore_nonce(found) == nonce:
            owned.append(volume)
        else:
            replaced.append(volume)
            logger.warning("Volume %s is not the one the restore of %s made: another client replaced it", volume, slug)
    return owned, replaced


def _remove_service(
    slug: str,
    delete_volumes: bool,
    allow_delete_critical: bool,
    only_if_restore_unfinished: bool,
    approved_critical: str | None = None,
) -> dict[str, Any]:
    """remove_service's steps, while it holds its slug against a restore."""
    helper = _restore_helper(slug)
    # A restore that did not finish: its helper, or its record on disk alone
    # (it died before the helper existed, or the helper could not come back).
    try:
        recorded = _restore_mark_nonces(slug) if slug in restore_marks() else None
    except RestoreRecordUnreadable:
        raise ContainerRuntimeError(
            t("err.orchestrator.worker_could_not_read_record_2", slug=slug),
            503,
        ) from None
    unfinished = helper is not None or recorded is not None
    if only_if_restore_unfinished and not unfinished:
        raise RestoreClearedError(
            t("err.orchestrator.no_restore_did_not_finish", slug=slug),
            409,
        )
    if not delete_volumes and unfinished:
        # The helper is the only mark of a half-written volume: removing it
        # while the volume stays would let the next deploy start on half the data.
        raise RestoreUnfinishedError(
            t("err.orchestrator.restore_did_not_finish_data_2", slug=slug),
            409,
        )
    # The volumes the helper holds (those a restore that did not finish wrote
    # into), and each one its record names that still carries the nonce the
    # restore made it with: a volume under the name without it is another
    # client's, never deleted as the restore's. A helper can be put back over a
    # volume another client swapped in, so what it mounts counts only with the
    # nonce on record; a name the record keeps no nonce for (a record from an
    # older worker, or none) proves nothing either way and counts by name.
    mounts = (getattr(helper, "attrs", None) or {}).get("Mounts") or [] if helper is not None else []
    held = [m["Name"] for m in mounts if m.get("Type") == "volume" and m.get("Name")]
    nonce_on_record = recorded or {}
    owned: set[str] = set()
    # Volumes the record names that another client replaced: kept, and named in the answer.
    swapped: list[str] = []
    if unfinished:
        owned_now, swapped = _restore_owned(slug, nonce_on_record)
        owned = set(owned_now)
        held = sorted({v for v in held if not nonce_on_record.get(v)} | owned)
    try:
        container = _find_container(slug)
    except ValueError:
        if not unfinished:
            raise
        # The restore's undo removed the service but not its helper. Removing
        # it with its data is the only way the box takes this service again.
        container = None
    name = container.name if container is not None else _container_name(slug) + RESTORE_HELPER_SUFFIX

    volume_names: list[str] = []
    blocked: list[dict[str, str]] = []
    if container is None:
        volume_names = held
        blocked = [
            {"volume": v, "target": v, "holds": f"what a restore of {slug} that did not finish wrote"} for v in held
        ]
        if blocked and not allow_delete_critical:
            raise CriticalVolumeError(slug, blocked, critical_set(blocked))
    elif delete_volumes:
        raw_critical = _critical_volume_targets(slug)
        # Normalise a trailing slash on both sides: a catalog entry written as
        # "/app/identity/" must still match Docker's "/app/identity", or the
        # guard silently fails open on the only irreversible path there is.
        critical = None if raw_critical is None else {_norm_mount(k): v for k, v in raw_critical.items()}
        for m in container.attrs.get("Mounts", []) or []:
            if m.get("Type") == "volume" and m.get("Name"):
                volume_names.append(m["Name"])
                destination = _norm_mount(m.get("Destination") or "")
                if critical is None:
                    # Criticality could not be determined. Refuse rather than
                    # guess: an unknown slug or a catalog-less build must not
                    # silently unlock an irreversible delete.
                    blocked.append(
                        {
                            "volume": m["Name"],
                            "target": destination,
                            "holds": (
                                f"Cannot determine whether this volume is critical: {slug!r} "
                                "is not in the catalog on this worker. Refusing to delete "
                                "something that might be irreplaceable."
                            ),
                        }
                    )
                elif destination in critical:
                    blocked.append(
                        {
                            "volume": m["Name"],
                            "target": destination,
                            "holds": critical[destination],
                        }
                    )

        # The delete of a restore that did not finish deletes only that
        # restore's data. A volume the service mounts that the record names
        # with a nonce it no longer carries was replaced by another client,
        # along with the container that mounts it: neither is the restore's,
        # so nothing is removed.
        if only_if_restore_unfinished:
            replaced = sorted(v for v in volume_names if nonce_on_record.get(v) and v not in owned)
            if replaced:
                raise RestoreClearedError(
                    t(
                        "err.orchestrator.volume_s_mounts_not_ones",
                        replaced=", ".join(replaced),
                        n=len(replaced),
                        slug=slug,
                    ),
                    409,
                )

        # What a restore that did not finish made is reviewed as the container-
        # absent branch reviews it, wherever the container mounts it: the
        # catalog may no longer list that target as critical.
        reviewed = {b["volume"] for b in blocked}
        for volume in held:
            if volume not in volume_names:
                volume_names.append(volume)
            if volume not in reviewed:
                blocked.append(
                    {"volume": volume, "target": volume, "holds": f"what a restore of {slug} that did not finish wrote"}
                )

        # Check BEFORE removing the container: refusing after that point would
        # already have destroyed something.
        if blocked and not allow_delete_critical:
            raise CriticalVolumeError(slug, blocked, critical_set(blocked))
    approved: dict[str, str | None] = {}
    if allow_delete_critical and (delete_volumes or container is None):
        # The owner approved the delete of the critical volumes they reviewed.
        # Another volume mounted since, or one made again under the same name,
        # is not what they approved: nothing goes, and they review it again.
        # A time Docker did not give binds nothing, so that refuses too.
        approved = _critical_entries(blocked)
        now = _entries_set(approved)
        if None in approved.values():
            raise CriticalVolumeError(slug, blocked, now, unreadable=True)
        if now != (approved_critical or ""):
            raise CriticalVolumeError(slug, blocked, now, changed=bool(approved_critical))

    if helper is not None and not _mark_restore_unfinished(slug, True, held):
        # The record goes on disk before the helper goes, so it holds the volume
        # if the helper cannot come back. Without it, a failed volume delete and
        # a worker restart would leave a half-written volume nothing holds.
        raise ContainerRuntimeError(
            t("err.orchestrator.restore_did_not_finish_worker", slug=slug),
            503,
        )
    if container is not None:
        secrets_volume = secret_env.volume_of(container)
        fenced = fence_gated(slug)
        if fenced and not GATED_DEPLOY_LOCK.acquire(timeout=_stop_wait_seconds(slug)):
            raise ContainerRuntimeError(t("err.orchestrator.stop_waits_for_deploy", slug=slug), 409)
        try:
            mark_stopped = _gated_container(slug, container)
            if mark_stopped:
                _mark_stopped(name, True, strict=True)
            container.stop(timeout=_get_stop_timeout(slug))
            container.remove()
            if mark_stopped:
                _mark_stopped(name, False)
        finally:
            if fenced:
                GATED_DEPLOY_LOCK.release()
        logger.info("Removed container %s", name)
        # Its credentials file is no data the owner chooses to keep.
        secret_env.remove_volume(getattr(container, "client", None) or _get_client(), secrets_volume)
    # A restore that died midway left its helper, which mounts the volume, so
    # the volume could not go and the next restore would refuse it. Only here
    # with delete_volumes: without it the refusal above stopped first.
    helper_gone = False
    if helper is not None:
        try:
            helper.remove(force=True)
            helper_gone = True
            logger.info("Removed %s, left by a restore that did not finish", helper.name)
        except Exception as exc:  # noqa: BLE001 - its volume then shows as not deleted
            logger.warning("Could not remove the helper a restore of %s left: %s", slug, exc)

    deleted_volumes: list[str] = []
    failed_volumes: list[str] = []
    # Held volumes another client replaced since the first read: not the restore's.
    not_ours: list[str] = []
    # Every volume the last read found replaced: kept, and a Remove again cannot change that.
    replaced: list[str] = []
    if volume_names:
        client = _get_client()
        for vol_name in volume_names:
            try:
                # The last step before the delete: read the volume fresh and
                # compare the time Docker made it with the one the owner
                # reviewed, and a restore's volume with the nonce on record.
                # Once the container and the helper are gone, another client can
                # remove the volume and make its own under the name; a
                # replacement made before this read is kept. No worker lock is
                # held here: _removing[slug] already keeps this worker's restore,
                # deploy, start and export of the slug out, no other client takes
                # it, and a slow Docker delete must not stall every other slug
                # and the heartbeat. What stays open: Docker deletes by name and
                # has no compare-and-delete for a volume, so a client with Docker
                # socket access that removes and recreates the volume between
                # this read and the remove call loses its volume. Keeping every
                # such volume instead would make every owner-approved delete
                # impossible.
                found = client.volumes.get(vol_name)
                created = (getattr(found, "attrs", None) or {}).get("CreatedAt")
                nonce = nonce_on_record.get(vol_name) if vol_name in held else None
                if nonce and _restore_nonce(found) != nonce:
                    why = "it is not the one the restore made"
                    not_ours.append(vol_name)
                elif vol_name in approved and created != approved[vol_name]:
                    why = "it is not the one the owner confirmed"
                else:
                    why = ""
                    found.remove(force=True)
                if why:
                    failed_volumes.append(vol_name)
                    replaced.append(vol_name)
                    logger.warning("Kept volume %s: %s", vol_name, why)
                    continue
                deleted_volumes.append(vol_name)
                logger.info("Removed volume %s", vol_name)
            except NotFound:
                deleted_volumes.append(vol_name)
            except Exception as exc:  # noqa: BLE001 - an APIError or a transport error: the volume stays
                failed_volumes.append(vol_name)
                logger.warning("Failed to remove volume %s: %s", vol_name, exc)
    # A volume the record names that another client had already replaced is
    # not deleted and not held, but the restore answered that it left it there
    # and the dashboard held the identity for it: this answer is the last thing
    # that names it, so it says the box kept it. One the service mounts was
    # reviewed and handled above with the service's own volumes.
    for vol_name in swapped:
        if vol_name not in volume_names:
            failed_volumes.append(vol_name)
            replaced.append(vol_name)
            logger.warning("Kept volume %s: another client replaced the one the restore of %s made", vol_name, slug)
    # The helper had to go first (it mounts the volume), and it is the only mark
    # of a half-written one: a volume of it that stays gets its mark back, so
    # no start or deploy runs on half the data.
    stayed = [v for v in held if v in failed_volumes and v not in not_ours] if helper_gone else []
    # What a helper mounts once this removal ends: a Remove again reaches only those.
    marked = set(held) if helper is not None and not helper_gone else set()
    if stayed:
        try:
            image = (getattr(helper, "attrs", None) or {}).get("Image") or helper.image.id
            _create_restore_helper(_get_client(), image, helper.name, stayed)
            marked = set(stayed)
        except Exception as exc:  # noqa: BLE001 - said in the log; the volume is reported as not deleted
            logger.error(
                "The half-written volume(s) %s stay, and their restore mark could not be put back: %s",
                ", ".join(stayed),
                exc,
            )
    # A name the record keeps no nonce for (a record from an older worker)
    # proves nothing, so the record holds it until it is confirmed gone: one
    # this removal tried to delete and could not, and that a helper still
    # mounts, stays named as not deleted, for a Remove again to try; one
    # nothing here mounts (its helper is lost, now or before) is read now. One
    # that is there cannot be told from another client's volume, so the box
    # neither deletes it nor drops the hold, and names it for the owner to check.
    # Read from the record as it stands now: a held name it had no entry for
    # (a helper with no record at all) went on it bare before the helper went.
    on_record = {**dict.fromkeys(held), **nonce_on_record} if helper is not None else nonce_on_record
    unconfirmed: list[str] = []
    unverified: list[str] = []
    unread: list[str] = []
    for vol_name, nonce in on_record.items():
        if nonce or vol_name in deleted_volumes:
            continue
        unconfirmed.append(vol_name)
        if vol_name in volume_names and (vol_name in marked or vol_name in replaced):
            continue
        try:
            _get_client().volumes.get(vol_name)
        except NotFound:
            unconfirmed.remove(vol_name)
            continue
        except Exception as exc:  # noqa: BLE001 - unknown, so it is kept and the record stays
            # Not known to be there either, so it is not sent to the owner to
            # check by hand: a Remove again reads it afresh.
            logger.warning("Could not read the volume %s a restore of %s may have written: %s", vol_name, slug, exc)
            unread.append(vol_name)
            if vol_name not in failed_volumes:
                failed_volumes.append(vol_name)
            continue
        unverified.append(vol_name)
        if vol_name not in failed_volumes:
            failed_volumes.append(vol_name)
        logger.warning(
            "Kept volume %s: the record of the restore of %s that did not finish names it with nothing that proves "
            "it is the restore's, so the service stays held until it is gone",
            vol_name,
            slug,
        )
    # The record goes only once every volume it holds is confirmed gone or was
    # found another client's at the delete, or every one it names was read and
    # is gone or another client's; with no volume known, nothing was confirmed,
    # so it stays.
    if unfinished and (held or recorded) and set(held) - set(not_ours) <= set(deleted_volumes) and not unconfirmed:
        _mark_restore_unfinished(slug, False)

    return {
        "container": name,
        "deleted_volumes": deleted_volumes,
        # Every volume that stays, replaced ones too, so a caller that reads
        # only this still reports the delete as partial.
        "failed_volumes": failed_volumes,
        "replaced_volumes": replaced,
        # Kept because nothing proves they are the restore's: the owner checks
        # and deletes them, and the service stays held until they are gone.
        "unverified_volumes": unverified,
        # Named on the record but could not be read just now: the service
        # stays held, and a Remove again reads them afresh.
        "unread_volumes": unread,
    }


@_holds_slug("start")
def start_service(slug: str, instance: int = 1) -> None:
    """Start a stopped container for a service."""
    _refuse_mid_restore(slug, "start")
    container = _find_container(slug, instance)
    _require_route(container, slug)
    if _gated_container(slug, container):
        _require_startable(container, slug)
        _mark_stopped(container.name, False)
    container.start()
    logger.info("Started container %s", container.name)


def is_tunnel_sidecar(container: Any) -> bool:
    """A proxy tunnel (app/proxy_tunnel.py): labelled one, named as one, and never made by deploy_raw.

    A tunnel reaches its proxy from the box's own IP; that is its job. The
    label alone is not enough: a direct deploy once kept any label it was
    given (DeploySpec.labels), and any image it was given, so an earner made
    then can carry both. deploy_raw now refuses a name that starts with
    TUNNEL_PREFIX, which only proxy_tunnel gives its tunnels, but before that
    a direct deploy of a slug such as ``tunnel-p3`` took one. What no earner
    can lose is the LABEL_VERSION key: deploy_raw has set it on every
    container it made, a caller's labels could only change its value, and
    proxy_tunnel never sets it on a tunnel. The image does not count either
    way: a tunnel keeps running the image it was made from after
    CASHPILOT_TUNNEL_IMAGE changes.
    """
    labels = getattr(container, "labels", None)
    if not isinstance(labels, dict) or labels.get(LABEL_ROLE) != ROLE_TUNNEL or LABEL_VERSION in labels:
        return False
    return str(getattr(container, "name", "") or "").startswith(TUNNEL_PREFIX)


def direct_problem(container: Any) -> str | None:
    """Why a running earner must stop on a worker set to CASHPILOT_PROXIED_ONLY, or None.

    Only the operator's switch: a service routed here and then deployed direct
    with the owner's password runs direct for a moment before its route is
    released, so the route lock is left to the deploy, Start and Restart.

    Decided by the container's network, never by a proxied copy's labels: a
    copy runs only inside a tunnel's namespace (route_gate.check), and a
    direct earner made before deploy_raw stripped those labels may carry them.
    """
    if not route_gate.proxied_only():
        return None
    labels = getattr(container, "labels", None)
    labels = labels if isinstance(labels, dict) else {}
    if labels.get(LABEL_MANAGED) != "true" or not labels.get(LABEL_SERVICE) or is_tunnel_sidecar(container):
        return None
    try:
        route_gate.check(str(labels[LABEL_SERVICE]), _network_mode(container), _get_client(), leave_route=True)
    except route_gate.RouteRefused as exc:
        return str(exc)
    return None


def hold_direct_earners() -> list[str]:
    """Stop every earner running from this box's own IP on a CASHPILOT_PROXIED_ONLY worker.

    A deploy, a Start and a Restart refuse one already (route_gate.check), but
    an earner made before the switch was set keeps running, and Docker starts
    it again after a reboot (its restart policy is unless-stopped). The worker
    runs this at its start and on every guard pass. A stop by the worker counts
    as a manual stop for Docker, so the restart policy does not bring it back.
    Returns the names it stopped.
    """
    if not route_gate.proxied_only():
        return []
    client = _get_client()
    stopped: list[str] = []
    for container in client.containers.list(filters={"label": f"{LABEL_MANAGED}=true"}):
        problem = direct_problem(container)
        if not problem:
            continue
        slug = str((container.labels or {}).get(LABEL_SERVICE) or "")
        logger.warning("Stopping %s: %s", container.name, problem)
        try:
            container.stop(timeout=_get_stop_timeout(slug))
            stopped.append(container.name)
        except Exception as exc:  # noqa: BLE001 - the next pass tries again
            logger.warning("Could not stop %s: %s", container.name, exc)
    return stopped


#: Seconds between two tries to start the same container again (start_failed_starts).
START_RETRY_SECONDS = 300
#: Container id -> time.monotonic() of the last try start_failed_starts made.
_start_retried_at: dict[str, float] = {}
#: Makes the cooldown check and its stamp one step. A pass the worker stopped
#: waiting for keeps running in its thread, so two passes can overlap.
_start_retry_lock = threading.Lock()


def start_failed_starts() -> list[str]:
    """Start again every earner Docker should run but could not start. Returns the names started.

    Docker starts a container with restart policy unless-stopped or always when
    its daemon starts, and tries once: a start that fails there is never tried
    again (its restart policy acts only when a running container exits). After
    an unclean power loss that first start can fail and a second one work. A
    gVisor (runsc) earner, for one, finds a stale filestore its sandbox left
    and fails "creating gofer filestore files"; such earners stayed down for
    two days until someone started them by hand.

    The sign is Docker's own: the container is exited, its State.Error holds
    why the start failed (a run that ended clears it, a start that worked
    clears it too), and its restart policy says Docker means it to run. A Stop
    leaves State.Error as it was, but it also leaves the container one Docker
    starts at its next boot, so this keeps Docker's own meaning. Nothing else
    is touched: a fence-gated node or a proxied copy has policy "no" and its
    own guard, a tunnel belongs to proxy_tunnel, and a container that exited
    on its own was not refused a start. Each try goes through start_service,
    so a route, a restore or a removal that holds the service holds it here
    too. One try per container every START_RETRY_SECONDS.
    """
    client = _get_client()
    started: list[str] = []
    for container in client.containers.list(all=True, filters={"label": f"{LABEL_MANAGED}=true", "status": "exited"}):
        attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
        state = attrs.get("State") if isinstance(attrs.get("State"), dict) else {}
        host = attrs.get("HostConfig") if isinstance(attrs.get("HostConfig"), dict) else {}
        error = str(state.get("Error") or "").strip()
        policy = str((host.get("RestartPolicy") or {}).get("Name") or "")
        slug = str((container.labels or {}).get(LABEL_SERVICE) or "")
        if (
            not error
            or state.get("Status") not in (None, "exited")
            or policy not in ("unless-stopped", "always")
            or not slug
            or is_proxied(container)
        ):
            continue
        cid = str(getattr(container, "id", "") or container.name)
        with _start_retry_lock:
            now = time.monotonic()
            if now - _start_retried_at.get(cid, now - START_RETRY_SECONDS) < START_RETRY_SECONDS:
                continue
            _start_retried_at[cid] = now
        try:
            start_service(slug, _instance_of(container))
        except (ContainerRuntimeError, route_gate.RouteRefused) as exc:
            logger.info("Left %s stopped, which Docker could not start: %s", container.name, exc)
        except Exception as exc:  # noqa: BLE001 - the next try comes in START_RETRY_SECONDS
            logger.warning(
                "Could not start %s again (%s); Docker could not start it before: %s", container.name, exc, error[:300]
            )
        else:
            started.append(container.name)
            logger.warning("Started %s again: Docker could not start it (%s)", container.name, error[:300])
    # Only stamps whose wait is over go: a pass that listed the containers before
    # another one stamped a new try must not drop that stamp.
    with _start_retry_lock:
        now = time.monotonic()
        for cid, at in list(_start_retried_at.items()):
            if now - at >= START_RETRY_SECONDS:
                _start_retried_at.pop(cid, None)
    return started


# ---------------------------------------------------------------------------
# Self-update (issue #342)
#
# The documented install pins a MAJOR.MINOR image series with pull_policy:
# always, and docker-compose.yml itself names `docker compose pull && docker
# compose up -d` as the update path. The update button runs exactly that — from
# a transient helper container, because the worker cannot recreate itself from
# inside the process being recreated.
#
# Nothing here is caller-controlled: the compose project location comes from
# the labels Compose put on the worker's OWN container, the helper image is
# pinned, and the command is fixed. An install that pins an exact tag (GitOps
# fleets) gets a no-op pull by construction; an install not managed by Compose
# is refused with instructions instead of guessing.
#
# The helper sees the compose files and the project's .env, never the shell the
# operator deployed from. So before anything is pulled, a socketless `docker
# compose config` run resolves the file the way the helper will, and the update
# is refused if that would publish a CashPilot container on different host
# ports than it has now (a CASHPILOT_UI_PORT or CASHPILOT_BIND_ADDR given on the
# command line): recreating it there could move the dashboard off the address
# the operator uses, or onto a port another service already holds.
# ---------------------------------------------------------------------------

#: Pinned helper image (ships the compose plugin — verified v2.33.0). Never :latest.
#: Pinned by digest too: it runs with the host's raw Docker socket, which is
#: root on the host, so it must be the bytes we reviewed and not whatever the
#: tag points to on the day of the update. Bump both parts on purpose.
UPDATER_IMAGE = "docker:27.5.1-cli@sha256:851f91d241214e7c6db86513b270d58776379aacc5eb9c4a87e5b47115e3065c"
#: Fixed helper name: doubles as the only-one-update-at-a-time lock.
UPDATER_NAME = "cashpilot-updater"


def _updater_script(services: list[str]) -> str:
    """The helper's fixed script, scoped to the named compose services.

    Two guards precede the documented pull/up:
    - `docker compose config` must succeed — a file the resolver rejects must
      never drive a recreation.
    - Unset ``${VAR}`` substitutions abort. The helper does not inherit the
      shell environment the operator originally deployed with, so a variable
      that resolved to a bind path then would resolve to EMPTY now — recreating
      onto broken mounts. (The documented compose file only uses ``:-`` defaults
      and is immune; this protects customized files.)

    And the pull/up is scoped to the CashPilot services by name — a user's
    compose project may hold other services, and recreating those is exactly
    the bulk-redeploy the catalog rules forbid.
    """
    import shlex as _shlex

    scoped = " ".join(_shlex.quote(s) for s in services)
    return (
        "if ! w=$(docker compose config 2>&1 >/dev/null); then "
        'echo "refusing to update: docker compose rejected the configuration:"; echo "$w"; exit 1; fi; '
        'if [ -n "$w" ] && echo "$w" | grep -qi "is not set"; then '
        'echo "refusing to update: the compose file references variables that are not set here:"; echo "$w"; exit 1; fi; '
        f"docker compose pull {scoped} && docker compose up -d --no-deps {scoped}"
    )


class SelfUpdateUnavailable(RuntimeError):
    """This install cannot be updated by the helper; the message says what to do."""


#: Set on the worker by an operator whose own pipeline updates CashPilot
#: (GitOps). "announce" makes this worker refuse every update the dashboard
#: asks for, whatever the dashboard's per-worker mode says. Unset, empty or
#: "managed" leaves the choice to the dashboard. Any other value locks too, so
#: a typo cannot leave the server open (docs/research/fleet-upgrades-and-onboarding.md).
UPGRADE_MODE_ENV = "CASHPILOT_UPGRADE_MODE"


def upgrade_locked() -> bool:
    """Whether this worker refuses updates from the dashboard."""
    raw = os.getenv("CASHPILOT_UPGRADE_MODE")
    if raw is None or raw == "":
        return False
    # Only managed, in any case and with stray spaces around it, unlocks. A value
    # of spaces alone is something the operator wrote, so it locks.
    return raw.strip().lower() != "managed"


def _refuse_if_upgrade_locked() -> None:
    if upgrade_locked():
        value = (os.getenv("CASHPILOT_UPGRADE_MODE") or "").strip()
        if value.lower() != "announce":
            logger.warning(
                "%s=%r is not announce or managed: refusing updates from the dashboard", UPGRADE_MODE_ENV, value
            )
        raise SelfUpdateUnavailable(t("err.orchestrator.upgrade_locked", env=UPGRADE_MODE_ENV))


#: Seconds the socketless `docker compose config` preflight may take.
_PREFLIGHT_TIMEOUT = 60

_MANUAL_UPDATE = "docker compose pull && docker compose up -d"

# One published port: (host_ip, published, target, protocol). An empty host IP
# and 0.0.0.0 both mean "all interfaces"; an empty published port means Docker
# picks one.
_Binding = tuple[str, str, int, str]


def _norm_host_ip(ip: Any) -> str:
    ip = str(ip or "").strip().strip("[]")
    return ip or "0.0.0.0"


def _norm_published(port: Any) -> str:
    port = str(port or "").strip()
    return "" if port == "0" else port


def _published_from_config(cfg: dict[str, Any], service: str) -> set[_Binding] | None:
    """The bindings `docker compose config --format json` gives a service, or
    None when the service is not in the resolved file at all."""
    svc = (cfg.get("services") or {}).get(service)
    if not isinstance(svc, dict):
        return None
    out: set[_Binding] = set()
    for p in svc.get("ports") or []:
        if not isinstance(p, dict):
            continue
        out.add(
            (
                _norm_host_ip(p.get("host_ip")),
                _norm_published(p.get("published")),
                int(p.get("target") or 0),
                str(p.get("protocol") or "tcp").lower(),
            )
        )
    return out


def _published_from_container(attrs: dict[str, Any]) -> set[_Binding]:
    """The bindings a live container was created with.

    Read from HostConfig.PortBindings (what was asked for), not
    NetworkSettings.Ports, which reports a 0.0.0.0 binding twice (IPv4 and ::).
    """
    bindings = ((attrs.get("HostConfig") or {}).get("PortBindings")) or {}
    out: set[_Binding] = set()
    for key, hosts in bindings.items():
        port, _, proto = str(key).partition("/")
        for h in hosts or [{}]:
            h = h or {}
            out.add(
                (
                    _norm_host_ip(h.get("HostIp")),
                    _norm_published(h.get("HostPort")),
                    int(port),
                    (proto or "tcp").lower(),
                )
            )
    return out


def _describe(bindings: set[_Binding]) -> str:
    if not bindings:
        return t("update.no_host_port")
    return ", ".join(
        f"{ip if ':' not in ip else f'[{ip}]'}:{pub or '(random)'}->{target}/{proto}"
        for ip, pub, target, proto in sorted(bindings)
    )


def _port_drift(pairs: list[tuple[str, set[_Binding]]], cfg: dict[str, Any]) -> list[str]:
    """One line per service whose resolved ports differ from its live ones."""
    lines: list[str] = []
    for service, live in pairs:
        wanted = _published_from_config(cfg, service)
        if wanted is None:
            lines.append(t("update.drift.missing", service=service))
        elif wanted != live:
            lines.append(t("update.drift.ports", service=service, live=_describe(live), wanted=_describe(wanted)))
    return lines


def _self_container(client: docker.DockerClient):
    """The worker's own container, or None outside Docker.

    The container hostname defaults to the short container id (the documented
    compose file sets container_name, not hostname), so gethostname() resolves
    directly; the documented container name is the fallback for installs that
    do set a hostname.
    """
    import socket as _socket

    for candidate in (_socket.gethostname(), "cashpilot-worker"):
        try:
            return client.containers.get(candidate)
        except (NotFound, APIError):
            continue
    return None


#: The image to run the fence helper and the probes from when the worker cannot
#: inspect its own container. The Home Assistant add-on hides its container from
#: the worker on purpose (it holds the host's raw socket), so it names the worker
#: image here, pinned by digest.
HELPER_IMAGE_ENV = "CASHPILOT_HELPER_IMAGE"


def helper_image(client: docker.DockerClient, fallback: bool = True) -> str | None:
    """The image the worker's helpers and probes run from.

    Its own container's image when it can see that container; else the image
    CASHPILOT_HELPER_IMAGE names; else, with ``fallback``, the published worker
    image of this version, which the fence helper has always fallen back to.
    """
    me = _self_container(client)
    image = ((me.attrs or {}).get("Image") or None) if me is not None else None
    if image:
        return image
    named = os.getenv("CASHPILOT_HELPER_IMAGE", "").strip()
    if named:
        if len(named) <= custom_services.IMAGE_MAX_LEN and custom_services.IMAGE_REF.fullmatch(named):
            return named
        logger.warning("%s=%r is not an image reference; ignored", HELPER_IMAGE_ENV, named)
    if not fallback:
        return None
    from app import version

    return f"drumsergio/cashpilot-worker:{version.current()}"


def _compose_project(container: Any) -> dict[str, str]:
    labels = (container.attrs.get("Config", {}) or {}).get("Labels") or {}
    return {
        "working_dir": labels.get("com.docker.compose.project.working_dir") or "",
        "config_files": labels.get("com.docker.compose.project.config_files") or "",
        "project": labels.get("com.docker.compose.project") or "",
        # Set only when the install was started with --env-file; comma-separated.
        "env_files": labels.get("com.docker.compose.project.environment_file") or "",
    }


def self_update_info() -> dict[str, Any]:
    """What an update here would actually do — facts, no side effects."""
    locked = upgrade_locked()
    client = _get_client()
    me = _self_container(client)
    info: dict[str, Any] = {
        "compose_managed": False,
        "working_dir": "",
        "project": "",
        "worker_image": "",
        "ui_image": "",
        "updater_running": False,
        "docker_access": docker_access(),
        "proxy_policy_current": proxy_policy_current(),
        "proxy_policy_fix": proxy_policy_fix(),
        # CASHPILOT_UPGRADE_MODE on this worker: the dashboard offers no update.
        "upgrade_lock": locked,
    }
    if me is not None:
        project = _compose_project(me)
        info["compose_managed"] = bool(project["working_dir"])
        info["working_dir"] = project["working_dir"]
        info["project"] = project["project"]
        info["worker_image"] = (me.attrs.get("Config", {}) or {}).get("Image") or ""
    try:
        ui = client.containers.get("cashpilot-ui")
        info["ui_image"] = (ui.attrs.get("Config", {}) or {}).get("Image") or ""
    except NotFound:
        pass
    except APIError as exc:
        # The proxy's owner isolation keeps the worker away from the dashboard's
        # container, so the update below recreates the worker only and the
        # dashboard on this server is updated by hand.
        info["ui_by_hand"] = proxy_refusal(exc) is not None
    with contextlib.suppress(NotFound, APIError):
        updater = client.containers.get(UPDATER_NAME)
        info["updater_running"] = updater.status == "running"
    return info


#: Where the preflight writes the resolved config inside its own container.
_PREFLIGHT_OUT = "/tmp/cashpilot-compose-config.json"
#: Label on preflight containers, so a leftover one can be found and removed.
_PREFLIGHT_LABEL = "cashpilot.updater=check"


def _remove_leftover_checks(client: docker.DockerClient) -> None:
    """Remove preflight containers an interrupted check left behind.

    Their filesystem holds a resolved compose file, secrets included.
    """
    with contextlib.suppress(Exception):
        for old in client.containers.list(all=True, filters={"label": _PREFLIGHT_LABEL}):
            with contextlib.suppress(Exception):
                old.remove(force=True)


def _read_file_from_container(container: Any, path: str) -> bytes:
    """One regular file out of a (possibly exited) container."""
    import io as _io
    import tarfile as _tarfile

    stream, _stat = container.get_archive(path)
    buf = _io.BytesIO(b"".join(stream))
    with _tarfile.open(fileobj=buf) as tar:
        for member in tar:
            if member.isfile():
                fh = tar.extractfile(member)
                if fh is not None:
                    return fh.read()
    raise ValueError(t("err.orchestrator.not_file_archive", path=path))


def _ensure_updater_image(client: docker.DockerClient) -> None:
    """Pull the helper image if this host does not have it yet.

    ``containers.run`` pulls a missing image by itself only when the daemon
    answers "No such image". Behind the socket proxy the create is refused
    before it reaches the daemon, with the proxy's own 404 ("owner policy
    could not resolve image"), so ``run`` raised instead of pulling, and the
    first in-app update on a proxied install failed with "Docker refused to
    start the update helper". Pulling first works the same with or without
    the proxy.
    """
    try:
        client.images.get(UPDATER_IMAGE)
        return
    except NotFound:
        pass
    except APIError as exc:
        refusal = proxy_refusal(exc)
        if refusal:
            raise SelfUpdateUnavailable(t("err.orchestrator.not_updating_2", refusal=refusal)) from exc
        logger.warning("Could not check for the update helper image: %s", exc)
    except Exception as exc:  # noqa: BLE001 - a read timeout or a dropped socket: the pull below reports it
        logger.warning("Could not check for the update helper image: %s", type(exc).__name__)
    try:
        # The client's read timeout (60 s by default) ends a pull that stalls;
        # a slow pull that keeps sending progress goes on.
        client.images.pull(UPDATER_IMAGE)
    except APIError as exc:
        logger.warning("Could not pull the update helper image %s: %s", UPDATER_IMAGE, exc)
        refusal = proxy_refusal(exc)
        if refusal:
            raise SelfUpdateUnavailable(t("err.orchestrator.not_updating_2", refusal=refusal)) from exc
        raise RuntimeError(t("err.orchestrator.docker_could_not_pull_update", updater_image=UPDATER_IMAGE)) from exc
    except Exception as exc:  # noqa: BLE001 - a read timeout or a dropped socket, not a daemon answer
        logger.warning("Pulling the update helper image %s did not finish: %s", UPDATER_IMAGE, type(exc).__name__)
        raise RuntimeError(t("err.orchestrator.docker_could_not_pull_update", updater_image=UPDATER_IMAGE)) from exc


def _resolve_compose_config(
    client: docker.DockerClient,
    working_dir: str,
    environment: dict[str, str],
    services: list[str],
    volumes: dict[str, dict[str, str]],
) -> dict[str, Any]:
    """Resolve the compose file exactly as the updater will, without a socket.

    Same image, same project and env-file mounts (read-only here), same
    environment. The resolved file carries every interpolated secret from .env
    (session, encryption and API keys), so it is written to a file inside the
    check container and copied out, never printed: stdout would hand it to the
    daemon's log driver. Raises SelfUpdateUnavailable when Compose rejects the
    file, RuntimeError when the check itself cannot run.
    """
    import json as _json

    _remove_leftover_checks(client)
    try:
        check = client.containers.run(
            UPDATER_IMAGE,
            command=["docker", "compose", "config", "--format", "json", "-o", _PREFLIGHT_OUT, *services],
            working_dir=working_dir,
            volumes={path: {**spec, "mode": "ro"} for path, spec in volumes.items()},
            environment=environment,
            labels={"cashpilot.updater": "check"},
            security_opt=["no-new-privileges:true"],
            detach=True,
        )
    except APIError as exc:
        logger.warning("Self-update preflight failed to start: %s", exc)
        refusal = proxy_refusal(exc)
        if refusal:
            raise SelfUpdateUnavailable(t("err.orchestrator.not_updating_2", refusal=refusal)) from exc
        raise RuntimeError(t("err.orchestrator.docker_refused_start_update_helper")) from exc
    try:
        try:
            status = check.wait(timeout=_PREFLIGHT_TIMEOUT)
            err = check.logs(stdout=False, stderr=True)
        except Exception as exc:  # timeout (requests) or daemon error
            logger.warning("Self-update preflight did not finish: %s", exc)
            raise RuntimeError(t("err.orchestrator.update_check_did_not_finish")) from exc
        code = status.get("StatusCode", 1) if isinstance(status, dict) else 1
        err_text = (err or b"").decode("utf-8", "replace").strip()
        if code != 0:
            raise SelfUpdateUnavailable(
                t("err.orchestrator.not_updating_docker_compose_rejected", detail=err_text[-600:] or f"exit {code}")
            )
        try:
            out = _read_file_from_container(check, _PREFLIGHT_OUT)
            cfg = _json.loads(out.decode("utf-8", "replace"))
        except Exception as exc:
            raise RuntimeError(t("err.orchestrator.update_check_returned_unreadable_output")) from exc
        if not isinstance(cfg, dict):
            raise RuntimeError(t("err.orchestrator.update_check_returned_unreadable_output"))
        return cfg
    finally:
        with contextlib.suppress(Exception):
            check.remove(force=True)


def _proxy_bind_roots() -> list[str]:
    """The host folders the proxy lets containers bind, as the worker was told.

    The compose file hands the proxy and the worker the same two variables, so
    the worker can refuse an update the proxy would refuse, with a sentence
    instead of a 403 halfway through.
    """
    return _bind_entries(os.getenv("CASHPILOT_COMPOSE_DIR", ""), *os.getenv(BIND_MOUNTS_ENV, "").split(","))


def _bind_entries(*raws: str) -> list[str]:
    entries: list[str] = []
    for raw in raws:
        # Taken exactly as the proxy reads them: an entry padded with spaces is
        # not a path to it, so it opens nothing here either.
        if raw.startswith("/") and raw == raw.strip():
            entries.append(raw.rstrip("/") or "/")
    return entries


def proxy_bind_mounts() -> list[str]:
    """The host paths CASHPILOT_PROXY_BIND_MOUNTS lists, each one bindable as itself only."""
    return _bind_entries(*os.getenv(BIND_MOUNTS_ENV, "").split(","))


#: Host paths a listed path may not be, hold or sit under. Write access to any
#: of them is root on the host: the Docker socket and the engine's own files,
#: the kernel's interfaces, and the programs and settings root runs.
_BIND_NEVER = (
    "/etc",
    "/boot",
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/proc",
    "/sys",
    "/dev",
    "/var/lib/docker",
    "/var/lib/containerd",
    "/run/docker.sock",
    "/run/docker",
    "/run/containerd",
    "/run/podman",
    "/run/user",
)
#: Host paths a listed path may not be or hold, though it may sit under them:
#: /root/cashpilot is a usual compose folder, /root itself holds root's .ssh.
_BIND_NEVER_HOLD = ("/root", "/home")


def _bind_views(path: str, resolve: bool = True) -> set[str]:
    """The spellings of one listed path to compare, all case-folded (a deny check).

    ``/var/run`` is a link to ``/run`` on nearly every host, so a path under
    either is compared under both. The worker's own realpath is added too: it
    cannot see the host's links, but a refusal costs nothing when it agrees.
    ``resolve=False`` leaves the realpath out, for the checks that let a pair
    through: a link must only ever add refusals.
    """
    plain = os.path.normpath("/" + path.lstrip("/"))
    views = {plain, os.path.realpath(plain)} if resolve else {plain}
    for view in list(views):
        if view == "/var/run" or view.startswith("/var/run/"):
            views.add("/run" + view[len("/var/run") :])
    return {view.casefold() for view in views}


def _holds(outer: str, inner: str) -> bool:
    """True when ``inner`` is ``outer`` or a path under it (both case-folded)."""
    return outer == "/" or inner == outer or inner.startswith(outer + "/")


def _bind_entry_spelling(raw: str, env: str) -> str | None:
    """Why one listed path is not a path the proxy and the worker read alike, or None."""
    if raw != raw.strip() or not raw.startswith("/"):
        return (
            f"{env} lists {raw!r}, which is not an absolute path written without spaces. "
            "The proxy would read it differently from the worker."
        )
    if bind_source_untidy(raw):
        return (
            f"{env} lists {raw}, written with '//', '.' or '..'. Write it as {os.path.normpath('/' + raw.lstrip('/'))}."
        )
    return None


def bind_list_problem(mounts: tuple[str, ...] | list[str] = (), docker_root: str = "") -> str | None:
    """Why this worker must not start with its CASHPILOT_COMPOSE_DIR and CASHPILOT_PROXY_BIND_MOUNTS, or None.

    The socket proxy lets the worker bind each listed path exactly and nothing
    else, and it compares text only: it never sees the host's folders. So a
    compromised worker could still reach the host's root through the list
    itself when the list allows it:

    * an entry that is ``/``, the Docker socket, a folder that holds either,
      or a system folder (``/etc``, ``/usr``, ``/var/lib/docker`` and the rest
      of _BIND_NEVER), is root in one bind;
    * one entry inside another, the compose folder counted: a container that
      binds the outer one replaces the inner one with a link to ``/``, and a
      second container that binds the inner one gets the host's root;
    * an entry that is a host folder the worker itself mounts (its ``/data``
      or the proxy's socket folder): a container gets the worker's keys or
      the socket in one bind;
    * an entry inside such a folder, or holding one: the same two steps as
      above, the first one done by the worker;
    * an empty entry (``/a,``), which the proxy reads as a prefix of every path.

    ``mounts`` are the host sources of the worker's own bind mounts and
    ``docker_root`` is the engine's data folder, both read from Docker when it
    answers (bind_list_problem_from_docker). The answer names the entries.
    """
    compose_raw = os.getenv(COMPOSE_DIR_ENV, "")
    binds_raw = os.getenv(BIND_MOUNTS_ENV, "")
    entries: list[tuple[str, str]] = []
    if compose_raw:
        if "," in compose_raw:
            return (
                f"{COMPOSE_DIR_ENV}={compose_raw} holds a comma. The socket proxy splits its list on commas, so it "
                "would read this as more than one path. Move the compose folder to a path without a comma."
            )
        entries.append((compose_raw, COMPOSE_DIR_ENV))
    if binds_raw:
        for raw in binds_raw.split(","):
            if not raw:
                return (
                    f"{BIND_MOUNTS_ENV}={binds_raw} has an empty entry. The socket proxy reads an empty entry as "
                    "the start of every path, so it would let a container bind any folder on the host. "
                    "Remove the extra comma."
                )
            entries.append((raw, BIND_MOUNTS_ENV))
    if not entries:
        return None
    for raw, env in entries:
        if why := _bind_entry_spelling(raw, env):
            return why

    never = [*_BIND_NEVER, *([docker_root.rstrip("/")] if docker_root.startswith("/") else [])]
    for raw, env in entries:
        views = _bind_views(raw)
        if "/" in views:
            return (
                f"{env} lists /, the host's root folder. A container that binds it is root on this host. "
                "List only folders that belong to your services."
            )
        for system in never:
            key = system.casefold()
            if any(_holds(view, key) or _holds(key, view) for view in views):
                return (
                    f"{env} lists {raw}, which is, holds or sits under {system}. A container that binds it can "
                    "become root on this host. List only folders that belong to your services."
                )
        for system in _BIND_NEVER_HOLD:
            if any(_holds(view, system) for view in views):
                return (
                    f"{env} lists {raw}, which is or holds {system}. A container that binds it can become root "
                    "on this host. List only folders that belong to your services."
                )

    for i, (raw_a, env_a) in enumerate(entries):
        for raw_b, env_b in entries[i + 1 :]:
            views_a, views_b = _bind_views(raw_a), _bind_views(raw_b)
            if _bind_views(raw_a, resolve=False) & _bind_views(raw_b, resolve=False):
                continue  # the same folder listed twice opens nothing more
            for outer, outer_env, inner, inner_env, outer_views, inner_views in (
                (raw_a, env_a, raw_b, env_b, views_a, views_b),
                (raw_b, env_b, raw_a, env_a, views_b, views_a),
            ):
                if any(_holds(o, i_) for o in outer_views for i_ in inner_views):
                    return (
                        f"{inner} ({inner_env}) sits inside {outer} ({outer_env}). A container that binds "
                        f"{outer} could replace {inner} with a link to /, and a second container that binds "
                        f"{inner} would get this host's root folder. Keep every listed path apart from the others "
                        "and from the compose folder."
                    )

    for source in mounts:
        if not str(source).startswith("/"):
            continue
        mine = _bind_views(str(source))
        for raw, env in entries:
            views = _bind_views(raw)
            # No exception for the same folder: no shipped setup has the worker
            # bind a path it lists (the update helper, not the worker, binds the
            # compose folder), and the worker's own binds are its /data and the
            # proxy's socket folder, which no container may get.
            if views & mine:
                return (
                    f"{env} lists {raw}, a folder this worker mounts itself. A container that binds it gets "
                    "what the worker keeps there: its keys and state, or the proxy's Docker socket. List only "
                    "folders that belong to your services."
                )
            if any(_holds(m, v) for m in mine for v in views):
                return (
                    f"{env} lists {raw}, inside {source}, which this worker mounts itself. A compromised worker "
                    f"could replace {raw} with a link to / and then bind it. List a folder outside {source}."
                )
            if any(_holds(v, m) for v in views for m in mine):
                return (
                    f"{env} lists {raw}, which holds {source}, a folder this worker mounts itself. A container "
                    f"that binds {raw} could replace {source} with a link to /. List a folder that does not "
                    f"hold {source}."
                )
    return None


class BindListUnchecked(Exception):
    """Docker answered, but could not say what bind_list_problem_from_docker needs. Ask again later."""


def bind_list_problem_from_docker(client: Any) -> str | None:
    """bind_list_problem with what only Docker knows: this worker's own host folders and the engine's.

    None when nothing is listed or the list is safe. Raises BindListUnchecked
    when Docker cannot say yet: an empty answer would pass an entry inside a
    folder the worker mounts, so the caller keeps the check pending instead.
    """
    if not (os.getenv(COMPOSE_DIR_ENV, "") or os.getenv(BIND_MOUNTS_ENV, "")):
        return None
    try:
        me = _self_container(client)
    except Exception as exc:  # noqa: BLE001 - any failure means "not known yet"
        raise BindListUnchecked(f"could not read this worker's own container: {exc}") from exc
    if me is None:
        # _self_container also answers None when Docker refused the lookup.
        raise BindListUnchecked("could not find this worker's own container")
    mounts = [
        str(m.get("Source") or "")
        for m in (me.attrs or {}).get("Mounts") or []
        if isinstance(m, dict) and m.get("Type") == "bind"
    ]
    try:
        docker_root = str((client.info() or {}).get("DockerRootDir") or "")
    except Exception as exc:  # noqa: BLE001 - same
        raise BindListUnchecked(f"could not read Docker's data folder: {exc}") from exc
    return bind_list_problem(mounts, docker_root)


def bind_source_plain(source: str) -> str:
    """The one spelling of a bind source the worker matches against the list.

    A trailing slash goes; nothing else is tidied. The kernel resolves
    ``link/..`` through the link, so ``/listed/link/..`` is wherever the link
    points, not ``/listed``, and the proxy compares the text as written, so it
    refuses ``//listed`` or ``/./listed`` after the running container is gone.
    """
    return source.rstrip("/") or "/"


def bind_source_untidy(source: str) -> bool:
    """True when a bind source has ``.``, ``..`` or an empty part, so it is not plain."""
    plain = bind_source_plain(source)
    return any(part in ("", ".", "..") for part in plain.split("/")[1:]) and plain != "/"


def _plain_source(source: str) -> str:
    return bind_source_plain(source) if source.startswith("/") else source


def _plain_bind_sources(
    volumes: dict[str, dict[str, str]] | list[str] | None,
) -> dict[str, dict[str, str]] | list[str] | None:
    """A deploy's mounts with the trailing slash gone from each host path.

    Docker mounts ``/a/`` and ``/a`` alike, and the worker's checks read them
    alike (bind_source_plain), but the socket proxy compares the text it is
    sent with the entry it was given: since sockguard 2.4.10 it refuses
    ``/a/`` when ``/a`` is listed. Sent plain, a path the worker let through
    is one the proxy lets through too. When two keys are spellings of one
    path, a dict keyed by source cannot hold both, so the mounts come back as
    the strings the Docker SDK would make of them (mode, ``ro`` and
    propagation kept), each source plain and none dropped.
    """
    if isinstance(volumes, list):
        return [":".join([_plain_source(entry.split(":", 1)[0]), *entry.split(":", 1)[1:]]) for entry in volumes]
    if not volumes:
        return volumes
    plain: dict[str, dict[str, str]] = {}
    for source, spec in volumes.items():
        if _plain_source(source) in plain:
            return [bind for src, sp in volumes.items() for bind in convert_volume_binds({_plain_source(src): sp})]
        plain[_plain_source(source)] = spec
    return plain


def _inside(path: str, folder: str) -> bool:
    return path != folder and (folder == "/" or path.startswith(folder + "/"))


def proxy_bind_refusal(source: str, entries: list[str]) -> str | None:
    """Why a deploy may not bind this host path behind the proxy, or None when it may.

    A bind source must be exactly one of the listed host paths, never a folder
    under one: a container that can write into a listed folder could plant
    ``link -> /`` there, and a second deploy binding ``<folder>/link`` would
    get the host's root (docs/security-defaults.md). For the same reason a
    listed path with another listed path inside it binds neither: the outer
    one's container could swap the inner one for a link. The answer names the
    exact line to change.
    """
    if bind_source_untidy(source):
        plain = os.path.normpath("/" + source.lstrip("/"))
        return t("err.orchestrator.bind_untidy_write_as", bind_mounts_env=BIND_MOUNTS_ENV, plain=plain)
    path = bind_source_plain(source)
    if path in entries:
        nested = next((e for e in entries if _inside(e, path) or _inside(path, e)), None)
        if nested is None:
            return None
        outer, inner = (path, nested) if _inside(nested, path) else (nested, path)
        return t(
            "err.orchestrator.bind_both_listed_keep_one", outer=outer, inner=inner, bind_mounts_env=BIND_MOUNTS_ENV
        )
    outer = [e for e in entries if _inside(path, e)]
    if outer:
        return t(
            "err.orchestrator.bind_exact_paths_only_take_out",
            bind_mounts_env=BIND_MOUNTS_ENV,
            path=path,
            outer=", ".join(outer),
            n=len(outer),
        )
    return t("err.orchestrator.bind_exact_paths_only", bind_mounts_env=BIND_MOUNTS_ENV, path=path)


def _outside_proxy_roots(volumes: dict[str, Any] | list[str] | None) -> list[tuple[str, str]]:
    """Host paths in a deploy's mounts a deploy may not bind, each with why; [] when not proxied.

    Deploys bind only the exact paths in CASHPILOT_PROXY_BIND_MOUNTS, the same
    rule worker_api applies, so a kept mount under a listed folder is refused too.
    """
    if not proxied() or not volumes:
        return []
    sources = [str(v).split(":", 1)[0] for v in volumes] if isinstance(volumes, list) else list(volumes)
    entries = proxy_bind_mounts()
    refused = [(src, proxy_bind_refusal(src, entries)) for src in sources if src.startswith("/")]
    return [(src, why) for src, why in refused if why]


def _compose_device_path(entry: Any) -> str:
    if isinstance(entry, dict):
        return str(entry.get("source") or "")
    return str(entry).split(":", 1)[0]


def _proxy_compose_refusals(cfg: dict[str, Any], services: list[str]) -> list[str]:
    """What, in the resolved compose file, the socket proxy would refuse to create.

    The update helper recreates the UI and the worker through the proxy, so a
    service with a GPU, a device or a host folder outside the allowed ones would
    fail after Compose has started. Listed per service, so the operator knows
    which line to change.
    """
    roots = _proxy_bind_roots()
    caps = set(socket_policy.ALLOWED_CAPABILITIES)
    found: list[str] = []
    for name in services:
        svc = (cfg.get("services") or {}).get(name)
        if not isinstance(svc, dict):
            continue
        why: list[str] = []
        for vol in svc.get("volumes") or []:
            if isinstance(vol, dict) and vol.get("type") == "bind":
                source = str(vol.get("source") or "")
                # Exactly a listed path, as the proxy reads it since sockguard
                # 2.4.10: a folder under one is refused too.
                if source.startswith("/") and source not in roots:
                    why.append(t("update.asks.folder", source=source))
        for dev in svc.get("devices") or []:
            if _compose_device_path(dev) not in socket_policy.ALLOWED_DEVICES:
                why.append(t("update.asks.device", device=_compose_device_path(dev)))
        reservations = ((svc.get("deploy") or {}).get("resources") or {}).get("reservations") or {}
        if svc.get("gpus") or reservations.get("devices"):
            why.append(t("update.asks.gpu"))
        if svc.get("privileged"):
            why.append(t("update.asks.privileged"))
        extra_caps = sorted({str(c).upper().removeprefix("CAP_") for c in svc.get("cap_add") or []} - caps)
        if extra_caps:
            why.append(t("update.asks.caps", caps=", ".join(extra_caps)))
        for key in ("pid", "ipc", "userns_mode", "cgroup"):
            if str(svc.get(key) or "").startswith("host"):
                why.append(t("update.asks.namespace", namespace=key))
        security_opt = [str(o).replace("=", ":").replace(" ", "") for o in svc.get("security_opt") or []]
        if not any(o in ("no-new-privileges", "no-new-privileges:true") for o in security_opt):
            why.append(t("update.asks.no_new_privileges"))
        for opt in security_opt:
            if opt in ("seccomp:unconfined", "apparmor:unconfined", "systempaths:unconfined"):
                why.append(opt)
        runtime = svc.get("runtime")
        if runtime and runtime not in socket_policy.ALLOWED_RUNTIMES:
            why.append(t("update.asks.runtime", runtime=runtime))
        if why:
            found.append(t("update.asks", name=name, why=", ".join(why)))
    return found


def _proxy_volume(me: Any) -> str:
    """The socket volume this worker mounts, whatever its compose file calls it.

    A worker updated to this image from an older compose file still has the
    proxy's socket in cashpilot-docker-api; mounting the new name there would
    hand the helper an empty volume and no Docker.
    """
    for mount in (getattr(me, "attrs", None) or {}).get("Mounts") or []:
        if mount.get("Type") == "volume" and mount.get("Destination") == PROXY_SOCKET_DIR and mount.get("Name"):
            return str(mount["Name"])
    return PROXY_VOLUME


def _env_file_source(path: str) -> str:
    """What the update helper binds to read an env file behind the proxy.

    The proxy lets a container bind only a path listed exactly (sockguard
    2.4.10), so the file itself when it is listed, else the nearest listed
    folder above it, else the file's own folder, which _check_proxy_binds
    then names as the entry to add.
    """
    roots = _proxy_bind_roots()
    if path in roots:
        return path
    folder = os.path.dirname(path)
    while folder not in ("", "/"):
        if folder in roots:
            return folder
        parent = os.path.dirname(folder)
        if parent == folder:
            # A path that starts with "//" climbs to "//", whose dirname is
            # itself: stop there instead of looping forever.
            break
        folder = parent
    return os.path.dirname(path)


def _check_proxy_binds(working_dir: str, extra_paths: list[str]) -> None:
    """Refuse, with the line to paste, an update the proxy would not let bind its folders."""
    compose_dir = os.getenv("CASHPILOT_COMPOSE_DIR", "").strip().rstrip("/")
    if compose_dir != working_dir.rstrip("/"):
        # working_dir is the path Compose itself ran in. Under a webhook or a
        # deployer container (Portainer and the like) that path is inside the
        # deployer and may not exist on this host; the helper binds it as is,
        # so no other value would work either: the deployer has to update.
        raise SelfUpdateUnavailable(
            t(
                "err.orchestrator.update_helper_needs_your_compose",
                working_dir=working_dir,
                compose_dir_env=COMPOSE_DIR_ENV,
            )
        )
    roots = _proxy_bind_roots()
    outside = [p for p in extra_paths if p not in roots]
    if outside:
        raise SelfUpdateUnavailable(
            t(
                "err.orchestrator.install_reads_settings_outside_your",
                outside=", ".join(outside),
                bind_mounts_env=BIND_MOUNTS_ENV,
                manual_update=_MANUAL_UPDATE,
            )
        )


#: The newest release whose worker cannot read the records of a half-done copy
#: move or tunnel promotion (proxy_tunnel.half_done_changes). Every later
#: release is cut from a main that has them.
LAST_RELEASE_WITHOUT_CHANGE_RECORDS = "3.4.0"


def _may_predate_change_records(tag: str) -> bool:
    """Whether the worker image ``tag`` may be a release without the change records.

    An exact release is judged by its number. An alias (``3``, ``3.4``) pulls
    the newest release of its series: one above LAST_RELEASE_WITHOUT_CHANGE_RECORDS
    is newer, and one that holds it is newer only when it holds this worker's own
    newer release too. A tag that names no release (``latest``, a manual build)
    or a digest alone cannot be judged before the pull, so it goes ahead."""
    wanted = version.release_tuple(tag)
    last = version.release_tuple(LAST_RELEASE_WITHOUT_CHANGE_RECORDS) or ()
    if wanted is None:
        return False
    if len(wanted) >= len(last):
        return not version.is_newer(tag, LAST_RELEASE_WITHOUT_CHANGE_RECORDS)
    series = last[: len(wanted)]
    if wanted != series:
        return wanted < series
    own = version.release_tuple(version.current())
    return not (
        own is not None
        and own[: len(wanted)] == wanted
        and version.is_newer(version.current(), LAST_RELEASE_WITHOUT_CHANGE_RECORDS)
    )


def _hold_changes_for_downgrade(cfg: dict[str, Any], service: str) -> bool:
    """Refuse an update to a worker that cannot finish a recorded copy move or tunnel promotion.

    Such a worker reads the records as something else: it refuses the move, or
    deletes the staged tunnel of a promotion without giving the final name back.
    Refused only for a tag that may name such a release (_may_predate_change_records),
    and only while one is half done. Whether the update is such a
    downgrade: then no new move or promotion starts until its updater is gone
    (proxy_tunnel.hold_changes_for_downgrade), and the caller labels that
    updater DOWNGRADE_LABEL and says whether it started (proxy_tunnel.downgrade_started)."""
    image = str(((cfg.get("services") or {}).get(service) or {}).get("image") or "")
    if not _may_predate_change_records(_split_image(image)[1]):
        return False
    from app import proxy_tunnel  # here: proxy_tunnel imports this module

    try:
        pending = proxy_tunnel.hold_changes_for_downgrade()
    except OSError:
        # Unread is not none: the records may hold one.
        pending = [os.path.basename(proxy_tunnel.MOVE_MARKER), os.path.basename(proxy_tunnel.PROMOTION_MARKER)]
    if pending:
        raise SelfUpdateUnavailable(
            t("err.orchestrator.not_downgrading_mid_change", image=image, names=", ".join(pending))
        )
    return True


#: One self-update at a time in this worker: a second, started while the first
#: still resolves its config, would replace the first's hold on copy moves.
_self_update_lock = threading.Lock()
#: On the updater of a downgrade: while it runs, no copy move or tunnel
#: promotion starts (proxy_tunnel._downgrade_running).
DOWNGRADE_LABEL = "cashpilot.updater.downgrade"


def spawn_self_update() -> dict[str, Any]:
    """Start the one-shot updater helper and return its identity.

    Raises SelfUpdateUnavailable when this install has no compose project to
    update (not deployed via Compose, or the worker cannot see itself), and
    when an update is already running, and before touching Docker when the
    operator locked this worker with CASHPILOT_UPGRADE_MODE.
    """
    _refuse_if_upgrade_locked()
    if not _self_update_lock.acquire(blocking=False):
        raise SelfUpdateUnavailable(t("err.orchestrator.update_already_running"))
    try:
        return _spawn_self_update()
    finally:
        _self_update_lock.release()


def _spawn_self_update() -> dict[str, Any]:
    client = _get_client()
    me = _self_container(client)
    if me is None:
        raise SelfUpdateUnavailable(t("err.orchestrator.worker_cannot_identify_own_container"))
    project = _compose_project(me)
    if not project["working_dir"]:
        raise SelfUpdateUnavailable(t("err.orchestrator.install_not_managed_docker_compose"))

    working_dir = project["working_dir"]
    if not working_dir.startswith("/"):
        # Docker Desktop on Windows labels the project with a C:\... path, which
        # the daemon cannot use as a Linux bind target or working directory.
        raise SelfUpdateUnavailable(
            t(
                "err.orchestrator.compose_project_lives_windows_path",
                working_dir=working_dir,
                manual_update=_MANUAL_UPDATE,
            )
        )

    # The update is scoped to the CashPilot services BY NAME, both derived from
    # container labels — never `up -d` on the whole project, which would
    # recreate any unrelated services the operator keeps in the same file.
    # Each service keeps its live container, for the port check below.
    me_labels = (me.attrs.get("Config", {}) or {}).get("Labels") or {}
    services: list[str] = []
    live: list[tuple[str, set[_Binding]]] = []
    my_service = me_labels.get("com.docker.compose.service")
    if my_service:
        services.append(my_service)
        live.append((my_service, _published_from_container(me.attrs)))
    with contextlib.suppress(NotFound, APIError):
        ui = client.containers.get("cashpilot-ui")
        ui_labels = (ui.attrs.get("Config", {}) or {}).get("Labels") or {}
        if ui_labels.get("com.docker.compose.project") == project["project"]:
            ui_service = ui_labels.get("com.docker.compose.service")
            if ui_service and ui_service not in services:
                services.append(ui_service)
                live.append((ui_service, _published_from_container(ui.attrs)))
    if not services:
        raise SelfUpdateUnavailable(
            t("err.orchestrator.worker_container_carries_compose_project", manual_update=_MANUAL_UPDATE)
        )

    environment: dict[str, str] = {}
    if project["config_files"]:
        # Compose separates label paths with commas; COMPOSE_FILE uses colons.
        environment["COMPOSE_FILE"] = project["config_files"].replace(",", ":")
    if project["project"]:
        # Without it Compose names the project after the folder (or `name:` or
        # .env), so an install started with `-p` lands in a second project
        # and `up` fails on the container_name it already uses.
        environment["COMPOSE_PROJECT_NAME"] = project["project"]

    # The project dir is mounted at its own path. An install started with
    # --env-file read its values from those files instead of .env; without them
    # the update would resolve every variable to its default. Pass the same
    # files (Compose's COMPOSE_ENV_FILES, comma-separated like the label) and
    # mount any that live outside the project dir, read-only, at their paths.
    project_mount = {working_dir: {"bind": working_dir}}
    env_mounts: dict[str, dict[str, str]] = {}
    env_files = [f for f in project["env_files"].split(",") if f]
    if env_files:
        if not all(f.startswith("/") for f in env_files):
            raise SelfUpdateUnavailable(
                t(
                    "err.orchestrator.install_reads_settings_path_update",
                    env_files=", ".join(env_files),
                    manual_update=_MANUAL_UPDATE,
                )
            )
        environment["COMPOSE_ENV_FILES"] = ",".join(env_files)
        root = working_dir.rstrip("/") + "/"
        for f in env_files:
            if not f.startswith(root):
                source = _env_file_source(f) if proxied() else f
                env_mounts[source] = {"bind": source, "mode": "ro"}

    if proxied():
        _check_proxy_binds(working_dir, list(env_mounts))

    # Only one update at a time; checked before the preflight so a second
    # click does not even resolve the config.
    try:
        try:
            existing = client.containers.get(UPDATER_NAME)
            if existing.status == "running":
                raise SelfUpdateUnavailable(t("err.orchestrator.update_already_running"))
            # A leftover from an interrupted run — clear it so the fixed name is free.
            existing.remove(force=True)
        except NotFound:
            pass
    except APIError as exc:
        logger.warning("Self-update lock check failed: %s", exc)
        raise RuntimeError(t("err.orchestrator.docker_refused_start_update_helper")) from exc

    _ensure_updater_image(client)
    cfg = _resolve_compose_config(client, working_dir, environment, services, {**project_mount, **env_mounts})
    if proxied():
        refused = _proxy_compose_refusals(cfg, services)
        if refused:
            raise SelfUpdateUnavailable(
                t(
                    "err.orchestrator.not_updating_docker_socket_proxy",
                    refused="; ".join(refused),
                    env=BIND_MOUNTS_ENV,
                    manual=_MANUAL_UPDATE,
                )
            )
    drift = _port_drift(live, cfg)
    if drift:
        if env_files:
            raise SelfUpdateUnavailable(
                t(
                    "err.orchestrator.not_updating_drift_env_files",
                    drift="; ".join(drift),
                    n=len(env_files),
                    files=", ".join(env_files),
                    manual=_MANUAL_UPDATE,
                )
            )
        raise SelfUpdateUnavailable(
            t("err.orchestrator.not_updating_drift", drift="; ".join(drift), manual=_MANUAL_UPDATE)
        )

    if proxied():
        # The helper gets what the worker has: the filtered socket, never the
        # host's. Its compose pull and up then pass the same policy, and
        # --no-deps keeps it from recreating the proxy it is talking through.
        docker_mount = {_proxy_volume(me): {"bind": PROXY_SOCKET_DIR, "mode": "rw"}}
        helper_env = {**environment, "DOCKER_HOST": os.environ["DOCKER_HOST"].strip()}
    else:
        docker_mount = {"/var/run/docker.sock": {"bind": "/var/run/docker.sock", "mode": "rw"}}
        helper_env = environment
    downgrade = bool(my_service) and _hold_changes_for_downgrade(cfg, my_service)
    try:
        updater = client.containers.run(
            UPDATER_IMAGE,
            name=UPDATER_NAME,
            command=["sh", "-c", _updater_script(services)],
            working_dir=working_dir,
            volumes={
                **docker_mount,
                working_dir: {"bind": working_dir, "mode": "rw"},
                **env_mounts,
            },
            environment=helper_env,
            labels={"cashpilot.updater": "true", **({DOWNGRADE_LABEL: "true"} if downgrade else {})},
            security_opt=["no-new-privileges:true"],
            detach=True,
            remove=True,
        )
    except APIError as exc:
        # Two updates racing: the loser's containers.run hits a 409 name
        # conflict on the fixed helper name — that is the already-running
        # answer, not an outage. Anything else from the daemon is.
        if getattr(exc, "status_code", None) == 409:
            # The hold stays a while: the other updater may be a downgrade too.
            raise SelfUpdateUnavailable(t("err.orchestrator.update_already_running_helper_name")) from exc
        if downgrade:
            from app import proxy_tunnel  # here: proxy_tunnel imports this module

            # Refused: no updater to wait for. No answer: it may still start.
            proxy_tunnel.downgrade_started(None if _outcome_unknown(exc) else False)
        logger.warning("Self-update helper failed to start: %s", exc)
        refusal = proxy_refusal(exc)
        if refusal:
            raise SelfUpdateUnavailable(t("err.orchestrator.not_updating_2", refusal=refusal)) from exc
        raise RuntimeError(t("err.orchestrator.docker_refused_start_update_helper")) from exc
    except Exception as exc:
        if downgrade and _outcome_unknown(exc):
            from app import proxy_tunnel  # here: proxy_tunnel imports this module

            proxy_tunnel.downgrade_started(None)  # no answer: it may still start
        raise
    if downgrade:
        from app import proxy_tunnel  # here: proxy_tunnel imports this module

        proxy_tunnel.downgrade_started(True)

    logger.info(
        "Self-update started: helper %s updating %s in %s",
        updater.id[:12],
        ", ".join(services),
        working_dir,
    )
    return {"updater_id": updater.id[:12], "working_dir": working_dir, "services": services}


def _collect_stats(c) -> tuple[float, float, int | None, int | None]:
    """Collect CPU%, memory and cumulative network counters for one container.

    Returns ``(cpu_pct, mem_mb, rx_bytes, tx_bytes)``. The counters are None
    when Docker reports no interfaces — which is what happens for a container on
    the HOST network, where the ``networks`` key is absent entirely. That is not
    zero traffic and must never be reported as such: on a real fleet the single
    busiest service is host-networked.
    """
    try:
        stats = c.stats(stream=False)
        cpu_delta = stats["cpu_stats"]["cpu_usage"]["total_usage"] - stats["precpu_stats"]["cpu_usage"]["total_usage"]
        system_delta = stats["cpu_stats"]["system_cpu_usage"] - stats["precpu_stats"]["system_cpu_usage"]
        num_cpus = stats["cpu_stats"].get(
            "online_cpus",
            len(stats["cpu_stats"]["cpu_usage"].get("percpu_usage", [1])),
        )
        cpu_pct = round((cpu_delta / system_delta) * num_cpus * 100, 2) if system_delta > 0 else 0.0
        mem_mb = round(stats["memory_stats"].get("usage", 0) / (1024 * 1024), 1)
        rx, tx = _network_totals(stats)
        return cpu_pct, mem_mb, rx, tx
    except (KeyError, ZeroDivisionError, APIError):
        # None, not 0.0. A stats call that FAILED tells us nothing about the
        # container's CPU or memory, and 0.00% / 0.0 MB is a measurement — one
        # that reads as "idle" for a container that may be working hard. The
        # network counters on the line above were already None for exactly this
        # reason; the same failure was being reported two different ways.
        return None, None, None, None


def _network_totals(stats: dict[str, Any]) -> tuple[int | None, int | None]:
    """Cumulative rx/tx across every interface, or (None, None) if unreported."""
    networks = stats.get("networks")
    if not isinstance(networks, dict) or not networks:
        return None, None
    rx = tx = 0
    for iface in networks.values():
        if not isinstance(iface, dict):
            continue
        rx += int(iface.get("rx_bytes") or 0)
        tx += int(iface.get("tx_bytes") or 0)
    return rx, tx


#: Concurrent `stats` calls. Bounded because the aim is to stop the heartbeat
#: growing with the container count, not to flood the Docker daemon — an
#: unbounded fan-out on a busy host trades one problem for another.
_STATS_CONCURRENCY = 8


def _collect_stats_bulk(containers: list[Any]) -> dict[str, tuple[float, float, int | None, int | None]]:
    """Stats for many containers at once, keyed by container id.

    `stats(stream=False)` costs ~1-2s per container and was called in a serial
    loop, so a heartbeat took time proportional to the number of containers on
    the host. The loop sleeps AFTER sending, so this stretches the real
    heartbeat interval rather than skipping cycles: at 60s nominal and 180s
    before the UI marks a worker offline, a host would start flapping somewhere
    past 60-80 containers. Today's reference fleet runs ~14 on its busiest
    host, so this is a margin that shrinks as people add services, not a fire.

    The calls are read-only GETs issued through the shared client, which is a
    `requests.Session` subclass backed by urllib3's lock-protected connection
    pool. docker-py has never published a thread-safety guarantee — the
    question is open in their tracker — so this is a deliberate, bounded bet on
    widely-relied-upon behaviour rather than a documented contract.
    """
    if not containers:
        return {}
    results: dict[str, tuple[float, float, int | None, int | None]] = {}
    with ThreadPoolExecutor(max_workers=min(_STATS_CONCURRENCY, len(containers))) as pool:
        futures = {pool.submit(_collect_stats, c): c for c in containers}
        for future in as_completed(futures):
            container = futures[future]
            try:
                results[container.id] = future.result()
            except Exception as exc:
                # One unreadable container must not cost us the whole fleet's
                # stats. None, like _collect_stats: a failed read is not 0% CPU.
                logger.warning("Stats unavailable for %s: %s", getattr(container, "short_id", "?"), exc)
                results[container.id] = (None, None, None, None)
    return results


def _advertised_address(container: Any, slug: str) -> str | None:
    """The value of the ONE env var this service declares as its dial-back address.

    Only a service whose catalog entry sets ``docker.advertised_address_env``
    yields anything, and only that single variable is ever read: container env
    holds credentials, and the heartbeat must never widen into carrying them.
    The Docker LIST API omits ``Config.Env``, so this costs one inspect call —
    but only for declaring services (in practice: storj alone), so the status
    paths stay cheap. None is "nothing to report", covering the undeclared,
    unset and inspect-failed cases alike — absence is not a claim.
    """
    if get_service is None:
        return None
    try:
        service = get_service(slug) or {}
    except Exception:
        return None
    docker_conf = service.get("docker") or {}
    var = docker_conf.get("advertised_address_env")
    if not var or not isinstance(var, str):
        return None
    # Runtime backstop for the CI guard: a catalog edit pointing this at a
    # secret-flagged var must not start exporting a credential into every
    # heartbeat just because a test was skipped.
    for declared in docker_conf.get("env") or []:
        if isinstance(declared, dict) and declared.get("key") == var and declared.get("secret"):
            return None
    try:
        env = (container.client.api.inspect_container(container.id).get("Config") or {}).get("Env") or []
    except Exception:
        return None
    prefix = f"{var}="
    for entry in env:
        if isinstance(entry, str) and entry.startswith(prefix):
            return entry[len(prefix) :] or None
    return None


# What keys identity_digest: the worker's active API key, set by worker_api.
# Unset (the UI process, a test) means no digest at all.
identity_digest_key: Any = None

# Container id -> the identity values it runs with. A container's env never
# changes, so each is inspected once; the cap only bounds a long uptime. The
# digest is made per call, so it follows the key when the worker enrols.
_identity_values: dict[str, dict[str, str]] = {}


def _identity_entry(container: Any, slug: str) -> dict[str, str]:
    """``identity_digest``: a keyed hash of the device ids this container runs with.

    The UI writes a copy's ledger row only when this matches what its deploy
    record derives (catalog.identity_digest), so a copy still running an older
    id is never given a newer one. Only for a service with identity keys, and
    never the ids themselves: they let whoever holds them claim the device.
    """
    if get_service is None or identity_digest is None or identity_keys is None or identity_digest_key is None:
        return {}
    try:
        service = get_service(slug)
        key = identity_digest_key()
    except Exception:
        return {}
    cid = str(getattr(container, "id", "") or "")
    if not service or not cid or not key:
        return {}
    if cid not in _identity_values:
        names = identity_keys(service)
        if not names:
            return {}
        try:
            env_list = (container.client.api.inspect_container(cid).get("Config") or {}).get("Env") or []
        except Exception:
            return {}
        env = dict(e.split("=", 1) for e in env_list if isinstance(e, str) and "=" in e)
        if len(_identity_values) > 1024:
            _identity_values.clear()
        _identity_values[cid] = {name: env.get(name, "") for name in names}
    digest = identity_digest(service, _identity_values[cid], key)
    return {"identity_digest": digest} if digest else {}


def copy_identity_digests(slug: str) -> dict[str, str]:
    """The digest of every copy of ``slug`` on this worker, by copy number, before a removal."""
    digests: dict[str, str] = {}
    for container in service_instances(slug):
        if digest := _identity_entry(container, slug).get("identity_digest"):
            digests[str(_instance_of(container))] = digest
    return digests


def get_status() -> list[dict[str, Any]]:
    """Return live status of all known containers (labeled + image-matched).

    Calls the Docker stats API for every container, which is slow per container
    (~1-2s); the calls are issued concurrently, but this is still far heavier
    than a plain list. Use get_status_cached() for page loads; this is for
    background refresh.
    """
    global _status_cache, _status_cache_time, _status_listed

    _status_listed = False
    try:
        client = _get_client()
    except RuntimeError:
        return []

    # Labeled containers (CashPilot-managed)
    try:
        labeled = client.containers.list(
            all=True,
            filters={"label": f"{LABEL_MANAGED}=true"},
        )
    except Exception as exc:
        # "Ping works, list fails" (daemon 500, read timeout, containerd
        # hiccup) used to escape this function entirely: the heartbeat then
        # shipped containers=[] WITH docker_available=true — a worker that
        # looks online and deliberately empty, while the UI writes a durable
        # check_down for every deployment it can no longer see. Flag the
        # outage so the SAME heartbeat reports blind, and the UI's guard
        # skips the false downtime.
        _mark_listing_failed(exc)
        return []
    seen_ids: set[str] = set()

    results: list[dict[str, Any]] = []
    # Proxied copies and their tunnels are reported on their own
    # (proxy_tunnel.status): they leave from another IP and are not copies of
    # the service. Marked seen so the image match below cannot adopt them.
    seen_ids.update(c.id for c in labeled if is_proxied(c))
    labeled = [c for c in labeled if not is_proxied(c)]
    labeled_stats = _collect_stats_bulk(list(labeled))
    listed = True
    for c in labeled:
        try:
            seen_ids.add(c.id)
            slug = c.labels.get(LABEL_SERVICE, "unknown")
            cpu_pct, mem_mb, net_rx, net_tx = labeled_stats.get(c.id, (None, None, None, None))
            entry = {
                "slug": slug,
                "name": c.name,
                "status": c.status,
                "image": _image_ref(c.image, (c.attrs.get("Config") or {}).get("Image", "")) or str(c.image.short_id),
                "cpu_percent": cpu_pct,
                "memory_mb": mem_mb,
                # Cumulative since container start; None when unavailable.
                "net_rx_bytes": net_rx,
                "net_tx_bytes": net_tx,
                "created": c.attrs.get("Created", ""),
                "container_id": c.short_id,
                "deployed_by": c.labels.get(LABEL_DEPLOYED_BY, "unknown"),
                "category": c.labels.get(LABEL_CATEGORY, ""),
                "instance": _instance_of(c),
                **_shape_entry(c),
                **_layer_entry(c),
                **_stop_facts(c),
                **_identity_entry(c, slug),
                **_state_id_entry(c, slug, client),
                **_fatal_entry(c, slug),
                **_held_entries(c),
            }
            # Present only when the service declares a dial-back address var;
            # the key's absence is "nothing to say", never "checked and fine".
            if advertised := _advertised_address(c, slug):
                entry["advertised_address"] = advertised
            results.append(entry)
        except Exception as exc:
            if _docker_read_failed(exc):
                _mark_listing_failed(exc)
                return []
            listed = False
            logger.warning("Skipping corrupted container %s: %s", getattr(c, "short_id", "?"), exc)

    # Image-matched containers (deployed externally)
    image_map = _build_image_slug_map()
    if image_map:
        try:
            skipped: list[Any] = []
            all_containers = _external_candidates(client, image_map, skipped)
            if skipped:
                listed = False
        except Exception as exc:
            # Same rule as the labeled list: a partial result with the flag
            # still true would show EXTERNAL deployments as down instead of
            # Docker-blind — the exact lie this change removes.
            _mark_listing_failed(exc)
            return []
        # Resolve which externally-deployed containers we actually care about
        # BEFORE fetching stats, so nothing is paid for a container we skip.
        matched: list[tuple[Any, str, str]] = []
        for c in all_containers:
            try:
                if c.id in seen_ids:
                    continue
                image_name = _image_ref(c.image, (c.attrs.get("Config") or {}).get("Image", ""))
                slug = image_map.get(image_name, "")
                if not slug and image_name:
                    slug = image_map.get(_image_repository(image_name), "")
                if slug:
                    seen_ids.add(c.id)
                    matched.append((c, slug, image_name))
            except Exception as exc:
                if _docker_read_failed(exc):
                    _mark_listing_failed(exc)
                    return []
                # Gone since the list: no copy is missed. Anything else may be a
                # copy: _external_candidates kept only containers whose image names
                # a catalog repository (an alias included) or cannot be read.
                if not _container_gone(exc):
                    listed = False
                logger.warning("Skipping corrupted container %s: %s", getattr(c, "short_id", "?"), exc)

        matched_stats = _collect_stats_bulk([c for c, _, _ in matched])
        for c, slug, image_name in matched:
            try:
                cpu_pct, mem_mb, net_rx, net_tx = matched_stats.get(c.id, (None, None, None, None))
                entry = {
                    "slug": slug,
                    "name": c.name,
                    "status": c.status,
                    "image": image_name or str(c.image.short_id),
                    "cpu_percent": cpu_pct,
                    "memory_mb": mem_mb,
                    "net_rx_bytes": net_rx,
                    "net_tx_bytes": net_tx,
                    "created": c.attrs.get("Created", ""),
                    "container_id": c.short_id,
                    "deployed_by": "external",
                    **_layer_entry(c),
                    "category": "",
                    **_state_id_entry(c, slug, client),
                    **_fatal_entry(c, slug),
                }
                # External nodes are the COMMON storj adoption path (the node
                # predates CashPilot) — leaving them out of the address check
                # would blind it for exactly the users most likely to need it.
                if advertised := _advertised_address(c, slug):
                    entry["advertised_address"] = advertised
                results.append(entry)
            except Exception as exc:
                if _docker_read_failed(exc):
                    _mark_listing_failed(exc)
                    return []
                if not _container_gone(exc):
                    listed = False
                logger.warning("Skipping corrupted container %s: %s", getattr(c, "short_id", "?"), exc)

    # Update the cache
    _status_cache = results
    _status_cache_time = time.monotonic()
    _status_listed = listed
    _mark_docker_listed()

    return results


def status_listed() -> bool:
    """Whether the last get_status listed every container it reports on, managed and external.

    get_status answers an empty list when Docker would not list them, and
    skips a container it could not read. Neither means those copies are gone.
    """
    return _status_listed


def get_status_cached(max_age: int = 600) -> list[dict[str, Any]]:
    """Return cached container status, falling back to light query if stale.

    Args:
        max_age: Maximum cache age in seconds (default 10 min).
                 The health check refreshes every 5 min, so 10 min
                 gives a comfortable margin.

    Returns instantly from memory on page loads. If the cache is empty
    (e.g. first load, cache still warming), falls back to the fast
    get_status_light() which skips per-container stats.
    """
    if _status_cache and (time.monotonic() - _status_cache_time) < max_age:
        return _status_cache
    # Cache empty or stale — return fast light status (no CPU/memory)
    # rather than blocking for 20+ seconds on get_status()
    return get_status_light()


def _external_candidates(client: Any, image_map: dict[str, str], skipped: list[Any] | None = None) -> list[Any]:
    """Every container on the host that may run a catalog image, inspected.

    A plain list inspects each container it returns, and on a direct socket
    that is every container on the host, CashPilot's or not. The sparse list
    carries each container's image ID, so a container is inspected only when
    its image's tags or digests name a catalog repository. That is the same
    set of names the match below reads, whatever the container was created
    from: a tag, a local alias of the image, or a bare ID. Each image is read
    once. A container whose image cannot be read, or has no name left, is
    inspected as before. Raises what the list raises, and an inspect that
    Docker did not answer (_docker_read_failed). An inspect Docker answered
    with an error is about that container only: it is left out and added to
    ``skipped``, so the caller knows its list is not whole. A container
    removed in between is left out.
    """
    repos = {_image_repository(k).lower() for k in image_map} - {""}
    names_by_image: dict[str, str | None] = {}

    def image_names(image_id: str) -> str | None:
        if image_id not in names_by_image:
            try:
                attrs = client.images.get(image_id).attrs or {}
                names = [*(attrs.get("RepoTags") or []), *(attrs.get("RepoDigests") or [])]
                names_by_image[image_id] = " ".join(str(n) for n in names).lower()
            except Exception:  # noqa: BLE001 - unknown: the container is inspected as before
                names_by_image[image_id] = None
        return names_by_image[image_id]

    found = []
    for c in client.containers.list(all=True, sparse=True):
        attrs = getattr(c, "attrs", None)
        attrs = attrs if isinstance(attrs, dict) else {}
        image_id = attrs.get("ImageID")
        if image_id:
            names = image_names(str(image_id))
            # An image with no tag and no digest left (its reference was
            # removed while a container still uses it) says nothing: the
            # container's own Config.Image may still be a catalog reference.
            if names and not any(r in names for r in repos):
                continue
        if "Config" not in attrs and callable(getattr(c, "reload", None)):
            try:
                c.reload()
            except NotFound:
                # Removed between the list and the inspect.
                logger.debug("Container %s is gone", getattr(c, "short_id", "?"))
                continue
            except Exception as exc:
                # Docker did not answer: the caller marks Docker blind. An
                # answer about this one container is no outage; it may still
                # be a copy, so the caller's list is partial.
                if _docker_read_failed(exc):
                    raise
                logger.warning("Skipping container %s, its inspect failed: %s", getattr(c, "short_id", "?"), exc)
                if skipped is not None:
                    skipped.append(c)
                continue
        try:
            labels = c.labels
        except Exception:  # noqa: BLE001 - no labels to read: not a helper
            labels = None
        if isinstance(labels, dict) and labels.get(LABEL_RESTORE) == "helper":
            # A restore's own helper runs the catalog image but is not a node:
            # listed, its fingerprint would hide the restored node's.
            continue
        found.append(c)
    return found


def _image_ref(image: Any, created_from: str = "") -> str:
    """The name an image was pulled by: its first tag, else its digest reference.

    An image pulled by digest, as the catalog pins ProxyBase, has no tag at all,
    only ``repo@sha256:...`` in RepoDigests. Reporting its bare ID instead made
    the dashboard compare "sha256" against the catalog's repository and flag a
    current container as outdated.

    ``created_from`` is the reference the container was created with. When that
    is a digest reference it wins: it is exactly what the catalog pinned, while
    RepoDigests is sorted alphabetically and an image can carry several.
    The same holds for a tag: when the image carries the one it was created
    from, that tag wins over whichever Docker lists first.
    """
    if "@sha256:" in created_from:
        return created_from
    tags = image.tags if isinstance(image.tags, list) else []
    if created_from and created_from in tags:
        # One image can carry several tags (busybox:latest and busybox:1.36 on
        # one ID); the one the container was created from is the true answer.
        return created_from
    if image.tags:
        return image.tags[0]
    attrs = getattr(image, "attrs", None)
    digests = attrs.get("RepoDigests") if isinstance(attrs, dict) else None
    return digests[0] if isinstance(digests, list) and digests and isinstance(digests[0], str) else ""


def _image_repository(image_name: str) -> str:
    """The repository of an image reference: no tag, no digest."""
    return image_name.split("@")[0].split(":")[0]


def _build_image_slug_map() -> dict[str, str]:
    """Build a map of Docker image names to service slugs from catalog."""
    if not get_services:
        return {}
    mapping: dict[str, str] = {}
    for svc in get_services():
        docker_conf = svc.get("docker", {})
        image = docker_conf.get("image", "")
        if image:
            # Map both "image" and "image:latest" to the slug
            mapping[image] = svc["slug"]
            if "@" in image:
                # A digest-pinned image: an external container on an older
                # digest of the same repository is still this service.
                mapping[image.split("@")[0]] = svc["slug"]
            elif ":" not in image:
                mapping[f"{image}:latest"] = svc["slug"]
    return mapping


def get_status_light() -> list[dict[str, Any]]:
    """Return container list/status WITHOUT resource stats (fast).

    Only queries Docker for container list + labels, skips the slow
    per-container stats() call. Used when we need fresh container
    states (running/stopped) but don't need CPU/memory numbers.

    Finds containers by cashpilot label OR by matching Docker image
    to known catalog services (for containers deployed externally).
    """
    try:
        client = _get_client()
    except RuntimeError:
        return []

    # First: labeled containers (CashPilot-managed)
    try:
        labeled = client.containers.list(
            all=True,
            filters={"label": f"{LABEL_MANAGED}=true"},
        )
    except Exception as exc:
        # Mirror of get_status: "ping works, list fails" must flag the outage,
        # not serve an empty-but-healthy answer.
        _mark_listing_failed(exc)
        return []
    seen_ids: set[str] = {c.id for c in labeled if is_proxied(c)}
    labeled = [c for c in labeled if not is_proxied(c)]

    results: list[dict[str, Any]] = []
    for c in labeled:
        try:
            seen_ids.add(c.id)
            slug = c.labels.get(LABEL_SERVICE, "unknown")
            entry = {
                "slug": slug,
                "name": c.name,
                "status": c.status,
                "image": _image_ref(c.image, (c.attrs.get("Config") or {}).get("Image", "")) or str(c.image.short_id),
                "cpu_percent": 0.0,
                "memory_mb": 0.0,
                "created": c.attrs.get("Created", ""),
                "container_id": c.short_id,
                "deployed_by": c.labels.get(LABEL_DEPLOYED_BY, "unknown"),
                "category": c.labels.get(LABEL_CATEGORY, ""),
                "instance": _instance_of(c),
                **_shape_entry(c),
                **_layer_entry(c),
                **_stop_facts(c),
                **_fatal_entry(c, slug),
                **_held_entries(c),
            }
            # Same contract as get_status: key present only when declared+set.
            if advertised := _advertised_address(c, slug):
                entry["advertised_address"] = advertised
            results.append(entry)
        except Exception as exc:
            if _docker_read_failed(exc):
                _mark_listing_failed(exc)
                return []
            logger.warning("Skipping corrupted container %s: %s", getattr(c, "short_id", "?"), exc)

    # Second: scan all containers and match by image name
    image_map = _build_image_slug_map()
    if image_map:
        try:
            all_containers = _external_candidates(client, image_map)
        except Exception as exc:
            # Same rule as the labeled list: a partial result with the flag
            # still true would show EXTERNAL deployments as down instead of
            # Docker-blind — the exact lie this change removes.
            _mark_listing_failed(exc)
            return []
        for c in all_containers:
            try:
                if c.id in seen_ids:
                    continue
                image_name = _image_ref(c.image, (c.attrs.get("Config") or {}).get("Image", ""))
                slug = image_map.get(image_name, "")
                if not slug and image_name:
                    slug = image_map.get(_image_repository(image_name), "")
                # Dedupe on container ID only, NOT on slug. get_status does the
                # same, and get_status_cached serves whichever of the two is
                # current -- so a host running two containers of one external
                # image reported two of them or one depending purely on how warm
                # the cache was, with nothing in the code saying so
                # (CashPilot-dw1).
                #
                # Returning every container is the correct side of that
                # disagreement: the UI's per-instance rows exist to show each
                # one, and collapsing them hides a running container from the
                # person who has to manage it.
                if slug:
                    seen_ids.add(c.id)
                    entry = {
                        "slug": slug,
                        "name": c.name,
                        "status": c.status,
                        "image": image_name or str(c.image.short_id),
                        "cpu_percent": 0.0,
                        "memory_mb": 0.0,
                        "created": c.attrs.get("Created", ""),
                        "container_id": c.short_id,
                        "deployed_by": "external",
                        **_layer_entry(c),
                        "category": "",
                        **_fatal_entry(c, slug),
                    }
                    # Same contract as the labeled loops; external storj nodes
                    # are the common adoption path and must not be blind spots.
                    if advertised := _advertised_address(c, slug):
                        entry["advertised_address"] = advertised
                    results.append(entry)
            except Exception as exc:
                if _docker_read_failed(exc):
                    _mark_listing_failed(exc)
                    return []
                logger.warning("Skipping corrupted container %s: %s", getattr(c, "short_id", "?"), exc)

    _mark_docker_listed()
    return results


def get_service_logs(slug: str, lines: int = 50, instance: int = 1) -> str:
    """Return the last N lines of logs for a service container."""
    container = _find_container(slug, instance)
    return container.logs(tail=lines, timestamps=True).decode("utf-8", errors="replace")


_MAX_PENDING_LOG_BYTES = 1 << 20


def grep_service_logs(
    slug: str, match: re.Pattern[str], since_hours: float, lines: int = 1000, instance: int = 1
) -> str:
    """The last ``lines`` log lines from the past ``since_hours`` that match ``match``.

    The tail cannot answer "has this happened in the last hours": Mysterium
    writes about 11,000 lines an hour, so 200 lines cover a minute. The window
    is read as a stream and filtered here, so megabytes of logs never leave the
    worker and never sit in memory at once.
    """
    return grep_container_logs(_find_container(slug, instance), match, since_hours, lines)


def grep_container_logs(container: Any, match: re.Pattern[str], since_hours: float, lines: int = 1000) -> str:
    """grep_service_logs for a container already found: a proxied copy's earner too (proxy_tunnel.grep_logs)."""
    since = int(time.time() - since_hours * 3600)
    kept: collections.deque[str] = collections.deque(maxlen=lines)
    pending = b""
    # follow=False: docker-py follows a streamed log unless told not to, and
    # this read would then never return.
    for chunk in container.logs(stream=True, follow=False, since=since, timestamps=True):
        pending += chunk
        *complete, pending = pending.split(b"\n")
        # A record with no newline must not grow without bound; its tail is enough.
        pending = pending[-_MAX_PENDING_LOG_BYTES:]
        for raw in complete:
            line = raw.decode("utf-8", errors="replace")
            if match.search(line):
                kept.append(line)
    if pending:
        line = pending.decode("utf-8", errors="replace")
        if match.search(line):
            kept.append(line)
    return "\n".join(kept)
