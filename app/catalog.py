"""Service catalog loader for CashPilot.

Reads YAML service definitions from the services/ directory, validates
basic structural expectations, and caches the results in memory.
Reload on SIGHUP.
"""

from __future__ import annotations

import copy
import hashlib
import hmac
import ipaddress
import json
import logging
import math
import re
import signal
import sys
from datetime import date
from pathlib import Path
from typing import Any
from urllib.parse import quote, urlsplit

import yaml

from app import arch, gpu, health_probe, ratings, traffic_stall, wallet_seed
from app.i18n import t

logger = logging.getLogger(__name__)

SERVICES_DIR = Path(__file__).resolve().parent.parent / "services"

# In-memory cache
_services: list[dict[str, Any]] = []
_by_slug: dict[str, dict[str, Any]] = {}

# Fields every service YAML must contain
_REQUIRED_FIELDS = {"name", "slug", "category", "status", "description", "docker"}


_CATEGORIES = {"bandwidth", "depin", "storage", "compute", "mining", "sensors"}
#: The keys ``docker.image_by_arch`` may use. The deploy path folds whatever a
#: worker reports (x86_64, aarch64, armv7l, ...) onto these; a key outside the
#: set could never be chosen, so it is a mistake and the entry is rejected.
IMAGE_ARCH_FAMILIES = arch.FAMILIES
_VALID_STATUSES = {"active", "beta", "broken", "dead", "dropped"}
#: The ``health_signals`` state for a provider that refuses to run the client.
ACCOUNT_DISABLED = "account_disabled"
#: Every ``health_signals`` state the readers know. Absent means failing.
HEALTH_SIGNAL_STATES = frozenset({"failing", "idle", ACCOUNT_DISABLED})

_PORT_RE = re.compile(r"(?:(?P<address>[^:]+):)?(?P<host>\d+):(?P<container>\d+)(?:/(?P<protocol>tcp|udp))?")


def parse_port(mapping: object) -> tuple[str, int | list[str | int]]:
    """One catalog port mapping as the Docker SDK's key and host binding.

    ``"9981:9981"`` gives ``("9981/tcp", 9981)``; ``"127.0.0.1:9980:9980"``
    gives ``("9980/tcp", ["127.0.0.1", 9980])``, a list because the binding
    travels to the worker as JSON. Raises ValueError saying what is wrong, so
    the loader can reject the entry and name the mistake.
    """
    raw = str(mapping).strip()
    match = _PORT_RE.fullmatch(raw)
    if not match:
        raise ValueError(t("err.catalog.port_must_host_container_address", raw=repr(raw)))
    host, container = int(match["host"]), int(match["container"])
    if not (1 <= host <= 65535 and 1 <= container <= 65535):
        raise ValueError(t("err.catalog.port_outside_1_65535", raw=repr(raw)))
    key = f"{container}/{match['protocol'] or 'tcp'}"
    address = match["address"]
    if address is None:
        return key, host
    try:
        ipaddress.IPv4Address(address)
    except ValueError:
        raise ValueError(t("err.catalog.port_must_bind_ipv4_address", raw=repr(raw), address=repr(address))) from None
    return key, [address, host]


#: Capabilities that reach a network namespace's firewall, routes and
#: interfaces (SYS_ADMIN reaches far more). Held in the host's namespace they
#: rewrite the host firewall, the LAN fence included, so a service asking for
#: one must run in a namespace of its own and on an image named exactly.
NETNS_CAPABILITIES = frozenset({"NET_ADMIN", "SYS_ADMIN"})

#: The most UDP ports one udp_port_range may publish. Each published port is a
#: rule and, with Docker's userland proxy, a process on the host, and each one
#: slows the container's start. Measured on a live node (Nov 2026): 300 ports
#: start in about 12 s, about 350 take 30 s, where the socket proxy stops
#: waiting for Docker's answer, and 1,000 take about 51 s. 300 keeps a deploy's
#: start well inside the proxy's 30 s on a slower host too.
MAX_UDP_PORTS = 300


def is_port_range(value: str) -> bool:
    """A blank value, or "start:end" with 1 <= start <= end <= 65535.

    A pattern can check the shape but not the order, and Mysterium refuses to
    start on a reversed or out-of-range --udp.ports, so the node stops earning.
    """
    if not value:
        return True
    start, sep, end = value.partition(":")
    if not (sep and start.isascii() and start.isdigit() and end.isascii() and end.isdigit()):
        return False
    return 1 <= int(start) <= int(end) <= 65535


def expand_udp_range(value: str, cap: int = MAX_UDP_PORTS) -> dict[str, int]:
    """``"56000:56100"`` as Docker port bindings published 1:1: ``{"56000/udp": 56000, ...}``.

    A NAT traversal range only works when each port reaches the same port in
    the container. Raises ValueError for a value that is not a range, a
    reversed one, or one wider than ``cap``. A blank value publishes nothing.
    """
    value = str(value or "").strip()
    if not value:
        return {}
    if not is_port_range(value):
        raise ValueError(t("err.catalog.not_port_range_start_end", value=repr(value)))
    start, _, end = value.partition(":")
    first, last = int(start), int(end)
    if last - first + 1 > cap:
        raise ValueError(
            t(
                "err.catalog.spans_ports_most_can_published",
                value=repr(value),
                value2=last - first + 1,
                cap=cap,
                first=first,
                value3=min(first + cap - 1, 65535),
            )
        )
    return {f"{port}/udp": port for port in range(first, last + 1)}


def ui_bindings(value: str, port: int) -> list[list[str | int]]:
    """``[[address, port], ...]`` for each address in a comma-separated list.

    ``localhost`` becomes 127.0.0.1, since Docker binds addresses, not names.
    Raises ValueError for anything that is not an IPv4 address.
    """
    found: list[list[str | int]] = []
    for raw in str(value or "").split(","):
        address = raw.strip()
        if not address:
            continue
        if address == "localhost":
            address = "127.0.0.1"
        try:
            ipaddress.IPv4Address(address)
        except ValueError:
            raise ValueError(t("err.catalog.not_ipv4_address", address=repr(address))) from None
        if [address, port] not in found:
            found.append([address, port])
    return found


def fence_gated(svc: dict[str, Any] | None) -> bool:
    """Whether the worker starts this service only behind a confirmed LAN fence."""
    return bool(((svc or {}).get("docker") or {}).get("fence_gated") is True)


def is_third_party_image(svc: dict[str, Any] | None) -> bool:
    """Whether ``svc`` runs a community/third-party Docker image rather than one
    published by the provider or CashPilot itself."""
    docker = (svc or {}).get("docker")
    if not isinstance(docker, dict) or not docker.get("image"):
        return False
    return docker.get("official") is False


def requires_third_party_secret_ack(svc: dict[str, Any] | None) -> bool:
    """Whether deploying ``svc`` passes a secret or password to a third-party image."""
    if not is_third_party_image(svc):
        return False
    env = ((svc or {}).get("docker") or {}).get("env") or []
    return any(
        isinstance(item, dict) and (item.get("secret") is True or "password" in str(item.get("key") or "").lower())
        for item in env
    )


_IMAGE_DIGEST_RE = re.compile(r"@sha256:[0-9a-f]{64}$")
#: The serial receiver a docker.serial_devices entry may map: an exact
#: /dev/ttyUSB<n> or /dev/ttyACM<n>, as the worker and orchestrator allow it.
SERIAL_DEVICE_RE = re.compile(r"/dev/tty(?:USB|ACM)[0-9]")


def _keyed_env(docker: Any) -> list[dict[str, Any]]:
    """The docker.env entries that are mappings with a string key.

    _validate reports every other shape on its own. The checks that look an
    entry up by its key skip the rest instead of raising on a key that is a
    list or a mapping, which would stop the whole catalog from loading.
    """
    env = docker.get("env") if isinstance(docker, dict) else None
    if not isinstance(env, list):
        return []
    return [v for v in env if isinstance(v, dict) and isinstance(v.get("key"), str)]


