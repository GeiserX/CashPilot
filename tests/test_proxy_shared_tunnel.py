"""One shared tunnel per proxy on a worker (app/proxy_tunnel.py, docs/proxies.md).

These run the real module against a small in-memory Docker: containers have
labels, a status, a NetworkMode, a secret volume and a ready file, so a test
can follow every container through a deploy, a stop, a tunnel replacement or a
migration. What only a real daemon can prove (fail closed, the capture, RAM)
is in scripts/proxy_leak_test.sh, scripts/proxy_leak_test_tailscale.sh and
scripts/proxy_shared_tunnel_lab.sh.
"""

from __future__ import annotations

import asyncio
import contextlib
import copy
import errno
import io
import itertools
import json
import os
import re
import stat
import tarfile
import threading
import time
from datetime import UTC, datetime, timedelta
from typing import Any
from unittest.mock import AsyncMock, MagicMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402
import requests  # noqa: E402

pytest.importorskip("docker")

from docker.errors import APIError, NotFound  # noqa: E402
from fastapi.testclient import TestClient  # noqa: E402

from app import orchestrator, proxies, proxy_tunnel, worker_api  # noqa: E402
from app.constants import LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE  # noqa: E402

IMAGE = "drumsergio/cashpilot-tunnel:2.2.0"
NEW_IMAGE = "drumsergio/cashpilot-tunnel:2.3.0"
EXIT = {"ip": "93.184.215.14", "country": "DE"}
PASSWORD = "s3cr3t-p@ss"
NEW_PASSWORD = "n3w-pass"  # ggignore: fake test value, not a credential
_clock = itertools.count(1)
# The fixture makes time.sleep a no-op; a test that needs time to pass uses this.
_real_sleep = time.sleep


def _now() -> str:
    # Strictly increasing, so "started after" comparisons mean what they say.
    timestamp = datetime(2026, 11, 9, 10, tzinfo=UTC) + timedelta(microseconds=next(_clock))
    return timestamp.isoformat(timespec="microseconds").replace("+00:00", "Z")


def _volume_binds(volumes):
    """docker-py's volumes, a dict {source: {bind, mode}} or a list "source:dest:mode", as (source, {bind, mode})."""
    if isinstance(volumes, dict):
        return list(volumes.items())
    out = []
    for entry in volumes or []:
        source, dest, *mode = str(entry).split(":")
        out.append((source, {"bind": dest, "mode": mode[0] if mode else "rw"}))
    return out


class FakeContainer:
    def __init__(self, docker: FakeDocker, name: str, kw: dict[str, Any]):
        self._d = docker
        self.id = f"{next(docker.ids):012x}" + "0" * 52
        self.short_id = self.id[:12]
        self.name = name
        self.status = "created"
        self.labels = dict(kw.get("labels") or {})
        self.files: dict[str, str] = {}
        self.kw = kw
        created = (datetime.now(UTC) - timedelta(days=1)).isoformat().replace("+00:00", "Z")
        self.attrs = {
            "Created": created,
            "State": {"StartedAt": ""},
            "Config": {
                "Image": kw.get("image"),
                "Env": kw.get("environment") or [],
                "Labels": self.labels,
                "Cmd": kw.get("command"),
                "Hostname": kw.get("hostname") or self.id[:12],
            },
            "HostConfig": {
                "NetworkMode": kw.get("network_mode") or kw.get("network") or "bridge",
                "CapDrop": kw.get("cap_drop"),
                "CapAdd": kw.get("cap_add"),
                "SecurityOpt": kw.get("security_opt"),
                "Memory": kw.get("mem_limit") or 0,
                "RestartPolicy": dict(kw.get("restart_policy") or {"Name": "no"}),
                "Dns": kw.get("dns"),
                "Devices": [
                    {"PathOnHost": str(d).split(":")[0], "PathInContainer": str(d).split(":")[0]}
                    for d in kw.get("devices") or []
                ]
                or None,
            },
            "Mounts": [
                {
                    "Type": "bind" if n.startswith("/") else "volume",
                    ("Source" if n.startswith("/") else "Name"): n,
                    "Destination": d["bind"],
                    "RW": d["mode"] == "rw",
                }
                for n, d in _volume_binds(kw.get("volumes"))
            ],
        }
        self.starts = 0

    # --- lifecycle
    def _alive(self):
        if self.id not in self._d.by_id:
            raise NotFound(self.name)

    def reload(self):
        self._alive()
        real = self._d.by_id[self.id]
        if real is not self:
            # A model read earlier (copy.copy of the container): docker-py keeps
            # its name and status cached until reload.
            self.name, self.status = real.name, real.status

    def start(self):
        self._alive()
        if self.id in self._d.broken:
            raise APIError("500 Server Error: get: no such volume")
        joined = self.attrs["HostConfig"]["NetworkMode"]
        if joined.startswith("container:"):
            host = self._d.by_id.get(joined.removeprefix("container:"))
            # Docker refuses to start a container whose namespace holder is not running.
            if host is None or host.status != "running":
                raise RuntimeError(f"cannot join network of a non running container: {joined}")
        self.status = "running"
        self.starts += 1
        self._d.steps.append(("start", self.id))
        self.attrs["State"]["StartedAt"] = _now()

    def stop(self, timeout=None):
        self._alive()
        if self.status == "running":
            self.status = "exited"
            self._d.events.append(("stop", self.name))

    def restart(self, timeout=None):
        self.stop()
        self.start()

    def update(self, **_kw):
        # The shipped socket proxy refuses POST /containers/{id}/update on purpose
        # (docs/security-defaults.md, tests/test_socket_proxy.py).
        self._alive()
        self._d.updates.append(self.name)
        raise APIError("403 Client Error: Forbidden (request denied by socket proxy policy)")

    def remove(self, force=False, v=False):
        self._alive()
        del self._d.by_id[self.id]
        self._d.removals.append((self.name, v))
        self._d.events.append(("remove", self.name))

    def rename(self, name):
        self._alive()
        if any(c.name == name for c in self._d.by_id.values()):
            raise RuntimeError("409 Conflict: name in use")
        self.name = name

    # --- the tunnel's secret volume and ready file
    def put_archive(self, path, blob):
        if self.id in self._d.broken:
            # What Docker 29 answers for a container a daemon restart left
            # with a Binds entry that has no source.
            raise APIError(f'500 Server Error: /containers/{self.id}/archive ("get: no such volume")')
        with tarfile.open(fileobj=io.BytesIO(blob)) as tar:
            for m in tar.getmembers():
                self.files[m.name] = tar.extractfile(m).read().decode()
                self._d.steps.append((f"file {m.name}", self.id))
        return True

    def get_archive(self, path):
        if self.id in self._d.unreadable:
            # Docker mounts a container's volumes to read its files as it does
            # to write them, so a broken one refuses the read the same way.
            raise APIError(f'500 Server Error: /containers/{self.id}/archive ("get: no such volume")')
        name = path.rsplit("/", 1)[1]
        if name not in self.files:
            raise NotFound(path)
        data = self.files[name].encode()
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w") as tar:
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
        return iter([buf.getvalue()]), {}

    def exec_run(self, cmd, demux=False):
        if cmd[:2] == ["test", "-e"]:
            return (0 if cmd[2] in self.files else 1), b""
        if self.status == "running" and self.labels.get(LABEL_ROLE) == "tunnel" and self._d.ready(self):
            self._d.steps.append(("ready", self.id))
            return 0, json.dumps(EXIT).encode()
        return 1, b""

    def logs(self, tail=5):
        return b"tunnel log"


class FakeNetwork:
    def __init__(self, docker: FakeDocker, name: str, kw: dict[str, Any]):
        self._d = docker
        self.name = name
        self.id = f"net{next(docker.ids):061x}"
        self.kw = kw
        # Made now, as Docker stamps it: the sweep reads this age.
        created = datetime.now(UTC).isoformat().replace("+00:00", "Z")
        self.attrs = {"Name": name, "Labels": dict(kw.get("labels") or {}), "Created": created}

    def connect(self, container):
        if self.name not in self._d.networks.by_name:
            raise NotFound(self.name)
        address = "" if self._d.gate_gets_no_address else f"10.99.0.{len(self._d.networks.connected) + 2}"
        self._d.networks.connected.append((self.name, container.name))
        container.attrs.setdefault("NetworkSettings", {}).setdefault("Networks", {})[self.name] = {"IPAddress": address}

    def remove(self):
        if self._d.networks.by_name.pop(self.name, None) is None:
            raise NotFound(self.name)


class FakeNetworks:
    """docker-py's network manager: what an isolated tunnel's gate network needs."""

    def __init__(self, docker: FakeDocker):
        self._d = docker
        self.by_name: dict[str, FakeNetwork] = {}
        self.connected: list[tuple[str, str]] = []

    def get(self, name):
        if name not in self.by_name:
            raise NotFound(name)
        return self.by_name[name]

    def create(self, name, **kw):
        if name in self.by_name:
            raise APIError(f"409 Conflict: network {name} exists")
        net = self.by_name[name] = FakeNetwork(self._d, name, kw)
        return net

    def list(self, filters=None):
        keys = [f.partition("=")[0] for f in (filters or {}).get("label", [])]
        return [n for n in self.by_name.values() if all(k in n.attrs["Labels"] for k in keys)]


class FakeDocker:
    def __init__(self):
        self.ids = itertools.count(1)
        self.by_id: dict[str, FakeContainer] = {}
        self.events: list[tuple[str, str]] = []
        # Starts, ready reads that found an exit, and files written, by container id (a staged one is renamed).
        self.steps: list[tuple[str, str]] = []
        self.removals: list[tuple[str, bool]] = []  # (name, whether its volumes went too)
        self.broken_auth: set[str] = set()  # proxy_auth values whose tunnel never gets an exit
        self.broken: set[str] = set()  # container ids Docker can no longer write to or start
        self.unreadable: set[str] = set()  # container ids whose files Docker can no longer read
        self.updates: list[str] = []  # container updates asked for, every one refused
        self.gate_gets_no_address = False  # a gate network that hands out no address
        self.networks = FakeNetworks(self)
        self.containers = self
        self.images = self
        self.api = self

    # the low-level API, by ID
    def remove_container(self, container_id, force=False, v=False):
        if container_id not in self.by_id:
            raise NotFound(container_id)
        self.by_id[container_id].remove(force=force, v=v)

    # images
    def pull(self, image):
        return None

    # containers
    def ready(self, c: FakeContainer) -> bool:
        return c.files.get("proxy_auth", "") not in self.broken_auth

    def get(self, key):
        for c in self.by_id.values():
            if key in (c.id, c.name):
                return c
        raise NotFound(key)

    def list(self, all=False, filters=None):
        out = []
        for c in self.by_id.values():
            ok = True
            for f in (filters or {}).get("label", []):
                k, _, v = f.partition("=")
                if k not in c.labels or ("=" in f and c.labels[k] != v):
                    ok = False
            if ok and (all or c.status == "running"):
                out.append(c)
        return out

    def create(self, **kw):
        name = kw["name"]
        if any(c.name == name for c in self.by_id.values()):
            raise RuntimeError(f"409 Conflict: {name}")
        c = FakeContainer(self, name, kw)
        self.by_id[c.id] = c
        self.events.append(("create", name))
        return c

    # helpers for assertions
    def named(self, name) -> FakeContainer | None:
        return next((c for c in self.by_id.values() if c.name == name), None)

    def tunnels(self) -> list[FakeContainer]:
        return [c for c in self.by_id.values() if c.labels.get(LABEL_ROLE) == "tunnel"]


def _socks(**extra):
    return {"kind": "socks5", "host": "203.0.113.9", "port": 1080, "username": "u1", "password": PASSWORD, **extra}


def _tailscale(**extra):
    return {"kind": "tailscale", "auth_key": "tskey-auth-kTEST-0123456789", "exit_node": "exit-box", **extra}


def _fake_deploy_raw(docker: FakeDocker):
    """orchestrator.deploy_raw's contract: a container under the name is replaced, never lost.

    Past the deadline before anything changes, nothing does. Otherwise the old
    one is stopped and moved aside until the new one runs; a deadline passed
    meanwhile (a slow stop) or a failed create puts it back, stopped: an earner
    inside a tunnel's namespace is never started there (orchestrator._start_again).
    """

    def deploy_raw(
        *,
        slug,
        image,
        env,
        network_mode,
        labels,
        name,
        deadline=None,
        on_created=None,
        start_created=None,
        retire_replaced=None,
        cap_add=None,
        devices=None,
        volumes=None,
        **_kw,
    ):
        if deadline is not None:
            orchestrator._refuse_past(deadline, image)
        old = docker.named(name)
        was_running = old is not None and old.status == "running"
        if old is not None:
            old.stop()
            # As orchestrator._move_aside: a container already aside of the same
            # copy is taken for a leftover of an older deploy and removed.
            leftover = docker.named(f"{name}{orchestrator.REPLACED_SUFFIX}")
            if leftover is not None and leftover.id != old.id:
                leftover.remove(force=True, v=True)
            old.rename(f"{name}{orchestrator.REPLACED_SUFFIX}")
        all_labels = {**labels, LABEL_SERVICE: slug, LABEL_MANAGED: "true", "cashpilot.deployed-by": "worker"}
        c = None
        try:
            if deadline is not None:
                orchestrator._refuse_past(deadline, image)
            c = docker.create(
                image=image,
                name=name,
                environment=[f"{k}={v}" for k, v in env.items()],
                labels=all_labels,
                network_mode=network_mode,
                cap_drop=["ALL"],
                cap_add=cap_add,
                devices=devices,
                volumes=volumes,
                security_opt=["no-new-privileges:true"],
                restart_policy={"Name": "no"},
            )
            if on_created is not None:
                on_created(c.id)
            if start_created is None:
                c.start()
            else:
                start_created(c)
            if old is not None and retire_replaced is not None:
                retire_replaced(old, c)
        except Exception:
            # As orchestrator._roll_back: the one this deploy created goes by its ID first.
            if c is not None and c.id in docker.by_id:
                c.remove(force=True)
            if old is not None:
                old.rename(name)
                if was_running and not network_mode.startswith("container:"):
                    old.start()
            raise
        if old is not None and retire_replaced is None:
            # As orchestrator._remove_replaced: a refused removal leaves a leftover only.
            with contextlib.suppress(Exception):
                old.remove(force=True)
        return c.id

    return deploy_raw


@pytest.fixture
def docker(tmp_path):
    d = FakeDocker()
    real_wait = proxy_tunnel._wait_ready
    # No trip record a test before left unwritten (a patch would pass Python's limit of nested blocks below).
    proxy_tunnel._trips_unrecorded.clear()
    proxy_tunnel._pending_gate_stops.clear()
    getattr(proxy_tunnel, "_unread_trip_passes", {}).clear()
    with (
        # A tunnel with no exit is given up on in a fraction of a second here.
        patch.object(proxy_tunnel, "_wait_ready", lambda c, timeout=0.3: real_wait(c, timeout)),
        patch.object(orchestrator, "_get_client", return_value=d),
        patch.object(orchestrator, "deploy_raw", side_effect=_fake_deploy_raw(d)),
        # Docker's create answer, as orchestrator._create_container_id reads it: the ID only.
        patch.object(orchestrator, "_create_container_id", lambda client, kw: client.containers.create(**kw).id),
        patch.object(orchestrator, "container_network", return_value=None),
        patch.object(orchestrator, "_get_stop_timeout", return_value=1),
        patch.object(proxy_tunnel, "HELD_MARKER", str(tmp_path / ".proxied_held")),
        patch.object(proxy_tunnel, "TRIPPED_MARKER", str(tmp_path / ".proxied_tripped")),
        patch.object(proxy_tunnel, "FAILED_MARKER", str(tmp_path / ".proxied_failed")),
        patch.object(proxy_tunnel, "KEPT_MARKER", str(tmp_path / ".proxied_kept")),
        patch.object(proxy_tunnel, "NEW_MARKER", str(tmp_path / ".proxied_new")),
        patch.object(proxy_tunnel, "CONTAINER_MARKER", str(tmp_path / ".proxied_containers")),
        patch.object(proxy_tunnel, "CREATED_MARKER", str(tmp_path / ".proxied_created")),
        patch.object(proxy_tunnel, "MOVE_MARKER", str(tmp_path / ".proxied_moves")),
        patch.object(proxy_tunnel, "PROMOTION_MARKER", str(tmp_path / ".proxied_tunnel_promotions")),
        patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": IMAGE}),
        patch.object(proxy_tunnel.time, "sleep", lambda _s: None),
        patch.dict(proxy_tunnel._failed_gates, clear=True),
        patch.dict(proxy_tunnel._replace_failed, clear=True),
        patch.dict(proxy_tunnel._replace_waiting, clear=True),
    ):
        yield d


def _deploy(slug, proxy=None, proxy_id=3):
    return proxy_tunnel.deploy(
        slug, proxy_id, {"image": f"{slug}/{slug}:1", "env": {"K": slug}}, proxy or _socks(), None
    )


@pytest.mark.parametrize("routed", [False, True])
def test_worker_proxy_deploy_requires_the_approved_id_once(docker, tmp_path, routed):
    client = TestClient(worker_api.app)
    path = "/api/proxied/honeygain/3/deploy"
    body = {"earner": {"image": "honeygain/honeygain"}, "proxy": _socks(), "routed": routed}
    with (
        patch.object(worker_api.route_gate, "ROUTED_MARKER", str(tmp_path / ".routed")),
        patch.object(worker_api, "_verify_api_key"),
        patch.object(worker_api, "_validate_proxied"),
        patch.object(worker_api, "_own_egress_ip", AsyncMock(return_value=None)),
    ):
        first = client.post(path, json=body)
        assert first.status_code == 200, first.text
        original = first.json()["container_id"]
        assert client.get(path).json()["expected_container"] == original

        with patch.dict(os.environ, {"CASHPILOT_VERSION": "3.0.0"}):
            refused = client.post(path, json=body)
        assert refused.status_code == 409
        # A UI older than the checked deploy sends no expected_container and
        # shows only a plain-string 409 detail: it reads why, not "HTTP 409".
        assert refused.json()["detail"] == (
            "This worker runs CashPilot Club v3.0.0 and replaces an existing container only when the UI confirms "
            "which container it replaces, and this UI is too old to do that. Update the UI, then redeploy. "
            "Nothing was changed."
        )
        assert docker.named("cashpilot-honeygain-p3").id == original
        # The current UI always sends the field, and gets the structured refusal.
        new_ui = client.post(path, json={**body, "expected_container": "none"})
        assert new_ui.status_code == 409
        assert new_ui.json()["detail"]["error"] == "deploy_target_changed"
        assert new_ui.json()["detail"]["current_container"] == original
        assert docker.named("cashpilot-honeygain-p3").id == original

        body["expected_container"] = original
        approved = client.post(path, json=body)
        assert approved.status_code == 200, approved.text
        successor = approved.json()["container_id"]
        assert successor != original
        replay = client.post(path, json=body)
        assert replay.status_code == 409
        assert replay.json()["detail"]["current_container"] == successor
        assert docker.named("cashpilot-honeygain-p3").id == successor


def _place_in_staged(earner, tunnel):
    """Simulate a copy an older worker already moved into its staged tunnel."""
    earner.attrs["HostConfig"]["NetworkMode"] = f"container:{tunnel.id}"
    earner.status = "created"
    earner.starts = 0


def _member_ids(docker, tunnel):
    return sorted(
        c.name for c in docker.by_id.values() if c.attrs["HostConfig"]["NetworkMode"] == f"container:{tunnel.id}"
    )


# ---------------------------------------------------------------------------
# Deploy: one tunnel per proxy
# ---------------------------------------------------------------------------


class TestOneTunnelPerProxy:
    def test_a_second_copy_reuses_the_tunnel_and_touches_no_other_copy(self, docker):
        first = _deploy("honeygain")
        a = docker.named("cashpilot-honeygain-p3")
        a_starts = a.starts
        second = _deploy("earnfm")
        (tunnel,) = docker.tunnels()
        assert tunnel.name == "cashpilot-tunnel-p3"
        assert first["tunnel_id"] == second["tunnel_id"] == tunnel.id
        assert _member_ids(docker, tunnel) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3"]
        # The first copy was neither recreated nor restarted.
        assert docker.named("cashpilot-honeygain-p3") is a and a.starts == a_starts
        assert [e for e in docker.events if e[0] == "create" and "tunnel" in e[1]] == [
            ("create", "cashpilot-tunnel-p3-next")
        ]

    def test_seven_copies_one_tunnel_one_tailnet_device(self, docker):
        for slug in ("repocket", "earnfm", "packetstream", "traffmonetizer", "proxyrack", "proxybase", "proxylite"):
            _deploy(slug, _tailscale())
        (tunnel,) = docker.tunnels()
        assert len(_member_ids(docker, tunnel)) == 7
        # The tailnet host name names the proxy, not a copy.
        assert tunnel.files["hostname"] == "cashpilot-p3"
        assert tunnel.kw["hostname"] == "tunnel-p3"

    def test_two_proxies_get_two_tunnels(self, docker):
        _deploy("honeygain", proxy_id=3)
        _deploy("honeygain", proxy_id=4)
        assert sorted(t.name for t in docker.tunnels()) == ["cashpilot-tunnel-p3", "cashpilot-tunnel-p4"]

    def test_new_settings_restart_the_tunnel_in_place_and_recreate_no_copy(self, docker):
        # Earners keep their device id in their writable layer: a recreated copy
        # is a new device to its provider, so an edit must never recreate one.
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named("cashpilot-honeygain-p3")
        starts = earner.starts
        _deploy("earnfm", _socks(password=NEW_PASSWORD))
        assert docker.tunnels() == [tunnel] and tunnel.status == "running"
        assert tunnel.files["proxy_auth"] == f"u1:{NEW_PASSWORD}@"
        assert docker.named("cashpilot-honeygain-p3") is earner
        # Restarted into the tunnel's new namespace, not left in the old one.
        assert earner.status == "running" and earner.starts == starts + 1
        assert earner.attrs["State"]["StartedAt"] > tunnel.attrs["State"]["StartedAt"]
        assert _member_ids(docker, tunnel) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3"]
        # The new settings proved an exit in a throwaway tunnel first, which is gone.
        created = [n for op, n in docker.events if op == "create"]
        assert any(n.startswith("cashpilot-tunnel-test-") for n in created)
        assert [c.name for c in docker.by_id.values() if "tunnel-test" in c.name] == []
        assert ("create", "cashpilot-honeygain-p3-next") not in docker.events

    def test_new_settings_that_fail_in_the_tunnel_after_the_test_put_the_old_ones_back(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        docker.broken_auth.add(f"u1:{NEW_PASSWORD}@")
        with (
            patch.object(proxy_tunnel, "_prove"),
            pytest.raises(proxy_tunnel.ProxyTunnelError) as err,
        ):
            _deploy("earnfm", _socks(password=NEW_PASSWORD))
        assert NEW_PASSWORD not in str(err.value)
        assert docker.tunnels() == [tunnel] and tunnel.status == "running"
        assert tunnel.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", PASSWORD)
        assert docker.named("cashpilot-honeygain-p3").status == "running"

    @pytest.mark.parametrize(
        "error",
        [requests.exceptions.ConnectionError("socket proxy restarted"), APIError("daemon busy")],
        ids=["connection", "docker"],
    )
    def test_a_tunnel_that_cannot_be_read_while_it_starts_on_new_settings_gets_the_old_ones_back(self, docker, error):
        """The readiness wait ran outside the error translation: its failed read skipped the rollback."""
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        real = tunnel.reload
        raised = []

        def reload():
            real()
            if tunnel.status == "running" and tunnel.files.get("proxy_auth") == f"u1:{NEW_PASSWORD}@":
                raised.append(error)
                raise error

        tunnel.reload = reload
        with (
            patch.object(proxy_tunnel, "_prove"),
            pytest.raises(proxy_tunnel.ProxyTunnelError) as err,
        ):
            _deploy("earnfm", _socks(password=NEW_PASSWORD))
        tunnel.reload = real
        assert raised and NEW_PASSWORD not in str(err.value)
        assert tunnel.status == "running" and tunnel.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", PASSWORD)
        assert docker.named("cashpilot-honeygain-p3").status == "running"

    def test_a_new_tunnel_image_never_recreates_another_copy(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named("cashpilot-honeygain-p3")
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
            _deploy("earnfm")
            proxy_tunnel.stop("honeygain", 3)
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert docker.tunnels() == [tunnel] and tunnel.kw["image"] == IMAGE
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"
        assert _member_ids(docker, tunnel) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3"]

    def test_a_new_tunnel_image_is_taken_by_a_redeploy_with_no_other_copy(self, docker):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
            _deploy("honeygain")
        (tunnel,) = docker.tunnels()
        assert tunnel.id != old.id and tunnel.kw["image"] == NEW_IMAGE
        assert _member_ids(docker, tunnel) == ["cashpilot-honeygain-p3"]

    def test_an_earner_image_that_cannot_be_pulled_never_replaces_the_tunnel(self, docker):
        """A new tunnel image is taken by moving the copy into a new tunnel: never for a deploy that cannot finish."""
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named("cashpilot-honeygain-p3")
        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}),
            patch.object(docker, "pull", side_effect=APIError("manifest for honeygain/honeygain:1 unknown")),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        # The same containers: the copy's writable layer, and its device, are intact.
        assert docker.tunnels() == [tunnel] and tunnel.status == "running"
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_a_deadline_passed_while_the_old_copy_stops_keeps_it(self, docker):
        """The old copy stays until its replacement runs, so a slow stop past the deadline puts it back."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        real_stop = earner.stop

        def slow_stop(timeout=None):
            _real_sleep(1.2)
            real_stop(timeout)

        earner.stop = slow_stop
        with pytest.raises(orchestrator.ContainerRuntimeError):
            proxy_tunnel.deploy(
                "honeygain",
                3,
                {"image": "honeygain/honeygain:1", "env": {"K": "honeygain"}},
                _socks(),
                None,
                deadline=time.monotonic() + 1.0,
            )
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_a_redeploy_drops_the_volumes_the_old_earners_image_declared(self, docker):
        """As removing the old earner with its volumes did: the new copy starts on fresh ones, none is left behind."""
        _deploy("honeygain")
        anonymous, named = "ab" * 32, "cashpilot-data"
        docker.named("cashpilot-honeygain-p3").attrs["Mounts"] = [
            {"Type": "volume", "Name": anonymous, "Destination": "/data", "RW": True},
            {"Type": "volume", "Name": named, "Destination": "/keep", "RW": True},
        ]
        removed = []

        class Volumes:
            def get(self, name):
                return type("V", (), {"remove": lambda _self: removed.append(name)})()

        docker.volumes = Volumes()
        _deploy("honeygain")
        assert removed == [anonymous]

    def test_a_redeploy_of_a_legacy_pair_moves_it_into_the_shared_tunnel_and_drops_its_own(self, docker):
        legacy = _legacy_pair(docker, "honeygain", proxy=_socks())
        _deploy("honeygain")
        (tunnel,) = docker.tunnels()
        assert tunnel.id != legacy.id and docker.named(legacy.name) is None
        assert _member_ids(docker, tunnel) == ["cashpilot-honeygain-p3"]
        assert docker.named("cashpilot-honeygain-p3").status == "running"

    def test_a_failed_redeploy_of_a_legacy_pair_puts_the_pair_back_running(self, docker):
        legacy = _legacy_pair(docker, "honeygain", proxy=_socks())
        earner = docker.named("cashpilot-honeygain-p3")
        real_create = docker.create

        def refuse_the_earner(**kw):
            if kw["name"] == "cashpilot-honeygain-p3":
                raise APIError("500 Server Error: create failed")
            return real_create(**kw)

        with patch.object(docker, "create", side_effect=refuse_the_earner), pytest.raises(APIError):
            _deploy("honeygain")
        assert docker.tunnels() == [legacy] and legacy.status == "running"
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_a_failed_redeploy_starts_the_old_earner_only_once_its_tunnel_is_ready(self, docker):
        """A tunnel Docker restarted meanwhile may not have loaded its firewall yet: the earner waits for /run/ready."""
        legacy = _legacy_pair(docker, "honeygain", proxy=_socks())
        earner = docker.named("cashpilot-honeygain-p3")
        real_create = docker.create

        def refuse_the_earner(**kw):
            if kw["name"] == "cashpilot-honeygain-p3":
                # The legacy tunnel restarted and has not written /run/ready yet.
                legacy.files["proxy_auth"] = "restarting"
                docker.broken_auth.add("restarting")
                raise APIError("500 Server Error: create failed")
            return real_create(**kw)

        with patch.object(docker, "create", side_effect=refuse_the_earner), pytest.raises(APIError):
            _deploy("honeygain")
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "exited"
        proxy_tunnel.status()
        assert earner.status == "exited"
        # Ready again: the heartbeat starts it.
        docker.broken_auth.discard("restarting")
        proxy_tunnel.status()
        assert earner.status == "running"

    def test_a_failed_redeploy_of_a_stopped_copy_keeps_it_stopped(self, docker):
        """The deploy clears the stop before it begins; a failure puts it back, so the heartbeat never starts it."""
        _deploy("honeygain")
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}
        earner = docker.named("cashpilot-honeygain-p3")
        real_create = docker.create

        def refuse_the_earner(**kw):
            if kw["name"] == "cashpilot-honeygain-p3":
                raise APIError("500 Server Error: create failed")
            return real_create(**kw)

        with patch.object(docker, "create", side_effect=refuse_the_earner), pytest.raises(APIError):
            _deploy("honeygain")
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        proxy_tunnel.status()
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "exited"

    def test_control_a_failed_redeploy_of_a_running_copy_runs_it_again(self, docker):
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        real_create = docker.create

        def refuse_the_earner(**kw):
            if kw["name"] == "cashpilot-honeygain-p3":
                raise APIError("500 Server Error: create failed")
            return real_create(**kw)

        with patch.object(docker, "create", side_effect=refuse_the_earner), pytest.raises(APIError):
            _deploy("honeygain")
        assert "cashpilot-honeygain-p3" not in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_a_failed_redeploy_that_left_the_old_earner_aside_puts_it_back(self, docker):
        """deploy_raw keeps it aside when the failed container still holds the name; that one goes, so it comes back."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")

        def failed_and_left(*, slug, image, env, network_mode, labels, name, **_kw):
            earner.stop()
            earner.rename(f"{name}{orchestrator.REPLACED_SUFFIX}")
            created = docker.create(
                image=image, name=name, labels={**labels, LABEL_SERVICE: slug, LABEL_MANAGED: "true"}
            )
            _kw["on_created"](created.id)
            raise orchestrator.ContainerRuntimeError("start failed; the previous container is kept as -replaced")

        with (
            patch.object(orchestrator, "deploy_raw", side_effect=failed_and_left),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"
        assert docker.named("cashpilot-honeygain-p3-replaced") is None

    def test_a_failed_redeploy_of_a_stopped_copy_keeps_it_stopped_when_the_rename_back_fails(self, docker):
        """The stop is recorded again before anything else is tried, so a failed step cannot skip it."""
        _deploy("honeygain")
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}
        earner = docker.named("cashpilot-honeygain-p3")
        real_create, real_rename = docker.create, earner.rename
        refusals = iter(range(2))  # deploy_raw's rename back, then _put_old_back's

        def refuse_the_earner(**kw):
            if kw["name"] == "cashpilot-honeygain-p3":
                raise APIError("500 Server Error: create failed")
            return real_create(**kw)

        def flaky_rename(to):
            if to == "cashpilot-honeygain-p3" and next(refusals, None) is not None:
                raise APIError("500 Server Error: rename failed")
            real_rename(to)

        earner.rename = flaky_rename
        with patch.object(docker, "create", side_effect=refuse_the_earner), pytest.raises(APIError):
            _deploy("honeygain")
        assert earner.name.endswith(orchestrator.REPLACED_SUFFIX)
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        # The heartbeat gives it its name back, and leaves it stopped.
        proxy_tunnel.status()
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "exited"

    def test_a_failed_replacement_docker_will_not_remove_never_replaces_the_copy(self, docker):
        """deploy_raw keeps the old earner aside for this: it comes back, the container that failed never runs."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        refused = {"on": True}
        made = []

        def failed_and_stuck(*, slug, image, env, network_mode, labels, name, **_kw):
            earner.stop()
            earner.rename(f"{name}{orchestrator.REPLACED_SUFFIX}")
            new = docker.create(
                image=image,
                name=name,
                network_mode=network_mode,
                labels={**labels, LABEL_SERVICE: slug, LABEL_MANAGED: "true"},
            )
            _kw["on_created"](new.id)
            real_remove = new.remove

            def stuck_remove(force=False, v=False):
                if refused["on"]:
                    raise APIError("409 Client Error: removal of container is already in progress")
                real_remove(force=force, v=v)

            new.remove = stuck_remove
            made.append(new)
            raise orchestrator.ContainerRuntimeError("start failed; the previous container is kept as -replaced")

        with (
            patch.object(orchestrator, "deploy_raw", side_effect=failed_and_stuck),
            pytest.raises(orchestrator.ContainerRuntimeError),  # the deploy's own error, not the refused removal
        ):
            _deploy("honeygain")
        (new,) = made
        # While Docker refuses, neither is lost and the failed one is never started.
        proxy_tunnel.status()
        assert earner.id in docker.by_id and earner.status == "exited"
        assert new.status == "created"
        # Once it can, the failed one goes and the old earner is the copy again.
        refused["on"] = False
        proxy_tunnel.status()
        assert new.id not in docker.by_id
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_a_tunnel_that_cannot_start_costs_the_running_copies_nothing(self, docker):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        earner = docker.named("cashpilot-honeygain-p3")
        starts = (old.starts, earner.starts)
        docker.broken_auth.add("u1:wrong@")
        with pytest.raises(proxy_tunnel.ProxyTunnelError) as err:
            _deploy("earnfm", _socks(password="wrong"))
        assert "wrong" not in str(err.value)
        assert docker.tunnels() == [old] and old.status == "running"
        assert (
            old.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", PASSWORD) and (old.starts, earner.starts) == starts
        )
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"
        assert docker.named("cashpilot-earnfm-p3") is None

    def test_a_copy_that_fails_to_create_leaves_no_empty_tunnel(self, docker):
        with (
            patch.object(orchestrator, "deploy_raw", side_effect=RuntimeError("boom")),
            pytest.raises(RuntimeError),
        ):
            _deploy("honeygain")
        assert docker.tunnels() == []

    def test_a_copy_that_fails_to_create_keeps_a_tunnel_others_use(self, docker):
        _deploy("honeygain")
        with (
            patch.object(orchestrator, "deploy_raw", side_effect=RuntimeError("boom")),
            pytest.raises(RuntimeError),
        ):
            _deploy("earnfm")
        (tunnel,) = docker.tunnels()
        assert tunnel.status == "running"

    def test_a_redeploy_of_one_copy_replaces_only_its_earner(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        b = docker.named("cashpilot-earnfm-p3")
        old_a = docker.named("cashpilot-honeygain-p3")
        _deploy("honeygain")
        assert docker.named("cashpilot-honeygain-p3") is not old_a
        assert docker.named("cashpilot-earnfm-p3") is b and b.status == "running"
        assert len(docker.tunnels()) == 1

    def test_a_start_on_the_same_settings_leaves_the_running_tunnel_alone(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        tunnel = docker.named("cashpilot-tunnel-p3")
        # The box's address is a setting too (the leak guard reads it): recorded first.
        proxy_tunnel.start("honeygain", 3, _socks(), "192.0.2.1")
        starts = tunnel.starts
        proxy_tunnel.start("honeygain", 3, _socks(), "192.0.2.1")
        assert docker.named("cashpilot-tunnel-p3") is tunnel and tunnel.starts == starts

    def test_a_stale_staged_tunnel_is_replaced_but_never_a_stranger(self, docker):
        leftover = docker.create(
            name="cashpilot-tunnel-p3-next",
            image=IMAGE,
            labels={
                LABEL_MANAGED: "true",
                LABEL_ROLE: "tunnel",
                LABEL_SERVICE: proxy_tunnel.SHARED_SLUG,
                LABEL_PROXY: "3",
            },
        )
        _deploy("honeygain")
        assert leftover.id not in docker.by_id
        proxy_tunnel.remove("honeygain", 3)
        stranger = docker.create(name="cashpilot-tunnel-p3-next", image="x", labels={"foo": "bar"})
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="did not create"):
            _deploy("honeygain")
        assert stranger.id in docker.by_id

    def test_a_young_staged_tunnel_is_left_to_the_deploy_that_owns_it(self, docker):
        young = docker.create(
            name="cashpilot-tunnel-p3-next",
            image=IMAGE,
            labels={
                LABEL_MANAGED: "true",
                LABEL_ROLE: "tunnel",
                LABEL_SERVICE: proxy_tunnel.SHARED_SLUG,
                LABEL_PROXY: "3",
            },
        )
        young.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="may still be running"):
            _deploy("honeygain")
        assert young.id in docker.by_id

    def test_a_stranger_on_the_tunnel_name_is_refused(self, docker):
        docker.create(name="cashpilot-tunnel-p3", image="x", labels={"foo": "bar"})
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="did not create"):
            _deploy("honeygain")


# ---------------------------------------------------------------------------
# Stop, start, remove: the tunnel serves every copy that should run
# ---------------------------------------------------------------------------


class TestStopStartRemove:
    def test_stopping_one_copy_leaves_the_tunnel_and_the_others_running(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}
        tunnel = docker.named("cashpilot-tunnel-p3")
        assert tunnel.status == "running"
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        assert docker.named("cashpilot-honeygain-p3").status == "exited"
        assert proxy_tunnel.held() == {"cashpilot-honeygain-p3"}

    def test_stopping_the_last_copy_stops_the_tunnel(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        proxy_tunnel.stop("earnfm", 3)
        assert docker.named("cashpilot-tunnel-p3").status == "exited"
        assert ("stop", "cashpilot-tunnel-p3") in docker.events

    def test_a_second_stop_says_the_copy_was_not_running(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": False}

    def test_a_crashed_copy_beside_a_running_tunnel_counts_as_running_for_the_cap(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        docker.named("cashpilot-honeygain-p3").status = "exited"  # crashed, never stopped by the owner
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}

    def test_the_heartbeat_starts_no_held_copy_and_starts_a_crashed_one(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        _deploy("repocket")
        proxy_tunnel.stop("honeygain", 3)
        docker.named("cashpilot-earnfm-p3").status = "exited"  # a crash
        with patch.object(orchestrator, "_collect_stats_bulk", return_value={}):
            proxy_tunnel.status()
        assert docker.named("cashpilot-honeygain-p3").status == "exited"
        assert docker.named("cashpilot-earnfm-p3").status == "running"

    def test_a_stop_that_cannot_be_recorded_stops_nothing(self, docker, tmp_path):
        _deploy("honeygain")
        with (
            patch.object(proxy_tunnel, "HELD_MARKER", str(tmp_path / "no-such-dir" / "held")),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="Could not record"),
        ):
            proxy_tunnel.stop("honeygain", 3)
        assert docker.named("cashpilot-honeygain-p3").status == "running"

    def test_a_stop_that_fails_halfway_is_not_undone_by_the_heartbeat(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        earner = docker.named("cashpilot-honeygain-p3")

        def flaky(timeout=None):
            earner.status = "exited"
            raise RuntimeError("daemon timeout")

        earner.stop = flaky
        with pytest.raises(RuntimeError):
            proxy_tunnel.stop("honeygain", 3)
        with patch.object(orchestrator, "_collect_stats_bulk", return_value={}):
            proxy_tunnel.status()
        assert earner.status == "exited"

    def test_start_brings_the_tunnel_back_in_place_and_only_that_copy(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        proxy_tunnel.stop("earnfm", 3)
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.start("honeygain", 3, _socks(), None)
        # Same container, so the other copy's NetworkMode still points at it.
        assert docker.named("cashpilot-tunnel-p3") is tunnel and tunnel.status == "running"
        assert docker.named("cashpilot-honeygain-p3").status == "running"
        assert docker.named("cashpilot-earnfm-p3").status == "exited"
        assert proxy_tunnel.held() == {"cashpilot-earnfm-p3"}
        with patch.object(orchestrator, "_collect_stats_bulk", return_value={}):
            proxy_tunnel.status()
        assert docker.named("cashpilot-earnfm-p3").status == "exited"

    def test_start_with_an_edited_proxy_rewrites_a_stopped_tunnel(self, docker):
        _deploy("honeygain")
        proxy_tunnel.stop("honeygain", 3)
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD, port=2080), "192.0.2.1")
        assert docker.named("cashpilot-tunnel-p3") is tunnel
        assert tunnel.files["proxy_auth"] == f"u1:{NEW_PASSWORD}@" and tunnel.files["proxy_port"] == "2080"
        assert set(tunnel.files) == set(proxy_tunnel.SECRET_KEYS)
        assert tunnel.files["auth_key"] == "" and tunnel.files["own_ip"] == "192.0.2.1"

    def test_start_with_an_edited_proxy_while_others_run_keeps_every_container(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        tunnel = docker.named("cashpilot-tunnel-p3")
        before = {c.id for c in docker.by_id.values()}
        proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD), None)
        assert {c.id for c in docker.by_id.values()} == before
        assert tunnel.files["proxy_auth"] == f"u1:{NEW_PASSWORD}@"
        for slug in ("earnfm", "honeygain"):
            earner = docker.named(f"cashpilot-{slug}-p3")
            assert earner.status == "running"
            assert earner.attrs["State"]["StartedAt"] > tunnel.attrs["State"]["StartedAt"]

    def test_start_without_settings_uses_the_tunnel_as_it_is(self, docker):
        _deploy("honeygain")
        proxy_tunnel.stop("honeygain", 3)
        with patch.object(proxy_tunnel, "refresh_proxy_ip") as refresh:
            proxy_tunnel.start("honeygain", 3)
        refresh.assert_called_once()
        assert docker.named("cashpilot-honeygain-p3").status == "running"

    def test_a_tunnel_that_cannot_come_back_is_stopped_and_starts_no_earner(self, docker):
        _deploy("honeygain")
        proxy_tunnel.stop("honeygain", 3)
        docker.broken_auth.add("u1:wrong@")
        with pytest.raises(proxy_tunnel.ProxyTunnelError):
            proxy_tunnel.start("honeygain", 3, _socks(password="wrong"), None)
        assert docker.named("cashpilot-tunnel-p3").status == "exited"
        assert docker.named("cashpilot-honeygain-p3").status == "exited"

    def test_removing_one_copy_keeps_the_tunnel_for_the_others(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        assert proxy_tunnel.remove("honeygain", 3) == ["cashpilot-honeygain-p3"]
        assert docker.named("cashpilot-tunnel-p3").status == "running"
        assert proxy_tunnel.remove("earnfm", 3) == ["cashpilot-earnfm-p3", "cashpilot-tunnel-p3"]
        assert docker.tunnels() == []

    def test_removing_a_stopped_copy_drops_its_stop_record(self, docker):
        _deploy("honeygain")
        proxy_tunnel.stop("honeygain", 3)
        proxy_tunnel.remove("honeygain", 3)
        assert proxy_tunnel.held() == set()

    def test_remove_all_never_removes_a_tunnel_another_service_still_uses(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        assert proxy_tunnel.remove_all("honeygain") == ["cashpilot-honeygain-p3"]
        assert docker.named("cashpilot-tunnel-p3").status == "running"
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        assert proxy_tunnel.remove_all("earnfm") == ["cashpilot-earnfm-p3", "cashpilot-tunnel-p3"]

    def test_copies_of_one_proxy_take_turns(self, docker):
        lock = proxy_tunnel._deploy_lock(3)
        done = threading.Event()
        lock.acquire()
        try:
            with patch.object(proxy_tunnel, "_stop", side_effect=lambda *a: done.set()):
                t = threading.Thread(target=proxy_tunnel.stop, args=("other", 3))
                t.start()
                assert not done.wait(0.2), "a stop of another copy ran while the proxy's lock was held"
                lock.release()
                t.join(2)
            assert done.is_set()
        finally:
            if lock.locked():
                lock.release()


# ---------------------------------------------------------------------------
# Heartbeat, traffic and the cap
# ---------------------------------------------------------------------------


class TestHeartbeat:
    def test_a_reboot_starts_every_copy_that_should_run_only_once_the_tunnel_is_ready(self, docker):
        for slug in ("honeygain", "earnfm", "repocket"):
            _deploy(slug)
        proxy_tunnel.stop("repocket", 3)
        tunnel = docker.named("cashpilot-tunnel-p3")
        # A reboot: everything down, and Docker starts nothing (restart policy
        # "no" on the tunnel too): the heartbeat starts the tunnel, then the copies.
        for c in docker.by_id.values():
            c.status = "exited"
        docker.broken_auth.add(tunnel.files["proxy_auth"])  # not ready yet
        with patch.object(orchestrator, "_collect_stats_bulk", return_value={}):
            proxy_tunnel.status()
            assert tunnel.status == "running"
            assert {docker.named(f"cashpilot-{s}-p3").status for s in ("honeygain", "earnfm")} == {"exited"}
            docker.broken_auth.clear()
            proxy_tunnel.status()
        assert docker.named("cashpilot-honeygain-p3").status == "running"
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        assert docker.named("cashpilot-repocket-p3").status == "exited"

    def test_copies_left_in_an_old_namespace_are_restarted_into_the_new_one(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.restart()
        with patch.object(orchestrator, "_collect_stats_bulk", return_value={}):
            proxy_tunnel.status()
        for slug in ("honeygain", "earnfm"):
            assert docker.named(f"cashpilot-{slug}-p3").attrs["State"]["StartedAt"] > tunnel.attrs["State"]["StartedAt"]

    def test_status_reports_one_tunnel_for_every_copy_and_the_cap_counts_it_once(self, docker):
        for slug in ("honeygain", "earnfm", "repocket"):
            _deploy(slug)
        tunnel = docker.named("cashpilot-tunnel-p3")
        with patch.object(orchestrator, "_collect_stats_bulk", return_value={tunnel.id: (0.1, 5.0, 1000, 200)}):
            entries = proxy_tunnel.status()
        assert [e["slug"] for e in entries] == ["earnfm", "honeygain", "repocket"]
        assert {e["tunnel_container_id"] for e in entries} == {tunnel.short_id}
        assert all(e["tunnel_shared"] and e["exit_ip"] == EXIT["ip"] for e in entries)
        state, _ = proxies.account({}, {"cap_gb": 10}, 1, entries, 1000.0)
        assert state["used_bytes"] == 1200
        # The next reading counts only what moved since, once.
        with patch.object(orchestrator, "_collect_stats_bulk", return_value={tunnel.id: (0.1, 5.0, 1500, 300)}):
            entries = proxy_tunnel.status()
        state, _ = proxies.account(state, {"cap_gb": 10}, 1, entries, 1060.0)
        assert state["used_bytes"] == 1800

    def test_status_reads_the_ready_file_once_per_tunnel(self, docker):
        for slug in ("honeygain", "earnfm", "repocket"):
            _deploy(slug)
        tunnel = docker.named("cashpilot-tunnel-p3")
        calls = []
        real = tunnel.exec_run
        tunnel.exec_run = lambda *a, **kw: (calls.append(1), real(*a, **kw))[1]
        with patch.object(orchestrator, "_collect_stats_bulk", return_value={}):
            proxy_tunnel.status()
        assert len(calls) == 1

    def test_a_staged_tunnel_that_copies_live_in_is_never_swept(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.name = "cashpilot-tunnel-p3-next"  # a swap that failed after moving the copy
        assert proxy_tunnel.sweep_test_tunnels() == []
        assert tunnel.id in docker.by_id
        # The heartbeat finishes that change instead of sweeping it.
        with patch.object(orchestrator, "_collect_stats_bulk", return_value={}):
            proxy_tunnel.status()
        assert tunnel.id in docker.by_id and tunnel.name == "cashpilot-tunnel-p3"


# ---------------------------------------------------------------------------
# Moving the copies of an older worker (one tunnel each) into a shared tunnel
# ---------------------------------------------------------------------------


def _legacy_pair(docker, slug, proxy_id=3, *, proxy=None, running=True):
    proxy = proxy or _tailscale()
    tunnel = docker.create(
        name=proxy_tunnel.tunnel_name(slug, proxy_id),
        image=IMAGE,
        hostname=f"tunnel-{slug}-p{proxy_id}",
        labels={
            LABEL_MANAGED: "true",
            LABEL_ROLE: "tunnel",
            LABEL_SERVICE: slug,
            LABEL_PROXY: str(proxy_id),
            "cashpilot.deployed-by": "worker",
        },
    )
    tunnel.put_archive(
        proxy_tunnel.SECRET_DIR,
        proxy_tunnel._secret_tar(proxy_tunnel.secret_files(proxy, "192.0.2.1", f"{slug}-p{proxy_id}")),
    )
    tunnel.start()
    container_id = _fake_deploy_raw(docker)(
        slug=slug,
        image=f"{slug}/{slug}:1",
        env={"K": slug},
        network_mode=f"container:{tunnel.id}",
        labels={LABEL_PROXY: str(proxy_id)},
        name=proxy_tunnel.earner_name(slug, proxy_id),
    )
    proxy_tunnel._record_container(proxy_tunnel.earner_name(slug, proxy_id), container_id)
    if not running:
        tunnel.stop()
        docker.named(proxy_tunnel.earner_name(slug, proxy_id)).stop()
    return tunnel


class TestMigration:
    @pytest.mark.parametrize("retry", ["migration", "heartbeat"])
    def test_a_stopped_legacy_tunnel_is_retired_when_its_successor_recovers(self, docker, retry):
        original = _legacy_pair(docker, "honeygain")
        name = proxy_tunnel.earner_name("honeygain", 3)
        stop = original.stop

        def stop_before_failed_read(*args, **kwargs):
            stop(*args, **kwargs)
            docker.ready = lambda container: False

        with patch.object(original, "stop", stop_before_failed_read), patch.object(docker, "ready", docker.ready):
            proxy_tunnel.migrate_legacy()

        shared = docker.named(proxy_tunnel.shared_tunnel_name(3))
        clone = docker.named(name)
        assert original.status == "exited" and original.id in docker.by_id
        assert clone.status == "running" and proxy_tunnel._tunnel_id_of(clone) == shared.id

        if retry == "migration":
            assert proxy_tunnel.migrate_legacy() == []
        else:
            _heartbeat()

        assert original.id not in docker.by_id
        assert docker.named(name) is clone and clone.status == "running"

    def test_legacy_pairs_move_into_one_tunnel_with_the_settings_they_had(self, docker):
        for slug in ("honeygain", "earnfm", "repocket"):
            _legacy_pair(docker, slug)
        moved = proxy_tunnel.migrate_legacy()
        assert sorted(moved) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3", "cashpilot-repocket-p3"]
        (tunnel,) = docker.tunnels()
        assert tunnel.name == "cashpilot-tunnel-p3" and tunnel.labels[LABEL_SERVICE] == proxy_tunnel.SHARED_SLUG
        assert tunnel.files["auth_key"] == "tskey-auth-kTEST-0123456789" and tunnel.files["exit_node"] == "exit-box"
        assert tunnel.files["hostname"] == "cashpilot-p3"
        assert _member_ids(docker, tunnel) == sorted(moved)
        assert all(docker.named(n).status == "running" for n in moved)
        # A later start from the UI with the same proxy keeps this tunnel.
        assert tunnel.files["settings"] == proxy_tunnel.secret_files(_tailscale(), None, "p3")["settings"]

    def test_running_it_again_does_nothing(self, docker):
        for slug in ("honeygain", "earnfm"):
            _legacy_pair(docker, slug)
        proxy_tunnel.migrate_legacy()
        before = {c.id for c in docker.by_id.values()}
        assert proxy_tunnel.migrate_legacy() == []
        assert {c.id for c in docker.by_id.values()} == before

    def test_a_stopped_pair_stays_as_it_was_until_its_next_start(self, docker):
        _legacy_pair(docker, "honeygain")
        old = _legacy_pair(docker, "earnfm", running=False)
        earner = docker.named("cashpilot-earnfm-p3")
        proxy_tunnel.migrate_legacy()
        # Not moved and not held: whoever stopped it, nothing is decided for it.
        assert docker.named("cashpilot-tunnel-earnfm-p3") is old and old.status == "exited"
        assert docker.named("cashpilot-earnfm-p3") is earner and earner.status == "exited"
        assert proxy_tunnel.held() == set()
        _heartbeat()
        assert earner.status == "exited" and old.status == "exited"
        # Its next start moves it into the shared tunnel.
        proxy_tunnel.start("earnfm", 3, _tailscale(), None)
        shared = docker.named("cashpilot-tunnel-p3")
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        assert _member_ids(docker, shared) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3"]

    def test_a_pair_whose_tunnel_docker_could_not_start_moves_and_runs_again(self, docker):
        _legacy_pair(docker, "honeygain")
        dead = _legacy_pair(docker, "earnfm", running=False)
        # unless-stopped, so down only because Docker could not start it (not an owner stop).
        dead.attrs["State"]["Error"] = "get: no such volume"
        proxy_tunnel.migrate_legacy()
        assert proxy_tunnel.held() == set()
        _heartbeat()
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        (tunnel,) = docker.tunnels()
        assert _member_ids(docker, tunnel) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3"]

    def test_a_failed_tunnel_leaves_every_pair_as_it_was(self, docker):
        a = _legacy_pair(docker, "honeygain")
        b = _legacy_pair(docker, "earnfm")
        before = {c.id: c.status for c in docker.by_id.values()}
        with patch.object(proxy_tunnel, "start_sidecar", side_effect=proxy_tunnel.ProxyTunnelError("no exit")):
            assert proxy_tunnel.migrate_legacy() == []
        assert {c.id: c.status for c in docker.by_id.values()} == before
        assert {a.id, b.id} <= set(docker.by_id)

    def test_a_proxy_with_no_running_tunnel_waits_for_its_next_start(self, docker):
        _legacy_pair(docker, "honeygain", running=False)
        assert proxy_tunnel.migrate_legacy() == []
        assert len(docker.tunnels()) == 1
        # Its next start from the UI moves it.
        proxy_tunnel.start("honeygain", 3, _tailscale(), None)
        (tunnel,) = docker.tunnels()
        assert tunnel.name == "cashpilot-tunnel-p3"
        assert docker.named("cashpilot-honeygain-p3").status == "running"
        assert _member_ids(docker, tunnel) == ["cashpilot-honeygain-p3"]

    def test_a_legacy_pair_still_stops_tunnel_first_and_starts_without_settings(self, docker):
        tunnel = _legacy_pair(docker, "honeygain")
        order = []
        earner = docker.named("cashpilot-honeygain-p3")
        real_t, real_e = tunnel.stop, earner.stop
        tunnel.stop = lambda timeout=None: (order.append("tunnel"), real_t())
        earner.stop = lambda timeout=None: (order.append("earner"), real_e())
        proxy_tunnel.stop("honeygain", 3)
        assert order == ["tunnel", "earner"]
        with patch.object(proxy_tunnel, "refresh_proxy_ip"):
            proxy_tunnel.start("honeygain", 3)
        assert tunnel.status == "running" and earner.status == "running"
        assert docker.named("cashpilot-tunnel-p3") is None

    def test_status_reports_legacy_and_shared_copies_side_by_side(self, docker):
        _legacy_pair(docker, "honeygain", proxy_id=4)
        _deploy("earnfm", proxy_id=3)
        with patch.object(orchestrator, "_collect_stats_bulk", return_value={}):
            entries = {e["name"]: e for e in proxy_tunnel.status()}
        assert entries["cashpilot-honeygain-p4"]["tunnel_shared"] is False
        assert entries["cashpilot-earnfm-p3"]["tunnel_shared"] is True
        assert entries["cashpilot-honeygain-p4"]["exit_ip"] == EXIT["ip"]


class TestHeldMarker:
    def test_marker_round_trip(self, tmp_path):
        with patch.object(proxy_tunnel, "HELD_MARKER", str(tmp_path / "held")):
            proxy_tunnel._set_held("a", True, strict=True)
            proxy_tunnel._set_held("b", True, strict=True)
            proxy_tunnel._set_held("a", False)
            assert proxy_tunnel.held() == {"b"}
            assert (tmp_path / "held").read_text() == "b\n"


# ---------------------------------------------------------------------------
# A daemon restart, and moves that fail or that a worker dies in
# ---------------------------------------------------------------------------


def _heartbeat():
    with patch.object(orchestrator, "_collect_stats_bulk", return_value={}):
        return proxy_tunnel.status()


def _break_tunnel(docker, tunnel):
    """A daemon restart that left the tunnel unable to start (the Binds form)."""
    for c in docker.by_id.values():
        c.status = "exited"
    docker.broken.add(tunnel.id)
    docker.unreadable.add(tunnel.id)


@pytest.fixture
def detection_off(monkeypatch):
    """A worker that never knows its own address (CASHPILOT_EGRESS_DETECT=off): only then does a broken tunnel,
    whose recorded address Docker cannot read either, get replaced with none to compare (_carry_own_ip)."""
    monkeypatch.setenv("CASHPILOT_EGRESS_DETECT", "off")


@pytest.mark.usefixtures("detection_off")
class TestBrokenTunnel:
    def test_the_secret_volume_is_a_mount_not_a_bind_with_no_source(self, docker):
        kw = proxy_tunnel.sidecar_kwargs("cashpilot-tunnel-p3", proxy_tunnel.SHARED_SLUG, 3, None, "tunnel-p3")
        assert "volumes" not in kw
        (mount,) = kw["mounts"]
        assert mount["Type"] == "volume" and mount["Target"] == proxy_tunnel.SECRET_DIR
        assert mount.get("Source") in (None, "")

    def test_a_start_replaces_a_tunnel_docker_cannot_start_and_keeps_held_copies_stopped(self, docker):
        for slug in ("honeygain", "earnfm", "repocket"):
            _deploy(slug)
        proxy_tunnel.stop("repocket", 3)
        old = docker.named("cashpilot-tunnel-p3")
        held_copy = docker.named("cashpilot-repocket-p3")
        _break_tunnel(docker, old)
        proxy_tunnel.start("honeygain", 3, _socks(), None)
        tunnel = docker.named("cashpilot-tunnel-p3")
        assert tunnel.id != old.id and tunnel.name == "cashpilot-tunnel-p3" and tunnel.status == "running"
        assert _member_ids(docker, tunnel) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3"]
        moved = docker.named("cashpilot-honeygain-p3")
        assert moved.status == "running"
        # Recreated from what Docker recorded, hardening included.
        assert moved.kw["image"] == "honeygain/honeygain:1"
        assert moved.kw["environment"] == ["K=honeygain", "NVIDIA_VISIBLE_DEVICES=void"]
        assert moved.kw["cap_drop"] == ["ALL"] and moved.kw["privileged"] is False
        assert moved.kw["restart_policy"] == {"Name": "no"} and moved.labels[LABEL_PROXY] == "3"
        _heartbeat()
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        assert docker.named("cashpilot-repocket-p3").status != "running"
        assert proxy_tunnel.held() == {"cashpilot-repocket-p3"}
        assert docker.named(held_copy.name) is held_copy
        assert _member_ids(docker, old) == [held_copy.name]
        proxy_tunnel.start("repocket", 3, None, None)
        assert old.id not in docker.by_id
        assert held_copy.id not in docker.by_id

    def test_a_redeploy_replaces_a_tunnel_docker_cannot_start(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        old = docker.named("cashpilot-tunnel-p3")
        _break_tunnel(docker, old)
        _deploy("earnfm")
        (tunnel,) = docker.tunnels()
        assert tunnel.id != old.id
        assert _member_ids(docker, tunnel) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3"]


def _three_copies_on_a_broken_tunnel(docker):
    for slug in ("m1", "m2", "m3"):
        _deploy(slug)
    old = docker.named("cashpilot-tunnel-p3")
    old.stop()
    docker.broken.add(old.id)
    docker.unreadable.add(old.id)
    return old


def _rename_fails_for(name, exc):
    real = FakeContainer.rename

    def rename(self, new):
        if new == name and self.name.endswith("-next"):
            raise exc
        return real(self, new)

    return patch.object(FakeContainer, "rename", rename)


@pytest.mark.usefixtures("detection_off")
class TestMoves:
    def test_a_worker_that_dies_mid_move_loses_no_copy(self, docker):
        _three_copies_on_a_broken_tunnel(docker)
        with _rename_fails_for("cashpilot-m3-p3", SystemExit("worker killed")), pytest.raises(SystemExit):
            proxy_tunnel.start("m1", 3, _socks(), None)
        names = {c.name for c in docker.by_id.values()}
        # Nothing of m3 was removed: its container is aside, its clone staged.
        assert {"cashpilot-m3-p3-moving", "cashpilot-m3-p3-next"} <= names
        # The next heartbeat (the change is past its timeout) puts it all together.
        _heartbeat()
        (tunnel,) = docker.tunnels()
        assert tunnel.name == "cashpilot-tunnel-p3"
        assert _member_ids(docker, tunnel) == ["cashpilot-m1-p3", "cashpilot-m2-p3", "cashpilot-m3-p3"]
        assert not [c.name for c in docker.by_id.values() if c.name.endswith(("-next", "-moving"))]
        _heartbeat()
        assert {docker.named(f"cashpilot-{s}-p3").status for s in ("m1", "m2", "m3")} == {"running"}

    def test_a_young_half_move_holds_the_staged_tunnel_until_it_is_settled(self, docker):
        # Right after a worker restart the clone is young: recover_moves leaves
        # it, and the staged tunnel must wait too, or the copy's container aside
        # would be cloned as if it were a copy of its own.
        _three_copies_on_a_broken_tunnel(docker)
        with _rename_fails_for("cashpilot-m3-p3", SystemExit("worker killed")), pytest.raises(SystemExit):
            proxy_tunnel.start("m1", 3, _socks(), None)
        clone = docker.named("cashpilot-m3-p3-next")
        clone.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")
        before = sorted(c.name for c in docker.by_id.values())
        _heartbeat()
        assert sorted(c.name for c in docker.by_id.values()) == before
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="still being moved"):
            proxy_tunnel.start("m1", 3, _socks(), None)
        clone.attrs["Created"] = (datetime.now(UTC) - timedelta(hours=1)).isoformat().replace("+00:00", "Z")
        _heartbeat()
        (tunnel,) = docker.tunnels()
        assert tunnel.name == "cashpilot-tunnel-p3"
        assert _member_ids(docker, tunnel) == ["cashpilot-m1-p3", "cashpilot-m2-p3", "cashpilot-m3-p3"]

    def test_recover_moves_reads_the_stale_age_when_it_runs(self, docker):
        _deploy("a")
        a = docker.named("cashpilot-a-p3")
        a.rename("cashpilot-a-p3-moving")
        clone = docker.create(name="cashpilot-a-p3-next", image="a/a:1", labels=dict(a.labels))
        clone.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, "cashpilot-a-p3", a.id, clone.id)
        with patch.object(proxy_tunnel, "STAGED_STALE_SECONDS", 0):
            assert proxy_tunnel.recover_moves() == ["restored cashpilot-a-p3"]

    def test_a_failed_move_puts_the_copy_back_and_leaves_nothing_in_the_way(self, docker):
        old = _three_copies_on_a_broken_tunnel(docker)
        original = docker.named("cashpilot-m3-p3")
        with _rename_fails_for("cashpilot-m3-p3", RuntimeError("daemon timeout")), pytest.raises(RuntimeError):
            proxy_tunnel.start("m1", 3, _socks(), None)
        assert docker.named(original.name) is original
        assert _member_ids(docker, old) == [original.name]
        assert _member_ids(docker, docker.named("cashpilot-tunnel-p3")) == ["cashpilot-m1-p3", "cashpilot-m2-p3"]
        _heartbeat()
        (tunnel,) = docker.tunnels()
        assert _member_ids(docker, tunnel) == ["cashpilot-m1-p3", "cashpilot-m2-p3", "cashpilot-m3-p3"]

    def test_recover_moves_settles_each_half_done_state(self, docker):
        _deploy("a")
        _deploy("b")
        _deploy("c")
        tunnel = docker.named("cashpilot-tunnel-p3")
        # a: the clone holds the name, the original is still aside.
        a = docker.named("cashpilot-a-p3")
        twin = docker.create(
            name="cashpilot-a-p3-moving", image="a/a:1", labels=dict(a.labels), network_mode=f"container:{tunnel.id}"
        )
        # b: aside, with a half-made clone and the name free.
        b = docker.named("cashpilot-b-p3")
        b.rename("cashpilot-b-p3-moving")
        b_clone = docker.create(
            name="cashpilot-b-p3-next", image="b/b:1", labels=dict(b.labels), network_mode=f"container:{tunnel.id}"
        )
        # c: only a clone, the name free.
        c = docker.named("cashpilot-c-p3")
        c.rename("cashpilot-c-p3-next")
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, "cashpilot-a-p3", twin.id, a.id)
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, "cashpilot-b-p3", b.id, b_clone.id)
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, "cashpilot-c-p3", "gone", c.id)
        assert sorted(proxy_tunnel.recover_moves()) == [
            "finished cashpilot-c-p3",
            "removed cashpilot-a-p3-moving",
            "restored cashpilot-b-p3",
        ]
        assert twin.id not in docker.by_id
        assert docker.named("cashpilot-b-p3") is b and docker.named("cashpilot-c-p3") is c
        assert not [x.name for x in docker.by_id.values() if x.name.endswith(("-next", "-moving"))]

    def test_a_young_clone_belongs_to_a_move_still_running(self, docker):
        _deploy("a")
        a = docker.named("cashpilot-a-p3")
        a.rename("cashpilot-a-p3-moving")
        clone = docker.create(name="cashpilot-a-p3-next", image="a/a:1", labels=dict(a.labels))
        clone.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")
        assert proxy_tunnel.recover_moves() == []
        assert clone.id in docker.by_id and a.name == "cashpilot-a-p3-moving"

    def test_the_heartbeat_never_sweeps_a_staged_tunnel_only_a_staged_copy_lives_in(self, docker):
        _deploy("m1")
        tunnel = docker.named("cashpilot-tunnel-p3")
        staged = docker.create(
            name="cashpilot-tunnel-p3-next",
            image=IMAGE,
            labels={
                LABEL_MANAGED: "true",
                LABEL_ROLE: "tunnel",
                LABEL_SERVICE: proxy_tunnel.SHARED_SLUG,
                LABEL_PROXY: "3",
            },
        )
        staged.start()
        m2 = docker.create(
            name="cashpilot-m2-p3-next",
            image="m2/m2:1",
            labels={LABEL_MANAGED: "true", LABEL_SERVICE: "m2", LABEL_PROXY: "3"},
            network_mode=f"container:{staged.id}",
        )
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, "cashpilot-m2-p3", "gone", m2.id)
        _heartbeat()
        assert m2.id in docker.by_id and m2.name == "cashpilot-m2-p3"
        # The change was finished instead: every copy in one tunnel, under its name.
        (only,) = docker.tunnels()
        assert only is staged and staged.name == "cashpilot-tunnel-p3" and tunnel.id not in docker.by_id
        assert _member_ids(docker, staged) == ["cashpilot-m1-p3", "cashpilot-m2-p3"]


# ---------------------------------------------------------------------------
# Stops, starts and removals against the heartbeat (review fixes)
# ---------------------------------------------------------------------------


class TestStopsAgainstTheHeartbeat:
    def test_an_unreadable_stop_marker_starts_no_copy(self, docker, tmp_path):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        unreadable = tmp_path / "marker-is-a-dir"
        unreadable.mkdir()
        with patch.object(proxy_tunnel, "HELD_MARKER", str(unreadable)):
            _heartbeat()
        assert docker.named("cashpilot-honeygain-p3").status == "exited"

    def test_a_stop_with_an_unreadable_marker_stops_nothing(self, docker, tmp_path):
        _deploy("honeygain")
        unreadable = tmp_path / "marker-is-a-dir"
        unreadable.mkdir()
        with (
            patch.object(proxy_tunnel, "HELD_MARKER", str(unreadable)),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="Could not read which copies are stopped"),
        ):
            proxy_tunnel.stop("honeygain", 3)
        assert docker.named("cashpilot-honeygain-p3").status == "running"

    def test_a_start_that_cannot_clear_its_stop_starts_nothing(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        with (
            patch.object(proxy_tunnel.os, "replace", side_effect=OSError("read-only file system")),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="is no longer stopped"),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert docker.named("cashpilot-honeygain-p3").status == "exited"
        assert proxy_tunnel.held() == {"cashpilot-honeygain-p3"}

    def test_a_deploy_that_cannot_clear_its_stop_changes_nothing(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        old = docker.named("cashpilot-honeygain-p3")
        with (
            patch.object(proxy_tunnel.os, "replace", side_effect=OSError("read-only file system")),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="was stopped .*left as it was"),
        ):
            _deploy("honeygain")
        assert docker.named("cashpilot-honeygain-p3") is old and old.status == "exited"
        assert proxy_tunnel.held() == {"cashpilot-honeygain-p3"}

    def test_the_heartbeat_leaves_a_copy_alone_while_its_proxy_is_locked(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        docker.named("cashpilot-earnfm-p3").status = "exited"  # a crash
        lock = proxy_tunnel._deploy_lock(3)
        with lock:
            _heartbeat()
        assert docker.named("cashpilot-earnfm-p3").status == "exited"
        _heartbeat()
        assert docker.named("cashpilot-earnfm-p3").status == "running"

    def test_a_stop_made_while_the_heartbeat_decides_is_not_undone(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        docker.named("cashpilot-earnfm-p3").status = "exited"  # a crash, then the owner stops it
        real = proxy_tunnel.earner_action
        stopped: list[bool] = []

        def decide_then_stop(earner, sidecar, ready):
            action = real(earner, sidecar, ready)
            if earner.name == "cashpilot-earnfm-p3" and not stopped:
                stopped.append(proxy_tunnel.stop("earnfm", 3)["was_running"])
            return action

        with patch.object(proxy_tunnel, "earner_action", side_effect=decide_then_stop):
            _heartbeat()
        assert stopped == [True]
        assert docker.named("cashpilot-earnfm-p3").status == "exited"


class TestStartAndRemoveReconcile:
    def test_a_start_recreates_a_copy_whose_tunnel_is_gone_inside_the_shared_tunnel(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        old = docker.named("cashpilot-honeygain-p3")
        old.attrs["HostConfig"]["NetworkMode"] = f"container:{'f' * 64}"  # a tunnel that no longer exists
        proxy_tunnel.start("honeygain", 3, _socks(), None)
        tunnel = docker.named("cashpilot-tunnel-p3")
        copy = docker.named("cashpilot-honeygain-p3")
        assert copy.id != old.id and old.id not in docker.by_id
        assert copy.status == "running"
        assert _member_ids(docker, tunnel) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3"]

    def test_remove_all_waits_for_the_proxys_lock(self, docker):
        _deploy("honeygain")
        lock = proxy_tunnel._deploy_lock(3)
        result: list[list[str]] = []
        with lock:
            worker = threading.Thread(target=lambda: result.append(proxy_tunnel.remove_all("honeygain")))
            worker.start()
            worker.join(0.3)
            # A move or a migration of this proxy holds the lock: nothing is removed under it.
            assert docker.named("cashpilot-honeygain-p3") is not None
        worker.join(5)
        assert result == [["cashpilot-honeygain-p3", "cashpilot-tunnel-p3"]]


class TestEditsAndMovesSecondReview:
    def test_a_moved_copy_gets_no_nvidia_devices(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        old = docker.named("cashpilot-honeygain-p3")
        old.attrs["Config"]["Env"] = ["K=value", "NVIDIA_VISIBLE_DEVICES=all"]
        clone = proxy_tunnel._clone_into(docker, old, tunnel)
        assert clone.attrs["Config"]["Env"] == ["K=value", "NVIDIA_VISIBLE_DEVICES=void"]

    def test_a_copy_with_device_requests_is_not_moved(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        old = docker.named("cashpilot-honeygain-p3")
        old.attrs["HostConfig"]["DeviceRequests"] = [{"Driver": "nvidia", "Capabilities": [["gpu"]]}]
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="device requests"):
            proxy_tunnel._clone_into(docker, old, tunnel)
        assert docker.named(old.name) is old and old.status == "running"

    def test_no_clone_is_made_while_a_downgrade_runs(self, docker):
        # A clone a refused move record leaves behind, if its removal fails,
        # would block this copy's next Start: none is made at all.
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        member = docker.named("cashpilot-honeygain-p3")
        created = []
        create = orchestrator._create_container_id
        with (
            # patch.object, not monkeypatch: the docker fixture patches it too, and ends first.
            patch.object(orchestrator, "_create_container_id", lambda *a, **k: created.append(1) or create(*a, **k)),
            patch.object(proxy_tunnel, "_downgrade", (time.monotonic(), False)),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="older version"),
        ):
            proxy_tunnel._clone_into(docker, member, tunnel)
        assert created == []
        assert docker.named("cashpilot-honeygain-p3") is member and member.status == "running"

    def test_a_clone_is_not_stranded_by_docker_failing_after_it_was_made(self, docker):
        # Asked once, before the clone: a lookup that fails at the record, with a
        # removal that fails too, would leave a -next clone no record names.
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        member = docker.named("cashpilot-honeygain-p3")
        with patch.object(proxy_tunnel, "_downgrade_running", side_effect=[False, None]) as asked:
            clone = proxy_tunnel._clone_into(docker, member, tunnel)
        assert asked.call_count == 1
        assert docker.named("cashpilot-honeygain-p3") is clone

    @pytest.mark.parametrize("left", ["backup", "staged"])
    def test_a_replacement_left_unfinished_refuses_a_downgrade(self, docker, left):
        # Promoted with copies still in the old tunnel (or moved into a staged
        # one): no record and no lock say so, and 3.4.0 cannot finish it.
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        final = proxy_tunnel.shared_tunnel_name(3)
        with patch.object(proxy_tunnel, "_downgrade", None):
            assert proxy_tunnel.hold_changes_for_downgrade() == []  # control: a finished one holds
            proxy_tunnel.downgrade_started(False)
            tunnel.rename(
                proxy_tunnel._replacement_backup_name(final, tunnel)
                if left == "backup"
                else final + proxy_tunnel.STAGED_SUFFIX
            )
            assert proxy_tunnel.hold_changes_for_downgrade() == [final]
            assert proxy_tunnel._downgrade is None
            # Control: the same name with no copies left in it is nothing half done.
            earner = docker.named("cashpilot-honeygain-p3")
            earner.attrs["HostConfig"]["NetworkMode"] = "container:" + "0" * 64
            assert proxy_tunnel.hold_changes_for_downgrade() == []
            proxy_tunnel.downgrade_started(False)

    def test_tunnels_docker_cannot_list_refuse_a_downgrade(self, docker):
        with (
            patch.object(proxy_tunnel, "_downgrade", None),
            patch.object(docker.containers, "list", side_effect=RuntimeError("docker did not answer")),
        ):
            assert proxy_tunnel.hold_changes_for_downgrade()
            assert proxy_tunnel._downgrade is None

    def test_a_copy_that_does_not_stop_is_not_moved(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        member = docker.named("cashpilot-honeygain-p3")
        member.stop = lambda timeout=None: None  # Docker answers, but it keeps running
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="did not stop"):
            proxy_tunnel._clone_into(docker, member, tunnel)
        assert docker.named("cashpilot-honeygain-p3") is member and member.status == "running"
        assert not [c.name for c in docker.by_id.values() if c.name.endswith(("-next", "-moving"))]

    def test_an_edit_whose_old_settings_cannot_be_read_changes_nothing(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        real = tunnel.get_archive

        def flaky(path):
            if path.endswith("/proxy_port"):
                raise APIError("500 Server Error: daemon busy")
            return real(path)

        tunnel.get_archive = flaky
        with (
            patch.object(proxy_tunnel, "_prove"),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="Could not read the tunnel's current settings"),
        ):
            _deploy("earnfm", _socks(password=NEW_PASSWORD))
        assert tunnel.status == "running" and ("stop", "cashpilot-tunnel-p3") not in docker.events
        assert tunnel.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", PASSWORD)

    def test_a_rolled_back_edit_restarts_the_copies_inside_the_tunnel(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named("cashpilot-honeygain-p3")
        docker.broken_auth.add(f"u1:{NEW_PASSWORD}@")
        with patch.object(proxy_tunnel, "_prove"), pytest.raises(proxy_tunnel.ProxyTunnelError):
            _deploy("earnfm", _socks(password=NEW_PASSWORD))
        # Back on the old settings, and the copy restarted into the tunnel's new namespace.
        assert earner.status == "running"
        assert earner.attrs["State"]["StartedAt"] > tunnel.attrs["State"]["StartedAt"]

    def test_a_failed_edit_keeps_the_old_password_out_of_the_tunnel_log(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.logs = lambda tail=5: f"tun2proxy: auth u1 {PASSWORD} refused".encode()
        docker.broken_auth.add(f"u1:{NEW_PASSWORD}@")
        with patch.object(proxy_tunnel, "_prove"), pytest.raises(proxy_tunnel.ProxyTunnelError) as err:
            _deploy("earnfm", _socks(password=NEW_PASSWORD))
        assert PASSWORD not in str(err.value) and "Tunnel log" in str(err.value)

    def test_a_redeploy_counts_the_copies_of_a_staged_tunnel_before_taking_a_new_image(self, docker):
        _deploy("m1")
        staged = docker.create(
            name="cashpilot-tunnel-p3-next",
            image=IMAGE,
            labels={
                LABEL_MANAGED: "true",
                LABEL_ROLE: "tunnel",
                LABEL_SERVICE: proxy_tunnel.SHARED_SLUG,
                LABEL_PROXY: "3",
            },
        )
        staged.files = dict(docker.named("cashpilot-tunnel-p3").files)
        staged.start()
        m2 = docker.create(
            name="cashpilot-m2-p3",
            image="m2/m2:1",
            labels={LABEL_MANAGED: "true", LABEL_SERVICE: "m2", LABEL_PROXY: "3"},
            network_mode=f"container:{staged.id}",
        )
        m2.start()
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
            _deploy("m1")
        # The staged change was finished, and m2 (another copy) kept its container.
        assert docker.named("cashpilot-m2-p3") is m2
        (tunnel,) = docker.tunnels()
        assert tunnel is staged and tunnel.kw["image"] == IMAGE

    def test_recovery_keeps_the_aside_copy_while_the_clone_holding_the_name_is_young(self, docker):
        _deploy("a")
        a = docker.named("cashpilot-a-p3")
        tunnel = docker.named("cashpilot-tunnel-p3")
        aside = docker.create(
            name="cashpilot-a-p3-moving", image="a/a:1", labels=dict(a.labels), network_mode=f"container:{tunnel.id}"
        )
        a.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")  # a clone that took the name now
        assert proxy_tunnel.recover_moves() == []
        assert aside.id in docker.by_id


class TestThirdReview:
    def test_a_migrated_password_is_redacted_in_its_decoded_form(self, docker):
        files = proxy_tunnel.secret_files(_socks(), None, "p3")
        with (
            patch.object(proxy_tunnel, "_wait_ready", side_effect=RuntimeError(f"auth u1 {PASSWORD} refused")),
            pytest.raises(proxy_tunnel.ProxyTunnelError) as err,
        ):
            proxy_tunnel.start_sidecar(
                docker, "cashpilot-tunnel-p3", proxy_tunnel.SHARED_SLUG, 3, None, None, files=files
            )
        assert PASSWORD not in str(err.value) and "refused" in str(err.value)

    def test_docker_refusing_an_edit_once_does_not_replace_the_tunnel(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named("cashpilot-honeygain-p3")
        real, calls = tunnel.put_archive, []

        def once(path, blob):
            calls.append(path)
            if len(calls) == 1:
                raise APIError("500 Server Error: daemon busy")
            return real(path, blob)

        tunnel.put_archive = once
        _deploy("earnfm", _socks(password=NEW_PASSWORD))
        assert docker.tunnels() == [tunnel] and tunnel.status == "running"
        assert tunnel.files["proxy_auth"] == f"u1:{NEW_PASSWORD}@"
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_a_copy_whose_start_fails_leaves_no_created_earner(self, docker):
        _deploy("honeygain")

        def created_then_failed(*, name, network_mode, labels, slug, **_kw):
            created = docker.create(
                name=name,
                image="x",
                network_mode=network_mode,
                labels={**labels, LABEL_SERVICE: slug, LABEL_MANAGED: "true"},
            )
            _kw["on_created"](created.id)
            raise APIError("500 Server Error: start failed")

        with patch.object(orchestrator, "deploy_raw", side_effect=created_then_failed), pytest.raises(APIError):
            _deploy("earnfm")
        assert docker.named("cashpilot-earnfm-p3") is None
        _heartbeat()
        assert docker.named("cashpilot-earnfm-p3") is None

    def test_a_settings_read_error_leaves_the_legacy_pairs_as_they_were(self, docker):
        _legacy_pair(docker, "honeygain")
        before = {c.id: c.status for c in docker.by_id.values()}
        real = proxy_tunnel._read_secret_file_or_raise

        def flaky(container, key):
            if key == "exit_node":
                raise proxy_tunnel.ProxyTunnelError("Could not read the tunnel's current settings")
            return real(container, key)

        with patch.object(proxy_tunnel, "_read_secret_file_or_raise", side_effect=flaky):
            assert proxy_tunnel.migrate_legacy() == []
        assert {c.id: c.status for c in docker.by_id.values()} == before
        assert docker.named("cashpilot-tunnel-p3") is None

    def test_the_migration_reads_the_tunnel_again_under_the_lock(self, docker):
        old = _legacy_pair(docker, "honeygain")
        earner = docker.named("cashpilot-honeygain-p3")

        def stopped_since_the_listing():
            old.status = earner.status = "exited"  # the owner stopped it meanwhile

        old.reload = stopped_since_the_listing
        proxy_tunnel.migrate_legacy()
        assert docker.named("cashpilot-tunnel-honeygain-p3") is old
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "exited"

    def test_an_empty_shared_tunnel_left_behind_is_removed_by_the_heartbeat(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        docker.named("cashpilot-honeygain-p3").remove(force=True)
        _heartbeat()
        assert docker.named("cashpilot-tunnel-p3") is None and tunnel.id not in docker.by_id

    def test_a_young_empty_shared_tunnel_is_left_for_the_deploy_filling_it(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")
        docker.named("cashpilot-honeygain-p3").remove(force=True)
        _heartbeat()
        assert docker.named("cashpilot-tunnel-p3") is tunnel

    def test_a_start_that_cannot_clear_the_stop_leaves_the_tunnel_down(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.stop("honeygain", 3)
        assert tunnel.status == "exited"
        real = proxy_tunnel._set_held

        def read_only(name, on, *, strict=False):
            if not on:
                raise proxy_tunnel.ProxyTunnelError("Could not record the stop")
            return real(name, on, strict=strict)

        with (
            patch.object(proxy_tunnel, "_set_held", side_effect=read_only),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert tunnel.status == "exited" and docker.named("cashpilot-honeygain-p3").status == "exited"

    def test_a_start_that_cannot_clear_the_stop_keeps_a_tunnel_another_copy_runs_in(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.stop("honeygain", 3)
        real = proxy_tunnel._set_held

        def read_only(name, on, *, strict=False):
            if not on:
                raise proxy_tunnel.ProxyTunnelError("Could not record the stop")
            return real(name, on, strict=strict)

        with (
            patch.object(proxy_tunnel, "_set_held", side_effect=read_only),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert tunnel.status == "running" and docker.named("cashpilot-earnfm-p3").status == "running"

    def test_a_migrated_edit_keeps_the_decoded_password_out_of_the_tunnel_log(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.logs = lambda tail=5: f"tun2proxy: auth u1 {NEW_PASSWORD} refused".encode()
        docker.broken_auth.add(f"u1:{NEW_PASSWORD}@")
        # Settings read from a legacy tunnel: no proxy dict, the password only inside proxy_auth.
        files = proxy_tunnel.secret_files(_socks(password=NEW_PASSWORD), None, "p3")
        with patch.object(proxy_tunnel, "_prove"), pytest.raises(proxy_tunnel.ProxyTunnelError) as err:
            proxy_tunnel._ensure_tunnel(docker, 3, None, None, files=files)
        assert NEW_PASSWORD not in str(err.value) and "Tunnel log" in str(err.value)


class TestFourthReview:
    def test_a_folder_that_cannot_be_flushed_is_reported_by_the_start_and_a_retry_flushes_it(self, docker):
        """The marker's rename is on disk only once its folder is flushed: a start acknowledged before that could
        come back stopped after a power cut, so the start says so (the copy runs: the marker already says it should).
        And a retry that finds the marker already saying so flushes it."""
        _deploy("honeygain")
        proxy_tunnel.stop("honeygain", 3)
        real = os.fsync
        folders = []

        def fsync(fd, fail):
            if stat.S_ISDIR(os.fstat(fd).st_mode):
                folders.append(fd)
                if fail:
                    raise OSError("EIO")
            return real(fd)

        with patch.object(proxy_tunnel.os, "fsync", side_effect=lambda fd: fsync(fd, True)):
            answer = proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert answer["durable"] is False and re.search("was started, but .*could not save to disk", answer["warning"])
        assert docker.named(NAME).status == "running"
        folders.clear()
        with patch.object(proxy_tunnel.os, "fsync", side_effect=lambda fd: fsync(fd, False)):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert folders, "the retry found the marker already saying so and never flushed its folder"
        assert proxy_tunnel.held() == set() and docker.named(NAME).status == "running"

    def test_an_edit_whose_tunnel_does_not_stop_changes_nothing(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.stop = lambda timeout=None: None  # Docker answers, but it keeps running
        with patch.object(proxy_tunnel, "_prove"), pytest.raises(proxy_tunnel.ProxyTunnelError, match="did not stop"):
            _deploy("earnfm", _socks(password=NEW_PASSWORD))
        assert tunnel.status == "running"
        assert tunnel.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", PASSWORD)
        assert tunnel.files["settings"] == proxy_tunnel.secret_files(_socks(), None, "p3")["settings"]

    def test_an_edit_redacts_settings_only_the_second_read_found(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.logs = lambda tail=5: f"tun2proxy: auth u1 {PASSWORD} refused".encode()
        real, seen = tunnel.get_archive, []

        def first_read_fails(path):
            seen.append(path)
            if path.endswith("/proxy_auth") and seen.count(path) == 1:
                raise NotFound(path)
            return real(path)

        tunnel.get_archive = first_read_fails
        docker.broken_auth.add(f"u1:{NEW_PASSWORD}@")
        docker.broken_auth.add(proxy_tunnel.proxy_auth("u1", PASSWORD))  # the rollback fails too
        with patch.object(proxy_tunnel, "_prove"), pytest.raises(proxy_tunnel.ProxyTunnelError) as err:
            _deploy("earnfm", _socks(password=NEW_PASSWORD))
        assert PASSWORD not in str(err.value)

    def test_a_stop_whose_earner_does_not_stop_still_stops_the_tunnel(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named("cashpilot-honeygain-p3")

        def refuses(timeout=None):
            raise APIError("500 Server Error: cannot stop")

        earner.stop = refuses
        with pytest.raises(APIError):
            proxy_tunnel.stop("honeygain", 3)
        assert tunnel.status == "exited"
        assert proxy_tunnel.held() == {"cashpilot-honeygain-p3"}

    def test_a_stop_whose_earner_does_not_stop_keeps_a_tunnel_another_copy_runs_in(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        tunnel = docker.named("cashpilot-tunnel-p3")

        def refuses(timeout=None):
            raise APIError("500 Server Error: cannot stop")

        docker.named("cashpilot-honeygain-p3").stop = refuses
        with pytest.raises(APIError):
            proxy_tunnel.stop("honeygain", 3)
        assert tunnel.status == "running" and docker.named("cashpilot-earnfm-p3").status == "running"

    def test_an_edit_of_a_stopped_tunnel_keeps_the_old_password_out_of_its_log(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.stop("honeygain", 3)
        assert tunnel.status == "exited"
        tunnel.logs = lambda tail=5: f"tun2proxy: auth u1 {PASSWORD} refused".encode()
        docker.broken_auth.add(f"u1:{NEW_PASSWORD}@")
        with pytest.raises(proxy_tunnel.ProxyTunnelError) as err:
            proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD), None)
        assert PASSWORD not in str(err.value) and "Tunnel log" in str(err.value)


class TestFifthReview:
    def test_a_moved_copy_keeps_the_volumes_its_image_declares(self, docker):
        _legacy_pair(docker, "honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        earner.attrs["Mounts"] = [{"Type": "volume", "Name": "hg-id", "Destination": "/root/.hg", "RW": True}]
        proxy_tunnel.migrate_legacy()
        clone = docker.named("cashpilot-honeygain-p3")
        assert clone is not earner and clone.kw["volumes"] == ["hg-id:/root/.hg:rw"]
        assert ("cashpilot-honeygain-p3-moving", False) in docker.removals

    def test_a_moved_routed_service_keeps_its_host_folder(self, docker):
        """Only named volumes went with the move: a routed service's folder was left behind, so it started empty."""
        _legacy_pair(docker, "honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        earner.attrs["Mounts"] = [
            {"Type": "bind", "Source": "/mnt/node/identity", "Destination": "/root/.hg", "RW": True},
            {"Type": "volume", "Name": "hg-data", "Destination": "/data", "RW": False},
        ]
        proxy_tunnel.migrate_legacy()
        clone = docker.named("cashpilot-honeygain-p3")
        assert clone is not earner
        assert clone.kw["volumes"] == ["/mnt/node/identity:/root/.hg:rw", "hg-data:/data:ro"]

    def test_a_moved_copy_keeps_each_place_a_source_is_mounted(self, docker):
        """Keyed by source, the second mount of one folder was dropped, and its place started empty."""
        _legacy_pair(docker, "honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        earner.attrs["Mounts"] = [
            {"Type": "bind", "Source": "/mnt/node/x", "Destination": "/app/config", "RW": False},
            {"Type": "bind", "Source": "/mnt/node/x", "Destination": "/app/data", "RW": True},
        ]
        proxy_tunnel.migrate_legacy()
        clone = docker.named("cashpilot-honeygain-p3")
        assert clone is not earner
        assert sorted(m["Destination"] for m in clone.attrs["Mounts"]) == ["/app/config", "/app/data"]

    def _staged(self, docker, files):
        staged = docker.create(
            name="cashpilot-tunnel-p3-next",
            image=IMAGE,
            labels={
                LABEL_MANAGED: "true",
                LABEL_ROLE: "tunnel",
                LABEL_SERVICE: proxy_tunnel.SHARED_SLUG,
                LABEL_PROXY: "3",
            },
        )
        staged.files = dict(files)
        return staged

    def test_copies_never_move_into_a_staged_tunnel_that_cannot_run(self, docker):
        _deploy("m1")
        current = docker.named("cashpilot-tunnel-p3")
        staged = self._staged(docker, {**current.files, "proxy_auth": "u1:dead@"})
        docker.broken_auth.add("u1:dead@")
        assert proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3") is current
        assert docker.named("cashpilot-tunnel-p3") is current and current.status == "running"
        assert staged.id not in docker.by_id
        assert _member_ids(docker, current) == ["cashpilot-m1-p3"]
        assert docker.named("cashpilot-m1-p3").status == "running"

    def test_a_stopped_staged_tunnel_is_started_before_running_copies_move_in(self, docker):
        _deploy("m1")
        current = docker.named("cashpilot-tunnel-p3")
        staged = self._staged(docker, current.files)
        proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3")
        assert docker.named("cashpilot-tunnel-p3") is staged and staged.status == "running"
        assert docker.named("cashpilot-m1-p3").status == "running"

    def test_a_start_whose_move_fails_leaves_no_tunnel_running_for_nobody(self, docker):
        _legacy_pair(docker, "honeygain", running=False)
        with (
            patch.object(proxy_tunnel, "_clone_into", side_effect=APIError("500 Server Error: create failed")),
            pytest.raises(APIError),
        ):
            proxy_tunnel.start("honeygain", 3, _tailscale(), None)
        shared = docker.named("cashpilot-tunnel-p3")
        assert shared is None or shared.status != "running"


# ---------------------------------------------------------------------------
# A rebuild the UI makes on its own (a device rename) never starts a stopped copy
# ---------------------------------------------------------------------------


def _rebuild(slug, proxy_id=3):
    earner = {"image": f"{slug}/{slug}:1", "env": {"K": f"{slug}-new"}}
    return proxy_tunnel.deploy(slug, proxy_id, earner, _socks(), None, only_if_running=True)


class TestOnlyIfRunning:
    def test_a_running_copy_is_replaced(self, docker):
        _deploy("honeygain")
        old = docker.named("cashpilot-honeygain-p3")
        _rebuild("honeygain")
        new = docker.named("cashpilot-honeygain-p3")
        assert new is not old and new.status == "running"
        assert "K=honeygain-new" in new.attrs["Config"]["Env"]

    def test_a_copy_the_owner_stopped_first_stays_stopped(self, docker):
        _deploy("honeygain")
        proxy_tunnel.stop("honeygain", 3)
        copy = docker.named("cashpilot-honeygain-p3")
        with pytest.raises(proxy_tunnel.ProxyTunnelError) as err:
            _rebuild("honeygain")
        assert err.value.status_code == 409
        assert docker.named("cashpilot-honeygain-p3") is copy and copy.status == "exited"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()

    def test_a_copy_that_exited_on_its_own_is_not_started(self, docker):
        _deploy("honeygain")
        copy = docker.named("cashpilot-honeygain-p3")
        copy.status = "exited"
        with pytest.raises(proxy_tunnel.ProxyTunnelError):
            _rebuild("honeygain")
        assert docker.named("cashpilot-honeygain-p3") is copy and copy.status == "exited"

    def test_no_copy_is_not_created(self, docker):
        with pytest.raises(proxy_tunnel.ProxyTunnelError):
            _rebuild("honeygain")
        assert docker.named("cashpilot-honeygain-p3") is None and not docker.tunnels()

    def test_the_check_waits_for_a_stop_in_progress(self, docker):
        """The check runs under the lock a stop holds, so a stop that started first wins."""
        _deploy("honeygain")
        lock = proxy_tunnel._deploy_lock(3)
        lock.acquire()
        result: dict = {}

        def rebuild():
            try:
                _rebuild("honeygain")
                result["ok"] = True
            except proxy_tunnel.ProxyTunnelError as exc:
                result["refused"] = str(exc)
            except Exception as exc:  # noqa: BLE001 - reported by the assert below
                result["error"] = repr(exc)

        t = threading.Thread(target=rebuild, daemon=True)
        try:
            t.start()
            t.join(0.2)
            assert t.is_alive(), "the rebuild must wait for the lock"
            proxy_tunnel._stop("honeygain", 3)  # the owner's stop, inside the lock it holds
        finally:
            lock.release()
        t.join(5)
        assert "refused" in result and docker.named("cashpilot-honeygain-p3").status == "exited"


# ---------------------------------------------------------------------------
# What the heartbeat tells the UI's proxied-copy alert
# ---------------------------------------------------------------------------


class TestHeartbeatForTheAlert:
    def test_a_copy_the_owner_stopped_is_reported_as_held_and_a_crashed_one_is_not(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        entries = {e["slug"]: e for e in _heartbeat()}
        assert entries["honeygain"]["held"] is True
        assert entries["earnfm"]["held"] is False

    def test_an_unreadable_stop_marker_says_nothing_about_held(self, docker):
        _deploy("honeygain")
        with patch.object(proxy_tunnel, "held", side_effect=OSError("denied")):
            entries = _heartbeat()
        assert "held" not in entries[0]

    def test_a_listing_that_fails_raises_instead_of_reporting_no_copies(self, docker):
        """An empty list would read as every copy gone; the worker sends None instead."""
        with (
            patch.object(docker, "list", side_effect=RuntimeError("daemon down")),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            _heartbeat()

    def test_a_refused_inventory_refresh_keeps_traffic_but_cannot_prove_absence(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        refused = requests.Response()
        refused.status_code = 403
        real_list = docker.list
        inventories = 0

        def refuse_refresh(all=False, filters=None):
            nonlocal inventories
            if (filters or {}).get("label") == [f"{LABEL_MANAGED}=true", proxy_tunnel.LABEL_PROXY]:
                inventories += 1
                if inventories > 1:
                    raise APIError("list refused", response=refused, explanation="list refused")
            return real_list(all=all, filters=filters)

        with (
            patch.object(docker, "list", side_effect=refuse_refresh),
            patch.object(orchestrator, "_collect_stats_bulk", return_value={tunnel.id: (None, None, 13, 27)}),
        ):
            entries, complete = proxy_tunnel._status(collect_stats=True)

        assert not complete and inventories > 1
        assert [(entry["slug"], entry["net_rx_bytes"], entry["net_tx_bytes"]) for entry in entries] == [
            ("honeygain", 13, 27)
        ]


# ---------------------------------------------------------------------------
# A tunnel change the heartbeat cannot finish is reported, not left silent
# ---------------------------------------------------------------------------


class TestAStuckTunnelChangeIsReported:
    """A change whose worker died after m1 moved into the staged tunnel, with
    m2 still running in the current one. The heartbeat finishes such a change;
    when it cannot, the copies in the staged tunnel say why (tunnel_change),
    so the UI does not take them for copies whose tunnel is gone."""

    def _half_done(self, docker, *, auth=None):
        _deploy("m1")
        _deploy("m2")
        current = docker.named("cashpilot-tunnel-p3")
        staged = docker.create(
            name="cashpilot-tunnel-p3-next",
            image=IMAGE,
            labels={
                LABEL_MANAGED: "true",
                LABEL_ROLE: "tunnel",
                LABEL_SERVICE: proxy_tunnel.SHARED_SLUG,
                LABEL_PROXY: "3",
            },
        )
        staged.files = {**current.files, **({"proxy_auth": auth} if auth else {})}
        _place_in_staged(docker.named("cashpilot-m1-p3"), staged)
        return current, staged

    def test_a_copy_whose_move_fails_runs_again_in_the_new_tunnel_on_the_next_beat(self, docker):
        """The old tunnel is stopped (and its watchdog read) before its copies move, so a move that fails leaves
        m2 down behind it. That is by design: a source left running while copies move can trip between a move
        and its record. The cost is bounded: the next beat finishes the change and m2 runs in the new tunnel."""
        current, staged = self._half_done(docker)
        with (
            patch.object(proxy_tunnel, "_started_or_raise", side_effect=proxy_tunnel.ProxyTunnelError("no start")),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3")
        assert current.status == "exited" and docker.named("cashpilot-m2-p3").status != "running"

        _heartbeat()

        final = docker.named("cashpilot-tunnel-p3")
        assert final is staged and current.id not in docker.by_id
        assert _member_ids(docker, final) == ["cashpilot-m1-p3", "cashpilot-m2-p3"]
        assert docker.named("cashpilot-m2-p3").status == "running" and not proxy_tunnel.held()

    def test_a_staged_tunnel_with_no_exit_is_reported_with_the_error(self, docker):
        current, staged = self._half_done(docker, auth="u1:dead@")
        docker.broken_auth.add("u1:dead@")
        # Its copies cannot move back into the working tunnel either.
        with patch.object(proxy_tunnel, "_move_members", side_effect=APIError("500 Server Error: create failed")):
            entries = {e["slug"]: e for e in _heartbeat()}
        change = entries["m1"]["tunnel_change"]
        assert entries["m1"]["tunnel_status"] == "missing"
        assert change["tunnel"] == "cashpilot-tunnel-p3-next"
        assert change["age_seconds"] >= proxy_tunnel.STAGED_STALE_SECONDS
        assert "could not start" in change["reason"] and "could not move back" in change["reason"]
        # Stopped again, so it holds no proxy login while nothing can use it.
        assert staged.status != "running"
        # The copy still in the current tunnel is fine and says nothing of it.
        assert "tunnel_change" not in entries["m2"]
        assert docker.named("cashpilot-tunnel-p3") is current

    def test_running_copies_stay_in_the_working_tunnel_and_the_rest_come_back(self, docker):
        current, staged = self._half_done(docker, auth="u1:dead@")
        docker.broken_auth.add("u1:dead@")
        entries = {e["slug"]: e for e in _heartbeat()}
        assert not [e for e in entries.values() if "tunnel_change" in e]
        assert docker.named("cashpilot-tunnel-p3") is current and current.status == "running"
        assert staged.id not in docker.by_id
        assert _member_ids(docker, current) == ["cashpilot-m1-p3", "cashpilot-m2-p3"]
        assert docker.named("cashpilot-m2-p3").status == "running"

    def test_a_running_staged_tunnel_with_no_exit_takes_no_copy(self, docker):
        current, staged = self._half_done(docker, auth="u1:dead@")
        docker.broken_auth.add("u1:dead@")
        staged.start()  # running, as an older worker left it, but with no exit
        with patch.object(proxy_tunnel, "_move_members", side_effect=APIError("500 Server Error: create failed")):
            entries = {e["slug"]: e for e in _heartbeat()}
        assert "has no exit" in entries["m1"]["tunnel_change"]["reason"]
        assert docker.named("cashpilot-tunnel-p3") is current
        assert _member_ids(docker, current) == ["cashpilot-m2-p3"]
        assert docker.named("cashpilot-m2-p3").status == "running"
        # Once the move back works, the copy in the staged tunnel joins the working one.
        _heartbeat()
        assert staged.id not in docker.by_id
        assert _member_ids(docker, current) == ["cashpilot-m1-p3", "cashpilot-m2-p3"]

    def test_new_settings_get_past_a_staged_tunnel_whose_old_settings_died(self, docker):
        _current, _staged = self._half_done(docker, auth="u1:dead@")
        docker.broken_auth.add("u1:dead@")
        _deploy("m2", _socks(password=NEW_PASSWORD))
        tunnel = docker.named("cashpilot-tunnel-p3")
        assert tunnel.status == "running" and tunnel.files["proxy_auth"] == f"u1:{NEW_PASSWORD}@"
        assert docker.named("cashpilot-tunnel-p3-next") is None
        assert _member_ids(docker, tunnel) == ["cashpilot-m1-p3", "cashpilot-m2-p3"]

    def test_copies_go_back_into_the_working_tunnel_once(self, docker):
        current, staged = self._half_done(docker, auth="u1:dead@")
        docker.broken_auth.add("u1:dead@")
        assert not [e for e in _heartbeat() if "tunnel_change" in e]
        assert docker.named("cashpilot-tunnel-p3") is current and staged.id not in docker.by_id
        assert _member_ids(docker, current) == ["cashpilot-m1-p3", "cashpilot-m2-p3"]
        # The next beat has no staged tunnel left to wait for.
        with patch.object(proxy_tunnel, "_wait_ready", side_effect=AssertionError("waited again")):
            _heartbeat()

    def test_after_a_reboot_the_copies_go_back_into_the_working_tunnel(self, docker):
        """Both tunnels up again after a reboot (an older worker's restart policy), no copy (restart policy no)."""
        current, staged = self._half_done(docker, auth="u1:dead@")
        docker.broken_auth.add("u1:dead@")
        for c in docker.by_id.values():
            c.status = "exited"
        current.status = staged.status = "running"
        _heartbeat()
        assert docker.named("cashpilot-tunnel-p3") is current and staged.id not in docker.by_id
        assert _member_ids(docker, current) == ["cashpilot-m1-p3", "cashpilot-m2-p3"]
        _heartbeat()
        assert {docker.named(n).status for n in ("cashpilot-m1-p3", "cashpilot-m2-p3")} == {"running"}

    def test_a_running_staged_tunnel_still_writing_its_ready_file_is_waited_for(self, docker):
        current, staged = self._half_done(docker)
        staged.start()
        reads = {"n": 0}
        real = staged.exec_run

        def slow(cmd, demux=False):
            reads["n"] += 1
            return (1, b"") if reads["n"] == 1 else real(cmd, demux)

        staged.exec_run = slow
        assert proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3") is staged
        assert current.id not in docker.by_id
        assert _member_ids(docker, staged) == ["cashpilot-m1-p3", "cashpilot-m2-p3"]

    def test_a_working_tunnel_that_tripped_keeps_its_original_copies_held(self, docker):
        """The worker died mid-move; then the old tunnel tripped while m2 still ran in its namespace."""
        current, staged = self._half_done(docker)
        _tripped(current)
        assert docker.named("cashpilot-m2-p3").status == "running"
        assert proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3") is staged
        assert _member_ids(docker, current) == ["cashpilot-m2-p3"]
        assert "cashpilot-m2-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-m2-p3").status != "running"

    def test_a_working_tunnel_that_cannot_be_read_keeps_its_original_copies_held(self, docker):
        """Only APIError counted as unread: a restarted socket proxy let the trip go unseen."""
        current, staged = self._half_done(docker)
        current.reload = MagicMock(side_effect=requests.exceptions.ConnectionError("socket proxy restarted"))
        assert proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3") is staged
        assert "cashpilot-m2-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-m2-p3").status != "running"

    def test_control_with_no_trip_the_running_copies_move_across_running(self, docker):
        current, staged = self._half_done(docker)
        assert proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3") is staged
        assert not proxy_tunnel.held()
        assert docker.named("cashpilot-m2-p3").status == "running"

    def test_a_trip_that_lands_as_the_working_tunnel_stops_holds_its_copies(self, docker):
        """The trip was read before the copies moved, then removing the old tunnel lost one that landed after."""
        current, staged = self._half_done(docker)

        def tripping_stop(timeout=None):
            _tripped(current)  # its watchdog tripped just before the stop; cp-tunnel keeps the 86

        current.stop = tripping_stop
        assert proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3") is staged
        assert _member_ids(docker, current) == ["cashpilot-m2-p3"]
        assert "cashpilot-m2-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-m2-p3").status != "running"

    def test_a_working_tunnel_that_does_not_stop_keeps_its_original_copies_held(self, docker):
        """Its stop failed, so it still runs and a trip could still land: the original copies stay held."""
        current, staged = self._half_done(docker)

        def refuses(timeout=None):
            raise APIError("500 Server Error: stop failed")

        current.stop = refuses
        assert proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3") is staged
        assert _member_ids(docker, current) == ["cashpilot-m2-p3"]
        assert "cashpilot-m2-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-m2-p3").status != "running"

    def test_a_working_tunnel_whose_state_cannot_be_read_keeps_its_original_copies_held(self, docker):
        """It tripped as it stopped, and the read that would show it failed: the original copies stay held."""
        current, staged = self._half_done(docker)
        stale = copy.copy(current)  # docker-py's model: status cached until a reload

        def tripping_stop(timeout=None):
            _tripped(current)

        def unreadable():
            raise APIError("500 Server Error: inspect failed")

        stale.stop, stale.reload = tripping_stop, unreadable
        assert proxy_tunnel._finish_staged(docker, staged, stale, "cashpilot-tunnel-p3") is staged
        assert _member_ids(docker, current) == ["cashpilot-m2-p3"]
        assert "cashpilot-m2-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-m2-p3").status != "running"

    def test_a_staged_tunnel_that_trips_while_it_is_proven_keeps_its_original_copies_held(self, docker):
        current, staged = self._half_done(docker)
        staged.start()
        docker.named("cashpilot-m1-p3").start()
        assert docker.named("cashpilot-m1-p3").status == "running"
        real_wait = proxy_tunnel._wait_ready

        def trips(container, timeout=proxy_tunnel.READY_TIMEOUT):
            if container.id != staged.id:
                return real_wait(container, timeout)
            _tripped(staged)
            raise proxy_tunnel.ProxyTunnelError("tripped")

        with patch.object(proxy_tunnel, "_wait_ready", trips):
            assert proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3") is current
        assert _member_ids(docker, staged) == ["cashpilot-m1-p3"]
        assert "cashpilot-m1-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-m1-p3").status != "running"

    def test_control_a_staged_tunnel_with_no_exit_moves_its_running_copies_back_running(self, docker):
        current, staged = self._half_done(docker)
        staged.start()
        docker.named("cashpilot-m1-p3").start()
        real_wait = proxy_tunnel._wait_ready

        def no_exit(container, timeout=proxy_tunnel.READY_TIMEOUT):
            if container.id != staged.id:
                return real_wait(container, timeout)
            raise proxy_tunnel.ProxyTunnelError("no exit")

        with patch.object(proxy_tunnel, "_wait_ready", no_exit):
            assert proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3") is current
        assert not proxy_tunnel.held()
        assert docker.named("cashpilot-m1-p3").status == "running"

    def test_both_tunnels_stay_with_their_original_copies_when_neither_is_ready(self, docker):
        current, staged = self._half_done(docker, auth="u1:dead@")
        docker.broken_auth.add("u1:dead@")
        for c in docker.by_id.values():
            c.status = "exited"
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="was not started"):
            proxy_tunnel._finish_staged(docker, staged, current, "cashpilot-tunnel-p3")
        assert current.status == staged.status == "exited"
        assert _member_ids(docker, current) == ["cashpilot-m2-p3"]
        assert _member_ids(docker, staged) == ["cashpilot-m1-p3"]

    def test_a_half_moved_copy_is_the_reason_given(self, docker):
        _current, staged = self._half_done(docker)
        m2 = docker.named("cashpilot-m2-p3")
        m2.rename("cashpilot-m2-p3-moving")
        clone = docker.create(name="cashpilot-m2-p3-next", image="m2/m2:1", labels=dict(m2.labels))
        clone.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")  # young: left alone
        (entry,) = [e for e in _heartbeat() if e["slug"] == "m1"]
        assert "cashpilot-m2-p3-moving" in entry["tunnel_change"]["reason"]
        assert "half moved" in entry["tunnel_change"]["reason"]

    def test_a_stranger_on_the_final_name_is_the_reason_given(self, docker):
        current, _staged = self._half_done(docker)
        current.labels = {}  # no longer ours: someone else's container holds the name
        (entry,) = [e for e in _heartbeat() if e["slug"] == "m1"]
        assert "did not create" in entry["tunnel_change"]["reason"]

    def test_the_reason_carries_its_key_so_the_ui_can_word_it(self, docker):
        current, _staged = self._half_done(docker)
        current.labels = {}
        (entry,) = [e for e in _heartbeat() if e["slug"] == "m1"]
        assert entry["tunnel_change"]["reason_wire"] == {
            "code": "reason.tunnel.name_taken",
            "params": {"name": "cashpilot-tunnel-p3"},
        }

    def test_an_error_with_no_key_of_its_own_sends_its_text_alone(self, docker):
        self._half_done(docker)
        with patch.object(proxy_tunnel, "_finish_staged", side_effect=RuntimeError("boom")):
            (entry,) = [e for e in _heartbeat() if e["slug"] == "m1"]
        assert entry["tunnel_change"]["reason"] == "boom"
        assert entry["tunnel_change"]["reason_wire"] is None

    def test_an_error_with_no_text_is_still_reported(self, docker):
        self._half_done(docker)
        with patch.object(proxy_tunnel, "_finish_staged", side_effect=RuntimeError()):
            (entry,) = [e for e in _heartbeat() if e["slug"] == "m1"]
        assert entry["tunnel_change"]["reason"] == "RuntimeError"

    def test_a_change_it_can_finish_reports_nothing(self, docker):
        self._half_done(docker)
        entries = _heartbeat()
        assert {e["tunnel_status"] for e in entries} == {"running"}
        assert not [e for e in entries if "tunnel_change" in e]

    def test_a_young_change_is_left_to_its_deploy_and_not_reported(self, docker):
        _current, staged = self._half_done(docker, auth="u1:dead@")
        docker.broken_auth.add("u1:dead@")
        staged.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")
        assert not [e for e in _heartbeat() if "tunnel_change" in e]


class TestADirectEarnerWithATunnelsLabelsIsNotOne:
    """Before deploy_raw refused a tunnel's name (and, before ed3afa9, kept the
    service label a caller gave it), a direct deploy of slug tunnel-p3 could make
    cashpilot-tunnel-p3 with every label of a shared tunnel and an image of its
    caller's choosing. deploy_raw's own version label it cannot lose, and no
    tunnel carries it: such a container never gets a proxy login or an earner."""

    @pytest.mark.parametrize("slug", [None, "honeygain"])
    def test_it_gets_no_proxy_login(self, docker, slug):
        labels = {
            LABEL_MANAGED: "true",
            LABEL_ROLE: "tunnel",
            LABEL_SERVICE: proxy_tunnel.SHARED_SLUG,
            LABEL_PROXY: "3",
            "cashpilot.deployed-by": "worker",
            "cashpilot.version": "1",
        }
        if slug:
            labels[proxy_tunnel.LABEL_TUNNEL_FOR] = slug
        planted = docker.create(name=proxy_tunnel.shared_tunnel_name(3, slug), image=IMAGE, labels=labels)
        planted.start()
        assert not proxy_tunnel._is_tunnel_for(planted, 3, slug)
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="did not create"):
            proxy_tunnel._ensure_tunnel(docker, 3, _socks(), None, slug=slug)
        assert planted.files == {}
        # Control: the same container without deploy_raw's label is a tunnel, and gets the login.
        del planted.labels["cashpilot.version"]
        proxy_tunnel._ensure_tunnel(docker, 3, _socks(), None, slug=slug)
        assert planted.files["proxy_auth"] == "u1:s3cr3t-p%40ss@"

    def test_a_migration_reads_no_settings_from_it_and_moves_nothing_into_it(self, docker):
        planted = _legacy_pair(docker, "honeygain")
        planted.labels["cashpilot.version"] = "1"
        assert proxy_tunnel.migrate_legacy() == []
        assert docker.tunnels() == [planted]
        assert docker.named("cashpilot-tunnel-p3") is None


# ---------------------------------------------------------------------------
# An old earner a redeploy left aside (<name>-replaced)
# ---------------------------------------------------------------------------


def _left_aside(docker):
    """What a worker that died between deploy_raw's move aside and the new earner leaves."""
    _deploy("honeygain")
    earner = docker.named("cashpilot-honeygain-p3")
    earner.stop()
    earner.rename(f"cashpilot-honeygain-p3{orchestrator.REPLACED_SUFFIX}")
    return earner


class TestAnOldEarnerLeftAside:
    def test_removing_the_copy_removes_it_and_its_tunnel(self, docker):
        """Not left holding the proxy login (a live tailnet device) with no copy the owner can see."""
        aside = _left_aside(docker)
        tunnel = docker.named("cashpilot-tunnel-p3")
        removed = proxy_tunnel.remove("honeygain", 3)
        assert aside.name in removed and tunnel.name in removed
        assert docker.by_id == {}

    def test_the_heartbeat_gives_it_back_its_name_and_starts_it(self, docker):
        """The deploy never finished: the old copy is the copy, and runs again once its tunnel is ready."""
        aside = _left_aside(docker)
        (entry,) = proxy_tunnel.status()
        assert aside.name == "cashpilot-honeygain-p3" and aside.status == "running"
        assert entry["name"] == "cashpilot-honeygain-p3" and entry["container_id"] == aside.short_id

    def test_the_heartbeat_keeps_a_held_one_stopped(self, docker):
        aside = _left_aside(docker)
        proxy_tunnel._set_held("cashpilot-honeygain-p3", True)
        (entry,) = proxy_tunnel.status()
        assert aside.name == "cashpilot-honeygain-p3" and aside.status == "exited" and entry["held"] is True

    def test_the_heartbeat_removes_one_beside_its_replacement(self, docker):
        """A removal Docker refused after the new earner ran: a leftover only, and the tunnel can empty again."""
        _deploy("honeygain")
        aside = docker.named("cashpilot-honeygain-p3")
        real_remove = aside.remove
        refusals = iter(range(1))

        def refused_once(force=False, v=False):
            if next(refusals, None) is not None:
                raise APIError("500 Server Error: removal failed")
            real_remove(force=force, v=v)

        aside.remove = refused_once
        _deploy("honeygain")
        new = docker.named("cashpilot-honeygain-p3")
        assert aside.name == f"cashpilot-honeygain-p3{orchestrator.REPLACED_SUFFIX}"
        assert aside.id in docker.by_id and new.id != aside.id and new.status == "running"
        (entry,) = proxy_tunnel.status()
        assert aside.id not in docker.by_id
        assert entry["container_id"] == new.short_id

    def test_while_a_deploy_of_its_proxy_runs_it_is_listed_unproven_and_never_started(self, docker):
        """Until its replacement runs it is still the copy: listed with no digest, and left to the deploy."""
        aside = _left_aside(docker)
        lock = proxy_tunnel._deploy_lock(3)
        with lock, patch.object(orchestrator, "_identity_entry", return_value={"identity_digest": "d"}):
            (entry,) = proxy_tunnel.status()
        assert entry["name"] == "cashpilot-honeygain-p3" and entry["status"] == "exited"
        assert "identity_digest" not in entry
        assert aside.name.endswith(orchestrator.REPLACED_SUFFIX) and aside.status == "exited"


# ---------------------------------------------------------------------------
# What a redeploy does around deploy_raw: the read before it, the cleanup after
# ---------------------------------------------------------------------------


def _get_fails(docker, key, when):
    """containers.get(key) raises a Docker error whenever ``when()`` is true; every other read is as it was."""
    real_get = docker.get

    def get(k):
        if k == key and when():
            raise APIError("500 Server Error: read timed out")
        return real_get(k)

    return patch.object(docker, "get", side_effect=get)


class TestAroundDeployRaw:
    def test_a_legacy_tunnel_read_that_fails_after_the_earner_runs_is_still_a_success(self, docker):
        """The new earner already replaced the copy: the cleanup after it never turns that into a failure."""
        _deploy("honeygain")
        real = orchestrator.deploy_raw.side_effect
        ran = {"done": False}

        def deploy_raw(**kw):
            out = real(**kw)
            ran["done"] = True
            return out

        with (
            patch.object(orchestrator, "deploy_raw", side_effect=deploy_raw),
            _get_fails(docker, proxy_tunnel.tunnel_name("honeygain", 3), lambda: ran["done"]),
        ):
            result = _deploy("honeygain")
        new = docker.named("cashpilot-honeygain-p3")
        assert result["container_id"] == new.id and new.status == "running"

    def test_a_legacy_tunnel_removal_that_fails_after_the_earner_runs_is_still_a_success(self, docker):
        legacy = _legacy_pair(docker, "honeygain", proxy=_socks())

        def refused(force=False, v=False):
            raise APIError("500 Server Error: removal failed")

        legacy.remove = refused
        result = _deploy("honeygain")
        new = docker.named("cashpilot-honeygain-p3")
        assert result["container_id"] == new.id and new.status == "running"
        assert new.attrs["HostConfig"]["NetworkMode"] != f"container:{legacy.id}"

    def test_a_failed_read_before_deploy_raw_keeps_a_stopped_copy_stopped(self, docker):
        """The stop is cleared only once nothing before deploy_raw can fail: the heartbeat never starts the copy."""
        _deploy("honeygain")
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}
        earner = docker.named("cashpilot-honeygain-p3")
        reads = {"n": 0}

        def second_read():
            reads["n"] += 1
            return reads["n"] == 2  # _deploy reads the copy twice: the old earner, then what deploy_raw replaces

        with _get_fails(docker, "cashpilot-honeygain-p3", second_read), pytest.raises(APIError):
            _deploy("honeygain")
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        proxy_tunnel.status()
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "exited"

    def test_a_retry_while_the_failed_container_cannot_go_never_removes_the_copy_aside(self, docker):
        """The real deploy_raw takes <name>-replaced for a leftover: the deploy refuses before it, touching nothing."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        refused = {"on": True}
        made = []

        def failed_and_stuck(*, slug, image, env, network_mode, labels, name, **_kw):
            earner.stop()
            earner.rename(f"{name}{orchestrator.REPLACED_SUFFIX}")
            new = docker.create(
                image=image,
                name=name,
                network_mode=network_mode,
                labels={**labels, LABEL_SERVICE: slug, LABEL_MANAGED: "true"},
            )
            _kw["on_created"](new.id)
            real_remove = new.remove

            def stuck_remove(force=False, v=False):
                if refused["on"]:
                    raise APIError("409 Client Error: removal of container is already in progress")
                real_remove(force=force, v=v)

            new.remove = stuck_remove
            made.append(new)
            raise orchestrator.ContainerRuntimeError("start failed; the previous container is kept as -replaced")

        with (
            patch.object(orchestrator, "deploy_raw", side_effect=failed_and_stuck),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        (failed,) = made
        # The retry, while Docker still refuses to remove the failed container.
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="Nothing was changed"):
            _deploy("honeygain")
        assert earner.id in docker.by_id and earner.name.endswith(orchestrator.REPLACED_SUFFIX)
        assert failed.id in docker.by_id and failed.status == "created"
        # Once Docker can, the heartbeat gives the copy its name back and starts it.
        refused["on"] = False
        proxy_tunnel.status()
        assert failed.id not in docker.by_id
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_a_retry_once_the_failed_container_can_go_settles_it_first_and_deploys(self, docker):
        """Control: the aside is settled under the proxy lock, so a retry that can go ahead replaces the copy itself."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")

        def failed_and_left(*, slug, image, env, network_mode, labels, name, **_kw):
            earner.stop()
            earner.rename(f"{name}{orchestrator.REPLACED_SUFFIX}")
            created = docker.create(
                image=image, name=name, labels={**labels, LABEL_SERVICE: slug, LABEL_MANAGED: "true"}
            )
            _kw["on_created"](created.id)
            raise orchestrator.ContainerRuntimeError("start failed")

        real_remove_quietly = proxy_tunnel._remove_quietly
        with (
            patch.object(orchestrator, "deploy_raw", side_effect=failed_and_left),
            # The failed deploy's own cleanup cannot remove it; the next deploy can.
            patch.object(proxy_tunnel, "_remove_quietly", side_effect=APIError("409 removal in progress")),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        assert docker.named("cashpilot-honeygain-p3-replaced") is earner
        with patch.object(proxy_tunnel, "_remove_quietly", side_effect=real_remove_quietly):
            result = _deploy("honeygain")
        new = docker.named("cashpilot-honeygain-p3")
        assert result["container_id"] == new.id and new.status == "running"
        assert docker.named("cashpilot-honeygain-p3-replaced") is None and earner.id not in docker.by_id


class _WorkerDied(BaseException):
    """The worker process ends mid-deploy: no except Exception in _deploy runs."""


class TestReplacementSafety:
    def test_a_worker_that_dies_mid_redeploy_never_starts_a_stopped_copy(self, docker):
        """The stop stays recorded until the new earner runs, so recovery gives the old one its name back, stopped."""
        _deploy("honeygain")
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}
        earner = docker.named("cashpilot-honeygain-p3")

        def dies_after_the_move_aside(*, name, **_kw):
            earner.rename(f"{name}{orchestrator.REPLACED_SUFFIX}")
            raise _WorkerDied

        with (
            patch.object(orchestrator, "deploy_raw", side_effect=dies_after_the_move_aside),
            pytest.raises(_WorkerDied),
        ):
            _deploy("honeygain")
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        _heartbeat()
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "exited"
        _heartbeat()
        assert earner.status == "exited"

    def test_a_failed_redeploy_on_a_new_tunnel_image_keeps_the_original_earner_and_tunnel(self, docker):
        """Never a clone in its place: the old tunnel runs with the old earner inside until the new one runs."""
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named("cashpilot-honeygain-p3")
        real_create = docker.create

        def create(**kw):
            if kw["name"] == "cashpilot-honeygain-p3":
                raise APIError("500 Server Error: create failed")
            return real_create(**kw)

        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}),
            patch.object(docker, "create", side_effect=create),
            pytest.raises(APIError),
        ):
            _deploy("honeygain")
        assert docker.tunnels() == [tunnel] and tunnel.name == "cashpilot-tunnel-p3" and tunnel.status == "running"
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"
        assert _member_ids(docker, tunnel) == ["cashpilot-honeygain-p3"]

    def test_a_redeploy_on_a_new_tunnel_image_removes_the_old_tunnel_once_the_earner_runs(self, docker):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
            result = _deploy("honeygain")
        (tunnel,) = docker.tunnels()
        assert tunnel.id == result["tunnel_id"] != old.id and tunnel.name == "cashpilot-tunnel-p3"
        assert old.id not in docker.by_id
        assert docker.named("cashpilot-honeygain-p3").status == "running"

    def test_a_stale_read_of_an_aside_earner_a_deploy_restored_is_never_removed(self, docker):
        """The heartbeat listed it aside; a deploy gave it its name back before the heartbeat took the lock."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        stale = copy.copy(earner)
        stale.name = f"cashpilot-honeygain-p3{orchestrator.REPLACED_SUFFIX}"
        proxy_tunnel._settle_replaced_unless_busy(docker, stale)
        assert earner.id in docker.by_id and earner.status == "running"
        assert docker.named("cashpilot-honeygain-p3") is earner


# ---------------------------------------------------------------------------
# A failed redeploy's leftovers: the old earner and its old tunnel stay the copy
# ---------------------------------------------------------------------------


def _failing_redeploy(docker, earner, *, state="created"):
    """deploy_raw as it fails when Docker keeps the failed container: the old earner stays aside.

    ``state`` is what the failed one is left in: "created" (its start was
    refused) or "exited" (its start got no answer and it exited; _await_start
    reports a failure). Returns (deploy_raw stub, the failed containers, a
    switch that lets Docker remove them)."""
    refused = {"on": True}
    made: list[FakeContainer] = []

    def deploy_raw(*, slug, image, env, network_mode, labels, name, **_kw):
        earner.stop()
        earner.rename(f"{name}{orchestrator.REPLACED_SUFFIX}")
        failed = docker.create(
            image=image,
            name=name,
            network_mode=network_mode,
            labels={**labels, LABEL_SERVICE: slug, LABEL_MANAGED: "true"},
        )
        _kw["on_created"](failed.id)
        if state == "exited":
            failed.start()
            failed.stop()
        real_remove = failed.remove

        def stuck_remove(force=False, v=False):
            if refused["on"]:
                raise APIError("409 Client Error: removal of container is already in progress")
            real_remove(force=force, v=v)

        failed.remove = stuck_remove
        made.append(failed)
        raise orchestrator.ContainerRuntimeError("did not start; the previous container is kept as -replaced")

    return deploy_raw, made, refused


class TestFailedRedeployLeftovers:
    def test_an_exited_replacement_docker_will_not_remove_never_costs_the_old_earner(self, docker):
        """A start with no answer that then exited is a failed deploy: the predecessor is kept, then restored."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        stub, made, refused = _failing_redeploy(docker, earner, state="exited")
        with (
            patch.object(orchestrator, "deploy_raw", side_effect=stub),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        (failed,) = made
        assert earner.id in docker.by_id and earner.name.endswith(orchestrator.REPLACED_SUFFIX)
        # While Docker keeps it, the heartbeat neither removes the copy aside nor starts the failed one.
        _heartbeat()
        assert earner.id in docker.by_id and failed.status == "exited"
        refused["on"] = False
        _heartbeat()
        assert failed.id not in docker.by_id
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_control_a_replacement_that_ran_beside_a_leftover_aside_is_the_copy(self, docker):
        """A redeploy that went through and could not remove the old earner: the old one goes, as before."""
        _deploy("honeygain")
        old = docker.named("cashpilot-honeygain-p3")
        old.remove = lambda force=False, v=False: (_ for _ in ()).throw(APIError("500 removal failed"))
        _deploy("honeygain")
        new = docker.named("cashpilot-honeygain-p3")
        new.stop()  # it ran, then exited: still the copy
        del old.remove
        _heartbeat()
        assert old.id not in docker.by_id and docker.named("cashpilot-honeygain-p3") is new

    def test_a_worker_that_dies_after_the_tunnel_is_retired_keeps_the_earner_on_the_next_start(self, docker):
        """The old earner stays in its old tunnel under the retired name: a start gives that tunnel its name back."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        old_tunnel = docker.named("cashpilot-tunnel-p3")
        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}),
            patch.object(orchestrator, "deploy_raw", side_effect=_WorkerDied),
            pytest.raises(_WorkerDied),
        ):
            _deploy("honeygain")
        assert old_tunnel.name == "cashpilot-tunnel-p3" + proxy_tunnel.RETIRED_SUFFIX
        _heartbeat()
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}
        proxy_tunnel.start("honeygain", 3, _socks())
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"
        assert old_tunnel.name == "cashpilot-tunnel-p3" and _member_ids(docker, old_tunnel) == [
            "cashpilot-honeygain-p3"
        ]
        assert docker.tunnels() == [old_tunnel]

    def test_a_failed_redeploy_on_a_new_tunnel_image_whose_failed_earner_docker_keeps_loses_nothing(self, docker):
        """The new tunnel still holds the failed earner, so the old one keeps the retired name; a start reclaims it."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        old_tunnel = docker.named("cashpilot-tunnel-p3")
        stub, made, refused = _failing_redeploy(docker, earner)
        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}),
            patch.object(orchestrator, "deploy_raw", side_effect=stub),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        (failed,) = made
        assert old_tunnel.name.endswith(proxy_tunnel.RETIRED_SUFFIX)
        # A start while Docker still keeps the failed earner starts nothing.
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="Nothing was changed"):
            proxy_tunnel.start("honeygain", 3, _socks())
        assert failed.status == "created" and earner.name.endswith(orchestrator.REPLACED_SUFFIX)
        refused["on"] = False
        proxy_tunnel.start("honeygain", 3, _socks())
        assert failed.id not in docker.by_id
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"
        assert old_tunnel.name == "cashpilot-tunnel-p3" and docker.tunnels() == [old_tunnel]


def _aside_that_cannot_be_settled(docker):
    """An old earner aside whose rename back Docker refuses, with its name free."""
    earner = _left_aside(docker)
    real_rename = earner.rename

    def refused(new):
        if new == "cashpilot-honeygain-p3":
            raise APIError("500 Server Error: rename failed")
        real_rename(new)

    earner.rename = refused
    return earner


class TestAnAsideTheHeartbeatCannotSettle:
    def test_it_is_listed_as_the_copy_with_no_digest_and_never_started(self, docker):
        earner = _aside_that_cannot_be_settled(docker)
        with patch.object(orchestrator, "_identity_entry", return_value={"identity_digest": "d"}):
            (entry,) = _heartbeat()
        assert entry["name"] == "cashpilot-honeygain-p3" and entry["status"] == "exited"
        assert "routed_move" not in entry
        assert entry["container_id"] == earner.short_id and "identity_digest" not in entry
        assert earner.status == "exited"

    def test_the_tunnel_identifies_a_routed_earner_when_the_route_marker_is_gone(self, docker):
        with patch.object(proxy_tunnel.route_gate, "routed", return_value={"honeygain": 3}):
            earner = _aside_that_cannot_be_settled(docker)

        (entry,) = _heartbeat()

        assert entry["container_id"] == earner.short_id
        assert entry["routed_move"] is True

    def test_control_a_settled_aside_is_listed_with_its_digest(self, docker):
        earner = _left_aside(docker)
        with patch.object(orchestrator, "_identity_entry", return_value={"identity_digest": "d"}):
            (entry,) = _heartbeat()
        assert entry["name"] == "cashpilot-honeygain-p3" and entry["identity_digest"] == "d"
        assert earner.status == "running"

    def test_the_ui_keeps_an_expired_hold_while_the_copy_is_aside(self, docker):
        """Listed with no digest, the copy proves nothing: an unanswered deploy's hold is not let go."""
        from app import main

        _aside_that_cannot_be_settled(docker)
        entries = _heartbeat()
        for entry in entries:
            entry["routed"] = True  # worker_api._mark_routed, for a routed service
        containers = main._ledger_containers([], {"proxied": entries})
        hold = {"slug": "honeygain", "copy": 1, "env": {"K": "new"}, "age": 10**9, "instance": "pending-1"}
        settle = AsyncMock()
        with (
            patch.object(main.database, "pending_identities", AsyncMock(return_value=[hold])),
            patch.object(main, "_identity_digest_keys", AsyncMock(return_value=["k"])),
            patch.object(main.database, "active_identity_values", AsyncMock(return_value={"1": {"K": "old"}})),
            patch.object(main.database, "settle_pending_identities", settle),
        ):
            asyncio.run(main._settle_pending_identities(7, containers, complete=True, deadline=True))
        settle.assert_not_awaited()


# ---------------------------------------------------------------------------
# A failed redeploy whose outcome cannot be read or recorded keeps the old earner
# ---------------------------------------------------------------------------


class TestAFailureThatCannotBeRecorded:
    def test_a_read_that_fails_after_deploy_raw_never_costs_the_old_earner(self, docker):
        """The daemon that did not answer the start does not answer the read either: the copy aside stays."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        stub, made, refused = _failing_redeploy(docker, earner, state="exited")
        reads = {"left": 0}

        def failing_once():
            if made and reads["left"] == 0:
                reads["left"] = 1
                return True
            return False

        with (
            patch.object(orchestrator, "deploy_raw", side_effect=stub),
            _get_fails(docker, "cashpilot-honeygain-p3", failing_once),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        (failed,) = made
        assert reads["left"] == 1
        _heartbeat()
        assert earner.id in docker.by_id and failed.status == "exited"
        refused["on"] = False
        _heartbeat()
        assert failed.id not in docker.by_id
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_a_failure_marker_the_disk_refuses_never_costs_the_old_earner(self, docker, tmp_path):
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        stub, made, refused = _failing_redeploy(docker, earner, state="exited")
        with (
            patch.object(proxy_tunnel, "FAILED_MARKER", str(tmp_path / "no-such-dir" / "failed")),
            patch.object(orchestrator, "deploy_raw", side_effect=stub),
        ):
            with pytest.raises(orchestrator.ContainerRuntimeError):
                _deploy("honeygain")
            (failed,) = made
            with patch.object(orchestrator, "_identity_entry", return_value={"identity_digest": "d"}):
                (entry,) = _heartbeat()
            assert earner.id in docker.by_id and failed.status == "exited"
            # The copy reported is the one kept aside, never the failed one, and with no identity proof.
            assert entry["container_id"] == earner.short_id and "identity_digest" not in entry
            refused["on"] = False
            _heartbeat()
        assert failed.id not in docker.by_id
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_a_kept_record_the_disk_refuses_refuses_the_redeploy_before_anything_changes(self, docker, tmp_path):
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        with (
            patch.object(proxy_tunnel, "KEPT_MARKER", str(tmp_path / "no-such-dir" / "kept")),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="left as it was"),
        ):
            _deploy("honeygain")
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"

    def test_a_failed_first_deploy_docker_keeps_is_never_started(self, docker):
        """No old earner to keep: the failed one is not the copy, so the heartbeat removes it, never starts it."""
        _deploy("earnapp")
        refused = {"on": True}
        made: list[FakeContainer] = []

        def deploy_raw(*, slug, image, env, network_mode, labels, name, **_kw):
            failed = docker.create(
                image=image,
                name=name,
                network_mode=network_mode,
                labels={**labels, LABEL_SERVICE: slug, LABEL_MANAGED: "true"},
            )
            _kw["on_created"](failed.id)
            real_remove = failed.remove

            def stuck_remove(force=False, v=False):
                if refused["on"]:
                    raise APIError("409 Client Error: removal of container is already in progress")
                real_remove(force=force, v=v)

            failed.remove = stuck_remove
            made.append(failed)
            raise orchestrator.ContainerRuntimeError("did not start")

        with (
            patch.object(orchestrator, "deploy_raw", side_effect=deploy_raw),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        (failed,) = made
        assert failed.status == "created"
        _heartbeat()
        assert failed.status == "created"
        refused["on"] = False
        _heartbeat()
        assert failed.id not in docker.by_id

    def test_a_copy_kept_in_a_retired_tunnel_is_not_cloned_by_another_copys_deploy(self, docker):
        """Its tunnel gets its name back and is used in place: the copy inside keeps its writable layer."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        old_tunnel = docker.named("cashpilot-tunnel-p3")
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
            with (
                patch.object(orchestrator, "deploy_raw", side_effect=_WorkerDied),
                pytest.raises(_WorkerDied),
            ):
                _deploy("honeygain")
            assert old_tunnel.name == "cashpilot-tunnel-p3" + proxy_tunnel.RETIRED_SUFFIX
            _deploy("earnapp")
        assert docker.named("cashpilot-honeygain-p3") is earner and earner.status == "running"
        assert old_tunnel.name == "cashpilot-tunnel-p3"
        assert _member_ids(docker, old_tunnel) == ["cashpilot-earnapp-p3", "cashpilot-honeygain-p3"]

    def test_an_earner_moved_aside_after_the_listing_is_never_started_under_the_aside_name(self, docker):
        """The heartbeat listed it under the copy's name; a deploy moved it aside and left a failed one there."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner.stop()
        listed = copy.copy(earner)
        earner.rename(f"cashpilot-honeygain-p3{orchestrator.REPLACED_SUFFIX}")
        docker.create(
            image="honeygain/honeygain:1",
            name="cashpilot-honeygain-p3",
            network_mode=f"container:{tunnel.id}",
            labels={**earner.labels},
        )
        starts = listed.starts
        proxy_tunnel._start_when_ready(listed, tunnel, "honeygain", ready=True)
        # The fake's start acts on the model it is called on, as docker-py's acts on the container's id.
        assert listed.starts == starts and listed.status == "exited"
        assert earner.name.endswith(orchestrator.REPLACED_SUFFIX)

    def test_an_earner_whose_tunnel_restarts_during_its_start_is_stopped_again(self, docker):
        """The read said ready, then the tunnel restarted before the start: its new run may have no firewall yet."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner.stop()
        real_start = earner.start

        def start():
            tunnel.attrs["State"]["StartedAt"] = "9999-01-01T00:00:00Z"  # a new run of the tunnel
            real_start()

        earner.start = start
        proxy_tunnel._start_when_ready(earner, tunnel, "honeygain", ready=True)
        assert earner.status == "exited"

    def test_control_an_earner_whose_tunnel_stays_on_its_run_is_started(self, docker):
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner.stop()
        proxy_tunnel._start_when_ready(earner, tunnel, "honeygain", ready=True)
        assert earner.status == "running"

    def test_an_unreadable_failure_record_removes_no_earner(self, docker, tmp_path):
        """Not known whether a deploy failed: nothing is started, and nothing is removed for it."""
        _deploy("honeygain")
        earner = docker.named("cashpilot-honeygain-p3")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner.stop()
        unreadable = tmp_path / "failed-dir"
        unreadable.mkdir()  # reading a folder raises IsADirectoryError, an OSError
        with patch.object(proxy_tunnel, "FAILED_MARKER", str(unreadable)):
            proxy_tunnel._start_when_ready(earner, tunnel, "honeygain", ready=True)
        assert earner.id in docker.by_id and earner.status == "exited"

    def test_a_failed_first_deploy_whose_failure_cannot_be_recorded_is_never_started(self, docker, tmp_path):
        """The deploy recorded it was in flight before it created anything: a missing failure record proves nothing."""
        _deploy("earnapp")
        refused = {"on": True}
        made: list[FakeContainer] = []

        def deploy_raw(*, slug, image, env, network_mode, labels, name, **_kw):
            failed = docker.create(
                image=image,
                name=name,
                network_mode=network_mode,
                labels={**labels, LABEL_SERVICE: slug, LABEL_MANAGED: "true"},
            )
            _kw["on_created"](failed.id)
            real_remove = failed.remove

            def stuck_remove(force=False, v=False):
                if refused["on"]:
                    raise APIError("409 Client Error: removal of container is already in progress")
                real_remove(force=force, v=v)

            failed.remove = stuck_remove
            made.append(failed)
            raise orchestrator.ContainerRuntimeError("did not start")

        with (
            patch.object(proxy_tunnel, "FAILED_MARKER", str(tmp_path / "no-such-dir" / "failed")),
            patch.object(orchestrator, "deploy_raw", side_effect=deploy_raw),
        ):
            with pytest.raises(orchestrator.ContainerRuntimeError):
                _deploy("honeygain")
            (failed,) = made
            with patch.object(orchestrator, "_identity_entry", return_value={"identity_digest": "d"}):
                entries = _heartbeat()
            assert failed.status == "created"
            assert all("identity_digest" not in e for e in entries if e["slug"] == "honeygain")
            refused["on"] = False
            _heartbeat()
        assert failed.id not in docker.by_id
        assert docker.named("cashpilot-earnapp-p3").status == "running"

    def test_a_first_deploy_whose_record_the_disk_refuses_creates_nothing(self, docker, tmp_path):
        _deploy("earnapp")
        with (
            patch.object(proxy_tunnel, "NEW_MARKER", str(tmp_path / "no-such-dir" / "new")),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="left as it was"),
        ):
            _deploy("honeygain")
        assert docker.named("cashpilot-honeygain-p3") is None


# ---------------------------------------------------------------------------
# A deploy reported as done is never undone by a record it left behind
# ---------------------------------------------------------------------------

NAME = "cashpilot-honeygain-p3"


@contextlib.contextmanager
def _clearing_fails(marker: str):
    """Writes to proxy_tunnel.<marker> that drop an entry raise OSError; writes that add one still work."""
    real = proxy_tunnel._write_names
    on = {"on": True}

    def write(path, names):
        if on["on"] and path == getattr(proxy_tunnel, marker) and not proxy_tunnel._read_names(path) <= set(names):
            raise OSError(28, "No space left on device")
        real(path, names)

    with patch.object(proxy_tunnel, "_write_names", side_effect=write):
        yield on


def _refuse_removal(container, times: int | None = None):
    """Docker refuses to remove ``container``: every time, or the first ``times`` times."""
    real_remove = container.remove
    left = {"n": times}

    def remove(force=False, v=False):
        if left["n"] is None or left["n"] > 0:
            if left["n"] is not None:
                left["n"] -= 1
            raise APIError("500 Server Error: removal failed")
        real_remove(force=force, v=v)

    container.remove = remove


class TestADeployReportedDoneStaysDone:
    def test_a_retry_while_the_copy_aside_cannot_get_its_name_back_is_refused(self, docker):
        """The old earner aside is the copy while the name is free: a deploy now would be undone by the heartbeat."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        real_rename = earner.rename
        refused = {"on": True}

        def rename(new):
            if new == NAME and refused["on"]:
                raise APIError("500 Server Error: rename failed")
            real_rename(new)

        earner.rename = rename

        def fails_after_the_move_aside(*, name, **_kw):
            earner.stop()
            earner.rename(f"{name}{orchestrator.REPLACED_SUFFIX}")
            raise orchestrator.ContainerRuntimeError("create failed")

        with (
            patch.object(orchestrator, "deploy_raw", side_effect=fails_after_the_move_aside),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        assert earner.name == NAME + orchestrator.REPLACED_SUFFIX
        assert earner.id in proxy_tunnel._read_names(proxy_tunnel.KEPT_MARKER)
        creates = sum(1 for e in docker.events if e == ("create", NAME))
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="could not be put back"):
            _deploy("honeygain")
        assert docker.named(NAME) is None and sum(1 for e in docker.events if e == ("create", NAME)) == creates
        assert earner.name == NAME + orchestrator.REPLACED_SUFFIX
        assert earner.id in proxy_tunnel._read_names(proxy_tunnel.KEPT_MARKER)
        # Once Docker renames again, the heartbeat puts the copy back; a later deploy then stays done.
        refused["on"] = False
        _heartbeat()
        assert docker.named(NAME) is earner and earner.status == "running"
        result = _deploy("honeygain")
        new = docker.named(NAME)
        assert result["container_id"] == new.id != earner.id
        _heartbeat()
        assert docker.named(NAME) is new and new.status == "running" and earner.id not in docker.by_id

    def test_a_success_whose_kept_record_cannot_be_cleared_removes_the_old_earner_itself(self, docker):
        """deploy_raw could not remove the old earner and the record keeping it cannot go: it is removed instead."""
        _deploy("honeygain")
        old = docker.named(NAME)
        _refuse_removal(old, times=1)  # deploy_raw's removal only
        with _clearing_fails("KEPT_MARKER"):
            result = _deploy("honeygain")
            new = docker.named(NAME)
            assert result["container_id"] == new.id and new.status == "running"
            _heartbeat()
        assert docker.named(NAME) is new and new.status == "running" and old.id not in docker.by_id

    def test_a_success_that_can_neither_clear_its_record_nor_remove_the_old_earner_is_undone(self, docker):
        """Nothing can make the new earner the copy for good: the deploy fails, and the old earner is the copy."""
        _deploy("honeygain")
        old = docker.named(NAME)
        _refuse_removal(old)
        with _clearing_fails("KEPT_MARKER"):
            with pytest.raises(proxy_tunnel.ProxyTunnelError, match="previous copy"):
                _deploy("honeygain")
            assert docker.named(NAME) is old and old.status == "running"
            assert [c for c in docker.by_id.values() if c.name.startswith(NAME)] == [old]
            _heartbeat()
        assert docker.named(NAME) is old and old.status == "running"

    def test_control_a_kept_record_that_cannot_be_cleared_after_the_old_earner_went_is_a_success(self, docker):
        _deploy("honeygain")
        old = docker.named(NAME)
        with _clearing_fails("KEPT_MARKER"):
            result = _deploy("honeygain")
            _heartbeat()
        new = docker.named(NAME)
        assert result["container_id"] == new.id and new.status == "running" and old.id not in docker.by_id

    def test_a_first_deploy_whose_record_cannot_be_cleared_is_undone(self, docker):
        """Its record would keep the new earner from ever starting again: reported as failed, and removed."""
        _deploy("earnapp")
        with _clearing_fails("NEW_MARKER"):
            with pytest.raises(proxy_tunnel.ProxyTunnelError):
                _deploy("honeygain")
            assert docker.named(NAME) is None
            _heartbeat()
        assert docker.named(NAME) is None

    def test_a_first_deploy_a_worker_died_in_is_removed_never_kept(self, docker):
        """The deploy never said it went through: its earner goes, as a redeploy's is undone."""
        _deploy("earnapp")
        real = orchestrator.deploy_raw.side_effect

        def dies_after_the_start(**kw):
            real(**kw)
            raise _WorkerDied

        with patch.object(orchestrator, "deploy_raw", side_effect=dies_after_the_start), pytest.raises(_WorkerDied):
            _deploy("honeygain")
        assert docker.named(NAME).status == "running"
        with patch.object(orchestrator, "_identity_entry", return_value={"identity_digest": "d"}):
            entries = _heartbeat()
        assert docker.named(NAME) is None
        assert all("identity_digest" not in e for e in entries if e["slug"] == "honeygain")

    def test_control_a_first_deploy_clears_its_record(self, docker):
        _deploy("honeygain")
        assert proxy_tunnel._read_names(proxy_tunnel.NEW_MARKER) == set()
        _heartbeat()
        assert docker.named(NAME).status == "running"

    def test_a_redeploy_whose_new_record_cannot_be_read_leaves_the_copy_as_it_was(self, docker, tmp_path):
        """Read before deploy_raw: undoing after it would remove the new earner with the old one already gone."""
        _deploy("honeygain")
        old = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        (tmp_path / "new-dir").mkdir()
        with (
            patch.object(proxy_tunnel, "NEW_MARKER", str(tmp_path / "new-dir")),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="left as it was"),
        ):
            _deploy("honeygain")
        assert docker.named(NAME) is old and old.status == "running"
        assert docker.named("cashpilot-tunnel-p3") is tunnel and tunnel.status == "running"

    def test_a_redeploy_whose_new_record_is_not_text_leaves_the_copy_as_it_was(self, docker, tmp_path):
        _deploy("honeygain")
        old = docker.named(NAME)
        marker = tmp_path / "new-garbled"
        marker.write_bytes(b"\xff\xfe\x00garbled\n")
        with (
            patch.object(proxy_tunnel, "NEW_MARKER", str(marker)),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="left as it was"),
        ):
            _deploy("honeygain")
        assert docker.named(NAME) is old and old.status == "running"

    def test_a_kept_record_that_cannot_be_cleared_with_the_aside_unreadable_is_a_success(self, docker):
        """The old earner is gone by id: the deploy went through, whatever a name lookup answers."""
        _deploy("honeygain")
        old = docker.named(NAME)
        real_get = docker.get

        def get(key):
            if key == NAME + orchestrator.REPLACED_SUFFIX and old.id not in docker.by_id:
                raise APIError("500 Server Error: daemon busy")
            return real_get(key)

        with _clearing_fails("KEPT_MARKER"), patch.object(docker, "get", side_effect=get):
            result = _deploy("honeygain")
        new = docker.named(NAME)
        assert result["container_id"] == new.id and new.status == "running" and old.id not in docker.by_id
        _heartbeat()
        assert docker.named(NAME) is new and new.status == "running"

    def test_a_failed_commit_never_removes_the_new_earner_once_the_old_one_may_be_gone(self, docker):
        """Not known whether the old earner is still here: the new one stays, never the box left with no copy."""
        _deploy("honeygain")
        old = docker.named(NAME)
        old_id = old.id
        real_get = docker.get

        def get(key):
            if key == old_id and old_id not in docker.by_id:
                raise APIError("500 Server Error: daemon busy")
            return real_get(key)

        with _clearing_fails("KEPT_MARKER"), patch.object(docker, "get", side_effect=get):
            with pytest.raises(proxy_tunnel.ProxyTunnelError):
                _deploy("honeygain")
            new = docker.named(NAME)
            assert new is not None and new.id != old_id and new.status == "running"
        _heartbeat()
        assert docker.named(NAME) is new and new.status == "running"

    def test_a_container_under_the_aside_name_that_is_not_this_copy_never_blocks_a_deploy(self, docker):
        """Only this copy's own old earner aside is the copy; anything else is deploy_raw's to handle."""
        _deploy("earnapp")
        docker.create(
            name=NAME + orchestrator.REPLACED_SUFFIX,
            labels={LABEL_MANAGED: "true", LABEL_SERVICE: "honeygain"},
            network_mode="bridge",
        )
        result = _deploy("honeygain")
        new = docker.named(NAME)
        assert result["container_id"] == new.id and new.status == "running"

    def test_a_manual_start_never_runs_an_earner_a_first_deploy_died_in(self, docker):
        """Recorded in NEW_MARKER: it never was the copy, so a start refuses it as the heartbeat would."""
        _deploy("earnapp")
        real = orchestrator.deploy_raw.side_effect

        def dies_after_the_start(**kw):
            real(**kw)
            raise _WorkerDied

        with patch.object(orchestrator, "deploy_raw", side_effect=dies_after_the_start), pytest.raises(_WorkerDied):
            _deploy("honeygain")
        left = docker.named(NAME)
        left.stop()
        starts = left.starts
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="did not finish"):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert left.status == "exited" and left.starts == starts

    def test_a_redeploy_never_needs_the_new_record_once_the_old_earner_is_gone(self, docker):
        """Unreadable only after deploy_raw removed the old earner: never named there, so the deploy stands."""
        _deploy("honeygain")
        old = docker.named(NAME)
        real_read = proxy_tunnel._read_names
        real_raw = orchestrator.deploy_raw.side_effect
        broken = []

        def read(path):
            if broken and path == proxy_tunnel.NEW_MARKER:
                raise OSError(5, "Input/output error")
            return real_read(path)

        def raw(**kw):
            result = real_raw(**kw)
            broken.append(True)
            return result

        with (
            patch.object(proxy_tunnel, "_read_names", side_effect=read),
            patch.object(orchestrator, "deploy_raw", side_effect=raw),
        ):
            result = _deploy("honeygain")
        new = docker.named(NAME)
        assert result["container_id"] == new.id and new.status == "running" and old.id not in docker.by_id
        _heartbeat()
        assert docker.named(NAME) is new and new.status == "running"


class TestAnEarnerNeverStartsInATunnelNotReady:
    @pytest.mark.parametrize("marker", ["FAILED_MARKER", "NEW_MARKER"])
    def test_a_marker_read_that_fails_once_starts_nothing(self, docker, marker):
        """After a reboot: the tunnel runs but has not written /run/ready, and one read of a record fails."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        earner.status = "exited"  # Docker does not start a proxied earner after a reboot
        real_read = proxy_tunnel._read_names
        left = {"n": 1}

        def read(path):
            if path == getattr(proxy_tunnel, marker) and left["n"]:
                left["n"] -= 1
                raise OSError(24, "Too many open files")
            return real_read(path)

        with patch.object(docker, "ready", return_value=False):
            _heartbeat()  # control: no read error, nothing starts
            assert earner.status == "exited"
            with patch.object(proxy_tunnel, "_read_names", side_effect=read):
                _heartbeat()
            assert left["n"] == 0 and earner.status == "exited"
        _heartbeat()
        assert earner.status == "running"


class TestAStaleFirstDeployRecord:
    @staticmethod
    def _dead_first_deploy(docker):
        """A first deploy the worker died in after its earner started: NAME stays recorded in NEW_MARKER."""
        _deploy("earnapp")
        real = orchestrator.deploy_raw.side_effect

        def dies_after_the_start(**kw):
            real(**kw)
            raise _WorkerDied

        with patch.object(orchestrator, "deploy_raw", side_effect=dies_after_the_start), pytest.raises(_WorkerDied):
            _deploy("honeygain")
        assert NAME in proxy_tunnel._read_names(proxy_tunnel.NEW_MARKER)
        return docker.named(NAME)

    def test_a_redeploy_whose_record_cannot_be_cleared_never_loses_its_replacement(self, docker):
        """The record named the copy, not the replacement: the replacement stays, and nothing removes it later."""
        left = self._dead_first_deploy(docker)
        real_raw = orchestrator.deploy_raw.side_effect
        with _clearing_fails("NEW_MARKER") as clearing:
            clearing["on"] = False

            def raw(**kw):
                result = real_raw(**kw)
                clearing["on"] = True  # the predecessor is gone; now no record can be cleared
                return result

            with patch.object(orchestrator, "deploy_raw", side_effect=raw):
                result = _deploy("honeygain")
            new = docker.named(NAME)
            assert new is not None and result["container_id"] == new.id and left.id not in docker.by_id
            _heartbeat()
            assert docker.named(NAME) is new and new.status == "running"
        _heartbeat()
        assert docker.named(NAME) is new and new.status == "running"

    def test_control_a_failed_redeploy_still_takes_the_dead_first_deploys_earner_for_no_copy(self, docker):
        """Bound to that earner, the record still says it is not the copy once a failed redeploy puts it back."""
        left = self._dead_first_deploy(docker)
        with (
            patch.object(orchestrator, "deploy_raw", side_effect=orchestrator.ContainerRuntimeError("no start")),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        assert left.id not in docker.by_id and docker.named(NAME) is None  # put back, then removed, never started
        _heartbeat()
        assert docker.named(NAME) is None

    def test_a_record_the_disk_will_not_bind_refuses_the_redeploy_before_anything_changes(self, docker):
        left = self._dead_first_deploy(docker)
        with _clearing_fails("NEW_MARKER"), pytest.raises(proxy_tunnel.ProxyTunnelError, match="left as it was"):
            _deploy("honeygain")
        assert docker.named(NAME) is left
        assert proxy_tunnel._read_names(proxy_tunnel.NEW_MARKER) == {NAME}


class TestARouteNeverTakesACopysIdentity:
    """A routed deploy replaced the copy through the same proxy and kept its live <vol>-p<id> mount, so the service
    ran on the copy's identity, and leaving the route brought its own back: a new node on every switch."""

    @staticmethod
    def _keep_targets(docker, before, after):
        with patch.object(proxy_tunnel.route_gate, "routed", return_value={"mysterium": 3} if before else {}):
            _deploy("mysterium")
        calls = []
        fake = _fake_deploy_raw(docker)

        def deploy_raw(**kw):
            calls.append(kw)
            return fake(**kw)

        with (
            patch.object(proxy_tunnel.route_gate, "routed", return_value={"mysterium": 3} if after else {}),
            patch.object(orchestrator, "deploy_raw", side_effect=deploy_raw),
        ):
            _deploy("mysterium")
        return calls[-1].get("keep_targets", "unset")

    @pytest.mark.parametrize(("before", "after"), [(False, True), (True, False)])
    def test_a_switch_between_copy_and_route_keeps_no_live_mount(self, docker, before, after):
        assert self._keep_targets(docker, before, after) == set()

    @pytest.mark.parametrize("routed", [False, True])
    def test_control_a_redeploy_of_the_same_kind_keeps_its_live_mounts(self, docker, routed):
        assert self._keep_targets(docker, routed, routed) in (None, "unset")

    @staticmethod
    def _keep_targets_with_the_tunnel_gone(docker, before, after, mounts=None):
        """As above, with the old earner's tunnel removed between the deploys (a prune, a docker rm).

        ``mounts`` replaces the old earner's live mounts (one made or edited by hand)."""

        def deploy(routed):
            volume = "mysterium-data" if routed else "mysterium-data-p3"
            earner = {
                "image": "mysterium/mysterium:1",
                "env": {"K": "m"},
                "volumes": {volume: {"bind": "/data", "mode": "rw"}},
            }
            with patch.object(proxy_tunnel.route_gate, "routed", return_value={"mysterium": 3} if routed else {}):
                return proxy_tunnel.deploy("mysterium", 3, earner, _socks(), None)

        deploy(before)
        old = docker.named("cashpilot-mysterium-p3")
        if mounts is not None:
            old.attrs["Mounts"] = mounts
        tunnel_id = old.attrs["HostConfig"]["NetworkMode"].removeprefix("container:")
        del docker.by_id[tunnel_id]
        calls = []
        fake = _fake_deploy_raw(docker)

        def deploy_raw(**kw):
            calls.append(kw)
            return fake(**kw)

        with patch.object(orchestrator, "deploy_raw", side_effect=deploy_raw):
            deploy(after)
        return calls[-1].get("keep_targets", "unset")

    @pytest.mark.parametrize(("before", "after"), [(False, True), (True, False)])
    def test_a_switch_whose_old_tunnel_is_gone_keeps_no_live_mount(self, docker, before, after):
        assert self._keep_targets_with_the_tunnel_gone(docker, before, after) == set()

    @pytest.mark.parametrize("routed", [False, True])
    def test_control_a_same_kind_redeploy_whose_tunnel_is_gone_keeps_its_live_mounts(self, docker, routed):
        assert self._keep_targets_with_the_tunnel_gone(docker, routed, routed) in (None, "unset")

    BIND_ONLY = [{"Type": "bind", "Source": "/mnt/myst", "Destination": "/data", "RW": True}]

    def test_a_routed_earner_with_only_a_host_folder_keeps_it_when_its_tunnel_is_gone(self, docker):
        """No named volume read as unknown, so the redeploy dropped the folder that holds its identity."""
        assert self._keep_targets_with_the_tunnel_gone(docker, True, True, self.BIND_ONLY) in (None, "unset")

    def test_control_a_routed_earner_with_only_a_host_folder_that_becomes_a_copy_keeps_none(self, docker):
        assert self._keep_targets_with_the_tunnel_gone(docker, True, False, self.BIND_ONLY) == set()

    def test_control_an_earner_with_no_mount_at_all_is_still_unknown(self):
        assert proxy_tunnel._routed_by_volumes(MagicMock(attrs={"Mounts": []}), 3) is None
        bind = MagicMock(attrs={"Mounts": self.BIND_ONLY})
        assert proxy_tunnel._routed_by_volumes(bind, 3) is True


class TestARetiredTunnelIsOnlyEverItsOwn:
    def test_no_slug_names_a_tunnel_another_tunnels_retired_name_could_take(self):
        """Slugs are [a-z0-9-]: a suffix with any other character is never a routed service's own tunnel."""
        assert set(proxy_tunnel.RETIRED_SUFFIX) - set("abcdefghijklmnopqrstuvwxyz0123456789-")

    def test_a_redeploy_never_moves_its_earner_for_a_service_whose_slug_ends_in_old(self, docker):
        """honeygain's old tunnel is kept aside; honeygain-old's own tunnel is never touched or taken for it."""
        with patch.object(proxy_tunnel.route_gate, "routed", return_value={"honeygain": 3, "honeygain-old": 3}):
            _deploy("honeygain-old")
            other = docker.named("cashpilot-tunnel-p3-honeygain-old")
            other_earner = docker.named("cashpilot-honeygain-old-p3")
            _deploy("honeygain")
            earner = docker.named(NAME)
            own = docker.named("cashpilot-tunnel-p3-honeygain")
            with (
                patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}),
                patch.object(orchestrator, "deploy_raw", side_effect=_WorkerDied),
                pytest.raises(_WorkerDied),
            ):
                _deploy("honeygain")
        assert docker.named(NAME) is earner and _member_ids(docker, own) == [NAME]
        assert own.name == "cashpilot-tunnel-p3-honeygain" + proxy_tunnel.RETIRED_SUFFIX
        assert docker.named("cashpilot-tunnel-p3-honeygain-old") is other and other.status == "running"
        assert _member_ids(docker, other) == ["cashpilot-honeygain-old-p3"] and other_earner.status == "running"


class TestARecoveredSharedCopyIsNeverRecreated:
    def test_a_start_runs_it_in_its_retired_tunnel_while_another_copy_holds_the_name(self, docker):
        """The new tunnel took another copy before the failed one went: the old earner starts where it is."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        old_tunnel = docker.named("cashpilot-tunnel-p3")
        stub, made, refused = _failing_redeploy(docker, earner)
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
            with (
                patch.object(orchestrator, "deploy_raw", side_effect=stub),
                pytest.raises(orchestrator.ContainerRuntimeError),
            ):
                _deploy("honeygain")
            _deploy("earnapp")
        new_tunnel = docker.named("cashpilot-tunnel-p3")
        assert new_tunnel.id != old_tunnel.id and "cashpilot-earnapp-p3" in _member_ids(docker, new_tunnel)
        refused["on"] = False
        _heartbeat()
        (failed,) = made
        assert failed.id not in docker.by_id and docker.named(NAME) is earner
        assert old_tunnel.name == "cashpilot-tunnel-p3" + proxy_tunnel.RETIRED_SUFFIX
        proxy_tunnel.stop("honeygain", 3)
        assert earner.status == "exited"
        proxy_tunnel.start("honeygain", 3, _socks())
        assert docker.named(NAME) is earner and earner.status == "running"
        assert _member_ids(docker, old_tunnel) == [NAME] and old_tunnel.status == "running"
        assert _member_ids(docker, new_tunnel) == ["cashpilot-earnapp-p3"]

    @staticmethod
    def _stopped_in_retired_tunnel(docker):
        """honeygain stopped in its old tunnel under the retired name, earnapp in the new tunnel under the name."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        old_tunnel = docker.named("cashpilot-tunnel-p3")
        stub, _made, refused = _failing_redeploy(docker, earner)
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
            with (
                patch.object(orchestrator, "deploy_raw", side_effect=stub),
                pytest.raises(orchestrator.ContainerRuntimeError),
            ):
                _deploy("honeygain")
            _deploy("earnapp")
        refused["on"] = False
        _heartbeat()
        proxy_tunnel.stop("honeygain", 3)
        assert old_tunnel.name == "cashpilot-tunnel-p3" + proxy_tunnel.RETIRED_SUFFIX
        assert old_tunnel.status == "exited" and docker.named(NAME) is earner
        return earner, old_tunnel

    def test_cap_refuses_a_retired_tunnel_that_trips_while_it_resolves_the_destination(self, docker):
        earner, retired = self._stopped_in_retired_tunnel(docker)
        starts = retired.starts
        reclaim = proxy_tunnel._reclaim_retired

        def reclaim_after_the_initial_trip_check(*args, **kwargs):
            _tripped(retired)
            return reclaim(*args, **kwargs)

        with (
            patch.object(proxy_tunnel, "_reclaim_retired", reclaim_after_the_initial_trip_check),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), unless_tripped=True)

        assert docker.named(NAME) is earner and earner.status == "exited"
        assert retired.starts == starts and proxy_tunnel.tripped(docker, retired)
        proxy_tunnel.start("honeygain", 3, _socks())
        assert docker.named(NAME) is earner and earner.status == "running"

    def test_a_start_after_a_password_change_runs_it_on_the_new_settings_and_own_ip(self, docker):
        """The retired tunnel takes the settings the owner sent and the box's current address, in place."""
        earner, old_tunnel = self._stopped_in_retired_tunnel(docker)
        proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD), "198.51.100.7")
        assert old_tunnel.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", NEW_PASSWORD)
        assert old_tunnel.files["own_ip"] == "198.51.100.7"
        assert docker.named(NAME) is earner and earner.status == "running"
        assert _member_ids(docker, old_tunnel) == [NAME] and old_tunnel.status == "running"

    @pytest.mark.parametrize("password", [PASSWORD, NEW_PASSWORD])
    def test_a_failed_start_keeps_the_old_password_out_of_the_error(self, docker, password):
        """Its log holds the old password; the error the UI shows never does, whether or not it changed."""
        earner, old_tunnel = self._stopped_in_retired_tunnel(docker)
        real_ready = docker.ready
        docker.ready = lambda c: c.id != old_tunnel.id and real_ready(c)  # only its own tunnel finds no exit
        old_tunnel.logs = lambda tail=5: f"tun2proxy: auth u1 {PASSWORD} refused".encode()
        with pytest.raises(proxy_tunnel.ProxyTunnelError) as caught:
            proxy_tunnel.start("honeygain", 3, _socks(password=password))
        assert "refused" in str(caught.value) and PASSWORD not in str(caught.value)
        assert earner.status == "exited" and old_tunnel.status == "exited"


class TestAnOldEarnerRemovedDespiteAnError:
    def test_a_removal_that_took_effect_but_errored_is_a_success(self, docker):
        """deploy_raw could not remove the old earner and the record cannot go; the commit's DELETE times out after it worked."""
        _deploy("honeygain")
        old = docker.named(NAME)
        real_remove = old.remove
        calls = {"n": 0}

        def remove(force=False, v=False):
            calls["n"] += 1
            if calls["n"] == 1:
                raise APIError("500 Server Error: removal failed")
            real_remove(force=force, v=v)
            raise APIError("500 Server Error: read timed out")

        old.remove = remove
        with _clearing_fails("KEPT_MARKER"):
            result = _deploy("honeygain")
            new = docker.named(NAME)
            assert result["container_id"] == new.id != old.id and new.status == "running"
            assert old.id not in docker.by_id
            _heartbeat()
        assert docker.named(NAME) is new and new.status == "running"


class TestAForeignContainerOnTheRetiredName:
    def test_a_redeploy_on_a_new_tunnel_image_is_refused_before_anything_changes(self, docker):
        """The old tunnel cannot be kept aside, so the earner would be recreated: nothing is touched instead."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        foreign = docker.create(name="cashpilot-tunnel-p3" + proxy_tunnel.RETIRED_SUFFIX, labels={}, image="x")
        before = set(docker.by_id)
        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match=r"cashpilot-tunnel-p3\.old"),
        ):
            _deploy("honeygain")
        assert set(docker.by_id) == before
        assert docker.named(NAME) is earner and earner.status == "running"
        assert docker.named("cashpilot-tunnel-p3") is tunnel and tunnel.status == "running"
        assert _member_ids(docker, tunnel) == [NAME] and foreign.name.endswith(".old")

    def test_control_without_it_the_redeploy_takes_the_new_image(self, docker):
        _deploy("honeygain")
        old = docker.named(NAME)
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
            _deploy("honeygain")
        (tunnel,) = docker.tunnels()
        assert tunnel.attrs["Config"]["Image"] == NEW_IMAGE and old.id not in docker.by_id


def _running_in_retired_tunnel(docker):
    """honeygain running in its old tunnel under the retired name, earnapp in the new tunnel under the name."""
    _deploy("honeygain")
    earner = docker.named(NAME)
    old_tunnel = docker.named("cashpilot-tunnel-p3")
    stub, _made, refused = _failing_redeploy(docker, earner)
    with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
        with (
            patch.object(orchestrator, "deploy_raw", side_effect=stub),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        _deploy("earnapp")
    refused["on"] = False
    _heartbeat()
    assert old_tunnel.name == "cashpilot-tunnel-p3" + proxy_tunnel.RETIRED_SUFFIX
    assert docker.named(NAME) is earner and earner.status == "running" and old_tunnel.status == "running"
    return earner, old_tunnel


class TestAnOwnIpChangeRestartsTheTunnel:
    """own_ip is outside the settings digest, but the leak guard reads it when the tunnel starts."""

    def test_a_running_retired_tunnel_takes_a_new_own_ip_on_the_same_settings(self, docker):
        earner, old_tunnel = _running_in_retired_tunnel(docker)
        assert old_tunnel.files["own_ip"] == ""
        starts = old_tunnel.starts
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")
        assert old_tunnel.files["own_ip"] == "198.51.100.7" and old_tunnel.starts == starts + 1
        assert docker.named(NAME) is earner and earner.status == "running"
        # Restarted into the tunnel's new run, never recreated.
        assert earner.attrs["State"]["StartedAt"] > old_tunnel.attrs["State"]["StartedAt"]
        assert _member_ids(docker, old_tunnel) == [NAME] and old_tunnel.status == "running"

    def test_the_shared_tunnel_of_a_running_copy_takes_a_new_own_ip_on_the_same_settings(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named(NAME)
        starts = tunnel.starts
        proxy_tunnel.start("honeygain", 3, _socks(), None)  # control: no address known is no change
        assert tunnel.starts == starts and tunnel.files["own_ip"] == ""
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")
        assert docker.named("cashpilot-tunnel-p3") is tunnel and tunnel.status == "running"
        assert tunnel.files["own_ip"] == "198.51.100.7" and tunnel.starts == starts + 1
        assert docker.named(NAME) is earner and earner.status == "running"
        assert earner.attrs["State"]["StartedAt"] > tunnel.attrs["State"]["StartedAt"]
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")  # the same address again: no restart
        assert tunnel.starts == starts + 1

    # An address the worker could not tell this time ('' in the files) never
    # replaces a known one: cp-tunnel's leak guard lets any exit through when
    # own_ip is empty, the box's own address too.

    @pytest.mark.parametrize("password", [PASSWORD, NEW_PASSWORD])
    def test_a_stopped_retired_tunnel_keeps_its_own_ip_when_the_address_is_unknown(self, docker, password):
        earner, old_tunnel = TestARecoveredSharedCopyIsNeverRecreated._stopped_in_retired_tunnel(docker)
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")
        proxy_tunnel.stop("honeygain", 3)
        old_tunnel.stop()
        proxy_tunnel.start("honeygain", 3, _socks(password=password), None)
        assert old_tunnel.files["own_ip"] == "198.51.100.7"
        assert old_tunnel.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", password)
        assert docker.named(NAME) is earner and earner.status == "running"

    @pytest.mark.parametrize("stopped", [True, False])
    def test_the_shared_tunnel_keeps_its_own_ip_on_a_settings_change_with_the_address_unknown(self, docker, stopped):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")
        if stopped:
            proxy_tunnel.stop("honeygain", 3)
            tunnel.stop()
        proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD), None)
        assert docker.named("cashpilot-tunnel-p3") is tunnel and tunnel.status == "running"
        assert tunnel.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", NEW_PASSWORD)
        assert tunnel.files["own_ip"] == "198.51.100.7"

    def test_a_tunnel_replaced_for_a_new_image_keeps_its_own_ip_when_the_address_is_unknown(self, docker):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
            _deploy("honeygain")  # own_ip None
        new = docker.named("cashpilot-tunnel-p3")
        assert new.id != old.id and new.attrs["Config"]["Image"] == NEW_IMAGE
        assert new.files["own_ip"] == "198.51.100.7"


class TestAnOldEarnerDockerIsStillRemoving:
    @pytest.mark.parametrize("end", ["gone", "dead"])
    def test_the_new_earner_stays_the_copy(self, docker, end):
        """The commit's DELETE times out while Docker is removing the old earner, and the record cannot go."""
        _deploy("honeygain")
        old = docker.named(NAME)
        real_remove, real_rename, real_start = old.remove, old.rename, old.start
        calls = {"n": 0}

        def remove(force=False, v=False):
            calls["n"] += 1
            if calls["n"] == 1:
                raise APIError("500 Server Error: removal failed")  # deploy_raw's own removal
            if old.status == "removing":
                raise APIError("409 Client Error: removal of container is already in progress")
            if old.status == "dead":
                return real_remove(force=force, v=v)
            old.status = "removing"
            raise APIError("500 Server Error: read timed out")

        def refused_while_removing(real):
            def call(*args):
                if old.status in ("removing", "dead"):
                    raise APIError("409 Client Error: container is dead or marked for removal")
                return real(*args)

            return call

        old.remove, old.rename, old.start = (
            remove,
            refused_while_removing(real_rename),
            refused_while_removing(real_start),
        )
        with _clearing_fails("KEPT_MARKER"):
            result = _deploy("honeygain")
            new = docker.named(NAME)
            assert result["container_id"] == new.id != old.id and new.status == "running"
            assert old.status == "removing"
            if end == "gone":
                del docker.by_id[old.id]  # the daemon finishes the removal
            else:
                old.status = "dead"  # the daemon's removal failed: it can never run again
            _heartbeat()
        assert docker.named(NAME) is new and new.status == "running"


class TestABrokenTunnelWithTheRetiredNameTaken:
    def test_a_redeploy_still_goes_through_on_a_new_tunnel(self, docker):
        """Docker cannot start the stopped tunnel again: refusing would leave the copy offline for nothing."""
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        docker.create(name="cashpilot-tunnel-p3" + proxy_tunnel.RETIRED_SUFFIX, labels={}, image="x")
        docker.broken.add(tunnel.id)  # it runs, but Docker can no longer write to or start it
        result = _deploy("honeygain", _socks(password=NEW_PASSWORD))
        current = docker.named("cashpilot-tunnel-p3")
        assert current.id != tunnel.id and current.status == "running" and result["tunnel_id"] == current.id
        assert current.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", NEW_PASSWORD)
        assert _member_ids(docker, current) == [NAME] and docker.named(NAME).status == "running"


class TestReadinessIsReadUnderTheLock:
    def test_a_tunnel_that_restarted_after_the_heartbeat_read_it_starts_nothing(self, docker):
        """The heartbeat saw /run/ready; the tunnel restarted before recovery took the lock and has no exit yet."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner.status = "exited"
        real_recover, real_ready = proxy_tunnel._recover, docker.ready
        restarted = {"on": False}

        def recover(*args, **kwargs):
            tunnel.restart()
            restarted["on"] = True
            return real_recover(*args, **kwargs)

        with (
            patch.object(docker, "ready", lambda c: not restarted["on"] and real_ready(c)),
            patch.object(proxy_tunnel, "_recover", side_effect=recover),
        ):
            _heartbeat()
        assert restarted["on"] and earner.status == "exited"
        _heartbeat()  # control: once the current run is ready, it starts
        assert earner.status == "running"


def _own_ip_read_fails(container):
    """The recorded own_ip is there, but Docker fails to hand it over (any error but "not there")."""
    real = container.get_archive

    def get_archive(path):
        if path.endswith("/own_ip"):
            raise APIError("500 Server Error: archive read timed out")
        return real(path)

    container.get_archive = get_archive


class TestAnUnreadableOwnIpIsNeverWrittenOver:
    """Taken for "none recorded", a recorded address that cannot be read was written over with an empty one,
    and cp-tunnel's leak guard lets any exit through when own_ip is empty, the box's own address too."""

    @pytest.mark.parametrize("password", [PASSWORD, NEW_PASSWORD])
    def test_a_stopped_tunnel_starts_and_keeps_the_recorded_address(self, docker, password):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named(NAME)
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")
        proxy_tunnel.stop("honeygain", 3)
        assert tunnel.status == "exited" and tunnel.files["own_ip"] == "198.51.100.7"
        _own_ip_read_fails(tunnel)
        proxy_tunnel.start("honeygain", 3, _socks(password=password), None)
        assert tunnel.files["own_ip"] == "198.51.100.7"
        assert tunnel.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", password)
        assert tunnel.status == "running" and earner.status == "running" and docker.tunnels() == [tunnel]

    def test_a_running_tunnel_on_new_settings_is_left_as_it_was(self, docker):
        """Its settings could not be put back if the new ones failed, so nothing is changed."""
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named(NAME)
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")
        files, starts = dict(tunnel.files), tunnel.starts
        _own_ip_read_fails(tunnel)
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="Could not read the tunnel's current settings"):
            _deploy("honeygain", _socks(password=NEW_PASSWORD))
        assert tunnel.files == files and tunnel.starts == starts and tunnel.status == "running"
        assert docker.named(NAME) is earner and earner.status == "running"

    def test_control_with_no_address_recorded_the_tunnel_starts_without_the_comparison(self, docker):
        """A first deploy with the address unknown: none recorded, none written, nothing to compare the exit with."""
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.stop("honeygain", 3)
        del tunnel.files["own_ip"]  # "not there" (NotFound), never a failed read
        proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD), None)
        assert tunnel.status == "running" and tunnel.files["own_ip"] == ""
        assert docker.named(NAME).status == "running"


class TestABrokenTunnelIsReplacedWithTheAddressUnknown:
    """Docker refuses to read a broken tunnel's files as it refuses to write them. Refusing the start until its
    recorded address could be read left the tunnel and its copies down for good when the worker cannot tell its
    own address (CASHPILOT_EGRESS_DETECT=off)."""

    @pytest.mark.usefixtures("detection_off")
    @pytest.mark.parametrize("recorded", ["198.51.100.7", ""])
    def test_a_start_replaces_it_and_starts_its_copies(self, docker, recorded):
        _deploy("honeygain")
        _deploy("earnfm")
        old = docker.named("cashpilot-tunnel-p3")
        old.files["own_ip"] = recorded
        _break_tunnel(docker, old)
        proxy_tunnel.start("honeygain", 3, _socks(), None)
        (tunnel,) = docker.tunnels()
        assert tunnel.id != old.id and tunnel.status == "running"
        # The old address went with the container Docker cannot read; none is compared until a start knows it.
        assert tunnel.files.get("own_ip", "") == ""
        assert _member_ids(docker, tunnel) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3"]
        assert docker.named(NAME).status == "running"
        _heartbeat()
        assert docker.named("cashpilot-earnfm-p3").status == "running"

    def test_control_a_known_address_reaches_the_replacement(self, docker):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _break_tunnel(docker, old)
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.9")
        (tunnel,) = docker.tunnels()
        assert tunnel.id != old.id and tunnel.files["own_ip"] == "198.51.100.9"

    def test_with_detection_on_a_lookup_that_failed_refuses_until_a_try_knows_the_address(self, docker):
        """The lookup failed this time (its failure is cached a while): a later start knows the address."""
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        old.files["own_ip"] = "198.51.100.7"
        _break_tunnel(docker, old)
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="Could not read the address"):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert docker.tunnels() == [old] and docker.named(NAME).attrs["HostConfig"]["NetworkMode"].endswith(old.id)
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")
        (tunnel,) = docker.tunnels()
        assert tunnel.id != old.id and tunnel.files["own_ip"] == "198.51.100.7"
        assert docker.named(NAME).status == "running"


class TestAHealthyTunnelIsNeverReplacedWithoutItsAddress:
    """A new tunnel image replaces a healthy tunnel (upgrade). One failed read of its recorded own_ip gave the new
    tunnel none, and cp-tunnel's leak guard then lets any exit through, the box's own address too; the old tunnel,
    which held the address, was removed."""

    @pytest.mark.parametrize("detection", ["on", "off"])
    def test_an_upgrade_is_refused_and_the_old_tunnel_kept(self, docker, monkeypatch, detection):
        if detection == "off":
            monkeypatch.setenv("CASHPILOT_EGRESS_DETECT", "off")
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named(NAME)
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")
        _own_ip_read_fails(tunnel)
        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="Could not read the address"),
        ):
            _deploy("honeygain")
        assert docker.tunnels() == [tunnel] and tunnel.status == "running"
        assert tunnel.files["own_ip"] == "198.51.100.7" and tunnel.attrs["Config"]["Image"] == IMAGE
        assert docker.named(NAME) is earner and earner.status == "running"

    def test_control_the_upgrade_goes_through_once_the_address_reads(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.start("honeygain", 3, _socks(), "198.51.100.7")
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": NEW_IMAGE}):
            _deploy("honeygain")
        (new,) = docker.tunnels()
        assert new.id != tunnel.id and new.files["own_ip"] == "198.51.100.7"


class TestNoTunnelRestartsByItself:
    """A run Docker starts on its own has its interface and default route before cp-tunnel's first command loads
    the drop-all table, so an earner starting into it then sends from the box's own address. No tunnel has a
    restart policy now; the worker starts one only under the proxy's lock, which every earner start holds."""

    def test_a_shared_tunnel_has_no_restart_policy(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        assert tunnel.attrs["HostConfig"]["RestartPolicy"] == {"Name": "no"}

    def test_the_heartbeat_replaces_an_older_shared_tunnel_only(self, docker):
        _deploy("honeygain")
        legacy = _legacy_pair(docker, "earnfm", proxy_id=4)
        tunnel = docker.named("cashpilot-tunnel-p3")
        for c in (tunnel, legacy):
            _made_by_an_older_worker(c)
        _heartbeat()
        (new,) = [t for t in docker.tunnels() if t.name == "cashpilot-tunnel-p3"]
        assert new.id != tunnel.id and new.attrs["HostConfig"]["RestartPolicy"] == {"Name": "no"}
        # A legacy pair's stop by an older worker left no marker: Docker keeps deciding it.
        assert docker.named(legacy.name) is legacy
        assert legacy.attrs["HostConfig"]["RestartPolicy"] == {"Name": "unless-stopped"}
        assert docker.updates == []

    def test_a_tunnel_that_went_down_is_started_by_the_heartbeat_and_its_copies_once_it_is_ready(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named(NAME)
        tunnel.stop()  # its tunnel process died; Docker does not start it again
        assert earner.status == "running"  # in a namespace with no interface left
        with patch.object(docker, "ready", return_value=False):
            _heartbeat()
            assert tunnel.status == "running" and earner.starts == 1  # nothing joins the run yet
        _heartbeat()
        assert earner.status == "running" and earner.starts == 2
        assert earner.attrs["State"]["StartedAt"] > tunnel.attrs["State"]["StartedAt"]

    def test_control_a_tunnel_whose_copies_are_all_held_stays_down(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.stop("honeygain", 3)
        tunnel.stop()
        _heartbeat()
        assert tunnel.status == "exited" and docker.named(NAME).status == "exited"

    def test_a_tunnel_start_waits_for_the_proxys_lock(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.stop()
        with proxy_tunnel._deploy_lock(3):
            _heartbeat()
            assert tunnel.status == "exited"
        _heartbeat()
        assert tunnel.status == "running"


def _made_by_an_older_worker(tunnel, image=IMAGE):
    """What a v2.5.0 worker left: unless-stopped, which the socket proxy will not let the worker take away."""
    tunnel.attrs["HostConfig"]["RestartPolicy"] = {"Name": "unless-stopped"}
    tunnel.attrs["Config"]["Image"] = image


OLD_IMAGE = "drumsergio/cashpilot-tunnel:2.1.0"


class TestAnOlderWorkersTunnelIsReplacedNeverReused:
    """The worker took the restart policy away with a container update, which the shipped socket proxy refuses on
    purpose: every tunnel an older worker made kept unless-stopped (and its old image) for good, so Docker could
    start a new run between the ready read and an earner's start. Such a tunnel is replaced now, and no earner
    starts in it meanwhile."""

    def _copies(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        old = docker.named("cashpilot-tunnel-p3")
        # A volume the earner's image declares, where it keeps its device id.
        honeygain = docker.named(NAME)
        honeygain.attrs["Mounts"] = [{"Type": "volume", "Name": "hg-data", "Destination": "/data", "RW": True}]
        proxy_tunnel.stop("earnfm", 3)
        _made_by_an_older_worker(old, OLD_IMAGE)
        return old

    def test_the_heartbeat_replaces_it_and_keeps_each_copy_as_it_was(self, docker):
        old = self._copies(docker)
        env = {n: list(docker.named(n).attrs["Config"]["Env"]) for n in (NAME, "cashpilot-earnfm-p3")}
        labels = {n: dict(docker.named(n).labels) for n in (NAME, "cashpilot-earnfm-p3")}
        _heartbeat()
        new = docker.named("cashpilot-tunnel-p3")
        assert new.id != old.id and new.name == "cashpilot-tunnel-p3"
        assert new.attrs["HostConfig"]["RestartPolicy"] == {"Name": "no"} and new.attrs["Config"]["Image"] == IMAGE
        assert new.files["proxy_auth"] == old.files["proxy_auth"] and new.files["own_ip"] == old.files["own_ip"]
        assert _member_ids(docker, new) == [NAME]
        assert _member_ids(docker, old) == ["cashpilot-earnfm-p3"]
        assert docker.named(NAME).attrs["Config"]["Env"] == [*env[NAME], "NVIDIA_VISIBLE_DEVICES=void"]
        assert docker.named("cashpilot-earnfm-p3").attrs["Config"]["Env"] == env["cashpilot-earnfm-p3"]
        for n in (NAME, "cashpilot-earnfm-p3"):
            assert docker.named(n).labels == labels[n]
        assert docker.named(NAME).kw["volumes"] == ["hg-data:/data:rw"]
        # The running copy started again in the new run, once it was ready; the stopped one stays stopped.
        assert docker.named(NAME).status == "running"
        assert docker.named(NAME).attrs["State"]["StartedAt"] > new.attrs["State"]["StartedAt"]
        assert docker.named("cashpilot-earnfm-p3").status != "running"
        assert proxy_tunnel.held() == {"cashpilot-earnfm-p3"}
        assert docker.updates == []
        _heartbeat()  # done once: the next beat leaves it as it is
        assert set(docker.tunnels()) == {old, new}

    def test_a_deploy_before_the_first_heartbeat_replaces_it_first(self, docker):
        old = self._copies(docker)
        _deploy("repocket")
        new = docker.named("cashpilot-tunnel-p3")
        assert new.id != old.id and new.attrs["HostConfig"]["RestartPolicy"] == {"Name": "no"}
        assert _member_ids(docker, new) == [NAME, "cashpilot-repocket-p3"]
        assert docker.named("cashpilot-repocket-p3").status == "running"
        assert docker.named(NAME).status == "running" and docker.named("cashpilot-earnfm-p3").status != "running"

    def test_a_redeploy_of_its_only_copy_replaces_it_and_keeps_the_old_one_until_it_runs(self, docker):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)  # its image is current: only the policy tells it apart
        _deploy("honeygain")
        new = docker.named("cashpilot-tunnel-p3")
        assert new.id != old.id and new.attrs["HostConfig"]["RestartPolicy"] == {"Name": "no"}
        assert _member_ids(docker, new) == [NAME] and docker.named(NAME).status == "running"

    @pytest.mark.parametrize("settings", ["current UI", "older UI"])
    def test_a_start_before_the_first_heartbeat_replaces_it_first(self, docker, settings):
        old = self._copies(docker)
        proxy_tunnel.stop("honeygain", 3)
        assert old.status == "exited"
        proxy_tunnel.start("earnfm", 3, _socks() if settings == "current UI" else None, None)
        new = docker.named("cashpilot-tunnel-p3")
        assert new.id != old.id and new.attrs["HostConfig"]["RestartPolicy"] == {"Name": "no"}
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        assert docker.named("cashpilot-earnfm-p3").attrs["HostConfig"]["NetworkMode"] == f"container:{new.id}"
        assert docker.named(NAME).status != "running" and proxy_tunnel.held() == {NAME}

    def test_no_earner_starts_in_it_while_it_cannot_be_replaced(self, docker):
        old = self._copies(docker)
        earner = docker.named(NAME)
        earner.stop()  # its own crash: the heartbeat would start it again
        real_start_sidecar = proxy_tunnel.start_sidecar

        tries = []

        def no_exit(*a, **kw):
            tries.append(a[1])
            raise proxy_tunnel.ProxyTunnelError("The tunnel did not reach the internet through the proxy")

        with patch.object(proxy_tunnel, "start_sidecar", no_exit):
            _heartbeat()
            _heartbeat()  # a failed try waits a few minutes for the next: the heartbeat is never held up each beat
        assert tries == ["cashpilot-tunnel-p3-next"]
        assert docker.tunnels() == [old] and earner.status == "exited" and earner.starts == 1
        assert proxy_tunnel._start_in_ready_run(earner, old, "honeygain") is False
        proxy_tunnel._replace_failed.clear()  # those minutes later
        with patch.object(proxy_tunnel, "start_sidecar", real_start_sidecar):
            _heartbeat()  # control: once the replacement proves its exit, the copy runs again
        new = docker.named("cashpilot-tunnel-p3")
        assert new.id != old.id and docker.named(NAME).status == "running"

    def test_one_that_is_down_is_replaced_never_started_as_it_is(self, docker):
        old = self._copies(docker)
        old.stop()
        starts = old.starts
        with proxy_tunnel._deploy_lock(3):
            _heartbeat()  # the lock is busy: neither replaced nor started
        assert old.status == "exited" and old.starts == starts
        _heartbeat()
        new = docker.named("cashpilot-tunnel-p3")
        assert new.id != old.id and new.status == "running"
        _heartbeat()
        assert docker.named(NAME).status == "running"

    def test_one_per_beat_so_the_heartbeat_is_late_by_one_at_most(self, docker):
        old = self._copies(docker)
        _deploy("honeygain", proxy_id=4)
        other = docker.named("cashpilot-tunnel-p4")
        _made_by_an_older_worker(other, OLD_IMAGE)
        _heartbeat()
        finals = ("cashpilot-tunnel-p3", "cashpilot-tunnel-p4")
        assert sum(docker.named(name).id in (old.id, other.id) for name in finals) == 1
        _heartbeat()
        assert not {old.id, other.id} & {docker.named(name).id for name in finals}
        assert _member_ids(docker, old) == ["cashpilot-earnfm-p3"]

    def test_a_running_one_with_no_exit_is_left_as_it_is(self, docker):
        """A new tunnel on its settings would have none either: no try holds the heartbeat up for nothing."""
        old = self._copies(docker)
        with (
            patch.object(docker, "ready", return_value=False),
            patch.object(proxy_tunnel, "start_sidecar", side_effect=AssertionError("tried")) as start_sidecar,
        ):
            _heartbeat()
        start_sidecar.assert_not_called()
        assert docker.tunnels() == [old]

    def test_control_one_whose_copies_are_all_stopped_waits_for_a_start(self, docker):
        old = self._copies(docker)
        proxy_tunnel.stop("honeygain", 3)
        _heartbeat()
        assert docker.tunnels() == [old] and old.status == "exited"

    def test_one_with_a_copy_a_redeploy_left_aside_waits_until_that_is_settled(self, docker):
        old = self._copies(docker)
        aside = docker.named("cashpilot-earnfm-p3")
        aside.rename("cashpilot-earnfm-p3" + orchestrator.REPLACED_SUFFIX)
        with patch.object(proxy_tunnel, "_settle_replaced_unless_busy"):
            _heartbeat()
        assert old in docker.tunnels() and docker.named(aside.name) is aside


class TestAStopIsNeverUndoneByATunnelStart:
    """_status read the stop markers once, without the proxy's lock, and _start_down_tunnel did not read them
    again: a Stop between the two left a tunnel running with no copy that should run in it."""

    def test_a_stop_between_the_read_and_the_tunnel_start_wins(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.stop()  # its tunnel process died; the copy should still run
        real = proxy_tunnel._failed_or_unknown

        def stop_lands_now(earner):
            proxy_tunnel.stop("honeygain", 3)  # the owner presses Stop right after the heartbeat's read
            return real(earner)

        with patch.object(proxy_tunnel, "_failed_or_unknown", stop_lands_now):
            _heartbeat()
        assert proxy_tunnel.held() == {NAME}
        assert tunnel.status == "exited" and docker.named(NAME).status == "exited"

    def test_control_with_no_stop_the_tunnel_starts(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.stop()
        _heartbeat()
        assert tunnel.status == "running"


class TestEveryEarnerStartReadsTheRun:
    """_clone_into and _put_back started an earner with a bare start(), with no look at the run it joined."""

    def test_a_clone_is_not_started_in_a_run_that_restarted_before_it(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        old = docker.named("cashpilot-tunnel-p3")
        docker.broken.add(old.id)  # it runs, but Docker can no longer write to or start it: replaced
        originals = {docker.named(n).id for n in ("cashpilot-earnfm-p3", NAME)}
        real_create, real_ready = docker.create, docker.ready
        restarted = {"on": False}

        def create(**kw):
            c = real_create(**kw)
            if kw["name"].endswith(proxy_tunnel.STAGED_SUFFIX) and kw["labels"].get(LABEL_ROLE) != "tunnel":
                real_rename = c.rename

                def rename(name):
                    real_rename(name)
                    if not restarted["on"]:
                        # The new tunnel restarts just before the first clone would start.
                        docker.by_id[kw["network_mode"].removeprefix("container:")].restart()
                        restarted["on"] = True

                c.rename = rename
            return c

        with (
            patch.object(docker, "create", side_effect=create),
            patch.object(docker, "ready", lambda c: not restarted["on"] and real_ready(c)),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="was not started"),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD), None)
        assert restarted["on"] and docker.tunnels() == [old]
        assert {docker.named(n).id for n in ("cashpilot-earnfm-p3", NAME)} == originals
        proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD), None)
        assert {docker.named(n).status for n in ("cashpilot-earnfm-p3", NAME)} == {"running"}

    @pytest.mark.parametrize("ready", [False, True])
    def test_a_copy_put_back_starts_only_in_a_ready_run(self, docker, ready):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named(NAME)
        earner.stop()
        earner.rename(NAME + proxy_tunnel.MOVING_SUFFIX)
        with patch.object(docker, "ready", return_value=ready):
            proxy_tunnel._put_back(docker, earner, NAME, True)
        assert earner.name == NAME and tunnel.status == "running"
        assert earner.status == ("running" if ready else "exited")


def _tunnel_restarts_on_start(tunnel, earner, *, then_reload_fails=False):
    """The earner's start races a restart of its tunnel (by hand: Docker starts none by itself)."""
    real_start, real_reload = earner.start, tunnel.reload
    state = {"started": False}

    def start():
        tunnel.attrs["State"]["StartedAt"] = "9999-01-01T00:00:00Z"  # a new run of the tunnel
        state["started"] = True
        real_start()

    def reload():
        if then_reload_fails and state["started"]:
            raise APIError("500 Server Error: read timed out")
        real_reload()

    earner.start = start
    tunnel.reload = reload
    return state


class TestAnEarnerNeverStaysInAnUnprovenRun:
    def test_a_failed_check_after_the_start_stops_the_earner(self, docker):
        """The tunnel restarted during the start, and the read after it failed: the run is not proven."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner.stop()
        state = _tunnel_restarts_on_start(tunnel, earner, then_reload_fails=True)
        proxy_tunnel._start_when_ready(earner, tunnel, "honeygain", ready=True)
        assert state["started"] and earner.status == "exited"

    def test_a_user_start_that_races_a_tunnel_restart_stops_the_earner(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel.stop("honeygain", 3)
        state = _tunnel_restarts_on_start(tunnel, earner)
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="was not started"):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert state["started"] and earner.status == "exited"
        assert NAME not in proxy_tunnel.held()  # the heartbeat starts it once the run it is in is ready

    def test_a_restart_into_a_tunnel_on_new_settings_that_races_a_restart_stops_the_earner(self, docker):
        """_restart_members: the tunnel restarted in place for new settings, then once more by itself."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        real_start, real_ready = earner.start, docker.ready
        new_run = {"on": False}

        def start():  # restart() calls start()
            tunnel.attrs["State"]["StartedAt"] = "9999-01-01T00:00:00Z"  # its new run has no exit yet
            new_run["on"] = True
            real_start()

        earner.start = start
        with (
            patch.object(docker, "ready", lambda c: not (c is tunnel and new_run["on"]) and real_ready(c)),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="was not started"),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD), None)
        assert tunnel.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", NEW_PASSWORD)
        assert new_run["on"] and earner.status == "exited"

    @pytest.mark.parametrize("settings_sent", [True, False])
    def test_control_a_start_on_a_steady_run_starts_the_earner(self, docker, settings_sent):
        _deploy("honeygain")
        earner = docker.named(NAME)
        proxy_tunnel.stop("honeygain", 3)
        proxy_tunnel.start("honeygain", 3, _socks() if settings_sent else None, None)
        assert earner.status == "running"

    def test_the_heartbeat_stops_an_earner_running_in_a_run_not_ready(self, docker):
        """Started into the tunnel's current run, which never wrote /run/ready: stopped, then started once ready."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.restart()
        earner.restart()  # joined the new run before anyone proved it
        with patch.object(docker, "ready", return_value=False):
            _heartbeat()
            assert earner.status == "exited" and NAME not in proxy_tunnel.held()
        _heartbeat()
        assert earner.status == "running"

    def test_control_the_heartbeat_leaves_an_earner_in_the_old_run(self, docker):
        """Started before the tunnel's current run, it sits in the old namespace, which has no way out."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.restart()
        with patch.object(docker, "ready", return_value=False):
            _heartbeat()
            assert earner.status == "running" and earner.starts == 1
        _heartbeat()  # ready: restarted into the new run
        assert earner.status == "running" and earner.starts == 2


def _tunnel_exec_fails(tunnel, times=None):
    """``docker exec`` into the tunnel raises (a busy daemon, an exec timeout): /run/ready is not known, not absent."""
    real = tunnel.exec_run
    left = {"n": times}

    def exec_run(*args, **kwargs):
        if left["n"] is None or left["n"] > 0:
            if left["n"] is not None:
                left["n"] -= 1
            raise APIError("500 Server Error: exec timed out")
        return real(*args, **kwargs)

    tunnel.exec_run = exec_run


class TestAReadyFileNotReadStopsNothing:
    """A False the heartbeat got from a failed read, or from a run that has ended, is not "this run never proved an
    exit": stopping on it took every copy in a healthy tunnel down for a beat."""

    @pytest.mark.parametrize("times", [1, None], ids=["once", "every-time"])
    def test_a_failed_exec_into_a_proven_tunnel_leaves_its_copies_running(self, docker, times):
        _deploy("honeygain")
        _deploy("earnfm")
        tunnel = docker.named("cashpilot-tunnel-p3")
        copies = [docker.named(NAME), docker.named("cashpilot-earnfm-p3")]
        starts = [c.starts for c in copies]
        _tunnel_exec_fails(tunnel, times)
        _heartbeat()
        assert [c.status for c in copies] == ["running", "running"]
        assert [c.starts for c in copies] == starts and not [e for e in docker.events if e[0] == "stop"]

    def test_a_stale_false_from_a_run_that_since_proved_its_exit_stops_nothing(self, docker):
        """status() read the tunnel mid-restart; a user start then started the earner in the new, proven run."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        proxy_tunnel._start_when_ready(earner, tunnel, "honeygain", ready=False)
        assert earner.status == "running" and earner.starts == 1

    def test_control_a_run_that_answers_it_has_no_ready_file_still_stops_the_earner(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.restart()
        earner.restart()  # joined the new run before anyone proved it
        with patch.object(docker, "ready", return_value=False):  # cat /run/ready exits 1
            proxy_tunnel._start_when_ready(earner, tunnel, "honeygain", ready=False)
        assert earner.status == "exited"


def _fail_create(docker, name):
    """Docker refuses to create the container ``name`` (a clone in the way, a timed-out create)."""
    real = docker.create

    def create(**kw):
        if kw["name"] == name:
            raise APIError("500 Server Error: create timed out")
        return real(**kw)

    return patch.object(docker, "create", side_effect=create)


def _older_tunnel_retired_beside_a_current_one(docker):
    """honeygain in an older worker's tunnel kept under the retired name (a redeploy that did not finish), while
    earnfm holds the name in a tunnel this worker made, so the old one cannot get its name back."""
    _deploy("honeygain")
    _deploy("earnfm")
    old = docker.named("cashpilot-tunnel-p3")
    old.rename("cashpilot-tunnel-p3" + proxy_tunnel.RETIRED_SUFFIX)
    current, _ = proxy_tunnel.start_sidecar(
        docker, "cashpilot-tunnel-p3", proxy_tunnel.SHARED_SLUG, 3, _socks(), None, label=proxy_tunnel.shared_label(3)
    )
    proxy_tunnel._clone_into(docker, docker.named("cashpilot-earnfm-p3"), current)
    _made_by_an_older_worker(old)
    return old, current


@pytest.mark.parametrize("journal", ["kept", "first"])
@pytest.mark.parametrize("trigger", ["start", "heartbeat"])
def test_recovery_conflict_preserves_an_unrecorded_holder(docker, journal, trigger, caplog):
    _deploy("honeygain" if journal == "kept" else "earnfm")
    tunnel = docker.named("cashpilot-tunnel-p3")
    if journal == "kept":
        old = docker.named(NAME)
        old.stop()
        old.rename(NAME + orchestrator.REPLACED_SUFFIX)
        proxy_tunnel._set_kept(old.id, True, strict=True)
    else:
        proxy_tunnel._set_new(NAME, True, strict=True)
    _fake_deploy_raw(docker)(
        slug="honeygain",
        image="honeygain/honeygain:1",
        env={},
        labels={LABEL_PROXY: "3"},
        network_mode=f"container:{tunnel.id}",
        name=NAME,
    )
    changed = docker.named(NAME)
    if trigger == "start":
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_validate_proxy"),
            patch.object(worker_api, "_own_egress_ip", AsyncMock(return_value=None)),
        ):
            reply = TestClient(worker_api.app).post(
                "/api/proxied/honeygain/3/start-checked", json={"proxy": _socks(), "expected_container": changed.id}
            )
        assert reply.status_code == 409, reply.text
        detail = reply.json()["detail"]
        assert detail["error"] == "proxy_recovery_conflict"
        assert "deploy record cannot identify the current container" in detail["message"]
    else:
        row = next(e for e in _heartbeat() if e["slug"] == "honeygain")
        assert "Recovery skipped" in row.get("recovery_skipped", "")
        assert "Recovery skipped" in caplog.text
    assert docker.named(NAME) is changed and changed.status == "running"


def test_checked_start_can_approve_two_pre_upgrade_copies_together(docker):
    _deploy("honeygain")
    _deploy("earnfm")
    _made_by_an_older_worker(docker.named("cashpilot-tunnel-p3"))
    os.unlink(proxy_tunnel.CONTAINER_MARKER)
    slugs = ("honeygain", "earnfm")
    ids = {slug: docker.named(proxy_tunnel.earner_name(slug, 3)).id for slug in slugs}
    for slug in slugs:
        proxy_tunnel.stop(slug, 3)

    with (
        patch.object(worker_api, "_verify_api_key"),
        patch.object(worker_api, "_validate_proxy"),
        patch.object(worker_api, "_own_egress_ip", AsyncMock(return_value=None)),
    ):
        client = TestClient(worker_api.app)
        path = "/api/proxied/honeygain/3/start-checked"
        question = client.post(path, json={"proxy": _socks(), "expected_container": ids["honeygain"]})
        assert question.status_code == 409
        assert question.json()["detail"]["expected_containers"] == ids
        assert all(docker.named(proxy_tunnel.earner_name(slug, 3)).id == cid for slug, cid in ids.items())
        reply = client.post(
            path,
            json={
                "proxy": _socks(),
                "expected_containers": ids,
                "group_approval": question.json()["detail"]["group_approval"],
            },
        )
        assert reply.status_code == 200, reply.text
        neighbor = docker.named(proxy_tunnel.earner_name("earnfm", 3))
        assert neighbor.status not in ("running", "restarting")
        assert str(neighbor.name) in proxy_tunnel.held()
        reply = client.post(
            "/api/proxied/earnfm/3/start-checked", json={"proxy": _socks(), "expected_container": neighbor.id}
        )
        assert reply.status_code == 200, reply.text
    assert all(docker.named(proxy_tunnel.earner_name(slug, 3)).status == "running" for slug in slugs)


def test_group_start_approval_cannot_start_the_other_copy(docker):
    for slug in ("honeygain", "earnfm"):
        _deploy(slug)
        proxy_tunnel.stop(slug, 3)
    _made_by_an_older_worker(docker.named("cashpilot-tunnel-p3"))
    os.unlink(proxy_tunnel.CONTAINER_MARKER)
    originals = {slug: docker.named(proxy_tunnel.earner_name(slug, 3)) for slug in ("honeygain", "earnfm")}
    with (
        patch.object(worker_api, "_verify_api_key"),
        patch.object(worker_api, "_validate_proxy"),
        patch.object(worker_api, "_own_egress_ip", AsyncMock(return_value=None)),
    ):
        client = TestClient(worker_api.app)
        offer = client.post("/api/proxied/honeygain/3/start-checked", json={"proxy": _socks()})
        assert offer.status_code == 409
        detail = offer.json()["detail"]
        body = {
            "proxy": _socks(),
            "expected_containers": detail["expected_containers"],
            "group_approval": detail.get("group_approval"),
        }
        wrong_copy = client.post("/api/proxied/earnfm/3/start-checked", json=body)
        assert wrong_copy.status_code == 409, wrong_copy.text
        assert wrong_copy.json()["detail"]["error"] == "invalid_proxy_start_approval"
        for slug, original in originals.items():
            assert docker.named(proxy_tunnel.earner_name(slug, 3)) is original
            assert original.status == "exited"
        swapped = {slug: copy.id for slug, copy in reversed(originals.items())}
        swapped["earnfm"] = "a" * 64
        wrong_ids = client.post("/api/proxied/honeygain/3/start-checked", json={**body, "expected_containers": swapped})
        assert wrong_ids.status_code == 409
        assert wrong_ids.json()["detail"]["error"] == "invalid_proxy_start_approval"
        approved = client.post("/api/proxied/honeygain/3/start-checked", json=body)
        assert approved.status_code == 200, approved.text
        assert docker.named(NAME).status == "running"
        assert docker.named("cashpilot-earnfm-p3").status not in ("running", "restarting")


@pytest.mark.parametrize("saved_selected", [True, False], ids=["known-selected", "unrecorded-selected"])
def test_checked_start_reports_the_unsettled_neighbor_instead_of_offering_it(docker, saved_selected):
    for slug in ("honeygain", "earnfm"):
        _deploy(slug)
        proxy_tunnel.stop(slug, 3)
    tunnel = docker.named("cashpilot-tunnel-p3")
    _made_by_an_older_worker(tunnel)
    selected = docker.named(NAME)
    neighbor = docker.named("cashpilot-earnfm-p3")
    neighbor.rename(neighbor.name + proxy_tunnel.MOVING_SUFFIX)
    if not saved_selected:
        proxy_tunnel._forget_container(NAME)
        assert NAME not in proxy_tunnel._recorded_containers()
    before = set(docker.by_id)
    with (
        patch.object(worker_api, "_verify_api_key"),
        patch.object(worker_api, "_validate_proxy"),
        patch.object(worker_api, "_own_egress_ip", AsyncMock(return_value=None)),
    ):
        reply = TestClient(worker_api.app).post(
            "/api/proxied/honeygain/3/start-checked",
            json={"proxy": _socks(), "expected_container": selected.id if saved_selected else "none"},
        )
    assert reply.status_code == 409
    detail = reply.json()["detail"]
    assert detail["error"] == "proxy_recovery_conflict", detail
    assert neighbor.name in detail["message"]
    assert "group_approval" not in detail
    assert set(docker.by_id) == before and docker.named(tunnel.name) is tunnel
    assert docker.named(NAME) is selected and selected.status == "exited"
    assert docker.named(neighbor.name) is neighbor and neighbor.status == "exited"


@pytest.mark.parametrize("aside_in", ["same-tunnel", "other-tunnel", "replacement-elsewhere"])
def test_checked_start_never_offers_or_moves_a_copy_whose_redeploy_is_unsettled(docker, aside_in):
    for slug in ("honeygain", "earnfm"):
        _deploy(slug)
        proxy_tunnel.stop(slug, 3)
    tunnel = docker.named("cashpilot-tunnel-p3")
    _made_by_an_older_worker(tunnel)
    selected = docker.named(NAME)
    # A redeploy of the neighbor that stopped before it was committed: the
    # original is aside and kept, its replacement holds the name.
    neighbor = "cashpilot-earnfm-p3"
    original = docker.named(neighbor)
    original.rename(neighbor + orchestrator.REPLACED_SUFFIX)
    if aside_in == "other-tunnel":
        original.attrs["HostConfig"]["NetworkMode"] = "container:" + "f" * 64
    elsewhere = "container:" + "e" * 64
    replacement = docker.create(
        name=neighbor,
        image="earnfm/earnfm:2",
        labels=dict(original.labels),
        network_mode=elsewhere if aside_in == "replacement-elsewhere" else f"container:{tunnel.id}",
    )
    proxy_tunnel._record_created(neighbor, original.id, replacement.id)
    proxy_tunnel._set_kept(original.id, True)
    before = set(docker.by_id)
    with (
        patch.object(worker_api, "_verify_api_key"),
        patch.object(worker_api, "_validate_proxy"),
        patch.object(worker_api, "_own_egress_ip", AsyncMock(return_value=None)),
    ):
        reply = TestClient(worker_api.app).post(
            "/api/proxied/honeygain/3/start-checked", json={"proxy": _socks(), "expected_container": selected.id}
        )
    assert reply.status_code == 409
    detail = reply.json()["detail"]
    assert detail["error"] == "proxy_recovery_conflict", detail
    assert neighbor in detail["message"]
    assert set(docker.by_id) == before
    assert docker.named(neighbor) is replacement and docker.named(neighbor + orchestrator.REPLACED_SUFFIX) is original


@pytest.mark.parametrize("body", [{"proxy": "socks"}, None], ids=["2.x-body", "no-body"])
def test_an_older_uis_start_that_needs_approval_gets_a_plain_refusal(docker, body):
    _deploy("honeygain")
    proxy_tunnel.stop("honeygain", 3)
    _made_by_an_older_worker(docker.named("cashpilot-tunnel-p3"))
    proxy_tunnel._forget_container(NAME)
    earner = docker.named(NAME)
    with (
        patch.object(worker_api, "_verify_api_key"),
        patch.object(worker_api, "_validate_proxy"),
        patch.object(worker_api, "_own_egress_ip", AsyncMock(return_value=None)),
        patch.dict(os.environ, {"CASHPILOT_VERSION": "3.0.0"}),
    ):
        client = TestClient(worker_api.app)
        json_body = {"proxy": _socks()} if body is not None else None
        refused = client.post("/api/proxied/honeygain/3/start", json=json_body)
        # The current UI sends the field on the checked URL, and gets the structured refusal.
        new_ui = client.post(
            "/api/proxied/honeygain/3/start-checked", json={"proxy": _socks(), "expected_container": "none"}
        )
    assert refused.status_code == 409
    assert refused.json()["detail"] == (
        "This worker runs CashPilot Club v3.0.0 and replaces an existing container only when the UI confirms "
        "which container it replaces, and this UI is too old to do that. Update the UI, then Start the copy "
        "again. Nothing was changed."
    )
    assert new_ui.status_code == 409 and new_ui.json()["detail"]["error"] == "deploy_target_changed"
    assert docker.named(NAME) is earner and earner.status == "exited"


class TestAnOlderWorkersTunnelReplacementFollowups:
    def test_recovery_skips_a_copy_with_a_changed_container_id(self, docker, caplog):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        original = docker.named(NAME)
        original.remove(force=True)
        _fake_deploy_raw(docker)(
            slug="honeygain",
            image="honeygain/honeygain:1",
            env={},
            network_mode=f"container:{old.id}",
            labels={LABEL_PROXY: "3"},
            name=NAME,
        )
        replacement = docker.named(NAME)
        (entry,) = _heartbeat()

        assert docker.named(NAME) is replacement and replacement.status == "running"
        assert docker.tunnels() == [old]
        assert "Recovery skipped" in caplog.text
        assert entry["recovery_skipped"] == proxy_tunnel.RECOVERY_SKIPPED and "saved ID" in entry["recovery_skipped"]
        assert entry["recovery_skipped_wire"] == {
            "code": "reason.tunnel.recovery_skipped_target_changed",
            "params": {},
        }

    def test_worker_start_checks_the_exact_id_before_moving_a_legacy_copy(self, docker):
        _legacy_pair(docker, "honeygain", proxy=_socks())
        earner = docker.named(NAME)
        path = "/api/proxied/honeygain/3/start"
        body = {"proxy": _socks(), "expected_container": "b" * 64}
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_validate_proxy"),
            patch.object(worker_api, "_own_egress_ip", AsyncMock(return_value=None)),
        ):
            client = TestClient(worker_api.app)
            reply = client.post(path, json=body)
            assert reply.status_code == 409, reply.text
            assert reply.json()["detail"]["error"] == "deploy_target_changed"
            assert reply.json()["detail"]["current_container"] == earner.id
            assert docker.named(NAME) is earner
            reply = client.post(path, json={**body, "expected_container": earner.id})
            assert reply.status_code == 200, reply.text
            assert docker.named(NAME).id != earner.id

    def test_copies_moved_before_a_failure_stay_running_in_the_new_tunnel_never_recreated_twice(self, docker):
        """Moved back into the older tunnel, where no earner starts, each copy was recreated a second time and left
        stopped, and the heartbeat did it again every five minutes while the other copy's fault lasted."""
        _deploy("honeygain")
        _deploy("earnfm")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        earnfm = docker.named("cashpilot-earnfm-p3")
        with _fail_create(docker, "cashpilot-earnfm-p3" + proxy_tunnel.STAGED_SUFFIX):
            _heartbeat()
            new = docker.named("cashpilot-tunnel-p3")
            moved = docker.named(NAME)
            assert new is not old and moved.status == "running"
            assert moved.attrs["HostConfig"]["NetworkMode"] == f"container:{new.id}"
            assert docker.named("cashpilot-earnfm-p3") is earnfm and earnfm.status == "running"
            assert earnfm.attrs["HostConfig"]["NetworkMode"] == f"container:{old.id}"
            _heartbeat()  # the next beat recreates nothing
            assert docker.named(NAME) is moved and moved.status == "running"
        proxy_tunnel._replace_failed.clear()  # retry after the cooldown, with the fault gone
        _heartbeat()
        (tunnel,) = docker.tunnels()
        assert tunnel.id == new.id and tunnel.name == "cashpilot-tunnel-p3"
        assert _member_ids(docker, tunnel) == ["cashpilot-earnfm-p3", NAME]
        assert docker.named(NAME) is moved and docker.named("cashpilot-earnfm-p3").status == "running"

    @pytest.mark.parametrize("settings", ["current UI", "older UI"])
    def test_a_start_of_a_copy_in_a_retired_older_tunnel_moves_it_into_the_tunnel_under_the_name(
        self, docker, settings
    ):
        """The older-UI start read readiness from the tunnel under the name while the earner joined the retired
        one, which may sit in a run nobody proved; the current-UI start restarted the retired one in place and then
        refused to start the earner in it, for good."""
        old, current = _older_tunnel_retired_beside_a_current_one(docker)
        files = dict(current.files)
        docker.named(NAME).stop()  # its own crash
        real_ready = docker.ready
        with patch.object(docker, "ready", lambda c: c is not old and real_ready(c)):  # restarted, not proved yet
            proxy_tunnel.start("honeygain", 3, _socks() if settings == "current UI" else None, None)
        earner = docker.named(NAME)
        assert earner.status == "running"
        assert earner.attrs["HostConfig"]["NetworkMode"] == f"container:{current.id}"
        assert docker.tunnels() == [current] and current.files == files

    def test_the_heartbeat_moves_a_copy_out_of_a_retired_older_tunnel(self, docker):
        old, current = _older_tunnel_retired_beside_a_current_one(docker)
        docker.named(NAME).stop()  # its own crash: the heartbeat should start it again
        _heartbeat()
        _heartbeat()
        earner = docker.named(NAME)
        assert earner.status == "running"
        assert earner.attrs["HostConfig"]["NetworkMode"] == f"container:{current.id}"
        assert docker.tunnels() == [current]

    def test_a_start_refuses_an_earner_that_is_not_in_the_tunnel_proved_ready(self, docker):
        old, current = _older_tunnel_retired_beside_a_current_one(docker)
        docker.named(NAME).stop()
        with (
            patch.object(proxy_tunnel, "_replace_restarting", return_value=(current, EXIT)),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="not in the tunnel that was proved ready"),
        ):
            proxy_tunnel.start("honeygain", 3, None, None)
        assert docker.named(NAME).status == "exited"

    def test_a_copy_with_a_host_device_is_never_carried_into_a_tunnel(self, docker):
        """The worker API gives a proxied copy no host devices (_validate_proxied). The move carried every device
        Docker recorded into the new tunnel's namespace, so a copy that got one some other way kept it there."""
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        earner = docker.named(NAME)
        earner.attrs["HostConfig"]["Devices"] = [
            {"PathOnHost": "/dev/dri/renderD128", "PathInContainer": "/dev/dri/card0", "CgroupPermissions": "r"},
        ]
        _heartbeat()
        assert docker.named(NAME) is earner and earner.status == "running"
        assert earner.attrs["HostConfig"]["NetworkMode"] == f"container:{old.id}"
        assert docker.tunnels() == [old]
        assert sorted(c.name for c in docker.by_id.values()) == ["cashpilot-honeygain-p3", "cashpilot-tunnel-p3"]
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="host devices"):
            proxy_tunnel._clone_into(docker, earner, old)
        assert docker.named(NAME + proxy_tunnel.STAGED_SUFFIX) is None and earner.status == "running"

    def test_the_heartbeat_replacement_bounds_its_image_pull(self, docker):
        _deploy("honeygain")
        _made_by_an_older_worker(docker.named("cashpilot-tunnel-p3"))
        real = proxy_tunnel.start_sidecar
        deadlines = []

        def start_sidecar(*a, **kw):
            deadlines.append(kw.get("deadline"))
            return real(*a, **kw)

        with patch.object(proxy_tunnel, "start_sidecar", side_effect=start_sidecar):
            began = time.monotonic()
            _heartbeat()
        assert deadlines and deadlines[0] is not None
        assert deadlines[0] <= began + proxy_tunnel.REPLACE_PULL_SECONDS + 1

    @pytest.mark.real_background_replacement
    def test_the_heartbeat_is_never_held_up_by_a_replacement(self, docker):
        """One try waits for an image pull, the new tunnel's exit and each copy's stop: minutes, past the UI's
        offline threshold, when the heartbeat ran it in place."""
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        real = proxy_tunnel.start_sidecar
        go, tries = threading.Event(), []

        def slow_start_sidecar(*a, **kw):
            tries.append(a[1])
            go.wait(5)
            return real(*a, **kw)

        with patch.object(proxy_tunnel, "start_sidecar", side_effect=slow_start_sidecar):
            began = time.monotonic()
            report = _heartbeat()
            _heartbeat()  # no second try while one runs
            took = time.monotonic() - began
            go.set()
            assert took < 2, took
            for _ in range(500):
                if not proxy_tunnel._replacing.locked():
                    break
                _real_sleep(0.01)
        assert [e["name"] for e in report] == [NAME]
        assert tries == ["cashpilot-tunnel-p3" + proxy_tunnel.STAGED_SUFFIX]
        (new,) = docker.tunnels()
        assert new.id != old.id and docker.named(NAME).status == "running"

    def test_a_reading_that_waits_for_a_change_moving_copies_gives_up_and_the_heartbeat_goes_out(self, docker):
        _deploy("honeygain")
        outcome = {}

        def read():
            try:
                outcome["report"] = _heartbeat()
            except proxy_tunnel.ProxyTunnelError as exc:
                outcome["error"] = str(exc)

        with patch.object(proxy_tunnel, "STATUS_SWAP_WAIT", 0.05), proxy_tunnel._swap_lock:
            reader = threading.Thread(target=read, daemon=True)
            reader.start()
            reader.join(3)
            assert not reader.is_alive()
        assert "moving copies" in outcome["error"]
        assert [e["name"] for e in _heartbeat()] == [NAME]  # control: free again, read again


class TestALegacyPairNeverStartsInATunnelThatRestartsByItself:
    """A legacy pair's tunnel keeps Docker's restart policy: an earner started in it could join a run Docker started
    between the ready read and the start, and the check after the start stops it only after it sent."""

    def test_the_heartbeat_moves_a_pair_whose_copy_must_start_into_the_shared_tunnel(self, docker):
        legacy = _legacy_pair(docker, "earnfm", proxy_id=4)
        _made_by_an_older_worker(legacy)
        earner = docker.named("cashpilot-earnfm-p4")
        earner.stop()  # its own crash
        starts = earner.starts
        _heartbeat()
        _heartbeat()
        assert earner.starts == starts  # never started where it was
        (shared,) = docker.tunnels()
        assert shared.name == "cashpilot-tunnel-p4" and shared.attrs["HostConfig"]["RestartPolicy"] == {"Name": "no"}
        clone = docker.named("cashpilot-earnfm-p4")
        assert clone.attrs["HostConfig"]["NetworkMode"] == f"container:{shared.id}" and clone.status == "running"

    def test_a_start_from_an_older_ui_moves_the_pair_into_the_shared_tunnel_first(self, docker):
        legacy = _legacy_pair(docker, "earnfm", proxy_id=4)
        _made_by_an_older_worker(legacy)
        proxy_tunnel.stop("earnfm", 4)
        earner = docker.named("cashpilot-earnfm-p4")
        starts = earner.starts
        proxy_tunnel.start("earnfm", 4, None, None)
        assert earner.starts == starts
        (shared,) = docker.tunnels()
        clone = docker.named("cashpilot-earnfm-p4")
        assert clone.attrs["HostConfig"]["NetworkMode"] == f"container:{shared.id}" and clone.status == "running"
        assert proxy_tunnel.held() == set()

    def test_a_pair_with_no_saved_id_is_never_moved_by_the_heartbeat(self, docker):
        # A worker before 2.2.0 saved no container ID: the move is a replacement nobody approved.
        legacy = _legacy_pair(docker, "earnfm", proxy_id=4)
        _made_by_an_older_worker(legacy)
        proxy_tunnel._forget_container("cashpilot-earnfm-p4")
        earner = docker.named("cashpilot-earnfm-p4")
        earner.stop()  # its own crash
        starts = earner.starts
        _heartbeat()
        _heartbeat()
        assert docker.named("cashpilot-earnfm-p4") is earner and earner.status == "exited"
        assert earner.starts == starts and docker.tunnels() == [legacy]
        assert proxy_tunnel._replace_failed[legacy.id].reason == proxy_tunnel.RECOVERY_SKIPPED

    def test_a_start_with_no_settings_refuses_a_pair_with_no_saved_id(self, docker):
        legacy = _legacy_pair(docker, "earnfm", proxy_id=4)
        _made_by_an_older_worker(legacy)
        proxy_tunnel._forget_container("cashpilot-earnfm-p4")
        proxy_tunnel.stop("earnfm", 4)
        earner = docker.named("cashpilot-earnfm-p4")
        with pytest.raises(orchestrator.DeployTargetChanged):
            proxy_tunnel.start("earnfm", 4, None, None)
        assert docker.named("cashpilot-earnfm-p4") is earner and earner.status == "exited"
        assert all(not proxy_tunnel._is_shared(t) for t in docker.tunnels())

    def test_no_earner_start_reaches_docker_in_such_a_tunnel(self, docker):
        legacy = _legacy_pair(docker, "earnfm", proxy_id=4)
        _made_by_an_older_worker(legacy)
        earner = docker.named("cashpilot-earnfm-p4")
        earner.stop()

        def start():
            raise AssertionError("started in a tunnel Docker restarts on its own")

        earner.start = earner.restart = start
        with proxy_tunnel._deploy_lock(4):
            assert proxy_tunnel._start_in_ready_run(earner, legacy, "earnfm") is False

    def test_control_a_running_pair_is_left_where_it_is(self, docker):
        legacy = _legacy_pair(docker, "earnfm", proxy_id=4)
        _made_by_an_older_worker(legacy)
        earner = docker.named("cashpilot-earnfm-p4")
        _heartbeat()
        assert docker.tunnels() == [legacy] and docker.named("cashpilot-earnfm-p4") is earner


class TestTheGuaranteesThatHadNoTest:
    def test_an_older_tunnel_that_is_down_is_never_started_as_it_is_while_its_replacement_fails(self, docker):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        old.stop()
        starts = old.starts
        with patch.object(proxy_tunnel, "start_sidecar", side_effect=proxy_tunnel.ProxyTunnelError("no exit")):
            _heartbeat()
        with patch.object(proxy_tunnel, "_start_down_tunnel", wraps=proxy_tunnel._start_down_tunnel) as spy:
            _heartbeat()  # the replacement waits a few minutes for its next try
        spy.assert_not_called()
        proxy_tunnel._start_down_tunnel(old, "3", NAME)
        assert old.status == "exited" and old.starts == starts

    def test_legacy_pairs_move_into_the_replacement_of_an_older_shared_tunnel_that_is_ready(self, docker):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        _legacy_pair(docker, "earnfm", proxy=_socks())
        assert sorted(proxy_tunnel.migrate_legacy()) == ["cashpilot-earnfm-p3"]
        (shared,) = docker.tunnels()
        assert shared.id != old.id and shared.attrs["HostConfig"]["RestartPolicy"] == {"Name": "no"}
        assert _member_ids(docker, shared) == ["cashpilot-earnfm-p3", NAME]
        assert {docker.named(n).status for n in ("cashpilot-earnfm-p3", NAME)} == {"running"}


def _folder_fsync(err: int | None, folders: list | None = None):
    """os.fsync that fails with ``err`` on a folder (None: works), and counts each folder flush in ``folders``."""
    real = os.fsync

    def fsync(fd):
        if stat.S_ISDIR(os.fstat(fd).st_mode):
            if folders is not None:
                folders.append(fd)
            if err is not None:
                raise OSError(err, os.strerror(err))
        return real(fd)

    return patch.object(proxy_tunnel.os, "fsync", side_effect=fsync)


class TestARecordThatCannotBeFlushed:
    def test_a_stop_whose_record_cannot_be_flushed_still_stops_the_copy(self, docker):
        """The stop raised before it stopped anything, and every retry of the cap raised again: the copy kept
        spending the metered proxy past its cap until the disk could flush its folder."""
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        with _folder_fsync(errno.EIO):
            first = proxy_tunnel.stop("honeygain", 3)
            again = proxy_tunnel.stop("honeygain", 3)
        assert proxy_tunnel.held() == {NAME}
        assert docker.named(NAME).status == "exited" and tunnel.status == "exited"
        assert first["was_running"] is True and first["durable"] is False
        assert "was stopped, but the stop may not survive a power cut" in first["warning"]
        # The warning carries its message key, so the UI words it in the reader's language (i18n.reword).
        assert first["warning_wire"]["code"] == "reason.tunnel.stop_not_durable"
        assert first["warning_wire"]["params"]["name"] == NAME
        assert first["warning_wire"]["params"]["error"] in first["warning"]
        assert again["was_running"] is False and again["durable"] is False
        # Control: once the folder flushes, the stop is durable again.
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": False}

    def test_only_a_lone_reason_warning_carries_its_wire(self):
        """A stop warning that is one catalog message can be reworded for the reader; joined with another
        note it is one plain string, so it stays the English every reader got before."""
        from app.i18n import Reason

        reason = Reason("reason.tunnel.stop_not_durable", name=NAME, error="EIO")
        lone = proxy_tunnel._stopped(NAME, True, None, reason, durable=False)
        assert lone["warning_wire"] == {
            "code": "reason.tunnel.stop_not_durable",
            "params": {"name": NAME, "error": "EIO"},
        }
        combined = proxy_tunnel._stopped(NAME, True, Exception("half stuck"), reason, durable=False)
        assert "warning_wire" not in combined
        plain = proxy_tunnel._stopped(NAME, True, None, "a plain note", durable=False)
        assert "warning_wire" not in plain

    def test_a_stop_whose_record_cannot_be_flushed_is_a_stop_for_the_cap(self, docker):
        """The stop answered 409 although it had stopped the copy: the cap read that as "could not stop" and never
        marked the copy, and its second try found it already held (was_running False) and skipped the mark too, so
        the monthly reset never started it again."""
        _deploy("honeygain")
        with _folder_fsync(errno.EIO), patch.object(worker_api, "_verify_api_key"):
            resp = TestClient(worker_api.app, raise_server_exceptions=False).post("/api/proxied/honeygain/3/stop")
        assert resp.status_code == 200, resp.text
        body = resp.json()
        assert body["status"] == "stopped" and body["was_running"] is True and body["durable"] is False
        assert docker.named(NAME).status == "exited"

    def test_a_legacy_stop_whose_record_cannot_be_flushed_still_stops_the_pair(self, docker):
        legacy = _legacy_pair(docker, "honeygain")
        with _folder_fsync(errno.EIO):
            out = proxy_tunnel.stop("honeygain", 3)
        assert out["was_running"] is True and out["durable"] is False
        assert legacy.status == "exited" and docker.named(NAME).status == "exited"

    def test_a_filesystem_that_never_flushes_a_folder_still_deploys_starts_and_stops(self, docker):
        """EINVAL on a folder is what some network and shared-folder filesystems always answer: raising broke every
        deploy, start and stop there."""
        with _folder_fsync(errno.EINVAL):
            _deploy("honeygain")
            assert docker.named(NAME).status == "running"
            proxy_tunnel.stop("honeygain", 3)
            assert proxy_tunnel.held() == {NAME} and docker.named(NAME).status == "exited"
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert proxy_tunnel.held() == set() and docker.named(NAME).status == "running"

    @pytest.mark.parametrize("marker", ["held", "kept"])
    def test_a_retry_after_a_worker_restart_flushes_the_folder(self, docker, marker):
        """Which writes had not flushed their folder lived in the process: after a restart, a retry that found the
        marker already saying so was acknowledged with the rename maybe not on disk."""
        path = proxy_tunnel.HELD_MARKER if marker == "held" else proxy_tunnel.KEPT_MARKER
        with open(path, "w", encoding="utf-8") as fh:
            fh.write("cashpilot-honeygain-p3\n")  # renamed by the worker before the restart, folder not flushed
        folders: list = []
        with _folder_fsync(None, folders):
            if marker == "held":
                proxy_tunnel._set_held(NAME, True, strict=True)
            else:
                proxy_tunnel._set_kept(NAME, True, strict=True)
        assert folders, "the retry found the marker already saying so and never flushed its folder"
        with _folder_fsync(errno.EIO), pytest.raises(proxy_tunnel.ProxyTunnelError):
            proxy_tunnel._set_held(NAME, True, strict=True)  # and a flush that fails is never acknowledged


class TestRoundThreeFollowups:
    @pytest.mark.parametrize("by", ["older UI", "heartbeat"])
    def test_a_copy_in_a_retired_older_tunnel_runs_again_when_the_tunnel_under_the_name_is_down(self, docker, by):
        """Only a running tunnel under the name took the copy, and nothing started that tunnel: the copy stayed down
        for good, while the retired tunnel held the proxy's login with no copy running in it."""
        old, current = _older_tunnel_retired_beside_a_current_one(docker)
        proxy_tunnel.stop("earnfm", 3)  # the only copy in the current tunnel, which goes down with it
        assert current.status == "exited"
        docker.named(NAME).stop()  # its own crash
        if by == "older UI":
            proxy_tunnel.start("honeygain", 3, None, None)
        else:
            _heartbeat()
            _heartbeat()
        earner = docker.named(NAME)
        assert earner.status == "running" and earner.attrs["HostConfig"]["NetworkMode"] == f"container:{current.id}"
        assert docker.tunnels() == [current] and current.status == "running"
        assert docker.named("cashpilot-earnfm-p3").status == "exited" and proxy_tunnel.held() == {"cashpilot-earnfm-p3"}

    def test_a_tripped_tunnel_under_the_name_is_not_started_for_a_move(self, docker):
        """The move started the tunnel under the name, which cleared its trip, and earnfm ran again in it with no
        Start from its owner."""
        old, current = _older_tunnel_retired_beside_a_current_one(docker)
        _tripped(current)  # earnfm still shows running, in the dead namespace
        with pytest.raises(proxy_tunnel.ProxyTunnelError):
            proxy_tunnel._replace_restarting(docker, old)
        assert current.status == "exited" and current.attrs["State"]["ExitCode"] == proxy_tunnel.TRIP_EXIT
        assert "cashpilot-earnfm-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-earnfm-p3").status != "running"

    def test_a_tunnel_under_the_name_that_does_not_start_has_its_new_gate_stopped(self, docker):
        """The gate made for it held a proxy session or a tailnet device with nothing behind it, until a start worked."""
        old, current = _older_tunnel_retired_beside_a_current_one(docker)
        proxy_tunnel.stop("earnfm", 3)
        assert current.status == "exited"
        stopped = []

        def refuses():
            raise APIError("500 Server Error: network attach failed")

        current.start = refuses
        with (
            patch.object(proxy_tunnel, "_gate_up"),
            patch.object(
                proxy_tunnel, "_stop_gate", side_effect=lambda client, tunnel, **kw: stopped.append(tunnel.id)
            ),
            pytest.raises(APIError),
        ):
            proxy_tunnel._replace_restarting(docker, old)
        assert stopped == [current.id]

    def test_a_legacy_pair_moving_into_a_tripped_shared_tunnel_holds_the_copies_already_in_it(self, docker):
        """The migration named no copy, so nothing was held: the tunnel started again and honeygain with it."""
        _deploy("honeygain")
        _tripped(docker.named("cashpilot-tunnel-p3"))  # honeygain still shows running, in the dead namespace
        _legacy_pair(docker, "earnfm", proxy=_socks())
        proxy_tunnel.migrate_legacy()
        assert NAME in proxy_tunnel.held()
        assert docker.named(NAME).status != "running"

    @pytest.mark.parametrize("when", ["before the clone starts", "after the clone started"])
    def test_a_legacy_tunnel_that_trips_during_migration_holds_its_copy(self, docker, when):
        legacy = _legacy_pair(docker, "earnfm", proxy=_socks())
        real = proxy_tunnel._clone_into

        def clone_into(*args, **kwargs):
            if when == "before the clone starts":
                _tripped(legacy)
            clone = real(*args, **kwargs)
            if when == "after the clone started":
                _tripped(legacy)
            return clone

        with patch.object(proxy_tunnel, "_clone_into", clone_into):
            moved = proxy_tunnel.migrate_legacy()
        copy = docker.named("cashpilot-earnfm-p3")
        if when == "before the clone starts":
            assert moved == []
            assert proxy_tunnel._tunnel_id_of(copy) == legacy.id
            assert legacy.id in docker.by_id
        else:
            assert moved == [copy.name]
            assert proxy_tunnel._tunnel_id_of(copy) == docker.named("cashpilot-tunnel-p3").id
            assert legacy.id not in docker.by_id
        assert "cashpilot-earnfm-p3" in proxy_tunnel.tripped_copies()
        assert "cashpilot-earnfm-p3" in proxy_tunnel.held()
        assert copy.status != "running"
        # The next heartbeat keeps it so: only the owner's Start runs it again.
        _heartbeat()
        assert copy.status != "running" and "cashpilot-earnfm-p3" in proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize("cap", [True, False], ids=["cap", "owner"])
    def test_a_legacy_tunnel_that_trips_while_a_start_moves_its_copy_spares_only_the_owners_start(self, docker, cap):
        """A start with no settings moves a legacy copy into the shared tunnel. The legacy tunnel trips during
        the clone. The owner's Start runs the copy anyway, as a Start of a tripped tunnel's copy does. The
        cap's start is nobody's Start: the copy is held as the watchdog's, stays stopped and the start is
        refused."""
        _deploy("m1")
        legacy = _legacy_pair(docker, "m2", proxy=_socks())
        _made_by_an_older_worker(legacy)
        proxy_tunnel.stop("m2", 3)  # the cap's stop, or the owner's
        real = proxy_tunnel._clone_into

        def clone_into(*args, **kwargs):
            clone = real(*args, **kwargs)
            _tripped(legacy)
            return clone

        refused = pytest.raises(proxy_tunnel.TunnelTripped) if cap else contextlib.nullcontext()
        with (
            patch.object(proxy_tunnel, "_clone_into", clone_into),
            patch.object(proxy_tunnel, "refresh_proxy_ip"),
            refused,
        ):
            proxy_tunnel.start("m2", 3, None, None, unless_tripped=cap)
        m2 = docker.named("cashpilot-m2-p3")
        # Control: the copy moved into the shared tunnel either way.
        assert proxy_tunnel._tunnel_id_of(m2) == docker.named(proxy_tunnel.shared_tunnel_name(3)).id
        if cap:
            assert m2.status != "running"
            assert "cashpilot-m2-p3" in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        else:
            assert m2.status == "running" and "cashpilot-m2-p3" not in proxy_tunnel.held()

    def test_cap_migration_refuses_to_start_the_clone_after_the_legacy_source_trips(self, docker):
        _deploy("m1")
        legacy = _legacy_pair(docker, "m2", proxy=_socks())
        _made_by_an_older_worker(legacy)
        proxy_tunnel.stop("m2", 3)
        name = proxy_tunnel.earner_name("m2", 3)
        original = docker.named(name)
        stop = original.stop

        def trip_during_stop(timeout=None):
            _tripped(legacy)
            stop(timeout=timeout)

        with (
            patch.object(original, "stop", trip_during_stop),
            patch.object(proxy_tunnel, "refresh_proxy_ip"),
            patch.object(proxy_tunnel, "_started_or_raise", wraps=proxy_tunnel._started_or_raise) as starts,
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("m2", 3, None, None, unless_tripped=True)

        assert not starts.called
        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    def test_the_last_trip_read_of_a_source_that_keeps_a_copy_is_fresh(self, docker):
        """A copy that should still run stays in the source, so the source is only read. A trip that lands
        while its members are read must show: the source object is reloaded right before the read."""
        _deploy("m1")
        tunnel = docker.named(proxy_tunnel.shared_tunnel_name(3))
        stale = copy.copy(tunnel)  # as docker-py keeps it: status cached until reload
        members = proxy_tunnel._members

        def trip_while_members_are_read(client, source):
            found = members(client, tunnel)
            _tripped(tunnel)
            return found

        with patch.object(proxy_tunnel, "_members", trip_while_members_are_read):
            assert proxy_tunnel._source_tripped(docker, stale)

    def test_the_last_trip_read_of_an_isolated_source_sees_an_inner_trip_during_the_gate_read(self, docker):
        """tripped() reads the inner, then looks the gate up. An inner trip while Docker answers about the gate
        must show: the inner is read again after the gate."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        stale = copy.copy(tunnel)
        gate_of = proxy_tunnel._gate_of

        def trip_while_the_gate_is_read(client, source):
            gate = gate_of(client, source)
            _tripped(tunnel)
            return gate

        with (
            patch.object(proxy_tunnel, "held", return_value=set()),
            patch.object(proxy_tunnel, "_gate_of", trip_while_the_gate_is_read),
        ):
            assert proxy_tunnel._source_tripped(docker, stale)

    def test_a_legacy_tunnel_that_trips_holds_only_its_own_copy_not_one_from_a_healthy_tunnel(self, docker):
        """Two legacy pairs migrate; the second one's tunnel trips while its copy moves. The copy that moved
        from the first, healthy tunnel never lived behind the tripped one: it runs on, unheld."""
        first = _legacy_pair(docker, "earnfm", proxy=_socks())
        second = _legacy_pair(docker, "honeygain", proxy=_socks())
        first.attrs["State"]["StartedAt"] = "2026-01-01T00:00:00Z"  # the second one's settings make the tunnel
        real = proxy_tunnel._clone_into

        def clone_into(client, member, tunnel, **kwargs):
            clone = real(client, member, tunnel, **kwargs)
            if str(member.name).startswith("cashpilot-honeygain-p3"):
                _tripped(second)
            return clone

        with patch.object(proxy_tunnel, "_clone_into", clone_into):
            moved = proxy_tunnel.migrate_legacy()
        assert sorted(moved) == ["cashpilot-earnfm-p3", "cashpilot-honeygain-p3"]
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert docker.named("cashpilot-honeygain-p3").status != "running"
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        assert first.id not in docker.by_id or first.status != "running"

    def test_a_down_tunnel_under_the_name_that_never_gets_ready_goes_down_again(self, docker):
        old, current = _older_tunnel_retired_beside_a_current_one(docker)
        proxy_tunnel.stop("earnfm", 3)
        docker.named(NAME).stop()
        real_ready = docker.ready
        with (
            patch.object(docker, "ready", lambda c: c is not current and real_ready(c)),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("honeygain", 3, None, None)
        assert current.status == "exited" and docker.named(NAME).status == "exited"

    def test_an_older_ui_start_that_cannot_move_a_legacy_pair_stops_its_tunnel_again(self, docker):
        """The legacy tunnel was started for its settings and left running, Docker restarting it, while its only
        copy stayed stopped: the proxy's login (or an online tailnet node) held for nothing."""
        legacy = _legacy_pair(docker, "earnfm", proxy_id=4)
        _made_by_an_older_worker(legacy)
        proxy_tunnel.stop("earnfm", 4)
        assert legacy.status == "exited"
        with (
            patch.object(proxy_tunnel, "start_sidecar", side_effect=proxy_tunnel.ProxyTunnelError("no exit")),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("earnfm", 4, None, None)
        assert legacy.status == "exited" and proxy_tunnel.held() == {"cashpilot-earnfm-p4"}
        proxy_tunnel.start("earnfm", 4, None, None)  # control: the next start moves it
        assert docker.named("cashpilot-earnfm-p4").status == "running"

    @pytest.mark.parametrize("shared", ["no shared tunnel", "an older shared tunnel"])
    def test_the_heartbeat_move_of_a_legacy_pair_gives_up_on_a_pull_that_never_returns(self, docker, shared):
        """The legacy path pulled the tunnel image with no deadline, holding the proxy's lock: a stalled registry
        kept a cap's Stop waiting for as long as the pull hung."""
        legacy = _legacy_pair(docker, "earnfm", proxy_id=4, proxy=_socks())
        _made_by_an_older_worker(legacy)
        if shared == "an older shared tunnel":
            _deploy("honeygain", proxy_id=4)
            older = docker.named("cashpilot-tunnel-p4")
            _made_by_an_older_worker(older)
        docker.named("cashpilot-earnfm-p4").stop()  # its own crash: the pair must move
        release = threading.Event()
        pulls = []

        def pull(image):
            pulls.append(image)
            release.wait(3)  # never returns within the test's bound

        try:
            with (
                patch.object(docker, "pull", side_effect=pull),
                patch.object(proxy_tunnel, "REPLACE_PULL_SECONDS", 0.2),
            ):
                began = time.monotonic()
                _heartbeat()
                took = time.monotonic() - began
        finally:
            release.set()
        assert pulls, "the heartbeat never tried to move the pair"
        assert took < 2, took
        assert not proxy_tunnel._deploy_lock(4).locked()
        assert docker.named("cashpilot-earnfm-p4").status == "exited"


class TestRoundFourFollowups:
    @pytest.mark.parametrize("path", ["current UI", "older UI", "legacy pair", "retired tunnel"])
    def test_a_start_that_replaces_an_older_tunnel_gives_up_on_a_pull_that_never_returns(self, docker, path):
        """A start that replaced an older worker's tunnel pulled the image with no deadline, holding the proxy's
        lock: every Stop through that proxy, the traffic cap's too, waited for as long as the pull hung. The same
        for a start with new settings of a copy a failed redeploy left in its old tunnel under the retired name:
        the Test tunnel that proves them pulls the image too."""
        settings = _socks() if path == "current UI" else None
        if path == "retired tunnel":
            _deploy("honeygain")
            _deploy("earnfm")
            old = docker.named("cashpilot-tunnel-p3")
            old.rename("cashpilot-tunnel-p3" + proxy_tunnel.RETIRED_SUFFIX)
            current, _ = proxy_tunnel.start_sidecar(
                docker,
                "cashpilot-tunnel-p3",
                proxy_tunnel.SHARED_SLUG,
                3,
                _socks(),
                None,
                label=proxy_tunnel.shared_label(3),
            )
            proxy_tunnel._clone_into(docker, docker.named("cashpilot-earnfm-p3"), current)
            settings = _socks(password=NEW_PASSWORD)  # proved in a Test tunnel before the retired one takes them
        else:
            if path == "legacy pair":
                tunnel = _legacy_pair(docker, "honeygain", proxy=_socks())
            else:
                _deploy("honeygain")
                tunnel = docker.named("cashpilot-tunnel-p3")
            _made_by_an_older_worker(tunnel)
            proxy_tunnel.stop("honeygain", 3)
        release = threading.Event()
        pulls = []

        def pull(image):
            pulls.append(image)
            release.wait(3)  # never returns within the test's bound

        try:
            with (
                patch.object(docker, "pull", side_effect=pull),
                patch.object(proxy_tunnel, "REPLACE_PULL_SECONDS", 0.2),
                pytest.raises(proxy_tunnel.ProxyTunnelError) as caught,
            ):
                began = time.monotonic()
                try:
                    proxy_tunnel.start("honeygain", 3, settings, None)
                finally:
                    took = time.monotonic() - began
        finally:
            release.set()
        # A transient pull, never "a deploy past its 60-minute limit" nor a 409 setting to fix.
        assert caught.value.status_code == 503
        assert "tunnel image took longer than 0.2 seconds to pull" in str(caught.value)
        assert "limit" not in str(caught.value)
        assert pulls, "the start never replaced the tunnel"
        assert took < 2, took
        assert not proxy_tunnel._deploy_lock(3).locked()
        if path == "retired tunnel":
            # Never stopped: it keeps running on the settings it had.
            assert docker.named(NAME).status == "running" and proxy_tunnel.held() == set()
            assert old.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", PASSWORD)
        else:
            assert docker.named(NAME).status == "exited" and proxy_tunnel.held() == {NAME}

    @pytest.mark.parametrize("pair", ["shared", "legacy"])
    def test_a_start_whose_record_cannot_be_flushed_starts_the_copy_and_says_so(self, docker, pair):
        """The start reported a failure once the marker already said the copy runs, and left the earner down:
        the next heartbeat started it, so the owner (or the cap) was told the opposite of what happened."""
        if pair == "legacy":
            _legacy_pair(docker, "honeygain")
        else:
            _deploy("honeygain")
        proxy_tunnel.stop("honeygain", 3)
        assert docker.named(NAME).status == "exited"
        with _folder_fsync(errno.EIO):
            answer = proxy_tunnel.start("honeygain", 3, _socks() if pair == "shared" else None, None)
        # Started, so a 2xx: an error would have the UI keep the copy recorded as stopped (by the cap, too).
        assert answer["durable"] is False and "was started, but" in answer["warning"]
        assert answer["warning_wire"]["code"] == "reason.tunnel.start_not_durable"
        assert answer["warning_wire"]["params"]["name"] == NAME
        assert proxy_tunnel.held() == set()
        assert docker.named(NAME).status == "running"
        _heartbeat()
        assert docker.named(NAME).status == "running"

    def test_a_copy_whose_move_out_of_an_older_tunnel_fails_stays_stopped_until_the_next_try(self, docker):
        """A copy stops before its move, so a move that fails leaves it stopped in an older worker's tunnel, where no
        earner starts: that is the cost of never having two of one copy running. The next try moves it, and the
        heartbeat starts it in the new tunnel."""
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        earner = docker.named(NAME)
        real_create = docker.create
        failed = []

        def create(**kw):
            c = real_create(**kw)
            if kw["name"] == NAME + proxy_tunnel.STAGED_SUFFIX:
                real_rename = c.rename

                def rename(name):
                    if name == NAME and not failed:
                        failed.append(name)
                        raise APIError("500 Server Error: rename failed")
                    real_rename(name)

                c.rename = rename
            return c

        with patch.object(docker, "create", side_effect=create):
            _heartbeat()
            _heartbeat()
        assert failed, "the move never reached the clone's rename"
        assert docker.named(NAME) is earner and earner.status == "exited"
        assert earner.attrs["HostConfig"]["NetworkMode"] == f"container:{old.id}"
        assert proxy_tunnel.held() == set()  # still marked to run
        proxy_tunnel._replace_failed.clear()  # the next try, minutes later, moves it
        _heartbeat()
        _heartbeat()
        (new,) = docker.tunnels()
        clone = docker.named(NAME)
        assert new.id != old.id and clone.status == "running"
        assert clone.attrs["HostConfig"]["NetworkMode"] == f"container:{new.id}"


def _running(docker):
    return sorted(
        c.name for c in docker.by_id.values() if c.status == "running" and c.labels.get(LABEL_ROLE) != "tunnel"
    )


class TestRoundFiveFollowups:
    @staticmethod
    def _killed_mid_move(docker, step):
        """A legacy pair through proxy 3 whose move into the shared tunnel a worker died in, at ``step``."""
        _legacy_pair(docker, "honeygain", proxy=_socks())
        earner = docker.named(NAME)
        real_create = docker.create

        def killed(*_a, **_kw):
            raise SystemExit("worker killed")

        def create(**kw):
            c = real_create(**kw)
            if kw["name"] == NAME + proxy_tunnel.STAGED_SUFFIX:
                if step == "clone rename":
                    c.rename = killed
                elif step == "clone start":
                    c.start = killed
            return c

        if step == "member stop":
            earner.stop = killed
        elif step == "member rename":
            earner.rename = killed
        with patch.object(docker, "create", side_effect=create), pytest.raises(SystemExit):
            proxy_tunnel.migrate_legacy()
        for attr in ("stop", "rename"):
            earner.__dict__.pop(attr, None)
        for c in docker.by_id.values():
            for attr in ("rename", "start"):
                c.__dict__.pop(attr, None)
            if c.name.endswith(proxy_tunnel.STAGED_SUFFIX) or c is docker.named(NAME) and c is not earner:
                c.attrs["Created"] = _now()  # a worker just restarted: the move is too young to settle

    @pytest.mark.parametrize("step", ["member stop", "member rename", "clone rename", "clone start"])
    @pytest.mark.parametrize("then", ["stop", "redeploy", "remove"])
    def test_a_worker_that_dies_mid_move_never_leaves_the_old_container_running_aside(self, docker, step, then):
        """The member stopped only once its clone held the name. A worker that died in between left the old container
        running as <name>-moving: a Stop then stopped only the clone and said so, a redeploy started a second copy
        beside it, and a remove deleted only the clone while recover_moves gave the running one its name back.
        The member stops before it is renamed now, so the one aside is never running, and every path ends right."""
        self._killed_mid_move(docker, step)
        aside = docker.named(NAME + proxy_tunnel.MOVING_SUFFIX)
        assert aside is None or aside.status != "running", aside.status
        assert len(_running(docker)) <= 1
        if then == "stop":
            proxy_tunnel.stop("honeygain", 3)
            _heartbeat()
            assert _running(docker) == []
        elif then == "redeploy":
            _deploy("honeygain")
            _heartbeat()
            assert _running(docker) == [NAME]
        else:
            proxy_tunnel.remove("honeygain", 3)
            proxy_tunnel.recover_moves(min_age=0)
            _heartbeat()
            assert _running(docker) == []

    def test_a_stop_whose_data_folder_cannot_be_opened_still_stops_the_copy(self, docker):
        """The folder was opened outside the flush's error mapping: an open that failed after the rename (EMFILE)
        raised a plain error, so the stop skipped the halt and the copy kept running while the marker said stopped."""
        _deploy("honeygain")
        real = os.open

        def open_(path, flags, *args, **kwargs):
            if os.path.isdir(path):
                raise OSError(errno.EMFILE, os.strerror(errno.EMFILE))
            return real(path, flags, *args, **kwargs)

        with patch.object(proxy_tunnel.os, "open", side_effect=open_):
            out = proxy_tunnel.stop("honeygain", 3)
        assert out["was_running"] is True and out["durable"] is False
        assert proxy_tunnel.held() == {NAME}
        assert docker.named(NAME).status == "exited"

    @pytest.mark.parametrize("how", ["start without settings", "worker start", "heartbeat"])
    def test_a_routed_legacy_pair_moves_into_its_own_tunnel_never_the_shared_one(self, docker, how):
        """A start with no settings (an older UI), the worker start and the heartbeat moved a routed service's legacy
        pair into the proxy's shared tunnel, beside every other service's earner; a start with settings keeps a
        routed service in a tunnel of its own."""
        _deploy("earnapp")  # another service's copy, in the proxy's shared tunnel
        legacy = _legacy_pair(docker, "honeygain", proxy=_socks())
        _made_by_an_older_worker(legacy)
        if how == "start without settings":
            proxy_tunnel.stop("honeygain", 3)
        elif how == "heartbeat":
            docker.named(NAME).stop()  # not held: the heartbeat starts it, so it moves first
        with patch.object(proxy_tunnel.route_gate, "routed", return_value={"honeygain": 3}):
            if how == "start without settings":
                proxy_tunnel.start("honeygain", 3, None, None)
            elif how == "worker start":
                assert proxy_tunnel.migrate_legacy() == [NAME]
            else:
                _heartbeat()
                _heartbeat()
        own = docker.named(proxy_tunnel.shared_tunnel_name(3, "honeygain"))
        shared = docker.named(proxy_tunnel.shared_tunnel_name(3))
        assert own is not None and own.labels.get(proxy_tunnel.LABEL_TUNNEL_FOR) == "honeygain"
        earner = docker.named(NAME)
        assert earner.attrs["HostConfig"]["NetworkMode"] == f"container:{own.id}"
        assert _member_ids(docker, shared) == ["cashpilot-earnapp-p3"]
        assert docker.named(proxy_tunnel.tunnel_name("honeygain", 3)) is None
        assert earner.status == "running" and own.status == "running"


class TestRoundSixFollowups:
    @pytest.mark.parametrize("cap", ["NET_ADMIN", "CAP_NET_RAW", "sys_admin", "ALL"])
    def test_a_copy_holding_a_capability_that_reaches_the_firewall_is_never_carried_into_a_tunnel(self, docker, cap):
        """The worker API refuses these for a proxied copy (_validate_proxied): in a tunnel's namespace they could
        flush its firewall. A move carried them, into a namespace every other copy through that proxy shares."""
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        earner = docker.named(NAME)
        earner.attrs["HostConfig"]["CapAdd"] = ["NET_BIND_SERVICE", cap]
        _heartbeat()
        assert docker.named(NAME) is earner and earner.status == "running"
        assert earner.attrs["HostConfig"]["NetworkMode"] == f"container:{old.id}"
        assert docker.tunnels() == [old]
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="which a proxied copy never gets"):
            proxy_tunnel._clone_into(docker, earner, old)
        assert docker.named(NAME + proxy_tunnel.STAGED_SUFFIX) is None and earner.status == "running"

    def test_a_moved_copy_keeps_its_harmless_capabilities_but_never_a_weaker_confinement(self, docker):
        """SecurityOpt was carried verbatim, so a recorded seccomp=unconfined replaced the no-new-privileges every
        proxied copy gets."""
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        earner = docker.named(NAME)
        earner.attrs["HostConfig"]["CapAdd"] = ["NET_BIND_SERVICE"]
        earner.attrs["HostConfig"]["SecurityOpt"] = ["seccomp=unconfined", "apparmor=unconfined"]
        _heartbeat()
        clone = docker.named(NAME)
        assert clone is not earner and clone.status == "running"
        assert clone.attrs["HostConfig"]["NetworkMode"] != f"container:{old.id}"
        assert clone.kw["cap_add"] == ["NET_BIND_SERVICE"]
        assert clone.kw["security_opt"] == ["no-new-privileges:true"]

    def test_the_worker_start_migration_gives_up_on_a_pull_that_never_returns(self, docker):
        """migrate_legacy pulled the tunnel image with no deadline under the proxy's lock: a Stop through that
        proxy, the traffic cap's too, waited for as long as the pull hung."""
        _legacy_pair(docker, "honeygain", proxy=_socks())
        release = threading.Event()
        pulls = []

        def pull(image):
            pulls.append(image)
            release.wait(3)  # never returns within the test's bound

        try:
            with (
                patch.object(docker, "pull", side_effect=pull),
                patch.object(proxy_tunnel, "REPLACE_PULL_SECONDS", 0.2),
            ):
                began = time.monotonic()
                moved = proxy_tunnel.migrate_legacy()
                took = time.monotonic() - began
        finally:
            release.set()
        assert pulls, "the migration never pulled the tunnel image"
        assert moved == [] and took < 2, took
        assert not proxy_tunnel._deploy_lock(3).locked()
        assert docker.named(NAME).status == "running"
        assert docker.named(proxy_tunnel.tunnel_name("honeygain", 3)).status == "running"


class TestRoundSevenFollowups:
    def test_a_moved_copy_never_keeps_dockers_default_capabilities(self, docker):
        """The move carried the member's recorded CapDrop: one that dropped only MKNOD, with no CapAdd, kept Docker's
        default NET_RAW inside the tunnel's namespace, where raw frames skip its firewall. Every proxied copy gets
        every capability dropped (orchestrator.deploy_raw), the moved one too."""
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        earner = docker.named(NAME)
        earner.attrs["HostConfig"]["CapDrop"] = ["MKNOD"]
        earner.attrs["HostConfig"]["CapAdd"] = None
        _heartbeat()
        clone = docker.named(NAME)
        assert clone is not earner and clone.status == "running"
        assert clone.attrs["HostConfig"]["NetworkMode"] != f"container:{old.id}"
        assert clone.kw["cap_drop"] == ["ALL"] and clone.kw.get("cap_add") is None

    def test_a_copy_that_can_never_move_is_refused_before_any_tunnel_is_built(self, docker):
        """The refusal ran only once a whole new tunnel was pulled, started and logged in: one such copy made every
        start through the proxy, and every heartbeat try, build one and throw it away. And the error did not say
        what to do."""
        _deploy("earnapp")
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        docker.named("cashpilot-earnapp-p3").attrs["HostConfig"]["Devices"] = [
            {"PathOnHost": "/dev/dri/renderD128", "PathInContainer": "/dev/dri/card0", "CgroupPermissions": "r"},
        ]
        proxy_tunnel.stop("honeygain", 3)
        docker.events.clear()  # the first deploy built the shared tunnel under the staged name
        for proxy in (_socks(), None):
            with pytest.raises(proxy_tunnel.ProxyTunnelError) as err:
                proxy_tunnel.start("honeygain", 3, proxy, None)
            assert "cashpilot-earnapp-p3 holds host devices" in str(err.value)
            assert "Remove cashpilot-earnapp-p3" in str(err.value)
        for _ in range(3):
            proxy_tunnel._replace_failed.clear()
            _heartbeat()
        assert ("create", "cashpilot-tunnel-p3" + proxy_tunnel.STAGED_SUFFIX) not in docker.events
        assert docker.tunnels() == [old]
        assert docker.named("cashpilot-earnapp-p3").attrs["HostConfig"]["NetworkMode"] == f"container:{old.id}"

    @staticmethod
    def _killed_mid_shared_move(docker):
        """earnapp and honeygain in an older worker's shared tunnel, whose replacement a worker died in just after
        honeygain was renamed aside: only cashpilot-honeygain-p3-moving (stopped) and -next are left of it."""
        _deploy("earnapp")
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        real_create = docker.create

        def killed(*_a, **_kw):
            raise SystemExit("worker killed")

        def create(**kw):
            c = real_create(**kw)
            if kw["name"] == NAME + proxy_tunnel.STAGED_SUFFIX:
                c.rename = killed
            return c

        with patch.object(docker, "create", side_effect=create), pytest.raises(SystemExit):
            proxy_tunnel._replace_restarting(docker, old)
        for c in docker.by_id.values():
            c.__dict__.pop("rename", None)
        assert docker.named(NAME) is None
        assert docker.named(NAME + proxy_tunnel.MOVING_SUFFIX).status == "exited"
        assert docker.named(NAME + proxy_tunnel.STAGED_SUFFIX) is not None
        assert docker.named(proxy_tunnel.tunnel_name("honeygain", 3)) is None  # no legacy tunnel to find it by

    def test_a_stop_of_a_copy_left_half_moved_in_a_shared_tunnel_holds(self, docker):
        """With only the two halves left and no legacy tunnel, the Stop was refused as "no proxied copy" before the
        stop was written down: recover_moves gave the copy its name back and the heartbeat started it."""
        self._killed_mid_shared_move(docker)
        assert proxy_tunnel.held() == set()
        # The owner never stopped it, so it counts as running, as a stopped copy in a live shared tunnel does: the
        # cap then marks it, and its monthly reset starts it again (main._release_capped_copies).
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}
        assert proxy_tunnel.held() == {NAME}
        proxy_tunnel.recover_moves(min_age=0)
        for _ in range(3):
            proxy_tunnel._replace_failed.clear()
            _heartbeat()
        assert NAME not in _running(docker)
        assert "cashpilot-earnapp-p3" in _running(docker)

    def test_a_remove_of_a_copy_left_half_moved_in_a_shared_tunnel_leaves_nothing_to_restore(self, docker):
        """_remove deletes <name>-moving too: left behind, recover_moves gave it the name back, and in a shared
        tunnel, which the remove keeps for the other copies, the heartbeat started it again."""
        self._killed_mid_shared_move(docker)
        proxy_tunnel.remove("honeygain", 3)
        proxy_tunnel.recover_moves(min_age=0)
        for _ in range(3):
            proxy_tunnel._replace_failed.clear()
            _heartbeat()
        assert NAME not in _running(docker)
        assert not [c.name for c in docker.by_id.values() if c.name.startswith(NAME)]
        assert "cashpilot-earnapp-p3" in _running(docker)

    def test_control_a_stop_of_a_half_moved_copy_the_owner_had_stopped_reports_not_running(self, docker):
        self._killed_mid_shared_move(docker)
        proxy_tunnel._set_held(NAME, True, strict=True)
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": False}
        assert proxy_tunnel.held() == {NAME}


class TestRoundEightFollowups:
    def test_a_half_that_cannot_stop_never_keeps_the_copy_or_its_tunnel_running(self, docker):
        """A half's failed stop escaped before the named copy and its tunnel were stopped: the marker said stopped,
        so the heartbeat left the copy running for good."""
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        earner = docker.named(NAME)

        def cannot_remove(force=False, v=False):
            raise APIError("500 Server Error: remove timed out")

        earner.remove = cannot_remove  # the move succeeds, its predecessor stays as <name>-moving
        _heartbeat()
        clone = docker.named(NAME)
        moving = docker.named(NAME + proxy_tunnel.MOVING_SUFFIX)
        assert clone is not earner and clone.status == "running" and moving is earner
        tunnel = docker.named("cashpilot-tunnel-p3")
        assert moving.id in docker.by_id and tunnel.status == "running"

        def cannot_stop(timeout=None):
            raise APIError("500 Server Error: stop timed out")

        moving.stop = cannot_stop
        answer = proxy_tunnel.stop("honeygain", 3)
        assert proxy_tunnel.held() == {NAME}
        assert clone.status == "exited" and tunnel.status == "exited"
        # A stop, never an error: the cap marks the copy it stopped, so its reset starts it again.
        assert answer["was_running"] is True
        assert "durable" not in answer
        assert "could not be stopped" in answer["warning"] and "stop timed out" in answer["warning"]

    def test_a_half_that_still_runs_and_cannot_stop_is_a_failed_stop_the_cap_retries(self, docker):
        """A half that cannot stop was turned into a warning even when it still ran: the cap dropped its retry while
        that copy kept using the proxy. Only a half that was already down is a warning."""
        _deploy("honeygain")
        _made_by_an_older_worker(docker.named("cashpilot-tunnel-p3"))
        earner = docker.named(NAME)

        def cannot_remove(force=False, v=False):
            raise APIError("500 Server Error: remove timed out")

        earner.remove = cannot_remove
        _heartbeat()
        moving = docker.named(NAME + proxy_tunnel.MOVING_SUFFIX)
        moving.status = "running"  # not what a current worker leaves, but a stop must never hide it

        def cannot_stop(timeout=None):
            raise APIError("500 Server Error: stop timed out")

        moving.stop = cannot_stop
        with pytest.raises(APIError, match="stop timed out"):
            proxy_tunnel.stop("honeygain", 3)
        assert proxy_tunnel.held() == {NAME}
        assert docker.named(NAME).status == "exited"
        # The cap's retry: the half still runs, so the copy counts as running and is marked.
        moving.stop = lambda timeout=None: setattr(moving, "status", "exited")
        assert proxy_tunnel.stop("honeygain", 3)["was_running"] is True

    def test_a_half_that_cannot_stop_still_leaves_a_capped_copy_marked_for_its_reset(self, docker):
        """A half's failed stop raised after the copy and its tunnel were down and the marker held: the cap read
        "could not stop", a second stop found the copy held and down (was_running False), so it was never marked
        and the monthly reset never started it again."""
        _deploy("honeygain")
        _made_by_an_older_worker(docker.named("cashpilot-tunnel-p3"))
        earner = docker.named(NAME)

        def cannot_remove(force=False, v=False):
            raise APIError("500 Server Error: remove timed out")

        earner.remove = cannot_remove
        _heartbeat()
        moving = docker.named(NAME + proxy_tunnel.MOVING_SUFFIX)
        calls = {"n": 0}

        def stop_fails_once(timeout=None):
            calls["n"] += 1
            if calls["n"] == 1:
                raise APIError("500 Server Error: stop timed out")

        moving.stop = stop_fails_once
        with patch.object(worker_api, "_verify_api_key"):
            answer = TestClient(worker_api.app, raise_server_exceptions=False).post("/api/proxied/honeygain/3/stop")
        assert answer.status_code == 200, answer.text
        body = answer.json()
        assert body["status"] == "stopped" and body["was_running"] is True and "stop timed out" in body["warning"]

    def test_a_retired_older_tunnel_with_an_unmovable_copy_never_starts_the_tunnel_under_the_name(self, docker):
        """The refusal comes before the down tunnel under the name is started for the move: after it, _move_members
        refused the copy, and that tunnel stayed up for copies that were all stopped."""
        old, current = _older_tunnel_retired_beside_a_current_one(docker)
        proxy_tunnel.stop("earnfm", 3)  # the only copy in the current tunnel, which goes down with it
        assert current.status == "exited"
        docker.named(NAME).attrs["HostConfig"]["Devices"] = [
            {"PathOnHost": "/dev/dri/renderD128", "PathInContainer": "/dev/dri/card0", "CgroupPermissions": "r"},
        ]
        starts = current.starts
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="holds host devices"):
            proxy_tunnel._replace_restarting(docker, old)
        assert current.status == "exited" and current.starts == starts
        assert docker.named(NAME).attrs["HostConfig"]["NetworkMode"] == f"container:{old.id}"

    def test_a_redeploy_of_a_lone_copy_with_host_devices_keeps_it_aside_and_succeeds(self, docker):
        """The copy a deploy replaces is kept aside, never moved, so its devices are no reason to refuse: only the
        other copies in its tunnel would move."""
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        earner = docker.named(NAME)
        earner.attrs["HostConfig"]["Devices"] = [
            {"PathOnHost": "/dev/dri/renderD128", "PathInContainer": "/dev/dri/card0", "CgroupPermissions": "r"},
        ]
        _deploy("honeygain")
        new = docker.named(NAME)
        assert new is not earner and new.status == "running"
        assert not new.attrs["HostConfig"].get("Devices")
        (tunnel,) = docker.tunnels()
        assert tunnel is not old and new.attrs["HostConfig"]["NetworkMode"] == f"container:{tunnel.id}"


class TestRoundNineFollowups:
    def test_a_stop_of_a_copy_left_only_as_its_old_earner_aside_holds(self, docker):
        """With the name free, a failed redeploy's old earner aside (<name>-replaced) is the copy. The Stop did not
        look it up and was refused as "no proxied copy" before the stop was written down: the heartbeat gave it
        its name back and started the copy the owner had stopped."""
        aside = _left_aside(docker)
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}  # never stopped by the owner: wanted
        assert proxy_tunnel.held() == {NAME}
        for _ in range(3):
            _heartbeat()
        assert aside.name == NAME and aside.status == "exited"

    def test_control_a_stop_of_an_aside_the_owner_had_stopped_reports_not_running(self, docker):
        _left_aside(docker)
        proxy_tunnel._set_held(NAME, True, strict=True)
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": False}

    def test_a_copy_and_its_tunnel_down_after_a_reboot_count_as_running_for_the_cap(self, docker):
        """Both exited and never stopped by the owner: the stop answered was_running False, so the cap never marked
        the copy it held, and its monthly reset never started it again."""
        _deploy("honeygain")
        for c in docker.by_id.values():
            c.status = "exited"
        with patch.object(worker_api, "_verify_api_key"):
            answer = TestClient(worker_api.app, raise_server_exceptions=False).post("/api/proxied/honeygain/3/stop")
        assert answer.status_code == 200, answer.text
        assert answer.json()["was_running"] is True
        assert proxy_tunnel.held() == {NAME}
        # Held now, so a second stop of the same copy is the owner's own stop: not marked again.
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": False}

    def test_a_held_copy_that_still_runs_counts_as_running(self, docker):
        """A stop that wrote the marker and then failed is tried again: the copy still runs, so the cap marks it."""
        _deploy("honeygain")
        proxy_tunnel._set_held(NAME, True, strict=True)
        assert docker.named(NAME).status == "running"
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}

    def test_a_copy_left_only_as_young_halves_is_listed_so_its_hold_stays(self, docker):
        """recover_moves leaves a young pair alone, and status skipped both halves: the heartbeat said the routes
        were read and listed no copy, so the UI let go of the copy's unconfirmed ids past their time while the
        copy could still be recovered and run them."""
        from app import main

        TestRoundSevenFollowups._killed_mid_shared_move(docker)
        clone = docker.named(NAME + proxy_tunnel.STAGED_SUFFIX)
        clone.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")  # a move still young
        with patch.object(orchestrator, "_identity_entry", return_value={"identity_digest": "d"}):
            entries = _heartbeat()
        (entry,) = [e for e in entries if e["slug"] == "honeygain"]
        assert entry["name"] == NAME and "identity_digest" not in entry
        moving = docker.named(NAME + proxy_tunnel.MOVING_SUFFIX)
        assert moving is not None and moving.status == "exited"  # listed, never started or recovered here
        assert docker.named(NAME) is None
        for e in entries:
            e["routed"] = True  # worker_api._mark_routed, for a routed service
        containers = main._ledger_containers([], {"proxied": entries})
        hold = {"slug": "honeygain", "copy": 1, "env": {"K": "new"}, "age": 10**9, "instance": "pending-1"}
        settle = AsyncMock()
        with (
            patch.object(main.database, "pending_identities", AsyncMock(return_value=[hold])),
            patch.object(main, "_identity_digest_keys", AsyncMock(return_value=["k"])),
            patch.object(main.database, "active_identity_values", AsyncMock(return_value={"1": {"K": "old"}})),
            patch.object(main.database, "settle_pending_identities", settle),
        ):
            asyncio.run(main._settle_pending_identities(7, containers, complete=True, deadline=True))
        settle.assert_not_awaited()


class TestRoundTenFollowups:
    def test_a_legacy_copy_left_only_as_its_halves_with_its_tunnel_down_counts_as_running(self, docker):
        """migrate_legacy moves only a pair the owner wanted running, so its halves are a copy never stopped. With
        no named earner, its legacy tunnel down by name took the legacy rule (live only): the halves are always
        down, so the stop answered was_running False, the cap never marked the copy it held, and its monthly
        reset never started it again."""
        TestRoundFiveFollowups._killed_mid_move(docker, "clone rename")
        assert docker.named(NAME) is None
        legacy = docker.named(proxy_tunnel.tunnel_name("honeygain", 3))
        assert legacy is not None
        legacy.stop()
        assert proxy_tunnel.held() == set()
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}
        assert proxy_tunnel.held() == {NAME}

    def test_a_legacy_earner_whose_tunnel_is_gone_counts_only_live(self, docker):
        """An older worker's stop left no marker, and nothing starts an earner with no tunnel: down and unheld, it
        was stopped by its owner. With its tunnel gone the stop took the shared rule and answered was_running
        True, so the cap marked it and its monthly reset started a copy its owner had stopped."""
        tunnel = _legacy_pair(docker, "honeygain", running=False)
        tunnel.remove(force=True)
        earner = docker.named(NAME)
        assert earner.status == "exited" and proxy_tunnel._tunnel_of(docker, earner, "honeygain", 3) is None
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": False}
        assert proxy_tunnel.held() == {NAME}

    def test_a_legacy_pair_killed_mid_move_with_its_named_earner_still_counts_as_running(self, docker):
        """migrate_legacy moves only a pair the owner wanted running. Killed after the clone was made and before the
        member was renamed aside, the named earner and its -next clone are both left: the legacy rule (live only)
        answered was_running False for them, so the cap never marked the copy and its reset never started it."""
        TestRoundFiveFollowups._killed_mid_move(docker, "member rename")
        assert docker.named(NAME) is not None and docker.named(NAME + proxy_tunnel.STAGED_SUFFIX) is not None
        docker.named(proxy_tunnel.tunnel_name("honeygain", 3)).stop()
        assert proxy_tunnel.held() == set()
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}

    def test_a_down_legacy_tunnel_left_with_no_earner_counts_as_stopped(self, docker):
        """Docker restarts a legacy tunnel unless its owner stopped it. Left down with no earner, it answered
        was_running True, so the cap marked a copy that can never start, and its reset retried the start on every
        heartbeat."""
        _legacy_pair(docker, "honeygain", running=False)
        docker.named(NAME).remove(force=True)
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": False}
        assert proxy_tunnel.held() == {NAME}

    def test_control_a_live_legacy_earner_whose_tunnel_is_gone_counts_as_running(self, docker):
        tunnel = _legacy_pair(docker, "honeygain")
        tunnel.remove(force=True)
        assert docker.named(NAME).status == "running"
        assert proxy_tunnel.stop("honeygain", 3) == {"was_running": True}


class TestARestartInPlace:
    """proxy_tunnel.restart: what the UI's windowed health sweep asks for a copy stuck in a state a restart clears.

    A stop and a start would do it too, but the stop marks the copy held first,
    so a start that then failed would leave it stopped for good. A restart
    writes no marker and keeps the container, so its device id stays."""

    def test_the_copy_restarts_in_its_tunnel_and_nothing_else_moves(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner, other = docker.named(NAME), docker.named("cashpilot-earnfm-p3")
        before = (earner.starts, other.starts, tunnel.starts, len(docker.events))
        assert proxy_tunnel.restart("honeygain", 3) == {"restarted": NAME}
        assert docker.named(NAME) is earner and earner.status == "running"
        assert earner.starts == before[0] + 1
        assert (other.starts, tunnel.starts) == before[1:3]
        assert docker.events[before[3] :] == [("stop", NAME)]
        assert proxy_tunnel.held() == set()

    def test_a_copy_its_owner_stopped_is_left_stopped(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        earner = docker.named(NAME)
        starts = earner.starts
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="left stopped"):
            proxy_tunnel.restart("honeygain", 3)
        assert earner.status == "exited" and earner.starts == starts
        assert proxy_tunnel.held() == {NAME}

    def test_a_copy_that_is_not_running_is_left_as_it_is(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        earner.status = "exited"
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="not running"):
            proxy_tunnel.restart("honeygain", 3)
        assert earner.status == "exited" and proxy_tunnel.held() == set()

    def test_a_copy_whose_tunnel_is_not_ready_is_not_restarted(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        starts = earner.starts
        docker.broken_auth.add(docker.named("cashpilot-tunnel-p3").files["proxy_auth"])
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="was not restarted") as err:
            proxy_tunnel.restart("honeygain", 3)
        assert err.value.status_code == 503
        assert earner.status == "running" and earner.starts == starts
        assert proxy_tunnel.held() == set()

    def test_a_copy_a_failed_deploy_left_is_not_restarted(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        starts = earner.starts
        proxy_tunnel._set_failed(earner.id, True)
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="did not finish"):
            proxy_tunnel.restart("honeygain", 3)
        assert earner.starts == starts

    def test_a_restart_reads_the_copy_only_after_a_stop_under_the_proxys_lock(self, docker):
        """The owner's stop, the cap's and a deploy hold the proxy's lock: a restart asked meanwhile waits for them."""
        _deploy("honeygain")
        earner = docker.named(NAME)
        outcome: list[Any] = []

        def _restart() -> None:
            try:
                outcome.append(proxy_tunnel.restart("honeygain", 3))
            except proxy_tunnel.ProxyTunnelError as exc:
                outcome.append(exc)

        with proxy_tunnel._deploy_lock(3):
            worker = threading.Thread(target=_restart)
            worker.start()
            worker.join(0.3)
            assert outcome == [], "the restart ran while the proxy's lock was held"
            proxy_tunnel._stop("honeygain", 3)  # what stop() does under that lock
        worker.join(5)
        assert len(outcome) == 1 and "left stopped" in str(outcome[0])
        assert earner.status == "exited" and proxy_tunnel.held() == {NAME}

    def test_the_worker_route_answers_a_restart_a_refusal_and_no_such_copy(self, docker):
        _deploy("honeygain")
        with patch.object(worker_api, "_verify_api_key"):
            api = TestClient(worker_api.app, raise_server_exceptions=False)
            assert api.post("/api/proxied/earnfm/3/restart").status_code == 404
            ok = api.post("/api/proxied/honeygain/3/restart")
            proxy_tunnel.stop("honeygain", 3)
            held = api.post("/api/proxied/honeygain/3/restart")
            report = api.post("/api/proxied/honeygain/3/restart", json={"report_stopped": True})
        assert ok.status_code == 200 and ok.json() == {"status": "restarted", "restarted": NAME}
        assert held.status_code == 409 and "left stopped" in held.json()["detail"]
        assert report.status_code == 409 and report.json()["detail"]["error"] == "proxied_copy_stopped"


class TestContainerIdGuardsHold:
    """The ID checks that keep a container CashPilot did not make out of a move, a recovery or a failed deploy."""

    @pytest.mark.parametrize("record", ["none", "other-clone"])
    def test_recover_moves_keeps_the_aside_copy_when_another_container_holds_the_name(self, docker, record):
        _deploy("honeygain")
        aside = docker.named(NAME)
        aside.stop()
        aside.rename(NAME + proxy_tunnel.MOVING_SUFFIX)
        stranger = docker.create(name=NAME, image="x/y:1", labels=dict(aside.labels))
        if record == "other-clone":
            proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, NAME, aside.id, "f" * 64)
        conflicts: dict[str, str] = {}
        assert proxy_tunnel.recover_moves(0, conflicts=conflicts) == []
        assert "move record cannot identify" in conflicts[NAME]
        assert docker.by_id.get(aside.id) is aside and aside.name == NAME + proxy_tunnel.MOVING_SUFFIX
        assert docker.named(NAME) is stranger

    def test_a_failed_deploy_keeps_a_container_another_client_put_under_the_name(self, docker):
        made: list[Any] = []

        def raced_then_failed(*, slug, name, network_mode, labels, **_kw):
            # Another client creates the container; this deploy never saw it created (no on_created).
            made.append(
                docker.create(
                    name=name,
                    image="x/y:1",
                    network_mode=network_mode,
                    labels={**labels, LABEL_SERVICE: slug, LABEL_MANAGED: "true"},
                )
            )
            raise orchestrator.ContainerRuntimeError("409 Conflict: the name is in use")

        with (
            patch.object(orchestrator, "deploy_raw", side_effect=raced_then_failed),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy("honeygain")
        (other,) = made
        assert docker.by_id.get(other.id) is other and docker.named(NAME) is other
        assert other.id not in proxy_tunnel._read_names(proxy_tunnel.FAILED_MARKER)

    def test_a_start_that_sends_none_uses_the_workers_saved_id(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        proxy_tunnel.stop("honeygain", 3)
        _made_by_an_older_worker(docker.named("cashpilot-tunnel-p3"))
        assert proxy_tunnel._recorded_containers()[NAME] == earner.id
        proxy_tunnel.start("honeygain", 3, _socks(), None, expected_container="none")
        moved = docker.named(NAME)
        assert moved.status == "running" and moved.id != earner.id
        assert proxy_tunnel._recorded_containers()[NAME] == moved.id

    def test_a_move_saves_the_new_id_before_the_original_goes(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        proxy_tunnel.stop("honeygain", 3)
        _made_by_an_older_worker(docker.named("cashpilot-tunnel-p3"))
        real_remove = FakeContainer.remove

        class WorkerStopped(BaseException):
            pass

        def remove_then_stop(self, force=False, v=False):
            real_remove(self, force=force, v=v)
            if self.id == earner.id:
                raise WorkerStopped  # the worker exits just after Docker removed the original

        with patch.object(FakeContainer, "remove", remove_then_stop), pytest.raises(WorkerStopped):
            proxy_tunnel.start("honeygain", 3, _socks(), None, expected_container="none")
        moved = docker.named(NAME)
        assert earner.id not in docker.by_id and moved.id != earner.id
        assert proxy_tunnel._recorded_containers()[NAME] == moved.id

    def test_removing_both_halves_of_a_move_drops_the_saved_id(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        earner = docker.named(NAME)
        earner.rename(NAME + proxy_tunnel.MOVING_SUFFIX)
        docker.create(name=NAME + proxy_tunnel.STAGED_SUFFIX, image="x/y:1", labels=dict(earner.labels))
        assert NAME in proxy_tunnel._recorded_containers()
        proxy_tunnel.remove_all("honeygain")
        assert docker.named(NAME + proxy_tunnel.MOVING_SUFFIX) is None
        assert docker.named(NAME + proxy_tunnel.STAGED_SUFFIX) is None
        assert NAME not in proxy_tunnel._recorded_containers()
        assert "cashpilot-earnfm-p3" in proxy_tunnel._recorded_containers()

    def test_a_half_of_a_move_docker_keeps_keeps_the_saved_id(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        earner.rename(NAME + proxy_tunnel.MOVING_SUFFIX)
        staged = docker.create(name=NAME + proxy_tunnel.STAGED_SUFFIX, image="x/y:1", labels=dict(earner.labels))
        real_remove = FakeContainer.remove

        def refuse_staged(self, force=False, v=False):
            if self.id != staged.id:  # Docker answers, and keeps this one
                real_remove(self, force=force, v=v)

        with patch.object(FakeContainer, "remove", refuse_staged), pytest.raises(proxy_tunnel.ProxyTunnelError):
            proxy_tunnel.remove_all("honeygain")
        assert docker.named(NAME + proxy_tunnel.STAGED_SUFFIX) is staged
        assert NAME in proxy_tunnel._recorded_containers()

    @pytest.mark.parametrize("aside_kept", [True, False], ids=["docker-keeps-the-aside", "only-the-aside-left"])
    def test_a_redeploys_aside_counts_as_the_copy_when_removing_all(self, docker, aside_kept):
        _deploy("honeygain")
        earner = docker.named(NAME)
        aside = docker.create(name=NAME + orchestrator.REPLACED_SUFFIX, image="x/y:1", labels=dict(earner.labels))
        real_remove = FakeContainer.remove

        def keep_the_aside(self, force=False, v=False):
            if self.id != aside.id:  # Docker answers, and keeps this one
                real_remove(self, force=force, v=v)

        if aside_kept:
            # A container of the copy survives under its -replaced name: the saved ID stays.
            with patch.object(FakeContainer, "remove", keep_the_aside), pytest.raises(proxy_tunnel.ProxyTunnelError):
                proxy_tunnel.remove_all("honeygain")
            assert docker.named(NAME) is None and docker.named(aside.name) is aside
            assert NAME in proxy_tunnel._recorded_containers()
        else:
            # Only the aside was left: removing it removes the last of the copy.
            real_remove(earner)
            proxy_tunnel.remove_all("honeygain")
            assert docker.named(aside.name) is None
            assert NAME not in proxy_tunnel._recorded_containers()

    @pytest.mark.parametrize("removal", ["removed", "docker-keeps-it"])
    def test_a_clone_whose_inspect_fails_is_identified_by_its_docker_id(self, docker, removal):
        """docker-py inspects a new container before it returns it: the clone's ID comes from the create answer."""
        import requests

        _deploy("honeygain")
        earner = docker.named(NAME)
        proxy_tunnel.stop("honeygain", 3)
        _made_by_an_older_worker(docker.named("cashpilot-tunnel-p3"))
        staged = NAME + proxy_tunnel.STAGED_SUFFIX
        real_create, real_get = FakeDocker.create, FakeDocker.get

        def created(self, **kw):
            return real_create(self, **kw).id

        def sdk_create(self, **kw):
            # docker-py's ContainerCollection.create: create, then an inspect that times out.
            if kw["name"] == staged:
                real_create(self, **kw)
                raise requests.exceptions.ReadTimeout("inspect timed out")
            return real_create(self, **kw)

        def inspect_times_out(self, key):
            found = real_get(self, key)
            if found.name == staged and key == found.id:
                raise requests.exceptions.ReadTimeout("inspect timed out")
            return found

        def refuse(self, container_id, force=False, v=False):
            raise requests.exceptions.ReadTimeout("remove timed out")

        with (
            patch.object(orchestrator, "_create_container_id", lambda client, kw: created(client, **kw)),
            patch.object(FakeDocker, "create", sdk_create),
            patch.object(FakeDocker, "get", inspect_times_out),
            patch.object(FakeDocker, "remove_container", refuse) if removal != "removed" else contextlib.nullcontext(),
            pytest.raises(requests.exceptions.ReadTimeout),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), None, expected_container="none")
        assert docker.named(NAME) is earner
        if removal == "removed":
            assert docker.named(staged) is None
        else:
            # The move record names the clone: the heartbeat removes it, never by its name alone.
            leftover = docker.named(staged)
            for c in (earner, leftover):
                c.attrs["Created"] = "2026-01-01T00:00:00Z"
            conflicts: dict[str, str] = {}
            assert proxy_tunnel.recover_moves(0, conflicts=conflicts) == [f"removed {staged}"], conflicts
            assert docker.named(staged) is None and docker.named(NAME) is earner
        proxy_tunnel.start("honeygain", 3, _socks(), None, expected_container="none")
        assert docker.named(NAME).status == "running"

    def test_a_failed_created_id_record_reports_its_own_error_and_keeps_the_copy(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        refused = proxy_tunnel.ProxyTunnelError(f"Could not record the created container for {NAME}.")
        with (
            patch.object(proxy_tunnel, "_record_created", side_effect=refused),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="Could not record the created container"),
        ):
            _deploy("honeygain")
        assert docker.named(NAME) is earner
        assert [c.name for c in docker.by_id.values() if c.labels.get(LABEL_SERVICE) == "honeygain"] == [NAME]

    @pytest.mark.parametrize("how", ["remove", "remove_all"])
    def test_removing_a_copy_drops_its_saved_id(self, docker, how):
        _deploy("honeygain")
        _deploy("earnfm")
        assert {NAME, "cashpilot-earnfm-p3"} <= set(proxy_tunnel._recorded_containers())
        if how == "remove":
            proxy_tunnel.remove("honeygain", 3)
        else:
            proxy_tunnel.remove_all("honeygain")
        assert NAME not in proxy_tunnel._recorded_containers()
        assert "cashpilot-earnfm-p3" in proxy_tunnel._recorded_containers()


# ---------------------------------------------------------------------------
# Isolated tunnels: a copy that holds NET_ADMIN or NET_RAW, or /dev/net/tun
# ---------------------------------------------------------------------------

OWN_TUNNEL = "cashpilot-tunnel-p3-bitping.own"


def _deploy_isolated(slug="bitping", cap_add=("NET_RAW",), devices=None, proxy=None):
    earner = {"image": f"{slug}/{slug}:1", "env": {"K": slug}, "cap_add": list(cap_add)}
    if devices:
        earner["devices"] = list(devices)
    return proxy_tunnel.deploy(slug, 3, earner, proxy or _socks(), None)


def _gate(docker, tunnel):
    tag = tunnel.labels[proxy_tunnel.LABEL_GATE]
    return docker.named(proxy_tunnel.gate_name(tag))


def _tripped(container):
    container.status = "exited"
    container.attrs["State"]["ExitCode"] = proxy_tunnel.TRIP_EXIT


class TestIsolatedTunnel:
    @pytest.mark.parametrize("inspect_refused", [False, True])
    @pytest.mark.parametrize("trips_before_retry", [False, True])
    def test_heartbeat_retries_a_failed_gates_stop_before_removing_it(
        self, docker, inspect_refused, trips_before_retry
    ):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        proxy_tunnel.stop("bitping", 3)
        previous = _gate(docker, tunnel)
        failed = []

        def refuse_readiness(gate):
            failed.append(gate)
            gate.stop = MagicMock(side_effect=APIError("stop refused"))
            if inspect_refused:
                gate.reload = MagicMock(side_effect=APIError("inspect refused"))
            raise proxy_tunnel.ProxyTunnelError("gate did not become ready")

        with (
            patch.object(proxy_tunnel, "_wait_ready", refuse_readiness),
            proxy_tunnel._deploy_lock(3),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="gate did not become ready"),
        ):
            proxy_tunnel._gate_up(docker, tunnel, keep_trip=True)
        (gate,) = failed
        assert gate is not previous and _gate(docker, tunnel) is gate and gate.status == "running"
        gate.stop = FakeContainer.stop.__get__(gate)
        gate.reload = FakeContainer.reload.__get__(gate)
        if trips_before_retry:
            _tripped(gate)

        _heartbeat()

        if trips_before_retry:
            assert _gate(docker, tunnel) is gate and proxy_tunnel.tripped(docker, tunnel)
        else:
            assert _gate(docker, tunnel) is None and gate.status == "exited"
        assert docker.named("cashpilot-bitping-p3").status == "exited"
        assert tunnel.id not in proxy_tunnel._failed_gates

    def test_a_refused_gate_cleanup_does_not_block_replacing_its_tunnel(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        tunnel.attrs["HostConfig"]["Dns"] = None
        tunnel.stop()
        gate = _gate(docker, tunnel)
        proxy_tunnel._failed_gates[tunnel.id] = gate.id

        with (
            patch.object(gate, "reload", side_effect=APIError("gate inspect refused")),
            patch.object(proxy_tunnel, "_replace_restarting") as replace,
        ):
            proxy_tunnel._replace_restarting_tunnels()

        assert proxy_tunnel._failed_gates[tunnel.id] == gate.id
        assert replace.call_args.args == (docker, tunnel)

    def test_a_copy_with_net_raw_gets_a_tunnel_of_its_own_behind_a_gate(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        earner = docker.named("cashpilot-bitping-p3")
        assert earner.attrs["HostConfig"]["NetworkMode"] == f"container:{tunnel.id}"
        assert earner.kw["cap_add"] == ["NET_RAW"]
        tag = tunnel.labels[proxy_tunnel.LABEL_GATE]
        name = proxy_tunnel.gate_name(tag)
        # The tunnel the copy joins: on the gate's network only, no tunnel device, no proxy of its own.
        assert tunnel.kw["network"] == name and tunnel.kw["devices"] == []
        # Its own resolver, so no engine forwards its lookups through the host (CVE-2024-29018).
        assert tunnel.kw["dns"] == [proxy_tunnel.INNER_DNS] == ["1.1.1.1"]
        assert tunnel.files["role"] == "inner"
        # Its network: internal macvlan with no parent, so the host and the LAN are not on it.
        net = docker.networks.get(name)
        assert net.kw["driver"] == "macvlan" and net.kw["internal"] is True
        assert "parent" not in (net.kw.get("options") or {})
        assert net.attrs["Labels"][proxy_tunnel.LABEL_GATE_OF] == tag
        assert net.attrs["Labels"]["cashpilot.deployed-by"] == "worker"
        # The gate: a cp-tunnel with the proxy's settings, forwarding, and its address handed to the tunnel.
        gate = _gate(docker, tunnel)
        assert gate.status == "running" and gate.labels[proxy_tunnel.LABEL_GATE_OF] == tag
        assert gate.kw["sysctls"]["net.ipv4.ip_forward"] == "1"
        assert gate.files["gate"] == "1" and gate.files["proxy_auth"] == tunnel.files["proxy_auth"]
        assert "role" not in gate.files
        # The gate is a plain tunnel: it keeps the resolvers of the network it is on.
        assert gate.kw["dns"] == orchestrator.container_dns(gate.kw["network"])
        assert (name, gate.name) in docker.networks.connected
        assert tunnel.files["gate_ip"] == gate.attrs["NetworkSettings"]["Networks"][name]["IPAddress"]
        # The gate is up and ready, and its address written, before the tunnel starts: it reads gate_ip at start.
        steps = docker.steps
        inner_start = steps.index(("start", tunnel.id))
        assert steps.index(("ready", gate.id)) < steps.index(("file gate_ip", tunnel.id)) < inner_start

    def test_a_plain_copy_never_shares_the_isolated_tunnel_and_the_reverse(self, docker):
        _deploy("earnfm")
        _deploy_isolated()
        shared = docker.named("cashpilot-tunnel-p3")
        own = docker.named(OWN_TUNNEL)
        assert not proxy_tunnel.is_isolated(shared) and proxy_tunnel.is_isolated(own)
        assert _member_ids(docker, shared) == ["cashpilot-earnfm-p3"]
        assert _member_ids(docker, own) == ["cashpilot-bitping-p3"]
        # A second isolated copy gets its own, never this one.
        _deploy_isolated("mysterium", cap_add=("NET_ADMIN",), devices=("/dev/net/tun",))
        other = docker.named("cashpilot-tunnel-p3-mysterium.own")
        assert other.id != own.id and _gate(docker, other).id != _gate(docker, own).id
        assert docker.named("cashpilot-mysterium-p3").attrs["HostConfig"]["Devices"][0]["PathOnHost"] == (
            "/dev/net/tun"
        )

    def test_the_heartbeat_reports_the_copy_isolated_and_never_the_gate(self, docker):
        _deploy_isolated()
        entries = _heartbeat()
        assert [(e["slug"], e["isolated"], e["tripped"]) for e in entries] == [("bitping", True, False)]
        assert entries[0]["exit_ip"] == EXIT["ip"]

    def test_a_tripped_tunnel_holds_its_copy_stopped_until_the_owner_starts_it(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        earner = docker.named("cashpilot-bitping-p3")
        _tripped(tunnel)
        entries = _heartbeat()
        assert earner.status == "exited" and earner.name in proxy_tunnel.held()
        (entry,) = entries
        assert entry["tripped"] is True and entry["exit_ip"] is None
        # The next beats start nothing again.
        _heartbeat()
        assert earner.status == "exited" and tunnel.status == "exited"
        # The owner's start brings both back, with a new gate.
        old_gate = _gate(docker, tunnel).id
        proxy_tunnel.start("bitping", 3, _socks(), None)
        assert earner.status == "running" and tunnel.status == "running"
        assert earner.name not in proxy_tunnel.held()
        assert _gate(docker, tunnel).id != old_gate

    def test_the_beat_that_holds_a_tripped_copy_reports_it_stopped(self, docker, monkeypatch):
        """docker-py keeps a model's status until a reload, and stop() does not reload: the beat said "running"."""
        _deploy_isolated()
        _tripped(docker.named(OWN_TUNNEL))
        real_list = FakeDocker.list

        def detached_list(self, all=False, filters=None):
            return [copy.copy(c) for c in real_list(self, all=all, filters=filters)]

        def daemon_stop(self, timeout=None):
            real = self._d.by_id[self.id]
            if real.status == "running":
                real.status = "exited"

        monkeypatch.setattr(FakeDocker, "list", detached_list)
        monkeypatch.setattr(FakeContainer, "stop", daemon_stop)
        (entry,) = _heartbeat()
        assert entry["tripped"] is True and entry["status"] == "exited"
        assert docker.named("cashpilot-bitping-p3").status == "exited"

    def test_a_tripped_gate_holds_the_copy_too(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        earner = docker.named("cashpilot-bitping-p3")
        _tripped(_gate(docker, tunnel))
        (entry,) = _heartbeat()
        assert entry["tripped"] is True
        assert earner.status == "exited" and tunnel.status == "exited"
        assert earner.name in proxy_tunnel.held()

    def test_a_plain_stop_of_a_shared_tunnel_is_not_a_trip(self, docker):
        """The control: only exit status 86 is cp-watch's."""
        _deploy("earnfm")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.status = "exited"
        tunnel.attrs["State"]["ExitCode"] = 1
        (entry,) = _heartbeat()
        assert entry["tripped"] is False
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()

    def test_a_tripped_shared_tunnel_holds_its_copies(self, docker):
        _deploy("earnfm")
        _deploy("honeygain")
        _tripped(docker.named("cashpilot-tunnel-p3"))
        entries = _heartbeat()
        assert all(e["tripped"] for e in entries) and len(entries) == 2
        assert {"cashpilot-earnfm-p3", "cashpilot-honeygain-p3"} <= proxy_tunnel.held()

    def test_a_gate_that_went_down_stops_its_tunnel_and_the_heartbeat_brings_both_back(self, docker, monkeypatch):
        """With the listing detached, as docker-py's: stop() does not reload, so the beat read "running" after it."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        real_list = FakeDocker.list

        def detached_list(self, all=False, filters=None):
            return [copy.copy(c) for c in real_list(self, all=all, filters=filters)]

        def daemon_stop(self, timeout=None):
            real = self._d.by_id[self.id]
            if real.status == "running":
                real.status = "exited"
                self._d.events.append(("stop", real.name))

        real_start = FakeContainer.start

        def daemon_start(self):
            real_start(self._d.by_id[self.id])

        monkeypatch.setattr(FakeDocker, "list", detached_list)
        monkeypatch.setattr(FakeContainer, "stop", daemon_stop)
        monkeypatch.setattr(FakeContainer, "start", daemon_start)
        gate = _gate(docker, tunnel)
        gate.status = "exited"
        gate.attrs["State"]["ExitCode"] = 137
        # Its /run/ready is still there, but there is no way out: no exit is reported.
        assert proxy_tunnel._read_exit(tunnel) is None
        (entry,) = _heartbeat()
        assert entry["tripped"] is False
        # Stopped (it had no way out), then started again on a new gate, in the same beat.
        assert ("stop", tunnel.name) in docker.events
        assert "cashpilot-bitping-p3" not in proxy_tunnel.held()
        new_gate = _gate(docker, tunnel)
        assert new_gate.id != gate.id and new_gate.status == "running" and tunnel.status == "running"
        assert gate.id not in docker.by_id
        name = proxy_tunnel.gate_name(tunnel.labels[proxy_tunnel.LABEL_GATE])
        assert tunnel.files["gate_ip"] == new_gate.attrs["NetworkSettings"]["Networks"][name]["IPAddress"]

    def test_removing_the_copy_removes_its_tunnel_gate_and_network(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        name = proxy_tunnel.gate_name(tunnel.labels[proxy_tunnel.LABEL_GATE])
        proxy_tunnel.remove("bitping", 3)
        assert tunnel.id not in docker.by_id and gate.id not in docker.by_id
        assert name not in docker.networks.by_name
        assert (gate.name, True) in docker.removals

    def test_the_heartbeat_sweeps_a_gate_whose_tunnel_is_gone_once_it_is_old(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        name = proxy_tunnel.gate_name(tunnel.labels[proxy_tunnel.LABEL_GATE])
        del docker.by_id[tunnel.id]  # a worker that died between the two removals
        gate.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")
        _heartbeat()
        assert gate.id in docker.by_id, "a young gate may belong to a deploy still running"
        gate.attrs["Created"] = (datetime.now(UTC) - timedelta(days=1)).isoformat().replace("+00:00", "Z")
        _heartbeat()
        assert gate.id not in docker.by_id and name not in docker.networks.by_name

    def test_the_heartbeat_sweeps_a_gate_network_left_with_no_tunnel_or_gate(self, docker):
        """A worker that died after creating the network and before the tunnel leaves only the network."""
        net = proxy_tunnel._gate_network(docker, "a" * 12)
        _heartbeat()
        assert net.name in docker.networks.by_name, "a young network may belong to a deploy still running"
        net.attrs["Created"] = (datetime.now(UTC) - timedelta(days=1)).isoformat().replace("+00:00", "Z")
        _deploy_isolated()  # a live isolated copy: its own network stays
        live = proxy_tunnel.gate_name(docker.named(OWN_TUNNEL).labels[proxy_tunnel.LABEL_GATE])
        docker.networks.by_name[live].attrs["Created"] = net.attrs["Created"]
        _heartbeat()
        assert net.name not in docker.networks.by_name
        assert live in docker.networks.by_name

    def test_a_gate_that_fails_a_settings_change_puts_the_old_settings_back(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        earner = docker.named("cashpilot-bitping-p3")
        old_auth = tunnel.files["proxy_auth"]
        real = proxy_tunnel._gate_up
        calls = []

        def gate_up(client, t, **options):
            if proxy_tunnel.is_isolated(t):  # not the trial tunnel the new settings are proved on
                calls.append(t.files.get("proxy_auth"))
                if len(calls) == 1:
                    raise proxy_tunnel.ProxyTunnelError("The gate could not start: no exit")
            return real(client, t, **options)

        with (
            patch.object(proxy_tunnel, "_gate_up", gate_up),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="The gate could not start"),
        ):
            _deploy_isolated(proxy=_socks(password="changed"))
        # The new settings failed in the gate; the old ones went back, with a gate, and the copy runs again.
        assert calls[0] != old_auth and calls[1] == old_auth
        assert tunnel.files["proxy_auth"] == old_auth
        assert tunnel.status == "running" and _gate(docker, tunnel).status == "running"
        assert earner.status == "running"

    def test_owner_rollback_keeps_the_new_gate_that_tripped(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        old_auth = tunnel.files["proxy_auth"]
        wait_ready = proxy_tunnel._wait_ready
        failed_gate = None

        def trip_new_gate(container):
            nonlocal failed_gate
            if proxy_tunnel.LABEL_GATE_OF in container.labels and tunnel.files["proxy_auth"] != old_auth:
                failed_gate = container
                _tripped(container)
                raise proxy_tunnel.ProxyTunnelError("new gate tripped")
            return wait_ready(container)

        with (
            patch.object(proxy_tunnel, "_wait_ready", trip_new_gate),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="^new gate tripped$"),
        ):
            proxy_tunnel.start("bitping", 3, _socks(password=NEW_PASSWORD))

        assert tunnel.files["proxy_auth"] == old_auth
        assert tunnel.status == "exited"
        assert failed_gate is not None and _gate(docker, tunnel) is failed_gate
        assert proxy_tunnel.tripped(docker, tunnel)

        proxy_tunnel.start("bitping", 3, _socks(password=NEW_PASSWORD))

        assert tunnel.status == "running"
        assert _gate(docker, tunnel).status == "running"
        assert not proxy_tunnel.tripped(docker, tunnel)

    @pytest.mark.parametrize("gate_trips", [True, False])
    def test_owner_inner_start_retry_preserves_a_new_gate_trip(self, docker, gate_trips):
        _deploy_isolated()
        proxy_tunnel.stop("bitping", 3)
        tunnel = docker.named(OWN_TUNNEL)
        start = tunnel.start
        first_gate = None

        def refuse_first_start(*args, **kwargs):
            nonlocal first_gate
            if first_gate is None:
                first_gate = _gate(docker, tunnel)
                if gate_trips:
                    _tripped(first_gate)
                raise APIError("inner start rejected once")
            return start(*args, **kwargs)

        with patch.object(tunnel, "start", refuse_first_start):
            if gate_trips:
                with pytest.raises(proxy_tunnel.ProxyTunnelError, match="tripped its watchdog"):
                    proxy_tunnel.start("bitping", 3, _socks())
                assert tunnel.status == "exited"
                assert _gate(docker, tunnel) is first_gate and proxy_tunnel.tripped(docker, tunnel)
            else:
                proxy_tunnel.start("bitping", 3, _socks())
                assert tunnel.status == "running" and _gate(docker, tunnel).status == "running"

    @pytest.mark.parametrize("failure", ["inspect", "trip"])
    def test_cap_rollback_preserves_original_error_or_a_late_gate_trip(self, docker, failure):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        old_auth = tunnel.files["proxy_auth"]
        ready = proxy_tunnel._ready_with_gate
        reload = tunnel.reload
        stop = tunnel.stop
        failed_gate = None
        inspect_refused = False

        def fail_new_settings(client, container):
            nonlocal failed_gate
            if container is tunnel and tunnel.files["proxy_auth"] != old_auth:
                failed_gate = _gate(docker, tunnel)
                raise proxy_tunnel.ProxyTunnelError("new settings did not become ready")
            return ready(client, container)

        def reload_after_failure():
            nonlocal inspect_refused
            if failure == "inspect" and failed_gate is not None and not inspect_refused:
                inspect_refused = True
                raise APIError("inspection refused once")
            return reload()

        def stop_after_failure(*args, **kwargs):
            stop(*args, **kwargs)
            if failure == "trip" and failed_gate is not None:
                _tripped(failed_gate)

        refusal = proxy_tunnel.TunnelTripped if failure == "trip" else proxy_tunnel.ProxyTunnelError
        with (
            patch.object(proxy_tunnel, "_ready_with_gate", fail_new_settings),
            patch.object(tunnel, "reload", reload_after_failure),
            patch.object(tunnel, "stop", stop_after_failure),
            pytest.raises(refusal) as caught,
        ):
            proxy_tunnel.start("bitping", 3, _socks(password=NEW_PASSWORD), unless_tripped=True)

        assert tunnel.files["proxy_auth"] == old_auth
        if failure == "inspect":
            assert str(caught.value) == "new settings did not become ready"
        else:
            assert _gate(docker, tunnel) is failed_gate and proxy_tunnel.tripped(docker, tunnel)
            assert proxy_tunnel.earner_name("bitping", 3) in proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize(
        ("cap", "outcome"), [(True, "trip"), (False, "trip"), (True, "clean"), (False, "clean"), (True, "unreadable")]
    )
    @pytest.mark.parametrize("error_type", [APIError, requests.exceptions.ReadTimeout])
    def test_inner_start_that_ran_after_timeout_is_not_retried(self, docker, cap, outcome, error_type):
        _deploy_isolated()
        proxy_tunnel.stop("bitping", 3)
        tunnel = docker.named(OWN_TUNNEL)
        name = proxy_tunnel.earner_name("bitping", 3)
        start = tunnel.start
        reload = tunnel.reload
        first = tunnel.starts + 1
        refuse_inspect = False

        def start_with_late_reply():
            start()
            if tunnel.starts == first:
                raise error_type("Docker start reply timed out")

        def before_retry(seconds):
            nonlocal refuse_inspect
            if seconds == 2:
                if outcome == "trip":
                    assert _gate(docker, tunnel).status == "running"
                    _tripped(tunnel)
                refuse_inspect = outcome == "unreadable"

        def inspect():
            nonlocal refuse_inspect
            if refuse_inspect:
                refuse_inspect = False
                raise APIError("Docker inspect reply timed out")
            reload()

        with (
            patch.object(tunnel, "start", start_with_late_reply),
            patch.object(tunnel, "reload", inspect),
            patch.object(proxy_tunnel.time, "sleep", before_retry),
        ):
            if outcome != "clean":
                with pytest.raises(proxy_tunnel.TunnelTripped):
                    proxy_tunnel.start("bitping", 3, _socks(), unless_tripped=cap)
            else:
                proxy_tunnel.start("bitping", 3, _socks(), unless_tripped=cap)

        assert tunnel.starts == first
        assert (name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()) == (outcome != "clean")
        assert docker.named(name).status == ("running" if outcome == "clean" else "exited")

    def test_inner_start_retries_after_a_clean_exit(self, docker):
        _deploy_isolated()
        proxy_tunnel.stop("bitping", 3)
        tunnel = docker.named(OWN_TUNNEL)
        start = tunnel.start
        first = tunnel.starts + 1

        def start_with_clean_exit():
            start()
            if tunnel.starts == first:
                tunnel.stop()
                tunnel.attrs["State"]["ExitCode"] = 1
                raise APIError("Docker start reply timed out")

        with patch.object(tunnel, "start", start_with_clean_exit):
            proxy_tunnel.start("bitping", 3, _socks())

        assert tunnel.starts == first + 1
        assert docker.named("cashpilot-bitping-p3").status == "running"

    def test_lost_start_reply_keeps_the_gate_when_start_lands_after_the_first_inspect(self, docker):
        _deploy_isolated()
        proxy_tunnel.stop("bitping", 3)
        tunnel = docker.named(OWN_TUNNEL)
        start, reload = tunnel.start, tunnel.reload
        gate = None
        reads_after_timeout = 0

        def start_without_reply():
            nonlocal gate
            assert gate is None, "a delayed Docker start must not be retried"
            gate = _gate(docker, tunnel)
            raise requests.exceptions.ReadTimeout("start reply lost")

        def inspect():
            nonlocal reads_after_timeout
            if gate is not None:
                reads_after_timeout += 1
                if reads_after_timeout == 2:
                    start()
            reload()

        with patch.object(tunnel, "start", start_without_reply), patch.object(tunnel, "reload", inspect):
            proxy_tunnel.start("bitping", 3, _socks())

        assert gate is not None and _gate(docker, tunnel) is gate
        assert tunnel.status == "running" and docker.named("cashpilot-bitping-p3").status == "running"

    def test_lost_start_reply_with_a_killed_inner_holds_the_caps_copy(self, docker):
        _deploy_isolated()
        proxy_tunnel.stop("bitping", 3)
        tunnel = docker.named(OWN_TUNNEL)
        start = tunnel.start
        before = tunnel.starts
        name = "cashpilot-bitping-p3"

        def killed_start():
            start()
            if tunnel.starts == before + 1:
                tunnel.stop()
                tunnel.attrs["State"]["ExitCode"] = 137
                raise requests.exceptions.ReadTimeout("start reply lost")

        with patch.object(tunnel, "start", killed_start), pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, _socks(), unless_tripped=True)

        assert tunnel.starts == before + 1
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert docker.named(name).status == "exited"

    def test_owner_start_with_unreadable_outcome_keeps_the_original_tunnel(self, docker):
        _deploy_isolated()
        proxy_tunnel.stop("bitping", 3)
        tunnel = docker.named(OWN_TUNNEL)
        start, reload = tunnel.start, tunnel.reload
        unreadable = False

        def timed_out_start():
            nonlocal unreadable
            start()
            unreadable = True
            raise APIError("Docker start reply timed out")

        def inspect():
            nonlocal unreadable
            if unreadable:
                unreadable = False
                raise requests.exceptions.ReadTimeout("inspect timed out")
            reload()

        with (
            patch.object(tunnel, "start", timed_out_start),
            patch.object(tunnel, "reload", inspect),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("bitping", 3, _socks())

        assert docker.named(OWN_TUNNEL) is tunnel
        assert tunnel.status == "exited"
        assert proxy_tunnel.earner_name("bitping", 3) in proxy_tunnel.tripped_copies()

    def test_cap_keeps_its_hold_when_members_cannot_be_listed_after_a_trip(self, docker):
        _deploy_isolated()
        proxy_tunnel.stop("bitping", 3)
        tunnel = docker.named(OWN_TUNNEL)
        name = proxy_tunnel.earner_name("bitping", 3)
        real_start, real_members = tunnel.start, proxy_tunnel._members
        attempted = False

        def start_then_trip():
            nonlocal attempted
            real_start()
            attempted = True
            _tripped(tunnel)
            raise requests.exceptions.ReadTimeout("start outcome lost")

        def members(client, current):
            if attempted and current is tunnel:
                raise APIError("could not list copies")
            return real_members(client, current)

        with (
            patch.object(tunnel, "start", start_then_trip),
            patch.object(proxy_tunnel, "_members", members),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("bitping", 3, _socks(), unless_tripped=True)

        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    def test_cap_retry_keeps_a_gate_killed_after_its_last_clean_read(self, docker):
        _deploy_isolated()
        proxy_tunnel.stop("bitping", 3)
        tunnel = docker.named(OWN_TUNNEL)
        previous = _gate(docker, tunnel)
        rejected = []
        start = tunnel.start

        def refuse_first_start():
            if rejected:
                return start()
            gate = _gate(docker, tunnel)
            assert gate is not previous and gate.status == "running"
            rejected.append(gate)
            stop = gate.stop

            def killed_during_stop(timeout=None):
                stop(timeout=timeout)
                gate.attrs["State"]["ExitCode"] = 137

            gate.stop = killed_during_stop
            raise APIError("Docker refused the start")

        with patch.object(tunnel, "start", refuse_first_start), pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, _socks(), unless_tripped=True)

        name = proxy_tunnel.earner_name("bitping", 3)
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert _gate(docker, tunnel) is rejected[0]

    def test_cap_retry_holds_when_the_new_gate_cannot_be_read(self, docker):
        _deploy_isolated()
        proxy_tunnel.stop("bitping", 3)
        tunnel = docker.named(OWN_TUNNEL)
        name = proxy_tunnel.earner_name("bitping", 3)
        real_read = proxy_tunnel._trip_seen
        reads = []

        def uncertain_after_refused_start(client, current, **kwargs):
            if reads and current is tunnel:
                return None
            return real_read(client, current, **kwargs)

        def refuse_first_start():
            if not reads:
                reads.append(True)
                raise APIError("Docker refused the start")
            FakeContainer.start(tunnel)

        with (
            patch.object(tunnel, "start", refuse_first_start),
            patch.object(proxy_tunnel, "_trip_seen", uncertain_after_refused_start),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("bitping", 3, _socks(), unless_tripped=True)

        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert docker.named(name).status == "exited"

    @pytest.mark.parametrize("hold_error", [False, True], ids=["hold-recorded", "hold-write-error"])
    def test_inner_trip_during_cap_readiness_stops_the_gate(self, docker, hold_error):
        _deploy_isolated()
        proxy_tunnel.stop("bitping", 3)
        tunnel = docker.named(OWN_TUNNEL)
        name = proxy_tunnel.earner_name("bitping", 3)
        ready = proxy_tunnel._ready_with_gate
        gate = None
        hold_copy = proxy_tunnel._hold_for_trip

        def hold_with_possible_error(copy):
            hold_copy(copy)
            if hold_error:
                raise proxy_tunnel.ProxyTunnelError("could not flush the hold directory")

        def trip_during_readiness(client, current):
            nonlocal gate
            if current is tunnel:
                gate = _gate(docker, current)
                assert gate.status == "running"
                _tripped(current)
                raise proxy_tunnel.ProxyTunnelError("inner did not become ready")
            return ready(client, current)

        with (
            patch.object(proxy_tunnel, "_ready_with_gate", trip_during_readiness),
            patch.object(proxy_tunnel, "_hold_for_trip", hold_with_possible_error),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("bitping", 3, _socks(), unless_tripped=True)

        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert gate is _gate(docker, tunnel) and gate.status == "exited"

    def test_a_failed_gate_that_cannot_be_removed_still_puts_the_old_settings_back(self, docker):
        """A removal error other than NotFound or APIError came out of _gate_up in place of its
        ProxyTunnelError, so the settings change was not rolled back."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        earner = docker.named("cashpilot-bitping-p3")
        old_auth = tunnel.files["proxy_auth"]
        real_wait, real_remove = proxy_tunnel._wait_ready, FakeContainer.remove
        failed = []

        def is_gate(container):
            return proxy_tunnel.LABEL_GATE_OF in (getattr(container, "labels", None) or {})

        def wait_ready(container):
            if is_gate(container) and tunnel.files.get("proxy_auth") != old_auth and not failed:
                failed.append("wait")
                raise proxy_tunnel.ProxyTunnelError("The gate could not start: no exit")
            return real_wait(container)

        def remove(self, force=False, v=False):
            if is_gate(self) and failed == ["wait"]:
                failed.append("remove")
                raise requests.exceptions.ReadTimeout("socket proxy timed out")
            return real_remove(self, force=force, v=v)

        with (
            patch.object(proxy_tunnel, "_wait_ready", wait_ready),
            patch.object(FakeContainer, "remove", remove),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="The gate could not start"),
        ):
            _deploy_isolated(proxy=_socks(password="changed"))
        assert failed == ["wait", "remove"]
        assert tunnel.files["proxy_auth"] == old_auth
        assert tunnel.status == "running" and _gate(docker, tunnel).status == "running"
        assert earner.status == "running"

    def test_a_running_tunnel_whose_gate_is_down_is_not_reused_as_ready(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        gate.status = "exited"
        gate.attrs["State"]["ExitCode"] = 137
        # The same settings again: its /run/ready is still there, but it has no way out.
        _deploy_isolated()
        new_gate = _gate(docker, tunnel)
        assert new_gate.id != gate.id and new_gate.status == "running"
        assert ("stop", tunnel.name) in docker.events

    def test_first_isolated_deploy_fails_when_gate_exits_during_start_or_await_start(self, docker):
        from requests.exceptions import ReadTimeout

        from app import orchestrator

        real_create = docker.containers.create
        real_await = orchestrator._await_start

        def create_with_lost_start(*args, **kwargs):
            container = real_create(*args, **kwargs)
            if container.name == "cashpilot-bitping-p3":
                orig_start = container.start

                def lost_start():
                    orig_start()
                    raise ReadTimeout("start answer lost")

                container.start = lost_start
            return container

        def await_where_gate_dies(client, name, container, began, exc):
            tunnel = docker.named(OWN_TUNNEL)
            gate = _gate(docker, tunnel)
            gate.status = "exited"
            gate.attrs["State"]["ExitCode"] = 137
            return real_await(client, name, container, began, exc)

        with (
            patch.object(docker.containers, "create", side_effect=create_with_lost_start),
            patch.object(orchestrator, "_await_start", side_effect=await_where_gate_dies),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            _deploy_isolated()

        assert docker.named("cashpilot-bitping-p3") is None
        assert docker.named(OWN_TUNNEL) is None
        assert not docker.networks.list(filters={"label": [proxy_tunnel.LABEL_GATE_OF]})
        assert not any(c.labels.get(proxy_tunnel.LABEL_GATE_OF) for c in docker.by_id.values())
        assert "cashpilot-bitping-p3" not in proxy_tunnel._read_names(proxy_tunnel.NEW_MARKER)
        assert "cashpilot-bitping-p3" not in proxy_tunnel._recorded_containers()

    @pytest.mark.parametrize("status", ["created", "running"])
    def test_isolated_deploy_survives_one_gate_inspect_timeout(self, docker, status):
        real_gate_of = proxy_tunnel._gate_of
        timed_out = False

        def slow_gate(client, tunnel):
            nonlocal timed_out
            earner = docker.named("cashpilot-bitping-p3")
            if not timed_out and earner is not None and earner.status == status:
                timed_out = True
                raise requests.exceptions.ReadTimeout("gate inspect timed out")
            return real_gate_of(client, tunnel)

        with patch.object(proxy_tunnel, "_gate_of", side_effect=slow_gate):
            _deploy_isolated()

        assert timed_out
        earner = docker.named("cashpilot-bitping-p3")
        assert earner.status == "running"
        assert proxy_tunnel._recorded_containers()[earner.name] == str(earner.id)

    def test_isolated_deploy_refuses_a_gate_that_cannot_be_read_after_the_retry(self, docker):
        real_gate_of = proxy_tunnel._gate_of
        attempts = 0

        def unreadable_gate(client, tunnel):
            nonlocal attempts
            earner = docker.named("cashpilot-bitping-p3")
            if earner is not None and earner.status == "running":
                attempts += 1
                raise requests.exceptions.ReadTimeout("gate inspect timed out")
            return real_gate_of(client, tunnel)

        with (
            patch.object(proxy_tunnel, "_gate_of", side_effect=unreadable_gate),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            _deploy_isolated()

        assert attempts == 2
        assert docker.named("cashpilot-bitping-p3") is None
        assert "cashpilot-bitping-p3" not in proxy_tunnel._recorded_containers()

    @pytest.mark.parametrize("status", ["created", "running"])
    def test_gate_inspect_does_not_accept_a_different_tunnel_run(self, docker, status):
        real_gate_of = proxy_tunnel._gate_of
        restarted = False

        def gate_during_tunnel_restart(client, tunnel):
            nonlocal restarted
            earner = docker.named("cashpilot-bitping-p3")
            if not restarted and earner is not None and earner.status == status:
                restarted = True
                tunnel.attrs["State"]["StartedAt"] = "2026-12-02T10:00:00Z"
            return real_gate_of(client, tunnel)

        with (
            patch.object(proxy_tunnel, "_gate_of", side_effect=gate_during_tunnel_restart),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            _deploy_isolated()

        assert restarted
        assert docker.named("cashpilot-bitping-p3") is None
        assert "cashpilot-bitping-p3" not in proxy_tunnel._recorded_containers()

    def test_a_tunnel_that_restarted_during_earner_start_skips_the_late_gate_read(self, docker):
        real_create = docker.create
        real_gate_of = proxy_tunnel._gate_of
        late_gate_reads = 0

        def create_with_restart(**kwargs):
            container = real_create(**kwargs)
            if container.name == "cashpilot-bitping-p3":
                start = container.start

                def start_in_changed_run():
                    start()
                    docker.named(OWN_TUNNEL).attrs["State"]["StartedAt"] = "2026-12-02T10:00:00Z"

                container.start = start_in_changed_run
            return container

        def read_gate(client, tunnel):
            nonlocal late_gate_reads
            earner = docker.named("cashpilot-bitping-p3")
            if earner is not None and earner.status == "running":
                late_gate_reads += 1
            return real_gate_of(client, tunnel)

        with (
            patch.object(docker, "create", side_effect=create_with_restart),
            patch.object(proxy_tunnel, "_gate_of", side_effect=read_gate),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            _deploy_isolated()

        assert late_gate_reads == 0
        assert ("stop", "cashpilot-bitping-p3") in docker.events

    def test_a_failed_gate_lookup_reads_as_no_exit_for_that_tunnel_only(self, docker):
        _deploy("earnfm")
        _deploy_isolated()
        real = proxy_tunnel._gate_running

        def flaky(client, tunnel):
            raise APIError("timeout reading the gate")

        with patch.object(proxy_tunnel, "_gate_running", flaky):
            assert proxy_tunnel._read_exit(docker.named(OWN_TUNNEL)) is None
            assert proxy_tunnel._read_exit(docker.named("cashpilot-tunnel-p3")) == EXIT
        assert real(docker, docker.named(OWN_TUNNEL)) is True

    def test_a_trip_its_owner_already_restarted_is_not_held(self, docker):
        """The heartbeat read the trip; the owner's Start finished before the beat took the lock."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        earner = docker.named("cashpilot-bitping-p3")
        stale = copy.copy(tunnel)
        stale.attrs = copy.deepcopy(tunnel.attrs)
        stale.status = "exited"
        stale.attrs["State"]["ExitCode"] = proxy_tunnel.TRIP_EXIT
        stale.reload = lambda: (setattr(stale, "status", tunnel.status), setattr(stale, "attrs", tunnel.attrs))
        assert proxy_tunnel._hold_tripped(stale, earner, "3") is False
        assert earner.status == "running" and earner.name not in proxy_tunnel.held()
        assert tunnel.status == "running"

    def test_stopping_an_isolated_copy_stops_its_gate_and_keeps_its_network(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        name = proxy_tunnel.gate_name(tunnel.labels[proxy_tunnel.LABEL_GATE])
        proxy_tunnel.stop("bitping", 3)
        assert tunnel.status == "exited" and gate.status == "exited"
        assert name in docker.networks.by_name
        proxy_tunnel.start("bitping", 3, _socks(), None)
        assert tunnel.status == "running" and _gate(docker, tunnel).status == "running"

    def _made_by_3_2_1(self, docker):
        """An isolated tunnel v3.2.1 made: no resolver of its own, so Docker's answered its copy's lookups."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        tunnel.attrs["HostConfig"]["Dns"] = None
        assert tunnel.attrs["Config"]["Image"] == IMAGE  # only its resolvers tell it apart
        return tunnel

    def test_a_start_replaces_an_isolated_tunnel_with_no_resolver_of_its_own(self, docker):
        old = self._made_by_3_2_1(docker)
        proxy_tunnel.stop("bitping", 3)
        with patch.object(proxy_tunnel, "_in_place", side_effect=AssertionError("reused in place")):
            proxy_tunnel.start("bitping", 3, _socks(), None)
        new = docker.named(OWN_TUNNEL)
        assert new.id != old.id and new.kw["dns"] == [proxy_tunnel.INNER_DNS]
        assert docker.named("cashpilot-bitping-p3").status == "running"
        assert docker.named("cashpilot-bitping-p3").attrs["HostConfig"]["NetworkMode"] == f"container:{new.id}"
        assert _gate(docker, new).status == "running"

    def test_the_heartbeat_replaces_a_running_isolated_tunnel_with_no_resolver_of_its_own(self, docker):
        old = self._made_by_3_2_1(docker)
        _heartbeat()
        new = docker.named(OWN_TUNNEL)
        assert new.id != old.id and new.kw["dns"] == [proxy_tunnel.INNER_DNS]
        assert docker.named("cashpilot-bitping-p3").attrs["HostConfig"]["NetworkMode"] == f"container:{new.id}"
        assert docker.named("cashpilot-bitping-p3").status == "running"
        _heartbeat()  # done once: the next beat leaves it as it is
        assert docker.named(OWN_TUNNEL).id == new.id

    def test_replacement_retries_give_the_oldest_waiting_tunnel_a_turn(self, docker):
        for pid in range(4, 9):
            _deploy("honeygain", proxy_id=pid)
            _made_by_an_older_worker(docker.named(f"cashpilot-tunnel-p{pid}"))
        failing = {docker.named(f"cashpilot-tunnel-p{pid}").id for pid in range(4, 9)}
        old = self._made_by_3_2_1(docker)
        old.attrs["Created"] = "2020-01-01T00:00:00Z"
        old.stop()
        docker.named("cashpilot-bitping-p3").stop()
        attempts = []
        now = 0
        real_replace = proxy_tunnel._replace_restarting

        def replace(client, tunnel, **kw):
            attempts.append((tunnel.id, now))
            if tunnel.id != old.id:
                raise proxy_tunnel.ProxyTunnelError("The image could not be pulled")
            return real_replace(client, tunnel, **kw)

        with (
            patch.object(proxy_tunnel, "_replace_restarting", side_effect=replace),
            patch.object(proxy_tunnel, "time", MagicMock(wraps=time, monotonic=lambda: now)),
        ):
            for _ in range(36):
                _heartbeat()
                now += 60
        assert attempts[0][0] == old.id
        assert docker.named(OWN_TUNNEL).id != old.id
        assert docker.named("cashpilot-bitping-p3").status == "running"
        assert {tid for tid, _ in attempts} - {old.id} == failing
        for tid in failing:
            tried = [at for item, at in attempts if item == tid]
            assert len(tried) >= 2, "each failing tunnel is retried"
            assert all(b - a >= proxy_tunnel.STAGED_STALE_SECONDS for a, b in itertools.pairwise(tried))

    @pytest.mark.parametrize("path", ["replace", "finish staged", "start"])
    def test_a_stuck_move_only_blocks_the_tunnels_it_touches(self, docker, path):
        _deploy("honeygain")
        half = docker.named(NAME)
        half.rename(NAME + proxy_tunnel.MOVING_SUFFIX)  # No move record, so recovery keeps it.
        old = self._made_by_3_2_1(docker)
        if path == "replace":
            _heartbeat()
        else:
            self._leave_staged(docker, old, legacy=False)
            if path == "start":
                proxy_tunnel.start("bitping", 3, _socks(), None)
            else:
                _heartbeat()
        assert docker.named(OWN_TUNNEL).id != old.id
        assert docker.named("cashpilot-bitping-p3").status == "running"
        assert half.id in docker.by_id

    @pytest.mark.parametrize("failure", ["clone start", "clone not ready", "tunnel rename"])
    def test_a_late_replacement_failure_keeps_the_old_copy(self, docker, failure):
        old = self._made_by_3_2_1(docker)
        earner = docker.named("cashpilot-bitping-p3")
        starts = earner.starts
        real_start, real_rename = FakeContainer.start, FakeContainer.rename

        def start(self):
            if failure == "clone start" and self.name == "cashpilot-bitping-p3" and self is not earner:
                raise APIError("copy start refused")
            return real_start(self)

        def rename(self, name):
            if failure == "tunnel rename" and self.name == OWN_TUNNEL + "-next" and name == OWN_TUNNEL:
                raise APIError("tunnel rename refused")
            real_rename(self, name)
            if failure == "clone not ready" and name == "cashpilot-bitping-p3" and self is not earner:
                _gate(docker, docker.get(proxy_tunnel._tunnel_id_of(self))).stop()

        with patch.object(FakeContainer, "start", start), patch.object(FakeContainer, "rename", rename):
            row = next(e for e in _heartbeat() if e["slug"] == "bitping")
        assert docker.named(OWN_TUNNEL) is old
        assert docker.named("cashpilot-bitping-p3") is earner and earner.starts == starts
        assert earner.status == ("running" if failure == "tunnel rename" else "exited")
        if failure == "clone start":
            assert row.get("recovery_skipped") == "copy start refused"
        proxy_tunnel._replace_failed.clear()
        _heartbeat()
        _heartbeat()
        assert docker.named(OWN_TUNNEL).id != old.id and docker.named("cashpilot-bitping-p3").status == "running"

    def test_a_replacement_failure_is_reported_during_its_retry_wait(self, docker):
        self._made_by_3_2_1(docker)
        with patch.object(proxy_tunnel, "_replace_restarting", side_effect=APIError("image pull refused")) as replace:
            for _ in range(2):
                row = next(e for e in _heartbeat() if e["slug"] == "bitping")
                assert row.get("recovery_skipped") == "image pull refused"
        assert replace.call_count == 1
        row = next(e for e in _heartbeat() if e["slug"] == "bitping")
        assert row.get("recovery_skipped") == "image pull refused"
        proxy_tunnel._replace_failed.clear()
        assert "recovery_skipped" not in next(e for e in _heartbeat() if e["slug"] == "bitping")

    def _leave_staged(self, docker, current, *, legacy):
        staged = docker.create(
            name=OWN_TUNNEL + "-next",
            image=IMAGE,
            labels={**current.labels, proxy_tunnel.LABEL_GATE: "b" * 12},
            dns=None if legacy else [proxy_tunnel.INNER_DNS],
        )
        staged.files = dict(current.files)
        _place_in_staged(docker.named("cashpilot-bitping-p3"), staged)
        return staged

    @pytest.mark.parametrize("path", ["start", "heartbeat"])
    def test_an_old_staged_isolated_tunnel_is_replaced_without_starting(self, docker, path):
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        staged = self._leave_staged(docker, current, legacy=True)
        earner = docker.named("cashpilot-bitping-p3")
        if path == "start":
            proxy_tunnel.start("bitping", 3, _socks(), None)
        else:
            _heartbeat()
            _heartbeat()
            _heartbeat()
        assert staged.starts == earner.starts == 0
        assert staged.id not in docker.by_id
        new = docker.named(OWN_TUNNEL)
        assert new.kw["dns"] == [proxy_tunnel.INNER_DNS]
        assert docker.named("cashpilot-bitping-p3").status == "running"

    @pytest.mark.parametrize("old_kind", ["no resolver", "restart policy"])
    def test_after_a_reboot_an_old_isolated_tunnel_waits_down_while_its_replacement_fails(self, docker, old_kind):
        """Never started as it is, nor its copy, beat after beat; the restart-policy case is the control."""
        old = self._made_by_3_2_1(docker)
        if old_kind == "restart policy":
            old.attrs["HostConfig"]["Dns"] = [proxy_tunnel.INNER_DNS]
            old.attrs["HostConfig"]["RestartPolicy"] = {"Name": "unless-stopped"}
        for c in docker.by_id.values():
            c.status = "exited"  # a reboot: Docker starts nothing
        starts = old.starts
        failing = proxy_tunnel.ProxyTunnelError("no image")
        with patch.object(proxy_tunnel, "_replace_restarting", side_effect=failing) as replace:
            for _ in range(3):
                proxy_tunnel._replace_failed.clear()  # a try on every beat, not one per five minutes
                _heartbeat()
        assert replace.call_count == 3
        assert docker.named(OWN_TUNNEL).id == old.id
        assert old.status == "exited" and old.starts == starts
        assert docker.named("cashpilot-bitping-p3").status == "exited"

    def test_a_copy_never_starts_in_an_old_isolated_tunnel_that_runs(self, docker):
        old = self._made_by_3_2_1(docker)
        earner = docker.named("cashpilot-bitping-p3")
        earner.status = "exited"
        assert proxy_tunnel._start_in_ready_run(earner, old, "bitping") is False
        assert earner.status == "exited"

    def test_a_start_with_no_settings_replaces_an_isolated_tunnel_with_no_resolver_of_its_own(self, docker):
        old = self._made_by_3_2_1(docker)
        proxy_tunnel.stop("bitping", 3)
        proxy_tunnel.start("bitping", 3, None, None)  # an older UI sends no settings
        new = docker.named(OWN_TUNNEL)
        assert new.id != old.id and new.kw["dns"] == [proxy_tunnel.INNER_DNS]
        assert docker.named("cashpilot-bitping-p3").attrs["HostConfig"]["NetworkMode"] == f"container:{new.id}"
        assert docker.named("cashpilot-bitping-p3").status == "running"

    def test_an_isolated_tunnel_with_its_own_resolver_is_reused(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        proxy_tunnel.stop("bitping", 3)
        proxy_tunnel.start("bitping", 3, _socks(), None)
        _heartbeat()
        assert docker.named(OWN_TUNNEL).id == tunnel.id

    def test_stopping_a_copy_whose_inner_already_exited_stops_its_gate(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        tunnel.status = "exited"  # the inner ended on its own; its gate still holds the proxy session
        proxy_tunnel.stop("bitping", 3)
        assert gate.status == "exited"

    def test_a_tunnel_stopped_for_a_failed_start_stops_its_gate(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        proxy_tunnel._set_held("cashpilot-bitping-p3", True, strict=True)
        proxy_tunnel._stop_if_unwanted(docker, tunnel)
        assert tunnel.status == "exited" and gate.status == "exited"

    def test_a_docker_error_making_the_gate_puts_the_old_settings_back(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        earner = docker.named("cashpilot-bitping-p3")
        old_auth = tunnel.files["proxy_auth"]
        real = docker.create
        refused = []

        def create(**kw):
            if kw["name"].startswith(proxy_tunnel.TUNNEL_PREFIX + "gate-") and not refused:
                refused.append(kw["name"])
                raise APIError("500 Server Error: no space left on device")
            return real(**kw)

        with (
            patch.object(docker, "create", create),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="The gate could not start"),
        ):
            _deploy_isolated(proxy=_socks(password="changed"))
        assert refused
        assert tunnel.files["proxy_auth"] == old_auth
        assert tunnel.status == "running" and _gate(docker, tunnel).status == "running"
        assert earner.status == "running"

    def test_a_docker_error_reading_the_new_settings_for_the_gate_puts_the_old_ones_back(self, docker):
        """The read of the settings just written fails as a gate that cannot start does, never as a broken tunnel."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        earner = docker.named("cashpilot-bitping-p3")
        old_auth = tunnel.files["proxy_auth"]
        real = tunnel.get_archive
        refused = []

        def get_archive(path):
            if tunnel.files.get("proxy_auth") != old_auth and not refused:
                refused.append(path)
                raise APIError("500 Server Error: archive read timed out")
            return real(path)

        with (
            patch.object(tunnel, "get_archive", get_archive),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="The gate could not start"),
        ):
            _deploy_isolated(proxy=_socks(password="changed"))
        assert refused
        assert tunnel.files["proxy_auth"] == old_auth
        assert tunnel.status == "running" and _gate(docker, tunnel).status == "running"
        assert earner.status == "running"

    def test_an_orphan_gate_that_cannot_be_removed_never_stops_the_heartbeat(self, docker):
        _deploy("earnfm")
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        del docker.by_id[tunnel.id]
        gate.attrs["Created"] = (datetime.now(UTC) - timedelta(days=1)).isoformat().replace("+00:00", "Z")

        def stuck(force=False, v=False):
            raise APIError("409 Conflict: removal of container is already in progress")

        gate.remove = stuck
        entries = _heartbeat()
        assert "earnfm" in [e["slug"] for e in entries]
        assert gate.id in docker.by_id

    def test_a_deploy_into_a_tripped_tunnel_holds_the_other_copies(self, docker):
        """The heartbeat has not read the trip yet; the owner redeploys one copy."""
        _deploy("earnfm")
        _deploy("honeygain")
        _tripped(docker.named("cashpilot-tunnel-p3"))
        _deploy("earnfm")
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        _heartbeat()
        assert docker.named("cashpilot-honeygain-p3").status != "running"

    def test_a_start_of_one_copy_in_a_tripped_tunnel_holds_the_others(self, docker):
        """The heartbeat has not read the trip yet; the owner starts one copy."""
        _deploy("earnfm")
        _deploy("honeygain")
        _tripped(docker.named("cashpilot-tunnel-p3"))
        proxy_tunnel.start("earnfm", 3, _socks(), None)
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        assert docker.named("cashpilot-honeygain-p3").status != "running"

    def test_a_start_without_settings_of_one_copy_in_a_tripped_tunnel_holds_the_others(self, docker):
        """A UI older than the worker sends no proxy: the tunnel is only started, never past the others' holds."""
        _deploy("earnfm")
        _deploy("honeygain")
        _tripped(docker.named("cashpilot-tunnel-p3"))
        proxy_tunnel.start("earnfm", 3, None, None)
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()
        assert docker.named("cashpilot-earnfm-p3").status == "running"
        assert docker.named("cashpilot-honeygain-p3").status != "running"

    def test_a_trip_while_new_settings_are_proven_holds_the_other_copies(self, docker):
        """The owner redeploys one copy on new settings; the watchdog trips during the proof, under the lock."""
        _deploy("earnfm")
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        real = proxy_tunnel._prove

        def prove(*args, **kwargs):
            _tripped(tunnel)
            return real(*args, **kwargs)

        with patch.object(proxy_tunnel, "_prove", prove):
            _deploy("earnfm", proxy=_socks(password="changed"))
        assert docker.named("cashpilot-tunnel-p3").id == tunnel.id, "changed in place"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").status != "running"
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()

    def test_a_trip_while_new_settings_come_up_holds_the_other_copies_through_the_rollback(self, docker):
        """The new settings were proven, then the watchdog trips while the tunnel waits for them: the old ones go back."""
        _deploy("earnfm")
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        real = proxy_tunnel._wait_ready
        waits = []

        def wait_ready(container, *args, **kwargs):
            if container.name != tunnel.name:  # the proof's own test tunnel
                return real(container, *args, **kwargs)
            waits.append(container.name)
            if len(waits) == 1:
                _tripped(tunnel)
                raise proxy_tunnel.ProxyTunnelError("the tunnel stopped while it came up")
            return real(container, *args, **kwargs)

        with patch.object(proxy_tunnel, "_wait_ready", wait_ready), pytest.raises(proxy_tunnel.ProxyTunnelError):
            _deploy("earnfm", proxy=_socks(password="changed"))
        assert len(waits) == 2, "the old settings went back and came up"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").status != "running"

    def test_a_trip_just_before_the_rollback_stops_the_tunnel_still_holds_the_other_copies(self, docker):
        """The watchdog trips after the wait failed, as the rollback stops the tunnel: its exit status is read after."""
        _deploy("earnfm")
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        real_wait, real_stop = proxy_tunnel._wait_ready, tunnel.stop
        failed = []

        def wait_ready(container, *args, **kwargs):
            if container.name == tunnel.name and not failed:
                failed.append(True)
                raise proxy_tunnel.ProxyTunnelError("the new settings did not come up")
            return real_wait(container, *args, **kwargs)

        def stop(*args, **kwargs):
            if failed and tunnel.status == "running":
                _tripped(tunnel)  # cp-watch trips as the stop begins
            return real_stop(*args, **kwargs)

        with (
            patch.object(proxy_tunnel, "_wait_ready", wait_ready),
            patch.object(tunnel, "stop", stop),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            _deploy("earnfm", proxy=_socks(password="changed"))
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").status != "running"

    def test_a_trip_after_the_deploy_looked_and_before_it_restarts_the_tunnel_holds_the_other_copies(self, docker):
        """The tunnel exits on a trip between the deploy's first look and its own reload: it is found exited."""
        _deploy("earnfm")
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        real = proxy_tunnel._hold_others_if_tripped
        looked = []

        def hold_others_if_tripped(client, current, chosen):
            real(client, current, chosen)
            if not looked:
                looked.append(True)
                _tripped(tunnel)  # cp-watch trips just after the first look

        with patch.object(proxy_tunnel, "_hold_others_if_tripped", hold_others_if_tripped):
            _deploy("earnfm")
        assert looked and docker.named("cashpilot-tunnel-p3").id == tunnel.id, "started in place"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").status != "running"
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()

    def test_a_trip_of_the_old_tunnel_while_its_replacement_is_proven_holds_the_other_copies(self, docker):
        """An older worker's tunnel is replaced; it trips while the new one comes up, under the proxy's lock."""
        _deploy("earnfm")
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        real = proxy_tunnel.start_sidecar

        def start_sidecar(*args, **kwargs):
            started = real(*args, **kwargs)
            _tripped(old)
            return started

        _made_by_an_older_worker(old)  # replaced, never started in place
        with patch.object(proxy_tunnel, "start_sidecar", start_sidecar):
            _deploy("earnfm")
        new = docker.named("cashpilot-tunnel-p3")
        assert _member_ids(docker, old) == ["cashpilot-honeygain-p3"]
        assert new.id != old.id, "replaced"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").status != "running"
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()

    def test_a_trip_of_the_old_tunnel_during_the_move_holds_the_copies_that_moved(self, docker):
        """The old tunnel trips once the first copy has moved, before the others: they are held before they move,
        and stay in the old tunnel, as any held copy does until its own Start."""
        _deploy("earnfm")
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        real = proxy_tunnel._clone_into

        def clone_into(*args, **kwargs):
            moved = real(*args, **kwargs)
            if old.status == "running":
                _tripped(old)
            return moved

        _made_by_an_older_worker(old)
        with patch.object(proxy_tunnel, "_clone_into", clone_into):
            _deploy("earnfm")
        new = docker.named("cashpilot-tunnel-p3")
        assert new.id != old.id, "replaced"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        held_copy = docker.named("cashpilot-honeygain-p3")
        assert held_copy.status != "running" and proxy_tunnel._tunnel_id_of(held_copy) == old.id
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()
        assert proxy_tunnel._tunnel_id_of(docker.named("cashpilot-earnfm-p3")) == new.id

    @pytest.mark.parametrize("trip", [True, False])
    def test_a_redeploy_past_its_deadline_after_the_old_tunnel_tripped_keeps_its_moved_copy_held(self, docker, trip):
        """The owner redeploys earnfm. Its old tunnel is replaced and trips while the copies move; the
        tunnel's preparation spends the deadline, so the redeploy stops before its new earner exists.
        The moved earnfm is no Start of the owner's: it is held and stopped until a Redeploy succeeds,
        or the copy runs on past the trip and nothing records it. Control (no trip): it runs, unheld."""
        _deploy("earnfm")
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        real_clone = proxy_tunnel._clone_into
        spent = []

        def clone_into(*args, **kwargs):
            moved = real_clone(*args, **kwargs)
            if trip and old.status == "running":
                _tripped(old)
            spent.append(True)  # the move took the rest of the deploy's time
            return moved

        def refuse_past(deadline, image):
            if spent:
                raise orchestrator._past_deadline(image)

        _made_by_an_older_worker(old)
        with (
            patch.object(proxy_tunnel, "_clone_into", clone_into),
            patch.object(orchestrator, "_refuse_past", refuse_past),
            pytest.raises(orchestrator.PastDeadline),
        ):
            _deploy("earnfm")
        new = docker.named("cashpilot-tunnel-p3")
        moved = docker.named("cashpilot-earnfm-p3")
        assert new.id != old.id and proxy_tunnel._tunnel_id_of(moved) == new.id, "replaced, and earnfm moved"
        if not trip:
            assert not proxy_tunnel.held()
            assert moved.status == "running"
            return
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held(), "the copy still in the tripped tunnel"
        assert "cashpilot-earnfm-p3" in proxy_tunnel.held()
        assert "cashpilot-earnfm-p3" in proxy_tunnel.tripped_copies()
        assert moved.status != "running"
        # The owner's next Redeploy that succeeds clears the hold.
        _deploy("earnfm")
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.tripped_copies()
        assert docker.named("cashpilot-earnfm-p3").status == "running"

    def test_a_redeploy_past_its_deadline_into_a_tunnel_that_tripped_before_keeps_its_copy_held(self, docker):
        """As above, with the tunnel tripped before the Redeploy looked and no heartbeat since: the tunnel
        starts again in place, and the Redeploy then misses its deadline. Its copy is no Start of the owner's."""
        _deploy("earnfm")
        _deploy("honeygain")
        _tripped(docker.named("cashpilot-tunnel-p3"))
        ensured = []
        real_ensure = proxy_tunnel._ensure_tunnel

        def ensure_tunnel(*args, **kwargs):
            ensured.append(True)  # the tunnel's start took the rest of the deploy's time
            return real_ensure(*args, **kwargs)

        def refuse_past(deadline, image):
            if ensured:
                raise orchestrator._past_deadline(image)

        with (
            patch.object(proxy_tunnel, "_ensure_tunnel", ensure_tunnel),
            patch.object(orchestrator, "_refuse_past", refuse_past),
            pytest.raises(orchestrator.PastDeadline),
        ):
            _deploy("earnfm")
        assert {"cashpilot-earnfm-p3", "cashpilot-honeygain-p3"} <= proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert docker.named("cashpilot-earnfm-p3").status != "running"
        _heartbeat()
        assert docker.named("cashpilot-earnfm-p3").status != "running"
        _deploy("earnfm")
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()
        assert docker.named("cashpilot-earnfm-p3").status == "running"

    def test_an_old_tunnel_that_cannot_be_read_after_the_move_holds_the_copies_that_moved(self, docker):
        """Only APIError counted as unread: a socket proxy restarted during the move let the copies run."""
        _deploy("earnfm")
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        real_clone, real_reload = proxy_tunnel._clone_into, old.reload
        moved = []

        def clone_into(client, member, tunnel, **kwargs):
            name = str(member.name)
            clone = real_clone(client, member, tunnel, **kwargs)
            if name == "cashpilot-honeygain-p3":
                moved.append(clone)
            return clone

        def reload():
            if moved:
                raise requests.exceptions.ConnectionError("socket proxy restarted")
            return real_reload()

        _made_by_an_older_worker(old)
        old.reload = reload
        with patch.object(proxy_tunnel, "_clone_into", clone_into):
            _deploy("earnfm")
        (new,) = docker.tunnels()
        assert moved and new.id != old.id, "replaced"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").status != "running"
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.held()

    def test_control_a_replacement_with_no_trip_holds_no_copy(self, docker):
        _deploy("earnfm")
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        _deploy("earnfm")
        (new,) = docker.tunnels()
        assert new.id != old.id, "replaced"
        assert not proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").status == "running"

    def test_a_copy_replaced_since_the_beat_listed_it_is_not_held(self, docker):
        """The beat read the trip; a deploy replaced the copy under its name before the beat took the lock."""
        _deploy("earnfm")
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        listed = docker.named("cashpilot-earnfm-p3")
        del docker.by_id[listed.id]
        docker.create(name=listed.name, image="earnfm/earnfm:1", labels=dict(listed.labels))
        _tripped(tunnel)
        proxy_tunnel._hold_tripped(tunnel, listed, "3")
        assert listed.name not in proxy_tunnel.held()

    def test_a_start_whose_inner_never_gets_ready_stops_its_gate(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        proxy_tunnel.stop("bitping", 3)
        with (
            patch.object(docker, "ready", lambda c: c.name != OWN_TUNNEL),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("bitping", 3, _socks(), None)
        assert tunnel.status == "exited"
        assert _gate(docker, tunnel).status != "running"

    def test_a_start_without_settings_with_the_gate_down_restarts_the_inner_with_a_new_gate(self, docker):
        """The gate exited before the heartbeat saw it; the inner still runs and keeps the old /run/ready."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        _gate(docker, tunnel).stop()
        starts = tunnel.starts
        proxy_tunnel.start("bitping", 3, None, None)
        assert tunnel.starts == starts + 1, "a new run of the inner"
        assert _gate(docker, tunnel).status == "running"

    def test_a_start_without_settings_whose_inner_docker_refuses_stops_its_gate(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        proxy_tunnel.stop("bitping", 3)
        tunnel.stop()

        def refuse():
            raise APIError("the daemon refused the start")

        with patch.object(tunnel, "start", refuse), pytest.raises(APIError):
            proxy_tunnel.start("bitping", 3, None, None)
        assert tunnel.status == "exited"
        assert _gate(docker, tunnel).status != "running"

    def test_a_start_without_settings_whose_inner_never_gets_ready_stops_it_and_its_gate(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        proxy_tunnel.stop("bitping", 3)
        with (
            patch.object(docker, "ready", lambda c: c.name != OWN_TUNNEL),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("bitping", 3, None, None)
        assert tunnel.status == "exited"
        assert _gate(docker, tunnel).status != "running"

    def test_a_gate_that_goes_down_while_the_inner_gets_ready_fails_the_deploy(self, docker):
        """The inner's /run/ready outlives its gate: the deploy reported an exit the copy had no way to."""
        real_wait = proxy_tunnel._wait_ready

        def gate_dies(container, timeout=proxy_tunnel.READY_TIMEOUT):
            out = real_wait(container, timeout)
            if container.labels.get(proxy_tunnel.LABEL_GATE):
                _gate(docker, container).status = "exited"
            return out

        with patch.object(proxy_tunnel, "_wait_ready", gate_dies), pytest.raises(proxy_tunnel.ProxyTunnelError):
            _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        assert tunnel is None or tunnel.status != "running"
        assert docker.named("cashpilot-bitping-p3") is None or docker.named("cashpilot-bitping-p3").status != "running"

    def _restart_that_never_gets_ready(self, docker, *, held):
        """A running tunnel with its gate down, restarted in place on the same settings, whose inner finds no exit."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        earner = docker.named("cashpilot-bitping-p3")
        if held:
            earner.stop()
            proxy_tunnel._set_held(earner.name, True, strict=True)
        _gate(docker, tunnel).status = "exited"
        starts = tunnel.starts
        with (
            patch.object(docker, "ready", lambda c: c.name != OWN_TUNNEL),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel._in_place(docker, tunnel, _socks(), None, dict(tunnel.files), [])
        assert tunnel.starts == starts + 1, "a new run of the inner"
        return tunnel

    def test_a_restart_in_place_that_never_gets_ready_stops_its_new_gate_when_no_copy_needs_it(self, docker):
        tunnel = self._restart_that_never_gets_ready(docker, held=True)
        assert tunnel.status == "exited"
        assert _gate(docker, tunnel).status != "running"

    def test_control_a_restart_in_place_for_a_copy_that_should_run_keeps_them_for_the_retry(self, docker):
        tunnel = self._restart_that_never_gets_ready(docker, held=False)
        assert tunnel.status == "running"
        assert _gate(docker, tunnel).status == "running", "and its new gate, for the retry"

    def test_a_stop_whose_gate_does_not_stop_says_so(self, docker):
        _deploy_isolated()
        gate = _gate(docker, docker.named(OWN_TUNNEL))

        def refuses(timeout=None):
            raise APIError("500 Server Error: stop failed")

        gate.stop = refuses
        out = proxy_tunnel.stop("bitping", 3)
        # A warning, not an error: the cap reads was_running and marks the copy
        # for its reset; a retry would find it down and never mark it.
        assert out["was_running"] is True
        assert "gate" in out["warning"]
        assert docker.named("cashpilot-bitping-p3").status == "exited"
        assert docker.named(OWN_TUNNEL).status == "exited"
        del gate.stop  # the fake's own stop again
        proxy_tunnel.stop("bitping", 3)
        assert gate.status != "running", "a second Stop stops the gate"

    @pytest.mark.parametrize(
        "failure",
        [
            APIError("500 Server Error: inspect failed"),
            requests.exceptions.ReadTimeout("read timed out"),
            requests.exceptions.ConnectionError("connection aborted"),
        ],
        ids=["docker", "timeout", "connection"],
    )
    def test_a_gate_that_cannot_be_read_after_the_ready_wait_fails_as_a_tunnel_error(self, docker, failure):
        """Callers undo a change on ProxyTunnelError only: a Docker or transport error here would skip the undo."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        with (
            patch.object(proxy_tunnel, "_wait_ready", return_value={}),
            patch.object(proxy_tunnel, "_gate_running", side_effect=failure),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel._ready_with_gate(docker, tunnel)

    def test_a_tripped_inner_has_its_gate_stopped_too(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        _tripped(tunnel)
        _heartbeat()
        assert gate.status == "exited"

    def test_a_staged_isolated_tunnel_that_tripped_is_not_revived_by_recovery(self, docker):
        """A worker died mid-move; then the staged tunnel's watchdog tripped. Recovery keeps the trip."""
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        staged = docker.create(
            name=OWN_TUNNEL + "-next",
            image=IMAGE,
            labels={**current.labels, proxy_tunnel.LABEL_GATE: "b" * 12},
        )
        staged.files = dict(current.files)
        staged.status = "running"
        moved = docker.named("cashpilot-bitping-p3")
        _place_in_staged(moved, staged)
        moved.status = "running"
        assert _member_ids(docker, staged) == ["cashpilot-bitping-p3"]
        _tripped(staged)
        assert proxy_tunnel._finish_staged(docker, staged, current, OWN_TUNNEL) is current
        earner = docker.named("cashpilot-bitping-p3")
        assert _member_ids(docker, staged) == ["cashpilot-bitping-p3"]
        assert earner.status != "running" and earner.name in proxy_tunnel.held()
        assert staged.id in docker.by_id and earner is moved
        assert docker.named(proxy_tunnel.gate_name("b" * 12)) is None, "no new gate was made for it"

    @pytest.mark.parametrize("status", ["running", "exited"])
    def test_a_staged_isolated_tunnel_whose_gate_is_down_is_not_promoted(self, docker, status):
        """A running source with a lost gate is held. A cleanly stopped source can move after a failed gate start."""
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        staged = docker.create(
            name=OWN_TUNNEL + "-next",
            image=IMAGE,
            labels={**current.labels, proxy_tunnel.LABEL_GATE: "b" * 12},
            dns=[proxy_tunnel.INNER_DNS],
        )
        staged.files = dict(current.files)
        staged.status = status
        staged.attrs["State"]["ExitCode"] = 0
        name = proxy_tunnel.earner_name("bitping", 3)
        moved = docker.named(name)
        _place_in_staged(moved, staged)
        moved.status = status
        with patch.object(proxy_tunnel, "_gate_up", side_effect=proxy_tunnel.ProxyTunnelError("gate failed to start")):
            assert proxy_tunnel._finish_staged(docker, staged, current, OWN_TUNNEL) is current
        if status == "exited":
            assert _member_ids(docker, current) == [name]
            assert staged.id not in docker.by_id and name not in proxy_tunnel.held()
        else:
            assert _member_ids(docker, current) == []
            assert staged.id in docker.by_id and docker.named(name) is moved
            assert moved.status == "exited" and name in proxy_tunnel.tripped_copies()

    @staticmethod
    def _stopped_staged_isolated(docker, current):
        """A staged isolated tunnel a worker made and proved, then died before any copy moved."""
        staged = docker.create(
            name=OWN_TUNNEL + "-next",
            image=IMAGE,
            labels={**current.labels, proxy_tunnel.LABEL_GATE: "b" * 12},
            dns=[proxy_tunnel.INNER_DNS],
        )
        staged.files = dict(current.files)
        return staged

    @pytest.mark.parametrize("gate_trips", [True, False], ids=["gate-trips", "control"])
    def test_an_old_isolated_tunnels_gate_that_trips_during_the_move_holds_the_moved_copy(self, docker, gate_trips):
        """Finishing a staged tunnel stops the old one before it reads its last
        watchdog state, so its inner cannot trip later. Its gate is no part of
        that stop and keeps running: here it trips while the copy moves out. The
        copy already runs in the new tunnel, and only its owner's Start may run
        it again (the trip is the box's own IP, or a changed firewall)."""
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        old_gate = _gate(docker, current)
        staged = self._stopped_staged_isolated(docker, current)
        real = proxy_tunnel._clone_into

        def clone_into(client, member, tunnel, **kwargs):
            moved = real(client, member, tunnel, **kwargs)
            if gate_trips:
                _tripped(old_gate)  # the old gate's watchdog exits 86 as the copy lands
            return moved

        with patch.object(proxy_tunnel, "_clone_into", clone_into):
            assert proxy_tunnel._finish_staged(docker, staged, current, OWN_TUNNEL) is staged
        earner = docker.named("cashpilot-bitping-p3")
        assert staged.name == OWN_TUNNEL and _member_ids(docker, staged) == ["cashpilot-bitping-p3"]
        if gate_trips:
            assert earner.name in proxy_tunnel.held(), "the trip is recorded on the copy that moved"
            assert earner.status != "running"
        else:
            assert not proxy_tunnel.held() and earner.status == "running"

    def test_the_heartbeat_waits_for_no_gate(self, docker):
        """A down isolated tunnel is started in the background: its gate's readiness wait holds no beat."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        _gate(docker, tunnel).status = "exited"
        tunnel.status = "exited"
        tunnel.attrs["State"]["ExitCode"] = 0
        later = []
        with patch.object(proxy_tunnel, "_in_background", later.append):
            try:
                _heartbeat()
                assert tunnel.status == "exited", "nothing was started inside the beat"
                assert proxy_tunnel._deploy_lock(3).locked(), "the start holds the proxy's lock until it is done"
                assert any("_start_down_tunnel" in work.__qualname__ for work in later)
            finally:
                for work in later:  # each releases what it holds
                    work()
        assert not proxy_tunnel._deploy_lock(3).locked()
        assert tunnel.status == "running" and _gate(docker, tunnel).status == "running"

    def test_a_gate_that_trips_while_the_heartbeat_start_waits_is_kept_and_its_copy_held(self, docker):
        """The start was queued with the gate still up; the gate tripped before it ran, and the start replaced it,
        which removed the trip: the copy ran again with no Start from its owner."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        tunnel.status = "exited"
        tunnel.attrs["State"]["ExitCode"] = 0
        later = []
        with patch.object(proxy_tunnel, "_in_background", later.append):
            _heartbeat()
        assert any("_start_down_tunnel" in work.__qualname__ for work in later)
        _tripped(gate)  # cp-watch in the gate, after the beat looked
        for work in later:
            work()
        assert not proxy_tunnel._deploy_lock(3).locked()
        assert _gate(docker, tunnel) is gate and gate.attrs["State"]["ExitCode"] == proxy_tunnel.TRIP_EXIT
        assert tunnel.status == "exited"
        _heartbeat()
        assert "cashpilot-bitping-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-bitping-p3").status != "running"

    def test_control_a_heartbeat_start_with_no_trip_replaces_the_gate(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        tunnel.status = "exited"
        tunnel.attrs["State"]["ExitCode"] = 0
        later = []
        with patch.object(proxy_tunnel, "_in_background", later.append):
            _heartbeat()
        for work in later:
            work()
        assert tunnel.status == "running" and _gate(docker, tunnel) is not gate
        assert "cashpilot-bitping-p3" not in proxy_tunnel.held()

    def test_a_heartbeat_start_whose_inner_docker_refuses_stops_its_gate(self, docker):
        """No gate stays up, holding a proxy session or a tailnet device, beside an inner that is down."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        _gate(docker, tunnel).status = "exited"
        tunnel.status = "exited"
        tunnel.attrs["State"]["ExitCode"] = 0

        def refused():
            raise APIError("500 Server Error: no space left on device")

        later = []
        with patch.object(proxy_tunnel, "_in_background", later.append):
            _heartbeat()
        with patch.object(tunnel, "start", refused):
            for work in later:
                work()
        assert tunnel.status == "exited"
        assert _gate(docker, tunnel).status != "running"
        assert not proxy_tunnel._deploy_lock(3).locked()

    def test_a_gate_with_no_address_fails_the_deploy_and_leaves_nothing(self, docker):
        docker.gate_gets_no_address = True
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="no address on its copy's network"):
            _deploy_isolated()
        assert not [c.name for c in docker.by_id.values()]
        assert not docker.networks.by_name

    def test_a_network_of_that_name_that_is_not_ours_is_never_used(self, docker):
        class Fixed:
            hex = "f" * 32

        docker.networks.by_name[proxy_tunnel.gate_name("f" * 12)] = FakeNetwork(
            docker, proxy_tunnel.gate_name("f" * 12), {"labels": {}}
        )
        with (
            patch.object(proxy_tunnel.uuid, "uuid4", lambda: Fixed()),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="did not create is in the way"),
        ):
            _deploy_isolated()
        assert not [c.name for c in docker.by_id.values()]
        assert proxy_tunnel.gate_name("f" * 12) in docker.networks.by_name

    def test_only_an_isolated_tunnel_takes_in_a_copy_with_net_admin(self, docker):
        _deploy("earnfm")
        shared = docker.named("cashpilot-tunnel-p3")
        _deploy_isolated()
        own = docker.named(OWN_TUNNEL)
        earner = docker.named("cashpilot-earnfm-p3")
        earner.attrs["HostConfig"]["CapAdd"] = ["NET_ADMIN"]
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="which a proxied copy never gets"):
            proxy_tunnel._refuse_unmovable(earner)
        proxy_tunnel._refuse_unmovable(earner, isolated=True)
        earner.attrs["HostConfig"]["CapAdd"] = ["SYS_ADMIN"]
        with pytest.raises(proxy_tunnel.ProxyTunnelError):
            proxy_tunnel._refuse_unmovable(earner, isolated=True)
        earner.attrs["HostConfig"]["CapAdd"] = None
        earner.attrs["HostConfig"]["Devices"] = [{"PathOnHost": "/dev/net/tun", "PathInContainer": "/dev/net/tun"}]
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="host devices"):
            proxy_tunnel._refuse_unmovable(earner)
        proxy_tunnel._refuse_unmovable(earner, isolated=True)
        earner.attrs["HostConfig"]["Devices"] = [{"PathOnHost": "/dev/dri/renderD128", "PathInContainer": "/dev/dri"}]
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="host devices"):
            proxy_tunnel._refuse_unmovable(earner, isolated=True)
        assert shared.status == "running" and own.status == "running"


def test_a_routed_redeploy_takes_the_mounts_the_operator_moved_from_the_spec(docker):
    """A path typed on this deploy is a move: the replacement must not keep the old mount (_keep_live_mounts)."""
    spec = {
        "image": "storj/storj:1",
        "env": {"K": "storj"},
        "volumes": {"/mnt/new/identity": {"bind": "/app/identity", "mode": "rw"}},
        "moved_mounts": ["/app/identity"],
    }
    earner = proxies.routed_spec(spec)
    assert earner["moved_mounts"] == ["/app/identity"]
    proxy_tunnel.deploy("storj", 3, earner, _socks(), None)
    assert orchestrator.deploy_raw.call_args.kwargs["moved_mounts"] == ["/app/identity"]


class TestTheCapNeverStartsATrippedCopy:
    """The cap's restart cleared the hold of a copy whose tunnel watchdog had stopped its tunnel."""

    @staticmethod
    def _capped_and_tripped(docker):
        _deploy("honeygain")
        proxy_tunnel.stop("honeygain", 3)  # the cap's stop
        tunnel = docker.named("cashpilot-tunnel-p3")
        _tripped(tunnel)
        return tunnel

    @staticmethod
    def _start_checked(body, slug="honeygain"):
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_validate_proxy"),
            patch.object(worker_api, "_own_egress_ip", AsyncMock(return_value=None)),
        ):
            return TestClient(worker_api.app).post(f"/api/proxied/{slug}/3/start-checked", json=body)

    def _held_by_the_watchdog_then_another_copy_started(self, docker, beat):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)  # the cap's stop
        _tripped(docker.named("cashpilot-tunnel-p3"))
        if beat:
            _heartbeat()  # the beat holds the tripped tunnel's copies; without it, earnfm's Start does
        assert self._start_checked({"proxy": _socks()}, "earnfm").status_code == 200

    @pytest.mark.parametrize("beat", [True, False], ids=["held-by-the-beat", "held-by-the-start"])
    def test_another_copys_start_keeps_the_watchdog_hold_from_the_cap(self, docker, beat):
        """The owner's Start of earnfm restarted the shared tunnel, so its trip exit code was gone."""
        self._held_by_the_watchdog_then_another_copy_started(docker, beat)
        reply = self._start_checked({"proxy": _socks(), "unless_tripped": True})
        assert reply.status_code == 409, reply.text
        assert reply.json()["detail"]["error"] == "tunnel_tripped"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").status != "running"
        row = next(e for e in _heartbeat() if e["slug"] == "honeygain")
        assert row["tripped"], "the Fleet page still says why it stopped"
        assert docker.named("cashpilot-honeygain-p3").status != "running"

    def test_control_the_owners_start_afterwards_runs_it_and_clears_both_records(self, docker):
        self._held_by_the_watchdog_then_another_copy_started(docker, True)
        assert self._start_checked({"proxy": _socks()}).status_code == 200
        assert "cashpilot-honeygain-p3" not in proxy_tunnel.held()
        assert "cashpilot-honeygain-p3" not in proxy_tunnel.tripped_copies()
        assert docker.named("cashpilot-honeygain-p3").status == "running"
        reply = self._start_checked({"proxy": _socks(), "unless_tripped": True})
        assert reply.status_code == 200, "a later cap start of a copy that runs is no trip"

    def test_the_caps_start_of_a_tripped_copy_is_refused_and_the_hold_stays(self, docker):
        tunnel = self._capped_and_tripped(docker)
        reply = self._start_checked({"proxy": _socks(), "unless_tripped": True})
        assert reply.status_code == 409, reply.text
        assert reply.json()["detail"]["error"] == "tunnel_tripped"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").status != "running"
        assert tunnel.status == "exited" and tunnel.attrs["State"]["ExitCode"] == proxy_tunnel.TRIP_EXIT

    def test_control_the_owners_start_still_runs_it(self, docker):
        self._capped_and_tripped(docker)
        reply = self._start_checked({"proxy": _socks()})
        assert reply.status_code == 200, reply.text
        assert "cashpilot-honeygain-p3" not in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").status == "running"

    def test_control_the_caps_start_of_a_copy_that_did_not_trip_runs_it(self, docker):
        _deploy("honeygain")
        proxy_tunnel.stop("honeygain", 3)
        reply = self._start_checked({"proxy": _socks(), "unless_tripped": True})
        assert reply.status_code == 200, reply.text
        assert docker.named("cashpilot-honeygain-p3").status == "running"

    def test_a_failed_cap_restart_on_unchanged_settings_leaves_the_tunnel_for_an_unheld_peer(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        tunnel = docker.named("cashpilot-tunnel-p3")
        ready = proxy_tunnel._ready_with_gate

        def refuse_readiness(client, container):
            if container is tunnel:
                raise proxy_tunnel.ProxyTunnelError("readiness unavailable")
            return ready(client, container)

        with patch.object(proxy_tunnel, "_ready_with_gate", refuse_readiness):
            reply = self._start_checked({"proxy": _socks(), "unless_tripped": True})

        assert reply.status_code != 200 and tunnel.status == "running"
        assert "cashpilot-earnfm-p3" not in proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize("by_cap", [True, False], ids=["cap", "control-owner"])
    def test_a_trip_while_the_start_proves_new_settings_refuses_only_the_caps_start(self, docker, by_cap):
        """The trip was checked once, before the proof: the cap's start then ran its copy in the restarted tunnel."""
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)  # the cap's stop; earnfm keeps the tunnel running
        tunnel = docker.named("cashpilot-tunnel-p3")
        real = proxy_tunnel._prove

        def prove(*args, **kwargs):
            out = real(*args, **kwargs)
            _tripped(tunnel)
            return out

        body = {"proxy": _socks(password="changed")}
        if by_cap:
            body["unless_tripped"] = True
        with patch.object(proxy_tunnel, "_prove", prove):
            reply = self._start_checked(body)
        assert "cashpilot-earnfm-p3" in proxy_tunnel.held(), "a trip holds the other copies either way"
        if by_cap:
            assert reply.status_code == 409, reply.text
            assert reply.json()["detail"]["error"] == "tunnel_tripped"
            assert "cashpilot-honeygain-p3" in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
            assert docker.named("cashpilot-honeygain-p3").status != "running"
        else:
            assert reply.status_code == 200, reply.text
            assert docker.named("cashpilot-honeygain-p3").status == "running"


class _ReplacementInterrupted(BaseException):
    """A worker exit bypasses the replacement's exception handler."""


_REPLACEMENT_STEPS = (
    "start tunnel",
    "record promotion",
    "rename old tunnel",
    "rename new tunnel",
    "clear promotion",
    "record created",
    "rename old earner",
    "rename new earner",
    "record renamed",
    "start earner",
    "record started-and-ready",
    "remove earner",
    "record original-removed",
    "clear move",
    "remove tunnel",
)

_CLONE_EXIT = ("clone exits", "right after its start")
_TUNNEL_STOPS_BEFORE_GUARD = ("tunnel stops", "after the start check")
_TUNNEL_STOPS_BEFORE_RECHECK = ("tunnel stops", "after recording started-and-ready")
_POST_START_FAILURES = (_CLONE_EXIT, _TUNNEL_STOPS_BEFORE_GUARD, _TUNNEL_STOPS_BEFORE_RECHECK)


@pytest.mark.usefixtures("detection_off")
@pytest.mark.parametrize("kind", ["older worker", "broken"])
@pytest.mark.parametrize("reboot", [False, True], ids=["daemon stays up", "reboot"])
@pytest.mark.parametrize(
    ("step", "when"),
    [
        pytest.param(
            step,
            when,
            id="orphan-before-created-record" if (step, when) == ("record created", "before") else f"{when} {step}",
        )
        for step in _REPLACEMENT_STEPS
        for when in ("before", "after")
    ]
    + [pytest.param(step, when, id=f"{step} {when}") for step, when in _POST_START_FAILURES],
)
def test_replacement_recovers_after_each_interruption(docker, kind, reboot, step, when):
    _deploy("m1")
    final = proxy_tunnel.shared_tunnel_name(3)
    name = proxy_tunnel.earner_name("m1", 3)
    old = docker.named(final)
    original = docker.named(name)
    if kind == "older worker":
        _made_by_an_older_worker(old)
    else:
        docker.broken.add(old.id)
        old.stop()
        original.stop()

    armed = True
    violations = []
    started_clones = set()
    removal_errors = []
    fault = (step, when)
    real_start, real_rename, real_remove = FakeContainer.start, FakeContainer.rename, FakeContainer.remove
    real_record, real_set_id = proxy_tunnel._record_pair, proxy_tunnel._set_id
    real_finish = proxy_tunnel._finish_copy_move

    def interrupt(operation, boundary):
        if armed and (operation, boundary) == (step, when):
            raise _ReplacementInterrupted(f"{boundary} {operation}")

    def start(container):
        operation = "start tunnel" if proxy_tunnel._is_tunnel(container) else "start earner"
        interrupt(operation, "before")
        real_start(container)
        if operation == "start earner" and container is not original:
            started_clones.add(container)
            if armed and fault == _CLONE_EXIT:
                container.stop()
        interrupt(operation, "after")

    def finish_copy_move(client, member, clone, ids, **kwargs):
        if not armed or fault not in _POST_START_FAILURES:
            return real_finish(client, member, clone, ids, **kwargs)
        if fault == _TUNNEL_STOPS_BEFORE_GUARD:
            # The start already checked the tunnel run. Let the removal guard see it down.
            docker.by_id[proxy_tunnel._tunnel_id_of(clone)].stop()
        try:
            real_finish(client, member, clone, ids, **kwargs)
        except proxy_tunnel.ProxyTunnelError as exc:
            removal_errors.append(exc)
        interrupt(step, when)

    def rename(container, new):
        role = "tunnel" if proxy_tunnel._is_tunnel(container) else "earner"
        age = "old" if container in (old, original) else "new"
        operation = f"rename {age} {role}"
        interrupt(operation, "before")
        real_rename(container, new)
        docker.events.append(("rename", new))
        interrupt(operation, "after")

    def remove(container, **kwargs):
        operation = {old.id: "remove tunnel", original.id: "remove earner"}.get(container.id)
        interrupt(operation, "before")
        if operation is not None:
            holder = docker.named(name)
            tunnel = docker.by_id.get(proxy_tunnel._tunnel_id_of(holder))
            if tunnel is old or tunnel is None or proxy_tunnel._ready_run(tunnel) is None:
                violations.append(f"{container.name} removed before the replacement tunnel was ready")
            if container is original and (holder is original or holder is None or holder.status != "running"):
                violations.append(f"{container.name} removed before its clone was running")
            if container is old and _member_ids(docker, old):
                violations.append(f"{container.name} removed while it still held copies")
        real_remove(container, **kwargs)
        interrupt(operation, "after")

    def record(path, *ids, phase=""):
        operation = {
            proxy_tunnel.MOVE_MARKER: f"record {phase}",
            proxy_tunnel.PROMOTION_MARKER: "record promotion",
        }.get(path)
        interrupt(operation, "before")
        real_record(path, *ids, phase=phase)
        if armed and operation == "record started-and-ready" and fault == _TUNNEL_STOPS_BEFORE_RECHECK:
            # Stop after the first readiness check so only the run recheck can block removal.
            docker.named(final).stop()
        interrupt(operation, "after")

    def set_id(path, key, on, **kwargs):
        operation = {proxy_tunnel.MOVE_MARKER: "clear move", proxy_tunnel.PROMOTION_MARKER: "clear promotion"}.get(path)
        interrupt(operation, "before")
        result = real_set_id(path, key, on, **kwargs)
        interrupt(operation, "after")
        return result

    def heartbeats(count):
        nonlocal now
        with patch.object(proxy_tunnel.time, "monotonic", lambda: now):
            for _ in range(count):
                _heartbeat()
                now += 60

    def container_state():
        containers = {c.id: (c.name, c.status, c.starts, c.attrs, c.files) for c in docker.by_id.values()}
        writes = [step for step in docker.steps if step[0] != "ready"]
        return copy.deepcopy((containers, docker.events, writes))

    with (
        patch.object(FakeContainer, "start", start),
        patch.object(FakeContainer, "rename", rename),
        patch.object(FakeContainer, "remove", remove),
        patch.object(proxy_tunnel, "_record_pair", record),
        patch.object(proxy_tunnel, "_set_id", set_id),
        patch.object(proxy_tunnel, "_finish_copy_move", finish_copy_move),
    ):
        with pytest.raises(_ReplacementInterrupted, match=f"{when} {step}"):
            if kind == "older worker":
                _heartbeat()
            else:
                proxy_tunnel.start("m1", 3, _socks(), None)
        armed = False
        if fault in _POST_START_FAILURES:
            assert not violations
            assert len(removal_errors) == 1 and original.id in docker.by_id
            (clone,) = started_clones
            phase = "started-and-ready" if fault == _TUNNEL_STOPS_BEFORE_RECHECK else "renamed"
            assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER) == {f"{name}@{original.id}@{clone.id}@{phase}"}

        stages = [tunnel for tunnel in docker.tunnels() if tunnel is not old]
        (candidate,) = stages
        reuse_ready = (
            not reboot
            and candidate.status == "running"
            and (candidate.name == final or proxy_tunnel._promotion_pending(final))
        )
        if reboot:
            for container in docker.by_id.values():
                container.stop()
        now = time.monotonic()
        heartbeats(8)
        assert not violations

        if (step, when) == ("record created", "before"):
            # Follow-up: Docker created the staged copy before the worker saved its ID.
            orphan = docker.named(name + proxy_tunnel.STAGED_SUFFIX)
            assert orphan is not None and orphan.starts == 0
            assert docker.named(name) is original and old.id in docker.by_id
            assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
            state = container_state()
            heartbeats(5)
            assert container_state() == state and not started_clones
            with pytest.raises(proxy_tunnel.RecoveryConflict, match="still holds"):
                proxy_tunnel.start("m1", 3, None, None)
            assert not violations and docker.named(name) is original
            return

        if kind == "broken" and (step == "start tunnel" or (step, when) == ("record promotion", "before")):
            # Docker refuses the original and there is no durable promotion intent.
            # A stale, unrecorded tunnel may belong to a different operation.
            assert docker.named(name) is original and original.status == "exited"
            assert docker.tunnels() == [old] and docker.named(final) is old
            assert not proxy_tunnel._read_names(proxy_tunnel.PROMOTION_MARKER)
            with pytest.raises(APIError, match="no such volume"):
                proxy_tunnel.start("m1", 3, None, None)
            assert proxy_tunnel.start("m1", 3, _socks(), None)["exit"] == EXIT

        holder, tunnel = docker.named(name), docker.named(final)
        assert holder is not None and holder.status == "running"
        assert tunnel is not None and proxy_tunnel._tunnel_id_of(holder) == tunnel.id
        assert proxy_tunnel._ready_run(tunnel) is not None
        assert docker.tunnels() == [tunnel] and original.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        assert not proxy_tunnel._read_names(proxy_tunnel.PROMOTION_MARKER)
        assert not any(
            c.name.endswith((proxy_tunnel.STAGED_SUFFIX, proxy_tunnel.MOVING_SUFFIX)) for c in docker.by_id.values()
        )
        # Recovery starts the clone again if readiness was unrecorded or its tunnel went down.
        started_without_record = fault in {("start earner", "after"), ("record started-and-ready", "before")}
        steps_after_start = _REPLACEMENT_STEPS[_REPLACEMENT_STEPS.index("start earner") + 1 :]
        started_before_reboot = reboot and step in steps_after_start
        expected_starts = 2 if started_without_record or started_before_reboot or fault in _POST_START_FAILURES else 1
        assert started_clones == {holder} and holder.starts == expected_starts
        state = container_state()
        heartbeats(5)
        assert container_state() == state
        assert proxy_tunnel.start("m1", 3, None, None)["exit"] == EXIT
        assert not violations
        if reuse_ready:
            assert tunnel is candidate and candidate.starts == 1


class TestInterruptedCopyMoveRecovery:
    @pytest.fixture
    def committed_clone(self, docker):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        with patch.object(original, "remove", side_effect=APIError("removal refused")):
            proxy_tunnel.start("bitping", 3)
        return name, original, docker.named(name), docker.named(OWN_TUNNEL)

    def test_a_gate_trip_during_cap_setup_holds_the_committed_clone(self, docker, committed_clone):
        name, original, clone, tunnel = committed_clone
        proxy_tunnel.stop("bitping", 3)
        gate = _gate(docker, tunnel)
        with (
            patch.object(gate, "stop", lambda **_kw: _tripped(gate)),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("bitping", 3, expected_container=clone.id, unless_tripped=True)

        assert _gate(docker, tunnel) is gate and proxy_tunnel.tripped(docker, tunnel)
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert clone.status == "exited" and original.id in docker.by_id

    def test_a_running_gate_trip_blocks_cap_resume_of_a_committed_clone(self, docker, committed_clone):
        name, original, clone, _ = committed_clone
        proxy_tunnel.stop("bitping", 3)
        start = proxy_tunnel._started_or_raise

        def start_as_the_gate_trips(earner, tunnel, *args, **kwargs):
            result = start(earner, tunnel, *args, **kwargs)
            if earner is clone:
                _gate(docker, tunnel).files["/run/tripped"] = ""
            return result

        with (
            patch.object(proxy_tunnel, "_started_or_raise", start_as_the_gate_trips),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("bitping", 3, expected_container=clone.id, unless_tripped=True)

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert clone.status == "exited" and original.id in docker.by_id

    def test_an_unanswered_restart_leaves_the_committed_clone_held_and_stopped(self, docker, committed_clone):
        name, original, clone, _ = committed_clone
        proxy_tunnel.stop("bitping", 3)
        clone.status = "running"  # Docker did not stop the old namespace

        def lose_reply(*args, **kwargs):
            raise requests.exceptions.ReadTimeout("restart reply lost")

        with (
            patch.object(proxy_tunnel, "earner_action", return_value="restart"),
            patch.object(proxy_tunnel, "_started_or_raise", lose_reply),
            pytest.raises(requests.exceptions.ReadTimeout),
        ):
            proxy_tunnel.start("bitping", 3, expected_container=clone.id)

        assert name in proxy_tunnel.held() and clone.status == "exited"
        assert original.id in docker.by_id

    def test_a_start_that_cannot_settle_leaves_the_clone_held_and_stopped(self, docker, committed_clone):
        name, _, clone, _ = committed_clone
        proxy_tunnel.stop("bitping", 3)

        def finish_after_the_wait(*args, **kwargs):
            clone.status = "running"
            raise orchestrator.ContainerRuntimeError("start did not settle")

        with (
            patch.object(proxy_tunnel, "_started_or_raise", finish_after_the_wait),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            proxy_tunnel.start("bitping", 3, expected_container=clone.id)

        assert name in proxy_tunnel.held() and clone.status == "exited"

    @pytest.mark.parametrize("held_at_start", [False, True])
    def test_interrupted_trip_clear_does_not_lose_a_committed_clones_hold(self, docker, committed_clone, held_at_start):
        name, _, clone, _ = committed_clone
        if held_at_start:
            proxy_tunnel.stop("bitping", 3)
        proxy_tunnel._set_id(proxy_tunnel.TRIPPED_MARKER, name, True)
        write = proxy_tunnel._write_names

        def interrupt(path, names):
            if path == proxy_tunnel.TRIPPED_MARKER and name not in names:
                if held_at_start:
                    write(path, names)
                    raise SystemExit("worker stopped after clearing the trip")
                raise OSError("could not clear the stale trip")
            return write(path, names)

        with patch.object(proxy_tunnel, "_write_names", interrupt):
            if held_at_start:
                with pytest.raises(SystemExit):
                    proxy_tunnel.start("bitping", 3, expected_container=clone.id)
                assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
            else:
                assert proxy_tunnel.start("bitping", 3, expected_container=clone.id)["exit"] == EXIT
                assert clone.status == "running"

        if held_at_start:
            assert name in proxy_tunnel.half_done_changes()
            _heartbeat()
            assert clone.status == "exited" and name in proxy_tunnel.held()
            assert name in proxy_tunnel._read_names(proxy_tunnel.TRIPPED_MARKER)
            assert name not in proxy_tunnel.half_done_changes()
            with pytest.raises(proxy_tunnel.TunnelTripped):
                proxy_tunnel.start("bitping", 3, expected_container=clone.id, unless_tripped=True)

    @pytest.mark.parametrize("clone_running", [False, True])
    def test_heartbeat_retires_a_committed_original_while_its_clone_stays_held(
        self, docker, committed_clone, clone_running
    ):
        name, original, clone, destination = committed_clone
        proxy_tunnel.stop("bitping", 3)
        if clone_running:
            # A worker died just after it started the clone.
            proxy_tunnel._gate_up(docker, destination)
            destination.start()
            clone.start()
        before = clone.starts, destination.starts

        _heartbeat()

        assert original.id not in docker.by_id
        assert docker.named(name) is clone and clone.status == "exited" and name in proxy_tunnel.held()
        assert destination.status == "exited"
        assert _gate(docker, destination).status == "exited"
        assert (clone.starts, destination.starts) == before
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_heartbeat_retries_the_stop_of_a_held_clones_unused_tunnel(self, docker, committed_clone):
        name, original, clone, destination = committed_clone
        proxy_tunnel._set_held(name, True)
        with patch.object(destination, "stop", side_effect=APIError("tunnel stop refused")):
            assert proxy_tunnel.recover_moves(0) == []

        assert original.id in docker.by_id and clone.status == "exited"
        assert destination.status == "running" and name in proxy_tunnel.half_done_changes()
        assert proxy_tunnel.recover_moves(0) == [f"removed {original.name}"]
        assert destination.status == _gate(docker, destination).status == "exited"

    @pytest.mark.parametrize("stop_clone", [False, True])
    def test_a_retry_cannot_send_delete_until_the_existing_commit_is_flushed(self, docker, committed_clone, stop_clone):
        name, original, _, _ = committed_clone
        if stop_clone:
            proxy_tunnel.stop("bitping", 3)
        flush = proxy_tunnel._flush_unchanged

        def refuse_move_flush(path):
            if path == proxy_tunnel.MOVE_MARKER:
                raise proxy_tunnel._NotFlushed("move directory unavailable")
            flush(path)

        with patch.object(proxy_tunnel, "_flush_unchanged", refuse_move_flush):
            assert proxy_tunnel.recover_moves(0) == []

        assert original.id in docker.by_id and name in proxy_tunnel.half_done_changes()
        assert proxy_tunnel.recover_moves(0) == [f"removed {original.name}"]

    @pytest.mark.parametrize("remove_all", [False, True])
    def test_removing_a_copy_drops_its_pending_clear_even_if_trip_cleanup_fails(
        self, docker, committed_clone, remove_all
    ):
        name, original, clone, _ = committed_clone
        proxy_tunnel._hold_for_trip(name)
        pending = name + proxy_tunnel._WATCHDOG_CLEAR_SUFFIX
        proxy_tunnel._set_id(proxy_tunnel.HELD_MARKER, pending, True)
        write = proxy_tunnel._write_names

        def fail_trip_write(path, names):
            if path == proxy_tunnel.TRIPPED_MARKER:
                raise OSError("trip marker unwritable")
            write(path, names)

        with patch.object(proxy_tunnel, "_write_names", fail_trip_write):
            if remove_all:
                proxy_tunnel.remove_all("bitping")
            else:
                proxy_tunnel.remove("bitping", 3)

        assert all(cid not in docker.by_id for cid in (original.id, clone.id))
        assert name not in proxy_tunnel.held()
        assert pending not in proxy_tunnel._read_names(proxy_tunnel.HELD_MARKER)
        assert name in proxy_tunnel.half_done_changes()

        proxy_tunnel.remove_all("bitping")

        assert name not in proxy_tunnel.tripped_copies()
        assert name not in proxy_tunnel.half_done_changes()

    def test_retry_keeps_the_watchdog_reason_until_the_pending_clear_is_durable(self, docker, committed_clone):
        name, _, _, _ = committed_clone
        proxy_tunnel._hold_for_trip(name)
        pending = name + proxy_tunnel._WATCHDOG_CLEAR_SUFFIX
        proxy_tunnel._set_id(proxy_tunnel.HELD_MARKER, pending, True)
        with (
            patch.object(proxy_tunnel, "_flush_unchanged", side_effect=proxy_tunnel._NotFlushed("sync failed")),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="sync failed"),
        ):
            proxy_tunnel._clear_held_for_start(name, strict_trip=True)

        assert name in proxy_tunnel.held()
        assert name in proxy_tunnel._read_names(proxy_tunnel.TRIPPED_MARKER)

    @pytest.mark.parametrize("original_survives", [False, True])
    def test_a_committed_row_omits_unconfirmed_identity_fields(self, docker, committed_clone, original_survives):
        name, original, _, _ = committed_clone
        proxy_tunnel._record_container(name, original.id)
        deletion = patch.object(original, "remove", side_effect=APIError("removal still refused"))
        with (
            patch.object(proxy_tunnel, "_record_container"),
            deletion if original_survives else contextlib.nullcontext(),
            patch.object(orchestrator, "_identity_entry", return_value={"example_identity": "example"}),
        ):
            row = next(row for row in _heartbeat() if row["slug"] == "bitping")

        assert row["status"] == "running"
        assert "recorded_container" not in row and "example_identity" not in row

    def test_heartbeat_retries_move_record_cleanup_after_removal(self, docker, committed_clone):
        name, original, clone, _ = committed_clone
        write = proxy_tunnel._write_names

        def fail_move_write(path, names):
            if path == proxy_tunnel.MOVE_MARKER:
                raise OSError("move marker unwritable")
            write(path, names)

        with patch.object(proxy_tunnel, "_write_names", fail_move_write):
            proxy_tunnel.remove_all("bitping")

        assert all(cid not in docker.by_id for cid in (original.id, clone.id))
        assert name in proxy_tunnel.half_done_changes()
        assert proxy_tunnel.recover_moves(0) == [f"cleared removed move {name}"]
        assert name not in proxy_tunnel.half_done_changes()

    def test_missing_move_containers_do_not_clear_an_unexplained_watchdog_hold(self, docker, committed_clone):
        name, original, clone, _ = committed_clone
        proxy_tunnel._hold_for_trip(name)
        original.remove()
        clone.remove()

        assert proxy_tunnel.recover_moves(0) == []
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert name in proxy_tunnel.half_done_changes()

    def test_bulk_remove_retries_cleanup_after_both_move_containers_are_gone(self, docker, committed_clone):
        name, original, clone, _ = committed_clone
        proxy_tunnel._hold_for_trip(name)
        original.remove()
        clone.remove()  # the first removal stopped before updating its markers

        proxy_tunnel.remove_all("bitping")

        assert name not in proxy_tunnel.held() and name not in proxy_tunnel.tripped_copies()
        assert name not in proxy_tunnel._recorded_containers()
        assert name not in proxy_tunnel.half_done_changes()

    def test_recovery_stops_a_held_pending_clone_whose_original_is_dead(self, docker, interrupted_move):
        name, original, clone, _, _ = interrupted_move
        original.status = "dead"
        proxy_tunnel._set_held(name, True)
        assert clone.status == "running"

        proxy_tunnel.recover_moves(0)

        assert clone.status == "exited" and docker.named(name) is clone
        assert original.id in docker.by_id and name in proxy_tunnel.half_done_changes()

    def test_committed_original_does_not_keep_its_old_tunnel_running(self, docker, committed_clone):
        name, original, clone, _ = committed_clone
        source = docker.by_id[proxy_tunnel._tunnel_id_of(original)]
        if source.status != "running":
            source.start()

        with patch.object(original, "remove", side_effect=APIError("removal still refused")):
            proxy_tunnel.recover_moves(0)

        assert source.status == "exited"
        assert clone.status == "running" and name not in proxy_tunnel.held()

    def test_committed_recovery_can_retire_the_original_when_its_old_tunnel_cannot_be_read(
        self, docker, committed_clone
    ):
        name, original, clone, _ = committed_clone
        source_id = proxy_tunnel._tunnel_id_of(original)
        get = proxy_tunnel._get

        def unavailable_source(client, key):
            if key == source_id:
                raise APIError("source tunnel unavailable")
            return get(client, key)

        with patch.object(proxy_tunnel, "_get", unavailable_source):
            assert proxy_tunnel.recover_moves(0) == [f"removed {original.name}"]

        assert docker.named(name) is clone and clone.status == "running"

    def test_a_first_move_keeps_the_hold_when_the_watchdog_reason_cannot_clear(self, docker):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        proxy_tunnel.stop("bitping", 3)
        proxy_tunnel._hold_for_trip(name)
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        write = proxy_tunnel._write_names

        def fail_trip_clear(path, names):
            if path == proxy_tunnel.TRIPPED_MARKER and name not in names:
                raise OSError("trip marker unwritable")
            write(path, names)

        with (
            patch.object(proxy_tunnel, "_write_names", fail_trip_clear),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="trip marker unwritable"),
        ):
            proxy_tunnel.start("bitping", 3)

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    def test_a_cap_move_checks_its_source_again_before_committing(self, docker):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        source = docker.named(OWN_TUNNEL)
        proxy_tunnel.stop("bitping", 3)
        source.attrs["HostConfig"]["Dns"] = None
        start = FakeContainer.start

        def start_as_source_trips(container):
            start(container)
            if container.name == name and container.id != original.id:
                _tripped(_gate(docker, source))

        with patch.object(FakeContainer, "start", start_as_source_trips), pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, unless_tripped=True)

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize(
        "failure", ["before commit", "worker exit", "source unreadable", "hold unwritable", "trip file"]
    )
    def test_a_cap_move_keeps_its_hold_until_the_source_is_checked_after_delete(self, docker, failure):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        source = docker.named(OWN_TUNNEL)
        proxy_tunnel.stop("bitping", 3)
        source.attrs["HostConfig"]["Dns"] = None
        remove, get = original.remove, docker.get
        record = proxy_tunnel._record_pair
        deleted = False

        def remove_as_source_trips(**kwargs):
            nonlocal deleted
            gate = _gate(docker, source)
            if failure == "trip file":
                gate.status = "running"
                gate.files["/run/tripped"] = ""
            else:
                _tripped(gate)
            if failure == "worker exit":
                raise SystemExit("worker stopped before DELETE")
            remove(**kwargs)
            deleted = True

        def read_container(key):
            if deleted and failure == "source unreadable" and key == source.id:
                raise APIError("source unavailable")
            return get(key)

        def record_as_worker_exits(path, *ids, **kwargs):
            if failure == "before commit" and path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "committed":
                record(path, *ids, **kwargs)
                _tripped(_gate(docker, source))
                raise SystemExit("worker stopped at the commit write")
            return record(path, *ids, **kwargs)

        hold_write = patch.object(
            proxy_tunnel, "_hold_for_trip", side_effect=proxy_tunnel.ProxyTunnelError("read only")
        )
        expected = SystemExit if failure in ("before commit", "worker exit") else proxy_tunnel.TunnelTripped
        with (
            patch.object(original, "remove", remove_as_source_trips),
            patch.object(docker, "get", read_container),
            patch.object(proxy_tunnel, "_record_pair", record_as_worker_exits),
            hold_write if failure == "hold unwritable" else contextlib.nullcontext(),
        ):
            with pytest.raises(expected):
                proxy_tunnel.start("bitping", 3, unless_tripped=True)
            assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

        _heartbeat()
        clone = docker.named(name)
        assert clone is not original and clone.status == "exited" and original.id not in docker.by_id
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, unless_tripped=True)

    def test_a_settings_free_legacy_cap_move_keeps_its_hold_across_worker_exit(self, docker):
        source = _legacy_pair(docker, "m2", proxy=_socks())
        _made_by_an_older_worker(source)
        name = proxy_tunnel.earner_name("m2", 3)
        original = docker.named(name)
        proxy_tunnel.stop("m2", 3)
        remove = original.remove

        def remove_as_worker_exits(**kwargs):
            remove(**kwargs)
            _tripped(source)
            raise SystemExit("worker stopped after DELETE")

        with patch.object(original, "remove", remove_as_worker_exits), pytest.raises(SystemExit):
            proxy_tunnel.start("m2", 3, unless_tripped=True)

        _heartbeat()

        assert original.id not in docker.by_id and docker.named(name).status == "exited"
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    def test_a_failed_pull_leaves_a_held_committed_original_in_place(self, docker, committed_clone):
        name, original, clone, _ = committed_clone
        proxy_tunnel.stop("bitping", 3)
        get = docker.get

        def missing_image(key):
            if key == "bitping/bitping:1":
                raise APIError("image missing")
            return get(key)

        with (
            patch.object(orchestrator, "_pull_until", return_value="pull denied"),
            patch.object(docker.images, "get", missing_image),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            _deploy_isolated()

        assert original.id in docker.by_id and docker.named(name) is clone
        assert clone.status == "exited" and name in proxy_tunnel.held()

    def test_an_expired_deploy_leaves_the_committed_original_in_place(self, docker, committed_clone):
        name, original, clone, _ = committed_clone
        proxy_tunnel.stop("bitping", 3)
        pulled = False

        def pull_image(*args, **kwargs):
            nonlocal pulled
            pulled = True

        def refuse_after_pull(*args, **kwargs):
            if pulled:
                raise orchestrator.PastDeadline("expired")

        with (
            patch.object(orchestrator, "_pull_until", pull_image),
            patch.object(orchestrator, "_refuse_past", refuse_after_pull),
            pytest.raises(orchestrator.PastDeadline),
        ):
            _deploy_isolated()

        assert original.id in docker.by_id and docker.named(name) is clone
        assert clone.status == "exited" and name in proxy_tunnel.held()

    def test_a_settings_free_start_replaces_a_committed_clones_obsolete_tunnel(self, docker, committed_clone):
        name, original, clone, destination = committed_clone
        destination.attrs["HostConfig"]["Dns"] = None

        assert proxy_tunnel.start("bitping", 3, expected_container=clone.id)["exit"] == EXIT

        assert original.id not in docker.by_id and destination.id not in docker.by_id
        assert docker.named(name).status == "running"

    def test_start_uses_the_committed_id_saved_by_retirement(self, docker, committed_clone):
        name, original, _, destination = committed_clone
        destination.attrs["HostConfig"]["Dns"] = None
        proxy_tunnel._record_container(name, original.id)

        assert proxy_tunnel.start("bitping", 3, _socks())["exit"] == EXIT

        assert original.id not in docker.by_id and destination.id not in docker.by_id
        assert docker.named(name).status == "running"

    def test_recovery_releases_a_committed_clone_for_obsolete_tunnel_replacement(self, docker, committed_clone):
        name, original, clone, destination = committed_clone
        destination.attrs["HostConfig"]["Dns"] = None

        assert proxy_tunnel.recover_moves(0) == [f"removed {original.name}"]

        assert original.id not in docker.by_id and docker.named(name) is clone
        assert proxy_tunnel._recorded_containers()[name] == clone.id
        assert name not in proxy_tunnel.half_done_changes()

    @pytest.mark.parametrize("failure", ["broken", "missing", "obsolete"])
    def test_start_replaces_the_broken_tunnel_of_a_committed_clone(self, docker, detection_off, failure):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        with patch.object(original, "remove", side_effect=APIError("removal refused")):
            proxy_tunnel.start("bitping", 3)
        committed = docker.named(name)
        destination = docker.named(OWN_TUNNEL)
        proxy_tunnel.stop("bitping", 3)
        if failure == "broken":
            _break_tunnel(docker, destination)
        elif failure == "missing":
            destination.remove()
        else:
            destination.attrs["HostConfig"]["Dns"] = None

        clear = proxy_tunnel._clear_held_for_start
        clears = []

        def clear_once(held_name, **kwargs):
            if clears:
                raise proxy_tunnel.ProxyTunnelError("second clear failed")
            clears.append(held_name)
            clear(held_name, **kwargs)
            return proxy_tunnel._RecordNotFlushed("hold clear could not be flushed")

        with patch.object(proxy_tunnel, "_clear_held_for_start", clear_once):
            result = proxy_tunnel.start("bitping", 3, _socks(), expected_container=committed.id)

        assert clears == [name] and result["durable"] is False
        assert original.id not in docker.by_id and destination.id not in docker.by_id
        clone = docker.named(name)
        assert clone.status == "running" and clone is not original
        assert proxy_tunnel._tunnel_id_of(clone) == docker.named(OWN_TUNNEL).id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_a_second_retirement_refusal_keeps_the_committed_clone(self, docker, detection_off):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        with patch.object(original, "remove", side_effect=APIError("original removal refused")):
            proxy_tunnel.start("bitping", 3)
            clone = docker.named(name)
            proxy_tunnel.stop("bitping", 3)
            _break_tunnel(docker, docker.named(OWN_TUNNEL))
            with pytest.raises(proxy_tunnel.ProxyTunnelError):
                proxy_tunnel.start("bitping", 3, _socks(), expected_container=clone.id)

        assert docker.named(name) is clone and clone.status == "exited"
        assert original.id in docker.by_id and name in proxy_tunnel.held()

    def test_resuming_a_held_clone_reports_the_result_of_its_only_hold_clear(self, docker, interrupted_move):
        name, original, clone, _, _ = interrupted_move
        original.status = "dead"
        proxy_tunnel.stop("bitping", 3)
        clear = proxy_tunnel._clear_held_for_start
        clears = []

        def clear_hold_once(name, **kwargs):
            if clears:
                raise proxy_tunnel.ProxyTunnelError("second clear failed")
            clears.append(name)
            clear(name, **kwargs)
            return proxy_tunnel._RecordNotFlushed("hold clear could not be flushed")

        with patch.object(proxy_tunnel, "_clear_held_for_start", clear_hold_once):
            result = proxy_tunnel.start("bitping", 3, expected_container=clone.id)

        assert clears == [name] and result["durable"] is False
        assert original.id not in docker.by_id and clone.status == "running"

    @pytest.mark.parametrize("write_fails", [False, True])
    def test_resuming_an_interrupted_hold_clear_preserves_the_watchdog_state(
        self, docker, interrupted_move, write_fails
    ):
        name, original, clone, _, _ = interrupted_move
        original.status = "dead"
        if write_fails:
            proxy_tunnel.stop("bitping", 3)
        proxy_tunnel._set_id(proxy_tunnel.TRIPPED_MARKER, name, True)

        write = proxy_tunnel._write_names

        def refuse_trip_removal(path, names):
            if path == proxy_tunnel.TRIPPED_MARKER and name not in names:
                raise OSError("could not clear the trip")
            return write(path, names)

        if write_fails:
            with (
                patch.object(proxy_tunnel, "_write_names", refuse_trip_removal),
                pytest.raises(proxy_tunnel.ProxyTunnelError),
            ):
                proxy_tunnel.start("bitping", 3, expected_container=clone.id)
            assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
            assert clone.status == "exited" and original.id in docker.by_id
        else:
            proxy_tunnel.start("bitping", 3, expected_container=clone.id)
            assert name not in proxy_tunnel.tripped_copies()

    def test_heartbeat_does_not_start_a_young_pending_clone_before_checking_its_source(self, docker, interrupted_move):
        _, original, clone, source, _ = interrupted_move
        clone.stop()
        clone.attrs["Created"] = datetime.now(UTC).isoformat()
        original.status = "dead"
        _tripped(source)

        _heartbeat()

        assert clone.status == "exited"

    @pytest.mark.parametrize("tripped", [False, True])
    def test_the_cap_can_restart_its_committed_clone_unless_the_watchdog_held_it(self, docker, tripped):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        with patch.object(original, "remove", side_effect=APIError("removal refused")):
            proxy_tunnel.start("bitping", 3)
        clone = docker.named(name)
        proxy_tunnel.stop("bitping", 3)

        if tripped:
            _tripped(docker.named(OWN_TUNNEL))
            with pytest.raises(proxy_tunnel.TunnelTripped):
                proxy_tunnel.start("bitping", 3, expected_container=clone.id, unless_tripped=True)
            assert clone.status == "exited" and name in proxy_tunnel.held()
        else:
            proxy_tunnel.start("bitping", 3, expected_container=clone.id, unless_tripped=True)
            assert clone.status == "running" and name not in proxy_tunnel.held()
            assert original.id not in docker.by_id
        assert docker.named(name) is clone

    def test_recovery_stops_a_restarted_committed_original_and_ignores_its_old_tunnel_trip(self, docker):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        source = docker.named(OWN_TUNNEL)
        source.attrs["HostConfig"]["Dns"] = None
        with patch.object(original, "remove", side_effect=APIError("removal refused")):
            proxy_tunnel.start("bitping", 3)
        clone = docker.named(name)
        original.status = "running"
        _tripped(source)
        docker.events.clear()

        assert proxy_tunnel.recover_moves(0) == [f"removed {original.name}"]

        assert [event for event in docker.events if event[1] == original.name] == [
            ("stop", original.name),
            ("remove", original.name),
        ]
        assert docker.named(name) is clone and clone.status == "running" and name not in proxy_tunnel.held()

    @pytest.mark.parametrize("stop_before_heartbeat", [False, True])
    def test_a_successful_move_stays_committed_when_docker_keeps_its_original(self, docker, stop_before_heartbeat):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None

        with patch.object(original, "remove", side_effect=APIError("removal refused")):
            proxy_tunnel.start("bitping", 3)
            clone = docker.named(name)
            assert clone is not original and clone.status == "running"
            if stop_before_heartbeat:
                proxy_tunnel.stop("bitping", 3)
            row = next(row for row in _heartbeat() if row["slug"] == "bitping")

        assert docker.named(name) is clone
        assert row["recorded_container"] == clone.id
        assert row["status"] == ("exited" if stop_before_heartbeat else "running")
        assert row["held"] is stop_before_heartbeat

    @pytest.mark.parametrize("cap_start", [False, True])
    @pytest.mark.parametrize("delete_lands_late", [False, True])
    def test_a_lost_delete_reply_can_still_finish_once_docker_confirms_the_removal(
        self, docker, caplog, cap_start, delete_lands_late
    ):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        if cap_start:
            proxy_tunnel.stop("bitping", 3)
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        record = proxy_tunnel._record_pair
        remove = original.remove

        def remove_without_answer(**kwargs):
            if not delete_lands_late:
                remove(**kwargs)
            raise APIError("Docker did not answer the removal")

        def record_without_removal(path, *ids, **kwargs):
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "original-removed":
                raise proxy_tunnel.ProxyTunnelError("disk full")
            return record(path, *ids, **kwargs)

        with (
            patch.object(original, "remove", remove_without_answer),
            patch.object(proxy_tunnel, "_record_pair", record_without_removal),
        ):
            assert proxy_tunnel.start("bitping", 3, unless_tripped=cap_start)["exit"] == EXIT

        clone = docker.named(name)
        if delete_lands_late:
            assert original.id in docker.by_id and proxy_tunnel._move_record(name)[-1] == "committed"
            remove()
        assert original.id not in docker.by_id and clone.status == "running"
        assert "Docker did not answer the removal" in caplog.text
        assert proxy_tunnel.recover_moves(0) == [f"finished {name}"]
        assert name not in proxy_tunnel.half_done_changes()
        assert proxy_tunnel._recorded_containers()[name] == clone.id

    @pytest.mark.parametrize("cap_start", [False, True])
    def test_a_start_without_a_commit_record_leaves_the_original_recoverable(self, docker, cap_start):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        if cap_start:
            proxy_tunnel.stop("bitping", 3)
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        record = proxy_tunnel._record_pair
        write = proxy_tunnel._write_names
        read_only = False

        def refuse_commit(path, *ids, **kwargs):
            nonlocal read_only
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "committed":
                read_only = True
                raise proxy_tunnel.ProxyTunnelError("commit record unwritable")
            return record(path, *ids, **kwargs)

        def write_if_possible(path, names):
            if read_only:
                raise OSError("disk is read-only")
            write(path, names)

        with (
            patch.object(proxy_tunnel, "_record_pair", refuse_commit),
            patch.object(proxy_tunnel, "_write_names", write_if_possible),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="commit record unwritable"),
        ):
            proxy_tunnel.start("bitping", 3, unless_tripped=cap_start)

        assert original.id in docker.by_id and original.status == "exited"
        clone = docker.named(name)
        assert clone.status == ("exited" if cap_start else "running")
        assert (name in proxy_tunnel.held()) is cap_start
        assert proxy_tunnel._move_record(name)[-1] == "started-and-ready"

        proxy_tunnel.recover_moves(0)
        assert docker.named(name) is (original if cap_start else clone)
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_a_refused_commit_write_does_not_turn_a_cap_hold_into_a_trip(self, docker):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        proxy_tunnel.stop("bitping", 3)
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        record = proxy_tunnel._record_pair

        def refuse_commit(path, *ids, **kwargs):
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "committed":
                raise proxy_tunnel.ProxyTunnelError("commit record unwritable")
            return record(path, *ids, **kwargs)

        with (
            patch.object(proxy_tunnel, "_record_pair", refuse_commit),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="commit record unwritable"),
        ):
            proxy_tunnel.start("bitping", 3, unless_tripped=True)

        proxy_tunnel.recover_moves(0)

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() and name not in proxy_tunnel.tripped_copies()
        assert proxy_tunnel.start("bitping", 3, unless_tripped=True)["exit"] == EXIT

    @pytest.mark.parametrize("hold_write_fails", [False, True])
    def test_a_destination_trip_during_the_commit_write_keeps_the_cap_held(self, docker, hold_write_fails):
        _deploy_isolated()
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        proxy_tunnel.stop("bitping", 3)
        docker.named(OWN_TUNNEL).remove()
        record = proxy_tunnel._record_pair

        def record_as_destination_trips(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "committed":
                destination = docker.by_id[proxy_tunnel._tunnel_id_of(docker.named(name))]
                _tripped(_gate(docker, destination))

        hold_write = patch.object(
            proxy_tunnel, "_hold_for_trip", side_effect=proxy_tunnel.ProxyTunnelError("read only")
        )
        expected = proxy_tunnel.ProxyTunnelError if hold_write_fails else proxy_tunnel.TunnelTripped
        with (
            patch.object(proxy_tunnel, "_record_pair", record_as_destination_trips),
            hold_write if hold_write_fails else contextlib.nullcontext(),
            pytest.raises(expected),
        ):
            proxy_tunnel.start("bitping", 3, _socks(), unless_tripped=True)

        assert name in proxy_tunnel.tripped_copies()
        proxy_tunnel.recover_moves(0)

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, _socks(), unless_tripped=True)

    @pytest.mark.parametrize("send_settings", [False, True])
    def test_only_an_owner_start_can_resume_a_held_clone_whose_original_is_dead(
        self, docker, interrupted_move, send_settings
    ):
        name, original, clone, _, destination = interrupted_move
        original.status = "dead"
        proxy_tunnel.stop("bitping", 3)
        starts = clone.starts

        _heartbeat()
        assert clone.status == "exited" and clone.starts == starts and name in proxy_tunnel.held()
        with pytest.raises(proxy_tunnel.ProxyTunnelError):
            proxy_tunnel.start("bitping", 3, expected_container=clone.id, unless_tripped=True)
        with pytest.raises(orchestrator.DeployTargetChanged):
            proxy_tunnel.start("bitping", 3, expected_container=original.id)

        proxy_tunnel.start("bitping", 3, _socks() if send_settings else None, expected_container=clone.id)

        assert docker.named(name) is clone and clone.status == "running"
        assert destination.status == "running" and original.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        assert name not in proxy_tunnel.held()

    @pytest.fixture
    def interrupted_move(self, docker):
        _deploy_isolated()
        source = docker.named(OWN_TUNNEL)
        source.attrs["HostConfig"]["Dns"] = None
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        record = proxy_tunnel._record_pair

        def die_after_checked_start(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                raise SystemExit("worker died before retiring the original")

        with patch.object(proxy_tunnel, "_record_pair", die_after_checked_start), pytest.raises(SystemExit):
            proxy_tunnel.start("bitping", 3, None, None)
        clone = docker.named(name)
        destination = docker.named(OWN_TUNNEL)
        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original
        assert destination is not source and clone.status == "running"
        return name, original, clone, source, destination

    @pytest.mark.parametrize("which", ["source", "destination"])
    @pytest.mark.parametrize("tripped_part", ["inner", "gate"])
    def test_recovery_preserves_a_watchdog_trip(self, docker, interrupted_move, which, tripped_part):
        name, original, clone, source, destination = interrupted_move
        tunnel = source if which == "source" else destination
        _tripped(tunnel if tripped_part == "inner" else _gate(docker, tunnel))
        starts = clone.starts

        for _ in range(2):
            row = next(row for row in _heartbeat() if row["slug"] == "bitping")

        assert row["tripped"] and row["held"]
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert clone.status == "exited" and clone.starts == starts
        assert docker.named(name) is original and original.status == "exited"
        assert proxy_tunnel._recorded_containers()[name] == original.id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

        proxy_tunnel.start("bitping", 3, None, None)
        assert docker.named(name).status == "running"
        assert name not in proxy_tunnel.held() and name not in proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize("tripped_part", ["inner", "gate"])
    def test_a_source_trip_never_undoes_a_start_whose_original_docker_kept(self, docker, tripped_part):
        # The owner's Start moved the copy and reported it started; only the
        # original's removal was refused. A later trip of the old tunnel never
        # undoes that Start: the clone stays the copy and the original goes.
        # The clone runs behind another tunnel, checked before the commit, so
        # the trip holds it no more than after a removal that went through.
        _deploy_isolated()
        source = docker.named(OWN_TUNNEL)
        source.attrs["HostConfig"]["Dns"] = None
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        _refuse_removal(original, times=1)
        proxy_tunnel.start("bitping", 3, None, None)
        clone = docker.named(name)
        assert clone is not original and clone.status == "running"
        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original
        _tripped(source if tripped_part == "inner" else _gate(docker, source))

        for _ in range(2):
            _heartbeat()

        assert docker.named(name) is clone and original.id not in docker.by_id
        assert proxy_tunnel._recorded_containers()[name] == clone.id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        assert clone.status == "running"
        assert name not in proxy_tunnel.held() and name not in proxy_tunnel.tripped_copies()

    def test_recovery_keeps_a_source_trip_while_the_clone_starts(self, docker, interrupted_move):
        name, original, clone, source, _ = interrupted_move
        clone.stop()
        start = clone.start

        def start_as_the_source_trips():
            start()
            _tripped(_gate(docker, source))

        with patch.object(clone, "start", start_as_the_source_trips):
            _heartbeat()

        assert name in proxy_tunnel.tripped_copies()
        assert docker.named(name) is original and original.status == "exited"
        assert clone.status == "exited" and not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    @pytest.mark.parametrize("delete_lands_late", [False, True])
    def test_recovery_keeps_the_clone_when_the_source_trips_during_delete(
        self, docker, interrupted_move, delete_lands_late
    ):
        name, original, clone, source, _ = interrupted_move
        remove = original.remove
        hold = proxy_tunnel._hold_move_for_trip

        def refuse_first_delete(**kwargs):
            _tripped(_gate(docker, source))
            if delete_lands_late:
                raise requests.exceptions.ReadTimeout("removal reply lost")
            raise APIError("removal refused")

        def hold_then_remove(*args, **kwargs):
            hold(*args, **kwargs)
            if delete_lands_late:
                remove()

        with (
            patch.object(original, "remove", refuse_first_delete),
            patch.object(proxy_tunnel, "_hold_move_for_trip", hold_then_remove),
        ):
            proxy_tunnel.recover_moves(0)

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert docker.named(name) is clone and clone.status == "exited"
        assert proxy_tunnel._move_record(name)[-1] == "committed"
        proxy_tunnel.recover_moves(0)
        assert original.id not in docker.by_id and not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    @pytest.mark.parametrize("hold_write_fails", [False, True])
    @pytest.mark.parametrize("second_gate_read", [False, True])
    def test_recovery_holds_the_clone_when_the_source_trips_during_successful_delete(
        self, docker, interrupted_move, hold_write_fails, second_gate_read
    ):
        name, original, clone, source, _ = interrupted_move
        remove = original.remove
        gate_of = proxy_tunnel._gate_of
        deleted = False
        samples = 0

        def remove_as_source_trips(**kwargs):
            nonlocal deleted
            gate = _gate(docker, source)
            if second_gate_read:
                gate.status = "running"
            else:
                _tripped(gate)
            remove(**kwargs)
            deleted = True

        def read_gate(client, tunnel):
            nonlocal samples
            gate = gate_of(client, tunnel)
            if second_gate_read and deleted and tunnel is source:
                samples += 1
                if samples == 2:
                    _tripped(gate)
            return gate

        hold_write = patch.object(
            proxy_tunnel, "_hold_for_trip", side_effect=proxy_tunnel.ProxyTunnelError("read only")
        )
        with (
            patch.object(original, "remove", remove_as_source_trips),
            hold_write if hold_write_fails else contextlib.nullcontext(),
            patch.object(proxy_tunnel, "_gate_of", read_gate),
        ):
            proxy_tunnel.recover_moves(0)
            assert name in proxy_tunnel.tripped_copies()
            _heartbeat()
            assert clone.status == "exited"
        _heartbeat()

        assert original.id not in docker.by_id and docker.named(name) is clone
        assert clone.status == "exited" and name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    def test_recovery_checks_the_destination_again_after_writing_the_commit(self, docker, interrupted_move):
        name, original, clone, _, destination = interrupted_move
        record = proxy_tunnel._record_pair

        def record_as_gate_stops(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "committed":
                _gate(docker, destination).stop()

        with patch.object(proxy_tunnel, "_record_pair", record_as_gate_stops):
            assert proxy_tunnel.recover_moves(0) == []

        assert original.id in docker.by_id and docker.named(name) is clone
        assert proxy_tunnel._move_record(name)[-1] == "started-and-ready"

    def test_a_pending_source_check_stops_a_young_clone_after_worker_exit(self, docker, interrupted_move):
        name, original, clone, _, _ = interrupted_move
        clone.attrs["Created"] = datetime.now(UTC).isoformat()
        remove = original.remove

        def remove_as_worker_exits(**kwargs):
            remove(**kwargs)
            raise SystemExit("worker stopped after DELETE")

        with patch.object(original, "remove", remove_as_worker_exits), pytest.raises(SystemExit):
            proxy_tunnel.recover_moves(0)

        assert clone.status == "running" and name in proxy_tunnel.tripped_copies()
        _heartbeat()

        assert clone.status == "exited" and name in proxy_tunnel.held()

    def test_recovery_stops_the_clone_if_the_original_cannot_be_restored_after_a_trip(self, docker, interrupted_move):
        name, original, clone, source, _ = interrupted_move
        original.status = "dead"
        _tripped(_gate(docker, source))

        _heartbeat()

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert docker.named(name) is clone and clone.status == "exited"
        assert original.id in docker.by_id and proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_a_held_half_of_a_move_recovery_cannot_settle_is_stopped_by_the_heartbeat(self, docker, interrupted_move):
        # A trip held the copy while its move was half done, and the stop of
        # the clone failed. Recovery cannot settle the move (its record is in
        # conflict), so the beat reports the original aside and never pairs the
        # clone with its tunnel. The running clone is stopped all the same.
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._hold_for_trip(name)
        assert clone.status == "running" and destination.status == "running"
        conflict = proxy_tunnel.RecoveryConflict("the record names other containers")
        with patch.object(proxy_tunnel, "_settle_move", side_effect=conflict):
            _heartbeat()
        assert clone.status != "running"
        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original and original.status != "running"
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize("marker", ["HELD_MARKER", "TRIPPED_MARKER"])
    def test_recovery_stops_both_halves_when_the_hold_write_fails(self, docker, interrupted_move, marker):
        name, original, clone, source, _ = interrupted_move
        original.status = "running"
        _tripped(_gate(docker, source))
        write = proxy_tunnel._write_names

        def refuse_hold(path, names):
            if path == getattr(proxy_tunnel, marker):
                raise OSError("could not write the hold")
            return write(path, names)

        with (
            patch.object(proxy_tunnel, "_write_names", refuse_hold),
            proxy_tunnel._deploy_lock(3),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="could not write the hold"),
        ):
            proxy_tunnel._settle_move(docker, name, 0)
        assert clone.status == original.status == "exited"
        assert original.id in docker.by_id and clone.id in docker.by_id

    def test_recorded_trip_is_held_when_destination_inspection_fails(self, docker, interrupted_move):
        name, original, clone, _, destination = interrupted_move
        original.status = "running"
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="tripped")
        get = proxy_tunnel._get

        def unreadable(client, container):
            if container == destination.id:
                raise APIError("destination inspect failed")
            return get(client, container)

        with patch.object(proxy_tunnel, "_get", unreadable):
            assert proxy_tunnel.recover_moves(0) == []

        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert original.status == clone.status == "exited"
        assert proxy_tunnel._move_record(name)[-1] == "tripped"

    def test_recovers_an_unstarted_clone_with_a_missing_destination(self, docker, interrupted_move):
        name, original, clone, _, destination = interrupted_move
        clone.status = "created"
        clone.attrs["State"]["StartedAt"] = "0001-01-01T00:00:00Z"
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        destination.remove(force=True)

        assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]
        assert docker.named(name) is original and clone.id not in docker.by_id
        assert name not in proxy_tunnel.held() | proxy_tunnel.tripped_copies()

    def test_recovery_keeps_a_source_trip_during_the_final_record_write(self, docker, interrupted_move):
        name, original, clone, source, _ = interrupted_move
        record = proxy_tunnel._record_pair
        record(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")

        def record_as_the_source_trips(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                _tripped(_gate(docker, source))

        with patch.object(proxy_tunnel, "_record_pair", record_as_the_source_trips):
            _heartbeat()

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert docker.named(name) is original and original.status == "exited"
        assert clone.status == "exited" and clone.id not in docker.by_id
        assert proxy_tunnel._recorded_containers()[name] == original.id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_completed_recovery_keeps_the_move_record_if_the_clone_id_cannot_be_saved(self, docker, interrupted_move):
        name, original, clone, _, _ = interrupted_move
        write = proxy_tunnel._write_names

        def refuse_clone_id(path, names):
            if path == proxy_tunnel.CONTAINER_MARKER and f"{name}@{clone.id}" in names:
                raise OSError("could not save the clone ID")
            return write(path, names)

        with patch.object(proxy_tunnel, "_write_names", refuse_clone_id):
            proxy_tunnel.recover_moves(0)
        assert original.id not in docker.by_id
        assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        assert proxy_tunnel._recorded_containers()[name] == original.id

        assert proxy_tunnel.recover_moves(0) == [f"finished {name}"]
        assert proxy_tunnel._recorded_containers()[name] == clone.id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_recovery_keeps_the_original_if_the_gate_exits_during_the_final_inspect(self, docker, interrupted_move):
        _, original, clone, _, destination = interrupted_move
        gate = _gate(docker, destination)
        record = proxy_tunnel._record_pair
        reload_clone = clone.reload
        ready_recorded = False

        def record_ready(path, *ids, **kwargs):
            nonlocal ready_recorded
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                ready_recorded = True

        def gate_exits_on_inspect():
            reload_clone()
            if ready_recorded:
                gate.stop()

        with (
            patch.object(proxy_tunnel, "_record_pair", record_ready),
            patch.object(clone, "reload", gate_exits_on_inspect),
        ):
            assert proxy_tunnel.recover_moves(0) == []
        assert original.id in docker.by_id and gate.status == "exited"

    @pytest.mark.parametrize("running", [True, False])
    def test_recovery_restores_an_original_from_an_obsolete_destination(self, docker, interrupted_move, running):
        name, original, clone, _, destination = interrupted_move
        _made_by_an_older_worker(destination)
        if not running:
            destination.stop()
        starts = destination.starts
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id)

        assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]
        assert docker.named(name) is original and clone.id not in docker.by_id
        assert destination.starts == starts
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_recovery_rechecks_the_source_after_inspecting_its_gate(self, docker, interrupted_move):
        name, original, clone, source, _ = interrupted_move
        record, gate_of = proxy_tunnel._record_pair, proxy_tunnel._gate_of
        ready_recorded = False

        def record_ready(path, *ids, **kwargs):
            nonlocal ready_recorded
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                ready_recorded = True

        def trip_during_gate_lookup(client, tunnel):
            gate = gate_of(client, tunnel)
            if ready_recorded and tunnel is source:
                _tripped(source)
            return gate

        with (
            patch.object(proxy_tunnel, "_record_pair", record_ready),
            patch.object(proxy_tunnel, "_gate_of", trip_during_gate_lookup),
        ):
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]
        assert docker.named(name) is original and clone.id not in docker.by_id
        assert name in proxy_tunnel.tripped_copies()

    def test_recovery_rechecks_the_destination_after_inspecting_the_source(self, docker, interrupted_move):
        _, original, clone, source, destination = interrupted_move
        gate = _gate(docker, destination)
        record, get = proxy_tunnel._record_pair, proxy_tunnel._get
        ready_recorded = False

        def record_ready(path, *ids, **kwargs):
            nonlocal ready_recorded
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                ready_recorded = True

        def stop_gate_during_source_lookup(client, key):
            found = get(client, key)
            if ready_recorded and key == source.id:
                gate.stop()
            return found

        with (
            patch.object(proxy_tunnel, "_record_pair", record_ready),
            patch.object(proxy_tunnel, "_get", stop_gate_during_source_lookup),
        ):
            assert proxy_tunnel.recover_moves(0) == []
        assert original.id in docker.by_id and clone.id in docker.by_id
        assert gate.status == "exited"

    def test_recovery_stops_a_move_half_when_its_inspect_fails(self, docker, interrupted_move):
        name, original, clone, source, _ = interrupted_move
        original.status = "running"
        _tripped(_gate(docker, source))
        with (
            patch.object(clone, "reload", side_effect=requests.exceptions.ReadTimeout("inspect timed out")),
            proxy_tunnel._deploy_lock(3),
            pytest.raises(requests.exceptions.ReadTimeout, match="inspect timed out"),
        ):
            proxy_tunnel._settle_move(docker, name, 0)
        assert clone.status == original.status == "exited"

    def test_recovery_retries_the_saved_id_after_rolling_back_a_renamed_move(self, docker, interrupted_move):
        name, original, clone, source, _ = interrupted_move
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        proxy_tunnel._record_container(name, None)
        _tripped(_gate(docker, source))
        write = proxy_tunnel._write_names

        def refuse_original_id(path, names):
            if path == proxy_tunnel.CONTAINER_MARKER and f"{name}@{original.id}" in names:
                raise OSError("could not save the original ID")
            return write(path, names)

        with patch.object(proxy_tunnel, "_write_names", refuse_original_id):
            assert proxy_tunnel.recover_moves(0) == []
        assert docker.named(name) is original and clone.id not in docker.by_id
        assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

        assert proxy_tunnel.recover_moves(0) == [f"undid {name}"]
        assert proxy_tunnel._recorded_containers()[name] == original.id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    @pytest.mark.parametrize("phase", ["created", "renamed"])
    def test_recovery_finds_a_retained_record_after_a_rollback_removed_the_clone(self, docker, phase):
        _deploy("m1")
        name = proxy_tunnel.earner_name("m1", 3)
        original = docker.named(name)
        proxy_tunnel._record_container(name, None)
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, "f" * 64, phase=phase)

        assert proxy_tunnel.recover_moves(0) == [f"undid {name}"]
        assert proxy_tunnel._recorded_containers()[name] == original.id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    @pytest.mark.parametrize("phase", ["", "renamed"], ids=["legacy", "renamed"])
    def test_recovery_restarts_the_staged_destination_of_a_renamed_clone(self, docker, interrupted_move, phase):
        name, original, clone, _, destination = interrupted_move
        destination.rename(OWN_TUNNEL + proxy_tunnel.STAGED_SUFFIX)
        clone.stop()
        destination.stop()
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase=phase)

        assert proxy_tunnel.recover_moves(0) == []
        assert destination.status == "running" and original.id in docker.by_id
        assert clone.status == "exited"

        _heartbeat()

        assert docker.named(OWN_TUNNEL) is destination
        assert docker.named(name) is clone and clone.status == "running"
        assert original.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    @pytest.mark.parametrize("eventually_ready", [False, True])
    def test_recovery_gives_a_destination_time_to_prove_its_new_run(self, docker, interrupted_move, eventually_ready):
        name, original, clone, _, destination = interrupted_move
        clone.stop()
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        ready = docker.ready
        owner_wait = timedelta(seconds=proxy_tunnel.READY_TIMEOUT + 1)
        destination.attrs["State"]["StartedAt"] = (datetime.now(UTC) - owner_wait).isoformat()
        with patch.object(docker, "ready", lambda container: container is not destination and ready(container)):
            assert proxy_tunnel.recover_moves(0) == []
            assert docker.named(name) is clone and original.id in docker.by_id

        if eventually_ready:
            with patch(f"{__name__}._now", lambda: datetime.now(UTC).isoformat()):
                assert proxy_tunnel.recover_moves(0) == [f"removed {name}{proxy_tunnel.MOVING_SUFFIX}"]
            assert docker.named(name) is clone and clone.status == "running"
            assert original.id not in docker.by_id
        else:
            elapsed = timedelta(seconds=proxy_tunnel.STAGED_STALE_SECONDS + 1)
            destination.attrs["State"]["StartedAt"] = (datetime.now(UTC) - elapsed).isoformat()
            with patch.object(docker, "ready", lambda container: container is not destination and ready(container)):
                assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]
            assert docker.named(name) is original and clone.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    @pytest.mark.parametrize("exit_code", [1, 143, 255, proxy_tunnel.TRIP_EXIT])
    def test_repeated_destination_exits_are_bounded_by_the_move_age(self, docker, interrupted_move, exit_code):
        name, original, clone, _, destination = interrupted_move
        destination.rename(OWN_TUNNEL + proxy_tunnel.STAGED_SUFFIX)
        clone.stop()
        now = datetime.now(UTC)
        recent = now - timedelta(seconds=proxy_tunnel.READY_TIMEOUT + 1)
        clone.attrs["Created"] = recent.isoformat()
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")

        def exit_after_probe(code):
            destination.stop()
            destination.attrs["State"].update(StartedAt=recent.isoformat(), ExitCode=code)

        for _ in range(2):
            exit_after_probe(1)
            assert proxy_tunnel.recover_moves(0) == []
            assert destination.status == "running" and docker.named(name) is clone

        clone.attrs["Created"] = (now - timedelta(seconds=proxy_tunnel.STAGED_STALE_SECONDS + 1)).isoformat()
        exit_after_probe(exit_code)
        starts = destination.starts

        _heartbeat()

        if exit_code in (1, proxy_tunnel.TRIP_EXIT):
            assert destination.starts == starts and docker.named(name) is original
            assert clone.id not in docker.by_id
        else:
            assert destination.starts == starts + 1 and docker.named(name) is clone
            assert original.id in docker.by_id
        assert (name in proxy_tunnel.tripped_copies()) is (exit_code == proxy_tunnel.TRIP_EXIT)

    @staticmethod
    def _ready_goes_missing(destination, *, trips=True, exit_code=proxy_tunnel.TRIP_EXIT):
        """A destination run past its readiness wait whose /run/ready goes missing as recovery reads it. With
        ``trips`` cp-watch wrote /run/tripped first (the tunnel still runs). Its stop ends with ``exit_code``."""
        elapsed = timedelta(seconds=proxy_tunnel.STAGED_STALE_SECONDS + 1)
        destination.attrs["State"]["StartedAt"] = (datetime.now(UTC) - elapsed).isoformat()
        exec_run, stop = destination.exec_run, destination.stop
        seen = {"missing": False}

        def ready_goes_missing(cmd, demux=False):
            if cmd == ["cat", "/run/ready"]:
                seen["missing"] = True
                if trips:
                    destination.files["/run/tripped"] = ""
            return (1, b"") if seen["missing"] and cmd == ["cat", "/run/ready"] else exec_run(cmd, demux=demux)

        def stop_ends_with(timeout=None):
            stop(timeout=timeout)
            destination.attrs["State"]["ExitCode"] = exit_code

        return (
            patch.object(destination, "exec_run", ready_goes_missing),
            patch.object(destination, "stop", stop_ends_with),
            seen,
        )

    def _settle_past_readiness(self, docker, interrupted_move, **kwargs):
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        reads, stops, seen = self._ready_goes_missing(destination, **kwargs)
        with reads, stops:
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]
        # Control: the readiness timeout settled the move as before; the clone and its record are gone.
        assert seen["missing"] and docker.named(name) is original and clone.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        assert destination.status != "running"
        return name, original, destination

    @pytest.mark.parametrize("exit_code", [proxy_tunnel.TRIP_EXIT, 137], ids=["trip-exit", "killed"])
    def test_readiness_timeout_keeps_a_destination_trip_docker_has_not_reported_yet(
        self, docker, interrupted_move, exit_code
    ):
        """cp-watch writes /run/tripped and removes /run/ready first, and only then stops the tunnel: Docker
        reports exit 86 a few seconds later. Recovery that reads the missing /run/ready in between sees a
        destination run that never got ready. It must learn about the trip before it drops the clone that
        ran behind that tunnel, or the restored original runs again with no watchdog hold. A tunnel whose
        entrypoint was killed (137) at the stop never gets to exit 86: the file it wrote is the record."""
        name, original, destination = self._settle_past_readiness(docker, interrupted_move, exit_code=exit_code)

        for _ in range(2):
            _heartbeat()

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert docker.named(name) is original and original.status != "running"

    @pytest.mark.parametrize("exit_code", [proxy_tunnel.TRIP_EXIT, 137], ids=["trip-exit", "killed"])
    def test_readiness_timeout_holds_every_copy_that_ran_behind_the_trip(self, docker, interrupted_move, exit_code):
        """Another copy that finished its move into the same tunnel ran behind the trip too. A stop that killed
        the tunnel leaves no exit 86 for the heartbeat to hold it by: recovery holds it from the trip file."""
        name, original, clone, _, destination = interrupted_move
        other = docker.containers.create(
            name=proxy_tunnel.earner_name("m2", 3),
            labels=dict(clone.labels),
            network_mode=f"container:{destination.id}",
        )
        other.start()

        self._settle_past_readiness(docker, interrupted_move, exit_code=exit_code)

        assert {name, other.name} <= proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert other.status != "running"
        for _ in range(2):
            _heartbeat()
        assert other.status != "running"

    @staticmethod
    def _second_copy(docker, clone, destination):
        other = docker.containers.create(
            name=proxy_tunnel.earner_name("m2", 3),
            labels=dict(clone.labels),
            network_mode=f"container:{destination.id}",
        )
        other.start()
        return other

    @pytest.mark.parametrize("stop_ends", ["the worker exits", "Docker refuses"], ids=["worker-exits", "stop-refused"])
    def test_a_trip_file_read_holds_every_copy_before_the_tunnel_stops(self, docker, interrupted_move, stop_ends):
        """The trip file is the only record once a stop kills the tunnel (no exit 86). The holds go to disk
        before the stop: a worker that exits during it, or a stop Docker refuses, keeps them all."""
        name, original, clone, _, destination = interrupted_move
        other = self._second_copy(docker, clone, destination)
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        reads, _, _ = self._ready_goes_missing(destination)
        if stop_ends == "the worker exits":
            stop, ending = SystemExit("worker exits"), pytest.raises(SystemExit)
        else:
            stop, ending = APIError("500 Server Error: stop timed out"), contextlib.nullcontext()

        with reads, patch.object(destination, "stop", side_effect=stop), ending:
            proxy_tunnel.recover_moves(0)

        assert {name, other.name} <= proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert other.status != "running"

    def test_a_failed_hold_of_the_moving_copy_still_holds_the_others(self, docker, interrupted_move):
        name, original, clone, _, destination = interrupted_move
        other = self._second_copy(docker, clone, destination)

        with (
            patch.object(proxy_tunnel, "_hold_move_for_trip", side_effect=OSError("disk refused the write")),
            contextlib.suppress(Exception),
        ):
            self._settle_past_readiness(docker, interrupted_move)

        assert other.name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert other.status != "running"

    def test_readiness_timeout_holds_the_copy_when_the_gate_is_gone_before_the_stop(self, docker, interrupted_move):
        """The gate goes between the readiness read and the stop. Its /run/tripped was never read: held."""
        name, original, clone, _, destination = interrupted_move
        gate = _gate(docker, destination)
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        reads, stops, _ = self._ready_goes_missing(destination, trips=False, exit_code=0)
        with reads, stops:
            ready_read = destination.exec_run

            def and_the_gate_goes(cmd, demux=False):
                out = ready_read(cmd, demux=demux)
                if cmd == ["cat", "/run/ready"] and gate.id in docker.by_id:
                    gate.remove(force=True)
                return out

            with patch.object(destination, "exec_run", and_the_gate_goes):
                proxy_tunnel.recover_moves(0)

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    def test_readiness_timeout_holds_the_copy_when_the_gate_was_killed_before_its_read(self, docker, interrupted_move):
        """The gate is killed (137) before its /run/tripped is read: that file is gone, never read clean. Held."""
        name, original, clone, _, destination = interrupted_move
        gate = _gate(docker, destination)
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        reads, stops, _ = self._ready_goes_missing(destination, trips=False, exit_code=0)
        with reads, stops:
            ready_read = destination.exec_run

            def and_the_gate_is_killed(cmd, demux=False):
                out = ready_read(cmd, demux=demux)
                if cmd == ["cat", "/run/ready"] and gate.status == "running":
                    gate.stop()
                    gate.attrs["State"]["ExitCode"] = 137
                return out

            with patch.object(destination, "exec_run", and_the_gate_is_killed):
                proxy_tunnel.recover_moves(0)

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    def test_readiness_timeout_holds_the_copy_when_the_gate_pauses_after_its_read(self, docker, interrupted_move):
        """The gate reads clean, then is paused: the stop skips it and it shows no exit. Not known: held."""
        name, original, clone, _, destination = interrupted_move
        gate = _gate(docker, destination)
        reads = gate.exec_run

        def pause_after_the_read(cmd, demux=False):
            out = reads(cmd, demux=demux)
            if cmd[:2] == ["test", "-e"]:
                gate.status = "paused"
            return out

        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        ready, stops, _ = self._ready_goes_missing(destination, trips=False, exit_code=0)
        with ready, stops, patch.object(gate, "exec_run", pause_after_the_read):
            proxy_tunnel.recover_moves(0)

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    def test_readiness_timeout_with_no_trip_holds_no_copy_when_the_stop_kills_the_gate(self, docker, interrupted_move):
        """Both sidecars read clean before recovery's own stop, which has to kill the gate (137). That kill is
        no trip: the rollback keeps that read rather than reading a gate it just killed."""
        destination = interrupted_move[-1]
        gate = _gate(docker, destination)
        stop = gate.stop

        def killed(timeout=None):
            stop(timeout=timeout)
            gate.attrs["State"]["ExitCode"] = 137

        with patch.object(gate, "stop", killed):
            self._settle_past_readiness(docker, interrupted_move, trips=False, exit_code=0)

        assert gate.attrs["State"]["ExitCode"] == 137
        assert not proxy_tunnel.held() and not proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize("exit_code", [0, 137], ids=["clean", "killed"])
    def test_readiness_timeout_with_no_trip_holds_no_copy(self, docker, interrupted_move, exit_code):
        """A run that never got ready and wrote no /run/tripped is not a trip, even when its stop killed it."""
        name, original, _ = self._settle_past_readiness(docker, interrupted_move, trips=False, exit_code=exit_code)

        assert not proxy_tunnel.held() and not proxy_tunnel.tripped_copies()

    def test_readiness_timeout_holds_a_copy_when_the_trip_file_cannot_be_read(self, docker, interrupted_move):
        """Not knowing whether the tunnel tripped is not "no trip": the copy that ran behind it is held."""
        name, original, clone, _, destination = interrupted_move
        reads = destination.exec_run

        def trip_file_unreadable(cmd, demux=False):
            if cmd[:2] == ["test", "-e"]:
                raise APIError("500 Server Error: exec timed out")
            return reads(cmd, demux=demux)

        with patch.object(destination, "exec_run", trip_file_unreadable):
            self._settle_past_readiness(docker, interrupted_move, trips=False, exit_code=0)

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize("trip", ["file", "unreadable", "none"])
    def test_a_held_copy_keeps_a_destination_trip_docker_has_not_reported_yet(self, docker, interrupted_move, trip):
        """A held copy skips the readiness check, but its clone ran behind the destination all the same. A trip
        cp-watch wrote there before Docker reports the exit 86 holds the copy as the watchdog's before recovery
        drops the clone, or the cap's start (nobody's Start) would run the restored original again. A trip
        file that cannot be read is not ruled out."""
        name, original, clone, _, destination = interrupted_move
        # The cap stopped the copy while its move was half done: held, but not by the watchdog.
        proxy_tunnel._set_held(name, True, strict=True)
        reads = destination.exec_run
        if trip == "file":
            destination.files["/run/tripped"] = ""

        def trip_file_unreadable(cmd, demux=False):
            if cmd[:2] == ["test", "-e"]:
                raise APIError("500 Server Error: exec timed out")
            return reads(cmd, demux=demux)

        with patch.object(destination, "exec_run", trip_file_unreadable if trip == "unreadable" else reads):
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]
        trips = trip != "none"

        assert docker.named(name) is original and clone.id not in docker.by_id
        assert name in proxy_tunnel.held()
        assert (name in proxy_tunnel.tripped_copies()) is trips
        if trips:
            with pytest.raises(proxy_tunnel.TunnelTripped):
                proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)

    def test_a_trip_file_that_stays_unreadable_holds_the_copy_and_never_stalls_recovery(self, docker, interrupted_move):
        """A copy nobody held, whose dead clone recovery drops, behind a destination whose trip file never reads.
        Not knowing is no "no trip": the copy is held as the watchdog's, and the move is settled on this pass
        rather than wait for a read that may never come (which would refuse the owner's Start for good)."""
        name, original, clone, _, destination = interrupted_move
        clone.status = "dead"  # recovery cannot finish the move with it
        reads = destination.exec_run

        def unreadable(cmd, demux=False):
            if cmd[:2] == ["test", "-e"]:
                raise APIError("500 Server Error: exec timed out")
            return reads(cmd, demux=demux)

        with patch.object(destination, "exec_run", unreadable):
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        proxy_tunnel.start("bitping", 3, None, None)  # the owner's Start is not refused
        assert name not in proxy_tunnel.held()

    def test_recovery_reads_a_trip_written_while_it_stops_the_rejected_clone(self, docker, interrupted_move):
        """The clone is stopped before the trip is read: a trip cp-watch writes while it stops is still seen."""
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._set_held(name, True, strict=True)
        stop = clone.stop

        def trips_while_stopping(*args, **kwargs):
            destination.files["/run/tripped"] = ""
            return stop(*args, **kwargs)

        with patch.object(clone, "stop", trips_while_stopping):
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    def test_recovery_holds_no_copy_for_a_destination_exit_86_its_clone_never_ran_behind(
        self, docker, interrupted_move
    ):
        """An exit 86 of the destination concerns the copies that ran in it. A clone Docker never started did not."""
        name, original, clone, _, destination = interrupted_move
        clone.stop()
        clone.status, clone.attrs["State"]["StartedAt"] = "created", ""
        destination.stop()
        destination.attrs["State"]["ExitCode"] = proxy_tunnel.TRIP_EXIT

        proxy_tunnel.recover_moves(0)

        assert name not in proxy_tunnel.tripped_copies()

    def _live_move(self, docker, *, cap=True, trip="file", fail="readiness"):
        """A start that moves bitping 3 to a new tunnel and fails after its clone started there. ``trip`` is the
        sign the new tunnel shows of a trip ("file": cp-watch wrote /run/tripped, no exit 86 yet; "unreadable":
        that file cannot be read; "stop": written while the clone stops; "stop-refused": written during
        the second stop after Docker refuses the first; "stop-reply-lost": clean when Docker stops the clone
        but cannot reply; "none"). ``fail`` is where the move
        fails: "readiness" (its last check) or "start" (the clone's start). The copy's name, its original and
        the error raised."""
        _deploy_isolated()
        source = docker.named(OWN_TUNNEL)
        source.attrs["HostConfig"]["Dns"] = None  # an old resolver: a Start moves it
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        carry, started = proxy_tunnel._carry_redeploy, proxy_tunnel._started_or_raise

        def show_trip(clone):
            destination = docker.by_id[proxy_tunnel._tunnel_id_of(clone)]
            if trip == "file":
                destination.files["/run/tripped"] = ""
                docker.broken_auth.add(destination.files.get("proxy_auth", ""))  # and removed /run/ready
            elif trip == "unreadable":
                reads = destination.exec_run

                def unreadable(cmd, demux=False):
                    if cmd[:2] == ["test", "-e"]:
                        raise APIError("500 Server Error: exec timed out")
                    return reads(cmd, demux=demux)

                destination.exec_run = unreadable
            elif trip in ("stop", "stop-refused", "stop-reply-lost"):
                stop = clone.stop
                refuse_first = iter([trip == "stop-refused"])

                def trips_while_stopping(*args, **kwargs):
                    if trip == "stop-reply-lost":
                        stop(*args, **kwargs)
                        raise APIError("Docker stop reply timed out")
                    if next(refuse_first, False):
                        assert clone.status == "running"
                        raise APIError("Docker refused the first stop")
                    destination.files["/run/tripped"] = ""
                    return stop(*args, **kwargs)

                clone.stop = trips_while_stopping
            return destination

        def readiness_fails(client, copy_name, *args, **kwargs):
            result = carry(client, copy_name, *args, **kwargs)
            destination = show_trip(docker.named(copy_name))
            docker.broken_auth.add(destination.files.get("proxy_auth", ""))
            return result

        def start_fails(clone, *args, **kwargs):
            started(clone, *args, **kwargs)
            show_trip(clone)
            raise proxy_tunnel.ProxyTunnelError("the clone did not get ready")

        patched = (
            patch.object(proxy_tunnel, "_carry_redeploy", readiness_fails)
            if fail == "readiness"
            else patch.object(proxy_tunnel, "_started_or_raise", start_fails)
        )
        with patched, pytest.raises(proxy_tunnel.ProxyTunnelError) as raised:
            proxy_tunnel.start("bitping", 3, None, None, unless_tripped=cap)
        return name, original, raised.value

    @pytest.mark.parametrize("cap", [True, False], ids=["cap", "owner"])
    def test_a_live_move_whose_destination_trips_after_its_clone_ran_holds_the_copy(self, docker, cap):
        """A start moves a copy; its clone starts in the new tunnel, which then trips (cp-watch wrote
        /run/tripped and removed /run/ready; no exit 86 yet). The move fails its last readiness check and is
        undone. The copy ran behind the trip: it is held as the watchdog's and not started again, whoever
        started it, and the start says why."""
        name, original, error = self._live_move(docker, cap=cap)

        assert isinstance(error, proxy_tunnel.TunnelTripped)
        assert docker.named(name) is original
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert original.status != "running"
        _heartbeat()
        assert original.status != "running"

    @pytest.mark.parametrize("fail", ["readiness", "start"])
    @pytest.mark.parametrize("trip", ["file", "unreadable", "stop"])
    def test_a_live_move_holds_its_copy_on_any_sign_of_a_trip(self, docker, trip, fail):
        name, original, error = self._live_move(docker, trip=trip, fail=fail)

        assert isinstance(error, proxy_tunnel.TunnelTripped)
        assert docker.named(name) is original and original.status != "running"
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    @pytest.mark.parametrize("fail", ["readiness", "start"])
    @pytest.mark.parametrize("trip", ["none", "stop-reply-lost"])
    def test_a_live_move_undone_with_no_trip_leaves_no_move_record(self, docker, fail, trip):
        name, original, error = self._live_move(docker, trip=trip, fail=fail)

        assert not isinstance(error, proxy_tunnel.TunnelTripped)
        assert docker.named(name) is original
        assert name not in proxy_tunnel.tripped_copies()
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_live_rollback_holds_the_copy_when_docker_refuses_the_first_stop(self, docker):
        name, original, error = self._live_move(docker, trip="stop-refused", fail="start")

        assert isinstance(error, proxy_tunnel.TunnelTripped)
        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize("fail", ["readiness", "start"])
    def test_a_live_move_whose_trip_hold_cannot_be_written_is_left_for_recovery(self, docker, fail):
        """The hold of a copy that ran behind a trip fails to write: the move is not undone (that would give the
        cap an original to start), but left for recovery, which holds the copy before anything goes."""
        refused = proxy_tunnel.ProxyTunnelError("disk refused the write")
        with patch.object(proxy_tunnel, "_hold_for_trip", side_effect=refused):
            name, original, error = self._live_move(docker, trip="file", fail=fail)

        assert isinstance(error, proxy_tunnel.TunnelTripped)
        assert all(c.status != "running" for c in docker.by_id.values() if name in c.name)
        assert [r.split("@")[0] for r in proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)] == [name]
        with pytest.raises(proxy_tunnel.ProxyTunnelError):
            proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)
        assert original.status != "running"

        proxy_tunnel.recover_moves(0)

        # Settled either way (the clone may keep the copy), held as the watchdog's.
        assert docker.named(name).status != "running"
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)

    def _gate_trip_with_a_refused_hold(self, docker, *, stop_refused=False):
        _deploy_isolated()
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        write = proxy_tunnel._write_names
        stop_error = APIError("Docker refused this stop")

        def reject_after_the_gate_trip(client, copy_name, old_id, clone_id):
            clone = docker.by_id[clone_id]
            destination = docker.by_id[proxy_tunnel._tunnel_id_of(clone)]
            _gate(docker, destination).files["/run/tripped"] = ""
            if stop_refused:
                clone.stop = MagicMock(side_effect=stop_error)
            raise proxy_tunnel.ProxyTunnelError("could not carry the redeploy record")

        def refuse_held_marker(path, names):
            if path == proxy_tunnel.HELD_MARKER:
                raise OSError("could not write the hold")
            return write(path, names)

        with (
            patch.object(proxy_tunnel, "_carry_redeploy", reject_after_the_gate_trip),
            patch.object(proxy_tunnel, "_write_names", refuse_held_marker),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)
        clone = docker.named(name)
        assert clone is not original
        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original
        # Nothing on disk says it is held (a hold kept in memory may say so).
        assert name not in proxy_tunnel._read_names(proxy_tunnel.HELD_MARKER)
        assert name not in proxy_tunnel._read_names(proxy_tunnel.TRIPPED_MARKER)
        assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        return name, original, clone

    def test_recovery_never_restarts_a_clone_whose_trip_hold_the_live_move_could_not_write(self, docker):
        """The gate wrote /run/tripped (still running), the live move stopped the clone and could not write the
        hold, and left the move to recovery: which holds and undoes it, never starts the clone again."""
        name, original, clone = self._gate_trip_with_a_refused_hold(docker)
        assert clone.status == "exited"
        starts = clone.starts

        proxy_tunnel.recover_moves(0)

        observed = (clone.starts, docker.named(name) is original, name in proxy_tunnel.tripped_copies())
        assert observed == (starts, True, True)
        assert original.status == "exited" and name in proxy_tunnel.held()
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_recovery_reads_no_trip_as_final_for_a_clone_docker_did_not_stop(self, docker, interrupted_move):
        """The first stop fails, so a trip can still reach the clone (here, as its removal kills it)."""
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._set_held(name, True, strict=True)
        gate = _gate(docker, destination)
        stop = clone.stop
        calls = 0

        def trip_on_second_stop(timeout=None):
            nonlocal calls
            calls += 1
            if calls == 1:
                raise APIError("Docker refused the first stop")
            assert clone.status == "running"
            gate.files["/run/tripped"] = ""
            stop(timeout=timeout)

        with patch.object(clone, "stop", trip_on_second_stop):
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    def test_recovery_holds_a_copy_whose_gate_is_gone(self, docker, interrupted_move):
        """A gate gone took its /run (and any /run/tripped) with it: a trip is not ruled out."""
        evidence = "missing"
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._set_held(name, True, strict=True)
        gate = _gate(docker, destination)
        stop = clone.stop

        def lose_gate_trip_during_stop(timeout=None):
            gate.files["/run/tripped"] = ""
            if evidence == "missing":
                gate.remove(force=True)
            else:
                gate.stop()
                gate.attrs["State"]["ExitCode"] = 137
                gate.files.pop("/run/tripped")
            stop(timeout=timeout)

        with patch.object(clone, "stop", lose_gate_trip_during_stop):
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and original.status == "exited"
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)

    def test_a_hold_the_live_move_could_not_write_is_owed_by_its_move_record(self, docker):
        """The hold of a copy whose clone ran behind a trip fails to write. The move record says so: recovery
        holds the copy first and never starts the clone, even once the trip it read is gone (here the gate's
        /run/tripped, as after a worker restart that took the hold kept in memory, if any, with it)."""
        name, original, clone = self._gate_trip_with_a_refused_hold(docker)
        assert [r.rsplit("@", 1)[-1] for r in proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)] == ["tripped"]
        destination = docker.by_id[proxy_tunnel._tunnel_id_of(clone)]
        _gate(docker, destination).files.pop("/run/tripped")
        getattr(proxy_tunnel, "_trips_unrecorded", set()).clear()
        starts = clone.starts

        proxy_tunnel.recover_moves(0)

        assert clone.starts == starts and docker.named(name) is original and original.status != "running"
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    @pytest.mark.parametrize("state", ["held", "renamed", "committed"])
    def test_recovery_holds_a_copy_whose_destination_is_gone(self, docker, interrupted_move, state):
        """A clone that ran in a tunnel Docker no longer has: whether that tunnel tripped is not known."""
        name, original, clone, _, destination = interrupted_move
        if state == "held":
            proxy_tunnel._set_held(name, True, strict=True)
        else:
            proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase=state)
        gate = _gate(docker, destination)
        destination.remove(force=True)
        gate.remove(force=True)

        recovered = proxy_tunnel.recover_moves(0)

        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        if state == "committed":
            assert recovered == [f"removed {name}{proxy_tunnel.MOVING_SUFFIX}"]
            assert docker.named(name) is clone and clone.status == "exited"
            assert original.id not in docker.by_id
        else:
            assert recovered == [f"restored {name}"]
            assert docker.named(name) is original and original.status == "exited"
            assert clone.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_existing_invalid_destination_still_conflicts(self, docker, interrupted_move):
        name, original, clone, _, destination = interrupted_move
        del destination.labels[LABEL_ROLE]
        conflicts = {}

        assert proxy_tunnel.recover_moves(0, conflicts=conflicts) == []

        assert name in conflicts
        assert docker.named(name) is clone
        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original
        assert name not in proxy_tunnel.held()

    @pytest.mark.parametrize("trip", ["file", "unreadable", "during-stop", "clean"])
    def test_held_committed_move_checks_gate_before_retiring_original(self, docker, interrupted_move, trip):
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="committed")
        proxy_tunnel._set_held(name, True, strict=True)
        gate = _gate(docker, destination)
        stop = gate.stop
        if trip == "file":
            gate.files["/run/tripped"] = ""
        elif trip == "unreadable":
            gate.exec_run = MagicMock(side_effect=APIError("could not read the watchdog file"))

        def stop_gate(timeout=None):
            if trip in ("file", "unreadable"):
                assert name in proxy_tunnel.tripped_copies(), "record the trip before losing the file"
                gate.files.pop("/run/tripped", None)
            stop(timeout=timeout)
            if trip != "clean":
                gate.attrs["State"]["ExitCode"] = 137

        with patch.object(gate, "stop", stop_gate):
            assert proxy_tunnel.recover_moves(0) == [f"removed {name}{proxy_tunnel.MOVING_SUFFIX}"]

        assert docker.named(name) is clone and clone.status == "exited"
        assert original.id not in docker.by_id and gate.status == "exited"
        assert (name in proxy_tunnel.tripped_copies()) == (trip != "clean")

    @pytest.mark.parametrize("exit_code", [0, 137], ids=["clean", "killed"])
    def test_held_committed_move_checks_inner_exit_after_stop(self, docker, interrupted_move, exit_code):
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="committed")
        proxy_tunnel._set_held(name, True, strict=True)
        destination.labels.pop(proxy_tunnel.LABEL_GATE)
        stop = destination.stop

        def stop_inner(timeout=None):
            stop(timeout=timeout)
            destination.attrs["State"]["ExitCode"] = exit_code

        with patch.object(destination, "stop", stop_inner):
            assert proxy_tunnel.recover_moves(0) == [f"removed {name}{proxy_tunnel.MOVING_SUFFIX}"]

        assert docker.named(name) is clone and original.id not in docker.by_id
        assert (name in proxy_tunnel.tripped_copies()) is bool(exit_code)

    def test_tripped_record_retries_saving_the_restored_original(self, docker):
        name, original, clone = self._gate_trip_with_a_refused_hold(docker)

        with patch.object(proxy_tunnel, "_saved_container", return_value=False):
            assert proxy_tunnel.recover_moves(0) == []
        assert docker.named(name) is original and clone.id not in docker.by_id
        assert proxy_tunnel._move_record(name)[-1] == "tripped"

        assert proxy_tunnel.recover_moves(0) == [f"undid {name}"]
        assert proxy_tunnel._recorded_containers()[name] == original.id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_recovery_never_restarts_a_clone_whose_gate_is_gone(self, docker, interrupted_move):
        """The destination runs but its gate is gone, with its /run/tripped: restarting both with a new gate
        would run the clone again behind a trip nobody ruled out. The copy is held and the move undone."""
        name, original, clone, _, destination = interrupted_move
        _gate(docker, destination).remove(force=True)
        starts = clone.starts

        proxy_tunnel.recover_moves(0)

        assert clone.starts == starts
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    def test_a_committed_move_whose_destination_tripped_is_held_in_the_same_pass(self, docker, interrupted_move):
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="committed")
        destination.files["/run/tripped"] = ""

        proxy_tunnel.recover_moves(0)

        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    def test_readiness_timeout_holds_a_copy_when_the_tunnel_does_not_stop(self, docker, interrupted_move):
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        reads, _, _ = self._ready_goes_missing(destination, trips=False)

        with reads, patch.object(destination, "stop", side_effect=APIError("500 Server Error: stop timed out")):
            proxy_tunnel.recover_moves(0)

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    def test_readiness_timeout_skips_a_run_that_is_ready_on_the_second_read(self, docker, interrupted_move):
        """cat exits 1 for a read it could not make too: a run ready on the next read keeps its clone."""
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        elapsed = timedelta(seconds=proxy_tunnel.STAGED_STALE_SECONDS + 1)
        destination.attrs["State"]["StartedAt"] = (datetime.now(UTC) - elapsed).isoformat()
        reads, first = destination.exec_run, {"done": False}

        def missing_once(cmd, demux=False):
            if cmd == ["cat", "/run/ready"] and not first["done"]:
                first["done"] = True
                return 1, b""
            return reads(cmd, demux=demux)

        with patch.object(destination, "exec_run", missing_once):
            assert proxy_tunnel.recover_moves(0) == []

        assert first["done"] and destination.status == "running" and docker.named(name) is clone
        assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_readiness_timeout_holds_no_copy_for_a_clone_that_never_started(self, docker, interrupted_move):
        """The hold is for a copy that ran behind the tripped tunnel. A clone Docker never started did not."""
        name, original, clone, _, destination = interrupted_move
        clone.stop()
        clone.status, clone.attrs["State"]["StartedAt"] = "created", ""

        self._settle_past_readiness(docker, interrupted_move)

        assert name not in proxy_tunnel.held() and name not in proxy_tunnel.tripped_copies()

    def test_recovery_keeps_both_halves_when_destination_readiness_cannot_be_read(self, docker, interrupted_move):
        name, original, clone, _, destination = interrupted_move
        clone.stop()
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="renamed")
        _tunnel_exec_fails(destination)

        assert proxy_tunnel.recover_moves(0) == []
        assert docker.named(name) is clone and original.id in docker.by_id
        assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_readiness_timeout_keeps_a_clone_saved_by_an_older_worker(self, docker, interrupted_move):
        name, original, clone, _, destination = interrupted_move
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id)
        proxy_tunnel._record_container(name, clone.id)
        ready = docker.ready

        with patch.object(docker, "ready", lambda container: container is not destination and ready(container)):
            assert proxy_tunnel.recover_moves(0) == []

        assert docker.named(name) is clone and original.id in docker.by_id
        assert proxy_tunnel._recorded_containers()[name] == clone.id

    def test_recovery_restarts_a_running_inner_whose_gate_is_down(self, docker, interrupted_move):
        name, original, clone, _, destination = interrupted_move
        old_gate = _gate(docker, destination)
        old_gate.stop()
        starts = destination.starts
        assert destination.status == "running" and old_gate.status == "exited"

        with proxy_tunnel._deploy_lock(3):
            _heartbeat()
        assert destination.starts == starts and original.id in docker.by_id

        for _ in range(3):
            _heartbeat()

        gate = _gate(docker, destination)
        assert gate is not old_gate and gate.status == "running"
        assert destination.status == "running" and destination.starts == starts + 1
        assert docker.named(name) is clone and clone.status == "running"
        assert original.id not in docker.by_id
        assert name not in proxy_tunnel.held() and name not in proxy_tunnel.tripped_copies()
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)


class TestEmptyPromotedDestination:
    @pytest.fixture
    def empty_promoted(self, docker):
        _deploy_isolated()
        source = docker.named(OWN_TUNNEL)
        source.attrs["HostConfig"]["Dns"] = None
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        with patch.object(proxy_tunnel, "_move_members", side_effect=SystemExit), pytest.raises(SystemExit):
            proxy_tunnel.start("bitping", 3, None, None)
        destination = docker.named(OWN_TUNNEL)
        assert destination is not source and not proxy_tunnel._members(docker, destination)
        assert docker.named(name) is original and proxy_tunnel._tunnel_id_of(original) == source.id
        return name, original, source, destination

    def test_heartbeat_restarts_the_empty_promoted_inner_when_its_gate_exited(self, docker, empty_promoted):
        name, original, _, destination = empty_promoted
        gate = _gate(docker, destination)
        gate.stop()
        starts = destination.starts
        assert destination.status == "running" and gate.status == "exited"

        _heartbeat()

        assert destination.starts == starts + 1 and destination.status == "running"
        assert _gate(docker, destination) is not gate
        clone = docker.named(name)
        assert clone is not original and clone.status == "running"
        assert proxy_tunnel._tunnel_id_of(clone) == destination.id
        assert not proxy_tunnel.held() and not proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize("during", ["inner stop", "gate stop"])
    def test_heartbeat_preserves_a_gate_trip_during_promoted_tunnel_recovery(self, docker, empty_promoted, during):
        name, original, _, destination = empty_promoted
        gate = _gate(docker, destination)
        gate.stop()
        stopping = destination if during == "inner stop" else gate
        stop = stopping.stop

        def stop_as_the_gate_trips(*args, **kwargs):
            stop(*args, **kwargs)
            _tripped(gate)

        with patch.object(stopping, "stop", stop_as_the_gate_trips):
            _heartbeat()

        assert destination.status == "exited"
        assert _gate(docker, destination) is gate and proxy_tunnel.tripped(docker, destination)
        assert docker.named(name) is original

    @pytest.mark.parametrize("failure", ["watchdog", "exited", "stop refused"])
    @pytest.mark.parametrize("owner_retry", [False, True], ids=["heartbeat", "owner"])
    def test_recovery_cleans_up_a_failed_new_gate_only_if_it_did_not_trip(
        self, docker, empty_promoted, failure, owner_retry
    ):
        name, original, _, destination = empty_promoted
        previous = _gate(docker, destination)
        if owner_retry:
            _tripped(previous)
        else:
            previous.stop()
        wait = proxy_tunnel._wait_ready

        def stop_before_ready(container):
            if container.name == previous.name:
                if failure == "watchdog":
                    _tripped(container)
                elif failure == "stop refused":
                    container.stop = MagicMock(side_effect=APIError("gate stop refused"))
                    raise proxy_tunnel.ProxyTunnelError("gate did not become ready")
                else:
                    container.stop()
            return wait(container)

        with patch.object(proxy_tunnel, "_wait_ready", stop_before_ready):
            if owner_retry:
                with pytest.raises(proxy_tunnel.ProxyTunnelError):
                    proxy_tunnel.start("bitping", 3, None, None)
            else:
                _heartbeat()

        assert destination.status == "exited" and docker.named(name) is original
        if failure == "watchdog":
            replacement = _gate(docker, destination)
            assert replacement is not previous and proxy_tunnel.tripped(docker, destination)
            proxy_tunnel._replace_failed.clear()
            _heartbeat()
            assert _gate(docker, destination) is replacement and docker.named(name) is original
        elif failure == "stop refused":
            gate = _gate(docker, destination)
            assert gate.status == "running" and proxy_tunnel._failed_gates[destination.id] == gate.id
        else:
            assert _gate(docker, destination) is None

    @pytest.mark.parametrize("part", ["inner", "gate"])
    @pytest.mark.parametrize("settings", [None, _socks()], ids=["saved", "sent"])
    def test_only_the_owner_restarts_a_tripped_empty_promoted_destination(self, docker, empty_promoted, part, settings):
        name, original, _, destination = empty_promoted
        _tripped(destination if part == "inner" else _gate(docker, destination))
        starts = destination.starts
        _heartbeat()
        refusal = proxy_tunnel.TunnelTripped if settings is not None else proxy_tunnel.ProxyTunnelError
        with pytest.raises(refusal):
            proxy_tunnel.start("bitping", 3, settings, None, unless_tripped=True)
        assert destination.starts == starts and proxy_tunnel.tripped(docker, destination)
        assert docker.named(name) is original

        proxy_tunnel.start("bitping", 3, settings, None)

        assert destination.starts == starts + 1 and not proxy_tunnel.tripped(docker, destination)
        clone = docker.named(name)
        assert clone is not original and clone.status == "running"
        assert proxy_tunnel._tunnel_id_of(clone) == destination.id

    def test_cap_preserves_a_destination_gate_that_trips_during_restart(self, docker, empty_promoted):
        name, original, _, destination = empty_promoted
        gate = _gate(docker, destination)
        gate.stop()
        stop = gate.stop

        def trip_during_stop(*args, **kwargs):
            stop(*args, **kwargs)
            _tripped(gate)

        with patch.object(gate, "stop", trip_during_stop), pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, _socks(), unless_tripped=True)

        assert docker.named(name) is original and destination.status == "exited"
        assert _gate(docker, destination) is gate and proxy_tunnel.tripped(docker, destination)

    def test_recovery_refuses_to_start_when_the_saved_proxy_host_cannot_be_read(self, docker, empty_promoted):
        name, original, _, destination = empty_promoted
        gate = _gate(docker, destination)
        gate.stop()
        starts = destination.starts
        get_archive = destination.get_archive
        reads = 0

        def fail_first_host_read(path):
            nonlocal reads
            if path.endswith("/proxy_host"):
                reads += 1
                if reads == 1:
                    raise APIError("proxy host read refused")
            return get_archive(path)

        with patch.object(destination, "get_archive", fail_first_host_read):
            _heartbeat()

        assert reads == 1 and destination.starts == starts
        assert _gate(docker, destination) is gate and docker.named(name) is original

    def test_retrying_an_inner_trip_preserves_a_gate_trip_during_stop(self, docker, empty_promoted):
        name, original, _, destination = empty_promoted
        _tripped(destination)
        gate = _gate(docker, destination)
        stop = gate.stop

        def trip_during_stop(*args, **kwargs):
            stop(*args, **kwargs)
            _tripped(gate)

        with patch.object(gate, "stop", trip_during_stop), pytest.raises(proxy_tunnel.ProxyTunnelError):
            proxy_tunnel.start("bitping", 3, None, None)

        assert docker.named(name) is original and destination.status == "exited"
        assert _gate(docker, destination) is gate and proxy_tunnel.tripped(docker, destination)


class TestReplacementReadiness:
    def test_the_heartbeat_leaves_a_replacement_backup_down(self, docker):
        _deploy("m1")
        tunnel = docker.named(proxy_tunnel.shared_tunnel_name(3))
        tunnel.rename(proxy_tunnel._replacement_backup_name(tunnel.name, tunnel))
        tunnel.stop()
        proxy_tunnel._start_down_tunnel(tunnel, "3", proxy_tunnel.earner_name("m1", 3))
        assert tunnel.status == "exited" and tunnel.starts == 1

    @pytest.mark.parametrize("phase", ["renamed", "started-and-ready", "older-worker"])
    def test_a_reboot_starts_the_tunnel_of_a_recorded_copy_move(self, docker, phase):
        # older-worker: a record with the three IDs and no phase, as a worker
        # before phases wrote it at the renamed step.
        legacy = phase == "older-worker"
        if legacy:
            phase = "renamed"
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None
        name = "cashpilot-bitping-p3"
        original = docker.named(name)
        record = proxy_tunnel._record_pair

        def kill_after_record(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == phase:
                raise SystemExit("worker killed after recording the move")

        with patch.object(proxy_tunnel, "_record_pair", kill_after_record), pytest.raises(SystemExit):
            proxy_tunnel.start("bitping", 3, None, None)
        clone = docker.named(name)
        replacement = docker.named(OWN_TUNNEL)
        assert docker.named(name + "-moving") is original
        assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER) == {f"{name}@{original.id}@{clone.id}@{phase}"}
        if legacy:
            proxy_tunnel._write_names(proxy_tunnel.MOVE_MARKER, {f"{name}@{original.id}@{clone.id}"})

        for container in docker.by_id.values():
            container.stop()
        starts = replacement.starts
        remove = original.remove

        def remove_after_ready(**kwargs):
            assert replacement.status == clone.status == "running"
            assert proxy_tunnel._read_exit(replacement) is not None
            remove(**kwargs)

        original.remove = remove_after_ready
        with proxy_tunnel._deploy_lock(3):
            _heartbeat()
        assert replacement.starts == starts and original.id in docker.by_id
        real_ready = docker.ready
        # Each reboot starts a fresh run inside the readiness window.
        with patch(f"{__name__}._now", lambda: datetime.now(UTC).isoformat()):
            with patch.object(
                docker, "ready", lambda container: container is not replacement and real_ready(container)
            ):
                for attempt in range(1, 4):
                    for container in docker.by_id.values():
                        container.stop()
                    for _ in range(3):
                        _heartbeat()
                    assert replacement.starts == starts + attempt
                    assert clone.status != "running" and original.id in docker.by_id
            for _ in range(4):
                _heartbeat()
        assert replacement.starts == starts + 3
        assert docker.named(name) is clone and clone.status == "running"
        assert original.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    @pytest.mark.parametrize("path", ["heartbeat", "saved settings"])
    @pytest.mark.parametrize("kind", ["older worker", "broken"])
    @pytest.mark.parametrize("interruption", ["first rename", "second rename", "rollback"])
    def test_a_worker_death_during_tunnel_promotion_keeps_the_ready_replacement(self, docker, path, kind, interruption):
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        name = proxy_tunnel.earner_name("m1", 3)
        original = docker.named(name)
        if kind == "older worker":
            _made_by_an_older_worker(old)
        else:
            docker.broken.add(old.id)
            old.stop()
            original.stop()

        rename = FakeContainer.rename
        set_id = proxy_tunnel._set_id

        def kill_during_rename(container, new):
            if interruption == "first rename" and container is old:
                raise _ReplacementInterrupted("before freeing the final name")
            if container is not old and new == final:
                if interruption == "second rename":
                    raise _ReplacementInterrupted("after freeing the final name")
                if interruption == "rollback":
                    raise APIError("final rename refused")
            rename(container, new)

        def kill_during_rollback(path, key, on, **kwargs):
            if interruption == "rollback" and path == proxy_tunnel.PROMOTION_MARKER and not on:
                assert docker.named(final) is old
                raise _ReplacementInterrupted("before clearing the rolled-back promotion")
            return set_id(path, key, on, **kwargs)

        with (
            patch.object(FakeContainer, "rename", kill_during_rename),
            patch.object(proxy_tunnel, "_set_id", kill_during_rollback),
            pytest.raises(_ReplacementInterrupted),
        ):
            proxy_tunnel.start("m1", 3, _socks(), None)
        staged = docker.named(final + "-next")
        assert staged.status == "running" and proxy_tunnel._read_exit(staged) is not None
        expected_holder = None if interruption == "second rename" else old
        assert docker.named(final) is expected_holder
        assert docker.named(name) is original

        if path == "heartbeat":
            with proxy_tunnel._deploy_lock(3):
                _heartbeat()
            assert staged.id in docker.by_id and original.id in docker.by_id
            assert docker.named(final) is expected_holder
            assert proxy_tunnel.sweep_test_tunnels() == []
            _heartbeat()
        else:
            proxy_tunnel.start("m1", 3, None, None)
        clone = docker.named(name)
        assert docker.named(final) is staged and staged.starts == 1
        assert clone.status == "running" and proxy_tunnel._tunnel_id_of(clone) == staged.id
        assert original.id not in docker.by_id and old.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.PROMOTION_MARKER)

    @pytest.mark.usefixtures("detection_off")
    @pytest.mark.parametrize("path", ["heartbeat", "saved settings"])
    def test_a_broken_backup_with_no_destination_is_replaced(self, docker, path):
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        name = proxy_tunnel.earner_name("m1", 3)
        old = docker.named(final)
        original = docker.named(name)
        docker.broken.add(old.id)
        old.stop()
        original.stop()
        old.rename(proxy_tunnel._replacement_backup_name(final, old))

        if path == "heartbeat":
            _heartbeat()
        else:
            proxy_tunnel.start("m1", 3, None, None)

        (replacement,) = docker.tunnels()
        holder = docker.named(name)
        assert replacement.name == final and replacement.starts == 1
        assert proxy_tunnel._ready_run(replacement) is not None
        assert holder.status == "running" and proxy_tunnel._tunnel_id_of(holder) == replacement.id
        assert original.id not in docker.by_id

    def test_a_staged_tunnel_with_all_copies_gets_its_name_back_after_an_interruption(self, docker):
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        staged = self._staged_tunnel(docker, old, final)
        earner = docker.named(proxy_tunnel.earner_name("m1", 3))
        _place_in_staged(earner, staged)

        with _rename_fails_for(final, SystemExit("worker killed during promotion")), pytest.raises(SystemExit):
            _heartbeat()
        assert docker.named(final) is None
        staged_starts = staged.starts

        _heartbeat()
        assert docker.named(final) is staged and staged.starts == staged_starts
        assert docker.named(earner.name) is earner and earner.status == "running"
        assert not proxy_tunnel._read_names(proxy_tunnel.PROMOTION_MARKER)

    def test_a_stopped_shared_copy_does_not_block_a_crashed_legacy_copy(self, docker):
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        obsolete = docker.named(final)
        _made_by_an_older_worker(obsolete)
        proxy_tunnel.stop("m1", 3)
        held_copy = docker.named(proxy_tunnel.earner_name("m1", 3))
        legacy = _legacy_pair(docker, "m2", proxy=_socks())
        _made_by_an_older_worker(legacy)
        name = proxy_tunnel.earner_name("m2", 3)
        docker.named(name).stop()
        assert legacy.status == "running" and obsolete.status == held_copy.status == "exited"

        for _ in range(4):
            _heartbeat()
        replacement = docker.named(final)
        assert replacement is not obsolete and docker.named(name).status == "running"
        assert proxy_tunnel._tunnel_id_of(docker.named(name)) == replacement.id
        assert docker.named(held_copy.name) is held_copy and held_copy.status == "exited"
        assert proxy_tunnel._tunnel_id_of(held_copy) == obsolete.id
        assert held_copy.name in proxy_tunnel.held()

    @pytest.mark.parametrize("path", ["heartbeat", "supplied settings", "saved settings"])
    def test_a_clone_that_cannot_start_keeps_the_stopped_original(self, docker, path):
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None
        earner = docker.named("cashpilot-bitping-p3")
        old.stop()
        earner.stop()
        starts = old.starts, earner.starts
        refused = []
        real_start = FakeContainer.start

        def start(container):
            if container is not earner and container.name == earner.name.removesuffix("-moving"):
                refused.append(container.id)
                raise APIError("first copy start refused")
            return real_start(container)

        with patch.object(FakeContainer, "start", start):
            if path == "heartbeat":
                _heartbeat()
            else:
                with pytest.raises(APIError, match="first copy start refused"):
                    proxy_tunnel.start("bitping", 3, _socks() if path == "supplied settings" else None, None)
        assert refused
        assert docker.named(OWN_TUNNEL) is old
        assert docker.named("cashpilot-bitping-p3") is earner
        assert old.status == earner.status == "exited"
        assert (old.starts, earner.starts) == starts

    def test_recovery_does_not_commit_a_rename_before_the_first_successful_start(self, docker):
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None
        name = "cashpilot-bitping-p3"
        original = docker.named(name)
        real_start = FakeContainer.start

        def kill_on_first_start(container):
            if container is not original and container.name == name:
                raise SystemExit("worker killed before Docker start")
            return real_start(container)

        with (
            patch.object(FakeContainer, "start", kill_on_first_start),
            pytest.raises(SystemExit, match="worker killed"),
        ):
            proxy_tunnel.start("bitping", 3, None, None)
        clone = docker.named(name)
        assert clone is not original and clone.starts == 0
        assert docker.named(name + "-moving") is original
        assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER) == {f"{name}@{original.id}@{clone.id}@renamed"}

        def refuse_start(container):
            if container is clone:
                raise APIError("first copy start refused")
            return real_start(container)

        with patch.object(FakeContainer, "start", refuse_start):
            _heartbeat()
        assert old.id in docker.by_id and original.id in docker.by_id
        assert original.status == "exited" and clone.starts == 0
        _heartbeat()
        assert docker.named(name) is clone and clone.status == "running"
        assert original.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_a_worker_death_after_original_removal_finishes_the_record(self, docker):
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None
        name = "cashpilot-bitping-p3"
        original = docker.named(name)
        real_remove = original.remove
        real_set_id = proxy_tunnel._set_id

        def remove(**kwargs):
            clone = docker.named(name)
            assert clone.status == "running" and clone.starts == 1
            assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER) == {f"{name}@{original.id}@{clone.id}@committed"}
            real_remove(**kwargs)

        def kill_on_cleanup(path, key, on, **kwargs):
            if path == proxy_tunnel.MOVE_MARKER and key.endswith("@original-removed") and not on:
                raise SystemExit("worker killed after Docker remove")
            return real_set_id(path, key, on, **kwargs)

        original.remove = remove
        with patch.object(proxy_tunnel, "_set_id", kill_on_cleanup), pytest.raises(SystemExit, match="worker killed"):
            proxy_tunnel.start("bitping", 3, None, None)
        clone = docker.named(name)
        assert original.id not in docker.by_id
        assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER) == {
            f"{name}@{original.id}@{clone.id}@original-removed"
        }
        _heartbeat()
        assert docker.named(name) is clone and clone.starts == 1
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    @pytest.mark.parametrize("path", ["heartbeat", "start"])
    def test_a_refused_final_rename_keeps_both_sides_of_a_staged_tunnel_change(self, docker, path):
        _deploy("m1")
        _deploy("m2")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        _made_by_an_older_worker(old)
        staged = self._staged_tunnel(docker, old, final, restart_policy={"Name": "unless-stopped"})
        waiting = docker.named("cashpilot-m1-p3")
        _place_in_staged(waiting, staged)
        running = docker.named("cashpilot-m2-p3")

        with _rename_fails_for(final, APIError("final rename refused")):
            if path == "heartbeat":
                _heartbeat()
            else:
                with pytest.raises(APIError, match="final rename refused"):
                    proxy_tunnel.start("m2", 3, _socks(), None)
        assert docker.named(final) is old and old.status == "running"
        assert docker.named("cashpilot-m2-p3") is running and running.status == "running"
        assert docker.named(final + "-next") is staged
        assert docker.named("cashpilot-m1-p3") is waiting
        assert staged.starts == waiting.starts == 0

    @pytest.mark.parametrize("held", [False, True])
    def test_legacy_pairs_share_the_cooldown_of_the_tunnel_they_retry(self, docker, held):
        _deploy("m1")
        shared = docker.named(proxy_tunnel.shared_tunnel_name(3))
        _made_by_an_older_worker(shared)
        shared.attrs["Created"] = "2020-01-01T00:00:00Z"
        if held:
            proxy_tunnel.stop("m1", 3)
        for slug in ("m2", "m3"):
            _made_by_an_older_worker(_legacy_pair(docker, slug, proxy=_socks()))
            docker.named(proxy_tunnel.earner_name(slug, 3)).stop()
        now = 0
        pulls = []

        def failed_pull(*args):
            pulls.append(now)
            return APIError("registry unavailable")

        def no_local_image(**kwargs):
            raise APIError("no local image")

        with (
            patch.object(orchestrator, "_pull_until", side_effect=failed_pull),
            patch.object(docker, "create", side_effect=no_local_image),
            patch.object(proxy_tunnel, "time", MagicMock(wraps=time, monotonic=lambda: now)),
        ):
            while now <= 300:
                _heartbeat()
                now += 60
        assert pulls == [0, 300]
        legacy = {docker.named(proxy_tunnel.tunnel_name(slug, 3)).id for slug in ("m2", "m3")}
        # Held, the legacy copies drive the shared tunnel's retry and take turns.
        assert set(proxy_tunnel._replace_failed) == ({shared.id} | legacy if held else {shared.id})

    @staticmethod
    def _staged_tunnel(docker, current, final, **kwargs):
        staged = docker.create(name=final + "-next", image=IMAGE, labels=dict(current.labels), **kwargs)
        staged.files = dict(current.files)
        return staged

    @pytest.mark.parametrize("final_name", ["free", "obsolete"])
    def test_start_with_saved_settings_finishes_an_obsolete_staged_tunnel(self, docker, final_name):
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        staged = self._staged_tunnel(docker, current, OWN_TUNNEL, dns=None)
        staged.labels[proxy_tunnel.LABEL_GATE] = "b" * 12
        earner = docker.named("cashpilot-bitping-p3")
        _place_in_staged(earner, staged)
        if final_name == "free":
            current.remove()
        else:
            current.attrs["HostConfig"]["Dns"] = None
        proxy_tunnel.start("bitping", 3, None, None)
        new = docker.named(OWN_TUNNEL)
        assert new is not staged and new.kw["dns"] == [proxy_tunnel.INNER_DNS]
        assert staged.id not in docker.by_id and earner.id not in docker.by_id
        assert staged.starts == earner.starts == 0
        clone = docker.named("cashpilot-bitping-p3")
        assert proxy_tunnel._tunnel_id_of(clone) == new.id and clone.status == "running"


class TestCodeRabbitRoundElevenFollowups:
    """Findings from the review of 2026-11-29 on the checked starts and the moves."""

    @staticmethod
    def _start_answer_lost(docker, *, starts: bool):
        """An earner's start whose answer never comes back (the socket proxy's 504); ``starts``: Docker did it."""
        real_start = FakeContainer.start

        def start(self):
            if self.labels.get(LABEL_ROLE) == "tunnel":
                return real_start(self)
            if starts:
                real_start(self)
            raise APIError("504 Server Error: Gateway Timeout", response=MagicMock(status_code=504))

        return patch.object(FakeContainer, "start", start)

    def test_a_deploy_whose_start_answer_was_lost_keeps_the_copy_docker_started(self, docker):
        with self._start_answer_lost(docker, starts=True):
            container_id = _deploy("honeygain")["container_id"]
        earner = docker.named(NAME)
        assert earner is not None and earner.id == container_id and earner.status == "running"
        assert proxy_tunnel._tunnel_id_of(earner) == docker.named("cashpilot-tunnel-p3").id

    def test_a_lost_start_answer_is_not_kept_when_the_copy_never_ran(self, docker):
        with (
            self._start_answer_lost(docker, starts=False),
            patch.object(orchestrator, "START_SETTLE_SECONDS", 0),
            pytest.raises(Exception, match="was not running 0 s after Docker was asked to start it"),
        ):
            _deploy("honeygain")
        assert docker.named(NAME) is None

    def test_a_lost_start_answer_in_a_run_that_changed_is_stopped(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner = docker.named(NAME)
        earner.stop()
        real_start = FakeContainer.start

        def start(self):
            real_start(self)
            if self is earner:
                tunnel.attrs["State"]["StartedAt"] = "9999-01-01T00:00:00Z"  # the tunnel restarted meanwhile
                raise APIError("504 Server Error: Gateway Timeout", response=MagicMock(status_code=504))

        with patch.object(FakeContainer, "start", start):
            assert proxy_tunnel._start_in_ready_run(earner, tunnel, "honeygain") is False
        assert earner.status == "exited"

    @pytest.mark.parametrize("clone_holds_name", [True, False])
    def test_a_refused_clone_removal_never_hides_why_the_move_failed(self, docker, clone_holds_name):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        original = docker.named(NAME)
        docker.broken.add(old.id)  # it runs, but Docker can no longer write to or start it: replaced
        real_start, real_remove, real_rename = FakeContainer.start, FakeContainer.remove, FakeContainer.rename
        clones = []

        def is_clone(c):
            return c.labels.get(LABEL_ROLE) != "tunnel" and c.id != original.id

        def start(self):
            if is_clone(self):
                clones.append(self)
                raise APIError("500 Server Error: the clone's start was refused")
            return real_start(self)

        def remove(self, force=False, v=False):
            if is_clone(self):
                raise APIError("500 Server Error: removal refused")
            return real_remove(self, force=force, v=v)

        def rename(self, name):
            if is_clone(self) and name == NAME and not clone_holds_name:
                raise APIError("500 Server Error: the clone's rename was refused")
            return real_rename(self, name)

        failure = "the clone's start was refused" if clone_holds_name else "the clone's rename was refused"
        with (
            patch.object(FakeContainer, "start", start),
            patch.object(FakeContainer, "remove", remove),
            patch.object(FakeContainer, "rename", rename),
            pytest.raises(Exception, match=failure),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD), None)
        (record,) = proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        assert record.startswith(f"{NAME}@{original.id}@")
        if clone_holds_name:
            # The clone keeps the name; the original stays aside for recover_moves.
            (clone,) = clones
            assert docker.named(NAME) is clone and docker.named(NAME + proxy_tunnel.MOVING_SUFFIX) is original
            assert record.endswith("@renamed")
        else:
            # The name was free: the original took it back at once (its old tunnel is broken, so it stays down).
            assert docker.named(NAME) is original
            assert docker.named(NAME + proxy_tunnel.MOVING_SUFFIX) is None

    def test_an_original_is_kept_when_the_isolated_successors_gate_goes_down_before_the_deletion(self, docker):
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None  # made by v3.2.1: recreated once with its own resolver
        name = "cashpilot-bitping-p3"
        original = docker.named(name)
        record = proxy_tunnel._record_pair

        def gate_exits_after_the_record(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                replacement = docker.by_id[docker.named(name).attrs["HostConfig"]["NetworkMode"].split(":", 1)[1]]
                _gate(docker, replacement).stop()

        with (
            patch.object(proxy_tunnel, "_record_pair", gate_exits_after_the_record),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="was not started"),
        ):
            proxy_tunnel.start("bitping", 3, None, None)
        # Never deleted: the copy keeps its original, whatever the move record settles later.
        assert original.id in docker.by_id

    def test_a_held_copy_whose_stop_cannot_be_cleared_never_runs_after_its_move(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")  # the unheld peer keeps the shared tunnel up
        proxy_tunnel.stop("honeygain", 3)
        original = docker.named(NAME)
        docker.broken.add(docker.named("cashpilot-tunnel-p3").id)  # replaced on the next start
        real_set_held = proxy_tunnel._set_held

        def set_held(name, on, **kwargs):
            if name == NAME and not on:
                raise proxy_tunnel.ProxyTunnelError("the disk refused the record")
            return real_set_held(name, on, **kwargs)

        with (
            patch.object(proxy_tunnel, "_set_held", set_held),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="the disk refused the record"),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(password=NEW_PASSWORD), None)
        assert NAME in proxy_tunnel.held()
        # Nothing of it runs while it is recorded as stopped, and its original is kept.
        copies = [c for c in docker.by_id.values() if str(c.name).startswith(NAME)]
        assert copies and all(c.status != "running" for c in copies)
        assert original.id in docker.by_id
        assert docker.named("cashpilot-earnfm-p3").status == "running"

    @pytest.mark.parametrize("chosen", [None, "cashpilot-m1-p3"])
    def test_a_tripped_backup_holds_its_copies_before_any_moves(self, docker, chosen):
        _deploy("m1")
        _deploy("m2")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        # A partial replacement: the new tunnel took the final name; the old one waits as the backup.
        old.rename(proxy_tunnel._replacement_backup_name(final, old))
        new = docker.create(name=final, image=IMAGE, labels=dict(old.labels))
        new.files = dict(old.files)
        new.start()
        names = [proxy_tunnel.earner_name(slug, 3) for slug in ("m1", "m2")]
        for name in names:
            docker.named(name).stop()
        _tripped(old)  # its watchdog stopped it; no heartbeat has seen it yet
        assert not proxy_tunnel.held()

        with proxy_tunnel._deploy_lock(3):
            proxy_tunnel._replace_restarting(docker, old, chosen=chosen)
        for name in names:
            copy_ = docker.named(name)
            if name == chosen:
                # The owner's Start of this copy: it moves, as a Start of a tripped tunnel's copy does.
                assert proxy_tunnel._tunnel_id_of(copy_) == new.id and name not in proxy_tunnel.held()
            else:
                assert proxy_tunnel._tunnel_id_of(copy_) == old.id and copy_.status != "running"
                assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    def test_a_committed_redeploy_with_its_old_earner_aside_moves_out_of_an_obsolete_tunnel(self, docker):
        _deploy_isolated()
        name = "cashpilot-bitping-p3"
        original = docker.named(name)
        real_remove = FakeContainer.remove

        def remove(self, force=False, v=False):
            if self is original:
                raise APIError("500 Server Error: removal refused")
            return real_remove(self, force=force, v=v)

        # A redeploy that went through, but Docker would not remove the old earner: it stays aside.
        with patch.object(FakeContainer, "remove", remove):
            proxy_tunnel.deploy(
                "bitping",
                3,
                {"image": "bitping/bitping:2", "env": {"K": "bitping"}, "cap_add": ["NET_RAW"]},
                _socks(),
                None,
                expected_container=original.id,
            )
        current = docker.named(name)
        aside = docker.named(name + orchestrator.REPLACED_SUFFIX)
        assert aside is original and current is not original
        # Then the worker is upgraded with the copy down in a tunnel made by v3.2.1 (no resolver of its own).
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None
        current.stop()
        old.stop()

        proxy_tunnel.start("bitping", 3, None, None)
        new = docker.named(OWN_TUNNEL)
        clone = docker.named(name)
        assert new is not old and proxy_tunnel._tunnel_id_of(clone) == new.id and clone.status == "running"
        assert current.id not in docker.by_id
        # The old earner aside is kept until the copy runs in a ready tunnel, and then settled.
        assert docker.named(name + orchestrator.REPLACED_SUFFIX) is aside
        _heartbeat()
        assert aside.id not in docker.by_id and docker.named(name) is clone and clone.status == "running"
        assert not proxy_tunnel._read_names(proxy_tunnel.CREATED_MARKER)


class TestCodeRabbitRoundTwelveFollowups:
    """Findings from the review of 2026-12-01 on the round-eleven fixes."""

    NAME = "cashpilot-bitping-p3"

    def _committed_redeploy_aside(self, docker):
        """An isolated copy whose redeploy went through while Docker kept its old earner aside,
        then left down in a tunnel made by v3.2.1 (no resolver of its own). Returns (current, aside, old tunnel)."""
        _deploy_isolated()
        original = docker.named(self.NAME)
        real_remove = FakeContainer.remove

        def remove(container, force=False, v=False):
            if container is original:
                raise APIError("500 Server Error: removal refused")
            return real_remove(container, force=force, v=v)

        with patch.object(FakeContainer, "remove", remove):
            proxy_tunnel.deploy(
                "bitping",
                3,
                {"image": "bitping/bitping:2", "env": {"K": "bitping"}, "cap_add": ["NET_RAW"]},
                _socks(),
                None,
                expected_container=original.id,
            )
        current = docker.named(self.NAME)
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None
        current.stop()
        old.stop()
        return current, original, old

    def test_a_held_copy_stays_held_when_its_redeploy_record_cannot_follow_it(self, docker):
        current, aside, _ = self._committed_redeploy_aside(docker)
        proxy_tunnel._set_held(self.NAME, True, strict=True)
        real_set_id = proxy_tunnel._set_id

        def set_id(path, key, on, **kwargs):
            if path == proxy_tunnel.CREATED_MARKER and on:
                raise proxy_tunnel.ProxyTunnelError("the disk refused the record")
            return real_set_id(path, key, on, **kwargs)

        with (
            patch.object(proxy_tunnel, "_set_id", set_id),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="the disk refused the record"),
        ):
            proxy_tunnel.start("bitping", 3, None, None)
        assert self.NAME in proxy_tunnel.held()
        assert docker.named(self.NAME) is current and current.status != "running"
        assert docker.named(self.NAME + orchestrator.REPLACED_SUFFIX) is aside

    def test_recovery_carries_the_redeploy_record_of_a_move_the_worker_died_in(self, docker):
        current, aside, _ = self._committed_redeploy_aside(docker)
        with (
            patch.object(proxy_tunnel, "_carry_redeploy", side_effect=SystemExit("worker killed")),
            pytest.raises(SystemExit),
        ):
            proxy_tunnel.start("bitping", 3, None, None)
        assert docker.named(self.NAME + proxy_tunnel.MOVING_SUFFIX) is current
        for _ in range(4):
            _heartbeat()
        clone = docker.named(self.NAME)
        assert clone is not current and clone.status == "running" and current.id not in docker.by_id
        # The aside was retired through the record carried to the clone; nothing is left recorded.
        assert aside.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.CREATED_MARKER)
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_the_heartbeat_moves_a_committed_copy_out_of_an_obsolete_tunnel(self, docker):
        current, aside, old = self._committed_redeploy_aside(docker)
        for _ in range(4):
            _heartbeat()
        clone = docker.named(self.NAME)
        assert clone is not current and clone.status == "running"
        assert proxy_tunnel._tunnel_id_of(clone) == docker.named(OWN_TUNNEL).id != old.id
        assert aside.id not in docker.by_id

    def test_an_original_is_kept_when_its_clone_exits_while_the_move_is_recorded(self, docker):
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None
        original = docker.named(self.NAME)
        record = proxy_tunnel._record_pair

        def clone_exits_after_the_record(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                docker.named(self.NAME).stop()

        with (
            patch.object(proxy_tunnel, "_record_pair", clone_exits_after_the_record),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="was not started"),
        ):
            proxy_tunnel.start("bitping", 3, None, None)
        assert original.id in docker.by_id

    def test_a_move_docker_keeps_the_original_of_is_not_reported_recovered(self, docker):
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None
        original = docker.named(self.NAME)
        record = proxy_tunnel._record_pair

        def kill_after_record(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                raise SystemExit("worker killed after recording the move")

        with patch.object(proxy_tunnel, "_record_pair", kill_after_record), pytest.raises(SystemExit):
            proxy_tunnel.start("bitping", 3, None, None)
        assert docker.named(self.NAME + proxy_tunnel.MOVING_SUFFIX) is original
        real_remove = FakeContainer.remove

        def remove(container, force=False, v=False):
            if container is original:
                raise APIError("500 Server Error: removal refused")
            return real_remove(container, force=force, v=v)

        with patch.object(FakeContainer, "remove", remove):
            assert proxy_tunnel.recover_moves(0) == []
        assert docker.named(self.NAME + proxy_tunnel.MOVING_SUFFIX) is original
        assert proxy_tunnel.recover_moves(0) == [f"removed {self.NAME}{proxy_tunnel.MOVING_SUFFIX}"]

    def test_a_backup_that_trips_during_the_move_holds_the_copies_still_in_it(self, docker):
        _deploy("m1")
        _deploy("m2")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        old.rename(proxy_tunnel._replacement_backup_name(final, old))
        new = docker.create(name=final, image=IMAGE, labels=dict(old.labels))
        new.files = dict(old.files)
        new.start()
        names = sorted(proxy_tunnel.earner_name(slug, 3) for slug in ("m1", "m2"))
        record = proxy_tunnel._record_pair
        moved = []

        def trip_on_the_first_move(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "created" and not moved:
                moved.append(ids[0])
                _tripped(old)  # the watchdog stops the backup while the first copy moves

        with patch.object(proxy_tunnel, "_record_pair", trip_on_the_first_move), proxy_tunnel._deploy_lock(3):
            proxy_tunnel._replace_restarting(docker, old)
        (first,) = moved
        (second,) = [n for n in names if n != first]
        assert proxy_tunnel._tunnel_id_of(docker.named(second)) == old.id
        assert docker.named(second).status != "running" and second in proxy_tunnel.held()
        assert second in proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize(
        ("trip", "settle_error"),
        [("exit", False), ("file", False), ("unreadable", False), ("hold", False), ("file", True)],
    )
    def test_an_unselected_clone_never_starts_when_its_source_trips_during_stop(self, docker, trip, settle_error):
        _deploy("m1")
        _deploy("m2")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        old.rename(proxy_tunnel._replacement_backup_name(final, old))
        new = docker.create(name=final, image=IMAGE, labels=dict(old.labels))
        new.files = dict(old.files)
        new.start()
        name, chosen = "cashpilot-m1-p3", "cashpilot-m2-p3"
        original = docker.named(name)
        stop, read, start = original.stop, old.exec_run, FakeContainer.start
        settle = proxy_tunnel._settle_undone_move
        peer_starts = []

        def stop_original(timeout=None):
            if trip == "exit":
                _tripped(old)
            elif trip == "file":
                old.files["/run/tripped"] = ""
            elif trip == "unreadable":
                old.exec_run = MagicMock(side_effect=APIError("could not read the watchdog file"))
            else:
                proxy_tunnel._set_held(name, True, strict=True)
            stop(timeout=timeout)

        def record_start(container):
            if container.name == name:
                peer_starts.append(container.id)
            return start(container)

        def settle_record(client, copy, *args):
            if settle_error and copy == name:
                raise APIError("Docker timed out reading the restored original")
            return settle(client, copy, *args)

        with (
            patch.object(original, "stop", stop_original),
            patch.object(old, "exec_run", read),
            patch.object(FakeContainer, "start", record_start),
            patch.object(proxy_tunnel, "_settle_undone_move", settle_record),
            proxy_tunnel._deploy_lock(3),
        ):
            proxy_tunnel._replace_restarting(docker, old, chosen=chosen)

        assert not peer_starts
        assert docker.named(chosen).status == "running"
        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held()
        assert (name in proxy_tunnel.tripped_copies()) == (trip != "hold")
        if settle_error:
            assert proxy_tunnel.recover_moves(0) == [f"undid {name}"]

    @pytest.mark.parametrize("chosen", [None, "cashpilot-m1-p3"])
    def test_a_backup_that_trips_during_the_move_holds_the_copy_that_already_moved(self, docker, chosen):
        """The backup trips while its first copy moves, after that copy's clone started in
        the final tunnel. The next iteration holds the copy still in the backup, but the
        one that moved first runs on in the final tunnel, unheld: a trip must hold every
        copy that lived behind the tunnel, but the one the owner's Start is for."""
        _deploy("m1")
        _deploy("m2")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        old.rename(proxy_tunnel._replacement_backup_name(final, old))
        new = docker.create(name=final, image=IMAGE, labels=dict(old.labels))
        new.files = dict(old.files)
        new.start()
        real = proxy_tunnel._clone_into
        moved = []

        def clone_into(client, member, tunnel, **kwargs):
            name = str(member.name)
            result = real(client, member, tunnel, **kwargs)
            if not moved:
                moved.append(name)
                _tripped(old)  # its watchdog stops the backup as the first copy lands in the final tunnel
            return result

        with patch.object(proxy_tunnel, "_clone_into", clone_into), proxy_tunnel._deploy_lock(3):
            proxy_tunnel._replace_restarting(docker, old, chosen=chosen)
        assert moved == ["cashpilot-m1-p3"]  # control: the setup moved m1 first
        m1, m2 = docker.named("cashpilot-m1-p3"), docker.named("cashpilot-m2-p3")
        # Control: the copy still in the backup is held, as before.
        assert proxy_tunnel._tunnel_id_of(m2) == old.id and m2.status != "running"
        assert "cashpilot-m2-p3" in proxy_tunnel.held()
        assert proxy_tunnel._tunnel_id_of(m1) == new.id, "m1 moved before the trip"
        if chosen is None:
            assert "cashpilot-m1-p3" in proxy_tunnel.held() and "cashpilot-m1-p3" in proxy_tunnel.tripped_copies()
            assert m1.status != "running"
        else:
            # The owner's Start of m1: it runs, as a Start of a tripped tunnel's copy does.
            assert m1.status == "running" and "cashpilot-m1-p3" not in proxy_tunnel.held()

    def test_the_source_a_start_checks_is_only_a_tunnel_of_its_proxy(self, docker):
        """A Start stops and reads the tunnel its copy leaves: never another container whose namespace an
        earner names, nor a lookup with no ID at all (a copy on Docker's bridge)."""
        _deploy("m1")
        earner = docker.named("cashpilot-m1-p3")
        tunnel = docker.named(proxy_tunnel.shared_tunnel_name(3))
        assert proxy_tunnel._source_tunnel(docker, earner, 3) is tunnel
        assert proxy_tunnel._source_tunnel(docker, earner, 4) is None, "another proxy's"
        other = docker.create(name="someone-else", image=IMAGE, labels={})
        earner.attrs["HostConfig"]["NetworkMode"] = f"container:{other.id}"
        assert proxy_tunnel._source_tunnel(docker, earner, 3) is None
        earner.attrs["HostConfig"]["NetworkMode"] = "bridge"
        assert proxy_tunnel._source_tunnel(docker, earner, 3) is None

    def test_a_backup_that_does_not_stop_after_its_copies_moved_holds_them(self, docker):
        """After the moves the backup is stopped, so its watchdog state read then is its last before it goes.
        One Docker will not stop could still trip, and its removal would take the trip with it: the copies
        that moved from it are held first, as for a trip."""
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        old.rename(proxy_tunnel._replacement_backup_name(final, old))
        new = docker.create(name=final, image=IMAGE, labels=dict(old.labels))
        new.files = dict(old.files)
        new.start()
        real_stop = FakeContainer.stop

        def stop(self, *args, **kwargs):
            if self is old:
                raise APIError("500 Server Error: stop timed out")
            return real_stop(self, *args, **kwargs)

        with patch.object(FakeContainer, "stop", stop), proxy_tunnel._deploy_lock(3):
            proxy_tunnel._replace_restarting(docker, old)
        m1 = docker.named("cashpilot-m1-p3")
        assert proxy_tunnel._tunnel_id_of(m1) == new.id, "m1 moved"
        assert "cashpilot-m1-p3" in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert m1.status != "running"

    def test_a_routed_isolated_copys_staged_tunnel_is_replaced_by_an_isolated_one(self, docker):
        earner = {"image": "mysterium/mysterium:1", "env": {"K": "m"}, "cap_add": ["NET_ADMIN"]}
        with patch.object(proxy_tunnel.route_gate, "routed", return_value={"mysterium": 3}):
            proxy_tunnel.deploy("mysterium", 3, earner, _socks(), None)
            name = "cashpilot-mysterium-p3"
            copy_ = docker.named(name)
            tunnel = docker.by_id[proxy_tunnel._tunnel_id_of(copy_)]
            assert proxy_tunnel.is_isolated(tunnel)
            final = str(tunnel.name)
            # Left staged by a worker that died, and made by v3.2.1: the only tunnel of the copy.
            tunnel.attrs["HostConfig"]["Dns"] = None
            tunnel.rename(final + proxy_tunnel.STAGED_SUFFIX)
            tunnel.attrs["Created"] = "2020-01-01T00:00:00Z"
            copy_.stop()
            tunnel.stop()
            proxy_tunnel.start("mysterium", 3, None, None)
            replacement = docker.named(final)
            clone = docker.named(name)
        assert replacement is not None and replacement is not tunnel and proxy_tunnel.is_isolated(replacement)
        assert proxy_tunnel._tunnel_id_of(clone) == replacement.id and clone.status == "running"


class TestCodeRabbitRoundThirteenFollowups:
    """Findings from the third review of 2026-12-01."""

    def test_a_failed_cleanup_after_a_committed_move_never_fails_the_start(self, docker):
        current, aside, _ = TestCodeRabbitRoundTwelveFollowups()._committed_redeploy_aside(docker)
        with patch.object(proxy_tunnel, "_forget_created", side_effect=APIError("500 Server Error: read timed out")):
            proxy_tunnel.start("bitping", 3, None, None)
        clone = docker.named("cashpilot-bitping-p3")
        assert clone is not current and clone.status == "running" and current.id not in docker.by_id

    def test_a_move_with_no_redeploy_aside_does_no_redeploy_cleanup(self, docker):
        _deploy_isolated()
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        with patch.object(proxy_tunnel, "_forget_carried") as forget:
            proxy_tunnel.start("bitping", 3, None, None)
        forget.assert_not_called()
        assert docker.named("cashpilot-bitping-p3").status == "running"

    def test_a_staged_source_that_trips_during_its_move_holds_the_copies_that_moved(self, docker):
        # m4 is a peer in the current tunnel: that tunnel never tripped, so it keeps running.
        for slug in ("m1", "m2", "m3", "m4"):
            _deploy(slug)
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        _made_by_an_older_worker(old)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final, restart_policy={"Name": "unless-stopped"})
        for slug in ("m1", "m3"):
            _place_in_staged(docker.named(proxy_tunnel.earner_name(slug, 3)), staged)
        real = proxy_tunnel._clone_into

        def clone_into(client, member, tunnel, **kwargs):
            from_staged = proxy_tunnel._tunnel_id_of(member) == staged.id
            moved = real(client, member, tunnel, **kwargs)
            if from_staged and staged.status != "exited":
                _tripped(staged)  # its watchdog stops it while its last copy moves
            return moved

        with patch.object(proxy_tunnel, "_clone_into", clone_into):
            proxy_tunnel.start("m2", 3, _socks(), None)
        for slug in ("m1", "m3"):
            name = proxy_tunnel.earner_name(slug, 3)
            assert name in proxy_tunnel.held() and docker.named(name).status != "running"
        assert docker.named("cashpilot-m2-p3").status == "running"
        assert "cashpilot-m4-p3" not in proxy_tunnel.held() and docker.named("cashpilot-m4-p3").status == "running"

    def test_a_removal_record_that_fails_after_docker_removed_the_original_never_fails_the_start(self, docker):
        _deploy_isolated()
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        original = docker.named("cashpilot-bitping-p3")
        record = proxy_tunnel._record_pair

        def refuse_the_removal_record(path, *ids, **kwargs):
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "original-removed":
                raise proxy_tunnel.ProxyTunnelError("the disk refused the record")
            return record(path, *ids, **kwargs)

        with patch.object(proxy_tunnel, "_record_pair", refuse_the_removal_record):
            proxy_tunnel.start("bitping", 3, None, None)
        clone = docker.named("cashpilot-bitping-p3")
        assert clone is not original and clone.status == "running" and original.id not in docker.by_id
        # Recovery finishes the committed record left behind.
        assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        assert proxy_tunnel.recover_moves(0) == ["finished cashpilot-bitping-p3"]
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)


class TestCodeRabbitRoundFourteenFollowups:
    """Findings from the fourth review of 2026-12-01."""

    def test_a_staged_source_that_trips_while_a_later_move_fails_holds_the_copies_that_moved(self, docker):
        # m1 moves, then the staged tunnel trips while m3's move fails: m1 already
        # runs in the new tunnel and must be held. m4 is a peer in the current
        # tunnel, which never tripped, so it keeps running.
        for slug in ("m1", "m2", "m3", "m4"):
            _deploy(slug)
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        _made_by_an_older_worker(old)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final, restart_policy={"Name": "unless-stopped"})
        for slug in ("m1", "m3"):
            _place_in_staged(docker.named(proxy_tunnel.earner_name(slug, 3)), staged)
        real = proxy_tunnel._clone_into

        def clone_into(client, member, tunnel, **kwargs):
            if str(member.name) == "cashpilot-m3-p3":
                _tripped(staged)  # its watchdog stops it as m3's start fails
                raise proxy_tunnel.ProxyTunnelError("m3 did not start")
            return real(client, member, tunnel, **kwargs)

        with patch.object(proxy_tunnel, "_clone_into", clone_into), pytest.raises(proxy_tunnel.ProxyTunnelError):
            proxy_tunnel.start("m2", 3, _socks(), None)
        m1 = docker.named("cashpilot-m1-p3")
        assert proxy_tunnel._tunnel_id_of(m1) != staged.id, "m1 moved before the failure"
        assert "cashpilot-m1-p3" in proxy_tunnel.held() and m1.status != "running"
        assert "cashpilot-m4-p3" not in proxy_tunnel.held() and docker.named("cashpilot-m4-p3").status == "running"

    def test_an_old_tunnel_that_trips_while_a_later_move_fails_holds_the_copies_that_moved(self, docker):
        """The same for the current tunnel's own move."""
        for slug in ("earnfm", "honeygain", "mysterium"):
            _deploy(slug)
        old = docker.named("cashpilot-tunnel-p3")
        real = proxy_tunnel._clone_into

        def clone_into(client, member, tunnel, **kwargs):
            if str(member.name) == "cashpilot-mysterium-p3":
                _tripped(old)
                raise proxy_tunnel.ProxyTunnelError("mysterium did not start")
            return real(client, member, tunnel, **kwargs)

        _made_by_an_older_worker(old)
        with patch.object(proxy_tunnel, "_clone_into", clone_into), pytest.raises(proxy_tunnel.ProxyTunnelError):
            _deploy("earnfm")
        honeygain = docker.named("cashpilot-honeygain-p3")
        assert proxy_tunnel._tunnel_id_of(honeygain) != old.id, "honeygain moved before the failure"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held() and honeygain.status != "running"

    def test_a_copy_that_fails_to_stop_never_leaves_the_others_running_unheld(self, docker):
        # m1 and m3 both moved from the staged tunnel, which tripped during the
        # last move. m1's stop fails: m3 is still held and stopped, m1 keeps its hold.
        for slug in ("m1", "m2", "m3"):
            _deploy(slug)
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        _made_by_an_older_worker(old)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final, restart_policy={"Name": "unless-stopped"})
        for slug in ("m1", "m3"):
            _place_in_staged(docker.named(proxy_tunnel.earner_name(slug, 3)), staged)
        real_clone, real_stop = proxy_tunnel._clone_into, FakeContainer.stop

        def clone_into(client, member, tunnel, **kwargs):
            moved = real_clone(client, member, tunnel, **kwargs)
            if str(member.name).startswith("cashpilot-m3-p3"):
                _tripped(staged)  # its watchdog stops it once its last copy moved
            return moved

        def stop(self, *args, **kwargs):
            if self.name == "cashpilot-m1-p3" and proxy_tunnel._tunnel_id_of(self) != staged.id:
                raise APIError("500 Server Error: stop timed out")
            return real_stop(self, *args, **kwargs)

        with (
            patch.object(proxy_tunnel, "_clone_into", clone_into),
            patch.object(FakeContainer, "stop", stop),
            pytest.raises(APIError, match="stop timed out"),
        ):
            proxy_tunnel.start("m2", 3, _socks(), None)
        m3 = docker.named("cashpilot-m3-p3")
        assert proxy_tunnel._tunnel_id_of(m3) != staged.id, "m3 moved"
        assert {"cashpilot-m1-p3", "cashpilot-m3-p3"} <= proxy_tunnel.held()
        assert m3.status != "running"

    def test_a_held_copy_whose_watchdog_stop_failed_is_stopped_by_the_next_heartbeat(self, docker):
        # As above: m1 moved out of the staged tunnel, which then tripped, and
        # Docker refused m1's stop. m1 keeps its watchdog hold but runs on in
        # the new shared tunnel, which never tripped, so the heartbeat's trip
        # check (_hold_tripped) never looks at it. The next beats stop it.
        for slug in ("m1", "m2", "m3"):
            _deploy(slug)
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        _made_by_an_older_worker(old)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final, restart_policy={"Name": "unless-stopped"})
        for slug in ("m1", "m3"):
            _place_in_staged(docker.named(proxy_tunnel.earner_name(slug, 3)), staged)
        real_clone, real_stop = proxy_tunnel._clone_into, FakeContainer.stop
        refuse = {"on": True}

        def clone_into(client, member, tunnel, **kwargs):
            moved = real_clone(client, member, tunnel, **kwargs)
            if str(member.name).startswith("cashpilot-m3-p3"):
                _tripped(staged)
            return moved

        def stop(self, *args, **kwargs):
            if refuse["on"] and self.name == "cashpilot-m1-p3" and proxy_tunnel._tunnel_id_of(self) != staged.id:
                raise APIError("500 Server Error: stop timed out")
            return real_stop(self, *args, **kwargs)

        with (
            patch.object(proxy_tunnel, "_clone_into", clone_into),
            patch.object(FakeContainer, "stop", stop),
            pytest.raises(APIError, match="stop timed out"),
        ):
            proxy_tunnel.start("m2", 3, _socks(), None)
        m1 = docker.named("cashpilot-m1-p3")
        # Control: the failure left m1 running, held as the watchdog's, in a tunnel that runs untripped.
        assert m1.status == "running" and "cashpilot-m1-p3" in proxy_tunnel.tripped_copies()
        tunnel = docker.by_id[proxy_tunnel._tunnel_id_of(m1)]
        assert tunnel.id != staged.id and tunnel.status == "running"
        assert not proxy_tunnel.tripped(docker, tunnel)
        refuse["on"] = False  # Docker answers again
        for _ in range(3):
            rows = {row["slug"]: row for row in _heartbeat()}
        assert "cashpilot-m1-p3" in proxy_tunnel.held() and "cashpilot-m1-p3" in proxy_tunnel.tripped_copies()
        assert docker.named("cashpilot-m1-p3").status != "running", "a watchdog-held copy never runs on"
        assert rows["m1"]["status"] != "running" and rows["m1"]["tripped"]
        # The owner's copy in the same tunnel is untouched, and m1's owner can still start it.
        assert docker.named("cashpilot-m2-p3").status == "running"
        proxy_tunnel.start("m1", 3, _socks(), None)
        assert docker.named("cashpilot-m1-p3").status == "running"
        assert "cashpilot-m1-p3" not in proxy_tunnel.held()
        _heartbeat()
        assert docker.named("cashpilot-m1-p3").status == "running"

    @staticmethod
    def _m1_held_with_its_trip_unrecorded(docker, marker=None):
        """m1 and m3 sit in a staged tunnel; m2's Start finishes it. The staged
        tunnel trips while m3 moves, after m1 moved. The disk refuses m1's trip
        record once (``marker``: TRIPPED_MARKER, or HELD_MARKER for its hold,
        written first) and Docker refuses m1's stop: m1 runs, with no trip
        record on disk, in a tunnel that never tripped. Returns the switch that
        lets Docker stop m1 again."""
        marker = marker or proxy_tunnel.TRIPPED_MARKER
        for slug in ("m1", "m2", "m3"):
            _deploy(slug)
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        _made_by_an_older_worker(old)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final, restart_policy={"Name": "unless-stopped"})
        for slug in ("m1", "m3"):
            _place_in_staged(docker.named(proxy_tunnel.earner_name(slug, 3)), staged)
        real_clone, real_stop, write = proxy_tunnel._clone_into, FakeContainer.stop, proxy_tunnel._write_names
        refuse = {"stop": True, "record": True}

        def clone_into(client, member, tunnel, **kwargs):
            moved = real_clone(client, member, tunnel, **kwargs)
            if str(member.name).startswith("cashpilot-m3-p3"):
                _tripped(staged)
            return moved

        def stop(self, *args, **kwargs):
            if refuse["stop"] and self.name == "cashpilot-m1-p3" and proxy_tunnel._tunnel_id_of(self) != staged.id:
                raise APIError("500 Server Error: stop timed out")
            return real_stop(self, *args, **kwargs)

        def refuse_once(path, names):
            if refuse["record"] and path == marker and "cashpilot-m1-p3" in names:
                refuse["record"] = False
                raise OSError("disk refused the write")
            return write(path, names)

        with (
            patch.object(proxy_tunnel, "_clone_into", clone_into),
            patch.object(FakeContainer, "stop", stop),
            patch.object(proxy_tunnel, "_write_names", refuse_once),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("m2", 3, _socks(), None)
        m1 = docker.named("cashpilot-m1-p3")
        # Control: m1 runs, held, with no trip record, in a tunnel that runs untripped.
        assert not refuse["record"], "the trip record was refused"
        assert m1.status == "running"
        on_disk = proxy_tunnel._read_names(proxy_tunnel.HELD_MARKER)
        assert ("cashpilot-m1-p3" in on_disk) is (marker == proxy_tunnel.TRIPPED_MARKER)
        assert "cashpilot-m1-p3" in proxy_tunnel.held()  # memory counts
        assert "cashpilot-m1-p3" not in proxy_tunnel._read_names(proxy_tunnel.TRIPPED_MARKER)
        tunnel = docker.by_id[proxy_tunnel._tunnel_id_of(m1)]
        assert tunnel.id != staged.id and not proxy_tunnel.tripped(docker, tunnel)
        return refuse

    @pytest.mark.parametrize("marker", ["TRIPPED_MARKER", "HELD_MARKER"], ids=["trip-record", "hold"])
    def test_a_trip_hold_whose_record_and_stop_both_failed_is_stopped_and_recorded_later(self, docker, marker):
        # Nothing on disk says a trip holds m1 (nor, for "hold", that it is
        # stopped at all). The next beats still stop it and write both records,
        # so the cap never starts it.
        refuse = self._m1_held_with_its_trip_unrecorded(docker, getattr(proxy_tunnel, marker))
        refuse["stop"] = False  # Docker and the disk answer again
        for _ in range(3):
            rows = {row["slug"]: row for row in _heartbeat()}
        assert docker.named("cashpilot-m1-p3").status != "running", "a watchdog-held copy never runs on"
        assert "cashpilot-m1-p3" in proxy_tunnel._read_names(proxy_tunnel.TRIPPED_MARKER), "recorded on a later beat"
        assert "cashpilot-m1-p3" in proxy_tunnel.held()
        assert rows["m1"]["tripped"] and docker.named("cashpilot-m2-p3").status == "running"
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("m1", 3, _socks(), None, unless_tripped=True)
        # Its owner's Start runs it, and no beat stops it again.
        proxy_tunnel.start("m1", 3, _socks(), None)
        _heartbeat()
        assert docker.named("cashpilot-m1-p3").status == "running"
        assert "cashpilot-m1-p3" not in proxy_tunnel.held() | proxy_tunnel.tripped_copies()

    def test_a_trip_record_the_disk_cannot_read_hides_no_trip_kept_in_memory(self, docker):
        refuse = self._m1_held_with_its_trip_unrecorded(docker)
        refuse["stop"] = False
        read = proxy_tunnel._read_names

        def unreadable_trips(path):
            if path == proxy_tunnel.TRIPPED_MARKER:
                raise OSError("not text")
            return read(path)

        with patch.object(proxy_tunnel, "_read_names", unreadable_trips):
            for _ in range(3):
                rows = {row["slug"]: row for row in _heartbeat()}
        assert docker.named("cashpilot-m1-p3").status != "running", "a watchdog-held copy never runs on"
        assert rows["m1"]["tripped"]

    def test_a_trip_hold_the_disk_never_takes_keeps_the_copy_stopped(self, docker):
        """The disk refuses m1's hold on every write: memory is its only record, and every beat and the cap read it."""
        refuse = self._m1_held_with_its_trip_unrecorded(docker, proxy_tunnel.HELD_MARKER)
        refuse["stop"] = False
        write = proxy_tunnel._write_names

        def never_held(path, names):
            if path == proxy_tunnel.HELD_MARKER and "cashpilot-m1-p3" in names:
                raise OSError("disk refused the write")
            return write(path, names)

        with patch.object(proxy_tunnel, "_write_names", never_held):
            for _ in range(3):
                _heartbeat()
                assert docker.named("cashpilot-m1-p3").status != "running"
            with pytest.raises(proxy_tunnel.TunnelTripped):
                proxy_tunnel.start("m1", 3, _socks(), None, unless_tripped=True)
            proxy_tunnel.start("m2", 3, _socks(), None, unless_tripped=True)  # a sibling
            _heartbeat()
        assert docker.named("cashpilot-m1-p3").status != "running"

    def test_an_owner_redeploy_clears_a_trip_hold_kept_in_memory(self, docker):
        refuse = self._m1_held_with_its_trip_unrecorded(docker, proxy_tunnel.HELD_MARKER)
        refuse["stop"] = False
        _deploy("m1")
        for _ in range(2):
            _heartbeat()
        assert docker.named("cashpilot-m1-p3").status == "running"
        assert "cashpilot-m1-p3" not in proxy_tunnel.held() | proxy_tunnel.tripped_copies()

    def test_a_trip_record_unreadable_right_after_a_beat_writes_it_still_stops_the_copy(self, docker):
        refuse = self._m1_held_with_its_trip_unrecorded(docker)
        refuse["stop"] = False
        read, write, written = proxy_tunnel._read_names, proxy_tunnel._write_names, []

        def written_then_unreadable(path, names):
            result = write(path, names)
            if path == proxy_tunnel.TRIPPED_MARKER and "cashpilot-m1-p3" in names:
                written.append(path)
            return result

        def unreadable_once_written(path):
            if path == proxy_tunnel.TRIPPED_MARKER and written:
                raise OSError("not text")
            return read(path)

        with (
            patch.object(proxy_tunnel, "_write_names", written_then_unreadable),
            patch.object(proxy_tunnel, "_read_names", unreadable_once_written),
        ):
            _heartbeat()
        assert written and docker.named("cashpilot-m1-p3").status != "running"

    def test_a_recorded_trip_whose_stop_docker_refused_is_retried_from_memory(self, docker):
        """A beat writes m1's records, and Docker refuses its stop again. Later the trip record cannot be read:
        the retry does not depend on it, and once Docker answers, m1 stops."""
        refuse = self._m1_held_with_its_trip_unrecorded(docker)
        refuse["stop"] = False
        m1 = docker.named("cashpilot-m1-p3")
        with patch.object(m1, "stop", side_effect=APIError("500 Server Error: stop timed out")):
            _heartbeat()  # records written, stop refused again
        assert "cashpilot-m1-p3" in proxy_tunnel._read_names(proxy_tunnel.TRIPPED_MARKER)
        assert m1.status == "running"
        read = proxy_tunnel._read_names

        def trips_unreadable(path):
            if path == proxy_tunnel.TRIPPED_MARKER:
                raise OSError("not text")
            return read(path)

        with patch.object(proxy_tunnel, "_read_names", trips_unreadable):
            _heartbeat()
        assert docker.named("cashpilot-m1-p3").status != "running"
        _heartbeat()
        assert not proxy_tunnel._trips_unrecorded  # on disk and stopped: memory let it go
        assert "cashpilot-m1-p3" in proxy_tunnel.tripped_copies()

    def test_a_trip_record_already_written_is_flushed_before_the_hold_counts_as_recorded(self):
        """The record already names m1, but the write that said so may not be on disk: its folder is flushed,
        and a flush that fails keeps the trip in memory for the beats."""
        proxy_tunnel._write_names(proxy_tunnel.TRIPPED_MARKER, {"cashpilot-m1-p3"})
        sync = proxy_tunnel._sync_folder

        def trips_not_flushed(path):
            if path == proxy_tunnel.TRIPPED_MARKER:
                raise proxy_tunnel._NotFlushed(errno.EIO, "folder not flushed")
            return sync(path)

        with (
            patch.object(proxy_tunnel, "_sync_folder", trips_not_flushed),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel._hold_for_trip("cashpilot-m1-p3")
        assert "cashpilot-m1-p3" in proxy_tunnel._trips_unrecorded

    def test_a_new_trip_stops_its_copy_when_the_stop_record_cannot_be_read(self, docker):
        _deploy("m1")
        m1, tunnel = docker.named("cashpilot-m1-p3"), docker.named("cashpilot-tunnel-p3")
        _tripped(tunnel)
        read = proxy_tunnel._read_names

        def held_unreadable(path):
            if path == proxy_tunnel.HELD_MARKER:
                raise OSError(13, "Permission denied")
            return read(path)

        with patch.object(proxy_tunnel, "_read_names", held_unreadable):
            _heartbeat()
        assert m1.status != "running"
        assert "cashpilot-m1-p3" in proxy_tunnel.tripped_copies()
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("m1", 3, _socks(), None, unless_tripped=True)

    def test_an_owner_start_whose_cleared_stop_is_not_flushed_drops_the_trip_too(self, docker):
        # The owner's Start clears m1's stop; the file is replaced but its folder
        # not flushed, and the Start goes on. Its trip hold, kept in memory, goes
        # too: no later beat writes it, and the cap may start m1 after its stop.
        refuse = self._m1_held_with_its_trip_unrecorded(docker)
        refuse["stop"] = False
        sync, failed = proxy_tunnel._sync_folder, []

        def not_flushed_once(path):
            if path == proxy_tunnel.HELD_MARKER and not failed:
                failed.append(path)
                raise proxy_tunnel._NotFlushed(errno.EIO, "folder not flushed")
            return sync(path)

        with patch.object(proxy_tunnel, "_sync_folder", not_flushed_once):
            proxy_tunnel.start("m1", 3, _socks(), None)
        assert failed and docker.named("cashpilot-m1-p3").status == "running"
        _heartbeat()
        assert docker.named("cashpilot-m1-p3").status == "running"
        assert "cashpilot-m1-p3" not in proxy_tunnel.tripped_copies()
        proxy_tunnel.stop("m1", 3)  # the cap's stop
        proxy_tunnel.start("m1", 3, _socks(), None, unless_tripped=True)
        assert docker.named("cashpilot-m1-p3").status == "running"

    @pytest.mark.parametrize("refused", ["HELD_MARKER", "TRIPPED_MARKER"])
    def test_a_redeploy_whose_last_record_write_fails_is_not_stopped_by_the_heartbeat(self, docker, refused):
        # A trip held m1; its owner redeploys it, and the new earner runs. The
        # deploy then clears the stop and the trip record, and the disk refuses
        # one of those writes. One record left alone never stops the new earner.
        _deploy("m1")
        tunnel = docker.named(proxy_tunnel.shared_tunnel_name(3))
        _tripped(tunnel)
        _heartbeat()
        assert "cashpilot-m1-p3" in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        write = proxy_tunnel._write_names
        deployed = []

        def refuse_once(path, names):
            if deployed and path == getattr(proxy_tunnel, refused) and "cashpilot-m1-p3" not in names:
                deployed.clear()
                raise OSError("disk refused the write")
            return write(path, names)

        real_commit = proxy_tunnel._commit

        def commit(*args, **kwargs):
            real_commit(*args, **kwargs)
            deployed.append(True)  # the new earner runs and is recorded: the last clears follow

        with patch.object(proxy_tunnel, "_write_names", refuse_once), patch.object(proxy_tunnel, "_commit", commit):
            _deploy("m1")
        assert not deployed, "the write was refused"
        m1 = docker.named("cashpilot-m1-p3")
        assert m1.status == "running"
        for _ in range(2):
            _heartbeat()
        assert docker.named("cashpilot-m1-p3").status == "running", "the owner's redeploy runs"

    def test_a_redeploy_clears_its_trip_record_under_the_marker_lock(self, docker):
        # The trip record is one file for every proxy, and deploys of other
        # proxies run at the same time. A clear that reads and writes it
        # outside the lock drops a trip recorded in between.
        _deploy("m1")
        _tripped(docker.named(proxy_tunnel.shared_tunnel_name(3)))
        _heartbeat()
        assert "cashpilot-m1-p3" in proxy_tunnel.tripped_copies()
        clear, locked = proxy_tunnel._clear_trip_record, []

        def clear_and_check(name):
            locked.append(proxy_tunnel._held_lock.locked())
            clear(name)

        with patch.object(proxy_tunnel, "_clear_trip_record", clear_and_check):
            _deploy("m1")

        assert locked and all(locked), locked
        assert "cashpilot-m1-p3" not in proxy_tunnel.tripped_copies()

    def test_a_legacy_copy_waiting_on_a_held_shared_tunnel_reports_its_failed_replacement(self, docker):
        _deploy("m1")
        shared = docker.named(proxy_tunnel.shared_tunnel_name(3))
        _made_by_an_older_worker(shared)
        shared.attrs["Created"] = "2020-01-01T00:00:00Z"
        proxy_tunnel.stop("m1", 3)  # every copy in the shared tunnel is held
        _made_by_an_older_worker(_legacy_pair(docker, "m2", proxy=_socks()))
        docker.named(proxy_tunnel.earner_name("m2", 3)).stop()

        def no_local_image(**kwargs):
            raise APIError("no local image")

        with (
            patch.object(orchestrator, "_pull_until", side_effect=lambda *a: APIError("registry unavailable")),
            patch.object(docker, "create", side_effect=no_local_image),
        ):
            rows = {row["slug"]: row for row in _heartbeat()}
        row = rows["m2"]
        legacy = docker.named(proxy_tunnel.tunnel_name("m2", 3))
        assert set(proxy_tunnel._replace_failed) == {shared.id, legacy.id}, "the shared tunnel keeps the cooldown"
        reason = proxy_tunnel._replace_failed[shared.id].reason
        assert row["status"] != "running" and row.get("recovery_skipped") == reason == "no local image"
        assert "recovery_skipped" not in rows["m1"]
        proxy_tunnel._replace_failed.clear()  # the next try, with the registry back
        for _ in range(3):
            rows = _heartbeat()
        row = next(e for e in rows if e["slug"] == "m2")
        assert "recovery_skipped" not in row
        assert not proxy_tunnel._replace_waiting

    @pytest.mark.parametrize("settings", ["saved", "sent"])
    def test_the_caps_start_resumes_a_cap_held_copy_whose_tunnel_needs_replacing(self, docker, settings):
        # The cap stopped honeygain; its shared tunnel was made by an older
        # worker, so the start replaces it. Nothing tripped.
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)  # the cap's stop
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        proxy = None if settings == "saved" else _socks()
        proxy_tunnel.start("honeygain", 3, proxy, None, unless_tripped=True)
        honeygain = docker.named("cashpilot-honeygain-p3")
        assert honeygain.status == "running" and "cashpilot-honeygain-p3" not in proxy_tunnel.held()
        assert proxy_tunnel._tunnel_id_of(honeygain) == docker.named("cashpilot-tunnel-p3").id != old.id

    def test_control_a_trip_during_that_replacement_still_refuses_the_caps_start(self, docker):
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)  # the cap's stop
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        real = proxy_tunnel._move_members

        def move_members(client, source, *args, **kwargs):
            if source.id == old.id and old.status == "running":
                _tripped(old)  # its watchdog stops it while the replacement runs
            return real(client, source, *args, **kwargs)

        with (
            patch.object(proxy_tunnel, "_move_members", move_members),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("honeygain", 3, None, None, unless_tripped=True)
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert docker.named("cashpilot-honeygain-p3").status != "running"


class TestCodeRabbitRoundFifteenFollowups:
    """Findings from the sixth review of 2026-12-01."""

    @pytest.mark.parametrize("entry", ["heartbeat", "start"])
    def test_a_tripped_staged_tunnel_keeps_its_trip_when_the_final_name_is_free(self, docker, entry):
        # A worker exit left m1 and m3 in the staged tunnel and no tunnel under
        # the final name; then the staged tunnel's watchdog tripped. Finishing
        # the change starts it again, which clears its trip exit code: the trip
        # is recorded on its copies first, and only their owners' Starts run them.
        for slug in ("m1", "m2", "m3"):
            _deploy(slug)
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final)
        for slug in ("m1", "m2", "m3"):
            _place_in_staged(docker.named(proxy_tunnel.earner_name(slug, 3)), staged)
        old.remove()
        staged.attrs["Created"] = "2020-01-01T00:00:00Z"
        _tripped(staged)
        if entry == "heartbeat":
            for _ in range(3):
                _heartbeat()
        else:
            proxy_tunnel.start("m2", 3, None, None)  # m2's owner's Start: m2 runs, the others stay held
            assert docker.named("cashpilot-m2-p3").status == "running"
        for slug in ("m1", "m3"):
            name = proxy_tunnel.earner_name(slug, 3)
            assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
            assert docker.named(name).status != "running"

    def test_a_running_staged_tunnel_with_no_final_holds_copies_on_lost_watchdog_state(self, docker):
        _deploy_isolated()
        staged = docker.named(OWN_TUNNEL)
        name = proxy_tunnel.earner_name("bitping", 3)
        staged.rename(OWN_TUNNEL + proxy_tunnel.STAGED_SUFFIX)
        _gate(docker, staged).remove(force=True)

        with pytest.raises(proxy_tunnel._StagedUnusable):
            proxy_tunnel._finish_staged(docker, staged, None, OWN_TUNNEL)

        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert docker.named(name).status == "exited"

    def test_a_redeploy_aside_waits_while_its_copy_is_half_moved(self, docker):
        # The copy's redeploy went through (Docker kept the old earner aside),
        # then a worker exit stopped its move after the original went aside
        # and before the clone took the name. The free name is the move's to
        # finish, never the older aside's.
        rounds = TestCodeRabbitRoundTwelveFollowups()
        name = rounds.NAME
        current, aside, _ = rounds._committed_redeploy_aside(docker)
        real_rename = FakeContainer.rename

        def rename(container, new_name):
            if new_name == name and str(container.name) == name + proxy_tunnel.STAGED_SUFFIX:
                raise _ReplacementInterrupted
            return real_rename(container, new_name)

        with patch.object(FakeContainer, "rename", rename), pytest.raises(_ReplacementInterrupted):
            proxy_tunnel.start("bitping", 3, None, None)
        clone = docker.named(name + proxy_tunnel.STAGED_SUFFIX)
        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is current
        just_now = datetime.now(UTC).isoformat()
        clone.attrs["Created"] = current.attrs["Created"] = just_now
        _heartbeat()  # the move is too young for move recovery yet
        assert docker.named(name + orchestrator.REPLACED_SUFFIX) is aside, "the older aside never takes the name"
        assert aside.status != "running"
        clone.attrs["Created"] = current.attrs["Created"] = "2020-01-01T00:00:00Z"
        for _ in range(3):
            _heartbeat()
        assert docker.named(name) is clone

    @pytest.mark.parametrize("pending", [True, False], ids=["pending", "control-settled"])
    def test_the_empty_original_of_a_pending_promotion_is_kept(self, docker, pending):
        # The empty-tunnel sweep never removes the tunnel a pending promotion
        # names: it is what the promotion goes back to. The heartbeat settles
        # promotions before it sweeps; this holds even when that did not run.
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final)
        _place_in_staged(docker.named("cashpilot-m1-p3"), staged)
        if pending:
            proxy_tunnel._record_pair(proxy_tunnel.PROMOTION_MARKER, final, str(old.id), str(staged.id))
        proxy_tunnel._drop_empty_shared(orchestrator._get_client(), old)
        assert (old.id in docker.by_id) is pending

    def test_a_start_with_settings_recovers_a_pending_promotion_before_reclaiming_a_retired_tunnel(self, docker):
        # A worker exit left a recorded promotion with the old tunnel already
        # under its backup name (the final name free) and m1 in the staged
        # tunnel, beside an older retired tunnel that still holds m2. The
        # promotion is settled first: the retired one never takes the name.
        _deploy("m1")
        _deploy("m2")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final)
        staged.start()
        _place_in_staged(docker.named("cashpilot-m1-p3"), staged)
        retired = docker.create(name=final + proxy_tunnel.RETIRED_SUFFIX, image=IMAGE, labels=dict(old.labels))
        retired.files = dict(old.files)
        _place_in_staged(docker.named("cashpilot-m2-p3"), retired)
        proxy_tunnel._record_pair(proxy_tunnel.PROMOTION_MARKER, final, str(old.id), str(staged.id))
        old.rename(proxy_tunnel._replacement_backup_name(final, old))
        proxy_tunnel.start("m1", 3, _socks(), None)
        assert docker.named(final) is staged
        assert not proxy_tunnel._read_names(proxy_tunnel.PROMOTION_MARKER)
        assert docker.named("cashpilot-m1-p3").status == "running"


class TestCodeRabbitRoundSixteenFollowups:
    """Findings from the seventh review of 2026-12-01."""

    @staticmethod
    def _unreadable_successor_of(original_id):
        """_remove_original as it is, but Docker times out on the successor's reload."""
        real = proxy_tunnel._remove_original

        def remove_original(client, original, replacement, **kwargs):
            if original.id == original_id:

                def timed_out():
                    raise requests.exceptions.ReadTimeout("Docker did not answer")

                replacement.reload = timed_out
            return real(client, original, replacement, **kwargs)

        return remove_original

    def test_a_redeploy_whose_successor_docker_cannot_read_is_undone(self, docker):
        # As a successor that exited: no proof it is ready, so the copy before it comes back.
        _deploy("m1")
        old = docker.named("cashpilot-m1-p3")
        with (
            patch.object(proxy_tunnel, "_remove_original", self._unreadable_successor_of(old.id)),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            _deploy("m1")
        assert docker.named("cashpilot-m1-p3") is old

    def test_a_copy_move_whose_clone_docker_cannot_read_is_never_committed(self, docker):
        # The mirror: a clone Docker cannot read never counts as started, so the original stays.
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)  # the cap's stop
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        original = docker.named("cashpilot-honeygain-p3")
        with (
            patch.object(proxy_tunnel, "_remove_original", self._unreadable_successor_of(original.id)),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), None, unless_tripped=True)
        assert original.id in docker.by_id
        assert "original-removed" not in str(proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER))
        # The Start failed, so the cap's stop stands: held, and nothing of it runs.
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()
        assert docker.named("cashpilot-honeygain-p3").id == original.id
        assert all(c.status != "running" for c in docker.by_id.values() if c.name.startswith("cashpilot-honeygain-p3"))

    def test_a_trip_of_a_legacy_tunnel_refuses_the_caps_start_with_sent_settings(self, docker):
        # The cap held m2, still in its legacy tunnel. That tunnel trips while the
        # start prepares the shared one, and the heartbeat cannot record it while
        # the start holds the lock: the move into the shared tunnel must not run m2.
        _deploy("m1")
        legacy = _legacy_pair(docker, "m2", proxy=_socks())
        proxy_tunnel.stop("m2", 3)  # the cap's stop
        real = proxy_tunnel._ensure_tunnel

        def ensure_tunnel(*args, **kwargs):
            result = real(*args, **kwargs)
            _tripped(legacy)  # its watchdog stops it meanwhile
            return result

        with (
            patch.object(proxy_tunnel, "_ensure_tunnel", ensure_tunnel),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start("m2", 3, _socks(), None, unless_tripped=True)
        assert docker.named("cashpilot-m2-p3").status != "running"
        assert proxy_tunnel._tunnel_id_of(docker.named("cashpilot-m2-p3")) == legacy.id

    def test_control_the_caps_start_still_moves_a_legacy_copy_nothing_tripped(self, docker):
        _deploy("m1")
        _legacy_pair(docker, "m2", proxy=_socks())
        proxy_tunnel.stop("m2", 3)  # the cap's stop
        proxy_tunnel.start("m2", 3, _socks(), None, unless_tripped=True)
        m2 = docker.named("cashpilot-m2-p3")
        assert m2.status == "running"
        assert proxy_tunnel._tunnel_id_of(m2) == docker.named(proxy_tunnel.shared_tunnel_name(3)).id

    @pytest.mark.parametrize("when", ["as the clone starts", "as its stop is cleared"])
    @pytest.mark.parametrize("source", ["legacy-sent", "replaced-saved"])
    def test_a_source_trip_during_the_caps_final_copy_move_refuses_the_start(self, docker, source, when):
        # The cap held the copy, which is still in its old tunnel: a legacy one
        # (the start sends settings), or the shared one an older worker made,
        # which the start replaced, leaving the cap's held copy behind (saved
        # settings). That tunnel runs again, and Docker refuses every stop of it.
        # The start passed its last trip check; then the old tunnel tripped
        # while the copy moved: as its clone started, or as the cap's stop of
        # it was cleared. A trip seen before commit keeps the original. A
        # trip after commit holds the clone. Both refuse the cap's Start and
        # leave the copy stopped and the old tunnel's trip intact.
        if source == "legacy-sent":
            _deploy("m1")
            old = _legacy_pair(docker, "m2", proxy=_socks())
            slug, proxy = "m2", _socks()
        else:
            _deploy("honeygain")
            _deploy("earnfm")
            old = docker.named("cashpilot-tunnel-p3")
            _made_by_an_older_worker(old)
            slug, proxy = "honeygain", None
        name = proxy_tunnel.earner_name(slug, 3)
        original = docker.named(name)
        real_stop, real_carry, real_clear = FakeContainer.stop, proxy_tunnel._carry_redeploy, proxy_tunnel._set_held
        seen = []

        def stop(self, *args, **kwargs):
            if self is old and self.status == "running":
                raise APIError("500 Server Error: stop timed out")
            return real_stop(self, *args, **kwargs)

        def trip(clone_id):
            if not seen:
                seen.append(docker.by_id[clone_id].status if clone_id else "")
                _tripped(old)  # its watchdog stops it as the copy moves

        def carry_redeploy(client, copy, old_id, new_id):
            if copy == name and when == "as the clone starts":
                trip(new_id)
            return real_carry(client, copy, old_id, new_id)

        def set_held(copy, on, **kwargs):
            if copy == name and not on and when == "as its stop is cleared":
                trip(proxy_tunnel._recorded_containers().get(name))
            return real_clear(copy, on, **kwargs)

        proxy_tunnel.stop(slug, 3)  # the cap's stop
        if old.status != "running":
            old.start()  # Docker restarted it, or a person did
        with (
            patch.object(FakeContainer, "stop", stop),
            patch.object(proxy_tunnel, "_carry_redeploy", carry_redeploy),
            patch.object(proxy_tunnel, "_set_held", set_held),
            pytest.raises(proxy_tunnel.TunnelTripped),
        ):
            proxy_tunnel.start(slug, 3, proxy, None, unless_tripped=True)
        # Control: the trip came after the start's last check, with the clone running.
        assert seen == ["running"]
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert all(c.status != "running" for c in docker.by_id.values() if str(c.name).startswith(name))
        if when == "as the clone starts":
            assert docker.named(name) is original
            assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        else:
            assert proxy_tunnel._tunnel_id_of(docker.named(name)) != old.id
        assert old.id in docker.by_id and proxy_tunnel.tripped(orchestrator._get_client(), old)
        # The next heartbeat keeps it so, and the owner's Start runs it again.
        _heartbeat()
        assert docker.named(name).status != "running"
        proxy_tunnel.start(slug, 3, proxy, None)
        assert docker.named(name).status == "running" and name not in proxy_tunnel.held()

    def test_a_younger_legacy_copy_gets_a_turn_while_an_older_one_keeps_failing(self, docker):
        # m2 and m3 are legacy copies waiting on the same held shared tunnel.
        # m2, the older, fails its own move every time: after the cooldown m3
        # must be tried, not m2 again.
        _deploy("m1")
        shared = docker.named(proxy_tunnel.shared_tunnel_name(3))
        _made_by_an_older_worker(shared)
        shared.attrs["Created"] = "2020-01-01T00:00:00Z"
        proxy_tunnel.stop("m1", 3)  # every copy in the shared tunnel is held
        for slug, created in (("m2", "2021-01-01T00:00:00Z"), ("m3", "2022-01-01T00:00:00Z")):
            legacy = _legacy_pair(docker, slug, proxy=_socks())
            _made_by_an_older_worker(legacy)
            legacy.attrs["Created"] = created
            docker.named(proxy_tunnel.earner_name(slug, 3)).stop()
        tried = []

        def migrate_proxy(client, pid, tunnels, **kwargs):
            tried.append(str(tunnels[0].name))
            if tunnels[0].name == proxy_tunnel.tunnel_name("m2", 3):
                raise proxy_tunnel.ProxyTunnelError("m2 cannot move")
            return True

        with patch.object(proxy_tunnel, "_migrate_proxy", migrate_proxy):
            proxy_tunnel._replace_restarting_tunnels()
            assert shared.id in proxy_tunnel._replace_failed, "the shared tunnel keeps its cooldown"
            rows = {row["slug"]: row for row in _heartbeat()}
            assert rows["m2"]["recovery_skipped"] == "m2 cannot move"
            assert "recovery_skipped" not in rows["m3"]
            for tid, failure in list(proxy_tunnel._replace_failed.items()):
                proxy_tunnel._replace_failed[tid] = proxy_tunnel._ReplacementFailure(
                    failure.attempted_at - proxy_tunnel.STAGED_STALE_SECONDS - 1,
                    failure.source_id,
                    failure.reason,
                )
            proxy_tunnel._replace_restarting_tunnels()
        assert tried == [proxy_tunnel.tunnel_name("m2", 3), proxy_tunnel.tunnel_name("m3", 3)]

    @pytest.mark.parametrize("settings", ["saved", "sent"])
    def test_the_caps_start_succeeds_when_only_the_old_tunnels_cleanup_fails(self, docker, settings):
        # The copy moved and runs in the new tunnel; Docker then refuses to
        # remove the old one. The start succeeded, and the old tunnel waits.
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)  # the cap's stop
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        real = proxy_tunnel._remove_original

        def remove_original(client, original, replacement, **kwargs):
            if original.id == old.id and not proxy_tunnel._members(client, original):
                raise APIError("Docker refused the removal")
            return real(client, original, replacement, **kwargs)

        with patch.object(proxy_tunnel, "_remove_original", remove_original):
            proxy_tunnel.start("honeygain", 3, None if settings == "saved" else _socks(), None, unless_tripped=True)
        honeygain = docker.named("cashpilot-honeygain-p3")
        assert honeygain.status == "running" and "cashpilot-honeygain-p3" not in proxy_tunnel.held()
        assert proxy_tunnel._tunnel_id_of(honeygain) == docker.named("cashpilot-tunnel-p3").id != old.id
        assert old.id in docker.by_id
        _heartbeat()  # Docker answers again: the empty old tunnel goes
        assert old.id not in docker.by_id

    def test_a_deploy_of_a_held_copy_never_starts_it_while_finishing_a_staged_tunnel(self, docker):
        # m1 is stopped by its owner; a worker exit left a staged tunnel with
        # m2 in it. Deploying m1 finishes that tunnel first, which must not
        # move m1: a move starts its clone and removes its original before the
        # deploy has anything to show.
        _deploy("m1")
        _deploy("m2")
        proxy_tunnel.stop("m1", 3)
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final)
        staged.attrs["Created"] = "2020-01-01T00:00:00Z"
        _place_in_staged(docker.named("cashpilot-m2-p3"), staged)
        real = proxy_tunnel._clone_into
        cloned = []

        def clone_into(client, member, tunnel, **kwargs):
            cloned.append(str(member.name))
            return real(client, member, tunnel, **kwargs)

        with patch.object(proxy_tunnel, "_clone_into", clone_into):
            _deploy("m1")
        assert "cashpilot-m1-p3" not in cloned
        m1 = docker.named("cashpilot-m1-p3")
        assert proxy_tunnel._tunnel_id_of(m1) == docker.named(final).id == staged.id

    def test_a_move_undone_after_its_clone_was_recorded_restores_the_saved_id(self, docker):
        # The clone passes the first readiness read, its ID is recorded, then
        # Docker times out on the last read: the move is undone. The saved ID
        # names the original again, and the next start needs no new approval.
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)  # the cap's stop
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        original = docker.named("cashpilot-honeygain-p3")
        real = proxy_tunnel._remove_original

        def remove_original(client, original_, replacement, **kwargs):
            if original_.id == original.id:
                reload = replacement.reload
                timeouts = iter([False, True])

                def second_read_times_out():
                    if next(timeouts, False):
                        raise requests.exceptions.ReadTimeout("Docker did not answer")
                    return reload()

                replacement.reload = second_read_times_out
            return real(client, original_, replacement, **kwargs)

        with (
            patch.object(proxy_tunnel, "_remove_original", remove_original),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), None, unless_tripped=True)
        assert docker.named("cashpilot-honeygain-p3").id == original.id
        assert proxy_tunnel._recorded_containers()["cashpilot-honeygain-p3"] == original.id
        assert not [
            k for k in proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER) if k.startswith("cashpilot-honeygain")
        ]
        proxy_tunnel.start("honeygain", 3, _socks(), None, unless_tripped=True)
        honeygain = docker.named("cashpilot-honeygain-p3")
        assert honeygain.status == "running" and honeygain.id != original.id

    @pytest.mark.parametrize("clone_left", [False, True])
    def test_recovery_closes_the_record_of_a_move_undone_by_a_worker_that_exited(self, docker, clone_left):
        # A worker exit right after the rollback: the original holds the name,
        # the record and the saved ID still name the clone. Recovery closes the
        # record and saves the original again, also when it must first remove
        # a clone Docker kept.
        _deploy("honeygain")
        original = docker.named("cashpilot-honeygain-p3")
        original.attrs["Created"] = "2020-01-01T00:00:00Z"
        clone_id = "c" * 64
        if clone_left:
            clone = docker.create(name="cashpilot-honeygain-p3-next", image=IMAGE, labels=dict(original.labels))
            clone.attrs["Created"] = "2020-01-01T00:00:00Z"
            clone_id = clone.id
        proxy_tunnel._record_pair(
            proxy_tunnel.MOVE_MARKER, "cashpilot-honeygain-p3", original.id, clone_id, phase="started-and-ready"
        )
        proxy_tunnel._record_container("cashpilot-honeygain-p3", clone_id)
        _heartbeat()
        records = [k for k in proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER) if k.startswith("cashpilot-honeygain")]
        assert not records
        assert proxy_tunnel._recorded_containers()["cashpilot-honeygain-p3"] == original.id
        assert docker.named("cashpilot-honeygain-p3").id == original.id and clone_id not in docker.by_id

    def test_a_watchdog_held_copy_whose_owner_start_fails_late_keeps_its_watchdog_hold(self, docker):
        # A peer's Start already cleared the tunnel's trip exit code, so the
        # record is the only proof of honeygain's watchdog hold. Its owner's
        # Start fails on the clone's last read: the record must come back, or
        # the cap could start it.
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        proxy_tunnel._hold_for_trip("cashpilot-honeygain-p3")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        original = docker.named("cashpilot-honeygain-p3")
        with (
            patch.object(proxy_tunnel, "_remove_original", self._unreadable_successor_of(original.id)),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("honeygain", 3, _socks(), None, unless_tripped=True)

    def test_an_undone_move_keeps_its_record_until_the_original_is_saved_again(self, docker):
        # The original holds the name again, but the disk refuses the saved ID:
        # the record stays, so recovery tries again instead of leaving a stale ID.
        _deploy("honeygain")
        original = docker.named("cashpilot-honeygain-p3")
        original.attrs["Created"] = "2020-01-01T00:00:00Z"
        clone_id = "c" * 64
        proxy_tunnel._record_pair(
            proxy_tunnel.MOVE_MARKER, "cashpilot-honeygain-p3", original.id, clone_id, phase="started-and-ready"
        )
        proxy_tunnel._record_container("cashpilot-honeygain-p3", clone_id)
        client = orchestrator._get_client()
        real = proxy_tunnel._write_names

        def refuse_saved_ids(path, names):
            if path == proxy_tunnel.CONTAINER_MARKER:
                raise OSError(errno.ENOSPC, "No space left on device")
            return real(path, names)

        with patch.object(proxy_tunnel, "_write_names", refuse_saved_ids):
            assert not proxy_tunnel._settle_undone_move(client, "cashpilot-honeygain-p3", original.id, clone_id)
        assert [k for k in proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER) if k.startswith("cashpilot-honeygain")]
        assert proxy_tunnel._settle_undone_move(client, "cashpilot-honeygain-p3", original.id, clone_id)
        assert proxy_tunnel._recorded_containers()["cashpilot-honeygain-p3"] == original.id
        assert not [
            k for k in proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER) if k.startswith("cashpilot-honeygain")
        ]

    def test_a_ready_legacy_tunnels_settings_replace_an_obsolete_shared_tunnel_with_no_exit(self, docker):
        # The shared tunnel an older worker made is down, and its saved settings
        # no longer prove an exit; the legacy pair's still do. As before this
        # change, the legacy settings make the new shared tunnel, so m2 moves.
        _deploy("m1")
        proxy_tunnel.stop("m1", 3)
        shared = docker.named(proxy_tunnel.shared_tunnel_name(3))
        _made_by_an_older_worker(shared)
        shared.stop()
        _legacy_pair(docker, "m2")
        real = proxy_tunnel.start_sidecar

        def start_sidecar(client, name, slug, proxy_id, proxy, own_ip, *args, files=None, **kwargs):
            if (files or {}).get("kind") != "tailscale":
                raise proxy_tunnel.ProxyTunnelError("no exit on the saved settings")
            return real(client, name, slug, proxy_id, proxy, own_ip, *args, files=files, **kwargs)

        with patch.object(proxy_tunnel, "start_sidecar", start_sidecar):
            moved = proxy_tunnel.migrate_legacy()
        assert moved == ["cashpilot-m2-p3"]
        new = docker.named(proxy_tunnel.shared_tunnel_name(3))
        assert new.files["kind"] == "tailscale"
        m2 = docker.named("cashpilot-m2-p3")
        assert m2.status == "running" and proxy_tunnel._tunnel_id_of(m2) == new.id

    def test_control_an_obsolete_shared_tunnel_with_a_proven_exit_keeps_its_own_settings(self, docker):
        _deploy("m1")
        shared = docker.named(proxy_tunnel.shared_tunnel_name(3))
        _made_by_an_older_worker(shared)
        kind = shared.files["kind"]
        _legacy_pair(docker, "m2")
        assert kind != "tailscale" and shared.status == "running"
        assert proxy_tunnel.migrate_legacy() == ["cashpilot-m2-p3"]
        new = docker.named(proxy_tunnel.shared_tunnel_name(3))
        assert new.id != shared.id and new.files["kind"] == kind

    @pytest.mark.parametrize("pending", [False, True])
    def test_an_empty_backup_goes_once_its_final_tunnel_is_gone(self, docker, pending):
        # A worker exit left the old tunnel empty under its backup name, and the
        # service's removal took the final tunnel. Nothing moves back into it,
        # so it goes (with a gate and proxy session if isolated); a pending
        # promotion keeps it, as that goes back to it (the control).
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        docker.named("cashpilot-m1-p3").remove(force=True)
        backup = proxy_tunnel._replacement_backup_name(final, old)
        if pending:
            proxy_tunnel._record_pair(proxy_tunnel.PROMOTION_MARKER, final, str(old.id), "s" * 64)
        old.rename(backup)
        proxy_tunnel._drop_empty_shared(orchestrator._get_client(), old)
        assert (old.id in docker.by_id) is pending

    def test_a_stale_staged_replacement_carries_the_recorded_address_when_the_final_name_is_free(self, docker):
        # The final tunnel is gone; a stale staged tunnel an older worker made
        # holds m1 and the box's recorded address. A Start with settings, the
        # address unknown this time, must carry it: an empty one turns off the
        # gate's own-address check.
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final)
        staged.attrs["Created"] = "2020-01-01T00:00:00Z"
        _made_by_an_older_worker(staged)
        staged.files["own_ip"] = "203.0.113.9"
        _place_in_staged(docker.named("cashpilot-m1-p3"), staged)
        old.remove(force=True)
        proxy_tunnel.start("m1", 3, _socks(), None)
        new = docker.named(final)
        assert new.id != staged.id and new.files["own_ip"] == "203.0.113.9"

    def test_recovery_removes_a_dead_clone_that_holds_the_name_and_restores_the_original(self, docker):
        # The clone's checked start failed and Docker left it dead under the
        # copy's name, the original aside. The copy is not held: recovery must
        # not try to start a dead container, but put the original back.
        _deploy("honeygain")
        original = docker.named("cashpilot-honeygain-p3")
        tunnel_id = proxy_tunnel._tunnel_id_of(original)
        original.stop()
        original.attrs["Created"] = "2020-01-01T00:00:00Z"
        original.rename("cashpilot-honeygain-p3" + proxy_tunnel.MOVING_SUFFIX)
        clone = docker.create(
            name="cashpilot-honeygain-p3",
            image=IMAGE,
            labels=dict(original.labels),
            network_mode=f"container:{tunnel_id}",
        )
        clone.attrs["Created"] = "2020-01-01T00:00:00Z"
        clone.status = "dead"
        proxy_tunnel._record_pair(
            proxy_tunnel.MOVE_MARKER, "cashpilot-honeygain-p3", original.id, clone.id, phase="renamed"
        )
        proxy_tunnel.recover_moves(0)
        assert docker.named("cashpilot-honeygain-p3").id == original.id
        assert clone.id not in docker.by_id
        assert not [
            k for k in proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER) if k.startswith("cashpilot-honeygain")
        ]

    def test_a_replacement_carries_the_staged_address_when_the_final_tunnel_has_none(self, docker):
        # The final tunnel an older worker made has no recorded address; the
        # stale staged one beside it does. A Start with settings, the address
        # unknown this time, must carry the staged one.
        _deploy("m1")
        _deploy("m2")
        final = proxy_tunnel.shared_tunnel_name(3)
        current = docker.named(final)
        _made_by_an_older_worker(current)
        current.files["own_ip"] = ""
        staged = TestReplacementReadiness._staged_tunnel(docker, current, final)
        staged.attrs["Created"] = "2020-01-01T00:00:00Z"
        _made_by_an_older_worker(staged)
        staged.files["own_ip"] = "203.0.113.9"
        _place_in_staged(docker.named("cashpilot-m2-p3"), staged)
        proxy_tunnel.start("m1", 3, _socks(), None)
        new = docker.named(final)
        assert new.id not in (current.id, staged.id) and new.files["own_ip"] == "203.0.113.9"


class TestHeartbeatRecoveryFollowups:
    """Beads left by PR #977 on heartbeat recovery, readiness and promotion."""

    @staticmethod
    @contextlib.contextmanager
    def _start_settling_in_the_background(docker, *, starts: bool):
        """A heartbeat start Docker did not answer, whose settling waits until released."""
        release = threading.Event()
        entered = threading.Event()
        waiters = []
        real_await = orchestrator._await_start

        def await_start(*args):
            waiters.append(threading.current_thread())
            entered.set()
            assert release.wait(10)
            return real_await(*args)

        def settling():
            assert entered.wait(10), "no start settled in the background"
            return waiters

        with (
            TestCodeRabbitRoundElevenFollowups._start_answer_lost(docker, starts=starts),
            patch.object(orchestrator, "_await_start", await_start),
        ):
            try:
                yield release, settling
            finally:
                # Released even when the test fails, so no thread keeps the proxy's lock.
                release.set()
                for thread in waiters:
                    thread.join(10)

    def test_a_heartbeat_start_with_no_answer_never_waits_under_the_swap_lock(self, docker):
        # CashPilot-m485: status() holds _swap_lock for every proxy. A recovery
        # start Docker did not answer settles in the background, so the other
        # proxies' reports never wait for it (up to 120 s).
        _deploy("honeygain")
        earner = docker.named(NAME)
        earner.stop()  # a crash: not held, so the heartbeat starts it again
        with self._start_settling_in_the_background(docker, starts=True) as (release, settling):
            proxy_tunnel.status(collect_stats=False)
            waiters = settling()
            assert len(waiters) == 1 and waiters[0] is not threading.current_thread()
            assert not waiters[0].daemon  # a clean shutdown waits for it, as for the heartbeat's own thread
            assert not proxy_tunnel._swap_lock.locked()
            # The proxy's lock stays taken until the start settles.
            assert proxy_tunnel._deploy_lock(3).locked()
            release.set()
            waiters[0].join(10)
            assert not proxy_tunnel._deploy_lock(3).locked()
        assert earner.status == "running"

    def test_a_heartbeat_start_that_lands_after_its_tunnel_restarted_is_stopped(self, docker):
        # The start settles after status() returned: its tunnel's run is read
        # again once it has, so a start that joined a new run nobody proved stops.
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner.stop()
        with self._start_settling_in_the_background(docker, starts=True) as (release, settling):
            proxy_tunnel.status(collect_stats=False)
            waiters = settling()
            tunnel.attrs["State"]["StartedAt"] = "9999-01-01T00:00:00Z"  # restarted by hand meanwhile
            release.set()
            waiters[0].join(10)
        assert earner.status == "exited"
        assert not proxy_tunnel._deploy_lock(3).locked()

    def test_a_heartbeat_start_that_never_came_frees_the_proxy_for_the_next_beat(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        earner.stop()
        with (
            patch.object(orchestrator, "START_SETTLE_SECONDS", 0),
            self._start_settling_in_the_background(docker, starts=False) as (release, settling),
        ):
            proxy_tunnel.status(collect_stats=False)
            waiters = settling()
            release.set()
            waiters[0].join(10)
        assert earner.status == "exited" and not proxy_tunnel._deploy_lock(3).locked()
        # The next beat, with Docker answering again, starts it.
        proxy_tunnel.status(collect_stats=False)
        assert earner.status == "running"

    def test_control_an_owners_start_with_no_answer_still_waits(self, docker):
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner.stop()
        with (
            TestCodeRabbitRoundElevenFollowups._start_answer_lost(docker, starts=True),
            patch.object(orchestrator, "_await_start", wraps=orchestrator._await_start) as waited,
        ):
            assert proxy_tunnel._start_in_ready_run(earner, tunnel, "honeygain") is True
        waited.assert_called_once()
        assert earner.status == "running"

    def test_control_a_rollback_start_with_no_answer_still_waits(self, docker):
        # A failed redeploy's rollback (_put_old_back) goes on to restore or
        # clean up tunnels after this start, so it still watches the copy run.
        _deploy("honeygain")
        earner = docker.named(NAME)
        tunnel = docker.named("cashpilot-tunnel-p3")
        earner.stop()
        with (
            TestCodeRabbitRoundElevenFollowups._start_answer_lost(docker, starts=True),
            patch.object(orchestrator, "_await_start", wraps=orchestrator._await_start) as waited,
        ):
            proxy_tunnel._start_when_ready(earner, tunnel, "honeygain", ready=True)
        waited.assert_called_once()
        assert earner.status == "running"

    def test_a_held_peer_with_no_saved_id_never_blocks_the_heartbeat_replacement(self, docker):
        # CashPilot-41av: the heartbeat moves only the copies that should run, so
        # a held one (left in the old tunnel) is not checked as a move target, and
        # its missing saved ID must not keep the wanted copy from moving.
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("earnfm", 3)
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        proxy_tunnel._forget_container("cashpilot-earnfm-p3")
        _heartbeat()
        new = docker.named("cashpilot-tunnel-p3")
        assert new.id != old.id
        assert _member_ids(docker, new) == [NAME] and docker.named(NAME).status == "running"
        assert _member_ids(docker, old) == ["cashpilot-earnfm-p3"]
        assert proxy_tunnel.held() == {"cashpilot-earnfm-p3"}

    def test_control_a_wanted_copy_with_no_saved_id_still_blocks_it(self, docker):
        _deploy("honeygain")
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        proxy_tunnel._forget_container(NAME)
        _heartbeat()
        assert docker.named("cashpilot-tunnel-p3") is old
        assert _member_ids(docker, old) == [NAME]

    @staticmethod
    def _obsolete_final_and_staged(docker):
        _deploy("m1")
        _deploy("m2")
        final = proxy_tunnel.shared_tunnel_name(3)
        current = docker.named(final)
        _made_by_an_older_worker(current)
        staged = TestReplacementReadiness._staged_tunnel(docker, current, final)
        staged.attrs["Created"] = "2020-01-01T00:00:00Z"
        _made_by_an_older_worker(staged)
        _place_in_staged(docker.named("cashpilot-m2-p3"), staged)
        return current, staged

    def test_a_staged_tunnel_drives_the_retry_when_the_final_runs_with_no_exit(self, docker):
        # CashPilot-7pir: the final tunnel runs with no exit, so it never drives
        # the retry; the staged one must not defer to it, or neither recovers.
        current, staged = self._obsolete_final_and_staged(docker)
        tried = MagicMock()
        with (
            patch.object(docker, "ready", lambda c: c is not current),
            patch.object(proxy_tunnel, "_replace_restarting", tried),
        ):
            _heartbeat()
        assert [call.args[1] for call in tried.call_args_list] == [staged]

    def test_control_a_staged_tunnel_defers_to_a_final_that_drives_the_retry(self, docker):
        current, staged = self._obsolete_final_and_staged(docker)
        tried = MagicMock()
        with patch.object(proxy_tunnel, "_replace_restarting", tried):
            _heartbeat()
        assert [call.args[1] for call in tried.call_args_list] == [current]


class TestMemoryFollowups:
    """A trip hold kept in memory goes with its removed copy, and a held copy Docker cannot inspect still stops."""

    M1 = "cashpilot-m1-p3"

    @staticmethod
    def _held_unreadable():
        read = proxy_tunnel._read_names

        def held_unreadable(path):
            if path == proxy_tunnel.HELD_MARKER:
                raise OSError(13, "Permission denied")
            return read(path)

        return patch.object(proxy_tunnel, "_read_names", held_unreadable)

    def _m1_tripped_with_its_hold_in_memory(self, docker):
        """m1's tunnel trips while the stop record cannot be read: m1 stops, held in memory only."""
        _deploy("m1")
        _tripped(docker.named(proxy_tunnel.shared_tunnel_name(3)))
        with self._held_unreadable():
            _heartbeat()
        assert self.M1 in proxy_tunnel._trips_unrecorded
        assert docker.named(self.M1).status != "running"

    def test_a_removed_copy_drops_its_trip_hold_kept_in_memory(self, docker):
        """m1 is removed while the stop record still cannot be read. The next beat writes no hold back for it."""
        self._m1_tripped_with_its_hold_in_memory(docker)
        with self._held_unreadable():
            proxy_tunnel.remove("m1", 3)
        assert docker.named(self.M1) is None
        _heartbeat()
        assert self.M1 not in proxy_tunnel.held() | proxy_tunnel.tripped_copies()

    def test_a_removed_move_half_drops_the_copys_trip_hold_kept_in_memory(self, docker):
        """Only the moving half of m1 is left when the service is removed: the hold goes under the copy's name."""
        self._m1_tripped_with_its_hold_in_memory(docker)
        docker.named(self.M1).rename(self.M1 + proxy_tunnel.MOVING_SUFFIX)
        with self._held_unreadable():
            proxy_tunnel.remove_all("m1")
        assert not [c for c in docker.by_id.values() if c.name.startswith(self.M1)]
        _heartbeat()
        assert self.M1 not in proxy_tunnel.held() | proxy_tunnel.tripped_copies()

    def test_control_a_copy_docker_did_not_remove_keeps_its_trip_hold(self, docker):
        """Docker refuses the removal: the hold kept in memory stays, and the beat writes it."""
        self._m1_tripped_with_its_hold_in_memory(docker)
        m1 = docker.named(self.M1)
        with (
            self._held_unreadable(),
            patch.object(m1, "remove", side_effect=APIError("500 Server Error: removal refused")),
            pytest.raises(APIError),
        ):
            proxy_tunnel.remove_all("m1")
        _heartbeat()
        assert self.M1 in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    def test_a_held_copy_docker_cannot_inspect_is_still_stopped(self, docker):
        """A trip holds m1, which still runs. Docker's inspect fails once: m1 is stopped by its ID anyway."""
        _deploy("m1")
        m1 = docker.named(self.M1)
        proxy_tunnel._hold_for_trip(self.M1)
        assert m1.status == "running"
        with patch.object(m1, "reload", side_effect=[APIError("500 Server Error: inspect timed out"), None]):
            proxy_tunnel._stop_watchdog_held(docker, [m1], {self.M1})
        assert m1.status != "running"

    def test_control_a_copy_docker_cannot_inspect_and_no_trip_holds_keeps_running(self, docker):
        """Its owner's Start cleared the hold: a failed inspect stops nothing."""
        _deploy("m1")
        m1 = docker.named(self.M1)
        with patch.object(m1, "reload", side_effect=APIError("500 Server Error: inspect timed out")):
            proxy_tunnel._stop_watchdog_held(docker, [m1], {self.M1})
        assert m1.status == "running"


class TestClearsFollowups:
    """Clears of a trip hold that only half went through."""

    COPY = "cashpilot-bitping-p3"

    def _tripped_and_held(self, docker):
        _deploy_isolated()
        _tripped(docker.named(OWN_TUNNEL))
        _heartbeat()
        assert self.COPY in proxy_tunnel.held() and self.COPY in proxy_tunnel.tripped_copies()

    def test_a_beat_drops_a_trip_record_its_owners_start_could_not_clear(self, docker):
        """The owner's Start cleared the stop, but the disk refused the trip record.

        The next beat drops it, so the cap can stop and start the copy again."""
        self._tripped_and_held(docker)
        with _clearing_fails("TRIPPED_MARKER"):
            proxy_tunnel.start("bitping", 3, _socks(), None)
        earner = docker.named(self.COPY)
        assert earner.status == "running" and self.COPY not in proxy_tunnel.held()
        assert self.COPY in proxy_tunnel.tripped_copies()  # the record the disk kept
        _heartbeat()
        assert self.COPY not in proxy_tunnel.tripped_copies()
        assert earner.status == "running"
        proxy_tunnel.stop("bitping", 3)  # the cap's stop
        docker.named(OWN_TUNNEL).attrs["State"]["ExitCode"] = 0  # Docker's code of that stop, not the trip's
        proxy_tunnel.start("bitping", 3, _socks(), None, unless_tripped=True)
        assert docker.named(self.COPY).status == "running"

    def test_control_a_beat_keeps_a_trip_record_whose_hold_stands(self, docker):
        """A trip hold with both records stays: the cap's start is still refused, by the record alone."""
        self._tripped_and_held(docker)
        docker.named(OWN_TUNNEL).attrs["State"]["ExitCode"] = 0  # as after another copy's Start
        _heartbeat()
        assert self.COPY in proxy_tunnel.tripped_copies()
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, _socks(), None, unless_tripped=True)
        assert docker.named(self.COPY).status != "running"

    def test_control_a_beat_keeps_a_trip_record_with_a_pending_clear(self, docker):
        """A Start that died mid-clear left only the pending marker: the trip record stays."""
        self._tripped_and_held(docker)
        proxy_tunnel._write_names(proxy_tunnel.HELD_MARKER, {self.COPY + proxy_tunnel._WATCHDOG_CLEAR_SUFFIX})
        _heartbeat()
        assert self.COPY in proxy_tunnel.tripped_copies()
        assert self.COPY in proxy_tunnel._read_names(proxy_tunnel.TRIPPED_MARKER)

    def test_a_close_error_after_the_folder_flush_does_not_fail_the_clear(self, docker):
        """EINTR from closing the flushed folder undoes nothing: the Start's clear goes through."""
        self._tripped_and_held(docker)
        real_close = os.close
        folders = set()
        real_open = os.open

        def record_open(path, flags, *args, **kwargs):
            fd = real_open(path, flags, *args, **kwargs)
            if os.path.isdir(path):
                folders.add(fd)
            return fd

        def interrupted_close(fd):
            real_close(fd)
            if fd in folders:
                folders.discard(fd)
                raise OSError(errno.EINTR, "Interrupted system call")

        with (
            patch.object(proxy_tunnel.os, "open", record_open),
            patch.object(proxy_tunnel.os, "close", interrupted_close),
        ):
            proxy_tunnel._set_held(self.COPY, False, strict=True, strict_trip=True)
        assert self.COPY not in proxy_tunnel.held()
        assert self.COPY not in proxy_tunnel.tripped_copies()


class TestReadinessFollowups:
    """Beads left by PR #977 on the readiness checks around starts and removals."""

    @staticmethod
    def _empty_old_tunnel(docker, tunnel):
        labels = {k: v for k, v in tunnel.labels.items() if k != proxy_tunnel.LABEL_GATE}
        old = docker.create(name="cashpilot-tunnel-p3-old", image=IMAGE, labels=labels)
        old.start()
        return old

    def test_an_original_is_kept_when_the_successors_gate_exits_during_its_stop(self, docker):
        # CashPilot-u2p0: the stop takes up to 10 s, and the readiness read before
        # it says nothing about the gate after it: read again before the DELETE.
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        old = self._empty_old_tunnel(docker, tunnel)
        real_stop = old.stop

        def stop(*args, **kwargs):
            real_stop(*args, **kwargs)
            gate.stop()

        with (
            patch.object(old, "stop", stop),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel._remove_original(orchestrator._get_client(), old, tunnel)
        assert old.id in docker.by_id

    def test_an_original_whose_stop_failed_is_never_stopped_again_after_the_check(self, docker):
        # The first stop fails, so the original still runs: a second stop before
        # the DELETE would take seconds the check made after the first one never saw.
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        old = self._empty_old_tunnel(docker, tunnel)
        stops = []

        def stop(*args, **kwargs):
            stops.append(1)
            raise APIError("500 Server Error: stop timed out")

        with patch.object(old, "stop", stop):
            assert proxy_tunnel._remove_original(orchestrator._get_client(), old, tunnel) is True
        assert len(stops) == 1 and old.id not in docker.by_id

    def test_control_an_original_goes_when_the_successors_gate_stays_up(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        old = self._empty_old_tunnel(docker, tunnel)
        assert proxy_tunnel._remove_original(orchestrator._get_client(), old, tunnel) is True
        assert old.id not in docker.by_id


class TestPausedFollowups:
    """A move starts a clone only once Docker shows its original down."""

    def test_a_paused_copy_docker_does_not_stop_is_not_moved(self, docker):
        """Docker leaves a paused copy paused. Unpaused later, it would run beside its clone."""
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        member = docker.named("cashpilot-honeygain-p3")
        member.status = "paused"  # the fake's stop leaves it paused, as Docker can when the stop fails
        started_before = list(docker.steps)
        with pytest.raises(proxy_tunnel.ProxyTunnelError, match="did not stop"):
            proxy_tunnel._clone_into(docker, member, tunnel)
        # No clone ran, not even briefly before being removed again.
        assert [s for s in docker.steps[len(started_before) :] if s[0] == "start"] == []
        assert docker.named("cashpilot-honeygain-p3") is member and member.status == "paused"
        assert not [c.name for c in docker.by_id.values() if c.name.endswith(("-next", "-moving"))]
        assert [
            c for c in docker.by_id.values() if proxy_tunnel._labels(c).get(proxy_tunnel.LABEL_SERVICE) == "honeygain"
        ] == [member]

    def test_control_a_stopped_copy_still_moves(self, docker):
        """An original Docker shows exited is proof enough: its clone takes the name."""
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        member = docker.named("cashpilot-honeygain-p3")
        member.stop()
        clone = proxy_tunnel._clone_into(docker, member, tunnel)
        assert docker.named("cashpilot-honeygain-p3") is clone and member.id not in docker.by_id


class TestPromotionRecoveryFollowups:
    """Beads left by PR #977 on recovering a tunnel promotion a worker exit interrupted."""

    @staticmethod
    def _promoted_but_not_cleared(docker):
        """A worker exit after the successor took the final name, before the record was cleared."""
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        _made_by_an_older_worker(old)
        successor = TestReplacementReadiness._staged_tunnel(docker, old, final)
        successor.start()
        proxy_tunnel._record_pair(proxy_tunnel.PROMOTION_MARKER, final, old.id, successor.id)
        old.rename(proxy_tunnel._replacement_backup_name(final, old))
        successor.rename(final)
        return final, old, successor

    def test_a_successor_that_is_no_longer_ready_gives_the_name_back(self, docker):
        # CashPilot-l5bv: the record is cleared only once the successor that
        # holds the final name is checked; one that lost its exit gives the
        # name back to the original, which still holds every copy.
        final, old, successor = self._promoted_but_not_cleared(docker)
        with patch.object(docker, "ready", lambda c: c is not successor):
            assert proxy_tunnel._recover_tunnel_promotion(orchestrator._get_client(), 3, None, final)
        assert docker.named(final) is old
        assert docker.named(final + proxy_tunnel.STAGED_SUFFIX) is successor
        assert _member_ids(docker, old) == ["cashpilot-m1-p3"]
        assert not proxy_tunnel._promotion_pending(final)

    def test_a_successor_a_copy_already_moved_into_keeps_the_name(self, docker):
        # The record can outlive a failed clear while copies move on: the name
        # goes back only while the original still holds every copy.
        final, old, successor = self._promoted_but_not_cleared(docker)
        _place_in_staged(docker.named("cashpilot-m1-p3"), successor)
        with patch.object(docker, "ready", lambda c: c is not successor):
            assert proxy_tunnel._recover_tunnel_promotion(orchestrator._get_client(), 3, None, final)
        assert docker.named(final) is successor
        assert _member_ids(docker, successor) == ["cashpilot-m1-p3"]

    def test_a_successor_docker_does_not_answer_for_keeps_the_name(self, docker):
        # An unread /run/ready is not a lost exit: the name stays where it is.
        final, old, successor = self._promoted_but_not_cleared(docker)
        with (
            patch.object(successor, "exec_run", side_effect=APIError("504 Server Error: Gateway Timeout")),
            pytest.raises(APIError),
        ):
            proxy_tunnel._recover_tunnel_promotion(orchestrator._get_client(), 3, None, final)
        assert docker.named(final) is successor
        assert docker.named(proxy_tunnel._replacement_backup_name(final, old)) is old
        assert proxy_tunnel._promotion_pending(final)  # read again by the next recovery

    def test_a_rollback_whose_record_cannot_be_cleared_says_so(self, docker):
        final, old, successor = self._promoted_but_not_cleared(docker)
        real_write = proxy_tunnel._write_names

        def write(path, names):
            if path == proxy_tunnel.PROMOTION_MARKER:
                raise OSError(errno.ENOSPC, "No space left on device")
            return real_write(path, names)

        with (
            patch.object(docker, "ready", lambda c: c is not successor),
            patch.object(proxy_tunnel, "_write_names", write),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel._recover_tunnel_promotion(orchestrator._get_client(), 3, None, final)
        assert docker.named(final) is old and proxy_tunnel._promotion_pending(final)

    def test_a_replayed_rollback_whose_record_cannot_be_cleared_says_so(self, docker):
        # The rollback renamed both but its clear failed: the retry finds the
        # original under the final name and must not report it settled either.
        final, old, successor = self._promoted_but_not_cleared(docker)
        successor.rename(final + proxy_tunnel.STAGED_SUFFIX)
        old.rename(final)
        real_write = proxy_tunnel._write_names

        def write(path, names):
            if path == proxy_tunnel.PROMOTION_MARKER:
                raise OSError(errno.ENOSPC, "No space left on device")
            return real_write(path, names)

        with (
            patch.object(docker, "ready", lambda c: c is not successor),
            patch.object(proxy_tunnel, "_write_names", write),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel._recover_tunnel_promotion(orchestrator._get_client(), 3, None, final)
        assert proxy_tunnel._promotion_pending(final)

    def test_a_replayed_promotion_whose_record_cannot_be_cleared_says_so(self, docker):
        final, old, successor = self._promoted_but_not_cleared(docker)
        successor.rename(final + proxy_tunnel.STAGED_SUFFIX)
        old.rename(final)  # interrupted before the renames: the ready successor is promoted again
        real_write = proxy_tunnel._write_names

        def write(path, names):
            if path == proxy_tunnel.PROMOTION_MARKER and not any(n.startswith(f"{final}@") for n in names):
                raise OSError(errno.ENOSPC, "No space left on device")  # only the clear fails
            return real_write(path, names)

        with (
            patch.object(proxy_tunnel, "_write_names", write),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel._recover_tunnel_promotion(orchestrator._get_client(), 3, None, final)
        assert docker.named(final) is successor and proxy_tunnel._promotion_pending(final)

    def test_control_a_ready_successor_keeps_the_name(self, docker):
        final, old, successor = self._promoted_but_not_cleared(docker)
        assert proxy_tunnel._recover_tunnel_promotion(orchestrator._get_client(), 3, None, final)
        assert docker.named(final) is successor
        assert docker.named(proxy_tunnel._replacement_backup_name(final, old)) is old
        assert not proxy_tunnel._promotion_pending(final)

    def test_a_record_whose_renames_cannot_finish_is_kept(self, docker):
        final, old, successor = self._promoted_but_not_cleared(docker)
        real_rename = FakeContainer.rename

        def rename(self, name):
            if self is old and name == final:
                raise APIError("500 Server Error: rename refused")
            return real_rename(self, name)

        with (
            patch.object(docker, "ready", lambda c: c is not successor),
            patch.object(FakeContainer, "rename", rename),
            pytest.raises(APIError, match="rename refused"),
        ):
            proxy_tunnel._recover_tunnel_promotion(orchestrator._get_client(), 3, None, final)
        assert proxy_tunnel._promotion_pending(final)
        assert docker.named(final) is successor  # put back as it was

    @staticmethod
    def _beats(docker, count, *, reboot=False):
        """Heartbeats past every retry cooldown, after a reboot if asked (every container stopped)."""
        if reboot:
            for container in docker.by_id.values():
                container.stop()
        now = time.monotonic()
        for _ in range(count):
            with patch.object(proxy_tunnel.time, "monotonic", lambda at=now: at):
                _heartbeat()
            now += proxy_tunnel.STAGED_STALE_SECONDS + 1

    @staticmethod
    def _runs_in_a_current_final(docker, final, name="cashpilot-m1-p3"):
        copy = docker.named(name)
        tunnel = docker.by_id.get(proxy_tunnel._tunnel_id_of(copy))
        return (
            copy.status == "running"
            and tunnel is not None
            and tunnel.name == final
            and not proxy_tunnel._replaced_before_use(tunnel)
        )

    @pytest.mark.parametrize("reboot", [False, True], ids=["daemon stays up", "reboot"])
    @pytest.mark.parametrize("obsolete", [True, False], ids=["older worker", "current"])
    def test_a_free_final_name_with_a_backup_holding_every_copy_recovers(self, docker, obsolete, reboot):
        # CashPilot-t9t6 (1): already recovered (_reclaim_retired); kept as coverage.
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        if obsolete:
            _made_by_an_older_worker(old)
        old.rename(proxy_tunnel._replacement_backup_name(final, old))
        self._beats(docker, 6, reboot=reboot)
        assert self._runs_in_a_current_final(docker, final)

    @pytest.mark.parametrize("reboot", [False, True], ids=["daemon stays up", "reboot"])
    def test_a_recorded_promotion_with_the_copy_in_the_staged_tunnel_recovers(self, docker, reboot):
        # CashPilot-t9t6 (2): already recovered (_recover_tunnel_promotion); kept as coverage.
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        _made_by_an_older_worker(old)
        staged = TestReplacementReadiness._staged_tunnel(docker, old, final)
        staged.attrs["Created"] = "2020-01-01T00:00:00Z"
        staged.start()
        earner = docker.named("cashpilot-m1-p3")
        _place_in_staged(earner, staged)
        earner.start()
        proxy_tunnel._record_pair(proxy_tunnel.PROMOTION_MARKER, final, old.id, staged.id)
        self._beats(docker, 6, reboot=reboot)
        assert self._runs_in_a_current_final(docker, final)

    @pytest.mark.parametrize("reboot", [False, True], ids=["daemon stays up", "reboot"])
    @pytest.mark.parametrize("obsolete", [True, False], ids=["older worker", "current"])
    def test_a_populated_backup_behind_an_empty_obsolete_final_recovers(self, docker, obsolete, reboot):
        # CashPilot-t9t6 (3): no copy in the empty obsolete tunnel wants to run, so
        # nothing replaced it, and the backup would not move into it: neither recovered.
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        if obsolete:
            _made_by_an_older_worker(old)
        old.rename(proxy_tunnel._replacement_backup_name(final, old))
        empty = docker.create(name=final, image=IMAGE, labels=dict(old.labels))
        empty.files = dict(old.files)
        empty.start()
        _made_by_an_older_worker(empty)
        self._beats(docker, 6, reboot=reboot)
        assert self._runs_in_a_current_final(docker, final)
        assert empty.id not in docker.by_id
        assert (old.id in docker.by_id) is not obsolete  # a current one keeps working under the final name


class TestStopFollowups:
    """A clone Docker will not stop never keeps running behind a trip."""

    @staticmethod
    def _gate_trip_with_a_refused_hold_and_stop(docker):
        """A Start moves bitping 3; its clone ran behind a gate that tripped, Docker refuses every stop of the
        clone, and the disk refuses the hold. The copy's name, its original, the clone and the error."""
        _deploy_isolated()
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None  # an old resolver: a Start moves it
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        write = proxy_tunnel._write_names
        made = {}

        def reject_after_the_gate_trip(client, copy_name, old_id, clone_id):
            clone = made["clone"] = docker.by_id[clone_id]
            destination = docker.by_id[proxy_tunnel._tunnel_id_of(clone)]
            _gate(docker, destination).files["/run/tripped"] = ""
            clone.stop = MagicMock(side_effect=APIError("Docker refused this stop"))
            raise proxy_tunnel.ProxyTunnelError("could not carry the redeploy record")

        def refuse_held_marker(path, names):
            if path == proxy_tunnel.HELD_MARKER:
                raise OSError("could not write the hold")
            return write(path, names)

        with (
            patch.object(proxy_tunnel, "_carry_redeploy", reject_after_the_gate_trip),
            patch.object(proxy_tunnel, "_write_names", refuse_held_marker),
            pytest.raises(proxy_tunnel.ProxyTunnelError) as raised,
        ):
            proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)
        return name, original, made["clone"], raised.value

    def test_a_live_move_removes_a_clone_it_can_neither_stop_nor_hold(self, docker):
        """The clone would keep running behind the trip until recovery. Docker kills it as it removes it, and
        the original stays aside, stopped, under the move record."""
        name, original, clone, error = self._gate_trip_with_a_refused_hold_and_stop(docker)

        assert isinstance(error, proxy_tunnel.TunnelTripped)
        assert clone.id not in docker.by_id
        assert not [c.name for c in docker.by_id.values() if name in c.name and c.status == "running"]
        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original and original.status == "exited"
        assert [r.rsplit("@", 1)[-1] for r in proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)] == ["tripped"]

    def test_recovery_holds_and_restores_the_original_of_that_move(self, docker):
        """Recovery, even after a restart lost the hold kept in memory, holds the copy first and puts it back
        stopped: the cap's start is refused."""
        name, original, _, _ = self._gate_trip_with_a_refused_hold_and_stop(docker)
        proxy_tunnel._trips_unrecorded.clear()

        assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)

    @staticmethod
    def _interrupted_move(docker):
        """A Start moved bitping 3 and the worker died after its clone's checked start, before the original went."""
        _deploy_isolated()
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        record = proxy_tunnel._record_pair

        def die_after_checked_start(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                raise SystemExit("worker died before retiring the original")

        with patch.object(proxy_tunnel, "_record_pair", die_after_checked_start), pytest.raises(SystemExit):
            proxy_tunnel.start("bitping", 3, None, None)
        clone = docker.named(name)
        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original and clone.status == "running"
        return name, original, clone, docker.named(OWN_TUNNEL)

    @pytest.mark.parametrize("sign", ["trip file", "tripped record"])
    def test_recovery_removes_a_rejected_clone_docker_will_not_stop(self, docker, sign):
        """The hold is on disk, but Docker refuses every stop of the clone. Recovery used to stop there, every
        pass, so the move never settled. Now the removal kills the clone, then the original comes back held."""
        name, original, clone, destination = self._interrupted_move(docker)
        if sign == "trip file":
            _gate(docker, destination).files["/run/tripped"] = ""
        else:
            proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="tripped")
        clone.stop = MagicMock(side_effect=APIError("Docker refused this stop"))

        assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert clone.id not in docker.by_id and (name, False) in docker.removals  # its volumes kept
        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)

    def test_recovery_keeps_a_clone_it_cannot_stop_while_the_hold_is_not_on_disk(self, docker):
        """Without the hold on disk nothing goes: the cap would start an original put back unheld."""
        name, original, clone, destination = self._interrupted_move(docker)
        _gate(docker, destination).files["/run/tripped"] = ""
        clone.stop = MagicMock(side_effect=APIError("Docker refused this stop"))
        write = proxy_tunnel._write_names

        def refuse_held_marker(path, names):
            if path == proxy_tunnel.HELD_MARKER:
                raise OSError("could not write the hold")
            return write(path, names)

        with patch.object(proxy_tunnel, "_write_names", refuse_held_marker):
            assert proxy_tunnel.recover_moves(0) == []

        assert docker.named(name) is clone and docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original
        assert proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)

    def test_a_live_move_keeps_the_clone_when_no_record_of_the_trip_reaches_the_disk(self, docker):
        """The disk refuses the hold and the move record too. The clone, still in the tunnel that tripped, is
        the last sign of that trip a restarted worker could read: it is not removed."""
        record = proxy_tunnel._record_pair

        def refuse_the_tripped_record(path, *ids, **kwargs):
            if kwargs.get("phase") == "tripped":
                raise proxy_tunnel.ProxyTunnelError("could not write the move record")
            return record(path, *ids, **kwargs)

        with patch.object(proxy_tunnel, "_record_pair", refuse_the_tripped_record):
            name, original, clone, error = self._gate_trip_with_a_refused_hold_and_stop(docker)

        assert isinstance(error, proxy_tunnel.TunnelTripped)
        assert clone.id in docker.by_id and docker.named(name) is clone
        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original and original.status == "exited"

    def test_recovery_keeps_the_clone_when_the_original_is_gone(self, docker):
        """The original goes (removed by hand) while recovery holds the move. The clone, held and refusing its
        stop, is then the only copy left: it is not removed."""
        name, original, clone, destination = self._interrupted_move(docker)
        _gate(docker, destination).files["/run/tripped"] = ""
        clone.stop = MagicMock(side_effect=APIError("Docker refused this stop"))
        hold = proxy_tunnel._hold_move_for_trip

        def hold_then_lose_the_original(*args, **kwargs):
            hold(*args, **kwargs)
            original.remove(force=True)

        with patch.object(proxy_tunnel, "_hold_move_for_trip", hold_then_lose_the_original):
            assert proxy_tunnel.recover_moves(0) == []

        assert docker.named(name) is clone
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    def test_recovery_never_restores_an_original_docker_will_not_stop(self, docker):
        """The original was started again by hand while aside, and Docker refuses its stop. Put back under its
        name, it would run held: nothing goes this pass."""
        name, original, clone, destination = self._interrupted_move(docker)
        _gate(docker, destination).files["/run/tripped"] = ""
        original.status = "running"
        original.stop = MagicMock(side_effect=APIError("Docker refused this stop"))

        assert proxy_tunnel.recover_moves(0) == []

        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original
        assert clone.id in docker.by_id and clone.status != "running"
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    def test_a_live_move_keeps_the_clone_when_the_original_is_gone(self, docker):
        """The original, aside, is removed by hand during the move. The clone Docker will not stop is then the
        only copy left: it is not removed."""
        stop_quietly = proxy_tunnel._stop_quietly

        def lose_the_original_first(container):
            for c in list(docker.by_id.values()):
                if c.name.endswith(proxy_tunnel.MOVING_SUFFIX):
                    c.remove(force=True)
            return stop_quietly(container)

        with patch.object(proxy_tunnel, "_stop_quietly", lose_the_original_first):
            name, _, clone, error = self._gate_trip_with_a_refused_hold_and_stop(docker)

        assert isinstance(error, proxy_tunnel.TunnelTripped)
        assert clone.id in docker.by_id and docker.named(name) is clone

    def test_recovery_keeps_the_clone_while_the_original_is_being_removed(self, docker):
        """Docker shows the original as being removed: there is nothing to put back, so its clone stays."""
        name, original, clone, destination = self._interrupted_move(docker)
        _gate(docker, destination).files["/run/tripped"] = ""
        clone.stop = MagicMock(side_effect=APIError("Docker refused this stop"))
        original.status = "removing"

        assert proxy_tunnel.recover_moves(0) == []

        assert clone.id in docker.by_id and docker.named(name) is clone
        assert name in proxy_tunnel.held() & proxy_tunnel.tripped_copies()

    def test_recovery_records_a_trip_whose_hold_the_disk_refuses(self, docker):
        """Recovery reads the destination's exit 86 but cannot write the hold. The move record keeps the trip,
        so a restarted worker whose gate lost that exit still holds the copy."""
        name, original, clone, destination = self._interrupted_move(docker)
        _tripped(_gate(docker, destination))
        write = proxy_tunnel._write_names

        def refuse_held_marker(path, names):
            if path == proxy_tunnel.HELD_MARKER:
                raise OSError("could not write the hold")
            return write(path, names)

        with patch.object(proxy_tunnel, "_write_names", refuse_held_marker):
            assert proxy_tunnel.recover_moves(0) == []

        assert proxy_tunnel._move_record(name)[-1] == "tripped"


class TestLivenessFollowups:
    """Recovery of a move never retries for good what Docker keeps refusing."""

    @pytest.fixture
    def interrupted_move(self, docker):
        # A worker died after the clone proved its start in the new tunnel.
        _deploy_isolated()
        source = docker.named(OWN_TUNNEL)
        source.attrs["HostConfig"]["Dns"] = None
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        record = proxy_tunnel._record_pair

        def die_after_checked_start(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                raise SystemExit("worker died before retiring the original")

        with patch.object(proxy_tunnel, "_record_pair", die_after_checked_start), pytest.raises(SystemExit):
            proxy_tunnel.start("bitping", 3, None, None)
        return name, original, docker.named(name), source, docker.named(OWN_TUNNEL)

    def test_a_destination_gate_docker_cannot_read_holds_and_undoes_the_move(self, docker, interrupted_move):
        """The gate of the tunnel the clone ran in cannot be read, every pass.

        A trip there is not ruled out, so the copy is held as the watchdog's,
        and the original takes its name back, stopped. Only the owner's Start
        runs it again; the cap's start is refused."""
        name, original, clone, _, destination = interrupted_move
        gate = proxy_tunnel.gate_name(destination.labels[proxy_tunnel.LABEL_GATE])
        get = docker.get

        def refuse_the_gate(key):
            if key == gate:
                raise APIError("500 Server Error: inspect failed")
            return get(key)

        with patch.object(docker, "get", refuse_the_gate):
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and original.status == "exited"
        assert clone.id not in docker.by_id and not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)
        proxy_tunnel.start("bitping", 3, None, None)
        assert docker.named(name).status == "running" and name not in proxy_tunnel.held()

    def test_a_clone_docker_refuses_to_start_gives_the_original_back(self, docker, interrupted_move):
        """A stale clone Docker refuses to start (its volume is gone) is not
        retried for good: it goes, and the original is the copy again."""
        name, original, clone, _, _ = interrupted_move
        clone.stop()
        docker.broken.add(clone.id)

        assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and clone.id not in docker.by_id
        assert not proxy_tunnel._read_names(proxy_tunnel.MOVE_MARKER)
        assert name not in proxy_tunnel.held() and name not in proxy_tunnel.tripped_copies()
        proxy_tunnel.start("bitping", 3, None, None)
        assert docker.named(name).status == "running"

    def test_a_refused_clone_start_behind_a_trip_holds_the_original(self, docker, interrupted_move):
        """The tunnel the clone ran in may have tripped (its trip file cannot be
        read): the original comes back held as the watchdog's."""
        name, original, clone, _, destination = interrupted_move
        clone.stop()
        docker.broken.add(clone.id)
        seen = iter([False, None])  # clear before the start, unknown at the rollback
        trip_seen = proxy_tunnel._trip_seen

        def read(client, tunnel):
            result = trip_seen(client, tunnel)
            return next(seen, None) if tunnel is destination and result is False else result

        with patch.object(proxy_tunnel, "_trip_seen", read):
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        with pytest.raises(proxy_tunnel.TunnelTripped):
            proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)

    @pytest.mark.parametrize("why", ["refused", "unanswered", "unanswered-no-such-host", "no-such-process"])
    def test_control_a_start_that_may_still_work_keeps_the_move(self, docker, interrupted_move, why):
        """A start Docker refused for another reason, or did not answer, is tried again next pass. A gateway's
        "no such host" is no answer either, and "no such process" says nothing of the clone's own parts."""
        name, original, clone, _, _ = interrupted_move
        clone.stop()
        status = 500 if why in ("refused", "no-such-process") else 502
        text = {"unanswered-no-such-host": "upstream lookup: no such host", "no-such-process": "no such process"}.get(
            why, "start failed"
        )
        error = APIError("start failed", response=MagicMock(status_code=status), explanation=text)
        assert text in str(error)

        with patch.object(proxy_tunnel, "_started_or_raise", side_effect=error):
            assert proxy_tunnel.recover_moves(0) == []

        assert docker.named(name) is clone and docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original
        assert proxy_tunnel._move_record(name)[-1] == "started-and-ready"

    def test_a_source_trip_after_the_first_read_holds_the_original_of_a_refused_start(self, docker, interrupted_move):
        """The source's gate writes /run/tripped while Docker refuses the clone's start, and shows no exit yet.
        The original ran behind it: put back, it is held as the watchdog's."""
        name, original, clone, source, _ = interrupted_move
        clone.stop()
        docker.broken.add(clone.id)
        source_gate = _gate(docker, source)
        assert source_gate.status == "running"
        start = clone.start

        def trips_while_refused():
            source_gate.files["/run/tripped"] = ""
            start()

        with patch.object(clone, "start", trips_while_refused):
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    def test_one_lost_gate_read_is_read_again_before_any_hold(self, docker, interrupted_move):
        """A single gateway timeout on the destination gate's first read is no trip: read again, the move ends."""
        name, original, clone, _, destination = interrupted_move
        gate = proxy_tunnel.gate_name(destination.labels[proxy_tunnel.LABEL_GATE])
        get, lost = docker.get, iter([True])

        def lose_one_answer(key):
            if key == gate and next(lost, False):
                raise APIError("lost", response=MagicMock(status_code=504))
            return get(key)

        with patch.object(docker, "get", lose_one_answer):
            assert proxy_tunnel.recover_moves(0) == [f"removed {name}{proxy_tunnel.MOVING_SUFFIX}"]

        assert docker.named(name) is clone and original.id not in docker.by_id
        assert name not in proxy_tunnel.held()

    def test_a_destination_trip_is_held_when_the_source_cannot_be_read(self, docker, interrupted_move):
        """The source's gate cannot be read, every pass, but the destination shows its trip: the copy is held
        and its clone stopped all the same."""
        name, original, clone, source, destination = interrupted_move
        _tripped(_gate(docker, destination))
        source_gate = proxy_tunnel.gate_name(source.labels[proxy_tunnel.LABEL_GATE])
        get = docker.get

        def refuse_the_source_gate(key):
            if key == source_gate:
                raise APIError("500 Server Error: inspect failed")
            return get(key)

        with patch.object(docker, "get", refuse_the_source_gate), contextlib.suppress(Exception):
            proxy_tunnel.recover_moves(0)

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert clone.status != "running"

    def test_a_trip_file_read_that_fails_for_a_pass_never_lets_the_move_commit(self, docker, interrupted_move):
        """The gate wrote /run/tripped, and its reads fail for one pass while readiness reads fine. The move is
        not committed through it: the next pass reads the trip and holds the copy."""
        name, original, clone, _, destination = interrupted_move
        gate = _gate(docker, destination)
        gate.files["/run/tripped"] = ""
        reads, failing = gate.exec_run, {"now": True}

        def fail_this_pass(cmd, demux=False):
            if cmd[:2] == ["test", "-e"] and failing["now"]:
                raise APIError("500 Server Error: exec failed")
            return reads(cmd, demux=demux)

        with patch.object(gate, "exec_run", fail_this_pass):
            assert proxy_tunnel.recover_moves(0) == []
            assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original
            assert name not in proxy_tunnel.held()
            failing["now"] = False
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize("sign", ["exit 86", "trip file", "tripped record"])
    def test_a_destination_trip_is_held_when_the_source_tunnel_cannot_be_read(self, docker, interrupted_move, sign):
        """Docker cannot look up the source tunnel, every pass, but the destination shows its trip (its exit 86,
        or /run/tripped before that exit): held."""
        name, original, clone, source, destination = interrupted_move
        if sign == "exit 86":
            _tripped(_gate(docker, destination))
        elif sign == "trip file":
            _gate(docker, destination).files["/run/tripped"] = ""
        else:  # an earlier pass could not write the hold, only the move record
            proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="tripped")
        get = docker.get

        def refuse_the_source(key):
            if key == source.id:
                raise APIError("504 Server Error: inspect timed out")
            return get(key)

        with patch.object(docker, "get", refuse_the_source), contextlib.suppress(Exception):
            proxy_tunnel.recover_moves(0)

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert clone.status != "running"

    def test_an_owed_hold_is_written_before_the_source_gate_is_read(self, docker, interrupted_move):
        """The move record owes a hold ("tripped"), the destination reads clean, and Docker cannot inspect the
        source's gate, every pass. The hold is written and the clone stopped all the same."""
        name, original, clone, source, _ = interrupted_move
        proxy_tunnel._record_pair(proxy_tunnel.MOVE_MARKER, name, original.id, clone.id, phase="tripped")
        source_gate = proxy_tunnel.gate_name(source.labels[proxy_tunnel.LABEL_GATE])
        get = docker.get

        def refuse_the_source_gate(key):
            if key == source_gate:
                raise APIError("500 Server Error: inspect failed")
            return get(key)

        with patch.object(docker, "get", refuse_the_source_gate), contextlib.suppress(Exception):
            proxy_tunnel.recover_moves(0)

        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()
        assert clone.status != "running"

    def test_a_source_trip_found_at_the_rollback_is_kept_when_its_hold_is_refused(self, docker, interrupted_move):
        """The source trips while Docker refuses the clone's start, and the disk refuses the hold. The move record
        keeps the trip, so the next pass still owes the hold even once the source no longer shows it."""
        name, original, clone, source, _ = interrupted_move
        clone.stop()
        docker.broken.add(clone.id)
        source_gate = _gate(docker, source)
        start, write = clone.start, proxy_tunnel._write_names

        def trips_while_refused():
            source_gate.files["/run/tripped"] = ""
            start()

        def refuse_held_marker(path, names):
            if path == proxy_tunnel.HELD_MARKER:
                raise OSError("could not write the hold")
            return write(path, names)

        with (
            patch.object(clone, "start", trips_while_refused),
            patch.object(proxy_tunnel, "_write_names", refuse_held_marker),
        ):
            assert proxy_tunnel.recover_moves(0) == []

        assert proxy_tunnel._move_record(name)[-1] == "tripped"
        assert docker.named(name + proxy_tunnel.MOVING_SUFFIX) is original

    def test_a_trip_file_that_stays_unreadable_is_held_after_a_few_passes(self, docker, interrupted_move):
        """The gate's /run/tripped cannot be read, pass after pass, while readiness reads fine. The move waits a
        few passes, then the trip is not ruled out: held and undone, so it never waits for good."""
        name, original, clone, _, destination = interrupted_move
        gate = _gate(docker, destination)
        reads = gate.exec_run

        def never_readable(cmd, demux=False):
            if cmd[:2] == ["test", "-e"]:
                raise APIError("500 Server Error: exec failed")
            return reads(cmd, demux=demux)

        with patch.object(gate, "exec_run", never_readable):
            for _ in range(proxy_tunnel.UNREAD_TRIP_PASSES - 1):
                assert proxy_tunnel.recover_moves(0) == []
                assert name not in proxy_tunnel.held()
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held() and name in proxy_tunnel.tripped_copies()


class TestHeldCopyFollowups:
    """Beads left by PR #977 on held copies, redeploy asides and staged copies."""

    @staticmethod
    def _moved_but_not_retired(docker):
        """A worker exit after the last copy moved, before the old tunnel was retired."""
        _deploy("m1")
        final = proxy_tunnel.shared_tunnel_name(3)
        old = docker.named(final)
        new = TestReplacementReadiness._staged_tunnel(docker, old, final)
        new.start()
        earner = docker.named("cashpilot-m1-p3")
        _place_in_staged(earner, new)
        earner.start()
        old.rename(proxy_tunnel._replacement_backup_name(final, old))
        new.rename(final)
        return final, old, new

    def test_an_empty_backup_stops_while_its_replacement_is_down(self, docker):
        # CashPilot-u51d: the owner stopped the moved copy, so the replacement
        # is down and the backup cannot be removed (never before its successor
        # is ready); it must not keep the proxy session open meanwhile.
        final, old, new = self._moved_but_not_retired(docker)
        proxy_tunnel.stop("m1", 3)
        assert new.status != "running" and old.status == "running"
        _heartbeat()
        assert old.id in docker.by_id and old.status != "running"

    def test_control_an_empty_backup_goes_once_its_replacement_runs(self, docker):
        final, old, new = self._moved_but_not_retired(docker)
        _heartbeat()
        assert old.id not in docker.by_id

    def test_a_held_copy_whose_start_fails_late_stays_held_when_the_disk_refuses_writes(self, docker):
        # CashPilot-1rv3: the stop is cleared only once the move committed, so a
        # Start that fails on the clone's last read has no stop to put back, and
        # a disk that refuses that write cannot leave the original unheld.
        _deploy("honeygain")
        _deploy("earnfm")
        proxy_tunnel.stop("honeygain", 3)
        old = docker.named("cashpilot-tunnel-p3")
        _made_by_an_older_worker(old)
        original = docker.named("cashpilot-honeygain-p3")
        real_set_held = proxy_tunnel._set_held

        def set_held(name, on, **kwargs):
            if on and name == "cashpilot-honeygain-p3":
                return None  # the write fails (logged), as a best-effort hold does
            return real_set_held(name, on, **kwargs)

        with (
            patch.object(
                proxy_tunnel,
                "_remove_original",
                TestCodeRabbitRoundSixteenFollowups._unreadable_successor_of(original.id),
            ),
            patch.object(proxy_tunnel, "_set_held", set_held),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert docker.named("cashpilot-honeygain-p3").id == original.id and original.status != "running"
        assert "cashpilot-honeygain-p3" in proxy_tunnel.held()

    @staticmethod
    def _held_alone_in_an_old_tunnel(docker):
        """honeygain, stopped by its owner, alone in a tunnel an older worker made: its Start moves it."""
        _deploy("honeygain")
        proxy_tunnel.stop("honeygain", 3)
        _made_by_an_older_worker(docker.named("cashpilot-tunnel-p3"))
        return docker.named(NAME)

    @staticmethod
    def _running(docker, prefix):
        return [c for c in docker.by_id.values() if str(c.name).startswith(prefix) and c.status == "running"]

    def test_a_held_copy_whose_stop_cannot_be_cleared_keeps_its_original_and_no_tunnel_runs(self, docker):
        # CashPilot-1rv3: the stop is cleared inside the move, while the original
        # can still come back. A clear the disk refuses undoes the move: the
        # original stays, held, and no tunnel runs for a copy that is stopped.
        original = self._held_alone_in_an_old_tunnel(docker)
        real_set_held = proxy_tunnel._set_held

        def set_held(name, on, **kwargs):
            if not on and name == NAME:
                raise proxy_tunnel.ProxyTunnelError("could not record")
            return real_set_held(name, on, **kwargs)

        with (
            patch.object(proxy_tunnel, "_set_held", set_held),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="could not record"),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert docker.named(NAME).id == original.id and original.status != "running"
        assert NAME in proxy_tunnel.held()
        assert not self._running(docker, NAME) and not self._running(docker, "cashpilot-tunnel-p3")

    def test_a_tunnel_lost_while_the_stop_is_cleared_still_commits_the_start(self, docker):
        # The clear comes after the last readiness read: a tunnel lost during the
        # write is one lost just after the removal, which the heartbeat repairs.
        # No stop has to be written back, so no refused write leaves a failed
        # Start's copy unheld.
        original = self._held_alone_in_an_old_tunnel(docker)
        real_clear = proxy_tunnel._clear_held_for_start
        restores = []
        real_set_held = proxy_tunnel._set_held

        def set_held(name, on, **kwargs):
            if on and name == NAME:
                restores.append(name)
            return real_set_held(name, on, **kwargs)

        lost = []

        def tunnel_blips_meanwhile(name, **kwargs):
            # Down during the write, back by the time the original goes.
            result = real_clear(name, **kwargs)
            if name == NAME and docker.named(NAME + proxy_tunnel.MOVING_SUFFIX) is not None:
                clone = docker.named(NAME)
                lost.append(docker.by_id[clone.attrs["HostConfig"]["NetworkMode"].split(":", 1)[1]])
                lost[-1].status = "exited"
            return result

        real_remove = FakeContainer.remove

        def remove(self, force=False, v=False):
            if self is original:
                for tunnel in lost:
                    tunnel.status = "running"
            return real_remove(self, force=force, v=v)

        with (
            patch.object(proxy_tunnel, "_clear_held_for_start", tunnel_blips_meanwhile),
            patch.object(proxy_tunnel, "_set_held", set_held),
            patch.object(FakeContainer, "remove", remove),
        ):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert len(lost) == 1 and restores == [] and NAME not in proxy_tunnel.held()
        assert docker.named(NAME).id != original.id and original.id not in docker.by_id
        assert docker.named(NAME).status == "running"

    def test_a_worker_exit_before_the_stop_is_cleared_keeps_the_committed_copy_held(self, docker):
        # The worker proved the clone and committed before clearing its hold.
        # Recovery preserves the hold and stops the clone before retiring the original.
        original = self._held_alone_in_an_old_tunnel(docker)
        aside_then = []

        def worker_dies(name, **_kwargs):
            aside_then.append(docker.named(NAME + proxy_tunnel.MOVING_SUFFIX) is not None)
            raise _WorkerDied

        with patch.object(proxy_tunnel, "_clear_held_for_start", worker_dies), pytest.raises(_WorkerDied):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert aside_then == [True]  # it ended mid-move, the original still there
        clone = docker.named(NAME)
        assert proxy_tunnel._move_record(NAME)[-1] == "committed"
        _heartbeat()
        _heartbeat()
        assert NAME in proxy_tunnel.held()
        assert docker.named(NAME) is clone and not self._running(docker, NAME)
        assert original.id not in docker.by_id

    def test_a_worker_exit_after_the_stop_is_cleared_finishes_the_move(self, docker):
        # The worker ends after the stop was cleared, before the original went:
        # the copy is wanted, and recovery finishes its move.
        original = self._held_alone_in_an_old_tunnel(docker)
        real_remove = FakeContainer.remove

        def remove(self, force=False, v=False):
            if self is original:
                raise _WorkerDied
            return real_remove(self, force=force, v=v)

        with patch.object(FakeContainer, "remove", remove), pytest.raises(_WorkerDied):
            proxy_tunnel.start("honeygain", 3, _socks(), None)
        assert NAME not in proxy_tunnel.held()
        _heartbeat()
        _heartbeat()
        copy = docker.named(NAME)
        assert copy.id != original.id and copy.status == "running" and original.id not in docker.by_id

    @pytest.mark.parametrize("trip", [False, True])
    @pytest.mark.parametrize("beat_first", [False, True])
    def test_supplied_settings_recover_a_staged_copy_neither_tunnel_can_take(self, docker, beat_first, trip):
        # CashPilot-v9jc: the staged tunnel's own login expired, and the final
        # one has no resolver of its own (a checked start refuses it). A Start
        # that sends settings must build its copy a compliant tunnel from them,
        # not undo the staged copy into the final tunnel and fail.
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        staged = TestReplacementReadiness._staged_tunnel(docker, current, OWN_TUNNEL, dns=[proxy_tunnel.INNER_DNS])
        staged.labels[proxy_tunnel.LABEL_GATE] = "b" * 12
        staged.attrs["Created"] = "2020-01-01T00:00:00Z"
        staged.files["proxy_auth"] = "expired:login@"
        docker.broken_auth.add("expired:login@")
        earner = docker.named("cashpilot-bitping-p3")
        _place_in_staged(earner, staged)
        current.attrs["HostConfig"]["Dns"] = None
        if trip:
            _tripped(staged)  # its watchdog stopped it: never undone into a tunnel its copy cannot start in
        if beat_first:
            # A heartbeat finds the change stale first, and drops the empty final tunnel.
            current.attrs["Created"] = "2020-01-01T00:00:00Z"
            _heartbeat()
            assert current.id not in docker.by_id
        proxy_tunnel.start("bitping", 3, _socks(), None)
        new = docker.named(OWN_TUNNEL)
        assert new.id not in (current.id, staged.id) and new.kw["dns"] == [proxy_tunnel.INNER_DNS]
        clone = docker.named("cashpilot-bitping-p3")
        assert proxy_tunnel._tunnel_id_of(clone) == new.id and clone.status == "running"

    def test_a_staged_tunnel_no_tunnel_can_replace_leaves_no_gate_running(self, docker):
        # Its gate holds the proxy session, never for an inner that is down.
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        staged = TestReplacementReadiness._staged_tunnel(docker, current, OWN_TUNNEL, dns=[proxy_tunnel.INNER_DNS])
        staged.labels[proxy_tunnel.LABEL_GATE] = "b" * 12
        _place_in_staged(docker.named("cashpilot-bitping-p3"), staged)
        current.attrs["HostConfig"]["Dns"] = None
        started_gates = []

        def start_refused():
            started_gates.append(_gate(docker, staged).status)
            raise APIError("500 Server Error: start refused")

        staged.start = start_refused
        with pytest.raises(proxy_tunnel._StagedUnusable):
            proxy_tunnel._finish_staged(docker, staged, current, OWN_TUNNEL)
        assert started_gates == ["running"]  # its gate was up when the inner failed
        assert _gate(docker, staged).status != "running"

    @pytest.mark.parametrize("watchdog_trip", [False, True])
    def test_staged_readiness_failure_checks_the_new_inner_before_stopping_it(self, docker, watchdog_trip):
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        staged = TestReplacementReadiness._staged_tunnel(docker, current, OWN_TUNNEL, dns=[proxy_tunnel.INNER_DNS])
        staged.labels[proxy_tunnel.LABEL_GATE] = "b" * 12
        current.attrs["HostConfig"]["Dns"] = None
        copy = docker.named("cashpilot-bitping-p3")
        _place_in_staged(copy, staged)
        stop = staged.stop
        real_ready = proxy_tunnel._ready_with_gate

        def fail_readiness(client, tunnel):
            if tunnel is not staged:
                return real_ready(client, tunnel)
            assert staged.status == "running"
            if watchdog_trip:
                staged.files["/run/tripped"] = ""
            raise proxy_tunnel.ProxyTunnelError("staged tunnel did not become ready")

        def stop_inner(timeout=None):
            stop(timeout=timeout)
            if watchdog_trip:
                staged.files.pop("/run/tripped", None)
                staged.attrs["State"]["ExitCode"] = 137

        with (
            patch.object(proxy_tunnel, "_ready_with_gate", fail_readiness),
            patch.object(staged, "stop", stop_inner),
            pytest.raises(proxy_tunnel._StagedUnusable),
        ):
            proxy_tunnel._finish_staged(docker, staged, current, OWN_TUNNEL)

        assert _gate(docker, staged).status == "exited"
        assert (copy.name in proxy_tunnel.tripped_copies()) is watchdog_trip

    def test_watchdog_cleanup_stops_the_gate_when_the_member_list_fails(self, docker):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        name = "cashpilot-bitping-p3"
        with (
            patch.object(proxy_tunnel, "_members", side_effect=APIError("member listing failed")),
            proxy_tunnel._deploy_lock(3),
        ):
            proxy_tunnel._hold_copies_and_stop_gate(docker, tunnel, name)

        assert gate.status == "exited" and name in proxy_tunnel.tripped_copies()

    @pytest.mark.parametrize("replacement", [False, True], ids=["retry", "new-gate"])
    def test_watchdog_cleanup_retries_a_gate_docker_could_not_identify(self, docker, replacement):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        name = "cashpilot-bitping-p3"
        with (
            patch.object(
                proxy_tunnel, "_gate_of", side_effect=requests.exceptions.ReadTimeout("gate lookup timed out")
            ),
            proxy_tunnel._deploy_lock(3),
        ):
            proxy_tunnel._hold_copies_and_stop_gate(docker, tunnel, name)
            tunnel.stop()
        assert gate.status == "running" and name in proxy_tunnel.tripped_copies()

        if replacement:
            with proxy_tunnel._deploy_lock(3):
                proxy_tunnel._gate_up(docker, tunnel)
            gate = _gate(docker, tunnel)
        _heartbeat()

        assert _gate(docker, tunnel) is gate
        assert gate.status == ("running" if replacement else "exited")
        assert tunnel.id not in proxy_tunnel._pending_gate_stops

    @pytest.mark.parametrize("replacement", [False, True], ids=["retry", "new-gate"])
    def test_a_refused_watchdog_gate_stop_is_retried_without_removing_the_gate(self, docker, replacement):
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        name = "cashpilot-bitping-p3"
        with (
            patch.object(gate, "stop", side_effect=APIError("gate stop refused")),
            proxy_tunnel._deploy_lock(3),
        ):
            proxy_tunnel._hold_copies_and_stop_gate(docker, tunnel, name)
            tunnel.stop()
        assert gate.status == "running" and name in proxy_tunnel.tripped_copies()

        if replacement:
            gate.remove(force=True)
            proxy_tunnel._gate_up(docker, tunnel)
            gate = _gate(docker, tunnel)
        else:
            gate.stop = lambda **_: _tripped(gate)

        _heartbeat()

        assert _gate(docker, tunnel) is gate
        assert gate.status == ("running" if replacement else "exited")
        assert proxy_tunnel._exited_tripped(gate) is not replacement
        assert tunnel.id not in proxy_tunnel._pending_gate_stops

    @pytest.mark.parametrize("when", ["inner-stop", "already-tripped", "member-stop", "after-move", "after-clean-stop"])
    def test_staged_move_keeps_old_gate_observation(self, docker, when):
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        gate = _gate(docker, current)
        staged = TestReplacementReadiness._staged_tunnel(docker, current, OWN_TUNNEL, dns=[proxy_tunnel.INNER_DNS])
        staged.labels[proxy_tunnel.LABEL_GATE] = "b" * 12
        stop = current.stop
        clone_into = proxy_tunnel._clone_into
        original = docker.named("cashpilot-bitping-p3")
        stop_original = original.stop
        if when == "already-tripped":
            _tripped(gate)

        def stop_inner(timeout=None):
            stop(timeout=timeout)
            if when in ("inner-stop", "already-tripped"):
                gate.remove(force=True)
            elif when == "after-clean-stop":
                gate.stop()

        def stop_member(timeout=None):
            stop_original(timeout=timeout)
            if when == "member-stop" and gate.id in docker.by_id:
                gate.remove(force=True)

        def move_then_lose_gate(*args, **kwargs):
            clone = clone_into(*args, **kwargs)
            if gate.id in docker.by_id:
                gate.remove(force=True)
            return clone

        with (
            patch.object(current, "stop", stop_inner),
            patch.object(original, "stop", stop_member),
            patch.object(proxy_tunnel, "_clone_into", move_then_lose_gate),
            proxy_tunnel._deploy_lock(3),
        ):
            proxy_tunnel._finish_staged(docker, staged, current, OWN_TUNNEL)

        copy = docker.named("cashpilot-bitping-p3")
        assert (copy.name in proxy_tunnel.tripped_copies()) is (when != "after-clean-stop")
        assert (copy.status == "running") is (when == "after-clean-stop")
        if when in ("inner-stop", "already-tripped", "member-stop"):
            assert copy is original

    @staticmethod
    def _committed_aside_left(docker):
        """A redeploy that went through while Docker refused to remove the old earner: it stays aside."""
        _deploy("honeygain")
        original = docker.named(NAME)
        real_remove = FakeContainer.remove

        def remove(self, force=False, v=False):
            if self is original:
                raise APIError("500 Server Error: removal refused")
            return real_remove(self, force=force, v=v)

        with patch.object(FakeContainer, "remove", remove):
            _deploy_again = proxy_tunnel.deploy(
                "honeygain",
                3,
                {"image": "honeygain/client:2", "env": {"K": "v"}},
                _socks(),
                None,
                expected_container=original.id,
            )
        assert _deploy_again and docker.named(NAME + orchestrator.REPLACED_SUFFIX) is original
        return original

    def test_a_redeploy_of_a_stopped_copy_is_not_blocked_by_a_committed_aside(self, docker):
        # CashPilot-f5ef: the owner stopped the committed copy, so nothing proves
        # it ready, and nothing should start it. The verified committed aside is
        # no rollback target: it goes, and the Redeploy replaces the held copy.
        aside = self._committed_aside_left(docker)
        proxy_tunnel.stop("honeygain", 3)
        current = docker.named(NAME)
        proxy_tunnel.deploy(
            "honeygain",
            3,
            {"image": "honeygain/client:3", "env": {"K": "v"}},
            _socks(),
            None,
            expected_container=current.id,
        )
        assert aside.id not in docker.by_id
        assert docker.named(NAME).id not in (aside.id, current.id)
        new = docker.named(NAME)
        assert new.status == "running" and NAME not in proxy_tunnel.held()  # a deploy runs its copy

    def test_control_a_running_copy_settles_its_committed_aside_as_before(self, docker):
        aside = self._committed_aside_left(docker)
        _heartbeat()
        assert aside.id not in docker.by_id and docker.named(NAME).status == "running"


class TestGateFollowups:
    """A gate's trip is kept however the gate goes after it was read."""

    @pytest.mark.parametrize("seen", ["tripped", "running"])
    def test_an_old_gate_removed_after_its_last_read_still_holds_the_moved_copy(self, docker, seen):
        """The old gate is read once after the copy moved, then removed.

        A trip seen in that read holds the copy. A gate seen running and then
        gone never proved a clean stop, so it is not known, and holds too."""
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        old_gate = _gate(docker, current)
        staged = TestIsolatedTunnel._stopped_staged_isolated(docker, current)
        real, get = proxy_tunnel._clone_into, docker.get
        moved = False

        def clone_into(client, member, tunnel, **kwargs):
            nonlocal moved
            out = real(client, member, tunnel, **kwargs)
            moved = True
            return out

        def get_then_gone(key):
            found = get(key)
            if moved and found is old_gate:
                if seen == "tripped":
                    _tripped(old_gate)
                old_gate.remove(force=True)  # gone before the next lookup
                found = copy.copy(old_gate)
            return found

        with patch.object(proxy_tunnel, "_clone_into", clone_into), patch.object(docker, "get", get_then_gone):
            assert proxy_tunnel._finish_staged(docker, staged, current, OWN_TUNNEL) is staged
        earner = docker.named("cashpilot-bitping-p3")
        assert earner.name in proxy_tunnel.held() and earner.name in proxy_tunnel.tripped_copies()
        assert earner.status != "running"

    def test_control_an_old_gate_that_stopped_cleanly_holds_no_copy(self, docker):
        """A gate seen stopped with no trip, then removed, is a clean stop: the copy runs."""
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        old_gate = _gate(docker, current)
        staged = TestIsolatedTunnel._stopped_staged_isolated(docker, current)
        real, get = proxy_tunnel._clone_into, docker.get
        moved = False

        def clone_into(client, member, tunnel, **kwargs):
            nonlocal moved
            out = real(client, member, tunnel, **kwargs)
            moved = True
            return out

        def get_then_gone(key):
            found = get(key)
            if moved and found is old_gate:
                old_gate.stop()
                old_gate.attrs["State"]["ExitCode"] = 0
                old_gate.remove(force=True)
                found = copy.copy(old_gate)
            return found

        with patch.object(proxy_tunnel, "_clone_into", clone_into), patch.object(docker, "get", get_then_gone):
            assert proxy_tunnel._finish_staged(docker, staged, current, OWN_TUNNEL) is staged
        earner = docker.named("cashpilot-bitping-p3")
        assert not proxy_tunnel.held() and earner.status == "running"

    @staticmethod
    def _interrupted_move(docker):
        """A move into a new isolated tunnel whose worker died after the clone's checked start."""
        _deploy_isolated()
        docker.named(OWN_TUNNEL).attrs["HostConfig"]["Dns"] = None
        name = proxy_tunnel.earner_name("bitping", 3)
        original = docker.named(name)
        record = proxy_tunnel._record_pair

        def die_after_checked_start(path, *ids, **kwargs):
            record(path, *ids, **kwargs)
            if path == proxy_tunnel.MOVE_MARKER and kwargs.get("phase") == "started-and-ready":
                raise SystemExit("worker died before retiring the original")

        with patch.object(proxy_tunnel, "_record_pair", die_after_checked_start), pytest.raises(SystemExit):
            proxy_tunnel.start("bitping", 3, None, None)
        return name, original, docker.named(name), docker.named(OWN_TUNNEL)

    @pytest.mark.parametrize("exit_code", [137, 143, 0], ids=["killed", "terminated", "control-clean"])
    def test_recovery_holds_a_copy_whose_gate_was_killed_while_its_clone_ran(self, docker, exit_code):
        """A gate killed after cp-watch wrote /run/tripped loses that file and never exits 86.

        Its stop traps SIGTERM and ends 0, or 86 for a trip. Any other code
        shows it never got there, so a trip is not ruled out and the restored
        copy is the watchdog's. A clean exit 0 holds it only as the owner did."""
        name, original, clone, destination = self._interrupted_move(docker)
        proxy_tunnel._set_held(name, True, strict=True)
        gate = _gate(docker, destination)
        stop = clone.stop

        def gate_ends_during_stop(timeout=None):
            gate.stop()
            gate.attrs["State"]["ExitCode"] = exit_code
            stop(timeout=timeout)

        with patch.object(clone, "stop", gate_ends_during_stop):
            assert proxy_tunnel.recover_moves(0) == [f"restored {name}"]

        assert docker.named(name) is original and original.status == "exited"
        assert name in proxy_tunnel.held()
        assert (name in proxy_tunnel.tripped_copies()) is (exit_code != 0)
        if exit_code:
            with pytest.raises(proxy_tunnel.TunnelTripped):  # the cap's start never runs it
                proxy_tunnel.start("bitping", 3, None, None, unless_tripped=True)

    @pytest.mark.parametrize("gate_goes", [True, False], ids=["gate-gone", "control"])
    def test_an_old_gate_gone_while_its_inner_ran_holds_the_moved_copy(self, docker, gate_goes):
        """The beat replaces a running isolated tunnel, and its gate is gone once the copy moved.

        Its inner ran, so the gate was there: whether it tripped is not known,
        and the copy is held. Control: the gate is there and stops cleanly."""
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None  # made by v3.2.1: replaced
        old_gate = _gate(docker, old)
        real = proxy_tunnel._clone_into

        def clone_into(client, member, tunnel, **kwargs):
            out = real(client, member, tunnel, **kwargs)
            if gate_goes:
                old_gate.remove(force=True)
            return out

        with patch.object(proxy_tunnel, "_clone_into", clone_into):
            _heartbeat()
        earner = docker.named("cashpilot-bitping-p3")
        assert proxy_tunnel._tunnel_id_of(earner) != old.id, "moved"
        assert (earner.name in proxy_tunnel.tripped_copies()) is gate_goes
        assert (earner.status == "running") is not gate_goes

    @pytest.mark.parametrize(
        ("which", "exit_code"),
        [("gate", 137), ("inner", 137), ("gate", 0), ("inner", 0)],
        ids=["gate-killed", "inner-killed", "control-gate-clean", "control-inner-clean"],
    )
    def test_an_old_tunnel_killed_after_the_move_holds_the_moved_copy(self, docker, which, exit_code):
        """The old tunnel or its gate is killed (out of memory, say) right after the copy moved, before it is read.

        A kill can come after cp-watch wrote /run/tripped and takes that file with it: not known, so the copy is
        held. A clean exit 0 holds nothing."""
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None  # made by v3.2.1: replaced
        old_gate = _gate(docker, old)
        real = proxy_tunnel._clone_into

        def clone_into(client, member, tunnel, **kwargs):
            out = real(client, member, tunnel, **kwargs)
            ended = old_gate if which == "gate" else old
            ended.stop()
            ended.attrs["State"]["ExitCode"] = exit_code
            return out

        with patch.object(proxy_tunnel, "_clone_into", clone_into):
            _heartbeat()
        earner = docker.named("cashpilot-bitping-p3")
        assert proxy_tunnel._tunnel_id_of(earner) != old.id, "moved"
        assert (earner.name in proxy_tunnel.tripped_copies()) is bool(exit_code)
        assert (earner.status == "running") is not bool(exit_code)

    @pytest.mark.parametrize("trip_file", [True, False], ids=["tripped", "control"])
    def test_a_source_that_keeps_running_is_read_for_a_trip_file(self, docker, trip_file):
        """A copy stays in the old tunnel, so it keeps running and is only read. cp-watch wrote /run/tripped
        there, and Docker shows no exit yet: the copy that left is held all the same."""
        _deploy("honeygain")
        _deploy("bitping")
        source = docker.named("cashpilot-tunnel-p3")
        assert source.status == "running"
        if trip_file:
            source.files["/run/tripped"] = ""
        assert proxy_tunnel._source_tripped(docker, source) is trip_file
        assert source.status == "running"

    @pytest.mark.parametrize("exit_code", [0, 137], ids=["clean", "killed"])
    def test_a_gate_that_stops_while_it_is_read_is_judged_by_its_exit(self, docker, exit_code):
        """The gate runs when it is inspected and stops before its /run/tripped is read, so Docker refuses that
        read. Its exit says the rest: 0 is no trip, a kill is not known."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)

        def stops_first(cmd, demux=False):
            gate.stop()
            gate.attrs["State"]["ExitCode"] = exit_code
            raise APIError("409 Client Error: container is not running")

        with patch.object(gate, "exec_run", stops_first):
            assert proxy_tunnel._trip_seen(docker, tunnel) is (False if exit_code == 0 else None)

    @pytest.mark.parametrize("status", ["paused", "restarting", "removing"])
    def test_a_gate_whose_run_cannot_be_read_does_not_rule_out_a_trip(self, docker, status):
        """A paused, restarting or removing gate shows no exit and cannot be read: a trip is not ruled out."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        _gate(docker, tunnel).status = status
        assert proxy_tunnel._trip_seen(docker, tunnel) is None

    def test_an_old_tunnel_killed_during_its_trip_read_holds_the_moved_copy(self, docker):
        """cp-watch wrote /run/tripped in the old tunnel, which is then killed as that file is read. The read
        fails and the kill leaves no exit 86: not known, so the copy that left it is held."""
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None  # made by v3.2.1: replaced
        real, reads = proxy_tunnel._clone_into, old.exec_run
        moved = False

        def clone_into(client, member, tunnel, **kwargs):
            nonlocal moved
            out = real(client, member, tunnel, **kwargs)
            old.files["/run/tripped"] = ""
            moved = True
            return out

        def killed_while_read(cmd, demux=False):
            if moved and cmd[:2] == ["test", "-e"]:
                old.stop()
                old.attrs["State"]["ExitCode"] = 137
                old.files.clear()
                raise APIError("409 Client Error: container is not running")
            return reads(cmd, demux=demux)

        with patch.object(proxy_tunnel, "_clone_into", clone_into), patch.object(old, "exec_run", killed_while_read):
            _heartbeat()
        earner = docker.named("cashpilot-bitping-p3")
        assert proxy_tunnel._tunnel_id_of(earner) != old.id, "moved"
        assert earner.name in proxy_tunnel.tripped_copies() and earner.status != "running"

    @pytest.mark.parametrize("status", ["paused", "removing"])
    def test_an_old_gate_that_never_shows_an_exit_holds_the_moved_copy(self, docker, status):
        """The old gate is paused or being removed through the end of the move: it never showed how it stopped."""
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None  # made by v3.2.1: replaced
        old_gate = _gate(docker, old)
        real = proxy_tunnel._clone_into

        def clone_into(client, member, tunnel, **kwargs):
            out = real(client, member, tunnel, **kwargs)
            old_gate.status = status
            return out

        with patch.object(proxy_tunnel, "_clone_into", clone_into):
            _heartbeat()
        earner = docker.named("cashpilot-bitping-p3")
        assert proxy_tunnel._tunnel_id_of(earner) != old.id, "moved"
        assert earner.name in proxy_tunnel.tripped_copies() and earner.status != "running"

    def test_a_dead_gate_keeps_its_trip_exit(self, docker):
        """Docker could not finish removing a gate that exited 86: dead, with the exit it ended with."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        gate.status, gate.attrs["State"]["ExitCode"] = "dead", proxy_tunnel.TRIP_EXIT
        assert proxy_tunnel._trip_seen(docker, tunnel) is True
        assert proxy_tunnel.tripped(docker, tunnel)

    def test_a_running_gate_beside_a_stopped_inner_is_read_before_its_stop(self, docker):
        """The old inner stopped before the move (_finish_staged); its gate still runs and reads clean. A stop that
        has to kill that gate is then no trip: the copy runs."""
        _deploy_isolated()
        current = docker.named(OWN_TUNNEL)
        old_gate = _gate(docker, current)
        staged = TestIsolatedTunnel._stopped_staged_isolated(docker, current)
        assert old_gate.status == "running"
        stop = old_gate.stop

        def killed(timeout=None):
            stop(timeout=timeout)
            old_gate.attrs["State"]["ExitCode"] = 137

        with patch.object(old_gate, "stop", killed):
            assert proxy_tunnel._finish_staged(docker, staged, current, OWN_TUNNEL) is staged
        earner = docker.named("cashpilot-bitping-p3")
        assert old_gate.attrs["State"]["ExitCode"] == 137
        assert not proxy_tunnel.held() and earner.status == "running"

    def test_an_old_gate_seen_paused_and_then_gone_holds_the_moved_copy(self, docker):
        """The old gate is paused when read, and gone by the last read: it never showed how it stopped."""
        _deploy_isolated()
        old = docker.named(OWN_TUNNEL)
        old.attrs["HostConfig"]["Dns"] = None  # made by v3.2.1: replaced
        old_gate = _gate(docker, old)
        real, stop_gate = proxy_tunnel._clone_into, proxy_tunnel._stop_gate

        def clone_into(client, member, tunnel, **kwargs):
            out = real(client, member, tunnel, **kwargs)
            old_gate.status = "paused"
            return out

        def gone(client, tunnel, **kwargs):
            if tunnel.id == old.id and old_gate.id in docker.by_id:
                old_gate.remove(force=True)
                return None
            return stop_gate(client, tunnel, **kwargs)

        with patch.object(proxy_tunnel, "_clone_into", clone_into), patch.object(proxy_tunnel, "_stop_gate", gone):
            _heartbeat()
        earner = docker.named("cashpilot-bitping-p3")
        assert proxy_tunnel._tunnel_id_of(earner) != old.id, "moved"
        assert earner.name in proxy_tunnel.tripped_copies() and earner.status != "running"

    def test_a_retried_read_reads_every_file_again(self, docker):
        """The inner reads clean, then writes /run/tripped while the gate's read fails. The retry reads both."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        reads, failed = gate.exec_run, iter([True])

        def inner_trips_meanwhile(cmd, demux=False):
            if cmd[:2] == ["test", "-e"] and next(failed, False):
                tunnel.files["/run/tripped"] = ""
                raise APIError("500 Server Error: exec timed out")
            return reads(cmd, demux=demux)

        with patch.object(gate, "exec_run", inner_trips_meanwhile):
            assert proxy_tunnel._trip_seen(docker, tunnel) is True

    def test_an_inner_killed_as_its_read_fails_is_not_known(self, docker):
        """The inner's read fails and Docker then shows it killed: the file may have gone with it."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        reads = tunnel.exec_run

        def killed_while_read(cmd, demux=False):
            if cmd[:2] == ["test", "-e"]:
                tunnel.stop()
                tunnel.attrs["State"]["ExitCode"] = 137
                raise APIError("409 Client Error: container is not running")
            return reads(cmd, demux=demux)

        with patch.object(tunnel, "exec_run", killed_while_read):
            assert proxy_tunnel._trip_seen(docker, tunnel) is None

    def test_a_gate_that_shows_its_trip_and_then_goes_during_the_stop_is_a_trip(self, docker):
        """The stop's own read of the gate shows exit 86; the gate is gone by the next lookup. Still a trip."""
        _deploy_isolated()
        tunnel = docker.named(OWN_TUNNEL)
        gate = _gate(docker, tunnel)
        gate_of, lookups = proxy_tunnel._gate_of, {"n": 0}

        def gone_after_two_lookups(client, t):
            lookups["n"] += 1
            return gate_of(client, t) if lookups["n"] <= 2 else None

        stop = gate.stop

        def trips_as_it_stops(timeout=None):
            stop(timeout=timeout)
            gate.attrs["State"]["ExitCode"] = proxy_tunnel.TRIP_EXIT

        with (
            patch.object(proxy_tunnel, "_gate_of", gone_after_two_lookups),
            patch.object(gate, "stop", trips_as_it_stops),
        ):
            assert proxy_tunnel._stop_and_read_trip(docker, tunnel, [False, False]) is True


def _wg_conf(key: str) -> str:
    """A wg setconf file with ``key`` as its private key (a made-up value, never a real key).

    No final newline: a tunnel's files are read back stripped (_read_secret_file_or_raise),
    so the old file put back after a failed change has none either."""
    return f"[Interface]\nPrivateKey = {key}\n\n[Peer]\nPublicKey = cpc-test-peer\nAllowedIPs = 0.0.0.0/0"


class TestAWireGuardSettingsChangeIsNotProvedBesideItsTunnel:
    """A proof is a second tunnel. With the WireGuard key the running tunnel
    holds, the VPN server would keep only one of the two (_in_place)."""

    OLD, NEW = "cpc-test-key-old", "cpc-test-key-new"  # ggignore: made-up test values

    def _edit(self, docker, new_key, *, fails=False):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.files["wg_conf"] = _wg_conf(self.OLD)
        before = dict(tunnel.files)
        files = proxy_tunnel.secret_files(_socks(password=NEW_PASSWORD), None, "p3")
        files["wg_conf"] = _wg_conf(new_key)
        if fails:
            docker.broken_auth.add(files["proxy_auth"])
        with patch.object(proxy_tunnel, "_prove") as prove:
            try:
                proxy_tunnel._in_place(docker, tunnel, _socks(password=NEW_PASSWORD), None, files, [])
                error = None
            except proxy_tunnel.ProxyTunnelError as exc:
                error = exc
        return tunnel, before, prove, error

    def test_a_new_key_is_proved_first(self, docker):
        tunnel, _, prove, error = self._edit(docker, self.NEW)
        assert error is None and prove.call_count == 1
        assert tunnel.files["wg_conf"] == _wg_conf(self.NEW) and tunnel.status == "running"

    def test_the_same_key_is_not_proved_beside_the_running_tunnel(self, docker):
        tunnel, _, prove, error = self._edit(docker, self.OLD)
        assert error is None and not prove.called
        assert tunnel.files["proxy_auth"] == proxy_tunnel.proxy_auth("u1", NEW_PASSWORD)

    def test_failed_settings_with_the_same_key_put_the_old_ones_back(self, docker):
        tunnel, before, prove, error = self._edit(docker, self.OLD, fails=True)
        assert error is not None and not prove.called
        assert tunnel.files["wg_conf"] == before["wg_conf"] and tunnel.files["proxy_auth"] == before["proxy_auth"]
        assert tunnel.status == "running"

    def test_a_key_that_cannot_be_read_is_not_taken_for_a_new_one(self, docker):
        _deploy("honeygain")
        tunnel = docker.named("cashpilot-tunnel-p3")
        tunnel.files["wg_conf"] = _wg_conf(self.OLD)
        before, starts, real = dict(tunnel.files), tunnel.starts, tunnel.get_archive

        def flaky(path):
            if path.endswith("/wg_conf"):
                raise APIError("500 Server Error: daemon busy")
            return real(path)

        tunnel.get_archive = flaky
        files = proxy_tunnel.secret_files(_socks(password=NEW_PASSWORD), None, "p3")
        files["wg_conf"] = _wg_conf(self.OLD)
        with (
            patch.object(proxy_tunnel, "_prove") as prove,
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="Could not read the tunnel's current settings"),
        ):
            proxy_tunnel._in_place(docker, tunnel, _socks(password=NEW_PASSWORD), None, files, [])
        assert not prove.called
        assert tunnel.files == before and tunnel.starts == starts and tunnel.status == "running"
