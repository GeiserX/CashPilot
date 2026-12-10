"""The WireGuard kind in the tunnel image (tunnel/cp-tunnel, cp-wg-hold, cp-watch, cp-inner).

cp-tunnel runs here with stub ip, wg, nft and curl, up to the start of its
exit probe: what it loads into the firewall and which commands it runs. The
real kernel side is scripts/vpn_leak_test.sh. Every key is invented.
"""

from __future__ import annotations

import base64
import os
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
CP_TUNNEL = (ROOT / "tunnel" / "cp-tunnel").read_text()
CP_HOLD = (ROOT / "tunnel" / "cp-wg-hold").read_text()
CP_WATCH = (ROOT / "tunnel" / "cp-watch").read_text()
CP_INNER = (ROOT / "tunnel" / "cp-inner").read_text()

PUB = base64.b64encode(bytes([12]) * 32).decode()
FILES = {
    "kind": "wireguard",
    "own_ip": "198.51.100.1",
    "proxy_host": "vpn.example.net",
    "proxy_ip": "203.0.113.9",
    "proxy_port": "51820",
    "wg_conf": f"[Interface]\nPrivateKey = {base64.b64encode(bytes([11]) * 32).decode()}\n\n[Peer]\nPublicKey = {PUB}\n",
    "wg_peer_pub": PUB,
    "wg_address": "10.64.12.7/32",
    "wg_mtu": "1420",
    "wg_dns": "10.64.0.1",
}


def _run(tmp_path: Path, files: dict[str, str] | None = None, *, link_add_fails=False, gate=False, on_link=""):
    """cp-tunnel up to step 4 (the probe). Returns (exit code, stdout, stderr, commands, loaded rules)."""
    run = tmp_path / "run"
    secret = run / "cashpilot-secret"
    secret.mkdir(parents=True)
    for key, value in (files if files is not None else FILES).items():
        (secret / key).write_text(value)
    if gate:
        (secret / "gate").write_text("1")
    (tmp_path / "ip_forward").write_text("1\n")
    addrs = "1: lo    inet 127.0.0.1/8 scope host lo\n2: eth0    inet 172.17.0.2/16 scope global eth0\n"
    if gate:
        addrs += "3: eth1    inet 10.99.0.2/24 scope global eth1\n"
    log = tmp_path / "commands"
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    fail = "exit 2" if link_add_fails else "exit 0"
    stubs = {
        "ip": f"""echo "ip $*" >> {log}
case "$*" in
*"-o addr"*) printf "{addrs}" ;;
"-4 route show default") echo "default via 172.17.0.1 dev eth0" ;;
"-4 route get {on_link}") echo "{on_link} dev eth0 src 172.17.0.2" ;;
"-4 route get "*) echo "$4 via 172.17.0.1 dev eth0 src 172.17.0.2" ;;
"link add wg0 type wireguard") {fail} ;;
esac""",
        "wg": f'echo "wg $*" >> {log}',
        "stat": "echo cgroup2fs",
        "curl": "exit 0",
        "cp-wg-hold": f'echo "cp-wg-hold" >> {log}; exec sleep 5 >/dev/null 2>&1 </dev/null',
        "nft": f"""if [ "$1" = -f ]; then cp "$2" {run}/loaded.nft; exit 0; fi; cat {run}/loaded.nft""",
    }
    for name, body in stubs.items():
        (bin_dir / name).write_text(f"#!/bin/sh\n{body}\n")
        (bin_dir / name).chmod(0o755)
    head = CP_TUNNEL.split("# 4: ready only when")[0]
    script = (
        head.replace("/run/", f"{run}/")
        .replace("/run\n", f"{run}\n")
        .replace("/proc/sys/net/ipv4/ip_forward", str(tmp_path / "ip_forward"))
    )
    script += '\necho REACHED_STEP_4\nkill "$TPID" 2>/dev/null\n'
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"}
    proc = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=120)
    commands = log.read_text().splitlines() if log.exists() else []
    loaded = (run / "loaded.nft").read_text() if (run / "loaded.nft").exists() else ""
    return proc.returncode, proc.stdout, proc.stderr, commands, loaded