def _validate_network_shape(docker: dict[str, Any], name: str) -> list[str]:
    """The keys that decide where a service's network namespace lives."""
    errors: list[str] = []
    env_vars = {v["key"]: v for v in _keyed_env(docker)}
    rng = docker.get("udp_port_range")
    if rng is not None:
        if not isinstance(rng, dict) or not isinstance(rng.get("env"), str):
            errors.append(f"{name}: docker.udp_port_range must be a mapping with an env key")
        else:
            var = env_vars.get(rng["env"])
            if not var or var.get("port_range") is not True:
                errors.append(f"{name}: docker.udp_port_range.env must name a docker.env key with port_range: true")
            cap = rng.get("max_ports", MAX_UDP_PORTS)
            if isinstance(cap, bool) or not isinstance(cap, int) or not 1 <= cap <= MAX_UDP_PORTS:
                errors.append(f"{name}: docker.udp_port_range.max_ports must be 1 to {MAX_UDP_PORTS}")
            elif var and str(var.get("default") or ""):
                try:
                    expand_udp_range(str(var["default"]), cap)
                except ValueError as exc:
                    errors.append(f"{name}: docker.udp_port_range default: {exc}")
    ui = docker.get("ui_port")
    if ui is not None:
        port = ui.get("port") if isinstance(ui, dict) else None
        if (
            not isinstance(ui, dict)
            or not isinstance(ui.get("env"), str)
            or ui.get("env") not in env_vars
            or isinstance(port, bool)
            or not isinstance(port, int)
            or not 1 <= port <= 65535
        ):
            errors.append(f"{name}: docker.ui_port must name a docker.env key and a port 1-65535")
    if "fence_gated" in docker and not isinstance(docker["fence_gated"], bool):
        errors.append(f"{name}: docker.fence_gated must be a boolean")
    if "init" in docker and not isinstance(docker["init"], bool):
        errors.append(f"{name}: docker.init must be a boolean")
    runtime = docker.get("runtime")
    if runtime is not None and (not isinstance(runtime, str) or not runtime.strip()):
        errors.append(f"{name}: docker.runtime must be a runtime name")
    reason = docker.get("runtime_reason")
    if reason is not None and (runtime is None or not isinstance(reason, str) or not reason.strip()):
        errors.append(f"{name}: docker.runtime_reason must be a sentence, next to docker.runtime")
    network_mode = docker.get("network_mode")
    if network_mode is not None and not isinstance(network_mode, str):
        errors.append(f"{name}: docker.network_mode must be a string")
    if "privileged" in docker and docker["privileged"] is not False:
        errors.append(f"{name}: docker.privileged must be false")
    cap_add = docker.get("cap_add")
    if cap_add is not None and (
        not isinstance(cap_add, list) or not all(isinstance(c, str) and c.strip() for c in cap_add)
    ):
        # A string would read as a list of single letters and skip the rules below;
        # a nested list or mapping would stringify and do the same.
        errors.append(f"{name}: docker.cap_add must be a list of capability names")
    caps = {
        c.strip().upper().removeprefix("CAP_")
        for c in (cap_add if isinstance(cap_add, list) else [])
        if isinstance(c, str)
    }
    if held := sorted(caps & NETNS_CAPABILITIES):
        # The threat class this rule closes: a container with these in the host's
        # namespace can rewrite the host firewall, the LAN fence included, and
        # no host rule holds against it. Mysterium ran that way through 2.0.6.
        if str(docker.get("network_mode") or "").strip().lower() == "host":
            errors.append(
                f"{name}: a service with {', '.join(held)} cannot use network_mode: host; it would hold them "
                "in the host's network namespace"
            )
        by_arch = docker.get("image_by_arch")
        images = [docker.get("image")] + (list(by_arch.values()) if isinstance(by_arch, dict) else [])
        if not all(isinstance(i, str) and _IMAGE_DIGEST_RE.search(i) for i in images if i):
            errors.append(f"{name}: a service with {', '.join(held)} must pin its image by @sha256: digest")
        if docker.get("fence_gated") is not True:
            errors.append(f"{name}: a service with {', '.join(held)} must be fence_gated: true")
    return errors


def _validate_mining(data: dict[str, Any], name: str) -> list[str]:
    docker = data.get("docker")
    docker = docker if isinstance(docker, dict) else {}
    by_arch = docker.get("image_by_arch")
    images = [docker.get("image")]
    if isinstance(by_arch, dict):
        images.extend(by_arch.values())
    deployable_miner = data.get("category") == "mining" and any(images)
    if not deployable_miner and "mining" not in data:
        return []

    mining = data.get("mining")
    if not isinstance(mining, dict):
        return [f"{name}: mining must be a mapping with fee information"]

    errors = []
    unexpected = set(mining) - {"dev_fee_percent", "dev_fee_source", "pool_fee_note"}
    if unexpected:
        errors.append(f"{name}: unknown mining fields: {', '.join(sorted(map(str, unexpected)))}")
    fee = mining.get("dev_fee_percent")
    if isinstance(fee, bool) or not isinstance(fee, (int, float)) or not 0 <= fee <= 10:
        errors.append(f"{name}: mining.dev_fee_percent must be a number from 0 to 10")
    source = mining.get("dev_fee_source")
    try:
        valid_source = isinstance(source, str) and source.startswith("https://") and bool(urlsplit(source).hostname)
    except ValueError:
        valid_source = False
    if not valid_source:
        errors.append(f"{name}: mining.dev_fee_source must be an https:// link")
    if "pool_fee_note" in mining and not isinstance(mining["pool_fee_note"], str):
        errors.append(f"{name}: mining.pool_fee_note must be a string")
    if any(not isinstance(image, str) or not _IMAGE_DIGEST_RE.search(image) for image in images if image):
        errors.append(f"{name}: a miner must pin each image by @sha256: digest")
    if deployable_miner:
        requirements = data.get("requirements")
        note = requirements.get("hosting_note") if isinstance(requirements, dict) else None
        if not isinstance(note, str) or not note.strip():
            errors.append(f"{name}: a deployable miner needs requirements.hosting_note")
    return errors


def mining_facts(service: dict[str, Any]) -> dict[str, Any] | None:
    """Mining fee information from the validated catalog."""
    mining = service.get("mining")
    if not isinstance(mining, dict):
        return None
    payout = service.get("payout")
    model = payout.get("model") if isinstance(payout, dict) else None
    facts = dict(mining)
    referral = service.get("referral") or {}
    if referral.get("code"):
        # With a referral code, the referral link is the only link to the
        # provider we offer. A fee source on the provider's own site would be a
        # second, plain way to its sign-up, so the deploy card leaves it out.
        own = {_registrable_domain(referral.get("signup_url")), _registrable_domain(service.get("website"))} - {None}
        if _registrable_domain(facts.get("dev_fee_source")) in own:
            facts.pop("dev_fee_source")
    # The deploy card says where rewards wait. Only an external payout reaches
    # the user's wallet; an internal one stays on the pool's account.
    return {**facts, "payout_model": model} if model else facts


