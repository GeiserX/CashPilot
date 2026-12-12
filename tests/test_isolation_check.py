"""The built-in isolation check (issue #451).

Nothing told an operator whether the firewall rule between earners and the LAN
worked, and it fails silently (Tailscale's chain ordering, a flushed chain, an
earner on Docker's default bridge). The worker now probes from an earner's own
namespace. These tests pin the parts that make the answer trustworthy: the
control drops what does not answer from the host, "could not test" is never
"isolated", the probes are removed on every path, and only the owner can run it.
"""

from __future__ import annotations

import asyncio
import contextvars
import errno
import ipaddress
import json
import logging
import os
import shutil
import socket
import struct
import subprocess
import sys
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import AsyncMock, MagicMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest
import requests
import yaml
from docker.errors import APIError, DockerException
from fastapi.testclient import TestClient

from app import isolation_check, worker_api
from app import main as main_module
from app.main import app as ui_app
from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent

GATEWAY = {"group": "lan", "host": "192.168.1.1", "port": 80, "label": "default gateway"}
CLOSED = {"group": "lan", "host": "192.168.1.1", "port": 22, "label": "default gateway"}
HOST = {"group": "host", "host": "192.168.1.10", "port": 22, "label": "this host, port 22"}
TS_DNS = {"group": "overlay", "host": "100.100.100.100", "port": 53, "label": "Tailscale DNS"}
TS_PAGE = {"group": "overlay", "host": "100.100.100.100", "port": 80, "label": "Tailscale status page"}
PIHOLE_WEB = {"group": "lan", "host": "192.168.1.2", "port": 80, "label": "DNS resolver"}
PIHOLE_DNS = {"group": "lan", "host": "192.168.1.2", "port": 53, "label": "DNS resolver"}
METADATA = {"group": "metadata", "host": "169.254.169.254", "port": 80, "label": "cloud metadata"}


def _earner(
    name="cashpilot-honeygain",
    networks=("cashpilot-isolated",),
    mode="cashpilot-isolated",
    dns=None,
    status="running",
    gateway="172.30.0.1",
    ipv6="",
):
    c = MagicMock()
    c.name = name
    c.id = f"id-{name}"
    c.status = status
    c.attrs = {
        "HostConfig": {"NetworkMode": mode, "Dns": dns or []},
        "NetworkSettings": {"Networks": {n: {"Gateway": gateway, "GlobalIPv6Address": ipv6} for n in networks}},
    }
    return c


class FakeDocker:
    """A Docker client whose probe containers answer like the real script.

    ``control`` is the discover output (candidates with ``ok``); ``earner``
    maps a target's "host:port" to whether it answers from the earner side.
    """

    def __init__(
        self, control, earner=None, earners=None, resolvers=None, fail=None, network_attrs=None, published=None
    ):
        self.control = control
        self.earner = earner or {}
        self.fail = fail or {}
        self.earners = [_earner()] if earners is None else earners
        self.resolvers = resolvers or []
        self.runs: list[dict] = []
        self.removed: list[str] = []
        self.removed_with_volumes: list[str] = []
        self.live: set[str] = set()
        # Probe names whose removal Docker refuses.
        self.stuck: set[str] = set()
        self.containers = MagicMock()
        self.containers.run.side_effect = self._run
        self.containers.get.side_effect = self._get
        self.containers.list.side_effect = self._list
        self.networks = MagicMock()
        self.networks.get.return_value.attrs = network_attrs or {}
        # client.api.containers(): the low-level list, with each container's ports.
        self.api = MagicMock()
        self.api.containers.return_value = published or []

    def _list(self, all=False, filters=None):
        label = (filters or {}).get("label", "")
        if label == "cashpilot.service=mysterium":
            return []
        return [c for c in self.earners if all or c.status == "running"]

    def _get(self, name):
        if name not in self.live:
            raise isolation_check.orchestrator.NotFound("gone")
        c = MagicMock()

        def remove(force=False, v=False):
            if name in self.stuck:
                raise APIError("removal of container is already in progress")
            self.removed.append(name)
            if v:
                self.removed_with_volumes.append(name)
            self.live.discard(name)

        c.remove.side_effect = remove
        return c

    def _run(self, **kwargs):
        self.runs.append(kwargs)
        name = kwargs["name"]
        self.live.add(name)
        mode = kwargs["command"][0]
        if self.fail.get(mode) == "run":
            raise APIError("daemon said no")
        c = MagicMock()
        if self.fail.get(mode) == "timeout":
            c.wait.side_effect = requests.exceptions.ReadTimeout("probe hung")
        else:
            c.wait.return_value = {"StatusCode": 1 if self.fail.get(mode) == "exit" else 0}
        if mode == "discover":
            out = {"candidates": self.control, "resolvers": self.resolvers}
        else:
            targets = json.loads(kwargs["environment"]["PROBE_TARGETS"])
            out = {"results": [self.earner.get(f"{t['host']}:{t['port']}", False) for t in targets]}
        c.logs.return_value = json.dumps(out).encode()
        return c


def _ok(*targets, ok=True):
    return [dict(t, ok=ok) for t in targets]


def _check(fake, network="cashpilot-isolated"):
    me = MagicMock()
    me.attrs = {"Image": "sha256:worker"}
    with (
        patch.object(isolation_check.orchestrator, "_CONTAINER_NETWORK", network),
        patch.object(isolation_check.orchestrator, "_self_container", return_value=me),
    ):
        return isolation_check._run(fake)


def _earner_targets(fake):
    run = next(r for r in fake.runs if r["command"] == ["test"])
    return [f"{t['host']}:{t['port']}" for t in json.loads(run["environment"]["PROBE_TARGETS"])]


INTERNET_OK = {"1.1.1.1:443": True}


class TestTheControl:
    def test_a_target_that_does_not_answer_from_the_host_is_not_tested(self):
        fake = FakeDocker(_ok(GATEWAY) + _ok(CLOSED, ok=False), INTERNET_OK)
        report = _check(fake)
        assert _earner_targets(fake) == ["192.168.1.1:80", "1.1.1.1:443"]
        assert report["not_answering_from_host"] == ["192.168.1.1:22"]
        assert report["status"] == "isolated"

    def test_one_port_per_address_except_tailscale_dns(self):
        second = dict(GATEWAY, port=443)
        fake = FakeDocker(_ok(GATEWAY, second, TS_DNS, TS_PAGE), INTERNET_OK)
        _check(fake)
        assert _earner_targets(fake) == ["192.168.1.1:80", "100.100.100.100:53", "100.100.100.100:80", "1.1.1.1:443"]

    def test_the_host_keeps_a_port_it_serves_beside_a_forwarded_one(self):
        """alpha: docker-proxy on 0.0.0.0:1993 answered first and pushed sshd out.

        A published port is DNAT'd and crosses FORWARD; the host's own sshd
        arrives on INPUT. Keeping only the first port per address tested the
        FORWARD path alone and never the host's own services.
        """
        forwarded = {
            "group": "host",
            "host": "192.168.50.110",
            "port": 1993,
            "label": "this host, port 1993, forwarded to a container",
            "via": "forwarded",
        }
        second_forwarded = dict(forwarded, port=2020)
        sshd = dict(HOST, host="192.168.50.110", via="host")
        nginx = dict(sshd, port=80, label="this host, port 80")
        fake = FakeDocker(_ok(forwarded, second_forwarded, sshd, nginx), INTERNET_OK)
        _check(fake)
        assert _earner_targets(fake) == ["192.168.50.110:1993", "192.168.50.110:22", "1.1.1.1:443"]

    def test_the_control_is_told_which_ports_docker_publishes(self):
        published = [
            {"Ports": [{"IP": "0.0.0.0", "PrivatePort": 80, "PublicPort": 1993, "Type": "tcp"}]},
            {"Ports": [{"IP": "::", "PrivatePort": 80, "PublicPort": 1993, "Type": "tcp"}]},
            {"Ports": [{"IP": "192.168.50.110", "PrivatePort": 53, "PublicPort": 5353, "Type": "udp"}]},
            {"Ports": [{"PrivatePort": 9000, "Type": "tcp"}]},
            {"Ports": [{"IP": "192.168.50.110", "PrivatePort": 8080, "PublicPort": 8081, "Type": "tcp"}]},
        ]
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK, published=published)
        _check(fake)
        sent = json.loads(fake.runs[0]["environment"]["PROBE_PUBLISHED"])
        # TCP and IPv4 only; an unpublished container port is not a host port.
        assert sent == [["0.0.0.0", 1993], ["192.168.50.110", 8081]]

    def test_docker_refusing_the_port_list_does_not_stop_the_check(self):
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK)
        fake.api.containers.side_effect = APIError("no")
        report = _check(fake)
        assert report["status"] == "isolated"
        assert json.loads(fake.runs[0]["environment"]["PROBE_PUBLISHED"]) == []

    def test_the_control_runs_on_host_networking_and_the_earner_probe_in_its_namespace(self):
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK)
        _check(fake)
        control, earner = fake.runs
        assert control["network_mode"] == "host"
        assert earner["network_mode"] == "container:id-cashpilot-honeygain"
        for run in fake.runs:
            assert run["image"] == "sha256:worker", "the worker's own image, nothing pulled"
            assert run["cap_drop"] == ["ALL"]
            assert run["user"] == "65534:65534"
            assert run["read_only"] is True
            assert run["security_opt"] == ["no-new-privileges:true"]
            assert run["privileged"] is False


