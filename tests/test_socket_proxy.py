"""The Docker socket proxy: the shipped compose files, the policy, and what the
worker tells you when the proxy refuses a call.

The live proof (real proxy, real daemon, positive control without the proxy) is
scripts/socket_proxy_live_test.sh. These tests pin what can be checked without
a daemon: the policy the compose files ship, and the worker's side of it.
"""

from __future__ import annotations

import functools
import os
import posixpath
import re
import sys
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import MagicMock, patch

import pytest
import yaml
from fastapi.testclient import TestClient

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

from docker.errors import APIError  # noqa: E402

from app import orchestrator, worker_api  # noqa: E402
from tests import test_update_feature as tuf  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))

import socket_proxy_policy as spp  # noqa: E402

# Read from docker-compose.yml, not typed here, so a Dependabot bump of the
# compose files is not red on this line alone. Every other compose file must
# carry exactly this string, and the docs must name its version.
PINNED = yaml.safe_load((ROOT / "docker-compose.yml").read_text())["services"]["cashpilot-socket-proxy"]["image"]
assert re.fullmatch(r"codeswhat/sockguard:\d+\.\d+\.\d+@sha256:[0-9a-f]{64}", PINNED), PINNED
PROXY_SOCKET = f"unix://{orchestrator.PROXY_SOCKET_DIR}/docker.sock"


def _compose(name: str) -> dict:
    return yaml.safe_load((ROOT / name).read_text())


def _policy_of(compose: dict) -> dict:
    config = compose["configs"]["cashpilot_socket_policy"]
    if "file" in config:
        # A file config is copied into the proxy as it is: no interpolation.
        return yaml.safe_load((ROOT / config["file"]).read_text())
    content = config["content"]
    # Compose turns `$$` into `$`; nothing else in the block is interpolated.
    assert re.search(r"(?<!\$)\$(?!\$)", content.replace("$$", "")) is None, "an unescaped $ in the policy"
    return yaml.safe_load(content.replace("$$", "$"))


@functools.cache
def _catalog() -> tuple[dict, ...]:
    # Read once: parsing every entry takes seconds, and the policy checks below
    # ask for it once per mutation and compose file. policy_problems only reads it.
    return tuple(
        yaml.safe_load(p.read_text()) or {}
        for p in sorted((ROOT / "services").rglob("*.yml"))
        if not p.name.startswith("_")
    )


def _allowed(policy: dict, method: str, path: str) -> bool:
    """First matching rule wins, as in sockguard; `*` stops at `/`, `**` does not."""
    for rule in policy["rules"]:
        m = rule["match"]
        if m["method"] not in ("*", method):
            continue
        pattern = re.escape(m["path"]).replace(r"\*\*", ".*").replace(r"\*", "[^/]*")
        if re.fullmatch(pattern, path):
            return rule["action"] == "allow"
    return False


def policy_problems(policy: dict, catalog: tuple[dict, ...]) -> list[str]:
    """Everything wrong with a policy, so a mutated copy can prove each check fires."""
    problems: list[str] = []
    create = policy["request_body"]["container_create"]
    exec_ = policy["request_body"]["exec"]
    if create.get("allow_privileged") is not False:
        problems.append("privileged containers allowed")
    if not create.get("require_no_new_privileges"):
        problems.append("no-new-privileges not required")
    for key in ("allow_host_pid", "allow_host_ipc", "allow_host_userns"):
        if create.get(key):
            problems.append(f"{key} on")
    # Only the Activity reader of a host-network earner joined the host cgroup
    # namespace (app/activity.py). No catalog earner shares the host's network
    # since Mysterium moved onto the fenced bridge, so nothing needs it.
    if create.get("allow_host_cgroupns"):
        problems.append("allow_host_cgroupns on: no earner shares the host's network")
    if any((svc.get("docker") or {}).get("network_mode") == "host" for svc in catalog):
        problems.append("a catalog earner shares the host's network")
    # The LAN fence creates its bridge with driver options and moves earners
    # with a forced disconnect (app/lan_fence.py); nothing else may open up.
    network = policy["request_body"].get("network") or {}
    for key in ("allow_driver_options", "allow_disconnect_force"):
        if network.get(key) is not True:
            problems.append(f"network {key} off: the LAN fence needs it")
    for key in sorted(set(network) - {"allow_driver_options", "allow_disconnect_force"}):
        if network.get(key):
            problems.append(f"network {key} on: the LAN fence does not need it")
    if create.get("allow_all_capabilities") or create.get("allow_all_devices"):
        problems.append("capability or device allowlist switched off")
    caps = {c.upper().removeprefix("CAP_") for c in create.get("allowed_capabilities") or []}
    devices = set(create.get("allowed_devices") or [])
    for svc in catalog:
        docker = svc.get("docker") or {}
        for cap in docker.get("cap_add") or []:
            if str(cap).upper().removeprefix("CAP_") not in caps:
                problems.append(f"{svc.get('slug')} needs capability {cap}")
        for dev in docker.get("devices") or []:
            if str(dev).split(":")[0] not in devices:
                problems.append(f"{svc.get('slug')} needs device {dev}")
    # The GPU grant (app/gpu.py): one NVIDIA request with the gpu capability,
    # and render nodes by exact path, never /dev/dri (a prefix opens card*).
    if create.get("allow_device_requests"):
        problems.append("device requests allowed without the allowlist")
    if create.get("allowed_device_requests") != [{"driver": "nvidia", "allowed_capabilities": [["gpu"]]}]:
        problems.append("the device request allowlist is not exactly nvidia with [[gpu]]")
    for dev in devices:
        if dev.rstrip("/") in ("/dev", "/dev/dri") or re.fullmatch(r"/dev/dri/card\d*", dev):
            problems.append(f"device {dev} allowed: it opens the display control nodes")
    for dev in ("/dev/dri/renderD128", "/dev/kfd"):
        if dev not in devices:
            problems.append(f"device {dev} not allowed: a catalog GPU grant needs it")
    commands = exec_.get("allowed_commands") or []
    for argv in spp.catalog_commands():
        if argv not in commands:
            problems.append(f"exec {argv[:2]} not allowed")
    if exec_.get("allowed_env_vars") != ["CASHPILOT_EXEC_SENDS_NO_ENV"]:
        problems.append("exec Env not limited to the sentinel")
    if ["sh"] in commands or any(argv[:1] == ["sh"] and len(argv) < 3 for argv in commands):
        problems.append("a bare shell is allowed")
    response = policy["response"]
    for key in ("redact_container_env", "redact_mount_paths", "redact_network_topology"):
        if response.get(key) is not False:
            problems.append(f"{key} on: the worker reads those fields")
    if create.get("allowed_bind_mounts"):
        problems.append("bind mounts allowed in YAML, not only through the environment")
    # Owner isolation: what keeps a compromised worker out of the UI's
    # container, its environment and its data volume (app/owner_migrate.py).
    ownership = policy.get("ownership") or {}
    if ownership.get("owner") != "worker" or ownership.get("label_key") != "cashpilot.deployed-by":
        problems.append("owner isolation off, or not on the worker's cashpilot.deployed-by label")
    if ownership.get("allow_cross_owner_namespace_sharing") is not False:
        problems.append("a container may join a namespace of a container the worker does not own")
    if ownership.get("allow_unowned_images") is not True:
        problems.append("allow_unowned_images off: earner images carry no owner label")
    volume = policy["request_body"].get("volume") or {}
    if volume.get("allow_driver_opts") or volume.get("allow_custom_drivers"):
        problems.append("volume driver options or drivers allowed: a volume could point at a host folder")
    for method, path in (
        ("POST", "/swarm/init"),
        ("POST", "/plugins/pull"),
        ("POST", "/build"),
        ("POST", "/containers/abc/update"),
        ("POST", "/containers/abc/attach"),
        ("POST", "/containers/abc/kill"),
        ("POST", "/commit"),
        ("GET", "/containers/abc/export"),
        ("GET", "/events"),
        ("POST", "/images/load"),
        ("POST", "/session"),
        ("DELETE", "/images/abc"),
    ):
        if _allowed(policy, method, path):
            problems.append(f"{method} {path} allowed")
    last = policy["rules"][-1]
    if last["match"] != {"method": "*", "path": "/**"} or last["action"] != "deny":
        problems.append("the last rule is not a deny-everything")
    return problems


COMPOSE_FILES = spp.COMPOSE_FILES


# ---------------------------------------------------------------------------
# The shipped compose files
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("name", COMPOSE_FILES)
def test_the_worker_has_no_socket_and_reaches_docker_through_the_proxy(name):
    services = _compose(name)["services"]
    worker = services["cashpilot-worker"]
    assert not any("docker.sock" in str(v) for v in worker.get("volumes") or [])
    assert f"DOCKER_HOST={PROXY_SOCKET}" in worker["environment"]
    assert f"cashpilot_docker_api:{orchestrator.PROXY_SOCKET_DIR}" in worker["volumes"]
    assert "cashpilot-socket-proxy" in worker["depends_on"]
    for var in (orchestrator.COMPOSE_DIR_ENV, orchestrator.BIND_MOUNTS_ENV):
        assert any(str(e).startswith(f"{var}=") for e in worker["environment"])


@pytest.mark.parametrize("name", COMPOSE_FILES)
def test_the_proxy_is_pinned_and_holds_the_socket_read_only(name):
    compose = _compose(name)
    proxy = compose["services"]["cashpilot-socket-proxy"]
    assert proxy["image"] == PINNED
    assert proxy["container_name"] == orchestrator.PROXY_SERVICE
    assert "/var/run/docker.sock:/var/run/docker.sock:ro" in proxy["volumes"]
    assert proxy["cap_drop"] == ["ALL"]
    assert "no-new-privileges:true" in proxy["security_opt"]
    assert proxy["network_mode"] == "none"
    assert compose["volumes"]["cashpilot_docker_api"]["name"] == orchestrator.PROXY_VOLUME
    # Only the UI and the worker carry labels the update could act on; the
    # proxy is never in the update's service list.
    assert proxy["configs"] == [{"source": "cashpilot_socket_policy", "target": "/etc/sockguard/sockguard.yaml"}]
    binds = next(e for e in proxy["environment"] if "ALLOWED_BIND_MOUNTS" in e)
    # An unset variable must never become an empty entry: sockguard reads ""
    # as the prefix of every absolute path. And the placeholder must be a path
    # Docker can never create, or a first bind makes it a real, writable
    # folder whose planted symlink a second bind follows to the host's /.
    assert "${CASHPILOT_COMPOSE_DIR:-/dev/null/" in binds
    assert "${CASHPILOT_PROXY_BIND_MOUNTS:-/dev/null/" in binds
    assert ":-}" not in binds and ":-," not in binds


#: Where the host's Docker daemon listens. A bind of the socket, or of any
#: folder above it, hands a container root on the host.
RAW_SOCKETS = ("/var/run/docker.sock", "/run/docker.sock")
#: The .env line that keeps cashpilot-migrate from starting (UPGRADING.md, 4.0).
MIGRATE_SWITCH = "CASHPILOT_MIGRATE_ON_UP"


#: Sentinel for an unset variable with no default when inspecting mount sources.
UNSET_VAR = "/__UNSET__"


def _interpolate(value: object, env: dict[str, str], unset: str = "") -> str:
    """Compose's ${VAR:-default}, ${VAR-default} and ${VAR}, innermost first so a
    nested default resolves too. Whatever is left with a `$` is a form this does
    not read, and the socket check below treats it as the socket."""
    text, inner = str(value), re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(?::?-([^${}]*))?\}")
    while True:

        def _sub(m: re.Match[str]) -> str:
            val = env.get(m.group(1))
            if val:
                return val
            return m.group(2) if m.group(2) is not None else unset

        done = inner.sub(_sub, text)
        if done == text:
            return text
        text = done


def _is_raw_socket(source: str) -> bool:
    if "$" in source:
        return True  # fail closed on a variable the check could not resolve
    if not source.startswith("/"):
        return False  # a relative folder next to the compose file
    source = posixpath.normpath("/" + source.lstrip("/"))
    if source == UNSET_VAR or (source.startswith(UNSET_VAR) and not source.startswith(UNSET_VAR + "/")):
        return True  # unset variable could expand to / or /var/run
    return source.endswith(".sock") or any(s == source or s.startswith(source.rstrip("/") + "/") for s in RAW_SOCKETS)