def _finite_positive(value: Any) -> bool:
    """A real number above zero that a float can hold (other code reads it as one)."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return False
    try:
        number = float(value)
    except OverflowError:
        return False
    return math.isfinite(number) and number > 0


def _validate(data: dict[str, Any], path: Path) -> list[str]:
    """Return a list of validation errors (empty = OK).

    A service with ANY error is skipped at load (it silently disappears from the
    UI), so these checks only assert invariants every real entry already satisfies
    — they exist to catch a malformed NEW entry, not to drop valid ones.
    """
    errors: list[str] = []
    missing = _REQUIRED_FIELDS - set(data.keys())
    if missing:
        errors.append(f"{path.name}: missing required fields: {missing}")

    slug = data.get("slug")
    if isinstance(slug, str) and slug.startswith("custom-"):
        # Reserved for services users add themselves (app/custom_services.py):
        # a catalog entry with such a slug would take over a user's service and
        # hand it whatever capabilities the entry declares.
        errors.append(f"{path.name}: slug {slug!r} uses the reserved 'custom-' prefix")
    if isinstance(slug, str) and f"{slug}-".startswith("tunnel-"):
        # Its containers would be named as a proxy tunnel (constants.TUNNEL_PREFIX),
        # which the worker refuses to deploy.
        errors.append(f"{path.name}: slug {slug!r} would name its containers as a proxy tunnel")
    if isinstance(slug, str) and f"-{slug}".endswith(("-next", "-moving")):
        # A routed copy's own tunnel is cashpilot-tunnel-p<id>-<slug>; these are
        # proxy_tunnel.STAGED_SUFFIX and MOVING_SUFFIX, so the tunnel would read as
        # a staged or aside one and could be removed or hidden from the report.
        # A bare "next" is the staged name of the proxy's shared tunnel itself.
        errors.append(f"{path.name}: slug {slug!r} ends in a suffix the proxy tunnels reserve")

    category = data.get("category")
    if category is not None and (not isinstance(category, str) or category not in _CATEGORIES):
        errors.append(f"{path.name}: invalid category {category!r} (expected one of {sorted(_CATEGORIES)})")

    cashout = data.get("cashout")
    if isinstance(cashout, dict) and "min_fixed" in cashout:
        # It lets the Payouts page say a payout is overdue, so it must be
        # exactly true and stand beside an automatic payout with a real minimum.
        fixed, minimum = cashout["min_fixed"], cashout.get("min_amount")
        if not isinstance(fixed, bool):
            errors.append(f"{path.name}: cashout.min_fixed must be a boolean")
        elif fixed and (
            cashout.get("method") != "auto"
            or not _finite_positive(minimum)
            or not str(cashout.get("currency") or "").strip()
        ):
            errors.append(f"{path.name}: cashout.min_fixed needs method auto, a positive min_amount and its currency")

    if isinstance(cashout, dict):
        first, after = cashout.get("min_amount"), cashout.get("min_after_first")
        if after is not None and (
            not _finite_positive(first) or not _finite_positive(after) or after >= first or cashout.get("min_fixed")
        ):
            errors.append(f"{path.name}: cashout.min_after_first must be positive and below the first payout minimum")
        for flag in ("min_exclusive", "prefer_payout_currency"):
            if flag in cashout and not isinstance(cashout[flag], bool):
                errors.append(f"{path.name}: cashout.{flag} must be a boolean")
        currency = cashout.get("currency")
        has_currency = isinstance(currency, str) and bool(currency.strip())
        if cashout.get("prefer_payout_currency") and not has_currency:
            errors.append(f"{path.name}: cashout.prefer_payout_currency needs a payout currency")
        aliases = cashout.get("currency_aliases")
        if aliases is not None and (
            not has_currency
            or not isinstance(aliases, list)
            or not all(isinstance(alias, str) and re.fullmatch(r"[A-Z0-9]{1,12}", alias) for alias in aliases)
        ):
            errors.append(f"{path.name}: cashout.currency_aliases needs a payout currency and a list of ticker codes")

    status = data.get("status")
    if status is not None and (not isinstance(status, str) or status not in _VALID_STATUSES):
        errors.append(f"{path.name}: invalid status {status!r} (expected one of {sorted(_VALID_STATUSES)})")

    campaign_ends = data.get("campaign_ends")
    if campaign_ends is not None:
        if not isinstance(campaign_ends, str):
            errors.append(f"{path.name}: campaign_ends must be an ISO date string YYYY-MM-DD")
        else:
            # fromisoformat also takes "20270102" and week dates; the shape comes first.
            try:
                if not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}", campaign_ends):
                    raise ValueError
                date.fromisoformat(campaign_ends)
            except ValueError:
                errors.append(f"{path.name}: campaign_ends {campaign_ends!r} is not a valid YYYY-MM-DD date")

    disclosure = data.get("disclosure")
    if disclosure is not None and not isinstance(disclosure, dict):
        # `disclosure: TODO` loaded fine and then 500'd the endpoint at request
        # time, so the fault was invisible until someone opened that one service.
        errors.append(f"{path.name}: disclosure must be a mapping, not {type(disclosure).__name__}")

    errors.extend(_validate_incidents(data, path.name))

    if "rating" in data:
        # The grade is computed from these verdicts (app/ratings.py). The rating
        # is a display field, so a bad block (a typed grade, an override, a
        # sponsor field, a typo) makes the provider "Not rated yet" instead of
        # dropping a working service. The date-versus-today check is skipped
        # here because a box with its clock behind would drop every block
        # reviewed today. CI fails on both: scripts/generate_ratings_page.py --check.
        rating_errors = ratings.validate(data["rating"], data, check_future=False)
        if rating_errors:
            for err in rating_errors:
                logger.warning("Validation: %s: %s (shown as not rated)", path.name, err)
            del data["rating"]

    docker = data.get("docker")
    if "docker" in data and not isinstance(docker, dict):
        errors.append(f"{path.name}: docker must be a mapping")
    if isinstance(docker, dict):
        image = docker.get("image")
        # Extension/app-only services legitimately have an empty (or absent) image —
        # they are listed but not Docker-deployable. Only reject a non-string image.
        if image is not None and not isinstance(image, str):
            errors.append(f"{path.name}: docker.image must be a string")
        if "official" in docker and not isinstance(docker["official"], bool):
            errors.append(f"{path.name}: docker.official must be a boolean")
        by_arch = docker.get("image_by_arch")
        if by_arch is not None and (
            not isinstance(by_arch, dict)
            or not all(k in IMAGE_ARCH_FAMILIES and isinstance(v, str) for k, v in by_arch.items())
        ):
            errors.append(
                f"{path.name}: docker.image_by_arch must map an architecture family "
                f"({', '.join(sorted(IMAGE_ARCH_FAMILIES))}) to an image string"
            )
        # A bare `ports:` loads as None, and the deploy iterates these three
        # without a fallback, so a present key must hold a list.
        for field in ("env", "ports", "volumes"):
            if field in docker and not isinstance(docker[field], list):
                errors.append(f"{path.name}: docker.{field} must be a list")
        if isinstance(docker.get("volumes"), list) and not all(
            isinstance(v, str) and v.strip() for v in docker["volumes"]
        ):
            errors.append(f"{path.name}: docker.volumes must contain non-empty strings")
        env = docker.get("env")
        if isinstance(env, list):
            for i, item in enumerate(env):
                key = item.get("key") if isinstance(item, dict) else None
                if not isinstance(key, str) or not key.strip():
                    errors.append(f"{path.name}: docker.env[{i}] must have a non-empty string 'key'")
                pattern = item.get("pattern") if isinstance(item, dict) else None
                if pattern is not None:
                    try:
                        re.compile(pattern)
                    except (re.error, TypeError):
                        errors.append(f"{path.name}: docker.env[{i}].pattern must be a valid regular expression")
                if isinstance(item, dict) and "per_device" in item and not isinstance(item["per_device"], bool):
                    errors.append(f"{path.name}: docker.env[{i}].per_device must be a boolean")
                if isinstance(item, dict) and "identifier" in item and not isinstance(item["identifier"], bool):
                    errors.append(f"{path.name}: docker.env[{i}].identifier must be a boolean")
                if isinstance(item, dict) and item.get("secret") and (item.get("identifier") or item.get("per_device")):
                    # The identity ledger keeps these after a removal and shows
                    # them to the owner; a secret must never be one of them.
                    errors.append(f"{path.name}: docker.env[{i}] is secret, so it cannot be an identifier")
            # A key declared twice, once secret and once an identifier, is still secret.
            declared_env = [v for v in env if isinstance(v, dict)]
            keyed_env = _keyed_env(docker)
            secret_keys = {v["key"] for v in keyed_env if v.get("secret")}
            for key in sorted(
                {
                    v["key"]
                    for v in keyed_env
                    if v["key"] in secret_keys and not v.get("secret") and (v.get("identifier") or v.get("per_device"))
                }
            ):
                errors.append(f"{path.name}: docker.env key {key} is secret, so it cannot be an identifier")
            # A wallet seed kept in a file in the service's own volume (app/wallet_seed.py).
            seeded = [v for v in declared_env if "seed_file" in v]
            if len(seeded) > 1:
                errors.append(f"{path.name}: only one docker.env entry may have a seed_file")
            volumes = docker.get("volumes") if isinstance(docker.get("volumes"), list) else []
            targets = {str(m).split(":")[1].rstrip("/") for m in volumes if str(m).count(":") >= 1}
            for var in seeded:
                if not isinstance(var.get("seed_file"), dict):
                    errors.append(f"{path.name}: docker.env {var.get('key')}.seed_file must be a mapping")
                    continue
                errors.extend(
                    f"{path.name}: docker.env {var.get('key')}: {problem}"
                    for problem in wallet_seed.validate_spec(var, targets)
                )
        signals = docker.get("health_signals")
        if isinstance(signals, list):
            for i, item in enumerate(signals):
                if not isinstance(item, dict):
                    continue
                state = item.get("state")
                if state is not None:
                    if not isinstance(state, str) or state.strip().lower() not in HEALTH_SIGNAL_STATES:
                        errors.append(
                            f"{path.name}: docker.health_signals[{i}].state must be one of "
                            f"{', '.join(sorted(HEALTH_SIGNAL_STATES))}, got {state!r}"
                        )
                        continue
                    # The one place the case is normalised: every reader
                    # compares the lowercase name.
                    item["state"] = state.strip().lower()
                if "restart" in item and (
                    not isinstance(item["restart"], bool)
                    or not item.get("window_hours")
                    or item.get("state", "failing") != "failing"
                ):
                    # A restart is for a running copy stuck in a state a restart
                    # clears, which only a windowed failing signal can show.
                    errors.append(
                        f"{path.name}: docker.health_signals[{i}].restart must be true or false, "
                        "on a failing signal with window_hours"
                    )
                window = item.get("window_hours")
                if window is not None and (
                    isinstance(window, bool) or not isinstance(window, int | float) or not 0 <= window <= 24
                ):
                    # Workers read at most the last 24 hours of logs. A longer
                    # window would be judged on part of itself: an "unless" line
                    # older than 24 hours is never seen, so a copy that recovered
                    # could still be called failing, and restarted.
                    errors.append(
                        f"{path.name}: docker.health_signals[{i}].window_hours must be a number from 0 to 24, "
                        f"got {window!r}"
                    )
                if item.get("state") != ACCOUNT_DISABLED:
                    continue
                # The worker judges this one on a stopped container's tail.
                pattern = item.get("pattern")
                try:
                    if not isinstance(pattern, str) or not pattern.strip():
                        raise TypeError
                    re.compile(pattern)
                except (re.error, TypeError):
                    errors.append(
                        f"{path.name}: docker.health_signals[{i}].pattern must be a non-empty regular expression"
                    )
                if item.get("window_hours"):
                    errors.append(
                        f"{path.name}: docker.health_signals[{i}]: state account_disabled cannot have window_hours"
                    )
        if "health_probe" in docker:
            # A probe that cannot be read is no check at all: the node would
            # look fine for want of a working regex.
            for problem in health_probe.spec_errors(docker["health_probe"]):
                errors.append(f"{path.name}: docker.health_probe: {problem}")
        if "traffic_stall" in docker:
            for problem in traffic_stall.spec_errors(docker["traffic_stall"]):
                errors.append(f"{path.name}: docker.traffic_stall: {problem}")
        ports = docker.get("ports")
        if isinstance(ports, list):
            # A bad mapping used to load fine and then 500 the deploy, on
            # int("127.0.0.1") or an empty host port. Two mappings of one
            # container port collapse into one binding at deploy, so the later
            # one would silently replace a loopback bind with a public one.
            seen: dict[str, int] = {}
            for i, mapping in enumerate(ports):
                try:
                    key, _binding = parse_port(mapping)
                except ValueError as exc:
                    errors.append(f"{path.name}: docker.ports[{i}]: {exc}")
                    continue
                if key in seen:
                    errors.append(
                        f"{path.name}: docker.ports[{i}] maps container port {key} again "
                        f"(already docker.ports[{seen[key]}])"
                    )
                seen.setdefault(key, i)
        devices = docker.get("devices")
        if devices is not None and (
            not isinstance(devices, list) or not all(isinstance(d, str) and d.strip() for d in devices)
        ):
            errors.append(f"{path.name}: docker.devices must be a list of device mappings")
        if "serial_devices" in docker and not isinstance(docker["serial_devices"], bool):
            errors.append(f"{path.name}: docker.serial_devices must be a boolean")
        errors.extend(validate_volume_per_copy(data, path.name))
        errors.extend(_validate_network_shape(docker, path.name))
        # The GPU grant (app/gpu.py): only through docker.gpu, never a raw
        # /dev/dri or /dev/kfd device, never an NVIDIA_ variable of the entry's own.
        errors.extend(f"{path.name}: {problem}" for problem in gpu.spec_errors(data))

    reqs = data.get("requirements")
    if isinstance(reqs, dict):
        for field in ("residential_ip", "vps_ip", "gpu"):
            if field in reqs and not isinstance(reqs[field], bool):
                errors.append(f"{path.name}: requirements.{field} must be a boolean")
        for field in ("devices_per_account", "devices_per_ip"):
            val = reqs.get(field)
            if val is not None and (isinstance(val, bool) or not isinstance(val, int) or val < 0):
                errors.append(f"{path.name}: requirements.{field} must be a non-negative integer (0 = unlimited)")
        for field in ("proxy_prohibited", "proxy_risk"):
            val = reqs.get(field)
            if val is not None:
                if isinstance(val, bool):
                    continue
                if not isinstance(val, dict) or (
                    val.get("source") is not None
                    and (not isinstance(val.get("source"), str) or not val["source"].startswith("https://"))
                ):
                    errors.append(
                        f"{path.name}: requirements.{field} must be a boolean or mapping with an https:// source"
                    )
        if "hosting_note" in reqs and not isinstance(reqs["hosting_note"], str):
            errors.append(f"{path.name}: requirements.hosting_note must be a string")

    errors.extend(_validate_mining(data, path.name))

    link = data.get("device_link")
    if link is not None:
        # The id is shown on screen and put in a link, so it must be a value the
        # catalog already treats as public: a declared, non-secret env var.
        # A key declared secret anywhere is secret, even if declared twice.
        declared = _keyed_env(docker)
        public = {v["key"] for v in declared} - {v["key"] for v in declared if v.get("secret")}
        url = str(link.get("url") or "") if isinstance(link, dict) else ""
        if not isinstance(link, dict) or not isinstance(link.get("id_env"), str) or link["id_env"] not in public:
            errors.append(f"{path.name}: device_link.id_env must name a non-secret docker.env key")
        elif link["id_env"] not in {v.get("key") for v in declared if v.get("per_device") is True}:
            # Copies through a proxy derive their own id only from marked keys.
            errors.append(f"{path.name}: device_link.id_env must be marked per_device: true")
        elif not isinstance(link.get("steps"), str) or not link["steps"].strip():
            errors.append(f"{path.name}: device_link.steps must say what to do with the id")
        elif url and not url.startswith("https://"):
            errors.append(f"{path.name}: device_link.url must be an https:// link")
        elif not set(re.findall(r"\$\{(\w+)\}", url)) <= public:
            errors.append(f"{path.name}: device_link.url may only fill in non-secret docker.env keys")
        elif not _valid_id_shape(link.get("id_shape")):
            # Without it nothing masks the id, or a copy's, outside the owner's view.
            errors.append(
                f"{path.name}: device_link.id_shape must be a regular expression that matches an id"
                " (no global inline flags such as (?i): the masker already ignores case)"
            )
        elif not isinstance(link.get("id_shape_unique", False), bool):
            errors.append(f"{path.name}: device_link.id_shape_unique must be a boolean")

    support = data.get("support_url")
    if support is not None and (not isinstance(support, str) or not support.startswith("https://")):
        errors.append(f"{path.name}: support_url must be an https:// link")

    priority = data.get("priority")
    if priority is not None and (isinstance(priority, bool) or not isinstance(priority, int) or priority < 1):
        errors.append(f"{path.name}: priority must be a positive integer (1 first), got {priority!r}")

    if "payout_unverified" in data and not isinstance(data["payout_unverified"], bool):
        # Fails closed like the rating: a truthy string must not mark a service
        # verified, an unquoted `no` (YAML False) must not slip past as a string,
        # and a bare `payout_unverified:` (None) must not silently drop the marker.
        errors.append(f"{path.name}: payout_unverified must be true or false, got {data['payout_unverified']!r}")

    if "obligations" in data:
        # Reminders are a display field, like the rating: a bad rule is dropped
        # with a warning and the service still loads and earns. CI fails on any
        # warning (tests/test_catalog.py), so a shipped rule is never dropped.
        kept, problems = validate_obligations(data)
        for problem in problems:
            logger.warning("Validation: %s: %s (rule dropped)", path.name, problem)
        data["obligations"] = kept

    if "daily_reward" in data and (problem := validate_daily_reward(data)) is not None:
        # A display field too: a bad block is dropped, never half-read. Without
        # it the service reads as unchecked, which offers no auto-claim.
        logger.warning("Validation: %s: %s (daily_reward dropped)", path.name, problem)
        data.pop("daily_reward")

    collector = data.get("collector")
    accrual = collector.get("accrual") if isinstance(collector, dict) else None
    if accrual is not None and (not isinstance(accrual, str) or accrual not in ACCRUAL_KINDS):
        # Fails closed: a typo must not quietly turn a pool's unpaid balance
        # into money the user has, which is what an unknown value would do.
        errors.append(
            f"{path.name}: collector.accrual must be one of {', '.join(sorted(ACCRUAL_KINDS))}, got {accrual!r}"
        )

    if "payout_verified" in data:
        errors.extend(validate_payout_verified(data["payout_verified"], path.name))

    if isinstance(data.get("payout"), dict) and "address_file" in data["payout"]:
        errors.extend(validate_payout_address_file(data, path.name))

    return errors


#: ``payout_verified`` closed sets. Strictly quarter + method — never dollar
#: amounts, wallet addresses, or transaction hashes.
PAYOUT_VERIFIED_KEYS = frozenset({"quarter", "method"})
PAYOUT_VERIFIED_METHODS = frozenset({"crypto", "fiat"})
_PAYOUT_VERIFIED_QUARTER_RE = re.compile(r"^\d{4}-Q[1-4]$")


def validate_payout_verified(value: object, name: str) -> list[str]:
    """Validate optional ``payout_verified`` Provider Pulse metadata."""
    if not isinstance(value, dict):
        return [f"{name}: payout_verified must be a mapping with quarter and method"]
    errors: list[str] = []
    unexpected = set(value) - PAYOUT_VERIFIED_KEYS
    if unexpected:
        errors.append(
            f"{name}: payout_verified only allows quarter and method "
            f"(no amounts or tx hashes), got: {', '.join(sorted(map(str, unexpected)))}"
        )
    quarter = value.get("quarter")
    if not isinstance(quarter, str) or not _PAYOUT_VERIFIED_QUARTER_RE.fullmatch(quarter):
        errors.append(f"{name}: payout_verified.quarter must be YYYY-Q1..Q4 (e.g. '2026-Q4'), got {quarter!r}")
    method = value.get("method")
    if not isinstance(method, str) or method not in PAYOUT_VERIFIED_METHODS:
        errors.append(
            f"{name}: payout_verified.method must be one of "
            f"{', '.join(sorted(PAYOUT_VERIFIED_METHODS))}, got {method!r}"
        )
    return errors


#: ``payout.address_file`` closed sets: narrow minted-wallet address reader.
ADDRESS_FILE_KEYS = frozenset({"path", "format", "field"})
ADDRESS_FILE_FORMATS = frozenset({"json"})


_VOLUME_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]*")


def _named_source(mapping: Any) -> str | None:
    """The volume name of a "name:/target" mapping, or None for a host folder."""
    source = str(mapping).split(":", 1)[0]
    return None if not source or source.startswith(("/", ".", "~", "$")) else source


def validate_volume_per_copy(data: dict[str, Any], name: str) -> list[str]:
    """docker.volume_per_copy: each copy of the service mounts its own named volumes.

    Copy N mounts ``<volume>-N`` (copy_volume_name). Only named volumes qualify:
    a host folder cannot be split per copy. Critical volumes are left out, so the
    delete guards keep reading one volume per target.
    """
    docker = data.get("docker") or {}
    if "volume_per_copy" not in docker:
        return []
    if not isinstance(docker["volume_per_copy"], bool):
        return [f"{name}: docker.volume_per_copy must be a boolean"]
    if not docker["volume_per_copy"]:
        return []
    volumes = docker.get("volumes") or []
    if not isinstance(volumes, list) or not volumes:
        return [f"{name}: docker.volume_per_copy needs docker.volumes"]
    if any(_named_source(m) is None for m in volumes):
        return [f"{name}: docker.volume_per_copy works only with a named volume, not a host folder"]
    sources: list[str] = []
    for mapping in volumes:
        # A literal volume name, an absolute target and at most ro or rw: the
        # worker compares copy N's mounts with these exactly, so nothing may be
        # filled in later. As CashPilot-Desktop's volumePerCopyProblem, a
        # Windows folder such as C:/data:/var/lib/tm never reads as volume "C".
        parts = str(mapping).split(":")
        if (
            len(parts) not in (2, 3)
            or not _VOLUME_NAME.fullmatch(parts[0])
            or not parts[1].startswith("/")
            or (len(parts) == 3 and parts[2] not in ("ro", "rw"))
            or "\\" in str(mapping)
        ):
            return [f"{name}: docker.volume_per_copy needs each volume as name:/absolute/target, got {mapping!r}"]
        sources.append(parts[0])
    # Copy N mounts <volume>-N: a second volume named like that would be another
    # copy's, and one name twice would be one volume at two targets.
    for source in sources:
        taken = [other for other in sources if other == source or re.fullmatch(re.escape(source) + r"-\d+", other)]
        if len(taken) > 1:
            return [f"{name}: docker.volume_per_copy volumes collide across copies: {', '.join(taken)}"]
    if docker.get("critical_volumes"):
        return [f"{name}: docker.volume_per_copy cannot be combined with docker.critical_volumes"]
    return []


def copy_volume_name(source: str, instance: int) -> str:
    """The named volume copy ``instance`` mounts in place of ``source``. Copy 1 keeps ``source``."""
    return source if instance <= 1 else f"{source}-{instance}"


def per_copy_volumes(docker_conf: dict[str, Any], instance: int) -> dict[str, dict[str, str]]:
    """The volumes copy ``instance`` of a docker.volume_per_copy service mounts.

    Always from the catalogue's own names, never from a deploy record: a record
    can be copy N's (a raw deploy names ``instance``), and a name derived from
    it would put copy 1 on copy N's volume, or copy N on ``<volume>-N-N``.
    """
    out: dict[str, dict[str, str]] = {}
    for mapping in docker_conf.get("volumes") or []:
        parts = str(mapping).split(":")
        out[copy_volume_name(parts[0], instance)] = {"bind": parts[1], "mode": parts[2] if len(parts) > 2 else "rw"}
    return out


def volume_per_copy(service: dict[str, Any] | None) -> bool:
    docker = (service or {}).get("docker") or {}
    return docker.get("volume_per_copy") is True and not validate_volume_per_copy(service or {}, "")


def path_inside_critical_volume(path: str, critical_volumes: list[Any]) -> bool:
    """True only when ``path`` is an absolute POSIX file strictly inside a declared critical_volume."""
    import posixpath

    if not isinstance(path, str) or not path.startswith("/") or "\x00" in path:
        return False
    # Reject raw traversal segments before normalization so a path like
    # /data/wallet/../other never slips past a reader that does not normalize.
    if ".." in path.split("/"):
        return False
    norm_path = posixpath.normpath(path)
    for entry in critical_volumes or []:
        if not isinstance(entry, dict):
            continue
        target = entry.get("target")
        if not isinstance(target, str) or not target.startswith("/"):
            continue
        norm_target = posixpath.normpath(target)
        prefix = "/" if norm_target == "/" else norm_target + "/"
        if norm_path != norm_target and norm_path.startswith(prefix):
            return True
    return False


def validate_payout_address_file(data: dict[str, Any], name: str) -> list[str]:
    """Validate optional ``payout.address_file`` minted-wallet address declaration.

    The path must resolve strictly inside a declared ``docker.critical_volumes``
    target and the chain must be a known ``onchain.CHAINS`` entry so the worker
    can validate the extracted address before returning it.
    """
    from app import onchain

    payout = data.get("payout")
    if not isinstance(payout, dict) or "address_file" not in payout:
        return []
    spec = payout["address_file"]
    if not isinstance(spec, dict):
        return [f"{name}: payout.address_file must be a mapping with path, format and field"]

    errors: list[str] = []
    unexpected = set(spec) - ADDRESS_FILE_KEYS
    if unexpected:
        errors.append(
            f"{name}: payout.address_file only allows path, format and field, "
            f"got: {', '.join(sorted(map(str, unexpected)))}"
        )

    file_path = spec.get("path")
    if not isinstance(file_path, str) or not file_path.startswith("/") or ".." in file_path.split("/"):
        errors.append(f"{name}: payout.address_file.path must be an absolute path without '..', got {file_path!r}")
    else:
        docker = data.get("docker")
        critical = docker.get("critical_volumes") if isinstance(docker, dict) else None
        if not path_inside_critical_volume(file_path, critical if isinstance(critical, list) else []):
            errors.append(
                f"{name}: payout.address_file.path ({file_path!r}) must resolve strictly inside a declared "
                "docker.critical_volumes target"
            )

    fmt = spec.get("format")
    if not isinstance(fmt, str) or fmt not in ADDRESS_FILE_FORMATS:
        errors.append(
            f"{name}: payout.address_file.format must be one of {', '.join(sorted(ADDRESS_FILE_FORMATS))}, got {fmt!r}"
        )

    field = spec.get("field")
    if not isinstance(field, str) or not field.strip() or any(not part for part in field.split(".")):
        errors.append(f"{name}: payout.address_file.field must be a non-empty field name, got {field!r}")

    chain = str(payout.get("chain") or "").lower()
    if chain not in onchain.CHAINS:
        errors.append(
            f"{name}: payout.address_file requires payout.chain to be a known on-chain network "
            f"({', '.join(sorted(onchain.CHAINS))}), got {payout.get('chain')!r}"
        )

    return errors


#: ``collector.accrual`` values: what the collected balance means when it is not
#: money the user holds. ``pool``: credit a mining pool holds until it pays.
ACCRUAL_KINDS = frozenset({"pool"})

#: The closed sets of services/_schema.yml `obligations:`. A new value comes
#: with the first rule that needs it, and with the code that reads it.
OBLIGATION_ACTIONS = frozenset({"claim", "withdraw", "keep-active"})
OBLIGATION_CLOCKS = frozenset({"over_minimum", "last_activity", "last_increase", "last_payout"})
OBLIGATION_KEYS = frozenset({"id", "action", "title", "loss", "how", "url", "when", "warn_days", "source", "checked"})
INCIDENT_KEYS = frozenset({"date", "title", "source_url", "summary"})
DEFAULT_WARN_DAYS = (30, 7, 1)
_OBLIGATION_ID_RE = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
_ISO_DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")


def _validate_incidents(data: dict[str, Any], name: str) -> list[str]:
    """Validate optional ``incidents:`` entries on a service definition."""
    raw = data.get("incidents")
    if raw is None:
        return []
    if not isinstance(raw, list):
        return [f"{name}: incidents must be a list, not {type(raw).__name__}"]
    errors: list[str] = []
    for i, item in enumerate(raw):
        label = f"{name}: incidents[{i}]"
        if not isinstance(item, dict):
            errors.append(f"{label} must be a mapping")
            continue
        extra = sorted(str(k) for k in set(item) - INCIDENT_KEYS)
        if extra:
            errors.append(f"{label} has unknown fields: {', '.join(extra)}")
        if not _iso_date(item.get("date")):
            errors.append(f"{label}.date must be a quoted YYYY-MM-DD date")
        title = item.get("title")
        if not isinstance(title, str) or not title.strip():
            errors.append(f"{label}.title must be a non-empty string")
        source_url = item.get("source_url")
        try:
            valid_url = (
                isinstance(source_url, str)
                and source_url.startswith("https://")
                and bool(urlsplit(source_url).hostname)
            )
        except ValueError:
            valid_url = False
        if not valid_url:
            errors.append(f"{label}.source_url must be an https:// link")
        summary = item.get("summary")
        if not isinstance(summary, str) or not summary.strip():
            errors.append(f"{label}.summary must be a non-empty string")
    return errors


#: Second-level labels that country registries sell names under (co.uk,
#: com.br, or.jp). Under a two-letter TLD they are a suffix, not a domain.
_REGISTRY_SECOND_LEVELS = frozenset({"ac", "co", "com", "edu", "gob", "go", "gov", "ne", "net", "nom", "or", "org"})


def _registrable_domain(url: object) -> str | None:
    """The last two labels of an https URL's host, or None.

    Two labels, not a public-suffix lookup: every catalog site is on a plain
    `name.tld`, and a list would be a new dependency. A host under a
    second-level registry suffix (`acme.co.uk`, `acme.com.br`) gives None, so a
    link there is refused: its last two labels are the suffix, which every
    other site under it shares.
    """
    if not isinstance(url, str) or not url.startswith("https://"):
        return None
    try:
        host = (urlsplit(url).hostname or "").lower().rstrip(".")
    except ValueError:  # "https://[acme.io": a broken URL is no domain, not a crash
        return None
    labels = [label for label in host.split(".") if label]
    if len(labels) < 2:
        return None
    if len(labels[-1]) == 2 and labels[-2] in _REGISTRY_SECOND_LEVELS:
        return None
    return ".".join(labels[-2:])


def _iso_date(value: object) -> bool:
    if not isinstance(value, str) or not _ISO_DATE_RE.match(value):
        return False
    try:
        date.fromisoformat(value)
    except ValueError:
        return False
    return True


def _plain_text(value: object, limit: int | None = None) -> bool:
    """Catalog text pushed to phones: no templating and no markup, ever."""
    if not isinstance(value, str) or not value.strip() or "{" in value or "<" in value:
        return False
    return limit is None or len(value) <= limit


def _obligation_when_error(when: object) -> str | None:
    if not isinstance(when, dict):
        return "when must be a mapping"
    if True in when and "on" not in when:
        # YAML 1.1 reads a bare `on:` key as the boolean true (Desktop's YAML
        # 1.2 reader keeps it as "on"), so the monthly form's day arrives here
        # under True. Put it back where both readers agree.
        when["on"] = when.pop(True)
    forms = [key for key in ("date", "every", "since") if key in when]
    if len(forms) != 1:
        return "when must hold exactly one of date, every or since"
    form = forms[0]
    allowed = {"date": {"date"}, "every": {"every", "on", "due_days"}, "since": {"since", "days"}}[form]
    if extra := sorted(str(key) for key in set(when) - allowed):
        return f"when.{form} does not take {', '.join(extra)}"
    if form == "date":
        return None if _iso_date(when["date"]) else "when.date must be a quoted YYYY-MM-DD date"
    if form == "every":
        on, due = when.get("on"), when.get("due_days")
        if when["every"] != "month":
            return "when.every must be month"
        # 1-28, so a window never opens on a day some month does not have.
        if isinstance(on, bool) or not isinstance(on, int) or not 1 <= on <= 28:
            return "when.on must be a day 1-28"
        if isinstance(due, bool) or not isinstance(due, int) or due < 1:
            return "when.due_days must be a positive integer"
        return None
    days = when.get("days")
    if not isinstance(when["since"], str) or when["since"] not in OBLIGATION_CLOCKS:
        return f"when.since must be one of {', '.join(sorted(OBLIGATION_CLOCKS))}"
    if isinstance(days, bool) or not isinstance(days, int) or days < 1:
        return "when.days must be a positive integer"
    return None


def validate_obligations(data: dict[str, Any]) -> tuple[list[dict[str, Any]], list[str]]:
    """Split a service's `obligations:` into the rules that are valid and the problems.

    The rules are pushed to phones and shown to every role, so the text is
    plain, and a link must be https on the service's own domain: fake claim
    sites exist for exactly the services that have claim windows.
    """
    raw = data.get("obligations")
    if not isinstance(raw, list):
        return [], ["obligations must be a list"]
    cashout = data.get("cashout") if isinstance(data.get("cashout"), dict) else {}
    referral = data.get("referral") if isinstance(data.get("referral"), dict) else {}
    own = {
        d
        for d in (
            _registrable_domain(data.get("website")),
            _registrable_domain(cashout.get("dashboard_url")),
            _registrable_domain(referral.get("signup_url")),
        )
        if d
    }
    kept: list[dict[str, Any]] = []
    problems: list[str] = []
    seen: set[str] = set()
    for i, rule in enumerate(raw):
        label = f"obligations[{i}]"
        if not isinstance(rule, dict):
            problems.append(f"{label} must be a mapping")
            continue
        rid = rule.get("id")
        if isinstance(rid, str):
            label = f"obligations[{rid}]"
        problem = None
        warn = rule.get("warn_days", list(DEFAULT_WARN_DAYS))
        # str first: a YAML key can be null or a number, which sorts with no string.
        if extra := sorted(map(str, set(rule) - OBLIGATION_KEYS)):
            problem = f"unknown keys {', '.join(extra)}"
        elif not isinstance(rid, str) or not _OBLIGATION_ID_RE.match(rid):
            problem = "id must be kebab-case"
        elif rid in seen:
            problem = "id is used twice in this file"
        elif not isinstance(rule.get("action"), str) or rule["action"] not in OBLIGATION_ACTIONS:
            problem = f"action must be one of {', '.join(sorted(OBLIGATION_ACTIONS))}"
        elif not _plain_text(rule.get("title"), 80):
            problem = "title must be plain text of 80 characters or fewer, with no { or <"
        elif not _plain_text(rule.get("loss")):
            problem = "loss must be plain text, with no { or <"
        elif "how" in rule and not _plain_text(rule["how"]):
            problem = "how must be plain text, with no { or <"
        elif "url" in rule and _registrable_domain(rule["url"]) not in own:
            problem = "url must be https on the domain of the service's website, dashboard or signup link"
        elif (when_error := _obligation_when_error(rule.get("when"))) is not None:
            problem = when_error
        elif (
            not isinstance(warn, list)
            or not warn
            or not all(isinstance(w, int) and not isinstance(w, bool) and w >= 0 for w in warn)
            or any(a <= b for a, b in zip(warn, warn[1:], strict=False))
        ):
            problem = "warn_days must be a descending list of whole days, 0 or more"
        elif _registrable_domain(rule.get("source")) is None:
            problem = "source must be an https link to the provider's own terms or docs"
        elif not _iso_date(rule.get("checked")):
            problem = "checked must be a quoted YYYY-MM-DD date"
        if problem:
            problems.append(f"{label}: {problem}")
            continue
        seen.add(rid)
        kept.append(rule)
    return kept, problems


#: The closed sets of services/_schema.yml `daily_reward:`.
DAILY_REWARD_KEYS = frozenset(
    {"exists", "what", "how", "window", "hours", "claim", "url", "source", "checked", "auto_claim"}
)
DAILY_REWARD_NONE_KEYS = frozenset({"exists", "source", "checked"})
DAILY_REWARD_WINDOWS = frozenset({"rolling", "day", "month"})
DAILY_REWARD_CLAIMS = frozenset({"dashboard", "app", "extension"})
AUTO_CLAIM_KEYS = frozenset({"verdict", "source", "clause", "checked"})
AUTO_CLAIM_VERDICTS = frozenset({"allowed", "forbidden", "unknown"})
#: A month, the longest window a rolling reward can have.
DAILY_REWARD_MAX_HOURS = 744


def _https_link(value: object) -> bool:
    try:
        return isinstance(value, str) and value.startswith("https://") and bool(urlsplit(value).hostname)
    except ValueError:
        return False


def _auto_claim_error(block: object) -> str | None:
    if not isinstance(block, dict):
        return "auto_claim must be a mapping with verdict, source, clause and checked"
    if extra := sorted(str(k) for k in set(block) - AUTO_CLAIM_KEYS):
        return f"auto_claim does not take {', '.join(extra)}"
    verdict = block.get("verdict")
    # A list or a mapping here would raise TypeError on the set lookup and stop
    # the whole catalog load: check the type first.
    if not isinstance(verdict, str) or verdict not in AUTO_CLAIM_VERDICTS:
        return f"auto_claim.verdict must be one of {', '.join(sorted(AUTO_CLAIM_VERDICTS))}"
    if not _https_link(block.get("source")):
        return "auto_claim.source must be an https link to the provider's terms"
    if not _iso_date(block.get("checked")):
        return "auto_claim.checked must be a quoted YYYY-MM-DD date"
    clause = block.get("clause")
    # "forbidden" rests on words someone can read. "allowed" usually rests on
    # the absence of any rule against it, and quoting an unrelated sentence as
    # a grant would overstate it; "unknown" may be terms nobody could read.
    if verdict == "forbidden" and clause is None:
        return "auto_claim.clause is required when the verdict is forbidden"
    if clause is not None and not _plain_text(clause, 400):
        return "auto_claim.clause must be the quoted text, 400 characters or fewer, with no { or <"
    return None


def validate_daily_reward(data: dict[str, Any]) -> str | None:
    """The problem with a service's `daily_reward:` block, or None when it is valid.

    A recurring reward the user must act to collect: a daily pot, a check-in,
    a boost every few hours, a monthly pool claim. `auto_claim` is the verdict
    on the provider's terms, and app/claims.py offers auto-claim only on
    `allowed`. The claim link follows the obligations rule: https on the
    service's own domain, because fake claim sites exist.
    """
    block = data.get("daily_reward")
    if not isinstance(block, dict):
        return "daily_reward must be a mapping"
    exists = block.get("exists")
    if not isinstance(exists, bool):
        return "daily_reward.exists must be true or false"
    if not exists:
        if extra := sorted(str(k) for k in set(block) - DAILY_REWARD_NONE_KEYS):
            return f"daily_reward with exists: false takes only checked and source, not {', '.join(extra)}"
    elif extra := sorted(str(k) for k in set(block) - DAILY_REWARD_KEYS):
        return f"daily_reward does not take {', '.join(extra)}"
    if not _iso_date(block.get("checked")):
        return "daily_reward.checked must be a quoted YYYY-MM-DD date"
    if "source" in block and not _https_link(block["source"]):
        return "daily_reward.source must be an https link"
    if not exists:
        return None
    if not _plain_text(block.get("what"), 160):
        return "daily_reward.what must be plain text of 160 characters or fewer, with no { or <"
    if "how" in block and not _plain_text(block["how"], 240):
        return "daily_reward.how must be plain text of 240 characters or fewer, with no { or <"
    window, hours = block.get("window"), block.get("hours")
    if not isinstance(window, str) or window not in DAILY_REWARD_WINDOWS:
        return f"daily_reward.window must be one of {', '.join(sorted(DAILY_REWARD_WINDOWS))}"
    if window == "rolling":
        if isinstance(hours, bool) or not isinstance(hours, int) or not 1 <= hours <= DAILY_REWARD_MAX_HOURS:
            return f"daily_reward.hours must be a whole number of hours from 1 to {DAILY_REWARD_MAX_HOURS}"
    elif "hours" in block:
        return "daily_reward.hours goes only with window: rolling"
    claim = block.get("claim")
    if not isinstance(claim, str) or claim not in DAILY_REWARD_CLAIMS:
        return f"daily_reward.claim must be one of {', '.join(sorted(DAILY_REWARD_CLAIMS))}"
    if claim == "dashboard" and "url" not in block:
        return "daily_reward.url is required when the reward is claimed on the dashboard"
    if "url" in block:
        cashout = data.get("cashout") if isinstance(data.get("cashout"), dict) else {}
        referral = data.get("referral") if isinstance(data.get("referral"), dict) else {}
        own = {
            _registrable_domain(data.get("website")),
            _registrable_domain(cashout.get("dashboard_url")),
            _registrable_domain(referral.get("signup_url")),
        } - {None}
        if _registrable_domain(block["url"]) not in own:
            return "daily_reward.url must be https on the domain of the service's website, dashboard or signup link"
    if "auto_claim" not in block:
        return "daily_reward.auto_claim is required when a reward exists: the terms verdict, even if unknown"
    if (error := _auto_claim_error(block["auto_claim"])) is not None:
        return f"daily_reward.{error}"
    return None


def priority_key(service: dict[str, Any]) -> tuple[bool, int]:
    """Sort key that puts prioritised entries first, lowest number first.

    Everything without a priority sorts after them and keeps whatever order it
    already had (the sort is stable), so a reorder never touches the rest.
    """
    priority = service.get("priority")
    return (priority is None, priority if isinstance(priority, int) else 0)


def is_service_file(path: Path, root: Path | None = None) -> bool:
    """Whether a file under services/ is a service entry.

    Files and folders whose name starts with "_" are not: _schema.yml,
    _ratings.yml and the translations in _i18n/.
    """
    try:
        parts = path.relative_to(root or SERVICES_DIR).parts
    except ValueError:
        parts = (path.name,)
    return not any(part.startswith("_") for part in parts)


def _load_from_disk() -> list[dict[str, Any]]:
    """Walk services/ recursively and parse all .yml/.yaml files."""
    services: list[dict[str, Any]] = []
    if not SERVICES_DIR.is_dir():
        logger.warning("Services directory not found: %s", SERVICES_DIR)
        return services

    for path in sorted(SERVICES_DIR.rglob("*.yml")):
        # Skip the schema reference files and the translations in _i18n/.
        if not is_service_file(path):
            continue
        try:
            data = yaml.safe_load(path.read_text())
        except yaml.YAMLError as exc:
            logger.error("Failed to parse %s: %s", path, exc)
            continue

        if not isinstance(data, dict):
            logger.error("Expected a mapping in %s, got %s", path, type(data).__name__)
            continue

        errors = _validate(data, path)
        if errors:
            for err in errors:
                logger.warning("Validation: %s", err)
            continue
        services.append(data)

    # Also pick up .yaml extension
    for path in sorted(SERVICES_DIR.rglob("*.yaml")):
        if not is_service_file(path):
            continue
        try:
            data = yaml.safe_load(path.read_text())
        except yaml.YAMLError as exc:
            logger.error("Failed to parse %s: %s", path, exc)
            continue
        if isinstance(data, dict):
            errors = _validate(data, path)
            if errors:
                for err in errors:
                    logger.warning("Validation: %s", err)
                continue
            services.append(data)

    services.sort(key=priority_key)
    return services


def load_services() -> list[dict[str, Any]]:
    """Load (or reload) all service definitions and return them."""
    global _services, _by_slug
    _services = _load_from_disk()
    _by_slug = {s["slug"]: s for s in _services}
    _i18n_tables.clear()
    logger.info("Loaded %d service(s) from %s", len(_services), SERVICES_DIR)
    return _services


def get_services() -> list[dict[str, Any]]:
    """Return shallow copies of cached services (safe to mutate per-request)."""
    if not _services:
        load_services()
    return [dict(s) for s in _services]


def get_services_by_category() -> dict[str, list[dict[str, Any]]]:
    """Return services grouped by category."""
    grouped: dict[str, list[dict[str, Any]]] = {}
    for svc in get_services():
        cat = svc.get("category", "other")
        grouped.setdefault(cat, []).append(svc)
    return grouped


def payout_account_key(slug: str) -> str | None:
    """Return the settings key that scopes a service's repeat payout tier."""
    service = get_service(slug)
    cashout = (service or {}).get("cashout") or {}
    return f"{slug}_email" if cashout.get("min_after_first") is not None else None


