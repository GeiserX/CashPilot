"""scripts/cashpilot-vm: the pins it carries and the fence it renders.

The script runs as root on the user's host, so these tests only source it
and call its pure parts with the host's facts stubbed. The real proof (a
guest that cannot reach the LAN, red then green) is in docs/secure-vm.md.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "cashpilot-vm"

pytestmark = pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")


def _pin(name: str) -> str:
    match = re.search(rf"^readonly {name}=(\S+)$", SCRIPT.read_text(), re.MULTILINE)
    assert match, name
    return match.group(1)


def _run(body: str, *args: str) -> str:
    """Source the script with stubbed host facts, then run ``body`` with ``args`` as $1, $2..."""
    prelude = """
set -euo pipefail
source "$1"; shift
# The real egress_ip, for the tests of its own rules.
eval "orig_$(declare -f egress_ip)"
NET_BASE=10.213.0; derive_net
UI_IP=192.168.1.50; UI_PORT=8080; HOST_PORT=18081
STATE=$(mktemp -d)/cashpilot-vm; mkdir -p "$STATE"
host_addrs() { printf '%s\\n' 192.168.1.10 100.101.102.103; }
host_connected_public() { echo 203.0.113.0/24; }
egress_ip() { echo 198.51.100.7; }
"""
    # mktemp in the script and the prelude writes under a folder that goes with the test.
    with tempfile.TemporaryDirectory() as tmp:
        out = subprocess.run(
            ["bash", "-c", prelude + body, "bash", str(SCRIPT), *args],
            capture_output=True,
            text=True,
            check=False,
            env={**os.environ, "TMPDIR": tmp},
        )
    assert out.returncode == 0, out.stderr
    return out.stdout


def test_compose_pin_matches_the_worker_compose_file():
    # The guest downloads docker-compose.worker.yml from the release tag and
    # refuses it unless it hashes to this pin. Change both together.
    actual = hashlib.sha256((ROOT / "docker-compose.worker.yml").read_bytes()).hexdigest()
    assert _pin("COMPOSE_SHA256") == actual, (
        "docker-compose.worker.yml changed: set COMPOSE_SHA256 in scripts/cashpilot-vm to " + actual
    )


@pytest.mark.skipif(sys.platform != "linux", reason="the release runs GNU sed")
def test_the_release_moves_the_compose_pin_with_the_image_pins(tmp_path):
    # The release bumps the image pins in docker-compose.worker.yml on main
    # after the tag. If the hash did not move with them, the test above would
    # fail on main after every minor release. Run the step's own lines on a copy.
    import yaml

    wf = yaml.safe_load((ROOT / ".github" / "workflows" / "release.yml").read_text())
    steps = [s for job in wf["jobs"].values() for s in job.get("steps", [])]
    run = next(s["run"] for s in steps if s.get("name") == "Bump the example compose pins to this series")
    lines = run.splitlines()
    start = next(i for i, ln in enumerate(lines) if ln.strip().startswith("HASH=$(sha256sum"))
    end = next(i for i in range(start, len(lines)) if lines[i].strip() == "fi")
    snippet = "\n".join(lines[start : end + 1])
    assert "scripts/cashpilot-vm" in next(ln for ln in lines if ln.strip().startswith("git add"))

    (tmp_path / "scripts").mkdir()
    shutil.copy(SCRIPT, tmp_path / "scripts" / "cashpilot-vm")
    compose = (ROOT / "docker-compose.worker.yml").read_text() + "# moved\n"
    (tmp_path / "docker-compose.worker.yml").write_text(compose)
    out = subprocess.run(["bash", "-euo", "pipefail", "-c", snippet], cwd=tmp_path, capture_output=True, text=True)
    assert out.returncode == 0, out.stdout + out.stderr
    pinned = re.search(r"^readonly COMPOSE_SHA256=(\w+)$", (tmp_path / "scripts" / "cashpilot-vm").read_text(), re.M)
    assert pinned and pinned.group(1) == hashlib.sha256(compose.encode()).hexdigest()


def test_image_and_gvisor_are_pinned_by_full_checksums():
    assert re.fullmatch(r"[0-9a-f]{128}", _pin("IMAGE_SHA512_AMD64"))
    assert re.fullmatch(r"[0-9a-f]{128}", _pin("GVISOR_SHA512_X86_64"))
    assert re.fullmatch(r"\d{8}-\d+", _pin("IMAGE_SERIAL"))
    assert "latest" not in _pin("GVISOR_RELEASE")


def _forward_rules(rules: str) -> list[str]:
    return [line for line in rules.splitlines() if line.startswith("-A FORWARD")]


def test_fence_drops_everything_private_and_the_hosts_own_addresses():
    rules = _run("render_ns_rules")
    fwd = _forward_rules(rules)
    drops = {re.search(r"-d (\S+)", r).group(1) for r in fwd if r.endswith("-j DROP")}
    for cidr in (
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "100.64.0.0/10",
        "169.254.0.0/16",
        "127.0.0.0/8",
        "224.0.0.0/4",
        "240.0.0.0/4",
        "0.0.0.0/8",
    ):
        assert cidr in drops, cidr
    # The host's own addresses, its public connected subnet and the home's IP.
    for cidr in ("192.168.1.10/32", "100.101.102.103/32", "203.0.113.0/24", "198.51.100.7/32"):
        assert cidr in drops, cidr
    # Default policies drop; only OUTPUT from the namespace itself is open.
    assert ":FORWARD DROP [0:0]" in rules
    assert ":INPUT DROP [0:0]" in rules


def test_fence_order_puts_the_two_holes_before_the_drops_and_the_internet_last():
    fwd = _forward_rules(_run("render_ns_rules"))
    names = [re.search(r"cpvm:(\S+)", r).group(1) for r in fwd]
    assert names[0] == "reply"
    assert names[1:3] == ["worker-in", "ui"]
    assert names[-1] == "internet"
    # The UI hole is one TCP port on one address, from the guest's tap out of
    # the namespace, and it accepts: the whole rule, not a substring of it.
    assert fwd[2] == (
        "-A FORWARD -i cpvm-tap -o cpvm-ns -d 192.168.1.50/32 -p tcp -m tcp --dport 8080 -m comment --comment cpvm:ui -j ACCEPT"
    )
    # Replies pass only in the reply direction, so a connection the guest
    # opened meets the drops on every packet.
    assert "--ctdir REPLY" in fwd[0]
    # The worker port is reachable only after the namespace's own DNAT.
    assert "--ctstate DNAT" in fwd[1]
    # Every rule has a name the guard can check.
    assert len(names) == len(set(names))


def test_every_rule_carries_a_cpvm_comment_the_guard_checks():
    rules = _run("render_ns_rules")
    for line in rules.splitlines():
        if line.startswith("-A "):
            assert "--comment cpvm:" in line, line


@pytest.mark.parametrize(
    ("ip", "public"),
    [
        ("8.8.8.8", True),
        ("198.51.100.7", True),
        ("192.168.1.1", False),
        ("10.1.2.3", False),
        ("100.100.100.100", False),
        ("169.254.169.254", False),
        ("172.31.0.1", False),
        ("224.0.0.1", False),
        ("256.1.1.1", False),
        ("not-an-ip", False),
    ],
)
def test_is_public_ipv4(ip, public):
    out = _run(f"is_public_ipv4 {ip} && echo yes || echo no").strip()
    assert out == ("yes" if public else "no")


@pytest.mark.parametrize(
    ("a", "b", "overlap"),
    [
        ("10.213.0.0/29", "10.0.0.0/8", True),
        ("10.213.0.0/29", "10.213.0.4/30", True),
        ("10.213.0.0/29", "10.213.1.0/24", False),
        ("10.213.0.0/29", "192.168.1.0/24", False),
    ],
)
def test_cidr_overlap(a, b, overlap):
    out = _run(f"cidr_overlap {a} {b} && echo yes || echo no").strip()
    assert out == ("yes" if overlap else "no")


def test_state_folder_must_end_in_cashpilot_vm():
    # remove deletes it with rm -rf, so a stray CPVM_HOME must never reach it.
    out = subprocess.run(
        ["bash", str(SCRIPT), "version"],
        env={"PATH": "/usr/bin:/bin", "CPVM_HOME": "/"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert out.returncode != 0
    assert "must be an absolute path ending in /cashpilot-vm" in out.stderr


def test_ui_url_parsing():
    out = _run(
        'parse_url http://ui.lan:8088; echo "$UI_SCHEME $UI_HOST $UI_PORT";'
        'parse_url https://cashpilot.example.com; echo "$UI_SCHEME $UI_HOST $UI_PORT"'
    )
    assert out.split("\n")[:2] == ["http ui.lan 8088", "https cashpilot.example.com 443"]


@pytest.mark.skipif(sys.platform != "linux", reason="checks against a Linux userland")
def test_no_function_shadows_a_command():
    # A function named like a command replaces it for the whole script. One
    # called cut() once took the guest's link down wherever the script meant
    # coreutils cut, and left the pinned guest host key empty.
    names = re.findall(r"^([a-z_][a-z0-9_]*)\(\) \{", SCRIPT.read_text(), re.MULTILINE)
    assert names
    shadowed = [
        n for n in names if shutil.which(n, path="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
    ]
    assert shadowed == []


@pytest.mark.skipif(shutil.which("ssh-keygen") is None, reason="needs ssh-keygen")
def test_the_guests_first_boot_script_is_valid_bash(tmp_path):
    # The provisioning script sits in an unquoted heredoc, so one missing
    # backslash runs a command on the host or breaks the guest's first boot.
    out = tmp_path / "seed"
    out.mkdir()
    body = """
OUT=$1
UI_HOST=192.168.1.50; UI_URL=http://192.168.1.50:8080; WORKER_NAME=nas-secure-vm; HOST_WORKER=nas
WORKER_URL=http://192.168.1.10:18081; REF=v1.2.3
ssh-keygen -q -t ed25519 -N "" -f "$STATE/ssh/id_ed25519" 2>/dev/null || { mkdir -p "$STATE/ssh"; ssh-keygen -q -t ed25519 -N "" -f "$STATE/ssh/id_ed25519"; }
ssh-keygen -q -t ed25519 -N "" -f "$STATE/ssh/guest_host_ed25519"
mkfs.vfat() { touch "${@: -2:1}"; }; chown() { :; }
mcopy() { shift 2; for f in "$@"; do [ "$f" = :: ] || cp "$f" "$OUT"/; done; }
write_seed 0123456789abcdef0123
"""
    _run(body, str(out))
    import yaml

    data = yaml.safe_load((out / "user-data").read_text().split("\n", 1)[1])
    files = {f["path"]: f["content"] for f in data["write_files"]}
    provision = files["/usr/local/sbin/cashpilot-vm-provision"]
    check = subprocess.run(["bash", "-n"], input=provision, capture_output=True, text=True, check=False)
    assert check.returncode == 0, check.stderr
    # Runtime values stay for the guest to expand, never the host.
    assert "$(date -Is)" in provision
    assert '"$@"' in provision
    # Nothing is pulled unpinned: the gVisor check reuses the worker's image.
    assert "hello-world" not in provision
    assert ":latest" not in provision
    # Every download retries on any error: curl --retry skips a connection reset.
    downloads = [ln.strip() for ln in provision.splitlines() if "curl " in ln and not ln.strip().startswith("#")]
    assert downloads and all(ln.startswith("retry curl ") for ln in downloads), downloads
    # Under pipefail, a reader that stops early fails the command that feeds it.
    assert not re.search(r"\|\s*(grep -m|head\b)", provision)


@pytest.mark.parametrize(
    ("use", "pool_dir", "want"),
    [
        # The share stays on its pool: write to the pool, past the FUSE layer.
        ("only", True, "cache/domains/cashpilot-vm"),
        ("prefer", True, "cache/domains/cashpilot-vm"),
        # The mover moves files of a "yes" share to the array: go through /mnt/user.
        ("yes", True, "user/domains/cashpilot-vm"),
        ("no", False, "user/domains/cashpilot-vm"),
        # The pool holds no domains folder yet: never make one beside the share.
        ("only", False, "user/domains/cashpilot-vm"),
    ],
)
def test_the_guest_disk_on_unraid_follows_the_domains_share(tmp_path, use, pool_dir, want):
    (tmp_path / "user/domains").mkdir(parents=True)
    if pool_dir:
        (tmp_path / "cache/domains").mkdir(parents=True)
    cfg = tmp_path / "domains.cfg"
    # Unraid writes its .cfg files with CRLF line ends.
    cfg.write_bytes(f'shareUseCache="{use}"\r\nshareCachePool="cache"\r\nshareCachePool2=""\r\n'.encode())
    assert _run('unraid_home "$1" "$2"', str(cfg), str(tmp_path)).strip() == f"{tmp_path}/{want}"


def test_no_domains_share_on_unraid_means_no_disk(tmp_path):
    assert _run('unraid_home "$1" "$2"', str(tmp_path / "missing.cfg"), str(tmp_path)).strip() == ""


def test_the_config_reads_back_exactly_what_install_wrote(tmp_path):
    # load_conf sources the config as bash, so every value must come back as
    # written, and none may run as a command.
    conf = tmp_path / "config"
    out = _run(
        """
