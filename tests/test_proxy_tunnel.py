"""Proxied copies on the worker side (app/proxy_tunnel.py, docs/proxies.md).

The Docker SDK is mocked. What is proved against a real daemon (fail closed,
DNS, no password in docker inspect) lives in scripts/proxy_leak_test.sh.
"""

from __future__ import annotations

import ast
import contextlib
import io
import os
import re
import signal
import subprocess
import symtable
import tarfile
import threading
import time
from collections import Counter
from datetime import UTC, datetime, timedelta
from pathlib import Path
from unittest.mock import MagicMock, patch

os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest  # noqa: E402

pytest.importorskip("docker")

import requests  # noqa: E402
from docker.errors import APIError, NotFound  # noqa: E402
from fastapi.testclient import TestClient  # noqa: E402

from app import orchestrator, proxy_tunnel, worker_api  # noqa: E402
from app.constants import (  # noqa: E402
    DEPLOY_DEADLINE_SECONDS,
    LABEL_INSTANCE,
    LABEL_MANAGED,
    LABEL_PROXY,
    LABEL_ROLE,
    LABEL_SERVICE,
)

PASSWORD = "s3cr3t-p@ss"
NEW_PASSWORD = "n3w-pass"  # ggignore: fake test value, not a credential
AUTH_KEY = "tskey-auth-kTEST-0123456789"


@pytest.fixture(autouse=True)
def _own_held_marker(tmp_path):
    """Each test gets its own record of stopped copies and failed replacements (proxy_tunnel.HELD_MARKER)."""
    with (
        patch.object(proxy_tunnel, "HELD_MARKER", str(tmp_path / ".proxied_held")),
        patch.object(proxy_tunnel, "TRIPPED_MARKER", str(tmp_path / ".proxied_tripped")),
        patch.object(proxy_tunnel, "_trips_unrecorded", set()),
        patch.object(proxy_tunnel, "_unread_trip_passes", {}),
        patch.object(proxy_tunnel, "FAILED_MARKER", str(tmp_path / ".proxied_failed")),
        patch.object(proxy_tunnel, "KEPT_MARKER", str(tmp_path / ".proxied_kept")),
        patch.object(proxy_tunnel, "NEW_MARKER", str(tmp_path / ".proxied_new")),
        patch.object(proxy_tunnel, "CREATED_MARKER", str(tmp_path / ".proxied_created")),
        patch.object(proxy_tunnel, "MOVE_MARKER", str(tmp_path / ".proxied_moves")),
        patch.object(proxy_tunnel, "PROMOTION_MARKER", str(tmp_path / ".proxied_tunnel_promotions")),
        patch.object(proxy_tunnel, "CONTAINER_MARKER", str(tmp_path / ".proxied_containers")),
    ):
        yield


def _container(name, slug, *, proxy=None, role=None, instance=None, status="running"):
    c = MagicMock()
    c.id = f"id-{name}"
    c.short_id = name[:12]
    c.name = name
    c.status = status
    labels = {LABEL_SERVICE: slug, LABEL_MANAGED: "true", "cashpilot.deployed-by": "worker"}
    if proxy is not None:
        labels[LABEL_PROXY] = str(proxy)
    if role:
        labels[LABEL_ROLE] = role
    if instance:
        labels[LABEL_INSTANCE] = str(instance)
    c.labels = labels
    # A day old, so a staged sidecar built here is past STAGED_STALE_SECONDS whatever the clock says.
    created = (datetime.now(UTC) - timedelta(days=1)).isoformat().replace("+00:00", "Z")
    c.attrs = {"Created": created, "State": {"StartedAt": "2026-11-04T10:00:00Z"}}
    c.image.tags = [f"{slug}:1"]
    return c


# ---------------------------------------------------------------------------
# The orchestrator never mistakes a proxied copy for copy N of its service
# ---------------------------------------------------------------------------


def _copy(name, slug, proxy):
    """A proxied copy as Docker shows it: inside its tunnel's network namespace."""
    c = _container(name, slug, proxy=proxy)
    c.attrs["HostConfig"] = {"NetworkMode": f"container:id-tunnel-p{proxy}"}
    return c


def _sidecar(name, slug, proxy):
    """A tunnel as Docker shows it: labelled one and running the tunnel image."""
    c = _container(name, slug, proxy=proxy, role="tunnel")
    c.attrs["Config"] = {"Image": "drumsergio/cashpilot-tunnel:1.64.0"}
    return c


class TestCopiesAreNotProxied:
    def test_find_container_fallback_skips_a_proxied_copy(self):
        proxied = _copy("cashpilot-honeygain-p3", "honeygain", 3)
        tunnel = _sidecar("cashpilot-tunnel-honeygain-p3", "honeygain", 3)
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        client.containers.list.return_value = [proxied, tunnel]
        with patch.object(orchestrator, "_get_client", return_value=client), pytest.raises(ValueError):
            orchestrator._find_container("honeygain", 1)

    def test_find_container_picks_the_real_first_copy(self):
        proxied = _copy("cashpilot-honeygain-p3", "honeygain", 3)
        real = _container("cashpilot-honeygain-renamed", "honeygain")
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        client.containers.list.return_value = [proxied, real]
        with patch.object(orchestrator, "_get_client", return_value=client):
            assert orchestrator._find_container("honeygain", 1) is real

    def test_service_instances_leaves_out_proxied_copies_and_tunnels(self):
        real = _container("cashpilot-honeygain", "honeygain")
        second = _container("cashpilot-honeygain-2", "honeygain", instance=2)
        proxied = _copy("cashpilot-honeygain-p3", "honeygain", 3)
        tunnel = _sidecar("cashpilot-tunnel-honeygain-p3", "honeygain", 3)
        client = MagicMock()
        client.containers.list.return_value = [proxied, second, tunnel, real]
        with patch.object(orchestrator, "_get_client", return_value=client):
            assert orchestrator.service_instances("honeygain") == [real, second]

    def test_status_light_reports_neither_the_copy_nor_its_tunnel(self):
        real = _container("cashpilot-honeygain", "honeygain")
        proxied = _copy("cashpilot-honeygain-p3", "honeygain", 3)
        tunnel = _sidecar("cashpilot-tunnel-honeygain-p3", "honeygain", 3)
        client = MagicMock()
        client.containers.list.side_effect = lambda **kw: (
            [real, proxied, tunnel] if kw.get("filters") else [real, proxied, tunnel]
        )
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(orchestrator, "_build_image_slug_map", return_value={"honeygain:1": "honeygain"}),
        ):
            names = [e["name"] for e in orchestrator.get_status_light()]
        assert names == ["cashpilot-honeygain"]


# ---------------------------------------------------------------------------
# deploy_raw inside a tunnel's namespace
# ---------------------------------------------------------------------------


class TestDeployRawJoined:
    def test_joined_container_gets_no_ports_hostname_dns_or_network(self):
        client = MagicMock()
        tunnel = MagicMock(labels={"cashpilot.managed": "true", "cashpilot.role": "tunnel"})

        def get(key):
            # The tunnel it joins exists; no container holds the earner's name yet.
            if key == "sidecar-id":
                return tunnel
            raise NotFound("none")

        client.containers.get.side_effect = get
        client.images.get.return_value.attrs = {"Config": {"Entrypoint": ["/app/run"], "Cmd": []}}
        client.containers.run.return_value = MagicMock(id="earner-id", short_id="earner")
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(orchestrator, "_CONTAINER_NETWORK", "cp-isolated"),
        ):
            orchestrator.deploy_raw(
                slug="honeygain",
                image="honeygain/honeygain:1",
                ports={"8080/tcp": 8080},
                network_mode="container:sidecar-id",
                hostname="ignored",
                name="cashpilot-honeygain-p3",
            )
        kwargs = client.containers.run.call_args.kwargs
        assert kwargs["network_mode"] == "container:sidecar-id"
        assert kwargs["network"] is None
        assert kwargs["dns"] is None
        assert kwargs["ports"] is None
        assert kwargs["hostname"] is None
        assert kwargs["name"] == "cashpilot-honeygain-p3"
        assert kwargs["cap_drop"] == ["ALL"]
        assert kwargs["privileged"] is False
        # Docker never starts it on its own (after a reboot it would join the
        # tunnel before the tunnel's firewall is loaded); the worker does.
        assert kwargs["restart_policy"] == {"Name": "no"}

    @pytest.mark.parametrize("joined", [True, False], ids=["joined", "direct-control"])
    def test_a_failed_replacement_puts_a_joined_earner_back_stopped(self, joined):
        """Never straight into a tunnel's namespace, which may not have loaded its firewall yet."""
        client = MagicMock()
        tunnel = MagicMock(labels={"cashpilot.managed": "true", "cashpilot.role": "tunnel"})
        old = MagicMock(status="running", labels={"cashpilot.service": "honeygain", "cashpilot.proxy": "3"})
        old.attrs = {"Mounts": [], "HostConfig": {}}
        name = "cashpilot-honeygain-p3"
        names = {"sidecar-id": tunnel, name: old}

        def get(key):
            if key in names:
                return names[key]
            raise NotFound("none")

        def rename(to):
            names.pop(next(k for k, v in names.items() if v is old))
            names[to] = old

        old.rename.side_effect = rename
        client.containers.get.side_effect = get
        client.images.get.return_value.attrs = {"Config": {"Entrypoint": ["/app/run"], "Cmd": []}}
        client.containers.run.side_effect = APIError("500 Server Error: create failed")
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(orchestrator, "container_network", return_value=None),
            patch.object(orchestrator, "container_dns", return_value=None),
            patch.object(orchestrator, "_ensure_volumes"),
            pytest.raises(orchestrator.ContainerRuntimeError) as err,
        ):
            orchestrator.deploy_raw(
                slug="honeygain",
                image="honeygain/honeygain:1",
                network_mode="container:sidecar-id" if joined else None,
                name=name,
            )
        assert names.get(name) is old
        if joined:
            old.start.assert_not_called()
            assert "until its proxy tunnel is ready" in str(err.value)
        else:
            old.start.assert_called_once()

    def test_a_create_whose_inspect_fails_is_rolled_back_by_its_docker_id(self):
        """docker-py inspects a new container before it returns it: the ID comes from the create answer."""
        client = MagicMock()
        client.api._version = "1.45"
        tunnel = MagicMock(labels={"cashpilot.managed": "true", "cashpilot.role": "tunnel"})
        old = MagicMock(status="running", labels={"cashpilot.service": "honeygain", "cashpilot.proxy": "3"})
        old.attrs = {"Mounts": [], "HostConfig": {}}
        new = MagicMock(id="b" * 64, status="created")
        name = "cashpilot-honeygain-p3"
        names = {"sidecar-id": tunnel, name: old}

        def get(key):
            if key == new.id:
                raise requests.exceptions.ReadTimeout("inspect timed out")
            if key in names:
                return names[key]
            raise NotFound("none")

        def rename(to):
            names.pop(next(k for k, v in names.items() if v is old))
            names[to] = old

        def create_container(**kwargs):
            assert kwargs["name"] == name and kwargs["host_config"]["NetworkMode"] == "container:sidecar-id"
            names[name] = new
            return {"Id": new.id}

        def sdk_create(**_kw):
            # docker-py's ContainerCollection.create: create, then inspect.
            names[name] = new
            return get(new.id)

        new.remove.side_effect = lambda **_kw: names.pop(name)
        old.rename.side_effect = rename
        client.containers.get.side_effect = get
        client.containers.create.side_effect = sdk_create
        client.api.create_container.side_effect = create_container
        client.images.get.return_value.attrs = {"Config": {"Entrypoint": ["/app/run"], "Cmd": []}}
        seen: list[str] = []
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(orchestrator, "container_network", return_value=None),
            patch.object(orchestrator, "container_dns", return_value=None),
            patch.object(orchestrator, "_ensure_volumes"),
            pytest.raises(orchestrator.ContainerRuntimeError),
        ):
            orchestrator.deploy_raw(
                slug="honeygain",
                image="honeygain/honeygain:1",
                network_mode="container:sidecar-id",
                name=name,
                on_created=seen.append,
            )
        assert seen == [new.id]
        new.remove.assert_called_once()
        assert names.get(name) is old

    def test_the_id_first_create_sends_what_the_sdk_create_sends(self):
        """_create_container_id uses docker-py's private argument builder: an SDK that changes it fails here."""
        import docker
        from docker.models.containers import ContainerCollection

        client = docker.DockerClient(base_url="unix:///nonexistent.sock", version="1.45")
        kwargs = {
            "image": "honeygain/honeygain:1",
            "name": "cashpilot-honeygain-p3-next",
            "environment": ["A=1"],
            "labels": {"cashpilot.service": "honeygain"},
            "network_mode": "container:sidecar-id",
            "cap_drop": ["ALL"],
            "cap_add": ["NET_ADMIN"],
            "security_opt": ["no-new-privileges:true"],
            "privileged": False,
            "restart_policy": {"Name": "no"},
            "volumes": {"hg-data": {"bind": "/data", "mode": "rw"}},
            "mem_limit": 268435456,
            "entrypoint": ["/app/run"],
            "log_config": {"Type": "json-file", "Config": {}},
        }
        with (
            patch.object(client.api, "create_container", return_value={"Id": "c" * 64}) as low,
            patch.object(ContainerCollection, "get"),
        ):
            client.containers.create(**kwargs)
            sdk = low.call_args
            low.reset_mock()
            assert orchestrator._create_container_id(client, kwargs) == "c" * 64
        assert low.call_args == sdk

    def test_a_normal_container_keeps_its_restart_policy(self):
        client = MagicMock()
        client.containers.get.side_effect = NotFound("none")
        client.images.get.return_value.attrs = {"Config": {"Entrypoint": ["/app/run"], "Cmd": []}}
        client.containers.run.return_value = MagicMock(id="c", short_id="c")
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(orchestrator, "container_network", return_value="cp-isolated"),
            patch.object(orchestrator, "container_dns", return_value=None),
        ):
            orchestrator.deploy_raw(slug="honeygain", image="honeygain/honeygain:1")
        assert client.containers.run.call_args.kwargs["restart_policy"] == {"Name": "unless-stopped"}


# ---------------------------------------------------------------------------
# The sidecar: hardening, and no secret anywhere Docker records
# ---------------------------------------------------------------------------


def _socks(**extra):
    return {"kind": "socks5", "host": "203.0.113.9", "port": 1080, "username": "u1", "password": PASSWORD, **extra}


