"""Proxies on the UI side (app/proxies.py and the /api/proxies routes, docs/proxies.md)."""

from __future__ import annotations

import asyncio
import contextlib
import json
import logging
import re
import shlex
import urllib.parse
from datetime import UTC, date, datetime
from unittest.mock import AsyncMock, MagicMock, patch

import pytest
from fastapi import HTTPException

from app import database, egress, main, proxies

PASSWORD = "Pr0xy-P4ss-7c1e9"
NEW_PASSWORD = "n3w-pass"  # ggignore: fake test value, not a credential
USERNAME = "customer-sergio-cc-es"
AUTH_KEY = "tskey-auth-kTEST-abcdef0123"


def _socks(**over):
    return {"name": "Oxylabs ES", "kind": "socks5", "host": "pr.example.net", "port": 7777, **over}


# ---------------------------------------------------------------------------
# Definitions
# ---------------------------------------------------------------------------


class TestDefinition:
    def test_a_valid_socks5_proxy(self):
        d = proxies.clean_definition(_socks(username=USERNAME, password=PASSWORD, cap_gb="10", reset_day=1))
        assert (d["kind"], d["host"], d["port"], d["cap_gb"], d["reset_day"]) == (
            "socks5",
            "pr.example.net",
            7777,
            10,
            1,
        )
        assert d["cap_threshold_pct"] == 90

    @pytest.mark.parametrize(
        "over",
        [
            {"kind": "ftp"},
            {"host": "bad host"},
            {"port": 0},
            {"port": 70000},
            {"name": ""},
            {"cap_gb": "-1"},
            {"reset_day": 31},
            {"cap_threshold_pct": 5},
        ],
    )
    def test_bad_input_is_refused(self, over):
        with pytest.raises(proxies.ProxyInputError):
            proxies.clean_definition(_socks(**over))

    def test_tailscale_needs_a_key_and_an_exit_node(self):
        with pytest.raises(proxies.ProxyInputError):
            proxies.clean_definition({"name": "Exit node A", "kind": "tailscale", "exit_node": "exit-node-a"})
        d = proxies.clean_definition(
            {"name": "Exit node A", "kind": "tailscale", "auth_key": AUTH_KEY, "exit_node": "exit-node-a"}
        )
        assert d["auth_key"] == AUTH_KEY and d["host"] == "" and d["password"] == ""

    def test_a_missing_exit_node_asks_for_its_address_not_its_name(self):
        # The tunnel sets the exit node while tailscaled is still starting, so a
        # name does not resolve yet (docs/proxies.md). Both refusals must ask for
        # the 100.x address, as the form's placeholder does.
        from app import worker_api

        with pytest.raises(proxies.ProxyInputError) as ui_err:
            proxies.clean_definition({"name": "Exit node A", "kind": "tailscale", "auth_key": AUTH_KEY})
        with pytest.raises(HTTPException) as worker_err:
            worker_api._validate_proxy(worker_api.ProxySpec(kind="tailscale", auth_key=AUTH_KEY, exit_node=""))
        for message in (str(ui_err.value), str(worker_err.value.detail)):
            assert "100.x address" in message
            assert "name or IP" not in message

    def test_an_edit_keeps_secrets_left_blank_and_clears_on_request(self):
        stored = proxies.clean_definition(_socks(username=USERNAME, password=PASSWORD))
        kept = proxies.clean_definition({"name": "Renamed", "password": ""}, stored)
        assert kept["password"] == PASSWORD and kept["username"] == USERNAME and kept["name"] == "Renamed"
        cleared = proxies.clean_definition({"clear_password": True}, stored)
        assert cleared["password"] == ""

    # A stored secret goes only to the server it was entered for (#738).
    @pytest.mark.parametrize("over", [{"host": "evil.example.org"}, {"port": 1080}])
    def test_moving_a_proxy_without_its_secret_is_refused(self, over):
        stored = proxies.clean_definition(_socks(username=USERNAME, password=PASSWORD))
        with pytest.raises(proxies.ProxyInputError, match="type the user and password again"):
            proxies.clean_definition(_socks(username="", password="", **over), stored)

    def test_moving_a_proxy_with_its_secret_typed_again_is_saved(self):
        stored = proxies.clean_definition(_socks(username=USERNAME, password=PASSWORD))
        moved = proxies.clean_definition(
            _socks(host="pr2.example.net", username=USERNAME, password=NEW_PASSWORD), stored
        )
        assert (moved["host"], moved["username"], moved["password"]) == ("pr2.example.net", USERNAME, NEW_PASSWORD)

    def test_moving_a_proxy_with_its_secret_removed_is_saved(self):
        stored = proxies.clean_definition(_socks(username=USERNAME, password=PASSWORD))
        moved = proxies.clean_definition(
            _socks(host="pr2.example.net", clear_username=True, clear_password=True), stored
        )
        assert moved["username"] == moved["password"] == ""

    def test_a_partly_typed_secret_still_names_the_missing_part(self):
        stored = proxies.clean_definition(_socks(username=USERNAME, password=PASSWORD))
        with pytest.raises(proxies.ProxyInputError, match="type the password again") as err:
            proxies.clean_definition(_socks(host="pr2.example.net", username=USERNAME), stored)
        assert "user and" not in str(err.value)

    @pytest.mark.parametrize(
        "over",
        [
            {"name": "Renamed"},
            {"host": "PR.Example.NET"},
            {"kind": "http"},
            {"cap_gb": "5", "rotating": True},
        ],
    )
    def test_an_edit_that_keeps_the_server_keeps_the_secret(self, over):
        stored = proxies.clean_definition(_socks(username=USERNAME, password=PASSWORD))
        kept = proxies.clean_definition(_socks(username="", password="", **over), stored)
        assert (kept["username"], kept["password"]) == (USERNAME, PASSWORD)

    def test_a_proxy_with_no_stored_secret_moves_freely(self):
        stored = proxies.clean_definition(_socks())
        assert proxies.clean_definition(_socks(host="pr2.example.net"), stored)["host"] == "pr2.example.net"

    def test_a_new_tailscale_login_server_needs_the_auth_key_again(self):
        ts = {"name": "Exit node A", "kind": "tailscale", "exit_node": "exit-node-a"}
        stored = proxies.clean_definition({**ts, "auth_key": AUTH_KEY})
        with pytest.raises(proxies.ProxyInputError, match="login server changed, so type the auth key again"):
            proxies.clean_definition({**ts, "login_server": "https://headscale.example.org"}, stored)
        moved = proxies.clean_definition(
            {**ts, "login_server": "https://headscale.example.org", "auth_key": "tskey-auth-kNEW"}, stored
        )
        assert moved["auth_key"] == "tskey-auth-kNEW"
        # The key goes to the control server whatever the exit node is.
        renamed = proxies.clean_definition({**ts, "exit_node": "exit-node-b", "name": "Exit node B"}, stored)
        assert renamed["auth_key"] == AUTH_KEY

    def test_a_kind_change_never_carries_the_other_kinds_secret(self):
        ts = proxies.clean_definition(
            {"name": "Exit node A", "kind": "tailscale", "exit_node": "exit-node-a", "auth_key": AUTH_KEY}
        )
        socks = proxies.clean_definition(_socks(), ts)
        assert socks["auth_key"] == "" and socks["password"] == ""

    def test_the_public_view_never_carries_a_secret(self):
        d = proxies.clean_definition(_socks(username=USERNAME, password=PASSWORD))
        view = proxies.public_view({"id": 1, "definition": d, "state": {}})
        text = json.dumps(view)
        assert PASSWORD not in text and USERNAME not in text
        assert view["secrets"] == {"username": True, "password": True, "auth_key": False, "wg_config": False}


# ---------------------------------------------------------------------------
# Which services, and with what spec
# ---------------------------------------------------------------------------


class TestEarner:
    @pytest.mark.parametrize(
        "docker",
        [
            {"network_mode": "host"},
            {"ports": ["8080:8080"]},
            {"volumes": ["/x:/y"]},
            {"volumes": ["${DIR}:/y"]},
            {"devices": ["/dev/dri"]},
            {"cap_add": ["SYS_ADMIN"]},
            {"cap_add": ["ALL"]},
        ],
    )
    def test_services_that_need_the_host_are_refused(self, docker):
        assert proxies.refusal({"name": "X", "docker": {"image": "x", **docker}})

    def test_host_networking_is_refused_with_the_closest_option(self):
        why = proxies.refusal({"name": "X", "docker": {"image": "x", "network_mode": "host"}})
        assert "Run it directly on the box instead" in why

    def test_a_documented_prohibition_is_refused_with_its_source(self):
        svc = {"name": "X", "docker": {"image": "x"}, "requirements": {"proxy_prohibited": {"source": "https://x/tos"}}}
        assert "https://x/tos" in proxies.refusal(svc)
        assert "https://x/tos" in proxies.refusal(svc, routed=True)

    def test_terms_that_forbid_docker_lock_it_too(self):
        svc = {"name": "X", "docker": {"image": "x"}, "requirements": {"container_prohibited": True}}
        assert "terms forbid running it in Docker" in proxies.refusal(svc)

    @pytest.mark.real_honeygain_terms
    def test_honeygain_runs_behind_a_proxy_only_with_its_account_risk_ticked(self):
        """Its help centre forbids VPNs and can suspend the account: the owner picks that risk."""
        import json
        from pathlib import Path

        from app import catalog

        honeygain = catalog.get_service("honeygain")
        assert proxies.refusal(honeygain) is None
        assert proxies.acknowledgements(honeygain) == ["account_risk"]
        assert proxies.missing_acknowledgements(honeygain, []) == ["account_risk"]
        assert proxies.missing_acknowledgements(honeygain, ["account_risk"]) == []
        source = honeygain["requirements"]["proxy_risk"]["source"]
        assert urllib.parse.urlparse(source).hostname == "support.honeygain.com"
        # The tick says plainly what the owner risks, and cites the catalog's source.
        en = json.loads((Path(__file__).resolve().parent.parent / "app" / "i18n" / "en.json").read_text())
        shown = en["app.route.ack.account_risk"].replace("{name}", honeygain["name"]).replace("{source}", source)
        assert "account may be suspended" in shown and shown.endswith(source)

    def test_the_catalog_locks_earnapp_by_its_terms(self):
        from app import catalog

        why = proxies.refusal(catalog.get_service("earnapp"))
        assert why and "terms forbid" in why

    @pytest.mark.parametrize("cap", ["NET_ADMIN", "NET_RAW", "cap_net_admin"])
    def test_net_admin_and_net_raw_need_an_acknowledgement_not_a_refusal(self, cap):
        svc = {"name": "X", "docker": {"image": "x", "cap_add": [cap]}}
        assert proxies.refusal(svc) is None
        assert proxies.acknowledgements(svc) == ["net_admin" if "admin" in cap.lower() else "net_raw"]
        assert proxies.missing_acknowledgements(svc, []) == proxies.acknowledgements(svc)
        assert proxies.missing_acknowledgements(svc, proxies.acknowledgements(svc)) == []

    def test_a_named_volume_is_the_copys_own_not_a_refusal(self):
        svc = {"name": "X", "docker": {"image": "x", "volumes": ["x-data:/data"]}}
        assert proxies.refusal(svc) is None and proxies.acknowledgements(svc) == []
        assert proxies.copy_volume_names(svc, 3) == ["x-data-p3"]

    def test_a_host_folder_can_be_routed_but_never_copied(self):
        svc = {"name": "X", "docker": {"image": "x", "volumes": ["/data/x:/app"]}}
        assert proxies.refusal(svc) and proxies.refusal(svc, routed=True) is None

    def test_a_udp_service_needs_an_exit_node_and_says_it_loses_inbound(self):
        svc = {
            "name": "X",
            "docker": {"image": "x", "cap_add": ["NET_ADMIN"], "devices": ["/dev/net/tun"], "udp_port_range": {}},
        }
        svc["docker"]["udp_port_range"] = {"env": "UDP_PORTS"}
        assert "Tailscale exit node" in proxies.refusal(svc, kind="socks5")
        assert "Tailscale exit node" in proxies.refusal(svc, kind="http")
        assert proxies.refusal(svc, kind="tailscale") is None
        assert proxies.acknowledgements(svc) == ["net_admin", "tun_device", "no_inbound"]

    def test_the_ten_earners_of_the_catalog_get_their_documented_outcome(self):
        from app import catalog

        def outcome(slug, kind="tailscale"):
            svc = catalog.get_service(slug)
            return proxies.refusal(svc, kind=kind), proxies.acknowledgements(svc)

        assert outcome("urnetwork") == (None, [])
        assert outcome("proxybase-xyz") == (None, [])
        assert outcome("bitping") == (None, ["net_raw"])
        assert outcome("mysterium") == (None, ["net_admin", "tun_device", "no_inbound"])
        assert "UDP" in outcome("mysterium", "socks5")[0]
        for slug in ("storj", "sia-hostd", "anyone-protocol"):
            assert "published port" in outcome(slug)[0], slug
        for slug in (
            "kryptex-ergo",
            "kryptex-pearl",
            "kryptex-quai",
            "kryptex-quantus",
            "kryptex-ravencoin",
            "kryptex-xelis",
            "srbminer-multi",
        ):
            assert "GPU" in outcome(slug)[0], slug
        assert "host" in proxies.refusal(catalog.get_service("presearch"))
        assert proxies.refusal(catalog.get_service("presearch"), routed=True) is None

    def test_a_plain_earner_is_allowed(self):
        assert proxies.refusal({"name": "X", "docker": {"image": "x", "env": []}}) is None

    def test_the_copy_has_its_own_device_names_and_nothing_of_the_host(self):
        docker_conf = {
            "env": [{"key": "DEVICE", "default": "cashpilot-{hostname}"}, {"key": "TOKEN"}],
            "command": "run --device ${DEVICE} --token ${TOKEN}",
        }
        recorded = {
            "image": "x/x:1",
            "env": {"DEVICE": "cashpilot-box", "TOKEN": "t0k"},
            "ports": {"1/tcp": 1},
            "volumes": {"x-data": {"bind": "/b", "mode": "rw"}},
            "network_mode": "bridge",
            "command": "run --device cashpilot-box --token t0k",
            "hostname": "box",
            "instances": 2,
        }
        spec = proxies.earner_spec(recorded, docker_conf, 4)
        assert spec["env"] == {"DEVICE": "cashpilot-box-p4", "TOKEN": "t0k"}
        assert spec["command"] == "run --device cashpilot-box-p4 --token t0k"
        # Its own volume, never the original's: a new device to the provider.
        assert spec["volumes"] == {"x-data-p4": {"bind": "/b", "mode": "rw"}}
        assert not {"ports", "network_mode", "hostname", "instances"} & set(spec)

    def test_a_copy_of_a_service_with_a_host_folder_is_refused(self):
        recorded = {"image": "x/x:1", "env": {}, "volumes": {"/a": {"bind": "/b", "mode": "rw"}}}
        with pytest.raises(ValueError, match="host"):
            proxies.earner_spec(recorded, {}, 4)

    def test_a_copy_keeps_the_credential_as_one_command_argument(self):
        password = "fake 'quoted' token"
        template = "run --token=${TOKEN}"
        recorded = {"env": {"TOKEN": password}, "command": shlex.join(["run", f"--token={password}"])}

        spec = proxies.earner_spec(recorded, {"command": template}, 4)

        assert shlex.split(spec["command"]) == ["run", f"--token={password}"]

    def test_the_copy_reports_its_own_device_id_not_the_original(self):
        original = "AB" * 32  # ProxyRack's own generator writes 64 uppercase hex
        docker_conf = {
            "env": [{"key": "UUID", "per_device": True}, {"key": "DEVICE_NAME", "default": "Device-${UUID}"}],
            "command": "run ${UUID}",
        }
        recorded = {
            "image": "x/x:1",
            "env": {"UUID": original, "DEVICE_NAME": f"Device-{original}", "API_KEY": "k"},
            "command": f"run {original}",
        }
        spec = proxies.earner_spec(recorded, docker_conf, 1)
        new = spec["env"]["UUID"]
        assert new != original and re.fullmatch(r"[0-9A-F]{64}", new)
        assert spec["env"]["DEVICE_NAME"] == f"Device-{new}" and spec["env"]["API_KEY"] == "k"
        assert spec["command"] == f"run {new}"
        # Derived, so a redeploy keeps the device; another proxy gets another one.
        assert proxies.earner_spec(recorded, docker_conf, 1)["env"]["UUID"] == new
        assert proxies.earner_spec(recorded, docker_conf, 2)["env"]["UUID"] not in (new, original)

    def test_an_unmarked_id_is_left_alone(self):
        recorded = {"env": {"UUID": "ab" * 32}}
        assert proxies.earner_spec(recorded, {"env": [{"key": "UUID"}]}, 1)["env"]["UUID"] == "ab" * 32

    @pytest.mark.parametrize("value", ["sdk-node-0123abcd", "AbCdEf01", "not hex"])
    def test_a_device_id_in_a_format_it_cannot_derive_refuses_the_copy(self, value):
        with pytest.raises(ValueError):
            proxies.earner_spec({"env": {"ID": value}}, {"env": [{"key": "ID", "per_device": True}]}, 1)

    def test_a_required_device_id_missing_from_the_deployment_refuses_the_copy(self):
        conf = {"env": [{"key": "UUID", "per_device": True, "required": True}]}
        with pytest.raises(ValueError):
            proxies.earner_spec({"env": {}}, conf, 1)
        # Optional and empty: the service makes its own id, nothing is cloned.
        optional = {"env": [{"key": "UUID", "per_device": True}]}
        assert proxies.earner_spec({"env": {"UUID": ""}}, optional, 1)["env"] == {"UUID": ""}

    def test_a_derived_id_that_misses_the_catalog_pattern_refuses_the_copy(self):
        with pytest.raises(ValueError):
            proxies.copy_device_id("ab" * 32, 1, pattern=r"[0-9]{64}")
        assert re.fullmatch(r"[0-9a-f]{64}", proxies.copy_device_id("ab" * 32, 1, pattern=r"[0-9a-f]{64}"))

    def test_the_copy_id_keeps_the_original_shape(self):
        assert len(proxies.copy_device_id("abc", 3)) == 3
        assert re.fullmatch(r"[0-9A-F]{6}", proxies.copy_device_id("ABCDEF", 3))
        assert re.fullmatch(r"[0-9a-f]{6}", proxies.copy_device_id("abcdef", 3))

    def test_every_catalog_device_id_is_marked_per_device(self):
        from app import catalog

        catalog.load_services()
        for slug, key in [("proxyrack", "UUID"), ("earnapp", "EARNAPP_UUID"), ("spide", "SPIDE_MACHINE_ID")]:
            env = (catalog.get_service(slug) or {}).get("docker", {}).get("env", [])
            assert any(v.get("key") == key and v.get("per_device") is True for v in env), slug