CPVM_HOME="/srv/a b/cashpilot-vm" UI_URL='http://ui.lan:8080/$(touch "$2/pwned")' UI_IP=192.168.1.50 UI_PORT=8080 \\
  UI_LOCAL=0 HOST_WORKER="nas 1" WORKER_NAME="nas 1-secure-vm" HOST_PORT=18081 NET_BASE=10.213.0 \\
  VM_RAM_MB=2048 VM_CPUS=2 VM_DISK_GB=20 REF='v1.2.3;id' write_conf >"$1"
unset CPVM_HOME UI_URL HOST_WORKER REF
CONF=$1 load_conf
printf '%s|%s|%s|%s|%s\\n' "$CPVM_HOME" "$STATE" "$UI_URL" "$HOST_WORKER" "$REF"
""",
        str(conf),
        str(tmp_path),
    )
    assert out.strip() == (
        '/srv/a b/cashpilot-vm|/srv/a b/cashpilot-vm|http://ui.lan:8080/$(touch "$2/pwned")|nas 1|v1.2.3;id'
    )
    assert not (tmp_path / "pwned").exists()


def test_state_on_unraid_without_a_domains_share_is_empty():
    # The root file system is in RAM on Unraid: no share and no CPVM_HOME
    # means no disk, never /var/lib.
    out = _run(
        'is_unraid() { true; }; unset CPVM_HOME; set_state; echo "[$STATE]";'
        'is_unraid() { false; }; set_state; echo "[$STATE]";'
        'CPVM_HOME=/srv/x/cashpilot-vm; set_state; echo "[$STATE]"'
    )
    assert out.split() == ["[]", "[/var/lib/cashpilot-vm]", "[/srv/x/cashpilot-vm]"]


@pytest.mark.skipif(sys.platform != "linux", reason="GNU stat")
@pytest.mark.parametrize(
    ("cache_age", "want"),
    [
        (None, "refused"),  # no lookup ever worked: no drop for the home's IP
        (60, "198.51.100.9"),  # fresh
        (1800, "refused"),  # every lookup fails: the address may have changed
    ],
)
def test_the_fence_is_not_written_without_a_current_public_ip(cache_age, want):
    setup = (
        ""
        if cache_age is None
        else f'echo 198.51.100.9 >"$STATE/egress"; touch -d "@$(($(date +%s) - {cache_age}))" "$STATE/egress";'
    )
    out = _run(
        setup
        + "curl() { return 7; }; egress_ip() { orig_egress_ip; };"
        + 'if r=$(render_ns_rules); then grep -o "egress-[0-9.]*" <<<"$r" | cut -d- -f2; else echo refused; fi'
    )
    assert out.strip() == want


def _selftest(guest: str, controls: str, layers_rc: int = 0) -> tuple[int, str]:
    body = f"""
probe_targets() {{ printf '%s\\n' "lan-gateway 192.168.1.1 53" "lan-device 192.168.1.20 22"; }}
run_controls() {{ cat >/dev/null; printf '%b' '{controls}'; }}
run_probes_from_guest() {{
  if [ "$(cat)" = "192.168.1.50 8080" ]; then echo "192.168.1.50 8080 reached"; else printf '%b' '{guest}'; fi
}}
guest_ssh() {{ true; }}
guest_layers() {{ echo "ok    gVisor"; return {layers_rc}; }}
rc=0; selftest_once quiet || rc=1
printf '%s\\n%s' "$rc" "$SELFTEST_LINES"
"""
    rc, lines = _run(body).split("\n", 1)
    return int(rc), lines


def test_selftest_passes_only_on_explicit_blocks():
    live = "192.168.1.1 53 live\\n192.168.1.20 22 live\\n"
    rc, lines = _selftest("192.168.1.1 53 blocked\\n192.168.1.20 22 blocked\\n", live)
    assert rc == 0, lines
    # A target the guest got no result for fails, never passes by default.
    rc, lines = _selftest("192.168.1.1 53 blocked\\n", live)
    assert rc == 1 and "FAIL  lan-device 192.168.1.20:22 no result" in lines
    # The fence drops silently, so a refusal came from past it.
    rc, lines = _selftest("192.168.1.1 53 refused\\n192.168.1.20 22 blocked\\n", live)
    assert rc == 1 and "FAIL  lan-gateway 192.168.1.1:53 answered the guest (refused)" in lines


def test_a_block_without_a_live_control_proves_nothing():
    rc, lines = _selftest(
        "192.168.1.1 53 blocked\\n192.168.1.20 22 blocked\\n", "192.168.1.1 53 live\\n192.168.1.20 22 blocked\\n"
    )
    assert rc == 0
    assert "skip  lan-device 192.168.1.20:22 blocked, but proves nothing" in lines
    assert "ok    lan-device" not in lines


def test_the_saved_selftest_includes_the_layers():
    live = "192.168.1.1 53 live\\n192.168.1.20 22 live\\n"
    rc, lines = _selftest("192.168.1.1 53 blocked\\n192.168.1.20 22 blocked\\n", live, layers_rc=1)
    assert rc == 1 and "ok    gVisor" in lines


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_an_abandoned_red_test_hold_is_not_live():
    out = _run(
        "RUN_DIR=$(mktemp -d); now=$(date +%s);"
        'echo "$$ $now" >"$RUN_DIR/hold"; hold_is_live && echo live || echo gone;'
        'echo "$$ $((now - 3600))" >"$RUN_DIR/hold"; hold_is_live && echo live || echo gone;'
        'sleep 0 & dead=$!; wait; echo "$dead $now" >"$RUN_DIR/hold"; hold_is_live && echo live || echo gone;'
        'echo junk >"$RUN_DIR/hold"; hold_is_live && echo live || echo gone'
    )
    assert out.split() == ["live", "gone", "gone", "gone"]


def test_an_explicit_port_in_use_is_refused():
    out = _run(
        'ss() { echo "LISTEN 0 4096 0.0.0.0:18081 0.0.0.0:*"; };'
        "HOST_PORT=18081; if (pick_host_port) 2>/dev/null; then echo took; else echo refused; fi;"
        'ss() { :; }; HOST_PORT=18555; pick_host_port; echo "$HOST_PORT"'
    )
    assert out.split() == ["refused", "18555"]


@pytest.mark.parametrize(
    ("links", "up", "ok"),
    [
        ("cpvm-ns cpvm-tap lo", "lo cpvm-ns", True),
        # Unraid loads ipip, so every new namespace gets tunl0. Down, it carries nothing.
        ("cpvm-ns cpvm-tap lo tunl0", "lo cpvm-ns", True),
        ("cpvm-ns cpvm-tap lo tunl0", "lo cpvm-ns tunl0", False),
        ("cpvm-ns cpvm-tap eth9 lo", "lo cpvm-ns", False),
        ("cpvm-ns lo", "lo cpvm-ns", False),
    ],
)
def test_the_first_fence_write_checks_the_namespace_links(links, up, ok):
    out = _run(
        """
nsx() {
  case "$*" in
    "ip -o link show up") for l in $UP; do echo "1: $l: <UP>"; done ;;
    "ip -4 rule show") printf '0:\\tfrom all lookup local\\n32766:\\tfrom all lookup main\\n32767:\\tfrom all lookup default\\n' ;;
  esac
}
links=$1; UP=$2
live=$(printf '## links\\n'; printf '%s\\n' $links; printf '## sysctl\\nnet.ipv4.ip_forward=1\\n## iptables\\n')
ns_base_ok "$live" && echo yes || echo no
""",
        links,
        up,
    )
    assert out.strip() == ("yes" if ok else "no")


def test_the_uis_own_address_and_port_is_not_a_forbidden_target():
    # A UI on this host listens on one of its addresses: the guest may reach
    # exactly that address and port, which the self-test checks apart.
    out = _run(
        'UI_IP=192.168.1.10; UI_PORT=8080; ss() { echo "LISTEN 0 4096 0.0.0.0:8080 0.0.0.0:*"; };'
        "ip() { :; }; probe_targets | grep '^host '"
    )
    assert out.split("\n")[:1] == ["host 100.101.102.103 8080"]
    assert "192.168.1.10 8080" not in out


@pytest.mark.parametrize("installed", [True, False])
def test_remove_changes_nothing_while_the_guard_lock_is_held(installed):
    # A guard pass that still holds the lock can write the host rules back
    # while remove takes them away. So remove must stop before it asks the UI
    # to forget the worker, stops the units or the guest, or deletes anything.
    out = _run(
        """
INSTALLED=$1; CALLS=$(mktemp)
need_root() { :; }
load_conf() { [ "$INSTALLED" = yes ] && WORKER_NAME=w; }
flock() { return 1; }
guest_pid() { echo guest_pid >>"$CALLS"; }
tap_up() { :; }
guest_ssh() { echo guest_ssh >>"$CALLS"; }
svc_remove() { echo svc_remove >>"$CALLS"; }
guest_stop() { echo guest_stop >>"$CALLS"; }
host_rules_remove() { echo host_rules_remove >>"$CALLS"; }
RUN_DIR=$(mktemp -d)/run; CONF=$(mktemp)
if (cmd_remove --yes) 2>/dev/null; then echo RAN; else echo STOPPED; fi
[ -f "$CONF" ] && echo CONF-KEPT
cat "$CALLS"
""",
        "yes" if installed else "no",
    )
    assert out.split() == ["STOPPED", "CONF-KEPT"]


@pytest.mark.skipif(shutil.which("ssh-keygen") is None, reason="needs ssh-keygen")
@pytest.mark.parametrize("fail", ["mkfs.vfat", "mcopy", "none"])
def test_the_seed_folder_with_the_fleet_key_never_stays_behind(fail):
    # write_seed stages the fleet key in plain text before it copies it onto
    # the seed disk. The folder must go when a step fails, too.
    out = _run(
        """
FAIL=$1
UI_HOST=192.168.1.50; UI_URL=http://192.168.1.50:8080; WORKER_NAME=nas-secure-vm; HOST_WORKER=nas
WORKER_URL=http://192.168.1.10:18081; REF=v1.2.3
mkdir -p "$STATE/ssh"
ssh-keygen -q -t ed25519 -N "" -f "$STATE/ssh/id_ed25519"
ssh-keygen -q -t ed25519 -N "" -f "$STATE/ssh/guest_host_ed25519"
mkfs.vfat() { [ "$FAIL" != mkfs.vfat ] && touch "${@: -2:1}"; }
mcopy() { [ "$FAIL" != mcopy ]; }
chown() { :; }
SEED_DIR=$(command mktemp -d)/seed
mktemp() { mkdir "$SEED_DIR" && echo "$SEED_DIR"; }
# A background job keeps set -e on inside, as at the real call; an if would turn it off.
write_seed 0123456789abcdef0123 2>/dev/null &
if wait $!; then echo WROTE; else echo FAILED; fi
[ -e "$SEED_DIR" ] || echo NOTHING-LEFT
""",
        fail,
    )
    assert out.split() == ["WROTE" if fail == "none" else "FAILED", "NOTHING-LEFT"]


@pytest.mark.parametrize("broken", ["host_addrs", "host_connected_public"])
def test_the_fence_is_not_rendered_when_a_host_list_cannot_be_read(broken):
    # A drop missing from the fence would open that address to the guest.
    out = _run(
        """