class TestSidecar:
    def test_hardening(self):
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": "drumsergio/cashpilot-tunnel:1.64.0"}):
            kw = proxy_tunnel.sidecar_kwargs("cashpilot-tunnel-x-p1", "x", 1, "cp-isolated", "x-p1")
        assert kw["cap_drop"] == ["ALL"]
        assert kw["cap_add"] == ["NET_ADMIN"]
        assert kw["devices"] == ["/dev/net/tun"]
        assert kw["privileged"] is False
        assert kw["read_only"] is True
        assert "no-new-privileges:true" in kw["security_opt"]
        assert kw["network"] == "cp-isolated"
        # An anonymous volume, as a Mount: no host path, and it survives a daemon restart.
        assert "volumes" not in kw
        assert [(m["Type"], m["Target"], m.get("Source")) for m in kw["mounts"]] == [
            ("volume", proxy_tunnel.SECRET_DIR, None)
        ]
        assert "environment" not in kw and "command" not in kw
        assert kw["log_config"] == {"type": "json-file", "config": {"max-size": "1m", "max-file": "2"}}

    @patch.object(orchestrator, "_CONTAINER_DNS", "1.1.1.1,9.9.9.9")
    def test_a_tunnel_on_the_isolated_bridge_gets_its_resolvers(self):
        # The bridge's rules refuse the daemon's LAN resolver, so the tunnel
        # needs the same resolvers every earner on it gets (container_dns).
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": "drumsergio/cashpilot-tunnel:1.64.0"}):
            fenced = proxy_tunnel.sidecar_kwargs("cashpilot-tunnel-x-p1", "x", 1, "cp-isolated", "x-p1")
            plain = proxy_tunnel.sidecar_kwargs("cashpilot-tunnel-x-p1", "x", 1, None, "x-p1")
        assert fenced["dns"] == orchestrator.container_dns("cp-isolated") == ["1.1.1.1", "9.9.9.9"]
        assert plain["dns"] is None

    def test_secret_goes_only_into_the_archive(self):
        client = MagicMock()
        created = MagicMock(id="sidecar-id", status="running")
        created.put_archive.return_value = True
        created.exec_run.return_value = (0, b'{"ip":"93.184.215.14","country":"DE"}\n')
        client.containers.create.return_value = created
        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": "drumsergio/cashpilot-tunnel:1.64.0"}),
            patch.object(orchestrator, "container_network", return_value="cp-isolated"),
        ):
            _, exit_info = proxy_tunnel.start_sidecar(client, "cashpilot-tunnel-x-p1", "x", 1, _socks(), "192.0.2.1")
        assert exit_info == {"ip": "93.184.215.14", "country": "DE"}
        recorded = repr(client.containers.create.call_args)
        assert PASSWORD not in recorded and "p%40ss" not in recorded
        path, blob = created.put_archive.call_args.args
        assert path == proxy_tunnel.SECRET_DIR
        with tarfile.open(fileobj=io.BytesIO(blob)) as tar:
            members = {m.name: m for m in tar.getmembers()}
            files = {n: tar.extractfile(m).read().decode() for n, m in members.items()}
        assert files["proxy_scheme"] == "socks5" and files["proxy_auth"] == "u1:s3cr3t-p%40ss@"
        assert (files["proxy_ip"], files["proxy_port"], files["proxy_host"]) == ("203.0.113.9", "1080", "203.0.113.9")
        assert all(m.mode == 0o400 and m.uid == 0 and m.gid == 0 for m in members.values())
        # Started only after the settings were in place.
        order = [c[0] for c in created.method_calls if c[0] in ("put_archive", "start")]
        assert order == ["put_archive", "start"]

    def test_a_deploy_deadline_bounds_the_tunnel_image_pull(self):
        # docker-py's pull has no overall timeout; a deploy's tunnel must not wait past its deadline.
        client = MagicMock()
        release = threading.Event()
        client.images.pull.side_effect = lambda image: release.wait(10)
        began = time.monotonic()
        try:
            with (
                patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": "drumsergio/cashpilot-tunnel:1.64.0"}),
                patch.object(orchestrator, "container_network", return_value=None),
                pytest.raises(orchestrator.ContainerRuntimeError),
            ):
                proxy_tunnel.start_sidecar(
                    client, "cashpilot-tunnel-x-p1", "x", 1, _socks(), None, deadline=time.monotonic() + 0.3
                )
        finally:
            release.set()
        assert time.monotonic() - began < 5
        client.containers.create.assert_not_called()

    def test_a_failed_tunnel_is_removed_and_its_error_carries_no_password(self):
        client = MagicMock()
        created = MagicMock(id="sidecar-id", status="exited")
        created.put_archive.return_value = True
        created.logs.return_value = f"tun2proxy: socks5://u1:{PASSWORD}@203.0.113.9:1080 refused".encode()
        client.containers.create.return_value = created
        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": "drumsergio/cashpilot-tunnel:1.64.0"}),
            patch.object(orchestrator, "container_network", return_value=None),
            pytest.raises(proxy_tunnel.ProxyTunnelError) as err,
        ):
            proxy_tunnel.start_sidecar(client, "cashpilot-tunnel-x-p1", "x", 1, _socks(), None)
        assert PASSWORD not in str(err.value)
        created.remove.assert_called_once_with(force=True, v=True)

    def test_no_auth_means_an_empty_auth_part(self):
        files = proxy_tunnel.secret_files({"kind": "http", "host": "203.0.113.9", "port": 8080}, None, "x")
        assert files["proxy_auth"] == "" and files["proxy_scheme"] == "http"

    def test_a_start_resolves_the_proxy_host_again(self):
        stored = {"proxy_host": "gw.example.net", "proxy_ip": "203.0.113.9"}

        def get_archive(path):
            name = path.rsplit("/", 1)[1]
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w") as tar:
                data = stored[name].encode()
                info = tarfile.TarInfo(name)
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
            return iter([buf.getvalue()]), {}

        sidecar = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel", status="exited")
        sidecar.get_archive.side_effect = get_archive
        with patch.object(proxy_tunnel, "resolve_proxy_ip", return_value="198.51.100.7"):
            proxy_tunnel.refresh_proxy_ip(sidecar)
        path, blob = sidecar.put_archive.call_args.args
        with tarfile.open(fileobj=io.BytesIO(blob)) as tar:
            assert tar.extractfile("proxy_ip").read() == b"198.51.100.7"
        sidecar.put_archive.reset_mock()
        with patch.object(proxy_tunnel, "resolve_proxy_ip", return_value="203.0.113.9"):
            proxy_tunnel.refresh_proxy_ip(sidecar)
        sidecar.put_archive.assert_not_called()

    def test_tailscale_files(self):
        files = proxy_tunnel.secret_files(
            {"kind": "tailscale", "auth_key": AUTH_KEY, "exit_node": "exit-node-a"}, None, "w1-x"
        )
        assert files["auth_key"] == AUTH_KEY
        assert files["exit_node"] == "exit-node-a"
        assert files["hostname"] == "cashpilot-w1-x"


class TestTunnelImage:
    def test_floating_tag_is_refused(self):
        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": "drumsergio/cashpilot-tunnel:latest"}),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.tunnel_image()
        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": "drumsergio/cashpilot-tunnel"}),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.tunnel_image()

    def test_release_build_pins_its_own_version(self):
        env = {"CASHPILOT_VERSION": "1.64.0", "CASHPILOT_TUNNEL_IMAGE": ""}
        with patch.dict(os.environ, env):
            assert proxy_tunnel.tunnel_image() == "drumsergio/cashpilot-tunnel:1.64.0"

    def test_dev_build_without_override_is_refused(self):
        with (
            patch.dict(os.environ, {"CASHPILOT_VERSION": "", "CASHPILOT_TUNNEL_IMAGE": ""}),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.tunnel_image()


# ---------------------------------------------------------------------------
# Order and coupling
# ---------------------------------------------------------------------------


class TestOrder:
    def test_a_sidecar_that_cannot_start_keeps_the_running_copy(self):
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(proxy_tunnel, "tunnel_image", return_value="drumsergio/cashpilot-tunnel:1.64.0"),
            patch.object(proxy_tunnel, "_remove") as remove,
            patch.object(proxy_tunnel, "start_sidecar", side_effect=proxy_tunnel.ProxyTunnelError("No such image")),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.deploy("honeygain", 3, {"image": "honeygain/honeygain:1"}, _socks(), None)
        remove.assert_not_called()

    def test_a_failed_promotion_removes_the_staged_sidecar(self):
        sidecar = MagicMock(id="sidecar-id")
        sidecar.rename.side_effect = RuntimeError("409 Conflict")
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(proxy_tunnel, "tunnel_image", return_value="drumsergio/cashpilot-tunnel:1.64.0"),
            patch.object(proxy_tunnel, "_remove", return_value=[]),
            patch.object(proxy_tunnel, "start_sidecar", return_value=(sidecar, {"ip": "93.184.215.14"})),
            patch.object(orchestrator, "deploy_raw") as deploy_raw,
            pytest.raises(RuntimeError),
        ):
            proxy_tunnel.deploy("honeygain", 3, {"image": "honeygain/honeygain:1"}, _socks(), None)
        sidecar.remove.assert_called_once_with(force=True, v=True)
        deploy_raw.assert_not_called()

    def test_the_heartbeat_removes_a_stale_staged_sidecar_and_keeps_a_young_one(self):
        stale = _container("cashpilot-tunnel-x-p1-next", "x", proxy=1, role="tunnel")
        young = _container("cashpilot-tunnel-y-p1-next", "y", proxy=1, role="tunnel")
        young.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "Z")
        client = MagicMock()
        client.containers.list.return_value = [stale, young]
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(proxy_tunnel, "_read_exit", return_value=None),
        ):
            assert proxy_tunnel.status(collect_stats=False) == []
        stale.remove.assert_called_once_with(force=True, v=True)
        young.remove.assert_not_called()

    @pytest.mark.parametrize("op", ["stop", "start", "remove"])
    def test_stop_start_and_remove_wait_for_a_deploy_of_the_same_copy(self, op):
        import threading

        done = threading.Event()
        lock = proxy_tunnel._deploy_lock(1)
        lock.acquire()
        try:
            with patch.object(proxy_tunnel, f"_{op}", side_effect=lambda *a: done.set()):
                t = threading.Thread(target=getattr(proxy_tunnel, op), args=("x", 1))
                t.start()
                assert not done.wait(0.2), f"{op} ran while a deploy of the copy held its lock"
                lock.release()
                t.join(2)
            assert done.is_set()
        finally:
            if lock.locked():
                lock.release()

    def test_the_heartbeat_never_reports_a_staged_sidecar(self):
        earner = _container("cashpilot-x-p1", "x", proxy=1)
        tunnel = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel")
        staged = _container("cashpilot-tunnel-x-p1-next", "x", proxy=1, role="tunnel")
        staged.id = "id-staged"
        client = MagicMock()
        client.containers.list.return_value = [earner, tunnel, staged]
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(proxy_tunnel, "_read_exit", return_value=None),
        ):
            entries = proxy_tunnel.status(collect_stats=False)
        assert [(e["slug"], e["tunnel_container_id"]) for e in entries] == [("x", tunnel.short_id)]

    def test_remove_all_takes_earners_before_tunnels(self):
        tunnel = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel")
        earner = _container("cashpilot-x-p1", "x", proxy=1)
        tunnel.reload.side_effect = earner.reload.side_effect = NotFound("gone")
        client = MagicMock()
        client.containers.list.return_value = [tunnel, earner]
        with patch.object(orchestrator, "_get_client", return_value=client):
            assert proxy_tunnel.remove_all("x") == ["cashpilot-x-p1", "cashpilot-tunnel-x-p1"]

    def test_remove_all_says_so_when_a_copy_survives(self):
        """A copy Docker would not remove keeps its record on the UI, so the
        worker must not report it as removed."""
        tunnel = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel")
        earner = _container("cashpilot-x-p1", "x", proxy=1)
        tunnel.reload.side_effect = NotFound("gone")
        client = MagicMock()
        client.containers.list.return_value = [tunnel, earner]
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="cashpilot-x-p1"),
        ):
            proxy_tunnel.remove_all("x")

    def test_a_deploy_with_settings_that_cannot_work_keeps_the_running_copy(self):
        with (
            patch.object(orchestrator, "_get_client", return_value=MagicMock()),
            patch.object(proxy_tunnel, "tunnel_image", return_value="drumsergio/cashpilot-tunnel:1.64.0"),
            patch.object(proxy_tunnel, "resolve_proxy_ip", side_effect=proxy_tunnel.ProxyTunnelError("no such host")),
            patch.object(proxy_tunnel, "_remove") as remove,
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.deploy("x", 1, {"image": "x:1"}, _socks(host="gone.example"), None)
        remove.assert_not_called()

    def test_earner_restarts_when_its_tunnel_restarted_after_it(self):
        earner = _container("cashpilot-x-p1", "x", proxy=1)
        tunnel = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel")
        earner.attrs["State"]["StartedAt"] = "2026-11-04T10:00:00.1Z"
        tunnel.attrs["State"]["StartedAt"] = "2026-11-04T11:00:00.1Z"
        assert proxy_tunnel.earner_action(earner, tunnel, ready=True) == "restart"
        # Not before the tunnel's firewall is in and an exit was seen.
        assert proxy_tunnel.earner_action(earner, tunnel, ready=False) is None
        tunnel.attrs["State"]["StartedAt"] = "2026-11-04T09:00:00.1Z"
        assert proxy_tunnel.earner_action(earner, tunnel, ready=True) is None
        tunnel.status = "exited"
        tunnel.attrs["State"]["StartedAt"] = "2026-11-04T11:00:00.1Z"
        assert proxy_tunnel.earner_action(earner, tunnel, ready=True) is None

    def test_an_earner_left_stopped_by_a_reboot_starts_only_once_its_tunnel_is_ready(self):
        earner = _container("cashpilot-x-p1", "x", proxy=1, status="exited")
        tunnel = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel")
        client = _client_with(earner, tunnel)
        client.containers.list.return_value = [earner, tunnel]
        tunnel.exec_run.return_value = (1, b"")  # /run/ready not written yet
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(orchestrator, "_collect_stats_bulk", return_value={}),
        ):
            proxy_tunnel.status()
            earner.start.assert_not_called()
            tunnel.exec_run.return_value = (0, b'{"ip":"93.184.215.14","country":"DE"}')
            proxy_tunnel.status()
        earner.start.assert_called_once()
        earner.restart.assert_not_called()

    def test_status_reports_the_tunnels_traffic_and_exit(self):
        earner = _container("cashpilot-x-p1", "x", proxy=1)
        earner.attrs["Config"] = {"Image": "x/x:1.2"}
        tunnel = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel")
        tunnel.exec_run.return_value = (0, b'{"ip":"93.184.215.14","country":"DE"}')
        client = MagicMock()
        client.containers.list.return_value = [earner, tunnel]
        with (
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(orchestrator, "_collect_stats_bulk", return_value={tunnel.id: (0.1, 5.0, 1000, 200)}),
        ):
            (entry,) = proxy_tunnel.status()
        assert entry["slug"] == "x" and entry["proxy_id"] == 1
        # What the earner runs, so the UI can say a routed service's image is outdated.
        assert entry["image"] == "x/x:1.2"
        assert (entry["net_rx_bytes"], entry["net_tx_bytes"]) == (1000, 200)
        assert entry["exit_ip"] == "93.184.215.14" and entry["exit_country"] == "DE"


# ---------------------------------------------------------------------------
# Worker API
# ---------------------------------------------------------------------------


def _api():
    return TestClient(worker_api.app, raise_server_exceptions=False)


AUTH = {"Authorization": "Bearer test-fleet-key"}


