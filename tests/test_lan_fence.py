"""Earners are fenced off the LAN by default (app/lan_fence.py).

A new install puts bridge-networked earners on CashPilot's own network, whose
masquerade lives in the same nftables table as the drops, so a missing table
leaves the earners offline instead of exposed. An upgraded install keeps its
earners where they are until the owner turns isolation on. These tests pin the
ruleset, the mode each install lands in, the refusal when the fence cannot be
applied, the switch, and the counter proof the isolation check relies on.
"""

from __future__ import annotations

import asyncio
import json
import os
import re
import shutil
import socket
import stat
import subprocess
import sys
from contextlib import asynccontextmanager
from datetime import UTC, datetime, timedelta
from pathlib import Path
from unittest.mock import AsyncMock, MagicMock, patch

# Before worker_api is imported: it reads the fleet key once, at import, and a
# later module (test_isolation_check) relies on it being set.
os.environ.setdefault("CASHPILOT_API_KEY", "test-fleet-key")

import pytest
from docker.errors import APIError, ImageNotFound, NotFound
from fastapi.testclient import TestClient

from app import isolation_check, lan_fence, orchestrator, worker_api
from app.main import app as ui_app
from tests.i18n_source import NODE_T

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "tests" / "fixtures" / "lan_fence"


@pytest.fixture(autouse=True)
def _fresh_state(tmp_path):
    saved = json.loads(json.dumps(lan_fence._state))
    egress = dict(lan_fence._egress)
    # Each test gets its own /data, so one test's "on" never leaks into the next.
    with patch.object(lan_fence, "ON_MARKER", tmp_path / "data" / ".isolation_on"):
        yield
    lan_fence._state.clear()
    lan_fence._state.update(saved)
    lan_fence._egress.clear()
    lan_fence._egress.update(egress)


# ---------------------------------------------------------------------------
# The ruleset
# ---------------------------------------------------------------------------


class TestTheRuleset:
    def test_nft_golden(self):
        """The text Desktop's port must produce byte for byte (shared fixture)."""
        got = lan_fence.render_nft("cp-isolated", "172.18.0.0/16", ["203.0.113.0/24"], egress="198.51.100.7", ipv6=True)
        assert got == (FIXTURES / "ruleset.nft").read_text()

    def test_reduced_keeps_only_the_masquerade(self):
        got = lan_fence.render_nft("cp-isolated", "172.18.0.0/16", [], filtered=False)
        assert got == (FIXTURES / "ruleset-reduced.nft").read_text()
        assert "drop" not in got

    def test_iptables_golden(self):
        got = lan_fence.render_iptables(
            "cp-isolated", "172.18.0.0/16", ["203.0.113.0/24"], egress="198.51.100.7", ipv6=True
        )
        assert got == (FIXTURES / "ruleset.iptables.sh").read_text()

    @pytest.mark.parametrize(
        "cidr", ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "169.254.0.0/16"]
    )
    def test_every_private_range_is_dropped(self, cidr):
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16")
        assert f'iifname "cp-isolated" ip daddr {cidr} counter drop' in nft
        assert f"-d {cidr} " in lan_fence.render_iptables("cp-isolated", "172.18.0.0/16")

    def test_the_masquerade_is_in_the_same_table_as_the_drops(self):
        """Fail closed: whatever removes the drops removes the internet with them."""
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16")
        table = nft.split(f"table ip {lan_fence.TABLE} {{", 1)[1]
        assert "masquerade" in table and "drop" in table

    def test_the_host_is_dropped_on_input(self):
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16")
        chain = nft.split("chain input {", 1)[1]
        assert 'iifname "cp-isolated" counter drop comment "host"' in chain

    def test_the_drops_run_before_docker_and_tailscale(self):
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16")
        assert nft.count("priority -150;") == 2

    def test_replies_on_published_ports_still_leave(self):
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16")
        for chain in ("forward", "input"):
            body = nft.split(f"chain {chain} {{", 1)[1].split("}", 1)[0]
            lines = [ln for ln in body.splitlines() if "iifname" in ln]
            assert "ct state established,related" in lines[0], f"{chain}: the established accept must come first"

    def test_only_replies_pass_the_drops(self):
        """A connection an earner opened while the table was missing must not keep going once it is back."""
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16")
        for name in (lan_fence.FWD_EST_RULE, lan_fence.IN_EST_RULE):
            (line,) = [ln for ln in nft.splitlines() if f'comment "{name}"' in ln]
            assert "ct direction reply" in line
        ipt = lan_fence.render_iptables("cp-isolated", "172.18.0.0/16")
        accepts = [ln for ln in ipt.splitlines() if "--ctstate" in ln]
        assert len(accepts) == 2 and all("--ctdir REPLY" in ln for ln in accepts)

    @pytest.mark.parametrize("filtered", [True, False])
    @pytest.mark.parametrize(("egress", "ipv6"), [(None, False), ("198.51.100.7", True)])
    def test_every_rule_has_its_own_name(self, filtered, egress, ipv6):
        """read_fence compares the names it finds with these; a duplicate would hide a missing rule."""
        extras = ["203.0.113.0/24"]
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16", extras, filtered, egress, ipv6)
        names = [ln.rsplit('comment "', 1)[1].rstrip('"') for ln in nft.splitlines() if 'comment "' in ln]
        assert len(names) == len(set(names))
        expected = lan_fence.rule_names("172.18.0.0/16", extras, filtered, egress, ipv6)
        assert set(names) == expected
        ipt = lan_fence.render_iptables("cp-isolated", "172.18.0.0/16", extras, filtered, egress, ipv6)
        ipt_names = [ln.split("--comment ", 1)[1].split()[0] for ln in ipt.splitlines() if "--comment" in ln]
        assert set(ipt_names) == expected

    def test_the_masquerade_name_carries_the_subnet(self):
        """A network recreated on another subnet must change a name, or the helper keeps the old NAT."""
        assert lan_fence.rule_names("172.18.0.0/16") != lan_fence.rule_names("172.19.0.0/16")
        assert 'comment "masquerade-172.19.0.0/16"' in lan_fence.render_nft("cp-isolated", "172.19.0.0/16")

    def test_the_homes_public_ip_is_dropped(self):
        """NAT loopback: a connect to the WAN IP comes back into the LAN with a LAN source."""
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16", egress="198.51.100.7")
        forward = nft.split("chain forward {", 1)[1].split("}", 1)[0]
        assert 'iifname "cp-isolated" ip daddr 198.51.100.7 counter drop comment "egress-198.51.100.7"' in forward
        ipt = lan_fence.render_iptables("cp-isolated", "172.18.0.0/16", egress="198.51.100.7")
        assert "-A CP-FWD -d 198.51.100.7/32 -m comment --comment egress-198.51.100.7 -j DROP" in ipt

    def test_every_exit_of_the_owner_gets_one_drop(self):
        """Another line of the owner's forwards ports too: each of its public IPs is dropped, once."""
        exits = ["203.0.113.9", "198.51.100.7", "203.0.113.9"]
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16", egress=exits)
        forward = nft.split("chain forward {", 1)[1].split("}", 1)[0]
        ipt = lan_fence.render_iptables("cp-isolated", "172.18.0.0/16", egress=exits)
        for ip in ("198.51.100.7", "203.0.113.9"):
            assert forward.count(f'ip daddr {ip} counter drop comment "egress-{ip}"') == 1
            assert ipt.count(f"-A CP-FWD -d {ip}/32 -m comment --comment egress-{ip} -j DROP") == 1
        names = lan_fence.rule_names("172.18.0.0/16", egress=exits)
        assert {n for n in names if n.startswith("egress-")} == {"egress-198.51.100.7", "egress-203.0.113.9"}

    @pytest.mark.parametrize("value", [None, "", "192.168.1.1", "100.64.1.1", "2001:db8::1", "x; flush ruleset"])
    def test_only_a_public_ipv4_becomes_an_egress_drop(self, value):
        assert lan_fence.egress_target(value) is None

    def test_ipv6_from_the_bridge_is_dropped_on_both_hooks(self):
        """Engines before 26 give containers an fe80:: address even on an IPv4-only network."""
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16", ipv6=True)
        table = nft.split("table ip6 cashpilot {", 1)[1]
        assert 'iifname "cp-isolated" counter drop comment "ipv6-forward"' in table.split("chain input", 1)[0]
        assert 'iifname "cp-isolated" counter drop comment "ipv6-host"' in table.split("chain input", 1)[1]
        assert "delete table ip6 cashpilot" in nft, "the ip6 table is replaced atomically too"
        ipt = lan_fence.render_iptables("cp-isolated", "172.18.0.0/16", ipv6=True)
        assert "ip6tables-legacy -w -t mangle -A CP6-IN -m comment --comment ipv6-host -j DROP" in ipt

    def test_reduced_with_ipv6_removes_the_ip6_table(self):
        nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16", filtered=False, ipv6=True)
        assert "delete table ip6 cashpilot" in nft and "table ip6 cashpilot {" not in nft

    def test_a_subnet_that_is_not_one_is_refused(self):
        with pytest.raises(ValueError):
            lan_fence.render_nft("cp-isolated", '172.18.0.0/16"; flush ruleset; "')


ROUTE = """Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
eth0\t00000000\t0171A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0
eth0\t0071A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
ens3\t007100CB\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0
br-1234\t000012AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0
cp-isolated\t000013AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0
tailscale0\t00004064\t00000000\t0001\t0\t0\t0\t0000C0FF\t0\t0\t0
ens3\t000000CC\t017100CB\t0003\t0\t0\t0\t000000FF\t0\t0\t0
"""


class TestConnectedSubnets:
    def test_a_lan_in_public_space_is_added(self):
        """192.168.113.0/24 is already dropped; 203.0.113.0/24 on a real interface is not."""
        assert lan_fence.connected_subnets(ROUTE) == ["203.0.113.0/24"]

    def test_nothing_on_a_plain_home_host(self):
        assert lan_fence.connected_subnets(ROUTE.splitlines()[0] + "\n" + ROUTE.splitlines()[2]) == []


NFT_LISTING = """table ip cashpilot {
	chain postrouting {
		type nat hook postrouting priority srcnat; policy accept;
		ip saddr 172.18.0.0/16 oifname != "cp-isolated" counter packets 12 bytes 720 masquerade comment "masquerade"
	}
	chain forward {
		type filter hook forward priority -150; policy accept;
		iifname "cp-isolated" ip daddr 192.168.0.0/16 counter packets 3 bytes 180 drop comment "rfc1918-192"
		iifname "cp-isolated" ip daddr 10.0.0.0/8 counter packets 0 bytes 0 drop comment "rfc1918-10"
	}
}
"""

IPT_LISTING = """Chain CP-FWD (1 references)
    pkts      bytes target     prot opt in     out     source               destination
       0        0 RETURN     0    --  *      *       0.0.0.0/0            0.0.0.0/0            ctstate RELATED,ESTABLISHED ctdir REPLY /* forward-reply */
       4      240 DROP       0    --  *      *       0.0.0.0/0            10.0.0.0/8           /* rfc1918-10 */
"""


class TestCounters:
    def test_nft(self):
        assert lan_fence.parse_nft_counters(NFT_LISTING) == {"masquerade": 12, "rfc1918-192": 3, "rfc1918-10": 0}

    def test_iptables(self):
        assert lan_fence.parse_iptables_counters(IPT_LISTING) == {"forward-reply": 0, "rfc1918-10": 4}


# ---------------------------------------------------------------------------
# The helper, end to end against a fake nft
# ---------------------------------------------------------------------------

#: A stand-in for iptables-legacy: each chain is a file of listing lines, and
#: a jump into a chain is a marker file the -I adds and -C looks for.
FAKE_IPT = r"""#!/bin/sh
d="$FAKE_NFT_DIR/ipt"; mkdir -p "$d"
op=""; chain=""; hook=""; name=""; target=""
while [ $# -gt 0 ]; do
  case "$1" in
    -w) ;;
    -t) shift ;;
    -N|-F|-L) op="$1"; chain="$2"; shift ;;
    -A) op="-A"; chain="$2"; shift ;;
    -C|-I) op="$1"; hook="$2"; shift ;;
    --comment) name="$2"; shift ;;
    -j) target="$2"; shift ;;
  esac
  shift
done
case "$op" in
  -N) [ -f "$d/chain-$chain" ] && exit 1; : > "$d/chain-$chain" ;;
  -F) : > "$d/chain-$chain" ;;
  -A) echo "       0        0 $target  0 -- * * 0.0.0.0/0 0.0.0.0/0 /* $name */" >> "$d/chain-$chain" ;;
  -I) touch "$d/jump-$hook-$target" ;;
  -C) [ -f "$d/jump-$hook-$target" ] || exit 1 ;;
  -L) [ -f "$d/chain-$chain" ] || exit 1; echo "Chain $chain"; cat "$d/chain-$chain" ;;
esac
exit 0
"""

FAKE_NFT = """#!/bin/sh
# A stand-in for nft: "-f -" stores the table as nft would list it, with
# counters, and "list table" prints it back.
store="$FAKE_NFT_DIR/table"
case "$1 $2" in
  "list tables") exit 0 ;;
  "list table") [ -f "$store" ] && cat "$store" && exit 0; exit 1 ;;
  "-f -") echo x >> "$FAKE_NFT_DIR/writes"; sed 's/counter /counter packets 0 bytes 0 /' > "$store"; exit 0 ;;
esac
exit 2
"""


def _forward_verdict(table, src, dst, proto, port, iface="cp-isolated"):
    """What the stored table's forward chain does with one new packet from the bridge: first match wins.

    Reads the rule forms render_nft writes (iifname, ip saddr/daddr, meta
    l4proto, tcp/udp dport, ct state); a reply-only rule never matches a new
    packet. The chain's policy is accept.
    """
    import ipaddress as ip

    chain = table.split("chain forward {", 1)[1].split("}", 1)[0]
    for line in chain.splitlines():
        line = line.strip()
        if not line or line.startswith("type ") or "ct state" in line:
            continue
        verdict = "accept" if " accept" in line else "drop" if " drop" in line else None
        if verdict is None:
            continue
        ok = True
        for field, value in re.findall(r"(iifname|ip saddr|ip daddr|meta l4proto|tcp dport|udp dport) (\S+)", line):
            if field == "iifname":
                ok &= value.strip('"') == iface
            elif field in ("ip saddr", "ip daddr"):
                ok &= ip.ip_address(src if field == "ip saddr" else dst) in ip.ip_network(value)
            elif field == "meta l4proto":
                ok &= value == proto
            else:
                ok &= field.startswith(proto) and int(value) == port
        if ok:
            return verdict
    return "accept"


