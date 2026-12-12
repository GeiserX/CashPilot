"""The Docker socket proxy's policy, built from the catalog.

The worker reaches Docker through a pinned sockguard container (see
docs/security-defaults.md). The shipped compose files read the policy from
cashpilot-socket-policy.yaml next to them (a `file:` config, which Compose
2.20 reads; the inline `content:` form needs 2.23.1). The app store files keep
it inline, between the policy markers, because a store installs the compose
file alone. scripts/socket_proxy_policy.py writes both from this module. The
worker imports the same module, so it can tell when the policy the proxy
loaded is older than the image it runs (``digest`` against the
CASHPILOT_PROXY_POLICY value the compose file gives it), and refuse a runtime
the proxy would refuse before a running container is touched.

The policy stays with the operator's compose file, never in the image: the
image is what the policy restricts, so an image update must not be able to
widen it. An operator who keeps their own compose file brings the policy up to
date with this image, without giving the image any access to either file:

    docker run --rm -i --network none drumsergio/cashpilot-worker:<version> \
        python -m app.socket_policy < docker-compose.yml > docker-compose.new.yml
    docker run --rm --network none drumsergio/cashpilot-worker:<version> \
        python -m app.socket_policy --policy-file > cashpilot-socket-policy.new.yaml

The first replaces the fingerprints (and an inline policy block), adds the
proxy's fingerprint to a file from before the proxy carried one, and changes
nothing else. The second writes the policy file. The operator reads both
diffs before using the new files.
"""

from __future__ import annotations

import functools
import hashlib
import json
import re
import sys
from pathlib import Path

import yaml

from app import gpu
from app.constants import LABEL_DEPLOYED_BY

SERVICES_DIR = Path(__file__).resolve().parent.parent / "services"

#: Exec commands the worker runs that the catalog does not declare.
FIXED_COMMANDS: list[list[str]] = [
    # The tunnel sidecar's readiness file (app/proxy_tunnel.py).
    ["cat", "/run/ready"],
]

#: What a created container may ask for. The worker's own ceilings
#: (app/worker_api.py) are at least this strict.
ALLOWED_CAPABILITIES = ("NET_ADMIN", "NET_RAW", "SETUID", "SETGID")
#: The USB serial receivers a catalog entry with docker.serial_devices may pass
#: in (onocoy): /dev/ttyUSB0-9 and /dev/ttyACM0-9, the same ceiling the worker
#: and the orchestrator allow. Each path is listed: sockguard admits a device
#: only when it equals an entry or sits under it after a "/", so /dev/ttyUSB
#: would not admit /dev/ttyUSB0.
SERIAL_DEVICES = tuple(f"/dev/tty{family}{n}" for family in ("USB", "ACM") for n in range(10))
#: /dev/net/tun for Mysterium; the render nodes and /dev/kfd for a catalog GPU
#: grant (app/gpu.py); the serial receivers above for a sensor service. Exact
#: paths otherwise: sockguard matches an entry as a prefix too, so /dev/dri
#: would also open card*, the display control nodes.
ALLOWED_DEVICES = ("/dev/net/tun", *gpu.RENDER_NODE_CEILING, gpu.KFD, *SERIAL_DEVICES)
#: The one device request a container may make: an NVIDIA GPU with the gpu
#: capability, as app/gpu.py builds it for a catalog GPU grant. No max_count:
#: in sockguard 2.4.7 a max_count of -1 admits only "all", never a count of 1.
ALLOWED_DEVICE_REQUESTS = ("{driver: nvidia, allowed_capabilities: [[gpu]]}",)
#: Docker's default runtime and the gVisor ones docs/security-defaults.md names.
ALLOWED_RUNTIMES = ("runc", "runsc", "runsc-hostnet", "runsc-hostnet-raw")

#: Owner isolation: the proxy stamps this label on everything the worker
#: creates and refuses it every container, volume and network without it, so a
#: compromised worker cannot read the UI's files, environment or data volume.
#: app/owner_migrate.py puts it on what older releases created.
OWNER_LABEL = LABEL_DEPLOYED_BY
OWNER = "worker"