class TestWorkerApi:
    def test_container_network_mode_is_still_refused_from_callers(self):
        with patch.object(worker_api, "_verify_api_key"):
            resp = _api().post(
                "/api/containers/honeygain/deploy",
                json={"image": "honeygain/honeygain:1", "network_mode": "container:abc"},
                headers=AUTH,
            )
        assert resp.status_code == 403

    @pytest.mark.parametrize(
        "extra",
        [{"ports": {"8080/tcp": 8080}}, {"volumes": {"/x": {"bind": "/y", "mode": "rw"}}}, {"network_mode": "host"}],
    )
    def test_proxied_copy_refuses_ports_volumes_and_network(self, extra):
        body = {"earner": {"image": "honeygain/honeygain:1", **extra}, "proxy": _socks()}
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(proxy_tunnel, "deploy") as deploy,
        ):
            resp = _api().post("/api/proxied/honeygain/3/deploy", json=body, headers=AUTH)
        assert resp.status_code == 400
        deploy.assert_not_called()

    @pytest.mark.parametrize(
        "extra",
        [
            {"cap_add": ["NET_ADMIN"]},
            {"cap_add": ["NET_RAW"]},
            {"cap_add": ["CAP_SYS_ADMIN"]},
            {"cap_add": ["all"]},
            {"devices": ["/dev/net/tun"]},
        ],
    )
    def test_proxied_copy_refuses_caps_and_devices_that_reach_the_tunnel(self, extra):
        body = {"earner": {"image": "mysteriumnetwork/myst:1", **extra}, "proxy": _socks()}
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_validate_deploy_spec"),
            patch.object(proxy_tunnel, "deploy") as deploy,
        ):
            resp = _api().post("/api/proxied/mysterium/3/deploy", json=body, headers=AUTH)
        assert resp.status_code == 400, resp.text
        deploy.assert_not_called()

    def test_validation_error_never_echoes_the_password(self):
        # No "kind": pydantic's error then echoes the whole proxy object as its input.
        proxy = {k: v for k, v in _socks().items() if k != "kind"}
        body = {"earner": {"image": "x"}, "proxy": proxy}
        with patch.object(worker_api, "_verify_api_key"):
            resp = _api().post("/api/proxied/honeygain/3/deploy", json=body, headers=AUTH)
        assert resp.status_code == 422
        assert PASSWORD not in resp.text

    def test_deploy_passes_the_plain_proxy_to_the_tunnel(self):
        body = {"earner": {"image": "honeygain/honeygain:1", "env": {"A": "b"}}, "proxy": _socks()}
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_validate_deploy_spec"),
            patch.object(worker_api, "_detect_egress_ip", return_value="192.0.2.1"),
            patch.object(proxy_tunnel, "deploy", return_value={"container_id": "c", "tunnel_id": "t"}) as deploy,
        ):
            resp = _api().post("/api/proxied/honeygain/3/deploy", json=body, headers=AUTH)
        assert resp.status_code == 200, resp.text
        slug, proxy_id, earner, proxy, own_ip = deploy.call_args.args
        assert (slug, proxy_id, own_ip) == ("honeygain", 3, "192.0.2.1")
        assert proxy["password"] == PASSWORD and earner["env"] == {"A": "b"}
        assert PASSWORD not in resp.text
        kwargs = deploy.call_args.kwargs
        assert kwargs.pop("deadline") > time.monotonic() + DEPLOY_DEADLINE_SECONDS - 60
        assert kwargs == {"only_if_running": False, "expected_container": "none"}

    def test_deploy_passes_only_if_running_through(self):
        body = {"earner": {"image": "honeygain/honeygain:1"}, "proxy": _socks(), "only_if_running": True}
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_validate_deploy_spec"),
            patch.object(worker_api, "_detect_egress_ip", return_value=None),
            patch.object(proxy_tunnel, "deploy", return_value={"container_id": "c", "tunnel_id": "t"}) as deploy,
        ):
            resp = _api().post("/api/proxied/honeygain/3/deploy", json=body, headers=AUTH)
        assert resp.status_code == 200, resp.text
        kwargs = deploy.call_args.kwargs
        assert kwargs.pop("deadline") > time.monotonic() + DEPLOY_DEADLINE_SECONDS - 60
        assert kwargs == {"only_if_running": True, "expected_container": "none"}

    def test_proxy_test_refuses_a_private_exit(self):
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_detect_egress_ip", return_value=None),
            patch.object(proxy_tunnel, "test", return_value={"ip": "10.0.0.5", "country": "", "ms": 5}),
        ):
            resp = _api().post("/api/proxy-test", json={"proxy": _socks()}, headers=AUTH)
        assert resp.status_code == 409

    def test_proxy_test_reports_the_exit(self):
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_detect_egress_ip", return_value=None),
            patch.object(proxy_tunnel, "test", return_value={"ip": "93.184.215.14", "country": "DE", "ms": 812}),
        ):
            resp = _api().post("/api/proxy-test", json={"proxy": _socks()}, headers=AUTH)
        assert resp.json() == {"exit_ip": "93.184.215.14", "country": "DE", "ms": 812}

    def test_removing_a_service_removes_its_proxied_copies(self):
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(orchestrator, "remove_service", return_value={"container": "cashpilot-x"}),
            patch.object(orchestrator, "remove_extra_instances", return_value=[]),
            patch.object(proxy_tunnel, "remove_all", return_value=["cashpilot-x-p1"]) as remove_all,
        ):
            resp = _api().delete("/api/containers/x", headers=AUTH)
        assert resp.status_code == 200
        remove_all.assert_called_once_with("x")
        assert resp.json()["proxied"] == ["cashpilot-x-p1"]


def _tailscale(**extra):
    return {"kind": "tailscale", "auth_key": AUTH_KEY, "exit_node": "exit-1", **extra}


class TestWorkerProxyValidation:
    @pytest.mark.parametrize(
        "proxy",
        [
            {"kind": "wireguard", "host": "203.0.113.9", "port": 51820},
            _tailscale(auth_key=None),
            _tailscale(exit_node="bad name; rm"),
            _tailscale(login_server="http://headscale.example"),
            _socks(host="bad host"),
            _socks(port=0),
            _socks(port=70000),
        ],
    )
    def test_a_malformed_proxy_is_refused_before_any_tunnel(self, proxy):
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(proxy_tunnel, "test") as test,
        ):
            resp = _api().post("/api/proxy-test", json={"proxy": proxy}, headers=AUTH)
        assert resp.status_code == 400, resp.text
        test.assert_not_called()
        assert PASSWORD not in resp.text and AUTH_KEY not in resp.text

    def test_a_tailscale_proxy_with_a_login_server_passes(self):
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_detect_egress_ip", side_effect=OSError("offline")),
            patch.object(proxy_tunnel, "test", return_value={"ip": "93.184.215.14", "country": "DE", "ms": 9}) as test,
        ):
            resp = _api().post(
                "/api/proxy-test",
                json={"proxy": _tailscale(login_server="https://hs.example")},
                headers=AUTH,
            )
        assert resp.status_code == 200, resp.text
        proxy, own_ip = test.call_args.args
        assert proxy["auth_key"] == AUTH_KEY and own_ip is None

    def test_a_proxied_copy_has_no_instance_number(self):
        body = {"earner": {"image": "honeygain/honeygain:1", "instance": 2}, "proxy": _socks()}
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(proxy_tunnel, "deploy") as deploy,
        ):
            resp = _api().post("/api/proxied/honeygain/3/deploy", json=body, headers=AUTH)
        assert resp.status_code == 400
        deploy.assert_not_called()


class TestWorkerProxiedOps:
    def test_stop_start_and_remove_reach_the_tunnel_module(self):
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(proxy_tunnel, "stop", return_value={"was_running": True}) as stop,
            patch.object(proxy_tunnel, "start", return_value={"exit": {"ip": "93.184.215.14"}}) as start,
            patch.object(proxy_tunnel, "remove", return_value=["cashpilot-x-p1", "cashpilot-tunnel-x-p1"]) as remove,
        ):
            api = _api()
            assert api.post("/api/proxied/x/1/stop", headers=AUTH).json() == {
                "status": "stopped",
                "was_running": True,
            }
            assert api.post("/api/proxied/x/1/start", headers=AUTH).json() == {
                "status": "started",
                "exit": {"ip": "93.184.215.14"},
            }
            assert api.delete("/api/proxied/x/1", headers=AUTH).json() == {
                "status": "removed",
                "containers": ["cashpilot-x-p1", "cashpilot-tunnel-x-p1"],
            }
        stop.assert_called_once_with("x", 1)
        start.assert_called_once_with("x", 1, None, None)
        remove.assert_called_once_with("x", 1)

    def test_a_windowed_log_read_filters_the_copy_and_says_so(self):
        """The UI's windowed health signals read a proxied copy as they read a direct one: filtered, and told so."""
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(proxy_tunnel, "grep_logs", return_value="2026-11-21 Error: x") as grep,
            patch.object(proxy_tunnel, "logs", return_value="tail") as tail,
        ):
            api = _api()
            window = api.get("/api/proxied/x/1/logs", params={"lines": 5000, "match": "Error", "since_hours": 48})
            plain = api.get("/api/proxied/x/1/logs", params={"lines": 20})
        assert window.json() == {"logs": "2026-11-21 Error: x", "filtered": True}
        (slug, pid, pattern), kw = grep.call_args
        assert (slug, pid, pattern.pattern, kw) == ("x", 1, "Error", {"since_hours": 24, "lines": 1000})
        assert plain.json() == {"logs": "tail"}, "no filter, no claim that one was applied"
        tail.assert_called_once_with("x", 1, 20)

    @pytest.mark.parametrize("match", ["(", "x" * 201])
    def test_a_bad_filter_is_a_400(self, match):
        with patch.object(worker_api, "_verify_api_key"), patch.object(proxy_tunnel, "grep_logs") as grep:
            resp = _api().get("/api/proxied/x/1/logs", params={"match": match, "since_hours": 1})
        assert resp.status_code == 400
        grep.assert_not_called()

    def test_grep_logs_reads_only_the_window_of_our_earner(self):
        earner = _copy("cashpilot-x-p1", "x", 1)
        earner.logs.return_value = iter([b"a Error one\nb fine\nc Err", b"or two"])
        with patch.object(orchestrator, "_get_client", return_value=_client_with(earner)):
            out = proxy_tunnel.grep_logs("x", 1, re.compile("Error"), since_hours=2)
            with pytest.raises(ValueError):
                proxy_tunnel.grep_logs("y", 1, re.compile("Error"), since_hours=2)
        assert out == "a Error one\nc Error two"
        kw = earner.logs.call_args.kwargs
        assert kw["stream"] is True and kw["follow"] is False
        assert time.time() - 2 * 3600 - 5 <= kw["since"] <= time.time() - 2 * 3600 + 5

    def test_a_restart_reaches_the_tunnel_module(self):
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(proxy_tunnel, "restart", return_value={"restarted": "cashpilot-x-p1"}) as restart,
        ):
            resp = _api().post("/api/proxied/x/1/restart", headers=AUTH)
        assert resp.json() == {"status": "restarted", "restarted": "cashpilot-x-p1"}
        restart.assert_called_once_with("x", 1)

    def test_a_start_with_the_proxy_hands_it_to_the_tunnel(self):
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_detect_egress_ip", return_value="192.0.2.1"),
            patch.object(proxy_tunnel, "start", return_value={"exit": {"ip": "93.184.215.14"}}) as start,
        ):
            resp = _api().post("/api/proxied/x/1/start", json={"proxy": _socks()}, headers=AUTH)
        assert resp.status_code == 200
        slug, pid, proxy, own_ip = start.call_args.args
        assert (slug, pid, proxy["host"], own_ip) == ("x", 1, "203.0.113.9", "192.0.2.1")
        assert proxy == worker_api.ProxySpec(**_socks()).plain()

    def test_a_service_removal_reports_proxied_copies_that_survived(self):
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(orchestrator, "remove_service", return_value={"container": "cashpilot-x"}),
            patch.object(orchestrator, "remove_extra_instances", return_value=[]),
            patch.object(
                proxy_tunnel,
                "remove_all",
                side_effect=proxy_tunnel.ProxyTunnelError("Docker did not remove cashpilot-x-p1"),
            ),
        ):
            resp = _api().delete("/api/containers/x", headers=AUTH)
        assert resp.status_code == 200
        assert "cashpilot-x-p1" in resp.json()["proxied_error"]

    @pytest.mark.parametrize(
        ("exc", "code"),
        [
            (proxy_tunnel.ProxyTunnelError("the proxy refused the login", 502), 502),
            (orchestrator.ContainerNetworkError("no such network"), 409),
            (ValueError("No proxied copy of x through proxy 1 on this worker"), 404),
            (RuntimeError(f"dial socks5://u1:{PASSWORD}@203.0.113.9:1080 failed"), 503),
            (KeyError(PASSWORD), 500),
        ],
    )
    def test_errors_map_to_a_status_and_never_carry_the_password(self, exc, code):
        for method, path in (
            ("post", "/api/proxied/x/1/stop"),
            ("post", "/api/proxied/x/1/start"),
            ("post", "/api/proxied/x/1/restart"),
            ("delete", "/api/proxied/x/1"),
        ):
            with (
                patch.object(worker_api, "_verify_api_key"),
                patch.object(proxy_tunnel, "stop", side_effect=exc),
                patch.object(proxy_tunnel, "start", side_effect=exc),
                patch.object(proxy_tunnel, "restart", side_effect=exc),
                patch.object(proxy_tunnel, "remove", side_effect=exc),
            ):
                resp = getattr(_api(), method)(path, headers=AUTH)
            assert resp.status_code == code, (path, resp.text)
            assert PASSWORD not in resp.text

    def test_a_docker_refusal_is_a_409_without_the_password(self):
        from docker.errors import APIError

        exc = APIError("conflict", explanation=f"bad mount socks5://u1:{PASSWORD}@h:1")
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(proxy_tunnel, "deploy", side_effect=exc),
            patch.object(worker_api, "_validate_deploy_spec"),
            patch.object(worker_api, "_detect_egress_ip", return_value=None),
        ):
            resp = _api().post(
                "/api/proxied/honeygain/3/deploy",
                json={"earner": {"image": "honeygain/honeygain:1"}, "proxy": _socks()},
                headers=AUTH,
            )
        assert resp.status_code == 409
        assert "Docker refused" in resp.text and PASSWORD not in resp.text

    def test_a_runtime_setting_error_keeps_its_status(self):
        exc = orchestrator.ContainerRuntimeError("daemon unreachable")
        exc.status_code = 503
        with (
            patch.object(worker_api, "_verify_api_key"),
            patch.object(worker_api, "_detect_egress_ip", return_value=None),
            patch.object(proxy_tunnel, "test", side_effect=exc),
        ):
            resp = _api().post("/api/proxy-test", json={"proxy": _socks()}, headers=AUTH)
        assert resp.status_code == 503


# ---------------------------------------------------------------------------
# stop / start / remove / test on the worker side
# ---------------------------------------------------------------------------


def _client_with(*containers):
    by_name = {c.name: c for c in containers}
    client = MagicMock()

    def get(name):
        if name not in by_name:
            raise NotFound(name)
        return by_name[name]

    client.containers.get.side_effect = get
    return client


