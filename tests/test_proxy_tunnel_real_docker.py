"""On a real Docker daemon: no earner starts into a tunnel run that has not proved its exit (docs/proxies.md).

Opt-in, because it needs a daemon and pulls alpine's nftables package:
``CASHPILOT_REAL_DOCKER=1 uv run pytest tests/test_proxy_tunnel_real_docker.py``. Everything it makes is
named ``cpgrd-<random>-*`` or carries the label ``cpgrd.lab=cpgrd-<random>`` (the worker's own tunnels, whose
names it chooses), and only that is removed at the end, the images too. Its proxy id is random as well, and it
refuses to run on a daemon where a container already uses that id, so it never touches another copy.

The tunnel here is a stand-in that keeps what matters of cp-tunnel: Docker gives its namespace an interface and a
default route before its first command, so it is open for OPEN_SECONDS (the moment before cp-tunnel's drop-all
table, widened from milliseconds so the test can hit it); then a table that lets nothing out but loopback is
loaded (the kill switch, with no proxy to reach), and only then /run/ready is written. The earner sends a UDP
datagram to a sink on the bridge every 20 ms. Any datagram the sink gets left a namespace with no firewall in it:
a leak. The worker's own code starts the earner (proxy_tunnel._start_in_ready_run) and the tunnel
(proxy_tunnel._start_down_tunnel), under the proxy's lock.

The last test runs the worker's own replacement of a tunnel an older worker made with Docker's unless-stopped
policy (proxy_tunnel._replace_restarting), on the same stand-in made into a tunnel image.
"""

from __future__ import annotations

import contextlib
import io
import os
import random
import tarfile
import threading
import time
import uuid

import pytest

docker = pytest.importorskip("docker")

pytestmark = pytest.mark.skipif(
    os.environ.get("CASHPILOT_REAL_DOCKER") != "1", reason="needs a real Docker daemon: set CASHPILOT_REAL_DOCKER=1"
)

from docker.errors import APIError, BuildError  # noqa: E402

from app import orchestrator, proxy_tunnel  # noqa: E402
from app.constants import LABEL_MANAGED, LABEL_PROXY, LABEL_SERVICE  # noqa: E402
from tests.docker_pulls import pull_pinned, with_retries  # noqa: E402

PREFIX = f"cpgrd-{uuid.uuid4().hex[:8]}"
IMAGE = f"{PREFIX}-nft:1"
#: The stand-in as a tunnel image, so the worker's own sidecar_kwargs and start_sidecar can run it.
TUNNEL_IMAGE = f"{PREFIX}-tun:1"
ALPINE = "alpine:3.22@sha256:2e0b81d60597f449baa56dc25d355367869d2dca4cd57e866f1e2b52af3eb55f"
SOCAT = "alpine/socat:1.8.0.3@sha256:beb4a68d9e4fe6b0f21ea774a0fde6c31f580dde6368939ed70100c5385b015e"
#: The nftables build in Alpine 3.22. Alpine keeps only the newest build of a branch, so when apk says it
#: cannot find this one, set the version its v3.22 main index lists now.
NFTABLES = "nftables=1.1.3-r0"
#: Every container and network the lab makes carries this label with PREFIX: the cleanup removes those only.
LAB_LABEL = "cpgrd.lab"
LAB = {LAB_LABEL: PREFIX}
PROXY_ID = random.randint(10**8, 10**9)
OPEN_SECONDS = 0.5

TUNNEL_SH = f"""
rm -f /run/ready /run/die
sleep {OPEN_SECONDS}
nft -f - <<'EOF'
table inet cpgrd {{
    chain out {{ type filter hook output priority 0; policy drop; oifname "lo" accept; }}
}}
EOF
echo '{{"ip":"203.0.113.50","country":"ZZ"}}' > /run/ready
while [ ! -f /run/die ]; do sleep 0.05; done
exit 1
"""
EARNER_SH = """
trap 'exit 0' TERM
while :; do
    echo "leak-$ARM" | nc -u -w 1 "$SINK" 9999 2>/dev/null &
    sleep 0.02
done
"""