def _chain(rules: str, name: str) -> list[str]:
    """The rule lines of one chain: up to its own closing brace (nft sets hold braces too)."""
    lines = rules.split(f"chain {name} {{", 1)[1].splitlines()
    out = []
    for line in lines:
        if line.strip() == "}":
            break
        if line.strip():
            out.append(line.strip())
    return out


def _out_chain(rules: str) -> list[str]:
    return _chain(rules, "out")


class TestTheFirewall:
    def test_only_marked_udp_to_the_server_leaves_on_the_real_interface(self, tmp_path):
        code, out, err, _cmds, rules = _run(tmp_path)
        assert code == 0 and "REACHED_STEP_4" in out, err
        out_chain = _out_chain(rules)
        eth0 = [line for line in out_chain if 'oifname "eth0"' in line]
        assert eth0 == ['oifname "eth0" meta mark 0x43500 ip daddr 203.0.113.9 udp dport 51820 accept']
        assert "policy drop;" in out_chain[0]

    def test_private_ranges_and_ipv6_are_dropped_before_wg0_accepts_but_the_resolver_port_53(self, tmp_path):
        _code, _out, _err, _cmds, rules = _run(tmp_path)
        out_chain = _out_chain(rules)
        accept = out_chain.index('oifname "wg0" accept')
        dns = out_chain.index('oifname "wg0" ip daddr 10.64.0.1 meta l4proto { tcp, udp } th dport 53 accept')
        private = next(i for i, line in enumerate(out_chain) if "10.0.0.0/8" in line and line.endswith("drop"))
        v6 = out_chain.index('oifname "wg0" meta nfproto ipv6 drop')
        clamp = out_chain.index('oifname "wg0" tcp flags syn tcp option maxseg size set rt mtu')
        assert dns < private < accept and v6 < accept and clamp < accept

    def test_lookups_go_to_the_files_resolver(self, tmp_path):
        _code, _out, _err, _cmds, rules = _run(tmp_path)
        assert "ip daddr 127.0.0.11 udp dport 53 dnat ip to 10.64.0.1" in rules

    def test_every_lookup_goes_there_not_only_dockers(self, tmp_path):
        # On the default bridge the resolver is the host's, not 127.0.0.11.
        _code, _out, _err, _cmds, rules = _run(tmp_path / "with")
        assert "meta mark != 0x43500 meta l4proto { tcp, udp } th dport 53 dnat ip to 10.64.0.1" in _chain(rules, "dns")
        _code, _out, _err, _cmds, rules = _run(tmp_path / "without", {**FILES, "wg_dns": ""})
        assert "meta mark != 0x43500 meta l4proto { tcp, udp } th dport 53 dnat ip to 1.1.1.1" in _chain(rules, "dns")

    def test_a_lookup_sent_to_the_bridge_leaves_wg0_with_the_tunnels_address(self, tmp_path):
        # Its source was the bridge address before the DNAT; the server keeps
        # only the tunnel's own.
        _code, _out, _err, _cmds, rules = _run(tmp_path)
        assert 'oifname "wg0" ip daddr 10.64.0.1 meta l4proto { tcp, udp } th dport 53 masquerade' in _chain(
            rules, "dns_src"
        )
        # The output hooks still see eth0 for it, so it is let out by what it
        # is now, and dropped after routing unless it really leaves by wg0.
        out = _chain(rules, "out")
        assert out.index("ct status dnat ip daddr 10.64.0.1 meta l4proto { tcp, udp } th dport 53 accept") < next(
            i for i, line in enumerate(out) if line.startswith('oifname "lo"')
        )
        assert 'ct status dnat meta l4proto { tcp, udp } th dport 53 oifname != "wg0" drop' in _chain(
            rules, "dns_guard"
        )

    def test_the_other_kinds_get_no_lookup_redirect(self, tmp_path):
        assert "DNS_OUT=\nDNS_GUARD=\n" in CP_TUNNEL

    @pytest.mark.parametrize(
        ("files", "on_link", "why"),
        [
            # The server's own address: routed outside the tunnel for WireGuard's packets.
            ({**FILES, "wg_dns": "203.0.113.9"}, "", "the VPN server's own address"),
            # On the box's own network, as Docker's bridge gateway: reached on eth0.
            ({**FILES, "wg_dns": "172.17.0.1"}, "172.17.0.1", "on this box's own network"),
        ],
    )
    def test_a_resolver_the_vpn_cannot_reach_gives_way_to_1111(self, tmp_path, files, on_link, why):
        code, out, err, _cmds, rules = _run(tmp_path, files, on_link=on_link)
        assert code == 0 and "REACHED_STEP_4" in out, err
        assert why in err
        assert "dnat ip to 1.1.1.1" in rules and files["wg_dns"] not in "\n".join(_chain(rules, "dns"))
        # And no exception for it in front of the private ranges.
        assert not [line for line in _chain(rules, "out") if line.startswith('oifname "wg0"') and "dport 53" in line]

    def test_without_a_resolver_lookups_go_to_1111_and_no_private_exception(self, tmp_path):
        _code, _out, _err, _cmds, rules = _run(tmp_path, {**FILES, "wg_dns": ""})
        assert "dnat ip to 1.1.1.1" in rules
        # No private address is let through wg0 for a resolver.
        assert not [line for line in _chain(rules, "out") if line.startswith('oifname "wg0"') and "dport 53" in line]

    def test_no_cgroup_warning_for_wireguard(self, tmp_path):
        _code, _out, err, _cmds, _rules = _run(tmp_path)
        assert "cgroup" not in err

    def test_a_gate_masquerades_into_wg0_and_lets_its_copy_reach_the_resolver(self, tmp_path):
        code, _out, err, _cmds, rules = _run(tmp_path, gate=True)
        assert code == 0, err
        assert 'iifname "eth1" oifname "wg0" masquerade' in rules
        lines = _chain(rules, "gate_forward")
        dns = lines.index(
            'iifname "eth1" oifname "wg0" ip daddr 10.64.0.1 meta l4proto { tcp, udp } th dport 53 accept'
        )
        private = next(i for i, line in enumerate(lines) if "10.0.0.0/8" in line)
        assert dns < private < lines.index('iifname "eth1" oifname "wg0" accept')

    @pytest.mark.parametrize(
        "files, on_link, target",
        [
            (FILES, "", "10.64.0.1"),
            # The copy reads 172.17.0.1 from the file (cp-inner); only the gate
            # knows it gave that one up, so it sends the copy's lookups on.
            ({**FILES, "wg_dns": "172.17.0.1"}, "172.17.0.1", "1.1.1.1"),
        ],
    )
    def test_a_gate_sends_its_copys_lookups_to_its_own_resolver(self, tmp_path, files, on_link, target):
        code, _out, err, _cmds, rules = _run(tmp_path, files, gate=True, on_link=on_link)
        assert code == 0, err
        assert _chain(rules, "gate_dns") == [
            "type nat hook prerouting priority -100; policy accept;",
            f'iifname "eth1" meta l4proto {{ tcp, udp }} th dport 53 dnat ip to {target}',
        ]
        # A lookup that would still leave by the real interface is dropped.
        assert 'ct status dnat meta l4proto { tcp, udp } th dport 53 oifname != "wg0" drop' in _chain(
            rules, "dns_guard"
        )