class TestPairOps:
    def _pair(self, earner_status="running", tunnel_status="running"):
        earner = _container("cashpilot-x-p1", "x", proxy=1, status=earner_status)
        tunnel = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel", status=tunnel_status)
        return earner, tunnel

    def test_stop_takes_the_tunnel_before_its_earner(self):
        earner, tunnel = self._pair()
        order = MagicMock()
        order.attach_mock(earner.stop, "earner")
        order.attach_mock(tunnel.stop, "tunnel")
        with patch.object(orchestrator, "_get_client", return_value=_client_with(earner, tunnel)):
            proxy_tunnel.stop("x", 1)
        assert [c[0] for c in order.mock_calls] == ["tunnel", "earner"]

    def test_a_stop_that_fails_halfway_is_not_undone_by_the_heartbeat(self):
        """A ready tunnel beside a stopped earner is what the heartbeat starts
        again, so a failed stop must never leave that state."""
        for failing in ("tunnel", "earner"):
            earner, tunnel = self._pair()

            def stopped(c):
                return lambda **_kw: setattr(c, "status", "exited")

            earner.stop.side_effect = stopped(earner)
            tunnel.stop.side_effect = stopped(tunnel)
            (tunnel if failing == "tunnel" else earner).stop.side_effect = RuntimeError("daemon timeout")
            with (
                patch.object(orchestrator, "_get_client", return_value=_client_with(earner, tunnel)),
                pytest.raises(RuntimeError),
            ):
                proxy_tunnel.stop("x", 1)
            assert proxy_tunnel.earner_action(earner, tunnel, ready=True) is None, failing

    def test_stop_and_start_refuse_a_copy_that_is_not_ours(self):
        stranger = _container("cashpilot-x-p1", "y", proxy=1)
        with patch.object(orchestrator, "_get_client", return_value=_client_with(stranger)):
            with pytest.raises(ValueError):
                proxy_tunnel.stop("x", 1)
            with pytest.raises(ValueError):
                proxy_tunnel.start("x", 1)
        stranger.stop.assert_not_called()

    def test_start_refreshes_a_stopped_tunnel_and_waits_before_the_earner(self):
        earner, tunnel = self._pair(earner_status="exited", tunnel_status="exited")
        order = MagicMock()
        with (
            patch.object(orchestrator, "_get_client", return_value=_client_with(earner, tunnel)),
            patch.object(proxy_tunnel, "refresh_proxy_ip", side_effect=lambda c: order("refresh")) as refresh,
            patch.object(
                proxy_tunnel, "_wait_ready", side_effect=lambda c: (order("ready"), {"ip": "93.184.215.14"})[1]
            ),
        ):
            tunnel.start.side_effect = lambda: (order("tunnel"), setattr(tunnel, "status", "running"))
            # The earner starts only in the run that wrote /run/ready, read again just before it.
            tunnel.exec_run.return_value = (0, b'{"ip": "93.184.215.14"}')
            earner.start.side_effect = lambda: order("earner")
            out = proxy_tunnel.start("x", 1)
        assert [c.args[0] for c in order.call_args_list] == ["refresh", "tunnel", "ready", "earner"]
        refresh.assert_called_once_with(tunnel)
        earner.restart.assert_not_called()
        assert out == {"exit": {"ip": "93.184.215.14"}}

    def test_start_restarts_an_earner_still_running_in_the_old_namespace(self):
        earner, tunnel = self._pair()
        tunnel.exec_run.return_value = (0, b'{"ip": "93.184.215.14"}')
        with (
            patch.object(orchestrator, "_get_client", return_value=_client_with(earner, tunnel)),
            patch.object(proxy_tunnel, "refresh_proxy_ip") as refresh,
            patch.object(proxy_tunnel, "_wait_ready", return_value={"ip": "93.184.215.14"}),
        ):
            proxy_tunnel.start("x", 1)
        refresh.assert_not_called()
        earner.restart.assert_called_once()
        earner.start.assert_not_called()

    def test_a_legacy_start_whose_tunnel_has_no_exit_now_starts_no_earner(self):
        """_wait_ready saw /run/ready, then the tunnel restarted: the run the earner would join is not proven.
        The start says so instead of answering as if the copy started."""
        earner, tunnel = self._pair(earner_status="exited")
        tunnel.exec_run.return_value = (1, b"")
        with (
            patch.object(orchestrator, "_get_client", return_value=_client_with(earner, tunnel)),
            patch.object(proxy_tunnel, "_wait_ready", return_value={"ip": "93.184.215.14"}),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="was not started"),
        ):
            proxy_tunnel.start("x", 1)
        earner.start.assert_not_called()
        earner.restart.assert_not_called()

    def test_remove_takes_only_our_containers_and_their_volumes(self):
        earner, _ = self._pair()
        with patch.object(orchestrator, "_get_client", return_value=_client_with(earner)):
            assert proxy_tunnel.remove("x", 1) == ["cashpilot-x-p1"]
        earner.remove.assert_called_once_with(force=True, v=True)

    def test_a_proxy_test_removes_its_tunnel_on_success(self):
        sidecar = MagicMock()
        with (
            patch.object(orchestrator, "_get_client", return_value=MagicMock()),
            patch.object(
                proxy_tunnel, "start_sidecar", return_value=(sidecar, {"ip": "93.184.215.14", "country": "DE"})
            ),
        ):
            out = proxy_tunnel.test(_socks(), None)
        assert out["ip"] == "93.184.215.14" and isinstance(out["ms"], int)
        sidecar.remove.assert_called_once_with(force=True, v=True)


# ---------------------------------------------------------------------------
# An edited proxy reaches its copies; review follow-ups
# ---------------------------------------------------------------------------


def _files_in(blob):
    with tarfile.open(fileobj=io.BytesIO(blob)) as tar:
        return {m.name: tar.extractfile(m).read().decode() for m in tar.getmembers()}


class TestStartAppliesTheStoredProxy:
    def _pair(self, earner_status="exited", tunnel_status="exited"):
        earner = _container("cashpilot-x-p1", "x", proxy=1, status=earner_status)
        tunnel = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel", status=tunnel_status)
        tunnel.put_archive.return_value = True
        return earner, tunnel

    def test_a_host_that_no_longer_resolves_stops_the_start(self):
        """Keeping the old address would send the proxy login to whoever holds it now."""
        earner, tunnel = self._pair()
        with (
            patch.object(orchestrator, "_get_client", return_value=_client_with(earner, tunnel)),
            patch.object(proxy_tunnel, "_recorded_containers", return_value={earner.name: earner.id}),
            patch.object(proxy_tunnel, "resolve_proxy_ip", side_effect=proxy_tunnel.ProxyTunnelError("no such host")),
            pytest.raises(proxy_tunnel.ProxyTunnelError, match="no such host"),
        ):
            proxy_tunnel.start("x", 1, _socks(host="gw.example.net"), None)
        tunnel.start.assert_not_called()
        tunnel.put_archive.assert_not_called()

    def test_without_the_proxy_a_failed_lookup_stops_the_start_too(self):
        tunnel = MagicMock()
        tunnel.get_archive.return_value = (iter([b""]), {})
        with (
            patch.object(proxy_tunnel, "_read_secret_file_or_raise", return_value="gw.example.net"),
            patch.object(proxy_tunnel, "resolve_proxy_ip", side_effect=proxy_tunnel.ProxyTunnelError("no such host")),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.refresh_proxy_ip(tunnel)
        tunnel.put_archive.assert_not_called()


class TestReviewFollowUps:
    def test_stop_says_whether_the_copy_was_running(self):
        """A legacy pair (its own tunnel) counts as running only live: an older worker's stop left no marker, so
        down and unheld means its owner stopped it, and the cap must not mark it for its reset to start."""
        for earner_status, tunnel_status, was_held, expected in (
            ("running", "running", False, True),
            ("exited", "running", False, True),
            ("exited", "exited", False, False),
            ("exited", "exited", True, False),
        ):
            earner = _container("cashpilot-x-p1", "x", proxy=1, status=earner_status)
            tunnel = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel", status=tunnel_status)
            with (
                patch.object(orchestrator, "_get_client", return_value=_client_with(earner, tunnel)),
                patch.object(proxy_tunnel, "held", return_value={"cashpilot-x-p1"} if was_held else set()),
                patch.object(proxy_tunnel, "_set_held"),
            ):
                assert proxy_tunnel.stop("x", 1) == {"was_running": expected}

    def test_no_tunnel_restarts_with_docker(self):
        """A tunnel Docker starts on its own has a namespace open before cp-tunnel's first command (sidecar_kwargs)."""
        with patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": "drumsergio/cashpilot-tunnel:1.64.0"}):
            test_kw = proxy_tunnel.sidecar_kwargs("cashpilot-tunnel-test-ab", proxy_tunnel.TEST_SLUG, None, None, "t")
            copy_kw = proxy_tunnel.sidecar_kwargs("cashpilot-tunnel-p1", proxy_tunnel.SHARED_SLUG, 1, None, "p1")
        assert test_kw["restart_policy"] == {"Name": "no"}
        assert copy_kw["restart_policy"] == {"Name": "no"}

    def test_leftover_test_tunnels_are_swept_and_copies_are_not(self):
        leftover = _container("cashpilot-tunnel-test-ab", proxy_tunnel.TEST_SLUG, role="tunnel")
        copy_tunnel = _container("cashpilot-tunnel-proxy-test-p1", proxy_tunnel.TEST_SLUG, proxy=1, role="tunnel")
        client = MagicMock()
        client.containers.list.return_value = [leftover, copy_tunnel]
        with patch.object(orchestrator, "_get_client", return_value=client):
            assert proxy_tunnel.sweep_test_tunnels() == ["cashpilot-tunnel-test-ab"]
        leftover.remove.assert_called_once_with(force=True, v=True)
        copy_tunnel.remove.assert_not_called()

    def test_a_test_tunnel_younger_than_the_worker_is_left_to_its_test(self):
        """A worker that started without Docker sweeps with its API serving (worker_api._wait_for_docker_loop)."""
        leftover = _container("cashpilot-tunnel-test-ab", proxy_tunnel.TEST_SLUG, role="tunnel")
        in_flight = _container("cashpilot-tunnel-test-cd", proxy_tunnel.TEST_SLUG, role="tunnel")
        in_flight.attrs["Created"] = (datetime.now(UTC) - timedelta(seconds=5)).isoformat().replace("+00:00", "Z")
        client = MagicMock()
        client.containers.list.side_effect = [[leftover, in_flight], []]
        with patch.object(orchestrator, "_get_client", return_value=client):
            assert proxy_tunnel.sweep_test_tunnels(min_age=600) == ["cashpilot-tunnel-test-ab"]
        in_flight.remove.assert_not_called()

    def test_a_staged_sidecar_of_a_deploy_that_died_is_swept(self):
        staged = _container("cashpilot-tunnel-x-p1-next", "x", proxy=1, role="tunnel")
        live = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel")
        client = MagicMock()
        answers = iter([[], [staged, live]])
        client.containers.list.side_effect = lambda **_kw: next(answers, [])
        with patch.object(orchestrator, "_get_client", return_value=client):
            assert proxy_tunnel.sweep_test_tunnels() == ["cashpilot-tunnel-x-p1-next"]
        live.remove.assert_not_called()

    def test_a_young_staged_sidecar_is_left_to_its_deploy(self):

        young = _container("cashpilot-tunnel-x-p1-next", "x", proxy=1, role="tunnel")
        young.attrs["Created"] = datetime.now(UTC).isoformat().replace("+00:00", "123Z")
        client = MagicMock()
        client.containers.list.side_effect = [[], [young]]
        with patch.object(orchestrator, "_get_client", return_value=client):
            assert proxy_tunnel.sweep_test_tunnels() == []
        young.remove.assert_not_called()

    def test_two_deploys_of_one_copy_take_turns(self):
        import threading

        inside, overlap = [], []
        gate = threading.Event()

        def slow(*_a, **_kw):
            if inside:
                overlap.append(True)
            inside.append(True)
            gate.wait(0.2)
            inside.pop()
            return {}

        with patch.object(proxy_tunnel, "_deploy", side_effect=slow):
            threads = [threading.Thread(target=proxy_tunnel.deploy, args=("x", 1, {}, {}, None)) for _ in range(2)]
            for t in threads:
                t.start()
            for t in threads:
                t.join()
        assert not overlap

    def test_a_probe_answer_that_is_not_an_ip_is_not_ready(self):
        sidecar = MagicMock(status="running")
        sidecar.exec_run.return_value = (0, b'{"ip":"e","country":""}\n')
        assert proxy_tunnel._read_exit(sidecar) is None
        sidecar.exec_run.return_value = (0, b'{"ip":"93.184.215.14","country":"DE"}\n')
        assert proxy_tunnel._read_exit(sidecar)["ip"] == "93.184.215.14"

    def test_an_unversioned_worker_has_no_tunnel_image(self):
        with (
            patch.dict(os.environ, {"CASHPILOT_VERSION": "latest", "CASHPILOT_TUNNEL_IMAGE": ""}),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.tunnel_image()

    @pytest.mark.parametrize(
        "server", ["https://u:p@hs.example", "https://hs.example/?k=v", "https://hs.example/#x", "https://@hs.example"]
    )
    def test_a_login_server_with_a_secret_part_is_refused(self, server):
        with patch.object(worker_api, "_verify_api_key"):
            resp = _api().post("/api/proxy-test", json={"proxy": _tailscale(login_server=server)}, headers=AUTH)
        assert resp.status_code == 400


# ---------------------------------------------------------------------------
# A stopped tunnel leaves no tailnet device behind
# ---------------------------------------------------------------------------

_CP_TUNNEL = (Path(__file__).resolve().parent.parent / "tunnel" / "cp-tunnel").read_text()
_CP_PROBE = Path(__file__).resolve().parent.parent / "tunnel" / "cp-probe"
#: For a test of one step on its own: every step gets its full cap, as before the deadline is near.
_NO_DEADLINE = 'cap() { echo "$1"; }\n'


def _logout_seconds() -> int:
    """How long cp-tunnel gives ``tailscale logout`` when it is stopped."""
    found = re.search(r"timeout (\d+) tailscale --socket=\S+ logout", _CP_TUNNEL)
    assert found, "cp-tunnel no longer logs out of the tailnet when it is stopped"
    return int(found.group(1))


class TestATunnelLogsOutOfTheTailnetWhenStopped:
    """Killed before its logout, a tunnel's ephemeral device stays in the
    tailnet offline, and the next start of that copy joins as "<name>-1"."""

    def test_the_tunnel_logs_out_on_a_stop(self):
        assert re.search(r"^trap leave TERM INT$", _CP_TUNNEL, re.M)
        leave = _CP_TUNNEL.split("leave() {", 1)[1].split("\n}", 1)[0]
        assert "logout" in leave and "exit 0" in leave

    def _stop_timeout(self, container):
        container.stop.assert_called_once()
        return container.stop.call_args.kwargs["timeout"]

    def test_a_proxy_test_gives_its_tunnel_time_to_log_out(self):
        sidecar = MagicMock()
        with (
            patch.object(orchestrator, "_get_client", return_value=MagicMock()),
            patch.object(proxy_tunnel, "start_sidecar", return_value=(sidecar, {"ip": "93.184.215.14"})),
        ):
            proxy_tunnel.test(_socks(), None)
        assert self._stop_timeout(sidecar) > _logout_seconds()

    def test_a_tunnel_that_fails_to_start_gets_time_to_log_out(self):
        client = MagicMock()
        created = MagicMock(id="sidecar-id", status="exited")
        created.put_archive.return_value = True
        created.logs.return_value = b"the exit node refused"
        client.containers.create.return_value = created
        with (
            patch.dict(os.environ, {"CASHPILOT_TUNNEL_IMAGE": "drumsergio/cashpilot-tunnel:1.64.0"}),
            patch.object(orchestrator, "container_network", return_value=None),
            pytest.raises(proxy_tunnel.ProxyTunnelError),
        ):
            proxy_tunnel.start_sidecar(client, "cashpilot-tunnel-x-p1", "x", 1, _socks(), None)
        assert self._stop_timeout(created) > _logout_seconds()

    def test_a_swept_test_tunnel_gets_time_to_log_out(self):
        leftover = _container("cashpilot-tunnel-test-ab", proxy_tunnel.TEST_SLUG, role="tunnel")
        client = MagicMock()
        client.containers.list.side_effect = [[leftover], []]
        with patch.object(orchestrator, "_get_client", return_value=client):
            proxy_tunnel.sweep_test_tunnels()
        assert self._stop_timeout(leftover) > _logout_seconds()

    def test_a_removed_copy_gives_its_tunnel_time_to_log_out(self):
        earner = _container("cashpilot-x-p1", "x", proxy=1)
        tunnel = _container("cashpilot-tunnel-x-p1", "x", proxy=1, role="tunnel")
        with patch.object(orchestrator, "_get_client", return_value=_client_with(earner, tunnel)):
            proxy_tunnel.remove("x", 1)
        assert self._stop_timeout(tunnel) > _logout_seconds()


# ---------------------------------------------------------------------------
# cp-tunnel's firewall: the older rule when nft refuses the cgroup one
# ---------------------------------------------------------------------------


def _run_firewall_step(
    tmp_path: Path, nft_mode: str, *, gate: bool = False, forwarding: str = "1", inner: bool = True
) -> tuple[int, str, str]:
    """Run cp-tunnel up to its rules being loaded, with stub ip, stat, nft and curl.

    ``nft_mode``: ``match`` (the cgroup rule loads and counts the probe),
    ``no-cgroup`` (nft refuses any rule set naming cgroupv2), ``refuse`` (it
    refuses every rule set). ``gate`` runs it as an isolated copy's gate, with
    ``forwarding`` in ip_forward and, when ``inner``, a second interface (eth1).
    """
    import subprocess

    run = tmp_path / "run"
    secret = run / "cashpilot-secret"
    secret.mkdir(parents=True)
    for key, value in {"kind": "socks5", "proxy_ip": "203.0.113.5", "proxy_port": "1080"}.items():
        (secret / key).write_text(value)
    if gate:
        (secret / "gate").write_text("1")
    (tmp_path / "cgroup").write_text("0::/docker/abc\n")
    (tmp_path / "ip_forward").write_text(forwarding + "\n")
    addrs = "1: lo    inet 127.0.0.1/8 scope host lo\n2: eth0    inet 172.17.0.2/16 scope global eth0\n"
    if inner:
        addrs += "3: eth1    inet 10.99.0.2/24 scope global eth1\n"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    stubs = {
        "ip": f'case "$*" in *"-o addr"*) printf "{addrs}" ;; *) echo "default via 172.17.0.1 dev eth0" ;; esac',
        "stat": "echo cgroup2fs",
        "curl": "exit 0",
        "nft": f"""
loaded={run}/loaded.nft
if [ "$1" = -f ]; then
    case {nft_mode} in
    refuse) echo "nft: refused" >&2; exit 1 ;;
    no-cgroup) if grep -q cgroupv2 "$2"; then echo "nft: no cgroupv2" >&2; exit 1; fi ;;
    esac
    cp "$2" "$loaded"
    exit 0
fi
if [ {nft_mode} = match ]; then sed 's/counter/counter packets 1 bytes 60/' "$loaded"; else cat "$loaded"; fi
""",
    }
    for name, body in stubs.items():
        (bin_dir / name).write_text(f"#!/bin/sh\n{body}\n")
        (bin_dir / name).chmod(0o755)
    head = _CP_TUNNEL.split("probe_until_ready() {")[0]
    assert "load_rules" in head
    script = (
        head.replace("/run/", f"{run}/")
        .replace("/run\n", f"{run}\n")
        .replace("/proc/self/cgroup", str(tmp_path / "cgroup"))
        .replace("/proc/sys/net/ipv4/ip_forward", str(tmp_path / "ip_forward"))
    )
    script += f'\necho RULES_LOADED\ncat "{run}/loaded.nft"\n'
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"}
    proc = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=30)
    return proc.returncode, proc.stdout, proc.stderr


class TestTheTunnelFirewallFallsBack:
    def test_a_kernel_that_matches_gets_the_cgroup_rule(self, tmp_path):
        code, out, _err = _run_firewall_step(tmp_path, "match")
        assert code == 0 and "RULES_LOADED" in out
        assert "socket cgroupv2" in out

    def test_an_nft_that_refuses_the_cgroup_rule_gets_the_older_rule(self, tmp_path):
        code, out, err = _run_firewall_step(tmp_path, "no-cgroup")
        assert code == 0, err
        assert "socket cgroupv2" not in out
        assert 'oifname "eth0" ip daddr 203.0.113.5 tcp dport 1080 accept' in out
        assert "policy drop" in out
        assert "can reach the proxy directly too" in err

    def test_an_nft_that_refuses_every_rule_keeps_the_tunnel_down(self, tmp_path):
        code, out, err = _run_firewall_step(tmp_path, "refuse")
        assert code != 0 and "RULES_LOADED" not in out
        assert "refusing to start" in err


class TestTheGateOfAnIsolatedCopy:
    """A gate forwards what its copy sends into the tunnel, and nothing anywhere else."""

    def test_its_copy_reaches_the_tunnel_only(self, tmp_path):
        code, out, err = _run_firewall_step(tmp_path, "match", gate=True)
        assert code == 0, err
        rules = out.split("RULES_LOADED", 1)[1]
        chain = rules.split("chain gate_forward {", 1)[1].split("\n    }", 1)[0]
        lines = [line.strip() for line in chain.strip().splitlines()]
        assert lines[0] == "type filter hook forward priority 0; policy drop;"
        assert 'iifname "tun0" oifname "eth1" ct state established,related accept' in lines
        # The private ranges are dropped before the copy's accept, never after.
        deny = next(i for i, line in enumerate(lines) if line.startswith('iifname "eth1" oifname "tun0" ip daddr {'))
        accept = lines.index('iifname "eth1" oifname "tun0" accept')
        assert lines[deny].endswith("drop") and deny < accept
        # No rule lets it out of the real interface.
        assert not [line for line in lines if 'oifname "eth0"' in line]
        # tun2proxy answers any source: no masquerade into tun0.
        assert "gate_nat" not in rules and "masquerade" not in chain
        # Its copy's lookups go where cp-inner sends them: only a WireGuard
        # gate sends them on to a resolver of its own choice.
        assert "gate_dns" not in rules
        assert 'oifname "eth1" ip protocol icmp accept' in rules

    def test_a_plain_tunnel_has_no_forward_chain(self, tmp_path):
        code, out, err = _run_firewall_step(tmp_path, "match")
        assert code == 0, err
        assert "gate_forward" not in out and 'oifname "eth1"' not in out

    def test_a_gate_without_forwarding_or_without_its_copys_network_never_starts(self, tmp_path):
        code, out, err = _run_firewall_step(tmp_path / "a", "match", gate=True, forwarding="0")
        assert code != 0 and "RULES_LOADED" not in out and "without IP forwarding" in err
        code, out, err = _run_firewall_step(tmp_path / "b", "match", gate=True, inner=False)
        assert code != 0 and "RULES_LOADED" not in out and "no interface on its copy's network" in err


def _run_until_rules_logged(tmp_path: Path) -> tuple[int, list[str], str]:
    """Run cp-tunnel up to its rules being loaded, logging every settings read, route read and nft load in order."""
    import shutil
    import subprocess

    run = tmp_path / "run"
    secret = run / "cashpilot-secret"
    secret.mkdir(parents=True)
    for key, value in {"kind": "socks5", "proxy_ip": "203.0.113.5", "proxy_port": "1080"}.items():
        (secret / key).write_text(value)
    events = tmp_path / "events"
    real_cat = shutil.which("cat")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    stubs = {
        "cat": f'case "$*" in *cashpilot-secret*) echo "read $*" >>{events} ;; esac\nexec {real_cat} "$@"',
        "ip": f'echo "ip $*" >>{events}\necho "default via 172.17.0.1 dev eth0"',
        "stat": "echo tmpfs",
        "nft": f'if [ "$1" = -f ]; then echo "nft-load" >>{events}; {real_cat} "$2" >>{events}; fi',
    }
    for name, body in stubs.items():
        (bin_dir / name).write_text(f"#!/bin/sh\n{body}\n")
        (bin_dir / name).chmod(0o755)
    head = _CP_TUNNEL.split("probe_until_ready() {")[0]
    script = head.replace("/run/", f"{run}/").replace("/run\n", f"{run}\n")
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"}
    proc = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=30)
    return proc.returncode, events.read_text().splitlines() if events.exists() else [], proc.stderr