class TestTheEarnerSide:
    def test_reachable_and_blocked_are_reported_per_group(self):
        fake = FakeDocker(_ok(GATEWAY, HOST, METADATA), {"192.168.1.1:80": True, **INTERNET_OK})
        report = _check(fake)
        assert report["status"] == "exposed"
        groups = {g["group"]: g["targets"] for g in report["groups"]}
        assert groups["lan"][0]["reachable"] is True
        assert groups["host"][0]["reachable"] is False
        assert groups["metadata"][0]["reachable"] is False
        kinds = {f["kind"]: f for f in report["findings"]}
        assert set(kinds) == {"reachable_lan"}
        assert kinds["reachable_lan"]["docs"] == isolation_check.FIX_PAGE

    def test_everything_blocked_with_internet_is_isolated(self):
        fake = FakeDocker(_ok(GATEWAY, HOST, METADATA), INTERNET_OK)
        report = _check(fake)
        assert report["status"] == "isolated"
        assert report["findings"] == []
        assert report["internet"] == {"address": "1.1.1.1:443", "reachable": True}

    def test_with_no_earner_it_probes_from_the_isolated_network(self):
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK, earners=[])
        with patch.object(isolation_check.orchestrator, "container_network", return_value="cashpilot-isolated"):
            _check(fake)
        assert fake.runs[1]["network"] == "cashpilot-isolated"
        assert fake.runs[1]["network_mode"] is None

    def test_tailscale_dns_reads_reachable_through_the_rewrite(self):
        """docs/isolation-check.md: port 53 rewritten, port 80 blocked, the fence works."""
        fake = FakeDocker(_ok(TS_DNS, TS_PAGE), {"100.100.100.100:53": True, **INTERNET_OK})
        report = _check(fake)
        assert report["status"] == "isolated"
        dns = report["groups"][0]["targets"][0]
        assert dns["reachable"] is True and "rewrite" in dns["note"]

    def test_tailscale_reachable_on_both_ports_is_a_finding(self):
        fake = FakeDocker(_ok(TS_DNS, TS_PAGE), {"100.100.100.100:53": True, "100.100.100.100:80": True, **INTERNET_OK})
        report = _check(fake)
        assert report["status"] == "exposed"
        assert report["findings"][0]["docs"] == isolation_check.OVERLAY_PAGE

    def test_tailscale_dns_reachable_with_no_port_80_control_is_a_finding(self):
        """Port 53 alone cannot tell the rewrite from a missing fence, so it is not waved through."""
        fake = FakeDocker(_ok(TS_DNS) + _ok(TS_PAGE, ok=False), {"100.100.100.100:53": True, **INTERNET_OK})
        report = _check(fake)
        assert report["status"] == "exposed"
        assert [f["kind"] for f in report["findings"]] == ["reachable_overlay"]
        assert "Can also mean the DNS rewrite" in report["groups"][0]["targets"][0]["note"]

    def test_a_lan_resolver_with_the_dns_exception_is_isolated(self):
        """docs/home-network-security.md: the router's port 53 allowed, its web interface blocked."""
        fake = FakeDocker(_ok(PIHOLE_WEB, PIHOLE_DNS), {"192.168.1.2:53": True, **INTERNET_OK})
        report = _check(fake)
        assert _earner_targets(fake) == ["192.168.1.2:80", "192.168.1.2:53", "1.1.1.1:443"]
        assert report["status"] == "isolated"
        dns = report["groups"][0]["targets"][1]
        assert dns["expected"] is True and "DNS exception" in dns["note"]

    def test_a_resolver_the_earner_could_not_send_to_is_not_called_blocked(self):
        """An IPv6 resolver and an earner with no IPv6: nothing was sent, so the fence blocked nothing."""
        dns6 = {"group": "lan", "host": "fd00::53", "port": 53, "label": "IPv6 ULA DNS resolver"}
        fake = FakeDocker(_ok(GATEWAY, dns6), {"fd00::53:53": None, **INTERNET_OK}, resolvers=["fd00::53"])
        report = _check(fake)
        assert report["status"] == "isolated", report
        assert report["findings"] == []
        rows = {t["address"]: t for g in report["groups"] for t in g["targets"]}
        assert rows["[fd00::53]:53"]["untested"] and rows["192.168.1.1:80"].get("untested") is None

    def test_a_lan_resolver_reachable_on_its_other_port_is_a_finding(self):
        fake = FakeDocker(_ok(PIHOLE_WEB, PIHOLE_DNS), {"192.168.1.2:53": True, "192.168.1.2:80": True, **INTERNET_OK})
        report = _check(fake)
        assert report["status"] == "exposed"
        assert "192.168.1.2:80" in report["findings"][0]["detail"]
        assert "192.168.1.2:53" in report["findings"][0]["detail"]

    def test_a_lan_resolver_answering_only_on_53_says_it_cannot_tell(self):
        fake = FakeDocker(_ok(PIHOLE_DNS) + _ok(PIHOLE_WEB, ok=False), {"192.168.1.2:53": True, **INTERNET_OK})
        report = _check(fake)
        assert report["status"] == "isolated"
        assert "cannot tell" in report["groups"][0]["targets"][0]["note"]