class TestTheHelperScript:
    def _run(
        self,
        tmp_path,
        action,
        filtered="1",
        subnet="172.18.0.0/16",
        ipv6=False,
        egress="",
        route=None,
        backend="auto",
        exits=None,
        complete=None,
        tunnels=None,
    ):
        bin_dir = tmp_path / "bin"
        bin_dir.mkdir(exist_ok=True)
        for tool, text in (("nft", FAKE_NFT), ("iptables-legacy", FAKE_IPT), ("ip6tables-legacy", FAKE_IPT)):
            path = bin_dir / tool
            path.write_text(text)
            path.chmod(path.stat().st_mode | stat.S_IEXEC)
        route_file = tmp_path / "route"
        if route is None:
            route_file.write_text(ROUTE.splitlines()[0] + "\n" + ROUTE.splitlines()[2] + "\n")
        elif route is not False:
            route_file.write_text(route)
        env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            FAKE_NFT_DIR=str(tmp_path),
            FENCE_IFACE="cp-isolated",
            FENCE_SUBNET=subnet,
            FENCE_FILTER=filtered,
            FENCE_BACKEND=backend,
            FENCE_EGRESS=egress,
            FENCE_PROC_ROUTE=str(route_file),
            FENCE_PROC_IPV6=str(tmp_path / ("ipv6" if ipv6 else "no-ipv6")),
            FENCE_PROC_IF_INET6=str(tmp_path / "if_inet6"),
        )
        # Unset unless a test sets them: Desktop's helper call passes neither.
        for key, value in (("FENCE_EXITS", exits), ("FENCE_EXITS_COMPLETE", complete), ("FENCE_TUNNELS", tunnels)):
            env.pop(key, None)
            if value is not None:
                env[key] = value
        (tmp_path / "ipv6").mkdir(exist_ok=True)
        (tmp_path / "if_inet6").write_text(
            "fe80000000000000a8c1abfffe010203 0c 40 20 80  cp-isolated\n"
            "fe80000000000000a8c1abfffe0a0b0c 03 40 20 80  docker0\n"
        )
        out = subprocess.run(
            [sys.executable, "-c", lan_fence.HELPER_SCRIPT, action],
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert out.returncode == 0, out.stderr
        return json.loads(out.stdout)

    def _writes(self, tmp_path):
        path = tmp_path / "writes"
        return len(path.read_text().splitlines()) if path.exists() else 0

    def test_apply_writes_the_table_once_and_then_leaves_it(self, tmp_path):
        first = self._run(tmp_path, "apply")
        assert first["ok"] and first["changed"] and first["matches"] and first["backend"] == "nft"
        second = self._run(tmp_path, "apply")
        assert second["ok"] and not second["changed"], "an intact table is not rewritten (its counters are kept)"
        assert self._writes(tmp_path) == 1

    def test_a_missing_rule_is_put_back(self, tmp_path):
        self._run(tmp_path, "apply")
        table = tmp_path / "table"
        table.write_text("\n".join(ln for ln in table.read_text().splitlines() if "rfc1918-192" not in ln))
        assert not self._run(tmp_path, "read")["matches"]
        again = self._run(tmp_path, "apply")
        assert again["changed"] and again["matches"]

    def test_unreadable_routes_leave_the_table_alone(self, tmp_path):
        """Without the routes a LAN numbered in public space would lose its drop."""
        first = self._run(tmp_path, "apply", route=ROUTE)
        assert first["ok"] and "connected-203.0.113.0/24" in first["counters"]
        (tmp_path / "route").unlink()
        got = self._run(tmp_path, "apply", route=False)
        assert not got["ok"] and not got["changed"] and "routes" in got["error"]
        assert self._writes(tmp_path) == 1
        assert "connected-203.0.113.0/24" in (tmp_path / "table").read_text()

    def test_reduce_does_not_need_the_routes(self, tmp_path):
        got = self._run(tmp_path, "apply", filtered="0", route=False)
        assert got["ok"] and got["matches"]

    def test_legacy_puts_a_lost_jump_back(self, tmp_path):
        """A firewall script that flushes FORWARD keeps our chain but no longer jumps into it."""
        first = self._run(tmp_path, "apply", backend="legacy")
        assert first["ok"] and first["changed"] and first["matches"] and first["backend"] == "legacy"
        assert not self._run(tmp_path, "apply", backend="legacy")["changed"]
        (tmp_path / "ipt" / "jump-FORWARD-CP-FWD").unlink()
        assert not self._run(tmp_path, "read", backend="legacy")["matches"]
        again = self._run(tmp_path, "apply", backend="legacy")
        assert again["changed"] and again["matches"]
        assert (tmp_path / "ipt" / "jump-FORWARD-CP-FWD").exists()

    def test_read_never_writes(self, tmp_path):
        got = self._run(tmp_path, "read")
        assert not got["present"] and not got["matches"]
        assert self._writes(tmp_path) == 0

    def test_reduce_drops_the_filters_and_keeps_the_masquerade(self, tmp_path):
        self._run(tmp_path, "apply")
        got = self._run(tmp_path, "apply", filtered="0")
        assert got["changed"] and set(got["counters"]) == {"masquerade-172.18.0.0/16"}

    def test_a_new_subnet_rewrites_the_table(self, tmp_path):
        """The network came back on another subnet: the old masquerade would leave the earners offline."""
        self._run(tmp_path, "apply")
        got = self._run(tmp_path, "apply", subnet="172.19.0.0/16")
        assert got["changed"] and got["matches"]
        assert "ip saddr 172.19.0.0/16" in (tmp_path / "table").read_text()

    def test_the_egress_ip_is_written_and_a_change_rewrites(self, tmp_path):
        first = self._run(tmp_path, "apply", egress="81.61.1.9")
        assert first["egress"] == "81.61.1.9" and "egress-81.61.1.9" in first["counters"]
        again = self._run(tmp_path, "apply", egress="81.61.1.10")
        assert again["changed"] and "egress-81.61.1.10" in again["counters"]
        assert "egress-81.61.1.9" not in again["counters"]

    def test_an_unknown_public_ip_keeps_the_drop_the_table_has(self, tmp_path):
        """A worker restart or a failed lookup must not reopen NAT loopback."""
        self._run(tmp_path, "apply", egress="81.61.1.9")
        got = self._run(tmp_path, "apply", egress="")
        assert got["ok"] and not got["changed"] and got["matches"]
        assert got["egress"] == "81.61.1.9" and "egress-81.61.1.9" in got["counters"]
        self._run(tmp_path, "apply", filtered="0")
        assert self._run(tmp_path, "apply", egress="")["egress"] is None, "nothing to keep, nothing invented"

    def test_every_other_exit_is_dropped_and_one_that_went_is_removed(self, tmp_path):
        """The owner's other lines: each public IP gets its drop, and an exit that changed loses its old one."""
        got = self._run(tmp_path, "apply", egress="81.61.1.9", exits="88.1.2.3, 62.4.5.6,not-an-ip,10.0.0.1,88.1.2.3")
        assert got["ok"] and got["matches"]
        dropped = {n for n in got["counters"] if n.startswith("egress-")}
        assert dropped == {"egress-81.61.1.9", "egress-88.1.2.3", "egress-62.4.5.6"}, "a LAN or bad entry is no drop"
        assert got["exits"] == ["62.4.5.6", "81.61.1.9", "88.1.2.3"]
        again = self._run(tmp_path, "apply", egress="81.61.1.9", exits="88.1.2.4,62.4.5.6")
        assert again["changed"] and again["matches"]
        assert "egress-88.1.2.4" in again["counters"] and "egress-88.1.2.3" not in again["counters"]

    def test_an_incomplete_list_keeps_the_drops_the_table_has(self, tmp_path):
        """A name that did not resolve, or a worker that has not heard the UI yet, must not reopen an exit."""
        self._run(tmp_path, "apply", egress="81.61.1.9", exits="88.1.2.3")
        kept = self._run(tmp_path, "apply", egress="81.61.1.9", exits="", complete="0")
        assert kept["ok"] and not kept["changed"] and "egress-88.1.2.3" in kept["counters"]
        gone = self._run(tmp_path, "apply", egress="81.61.1.9", exits="", complete="1")
        assert gone["changed"] and "egress-88.1.2.3" not in gone["counters"]
        assert "egress-81.61.1.9" in gone["counters"]

    def test_a_tailscale_tunnel_keeps_its_direct_path_to_an_exit_node_on_an_own_line(self, tmp_path):
        """The tunnel's WireGuard UDP to the exit node's public IP passes; nothing else from the bridge does."""
        got = self._run(tmp_path, "apply", egress="81.61.1.9", exits="185.66.46.71", tunnels="172.18.0.5:udp")
        assert got["ok"] and got["matches"]
        table = (tmp_path / "table").read_text()
        assert _forward_verdict(table, "172.18.0.5", "185.66.46.71", "udp", 41641) == "accept"
        # An earner on the bridge, to the same address and port: still dropped.
        assert _forward_verdict(table, "172.18.0.9", "185.66.46.71", "udp", 41641) == "drop"
        # The tunnel itself gets UDP only, and nothing toward the box's own IP's LAN ranges.
        assert _forward_verdict(table, "172.18.0.5", "185.66.46.71", "tcp", 41641) == "drop"
        assert _forward_verdict(table, "172.18.0.5", "192.168.1.1", "udp", 41641) == "drop"
        assert _forward_verdict(table, "172.18.0.5", "81.61.1.9", "udp", 41641) == "accept"
        assert _forward_verdict(table, "172.18.0.9", "81.61.1.9", "udp", 41641) == "drop"

    def test_a_socks_tunnel_keeps_its_proxy_port_on_an_own_line_and_nothing_else(self, tmp_path):
        got = self._run(tmp_path, "apply", egress="81.61.1.9", exits="88.1.2.3", tunnels="172.18.0.6:tcp:88.1.2.3:1080")
        assert got["ok"] and got["matches"]
        table = (tmp_path / "table").read_text()
        assert _forward_verdict(table, "172.18.0.6", "88.1.2.3", "tcp", 1080) == "accept"
        assert _forward_verdict(table, "172.18.0.6", "88.1.2.3", "tcp", 22) == "drop"
        assert _forward_verdict(table, "172.18.0.6", "88.1.2.3", "udp", 1080) == "drop"
        assert _forward_verdict(table, "172.18.0.6", "81.61.1.9", "tcp", 1080) == "drop", "only its own proxy"
        assert _forward_verdict(table, "172.18.0.9", "88.1.2.3", "tcp", 1080) == "drop", "an earner, same port"

    def test_a_wireguard_tunnel_keeps_its_server_port_on_an_own_line_and_nothing_else(self, tmp_path):
        """Its server's UDP port only: never Tailscale's any port, never every exit."""
        got = self._run(
            tmp_path, "apply", egress="81.61.1.9", exits="88.1.2.3,95.1.1.1", tunnels="172.18.0.6:udp:88.1.2.3:51820"
        )
        assert got["ok"] and got["matches"]
        assert "tunnel-172.18.0.6-88.1.2.3-udp51820" in got["counters"]
        table = (tmp_path / "table").read_text()
        assert _forward_verdict(table, "172.18.0.6", "88.1.2.3", "udp", 51820) == "accept"
        assert _forward_verdict(table, "172.18.0.6", "88.1.2.3", "udp", 53) == "drop", "another UDP port"
        assert _forward_verdict(table, "172.18.0.6", "88.1.2.3", "tcp", 51820) == "drop", "TCP to the same port"
        assert _forward_verdict(table, "172.18.0.6", "95.1.1.1", "udp", 51820) == "drop", "another exit"
        assert _forward_verdict(table, "172.18.0.6", "81.61.1.9", "udp", 51820) == "drop", "the box's own IP"
        assert _forward_verdict(table, "172.18.0.9", "88.1.2.3", "udp", 51820) == "drop", "an earner, same port"

    def test_a_tunnel_entry_that_is_not_on_the_bridge_or_not_valid_opens_nothing(self, tmp_path):
        bad = (
            "10.9.9.9:udp,172.18.0.7:icmp,172.18.0.8:tcp:88.1.2.3:99999,nonsense,172.18.0.4:tcp:88.1.2.3,"
            "172.18.0.3:udp:88.1.2.3:0,172.18.0.2:udp:88.1.2.3,10.9.9.9:udp:88.1.2.3:51820,172.18.0.10:udp:host:51820"
        )
        got = self._run(tmp_path, "apply", egress="81.61.1.9", exits="88.1.2.3", tunnels=bad)
        assert got["ok"] and got["matches"]
        assert not [n for n in got["counters"] if n.startswith("tunnel-")]

    def test_a_tunnel_that_went_loses_its_exception(self, tmp_path):
        self._run(tmp_path, "apply", egress="81.61.1.9", exits="185.66.46.71", tunnels="172.18.0.5:udp")
        again = self._run(tmp_path, "apply", egress="81.61.1.9", exits="185.66.46.71", tunnels="")
        assert again["changed"] and not [n for n in again["counters"] if n.startswith("tunnel-")]
        table = (tmp_path / "table").read_text()
        assert _forward_verdict(table, "172.18.0.5", "185.66.46.71", "udp", 41641) == "drop"

    def test_with_ipv6_on_the_host_the_ip6_drops_are_written(self, tmp_path):
        got = self._run(tmp_path, "apply", ipv6=True)
        assert got["ipv6"] and got["matches"]
        assert {"ipv6-forward", "ipv6-host"} <= set(got["counters"])
        assert got["bridge_ipv6"] == "fe80::a8c1:abff:fe01:203"

    def test_without_ipv6_on_the_host_no_ip6_table(self, tmp_path):
        """A kernel booted with ipv6.disable=1 has no ip6 hooks; asking for them would fail the whole apply."""
        got = self._run(tmp_path, "apply", ipv6=False)
        assert not got["ipv6"] and got["matches"] and got["bridge_ipv6"] is None
        assert "ip6" not in (tmp_path / "table").read_text()


# ---------------------------------------------------------------------------
# Modes
# ---------------------------------------------------------------------------


def _container(name, mode="bridge", nets=("bridge",), slug=None, status="running"):
    c = MagicMock()
    c.name = name
    c.status = status
    c.labels = {"cashpilot.service": slug or name.removeprefix("cashpilot-")}
    c.attrs = {
        "HostConfig": {"NetworkMode": mode},
        "NetworkSettings": {"Networks": {n: {} for n in nets}},
    }
    return c


def _network(name=lan_fence.NETWORK_NAME, labeled=True, containers=None):
    net = MagicMock()
    net.name = name
    net.id = "net-" + name
    net.attrs = {
        "Name": name,
        "Driver": "bridge",
        "Options": dict(lan_fence._REQUIRED_OPTIONS),
        "Labels": {lan_fence.NETWORK_LABEL: lan_fence.NETWORK_LABEL_VALUE} if labeled else {},
        "IPAM": {"Config": [{"Subnet": "172.18.0.0/16", "Gateway": "172.18.0.1"}]},
        "Containers": containers or {},
    }
    return net


def _docker(managed=None, earners=()):
    """A client with our labeled network present or not, and these managed containers."""
    client = MagicMock()
    nets = {}
    if managed is not None:
        nets[managed.name] = managed

    def _list(filters=None, **kw):
        if filters and "label" in filters:
            return [n for n in nets.values() if n.attrs["Labels"].get(lan_fence.NETWORK_LABEL)]
        return list(nets.values())

    def _get(name):
        for n in nets.values():
            if name in (n.name, n.id):
                return n
        raise NotFound("no such network")

    client.networks.list.side_effect = _list
    client.networks.get.side_effect = _get
    client.networks.create.side_effect = lambda name, **kw: nets.setdefault(name, _network(name))
    client.containers.list.return_value = list(earners)
    client.version.return_value = {"Platform": {"Name": "Docker Engine - Community"}, "Components": []}
    client._nets = nets
    return client


#: /version as Podman 5 answers it on its Docker-compatible socket.
PODMAN_VERSION = {
    "Platform": {"Name": "linux/arm64/fedora-42"},
    "Components": [{"Name": "Podman Engine", "Version": "5.6.1"}, {"Name": "Conmon", "Version": "2.1.13"}],
}


def _podman(managed=None, earners=()):
    client = _docker(managed, earners)
    client.version.return_value = PODMAN_VERSION
    return client


def _mode(client, setting="auto", operator=""):
    with patch.object(lan_fence, "_SETTING", setting), patch.object(orchestrator, "_CONTAINER_NETWORK", operator):
        return lan_fence.resolve_mode(client)


class TestModes:
    def test_a_fresh_install_is_on(self):
        assert _mode(_docker()) == lan_fence.MODE_ON

    def test_an_install_with_only_host_network_earners_is_on(self):
        assert _mode(_docker(earners=[_container("cashpilot-mysterium", "host", ("host",))])) == lan_fence.MODE_ON

    def test_an_upgraded_install_with_bridge_earners_is_legacy(self):
        assert _mode(_docker(earners=[_container("cashpilot-honeygain")])) == lan_fence.MODE_LEGACY

    def test_our_network_keeps_it_on_even_with_earners_left_on_the_bridge(self):
        """The state lives in Docker: a lost /data or a reinstall does not switch it off."""
        client = _docker(_network(), earners=[_container("cashpilot-honeygain")])
        assert _mode(client) == lan_fence.MODE_ON

    def test_an_unlabeled_network_by_our_name_does_not_count(self):
        client = _docker(_network(labeled=False), earners=[_container("cashpilot-honeygain")])
        assert _mode(client) == lan_fence.MODE_LEGACY

    def test_an_earner_still_bound_to_our_removed_network_keeps_it_on(self):
        """Unraid removes our network on a Docker restart; a stopped earner on the default bridge must not flip it."""
        fenced = _orphan("cashpilot-honeygain", "old-id", error=TestReattach.GONE)
        client = _docker(earners=[fenced, _container("cashpilot-storj", status="exited")])
        assert _mode(client) == lan_fence.MODE_ON

    def test_an_earner_on_someone_elses_network_by_our_name_does_not_count(self):
        theirs = _container("cashpilot-a", lan_fence.NETWORK_NAME, (lan_fence.NETWORK_NAME,))
        client = _docker(_network(labeled=False), earners=[theirs, _container("cashpilot-b")])
        assert _mode(client) == lan_fence.MODE_LEGACY

    def test_on_forces_it(self):
        assert _mode(_docker(earners=[_container("cashpilot-honeygain")]), "on") == lan_fence.MODE_ON

    def test_off_is_the_opt_out(self):
        assert _mode(_docker(_network()), "off") == lan_fence.MODE_OFF

    def test_the_operators_network_wins_over_everything(self):
        assert _mode(_docker(_network()), "on", operator="mine") == lan_fence.MODE_OPERATOR

    def test_an_unknown_setting_reads_as_auto(self):
        with patch.object(lan_fence, "_SETTING", "yes please"):
            assert lan_fence.setting() == "auto"

    def test_the_shipped_default_is_auto(self):
        """A new install is fenced only because the code and the compose files default to auto."""
        env = {k: v for k, v in os.environ.items() if k != "CASHPILOT_ISOLATION"}
        out = subprocess.run(
            [sys.executable, "-c", "from app import lan_fence; print(lan_fence.setting())"],
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
            check=True,
        )
        assert out.stdout.strip() == "auto"
        lines = [
            line.strip()
            for compose in sorted(ROOT.glob("docker-compose*.yml"))
            for line in compose.read_text(encoding="utf-8").splitlines()
            if "CASHPILOT_ISOLATION=" in line
        ]
        assert lines, "no compose file sets CASHPILOT_ISOLATION"
        assert set(lines) == {"- CASHPILOT_ISOLATION=${CASHPILOT_ISOLATION:-auto}"}


class TestMoveAdvice:
    """The one action that moves a fence-gated node off the host's network, per isolation mode."""

    def test_each_mode_is_a_catalog_message_the_ui_can_reword(self):
        from app import i18n

        expected = {
            lan_fence.MODE_ON: "reason.fence.move.on",
            lan_fence.MODE_OPERATOR: "reason.fence.move.operator",
            lan_fence.MODE_LEGACY: "reason.fence.move.legacy",
            lan_fence.MODE_OFF: "reason.fence.move.off",
            lan_fence.MODE_UNSUPPORTED: "reason.fence.move.unsupported",
            None: "reason.fence.move.no_mode",
        }
        for mode, code in expected.items():
            advice = lan_fence.move_advice(mode, "Mysterium")
            assert isinstance(advice, i18n.Reason)
            assert i18n.wire(advice)["code"] == code

    def test_the_english_reads_as_before(self):
        assert str(lan_fence.move_advice(lan_fence.MODE_ON, "Mysterium")) == (
            "Redeploy Mysterium once to move it onto the fenced bridge."
        )
        assert str(lan_fence.move_advice(lan_fence.MODE_OFF, "Mysterium")) == (
            "Set CASHPILOT_ISOLATION=auto on this worker and recreate the worker's container: run "
            "docker compose up -d, or apply its template. A restart alone keeps the old value. On a "
            "worker-only host, name its compose file: docker compose -f docker-compose.worker.yml up -d. "
            "Then switch isolation on in Fleet and redeploy Mysterium once to move it onto the fenced bridge."
        )
        assert str(lan_fence.move_advice(None, "Mysterium")) == (
            "Redeploy Mysterium once to move it onto the fenced bridge; if isolation is not on for this "
            "worker, switch it on in Fleet first."
        )

    def test_the_podman_advice_words_a_plural_service_as_they(self):
        """isolation_check advises about several containers at once: "so them cannot be fenced" was the bug."""
        plural = str(lan_fence.move_advice(lan_fence.MODE_UNSUPPORTED, "them", "them"))
        assert "so they cannot be fenced on this worker" in plural
        assert "Run them on Docker" in plural
        named = str(lan_fence.move_advice(lan_fence.MODE_UNSUPPORTED, "Mysterium"))
        assert "so Mysterium cannot be fenced on this worker" in named

    def test_the_podman_advice_and_the_error_share_their_words(self):
        """The clause lives both in the catalog message and in PODMAN_UNSUPPORTED (the apply_fence error),
        so an edit to one must not drift from the other."""
        assert lan_fence.PODMAN_UNSUPPORTED in str(lan_fence.move_advice(lan_fence.MODE_UNSUPPORTED, "Mysterium"))

    def test_the_advice_reads_in_the_readers_language(self):
        import contextvars

        from app import i18n
        from app.i18n import say

        def run():
            i18n.use("es")
            return say(lan_fence.move_advice(lan_fence.MODE_ON, "Mysterium"))

        assert (
            contextvars.Context().run(run) == "Vuelve a desplegar Mysterium una vez para moverlo al bridge con barrera."
        )

    def test_a_plural_service_is_localized_too_not_left_as_the_english_them(self):
        """isolation_check advises about several containers at once; the service slot of the
        message needs the same select as the pronoun, or a translated advice read
        "Vuelve a desplegar them una vez..." (CodeRabbit on the fork mirror)."""
        import contextvars

        from app import i18n
        from app.i18n import say

        def run():
            i18n.use("es")
            return say(lan_fence.move_advice(lan_fence.MODE_ON, "them", "them"))

        assert contextvars.Context().run(run) == "Vuelve a desplegarlos una vez para moverlos al bridge con barrera."


class TestTheRememberedState:
    """Isolation on is recorded in /data, for when Docker no longer shows it."""

    def test_on_survives_a_reboot_that_took_the_network_after_every_fenced_earner_was_removed(self):
        """The fenced earners were removed, a stopped default-bridge one was left, and the reboot took the network."""
        stopped = _container("cashpilot-storj", status="exited")
        assert _mode(_docker(_network(), earners=[stopped])) == lan_fence.MODE_ON
        assert _mode(_docker(earners=[stopped])) == lan_fence.MODE_ON

    def test_enable_records_it(self):
        client = _docker(earners=[_container("cashpilot-earnapp")])
        with (
            patch.object(lan_fence, "_SETTING", "auto"),
            patch.object(orchestrator, "_CONTAINER_NETWORK", ""),
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(lan_fence, "run_helper", return_value={"ok": True, "backend": "nft"}),
        ):
            lan_fence.enable()
        assert lan_fence.ON_MARKER.is_file()
        assert _mode(_docker(earners=[_container("cashpilot-earnapp", status="exited")])) == lan_fence.MODE_ON

    def test_legacy_records_nothing(self):
        assert _mode(_docker(earners=[_container("cashpilot-honeygain")])) == lan_fence.MODE_LEGACY
        assert not lan_fence.ON_MARKER.exists()

    def test_off_forgets_it(self):
        """The way out: after off, an install with bridge earners and no network of ours is legacy again."""
        assert _mode(_docker()) == lan_fence.MODE_ON
        assert _mode(_docker(), "off") == lan_fence.MODE_OFF
        assert not lan_fence.ON_MARKER.exists()
        assert _mode(_docker(earners=[_container("cashpilot-honeygain")])) == lan_fence.MODE_LEGACY

    def test_the_operators_network_leaves_it_alone(self):
        assert _mode(_docker()) == lan_fence.MODE_ON
        assert _mode(_docker(), operator="mine") == lan_fence.MODE_OPERATOR
        assert lan_fence.ON_MARKER.is_file()

    def test_an_unwritable_data_dir_still_resolves(self, tmp_path):
        blocker = tmp_path / "not-a-dir"
        blocker.write_text("")
        with patch.object(lan_fence, "ON_MARKER", blocker / ".isolation_on"):
            assert _mode(_docker()) == lan_fence.MODE_ON
            assert _mode(_docker(earners=[_container("cashpilot-honeygain")])) == lan_fence.MODE_LEGACY


class TestTheNetwork:
    def test_it_is_created_with_the_masquerade_off(self):
        client = _docker()
        lan_fence.ensure_network(client)
        kwargs = client.networks.create.call_args.kwargs
        assert client.networks.create.call_args.args == (lan_fence.NETWORK_NAME,)
        assert kwargs["options"]["com.docker.network.bridge.enable_ip_masquerade"] == "false"
        assert kwargs["options"]["com.docker.network.bridge.enable_icc"] == "false"
        assert kwargs["options"]["com.docker.network.bridge.name"] == lan_fence.BRIDGE_INTERFACE
        assert kwargs["labels"] == {lan_fence.NETWORK_LABEL: lan_fence.NETWORK_LABEL_VALUE}
        assert kwargs["enable_ipv6"] is False

    def test_an_empty_unlabeled_one_is_replaced(self):
        old = _network(labeled=False)
        client = _docker(old)
        lan_fence.ensure_network(client)
        old.remove.assert_called_once()
        client.networks.create.assert_called_once()

    def test_the_created_options_are_the_ones_it_checks(self):
        assert lan_fence._REQUIRED_OPTIONS == {
            "com.docker.network.bridge.name": lan_fence.BRIDGE_INTERFACE,
            "com.docker.network.bridge.enable_ip_masquerade": "false",
            "com.docker.network.bridge.enable_icc": "false",
        }

    @pytest.mark.parametrize(
        ("key", "value"),
        [
            ("com.docker.network.bridge.name", "br-other"),
            ("com.docker.network.bridge.enable_ip_masquerade", "true"),
            ("com.docker.network.bridge.enable_icc", None),
        ],
    )
    def test_a_labeled_one_the_fence_cannot_hold_is_refused(self, key, value):
        """The rules match the interface by name; on another bridge they would fence nothing."""
        net = _network()
        if value is None:
            net.attrs["Options"].pop(key)
        else:
            net.attrs["Options"][key] = value
        client = _docker(net)
        with pytest.raises(lan_fence.IsolationConflict, match=key):
            lan_fence.ensure_network(client)
        client.networks.create.assert_not_called()

    def test_an_unlabeled_one_in_use_is_left_alone(self):
        old = _network(labeled=False, containers={"abc": {}})
        client = _docker(old)
        with pytest.raises(lan_fence.IsolationConflict, match="CASHPILOT_CONTAINER_NETWORK=cashpilot-isolated"):
            lan_fence.ensure_network(client)
        old.remove.assert_not_called()
        client.networks.create.assert_not_called()


# ---------------------------------------------------------------------------
# Deploys
# ---------------------------------------------------------------------------


def _deploy(client, setting, helper_result=None, helper_error=None, old=None, network_mode=None):
    if old is None:
        client.containers.get.side_effect = NotFound("nope")
    else:
        client.containers.get.side_effect = None
        client.containers.get.return_value = old
    created = MagicMock(id="new", short_id="new")
    client.containers.run.return_value = created
    helper = MagicMock(return_value=helper_result or {"ok": True, "changed": True, "backend": "nft", "counters": {}})
    if helper_error:
        helper.side_effect = helper_error
    with (
        patch.object(lan_fence, "_SETTING", setting),
        patch.object(orchestrator, "_CONTAINER_NETWORK", ""),
        patch.object(orchestrator, "_get_client", return_value=client),
        patch.object(lan_fence, "run_helper", helper),
    ):
        orchestrator.deploy_raw(slug="honeygain", image="honeygain/honeygain", network_mode=network_mode)
    return client.containers.run.call_args.kwargs, helper


class TestDeploys:
    def test_a_fresh_install_deploys_behind_the_fence(self):
        client = _docker()
        kwargs, helper = _deploy(client, "auto")
        assert kwargs["network"] == lan_fence.NETWORK_NAME
        assert kwargs["network_mode"] is None
        assert kwargs["dns"] == ["1.1.1.1", "9.9.9.9"], "a LAN resolver is behind the fence"
        assert helper.call_args.args[1:] == ("apply", "172.18.0.0/16")
        assert lan_fence.status()["fence"]["state"] == "applied"

    def test_default_network_mode_is_the_bridge_and_is_fenced(self):
        """Docker's "default" is the same default bridge; spelled that way it must not skip the fence."""
        client = _docker()
        kwargs, helper = _deploy(client, "auto", network_mode="default")
        assert kwargs["network"] == lan_fence.NETWORK_NAME and kwargs["network_mode"] is None
        helper.assert_called_once()

    def test_an_upgraded_install_keeps_the_default_bridge(self):
        client = _docker(earners=[_container("cashpilot-earnapp")])
        kwargs, helper = _deploy(client, "auto")
        assert kwargs["network"] is None
        helper.assert_not_called()
        client.networks.create.assert_not_called()

    def test_off_keeps_the_default_bridge(self):
        client = _docker()
        kwargs, helper = _deploy(client, "off")
        assert kwargs["network"] is None
        helper.assert_not_called()

    @pytest.mark.parametrize(
        ("result", "error"),
        [({"ok": False, "backend": "legacy", "error": "can't initialize iptables table"}, None), (None, OSError("x"))],
    )
    def test_a_fence_that_cannot_be_applied_refuses_before_the_old_container_is_touched(self, result, error):
        old = MagicMock()
        old.labels = {"cashpilot.service": "honeygain"}
        client = _docker()
        with pytest.raises(orchestrator.ContainerNetworkError, match="CASHPILOT_ISOLATION=off"):
            _deploy(client, "auto", helper_result=result, helper_error=error, old=old)
        old.stop.assert_not_called()
        old.remove.assert_not_called()
        client.containers.run.assert_not_called()
        client.images.pull.assert_not_called()
        assert lan_fence.status()["fence"]["state"] == "failed"

    def test_host_networking_is_never_moved(self):
        client = _docker()
        client.containers.get.side_effect = NotFound("nope")
        client.containers.run.return_value = MagicMock(id="n", short_id="n")
        with (
            patch.object(lan_fence, "_SETTING", "on"),
            patch.object(orchestrator, "_CONTAINER_NETWORK", ""),
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(lan_fence, "run_helper") as helper,
        ):
            orchestrator.deploy_raw(slug="hostnode", image="example/hostnode", network_mode="host")
        assert client.containers.run.call_args.kwargs["network_mode"] == "host"
        helper.assert_not_called()


# ---------------------------------------------------------------------------
# The periodic check
# ---------------------------------------------------------------------------


def _reconcile(client, setting, operator="", result=None, on_helper=None):
    answer = result or {"ok": True, "backend": "nft", "counters": {}}

    def _helper(*_a, **_kw):
        if on_helper:
            on_helper()
        return answer

    with (
        patch.object(lan_fence, "_SETTING", setting),
        patch.object(orchestrator, "_CONTAINER_NETWORK", operator),
        patch.object(orchestrator, "docker_available", return_value=True),
        patch.object(orchestrator, "_get_client", return_value=client),
        patch.object(lan_fence, "run_helper", side_effect=_helper) as helper,
    ):
        return lan_fence.reconcile(), helper


class TestReconcile:
    def test_on_puts_the_full_table_back(self):
        state, helper = _reconcile(_docker(_network()), "auto")
        assert helper.call_args.kwargs["filtered"] is True
        assert state["mode"] == "on" and state["fence"]["state"] == "applied"

    def test_off_with_our_network_left_keeps_only_the_masquerade(self):
        """The way back out: earners still on the network keep their internet."""
        state, helper = _reconcile(_docker(_network()), "off")
        assert helper.call_args.kwargs["filtered"] is False
        assert state["fence"]["state"] == "reduced"

    def test_operator_keeps_the_nat_for_earners_still_on_our_network(self):
        """A custom network was chosen; earners not yet redeployed must not lose their internet on a reload."""
        net = _network(containers={"abc": {"Name": "cashpilot-honeygain"}})
        state, helper = _reconcile(_docker(net), "auto", operator="my-net")
        assert helper.call_args.kwargs["filtered"] is False
        assert state["mode"] == "operator" and state["fence"]["state"] == "reduced"

    def test_operator_with_our_network_empty_touches_nothing(self):
        _state, helper = _reconcile(_docker(_network()), "auto", operator="my-net")
        helper.assert_not_called()

    def test_off_without_our_network_touches_nothing(self):
        _state, helper = _reconcile(_docker(), "off")
        helper.assert_not_called()

    def test_legacy_names_the_exposed_earners_and_touches_nothing(self):
        state, helper = _reconcile(_docker(earners=[_container("cashpilot-earnapp")]), "auto")
        helper.assert_not_called()
        assert state["mode"] == "legacy" and state["earners_outside"] == ["earnapp"]

    def test_on_names_earners_still_off_the_network(self):
        earners = [
            _container("cashpilot-earnapp"),
            _container("cashpilot-honeygain", lan_fence.NETWORK_NAME, (lan_fence.NETWORK_NAME,)),
        ]
        state, _helper = _reconcile(_docker(_network(), earners=earners), "auto")
        assert state["earners_outside"] == ["earnapp"]

    def test_operator_names_an_earner_created_for_the_default_bridge(self):
        """Moved by hand onto the operator's network, it still has NetworkMode=bridge.

        Docker puts it back on the default bridge when it starts with no network
        left, and a recreate from its settings lands it there: seen on a live
        worker after a Docker migration recreated a hand-moved earner.
        """
        earners = [
            _container("cashpilot-proxyrack", "bridge", ("my-net",)),
            _container("cashpilot-honeygain", "my-net", ("my-net",)),
            _container("cashpilot-earnapp", "bridge", ("bridge",)),
            _container("cashpilot-repocket-p3", "container:abc", ()),
        ]
        state, _helper = _reconcile(_docker(earners=earners), "auto", operator="my-net")
        assert state["mode"] == "operator" and state["network"] == "my-net"
        assert state["earners_outside"] == ["earnapp", "proxyrack"]

    def test_no_docker_no_helper(self):
        with (
            patch.object(orchestrator, "docker_available", return_value=False),
            patch.object(lan_fence, "run_helper") as helper,
        ):
            state = lan_fence.reconcile()
        helper.assert_not_called()
        assert state["mode"] is None

    def test_a_failure_is_reported_never_raised(self):
        client = _docker()
        client.networks.create.side_effect = RuntimeError("daemon said no")
        state, _helper = _reconcile(client, "auto")
        assert state["fence"]["state"] == "failed" and "daemon said no" in state["fence"]["error"]

    def test_stopped_earners_are_listed_apart(self):
        """The switch redeploys earners_outside, and a redeploy starts the container."""
        earners = [_container("cashpilot-earnapp"), _container("cashpilot-storj", status="exited")]
        state, _helper = _reconcile(_docker(earners=earners), "auto")
        assert state["mode"] == "legacy"
        assert state["earners_outside"] == ["earnapp"] and state["earners_outside_stopped"] == ["storj"]
        state, _helper = _reconcile(_docker(_network(), earners=earners), "auto")
        assert state["earners_outside"] == ["earnapp"] and state["earners_outside_stopped"] == ["storj"]


def _orphan(name, network_id, status="exited", error=""):
    c = _container(name, lan_fence.NETWORK_NAME, (lan_fence.NETWORK_NAME,), status=status)
    c.attrs["NetworkSettings"]["Networks"][lan_fence.NETWORK_NAME] = {"NetworkID": network_id}
    c.attrs["State"] = {"Status": status, "Error": error}
    return c


class TestReattach:
    """Unraid removes user-defined networks when Docker starts; earners keep the old ID."""

    GONE = "failed to set up container networking: network 0cf2f7961ba2 not found"

    def test_an_earner_the_missing_network_stopped_is_moved_and_started(self):
        net = _network()
        c = _orphan("cashpilot-honeygain", "old-id", error=self.GONE)
        assert lan_fence.reattach(_docker(net, earners=[c]), net) == ["cashpilot-honeygain"]
        net.disconnect.assert_called_once_with(c, force=True)
        net.connect.assert_called_once_with(c)
        c.start.assert_called_once()

    @pytest.mark.parametrize("rule", ["proxied_only", "routed"])
    def test_one_that_must_not_run_from_the_boxs_ip_is_moved_but_left_stopped(self, rule, tmp_path, monkeypatch):
        """The route gate holds here too, as for a deploy, a Start and a Restart (app/route_gate.py)."""
        from app import route_gate

        monkeypatch.setattr(route_gate, "ROUTED_MARKER", str(tmp_path / ".routed"))
        if rule == "proxied_only":
            monkeypatch.setenv(route_gate.PROXIED_ONLY_ENV, "true")
        else:
            monkeypatch.delenv(route_gate.PROXIED_ONLY_ENV, raising=False)
            route_gate.mark("honeygain", 3)
        net = _network()
        c = _orphan("cashpilot-honeygain", "old-id", error=self.GONE)
        assert lan_fence.reattach(_docker(net, earners=[c]), net) == ["cashpilot-honeygain"]
        net.connect.assert_called_once_with(c)
        c.start.assert_not_called()

    @pytest.mark.parametrize(("rule", "service"), [("proxied_only", "proxy-tunnel"), ("routed", "honeygain")])
    def test_a_tunnel_is_moved_and_started_whatever_the_route_gate_says(self, rule, service, tmp_path, monkeypatch):
        """A tunnel is what keeps routed earners off the box's own IP; nothing else starts a stopped one.

        A legacy pair's tunnel carries its copy's slug, which can also be routed through another proxy.
        """
        from app import route_gate
        from app.constants import LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, ROLE_TUNNEL

        monkeypatch.setattr(route_gate, "ROUTED_MARKER", str(tmp_path / ".routed"))
        if rule == "proxied_only":
            monkeypatch.setenv(route_gate.PROXIED_ONLY_ENV, "true")
        else:
            monkeypatch.delenv(route_gate.PROXIED_ONLY_ENV, raising=False)
            route_gate.mark(service, 5)
        net = _network()
        tunnel = _orphan("cashpilot-tunnel-p3", "old-id", error=self.GONE)
        tunnel.labels.update(
            {"cashpilot.service": service, LABEL_MANAGED: "true", LABEL_ROLE: ROLE_TUNNEL, LABEL_PROXY: "3"}
        )
        tunnel.attrs["Config"] = {"Image": "drumsergio/cashpilot-tunnel:1.2.3"}
        assert lan_fence.reattach(_docker(net, earners=[tunnel]), net) == ["cashpilot-tunnel-p3"]
        net.connect.assert_called_once_with(tunnel)
        tunnel.start.assert_called_once()

    def test_a_direct_earner_carrying_copy_or_tunnel_labels_is_left_stopped(self, tmp_path, monkeypatch):
        """Its network decides, not labels a direct deploy once kept (DeploySpec.labels)."""
        from app import route_gate
        from app.constants import LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, ROLE_TUNNEL

        monkeypatch.setattr(route_gate, "ROUTED_MARKER", str(tmp_path / ".routed"))
        monkeypatch.setenv(route_gate.PROXIED_ONLY_ENV, "true")
        net = _network()
        c = _orphan("cashpilot-honeygain", "old-id", error=self.GONE)
        c.labels.update(
            {"cashpilot.service": "honeygain", LABEL_MANAGED: "true", LABEL_ROLE: ROLE_TUNNEL, LABEL_PROXY: "3"}
        )
        c.attrs["Config"] = {"Image": "honeygain/honeygain:1.0"}
        assert lan_fence.reattach(_docker(net, earners=[c]), net) == ["cashpilot-honeygain"]
        c.start.assert_not_called()

    def test_a_direct_earner_made_under_a_tunnels_name_is_left_stopped(self, tmp_path, monkeypatch):
        """Before deploy_raw refused the name, a direct deploy of slug tunnel-p3 took cashpilot-tunnel-p3."""
        from app import route_gate
        from app.constants import LABEL_MANAGED, LABEL_PROXY, LABEL_ROLE, LABEL_VERSION, ROLE_TUNNEL

        monkeypatch.setattr(route_gate, "ROUTED_MARKER", str(tmp_path / ".routed"))
        monkeypatch.setenv(route_gate.PROXIED_ONLY_ENV, "true")
        net = _network()
        c = _orphan("cashpilot-tunnel-p3", "old-id", error=self.GONE)
        c.labels.update(
            {
                "cashpilot.service": "tunnel-p3",
                LABEL_MANAGED: "true",
                LABEL_ROLE: ROLE_TUNNEL,
                LABEL_PROXY: "3",
                LABEL_VERSION: "1",
            }
        )
        assert lan_fence.reattach(_docker(net, earners=[c]), net) == ["cashpilot-tunnel-p3"]
        net.connect.assert_called_once_with(c)
        c.start.assert_not_called()

    def test_a_fence_gated_one_is_moved_but_left_to_the_guard(self):
        net = _network()
        c = _orphan("cashpilot-mysterium", "old-id", error=self.GONE)
        assert lan_fence.reattach(_docker(net, earners=[c]), net) == ["cashpilot-mysterium"]
        net.connect.assert_called_once_with(c)
        c.start.assert_not_called()

    def test_one_the_owner_stopped_is_moved_but_left_stopped(self):
        net = _network()
        c = _orphan("cashpilot-storj", "old-id")
        assert lan_fence.reattach(_docker(net, earners=[c]), net) == ["cashpilot-storj"]
        net.connect.assert_called_once_with(c)
        c.start.assert_not_called()

    @pytest.mark.parametrize(
        ("network_id", "status"), [("net-cashpilot-isolated", "exited"), ("", "created"), ("old-id", "running")]
    )
    def test_earners_on_the_current_network_are_not_touched(self, network_id, status):
        """A never-started container has no NetworkID yet and resolves by name."""
        net = _network()
        c = _orphan("cashpilot-honeygain", network_id, status=status, error=self.GONE)
        assert lan_fence.reattach(_docker(net, earners=[c]), net) == []
        net.disconnect.assert_not_called()
        c.start.assert_not_called()

    def test_one_failure_does_not_stop_the_rest(self):
        net = _network()
        a = _orphan("cashpilot-a", "old-id", error=self.GONE)
        b = _orphan("cashpilot-b", "old-id", error=self.GONE)
        net.connect.side_effect = [RuntimeError("nope"), None]
        assert lan_fence.reattach(_docker(net, earners=[a, b]), net) == ["cashpilot-b"]

    def test_every_apply_reattaches_after_writing_the_table(self):
        """The recreated network is what reconcile sees after a reboot; the earners come back behind the fence."""
        c = _orphan("cashpilot-honeygain", "old-id", error=self.GONE)
        client = _docker(earners=[c])
        order = []
        c.start.side_effect = lambda: order.append("start")
        state, helper = _reconcile(client, "auto", on_helper=lambda: order.append("helper"))
        net = client._nets[lan_fence.NETWORK_NAME]
        net.connect.assert_called_once_with(c)
        assert order == ["helper", "start"]
        assert state["fence"]["state"] == "applied"

    def test_a_failed_apply_starts_no_earner(self):
        c = _orphan("cashpilot-honeygain", "old-id", error=self.GONE)
        client = _docker(earners=[c])
        state, _helper = _reconcile(client, "auto", result={"ok": False, "error": "nft: no"})
        c.start.assert_not_called()
        assert state["fence"]["state"] == "failed"


class TestTheMixedReboot:
    """An upgraded install switched over, with a stopped earner left on the default bridge, after Unraid's reboot."""

    def _client(self):
        fenced = _orphan("cashpilot-honeygain", "old-id", error=TestReattach.GONE)
        stopped = _container("cashpilot-storj", status="exited")
        return _docker(earners=[fenced, stopped]), fenced

    def test_reconcile_recreates_the_network_and_brings_the_earner_back(self):
        client, fenced = self._client()
        state, _helper = _reconcile(client, "auto")
        assert state["mode"] == "on" and state["network"] == lan_fence.NETWORK_NAME
        assert state["fence"]["state"] == "applied"
        client._nets[lan_fence.NETWORK_NAME].connect.assert_called_once_with(fenced)
        fenced.start.assert_called_once()
        assert state["earners_outside_stopped"] == ["storj"]

    def test_the_next_deploy_lands_behind_the_fence(self):
        client, _fenced = self._client()
        kwargs, _helper = _deploy(client, "auto")
        assert kwargs["network"] == lan_fence.NETWORK_NAME


@patch.object(lan_fence, "_egress", {"ip": None})
def test_the_helper_gets_the_egress_ip():
    lan_fence.set_egress_ip("81.61.1.9")
    client = MagicMock()
    helper = client.containers.create.return_value
    helper.wait.return_value = {"StatusCode": 0}
    helper.logs.return_value = b'{"ok": true}'
    client.containers.get.side_effect = NotFound("gone")
    with patch.object(lan_fence, "_helper_image", return_value="img"):
        lan_fence.run_helper(client, "apply", "172.18.0.0/16")
    env = client.containers.create.call_args.kwargs["environment"]
    assert env["FENCE_EGRESS"] == "81.61.1.9"
    assert {"FENCE_EXITS", "FENCE_EXITS_COMPLETE"} <= set(env), "the owner's other exits go to every filtered run"
    lan_fence.set_egress_ip("10.0.0.1")
    assert lan_fence._egress["ip"] == "81.61.1.9", "a LAN answer is a failed lookup: never dropped, the last IP kept"


def _answers(table):
    """A getaddrinfo stand-in: a name in ``table`` answers its addresses, any other fails."""

    def lookup(name, *_args, **_kwargs):
        if name not in table:
            raise socket.gaierror(f"no answer for {name}")
        return [(socket.AF_INET, socket.SOCK_STREAM, 6, "", (ip, 0)) for ip in table[name]]

    return lookup


def test_the_helper_gets_the_owners_other_exits():
    """CASHPILOT_FENCE_EXITS (addresses and DDNS names) and the other boxes' exits, without this box's own."""
    setting = "62.4.5.6, Home.Example.net.,2001:db8::1, not a host!, 10.0.0.1,81.61.1.9"
    with (
        patch.object(lan_fence, "_EXITS_SETTING", setting),
        patch.object(lan_fence, "_egress", {"ip": "81.61.1.9"}),
        patch.object(lan_fence, "_fleet_exits", {"ips": None}),
        patch.object(lan_fence.socket, "getaddrinfo", _answers({"home.example.net": ["88.1.2.3", "10.0.0.5"]})),
    ):
        assert lan_fence.exit_env() == {
            "FENCE_EGRESS": "81.61.1.9",
            "FENCE_EXITS": "62.4.5.6,88.1.2.3",
            "FENCE_EXITS_COMPLETE": "0",
        }, "until the UI answers, the list may be short: the table keeps what it drops"
        assert lan_fence.set_fleet_exits(["81.61.1.9", "95.1.1.1", "192.168.1.1"]) is True
        assert lan_fence.set_fleet_exits(["95.1.1.1", "81.61.1.9"]) is False
        assert lan_fence.exit_env() == {
            "FENCE_EGRESS": "81.61.1.9",
            "FENCE_EXITS": "62.4.5.6,88.1.2.3,95.1.1.1",
            "FENCE_EXITS_COMPLETE": "1",
        }


def test_a_name_that_does_not_answer_keeps_the_drops():
    """A DNS outage is not an exit that went: the helper keeps the table's drops until the name answers."""
    with (
        patch.object(lan_fence, "_EXITS_SETTING", "gone.example.net,62.4.5.6"),
        patch.object(lan_fence, "_egress", {"ip": None}),
        patch.object(lan_fence, "_fleet_exits", {"ips": []}),
        patch.object(lan_fence.socket, "getaddrinfo", _answers({})),
    ):
        assert lan_fence.exit_env() == {"FENCE_EGRESS": "", "FENCE_EXITS": "62.4.5.6", "FENCE_EXITS_COMPLETE": "0"}


def test_a_single_box_without_settings_sends_an_empty_complete_list():
    """One box, one line: nothing changes for it, and a gone exit is still removed."""
    with (
        patch.object(lan_fence, "_EXITS_SETTING", ""),
        patch.object(lan_fence, "_egress", {"ip": "81.61.1.9"}),
        patch.object(lan_fence, "_fleet_exits", {"ips": ["81.61.1.9"]}),
    ):
        assert lan_fence.exit_env() == {"FENCE_EGRESS": "81.61.1.9", "FENCE_EXITS": "", "FENCE_EXITS_COMPLETE": "1"}


def test_the_exit_list_and_the_helpers_own_exit_come_from_one_reading():
    """A heartbeat that changes this box's exit mid-run must not leave the old one out of both."""
    state = {"ip": "81.61.1.9"}

    def resolve(names):
        state["ip"] = "95.1.1.1"  # the heartbeat lands while the names resolve
        return [], True

    with (
        patch.object(lan_fence, "_EXITS_SETTING", ""),
        patch.object(lan_fence, "_egress", state),
        patch.object(lan_fence, "_fleet_exits", {"ips": ["81.61.1.9", "95.1.1.1"]}),
        patch.object(lan_fence, "_resolve", side_effect=resolve),
    ):
        env = lan_fence.exit_env()
    assert env["FENCE_EGRESS"] == "81.61.1.9"
    assert env["FENCE_EXITS"] == "95.1.1.1"


def _tunnel(ip, files, net=lan_fence.NETWORK_NAME):
    c = MagicMock()
    c.attrs = {"NetworkSettings": {"Networks": {net: {"IPAddress": ip}}}}
    c.files = files
    return c


def test_tunnel_env_names_each_running_tunnel_and_how_it_reaches_its_proxy():
    client = MagicMock()
    client.containers.list.return_value = [
        _tunnel("172.18.0.5", {"kind": "tailscale"}),
        _tunnel("172.18.0.6", {"kind": "socks5", "proxy_ip": "88.1.2.3", "proxy_port": "1080"}),
        _tunnel("172.18.0.8", {"kind": "wireguard", "proxy_ip": "95.1.1.1", "proxy_port": "51820"}),
        _tunnel("172.18.0.9", {"kind": "wireguard", "proxy_ip": "95.1.1.1"}),
        _tunnel("10.0.0.5", {"kind": "tailscale"}, net="bridge"),
        _tunnel("172.18.0.7", {}),
    ]
    with patch("app.proxy_tunnel._read_secret_file", side_effect=lambda c, key: c.files.get(key)):
        env = lan_fence.tunnel_env(client)
    assert env == {"FENCE_TUNNELS": "172.18.0.5:udp,172.18.0.6:tcp:88.1.2.3:1080,172.18.0.8:udp:95.1.1.1:51820"}, (
        "unreadable or elsewhere: none"
    )
    filters = client.containers.list.call_args.kwargs["filters"]
    assert filters["status"] == "running" and "cashpilot.role=tunnel" in filters["label"]
    client.containers.list.side_effect = RuntimeError("docker down")
    assert lan_fence.tunnel_env(client) == {"FENCE_TUNNELS": ""}, "no listing: no exception, the drops hold"


def test_a_tunnel_that_starts_has_the_fence_applied_at_once():
    """Its bridge address exists only from its start; the five-minute pass would come after it gave up."""
    from app import proxy_tunnel

    tunnel = MagicMock()
    tunnel.status = "running"
    tunnel.exec_run.return_value = (0, b'{"ip": "185.66.46.71", "country": "ES"}')
    with patch.object(lan_fence, "tunnel_started") as hook:
        assert proxy_tunnel._wait_ready(tunnel, timeout=5)["ip"] == "185.66.46.71"
    hook.assert_called_once()


def test_tunnel_started_applies_only_in_on_mode_and_never_raises():
    with patch.object(lan_fence, "apply_fence") as apply, patch.object(lan_fence, "_orchestrator"):
        lan_fence._state["mode"] = lan_fence.MODE_OPERATOR
        lan_fence.tunnel_started()
        apply.assert_not_called()
        lan_fence._state["mode"] = lan_fence.MODE_ON
        lan_fence.tunnel_started()
        apply.assert_called_once()
        apply.side_effect = RuntimeError("helper failed")
        lan_fence.tunnel_started()


def test_a_tunnel_the_heartbeat_starts_has_the_fence_applied():
    """A tunnel started again by the heartbeat gets a new bridge address, and with it its exception."""
    from app import proxy_tunnel

    tunnel = MagicMock()
    tunnel.name = "cashpilot-tunnel-p3"
    tunnel.status = "exited"
    with (
        patch.object(proxy_tunnel, "held", return_value=set()),
        patch.object(proxy_tunnel, "_restarts_by_itself", return_value=False),
        patch.object(proxy_tunnel, "refresh_proxy_ip"),
        patch.object(lan_fence, "tunnel_started") as hook,
    ):
        proxy_tunnel._start_down_tunnel(tunnel, "3", "cashpilot-earnfm-p3")
        tunnel.start.assert_called_once()
        hook.assert_called_once()
        tunnel.status = "running"
        proxy_tunnel._start_down_tunnel(tunnel, "3", "cashpilot-earnfm-p3")
    hook.assert_called_once()  # nothing started the second time: nothing to fence


def _reply(body):
    resp = MagicMock()
    resp.json.return_value = body
    return resp


def test_the_ui_reply_hands_over_the_other_exits():
    with patch.object(lan_fence, "_fleet_exits", {"ips": None}):
        assert worker_api._apply_fleet_exits_reply(_reply({"status": "ok"})) is True, "an older UI: no other exits"
        assert lan_fence._fleet_exits["ips"] == []
        assert worker_api._apply_fleet_exits_reply(_reply({"fleet_exits": ["95.1.1.1", "10.0.0.1"]})) is True
        assert lan_fence._fleet_exits["ips"] == ["95.1.1.1"]
        assert worker_api._apply_fleet_exits_reply(_reply({"status": "ok"})) is False, (
            "a UI rolled back to before the list: keep the drops it gave"
        )
        assert lan_fence._fleet_exits["ips"] == ["95.1.1.1"]
        assert worker_api._apply_fleet_exits_reply(_reply({"fleet_exits": []})) is True
        assert lan_fence._fleet_exits["ips"] == []
    with patch.object(lan_fence, "_fleet_exits", {"ips": None}):
        assert worker_api._apply_fleet_exits_reply(_reply({"fleet_exits": None})) is False, (
            "a UI that could not read the fleet: still unknown, so the table keeps its drops"
        )
        assert lan_fence._fleet_exits["ips"] is None


@pytest.mark.parametrize(("docker_ok", "checks"), [(True, 1), (False, 0)])
def test_new_fleet_exits_are_fenced_at_once(docker_ok, checks):
    client = MagicMock()
    client.__aenter__ = AsyncMock(return_value=client)
    client.__aexit__ = AsyncMock(return_value=False)
    client.post = AsyncMock(return_value=_reply({"status": "ok", "fleet_exits": ["95.1.1.1"]}))
    with (
        patch.object(worker_api, "_detect_egress_ip", AsyncMock(return_value="81.61.1.9")),
        patch.object(worker_api, "_worker_key", "own"),
        patch.object(worker_api, "UI_URL", "http://ui:8080"),
        patch("app.worker_api.orchestrator.get_status", return_value=[]),
        patch("app.worker_api.orchestrator.docker_available", return_value=docker_ok),
        patch("app.worker_api.httpx.AsyncClient", return_value=client),
        patch.object(lan_fence, "run_helper"),
        patch.object(lan_fence, "_egress", {"ip": "81.61.1.9"}),
        patch.object(lan_fence, "_fleet_exits", {"ips": None}),
        patch.object(worker_api, "_check_fence", AsyncMock()) as check,
    ):
        asyncio.run(worker_api._send_heartbeat())
        assert lan_fence._fleet_exits["ips"] == ["95.1.1.1"]
    assert check.await_count == checks


def test_the_ui_hands_every_box_the_fleets_exits(tmp_path):
    """Zero config: each box drops the other boxes' public IPv4s. Phones and failed detections are left out."""
    from app import database, main

    async def go():
        with (
            patch.object(database, "DB_DIR", tmp_path),
            patch.object(database, "DB_PATH", tmp_path / "fleet.db"),
            patch.object(main, "_authenticate_worker_heartbeat", AsyncMock(return_value="ok")),
            patch.object(main.database, "confirm_worker_key", AsyncMock()),
            patch.object(main, "_earnings_for_worker", AsyncMock(return_value=None)),
        ):
            await database.init_db()

            async def beat(cid, info):
                body = main.WorkerHeartbeat(name=cid, client_id=cid, containers=[], system_info=info)
                return await main.api_worker_heartbeat(MagicMock(), body)

            await beat("site-b", {"egress_ip": "95.1.1.1"})
            await beat("v6-only", {"egress_ip": "2a01:4f8::1"})
            await beat("lan-answer", {"egress_ip": "192.168.1.5"})
            phone = await beat("phone", {"os": "Android", "egress_ip": "80.58.0.1"})
            home = await beat("home", {"egress_ip": "81.61.1.9"})
            with patch.object(main.database, "list_workers", AsyncMock(side_effect=RuntimeError("locked"))):
                unread = await beat("home", {"egress_ip": "81.61.1.9"})
            # site-b's hourly lookup fails: its line is the same line, so its drop stays.
            failed = await beat("site-b", {"egress_ip": None})
            return home, phone, unread, failed

    with patch.object(main, "_last_fleet_exit", {}):
        home, phone, unread, failed = asyncio.run(go())
    assert home["fleet_exits"] == ["81.61.1.9", "95.1.1.1"]
    assert "fleet_exits" not in phone, "a phone has no fence"
    assert unread["fleet_exits"] is None, "could not read is not an empty fleet: the worker keeps its list"
    assert failed["fleet_exits"] == ["81.61.1.9", "95.1.1.1"], "a failed lookup keeps the box's last exit"


def test_a_removed_box_takes_its_last_exit_with_it():
    from app import main

    async def go(workers):
        with patch.object(main.database, "list_workers", AsyncMock(return_value=workers)):
            return await main._fleet_exits()

    with patch.object(main, "_last_fleet_exit", {}):
        both = [
            {"id": 1, "system_info": '{"egress_ip": "81.61.1.9"}'},
            {"id": 2, "system_info": '{"egress_ip": "95.1.1.1"}'},
        ]
        assert asyncio.run(go(both)) == ["81.61.1.9", "95.1.1.1"]
        assert asyncio.run(go([both[0], {"id": 2, "system_info": "{}"}])) == ["81.61.1.9", "95.1.1.1"]
        assert asyncio.run(go([both[0]])) == ["81.61.1.9"], "removed: its drop goes"
        assert asyncio.run(go([both[0], {"id": 2, "system_info": "{}"}])) == ["81.61.1.9"], "and is not remembered"
        moved = [both[0], {"id": 2, "system_info": '{"egress_ip": "62.4.5.6"}'}]
        assert asyncio.run(go(moved)) == ["62.4.5.6", "81.61.1.9"], "a new address replaces the old"


# ---------------------------------------------------------------------------
# The switch: worker route, UI route, fleet page
# ---------------------------------------------------------------------------


@asynccontextmanager
async def _noop_lifespan(a):
    yield


def _worker_client():
    worker_api.app.router.lifespan_context = _noop_lifespan
    return TestClient(worker_api.app, raise_server_exceptions=False)


class TestTheWorkerRoute:
    def _post(self, body, key=None, **patches):
        headers = {"Authorization": f"Bearer {key or worker_api.API_KEY}"}
        with (
            patch.object(worker_api, "_worker_key", None),
            patch.object(worker_api, "API_KEY", "shared-key"),
            patch.object(lan_fence, "enable", **patches) as enable,
        ):
            headers["Authorization"] = f"Bearer {key or 'shared-key'}"
            return _worker_client().post("/api/isolation", json=body, headers=headers), enable

    def test_it_needs_the_fleet_key(self):
        resp, enable = self._post({"enable": True}, key="nope", return_value={})
        assert resp.status_code == 401
        enable.assert_not_called()

    def test_it_turns_isolation_on(self):
        resp, enable = self._post({"enable": True}, return_value={"mode": "on", "earners_outside": ["earnapp"]})
        assert resp.status_code == 200 and resp.json()["earners_outside"] == ["earnapp"]
        enable.assert_called_once()

    @pytest.mark.parametrize("body", [{"enable": False}, {}, ["enable"]])
    def test_it_never_turns_it_off(self, body):
        resp, enable = self._post(body, return_value={})
        assert resp.status_code == 400 and "CASHPILOT_ISOLATION=off" in resp.json()["detail"]
        enable.assert_not_called()

    def test_a_conflict_says_how_to_fix_it(self):
        resp, _ = self._post({"enable": True}, side_effect=lan_fence.IsolationConflict("set this or that"))
        assert resp.status_code == 409 and resp.json()["detail"] == "set this or that"


class TestOutsideAndHelperOwnership:
    def test_an_earner_on_our_network_and_another_is_outside(self):
        both = _container("cashpilot-repocket", lan_fence.NETWORK_NAME, (lan_fence.NETWORK_NAME, "lan"))
        only = _container("cashpilot-honeygain", lan_fence.NETWORK_NAME, (lan_fence.NETWORK_NAME,))
        found = lan_fence._outside_containers(_docker(_network(), earners=[both, only]), lan_fence.NETWORK_NAME)
        assert [c.name for c in found] == ["cashpilot-repocket"]

    def test_an_earner_on_our_network_but_created_for_the_bridge_is_outside(self):
        moved = _container("cashpilot-proxyrack", "bridge", (lan_fence.NETWORK_NAME,))
        default = _container("cashpilot-earnfm", "default", (lan_fence.NETWORK_NAME,))
        only = _container("cashpilot-honeygain", lan_fence.NETWORK_NAME, (lan_fence.NETWORK_NAME,))
        found = lan_fence._outside_containers(
            _docker(_network(), earners=[moved, default, only]), lan_fence.NETWORK_NAME
        )
        assert [c.name for c in found] == ["cashpilot-proxyrack", "cashpilot-earnfm"]

    def test_a_foreign_container_by_the_helpers_name_is_left_alone(self):
        foreign = MagicMock(labels={})
        client = MagicMock()
        client.containers.get.return_value = foreign
        lan_fence._clear_helper(client)
        foreign.remove.assert_not_called()
        ours = _helper_container("exited", finished=_ago(3600))
        client.containers.get.return_value = ours
        lan_fence._clear_helper(client)
        ours.remove.assert_called_once_with(force=True, v=True)


def _ago(seconds):
    return (datetime.now(UTC) - timedelta(seconds=seconds)).isoformat().replace("+00:00", "123Z")


def _helper_container(status, created=None, finished="0001-01-01T00:00:00Z"):
    c = MagicMock(labels={lan_fence.PROBE_LABEL: "fence"})
    c.attrs = {
        "Created": created or _ago(3600),
        "State": {"Status": status, "Running": status == "running", "Restarting": False, "FinishedAt": finished},
    }
    return c


def _run_helper(client):
    mine = client.containers.create.return_value
    mine.wait.return_value = {"StatusCode": 0}
    mine.logs.return_value = b'{"ok": true}'
    with patch.object(lan_fence, "_helper_image", return_value="img"), patch.object(lan_fence, "HELPER_POLL", 0):
        return lan_fence.run_helper(client, "apply", "172.18.0.0/16"), mine


class TestAnotherProcesssHelper:
    """The Desktop app runs the same helper, by the same name and label, on a host that can run both."""

    @pytest.mark.parametrize(
        "theirs",
        [
            pytest.param(lambda: _helper_container("running"), id="running"),
            pytest.param(lambda: _helper_container("created", created=_ago(1)), id="just-created"),
            pytest.param(lambda: _helper_container("exited", finished=_ago(1)), id="just-exited"),
        ],
    )
    def test_a_helper_still_in_use_is_waited_for_never_killed(self, theirs):
        other = theirs()
        client = MagicMock()
        client.containers.get.side_effect = [other, other, NotFound("gone")]
        result, mine = _run_helper(client)
        assert result == {"ok": True}
        other.remove.assert_not_called()
        assert client.containers.get.call_count == 3, "it looked again until the other side removed it"
        client.containers.create.assert_called_once()
        mine.remove.assert_called_once_with(force=True, v=True)

    def test_a_leftover_is_removed(self):
        stale = _helper_container("exited", finished=_ago(3600))
        client = MagicMock()
        client.containers.get.return_value = stale
        _run_helper(client)
        stale.remove.assert_called_once_with(force=True, v=True)

    def test_one_still_there_after_the_helper_timeout_is_removed(self):
        stuck = _helper_container("running")
        client = MagicMock()
        client.containers.get.return_value = stuck
        with patch.object(lan_fence, "HELPER_TIMEOUT", 0), patch.object(lan_fence, "HELPER_GRACE", 0):
            _run_helper(client)
        stuck.remove.assert_called_once_with(force=True, v=True)

    def test_a_helper_that_replaced_the_one_waited_for_gets_its_own_wait(self):
        first, second = _helper_container("running"), _helper_container("running")
        first.id, second.id = "first", "second"
        client = MagicMock()
        client.containers.get.side_effect = [first, second, NotFound("gone")]
        # first is seen at t=0; second only at t=11, past first's deadline of 10.
        clock = iter([0.0, 0.0, 11.0, 11.0])
        with (
            patch.object(lan_fence, "HELPER_TIMEOUT", 10),
            patch.object(lan_fence, "HELPER_GRACE", 0),
            patch.object(lan_fence, "HELPER_POLL", 0),
            patch.object(lan_fence.time, "monotonic", side_effect=lambda: next(clock, 11.0)),
        ):
            lan_fence._clear_helper(client)
        second.remove.assert_not_called()
        first.remove.assert_not_called()

    def test_only_its_own_helper_is_removed_afterwards(self):
        """By its own object: a name lookup after the run could find the other side's new helper."""
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        _, mine = _run_helper(client)
        mine.remove.assert_called_once_with(force=True, v=True)
        assert client.containers.get.call_count == 1, "no lookup by name after the run"

    def test_a_name_conflict_from_a_racing_create_is_tried_once_more(self):
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        mine = client.containers.create.return_value
        response = MagicMock(status_code=409)
        client.containers.create.side_effect = [APIError("Conflict", response=response), mine]
        result, _ = _run_helper(client)
        assert result == {"ok": True}
        assert client.containers.create.call_count == 2

    def test_a_helper_that_never_started_leaves_nothing_to_remove(self):
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        client.containers.create.side_effect = APIError("boom", response=MagicMock(status_code=500))
        with pytest.raises(APIError):
            _run_helper(client)
        assert client.containers.create.call_count == 1

    def test_a_helper_that_fails_to_start_is_removed_by_its_id(self):
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        mine = client.containers.create.return_value
        mine.start.side_effect = APIError("no such image layer", response=MagicMock(status_code=500))
        with pytest.raises(APIError):
            _run_helper(client)
        mine.remove.assert_called_once_with(force=True, v=True)

    def test_a_missing_image_is_pulled_once(self):
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        mine = client.containers.create.return_value
        client.containers.create.side_effect = [ImageNotFound("img"), mine]
        result, _ = _run_helper(client)
        assert result == {"ok": True}
        client.images.pull.assert_called_once_with("img")

    @staticmethod
    def _proxy_404(message: str) -> NotFound:
        """The error docker-py raises for a 404 from the socket proxy, built the
        way docker.errors.create_api_error_from_http_exception builds it."""
        response = MagicMock(status_code=404)
        return NotFound("404 Client Error: Not Found", response=response, explanation=message)

    def test_the_proxys_404_for_a_missing_image_is_pulled_once(self):
        """Behind sockguard a missing image is a plain NotFound, not ImageNotFound:
        without the pull the fence fails on a daemon that lacks the worker image."""
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        mine = client.containers.create.return_value
        missing = self._proxy_404('owner policy could not resolve image "img" referenced by container create')
        assert not isinstance(missing, ImageNotFound), "the fake must be what docker-py raises for this 404"
        client.containers.create.side_effect = [missing, mine]
        result, _ = _run_helper(client)
        assert result == {"ok": True}
        client.images.pull.assert_called_once_with("img")

    @pytest.mark.parametrize(
        "message",
        [
            'owner policy could not resolve image "other:1.0" referenced by container create',
            'owner policy could not resolve network "cashpilot-isolated"',
            "page not found",
        ],
    )
    def test_any_other_404_is_raised_without_a_pull(self, message):
        client = MagicMock()
        client.containers.get.side_effect = NotFound("gone")
        client.containers.create.side_effect = self._proxy_404(message)
        with pytest.raises(NotFound):
            _run_helper(client)
        client.images.pull.assert_not_called()


class TestEnable:
    def test_off_setting_is_refused(self):
        with (
            patch.object(lan_fence, "_SETTING", "off"),
            patch.object(orchestrator, "_CONTAINER_NETWORK", ""),
            # A restart keeps the old environment: only recreating the container drops the setting.
            pytest.raises(lan_fence.IsolationConflict, match="CASHPILOT_ISOLATION=off.*docker compose up -d"),
        ):
            lan_fence.enable()

    def test_operator_network_is_refused(self):
        with (
            patch.object(orchestrator, "_CONTAINER_NETWORK", "mine"),
            pytest.raises(lan_fence.IsolationConflict, match="CASHPILOT_CONTAINER_NETWORK=mine"),
        ):
            lan_fence.enable()

    def test_it_returns_the_earners_to_move(self):
        client = _docker(earners=[_container("cashpilot-earnapp"), _container("cashpilot-mysterium", "host")])
        with (
            patch.object(lan_fence, "_SETTING", "auto"),
            patch.object(orchestrator, "_CONTAINER_NETWORK", ""),
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(lan_fence, "run_helper", return_value={"ok": True, "backend": "nft"}),
        ):
            state = lan_fence.enable()
        assert state["mode"] == "on" and state["earners_outside"] == ["earnapp"]
        assert lan_fence.NETWORK_NAME in client._nets


class TestPodman:
    """Podman's Docker-compatible API cannot hold the fence's network, so it is never fenced."""

    @pytest.mark.parametrize(
        ("version", "podman"),
        [
            (PODMAN_VERSION, True),
            ({"Platform": {"Name": "Podman Engine"}}, True),
            ({"Platform": {"Name": "Docker Engine - Community"}, "Components": [{"Name": "Engine"}]}, False),
            ({}, False),
        ],
    )
    def test_it_is_detected_from_the_version(self, version, podman):
        client = MagicMock()
        client.version.return_value = version
        assert lan_fence.is_podman(client) is podman

    def test_an_engine_that_does_not_answer_fails_closed(self):
        client = MagicMock()
        client.version.side_effect = OSError("no answer")
        with pytest.raises(RuntimeError, match="cannot tell Docker from Podman"):
            lan_fence.is_podman(client)

    @pytest.mark.parametrize("setting", ["auto", "on"])
    def test_a_deploy_is_refused_when_the_engine_cannot_be_identified(self, setting):
        old = MagicMock()
        old.labels = {"cashpilot.service": "honeygain"}
        client = _docker()
        client.version.side_effect = OSError("no answer")
        with pytest.raises(orchestrator.ContainerNetworkError, match="cannot tell Docker from Podman"):
            _deploy(client, setting, old=old)
        old.stop.assert_not_called()
        old.remove.assert_not_called()
        client.containers.run.assert_not_called()
        client.networks.create.assert_not_called()

    def test_off_never_asks_for_the_version(self):
        client = _docker()
        client.version.side_effect = OSError("no answer")
        assert _mode(client, "off") == lan_fence.MODE_OFF

    @pytest.mark.parametrize("setting", ["auto", "on"])
    def test_it_resolves_to_unsupported_and_records_nothing(self, setting):
        assert _mode(_podman(), setting) == lan_fence.MODE_UNSUPPORTED
        assert not lan_fence.ON_MARKER.exists()

    def test_off_and_the_operators_network_still_win(self):
        assert _mode(_podman(), "off") == lan_fence.MODE_OFF
        assert _mode(_podman(), operator="mine") == lan_fence.MODE_OPERATOR

    def test_a_deploy_goes_to_the_default_network_without_the_fence(self):
        client = _podman()
        kwargs, helper = _deploy(client, "auto")
        assert kwargs["network"] is None
        helper.assert_not_called()
        client.networks.create.assert_not_called()

    def test_with_isolation_on_a_deploy_is_refused_before_the_old_container_is_touched(self):
        old = MagicMock()
        old.labels = {"cashpilot.service": "honeygain"}
        client = _podman()
        with pytest.raises(orchestrator.ContainerNetworkError, match="Podman"):
            _deploy(client, "on", old=old)
        old.stop.assert_not_called()
        old.remove.assert_not_called()
        client.containers.run.assert_not_called()

    def test_the_check_reports_it_and_runs_no_helper(self):
        state, helper = _reconcile(_podman(), "auto")
        helper.assert_not_called()
        assert state["mode"] == "unsupported" and state["network"] is None
        assert state["fence"]["state"] == "unsupported" and "Podman" in state["fence"]["error"]

    def test_turning_it_on_is_refused(self):
        client = _podman(earners=[_container("cashpilot-earnapp")])
        with (
            patch.object(lan_fence, "_SETTING", "auto"),
            patch.object(orchestrator, "_CONTAINER_NETWORK", ""),
            patch.object(orchestrator, "_get_client", return_value=client),
            patch.object(lan_fence, "run_helper") as helper,
            pytest.raises(lan_fence.IsolationConflict, match="Podman"),
        ):
            lan_fence.enable()
        helper.assert_not_called()
        assert not lan_fence.ON_MARKER.exists()

    def test_the_isolation_check_says_why_the_earners_are_exposed(self):
        found = isolation_check.placement_findings([_container("cashpilot-earnapp")], "", lan_fence.MODE_UNSUPPORTED)
        assert found[0]["kind"] == "no_isolated_network" and "Podman" in found[0]["detail"]


class TestTheUiRoute:
    def test_owner_only(self):
        ui_app.router.lifespan_context = _noop_lifespan
        with (
            patch("app.main.auth.get_current_user", return_value={"uid": 2, "u": "w", "r": "writer"}),
            patch("app.main._proxy_to_worker", new_callable=AsyncMock) as proxy,
        ):
            resp = TestClient(ui_app, raise_server_exceptions=False).post("/api/workers/1/isolation")
        assert resp.status_code in (401, 403)
        proxy.assert_not_called()

    def test_it_proxies_enable_only(self):
        ui_app.router.lifespan_context = _noop_lifespan
        with (
            patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "admin", "r": "owner"}),
            patch("app.main._proxy_to_worker", new_callable=AsyncMock, return_value={"mode": "on"}) as proxy,
        ):
            resp = TestClient(ui_app, raise_server_exceptions=False).post("/api/workers/1/isolation")
        assert resp.status_code == 200
        assert proxy.call_args.args == (1, "POST", "/api/isolation")
        assert proxy.call_args.kwargs["json"] == {"enable": True}

    def test_not_a_get(self):
        ui_app.router.lifespan_context = _noop_lifespan
        with patch("app.main.auth.get_current_user", return_value={"uid": 1, "u": "admin", "r": "owner"}):
            resp = TestClient(ui_app, raise_server_exceptions=False).get("/api/workers/1/isolation")
        assert resp.status_code == 405