def _holds_the_raw_socket(svc: dict, compose: dict) -> bool:
    if svc.get("privileged"):
        return True  # privileged gives full host access, equivalent to the raw socket
    if svc.get("pid"):
        return True  # host or shared PID namespace can reach /proc/<pid>/root
    if svc.get("volumes_from"):
        return True  # whatever another container mounts, this one gets too
    named = compose.get("volumes") or {}
    for mount in svc.get("volumes") or []:
        if "docker.sock" in str(mount):
            return True
        # Interpolate first: a ${VAR:-default} has a colon of its own. Read an
        # unset variable both ways: as Compose does (empty, so "${X}/run" is
        # /run) and as a sentinel (so "${X}" or "${X}run" alone still counts).
        for unset in ("", UNSET_VAR):
            if isinstance(mount, dict):
                source = _interpolate(mount.get("source", ""), {}, unset=unset)
            else:
                source = _interpolate(mount, {}, unset=unset).split(":", 1)[0]
            if source in named:
                # A named volume, unless its driver binds or points at a host folder.
                vol = named[source] or {}
                opts = vol.get("driver_opts") or {}
                if "device" not in opts and "bind" not in str(opts.get("o", "")):
                    continue
                source = _interpolate(opts.get("device", ""), {}, unset=unset)
            if _is_raw_socket(source):
                return True
    return False


def _starts_by_default(svc: dict, env: dict[str, str]) -> bool:
    """Whether `docker compose up -d`, with this .env, starts the service.

    Compose 2.24 and newer read `scale`; 2.17 to 2.23 read `deploy.replicas`
    alone. A service either one would start counts as started."""
    if svc.get("profiles"):
        return False

    def count(value: object) -> int | None:
        return None if value is None else int(_interpolate(value, env) or 1)

    scale, replicas = count(svc.get("scale")), count((svc.get("deploy") or {}).get("replicas"))
    new = next((c for c in (scale, replicas) if c is not None), 1)
    old = replicas if replicas is not None else (scale if scale and scale > 1 else 1)
    return new != 0 or old != 0


def _raw_socket_holders(name: str, env: dict[str, str]) -> set[str]:
    compose = _compose(name)
    return {
        svc_name
        for svc_name, svc in compose["services"].items()
        if _starts_by_default(svc, env) and _holds_the_raw_socket(svc, compose)
    }


@pytest.mark.parametrize("name", COMPOSE_FILES)
def test_no_service_that_starts_by_default_holds_the_raw_socket_but_the_proxy(name):
    """The proxy is the one service that holds the host's socket, read-only.

    The only other is the one-shot migration, which old installs still need at
    their first `up` on this file, so in 3.x it starts by default. It must
    carry the .env switch that stops it, and with the switch set, the proxy
    alone holds the socket. A new service that binds the socket, a folder above
    it or another container's volumes fails here, whatever its name."""
    assert _raw_socket_holders(name, {}) <= {"cashpilot-socket-proxy", "cashpilot-migrate"}
    assert _raw_socket_holders(name, {MIGRATE_SWITCH: "0"}) == {"cashpilot-socket-proxy"}
    migrate = _compose(name)["services"]["cashpilot-migrate"]
    switch = f"${{{MIGRATE_SWITCH}:-1}}"
    assert migrate["scale"] == switch, "4.0 flips the default to 0, not before"
    # With scale alone at 0, Compose 2.17 to 2.23 still starts the migration
    # and stops making the proxy and the worker wait for it.
    assert migrate["deploy"] == {"replicas": switch}
    assert f"`{MIGRATE_SWITCH}`" in (ROOT / "docs" / "configuration.md").read_text()


def test_the_raw_socket_check_sees_every_way_in():
    """The check above, against the mounts it must catch and the ones it must not."""
    named = {
        "volumes": {
            "cashpilot_docker_api": {},
            "hostrun": {"driver": "local", "driver_opts": {"type": "none", "o": "bind", "device": "/var/run"}},
            "hostrun_var": {"driver": "local", "driver_opts": {"type": "none", "o": "bind", "device": "${HOST_RUN}"}},
            "hostrun_custom": {"driver": "custom", "driver_opts": {"device": "/var/run"}},
        }
    }
    held = [
        {"volumes": ["/var/run/docker.sock:/var/run/docker.sock"]},
        {"volumes": ["/var/run/docker.sock:/var/run/docker.sock:ro"]},
        {"volumes": ["/run/docker.sock:/sock"]},
        {"volumes": ["/var/run:/host-run"]},
        {"volumes": ["/:/host"]},
        {"volumes": ["${SOCK:-/var/run/docker.sock}:/var/run/docker.sock"]},
        {"volumes": [{"type": "bind", "source": "/var/run/", "target": "/r"}]},
        {"volumes": ["/run/user/1000/podman/podman.sock:/var/run/docker.sock"]},
        {"volumes_from": ["cashpilot-socket-proxy"]},
        {"privileged": True},
        {"pid": "host"},
        {"pid": "service:cashpilot-socket-proxy"},
        # Variables Compose reads and a narrow pattern would not.
        {"volumes": ["${docker_sock:-/var/run/docker.sock}:/var/run/docker.sock"]},
        {"volumes": ["${A:-${B:-/var/run}}:/host-run"]},
        {"volumes": ["$SOCK:/var/run/docker.sock"]},
        {"volumes": ["${HOST_RUN}:/host-run"]},
        {"volumes": ["${HOST_RUN}run:/host-run"]},
        {"volumes": ["${HOST_RUN}/run:/host-run"]},
        {"volumes": ["${X}/var/run:/host-run"]},
        {"volumes": [{"type": "bind", "source": "${HOST_RUN}", "target": "/host-run"}]},
        {"volumes": ["/var/./run/../run:/host-run"]},
        # A named volume whose driver binds or points at a host folder.
        {"volumes": ["hostrun:/host-run"]},
        {"volumes": ["hostrun_var:/host-run"]},
        {"volumes": ["hostrun_custom:/host-run"]},
    ]
    for svc in held:
        assert _holds_the_raw_socket(svc, named), svc
    free = [
        {"volumes": ["cashpilot_docker_api:/run/cashpilot-docker"]},
        {"volumes": ["./cashpilot-migrate-state:/state", "/var/lib/data:/data"]},
        {"volumes": ["${APP_DATA_DIR}/data/ui:/data"]},
        {},
    ]
    for svc in free:
        assert not _holds_the_raw_socket(svc, named), svc
    both = {"scale": "${X:-1}", "deploy": {"replicas": "${X:-1}"}}
    assert not _starts_by_default(both, {"X": "0"})
    assert _starts_by_default(both, {})
    assert not _starts_by_default({"profiles": ["tools"]}, {})
    assert not _starts_by_default({"deploy": {"replicas": 0}}, {})
    # Scale alone at 0: Compose 2.17 to 2.23 starts it anyway.
    assert _starts_by_default({"scale": 0}, {})


#: Compose files whose worker the in-app update recreates through the proxy:
#: everything it mounts and joins has to carry the owner label.
UPDATED_THROUGH_THE_PROXY = (
    "docker-compose.yml",
    "docker-compose.fleet.yml",
    "docker-compose.build.yml",
    "docker-compose.worker.yml",
)
OWNER = {"cashpilot.deployed-by": "worker"}


#: Runtipi marks an app stopped when one of its containers has exited, so its
#: migration sleeps after a successful run and the proxy waits for it to be healthy.
RUNTIPI = "contrib/app-stores/runtipi/cashpilot/docker-compose.yml"


@pytest.mark.parametrize("name", COMPOSE_FILES)
def test_the_migration_runs_once_before_the_proxy_and_holds_nothing_else(name):
    compose = _compose(name)
    services = compose["services"]
    migrate = services["cashpilot-migrate"]
    if name == RUNTIPI:
        assert migrate["entrypoint"] == [
            "sh",
            "-c",
            # A done mark left by the last run must not count for this one.
            "rm -f /state/.done && if [ ! -e /state/.imported ]; then cp -a /legacy-state/. /state/ && touch /state/.imported; fi"
            " && python -m app.owner_migrate && touch /state/.done && exec sleep infinity",
        ]
        assert migrate["restart"] == "on-failure:3"
        assert migrate["healthcheck"]["test"] == ["CMD", "test", "-f", "/state/.done"]
        condition = {"cashpilot-migrate": {"condition": "service_healthy"}}
    else:
        assert migrate["entrypoint"] == ["python", "-m", "app.owner_migrate"]
        assert migrate["restart"] == "no"
        condition = {"cashpilot-migrate": {"condition": "service_completed_successfully"}}
    # One container at most: the fixed container_name refuses a second.
    assert migrate["scale"] == "${CASHPILOT_MIGRATE_ON_UP:-1}"
    assert migrate["deploy"] == {"replicas": "${CASHPILOT_MIGRATE_ON_UP:-1}"}
    assert migrate["image"] == services["cashpilot-worker"]["image"]
    assert migrate["network_mode"] == "none"
    assert migrate["cap_drop"] == ["ALL"]
    assert "no-new-privileges:true" in migrate["security_opt"]
    mounts = {}
    for m in migrate["volumes"]:
        source, target = (m["source"], m["target"]) if isinstance(m, dict) else str(m).split(":")[:2]
        mounts[target] = source
    if name == RUNTIPI:
        # 3.0.0's state folder, read-only, copied into the volume once.
        assert mounts.pop("/legacy-state") == "${APP_DATA_DIR}/data/migrate"
        assert "${APP_DATA_DIR}/data/migrate:/legacy-state:ro" in migrate["volumes"]
    assert mounts.keys() == {"/var/run/docker.sock", "/state"}
    assert mounts["/var/run/docker.sock"] == "/var/run/docker.sock"
    if name == RUNTIPI:
        # Runtipi makes the app's data folder world-writable, and never touches
        # a volume. Its in-app update is refused (no CASHPILOT_COMPOSE_DIR).
        assert mounts["/state"] in compose["volumes"], mounts["/state"]
    else:
        # A host folder: a named volume here would be one the in-app update's
        # Compose run asks the proxy about, and the proxy refuses.
        assert mounts["/state"].startswith(("./", "/", "${")), mounts["/state"]
    assert "labels" not in migrate, "the migration must not be the worker's to touch"
    assert services["cashpilot-socket-proxy"]["depends_on"] == condition
    if "cashpilot-ui" in services:
        assert services["cashpilot-ui"]["depends_on"] == condition


@pytest.mark.parametrize("name", COMPOSE_FILES)
def test_the_worker_and_its_socket_volume_carry_the_owner_label(name):
    compose = _compose(name)
    assert compose["services"]["cashpilot-worker"]["labels"] == OWNER
    assert compose["volumes"]["cashpilot_docker_api"]["labels"] == OWNER


@pytest.mark.parametrize("name", UPDATED_THROUGH_THE_PROXY)
def test_what_the_update_recreates_the_worker_with_is_labelled_and_the_ui_data_is_not(name):
    compose = _compose(name)
    services = compose["services"]
    worker = services["cashpilot-worker"]
    # `up -d --no-deps cashpilot-worker` still makes sure every named volume and
    # network of the worker's dependencies exists, asking the proxy for each one.
    chain, todo = set(), ["cashpilot-worker"]
    while todo:
        svc = todo.pop()
        if svc not in chain:
            chain.add(svc)
            todo.extend(services[svc].get("depends_on") or [])
    assert {"cashpilot-socket-proxy", "cashpilot-migrate"} <= chain
    for svc in sorted(chain):
        for mount in services[svc].get("volumes") or []:
            key = str(mount).split(":", 1)[0]
            if key in (compose.get("volumes") or {}):
                assert (compose["volumes"][key] or {}).get("labels") == OWNER, f"{svc}: {key}"
        for net in services[svc].get("networks") or []:
            assert compose["networks"][net]["labels"] == OWNER, f"{svc}: {net}"
    if "cashpilot-ui" in services:
        assert not (compose["volumes"]["cashpilot_data"] or {}).get("labels")
        assert "cashpilot_data:/data" in services["cashpilot-ui"]["volumes"]
        assert "labels" not in services["cashpilot-ui"]
    pairs = dict(
        item.split("=", 1)
        for e in services["cashpilot-migrate"]["environment"]
        if e.startswith("CASHPILOT_MIGRATE_COMPOSE_VOLUMES=")
        for item in e.split("=", 1)[1].split(",")
    )
    # Every renamed volume is copied from its old name into the one the worker mounts.
    assert pairs["cashpilot_worker_data"] == "cashpilot_worker_data_owned"
    assert "cashpilot_worker_data_owned:/data" in worker["volumes"]
    if "cashpilot-ui" in services:
        assert pairs["cashpilot_fleet"] == "cashpilot_fleet_owned"
        assert "cashpilot_fleet_owned:/fleet" in worker["volumes"]