class TestCouldNotTest:
    def test_nothing_answering_from_the_host_is_never_isolated(self):
        fake = FakeDocker(_ok(GATEWAY, HOST, ok=False), INTERNET_OK)
        report = _check(fake)
        assert report["status"] == "could_not_test"
        assert "Nothing answered" in report["reason"]
        assert len(fake.runs) == 1, "no earner probe without a control"

    def test_no_internet_from_the_earner_side_is_never_isolated(self):
        fake = FakeDocker(_ok(GATEWAY), {})
        report = _check(fake)
        assert report["status"] == "could_not_test"
        assert "internet" in report["reason"]

    def test_an_earner_that_could_send_to_nothing_is_never_isolated(self):
        """Only the host's IPv6 answered, and the earner has no IPv6: every row is untested."""
        host6 = {"group": "host", "host": "fd77::1", "port": 22, "label": "this host (IPv6 ULA), port 22"}
        fake = FakeDocker(_ok(host6), {"fd77::1:22": None, **INTERNET_OK})
        report = _check(fake)
        assert report["status"] == "could_not_test"
        assert "could not send to any address" in report["reason"]

    def test_no_earner_and_no_network(self):
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK, earners=[])
        report = _check(fake, network="")
        assert report["status"] == "could_not_test"


class TestProbesAreAlwaysRemoved:
    @pytest.mark.parametrize("how", ["timeout", "run", "exit"])
    @pytest.mark.parametrize("mode", ["discover", "test"])
    def test_a_failing_probe_is_removed_and_reported(self, how, mode):
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK, fail={mode: how})
        report = _check(fake)
        assert report["status"] == "could_not_test"
        assert report["reason"]
        assert fake.live == set(), f"left behind: {fake.live}"

    def test_success_removes_both(self):
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK)
        _check(fake)
        assert fake.live == set()
        assert {isolation_check.HOST_PROBE, isolation_check.EARNER_PROBE} <= set(fake.removed)

    def test_removal_takes_the_anonymous_data_volume_too(self):
        # The worker image declares VOLUME /data, so each probe gets an
        # anonymous volume that outlives a removal without v=True.
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK)
        _check(fake)
        assert fake.removed and fake.removed_with_volumes == fake.removed

    def test_a_probe_docker_will_not_remove_is_logged_and_reported(self, caplog):
        """A swallowed removal error left a probe behind with no word to anyone."""
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK)
        fake.stuck = {isolation_check.EARNER_PROBE}
        with caplog.at_level(logging.WARNING, logger="app.isolation_check"):
            report = _check(fake)
        assert report["leftover_probes"] == [isolation_check.EARNER_PROBE]
        assert report["status"] == "isolated", "a probe left behind does not fail the check"
        assert isolation_check.EARNER_PROBE in caplog.text

    def test_a_clean_run_leaves_nothing_to_report(self, caplog):
        # The removal before each run finds nothing; that is not a failure.
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK)
        with caplog.at_level(logging.WARNING, logger="app.isolation_check"):
            report = _check(fake)
        assert report["leftover_probes"] == []
        assert "remove" not in caplog.text

    def test_a_second_check_while_one_runs_is_refused(self):
        assert isolation_check._lock.acquire(blocking=False)
        try:
            with pytest.raises(isolation_check.CheckBusy):
                isolation_check.run()
        finally:
            isolation_check._lock.release()


class TestPlacementAndDns:
    def test_an_earner_off_the_isolated_bridge_is_flagged(self):
        stray = _earner("cashpilot-repocket", networks=("bridge",), mode="bridge")
        host_net = _earner("cashpilot-mysterium", networks=("host",), mode="host")
        found = isolation_check.placement_findings([_earner(), stray, host_net], "cashpilot-isolated")
        assert len(found) == 1 and "cashpilot-repocket" in found[0]["detail"]
        assert "mysterium" not in found[0]["detail"]

    def test_an_earner_also_on_another_network_is_flagged(self):
        """The probe samples one earner; a second network is a way round the fence."""
        both = _earner("cashpilot-traffmonetizer", networks=("cashpilot-isolated", "bridge"))
        found = isolation_check.placement_findings([_earner(), both], "cashpilot-isolated")
        assert [f["kind"] for f in found] == ["also_on_other_network"]
        assert "cashpilot-traffmonetizer (bridge)" in found[0]["detail"]
        assert "honeygain" not in found[0]["detail"]
        assert found[0]["exposure"] is True

    def test_no_isolated_network_is_flagged(self):
        found = isolation_check.placement_findings([_earner(networks=("bridge",), mode="bridge")], "")
        assert found[0]["kind"] == "no_isolated_network"

    def test_a_stopped_earner_off_the_isolated_bridge_is_flagged(self):
        """It is unfenced again the moment it starts, so 'isolated' would be wrong."""
        stray = _earner("cashpilot-repocket", networks=("bridge",), mode="bridge", status="exited")
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK, earners=[_earner(), stray])
        report = _check(fake)
        assert report["status"] == "exposed"
        assert "cashpilot-repocket" in report["findings"][0]["detail"]
        assert fake.runs[1]["network_mode"] == "container:id-cashpilot-honeygain", "the probe joins a running one"

    def test_ipv6_on_the_earner_network_is_never_a_silent_isolated(self):
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK, network_attrs={"EnableIPv6": True})
        report = _check(fake)
        assert [f["kind"] for f in report["findings"]] == ["ipv6_not_tested"]
        assert report["findings"][0]["exposure"] is False
        assert "IPv4 only" in report["findings"][0]["detail"]

    def test_an_earner_with_an_ipv6_address_is_named(self):
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK, earners=[_earner(ipv6="2001:db8:1:2::5")])
        report = _check(fake)
        assert "cashpilot-honeygain" in report["findings"][0]["detail"]

    def test_no_ipv6_no_finding(self):
        report = _check(FakeDocker(_ok(GATEWAY), INTERNET_OK, network_attrs={"EnableIPv6": False}))
        assert report["findings"] == []

    def test_a_tunnel_sidecar_is_never_the_earner_probed_from(self):
        # Docker lists the newest first, so right after a proxied copy is
        # deployed its tunnel comes before every ordinary earner.
        tunnel = _earner("cashpilot-tunnel-honeygain-p1")
        tunnel.labels = {"cashpilot.managed": "true", "cashpilot.role": "tunnel", "cashpilot.proxy": "1"}
        tunnel.attrs["Config"] = {"Image": "drumsergio/cashpilot-tunnel:1.64.0"}
        plain = _earner("cashpilot-honeygain")
        plain.labels = {"cashpilot.managed": "true", "cashpilot.service": "honeygain"}
        assert isolation_check._pick_earner([tunnel, plain], "cashpilot-isolated") is plain
        assert isolation_check._pick_earner([tunnel], "cashpilot-isolated") is None

    def test_the_earner_gateway_goes_to_the_control_first(self):
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK)
        _check(fake)
        assert json.loads(fake.runs[0]["environment"]["PROBE_FIRST"]) == ["172.30.0.1"]

    def test_an_earner_asking_a_blocked_resolver_is_flagged(self):
        old = _earner("cashpilot-old")
        new = _earner("cashpilot-new", dns=["1.1.1.1"])
        found = isolation_check.dns_findings([old, new], "cashpilot-isolated", ["100.100.100.100"], {"100.100.100.100"})
        assert "cashpilot-old" in found[0]["detail"] and "cashpilot-new" not in found[0]["detail"]
        assert found[0]["exposure"] is False