@pytest.mark.parametrize(("docker_ok", "offered"), [(True, True), (False, False)])
def test_the_heartbeat_carries_the_isolation_state(docker_ok, offered):
    sent = {}
    client = MagicMock()
    client.__aenter__ = AsyncMock(return_value=client)
    client.__aexit__ = AsyncMock(return_value=False)

    async def post(url, json=None, **kw):
        sent.update(json or {})
        raise RuntimeError("stop after the payload")

    client.post = post
    lan_fence._state.update(mode="legacy", earners_outside=["earnapp"])
    with (
        patch.object(worker_api, "_detect_egress_ip", AsyncMock(return_value="81.61.1.9")),
        patch.object(worker_api, "_worker_key", "own"),
        patch.object(worker_api, "UI_URL", "http://ui:8080"),
        patch("app.worker_api.orchestrator.get_status", return_value=[]),
        patch("app.worker_api.orchestrator.docker_available", return_value=docker_ok),
        patch("app.worker_api.httpx.AsyncClient", return_value=client),
        patch.object(lan_fence, "run_helper") as helper,
        patch.object(lan_fence, "_egress", {"ip": None}),
        patch.object(worker_api, "_check_fence", AsyncMock()) as check,
    ):
        asyncio.run(worker_api._send_heartbeat())
        egress_after = lan_fence._egress["ip"]
    # A new public IP is fenced at once, where there is a Docker to fence it on.
    assert check.await_count == (1 if docker_ok else 0)
    info = sent["system_info"]
    assert ("isolation_default" in info["features"]) is offered
    assert info["isolation"]["mode"] == "legacy" and info["isolation"]["earners_outside"] == ["earnapp"]
    helper.assert_not_called()
    assert info["egress_ip"] == "81.61.1.9"
    assert egress_after == "81.61.1.9", "the next fence apply drops the home's public IP"