def _first_ruleset(lines: list[str]) -> str:
    start = lines.index("nft-load") + 1
    end = next((i for i in range(start, len(lines)) if lines[i] == "nft-load"), len(lines))
    return "\n".join(lines[start:end])


class TestTheTunnelClosesItsNamespaceFirst:
    """A tunnel run started by hand (Docker starts none by itself any more): an earner started into it before
    cp-tunnel had read its settings, set its routes and loaded its rules could send from the box's own address."""

    def test_the_first_thing_loaded_is_a_table_that_lets_nothing_out(self, tmp_path):
        code, lines, err = _run_until_rules_logged(tmp_path)
        assert code == 0, err
        assert lines and lines[0] == "nft-load", f"something ran before the first nft load: {lines[:3]}"
        first = _first_ruleset(lines)
        out = first.split("chain out {", 1)[1].split("}", 1)[0]
        assert "policy drop;" in out and "accept" not in out
        inbound = first.split("chain in {", 1)[1].split("}", 1)[0]
        assert "policy drop;" in inbound and "accept" not in inbound
        # The real rules replace it in one transaction, on the same table.
        assert "delete table inet cashpilot" in first
        assert lines.count("nft-load") == 2
        real = "\n".join(lines[len(lines) - lines[::-1].index("nft-load") :])
        assert 'oifname "eth0" ip daddr 203.0.113.5 tcp dport 1080 accept' in real

    def test_no_setting_or_route_is_read_before_it(self, tmp_path):
        _code, lines, _err = _run_until_rules_logged(tmp_path)
        before = lines[: lines.index("nft-load")]
        assert not [e for e in before if e.startswith(("read ", "ip "))]
        # Control: the settings and the routes are read, after it.
        assert any(e.startswith("read ") for e in lines) and any(e.startswith("ip ") for e in lines)

    def test_ready_is_written_only_after_the_real_rules(self):
        """/run/ready is written by the probe alone, which starts after the real rules are loaded."""
        assert _CP_TUNNEL.count("/run/ready.tmp /run/ready") == 1
        assert _CP_TUNNEL.index("nft -f /run/cp-tunnel-closed.nft") < _CP_TUNNEL.index("KIND=$(read_key kind)")
        probe = _CP_TUNNEL.index("(probe_until_ready ||")
        assert _CP_TUNNEL.rindex("load_rules ||") < probe

    def test_a_closing_table_nft_refuses_keeps_the_tunnel_down(self, tmp_path):
        """Not closed, never started: nothing below may run on an open namespace."""
        import subprocess

        bin_dir = tmp_path / "bin"
        bin_dir.mkdir()
        (bin_dir / "nft").write_text("#!/bin/sh\nexit 1\n")
        (bin_dir / "nft").chmod(0o755)
        (bin_dir / "ip").write_text(f"#!/bin/sh\ntouch {tmp_path}/routes-read\n")
        (bin_dir / "ip").chmod(0o755)
        (tmp_path / "run").mkdir()
        head = _CP_TUNNEL.split("probe_until_ready() {")[0].replace("/run/", f"{tmp_path}/run/")
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"}
        proc = subprocess.run(["sh", "-c", head], env=env, capture_output=True, text=True, timeout=30)
        assert proc.returncode != 0 and "refusing to start" in proc.stderr
        assert not (tmp_path / "routes-read").exists()


# ---------------------------------------------------------------------------
# cp-tunnel: when names go back to the proxy (--dns virtual)
# ---------------------------------------------------------------------------


def _proxy_refuses_dns(tmp_path: Path, scheme: str, first_rc: int, out: str, rc: int) -> bool:
    """Run cp-tunnel's proxy_refuses_dns with a stub curl.

    The stub answers the first request (the proxy carries a connection) with
    ``first_rc``, and the request to port 53 by printing ``out`` (what its
    ``-w`` asks for) and exiting ``rc``. The values are what curl 8 gives:
    checked against a SOCKS5 proxy that refuses (97, pretransfer 0), stalls the
    CONNECT (28, pretransfer 0), connects and then hears nothing (28,
    pretransfer > 0), or connects and is closed (56, pretransfer > 0).
    """
    import subprocess

    start = _CP_TUNNEL.index("    proxy_refuses_dns() {")
    body = _CP_TUNNEL[start : _CP_TUNNEL.index("\n    }\n", start) + len("\n    }\n")]
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "curl").write_text(
        '#!/bin/sh\ncase "$*" in *:53/*) printf %s "$STUB_OUT"; exit "$STUB_RC" ;; esac\nexit "$STUB_FIRST"\n'
    )
    (bin_dir / "curl").chmod(0o755)
    script = (
        f'read_key() {{ case "$1" in proxy_scheme) echo {scheme} ;; *) echo ;; esac; }}\n'
        f"{_NO_DEADLINE}PROXY_IP=203.0.113.5 PROXY_PORT=1080 DNS_TARGET=1.1.1.1\n"
        f"{body}\nproxy_refuses_dns\n"
    )
    env = {
        **os.environ,
        "PATH": f"{bin_dir}:{os.environ['PATH']}",
        "STUB_FIRST": str(first_rc),
        "STUB_OUT": out,
        "STUB_RC": str(rc),
    }
    proc = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=30)
    return proc.returncode == 0


class TestTheTunnelFallsBackToProxyDns:
    @pytest.mark.parametrize(
        ("scheme", "out", "rc"),
        [
            ("socks5", "0.000000", 97),  # refused
            ("socks5", "0.000000", 28),  # the CONNECT to port 53 stalls past 6 s
            ("http", "403", 56),  # refused
            ("http", "000", 28),  # no answer to the CONNECT within 6 s
            ("http", "000", 52),  # closed without an answer
        ],
    )
    def test_a_working_proxy_that_will_not_open_port_53(self, tmp_path, scheme, out, rc):
        assert _proxy_refuses_dns(tmp_path, scheme, 0, out, rc)

    @pytest.mark.parametrize(
        ("scheme", "out", "rc"),
        [
            ("socks5", "0.005044", 28),  # connected; the resolver ignores the HTTP request
            ("socks5", "0.008344", 56),  # connected; the resolver closes
            ("http", "200", 52),
            ("http", "200", 28),
        ],
    )
    def test_control_a_proxy_that_opens_port_53_keeps_dns_over_tcp(self, tmp_path, scheme, out, rc):
        assert not _proxy_refuses_dns(tmp_path, scheme, 0, out, rc)

    @pytest.mark.parametrize("scheme", ["socks5", "http"])
    def test_control_a_proxy_that_is_down_never_switches(self, tmp_path, scheme):
        assert not _proxy_refuses_dns(tmp_path, scheme, 7, "0.000000" if scheme == "socks5" else "000", 28)


def _dns_rounds(tmp_path: Path, resolves: str, step: int) -> list[str]:
    """Run cp-tunnel's wait for DNS before the probe, with stub getent, date and a proxy that allows port 53.

    ``resolves``: the names the resolver answers. The stub clock moves ``step``
    seconds each time it is read. Returns the names asked, in order.
    """
    import subprocess

    start = _CP_TUNNEL.index("    start_tun2proxy over-tcp\n") + len("    start_tun2proxy over-tcp\n")
    loop = _CP_TUNNEL[start : _CP_TUNNEL.index("\n    done\n", start) + len("\n    done\n")]
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    asked = tmp_path / "asked"
    clock = tmp_path / "clock"
    clock.write_text("0")
    stubs = {
        "getent": f'echo "$2" >>{asked}\ncase " $STUB_RESOLVES " in *" $2 "*) exit 0 ;; esac\nexit 2',
        "date": f"t=$(cat {clock})\necho $((t + {step})) >{clock}\necho $t",
        "timeout": 'shift\nexec "$@"',
        "sleep": "exit 0",
    }
    for name, body in stubs.items():
        (bin_dir / name).write_text(f"#!/bin/sh\n{body}\n")
        (bin_dir / name).chmod(0o755)
    script = f"{_NO_DEADLINE}proxy_refuses_dns() {{ return 1; }}\n/bin/sleep 30 &\nTPID=$!\n{loop}kill $TPID\n"
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "STUB_RESOLVES": resolves}
    proc = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=30)
    assert proc.returncode == 0, proc.stderr
    return asked.read_text().split() if asked.exists() else []


def _dns_mode_after_wait(tmp_path: Path, blocked: str, **stubs_over: str) -> list[str]:
    """Run cp-tunnel's wait with its real proxy_refuses_dns, against an HTTP proxy that refuses port 53.

    No name resolves (over-tcp DNS needs port 53). ``blocked``: the names the
    proxy will not carry. ``stubs_over`` replaces stub commands by name. Returns
    the DNS modes tun2proxy was started again with; the clock reading at each
    restart is written to ``tmp_path / "switched"``.
    """
    import subprocess

    start = _CP_TUNNEL.index("    proxy_refuses_dns() {")
    body = _CP_TUNNEL[start : _CP_TUNNEL.index("\n    }\n", start) + len("\n    }\n")]
    begin = _CP_TUNNEL.index("    start_tun2proxy over-tcp\n") + len("    start_tun2proxy over-tcp\n")
    loop = _CP_TUNNEL[begin : _CP_TUNNEL.index("\n    done\n", begin) + len("\n    done\n")]
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    clock = tmp_path / "clock"
    clock.write_text("0")
    modes = tmp_path / "modes"
    stubs = {
        "getent": "exit 2",
        "date": f"t=$(cat {clock})\necho $((t + 1)) >{clock}\necho $t",
        "timeout": 'shift\nexec "$@"',
        "sleep": "exit 0",
        "ip": "exit 0",
        "curl": 'case "$*" in *:53/*) printf 403; exit 56 ;; esac\n'
        'for n in $STUB_BLOCKED; do case "$*" in *"https://$n/"*) exit 7 ;; esac; done\nexit 0',
        **stubs_over,
    }
    for name, stub in stubs.items():
        (bin_dir / name).write_text(f"#!/bin/sh\n{stub}\n")
        (bin_dir / name).chmod(0o755)
    script = (
        'read_key() { case "$1" in proxy_scheme) echo http ;; *) echo ;; esac; }\n'
        f"{_NO_DEADLINE}PROXY_IP=203.0.113.5 PROXY_PORT=3128 DNS_TARGET=1.1.1.1\n"
        f'start_tun2proxy() {{ echo "$1" >>{modes}; date +%s >>{tmp_path / "switched"}; /bin/sleep 30 & TPID=$!; }}\n'
        f"{body}\n/bin/sleep 30 &\nTPID=$!\n{loop}kill $TPID\n"
    )
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "STUB_BLOCKED": blocked}
    proc = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=30)
    assert proc.returncode == 0, proc.stderr
    return modes.read_text().split() if modes.exists() else []