# ---------------------------------------------------------------------------
# Traffic cap
# ---------------------------------------------------------------------------


def _entry(rx, tx, tid="t1", ip="93.184.215.14", started="2026-11-01T00:00:00Z", **extra):
    return {
        "proxy_id": 1,
        "slug": "a",
        "tunnel_container_id": tid,
        "tunnel_started_at": started,
        "net_rx_bytes": rx,
        "net_tx_bytes": tx,
        "exit_ip": ip,
        **extra,
    }


CAPPED = {"name": "P", "cap_gb": 1, "cap_threshold_pct": 90, "reset_day": 1}


class TestCap:
    def test_a_first_reading_counts_from_the_tunnels_start_then_deltas_count(self):
        # The tunnel's counter began at zero when it started, so nothing it moved
        # before the first heartbeat is lost.
        s, crossed = proxies.account({}, CAPPED, 7, [_entry(1000, 500)], 100.0)
        assert s["used_bytes"] == 1500 and not crossed
        s, crossed = proxies.account(s, CAPPED, 7, [_entry(4000, 1500)], 160.0)
        assert s["used_bytes"] == 5500 and not crossed

    def test_a_counter_that_went_backwards_is_a_restart(self):
        s, _ = proxies.account({}, CAPPED, 7, [_entry(1000, 0)], 100.0)
        s, _ = proxies.account(s, CAPPED, 7, [_entry(300, 0)], 160.0)
        assert s["used_bytes"] == 1300

    def test_a_new_start_time_is_a_restart_even_when_the_counter_is_higher(self):
        s, _ = proxies.account({}, CAPPED, 7, [_entry(1000, 0)], 100.0)
        s, _ = proxies.account(s, CAPPED, 7, [_entry(5000, 0, started="2026-11-02T00:00:00Z")], 160.0)
        assert s["used_bytes"] == 6000

    def test_a_long_gap_still_counts_every_byte(self):
        # The UI was down for three hours while the copy kept running: the
        # counter on the same tunnel is exact, so the whole gap counts.
        s, _ = proxies.account({}, CAPPED, 7, [_entry(1000, 0)], 100.0)
        s, _ = proxies.account(s, CAPPED, 7, [_entry(9_000_000, 0)], 100.0 + 3 * 3600)
        assert s["used_bytes"] == 9_000_000

    def test_a_baseline_survives_a_week_long_outage(self):
        s, _ = proxies.account({}, CAPPED, 7, [_entry(1000, 0)], 100.0)
        s, _ = proxies.account(s, CAPPED, 7, [_entry(4000, 0)], 100.0 + 7 * 86400)
        assert s["used_bytes"] == 4000

    def test_two_workers_never_share_a_baseline(self):
        s, _ = proxies.account({}, CAPPED, 7, [_entry(1000, 0)], 100.0)
        s, _ = proxies.account(s, CAPPED, 8, [_entry(5000, 0)], 110.0)
        assert s["used_bytes"] == 6000
        s, _ = proxies.account(s, CAPPED, 8, [_entry(5500, 0)], 170.0)
        assert s["used_bytes"] == 6500

    def test_crossing_the_threshold_says_why_once(self):
        s, _ = proxies.account({}, CAPPED, 7, [_entry(0, 0)], 100.0)
        s, crossed = proxies.account(s, CAPPED, 7, [_entry(900_000_000, 0)], 160.0)
        assert crossed and s["capped_at"]
        assert "90% of its 1 GB cap" in s["cap_reason"] and "day 1" in s["cap_reason"]
        s, again = proxies.account(s, CAPPED, 7, [_entry(950_000_000, 0)], 220.0)
        assert not again

    def test_turning_a_cap_on_starts_a_fresh_period(self):
        state = {"used_bytes": 40 * proxies.GB, "counters": {"7:t1": [1, 1, 1, ""]}}
        new, release = proxies.cap_change({"cap_gb": None}, {**CAPPED, "cap_gb": 20}, state, date(2026, 11, 4))
        assert new["used_bytes"] == 0 and new["period_start"] == "2026-11-04" and not release
        assert new["counters"] == state["counters"]
        _, crossed = proxies.account(new, {**CAPPED, "cap_gb": 20}, 7, [], 100.0)
        assert not crossed

    def test_removing_or_raising_the_cap_lifts_the_stop(self):
        capped = {"used_bytes": 900_000_000, "capped_at": "2026-11-04T01:00:00+00:00", "cap_reason": "old"}
        new, release = proxies.cap_change(CAPPED, {**CAPPED, "cap_gb": None}, capped, date(2026, 11, 4))
        assert release and "capped_at" not in new and "cap_reason" not in new
        new, release = proxies.cap_change(CAPPED, {**CAPPED, "cap_gb": 2}, capped, date(2026, 11, 4))
        assert release and "capped_at" not in new and new["used_bytes"] == 900_000_000

    def test_a_cap_still_exceeded_keeps_the_stop_with_the_new_numbers(self):
        capped = {"used_bytes": 900_000_000, "capped_at": "x", "cap_reason": "old"}
        new, release = proxies.cap_change(CAPPED, {**CAPPED, "cap_threshold_pct": 80}, capped, date(2026, 11, 4))
        assert not release and new["capped_at"] == "x" and "80% of its 1 GB" in new["cap_reason"]

    def test_no_cap_never_crosses(self):
        d = {**CAPPED, "cap_gb": None}
        s, _ = proxies.account({}, d, 7, [_entry(0, 0)], 100.0)
        _, crossed = proxies.account(s, d, 7, [_entry(10**15, 0)], 160.0)
        assert not crossed

    def test_a_private_exit_is_not_recorded(self):
        s, _ = proxies.account({}, CAPPED, 7, [_entry(0, 0, ip="10.0.0.1")], 100.0)
        assert "last_exit_ip" not in s

    @pytest.mark.parametrize(
        ("start", "today", "due"),
        [
            (None, date(2026, 11, 4), True),
            ("2026-10-01", date(2026, 11, 4), True),
            ("2026-11-01", date(2026, 11, 4), False),
            ("2026-10-15", date(2026, 11, 10), False),
            ("2026-10-15", date(2026, 11, 15), True),
            ("2025-12-20", date(2026, 1, 10), False),
        ],
    )
    def test_reset_due(self, start, today, due):
        day = 1 if start in (None, "2026-10-01", "2026-11-01") else (15 if "-15" in start else 20)
        state = {"period_start": start} if start else {}
        assert proxies.reset_due({"reset_day": day}, state, today) is due

    def test_a_reset_starts_only_copies_the_cap_stopped(self):
        proxy = {"id": 1, "definition": {"name": "P"}, "state": {"used_bytes": 5, "capped_at": "x", "cap_reason": "y"}}
        copies = [
            {"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 1},
            {"proxy_id": 1, "worker_id": 7, "slug": "b", "stopped_by_cap": 0},
        ]
        call = AsyncMock(return_value={})
        stored = dict(proxy)

        async def update(_pid, state):
            stored["state"] = state

        with (
            patch.object(main.database, "get_proxy", new_callable=AsyncMock, side_effect=lambda _pid: dict(stored)),
            patch.object(main.database, "update_proxy_state", new_callable=AsyncMock, side_effect=update) as upd,
            patch.object(main.database, "clear_alerts", new_callable=AsyncMock),
            patch.object(main.database, "list_proxied_copies", new_callable=AsyncMock, return_value=copies),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock),
            patch.object(main, "_proxy_worker_call", call),
        ):
            started = asyncio.run(main._reset_proxy(proxy))
        assert started == ["a on worker 7"]
        assert [c.args[2] for c in call.call_args_list] == ["/api/proxied/a/1/start-checked"]
        new_state = upd.call_args.args[1]
        assert new_state["used_bytes"] == 0 and "capped_at" not in new_state

    def test_a_start_the_worker_could_not_make_durable_still_clears_the_caps_mark(self):
        """The worker started the copy but its record may not survive a power cut. It answered 409, so the copy ran
        while the UI kept it marked as stopped by the cap; now it answers 2xx with durable False and a warning."""
        proxy = {"id": 1, "definition": {"name": "P"}, "state": {"used_bytes": 5, "capped_at": "x", "cap_reason": "y"}}
        copies = [{"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 1}]
        answer = {"status": "started", "exit": {}, "durable": False, "warning": "a was started, but ..."}
        stored = dict(proxy)

        async def update(_pid, state):
            stored["state"] = state

        with (
            patch.object(main.database, "get_proxy", new_callable=AsyncMock, side_effect=lambda _pid: dict(stored)),
            patch.object(main.database, "update_proxy_state", new_callable=AsyncMock, side_effect=update),
            patch.object(main.database, "clear_alerts", new_callable=AsyncMock),
            patch.object(main.database, "list_proxied_copies", new_callable=AsyncMock, return_value=copies),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock) as mark,
            patch.object(main, "_proxy_worker_call", AsyncMock(return_value=answer)),
        ):
            started = asyncio.run(main._reset_proxy(proxy))
        assert started == ["a on worker 7"]
        mark.assert_awaited_with(1, 7, "a", False)

    def test_crossing_stops_every_copy_and_raises_an_alert(self):
        proxy = {
            "id": 1,
            "definition": {**CAPPED, "password": PASSWORD},
            "state": {"capped_at": "x", "cap_reason": "P reached 90%"},
        }
        call = AsyncMock(return_value={})
        with (
            patch.object(main.database, "get_proxy", new_callable=AsyncMock, return_value=proxy),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock) as mark,
            patch.object(main.database, "record_alert", new_callable=AsyncMock, return_value=None) as alert,
            patch.object(main, "_proxy_worker_call", call),
        ):
            asyncio.run(main._stop_capped_proxy(proxy, {(7, "a"), (8, "b")}))
        assert [c.args[2] for c in call.call_args_list] == ["/api/proxied/a/1/stop", "/api/proxied/b/1/stop"]
        assert all(c.args[3] is True for c in mark.call_args_list) and mark.call_count == 2
        assert alert.call_args.args[:2] == ("proxy_cap", "1")
        assert (
            alert.call_args.args[2] == "P reached 90%. CashPilot Club stopped every copy that runs through this proxy."
        )
        main._drop_proxy_cap_bell(1)

    def test_a_copy_the_owner_had_stopped_is_not_marked_by_the_cap(self):
        """Docker answers a stop of a stopped container with success, so the
        worker says whether the copy was running; only those are the cap's."""
        proxy = {"id": 1, "definition": dict(CAPPED), "state": {"capped_at": "x", "cap_reason": "P reached 90%"}}

        async def worker_call(worker_id, method, path, definition, **kw):
            return {"status": "stopped", "was_running": worker_id == 7}

        with (
            patch.object(main.database, "get_proxy", new_callable=AsyncMock, return_value=proxy),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock) as mark,
            patch.object(main.database, "record_alert", new_callable=AsyncMock, return_value=None),
            patch.object(main, "_proxy_worker_call", AsyncMock(side_effect=worker_call)),
        ):
            asyncio.run(main._stop_capped_proxy(proxy, {(7, "a"), (8, "b")}))
        assert [c.args[:4] for c in mark.call_args_list] == [(1, 7, "a", True)]
        main._drop_proxy_cap_bell(1)

    def test_a_stop_the_worker_could_not_make_durable_is_still_the_caps(self, caplog):
        """A stop whose record may not survive a power cut is a stop: marked, so the reset starts it again, and
        the worker's warning is logged rather than lost."""
        proxy = {"id": 1, "definition": dict(CAPPED), "state": {"capped_at": "x", "cap_reason": "P reached 90%"}}
        answer = {"status": "stopped", "was_running": True, "durable": False, "warning": "a stopped, but maybe not"}
        with (
            caplog.at_level(logging.WARNING, logger=main.logger.name),
            patch.object(main.database, "get_proxy", new_callable=AsyncMock, return_value=proxy),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock) as mark,
            patch.object(main.database, "record_alert", new_callable=AsyncMock, return_value=None) as alert,
            patch.object(main, "_proxy_worker_call", AsyncMock(return_value=answer)),
        ):
            asyncio.run(main._stop_capped_proxy(proxy, {(7, "a")}))
        assert [c.args[:4] for c in mark.call_args_list] == [(1, 7, "a", True)]
        assert (
            alert.call_args.args[2] == "P reached 90%. CashPilot Club stopped every copy that runs through this proxy."
        )
        assert "a stopped, but maybe not" in caplog.text
        main._drop_proxy_cap_bell(1)

    def test_a_stop_warning_with_its_key_reads_in_the_readers_language(self):
        """The worker's power-cut warning carries its message key (warning_wire), so the answer the owner's
        browser gets words it in the reader's language; an older worker's plain warning passes through."""
        import contextvars

        from app import i18n

        proxy = {"id": 1, "definition": {"name": "P"}, "state": {}}
        warning = i18n.Reason("reason.tunnel.stop_not_durable", name="a", error="EIO")
        answer = {
            "status": "stopped",
            "was_running": True,
            "durable": False,
            "warning": str(warning),
            "warning_wire": i18n.wire(warning),
        }
        with (
            patch.object(main.database, "get_proxy", new_callable=AsyncMock, return_value=proxy),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock),
            patch.object(main, "_proxy_worker_call", AsyncMock(return_value=dict(answer))),
        ):

            def run():
                i18n.use("es")
                return asyncio.run(main._proxied_command(1, 7, "a", "stop"))

            out = contextvars.Context().run(run)
        assert out["warning"] == (
            "a se detuvo, pero la detención podría no sobrevivir a un corte de energía. "
            "EIO. Vuelve a detenerlo cuando el disco esté sano."
        )

    def test_a_cap_lifted_while_the_stop_ran_starts_the_copy_again(self):
        proxy = {"id": 1, "definition": dict(CAPPED), "state": {"capped_at": "x", "cap_reason": "r"}}
        lifted = {**proxy, "state": {}}
        call = AsyncMock(return_value={"status": "stopped", "was_running": True})
        with (
            patch.object(main.database, "get_proxy", new_callable=AsyncMock, return_value=lifted),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock) as mark,
            patch.object(main.database, "record_alert", new_callable=AsyncMock, return_value=None),
            patch.object(main, "_proxy_worker_call", call),
        ):
            asyncio.run(main._stop_capped_proxy(proxy, {(7, "a")}))
        assert [c.args[2] for c in call.call_args_list] == ["/api/proxied/a/1/stop", "/api/proxied/a/1/start-checked"]
        mark.assert_not_called()
        main._drop_proxy_cap_bell(1)


