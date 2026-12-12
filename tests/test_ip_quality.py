"""The per-egress IP quality score (app/ip_quality.py, docs/ip-quality.md).

Every address here is from the documentation ranges (RFC 5737, RFC 3849). The
app treats those as not public, so a fixture lets them through, as
tests/test_ip_quality_lookup_fires.py does. No test sends anything anywhere: a
fixture makes any real HTTP request fail the test.
"""

from __future__ import annotations

import asyncio
import dataclasses
import inspect
import ipaddress
import json
import sqlite3
from types import SimpleNamespace
from unittest.mock import AsyncMock, MagicMock, patch

import httpx
import pytest

from app import database, egress, ip_quality, ipgeo, main, proxies

HOME = "203.0.113.10"  # an ISP range in the invented table
DC = "198.51.100.20"  # in the invented datacenter list
TOR = "198.51.100.66"  # in the invented Tor list
DROP = "192.0.2.200"  # in the invented DROP list
IPSUM = "203.0.113.99"  # in the invented IPsum list
VPN_ASN_IP = "192.0.2.10"  # its ASN is on the invented VPN ASN list
GUESS = "192.0.2.130"  # its AS name reads like a hosting company
HOME6 = "2001:db8::10"

_DOC = [ipaddress.ip_network(n) for n in ("192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24", "2001:db8::/32")]
_real_public_ip = egress.public_ip
#: The real send, kept before the fixture blocks it; only an in-process
#: httpx.MockTransport is ever put behind it (see _mock_http).
_REAL_SEND = httpx.Client.send
_REAL_CLIENT = httpx.Client


def _doc_or_real(value):
    try:
        addr = ipaddress.ip_address(str(value or "").strip())
    except ValueError:
        return _real_public_ip(value)
    return str(addr) if any(addr in n for n in _DOC if n.version == addr.version) else _real_public_ip(value)


@pytest.fixture(autouse=True)
def world(monkeypatch, tmp_path):
    """Documentation addresses count as public, a fresh data dir, and no real network."""
    monkeypatch.setattr(egress, "public_ip", _doc_or_real)
    monkeypatch.setattr(ipgeo, "_is_public_ip", lambda ip: _doc_or_real(ip) is not None)
    monkeypatch.setattr(database, "DB_DIR", tmp_path)
    monkeypatch.setattr(database, "DB_PATH", tmp_path / "cashpilot.db")
    monkeypatch.delenv("CASHPILOT_IP_CHECKS", raising=False)
    monkeypatch.setenv("CASHPILOT_IP_REPUTATION_URL", "")

    attempts: list[str] = []

    def no_network(*args, **kwargs):
        attempts.append(repr((args[:2], sorted(kwargs))))
        raise AssertionError("a test tried to reach the network")

    monkeypatch.setattr(httpx.Client, "send", no_network)
    monkeypatch.setattr(httpx, "stream", no_network)
    monkeypatch.setattr(ip_quality, "_sleep", AsyncMock())
    ip_quality.clear_queue()
    ipgeo.clear_reputation_cache()
    yield tmp_path
    asyncio.run(ip_quality.stop())
    ip_quality.clear_queue()
    assert not attempts, f"unexpected network attempts: {attempts}"


def _asn_table(tmp_path):
    rows = [
        "192.0.2.0\t192.0.2.127\t64496\tNL\tEXAMPLE-VPN-AS",
        "192.0.2.128\t192.0.2.255\t64497\tDE\tEXAMPLE CLOUD HOSTING GMBH",
        "198.51.100.0\t198.51.100.255\t64498\tUS\tEXAMPLE-DC",
        "203.0.113.0\t203.0.113.255\t64499\tES\tEXAMPLE-ISP Telecom",
        "2001:db8::\t2001:db8::ffff\t64500\tES\tEXAMPLE-ISP6",
    ]
    with patch.object(ipgeo, "MIN_ROWS", 1):
        ipgeo.build(rows, tmp_path / "ipgeo.sqlite")


def _lists(monkeypatch):
    specs = {k: dataclasses.replace(v, min_rows=1) for k, v in ip_quality.LISTS.items()}
    monkeypatch.setattr(ip_quality, "LISTS", specs)
    texts = {
        "dc": ["198.51.100.0/25\n# comment\n"],
        "dc_asn": ["AS64511 # nothing here\n"],
        "vpn": ["198.51.100.64/30\n"],
        "vpn_asn": ["AS64496 # EXAMPLE-VPN\n"],
        "tor": [f"{TOR}\n"],
        "drop": [json.dumps({"cidr": "192.0.2.192/26", "sblid": "SBL1"}) + '\n{"type":"metadata"}\n'],
        "drop_asn": [json.dumps({"asn": 64512}) + "\n"],
        "ipsum": [f"{IPSUM}\n"],
    }
    for list_id, text in texts.items():
        ip_quality.build_list(specs[list_id], text)


@pytest.fixture
def lists(world, monkeypatch):
    _asn_table(world)
    _lists(monkeypatch)
    return world


def _score(ip, mode="local", hint=None, answers=None, allowed=()):
    local = ip_quality.local_signals([ip])[ip]
    return ip_quality.score(
        ip, local=local, answers=answers or {}, hint=hint, current_mode=mode, sources_allowed=allowed
    )


# ---------------------------------------------------------------------------
# Mode
# ---------------------------------------------------------------------------


class TestMode:
    def test_local_is_the_default(self):
        assert ip_quality.mode({}) == "local"
        assert ip_quality.mode({"ip_checks": "nonsense"}) == "local"

    def test_the_owner_setting_and_the_env(self, monkeypatch):
        assert ip_quality.mode({"ip_checks": "online"}) == "online"
        monkeypatch.setenv("CASHPILOT_IP_CHECKS", "off")
        assert ip_quality.mode({"ip_checks": "online"}) == "off"

    @pytest.mark.parametrize("value", ["", "maybe", "ONLINE ", "local"])
    def test_clean_mode(self, value):
        if value.strip().lower() in ip_quality.MODES:
            assert ip_quality.clean_mode(value) == value.strip().lower()
        else:
            with pytest.raises(ValueError):
                ip_quality.clean_mode(value)

    def test_local_and_off_allow_no_remote_source(self):
        assert ip_quality.active_sources({"ip_checks": "local", "ip_checks_ipapi_api_key": "k"}) == []
        assert ip_quality.active_sources({"ip_checks": "off"}) == []

    def test_online_uses_keyless_proxycheck_and_keyed_sources_only_with_a_key(self):
        got = [s.id for s, _k in ip_quality.active_sources({"ip_checks": "online"})]
        assert got == ["proxycheck"]
        got = ip_quality.active_sources({"ip_checks": "online", "ip_checks_abuseipdb_api_key": "k"})
        assert [s.id for s, _k in got] == ["proxycheck", "abuseipdb"] and got[1][1] == "k"

    def test_the_keys_are_secret_config_keys(self):
        for key in ip_quality.KEY_CONFIG.values():
            assert database._is_secret_key(key)


# ---------------------------------------------------------------------------
# Lists
# ---------------------------------------------------------------------------