def test_every_compose_file_carries_the_generated_policy():
    assert spp.main(["--check"]) == 0
    policies = {name: _policy_of(_compose(name)) for name in COMPOSE_FILES}
    first = policies[COMPOSE_FILES[0]]
    assert all(p == first for p in policies.values())
    assert first == yaml.safe_load(spp.policy())


@pytest.mark.parametrize("name", COMPOSE_FILES)
def test_the_shipped_policy_has_no_problems(name):
    assert policy_problems(_policy_of(_compose(name)), _catalog()) == []


def test_the_policy_lets_the_lan_fence_build_and_use_its_network():
    # Without these a fresh install with the fence on refuses every bridge
    # deploy (app/lan_fence.py ensure_network, reattach).
    policy = _policy_of(_compose("docker-compose.yml"))
    for method, path in (
        ("POST", "/networks/create"),
        ("POST", "/networks/abc123/connect"),
        ("POST", "/networks/abc123/disconnect"),
        ("DELETE", "/networks/abc123"),
    ):
        assert _allowed(policy, method, path), (method, path)


def test_the_policy_allows_every_call_the_worker_makes():
    policy = _policy_of(_compose("docker-compose.yml"))
    for method, path in spp.ALLOWED_CALLS:
        concrete = path.replace("**", "drumsergio/cashpilot-worker").replace("*", "abc123")
        assert _allowed(policy, method, concrete), (method, path)


# Positive controls: each mutation must make policy_problems report something,
# or the check above could not fail.
MUTATIONS = {
    "privileged": lambda p: p["request_body"]["container_create"].update(allow_privileged=True),
    "no nnp": lambda p: p["request_body"]["container_create"].update(require_no_new_privileges=False),
    "host pid": lambda p: p["request_body"]["container_create"].update(allow_host_pid=True),
    "host cgroupns": lambda p: p["request_body"]["container_create"].update(allow_host_cgroupns=True),
    "no network driver options": lambda p: p["request_body"]["network"].update(allow_driver_options=False),
    "no forced disconnect": lambda p: p["request_body"]["network"].pop("allow_disconnect_force"),
    "custom network drivers": lambda p: p["request_body"]["network"].update(allow_custom_drivers=True),
    "drop NET_ADMIN": lambda p: p["request_body"]["container_create"]["allowed_capabilities"].remove("NET_ADMIN"),
    "drop tun": lambda p: p["request_body"]["container_create"].update(allowed_devices=[]),
    "drop a reader": lambda p: p["request_body"]["exec"]["allowed_commands"].pop(),
    "exec env": lambda p: p["request_body"]["exec"].update(allowed_env_vars=["PATH"]),
    "bare shell": lambda p: p["request_body"]["exec"]["allowed_commands"].append(["sh"]),
    "redact env": lambda p: p["response"].update(redact_container_env=True),
    "yaml binds": lambda p: p["request_body"]["container_create"].update(allowed_bind_mounts=["/"]),
    "swarm": lambda p: p["rules"].insert(0, {"match": {"method": "POST", "path": "/swarm/**"}, "action": "allow"}),
    "update": lambda p: p["rules"].insert(
        0, {"match": {"method": "POST", "path": "/containers/*/update"}, "action": "allow"}
    ),
    "no final deny": lambda p: p["rules"].pop(),
    "no ownership": lambda p: p.pop("ownership"),
    "another owner": lambda p: p["ownership"].update(owner="ui"),
    "another label": lambda p: p["ownership"].update(label_key="cashpilot.managed"),
    "cross-owner namespaces": lambda p: p["ownership"].update(allow_cross_owner_namespace_sharing=True),
    "unowned images refused": lambda p: p["ownership"].update(allow_unowned_images=False),
    "volume driver opts": lambda p: p["request_body"]["volume"].update(allow_driver_opts=True),
    "blanket device requests": lambda p: p["request_body"]["container_create"].update(allow_device_requests=True),
    "dri prefix": lambda p: p["request_body"]["container_create"]["allowed_devices"].append("/dev/dri"),
    "card node": lambda p: p["request_body"]["container_create"]["allowed_devices"].append("/dev/dri/card0"),
    "drop nvidia request": lambda p: p["request_body"]["container_create"].update(allowed_device_requests=[]),
    "amd request": lambda p: p["request_body"]["container_create"]["allowed_device_requests"].append(
        {"driver": "amd", "allowed_capabilities": [["gpu"]]}
    ),
    "drop render nodes": lambda p: p["request_body"]["container_create"].update(allowed_devices=["/dev/net/tun"]),
}


@pytest.mark.parametrize("mutation", sorted(MUTATIONS))
def test_each_policy_check_can_fail(mutation):
    policy = yaml.safe_load(spp.policy())
    MUTATIONS[mutation](policy)
    assert policy_problems(policy, _catalog()), mutation


def test_a_catalog_reader_the_policy_lacks_fails_the_check(tmp_path):
    svc = tmp_path / "bandwidth" / "newnode.yml"
    svc.parent.mkdir()
    svc.write_text(yaml.safe_dump({"slug": "newnode", "collector": {"node_read": {"command": ["cat", "/x"]}}}))
    assert ["cat", "/x"] in spp.catalog_commands(tmp_path)
    assert ["cat", "/x"] not in _policy_of(_compose("docker-compose.yml"))["request_body"]["exec"]["allowed_commands"]


def _copy_policy_files(tmp_path: Path) -> None:
    for name in (spp.POLICY_FILE, *COMPOSE_FILES, *spp.TWICE_INTERPOLATED, spp.UNRAID_WORKER):
        (tmp_path / name).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / name).write_text((ROOT / name).read_text())


def test_the_policy_check_catches_a_hand_edited_compose_file(tmp_path, monkeypatch):
    _copy_policy_files(tmp_path)
    monkeypatch.setattr(spp, "ROOT", tmp_path)
    assert spp.main(["--check"]) == 0
    edited = tmp_path / "contrib/app-stores/runtipi/cashpilot/docker-compose.yml"
    edited.write_text(edited.read_text().replace("allow_privileged: false", "allow_privileged: true", 1))
    assert spp.main(["--check"]) == 1


@pytest.mark.parametrize(
    "edit",
    (
        lambda t: t.replace("allow_privileged: false", "allow_privileged: true", 1),
        lambda t: t + "  - {match: {method: POST, path: /swarm/init}, action: allow}\n",
        lambda t: t.replace("do not edit by hand", "edited by hand", 1),
    ),
    ids=("loosened", "rule-added", "header"),
)
def test_the_policy_check_catches_a_hand_edited_policy_file(tmp_path, monkeypatch, edit):
    """The compose files read the policy from cashpilot-socket-policy.yaml, so
    that file is generated output too: an edit by hand is drift, and --check
    says so, as it does for an inline block."""
    _copy_policy_files(tmp_path)
    monkeypatch.setattr(spp, "ROOT", tmp_path)
    assert spp.main(["--check"]) == 0
    policy = tmp_path / spp.POLICY_FILE
    policy.write_text(edit(policy.read_text()))
    assert spp.main(["--check"]) == 1
    # Without --check it writes the generated file back.
    assert spp.main([]) == 0
    assert policy.read_text() == (ROOT / spp.POLICY_FILE).read_text()


def test_the_policy_check_catches_a_missing_policy_file(tmp_path, monkeypatch):
    _copy_policy_files(tmp_path)
    (tmp_path / spp.POLICY_FILE).unlink()
    monkeypatch.setattr(spp, "ROOT", tmp_path)
    assert spp.main(["--check"]) == 1


def test_the_policy_check_refuses_a_shipped_compose_file_back_on_inline_content(tmp_path, monkeypatch):
    """Inline `content:` needs Compose 2.23.1; the shipped files must keep the file form."""
    from app import socket_policy

    _copy_policy_files(tmp_path)
    name = spp.READS_POLICY_FILE[0]
    text = (tmp_path / name).read_text()
    inline = text.replace(
        "    file: ./cashpilot-socket-policy.yaml\n", "    content: |\n" + socket_policy.compose_block()
    )
    assert inline != text
    (tmp_path / name).write_text(inline)
    monkeypatch.setattr(spp, "ROOT", tmp_path)
    with pytest.raises(SystemExit, match="must read the policy from"):
        spp.main(["--check"])


@pytest.mark.parametrize("name", spp.READS_POLICY_FILE)
def test_the_shipped_compose_files_read_the_policy_from_the_file_next_to_them(name):
    """Compose before 2.23.1 refuses `configs.content` (Synology Container
    Manager ships 2.20.1); a `file:` config it reads."""
    compose = _compose(name)
    assert compose["configs"] == {"cashpilot_socket_policy": {"file": f"./{spp.POLICY_FILE}"}}
    text = (ROOT / name).read_text()
    assert "content:" not in text and spp.BEGIN not in text


def test_the_policy_file_is_the_generated_policy_with_its_fingerprint():
    from app import socket_policy

    shipped = (ROOT / spp.POLICY_FILE).read_text()
    assert shipped == socket_policy.policy_file()
    assert yaml.safe_load(shipped) == yaml.safe_load(socket_policy.policy())
    # A file config is not interpolated, so a `$` stays single.
    assert "$$" not in shipped and "$id" in shipped
    header = re.search(r"^# Fingerprint ([0-9a-f]{16}):", shipped, re.M)
    assert header and header.group(1) == socket_policy.digest()
    for name in spp.READS_POLICY_FILE:
        env = _compose(name)["services"]["cashpilot-socket-proxy"]["environment"]
        assert f"CASHPILOT_PROXY_POLICY={header.group(1)}" in env, name


def test_the_image_writes_the_policy_file(monkeypatch, capsys):
    """The stale-policy fix's second command: the worker image prints the
    policy file of its release, reading nothing."""
    code, out, _ = _filter("", monkeypatch, capsys, ["--policy-file"])
    assert (code, out) == (0, (ROOT / spp.POLICY_FILE).read_text())


@pytest.mark.parametrize("quote", ["", "'", '"'])
def test_the_policy_update_preserves_a_comment_after_the_filename(quote, monkeypatch, capsys):
    shipped = (ROOT / "docker-compose.worker.yml").read_text()
    path = f"./{spp.POLICY_FILE}"
    annotated = shipped.replace(f"file: {path}", f"file: {quote}{path}{quote}  # local note")
    assert annotated != shipped
    code, out, err = _filter(annotated, monkeypatch, capsys)
    assert code == 0, err
    assert out == annotated


def test_a_hash_in_the_policy_filename_is_not_a_comment():
    from app import socket_policy

    assert not socket_policy.reads_policy_file(f"file: ./{spp.POLICY_FILE}#other")


def test_the_image_refuses_a_compose_file_that_reads_another_policy_file(monkeypatch, capsys):
    shipped = (ROOT / "docker-compose.worker.yml").read_text()
    other = shipped.replace("file: ./cashpilot-socket-policy.yaml", "file: ./my-policy.yaml")
    assert other != shipped
    code, out, err = _filter(other, monkeypatch, capsys)
    assert (code, out) == (1, "")
    assert spp.POLICY_FILE in err


def test_the_policy_quotes_shell_dollars_for_compose():
    block = spp.compose_block()
    assert "$(" not in block.replace("$$(", "")
    assert "$$id" in block


def test_the_sockguard_digest_matches_the_documented_one():
    for doc in ("SECURITY.md", "docs/security-defaults.md"):
        assert PINNED.split("@")[0] in (ROOT / doc).read_text(), doc


# ---------------------------------------------------------------------------
# The worker's side: proxied(), the refusal, the deploy guard
# ---------------------------------------------------------------------------


def _api_error(status: int, body: object | None, text: str = "") -> APIError:
    response = MagicMock()
    response.status_code = status
    if body is None:
        response.json.side_effect = ValueError("not JSON")
    else:
        response.json.return_value = body
    return APIError(f"{status} Client Error", response=response, explanation=text or "x")


def hidden_worker_client() -> MagicMock:
    """A client behind a proxy that hides the worker's own container, as the Home
    Assistant add-on's does: 403 for the hostname, 404 for the documented name."""
    import socket

    from docker.errors import NotFound

    def get(name):
        if name == socket.gethostname():
            raise _api_error(403, {"message": "request denied by sockguard policy"})
        raise NotFound(f"No such container: {name}")

    client = MagicMock()
    client.containers.get.side_effect = get
    return client