class TestNodeFirewall:
    """A node that firewalls its own customers (Mysterium), declared in its catalog entry."""

    def _node(self, output):
        node = MagicMock()
        node.name = "cashpilot-mysterium"
        node.exec_run.return_value = (0, output)
        client = MagicMock()
        client.containers.list.return_value = [node]
        return client, node

    def test_reports_what_the_chain_blackholes_and_what_it_misses(self):
        out = b"".join(
            f"-A MYST -d {n} -j DNAT --to-destination 240.0.0.1\n".encode()
            for n in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "127.0.0.0/8")
        )
        client, node = self._node(out + b"-N MYST\n")
        myst = isolation_check.read_node_firewall(client)
        assert myst["missing"] == ["100.64.0.0/10", "169.254.0.0/16"]
        assert myst["service"] == "MystNodes" and myst["chain"] == "MYST"
        cmd = node.exec_run.call_args.args[0][-1]
        assert "iptables-nft" in cmd and "-S MYST" in cmd and "-A " not in cmd and "-I " not in cmd

    @pytest.mark.parametrize(
        ("legacy_nat", "default_backend", "asked"),
        [
            (False, "legacy", ["iptables-nft"]),
            (False, "nf_tables", ["iptables-nft", "iptables"]),
            (True, "legacy", ["iptables-nft", "iptables-legacy", "iptables"]),
        ],
    )
    def test_the_legacy_backend_is_asked_only_when_its_nat_table_exists(
        self, tmp_path, legacy_nat, default_backend, asked
    ):
        """Asking legacy for a missing nat table loads iptable_nat on the host."""
        log, _timed = self._run_chain_read(tmp_path, legacy_nat, default_backend)
        assert log == asked

    def _run_chain_read(self, tmp_path, legacy_nat, default_backend, with_timeout=True):
        bin_dir = tmp_path / "bin"
        bin_dir.mkdir()
        log = tmp_path / "calls"
        timed = tmp_path / "timed"
        for name in ("iptables-nft", "iptables-legacy", "iptables"):
            script = bin_dir / name
            version = f'[ "$1" = -V ] && {{ echo "iptables v1.8.9 ({default_backend})"; exit 0; }}\n'
            script.write_text(f"#!/bin/sh\n{version if name == 'iptables' else ''}echo {name} >> {log}\n")
            script.chmod(0o755)
        if with_timeout:
            wrapper = bin_dir / "timeout"
            wrapper.write_text(f'#!/bin/sh\n[ "$1" = 5 ] || exit 99\nshift\necho "$1" >> {timed}\nexec "$@"\n')
            wrapper.chmod(0o755)
        (bin_dir / "grep").symlink_to(shutil.which("grep"))
        names = tmp_path / "ip_tables_names"
        names.write_text("filter\nnat\n" if legacy_nat else "filter\n")
        template = isolation_check.CHAIN_READ.format(chain="MYST")
        cmd = template.replace(isolation_check.IPT_NAMES, str(names))
        assert cmd != template
        # Only the fake binaries and sh's own builtins: no host `timeout`.
        subprocess.run(["/bin/sh", "-c", cmd], env={"PATH": str(bin_dir)}, check=False)
        read = lambda f: f.read_text().split() if f.exists() else []  # noqa: E731
        return read(log), read(timed)

    def test_every_iptables_call_runs_under_timeout(self, tmp_path):
        """A hung iptables inside the node would otherwise hold the check's lock."""
        log, timed = self._run_chain_read(tmp_path, True, "legacy")
        assert log == ["iptables-nft", "iptables-legacy", "iptables"]
        assert timed == ["iptables-nft", "iptables-legacy", "iptables"]

    def test_an_image_without_timeout_still_reads_the_chain(self, tmp_path):
        log, timed = self._run_chain_read(tmp_path, True, "legacy", with_timeout=False)
        assert log == ["iptables-nft", "iptables-legacy", "iptables"] and timed == []

    def test_the_chain_the_address_and_the_list_come_from_the_catalog(self):
        """services/bandwidth/mysterium.yml docker.node_firewall, not constants in app/."""
        spec = isolation_check.node_firewalls()["mysterium"]
        assert spec["required"][-2:] == ["100.64.0.0/10", "169.254.0.0/16"]
        assert (spec["chain"], spec["blackhole"]) == ("MYST", "240.0.0.1")

    @pytest.mark.parametrize(
        ("chain", "blackhole"),
        [("MYST; reboot", "240.0.0.1"), ("$(id)", "240.0.0.1"), ("MYST", "not-an-address"), ("", "240.0.0.1")],
    )
    def test_a_declaration_that_does_not_parse_is_never_run(self, chain, blackhole):
        svc = {
            "slug": "node",
            "name": "Node",
            "docker": {
                "command": "--protect=10.0.0.0/8 run",
                "node_firewall": {"flag": "--protect=", "chain": chain, "blackhole": blackhole},
            },
        }
        with patch.object(isolation_check.orchestrator, "get_services", return_value=[svc]):
            assert isolation_check.node_firewalls() == {}

    def test_another_service_can_declare_its_own_chain(self):
        svc = {
            "slug": "node",
            "name": "Node",
            "docker": {
                "command": "--protect=10.0.0.0/8,100.64.0.0/10 run",
                "node_firewall": {"flag": "--protect=", "chain": "NODE-FW", "blackhole": "240.0.0.9"},
            },
        }
        client, node = self._node(b"-A NODE-FW -d 10.0.0.0/8 -j DNAT --to-destination 240.0.0.9\n")
        with patch.object(isolation_check.orchestrator, "get_services", return_value=[svc]):
            fw = isolation_check.read_node_firewall(client)
        assert "-S NODE-FW" in node.exec_run.call_args.args[0][-1]
        assert fw["missing"] == ["100.64.0.0/10"] and fw["service"] == "Node"

    def test_a_longer_address_is_not_the_blackhole(self):
        """240.0.0.10 is not 240.0.0.1."""
        client, _ = self._node(b"-A MYST -d 10.0.0.0/8 -j DNAT --to-destination 240.0.0.10\n")
        assert "10.0.0.0/8" in isolation_check.read_node_firewall(client)["missing"]

    def test_an_empty_chain_is_not_a_clean_bill(self):
        client, _ = self._node(b"")
        myst = isolation_check.read_node_firewall(client)
        assert myst["readable"] is False and myst["missing"] == []