class TestLists:
    def test_local_signals(self, lists):
        sig = ip_quality.local_signals([HOME, DC, TOR, DROP, IPSUM, VPN_ASN_IP, HOME6])
        assert sig[HOME]["asn"] == (64499, "EXAMPLE-ISP Telecom", "ES")
        assert not any(sig[HOME]["in"].values())
        assert sig[DC]["in"]["dc"] is True
        assert sig[TOR]["in"]["tor"] is True and sig[TOR]["in"]["dc"] is True
        assert sig[DROP]["in"]["drop"] is True
        assert sig[IPSUM]["in"]["ipsum"] is True
        assert sig[VPN_ASN_IP]["in"]["vpn_asn"] is True
        assert sig[HOME6]["asn"][0] == 64500

    def test_a_missing_list_is_not_checked_not_clean(self, world):
        sig = ip_quality.local_signals([HOME])[HOME]
        assert sig["asn"] is None and set(sig["in"].values()) == {None}

    def test_a_list_too_small_is_refused_and_the_old_one_kept(self, lists):
        spec = dataclasses.replace(ip_quality.LISTS["tor"], min_rows=5)
        with pytest.raises(ValueError):
            ip_quality.build_list(spec, ["192.0.2.1\n"])
        assert ip_quality.local_signals([TOR])[TOR]["in"]["tor"] is True

    def test_garbage_is_refused(self, lists, monkeypatch):
        monkeypatch.setattr(ip_quality, "MAX_BAD_LINES", 3)
        spec = ip_quality.LISTS["dc"]
        with pytest.raises(ValueError):
            ip_quality.build_list(spec, ["not an address\n" * 10])

    def test_overlapping_ranges_are_merged(self, world):
        spec = dataclasses.replace(ip_quality.LISTS["dc"], min_rows=1)
        n = ip_quality.build_list(spec, ["198.51.100.0/24\n198.51.100.0/25\n198.51.100.128/25\n"])
        assert n == 1

    def test_refresh_downloads_only_https_and_keeps_a_failed_list(self, lists, monkeypatch):
        calls = []

        def fetch(url):
            calls.append(url)
            raise httpx.ConnectError("down")

        monkeypatch.setattr(ip_quality, "_fetch_text", fetch)
        out = ip_quality.refresh_lists(["tor"])
        assert out == {"tor": "ConnectError"} and calls[0].startswith("https://")
        assert ip_quality.local_signals([TOR])[TOR]["in"]["tor"] is True

    def test_every_list_url_is_https(self):
        for spec in ip_quality.LISTS.values():
            assert all(u.startswith("https://") for u in spec.urls)

    def test_fetch_refuses_plain_http(self):
        with pytest.raises(ValueError):
            ip_quality._fetch_text("http://example.com/list.txt")

    def test_lists_due_and_status(self, lists):
        assert ip_quality.lists_due() == []
        assert all(row["present"] for row in ip_quality.lists_status())
        assert set(ip_quality.lists_due(now=10**12)) == set(ip_quality.LISTS)

    def test_hosting_guess(self):
        assert ip_quality.hosting_guess("EXAMPLE CLOUD HOSTING GMBH")
        assert ip_quality.hosting_guess("EXAMPLE-DATACENTER-AS")
        assert not ip_quality.hosting_guess("EXAMPLE-ISP Telecom")
        assert not ip_quality.hosting_guess("CLOUDNETHOMEISP")


# ---------------------------------------------------------------------------
# Score
# ---------------------------------------------------------------------------


def _remote(**data):
    """A good answer from a minute ago: inside its TTL, so the state is "fresh"."""
    return {"ok": True, "at": ip_quality.time.time() - 60, "next_at": 10**12, "data": ip_quality._norm(**data)}


class TestScore:
    def test_a_home_line_seen_from_its_asn_only_is_fair(self, lists):
        s = _score(HOME)
        assert (s["verdict"], s["ip_type"], s["reasons"], s["state"]) == (
            "fair",
            "residential",
            ["residential_asn"],
            "local_only",
        )
        assert 40 <= s["score"] <= 69
        assert s["flags"] == {"hosting": False, "vpn": False, "proxy": None, "tor": False, "abuse": False}
        assert s["asn"] == {"number": 64499, "name": "EXAMPLE-ISP Telecom", "country": "ES"}

    def test_the_worker_saying_residential_makes_it_good(self, lists):
        s = _score(HOME, hint=egress.RESIDENTIAL)
        assert s["verdict"] == "good" and s["score"] >= 70 and "worker_says_residential" in s["reasons"]

    def test_a_remote_residential_answer_makes_it_good(self, lists):
        s = _score(HOME, mode="online", answers={"proxycheck": _remote(type="residential")}, allowed=["proxycheck"])
        assert s["verdict"] == "good" and s["state"] == "fresh" and s["reasons"] == ["residential"]

    def test_mobile_is_good(self, lists):
        s = _score(HOME, mode="online", answers={"proxycheck": _remote(type="mobile")}, allowed=["proxycheck"])
        assert (s["verdict"], s["ip_type"]) == ("good", "mobile")

    def test_business_is_fair(self, lists):
        s = _score(HOME, mode="online", answers={"proxycheck": _remote(type="business")}, allowed=["proxycheck"])
        assert (s["verdict"], s["ip_type"]) == ("fair", "business")

    @pytest.mark.parametrize(
        ("ip", "reason"),
        [(DC, "hosting_list"), (TOR, "tor_exit"), (DROP, "drop_listed"), (IPSUM, "ipsum_listed"), (VPN_ASN_IP, "vpn")],
    )
    def test_lists_make_it_poor(self, lists, ip, reason):
        s = _score(ip)
        assert s["verdict"] == "poor" and reason in s["reasons"] and s["score"] <= 39

    def test_a_vpn_exit_is_never_called_a_home_line(self, lists):
        # VPN_ASN_IP's network is on no hosting list, but the address is a VPN
        # exit: the "home provider" guess must not sit beside the VPN flag.
        s = _score(VPN_ASN_IP)
        assert "residential_asn" not in s["reasons"] and s["ip_type"] != "residential"

    def test_a_worker_on_a_vps_is_poor(self, lists):
        assert _score(HOME, hint=egress.HOSTING)["verdict"] == "poor"

    def test_a_hosting_word_alone_is_only_fair(self, lists):
        s = _score(GUESS)
        assert (s["verdict"], s["ip_type"], s["reasons"]) == ("fair", "hosting", ["hosting_guess"])
        assert s["flags"]["hosting"] is None

    @pytest.mark.parametrize(
        ("data", "verdict"),
        [
            ({"vpn": True}, "poor"),
            ({"proxy": True}, "poor"),
            ({"tor": True}, "poor"),
            ({"abuser": True}, "poor"),
            ({"abuse_score": 60}, "poor"),
            ({"abuse_score": 30, "type": "residential"}, "fair"),
            ({"risk": 80, "type": "residential"}, "poor"),
            ({"risk": 40, "type": "residential"}, "fair"),
            ({"risk": 10, "type": "residential"}, "good"),
            ({"hosting": True}, "poor"),
        ],
    )
    def test_remote_flags(self, lists, data, verdict):
        s = _score(HOME, mode="online", answers={"abuseipdb": _remote(**data)}, allowed=["abuseipdb"])
        assert s["verdict"] == verdict
        low, high = ip_quality.BANDS[verdict]
        assert low <= s["score"] <= high

    def test_true_wins_over_false_across_sources(self, lists):
        answers = {"proxycheck": _remote(vpn=False, type="residential"), "ipapi_is": _remote(vpn=True)}
        s = _score(HOME, mode="online", answers=answers, allowed=["proxycheck", "ipapi_is"])
        assert s["flags"]["vpn"] is True and s["verdict"] == "poor"

    def test_an_answer_from_a_source_turned_off_is_ignored(self, lists):
        s = _score(HOME, mode="online", answers={"ipapi_is": _remote(vpn=True)}, allowed=["proxycheck"])
        assert s["flags"]["vpn"] is False and "ipapi_is" not in [x["id"] for x in s["sources"]]

    def test_an_answer_past_its_ttl_still_counts_but_is_not_fresh(self, lists):
        # A paused or spent source cannot renew it, and nothing is queued: the
        # verdict keeps the old answer, but the state must not say "fresh".
        old = _remote(type="residential")
        old["at"] = ip_quality.time.time() - 5 * 86400
        s = _score(HOME, mode="online", answers={"proxycheck": old}, allowed=["proxycheck"])
        assert (s["state"], s["verdict"], s["reasons"]) == ("local_only", "good", ["residential"])
        assert s["checked_at"] is not None

    def test_a_failed_remote_source_leaves_local_only(self, lists):
        failed = {"proxycheck": {"ok": False, "at": 1.0, "next_at": 10**12, "data": None}}
        s = _score(HOME, mode="online", answers=failed, allowed=["proxycheck"])
        assert s["state"] == "local_only" and s["verdict"] == "fair"

    def test_off_scores_nothing(self, lists):
        s = _score(DC, mode="off")
        assert (s["verdict"], s["state"], s["score"]) == ("unknown", "off", None)

    def test_a_private_address_is_not_public(self, lists):
        s = ip_quality.score("10.0.0.5", local=None, answers=None)
        assert (s["ip"], s["state"], s["verdict"]) == (None, "not_public", "unknown")
        assert ip_quality.score("100.64.0.9", local=None, answers=None)["state"] == "not_public"

    def test_no_table_and_no_lists_is_unknown(self, world):
        s = _score(HOME)
        assert (s["verdict"], s["score"], s["reasons"]) == ("unknown", None, ["no_data"])

    def test_every_value_is_in_its_enum(self, lists):
        for ip in (HOME, DC, TOR, DROP, IPSUM, VPN_ASN_IP, GUESS, HOME6):
            s = _score(ip)
            assert s["verdict"] in ip_quality.VERDICTS and s["ip_type"] in ip_quality.TYPES

    def test_legacy_shape(self, lists):
        assert ip_quality.legacy(_score(DC)) == {
            "ip_type": "hosting",
            "quality": "poor",
            "is_residential": False,
            "is_hosting": True,
            "is_proxy": False,
            "source": "local",
            "checked": True,
        }
        assert ip_quality.legacy(_score(VPN_ASN_IP))["ip_type"] == "proxy"
        assert ip_quality.legacy(_score(HOME))["quality"] == "caution"