#: (method, path) of every Docker API call the worker, its update helper and
#: the helper's Compose make, as the live test (scripts/socket_proxy_live_test.sh)
#: recorded them from the proxy's access log. Anything else is refused.
ALLOWED_CALLS: list[tuple[str, str]] = [
    ("GET", "/_ping"),
    ("HEAD", "/_ping"),
    ("GET", "/version"),
    ("GET", "/info"),
    ("GET", "/containers/json"),
    ("GET", "/containers/*/json"),
    ("POST", "/containers/create"),
    ("POST", "/containers/*/start"),
    ("POST", "/containers/*/stop"),
    ("POST", "/containers/*/restart"),
    ("POST", "/containers/*/pause"),
    ("POST", "/containers/*/unpause"),
    ("POST", "/containers/*/wait"),
    # Compose renames the old container while it recreates one.
    ("POST", "/containers/*/rename"),
    ("DELETE", "/containers/*"),
    ("GET", "/containers/*/logs"),
    ("GET", "/containers/*/stats"),
    ("GET", "/containers/*/archive"),
    # The tunnel sidecar's proxy settings; container_archive below limits where.
    ("PUT", "/containers/*/archive"),
    ("POST", "/containers/*/exec"),
    ("POST", "/exec/*/start"),
    ("GET", "/exec/*/json"),
    ("GET", "/images/**/json"),
    ("POST", "/images/create"),
    ("GET", "/networks"),
    ("GET", "/networks/*"),
    # The LAN fence (app/lan_fence.py) creates cashpilot-isolated, moves
    # earners onto it and recreates it after a prune. sockguard 2.4.6 cannot
    # limit these by network name, so they are allowed for any network.
    ("POST", "/networks/create"),
    ("POST", "/networks/*/connect"),
    ("POST", "/networks/*/disconnect"),
    ("DELETE", "/networks/*"),
    # Under owner isolation a volume a container names must exist and carry
    # the owner label, so the worker creates each one before the container.
    ("POST", "/volumes/create"),
    ("GET", "/volumes/*"),
    ("DELETE", "/volumes/*"),
]
DENY_REASON = "the CashPilot worker does not use this Docker API call"

TEMPLATE = """\
listen:
  socket: /run/cashpilot-docker/docker.sock
  # The worker runs as uid/gid 1000 (Dockerfile.worker). The proxy runs as
  # root with no capabilities and joins group 1000, so it can hand the socket
  # to that group without asking for the host's docker group id.
  socket_mode: "0660"
  socket_gid: 1000
upstream:
  socket: /var/run/docker.sock
  # Image pulls and container waits take minutes; the default cuts them at 60 s.
  request_timeout: "off"
log:
  level: info
  format: json
  # One line per call, refusals included: docker logs cashpilot-socket-proxy
  # shows what was refused and why. The compose file caps the log's size.
  access_log: true
health:
  enabled: false
# The worker reads its own containers' logs and files (backups, the update check).
insecure_allow_read_exfiltration: true
response:
  # A refusal carries the rule's reason, which the worker shows to you.
  deny_verbosity: verbose
  # The worker reads Env, Mounts and IPAM back (recreates, the isolation check).
  redact_container_env: false
  redact_mount_paths: false
  redact_network_topology: false
request_body:
  container_create:
    allow_privileged: false
    # The LAN fence helper and the isolation check's control probe run on the
    # host network; no earner does (the worker refuses it for every catalog
    # service, and the catalog refuses it to any service with NET_ADMIN).
    allow_host_network: true
    allow_host_pid: false
    allow_host_ipc: false
    allow_host_userns: false
    allow_host_cgroupns: false
    allowed_capabilities: [{capabilities}]
    allowed_devices: [{devices}]
    allowed_device_requests: [{device_requests}]
    allowed_runtimes: [{runtimes}]
    allow_sysctls: true               # the tunnel sidecar turns IPv6 off in its own namespace
    require_no_new_privileges: true
    deny_unconfined_seccomp: true
    deny_unconfined_apparmor: true
    deny_unconfined_system_paths: true
    # Host folders containers may bind come from CASHPILOT_COMPOSE_DIR and
    # CASHPILOT_PROXY_BIND_MOUNTS, through the proxy service's environment.
    allowed_bind_mounts: []
  container_remove:
    allow_force: true
    allow_remove_volumes: true
  container_archive:
    # The only folder the worker writes into a container: the tunnel
    # sidecar's proxy settings.
    allowed_paths: [/run/cashpilot-secret]
    allow_setid: false
    allow_device_nodes: false
    allow_escaping_links: false
  exec:
    allow_privileged: false
    allow_root_user: true
    # The worker's exec calls send no environment. This name is never sent,
    # so any Env entry (PATH, LD_PRELOAD) is refused.
    allowed_env_vars: [CASHPILOT_EXEC_SENDS_NO_ENV]
    allowed_commands:
{commands}
  image_pull:
    allow_all_registries: true        # catalog and custom services come from many registries
  network:
    # The LAN fence (app/lan_fence.py) creates its bridge with three driver
    # options (interface name, no masquerade, no inter-container traffic) and
    # moves an earner across with a forced disconnect. Custom drivers, swarm
    # scope, custom IPAM and endpoint settings stay refused.
    allow_driver_options: true
    allow_disconnect_force: true
  volume:
    # Plain local volumes only: driver options could point one at a host folder.
    allow_custom_drivers: false
    allow_driver_opts: false
# The worker sees and touches only what carries the owner label below: what
# it created through this proxy, and what app/owner_migrate.py labelled. The
# UI's container and its data volume never carry it.
ownership:
  owner: {owner}
  label_key: {owner_label}
  # Images carry no owner: one pulled for an earner is shared with the host.
  allow_unowned_images: true
  allow_cross_owner_namespace_sharing: false
rules:
{rules}
"""