def get_service(slug: str) -> dict[str, Any] | None:
    """Look up a single service by slug (returns a shallow copy)."""
    if not _by_slug:
        load_services()
    svc = _by_slug.get(slug)
    return dict(svc) if svc else None


def draws_device_power(service: dict[str, Any]) -> bool:
    """Whether a tracked service may have its own equipment drawing power."""
    return service.get("category") == "mining" or (service.get("requirements") or {}).get("gpu") is True


def _sighup_handler(signum: int, frame: Any) -> None:
    logger.info("Received SIGHUP — reloading service catalog")
    load_services()


def register_sighup() -> None:
    """Register SIGHUP handler for catalog reload (Unix only)."""
    if sys.platform != "win32":
        signal.signal(signal.SIGHUP, _sighup_handler)


def critical_volume_targets(slug: str) -> dict[str, str] | None:
    """Return {container_path: why_it_matters} for a service's irreplaceable mounts.

    Returns ``None`` when criticality cannot be determined at all — an unknown
    slug, or a build whose image does not ship the catalog. Callers must treat
    ``None`` as "unsafe to destroy", not as "nothing is critical": silently
    allowing deletion because the catalog was missing is exactly the kind of
    fail-open this guard exists to prevent. An empty dict means the catalog was
    read and the service genuinely declares nothing critical.
    """
    svc = get_service(slug)
    if svc is None:
        return None
    docker = svc.get("docker") or {}
    entries = docker.get("critical_volumes") or []
    targets: dict[str, str] = {}
    for entry in entries:
        if not isinstance(entry, dict):
            continue
        target = entry.get("target")
        if target:
            targets[str(target)] = str(entry.get("holds") or "Irreplaceable service state.")
    return targets


