"""Does a running container still match what a redeploy would build? (UI side)

A redeploy rebuilds a container from the current catalog plus the settings this
worker's deployment was recorded with (see ``_merge_recorded_spec`` in
app/main.py). A container made before a catalog fix keeps running without it,
and nothing said so: Bitping containers ran from July to October 2026 without
NET_RAW, which the catalog added after they were made, and every probe failed
with "Operation not permitted".

``container_drift`` compares the container's shape, as the worker reads it
(``orchestrator._shape``), with what a redeploy would produce, and returns each
difference in plain words. Only differences a redeploy fixes count, so every
finding has the same remedy. The image tag of a provider image is never drift:
provider images follow their default tag on purpose. CashPilot's own images
are pinned in the catalog, so a different tag there is.
"""

from __future__ import annotations

import contextlib
import hashlib
import json
import re
import shlex
from typing import Any

from app import arch, catalog, gpu, lan_fence, orchestrator
from app.constants import EPHEMERAL_PORTS
from app.i18n import say

#: Repositories CashPilot builds itself (images/<slug>/). The catalog pins their tag.
OWN_IMAGE_PREFIX = "drumsergio/cashpilot-"


#: The catalog fields a container is judged on. A fingerprint of these is what an
#: "Ignore" is tied to, so a later catalog fix to any of them shows again, while
#: an edit to a service's notes or description does not.
_JUDGED_FIELDS = (
    "image",
    "image_by_arch",
    "cap_add",
    "devices",
    "privileged",
    "entrypoint",
    "network_mode",
    "ports",
    "volumes",
    "env",
    "command",
    "fence_gated",
    "ui_port",
    "udp_port_range",
    "runtime",
)


def catalog_fingerprint(svc: dict[str, Any] | None) -> str:
    """A short hash of what the catalog says about the judged fields of ``svc``."""
    docker_conf = (svc or {}).get("docker") or {}
    judged = {field: docker_conf.get(field) for field in _JUDGED_FIELDS}
    judged["env"] = [
        {k: var.get(k) for k in ("key", "required", "default")}
        for var in judged.get("env") or []
        if isinstance(var, dict)
    ]
    if "gpu" in docker_conf:
        # Only when declared, so every fingerprint made before the GPU grant stays as it was.
        judged["gpu"] = docker_conf["gpu"]
    if "serial_devices" in docker_conf:
        # The same for the serial receiver opt-in (sensor services).
        judged["serial_devices"] = docker_conf["serial_devices"]
    blob = json.dumps(judged, sort_keys=True, default=str)
    return hashlib.sha256(blob.encode()).hexdigest()[:16]


def _caps(values: Any) -> set[str]:
    return {str(cap).upper().removeprefix("CAP_") for cap in values or []}


def _device_target(spec: Any) -> str:
    """The path inside the container of a catalog device ("host[:container[:perms]]")."""
    parts = str(spec).split(":")
    return (parts[1] if len(parts) > 1 and parts[1] else parts[0]).rstrip("/")


def _volume_targets(volumes: Any) -> set[str]:
    """Mount targets of catalog volume strings or of a recorded spec's volumes dict."""
    targets: set[str] = set()
    if isinstance(volumes, dict):
        for spec in volumes.values():
            bind = str((spec or {}).get("bind") or "").rstrip("/") if isinstance(spec, dict) else ""
            if bind:
                targets.add(bind)
    elif isinstance(volumes, list):
        for mapping in volumes:
            parts = str(mapping).split(":")
            if len(parts) > 1 and parts[1]:
                targets.add(parts[1].rstrip("/"))
    return targets


def _catalog_port_keys(docker_conf: dict[str, Any]) -> set[str]:
    keys: set[str] = set()
    for mapping in docker_conf.get("ports") or []:
        try:
            keys.add(catalog.parse_port(mapping)[0])
        except ValueError:
            continue
    return keys


def _split_ref(ref: str) -> tuple[str, str]:
    """repository and tag of an image reference; "latest" for no tag, "" for a bare digest."""
    ref, _, digest = ref.partition("@")
    slash = ref.rfind("/")
    colon = ref.rfind(":")
    if colon > slash:
        return ref[:colon], ref[colon + 1 :]
    return ref, "" if digest else "latest"


def same_docker_command(a: str | None, b: str | None) -> bool:
    """Compared as Docker receives them: docker-py splits a string command with shlex."""
    try:
        return shlex.split(a or "") == shlex.split(b or "")
    except (AttributeError, ValueError):
        return (a or "") == (b or "")


def _names(values: set[str]) -> str:
    return ", ".join(sorted(values))