eval "$1() { return 1; }"
if render_ns_rules >/dev/null; then echo RENDERED; else echo REFUSED; fi
host_addrs() { :; }; host_connected_public() { :; }
render_ns_rules >/dev/null && echo EMPTY-LISTS-OK
""",
        broken,
    )
    assert out.split() == ["REFUSED", "EMPTY-LISTS-OK"]


@pytest.mark.parametrize(("age", "ran"), [(60, False), (400, True)])
def test_a_selftest_request_waits_out_the_gap_instead_of_vanishing(age, ran):
    # The UI accepted the request, so it must run on the first pass after
    # the 5-minute gap, not be deleted unrun.
    out = _run(
        """
AGE=$1; CALLS=$(mktemp)
load_conf() { :; }; tap_up() { :; }; GUARD_LOCKED=1
RUN_DIR=$(mktemp -d); echo provisioned >"$STATE/provisioned"
echo $(( $(date +%s) - AGE )) >"$RUN_DIR/selftest.last"
guest_ssh() { echo "ssh $*" >>"$CALLS"; }
selftest_once() { echo selftest >>"$CALLS"; SELFTEST_LINES="ok x"; }
save_selftest() { :; }; log() { :; }
selftest_if_asked
grep -c 'rm -f /run/cashpilot-vm-ask/selftest' "$CALLS" || true
grep -c '^selftest$' "$CALLS" || true
""",
        str(age),
    )
    assert out.split() == (["1", "1"] if ran else ["0", "0"])


def test_the_red_tests_host_exception_is_only_for_the_vms_link():
    # Without -i, the ACCEPT would let every interface skip the host's INPUT rules.
    text = SCRIPT.read_text()
    rule = next(line for line in text.splitlines() if "CPVM-IN 1" in line and "cpvm:red-test" in line)
    assert '-i "$VETH_HOST"' in rule


@pytest.mark.parametrize(("answered", "ok"), [(True, True), (False, False)])
def test_verify_json_prove_red_prints_only_json_and_counts_the_red_run(answered, ok):
    out = _run(
        """
ANSWERED=$1; N=0
need_root() { :; }; load_conf() { :; }; guest_pid() { echo 1; }; tap_up() { :; }
nsx() { :; }; iptables() { :; }; flock() { :; }; guard_pass() { GUARD_LOCKED=1; }; save_selftest() { :; }
ns_fingerprint() { echo golden; }; echo golden >"$STATE/fence.golden"
RUN_DIR=$(mktemp -d)
selftest_once() {
  N=$((N + 1))
  if [ "$N" = 1 ] && [ "$ANSWERED" = yes ]; then
    SELFTEST_LINES="FAIL lan 192.168.1.1:80 answered the guest (reached)"
  elif [ "$N" = 1 ]; then
    SELFTEST_LINES="FAIL lan 192.168.1.1:80 missing result"
  else
    SELFTEST_LINES="ok lan 192.168.1.1:80 blocked"
  fi
  [ "$1" = loud ] && echo "probe line $N"
  return 0
}
cmd_verify --json --prove-red 2>/dev/null && echo RC=0 || echo RC=1
""",
        "yes" if answered else "no",
    )
    lines = out.strip().splitlines()
    assert len(lines) == 2, out
    assert json.loads(lines[0])["ok"] is ok
    assert lines[1] == ("RC=0" if ok else "RC=1")


@pytest.mark.parametrize(
    ("left", "ok"),
    [
        ("none", True),
        ("drift", False),
        ("host-rule", False),
        ("cut", False),
        ("guard-failed", False),
    ],
)
def test_the_red_run_reports_the_fence_back_only_when_it_reads_back(left, ok):
    # The tap stays up while the fence is open, so only the fence itself can
    # say it is back, and a guard pass that failed checked nothing.
    out = _run(
        """
LEFT=$1
need_root() { :; }; load_conf() { :; }; guest_pid() { echo 1; }; nsx() { :; }; flock() { :; }
save_selftest() { :; }
guard_pass() {
  case "$LEFT" in
    guard-failed) GUARD_LOCKED=1; return 1 ;;
    *) GUARD_LOCKED=1 ;;
  esac
}
RUN_DIR=$(mktemp -d); echo golden >"$STATE/fence.golden"
N=0; tap_up() { N=$((N + 1)); [ "$LEFT" != cut ] || [ "$N" = 1 ]; }
ns_fingerprint() { if [ "$LEFT" = drift ]; then echo open; else echo golden; fi; }
iptables() { if [ "$LEFT" = host-rule ] && [ "$*" = "-w -S CPVM-IN" ]; then echo "-A CPVM-IN -i cpvm-host -m comment --comment cpvm:red-test -j ACCEPT"; fi; }
selftest_once() { SELFTEST_LINES="FAIL lan 192.168.1.1:80 answered the guest (reached)"; }
(cmd_verify --prove-red) >/dev/null 2>&1 && echo RC=0 || echo RC=1
""",
        left,
    )
    assert out.strip() == ("RC=0" if ok else "RC=1")


@pytest.mark.parametrize(("fails", "rc"), [(False, 0), (True, 1)])
def test_a_host_rule_that_cannot_be_put_back_is_not_reported_ok(fails, rc):
    # The guard runs with errexit off, so host_rules_ensure must say itself
    # that an insert failed, and the pass must not end in state ok.
    out = _run(
        """
FAILS=$1; CALLS=$(mktemp)
sysctl() { echo 1; }; has() { return 1; }
iptables() {
  case " $* " in
    *" -I "*) [ "$FAILS" = no ] || return 1 ;;
    *" -D "*) return 1 ;;
  esac
  return 0
}
host_rules_ensure && echo ENSURE=0 || echo ENSURE=1
# The tail of a guard pass: the fence matches, then the host side.
CONF=$(mktemp); RUN_DIR=$(mktemp -d); load_conf() { :; }; ns_exists() { :; }; nsx() { :; }
desired=$(render_ns_rules); printf '%s\n' "$desired" >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
ns_fingerprint() { echo g; }; tap_up() { :; }; log() { :; }; ns_ready() { :; }
echo yes >"$STATE/provisioned"; push_state_to_guest() { echo pushed >>"$CALLS"; }
eval "real_$(declare -f write_guard_state)"; write_guard_state() { echo "state:$1" >>"$CALLS"; real_write_guard_state "$@"; }
rc=0; guard_pass || rc=$?
echo "PASS=$rc"; python3 -c 'import json,sys; print("STATE=" + json.load(open(sys.argv[1]))["state"])' "$RUN_DIR/fence.json"
cat "$CALLS"
""",
        "yes" if fails else "no",
    )
    # One state write, after the host rules: never an ok that a failure follows.
    state = "failed" if fails else "ok"
    assert out.split() == [f"ENSURE={rc}", f"PASS={rc}", f"STATE={state}", f"state:{state}", "pushed"]


@pytest.mark.parametrize(("first_pass", "rc"), [(0, 0), (1, 0)])
def test_net_up_lets_the_guest_start_cut_off_when_the_first_pass_fails(first_pass, rc):
    # The guest unit Requires= the net unit, so a failed public-IP lookup at
    # boot must not fail net-up, or the guest never starts. guest_run keeps an
    # unchecked tap down, and the guard connects it later.
    out = _run(
        """
FIRST=$1
need_root() { :; }; load_conf() { :; }; RUN_DIR=$(mktemp -d); net_up() { echo net_up; }
guard_pass() { return "$FIRST"; }
# Not in an && list: that would turn errexit off, as it is not when systemd runs it.
set +e; (set -e; main net-up) 2>/dev/null; echo "RC=$?"
""",
        str(first_pass),
    )
    assert out.split() == ["net_up", f"RC={rc}"]


def test_net_up_still_fails_when_the_namespace_cannot_be_made():
    out = _run(
        """
need_root() { :; }; load_conf() { :; }; RUN_DIR=$(mktemp -d); net_up() { return 1; }; guard_pass() { :; }
set +e; (set -e; main net-up) 2>/dev/null; echo "RC=$?"
"""
    )
    assert out.strip() == "RC=1"


def test_an_install_that_stops_before_the_first_boot_is_over_deletes_the_seed():
    # The seed disk holds the fleet key in plain text.
    out = _run(
        """
CALLS=$(mktemp); is_unraid() { return 1; }; systemctl() { echo "systemctl $*" >>"$CALLS"; }
guest_stop() { echo guest_stop >>"$CALLS"; }
echo key >"$STATE/seed.img"
install_failed >/dev/null
[ -e "$STATE/seed.img" ] && echo SEED=left || echo SEED=gone
cat "$CALLS"
"""
    )
    assert out.splitlines() == ["SEED=gone", "systemctl stop cashpilot-vm.service"]
    # The trap covers the whole stretch the seed exists, and goes once it is deleted.
    text = SCRIPT.read_text()
    body = text[text.index("\ncmd_install() {") :]
    assert body.index("trap install_failed EXIT") < body.index('write_seed "$api_key"')
    assert body.index('rm -f "$STATE/seed.img"\n  trap - EXIT') > body.index('write_seed "$api_key"')


def test_the_ui_is_not_a_forbidden_target_on_the_lan_either():
    # A UI on the LAN gateway or on a neighbour answers the guest on its port by
    # design. That tuple must not count as a leak, but its other ports do.
    out = _run(
        """
UI_IP=192.168.1.50; UI_PORT=443; ss() { :; }
ip() {
  case "$*" in
    "-4 route show default") echo "default via 192.168.1.50 dev eth0" ;;
    "-4 neigh show"*) echo "192.168.1.60 dev eth0 lladdr 00:11:22:33:44:55 REACHABLE" ;;
    *) return 1 ;;
  esac
}
probe_targets
"""
    )
    assert "192.168.1.50 443" not in out
    assert "lan-gateway 192.168.1.50 80" in out
    assert "lan-device 192.168.1.60 443" in out


@pytest.mark.parametrize("step", ["tap-gateway", "veth", "none"])
def test_net_up_fails_when_any_step_fails_and_the_guard_then_stops(step):
    # The guard calls net_up with errexit off, so the last command's status is
    # not enough: a missing tap gateway must not become the golden copy.
    out = _run(
        """
STEP=$1; CALLS=$(mktemp)
ns_exists() { :; }; sysctl() { :; }; warn() { :; }; host_rules_ensure() { :; }
ip() { [ "$STEP" = veth ] && [ "$*" = "addr replace 10.213.0.5/30 dev cpvm-host" ] && return 1; return 0; }
nsx() { [ "$STEP" = tap-gateway ] && [ "$*" = "ip addr replace 10.213.0.1/30 dev cpvm-tap" ] && return 1; return 0; }
net_up && echo NET=0 || echo NET=1
# The guard: a namespace that is not ready runs net_up, and stops on its failure.
CONF=$(mktemp); RUN_DIR=$(mktemp -d); load_conf() { :; }; ns_ready() { return 1; }; log() { :; }
link_cut() { echo link_cut >>"$CALLS"; }; link_connect() { echo link_connect >>"$CALLS"; }
render_ns_rules() { echo rules; }; apply_ns_rules() { echo apply >>"$CALLS"; }
rc=0; guard_pass >/dev/null 2>&1 || rc=$?
echo "PASS=$rc"; cat "$CALLS"
""",
        step,
    )
    if step == "none":
        assert out.split()[:2] == ["NET=0", "PASS=1"]  # the stubbed fence does not read back
        assert "apply" in out.split()
    else:
        assert out.split() == ["NET=1", "PASS=1", "link_cut"]


def test_a_tap_without_its_gateway_address_is_not_ready():
    out = _run(
        """
ns_exists() { :; }
nsx() { [ "$1 $2 $3" = "ip -4 -o" ] && printf '%s\n' "$ADDR"; }
ADDR="4: cpvm-tap    inet 10.213.0.1/30 scope global cpvm-tap\\       valid_lft forever"; ns_ready && echo yes || echo no
ADDR=""; ns_ready && echo yes || echo no
ADDR="4: cpvm-tap    inet 10.213.0.13/30 scope global cpvm-tap"; ns_ready && echo yes || echo no
"""
    )
    assert out.split() == ["yes", "no", "no"]


def test_net_up_does_not_fail_on_the_host_rules():
    # They carry the guest's traffic, not its fence; the guard puts them back.
    out = _run(
        """