class TestTheProbeScript:
    """The real script, in its test mode: a listening port answers, a closed one does not."""

    def test_it_tells_open_from_closed(self):
        server = socket.socket()
        server.bind(("127.0.0.1", 0))
        server.listen()
        closed = socket.socket()
        closed.bind(("127.0.0.1", 0))
        closed_port = closed.getsockname()[1]
        closed.close()
        targets = [{"host": "127.0.0.1", "port": server.getsockname()[1]}, {"host": "127.0.0.1", "port": closed_port}]
        try:
            out = subprocess.run(
                [sys.executable, "-I", "-c", isolation_check.PROBE_SCRIPT, "test"],
                env={"PROBE_TARGETS": json.dumps(targets)},
                capture_output=True,
                text=True,
                timeout=20,
                check=True,
            )
        finally:
            server.close()
        assert json.loads(out.stdout) == {"results": [True, False]}

    # The probe runs in Linux containers; macOS ignores a scope it does not know.
    @pytest.mark.skipif(sys.platform != "linux", reason="Linux address scoping")
    def test_a_target_it_has_no_way_to_send_to_is_none_not_blocked(self):
        """A link-local address scoped to an interface the earner lacks: nothing leaves, so nothing is proven."""
        closed = socket.socket()
        closed.bind(("127.0.0.1", 0))
        closed_port = closed.getsockname()[1]
        closed.close()
        targets = [{"host": "127.0.0.1", "port": closed_port}, {"host": "fe80::1%cpnosuchif9", "port": 9}]
        out = subprocess.run(
            [sys.executable, "-I", "-c", isolation_check.PROBE_SCRIPT, "test"],
            env={"PROBE_TARGETS": json.dumps(targets)},
            capture_output=True,
            text=True,
            timeout=20,
            check=True,
        )
        assert json.loads(out.stdout) == {"results": [False, None]}

    @pytest.mark.parametrize("err", [errno.EACCES, errno.EPERM])
    def test_udp_policy_error_never_hides_a_reachable_tcp_target(self, probe, err):
        """A firewall/BPF/seccomp blocking UDP connect must never mask a real TCP leak as untested."""
        udp_sock = MagicMock()
        udp_sock.__enter__.return_value = udp_sock
        udp_sock.connect.side_effect = OSError(err, os.strerror(err))
        tcp_conn = MagicMock()
        tcp_conn.__enter__.return_value = tcp_conn
        with (
            patch.object(probe["socket"], "socket", return_value=udp_sock),
            patch.object(probe["socket"], "create_connection", return_value=tcp_conn),
        ):
            assert probe["reach"]({"host": "192.168.1.1", "port": 80}) is True

    @pytest.mark.parametrize("err", [errno.EACCES, errno.EPERM])
    def test_udp_policy_error_when_tcp_also_fails_is_blocked_not_untested(self, probe, err):
        """EACCES/EPERM is a block, not 'no route to send': never report it as untested."""
        udp_sock = MagicMock()
        udp_sock.__enter__.return_value = udp_sock
        udp_sock.connect.side_effect = OSError(err, os.strerror(err))
        with (
            patch.object(probe["socket"], "socket", return_value=udp_sock),
            patch.object(probe["socket"], "create_connection", side_effect=OSError(err, os.strerror(err))),
        ):
            assert probe["reach"]({"host": "192.168.1.1", "port": 80}) is False

    def test_local_enetunreach_is_untested_while_firewall_icmp_unreachable_is_blocked(self, probe):
        """ENETUNREACH on TCP is untested only when local UDP connect also has no route."""
        udp_sock = MagicMock()
        udp_sock.__enter__.return_value = udp_sock
        udp_sock.connect.side_effect = OSError(errno.ENETUNREACH, "Network is unreachable")
        with (
            patch.object(probe["socket"], "socket", return_value=udp_sock),
            patch.object(
                probe["socket"], "create_connection", side_effect=OSError(errno.ENETUNREACH, "Network is unreachable")
            ),
        ):
            assert probe["reach"]({"host": "fd77::1", "port": 22}) is None

        udp_sock.connect.side_effect = None
        with (
            patch.object(probe["socket"], "socket", return_value=udp_sock),
            patch.object(
                probe["socket"], "create_connection", side_effect=OSError(errno.ENETUNREACH, "Network is unreachable")
            ),
        ):
            assert probe["reach"]({"host": "192.168.1.1", "port": 80}) is False


def _hex(addr):
    return f"{struct.unpack('=I', socket.inet_aton(addr))[0]:08X}"


def _tcp_line(local, lport, remote, rport, state):
    return f"   0: {_hex(local)}:{lport:04X} {_hex(remote)}:{rport:04X} {state} 0 0 0\n"


TCP_HEADER = "  sl  local_address rem_address   st tx_queue rx_queue\n"


def _hex6(addr):
    packed = ipaddress.IPv6Address(addr).packed
    return "".join(f"{struct.unpack('=I', packed[i : i + 4])[0]:08X}" for i in range(0, 16, 4))


def _tcp6_line(local, lport, state="0A"):
    return f"   0: {_hex6(local)}:{lport:04X} {_hex6('::')}:0000 {state} 0 0 0\n"


TCP6_HEADER = "  sl  local_address                         remote_address                        st tx_queue\n"
ROUTE = (
    "Iface\tDestination\tGateway\tFlags\n"
    f"br0\t00000000\t{_hex('192.168.50.1')}\t0003\n"
    f"br0\t{_hex('192.168.50.0')}\t00000000\t0001\n"
)


@pytest.fixture(scope="module")
def probe():
    ns = {"__name__": "probe"}
    exec(isolation_check.PROBE_SCRIPT, ns)  # noqa: S102 - our own constant
    return ns


class TestDiscovery:
    """The discover half of the probe script, fed fixture text instead of /proc."""

    def _charlie(self):
        """45 addresses, as on charlie: Docker bridges in 10.x and 172.x sort ahead of br0."""
        ifaces = {"lo": "127.0.0.1", "br0": "192.168.50.100", "tailscale1": "100.70.1.2"}
        ifaces.update({f"br-a{i}": f"10.{i}.0.1" for i in range(14)})
        ifaces.update({f"br-b{i}": f"172.{17 + i}.0.1" for i in range(15)})
        ifaces.update({f"br-c{i}": f"192.168.{100 + i}.1" for i in range(14)})
        return ifaces

    def test_the_lan_address_survives_many_docker_bridges(self, probe):
        tcp = TCP_HEADER + _tcp_line("0.0.0.0", 22, "0.0.0.0", 0, "0A")
        out = probe["candidates"](self._charlie(), ROUTE, tcp, "", ["172.99.0.1", "172.31.0.1"])
        hosts = {t["host"] for t in out["candidates"] if t["group"] == "host"}
        assert {"192.168.50.100", "100.70.1.2", "172.31.0.1"} <= hosts
        assert "172.99.0.1" not in hosts, "a first address that is not ours is not added"
        assert len(hosts) == probe["MAX_OWN"]
        assert len(out["addresses_left_out"]) == 45 - probe["MAX_OWN"]
        assert not hosts & set(out["addresses_left_out"])

    def test_the_default_gateway_comes_from_the_route_table(self, probe):
        out = probe["candidates"]({"eth0": "192.168.50.100"}, ROUTE, TCP_HEADER, "")
        gw = [t["port"] for t in out["candidates"] if t["host"] == "192.168.50.1"]
        assert gw == [80, 443, 22, 53]

    # tailscale1 on a custom range (Headscale): only the name gives it away.
    # tun9 in 100.64.0.0/10: only the address does.
    @pytest.mark.parametrize("ifaces", [{"tailscale1": "10.200.0.5"}, {"tun9": "100.70.1.2"}])
    def test_tailscale_by_interface_name_or_cgnat_address(self, probe, ifaces):
        out = probe["candidates"](dict(ifaces, eth0="192.168.50.100"), ROUTE, TCP_HEADER, "")
        assert {"100.100.100.100:53", "100.100.100.100:80"} <= {
            f"{t['host']}:{t['port']}" for t in out["candidates"] if t["group"] == "overlay"
        }

    def test_no_tailscale_no_overlay_targets(self, probe):
        out = probe["candidates"]({"eth0": "192.168.50.100"}, ROUTE, TCP_HEADER, "")
        assert not [t for t in out["candidates"] if t["group"] == "overlay"]

    def test_the_tailnet_peer_is_one_this_host_connected_to(self, probe):
        tcp = (
            TCP_HEADER
            + _tcp_line("0.0.0.0", 22, "0.0.0.0", 0, "0A")
            # A peer connected to our sshd: its port is ephemeral, not a service.
            + _tcp_line("100.70.1.2", 22, "100.90.0.9", 51234, "01")
            + _tcp_line("100.70.1.2", 41000, "100.80.3.4", 443, "01")
        )
        out = probe["candidates"]({"tailscale0": "100.70.1.2"}, ROUTE, tcp, "")
        peers = [f"{t['host']}:{t['port']}" for t in out["candidates"] if t["label"] == "tailnet peer"]
        assert peers == ["100.80.3.4:443"]

    def test_a_private_resolver_is_tried_on_a_port_besides_53(self, probe):
        out = probe["candidates"](
            {"eth0": "192.168.1.10"}, "Iface\n", TCP_HEADER, "nameserver 192.168.1.2\nnameserver 9.9.9.9\n"
        )
        ports = [t["port"] for t in out["candidates"] if t["host"] == "192.168.1.2"]
        assert ports == [80, 443, 22, 53]
        assert not [t for t in out["candidates"] if t["host"] == "9.9.9.9"]
        assert out["resolvers"] == ["192.168.1.2", "9.9.9.9"]

    def test_the_host_is_tried_on_the_ports_it_listens_on(self, probe):
        tcp = (
            TCP_HEADER
            + _tcp_line("0.0.0.0", 8080, "0.0.0.0", 0, "0A")
            + _tcp_line("0.0.0.0", 25, "0.0.0.0", 0, "0A")
            + _tcp_line("0.0.0.0", 21, "0.0.0.0", 0, "0A")
            + _tcp_line("0.0.0.0", 22, "0.0.0.0", 0, "0A")
            + _tcp_line("192.168.1.10", 9000, "0.0.0.0", 0, "0A")
            + _tcp_line("127.0.0.1", 5432, "0.0.0.0", 0, "0A")
        )
        out = probe["candidates"]({"eth0": "192.168.1.10"}, "Iface\n", tcp, "")
        host = [t["port"] for t in out["candidates"] if t["group"] == "host"]
        # sshd first, then ascending; an address-bound port always.
        assert host == [22, 21, 25, 8080, 9000]

    def test_a_dual_stack_listener_is_a_wildcard_ipv4_candidate(self, probe):
        """syncthing, node_exporter and dockerd metrics on alpha bind [::] only.

        A dual-stack socket accepts IPv4 too, so it is the host's own service on
        every IPv4 address. Loopback and real IPv6 listeners stay out of scope.
        """
        tcp = TCP_HEADER + _tcp_line("0.0.0.0", 3551, "0.0.0.0", 0, "0A")
        tcp6 = (
            TCP6_HEADER
            + _tcp6_line("::", 9100)
            + _tcp6_line("::", 22000)
            + _tcp6_line("::1", 631)
            + _tcp6_line("fd00::10", 8443)
            + _tcp6_line("::ffff:192.168.1.10", 7000)
        )
        assert 'read("/proc/net/tcp6")' in isolation_check.PROBE_SCRIPT
        out = probe["candidates"]({"eth0": "192.168.1.10"}, "Iface\n", tcp + tcp6, "")
        host = [(t["host"], t["port"]) for t in out["candidates"] if t["group"] == "host"]
        assert host == [
            ("192.168.1.10", 3551),
            ("192.168.1.10", 9100),
            ("192.168.1.10", 22000),
            ("192.168.1.10", 7000),
        ]
        assert not [t for t in out["candidates"] if ":" in t["host"]], "IPv6 targets stay out of scope"

    def test_dual_stack_listeners_are_not_crowded_out_on_alpha(self, probe):
        """alpha, read off the box: apcupsd 3551 on 0.0.0.0, wsdd 3702 and
        LLMNR 5355 bound per interface (they read 0.0.0.0 in /proc and answer
        on none of the other addresses), then syncthing, node_exporter and
        dockerd metrics on [::]. Three ports per address went to the first three."""
        tcp = TCP_HEADER + "".join(_tcp_line("0.0.0.0", p, "0.0.0.0", 0, "0A") for p in (3551, 3702, 5355))
        tcp6 = TCP6_HEADER + "".join(_tcp6_line("::", p) for p in (8384, 9100, 9323, 22000))
        out = probe["candidates"]({"docker0": "172.17.0.1"}, "Iface\n", tcp + tcp6, "")
        ports = {t["port"] for t in out["candidates"] if t["group"] == "host"}
        assert {9100, 9323} <= ports

    def test_well_known_ports_are_tried_first(self, probe):
        tcp = TCP_HEADER + "".join(_tcp_line("0.0.0.0", p, "0.0.0.0", 0, "0A") for p in (3551, 443, 21, 80))
        out = probe["candidates"]({"eth0": "192.168.1.10"}, "Iface\n", tcp, "")
        assert [t["port"] for t in out["candidates"] if t["group"] == "host"] == [80, 443, 21, 3551]