# ---------------------------------------------------------------------------
# Remote sources
# ---------------------------------------------------------------------------


def _resp(status=200, payload=None, headers=None, url="https://example.invalid/"):
    return httpx.Response(
        status, json=payload if payload is not None else {}, headers=headers or {}, request=httpx.Request("GET", url)
    )


class TestParsers:
    def test_proxycheck(self):
        payload = {
            "status": "ok",
            HOME: {
                "network": {"type": "Residential"},
                "detections": {"proxy": False, "vpn": False, "tor": False, "hosting": False, "risk": 5},
            },
        }
        out = ip_quality._parse_proxycheck(HOME, payload)
        assert out["type"] == "residential" and out["vpn"] is False and out["risk"] == 5

    def test_proxycheck_quota_is_a_rate_limit(self):
        with pytest.raises(ip_quality.RateLimited):
            ip_quality._parse_proxycheck(HOME, {"status": "denied", "message": "Daily query limit reached."})

    def test_ipapi_keyed(self):
        payload = {"is_datacenter": True, "is_vpn": False, "is_abuser": True, "asn": {"type": "hosting"}}
        out = ip_quality._parse_ipapi(payload)
        assert (out["type"], out["hosting"], out["abuser"]) == ("hosting", True, True)

    def test_ipapi_keyless_is_a_failed_answer_not_a_clean_one(self):
        with pytest.raises(ValueError):
            ip_quality._parse_ipapi({"ip": HOME, "asn": "AS64499 EXAMPLE", "company": "EXAMPLE"})

    def test_abuseipdb(self):
        payload = {"data": {"abuseConfidenceScore": 72, "usageType": "Data Center/Web Hosting/Transit", "isTor": False}}
        out = ip_quality._parse_abuseipdb(payload)
        assert (out["abuse_score"], out["type"], out["hosting"], out["tor"]) == (72, "hosting", True, False)
        payload["data"]["usageType"] = "Fixed Line ISP"
        assert ip_quality._parse_abuseipdb(payload)["type"] == "residential"


class _FakeClient:
    """Records what would be sent; answers from a list."""

    def __init__(self, answers):
        self.answers = list(answers)
        self.sent = []

    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False

    def get(self, url, params=None, headers=None):
        self.sent.append(("GET", url, params, headers, None))
        return self.answers.pop(0)

    def post(self, url, json=None):
        self.sent.append(("POST", url, None, None, json))
        return self.answers.pop(0)


class TestLookupRemote:
    def _run(self, monkeypatch, sources, answers, now=1_000_000.0):
        client = _FakeClient(answers)
        monkeypatch.setattr(ip_quality.httpx, "Client", lambda **kw: client)
        asked = ip_quality.lookup_remote(HOME, sources, now=now)
        return asked, client

    def test_only_the_address_is_sent_and_keys_stay_out_of_urls(self, monkeypatch):
        pc = {"status": "ok", HOME: {"network": {"type": "Residential"}, "detections": {}}}
        sources = [
            (ip_quality.SOURCES["proxycheck"], ""),
            (ip_quality.SOURCES["ipapi_is"], "ipapi-secret"),
            (ip_quality.SOURCES["abuseipdb"], "abuse-secret"),
        ]
        asked, client = self._run(
            monkeypatch, sources, [_resp(payload=pc), _resp(payload={"is_vpn": False}), _resp(payload={})]
        )
        assert asked == ["proxycheck", "ipapi_is", "abuseipdb"]
        (m1, u1, p1, _h1, _b1), (m2, u2, _p2, _h2, b2), (m3, u3, p3, h3, _b3) = client.sent
        assert u1 == f"https://proxycheck.io/v3/{HOME}" and p1 == {}
        assert (m2, u2, b2) == ("POST", "https://api.ipapi.is", {"q": HOME, "key": "ipapi-secret"})
        assert u3.startswith("https://api.abuseipdb.com/") and h3["Key"] == "abuse-secret"
        assert "secret" not in u2 + u3 and p3["ipAddress"] == HOME
        got = ip_quality.cached_answers([HOME])[HOME]
        assert got["proxycheck"]["ok"] and got["proxycheck"]["data"]["type"] == "residential"
        assert got["abuseipdb"]["ok"] is False  # no data: a failure, retried later

    def test_a_fresh_answer_is_not_asked_again(self, monkeypatch):
        pc = {"status": "ok", HOME: {"network": {"type": "Residential"}, "detections": {}}}
        src = [(ip_quality.SOURCES["proxycheck"], "")]
        self._run(monkeypatch, src, [_resp(payload=pc)])
        asked, client = self._run(monkeypatch, src, [], now=1_000_000.0 + 3600)
        assert asked == [] and client.sent == []
        asked, _ = self._run(monkeypatch, src, [_resp(payload=pc)], now=1_000_000.0 + ip_quality.REMOTE_TTL + 1)
        assert asked == ["proxycheck"]

    def test_failures_back_off_doubling(self, monkeypatch):
        src = [(ip_quality.SOURCES["proxycheck"], "")]
        t0 = 1_000_000.0
        self._run(monkeypatch, src, [_resp(500)], now=t0)
        assert ip_quality.cached_answers([HOME])[HOME]["proxycheck"]["next_at"] == t0 + ip_quality.FAIL_BACKOFF
        self._run(monkeypatch, src, [_resp(500)], now=t0 + ip_quality.FAIL_BACKOFF)
        nxt = ip_quality.cached_answers([HOME])[HOME]["proxycheck"]["next_at"]
        assert nxt == t0 + ip_quality.FAIL_BACKOFF + 2 * ip_quality.FAIL_BACKOFF

    def test_a_429_pauses_the_source_for_everyone(self, monkeypatch):
        src = [(ip_quality.SOURCES["proxycheck"], "")]
        t0 = ip_quality.time.time()
        self._run(monkeypatch, src, [_resp(429, headers={"Retry-After": "7200"})], now=t0)
        assert ip_quality.source_status()["proxycheck"]["paused_for"] > 0
        client = _FakeClient([])
        monkeypatch.setattr(ip_quality.httpx, "Client", lambda **kw: client)
        assert ip_quality.lookup_remote(DC, src, now=t0 + 60) == [] and client.sent == []
        assert ip_quality._budget_take(ip_quality.SOURCES["proxycheck"], "", t0 + 7201)

    def test_the_daily_cap_holds_and_resets_at_utc_midnight(self):
        src = ip_quality.SOURCES["proxycheck"]
        day = 1_000_000.0 - (1_000_000.0 % 86400) + 3600
        assert sum(ip_quality._budget_take(src, "", day) for _ in range(200)) == src.cap_keyless
        assert ip_quality._budget_take(src, "", day + 86400)
        assert sum(ip_quality._budget_take(ip_quality.SOURCES["ipapi_is"], "", day) for _ in range(3)) == 0

    def test_purge_drops_addresses_not_seen_for_a_month(self, monkeypatch):
        pc = {"status": "ok", HOME: {"network": {"type": "Residential"}, "detections": {}}}
        self._run(monkeypatch, [(ip_quality.SOURCES["proxycheck"], "")], [_resp(payload=pc)], now=1_000_000.0)
        ip_quality.mark_seen([HOME], now=1_000_000.0)
        assert ip_quality.purge(now=1_000_000.0 + 86400) == 0
        assert ip_quality.purge(now=1_000_000.0 + ip_quality.KEEP_SECONDS + 1) == 1
        assert ip_quality.cached_answers([HOME])[HOME] == {}


# ---------------------------------------------------------------------------
# Queue and the async read
# ---------------------------------------------------------------------------


def _run(fn):
    async def go():
        await database.init_db()
        try:
            out = await fn()
            await ip_quality.drain()
            return out
        finally:
            await database.close_shared()

    return asyncio.run(go())