ns_exists() { :; }; sysctl() { :; }; ip() { :; }; nsx() { :; }; host_rules_ensure() { return 1; }
net_up 2>/dev/null && echo NET=0 || echo NET=1
"""
    )
    assert out.strip() == "NET=0"


@pytest.mark.parametrize("json_out", [False, True])
def test_a_plain_verify_holds_the_guard_lock_through_its_probes(json_out):
    # Without it, a plain verify that runs during a red run reports the open
    # fence as a leak, and saves that for the UI.
    out = _run(
        """
JSON=$1; CALLS=$(mktemp)
need_root() { :; }; load_conf() { :; }; guest_pid() { echo 1; }; tap_up() { :; }; save_selftest() { :; }
RUN_DIR=$(mktemp -d)
flock() { echo "flock $*" >>"$CALLS"; }
selftest_once() { echo "probes locked=$GUARD_LOCKED" >>"$CALLS"; SELFTEST_LINES=ok; }
if [ "$JSON" = yes ]; then cmd_verify --json >/dev/null; else cmd_verify >/dev/null; fi
cat "$CALLS"
""",
        "yes" if json_out else "no",
    )
    assert out.splitlines() == ["flock -w 50 9", "probes locked=1"]


def test_a_selftest_with_no_live_control_is_not_green():
    rc, lines = _selftest("192.168.1.1 53 blocked\n192.168.1.20 22 blocked\n", "")
    assert rc == 1 and "FAIL  no forbidden target answered from outside the fence" in lines


@pytest.mark.parametrize("disk_deletes", [False, True])
def test_remove_keeps_the_disk_path_until_the_disk_is_gone(disk_deletes):
    # A remove that cannot delete the disk must leave a record of where it is,
    # or the next run looks in the default place and calls the host clean.
    out = _run(
        """
DELETES=$1
need_root() { :; }; flock() { :; }; guest_pid() { return 1; }; svc_remove() { :; }; guest_stop() { :; }
host_rules_remove() { :; }; ns_exists() { return 1; }; ip() { :; }; pkill() { :; }; has() { return 1; }
is_unraid() { return 1; }; id() { return 1; }; leftovers() { [ -e "$STATE" ] && echo "folder $STATE"; true; }
BIN=$(mktemp); RUN_DIR=$(mktemp -d)/run
CONF_DIR=$(mktemp -d)/cashpilot-vm; mkdir -p "$CONF_DIR"; CONF=$CONF_DIR/config
DISK=$(mktemp -d)/custom/cashpilot-vm; mkdir -p "$DISK"
printf 'CPVM_HOME=%q\nWORKER_NAME=w\n' "$DISK" >"$CONF"
set_state() { STATE=$CPVM_HOME; }
eval "real_$(declare -f cmd_remove)"
rm() { if [ "$DELETES" = no ] && [ "$*" = "-rf $DISK" ]; then return 1; fi; command rm "$@"; }
(real_cmd_remove --yes) >/dev/null 2>&1 && echo RC=0 || echo RC=1
[ -f "$CONF.removing" ] && grep -q "$DISK" "$CONF.removing" && echo MARKER || echo NO-MARKER
[ -e "$CONF_DIR" ] && echo CONF_DIR-KEPT || echo CONF_DIR-GONE
# The message says to run the command again, so it must still be there.
[ -e "$BIN" ] && echo BIN-KEPT || echo BIN-GONE
# The retry finds the disk through the marker.
unset -f rm; DELETES=yes
(real_cmd_remove --yes) >/dev/null 2>&1 && echo RETRY=0 || echo RETRY=1
[ -e "$DISK" ] && echo DISK-LEFT || echo DISK-GONE
""",
        "yes" if disk_deletes else "no",
    )
    if disk_deletes:
        assert out.split()[:4] == ["RC=0", "NO-MARKER", "CONF_DIR-GONE", "BIN-GONE"]
    else:
        assert out.split() == ["RC=1", "MARKER", "CONF_DIR-KEPT", "BIN-KEPT", "RETRY=0", "DISK-GONE"]


def test_the_red_run_never_lets_go_of_the_lock_while_the_fence_is_open():
    # A plain verify waiting for the lock got in between the red run letting
    # go and the guard pass taking it, and probed the open fence (our test
    # host, 14 false FAIL lines). The red run takes the lock once, and its
    # repair and green run run under it.
    out = _run(
        """
CALLS=$(mktemp)
need_root() { :; }; load_conf() { :; }; guest_pid() { echo 1; }; nsx() { :; }; tap_up() { :; }
save_selftest() { :; }; iptables() { :; }; RUN_DIR=$(mktemp -d); echo golden >"$STATE/fence.golden"
ns_fingerprint() { echo golden; }
flock() { echo "flock $*" >>"$CALLS"; }
guard_pass() { echo "guard_pass locked=$GUARD_LOCKED" >>"$CALLS"; }
selftest_once() { echo "probes locked=$GUARD_LOCKED" >>"$CALLS"; SELFTEST_LINES="FAIL lan 192.168.1.1:80 answered the guest (reached)"; }
(cmd_verify --prove-red) >/dev/null 2>&1; echo "RC=$?" >>"$CALLS"
cat "$CALLS"
"""
    )
    assert out.splitlines() == [
        "flock -w 50 9",
        "probes locked=1",
        "guard_pass locked=1",
        "probes locked=1",
        "RC=0",
    ]


def test_a_guard_pass_in_a_process_that_holds_the_lock_does_not_lock_again():
    out = _run(
        """
load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); flock() { echo flock; }
GUARD_LOCKED=1; touch "$RUN_DIR/hold"; hold_is_live() { :; }
guard_pass; echo done
"""
    )
    assert out.split() == ["done"]


@pytest.mark.parametrize("fails", ["golden", "rules", "none"])
def test_a_fence_that_cannot_be_saved_keeps_the_guest_cut_off(fails):
    # The periodic guard runs with errexit off: a failed move must stop the
    # pass, or the guest connects over rules its golden copy does not match.
    out = _run(
        """
FAILS=$1; CALLS=$(mktemp)
load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); GUARD_LOCKED=1
ns_ready() { :; }; log() { :; }; host_rules_ensure() { :; }
link_cut() { echo cut >>"$CALLS"; }; link_connect() { echo connect >>"$CALLS"; }
apply_ns_rules() { :; }; ns_filter_matches() { :; }; ns_base_ok() { :; }; ns_fingerprint() { echo new; }
guard_fail() { echo "fail:$1" >>"$CALLS"; }
mv() { case "$*" in *"fence.$FAILS.new"*) return 1 ;; esac; command mv "$@"; }
rc=0; guard_pass || rc=$?
echo "RC=$rc" >>"$CALLS"
[ -f "$STATE/fence.rules" ] && echo RULES-SAVED >>"$CALLS" || echo RULES-NOT-SAVED >>"$CALLS"
ls "$STATE" | grep -c '\\.new$' >>"$CALLS" || true
cat "$CALLS"
""",
        fails,
    )
    lines = out.splitlines()
    if fails == "none":
        assert lines == ["cut", "connect", "RC=0", "RULES-SAVED", "0"]
    else:
        # The rules stay unsaved, so the next pass rewrites them, still cut off.
        assert lines[0] == "cut"
        assert lines[1].startswith("fail:the fence could not be saved")
        assert lines[2:] == ["RC=1", "RULES-NOT-SAVED", "0"]


def test_a_state_path_with_a_comma_is_refused():
    # QEMU would read the comma in -drive file=... as the next option.
    out = subprocess.run(
        ["bash", "-c", 'source "$1"', "bash", str(SCRIPT)],
        capture_output=True,
        text=True,
        check=False,
        env={**os.environ, "CPVM_HOME": "/srv/vms,archive/cashpilot-vm"},
    )
    assert out.returncode == 1
    assert "must not contain a comma" in out.stderr


@pytest.mark.parametrize("removing", [True, False])
def test_install_waits_for_an_unfinished_remove(removing):
    # The marker holds the path of a disk a remove could not delete; a new
    # install would overwrite it on its own next remove.
    out = _run(
        """
REMOVING=$1
uname() { echo x86_64; }; is_unraid() { return 1; }; has() { :; }; load_conf() { return 1; }
CONF=$(mktemp -d)/config; [ "$REMOVING" = yes ] && echo "CPVM_HOME=/old/cashpilot-vm" >"$CONF.removing"
# Any character device stands in for /dev/kvm.
eval "$(declare -f preflight | sed 's|/dev/kvm|/dev/null|')"
(preflight) 2>&1 && echo RC=0 || echo RC=1
""",
        "yes" if removing else "no",
    )
    if removing:
        assert "a remove did not finish" in out
        assert out.split()[-1] == "RC=1"
    else:
        assert out.split() == ["RC=0"]


def test_the_guest_counts_as_provisioned_before_the_enrolment_wait():
    # An enrolment that only finishes after the wait times out must still get
    # the fence state and the UI's self-tests.
    text = SCRIPT.read_text()
    install = text[text.index("\ncmd_install() {") :]
    assert install.index('date -Is >"$STATE/provisioned"') < install.index('wait_for 300 "the worker to enrol"')
    assert install.index("trap - EXIT") < install.index('date -Is >"$STATE/provisioned"')


@pytest.mark.parametrize("save", ["big", "fails"])
def test_remove_never_calls_firewall_rules_gone_that_it_did_not_read(save):
    # An early match must not end the read (SIGPIPE under pipefail), and a
    # failed read is not a clean host.
    out = _run(
        """
SAVE=$1
ns_exists() { return 1; }; ip() { return 1; }; pgrep() { return 1; }; id() { return 1; }; is_unraid() { return 1; }
firewalld_saved_trusted() { :; }
STATE=/nonexistent/cashpilot-vm; CONF_DIR=/nonexistent/conf; BIN=/nonexistent/bin; RUN_DIR=/nonexistent/run
iptables-save() {
  [ "$SAVE" = fails ] && return 1
  echo "-A FORWARD -j CPVM-FWD"; awk 'BEGIN { for (i = 0; i < 200000; i++) print "-A INPUT -j ACCEPT" }'
}
leftovers
""",
        save,
    )
    want = "host firewall rules" if save == "big" else "host firewall rules (they could not be read)"
    assert out.splitlines() == [want]


@pytest.mark.parametrize("locked", [True, False])
def test_a_ui_selftest_runs_only_under_the_guard_lock(locked):
    # A guard pass that timed out on the lock (a red run holds it while the
    # fence is open) must not go on to probe for the UI.
    out = _run(
        """
LOCKED=$1; CALLS=$(mktemp)
load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); echo yes >"$STATE/provisioned"; tap_up() { :; }
flock() { [ "$LOCKED" = yes ]; }; warn() { :; }
# Only the lock matters here: the rest of the pass is not under test.
ns_ready() { return 1; }; net_up() { return 1; }; link_cut() { :; }; guard_fail() { :; }
guest_ssh() { echo "ssh $*" >>"$CALLS"; }
selftest_once() { echo probes >>"$CALLS"; SELFTEST_LINES="ok x"; }; save_selftest() { :; }; log() { :; }
guard_pass || true; selftest_if_asked
echo "locked=$GUARD_LOCKED"; grep -c probes "$CALLS" || true
""",
        "yes" if locked else "no",
    )
    assert out.split() == (["locked=1", "1"] if locked else ["locked=0", "0"])


# ---------------------------------------------------------------------------
# Server mode renders as it did before Desktop mode existed
# ---------------------------------------------------------------------------

GOLDEN = ROOT / "tests" / "fixtures" / "cashpilot_vm"

# The host's facts at the level of `ip` itself, so a change in how the script
# reads them shows. Only main-table routes: the drop of public routes in other
# tables is the one server-mode change, tested on its own below.
_IP_STUB = r"""
ip() {
  case "$*" in
    "-4 -o addr show") cat <<'X'
1: lo    inet 127.0.0.1/8 scope host lo\       valid_lft forever preferred_lft forever
2: eth0    inet 192.168.1.10/24 brd 192.168.1.255 scope global eth0\       valid_lft forever preferred_lft forever
3: eth1    inet 203.0.113.9/24 brd 203.0.113.255 scope global eth1\       valid_lft forever preferred_lft forever
4: tailscale0    inet 100.101.102.103/32 scope global tailscale0\       valid_lft forever preferred_lft forever
5: cpvm-host    inet 10.213.0.5/30 scope global cpvm-host\       valid_lft forever preferred_lft forever
X
      ;;
    "-4 route show table main scope link") cat <<'X'
