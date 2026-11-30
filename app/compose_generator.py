"""Generate docker-compose.yml files from CashPilot service definitions.

Allows users to export compose files for individual services or all
deployed services, so they can run them independently via Portainer,
manual `docker compose up`, or any other tooling -- without giving
CashPilot direct Docker socket access.

Generated compose files include CashPilot labels so that if the socket
IS available, CashPilot can still discover and monitor these containers.
"""

from __future__ import annotations

import re
import socket
from typing import Any

import yaml

from app import arch as arch_mod
from app import gpu, orchestrator
from app.catalog import fence_gated, get_service, get_services
from app.constants import (
    CONTAINER_PREFIX,
    LABEL_CATEGORY,
    LABEL_DEPLOYED_BY,
    LABEL_MANAGED,
    LABEL_SERVICE,
    LABEL_VERSION,
    UNDEPLOYABLE_STATUSES,
)
from app.i18n import t

#: What the worker gives a service that declares no stop_timeout (see
#: orchestrator._parse_stop_timeout); the export must not give it less.
_DEFAULT_STOP_GRACE = 30


def _escape_interpolation(value: str) -> str:
    """Escape ${VAR} as $${VAR} so Docker Compose treats it as literal.

    Skips already-escaped sequences ($${). Does not handle bare $VAR (without braces)
    since catalog YAML exclusively uses the braced form.
    """
    return re.sub(r"(?<!\$)\$\{", "$${", value)


def _escape_value(value: str) -> str:
    """Escape every $ in a substituted value so Compose keeps it literal.

    Compose interpolates $VAR and ${VAR} in unquoted and double-quoted YAML
    values, so a credential like ``tok$word`` written into the file verbatim
    silently CHANGES when the exported file runs. $$ is the spec's literal form.
    """
    return value.replace("$", "$$")


def _substitute_env(value: str, env: dict[str, str]) -> str:
    """Fill ${KEY} placeholders from the emitted environment map.

    The catalog uses ${KEY} in `command` and volume host paths to mean "the value
    of this service's KEY variable" — and the worker deploy path substitutes them
    (app/main.py api_deploy). The exporter used to only ESCAPE them instead, so an
    exported honeygain/iproyal/traffmonetizer/packetstream/proxybase file ran the
    client with the literal eight characters "${EMAIL}" as its credentials: a file
    that could never authenticate, silently. Placeholders with no corresponding
    entry (proxyrack's ${UUID}) are left for _escape_interpolation, preserving the
    old template behavior for values CashPilot does not hold. Inserted values are
    $-escaped so a credential containing a dollar sign survives Compose's own
    interpolation pass.
    """
    return re.sub(r"\$\{(\w+)\}", lambda m: _escape_value(env[m.group(1)]) if m.group(1) in env else m.group(0), value)


def _is_named_volume(volume_str: str) -> str | None:
    """Return the volume name if the mapping uses a named volume, else None.

    Named volumes have a source that doesn't start with /, ., or ~. A source
    that starts with $ is a host path Compose fills in from the environment
    (see _volume_mapping), never a volume name.
    """
    source = volume_str.split(":")[0]
    if source and not source.startswith(("/", ".", "~", "$")):
        return source
    return None


def _volume_mapping(volume: str, env: dict[str, str], unfilled: dict[str, str]) -> str:
    """One volume line for the export: known values filled, missing paths required."""

    def fill(match: re.Match[str]) -> str:
        key = match.group(1)
        if key in unfilled:
            # No "}" or "$" in the message: it sits inside Compose's own ${...}.
            label = re.sub(r"[}$]", "", unfilled[key])
            return f"${{{key}:?set {key} to the host directory for {label}, in .env or the shell}}"
        if key in env:
            return _escape_value(env[key])
        return "$$" + match.group(0)[1:]

    return re.sub(r"\$\{(\w+)\}", fill, volume)


class GpuExportRefused(ValueError):
    """An AMD or Intel GPU entry whose render node the export cannot know."""