class _CapRig:
    """_account_proxy_traffic against an in-memory proxy, with the spawned stops awaited."""

    def __init__(self, copies, worker_call):
        self.proxy = {"id": 1, "definition": dict(CAPPED), "state": {}}
        self.copies = copies
        self.call = worker_call
        self.alerts: list[tuple] = []
        self.pushed: list[tuple] = []
        self.mark = AsyncMock()

    async def heartbeat(self, worker_id, entries):
        spawned: list = []

        async def get_proxy(_pid):
            return {**self.proxy, "state": dict(self.proxy["state"])}

        async def update_state(_pid, state):
            self.proxy["state"] = state

        async def record_alert(kind, subject, message, **_kw):
            self.alerts.append((kind, subject, message))
            return len(self.alerts) if len(self.alerts) == 1 else None

        async def push(*args):
            self.pushed.append(args)

        with (
            patch.object(main.database, "get_proxy", side_effect=get_proxy),
            patch.object(main.database, "update_proxy_state", side_effect=update_state),
            patch.object(main.database, "list_proxied_copies", new_callable=AsyncMock, return_value=self.copies),
            patch.object(main.database, "set_proxied_copy_capped", self.mark),
            patch.object(main.database, "record_alert", side_effect=record_alert),
            patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
            patch.object(main, "_proxy_worker_call", self.call),
            patch.object(main, "_push_alert", side_effect=push),
            patch.object(main, "_spawn", side_effect=spawned.append),
        ):
            await main._account_proxy_traffic(worker_id, entries)
            while spawned:
                await spawned.pop(0)


