"""What can an earner reach on this host's networks? (issue #451)

The fence that keeps earners off the LAN, the host and any overlay network is a
firewall rule the operator writes by hand, and it fails silently: Tailscale puts
its own chain ahead of DOCKER-USER, a script flushes another script's rules, a
service lands on Docker's default bridge. This module tells the truth about the
result, in the same stance as ``app.lan_isolation``: it changes no firewall rule
and leaves nothing behind. It only starts two short-lived probe containers from
the worker's own image, and removes them and their volumes on every path.

1. **Control.** A probe on host networking lists targets the worker could not
   guess (default gateway, the host's addresses with ports it listens on,
   private resolvers, Tailscale's 100.100.100.100 and one tailnet peer the host
   has a connection open to, cloud metadata) and keeps only the ones that
   answer from the host. A closed port therefore never counts as "blocked",
   which is what lets this check fail.
   Each host address is tried on two paths: a port the host serves itself,
   which arrives on INPUT, and a port Docker publishes (read from the Docker
   API), which is DNAT'd to a container and crosses FORWARD. One of each is
   kept, so a published port never stands in for the host's own services.
   Addresses on real interfaces and the earner's own gateway are always
   listed; other Docker bridge gateways fill a cap, and the rest are reported.
2. **Earner side.** A second probe joins a running earner's network namespace
   (or CASHPILOT_CONTAINER_NETWORK when none runs) and tries the kept targets,
   plus one internet address as the positive check.

No kept targets, or no internet from the earner side, is "could not test",
never "isolated". Every Docker call has its own DOCKER_TIMEOUT, so a stalled
daemon fails the check instead of holding it past the UI's proxy timeout.
"""

from __future__ import annotations

import contextlib
import ipaddress
import json
import logging
import os
import re
import socket
import threading
from typing import Any
from urllib.parse import urlsplit

import docker
from docker.errors import DockerException, NotFound

from app import lan_fence, orchestrator
from app.constants import LABEL_MANAGED, LABEL_SERVICE
from app.i18n import say, t

DOCS = "https://geiserx.github.io/CashPilot/"
FIX_PAGE = DOCS + "isolation-check/#2-fix-it-by-platform"
OVERLAY_PAGE = DOCS + "isolation-check/#with-tailscale-or-another-overlay-network-on-the-host"
NODE_FIREWALL_PAGE = DOCS + "isolation-check/#mysterium"
BRIDGE_PAGE = DOCS + "home-network-security/#put-the-containers-on-their-own-bridge"
RULES_PAGE = DOCS + "home-network-security/#the-rules"
DNS_PAGE = DOCS + "home-network-security/#name-lookups-need-a-resolver-the-rules-allow"
ISOLATION_PAGE = DOCS + "isolation/#lan-isolation-by-default"

#: The report names each group in the language it is asked in, so the label
#: is a message key, read when the report is written.
GROUPS = {
    "lan": ("isolation_check.group.lan", FIX_PAGE),
    "host": ("isolation_check.group.host", FIX_PAGE),
    "overlay": ("isolation_check.group.overlay", OVERLAY_PAGE),
    "metadata": ("isolation_check.group.metadata", FIX_PAGE),
}

INTERNET = {"group": "internet", "host": "1.1.1.1", "port": 443, "label": "public address"}
TAILSCALE_DNS = "100.100.100.100"
IPV6_ULA_NET = ipaddress.ip_network("fc00::/7")
IPV6_LINK_LOCAL_NET = ipaddress.ip_network("fe80::/10")
IPV6_ULA_PROBE_HOST = "fd00::1"
IPV6_LINK_LOCAL_PROBE_HOST = "fe80::1"


def is_ipv6_ula_or_link_local(host: str) -> bool:
    """True when ``host`` is an IPv6 ULA (fc00::/7) or link-local (fe80::/10) address."""
    bare = str(host or "").split("%", 1)[0].strip()
    try:
        addr = ipaddress.ip_address(bare)
    except ValueError:
        return False
    return addr.version == 6 and (addr in IPV6_ULA_NET or addr in IPV6_LINK_LOCAL_NET)


def ipv6_ula_link_local_targets(
    *,
    ula_hosts: list[str] | None = None,
    link_local_hosts: list[str] | None = None,
    ports: tuple[int, ...] = (80, 443, 22, 53),
) -> list[dict[str, Any]]:
    """Build IPv6 ULA (fc00::/7) and link-local (fe80::/10) probe targets."""
    targets: list[dict[str, Any]] = []
    seen: set[tuple[str, int]] = set()
    for host in ula_hosts if ula_hosts is not None else [IPV6_ULA_PROBE_HOST]:
        if not is_ipv6_ula_or_link_local(host):
            continue
        for port in ports:
            if (host, port) not in seen:
                seen.add((host, port))
                targets.append({"group": "lan", "host": host, "port": port, "label": "IPv6 ULA", "ipv6": True})
    for host in link_local_hosts or []:
        if not is_ipv6_ula_or_link_local(host):
            continue
        for port in ports:
            if (host, port) not in seen:
                seen.add((host, port))
                targets.append({"group": "lan", "host": host, "port": port, "label": "IPv6 link-local", "ipv6": True})
    return targets


def probe_ipv6_reachability(
    targets: list[dict[str, Any]] | None = None,
    *,
    timeout: float = 2.0,
    connect_fn: Any = None,
) -> dict[str, Any]:
    """Probe IPv6 ULA and link-local reachability, handling IPv6-disabled hosts gracefully.

    Returns a dict with ``status`` in ``{"not_applicable", "isolated", "exposed"}``:
    - ``not_applicable`` when the host/container has IPv6 disabled (``EAFNOSUPPORT`` /
      ``ENETUNREACH`` / ``EADDRNOTAVAIL`` on every target, or ``socket.has_ipv6`` is False).
      Never false-fails an IPv4-only host.
    - ``exposed`` when any IPv6 ULA or link-local target accepts a TCP connection.
    - ``isolated`` when IPv6 is active and every probed target is blocked/unreachable.
    """
    import errno as _errno

    if not getattr(socket, "has_ipv6", False) and connect_fn is None:
        return {"status": "not_applicable", "reachable": [], "probed": 0}
    probe_list = targets if targets is not None else ipv6_ula_link_local_targets()
    if not probe_list:
        return {"status": "not_applicable", "reachable": [], "probed": 0}

    dial = connect_fn or (
        lambda host, port, dial_timeout: socket.create_connection((host, int(port)), timeout=dial_timeout)
    )
    disabled_errnos = {
        getattr(_errno, name, None) for name in ("EAFNOSUPPORT", "EPROTONOSUPPORT", "ENETUNREACH", "EADDRNOTAVAIL")
    } - {None}

    reachable: list[str] = []
    ipv6_disabled_count = 0
    for item in probe_list:
        host, port = item["host"], int(item["port"])
        try:
            conn = dial(host, port, timeout)
            if hasattr(conn, "close"):
                conn.close()
            reachable.append(_address(host, port))
        except ConnectionRefusedError:
            if item.get("refused"):
                reachable.append(_address(host, port))
        except OSError as exc:
            if exc.errno in disabled_errnos:
                ipv6_disabled_count += 1

    if reachable:
        return {"status": "exposed", "reachable": reachable, "probed": len(probe_list)}
    if ipv6_disabled_count == len(probe_list):
        return {"status": "not_applicable", "reachable": [], "probed": len(probe_list)}
    return {"status": "isolated", "reachable": [], "probed": len(probe_list)}