def catalog_commands(services_dir: Path = SERVICES_DIR) -> list[list[str]]:
    """Every exec argv the worker can run, in a stable order without repeats."""
    # Both extensions, as app/catalog.py loads both.
    paths = sorted(
        p for p in [*services_dir.rglob("*.yml"), *services_dir.rglob("*.yaml")] if not p.name.startswith("_")
    )
    # Parsing the whole catalog takes seconds, and the policy, its fingerprint and
    # each compose block all ask for it. Keyed by every file's size and mtime, so
    # an edited, added or removed entry is read again; a copy, so a caller cannot
    # change what the next one gets.
    key = tuple((str(p), st.st_size, st.st_mtime_ns) for p in paths for st in (p.stat(),))
    return [list(argv) for argv in _catalog_commands(key)]


@functools.lru_cache(maxsize=16)
def _catalog_commands(files: tuple[tuple[str, int, int], ...]) -> tuple[tuple[str, ...], ...]:
    # Imported here: app.isolation_check imports the orchestrator, which imports this.
    from app.isolation_check import CHAIN_READ

    found: list[list[str]] = list(FIXED_COMMANDS)
    for name, _size, _mtime in files:
        svc = yaml.safe_load(Path(name).read_text()) or {}
        collector = svc.get("collector") or {}
        payout = svc.get("payout") or {}
        for reader in (collector.get("node_read"), payout.get("address_read"), svc.get("node_read")):
            if isinstance(reader, dict) and isinstance(reader.get("command"), list):
                found.append([str(a) for a in reader["command"]])
        # The worker's health probe (app/health_probe.py), run in the node.
        probe = (svc.get("docker") or {}).get("health_probe")
        if isinstance(probe, dict) and isinstance(probe.get("command"), list):
            found.append([str(a) for a in probe["command"]])
        firewall = (svc.get("docker") or {}).get("node_firewall")
        if isinstance(firewall, dict) and firewall.get("chain"):
            found.append(["sh", "-c", CHAIN_READ.format(chain=firewall["chain"])])
    unique: list[tuple[str, ...]] = []
    for argv in found:
        if tuple(argv) not in unique:
            unique.append(tuple(argv))
    return tuple(unique)