def _gpu_paths(svc: dict[str, Any], grant: dict[str, Any], gpu_host: dict[str, Any] | None) -> list[str]:
    """The device paths a deploy on the target worker would pass in, or GpuExportRefused."""
    name = svc.get("name") or svc.get("slug") or "This service"
    vendor = gpu.VENDOR_NAMES[grant["vendor"]]
    if gpu_host is None:
        raise GpuExportRefused(t("err.compose_generator.needs_gpu_which_compose_file", name=name, vendor=vendor))
    try:
        return gpu.render_devices(grant, gpu_host)
    except gpu.GpuRefused as exc:
        raise GpuExportRefused(
            t("err.compose_generator.needs_gpu_cashpilot_cannot_tell", name=name, vendor=vendor, exc=exc)
        ) from None


def _service_to_compose(
    svc: dict[str, Any],
    env_vars: dict[str, str] | None = None,
    hostname: str | None = None,
    arch: str | None = None,
    gpu_host: dict[str, Any] | None = None,
) -> dict[str, Any] | None:
    """Convert a single YAML service definition to a compose service block.

    Returns None if the service has no Docker image. ``arch`` names the box the
    file is for (amd64, arm64, arm); an entry with a per-architecture image gets
    that build, everything else is unchanged. The export has no worker to ask,
    so the caller has to say.
    """
    docker_conf = svc.get("docker", {})
    image = arch_mod.image_for(docker_conf, arch) if arch else docker_conf.get("image")
    if not image:
        return None

    slug = svc.get("slug", svc["name"].lower().replace(" ", "-"))
    service_name = f"{CONTAINER_PREFIX}{slug}"

    category = svc.get("category", "bandwidth")

    compose_svc: dict[str, Any] = {
        "image": image,
        "container_name": service_name,
        "restart": "unless-stopped",
        "labels": {
            LABEL_MANAGED: "true",
            LABEL_SERVICE: slug,
            LABEL_VERSION: "1",
            LABEL_CATEGORY: category,
            LABEL_DEPLOYED_BY: "compose",
        },
        "logging": {
            "driver": "json-file",
            "options": {"max-size": "10m", "max-file": "3"},
        },
    }

    # Hostname
    compose_svc["hostname"] = hostname or f"cashpilot-{slug}"

    # Environment variables
    env: dict[str, str] = {}
    # Required values nobody supplied: the file carries a placeholder for them.
    unfilled: dict[str, str] = {}
    for var in docker_conf.get("env", []):
        key = var["key"]
        default = var.get("default", "")
        if default:
            default = default.replace("{hostname}", hostname or socket.gethostname())
        supplied = env_vars.get(key) if env_vars else None
        # A blank value for a REQUIRED setting is not a value: as a host path it
        # would export the mount ":/app/identity", which Compose rejects without
        # naming the setting. It is unfilled, like one never supplied.
        if supplied is not None and (str(supplied).strip() or not var.get("required")):
            env[key] = supplied
        elif default:
            env[key] = default
        elif var.get("required"):
            env[key] = f"<{var.get('label', key)}>"
            unfilled[key] = str(var.get("label", key))
    if env:
        # $-escaped at emission: Compose interpolates inside environment values
        # too, so a stored password containing $ would otherwise change (or
        # error) when the exported file runs. The raw map stays unescaped — it
        # is also the substitution source for command/volumes, which escape at
        # their own emission point.
        compose_svc["environment"] = {key: _escape_value(value) for key, value in env.items()}

    # Ports
    ports = [str(p) for p in docker_conf.get("ports", [])]
    # Mysterium's WebUI on each UI_ADDRESS address and its UDP range 1:1, as the
    # worker publishes them; Compose takes a range in one line.
    ui = docker_conf.get("ui_port")
    if isinstance(ui, dict):
        for address in str(env.get(ui.get("env")) or "127.0.0.1").split(","):
            address = "127.0.0.1" if address.strip() == "localhost" else address.strip()
            if address:
                ports.append(f"{address}:{ui.get('port')}:{ui.get('port')}")
    rng = docker_conf.get("udp_port_range")
    if isinstance(rng, dict) and env.get(rng.get("env")):
        span = str(env[rng["env"]]).replace(":", "-")
        ports.append(f"{span}:{span}/udp")
    if ports:
        compose_svc["ports"] = ports

    # Volumes — fill ${VAR} host paths from known values, escape whatever remains.
    #
    # A path nobody supplied cannot take the "<Label>" placeholder the environment
    # block uses: as a host path it reads as a named volume, the file declares a
    # volume called "<Identity directory>", and Compose rejects the whole file with
    # an error that names neither setting. It becomes ${KEY:?...} instead, which
    # Compose fills from the user's .env or shell, and refuses to run without,
    # naming the variable.
    volumes = docker_conf.get("volumes", [])
    if volumes:
        compose_svc["volumes"] = [_volume_mapping(str(v), env, unfilled) for v in volumes]

    # Network mode
    network_mode = docker_conf.get("network_mode")
    if network_mode:
        compose_svc["network_mode"] = network_mode

    # Capabilities
    cap_add = docker_conf.get("cap_add")
    if cap_add:
        compose_svc["cap_add"] = cap_add

    # The GPU the worker would pass in (app/gpu.py). An AMD or Intel GPU goes in
    # by its render node, which differs per machine: renderD128 can be another
    # vendor's GPU. So the file names the node a deploy on the target worker
    # picks, from that worker's own read, or there is no export.
    grant = gpu.spec_of(svc)
    if grant and grant["vendor"] == "nvidia":
        compose_svc.setdefault("deploy", {})["resources"] = {
            "reservations": {"devices": [{"driver": "nvidia", "count": grant["count"], "capabilities": ["gpu"]}]}
        }
    elif grant:
        compose_svc["devices"] = [
            *compose_svc.get("devices", []),
            *(f"{p}:{p}" for p in _gpu_paths(svc, grant, gpu_host)),
        ]

    # The USB serial receiver of a sensor service (docker.serial_devices), mapped
    # as the worker maps it (main._build_deploy_devices): one exact
    # /dev/ttyUSB<n> or /dev/ttyACM<n>, same path inside, rw, never privileged.
    if docker_conf.get("serial_devices") is True:
        serial = str(env.get("SERIAL_DEVICE") or "").strip()
        if orchestrator._SERIAL_DEVICE_RE.fullmatch(serial):
            compose_svc["devices"] = [*compose_svc.get("devices", []), f"{serial}:{serial}:rw"]

    # Entrypoint override. EVERY $ is escaped, not just ${VAR}: a shell wrapper
    # uses bare $F and $@, and Compose would fill those from the host's
    # environment (empty), silently breaking the script. Nothing in an
    # entrypoint is meant for Compose to substitute.
    entrypoint = docker_conf.get("entrypoint")
    if isinstance(entrypoint, list) and entrypoint:
        compose_svc["entrypoint"] = [_escape_value(str(part)) for part in entrypoint]

    # Docker's init as PID 1, as the worker starts it (orchestrator.deploy_raw).
    # Some programs misbehave as PID 1: SRBMiner-Multi exits at once with an
    # empty log. The export cannot read the image's own ENTRYPOINT, so it skips
    # only an init the catalog names itself. An image whose ENTRYPOINT is tini
    # still runs behind Docker's init, which only adds a warning from tini.
    if not orchestrator._brings_own_init(
        {}, entrypoint if isinstance(entrypoint, list) else None, docker_conf.get("command")
    ):
        compose_svc["init"] = True

    # The stop grace the worker gives the same service: the catalog's, or 30
    # seconds when it declares none or something unusable (orchestrator's
    # _parse_stop_timeout). Leaving the key out gave the exported container
    # Docker's 10 seconds instead, shorter than a deployed one gets.
    stop_timeout = docker_conf.get("stop_timeout")
    try:
        grace = int(stop_timeout)
    except (TypeError, ValueError):
        grace = 0
    compose_svc["stop_grace_period"] = f"{grace if grace > 0 else _DEFAULT_STOP_GRACE}s"

    # Command — fill ${VAR} credentials from known values, escape whatever remains
    command = docker_conf.get("command")
    if command:
        compose_svc["command"] = _escape_interpolation(_substitute_env(command, env))

    # Durable resource limits. Compose accepts these as top-level service keys
    # under the same names the catalog uses; dropping them exported a container
    # WITHOUT its memory ceiling, OOM bias or CPU weight — silently less
    # protected than the same service deployed by the worker (CashPilot-65q4).
    # Only keys the catalog actually sets are emitted; absent stays absent.
    resources = docker_conf.get("resources") or {}
    if isinstance(resources, dict):
        for key in ("mem_limit", "mem_reservation", "cpu_shares", "oom_score_adj"):
            value = resources.get(key)
            if value is not None:
                compose_svc[key] = value

    return compose_svc