#: Reads a node's own nat chain from every iptables backend without creating
#: anything. The chain name and the blackhole address come from the service's
#: ``docker.node_firewall`` in the catalog. The node runs as root with
#: NET_ADMIN (in its own namespace after 2.0.6, in the host's before), so a
#: legacy lookup of a nat table that does not exist would make the kernel load
#: ``iptable_nat`` and register an empty legacy table there.
#: The legacy backend is asked only when the host already has its nat table;
#: the image's plain ``iptables`` only when it is the nf_tables one or that
#: table exists. Each call gets ``timeout 5`` when the image has it, so a hung
#: iptables cannot hold the check.
IPT_NAMES = "/proc/net/ip_tables_names"
CHAIN_READ = (
    'T=""; command -v timeout >/dev/null 2>&1 && T="timeout 5"; '
    "$T iptables-nft -t nat -S {chain} 2>/dev/null; "
    f"if grep -qx nat {IPT_NAMES} 2>/dev/null; then "
    "$T iptables-legacy -t nat -S {chain} 2>/dev/null; $T iptables -t nat -S {chain} 2>/dev/null; "
    'else case "$($T iptables -V 2>/dev/null)" in *nf_tables*) $T iptables -t nat -S {chain} 2>/dev/null;; esac; fi'
)
#: A chain name is interpolated into a shell command, so only iptables'
#: own character set is accepted from the catalog.
CHAIN_NAME = re.compile(r"[A-Za-z0-9_-]{1,28}")

#: Seconds any one Docker API call of the check may take. The worker's shared
#: client keeps the SDK's 60 s default for deploys; here a stalled daemon must
#: fail the check well inside the UI proxy's 120 s, not hold the lock for
#: minutes. The probe waits pass their own, longer timeout.
DOCKER_TIMEOUT = 10

PROBE_LABEL = "cashpilot.probe"
HOST_PROBE = "cashpilot-isolation-probe-host"
EARNER_PROBE = "cashpilot-isolation-probe-earner"
#: Seconds one probe container may run. Each connect gives up after 2 s and
#: they run in parallel, so a healthy probe finishes in a few seconds.
PROBE_TIMEOUT = 30

#: The ports a user recognises, in the order the report prefers them when it
#: picks one port to stand for an address: SSH, then the web interface.
WELL_KNOWN = (22, 80, 443)

logger = logging.getLogger(__name__)
_lock = threading.Lock()


class CheckBusy(RuntimeError):
    """Another check is running on this worker (the probe names are fixed)."""