class TestQueue:
    def test_local_mode_queues_nothing_and_sends_nothing(self, lists, monkeypatch):
        called = MagicMock()
        monkeypatch.setattr(ip_quality, "lookup_remote", called)

        async def go():
            found = await ip_quality.scores({HOME: None, DC: None})
            ip_quality.queue(HOME)
            return found

        found = _run(go)
        called.assert_not_called()
        assert found[DC]["verdict"] == "poor" and found[HOME]["state"] == "local_only"

    def test_online_mode_looks_up_in_the_background(self, lists, monkeypatch):
        seen = []

        def fake(ip, sources, now=None, force=False):
            seen.append((ip, [s.id for s, _k in sources]))
            ip_quality._record(ip, "proxycheck", ip_quality._norm(type="residential"), now=ip_quality.time.time())
            return ["proxycheck"]

        monkeypatch.setattr(ip_quality, "lookup_remote", fake)

        async def go():
            await database.set_config("ip_checks", "online")
            first = await ip_quality.scores({HOME: None})
            await ip_quality.drain()
            second = await ip_quality.scores({HOME: None})
            return first, second

        first, second = _run(go)
        assert first[HOME]["state"] == "pending"
        assert seen == [(HOME, ["proxycheck"])]
        assert second[HOME]["state"] == "fresh" and second[HOME]["verdict"] == "good"

    def test_the_queue_is_bounded_and_dedupes(self, monkeypatch):
        monkeypatch.setattr(ip_quality, "_remote_possible", True)
        monkeypatch.setattr(ip_quality, "_ensure_worker", lambda: None)
        monkeypatch.setattr(ip_quality, "QUEUE_MAX", 2)
        for ip in (HOME, HOME, DC, TOR, "10.0.0.1"):
            ip_quality.queue(ip)
        assert list(ip_quality._queue) == [HOME, DC]


# ---------------------------------------------------------------------------
# Routes
# ---------------------------------------------------------------------------


def _worker(wid, ip, network=None, phone=False):
    info = {"egress_ip": ip}
    if network:
        info["egress_network_type"] = network
    if phone:
        info["device_type"] = "android"
    return {
        "id": wid,
        "client_id": f"cid-{wid}",
        "name": f"box-{wid}",
        "status": "online",
        "url": "",
        "system_info": json.dumps(info),
        "containers": "[]",
        "apps": "[]",
    }


class TestRoutes:
    def test_workers_get_their_own_line_scored_phones_do_not(self, lists):
        rows = [_worker(1, HOME, "residential"), _worker(2, DC), _worker(3, HOME, phone=True)]

        async def go():
            with (
                patch.object(main.database, "list_workers", AsyncMock(return_value=rows)),
                patch.object(main, "_require_auth_api", lambda r: {"r": "owner"}),
            ):
                return await main.api_list_workers(MagicMock())

        out = {w["id"]: w for w in _run(go)}
        assert out[1]["egress_score"]["verdict"] == "good"
        assert out[2]["egress_score"]["verdict"] == "poor"
        assert out[3]["egress_score"] is None

    def test_proxies_get_their_exit_scored(self, lists):
        async def go():
            pid = await database.create_proxy(
                proxies.clean_definition({"name": "P", "kind": "socks5", "host": "p.example.net", "port": 1080})
            )
            await database.update_proxy_state(pid, {"last_exit_ip": DC})
            with patch.object(main.database, "list_workers", AsyncMock(return_value=[])):
                return (await main.api_list_proxies(MagicMock(), {}))["proxies"][0]

        card = _run(go)
        assert card["ip_score"]["ip"] == DC and card["ip_score"]["verdict"] == "poor"
        assert card["ip_quality"]["ip_type"] == "hosting"

    def test_egress_groups_carry_the_score(self, lists):
        async def go():
            with (
                patch.object(main, "_require_auth_api", lambda r: None),
                patch.object(main.database, "list_workers", AsyncMock(return_value=[_worker(1, TOR)])),
            ):
                return await main.api_fleet_egress_groups(MagicMock())

        group = _run(go)["groups"][0]
        assert group["ip_score"]["verdict"] == "poor" and "tor_exit" in group["ip_score"]["reasons"]

    def test_ip_scores_lists_every_known_egress(self, lists):
        from app.routers import ip_checks

        async def go():
            pid = await database.create_proxy(
                proxies.clean_definition({"name": "P", "kind": "socks5", "host": "p.example.net", "port": 1080})
            )
            await database.update_proxy_state(pid, {"last_exit_ip": DC})
            with (
                patch.object(ip_checks.deps, "_require_auth_api", lambda r: {"r": "owner"}),
                patch.object(ip_checks.database, "list_workers", AsyncMock(return_value=[_worker(1, HOME)])),
            ):
                return await ip_checks.api_ip_scores(MagicMock())

        out = _run(go)
        assert out["mode"] == "local" and set(out["scores"]) == {HOME, DC}

    def test_refresh_only_for_a_known_egress(self, lists):
        from fastapi import HTTPException

        from app.routers import ip_checks

        async def go(ip):
            with (
                patch.object(ip_checks.deps, "_require_owner", lambda r: None),
                patch.object(ip_checks.database, "list_workers", AsyncMock(return_value=[_worker(1, HOME)])),
            ):
                return await ip_checks.api_ip_scores_refresh(MagicMock(), ip_checks.RefreshBody(ip=ip))

        assert _run(lambda: go(HOME))["ip"] == HOME
        with pytest.raises(HTTPException) as err:
            _run(lambda: go(TOR))
        assert err.value.status_code == 404

    def test_settings_view_never_returns_a_key(self, lists):
        from app.routers import ip_checks

        async def go():
            await database.set_config("ip_checks_ipapi_api_key", "very-secret-key")
            with patch.object(ip_checks.deps, "_require_owner", lambda r: None):
                return await ip_checks.api_ip_checks(MagicMock())

        out = _run(go)
        assert "very-secret-key" not in json.dumps(out)
        ipapi = next(s for s in out["sources"] if s["id"] == "ipapi_is")
        assert ipapi["key_set"] is True and ipapi["key_required"] is True and out["mode"] == "local"

    def test_the_setting_is_validated(self, lists):
        from fastapi import HTTPException

        async def go(value):
            body = SimpleNamespace(data={"ip_checks": value}, expected_tariff=None)
            return await main.api_set_config(MagicMock(), body, {})

        assert _run(lambda: go("Online"))["status"] == "saved"
        with pytest.raises(HTTPException) as err:
            _run(lambda: go("everything"))
        assert err.value.status_code == 400


# ---------------------------------------------------------------------------
# Review fixes (work/f1/reviews/1.md)
# ---------------------------------------------------------------------------


def _mock_http(monkeypatch, handler):
    """Every httpx.Client in ip_quality answers from ``handler`` in process. Returns the URLs it was asked."""
    seen = []

    def record(request):
        seen.append(str(request.url))
        return handler(request)

    monkeypatch.setattr(httpx.Client, "send", _REAL_SEND)
    monkeypatch.setattr(
        ip_quality.httpx, "Client", lambda **kw: _REAL_CLIENT(transport=httpx.MockTransport(record), **kw)
    )
    return seen


ONLINE = {"ip_checks": "online"}
PC = ip_quality.SOURCES["proxycheck"]


class TestVerdictRules:
    def test_the_worker_saying_residential_beats_the_as_name_guess(self, lists):
        s = _score(GUESS, hint=egress.RESIDENTIAL)
        assert (s["verdict"], s["ip_type"], s["reasons"]) == ("good", "residential", ["worker_says_residential"])

    def test_a_vpn_exit_is_never_a_home_line_even_if_the_worker_says_so(self, lists):
        s = _score(VPN_ASN_IP, hint=egress.RESIDENTIAL)
        assert s["verdict"] == "poor" and s["ip_type"] != "residential"
        assert "worker_says_residential" not in s["reasons"]

    def test_a_tor_exit_on_a_home_line_does_not_invent_a_hosting_flag(self, lists):
        s = _score(HOME, mode="online", answers={"abuseipdb": _remote(tor=True)}, allowed=["abuseipdb"])
        assert s["verdict"] == "poor" and s["ip_type"] == "hosting"
        assert s["flags"]["tor"] is True and s["flags"]["hosting"] is False

    def test_the_worker_saying_hosting_sets_the_hosting_flag(self, lists):
        assert _score(HOME, hint=egress.HOSTING)["flags"]["hosting"] is True

    def test_the_abuse_flag_agrees_with_the_reasons(self, lists):
        s = _score(HOME, mode="online", answers={"abuseipdb": _remote(abuse_score=30)}, allowed=["abuseipdb"])
        assert "abuse_reported" in s["reasons"] and s["flags"]["abuse"] is True
        for ip in (DROP, IPSUM):
            assert _score(ip)["flags"]["abuse"] is True
        # High risk is its own reason and does not set abuse.
        s = _score(HOME, mode="online", answers={"proxycheck": _remote(risk=80)}, allowed=["proxycheck"])
        assert "high_risk" in s["reasons"] and s["flags"]["abuse"] is not True