class TestTheTunnelFallsBackOnAnyProbeEndpoint:
    def test_a_proxy_that_blocks_one_endpoint_still_gets_proxy_dns(self, tmp_path):
        """It refuses port 53 and api.ipify.org: the same round asks through it for the other two, and works."""
        assert _dns_mode_after_wait(tmp_path, "api.ipify.org") == ["virtual"]

    def test_stalls_on_two_endpoints_and_on_port_53_still_reach_the_third_in_time(self, tmp_path):
        """Each stall costs its 6 s. Asked one per round, icanhazip.com came in a round the 15 s bound never started.

        The clock runs five times real time, so the 6 s stalls are 1.2 s sleeps.
        """
        import time

        stall = "/bin/sleep 1.2; printf 000; exit 28"
        modes = _dns_mode_after_wait(
            tmp_path,
            "",
            # Perl, not Python: pytest-cov hooks every Python child, which made the clock itself slow.
            date=f"exec perl -MTime::HiRes=time -e 'printf \"%d\\n\", (time - {time.time()}) * 5'",
            getent="/bin/sleep 1.2; exit 2",
            curl=f'case "$*" in *:53/*|*https://api.ipify.org/*|*https://ifconfig.me/*) {stall} ;; esac\nexit 0',
            sleep="/bin/sleep 0.2",
        )
        assert modes == ["virtual"]
        # One round of three 6 s stalls, so the exit probe keeps most of the worker's 45 s wait.
        assert int((tmp_path / "switched").read_text()) < 30

    def test_control_a_proxy_that_carries_nothing_keeps_dns_over_tcp(self, tmp_path):
        assert _dns_mode_after_wait(tmp_path, "api.ipify.org ifconfig.me icanhazip.com") == []


def _ready_at_worst_case(tmp_path: Path) -> tuple[int | None, list[str]]:
    """Run cp-tunnel from its deadline to /run/ready, with the real cp-probe, against the slowest working proxy.

    An HTTP proxy that refuses port 53, so names are not resolved until the
    switch: the first round's lookup stalls its 6 s, the liveness requests
    stall their 6 s (asked at once, so one stub stall stands for them), and the
    port 53 check stalls its 6 s. Then the probe: the first two endpoints stall
    their 8 s, the third answers in 4 s, and the country lookup stalls its 8 s.
    Every stall lasts what its timeout allows, on a stub clock that a stall
    moves on. Returns the clock when /run/ready was written (None if never)
    and the DNS modes started.
    """
    import subprocess

    def part(start_marker: str, end_marker: str) -> str:
        start = _CP_TUNNEL.index(start_marker)
        return _CP_TUNNEL[start : _CP_TUNNEL.index(end_marker, start) + len(end_marker)]

    deadline = part("DEADLINE=", "\n}\n")
    ready = tmp_path / "ready"
    probe = part("probe_until_ready() {", "\n}\n").replace("/run/ready", str(ready))
    refuses = part("    proxy_refuses_dns() {", "\n    }\n")
    begin = _CP_TUNNEL.index("    start_tun2proxy over-tcp\n") + len("    start_tun2proxy over-tcp\n")
    loop = _CP_TUNNEL[begin : _CP_TUNNEL.index("\n    done\n", begin) + len("\n    done\n")]
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    clock = tmp_path / "clock"
    clock.write_text("0")
    modes = tmp_path / "modes"
    nap = f"nap() {{ echo $(($(cat {clock}) + $1)) >{clock}; }}\n"
    stubs = {
        "date": f"cat {clock}",
        "timeout": 'export STUB_LIMIT="$1"\nshift\nexec "$@"',
        "getent": f'{nap}nap "$STUB_LIMIT"\nexit 2',
        "sleep": f'{nap}nap "$1"',
        "curl": nap + 'm=\nprev=\nfor a in "$@"; do case "$prev" in -m | --max-time) m=$a ;; esac; prev=$a; done\n'
        'case "$*" in\n'
        '*" -x "*https://icanhazip.com/* | *" -x "*https://ifconfig.me/*) exit 0 ;;\n'
        '*"https://icanhazip.com") if [ "$m" -ge 4 ]; then nap 4; echo 203.0.113.7; exit 0; fi ;;\n'
        "esac\n"
        # A stall writes nothing but what -w asks for: no answer to the CONNECT.
        'nap "$m"\ncase "$*" in *:53/*) printf 000 ;; esac\nexit 28',
    }
    for name, stub in stubs.items():
        (bin_dir / name).write_text(f"#!/bin/sh\n{stub}\n")
        (bin_dir / name).chmod(0o755)
    (bin_dir / "cp-probe").write_text(_CP_PROBE.read_text())
    (bin_dir / "cp-probe").chmod(0o755)
    script = (
        'read_key() { case "$1" in proxy_scheme) echo http ;; *) echo ;; esac; }\n'
        "PROXY_IP=203.0.113.5 PROXY_PORT=3128 DNS_TARGET=1.1.1.1 OWN_IP=198.51.100.1\n"
        f"{deadline}{probe}"
        f'start_tun2proxy() {{ echo "$1" >>{modes}; /bin/sleep 30 & TPID=$!; }}\n'
        f"{refuses}\n/bin/sleep 30 &\nTPID=$!\n{loop}"
        f"probe_until_ready && date +%s >{tmp_path / 'ready_at'}\n"
        "kill $TPID\n"
    )
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"}
    proc = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=60)
    assert proc.returncode == 0, proc.stderr
    at = tmp_path / "ready_at"
    return (int(at.read_text()) if at.exists() else None), (modes.read_text().split() if modes.exists() else [])


class TestTheWholeWayToReadyFitsTheWorkersWait:
    def test_the_slowest_working_proxy_is_ready_before_45_seconds(self, tmp_path):
        """Each step alone fits; added up they took 46 s, past the worker's 45 s (proxy_tunnel.READY_TIMEOUT)."""
        ready_at, modes = _ready_at_worst_case(tmp_path)
        assert modes == ["virtual"]  # the worst case: names only after the switch
        assert ready_at is not None and ready_at < proxy_tunnel.READY_TIMEOUT
        assert '"ip":"203.0.113.7"' in (tmp_path / "ready").read_text()


def _run_supervision(tmp_path: Path, watch: str, tunnel: str = "sleep 30") -> tuple[subprocess.CompletedProcess, Path]:
    """Run cp-tunnel from its watchdog start to its end, with ``watch`` as cp-watch and ``tunnel`` as its process."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "cp-watch").write_text(f"#!/bin/sh\n{watch}\n")
    (bin_dir / "cp-watch").chmod(0o755)
    start = _CP_TUNNEL.index("# 5: every rule is loaded")
    tail = _CP_TUNNEL[start:].replace("/run/", f"{tmp_path}/")
    ready = tmp_path / "ready"
    ready.write_text("{}")
    script = f'die() {{ echo "cp-tunnel: $*" >&2; exit 1; }}\n{tunnel} &\nTPID=$!\n{tail}'
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "T": str(tmp_path)}
    proc = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=20)
    return proc, ready


class TestTheTunnelEndsWithItsWatchdog:
    """The entrypoint waited on the tunnel process only: a watchdog killed or broken left the tunnel
    ready and carrying traffic with nothing checking its firewall any more."""

    def test_a_watchdog_that_ends_without_a_trip_ends_the_run_not_as_a_trip(self, tmp_path):
        proc, ready = _run_supervision(tmp_path, "exit 0")
        assert proc.returncode == 1, proc.stderr
        assert "the watchdog exited" in proc.stderr
        assert not ready.exists()

    def test_a_trip_still_ends_the_run_with_86(self, tmp_path):
        proc, ready = _run_supervision(tmp_path, ': >"$T/tripped"\nrm -f "$T/ready"\nkill "$1"\nexit 86')
        assert proc.returncode == 86, proc.stderr
        assert not ready.exists()

    def test_a_tunnel_process_that_exits_ends_the_run(self, tmp_path):
        proc, _ = _run_supervision(tmp_path, "sleep 5", tunnel="sleep 1")
        assert proc.returncode == 1
        assert "the tunnel process exited" in proc.stderr


_CP_INNER = (Path(__file__).resolve().parent.parent / "tunnel" / "cp-inner").read_text()


def _dns_target(script: str) -> str:
    found = [line.split("=", 1)[1] for line in script.splitlines() if line.startswith("DNS_TARGET=")]
    assert len(found) == 1, "cp-inner no longer sets DNS_TARGET once"
    return found[0]


def _inner_chain(name: str, script: str = _CP_INNER) -> list[str]:
    rules = script.split("table inet cashpilot {", 1)[1].split("\nEOF", 1)[0]
    body = rules.split(f"chain {name} {{", 1)[1].split("\n    }", 1)[0]
    return [line.strip() for line in body.strip().splitlines()]


class TestTheInnerTunnelsResolver:
    """Docker's resolver is the one way out of an isolated copy's namespace that does not go to its gate.

    An engine before 25.0.5 forwarded a lookup from an internal network through the host when the host's
    resolver was a loopback address (CVE-2024-29018). The worker creates the inner tunnel with its own resolver
    (proxy_tunnel.INNER_DNS), and cp-inner sends port 53 there and drops anything else sent to 127.0.0.11.
    """

    def test_cp_inner_sends_lookups_where_the_worker_points_docker(self):
        assert _dns_target(_CP_INNER) == proxy_tunnel.INNER_DNS == "1.1.1.1"
        # Its control: a change of one side alone is caught.
        assert _dns_target(_CP_INNER.replace("DNS_TARGET=1.1.1.1", "DNS_TARGET=9.9.9.9")) != proxy_tunnel.INNER_DNS

    def test_cp_inner_drops_anything_else_sent_to_dockers_resolver(self):
        # The declaration is part of it: its priority (-150) puts the DNAT before the output drop (0),
        # or the drop would throw away every lookup before it is rewritten.
        assert _inner_chain("dns") == [
            "type nat hook output priority -150; policy accept;",
            "ip daddr 127.0.0.11 udp dport 53 dnat ip to $DNS_TARGET",
            "ip daddr 127.0.0.11 tcp dport 53 dnat ip to $DNS_TARGET",
            # Empty unless the gate is WireGuard (rust/tools-docs/tests/docs/tunnel.rs).
            "$DNS_ALL",
        ]
        assert _inner_chain("out") == ["type filter hook output priority 0; policy accept;", "ip daddr 127.0.0.11 drop"]
        # A raw packet put onto lo skips the output hooks, so input drops it too.
        # No accept before it: one for redirected packets let a raw query through.
        assert _inner_chain("in") == ["type filter hook input priority 0; policy accept;", "ip daddr 127.0.0.11 drop"]


def _run_leave(tmp_path: Path, entrypoint: str, watch: str, tunnel: str = "sleep 30") -> subprocess.CompletedProcess:
    """Run ``leave()`` of ``entrypoint`` as a stop would, with ``watch`` as the running watchdog."""
    start = entrypoint.index("leave() {")
    body = entrypoint[start : entrypoint.index("\n}\n", start) + 3].replace("/run/", f"{tmp_path}/")
    # cp-inner has no tunnel process of its own: nothing would stop that one, and its open pipes would hold the run.
    if "TPID" not in body:
        tunnel = "true"
    script = f"set -eu\nKIND=wireguard\n{body}{tunnel} &\nTPID=$!\n{watch} &\nWPID=$!\nsleep 0.3\nleave\n"
    env = {**os.environ, "T": str(tmp_path)}
    return subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=20)


# A watchdog in the middle of its trip when the stop comes: it records the trip as it ends.
_WATCH_FINISHING_A_TRIP = 'sh -c \'trap ": >\\"$T/tripped\\"; exit 86" TERM; while :; do sleep 0.1; done\''


@pytest.mark.parametrize("entrypoint", [_CP_TUNNEL, _CP_INNER], ids=["cp-tunnel", "cp-inner"])
class TestAStopDuringATripKeepsTheTripsExitCode:
    """leave() exited 0 on a stop: a trip recorded just before the stop read as a plain stop, so the
    worker's tripped() check after its own stop missed it and the other copies were started again."""

    def test_a_trip_recorded_before_the_stop_ends_with_86(self, tmp_path, entrypoint):
        (tmp_path / "tripped").write_text("")
        proc = _run_leave(tmp_path, entrypoint, "sleep 30")
        assert proc.returncode == 86, proc.stderr

    def test_a_trip_the_watchdog_records_as_it_stops_ends_with_86(self, tmp_path, entrypoint):
        proc = _run_leave(tmp_path, entrypoint, _WATCH_FINISHING_A_TRIP)
        assert proc.returncode == 86, proc.stderr

    def test_a_trip_that_already_stopped_the_tunnel_process_ends_with_86(self, tmp_path, entrypoint):
        """The trip kills the tunnel process first; under set -e the failed kill in leave() ended the run."""
        (tmp_path / "tripped").write_text("")
        proc = _run_leave(tmp_path, entrypoint, "sleep 30", tunnel="true")
        assert proc.returncode == 86, proc.stderr

    def test_a_stop_with_no_trip_ends_with_0(self, tmp_path, entrypoint):
        proc = _run_leave(tmp_path, entrypoint, "sleep 30")
        assert proc.returncode == 0, proc.stderr
        assert not (tmp_path / "tripped").exists()