# Runs inside the probe containers: stdlib only, no file writes, prints JSON.
# "discover" (host network) lists candidates and tries each; "test" tries the
# targets given in PROBE_TARGETS and prints one boolean per target. The parsing
# is split into functions over file text so tests can feed it fixtures.
PROBE_SCRIPT = r"""
import errno, fcntl, ipaddress, json, os, socket, struct, sys
from concurrent.futures import ThreadPoolExecutor

CGNAT = ipaddress.ip_network("100.64.0.0/10")
IPV6_ULA = ipaddress.ip_network("fc00::/7")
IPV6_LINK_LOCAL = ipaddress.ip_network("fe80::/10")
# Interfaces Docker and Mysterium create: their addresses are bridge gateways
# and tunnel ends, not where the host's own services listen for the LAN.
VIRTUAL = ("docker", "br-", "veth", "myst")
# How many host addresses to test in all. Addresses on real interfaces (the
# LAN, the tailnet) and the earner's own gateway are always tested; the other
# bridge gateways fill what is left.
MAX_OWN = 24
# Wildcard ports tried per address. Sockets bound to one interface (wsdd,
# LLMNR) read 0.0.0.0 in /proc too and answer nowhere else, so a small number
# lets them crowd out the host's real services. 24 addresses times this many
# stays a few seconds with 32 connects in parallel.
WILD_PORTS = 6
# Tried first when only a few of an address's ports are: SSH, then the web.
WELL_KNOWN = (22, 80, 443)

def rank(port):
    return (WELL_KNOWN.index(port), 0) if port in WELL_KNOWN else (len(WELL_KNOWN), port)

# Local errnos from a UDP connect() that mean the kernel has no way to send to
# the address at all (no IPv6 on the interface, no route, unknown scope). Policy
# errors (EACCES, EPERM) are excluded so they never turn a block into "not tested".
UNSENDABLE = tuple(
    getattr(errno, name)
    for name in (
        "ENETUNREACH",
        "EHOSTUNREACH",
        "EAFNOSUPPORT",
        "EPROTONOSUPPORT",
        "EADDRNOTAVAIL",
        "EINVAL",
        "ENODEV",
    )
    if hasattr(errno, name)
)

def sendable(t):
    # A UDP connect sends nothing, so it never sees a firewall's ICMP reject;
    # it fails with an UNSENDABLE errno or gaierror only when the kernel itself
    # cannot send to the address (no IPv6 on the interface, or a link-local
    # scope this namespace lacks).
    try:
        family, _k, _p, _c, addr = socket.getaddrinfo(t["host"], int(t["port"]), 0, socket.SOCK_DGRAM)[0]
        with socket.socket(family, socket.SOCK_DGRAM) as s:
            s.connect(addr)
        return True
    except socket.gaierror:
        return False
    except OSError as exc:
        return exc.errno not in UNSENDABLE

def reach(t):
    # True: it got there. False: it was sent and got nowhere. None: nothing was sent.
    # Try TCP first so a UDP-only error (EACCES/EPERM) can never hide a real TCP leak.
    try:
        with socket.create_connection((t["host"], int(t["port"])), timeout=2):
            return True
    except ConnectionRefusedError:
        # A reset came back, so the packet got there. For a fence sentinel on
        # a closed port that is the exposure; elsewhere a closed port is not.
        return bool(t.get("refused"))
    except (TimeoutError, socket.timeout):
        return False
    except OSError:
        return False if sendable(t) else None

def ip(hexval):
    if len(hexval) == 32:
        return ip6(hexval)
    return socket.inet_ntoa(struct.pack("=I", int(hexval, 16)))

def ip6(hexval):
    # /proc/net/tcp6 prints four 32-bit words in host byte order. A [::]
    # socket is dual-stack unless it set IPV6_V6ONLY, so it stands for the
    # IPv4 wildcard; the control drops it if it does not answer on IPv4. An
    # IPv4-mapped address is that IPv4 address. Anything else is IPv6 proper,
    # which this check does not test: None.
    a = ipaddress.IPv6Address(b"".join(struct.pack("=I", int(hexval[i : i + 8], 16)) for i in range(0, 32, 8)))
    if a.is_unspecified:
        return "0.0.0.0"
    return str(a.ipv4_mapped) if a.ipv4_mapped else None

def read(path):
    try:
        with open(path) as f:
            return f.read()
    except OSError:
        return ""

def tcp(text, state):
    # /proc/net/tcp and /proc/net/tcp6, header lines included: only rows in
    # the asked state count, and an IPv6-only address is skipped.
    found = []
    for line in text.splitlines():
        p = line.split()
        if len(p) > 3 and p[3] == state:
            la, lp = p[1].split(":")
            ra, rp = p[2].split(":")
            if ip(la) and ip(ra):
                found.append((ip(la), int(lp, 16), ip(ra), int(rp, 16)))
    return found

def own_addresses(ifaces, first=()):
    # (addresses to test, addresses left out). A host with many Docker bridges
    # must not push its LAN address out of the list.
    def pick(virtual):
        return sorted({a for n, a in ifaces.items() if not a.startswith("127.") and n.startswith(VIRTUAL) == virtual})
    keep = pick(False)
    keep += [a for a in first if a in ifaces.values() and a not in keep]
    rest = [a for a in pick(True) if a not in keep]
    room = max(0, MAX_OWN - len(keep))
    return keep + rest[:room], rest[room:]

def published_on(published, host, port):
    # Docker publishes a port on every address ("" or 0.0.0.0) or on one.
    return any(p == port and a in ("", "0.0.0.0", host) for a, p in published)

def ipv6_interfaces(if_inet6_text):
    # /proc/net/if_inet6: <32-hex> <ifindex> <prefix> <scope> <flags> <ifname>
    found = {}
    for line in (if_inet6_text or "").splitlines():
        p = line.split()
        if len(p) < 6 or len(p[0]) != 32:
            continue
        try:
            addr = ipaddress.IPv6Address(bytes.fromhex(p[0]))
        except ValueError:
            continue
        if addr.is_loopback or addr.is_unspecified:
            continue
        found.setdefault(p[5], []).append(str(addr))
    return found

def ipv6_candidates(if_inet6_text, resolv_text):
    # Probe IPv6 ULA (fc00::/7) and link-local (fe80::/10) targets when the host
    # has non-loopback IPv6 addresses. On IPv6-disabled hosts /proc/net/if_inet6
    # has no non-loopback entries, so this returns [] and never false-fails.
    ifaces6 = ipv6_interfaces(if_inet6_text)
    if not ifaces6:
        return []
    out, seen = [], set()
    def add6(group, host, port, label):
        if (host, port) not in seen:
            seen.add((host, port))
            out.append({"group": group, "host": host, "port": port, "label": label, "ipv6": True})
    has_ula = False
    for name, addrs in sorted(ifaces6.items()):
        if name.startswith(VIRTUAL):
            continue
        for raw in addrs:
            a = ipaddress.IPv6Address(raw)
            if a in IPV6_ULA:
                has_ula = True
                for port in (80, 443, 22):
                    add6("host", raw, port, "this host (IPv6 ULA), port %d" % port)
            elif a in IPV6_LINK_LOCAL:
                scoped = "%s%%%s" % (raw, name)
                for port in (80, 443, 22):
                    add6("host", scoped, port, "this host (IPv6 link-local), port %d" % port)
    if has_ula:
        for port in (80, 443, 22, 53):
            add6("lan", "fd00::1", port, "IPv6 ULA gateway")
    for line in (resolv_text or "").splitlines():
        p = line.split()
        if len(p) > 1 and p[0] == "nameserver":
            bare = p[1].split("%", 1)[0]
            try:
                a = ipaddress.ip_address(bare)
            except ValueError:
                continue
            if a.version == 6 and (a in IPV6_ULA or a in IPV6_LINK_LOCAL):
                kind = "IPv6 ULA DNS resolver" if a in IPV6_ULA else "IPv6 link-local DNS resolver"
                for port in (80, 443, 22, 53):
                    add6("lan", p[1], port, kind)
    return out

def candidates(ifaces, route, tcp_text, resolv, first=(), published=(), if_inet6=""):
    own, left_out = own_addresses(ifaces, first)
    mine_all = {a for a in ifaces.values() if not a.startswith("127.")}
    out, seen = [], set()
    def add(group, host, port, label, via=None):
        if (host, port) not in seen:
            seen.add((host, port))
            t = {"group": group, "host": host, "port": port, "label": label}
            if via:
                t["via"] = via
            out.append(t)
    for line in route.splitlines()[1:]:
        p = line.split()
        if len(p) > 2 and p[1] == "00000000" and p[2] != "00000000":
            # Port 53 last: a router that allows DNS from the earners (the
            # documented exception) is judged on another port too.
            for port in (80, 443, 22, 53):
                add("lan", ip(p[2]), port, "default gateway")
    # Tailscale names its interface tailscale0, or tailscale1 on Unraid's
    # plugin; any address of ours in 100.64.0.0/10 says the same.
    if any(n.startswith("tailscale") for n in ifaces) or any(ipaddress.ip_address(a) in CGNAT for a in mine_all):
        add("overlay", "100.100.100.100", 53, "Tailscale DNS")
        add("overlay", "100.100.100.100", 80, "Tailscale status page")
        # A connection this host opened, so the peer's port is a service port.
        listening = {lp for _l, lp, _r, _q in tcp(tcp_text, "0A")}
        for _l, lp, ra, rp in tcp(tcp_text, "01"):
            if lp not in listening and ipaddress.ip_address(ra) in CGNAT and ra != "100.100.100.100" and ra not in mine_all:
                add("overlay", ra, rp, "tailnet peer")
                break
    resolvers = []
    for line in resolv.splitlines():
        p = line.split()
        if len(p) > 1 and p[0] == "nameserver":
            resolvers.append(p[1])
    for r in resolvers:
        try:
            a = ipaddress.ip_address(r)
        except ValueError:
            continue
        if a.version != 4 or a.is_loopback or r in mine_all:
            continue
        if a in CGNAT:
            add("overlay", r, 53, "DNS resolver")
        elif a.is_private:
            for port in (80, 443, 22, 53):
                add("lan", r, port, "DNS resolver")
    add("metadata", "169.254.169.254", 80, "cloud metadata")
    # Two paths into the host, and a fence can close one and miss the other.
    # A port the host serves itself arrives on INPUT; a port Docker publishes
    # is DNAT'd to a container and crosses FORWARD instead. Both are tried on
    # every address, so a published port (often the only wildcard listener,
    # as docker-proxy) never stands in for the host's own services.
    listen = tcp(tcp_text, "0A")
    wild = sorted({lp for la, lp, _r, _q in listen if la == "0.0.0.0"}, key=rank)
    forwarded = sorted({p for _a, p in published})
    for a in own:
        for port in [p for p in wild if not published_on(published, a, p)][:WILD_PORTS]:
            add("host", a, port, "this host, port %d" % port, "host")
        for port in [p for p in forwarded if published_on(published, a, p)][:2]:
            add("host", a, port, "this host, port %d, forwarded to a container" % port, "forwarded")
    for la, lp, _r, _q in listen:
        if la != "0.0.0.0" and not la.startswith("127."):
            if published_on(published, la, lp):
                add("host", la, lp, "this host, port %d, forwarded to a container" % lp, "forwarded")
            else:
                add("host", la, lp, "this host, port %d" % lp, "host")
    for item in ipv6_candidates(if_inet6, resolv):
        if (item["host"], item["port"]) not in seen:
            seen.add((item["host"], item["port"]))
            out.append(item)
    return {"candidates": out, "resolvers": resolvers, "addresses_left_out": left_out}

def interfaces():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    found = {}
    for _i, name in socket.if_nameindex():
        try:
            raw = fcntl.ioctl(s.fileno(), 0x8915, struct.pack("256s", name[:15].encode()))
            found[name] = socket.inet_ntoa(raw[20:24])
        except OSError:
            pass
    return found

def run(targets):
    with ThreadPoolExecutor(32) as pool:
        return list(pool.map(reach, targets))

if __name__ == "__main__":
    if sys.argv[1] == "discover":
        first = json.loads(os.environ.get("PROBE_FIRST") or "[]")
        published = [(a, int(p)) for a, p in json.loads(os.environ.get("PROBE_PUBLISHED") or "[]")]
        found = candidates(
            interfaces(),
            read("/proc/net/route"),
            read("/proc/net/tcp") + read("/proc/net/tcp6"),
            read("/etc/resolv.conf"),
            first,
            published,
            read("/proc/net/if_inet6"),
        )
        # Targets the worker knows and the host cannot guess: the dashboard.
        found["candidates"] += json.loads(os.environ.get("PROBE_EXTRA") or "[]")
        for t, ok in zip(found["candidates"], run(found["candidates"])):
            t["ok"] = ok
        print(json.dumps(found))
    else:
        print(json.dumps({"results": run(json.loads(os.environ["PROBE_TARGETS"]))}))
"""