class TestCapEnforcement:
    def teardown_method(self):
        main._drop_proxy_cap_bell(1)
        main._proxy_cap_stopping.clear()
        main._proxy_cap_starting.clear()

    def test_a_failed_stop_is_tried_again_on_the_next_heartbeat(self):
        fails = {8: [HTTPException(status_code=503, detail="Worker offline")]}

        async def worker_call(worker_id, method, path, definition, **kw):
            if fails.get(worker_id):
                raise fails[worker_id].pop()
            return {}

        call = AsyncMock(side_effect=worker_call)
        rig = _CapRig(
            [{"proxy_id": 1, "worker_id": 7, "slug": "a"}, {"proxy_id": 1, "worker_id": 8, "slug": "a"}], call
        )

        async def go():
            await rig.heartbeat(7, [_entry(0, 0)])
            # Worker 7's reading crosses the cap; worker 8's copy cannot be stopped.
            await rig.heartbeat(7, [_entry(950_000_000, 0, status="exited", tunnel_status="exited")])
            assert "Could not stop yet" in rig.alerts[-1][2] and "a on worker 8" in rig.alerts[-1][2]
            assert any(a.get("kind") == "proxy_cap" for a in main._collector_alerts)
            # Worker 8 comes back and its heartbeat still reports the copy running.
            await rig.heartbeat(8, [_entry(10, 0, tid="t8", status="running", tunnel_status="running")])

        asyncio.run(go())
        stops = [(c.args[0], c.args[2]) for c in call.call_args_list]
        assert stops == [(7, "/api/proxied/a/1/stop"), (8, "/api/proxied/a/1/stop"), (8, "/api/proxied/a/1/stop")]
        assert rig.alerts[-1][2].endswith(". CashPilot Club stopped every copy that runs through this proxy.")
        assert len(rig.pushed) == 1 and rig.pushed[0][0] == "proxy_cap"

    def test_a_running_copy_with_no_record_is_stopped_too(self):
        call = AsyncMock(return_value={})
        rig = _CapRig([], call)
        rig.proxy["state"] = {"used_bytes": 950_000_000, "capped_at": "x", "cap_reason": "P reached 90%"}

        async def go():
            await rig.heartbeat(9, [_entry(5, 0, tid="t9", slug="b", status="running", tunnel_status="running")])

        asyncio.run(go())
        assert [(c.args[0], c.args[2]) for c in call.call_args_list] == [(9, "/api/proxied/b/1/stop")]

    def test_a_stopped_copy_is_left_alone(self):
        call = AsyncMock(return_value={})
        rig = _CapRig([], call)
        rig.proxy["state"] = {"used_bytes": 950_000_000, "capped_at": "x", "cap_reason": "r"}
        asyncio.run(rig.heartbeat(9, [_entry(5, 0, tid="t9", status="exited", tunnel_status="exited")]))
        assert call.call_count == 0

    def test_a_copy_a_reset_could_not_start_is_started_on_the_next_heartbeat(self):
        fails = [HTTPException(status_code=503, detail="Worker offline")]

        async def worker_call(worker_id, method, path, definition, **kw):
            if fails:
                raise fails.pop()
            return {}

        call = AsyncMock(side_effect=worker_call)
        rig = _CapRig(
            [
                {"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 1},
                {"proxy_id": 1, "worker_id": 7, "slug": "b", "stopped_by_cap": 0},
            ],
            call,
        )
        down = {"status": "exited", "tunnel_status": "exited"}

        async def go():
            # The first try fails, the copy stays the cap's, the next heartbeat tries again.
            await rig.heartbeat(7, [_entry(0, 0, **down), _entry(0, 0, tid="tb", slug="b", **down)])
            rig.mark.assert_not_called()
            await rig.heartbeat(7, [_entry(0, 0, **down), _entry(0, 0, tid="tb", slug="b", **down)])

        asyncio.run(go())
        # Only the copy the cap stopped is started; the owner's stopped copy b is left alone.
        assert [(c.args[0], c.args[2]) for c in call.call_args_list] == [
            (7, "/api/proxied/a/1/start-checked"),
            (7, "/api/proxied/a/1/start-checked"),
        ]
        assert [c.args for c in rig.mark.call_args_list] == [(1, 7, "a", False)]

    def test_a_retry_respects_the_owner_and_a_cap_that_came_back(self):
        uncapped = {"id": 1, "definition": dict(CAPPED), "state": {}}
        capped = {**uncapped, "state": {"capped_at": "x", "cap_reason": "r"}}

        def run(copies, proxies_seen):
            call = AsyncMock(return_value={})
            mark = AsyncMock()
            with (
                patch.object(main.database, "get_proxy", new_callable=AsyncMock, side_effect=proxies_seen),
                patch.object(main.database, "list_proxied_copies", new_callable=AsyncMock, return_value=copies),
                patch.object(main.database, "set_proxied_copy_capped", mark),
                patch.object(main, "_proxy_worker_call", call),
            ):
                asyncio.run(main._restart_capped_copies(1, 7, {"a"}))
            return call, mark

        # The owner started or stopped it since the heartbeat: the mark is gone, no start.
        call, mark = run([{"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 0}], [uncapped])
        assert call.call_count == 0 and mark.call_count == 0
        # The cap came back while the start ran: the mark stays for the next stop and reset.
        call, mark = run([{"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 1}], [uncapped, capped])
        assert call.call_count == 1 and mark.call_count == 0
        assert not main._proxy_cap_starting

    def test_a_reset_respects_a_cap_that_came_back(self):
        uncapped = {"id": 1, "definition": dict(CAPPED), "state": {}}
        capped = {**uncapped, "state": {"capped_at": "x", "cap_reason": "r"}}
        copies = [{"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 1}]

        def run(proxies_seen):
            call = AsyncMock(return_value={})
            mark = AsyncMock()
            with (
                patch.object(main.database, "clear_alerts", new_callable=AsyncMock),
                patch.object(main.database, "get_proxy", new_callable=AsyncMock, side_effect=proxies_seen),
                patch.object(main.database, "list_proxied_copies", new_callable=AsyncMock, return_value=copies),
                patch.object(main.database, "set_proxied_copy_capped", mark),
                patch.object(main, "_proxy_worker_call", call),
            ):
                started = asyncio.run(main._release_capped_copies(uncapped))
            return started, call, mark

        # A heartbeat capped it again before the start: nothing is started.
        started, call, mark = run([capped])
        assert started == [] and call.call_count == 0 and mark.call_count == 0
        # The cap came back while the start ran: the mark stays for the next stop and reset.
        started, call, mark = run([uncapped, capped])
        assert call.call_count == 1 and mark.call_count == 0
        assert not main._proxy_cap_starting

    @pytest.mark.parametrize("path", ["release", "restart", "stop_then_lifted"])
    def test_the_cap_lets_go_of_a_copy_its_tunnel_watchdog_holds(self, path):
        """The cap's start ran a copy whose tunnel had tripped: now the worker refuses it, and the
        cap clears its mark, so only the owner's Start brings it back."""
        uncapped = {"id": 1, "definition": dict(CAPPED), "state": {}}
        copies = [{"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 1}]
        bodies = []
        tripped = HTTPException(
            status_code=409, detail={"error": "tunnel_tripped", "message": "a was not started again by the traffic cap"}
        )

        async def worker_call(worker_id, method, path_, definition, **kw):
            if path_.endswith("/stop"):
                return {"was_running": True}
            bodies.append(kw.get("json"))
            raise tripped

        mark = AsyncMock()
        with (
            patch.object(main.database, "clear_alerts", new_callable=AsyncMock),
            patch.object(main.database, "record_alert", new_callable=AsyncMock, return_value=None),
            patch.object(main.database, "get_proxy", new_callable=AsyncMock, return_value=uncapped),
            patch.object(main.database, "list_proxied_copies", new_callable=AsyncMock, return_value=copies),
            patch.object(main.database, "set_proxied_copy_capped", mark),
            patch.object(main, "_proxy_worker_call", AsyncMock(side_effect=worker_call)),
        ):
            if path == "release":
                assert asyncio.run(main._release_capped_copies(uncapped)) == []
            elif path == "restart":
                asyncio.run(main._restart_capped_copies(1, 7, {"a"}))
            else:
                asyncio.run(main._stop_capped_proxy(uncapped, {(7, "a")}))
                main._drop_proxy_cap_bell(1)
        assert bodies and all(b.get("unless_tripped") is True for b in bodies)
        assert [c.args for c in mark.call_args_list] == [(1, 7, "a", False)]
        assert not main._proxy_cap_starting

    def test_control_an_owners_start_never_asks_the_worker_to_refuse_a_trip(self):
        call = AsyncMock(return_value={})
        proxy = {"id": 1, "definition": dict(CAPPED), "state": {}}
        with patch.object(main, "_proxy_worker_call", call):
            asyncio.run(main._start_proxied_copy(proxy, 7, "a"))
        assert "unless_tripped" not in call.call_args.kwargs["json"]

    def test_an_owner_start_rechecks_the_cap_once_it_holds_the_copy(self):
        uncapped = {"id": 1, "definition": dict(CAPPED), "state": {}}
        capped = {**uncapped, "state": {"capped_at": "x", "cap_reason": "P reached its cap"}}
        call = AsyncMock(return_value={})
        with (
            patch.object(main, "_proxy_or_404", new_callable=AsyncMock, side_effect=[uncapped, capped]),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock) as mark,
            patch.object(main, "_proxy_worker_call", call),
            pytest.raises(HTTPException) as exc,
        ):
            asyncio.run(main.api_proxied_copy_command(1, 7, "a", "start", {}))
        assert exc.value.status_code == 409 and exc.value.detail == "P reached its cap"
        call.assert_not_called()
        mark.assert_not_called()

    def test_a_cap_stop_waits_for_an_owner_command_on_the_same_copy(self):
        proxy = {"id": 1, "definition": dict(CAPPED), "state": {"capped_at": "x", "cap_reason": "r"}}
        order: list[str] = []

        async def worker_call(worker_id, method, path, definition, **kw):
            order.append(path)
            return {"was_running": True}

        async def go():
            lock = main._proxy_copy_lock(1, 7, "a")
            await lock.acquire()
            stop = asyncio.create_task(main._stop_capped_proxy(proxy, {(7, "a")}))
            await asyncio.sleep(0.05)
            order.append("owner done")
            lock.release()
            await stop

        with (
            patch.object(main.database, "get_proxy", new_callable=AsyncMock, return_value=proxy),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock),
            patch.object(main.database, "record_alert", new_callable=AsyncMock, return_value=None),
            patch.object(main, "_proxy_worker_call", AsyncMock(side_effect=worker_call)),
        ):
            asyncio.run(go())
        assert order == ["owner done", "/api/proxied/a/1/stop"]
        main._drop_proxy_cap_bell(1)

    def test_a_reset_skips_a_copy_whose_start_is_already_on_its_way(self):
        proxy = {"id": 1, "definition": dict(CAPPED), "state": {}}
        call = AsyncMock(return_value={})
        main._proxy_cap_starting.add((1, 7, "a"))
        with (
            patch.object(main.database, "clear_alerts", new_callable=AsyncMock),
            patch.object(
                main.database,
                "list_proxied_copies",
                new_callable=AsyncMock,
                return_value=[{"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 1}],
            ),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock),
            patch.object(main, "_proxy_worker_call", call),
        ):
            assert asyncio.run(main._release_capped_copies(proxy)) == []
        assert call.call_count == 0

    def test_a_copy_the_cap_stopped_stays_down_while_the_cap_holds(self):
        call = AsyncMock(return_value={})
        rig = _CapRig([{"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 1}], call)
        rig.proxy["state"] = {"used_bytes": 950_000_000, "capped_at": "x", "cap_reason": "r"}
        asyncio.run(rig.heartbeat(7, [_entry(0, 0, status="exited", tunnel_status="exited")]))
        assert call.call_count == 0

    def test_a_running_copy_the_cap_stopped_is_not_started_again(self):
        call = AsyncMock(return_value={})
        rig = _CapRig([{"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 1}], call)
        asyncio.run(rig.heartbeat(7, [_entry(0, 0, status="running", tunnel_status="running")]))
        assert call.call_count == 0

    def test_the_bell_keeps_a_cap_that_still_holds_after_a_restart(self):
        capped = {"id": 3, "definition": {"name": "Oxy"}, "state": {"capped_at": "x", "cap_reason": "Oxy reached 90%"}}
        free = {"id": 4, "definition": {"name": "Free"}, "state": {}}
        with (
            patch.object(main.database, "list_alerts", new_callable=AsyncMock, return_value=[]),
            patch.object(main.database, "list_proxies", new_callable=AsyncMock, return_value=[capped, free]),
        ):
            asyncio.run(main._warm_collector_alerts())
        caps = [a for a in main._collector_alerts if a.get("kind") == "proxy_cap"]
        assert caps == [
            {
                "kind": "proxy_cap",
                "platform": "Oxy",
                "proxy_id": 3,
                "error": "Oxy reached 90%. CashPilot Club stopped every copy that runs through this proxy.",
            }
        ]
        main._drop_proxy_cap_bell(3)
        assert not [a for a in main._collector_alerts if a.get("kind") == "proxy_cap"]


# ---------------------------------------------------------------------------
# Egress: proxied copies live on the proxy's exit IP, not the box's
# ---------------------------------------------------------------------------


def _worker(wid, own_ip, running=(), proxied=()):
    return {
        "id": wid,
        "name": f"w{wid}",
        "containers": [{"slug": s, "status": "running"} for s in running],
        "system_info": {"egress_ip": own_ip, "proxied": list(proxied)},
    }


def _copy(slug, proxy_id, ip, status="running"):
    return {"slug": slug, "proxy_id": proxy_id, "exit_ip": ip, "status": status}


class TestEgress:
    def test_a_proxied_copy_is_not_a_copy_on_the_box(self):
        w = _worker(1, "203.0.113.200", running=["honeygain"], proxied=[_copy("earnapp", 2, "93.184.215.14")])
        assert egress.running_slugs(w) == {"honeygain"}

    def test_groups_by_the_proxy_exit_and_keeps_the_invariants(self):
        workers = [
            _worker(1, "203.0.113.200", proxied=[_copy("a", 2, "93.184.215.14"), _copy("b", 3, "10.1.2.3")]),
            _worker(2, "203.0.113.201", proxied=[_copy("a", 2, "93.184.215.14"), _copy("c", 4, None)]),
            _worker(3, "203.0.113.202", proxied=[_copy("d", 5, "93.184.215.99"), _copy("e", 2, "1.1.1.1", "exited")]),
        ]
        groups = proxies.proxy_exits(workers, rotating_ids={5})
        known = [g for g in groups if g["known"]]
        assert [(g["exit_ip"], len(g["members"]), g["shared"]) for g in known] == [("93.184.215.14", 2, True)]
        rotating = [g for g in groups if g.get("rotating")]
        assert [m["slug"] for m in rotating[0]["members"]] == ["d"]
        unknown = [g for g in groups if not g["known"] and not g.get("rotating")]
        assert sorted(m["slug"] for m in unknown[0]["members"]) == ["b", "c"]
        assert unknown[0]["shared"] is False

    def test_same_exit_finds_boxes_and_copies_but_never_on_an_unknown_exit(self):
        workers = [
            _worker(1, "93.184.215.14", running=["a"]),
            _worker(2, "203.0.113.201", proxied=[_copy("a", 2, "93.184.215.14"), _copy("a", 3, "192.168.1.5")]),
            # Undetected box egress: never "the same" as anything.
            _worker(3, None, running=["a"]),
        ]
        found = proxies.same_exit_copies(workers, "a", "93.184.215.14")
        assert found == ["w1 (its own connection)", "w2 (through proxy 2)"]
        assert proxies.same_exit_copies(workers, "a", None) == []
        assert proxies.same_exit_copies(workers, "a", "192.168.1.5") == []

    def test_a_redeployed_copy_does_not_match_itself(self):
        workers = [_worker(2, "203.0.113.201", proxied=[_copy("a", 2, "93.184.215.14")])]
        assert proxies.same_exit_copies(workers, "a", "93.184.215.14", itself=(2, 2)) == []
        assert proxies.same_exit_copies(workers, "a", "93.184.215.14", itself=(3, 2)) == ["w2 (through proxy 2)"]

    def test_same_exit_sources_say_which_box_and_which_way(self):
        workers = [
            _worker(1, "93.184.215.14", running=["a"]),
            _worker(2, "93.184.215.99", proxied=[_copy("a", 2, "93.184.215.14")]),
        ]
        assert proxies.same_exit_sources(workers, "a", "93.184.215.14") == [
            {"worker_id": 1, "worker_name": "w1", "proxy_id": None},
            {"worker_id": 2, "worker_name": "w2", "proxy_id": 2},
        ]
        assert proxies.same_exit_sources(workers, "a", "10.0.0.1") == []

    def test_lines_on_keeps_every_box_behind_one_ip(self):
        """Two boxes behind one connection: both are named, neither replaces the other."""
        workers = [
            _worker(1, "93.184.215.14"),
            _worker(2, "93.184.215.14"),
            _worker(3, None),
            _worker(4, "93.184.215.99"),
        ]
        assert [line["worker_name"] for line in proxies.lines_on(workers, "93.184.215.14")] == ["w1", "w2"]
        assert proxies.lines_on(workers, None) == []
        assert proxies.lines_on(workers, "192.168.1.5") == []

    def test_an_exit_group_names_its_box_lines_and_a_service_that_leaves_twice(self):
        workers = [
            # The proxy exits from w1's own line, and w1 runs "a" there directly.
            _worker(1, "93.184.215.14", running=["a"]),
            _worker(2, "93.184.215.99", proxied=[_copy("a", 2, "93.184.215.14"), _copy("b", 2, "93.184.215.14")]),
            # A second box behind the same line, which runs "b" only through the proxy elsewhere.
            _worker(3, "93.184.215.14"),
        ]
        (group,) = [g for g in proxies.proxy_exits(workers) if g["known"]]
        assert [line["worker_name"] for line in group["lines"]] == ["w1", "w3"]
        assert [c["slug"] for c in group["clashes"]] == ["a"]
        assert [s["proxy_id"] for s in group["clashes"][0]["sources"]] == [None, 2]

    def test_no_clash_when_every_service_leaves_once(self):
        workers = [
            _worker(2, "93.184.215.99", proxied=[_copy("a", 2, "93.184.215.14"), _copy("b", 2, "93.184.215.14")])
        ]
        (group,) = [g for g in proxies.proxy_exits(workers) if g["known"]]
        assert group["clashes"] == [] and group["lines"] == []


# ---------------------------------------------------------------------------
# Storage and routes, against a real database
# ---------------------------------------------------------------------------


@pytest.fixture
def db(tmp_path):
    with (
        patch.object(database, "DB_DIR", tmp_path),
        patch.object(database, "DB_PATH", tmp_path / "cashpilot.db"),
    ):
        yield tmp_path


def _run(fn):
    async def go():
        await database.init_db()
        try:
            return await fn()
        finally:
            await database.close_shared()

    return asyncio.run(go())


# The concurrency tests below step two tasks through gates. A regression that
# skips the step a gate waits for must fail the test, not hang the suite.
WAIT = 5


async def _within(aw, what: str):
    """Await ``aw`` for at most WAIT seconds, failing with ``what`` never happened."""
    try:
        return await asyncio.wait_for(aw, WAIT)
    except TimeoutError:
        raise AssertionError(f"waited {WAIT}s for {what}") from None


async def _settle(gates, tasks):
    """Open every gate, then cancel and await any task still running, so none outlives its test."""
    for gate in gates:
        gate.set()
    for task in tasks:
        task.cancel()
    await asyncio.gather(*tasks, return_exceptions=True)


class _Req:
    def __init__(self, body):
        self._body = body
        self.url = MagicMock(path="/api/proxies")

    async def json(self):
        return self._body


class TestStorageAndRoutes:
    def test_secrets_never_reach_the_database_file_in_plaintext(self, db):
        async def go():
            await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})

        _run(go)
        blobs = b"".join(p.read_bytes() for p in db.iterdir() if p.name.startswith("cashpilot.db"))
        assert b"proxies" in blobs, "the table is not in the file, so the check below proves nothing"
        assert PASSWORD.encode() not in blobs and USERNAME.encode() not in blobs

    def test_create_and_list_return_no_secret(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})
            with patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]):
                listed = await main.api_list_proxies(MagicMock(), {})
            stored = await database.get_proxy(created["id"])
            return created, listed, stored

        created, listed, stored = _run(go)
        text = json.dumps([created, listed])
        assert PASSWORD not in text and USERNAME not in text
        assert stored["definition"]["password"] == PASSWORD

    def test_a_proxy_with_copies_is_not_deleted(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            await database.save_proxied_copy(created["id"], 7, "honeygain")
            with pytest.raises(HTTPException) as err:
                await main.api_delete_proxy(created["id"], {})
            return err.value.status_code

        assert _run(go) == 409

    def test_a_copy_needs_a_deployment_on_that_worker(self, db):
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                pytest.raises(HTTPException) as err,
            ):
                await main.api_add_proxied_copy(
                    None, created["id"], main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {}
                )
            return err.value.status_code

        assert _run(go) == 409

    def test_an_old_worker_is_refused(self, db):
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"instances"}),
                pytest.raises(HTTPException) as err,
            ):
                await main.api_add_proxied_copy(
                    None, created["id"], main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {}
                )
            return err.value.status_code, err.value.detail

        status, detail = _run(go)
        assert status == 409 and "too old" in detail

    def test_the_identity_ledger_row_is_written_under_the_copys_lock(self, db):
        """The add path's ledger write is ordered with its deploy (issue #740)."""
        svc = {
            "slug": "honeygain",
            "name": "Honeygain",
            "status": "active",
            "docker": {"image": "honeygain/honeygain:1", "env": [{"key": "DEVICE", "default": "cp-{hostname}"}]},
        }
        recorded = {"image": "honeygain/honeygain:1", "env": {"DEVICE": "cp-box", "EMAIL": "a@b"}, "ports": {}}
        call = AsyncMock(return_value={"status": "deployed", "exit": {"ip": "93.184.215.14", "country": "ES"}})
        held: list[bool] = []

        async def record(slug, worker_id, values, **kwargs):
            pid = int(next(iter(values))[1:])
            held.append(main._proxy_copy_lock(pid, worker_id, slug).locked())

        async def go():
            created = await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})
            await database.save_deployment("honeygain", "c1", spec=recorded, worker_id=7)
            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                patch.object(main, "_proxy_to_worker", call),
                patch.object(main.database, "record_identities", record),
            ):
                await main.api_add_proxied_copy(
                    None, created["id"], main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {}
                )

        _run(go)
        assert held == [True]

    def test_a_copy_is_sent_from_the_recorded_spec_without_host_settings(self, db):
        svc = {
            "slug": "honeygain",
            "name": "Honeygain",
            "status": "active",
            "docker": {"image": "honeygain/honeygain:1", "env": [{"key": "DEVICE", "default": "cp-{hostname}"}]},
        }
        recorded = {"image": "honeygain/honeygain:1", "env": {"DEVICE": "cp-box", "EMAIL": "a@b"}, "ports": {}}
        call = AsyncMock(return_value={"status": "deployed", "exit": {"ip": "93.184.215.14", "country": "ES"}})

        async def go():
            created = await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})
            await database.save_deployment("honeygain", "c1", spec=recorded, worker_id=7)
            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                patch.object(main, "_proxy_to_worker", call),
            ):
                result = await main.api_add_proxied_copy(
                    None, created["id"], main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {}
                )
            return created["id"], result, await database.list_proxied_copies()

        pid, result, copies = _run(go)
        worker_id, method, path = call.call_args.args
        sent = call.call_args.kwargs["json"]
        assert (worker_id, method, path) == (7, "POST", f"/api/proxied/honeygain/{pid}/deploy")
        assert sent["earner"]["env"] == {"DEVICE": "cp-box-p" + str(pid), "EMAIL": "a@b"}
        assert "ports" not in sent["earner"]
        assert sent["proxy"]["password"] == PASSWORD
        assert result["exit_ip"] == "93.184.215.14" and PASSWORD not in json.dumps(result)
        assert copies == [
            {
                "proxy_id": pid,
                "worker_id": 7,
                "slug": "honeygain",
                "stopped_by_cap": 0,
                "removing_since": None,
                "rename_pending": 0,
                "acknowledged": [],
                "runs_alone": 0,
                "created_at": copies[0]["created_at"],
            }
        ]

    @pytest.mark.parametrize("status", [409, 503, 504])
    def test_adding_a_renamed_copy_again_keeps_it_marked_until_the_worker_rebuilds_it(self, db, status):
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}
        recorded = {"image": "x", "env": {"EMAIL": "a@b"}}
        failing = AsyncMock(side_effect=HTTPException(status_code=status, detail="busy"))
        working = AsyncMock(return_value={"status": "deployed", "exit": {}})

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            await database.save_deployment("honeygain", "c1", spec=recorded, worker_id=7)
            await database.save_proxied_copy(pid, 7, "honeygain")
            await database.set_proxied_copy_rename_pending(pid, 7, "honeygain", True)
            marks = []
            for call in (failing, working):
                with (
                    patch.object(main.catalog, "get_service", return_value=svc),
                    patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                    patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                    patch.object(main.database, "get_deployment_spec", new_callable=AsyncMock, return_value=recorded),
                    patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                    patch.object(main, "_proxy_to_worker", call),
                    pytest.raises(HTTPException) if call is failing else contextlib.nullcontext(),
                ):
                    await main.api_add_proxied_copy(None, pid, main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {})
                marks.append([c["rename_pending"] for c in await database.list_proxied_copies(pid)])
            return marks

        assert _run(go) == [[1], [0]], "a failed rebuild left it on the old name, so it stays offered for a retry"

    def test_adding_a_copy_never_clears_the_mark_a_newer_rename_set(self, db):
        """The add reads the record, a confirmed rename saves a newer one and marks the copy, then the add finishes.

        The copy was built from the older record, so it still has the old
        device name: the rename's mark must stay, or the copy drops off the
        retry list on the wrong name.
        """
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}
        old = {"image": "x", "env": {"DEVICE": "cashpilot"}}
        new = {"image": "x", "env": {"DEVICE": "cashpilot-box"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            await database.save_deployment("honeygain", "c1", spec=old, worker_id=7)

            async def rename_lands(*args, **kwargs):
                await database.save_deployment("honeygain", "c1", spec=new, worker_id=7)
                await database.set_proxied_copy_rename_pending(pid, 7, "honeygain", True)
                return {"status": "deployed", "exit": {}}

            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                patch.object(main, "_proxy_to_worker", side_effect=rename_lands),
            ):
                await main.api_add_proxied_copy(None, pid, main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {})
            return [c["rename_pending"] for c in await database.list_proxied_copies(pid)]

        assert _run(go) == [1], "built from the older record, so it is still on the old name"

    def test_retrying_a_rename_never_clears_the_mark_a_newer_rename_set(self, db):
        """The retry of the pending copies reads the record; a second rename saves a newer one meanwhile."""
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}
        old = {"image": "x", "env": {"DEVICE": "cashpilot-a"}}
        new = {"image": "x", "env": {"DEVICE": "cashpilot-b"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            await database.save_deployment("honeygain", "c1", spec=old, worker_id=7)
            await database.save_proxied_copy(pid, 7, "honeygain")
            await database.set_proxied_copy_rename_pending(pid, 7, "honeygain", True)
            worker = {
                "id": 7,
                "status": "online",
                "system_info": json.dumps(
                    {
                        "docker_available": True,
                        "features": ["proxy_tunnel", "proxied_if_running"],
                        "proxied": [{"proxy_id": pid, "slug": "honeygain", "held": False, "status": "running"}],
                    }
                ),
            }

            async def rename_lands(*args, **kwargs):
                await database.save_deployment("honeygain", "c1", spec=new, worker_id=7)
                await database.set_proxied_copy_rename_pending(pid, 7, "honeygain", True)
                return {"status": "deployed"}

            with (
                patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value=worker),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxied_if_running"}),
                patch.object(main, "_proxy_worker_call", side_effect=rename_lands),
            ):
                notes = await main._refresh_proxied_copies(
                    "honeygain", 7, svc, svc["docker"], old, pending_only=True, expected={f"p{pid}": "a" * 64}
                )
            return notes, [c["rename_pending"] for c in await database.list_proxied_copies(pid)]

        notes, marks = _run(go)
        assert notes == [] and marks == [1], "rebuilt from the older record, so it is still on the old name"

    def test_retrying_a_rename_skips_a_copy_a_routed_deploy_made_the_service_meanwhile(self, db):
        """The retry picks copy B; a routed deploy through B's proxy lands before the retry takes B's lock.

        B is the service's own routed earner now, built from the service's own
        ids: rebuilding it as a copy would put the copy's ids over them.
        """
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}
        old = {"image": "x", "env": {"DEVICE": "cashpilot-a"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            await database.save_deployment("honeygain", "c1", spec=old, worker_id=7)
            await database.save_proxied_copy(pid, 7, "honeygain")
            await database.set_proxied_copy_rename_pending(pid, 7, "honeygain", True)
            worker = {
                "id": 7,
                "status": "online",
                "system_info": json.dumps(
                    {
                        "docker_available": True,
                        "features": ["proxy_tunnel", "proxied_if_running"],
                        "proxied": [{"proxy_id": pid, "slug": "honeygain", "held": False, "status": "running"}],
                    }
                ),
            }
            real_earner = main._proxied_earner

            async def routed_lands(*args, **kwargs):
                # Before the retry takes the copy's lock: the routed deploy saves its record.
                routed = {**old, "route": {"proxy_id": pid}}
                await database.save_deployment("honeygain", "c1", spec=routed, worker_id=7)
                return await real_earner(*args, **kwargs)

            call = AsyncMock(return_value={"status": "deployed"})
            with (
                patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value=worker),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxied_if_running"}),
                patch.object(main, "_proxied_earner", side_effect=routed_lands),
                patch.object(main, "_proxy_worker_call", call),
            ):
                notes = await main._refresh_proxied_copies("honeygain", 7, svc, svc["docker"], old, pending_only=True)
            return notes, call.await_count

        notes, sent = _run(go)
        assert sent == 0, "the service's routed earner is never rebuilt as a copy"
        assert notes == []

    def test_the_checked_clear_follows_the_record_the_copy_was_built_from(self, db):
        spec = {"image": "x", "env": {"DEVICE": "cashpilot-a"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            wid = await database.upsert_worker(
                "box7", containers=json.dumps([{"slug": "honeygain", "container_id": "abcdef123456"}])
            )
            await database.save_proxied_copy(pid, wid, "honeygain")
            results = []
            # No record at all: nothing says the copy has the current names, and
            # nothing could rebuild it, so the mark stays as it was.
            await database.set_proxied_copy_rename_pending(pid, wid, "honeygain", True)
            results.append(await database.settle_proxied_copy_rename_pending(pid, wid, "honeygain", spec))
            results.append([c["rename_pending"] for c in await database.list_proxied_copies(pid)])
            # A record made before per-worker records, for the container this
            # worker runs: the fleet-wide row counts.
            await database.save_deployment("honeygain", "abcdef1234567890", spec=spec)
            results.append(await database.settle_proxied_copy_rename_pending(pid, wid, "honeygain", spec))
            # The worker's own record wins over the fleet-wide one.
            await database.set_proxied_copy_rename_pending(pid, wid, "honeygain", True)
            await database.save_deployment("honeygain", "c1", spec={**spec, "env": {"DEVICE": "b"}}, worker_id=wid)
            results.append(await database.settle_proxied_copy_rename_pending(pid, wid, "honeygain", spec))
            results.append([c["rename_pending"] for c in await database.list_proxied_copies(pid)])
            return results

        assert _run(go) == [False, [1], True, False, [1]]

    def test_another_workers_deploy_does_not_mark_a_legacy_workers_copy(self, db):
        """A worker with only the fleet-wide record adds a copy; another worker deploys the slug meanwhile.

        That deploy overwrites the fleet-wide row, so this worker has no record
        any more. The copy runs on its original's current names, and no retry
        could rebuild it, so it must not be marked.
        """
        legacy = {"image": "x", "env": {"DEVICE": "cashpilot-7"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            w7 = await database.upsert_worker(
                "box7", containers=json.dumps([{"slug": "honeygain", "container_id": "abcdef123456"}])
            )
            await database.save_deployment("honeygain", "abcdef1234567890", spec=legacy)
            await database.save_proxied_copy(pid, w7, "honeygain")
            recorded = await database.get_deployment_spec("honeygain", worker_id=w7)
            assert recorded == legacy
            # Worker 8 deploys during the add's own deploy.
            await database.save_deployment("honeygain", "999999999999aaaa", spec={"image": "x"}, worker_id=w7 + 1)
            cleared = await database.settle_proxied_copy_rename_pending(pid, w7, "honeygain", recorded)
            return cleared, [c["rename_pending"] for c in await database.list_proxied_copies(pid)]

        assert _run(go) == (False, [0])

    def test_a_copy_built_from_an_outdated_record_is_marked_even_if_no_rename_marked_it(self, db):
        """The mismatch itself proves the copy is on an old device name, whoever changed the record."""
        old = {"image": "x", "env": {"DEVICE": "cashpilot"}}
        new = {"image": "x", "env": {"DEVICE": "cashpilot-box"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            await database.save_proxied_copy(pid, 7, "honeygain")
            await database.save_deployment("honeygain", "c1", spec=new, worker_id=7)
            cleared = await database.settle_proxied_copy_rename_pending(pid, 7, "honeygain", old)
            return cleared, [c["rename_pending"] for c in await database.list_proxied_copies(pid)]

        assert _run(go) == (False, [1])

    def test_a_new_copy_added_across_a_rename_is_offered_for_rename(self, db):
        """The add reads the record, then a rename saves a newer one before the copy row exists.

        The rename's refresh saw no copy to mark, and the add deploys the
        older record, so the copy is on the old name: it must be marked.
        """
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}
        old = {"image": "x", "env": {"DEVICE": "cashpilot"}}
        new = {"image": "x", "env": {"DEVICE": "cashpilot-box"}}
        deploy = AsyncMock(return_value={"status": "deployed", "exit": {}})

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            await database.save_deployment("honeygain", "c1", spec=old, worker_id=7)
            real_get_proxy = database.get_proxy
            reads = []

            async def get_proxy(proxy_id):
                reads.append(proxy_id)
                if len(reads) == 2:  # the read under the proxy's lock, before the copy row
                    assert await database.list_proxied_copies(pid) == []
                    await database.save_deployment("honeygain", "c1", spec=new, worker_id=7)
                return await real_get_proxy(proxy_id)

            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                patch.object(main.database, "get_proxy", side_effect=get_proxy),
                patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                patch.object(main, "_proxy_to_worker", deploy),
            ):
                await main.api_add_proxied_copy(None, pid, main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {})
            return [c["rename_pending"] for c in await database.list_proxied_copies(pid)]

        marks = _run(go)
        assert deploy.call_args.kwargs["json"]["earner"]["env"]["DEVICE"] == "cashpilot", "the old name"
        assert marks == [1], "deployed from the older record, so it is on the old name"

    def test_a_stale_add_cannot_land_between_a_rename_rebuild_and_its_clear(self, db):
        """A rename's rebuild and an add of the same copy, the add built from the record before the rename.

        Whichever deploy reaches the worker last decides the copy's name, so
        its mark must come from that same deploy: the add waits for the
        rebuild's lock, and a copy left on the old name stays marked.
        """
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}
        old = {"image": "x", "env": {"DEVICE": "cashpilot"}}
        new = {"image": "x", "env": {"DEVICE": "cashpilot-box"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            await database.save_deployment("honeygain", "c1", spec=new, worker_id=7)
            await database.save_proxied_copy(pid, 7, "honeygain")
            worker = {
                "id": 7,
                "status": "online",
                "system_info": json.dumps(
                    {
                        "docker_available": True,
                        "features": ["proxy_tunnel", "proxied_if_running"],
                        "proxied": [{"proxy_id": pid, "slug": "honeygain", "held": False, "status": "running"}],
                    }
                ),
            }
            running: list[str] = []  # the device name each deploy left on the worker, in order
            in_rebuild = asyncio.Event()
            release = asyncio.Event()

            add_waiting = asyncio.Event()
            real_lock = main._proxy_copy_lock

            def copy_lock(proxy_id, worker_id, slug):
                lock = real_lock(proxy_id, worker_id, slug)
                if in_rebuild.is_set():
                    assert lock.locked(), "the rebuild must still hold the copy lock"
                    add_waiting.set()
                return lock

            async def worker_call(worker_id, method, path, definition, *, json=None, timeout=30):
                running.append(json["earner"]["env"]["DEVICE"])
                if json.get("only_if_running"):
                    assert json["expected_container"] == "a" * 64
                    in_rebuild.set()
                    await release.wait()
                else:
                    assert json["expected_container"] == "b" * 64
                return {"status": "deployed", "exit": {}}

            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(
                    main,
                    "_worker_features",
                    new_callable=AsyncMock,
                    return_value={"proxy_tunnel", "proxied_if_running"},
                ),
                patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value=worker),
                patch.object(main.database, "get_deployment_spec", new_callable=AsyncMock, return_value=old),
                patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                patch.object(main, "_proxy_worker_call", side_effect=worker_call),
                patch.object(main, "_proxy_copy_lock", side_effect=copy_lock),
            ):
                tasks = [
                    asyncio.create_task(
                        main._refresh_proxied_copies(
                            "honeygain", 7, svc, svc["docker"], new, expected={f"p{pid}": "a" * 64}
                        )
                    )
                ]
                try:
                    await _within(in_rebuild.wait(), "the rebuild to reach the worker")
                    add = asyncio.create_task(
                        main.api_add_proxied_copy(
                            None,
                            pid,
                            main.ProxyCopyRequest(
                                worker_id=7, slug="honeygain", expected_containers={f"p{pid}": "b" * 64}
                            ),
                            {},
                        )
                    )
                    tasks.append(add)
                    await _within(add_waiting.wait(), "the add to request the copy lock")
                    release.set()
                    await _within(asyncio.gather(*tasks), "the rebuild and the add to finish")
                finally:
                    await _settle([release], tasks)
            return running, [c["rename_pending"] for c in await database.list_proxied_copies(pid)]

        running, marks = _run(go)
        assert len(running) == 2 and not running[-1].startswith("cashpilot-box"), running
        assert marks == [1], "the copy runs under the old device name, so it must stay offered for rename"

    def test_a_rename_rebuild_clears_its_mark_before_a_stale_add_can_deploy(self, db):
        """As above, with the rebuild's clear held back until the add has settled, if the add can get that far.

        The rebuild clears its mark while it still holds the copy's lock, so
        the stale add can neither deploy nor set its mark in between. A clear
        made after the lock is released would land last and hide the old name.
        """
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}
        old = {"image": "x", "env": {"DEVICE": "cashpilot"}}
        new = {"image": "x", "env": {"DEVICE": "cashpilot-box"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            await database.save_deployment("honeygain", "c1", spec=new, worker_id=7)
            await database.save_proxied_copy(pid, 7, "honeygain")
            worker = {
                "id": 7,
                "status": "online",
                "system_info": json.dumps(
                    {
                        "docker_available": True,
                        "features": ["proxy_tunnel", "proxied_if_running"],
                        "proxied": [{"proxy_id": pid, "slug": "honeygain", "held": False, "status": "running"}],
                    }
                ),
            }
            running: list[str] = []
            in_rebuild = asyncio.Event()
            release = asyncio.Event()
            add_settled = asyncio.Event()
            real_settle = database.settle_proxied_copy_rename_pending

            add_waiting = asyncio.Event()
            real_lock = main._proxy_copy_lock

            def copy_lock(proxy_id, worker_id, slug):
                lock = real_lock(proxy_id, worker_id, slug)
                if in_rebuild.is_set():
                    assert lock.locked(), "the rebuild must still hold the copy lock"
                    add_waiting.set()
                return lock

            async def worker_call(worker_id, method, path, definition, *, json=None, timeout=30):
                running.append(json["earner"]["env"]["DEVICE"])
                if json.get("only_if_running"):
                    assert json["expected_container"] == "a" * 64
                    in_rebuild.set()
                    await release.wait()
                else:
                    assert json["expected_container"] == "b" * 64
                return {"status": "deployed", "exit": {}}

            async def settle(proxy_id, worker_id, slug, built_from):
                if built_from == new:
                    with contextlib.suppress(TimeoutError):
                        await asyncio.wait_for(add_settled.wait(), 0.5)
                    return await real_settle(proxy_id, worker_id, slug, built_from)
                try:
                    return await real_settle(proxy_id, worker_id, slug, built_from)
                finally:
                    add_settled.set()

            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(
                    main,
                    "_worker_features",
                    new_callable=AsyncMock,
                    return_value={"proxy_tunnel", "proxied_if_running"},
                ),
                patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value=worker),
                patch.object(main.database, "get_deployment_spec", new_callable=AsyncMock, return_value=old),
                patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                patch.object(main.database, "settle_proxied_copy_rename_pending", side_effect=settle),
                patch.object(main, "_proxy_worker_call", side_effect=worker_call),
                patch.object(main, "_proxy_copy_lock", side_effect=copy_lock),
            ):
                tasks = [
                    asyncio.create_task(
                        main._refresh_proxied_copies(
                            "honeygain", 7, svc, svc["docker"], new, expected={f"p{pid}": "a" * 64}
                        )
                    )
                ]
                try:
                    await _within(in_rebuild.wait(), "the rebuild to reach the worker")
                    tasks.append(
                        asyncio.create_task(
                            main.api_add_proxied_copy(
                                None,
                                pid,
                                main.ProxyCopyRequest(
                                    worker_id=7, slug="honeygain", expected_containers={f"p{pid}": "b" * 64}
                                ),
                                {},
                            )
                        )
                    )
                    await _within(add_waiting.wait(), "the add to request the copy lock")
                    release.set()
                    await _within(asyncio.gather(*tasks), "the rebuild and the add to finish")
                finally:
                    await _settle([release, add_settled], tasks)
            return running, [c["rename_pending"] for c in await database.list_proxied_copies(pid)]

        running, marks = _run(go)
        assert running == ["cashpilot-box", "cashpilot"], running
        assert marks == [1], "the stale add deployed last, so its mark must be the one that stays"

    def test_an_add_waiting_behind_a_removal_does_not_deploy_the_removed_copy(self, db):
        """The owner removes a copy and adds it again while the worker is still removing it.

        The add waits for the removal's lock. Once the removal has dropped the
        record, the add must not deploy a copy nobody could list or remove.
        """
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}
        spec = {"image": "x", "env": {"DEVICE": "cashpilot"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]
            await database.save_deployment("honeygain", "c1", spec=spec, worker_id=7)
            await database.save_proxied_copy(pid, 7, "honeygain")
            calls: list[str] = []
            in_delete = asyncio.Event()
            release = asyncio.Event()
            saved = asyncio.Event()
            real_save = database.save_proxied_copy

            async def save(*args, **kwargs):
                await real_save(*args, **kwargs)
                saved.set()  # the add goes on to queue on the copy's lock without yielding

            async def worker_call(worker_id, method, path, definition, *, json=None, timeout=30):
                calls.append(method)
                if method == "DELETE":
                    in_delete.set()
                    await release.wait()
                    calls.append("DELETE-done")
                    return {"status": "removed", "containers": []}
                return {"status": "deployed", "exit": {}}

            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value={"id": 7}),
                patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                patch.object(main.database, "save_proxied_copy", side_effect=save),
                patch.object(main, "_proxy_worker_call", side_effect=worker_call),
            ):
                tasks = [asyncio.create_task(main.api_remove_proxied_copy(pid, 7, "honeygain", {}))]
                try:
                    await _within(in_delete.wait(), "the removal to reach the worker")
                    tasks.append(
                        asyncio.create_task(
                            main.api_add_proxied_copy(
                                None, pid, main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {}
                            )
                        )
                    )
                    await _within(saved.wait(), "the add to save its record")
                    release.set()
                    results = await _within(
                        asyncio.gather(*tasks, return_exceptions=True), "the removal and the add to finish"
                    )
                finally:
                    await _settle([release], tasks)
            return calls, results, await database.list_proxied_copies(pid)

        calls, (removed, added), rows = _run(go)
        assert removed["status"] == "removed"
        assert isinstance(added, HTTPException) and added.status_code == 409, added
        assert calls == ["DELETE", "DELETE-done"], "the removed copy must not be deployed again"
        assert rows == []

    @pytest.mark.parametrize("change", ["capped", "removing", "edited"])
    def test_an_add_waiting_on_the_copy_lock_sees_what_changed_meanwhile(self, db, change):
        """The add queues on the copy's lock while a cap stop, a removal or an edit lands.

        capped: no copy past the cap, and a new copy's record goes with the refusal.
        removing: a removal that timed out keeps its row marked; the add must not
        deploy a copy the next heartbeat deletes. edited: the copy gets the new
        proxy definition, never the one read before the wait.
        """
        svc = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "x"}}
        spec = {"image": "x", "env": {"DEVICE": "cashpilot"}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks(password="OLDPASS")), {})
            pid = created["id"]
            await database.save_deployment("honeygain", "c1", spec=spec, worker_id=7)
            sent: list[dict] = []
            saved = asyncio.Event()
            real_save = database.save_proxied_copy

            async def save(*args, **kwargs):
                await real_save(*args, **kwargs)
                saved.set()

            async def worker_call(worker_id, method, path, definition, *, json=None, timeout=30):
                sent.append(json or {})
                return {"status": "deployed", "exit": {}}

            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value={"id": 7}),
                patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                patch.object(main.database, "save_proxied_copy", side_effect=save),
                patch.object(main, "_proxy_worker_call", side_effect=worker_call),
            ):
                lock = main._proxy_copy_lock(pid, 7, "honeygain")
                await lock.acquire()
                held = True
                add = asyncio.create_task(
                    main.api_add_proxied_copy(None, pid, main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {})
                )
                try:
                    await _within(saved.wait(), "the add to save its record")
                    if change == "capped":
                        await database.update_proxy_state(
                            pid, {"capped_at": "2026-11-14T00:00:00+00:00", "cap_reason": "cap"}
                        )
                    elif change == "removing":
                        await database.set_proxied_copy_removing(pid, 7, "honeygain", True)
                    else:
                        proxy = await database.get_proxy(pid)
                        await database.update_proxy_definition(pid, {**proxy["definition"], "password": "NEWPASS"})
                    lock.release()
                    held = False
                    result = await _within(asyncio.gather(add, return_exceptions=True), "the add to finish")
                finally:
                    await _settle([], [add])
                    if held:
                        lock.release()
            return sent, result[0], await database.list_proxied_copies(pid)

        sent, added, rows = _run(go)
        if change == "edited":
            assert added["status"] == "deployed"
            assert [s["proxy"].get("password") for s in sent] == ["NEWPASS"]
            return
        assert isinstance(added, HTTPException) and added.status_code == 409, added
        assert sent == [], "nothing may reach the worker"
        if change == "capped":
            assert rows == [], "a refused new copy leaves no record behind"
        else:
            assert [r["removing_since"] is not None for r in rows] == [True], "the removal keeps its row"

    def _add_linked_copy(self, user):
        original = "cd" * 32
        svc = {
            "slug": "proxyrack",
            "name": "ProxyRack",
            "status": "active",
            "docker": {
                "image": "proxyrack/pop",
                "env": [{"key": "UUID", "per_device": True}, {"key": "API_KEY", "secret": True}],
            },
            "device_link": {"id_env": "UUID", "steps": "Add the device."},
        }
        recorded = {"image": "proxyrack/pop", "env": {"UUID": original, "API_KEY": "k"}}
        call = AsyncMock(return_value={"status": "deployed", "exit": {"ip": "93.184.215.14", "country": "US"}})
        register = AsyncMock(return_value=True)

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                patch.object(main.database, "get_deployment_spec", new_callable=AsyncMock, return_value=recorded),
                patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                patch.object(main, "_proxy_to_worker", call),
                patch.object(main, "_register_device", register),
            ):
                return await main.api_add_proxied_copy(
                    None, created["id"], main.ProxyCopyRequest(worker_id=7, slug="proxyrack"), user
                )

        result = _run(go)
        sent_id = call.call_args.kwargs["json"]["earner"]["env"]["UUID"]
        return result, sent_id, original, register

    def test_a_copy_of_a_linked_device_runs_and_registers_its_own_id(self, db):
        result, sent_id, original, register = self._add_linked_copy({"uid": 1, "u": "owner", "r": "owner"})
        assert sent_id != original and len(sent_id) == 64
        assert register.call_args.args[:2] == ("proxyrack", sent_id)
        assert result["device_link"]["id"] == sent_id and result["device_link"]["registered"] is True

    def test_the_admin_api_key_gets_the_copys_step_without_its_id(self, db):
        """The id claims the device: only a signed-in owner reads it in full (issue #740)."""
        result, sent_id, _, register = self._add_linked_copy({"uid": 0, "u": "api", "r": "owner"})
        assert register.call_args.args[:2] == ("proxyrack", sent_id)
        assert sent_id not in json.dumps(result)
        assert result["device_link"]["registered"] is True

    def test_dropping_the_cap_lifts_the_stop_and_starts_the_copies(self, db):
        call = AsyncMock(return_value={})

        async def go():
            created = await main.api_create_proxy(_Req(_socks(cap_gb=1)), {})
            pid = created["id"]
            await database.save_proxied_copy(pid, 7, "honeygain")
            await database.set_proxied_copy_capped(pid, 7, "honeygain", True)
            await database.update_proxy_state(
                pid, {"used_bytes": 950_000_000, "capped_at": "2026-11-04T01:00:00+00:00", "cap_reason": "P hit"}
            )
            with patch.object(main, "_proxy_to_worker", call):
                view = await main.api_update_proxy(_Req({"cap_gb": ""}), pid, {})
            return pid, view, await database.list_proxied_copies(pid)

        pid, view, copies = _run(go)
        assert view["cap"]["capped_at"] is None and view["cap"]["enabled"] is False
        assert call.call_args.args[:3] == (7, "POST", f"/api/proxied/honeygain/{pid}/start-checked")
        assert copies[0]["stopped_by_cap"] == 0

    def test_turning_the_cap_on_does_not_count_old_traffic(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            await database.update_proxy_state(created["id"], {"used_bytes": 40 * proxies.GB})
            return await main.api_update_proxy(_Req({"cap_gb": 20}), created["id"], {})

        view = _run(go)
        assert view["cap"]["used_bytes"] == 0 and view["cap"]["period_start"]

    def test_a_failed_test_is_kept_on_the_proxy(self, db):
        failing = _worker_answer(409, {"detail": f"bad auth socks5://u:{PASSWORD}@h"})

        async def go():
            created = await main.api_create_proxy(_Req(_socks(password=PASSWORD)), {})
            with (
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
                _worker_replies(failing, name="box-a"),
                pytest.raises(HTTPException),
            ):
                await main.api_test_proxy(created["id"], 7, {})
            with patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]):
                return (await main.api_list_proxies(MagicMock(), {}))["proxies"][0]

        view = _run(go)
        assert view["last_test"]["ok"] is False and view["last_test"]["worker"] == "box-a"
        assert "bad auth" in view["last_test"]["error"] and PASSWORD not in json.dumps(view)

    def test_a_copy_on_a_deleted_worker_can_be_removed(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            await database.save_proxied_copy(created["id"], 99, "honeygain")
            await main.api_remove_proxied_copy(created["id"], 99, "honeygain", {})
            await main.api_delete_proxy(created["id"], {})
            return await database.list_proxies()

        assert _run(go) == []

    def test_deleting_a_worker_deletes_its_proxied_copies(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            await database.save_proxied_copy(created["id"], 5, "honeygain")
            await database.save_proxied_copy(created["id"], 6, "honeygain")
            await database.delete_worker(5)
            return [c["worker_id"] for c in await database.list_proxied_copies()]

        assert _run(go) == [6]

    def test_removing_a_service_drops_the_records_of_its_proxied_copies(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            await database.save_proxied_copy(created["id"], 7, "honeygain")
            await database.save_proxied_copy(created["id"], 7, "earnapp")
            await database.save_proxied_copy(created["id"], 8, "honeygain")
            with (
                patch.object(main, "_require_writer"),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_proxy_worker_command", new_callable=AsyncMock, return_value={"status": "ok"}),
            ):
                await main._svc_remove(MagicMock(), "honeygain", 7, False)
            return sorted((c["worker_id"], c["slug"]) for c in await database.list_proxied_copies())

        assert _run(go) == [(7, "earnapp"), (8, "honeygain")]

    def test_a_worker_error_never_shows_the_proxy_password(self):
        definition = {"password": PASSWORD}
        answer = _worker_answer(409, {"detail": f"refused socks5://u:{PASSWORD}@h"})
        assert _proxy_call_error(definition, answer).detail == "refused socks5://u:***@h"

    @pytest.mark.parametrize(
        ("status", "body", "ours"),
        [
            (401, {"detail": "Invalid API key"}, main._worker_refused_our_key()),
            (500, None, main._worker_failure_text(500)),
            (404, None, main._worker_failure_text(404)),
        ],
        ids=["key-refused", "no-reason", "unknown-route"],
    )
    def test_our_own_text_is_never_masked(self, status, body, ours):
        # A login that is a word of our text ("worker") would turn the key
        # refusal into something _copy_removal_pending no longer recognises.
        definition = {"username": "worker", "password": "the", "auth_key": "key"}
        exc = _proxy_call_error(definition, _worker_answer(status, body))
        assert exc.detail == ours

    def test_a_url_encoded_secret_is_masked_too(self):
        # A password put into a proxy URL comes back quoted; the worker's own redact masks that form as well.
        definition = {"password": f"{PASSWORD}@!"}
        quoted = urllib.parse.quote(definition["password"], safe="")
        answer = _worker_answer(409, {"detail": f"refused socks5://u:{quoted}@h"})
        assert _proxy_call_error(definition, answer).detail == "refused socks5://u:***@h"

    def test_a_no_copy_answer_about_another_copy_is_masked(self):
        # Only the answer for the copy this call asked about is our own words.
        definition = {"password": PASSWORD.lower()}
        answer = _worker_answer(
            404, {"detail": f"No proxied copy of {PASSWORD.lower()} through proxy 1 on this worker"}
        )
        with _worker_replies(answer), pytest.raises(HTTPException) as err:
            asyncio.run(main._proxy_worker_call(7, "POST", "/api/proxied/a/1/stop", definition))
        assert err.value.detail == "No proxied copy of *** through proxy 1 on this worker"

    def test_a_secret_in_a_list_of_the_refusal_is_masked(self):
        body = {"detail": {"error": "critical_volume", "message": "m", "blocked": [{"volume": f"v-{PASSWORD}"}]}}
        detail = _proxy_call_error({"password": PASSWORD}, _worker_answer(409, body)).detail
        assert detail["blocked"][0]["volume"] == "v-***"

    def test_a_copy_already_gone_stops_at_the_cap_with_a_login_that_is_a_word_of_it(self):
        # Masked, the login "copy" would hide the worker's "No proxied copy",
        # and the alert would say the cap could not stop a copy that is gone.
        proxy = {
            "id": 1,
            "definition": {**CAPPED, "username": "copy", "password": PASSWORD},
            "state": {"capped_at": "x", "cap_reason": "P reached 90%"},
        }
        gone = _worker_answer(404, {"detail": "No proxied copy of a through proxy 1 on this worker"})
        with (
            _worker_replies(gone),
            patch.object(main.database, "get_proxy", new_callable=AsyncMock, return_value=proxy),
            patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock),
            patch.object(main.database, "record_alert", new_callable=AsyncMock, return_value=None) as alert,
        ):
            asyncio.run(main._stop_capped_proxy(proxy, {(7, "a")}))
        main._drop_proxy_cap_bell(1)
        main._proxy_cap_unstopped.pop(1, None)
        assert (
            alert.call_args.args[2] == "P reached 90%. CashPilot Club stopped every copy that runs through this proxy."
        )


def _worker_answer(status, body=None):
    resp = MagicMock(status_code=status)
    if body is None:
        resp.json.side_effect = ValueError("not JSON")
        resp.text = ""
    else:
        resp.json.return_value = body
        resp.text = json.dumps(body)
    return resp


@contextlib.contextmanager
def _worker_replies(resp, name="box"):
    """Worker 7, reached through the real _proxy_to_worker, answers every POST with ``resp``."""
    client = AsyncMock()
    client.__aenter__ = AsyncMock(return_value=client)
    client.__aexit__ = AsyncMock(return_value=False)
    client.post.return_value = resp
    worker = {"id": 7, "name": name, "status": "online", "url": "http://192.168.1.10:8081"}
    with (
        patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value=worker),
        patch.object(main.httpx, "AsyncClient", return_value=client),
        patch.object(main, "FLEET_API_KEY", "test-key"),
    ):
        yield


def _proxy_call_error(definition, resp):
    """What _proxy_worker_call raises when the worker answers ``resp``."""
    with _worker_replies(resp), pytest.raises(HTTPException) as err:
        asyncio.run(main._proxy_worker_call(7, "POST", "/x", definition))
    return err.value


def _slow_first_read():
    """Patch get_proxy so its first caller holds a stale read while the others run."""
    real = database.get_proxy
    calls = {"n": 0}

    async def get_proxy(pid):
        calls["n"] += 1
        first = calls["n"] == 1
        proxy = await real(pid)
        await asyncio.sleep(0.2 if first else 0)
        return proxy

    return patch.object(main.database, "get_proxy", side_effect=get_proxy)


def _discard_spawn(coro):
    coro.close()


class TestProxyStateWriters:
    """Every read-modify-write of proxies.state runs one at a time per proxy."""

    def test_two_heartbeats_at_once_both_count(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks(cap_gb=10)), {})
            pid = created["id"]
            await database.save_proxied_copy(pid, 7, "a")
            await database.save_proxied_copy(pid, 8, "a")
            hb = [{**_entry(500_000_000, 0), "proxy_id": pid}]
            with _slow_first_read():
                await asyncio.gather(main._account_proxy_traffic(7, hb), main._account_proxy_traffic(8, hb))
            return (await database.get_proxy(pid))["state"]["used_bytes"]

        assert _run(go) == 1_000_000_000

    def test_a_reset_during_a_heartbeat_sticks(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks(cap_gb=1)), {})
            pid = created["id"]
            await database.update_proxy_state(
                pid,
                {
                    "used_bytes": 950_000_000,
                    "capped_at": "2026-11-04T01:00:00+00:00",
                    "cap_reason": "P hit",
                    "counters": {"7:t1": [1000, 0, 100.0, "2026-11-01T00:00:00Z"]},
                },
            )
            hb = [{**_entry(2100, 0), "proxy_id": pid}]
            proxy = await database.get_proxy(pid)
            with _slow_first_read(), patch.object(main, "_spawn", side_effect=_discard_spawn):
                await asyncio.gather(main._account_proxy_traffic(7, hb), main._reset_proxy(proxy))
            return (await database.get_proxy(pid))["state"]

        state = _run(go)
        assert "capped_at" not in state
        assert state["used_bytes"] in (0, 1100)

    def test_lifting_the_cap_during_a_heartbeat_sticks(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks(cap_gb=1)), {})
            pid = created["id"]
            await database.update_proxy_state(
                pid,
                {
                    "used_bytes": 950_000_000,
                    "capped_at": "2026-11-04T01:00:00+00:00",
                    "cap_reason": "P hit",
                    "counters": {"7:t1": [1000, 0, 100.0, "2026-11-01T00:00:00Z"]},
                },
            )
            await database.save_proxied_copy(pid, 7, "a")
            hb = [{**_entry(2100, 0), "proxy_id": pid}]
            with _slow_first_read(), patch.object(main, "_spawn", side_effect=_discard_spawn):
                await asyncio.gather(
                    main._account_proxy_traffic(7, hb), main.api_update_proxy(_Req({"cap_gb": ""}), pid, {})
                )
            return await database.get_proxy(pid)

        proxy = _run(go)
        assert proxy["definition"].get("cap_gb") is None
        assert "capped_at" not in proxy["state"]
        assert proxy["state"]["used_bytes"] == 950_001_100