def _id_shape_mask(shape: str) -> str:
    """The regex the masker compiles for ``shape``: the shape, not inside a longer token."""
    return rf"(?<![0-9A-Za-z])(?:{shape})(?![0-9A-Za-z])"


# What the masker uses for a shape it cannot compile: any long id-like token.
# It masks more than the shape would, never less.
_FALLBACK_ID_MASK = re.compile(r"(?<![0-9A-Za-z])[0-9A-Za-z_-]{16,}(?![0-9A-Za-z])")


def _valid_id_shape(shape: object) -> bool:
    """A non-empty regex that cannot match an empty string and still compiles as the masker wraps it.

    The wrapped form is what the masker runs, so a shape with a global inline
    flag such as ``(?i)`` (only allowed at the very start) is refused here.
    """
    if not isinstance(shape, str) or not shape.strip():
        return False
    try:
        re.compile(_id_shape_mask(shape), re.IGNORECASE)
        return re.fullmatch(shape, "") is None
    except re.error:
        return False


# The characters a link runs on to: up to whitespace, a quote, a bracket or a ")".
_LINK_TAIL = r"[^\s\"'<>)]+"


def device_id_masks(slug: str | None = None) -> tuple[list[re.Pattern[str]], list[re.Pattern[str]]]:
    """The regexes that find claimable device ids, from the catalog's ``device_link`` blocks.

    Returns (claim links, ids). A claim link is the ``url`` up to where the id
    goes, for every service, as is every ``id_shape_unique`` shape; the
    ``id_shape`` of ``slug`` is added for that service's own text only.
    """
    links: list[re.Pattern[str]] = []
    ids: list[re.Pattern[str]] = []
    for svc in get_services():
        link = svc.get("device_link")
        if not isinstance(link, dict):
            continue
        url = str(link.get("url") or "")
        placeholder = "${" + str(link.get("id_env")) + "}"
        if placeholder in url:
            base = re.sub(r"^https?://(?:www\.)?", "", url.split(placeholder, 1)[0])
            links.append(re.compile(r"https?://(?:www\.)?" + re.escape(base) + _LINK_TAIL, re.IGNORECASE))
        shape = link.get("id_shape")
        if link.get("id_shape_unique") is True or svc.get("slug") == slug:
            try:
                if not _valid_id_shape(shape):
                    raise re.error(t("err.catalog.unusable_id_shape", shape=repr(shape)))
                ids.append(re.compile(_id_shape_mask(shape), re.IGNORECASE))
            except re.error as exc:
                # Never crash a notice on a catalog pattern: mask more, not less.
                logger.error(
                    "device_link.id_shape of %s cannot be used, masking every long token: %s", svc.get("slug"), exc
                )
                ids.append(_FALLBACK_ID_MASK)
    return links, ids