SOCKGUARD_403 = {
    "message": "request denied by sockguard policy",
    "method": "POST",
    "path": "/v1.47/containers/create",
    "reason": 'container create denied: capability "SYS_ADMIN" is not in the allowed list',
}


def test_proxied_reads_docker_host(monkeypatch):
    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    assert orchestrator.proxied() is True
    assert orchestrator.docker_access() == "proxy"
    monkeypatch.setenv("DOCKER_HOST", "unix:///var/run/docker.sock")
    assert orchestrator.proxied() is False
    monkeypatch.delenv("DOCKER_HOST")
    assert orchestrator.docker_access() == "socket"


def test_a_proxy_refusal_reads_its_reason():
    text = orchestrator.proxy_refusal(_api_error(403, SOCKGUARD_403))
    assert text == (
        'The Docker socket proxy refused this: container create denied: capability "SYS_ADMIN" '
        "is not in the allowed list."
    )


def test_a_refused_bind_says_which_setting_allows_it():
    body = {**SOCKGUARD_403, "reason": 'container create denied: bind mount source "/srv/storj" is not allowlisted'}
    text = orchestrator.proxy_refusal(_api_error(403, body))
    assert '"/srv/storj" is not allowlisted' in text
    assert "CASHPILOT_PROXY_BIND_MOUNTS" in text


def test_a_path_rule_refusal_reads_its_reason():
    body = {**SOCKGUARD_403, "reason": "the CashPilot worker does not use this Docker API call"}
    assert orchestrator.proxy_refusal(_api_error(403, body)).endswith("does not use this Docker API call.")


def test_an_owner_policy_refusal_is_the_proxy_too():
    body = {"message": 'owner policy denied access to volume "x" referenced by container HostConfig.Binds'}
    assert "owner policy denied" in orchestrator.proxy_refusal(_api_error(403, body))


@pytest.mark.parametrize(
    "exc",
    [
        _api_error(409, SOCKGUARD_403),  # not a 403
        _api_error(403, {"message": "forbidden by an authz plugin"}),  # Docker's own 403
        _api_error(403, None, "not JSON"),
        _api_error(403, ["a list"]),
        ValueError("no status at all"),
    ],
)
def test_anything_else_is_not_a_proxy_refusal(exc):
    assert orchestrator.proxy_refusal(exc) is None


def test_a_long_or_multiline_reason_is_one_capped_line():
    body = {**SOCKGUARD_403, "reason": "denied:\n" + "x" * 1000}
    text = orchestrator.proxy_refusal(_api_error(403, body))
    assert "\n" not in text
    assert len(text) < 400


@asynccontextmanager
async def _noop_lifespan(a):
    yield


def _worker_deploy(spec: dict, **patches):
    worker_api.app.router.lifespan_context = _noop_lifespan
    with (
        patch("app.worker_api._verify_api_key"),
        patch("app.worker_api.orchestrator.deploy_raw", **patches) as m,
    ):
        resp = TestClient(worker_api.app, raise_server_exceptions=False).post(
            "/api/containers/honeygain/deploy", json=spec
        )
    return resp, m


def test_the_deploy_route_returns_the_proxy_reason_as_a_403():
    resp, _ = _worker_deploy({"image": "img"}, side_effect=_api_error(403, SOCKGUARD_403))
    assert resp.status_code == 403
    assert resp.json()["detail"].startswith("The Docker socket proxy refused this: container create denied")


def test_the_deploy_route_keeps_docker_errors_as_409():
    resp, _ = _worker_deploy({"image": "img"}, side_effect=_api_error(409, {"message": "Conflict"}, "name in use"))
    assert resp.status_code == 409
    assert resp.json()["detail"].startswith("Docker refused the container: ")


@pytest.mark.parametrize("volume", orchestrator.PROXY_VOLUMES)
def test_the_proxy_volume_can_never_go_to_a_container(volume):
    # The old name too: a worker on an older compose file still has its socket there.
    resp, deploy = _worker_deploy({"image": "img", "volumes": {volume: {"bind": "/x", "mode": "rw"}}})
    assert resp.status_code == 403
    assert "Docker socket" in resp.json()["detail"]
    deploy.assert_not_called()


def test_proxied_a_bind_outside_the_allowed_folders_is_refused_before_anything_is_touched(monkeypatch):
    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    monkeypatch.setenv("CASHPILOT_COMPOSE_DIR", "/srv/cashpilot")
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", "/storage/storj,/storage/data/")
    ok, deploy = _worker_deploy({"image": "img", "volumes": {"/storage/data": {"bind": "/d", "mode": "rw"}}})
    assert ok.status_code == 200, ok.text
    resp, deploy = _worker_deploy({"image": "img", "volumes": {"/storage/storjx": {"bind": "/d", "mode": "rw"}}})
    assert resp.status_code == 403
    assert "add /storage/storjx to CASHPILOT_PROXY_BIND_MOUNTS" in resp.json()["detail"]
    deploy.assert_not_called()


@pytest.mark.parametrize("source", ["/storage/data/node", "/storage/storj/a/b", "/storage/data/node/"])
def test_proxied_a_folder_under_a_listed_one_is_refused_with_the_exact_path_to_add(monkeypatch, source):
    """A listed folder opens itself, never what is under it. A deploy that could
    bind <folder>/link after planting link -> / in <folder> would get the host's
    root through the proxy, so only an exact entry is bindable."""
    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    monkeypatch.delenv("CASHPILOT_COMPOSE_DIR", raising=False)
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", "/storage/storj,/storage/data/")
    resp, deploy = _worker_deploy({"image": "img", "volumes": {source: {"bind": "/d", "mode": "rw"}}})
    assert resp.status_code == 403, resp.text
    detail = resp.json()["detail"]
    assert f"add {source.rstrip('/')} to CASHPILOT_PROXY_BIND_MOUNTS" in detail
    assert "not a folder under one" in detail
    deploy.assert_not_called()


@pytest.mark.parametrize("source", ["/storage/storj", "/storage/storj/", "/storage/data", "/storage/data/"])
def test_proxied_a_listed_folder_binds_with_or_without_a_trailing_slash(monkeypatch, source):
    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    monkeypatch.delenv("CASHPILOT_COMPOSE_DIR", raising=False)
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", "/storage/storj,/storage/data/")
    resp, deploy = _worker_deploy({"image": "img", "volumes": {source: {"bind": "/d", "mode": "rw"}}})
    assert resp.status_code == 200, resp.text
    deploy.assert_called_once()


@pytest.mark.parametrize(
    "source",
    [
        "/storage/storj/link/..",
        "/storage/storj/../storj",
        "/storage/data/x/../../data",
        "//storage/storj",
        "/storage/./storj",
        "/storage//storj",
    ],
)
def test_proxied_an_untidy_spelling_of_a_listed_folder_is_refused(monkeypatch, source):
    """The kernel resolves link/.. through the link, so /storage/storj/link/..
    is wherever the link points, one level up, not /storage/storj. The proxy
    compares the text as written, so it would refuse the other spellings after
    the running container is gone."""
    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    monkeypatch.delenv("CASHPILOT_COMPOSE_DIR", raising=False)
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", "/storage/storj,/storage/data/")
    resp, deploy = _worker_deploy({"image": "img", "volumes": {source: {"bind": "/d", "mode": "rw"}}})
    assert resp.status_code == 403, resp.text
    assert "Write it as /storage/" in resp.json()["detail"]
    deploy.assert_not_called()


@pytest.mark.parametrize("source", ["/storage/storj", "/storage/storj/data"])
def test_proxied_a_listed_path_with_another_listed_one_inside_it_is_refused(monkeypatch, source):
    """With /storage/storj and /storage/storj/data both listed, a container that
    binds the first could swap data for link -> / and a second deploy that
    binds the other would follow it. Neither binds until one is taken out."""
    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    monkeypatch.delenv("CASHPILOT_COMPOSE_DIR", raising=False)
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", "/storage/storj,/storage/storj/data,/storage/other")
    resp, deploy = _worker_deploy({"image": "img", "volumes": {source: {"bind": "/d", "mode": "rw"}}})
    assert resp.status_code == 403, resp.text
    detail = resp.json()["detail"]
    assert "/storage/storj and /storage/storj/data" in detail
    deploy.assert_not_called()
    ok, _ = _worker_deploy({"image": "img", "volumes": {"/storage/other": {"bind": "/d", "mode": "rw"}}})
    assert ok.status_code == 200, ok.text


def test_proxied_the_refusal_of_a_subfolder_says_to_take_out_the_folder_it_is_in(monkeypatch):
    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    monkeypatch.delenv("CASHPILOT_COMPOSE_DIR", raising=False)
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", "/storage/storj")
    resp, _ = _worker_deploy({"image": "img", "volumes": {"/storage/storj/data": {"bind": "/d", "mode": "rw"}}})
    assert resp.status_code == 403, resp.text
    assert "take /storage/storj out" in resp.json()["detail"]


@pytest.mark.parametrize("entry", [" /storage/storj", "/storage/storj ", "storage/storj", "/storage/x/../storj"])
def test_proxied_an_entry_that_is_not_absolute_and_canonical_opens_nothing(monkeypatch, entry):
    """Taken as the proxy reads it: a padded, relative or untidy entry is not a
    path the worker can match, so it allows no bind at all."""
    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    monkeypatch.delenv("CASHPILOT_COMPOSE_DIR", raising=False)
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", entry)
    resp, deploy = _worker_deploy({"image": "img", "volumes": {"/storage/storj": {"bind": "/d", "mode": "rw"}}})
    assert resp.status_code == 403, resp.text
    deploy.assert_not_called()


def test_with_the_raw_socket_binds_keep_their_old_rules(monkeypatch):
    monkeypatch.delenv("DOCKER_HOST", raising=False)
    monkeypatch.delenv("CASHPILOT_PROXY_BIND_MOUNTS", raising=False)
    resp, _ = _worker_deploy({"image": "img", "volumes": {"/storage/storj": {"bind": "/d", "mode": "rw"}}})
    assert resp.status_code == 200, resp.text


def test_get_client_names_the_proxy_when_it_is_down(monkeypatch):
    from docker.errors import DockerException

    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    with (
        patch("app.orchestrator.docker.from_env", side_effect=DockerException("no socket")),
        pytest.raises(RuntimeError, match="cashpilot-socket-proxy"),
    ):
        orchestrator._get_client()


# ---------------------------------------------------------------------------
# The in-app update through the proxy
# ---------------------------------------------------------------------------


def _proxied_env(monkeypatch, compose_dir="/srv/cashpilot", bind_mounts=""):
    monkeypatch.setenv("DOCKER_HOST", PROXY_SOCKET)
    monkeypatch.setenv("CASHPILOT_COMPOSE_DIR", compose_dir)
    monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", bind_mounts)


#: The resolved compose file of a worker the proxy would recreate: the shipped
#: files give every CashPilot service no-new-privileges, which the proxy requires.
PROXY_OK_CFG = {"name": "cashpilot", "services": {"cashpilot-worker": {"security_opt": ["no-new-privileges:true"]}}}


def _run_update(labels=None):
    me = tuf._fake_container(labels=labels or tuf._COMPOSE_LABELS)
    client = tuf._fake_docker(me=me)
    tuf._wire_runs(client, preflight=tuf._preflight(cfg=PROXY_OK_CFG))
    with patch.object(orchestrator, "_get_client", return_value=client):
        result = orchestrator.spawn_self_update()
    return client, result


def test_proxied_the_helper_gets_the_filtered_socket_not_the_host_one(monkeypatch):
    _proxied_env(monkeypatch)
    client, _ = _run_update()
    kwargs = tuf._updater_call(client).kwargs
    assert "/var/run/docker.sock" not in kwargs["volumes"]
    assert kwargs["volumes"][orchestrator.PROXY_VOLUME] == {"bind": orchestrator.PROXY_SOCKET_DIR, "mode": "rw"}
    assert kwargs["environment"]["DOCKER_HOST"] == PROXY_SOCKET
    assert kwargs["security_opt"] == ["no-new-privileges:true"]
    preflight = client.containers.run.call_args_list[0].kwargs
    # The check resolves the file and needs no Docker at all.
    assert "DOCKER_HOST" not in preflight["environment"]
    assert orchestrator.PROXY_VOLUME not in preflight["volumes"]
    assert preflight["security_opt"] == ["no-new-privileges:true"]