async def _heartbeat_awaiting_spawns(worker_id, entries):
    spawned: list = []
    with patch.object(main, "_spawn", side_effect=spawned.append):
        await main._account_proxy_traffic(worker_id, entries)
    while spawned:
        await spawned.pop(0)


def _capped_copy(pid):
    return database.update_proxy_state(
        pid, {"used_bytes": 950_000_000, "capped_at": "2026-11-04T01:00:00+00:00", "cap_reason": "P hit"}
    )


class TestReleasedCopiesThatDidNotStart:
    """A lifted cap whose restart failed: the copy's box starts it when it next reports."""

    def test_the_boxs_next_heartbeat_starts_it(self, db):
        offline = AsyncMock(side_effect=HTTPException(status_code=503, detail="Worker offline"))
        online = AsyncMock(return_value={})

        async def go():
            pid = (await main.api_create_proxy(_Req(_socks(cap_gb=1)), {}))["id"]
            await database.save_proxied_copy(pid, 7, "honeygain")
            await database.set_proxied_copy_capped(pid, 7, "honeygain", True)
            await _capped_copy(pid)
            with patch.object(main, "_proxy_to_worker", offline):
                await main.api_update_proxy(_Req({"cap_gb": ""}), pid, {})
            after_release = (await database.list_proxied_copies(pid))[0]["stopped_by_cap"]
            hb = [_entry(0, 0, slug="honeygain", proxy_id=pid, status="exited", tunnel_status="exited")]
            with patch.object(main, "_proxy_to_worker", online):
                await _heartbeat_awaiting_spawns(7, hb)
            return pid, after_release, (await database.list_proxied_copies(pid))[0]["stopped_by_cap"]

        pid, after_release, after_heartbeat = _run(go)
        assert after_release == 1, "the failed start keeps the copy marked"
        assert online.call_args.args[:3] == (7, "POST", f"/api/proxied/honeygain/{pid}/start-checked")
        assert after_heartbeat == 0
        assert not main._proxy_cap_starting

    def test_a_retry_never_starts_a_copy_after_the_owner_stopped_it(self, db):
        """The owner's stop is in flight when the retry fires: the retry must not undo it."""
        calls = []

        async def go():
            gate = asyncio.Event()

            async def worker_call(worker_id, method, path, definition, **kw):
                calls.append(path)
                if path.endswith("/stop"):
                    await gate.wait()
                return {}

            pid = (await main.api_create_proxy(_Req(_socks(cap_gb=1)), {}))["id"]
            await database.save_proxied_copy(pid, 7, "honeygain")
            await database.set_proxied_copy_capped(pid, 7, "honeygain", True)
            with patch.object(main, "_proxy_worker_call", side_effect=worker_call):
                tasks = [asyncio.create_task(main.api_proxied_copy_command(pid, 7, "honeygain", "stop", {}))]
                try:

                    async def stop_sent():
                        while not calls:
                            await asyncio.sleep(0)

                    await _within(stop_sent(), "the stop to reach the worker")
                    tasks.append(asyncio.create_task(main._restart_capped_copies(pid, 7, {"honeygain"})))
                    for _ in range(20):
                        await asyncio.sleep(0)
                    gate.set()
                    await _within(asyncio.gather(*tasks), "the stop and the retry to finish")
                finally:
                    await _settle([gate], tasks)
            return pid

        pid = _run(go)
        assert calls == [f"/api/proxied/honeygain/{pid}/stop"], calls

    @pytest.mark.parametrize(
        ("capped", "marked", "status"),
        [
            pytest.param(True, True, "exited", id="capped-again"),
            pytest.param(False, False, "exited", id="started-or-stopped-by-hand"),
            pytest.param(False, True, "running", id="already-running"),
        ],
    )
    def test_nothing_is_started_when_it_should_not_be(self, db, capped, marked, status):
        call = AsyncMock(return_value={})

        async def go():
            pid = (await main.api_create_proxy(_Req(_socks(cap_gb=1)), {}))["id"]
            await database.save_proxied_copy(pid, 7, "honeygain")
            await database.set_proxied_copy_capped(pid, 7, "honeygain", marked)
            if capped:
                await _capped_copy(pid)
            hb = [_entry(0, 0, slug="honeygain", proxy_id=pid, status=status, tunnel_status=status)]
            with patch.object(main, "_proxy_to_worker", call):
                await _heartbeat_awaiting_spawns(7, hb)
            return pid

        pid = _run(go)
        starts = [c for c in call.call_args_list if c.args[2] == f"/api/proxied/honeygain/{pid}/start-checked"]
        assert starts == []

    def test_a_restart_that_fails_after_a_cap_lifted_mid_stop_is_marked(self, db):
        """The stop landed, the cap was lifted meanwhile, and the start back up failed."""

        async def worker_call(worker_id, method, path, definition, **kw):
            if path.endswith("/start-checked"):
                raise HTTPException(status_code=503, detail="Worker offline")
            return {"was_running": True}

        async def go():
            pid = (await main.api_create_proxy(_Req(_socks(cap_gb=1)), {}))["id"]
            await database.save_proxied_copy(pid, 7, "honeygain")
            proxy = await database.get_proxy(pid)
            with (
                patch.object(main, "_proxy_worker_call", side_effect=worker_call),
                patch.object(main, "_spawn", side_effect=_discard_spawn),
            ):
                await main._stop_capped_proxy(proxy, {(7, "honeygain")})
            return (await database.list_proxied_copies(pid))[0]["stopped_by_cap"]

        assert _run(go) == 1
        main._drop_proxy_cap_bell(1)