def identity_keys(svc: dict[str, Any] | None) -> dict[str, str]:
    """The env keys whose values name this device to the provider, with their labels.

    A key marked ``per_device`` (the id the provider knows the device by) or
    ``identifier`` (a device name or id the user may want back later), and never
    a secret one: the identity ledger keeps these values after a removal. The
    loader refuses a secret identifier; the check here is the second line.
    """
    docker_conf = (svc or {}).get("docker") or {}
    env = [var for var in docker_conf.get("env") or [] if isinstance(var, dict)]
    # A key declared secret anywhere is secret, even if declared twice.
    secret = {var.get("key") for var in env if var.get("secret")}
    keys: dict[str, str] = {}
    for var in env:
        if var.get("key") in secret:
            continue
        if var.get("per_device") is True or var.get("identifier") is True:
            key = str(var.get("key") or "")
            if key:
                keys[key] = str(var.get("label") or key)
    return keys


# Domain separation: the digest key is derived from the shared key, never the
# key itself, so a digest can never be replayed as a bearer token or an approval.
_IDENTITY_DIGEST_LABEL = b"cashpilot-identity-digest-v1"


def identity_digest(svc: dict[str, Any] | None, env: Any, key: str | None) -> str | None:
    """A keyed hash of the device ids in ``env``, never the ids: which ids a copy runs with.

    The worker reports it per container from the env the container really has,
    and the UI computes it from the env a deploy record derives for that copy;
    a ledger row is written only when the two agree. Device ids let whoever
    holds them claim the device, and a device name is easy to guess, so the
    hash is an HMAC keyed with the worker's API key (its own once enrolled,
    else the fleet key): only the UI and that worker can make or check it, and
    whoever reads a heartbeat cannot test a guess against it. None without a
    key, when the service has no identity key, or when ``env`` holds none.
    """
    keys = sorted(identity_keys(svc))
    if not key or not keys or not isinstance(env, dict):
        return None
    pairs = [[name, str(env.get(name) or "").strip()] for name in keys]
    if not any(value for _, value in pairs):
        return None
    subkey = hmac.new(key.encode(), _IDENTITY_DIGEST_LABEL, hashlib.sha256).digest()
    return hmac.new(subkey, json.dumps(pairs).encode(), hashlib.sha256).hexdigest()[:16]