class TestScoreInTheBand:
    def test_single_findings_are_not_on_the_band_edge(self, lists):
        assert _score(HOME)["score"] == 63  # residential_asn
        assert _score(GUESS)["score"] == 59  # hosting_guess
        assert _score(DC)["score"] == 27  # hosting_list
        assert _score(IPSUM)["score"] == 27  # ipsum_listed on an ISP network
        assert _score(VPN_ASN_IP)["score"] == 29
        biz = _score(HOME, mode="online", answers={"proxycheck": _remote(type="business")}, allowed=["proxycheck"])
        assert biz["score"] == 62

    def test_more_and_stronger_findings_give_a_lower_number(self, lists):
        # TOR is on the Tor list and in the datacenter range; DROP is on DROP
        # with a hosting-like AS name; DC is only in the datacenter range.
        assert _score(TOR)["score"] < _score(DROP)["score"] < _score(DC)["score"]
        poor = [ip_quality.band_score("poor", raw) for raw in range(100, -200, -10)]
        fair = [ip_quality.band_score("fair", raw) for raw in range(100, -10, -10)]
        assert poor == sorted(poor, reverse=True) and fair == sorted(fair, reverse=True)
        assert (poor[0], poor[-1], fair[0], fair[-1]) == (39, 0, 69, 40)
        assert ip_quality.band_score("good", 97) == 97 and ip_quality.band_score("good", 10) == 70


class TestPending:
    def _scores(self, monkeypatch, setup):
        called = MagicMock()
        monkeypatch.setattr(ip_quality, "lookup_remote", called)

        async def go():
            setup()
            first = await ip_quality.scores({HOME: None}, ONLINE)
            again = ip_quality.queue(HOME)  # what the next heartbeat does
            return first, again, list(ip_quality._queue), ip_quality._worker

        first, again, queued, worker = _run(go)
        called.assert_not_called()
        return first[HOME], again, queued, worker

    def test_a_paused_source_is_local_only_and_not_queued(self, lists, monkeypatch):
        s, again, queued, worker = self._scores(
            monkeypatch, lambda: ip_quality._pause(PC, 3600, ip_quality.time.time())
        )
        assert s["state"] == "local_only" and not again and queued == [] and worker is None

    def test_a_spent_daily_cap_is_local_only_and_not_queued(self, lists, monkeypatch):
        def spend():
            now = ip_quality.time.time()
            while ip_quality._budget_take(PC, "", now):
                pass

        s, again, queued, worker = self._scores(monkeypatch, spend)
        assert s["state"] == "local_only" and not again and queued == [] and worker is None

    def test_failure_backoff_is_local_only_and_not_queued(self, lists, monkeypatch):
        s, again, queued, worker = self._scores(
            monkeypatch, lambda: ip_quality._record(HOME, "proxycheck", None, now=ip_quality.time.time())
        )
        assert s["state"] == "local_only" and not again and queued == [] and worker is None

    def test_a_stale_answer_with_a_paused_source_is_local_only(self, lists, monkeypatch):
        def setup():
            now = ip_quality.time.time()
            ip_quality._record(HOME, "proxycheck", ip_quality._norm(type="residential"), now=now - 5 * 86400)
            ip_quality._pause(PC, 3600, now)

        s, again, queued, worker = self._scores(monkeypatch, setup)
        assert s["state"] == "local_only" and s["verdict"] == "good"
        assert not again and queued == [] and worker is None

    def test_the_operator_url_alone_does_not_keep_it_pending(self, lists, monkeypatch):
        monkeypatch.setenv("CASHPILOT_IP_REPUTATION_URL", "https://rep.example.net/?q={ip}")
        monkeypatch.setattr(ipgeo, "cached_ip_quality", lambda ip: None)

        async def go():
            return (await ip_quality.scores({HOME: None}, {"ip_checks": "local"}))[HOME]

        s = _run(go)
        assert s["state"] == "local_only" and list(ip_quality._queue) == []


class TestForce:
    def test_force_skips_the_ttl_once_per_ten_minutes(self, lists, monkeypatch):
        pc = {"status": "ok", HOME: {"network": {"type": "Residential"}, "detections": {}}}
        seen = _mock_http(monkeypatch, lambda req: httpx.Response(200, json=pc))
        # The consumer waits until "during" is read, or it may finish first and
        # the address is no longer in flight (a race, not a bug).
        gate = None

        async def config_after_gate():
            await gate.wait()
            return ONLINE

        monkeypatch.setattr(database, "get_config", config_after_gate)

        async def go():
            nonlocal gate
            gate = asyncio.Event()
            ip_quality._record(HOME, "proxycheck", ip_quality._norm(type="residential"), now=ip_quality.time.time())
            fresh = (await ip_quality.scores({HOME: None}, ONLINE))[HOME]
            plain = ip_quality.queue(HOME)
            forced = ip_quality.queue(HOME, force=True)
            during = (await ip_quality.scores({HOME: None}, ONLINE, refresh=False))[HOME]
            gate.set()
            await ip_quality.drain()
            second = ip_quality.queue(HOME, force=True)
            return fresh, plain, forced, during, second

        fresh, plain, forced, during, second = _run(go)
        assert fresh["state"] == "fresh" and plain is False
        assert forced is True and during["state"] == "pending"
        assert len(seen) == 1 and seen[0].startswith(f"https://proxycheck.io/v3/{HOME}")
        assert second is False  # inside 10 minutes: a plain queue, and the answer is fresh

    def test_force_never_skips_a_pause_or_a_backoff(self, lists, monkeypatch):
        seen = _mock_http(monkeypatch, lambda req: httpx.Response(500))
        now = ip_quality.time.time()
        ip_quality._record(HOME, "proxycheck", None, now=now)
        assert ip_quality.lookup_remote(HOME, [(PC, "")], now=now + 1, force=True) == []
        ip_quality._pause(PC, 3600, now)
        assert ip_quality.lookup_remote(DC, [(PC, "")], now=now + 1, force=True) == []
        assert seen == []

    def test_force_waits_for_a_backoff_after_an_older_good_answer(self, lists, monkeypatch):
        # A failed re-fetch keeps the old good answer (ok) and sets the backoff.
        seen = _mock_http(monkeypatch, lambda req: httpx.Response(500))
        now = ip_quality.time.time()
        ip_quality._record(HOME, "proxycheck", ip_quality._norm(type="residential"), now=now - 25 * 3600)
        ip_quality._record(HOME, "proxycheck", None, now=now)
        answers, budget = ip_quality.read_cache([HOME])
        got = answers[HOME]
        assert got["proxycheck"]["ok"] is True and got["proxycheck"]["fails"] == 1
        backoff_end = now + ip_quality.FAIL_BACKOFF
        assert ip_quality.plan(got, [(PC, "")], budget, now + 1, force=True) == ([], backoff_end)
        assert ip_quality.lookup_remote(HOME, [(PC, "")], now=now + 1, force=True) == []
        assert seen == []
        # Once the backoff is over, a forced lookup asks again.
        assert ip_quality.plan(got, [(PC, "")], budget, backoff_end, force=True)[0] == ["proxycheck"]


class TestWorkerLifecycle:
    def _stuck(self, monkeypatch):
        async def never():
            await asyncio.Event().wait()

        monkeypatch.setattr(database, "get_config", never)
        monkeypatch.setattr(ip_quality, "_remote_possible", True)

    def test_stop_cancels_and_awaits_the_worker_without_a_database(self, monkeypatch):
        self._stuck(monkeypatch)

        async def go():
            ip_quality.queue(HOME)
            ip_quality.queue(DC)
            task = ip_quality._worker
            await asyncio.sleep(0)
            await ip_quality.stop()
            return task

        task = asyncio.run(go())
        assert task.cancelled() and ip_quality._worker is None and list(ip_quality._queue) == []

    def test_clear_queue_cancels_a_running_worker(self, monkeypatch):
        self._stuck(monkeypatch)

        async def go():
            ip_quality.queue(HOME)
            task = ip_quality._worker
            await asyncio.sleep(0)
            ip_quality.clear_queue()
            await asyncio.sleep(0)
            return task.cancelled()  # checked inside the loop: asyncio.run cancels leftovers anyway

        assert asyncio.run(go()) is True