def test_the_same_public_ip_triggers_no_extra_check():
    with patch.object(lan_fence, "_egress", {"ip": None}):
        assert lan_fence.set_egress_ip("81.61.1.9") is True
        assert lan_fence.set_egress_ip("81.61.1.9") is False
        assert lan_fence.set_egress_ip(None) is False and lan_fence._egress["ip"] == "81.61.1.9", (
            "a failed lookup keeps dropping the last known address"
        )
        assert lan_fence.set_egress_ip("192.168.1.1") is False and lan_fence._egress["ip"] == "81.61.1.9"
        assert lan_fence.set_egress_ip("81.61.1.10") is True and lan_fence._egress["ip"] == "81.61.1.10"


def test_the_worker_image_ships_the_fence():
    dockerfile = (ROOT / "Dockerfile.worker").read_text()
    assert "COPY app/lan_fence.py ./app/" in dockerfile
    apk = next(ln for ln in dockerfile.splitlines() if ln.startswith("RUN apk add") and "su-exec" in ln)
    assert "nftables" in apk.split() and "iptables-legacy" in apk.split()


FENCE_HARNESS = r"""
import fs from 'node:fs';
const html = fs.readFileSync('app/templates/fleet.html', 'utf8');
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
const _isOwner = true;
const _fenceSwitch = {};
const _movedBehindFence = new Set();
const calls = [];
const loadFleet = () => {};
const failOn = process.argv[process.argv.length - 1];
// "left:<slug>": that service's deploy passes but an instance stays outside.
const leftOn = failOn.startsWith('left:') ? failOn.slice(5) : '';
let isolationCalls = 0;
const CP = {api: async (url, opts) => {
  calls.push([url, opts && opts.method, opts && opts.body]);
  if (url.endsWith('/isolation')) {
    isolationCalls++;
    if (isolationCalls === 1) return {mode: 'on', earners_outside: ['earnapp', 'honeygain', 'storj']};
    if (failOn === 'recount') throw new Error('worker gone');
    return {mode: 'on', earners_outside: [leftOn || failOn].filter(Boolean)};
  }
  if (failOn && !leftOn && failOn !== 'recount' && url.includes(failOn)) throw new Error('worker said no');
  return {status: 'deployed'};
}, askConfirm: async () => true};
const renderFence = eval('(' + extract('renderFence') + ')');
const enableFence = eval('(async ' + extract('enableFence') + ')');
const feat = ['isolation_default'];
const out = {
  legacy: renderFence({id: 3, name: 'box'}, {features: feat, isolation: {mode: 'legacy', fence: {state: 'n/a'}, earners_outside: ['earnapp']}}),
  failed: renderFence({id: 3, name: 'box'}, {features: feat, isolation: {mode: 'on', fence: {state: 'failed', error: 'no nf_tables'}, earners_outside: []}}),
  quiet: renderFence({id: 3, name: 'box'}, {features: feat, isolation: {mode: 'on', fence: {state: 'applied'}, earners_outside: []}}),
  old: renderFence({id: 3, name: 'box'}, {features: [], isolation: {mode: 'legacy', fence: {}, earners_outside: ['earnapp']}}),
  stopped: renderFence({id: 3, name: 'box'}, {features: feat, isolation: {mode: 'legacy', fence: {state: 'n/a'}, earners_outside: ['earnapp'], earners_outside_stopped: ['storj']}}),
  onlyStopped: renderFence({id: 3, name: 'box'}, {features: feat, isolation: {mode: 'on', fence: {state: 'applied'}, earners_outside: [], earners_outside_stopped: ['storj']}}),
  operator: renderFence({id: 3, name: 'box'}, {features: feat, isolation: {mode: 'operator', network: 'my-net', fence: {state: 'n/a'}, earners_outside: ['proxyrack'], earners_outside_stopped: ['storj']}}),
  operatorOnlyStopped: renderFence({id: 3, name: 'box'}, {features: feat, isolation: {mode: 'operator', network: 'my-net', fence: {state: 'n/a'}, earners_outside: [], earners_outside_stopped: ['storj']}}),
  operatorQuiet: renderFence({id: 3, name: 'box'}, {features: feat, isolation: {mode: 'operator', network: 'my-net', fence: {state: 'n/a'}, earners_outside: []}}),
};
await enableFence(3, 'box');
out.calls = calls;
out.after = _fenceSwitch[3];
console.log(JSON.stringify(out));
"""