def device_link_step(svc: dict[str, Any], env: dict[str, Any]) -> dict[str, str] | None:
    """What the user must do so a deployed device earns for their account.

    Some providers create the device id on the machine and pay nobody until
    the user adds it to their account (EarnApp, ProxyRack). Returns the id, the
    link with the id filled in, and the steps, from the service's ``device_link``
    block and the env the container was deployed with; None when the service
    needs no linking or the env has no id.
    """
    link = svc.get("device_link")
    if not isinstance(link, dict):
        return None
    device_id = str(env.get(link.get("id_env"), "") or "").strip()
    if not device_id:
        return None
    url = str(link.get("url") or "")
    url = re.sub(r"\$\{(\w+)\}", lambda m: quote(str(env.get(m.group(1), "")), safe=""), url)
    return {"id": device_id, "url": url, "steps": str(link["steps"]).strip()}


def vps_allowed(requirements: dict[str, Any] | None) -> bool | None:
    """Whether a VPS is permitted, applying the schema's documented default.

    ``services/_schema.yml`` states that ``vps_ip`` defaults to the opposite of
    ``residential_ip``. Two consumers read this one fact and disagreed:
    ``scripts/generate_readme_tables.py`` applied the default (so the catalog
    page tells the user "VPS not allowed"), while ``app/preflight.py`` tested
    ``reqs.get("vps_ip") is False`` — demanding the literal boolean, so an
    absent key never entered the branch and 21 services that the docs describe
    as residential-only produced no warning at all before a deploy onto a
    hosting worker.

    Returns None when neither field is set: unknown, not permitted.
    """
    reqs = requirements or {}
    if reqs.get("vps_ip") is not None:
        return bool(reqs["vps_ip"])
    residential = reqs.get("residential_ip")
    return None if residential is None else not residential