class TestWarmUp:
    def test_clear_queue_goes_back_to_the_state_after_a_restart(self):
        ip_quality.note_config(ONLINE)
        ip_quality.clear_queue()
        assert ip_quality.online() is None

    def test_before_any_config_is_read_nothing_is_queued(self, lists, monkeypatch):
        called = MagicMock()
        monkeypatch.setattr(ip_quality, "lookup_remote", called)
        assert ip_quality.online() is None  # as at import, after a restart

        async def go():
            await database.set_config("ip_checks", "online")
            return ip_quality.queue(HOME), ip_quality.queue(DC, force=True), ip_quality._worker

        took, forced, worker = _run(go)
        assert (took, forced, worker) == (False, False, None) and list(ip_quality._queue) == []
        called.assert_not_called()

    def test_once_the_config_is_read_online_mode_looks_up(self, lists, monkeypatch):
        seen = []
        monkeypatch.setattr(ip_quality, "lookup_remote", lambda ip, src, now=None, force=False: seen.append(ip) or [])

        async def go():
            await database.set_config("ip_checks", "online")
            await ip_quality.scores({DC: None})  # a page load reads the config
            ip_quality.queue(HOME)

        _run(go)
        assert HOME in seen and ip_quality.online() is True

    def test_the_env_online_needs_no_config_read(self, monkeypatch):
        monkeypatch.setattr(ip_quality, "_ensure_worker", MagicMock())
        monkeypatch.setenv("CASHPILOT_IP_CHECKS", "online")
        assert ip_quality.queue(HOME) is True and list(ip_quality._queue) == [HOME]

    def test_known_off_queues_nothing(self, monkeypatch):
        monkeypatch.setattr(ip_quality, "_ensure_worker", MagicMock())
        ip_quality.note_config({"ip_checks": "local"})
        assert ip_quality.queue(HOME) is False and list(ip_quality._queue) == []

    def test_online_applies_the_env_live(self, monkeypatch):
        ip_quality.note_config(ONLINE)
        assert ip_quality.online() is True
        for env, want in (("off", False), ("local", False), ("nonsense", True)):
            monkeypatch.setenv("CASHPILOT_IP_CHECKS", env)
            assert ip_quality.online() is want
        ip_quality.note_config({"ip_checks": "local"})
        monkeypatch.setenv("CASHPILOT_IP_CHECKS", "online")
        assert ip_quality.online() is True


class TestReadCost:
    def _seen_at(self, ip):
        conn = sqlite3.connect(str(ip_quality.cache_path()))
        try:
            return conn.execute("SELECT at FROM seen WHERE ip = ?", (ip,)).fetchone()[0]
        finally:
            conn.close()

    def test_mark_seen_writes_at_most_hourly(self):
        t = 2_000_000.0
        ip_quality.mark_seen([HOME], now=t)
        ip_quality.mark_seen([HOME], now=t + 60)
        assert self._seen_at(HOME) == t
        ip_quality.mark_seen([HOME], now=t + ip_quality.SEEN_EVERY)
        assert self._seen_at(HOME) == t + ip_quality.SEEN_EVERY

    def test_scores_reads_the_cache_under_the_normal_form(self, lists, monkeypatch):
        monkeypatch.setattr(ip_quality, "lookup_remote", MagicMock())
        raw = "2001:0db8::10"

        async def go():
            ip_quality._record(HOME6, "proxycheck", ip_quality._norm(type="residential"), now=ip_quality.time.time())
            found = await ip_quality.scores({raw: None, f" {HOME} ": None, "10.0.0.1": None}, ONLINE)
            return found, list(ip_quality._queue)

        out, queued = _run(go)
        assert set(out) == {raw, f" {HOME} ", "10.0.0.1"}
        assert out[raw]["ip"] == HOME6 and out[raw]["state"] == "fresh" and out[raw]["verdict"] == "good"
        assert out[f" {HOME} "]["ip"] == HOME and out["10.0.0.1"]["state"] == "not_public"
        assert queued == [HOME]


class TestListSafety:
    def test_a_network_broader_than_a_slash_8_or_16_is_refused(self, world):
        spec = dataclasses.replace(ip_quality.LISTS["dc"], min_rows=1)
        n = ip_quality.build_list(spec, ["0.0.0.0/0\n10.0.0.0/7\n::/0\n2001:db8::/15\n198.51.100.0/24\n"])
        assert n == 1
        sig = ip_quality.local_signals([HOME, HOME6, DC])
        assert sig[HOME]["in"]["dc"] is False and sig[HOME6]["in"]["dc"] is False and sig[DC]["in"]["dc"] is True

    def test_asns_out_of_range_are_refused_and_capped(self, world, monkeypatch):
        spec = dataclasses.replace(ip_quality.LISTS["dc_asn"], min_rows=1)
        assert ip_quality.build_list(spec, ["AS0\nAS4294967296\nAS64511\n"]) == 1
        drop = dataclasses.replace(ip_quality.LISTS["drop_asn"], min_rows=1)
        assert ip_quality.build_list(drop, ['{"asn": true}\n{"asn": -5}\n{"asn": 64512}\n']) == 1
        monkeypatch.setattr(ip_quality, "MAX_LIST_ROWS", 2)
        with pytest.raises(ValueError):
            ip_quality.build_list(spec, ["AS64511\nAS64512\nAS64513\n"])

    def test_build_list_makes_its_folder_and_drops_a_stale_journal(self, world):
        spec = dataclasses.replace(ip_quality.LISTS["tor"], min_rows=1)
        target = world / "new" / "ipq-tor.sqlite"
        assert ip_quality.build_list(spec, [f"{TOR}\n"], target) == 1
        journal = target.with_suffix(".sqlite.tmp")
        journal = journal.with_name(journal.name + "-journal")
        journal.write_bytes(b"stale")
        ip_quality.build_list(spec, [f"{TOR}\n"], target)
        assert target.is_file() and not journal.exists()

    def test_a_list_redirect_off_https_is_never_sent(self, world, monkeypatch):
        def handler(req):
            if req.url.scheme == "https":
                return httpx.Response(302, headers={"Location": "http://lists.example.net/plain"})
            return httpx.Response(200, text="198.51.100.1\n")

        seen = _mock_http(monkeypatch, handler)
        with pytest.raises(ValueError):
            ip_quality._fetch_text("https://lists.example.net/list.txt")
        assert seen == ["https://lists.example.net/list.txt"]

    def test_the_size_cap_reads_in_small_chunks_and_stops_early(self, world, monkeypatch):
        monkeypatch.setattr(ip_quality, "MAX_LIST_BYTES", 200 * 1024)
        sizes = []
        real_iter = httpx.Response.iter_bytes

        def spy(self, chunk_size=None):
            sizes.append(chunk_size)
            return real_iter(self, chunk_size=chunk_size)

        monkeypatch.setattr(httpx.Response, "iter_bytes", spy)
        sent = []

        def body():
            for _ in range(64):
                sent.append(1)
                yield b"1" * 65536

        _mock_http(monkeypatch, lambda req: httpx.Response(200, content=body()))
        with pytest.raises(ValueError):
            ip_quality._fetch_text("https://lists.example.net/big.txt")
        assert sizes == [ip_quality.LIST_CHUNK] and len(sent) < 10


class TestRemoteSafety:
    def test_a_redirect_is_a_failed_answer_and_is_not_followed(self, world, monkeypatch):
        seen = _mock_http(
            monkeypatch,
            lambda req: httpx.Response(307, headers={"Location": "https://other.example.net/steal"}),
        )
        now = 1_000_000.0
        assert ip_quality.lookup_remote(HOME, [(ip_quality.SOURCES["abuseipdb"], "secret")], now=now) == ["abuseipdb"]
        assert len(seen) == 1 and seen[0].startswith("https://api.abuseipdb.com/")
        got = ip_quality.cached_answers([HOME])[HOME]["abuseipdb"]
        assert got["ok"] is False and got["next_at"] == now + ip_quality.FAIL_BACKOFF

    def test_a_request_to_another_host_is_refused_before_it_is_sent(self):
        with pytest.raises(ValueError):
            ip_quality._known_hosts_only(httpx.Request("GET", "https://other.example.net/"))
        with pytest.raises(ValueError):
            ip_quality._known_hosts_only(httpx.Request("GET", "http://proxycheck.io/v3/x"))
        ip_quality._known_hosts_only(httpx.Request("GET", "https://proxycheck.io/v3/x"))


