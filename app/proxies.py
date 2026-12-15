"""Proxies an owner runs copies of services through (UI side; docs/proxies.md).

A proxy is a first-class object: the owner adds it once, its credentials are
encrypted at rest with everything else, and copies of services on any worker
can be sent through it. The worker does the Docker side (app/proxy_tunnel.py).

This module holds the rules that do not need a request or a database: what a
proxy definition may contain, what the API may show of it (never a secret),
the spec a proxied copy is built from, the traffic cap, and grouping copies by
the exit IP a provider sees.
"""

from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Callable
from datetime import UTC, date, datetime
from typing import Any

from app import egress, gpu, orchestrator, vpn_config
from app.constants import PROXIED_FORBIDDEN_CAPS, PROXIED_ISOLATED_CAPS, PROXIED_ISOLATED_DEVICES
from app.i18n import join_and, t

KINDS = ("socks5", "http", "tailscale", "wireguard")
#: wg_config is a WireGuard .conf, kept whole: it holds the private key.
SECRET_FIELDS = ("username", "password", "auth_key", "wg_config")
DEFAULT_THRESHOLD_PCT = 90
#: The smallest cap accepted: 1 MB.
MIN_CAP_GB = 0.001
#: GB here is the decimal gigabyte providers sell (10^9 bytes).
GB = 1_000_000_000

_HOST_RE = re.compile(r"^[A-Za-z0-9.-]{1,253}$")
_EXIT_NODE_RE = re.compile(r"^[A-Za-z0-9._:-]{1,253}$")
# https://host[:port][/path]: no user name or password (the API shows this
# field back), no query and no fragment.
_LOGIN_SERVER_RE = re.compile(r"^https://[A-Za-z0-9.-]{1,253}(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]*)?$")


def valid_login_server(value: str) -> bool:
    """A Tailscale login server is a plain https:// URL with nothing secret in it."""
    return bool(_LOGIN_SERVER_RE.match(value))


class ProxyInputError(ValueError):
    """A proxy definition the owner has to fix; the message names the field."""


class CopyRefused(ValueError):
    """A copy that cannot be made as recorded. The message is ours (t()), so it may be shown."""


def _text(value: Any) -> str:
    return str(value if value is not None else "").strip()


def clean_definition(body: dict[str, Any], existing: dict[str, Any] | None = None) -> dict[str, Any]:
    """Validate what the owner sent and return the definition to store.

    On an edit (``existing`` given) a secret field left blank keeps the stored
    value, because the form never shows secrets back. Sending ``clear_<field>``
    removes it. A stored secret is kept only while the proxy still points at the
    same place (host and port, or the Tailscale login server): when that
    changes, the owner must type the secret again or clear it, so an edit can
    never send a stored credential to a server it was not entered for.
    """
    base = dict(existing or {})
    out: dict[str, Any] = {}
    out["name"] = _text(body.get("name", base.get("name")))[:80]
    if not out["name"]:
        raise ProxyInputError(t("err.proxies.give_proxy_name"))
    kind = _text(body.get("kind", base.get("kind"))).lower()
    if kind not in KINDS:
        raise ProxyInputError(t("err.proxies.type_must_socks5_http_tailscale"))
    out["kind"] = kind

    kept: list[str] = []
    for field in SECRET_FIELDS:
        sent = body.get(field)
        if body.get(f"clear_{field}"):
            out[field] = ""
        elif sent is not None and str(sent) != "":
            out[field] = str(sent)
        else:
            out[field] = str(base.get(field) or "")
            if out[field]:
                kept.append(field)

    if kind == "tailscale":
        out["exit_node"] = _text(body.get("exit_node", base.get("exit_node")))
        out["login_server"] = _text(body.get("login_server", base.get("login_server")))
        if not out["auth_key"]:
            raise ProxyInputError(t("err.proxies.tailscale_proxy_needs_auth_key"))
        if not _EXIT_NODE_RE.match(out["exit_node"]):
            raise ProxyInputError(t("err.proxies.give_exit_node_s_tailscale"))
        if out["login_server"] and not valid_login_server(out["login_server"]):
            raise ProxyInputError(t("err.proxies.login_server_must_https_url"))
        out["host"], out["port"] = "", 0
        out["username"] = out["password"] = out["wg_config"] = ""
    elif kind == "wireguard":
        if not out["wg_config"]:
            raise ProxyInputError(t("err.proxies.wireguard_needs_file"))
        try:
            wg = vpn_config.parse_wireguard(out["wg_config"])
        except vpn_config.VpnConfigError as exc:
            # Ours, and it names a key or a line, never a value.
            raise ProxyInputError(str(exc)) from None
        # The server comes from the file, so a kept file keeps its server and
        # a new server always comes with a new file (_target).
        out["host"], out["port"] = wg.endpoint_host, wg.endpoint_port
        out["wg"] = wg.summary()
        out["exit_node"] = out["login_server"] = ""
        out["username"] = out["password"] = out["auth_key"] = ""
    else:
        out["host"] = _text(body.get("host", base.get("host")))
        try:
            out["port"] = int(body.get("port", base.get("port")) or 0)
        except (TypeError, ValueError):
            out["port"] = 0
        if not _HOST_RE.match(out["host"]):
            raise ProxyInputError(t("err.proxies.host_must_host_name_ipv4"))
        if not 1 <= out["port"] <= 65535:
            raise ProxyInputError(t("err.proxies.port_must_between_1_65535"))
        out["exit_node"] = out["login_server"] = ""
        out["auth_key"] = out["wg_config"] = ""

    if existing is not None:
        _refuse_retargeted_secret(existing, out, kept)

    out["rotating"] = bool(body.get("rotating", base.get("rotating", False)))

    cap = body.get("cap_gb", base.get("cap_gb"))
    if cap in (None, "", 0, "0"):
        out["cap_gb"] = None
    else:
        try:
            out["cap_gb"] = float(cap)
        except (TypeError, ValueError):
            raise ProxyInputError(t("err.proxies.traffic_cap_number_gb_empty")) from None
        # Below a megabyte the threshold rounds to nothing measurable and the
        # first heartbeat would stop every copy.
        if not MIN_CAP_GB <= out["cap_gb"] <= 1_000_000:
            raise ProxyInputError(t("err.proxies.traffic_cap_must_between_0"))
    try:
        pct = int(body.get("cap_threshold_pct", base.get("cap_threshold_pct")) or DEFAULT_THRESHOLD_PCT)
    except (TypeError, ValueError):
        raise ProxyInputError(t("err.proxies.stop_threshold_percentage")) from None
    if not 10 <= pct <= 100:
        raise ProxyInputError(t("err.proxies.stop_threshold_must_between_10"))
    out["cap_threshold_pct"] = pct
    reset = body.get("reset_day", base.get("reset_day"))
    if reset in (None, "", 0, "0"):
        out["reset_day"] = None
    else:
        try:
            out["reset_day"] = int(reset)
        except (TypeError, ValueError):
            raise ProxyInputError(t("err.proxies.reset_day_day_month")) from None
        if not 1 <= out["reset_day"] <= 28:
            raise ProxyInputError(t("err.proxies.reset_day_must_between_1"))
    return out