class TestTheHostRowNamesAKnownService:
    """One port per address is kept; it should be one a user recognises."""

    @pytest.mark.parametrize(
        ("ports", "chosen"),
        [((3551, 9100, 443, 22), 22), ((3551, 8080, 443, 80), 80), ((3551, 8080, 443), 443), ((9100, 3551), 3551)],
    )
    def test_keep_prefers_ssh_then_web(self, ports, chosen):
        cands = [
            {
                "group": "host",
                "host": "192.168.1.10",
                "port": p,
                "label": f"this host, port {p}",
                "via": "host",
                "ok": True,
            }
            for p in ports
        ]
        assert [t["port"] for t in isolation_check._keep(cands)] == [chosen]


class TestTheHostsTwoPaths:
    """The host has two paths in, and the control must offer both on every address."""

    # alpha, read off the box: sshd and the Unraid nginx bind the LAN and
    # tailnet addresses; the only wildcard listeners are docker-proxy.
    LAN, TAILNET = "192.168.50.110", "100.111.219.97"
    PUBLISHED = [("0.0.0.0", 1993), ("0.0.0.0", 2020), ("0.0.0.0", 2993)]

    def _tcp(self):
        lines = [_tcp_line("0.0.0.0", p, "0.0.0.0", 0, "0A") for _a, p in self.PUBLISHED]
        for addr in (self.LAN, self.TAILNET):
            lines += [_tcp_line(addr, p, "0.0.0.0", 0, "0A") for p in (22, 80, 443)]
        return TCP_HEADER + "".join(lines)

    def _host(self, probe, published=None):
        out = probe["candidates"](
            {"br0": self.LAN, "tailscale1": self.TAILNET, "docker0": "172.17.0.1"},
            ROUTE,
            self._tcp(),
            "",
            (),
            self.PUBLISHED if published is None else published,
        )
        return [t for t in out["candidates"] if t["group"] == "host"]

    def test_each_address_has_a_port_the_host_serves(self, probe):
        host = self._host(probe)
        for addr in (self.LAN, self.TAILNET):
            served = [t["port"] for t in host if t["host"] == addr and t["via"] == "host"]
            assert served == [22, 80, 443], addr

    def test_a_published_port_is_marked_forwarded_never_host(self, probe):
        host = self._host(probe)
        forwarded = {(t["host"], t["port"]) for t in host if t["via"] == "forwarded"}
        assert (self.LAN, 1993) in forwarded and (self.TAILNET, 1993) in forwarded
        assert not [t for t in host if t["via"] == "host" and t["port"] in (1993, 2020, 2993)]
        assert "forwarded to a container" in next(t for t in host if t["port"] == 1993)["label"]

    def test_with_every_candidate_answering_both_paths_are_kept(self, probe):
        kept = isolation_check._keep([dict(t, ok=True) for t in self._host(probe)])
        for addr in (self.LAN, self.TAILNET):
            ports = sorted(t["port"] for t in kept if t["host"] == addr)
            assert ports == [22, 1993], addr

    def test_a_port_published_on_one_address_only(self, probe):
        host = self._host(probe, published=[(self.LAN, 80)])
        via = {(t["host"], t["port"]): t["via"] for t in host}
        assert via[(self.LAN, 80)] == "forwarded"
        assert via[(self.TAILNET, 80)] == "host"

    def test_a_published_port_with_no_listener_is_still_tried(self, probe):
        """With userland-proxy off nothing listens, and the DNAT path is still there."""
        out = probe["candidates"]({"eth0": "192.168.1.10"}, "Iface\n", TCP_HEADER, "", (), [("", 8443)])
        assert [(t["port"], t["via"]) for t in out["candidates"] if t["group"] == "host"] == [(8443, "forwarded")]