class Lab:
    def __init__(self, client, network, sink, sink_ip):
        self.client, self.network, self.sink, self.sink_ip = client, network, sink, sink_ip

    def leaks(self, arm: str) -> int:
        return self.sink.logs().count(f"leak-{arm}".encode())

    def tunnel(self, arm: str, policy: str):
        return self.client.containers.run(
            IMAGE,
            ["sh", "-c", TUNNEL_SH],
            name=f"{PREFIX}-{arm}-tunnel",
            network=self.network.name,
            cap_add=["NET_ADMIN"],
            tmpfs={"/run": "size=1m"},
            restart_policy={"Name": policy},
            labels=LAB,
            detach=True,
        )

    def earner(self, arm: str, network_mode: str):
        return self.client.containers.create(
            IMAGE,
            ["sh", "-c", EARNER_SH],
            name=f"{PREFIX}-{arm}-earner",
            network_mode=network_mode,
            environment={"SINK": self.sink_ip, "ARM": arm},
            restart_policy={"Name": "no"},
            labels=LAB,
        )


def _remove_everything(client) -> None:
    """What this run made, by its own label only: never a container another run or a real worker owns."""
    for c in client.containers.list(all=True, filters={"label": f"{LAB_LABEL}={PREFIX}"}):
        with contextlib.suppress(Exception):
            c.remove(force=True, v=True)
    for n in client.networks.list(filters={"label": f"{LAB_LABEL}={PREFIX}"}):
        with contextlib.suppress(Exception):
            n.remove()
    for image in (TUNNEL_IMAGE, IMAGE):
        with contextlib.suppress(Exception):
            client.images.remove(image, force=True)


def _build_tunnel_image(client) -> None:
    blob = io.BytesIO()
    with tarfile.open(fileobj=blob, mode="w") as tar:
        for name, text in (
            ("Dockerfile", f'FROM {IMAGE}\nCOPY tunnel.sh /tunnel.sh\nENTRYPOINT ["sh", "/tunnel.sh"]\n'),
            ("tunnel.sh", TUNNEL_SH),
        ):
            info = tarfile.TarInfo(name)
            info.size = len(text.encode())
            tar.addfile(info, io.BytesIO(text.encode()))
    blob.seek(0)
    client.images.build(fileobj=blob, custom_context=True, tag=TUNNEL_IMAGE, rm=True)


@pytest.fixture(scope="module")
def lab():
    client = docker.from_env()
    if client.containers.list(all=True, filters={"label": f"{LABEL_PROXY}={PROXY_ID}"}):
        pytest.skip(f"a container on this daemon already uses proxy id {PROXY_ID}")
    try:
        # Pulled first, with retries: the build then finds alpine here, and a
        # short Docker Hub outage costs a retry instead of a red check.
        for ref in (ALPINE, SOCAT):
            pull_pinned(client, ref, registry=lambda n: "127.0.0.1:9/" if n == 1 else "")
        dockerfile = f"FROM {ALPINE}\nRUN apk add --no-cache {NFTABLES}\n"
        with_retries(
            f"build with {NFTABLES}",
            lambda _n: client.images.build(fileobj=io.BytesIO(dockerfile.encode()), tag=IMAGE, rm=True),
            retry_on=(APIError, BuildError),
        )
        _build_tunnel_image(client)
        network = client.networks.create(f"{PREFIX}-net", driver="bridge", labels=LAB)
        sink = client.containers.run(
            SOCAT, ["-u", "UDP-RECV:9999", "-"], name=f"{PREFIX}-sink", network=network.name, labels=LAB, detach=True
        )
        sink.reload()
        yield Lab(client, network, sink, sink.attrs["NetworkSettings"]["Networks"][network.name]["IPAddress"])
    finally:
        _remove_everything(client)


@pytest.fixture(autouse=True)
def _quick_stops(monkeypatch):
    monkeypatch.setattr(orchestrator, "_get_stop_timeout", lambda _slug: 1)