class TestParserEdges:
    def test_ipapi_errors(self):
        with pytest.raises(ip_quality.RateLimited):
            ip_quality._parse_ipapi({"error": "Daily API request limit exceeded"})
        with pytest.raises(ValueError):
            ip_quality._parse_ipapi({"error": "Invalid API key"})

    def test_abuseipdb_errors(self):
        with pytest.raises(ip_quality.RateLimited):
            ip_quality._parse_abuseipdb({"errors": [{"detail": "Daily rate limit of 1000 requests exceeded"}]})
        with pytest.raises(ip_quality.RateLimited):
            ip_quality._parse_abuseipdb({"errors": [{"detail": "Too many", "status": 429}]})
        with pytest.raises(ValueError):
            ip_quality._parse_abuseipdb({"errors": [{"detail": "Authentication failed", "status": 401}]})
        with pytest.raises(ValueError):
            ip_quality._parse_abuseipdb({"data": {"usageType": "Fixed Line ISP"}})

    def test_abuseipdb_cdn_is_hosting(self):
        out = ip_quality._parse_abuseipdb(
            {"data": {"abuseConfidenceScore": 0, "usageType": "Content Delivery Network"}}
        )
        assert out["type"] == "hosting"

    @pytest.mark.parametrize("kind", ["Education", "Government", "Military"])
    def test_proxycheck_types(self, kind):
        payload = {"status": "ok", HOME: {"network": {"type": kind}, "detections": {}}}
        assert ip_quality._parse_proxycheck(HOME, payload)["type"] == "business"

    def test_proxycheck_empty_entry_and_bool_risk(self):
        with pytest.raises(ValueError):
            ip_quality._parse_proxycheck(HOME, {"status": "ok", HOME: {}})
        payload = {"status": "ok", HOME: {"network": {"type": "Residential"}, "detections": {"risk": True}}}
        assert ip_quality._parse_proxycheck(HOME, payload)["risk"] is None


class TestScoreFor:
    def test_the_same_object_as_scores(self, lists):
        async def go():
            return await ip_quality.score_for(DC), (await ip_quality.scores({DC: None}))[DC]

        one, many = _run(go)
        assert one == many and one["verdict"] == "poor"

    def test_it_queues_when_due(self, lists, monkeypatch):
        monkeypatch.setattr(ip_quality, "lookup_remote", MagicMock(return_value=[]))

        async def go():
            await database.set_config("ip_checks", "online")
            return await ip_quality.score_for(HOME, egress.RESIDENTIAL)

        s = _run(go)
        assert s["state"] == "pending" and s["verdict"] == "good"
        ip_quality.lookup_remote.assert_called_once()

    def test_it_never_raises(self, lists, monkeypatch):
        def broken(_ips):
            raise sqlite3.DatabaseError("disk image is malformed")

        monkeypatch.setattr(ip_quality, "local_signals", broken)

        async def go():
            return await ip_quality.score_for(f" {HOME} ")

        s = _run(go)
        assert (s["ip"], s["verdict"], s["score"], s["state"], s["mode"]) == (
            HOME,
            "unknown",
            None,
            "local_only",
            "local",
        )
        assert ip_quality.score_for.__doc__ and inspect.iscoroutinefunction(ip_quality.score_for)
        assert _run(lambda: ip_quality.score_for(None))["state"] == "not_public"


def test_a_force_refused_by_a_full_queue_is_not_spent(monkeypatch):
    monkeypatch.setattr(ip_quality, "_remote_possible", True)
    monkeypatch.setattr(ip_quality, "_ensure_worker", lambda: None)
    monkeypatch.setattr(ip_quality, "QUEUE_MAX", 1)
    ip_quality.queue(DC)
    assert ip_quality.queue(HOME, force=True) is False
    ip_quality._queue.clear()
    assert ip_quality.queue(HOME, force=True) is True and ip_quality._queue[HOME] is True


# ---------------------------------------------------------------------------
# Wiring fixes (work/f1/reviews/1.md): routes, ipgeo, the operator's URL
# ---------------------------------------------------------------------------


class TestWiring:
    def test_refresh_skips_a_fresh_answer_and_reports_pending(self, lists, monkeypatch):
        from app.routers import ip_checks

        monkeypatch.setattr(ip_quality, "_ensure_worker", lambda: None)

        async def go():
            await database.set_config("ip_checks", "online")
            # A good answer from a minute ago: a plain queue would skip it.
            ip_quality._record(HOME, "proxycheck", ip_quality._norm(type="residential"), now=ip_quality.time.time())
            with (
                patch.object(ip_checks.deps, "_require_owner", lambda r: None),
                patch.object(ip_checks.database, "list_workers", AsyncMock(return_value=[_worker(1, HOME)])),
            ):
                return await ip_checks.api_ip_scores_refresh(MagicMock(), ip_checks.RefreshBody(ip=HOME))

        out = _run(go)
        assert out["state"] == "pending" and ip_quality._queue.get(HOME) is True

    def test_the_settings_view_reads_its_files_off_the_event_loop(self, lists, monkeypatch):
        import threading

        from app.routers import ip_checks

        on_loop = {}

        def spy(name, real):
            def wrapped():
                on_loop[name] = threading.current_thread() is threading.main_thread()
                return real()

            return wrapped

        for mod, name in ((ip_quality, "source_status"), (ip_quality, "lists_status"), (ipgeo, "status")):
            monkeypatch.setattr(mod, name, spy(name, getattr(mod, name)))

        async def go():
            with patch.object(ip_checks.deps, "_require_owner", lambda r: None):
                return await ip_checks.api_ip_checks(MagicMock())

        out = _run(go)
        assert on_loop == {"source_status": False, "lists_status": False, "status": False}
        assert out["network_table"]["present"] is True and len(out["lists"]) == len(ip_quality.LISTS)

    def test_boxes_that_disagree_about_one_address_give_no_hint(self, lists):
        from app.routers import ip_checks

        rows = [
            _worker(1, HOME, "residential"),
            _worker(2, HOME, "hosting"),
            _worker(3, DC, "hosting"),
            _worker(4, DC),
        ]

        async def go():
            with patch.object(ip_checks.database, "list_workers", AsyncMock(return_value=rows)):
                known = await ip_checks.known_egresses()
            with (
                patch.object(main.database, "list_workers", AsyncMock(return_value=rows)),
                patch.object(main, "_require_auth_api", lambda r: {"r": "owner"}),
            ):
                return known, await main.api_list_workers(MagicMock())

        known, workers = _run(go)
        # A box with no hint does not disagree; two boxes that differ cancel out.
        assert known == {HOME: None, DC: "hosting"}
        scored = {w["id"]: w["egress_score"] for w in workers}
        assert "worker_says_hosting" not in scored[1]["reasons"] and scored[1] == scored[2]
        assert "worker_says_residential" not in scored[1]["reasons"]
        assert ip_quality.shared_hint(["residential", "residential", "unknown"]) == "residential"
        assert ip_quality.shared_hint(["unknown", None]) is None

    def test_local_mode_ignores_an_old_answer_from_the_operator_url(self, lists, monkeypatch):
        monkeypatch.setenv("CASHPILOT_IP_REPUTATION_URL", "https://rep.example.net/?q={ip}")
        cached = {"ip_type": "hosting", "is_hosting": True, "is_proxy": False, "checked": True}
        monkeypatch.setattr(ipgeo, "cached_ip_quality", lambda ip: dict(cached))

        async def go(mode):
            return (await ip_quality.scores({HOME: None}, {"ip_checks": mode}))[HOME]

        local = _run(lambda: go("local"))
        assert local["verdict"] == "fair" and all(s["id"] != "custom_url" for s in local["sources"])
        online = _run(lambda: go("online"))
        assert online["verdict"] == "poor" and any(s["id"] == "custom_url" for s in online["sources"])

    def test_the_network_table_download_never_follows_a_redirect_to_http(self, world, monkeypatch):
        def handler(request):
            if request.url.scheme == "https":
                return httpx.Response(302, headers={"Location": "http://iptoasn.example/t.gz"})
            return httpx.Response(200, content=b"never")

        seen = _mock_http(monkeypatch, handler)
        monkeypatch.setattr(ipgeo, "db_path", lambda: world / "ipgeo.sqlite")
        with pytest.raises(ValueError):
            ipgeo._download("https://iptoasn.example/t.gz")
        assert seen == ["https://iptoasn.example/t.gz"]
        assert not (world / "ipgeo.sqlite").exists()

    def test_the_operator_url_lookup_follows_no_redirect(self, world, monkeypatch):
        monkeypatch.setenv("CASHPILOT_IP_REPUTATION_URL", "https://rep.example.net/?q={ip}")
        asked = []

        def fake_get(url, **kw):
            asked.append(kw.get("follow_redirects"))
            return httpx.Response(
                302, headers={"Location": "http://rep.example.net/"}, request=httpx.Request("GET", url)
            )

        monkeypatch.setattr(ipgeo.httpx, "get", fake_get)
        out = ipgeo.classify_ip(HOME)
        assert asked == [False] and out["checked"] is False and out["ip_type"] == "unknown"