10.213.0.4/30 dev cpvm-host proto kernel src 10.213.0.5
192.168.1.0/24 dev eth0 proto kernel src 192.168.1.10
203.0.113.0/24 dev eth1 proto kernel src 203.0.113.9
X
      ;;
    "-4 route show table all") cat <<X
default via 192.168.1.1 dev eth0 proto dhcp src 192.168.1.10 metric 100
10.213.0.4/30 dev cpvm-host proto kernel scope link src 10.213.0.5
192.168.1.0/24 dev eth0 proto kernel scope link src 192.168.1.10
203.0.113.0/24 dev eth1 proto kernel scope link src 203.0.113.9
100.100.100.100 dev tailscale0 table 52
${EXTRA_ROUTES:-}
local 10.213.0.5 dev cpvm-host table local proto kernel scope host src 10.213.0.5
local 192.168.1.10 dev eth0 table local proto kernel scope host src 192.168.1.10
broadcast 192.168.1.255 dev eth0 table local proto kernel scope link src 192.168.1.10
local 203.0.113.9 dev eth1 table local proto kernel scope host src 203.0.113.9
X
      ;;
    "-4 route get 1.1.1.1 from 10.213.0.6 iif cpvm-host")
      [ "${GUEST_PATH_OUT-}" = fail ] && { echo "RTNETLINK answers: Network is unreachable" >&2; return 2; }
      printf '%s\n' "${GUEST_PATH_OUT-1.1.1.1 from 10.213.0.6 via 192.168.1.1 dev eth0}" "    cache iif cpvm-host" ;;
    "-4 route show default table main") echo "default via 192.168.1.1 dev eth0 proto dhcp src 192.168.1.10 metric 100" ;;
    *) echo "unexpected: ip $*" >&2; return 1 ;;
  esac
}
"""

_RENDER_BODY = (
    r"""
set -euo pipefail
source "$1"; shift
NET_BASE=10.213.0; derive_net
STATE=$(mktemp -d)/cashpilot-vm; mkdir -p "$STATE"
egress_ip() { echo 198.51.100.7; }
UI_IP=192.168.1.50; UI_PORT=8080; HOST_PORT=18081
"""
    + _IP_STUB
    + r"""
echo "## namespace"
render_ns_rules
for UI_LOCAL in 0 1; do
  echo "## host UI_LOCAL=$UI_LOCAL"
  for entry in "${HOST_CHAINS[@]}"; do
    read -r table chain hook <<<"$entry"
    echo "# $table $chain $hook"
    host_chain_rules "$table-$chain"
  done
done
"""
)

# write_seed with fixed keys and clock, for a UI given by address and by name.
_SEED_BODY = r"""
set -euo pipefail
source "$1"; shift
NET_BASE=10.213.0; derive_net
STATE=$(mktemp -d)/cashpilot-vm; mkdir -p "$STATE/ssh"
printf 'ssh-ed25519 AAAAhostkey cashpilot-vm-host\n' >"$STATE/ssh/id_ed25519.pub"
printf -- '-----BEGIN OPENSSH PRIVATE KEY-----\nGUESTKEY\n-----END OPENSSH PRIVATE KEY-----\n' >"$STATE/ssh/guest_host_ed25519"
printf 'ssh-ed25519 AAAAguestkey cashpilot-vm-guest\n' >"$STATE/ssh/guest_host_ed25519.pub"
date() { echo 1700000000; }
mkfs.vfat() { touch "${@: -2:1}"; }; chown() { :; }; chmod() { :; }
mcopy() { shift 2; for f in "$@"; do [ "$f" = :: ] || { echo "### $(basename "$f")"; cat "$f"; }; done; }
UI_URL=http://192.168.1.50:8080; UI_IP=192.168.1.50; WORKER_NAME=nas-secure-vm; HOST_WORKER=nas
WORKER_URL=http://192.168.1.10:18081; REF=v1.2.3
UI_HOST=192.168.1.50; write_seed 0123456789abcdef0123
UI_HOST=ui.lan; write_seed 0123456789abcdef0123
"""


def _bash(body: str, script: Path, *args: str, env: dict | None = None) -> str:
    with tempfile.TemporaryDirectory() as tmp:
        out = subprocess.run(
            ["bash", "-c", body, "bash", str(script), *args],
            capture_output=True,
            text=True,
            check=False,
            env={**os.environ, "TMPDIR": tmp, **(env or {})},
        )
    assert out.returncode == 0, out.stderr
    return out.stdout


def test_server_mode_renders_the_fence_and_host_rules_as_before():
    # Captured from scripts/cashpilot-vm at 2ac5cf98, before Desktop mode, with
    # _RENDER_BODY. Desktop mode must not move a byte of the server's render.
    assert _bash(_RENDER_BODY, SCRIPT) == (GOLDEN / "server_render.golden").read_text()


def test_server_mode_seeds_the_guest_as_before():
    # Captured the same way with _SEED_BODY: the .env, the override, the
    # tmpfiles entry and the first-boot script of a server-mode guest.
    assert _bash(_SEED_BODY, SCRIPT) == (GOLDEN / "server_seed.golden").read_text()


# ---------------------------------------------------------------------------
# Desktop mode (install --desktop): CashPilot Desktop calls the guest's worker
# directly, and nothing in the guest calls out to this computer.
# ---------------------------------------------------------------------------

_DESKTOP_RENDER = (
    r"""
set -euo pipefail
source "$1"; shift
DESKTOP=$1; shift
NET_BASE=10.213.0; derive_net
STATE=$(mktemp -d)/cashpilot-vm; mkdir -p "$STATE"
egress_ip() { echo 198.51.100.7; }
UI_IP=192.168.1.50; UI_PORT=8080; HOST_PORT=18081
"""
    + _IP_STUB
)


def _render(body: str, desktop: bool, **env: str) -> str:
    return _bash(_DESKTOP_RENDER + body, SCRIPT, "1" if desktop else "0", env=env)


def test_desktop_fence_translates_only_host_connections_and_has_no_ui_hole():
    # Desktop mode has no UI, so it renders with no UI address or port at all.
    rules = _render("unset UI_IP UI_PORT HOST_PORT; render_ns_rules", True)
    assert "cpvm:ui" not in rules
    dnat = [ln for ln in rules.splitlines() if "cpvm:worker-dnat" in ln]
    assert dnat == [
        "-A PREROUTING -s 10.213.0.5/32 -i cpvm-ns -d 10.213.0.6/32 -p tcp -m tcp --dport 8081"
        " -m comment --comment cpvm:worker-dnat -j DNAT --to-destination 10.213.0.2:8081"
    ]
    # With no UI accept, the host's veth address meets the 10/8 drop like the LAN.
    fwd = _forward_rules(rules)
    names = [re.search(r"cpvm:(\S+)", r).group(1) for r in fwd]
    assert names[:3] == ["reply", "worker-in", "this-net"]
    assert names[-1] == "internet"
    # The control: server mode keeps both, on the same render.
    server = _render("render_ns_rules", False)
    assert "cpvm:ui" in server
    assert "-A PREROUTING -i cpvm-ns -d 10.213.0.6/32" in server


@pytest.mark.parametrize("desktop", [False, True])
def test_a_public_route_in_another_table_is_dropped_unless_it_is_the_guests_path(desktop):
    # A VPN's table or a second router can carry public space off the guest's
    # path, in either mode. A route through the path itself stays open.
    routes = "198.51.100.0/24 dev wg0 table 51820\n192.0.2.0/24 via 192.168.1.1 dev eth0 proto static"
    rules = _render("render_ns_rules", desktop, EXTRA_ROUTES=routes)
    assert "-A FORWARD -i cpvm-tap -d 198.51.100.0/24 -m comment --comment cpvm:connected-198.51.100.0/24 -j DROP" in rules
    assert "192.0.2.0/24" not in rules
    # With no path at all, every public route is dropped, the path's one included.
    rules = _render("render_ns_rules", desktop, EXTRA_ROUTES=routes, GUEST_PATH_OUT="fail")
    assert "cpvm:connected-192.0.2.0/24 -j DROP" in rules


def test_a_multipath_public_route_is_dropped():
    # Its next hops sit on the lines below it, so it never looks like the
    # path, not even when no path is known and both sides are empty.
    routes = "192.0.2.0/24 proto static\n\tnexthop via 192.168.1.1 dev eth0 weight 1\n\tnexthop via 192.168.1.2 dev eth0 weight 1"
    rules = _render("render_ns_rules", True, EXTRA_ROUTES=routes, GUEST_PATH_OUT="fail")
    assert "cpvm:connected-192.0.2.0/24 -j DROP" in rules
    assert "nexthop" not in rules


_HOST_CHAINS_BODY = r"""
for entry in "${HOST_CHAINS_DESKTOP[@]}"; do
  read -r table chain hook <<<"$entry"
  echo "# $table $chain $hook"
  host_chain_rules "$table-$chain"
done
"""


def test_desktop_host_chains_forward_the_guest_only_out_its_uplink():
    out = _render(_HOST_CHAINS_BODY, True)
    tag = "-m comment --comment cashpilot-vm"
    assert out.splitlines() == [
        "# nat CPVM-POST POSTROUTING",
        f"-A CPVM-POST -s 10.213.0.4/30 -o eth0 {tag} -j MASQUERADE",
        "# filter CPVM-FWD FORWARD",
        f"-A CPVM-FWD -i cpvm-host -m conntrack --ctstate DNAT {tag} -j DROP",
        f"-A CPVM-FWD -i cpvm-host -o eth0 {tag} -j ACCEPT",
        f"-A CPVM-FWD -o cpvm-host -m conntrack --ctstate RELATED,ESTABLISHED {tag} -j ACCEPT",
        f"-A CPVM-FWD -i cpvm-host {tag} -j DROP",
        f"-A CPVM-FWD -o cpvm-host {tag} -j DROP",
        "# filter CPVM-IN INPUT",
        f"-A CPVM-IN -i cpvm-host -m conntrack --ctstate RELATED,ESTABLISHED {tag} -j ACCEPT",
        f"-A CPVM-IN -i cpvm-host {tag} -j DROP",
    ]
    # A full-tunnel VPN is the path: the guest's traffic goes out the tunnel.
    out = _render(_HOST_CHAINS_BODY, True, GUEST_PATH_OUT="1.1.1.1 from 10.213.0.6 dev wg0 table 51820")
    assert "-A CPVM-FWD -i cpvm-host -o wg0 -m comment --comment cashpilot-vm -j ACCEPT" in out
    # No path: no chain is written, so the guest stays offline.
    out = _render('host_chain_rules filter-CPVM-FWD && echo WROTE || echo REFUSED', True, GUEST_PATH_OUT="fail")
    assert out.strip() == "REFUSED"


def test_desktop_mode_puts_in_no_port_forward_on_the_host():
    # No CPVM-PRE or CPVM-OUT: a LAN peer that dials this computer's address
    # never reaches the worker. The control: server mode puts in all five.
    body = r"""
CALLS=$(mktemp); sysctl() { echo 1; }; has() { return 1; }; guest_path() { echo "eth0 192.168.1.1"; }
iptables() { case " $* " in *" -D "*) return 1 ;; *" -N "*) echo "$*" >>"$CALLS" ;; esac; return 0; }
host_rules_ensure; grep -o 'CPVM-[A-Z]*' "$CALLS" | tr '\n' ' '
"""
    assert _render(body, True).split() == ["CPVM-POST", "CPVM-FWD", "CPVM-IN"]
    assert _render(body, False).split() == ["CPVM-POST", "CPVM-PRE", "CPVM-OUT", "CPVM-FWD", "CPVM-IN"]


@pytest.mark.parametrize(
    ("desktop", "forward", "policy", "closes"),
    [
        (True, "0", "ACCEPT", True),  # a laptop with no Docker: close the policy first
        (True, "0", "DROP", False),  # closed already
        (True, "1", "ACCEPT", False),  # forwarding on already: someone else's choice
        (False, "0", "ACCEPT", False),  # server mode does as it did
    ],
)
def test_desktop_mode_closes_an_open_forward_policy_before_turning_forwarding_on(desktop, forward, policy, closes):
    body = r"""