FLEET_HARNESS = r"""
import {readFileSync} from 'node:fs';
const html = readFileSync('app/templates/fleet.html', 'utf8');
function extract(name) {
  const start = html.indexOf(`function ${name}(`);
  if (start < 0) throw new Error(`fleet.html no longer defines ${name}()`);
  let depth = 0;
  for (let j = html.indexOf('{', start); j < html.length; j++) {
    if (html[j] === '{') depth++;
    else if (html[j] === '}' && --depth === 0) return html.slice(start, j + 1);
  }
  throw new Error(`unbalanced braces reading ${name}()`);
}
const esc = s => String(s).replace(/[&<>"']/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'}[c]));
const _isolation = {};
let delays = [];
const loadFleet = () => {};
const CP = {api: (url, opts) => new Promise((_ok, fail) => {
  opts.signal.addEventListener('abort', () => fail(Object.assign(new Error('aborted'), {name: 'AbortError'})));
})};
const setTimeout = (fn, ms) => { delays.push(ms); Promise.resolve().then(fn); return 1; };
const clearTimeout = () => {};
const renderIsolation = eval('(' + extract('renderIsolation') + ')');
const checkIsolation = eval('(async ' + extract('checkIsolation') + ')');
const out = {};
for (const [k, r] of Object.entries(JSON.parse(process.argv[process.argv.length - 1]))) out[k] = renderIsolation(r);
await checkIsolation(7);
out.timedOut = _isolation[7];
out.delays = delays;
console.log(JSON.stringify(out));
"""


class TestTheFleetCardTellsTheTruth:
    """The real renderIsolation and checkIsolation from fleet.html, run in node."""

    def _render(self, reports):
        node = shutil.which("node")
        if node is None:
            pytest.skip("node is not installed")
        out = subprocess.run(
            [node, *NODE_T, "--input-type=module", "-e", FLEET_HARNESS, json.dumps(reports)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert out.returncode == 0, out.stderr
        return json.loads(out.stdout)

    def _isolated(self, dns_reachable):
        return {
            "status": "isolated",
            "checked_at": "2026-10-28T10:15:00Z",
            "groups": [
                {
                    "group": "overlay",
                    "label": "Overlay network",
                    "targets": [
                        {
                            "address": "100.100.100.100:53",
                            "label": "Tailscale DNS",
                            "reachable": dns_reachable,
                            "expected": dns_reachable,
                        },
                        {"address": "100.100.100.100:80", "label": "Tailscale status page", "reachable": False},
                    ],
                }
            ],
            "internet": {"address": "1.1.1.1:443", "reachable": True},
            "leftover_probes": [],
        }

    def test_isolated_with_dns_through_names_the_dns_line(self):
        out = self._render({"dns": self._isolated(True), "none": self._isolated(False)})
        assert "reached none" not in out["dns"]
        headline = out["dns"].split("Isolated over IPv4.")[1].split("</div>")[0]
        assert "100.100.100.100:53" in headline and "100.100.100.100:80" not in headline
        assert "reached none of the addresses below" in out["none"]

    def test_the_check_time_is_shown(self):
        out = self._render({"r": self._isolated(False)})
        assert "Checked" in out["r"]

    def test_a_probe_left_behind_is_shown(self):
        r = dict(self._isolated(False), leftover_probes=[isolation_check.EARNER_PROBE])
        out = self._render({"r": r})
        assert isolation_check.EARNER_PROBE in out["r"] and "docker rm -fv" in out["r"]

    def test_a_connect_the_earner_could_not_send_says_not_tested(self):
        """An earner with no IPv6 sends nothing: neither "blocked" nor the fence's "not caught" is true."""
        r = dict(
            self._isolated(False),
            groups=[
                {
                    "group": "host",
                    "label": "This host",
                    "targets": [
                        {"address": "192.168.1.5:22", "label": "ssh", "reachable": False},
                        {"address": "[fd77::1]:22", "label": "ula", "reachable": False, "untested": True},
                    ],
                }
            ],
            fence={
                "backend": "nft",
                "ranges": [
                    {"rule": "host", "range": "this host", "address": "172.18.0.1:9", "proven": True},
                    {
                        "rule": "ipv6-host",
                        "range": "this host over IPv6",
                        "address": "[fe80::1%eth0]:9",
                        "proven": False,
                        "optional": True,
                        "untested": True,
                    },
                    {"rule": "cgnat", "range": "100.64.0.0/10", "address": "100.127.255.254:9", "proven": False},
                ],
            },
        )
        html = self._render({"r": r})["r"]
        assert '192.168.1.5:22</span> <span class="iso-state">blocked' in html
        assert '[fd77::1]:22</span> <span class="iso-state">not tested' in html
        assert 'this host over IPv6</span> <span class="iso-state">not tested' in html
        assert '100.64.0.0/10</span> <span class="iso-state">not caught' in html, "a sent connect still says it"

    def test_the_browser_gives_up_a_little_after_the_proxy(self):
        out = self._render({})
        assert out["delays"] and 120_000 < out["delays"][0] <= 150_000
        assert out["timedOut"]["error"] and "aborted" not in out["timedOut"]["error"]
        assert out["timedOut"].get("checked_at")


@asynccontextmanager
async def _noop_lifespan(a):
    yield


class TestEndpoints:
    def test_the_worker_route_needs_the_fleet_key(self):
        worker_api.app.router.lifespan_context = _noop_lifespan
        client = TestClient(worker_api.app, raise_server_exceptions=False)
        with patch.object(isolation_check, "run") as run:
            resp = client.post("/api/isolation-check", headers={"Authorization": "Bearer nope"})
        assert resp.status_code == 401
        run.assert_not_called()

    def test_the_worker_route_runs_the_check(self):
        worker_api.app.router.lifespan_context = _noop_lifespan
        client = TestClient(worker_api.app, raise_server_exceptions=False)
        with patch.object(isolation_check, "run", return_value={"status": "isolated"}):
            resp = client.post("/api/isolation-check", headers={"Authorization": f"Bearer {worker_api.API_KEY}"})
        assert resp.status_code == 200 and resp.json() == {"status": "isolated"}

    def test_the_ui_route_is_owner_only(self):
        ui_app.router.lifespan_context = _noop_lifespan
        client = TestClient(ui_app, raise_server_exceptions=False)
        with (
            patch("app.main.auth.get_current_user", return_value={"uid": 2, "u": "w", "r": "writer"}),
            patch("app.main._proxy_to_worker", new_callable=AsyncMock) as proxy,
        ):
            resp = client.post("/api/workers/1/isolation-check")
        assert resp.status_code in (401, 403)
        proxy.assert_not_called()

    def test_the_ui_route_proxies_for_the_owner(self):
        ui_app.router.lifespan_context = _noop_lifespan
        client = TestClient(ui_app, raise_server_exceptions=False)
        with (
            patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "admin", "r": "owner"}),
            patch("app.main._proxy_to_worker", new_callable=AsyncMock, return_value={"status": "exposed"}) as proxy,
        ):
            resp = client.post("/api/workers/1/isolation-check")
        assert resp.status_code == 200 and resp.json() == {"status": "exposed"}
        assert proxy.call_args.args[:3] == (1, "POST", "/api/isolation-check")
        # Two probes of up to PROBE_TIMEOUT each; the proxy's 30 s default
        # would give up while the worker is still checking.
        assert proxy.call_args.kwargs["timeout"] >= 2 * isolation_check.PROBE_TIMEOUT

    def test_starting_the_check_is_not_a_get(self):
        """It starts containers; a lax session cookie rides a cross-site GET."""
        ui_app.router.lifespan_context = _noop_lifespan
        worker_api.app.router.lifespan_context = _noop_lifespan
        with (
            patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "admin", "r": "owner"}),
            patch("app.main._proxy_to_worker", new_callable=AsyncMock) as proxy,
            patch.object(isolation_check, "run") as run,
        ):
            ui = TestClient(ui_app, raise_server_exceptions=False).get("/api/workers/1/isolation-check")
            worker = TestClient(worker_api.app, raise_server_exceptions=False).get(
                "/api/isolation-check", headers={"Authorization": f"Bearer {worker_api.API_KEY}"}
            )
        assert ui.status_code == 405 and worker.status_code == 405
        proxy.assert_not_called()
        run.assert_not_called()

    @pytest.mark.parametrize(
        ("raised", "code", "error"),
        [
            (
                isolation_check.CheckBusy("An isolation check is already running on this worker."),
                409,
                "isolation_check_busy",
            ),
            (RuntimeError("Docker socket not available at /var/run/docker.sock"), 503, "isolation_check_unavailable"),
            (
                DockerException("Error while fetching server API version: /var/run/docker.sock"),
                503,
                "isolation_check_unavailable",
            ),
            (
                APIError("500 Server Error for http+docker://localhost/v1.47/containers/json"),
                503,
                "isolation_check_unavailable",
            ),
            (
                requests.exceptions.ReadTimeout("UnixHTTPConnectionPool: Read timed out"),
                503,
                "isolation_check_unavailable",
            ),
        ],
    )
    def test_busy_and_no_docker_reach_the_user(self, raised, code, error):
        worker_api.app.router.lifespan_context = _noop_lifespan
        client = TestClient(worker_api.app, raise_server_exceptions=False)
        with patch.object(isolation_check, "run", side_effect=raised):
            resp = client.post("/api/isolation-check", headers={"Authorization": f"Bearer {worker_api.API_KEY}"})
        assert resp.status_code == code
        detail = resp.json()["detail"]
        assert detail["error"] == error and "/var/run" not in detail["message"]
        # The UI proxy forwards this shape instead of "Worker request failed".
        forwarded = main_module._safe_worker_detail(resp)
        assert forwarded == {"error": error, "message": detail["message"]}