def _inner_probe_deadlines(tmp_path: Path, entrypoint: str) -> list[tuple[int, int]]:
    """Run cp-inner's probe loop on a stub clock where every probe fails after 10 s: (start, CP_DEADLINE) of each."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    clock, log = tmp_path / "clock", tmp_path / "probes"
    clock.write_text("1000")
    stubs = {
        "date": f"cat {clock}",
        "sleep": f"echo $(($(cat {clock}) + $1)) >{clock}",
        "cp-probe": f'echo "$(cat {clock}) $CP_DEADLINE" >>{log}\necho $(($(cat {clock}) + 10)) >{clock}\nexit 1',
    }
    for name, body in stubs.items():
        (bin_dir / name).write_text(f"#!/bin/sh\n{body}\n")
        (bin_dir / name).chmod(0o755)
    start = entrypoint.index("\n", entrypoint.index('ip route replace default via "$GATE_IP"')) + 1
    loop = entrypoint[start : entrypoint.index("\ndone\n", start) + 6].replace("/run/", f"{tmp_path}/")
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"}
    subprocess.run(["sh", "-c", f"OWN_IP=198.51.100.9\n{loop}"], env=env, capture_output=True, text=True, timeout=30)
    return [(int(a) - 1000, int(b) - 1000) for a, b in (line.split() for line in log.read_text().splitlines())]


class TestTheInnersProbesFitTheWorkersWait:
    """cp-inner gave every probe the 120 s deadline of all its attempts, so a probe started near the worker's 45 s
    wait ran its full caps and an exit it found was written after the worker had removed the tunnel."""

    def test_a_probe_started_inside_the_wait_ends_by_40_seconds_and_later_ones_get_their_full_time(self, tmp_path):
        probes = _inner_probe_deadlines(tmp_path, _CP_INNER)
        early = [d for t, d in probes if t <= 45]
        assert probes[0][0] == 0 and early and early == [40] * len(early), "an empty early group proves nothing"
        assert {d for t, d in probes if t > 45} == {120}
        assert probes[-1][0] < 120


_CP_WATCH = (Path(__file__).resolve().parent.parent / "tunnel" / "cp-watch").read_text()


def _run_egress_watch(tmp_path: Path, mv_fails_once: bool) -> subprocess.CompletedProcess:
    """cp-watch in egress mode, a probe every tick, a probe that answers from the box's own IP.

    ``mv_fails_once``: the first probe job cannot publish its result. sleep is a
    stub that ends the loop after 200 ticks, so a watchdog that stopped probing
    ends with 0 instead of tripping. Without it, sleep waits up to 10 s for a
    started probe's result, so the next pass reads it however slow the runner."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (tmp_path / "cashpilot-secret").mkdir()
    (tmp_path / "cashpilot-secret" / "own_ip").write_text("198.51.100.9")
    wait_result = (
        ""
        if mv_fails_once
        else f'i=0\nwhile [ "$n" -gt 0 ] && [ ! -e {tmp_path}/cp-watch-probe.rc ] && [ "$i" -lt 1000 ]; do'
        " /bin/sleep 0.01; i=$((i + 1)); done\n"
    )
    stubs = {
        "sleep": f"n=$(cat {tmp_path}/ticks 2>/dev/null || echo 0); echo $((n + 1)) >{tmp_path}/ticks\n"
        f'{wait_result}[ "$n" -lt 200 ]',
        "cp-probe": 'echo \'{"ip":"198.51.100.9"}\'',
        "mv": (
            f"if [ ! -e {tmp_path}/mv-failed ]; then : >{tmp_path}/mv-failed; exit 1; fi\n"
            'PATH=/usr/bin:/bin exec mv "$@"'
        )
        if mv_fails_once
        else 'PATH=/usr/bin:/bin exec mv "$@"',
    }
    for name, body in stubs.items():
        (bin_dir / name).write_text(f"#!/bin/sh\n{body}\n")
        (bin_dir / name).chmod(0o755)
    script = _CP_WATCH.replace("/run/", f"{tmp_path}/")
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CP_WATCH_PROBE_EVERY": "1"}
    return subprocess.run(
        ["sh", "-c", script, "cp-watch", "0", "egress"], env=env, capture_output=True, text=True, timeout=60
    )


class TestAProbeThatEndsWithoutItsResultDoesNotEndTheChecks:
    """A probe job that could not write its result left the watchdog waiting for it for good: in egress mode
    it then checked nothing more, and a leak from the box's own address never tripped it."""

    def test_the_next_probe_runs_and_trips(self, tmp_path):
        proc = _run_egress_watch(tmp_path, mv_fails_once=True)
        assert proc.returncode == 86, proc.stderr
        assert (tmp_path / "tripped").exists()

    def test_control_a_probe_that_publishes_trips_at_once(self, tmp_path):
        proc = _run_egress_watch(tmp_path, mv_fails_once=False)
        assert proc.returncode == 86, proc.stderr
        # The probe starts after the first sleep and its result is read after the second.
        assert int((tmp_path / "ticks").read_text()) == 2


class TestAHungProbeIsStoppedBeforeTheNextOne:
    """At 2 minutes with no result cp-watch killed the probe job's shell only: the hung cp-probe in it ran on,
    and each later interval started one more beside it."""

    def test_only_the_newest_probe_is_left_running(self, tmp_path):
        bin_dir = tmp_path / "bin"
        bin_dir.mkdir()
        (tmp_path / "cashpilot-secret").mkdir()
        (tmp_path / "cashpilot-secret" / "own_ip").write_text("198.51.100.9")
        pids = tmp_path / "probe-pids"
        stubs = {
            "sleep": f'n=$(cat {tmp_path}/ticks 2>/dev/null || echo 0); echo $((n + 1)) >{tmp_path}/ticks; [ "$n" -lt 80 ]',
            # A probe that never ends: its pid is the hung process.
            "cp-probe": f"echo $$ >>{pids}\nexec /bin/sleep 120",
        }
        for name, body in stubs.items():
            (bin_dir / name).write_text(f"#!/bin/sh\n{body}\n")
            (bin_dir / name).chmod(0o755)
        script = _CP_WATCH.replace("/run/", f"{tmp_path}/")
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CP_WATCH_PROBE_EVERY": "1"}
        started: list[int] = []
        try:
            # Output to a file, not a pipe: the newest probe's job, still running, would hold a pipe open.
            with (tmp_path / "err").open("w") as err:
                proc = subprocess.run(
                    ["sh", "-c", script, "cp-watch", "0", "egress"],
                    env=env,
                    stdin=subprocess.DEVNULL,
                    stdout=err,
                    stderr=err,
                    timeout=60,
                )
            assert proc.returncode == 0, (tmp_path / "err").read_text()
            time.sleep(0.5)
            started = [int(p) for p in pids.read_text().split()]
            # Each probe hangs 24 ticks before it is stopped: 4 in 80 ticks, unless a slow runner killed a job
            # before its probe ran. Either way at most the newest still runs.
            assert len(started) >= 2, started
            alive = [p for p in started if _alive(p)]
            assert alive in ([], started[-1:]), (started, alive)
        finally:
            for p in [int(p) for p in pids.read_text().split()] if pids.exists() else started:
                with contextlib.suppress(ProcessLookupError):
                    os.kill(p, signal.SIGKILL)


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    # A killed child of a shell that has ended is reaped by init; until then it is a zombie, which is dead.
    out = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return bool(out) and not out.startswith("Z")


def _stub_clock_bin(tmp_path: Path, curl_cases: str) -> tuple[Path, Path]:
    """Stub date, sleep and curl on a clock that a wait moves on; ``curl_cases`` is a case body on the URL ($*)."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    clock = tmp_path / "clock"
    clock.write_text("0")
    nap = f"nap() {{ echo $(($(cat {clock}) + $1)) >{clock}; }}\n"
    stubs = {
        "date": f"cat {clock}",
        "sleep": f'{nap}nap "$1"',
        "curl": nap + 'm=\nprev=\nfor a in "$@"; do case "$prev" in -m | --max-time) m=$a ;; esac; prev=$a; done\n'
        f'now=$(cat {clock})\ncase "$*" in\n{curl_cases}esac\n'
        # Anything else stalls for all the time it is given.
        'nap "$m"\nexit 28',
    }
    for name, stub in stubs.items():
        (bin_dir / name).write_text(f"#!/bin/sh\n{stub}\n")
        (bin_dir / name).chmod(0o755)
    (bin_dir / "cp-probe").write_text(_CP_PROBE.read_text())
    (bin_dir / "cp-probe").chmod(0o755)
    return bin_dir, clock


class TestTheProbeNeverRunsPastTheWorkersWait:
    """The worker reads /run/ready for 45 s, 5 s past cp-tunnel's 40 s deadline.
    A step started in those 5 s used to get its full cap again, and the country
    lookup its 8 s, so an exit IP found there was written after the worker had
    given up on a proxy that works."""

    @pytest.mark.parametrize("start", range(30, 43))
    def test_an_answer_found_before_the_wait_ends_is_printed_before_it(self, tmp_path, start):
        """api.ipify.org stalls, ifconfig.me answers in 1 s, the country stalls."""
        import subprocess

        bin_dir, clock = _stub_clock_bin(
            tmp_path, '*https://ifconfig.me/ip*) if [ "$m" -ge 1 ]; then nap 1; echo 203.0.113.7; exit 0; fi ;;\n'
        )
        clock.write_text(str(start))
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CP_DEADLINE": "40"}
        proc = subprocess.run(["sh", str(bin_dir / "cp-probe")], env=env, capture_output=True, text=True, timeout=30)
        assert proc.returncode == 0, proc.stderr
        assert '"ip":"203.0.113.7"' in proc.stdout
        assert int(clock.read_text()) < proxy_tunnel.READY_TIMEOUT

    @pytest.mark.parametrize(
        "answer",
        [
            "e",
            "deadbeef",
            "1.2.3",
            "1.2.3.4.5",
            "256.1.1.1",
            "1..2.3",
            "1234.1.1.1",
            ":::",
            "1:::2",
            "1::2::3",
            ":1::2",
            "1::2:",
            "1:2:3",
            "12345::1",
            "1:2:3:4:5:6:7:8:9",
            "1:2:3:4:5:6:7:8::",
            "::1:2:3:4:5:6:7:8",
            "1:2:3:4::5:6:7:8",
            "203.0.113.007",
            "01.2.3.4",
            "::ffff:1.2.3",
            "::ffff:1.2.3.04",
            "::ffff:1.2.3.4.5",
            "1:2:3:4:5:6:7:1.2.3.4",
            "1.2.3.4::",
        ],
    )
    def test_an_answer_that_is_no_address_gives_the_next_endpoint_its_turn(self, tmp_path, answer):
        """An error page cut down to its hex letters is no exit: the probe never prints it as one."""
        import subprocess

        bin_dir, clock = _stub_clock_bin(
            tmp_path,
            f"*https://api.ipify.org*) echo {answer}; exit 0 ;;\n"
            "*https://ifconfig.me/ip*) echo 203.0.113.7; exit 0 ;;\n",
        )
        clock.write_text("46")
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CP_DEADLINE": "40"}
        proc = subprocess.run(["sh", str(bin_dir / "cp-probe")], env=env, capture_output=True, text=True, timeout=30)
        assert proc.returncode == 0, proc.stderr
        assert '"ip":"203.0.113.7"' in proc.stdout

    @pytest.mark.parametrize(
        "body",
        [
            "198.51.100.7\\n8\\n",
            "<p>198.51.100.7</p>",
            "ip=198.51.100.7",
            "198.51.100.7 198.51.100.8",
            "198.51.100.7 8",
            "198.51.100.7\\t8",
            "2001:db8::7 8",
            "198.51.100.7" + " " * 60 + "x\\n",
            "198.51.100.7" + "\\n" * 54 + "8",
        ],
    )
    def test_an_answer_with_more_than_an_address_gives_the_next_endpoint_its_turn(self, tmp_path, body):
        """The probe kept only address characters: a second line "8", or a blank and an "8", made 198.51.100.7
        into 198.51.100.78; and it cut the answer at 64 bytes, so an address padded past them, with blanks or line
        breaks, hid what followed."""
        import subprocess

        bin_dir, clock = _stub_clock_bin(
            tmp_path,
            f"*https://api.ipify.org*) printf '{body}'; exit 0 ;;\n"
            "*https://ifconfig.me/ip*) echo 203.0.113.7; exit 0 ;;\n",
        )
        clock.write_text("46")
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CP_DEADLINE": "40"}
        proc = subprocess.run(["sh", str(bin_dir / "cp-probe")], env=env, capture_output=True, text=True, timeout=30)
        assert proc.returncode == 0, proc.stderr
        assert '"ip":"203.0.113.7"' in proc.stdout

    @pytest.mark.parametrize("rc", [18, 28])
    def test_a_transfer_that_failed_part_way_gives_the_next_endpoint_its_turn(self, tmp_path, rc):
        """curl wrote 203.0.113.7 of 203.0.113.75 and failed (18: cut short, 28: out of time); head and the "x"
        hid its status, so the part was taken as the exit."""
        import subprocess

        bin_dir, clock = _stub_clock_bin(
            tmp_path,
            f"*https://api.ipify.org*) printf '203.0.113.7'; exit {rc} ;;\n"
            "*https://ifconfig.me/ip*) echo 198.51.100.9; exit 0 ;;\n",
        )
        clock.write_text("46")
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CP_DEADLINE": "40"}
        proc = subprocess.run(["sh", str(bin_dir / "cp-probe")], env=env, capture_output=True, text=True, timeout=30)
        assert proc.returncode == 0, proc.stderr
        assert '"ip":"198.51.100.9"' in proc.stdout

    @pytest.mark.parametrize("body", ["198.51.100.7\\r\\n", " \\t198.51.100.7 \\n\\n", "\\n198.51.100.7"])
    def test_an_address_with_blanks_or_line_breaks_around_it_is_the_answer(self, tmp_path, body):
        import subprocess

        bin_dir, clock = _stub_clock_bin(tmp_path, f"*https://api.ipify.org*) printf '{body}'; exit 0 ;;\n")
        clock.write_text("46")
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CP_DEADLINE": "40"}
        proc = subprocess.run(["sh", str(bin_dir / "cp-probe")], env=env, capture_output=True, text=True, timeout=30)
        assert '"ip":"198.51.100.7"' in proc.stdout

    @pytest.mark.parametrize(
        "answer",
        [
            "203.0.113.7",
            "0.0.0.0",
            "2001:db8::7",
            "::1",
            "fe80::",
            "2001:db8:0:0:0:0:0:7",
            "::",
            "1:2:3:4:5:6:7::",
            "::2:3:4:5:6:7:8",
            "1:2:3::5:6:7:8",
            "100.0.0.1",
            "::ffff:203.0.113.7",
            "::1.2.3.4",
            "1:2:3:4:5:6:1.2.3.4",
        ],
    )
    def test_an_address_is_the_answer(self, tmp_path, answer):
        import subprocess

        bin_dir, clock = _stub_clock_bin(tmp_path, f"*https://api.ipify.org*) echo {answer}; exit 0 ;;\n")
        clock.write_text("46")
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CP_DEADLINE": "40"}
        proc = subprocess.run(["sh", str(bin_dir / "cp-probe")], env=env, capture_output=True, text=True, timeout=30)
        assert f'"ip":"{answer}"' in proc.stdout

    def test_control_after_the_wait_the_country_gets_its_full_time(self, tmp_path):
        """Nobody waits any more: the country lookup gets its 8 s and labels the answer."""
        import subprocess

        bin_dir, clock = _stub_clock_bin(
            tmp_path,
            "*https://api.ipify.org*) echo 203.0.113.7; exit 0 ;;\n"
            '*ipinfo.io*) if [ "$m" -ge 8 ]; then echo ES; exit 0; fi ;;\n',
        )
        clock.write_text("46")
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CP_DEADLINE": "40"}
        proc = subprocess.run(["sh", str(bin_dir / "cp-probe")], env=env, capture_output=True, text=True, timeout=30)
        assert proc.stdout.strip() == '{"ip":"203.0.113.7","country":"ES"}'

    def test_a_second_attempt_after_the_deadline_is_ready_inside_the_wait(self, tmp_path):
        """Attempt 1 fails on all three endpoints (8 + 8 + 4 s) and ends at the deadline;
        attempt 2 starts at 41, api.ipify.org answers in 1 s and the country stalls."""
        import subprocess

        start = _CP_TUNNEL.index("DEADLINE=")
        deadline = _CP_TUNNEL[start : _CP_TUNNEL.index("\n}\n", start) + 3]
        start = _CP_TUNNEL.index("probe_until_ready() {")
        ready = tmp_path / "ready"
        probe = _CP_TUNNEL[start : _CP_TUNNEL.index("\n}\n", start) + 3].replace("/run/ready", str(ready))
        bin_dir, clock = _stub_clock_bin(
            tmp_path, '*https://api.ipify.org*) if [ "$now" -ge 41 ]; then nap 1; echo 203.0.113.7; exit 0; fi ;;\n'
        )
        script = f"OWN_IP=198.51.100.1\n{deadline}echo 20 >{clock}\n{probe}probe_until_ready\n"
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"}
        proc = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=30)
        assert proc.returncode == 0, proc.stderr
        assert '"ip":"203.0.113.7"' in ready.read_text()
        assert int(clock.read_text()) < proxy_tunnel.READY_TIMEOUT

    def test_both_scripts_count_until_the_workers_wait_ends(self):
        """cp-tunnel's deadline plus the grace both caps keep after it is the worker's 45 s."""
        margin = re.search(r"^DEADLINE=\$\(\(\$\(date \+%s\) \+ (\d+)\)\)$", _CP_TUNNEL, re.M)
        assert margin
        for text in (_CP_TUNNEL, _CP_PROBE.read_text()):
            grace = re.findall(r'\[ "\$left" -lt -(\d+) \]', text)
            assert grace and {int(g) for g in grace} == {int(proxy_tunnel.READY_TIMEOUT) - int(margin.group(1))}


class TestTheTunnelWaitsForDnsInsideTheReadyBudget:
    def test_another_probe_endpoint_that_resolves_ends_the_wait(self, tmp_path):
        """A resolver that fails api.ipify.org only: cp-probe reaches ifconfig.me, so the wait stops there."""
        assert _dns_rounds(tmp_path, "ifconfig.me icanhazip.com", step=1) == ["api.ipify.org", "ifconfig.me"]

    def test_no_round_starts_after_15_seconds(self, tmp_path):
        """No name resolves and each round takes about 4 s: the probe still starts inside the worker's 45 s."""
        assert _dns_rounds(tmp_path, "", step=4) == ["api.ipify.org", "ifconfig.me", "icanhazip.com"]

    def test_control_a_resolver_that_answers_ends_the_wait_at_once(self, tmp_path):
        assert _dns_rounds(tmp_path, "api.ipify.org ifconfig.me icanhazip.com", step=1) == ["api.ipify.org"]