class TestValidationEcho:
    def test_a_422_on_a_proxy_route_does_not_echo_the_body(self):
        from contextlib import asynccontextmanager

        from fastapi.testclient import TestClient

        @asynccontextmanager
        async def _noop(a):
            yield

        main.app.router.lifespan_context = _noop
        with patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "admin", "r": "owner"}):
            resp = TestClient(main.app, raise_server_exceptions=False).post(
                "/api/proxies/1/copies", json=[PASSWORD, USERNAME]
            )
        assert resp.status_code == 422
        assert PASSWORD not in resp.text


class TestReviewFollowUps:
    """Fixes from the review of the proxied-copies work."""

    SVC = {"slug": "honeygain", "name": "Honeygain", "status": "active", "docker": {"image": "honeygain/honeygain:1"}}
    RECORDED = {"image": "honeygain/honeygain:1", "env": {"EMAIL": "a@b"}, "ports": {}}

    def _add(self, created_id, call):
        return (
            patch.object(main.catalog, "get_service", return_value=self.SVC),
            patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
            patch.object(main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel"}),
            patch.object(main.database, "get_deployment_spec", new_callable=AsyncMock, return_value=self.RECORDED),
            patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
            patch.object(main, "_proxy_to_worker", call),
        )

    @pytest.mark.parametrize(("status", "kept"), [(504, True), (409, False)])
    def test_a_deploy_whose_outcome_is_unknown_keeps_its_record(self, db, status, kept):
        """A 504 means the worker may still finish the copy; without a record
        it would run outside the cap and the delete guard."""
        call = AsyncMock(side_effect=HTTPException(status_code=status, detail="x"))

        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            a, b, c, d, e, f = self._add(created["id"], call)
            with a, b, c, d, e, f, pytest.raises(HTTPException):
                await main.api_add_proxied_copy(
                    None, created["id"], main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {}
                )
            return await database.list_proxied_copies()

        assert bool(_run(go)) is kept

    def test_a_copy_being_added_blocks_deleting_its_proxy(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            pid = created["id"]

            async def slow_deploy(*a, **kw):
                with pytest.raises(HTTPException) as err:
                    await main.api_delete_proxy(pid, {})
                return {"status": "deployed", "exit": {}, "delete": err.value.status_code}

            a, b, c, d, e, f = self._add(pid, AsyncMock(side_effect=slow_deploy))
            with a, b, c, d, e, f:
                await main.api_add_proxied_copy(None, pid, main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {})
            return await database.get_proxy(pid)

        assert _run(go) is not None

    def test_traffic_of_a_copy_this_worker_has_no_record_of_is_not_counted(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks(cap_gb=1)), {})
            pid = created["id"]
            await database.save_proxied_copy(pid, 8, "a")
            await main._account_proxy_traffic(7, [{**_entry(2_000_000_000, 0), "proxy_id": pid}])
            first = (await database.get_proxy(pid))["state"].get("used_bytes")
            await main._account_proxy_traffic(8, [{**_entry(1000, 0, tid="t8"), "proxy_id": pid}])
            return first, (await database.get_proxy(pid))["state"]

        first, state = _run(go)
        assert first == 0
        assert state["used_bytes"] == 1000 and "capped_at" not in state

    def test_a_new_proxy_with_a_reset_day_starts_its_period(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks(cap_gb=1, reset_day=1)), {})
            return await database.get_proxy(created["id"])

        today = date(2026, 11, 30)
        with patch.object(main, "datetime") as clock:
            clock.now.return_value = datetime(2026, 11, 30, 23, 59, tzinfo=UTC)
            proxy = _run(go)
        assert proxy["state"]["period_start"] == today.isoformat()
        assert not proxies.reset_due(proxy["definition"], proxy["state"], today)

    def test_the_edit_route_refuses_to_move_a_stored_password(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})
            pid = created["id"]
            with pytest.raises(HTTPException) as err:
                await main.api_update_proxy(_Req(_socks(host="evil.example.org", password="")), pid, {})
            renamed = await main.api_update_proxy(_Req({"name": "Renamed"}), pid, {})
            return err.value, renamed, (await database.get_proxy(pid))["definition"]

        err, renamed, stored = _run(go)
        assert err.status_code == 400 and "type the user and password again" in err.detail
        assert renamed["name"] == "Renamed" and renamed["secrets"]["password"] is True
        assert (stored["host"], stored["password"]) == ("pr.example.net", PASSWORD)

    def test_start_leaves_the_id_to_the_worker_and_preserves_its_409(self, db):
        expected, current = "a" * 64, "b" * 64
        conflict = {"error": "deploy_target_changed", "current_container": current}
        call = AsyncMock(side_effect=HTTPException(409, conflict))

        async def go():
            proxy = await main.api_create_proxy(_Req(_socks()), {})
            pid = proxy["id"]
            worker = {
                "id": 7,
                "status": "online",
                "system_info": {
                    "features": ["proxy_tunnel"],
                    "docker_available": True,
                    "proxied": [
                        {
                            "slug": "honeygain",
                            "proxy_id": pid,
                            "container_id": current[:12],
                            "recorded_container": expected,
                        }
                    ],
                },
            }
            with (
                patch.object(database, "get_worker", AsyncMock(return_value=worker)),
                patch.object(main, "_proxy_to_worker", call),
                pytest.raises(HTTPException) as err,
            ):
                await main.api_proxied_copy_command(pid, 7, "honeygain", "start", {})
            assert err.value.status_code == 409 and err.value.detail == conflict

        _run(go)
        # The heartbeat's ID can be a minute old (a redeploy since); the worker's own record is not.
        assert call.await_args.kwargs["json"]["expected_container"] is None
        call.assert_awaited_once()

    def test_a_start_by_hand_sends_the_proxy_as_stored_now(self, db):
        call = AsyncMock(return_value={"status": "started"})

        async def go():
            created = await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})
            pid = created["id"]
            await main.api_update_proxy(_Req({"password": NEW_PASSWORD}), pid, {})
            with patch.object(main, "_proxy_to_worker", call):
                await main.api_proxied_copy_command(pid, 7, "honeygain", "start", {})
                await main.api_proxied_copy_command(pid, 7, "honeygain", "stop", {})

        _run(go)
        start, stop = call.call_args_list
        assert start.kwargs["json"]["proxy"]["password"] == NEW_PASSWORD
        assert stop.kwargs["json"] is None

    def test_removing_a_service_keeps_records_of_copies_that_survived(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks()), {})
            await database.save_proxied_copy(created["id"], 7, "honeygain")
            answer = {"status": "removed", "proxied_error": "Docker did not remove cashpilot-honeygain-p1"}
            with (
                patch.object(main, "_require_writer"),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(main, "_proxy_worker_command", new_callable=AsyncMock, return_value=answer),
            ):
                await main._svc_remove(MagicMock(), "honeygain", 7, False)
            return await database.list_proxied_copies()

        assert len(_run(go)) == 1

    @pytest.mark.parametrize(
        "server",
        ["https://u:p@hs.example", "https://hs.example/?token=x", "https://hs.example/#f", "http://hs.example"],
    )
    def test_a_login_server_with_a_secret_part_is_refused(self, server):
        with pytest.raises(proxies.ProxyInputError):
            proxies.clean_definition(
                {"name": "T", "kind": "tailscale", "auth_key": "k", "exit_node": "exit-1", "login_server": server}
            )

    def test_a_plain_login_server_is_kept(self):
        d = proxies.clean_definition(
            {
                "name": "T",
                "kind": "tailscale",
                "auth_key": "k",
                "exit_node": "e",
                "login_server": "https://hs.example:8443/x",
            }
        )
        assert d["login_server"] == "https://hs.example:8443/x"

    def test_a_cap_too_small_to_measure_is_refused(self):
        with pytest.raises(proxies.ProxyInputError):
            proxies.clean_definition({**_socks(), "cap_gb": "0.0000000001"})
        assert proxies.clean_definition({**_socks(), "cap_gb": "0.001"})["cap_gb"] == 0.001

    def test_a_cap_out_of_range_names_both_bounds(self):
        for gb in ("0.0000000001", "2000000"):
            with pytest.raises(proxies.ProxyInputError, match=r"between 0\.001 and 1,000,000 GB"):
                proxies.clean_definition({**_socks(), "cap_gb": gb})