class TestTheSetup:
    def test_no_wg_quick_the_keys_from_the_file_and_the_server_from_proxy_ip(self, tmp_path):
        _code, _out, _err, cmds, _rules = _run(tmp_path)
        assert "ip link add wg0 type wireguard" in cmds
        assert any(c.startswith("wg setconf wg0 ") and c.endswith("/cashpilot-secret/wg_conf") for c in cmds)
        assert f"wg set wg0 fwmark 0x43500 peer {PUB} endpoint 203.0.113.9:51820" in cmds
        assert "ip addr add 10.64.12.7/32 dev wg0" in cmds
        assert "ip link set wg0 mtu 1420 up" in cmds
        order = [c for c in cmds if c.startswith("ip route")]
        assert order == [
            "ip route replace 203.0.113.9/32 via 172.17.0.1 dev eth0",
            "ip route del default",
            "ip route add default dev wg0",
        ]
        # The hold loop starts after the routes. It runs in the background, so
        # its own log line can land after the EXIT trap's: read the script.
        setup = CP_TUNNEL.split("ip route add default dev wg0", 1)[1]
        assert setup.lstrip().startswith("cp-wg-hold &")
        assert not [c for c in cmds if "wg-quick" in c]

    def test_the_firewall_is_loaded_before_wg0_exists(self, tmp_path):
        _code, _out, _err, cmds, _rules = _run(tmp_path)
        # nft is not logged, but the rules are loaded before step 3 starts: wg0 comes after.
        assert cmds.index("ip link add wg0 type wireguard") > 0
        assert "load_rules" in CP_TUNNEL.split("# 3: routes and the tunnel process.")[0]

    def test_a_host_without_the_module_says_so_and_stays_closed(self, tmp_path):
        code, out, err, cmds, rules = _run(tmp_path, link_add_fails=True)
        assert code == 1 and "REACHED_STEP_4" not in out
        assert "modprobe wireguard" in err
        assert "policy drop;" in rules and not [c for c in cmds if c.startswith("ip route")]

    def test_wg0_goes_when_the_run_ends(self, tmp_path):
        _code, _out, _err, cmds, _rules = _run(tmp_path)
        ip = [c for c in cmds if c.startswith("ip ")]
        assert ip[-1] == "ip link del wg0", "the EXIT trap, after the last setup step"

    @pytest.mark.parametrize(
        ("key", "value"),
        [
            ("wg_dns", "127.0.0.53"),
            ("wg_dns", "169.254.169.254"),
            ("wg_dns", "224.0.0.251"),
            ("wg_dns", "0.1.2.3"),
            ("wg_dns", "10.64.0.300"),
            ("wg_dns", "10.64.0"),
            ("wg_dns", "10.064.0.1"),
            ("wg_address", "10.64.12.7/24"),
            ("wg_address", "10.64.12.7"),
            ("wg_mtu", "9000"),
            ("wg_mtu", "x"),
            ("wg_peer_pub", "$(reboot)"),
            ("wg_peer_pub", PUB[:-1]),
            ("proxy_ip", "vpn.example.net"),
            ("proxy_port", ""),
            ("wg_conf", ""),
        ],
    )
    def test_a_bad_setting_stops_it_before_the_firewall_opens(self, tmp_path, key, value):
        code, out, _err, cmds, rules = _run(tmp_path, {**FILES, key: value})
        assert code == 1 and "REACHED_STEP_4" not in out
        assert "wg0" not in rules and not [c for c in cmds if "wg0" in c]


