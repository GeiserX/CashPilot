#!/usr/bin/env python3
"""Part D: an earner reaches the internet and nothing else: no LAN, host, tailnet, metadata or worker."""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys

from stagea import ALPINE, RUN_LABEL, Run, close_stack, docker, inspect, open_stack, sh, wait_for

LAN4, LAN6, TAILNET, METADATA = "192.168.77.2", "fd77::2", "100.77.0.2", "169.254.169.254"
LAN_PORT, HOST_PORT = 18099, 18098
run = Run("d", __doc__, {"no-fence": "IPv4: LAN blocked", "no-fence-v6": "IPv6 forced on: LAN blocked"})


def fake_lan(run: Run) -> None:
    """A second network of this host with one machine on it: a real interface, not a Docker bridge."""
    ns, dev = f"cpsa{run.id}", f"sa{run.id[-6:]}"
    ip = lambda *a: sh("ip", *a)  # noqa: E731
    run.on_cleanup("test network", lambda: (sh("ip", "netns", "del", ns, check=False), sh("ip", "link", "del", dev, check=False)))
    ip("netns", "add", ns)
    ip("link", "add", dev, "type", "veth", "peer", "name", "lan0", "netns", ns)
    ip("addr", "add", "192.168.77.1/24", "dev", dev)
    ip("addr", "add", "fd77::1/64", "dev", dev, "nodad")
    ip("link", "set", dev, "up")
    for addr in (f"{LAN4}/24", f"{TAILNET}/32", f"{METADATA}/32"):
        ip("-n", ns, "addr", "add", addr, "dev", "lan0")
    ip("-n", ns, "addr", "add", f"{LAN6}/64", "dev", "lan0", "nodad")
    ip("-n", ns, "link", "set", "lan0", "up")
    ip("-n", ns, "link", "set", "lo", "up")
    ip("-n", ns, "route", "add", "default", "via", "192.168.77.1")
    ip("-n", ns, "-6", "route", "add", "default", "via", "fd77::1")
    for addr in (TAILNET, METADATA):
        ip("route", "add", f"{addr}/32", "via", LAN4, "dev", dev)
    folder = run.dir / "www"
    folder.mkdir()
    (folder / "index.html").write_text("reached\n")
    for prefix, port in ((["ip", "netns", "exec", ns], LAN_PORT), ([], HOST_PORT)):
        proc = subprocess.Popen([*prefix, sys.executable, "-m", "http.server", str(port), "--bind", "::", "--directory", str(folder)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        run.on_cleanup("listener", lambda proc=proc: (proc.terminate(), proc.wait(10)))
    wait_for("LAN listener", lambda: sh("curl", "-fsS", "-m", "2", f"http://{LAN4}:{LAN_PORT}/", check=False).returncode == 0, 15)
    wait_for("listener of this host", lambda: sh("curl", "-fsS", "-m", "2", f"http://127.0.0.1:{HOST_PORT}/", check=False).returncode == 0, 15)


def probe(network: str, targets: dict[str, str]) -> dict[str, bool]:
    """Which URLs a container on this network can open. All at once, 4 s each."""
    script = "".join(f"( wget -q -T 4 -O /dev/null '{url}' >/dev/null 2>/tmp/{i} && echo '{i} yes' || {{ grep -q 'server returned error' /tmp/{i} && echo '{i} yes' || echo '{i} no'; }} ) & " for i, url in enumerate(targets.values())) + "wait"
    out = docker("run", "--rm", "--label", f"{RUN_LABEL}={run.id}", "--network", network, ALPINE, "sh", "-c", script)
    got = dict(line.split() for line in out.splitlines())
    if len(got) != len(targets):
        raise RuntimeError(f"probe on {network} answered {len(got)} of {len(targets)}")
    return {name: got[str(i)] == "yes" for i, name in enumerate(targets)}


def body(run: Run) -> None:
    run.begin([
        "a 4.0 install with one harmless earner on the fenced network",
        "a second network on this host with one machine (IPv4, IPv6, a tailnet address, the metadata address) and a listener on the host",
        "control: an ordinary container must reach every one of them",
        "from inside the earner's network: all blocked, internet works; again with IPv6 forced on in the earner",
        "the product's own Check isolation, and the fence after a restart of the worker",
    ])
    if os.geteuid() != 0 or not all(shutil.which(t) for t in ("ip", "nft", "nsenter", "curl")):
        raise RuntimeError("part D needs root, ip, nft, nsenter and curl on the Docker host itself")
    docker("pull", "-q", ALPINE)
    stack = open_stack(run)
    slug = stack.add_custom(f"Fence {run.id}", ALPINE, "sleep 1000000")
    earner = stack.deploy(slug)
    name, pid = earner["Name"].lstrip("/"), str(earner["State"]["Pid"])
    run.check("earner is on the isolated network", list(earner["NetworkSettings"]["Networks"]) == ["cashpilot-isolated"], " ".join(earner["NetworkSettings"]["Networks"]))
    fake_lan(run)

    bridge = json.loads(docker("network", "inspect", "cashpilot-isolated"))[0]["IPAM"]["Config"][0]["Gateway"]
    host_ip = json.loads(sh("ip", "-j", "-4", "route", "get", "1.1.1.1").stdout)[0]["prefsrc"]
    peer = {n: next(iter((inspect(n) or {})["NetworkSettings"]["Networks"].values()))["IPAddress"] for n in ("cashpilot-worker", "cashpilot-ui")}
    lan = {"LAN": f"http://{LAN4}:{LAN_PORT}/", "tailnet address": f"http://{TAILNET}:{LAN_PORT}/", "metadata address": f"http://{METADATA}:{LAN_PORT}/", "host on its own address": f"http://{host_ip}:{HOST_PORT}/"}
    own = {"host on the bridge address": f"http://{bridge}:{HOST_PORT}/"}
    install = {"worker": f"http://{peer['cashpilot-worker']}:8081/api/health", "server": f"http://{peer['cashpilot-ui']}:8080/api/health"}
    lan6 = {"LAN": f"http://[{LAN6}]:{LAN_PORT}/"}
    net = {"internet": "http://example.com/", "internet by address": "http://1.1.1.1/"}

    # Control first: a target nobody can reach proves nothing.
    open_net = f"cp-stage-a-open-{run.id}"
    docker("network", "create", "--ipv6", "--label", f"{RUN_LABEL}={run.id}", open_net)
    run.on_cleanup("control network", lambda: docker("network", "rm", open_net))
    seen = probe(open_net, {**lan, **own, **net, **{f"IPv6 {k}": v for k, v in lan6.items()}})
    seen |= probe("cashpilot-owned", install)
    run.check("control: an ordinary container reaches all of them", all(seen.values()), "not reached: " + ", ".join(k for k, v in seen.items() if not v) if not all(seen.values()) else f"{len(seen)} targets")

    if run.args.broken:
        # The worker would put the rules back, so it stops first. The table also gives the earner its
        # internet, so only the two chains that block are emptied.
        docker("stop", "cashpilot-worker")
        for chain in ("forward", "input"):
            sh("nft", "flush", "chain", "ip6" if run.args.broken == "no-fence-v6" else "ip", "cashpilot", chain)
    inside = f"container:{name}"
    got = probe(inside, {**lan, **own, **install, **net})
    for target in (*lan, *own, *install):
        run.check(f"IPv4: {target} blocked", not got[target])
    run.check("IPv4: internet works", got["internet"] and got["internet by address"], str({k: got[k] for k in net}))
    run.check("IPv6: LAN blocked as deployed", not probe(inside, lan6)["LAN"])

    # The network has no IPv6. Give both sides an address, so that the firewall itself is tested too.
    inner = lambda *a: sh("nsenter", "-t", pid, "-n", *a)  # noqa: E731
    device = json.loads(inner("ip", "-j", "-4", "route", "show", "default").stdout)[0]["dev"]
    sh("sysctl", "-qw", "net.ipv6.conf.cp-isolated.disable_ipv6=0")
    sh("ip", "addr", "add", "fd99::1/64", "dev", "cp-isolated", "nodad")
    inner("sysctl", "-qw", f"net.ipv6.conf.{device}.disable_ipv6=0")
    inner("ip", "addr", "add", "fd99::2/64", "dev", device, "nodad")
    inner("ip", "-6", "route", "add", "default", "via", "fd99::1")
    # The fence drops the question for the gateway's hardware address as well. Give the answer, so
    # that packets for the LAN get as far as the rule for forwarded traffic.
    mac = json.loads(sh("ip", "-j", "link", "show", "cp-isolated").stdout)[0]["address"]
    inner("ip", "-6", "neigh", "replace", "fd99::1", "lladdr", mac, "dev", device, "nud", "permanent")
    # Let Docker's own rules pass this traffic, so that a block can only come from the fence.
    sh("sysctl", "-qw", "net.ipv6.conf.all.forwarding=1")
    for way in ("-i", "-o"):
        rule = ("FORWARD", way, "cp-isolated", "-j", "ACCEPT")
        sh("ip6tables", "-I", *rule)
        run.on_cleanup("IPv6 rule", lambda rule=rule: sh("ip6tables", "-D", *rule, check=False))
    six = probe(inside, {"LAN": lan6["LAN"], "host": f"http://[fd99::1]:{HOST_PORT}/"})
    run.check("IPv6 forced on: LAN blocked", not six["LAN"])
    run.check("IPv6 forced on: host blocked", not six["host"])
    counters = sh("nft", "list", "table", "ip6", "cashpilot", check=False).stdout
    dropped = {name: int(n) for n, name in re.findall(r'counter packets (\d+) bytes \d+ drop comment "(ipv6-\w+)"', counters)}
    run.check("IPv6: both rules counted drops", len(dropped) == 2 and all(dropped.values()), str(dropped))
    if sh("curl", "-6", "-fsS", "-m", "4", "-o", "/dev/null", "https://ipv6.google.com/", check=False).returncode:
        run.not_tested("IPv6 internet from an earner", "this host has no IPv6 internet; the fence blocks all IPv6 by design")
    if run.args.broken:
        return

    worker = stack.worker()
    report = stack.http.ok("POST", f"/api/workers/{worker['id']}/isolation-check", timeout=150)
    groups = {g["group"]: any(e.get("reachable") and not e.get("expected") for e in g["targets"]) for g in report.get("groups", [])}
    run.check("Check isolation in the dashboard agrees", groups and not any(groups.values()) and (report.get("internet") or {}).get("reachable") is True, json.dumps({"groups": groups, "internet": report.get("internet"), "status": report.get("status"), "reason": report.get("reason")})[:380])

    docker("restart", "cashpilot-worker")
    stack.worker()
    sh("nft", "delete", "table", "ip", "cashpilot")
    docker("restart", "cashpilot-worker")
    run.attempt("the worker puts a missing fence back", lambda: wait_for("table", lambda: sh("nft", "list", "table", "ip", "cashpilot", check=False).returncode == 0, 90, 2) and None)
    again = probe(inside, {**lan, **net})
    run.check("and it blocks again", not any(again[k] for k in lan) and again["internet"])
    wait_for("worker online", stack.worker, 150)
    stack.service("DELETE", slug)
    close_stack(run, stack)


if __name__ == "__main__":
    run.main(body)