FWD=$2; POLICY=$3; CALLS=$(mktemp); has() { return 1; }; guest_path() { echo "eth0 192.168.1.1"; }
sysctl() { if [ "$*" = "-n net.ipv4.ip_forward" ]; then echo "$FWD"; else echo "sysctl $*" >>"$CALLS"; fi; }
iptables() {
  case " $* " in
    *" -D "*) return 1 ;;
    " -w -S FORWARD ") echo "-P FORWARD $POLICY" ;;
    *" -P "*) echo "iptables $*" >>"$CALLS" ;;
  esac
  return 0
}
host_rules_ensure; echo "SET=$FORWARD_POLICY_SET"; cat "$CALLS"
"""
    out = _bash(_DESKTOP_RENDER + body, SCRIPT, "1" if desktop else "0", "x", forward, policy).splitlines()
    want = ["SET=1", "iptables -w -P FORWARD DROP", "sysctl -qw net.ipv4.ip_forward=1"] if closes else ["SET=0"]
    if not closes and forward == "0":
        want = ["SET=0", "sysctl -qw net.ipv4.ip_forward=1"]
    assert out == want


def _desktop_seed(tmp_path: Path) -> dict:
    out = tmp_path / "seed"
    out.mkdir()
    body = """
OUT=$1
DESKTOP=1; WORKER_NAME=desktop-secure-vm; HOST_WORKER=desktop; REF=0123456789abcdef0123456789abcdef01234567
unset UI_IP UI_PORT
mkdir -p "$STATE/ssh"
printf 'ssh-ed25519 AAAAhostkey h\\n' >"$STATE/ssh/id_ed25519.pub"
printf 'KEY\\n' >"$STATE/ssh/guest_host_ed25519"; printf 'ssh-ed25519 AAAAguestkey g\\n' >"$STATE/ssh/guest_host_ed25519.pub"
mkfs.vfat() { touch "${@: -2:1}"; }; chown() { :; }
mcopy() { shift 2; for f in "$@"; do [ "$f" = :: ] || cp "$f" "$OUT"/; done; }
write_seed Abc_def-0123456789Abc_def-0123456789Abc_def
"""
    _run(body, str(out))
    import yaml

    text = (out / "user-data").read_text()
    data = yaml.safe_load(text.split("\n", 1)[1])
    return {"text": text, "files": {f["path"]: f["content"] for f in data["write_files"]}}


@pytest.mark.skipif(shutil.which("bash") is None, reason="needs bash")
def test_the_desktop_seed_runs_the_worker_without_a_ui_on_one_pinned_image(tmp_path):
    import yaml

    seed = _desktop_seed(tmp_path)
    files = seed["files"]
    env = dict(line.split("=", 1) for line in files["/opt/cashpilot/.env"].split())
    # The generated key, and nothing that points at a UI or the host.
    assert env == {
        "CASHPILOT_API_KEY": "Abc_def-0123456789Abc_def-0123456789Abc_def",
        "CASHPILOT_WORKER_NAME": "desktop-secure-vm",
        "CASHPILOT_WORKER_BIND_ADDR": "0.0.0.0",
        "CASHPILOT_COMPOSE_DIR": "/opt/cashpilot",
    }
    override = yaml.safe_load(files["/opt/cashpilot/docker-compose.override.yml"])["services"]
    image = _pin("WORKER_IMAGE").strip('"')
    for name in ("cashpilot-migrate", "cashpilot-worker"):
        assert override[name]["image"] == image
        assert override[name]["pull_policy"] == "missing"
    # Empty, not missing: the base file turns a missing or empty value into
    # http://server-a:8080, and the worker would send its key there.
    worker_env = override["cashpilot-worker"]["environment"]
    assert "CASHPILOT_UI_URL=" in worker_env
    assert not any(e.startswith("CASHPILOT_SECURE_VM_OF") for e in worker_env)
    assert "volumes" not in override["cashpilot-worker"]
    # The bind, the tmpfiles entry and the provisioner's lines for them go
    # together: the provisioner runs under set -e.
    assert "/etc/tmpfiles.d/cashpilot-vm.conf" not in files
    for gone in ("cashpilot-vm-ask", "/run/cashpilot-vm", "CASHPILOT_PROXY_BIND_MOUNTS", "systemd-tmpfiles"):
        assert gone not in seed["text"], gone
    provision = files["/usr/local/sbin/cashpilot-vm-provision"]
    check = subprocess.run(["bash", "-n"], input=provision, capture_output=True, text=True, check=False)
    assert check.returncode == 0, check.stderr
    assert "0123456789abcdef0123456789abcdef01234567/docker-compose.worker.yml" in provision


def test_the_desktop_worker_image_is_pinned_by_digest():
    assert re.fullmatch(r'"drumsergio/cashpilot-worker:\d+\.\d+\.\d+@sha256:[0-9a-f]{64}"', _pin("WORKER_IMAGE"))


def _desktop(body: str, *args: str, env: dict | None = None, detached: bool = False) -> subprocess.CompletedProcess:
    """Source the script in Desktop mode with every root path under a temp folder."""
    prelude = """
set -euo pipefail
source "$1"; shift
T=$(mktemp -d)
DESKTOP=1; OWNER_UID=$(id -u)
DESKTOP_DIR=$T/desktop; WRAPPER=$T/wrapper; BIN=$T/bin; RUN_DIR=$T/run; STATUS_DIR=$T/status
CONF_DIR=$T/conf; CONF=$T/conf/config; NETNS_ETC=$T/netns
STATE=$T/state/cashpilot-vm; mkdir -p "$STATE" "$RUN_DIR"
NET_BASE=10.213.0; derive_net
"""
    clean = {k: v for k, v in os.environ.items() if k not in ("CASHPILOT_API_KEY", "SUDO_UID")}
    with tempfile.TemporaryDirectory() as tmp:
        return subprocess.run(
            ["bash", "-c", prelude + body, "bash", str(SCRIPT), *args],
            capture_output=True,
            text=True,
            check=False,
            env={**clean, "TMPDIR": tmp, **(env or {})},
            stdin=subprocess.DEVNULL,
            start_new_session=detached,
        )


def _ok(proc: subprocess.CompletedProcess) -> str:
    assert proc.returncode == 0, proc.stdout + proc.stderr
    return proc.stdout


@pytest.mark.parametrize(
    ("routes", "want"),
    [
        ("", "10.213.0"),
        # Covers the whole /29 with a shorter prefix: an office VPN's 10/8.
        ("10.0.0.0/8 dev tun0 proto static", "10.213.0"),
        ("10.213.0.0/24 dev eth5 proto kernel scope link", "10.213.0"),
        # Overlaps with a longer prefix: the next base.
        ("10.213.0.4/30 dev vnet0 proto kernel scope link", "10.214.0"),
        ("local 10.213.0.1 dev vnet0 table local proto kernel scope host", "10.214.0"),
        ("10.213.0.0/29 dev vnet0\n10.214.0.6 dev vnet1", "10.215.0"),
    ],
)
def test_desktop_mode_takes_the_first_free_guest_network(routes, want):
    body = 'ip() { [ "$*" = "-4 route show table all" ] && printf "%b\\n" "$ROUTES"; true; }; desktop_pick_net 0; echo "$NET_BASE $VN_IP"'
    assert _ok(_desktop(body, env={"ROUTES": routes})).split() == [want, f"{want}.6"]


def test_desktop_mode_refuses_when_every_guest_network_is_taken_and_names_the_routes():
    routes = "10.213.0.4/30 dev vnet0\n10.214.0.0/29 dev vnet1\n10.215.0.3 dev vnet2"
    body = 'ip() { [ "$*" = "-4 route show table all" ] && printf "%b\\n" "$ROUTES"; true; }; desktop_pick_net 0'
    proc = _desktop(body, env={"ROUTES": routes})
    assert proc.returncode == 1
    for route in ("10.213.0.4/30", "10.214.0.0/29", "10.215.0.3/32"):
        assert route in proc.stderr


@pytest.mark.parametrize(("rc", "ok"), [(124, True), (1, False)])
def test_desktop_mode_checks_that_qemu_can_use_kvm(rc, ok):
    body = """
CALLS=$(mktemp); RC=$1
qemu_bin() { echo /usr/bin/qemu-system-x86_64; }
timeout() { echo "$*" >"$CALLS"; [ "$RC" = 124 ] || echo "Could not access KVM kernel module: Permission denied" >&2; return "$RC"; }
kvm_usable; cat "$CALLS"
"""
    proc = _desktop(body, str(rc))
    if ok:
        assert _ok(proc).strip() == (
            "5 /usr/bin/qemu-system-x86_64 -machine none,accel=kvm -nodefaults -display none -S -monitor none -serial none"
        )
    else:
        assert proc.returncode == 1
        assert "Could not access KVM kernel module: Permission denied" in proc.stderr


def test_the_wrapper_takes_one_word_and_fixed_arguments():
    body = r"""
printf '#!/bin/sh\necho "ARGS $*"\n' >"$BIN"; chmod 755 "$BIN"
render_wrapper >"$T/w"; mkdir -p "$DESKTOP_DIR"
run() { local rc=0; sh "$T/w" "$@" || rc=$?; echo "rc=$rc"; }
run start; run stop; run remove
run verify --prove-red; run remove extra; run; run install; run verify; run "start stop"
rmdir "$DESKTOP_DIR"; run start
"""
    assert _ok(_desktop(body)).splitlines() == [
        "ARGS start",
        "rc=0",
        "ARGS stop",
        "rc=0",
        "ARGS remove --yes --json",
        "rc=0",
        "rc=2",
        "rc=2",
        "rc=2",
        "rc=2",
        "rc=2",
        "rc=2",
        "rc=3",
    ]


def test_install_json_is_valid_json_that_the_script_reads_back(tmp_path):
    body = """
mkdir -p "$DESKTOP_DIR"
INSTALL_ID=0123456789abcdef0123456789abcdef OWNER_UID=1000 INSTALL_PHASE=installing INSTALL_STEP=packages
INSTALL_PID=4242 BOOT_ID=b-1 SCRIPT_SHA=abc VM_RAM_MB=2048 VM_CPUS=2 VM_DISK_GB=20 NET_BASE=10.214.0
L_PKG_MANAGER=apt L_PKGS="qemu-utils mtools" L_KMOD="" L_IP_FORWARD_WAS=0 L_FORWARD_POLICY_SET=true
L_FIREWALLD_BEFORE=false L_USER_CREATED=true
write_install_json
cp "$DESKTOP_DIR/install.json" "$1"; stat -c %a "$DESKTOP_DIR/install.json" 2>/dev/null || stat -f %Lp "$DESKTOP_DIR/install.json"
INSTALL_ID="" NET_BASE="" L_PKGS="" L_USER_CREATED=""
ij_load "$DESKTOP_DIR/install.json"
echo "$INSTALL_ID|$NET_BASE|$L_PKGS|$L_USER_CREATED|$L_IP_FORWARD_WAS|$INSTALL_PHASE"
"""
    out = _ok(_desktop(body, str(tmp_path / "install.json"))).splitlines()
    assert out[0] == "644"
    assert out[1] == "0123456789abcdef0123456789abcdef|10.214.0|qemu-utils mtools|true|0|installing"
    data = json.loads((tmp_path / "install.json").read_text())
    assert data["worker_url"] == "http://10.214.0.6:8081"
    assert data["owner_uid"] == 1000 and data["phase"] == "installing" and data["step"] == "packages"
    assert data["ledger"] == {
        "pkg_manager": "apt",
        "pkgs": ["qemu-utils", "mtools"],
        "kernel_modules_extra": "",
        "ip_forward_was": 0,
        "forward_policy_set": True,
        "firewalld_trusted_before": False,
        "user_created": True,
    }


def test_the_status_file_is_readable_by_all_under_umask_077():
    # umask 077 makes $RUN_DIR untraversable for Desktop. A status folder left
    # 0700 must be opened up too.
    body = r"""
