"""The WireGuard proxy kind on the worker side (app/worker_api.py, app/proxy_tunnel.py)
and the UI's check that the worker knows it (app/main.py).

Every key is invented: base64 of a repeated byte.
"""

from __future__ import annotations

import base64
from unittest.mock import AsyncMock, patch

import pytest
from fastapi import HTTPException

from app import proxy_tunnel, worker_api


def _key(n: int) -> str:
    return base64.b64encode(bytes([n]) * 32).decode()


PRIV, PUB, PSK = _key(21), _key(22), _key(23)


def _conf(endpoint: str = "vpn.example.net:51820", extra: str = "") -> str:
    return (
        f"[Interface]\nPrivateKey = {PRIV}\nAddress = 10.64.12.7/32\nDNS = 10.64.0.1\n{extra}\n"
        f"[Peer]\nPublicKey = {PUB}\nPresharedKey = {PSK}\nAllowedIPs = 0.0.0.0/0, ::/0\nEndpoint = {endpoint}\n"
    )


class TestTheTunnelFiles:
    def test_the_files_cp_tunnel_reads(self):
        with patch.object(proxy_tunnel, "resolve_proxy_ip", return_value="203.0.113.9") as resolve:
            files = proxy_tunnel._secret_files({"kind": "wireguard", "wg_config": _conf()}, "198.51.100.4", "x")
        resolve.assert_called_once_with("vpn.example.net")
        assert files["kind"] == "wireguard" and files["own_ip"] == "198.51.100.4"
        assert (files["proxy_host"], files["proxy_ip"], files["proxy_port"]) == (
            "vpn.example.net",
            "203.0.113.9",
            "51820",
        )
        assert (files["wg_peer_pub"], files["wg_address"], files["wg_mtu"], files["wg_dns"]) == (
            PUB,
            "10.64.12.7/32",
            "1420",
            "10.64.0.1",
        )
        # wg setconf takes keys only: no Address, no DNS, and the Endpoint
        # cp-tunnel sets itself from proxy_ip, so a moved server is followed.
        conf = files["wg_conf"]
        assert PRIV in conf and PSK in conf
        for gone in ("Address", "DNS", "Endpoint", "vpn.example.net"):
            assert gone not in conf
        assert set(files) <= set(proxy_tunnel.SECRET_KEYS) | {"kind", "own_ip"}

    def test_the_keys_go_in_files_never_in_what_docker_records(self):
        """vpn_leak_test.sh checks the running tunnel; this checks the worker's
        own create call, which the lab does not run."""
        from unittest.mock import MagicMock

        client, container = MagicMock(), MagicMock()
        client.containers.create.return_value = container
        container.put_archive.return_value = True
        with (
            patch.object(proxy_tunnel, "resolve_proxy_ip", return_value="203.0.113.9"),
            patch.object(proxy_tunnel.orchestrator, "container_network", return_value="bridge"),
            patch.object(proxy_tunnel, "tunnel_image", return_value="cashpilot-tunnel:test"),
            patch.object(proxy_tunnel, "_gate_up"),
            patch.object(proxy_tunnel, "_ready_with_gate", return_value={"ip": "203.0.113.9"}),
            patch.object(proxy_tunnel, "_secret_tar", side_effect=lambda files: repr(files).encode()) as tar,
        ):
            proxy_tunnel.start_sidecar(client, "t", "svc", 7, {"kind": "wireguard", "wg_config": _conf()}, None)
        created = repr(client.containers.create.call_args)
        for key in (PRIV, PSK):
            assert key not in created
        assert PRIV in repr(tar.call_args)

    def test_a_bad_file_is_refused_without_its_values(self):
        with pytest.raises(proxy_tunnel.ProxyTunnelError) as exc:
            proxy_tunnel._secret_files({"kind": "wireguard", "wg_config": _conf(extra="PostUp = id")}, None, "x")
        assert exc.value.status_code == 400 and "PostUp" in str(exc.value) and PRIV not in str(exc.value)

    def test_every_key_is_masked_from_the_definition_and_from_the_files(self):
        values = proxy_tunnel._secret_values({"kind": "wireguard", "wg_config": _conf()})
        assert PRIV in values and PSK in values and PUB not in values
        with patch.object(proxy_tunnel, "resolve_proxy_ip", return_value="203.0.113.9"):
            files = proxy_tunnel._secret_files({"kind": "wireguard", "wg_config": _conf()}, None, "x")
        read_back = proxy_tunnel._file_secrets(files)
        assert PRIV in read_back and PSK in read_back and PUB not in read_back
        # A tunnel with no WireGuard file adds nothing to mask.
        assert not any(proxy_tunnel._file_secrets({"kind": "socks5", "proxy_auth": ""}))