def _target(definition: dict[str, Any]) -> tuple[str, str, int, str]:
    """Where a proxy's secrets are sent: the SOCKS/HTTP server, or the Tailscale
    control server. The exit node is not part of it: the auth key goes to the
    control server whatever exit node is picked."""
    kind = str(definition.get("kind") or "")
    if kind == "tailscale":
        return (kind, "", 0, str(definition.get("login_server") or ""))
    if kind == "wireguard":
        try:
            port = int(definition.get("port") or 0)
        except (TypeError, ValueError):
            port = 0
        return (kind, str(definition.get("host") or "").lower(), port, "")
    try:
        port = int(definition.get("port") or 0)
    except (TypeError, ValueError):
        port = 0
    # socks5 and http on the same host and port are the same server.
    return ("net", str(definition.get("host") or "").lower(), port, "")


def _secret_label(field: str) -> str:
    if field == "username":
        return t("proxies.secret.user")
    if field == "password":
        return t("proxies.secret.password")
    if field == "wg_config":
        return t("proxies.secret.wg_config")
    return t("proxies.secret.auth_key")


def _refuse_retargeted_secret(existing: dict[str, Any], out: dict[str, Any], kept: list[str]) -> None:
    """Refuse an edit that would carry a stored secret to a new server."""
    # A WireGuard file names its own server, so a kept file never moves.
    if out["kind"] == "wireguard":
        return
    # Only the fields the new kind uses: a kind change already wiped the rest.
    carried = [f for f in kept if out.get(f)]
    if not carried or _target(existing) == _target(out):
        return
    what = join_and([_secret_label(f) for f in carried])
    if out["kind"] == "tailscale":
        raise ProxyInputError(t("err.proxies.login_server_changed_type_again", what=what))
    # The checkboxes that drop a stored secret, by their own labels.
    remove = join_and(
        [t("fleet.proxy.clear_user") if f == "username" else t("fleet.proxy.clear_password") for f in carried]
    )
    raise ProxyInputError(t("err.proxies.host_changed_type_again", what=what, remove=remove, n=len(carried)))