def test_a_worker_on_an_older_compose_file_gives_the_helper_the_socket_volume_it_has(monkeypatch):
    _proxied_env(monkeypatch)
    me = tuf._fake_container(labels=tuf._COMPOSE_LABELS)
    me.attrs["Mounts"] = [
        {"Type": "volume", "Name": "cashpilot-worker-data", "Destination": "/data"},
        {"Type": "volume", "Name": "cashpilot-docker-api", "Destination": orchestrator.PROXY_SOCKET_DIR},
    ]
    client = tuf._fake_docker(me=me)
    tuf._wire_runs(client, preflight=tuf._preflight(cfg=PROXY_OK_CFG))
    with patch.object(orchestrator, "_get_client", return_value=client):
        orchestrator.spawn_self_update()
    volumes = tuf._updater_call(client).kwargs["volumes"]
    assert volumes["cashpilot-docker-api"] == {"bind": orchestrator.PROXY_SOCKET_DIR, "mode": "rw"}
    assert orchestrator.PROXY_VOLUME not in volumes


def test_with_the_raw_socket_the_helper_is_unchanged(monkeypatch):
    monkeypatch.delenv("DOCKER_HOST", raising=False)
    client, _ = _run_update()
    kwargs = tuf._updater_call(client).kwargs
    assert set(kwargs["volumes"]) == {"/var/run/docker.sock", "/srv/cashpilot"}
    assert "DOCKER_HOST" not in kwargs["environment"]


@pytest.mark.parametrize("compose_dir", ["", "/srv/elsewhere"])
def test_proxied_a_compose_folder_the_proxy_does_not_know_is_refused_with_the_line_to_paste(monkeypatch, compose_dir):
    _proxied_env(monkeypatch, compose_dir=compose_dir)
    me = tuf._fake_container(labels=tuf._COMPOSE_LABELS)
    client = tuf._fake_docker(me=me)
    tuf._wire_runs(client)
    with (
        patch.object(orchestrator, "_get_client", return_value=client),
        pytest.raises(orchestrator.SelfUpdateUnavailable, match="CASHPILOT_COMPOSE_DIR=/srv/cashpilot$"),
    ):
        orchestrator.spawn_self_update()
    client.containers.run.assert_not_called()


def test_proxied_under_a_deployer_container_the_refusal_does_not_pass_its_path_off_as_the_hosts(monkeypatch):
    """Compose run by a webhook or Portainer records the deployer's own path
    (/data/compose/12), which need not exist on the host. The advice must say
    so and send the operator to the deployer, not only to that path."""
    _proxied_env(monkeypatch, compose_dir="")
    labels = {**tuf._COMPOSE_LABELS, "com.docker.compose.project.working_dir": "/data/compose/12"}
    client = tuf._fake_docker(me=tuf._fake_container(labels=labels))
    tuf._wire_runs(client)
    with (
        patch.object(orchestrator, "_get_client", return_value=client),
        pytest.raises(orchestrator.SelfUpdateUnavailable) as refused,
    ):
        orchestrator.spawn_self_update()
    message = str(refused.value)
    assert "recorded as /data/compose/12" in message
    assert "not on this host" in message and "update the stack from your deployer" in message
    client.containers.run.assert_not_called()


def test_proxied_a_trailing_slash_is_the_same_folder(monkeypatch):
    _proxied_env(monkeypatch, compose_dir="/srv/cashpilot/")
    client, result = _run_update()
    assert result["working_dir"] == "/srv/cashpilot"


ENV_FILE_LABELS = {**tuf._COMPOSE_LABELS, "com.docker.compose.project.environment_file": "/etc/cashpilot/prod.env"}


def test_proxied_an_env_file_outside_the_allowed_folders_is_refused(monkeypatch):
    _proxied_env(monkeypatch)
    me = tuf._fake_container(labels=ENV_FILE_LABELS)
    client = tuf._fake_docker(me=me)
    tuf._wire_runs(client)
    with (
        patch.object(orchestrator, "_get_client", return_value=client),
        pytest.raises(orchestrator.SelfUpdateUnavailable, match="CASHPILOT_PROXY_BIND_MOUNTS"),
    ):
        orchestrator.spawn_self_update()
    client.containers.run.assert_not_called()


def test_proxied_an_env_file_in_an_allowed_folder_is_mounted(monkeypatch):
    """The listed folder itself, never the file in it: since sockguard 2.4.10
    the proxy binds a listed path only as itself."""
    _proxied_env(monkeypatch, bind_mounts="/etc/cashpilot")
    client, _ = _run_update(ENV_FILE_LABELS)
    for kwargs in (client.containers.run.call_args_list[0].kwargs, tuf._updater_call(client).kwargs):
        assert kwargs["volumes"]["/etc/cashpilot"] == {"bind": "/etc/cashpilot", "mode": "ro"}
        assert "/etc/cashpilot/prod.env" not in kwargs["volumes"]
        assert kwargs["environment"]["COMPOSE_ENV_FILES"] == "/etc/cashpilot/prod.env"


@pytest.mark.parametrize(
    "bind_mounts, mounted",
    [
        ("/etc", "/etc"),
        ("/etc/cashpilot/prod.env", "/etc/cashpilot/prod.env"),
        ("/etc,/etc/cashpilot", "/etc/cashpilot"),
    ],
)
def test_proxied_an_env_file_is_read_through_the_nearest_listed_path(monkeypatch, bind_mounts, mounted):
    _proxied_env(monkeypatch, bind_mounts=bind_mounts)
    client, _ = _run_update(ENV_FILE_LABELS)
    volumes = tuf._updater_call(client).kwargs["volumes"]
    assert volumes[mounted] == {"bind": mounted, "mode": "ro"}
    assert not {"/etc", "/etc/cashpilot", "/etc/cashpilot/prod.env"} - {mounted} & set(volumes)


def test_proxied_an_env_file_with_no_listed_path_above_it_is_refused(monkeypatch):
    """The refusal names the file's own folder as the entry to add."""
    _proxied_env(monkeypatch, bind_mounts="/srv/other")
    client = tuf._fake_docker(me=tuf._fake_container(labels=ENV_FILE_LABELS))
    tuf._wire_runs(client)
    with (
        patch.object(orchestrator, "_get_client", return_value=client),
        pytest.raises(orchestrator.SelfUpdateUnavailable, match="/etc/cashpilot"),
    ):
        orchestrator.spawn_self_update()
    client.containers.run.assert_not_called()


def test_a_proxy_refusal_of_the_helper_says_why(monkeypatch):
    _proxied_env(monkeypatch)
    me = tuf._fake_container(labels=tuf._COMPOSE_LABELS)
    client = tuf._fake_docker(me=me)
    preflight = tuf._preflight(cfg=PROXY_OK_CFG)

    def run(image, *args, **kwargs):
        if kwargs.get("name") == orchestrator.UPDATER_NAME:
            raise _api_error(403, {**SOCKGUARD_403, "reason": "container create denied: bind mount source x"})
        return preflight

    client.containers.run.side_effect = run
    with (
        patch.object(orchestrator, "_get_client", return_value=client),
        pytest.raises(orchestrator.SelfUpdateUnavailable, match="The Docker socket proxy refused this"),
    ):
        orchestrator.spawn_self_update()


def test_update_facts_say_how_the_worker_reaches_docker(monkeypatch):
    _proxied_env(monkeypatch)
    me = tuf._fake_container(labels=tuf._COMPOSE_LABELS)
    with patch.object(orchestrator, "_get_client", return_value=tuf._fake_docker(me=me)):
        assert orchestrator.self_update_info()["docker_access"] == "proxy"


def test_proxy_bind_mounts_also_open_the_worker_allowlist():
    """One setting opens a host folder for both the worker and the proxy; an entry
    the worker would never allowlist (a whole root) stays refused. Run in a fresh
    interpreter because the allowlist is read once at import."""
    import subprocess

    env = {**os.environ, "CASHPILOT_ALLOWED_VOLUME_ROOTS": "", "CASHPILOT_PROXY_BIND_MOUNTS": "/mnt/user/storj, /mnt"}
    code = "import app.worker_api as w; print(sorted(w._ALLOWED_VOLUME_ROOTS))"
    out = subprocess.run(
        [sys.executable, "-c", code], cwd=ROOT, env=env, capture_output=True, text=True, check=True
    ).stdout
    assert "'/mnt/user/storj'" in out, out
    assert "'/mnt'" not in out, out


# ---------------------------------------------------------------------------
# Refused before the running container is touched: kept mounts and runtimes
# ---------------------------------------------------------------------------

MYST_TARGET = "/var/lib/mysterium-node"


def _redeploy(monkeypatch, old_mounts, slug="mysterium", **kwargs):
    """deploy_raw over a running container of ``slug``; returns (client, old, error)."""
    old = MagicMock()
    old.labels = {"cashpilot.service": slug}
    old.attrs = {"Mounts": old_mounts}
    client = MagicMock()
    client.containers.get.return_value = old
    client.containers.run.return_value = MagicMock(id="cid")
    client.containers.create.return_value = MagicMock(id="cid")
    error = None
    # Mysterium is fence-gated: created, then started once the fence reads complete.
    with (
        patch.object(orchestrator, "_get_client", return_value=client),
        patch("app.lan_fence.fence_problem", return_value=None),
    ):
        try:
            orchestrator.deploy_raw(slug=slug, image="img", **kwargs)
        except orchestrator.ContainerRuntimeError as exc:
            error = exc
    return client, old, error


def _created(client):
    return (client.containers.create.call_args or client.containers.run.call_args).kwargs


def test_proxied_a_kept_host_folder_the_proxy_refuses_leaves_the_node_running(monkeypatch):
    _proxied_env(monkeypatch, bind_mounts="/srv/allowed")
    legacy = {"Type": "bind", "Source": "/home/me/legacy", "Destination": MYST_TARGET}
    client, old, error = _redeploy(
        monkeypatch,
        [legacy],
        volumes={"mysterium-data": {"bind": MYST_TARGET, "mode": "rw"}},
        keep_targets={MYST_TARGET},
    )
    assert error is not None and "/home/me/legacy" in str(error)
    assert "CASHPILOT_PROXY_BIND_MOUNTS" in str(error)
    old.stop.assert_not_called()
    old.remove.assert_not_called()
    client.containers.run.assert_not_called()


def test_proxied_a_kept_host_folder_under_a_listed_one_leaves_the_node_running(monkeypatch):
    """The redeploy's kept mounts follow the same exact rule as the deploy."""
    _proxied_env(monkeypatch, bind_mounts="/srv/allowed")
    kept = {"Type": "bind", "Source": "/srv/allowed/myst", "Destination": MYST_TARGET}
    client, old, error = _redeploy(
        monkeypatch,
        [kept],
        volumes={"mysterium-data": {"bind": MYST_TARGET, "mode": "rw"}},
        keep_targets={MYST_TARGET},
    )
    assert error is not None
    assert "add /srv/allowed/myst to CASHPILOT_PROXY_BIND_MOUNTS" in str(error)
    assert "take /srv/allowed out" in str(error)
    old.stop.assert_not_called()
    old.remove.assert_not_called()
    client.containers.run.assert_not_called()


def test_proxied_a_kept_host_folder_listed_exactly_redeploys(monkeypatch):
    _proxied_env(monkeypatch, bind_mounts="/srv/other,/srv/allowed/myst")
    kept = {"Type": "bind", "Source": "/srv/allowed/myst", "Destination": MYST_TARGET}
    client, old, error = _redeploy(
        monkeypatch,
        [kept],
        volumes={"mysterium-data": {"bind": MYST_TARGET, "mode": "rw"}},
        keep_targets={MYST_TARGET},
    )
    assert error is None
    old.remove.assert_called_once()
    assert _created(client)["volumes"] == [f"/srv/allowed/myst:{MYST_TARGET}:rw"]


def test_proxied_a_bind_with_a_trailing_slash_goes_to_docker_plain(monkeypatch):
    """The worker reads /srv/allowed/myst/ as the listed /srv/allowed/myst; the
    proxy compares the text it is sent, so the deploy must send it plain."""
    _proxied_env(monkeypatch, bind_mounts="/srv/allowed/myst")
    client, _, error = _redeploy(monkeypatch, [], volumes={"/srv/allowed/myst/": {"bind": MYST_TARGET, "mode": "rw"}})
    assert error is None
    assert _created(client)["volumes"] == {"/srv/allowed/myst": {"bind": MYST_TARGET, "mode": "rw"}}