def generate_compose_single(
    slug: str,
    env_vars: dict[str, str] | None = None,
    hostname: str | None = None,
    arch: str | None = None,
    gpu_host: dict[str, Any] | None = None,
) -> str:
    """Generate a docker-compose.yml for a single service.

    ``gpu_host`` is the target worker's GPU read (``gpu.host_from_report``),
    which an AMD or Intel GPU entry needs to name its render node.
    """
    svc = get_service(slug)
    if not svc:
        raise ValueError(t("err.compose_generator.unknown_service", slug=slug))
    if svc.get("status") in UNDEPLOYABLE_STATUSES:
        # A compose file for a dead service is a runnable artifact pointing at
        # something that cannot earn — the export must refuse like the deploy
        # route does, not hand the user a working-looking YAML.
        raise ValueError(t("err.compose_generator.service_no_longer_available", slug=slug, status=svc.get("status")))
    if fence_gated(svc):
        # Compose would start it on Docker's say-so, before any LAN fence is in
        # place, on a network the other services share.
        raise ValueError(t("err.compose_generator.runs_only_behind_cashpilot_worker", name=svc.get("name") or slug))

    compose_svc = _service_to_compose(svc, env_vars, hostname, arch, gpu_host)
    if not compose_svc:
        raise ValueError(t("err.compose_generator.service_has_no_docker_image", slug=slug))

    compose = {
        "services": {
            f"{CONTAINER_PREFIX}{slug}": compose_svc,
        },
    }

    return _dump_compose(compose, slug)