#: Per network namespace: the worker, on its own bridge, reads its own value and
#: never the host's, so the warning names the reservation instead of checking it.
RESERVED_PORTS_SYSCTL = "net.ipv4.ip_local_reserved_ports"
#: systemd-sysctl reads only *.conf files there.
RESERVED_PORTS_FILE = "/etc/sysctl.d/90-mysterium-ports.conf"


def move_advice(
    svc: dict[str, Any] | None,
    shape: dict[str, Any] | None,
    recorded: dict[str, Any] | None,
    isolation_mode: str | None,
) -> dict[str, Any] | None:
    """For a fence-gated container still on the host's network: the one action, and what to fix first.

    ``action`` depends on the worker's isolation mode (lan_fence.move_advice);
    ``redeploy`` says whether the worker reports a mode where a redeploy alone does it; ``warning`` is set
    when the recorded UDP range, which the redeploy keeps, overlaps Linux's
    ephemeral range, where one port a host program holds fails the start.
    None for any other container.
    """
    if not svc or not isinstance(shape, dict) or not catalog.fence_gated(svc):
        return None
    if shape.get("network_mode") != "host":
        return None
    docker_conf = svc.get("docker") or {}
    name = svc.get("name") or "it"
    advice: dict[str, Any] = {
        # A Reason, worded in the reader's language here, where the page's locale is known.
        "action": say(lan_fence.move_advice(isolation_mode, name)),
        # Only where the worker says a redeploy alone works: one that reports no
        # mode yet may be in legacy, off or on Podman, where it is refused.
        "redeploy": isolation_mode in (lan_fence.MODE_ON, lan_fence.MODE_OPERATOR),
        "warning": None,
    }
    rng = docker_conf.get("udp_port_range")
    key = str(rng.get("env") or "") if isinstance(rng, dict) else ""
    value = str(((recorded or {}).get("env") or {}).get(key) or "").strip() if key else ""
    m = re.fullmatch(r"(\d{1,5}):(\d{1,5})", value)
    cap = int(rng.get("max_ports") or catalog.MAX_UDP_PORTS) if isinstance(rng, dict) else catalog.MAX_UDP_PORTS
    low = EPHEMERAL_PORTS[0]
    default = next((str(v.get("default") or "") for v in docker_conf.get("env") or [] if v.get("key") == key), "")
    example = ""
    d = re.fullmatch(r"(\d{1,5}):(\d{1,5})", default)
    if d and int(d[2]) + 100 < low:
        example = f", such as {int(d[1]) + 100}:{int(d[2]) + 100}"
    if m and int(m[2]) - int(m[1]) + 1 > cap:
        # Wider than a deploy publishes: the redeploy is refused, so reserving it is no way out.
        advice["warning"] = (
            f"Its recorded {key}, {value}, spans {int(m[2]) - int(m[1]) + 1} ports, more than the {cap} a deploy "
            f"publishes, so the redeploy is refused until it is narrower. Before you redeploy, set {key} to a free "
            f"range of at most {cap} ports below {low} other than the default{example} (a value equal to the default "
            "keeps the recorded one), and change the router forward to match."
        )
    elif m and int(m[1]) <= EPHEMERAL_PORTS[1] and int(m[2]) >= EPHEMERAL_PORTS[0]:
        advice["warning"] = (
            f"Its recorded {key}, {value}, overlaps Linux's ephemeral range ({low}-{EPHEMERAL_PORTS[1]}), which the "
            "redeploy keeps: on its own network every port in it is published, and one a host program holds fails "
            f"the start. Before you redeploy, set {key} to a free range below {low} other than the default{example} "
            "(a value equal to the default keeps the recorded one), and change the router forward to match. "
            f"Or keep this range and reserve it on the host, so the kernel stops handing its ports out. First read "
            f"sysctl {RESERVED_PORTS_SYSCTL}: if it lists ranges, add {m[1]}-{m[2]} to them, comma-separated, and use "
            f"the whole list below, or the write drops them. Then run sudo sysctl -w {RESERVED_PORTS_SYSCTL}="
            f"{m[1]}-{m[2]}, and put the line {RESERVED_PORTS_SYSCTL} = {m[1]}-{m[2]} in "
            f"{RESERVED_PORTS_FILE} so it survives a reboot. That stops automatic picks only: a program that binds one of "
            "these ports by number still fails the start. If you've reserved this range on the host, you can redeploy."
        )
    return advice