class TestTheWorkerChecks:
    def test_the_spec_keeps_the_file_out_of_its_repr(self):
        spec = worker_api.ProxySpec(kind="wireguard", wg_config=_conf())
        assert PRIV not in repr(spec) and PRIV not in str(spec)
        assert spec.plain()["wg_config"] == _conf()
        assert worker_api.ProxySpec(kind="socks5", host="p.example", port=1080).plain()["wg_config"] == ""

    def test_the_worker_reads_the_file_again(self):
        assert worker_api._validate_proxy(worker_api.ProxySpec(kind="wireguard", wg_config=_conf())) is None
        for bad in (None, "", _conf(extra="PreUp = id"), _conf(endpoint="[2001:db8::1]:51820")):
            with pytest.raises(HTTPException) as exc:
                worker_api._validate_proxy(worker_api.ProxySpec(kind="wireguard", wg_config=bad))
            assert exc.value.status_code == 400 and PRIV not in str(exc.value.detail)

    def _mysterium(self, kind: str) -> worker_api.ProxiedDeploySpec:
        from app import catalog

        proxy = (
            worker_api.ProxySpec(kind="wireguard", wg_config=_conf())
            if kind == "wireguard"
            else worker_api.ProxySpec(kind=kind, host="proxy.example", port=1080)
        )
        return worker_api.ProxiedDeploySpec(
            earner=worker_api.DeploySpec(
                image=catalog.get_service("mysterium")["docker"]["image"],
                cap_add=["NET_ADMIN", "SETUID", "SETGID"],
                devices=["/dev/net/tun"],
            ),
            proxy=proxy,
            acknowledged=["net_admin", "tun_device", "no_inbound"],
        )

    def test_a_udp_service_runs_through_wireguard(self):
        worker_api._validate_proxied("mysterium", self._mysterium("wireguard"), 3)
        with pytest.raises(HTTPException) as exc:
            worker_api._validate_proxied("mysterium", self._mysterium("socks5"), 3)
        assert "WireGuard" in str(exc.value.detail)


class TestTheUiAsksAnOldWorkerFirst:
    def test_wireguard_needs_the_feature(self):
        from app import main

        with pytest.raises(HTTPException) as exc:
            main._require_kind_feature("wireguard", {"proxy_tunnel"})
        assert exc.value.status_code == 409 and "WireGuard" in exc.value.detail
        main._require_kind_feature("wireguard", {"proxy_tunnel", "proxy_wireguard"})
        for kind in ("socks5", "http", "tailscale", None):
            main._require_kind_feature(kind, {"proxy_tunnel"})

    def test_the_route_gate_says_why(self):
        import asyncio

        from app import main

        async def go(features):
            with patch.object(main, "_worker_features", AsyncMock(return_value=features)):
                await main._require_proxy_feature(4, "wireguard")

        with pytest.raises(HTTPException) as exc:
            asyncio.run(go({"proxy_tunnel"}))
        assert exc.value.status_code == 409
        asyncio.run(go({"proxy_tunnel", "proxy_wireguard"}))