def generate_compose_multi(
    slugs: list[str],
    env_map: dict[str, dict[str, str]] | None = None,
    hostname: str | None = None,
    arch: str | None = None,
    gpu_host: dict[str, Any] | None = None,
    *,
    skip_unknown_gpu: bool = False,
) -> str:
    """Generate a docker-compose.yml for multiple services.

    A named AMD or Intel GPU entry whose render node ``gpu_host`` cannot give
    refuses the export; ``skip_unknown_gpu`` (the export of everything) leaves
    it out instead.
    """
    services: dict[str, Any] = {}
    env_map = env_map or {}

    for slug in slugs:
        svc = get_service(slug)
        if not svc:
            continue
        if svc.get("status") in UNDEPLOYABLE_STATUSES or fence_gated(svc):
            continue
        try:
            compose_svc = _service_to_compose(svc, env_map.get(slug), hostname, arch, gpu_host)
        except GpuExportRefused:
            if skip_unknown_gpu:
                continue
            raise
        if compose_svc:
            services[f"{CONTAINER_PREFIX}{slug}"] = compose_svc

    if not services:
        raise ValueError(t("err.compose_generator.no_deployable_services_found"))

    compose = {"services": services}
    return _dump_compose(compose, "cashpilot-services")


def generate_compose_all(
    env_map: dict[str, dict[str, str]] | None = None,
    hostname: str | None = None,
    arch: str | None = None,
    gpu_host: dict[str, Any] | None = None,
) -> str:
    """Generate a docker-compose.yml for ALL services with Docker images."""
    all_svcs = get_services()
    slugs = [s.get("slug", s["name"].lower().replace(" ", "-")) for s in all_svcs if s.get("docker", {}).get("image")]
    return generate_compose_multi(slugs, env_map, hostname, arch, gpu_host, skip_unknown_gpu=True)


def _dump_compose(compose: dict, name: str) -> str:
    """Serialize compose dict to YAML with a header comment."""
    # Collect named volumes from all services
    named_volumes: set[str] = set()
    for svc in compose.get("services", {}).values():
        for vol in svc.get("volumes", []):
            vol_name = _is_named_volume(vol)
            if vol_name:
                named_volumes.add(vol_name)

    if named_volumes:
        compose["volumes"] = {v: {} for v in sorted(named_volumes)}

    header = (
        f"# Generated by CashPilot for: {name}\n"
        "# https://github.com/GeiserX/CashPilot\n"
        "#\n"
        "# Replace <placeholder> values with your actual credentials.\n"
        "# Deploy with: docker compose up -d\n"
        "#\n"
        "# CashPilot labels are included so the dashboard can discover\n"
        "# and monitor these containers even without Docker socket access.\n\n"
    )
    return header + yaml.dump(
        compose,
        default_flow_style=False,
        sort_keys=False,
        allow_unicode=True,
    )