def public_view(proxy: dict[str, Any], copies: list[dict[str, Any]] | None = None) -> dict[str, Any]:
    """What the API returns for a proxy. Secrets appear only as "set: true"."""
    d = proxy.get("definition") or {}
    state = proxy.get("state") or {}
    view = {
        "id": proxy.get("id"),
        "name": d.get("name", ""),
        "kind": d.get("kind", ""),
        "host": d.get("host", ""),
        "port": d.get("port", 0),
        "exit_node": d.get("exit_node", ""),
        "login_server": d.get("login_server", ""),
        # A WireGuard file's summary (vpn_config.WireGuard.summary): no key in it.
        "wg": dict(d.get("wg") or {}) if d.get("kind") == "wireguard" else None,
        "rotating": bool(d.get("rotating")),
        "secrets": {field: bool(d.get(field)) for field in SECRET_FIELDS},
        "cap": cap_view(d, state),
        "last_exit_ip": state.get("last_exit_ip"),
        "last_country": state.get("last_country"),
        "last_checked_at": state.get("last_checked_at"),
        "last_test": state.get("last_test"),
        "copies": [
            {
                "worker_id": c["worker_id"],
                "slug": c["slug"],
                "stopped_by_cap": bool(c.get("stopped_by_cap")),
                "removing": bool(c.get("removing_since")),
                # What its owner acknowledged lowers its isolation: the row's badge.
                "acknowledged": list(c.get("acknowledged") or []),
            }
            for c in copies or []
        ],
    }
    return view


def worker_proxy_spec(definition: dict[str, Any]) -> dict[str, Any]:
    """The proxy part of a request to a worker."""
    return {
        "kind": definition.get("kind"),
        "host": definition.get("host") or "",
        "port": int(definition.get("port") or 0),
        "username": definition.get("username") or None,
        "password": definition.get("password") or None,
        "auth_key": definition.get("auth_key") or None,
        "exit_node": definition.get("exit_node") or "",
        "login_server": definition.get("login_server") or "",
        "wg_config": definition.get("wg_config") or None,
    }


def secret_values(definition: dict[str, Any]) -> list[str]:
    """Every value a message must never show: each secret field, and each key
    inside a WireGuard file, so a message quoting one line of it is masked too."""
    found = [str(definition.get(f) or "") for f in SECRET_FIELDS if definition.get(f)]
    found += vpn_config.secret_values(str(definition.get("wg_config") or ""))[1:]
    return found


# ---------------------------------------------------------------------------
# Which services can run through a proxy, and the spec they run with
# ---------------------------------------------------------------------------


def _caps(values: Any) -> list[str]:
    return [str(c).upper().removeprefix("CAP_") for c in (values or []) if isinstance(c, str)]


#: What an owner can acknowledge on a proxied copy or a routed service, in the
#: order the deploy form lists them. Each lowers its isolation, so each is its
#: own checkbox (app/templates/fleet.html, app/static/js/app.js); the worker
#: enforces the first three again (worker_api._validate_proxied).
ACK_KEYS = ("net_admin", "net_raw", "tun_device", "no_inbound", "account_risk")


def _host_folder(source: str) -> bool:
    return source.startswith(("/", ".", "~", "$"))


def _volume_sources(docker_conf: dict[str, Any]) -> list[str]:
    return [str(v).split(":", 1)[0] for v in docker_conf.get("volumes") or [] if isinstance(v, str)]


def _udp(docker_conf: dict[str, Any]) -> bool:
    """Whether the service needs inbound UDP ports (Mysterium's VPN range)."""
    return bool(docker_conf.get("udp_port_range"))


def refusal(svc: dict[str, Any], *, routed: bool = False, kind: str | None = None) -> str | None:
    """Why ``svc`` cannot run through a proxy, or None.

    ``routed`` judges the service itself moved behind the proxy (route_gate),
    not a copy beside it. ``kind`` is the proxy's type, when it is known.

    A copy lives in a tunnel's network namespace, with its own named volumes
    (earner_spec). What needs the host's network, its inbound ports, its
    folders or its GPU cannot follow it there; what lowers its isolation
    (acknowledgements) can, once its owner acknowledges it.
    """
    docker_conf = svc.get("docker") or {}
    name = svc.get("name") or svc.get("slug") or "This service"
    reqs = svc.get("requirements") or {}
    if prohibited := reqs.get("container_prohibited"):
        source = prohibited.get("source") if isinstance(prohibited, dict) else None
        if source:
            return t("api.terms_forbid_container_source", name=name, source=source)
        return t("api.terms_forbid_container", name=name)
    if prohibited := reqs.get("proxy_prohibited"):
        source = prohibited.get("source") if isinstance(prohibited, dict) else None
        if source:
            return t("api.terms_forbid_proxy_source", name=name, source=source)
        return t("api.terms_forbid_proxy", name=name)
    if docker_conf.get("network_mode") == "host":
        return t("api.uses_host_s_network_cannot", name=name)
    if docker_conf.get("ports"):
        return t("api.publishes_port_host_which_proxied", name=name)
    if not routed and any(_host_folder(source) for source in _volume_sources(docker_conf)):
        return t("api.keeps_data_host_folder", name=name)
    if gpu.spec_of(svc):
        return t("api.needs_machine_s_gpu_which", name=name)
    devices = {str(d).split(":")[0].rstrip("/") for d in docker_conf.get("devices") or []}
    # A serial receiver (docker.serial_devices) is a host device like any other.
    if devices - PROXIED_ISOLATED_DEVICES or docker_conf.get("serial_devices") is True:
        return t("api.needs_device_host_which_proxied", name=name)
    if risky := sorted(set(_caps(docker_conf.get("cap_add"))) & (PROXIED_FORBIDDEN_CAPS - PROXIED_ISOLATED_CAPS)):
        return t("api.asks_reaches_past_namespace", name=name, risky=", ".join(risky))
    if _udp(docker_conf) and kind in ("socks5", "http"):
        return t("api.udp_needs_tailscale", name=name)
    return None