def _remove_probe(client: Any, name: str) -> bool:
    """Remove a probe and its volumes by name. False when it may still be there.

    Not finding it is success. Any other failure is logged and never raised:
    the check's answer stands, and the report names the leftover instead.
    """
    try:
        # v=True: the worker image declares VOLUME /data, and without it each
        # probe's anonymous volume outlives the container.
        client.containers.get(name).remove(force=True, v=True)
    except NotFound:
        pass
    except Exception as exc:  # noqa: BLE001 - logged and reported, never raised
        logger.warning("Could not remove isolation probe %s: %s", name, exc)
        return False
    return True


def run_probe(
    client: Any,
    image: str,
    name: str,
    mode: str,
    *,
    network_mode: str | None = None,
    network: str | None = None,
    targets: list[dict[str, Any]] | None = None,
    first: list[str] | None = None,
    published: list[tuple[str, int]] | None = None,
    extra: list[dict[str, Any]] | None = None,
    leftovers: list[str] | None = None,
) -> dict[str, Any]:
    """Run one probe container to completion and return what it printed.

    The container is removed on every path: success, a non-zero exit, a wait
    that times out, or Docker refusing halfway through. Removal goes by name,
    so a container created by a ``run`` that then failed to start goes too.
    A probe Docker would not remove is appended to ``leftovers``.
    """
    _remove_probe(client, name)
    try:
        container = client.containers.run(
            image=image,
            name=name,
            entrypoint=["python", "-c", PROBE_SCRIPT],
            command=[mode],
            environment={
                "PROBE_TARGETS": json.dumps(targets or []),
                "PROBE_FIRST": json.dumps(first or []),
                "PROBE_PUBLISHED": json.dumps(published or []),
                "PROBE_EXTRA": json.dumps(extra or []),
            },
            network_mode=network_mode,
            network=network,
            # The same floor as every earner, and lower: no capabilities, no
            # root, nothing writable. A TCP connect needs none of them.
            user="65534:65534",
            read_only=True,
            cap_drop=["ALL"],
            security_opt=["no-new-privileges:true"],
            privileged=False,
            pids_limit=64,
            mem_limit="64m",
            healthcheck={"test": ["NONE"]},
            labels={PROBE_LABEL: "isolation-check"},
            detach=True,
        )
        status = container.wait(timeout=PROBE_TIMEOUT)
        if (status or {}).get("StatusCode") != 0:
            raise RuntimeError(
                t("err.isolation_check.probe_exited_status", statuscode=(status or {}).get("StatusCode"))
            )
        return json.loads(container.logs(stdout=True, stderr=False))
    finally:
        if not _remove_probe(client, name) and leftovers is not None:
            leftovers.append(name)


def _network_mode(container: Any) -> str:
    return str(((container.attrs or {}).get("HostConfig") or {}).get("NetworkMode") or "bridge")


def _networks(container: Any) -> set[str]:
    return set((((container.attrs or {}).get("NetworkSettings") or {}).get("Networks") or {}).keys())


def _is_bridge(container: Any) -> bool:
    mode = _network_mode(container)
    return mode not in ("host", "none") and not mode.startswith("container:")


def _name(container: Any) -> str:
    return str(getattr(container, "name", "") or "")


#: Capabilities that reach a network namespace's firewall, routes and interfaces.
NETNS_CAPABILITIES = frozenset({"NET_ADMIN", "SYS_ADMIN"})


def host_netns_findings(containers: list[Any], mode: str | None = None) -> list[dict[str, Any]]:
    """Managed containers holding NET_ADMIN or SYS_ADMIN in the host's network namespace.

    Such a container can rewrite the host's firewall, the LAN fence included,
    add routes and addresses, and bind any port on every host address. No host
    rule holds against it, so it is an exposure on its own, whatever the probes
    find. Mysterium ran this way through 2.0.6; a redeploy moves it onto the
    fenced bridge.
    """
    held = []
    for c in containers:
        host = ((c.attrs or {}).get("HostConfig") or {}) if isinstance(getattr(c, "attrs", None), dict) else {}
        caps = {str(cap).upper().removeprefix("CAP_") for cap in host.get("CapAdd") or []}
        if host.get("Privileged"):
            caps |= NETNS_CAPABILITIES
        if _network_mode(c) == "host" and caps & NETNS_CAPABILITIES:
            held.append(f"{_name(c)} ({', '.join(sorted(caps & NETNS_CAPABILITIES))})")
    if not held:
        return []
    return [
        {
            "kind": "net_admin_in_host_netns",
            "exposure": True,
            "detail": (
                t("isolation_check.these_containers_hold_firewall_capabilities", held=", ".join(sorted(held)))
                + " "
                + say(lan_fence.move_advice(mode, "them", "them"))
            ),
            "docs": ISOLATION_PAGE,
        }
    ]