# ---------------------------------------------------------------------------
# Translations of the catalog (services/_i18n/<locale>.yml)
#
# The service files stay English. Each user-visible string has a key,
# "<slug>.<path>", for example "iproyal.description" or
# "iproyal.docker.env.IPROYAL_EMAIL.description": list items are addressed by
# their own key (env items by "key", obligations by "id") or else by their
# index ("rating.cons.0.text"). services/_i18n/en.yml lists every key with its
# English text; scripts/catalog_i18n.py writes it and CI checks it. Each other
# locale file holds, per key, {text, source}: source is the first 12 hex
# characters of the SHA-256 of the English text it translates. A key that is
# missing, empty or stale (source no longer matches) shows the English.

I18N_DIR = SERVICES_DIR / "_i18n"
SOURCE_LOCALE = "en"
#: The 20 locales, BCP 47. English first: it is the source and the fallback.
LOCALES = (
    "en", "es", "pt-BR", "fr", "de", "it", "nl", "pl", "ru", "uk",
    "tr", "ar", "hi", "id", "vi", "th", "fil", "zh-Hans", "ja", "ko",
)  # fmt: skip
#: A language whose only supported variant has a region or script, and the
#: legacy codes some systems still send.
_LANGUAGE_DEFAULTS = {"pt": "pt-BR", "zh": "zh-Hans", "tl": "fil", "in": "id"}
#: Entries the UI hides, so their text is not translated.
_HIDDEN_STATUSES = frozenset({"broken", "dead", "dropped"})

#: The fields the web UI and Desktop show, as paths. "name[key]" walks a list
#: and names each item by its "key" value, "name[]" by its index, and "*" takes
#: every string in a mapping. Fields only the backend reads (commands,
#: patterns, collector and docker notes, rating notes) are not here.
I18N_FIELDS = (
    "description",
    "short_description",
    "docker.env[key].label",
    "docker.env[key].description",
    "docker.setup",
    "docker.runtime_reason",
    "docker.critical_volumes[].holds",
    "docker.health_signals[].means",
    "docker.health_probe.checks[].means",
    "device_link.steps",
    "earnings.notes",
    "payment.minimum_payout",
    "payment.frequency",
    "cashout.notes",
    "payout.notes",
    "collector.credential_hint",
    "referral.bonus.referrer",
    "referral.bonus.referee",
    "requirements.note",
    "requirements.hosting_note",
    "requirements.min_bandwidth",
    "requirements.min_storage",
    "mining.pool_fee_note",
    "obligations[id].title",
    "obligations[id].loss",
    "obligations[id].how",
    "daily_reward.what",
    "daily_reward.how",
    "disclosure.*",
    "rating.cons[].text",
    "rating.pros[].text",
)

_HAS_LETTER = re.compile(r"[^\W\d_]")
_i18n_tables: dict[str, dict[str, tuple[str, str]]] = {}


def i18n_source_hash(text: str) -> str:
    """The freshness hash stored beside a translation (same as scripts/i18n_check.py)."""
    return hashlib.sha256(text.encode("utf-8")).hexdigest()[:12]


def match_locale(tag: str | None) -> str:
    """The supported locale for a BCP 47 tag: exact, then by language, else English.

    es-MX gives es, pt-PT gives pt-BR, zh-TW gives zh-Hans, xx gives en.
    """
    tag = (tag or "").strip().replace("_", "-").lower()
    if not tag:
        return SOURCE_LOCALE
    for loc in LOCALES:
        if loc.lower() == tag:
            return loc
    lang = tag.split("-", 1)[0]
    if lang in _LANGUAGE_DEFAULTS:
        return _LANGUAGE_DEFAULTS[lang]
    return next((loc for loc in LOCALES if loc.lower() == lang), SOURCE_LOCALE)


def negotiate_locale(accept_language: str | None) -> str:
    """The best supported locale for an Accept-Language header, English if none fits."""
    ranked: list[tuple[float, int, str]] = []
    for pos, part in enumerate((accept_language or "").split(",")):
        tag, _, params = part.strip().partition(";")
        q = 1.0
        for param in params.split(";"):
            name, _, value = param.strip().partition("=")
            if name == "q":
                try:
                    q = float(value)
                except ValueError:
                    q = 0.0
        if tag and tag != "*" and q > 0:
            ranked.append((-q, pos, tag))
    for _, _, tag in sorted(ranked):
        loc = match_locale(tag)
        if loc != SOURCE_LOCALE or tag.lower().split("-", 1)[0] == "en":
            return loc
    return SOURCE_LOCALE


def _i18n_slots(node: Any, segments: list[str], path: list[str]):
    """Yield (path, container, key) for each string a field path names."""
    if not segments or not isinstance(node, dict):
        return
    head, rest = segments[0], segments[1:]
    if head == "*":
        if not rest:
            for key, value in node.items():
                if isinstance(value, str) and _HAS_LETTER.search(value):
                    yield [*path, str(key)], node, key
        return
    if head.endswith("]"):
        name, _, ident = head[:-1].partition("[")
        items = node.get(name)
        if not isinstance(items, list):
            return
        for index, item in enumerate(items):
            if not isinstance(item, dict):
                continue
            label = item.get(ident) if ident else index
            if isinstance(label, (str, int)) and str(label) and "." not in str(label):
                yield from _i18n_slots(item, rest, [*path, name, str(label)])
        return
    if rest:
        yield from _i18n_slots(node.get(head), rest, [*path, head])
        return
    value = node.get(head)
    if isinstance(value, str) and _HAS_LETTER.search(value):
        yield [*path, head], node, head


def _service_slots(service: dict[str, Any]):
    slug = service.get("slug")
    for field in I18N_FIELDS:
        for path, container, key in _i18n_slots(service, field.split("."), []):
            yield f"{slug}.{'.'.join(path)}", container, key


def translatable_strings(service: dict[str, Any]) -> dict[str, str]:
    """Every user-visible English string of one service, keyed "<slug>.<path>"."""
    return {key: container[k] for key, container, k in _service_slots(service)}


def catalog_strings(services: list[dict[str, Any]] | None = None) -> dict[str, str]:
    """The English source of services/_i18n/en.yml: every shown service, by slug."""
    out: dict[str, str] = {}
    for svc in sorted(services if services is not None else get_services(), key=lambda s: s["slug"]):
        if svc.get("status") not in _HIDDEN_STATUSES:
            out.update(translatable_strings(svc))
    return out


def _i18n_table(locale: str) -> dict[str, tuple[str, str]]:
    """{key: (text, source hash)} of one locale file, read once per catalog load."""
    if locale not in _i18n_tables:
        table: dict[str, tuple[str, str]] = {}
        path = I18N_DIR / f"{locale}.yml"
        if locale != SOURCE_LOCALE and path.is_file():
            try:
                data = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
            except yaml.YAMLError as exc:
                logger.error("Failed to parse %s: %s", path, exc)
                data = {}
            for key, entry in data.items() if isinstance(data, dict) else ():
                if isinstance(entry, dict) and isinstance(entry.get("text"), str):
                    table[str(key)] = (entry["text"], str(entry.get("source") or ""))
        _i18n_tables[locale] = table
    return _i18n_tables[locale]


def translate(key: str, english: str, locale: str | None) -> str:
    """One catalog string in a locale: the translation when it is fresh, else the English."""
    loc = match_locale(locale)
    if loc == SOURCE_LOCALE:
        return english
    entry = _i18n_table(loc).get(key)
    if entry and entry[0].strip() and entry[1] == i18n_source_hash(english):
        return entry[0]
    return english


def service_strings(slug: str, locale: str | None) -> dict[str, str]:
    """One service's user-visible strings in a locale, keyed by path ("description",
    "docker.env.IPROYAL_EMAIL.label"...), each falling back to English."""
    svc = get_service(slug)
    if not svc:
        return {}
    prefix = f"{slug}."
    return {key[len(prefix) :]: translate(key, text, locale) for key, text in translatable_strings(svc).items()}


def localized_service(service: dict[str, Any], locale: str | None) -> dict[str, Any]:
    """A deep copy of a service with every user-visible string in the locale.

    Anything without a fresh translation keeps its English text, and every
    other field is untouched, so the copy works wherever the original does.
    """
    out = copy.deepcopy(service)
    if match_locale(locale) == SOURCE_LOCALE:
        return out
    for key, container, k in list(_service_slots(out)):
        container[k] = translate(key, container[k], locale)
    return out