def _wait_ready(tunnel, timeout: float = 10) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        with contextlib.suppress(Exception):
            tunnel.reload()
            if proxy_tunnel._read_exit(tunnel) is not None:
                return True
        time.sleep(0.05)
    return False


def _kill(tunnel) -> None:
    """The tunnel process dies (as when tun2proxy exits), at once."""
    with contextlib.suppress(Exception):
        tunnel.exec_run(["touch", "/run/die"])


def _race(lab: Lab, arm: str, policy: str, rounds: int, *, wait_for_restart: float, background: bool) -> dict:
    """Start the earner ``rounds`` times through the worker's guarded start. On every other round (every round
    without ``background``) the tunnel is killed inside the start, after the run was read as ready and before
    Docker starts the earner, and the start waits ``wait_for_restart`` for a new run of the tunnel to come up.
    With ``background``, the heartbeat's tunnel start runs all along and the tunnel is also killed at random."""
    tunnel = lab.tunnel(arm, policy)
    earner = lab.earner(arm, f"container:{tunnel.id}")
    assert _wait_ready(tunnel), "the stand-in tunnel never wrote /run/ready"
    lock = proxy_tunnel._deploy_lock(PROXY_ID)
    real_start = earner.start
    stats = {"started": 0, "refused": 0, "raced": 0}

    def start_while_the_tunnel_restarts(*args, **kwargs):
        stats["raced"] += 1
        run = proxy_tunnel._started_at(tunnel)
        _kill(tunnel)
        deadline = time.monotonic() + wait_for_restart
        while time.monotonic() < deadline:
            with contextlib.suppress(Exception):
                tunnel.reload()
                if tunnel.status == "running" and proxy_tunnel._started_at(tunnel) != run:
                    break  # a new run, which has not loaded its table yet
            time.sleep(0.02)
        return real_start(*args, **kwargs)

    stop = threading.Event()

    def heartbeat():
        own = docker.from_env().containers.get(tunnel.id)
        while not stop.is_set():
            proxy_tunnel._start_down_tunnel(own, str(PROXY_ID), earner.name)
            stop.wait(0.05)

    def killer():
        own = docker.from_env().containers.get(tunnel.id)
        while not stop.wait(random.uniform(1.0, 2.5)):
            _kill(own)

    threads = [threading.Thread(target=heartbeat), threading.Thread(target=killer)] if background else []
    for t in threads:
        t.start()
    try:
        for i in range(rounds):
            with contextlib.suppress(Exception):
                earner.reload()
                if earner.status == "running":
                    earner.stop(timeout=1)
            _wait_ready(tunnel, 5)
            with lock:
                earner.start = start_while_the_tunnel_restarts if (i % 2 == 0 or not background) else real_start
                try:
                    stats["started" if proxy_tunnel._start_in_ready_run(earner, tunnel, "x") else "refused"] += 1
                except Exception:  # noqa: BLE001 - Docker refused to join a tunnel that is down
                    stats["refused"] += 1
            time.sleep(random.uniform(0.2, 0.5))  # the earner sends from where it is
    finally:
        stop.set()
        for t in threads:
            t.join()
        with contextlib.suppress(Exception):
            earner.stop(timeout=1)
    time.sleep(1.5)  # datagrams still in flight
    stats["leaks"] = lab.leaks(arm)
    return stats


def test_control_the_sink_sees_an_earner_with_no_tunnel(lab):
    earner = lab.earner("open", lab.network.name)
    earner.start()
    time.sleep(1.5)
    earner.stop(timeout=1)
    time.sleep(1)
    assert lab.leaks("open") > 10


def test_no_earner_ever_joins_a_run_that_has_not_proved_its_exit(lab):
    """No restart policy, as every tunnel has now: a kill inside the start leaves the tunnel down until the
    heartbeat starts it, which it cannot while the start holds the lock. Many rounds, with random kills too."""
    stats = _race(lab, "guarded", "no", 30, wait_for_restart=1.0, background=True)
    print(stats)
    assert stats["raced"] >= 8 and stats["started"] >= 5, stats  # the race ran, and copies did start
    assert stats["leaks"] == 0, stats