def policy(services_dir: Path = SERVICES_DIR) -> str:
    """The policy as sockguard reads it."""
    commands = "\n".join(f"      - {json.dumps(argv)}" for argv in catalog_commands(services_dir))
    rules = "\n".join(
        [f'  - {{match: {{method: {m}, path: "{p}"}}, action: allow}}' for m, p in ALLOWED_CALLS]
        + [f'  - {{match: {{method: "*", path: "/**"}}, action: deny, reason: "{DENY_REASON}"}}']
    )
    return TEMPLATE.format(
        capabilities=", ".join(ALLOWED_CAPABILITIES),
        devices=", ".join(ALLOWED_DEVICES),
        device_requests=", ".join(ALLOWED_DEVICE_REQUESTS),
        runtimes=", ".join(ALLOWED_RUNTIMES),
        commands=commands,
        owner=OWNER,
        owner_label=OWNER_LABEL,
        rules=rules,
    )


def digest(services_dir: Path = SERVICES_DIR) -> str:
    """A short fingerprint of the policy, carried next to it in each compose file."""
    return hashlib.sha256(policy(services_dir).encode()).hexdigest()[:16]


#: The file the shipped compose files read the policy from, next to them.
POLICY_FILE = "cashpilot-socket-policy.yaml"
#: A compose file's `file:` line for it, as the shipped files write it.
_POLICY_FILE_RE = re.compile(r"^ *file: *(['\"]?)(\./)?" + re.escape(POLICY_FILE) + r"\1(?:[ \t]+#.*)?[ \t]*$", re.M)


def policy_file(services_dir: Path = SERVICES_DIR) -> str:
    """The policy file as it ships next to the compose files.

    Compose copies it into the proxy as it is: a `file:` config is not
    interpolated, so `$` stays single. The header names the fingerprint the
    compose file's CASHPILOT_PROXY_POLICY lines must carry.
    """
    return (
        "# The Docker socket proxy's policy for CashPilotClub (sockguard reads it).\n"
        "# Written by scripts/socket_proxy_policy.py from the catalog; do not edit by hand.\n"
        "# Keep it next to the compose file that reads it, and take both from the same release.\n"
        f"# Fingerprint {digest(services_dir)}: the compose file's CASHPILOT_PROXY_POLICY lines say the same.\n"
        + policy(services_dir)
    )


def reads_policy_file(text: str) -> bool:
    """Whether a compose file reads the policy from POLICY_FILE instead of carrying it inline."""
    return _POLICY_FILE_RE.search(text) is not None


BEGIN = "      # BEGIN socket proxy policy: written by scripts/socket_proxy_policy.py, do not edit by hand\n"
END = "      # END socket proxy policy\n"
#: The worker's copy of the policy's fingerprint, so it can tell when its image
#: is newer than the policy the proxy loaded.
#: Only a real list entry, and its whole value: a comment or another
#: service's look-alike stays as it is.
DIGEST_RE = re.compile(r"^( *- CASHPILOT_PROXY_POLICY=)[^\s#]*", re.M)


def compose_block(services_dir: Path = SERVICES_DIR, passes: int = 1) -> str:
    """The policy as it sits in a compose file: indented, each `$` doubled once
    per interpolation pass the file goes through (`$$` for plain Compose)."""
    body = "".join(f"      {line}\n" if line else "\n" for line in policy(services_dir).splitlines())
    return BEGIN + body.replace("$", "$" * 2**passes) + END


def render(text: str, block: str, fingerprint: str) -> str:
    """A compose file with its policy block and fingerprint replaced, nothing else.

    A file that reads the policy from POLICY_FILE has no block: only its
    fingerprints change, and the policy file is written on its own."""
    start, end = text.find(BEGIN), text.find(END)
    if start < 0 and reads_policy_file(text):
        if not DIGEST_RE.search(text):
            raise SystemExit("compose file gives the worker no CASHPILOT_PROXY_POLICY")
        return DIGEST_RE.sub(lambda m: m.group(1) + fingerprint, text)
    if start < 0 or end < start:
        raise SystemExit(f"compose file has no socket proxy policy markers and does not read {POLICY_FILE}")
    if not DIGEST_RE.search(text):
        raise SystemExit("compose file gives the worker no CASHPILOT_PROXY_POLICY")
    text = text[:start] + block + text[end + len(END) :]
    return DIGEST_RE.sub(lambda m: m.group(1) + fingerprint, text)