class TestTheFleetPage:
    def _render(self, fail_on=""):
        node = shutil.which("node")
        if node is None:
            pytest.skip("node is not installed")
        out = subprocess.run(
            [node, *NODE_T, "--input-type=module", "-e", FENCE_HARNESS, fail_on],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert out.returncode == 0, out.stderr
        return json.loads(out.stdout)

    def test_a_legacy_worker_offers_the_switch(self):
        out = self._render()
        assert "can reach your LAN and this host: earnapp" in out["legacy"]
        assert "btn-fence-on" in out["legacy"]

    def test_a_worker_too_old_for_the_switch_gets_no_button(self):
        assert "btn-fence-on" not in self._render()["old"]

    def test_a_failed_fence_warns_the_host_is_reachable(self):
        """No promise that the internet is gone: another masquerade on the host can keep it."""
        out = self._render()["failed"]
        assert "no nf_tables" in out and "reach this host" in out and "CASHPILOT_ISOLATION=off" in out
        assert "fails safe" not in out

    def test_a_holding_fence_says_nothing(self):
        assert self._render()["quiet"] == ""

    def test_an_operator_worker_names_earners_off_its_network(self):
        """No switch there (the worker refuses it on the operator's network): a redeploy moves each one."""
        out = self._render()
        assert "not set up on my-net" in out["operator"] and "proxyrack" in out["operator"]
        assert "Redeploy each one" in out["operator"] and "storj" in out["operator"]
        assert "btn-fence-on" not in out["operator"]
        assert out["operatorQuiet"] == ""
        only = out["operatorOnlyStopped"]
        assert "not set up on my-net" in only and "storj" in only and "Redeploy each one" in only
        assert "Stopped, so left alone: storj" in only

    def test_the_switch_moves_each_earner_in_turn(self):
        out = self._render()
        assert out["calls"][0][:2] == ["/api/workers/3/isolation", "POST"]
        assert [c[0] for c in out["calls"][1:]] == [
            "/api/deploy/earnapp?worker_id=3",
            "/api/deploy/honeygain?worker_id=3",
            "/api/deploy/storj?worker_id=3",
            "/api/workers/3/isolation",
        ]
        assert all(c[2] == {"replace_existing": True} for c in out["calls"][1:4])
        assert "Moved earnapp, honeygain, storj" in out["after"]["done"]

    def test_an_instance_left_outside_is_not_called_moved(self):
        """A failed scale-down can leave a second instance running that the redeploy does not recreate."""
        out = self._render(fail_on="left:honeygain")
        assert "Moved earnapp, storj." in out["after"]["error"]
        assert "honeygain (an instance is still running outside the isolated network)" in out["after"]["error"]

    def test_a_recount_that_fails_confirms_nothing(self):
        out = self._render(fail_on="recount")
        assert "Moved" not in out["after"]["error"]
        assert "earnapp (redeployed, but the worker could not confirm it moved: worker gone)" in out["after"]["error"]

    def test_one_failure_does_not_stop_the_rest(self):
        """A retired or broken earner would otherwise keep every later one exposed, on every click."""
        out = self._render(fail_on="honeygain")
        assert [c[0] for c in out["calls"][1:4]] == [
            "/api/deploy/earnapp?worker_id=3",
            "/api/deploy/honeygain?worker_id=3",
            "/api/deploy/storj?worker_id=3",
        ]
        assert "Moved earnapp, storj." in out["after"]["error"]
        assert "Could not move: honeygain (worker said no)" in out["after"]["error"]

    def test_stopped_earners_are_named_and_not_moved(self):
        out = self._render()
        assert "Stopped, so left alone: storj" in out["stopped"]
        assert "Stopped, so left alone: storj" in out["onlyStopped"]
        assert "btn-fence-on" not in out["onlyStopped"]


# ---------------------------------------------------------------------------
# The isolation check's counter proof
# ---------------------------------------------------------------------------


def test_iptables_gives_a_wireguard_tunnel_its_server_port_only():
    allow = [("172.18.0.8", "95.1.1.1", "udp", 51820)]
    ipt = lan_fence.render_iptables("cp-isolated", "172.18.0.0/16", egress=["95.1.1.1"], allow=allow).splitlines()
    wg = [ln for ln in ipt if "-s 172.18.0.8/32" in ln]
    assert len(wg) == 1 and "-d 95.1.1.1/32 -p udp --dport 51820" in wg[0] and wg[0].endswith("-j RETURN")
    nft = lan_fence.render_nft("cp-isolated", "172.18.0.0/16", egress=["95.1.1.1"], allow=allow)
    assert "ip saddr 172.18.0.8 ip daddr 95.1.1.1 udp dport 51820 counter accept" in nft
    assert "meta l4proto udp" not in nft


def test_tunnel_allows_keeps_every_exit_for_tailscale_only():
    tunnels = [("172.18.0.5", "udp", None, None), ("172.18.0.8", "udp", "95.1.1.1", 51820)]
    got = lan_fence.tunnel_allows(tunnels, ["88.1.2.3", "95.1.1.1"])
    assert got == [
        ("172.18.0.5", "88.1.2.3", "udp", None),
        ("172.18.0.5", "95.1.1.1", "udp", None),
        ("172.18.0.8", "95.1.1.1", "udp", 51820),
    ]
    assert lan_fence.tunnel_allows([("172.18.0.8", "udp", "203.0.113.9", 51820)], ["95.1.1.1"]) == [], "not an exit"


def test_iptables_puts_the_tunnel_exception_before_the_exit_drop():
    allow = [("172.18.0.5", "185.66.46.71", "udp", None), ("172.18.0.6", "88.1.2.3", "tcp", 1080)]
    ipt = lan_fence.render_iptables(
        "cp-isolated", "172.18.0.0/16", egress=["185.66.46.71", "88.1.2.3"], allow=allow
    ).splitlines()
    udp = next(i for i, ln in enumerate(ipt) if "-s 172.18.0.5/32 -d 185.66.46.71/32 -p udp" in ln)
    tcp = next(i for i, ln in enumerate(ipt) if "-s 172.18.0.6/32 -d 88.1.2.3/32 -p tcp --dport 1080" in ln)
    first_drop = next(i for i, ln in enumerate(ipt) if "--comment egress-" in ln)
    assert ipt[udp].endswith("-j RETURN") and ipt[tcp].endswith("-j RETURN")
    assert max(udp, tcp) < first_drop
    names = lan_fence.rule_names("172.18.0.0/16", egress=["185.66.46.71", "88.1.2.3"], allow=allow)
    assert {"tunnel-172.18.0.5-185.66.46.71-udp", "tunnel-172.18.0.6-88.1.2.3-tcp1080"} <= names


class TestCounterProof:
    def _targets(self):
        return isolation_check.fence_targets("172.18.0.1")

    def test_every_range_and_the_host_get_a_sentinel(self):
        targets = self._targets()
        assert {t["label"] for t in targets} == {n for n, _c, _s in lan_fence.BLOCKED} | {lan_fence.HOST_RULE}
        assert next(t for t in targets if t["label"] == "host")["host"] == "172.18.0.1"

    def test_a_counter_that_rose_is_proof(self):
        targets = self._targets()
        before = {"present": True, "matches": True, "backend": "nft", "counters": {t["label"]: 5 for t in targets}}
        after = {"present": True, "matches": True, "backend": "nft", "counters": {t["label"]: 7 for t in targets}}
        fence, findings = isolation_check.judge_fence(targets, before, after)
        assert all(r["proven"] for r in fence["ranges"]) and findings == []
        assert fence["backend"] == "nft" and fence["matches_expected"]

    def test_a_flat_counter_is_a_finding(self):
        targets = self._targets()
        before = {"present": True, "counters": {t["label"]: 5 for t in targets}}
        after = {"present": True, "matches": True, "counters": {t["label"]: 7 for t in targets} | {"cgnat": 5}}
        fence, findings = isolation_check.judge_fence(targets, before, after)
        assert [r["rule"] for r in fence["ranges"] if not r["proven"]] == ["cgnat"]
        assert findings[0]["kind"] == "fence_not_hit" and findings[0]["exposure"]
        assert "100.64.0.0/10" in findings[0]["detail"]

    def test_a_sentinel_that_connected_is_never_proof(self):
        targets = self._targets()
        targets[0]["reachable"] = True
        before = {"present": True, "counters": {t["label"]: 0 for t in targets}}
        after = {"present": True, "matches": True, "counters": {t["label"]: 1 for t in targets}}
        fence, findings = isolation_check.judge_fence(targets, before, after)
        assert not fence["ranges"][0]["proven"] and findings[0]["kind"] == "fence_not_hit"

    def test_a_table_missing_a_rule_is_a_finding_even_when_every_sentinel_passes(self):
        """A connected public subnet's drop has no sentinel; only the name check sees it is gone."""
        targets = self._targets()
        before = {"present": True, "matches": False, "counters": {t["label"]: 5 for t in targets}}
        after = {"present": True, "matches": False, "counters": {t["label"]: 7 for t in targets}}
        fence, findings = isolation_check.judge_fence(targets, before, after)
        assert all(r["proven"] for r in fence["ranges"])
        assert [f["kind"] for f in findings] == ["fence_incomplete"] and findings[0]["exposure"]

    def test_a_missing_table_is_a_finding(self):
        targets = self._targets()
        _fence, findings = isolation_check.judge_fence(targets, {"present": False}, {"present": False})
        assert findings[0]["kind"] == "fence_missing" and findings[0]["exposure"]

    READ = {
        "present": True,
        "egress": "198.51.100.7",
        "bridge_ipv6": "fe80::a8c1:abff:fe01:203",
        "counters": {"egress-198.51.100.7": 0, "ipv6-host": 0},
    }

    def test_the_public_ip_and_the_ipv6_host_get_targets_when_the_table_has_them(self):
        targets = {t["label"]: t for t in isolation_check.fence_targets("172.18.0.1", self.READ)}
        assert targets["egress-198.51.100.7"]["host"] == "198.51.100.7"
        assert targets["egress-198.51.100.7"]["refused"], "a reset from the router means the connect got out"
        assert targets["ipv6-host"]["host"] == "fe80::a8c1:abff:fe01:203%eth0"
        bare = {t["label"] for t in isolation_check.fence_targets("172.18.0.1", {"present": True, "counters": {}})}
        assert "ipv6-host" not in bare and not any(n.startswith("egress-") for n in bare)

    def _judge(self, rise, reachable_label=None):
        targets = isolation_check.fence_targets("172.18.0.1", self.READ)
        for t in targets:
            t["reachable"] = t["label"] == reachable_label
        names = {t["label"] for t in targets}
        before = {"present": True, "counters": dict.fromkeys(names, 0)}
        after = {"present": True, "matches": True, "counters": {n: (1 if n in rise else 0) for n in names}}
        return isolation_check.judge_fence(targets, before, after)

    def test_a_flat_egress_counter_is_a_finding(self):
        everything = {n for n, _c, _s in lan_fence.BLOCKED} | {"host"}
        _fence, findings = self._judge(everything)
        assert findings and "this home's public IP" in findings[0]["detail"]

    def test_an_earner_without_ipv6_is_no_finding(self):
        """It sends nothing, so the ipv6-host counter stays flat; that is not a gap."""
        everything = {n for n, _c, _s in lan_fence.BLOCKED} | {"host", "egress-198.51.100.7"}
        fence, findings = self._judge(everything)
        assert findings == []
        assert not next(r for r in fence["ranges"] if r["rule"] == "ipv6-host")["proven"]

    def test_a_counter_that_rose_while_the_earner_sent_nothing_proves_nothing(self):
        """Another earner's IPv6 packet moves the ipv6-host counter too; it is not this connect being caught."""
        everything = {n for n, _c, _s in lan_fence.BLOCKED} | {"host", "egress-198.51.100.7", "ipv6-host"}
        targets = isolation_check.fence_targets("172.18.0.1", self.READ)
        for t in targets:
            t["reachable"] = False
            t["untested"] = t["label"] == "ipv6-host"
        names = {t["label"] for t in targets}
        before = {"present": True, "counters": dict.fromkeys(names, 0)}
        after = {"present": True, "matches": True, "counters": {n: (1 if n in everything else 0) for n in names}}
        fence, findings = isolation_check.judge_fence(targets, before, after)
        v6 = next(r for r in fence["ranges"] if r["rule"] == "ipv6-host")
        assert v6["untested"] and not v6["proven"]
        assert findings == []

    def test_a_required_target_the_earner_could_not_send_is_still_a_finding(self):
        """Untested is no pass: a sentinel the check needs stays unproven and says so."""
        targets = isolation_check.fence_targets("172.18.0.1", self.READ)
        for t in targets:
            t["reachable"] = False
            t["untested"] = t["label"] == "host"
        names = {t["label"] for t in targets}
        before = {"present": True, "counters": dict.fromkeys(names, 0)}
        after = {"present": True, "matches": True, "counters": dict.fromkeys(names, 1)}
        _fence, findings = isolation_check.judge_fence(targets, before, after)
        assert [f["kind"] for f in findings] == ["fence_not_sent"] and findings[0]["exposure"]
        assert "172.18.0.1:9" in findings[0]["detail"] and "could not send" in findings[0]["detail"]

    def test_an_earner_that_reaches_the_host_over_ipv6_is_exposed(self):
        everything = {n for n, _c, _s in lan_fence.BLOCKED} | {"host", "egress-198.51.100.7"}
        _fence, findings = self._judge(everything, reachable_label="ipv6-host")
        assert findings[0]["kind"] == "fence_not_hit" and "[fe80::a8c1:abff:fe01:203%eth0]:9" in findings[0]["detail"]

    def test_a_tunnel_exception_is_no_target_and_no_finding(self):
        """The check probes from an ordinary earner, never from a tunnel: the exception is not a hole it reports."""
        read = {
            "present": True,
            "matches": True,
            "egress": "81.61.1.9",
            "exits": ["185.66.46.71", "81.61.1.9"],
            "counters": {"egress-81.61.1.9": 0, "egress-185.66.46.71": 0, "tunnel-172.18.0.5-185.66.46.71-udp": 9},
        }
        targets = isolation_check.fence_targets("172.18.0.1", read)
        assert not [t for t in targets if t["label"].startswith("tunnel-")]
        names = {t["label"] for t in targets}
        before = dict(read, counters=dict.fromkeys(names, 0) | {"tunnel-172.18.0.5-185.66.46.71-udp": 9})
        after = dict(read, counters=dict.fromkeys(names, 1) | {"tunnel-172.18.0.5-185.66.46.71-udp": 9})
        _fence, findings = isolation_check.judge_fence(targets, before, after)
        assert [f for f in findings if f.get("exposure")] == []

    def test_every_listed_exit_needs_its_own_proof(self):
        """An exit whose drop is missing gets a sentinel all the same, so the check turns red for it."""
        read = {
            "present": True,
            "egress": "81.61.1.9",
            "exits": ["62.4.5.6", "81.61.1.9", "88.1.2.3"],
            "counters": {"egress-81.61.1.9": 0, "egress-62.4.5.6": 0},
        }
        targets = isolation_check.fence_targets("172.18.0.1", read)
        exits = {t["label"]: t for t in targets if t["label"].startswith("egress-")}
        assert set(exits) == {"egress-62.4.5.6", "egress-81.61.1.9", "egress-88.1.2.3"}
        assert exits["egress-81.61.1.9"]["range"] == "this home's public IP"
        assert all(t["refused"] and t["host"] == t["label"][len("egress-") :] for t in exits.values())
        present = {t["label"] for t in targets} - {"egress-88.1.2.3"}
        before = {"present": True, "counters": dict.fromkeys(present, 0)}
        after = {"present": True, "matches": False, "counters": dict.fromkeys(present, 1)}
        fence, findings = isolation_check.judge_fence(targets, before, after)
        assert [r["rule"] for r in fence["ranges"] if not r["proven"] and not r["optional"]] == ["egress-88.1.2.3"]
        not_hit = next(f for f in findings if f["kind"] == "fence_not_hit")
        assert "88.1.2.3:9" in not_hit["detail"] and "81.61.1.9" not in not_hit["detail"]


def _probe_reach():
    ns = {"__name__": "probe"}
    exec(isolation_check.PROBE_SCRIPT, ns)  # noqa: S102 - our own probe script, run as the probe would
    return ns["reach"]


def test_a_reset_counts_as_reaching_only_for_a_fence_sentinel():
    """With the drop gone, a closed port on the target answers with a reset: the packet got there."""
    import socket

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    reach = _probe_reach()
    assert reach({"host": "127.0.0.1", "port": port, "refused": True}) is True
    assert reach({"host": "127.0.0.1", "port": port}) is False


class TestTheCheckInOnMode:
    """_run end to end with fake probes: proven with nothing on the LAN answering."""

    def _run(self, rise=True, ipv6=False, sent=None):
        earner = _container("cashpilot-honeygain", nets=(lan_fence.NETWORK_NAME,))
        earner.id = "e1"
        earner.attrs["NetworkSettings"]["Networks"][lan_fence.NETWORK_NAME] = {"Gateway": "172.18.0.1"}
        client = _docker(_network(), earners=[earner])
        names = lan_fence.rule_names("172.18.0.0/16", ipv6=ipv6)
        v6 = {"bridge_ipv6": "fe80::a8c1:abff:fe01:203"} if ipv6 else {}
        reads = iter(
            [
                {"present": True, "matches": True, "backend": "nft", "counters": dict.fromkeys(names, 0)} | v6,
                {
                    "present": True,
                    "matches": True,
                    "backend": "nft",
                    "counters": dict.fromkeys(names, 1 if rise else 0),
                }
                | v6,
            ]
        )
        # The host's IPv6 address answers from the host, as on a host with IPv6.
        host6 = [{"group": "host", "host": "fd77::1", "port": 22, "label": "ula", "ok": True}] if ipv6 else []

        def probe(client, image, name, mode, **kw):
            if mode == "discover":
                # Nothing on the host's IPv4 answers (Docker Desktop, colima).
                return {"candidates": [{"group": "lan", "host": "192.168.65.1", "port": 80, "ok": False}, *host6]}
            # sent=None: the earner has no IPv6, so it cannot send to an IPv6 target at all.
            return {
                "results": [(sent if ":" in t["host"] else False) if t["port"] != 443 else True for t in kw["targets"]]
            }

        with (
            patch.object(lan_fence, "_SETTING", "auto"),
            patch.object(orchestrator, "_CONTAINER_NETWORK", ""),
            patch.object(isolation_check, "_self_image", return_value="img"),
            patch.object(isolation_check, "run_probe", side_effect=probe),
            patch.object(isolation_check, "read_node_firewall", return_value=None),
            patch.object(lan_fence, "read_fence", side_effect=lambda c: next(reads)),
            patch.object(isolation_check, "dashboard_targets", return_value=[]),
        ):
            return isolation_check._run(client)

    def test_proven_ranges_make_it_isolated_without_a_live_target(self):
        report = self._run()
        assert report["status"] == "isolated", report
        assert report["mode"] == "on" and all(r["proven"] for r in report["fence"]["ranges"])

    def test_unproven_ranges_make_it_exposed(self):
        report = self._run(rise=False)
        assert report["status"] == "exposed"
        assert any(f["kind"] == "fence_not_hit" for f in report["findings"])

    def test_an_earner_with_no_ipv6_leaves_its_ipv6_rows_untested(self):
        """Nothing was sent over IPv6: the rows say not tested, and the fence's row is not counted as caught."""
        report = self._run(ipv6=True, sent=None)
        assert report["status"] == "isolated", report
        rows = {t["address"]: t for g in report["groups"] for t in g["targets"]}
        assert rows["[fd77::1]:22"].get("untested") and not rows["[fd77::1]:22"]["reachable"]
        ranges = {r["rule"]: r for r in report["fence"]["ranges"]}
        assert ranges["ipv6-host"]["untested"] and not ranges["ipv6-host"]["proven"]
        assert ranges["host"]["proven"] and not ranges["host"]["untested"]

    def test_an_earner_with_ipv6_has_its_ipv6_connect_proven(self):
        report = self._run(ipv6=True, sent=False)
        assert report["status"] == "isolated", report
        rows = {t["address"]: t for g in report["groups"] for t in g["targets"]}
        assert not rows["[fd77::1]:22"].get("untested")
        assert all(r["proven"] and not r["untested"] for r in report["fence"]["ranges"])


class TestDashboardTarget:
    def test_the_ui_address_becomes_a_target(self):
        with patch("app.isolation_check.socket.getaddrinfo", return_value=[(2, 1, 6, "", ("192.168.1.20", 8080))]):
            got = isolation_check.dashboard_targets("http://cashpilot-ui:8080")
        assert got == [
            {"group": "lan", "host": "192.168.1.20", "port": 8080, "label": "CashPilot dashboard", "via": "dashboard"}
        ]

    def test_a_tailnet_ui_is_an_overlay_target(self):
        with patch("app.isolation_check.socket.getaddrinfo", return_value=[(2, 1, 6, "", ("100.70.1.2", 443))]):
            got = isolation_check.dashboard_targets("https://ui.example.ts.net")
        assert got[0]["group"] == "overlay" and got[0]["port"] == 443

    @pytest.mark.parametrize("url", ["", "http://127.0.0.1:8080", "not a url"])
    def test_nothing_useful_no_target(self, url):
        with patch("app.isolation_check.socket.getaddrinfo", return_value=[(2, 1, 6, "", ("127.0.0.1", 8080))]):
            assert isolation_check.dashboard_targets(url) == []

    def test_the_dashboard_keeps_its_own_slot_beside_the_hosts_ssh(self):
        kept = isolation_check._keep(
            [
                {"group": "host", "host": "192.168.1.20", "port": 22, "label": "ssh", "via": "host", "ok": True},
                {
                    "group": "lan",
                    "host": "192.168.1.20",
                    "port": 8080,
                    "label": "CashPilot dashboard",
                    "via": "dashboard",
                    "ok": True,
                },
            ]
        )
        assert {t["port"] for t in kept} == {22, 8080}


@pytest.mark.parametrize(("docker_ok", "looked_up"), [(True, True), (False, False)])
def test_the_first_table_already_drops_the_public_ip(docker_ok, looked_up):
    """NAT loopback has no window at startup: the address is known before the first apply."""
    seen = {}

    async def check(startup=False):
        seen["egress_at_check"] = lan_fence._egress["ip"]

    async def run():
        async with worker_api.lifespan(worker_api.app):
            pass

    with (
        patch.object(lan_fence, "_egress", {"ip": None}),
        patch("app.worker_api.orchestrator.docker_available", return_value=docker_ok),
        patch.object(worker_api, "_detect_egress_ip", AsyncMock(return_value="81.61.1.9")) as detect,
        patch.object(worker_api, "_check_fence", side_effect=check),
        patch.object(worker_api, "_fence_loop", AsyncMock()),
        patch.object(worker_api, "UI_URL", ""),
    ):
        asyncio.run(run())
    assert detect.await_count == (1 if looked_up else 0)
    assert seen["egress_at_check"] == ("81.61.1.9" if looked_up else None)