def test_control_with_dockers_restart_policy_the_same_race_leaks(lab, monkeypatch):
    """unless-stopped, as tunnels had before: Docker starts a new run by itself inside the start, the earner
    joins it before its table is in, and sends from the box. The check after the start stops it, too late. The
    worker refuses to start an earner in such a tunnel (the next test); here that refusal is taken away."""
    monkeypatch.setattr(proxy_tunnel, "_restarts_by_itself", lambda _c: False)
    stats = _race(lab, "restarting", "unless-stopped", 4, wait_for_restart=5.0, background=False)
    print(stats)
    assert stats["raced"] >= 1 and stats["leaks"] > 0, stats


def test_no_earner_start_reaches_docker_in_a_tunnel_with_a_restart_policy(lab):
    """A legacy pair's tunnel, or a shared one an older worker made: the earner is never started in it."""
    stats = _race(lab, "policy", "unless-stopped", 4, wait_for_restart=5.0, background=False)
    print(stats)
    assert stats["started"] == 0 and stats["raced"] == 0 and stats["leaks"] == 0, stats


def _ready_pair(lab: Lab, arm: str):
    tunnel = lab.tunnel(arm, "no")
    earner = lab.earner(arm, f"container:{tunnel.id}")
    assert _wait_ready(tunnel)
    return tunnel, earner


def _inspect_fails_after_the_start(tunnel) -> None:
    real = tunnel.reload
    calls = {"n": 0}

    def reload():
        calls["n"] += 1
        if calls["n"] > 1:
            raise APIError("500 Server Error: inspect timed out")
        real()

    tunnel.reload = reload


def test_a_failed_inspect_after_the_start_stops_the_earner(lab):
    tunnel, earner = _ready_pair(lab, "inspect")
    _inspect_fails_after_the_start(tunnel)
    with proxy_tunnel._deploy_lock(PROXY_ID):
        assert proxy_tunnel._start_in_ready_run(earner, tunnel, "x") is False
    earner.reload()
    assert earner.status == "exited"
    time.sleep(1)
    assert lab.leaks("inspect") == 0


def test_a_failed_stop_leaves_the_earner_in_the_run_it_proved(lab):
    """The inspect after the start fails and so does the stop: the start raises, and the earner stays in the
    run it read as ready, because nothing can start a new run of the tunnel meanwhile. No datagram leaves."""
    tunnel, earner = _ready_pair(lab, "stop")
    run = proxy_tunnel._started_at(tunnel)
    _inspect_fails_after_the_start(tunnel)
    real_stop = earner.stop

    def stop(*args, **kwargs):
        raise APIError("500 Server Error: stop timed out")

    earner.stop = stop
    with proxy_tunnel._deploy_lock(PROXY_ID), pytest.raises(APIError, match="stop timed out"):
        proxy_tunnel._start_in_ready_run(earner, tunnel, "x")
    earner.reload()
    fresh = lab.client.containers.get(tunnel.id)
    assert earner.status == "running" and fresh.status == "running" and proxy_tunnel._started_at(fresh) == run
    time.sleep(2)
    real_stop(timeout=1)
    time.sleep(1)
    assert lab.leaks("stop") == 0


def _restarted_by_itself(tunnel, run: str, timeout: float = 10) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        with contextlib.suppress(Exception):
            tunnel.reload()
            if tunnel.status == "running" and proxy_tunnel._started_at(tunnel) != run:
                return True
        time.sleep(0.1)
    return False