def test_two_spellings_of_one_path_keep_both_mounts_each_plain():
    volumes = {
        "/a/": {"bind": "/x"},
        "/a//": {"bind": "/y", "mode": "ro"},
        "named": {"bind": "/z"},
        "/": {"bind": "/r"},
    }
    assert orchestrator._plain_bind_sources(volumes) == ["/a:/x:rw", "/a:/y:ro", "named:/z:rw", "/:/r:rw"]
    # Propagation and ro survive the switch to strings, as the SDK writes them.
    assert orchestrator._plain_bind_sources(
        {"/s": {"bind": "/x", "propagation": "rslave"}, "/s/": {"bind": "/y", "ro": True}}
    ) == ["/s:/x:rw,rslave", "/s:/y:ro"]
    assert orchestrator._plain_bind_sources({"/b//": {"bind": "/x"}}) == {"/b": {"bind": "/x"}}
    assert orchestrator._plain_bind_sources(["/c/:/x:rw", "named:/y:ro"]) == ["/c:/x:rw", "named:/y:ro"]
    assert orchestrator._plain_bind_sources(None) is None


def test_proxied_two_spellings_of_a_listed_path_reach_docker_plain(monkeypatch):
    _proxied_env(monkeypatch, bind_mounts="/srv/allowed/myst")
    client, _, error = _redeploy(
        monkeypatch,
        [],
        volumes={
            "/srv/allowed/myst/": {"bind": MYST_TARGET, "mode": "rw"},
            "/srv/allowed/myst//": {"bind": "/backup", "mode": "ro"},
        },
    )
    assert error is None
    assert _created(client)["volumes"] == [f"/srv/allowed/myst:{MYST_TARGET}:rw", "/srv/allowed/myst:/backup:ro"]


def test_with_the_raw_socket_a_kept_host_folder_is_not_the_proxys_business(monkeypatch):
    monkeypatch.delenv("DOCKER_HOST", raising=False)
    legacy = {"Type": "bind", "Source": "/home/me/legacy", "Destination": MYST_TARGET}
    _, old, error = _redeploy(
        monkeypatch,
        [legacy],
        volumes={"mysterium-data": {"bind": MYST_TARGET, "mode": "rw"}},
        keep_targets={MYST_TARGET},
    )
    assert error is None
    old.remove.assert_called_once()


@pytest.mark.parametrize("runtime", ["io.containerd.runc.v2", "nvidia", "crun", "sysbox-runc"])
def test_proxied_a_runtime_the_proxy_refuses_leaves_the_service_running(monkeypatch, runtime):
    _proxied_env(monkeypatch)
    # Not Mysterium: its catalog entry requires runc, which wins over any request.
    client, old, error = _redeploy(monkeypatch, [], slug="honeygain", runtime=runtime)
    assert error is not None and runtime in str(error)
    old.stop.assert_not_called()
    old.remove.assert_not_called()
    client.images.pull.assert_not_called()


def test_proxied_a_default_runtime_the_proxy_refuses_is_caught_too(monkeypatch):
    _proxied_env(monkeypatch)
    monkeypatch.setattr(orchestrator, "_CONTAINER_RUNTIME", "crun")
    monkeypatch.setattr(orchestrator, "available_runtimes", lambda: {"runc", "crun"})
    with pytest.raises(orchestrator.ContainerRuntimeError, match="crun"):
        orchestrator.container_runtime("honeygain", None, None)


@pytest.mark.parametrize("runtime", ["runc", "runsc", "runsc-hostnet-raw"])
def test_proxied_the_policy_runtimes_pass(monkeypatch, runtime):
    _proxied_env(monkeypatch)
    assert orchestrator.container_runtime("honeygain", None, runtime) == runtime


def test_with_the_raw_socket_any_runtime_the_daemon_has_passes(monkeypatch):
    monkeypatch.delenv("DOCKER_HOST", raising=False)
    assert orchestrator.container_runtime("honeygain", None, "nvidia") == "nvidia"


def test_the_worker_and_the_policy_share_one_runtime_list():
    policy = yaml.safe_load(spp.policy())["request_body"]["container_create"]
    from app import socket_policy

    assert policy["allowed_runtimes"] == list(socket_policy.ALLOWED_RUNTIMES)
    assert policy["allowed_capabilities"] == list(socket_policy.ALLOWED_CAPABILITIES)
    assert policy["allowed_devices"] == list(socket_policy.ALLOWED_DEVICES)


# ---------------------------------------------------------------------------
# The update: what Compose would ask the proxy for
# ---------------------------------------------------------------------------


def _update_with_config(monkeypatch, worker_cfg, bind_mounts=""):
    _proxied_env(monkeypatch, bind_mounts=bind_mounts)
    me = tuf._fake_container(labels=tuf._COMPOSE_LABELS)
    client = tuf._fake_docker(me=me)
    tuf._wire_runs(
        client, preflight=tuf._preflight(cfg={"name": "cashpilot", "services": {"cashpilot-worker": worker_cfg}})
    )
    with patch.object(orchestrator, "_get_client", return_value=client):
        try:
            orchestrator.spawn_self_update()
        except orchestrator.SelfUpdateUnavailable as exc:
            return client, str(exc)
    return client, None


@pytest.mark.parametrize(
    "worker_cfg, needle",
    [
        ({"devices": [{"source": "/dev/dri", "target": "/dev/dri", "permissions": "rwm"}]}, "/dev/dri"),
        ({"devices": ["/dev/dri:/dev/dri"]}, "/dev/dri"),
        ({"gpus": "all"}, "GPU"),
        (
            {"deploy": {"resources": {"reservations": {"devices": [{"driver": "nvidia", "capabilities": ["gpu"]}]}}}},
            "GPU",
        ),
        ({"volumes": [{"type": "bind", "source": "/mnt/user/appdata/cashpilot", "target": "/data"}]}, "/mnt/user"),
        ({"privileged": True}, "privileged"),
        ({"cap_add": ["SYS_ADMIN"]}, "SYS_ADMIN"),
        ({"runtime": "nvidia"}, "nvidia"),
        ({"pid": "host"}, "PID namespace"),
        ({"ipc": "host"}, "IPC namespace"),
        ({"security_opt": []}, "no-new-privileges"),
        ({"security_opt": ["no-new-privileges:true", "seccomp:unconfined"]}, "seccomp:unconfined"),
    ],
)
def test_proxied_an_update_compose_would_fail_halfway_is_refused_first(monkeypatch, worker_cfg, needle):
    client, error = _update_with_config(monkeypatch, worker_cfg)
    assert error is not None and needle in error and "cashpilot-worker" in error, error
    assert not tuf._updater_started(client)


def test_proxied_an_update_the_proxy_allows_starts(monkeypatch):
    cfg = {
        "volumes": [
            {"type": "volume", "source": "cashpilot_worker_data", "target": "/data"},
            {"type": "bind", "source": "/srv/data/cashpilot", "target": "/cfg"},
        ],
        "devices": ["/dev/net/tun:/dev/net/tun"],
        "cap_add": ["NET_ADMIN"],
        "security_opt": ["no-new-privileges:true"],
    }
    client, error = _update_with_config(monkeypatch, cfg, bind_mounts="/srv/data/cashpilot")
    assert error is None
    assert tuf._updater_started(client)


def test_proxied_an_update_binding_a_folder_under_a_listed_one_is_refused_first(monkeypatch):
    """sockguard 2.4.10 binds a listed path only as itself, so Compose would stop halfway."""
    cfg = {
        "volumes": [{"type": "bind", "source": "/srv/data/cashpilot", "target": "/cfg"}],
        "security_opt": ["no-new-privileges:true"],
    }
    client, error = _update_with_config(monkeypatch, cfg, bind_mounts="/srv/data")
    assert error is not None and "/srv/data/cashpilot" in error, error
    assert not tuf._updater_started(client)


# ---------------------------------------------------------------------------
# A policy older than the worker image
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("name", COMPOSE_FILES)
def test_each_compose_file_gives_the_worker_the_policy_fingerprint(name):
    from app import socket_policy

    env = _compose(name)["services"]["cashpilot-worker"]["environment"]
    assert f"CASHPILOT_PROXY_POLICY={socket_policy.digest()}" in env


def test_a_fingerprint_that_differs_says_the_policy_is_stale(monkeypatch):
    from app import socket_policy

    monkeypatch.setattr(orchestrator, "_policy_digest", None)
    _proxied_env(monkeypatch)
    monkeypatch.setenv("CASHPILOT_PROXY_POLICY", socket_policy.digest())
    assert orchestrator.proxy_policy_current() is True
    assert worker_api._docker_access_text() == "socket proxy"
    monkeypatch.setenv("CASHPILOT_PROXY_POLICY", "0123456789abcdef")
    assert orchestrator.proxy_policy_current() is False
    assert "python -m app.socket_policy" in worker_api._docker_access_text()
    monkeypatch.delenv("DOCKER_HOST")
    assert orchestrator.proxy_policy_current() is None


@pytest.mark.parametrize("name", (*COMPOSE_FILES, *spp.TWICE_INTERPOLATED))
def test_each_compose_file_recreates_the_proxy_when_the_policy_changes(name):
    """Compose does not recreate a container when only its config's content
    changes, so a new policy stayed unloaded while the worker's fingerprint
    said it was current. The proxy's own environment carries the fingerprint."""
    from app import socket_policy

    env = _compose(name)["services"]["cashpilot-socket-proxy"]["environment"]
    assert f"CASHPILOT_PROXY_POLICY={socket_policy.digest()}" in env


PROXY_HEALTHCHECK = {
    # Exec form: the image is distroless, so CMD-SHELL has no shell to run.
    "test": ["CMD", "/sockguard", "verify"],
    "interval": "60s",
    "timeout": "10s",
    "retries": 3,
    "start_period": "20s",
}


def _files_with_the_proxy() -> list[str]:
    found = []
    for path in sorted((*ROOT.glob("docker-compose*.yml"), *(ROOT / "contrib").rglob("docker-compose*.yml"))):
        services = (yaml.safe_load(path.read_text()) or {}).get("services") or {}
        if "cashpilot-socket-proxy" in services:
            found.append(str(path.relative_to(ROOT)))
    return found


def test_every_compose_file_with_the_proxy_is_checked():
    """A new file that ships the proxy cannot skip the checks below by not being listed."""
    found = _files_with_the_proxy()
    assert len(found) >= 6
    assert sorted(found) == sorted((*COMPOSE_FILES, *spp.TWICE_INTERPOLATED))


@pytest.mark.parametrize("name", (*COMPOSE_FILES, *spp.TWICE_INTERPOLATED))
def test_the_proxy_turns_unhealthy_when_it_cannot_reach_docker(name):
    """`sockguard verify` probes the upstream daemon, so a stale host socket
    (docs/faq.md, worker-lost-docker) shows as an unhealthy proxy."""
    proxy = _compose(name)["services"]["cashpilot-socket-proxy"]
    assert proxy["healthcheck"] == PROXY_HEALTHCHECK


def _stale(text: str, passes: int = 1, proxy_line: bool = True) -> str:
    """A compose file as an older release shipped it: another policy, another
    fingerprint and, before this release, no fingerprint on the proxy."""
    from app import socket_policy

    if not proxy_line:
        block = socket_policy._PROXY_FINGERPRINT.format(indent="      ").replace("=0", f"={socket_policy.digest()}")
        assert block in text
        text = text.replace(block, "", 1)
    old = socket_policy.compose_block(passes=passes).replace("allow_host_cgroupns: false", "allow_host_cgroupns: true")
    return socket_policy.render(text, old, "e9a30411b564dc75")


def _filter(text: str, monkeypatch, capsys, argv: list[str] | None = None) -> tuple[int, str, str]:
    import io

    from app import socket_policy

    monkeypatch.setattr("sys.stdin", io.StringIO(text))
    code = socket_policy.main(argv or [])
    captured = capsys.readouterr()
    return code, captured.out, captured.err


@pytest.mark.parametrize("proxy_line", (True, False), ids=("proxy-fingerprint", "worker-fingerprint-only"))
@pytest.mark.parametrize("name", (*COMPOSE_FILES, *spp.TWICE_INTERPOLATED))
def test_the_image_brings_an_old_compose_file_to_its_policy(name, proxy_line, monkeypatch, capsys):
    """`python -m app.socket_policy` reads a compose file on stdin and writes the
    one this release ships: the policy, the fingerprints and, for a file from
    before the proxy carried one, the proxy's fingerprint. Nothing else. A
    CasaOS file keeps its two interpolation passes."""
    shipped = (ROOT / name).read_text()
    old = _stale(shipped, passes=2 if name in spp.TWICE_INTERPOLATED else 1, proxy_line=proxy_line)
    assert old != shipped and "e9a30411b564dc75" in old
    # The operator's own lines outside the block survive.
    mine = ("    restart: unless-stopped\n", "    restart: unless-stopped\n    # mine\n")
    code, out, _ = _filter(old.replace(*mine, 1), monkeypatch, capsys)
    assert code == 0
    assert out == shipped.replace(*mine, 1)