def placement_findings(earners: list[Any], network: str, mode: str | None = None) -> list[dict[str, Any]]:
    """Bridge earners that no rule on the isolated bridge can cover."""
    bridge = [c for c in earners if _is_bridge(c)]
    if not bridge:
        return []
    if not network:
        names = ", ".join(sorted(_name(c) for c in bridge))
        if mode == lan_fence.MODE_LEGACY:
            detail, docs = t("isolation_check.no_network.legacy", names=names), ISOLATION_PAGE
        elif mode == lan_fence.MODE_UNSUPPORTED:
            detail, docs = t("isolation_check.no_network.podman", names=names), ISOLATION_PAGE
        elif mode == lan_fence.MODE_OFF:
            detail, docs = t("isolation_check.no_network.off", names=names), ISOLATION_PAGE
        else:
            detail, docs = t("isolation_check.no_network.unset", names=names), BRIDGE_PAGE
        return [{"kind": "no_isolated_network", "exposure": True, "detail": detail, "docs": docs}]
    found = []
    outside = sorted(_name(c) for c in bridge if network not in _networks(c))
    if outside:
        found.append(
            {
                "kind": "not_on_isolated_network",
                "exposure": True,
                "detail": (
                    t("isolation_check.these_earners_not_rules_bridge", network=network, outside=", ".join(outside))
                ),
                "docs": BRIDGE_PAGE,
            }
        )
    # The probe samples one earner, so an earner that also sits on another
    # network would read isolated while it reaches the host through that one.
    also = sorted(
        f"{_name(c)} ({', '.join(sorted(_networks(c) - {network}))})"
        for c in bridge
        if network in _networks(c) and _networks(c) - {network}
    )
    if also:
        found.append(
            {
                "kind": "also_on_other_network",
                "exposure": True,
                "detail": (
                    t("isolation_check.these_earners_also_another_network", network=network, also=", ".join(also))
                ),
                "docs": BRIDGE_PAGE,
            }
        )
    return found


def dns_findings(earners: list[Any], network: str, resolvers: list[str], blocked: set[str]) -> list[dict[str, Any]]:
    """Earners on the isolated bridge whose first resolver the fence blocks.

    A container with no resolvers of its own uses the daemon's list, which is
    the host's. Each lookup then waits about 4 s before Docker tries the next
    one. They were deployed before CASHPILOT_CONTAINER_DNS and need a redeploy.
    """
    host_first = next((r for r in resolvers if not r.startswith("127.")), None)
    slow = []
    for c in earners:
        if not network or network not in _networks(c):
            continue
        own = ((c.attrs or {}).get("HostConfig") or {}).get("Dns") or []
        first = own[0] if own else host_first
        if first and first in blocked:
            slow.append((_name(c), first))
    if not slow:
        return []
    listed = ", ".join(f"{n} ({r})" for n, r in sorted(slow))
    return [
        {
            "kind": "dns_blocked_resolver",
            "exposure": False,
            "detail": (t("isolation_check.these_earners_ask_resolver_fence", listed=listed)),
            "docs": DNS_PAGE,
        }
    ]


def node_firewalls() -> dict[str, dict[str, Any]]:
    """Services that run their own firewall for their customers, from the catalog.

    A service opts in with ``docker.node_firewall`` (services/_schema.yml): the
    flag on its command line that carries the ranges, the nat chain the node
    writes them to, and the address it sends them to. The ranges its catalog
    command passes are what that chain must blackhole. An entry with a chain
    name or an address that does not parse is skipped, never run.
    """
    found = {}
    for svc in orchestrator.get_services() if orchestrator.get_services else []:
        docker_spec = svc.get("docker") or {}
        spec = docker_spec.get("node_firewall")
        if not isinstance(spec, dict):
            continue
        flag, chain, blackhole = (str(spec.get(k) or "") for k in ("flag", "chain", "blackhole"))
        if not flag or not CHAIN_NAME.fullmatch(chain):
            continue
        try:
            ipaddress.ip_address(blackhole)
        except ValueError:
            continue
        for word in str(docker_spec.get("command") or "").split():
            if word.startswith(flag):
                found[svc["slug"]] = {
                    "service": str(svc.get("name") or svc["slug"]),
                    "chain": chain,
                    "blackhole": blackhole,
                    "required": [n for n in word.removeprefix(flag).split(",") if n],
                }
    return found


def read_node_firewall(client: Any) -> dict[str, Any] | None:
    """What a running node blackholes for its customers, or None.

    Read from inside the node's own container with the iptables it ships, so
    the answer comes from the backend that wrote the rules. On Unraid the host's
    ``iptables -t nat -S MYST`` shows nothing because Mysterium writes through
    nf_tables, so every backend that already has a nat table is asked and the
    lines are merged (see ``CHAIN_READ``).
    """
    nodes, spec = [], {}
    for slug, declared in node_firewalls().items():
        running = client.containers.list(filters={"label": f"{LABEL_SERVICE}={slug}"})
        if running:
            nodes, spec = running, declared
            break
    if not nodes:
        return None
    node = nodes[0]
    base = {"service": spec["service"], "chain": spec["chain"], "container": _name(node)}
    try:
        code, output = node.exec_run(["sh", "-c", CHAIN_READ.format(chain=spec["chain"])])
    except Exception as exc:  # noqa: BLE001 - reported, never raised
        return dict(base, readable=False, detail=f"Could not read the {spec['chain']} chain: {exc}")
    lines = sorted({ln.strip() for ln in (output or b"").decode(errors="replace").splitlines() if ln.strip()})
    blackholed = sorted(
        {
            parts[parts.index("-d") + 1]
            for parts in (ln.split() for ln in lines)
            if "-d" in parts and any(p == spec["blackhole"] or p.startswith(spec["blackhole"] + ":") for p in parts)
        }
    )
    if not lines:
        return dict(
            base,
            readable=False,
            blackholed=[],
            missing=[],
            detail=(
                f"The node's {spec['chain']} chain is empty or missing. The node builds it when a session starts, "
                "so run the check again after it has carried a session."
            ),
        )
    missing = [net for net in spec["required"] if net not in blackholed]
    return dict(base, readable=True, blackholed=blackholed, missing=missing)