def _cap_reset(worker_reply):
    """Reset a capped proxy whose copy ``a`` on worker 7 the cap stopped; return the paths, the marks and the result."""
    proxy = {"id": 1, "definition": {"name": "P"}, "state": {"used_bytes": 5, "capped_at": "x", "cap_reason": "y"}}
    copies = [{"proxy_id": 1, "worker_id": 7, "slug": "a", "stopped_by_cap": 1}]
    stored = dict(proxy)
    paths: list[str] = []

    async def update(_pid, state):
        stored["state"] = state

    async def call(worker_id, method, path, definition, **kw):
        paths.append(path)
        reply = worker_reply(path, kw.get("json"))
        if isinstance(reply, Exception):
            raise reply
        return reply

    with (
        patch.object(main.database, "get_proxy", new_callable=AsyncMock, side_effect=lambda _pid: dict(stored)),
        patch.object(main.database, "update_proxy_state", new_callable=AsyncMock, side_effect=update),
        patch.object(main.database, "clear_alerts", new_callable=AsyncMock),
        patch.object(main.database, "list_proxied_copies", new_callable=AsyncMock, return_value=copies),
        patch.object(main.database, "set_proxied_copy_capped", new_callable=AsyncMock) as mark,
        patch.object(main, "_proxy_worker_call", call),
    ):
        started = asyncio.run(main._reset_proxy(proxy))
    return paths, mark, started


class TestStartAcrossVersions:
    @pytest.fixture(autouse=True)
    def _no_pending_approvals(self, monkeypatch):
        monkeypatch.setattr(main, "_proxy_start_needs_approval", set())

    def test_a_cap_reset_on_an_older_worker_uses_its_plain_start(self):
        def older_worker(path, body):
            if path.endswith("/start-checked"):
                return HTTPException(404, main._worker_failure_text(404))
            assert set(body) == {"proxy"}
            return {"status": "started"}

        paths, mark, started = _cap_reset(older_worker)
        assert paths == ["/api/proxied/a/1/start-checked", "/api/proxied/a/1/start"]
        assert started == ["a on worker 7"]
        mark.assert_awaited_with(1, 7, "a", False)

    def test_an_owner_start_on_an_older_worker_uses_its_plain_start(self, db):
        paths: list[str] = []

        async def call(worker_id, method, path, **kw):
            paths.append(path)
            if path.endswith("/start-checked"):
                raise HTTPException(405, "Method Not Allowed")
            return {"status": "started"}

        async def go():
            pid = (await main.api_create_proxy(_Req(_socks()), {}))["id"]
            with patch.object(main, "_proxy_to_worker", AsyncMock(side_effect=call)):
                out = await main.api_proxied_copy_command(pid, 7, "honeygain", "start", {})
            return pid, out

        pid, out = _run(go)
        assert out == {"status": "started"}
        assert paths == [f"/api/proxied/honeygain/{pid}/start-checked", f"/api/proxied/honeygain/{pid}/start"]

    @pytest.mark.parametrize("error", ["deploy_target_changed", "confirm_proxy_start_targets"])
    def test_a_cap_reset_the_worker_refuses_without_approval_is_remembered_for_the_alert(self, error):
        refusal = HTTPException(409, {"error": error, "message": "needs approval"})
        paths, mark, started = _cap_reset(lambda path, body: refusal)
        assert started == [] and paths == ["/api/proxied/a/1/start-checked"]
        assert not any(call.args[3] is False for call in mark.await_args_list), "the cap's mark stays"
        assert main._proxy_start_needs_approval == {(1, 7, "a")}
        # The next start that goes through clears it.
        _cap_reset(lambda path, body: {"status": "started"})
        assert main._proxy_start_needs_approval == set()

    def test_another_refusal_of_a_cap_reset_is_not_an_approval_fault(self):
        _cap_reset(lambda path, body: HTTPException(503, "The tunnel is not ready"))
        assert main._proxy_start_needs_approval == set()


# ---------------------------------------------------------------------------
# Reduced isolation: what the owner acknowledges, on the UI and the worker
# ---------------------------------------------------------------------------

BITPING = {
    "slug": "bitping",
    "name": "Bitping",
    "status": "active",
    "docker": {"image": "bitping/bitpingd:1", "cap_add": ["NET_RAW"], "volumes": ["bitping-data:/root/.bitpingd"]},
}
BITPING_RECORD = {
    "image": "bitping/bitpingd:1",
    "env": {"EMAIL": "a@b"},
    "cap_add": ["NET_RAW"],
    "volumes": {"bitping-data": {"bind": "/root/.bitpingd", "mode": "rw"}},
}
ISOLATING = {"proxy_tunnel", "proxied_isolation"}


def _add_copy(acknowledged, features=ISOLATING, svc=BITPING, record=BITPING_RECORD):
    call = AsyncMock(return_value={"status": "deployed", "exit": {"ip": "93.184.215.14", "country": "ES"}})

    async def go():
        created = await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})
        await database.save_deployment(svc["slug"], "c1", spec=record, worker_id=7)
        result = error = None
        with (
            patch.object(main.catalog, "get_service", return_value=svc),
            patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
            patch.object(main, "_worker_features", new_callable=AsyncMock, return_value=set(features)),
            patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
            patch.object(main, "_proxy_to_worker", call),
        ):
            try:
                result = await main.api_add_proxied_copy(
                    None,
                    created["id"],
                    main.ProxyCopyRequest(worker_id=7, slug=svc["slug"], acknowledged=acknowledged),
                    {},
                )
            except HTTPException as exc:
                error = exc
        return created["id"], result, error, await database.list_proxied_copies()

    pid, result, error, copies = _run(go)
    return pid, result, error, copies, call