def test_passes_overrides_the_guess(monkeypatch, capsys):
    """An old two-pass block with no `$` in it looks like one pass; --passes says."""
    from app import socket_policy

    shipped = (ROOT / spp.TWICE_INTERPOLATED[0]).read_text()
    start, end = shipped.find(socket_policy.BEGIN), shipped.find(socket_policy.END)
    no_dollar = shipped[:start] + shipped[start:end].replace("$", "") + shipped[end:]
    old = socket_policy.DIGEST_RE.sub(r"\g<1>e9a30411b564dc75", no_dollar)
    assert "$$$$" not in old[old.find(socket_policy.BEGIN) : old.find(socket_policy.END)]
    code, out, _ = _filter(old, monkeypatch, capsys, ["--passes", "2"])
    assert (code, out) == (0, shipped)
    code, out, err = _filter(old, monkeypatch, capsys)
    assert (code, out) == (1, "") and "--passes" in err
    code, out, err = _filter(old, monkeypatch, capsys, ["--passes", "3"])
    assert (code, out) == (2, "") and "usage" in err


def test_a_fingerprint_elsewhere_does_not_stand_in_for_the_proxys(monkeypatch, capsys):
    """Only the proxy's own environment counts: a comment (or a second worker)
    carrying the fingerprint must not stop the proxy getting its line, and
    the filter leaves that comment as it was."""
    shipped = (ROOT / "docker-compose.worker.yml").read_text()
    note = "# was CASHPILOT_PROXY_POLICY=e9a30411b564dc75\nservices:\n"
    old = _stale(shipped, proxy_line=False).replace("services:\n", note, 1)
    code, out, _ = _filter(old, monkeypatch, capsys)
    assert code == 0
    assert out == shipped.replace("services:\n", note, 1)


def test_the_whole_fingerprint_value_is_replaced(monkeypatch, capsys):
    shipped = (ROOT / "docker-compose.worker.yml").read_text()
    old = _stale(shipped).replace("CASHPILOT_PROXY_POLICY=e9a30411b564dc75", "CASHPILOT_PROXY_POLICY=abcdefXYZ")
    code, out, _ = _filter(old, monkeypatch, capsys)
    assert (code, out) == (0, shipped)


def test_a_blank_line_does_not_hide_the_proxys_fingerprint(monkeypatch, capsys):
    """An existing proxy fingerprint after a blank line is found, not duplicated."""
    from app import socket_policy

    shipped = (ROOT / "docker-compose.worker.yml").read_text()
    at = socket_policy._PROXY_ENV_ANCHOR.search(shipped).end()
    spaced = shipped[:at] + "\n" + shipped[at:]
    code, out, _ = _filter(_stale(spaced), monkeypatch, capsys)
    assert (code, out) == (0, spaced)


def test_a_commented_out_proxy_fingerprint_does_not_count(monkeypatch, capsys):
    """An operator who commented the line out still gets a real one."""
    from app import socket_policy

    old = _stale((ROOT / "docker-compose.worker.yml").read_text(), proxy_line=False)
    at = socket_policy._PROXY_ENV_ANCHOR.search(old).end()
    old = old[:at] + "      # - CASHPILOT_PROXY_POLICY=e9a30411b564dc75\n" + old[at:]
    code, out, _ = _filter(old, monkeypatch, capsys)
    assert code == 0
    env = yaml.safe_load(out)["services"]["cashpilot-socket-proxy"]["environment"]
    assert f"CASHPILOT_PROXY_POLICY={socket_policy.digest()}" in env


def test_the_image_refuses_two_proxy_environments(monkeypatch, capsys):
    """With two services setting the proxy's bind mounts it cannot tell which is
    CashPilot's, so it refuses rather than give the line to the wrong one."""
    from app import socket_policy

    old = _stale((ROOT / "docker-compose.worker.yml").read_text(), proxy_line=False)
    anchor = socket_policy._PROXY_ENV_ANCHOR.search(old)
    old = old.replace("services:\n", "services:\n  other-proxy:\n    environment:\n" + anchor.group(0), 1)
    code, out, err = _filter(old, monkeypatch, capsys)
    assert (code, out) == (1, "") and "more than one service" in err


def test_the_image_refuses_a_file_with_no_proxy_environment(monkeypatch, capsys):
    from app import socket_policy

    shipped = (ROOT / "docker-compose.worker.yml").read_text()
    old = socket_policy._PROXY_ENV_ANCHOR.sub("", _stale(shipped, proxy_line=False))
    code, out, err = _filter(old, monkeypatch, capsys)
    assert (code, out) == (1, "")
    assert "no socket proxy environment" in err


def test_the_image_refuses_a_compose_file_without_the_policy_markers(monkeypatch, capsys):
    import io

    from app import socket_policy

    monkeypatch.setattr("sys.stdin", io.StringIO("services:\n  cashpilot-worker: {}\n"))
    assert socket_policy.main([]) == 1
    captured = capsys.readouterr()
    assert captured.out == ""
    assert "take the compose file of this release" in captured.err


def test_the_stale_policy_fix_names_this_release(monkeypatch):
    monkeypatch.setattr(orchestrator, "_policy_digest", None)
    monkeypatch.setattr(orchestrator, "_compose_managed", True)
    _proxied_env(monkeypatch)
    monkeypatch.setenv("CASHPILOT_PROXY_POLICY", "0123456789abcdef")
    monkeypatch.setenv("CASHPILOT_VERSION", "2.1.9")
    fix = orchestrator.proxy_policy_fix()
    assert fix["release"] == "v2.1.9"
    assert fix["command"] == (
        "docker run --rm -i --network none drumsergio/cashpilot-worker:2.1.9 "
        "python -m app.socket_policy < docker-compose.yml > docker-compose.new.yml && "
        "docker run --rm --network none drumsergio/cashpilot-worker:2.1.9 "
        "python -m app.socket_policy --policy-file > cashpilot-socket-policy.new.yaml"
    )
    assert fix["url"] == "https://github.com/GeiserX/CashPilot/blob/v2.1.9/docker-compose.worker.yml"
    assert fix["recreate"] == "docker compose up -d --force-recreate cashpilot-socket-proxy cashpilot-worker"
    text = orchestrator.proxy_policy_fix_text(fix)
    assert fix["command"] in text and fix["url"] in text and fix["recreate"] in text
    # A compose file that reads the policy file needs that file renewed too.
    assert "cashpilot-socket-policy.yaml" in text and "cashpilot-socket-policy.new.yaml" in text
    assert "replace the entire `content:` block" in text and "file: ./cashpilot-socket-policy.yaml" in text
    # A build with no release number points at main and the latest image.
    for unreleased in ("dev", "latest", "2.2.0-mybuild", "mybuild"):
        monkeypatch.setenv("CASHPILOT_VERSION", unreleased)
        fix = orchestrator.proxy_policy_fix()
        assert "cashpilot-worker:latest " in fix["command"] and "/blob/main/" in fix["url"], unreleased


def test_no_fix_when_the_policy_is_current_or_unproxied(monkeypatch):
    from app import socket_policy

    monkeypatch.setattr(orchestrator, "_policy_digest", None)
    _proxied_env(monkeypatch)
    monkeypatch.setenv("CASHPILOT_PROXY_POLICY", socket_policy.digest())
    assert orchestrator.proxy_policy_fix() is None
    monkeypatch.setenv("CASHPILOT_PROXY_POLICY", "0123456789abcdef")
    monkeypatch.delenv("DOCKER_HOST")
    assert orchestrator.proxy_policy_fix() is None


def _stale_policy(monkeypatch, compose_managed):
    monkeypatch.setattr(orchestrator, "_policy_digest", None)
    monkeypatch.setattr(orchestrator, "_compose_managed", compose_managed)
    _proxied_env(monkeypatch)
    monkeypatch.setenv("CASHPILOT_PROXY_POLICY", "0123456789abcdef")
    monkeypatch.setenv("CASHPILOT_VERSION", "3.2.1")
    return orchestrator.proxy_policy_fix()


def test_a_compose_worker_gets_the_compose_steps(monkeypatch):
    fix = _stale_policy(monkeypatch, True)
    assert fix["kind"] == "compose"
    assert "< docker-compose.yml" in fix["command"]


def test_a_worker_without_a_compose_project_gets_the_unraid_steps(monkeypatch):
    """An Unraid worker has no compose file: compose steps would be wrong there."""
    fix = _stale_policy(monkeypatch, False)
    assert fix["kind"] == "unraid"
    assert fix["command"] == orchestrator.unraid_policy_command("3.2.1")
    assert "--pull always" in fix["command"] and "drumsergio/cashpilot-worker:3.2.1 " in fix["command"]
    live = f"{orchestrator.UNRAID_POLICY_DIR}/sockguard.yaml"
    assert ' > "$tmp" && [ -s "$tmp" ]' in fix["command"]
    assert fix["recreate"] == f"diff '{live}' '{live}.new'"
    assert fix["promote"] == (
        f"[ -f '{live}.new' ] && [ -s '{live}.new' ] && mv -f '{live}.new' '{live}' && docker restart cashpilot-socket-proxy"
    )
    assert fix["url"].endswith("/docs/app-stores.md#unraid-community-applications")
    text = orchestrator.proxy_policy_fix_text(fix)
    assert "compose" not in text and fix["command"] in text and fix["promote"] in text
    assert "If generation fails, stop." in text


def test_the_install_is_read_from_the_workers_own_compose_label(monkeypatch):
    me = MagicMock()
    monkeypatch.setattr(orchestrator, "_get_client", lambda: MagicMock())
    monkeypatch.setattr(orchestrator, "_self_container", lambda client: me)
    for labels, managed in (({"com.docker.compose.project": "cashpilot"}, True), ({}, False)):
        monkeypatch.setattr(orchestrator, "_compose_managed", None)
        me.attrs = {"Config": {"Labels": labels}}
        assert orchestrator._worker_compose_managed() is managed, labels


def test_compose_steps_when_docker_cannot_say(monkeypatch):
    """An unknown install keeps the shipped install's steps, and asks again next time."""
    monkeypatch.setattr(orchestrator, "_compose_managed", None)

    def down():
        raise RuntimeError("no docker")

    monkeypatch.setattr(orchestrator, "_get_client", down)
    assert orchestrator._worker_compose_managed() is True
    assert orchestrator._compose_managed is None


@pytest.fixture
def raw_socket(monkeypatch):
    """A real unix socket standing in for /var/run/docker.sock."""
    import shutil
    import socket
    import tempfile

    folder = tempfile.mkdtemp(prefix="cp-sock-", dir="/tmp")
    path = os.path.join(folder, "docker.sock")
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(path)
    monkeypatch.setattr(orchestrator, "RAW_SOCKET", path)
    yield path
    server.close()
    shutil.rmtree(folder, ignore_errors=True)