mkdir -p "$DESKTOP_DIR"; (umask 077; mkdir "$STATUS_DIR")
tap_state() { echo up; }; guest_pid() { echo 1; }; guest_path() { echo "eth0 192.168.1.1"; }
host_addrs() { printf '%s\n' 192.168.1.10 100.101.102.103; }
ip() { echo "default via 192.168.1.1 dev eth0 proto dhcp"; }
write_guard_state ok "drift repaired"; echo ok >"$RUN_DIR/host_rules"; echo 7 >"$RUN_DIR/gen"
echo '{"checked_at": 1, "gen": 7, "ok": true, "leak": false, "lines": []}' >"$RUN_DIR/proof.json"
touch "$STATE/stopped"
write_status
mode() { stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1"; }
echo "$(mode "$STATUS_DIR") $(mode "$STATUS_DIR/status.json")"
cat "$STATUS_DIR/status.json"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out[0].split() == ["755", "644"], out[0]
    status = json.loads("\n".join(out[1:]))
    assert status["schema"] == 1 and status["gen"] == 7
    assert status["guard"] == {"state": "ok", "reason": "drift repaired"}
    assert status["tap"] == "up" and status["guest"] == "running" and status["stopped"] is True
    assert status["host_rules"] == "ok"
    assert status["path"] == {
        "uplink": "eth0",
        "gateway": "192.168.1.1",
        "main_default": {"dev": "eth0", "gateway": "192.168.1.1"},
        "addrs": ["192.168.1.10", "100.101.102.103"],
    }
    assert status["proof"]["gen"] == 7 and status["cuts"] == [] and status["last_cut"] is None
    assert isinstance(status["checked_at"], int)


@pytest.mark.parametrize("desktop", [True, False])
def test_every_guard_pass_writes_the_status_in_desktop_mode_only(desktop):
    body = r"""
DESKTOP=$1; load_conf() { :; }; GUARD_LOCKED=1; CONF=$(mktemp); log() { :; }; warn() { :; }
tap_state() { echo down; }; guest_pid() { return 1; }; guest_path() { echo "eth0 192.168.1.1"; }; host_addrs() { :; }; ip() { :; }
# A pass that fails early, then one that ends on a match.
ns_ready() { return 1; }; net_up() { return 1; }; link_cut() { :; }
guard_pass || true
python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["guard"]["state"])' "$STATUS_DIR/status.json" 2>/dev/null || echo none
rm -rf "$STATUS_DIR"
ns_ready() { :; }; render_ns_rules() { echo rules; }; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
ns_fingerprint() { echo g; }; tap_up() { :; }; host_rules_ensure() { :; }; push_state_to_guest() { echo PUSHED; }
echo yes >"$STATE/provisioned"
guard_pass
python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["guard"]["state"])' "$STATUS_DIR/status.json" 2>/dev/null || echo none
"""
    out = _ok(_desktop(body, "1" if desktop else "0")).split()
    # Desktop mode writes nothing into the guest; server mode still does.
    assert out == (["failed", "ok"] if desktop else ["none", "PUSHED", "none"])


@pytest.mark.parametrize("stopped", [True, False])
def test_the_guard_keeps_a_stopped_guest_down(stopped):
    body = r"""
STOPPED=$1; CALLS=$(mktemp)
load_conf() { :; }; GUARD_LOCKED=1; CONF=$(mktemp); log() { :; }; write_status() { :; }
[ "$STOPPED" = yes ] && touch "$STATE/stopped"
ns_ready() { :; }; render_ns_rules() { echo rules; }; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
ns_fingerprint() { echo g; }; host_rules_ensure() { :; }
tap_up() { return 1; }
link_cut() { echo cut >>"$CALLS"; }; link_connect() { echo connect >>"$CALLS"; }
guard_pass; cat "$CALLS"
"""
    out = _ok(_desktop(body, "yes" if stopped else "no")).split()
    assert out == (["cut"] if stopped else ["connect"])


def test_stop_lasts_and_start_takes_it_back():
    body = r"""
CALLS=$(mktemp)
systemctl() { echo "systemctl $*" >>"$CALLS"; }
link_cut() { echo link_cut >>"$CALLS"; }
guard_pass() { echo "guard_pass stopped=$([ -e "$STATE/stopped" ] && echo yes || echo no)" >>"$CALLS"; }
write_status() { echo "write_status stopped=$([ -e "$STATE/stopped" ] && echo yes || echo no)" >>"$CALLS"; }
need_root() { :; }; load_conf() { :; }
(main stop); echo "marker=$([ -e "$STATE/stopped" ] && echo yes || echo no)" >>"$CALLS"
(main start); echo "marker=$([ -e "$STATE/stopped" ] && echo yes || echo no)" >>"$CALLS"
cat "$CALLS"
"""
    assert _ok(_desktop(body)).splitlines() == [
        "systemctl disable -q --now cashpilot-vm.service",
        "link_cut",
        "write_status stopped=yes",
        "marker=yes",
        "systemctl enable -q --now cashpilot-vm.service",
        "guard_pass stopped=no",
        "write_status stopped=no",
        "marker=no",
    ]


@pytest.mark.parametrize("step", ["route", "dns", "https", "none"])
def test_the_guests_path_is_checked_before_its_first_boot(step):
    body = r"""
STEP=$1; CALLS=$(mktemp)
guest_path() { [ "$STEP" != route ] && echo "eth0 192.168.1.1"; }
render_ns_rules() { echo rules; }; apply_ns_rules() { echo apply >>"$CALLS"; }; link_cut() { echo cut >>"$CALLS"; }
nsx() {
  echo "nsx $*" >>"$CALLS"
  case "$1" in getent) [ "$STEP" != dns ] ;; curl) [ "$STEP" != https ] ;; esac
}
desktop_netns_resolv
(desktop_path_check) 2>"$T/err" && echo RC=0 || echo RC=1
cat "$CALLS"; cat "$NETNS_ETC/cashpilot-vm/resolv.conf"; cat "$T/err"
"""
    out = _ok(_desktop(body, step))
    lines = out.splitlines()
    if step == "none":
        assert lines[:5] == [
            "RC=0",
            "apply",
            "cut",
            "nsx getent ahostsv4 deb.debian.org",
            "nsx curl -q -fsS --noproxy * --max-time 10 -o /dev/null https://deb.debian.org/",
        ]
        # The guest's own resolvers, for the namespace.
        assert lines[5:7] == ["nameserver 1.1.1.1", "nameserver 9.9.9.9"]
    else:
        assert lines[0] == "RC=1"
        assert "a firewall or VPN on this computer blocks the VM's internet" in out
        assert {"route": "no forwarding path", "dns": "does not resolve", "https": "HTTPS request"}[step] in out
        if step == "route":
            assert "nsx" not in out


def test_the_install_gate_asks_the_worker_with_desktops_key_and_path():
    body = r"""
mkdir -p "$DESKTOP_DIR"; printf '%s' "$KEY" >"$DESKTOP_DIR/worker.key"
curl() { printf '%s\n' "$*" >"$T/argv"; cat >"$T/stdin"; printf '%s' "$BODY"; }
BODY='{"client_id": "c-1", "docker_available": true}'; worker_status_ok && echo ANSWERS
BODY='{"detail": "Invalid API key"}'; worker_status_ok || echo REFUSED
cat "$T/argv" "$T/stdin"
"""
    key = "Abc_def-0123456789Abc_def-0123456789Abc_def"
    out = _ok(_desktop(body, env={"KEY": key})).splitlines()
    assert out[:2] == ["ANSWERS", "REFUSED"]
    argv, header = out[2], out[3]
    # Never in argv, where any local user can read it.
    assert key not in argv
    assert argv.startswith("-q -K - --noproxy * --interface cpvm-host ")
    assert argv.endswith("http://10.213.0.6:8081/api/status")
    assert header == f'header = "Authorization: Bearer {key}"'


_INSTALL_STUBS = r"""
OWNER=$1; SCRIPT_FILE=$2; LOG=$T/calls; : >"$LOG"
DESKTOP=0; OWNER_UID=""
uname() { echo x86_64; }; is_unraid() { return 1; }; has() { :; }; load_conf() { return 1; }
eval "$(declare -f preflight | sed 's|/dev/kvm|/dev/null|')"
getent() { [ "$1 $2" = "passwd $OWNER" ]; }
readlink() { echo "$SCRIPT_FILE"; }
check_resources() { :; }; netfilter_plan() { MODS_MISSING=(); }
# A bundle picked because one tool was missing: curl was here already.
pkg_plan() { PKGS=(qemu-utils curl); PKG_MANAGER=apt; }
HAVE=" curl "; pkg_present() { [[ "$HAVE" == *" $1 "* ]]; }
pkg_install() { HAVE=" curl qemu-utils "; echo pkg_install >>"$LOG"; }
ip() { [ "$*" = "-4 route show table all" ] && echo "default via 192.168.1.1 dev eth0"; true; }
sysctl() { echo 0; }; firewalld_saved_trusted() { :; }
kvm_usable() { echo kvm_usable >>"$LOG"; }; netfilter_modules() { :; }
id() { if [ "${1:-}" = cashpilot-vm ]; then [ -e "$T/user" ]; else command id "$@"; fi; }
ensure_user() { touch "$T/user"; }
download_image() { mkdir -p "$STATE/image"; BASE_IMAGE=$STATE/image/base.qcow2; touch "$BASE_IMAGE"; }
qemu-img() { :; }; ssh-keygen() { touch "${@: -1}" "${@: -1}.pub"; }
write_seed() { echo "seed $1" >>"$LOG"; }
chown() { case "$1" in cashpilot-vm | 0:0) return 0 ;; esac; command chown "$@"; }
chgrp() { return 1; }
svc_install() { echo svc_install >>"$LOG"; }
desktop_netns_resolv() { echo netns_resolv >>"$LOG"; }
net_up() { echo net_up >>"$LOG"; FORWARD_POLICY_SET=1; }
desktop_path_check() { echo path_check >>"$LOG"; }
svc_start() { echo svc_start >>"$LOG"; }
wait_for() { shift 2; echo "wait $1" >>"$LOG"; }
guest_ssh() { :; }; guard_pass() { echo guard_pass >>"$LOG"; }; cmd_status() { :; }
"""


@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
def test_a_desktop_install_runs_without_a_terminal(tmp_path):
    # The exact argv Desktop prints, run with no controlling terminal and
    # stdin from /dev/null: it must never reach a prompt.
    owner = str(os.getuid() or 65534)
    body = (
        _INSTALL_STUBS
        + r"""
cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null
cp "$DESKTOP_DIR/install.json" "$3/install.json"; cp "$CONF" "$3/config"
key=$(cat "$DESKTOP_DIR/worker.key")
echo "key=${#key} $(stat -c '%a %u' "$DESKTOP_DIR/worker.key")"
echo "dir=$(stat -c '%a' "$DESKTOP_DIR") wrapper=$(stat -c '%a' "$WRAPPER") bin=$([ -x "$BIN" ] && echo yes)"
grep -q "^seed $key\$" "$LOG" && echo "seed has the key"
grep -v '^seed ' "$LOG"
"""
    )
    proc = _desktop(body, owner, str(SCRIPT), str(tmp_path), detached=True)
    out = _ok(proc).splitlines()
    assert out[0] == f"key=43 400 {owner}"
    assert out[1] == "dir=755 wrapper=755 bin=yes"
    assert out[2] == "seed has the key"
    # The order that matters: packages, then KVM, then the path check before the first boot.
    assert out[3:] == [
        "pkg_install",
        "kvm_usable",
        "svc_install",
        "netns_resolv",
        "net_up",
        "path_check",
        "svc_start",
        "wait tap_up",
        "wait first_boot_over",
        "wait worker_status_ok",
        "guard_pass",
    ]
    data = json.loads((tmp_path / "install.json").read_text())
    assert data["phase"] == "ready" and data["step"] == "ready"
    assert data["owner_uid"] == int(owner) and data["net_base"] == "10.213.0"
    assert re.fullmatch(r"[0-9a-f]{32}", data["install_id"]) and re.fullmatch(r"[0-9a-f]{64}", data["script_sha"])
    # Only what the install added, and the host as it was before.
    assert data["ledger"] == {
        "pkg_manager": "apt",
        "pkgs": ["qemu-utils"],
        "kernel_modules_extra": "",
        "ip_forward_was": 0,
        "forward_policy_set": True,
        "firewalld_trusted_before": False,
        "user_created": True,
    }
    config = (tmp_path / "config").read_text()
    assert "DESKTOP=1\n" in config and f"OWNER_UID={owner}\n" in config


_HEX = "0123456789abcdef0123456789abcdef01234567"
_DESKTOP_ARGS = ["--desktop", "--owner", "1000", "--ref", _HEX, "--yes"]


@pytest.mark.parametrize(
    ("args", "sudo_uid", "error"),
    [
        ([*_DESKTOP_ARGS, "--ui", "http://192.168.1.50:8080"], "", "--desktop takes no --ui"),
        ([*_DESKTOP_ARGS, "--port", "18081"], "", "--desktop takes no --port"),
        ([*_DESKTOP_ARGS, "--worker-url", "http://192.168.1.10:18081"], "", "--desktop takes no --worker-url"),
        ([*_DESKTOP_ARGS, "--host-worker", "nas"], "", "--desktop takes no --host-worker"),
        (_DESKTOP_ARGS[:-1], "", "--desktop needs --yes"),
        (["--desktop", "--owner", "1000", "--ref", "main", "--yes"], "", "40-hex commit"),
        (["--desktop", "--owner", "0", "--ref", _HEX, "--yes"], "", "not root's"),
        (["--desktop", "--owner", "4242", "--ref", _HEX, "--yes"], "", "no user on this computer has uid 4242"),
        (_DESKTOP_ARGS, "1001", "is not the user who ran sudo"),
        (["--ui", "http://192.168.1.50:8080", "--owner", "1000"], "", "--owner goes with --desktop"),
    ],
)
def test_desktop_install_refuses_what_it_cannot_honour(args, sudo_uid, error):
    body = r"""
[ -z "$SUDO_UID" ] && unset SUDO_UID
getent() { [ "$2" = 1000 ]; }; preflight() { echo PREFLIGHT; }; is_unraid() { return 1; }
(cmd_install "$@") 2>&1 || true
"""
    proc = _desktop(body, *args, env={"SUDO_UID": sudo_uid})
    assert error in proc.stdout, proc.stdout + proc.stderr
    assert "PREFLIGHT" not in proc.stdout


# Every host fact remove reads, as a file under $T. Sourced after the script,
# by the test body and by the stand-in for $BIN that the wrapper execs.
_REMOVE_STUBS = r"""
DESKTOP_DIR=$T/desktop; WRAPPER=$T/wrapper; BIN=$T/bin; RUN_DIR=$T/run; STATUS_DIR=$T/status
CONF_DIR=$T/conf; CONF=$T/conf/config; NETNS_ETC=$T/netns
need_root() { :; }; flock() { :; }; is_unraid() { return 1; }
call() { echo "$*" >>"$T/calls"; }
systemctl() { call "systemctl $*"; }
guest_pid() { return 1; }; guest_stop() { :; }; pkill() { :; }; pgrep() { return 1; }
iptables() { case " $* " in *" -D "* | *" -X "*) return 1 ;; esac; return 0; }
iptables-save() { :; }; ip() { return 1; }; semanage() { :; }
has() { [ "$1" = firewall-cmd ]; }
firewall-cmd() {
  case "$*" in
    --state) return 0 ;;
    *--list-interfaces*) if [ -e "$T/fw" ]; then echo cpvm-host; fi ;;
    *--remove-interface*) call "firewall-cmd $*"; rm -f "$T/fw" ;;
  esac
  return 0
}
id() { if [ "${1:-}" = cashpilot-vm ]; then [ -e "$T/user" ]; else command id "$@"; fi; }
userdel() { call "userdel $*"; rm -f "$T/user"; }
# A unit that cannot be deleted stays while $T/stuck exists.
svc_remove() { local u; for u in "$T"/units/*; do [ -e "$T/stuck" ] || rm -f "$u"; done; }
eval "$(declare -f leftovers | sed "s|/etc/systemd/system|$T/units|")"
"""

# A finished Desktop install: config, install.json with its ledger, the
# disk, the key, a unit, the netns folder, the wrapper and $BIN.
_DESKTOP_INSTALLED = r"""
mkdir -p "$T/units" "$T/conf" "$DESKTOP_DIR" "$NETNS_ETC/cashpilot-vm" "$T/state/cashpilot-vm"
STATE=$T/state/cashpilot-vm
touch "$T/units/cashpilot-vm.service" "$WRAPPER" "$BIN" "$T/user"
printf secret >"$DESKTOP_DIR/worker.key"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=ready INSTALL_STEP=ready
VM_RAM_MB=2048 VM_CPUS=2 VM_DISK_GB=20 NET_BASE=10.213.0 REF=x
write_install_json
CPVM_HOME=$STATE write_conf >"$CONF"
# remove finds the mode by itself
DESKTOP=0 L_PKGS="" L_USER_CREATED="" L_FIREWALLD_BEFORE="" L_IP_FORWARD_WAS=""
"""


def _remove_run(setup: str, after: str = "", **env: str) -> dict:
    body = (
        'T=$(mktemp -d); STUBS=$T/stubs.sh; printf "%s" "$REMOVE_STUBS" >"$STUBS"; source "$STUBS"\n'
        + setup
        + r"""
rc=0; (cmd_remove --yes --json) >"$T/out" 2>"$T/err" || rc=$?
echo "RC=$rc"; echo "OUT=$(cat "$T/out")"
for f in "$WRAPPER" "$BIN" "$DESKTOP_DIR" "$DESKTOP_DIR/worker.key" "$NETNS_ETC/cashpilot-vm" "$STATUS_DIR/remove.json"; do
  [ -e "$f" ] && echo "HAVE ${f#$T/}"
done
[ -f "$DESKTOP_DIR/install.json" ] && echo "PHASE=$(ij_str phase "$DESKTOP_DIR/install.json")"
[ -f "$T/calls" ] && sed 's/^/CALL /' "$T/calls"
"""
        + after
        + "\ntrue\n"
    )
    out = _ok(_desktop(body, env={"REMOVE_STUBS": _REMOVE_STUBS, **env}))
    lines = out.splitlines()
    first = json.loads(next(ln[4:] for ln in lines if ln.startswith("OUT=")))
    return {"lines": lines, "json": first}


def test_remove_keeps_the_user_and_firewalld_entry_that_were_there_before():
    r = _remove_run(
        _DESKTOP_INSTALLED.replace(
            "write_install_json",
            "L_USER_CREATED=false L_FIREWALLD_BEFORE=true L_IP_FORWARD_WAS=1; touch \"$T/fw\"; write_install_json",
        )
    )
    lines = r["lines"]
    assert "RC=0" in lines
    # Neither is deleted, and neither counts as left over.
    assert not any(ln.startswith("CALL userdel") or "remove-interface" in ln for ln in lines), lines
    assert r["json"]["left"] == []
    # Forwarding was on before: nothing to keep.
    assert r["json"]["kept"] == []
    # With nothing left, the entry points of the next Undo go last.
    assert [ln for ln in lines if ln.startswith("HAVE")] == ["HAVE status/remove.json"]
    for gone in ("the worker key", "netns/cashpilot-vm", "state/cashpilot-vm", "the guest and its units"):
        assert any(gone in item for item in r["json"]["removed"]), gone


def test_remove_undoes_what_its_install_did_and_keeps_forwarding():
    r = _remove_run(
        _DESKTOP_INSTALLED.replace(
            "write_install_json",
            'L_USER_CREATED=true L_FIREWALLD_BEFORE=false L_IP_FORWARD_WAS=0 L_FORWARD_POLICY_SET=true '
            'L_PKG_MANAGER=apt L_PKGS="qemu-utils mtools"; touch "$T/fw"; write_install_json',
        )
    )
    lines = r["lines"]
    assert "CALL userdel cashpilot-vm" in lines
    assert any("remove-interface=cpvm-host" in ln for ln in lines)
    kept = {k["undo"] for k in r["json"]["kept"]}
    assert kept == {
        "sudo sysctl -w net.ipv4.ip_forward=0",
        "sudo iptables -P FORWARD ACCEPT",
        "sudo apt-get remove qemu-utils mtools",
    }
    assert r["json"]["left"] == []


def test_a_remove_that_leaves_something_keeps_the_way_back_and_a_second_run_finishes():
    r = _remove_run(
        'touch "$T/stuck"\n'
        + _DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json"),
        after=r"""
rm -f "$T/stuck" "$T/calls" "$T/out"
rc=0; (cmd_remove --yes --json) >"$T/out" 2>"$T/err" || rc=$?
echo "RC2=$rc"; echo "OUT2=$(cat "$T/out")"
for f in "$WRAPPER" "$BIN" "$DESKTOP_DIR"; do [ -e "$f" ] && echo "HAVE2 ${f#$T/}"; done
[ -f "$T/calls" ] && sed 's/^/CALL2 /' "$T/calls"
""",
    )
    lines = r["lines"]
    assert "RC=1" in lines
    assert r["json"]["left"] == ["unit cashpilot-vm.service"]
    # The disk is gone and no guest runs, so Desktop's gate opens, but the
    # wrapper, $BIN and the folder stay for the next Undo.
    assert "PHASE=removed" in lines
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(lines)
    # The second run has no config, and reads the ledger from install.json:
    # the user that was there before still stays.
    second = json.loads(next(ln[5:] for ln in lines if ln.startswith("OUT2=")))
    assert "RC2=0" in lines and second["left"] == []
    assert not any(ln.startswith("HAVE2") or ln.startswith("CALL2 userdel") for ln in lines), lines


@pytest.mark.skipif(sys.platform != "linux", reason="the stand-in for $BIN needs bash 4 at /usr/bin/env bash")
def test_a_half_finished_install_is_removed_through_the_wrapper():
    # It stopped after install.json and before the config: the wrapper still
    # reaches remove, which reads all it needs from install.json.
    body = r"""
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"; source "$T/stubs.sh"
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=packages NET_BASE=10.214.0
L_USER_CREATED=false; write_install_json
printf '#!/usr/bin/env bash\nset -euo pipefail\nsource %q\nT=%q; source "$T/stubs.sh"; STATE=%q\nmain "$@"\n' "$SCRIPT_FILE" "$T" "$STATE" >"$BIN"
chmod 755 "$BIN"; render_wrapper >"$WRAPPER"
rc=0; sh "$WRAPPER" remove >"$T/out" 2>"$T/err" || rc=$?
echo "RC=$rc"; cat "$T/out"
for f in "$WRAPPER" "$BIN" "$DESKTOP_DIR" "$STATE"; do [ -e "$f" ] && echo "HAVE ${f#$T/}"; done
true
"""
    out = _ok(_desktop(body, env={"REMOVE_STUBS": _REMOVE_STUBS, "SCRIPT_FILE": str(SCRIPT)})).splitlines()
    assert out[0] == "RC=0", out
    result = json.loads(out[1])
    assert result["left"] == [] and "folder" in " ".join(result["removed"])
    assert out[2:] == []


def test_with_no_install_json_remove_deletes_only_what_came_before_it():
    r = _remove_run(
        'mkdir -p "$DESKTOP_DIR" "$T/units"; touch "$WRAPPER" "$BIN" "$T/user" "$T/fw"\n'
    )
    lines = r["lines"]
    assert "RC=0" in lines
    assert [item.rsplit("/", 1)[-1] for item in r["json"]["removed"]] == ["wrapper", "bin", "desktop"]
    assert [ln for ln in lines if ln.startswith("HAVE")] == ["HAVE status/remove.json"]
    assert not any(ln.startswith("CALL") for ln in lines), lines


def test_server_mode_remove_still_takes_the_user_and_the_trusted_entry():
    # The control for the ledger tests: a server install keeps today's remove.
    body = r"""
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"; source "$T/stubs.sh"
mkdir -p "$T/units" "$T/conf" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$BIN" "$T/user" "$T/fw"
DESKTOP=0; CPVM_HOME=$STATE WORKER_NAME=w write_conf >"$CONF"
rc=0; (cmd_remove --yes) >/dev/null 2>&1 || rc=$?
echo "RC=$rc"; sed 's/^/CALL /' "$T/calls"; [ -e "$BIN" ] && echo HAVE-BIN; [ -e "$STATUS_DIR" ] && echo HAVE-STATUS
true
"""
    out = _ok(_desktop(body, env={"REMOVE_STUBS": _REMOVE_STUBS})).splitlines()
    assert out[0] == "RC=0"
    assert "CALL userdel cashpilot-vm" in out
    assert any("remove-interface=cpvm-host" in ln for ln in out)
    assert "HAVE-BIN" not in out and "HAVE-STATUS" not in out