def container_drift(
    svc: dict[str, Any] | None,
    shape: dict[str, Any] | None,
    recorded: dict[str, Any] | None,
    *,
    custom_image: str | None = None,
    worker_arch: str | None = None,
) -> list[str]:
    """Each way ``shape`` differs from what a redeploy on its worker would build.

    ``recorded`` is this worker's deployment record, or None for a container
    with none (made by hand, or before records were kept): then only what comes
    from the catalog alone is judged, never what a record would have decided.
    An empty list means the container matches, or that there is nothing to
    compare (an older worker sends no shape).
    """
    if not svc or not isinstance(shape, dict):
        return []
    docker_conf = svc.get("docker") or {}
    found: list[str] = []

    # Capabilities, devices and the entrypoint always come from the catalog.
    want_caps, have_caps = _caps(docker_conf.get("cap_add")), _caps(shape.get("cap_add"))
    if missing := want_caps - have_caps:
        found.append(
            f"missing {_names(missing)}, which the catalog now grants; the container was made without "
            f"{'it' if len(missing) == 1 else 'them'}"
        )
    if extra := have_caps - want_caps:
        found.append(f"still has {_names(extra)}, which the catalog no longer grants")

    want_devices = {_device_target(d) for d in docker_conf.get("devices") or []} - {""}
    have_devices = set(shape.get("devices") or [])
    # A serial receiver (docker.serial_devices) is the one the deployment record
    # names in SERIAL_DEVICE (or the catalog default when the record omits the
    # key, matching main._merge_recorded_spec), as main._build_deploy_devices
    # maps it. With no record, which receiver it should be is the record's to
    # decide, so an exact /dev/ttyUSB<n> or /dev/ttyACM<n> is left unjudged.
    serial_devices: set[str] = set()
    if docker_conf.get("serial_devices") is True:
        if recorded is None:
            serial_devices = {d for d in have_devices if catalog.SERIAL_DEVICE_RE.fullmatch(d)}
        else:
            rec_env = recorded.get("env") if isinstance(recorded.get("env"), dict) else {}
            if "SERIAL_DEVICE" in rec_env:
                raw_serial = rec_env.get("SERIAL_DEVICE")
            else:
                raw_serial = next(
                    (
                        v.get("default")
                        for v in docker_conf.get("env") or []
                        if isinstance(v, dict) and v.get("key") == "SERIAL_DEVICE"
                    ),
                    "",
                )
            chosen = str(raw_serial or "").strip()
            if catalog.SERIAL_DEVICE_RE.fullmatch(chosen):
                want_devices = want_devices | {chosen}
    if missing := want_devices - have_devices:
        found.append(f"missing device {_names(missing)}, which the catalog now passes in")
    grant = gpu.spec_of(svc)
    nvidia_grant = bool(grant) and grant["vendor"] == "nvidia"
    # An AMD or Intel grant's render nodes (and /dev/kfd for ROCm) are picked by
    # the worker from the host (app/gpu.py), so they are the catalog's even
    # though it names none. Any other GPU node, with no grant or an NVIDIA one,
    # is flagged below like any device the catalog does not pass in.
    gpu_devices = (
        {d for d in have_devices if d in gpu.RENDER_NODE_CEILING or (grant["rocm"] and d == gpu.KFD)}
        if grant and not nvidia_grant
        else set()
    )
    if extra := have_devices - want_devices - gpu_devices - serial_devices:
        found.append(f"still has device {_names(extra)}, which the catalog no longer passes in")
    # "gpu" in shape: a worker older than the grant sends no request list, and
    # then nothing is known about the requests.
    if "gpu" in shape:
        # A GPU device request only an NVIDIA grant makes. One left from a grant
        # the catalog removed or changed keeps the GPU until a redeploy.
        have_requests = {str(d) for d in shape.get("gpu") or []}
        if extra := have_requests - ({"nvidia"} if nvidia_grant else set()):
            found.append(f"still has GPU access ({_names(extra)} device request), which the catalog no longer grants")
        if nvidia_grant and "nvidia" not in have_requests:
            found.append("missing GPU, which the catalog now passes in")
    if grant and not nvidia_grant:
        # An AMD or Intel grant needs a render node: /dev/kfd alone is no GPU. A
        # ROCm grant also needs /dev/kfd, which a container made before rocm was
        # set lacks.
        if not gpu_devices & set(gpu.RENDER_NODE_CEILING):
            found.append("missing GPU, which the catalog now passes in")
        elif grant["rocm"] and gpu.KFD not in gpu_devices:
            found.append(f"missing device {gpu.KFD}, which the catalog now passes in")

    if shape.get("privileged") and not docker_conf.get("privileged"):
        found.append("runs privileged, which CashPilotClub no longer allows")

    entrypoint = docker_conf.get("entrypoint")
    if isinstance(entrypoint, list) and entrypoint and shape.get("entrypoint") != [str(p) for p in entrypoint]:
        found.append("starts with a different entrypoint than the catalog declares")

    # Network mode and ports: the record wins on a redeploy, the catalog otherwise.
    # A fence-gated service is the exception: its namespace is the catalog's
    # alone (app/main.py _fence_gated_spec), so a record from when it shared
    # the host's network does not count.
    rec = recorded or {}
    gated = catalog.fence_gated(svc)
    if gated:
        network_mode = docker_conf.get("network_mode")
    else:
        network_mode = rec.get("network_mode") if "network_mode" in rec else docker_conf.get("network_mode")
    want_host = network_mode == "host"
    have_host = shape.get("network_mode") == "host"
    if want_host != have_host:
        reach = (
            "its NET_ADMIN reaches the host's firewall"
            if "NET_ADMIN" in have_caps
            else "the LAN fence does not cover it"
        )
        found.append(
            "uses its own network, but should share the host's"
            if want_host
            else "shares the host's network" + (f", where {reach}" if gated else "")
        )
    elif not want_host:
        recorded_ports = None if gated else rec.get("ports")
        want_ports = set(recorded_ports) if recorded_ports else _catalog_port_keys(docker_conf)
        if gated and isinstance(docker_conf.get("ui_port"), dict):
            want_ports.add(f"{docker_conf['ui_port'].get('port')}/tcp")
        rng = docker_conf.get("udp_port_range")
        if gated and isinstance(rng, dict):
            # The range a redeploy publishes: the recorded value, else the catalog default.
            value = (rec.get("env") or {}).get(rng.get("env")) or next(
                (v.get("default") for v in docker_conf.get("env") or [] if v.get("key") == rng.get("env")), ""
            )
            with contextlib.suppress(ValueError):
                want_ports |= set(
                    catalog.expand_udp_range(str(value or ""), int(rng.get("max_ports") or catalog.MAX_UDP_PORTS))
                )
        if missing := want_ports - set(shape.get("ports") or []):
            found.append(f"does not publish port {_names(missing)}")
    if gated and shape.get("restart_policy") not in (None, "no"):
        found.append(
            f"Docker starts it on its own (restart policy {shape['restart_policy']}), before the worker has "
            "confirmed the LAN fence"
        )

    # Mounts: a redeploy keeps the recorded ones and adds the ones the catalog gained.
    want_mounts = _volume_targets(docker_conf.get("volumes")) | _volume_targets(rec.get("volumes"))
    if missing := want_mounts - set(shape.get("mounts") or []):
        found.append(f"has no mount at {_names(missing)}, which the catalog now declares")

    # Env: the keys a redeploy always sets to something (required, or with a
    # default). A key the command template uses reaches the service on the
    # command line, so its absence from the environment changes nothing; the
    # command check below judges it.
    have_env = set(shape.get("env_keys") or [])
    in_command = set(re.findall(r"\$\{(\w+)\}", str(docker_conf.get("command") or "")))
    want_env = {
        var["key"]
        for var in docker_conf.get("env") or []
        if isinstance(var, dict)
        and var.get("key")
        and var["key"] not in in_command
        # A wallet seed kept in the node's own file is never in its env (app/wallet_seed.py).
        and not var.get("seed_file")
        and (var.get("required") or str(var.get("default") or ""))
    }
    if missing := want_env - have_env:
        found.append(f"has no {_names(missing)} setting, which the catalog now sets")

    # The command carries credentials, so the worker never reports it. The
    # record holds the one this container was made with; a redeploy fills the
    # catalog's current template from the same recorded env.
    if recorded and "command" in recorded:
        template = docker_conf.get("command") or ""
        env = {var["key"]: var.get("default", "") for var in docker_conf.get("env") or [] if isinstance(var, dict)}
        env.update(recorded.get("env") or {})
        try:
            expected_command = orchestrator.filled_catalog_command(template, env)
        except ValueError:
            # An invalid command template cannot be compared to the recorded one.
            pass
        else:
            if not same_docker_command(recorded.get("command"), expected_command):
                found.append("runs an older command; the catalog has changed it since")

    # CashPilot's own images are pinned, so a different tag is an image a fix
    # never reached. A different repository or digest is already reported as
    # "Outdated" by the image check, so only the tag is judged here.
    want_image = custom_image or arch.image_for(docker_conf, worker_arch) or ""
    have_image = str(shape.get("image") or "")
    if gated and want_image and have_image and have_image != want_image:
        # It holds NET_ADMIN, so it runs only the image the catalog names exactly.
        found.append(f"runs {have_image}; the catalog pins {want_image}")
        return found
    if want_image.startswith(OWN_IMAGE_PREFIX) and have_image:
        w_repo, w_tag = _split_ref(want_image)
        h_repo, h_tag = _split_ref(have_image)
        if w_repo == h_repo and w_tag and h_tag and w_tag != h_tag:
            found.append(f"runs {h_repo}:{h_tag}; the catalog now pins {w_tag}")

    return found