def acknowledgements(svc: dict[str, Any]) -> list[str]:
    """What the owner must acknowledge to run ``svc`` behind a proxy (ACK_KEYS), in order; empty for none."""
    docker_conf = svc.get("docker") or {}
    caps = set(_caps(docker_conf.get("cap_add")))
    devices = {str(d).split(":")[0].rstrip("/") for d in docker_conf.get("devices") or []}
    needs = {
        "net_admin": "NET_ADMIN" in caps,
        "net_raw": "NET_RAW" in caps,
        "tun_device": bool(devices & PROXIED_ISOLATED_DEVICES),
        "no_inbound": _udp(docker_conf),
        # Terms that forbid proxies and can suspend the account (Honeygain's).
        "account_risk": bool((svc.get("requirements") or {}).get("proxy_risk")),
    }
    return [key for key in ACK_KEYS if needs[key]]


def missing_acknowledgements(svc: dict[str, Any], given: list[str] | None) -> list[str]:
    return [key for key in acknowledgements(svc) if key not in set(given or [])]


def copy_volume_names(svc: dict[str, Any], proxy_id: int) -> list[str]:
    """The names a copy's own volumes get (copy_volumes), from the catalog, for the deploy form."""
    return [f"{source}-p{proxy_id}" for source in _volume_sources(svc.get("docker") or {}) if not _host_folder(source)]


def copy_volumes(recorded: dict[str, Any], proxy_id: int) -> dict[str, dict[str, str]]:
    """The copy's own named volumes: the original's, each named ``<name>-p<proxy id>``.

    A volume holds the device's identity (a key, a wallet), so a copy that
    shared the original's would be the same device on two addresses. A fresh
    one makes the copy a new device, as its renamed device id does. Raises
    CopyRefused for a host folder, which refusal() turns away before, and for
    a name the original already mounts: the two would share that volume."""
    if why := copy_volumes_refusal(recorded, proxy_id):
        raise CopyRefused(why)
    return {f"{source}-p{proxy_id}": dict(mount) for source, mount in (recorded.get("volumes") or {}).items()}


def copy_volumes_refusal(recorded: dict[str, Any], proxy_id: int) -> str | None:
    """Why copy_volumes refuses ``recorded``, in our words, or None: a host folder, or a
    copy volume name the original already mounts. A malformed record still raises."""
    recorded_volumes = recorded.get("volumes") or {}
    for source in recorded_volumes:
        if _host_folder(str(source)):
            return t("err.proxies.copy_host_folder")
        name = f"{source}-p{proxy_id}"
        if name in recorded_volumes:
            return t("err.proxies.copy_volume_taken", volume=name)
    return None


def copy_device_id(device_id: str, proxy_id: int, pattern: str | None = None) -> str:
    """The device id of the copy through proxy ``proxy_id``: same format, its own value.

    The provider knows each device by this id (ProxyRack's 64-hex UUID), so a
    copy that kept the original's would report as the same device and earn
    nothing of its own. Derived, not random, so a redeploy of the copy keeps
    its device. The derived id keeps the original's length and case, and must
    still match the catalog's ``pattern`` when there is one. Any other format
    raises CopyRefused: a copy is refused rather than given a cloned identity.
    """
    return derive_device_id(device_id, f"p{proxy_id}", pattern)


