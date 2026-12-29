"""A made-up internet behind a made-up proxy, for the parts that run copies through one."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time

from stagea import HERE, NEW, Run, docker, inspect, sh, shipped_compose, wait_for

#: Seconds between two checks of the worker's own address, and the worker's setting for it.
ROUND, SETTING = 10, "CASHPILOT_OWN_IP_CHECK_SECONDS"
#: Only strings the made-up pages answer. The range was given back years ago: nobody's computer has one.
EXIT, OWN, THIRD = "192.88.99.10", "192.88.99.20", "192.88.99.30"
#: Where the made-up internet lives: a range for documentation, routed to a network inside this machine.
PROXY = "203.0.113.53"
#: The tag of the images from before the change under test.
CONTROL = f"{NEW}-control"
#: Another tag for the older worker, when one is loaded by hand.
OLD_WORKER = os.environ.get("STAGE_A_OLD_WORKER", CONTROL)


class Internet:
    """The made-up internet in a network namespace of its own, one hop away: the fence rightly blocks every
    network this machine is itself connected to."""

    def __init__(self, run: Run) -> None:
        self.dir = run.dir / "internet"
        self.dir.mkdir()
        self.log = self.dir / "requests.log"
        self.log.touch()
        self.say(EXIT, OWN)
        self.asks = True
        self.certificates()
        ns, dev = f"cpsa{run.id}", f"sa{run.id[-6:]}"
        run.on_cleanup("test network", lambda: (sh("ip", "netns", "del", ns, check=False), sh("ip", "link", "del", dev, check=False)))
        for line in (
            f"netns add {ns}", f"link add {dev} type veth peer name net0 netns {ns}", f"addr add 192.168.78.1/30 dev {dev}", f"link set {dev} up",
            f"-n {ns} addr add 192.168.78.2/30 dev net0", f"-n {ns} addr add {PROXY}/32 dev net0", f"-n {ns} link set net0 up", f"-n {ns} link set lo up",
            f"-n {ns} route add default via 192.168.78.1", f"route add {PROXY}/32 via 192.168.78.2 dev {dev}",
        ):
            sh("ip", *line.split())
        proc = subprocess.Popen(["ip", "netns", "exec", ns, sys.executable, str(HERE / "standin.py"), PROXY, str(self.dir)])
        run.on_cleanup("made-up internet", lambda: (proc.terminate(), proc.wait(10)))
        wait_for("made-up internet", lambda: sh("curl", "-fsS", "-m", "2", f"http://{PROXY}:8090/", check=False).stdout == OWN, 15)

    def certificates(self) -> None:
        names = ",".join(f"DNS:{n}" for n in ("api.ipify.org", "ifconfig.me", "icanhazip.com", "ipinfo.io"))
        new = ("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2")
        at = lambda name: str(self.dir / name)  # noqa: E731
        sh(*new, "-subj", "/CN=Stage A test only", "-keyout", at("ca.key"), "-out", at("ca.crt"))
        sh(*new, "-subj", "/CN=stage-a", "-addext", f"subjectAltName={names}", "-addext", "basicConstraints=critical,CA:FALSE", "-CA", at("ca.crt"), "-CAkey", at("ca.key"), "-keyout", at("leaf.key"), "-out", at("leaf.pem"))

    def say(self, exit_address: str, own: str | None) -> None:
        new = self.dir / "state.new"
        new.write_text(json.dumps({"exit": exit_address, "own": own}))
        os.replace(new, self.dir / "state.json")

    def count(self, kind: str, since: float) -> int:
        lines = [json.loads(line) for line in self.log.read_text().splitlines()]
        return sum(line["kind"] == kind and line["at"] >= since for line in lines)

    def rounds(self, number: int, stops: bool = False) -> None:
        """Wait until the worker has asked for the own address this many times from now on. A worker from before the check
        asks once an hour, and one whose copies stop asks no more, so there only the time passes."""
        if stops or not self.asks:
            time.sleep(number * ROUND)
            return
        since = time.time()
        wait_for(f"{number} rounds of the worker", lambda: self.count("own", since) >= number, number * ROUND + 20)


def tunnel_image(net: Internet, mark: str = "test") -> str:
    """The real tunnel image plus one layer: it trusts the certificate of the made-up address pages."""
    name = f"drumsergio/cashpilot-tunnel:{NEW}-{mark}"
    (net.dir / "Dockerfile").write_text(f"FROM drumsergio/cashpilot-tunnel:{NEW}\nCOPY ca.crt /usr/local/share/ca-certificates/stage-a.crt\nRUN update-ca-certificates\nLABEL cashpilot.stage_a.mark={mark}\n")
    docker("build", "-q", "-t", name, "-t", f"127.0.0.1:5000/{name}", str(net.dir))
    docker("push", "-q", f"127.0.0.1:5000/{name}")
    return name


def compose(image: str, *old: str) -> str:
    """The shipped file, plus the settings of this test for the worker. old: worker, socket-proxy or both, taken
    from an older build instead."""
    text = shipped_compose(NEW)
    for part in old:
        text, hits = re.subn(rf"(image: drumsergio/cashpilot-{part}):\S+", rf"\g<1>:{OLD_WORKER if part == 'worker' else CONTROL}", text)
        if hits != 1:
            raise RuntimeError(f"{hits} images of {part} in the compose file")
    for key, value in ((SETTING, str(ROUND)), ("CASHPILOT_EGRESS_IP_URL", f"http://{PROXY}:8090/"), ("CASHPILOT_TUNNEL_IMAGE", image)):
        text = re.sub(rf"^ *- {key}=.*\n", "", text, flags=re.M)
        text, hits = re.subn(r"^( *)- DOCKER_HOST=.*\n", lambda m, k=key, v=value: f"{m[0]}{m[1]}- {k}={v}\n", text, flags=re.M)
        if hits != 1:
            raise RuntimeError(f"{hits} places for the worker's settings in the compose file")
    return text


def running(name: str) -> bool:
    return bool((c := inspect(name)) and c["State"]["Running"])


def tunnels() -> dict[str, bool]:
    """Every tunnel and gate of the worker, and whether it runs."""
    ids = docker("ps", "-aq", "--filter", "name=^/cashpilot-tunnel-").split()
    return {c["Name"].lstrip("/"): c["State"]["Running"] for c in json.loads(docker("inspect", *ids))} if ids else {}


def leftovers() -> None:
    """What a proxied copy adds and the common cleanup does not know: a gate's network, the second service's data."""
    for net in docker("network", "ls", "-q", "--filter", "name=^cashpilot-tunnel-gate-").split():
        docker("network", "rm", net)
    for vol in docker("volume", "ls", "-q", "--filter", "name=^bitping-data").split():
        docker("volume", "rm", vol)