#: Every shipped compose file since the proxy carries this line in the proxy's
#: environment; the proxy's fingerprint goes right after it.
_PROXY_ENV_ANCHOR = re.compile(r"^( *)- SOCKGUARD_REQUEST_BODY_CONTAINER_CREATE_ALLOWED_BIND_MOUNTS=.*\n", re.M)
_PROXY_FINGERPRINT = (
    "{indent}# The policy's fingerprint. Compose does not recreate a container when\n"
    "{indent}# only its config's content changes, so this line is what makes\n"
    "{indent}# `docker compose up -d` restart the proxy on a new policy.\n"
    "{indent}- CASHPILOT_PROXY_POLICY=0\n"
)


def _env_list(text: str, at: int, indent: str) -> str:
    """The environment list around offset ``at``: the run of lines at
    ``indent`` that are list entries or comments, blank lines inside it included."""
    lines = text.splitlines(keepends=True)
    offsets, pos = [], 0
    for line in lines:
        offsets.append(pos)
        pos += len(line)
    here = max(i for i, o in enumerate(offsets) if o <= at)

    def part_of(line: str) -> bool:
        return line.startswith(indent) and line[len(indent) :].startswith(("- ", "#"))

    def edge(i: int, step: int) -> int:
        j = i + step
        while 0 <= j < len(lines) and (part_of(lines[j]) or not lines[j].strip()):
            if part_of(lines[j]):
                i = j
            j += step
        return i

    return "".join(lines[edge(here, -1) : edge(here, 1) + 1])


def update(text: str, passes: int | None = None) -> str:
    """An operator's compose file brought to this image's policy.

    Besides the block and the fingerprints, a file from before the proxy
    carried its own fingerprint gets that line, or every later policy change
    would leave the proxy on the old one. A file whose block went through two
    interpolation passes (CasaOS writes `$$$$`) keeps two. A block with no `$`
    in it says nothing, so then ``passes`` must say.
    """
    if passes is None and reads_policy_file(text) and text.find(BEGIN) < 0:
        passes = 1  # no block to escape
    if passes is None:
        start, end = text.find(BEGIN), text.find(END)
        block = text[start:end] if start >= 0 else ""
        if "$$$$" in block:
            passes = 2
        elif "$$" in block or start < 0:
            passes = 1
        else:
            raise SystemExit(
                "the policy block has no $ to tell how often the file is interpolated: "
                "run again with --passes 1 (Compose) or --passes 2 (a CasaOS store template)"
            )
    anchors = list(_PROXY_ENV_ANCHOR.finditer(text))
    if not anchors:
        raise SystemExit("compose file has no socket proxy environment to give the policy's fingerprint")
    if len(anchors) > 1:
        raise SystemExit(
            "more than one service sets the proxy's bind mounts, so the filter cannot tell which is "
            "cashpilot-socket-proxy; add its CASHPILOT_PROXY_POLICY line by hand"
        )
    anchor = anchors[0]
    if not DIGEST_RE.search(_env_list(text, anchor.start(), anchor.group(1))):
        line = _PROXY_FINGERPRINT.format(indent=anchor.group(1))
        text = text[: anchor.end()] + line + text[anchor.end() :]
    return render(text, compose_block(passes=passes), digest())


def main(argv: list[str] | None = None) -> int:
    """Read a compose file on stdin, write it with this image's policy on stdout.

    ``--passes N`` sets how many times the file is interpolated before the
    proxy reads it (1 for Compose, 2 for a CasaOS store template).
    ``--policy-file`` reads nothing and writes this image's POLICY_FILE."""
    args = sys.argv[1:] if argv is None else argv
    passes = None
    if args == ["--policy-file"]:
        sys.stdout.write(policy_file())
        return 0
    if args:
        if len(args) != 2 or args[0] != "--passes" or args[1] not in ("1", "2"):
            print(
                "usage: python -m app.socket_policy [--passes 1|2] < compose.yml\n"
                f"       python -m app.socket_policy --policy-file > {POLICY_FILE}",
                file=sys.stderr,
            )
            return 2
        passes = int(args[1])
    try:
        sys.stdout.write(update(sys.stdin.read(), passes))
    except SystemExit as exc:
        print(f"{exc}; take the compose file of this release instead", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