def test_mysterium_blackholes_cgnat_and_metadata_for_its_customers():
    """services/bandwidth/mysterium.yml: the node's default list leaves out both."""
    command = yaml.safe_load((ROOT / "services/bandwidth/mysterium.yml").read_text())["docker"]["command"]
    ranges = ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "127.0.0.0/8", "100.64.0.0/10", "169.254.0.0/16"]
    flag = "--firewall.protected.networks=" + ",".join(ranges)
    assert flag in command.split()
    assert command.index(flag) < command.index(" service "), "a global flag must come before `service`"


class TestTheChecksOwnClient:
    def test_every_docker_call_is_bounded(self):
        client = MagicMock()
        with patch.object(isolation_check.docker, "from_env", return_value=client) as from_env:
            assert isolation_check._client() is client
        assert from_env.call_args.kwargs["timeout"] == isolation_check.DOCKER_TIMEOUT
        # Well inside the UI proxy's 120 s, and below one probe's wait.
        assert isolation_check.DOCKER_TIMEOUT < isolation_check.PROBE_TIMEOUT

    def test_no_daemon_is_the_runtime_error_the_route_maps(self):
        with (
            patch.object(isolation_check.docker, "from_env", side_effect=DockerException("no socket")),
            pytest.raises(RuntimeError),
        ):
            isolation_check._client()

    def test_a_daemon_that_does_not_answer_the_ping_is_closed(self):
        client = MagicMock()
        client.ping.side_effect = requests.exceptions.ReadTimeout("slow")
        with (
            patch.object(isolation_check.docker, "from_env", return_value=client),
            pytest.raises(RuntimeError),
        ):
            isolation_check._client()
        client.close.assert_called_once()

    def test_run_closes_its_client(self):
        client = MagicMock()
        with (
            patch.object(isolation_check, "_client", return_value=client),
            patch.object(isolation_check, "_run", return_value={"status": "isolated"}),
        ):
            assert isolation_check.run() == {"status": "isolated"}
        client.close.assert_called_once()


@pytest.mark.parametrize(("docker_ok", "offered"), [(True, True), (False, False)])
def test_the_heartbeat_offers_the_check_only_with_docker(docker_ok, offered):
    """Without a socket the Fleet button could only ever fail with a 503."""
    sent = {}
    client = MagicMock()
    client.__aenter__ = AsyncMock(return_value=client)
    client.__aexit__ = AsyncMock(return_value=False)

    async def post(url, json=None, **kw):
        sent.update(json or {})
        raise RuntimeError("stop after the payload")

    client.post = post
    with (
        patch.object(worker_api, "_worker_key", "own"),
        patch.object(worker_api, "UI_URL", "http://ui:8080"),
        patch("app.worker_api.orchestrator.get_status", return_value=[]),
        patch("app.worker_api.orchestrator.docker_available", return_value=docker_ok),
        patch("app.worker_api.httpx.AsyncClient", return_value=client),
    ):
        # The post fails after capturing the payload; the heartbeat logs it.
        asyncio.run(worker_api._send_heartbeat())
    features = sent["system_info"]["features"]
    assert "instances" in features, "older UIs depend on it"
    assert ("isolation_check" in features) is offered


class TestTheReportSpeaksTheAskedLanguage:
    """The worker writes the report in the language the UI asks for.

    A group's name and the reason a check could not run are words of the
    report, so they come from the same catalog as the verdicts beside them.
    """

    SPANISH = {
        "isolation_check.group.lan": "Tu red local",
        "isolation_check.earner_reaches": "{label}: un generador llega a {address}.",
        "isolation_check.reason.no_own_container": "El worker no encuentra su propio contenedor.",
    }

    @pytest.fixture
    def spanish(self, tmp_path, monkeypatch):
        from app import i18n

        source = json.loads((ROOT / "app/i18n/en.json").read_text(encoding="utf-8"))
        (tmp_path / "en.json").write_text(json.dumps(source), encoding="utf-8")
        stamped = {k: {"text": v, "source": i18n.source_hash(source[k])} for k, v in self.SPANISH.items()}
        (tmp_path / "es.json").write_text(json.dumps(stamped, ensure_ascii=False), encoding="utf-8")
        monkeypatch.setattr(i18n, "DIR", tmp_path)
        i18n.reload()
        yield i18n
        i18n.reload()

    @staticmethod
    def _in(i18n, locale, fn, *args):
        def run():
            i18n.use(locale)
            return fn(*args)

        return contextvars.Context().run(run)

    def test_a_group_and_its_verdict_name_the_group_in_the_asked_language(self, spanish):
        fake = FakeDocker(_ok(GATEWAY), {"192.168.1.1:80": True, **INTERNET_OK})
        report = self._in(spanish, "es", _check, fake)
        assert report["groups"][0]["label"] == "Tu red local"
        assert report["findings"][0]["detail"] == "Tu red local: un generador llega a 192.168.1.1:80."

        fake = FakeDocker(_ok(GATEWAY), {"192.168.1.1:80": True, **INTERNET_OK})
        report = self._in(spanish, "en", _check, fake)
        assert report["groups"][0]["label"] == "Your LAN"
        assert report["findings"][0]["detail"] == "Your LAN: an earner reaches 192.168.1.1:80."

    def test_the_reason_it_could_not_test_is_in_the_asked_language(self, spanish):
        fake = FakeDocker(_ok(GATEWAY), INTERNET_OK)
        with patch.object(isolation_check.orchestrator, "_self_container", return_value=None):
            report = self._in(spanish, "es", isolation_check._run, fake)
        assert report["reason"] == "El worker no encuentra su propio contenedor."