class TestCodeRabbitRegressions:
    """Regression tests for PR #1279 CodeRabbit Major and key Minor findings."""

    def test_major1_saving_off_during_first_provider_stops_remaining_providers(self, monkeypatch):
        """Major #1: saving Off while provider 1 responds must stop provider 2 from starting."""
        called: list[str] = []

        def fake_proxycheck(_client, _ip, _key):
            called.append("proxycheck")
            # Owner saves Off while the first provider is responding.
            ip_quality.note_config({"ip_checks": "off"}, is_save=True)
            return {"type": "residential"}

        def fake_ipapi(_client, _ip, _key):
            called.append("ipapi_is")
            return {"type": "residential"}

        from dataclasses import replace

        monkeypatch.setitem(
            ip_quality.SOURCES, "proxycheck", replace(ip_quality.SOURCES["proxycheck"], fetch=fake_proxycheck)
        )
        monkeypatch.setitem(ip_quality.SOURCES, "ipapi_is", replace(ip_quality.SOURCES["ipapi_is"], fetch=fake_ipapi))

        async def go():
            await database.set_config("ip_checks", "online")
            await database.set_config("ip_checks_ipapi_api_key", "k-test")
            ip_quality.note_config({"ip_checks": "online", "ip_checks_ipapi_api_key": "k-test"}, is_save=True)
            assert ip_quality.queue(HOME) is True
            await ip_quality.drain()

        _run(go)
        assert called == ["proxycheck"]

    def test_major2_stale_score_read_cannot_reenable_custom_lookup_after_off_saved(self, monkeypatch):
        """Major #2: a stale Online read cannot overwrite a newer Off save or fire custom lookups."""
        monkeypatch.setenv("CASHPILOT_IP_REPUTATION_URL", "https://rep.example.net/?ip={ip}")
        sent: list[str] = []
        monkeypatch.setattr(ipgeo.httpx, "get", lambda url, **_kw: sent.append(url))

        async def go():
            await database.set_config("ip_checks", "online")
            ver = ip_quality.config_version()
            stale_cfg = await database.get_config() or {}
            # Owner saves Off before the stale read reaches ip_quality.scores.
            await database.set_config("ip_checks", "off")
            ip_quality.note_config({"ip_checks": "off"}, is_save=True)
            await ip_quality.scores({HOME: None}, stale_cfg, config_ver=ver)
            assert ip_quality.online() is False
            # Even if a custom lookup task is invoked directly, it must revalidate DB mode.
            claimed = ipgeo.claim_lookup(HOME)
            assert claimed == HOME
            res = await ipgeo.classify_ip_in_thread(claimed, require_online=True)
            assert res["ip_type"] == "unknown"
            assert HOME not in ipgeo._reputation_inflight

        _run(go)
        assert sent == []

    def test_major3_rotating_proxy_scores_last_test_exit_without_auto_queue(self, lists, monkeypatch):
        """Major #3: /api/proxies scores a rotating proxy from last_test_exit_ip, cache-only."""
        queued: list[str] = []
        monkeypatch.setattr(ip_quality, "queue", lambda ip, force=False: queued.append(ip) or True)

        async def go():
            await database.set_config("ip_checks", "online")
            rot_id = await database.create_proxy(
                proxies.clean_definition(
                    {"name": "Rot", "kind": "socks5", "host": "r.example.net", "port": 1080, "rotating": True}
                )
            )
            static_id = await database.create_proxy(
                proxies.clean_definition({"name": "Stat", "kind": "socks5", "host": "s.example.net", "port": 1080})
            )
            # Test recorded HOME as last_test_exit_ip; heartbeat later overwrote last_exit_ip with DC.
            await database.update_proxy_state(rot_id, {"last_test_exit_ip": HOME, "last_exit_ip": DC})
            await database.update_proxy_state(static_id, {"last_exit_ip": TOR})
            with patch.object(main.database, "list_workers", AsyncMock(return_value=[])):
                return (await main.api_list_proxies(MagicMock(), {}))["proxies"]

        cards = {c["name"]: c for c in _run(go)}
        assert cards["Rot"]["ip_score"]["ip"] == HOME
        assert cards["Stat"]["ip_score"]["ip"] == TOR
        assert queued == [TOR]

    def test_major4_ip_scores_api_does_not_auto_queue_rotating_heartbeat_exit(self, lists, monkeypatch):
        """Major #4: /api/ip-scores uses last_test_exit_ip cache-only for rotating proxies."""
        from app.routers import ip_checks

        queued: list[str] = []
        monkeypatch.setattr(ip_quality, "queue", lambda ip, force=False: queued.append(ip) or True)

        async def go():
            await database.set_config("ip_checks", "online")
            rot_id = await database.create_proxy(
                proxies.clean_definition(
                    {"name": "Rot", "kind": "socks5", "host": "r.example.net", "port": 1080, "rotating": True}
                )
            )
            static_id = await database.create_proxy(
                proxies.clean_definition({"name": "Stat", "kind": "socks5", "host": "s.example.net", "port": 1080})
            )
            await database.update_proxy_state(rot_id, {"last_test_exit_ip": HOME, "last_exit_ip": DC})
            await database.update_proxy_state(static_id, {"last_exit_ip": TOR})
            with (
                patch.object(ip_checks.deps, "_require_auth_api", lambda r: {"r": "owner"}),
                patch.object(ip_checks.database, "list_workers", AsyncMock(return_value=[])),
            ):
                return await ip_checks.api_ip_scores(MagicMock())

        out = _run(go)
        assert DC not in out["scores"]
        assert HOME in out["scores"] and TOR in out["scores"]
        assert queued == [TOR]

    def test_minor5_anonymous_remote_exit_not_classified_as_home_line(self, lists):
        answers = {"proxycheck": _remote(vpn=False, type="residential"), "ipapi_is": _remote(vpn=True)}
        s = _score(HOME, mode="online", answers=answers, allowed=["proxycheck", "ipapi_is"])
        assert s["verdict"] == "poor"
        assert s["ip_type"] != "residential"

    def test_minor6_retry_after_honors_http_date(self):
        from datetime import UTC, datetime
        from email.utils import format_datetime

        now = datetime(2026, 12, 11, 23, 55, 0, tzinfo=UTC).timestamp()
        target = datetime(2026, 12, 12, 0, 55, 0, tzinfo=UTC)
        resp = MagicMock()
        resp.headers = {"Retry-After": format_datetime(target, usegmt=True)}
        wait = ip_quality._retry_after(resp, now=now)
        assert abs(wait - 3600.0) < 2.0

    def test_minor7_residential_worker_hint_works_without_asn(self):
        s = ip_quality.score(HOME, local={"asn": None, "in": {}}, answers=None, hint=egress.RESIDENTIAL)
        assert s["ip_type"] == "residential"
        assert "worker_says_residential" in s["reasons"]

    def test_minor23_ip_scores_hides_proxy_only_exits_from_non_owners(self, lists):
        from app.routers import ip_checks

        async def go():
            pid = await database.create_proxy(
                proxies.clean_definition({"name": "P", "kind": "socks5", "host": "p.example.net", "port": 1080})
            )
            await database.update_proxy_state(pid, {"last_exit_ip": DC})
            with (
                patch.object(ip_checks.deps, "_require_auth_api", lambda r: {"r": "writer"}),
                patch.object(ip_checks.database, "list_workers", AsyncMock(return_value=[_worker(1, HOME)])),
            ):
                return await ip_checks.api_ip_scores(MagicMock())

        out = _run(go)
        assert set(out["scores"]) == {HOME}