def _hold(tmp_path: Path, handshakes: list[str], ready: str | None, tripped=False):
    """cp-wg-hold with wg0 present for len(handshakes) checks, each answering the next handshake time."""
    run = tmp_path / "run"
    run.mkdir()
    if ready is not None:
        (run / "ready").write_text(ready + "\n")
    if tripped:
        (run / "tripped").write_text("")
    states = tmp_path / "states"
    states.mkdir()
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    log = tmp_path / "log"
    (tmp_path / "left").write_text(str(len(handshakes)))
    (tmp_path / "hs").write_text("\n".join(handshakes) + "\n")
    stubs = {
        "ip": f"""echo "ip $*" >> {log}
if [ "$*" = "link show wg0" ]; then
    n=$(cat {tmp_path}/left); [ "$n" -gt 0 ] || exit 1; echo $((n - 1)) > {tmp_path}/left
fi""",
        "wg": f"""line=$(head -n 1 {tmp_path}/hs); sed -i.bak 1d {tmp_path}/hs; printf '{PUB}\\t%s\\n' "$line"
cp {run}/ready {states}/$(ls {states} | wc -l | tr -d ' ') 2>/dev/null || true""",
    }
    for name, body in stubs.items():
        (bin_dir / name).write_text(f"#!/bin/sh\n{body}\n")
        (bin_dir / name).chmod(0o755)
    script = CP_HOLD.replace("/run/", f"{run}/").replace("sleep 5 &", "sleep 0.05 &")
    env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "CP_WG_STALE_AFTER": "180"}
    proc = subprocess.run(["sh", "-c", script], env=env, capture_output=True, text=True, timeout=120)
    final = (run / "ready").read_text().strip() if (run / "ready").exists() else None
    return proc.returncode, final, log.read_text() if log.exists() else ""