def derive_device_id(device_id: str, seed: str, pattern: str | None = None) -> str:
    """The device id of a copy, from the original and ``seed``: "p<proxy id>" for a
    proxied copy, "<n>" for copy n on the box. See :func:`copy_device_id`.

    CashPilot Desktop derives the same ids (internal/runtime/deviceid.go), so a
    copy deployed from either app is the same device.
    """
    if not re.fullmatch(r"[0-9a-f]+|[0-9A-F]+", device_id):
        raise CopyRefused(t("err.proxies.device_id_not_format_copy"))
    digest = hashlib.shake_256(f"{device_id}-{seed}".encode()).hexdigest((len(device_id) + 1) // 2)
    digest = digest[: len(device_id)]
    new_id = digest.upper() if device_id.isupper() else digest
    if pattern and not re.fullmatch(pattern, new_id):
        raise CopyRefused(t("err.proxies.device_id_derived_copy_does"))
    return new_id


def device_id_renamer(env: dict[str, Any], docker_conf: dict[str, Any], seed: str) -> Callable[[Any], Any]:
    """A function that puts a copy's own device ids in place of the original's.

    Every env value the catalog marks ``per_device`` gets an id derived with
    ``seed`` (:func:`derive_device_id`), and the returned function replaces the
    original id wherever it appears in a string. Raises ValueError when a
    required id is missing or one cannot be derived: the copy is refused.
    """
    renamed: dict[str, str] = {}
    for var in docker_conf.get("env", []):
        old_id = str(env.get(var.get("key")) or "") if var.get("per_device") else ""
        if var.get("per_device") and var.get("required") and not old_id:
            # Empty is only safe where the service makes its own id when given none.
            raise CopyRefused(t("err.proxies.deployment_has_no_copy_cannot", key=var.get("key")))
        if old_id:
            renamed[old_id] = derive_device_id(old_id, seed, var.get("pattern"))

    def rename(value: Any) -> Any:
        if not isinstance(value, str):
            return value
        for old_id, new_id in renamed.items():
            value = value.replace(old_id, new_id)
        return value

    return rename


def earner_spec(recorded: dict[str, Any], docker_conf: dict[str, Any], proxy_id: int) -> dict[str, Any]:
    """The spec of a proxied copy: the deployed copy's, under its own device names.

    Built from what the service was actually deployed with on that worker (the
    record api_deploy writes after its own validation), the same way
    main._instance_spec makes extra copies, so the two paths cannot drift.
    A device id the catalog marks ``per_device`` gets a value of its own too,
    wherever it appears (a device name filled from it included). Raises
    ValueError when one cannot be derived.
    """
    suffix = f"p{proxy_id}"
    named = {var["key"] for var in docker_conf.get("env", []) if "{hostname}" in str(var.get("default", ""))}
    env = {
        key: (f"{value}-{suffix}" if key in named and value else value)
        for key, value in (recorded.get("env") or {}).items()
    }
    rename = device_id_renamer(env, docker_conf, f"p{proxy_id}")
    env = {key: rename(value) for key, value in env.items()}
    spec: dict[str, Any] = {
        "image": recorded.get("custom_image") or recorded.get("image"),
        "env": env,
        "cap_add": recorded.get("cap_add") or None,
        "labels": dict(recorded.get("labels") or {}),
    }
    if volumes := copy_volumes(recorded, proxy_id):
        spec["volumes"] = volumes
    if recorded.get("devices"):
        spec["devices"] = list(recorded["devices"])
    if recorded.get("resources"):
        spec["resources"] = recorded["resources"]
    if recorded.get("command") and docker_conf.get("command"):
        spec["command"] = orchestrator.filled_catalog_command(docker_conf["command"], env)
    elif recorded.get("command"):
        spec["command"] = rename(recorded["command"])
    return spec


def routed_spec(spec: dict[str, Any]) -> dict[str, Any]:
    """The earner of a service routed through a proxy from its deploy: the deploy's own spec.

    Unlike a copy (earner_spec), nothing is renamed: no direct container of
    the service runs on that box, so the routed one is the device the deploy
    named, and the device the provider is asked to link.
    """
    out: dict[str, Any] = {
        "image": spec.get("custom_image") or spec.get("image"),
        "env": dict(spec.get("env") or {}),
        "cap_add": spec.get("cap_add") or None,
        "labels": dict(spec.get("labels") or {}),
    }
    # The service's own volumes: it moved, so its identity goes with it.
    if spec.get("volumes"):
        out["volumes"] = dict(spec["volumes"])
    if spec.get("devices"):
        out["devices"] = list(spec["devices"])
    if spec.get("resources"):
        out["resources"] = spec["resources"]
    if spec.get("command"):
        out["command"] = spec["command"]
    # The mounts the operator moved on this deploy: the worker takes them from
    # the spec, never from the container it replaces (orchestrator._keep_live_mounts).
    if spec.get("moved_mounts"):
        out["moved_mounts"] = list(spec["moved_mounts"])
    return out


def runs_alone(recorded: dict[str, Any] | None, svc: dict[str, Any]) -> bool:
    """Whether a copy gets a tunnel of its own, behind a gate. The worker
    decides it from the copy's own spec (proxy_tunnel.needs_isolation): an
    isolated capability or any device. So the deployment record decides here
    too, and the catalog's definition only when there is no record yet. The
    other copies through a proxy on a box share one tunnel."""
    conf = recorded if recorded is not None else (svc.get("docker") or {})
    caps = {str(c).upper().removeprefix("CAP_") for c in conf.get("cap_add") or []}
    return bool(caps & PROXIED_ISOLATED_CAPS) or bool(conf.get("devices"))


def wireguard_tunnels(copies: list[tuple[int, str, bool]]) -> set[tuple[int, str]]:
    """The tunnels a WireGuard proxy's copies run in: one per box for those
    that share, and one each for a copy that runs alone (an isolated copy, a
    routed service). ``copies``: (worker id, slug, runs alone)."""
    return {(worker_id, slug if alone else "") for worker_id, slug, alone in copies}


def route_of(spec: dict[str, Any] | None) -> int | None:
    """The proxy a deployment record says the service runs through, or None for the box's own IP."""
    route = (spec or {}).get("route")
    proxy_id = route.get("proxy_id") if isinstance(route, dict) else None
    return proxy_id if isinstance(proxy_id, int) and not isinstance(proxy_id, bool) and proxy_id > 0 else None


def routed_entries(worker: dict[str, Any] | None, slug: str | None = None) -> list[dict[str, Any]]:
    """The proxied entries of a worker's last heartbeat that are a routed service (app/route_gate.py).

    Takes a worker row as the database returns it too, with ``system_info`` still JSON.
    """
    info = (worker or {}).get("system_info")
    if isinstance(info, str):
        try:
            worker = {**(worker or {}), "system_info": json.loads(info)}
        except ValueError:
            return []
    return [
        e
        for e in proxied_entries(worker)
        if e.get("routed") is True and (slug is None or egress.container_slug(e) == slug)
    ]


# ---------------------------------------------------------------------------
# Traffic cap
# ---------------------------------------------------------------------------


def cap_bytes(definition: dict[str, Any]) -> int | None:
    cap = definition.get("cap_gb")
    return int(float(cap) * GB) if cap else None


def threshold_bytes(definition: dict[str, Any]) -> int | None:
    cap = cap_bytes(definition)
    if cap is None:
        return None
    return int(cap * int(definition.get("cap_threshold_pct") or DEFAULT_THRESHOLD_PCT) / 100)


def cap_view(definition: dict[str, Any], state: dict[str, Any]) -> dict[str, Any]:
    return {
        "enabled": cap_bytes(definition) is not None,
        "cap_bytes": cap_bytes(definition),
        "threshold_pct": int(definition.get("cap_threshold_pct") or DEFAULT_THRESHOLD_PCT),
        "reset_day": definition.get("reset_day"),
        "used_bytes": int(state.get("used_bytes") or 0),
        "period_start": state.get("period_start"),
        "capped_at": state.get("capped_at"),
        "cap_reason": state.get("cap_reason"),
    }


#: How long a tunnel's counter baseline is kept after its last reading. Long
#: enough that a UI outage of weeks still finds the baseline, so the traffic of
#: a tunnel that kept running is counted once, not again from zero.
BASELINE_KEEP_SECONDS = 31 * 86400


def _cap_delta(previous: int | None, prev_started: str, current: int, started_at: str) -> int:
    """Bytes a tunnel moved since the last counted reading, for the cap.

    Unlike usage.counter_delta, the age of the baseline does not matter: the
    tunnel's counters run for the container's whole life, so the difference on
    the same container and the same start is exact after any gap. A first
    sighting counts everything, since the counter began at zero when the
    tunnel started. A counter that went back, or a new start time, is a
    restart: the new counter counts from zero.
    """
    if previous is None:
        return current
    if started_at and prev_started and started_at != prev_started:
        return current
    if current < previous:
        return current
    return current - previous


def account(
    state: dict[str, Any], definition: dict[str, Any], worker_id: int, entries: list[dict[str, Any]], now: float
) -> tuple[dict[str, Any], bool]:
    """Fold one heartbeat's tunnel counters into a proxy's state.

    Returns the new state and whether this reading crossed the cap threshold.
    A missing counter is unknown, not zero; see _cap_delta for the rest.
    """
    state = dict(state)
    counters = dict(state.get("counters") or {})
    used = int(state.get("used_bytes") or 0)
    for entry in entries:
        tid = str(entry.get("tunnel_container_id") or "")
        rx, tx = entry.get("net_rx_bytes"), entry.get("net_tx_bytes")
        if not tid or not isinstance(rx, int) or not isinstance(tx, int) or rx < 0 or tx < 0:
            continue
        started = str(entry.get("tunnel_started_at") or "")
        key = f"{worker_id}:{tid}"
        prev = counters.get(key)
        prev_started = str(prev[3]) if prev and len(prev) > 3 and prev[3] else ""
        used += _cap_delta(int(prev[0]) if prev else None, prev_started, rx, started)
        used += _cap_delta(int(prev[1]) if prev else None, prev_started, tx, started)
        counters[key] = [rx, tx, now, started]
        exit_ip = egress.public_ip(entry.get("exit_ip"))
        if exit_ip:
            state["last_exit_ip"] = exit_ip
            state["last_country"] = str(entry.get("exit_country") or "") or None
            state["last_checked_at"] = datetime.fromtimestamp(now, UTC).isoformat(timespec="seconds")
    # Baselines of tunnels gone for a month are dropped, so the state cannot grow forever.
    state["counters"] = {k: v for k, v in counters.items() if now - float(v[2]) < BASELINE_KEEP_SECONDS}
    state["used_bytes"] = used
    limit = threshold_bytes(definition)
    crossed = limit is not None and not state.get("capped_at") and used >= limit
    if crossed:
        state["capped_at"] = datetime.fromtimestamp(now, UTC).isoformat(timespec="seconds")
        state["cap_reason"] = cap_reason(definition, datetime.fromtimestamp(now, UTC).date())
    return state, crossed


def cap_reason(definition: dict[str, Any], when: date) -> str:
    cap = cap_bytes(definition) or 0
    pct = int(definition.get("cap_threshold_pct") or DEFAULT_THRESHOLD_PCT)
    reset = definition.get("reset_day")
    return (
        f"{definition.get('name') or 'This proxy'} reached {pct}% of its {cap / GB:g} GB cap on {when.isoformat()}"
        + (f"; it resets on day {reset} of the month" if reset else "; reset it by hand to start the copies again")
    )


def cap_change(
    old: dict[str, Any], new: dict[str, Any], state: dict[str, Any], today: date
) -> tuple[dict[str, Any], bool]:
    """Bring the cap state in line with an edited definition.

    Returns the new state and whether the copies the cap stopped should start
    again. A cap turned on starts a fresh period, so traffic from before it
    existed never counts against it. A cap turned off, or moved above what
    this period has used, lifts the stop.
    """
    if cap_bytes(new) is not None and cap_bytes(old) is None:
        return reset_state(state, today), bool(state.get("capped_at"))
    if not state.get("capped_at"):
        return dict(state), False
    limit = threshold_bytes(new)
    if limit is None or int(state.get("used_bytes") or 0) < limit:
        out = dict(state)
        out.pop("capped_at", None)
        out.pop("cap_reason", None)
        return out, True
    if (new.get("cap_gb"), new.get("cap_threshold_pct"), new.get("reset_day"), new.get("name")) != (
        old.get("cap_gb"),
        old.get("cap_threshold_pct"),
        old.get("reset_day"),
        old.get("name"),
    ):
        # Still over: keep the stop, but say it with the new numbers.
        out = dict(state)
        out["cap_reason"] = cap_reason(new, today)
        return out, False
    return dict(state), False


def reset_state(state: dict[str, Any], today: date) -> dict[str, Any]:
    """A new period: nothing used, no cap hit. Counter baselines are kept."""
    out = dict(state)
    out["used_bytes"] = 0
    out["period_start"] = today.isoformat()
    out.pop("capped_at", None)
    out.pop("cap_reason", None)
    return out


def reset_due(definition: dict[str, Any], state: dict[str, Any], today: date) -> bool:
    """True when the period that began on the last reset day has not been started yet."""
    day = definition.get("reset_day")
    if not day:
        return False
    if today.day >= day:
        boundary = today.replace(day=day)
    else:
        prev_month = today.month - 1 or 12
        prev_year = today.year - (1 if today.month == 1 else 0)
        boundary = date(prev_year, prev_month, day)
    start = state.get("period_start")
    if not start:
        return True
    try:
        return date.fromisoformat(str(start)) < boundary
    except ValueError:
        return True


# ---------------------------------------------------------------------------
# Egress: proxied copies are grouped by the proxy's exit IP, not the box's
# ---------------------------------------------------------------------------


def proxied_entries(worker: dict[str, Any] | None) -> list[dict[str, Any]]:
    """The proxied copies a worker's last heartbeat reported."""
    info = (worker or {}).get("system_info") or {}
    entries = info.get("proxied") if isinstance(info, dict) else None
    if not isinstance(entries, list):
        return []
    return [
        e
        for e in entries
        if isinstance(e, dict)
        and (e.get("slug") is None or isinstance(e.get("slug"), str))
        and (e.get("service") is None or isinstance(e.get("service"), str))
    ]


def proxy_exits(workers: list[dict[str, Any]], rotating_ids: set[int] | None = None) -> list[dict[str, Any]]:
    """Running proxied copies grouped by the exit IP the provider sees.

    Same invariants as egress.group_by_egress: an undetected or private exit
    is never grouped (it goes in one ``known: False`` bucket that claims
    nothing), and a proxy the owner marked as rotating is listed apart, since
    its exit changes per connection and grouping on one sample would be made up.

    A known group also names the boxes whose own line is that IP (``lines``)
    and each service that leaves from it more than once (``clashes``, from
    :func:`same_exit_sources`), so the page needs no rule of its own.
    """
    rotating_ids = rotating_ids or set()
    groups: dict[str, list[dict[str, Any]]] = {}
    unknown: list[dict[str, Any]] = []
    rotating: list[dict[str, Any]] = []
    for worker in workers or []:
        for entry in proxied_entries(worker):
            if str(entry.get("status")) != "running":
                continue
            member = {
                "worker_id": worker.get("id"),
                "worker_name": worker.get("name"),
                "slug": egress.container_slug(entry),
                "proxy_id": entry.get("proxy_id"),
            }
            if entry.get("proxy_id") in rotating_ids:
                rotating.append(member)
                continue
            ip = egress.public_ip(entry.get("exit_ip"))
            if ip is None:
                unknown.append(member)
            else:
                groups.setdefault(ip, []).append(member)
    out = []
    for ip, m in groups.items():
        # A service that leaves from this IP twice, a box's own line counted:
        # its provider may see one device too many.
        clashes = []
        for slug in sorted({member["slug"] for member in m}):
            sources = same_exit_sources(workers, slug, ip)
            if len(sources) > 1:
                clashes.append({"slug": slug, "sources": sources})
        out.append(
            {
                "exit_ip": ip,
                "known": True,
                "members": m,
                "shared": len(m) > 1,
                "lines": lines_on(workers, ip),
                "clashes": clashes,
            }
        )
    out.sort(key=lambda g: (-len(g["members"]), g["exit_ip"]))
    if rotating:
        out.append({"exit_ip": None, "known": False, "rotating": True, "members": rotating, "shared": False})
    if unknown:
        out.append({"exit_ip": None, "known": False, "members": unknown, "shared": False})
    return out


def same_exit_sources(
    workers: list[dict[str, Any]], slug: str, exit_ip: str | None, itself: tuple[Any, Any] | None = None
) -> list[dict[str, Any]]:
    """Where ``slug`` already leaves from ``exit_ip``: box lines and running proxied copies.

    Each source is ``{worker_id, worker_name, proxy_id}``, with ``proxy_id``
    None for the box's own line. Empty when the exit is unknown: undetected is
    not shared. ``itself`` is the (worker_id, proxy_id) of the copy being
    checked, whose own entry from the last heartbeat is not another copy.
    """
    ip = egress.public_ip(exit_ip)
    if ip is None:
        return []
    found: list[dict[str, Any]] = []
    for worker in workers or []:
        name = str(worker.get("name") or worker.get("id"))
        if egress.egress_of(worker) == ip and slug in egress.running_slugs(worker):
            found.append({"worker_id": worker.get("id"), "worker_name": name, "proxy_id": None})
        for entry in proxied_entries(worker):
            if itself is not None and (worker.get("id"), entry.get("proxy_id")) == itself:
                continue
            if (
                egress.container_slug(entry) == slug
                and str(entry.get("status")) == "running"
                and egress.public_ip(entry.get("exit_ip")) == ip
            ):
                found.append({"worker_id": worker.get("id"), "worker_name": name, "proxy_id": entry.get("proxy_id")})
    return found


def same_exit_copies(
    workers: list[dict[str, Any]], slug: str, exit_ip: str | None, itself: tuple[Any, Any] | None = None
) -> list[str]:
    """:func:`same_exit_sources` as the words of the deploy warning."""
    return [
        f"{s['worker_name']} (its own connection)"
        if s["proxy_id"] is None
        else f"{s['worker_name']} (through proxy {s['proxy_id']})"
        for s in same_exit_sources(workers, slug, exit_ip, itself)
    ]


def lines_on(workers: list[dict[str, Any]], exit_ip: str | None) -> list[dict[str, Any]]:
    """Every box whose own line leaves from ``exit_ip``, as ``{worker_id, worker_name}``.

    All of them: two boxes behind one connection share an IP. Empty when the
    exit is unknown or private, as undetected is not shared.
    """
    ip = egress.public_ip(exit_ip)
    if ip is None:
        return []
    return [
        {"worker_id": w.get("id"), "worker_name": str(w.get("name") or w.get("id"))}
        for w in workers or []
        if egress.egress_of(w) == ip
    ]