class TestARawSocketBesideTheProxy:
    """A worker moved to the proxy whose user can still open the raw socket is not
    protected by it. A raw socket its user cannot open is reported as "proxy", with
    a note on the status page."""

    def test_docker_access_reports_the_mix(self, monkeypatch, raw_socket):
        _proxied_env(monkeypatch)
        assert orchestrator.docker_access() == "proxy_and_socket"
        monkeypatch.delenv("DOCKER_HOST")
        assert orchestrator.docker_access() == "socket"

    def test_proxy_alone_is_proxy(self, monkeypatch, tmp_path):
        """CONTROL: no socket at the path."""
        _proxied_env(monkeypatch)
        monkeypatch.setattr(orchestrator, "RAW_SOCKET", str(tmp_path / "docker.sock"))
        assert orchestrator.docker_access() == "proxy"

    def test_the_status_page_says_to_remove_the_path(self, monkeypatch, raw_socket):
        _proxied_env(monkeypatch)
        monkeypatch.setattr(orchestrator, "proxy_policy_fix", lambda: None)
        assert worker_api._docker_access_text() == (
            f"socket proxy, but {raw_socket} is also mounted: remove that path from the worker"
        )

    def test_a_socket_the_worker_cannot_open_is_not_a_mix(self, monkeypatch, raw_socket):
        """A Home Assistant add-on always has the host's socket at this path, owned by a
        group the worker is not in: the worker cannot use it, so the proxy does protect."""
        _proxied_env(monkeypatch)
        monkeypatch.setattr(orchestrator, "proxy_policy_fix", lambda: None)
        monkeypatch.setattr(orchestrator.os, "access", lambda path, mode: False)
        assert orchestrator.raw_socket_mounted()
        assert not orchestrator.raw_socket_usable()
        assert orchestrator.docker_access() == "proxy"
        assert worker_api._docker_access_text() == (
            f"socket proxy ({raw_socket} is in this container, but the worker's user cannot open it."
            " If your install lets you, remove that path from the worker's container.)"
        )

    def test_the_note_on_a_socket_it_cannot_open_follows_a_policy_fix(self, monkeypatch, raw_socket):
        """The fix sentence starts with "its policy", which must still follow "socket proxy"."""
        _proxied_env(monkeypatch)
        fix = {"kind": "unraid", "release": "v9.9.9", "command": "c", "recreate": "r", "promote": "p", "url": "u"}
        monkeypatch.setattr(orchestrator, "proxy_policy_fix", lambda: fix)
        monkeypatch.setattr(orchestrator.os, "access", lambda path, mode: False)
        fix_text = orchestrator.proxy_policy_fix_text(fix)
        assert fix_text.startswith("its policy")
        assert worker_api._docker_access_text() == (
            f"socket proxy: {fix_text.rstrip('.')}. Also, {raw_socket} is in this container, but the worker's"
            " user cannot open it. If your install lets you, remove that path from the worker's container."
        )

    @pytest.mark.skipif(os.geteuid() == 0, reason="root opens a socket whatever its mode")
    def test_the_socket_mode_decides_without_mocks(self, monkeypatch, raw_socket):
        _proxied_env(monkeypatch)
        os.chmod(raw_socket, 0)
        try:
            assert orchestrator.docker_access() == "proxy"
        finally:
            os.chmod(raw_socket, 0o600)
        assert orchestrator.docker_access() == "proxy_and_socket"

    @pytest.mark.skipif(os.geteuid() == 0, reason="root opens a socket whatever its mode")
    def test_a_write_only_socket_still_counts(self, monkeypatch, raw_socket):
        """connect() on a Unix socket needs only write permission: a socket the worker's
        user may write but not read still gives it Docker, so the proxy protects nothing."""
        import socket

        _proxied_env(monkeypatch)
        os.chmod(raw_socket, 0o200)
        try:
            # The stand-in does not listen: "refused" means the kernel let us in,
            # where a missing permission would raise PermissionError instead.
            probe = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                with pytest.raises(ConnectionRefusedError):
                    probe.connect(raw_socket)
            finally:
                probe.close()
            assert orchestrator.docker_access() == "proxy_and_socket"
        finally:
            os.chmod(raw_socket, 0o600)

    def _entrypoint_grants(self, raw_socket, docker_host):
        """Run entrypoint.sh's socket block against ``raw_socket``; True if it granted a group."""
        import subprocess

        text = (ROOT / "entrypoint.sh").read_text(encoding="utf-8")
        block = text[text.index("SOCK=/var/run/docker.sock") : text.index("exec su-exec")]
        log = raw_socket + ".log"
        script = f'addgroup() {{ echo "$*" >> "{log}"; }}\n' + block.replace("/var/run/docker.sock", raw_socket)
        env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin")}
        if docker_host:
            env["DOCKER_HOST"] = docker_host
        subprocess.run(["sh", "-c", script], env=env, check=True)
        return os.path.exists(log)

    def test_the_entrypoint_grants_no_group_behind_the_proxy(self, raw_socket):
        assert self._entrypoint_grants(raw_socket, PROXY_SOCKET) is False

    def test_the_entrypoint_still_grants_the_group_on_the_raw_socket(self, raw_socket):
        """CONTROL: a worker on the raw socket still gets it."""
        assert self._entrypoint_grants(raw_socket, "") is True


def test_the_worker_image_can_run_the_policy_filter():
    """The filter runs from the worker image, so everything it imports is copied in."""
    dockerfile = (ROOT / "Dockerfile.worker").read_text()
    assert "COPY app/socket_policy.py ./app/" in dockerfile
    assert "COPY services/ ./services/" in dockerfile


def test_a_new_catalog_reader_changes_the_fingerprint(tmp_path):
    from app import socket_policy

    svc = tmp_path / "bandwidth" / "newnode.yml"
    svc.parent.mkdir()
    svc.write_text(yaml.safe_dump({"slug": "newnode", "collector": {"node_read": {"command": ["cat", "/x"]}}}))
    assert socket_policy.digest(tmp_path) != socket_policy.digest()


@pytest.mark.parametrize("name", COMPOSE_FILES)
def test_the_proxy_holds_a_capability_no_created_container_may_have(name):
    """A container joining the proxy's PID namespace must hold less than the
    proxy, or the kernel lets it read /proc/1/root and the host socket in it."""
    from app import socket_policy

    proxy = _compose(name)["services"]["cashpilot-socket-proxy"]
    assert proxy["cap_add"] == ["WAKE_ALARM"]
    assert "WAKE_ALARM" not in socket_policy.ALLOWED_CAPABILITIES


def test_a_bind_root_padded_with_spaces_opens_nothing(monkeypatch):
    """The proxy takes the entry as written; the worker must not be more lenient."""
    _proxied_env(monkeypatch, bind_mounts="/storage/storj, /storage/data")
    assert orchestrator._proxy_bind_roots() == ["/srv/cashpilot", "/storage/storj"]


def _asks_docker_off_the_loop(calls):
    """A stand-in for the Docker label lookup that fails when run on the event loop."""
    import asyncio

    def lookup():
        try:
            asyncio.get_running_loop()
        except RuntimeError:
            calls.append("thread")
            return False
        calls.append("event loop")
        return False

    return lookup


def test_the_status_page_asks_docker_for_its_labels_off_the_event_loop(monkeypatch):
    """The Unraid check reads the worker's own labels from Docker; a slow Docker must not stall the page."""
    calls = []
    _proxied_env(monkeypatch)
    monkeypatch.setenv("CASHPILOT_PROXY_POLICY", "0123456789abcdef")
    monkeypatch.setattr(orchestrator, "_compose_managed", None)
    monkeypatch.setattr(orchestrator, "_worker_compose_managed", _asks_docker_off_the_loop(calls))
    worker_api.app.router.lifespan_context = _noop_lifespan
    with (
        patch("app.worker_api._verify_api_key"),
        patch.object(worker_api.orchestrator, "get_status_cached", return_value=[]),
    ):
        page = TestClient(worker_api.app, raise_server_exceptions=False).get("/")
    assert page.status_code == 200
    assert calls == ["thread"]
    assert orchestrator.UNRAID_POLICY_DIR in page.text


def test_worker_startup_asks_docker_for_its_labels_off_the_event_loop(monkeypatch):
    import asyncio

    calls = []
    _proxied_env(monkeypatch)
    monkeypatch.setenv("CASHPILOT_PROXY_POLICY", "0123456789abcdef")
    monkeypatch.setattr(orchestrator, "_worker_compose_managed", _asks_docker_off_the_loop(calls))
    monkeypatch.setattr(orchestrator, "docker_available", lambda: False)
    monkeypatch.setattr(worker_api.logger, "warning", lambda *a, **k: calls.append("logged"))

    class Stop(Exception):
        pass

    async def stop(**_k):
        raise Stop

    # The fence check is the next step after the fix is logged: stop startup there.
    monkeypatch.setattr(worker_api, "_check_fence", stop)

    async def run():
        async with worker_api.lifespan(worker_api.app):
            pass

    with pytest.raises(Stop):
        asyncio.run(run())
    assert calls == ["thread", "logged"]


class TestEnvFileSource:
    """What the update helper binds to read an env file behind the proxy."""

    @pytest.fixture(autouse=True)
    def _binds(self, monkeypatch):
        monkeypatch.delenv("CASHPILOT_COMPOSE_DIR", raising=False)
        monkeypatch.setenv("CASHPILOT_PROXY_BIND_MOUNTS", "/srv/cashpilot")

    def test_the_nearest_listed_folder_above_the_file(self):
        assert orchestrator._env_file_source("/srv/cashpilot/conf/station.env") == "/srv/cashpilot"

    def test_an_unlisted_file_names_its_own_folder(self):
        assert orchestrator._env_file_source("/opt/other/station.env") == "/opt/other"

    @pytest.mark.timeout(5)
    def test_a_path_starting_with_two_slashes_ends(self):
        # dirname("//") is "//": the climb used to loop forever there, before
        # _check_proxy_binds could refuse the path.
        assert orchestrator._env_file_source("//secrets/station.env") == "//secrets"


class TestTheHelperImage:
    """The fence helper and the probes run from the worker's own image. A worker
    that cannot see its own container (the Home Assistant add-on hides it, since
    it holds the host's raw socket) names the image in CASHPILOT_HELPER_IMAGE."""

    PINNED = "drumsergio/cashpilot-worker:3.6.0@sha256:" + "a" * 64

    class _Me:
        attrs = {"Image": "sha256:" + "b" * 64}

    def test_its_own_image_wins(self, monkeypatch):
        monkeypatch.setenv("CASHPILOT_HELPER_IMAGE", self.PINNED)
        monkeypatch.setattr(orchestrator, "_self_container", lambda client: self._Me())
        assert orchestrator.helper_image(object()) == "sha256:" + "b" * 64

    def test_the_named_image_when_it_cannot_see_itself(self, monkeypatch):
        monkeypatch.setenv("CASHPILOT_HELPER_IMAGE", self.PINNED)
        monkeypatch.setattr(orchestrator, "_self_container", lambda client: None)
        assert orchestrator.helper_image(object()) == self.PINNED
        assert orchestrator.helper_image(object(), fallback=False) == self.PINNED

    def test_the_published_tag_is_the_fence_helpers_last_resort(self, monkeypatch):
        from app import version

        monkeypatch.delenv("CASHPILOT_HELPER_IMAGE", raising=False)
        monkeypatch.setattr(orchestrator, "_self_container", lambda client: None)
        assert orchestrator.helper_image(object()) == f"drumsergio/cashpilot-worker:{version.current()}"
        assert orchestrator.helper_image(object(), fallback=False) is None

    @pytest.mark.parametrize("bad", ["drumsergio/x; rm -rf /", "UPPER/case", "a/UPPER", " ", "a b", "a" * 256])
    def test_a_malformed_name_is_ignored(self, monkeypatch, bad):
        """Docker refuses an upper-case repository name, so it falls back instead."""
        monkeypatch.setenv("CASHPILOT_HELPER_IMAGE", bad)
        monkeypatch.setattr(orchestrator, "_self_container", lambda client: None)
        assert orchestrator.helper_image(object(), fallback=False) is None

    @pytest.mark.parametrize(
        "good", ["registry.example.com:5000/x:1", "drumsergio/cashpilot-worker:3.6.0@sha256:" + "0123456789abcdef" * 4]
    )
    def test_a_valid_name_is_used(self, monkeypatch, good):
        monkeypatch.setenv("CASHPILOT_HELPER_IMAGE", good)
        monkeypatch.setattr(orchestrator, "_self_container", lambda client: None)
        assert orchestrator.helper_image(object(), fallback=False) == good

    def test_a_proxy_that_hides_the_worker_gives_the_named_image(self, monkeypatch):
        """The proxy answers 403 for the worker's own container and 404 for its
        documented name. The worker then finds no container of its own."""
        client = hidden_worker_client()
        monkeypatch.setenv("CASHPILOT_HELPER_IMAGE", self.PINNED)
        assert orchestrator._self_container(client) is None
        assert orchestrator.helper_image(client, fallback=False) == self.PINNED
        monkeypatch.delenv("CASHPILOT_HELPER_IMAGE")
        assert orchestrator.helper_image(client, fallback=False) is None

    def test_the_fence_and_the_isolation_check_use_it(self, monkeypatch):
        from app import isolation_check, lan_fence

        monkeypatch.setenv("CASHPILOT_HELPER_IMAGE", self.PINNED)
        monkeypatch.setattr(orchestrator, "_self_container", lambda client: None)
        assert lan_fence._helper_image(object()) == self.PINNED
        assert isolation_check._self_image(object()) == self.PINNED