def test_an_older_workers_tunnel_is_replaced_and_its_copy_runs_only_in_the_new_proved_run(lab, monkeypatch, tmp_path):
    """A shared tunnel a v2.5.0 worker made (unless-stopped), with a copy running in it. The socket proxy refuses
    the container update that would take the policy away, so the worker replaces the tunnel: the copy is recreated
    with its settings in a tunnel Docker never restarts, and starts only once that run proved its exit."""
    for marker in (
        "HELD_MARKER",
        "TRIPPED_MARKER",
        "FAILED_MARKER",
        "KEPT_MARKER",
        "NEW_MARKER",
        "CONTAINER_MARKER",
        "CREATED_MARKER",
        "MOVE_MARKER",
        "PROMOTION_MARKER",
    ):
        monkeypatch.setattr(proxy_tunnel, marker, str(tmp_path / marker.lower()))
    monkeypatch.setenv("CASHPILOT_TUNNEL_IMAGE", TUNNEL_IMAGE)
    monkeypatch.setattr(orchestrator, "container_network", lambda _mode: lab.network.name)
    monkeypatch.setattr(orchestrator, "container_dns", lambda _network: None)
    real_kwargs = proxy_tunnel.sidecar_kwargs

    def labelled_kwargs(*a, **kw):
        made = real_kwargs(*a, **kw)
        return {**made, "labels": {**made["labels"], **LAB}}

    # The worker names its tunnels itself: the lab's label is how the cleanup finds them.
    monkeypatch.setattr(proxy_tunnel, "sidecar_kwargs", labelled_kwargs)
    final = proxy_tunnel.shared_tunnel_name(PROXY_ID)
    kwargs = proxy_tunnel.sidecar_kwargs(final, proxy_tunnel.SHARED_SLUG, PROXY_ID, lab.network.name, "tunnel-p")
    kwargs.pop("detach")
    kwargs["restart_policy"] = {"Name": "unless-stopped"}  # what every older worker gave its tunnels
    old = lab.client.containers.create(**kwargs)
    proxy = {"kind": "socks5", "host": "203.0.113.9", "port": 1080, "username": "u", "password": "p"}
    files = proxy_tunnel.secret_files(proxy, "192.0.2.1", proxy_tunnel.shared_label(PROXY_ID))
    assert old.put_archive(proxy_tunnel.SECRET_DIR, proxy_tunnel._secret_tar(files))
    old.start()
    assert _wait_ready(old)
    # Control: Docker starts a new run of it by itself, outside any lock of the worker's.
    run = proxy_tunnel._started_at(old)
    _kill(old)
    assert _restarted_by_itself(old, run), "the older worker's tunnel did not restart by itself"
    assert _wait_ready(old)
    earner = lab.client.containers.create(
        IMAGE,
        ["sh", "-c", EARNER_SH],
        name=f"{PREFIX}-migrated-earner",
        network_mode=f"container:{old.id}",
        environment={"SINK": lab.sink_ip, "ARM": "migrated"},
        labels={LABEL_MANAGED: "true", LABEL_PROXY: str(PROXY_ID), LABEL_SERVICE: "x", **LAB},
        restart_policy={"Name": "no"},
    )
    with proxy_tunnel._deploy_lock(PROXY_ID):
        # No earner starts in it: Docker could start a new run between the ready read and the start.
        assert proxy_tunnel._start_in_ready_run(earner, old, "x") is False
        earner.start()  # as an older worker left it: running in a run that proved its exit
        proxy_tunnel._record_container(earner.name, earner.id)
        assert proxy_tunnel._settled(lab.client, old)
        new, _ = proxy_tunnel._replace_restarting(lab.client, lab.client.containers.get(old.id))
    with pytest.raises(docker.errors.NotFound):
        lab.client.containers.get(old.id)
    new.reload()
    assert new.name == final and new.attrs["HostConfig"]["RestartPolicy"]["Name"] == "no"
    clone = lab.client.containers.get(f"{PREFIX}-migrated-earner")
    assert clone.id != earner.id and clone.attrs["HostConfig"]["NetworkMode"] == f"container:{new.id}"
    assert "ARM=migrated" in clone.attrs["Config"]["Env"] and clone.labels[LABEL_SERVICE] == "x"
    assert clone.status == "running" and proxy_tunnel._started_at(clone) > proxy_tunnel._started_at(new)
    # The replacement dies: Docker leaves it down, so nothing can join a run nobody proved.
    run = proxy_tunnel._started_at(new)
    _kill(new)
    assert not _restarted_by_itself(new, run, timeout=4)
    new.reload()
    assert new.status == "exited"
    clone.stop(timeout=1)
    time.sleep(1.5)
    assert lab.leaks("migrated") == 0