class TestReducedIsolation:
    def test_a_copy_that_needs_an_acknowledgement_is_refused_without_it(self, db):
        _pid, result, error, copies, call = _add_copy([])
        assert result is None and error.status_code == 400
        assert error.detail["error"] == "acknowledge_reduced_isolation"
        assert error.detail["needs"] == ["net_raw"]
        assert copies == [] and not call.called

    def test_with_the_acknowledgement_the_copy_runs_on_its_own_volume_and_the_tick_is_kept(self, db):
        # A tick for something this service does not need never travels.
        pid, result, error, copies, call = _add_copy(["net_raw", "net_admin"])
        assert error is None and result["exit_ip"] == "93.184.215.14"
        sent = call.call_args.kwargs["json"]
        assert sent["acknowledged"] == ["net_raw"]
        assert sent["earner"]["cap_add"] == ["NET_RAW"]
        assert sent["earner"]["volumes"] == {f"bitping-data-p{pid}": {"bind": "/root/.bitpingd", "mode": "rw"}}
        assert [c["acknowledged"] for c in copies] == [["net_raw"]]
        # The service page reads the tick back, for the badge.
        assert proxies.public_view({"id": pid, "definition": _socks(), "state": {}}, copies)["copies"][0][
            "acknowledged"
        ] == ["net_raw"]

    def test_a_worker_too_old_for_isolated_copies_is_refused_before_anything_is_recorded(self, db):
        _pid, _result, error, copies, call = _add_copy(["net_raw"], features={"proxy_tunnel"})
        assert error.status_code == 409 and "too old" in error.detail
        assert copies == [] and not call.called

    @pytest.mark.parametrize("needs_more", [False, True])
    def test_the_rebuild_sends_the_recorded_acknowledgement_or_says_a_new_one_is_needed(self, db, needs_more):
        pid, _result, _error, _copies, _call = _add_copy(["net_raw"])
        svc = BITPING
        if needs_more:
            # The catalog entry now also asks for NET_ADMIN, which the owner never ticked.
            svc = {**BITPING, "docker": {**BITPING["docker"], "cap_add": ["NET_RAW", "NET_ADMIN"]}}
        call = AsyncMock(return_value={"status": "deployed", "exit": {}})
        entry = {"proxy_id": pid, "slug": "bitping", "held": False, "status": "running"}

        async def go():
            with (
                patch.object(main, "_proxied_reportable", return_value=[entry]),
                patch.object(main.database, "get_worker", new_callable=AsyncMock, return_value={"id": 7}),
                patch.object(
                    main, "_worker_features", new_callable=AsyncMock, return_value={*ISOLATING, "proxied_if_running"}
                ),
                patch.object(main, "_send_worker_deploy", call),
            ):
                return await main._refresh_proxied_copies(
                    "bitping", 7, svc, svc["docker"], BITPING_RECORD, expected={f"p{pid}": "c0ffeec0ffee"}
                )

        notes = _run(go)
        if needs_more:
            assert not call.called
            assert notes == [
                f"proxied copy p{pid}: keeps its old device name or id (it now needs an acknowledgement it does "
                "not have (net_admin); add it again)"
            ]
        else:
            assert notes == [], notes
            assert call.call_args.args[2]["acknowledged"] == ["net_raw"]

    def test_the_needs_endpoint_lists_the_ticks_and_the_volumes_or_why_it_cannot_run(self, db):
        storj = {
            "slug": "storj",
            "name": "Storj",
            "status": "active",
            "docker": {"image": "x", "ports": ["28967:28967"]},
        }

        async def go():
            created = await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})
            with patch.object(
                main.catalog, "get_service", side_effect=lambda s: {"bitping": BITPING, "storj": storj}[s]
            ):
                needs = await main.api_proxied_copy_needs(created["id"], "bitping", {})
                refused = await main.api_proxied_copy_needs(created["id"], "storj", {})
            return created["id"], needs, refused

        pid, needs, refused = _run(go)
        assert needs == {
            "refusal": None,
            "needs": ["net_raw"],
            "volumes": [f"bitping-data-p{pid}"],
            "name": BITPING["name"],
            "risk_source": "",
            # No box or copy runs Bitping from this exit yet.
            "same_exit": [],
            "devices_per_ip": egress.devices_per_ip_limit(BITPING),
        }
        assert refused["refusal"] and refused["needs"] == [] and refused["volumes"] == []

    def test_the_needs_endpoint_takes_the_volumes_from_the_boxs_record(self, db):
        """The copy's volumes come from the box's record (copy_volumes), not the catalog's current list."""
        renamed = {**BITPING_RECORD, "volumes": {"node-data": {"bind": "/root/.bitpingd", "mode": "rw"}}}

        async def go():
            created = await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})
            pid = created["id"]
            taken = {
                **BITPING_RECORD,
                "volumes": {"d": {"bind": "/a", "mode": "rw"}, f"d-p{pid}": {"bind": "/b", "mode": "rw"}},
            }
            with patch.object(main.catalog, "get_service", return_value=BITPING):
                with patch.object(main.database, "get_deployment_spec", AsyncMock(return_value=renamed)):
                    recorded = await main.api_proxied_copy_needs(pid, "bitping", {}, worker_id=1)
                with patch.object(main.database, "get_deployment_spec", AsyncMock(return_value=taken)):
                    clash = await main.api_proxied_copy_needs(pid, "bitping", {}, worker_id=1)
                with patch.object(main.database, "get_deployment_spec", AsyncMock(return_value=None)):
                    unrecorded = await main.api_proxied_copy_needs(pid, "bitping", {}, worker_id=1)
            return pid, recorded, clash, unrecorded

        pid, recorded, clash, unrecorded = _run(go)
        assert recorded["volumes"] == [f"node-data-p{pid}"] and recorded["needs"] == ["net_raw"]
        assert clash["refusal"] and f"d-p{pid}" in clash["refusal"] and clash["volumes"] == []
        assert unrecorded["volumes"] == [f"bitping-data-p{pid}"], "no record: the catalog's names"

    def test_a_malformed_record_shows_no_exception_text(self, db, caplog):
        """A plain ValueError from a damaged record (here a mount that is no mapping) reached the response as it was."""
        svc = {
            "slug": "honeygain",
            "name": "Honeygain",
            "status": "active",
            "docker": {"image": "honeygain/honeygain:1"},
        }
        broken = {"image": "honeygain/honeygain:1", "env": {"EMAIL": "a@b"}, "volumes": {"hg-data": "x"}}
        call = AsyncMock(return_value={"status": "deployed"})

        async def go():
            created = await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})
            await database.save_deployment("honeygain", "c1", spec=broken, worker_id=7)
            with (
                patch.object(main.catalog, "get_service", return_value=svc),
                patch.object(main, "_resolve_worker_id", new_callable=AsyncMock, return_value=7),
                patch.object(
                    main, "_worker_features", new_callable=AsyncMock, return_value={"proxy_tunnel", "proxied_isolation"}
                ),
                patch.object(main.database, "list_workers", new_callable=AsyncMock, return_value=[]),
                patch.object(main, "_proxy_to_worker", call),
            ):
                needs = await main.api_proxied_copy_needs(created["id"], "honeygain", {}, worker_id=7)
                with pytest.raises(HTTPException) as refused:
                    await main.api_add_proxied_copy(
                        None, created["id"], main.ProxyCopyRequest(worker_id=7, slug="honeygain"), {}
                    )
            return needs, refused.value

        with caplog.at_level(logging.WARNING, logger="app.main"):
            needs, refused = _run(go)
        logged = [
            r.getMessage() for r in caplog.records if "Honeygain" in r.getMessage() or "honeygain" in r.getMessage()
        ]
        assert len(logged) == 2 and all("(ValueError)" in m and "dictionary" not in m for m in logged), logged
        assert needs["refusal"] == "Deploy Honeygain on this worker first; the proxied copy runs with its settings."
        assert refused.status_code == 400 and refused.detail == needs["refusal"]
        assert "dictionary" not in needs["refusal"] and "sequence" not in str(refused.detail)
        assert not call.called

    def test_a_copys_own_refusals_are_copy_refused(self):
        """Only these reach the owner as they are; any other error from a record is shown as the fallback."""
        with pytest.raises(proxies.CopyRefused):
            proxies.copy_volumes({"volumes": {"/mnt/x": {"bind": "/a", "mode": "rw"}}}, 3)
        with pytest.raises(proxies.CopyRefused):
            proxies.copy_volumes({"volumes": {"d": {"bind": "/a"}, "d-p3": {"bind": "/b"}}}, 3)
        with pytest.raises(proxies.CopyRefused):
            proxies.derive_device_id("not-hex", "p3")

    @pytest.mark.real_honeygain_terms
    def test_the_needs_endpoint_names_the_service_and_its_terms_for_the_account_risk(self, db):
        async def go():
            created = await main.api_create_proxy(_Req(_socks(username=USERNAME, password=PASSWORD)), {})
            return await main.api_proxied_copy_needs(created["id"], "honeygain", {})

        needs = _run(go)
        assert needs["needs"] == ["account_risk"] and needs["name"] == "Honeygain"
        assert needs["risk_source"].startswith("https://support.honeygain.com/")

    def test_an_old_database_gets_the_acknowledged_column_with_nothing_acknowledged(self, db):
        import aiosqlite

        async def go():
            async with aiosqlite.connect(db / "cashpilot.db") as old:
                await old.execute(
                    "CREATE TABLE proxied_copies (proxy_id INTEGER NOT NULL, worker_id INTEGER NOT NULL, "
                    "slug TEXT NOT NULL, stopped_by_cap INTEGER NOT NULL DEFAULT 0, removing_since TEXT, "
                    "rename_pending INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT (datetime('now')), "
                    "PRIMARY KEY (proxy_id, worker_id, slug))"
                )
                await old.execute("INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (1, 7, 'honeygain')")
                await old.commit()
            await database.init_db()
            try:
                return await database.list_proxied_copies()
            finally:
                await database.close_shared()

        copies = asyncio.run(go())
        assert [(c["slug"], c["acknowledged"]) for c in copies] == [("honeygain", [])]


class TestWorkerChecksTheAcknowledgements:
    """The worker refuses on its own, whatever the UI sent (worker_api._validate_proxied)."""

    @staticmethod
    def _spec(slug, *, cap_add=None, devices=None, volumes=None, acknowledged=(), routed=False, kind="socks5"):
        from app import catalog, worker_api

        image = catalog.get_service(slug)["docker"]["image"]
        proxy = (
            worker_api.ProxySpec(kind="tailscale", auth_key="tskey-auth-test", exit_node="100.64.0.7")
            if kind == "tailscale"
            else worker_api.ProxySpec(kind=kind, host="proxy.example", port=1080)
        )
        return worker_api.ProxiedDeploySpec(
            earner=worker_api.DeploySpec(image=image, cap_add=cap_add, devices=devices, volumes=volumes or {}),
            proxy=proxy,
            acknowledged=list(acknowledged),
            routed=routed,
        )

    def _check(self, slug, spec, proxy_id=3):
        from app import worker_api

        try:
            worker_api._validate_proxied(slug, spec, proxy_id)
        except HTTPException as exc:
            return exc
        return None

    def test_net_raw_is_refused_without_its_tick_and_taken_with_it(self):
        refused = self._check("bitping", self._spec("bitping", cap_add=["NET_RAW"]))
        assert refused.status_code == 400
        assert refused.detail["error"] == "acknowledge_reduced_isolation" and refused.detail["needs"] == ["net_raw"]
        assert self._check("bitping", self._spec("bitping", cap_add=["NET_RAW"], acknowledged=["net_raw"])) is None

    def test_mysterium_needs_net_admin_the_tun_device_and_no_inbound_ticked(self):
        def spec(acks, kind="tailscale"):
            return self._spec(
                "mysterium",
                cap_add=["NET_ADMIN", "SETUID", "SETGID"],
                devices=["/dev/net/tun"],
                acknowledged=acks,
                kind=kind,
            )

        assert self._check("mysterium", spec([])).detail["needs"] == ["net_admin"]
        assert self._check("mysterium", spec(["net_admin"])).detail["needs"] == ["tun_device"]
        assert self._check("mysterium", spec(["net_admin", "tun_device"])).detail["needs"] == ["no_inbound"]
        assert self._check("mysterium", spec(["net_admin", "tun_device", "no_inbound"])) is None

    @pytest.mark.parametrize("kind", ["socks5", "http"])
    def test_a_udp_service_runs_only_through_an_exit_node_even_with_every_tick(self, kind):
        acks = ["net_admin", "tun_device", "no_inbound"]
        refused = self._check(
            "mysterium",
            self._spec(
                "mysterium",
                cap_add=["NET_ADMIN", "SETUID", "SETGID"],
                devices=["/dev/net/tun"],
                acknowledged=acks,
                kind=kind,
            ),
        )
        assert refused.status_code == 400 and "Use a Tailscale exit node or a WireGuard VPN instead" in refused.detail

    @pytest.mark.parametrize("cap", ["SYS_ADMIN", "ALL"])
    def test_sys_admin_and_all_are_never_taken_even_ticked(self, cap):
        refused = self._check(
            "bitping", self._spec("bitping", cap_add=[cap], acknowledged=["net_admin", "net_raw", "tun_device"])
        )
        assert refused.status_code == 400 and "reaches past any network namespace" in refused.detail

    @pytest.mark.real_honeygain_terms
    def test_honeygain_is_refused_without_its_account_risk_tick_and_taken_with_it(self):
        refused = self._check("honeygain", self._spec("honeygain"))
        assert refused.status_code == 400
        assert refused.detail["error"] == "acknowledge_reduced_isolation"
        assert refused.detail["needs"] == ["account_risk"]
        assert self._check("honeygain", self._spec("honeygain", acknowledged=["account_risk"])) is None
        # A dashboard older than this worker never sends the tick: the refusal says to update it.
        assert "update the dashboard" in refused.detail["message"]

    def test_no_host_device_but_the_tun_device(self):
        refused = self._check(
            "mysterium", self._spec("mysterium", devices=["/dev/dri/renderD128"], acknowledged=["tun_device"])
        )
        assert refused.status_code == 400 and refused.detail == "A proxied copy gets no host devices but /dev/net/tun"

    def test_a_copy_volume_is_its_own_and_never_a_host_folder(self):
        mount = {"bind": "/root/.bitpingd", "mode": "rw"}
        own = self._spec("bitping", cap_add=["NET_RAW"], acknowledged=["net_raw"], volumes={"bitping-data-p3": mount})
        assert self._check("bitping", own) is None
        shared = self._spec("bitping", cap_add=["NET_RAW"], acknowledged=["net_raw"], volumes={"bitping-data": mount})
        assert "never the direct service's" in self._check("bitping", shared).detail
        folder = self._spec("bitping", cap_add=["NET_RAW"], acknowledged=["net_raw"], volumes={"/mnt/x-p3": mount})
        assert "never a host folder" in self._check("bitping", folder).detail


def test_a_copy_volume_name_the_original_already_mounts_is_refused():
    """data -> data-p3 is a fresh volume, unless the service already mounts a data-p3 of its own."""
    mount = {"bind": "/d", "mode": "rw"}
    assert proxies.copy_volumes({"volumes": {"data": mount}}, 3) == {"data-p3": mount}
    with pytest.raises(ValueError, match="data-p3"):
        proxies.copy_volumes({"volumes": {"data": mount, "data-p3": {"bind": "/e", "mode": "rw"}}}, 3)


class TestFleetPageData:
    """What the Fleet page reads to say "same IP as a box's own line" before Run."""

    @staticmethod
    async def _fleet():
        created = await main.api_create_proxy(_Req(_socks()), {})
        pid = created["id"]
        proxy = await database.get_proxy(pid)
        await database.update_proxy_state(pid, {**proxy["state"], "last_exit_ip": "93.184.215.14"})
        line = await database.upsert_worker(
            "line-box",
            name="nas",
            containers=json.dumps([{"slug": "honeygain", "status": "running"}]),
            system_info=json.dumps({"egress_ip": "93.184.215.14"}),
        )
        other = await database.upsert_worker(
            "other-box", name="vps-1", system_info=json.dumps({"egress_ip": "93.184.215.99"})
        )
        return pid, line, other

    def test_the_list_names_the_boxes_behind_a_proxys_exit_and_each_boxs_own_ip(self, db):
        async def go():
            pid, line, other = await self._fleet()
            return pid, line, other, await main.api_list_proxies(MagicMock(), {})

        pid, line, other, out = _run(go)
        (view,) = [p for p in out["proxies"] if p["id"] == pid]
        assert view["same_as_lines"] == [{"worker_id": line, "worker_name": "nas"}]
        assert out["box_ips"] == {str(line): "93.184.215.14", str(other): "93.184.215.99"}

    def test_a_rotating_proxy_claims_no_box_line(self, db):
        async def go():
            pid, *_ = await self._fleet()
            proxy = await database.get_proxy(pid)
            await database.update_proxy_definition(pid, {**proxy["definition"], "rotating": True})
            return pid, await main.api_list_proxies(MagicMock(), {})

        pid, out = _run(go)
        assert [p["same_as_lines"] for p in out["proxies"] if p["id"] == pid] == [[]]

    def test_the_needs_say_where_the_service_already_leaves_from_that_exit(self, db):
        async def go():
            pid, line, other = await self._fleet()
            return line, await main.api_proxied_copy_needs(pid, "honeygain", {}, worker_id=other)

        line, out = _run(go)
        assert out["same_exit"] == [{"worker_id": line, "worker_name": "nas", "proxy_id": None}]
        assert "devices_per_ip" in out

    def test_a_service_that_leaves_from_nowhere_else_has_no_warning(self, db):
        async def go():
            pid, _line, other = await self._fleet()
            return await main.api_proxied_copy_needs(pid, "iproyal", {}, worker_id=other)

        assert _run(go)["same_exit"] == []