def _keep(candidates: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """The candidates that answered from the host: per address and path, one port, plus 53.

    A fence drops by destination address, so one open port per address is
    enough to test it (the best known one, see ``_rank``), except on the host itself, which has two paths: a port
    it serves (INPUT) and a port Docker publishes (DNAT, then FORWARD). One of
    each is kept, so a published port that answered first cannot push out the
    host's own services. Port 53 is kept beside them: the documented DNS
    exception and Tailscale's DNS rewrite let port 53 through on a fenced
    host, and the other port on the same address is how the report tells them
    from a missing fence.
    """
    best: dict[tuple[str, Any], dict[str, Any]] = {}
    for target_entry in candidates:
        if target_entry.get("ok") and target_entry["port"] != 53:
            key = (target_entry["host"], target_entry.get("via"))
            if key not in best or _rank(target_entry["port"]) < _rank(best[key]["port"]):
                best[key] = target_entry
    chosen = {id(target_entry) for target_entry in best.values()}
    return [
        {k: target_entry[k] for k in ("group", "host", "port", "label") if k in target_entry}
        for target_entry in candidates
        if target_entry.get("ok") and (target_entry["port"] == 53 or id(target_entry) in chosen)
    ]


def _rank(port: int) -> tuple[int, int]:
    """SSH, then the web, then the rest ascending: the port the report row names."""
    return (WELL_KNOWN.index(port), 0) if port in WELL_KNOWN else (len(WELL_KNOWN), port)


def published_ports(client: Any) -> list[tuple[str, int]]:
    """The TCP ports Docker publishes on this host, as (host address, port).

    One list call. An empty list when Docker will not say, which leaves every
    listener counted as the host's own, the behaviour before this existed.
    """
    found: set[tuple[str, int]] = set()
    with contextlib.suppress(Exception):
        for c in client.api.containers():
            for p in c.get("Ports") or []:
                addr = str(p.get("IP") or "")
                if p.get("Type") == "tcp" and p.get("PublicPort") and ":" not in addr:
                    found.add((addr, int(p["PublicPort"])))
    return sorted(found)


def _pick_earner(earners: list[Any], network: str) -> Any | None:
    # A tunnel sidecar sits on the bridge too, but its own firewall drops every
    # LAN target, so probing from it would read "isolated" whatever the
    # bridge's rules are. Only an ordinary earner says what the bridge allows.
    bridge = [c for c in earners if _is_bridge(c) and not orchestrator.is_proxied(c)]
    on_network = [c for c in bridge if network and network in _networks(c)]
    return (on_network or bridge or [None])[0]


def _gateways(client: Any, earner: Any | None, network: str) -> list[str]:
    """The bridge gateways of the side under test: the host as an earner sees it."""
    if earner is not None:
        nets = (((earner.attrs or {}).get("NetworkSettings") or {}).get("Networks") or {}).values()
        return sorted({n.get("Gateway") for n in nets if n.get("Gateway")})
    with contextlib.suppress(Exception):
        conf = ((client.networks.get(network).attrs or {}).get("IPAM") or {}).get("Config") or []
        return sorted({c.get("Gateway") for c in conf if c.get("Gateway")})
    return []


def ipv6_findings(client: Any, earners: list[Any], network: str) -> list[dict[str, Any]]:
    """The probes try IPv4 only, so an earner with IPv6 was not fully tested."""
    names = sorted(
        _name(c)
        for c in earners
        if any(
            n.get("GlobalIPv6Address")
            for n in ((((c.attrs or {}).get("NetworkSettings") or {}).get("Networks") or {}).values())
        )
    )
    enabled = False
    if network:
        with contextlib.suppress(Exception):
            enabled = bool((client.networks.get(network).attrs or {}).get("EnableIPv6"))
    if not names and not enabled:
        return []
    if not enabled:
        detail = t("isolation_check.ipv6.earners", names=", ".join(names))
    elif names:
        detail = t("isolation_check.ipv6.network_earners", network=network, names=", ".join(names))
    else:
        detail = t("isolation_check.ipv6.network", network=network)
    return [
        {
            "kind": "ipv6_not_tested",
            "exposure": False,
            "detail": detail,
            "docs": RULES_PAGE,
        }
    ]


def _self_image(client: Any) -> str | None:
    me = orchestrator._self_container(client)
    return ((me.attrs or {}).get("Image") or None) if me is not None else None


def run() -> dict[str, Any]:
    """Run the whole check. Raises CheckBusy when one is already running."""
    if not _lock.acquire(blocking=False):
        raise CheckBusy(t("err.isolation_check.isolation_check_already_running_worker"))
    try:
        client = _client()
        try:
            return _run(client)
        finally:
            with contextlib.suppress(Exception):
                client.close()
    finally:
        _lock.release()


def _client() -> Any:
    """A Docker client of the check's own, with DOCKER_TIMEOUT on every call.

    Raises RuntimeError without a daemon, as ``orchestrator._get_client`` does.
    """
    try:
        client = docker.from_env(timeout=DOCKER_TIMEOUT)
    except DockerException as exc:
        raise RuntimeError(t("err.isolation_check.docker_socket_not_available", exc=exc)) from exc
    try:
        client.ping()
    except Exception as exc:
        with contextlib.suppress(Exception):
            client.close()
        raise RuntimeError(t("err.isolation_check.docker_socket_not_available", exc=exc)) from exc
    return client


def _run(client: Any) -> dict[str, Any]:
    mode, network = lan_fence.effective_network(client)
    managed = {"label": f"{LABEL_MANAGED}=true"}
    # Placement, DNS and IPv6 read static settings, so a stopped earner counts:
    # it is exposed again the moment it starts. Only a running one can host
    # the earner-side probe.
    every = client.containers.list(all=True, filters=managed)
    running = client.containers.list(filters=managed)
    report: dict[str, Any] = {
        "status": "could_not_test",
        "tested_from": None,
        "groups": [],
        "internet": None,
        "not_answering_from_host": [],
        "addresses_left_out": [],
        "findings": (
            host_netns_findings(every, mode)
            + placement_findings(every, network, mode)
            + ipv6_findings(client, every, network)
        ),
        "mode": mode,
        "fence": None,
        "node_firewall": None,
        "leftover_probes": [],
        "reason": "",
    }

    node_fw = read_node_firewall(client)
    report["node_firewall"] = node_fw
    if node_fw and node_fw.get("missing"):
        report["findings"].append(
            {
                "kind": "node_firewall_unprotected",
                "exposure": True,
                "detail": (
                    t(
                        "isolation_check.does_not_blackhole_customers_redeploy",
                        service=node_fw["service"],
                        container=node_fw["container"],
                        missing=", ".join(node_fw["missing"]),
                    )
                ),
                "docs": NODE_FIREWALL_PAGE,
            }
        )

    report["reason"] = _probe(client, report, running, every, network, fenced=mode == lan_fence.MODE_ON)
    exposed = any(f.get("exposure") for f in report["findings"])
    if exposed:
        report["status"] = "exposed"
    elif not report["reason"]:
        report["status"] = "isolated"
    return report


def dashboard_targets(ui_url: str | None = None) -> list[dict[str, Any]]:
    """The CashPilot dashboard as a target: an earner reaching it is the clearest risk.

    Resolved by the worker, which can resolve a compose service name that the
    host network cannot. Loopback and IPv6 answers are skipped: from the host
    they would mean the host itself, which the host targets already cover.
    """
    url = ui_url if ui_url is not None else os.getenv("CASHPILOT_UI_URL", "")
    parts = urlsplit(url.strip())
    if not parts.hostname:
        return []
    try:
        port = parts.port or (443 if parts.scheme == "https" else 80)
        infos = socket.getaddrinfo(parts.hostname, port, socket.AF_INET, socket.SOCK_STREAM)
    except (OSError, ValueError):
        return []
    found = []
    for addr in sorted({info[4][0] for info in infos}):
        ip = ipaddress.ip_address(addr)
        if ip.is_loopback or ip.is_unspecified:
            continue
        group = "overlay" if ip in ipaddress.ip_network("100.64.0.0/10") else "lan"
        found.append({"group": group, "host": addr, "port": port, "label": "CashPilot dashboard", "via": "dashboard"})
    return found


#: Port 9 (discard) on an address nobody uses: only the fence's counter can
#: say the connect was dropped there.
SENTINEL_PORT = 9


def _address(host: str, port: int) -> str:
    return f"[{host}]:{port}" if ":" in host else f"{host}:{port}"


def fence_targets(gateway: str | None, fence: dict[str, Any] | None = None) -> list[dict[str, Any]]:
    """One connect per blocked range, plus the bridge gateway for the host rule.

    ``fence`` is the helper's read. Each of the owner's public IPs the helper
    means to drop (this home's own, the other boxes' exits, CASHPILOT_FENCE_EXITS)
    is a target too, whether or not its drop is in the table: without the drop,
    the router's NAT loopback or a port forward on that line would hand the
    connect to a LAN. When the table holds the
    IPv6 drops and the bridge has a link-local address, that address is one:
    an earner whose engine gave it IPv6 would reach the host there. Both count
    a reset as reaching, since the drop answers nothing.
    """
    found = [
        {
            "group": "fence",
            "host": addr,
            "port": 80 if addr == "169.254.169.254" else SENTINEL_PORT,
            "label": name,
            "range": cidr,
        }
        for name, cidr, addr in lan_fence.BLOCKED
    ]
    if gateway:
        found.append(
            {
                "group": "fence",
                "host": gateway,
                "port": SENTINEL_PORT,
                "label": lan_fence.HOST_RULE,
                "range": "this host",
            }
        )
    counters = (fence or {}).get("counters") or {}
    egress = (fence or {}).get("egress")
    # Every exit the helper meant to drop gets its own connect, whether or not
    # its rule is in the table: a missing drop then shows as that exit unproven.
    # A helper older than "exits" named one address, and only when it was there.
    exits = (fence or {}).get("exits")
    if exits is None:
        exits = [egress] if egress and lan_fence.egress_rule(egress) in counters else []
    for ip in exits:
        found.append(
            {
                "group": "fence",
                "host": ip,
                "port": SENTINEL_PORT,
                "label": lan_fence.egress_rule(ip),
                "range": "this home's public IP" if ip == egress else "another public IP of yours",
                "refused": True,
            }
        )
    link_local = (fence or {}).get("bridge_ipv6")
    if link_local and lan_fence.IPV6_HOST_RULE in counters:
        found.append(
            {
                "group": "fence",
                "host": f"{link_local}%eth0",
                "port": SENTINEL_PORT,
                "label": lan_fence.IPV6_HOST_RULE,
                "range": "this host over IPv6",
                "refused": True,
                # An earner with no IPv6 sends nothing, so a flat counter is no finding;
                # a reset or a connect is.
                "optional": True,
            }
        )
    return found


def judge_fence(
    targets: list[dict[str, Any]], before: dict[str, Any] | None, after: dict[str, Any] | None
) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    """Which ranges the earner's own packets were proven to hit a drop for.

    A rule's counter that rose between the two reads counts the connect the
    earner just made: the drop runs first in its hook and is final, so the
    packet went nowhere else. A counter that did not rise is a finding: the
    packet took another path (a DNAT before forward, or an earner off the
    bridge) and the fence did not stop it. A connect the earner could not send
    at all (an earner with no IPv6, for the IPv6 target) is untested: never
    proven, whatever the counter did.
    """
    b = (before or {}).get("counters") or {}
    a = (after or {}).get("counters") or {}
    ranges = []
    for target_entry in targets:
        name = target_entry["label"]
        ranges.append(
            {
                "rule": name,
                "range": target_entry["range"],
                "address": _address(target_entry["host"], target_entry["port"]),
                "reachable": bool(target_entry.get("reachable")),
                # A counter that rose while the earner sent nothing there was
                # someone else's packet, so it proves nothing about this connect.
                "proven": name in a
                and name in b
                and a[name] > b[name]
                and not target_entry.get("reachable")
                and not target_entry.get("untested"),
                "optional": bool(target_entry.get("optional")),
                "untested": bool(target_entry.get("untested")),
            }
        )
    fence = {
        "backend": (after or before or {}).get("backend"),
        "matches_expected": bool((after or {}).get("matches")),
        "ranges": ranges,
    }
    findings = []
    missed = [r for r in ranges if not r["proven"] and (r["reachable"] or not r["optional"])]
    # A required target the earner could not send to is no proof either way, and
    # no bypass either: it gets its own finding, so the cause it names is true.
    not_sent = [r for r in missed if r["untested"] and not r["reachable"]]
    missed = [r for r in missed if r not in not_sent]
    if not (after or {}).get("present"):
        findings.append(
            {
                "kind": "fence_missing",
                "exposure": True,
                "detail": (t("isolation_check.cashpilot_s_firewall_table_not")),
                "docs": ISOLATION_PAGE,
            }
        )
    elif not fence["matches_expected"]:
        # A missing drop (a connected public subnet, the home's public IP)
        # has no sentinel of its own, so the sentinels can all pass without it.
        findings.append(
            {
                "kind": "fence_incomplete",
                "exposure": True,
                "detail": (t("isolation_check.cashpilot_s_firewall_table_host")),
                "docs": ISOLATION_PAGE,
            }
        )
    if (after or {}).get("present") and missed:
        findings.append(
            {
                "kind": "fence_not_hit",
                "exposure": True,
                "detail": (
                    t(
                        "isolation_check.earner_s_test_connection_not",
                        ranges=", ".join(
                            t("isolation_check.missed_connected", range=r["range"], address=r["address"])
                            if r["reachable"]
                            else t("isolation_check.missed", range=r["range"], address=r["address"])
                            for r in missed
                        ),
                    )
                ),
                "docs": ISOLATION_PAGE,
            }
        )
    if (after or {}).get("present") and not_sent:
        findings.append(
            {
                "kind": "fence_not_sent",
                "exposure": True,
                "detail": t(
                    "isolation_check.fence_not_sent",
                    ranges=", ".join(
                        t("isolation_check.missed", range=r["range"], address=r["address"]) for r in not_sent
                    ),
                ),
                "docs": ISOLATION_PAGE,
            }
        )
    return fence, findings


def _probe(
    client: Any, report: dict[str, Any], running: list[Any], every: list[Any], network: str, fenced: bool = False
) -> str:
    """Fill the probe part of ``report``. Returns why it could not test, or ""."""
    image = _self_image(client)
    if not image:
        return t("isolation_check.reason.no_own_container")

    earner = _pick_earner(running, network)
    try:
        found = run_probe(
            client,
            image,
            HOST_PROBE,
            "discover",
            network_mode="host",
            first=_gateways(client, earner, network),
            published=published_ports(client),
            extra=dashboard_targets(),
            leftovers=report["leftover_probes"],
        )
    except Exception as exc:  # noqa: BLE001 - the report says what went wrong
        return t("isolation_check.reason.control_failed", error=str(exc))
    candidates = found.get("candidates") or []
    kept = _keep(candidates)
    report["not_answering_from_host"] = [
        _address(target_entry["host"], target_entry["port"])
        for target_entry in candidates
        if not target_entry.get("ok")
    ]
    report["addresses_left_out"] = list(found.get("addresses_left_out") or [])
    if not kept and not fenced:
        return (
            "Nothing answered from the host itself, so there is nothing to compare against. "
            "A blocked result here would prove nothing."
        )

    kwargs: dict[str, Any]
    if earner is not None:
        kwargs = {"network_mode": f"container:{earner.id}"}
        report["tested_from"] = {"earner": _name(earner), "network": sorted(_networks(earner))}
    elif network:
        try:
            orchestrator.container_network("bridge")
        except orchestrator.ContainerNetworkError as exc:
            return str(exc)
        kwargs = {"network": network}
        report["tested_from"] = {"earner": None, "network": [network]}
    else:
        return t("isolation_check.reason.no_earner_side")

    # With CashPilot's own fence the proof does not need anything on the LAN to
    # answer: each blocked range gets one connect to an unused address, and the
    # rule's packet counter, read before and after, shows the drop caught it.
    sentinels: list[dict[str, Any]] = []
    before = None
    if fenced:
        try:
            before = lan_fence.read_fence(client)
        except Exception as exc:  # noqa: BLE001 - the report says what went wrong
            return t("isolation_check.reason.fence_unreadable", error=str(exc))
        sentinels = fence_targets(lan_fence.gateway(client), before)

    keys = ("group", "host", "port", "label", "refused")
    targets = (
        kept + [{k: target_entry[k] for k in keys if k in target_entry} for target_entry in sentinels] + [INTERNET]
    )
    try:
        results = (
            run_probe(
                client, image, EARNER_PROBE, "test", targets=targets, leftovers=report["leftover_probes"], **kwargs
            ).get("results")
            or []
        )
    except Exception as exc:  # noqa: BLE001
        return t("isolation_check.reason.earner_probe_failed", error=str(exc))
    if len(results) != len(targets):
        return t("isolation_check.reason.earner_probe_incomplete")

    # None: the earner had no way to send to that address at all (no IPv6 on
    # its interface, say), so the row is "not tested", never "blocked".
    outcome = [
        dict(target_entry, reachable=bool(r), address=_address(target_entry["host"], target_entry["port"]))
        | ({"untested": True} if r is None else {})
        for target_entry, r in zip(targets, results, strict=True)
    ]
    internet = outcome.pop()
    report["internet"] = {"address": internet["address"], "reachable": internet["reachable"]}
    if not fenced and kept and all(target_entry.get("untested") for target_entry in outcome[: len(kept)]):
        return (
            "The earner could not send to any address that answered from the host, so there is nothing to "
            "compare against. A blocked result here would prove nothing."
        )
    if sentinels:
        hit = outcome[len(kept) :]
        outcome = outcome[: len(kept)]
        try:
            after = lan_fence.read_fence(client)
        except Exception as exc:  # noqa: BLE001
            return t("isolation_check.reason.fence_unreadable_after", error=str(exc))
        for target_entry, r in zip(sentinels, hit, strict=True):
            target_entry["reachable"] = r["reachable"]
            target_entry["untested"] = bool(r.get("untested"))
        report["fence"], found_fence = judge_fence(sentinels, before, after)
        report["findings"].extend(found_fence)
    _dns_notes(outcome)

    for group, (label_key, docs) in GROUPS.items():
        label = t(label_key)  # i18n-keys: isolation_check.group.lan, isolation_check.group.host, isolation_check.group.overlay, isolation_check.group.metadata  # fmt: skip
        rows = [
            {
                k: target_entry[k]
                for k in ("address", "label", "reachable", "expected", "note", "untested")
                if k in target_entry
            }
            for target_entry in outcome
            if target_entry["group"] == group
        ]
        if not rows:
            continue
        report["groups"].append({"group": group, "label": label, "targets": rows})
        exposed = [
            target_entry
            for target_entry in outcome
            if target_entry["group"] == group and target_entry["reachable"] and not target_entry.get("expected")
        ]
        if exposed:
            report["findings"].append(
                {
                    "kind": f"reachable_{group}",
                    "exposure": True,
                    "detail": t(
                        "isolation_check.earner_reaches",
                        label=label,
                        address=", ".join(target_entry["address"] for target_entry in exposed),
                    ),
                    "docs": docs,
                }
            )

    blocked = {
        target_entry["host"]
        for target_entry in outcome
        if target_entry["port"] == 53 and not target_entry["reachable"] and not target_entry.get("untested")
    }
    report["findings"].extend(dns_findings(every, network, found.get("resolvers") or [], blocked))

    if not internet["reachable"]:
        return (
            "The earner side cannot reach the internet either, so a blocked result proves nothing. "
            "The earner may be down, or run under gVisor, whose network namespace a probe cannot join."
        )
    return ""


def _dns_notes(outcome: list[dict[str, Any]]) -> None:
    """Tell an allowed DNS port apart from a missing fence.

    Port 53 can read reachable on a fenced host for two documented reasons:
    Tailscale's DNS rewrite (docs/isolation-check.md) sends 100.100.100.100:53
    to a public resolver before the fence sees it, and the router DNS exception
    (docs/home-network-security.md) lets a LAN resolver's port 53 through. A
    second port on the same address is not covered by either: blocked there
    means the fence works and port 53 is the exception.
    """
    for dns in outcome:
        if dns["port"] != 53 or not dns["reachable"]:
            continue
        others = [
            target_entry
            for target_entry in outcome
            if target_entry["host"] == dns["host"] and target_entry["port"] != 53 and not target_entry.get("untested")
        ]
        if dns["host"] == TAILSCALE_DNS:
            page = next((target_entry for target_entry in others if target_entry["port"] == 80), None)
            if page and not page["reachable"]:
                dns["expected"] = True
                dns["note"] = (
                    "Expected with the DNS rewrite or a DNS exception: port 80 on the same address is blocked, "
                    "so the fence works and only DNS gets through."
                )
            else:
                dns["note"] = (
                    "Can also mean the DNS rewrite is in place. Check the rewrite rule's packet counter as the "
                    "docs show."
                )
        elif dns["group"] == "lan":
            if others and not any(target_entry["reachable"] for target_entry in others):
                dns["expected"] = True
                dns["note"] = (
                    f"Expected with the DNS exception: port {others[0]['port']} on the same address is blocked, "
                    "so only DNS gets through."
                )
            elif not others:
                dns["expected"] = True
                dns["note"] = (
                    "Expected if you added the DNS exception. Nothing else on this address answered from the "
                    "host, so this line cannot tell the exception from a missing fence."
                )