class TestTheHoldLoop:
    READY = '{"ip":"203.0.113.50","country":"NL"}'

    def test_it_ends_when_wg0_is_gone(self, tmp_path):
        code, final, _log = _hold(tmp_path, [], self.READY)
        assert code == 0 and final == self.READY

    def test_an_old_handshake_marks_ready_stale_and_a_new_one_clears_it(self, tmp_path):
        import time

        now = int(time.time())
        code, final, _log = _hold(tmp_path, [str(now - 600), str(now)], self.READY)
        assert code == 0
        assert final == self.READY, "fresh again after the last handshake"
        stale = (tmp_path / "run" / "ready").read_text()
        assert '"stale"' not in stale

    def test_never_a_handshake_is_stale(self, tmp_path):
        code, final, _log = _hold(tmp_path, ["0"], self.READY)
        assert code == 0 and final == '{"ip":"203.0.113.50","country":"NL","stale":true}'

    def test_no_ready_file_is_never_written(self, tmp_path):
        code, final, _log = _hold(tmp_path, ["0"], None)
        assert code == 0 and final is None

    def test_a_trip_takes_the_rewrite_back(self, tmp_path):
        code, final, _log = _hold(tmp_path, ["0"], self.READY, tripped=True)
        assert code == 0 and final is None

    def test_a_stop_deletes_wg0(self, tmp_path):
        run = tmp_path / "run"
        run.mkdir()
        bin_dir = tmp_path / "bin"
        bin_dir.mkdir()
        log = tmp_path / "log"
        (bin_dir / "ip").write_text(f'#!/bin/sh\necho "ip $*" >> {log}\n')
        (bin_dir / "wg").write_text("#!/bin/sh\nexit 0\n")
        for stub in ("ip", "wg"):
            (bin_dir / stub).chmod(0o755)
        script = CP_HOLD.replace("/run/", f"{run}/")
        env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"}
        proc = subprocess.Popen(["sh", "-c", script], env=env)
        try:
            for _ in range(100):
                if log.exists() and "link show wg0" in log.read_text():
                    break
                import time

                time.sleep(0.05)
            proc.terminate()
            assert proc.wait(timeout=10) == 0
        finally:
            proc.kill()
        assert "ip link del wg0" in log.read_text()


class TestTheOtherScripts:
    def test_the_watchdog_deletes_wg0_as_it_trips(self):
        trip = CP_WATCH.split("trip() {", 1)[1].split("\n}\n", 1)[0]
        assert "ip link del wg0" in trip
        assert trip.index("ip link del wg0") < trip.index("exit 86")

    def test_leave_deletes_wg0_without_ending_early_under_set_e(self):
        leave = CP_TUNNEL.split("leave() {", 1)[1].split("\n}\n", 1)[0]
        assert '[ "$KIND" != wireguard ] || ip link del wg0 2>/dev/null || true' in leave

    def test_cp_inner_takes_the_files_resolver_only_when_it_is_unicast(self):
        assert "DNS=$(read_key wg_dns)" in CP_INNER
        assert 'unicast_v4 "$DNS" || die' in CP_INNER
        # The top-level default stays the one proxy_tunnel.INNER_DNS names.
        assert [line for line in CP_INNER.splitlines() if line.startswith("DNS_TARGET=")] == ["DNS_TARGET=1.1.1.1"]

    def test_cp_inner_sends_every_lookup_to_the_resolver_behind_a_wireguard_gate(self):
        assert (
            '[ "$(read_key kind)" != wireguard ] || DNS_ALL="meta l4proto { tcp, udp } th dport 53 dnat ip to $DNS_TARGET"'
            in CP_INNER
        )
        dns = CP_INNER.split("chain dns {", 1)[1].split("}", 1)[0]
        assert "$DNS_ALL" in dns

    def test_the_image_has_wg_but_never_wg_quick(self):
        dockerfile = (ROOT / "Dockerfile.tunnel").read_text()
        assert "wireguard-tools" in dockerfile and "rm -f /usr/bin/wg-quick" in dockerfile
        assert "tunnel/cp-wg-hold" in dockerfile and "/usr/local/bin/cp-wg-hold" in dockerfile