def _removal_method(node):
    """Recognize a removal method even when the code saves it before calling it."""
    methods = {"remove", "remove_container"}
    if isinstance(node, ast.Attribute) and node.attr in methods:
        return node.attr, ast.unparse(node.value)
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "getattr"
        and len(node.args) >= 2
        and isinstance(node.args[1], ast.Constant)
        and node.args[1].value in methods
    ):
        return node.args[1].value, ast.unparse(node.args[0])
    return None


_FUNCTION_SCOPES = (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)


def _own_nodes(function):
    """The nodes of ``function`` outside the functions nested in it: each node once, in its innermost function."""
    stack = list(ast.iter_child_nodes(function))
    while stack:
        node = stack.pop()
        yield node
        if not isinstance(node, _FUNCTION_SCOPES):
            stack.extend(ast.iter_child_nodes(node))


def _function_scopes(functions, prefix=""):
    for function in functions:
        name = prefix + (
            f"<lambda at {function.lineno}:{function.col_offset}>"
            if isinstance(function, ast.Lambda)
            else function.name
        )
        yield name, function
        nested = (node for node in _own_nodes(function) if isinstance(node, _FUNCTION_SCOPES))
        yield from _function_scopes(nested, name + ".")


def _direct_removal_sites(functions, calls, helper_args):
    """How many times each function removes a container directly, by (function, method, target)."""
    sites = Counter()
    for name, function in functions:
        for node in _own_nodes(function):
            if method := _removal_method(node):
                sites[(name, *method)] += 1
            if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load) and node.id in helper_args:
                call = calls.get(node)
                index = helper_args[node.id]
                target = "reference"
                if call is not None:
                    target = ast.unparse(call.args[index] if index < len(call.args) else call)
                sites[(name, node.id, target)] += 1
    return sites


def _global_references(scope):
    names = {symbol.get_name() for symbol in scope.get_symbols() if symbol.is_global() and symbol.is_referenced()}
    for child in scope.get_children():
        names.update(_global_references(child))
    return names


def _checks_successor_first(statement: ast.stmt) -> bool:
    """A ``try`` whose first statement, unconditional, is ``remaining = _successor_ready(...)``,
    and whose every handler raises, so a failed check never goes on to the removal."""
    if not isinstance(statement, ast.Try) or not statement.body or statement.orelse or statement.finalbody:
        return False
    first = statement.body[0]
    return (
        isinstance(first, ast.Assign)
        and [ast.unparse(target) for target in first.targets] == ["remaining"]
        and isinstance(first.value, ast.Call)
        and isinstance(first.value.func, ast.Name)
        and first.value.func.id == "_successor_ready"
        and bool(statement.handlers)
        and all(handler.body and isinstance(handler.body[-1], ast.Raise) for handler in statement.handlers)
    )


_READY = "remaining = _successor_ready(client, original, replacement, replacing_tunnel, move)"


@pytest.mark.parametrize(
    ("body", "handler", "expected"),
    [
        (_READY, "logger.warning('x')\nraise ProxyTunnelError('x') from exc", True),
        ("remaining = False\nif move:\n    " + _READY, "raise", False),
        ("if move:\n    " + _READY, "raise", False),
        (_READY, "remaining = False", False),
        (_READY, "logger.warning('x')", False),
    ],
)
def test_the_readiness_audit_requires_the_unconditional_check(body, handler, expected):
    def indented(text):
        return "".join(f"    {line}\n" for line in text.split("\n"))

    source = f"try:\n{indented(body)}except OSError as exc:\n{indented(handler)}"
    assert _checks_successor_first(ast.parse(source).body[0]) is expected


@pytest.mark.parametrize(
    ("source", "expected"),
    [
        # Two identical removals in one function are two sites.
        ("def f(c):\n    _remove_quietly(c)\n    _remove_quietly(c)\n", {("f", "_remove_quietly", "c"): 2}),
        # A nested callback's removal is its own, counted once, not its parent's too.
        ("def f(c):\n    def g():\n        _remove_quietly(c)\n    return g\n", {("f.g", "_remove_quietly", "c"): 1}),
        ("def f(c):\n    return lambda: _remove_quietly(c)\n", {("f.<lambda at 2:11>", "_remove_quietly", "c"): 1}),
    ],
)
def test_the_readiness_audit_counts_each_direct_removal_site_once(source, expected):
    tree = ast.parse(source)
    calls = {node.func: node for node in ast.walk(tree) if isinstance(node, ast.Call)}
    assert _direct_removal_sites(_function_scopes(tree.body), calls, {"_remove_quietly": 0}) == Counter(expected)


@pytest.mark.parametrize("callback", ["def nested():\n    {}", "lambda: {}"])
def test_a_nested_removal_guard_does_not_count_for_its_parent(tmp_path, monkeypatch, callback):
    tree = ast.parse(Path(proxy_tunnel.__file__).read_text())
    function = next(node for node in tree.body if getattr(node, "name", None) == "_finish_copy_move")

    class DeferGuard(ast.NodeTransformer):
        def visit_Expr(self, node):
            if isinstance(node.value, ast.Call) and ast.unparse(node.value.func) == "_remove_original":
                return ast.parse(callback.format(ast.unparse(node.value))).body[0]
            return self.generic_visit(node)

    DeferGuard().visit(function)
    mutated = tmp_path / "proxy_tunnel.py"
    mutated.write_text(ast.unparse(tree))
    monkeypatch.setattr(proxy_tunnel, "__file__", str(mutated))
    with pytest.raises(AssertionError, match="_finish_copy_move"):
        test_replacement_removals_use_the_readiness_guard()


def test_replacement_removals_use_the_readiness_guard():
    path = Path(proxy_tunnel.__file__)
    source = path.read_text()
    tree = ast.parse(source)
    function_types = (ast.FunctionDef, ast.AsyncFunctionDef)
    module_functions = {node.name: node for node in tree.body if isinstance(node, function_types)}
    functions = list(_function_scopes(module_functions.values()))
    calls = {node.func: node for node in ast.walk(tree) if isinstance(node, ast.Call)}
    helper_args = {"_remove_quietly": 0, "_drop_if_empty": 1, "_remove_anonymous_volumes": 1}
    guarded = {
        name
        for name, function in functions
        for node in _own_nodes(function)
        if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load) and node.id == "_remove_original"
        if node in calls
    }
    # Counted, each site once in its innermost function: a second identical
    # removal in one function needs review as much as the first.
    bypasses = _direct_removal_sites(functions, calls, helper_args)

    # Follow removal dependencies through module functions. Resolve global names
    # so a local variable such as `status` is not treated as a function reference.
    references = {
        scope.get_name(): _global_references(scope)
        for scope in symtable.symtable(source, str(path), "exec").get_children()
        if scope.get_name() in module_functions
    }
    removers = set(helper_args) | {name for name, _, _ in bypasses if name in module_functions}
    removers.discard("_remove_original")
    while (
        additional := {name for name, refs in references.items() if refs & removers} - removers - {"_remove_original"}
    ):
        removers.update(additional)

    # _remove_original checks its replacement first (_successor_ready), and that
    # check removes nothing before its last readiness test.
    check = module_functions["_successor_ready"]
    guard_index = next(
        index
        for index, statement in enumerate(check.body)
        if isinstance(statement, ast.If)
        and ast.unparse(statement.test) == "not _same_run(tunnel, run) or not _gate_serves(client, tunnel)"
        and len(statement.body) == 1
        and isinstance(statement.body[0], ast.Raise)
    )
    removal = module_functions["_remove_original"]
    check_index = next(index for index, statement in enumerate(removal.body) if _checks_successor_first(statement))
    for statement in [*check.body[: guard_index + 1], *removal.body[: check_index + 1]]:
        for node in ast.walk(statement):
            method = _removal_method(node)
            reference = node.id if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load) else None
            assert not method and reference not in removers, (
                f"{ast.unparse(node)} on line {node.lineno} can remove the original before checking its replacement"
            )

    indirect = {}
    for name, function in module_functions.items():
        targets = (removers - helper_args.keys()) & references[name]
        edges = [
            node.id if node in calls else f"{node.id} (reference)"
            for node in ast.walk(function)
            if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load) and node.id in targets
        ]
        if edges:
            indirect[name] = sorted(edges)

    required_guards = {
        "_finish_copy_move",
        "_ensure_tunnel",
        "_keep_aside",
        "_reclaim_retired",
        "_finish_staged",
        "_undo_staged",
        "_deploy",
        "_commit",
        "_settle_replaced",
        "_start",
        "_drop_empty_shared",
        "_migrate_into",
        "_retire_stopped_legacy",
        "_replace_restarting",
        "_deploy.retire_replaced",
    }
    assert not (missing_guards := required_guards - guarded), f"Missing replacement removal guard: {missing_guards}"
    # Each bypass discards a failed candidate, an unused resource, or a
    # container the owner explicitly removed. Add replacement paths above.
    assert bypasses == Counter(
        {
            ("_remove_quietly", "remove", "container"): 1,
            ("_remove_original", "_remove_quietly", "original"): 1,
            ("_remove_original", "remove", "original"): 1,
            ("_drop_gate", "remove", "gate"): 1,
            ("_drop_gate", "remove", "net"): 1,
            ("_gate_up", "remove", "old"): 1,
            ("_retire_failed_gate", "remove", "gate"): 1,
            ("_sweep_gates", "remove", "net"): 1,
            ("start_sidecar", "_remove_quietly", "container"): 1,
            ("_clone_into", "remove_container", "client.api"): 1,
            ("_undo_clone", "_remove_quietly", "clone"): 1,
            ("_undo_after_a_trip", "_remove_quietly", "clone"): 1,
            ("_ensure_tunnel", "_remove_quietly", "leftover"): 1,
            ("_ensure_tunnel", "_remove_quietly", "new"): 1,
            ("_restore_retired", "_drop_if_empty", "tunnel"): 1,
            ("_prove", "_remove_quietly", "sidecar"): 1,
            ("_drop_if_empty", "_remove_quietly", "tunnel"): 1,
            ("_deploy", "_drop_if_empty", "tunnel"): 2,
            ("_deploy", "_remove_quietly", "left"): 1,
            ("_deploy", "_remove_anonymous_volumes", "previous"): 1,
            ("_settle_replaced", "_remove_quietly", "current"): 1,
            ("_settle_replaced", "_remove_anonymous_volumes", "aside"): 1,
            # A committed redeploy's old earner, its copy held by its owner (_committed_aside).
            ("_settle_before_deploy", "_remove_quietly", "aside"): 1,
            ("_settle_before_deploy", "_remove_anonymous_volumes", "aside"): 1,
            # A committed copy whose destination needs a new tunnel or whose hold keeps it stopped.
            ("_retire_committed_move_original", "remove", "original"): 1,
            ("_remove_anonymous_volumes", "remove", "client.volumes.get(name)"): 1,
            ("_remove", "_remove_quietly", "container"): 1,
            ("_remove", "_remove_quietly", "candidate"): 1,
            ("_remove", "_drop_if_empty", "candidate"): 1,
            ("remove_all", "_remove_quietly", "container"): 1,
            ("remove_all", "_drop_if_empty", "tunnel"): 1,
            ("sweep_test_tunnels", "_remove_quietly", "container"): 2,
            ("_settle_move", "_remove_quietly", "rejected"): 1,
            ("_drop_empty_shared", "_drop_if_empty", "current"): 1,
            # An empty backup whose final tunnel went with its service.
            ("_drop_empty_shared", "_remove_quietly", "current"): 1,
            ("_start_when_ready", "_remove_quietly", "earner"): 1,
            ("_status", "_remove_quietly", "container"): 1,
            ("test", "_remove_quietly", "sidecar"): 1,
        }
    )
    # Each call can reach an audited removal. Keep repeated calls visible so
    # a new call to an already used helper also needs review.
    assert indirect == {
        "_deploy": [
            "_ensure_tunnel",
            "_put_old_back",
            "_restore_retired",
            "_restore_retired",
            "_settle_before_deploy",
            "_settle_move",
        ],
        "_clone_into": [
            "_undo_after_a_trip",
            "_undo_after_a_trip",
            "_undo_clone",
            "_undo_clone",
            "_undo_clone",  # the hold check discards the clone before it starts
            "_undo_clone",
        ],
        "_ensure_tunnel": ["_finish_staged", "_in_place", "_move_checked", "_move_checked", "start_sidecar"],
        "_finish_staged": ["_gate_up", "_move_checked", "_undo_staged", "_undo_staged"],
        "_finish_stale_staged": ["_finish_staged"],
        "_gate_up": ["_retire_failed_gate"],
        "_in_place": ["_gate_up", "_gate_up", "_prove"],
        "_migrate_into": ["_ensure_tunnel", "_move_checked", "_replace_restarting"],
        "_migrate_proxy": ["_migrate_into"],
        "_move_checked": ["_move_members"],
        "_move_copy_checked": ["_clone_into"],
        "_move_members": ["_clone_into"],
        "_prove": ["start_sidecar"],
        "_put_old_back": ["_settle_replaced", "_start_when_ready"],
        "_recover": ["_start_when_ready"],
        "_remove_quietly": ["_drop_gate"],
        "_replace_restarting": ["_ensure_tunnel", "_gate_up", "_move_checked"],
        "_replace_restarting_tunnels": ["_migrate_proxy", "_replace_restarting", "_retry_failed_gates"],
        "_replace_soon": ["_replace_restarting_tunnels"],
        "_retire_committed_move_original": ["_settle_move"],
        "_retry_failed_gate": ["_retire_failed_gate"],
        "_retry_failed_gates": ["_retry_failed_gate"],
        "_settle_before_deploy": ["_settle_replaced"],
        "_settle_move": ["_retire_committed_move_original", "_retire_committed_move_original"],
        "_settle_replaced_unless_busy": ["_settle_replaced"],
        "_start": [
            "_ensure_tunnel",
            "_gate_up",
            "_gate_up",
            "_in_place",
            "_in_place",
            "_move_copy_checked",
            "_move_copy_checked",
            "_replace_restarting",
            "_retire_committed_move_original",
            "_retire_committed_move_original",
            "_settle_before_deploy",
            "_start",
            "_start_legacy",
        ],
        "_start_down_tunnel": ["_gate_up"],
        "_start_legacy": ["_migrate_proxy"],
        "_status": [
            "_drop_empty_shared",
            "_finish_stale_staged",
            "_recover",
            "_settle_replaced_unless_busy",
            "_start_down_tunnel",
            "_sweep_gates",
            "recover_moves",
        ],
        "_sweep_gates": ["_drop_gate"],
        "_undo_after_a_trip": ["_undo_clone"],
        "_undo_staged": ["_move_checked"],
        "deploy": ["_deploy"],
        "migrate_legacy": ["_migrate_proxy"],
        "recover_moves": ["_settle_move", "_start_down_tunnel"],
        "remove": ["_remove"],
        "start": ["_start"],
        "start_sidecar": ["_drop_gate", "_gate_up"],
        "status": ["status_with_inventory"],
        "status_with_inventory": ["_replace_soon", "_status"],
        "test": ["start_sidecar"],
    }