class TestTheStaleFlag:
    def test_an_isolated_copy_reads_its_gates_flag(self):
        sidecar, gate = object(), object()
        with (
            patch.object(proxy_tunnel, "is_isolated", return_value=True),
            patch.object(proxy_tunnel.orchestrator, "_get_client", return_value=None),
            patch.object(proxy_tunnel, "_gate_of", return_value=gate),
            patch.object(proxy_tunnel, "_read_exit", return_value={"ip": "203.0.113.9", "stale": True}) as read,
        ):
            assert proxy_tunnel._gate_stale(sidecar) is True
        read.assert_called_once_with(gate, check_gate=False)

    def test_a_shared_tunnel_or_a_missing_gate_is_not_stale(self):
        with patch.object(proxy_tunnel, "is_isolated", return_value=False):
            assert proxy_tunnel._gate_stale(object()) is False
        assert proxy_tunnel._gate_stale(None) is False
        with (
            patch.object(proxy_tunnel, "is_isolated", return_value=True),
            patch.object(proxy_tunnel.orchestrator, "_get_client", return_value=None),
            patch.object(proxy_tunnel, "_gate_of", return_value=None),
        ):
            assert proxy_tunnel._gate_stale(object()) is False


class TestOneFileIsOneTunnel:
    """The VPN server keeps one peer per key: two tunnels with one file knock
    each other off. So a WireGuard proxy carries the copies of one tunnel."""

    WG = {"id": 7, "definition": {"kind": "wireguard", "name": "Home VPN"}, "state": {}}
    PLAIN = {"name": "Plain earner", "slug": "plain"}
    ALONE = {"name": "Needs its own", "slug": "alone", "docker": {"cap_add": ["NET_ADMIN"]}}

    def _check(self, copies, worker_id, svc, *, routed=False, proxy=None):
        import asyncio

        from app import main

        async def go():
            with patch.object(main, "_wireguard_copy_tunnels", AsyncMock(return_value=copies)):
                await main._require_one_wireguard_tunnel(proxy or self.WG, worker_id, svc["slug"], svc, routed=routed)

        asyncio.run(go())

    def test_the_tunnel_count(self):
        from app import proxies

        assert proxies.wireguard_tunnels([]) == set()
        assert len(proxies.wireguard_tunnels([(1, "a", False), (1, "b", False)])) == 1
        assert len(proxies.wireguard_tunnels([(1, "a", False), (2, "b", False)])) == 2
        assert len(proxies.wireguard_tunnels([(1, "a", False), (1, "b", True)])) == 2
        assert len(proxies.wireguard_tunnels([(1, "a", True)])) == 1

    def test_copies_that_share_one_box_fit(self):
        self._check([(1, "other", False)], 1, self.PLAIN)
        self._check([], 1, self.ALONE)
        self._check([], 1, self.PLAIN, routed=True)
        # Its own record is the copy being replaced, not a second tunnel.
        self._check([(1, "alone", True)], 1, self.ALONE)

    @pytest.mark.parametrize(
        ("copies", "worker_id", "svc", "routed"),
        [
            ([(1, "other", False)], 2, PLAIN, False),  # another box
            ([(1, "other", False)], 1, ALONE, False),  # needs a tunnel of its own
            ([(1, "other", False)], 1, PLAIN, True),  # a routed service
            ([(1, "other", True)], 1, PLAIN, False),  # joins one that runs alone
        ],
    )
    def test_a_second_tunnel_is_refused(self, copies, worker_id, svc, routed):
        with pytest.raises(HTTPException) as exc:
            self._check(copies, worker_id, svc, routed=routed)
        assert exc.value.status_code == 409
        assert "Home VPN" in exc.value.detail and svc["name"] in exc.value.detail

    def test_other_kinds_are_not_counted(self):
        socks = {"id": 8, "definition": {"kind": "socks5", "name": "S"}, "state": {}}
        self._check([(1, "other", False)], 2, self.PLAIN, proxy=socks)

    def _test(self, copies, call):
        import asyncio

        from app import database, main

        async def go():
            with (
                patch.object(main, "_proxy_or_404", AsyncMock(return_value=self.WG)),
                patch.object(main, "_resolve_worker_id", AsyncMock(return_value=1)),
                patch.object(main, "_require_proxy_feature", AsyncMock()),
                patch.object(database, "list_proxied_copies", AsyncMock(return_value=copies)),
                patch.object(database, "get_worker", AsyncMock(return_value={"name": "box"})),
                patch.object(main, "_proxy_worker_call", call),
                patch.object(main, "_patch_proxy_state", AsyncMock()),
            ):
                return await main.api_test_proxy(7, 1, {})

        return asyncio.run(go())

    def test_a_test_is_refused_while_copies_run(self):
        call = AsyncMock(return_value={"exit_ip": "93.184.215.14"})
        with pytest.raises(HTTPException) as exc:
            self._test([{"worker_id": 1, "slug": "plain"}], call)
        assert exc.value.status_code == 409 and not call.await_count
        assert self._test([], call)["exit_ip"] == "93.184.215.14"
        from app import main

        assert 7 not in main._WG_TESTING

    def test_a_running_test_holds_the_key(self):
        from app import main

        seen = []

        async def call(*_a, **_k):
            seen.append(7 in main._WG_TESTING)
            # Meanwhile a copy and a second test are refused.
            with pytest.raises(HTTPException) as exc:
                await main._require_one_wireguard_tunnel(self.WG, 2, "plain", self.PLAIN, routed=False)
            assert exc.value.status_code == 409
            raise HTTPException(status_code=409, detail="the worker said no")

        with pytest.raises(HTTPException):
            self._test([], call)
        # The worker answered, so its tunnel is gone and the key free again.
        assert seen == [True] and 7 not in main._WG_TESTING

    def test_a_test_with_no_answer_holds_the_key_a_while_longer(self):
        from app import main

        later = []

        def release(proxy_id, after):
            later.append(after)
            main._WG_TESTING.discard(proxy_id)

        with patch.object(main, "_release_wireguard_test", side_effect=release), pytest.raises(HTTPException):
            self._test([], AsyncMock(side_effect=HTTPException(status_code=504, detail="timed out")))
        assert later == [main._WG_TEST_GRACE]

    def test_the_record_says_which_copies_run_alone(self):
        import asyncio

        from app import catalog, database, main

        svcs = {"plain": self.PLAIN, "alone": self.ALONE, "routed": {"name": "Routed", "slug": "routed"}}
        specs = {"routed": {"route": 7}}

        async def go():
            with (
                patch.object(
                    database,
                    "list_proxied_copies",
                    AsyncMock(return_value=[{"worker_id": 1, "slug": s} for s in ("plain", "alone", "routed")]),
                ),
                patch.object(catalog, "get_service", side_effect=svcs.get),
                patch.object(main, "_custom_service", AsyncMock(return_value=None)),
                patch.object(database, "get_deployment_spec", AsyncMock(side_effect=lambda s, worker_id: specs.get(s))),
                patch.object(main.proxies, "route_of", side_effect=lambda spec: (spec or {}).get("route")),
            ):
                return await main._wireguard_copy_tunnels(7)

        assert asyncio.run(go()) == [(1, "plain", False), (1, "alone", True), (1, "routed", True)]

    def test_the_record_decides_isolation_as_the_worker_does(self):
        from app import proxies

        # The worker isolates by the copy's own spec: an isolated capability or any device.
        assert proxies.runs_alone({"cap_add": ["CAP_NET_RAW"]}, self.PLAIN)
        assert proxies.runs_alone({"devices": ["/dev/fuse:/dev/fuse"]}, self.PLAIN)
        # A catalog that dropped NET_ADMIN since does not change a copy that has it.
        assert proxies.runs_alone({"cap_add": ["NET_ADMIN"]}, self.PLAIN)
        # Nor does one that added it change a record without it.
        assert not proxies.runs_alone({"cap_add": []}, self.ALONE)
        # With no record yet, the catalog's definition.
        assert proxies.runs_alone(None, self.ALONE) and not proxies.runs_alone(None, self.PLAIN)

    def test_a_routed_deploy_on_its_way_counts_as_running_alone(self):
        import asyncio

        from app import catalog, database, main

        async def go():
            with (
                patch.object(
                    database, "list_proxied_copies", AsyncMock(return_value=[{"worker_id": 1, "slug": "plain"}])
                ),
                patch.object(catalog, "get_service", return_value=self.PLAIN),
                patch.object(database, "get_deployment_spec", AsyncMock(return_value=None)),
            ):
                before = await main._wireguard_copy_tunnels(7)
                async with main._routing_now(7, 1, "plain"):
                    during = await main._wireguard_copy_tunnels(7)
                after = await main._wireguard_copy_tunnels(7)
            return before, during, after

        before, during, after = asyncio.run(go())
        assert before == after == [(1, "plain", False)]
        assert during == [(1, "plain", True)]
        assert not main_routing_left()

    def test_a_second_proxy_with_the_same_file_is_refused(self):
        import asyncio

        from app import database, main

        stored = [
            {"id": 3, "definition": {"kind": "socks5", "name": "S"}},
            {"id": 4, "definition": {"kind": "wireguard", "name": "Home VPN", "wg_config": _conf()}},
        ]

        async def go(definition, proxy_id=None):
            with patch.object(database, "list_proxies", AsyncMock(return_value=stored)):
                await main._require_own_wireguard_file(definition, proxy_id)

        with pytest.raises(HTTPException) as exc:
            asyncio.run(go({"kind": "wireguard", "wg_config": _conf(endpoint="other.example.net:51820")}))
        assert exc.value.status_code == 409 and "Home VPN" in exc.value.detail
        assert PRIV not in exc.value.detail
        # Its own record is not another proxy; another key is another file.
        asyncio.run(go({"kind": "wireguard", "wg_config": _conf()}, 4))
        other = _conf().replace(PRIV, _key(31))
        asyncio.run(go({"kind": "wireguard", "wg_config": other}))
        asyncio.run(go({"kind": "socks5"}))

    def test_only_a_switch_to_wireguard_is_checked_against_the_copies(self):
        import asyncio
        from unittest.mock import MagicMock

        from app import database, main

        two = [(1, "a", False), (2, "b", False)]

        async def go(old_kind):
            current = {"id": 7, "definition": {"kind": old_kind, "name": "P"}, "state": {}}
            request = MagicMock()
            request.json = AsyncMock(return_value={"name": "P2"})
            with (
                patch.object(main, "_proxy_or_404", AsyncMock(return_value=current)),
                patch.object(main.proxies, "clean_definition", return_value={"kind": "wireguard", "name": "P2"}),
                patch.object(main, "_wireguard_copy_tunnels", AsyncMock(return_value=two)),
                patch.object(main, "_require_own_wireguard_file", AsyncMock()),
                patch.object(database, "update_proxy_definition", AsyncMock()) as saved,
                patch.object(main.proxies, "cap_change", return_value=({}, False)),
                patch.object(main.proxies, "public_view", return_value={}),
                patch.object(database, "list_proxied_copies", AsyncMock(return_value=[])),
            ):
                await main.api_update_proxy(request, 7, {})
            return saved.await_count

        with pytest.raises(HTTPException) as exc:
            asyncio.run(go("socks5"))
        assert exc.value.status_code == 409
        # A rename of a proxy that is WireGuard already goes through.
        assert asyncio.run(go("wireguard")) == 1


def main_routing_left() -> set:
    from app import main

    return main._ROUTING_NOW


class TestASettingsChangeIsNotProvedBesideTheRunningTunnel:
    """A proof is a second tunnel: with the running one's key, the VPN server
    would keep only one of them."""

    def test_the_same_key_is_seen(self):
        same = proxy_tunnel._same_wireguard_key
        conf = f"[Interface]\nPrivateKey = {PRIV}\n\n[Peer]\nPublicKey = {PUB}\n"
        assert same(conf, conf.replace("PublicKey", "PublicKey ")) is True
        assert same(conf, conf.replace(PRIV, _key(31))) is False
        # No WireGuard file on one side: another kind, so the proof runs.
        assert same(None, conf) is False and same(conf, "") is False and same("", "") is False

    def test_the_proof_is_skipped_only_for_the_same_key(self):
        import inspect

        source = inspect.getsource(proxy_tunnel._in_place)
        guard = 'if not _same_wireguard_key(_read_secret_file(current, "wg_conf"), files.get("wg_conf", "")):'
        assert guard in source
        assert source.index(guard) < source.index("_prove(client, proxy, own_ip, files, deadline=deadline)")
