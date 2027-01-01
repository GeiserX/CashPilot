"""scripts/cashpilot-vm: the pins it carries and the fence it renders.

The script runs as root on the user's host, so these tests only source it
and call its pure parts with the host's facts stubbed. The real proof (a
guest that cannot reach the LAN, red then green) is in docs/secure-vm.md.
"""

from __future__ import annotations

import hashlib
import ipaddress
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import uuid
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts" / "cashpilot-vm"

# The script runs on Linux hosts only: it reads /proc and needs bash 4, flock and
# the GNU tools. Off Linux a failure here says nothing about it, and marks on
# single tests did not keep up: 145 tests failed on macOS on 2026-12-30.
pytestmark = pytest.mark.skipif(sys.platform != "linux", reason="scripts/cashpilot-vm runs on Linux only")
needs_flock = pytest.mark.skipif(shutil.which("flock") is None, reason="the link lock needs util-linux flock")

# The script kills processes by PID, and the tests hand it made-up ones (4242,
# 5151): a real kill would reach whatever runs under that PID on the test
# box. Every bash a test starts sources this first (BASH_ENV), and PATH has a
# kill and a pkill that do the same. A signal goes only to a process of this
# test: a live one with the test's token in its environment, or below one
# that has it (a child that changed its user cannot show its environment).
# A PID that is gone counts only when this test said it started it
# (cpvm_spawned), the guard saw it alive as the test's before, or it is the
# calling shell's own last background job ($!); a made-up PID never is.
# pkill only as pkill -P PARENT [-x NAME], with a parent of this test.
# Anything else gets no signal: the call goes to the test's log,
# and the test fails. kill -0 and kill -l send nothing. A test that needs a
# kill of a made-up PID stubs kill itself.
_KILL_GUARD = r"""
if [ "${CASHPILOT_VM_TEST:-}" = 1 ]; then
cpvm_spawned() {
  local p
  for p in "$@"; do printf '%s\n' "$p" >>"$CPVM_KILL_SEEN"; done
}
cpvm_guard_own() {
  local p=$1 st i
  [[ "$p" =~ ^[0-9]+$ ]] && [ "$p" -gt 1 ] || return 1
  for ((i = 0; i < 64; i++)); do
    if ! read -r st 2>/dev/null <"/proc/$p/stat"; then
      # The PID asked about is gone. An ancestor that went proves nothing.
      [ "$i" = 0 ] && { [ "$1" = "${!:-}" ] || grep -qxF "$1" "$CPVM_KILL_SEEN" 2>/dev/null; }
      return
    fi
    if grep -qzxF "CPVM_TEST_TOKEN=$CPVM_TEST_TOKEN" "/proc/$p/environ" 2>/dev/null; then
      cpvm_spawned "$1"
      return 0
    fi
    # Up from the parent read with the state, even if this one ends now.
    st=${st##*) }; st=${st#* }; p=${st%% *}
    [ "$p" -gt 1 ] || return 1
  done
  return 1
}
cpvm_guard_refuse() {
  printf '%s\n' "$*" >>"$CPVM_KILL_LOG"
  printf 'test guard: refused "%s": not a process of this test\n' "$*" >&2
  return 1
}
# Allowlist for kill:
#   kill -l [NUM] | kill -L
#   kill [-0 | -SIG | -s SIG | -n NUM] TARGET...
# One signal option at most, no --, and every TARGET is a positive numeric
# PID or a %jobspec. Bash's builtin kill keeps parsing -s SIG and -n NUM
# after -0 (so kill -0 -s 9 PID sends SIGKILL), so every word after the
# single signal option must be a plain target, even for signal 0.
kill() {
  local args=("$@") i=0 sig0=0 a
  case "${1:-}" in
    -l | -L)
      if [ "$#" = 1 ] || { [ "$#" = 2 ] && [[ "$2" =~ ^[0-9]+$ ]]; }; then
        if [ -n "${CPVM_REAL_KILL:-}" ]; then "$CPVM_REAL_KILL" "$@"; else builtin kill "$@"; fi
        return
      fi
      cpvm_guard_refuse "kill $*"; return 1 ;;
    -0) sig0=1; i=1 ;;
    -s)
      if [ "$#" -lt 3 ] || ! [[ "$2" =~ ^([A-Za-z][A-Za-z0-9]*|[0-9]+)$ ]]; then
        cpvm_guard_refuse "kill $*"; return 1
      fi
      [ "$2" != 0 ] || sig0=1
      i=2 ;;
    -n)
      if [ "$#" -lt 3 ] || ! [[ "$2" =~ ^[0-9]+$ ]]; then
        cpvm_guard_refuse "kill $*"; return 1
      fi
      [ "$2" != 0 ] || sig0=1
      i=2 ;;
    -*)
      if [[ "$1" =~ ^-([A-Za-z][A-Za-z0-9]*|[1-9][0-9]*)$ ]]; then
        i=1
      else
        cpvm_guard_refuse "kill $*"; return 1
      fi ;;
  esac
  if [ "$i" -ge "${#args[@]}" ]; then cpvm_guard_refuse "kill $*"; return 1; fi
  for a in "${args[@]:i}"; do
    case "$a" in %*) continue ;; esac
    if ! [[ "$a" =~ ^[0-9]+$ ]] || [ "$a" -le 0 ]; then
      cpvm_guard_refuse "kill $*"; return 1
    fi
    if [ "$sig0" = 1 ]; then cpvm_guard_own "$a" || true; continue; fi
    cpvm_guard_own "$a" || { cpvm_guard_refuse "kill $*"; return 1; }
  done
  if [ -n "${CPVM_REAL_KILL:-}" ]; then "$CPVM_REAL_KILL" "$@"; else builtin kill "$@"; fi
}
# pkill -P PARENT [-x NAME]: the one shape the script and the tests use,
# these words in this order and nothing else, PARENT a process of this test
# and NAME a plain program name. A list of what to refuse missed a new form
# each time: an abbreviated --inv, a -- before -P, a bundled -fP 1 after it.
pkill() {
  if { [ "$#" = 2 ] || { [ "$#" = 4 ] && [ "$3" = -x ] && [[ "$4" =~ ^[A-Za-z0-9_.][A-Za-z0-9_.+-]*$ ]]; }; } &&
    [ "$1" = -P ] && cpvm_guard_own "$2"; then
    "$CPVM_REAL_PKILL" "$@"
    return
  fi
  cpvm_guard_refuse "pkill $*"
}
fi
"""


@pytest.fixture(autouse=True)
def _no_signal_leaves_the_test(tmp_path_factory, monkeypatch):
    guard_dir = tmp_path_factory.mktemp("kill-guard")
    guard = guard_dir / "guard.sh"
    guard.write_text(_KILL_GUARD)
    shims = guard_dir / "bin"
    shims.mkdir()
    for name in ("kill", "pkill"):
        shim = shims / name
        shim.write_text(f'#!/bin/bash\n{name} "$@"\n')
        shim.chmod(0o755)
    log = guard_dir / "refused"
    log.touch()
    seen = guard_dir / "seen"
    seen.touch()
    monkeypatch.setenv("CASHPILOT_VM_TEST", "1")
    monkeypatch.setenv("BASH_ENV", str(guard))
    monkeypatch.setenv("CPVM_TEST_TOKEN", uuid.uuid4().hex)
    monkeypatch.setenv("CPVM_KILL_SEEN", str(seen))
    monkeypatch.setenv("CPVM_KILL_LOG", str(log))
    monkeypatch.setenv("CPVM_REAL_PKILL", shutil.which("pkill") or "/bin/false")
    monkeypatch.setenv("PATH", f"{shims}{os.pathsep}{os.environ.get('PATH', '')}")
    yield log
    refused = log.read_text()
    assert not refused, "the script signalled a process this test did not start:\n" + refused


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_the_kill_guard_signals_only_the_tests_own_processes(tmp_path):
    # The guard's own red. PID 1 is never the test's. A made-up PID that is
    # not there was never the test's either, in a fresh container too. A
    # process group (a negative target) after any form of signal is refused,
    # and so is a kill with no target. pkill is refused unless it names one
    # numeric parent of the test, and when it is inverted. The test's own
    # children get their signals, also once they are gone: a child the guard
    # saw, or the shell's last background job even unseen. An unseen gone
    # child that is no longer the last job gets none.
    log = tmp_path / "refused"
    body = r"""
r() { "$@" 2>/dev/null; echo "$*=$?"; }
echo "$$"
r kill 1
r kill -9 4242
r kill -9 -4242
r kill -TERM -1
r kill -s KILL -1
r kill -n 9 -1
r kill -- -1
r kill -9
r pkill -P 1 -x init
r pkill -v -P "$$" -x nothing
r pkill --inverse -P "$$" -x nothing
r pkill -fv -P "$$" nothing
r pkill -P "$$" -P "$$" -x nothing
r pkill -P "$$,1" -x nothing
kill -0 1 2>/dev/null || true # sends nothing: never refused, whatever the kernel answers
sleep 30 & c=$!
r kill "$c"
wait "$c" 2>/dev/null; echo "child=$?"
sleep 30 & d=$!
r kill "$c"
r pkill -P "$$" -x sleep
wait "$d" 2>/dev/null; echo "pchild=$?"
( exit 0 ) & e=$!; wait "$e"
r kill -9 "$e"
( exit 0 ) & f=$!; wait "$f"
echo "$e"
r kill -9 "$e"
"""
    out = subprocess.run(
        ["bash", "-c", body],
        capture_output=True,
        text=True,
        check=False,
        env={**os.environ, "CPVM_KILL_LOG": str(log)},
    )
    refused = [
        "kill 1",
        "kill -9 4242",
        "kill -9 -4242",
        "kill -TERM -1",
        "kill -s KILL -1",
        "kill -n 9 -1",
        "kill -- -1",
        "kill -9",
        "pkill -P 1 -x init",
        "pkill -v -P $$ -x nothing",
        "pkill --inverse -P $$ -x nothing",
        "pkill -fv -P $$ nothing",
        "pkill -P $$ -P $$ -x nothing",
        "pkill -P $$,1 -x nothing",
    ]
    shell, *lines = out.stdout.splitlines()
    refused = [c.replace("$$", shell) for c in refused]
    assert lines[: len(refused)] == [c + "=1" for c in refused], out.stdout + out.stderr
    own = [ln.split("=")[0] for ln in lines[len(refused) :]]
    gone = lines[-2]
    assert lines[len(refused) :] == [
        own[0] + "=0",
        "child=143",
        own[2] + "=1",
        "pkill -P " + shell + " -x sleep=0",
        "pchild=143",
        f"kill -9 {gone}=1",
        gone,
        f"kill -9 {gone}=1",
    ], out.stdout + out.stderr
    assert log.read_text().splitlines() == [*refused, f"kill -9 {gone}"]


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_the_pkill_guard_passes_only_its_one_shape(tmp_path):
    # Each refused call is one a list of refusals let through: an abbreviated
    # --inverse, a -- that makes -P$$ the pattern, a bundled -fP 1 that sets
    # the parent to init. The real pkill is a recorder here, so a guard that
    # lets one through signals nothing on the test box. The shapes the script
    # and the tests use still pass, and each reaches pkill unchanged.
    log, ran = tmp_path / "refused", tmp_path / "ran"
    fake = tmp_path / "pkill"
    fake.write_text(f'#!/bin/sh\necho "$*" >>{shlex.quote(str(ran))}\n')
    fake.chmod(0o755)
    body = r"""
r() { "$@" 2>/dev/null; echo "$*=$?"; }
echo "$$"
r pkill --inv -P "$$" -x nothing
r pkill -- -P"$$"
r pkill -P "$$" -fP 1 nothing
r pkill -P"$$" -x nothing
r pkill --parent "$$" -x nothing
r pkill -P "$$" -x -nothing
r pkill -x nothing -P "$$"
r pkill -P "$$" -x nothing extra
r pkill -9 -P "$$"
r pkill -P "$$"
r pkill -P "$$" -x ip
"""
    out = subprocess.run(
        ["bash", "-c", body],
        capture_output=True,
        text=True,
        check=False,
        env={**os.environ, "CPVM_KILL_LOG": str(log), "CPVM_REAL_PKILL": str(fake)},
    )
    refused = [
        "pkill --inv -P $$ -x nothing",
        "pkill -- -P$$",
        "pkill -P $$ -fP 1 nothing",
        "pkill -P$$ -x nothing",
        "pkill --parent $$ -x nothing",
        "pkill -P $$ -x -nothing",
        "pkill -x nothing -P $$",
        "pkill -P $$ -x nothing extra",
        "pkill -9 -P $$",
    ]
    passed = ["-P $$", "-P $$ -x ip"]
    shell, *lines = out.stdout.splitlines()
    refused = [c.replace("$$", shell) for c in refused]
    passed = [c.replace("$$", shell) for c in passed]
    assert lines == [c + "=1" for c in refused] + [f"pkill {c}=0" for c in passed], out.stdout + out.stderr
    assert log.read_text().splitlines() == refused
    assert ran.read_text().splitlines() == passed


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_the_kill_guard_passes_only_its_allowed_shapes(tmp_path):
    # Bash's builtin kill keeps parsing -s SIG and -n NUM after -0, so a guard
    # that skips checks after -0 lets kill -0 -s 9 PID signal any process. The
    # stand-in recorder receives every call that passes the guard, so nothing
    # real gets signalled if a bypass slips through.
    log, ran = tmp_path / "refused", tmp_path / "ran"
    fake = tmp_path / "kill"
    fake.write_text(f'#!/bin/sh\necho "$*" >>{shlex.quote(str(ran))}\n')
    fake.chmod(0o755)
    body = r"""
r() { "$@" 2>/dev/null; echo "$*=$?"; }
echo "$$"
r kill -0 -s 9 1
r kill -0 -n 9 1
r kill -s 0 -s 9 1
r kill -n 0 -s 9 1
r kill -0 -s TERM 1
r kill -0 -- 1
r kill -- 1
r kill -9 -s 15 "$$"
r kill -s -9 "$$"
r kill -n TERM "$$"
r kill -0 0
r kill -l -s 9 1
r kill -0 1
r kill -s 0 1
r kill -n 0 1
r kill "$$"
r kill -9 "$$"
r kill -TERM "$$"
r kill -s TERM "$$"
r kill -n 9 "$$"
r kill -l
r kill -l 9
"""
    out = subprocess.run(
        ["bash", "-c", body],
        capture_output=True,
        text=True,
        check=False,
        env={**os.environ, "CPVM_KILL_LOG": str(log), "CPVM_REAL_KILL": str(fake)},
    )
    refused = [
        "kill -0 -s 9 1",
        "kill -0 -n 9 1",
        "kill -s 0 -s 9 1",
        "kill -n 0 -s 9 1",
        "kill -0 -s TERM 1",
        "kill -0 -- 1",
        "kill -- 1",
        "kill -9 -s 15 $$",
        "kill -s -9 $$",
        "kill -n TERM $$",
        "kill -0 0",
        "kill -l -s 9 1",
    ]
    passed = [
        "-0 1",
        "-s 0 1",
        "-n 0 1",
        "$$",
        "-9 $$",
        "-TERM $$",
        "-s TERM $$",
        "-n 9 $$",
        "-l",
        "-l 9",
    ]
    shell, *lines = out.stdout.splitlines()
    refused = [c.replace("$$", shell) for c in refused]
    passed = [c.replace("$$", shell) for c in passed]
    assert lines == [c + "=1" for c in refused] + [f"kill {c}=0" for c in passed], out.stdout + out.stderr
    assert log.read_text().splitlines() == refused
    assert ran.read_text().splitlines() == passed


def test_the_script_signals_only_through_kill_and_pkill_by_name():
    # The guard above stands in for kill and pkill by name. A kill by path or
    # through command, builtin, env or xargs would go around it.
    code = [ln for ln in SCRIPT.read_text().splitlines() if not ln.lstrip().startswith("#")]
    around = re.compile(r"(/usr)?/s?bin/p?kill\b|\b(command|builtin|env|xargs|exec)\s+(-\S+\s+)*p?kill\b")
    assert not [ln for ln in code if around.search(ln)]


def _pin(name: str, script: Path = SCRIPT) -> str:
    match = re.search(rf"^readonly {name}=(\S+)$", script.read_text(), re.MULTILINE)
    assert match, name
    return match.group(1)


# Every path the script writes as root goes under a folder of the test's own:
# CI runs these tests without root, and as root they must not touch the host.
_ROOT_PATHS = r"""
_RP=$(mktemp -d)
RUN_DIR=$_RP/run; DESKTOP_DIR=$_RP/desktop; STATUS_DIR=$_RP/status; WRAPPER=$_RP/wrapper; BIN=$_RP/bin
CONF_DIR=$_RP/conf; CONF=$_RP/conf/config; NETNS_ETC=$_RP/netns; UNIT_DIR=$_RP/units
"""


def _run(body: str, *args: str) -> str:
    """Source the script with stubbed host facts, then run ``body`` with ``args`` as $1, $2..."""
    prelude = (
        """
set -euo pipefail
source "$1"; shift
"""
        + _ROOT_PATHS
        + """
# The real egress_ip, for the tests of its own rules.
eval "orig_$(declare -f egress_ip)"
NET_BASE=10.213.0; derive_net
UI_IP=192.168.1.50; UI_PORT=8080; HOST_PORT=18081
STATE=$(mktemp -d)/cashpilot-vm; mkdir -p "$STATE"
host_addrs() { printf '%s\\n' 192.168.1.10 100.101.102.103; }
host_connected_public() { echo 203.0.113.0/24; }
egress_ip() { echo 198.51.100.7; }
# No guest process unless a test says so: the host's own processes, or a
# missing pgrep, never decide a test.
pgrep() { return 1; }
"""
    )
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


def _new_connection_verdict(rules: str, dst: str, dport: str = "443") -> str:
    """What FORWARD does with the first packet of a TCP connection the guest
    opens to dst: its rules in order, then its policy. A rule with a
    conntrack match never matches that packet: it is NEW, and nothing
    rewrote it."""
    addr = ipaddress.ip_address(dst)
    packet = {"-i": "cpvm-tap", "-o": "cpvm-ns", "-p": "tcp", "--dport": dport}
    for rule in _forward_rules(rules):
        words = rule.split()
        opts = dict(zip(words[2::2], words[3::2], strict=False))
        if "--ctstate" in opts or "--ctdir" in opts:
            continue
        if any(k in opts and opts[k] != v for k, v in packet.items()):
            continue
        if "-d" in opts and addr not in ipaddress.ip_network(opts["-d"]):
            continue
        return opts["-j"]
    return re.search(r"^:FORWARD (\S+)", rules, re.M).group(1)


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
        (-600, "refused"),  # the clock stepped back: the age proves nothing
    ],
)
def test_the_fence_is_not_written_without_a_current_public_ip(cache_age, want):
    setup = 'path_inputs() { printf "## path\\neth0 192.168.1.1\\n"; };' + (
        ""
        if cache_age is None
        else 'printf "198.51.100.9\\n%s\\n" "$(path_inputs | cksum)" >"$STATE/egress";'
        f'touch -d "@$(($(date +%s) - {cache_age}))" "$STATE/egress";'
    )
    out = _run(
        setup
        # The lookup runs in the namespace; a stub of curl alone would not reach it.
        + 'getent() { :; }; nsx() { echo "$1" >>"$STATE/lookups"; return 7; }; egress_ip() { orig_egress_ip; };'
        + 'if r=$(render_ns_rules); then grep -o "egress-[0-9.]*" <<<"$r" | cut -d- -f2; else echo refused; fi;'
        + 'echo "lookups=$(sort -u "$STATE/lookups" 2>/dev/null)"'
    )
    assert out.split() == [want, "lookups=" if cache_age == 60 else "lookups=curl"]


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
    # A local error holds no leak, but it still fails.
    rc, lines = _selftest("192.168.1.1 53 error:Network_is_unreachable\\n192.168.1.20 22 blocked\\n", live)
    assert rc == 1 and "FAIL  lan-gateway 192.168.1.1:53 answered the guest (error:Network_is_unreachable)" in lines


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
proof_start() { echo selftest >>"$CALLS"; }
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
RUN_DIR=$(mktemp -d); echo 1 >"$RUN_DIR/cut.count"
selftest_once() {
  N=$((N + 1))
  if [ "$N" = 1 ] && [ "$ANSWERED" = yes ]; then
    SELFTEST_LINES="FAIL lan 192.168.1.1:80 answered the guest (reached)"; SELFTEST_LIVE=1 SELFTEST_ANSWERED=1
  elif [ "$N" = 1 ]; then
    SELFTEST_LINES="FAIL lan 192.168.1.1:80 missing result"; SELFTEST_LIVE=1 SELFTEST_ANSWERED=0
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
        # The host's chains cannot be read: the xtables lock timed out.
        ("lock-timeout", False),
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
RUN_DIR=$(mktemp -d); echo 1 >"$RUN_DIR/cut.count"; echo golden >"$STATE/fence.golden"
N=0; tap_up() { N=$((N + 1)); [ "$LEFT" != cut ] || [ "$N" = 1 ]; }
ns_fingerprint() { if [ "$LEFT" = drift ]; then echo open; else echo golden; fi; }
iptables() {
  case "$LEFT $*" in *" -S "*) [ "$LEFT" != lock-timeout ] || return 4 ;; esac
  if [ "$LEFT" = host-rule ] && [ "$*" = "-w 10 -S CPVM-IN" ]; then echo "-A CPVM-IN -i cpvm-host -m comment --comment cpvm:red-test -j ACCEPT"; fi
}
selftest_once() { SELFTEST_LINES="FAIL lan 192.168.1.1:80 answered the guest (reached)"; SELFTEST_LIVE=1 SELFTEST_ANSWERED=1; }
(cmd_verify --prove-red) >/dev/null 2>&1 && echo RC=0 || echo RC=1
""",
        left,
    )
    assert out.strip() == ("RC=0" if ok else "RC=1")


def test_no_iptables_call_waits_for_the_xtables_lock_without_a_limit():
    # iptables -w alone waits for as long as another tool holds the xtables
    # lock, and the guard, net-up, remove and the red run call it while they
    # hold the fence or guard lock.
    code = [ln for ln in SCRIPT.read_text().splitlines() if not ln.lstrip().startswith("#")]
    assert [ln for ln in code if re.search(r"\biptables(-save|-restore)? -w(?! \d)", ln)] == []


@needs_flock
def test_an_xtables_lock_that_stays_busy_fails_the_pass_with_the_tap_down():
    # Another tool holds the xtables lock past the limit. Each read of the
    # host's chains then fails, and the pass fails closed: the link goes
    # down. A call with no limit would wait instead, with the tap up.
    body = (
        _GUARD_DESKTOP
        + r"""
touch "$T/up"; path_inputs() { echo same; }; sysctl() { echo 1; }; has() { return 1; }
guest_path() { echo "eth0 192.168.1.1"; }
eval "$(declare -f host_rules_ensure_desktop | sed 1s/host_rules_ensure_desktop/host_rules_ensure/)"
iptables() {
  if [ "$1" = -w ] && [[ "${2:-}" =~ ^[0-9]+$ ]]; then
    echo "Another app is currently holding the xtables lock. Stopped waiting after ${2}s." >&2
    return 4
  fi
  [ "$1" != -w ] || echo "waits without a limit: iptables $*" >>"$CALLS"
  return 4
}
rc=0; guard_pass || rc=$?; echo "rc=$rc tap $(tap_state)"; cat "$CALLS"
sed -n 's/.*"reason": "\([^"]*\)".*/\1/p' "$RUN_DIR/fence.json"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out == [
        "rc=1 tap down",
        "cut",
        "the host's forwarding or NAT rules could not be put back, so the guest is cut off",
    ], out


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
rc=0; guard_pass || rc=$?; guard_after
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
    # A failed public-IP lookup at boot must not fail net-up: the namespace
    # is set up, the guest starts cut off, and the guard connects it later. guest_run keeps an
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
mkdir -p "$RUN_DIR.seed/build.x"; echo key >"$RUN_DIR.seed/seed.img"; echo key >"$RUN_DIR.seed/build.x/user-data"
install_failed >/dev/null
[ -e "$RUN_DIR.seed" ] && echo SEED=left || echo SEED=gone
cat "$CALLS"
"""
    )
    assert out.splitlines() == ["SEED=gone", "systemctl stop cashpilot-vm.service"]
    # The trap covers the whole stretch the seed exists, and goes once it is deleted.
    text = SCRIPT.read_text()
    body = text[text.index("\ncmd_install() {") :]
    assert body.index("trap install_failed EXIT") < body.index('write_seed "$api_key"')
    assert body.index('rm -rf "$RUN_DIR.seed"\n  trap - EXIT') > body.index('write_seed "$api_key"')


def test_the_run_folder_is_on_memory_and_holds_the_seed():
    # A power cut runs no trap. /run is empty after a boot, so the seed goes
    # with it only while it, and the files it is built from, stay there.
    assert re.search(r"^RUN_DIR=/run/", SCRIPT.read_text(), re.M)
    out = _run(
        """
mkdir -p "$STATE/ssh"; echo 'ssh-ed25519 AAAAhost h' >"$STATE/ssh/id_ed25519.pub"
echo KEY >"$STATE/ssh/guest_host_ed25519"; echo 'ssh-ed25519 AAAAguest g' >"$STATE/ssh/guest_host_ed25519.pub"
UI_HOST=ui.example; UI_URL=http://ui.example:8080; WORKER_URL=http://192.168.1.10:18081; VM_CPUS=2; VM_RAM_MB=2048; VM_DISK_GB=20; WORKER_NAME=secure-vm; HOST_WORKER=host; REF=0123456789abcdef0123456789abcdef01234567
chown() { :; }; mkfs.vfat() { :; }
mcopy() { cat "$3" >"$2"; echo "BUILT_IN=$(dirname "$(dirname "$3")")"; }
KEY=Abc_def-0123456789Abc_def
write_seed "$KEY"
echo "SEED_DIR=$RUN_DIR.seed"
grep -rl -- "$KEY" "$STATE" "$RUN_DIR.seed" "$TMPDIR" | sort -u
qemu_args_seed() { is_unraid() { return 1; }; qemu_args "$1" | tr '\\0' '\\n' | grep seed; }
printf '#!/bin/sh\\necho -run-with user=\\n' >"$STATE/q"; chmod +x "$STATE/q"; qemu_args_seed "$STATE/q"
"""
    )
    lines = dict(line.split("=", 1) for line in out.splitlines() if line.startswith(("BUILT_IN=", "SEED_DIR=")))
    seed_dir = lines["SEED_DIR"]
    assert lines["BUILT_IN"] == seed_dir, out
    # The key is in the seed and nowhere else once write_seed is over.
    assert [line for line in out.splitlines() if line.startswith("/")] == [f"{seed_dir}/seed.img"], out
    assert f"file={seed_dir}/seed.img,if=virtio,format=raw,readonly=on" in out.splitlines(), out


def test_remove_lists_a_seed_folder_that_is_still_there():
    out = _run(
        """
is_unraid() { return 1; }; is_desktop() { return 1; }; id() { return 1; }; ip() { return 1; }; ns_exists() { return 1; }
has() { return 1; }; guest_qemu_pids() { :; }; pidfile_guest_left() { return 1; }; firewalld_saved_trusted() { :; }
fw_lists_veth() { return 1; }; HOST_FW_NEVER_STARTED=1; L_FIREWALLD_BEFORE=false; L_USER_CREATED=false
mkdir -p "$RUN_DIR.seed"; echo "WANT=folder $RUN_DIR.seed"
echo "--"; leftovers || true; rm -rf "$RUN_DIR.seed"; echo "--"; leftovers || true
"""
    )
    want, with_seed, without = out.split("--\n")
    assert want.strip().removeprefix("WANT=") in with_seed.splitlines(), out
    assert ".seed" not in without, out


@pytest.mark.parametrize("curl_rc", [0, 28])
def test_a_stalled_image_download_ends_instead_of_holding_the_install(curl_rc):
    out = _run(
        """
curl() { printf 'ARG %s\\n' "$@"; local o; while [ $# -gt 0 ]; do [ "$1" != -o ] || o=$2; shift; done; echo x >"$o"; return "$CURL_RC"; }
sha512sum() { cat >/dev/null; }
CURL_RC=$1; rc=0; (download_image) 2>&1 || rc=$?
echo "RC=$rc"; find "$STATE/image" -type f | sed 's|.*[.]|FILE |'
""",
        str(curl_rc),
    )
    args = [line[4:] for line in out.splitlines() if line.startswith("ARG ")]
    for flag, value in (
        ("--connect-timeout", "30"),
        ("--speed-limit", "1024"),
        ("--speed-time", "60"),
        ("--retry", "3"),
        ("--proto", "=https"),
        ("--proto-redir", "=https"),
    ):
        assert args[args.index(flag) + 1] == value, args
    # No total limit: a slow line that still moves must finish.
    assert "--max-time" not in args and "-m" not in args, args
    if curl_rc:
        assert "RC=1" in out and "could not be downloaded" in out and "FILE" not in out, out
    else:
        assert "RC=0" in out and "FILE qcow2" in out, out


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


@pytest.mark.parametrize(
    ("route", "gw"),
    [
        ("default dev wg0 scope link", None),
        ("default nhid 12 via 192.168.1.1 dev eth0 proto dhcp", "192.168.1.1"),
        ("default via 192.168.1.1 dev eth0", "192.168.1.1"),
    ],
)
def test_the_lan_gateway_target_is_the_address_after_via_or_none(route, gw):
    # A point-to-point default (a full-tunnel VPN, PPPoE) has no gateway. Its
    # device name is no address: the guest's probe fails locally with an error,
    # the proof reads that as an answer and holds the guest down as a leak.
    out = _run(
        """
ROUTE=$1; ss() { :; }
ip() {
  case "$*" in
    "-4 route show default") echo "$ROUTE" ;;
    *) return 1 ;;
  esac
}
probe_targets | grep '^lan-gateway ' || true
""",
        route,
    )
    if gw is None:
        assert out == ""
    else:
        assert out.splitlines() == [f"lan-gateway {gw} {p}" for p in (53, 80, 443)]


@pytest.mark.parametrize("step", ["tap-gateway", "veth", "none"])
def test_net_up_fails_when_any_step_fails_and_the_guard_then_stops(step):
    # The guard calls net_up with errexit off, so the last command's status is
    # not enough: a missing tap gateway must not become the golden copy.
    out = _run(
        """
STEP=$1; CALLS=$(mktemp)
ns_exists() { :; }; sysctl() { :; }; warn() { :; }; host_rules_ensure() { :; }
RUN_DIR=$(mktemp -d); ns_inode() { echo 4026532001; }
ip() { [ "$STEP" = veth ] && [ "$*" = "addr replace 10.213.0.5/30 dev cpvm-host" ] && return 1; [ "$*" != "link show cpvm-ns" ]; }
nsx() { [ "$STEP" = tap-gateway ] && [ "$*" = "ip addr replace 10.213.0.1/30 dev cpvm-tap" ] && return 1; return 0; }
net_up && echo NET=0 || echo NET=1
# The guard: a namespace that is not ready runs net_up, and stops on its failure.
link_unlock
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
ns_exists() { :; }; sysctl() { :; }; ip() { [ "$*" != "link show cpvm-ns" ]; }; nsx() { :; }; host_rules_ensure() { return 1; }
RUN_DIR=$(mktemp -d); ns_inode() { echo 4026532001; }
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
RUN_DIR=$(mktemp -d); echo 1 >"$RUN_DIR/cut.count"; tap_state() { echo up; }
flock() { echo "flock $*" >>"$CALLS"; }
selftest_once() { echo "probes locked=$GUARD_LOCKED" >>"$CALLS"; SELFTEST_LINES=ok; }
if [ "$JSON" = yes ]; then cmd_verify --json >/dev/null; else cmd_verify >/dev/null; fi
cat "$CALLS"
""",
        "yes" if json_out else "no",
    )
    # The guard lock, the proof lock, and a look at the cut count before
    # and after the probes, under tries of the fence lock.
    assert out.splitlines() == ["flock -w 50 9", "flock -w 400 7", "flock -n 8", "probes locked=1", "flock -n 8"]


def test_a_selftest_with_no_live_control_is_not_green():
    rc, lines = _selftest("192.168.1.1 53 blocked\n192.168.1.20 22 blocked\n", "")
    assert rc == 1 and "FAIL  no forbidden target answered from outside the fence" in lines


@pytest.mark.parametrize("stuck", ["none", "disk", "seed"])
def test_remove_keeps_the_disk_path_until_the_disk_is_gone(stuck):
    # A remove that cannot delete the disk must leave a record of where it is,
    # or the next run looks in the default place and calls the host clean. The
    # same for the first-boot disk, which holds the key: remove goes on to its
    # list of what is left and names it, and a second run can finish.
    out = _run(
        """
STUCK=$1
need_root() { :; }; flock() { :; }; guest_pid() { return 1; }; svc_remove() { :; }; guest_stop() { :; }
host_rules_remove() { :; }; ns_exists() { return 1; }; ip() { :; }; pkill() { :; }; has() { return 1; }
is_unraid() { return 1; }; id() { return 1; }; leftovers() { local d; for d in "$STATE" "$RUN_DIR.seed"; do [ -e "$d" ] && echo "folder $d"; done; true; }
BIN=$(mktemp); RUN_DIR=$(mktemp -d)/run
CONF_DIR=$(mktemp -d)/cashpilot-vm; mkdir -p "$CONF_DIR"; CONF=$CONF_DIR/config
DISK=$(mktemp -d)/custom/cashpilot-vm; mkdir -p "$DISK"
printf 'CPVM_HOME=%q\nWORKER_NAME=w\n' "$DISK" >"$CONF"
set_state() { STATE=$CPVM_HOME; }
eval "real_$(declare -f cmd_remove)"
mkdir -p "$RUN_DIR.seed"; echo key >"$RUN_DIR.seed/seed.img"
case "$STUCK" in disk) KEEP=$DISK ;; seed) KEEP=$RUN_DIR.seed ;; *) KEEP= ;; esac
rm() {
  local a args=() rc=0
  for a in "$@"; do if [ -n "$KEEP" ] && [ "$a" = "$KEEP" ]; then rc=1; else args+=("$a"); fi; done
  command rm "${args[@]}" || rc=1
  return "$rc"
}
# Only GNU mv has -T.
mv() { [ "$1" != -fT ] || { shift; set -- -f "$@"; }; command mv "$@"; }
# Not in an && list, which would turn errexit off inside it.
set +e; (set -e; real_cmd_remove --yes) >"$BIN.out" 2>&1; echo "RC=$?"; set -e
[ -n "$KEEP" ] && grep -qxF "  folder $KEEP" "$BIN.out" && echo LISTED || echo NOT-LISTED
[ -f "$CONF.removing" ] && grep -q "$DISK" "$CONF.removing" && echo MARKER || echo NO-MARKER
[ -e "$CONF_DIR" ] && echo CONF_DIR-KEPT || echo CONF_DIR-GONE
# The message says to run the command again, so it must still be there.
[ -e "$BIN" ] && echo BIN-KEPT || echo BIN-GONE
# The retry finds the disk through the marker.
unset -f rm
(real_cmd_remove --yes) >/dev/null 2>&1 && echo RETRY=0 || echo RETRY=1
{ [ -e "$DISK" ] || [ -e "$RUN_DIR.seed" ]; } && echo LEFT || echo GONE
""",
        stuck,
    )
    if stuck == "none":
        assert out.split()[:5] == ["RC=0", "NOT-LISTED", "NO-MARKER", "CONF_DIR-GONE", "BIN-GONE"]
    else:
        assert out.split() == ["RC=1", "LISTED", "MARKER", "CONF_DIR-KEPT", "BIN-KEPT", "RETRY=0", "GONE"]


@needs_flock
def test_the_red_run_voids_the_proof_and_the_guards_ok_before_it_opens_the_fence():
    # While the fence is open, status.json must not show the current gen's
    # green proof and the guard's ok. Under the fence lock the red run takes
    # to open it, gen moves and the guard state and status are rewritten
    # first.
    body = r"""
need_root() { :; }; load_conf() { :; }; guest_pid() { echo 1; }; tap_up() { :; }; save_selftest() { :; }
guard_pass() { GUARD_LOCKED=1; }; echo golden >"$STATE/fence.golden"; ns_fingerprint() { echo golden; }
echo 3 >"$RUN_DIR/gen"; echo 1 >"$RUN_DIR/cut.count"; CALLS=$T/calls
nsx() { echo "open locked=$LINK_LOCKED" >>"$CALLS"; }
iptables() { case "$*" in *" -I "*) echo "open locked=$LINK_LOCKED" >>"$CALLS" ;; esac; }
write_guard_state() { echo "guard $1 locked=$LINK_LOCKED gen=$(gen_read)" >>"$CALLS"; }
write_status() { echo "status locked=$LINK_LOCKED gen=$(gen_read)" >>"$CALLS"; }
# Only the red run's probes, with the fence open, are answered.
N=0
selftest_once() {
  N=$((N + 1)); SELFTEST_LIVE=1 SELFTEST_ANSWERED=1
  if [ "$N" = 1 ]; then SELFTEST_LINES="FAIL lan 192.168.1.1:80 answered the guest (reached)"; else SELFTEST_LINES="ok lan"; fi
}
(cmd_verify --prove-red) >/dev/null 2>&1 || echo FAILED
sed '/^open/q' "$CALLS"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == ["guard failed locked=1 gen=4", "status locked=1 gen=4", "open locked=1"], out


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
echo 1 >"$RUN_DIR/cut.count"
ns_fingerprint() { echo golden; }
flock() { echo "flock $*" >>"$CALLS"; }
guard_pass() { echo "guard_pass locked=$GUARD_LOCKED" >>"$CALLS"; }
selftest_once() {
  echo "probes locked=$GUARD_LOCKED" >>"$CALLS"
  SELFTEST_LINES="FAIL lan 192.168.1.1:80 answered the guest (reached)"; SELFTEST_LIVE=1 SELFTEST_ANSWERED=1
}
(cmd_verify --prove-red) >/dev/null 2>&1; echo "RC=$?" >>"$CALLS"
cat "$CALLS"
"""
    )
    assert out.splitlines() == [
        "flock -w 50 9",
        # A proof that runs now ends first, so nothing probes the open fence.
        "flock -w 400 7",
        # The open is a change of the fence: under the fence lock, let go before the probes.
        "flock -w 30 8",
        # The guard's result, which then says failed.
        "flock -w 2 10",
        "probes locked=1",
        "guard_pass locked=1",
        # The green run looks at the cut count before and after its probes.
        "flock -n 8",
        "probes locked=1",
        "flock -n 8",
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
guard_fail() { echo "fail:$1" >>"$CALLS"; }; guest_cut_now() { echo "cut now" >>"$CALLS"; }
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
        # No tap to read here, so the end of the failed pass cuts once more.
        assert lines[2:] == ["cut now", "RC=1", "RULES-NOT-SAVED", "0"]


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
# Only the stub below exists: a runner with the real legacy or nft tools
# installed would read them too, and as non-root that read fails.
has() { case $1 in iptables-legacy-save | iptables-nft-save) return 1 ;; esac; command -v "$1" >/dev/null 2>&1; }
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


@pytest.mark.parametrize("busy", ["no", "hold", "verify.run"])
def test_nothing_is_asked_of_the_guest_beside_a_red_run_or_a_verify(busy):
    # A red run has the fence open: no probe for the UI then.
    out = _run(
        """
CALLS=$(mktemp); load_conf() { :; }; RUN_DIR=$(mktemp -d); echo yes >"$STATE/provisioned"; tap_up() { :; }
[ "$1" = no ] || run_mark "$RUN_DIR/$1"
guest_ssh() { cat >/dev/null 2>&1 || true; }; push_state_to_guest() { :; }
proof_start() { echo probes >>"$CALLS"; }; log() { :; }
guard_after </dev/null; grep -c probes "$CALLS" || true
""",
        busy,
    )
    assert out.split() == ["1" if busy == "no" else "0"]


@pytest.mark.parametrize(
    ("raw", "trimmed"),
    [("   ", ""), ("\t\n", ""), ("  key-123  ", "key-123"), ("key-123", "key-123"), ("", "")],
)
def test_trim_matches_the_apps_fleet_key_rule(raw, trimmed):
    # A CASHPILOT_API_KEY of spaces must count as unset, so install asks for it.
    assert _run('printf "[%s]" "$(trim "$1")"', raw) == f"[{trimmed}]"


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
    "-4 rule show") printf '%s\n' "0:	from all lookup local" "32766:	from all lookup main" "32767:	from all lookup default" ;;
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
"""
    + _ROOT_PATHS
    + r"""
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
_SEED_BODY = (
    r"""
set -euo pipefail
source "$1"; shift
"""
    + _ROOT_PATHS
    + r"""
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
UI_URL=http://ui.lan:8080; UI_HOST=ui.lan; write_seed 0123456789abcdef0123
"""
)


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
    # On purpose this keeps CPVM-FWD's `-i cpvm-host -j ACCEPT` with no output
    # device and no DNAT drop (server issue 1 in docs/design/secure-linux-vm.md
    # is fixed here only in the namespace): a server's guest must reach its
    # UI, which may sit behind a Docker port on this host (a DNAT out
    # docker0) or on another device than the uplink. Desktop mode, which has
    # no UI, gets item 9's chain.
    assert _bash(_RENDER_BODY, SCRIPT) == (GOLDEN / "server_render.golden").read_text()


@pytest.mark.parametrize("pin", ["as-is", "bumped"])
def test_server_mode_seeds_the_guest_as_before(pin, tmp_path):
    # Captured with _SEED_BODY from scripts/cashpilot-vm at e5555b66, main's
    # last change to it before Desktop mode (2ac5cf98 pins another compose
    # checksum, so it seeds differently): the .env, the override, the
    # tmpfiles entry and the first-boot script of a server-mode guest. The
    # compose checksum is a placeholder there, filled from the script: a
    # release moves the pin in the script alone ("bumped" does what
    # release.yml does), and test_compose_pin_matches_the_worker_compose_file checks the pin.
    script = SCRIPT
    if pin == "bumped":
        script = tmp_path / "cashpilot-vm"
        script.write_text(
            re.sub(
                r"^readonly COMPOSE_SHA256=\w+$", "readonly COMPOSE_SHA256=" + "a" * 64, SCRIPT.read_text(), flags=re.M
            )
        )
    golden = (GOLDEN / "server_seed.golden").read_text()
    assert golden.count("@COMPOSE_SHA256@") == 2
    assert _bash(_SEED_BODY, script) == golden.replace("@COMPOSE_SHA256@", _pin("COMPOSE_SHA256", script))


# ---------------------------------------------------------------------------
# Desktop mode (install --desktop): CashPilot Desktop calls the guest's worker
# directly, and nothing in the guest calls out to this computer.
# ---------------------------------------------------------------------------

_DESKTOP_RENDER = (
    r"""
set -euo pipefail
source "$1"; shift
"""
    + _ROOT_PATHS
    + r"""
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
    assert (
        "-A FORWARD -i cpvm-tap -d 198.51.100.0/24 -m comment --comment cpvm:connected-198.51.100.0/24 -j DROP" in rules
    )
    assert "192.0.2.0/24" not in rules
    # With no path at all, every public route is dropped, the path's one included.
    rules = _render("render_ns_rules", desktop, EXTRA_ROUTES=routes, GUEST_PATH_OUT="fail")
    assert "cpvm:connected-192.0.2.0/24 -j DROP" in rules


_POLICY_STUB = r"""
eval "$(declare -f ip | sed '1s/^ip /stub_ip /')"
ip() {
  case "$*" in
    "-4 rule show") printf '%s\n' "0:	from all lookup local" ${TO_RULE:+"100:	from all to ${TO_PREFIX:-192.0.2.0/24} lookup 100"} "32766:	from all lookup main" "32767:	from all lookup default" ;;
    *) stub_ip "$@" ;;
  esac
}
"""


@pytest.mark.parametrize("desktop", [False, True])
@pytest.mark.parametrize(
    "gw,rule,dropped",
    [("192.168.1.254", True, True), ("192.168.1.1", True, True), ("192.168.1.1", False, False)],
    ids=["second-router", "the-paths-gateway", "no-rule"],
)
def test_a_public_prefix_a_policy_rule_names_is_dropped(desktop, gw, rule, dropped):
    # A rule sends an office's public subnet to a table of its own. Which
    # router that table picks for each address of the prefix cannot be proven
    # from one lookup, so every public prefix a `to` rule names is dropped,
    # even one whose table leads through the path's own gateway. The control:
    # the same route with no rule naming the prefix stays open.
    routes = f"default via {gw} dev eth0 table 100" if rule else f"192.0.2.0/24 via {gw} dev eth0"
    rules = _render(_POLICY_STUB + "render_ns_rules", desktop, EXTRA_ROUTES=routes, TO_RULE="1" if rule else "")
    # What FORWARD does with a new connection into the prefix, by its rules
    # in order: a drop that came after the internet's accept would never act.
    assert _new_connection_verdict(rules, "192.0.2.77") == ("DROP" if dropped else "ACCEPT")
    # The control: a public address outside every drop.
    assert _new_connection_verdict(rules, "8.8.8.8") == "ACCEPT"


@pytest.mark.parametrize("desktop", [False, True])
@pytest.mark.parametrize(
    ("prefix", "dropped"),
    [("192.0.0.0/8", True), ("192.0.0.0/25", False)],
    ids=["starts-in-a-reserved-range", "wholly-reserved"],
)
def test_a_policy_prefix_is_skipped_only_when_a_fence_drop_covers_all_of_it(desktop, prefix, dropped):
    # 192.0.0.0/8 begins inside the reserved 192.0.0.0/24, but almost all of
    # it is public, and a second gateway on the uplink could reach it. Only a
    # prefix that one of the fence's own drops covers whole needs no drop.
    rules = _render(
        _POLICY_STUB + "render_ns_rules",
        desktop,
        EXTRA_ROUTES="default via 192.168.1.254 dev eth0 table 100",
        TO_RULE="1",
        TO_PREFIX=prefix,
    )
    drop = f"-A FORWARD -i cpvm-tap -d {prefix} -m comment --comment cpvm:connected-{prefix} -j DROP"
    assert (drop in rules) is dropped
    # The reserved range itself is dropped either way.
    assert "-d 192.0.0.0/24 -m comment --comment cpvm:ietf -j DROP" in rules


@pytest.mark.parametrize("desktop", [False, True])
@pytest.mark.parametrize(
    "path",
    [
        "1.1.1.1 from 10.213.0.6 via 203.0.113.1 dev eth1",
        "1.1.1.1 from 10.213.0.6 dev eth1",
    ],
    ids=["path-with-gateway", "path-without-gateway"],
)
def test_a_public_subnet_connected_on_the_uplink_is_dropped(desktop, path):
    # A VPS: its public /24 is connected on the device the guest leaves by.
    # The neighbours there are dropped whether or not the path names a gateway
    # (default dev eth0, a point-to-point link), as server mode always did.
    rules = _render("render_ns_rules", desktop, GUEST_PATH_OUT=path)
    assert (
        "-A FORWARD -i cpvm-tap -d 203.0.113.0/24 -m comment --comment cpvm:connected-203.0.113.0/24 -j DROP" in rules
    )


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

    # Our drops stand in mangle as well, ahead of whatever Docker puts on top of
    # filter FORWARD.
    def forward(passed):
        return [
            f"-A CPVM-FWD -i cpvm-host -m conntrack --ctstate DNAT {tag} -j DROP",
            *(
                f"-A CPVM-FWD -d {cidr} -i cpvm-host {tag} -j DROP"
                for cidr in (
                    "0.0.0.0/8",
                    "10.0.0.0/8",
                    "100.64.0.0/10",
                    "127.0.0.0/8",
                    "169.254.0.0/16",
                    "172.16.0.0/12",
                    "192.0.0.0/24",
                    "192.168.0.0/16",
                    "198.18.0.0/15",
                    "224.0.0.0/4",
                    "240.0.0.0/4",
                )
            ),
            f"-A CPVM-FWD -i cpvm-host -o eth0 {tag} -j {passed}",
            f"-A CPVM-FWD -o cpvm-host -m conntrack --ctstate RELATED,ESTABLISHED {tag} -j {passed}",
            f"-A CPVM-FWD -i cpvm-host {tag} -j DROP",
            f"-A CPVM-FWD -o cpvm-host {tag} -j DROP",
        ]

    assert out.splitlines() == [
        "# nat CPVM-POST POSTROUTING",
        f"-A CPVM-POST -s 10.213.0.4/30 -o eth0 {tag} -j MASQUERADE",
        "# mangle CPVM-FWD FORWARD",
        *forward("RETURN"),
        "# filter CPVM-FWD FORWARD",
        *forward("ACCEPT"),
        "# filter CPVM-IN INPUT",
        f"-A CPVM-IN -i cpvm-host -m conntrack --ctstate RELATED,ESTABLISHED {tag} -j ACCEPT",
        f"-A CPVM-IN -i cpvm-host {tag} -j DROP",
    ]
    # A full-tunnel VPN is the path: the guest's traffic goes out the tunnel.
    out = _render(_HOST_CHAINS_BODY, True, GUEST_PATH_OUT="1.1.1.1 from 10.213.0.6 dev wg0 table 51820")
    assert "-A CPVM-FWD -i cpvm-host -o wg0 -m comment --comment cashpilot-vm -j ACCEPT" in out
    # No path: no chain is written, so the guest stays offline.
    out = _render("host_chain_rules filter-CPVM-FWD && echo WROTE || echo REFUSED", True, GUEST_PATH_OUT="fail")
    assert out.strip() == "REFUSED"


def test_desktop_host_forward_drops_private_destinations_after_any_host_rewrite():
    # A stateless rewrite (nft `ip daddr set`, before conntrack) leaves no DNAT
    # state, so only a check of the destination as the host forwards it stops
    # a public address the namespace let through from reaching the LAN. The
    # rule is written in the order `iptables -S` prints it back (-d before -i),
    # or every guard pass would read drift.
    out = _render("host_chain_rules filter-CPVM-FWD", True).splitlines()
    accept = out.index("-A CPVM-FWD -i cpvm-host -o eth0 -m comment --comment cashpilot-vm -j ACCEPT")
    for cidr in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "169.254.0.0/16"):
        rule = f"-A CPVM-FWD -d {cidr} -i cpvm-host -m comment --comment cashpilot-vm -j DROP"
        assert rule in out and out.index(rule) < accept
    # Server mode keeps its byte-identical host chains.
    assert "-d 192.168.0.0/16" not in _render("host_chain_rules filter-CPVM-FWD", False)


def _host_fwd_verdict(chain: list[str], dst: str) -> str:
    """What CPVM-FWD does with a NEW packet from the veth to the uplink whose
    destination a stateless host rewrite set to dst (no DNAT state)."""
    addr = ipaddress.ip_address(dst)
    for rule in chain:
        words = rule.split()
        opts = dict(zip(words[2::2], words[3::2], strict=False))
        if "--ctstate" in opts or opts.get("-i", "cpvm-host") != "cpvm-host" or opts.get("-o", "eth0") != "eth0":
            continue
        if "-d" in opts and addr not in ipaddress.ip_network(opts["-d"]):
            continue
        return opts["-j"]
    return "end of chain"


def test_desktop_host_forward_drops_every_destination_the_namespace_drops():
    # The namespace checks the address the guest sent. A stateless host rule
    # (nft `ip daddr set`) can rewrite an allowed public address, after that
    # check, to a public-numbered LAN on the uplink, to the host itself or to
    # the home's public IP: none is in the fixed private ranges. The host's
    # chain drops the namespace's whole set, taken from the fence in force.
    body = r"""
render_ns_rules >"$STATE/fence.rules"
echo "## ns"; cat "$STATE/fence.rules"
echo "## host"; host_chain_rules filter-CPVM-FWD
"""
    out = _render(body, True)
    ns, host = out.split("## host\n")
    ns_drops = {
        re.search(r"-d (\S+)", r).group(1)
        for r in ns.splitlines()
        if r.startswith("-A FORWARD -i cpvm-tap -d") and r.endswith("-j DROP")
    }
    chain = host.splitlines()
    host_drops = {re.search(r"-d (\S+)", r).group(1) for r in chain if " -d " in r and r.endswith("-j DROP")}
    assert {"203.0.113.0/24", "198.51.100.7/32", "203.0.113.9/32"} <= ns_drops
    assert ns_drops <= host_drops, ns_drops - host_drops
    for dst in ("203.0.113.5", "203.0.113.9", "198.51.100.7", "192.168.1.10"):
        assert _host_fwd_verdict(chain, dst) == "DROP", dst
    # The control: an ordinary internet address still leaves.
    assert _host_fwd_verdict(chain, "1.1.1.1") == "ACCEPT"
    # Written in `iptables -S`'s own order, so a pass that changes nothing
    # writes nothing, and before the uplink's accept.
    accept = chain.index("-A CPVM-FWD -i cpvm-host -o eth0 -m comment --comment cashpilot-vm -j ACCEPT")
    rule = "-A CPVM-FWD -d 198.51.100.7/32 -i cpvm-host -m comment --comment cashpilot-vm -j DROP"
    assert rule in chain and chain.index(rule) < accept


def test_a_desktop_fence_rewrite_puts_the_host_chain_in_again_before_the_link_comes_up():
    # The host's chain carries the fence's destination drops, so a rewrite
    # (a new public IP, a new route) must reach it before the raise: the
    # chain the pass checked first still holds the old set.
    body = (
        _GUARD_DESKTOP
        + r"""
rm -f "$STATE/fence.rules" "$STATE/fence.golden"; path_inputs() { echo p; }
apply_ns_rules() { :; }; ns_base_ok() { :; }; ns_filter_matches() { printf '## iptables\nx\n'; }
ns_fingerprint() { printf '## links\nlo\n## iptables\nx\n'; }
host_rules_ensure() { echo "host chain from $(cat "$STATE/fence.rules" 2>/dev/null || echo nothing)" >>"$CALLS"; }
guard_pass; cat "$CALLS"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out == ["host chain from nothing", "cut", "host chain from rules", "connect"], out


def test_desktop_mode_puts_in_no_port_forward_on_the_host():
    # No CPVM-PRE or CPVM-OUT: a LAN peer that dials this computer's address
    # never reaches the worker. The control: server mode puts in all five.
    body = r"""
CALLS=$(mktemp); sysctl() { echo 1; }; has() { return 1; }; guest_path() { echo "eth0 192.168.1.1"; }; guard_cut() { :; }
iptables() {
  case " $* " in
    *" -D "*) return 1 ;;
    *" -N "*) echo "$*" >>"$CALLS" ;;
    *" -S CPVM-"*) grep -q -- "-N ${*: -1}$" "$CALLS" || return 1 ;;
  esac
  return 0
}
host_rules_ensure; grep -o 'CPVM-[A-Z]*' "$CALLS" | tr '\n' ' '
"""
    assert _render(body, True).split() == ["CPVM-POST", "CPVM-FWD", "CPVM-FWD", "CPVM-IN"]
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
FWD=$2; POLICY=$3; CALLS=$(mktemp); has() { return 1; }; guest_path() { echo "eth0 192.168.1.1"; }; guard_cut() { :; }
# The install's folder, where the ledger's mark goes before the policy changes.
DESKTOP_DIR=$(mktemp -d)
sysctl() { if [ "$*" = "-n net.ipv4.ip_forward" ]; then echo "$FWD"; else echo "sysctl $*" >>"$CALLS"; fi; }
iptables() {
  case " $* " in
    *" -D "*) return 1 ;;
    " -w 10 -S FORWARD ") echo "-P FORWARD $POLICY" ;;
    *" -P "*) echo "iptables $*" >>"$CALLS" ;;
  esac
  return 0
}
host_rules_ensure; echo "SET=$FORWARD_POLICY_SET"; cat "$CALLS"
"""
    out = _bash(_DESKTOP_RENDER + body, SCRIPT, "1" if desktop else "0", "x", forward, policy).splitlines()
    want = ["SET=1", "iptables -w 10 -P FORWARD DROP", "sysctl -qw net.ipv4.ip_forward=1"] if closes else ["SET=0"]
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
    for name, want in (("cashpilot-worker", image), ("cashpilot-socket-proxy", _pin("PROXY_IMAGE").strip('"'))):
        assert override[name]["image"] == want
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


@pytest.mark.parametrize(("pin", "name"), [("WORKER_IMAGE", "worker"), ("PROXY_IMAGE", "socket-proxy")])
def test_the_desktop_images_are_pinned_by_digest(pin, name):
    assert re.fullmatch(rf'"drumsergio/cashpilot-{name}:\d+\.\d+\.\d+@sha256:[0-9a-f]{{64}}"', _pin(pin))


def _desktop(body: str, *args: str, env: dict | None = None, detached: bool = False) -> subprocess.CompletedProcess:
    """Source the script in Desktop mode with every root path under a temp folder."""
    prelude = """
set -euo pipefail
source "$1"; shift
T=$(mktemp -d)
DESKTOP=1; OWNER_UID=$(id -u)
DESKTOP_DIR=$T/desktop; WRAPPER=$T/wrapper; BIN=$T/bin; RUN_DIR=$T/run; STATUS_DIR=$T/status; UNIT_DIR=$T/units
CONF_DIR=$T/conf; CONF=$T/conf/config; NETNS_ETC=$T/netns
STATE=$T/state/cashpilot-vm; mkdir -p "$STATE" "$RUN_DIR"
NET_BASE=10.213.0; derive_net
pgrep() { return 1; }
# A netwatch run publishes its count, as on a running install.
echo "ab 0" >"$RUN_DIR/net.events"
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


@pytest.mark.parametrize(
    ("routes", "want"),
    [
        # tailscale's table 52: throw routes send the lookup on; they take no address.
        ("throw 10.213.0.0/29 table 52 proto static\nthrow 127.0.0.0/8 table 52", "10.213.0"),
        # A multipath route's next hops sit on lines of their own.
        ("192.0.2.0/24 proto static\n\tnexthop via 10.213.0.1 dev eth0 weight 1", "10.213.0"),
        # A blackhole on the guest's /29 takes it like any route.
        ("blackhole 10.213.0.0/29 proto static", "10.214.0"),
        ("unreachable 10.213.0.0/30 table 7", "10.214.0"),
    ],
)
def test_a_typed_route_is_read_by_its_address_not_its_type(routes, want):
    body = 'ip() { [ "$*" = "-4 route show table all" ] && printf "%b\\n" "$ROUTES"; true; }; desktop_pick_net 0; echo "$NET_BASE"'
    proc = _desktop(body, env={"ROUTES": routes})
    assert _ok(proc).split() == [want]
    # Every pass of the guard reads these: no shell error on a type word.
    assert "unbound variable" not in proc.stderr


def test_json_strings_carry_no_raw_control_byte():
    # A guest that owns its worker can put any byte in what it reports.
    out = _run(r"""json_str $'tab\there\nnew\rcr\x01one\x1fus "q" back\\slash'""")
    assert json.loads(out) == 'tab\there\nnewcroneus "q" back\\slash'
    # The control: printable text passes as it is.
    assert json.loads(_run('json_str "ok    gVisor registered (runc runsc)"')) == "ok    gVisor registered (runc runsc)"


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
L_FIREWALLD_BEFORE=false L_USER_CREATED=true L_HOST_FW_STARTED=true
write_install_json
cp "$DESKTOP_DIR/install.json" "$1"; stat -c %a "$DESKTOP_DIR/install.json" 2>/dev/null || stat -f %Lp "$DESKTOP_DIR/install.json"
INSTALL_ID="" NET_BASE="" L_PKGS="" L_USER_CREATED="" L_HOST_FW_STARTED=""
ij_load "$DESKTOP_DIR/install.json"
echo "$INSTALL_ID|$NET_BASE|$L_PKGS|$L_USER_CREATED|$L_IP_FORWARD_WAS|$INSTALL_PHASE|$L_HOST_FW_STARTED"
"""
    out = _ok(_desktop(body, str(tmp_path / "install.json"))).splitlines()
    assert out[0] == "644"
    assert out[1] == "0123456789abcdef0123456789abcdef|10.214.0|qemu-utils mtools|true|0|installing|true"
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
        "host_firewall_started": True,
    }


def test_install_json_writes_numbers_given_with_leading_zeros_as_json_numbers(tmp_path):
    # --cpus 02 passes validation; a 02 in install.json is not JSON, and
    # Desktop could not read the install or its recovery state.
    body = """
mkdir -p "$DESKTOP_DIR"
INSTALL_ID=0123456789abcdef0123456789abcdef OWNER_UID=1000 INSTALL_PHASE=installing INSTALL_STEP=packages
INSTALL_PID=4242 BOOT_ID=b-1 SCRIPT_SHA=abc VM_RAM_MB=02048 VM_CPUS=02 VM_DISK_GB=020 NET_BASE=10.214.0
L_PKG_MANAGER=apt L_PKGS="" L_KMOD="" L_IP_FORWARD_WAS=00 L_FORWARD_POLICY_SET=true
L_FIREWALLD_BEFORE=false L_USER_CREATED=true
write_install_json
cp "$DESKTOP_DIR/install.json" "$1"
"""
    _ok(_desktop(body, str(tmp_path / "install.json")))
    data = json.loads((tmp_path / "install.json").read_text())
    assert (data["ram_mb"], data["cpus"], data["disk_gb"]) == (2048, 2, 20)
    assert data["ledger"]["ip_forward_was"] == 0


@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
def test_install_takes_sizes_with_leading_zeros_as_decimal(tmp_path):
    # 02048 must be 2048 MB everywhere, never octal in the size arithmetic.
    owner = str(os.getuid() or 65534)
    body = (
        _INSTALL_STUBS
        + r"""
check_resources() { echo "sizes $VM_RAM_MB $VM_CPUS $VM_DISK_GB $((VM_RAM_MB + 512))" >>"$LOG"; }
cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes \
  --ram 02048 --cpus 08 --disk 020 >/dev/null
grep '^sizes ' "$LOG"; grep '^VM_' "$CONF"
"""
    )
    out = _ok(_desktop(body, owner, str(SCRIPT), str(tmp_path), detached=True)).splitlines()
    assert out[0] == "sizes 2048 8 20 2560"
    assert {"VM_RAM_MB=2048", "VM_CPUS=8", "VM_DISK_GB=20"} <= {line.replace("'", "") for line in out[1:]}


@needs_flock
def test_the_status_file_is_readable_by_all_under_umask_077():
    # umask 077 makes $RUN_DIR untraversable for Desktop. A status folder left
    # 0700 must be opened up too.
    body = r"""
mkdir -p "$DESKTOP_DIR"; (umask 077; mkdir "$STATUS_DIR")
tap_state() { echo up; }; guest_pid() { echo 1; }; guest_path() { echo "eth0 192.168.1.1"; }
host_addrs() { printf '%s\n' 192.168.1.10 100.101.102.103; }
ip() { echo "default via 192.168.1.1 dev eth0 proto dhcp"; }
write_guard_state ok "drift repaired" "$(status_path_json)"; echo ok >"$RUN_DIR/host_rules"; echo 7 >"$RUN_DIR/gen"
echo "{\"checked_at\": 1, \"gen\": 7, \"ok\": true, \"leak\": false, \"lines\": []}" >"$RUN_DIR/proof.json"; echo "1 7 $(uptime_now)" >"$RUN_DIR/proof.up"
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


@needs_flock
def test_a_status_write_after_the_guard_keeps_the_guards_own_check_time():
    # A proof or Start writes status.json after the guard's pass. Desktop ages
    # the guard's ok by checked_up, so it must stay the time of the check, not
    # of the write: a dead guard's ok goes stale at 150 s.
    body = r"""
tap_state() { echo up; }; guest_pid() { return 1; }; guest_path() { echo "eth0 192.168.1.1"; }; ip() { :; }; host_addrs() { :; }
uptime_now() { echo 100.00; }; write_guard_state ok match "$(status_path_json)"
uptime_now() { echo 220.00; }; write_status
cat "$STATUS_DIR/status.json"
"""
    status = json.loads(_ok(_desktop(body)))
    assert status["guard"]["state"] == "ok"
    assert status["checked_up"] == 100.0


@needs_flock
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
guard_earners() { :; }; guard_guest_internet() { :; }; proof_if_due() { :; }
guard_pass; guard_after
python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["guard"]["state"])' "$STATUS_DIR/status.json" 2>/dev/null || echo none
"""
    out = _ok(_desktop(body, "1" if desktop else "0")).split()
    # Desktop mode writes nothing into the guest; server mode still does.
    assert out == (["failed", "ok"] if desktop else ["none", "PUSHED", "none"])


@needs_flock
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


@needs_flock
def test_stop_lasts_and_start_takes_it_back():
    body = r"""
CALLS=$(mktemp)
systemctl() {
  [ "$*" != "show -p KillMode --value cashpilot-vm.service" ] || { echo control-group; return 0; }
  echo "systemctl $*" >>"$CALLS"
  case "$1" in
    show) echo inactive ;;
    enable) touch "$T/guest-live" ;;
    disable) rm -f "$T/guest-live" ;;
  esac
}
guest_confirmed_running() { [ -e "$T/guest-live" ]; }
nsx() { echo "nsx $*" >>"$CALLS"; }
link_cut() { echo link_cut >>"$CALLS"; }
guard_pass() { echo "guard_pass stopped=$([ -e "$STATE/stopped" ] && echo yes || echo no)" >>"$CALLS"; }
write_status() { echo "write_status stopped=$([ -e "$STATE/stopped" ] && echo yes || echo no)" >>"$CALLS"; }
need_root() { :; }; load_conf() { :; }
(main stop); echo "marker=$([ -e "$STATE/stopped" ] && echo yes || echo no)" >>"$CALLS"
(main start); echo "marker=$([ -e "$STATE/stopped" ] && echo yes || echo no)" >>"$CALLS"
cat "$CALLS"
"""
    # The cut comes before the wait for the guest's shutdown, and the tap goes
    # down before the cut waits for its lock.
    assert _ok(_desktop(body)).splitlines() == [
        "nsx ip link set cpvm-tap down",
        "link_cut",
        "systemctl disable -q --now --no-block cashpilot-vm.service",
        "systemctl show -p ActiveState --value cashpilot-vm.service",
        "write_status stopped=yes",
        "marker=yes",
        # The unit under the fence lock, then the watcher's start after it,
        # under no lock: no pass connects the guest until the watcher counts.
        "systemctl show -p LoadState --value cashpilot-vm.service",
        "systemctl show -p ActiveState --value cashpilot-vm-net.service",
        "systemctl show -p ActiveState --value cashpilot-vm.service",
        "systemctl show -p UnitFileState --value cashpilot-vm.service",
        "systemctl enable -q --now --no-block cashpilot-vm.service",
        "systemctl start cashpilot-vm-netwatch.service",
        "guard_pass stopped=no",
        "write_status stopped=no",
        "marker=no",
    ]


@needs_flock
def test_start_after_a_leak_makes_the_next_proof_due_at_once():
    # The proof that found the leak is of the current gen and failed a moment
    # ago: without a new gen the guard would wait 5 minutes before proving the
    # rules the guest is connected on again.
    body = r"""
systemctl() { :; }; guard_pass() { :; }; write_status() { :; }; need_root() { :; }; load_conf() { :; }
guest_confirmed_running() { return 0; }
echo 3 >"$RUN_DIR/gen"; touch "$STATE/leak"
printf '{"checked_at": %s, "gen": 3, "ok": false, "leak": true, "earners": 0, "lines": []}\n' "$(date +%s)" >"$RUN_DIR/proof.json"
proof_due && echo due || echo wait
main start; proof_due && echo due || echo wait
echo "gen=$(gen_read) leak=$([ -e "$STATE/leak" ] && echo yes || echo no)"
"""
    assert _ok(_desktop(body)).split() == ["wait", "due", "gen=4", "leak=no"]


@pytest.mark.parametrize("step", ["route", "dns", "https", "none"])
def test_the_guests_path_is_checked_before_its_first_boot(step):
    body = r"""
STEP=$1; CALLS=$(mktemp)
guest_path() { [ "$STEP" != route ] && echo "eth0 192.168.1.1"; }
render_ns_rules() { echo rules; }; apply_ns_rules() { echo apply >>"$CALLS"; }; link_cut() { echo cut >>"$CALLS"; }
# The host's NSS asks systemd-resolved first, as Fedora's does.
NSSWITCH_CONF=$T/nsswitch.conf
printf 'passwd: files systemd\nhosts: mymachines resolve [!UNAVAIL=return] files myhostname dns\n' >"$NSSWITCH_CONF"
nsx() {
  echo "nsx $*" >>"$CALLS"
  # What a lookup in the namespace would use for names.
  [ "$1" = getent ] && grep '^hosts:' "$NETNS_ETC/cashpilot-vm/nsswitch.conf" >>"$CALLS"
  case "$1" in getent) [ "$STEP" != dns ] ;; curl) [ "$STEP" != https ] ;; esac
}
desktop_netns_resolv
(desktop_path_check) 2>"$T/err" && echo RC=0 || echo RC=1
cat "$CALLS"; cat "$NETNS_ETC/cashpilot-vm/resolv.conf"; cat "$T/err"
# Only for the check: nothing the guest or the guard runs later sees it.
[ -e "$NETNS_ETC/cashpilot-vm/nsswitch.conf" ] && echo NSSWITCH-STAYED >&2 || true
"""
    proc = _desktop(body, step)
    assert "NSSWITCH-STAYED" not in proc.stderr
    out = _ok(proc)
    lines = [ln for ln in out.splitlines() if not ln.startswith("hosts:")]
    if step != "route":
        # The lookup goes straight to the guest's resolvers, never through
        # the host's systemd-resolved.
        assert "hosts: files dns" in out.splitlines()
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


_KEY = "Abc_def-0123456789Abc_def-0123456789Abc_def"


@pytest.mark.parametrize(
    "content",
    [
        # The Desktop owner owns worker.key: a newline and a curl directive
        # would run as root in curl's config.
        _KEY + '\nurl = "file:///etc/shadow"',
        _KEY + "\n",
        _KEY[:-1],
        _KEY + "A",
        _KEY[:-1] + "=",
    ],
)
def test_root_sends_curl_only_a_key_in_the_installers_format(content):
    body = r"""
mkdir -p "$DESKTOP_DIR"; printf '%s' "$CONTENT" >"$DESKTOP_DIR/worker.key"
curl() { cat >>"$T/curl"; printf '%s' '{"client_id": "c-1", "docker_available": true}'; }
if worker_status_ok; then echo ANSWERS; else echo REFUSED; fi
if [ -e "$T/curl" ]; then echo CURL; cat "$T/curl"; else echo NO-CURL; fi
"""
    proc = _desktop(body, env={"CONTENT": content})
    out = _ok(proc).splitlines()
    assert out == ["REFUSED", "NO-CURL"], out
    assert "worker.key" in proc.stderr
    # The control: the installer's own format reaches curl, on stdin only.
    out = _ok(_desktop(body, env={"CONTENT": _KEY})).splitlines()
    assert out == ["ANSWERS", "CURL", f'header = "Authorization: Bearer {_KEY}"'], out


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
# On disk, as the package database is: install runs pkg_install in a subshell.
echo " curl " >"$T/have"; pkg_present() { [[ "$(cat "$T/have")" == *" $1 "* ]]; }
pkg_install() { echo " curl qemu-utils " >"$T/have"; echo pkg_install >>"$LOG"; }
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
systemctl() { echo "systemctl $*" >>"$LOG"; }
"""


@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
@pytest.mark.parametrize("bin_", ["absent", "folder"])
def test_a_server_install_writes_bin_as_a_file_or_stops(tmp_path, bin_):
    # The guest's units run $BIN. A folder there would take the script inside
    # it and pass, and the units would run nothing: the install stops BEFORE
    # publishing $CONF or writing units, so fixing $BIN lets a retry succeed.
    owner = str(os.getuid() or 65534)
    body = (
        _INSTALL_STUBS
        + r"""
[ "$4" = absent ] || mkdir "$BIN"
resolve_ui() { UI_IP=192.168.1.5; UI_PORT=8080; }; check_net_free() { :; }; pick_host_port() { HOST_PORT=18081; }
ip() {
  case "$*" in
    "-4 -o addr show") echo "2: eth0    inet 192.168.1.10/24 brd 192.168.1.255 scope global eth0" ;;
    "-4 route get 192.168.1.5") echo "192.168.1.5 dev eth0 src 192.168.1.10 uid 0" ;;
    "-4 route show table all") echo "default via 192.168.1.1 dev eth0" ;;
  esac
  true
}
curl() { :; }; install_failed() { :; }
rc=0; ( CASHPILOT_API_KEY=0123456789abcdef0123 cmd_install --ui http://192.168.1.5:8080 --yes >/dev/null 2>"$T/err" ) || rc=$?
echo "rc=$rc"
grep -qx svc_install "$LOG" && echo UNITS-WRITTEN
[ -f "$BIN" ] && [ -x "$BIN" ] && echo BIN-RUNS
[ -e "$CONF" ] && echo CONF-WRITTEN
grep -q "could not write $BIN" "$T/err" && echo SAID-SO
if [ "$4" = folder ]; then
  rmdir "$BIN"
  : >"$LOG"
  rc2=0; ( CASHPILOT_API_KEY=0123456789abcdef0123 cmd_install --ui http://192.168.1.5:8080 --yes >/dev/null 2>"$T/err2" ) || rc2=$?
  grep -qx svc_install "$LOG" && echo RETRY-UNITS
  [ -f "$CONF" ] && [ -f "$BIN" ] && [ -x "$BIN" ] && echo RETRY-OK
fi
true
"""
    )
    out = _ok(_desktop(body, owner, str(SCRIPT), str(tmp_path), bin_, detached=True)).splitlines()
    if bin_ == "absent":
        # The control: the same install gets past $BIN to $CONF and the units.
        assert {"UNITS-WRITTEN", "BIN-RUNS", "CONF-WRITTEN"} <= set(out), out
    else:
        assert out[0] != "rc=0" and "SAID-SO" in out, out
        assert "UNITS-WRITTEN" not in out and "BIN-RUNS" not in out and "CONF-WRITTEN" not in out, out
        assert {"RETRY-UNITS", "RETRY-OK"} <= set(out), out


def test_an_install_without_flock_says_so_before_it_starts():
    # The install lock comes before the package install, so a missing flock
    # must not read as "another install is still running".
    out = _run("""
has() { [ "$1" != flock ]; }
rc=0; (pkg_plan) 2>&1 || rc=$?; echo "RC=$rc"
""")
    assert "util-linux" in out and "RC=1" in out, out


@needs_flock
@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
@pytest.mark.parametrize("lock", ["held", "finished"])
def test_a_second_server_install_changes_nothing(tmp_path, lock):
    # The first-boot disk has one place on the computer, so two installs with
    # different CPVM_HOME folders must not run at once: the second stops at
    # the lock, or finds the first one's config once it has the lock.
    owner = str(os.getuid() or 65534)
    body = (
        _INSTALL_STUBS
        + r"""
resolve_ui() { UI_IP=192.168.1.5; UI_PORT=8080; }; check_net_free() { :; }; pick_host_port() { HOST_PORT=18081; }
ip() {
  case "$*" in
    "-4 -o addr show") echo "2: eth0    inet 192.168.1.10/24 brd 192.168.1.255 scope global eth0" ;;
    "-4 route get 192.168.1.5") echo "192.168.1.5 dev eth0 src 192.168.1.10 uid 0" ;;
    "-4 route show table all") echo "default via 192.168.1.1 dev eth0" ;;
  esac
  true
}
curl() { :; }
if [ "$4" = held ]; then
  exec 5>"$RUN_DIR.install.lock"; flock -n 5
else
  eval "real_$(declare -f install_lock)"; install_lock() { load_conf() { :; }; real_install_lock; }
fi
rc=0; ( CASHPILOT_API_KEY=0123456789abcdef0123 cmd_install --ui http://192.168.1.5:8080 --yes >/dev/null 2>"$T/err" ) || rc=$?
echo "rc=$rc"; cat "$LOG" 2>/dev/null; grep -oE "still running|already installed" "$T/err"
"""
    )
    out = _ok(_desktop(body, owner, str(SCRIPT), str(tmp_path), lock, detached=True)).splitlines()
    assert out == ["rc=1", "still running" if lock == "held" else "already installed"], out


@pytest.mark.parametrize("bin_", ["absent", "folder"])
def test_an_unraid_boot_writes_bin_as_a_file_before_its_hooks_run_it(bin_):
    # Each boot puts $BIN back from the flash copy, then the array hooks and
    # the cron line that run it. Direct writes to temporary destinations and
    # assert both hooks and the cron file exist with expected contents. A folder
    # at $BIN fails before writing any hook or cron file.
    body = r"""
CONF_DIR=$T/conf; mkdir -p "$CONF_DIR"; printf '#!/bin/bash\n' >"$CONF_DIR/cashpilot-vm"
UNRAID_EVENT_DIR=$T/emhttp/event
UNRAID_CRON=$T/cron/cashpilot-vm.cron
[ "$1" = absent ] || mkdir "$BIN"
update_cron() { echo update_cron >>"$T/calls"; }
rc=0; (unraid_boot) 2>"$T/err" || rc=$?
echo "rc=$rc"
[ -f "$BIN" ] && [ -x "$BIN" ] && echo BIN-RUNS
grep -q "could not write $BIN" "$T/err" && echo SAID-SO
if [ -f "$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm" ] && [ -x "$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm" ]; then
  echo "MOUNT_HOOK=$(tr '\n' '|' <"$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm")"
fi
if [ -f "$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm" ] && [ -x "$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm" ]; then
  echo "UNMOUNT_HOOK=$(tr '\n' '|' <"$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm")"
fi
if [ -f "$UNRAID_CRON" ]; then
  echo "CRON_FILE=$(tr '\n' '|' <"$UNRAID_CRON")"
fi
grep -qx update_cron "$T/calls" 2>/dev/null && echo CRON-UPDATED
echo "BIN_PATH=$BIN"
true
"""
    out = _ok(_desktop(body, bin_)).splitlines()
    bin_path = next(ln.split("=", 1)[1] for ln in out if ln.startswith("BIN_PATH="))
    out = [ln for ln in out if not ln.startswith("BIN_PATH=")]
    if bin_ == "absent":
        assert out == [
            "rc=0",
            "BIN-RUNS",
            f"MOUNT_HOOK=#!/bin/bash|{bin_path} start >/dev/null 2>&1 &|",
            f"UNMOUNT_HOOK=#!/bin/bash|{bin_path} stop|",
            f"CRON_FILE=# cashpilot-vm: the Secure VM guard|* * * * * {bin_path} guard >/dev/null 2>&1|",
            "CRON-UPDATED",
        ], out
    else:
        assert out == ["rc=1", "SAID-SO"], out


@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
@pytest.mark.parametrize("first", ["none", "finished", "configured", "removing"])
def test_a_second_desktop_install_checks_again_under_the_install_lock(tmp_path, first):
    # Two installs pass preflight; the first takes the lock, finishes and
    # lets it go before the second takes it. The second must find the first
    # under the lock and change nothing: not its ledger, not its worker key.
    owner = str(os.getuid() or 65534)
    body = (
        _INSTALL_STUBS
        + r"""
FIRST=$4
eval "real_$(declare -f install_lock)"
install_lock() {
  case "$FIRST" in
    finished) mkdir -p "$DESKTOP_DIR"; printf first-key >"$DESKTOP_DIR/worker.key" ;;
    configured) load_conf() { :; } ;;
    removing) mkdir -p "$CONF_DIR"; : >"$CONF.removing" ;;
  esac
  real_install_lock
}
rc=0; ( cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>"$T/err" ) || rc=$?
echo "rc=$rc"; grep -c pkg_install "$LOG" || true
[ -e "$DESKTOP_DIR/install.json" ] && echo LEDGER-WRITTEN
[ -e "$DESKTOP_DIR/worker.key" ] && echo "key=$(cat "$DESKTOP_DIR/worker.key")"
true
"""
    )
    out = _ok(_desktop(body, owner, str(SCRIPT), str(tmp_path), first, detached=True)).splitlines()
    if first == "none":
        assert out[:3] == ["rc=0", "1", "LEDGER-WRITTEN"], out
    elif first == "finished":
        assert out == ["rc=1", "0", "key=first-key"], out
    else:
        assert out == ["rc=1", "0"], out


@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
def test_a_desktop_install_whose_path_check_fails_enables_nothing_for_boot(tmp_path):
    # The path is checked before the guest ever boots. Units enabled before
    # that check would boot a failed install's guest on every restart.
    owner = str(os.getuid() or 65534)
    body = (
        r"""
mkdir -p "$T/units"
eval "$(declare -f svc_install | sed "1s/^svc_install/real_svc_install/")"
"""
        + _INSTALL_STUBS
        + r"""
svc_install() { real_svc_install; }
desktop_path_check() { echo path_check >>"$LOG"; die "blocked"; }
( cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>&1 ) || true
grep path_check "$LOG"; grep '^systemctl enable' "$LOG" || echo NOTHING-ENABLED
"""
    )
    out = _ok(_desktop(body, owner, str(SCRIPT), str(tmp_path), detached=True)).splitlines()
    assert out == ["path_check", "NOTHING-ENABLED"]


@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
@pytest.mark.parametrize("fails", ["pkg_install", "modprobe"])
def test_a_desktop_install_that_fails_mid_package_keeps_what_it_added_in_the_ledger(tmp_path, fails):
    # The package manager added qemu-utils and then failed, or dnf added
    # kernel-modules-extra and a module still would not load. Undo reads the
    # ledger in install.json, so both must be there when install stops.
    owner = str(os.getuid() or 65534)
    body = (
        'eval "orig_$(declare -f netfilter_modules)"\n'
        + _INSTALL_STUBS
        + r"""
FAILS=$4
if [ "$FAILS" = pkg_install ]; then
  pkg_install() { echo " curl qemu-utils " >"$T/have"; die "the package install failed"; }
else
  netfilter_modules() { orig_netfilter_modules; }
  modprobe() { return 1; }; rpm() { [ -e "$T/kmod" ]; }; dnf() { touch "$T/kmod"; }
fi
( cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>&1 ) && echo INSTALLED
cp "$DESKTOP_DIR/install.json" "$3/install.json"
"""
    )
    out = _ok(_desktop(body, owner, str(SCRIPT), str(tmp_path), fails, detached=True)).splitlines()
    assert out == []
    ledger = json.loads((tmp_path / "install.json").read_text())["ledger"]
    assert ledger["pkgs"] == ["qemu-utils"]
    if fails == "modprobe":
        assert ledger["kernel_modules_extra"] == "kernel-modules-extra-x86_64"


@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
@pytest.mark.parametrize("crash", ["pkg_install", "ensure_user", "dnf"])
def test_a_desktop_install_killed_right_after_a_change_has_it_in_the_ledger(tmp_path, crash):
    # The install is killed (SIGKILL, a closed terminal) right after the
    # package manager added a package, useradd made the user or dnf added
    # kernel-modules-extra, before any later write. Undo reads only the
    # ledger, so each must be in it before the change is made.
    owner = str(os.getuid() or 65534)
    body = (
        'eval "orig_$(declare -f netfilter_modules)"\n'
        + _INSTALL_STUBS
        + r"""
CRASH=$4
die_now() { kill -9 "$(cat "$T/pid")"; sleep 5; }
case "$CRASH" in
  pkg_install) pkg_install() { echo " curl qemu-utils " >"$T/have"; die_now; } ;;
  ensure_user) ensure_user() { touch "$T/user"; die_now; } ;;
  dnf)
    netfilter_modules() { orig_netfilter_modules; }
    modprobe() { return 1; }; rpm() { [ -e "$T/kmod" ]; }; dnf() { touch "$T/kmod"; die_now; } ;;
esac
( echo "$BASHPID" >"$T/pid"; cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>&1 ) && echo INSTALLED
cp "$DESKTOP_DIR/install.json" "$3/install.json"
"""
    )
    out = _ok(_desktop(body, owner, str(SCRIPT), str(tmp_path), crash, detached=True)).splitlines()
    assert out == []
    ledger = json.loads((tmp_path / "install.json").read_text())["ledger"]
    if crash == "pkg_install":
        assert ledger["pkgs"] == ["qemu-utils"], ledger
    elif crash == "ensure_user":
        assert ledger["user_created"] is True, ledger
    else:
        assert ledger["kernel_modules_extra"] == "kernel-modules-extra-x86_64", ledger


@pytest.mark.parametrize("gone", ["none", "mtools", "kmod"])
def test_undo_lists_only_the_packages_of_the_ledger_that_are_still_here(gone):
    # The ledger names a change before it is made, so an install killed
    # before the package manager ran names packages it never added. Undo's
    # list of what it keeps, with its commands, names only what is here.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace(
            "write_install_json",
            "L_USER_CREATED=false L_IP_FORWARD_WAS=1 L_PKG_MANAGER=apt "
            'L_PKGS="qemu-utils mtools" L_KMOD=kernel-modules-extra-x86_64; write_install_json',
        )
        + r"""
pkg_present() { [ "$1" != "$GONE" ]; }; rpm() { [ "$GONE" != kmod ]; }
""".replace("$GONE", gone)
    )
    kept = sorted(k["undo"] for k in r["json"]["kept"])
    want = {
        "none": ["sudo apt-get remove qemu-utils mtools", "sudo dnf remove kernel-modules-extra-x86_64"],
        "mtools": ["sudo apt-get remove qemu-utils", "sudo dnf remove kernel-modules-extra-x86_64"],
        "kmod": ["sudo apt-get remove qemu-utils mtools"],
    }[gone]
    assert kept == want, r["json"]


@pytest.mark.parametrize(
    ("status", "present"),
    [
        ("install ok installed", True),
        ("install ok unpacked", True),
        ("install ok half-configured", True),
        ("install reinstreq half-installed", True),
        ("install ok triggers-awaited", True),
        ("install ok triggers-pending", True),
        ("deinstall ok config-files", False),
        ("unknown ok not-installed", False),
        ("", False),
    ],
)
def test_a_debian_package_whose_files_are_on_disk_counts_for_the_ledger(status, present):
    # apt unpacked a package and its configuration failed: its files are on
    # disk, so the failed install's ledger must name it for Undo.
    body = r"""
STATUS=$1; PKG_MANAGER=apt
dpkg-query() { [ -n "$STATUS" ] || return 1; printf '%s' "$STATUS"; }
pkg_present qemu-utils && echo PRESENT || echo ABSENT
"""
    assert _ok(_desktop(body, status)).split() == ["PRESENT" if present else "ABSENT"]


@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
def test_a_desktop_install_runs_without_a_terminal(tmp_path):
    # The exact argv Desktop prints, run with no controlling terminal and
    # stdin from /dev/null: it must never reach a prompt.
    owner = str(os.getuid() or 65534)
    # The real unit writer, into the test's folder, so the boot enable names
    # the units it wrote.
    body = (
        r"""
mkdir -p "$T/units"
eval "$(declare -f svc_install | sed "1s/^svc_install/real_svc_install/")"
"""
        + _INSTALL_STUBS
        + r"""
svc_install() { echo svc_install >>"$LOG"; real_svc_install; }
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
        "systemctl daemon-reload",
        "netns_resolv",
        "net_up",
        "path_check",
        # Enabled for boot only once the path checked out: the network, the
        # guest, the guard's timer and the network watcher.
        "systemctl enable -q cashpilot-vm-net.service cashpilot-vm.service cashpilot-vm-guard.timer"
        " cashpilot-vm-sleep.service"
        " cashpilot-vm-netwatch.service",
        "svc_start",
        "wait tap_up",
        "wait first_boot_over",
        "wait worker_status_ok",
        "wait install_guard_ok",
        # One proof before the install calls itself ready.
        "systemctl start cashpilot-vm-proof.service",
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
        "host_firewall_started": True,
    }
    config = (tmp_path / "config").read_text()
    assert "DESKTOP=1\n" in config and f"OWNER_UID={owner}\n" in config


@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
@pytest.mark.parametrize("case", ["guard-fails", "guard-skipped", "tap-down", "leak", "ok"])
def test_a_desktop_install_is_ready_only_once_the_guard_passed_and_the_proof_found_no_leak(tmp_path, case):
    # The worker answered, and then the guard cut the guest (the network
    # changed, a route overlaps) and kept it cut, or the first proof found a
    # leak and holds the guest down. The install must not say ready, or that
    # Desktop reaches the worker. guard-skipped: the guard lock stayed busy
    # for 50 s, so guard_pass returned 0 without a check, and the pass that
    # held it failed. tap-down: the pass said ok, but the link is down. The
    # control: both pass.
    owner = str(os.getuid() or 65534)
    body = (
        _INSTALL_STUBS
        + r"""
CASE=$4
# One try of each wait: a guard failure that lasts outlives any bounded wait.
wait_for() { local what=$2; shift 2; echo "wait $1" >>"$LOG"; "$@" >/dev/null 2>&1 || die "timed out waiting for $what"; }
tap_up() { [ ! -e "$T/down" ]; }; first_boot_over() { :; }; worker_status_ok() { :; }
tap_state() { if [ -e "$T/down" ]; then echo down; else echo up; fi; }
guard_pass() {
  echo guard_pass >>"$LOG"
  case "$CASE" in
    guard-fails) write_guard_state failed "the route x overlaps"; return 1 ;;
    guard-skipped) write_guard_state failed "the route x overlaps"; return 0 ;;
    tap-down) write_guard_state ok match '{"uplink": "eth0", "gateway": "192.168.1.1", "main_default": null, "addrs": ["192.168.1.10"]}'; touch "$T/down" ;;
    *) write_guard_state ok match '{"uplink": "eth0", "gateway": "192.168.1.1", "main_default": null, "addrs": ["192.168.1.10"]}' ;;
  esac
}
systemctl() {
  echo "systemctl $*" >>"$LOG"
  if [ "$*" = "start cashpilot-vm-proof.service" ] && [ "$CASE" = leak ]; then touch "$STATE/leak"; fi
  return 0
}
rc=0; ( cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes ) >"$T/out" 2>&1 || rc=$?
echo "rc=$rc phase=$(ij_str phase "$DESKTOP_DIR/install.json")"
grep -c 'reaches its worker' "$T/out" || true
"""
    )
    out = _ok(_desktop(body, owner, str(SCRIPT), str(tmp_path), case, detached=True)).splitlines()
    if case == "ok":
        assert out == ["rc=0 phase=ready", "1"]
    else:
        assert out == ["rc=1 phase=installing", "0"]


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
DESKTOP_DIR=$T/desktop; WRAPPER=$T/wrapper; BIN=$T/bin; RUN_DIR=$T/run; STATUS_DIR=$T/status; UNIT_DIR=$T/units
CONF_DIR=$T/conf; CONF=$T/conf/config; NETNS_ETC=$T/netns
need_root() { :; }; flock() { :; }; is_unraid() { return 1; }
call() { echo "$*" >>"$T/calls"; }
systemctl() { call "systemctl $*"; }
guest_pid() { return 1; }; guest_stop() { :; }; pkill() { :; }; pgrep() { return 1; }
# A test that hands remove a made-up PID must never signal that PID on the
# test box: every kill is recorded, none is sent.
kill() { call "kill $*"; }
iptables() { case " $* " in *" -D "* | *" -X "*) return 1 ;; esac; return 0; }
iptables-save() { :; }; ip() { return 1; }; semanage() { :; }
has() { [ "$1" = firewall-cmd ] || [ "$1" = iptables-save ]; }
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
# The ledger's packages are all still here.
pkg_present() { :; }; rpm() { :; }
# A unit that cannot be deleted stays while $T/stuck exists.
svc_remove() { local u; for u in "$T"/units/*; do [ -e "$T/stuck" ] || rm -f "$u"; done; }
"""

# A finished Desktop install: config, install.json with its ledger, the
# disk, the key, a unit, the netns folder, the wrapper and $BIN.
_DESKTOP_INSTALLED = r"""
mkdir -p "$T/units" "$T/conf" "$DESKTOP_DIR" "$NETNS_ETC/cashpilot-vm" "$T/state/cashpilot-vm"
STATE=$T/state/cashpilot-vm
touch "$T/units/cashpilot-vm.service" "$WRAPPER" "$BIN" "$T/user"
printf secret >"$DESKTOP_DIR/worker.key"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=ready INSTALL_STEP=ready
VM_RAM_MB=2048 VM_CPUS=2 VM_DISK_GB=20 NET_BASE=10.213.0 REF=x L_HOST_FW_STARTED=true
write_install_json
CPVM_HOME=$STATE write_conf >"$CONF"
# remove finds the mode by itself
DESKTOP=0 L_PKGS="" L_USER_CREATED="" L_FIREWALLD_BEFORE="" L_IP_FORWARD_WAS="" L_HOST_FW_STARTED=""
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


def test_undo_lowers_the_link_before_it_waits_for_the_guard_lock():
    # A guard pass or red test can hold the guard lock for up to 60 s. Desktop
    # mode has no retire step that needs the link, so it goes down first.
    r = _remove_run(
        _DESKTOP_INSTALLED
        + r"""
nsx() { call "nsx $*"; }
flock() { [ "$1" != -w ] || call "flock $*"; }
"""
    )
    calls = [ln[5:] for ln in r["lines"] if ln.startswith("CALL ")]
    assert calls.index("nsx ip link set cpvm-tap down") < calls.index("flock -w 60 9"), calls


def test_undo_lowers_the_link_first_and_keeps_the_fence_of_a_guest_it_cannot_cut():
    # The guest's unit would not stop and its QEMU is still there, with a
    # link that cannot be read. Undo lowers the link before it waits for any
    # unit, and then needs a proven cut, or no guest at all, before it takes
    # out the host's rules and the namespace. Without one, the fence stays
    # and so do the commands of the next Undo.
    r = _remove_run(
        _DESKTOP_INSTALLED
        + r"""
nsx() { call "nsx $*"; return 1; }
svc_remove() { call svc_remove; }
host_rules_remove() { call host_rules_remove; }
guest_qemu_pids() { echo 4242; }
"""
    )
    lines = r["lines"]
    calls = [ln[5:] for ln in lines if ln.startswith("CALL ")]
    assert "RC=1" in lines, lines
    assert calls.index("nsx ip link set cpvm-tap down") < calls.index("svc_remove"), calls
    assert "host_rules_remove" not in calls, calls
    assert "HAVE wrapper" in lines and "HAVE bin" in lines, lines


@pytest.mark.parametrize("case", ["none", "firewalld-unreadable", "legacy-backend", "folder-stays"])
def test_undo_keeps_its_commands_until_every_cleanup_reads_back(case):
    # firewalld-unreadable: the trusted zone cannot be read, which is no
    # proof the interface left it. legacy-backend: iptables now selects nft,
    # and the rules sit in the legacy tables, which iptables-save does not
    # show. folder-stays: $DESKTOP_DIR, the ledger, could not be deleted.
    # Each leaves something, so the wrapper and $BIN stay for the next Undo.
    r = _remove_run(
        _DESKTOP_INSTALLED
        + r"""
CASE=$1
case "$CASE" in
  firewalld-unreadable)
    eval "stub_$(declare -f firewall-cmd)"
    firewall-cmd() { case "$*" in *--list-interfaces*) return 1 ;; esac; stub_firewall-cmd "$@"; } ;;
  legacy-backend)
    has() { [ "$1" = firewall-cmd ] || [ "$1" = iptables-save ] || [ "$1" = iptables-legacy-save ]; }
    iptables-legacy-save() { printf '%s\n' '*filter' ':CPVM-FWD - [0:0]' COMMIT; } ;;
  folder-stays)
    rm() { [ "$*" != "-rf $DESKTOP_DIR" ] || return 1; command rm "$@"; } ;;
esac
""".replace("CASE=$1", f"CASE={case}")
    )
    lines = r["lines"]
    want = {
        "none": [],
        "firewalld-unreadable": ["firewalld trusted interface (it could not be read)"],
        "legacy-backend": ["host firewall rules"],
        "folder-stays": ["folder <T>/desktop"],
    }[case]
    left = [re.sub(r"^folder /\S+/desktop$", "folder <T>/desktop", item) for item in r["json"]["left"]]
    assert left == want, r["json"]
    if case == "none":
        assert "RC=0" in lines and "HAVE wrapper" not in lines, lines
    else:
        assert "RC=1" in lines and "HAVE wrapper" in lines and "HAVE bin" in lines, lines


def test_undo_of_an_install_that_stopped_before_iptables_was_installed_finishes():
    # Install wrote install.json, then stopped before pkg_install put iptables
    # on the host: no host rule of ours can exist, so Undo must not keep its
    # entry points over a firewall it cannot read.
    r = _remove_run(
        r"""
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=preflight NET_BASE=10.213.0
L_USER_CREATED=false; L_HOST_FW_STARTED=false; write_install_json
DESKTOP=0
# Not installed: has() says so, and the commands fail as missing ones do.
has() { [ "$1" = firewall-cmd ]; }; iptables() { return 127; }; iptables-save() { return 127; }
"""
    )
    lines = r["lines"]
    assert "RC=0" in lines, lines
    assert r["json"]["left"] == []
    assert [ln for ln in lines if ln.startswith("HAVE")] == ["HAVE status/remove.json"]


@pytest.mark.parametrize("ledger", ["none", "unreadable"])
def test_undo_takes_the_short_way_only_for_a_ledger_that_was_never_written(ledger):
    # No config either way. none: the install stopped before its first
    # install.json, and wrote only the wrapper, $BIN and the folder, so
    # those go. unreadable: install.json is there but cannot be read, so the
    # install may have gone much further: a host rule of ours is still
    # loaded. Undo must find it and keep its way back.
    r = _remove_run(
        r"""
mkdir -p "$T/units" "$DESKTOP_DIR"; touch "$WRAPPER" "$BIN"
if [ "$LEDGER" = unreadable ]; then
  printf '{"install_id": "not a ledger' >"$DESKTOP_DIR/install.json"
  iptables-save() { printf '%s\n' '*filter' ':CPVM-FWD - [0:0]' COMMIT; }
fi
""".replace("$LEDGER", ledger)
    )
    lines = r["lines"]
    if ledger == "none":
        assert "RC=0" in lines, lines
        assert [ln for ln in lines if ln.startswith("HAVE")] == ["HAVE status/remove.json"]
    else:
        assert "RC=1" in lines, lines
        assert "host firewall rules" in r["json"]["left"], r["json"]
        assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(lines), lines


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize("case", ["live-guest", "no-guest", "proc-unreadable"])
@pytest.mark.parametrize("started", [False, True])
def test_undo_without_pgrep_keeps_the_fence_even_when_ledger_says_fw_never_started(case, started):
    # Without pgrep (procps), guest_pgrep falls back to scanning /proc/*/cmdline
    # (and /proc/*/status):
    # - live-guest: finds a running guest QEMU even with no qemu.pid -> fence stays
    # - no-guest: confirms no guest is running -> Undo finishes cleanly
    # - proc-unreadable: fails closed -> fence stays, with a message naming procps
    extra = ""
    after = ""
    if case == "live-guest":
        extra = _STAND_IN_QEMU + "Q=$(stand_in)\n"
        after = _STAND_IN_GONE
    elif case == "proc-unreadable":
        extra = 'PROC_DIR="$T/no-proc"\n'
        after = 'grep -q procps "$T/err" && echo "ERR_PROCPS=yes" || echo "ERR_PROCPS=no"\n'
    r = _remove_run(
        r"""
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=packages NET_BASE=10.213.0
L_USER_CREATED=false; L_HOST_FW_STARTED=@STARTED@; write_install_json
DESKTOP=0
# No pgrep: has() says so, and pgrep fails as a missing command does.
has() { [ "$1" = firewall-cmd ] || [ "$1" = iptables-save ]; }; pgrep() { return 127; }
host_rules_remove() { call host_rules_remove; }
""".replace("@STARTED@", "true" if started else "false")
        + extra,
        after=after,
    )
    lines = r["lines"]
    if case == "no-guest":
        assert "RC=0" in lines, lines
        assert [ln for ln in lines if ln.startswith("HAVE")] == ["HAVE status/remove.json"], lines
    elif case == "live-guest":
        assert "RC=1" in lines and "HAVE wrapper" in lines and "HAVE bin" in lines and "HAVE desktop" in lines, lines
        assert "CALL host_rules_remove" not in lines, lines
        assert "a running guest" in r["json"]["left"], r["json"]
    else:
        assert "RC=1" in lines and "HAVE wrapper" in lines and "HAVE bin" in lines and "HAVE desktop" in lines, lines
        assert "CALL host_rules_remove" not in lines, lines
        assert any("procps" in item for item in r["json"]["left"]), r["json"]
        assert "ERR_PROCPS=yes" in lines, lines


def test_undo_without_iptables_after_firewall_setup_started_cannot_verify_and_keeps_its_way_back():
    # The ledger says host firewall setup started, then iptables went away:
    # its kernel rules can still be loaded, and nothing here can read them.
    # Undo must say so and keep the wrapper, $BIN and the folder.
    r = _remove_run(
        r"""
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=path-check NET_BASE=10.213.0
L_USER_CREATED=false; L_HOST_FW_STARTED=true; write_install_json
DESKTOP=0 L_HOST_FW_STARTED=false
has() { [ "$1" = firewall-cmd ]; }; iptables() { return 127; }; iptables-save() { return 127; }
"""
    )
    lines = r["lines"]
    assert "RC=1" in lines, lines
    assert r["json"]["left"] == ["host firewall rules (they could not be read)"]
    assert [ln for ln in lines if ln.startswith("HAVE")] == [
        "HAVE wrapper",
        "HAVE bin",
        "HAVE desktop",
        "HAVE status/remove.json",
    ]


def test_undo_with_a_ledger_that_does_not_say_whether_firewall_setup_started_keeps_its_way_back():
    # A ledger without host_firewall_started (an older install, a hand edit)
    # proves nothing about the host's rules, and with iptables gone nothing
    # can read them. Undo keeps the wrapper, $BIN and the folder, and the
    # ledger it writes back still does not say false.
    r = _remove_run(
        r"""
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=ready INSTALL_STEP=ready NET_BASE=10.213.0
VM_RAM_MB=2048 VM_CPUS=2 VM_DISK_GB=20 L_USER_CREATED=false; L_HOST_FW_STARTED=true; write_install_json
sed -i -e '/"host_firewall_started"/d' -e 's/^\( *"user_created": [a-z]*\),$/\1/' "$DESKTOP_DIR/install.json"
python3 -c 'import json,sys; assert "host_firewall_started" not in json.load(open(sys.argv[1]))["ledger"]' "$DESKTOP_DIR/install.json"
DESKTOP=0 L_HOST_FW_STARTED=false
has() { [ "$1" = firewall-cmd ]; }; iptables() { return 127; }; iptables-save() { return 127; }
""",
        after=r"""
if [ -f "$DESKTOP_DIR/install.json" ]; then
  python3 -c 'import json,sys; print("LEDGER=" + json.dumps(json.load(open(sys.argv[1]))["ledger"].get("host_firewall_started")))' "$DESKTOP_DIR/install.json"
fi
""",
    )
    lines = r["lines"]
    assert "RC=1" in lines, lines
    assert r["json"]["left"] == ["host firewall rules (they could not be read)"]
    assert [ln for ln in lines if ln.startswith("HAVE")] == [
        "HAVE wrapper",
        "HAVE bin",
        "HAVE desktop",
        "HAVE status/remove.json",
    ]
    assert "LEDGER=false" not in lines, lines


@needs_flock
@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
def test_undo_never_takes_a_live_install_for_an_abandoned_one(tmp_path):
    # The install has written its folder, $BIN and the wrapper, and not yet
    # its first install.json. An Undo then (Desktop's button, the wrapper)
    # must not read that as an install that stopped before its ledger, and
    # delete the three under the running install: it changes nothing. The
    # install goes on and finishes. The control for an install that is gone:
    # test_with_no_install_json_remove_deletes_only_what_came_before_it.
    owner = str(os.getuid() or 65534)
    body = (
        _INSTALL_STUBS
        + r"""
need_root() { :; }
mkfifo "$T/paused" "$T/go"; exec 4<>"$T/paused" 5<>"$T/go"
sha256sum() { echo paused >"$T/paused"; read -r -t 30 _ <"$T/go"; command sha256sum "$@"; }
( cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>&1 ) &
I=$!
read -r -t 30 msg <&4; [ "$msg" = paused ]
[ ! -e "$DESKTOP_DIR/install.json" ] && echo "no install.json yet"
rc=0; ( cmd_remove --yes --json ) >/dev/null 2>&1 || rc=$?
echo "remove rc=$rc"
for f in "$WRAPPER" "$BIN" "$DESKTOP_DIR"; do [ -e "$f" ] && echo "HAVE ${f#$T/}"; done
echo go >&5; if wait "$I"; then echo INSTALLED; else echo INSTALL-FAILED; fi
"""
    )
    out = _ok(_desktop(body, owner, str(SCRIPT), str(tmp_path), detached=True)).splitlines()
    assert out == ["no install.json yet", "remove rc=1", "HAVE wrapper", "HAVE bin", "HAVE desktop", "INSTALLED"]


@pytest.mark.skipif(sys.platform != "linux", reason="GNU coreutils (sha256sum, stat -c)")
def test_a_desktop_install_records_firewall_setup_before_its_first_host_rule(tmp_path):
    # Undo trusts a missing iptables only while the ledger proves that host
    # firewall setup never started, so the mark is on disk before net_up puts
    # in the first host rule, and not before.
    owner = str(os.getuid() or 65534)
    body = (
        _INSTALL_STUBS
        + r"""
OUT=$3
pkg_install() { cp "$DESKTOP_DIR/install.json" "$OUT/at-packages.json"; echo " curl qemu-utils " >"$T/have"; }
net_up() { cp "$DESKTOP_DIR/install.json" "$OUT/at-net-up.json"; die "stop here"; }
( cmd_install --desktop --owner "$OWNER" --ref 0123456789abcdef0123456789abcdef01234567 --yes >/dev/null 2>&1 ) || true
"""
    )
    _ok(_desktop(body, owner, str(SCRIPT), str(tmp_path), detached=True))
    before = json.loads((tmp_path / "at-packages.json").read_text())["ledger"]
    at_net_up = json.loads((tmp_path / "at-net-up.json").read_text())["ledger"]
    assert before["host_firewall_started"] is False
    assert at_net_up["host_firewall_started"] is True


@pytest.mark.parametrize("guest", [False, True])
def test_undo_of_an_install_stopped_at_its_packages_reports_no_guest_or_unit(guest):
    # No unit and no guest existed yet, so Undo must not say it removed them.
    # The control: a guest that ran and is gone after the stop is reported.
    r = _remove_run(
        r"""
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=packages NET_BASE=10.213.0
L_USER_CREATED=false; write_install_json
DESKTOP=0
guest_qemu_pids() { [ -e "$T/qemu" ] && echo 4242; true; }; guest_stop() { rm -f "$T/qemu"; }
"""
        + ('touch "$T/qemu"\n' if guest else "")
    )
    removed = r["json"]["removed"]
    assert "RC=0" in r["lines"], r["lines"]
    assert not any("unit" in item for item in removed), removed
    assert ("the guest" in removed) == guest, removed


def test_remove_keeps_the_user_and_firewalld_entry_that_were_there_before():
    r = _remove_run(
        _DESKTOP_INSTALLED.replace(
            "write_install_json",
            'L_USER_CREATED=false L_FIREWALLD_BEFORE=true L_IP_FORWARD_WAS=1; touch "$T/fw"; write_install_json',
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
    for gone in ("the worker key", "netns/cashpilot-vm", "state/cashpilot-vm", "unit cashpilot-vm.service"):
        assert any(gone in item for item in r["json"]["removed"]), gone


_BOTH = "sudo sysctl -w net.ipv4.ip_forward=0 && sudo iptables -P FORWARD ACCEPT"


@pytest.mark.parametrize(
    ("ledger", "undo"),
    [
        ("L_FORWARD_POLICY_SET=true", _BOTH),
        # A run that died just after it closed the policy, before install.json
        # was written again: the mark it made first still says so.
        ('L_FORWARD_POLICY_SET=false; touch "$DESKTOP_DIR/forward_policy_set"', _BOTH),
        # The policy was closed already: forwarding alone.
        ("L_FORWARD_POLICY_SET=false", "sudo sysctl -w net.ipv4.ip_forward=0"),
    ],
    ids=["policy-set", "policy-set-mark-only", "forwarding-only"],
)
def test_remove_undoes_what_its_install_did_and_keeps_forwarding(ledger, undo):
    # Forwarding and the policy DROP go back together or not at all: the
    # policy reopened with forwarding still on makes this computer route
    # for anything on its network.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace(
            "write_install_json",
            f"L_USER_CREATED=true L_FIREWALLD_BEFORE=false L_IP_FORWARD_WAS=0 {ledger}; "
            'L_PKG_MANAGER=apt L_PKGS="qemu-utils mtools"; touch "$T/fw"; write_install_json',
        )
    )
    lines = r["lines"]
    assert "CALL userdel cashpilot-vm" in lines
    assert any("remove-interface=cpvm-host" in ln for ln in lines)
    kept = {k["undo"]: k["what"] for k in r["json"]["kept"]}
    assert set(kept) == {undo, "sudo apt-get remove qemu-utils mtools"}
    if undo == _BOTH:
        assert "together" in kept[undo], kept
    assert r["json"]["left"] == []


def test_a_remove_that_leaves_something_keeps_the_way_back_and_a_second_run_finishes():
    r = _remove_run(
        'touch "$T/stuck"\n'
        + _DESKTOP_INSTALLED.replace(
            "write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json"
        ),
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
    assert not any("unit" in item for item in r["json"]["removed"]), r["json"]["removed"]
    # The disk is gone and no guest runs, so Desktop's gate opens, but the
    # wrapper, $BIN and the folder stay for the next Undo.
    assert "PHASE=removed" in lines
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(lines)
    # The second run has no config, and reads the ledger from install.json:
    # the user that was there before still stays.
    second = json.loads(next(ln[5:] for ln in lines if ln.startswith("OUT2=")))
    assert "RC2=0" in lines and second["left"] == []
    assert "unit cashpilot-vm.service" in second["removed"]
    assert not any(ln.startswith("HAVE2") or ln.startswith("CALL2 userdel") for ln in lines), lines


# 4242 runs QEMU: the guest's own process, not just its name.
_GUEST_QEMU_4242 = (
    'readlink() { if [ "$1" = /proc/4242/exe ]; then echo /usr/bin/qemu-system-x86_64; '
    'else command readlink "$@"; fi; }\n'
    "proc_real_uid() { echo 0; }\n"
)


def test_remove_never_reports_removed_while_a_guest_process_is_left():
    # The disk goes, but a QEMU of the guest still runs: Desktop's gate must
    # stay shut, or the earners start on the host while their VM copies run.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json")
        + "pgrep() { echo 4242; }\n"
        + _GUEST_QEMU_4242
    )
    lines = r["lines"]
    assert "RC=1" in lines
    assert "PHASE=removing" in lines
    assert "a running guest" in r["json"]["left"]
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(lines)
    # Undo tried to stop it, through the stub: 4242 is made up.
    assert "CALL kill 4242" in lines, lines


@pytest.mark.parametrize(
    ("passwd", "getent", "launch_uid", "uid", "want"),
    [
        # The account is in the name service only (LDAP, sssd, systemd's
        # DynamicUser): QEMU's getpwnam found it there, so its QEMU counts.
        ("", "0 cashpilot-vm:x:990:990::/:/bin/false", "", "990", "rc=0 pids=4242"),
        # Another known user's QEMU never counts, from either source.
        ("other:x:991:991::/:/bin/false", "0 cashpilot-vm:x:990:990::/:/bin/false", "", "991", "rc=0 pids="),
        ("cashpilot-vm:x:990:990::/:/bin/false", "2", "", "990", "rc=0 pids=4242"),
        (
            "cashpilot-vm:x:990:990::/:/bin/false\nother:x:991:991::/:/bin/false",
            "2",
            "",
            "991",
            "rc=0 pids=",
        ),
        # Recorded launch UID still matches even if cashpilot-vm's UID changed later.
        ("cashpilot-vm:x:995:995::/:/bin/false", "2", "990", "990", "rc=0 pids=4242"),
        # Recorded launch UID rejects an unrelated UID.
        ("cashpilot-vm:x:995:995::/:/bin/false", "2", "990", "991", "rc=0 pids="),
        # Missing launch UID and unmapped differing UID -> unknown (fail closed), not absent!
        ("cashpilot-vm:x:995:995::/:/bin/false", "2", "", "990", "rc=1 pids="),
        # Account deleted and no launch UID -> orphaned UID is unknown, not absent.
        ("", "2", "", "990", "rc=1 pids="),
        # Corrupt launch UID record -> unknown (fail closed).
        ("cashpilot-vm:x:990:990::/:/bin/false", "2", "not-a-uid", "990", "rc=1 pids="),
        # A name service that does not answer: the list is unknown, not empty.
        ("", "1", "", "990", "rc=1 pids="),
    ],
)
def test_the_guests_user_is_found_where_qemu_found_it(passwd, getent, launch_uid, uid, want):
    out = _run(
        r"""
PASSWD_FILE=$(mktemp); printf '%s\n' "root:x:0:0::/root:/bin/bash" "$1" >"$PASSWD_FILE"
RUN_DIR=$(mktemp -d)
GETENT=$2; LUID=$3; QUID=$4
[ -z "$LUID" ] || printf '%s\n' "$LUID" >"$RUN_DIR/qemu.uid"
getent() { set -- $GETENT; [ "$#" -lt 2 ] || echo "$2"; return "$1"; }
pgrep() { echo 4242; }
readlink() { if [ "$1" = /proc/4242/exe ]; then echo /usr/bin/qemu-system-x86_64; else return 1; fi; }
proc_real_uid() { echo "$QUID"; }
rc=0; pids=$(guest_qemu_pids) || rc=$?; echo "rc=$rc pids=$pids"
""",
        passwd,
        getent,
        launch_uid,
        uid,
    )
    assert out.strip() == want


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_undo_never_reports_removed_while_the_qemu_its_pid_file_names_runs():
    # The process list misses the guest (here: pgrep finds nothing), but the
    # PID file names a QEMU of the guest that is still there, and stays there:
    # Undo must not pass, and its commands stay for the next Undo.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json")
        + _STAND_IN_QEMU
        + r"""
Q=$(stand_in); mkdir -p "$RUN_DIR"; echo "$Q" >"$RUN_DIR/qemu.pid"
""",
        after=r"""
echo "ALIVE=$([ -d "/proc/$Q" ] && echo yes || echo no)"
builtin kill "$Q" 2>/dev/null || true
grep -qx "kill $Q" "$T/calls" && echo KILL-TRIED
""",
    )
    lines = r["lines"]
    assert "RC=1" in lines, lines
    assert "ALIVE=yes" in lines and "KILL-TRIED" in lines, lines
    assert "PHASE=removing" in lines, lines
    assert "a running guest" in r["json"]["left"], r["json"]
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(lines), lines


_STAND_IN_QEMU = r"""
# A live stand-in for the guest's QEMU: a copy of bash under QEMU's name, run
# by the account $PASSWD_FILE gives $SVC_USER, its own command line naming
# the guest. Off the test's output, and each of its sleeps short, so it holds
# nothing open once it is killed. watcher: a program that is no QEMU and
# carries the guest's name, as an admin's `watch pgrep -af` does.
# Both wait (bounded) for the child to exec its target executable and command
# line before returning its PID.
cp "$(command -v bash)" "$T/qemu-system-x86_64"
PASSWD_FILE=$T/passwd; echo "cashpilot-vm:x:$(command id -u):$(command id -g)::/:/bin/false" >"$PASSWD_FILE"
wait_stand_in() {
  local p=$1 exe_pat=$2 cmd_sub=$3 i e="" c=""
  for ((i = 0; i < 200; i++)); do
    e=$(command readlink "/proc/$p/exe" 2>/dev/null || true)
    c=$(command tr '\0' ' ' <"/proc/$p/cmdline" 2>/dev/null || true)
    case "${e##*/}" in
      $exe_pat)
        if [[ "$c" == *"$cmd_sub"* ]]; then return 0; fi
        ;;
    esac
    command sleep 0.02
  done
  printf 'stand-in %s never reached exe=%s cmd=%s (got exe=%s cmd=%s)\n' "$p" "$exe_pat" "$cmd_sub" "$e" "$c" >&2
  return 1
}
stand_in() {
  local p
  "$T/qemu-system-x86_64" -c 'while :; do sleep 0.2; done' qemu-system-x86_64 -name cashpilot-vm,process=cashpilot-vm >/dev/null 2>&1 &
  p=$!
  echo "$p" >>"$T/stand-ins"
  if ! wait_stand_in "$p" 'qemu-*' 'process=cashpilot-vm'; then
    builtin kill -9 "$p" 2>/dev/null || true
    wait "$p" 2>/dev/null || true
    return 1
  fi
  echo "$p"
}
watcher() {
  local p
  bash -c 'while :; do sleep 0.2; done' watch pgrep -af process=cashpilot-vm >/dev/null 2>&1 &
  p=$!
  echo "$p" >>"$T/stand-ins"
  if ! wait_stand_in "$p" 'bash' 'process=cashpilot-vm'; then
    builtin kill -9 "$p" 2>/dev/null || true
    wait "$p" 2>/dev/null || true
    return 1
  fi
  echo "$p"
}
"""

_STAND_IN_GONE = r"""
echo "STAND-INS $(tr '\n' ' ' <"$T/stand-ins" 2>/dev/null)"
for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill "$q" 2>/dev/null || true; done
"""


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize(
    ("before", "when"),
    [("absent", "stop"), ("stale", "stop"), ("absent", "after-the-cut"), ("live", "stop-names-a-gone-one")],
)
def test_undo_reads_the_pid_file_again_once_the_guest_stopped(before, when):
    # The PID file names no live QEMU when Undo begins: none yet, or an old
    # one. The guest's QEMU starts again during the stop, or writes its file
    # late, once the fence check passed, and the file names it then. Undo
    # must find it before it deletes the run folder, and refuse. live: the
    # QEMU the file named first runs on, while the stop rewrites the file
    # with a PID that is gone. Undo must still go by the first one.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json")
        + _STAND_IN_QEMU
        + {
            "absent": "",
            "stale": 'mkdir -p "$RUN_DIR"; echo 999999999 >"$RUN_DIR/qemu.pid"\n',
            "live": 'mkdir -p "$RUN_DIR"; stand_in >"$RUN_DIR/qemu.pid"\n',
        }[before]
        + {
            "stop": 'guest_stop() { mkdir -p "$RUN_DIR"; stand_in >"$RUN_DIR/qemu.pid"; }\n',
            "after-the-cut": 'host_rules_remove() { mkdir -p "$RUN_DIR"; stand_in >"$RUN_DIR/qemu.pid"; }\n',
            "stop-names-a-gone-one": 'guest_stop() { echo 999999999 >"$RUN_DIR/qemu.pid"; }\n',
        }[when],
        after=_STAND_IN_GONE,
    )
    lines = r["lines"]
    assert "RC=1" in lines, lines
    assert "PHASE=removing" in lines, lines
    assert "a running guest" in r["json"]["left"], r["json"]
    if when != "after-the-cut":
        assert "the guest" not in r["json"]["removed"], r["json"]
        # Undo's kill reaches every QEMU the file named before it.
        qemus = next(ln for ln in lines if ln.startswith("STAND-INS")).split()[1:]
        assert qemus, lines
        assert all(f"CALL kill {q}" in lines for q in qemus), lines
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(lines), lines


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize("pidfile_qemu", ["stays", "stops"])
def test_undo_reports_the_guest_removed_only_when_its_pid_file_qemu_is_gone_too(pidfile_qemu):
    # stays: the process list's QEMU (4242) goes with the stop, the one the
    # PID file names does not. "the guest" must not be in removed while
    # left says a running guest. stops: only the PID file knew the guest,
    # and it went with the stop: then it is reported removed.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json")
        + _STAND_IN_QEMU
        + r"""
mkdir -p "$RUN_DIR"; Q=$(stand_in); echo "$Q" >"$RUN_DIR/qemu.pid"
"""
        + (
            r"""
pgrep() { [ -e "$T/stopped" ] || echo 4242; }
proc_real_uid() { echo 0; }
readlink() { if [ "$1" = /proc/4242/exe ]; then echo /usr/bin/qemu-system-x86_64; else command readlink "$@"; fi; }
guest_stop() { touch "$T/stopped"; }
"""
            if pidfile_qemu == "stays"
            else r"""
guest_stop() { builtin kill "$Q"; wait "$Q" 2>/dev/null || true; }
"""
        ),
        after=_STAND_IN_GONE,
    )
    lines, result = r["lines"], r["json"]
    if pidfile_qemu == "stays":
        assert "RC=1" in lines, lines
        assert "a running guest" in result["left"], result
        assert "the guest" not in result["removed"], result
    else:
        assert "RC=0" in lines, lines
        assert "the guest" in result["removed"], result


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_undo_counts_a_qemu_that_wrote_its_pid_file_while_undo_waited_for_the_fence_lock():
    # The guest's QEMU starts again while Undo waits for the fence lock, after
    # Undo last read the PID file, and the guest's link cannot be proven cut.
    # Undo must read the file again under the lock and keep the whole fence.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json")
        + _STAND_IN_QEMU
        + r"""
eval "orig_$(declare -f link_lock)"
link_lock() {
  if [ "${FUNCNAME[1]}" = cmd_remove ] && [ ! -e "$T/late" ]; then
    touch "$T/late"; mkdir -p "$RUN_DIR"; stand_in >"$RUN_DIR/qemu.pid"
  fi
  orig_link_lock "$@"
}
link_cut() { call "link_cut"; return 1; }
host_rules_remove() { call "host_rules_remove $*"; }
""",
        after=_STAND_IN_GONE,
    )
    lines, result = r["lines"], r["json"]
    assert "RC=1" in lines, lines
    assert "CALL link_cut" in lines, lines
    assert not any(ln.startswith("CALL host_rules_remove") for ln in lines), lines
    assert "the guest (it could not be cut off, so its fence stays)" in result["left"], result
    assert "HAVE netns/cashpilot-vm" in lines, lines


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_undo_neither_kills_nor_waits_on_a_pid_file_pid_that_no_qemu_holds():
    # The PID file names a PID that is now an admin's `watch pgrep -af
    # process=cashpilot-vm`: its command line names the guest, its program
    # is no QEMU. Undo must not kill it, and must finish.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json")
        + _STAND_IN_QEMU
        + 'mkdir -p "$RUN_DIR"; W=$(watcher); echo "$W" >"$RUN_DIR/qemu.pid"; echo "WATCHER=$W"\n',
        after=_STAND_IN_GONE,
    )
    lines, result = r["lines"], r["json"]
    w = next(ln for ln in lines if ln.startswith("WATCHER=")).split("=")[1]
    assert f"CALL kill {w}" not in lines, lines
    assert "RC=0" in lines, lines
    assert result["left"] == [], result


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize("blind", ["exe", "status", "cmdline", "getent"])
def test_undo_does_not_kill_an_unconfirmed_pid_file_process(blind):
    # A PID in qemu.pid whose identity cannot be confirmed (guest_qemu_proc
    # returns 2, or cmdline cannot be read) must NEVER be signalled, yet Undo
    # must still treat it as possibly running: refuse to finish and never
    # report the guest removed.
    blind_stub = {
        "exe": 'readlink() { if [ "$1" = "/proc/$Q/exe" ]; then return 1; else command readlink "$@"; fi; }\n',
        "status": "proc_real_uid() { return 1; }\n",
        "cmdline": r"""tr() { if [ "$1" = '\0' ]; then return 1; else command tr "$@"; fi; }""" + "\n",
        "getent": "proc_real_uid() { echo 9999; }; PASSWD_FILE=/dev/null; getent() { return 1; }\n",
    }[blind]
    r = _remove_run(
        _DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json")
        + _STAND_IN_QEMU
        + 'mkdir -p "$RUN_DIR"; Q=$(stand_in); echo "$Q" >"$RUN_DIR/qemu.pid"; echo "QPID=$Q"\n'
        + blind_stub,
        after=_STAND_IN_GONE,
    )
    lines, result = r["lines"], r["json"]
    q = next(ln for ln in lines if ln.startswith("QPID=")).split("=")[1]
    assert f"CALL kill {q}" not in lines, lines
    assert "RC=1" in lines, lines
    assert "a running guest" in result["left"], result
    assert "the guest" not in result["removed"], result
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(lines), lines


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize("kind", ["watcher", "qemu"])
def test_real_guest_stop_skips_watcher_and_stops_stand_in_qemu(kind):
    # Exercise the real guest_stop / guest_pid path (not _REMOVE_STUBS's
    # stubs). A watcher whose PID is in qemu.pid must neither be waited on nor
    # signalled, and stays alive. A real stand-in QEMU must still be stopped.
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + 'call() { echo "$*" >>"$T/calls"; }\n'
        + 'eval "guard_$(declare -f kill)"\n'
        + 'kill() { call "kill $*"; guard_kill "$@"; }\n'
        + 'guest_ssh() { call "guest_ssh $*"; return 1; }\n'
        + 'sleep() { call "sleep $*"; command sleep 0.01; }\n'
        + _STAND_IN_QEMU
        + (
            'P=$(watcher); echo "$P" >"$RUN_DIR/qemu.pid"\n'
            if kind == "watcher"
            else 'P=$(stand_in); echo "$P" >"$RUN_DIR/qemu.pid"\n'
        )
        + 'echo "TARGET=$P"\n'
        + "guest_stop\n"
        + 'if guard_kill -0 "$P" 2>/dev/null; then echo ALIVE=yes; else echo ALIVE=no; fi\n'
        + '[ ! -f "$T/calls" ] || sed "s/^/CALL /" "$T/calls"\n'
    )
    out = _ok(_desktop(body))
    lines = out.splitlines()
    p = next(ln for ln in lines if ln.startswith("TARGET=")).split("=")[1]
    calls = [ln[5:] for ln in lines if ln.startswith("CALL ")]
    if kind == "watcher":
        assert "ALIVE=yes" in lines, lines
        assert not any(c.startswith("kill ") for c in calls), calls
        assert not any(c.startswith("sleep ") for c in calls), calls
        assert not any(c.startswith("guest_ssh ") for c in calls), calls
    else:
        assert "ALIVE=no" in lines, lines
        assert any(c == f"kill {p}" for c in calls), calls


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize(
    "case", ["replaced-during-wait", "replaced-at-term", "cant-tell-at-term", "cant-tell-at-kill9"]
)
def test_real_guest_stop_rechecks_pid_before_signalling(case):
    # Exercise the real guest_stop (not _REMOVE_STUBS). A PID that starts as
    # our QEMU and is replaced (answers 1) or becomes unreadable (answers 2)
    # during the wait or right before TERM / KILL must never be signalled.
    if case in ("replaced-during-wait", "replaced-at-term"):
        launch = (
            '"$T/qemu-system-x86_64" -c '
            '\'while [ ! -e "$1" ]; do command sleep 0.02; done; exec bash -c "while :; do sleep 0.2; done"\' '
            'qemu-system-x86_64 "$T/morph" -name cashpilot-vm,process=cashpilot-vm >/dev/null 2>&1 &\n'
            'P=$!; echo "$P" >>"$T/stand-ins"; wait_stand_in "$P" \'qemu-*\' \'process=cashpilot-vm\'; echo "$P" >"$RUN_DIR/qemu.pid"\n'
        )
        trigger_at = 1 if case == "replaced-during-wait" else 60
        trigger_action = (
            'touch "$T/morph"\n'
            "    for _ in $(seq 100); do\n"
            '      e=$(command readlink "/proc/$P/exe" 2>/dev/null || true)\n'
            '      case "${e##*/}" in qemu-* | .qemu-*) command sleep 0.02 ;; *) break ;; esac\n'
            "    done\n"
        )
    elif case == "cant-tell-at-term":
        launch = 'P=$(stand_in); echo "$P" >"$RUN_DIR/qemu.pid"\n'
        trigger_at = 60
        trigger_action = 'touch "$T/blind"\n'
    else:
        launch = (
            '"$T/qemu-system-x86_64" -c '
            "'trap \"\" TERM; while :; do command sleep 0.2; done' "
            "qemu-system-x86_64 -name cashpilot-vm,process=cashpilot-vm >/dev/null 2>&1 &\n"
            'P=$!; echo "$P" >>"$T/stand-ins"; wait_stand_in "$P" \'qemu-*\' \'process=cashpilot-vm\'; echo "$P" >"$RUN_DIR/qemu.pid"\n'
        )
        trigger_at = 70
        trigger_action = 'touch "$T/blind"\n'

    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + 'call() { echo "$*" >>"$T/calls"; }\n'
        + 'eval "guard_$(declare -f kill)"\n'
        + 'kill() { call "kill $*"; guard_kill "$@"; }\n'
        + 'guest_ssh() { call "guest_ssh $*"; return 1; }\n'
        + 'readlink() { if [ -e "$T/blind" ] && [ "$1" = "/proc/$P/exe" ]; then return 1; else command readlink "$@"; fi; }\n'
        + "SLEEPS=0\n"
        + "sleep() {\n"
        + '  call "sleep $*"\n'
        + "  SLEEPS=$((SLEEPS + 1))\n"
        + f'  if [ "$SLEEPS" = {trigger_at} ]; then\n'
        + f"    {trigger_action}"
        + "  fi\n"
        + "}\n"
        + _STAND_IN_QEMU
        + launch
        + 'echo "TARGET=$P"\n'
        + 'rc=0; guest_stop || rc=$?; echo "STOP_RC=$rc"\n'
        + 'if guard_kill -0 "$P" 2>/dev/null; then echo ALIVE=yes; else echo ALIVE=no; fi\n'
        + '[ ! -f "$T/calls" ] || sed "s/^/CALL /" "$T/calls"\n'
    )
    out = _ok(_desktop(body))
    lines = out.splitlines()
    p = next(ln for ln in lines if ln.startswith("TARGET=")).split("=")[1]
    calls = [ln[5:] for ln in lines if ln.startswith("CALL ")]
    sleeps = [c for c in calls if c.startswith("sleep ")]
    assert "ALIVE=yes" in lines, lines
    if case == "replaced-during-wait":
        assert "STOP_RC=0" in lines, lines
        assert not any(c.startswith("kill ") for c in calls), calls
        assert len(sleeps) < 60, f"wait should stop once PID is no longer ours, got {len(sleeps)} sleeps"
    elif case == "replaced-at-term":
        assert "STOP_RC=0" in lines, lines
        assert not any(c.startswith("kill ") for c in calls), calls
    elif case == "cant-tell-at-term":
        assert "STOP_RC=2" in lines, lines
        assert not any(c.startswith("kill ") for c in calls), calls
    else:
        assert "STOP_RC=2" in lines, lines
        assert any(c == f"kill {p}" for c in calls), calls
        assert not any(c.startswith("kill -9") for c in calls), calls


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize("state", ["running", "stopped", "unknown", "unreadable-pid-file"])
def test_status_reports_unknown_when_guest_identity_cannot_be_confirmed(state):
    # 0 -> running, 1 -> stopped, 2 -> unknown in both status.json and
    # cashpilot-vm status (text and --json). An unconfirmed QEMU PID must
    # never be reported as "stopped".
    setup = {
        "running": 'P=$(stand_in); echo "$P" >"$RUN_DIR/qemu.pid"\n',
        "stopped": 'rm -f "$RUN_DIR/qemu.pid"\n',
        "unknown": (
            'P=$(stand_in); echo "$P" >"$RUN_DIR/qemu.pid"\n'
            'readlink() { if [ "$1" = "/proc/$P/exe" ]; then return 1; else command readlink "$@"; fi; }\n'
        ),
        # A PID file that is there but cannot be read (status runs without root).
        "unreadable-pid-file": (
            'P=$(stand_in); echo "$P" >"$RUN_DIR/qemu.pid"\n'
            'cat() { if [ "$1" = "$RUN_DIR/qemu.pid" ]; then return 1; else command cat "$@"; fi; }\n'
        ),
    }[state]
    want = "unknown" if state == "unreadable-pid-file" else state
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + "load_conf() { :; }; tap_state() { echo down; }; tap_up() { return 1; }\n"
        + "guest_path() { return 1; }; ip() { :; }; host_addrs() { :; }\n"
        + "WORKER_NAME=w HOST_WORKER=hw VM_RAM_MB=2048 OWNER_UID=1000\n"
        + _STAND_IN_QEMU
        + setup
        + 'echo "===STATUS_JSON==="\n'
        + 'status_json down "$(guest_word)"\n'
        + 'echo "===CLI_JSON==="\n'
        + "cmd_status --json\n"
        + 'echo "===CLI_TEXT==="\n'
        + "cmd_status\n"
    )
    out = _ok(_desktop(body))
    _, rest = out.split("===STATUS_JSON===\n", 1)
    sj_raw, rest = rest.split("===CLI_JSON===\n", 1)
    cj_raw, text_raw = rest.split("===CLI_TEXT===\n", 1)
    sj = json.loads(sj_raw)
    cj = json.loads(cj_raw)
    assert sj["guest"] == want, sj
    assert cj["guest"] == want, cj
    if want == "running":
        assert isinstance(cj["rss_mb"], int), cj
    else:
        assert cj["rss_mb"] is None, cj
    assert any(ln.startswith(f"  guest:  {want}") for ln in text_raw.splitlines()), text_raw


def test_remove_does_not_take_a_process_that_only_names_the_guest_for_a_running_guest():
    # The guest is gone. 5151 is an admin's `watch pgrep -af process=cashpilot-vm`:
    # its command line matches, its program is not QEMU. Undo must still
    # reach removed and finish, not report a running guest forever.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json")
        + "pgrep() { echo 5151; }\n"
        + 'readlink() { if [ "$1" = /proc/5151/exe ]; then echo /usr/bin/watch; else command readlink "$@"; fi; }\n'
    )
    assert "RC=0" in r["lines"], r["lines"]
    assert r["json"]["left"] == [], r["json"]
    assert "HAVE desktop" not in r["lines"]


def test_remove_kills_only_the_guests_qemu_never_a_command_that_names_it():
    # 4242 is the guest's QEMU; 5151 is an admin's `watch pgrep -af
    # process=cashpilot-vm`. Undo stops the guest, and leaves the admin's
    # command alone: no kill of 5151, and no pkill by the guest's name.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json")
        + r"""
pgrep() { [ -e "$T/qemu-gone" ] || echo 4242; echo 5151; }
proc_real_uid() { echo 0; } # the stand-in QEMU is root's
readlink() {
  case "$1" in
    /proc/4242/exe) echo /usr/bin/qemu-system-x86_64 ;; /proc/5151/exe) echo /usr/bin/watch ;;
    *) command readlink "$@" ;;
  esac
}
kill() { call "kill $*"; case " $* " in *" 4242 "*) touch "$T/qemu-gone" ;; esac; }
pkill() { call "pkill $*"; }
"""
    )
    calls = [ln[5:] for ln in r["lines"] if ln.startswith("CALL ")]
    assert any(c.startswith("kill") and "4242" in c for c in calls), calls
    assert not any("5151" in c or c.startswith("pkill") for c in calls), calls


@pytest.mark.parametrize(
    ("exe", "counted"),
    [
        ("/usr/bin/qemu-system-x86_64", True),
        ("/usr/libexec/qemu-kvm", True),
        ("/nix/store/0abc-qemu-9.2.0/bin/.qemu-system-x86_64-wrapped", True),
        ("/usr/bin/qemu-system-x86_64 (deleted)", True),
        ("/usr/bin/watch", False),
        ("/usr/bin/ip", False),
    ],
)
def test_the_guests_qemu_is_found_under_a_wrapped_program_name(exe, counted):
    # NixOS runs QEMU as .qemu-system-x86_64-wrapped. A guest the list misses
    # reads as gone: remove would take the fence down around a running guest.
    out = _run(
        """
EXE=$1
pgrep() { echo 4242; }
proc_real_uid() { echo 0; } # the stand-in QEMU is root's
readlink() { if [ "$1" = /proc/4242/exe ]; then echo "$EXE"; else return 1; fi; }
echo "pids=$(guest_qemu_pids)"
""",
        exe,
    )
    assert out.strip() == ("pids=4242" if counted else "pids=")


@pytest.mark.parametrize("fw", [True, False])
def test_remove_reports_only_what_was_there_to_take_out(fw):
    # No firewalld entry and no host chain: neither is reported as removed.
    # The control (fw): both were there, and both are reported.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace(
            "write_install_json",
            ('touch "$T/fw"; ' if fw else "")
            + "L_USER_CREATED=false L_FIREWALLD_BEFORE=false L_IP_FORWARD_WAS=1; write_install_json",
        )
        + ("" if fw else 'iptables() { case " $* " in *" -S "* | *" -D "* | *" -X "*) return 1 ;; esac; return 0; }\n')
    )
    removed = r["json"]["removed"]
    assert ("firewalld trusted interface cpvm-host" in removed) is fw
    assert ("host firewall rules" in removed) is fw


@pytest.mark.parametrize("stays", ["none", "firewalld", "user"])
def test_undo_reports_the_trusted_zone_entry_and_the_user_removed_only_once_they_are_gone(stays):
    # firewalld refuses to take the interface out of the trusted zone, or
    # userdel fails: each was there before, but is not gone now. Undo must
    # list it as left, never as removed too. The control (none): both go.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace(
            "write_install_json",
            'touch "$T/fw"; L_USER_CREATED=true L_FIREWALLD_BEFORE=false L_IP_FORWARD_WAS=1; write_install_json',
        )
        + r"""
STAYS=%s
if [ "$STAYS" = firewalld ]; then
  eval "stub_$(declare -f firewall-cmd)"
  firewall-cmd() { case "$*" in *--remove-interface*) call "firewall-cmd $*"; return 1 ;; esac; stub_firewall-cmd "$@"; }
fi
if [ "$STAYS" = user ]; then userdel() { call "userdel $*"; return 1; }; fi
""".replace("STAYS=%s", f"STAYS={stays}")
    )
    removed, left = r["json"]["removed"], r["json"]["left"]
    fw, user = "firewalld trusted interface cpvm-host", "user cashpilot-vm"
    assert (fw in removed) is (stays != "firewalld"), r["json"]
    assert (user in removed) is (stays != "user"), r["json"]
    assert ("firewalld trusted interface" in left) is (stays == "firewalld"), r["json"]
    assert (user in left) is (stays == "user"), r["json"]


@pytest.mark.parametrize("save", ["still-there", "unreadable"])
def test_remove_reports_host_rules_removed_only_once_they_read_back_gone(save):
    # The chains were there, and deleting them failed (the xtables lock timed
    # out, another tool holds a reference to them). Or the firewall cannot be
    # read back. Neither is removed: the rules go to left alone, and the
    # entry points of the next Undo stay. The control, rules that read back
    # gone: test_remove_reports_only_what_was_there_to_take_out.
    r = _remove_run(
        _DESKTOP_INSTALLED.replace(
            "write_install_json", "L_USER_CREATED=false L_FIREWALLD_BEFORE=false L_IP_FORWARD_WAS=1; write_install_json"
        )
        + 'iptables-save() { [ "$SAVE" = still-there ] || return 1; printf "%s\\n" "*filter" ":CPVM-FWD - [0:0]" "COMMIT"; }\n',
        SAVE=save,
    )
    removed, left = r["json"]["removed"], r["json"]["left"]
    assert not any("host firewall rules" in item for item in removed), removed
    want = "host firewall rules" if save == "still-there" else "host firewall rules (they could not be read)"
    assert want in left, left
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(r["lines"])


def test_an_earlier_removes_result_is_gone_before_this_run_can_stop():
    # The second Undo dies on the guard's lock: Desktop must not read the
    # first run's remove.json as this run's.
    body = r"""
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"; source "$T/stubs.sh"
mkdir -p "$STATUS_DIR" "$DESKTOP_DIR"; echo '{"removed": [], "kept": [], "left": ["unit x"]}' >"$STATUS_DIR/remove.json"
flock() { [ "${*: -1}" = 9 ] && return 1; return 0; }
rc=0; (cmd_remove --yes --json) >/dev/null 2>&1 || rc=$?
echo "RC=$rc"; [ -e "$STATUS_DIR/remove.json" ] && echo STALE-RESULT || echo NO-RESULT
"""
    assert _ok(_desktop(body, env={"REMOVE_STUBS": _REMOVE_STUBS})).split() == ["RC=1", "NO-RESULT"]


def test_a_server_remove_refuses_json_it_would_never_print():
    body = r"""
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"; source "$T/stubs.sh"
mkdir -p "$T/units" "$T/conf" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$BIN" "$T/user"
DESKTOP=0; CPVM_HOME=$STATE WORKER_NAME=w write_conf >"$CONF"
rc=0; (cmd_remove --yes --json) >"$T/out" 2>"$T/err" || rc=$?
echo "RC=$rc"; [ -e "$CONF" ] && echo STILL-INSTALLED; grep -c 'Desktop mode' "$T/err"
"""
    assert _ok(_desktop(body, env={"REMOVE_STUBS": _REMOVE_STUBS})).split() == ["RC=1", "STILL-INSTALLED", "1"]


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


@pytest.mark.skipif(sys.platform != "linux", reason="the stand-in for $BIN needs bash 4 at /usr/bin/env bash")
@pytest.mark.skipif(hasattr(os, "geteuid") and os.geteuid() == 0, reason="root deletes from a folder it cannot write")
@pytest.mark.parametrize("stuck", ["none", "wrapper", "bin", "folder"])
def test_undo_through_the_wrapper_never_keeps_the_wrapper_or_bin_without_the_other(stuck):
    # Desktop runs `sh $WRAPPER remove`. The wrapper, $BIN and the folder sit
    # in folders of their own, and one of those folders cannot be written
    # (read-only, immutable). Whatever stays: the wrapper and $BIN stay
    # together or go together, the folder never stays without both, every
    # file that stays is in "left", and a folder that stays lets Undo run again.
    body = (
        r"""
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"
printf 'WRAPPER=$T/wdir/wrapper; BIN=$T/bdir/bin; DESKTOP_DIR=$T/ddir/desktop\n' >>"$T/stubs.sh"
source "$T/stubs.sh"; mkdir -p "$T/wdir" "$T/bdir" "$T/ddir"
STUCK=$1
"""
        + _DESKTOP_INSTALLED.replace(
            "write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json"
        )
        + r"""
printf '#!/usr/bin/env bash\nset -euo pipefail\nsource %q\nT=%q; source "$T/stubs.sh"; STATE=%q\nmain "$@"\n' "$SCRIPT_FILE" "$T" "$STATE" >"$BIN"
chmod 755 "$BIN"; render_wrapper >"$WRAPPER"; chmod 755 "$WRAPPER"
case "$STUCK" in wrapper) chmod 555 "$T/wdir" ;; bin) chmod 555 "$T/bdir" ;; folder) chmod 555 "$T/ddir" ;; esac
look() {
  local w=no b=no d=no
  [ ! -e "$WRAPPER" ] || w=yes; [ ! -e "$BIN" ] || b=yes; [ ! -e "$DESKTOP_DIR" ] || d=yes
  echo "$1 wrapper=$w bin=$b folder=$d"
}
rc=0; sh "$WRAPPER" remove >"$T/out" 2>"$T/err" || rc=$?
echo "RC=$rc"; echo "OUT=$(cat "$T/out")"; look FIRST; sed 's/^/ERR /' "$T/err"
chmod 755 "$T/wdir" "$T/bdir" "$T/ddir"
if [ -e "$DESKTOP_DIR" ]; then
  rc=0; sh "$WRAPPER" remove >"$T/out" 2>"$T/err" || rc=$?
  echo "RC2=$rc"; echo "OUT2=$(cat "$T/out")"; look SECOND; sed 's/^/ERR2 /' "$T/err"
fi
true
"""
    )
    out = _ok(_desktop(body, stuck, env={"REMOVE_STUBS": _REMOVE_STUBS, "SCRIPT_FILE": str(SCRIPT)})).splitlines()
    looks = [ln for ln in out if ln.startswith(("FIRST", "SECOND"))]
    for ln in looks:
        w, b, d = (part.split("=")[1] for part in ln.split()[1:])
        assert w == b, f"one entry point without the other: {ln}"
        assert d == "no" or w == "yes", f"a folder with no way to run Undo: {ln}"
    first_out = next(ln[4:] for ln in out if ln.startswith("OUT="))
    assert first_out, out
    first = json.loads(first_out)
    left = [item.rsplit("/", 1)[-1] for item in first["left"]]
    want_left, want_look = {
        "none": ([], "FIRST wrapper=no bin=no folder=no"),
        # The wrapper's folder takes no copy to put back: nothing goes.
        "wrapper": (["desktop", "wrapper", "bin"], "FIRST wrapper=yes bin=yes folder=yes"),
        # $BIN stays: the wrapper comes back from its copy, and so does the
        # folder, so Desktop offers Undo again.
        "bin": (["desktop", "wrapper", "bin"], "FIRST wrapper=yes bin=yes folder=yes"),
        "folder": (["desktop"], "FIRST wrapper=yes bin=yes folder=yes"),
    }[stuck]
    assert left == want_left, first
    assert looks[0] == want_look, out
    assert ("RC=0" if stuck == "none" else "RC=1") in out, out
    if stuck != "none":
        # Undo runs again through the same wrapper, and finishes.
        second_out = next(ln[5:] for ln in out if ln.startswith("OUT2="))
        assert second_out, "\n".join(out)
        second = json.loads(second_out)
        assert "RC2=0" in out and second["left"] == [], out
        assert looks[1] == "SECOND wrapper=no bin=no folder=no", out


@pytest.mark.skipif(sys.platform != "linux", reason="the stand-in for $BIN needs bash 4 at /usr/bin/env bash")
def test_an_install_that_stopped_before_its_ledger_is_undone_through_the_wrapper():
    # The folder, the wrapper and $BIN, and no install.json yet: Desktop's
    # Undo runs `sh $WRAPPER remove` in a fresh process, with no network
    # named anywhere. It must finish and report, not die on an unset name.
    body = r"""
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"; source "$T/stubs.sh"
mkdir -p "$DESKTOP_DIR"
printf '#!/usr/bin/env bash\nset -euo pipefail\nsource %q\nT=%q; source "$T/stubs.sh"\nmain "$@"\n' "$SCRIPT_FILE" "$T" >"$BIN"
chmod 755 "$BIN"; render_wrapper >"$WRAPPER"
rc=0; env -u NET_BASE sh "$WRAPPER" remove >"$T/out" 2>"$T/err" || rc=$?
echo "RC=$rc"; echo "OUT=$(cat "$T/out")"; sed 's/^/ERR /' "$T/err"
for f in "$WRAPPER" "$BIN" "$DESKTOP_DIR"; do if [ -e "$f" ]; then echo "HAVE ${f#"$T"/}"; fi; done
true
"""
    out = _ok(_desktop(body, env={"REMOVE_STUBS": _REMOVE_STUBS, "SCRIPT_FILE": str(SCRIPT)})).splitlines()
    assert out[0] == "RC=0", "\n".join(out)
    result = json.loads(out[1][4:])
    assert result["left"] == [] and [i.rsplit("/", 1)[-1] for i in result["removed"]] == ["desktop", "wrapper", "bin"]
    assert not any(ln.startswith("HAVE") for ln in out), out


def test_with_no_install_json_remove_deletes_only_what_came_before_it():
    r = _remove_run('mkdir -p "$DESKTOP_DIR" "$T/units"; touch "$WRAPPER" "$BIN" "$T/user" "$T/fw"\n')
    lines = r["lines"]
    assert "RC=0" in lines
    assert [item.rsplit("/", 1)[-1] for item in r["json"]["removed"]] == ["desktop", "wrapper", "bin"]
    assert [ln for ln in lines if ln.startswith("HAVE")] == ["HAVE status/remove.json"]
    assert not any(ln.startswith("CALL") for ln in lines), lines


_ENTRY_POINTS = r"""
mkdir -p "$DESKTOP_DIR" "$T/units"; printf '#!/bin/sh\n# the wrapper\n' >"$WRAPPER"; chmod 755 "$WRAPPER"; touch "$BIN"
cp "$WRAPPER" "$T/wrapper.orig"
# Unlinks that are denied while their marker is there, as by a read-only or
# immutable folder, which root cannot write either.
rm() {
  case "$*" in
    "-f $WRAPPER") [ ! -e "$T/deny-wrapper" ] || return 1 ;;
    "-f $BIN") [ ! -e "$T/deny-bin" ] || return 1 ;;
  esac
  command rm "$@"
}
"""

_SECOND_UNDO = r"""
rm -f "$T/deny-wrapper" "$T/deny-bin"
rc=0; (cmd_remove --yes --json) >"$T/out2" 2>/dev/null || rc=$?
echo "RC2=$rc"; echo "OUT2=$(cat "$T/out2")"
for f in "$WRAPPER" "$BIN" "$DESKTOP_DIR"; do [ -e "$f" ] && echo "HAVE2 ${f#$T/}"; done
"""


@pytest.mark.parametrize("denied", ["wrapper", "bin"])
def test_an_undo_that_left_an_entry_point_can_run_again_and_finish(denied):
    # The folder went, then the wrapper or $BIN would not. Without the folder
    # the wrapper exits 3 and $BIN runs no Desktop remove: nothing could ever
    # take them. The folder comes back, with the pair, and once the unlink
    # works again the next Undo takes all three.
    r = _remove_run(
        _ENTRY_POINTS + f'touch "$T/deny-{denied}"\n',
        after=r"""cmp -s "$WRAPPER" "$T/wrapper.orig" && echo SAME-WRAPPER""" + "\n" + _SECOND_UNDO,
    )
    lines = r["lines"]
    assert "RC=1" in lines, lines
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop", "SAME-WRAPPER"} <= set(lines), lines
    assert [item.rsplit("/", 1)[-1] for item in r["json"]["left"]] == ["desktop", "wrapper", "bin"], r["json"]
    assert not any(item.startswith("folder") for item in r["json"]["removed"]), r["json"]
    assert "RC2=0" in lines, lines
    assert not any(ln.startswith("HAVE2") for ln in lines), lines


@pytest.mark.parametrize("new_is_a_folder", [False, True])
def test_undo_puts_back_the_very_wrapper_it_took_when_bin_stays(new_is_a_folder):
    # $BIN will not go after the wrapper did. The wrapper comes back from the
    # copy made before anything changed, not from a new render: a folder at
    # $WRAPPER.new, where a render would go, cannot lose it.
    r = _remove_run(
        _ENTRY_POINTS + 'touch "$T/deny-bin"\n' + ('mkdir "$WRAPPER.new"\n' if new_is_a_folder else ""),
        after=r"""cmp -s "$WRAPPER" "$T/wrapper.orig" && echo SAME-WRAPPER
[ -x "$WRAPPER" ] && echo RUNS
[ -e "$WRAPPER.keep" ] && echo HAVE-KEEP
true""",
    )
    lines = r["lines"]
    assert "RC=1" in lines, lines
    assert {"HAVE wrapper", "HAVE bin", "SAME-WRAPPER", "RUNS"} <= set(lines), lines
    assert "HAVE-KEEP" not in lines, lines


def test_undo_changes_no_entry_point_when_it_cannot_copy_the_wrapper_first():
    # The copy goes where a folder now sits: Undo stops before the folder,
    # the wrapper or $BIN, and names all three as left.
    r = _remove_run(_ENTRY_POINTS + 'mkdir "$WRAPPER.keep"\n')
    lines = r["lines"]
    assert "RC=1" in lines, lines
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(lines), lines
    assert [item.rsplit("/", 1)[-1] for item in r["json"]["left"]] == ["desktop", "wrapper", "bin"], r["json"]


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


# ---------------------------------------------------------------------------
# The guard's proofs of its own state: path inputs and the egress cache, the
# generation counter, proven cuts, the full readback, recorded cuts, the proof
# unit and the red run's all-live rule.
# ---------------------------------------------------------------------------

# The host's network as files under $T, so a test can change one fact.
_NET_FILES = r"""
echo "default via 192.168.1.1 dev eth0 proto dhcp" >"$T/routes"; : >"$T/rule"; echo 192.168.1.10 >"$T/addrs"
ip() {
  case "$*" in
    "-4 rule show") printf '0:\tfrom all lookup local\n'; cat "$T/rule"; printf '32766:\tfrom all lookup main\n' ;;
    "-4 route show table all") cat "$T/routes" ;;
    "-4 route get 1.1.1.1 from 10.213.0.6 iif cpvm-host") echo "1.1.1.1 from 10.213.0.6 via 192.168.1.1 dev eth0" ;;
    *) return 1 ;;
  esac
}
host_addrs() { cat "$T/addrs"; }
"""


@pytest.mark.parametrize("first", ["cut-short", "whole"])
def test_an_egress_lookup_that_curl_cut_short_is_not_taken(first):
    # curl got part of the body and then failed (exit 18, or 28 at --max-time):
    # 81.40.123.45 arrives as 81.40.123.4, still a valid public IPv4, and the
    # fence would drop that one instead of the home's own. A failed curl is
    # no answer: the next service is asked. The control: a whole answer.
    out = _run(
        "T=$(mktemp -d)\n"
        + _NET_FILES
        + r"""
FIRST=$1; getent() { :; }
nsx() {
  [ "$1" = curl ] || return 0
  case "${*: -1}" in
    "${EGRESS_URLS[0]}") printf '81.40.123.4'; [ "$FIRST" = whole ] || return 18 ;;
    *) echo 81.40.123.45 ;;
  esac
}
orig_egress_ip
""",
        first,
    )
    assert out.strip() == ("81.40.123.4" if first == "whole" else "81.40.123.45")


@pytest.mark.skipif(sys.platform != "linux", reason="GNU stat")
def test_the_egress_lookup_runs_in_the_namespace_and_its_cache_follows_the_network():
    out = _run(
        "T=$(mktemp -d)\n"
        + _NET_FILES
        + r"""
getent() { echo "203.0.113.80     STREAM api.ipify.org"; }
nsx() { echo "nsx $*" >>"$T/calls"; [ "$1" = curl ] && echo 198.51.100.7; return 0; }
curl() { echo "host curl $*" >>"$T/calls"; echo 198.51.100.99; }
egress_ip() { orig_egress_ip; }
look() { egress_ip >/dev/null; echo "$1=$(grep -c '^nsx curl' "$T/calls")"; }
look first; look same
echo "198.51.100.0/24 dev wg0 table 51820" >>"$T/routes"; look route
printf '100:\tfrom all lookup 51820\n' >"$T/rule"; look rule
echo 192.168.1.11 >>"$T/addrs"; look addr
# This computer's own veth: net_up puts the same routes back, never a change.
echo "10.213.0.4/30 dev cpvm-host proto kernel scope link src 10.213.0.5" >>"$T/routes"; look veth
head -1 "$T/calls"; grep -c '^host curl' "$T/calls" || true
"""
    )
    lines = out.splitlines()
    # The same inputs within two minutes use the cache: the control.
    assert lines[:6] == ["first=1", "same=1", "route=2", "rule=3", "addr=4", "veth=4"]
    # From the namespace, past any proxy, with the name the host resolved.
    assert lines[6] == (
        "nsx curl -q -4 -fsS --noproxy * --max-time 5 --resolve api.ipify.org:443:203.0.113.80 https://api.ipify.org"
    )
    assert lines[7] == "0"


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc/uptime")
def test_a_desktop_egress_lookup_that_works_is_dated_on_the_boot_clock():
    body = (
        _NET_FILES
        + r"""
getent() { :; }; nsx() { echo 198.51.100.7; }
egress_ip >/dev/null; cat "$RUN_DIR/internet_ok_up"
"""
    )
    out = _ok(_desktop(body)).strip()
    assert re.fullmatch(r"\d+(\.\d+)?", out), out


@needs_flock
@pytest.mark.parametrize("change", ["route", "rule", "addr"])
def test_net_changed_cuts_the_guest_and_moves_gen_only_when_the_path_inputs_change(change):
    body = (
        _NET_FILES
        + r"""
CHANGE=$1; CALLS=$T/calls; : >"$CALLS"
load_conf() { :; }; log() { :; }; tap_state() { echo up; }
link_cut() { echo link_cut >>"$CALLS"; }
systemctl() { echo "systemctl $*" >>"$CALLS"; }
write_status() { echo "write_status gen=$(gen_read)" >>"$CALLS"; }
path_inputs >"$RUN_DIR/path.inputs"
cmd_net_changed; echo "same=$(wc -l <"$CALLS") gen=$(gen_read)"
case "$CHANGE" in
  route) echo "203.0.113.0/24 via 192.168.1.1 dev eth0 table 51820" >>"$T/routes" ;;
  rule) printf '100:\tfrom all lookup 52\n' >"$T/rule" ;;
  addr) echo 100.101.102.103 >>"$T/addrs" ;;
esac
cmd_net_changed; cat "$CALLS"; sed -n 1,2p "$RUN_DIR/guard.state" | tr '\n' '|'; echo
python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))[0]["reason"])' "$RUN_DIR/cuts.json"
# The next line from the monitor with no further change does nothing.
: >"$CALLS"; cmd_net_changed; echo "again=$(wc -l <"$CALLS") gen=$(gen_read)"
"""
    )
    assert _ok(_desktop(body, change)).splitlines() == [
        "same=0 gen=0",
        "link_cut",
        # The cut, published as it is made, then net-changed's own reason.
        "write_status gen=1",
        "write_status gen=1",
        "systemctl start --no-block cashpilot-vm-guard.service",
        "failed|the network changed; the guard checks the new network|",
        "the network changed",
        "again=0 gen=1",
    ]


_GUARD_DESKTOP = r"""
load_conf() { :; }; GUARD_LOCKED=1; CONF=$(mktemp); log() { :; }; warn() { :; }; CALLS=$T/calls; : >"$CALLS"
ns_ready() { :; }; guest_in_ns() { :; }; net_conflict() { :; }; host_rules_ensure() { :; }
proof_if_due() { :; }; write_status() { :; }; guard_earners() { :; }; push_state_to_guest() { :; }
tap_state() { if [ -e "$T/up" ]; then echo up; else echo down; fi; }; tap_up() { [ -e "$T/up" ]; }
link_cut() { rm -f "$T/up"; echo cut >>"$CALLS"; }
link_connect() { touch "$T/up"; echo connect >>"$CALLS"; }
echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"; ns_fingerprint() { echo g; }
render_ns_rules() { echo rules; }
"""


def test_a_desktop_host_chain_is_never_flushed_while_the_guests_link_is_up():
    # CPVM-FWD holds the uplink and DNAT drops; a flush with the link up
    # leaves the guest's packets to FORWARD's later rules and its policy.
    body = r"""
touch "$T/up"; CALLS=$T/calls; : >"$CALLS"; log() { :; }
sysctl() { echo 1; }; has() { return 1; }; guest_path() { echo "wg0 "; }
tap_state() { if [ -e "$T/up" ]; then echo up; else echo down; fi; }; tap_up() { [ -e "$T/up" ]; }
link_cut() { rm -f "$T/up"; echo cut >>"$CALLS"; }
iptables() {
  local last=${*: -1}
  case " $* " in
    *" -F "*) echo "flush $last $(tap_state)" >>"$CALLS" ;;
    *" -S CPVM-"*) echo "-N $last" ;;
    *" -S POSTROUTING "*) printf '%s\n' "-P POSTROUTING ACCEPT" "-A POSTROUTING -j CPVM-POST" ;;
    *" -S FORWARD "*) printf '%s\n' "-P FORWARD ACCEPT" "-A FORWARD -j CPVM-FWD" ;;
    *" -S INPUT "*) printf '%s\n' "-P INPUT ACCEPT" "-A INPUT -j CPVM-IN" ;;
  esac
  return 0
}
host_rules_ensure; cat "$CALLS"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == ["cut", "flush CPVM-POST down", *["flush CPVM-FWD down"] * 2, "flush CPVM-IN down"]


@pytest.mark.parametrize("cut", ["proven", "unreadable"])
def test_a_desktop_host_chain_changes_only_after_a_proven_cut(cut):
    # The tap cannot be read, so it is neither up nor down, and the guest
    # does not stop: no cut is proven, and no chain or jump may change, nor
    # may a missing chain be made. The control: a tap that reads down in the
    # guest's namespace is a proven cut, and the missing chain is made.
    body = r"""
CUT=$1; CALLS=$T/calls; : >"$CALLS"; log() { :; }
sysctl() { echo 1; }; has() { return 1; }; guest_path() { echo "eth0 192.168.1.1"; }
nsx() {
  case "$*" in
    "ip -o link show cpvm-tap") [ "$CUT" = proven ] || return 1; echo "5: cpvm-tap: <BROADCAST,MULTICAST> mtu 1500" ;;
  esac
  return 0
}
guest_in_ns() { :; }; guest_halt() { echo halt >>"$CALLS"; }; guest_gone() { return 1; }
iptables() {
  local chain=${*: -1}
  case " $* " in
    *" -N "*) echo "new $chain" >>"$CALLS"; touch "$T/made-$chain" ;;
    *" -F "*) echo "flush $chain" >>"$CALLS" ;;
    *" -D "*) echo "delete $chain" >>"$CALLS"; return 1 ;;
    *" -I "*) echo "insert $chain" >>"$CALLS" ;;
    # CPVM-FWD is not there yet; the others are.
    *" -S CPVM-"*) [ "$chain" != CPVM-FWD ] || [ -e "$T/made-$chain" ] || return 1; echo "-N $chain" ;;
    *" -S FORWARD "*) printf '%s\n' "-P FORWARD DROP" "-A FORWARD -j DOCKER-USER" ;;
    *" -S "*) echo "-P X ACCEPT" ;;
  esac
  return 0
}
rc=0; host_rules_ensure || rc=$?; echo "rc=$rc"; cat "$CALLS"
"""
    out = _ok(_desktop(body, cut)).splitlines()
    if cut == "proven":
        assert out[0] == "rc=0"
        assert out.index("new CPVM-FWD") < out.index("flush CPVM-FWD"), out
    else:
        assert out == ["rc=1", "halt"]


@pytest.mark.parametrize("case", ["policy-unreadable", "forwarding-unreadable", "cut-unproven", "cut-proven"])
def test_desktop_host_setup_with_forwarding_off_changes_nothing_before_a_proven_cut(case):
    # Forwarding is off and our chains are not there yet (the first net-up).
    # A FORWARD policy or a forwarding flag that cannot be read leaves nothing
    # to decide on, and a cut that is not proven leaves the guest's link as it
    # was: either way no forwarding switch, no chain, no policy, no flush. The
    # control: with the cut proven, the policy closes, forwarding comes on,
    # and then the chains go in. As in the kernel, the guest has no path (so
    # its chains cannot be written) until forwarding is on.
    body = r"""
CASE=$1; CALLS=$T/calls; : >"$CALLS"; log() { :; }; has() { return 1; }; mkdir -p "$DESKTOP_DIR"
guest_path() { [ -e "$T/forwarding" ] && echo "eth0 192.168.1.1"; }
sysctl() {
  case "$*" in
    "-n net.ipv4.ip_forward") [ "$CASE" != forwarding-unreadable ] || return 1; [ -e "$T/forwarding" ] && echo 1 || echo 0 ;;
    "-qw net.ipv4.ip_forward=1") echo "sysctl $*" >>"$CALLS"; touch "$T/forwarding" ;;
    *) echo "sysctl $*" >>"$CALLS" ;;
  esac
}
nsx() {
  case "$*" in
    "ip -o link show cpvm-tap") [ "$CASE" != cut-unproven ] || return 1; echo "5: cpvm-tap: <BROADCAST,MULTICAST> mtu 1500" ;;
  esac
  return 0
}
guest_in_ns() { :; }; guest_halt() { echo halt >>"$CALLS"; }; guest_gone() { return 1; }
iptables() {
  local chain=${*: -1}
  case " $* " in
    *" -N "*) echo "iptables $*" >>"$CALLS"; touch "$T/made-$chain" ;;
    *" -F "* | *" -P "* | *" -I "* | *" -A "*) echo "iptables $*" >>"$CALLS" ;;
    *" -D "*) return 1 ;;
    " -w 10 -S FORWARD ") [ "$CASE" != policy-unreadable ] || return 1; echo "-P FORWARD ACCEPT" ;;
    *" -S CPVM-"*) [ -e "$T/made-$chain" ] || return 1; echo "-N $chain" ;;
    *" -S "*) echo "-P $chain ACCEPT" ;;
  esac
  return 0
}
rc=0; host_rules_ensure || rc=$?; echo "rc=$rc"; cat "$CALLS"
"""
    out = _ok(_desktop(body, case)).splitlines()
    if case == "cut-proven":
        assert out[0] == "rc=0", out
        policy = out.index("iptables -w 10 -P FORWARD DROP")
        forwarding = out.index("sysctl -qw net.ipv4.ip_forward=1")
        assert policy < forwarding < out.index("iptables -w 10 -t filter -N CPVM-FWD"), out
    elif case == "cut-unproven":
        assert out == ["rc=1", "halt"]
    else:
        assert out == ["rc=1"]


@pytest.mark.parametrize("ledger", ["writable", "unwritable"])
def test_desktop_records_the_forward_policy_in_the_ledger_before_it_closes_it(ledger):
    # Forwarding is off and the FORWARD policy is open, so Desktop closes the
    # policy before it turns forwarding on. Undo reads the ledger, so the
    # change is in it before the policy moves: a run that dies right after
    # the change must not leave it unreported. install.json still says false
    # here, as a run that died before its next write leaves it. A ledger that
    # cannot be written leaves the policy and forwarding as they were.
    body = r"""
LEDGER=$1; CALLS=$T/calls; : >"$CALLS"; log() { :; }; has() { return 1; }
guest_path() { [ -e "$T/forwarding" ] && echo "eth0 192.168.1.1"; }
sysctl() {
  case "$*" in
    "-n net.ipv4.ip_forward") [ -e "$T/forwarding" ] && echo 1 || echo 0 ;;
    "-qw net.ipv4.ip_forward=1") echo "sysctl $*" >>"$CALLS"; touch "$T/forwarding" ;;
  esac
}
nsx() { [ "$*" != "ip -o link show cpvm-tap" ] || echo "5: cpvm-tap: <BROADCAST,MULTICAST> mtu 1500"; }
guest_in_ns() { :; }
OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing L_FORWARD_POLICY_SET=false
mkdir -p "$DESKTOP_DIR"; write_install_json; IJ=$DESKTOP_DIR/install.json
[ "$LEDGER" = writable ] || DESKTOP_DIR=$T/gone
iptables() {
  local chain=${*: -1}
  case " $* " in
    *" -P FORWARD DROP "*) echo "policy closed, ledger=$( (ij_load "$IJ"; echo "$L_FORWARD_POLICY_SET") )" >>"$CALLS" ;;
    *" -N "*) touch "$T/made-$chain" ;;
    *" -D "*) return 1 ;;
    " -w 10 -S FORWARD ") echo "-P FORWARD ACCEPT" ;;
    *" -S CPVM-"*) [ -e "$T/made-$chain" ] || return 1; echo "-N $chain" ;;
    *" -S "*) echo "-P $chain ACCEPT" ;;
  esac
  return 0
}
rc=0; host_rules_ensure || rc=$?; echo "rc=$rc"; cat "$CALLS"
"""
    out = _ok(_desktop(body, ledger)).splitlines()
    if ledger == "writable":
        assert out == ["rc=0", "policy closed, ledger=true", "sysctl -qw net.ipv4.ip_forward=1"]
    else:
        assert out == ["rc=1"]


def test_a_desktop_jump_moved_back_to_the_top_is_moved_with_the_link_down():
    # Deleting our jump and inserting it again leaves FORWARD without it for
    # a moment, the same gap as a flush.
    body = r"""
touch "$T/up"; CALLS=$T/calls; : >"$CALLS"; log() { :; }
sysctl() { echo 1; }; has() { return 1; }; guest_path() { echo "eth0 192.168.1.1"; }
tap_state() { if [ -e "$T/up" ]; then echo up; else echo down; fi; }; tap_up() { [ -e "$T/up" ]; }
link_cut() { rm -f "$T/up"; echo cut >>"$CALLS"; }
iptables() {
  local table=$4 chain=${*: -1}
  case " $* " in
    *" -D "*) [ -e "$T/deleted-$table-$chain" ] && return 1; touch "$T/deleted-$table-$chain"; echo "delete $table $chain $(tap_state)" >>"$CALLS" ;;
    # The table, the hook, the position and the jump, as given.
    *" -I "*) echo "insert ${*:3} $(tap_state)" >>"$CALLS" ;;
    *" -S CPVM-"*) echo "-N $chain"; host_chain_rules "$table-$chain" ;;
    *" -S FORWARD "*) printf '%s\n' "-P FORWARD DROP" "-A FORWARD -j DOCKER-USER" "-A FORWARD -j CPVM-FWD" ;;
    *" -S POSTROUTING "*) printf '%s\n' "-P POSTROUTING ACCEPT" "-A POSTROUTING -j CPVM-POST" ;;
    *" -S INPUT "*) printf '%s\n' "-P INPUT ACCEPT" "-A INPUT -j CPVM-IN" ;;
  esac
  return 0
}
host_rules_ensure; cat "$CALLS"
"""
    out = _ok(_desktop(body)).splitlines()
    # The jump is back at the top of FORWARD, ahead of DOCKER-USER, and both
    # steps ran with the link down.
    want = [[f"delete {t} CPVM-FWD down", f"insert -t {t} -I FORWARD 1 -j CPVM-FWD down"] for t in ("mangle", "filter")]
    assert out == ["cut", *want[0], *want[1]]


@needs_flock
@pytest.mark.parametrize("cut", ["fails", "dies"])
def test_net_changed_saves_the_new_path_inputs_only_after_a_proven_cut(cut):
    # netwatch sees a new network with the guest connected, and its cut fails,
    # or the run dies before the cut is done. path.inputs must still name the
    # old network, so the next guard pass sees the change and cuts. With the
    # new inputs saved first, that pass finds them matching, and a path change
    # that leaves the rendered rules and the fingerprint as they were keeps
    # the guest up on the new network.
    body = (
        _GUARD_DESKTOP
        + r"""
CUT=$1; touch "$T/up"; systemctl() { :; }
echo old >"$T/net"; path_inputs() { cat "$T/net"; }; path_inputs >"$RUN_DIR/path.inputs"
echo new >"$T/net"
eval "good_$(declare -f link_cut)"
if [ "$CUT" = fails ]; then link_cut() { return 1; }; else link_cut() { exit 9; }; fi
( cmd_net_changed ) >/dev/null 2>&1 || true
echo "saved=$(cat "$RUN_DIR/path.inputs")"
eval "$(declare -f good_link_cut | sed '1s/^good_//')"
: >"$CALLS"; rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"
"""
    )
    assert _ok(_desktop(body, cut)).splitlines() == ["saved=old", "rc=0", "cut", "connect"]


@needs_flock
def test_a_network_change_just_before_the_guard_reads_it_still_cuts_and_moves_gen():
    # The change lands before the pass reads the path inputs, and netwatch's
    # net-changed (0.3 s later) runs after the pass saved them, so it finds
    # nothing to do. The pass itself must cut before its render (the egress
    # lookup) and move gen, or the guest stays up on the new network and an
    # old proof stays current.
    body = (
        _GUARD_DESKTOP
        + r"""
touch "$T/up"; systemctl() { :; }
echo old >"$T/net"; path_inputs() { cat "$T/net"; }; path_inputs >"$RUN_DIR/path.inputs"
guest_in_ns() { echo new >"$T/net"; }
render_ns_rules() { echo "render tap=$(tap_state)" >>"$CALLS"; cmd_net_changed >/dev/null; echo rules; }
rc=0; guard_pass || rc=$?; echo "rc=$rc gen=$(gen_read)"; cat "$CALLS"
"""
    )
    # gen moves twice: at the cut, and at the raise that follows a cut.
    assert _ok(_desktop(body)).splitlines() == ["rc=0 gen=2", "cut", "render tap=down", "connect"]


@needs_flock
def test_a_drift_repair_does_not_raise_the_link_over_host_rules_that_failed():
    # The repair's net_up puts the host's rules back but only warns when that
    # fails; the link must not come up over a CPVM-FWD left flushed or partial.
    body = (
        _GUARD_DESKTOP
        + r"""
DESKTOP=1; touch "$T/up"; N=$T/n; echo 0 >"$N"
host_rules_ensure() { local n; n=$(($(cat "$N") + 1)); echo "$n" >"$N"; [ "$n" = 1 ]; }
ns_exists() { :; }; sysctl() { :; }; ip() { :; }; nsx() { :; }; ns_inode() { echo 1; }
ns_fingerprint() { if [ -e "$T/drift" ]; then echo drift; else echo g; fi; }
apply_ns_rules() { rm -f "$T/drift"; }
touch "$T/drift"; rc=0; guard_pass || rc=$?
echo "rc=$rc"; if tap_up; then echo UP; else echo DOWN; fi
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out[-2:] == ["rc=1", "DOWN"]


@pytest.mark.parametrize(("desktop", "cut"), [(True, True), (False, False)])
def test_a_failed_host_rule_repair_cuts_the_guest_in_desktop_mode(desktop, cut):
    # In Desktop mode the host's rules hold CPVM-FWD's drops. Server mode
    # keeps the link up: there they only carry the guest's traffic.
    body = (
        _GUARD_DESKTOP
        + r"""
DESKTOP=$1; touch "$T/up"; host_rules_ensure() { return 1; }
rc=0; guard_pass || rc=$?
echo "rc=$rc"; cat "$CALLS"; head -1 "$RUN_DIR/guard.state" 2>/dev/null || true; cat "$RUN_DIR/host_rules" 2>/dev/null || true
"""
    )
    out = _ok(_desktop(body, "1" if desktop else "0")).splitlines()
    assert out[0] == "rc=1"
    assert ("cut" in out) is cut
    if desktop:
        assert out[-2:] == ["failed", "failed"]


@pytest.mark.parametrize(("mainpid", "rc"), [("0", 0), ("4242", 1)])
def test_a_cut_is_reported_only_once_the_guest_is_proven_gone(mainpid, rc):
    # ip netns exec fails: the tap's state cannot be read, so it is never
    # taken for down. The guest is killed, and cut only once it is gone. A
    # kill, never the unit's graceful stop: that asks the guest over ssh and
    # waits a minute before any signal, with the link unproven.
    out = _run(
        """
is_unraid() { return 1; }  # a systemd host, even on an Unraid test runner
MAINPID=$1; CALLS=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }
nsx() { return 1; }; pgrep() { return 1; }
systemctl() { echo "systemctl $*" >>"$CALLS"; [ "$1" = show ] && echo "$MAINPID"; return 0; }
tap_state; rc=0; link_cut || rc=$?; echo "rc=$rc"; cat "$CALLS"
""",
        mainpid,
    )
    lines = out.splitlines()
    assert lines[:5] == [
        "unreadable",
        f"rc={rc}",
        "systemctl show -p ActiveState --value cashpilot-vm.service",
        "systemctl kill -s KILL cashpilot-vm.service",
        "systemctl show -p MainPID --value cashpilot-vm.service",
    ], lines
    assert set(lines[5:]) <= {"systemctl show -p MainPID --value cashpilot-vm.service"}, lines


def test_a_guest_the_guard_halted_is_left_to_systemd_to_start_again():
    # Server mode, systemd: a cut that could not be proven kills the guest.
    # It never stops the unit: a stop would cancel systemd's restart for
    # good. The guard never starts the guest itself, not even on a pass that
    # finds the fence matching: Restart=on-failure does, through the gate.
    out = _run(
        """
CALLS=$(mktemp); GUARD_LOCKED=1; load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }
is_unraid() { return 1; }; nsx() { return 1; }; pgrep() { return 1; }
systemctl() { echo "systemctl $*" >>"$CALLS"; case "$*" in *ActiveState*) echo active ;; show*) echo 0 ;; esac; return 0; }
link_cut >/dev/null
ns_ready() { :; }; guest_in_ns() { :; }; host_rules_ensure() { :; }; link_connect() { :; }; tap_up() { :; }
render_ns_rules() { echo rules; }; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"; ns_fingerprint() { echo g; }
guard_pass; echo "pass 1" >>"$CALLS"; guard_pass; echo "pass 2" >>"$CALLS"; cat "$CALLS"
"""
    )
    assert out.splitlines() == [
        "systemctl show -p ActiveState --value cashpilot-vm.service",
        "systemctl kill -s KILL cashpilot-vm.service",
        "systemctl show -p MainPID --value cashpilot-vm.service",
        "systemctl show -p MainPID --value cashpilot-vm.service",
        "pass 1",
        "pass 2",
    ]


@pytest.mark.parametrize("entry", ["stop", "net-down", "guard", "guard-no-namespace"])
def test_a_config_that_cannot_be_read_still_lowers_the_link(entry):
    # The config is gone or unreadable (Unraid's flash dropped out). The
    # namespace and the tap have fixed names, so stop, net-down and the
    # guard still lower the link before they give up. With no namespace at
    # all (nothing installed), the guard touches nothing.
    body = r"""
ENTRY=$1; need_root() { :; }; load_conf() { return 1; }; log() { :; }; warn() { :; }
ns_exists() { [ "$ENTRY" != guard-no-namespace ]; }
nsx() { echo "nsx $*"; }
case "$ENTRY" in
  guard*) guard_pass ;;
  *) (main "$ENTRY") || true ;;
esac
"""
    out = _ok(_desktop(body, entry)).splitlines()
    assert out == ([] if entry == "guard-no-namespace" else ["nsx ip link set cpvm-tap down"]), out


@needs_flock
def test_a_server_stop_holds_its_cut_through_the_wait_for_the_guest():
    # Server mode has no Stop marker: a guard pass during the wait for the
    # guest's shutdown (up to 70 s) would find the tap down and the fence
    # matching, and raise it. The cut is made and its lock held before the
    # wait, so such a raise waits for the lock and fails.
    body = r"""
log() { :; }; need_root() { :; }; load_conf() { :; }; is_unraid() { return 1; }; guest_in_ns() { :; }
nsx() {
  case "$*" in
    "ip link set cpvm-tap down") touch "$T/down" ;;
    "ip -o link show cpvm-tap") if [ -e "$T/down" ]; then echo "5: cpvm-tap: <BROADCAST>"; else echo "5: cpvm-tap: <BROADCAST,UP>"; fi ;;
  esac
  return 0
}
guest_stop() { echo "guest_stop locked=$LINK_LOCKED tap=$(tap_state)"; }; systemctl() { :; }
DESKTOP=0; main stop; echo "after locked=$LINK_LOCKED"
"""
    assert _ok(_desktop(body)).splitlines() == ["guest_stop locked=1 tap=down", "after locked=0"]


@needs_flock
@pytest.mark.parametrize("how", ["server-stop", "desktop-stop"])
def test_a_guest_the_user_stopped_is_not_started_by_the_guard(how):
    # `cashpilot-vm stop` and Desktop's Stop stop the unit through systemd,
    # which keeps it down; the guard's start (Unraid's only) asks systemd
    # for nothing.
    body = r"""
HOW=$1; is_unraid() { return 1; }; log() { :; }; need_root() { :; }; load_conf() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; [ "$1" = show ] && echo inactive; return 0; }
guest_stop() { :; }; link_cut() { :; }; write_status() { :; }; nsx() { :; }
if [ "$HOW" = server-stop ]; then DESKTOP=0; main stop; else desktop_stop; fi
grep -E 'stop|disable' "$T/calls"
: >"$T/calls"; guest_restart_if_wanted; cat "$T/calls"; ls "$RUN_DIR" | { grep -vxe link.lock -e net.events || true; }
"""
    want = (
        "systemctl stop cashpilot-vm.service"
        if how == "server-stop"
        else "systemctl disable -q --now --no-block cashpilot-vm.service"
    )
    assert _ok(_desktop(body, how)).splitlines() == [want]


def test_a_process_that_only_names_the_guest_is_not_taken_for_its_qemu():
    # 4242 is the guest's QEMU, in the fence's namespace. 5151 is an admin's
    # `watch pgrep -af process=cashpilot-vm` in the host's namespace: its
    # command line matches, its program is not QEMU. It must neither make the
    # guard stop the guest nor make a stopped guest look alive.
    out = _run(
        """
RUN_DIR=$(mktemp -d); echo 4026532111 >"$RUN_DIR/ns.inode"; ns_inode() { echo 4026532111; }
pgrep() { [ -n "${GUEST_UP:-}" ] && echo 4242; echo 5151; }
proc_real_uid() { echo 0; } # the stand-in QEMU is root's
readlink() {
  case "$1" in
    /proc/4242/ns/net) echo "net:[4026532111]" ;; /proc/4242/exe) echo "/usr/bin/qemu-system-x86_64 (deleted)" ;;
    /proc/5151/ns/net) echo "net:[4026531840]" ;; /proc/5151/exe) echo /usr/bin/watch ;;
    *) return 1 ;;
  esac
}
systemctl() { echo 0; }; is_unraid() { return 1; }
GUEST_UP=1; guest_in_ns && echo IN-NS || echo OUTSIDE
guest_gone && echo GONE || echo RUNNING
GUEST_UP=; guest_gone && echo GONE || echo RUNNING
"""
    )
    assert out.splitlines() == ["IN-NS", "RUNNING", "GONE"]


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize("case", ["no-guest", "pgrep-error", "exe-unreadable"])
def test_a_guest_process_list_that_cannot_be_read_is_no_proof_of_anything(case):
    # pgrep failing (exit 2 or more), or a live process whose program cannot
    # be read, leaves the list unknown, not empty: a down tap proves no cut,
    # and the guest does not count as gone. The control: pgrep finds nothing.
    out = _run(
        """
is_unraid() { return 1; }  # a systemd host, even on an Unraid test runner
CASE=$1; T=$(mktemp -d); RUN_DIR=$T; log() { :; }; echo 4026532111 >"$RUN_DIR/ns.inode"
ns_inode() { echo 4026532111; }
nsx() { [ "$*" = "ip -o link show cpvm-tap" ] && echo "5: cpvm-tap: <BROADCAST,MULTICAST> mtu 1500 state DOWN"; return 0; }
pgrep() {
  case "$CASE" in no-guest) return 1 ;; pgrep-error) return 3 ;; exe-unreadable) echo "$$" ;; esac
}
readlink() { [ "$1" = "/proc/$$/exe" ] && return 1; command readlink "$@"; }
systemctl() { case "$1" in kill) echo halt >>"$T/calls" ;; show) echo 0 ;; esac; }
guest_in_ns && echo IN-NS || echo UNKNOWN
guest_gone && echo GONE || echo NOT-GONE
rc=0; link_cut || rc=$?; cat "$T/calls" 2>/dev/null || true; echo "cut=$rc"
""",
        case,
    )
    if case == "no-guest":
        assert out.split() == ["IN-NS", "GONE", "cut=0"]
    else:
        assert out.split() == ["UNKNOWN", "NOT-GONE", "halt", "cut=1"]


@pytest.mark.parametrize(("qemu_ns", "stopped"), [("4026532111", False), ("4026532222", True)])
def test_a_guest_in_another_namespace_is_not_cut_by_its_tap(qemu_ns, stopped):
    # The handle was deleted and made again while QEMU kept the old
    # namespace: the new tap reads down, but the guest is still connected.
    out = _run(
        """
is_unraid() { return 1; }  # a systemd host, even on an Unraid test runner
QEMU_NS=$1; T=$(mktemp -d); RUN_DIR=$T; log() { :; }; echo 4026532111 >"$RUN_DIR/ns.inode"
ns_inode() { echo 4026532111; }
nsx() { [ "$*" = "ip -o link show cpvm-tap" ] && echo "5: cpvm-tap: <BROADCAST,MULTICAST> mtu 1500 state DOWN"; return 0; }
pgrep() { [ -e "$T/stopped" ] && return 1; echo 4242; }
proc_real_uid() { echo 0; } # the stand-in QEMU is root's
readlink() { case "$1" in /proc/4242/ns/net) echo "net:[$QEMU_NS]" ;; /proc/4242/exe) echo /usr/bin/qemu-system-x86_64 ;; *) return 1 ;; esac; }
systemctl() { case "$1" in kill) touch "$T/stopped" ;; show) echo 0 ;; esac; }
kill() { :; } # 4242 is made up: no signal to the test box
rc=0; link_cut || rc=$?; echo "rc=$rc"; [ -e "$T/stopped" ] && echo STOPPED || echo RUNNING
""",
        qemu_ns,
    )
    assert out.split() == ["rc=0", "STOPPED" if stopped else "RUNNING"]


@pytest.mark.parametrize("handle", ["4026532222", ""])
def test_a_tap_read_in_a_namespace_net_up_did_not_record_is_no_cut(handle):
    # net_up made the namespace again and failed before it wrote ns.inode:
    # QEMU and ns.inode still name the old namespace, the tap read is of the
    # new one. Or the handle cannot be read. Either way the down tap proves
    # nothing about the guest, so it is stopped.
    out = _run(
        """
is_unraid() { return 1; }  # a systemd host, even on an Unraid test runner
HANDLE=$1; T=$(mktemp -d); RUN_DIR=$T; log() { :; }; echo 4026532111 >"$RUN_DIR/ns.inode"
ns_inode() { [ -n "$HANDLE" ] && echo "$HANDLE"; }
nsx() { [ "$*" = "ip -o link show cpvm-tap" ] && echo "5: cpvm-tap: <BROADCAST,MULTICAST> mtu 1500 state DOWN"; return 0; }
pgrep() { [ -e "$T/stopped" ] && return 1; echo 4242; }
proc_real_uid() { echo 0; } # the stand-in QEMU is root's
readlink() { case "$1" in /proc/4242/ns/net) echo "net:[4026532111]" ;; /proc/4242/exe) echo /usr/bin/qemu-system-x86_64 ;; *) return 1 ;; esac; }
systemctl() { case "$1" in kill) touch "$T/stopped" ;; show) echo 0 ;; esac; }
kill() { :; } # 4242 is made up: no signal to the test box
rc=0; link_cut || rc=$?; echo "rc=$rc"; [ -e "$T/stopped" ] && echo STOPPED || echo RUNNING
""",
        handle,
    )
    assert out.split() == ["rc=0", "STOPPED"]


@needs_flock
@pytest.mark.parametrize("case", ["net_up", "net-up-command", "net_up-fails"])
def test_net_up_lowers_the_tap_before_any_wait_and_a_failure_leaves_it_down(case):
    # net_up is a cut. It may wait 30 s for the fence lock, and the net-up
    # command 80 s for the guard lock before that: a tap that is up goes
    # down before either wait, and stays down when a step fails.
    body = r"""
CASE=$1; mkdir -p "$RUN_DIR"; need_root() { :; }; load_conf() { :; }; warn() { :; }; log() { :; }
ns_exists() { :; }; ns_inode() { echo 4026532001; }; guard_pass() { :; }; write_status() { :; }
nsx() {
  case "$*" in
    "ip link set cpvm-tap down") touch "$T/down" ;;
    "ip -o link show cpvm-tap") if [ -e "$T/down" ]; then echo "5: cpvm-tap: <BROADCAST>"; else echo "5: cpvm-tap: <BROADCAST,UP>"; fi ;;
    "sysctl "*) [ "$CASE" != net_up-fails ] || return 1 ;;
  esac
  return 0
}
flock() { [ "$1" != -w ] || echo "wait $2 on fd ${*: -1}, tap $(tap_state)"; command flock "$@"; }
rc=0
case "$CASE" in
  net_up) net_up_steps() { :; }; net_up || rc=$? ;;
  net-up-command) net_up_steps() { :; }; main net-up || rc=$? ;;
  net_up-fails) net_up || rc=$? ;;
esac
echo "rc=$rc tap $(tap_state)"
"""
    out = _ok(_desktop(body, case)).splitlines()
    want = {
        "net_up": ["wait 30 on fd 8, tap down", "rc=0 tap down"],
        "net-up-command": ["wait 80 on fd 9, tap down", "wait 30 on fd 8, tap down", "rc=0 tap down"],
        "net_up-fails": ["wait 30 on fd 8, tap down", "rc=1 tap down"],
    }[case]
    # The count of the cuts has a short lock of its own (2 s), after the tap is down.
    assert all(ln == "wait 2 on fd 10, tap down" for ln in out if ln.startswith("wait 2 "))
    assert [ln for ln in out if not ln.startswith("wait 2 ")] == want, out


def test_net_up_records_the_namespace_it_set_up_and_fails_without_it():
    out = _run(
        """
ns_exists() { :; }; sysctl() { :; }; ip() { [ "$*" != "link show cpvm-ns" ]; }; nsx() { :; }; host_rules_ensure() { :; }
RUN_DIR=$(mktemp -d)/run
ns_inode() { echo 4026532111; }; net_up && cat "$RUN_DIR/ns.inode"
ns_inode() { return 1; }; net_up && echo NET=0 || echo NET=1
"""
    )
    assert out.split() == ["4026532111", "NET=1"]


@needs_flock
@pytest.mark.parametrize("changes", [1, 9])
def test_a_network_change_during_the_pass_keeps_the_tap_down_until_a_new_render(changes):
    # net-changed lands between the guard's render and its raise of the link.
    # Raising anyway would connect the guest over rules made for the old network.
    body = (
        _GUARD_DESKTOP
        + r"""
CHANGES=$1; echo 0 >"$T/n"; echo 0 >"$T/net"; systemctl() { :; }
path_inputs() { echo "inputs $(cat "$T/net")"; }
render_ns_rules() {
  local n; n=$(($(cat "$T/n") + 1)); echo "$n" >"$T/n"; echo "render $n" >>"$CALLS"
  if [ "$n" -le "$CHANGES" ]; then echo "$n" >"$T/net"; cmd_net_changed >/dev/null; fi
  echo rules
}
rc=0; guard_pass || rc=$?; echo "rc=$rc gen=$(gen_read)"; cat "$CALLS"
"""
    )
    out = _ok(_desktop(body, str(changes))).splitlines()
    if changes == 1:
        # gen moves at the cut and again at the raise after it.
        assert out == ["rc=0 gen=2", "render 1", "cut", "render 2", "connect"]
    else:
        # It renders again up to 5 times, then fails with the guest cut off.
        assert out[0] == "rc=1 gen=5"
        assert [ln for ln in out if ln.startswith("render")] == [f"render {i}" for i in range(1, 6)]
        assert "connect" not in out
        assert "5 checks in a row" in _ok(_desktop(body + 'sed -n 2p "$RUN_DIR/guard.state"', str(changes)))


@needs_flock
def test_a_network_change_after_the_raise_is_caught_before_the_pass_says_ok():
    body = (
        _GUARD_DESKTOP
        + r"""
touch "$T/up"; path_inputs() { echo same; }
# net-changed as it really moves gen: under the fence lock. Each call notes
# the gen it sees, so the second pass shows in the output.
ns_fingerprint() {
  echo g; echo "checks gen=$(gen_read)" >>"$CALLS"
  [ ! -e "$T/once" ] || return 0
  touch "$T/once"
  { link_lock && gen_bump && link_unlock; } || { echo "gen_bump failed" >>"$CALLS"; return 0; }
  echo "net-changed" >>"$CALLS"
}
write_guard_state() { echo "state $1" >>"$CALLS"; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"
"""
    )
    # The first pass ends with no ok, and the second one, on the new gen, says it.
    assert _ok(_desktop(body)).splitlines() == [
        "rc=0",
        "checks gen=0",
        "net-changed",
        "checks gen=1",
        "state ok",
    ]


@needs_flock
@pytest.mark.parametrize("case", ["cut-after-the-raise", "change-before-the-connect"])
def test_a_network_change_that_moves_no_gen_is_caught_before_the_pass_says_ok(case):
    # Neither moves gen, so the end check must read the network itself.
    # cut-after-the-raise: net-changed found the lock busy after the pass
    # raised the link, lowered the tap without it and left gen and
    # path.inputs alone; an ok then leaves the guest offline until the next
    # timer pass. change-before-the-connect: the network changed between the
    # raise's own look and the connect, and net-changed never got the lock;
    # an ok then leaves the tap up on a fence made for the old network; the
    # raise's second look, before it lets the lock go, takes it down at once.
    body = (
        _GUARD_DESKTOP
        + r"""
CASE=$1; echo A >"$T/net"; path_inputs() { cat "$T/net"; }
write_guard_state() { echo "state $1" >>"$CALLS"; }
if [ "$CASE" = cut-after-the-raise ]; then
  # The pass logs this right after the raise.
  log() { [ "$1" != "match; connected" ] || [ -e "$T/once" ] || { touch "$T/once"; echo B >"$T/net"; rm -f "$T/up"; echo "lockless cut" >>"$CALLS"; }; }
else
  link_connect() { [ -e "$T/once" ] || { touch "$T/once"; echo B >"$T/net"; }; touch "$T/up"; echo connect >>"$CALLS"; }
fi
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"
[ -e "$T/up" ] && echo UP || echo DOWN; echo "checked $(cat "$RUN_DIR/path.inputs")"
"""
    )
    out = _ok(_desktop(body, case)).splitlines()
    first = ["lockless cut", "cut"] if case == "cut-after-the-raise" else ["cut", "cut"]
    # The pass's own cut reaches the state at once.
    assert out == ["rc=0", "connect", *first, "state failed", "connect", "state ok", "UP", "checked B"], out


@needs_flock
def test_the_netwatch_unit_checks_a_burst_of_changes_at_once():
    body = r"""
load_conf() { :; }; systemctl() { :; }
ip() { echo "ip $*" >"$T/args"; printf '%s\n' "10.0.0.0/8 dev tun0" "Deleted 10.0.0.0/8 dev tun0" "192.0.2.7 dev eth0"; }
cmd_net_changed() { echo checked >>"$T/checks"; }
cmd_netwatch; cat "$T/args"; wc -l <"$T/checks"
"""
    # At the first event, and again for what came after it.
    args, checks = _ok(_desktop(body)).split("\n")[:2]
    assert args == "ip -4 monitor route address rule link" and 1 <= int(checks) <= 3, (args, checks)


def test_netwatch_counts_every_event_and_checks_during_a_burst_that_never_pauses():
    # The check must run while events keep coming, and every event moves the
    # count a guard pass notes.
    body = r"""
load_conf() { :; }; systemctl() { :; }
ip() { local i; for i in $(seq 1 40); do echo "192.0.2.$i dev eth0"; sleep 0.05; done; }
cmd_net_changed() { net_events_read | cut -d' ' -f2 >>"$T/checks"; }
cmd_netwatch; tr '\n' ' ' <"$T/checks"; echo; net_events_read | cut -d' ' -f2
"""
    checks, total = _ok(_desktop(body)).splitlines()
    seen = [int(n) for n in checks.split()]
    assert len(seen) >= 4 and seen == sorted(seen) and seen[-1] == 40 and total == "40", (seen, total)


_READBACK = r"""
T=$(mktemp -d); CALLS=$T/calls
RENDER=$(printf '%s\n' '*filter' ':FORWARD DROP [0:0]' '-A FORWARD -i cpvm-tap -d 10.0.0.0/8 -m comment --comment cpvm:rfc1918-10 -j DROP' COMMIT)
# What iptables makes of it: its own option order, every chain, counters.
CHECKED='*filter\n:INPUT ACCEPT [0:0]\n:FORWARD DROP [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT'
has() { case "$1" in nft | *-legacy-* | *-nft-*) return 1 ;; esac; }
ip() {
  case "$*" in
    "netns add cashpilot-vm-check" | "netns del cashpilot-vm-check") echo "ip $*" >>"$CALLS" ;;
    "netns exec cashpilot-vm-check iptables-restore") cat >"$T/restored" ;;
    "netns exec cashpilot-vm-check iptables-save") printf '%b\n' "# Generated" "$CHECKED" ;;
    "netns exec cashpilot-vm iptables-save") printf '%b\n' "# Generated" "$LIVE" ;;
    *ip6tables-save) : ;;
    *) return 1 ;;
  esac
}
"""


@pytest.mark.parametrize(
    ("live", "ok"),
    [
        # The control: iptables' own reading, with live counters, matches.
        (
            r"*filter\n:INPUT ACCEPT [9:9]\n:FORWARD DROP [12:3456]\n:OUTPUT ACCEPT [1:2]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT",
            True,
        ),
        # One match differs; the comment and the rule count are the same.
        (
            r"*filter\n:INPUT ACCEPT [0:0]\n:FORWARD DROP [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/9 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT",
            False,
        ),
        # A policy differs.
        (
            r"*filter\n:INPUT ACCEPT [0:0]\n:FORWARD ACCEPT [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT",
            False,
        ),
        # iptables-legacy: an admin's `iptables -t mangle -S` left an empty
        # mangle table, printed first, in the order the namespace used it.
        (
            r"*mangle\n:PREROUTING ACCEPT [0:0]\n:INPUT ACCEPT [0:0]\n:FORWARD ACCEPT [0:0]\n:OUTPUT ACCEPT [0:0]\n:POSTROUTING ACCEPT [0:0]\nCOMMIT\n*filter\n:INPUT ACCEPT [0:0]\n:FORWARD DROP [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT",
            True,
        ),
        # The control: a mangle table that holds a rule still counts.
        (
            r"*mangle\n:PREROUTING ACCEPT [0:0]\n:INPUT ACCEPT [0:0]\n:FORWARD ACCEPT [0:0]\n:OUTPUT ACCEPT [0:0]\n:POSTROUTING ACCEPT [0:0]\n-A PREROUTING -j MARK --set-xmark 0x1/0xffffffff\nCOMMIT\n*filter\n:INPUT ACCEPT [0:0]\n:FORWARD DROP [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT",
            False,
        ),
        # And so does one with a policy that is not ACCEPT.
        (
            r"*raw\n:PREROUTING DROP [0:0]\n:OUTPUT ACCEPT [0:0]\nCOMMIT\n*filter\n:INPUT ACCEPT [0:0]\n:FORWARD DROP [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT",
            False,
        ),
    ],
    ids=[
        "counters",
        "match-differs",
        "policy-differs",
        "legacy-empty-mangle-first",
        "mangle-with-a-rule",
        "raw-with-drop-policy",
    ],
)
def test_the_fence_reads_back_rule_by_rule_against_iptables_own_save(live, ok):
    out = _run(
        _READBACK
        + r"""
LIVE=$1
if want=$(ns_filter_matches "$RENDER"); then echo MATCH; printf '%s\n' "$want"; else echo DIFF; fi
cat "$CALLS"; [ "$(cat "$T/restored")" = "$RENDER" ] && echo RESTORED-THE-RENDER
""",
        live,
    )
    lines = out.splitlines()
    assert lines[0] == ("MATCH" if ok else "DIFF")
    if ok:
        assert lines[1:3] == ["## iptables", "*filter"]
        assert "-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP" in lines
    # The scratch namespace goes again on every path.
    assert lines[-3:] == ["ip netns add cashpilot-vm-check", "ip netns del cashpilot-vm-check", "RESTORED-THE-RENDER"]


@pytest.mark.parametrize("failing", ["none", "iptables-save", "ip6tables-save", "nft -s", "ip -o link show"])
def test_a_firewall_read_that_fails_never_reads_back_as_a_match(failing):
    # The same read fails in the scratch namespace and in the live one. With
    # its output taken as it came, both reduce to the same headings, which
    # match: the guard would save that as golden and raise the link.
    out = _run(
        _READBACK
        + r"""
FAILING=$1; LIVE=$CHECKED
has() { case "$1" in *-legacy-* | *-nft-*) return 1 ;; esac; }
ip() {
  case "$*" in
    *"$FAILING"*) echo "cannot read" >&2; return 1 ;;
    "netns add cashpilot-vm-check" | "netns del cashpilot-vm-check") : ;;
    *iptables-restore) cat >/dev/null ;;
    *" iptables-save") printf '%b\n' "# Generated" "$CHECKED" ;;
    *" ip6tables-save") printf '%s\n' '*filter' ':INPUT ACCEPT [0:0]' COMMIT ;;
    *" nft -s list ruleset") echo "table ip x {}" ;;
    *" ip -o link show") echo "1: lo: <LOOPBACK,UP> mtu 65536" ;;
    *" ip -o addr show") echo "1: lo inet 127.0.0.1/8 scope host lo" ;;
    *" rule show") echo "0: from all lookup local" ;;
    *" route show table all") echo "local 127.0.0.1 dev lo table local" ;;
    *" sysctl -n "*) echo 1 ;;
    *) return 1 ;;
  esac
}
ns_filter_matches "$RENDER" >/dev/null && echo MATCH || echo DIFF
ns_fingerprint >/dev/null && echo FINGERPRINT || echo NO-FINGERPRINT
""",
        failing,
    )
    if failing == "none":
        assert out.splitlines() == ["MATCH", "FINGERPRINT"]
    elif failing == "ip -o link show":
        assert out.splitlines() == ["MATCH", "NO-FINGERPRINT"]
    else:
        assert out.splitlines() == ["DIFF", "NO-FINGERPRINT"]


@pytest.mark.parametrize("failing", ["none", "-4 -o addr show", "-4 route show table all"])
def test_a_host_read_that_fails_fails_the_render_and_the_overlap_check(failing):
    # The host's addresses and its routes feed the fence's drops and the
    # overlap check. Piped straight into a filter, a failed read reads as
    # none: a fence with drops missing, a network with no overlap.
    body = r"""
FAILING=$1
eval "stub_$(declare -f ip)"
ip() { [ "$*" != "$FAILING" ] || return 1; stub_ip "$@"; }
render_ns_rules >/dev/null && echo RENDERED || echo NO-RENDER
net_conflict 10.213.0 >/dev/null && echo CHECKED || echo NOT-CHECKED
"""
    out = _bash(_DESKTOP_RENDER + body, SCRIPT, "1", failing)
    if failing == "none":
        assert out.splitlines() == ["RENDERED", "CHECKED"]
    elif failing == "-4 -o addr show":
        assert out.splitlines() == ["NO-RENDER", "CHECKED"]
    else:
        assert out.splitlines() == ["NO-RENDER", "NOT-CHECKED"]


def test_the_guard_cuts_when_the_routes_for_the_overlap_check_cannot_be_read():
    body = (
        _GUARD_DESKTOP
        + r"""
touch "$T/up"; path_inputs() { echo p; }; net_conflict() { return 1; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"; [ -e "$T/up" ] && echo UP || echo DOWN
"""
    )
    assert _ok(_desktop(body)).splitlines() == ["rc=1", "cut", "DOWN"]


def test_a_fingerprint_that_could_not_be_read_is_never_a_match():
    # The live fingerprint fails but prints what the golden copy holds (a
    # golden saved from the same failed reads). The guard must not take it
    # for a match and raise the link.
    body = (
        _GUARD_DESKTOP
        + r"""
path_inputs() { echo p; }; net_up() { :; }; apply_ns_rules() { :; }
ns_fingerprint() { echo g; return 1; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"; [ -e "$T/up" ] && echo UP || echo DOWN
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out == ["rc=1", "cut", "DOWN"], out


def test_a_render_iptables_cannot_restore_never_reads_back():
    out = _run(
        _READBACK
        + r"""
LIVE=$CHECKED
ip() { case "$*" in *iptables-restore) cat >/dev/null; return 2 ;; "netns "*) echo "ip $*" >>"$CALLS" ;; esac; }
ns_filter_matches "$RENDER" >/dev/null && echo MATCH || echo DIFF; cat "$CALLS"
"""
    )
    assert out.splitlines() == [
        "DIFF",
        "ip netns del cashpilot-vm-check",
        "ip netns add cashpilot-vm-check",
        "ip netns del cashpilot-vm-check",
    ]


@pytest.mark.parametrize(("extra", "cut"), [(":OUTPUT ACCEPT ", False), ("-A OUTPUT -j ACCEPT", True)])
def test_a_legacy_table_order_or_an_empty_table_is_not_drift(extra, cut):
    # The golden copy holds nat before filter. The live save, on
    # iptables-legacy, lists filter first and an empty raw table that someone
    # touched. Neither moves a packet, so the guest stays connected; a raw
    # table with a rule in it is drift.
    out = _run(
        r"""
EXTRA=$1; GUARD_LOCKED=1; load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }
ns_ready() { :; }; guest_in_ns() { :; }; host_rules_ensure() { :; }; tap_up() { :; }; net_up() { :; }
link_cut() { echo CUT; }; link_connect() { :; }; apply_ns_rules() { :; }
render_ns_rules() { echo rules; }; echo rules >"$STATE/fence.rules"
printf '## links\nlo\n## iptables\n*nat\n:PREROUTING ACCEPT \nCOMMIT\n*filter\n:FORWARD DROP \nCOMMIT\n## iptables-legacy\n' >"$STATE/fence.golden"
ns_fingerprint() {
  printf '## links\nlo\n## iptables\n*filter\n:FORWARD DROP \nCOMMIT\n*raw\n:PREROUTING ACCEPT \n%s\nCOMMIT\n*nat\n:PREROUTING ACCEPT \nCOMMIT\n## iptables-legacy\n' "$EXTRA"
}
guard_pass 2>/dev/null || true
""",
        extra,
    )
    assert ("CUT" in out) is cut


def test_the_golden_copy_holds_iptables_own_reading_never_the_live_one():
    out = _run(
        """
GUARD_LOCKED=1; load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }
ns_ready() { :; }; guest_in_ns() { :; }; host_rules_ensure() { :; }; link_cut() { :; }; link_connect() { :; }
apply_ns_rules() { :; }; ns_base_ok() { :; }
ns_fingerprint() { printf '## links\\nlo\\n## iptables\\nTHE-LIVE-SAVE\\n'; }
ns_filter_matches() { printf '## iptables\\nFROM-THE-SCRATCH-NAMESPACE\\n'; }
guard_pass; cat "$STATE/fence.golden"
"""
    )
    assert out.splitlines() == ["## links", "lo", "## iptables", "FROM-THE-SCRATCH-NAMESPACE"]


@needs_flock
@pytest.mark.parametrize("desktop", [True, False])
def test_every_cut_and_repair_is_recorded_for_the_page(desktop):
    body = (
        _GUARD_DESKTOP
        + r"""
DESKTOP=$1; net_up() { :; }; touch "$T/up"
ns_fingerprint() { if [ -e "$T/drift" ]; then echo drift; else echo g; fi; }
apply_ns_rules() { rm -f "$T/drift"; }
for i in 1 2 3 4 5 6 7; do touch "$T/drift"; guard_pass; done
if [ -f "$RUN_DIR/cuts.json" ]; then cat "$RUN_DIR/cuts.json" "$RUN_DIR/last_cut.json"; else echo NO-CUTS; fi
echo "gen=$(gen_read)"
"""
    )
    out = _ok(_desktop(body, "1" if desktop else "0")).splitlines()
    if not desktop:
        assert out == ["NO-CUTS", "gen=0"]
        return
    cuts, last = json.loads(out[0]), json.loads(out[1])
    # The last 5, each a cut and a repair inside one pass that ended ok.
    assert len(cuts) == 5 and last == cuts[-1]
    assert all(c["reason"].startswith("drift; the fence was written back") and isinstance(c["at"], int) for c in cuts)
    # Each repair voids the last proof.
    assert out[2] == "gen=7"


@needs_flock
@pytest.mark.parametrize("marker", ["leak", "stopped", "none"])
def test_a_leak_or_a_stop_keeps_the_guests_link_down(marker):
    body = (
        _GUARD_DESKTOP
        + r"""
[ "$1" = none ] || touch "$STATE/$1"
guard_pass; cat "$CALLS"
"""
    )
    assert _ok(_desktop(body, marker)).split() == (["connect"] if marker == "none" else ["cut"])


@needs_flock
@pytest.mark.parametrize("disk", ["writable", "unwritable"])
def test_a_stop_whose_marker_the_disk_refuses_is_held_under_run_until_start(disk):
    # Stop's marker cannot be written to the disk (full, read-only). The
    # guard must still keep the link down while the unit stops and after,
    # and must not start a guest it had halted; Start takes the hold back.
    body = r"""
DISK=$1; log() { :; }; warn() { :; }; guest_in_ns() { :; }; write_status() { :; }; guard_pass() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; [ "$1" = show ] && echo inactive; return 0; }
nsx() {
  case "$*" in
    "ip link set cpvm-tap down") touch "$T/down" ;;
    "ip -o link show cpvm-tap") if [ -e "$T/down" ]; then echo "5: cpvm-tap: <BROADCAST>"; else echo "5: cpvm-tap: <BROADCAST,UP>"; fi ;;
  esac
  return 0
}
[ "$DISK" = writable ] || ln -s "$T/gone/stopped" "$STATE/stopped"
rc=0; desktop_stop 2>/dev/null || rc=$?; echo "stop rc=$rc"
guest_held_down && echo HELD || echo NOT-HELD
: >"$T/calls"; guest_restart_if_wanted; grep -c start "$T/calls" || true
guest_confirmed_running() { return 0; }
desktop_start >/dev/null 2>&1 || true
guest_held_down && echo HELD || echo NOT-HELD
"""
    assert _ok(_desktop(body, disk)).splitlines() == ["stop rc=0", "HELD", "0", "NOT-HELD"]


@needs_flock
def test_start_takes_back_a_leaks_hold():
    body = r"""
need_root() { :; }; load_conf() { :; }; systemctl() { :; }; guard_pass() { :; }; write_status() { :; }
guest_confirmed_running() { return 0; }
touch "$STATE/leak" "$STATE/stopped"; (main start); ls "$STATE"
"""
    assert _ok(_desktop(body)).split() == []


@needs_flock
def test_a_route_that_takes_the_guests_network_later_cuts_it():
    body = (
        """eval "$(declare -f net_conflict | sed 's/^net_conflict/real_net_conflict/')"\n"""
        + _GUARD_DESKTOP
        + r"""
touch "$T/up"; path_inputs() { echo p; }; host_addrs() { echo 192.168.1.10; }
net_conflict() { real_net_conflict "$@"; }
ip() {
  [ "$*" != "-4 route show default table main" ] || return 0
  [ "$*" = "-4 route show table all" ] || return 1
  # The guest's own veth: never a conflict.
  echo "10.213.0.4/30 dev cpvm-host proto kernel scope link src 10.213.0.5"
  echo "local 10.213.0.5 dev cpvm-host table local proto kernel scope host src 10.213.0.5"
  [ -e "$T/vpn" ] && echo "10.213.0.0/29 dev tun0 proto static"
  true
}
guard_pass; echo "first rc=$?"
touch "$T/vpn"; rc=0; guard_pass || rc=$?; echo "then rc=$rc"; cat "$CALLS"; sed -n 2p "$RUN_DIR/guard.state"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out[:3] == ["first rc=0", "then rc=1", "cut"]
    assert "10.213.0.0/29" in out[3]


@pytest.mark.parametrize(
    ("setup", "due"),
    [
        ("", True),  # never proven
        ("proof 3 true 0", False),
        ("proof 2 true 0", True),  # another gen
        ("proof 3 false 100", False),  # failed, retried after 5 minutes
        ("proof 3 false 400", True),
        ("proof 3 true 21700", True),  # older than 6 h
        ("proof 2 true 0; attempt 100 3", False),  # timed out for this gen: wait
        ("proof 2 true 0; attempt 400 3", True),
        ("proof 2 true 0; attempt 100 2", True),  # dropped for an old gen
        # The clock went back since: the time says nothing about the age.
        ("proof 3 true -4000", True),
        ("proof 3 false -4000", True),
        ("proof 2 true 0; attempt -4000 3", True),
    ],
)
def test_when_the_guard_starts_a_proof(setup, due):
    body = r"""
now=$(date +%s); echo 3 >"$RUN_DIR/gen"
uptime_now() { echo 100000.25; }
proof() {
  printf '{"checked_at": %s, "gen": %s, "ok": %s, "leak": false, "earners": 0, "lines": []}\n' "$((now - $3))" "$1" "$2" >"$RUN_DIR/proof.json"
  echo "$((now - $3)) $1 $((100000 - $3)).10" >"$RUN_DIR/proof.up"
}
attempt() { echo "$((now - $1)) $2" >"$RUN_DIR/proof.attempt"; }
eval "$1"
proof_due && echo due || echo wait
"""
    assert _ok(_desktop(body, setup)).strip() == ("due" if due else "wait")


@pytest.mark.parametrize(
    ("tap", "body", "starts"),
    [
        ("up", '{"client_id": "c-1", "docker_available": true}', True),
        ("up", '{"client_id": "c-1", "docker_available": false}', False),
        ("down", '{"client_id": "c-1", "docker_available": true}', False),
    ],
)
def test_the_guard_starts_a_proof_only_when_the_guest_is_up_and_docker_is_ready(tap, body, starts):
    script = r"""
is_unraid() { return 1; }  # a systemd host, even on an Unraid test runner
TAPS=$1; BODY=$2; echo yes >"$STATE/provisioned"
tap_up() { [ "$TAPS" = up ]; }; worker_status_body() { printf '%s' "$BODY"; }; proof_due() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
proof_if_due; cat "$T/calls" 2>/dev/null || true
"""
    out = _ok(_desktop(script, tap, body)).strip()
    assert out == ("systemctl start --no-block cashpilot-vm-proof.service" if starts else "")


_PROOF = r"""
echo yes >"$STATE/provisioned"; echo 4 >"$RUN_DIR/gen"; echo 7 >"$RUN_DIR/cut.count"; CALLS=$T/calls; : >"$CALLS"
tap_up() { :; }; tap_state() { echo up; }; log() { :; }; write_status() { :; }; guard_cut() { echo "cut $1" >>"$CALLS"; }
selftest_once() { SELFTEST_LINES=$LINES; [ "$MOVE" = yes ] && { link_lock; gen_bump; link_unlock; }; [ "$RC" = 0 ]; }
"""


@pytest.mark.parametrize("case", ["green", "moved", "leak"])
def test_the_proof_writes_its_result_for_the_gen_it_started_with(case):
    lines = {
        "green": "ok    lan-gateway 192.168.1.1:53 blocked (reachable from outside the fence)\n      managed containers: 2\n",
        "moved": "ok    lan-gateway 192.168.1.1:53 blocked (reachable from outside the fence)\n",
        "leak": "FAIL  host 192.168.1.10:47801 answered the guest (reached)\n      managed containers: 0\n",
    }[case]
    body = (
        _PROOF
        + r"""
(proof_desktop)
cat "$RUN_DIR/proof.json" 2>/dev/null || echo NO-RESULT
read -r _ g <"$RUN_DIR/proof.attempt"; echo "attempt=$g"
[ -e "$RUN_DIR/proof.running" ] && echo STILL-RUNNING; [ -e "$STATE/leak" ] && echo HELD; cat "$CALLS"
"""
    )
    env = {"LINES": lines, "MOVE": "yes" if case == "moved" else "no", "RC": "1" if case == "leak" else "0"}
    out = _ok(_desktop(body, env=env)).splitlines()
    if case == "moved":
        # gen moved during the run: the result is for rules no longer in force.
        assert out == ["NO-RESULT", "attempt=4"]
        return
    proof = json.loads(out[0])
    assert proof["gen"] == 4 and isinstance(proof["checked_at"], int)
    assert proof["lines"] == [ln for ln in lines.splitlines() if ln]
    if case == "green":
        assert (proof["ok"], proof["leak"], proof["earners"]) == (True, False, 2)
        assert out[1:] == ["attempt=4"]
    else:
        assert (proof["ok"], proof["leak"], proof["earners"]) == (False, True, 0)
        assert out[1:] == ["attempt=4", "HELD", "cut the proof found a leak"]


def test_a_proof_stops_its_guest_calls_at_its_90_second_deadline():
    # Each call to the guest ends by the deadline, and none starts after it,
    # so slow calls cannot carry the run on to systemd's kill at 120 s.
    out = _run(
        r"""
timeout() { echo "timeout $4"; }
PROOF_DEADLINE=$((SECONDS + 7)) GUEST_SSH_TIMEOUT=30 guest_ssh true
PROOF_DEADLINE=$((SECONDS + 70)) GUEST_SSH_TIMEOUT=30 guest_ssh true
rc=0; PROOF_DEADLINE=$((SECONDS - 1)) guest_ssh true || rc=$?; echo "past rc=$rc"
GUEST_SSH_TIMEOUT=30 guest_ssh true
"""
    )
    first, *rest = out.splitlines()
    assert first in ("timeout 7", "timeout 6")
    assert rest == ["timeout 30", "past rc=124", "timeout 30"]


def test_the_proof_runs_its_probes_under_its_deadline():
    body = (
        _PROOF
        + r"""
selftest_once() { SELFTEST_LINES=$LINES; echo "left=$((PROOF_DEADLINE - SECONDS))" >"$T/deadline"; }
(proof_desktop); cat "$T/deadline"
"""
    )
    out = _ok(_desktop(body, env={"LINES": "ok    x\n", "MOVE": "no", "RC": "0"})).split()
    assert out[-1] in ("left=90", "left=89")


def test_a_proof_that_hits_90_seconds_proves_nothing():
    body = (
        _PROOF
        + r"""
selftest_once() { SELFTEST_LINES=$LINES; SECONDS=$((SECONDS + 91)); }
(proof_desktop); python3 -c 'import json,sys; p=json.load(open(sys.argv[1])); print(p["ok"], p["lines"][-1])' "$RUN_DIR/proof.json"
"""
    )
    out = _ok(_desktop(body, env={"LINES": "ok    x\n", "MOVE": "no", "RC": "0"})).strip()
    assert out == "False FAIL  the proof took 90 s or more, so it proves nothing"


@pytest.mark.parametrize(
    ("count", "table", "want", "rc"),
    [
        ("1", False, "FAIL  1 managed containers run in the guest without its own LAN fence", 1),
        ("fail", False, "FAIL  the managed containers in the guest could not be counted", 1),
        ("0", False, "note  the guest's own LAN fence appears with the first earner", 0),
        ("1", True, "ok    the guest's own LAN fence (table ip cashpilot) is in place", 0),
    ],
)
def test_the_proof_needs_the_guests_lan_fence_once_an_earner_runs(count, table, want, rc):
    body = r"""
COUNT=$1; TABLE=$2
guest_ssh() {
  case "$*" in
    *"docker info"*) echo "runc runsc runsc-hostnet" ;;
    *"docker ps -aq --filter label=cashpilot.managed=true"*)
      [ "$COUNT" = fail ] && return 255
      for ((i = 0; i < COUNT; i++)); do echo "c0ffee$i"; done ;;
    *"nft list table ip cashpilot"*) [ "$TABLE" = yes ] ;;
  esac
}
rc=0; guest_layers || rc=$?; echo "rc=$rc"
"""
    out = _ok(_desktop(body, count, "yes" if table else "no"))
    assert want in out and f"rc={rc}" in out


def test_server_mode_keeps_the_lan_fence_a_note_without_earners_counted():
    out = _run(
        """
guest_ssh() { case "$*" in *"docker info"*) echo "runsc-hostnet" ;; *"nft list"*) return 1 ;; esac; }
guest_layers
"""
    )
    assert "note  the guest's own LAN fence appears with the first earner" in out
    assert "managed containers" not in out


@needs_flock
def test_the_guard_counts_earners_and_an_unread_count_after_none_moves_gen():
    body = r"""
echo yes >"$STATE/provisioned"; tap_up() { :; }
guest_ssh() { [ "$READ" = fail ] && return 255; printf '%b' "$READ"; }
for READ in fail fail '' 'c1\n' 'c1\nc2\n' fail 'c1\n'; do
  guard_earners; echo "$(gen_read) $(cat "$RUN_DIR/earners")"
done
"""
    assert _ok(_desktop(body)).splitlines() == [
        "1 0 unknown",  # the last known count was 0: a proof with no earners is void
        "1 0 unknown",  # once
        "1 0",
        "2 1",  # the first earner
        "2 2",
        "2 2 unknown",  # it was not 0: the proof saw the earners
        "2 1",
    ]


def _selftest_desktop(controls: str, desktop: bool) -> tuple[int, str, str]:
    body = rf"""
DESKTOP=$1; UI_IP=192.168.1.50; UI_PORT=8080
probe_targets() {{ printf '%s\n' "host 192.168.1.10 47801" "lan-gateway 192.168.1.1 53"; }}
run_controls() {{ cat >/dev/null; printf '%b' '{controls}'; }}
run_probes_from_guest() {{
  if [ "$(cat)" = "192.168.1.50 8080" ]; then echo "192.168.1.50 8080 reached"; else printf '%s\n' "192.168.1.10 47801 blocked" "192.168.1.1 53 blocked"; fi
}}
canary_start() {{ :; }}; worker_status_ok() {{ :; }}; guest_ssh() {{ :; }}; guest_layers() {{ echo "ok    gVisor"; }}
rc=0; selftest_once quiet || rc=1
printf '%s %s\n%s' "$rc" "$SELFTEST_LIVE/$SELFTEST_ANSWERED" "$SELFTEST_LINES"
"""
    first, lines = _ok(_desktop(body, "1" if desktop else "0")).split("\n", 1)
    rc, counts = first.split()
    return int(rc), counts, lines


def test_a_host_target_whose_own_listener_is_dead_fails_the_desktop_proof():
    rc, counts, lines = _selftest_desktop("192.168.1.1 53 live\\n192.168.1.10 47801 blocked\\n", True)
    assert rc == 1 and counts == "1/0"
    assert "FAIL  host 192.168.1.10:47801 blocked, but its listener did not answer" in lines
    assert "ok    desktop-worker http://10.213.0.6:8081/api/status answered with a client id" in lines
    assert "ui " not in lines
    # The control: with the listener live it is green.
    rc, _, lines = _selftest_desktop("192.168.1.1 53 live\\n192.168.1.10 47801 live\\n", True)
    assert rc == 0, lines
    # Server mode keeps today's skip.
    rc, _, lines = _selftest_desktop("192.168.1.1 53 live\\n192.168.1.10 47801 blocked\\n", False)
    assert rc == 0 and "skip  host 192.168.1.10:47801" in lines


def test_the_proof_listens_on_one_free_port_of_each_host_address_and_the_veth():
    body = r"""
host_addrs() { printf '%s\n' 192.168.1.10 100.101.102.103; }
ss() {
  case "$*" in
    *":47801") echo "LISTEN 0 4096 0.0.0.0:47801 0.0.0.0:*" ;;
    *":47802") [ -s "$T/canaries" ] && cat "$T/canaries" ;;
  esac
}
systemd-socket-activate() { echo "$*" >>"$T/canaries"; }
ip() { :; }
canary_start; echo "port=$CANARY_PORT"; sort "$T/canaries"
all_probe_targets | grep '^host'
"""
    assert _ok(_desktop(body)).splitlines() == [
        "port=47802",
        "-l 10.213.0.5:47802 --accept /bin/true",
        "-l 100.101.102.103:47802 --accept /bin/true",
        "-l 192.168.1.10:47802 --accept /bin/true",
        "host 192.168.1.10 47802",
        "host 100.101.102.103 47802",
        "host-veth 10.213.0.5 47802",
    ]


def test_desktop_mode_has_no_hole_so_no_target_is_left_out():
    body = r"""
unset UI_IP UI_PORT; ip() { :; }; ss() { :; }; host_addrs() { echo 192.168.1.10; }
probe_targets | cut -d' ' -f1 | sort -u | tr '\n' ' '
"""
    assert _ok(_desktop(body)).split() == ["host", "host-veth", "metadata", "namespace-gateway", "tailnet-dns"]


_RED_RUN = r"""
MODE=$1; RED=$2; DESKTOP=$MODE; UI_IP=192.168.1.50; UI_PORT=8080; CALLS=$T/calls; : >"$CALLS"
need_root() { :; }; load_conf() { :; }; guest_pid() { echo 1; }; tap_up() { :; }; flock() { :; }; save_selftest() { :; }
ns_fingerprint() { echo golden; }; echo golden >"$STATE/fence.golden"; echo 1 >"$RUN_DIR/cut.count"
nsx() { echo "nsx $*" >>"$CALLS"; }
iptables() { echo "iptables $*" >>"$CALLS"; }
guard_pass() { touch "$T/repaired"; GUARD_LOCKED=1; }
probe_targets() { printf '%s\n' "lan-gateway 192.168.1.1 53" "namespace-gateway 10.213.0.1 22"; }
run_controls() { cat >/dev/null; printf '%s\n' "192.168.1.1 53 live" "10.213.0.1 22 live"; }
run_probes_from_guest() {
  local in; in=$(cat)
  if [ "$in" = "192.168.1.50 8080" ]; then echo "192.168.1.50 8080 reached"
  elif [ -e "$T/repaired" ]; then printf '%s\n' "192.168.1.1 53 blocked" "10.213.0.1 22 blocked"
  else printf '%b' "$RED"; fi
}
canary_start() { :; }; worker_status_ok() { :; }; guest_ssh() { :; }; guest_layers() { echo "ok    gVisor"; }
rc=0; (cmd_verify --prove-red) >"$T/out" 2>&1 || rc=$?
echo "RC=$rc"; grep -c 'RED FAILED' "$T/out" || true; grep cpvm:red-test "$CALLS"
"""


@pytest.mark.parametrize("desktop", [False, True])
@pytest.mark.parametrize(
    ("red", "ok"),
    [
        (r"192.168.1.1 53 reached\n10.213.0.1 22 refused\n", True),
        # One target with a live control stayed blocked with the fence open:
        # today's any-one rule passes this.
        (r"192.168.1.1 53 reached\n10.213.0.1 22 blocked\n", False),
    ],
)
def test_the_red_run_needs_every_live_target_to_answer_through_the_opened_fence(desktop, red, ok):
    out = _ok(_desktop(_RED_RUN, "1" if desktop else "0", red)).splitlines()
    assert out[:2] == (["RC=0", "0"] if ok else ["RC=1", "1"])
    opened = out[2:]
    # namespace-gateway sits behind the namespace's INPUT chain.
    assert "nsx iptables -I INPUT 1 -i cpvm-tap -m comment --comment cpvm:red-test -j ACCEPT" in opened
    assert "iptables -w 10 -I CPVM-IN 1 -i cpvm-host -m comment --comment cpvm:red-test -j ACCEPT" in opened
    # Desktop mode's uplink-only and DNAT drops are opened too; server mode has neither.
    fwd = "iptables -w 10 -I CPVM-FWD 1 -i cpvm-host -m comment --comment cpvm:red-test -j ACCEPT"
    assert (fwd in opened) is desktop
    # A target off the uplink (tailnet-dns through tailscale0) needs NAT on
    # its own device too, or its reply never comes back. Server mode has it.
    masq = "iptables -w 10 -t nat -I CPVM-POST 1 -s 10.213.0.4/30 ! -o cpvm-host -m comment --comment cpvm:red-test -j MASQUERADE"
    assert (masq in opened) is desktop


@pytest.mark.parametrize(
    "left",
    [
        '[ "$*" = "-w 10 -S CPVM-FWD" ] && echo "-A CPVM-FWD -i cpvm-host -m comment --comment cpvm:red-test -j ACCEPT"',
        '[ "$*" = "-w 10 -t nat -S CPVM-POST" ] && echo "-A CPVM-POST -s 10.213.0.4/30 ! -o cpvm-host -m comment --comment cpvm:red-test -j MASQUERADE"',
    ],
    ids=["forward", "nat"],
)
def test_the_red_run_is_not_back_while_desktop_forwarding_is_still_open(left):
    body = _RED_RUN.replace(
        'iptables() { echo "iptables $*" >>"$CALLS"; }',
        'iptables() { echo "iptables $*" >>"$CALLS"; ' + left + "; return 0; }",
    )
    out = _ok(_desktop(body, "1", r"192.168.1.1 53 reached\n10.213.0.1 22 refused\n")).splitlines()
    assert out[0] == "RC=1"


@pytest.mark.parametrize("hold", [False, True])
def test_the_servers_self_test_runs_in_the_proof_under_its_own_lock(hold):
    # Drift checks never wait for the probes, and nothing probes an open fence.
    out = _run(
        """
HOLD=$1; CALLS=$(mktemp); RUN_DIR=$(mktemp -d); load_conf() { :; }; log() { :; }
echo yes >"$STATE/provisioned"; tap_up() { :; }; tap_state() { echo up; }; echo 0 >"$RUN_DIR/cut.count"
hold_is_live() { [ "$HOLD" = yes ]; }
flock() { echo "flock $*" >>"$CALLS"; }
selftest_once() { echo "probes guard_locked=$GUARD_LOCKED" >>"$CALLS"; SELFTEST_LINES="ok x"; }
save_selftest() { echo "saved $1" >>"$CALLS"; }
cmd_proof; cat "$CALLS"
""",
        "yes" if hold else "no",
    )
    # The fence is looked at before and after the probes and after the save,
    # never waited for.
    want = ["flock -n 7", "flock -n 8", "probes guard_locked=0", "flock -n 8", "saved 0", "flock -n 8"]
    assert out.splitlines() == (["flock -n 7"] if hold else want)


@pytest.mark.skipif(sys.platform != "linux", reason="/dev/fd lists the process's own descriptors on Linux")
def test_the_unraid_proof_does_not_keep_the_guard_lock():
    # On Unraid the proof starts detached from the guard pass, which holds the
    # guard lock on fd 9. A proof that inherits fd 9 keeps that lock through
    # its probes, and every guard pass in that time gives up after 50 s.
    out = _run(
        r"""
T=$(mktemp -d)
printf '#!/bin/sh\nls /dev/fd >"%s/fds"\n' "$T" >"$T/bin"; chmod +x "$T/bin"
BIN="$T/bin"; is_unraid() { :; }; setsid() { "$@"; }
exec 9>"$T/lock"
proof_start; wait
cat "$T/fds"
"""
    ).split()
    assert "0" in out  # the child really listed its descriptors
    assert "9" not in out


@pytest.mark.parametrize("change", ["none", "rewrite", "cut"])
def test_a_server_selftest_over_a_fence_that_changed_is_run_again_not_saved(change):
    # The self-test no longer holds the guard's lock. A pass that rewrote the
    # fence or cut the guest during the probes would make the UI show a RED
    # (or green) about neither fence.
    out = _run(
        """
CHANGE=$1; CALLS=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }; echo 1 >"$RUN_DIR/selftest.last"
echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
tap_up() { [ ! -e "$RUN_DIR/cut" ]; }
tap_state() { if [ -e "$RUN_DIR/cut" ]; then echo down; else echo up; fi; }; echo 0 >"$RUN_DIR/cut.count"
selftest_once() {
  case "$CHANGE" in rewrite) echo new >"$STATE/fence.rules" ;; cut) touch "$RUN_DIR/cut" ;; esac
  SELFTEST_LINES="ok x"
}
save_selftest() { echo "saved $1" >>"$CALLS"; }
guest_ssh() { echo "guest $1" >>"$CALLS"; }
proof_server; cat "$CALLS"; [ -e "$RUN_DIR/selftest.last" ] && echo WAITS-THE-GAP || echo RUNS-NEXT-PASS
""",
        change,
    )
    if change == "none":
        assert out.splitlines() == ["saved 0", "WAITS-THE-GAP"]
    else:
        assert out.splitlines() == ["RUNS-NEXT-PASS"]


@pytest.mark.parametrize("change", ["none", "cut-and-repair"])
def test_a_server_selftest_across_a_cut_and_repair_is_run_again_not_saved(change):
    # A guard pass that finds drift cuts the guest, writes the same fence back
    # and raises the link while the probes run: the files and the tap read the
    # same at both ends, but the result is about neither fence.
    out = _run(
        """
CHANGE=$1; CALLS=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }; echo 1 >"$RUN_DIR/selftest.last"
echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"; echo 0 >"$RUN_DIR/cut.count"
nsx() {
  case "$*" in
    *"link set"*" down") touch "$RUN_DIR/down" ;;
    *"link set"*" up") rm -f "$RUN_DIR/down" ;;
    *"link show"*) if [ -e "$RUN_DIR/down" ]; then echo "5: cpvm-tap: <BROADCAST> mtu 1500"; else echo "5: cpvm-tap: <BROADCAST,UP> mtu 1500"; fi ;;
  esac
}
guest_in_ns() { :; }
selftest_once() {
  if [ "$CHANGE" = cut-and-repair ]; then link_cut; guard_connect; fi
  SELFTEST_LINES="ok x"
}
save_selftest() { echo "saved $1" >>"$CALLS"; }
guest_ssh() { echo "guest $1" >>"$CALLS"; }
proof_server; cat "$CALLS"; [ -e "$RUN_DIR/selftest.last" ] && echo WAITS-THE-GAP || echo RUNS-NEXT-PASS
""",
        change,
    )
    if change == "none":
        assert out.splitlines() == ["saved 0", "WAITS-THE-GAP"]
    else:
        assert out.splitlines() == ["RUNS-NEXT-PASS"]


@pytest.mark.parametrize("event", ["link_cut", "net_up"])
def test_every_event_that_lowers_the_tap_moves_the_cut_count_before_and_after(event):
    # A proof samples the count and the tap at each end. A count that moved
    # only before the tap went down (link_cut), or not at all (net_up), reads
    # the same at a proof's end as at a start taken just before the lower.
    # The count is seeded, so a count that went up and back (7, 8, 7) is
    # caught: it must rise at the lower and again by the end.
    out = _run(
        """
EVENT=$1; T=$(mktemp -d); RUN_DIR=$T/run; mkdir -p "$RUN_DIR"; log() { :; }; warn() { :; }
count() { cat "$RUN_DIR/cut.count" 2>/dev/null || echo none; }
nsx() {
  case "$*" in
    "ip link set cpvm-tap down") count >>"$T/at-lower"; touch "$T/down" ;;
    "ip -o link show cpvm-tap") if [ -e "$T/down" ]; then echo "5: cpvm-tap: <BROADCAST>"; else echo "5: cpvm-tap: <BROADCAST,UP>"; fi ;;
  esac
  return 0
}
guest_in_ns() { :; }; ns_exists() { :; }; sysctl() { :; }; ip() { [ "$*" != "link show cpvm-ns" ]; }; host_rules_ensure() { :; }
ns_inode() { echo 4026532111; }
echo 7 >"$RUN_DIR/cut.count"; count >"$T/before"
"$EVENT"
echo "$(cat "$T/before") | $(tr '\n' ' ' <"$T/at-lower")| $(count)"
""",
        event,
    )
    # Every lower is noted. link_cut moves the count before its one lower;
    # net_up lowers once before its lock, so that lower sees the count as it
    # was, and again in its locked setup, after the first move.
    want = {"link_cut": "7 | 8 | 9", "net_up": "7 | 7 8 | 9"}[event]
    assert " ".join(out.split()) == want, out


@pytest.mark.parametrize("change", ["none", "cut-after-the-tap-read"])
def test_a_server_selftest_that_saw_the_tap_up_just_before_a_cut_is_run_again(change):
    # The proof reads the count, then the tap (up), and a cut lowers it right
    # after: the probes start with the tap down and end after the repair
    # raised it again. The tap reads up at both ends, so only the count
    # noted before the tap read shows that cut. The count is seeded, so the
    # snapshot is taken and the probes run; "none" is the control that saves.
    out = _run(
        """
CHANGE=$1; CALLS=$(mktemp); T=$(mktemp -d); RUN_DIR=$T/run; mkdir -p "$RUN_DIR"; log() { :; }
echo 1 >"$RUN_DIR/selftest.last"; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
echo 0 >"$RUN_DIR/cut.count"
nsx() {
  case "$*" in
    *"link set"*" down") touch "$T/down" ;;
    *"link set"*" up") rm -f "$T/down" ;;
    *"link show"*) if [ -e "$T/down" ]; then echo "5: cpvm-tap: <BROADCAST>"; else echo "5: cpvm-tap: <BROADCAST,UP>"; fi ;;
  esac
}
guest_in_ns() { :; }
eval "orig_$(declare -f tap_state)"
tap_state() {
  orig_tap_state
  if [ "$CHANGE" != none ] && [ ! -e "$T/once" ]; then
    touch "$T/once"; echo "cut after the tap read" >>"$CALLS"; link_cut >/dev/null
  fi
}
selftest_once() {
  echo probes >>"$CALLS"
  if [ "$CHANGE" != none ]; then link_lock && guard_connect && link_unlock; fi
  SELFTEST_LINES="ok x"
}
save_selftest() { echo "saved $1" >>"$CALLS"; }
proof_server; cat "$CALLS"; [ -e "$RUN_DIR/selftest.last" ] && echo WAITS-THE-GAP || echo RUNS-NEXT-PASS
""",
        change,
    )
    if change == "none":
        assert out.splitlines() == ["probes", "saved 0", "WAITS-THE-GAP"]
    else:
        assert out.splitlines() == ["cut after the tap read", "probes", "RUNS-NEXT-PASS"]


@pytest.mark.parametrize("change", ["none", "cut-during-the-save"])
def test_a_server_selftest_saved_across_a_cut_is_taken_back_from_the_guest(change):
    # The guest took the result, but a cut came while it was written: the
    # worker would report a result about the old fence as the current one
    # until the next run. It is taken back, and the request stays.
    out = _run(
        """
CHANGE=$1; CALLS=$(mktemp); T=$(mktemp -d); RUN_DIR=$T/run; mkdir -p "$RUN_DIR"; log() { :; }
echo 1 >"$RUN_DIR/selftest.last"; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
echo 0 >"$RUN_DIR/cut.count"; tap_state() { echo up; }
selftest_once() { SELFTEST_LINES="ok x"; }
save_selftest() {
  echo "saved $1" >>"$CALLS"; echo saved >"$RUN_DIR/selftest.json"
  if [ "$CHANGE" != none ]; then link_lock && cut_count_bump && link_unlock; fi
}
guest_ssh() { echo "guest $*" >>"$CALLS"; }
proof_server; cat "$CALLS"; [ -e "$RUN_DIR/selftest.json" ] && echo HOST-COPY
[ -e "$RUN_DIR/selftest.last" ] && echo WAITS-THE-GAP || echo RUNS-NEXT-PASS
""",
        change,
    )
    if change == "none":
        assert out.splitlines() == ["saved 0", "HOST-COPY", "WAITS-THE-GAP"]
    else:
        assert out.splitlines() == ["saved 0", "guest sudo rm -f /run/cashpilot-vm/selftest.json", "RUNS-NEXT-PASS"]


def test_a_server_selftest_the_guest_never_got_keeps_the_uis_request():
    # The write into the guest fails after the last tap check: the worker
    # never sees the result, so the request stays and the next pass retries.
    # The last run started just now, so the 5-minute gap is in force: the
    # failed write must clear it, or the guard's next pass waits out the gap
    # instead of running the request again.
    out = _run(
        """
CALLS=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }; FAIL_SAVE=1
load_conf() { :; }; GUARD_LOCKED=1; echo provisioned >"$STATE/provisioned"
echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"; : >"$RUN_DIR/selftest.pending"
date +%s >"$RUN_DIR/selftest.last"
tap_up() { :; }; tap_state() { echo up; }; echo 0 >"$RUN_DIR/cut.count"; selftest_once() { SELFTEST_LINES="ok x"; }
guest_ssh() {
  case "$1" in "sudo rm -f "*) return 0 ;; esac
  local n; n=$(wc -c); echo "guest-write fail=$FAIL_SAVE" >>"$CALLS"; [ "$FAIL_SAVE" = 0 ] && echo "saved $n"
}
proof_start() { echo "proof started" >>"$CALLS"; proof_server; }
rc=0; save_selftest 0 </dev/null || rc=$?; echo "save rc=$rc"
proof_server; [ -e "$RUN_DIR/selftest.pending" ] && echo PENDING || echo DONE
FAIL_SAVE=0; selftest_if_asked; [ -e "$RUN_DIR/selftest.pending" ] && echo PENDING || echo DONE
cat "$CALLS"
"""
    )
    assert out.splitlines() == [
        "save rc=1",
        "PENDING",
        "DONE",
        "guest-write fail=1",
        "guest-write fail=1",
        # The guard's next pass, not a direct call, starts the new run.
        "proof started",
        "guest-write fail=0",
    ]


@pytest.mark.skipif(sys.platform != "linux", reason="/dev/full and GNU stat")
@pytest.mark.parametrize("case", ["local-write-fails", "remote-truncated", "good"])
def test_a_server_selftest_clears_the_request_only_once_the_guest_has_all_of_it(case):
    # proof_server calls save_selftest under `if !`, so errexit is off in it.
    # A local write that fails (a full disk: /dev/full) or a guest that got
    # only part of the result must keep the UI's request. The guest's side
    # runs here for real, with its /run under a temp folder; the truncated
    # case hands it only the first 10 bytes.
    out = _run(
        r"""
CASE=$1; T=$(mktemp -d); RUN_DIR=$T/run; G=$T/guest; mkdir -p "$RUN_DIR" "$G"; log() { :; }
echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"; : >"$RUN_DIR/selftest.pending"
tap_up() { :; }; tap_state() { echo up; }; echo 0 >"$RUN_DIR/cut.count"; selftest_once() { SELFTEST_LINES="ok x"; }
[ "$CASE" != local-write-fails ] || ln -s /dev/full "$RUN_DIR/selftest.json"
guest_ssh() {
  local cmd=${1//\/run\/cashpilot-vm/$G}
  case "$CASE" in remote-truncated) head -c 10 ;; *) head -c 65536 ;; esac | ( sudo() { "$@"; }; eval "$cmd" )
}
proof_server
[ -e "$RUN_DIR/selftest.pending" ] && echo PENDING || echo DONE
if [ -f "$G/selftest.json" ]; then
  python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print("GUEST ok=%s" % d["ok"])' "$G/selftest.json" || echo GUEST-BROKEN
else
  echo GUEST-NONE
fi
""",
        case,
    )
    if case == "good":
        assert out.splitlines() == ["DONE", "GUEST ok=True"]
    else:
        assert out.splitlines()[0] == "PENDING", out
        assert "GUEST-BROKEN" not in out


def test_a_dropped_server_selftest_keeps_the_uis_request_while_the_tap_is_down():
    # The guard cut the guest during the probes and the tap is still down, so
    # nothing can be written into the guest. The request must still be there
    # for the first pass after the link is back, without the UI asking again.
    out = _run(
        """
CALLS=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }; GUARD_LOCKED=1
load_conf() { :; }; echo provisioned >"$STATE/provisioned"
echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
ASKED=$(mktemp); echo asked >"$ASKED"
tap_up() { [ ! -e "$RUN_DIR/down" ]; }
tap_state() { if [ -e "$RUN_DIR/down" ]; then echo down; else echo up; fi; }; echo 0 >"$RUN_DIR/cut.count"
guest_ssh() {
  tap_up || return 255
  case "$1" in
    "test -e "*) [ -s "$ASKED" ] ;;
    "sudo rm -f "*) : >"$ASKED" ;;
    "sudo touch "*) echo asked >"$ASKED" ;;
  esac
}
proof_start() { echo started >>"$CALLS"; }
save_selftest() { echo "saved $1" >>"$CALLS"; }
selftest_once() { touch "$RUN_DIR/down"; echo 1 >"$RUN_DIR/cut.count"; SELFTEST_LINES="ok x"; }
selftest_if_asked
proof_server
rm -f "$RUN_DIR/down"
selftest_if_asked
selftest_once() { SELFTEST_LINES="ok x"; }
proof_server
cat "$CALLS"
[ -e "$RUN_DIR/selftest.pending" ] && echo PENDING || echo DONE
"""
    )
    assert out.splitlines() == ["started", "started", "saved 0", "DONE"]


@pytest.mark.parametrize("desktop", [True, False])
def test_the_units_carry_the_proof_and_desktop_modes_network_watcher(desktop):
    body = r"""
DESKTOP=$1; mkdir -p "$T/units"; is_unraid() { return 1; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
svc_install; ls "$T/units" | tr '\n' ' '; echo; grep -h '^\(ExecStart\|ExecStopPost\|Type\|TimeoutStartSec\|Restart\)=' "$T"/units/cashpilot-vm-{proof,netwatch}.service 2>/dev/null || true
# Desktop mode enables them after the path check, from SVC_UNITS.
grep enable "$T/calls" || echo "deferred: ${SVC_UNITS[*]}"
"""
    out = _ok(_desktop(body, "1" if desktop else "0")).splitlines()
    units = out[0].split()
    assert "cashpilot-vm-proof.service" in units
    assert ("cashpilot-vm-netwatch.service" in units) is desktop
    bin_ = next(ln for ln in out if ln.startswith("ExecStart=")).split("=", 1)[1].rsplit(" ", 1)[0]
    # Desktop mode's proof is capped; a server's self-test never was.
    want = ["Type=oneshot", f"ExecStart={bin_} proof", "TimeoutStartSec=" + ("390" if desktop else "infinity")]
    if desktop:
        # A watcher that stops, however it stops, takes its count away.
        want += [f"ExecStart={bin_} netwatch", f"ExecStopPost=-{bin_} netwatch-stop", "Restart=always"]
    assert out[1:-1] == want
    assert out[-1].endswith(
        "cashpilot-vm-guard.timer cashpilot-vm-sleep.service" + (" cashpilot-vm-netwatch.service" if desktop else "")
    )
    assert out[-1].startswith("deferred: " if desktop else "systemctl enable -q ")


def test_the_host_rules_go_back_before_the_render_that_needs_them():
    # The egress lookup leaves through the host's NAT. After a firewall reload
    # flushed it, a pass that renders first could never look the IP up again,
    # and so never reach the repair at its end.
    out = _run(
        """
CALLS=$(mktemp); GUARD_LOCKED=1; load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }
ns_ready() { :; }; guest_in_ns() { :; }; link_cut() { :; }; link_connect() { :; }; tap_up() { :; }
host_rules_ensure() { touch "$RUN_DIR/nat"; echo ensure >>"$CALLS"; }
render_ns_rules() { [ -e "$RUN_DIR/nat" ] || return 1; echo rules; }
echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"; ns_fingerprint() { echo g; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"
"""
    )
    assert out.split() == ["rc=0", "ensure", "ensure"]


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc/uptime")
@needs_flock
@pytest.mark.parametrize("works", [True, False])
def test_the_status_carries_the_guests_own_internet_check(works):
    body = r"""
WORKS=$1; echo yes >"$STATE/provisioned"; tap_up() { :; }; mkdir -p "$DESKTOP_DIR"
guest_ssh() { echo "$*" >"$T/ssh"; [ "$WORKS" = yes ]; }
tap_state() { echo up; }; guest_pid() { echo 1; }; guest_path() { echo "eth0 192.168.1.1"; }; host_addrs() { :; }; ip() { :; }
guard_guest_internet; write_status; cat "$T/ssh"
python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["guest_internet_up"])' "$STATUS_DIR/status.json"
"""
    out = _ok(_desktop(body, "yes" if works else "no")).splitlines()
    assert out[0] == "curl -q -fsS --max-time 5 -o /dev/null https://deb.debian.org/"
    if works:
        assert re.fullmatch(r"\d+(\.\d+)?", out[1]), out
    else:
        assert out[1] == "None"


def test_a_host_without_pgrep_gets_it_with_the_packages():
    # The guard lists the guest's QEMU with pgrep, and a list it cannot read
    # proves no cut, so install puts pgrep in when it is missing.
    body = r"""
is_unraid() { return 1; }  # a systemd host, even on an Unraid test runner
has() { [ "$1" != pgrep ] && [ "$1" != dnf ] && [ "$1" != pacman ]; }; qemu_bin() { echo q; }
pkg_plan; echo "${PKGS[*]}"
"""
    assert "procps" in _ok(_desktop(body)).split()


def test_desktop_mode_needs_systemd_socket_activate_for_its_proof():
    body = r"""
has() { [ "$1" != systemd-socket-activate ]; }; qemu_bin() { echo q; }
(pkg_plan) 2>&1 && echo PLANNED || true
DESKTOP=0; (pkg_plan) && echo SERVER-PLANNED
"""
    out = _ok(_desktop(body))
    assert "systemd-socket-activate" in out and "PLANNED\n" not in out.replace("SERVER-PLANNED", "")
    assert "SERVER-PLANNED" in out


@needs_flock
def test_a_network_change_right_after_the_pass_runs_it_again():
    # net-changed starts the guard, but a guard that runs already queues
    # nothing: the pass itself looks at gen once more as it ends.
    body = (
        _GUARD_DESKTOP
        + r"""
touch "$T/up"; path_inputs() { echo same; }
write_guard_state() { echo "state $1" >>"$CALLS"; }
write_status() { [ -e "$T/once" ] || { touch "$T/once"; gen_bump; }; }
guard_pass; cat "$CALLS"
"""
    )
    assert _ok(_desktop(body)).splitlines() == ["state ok", "state ok"]


def test_the_status_is_written_under_the_short_lock_and_reads_the_tap_before_it():
    # A call into the namespace can hang: never while a cut may wait.
    body = r"""
tap_state() { echo "tap depth=$VERDICT_DEPTH" >>"$T/calls"; echo up; }; guest_word() { echo "guest depth=$VERDICT_DEPTH" >>"$T/calls"; echo running; }
flock() { echo "flock $*" >>"$T/calls"; }; status_json() { echo "json $1 $2 depth=$VERDICT_DEPTH" >>"$T/calls"; echo "{}"; }
write_status; echo "after=$VERDICT_DEPTH fence=$LINK_LOCKED" >>"$T/calls"; cat "$T/calls"
"""
    assert _ok(_desktop(body)).splitlines() == [
        "tap depth=0",
        "guest depth=0",
        "flock -w 2 10",
        "json up running depth=1",
        "after=0 fence=0",
    ]


@pytest.mark.parametrize("desktop", [True, False])
def test_the_guard_stops_a_guest_that_runs_outside_the_fences_namespace(desktop):
    body = (
        _GUARD_DESKTOP
        + r"""
DESKTOP=$1; touch "$T/up"; path_inputs() { echo p; }
guest_in_ns() { [ -e "$T/gone" ]; }
link_cut() { rm -f "$T/up"; touch "$T/gone"; echo cut >>"$CALLS"; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"; sed -n 's/.*"reason": "\([^"]*\)".*/\1/p' "$RUN_DIR/fence.json"
"""
    )
    out = _ok(_desktop(body, "1" if desktop else "0")).splitlines()
    assert out == ["rc=1", "cut", "the guest ran outside the fence's network namespace, so it was stopped"]


@needs_flock
def test_a_fence_rewrite_voids_the_proof_and_a_match_does_not():
    body = (
        _GUARD_DESKTOP
        + r"""
rm -f "$STATE/fence.rules" "$STATE/fence.golden"; path_inputs() { echo p; }
apply_ns_rules() { :; }; ns_base_ok() { :; }; ns_filter_matches() { printf '## iptables\nx\n## iptables-legacy\n'; }
ns_fingerprint() { printf '## links\nlo\n## iptables\nx\n## iptables-legacy\n'; }
guard_pass; echo "written gen=$(gen_read)"
guard_pass; echo "match gen=$(gen_read)"
"""
    )
    assert _ok(_desktop(body)).splitlines() == ["written gen=1", "match gen=1"]


# Two real processes on the real fence lock. Each child sources the script
# and these stubs; they hand off through fifos, never through sleeps. A
# process that would block on a lock first tells the paused one to go on
# (the flock wrapper), so the order of events is forced in both directions.
_TWO_PROCESS_STUBS = r"""
RUN_DIR=$T/run; STATE=$T/state/cashpilot-vm; STATUS_DIR=$T/status; DESKTOP_DIR=$T/desktop; CONF=$T/conf; UNIT_DIR=$T/units
WRAPPER=$T/wrapper; BIN=$T/bin; CONF_DIR=$T/confdir; NETNS_ETC=$T/netns
NET_BASE=10.213.0; derive_net
log() { :; }; warn() { :; }; need_root() { :; }; load_conf() { :; }; pgrep() { return 1; }
nsx() {
  case "$*" in
    "ip link set cpvm-tap down") touch "$T/down" ;;
    "ip link set cpvm-tap up") rm -f "$T/down" ;;
    "ip -o link show cpvm-tap") if [ -e "$T/down" ]; then echo "5: cpvm-tap: <BROADCAST>"; else echo "5: cpvm-tap: <BROADCAST,UP>"; fi ;;
  esac
  return 0
}
# Blocks only after telling the paused process to go on: a wait on a lock
# that process holds would otherwise never end.
blocking_flock_signals() {
  flock() {
    case "$1" in
      -w) command flock -n "${*: -1}" && return 0; echo go >"$T/a.fifo"; command flock "$@" ;;
      *) command flock "$@" ;;
    esac
  }
}
"""

_TWO_PROCESS_PRELUDE = r"""
set -euo pipefail
SCRIPT=$1; MODE=$2; shift 2
source "$SCRIPT"
T=$(mktemp -d); export T
DESKTOP=$MODE
printf '%s\n' "$STUBS" >"$T/stubs.sh"; source "$T/stubs.sh"
mkdir -p "$RUN_DIR" "$STATE" "$STATUS_DIR" "$DESKTOP_DIR"
echo "ab 0" >"$RUN_DIR/net.events"
mkfifo "$T/a.fifo" "$T/main.fifo"
# Held open both ways, so no open of either fifo ever waits for the other side.
exec 4<>"$T/main.fifo" 5<>"$T/a.fifo"
child() { bash -c 'set -euo pipefail; source "$1"; DESKTOP=$2; source "$T/stubs.sh"; eval "$3"' child "$SCRIPT" "$MODE" "$1"; }
"""


def _two_process(body: str, desktop: bool, *args: str) -> str:
    with tempfile.TemporaryDirectory() as tmp:
        out = subprocess.run(
            ["bash", "-c", _TWO_PROCESS_PRELUDE + body, "bash", str(SCRIPT), "1" if desktop else "0", *args],
            capture_output=True,
            text=True,
            check=False,
            timeout=120,
            env={**os.environ, "TMPDIR": tmp, "STUBS": _TWO_PROCESS_STUBS},
        )
    assert out.returncode == 0, out.stdout + out.stderr
    return out.stdout


@needs_flock
def test_a_delayed_cut_count_write_cannot_make_a_proof_accept_across_a_cut():
    # One cutter reads the count (40) and stalls before it writes 41. Another
    # moves it to 41, the proof notes 41 with the tap up, and a cut and repair
    # moves it on while the probes run. The stalled cutter then writes its 41:
    # the proof's two reads match although a cut came between them.
    body = r"""
echo 40 >"$RUN_DIR/cut.count"; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
echo 1 >"$RUN_DIR/selftest.last"
child '
mv() {
  if [ "${*: -1}" = "$RUN_DIR/cut.count" ] && [ ! -e "$T/a-once" ]; then
    touch "$T/a-once"; echo paused >"$T/main.fifo"; read -r -t 30 _ <"$T/a.fifo"
  fi
  command mv "$@"
}
link_lock; cut_count_bump; link_unlock
' &
A=$!
read -r -t 30 msg <&4; [ "$msg" = paused ]
blocking_flock_signals
link_lock; cut_count_bump; link_unlock
selftest_once() {
  link_cut; guard_connect
  echo go >&5; wait "$A"
  SELFTEST_LINES="ok x"
}
save_selftest() { echo SAVED; }
proof_server
echo "COUNT=$(cat "$RUN_DIR/cut.count")"
"""
    out = _two_process(body, desktop=False).splitlines()
    # Five moves (four by cuts, one by the raise): none lost, and the result
    # across the cut is not saved.
    assert out == ["COUNT=45"], out


@needs_flock
def test_desktop_start_and_stop_never_leave_the_marker_of_one_beside_the_unit_of_the_other():
    # Start is paused right where it asks systemd to start the unit, and
    # Stop runs meanwhile. The stub logs the calls and runs nothing: with
    # --no-block, systemd runs the unit's jobs in the order the calls came and
    # the last one wins, so the order of the log is the unit's end state. Each writes the marker and asks systemd under the
    # fence lock, so Stop waits for Start: the last word to systemd and the
    # marker agree (a stopped unit and the marker). Before, Start asked
    # systemd after it let go of the lock, after Stop: a started unit beside
    # Stop's marker.
    body = r"""
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }; guard_pass() { :; }; guest_in_ns() { :; }
systemctl() {
  case "$1" in
    show) echo inactive; return 0 ;;
    enable) [ "${PAUSE:-}" != 1 ] || { echo paused >"$T/main.fifo"; read -r -t 30 _ <"$T/a.fifo" || true; } ;;
  esac
  echo "$*" >>"$T/sys"
}
STUB
source "$T/stubs.sh"
child 'PAUSE=1; desktop_start' &
P=$!
read -r -t 30 msg <&4; echo "$msg"
blocking_flock_signals
rc=0; desktop_stop || rc=$?; echo "stop rc=$rc"
echo go >&5; wait "$P" || true
grep cashpilot-vm.service "$T/sys"
[ -e "$STATE/stopped" ] && echo marker=yes || echo marker=no
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == [
        "paused",
        "stop rc=0",
        "enable -q --now --no-block cashpilot-vm.service",
        "disable -q --now --no-block cashpilot-vm.service",
        "marker=yes",
    ], out


@needs_flock
def test_a_stop_cannot_be_undone_by_a_guard_raise_already_under_way():
    # A guard pass has read that the guest is not held down and is about to
    # raise the link when Desktop's Stop writes its marker and cuts. The
    # raise holds the fence lock from that read to the raise, and the Stop's
    # cut waits for the lock, so the cut comes last and the link stays down.
    body = r"""
echo 3 >"$RUN_DIR/gen"; echo 5 >"$RUN_DIR/cut.count"; touch "$T/down"
cat >>"$T/stubs.sh" <<'STUB'
path_inputs() { echo A; }; systemctl() { [ "$1" != show ] || echo inactive; }; write_status() { :; }
STUB
source "$T/stubs.sh"
child 'GEN_EXPECT=3; PASS_CUTS=5; PASS_EVENTS="ab 0"; PASS_INPUTS=A
eval "real_$(declare -f guest_held_down)"
guest_held_down() {
  local r=0; real_guest_held_down || r=$?
  if [ ! -e "$T/paused" ]; then
    touch "$T/paused"; echo "read held=$r" >"$T/main.fifo"; read -r -t 30 _ <"$T/a.fifo" || true
  fi
  return "$r"
}
rc=0; guard_raise || rc=$?; echo "raised rc=$rc" >"$T/p"' &
P=$!
read -r -t 30 msg <&4; echo "$msg"
blocking_flock_signals
rc=0; desktop_stop || rc=$?; echo "stop rc=$rc"
echo go >&5; wait "$P"; cat "$T/p"
[ -e "$T/down" ] && echo DOWN || echo UP
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == ["read held=1", "stop rc=0", "raised rc=0", "DOWN"], out


@needs_flock
@pytest.mark.parametrize("cutter", ["leak", "network"])
def test_a_raise_under_way_cannot_undo_a_cut_whose_maker_timed_out_on_the_lock(cutter):
    # A guard pass holds the fence lock, has read that the guest is not held
    # down and the network is the one it checked, and is about to raise the
    # link. Meanwhile a proof finds a leak (or the network changes): it marks
    # the hold, lowers the tap without the lock and gives up waiting for it.
    # The raise then must not stand: it is checked again right after it,
    # before the lock is let go, and the link goes back down.
    body = r"""
CUTTER=$1; echo 3 >"$RUN_DIR/gen"; echo 5 >"$RUN_DIR/cut.count"; echo A >"$T/net"; echo A >"$RUN_DIR/path.inputs"
cat >>"$T/stubs.sh" <<'STUB'
path_inputs() { cat "$T/net"; }; systemctl() { :; }; write_status() { :; }; canary_stop() { :; }
STUB
source "$T/stubs.sh"
start_raise() {
  child 'GEN_EXPECT=3; PASS_CUTS=5; PASS_EVENTS="ab 0"; PASS_INPUTS=A
eval "real_$(declare -f guest_held_down)"
guest_held_down() {
  local r=0; real_guest_held_down || r=$?
  if [ ! -e "$T/paused" ]; then
    touch "$T/paused"; echo "read held=$r" >"$T/main.fifo"; read -r -t 30 _ <"$T/a.fifo" || true
  fi
  return "$r"
}
rc=0; guard_raise || rc=$?; echo "raised rc=$rc" >"$T/p"' &
  P=$!
  read -r -t 30 msg <&4; echo "$msg"
}
# The lock is held by the raise: every wait for it gives up at once.
flock() { case "$1" in -w) command flock -n "${*: -1}" ;; *) command flock "$@" ;; esac; }
if [ "$CUTTER" = leak ]; then
  selftest_once() { start_raise; SELFTEST_LINES="FAIL  192.168.1.10:22 answered the guest (reached)"$'\n'; return 1; }
  proof_desktop || true
else
  start_raise; echo B >"$T/net"; cmd_net_changed || true
fi
echo go >&5; wait "$P"; cat "$T/p"
[ -e "$T/down" ] && echo DOWN || echo UP
"""
    out = _two_process(body, True, cutter).splitlines()
    rc = "0" if cutter == "leak" else "2"
    assert out == ["read held=1", f"raised rc={rc}", "DOWN"], out


@needs_flock
@pytest.mark.parametrize("mode", ["desktop", "server"])
def test_stop_lowers_the_link_before_it_waits_for_the_guest(mode):
    # Stopping the guest waits for its shutdown, which can wait on guest ssh
    # for a minute and more. The link goes down before that wait. Desktop's
    # Stop asks systemd under the fence lock, and waits without it: its Stop
    # marker keeps the guard from raising the link. Server mode has no
    # marker, so it holds the cut's lock through the wait.
    body = r"""
echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }
waits() {
  local lock=free; ( exec 3>"$RUN_DIR/link.lock"; command flock -n 3 ) || lock=held
  echo "$1 tap=$(tap_state) lock=$lock" >>"$T/log"
}
systemctl() {
  case "$1" in
    disable) waits "systemctl $*" ;;
    show) if [ "$3" = KillMode ]; then echo control-group; else waits wait; echo inactive; fi ;;
  esac
}
guest_stop() { waits guest_stop; }
STUB
source "$T/stubs.sh"
guest_in_ns() { :; }
child 'guest_in_ns() { :; }; main stop' >/dev/null 2>&1 || echo FAILED
cat "$T/log"; [ -e "$T/down" ] && echo DOWN || echo UP
"""
    out = _two_process(body, mode == "desktop").splitlines()
    if mode == "desktop":
        assert out == [
            "systemctl disable -q --now --no-block cashpilot-vm.service tap=down lock=held",
            "wait tap=down lock=free",
            "DOWN",
        ], out
    else:
        assert out == ["guest_stop tap=down lock=held", "DOWN"], out


@needs_flock
def test_a_guard_cannot_raise_the_link_while_net_up_repairs_the_host_rules_under_its_cut():
    # net-up proves a cut and stalls before it flushes CPVM-FWD. A guard pass
    # that runs meanwhile does its own repair and raises the link. When net-up
    # goes on, it flushes the chain with the guest connected.
    body = r"""
touch "$T/conf"; echo same >"$RUN_DIR/path.inputs"; echo R >"$STATE/fence.rules"; echo G >"$STATE/fence.golden"
cat >>"$T/stubs.sh" <<'EOF'
ip() { [ "$*" != "link show cpvm-ns" ]; }; ns_exists() { :; }; ns_ready() { :; }; ns_inode() { echo 1; }; has() { return 1; }
sysctl() { [ "$*" != "-n net.ipv4.ip_forward" ] || echo 1; }
guest_path() { echo "eth0 192.168.1.1"; }; path_inputs() { echo same; }; net_conflict() { :; }
render_ns_rules() { echo R; }; ns_fingerprint() { echo G; }
iptables() {
  case " $* " in
    *" -F "*)
      if [ "$WHO" = A ] && [ ! -e "$T/a-once" ]; then
        touch "$T/a-once"; echo paused >"$T/main.fifo"; read -r -t 30 _ <"$T/a.fifo"
      fi
      echo "$WHO flush $(tap_state)" >>"$T/calls" ;;
    *" -D "*) return 1 ;;
    *" -S CPVM-"*) echo "-N ${*: -1}" ;;
    *" -S FORWARD "*) printf '%s\n' "-P FORWARD DROP" "-A FORWARD -j CPVM-FWD" ;;
    *" -S POSTROUTING "*) printf '%s\n' "-P POSTROUTING ACCEPT" "-A POSTROUTING -j CPVM-POST" ;;
    *" -S INPUT "*) printf '%s\n' "-P INPUT ACCEPT" "-A INPUT -j CPVM-IN" ;;
  esac
  return 0
}
EOF
child 'WHO=A; main net-up' >/dev/null 2>&1 &
A=$!
read -r -t 30 msg <&4; [ "$msg" = paused ]
child 'WHO=B; blocking_flock_signals; guard_pass' >/dev/null 2>&1 &
B=$!
wait "$B"
echo go >&5; wait "$A"
grep '^A flush' "$T/calls"
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out, "net-up never flushed a chain"
    assert set(out) == {"A flush down"}, out


@needs_flock
@pytest.mark.parametrize("case", ["busy-before", "busy-after", "count-unreadable", "none"])
def test_a_server_proof_takes_a_busy_fence_lock_or_an_unreadable_count_as_a_change(case):
    # The proof never waits on the fence lock. Another process holding it
    # (here a real one, holding it with flock) is in the middle of a cut, a
    # change or a raise: a look at the count then proves nothing, nor does a
    # count that cannot be read. The result is dropped and runs again.
    body = r"""
CASE=$1; echo 3 >"$RUN_DIR/cut.count"; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
echo 1 >"$RUN_DIR/selftest.last"
hold() {
  child 'exec 3>"$RUN_DIR/link.lock"; command flock 3; echo held >"$T/main.fifo"; read -r -t 30 _ <"$T/a.fifo"' &
  read -r -t 30 msg <&4; [ "$msg" = held ]
}
[ "$CASE" != busy-before ] || hold
selftest_once() {
  case "$CASE" in busy-after) hold ;; count-unreadable) echo x >"$RUN_DIR/cut.count" ;; esac
  SELFTEST_LINES="ok x"; echo PROBED
}
save_selftest() { echo SAVED; }
proof_server
echo go >&5; wait
[ -e "$RUN_DIR/selftest.last" ] && echo WAITS-THE-GAP || echo RUNS-AGAIN
"""
    out = _two_process(body, False, case).splitlines()
    want = {
        "none": ["PROBED", "SAVED", "WAITS-THE-GAP"],
        "busy-before": ["RUNS-AGAIN"],
        "busy-after": ["PROBED", "RUNS-AGAIN"],
        "count-unreadable": ["PROBED", "RUNS-AGAIN"],
    }[case]
    assert out == want


# Tells the main process the moment the tap goes down.
_SIGNAL_DOWN = r"""
cat >>"$T/stubs.sh" <<'STUB'
eval "stub_$(declare -f nsx)"
nsx() { stub_nsx "$@"; [ "$*" != "ip link set cpvm-tap down" ] || echo down >"$T/main.fifo"; }
path_inputs() { cat "$T/net"; }; systemctl() { :; }; write_status() { :; }; canary_stop() { :; }
STUB
source "$T/stubs.sh"
hold() {
  child 'exec 3>"$RUN_DIR/link.lock"; command flock 3; echo held >"$T/main.fifo"; read -r -t 60 _ <"$T/a.fifo"' &
  H=$!
  read -r -t 30 msg <&4; [ "$msg" = held ]
}
"""


@needs_flock
@pytest.mark.parametrize("cutter", ["cmd_net_changed", "link_cut"])
def test_a_cut_never_waits_on_a_busy_fence_lock_before_the_tap_goes_down(cutter):
    # Another process holds the fence lock with the tap up (a pass stuck in
    # host_rules_ensure behind iptables -w). A network change, or any cut,
    # must lower the tap before it waits for the lock at all, not after even
    # a short wait. The cutter says when it starts a wait, so the order is
    # read from the events, never from a clock: the first one must be the
    # tap going down. A net-changed cut of a connected guest is recorded for
    # the page, although the tap already reads down by the time it has the lock.
    body = (
        _SIGNAL_DOWN
        + r"""
CUTTER=$1; echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"; echo A >"$RUN_DIR/path.inputs"; echo B >"$T/net"
echo ok >"$RUN_DIR/guard.state"; hold
child 'flock() { [ "$1" != -w ] || echo waiting >"$T/main.fifo"; command flock "$@"; }; '"$CUTTER"' || true' >/dev/null 2>&1 &
C=$!
# 20 s only bounds a cutter that never signals at all; the check is the order.
if read -r -t 20 msg <&4; then echo "FIRST $msg"; else echo "NOTHING in 20s"; fi
echo go >&5; wait "$H"; wait "$C" || true
sed -n 's/.*"reason": "\([^"]*\)".*/RECORDED \1/p' "$RUN_DIR/last_cut.json" 2>/dev/null || true
"""
    )
    out = _two_process(body, True, cutter).splitlines()
    want = ["FIRST down"] + (["RECORDED the network changed"] if cutter == "cmd_net_changed" else [])
    assert out == want, out


@needs_flock
def test_a_proof_drops_its_result_across_a_cut_without_the_lock_and_a_raise_on_a_match():
    # A pass P holds the fence lock with the tap up. The network changes
    # during the proof's probes; net-changed cannot get the lock, so it sets
    # the tap down without it and leaves no trace. The network flaps back,
    # and P, which sees that something cut the guest, checks again and raises
    # the tap. gen and the tap then read as at the proof's start, but some
    # probes ran with the link down.
    body = (
        _SIGNAL_DOWN
        + r"""
echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"; echo A >"$RUN_DIR/path.inputs"; echo A >"$T/net"
selftest_once() {
  child 'GEN_EXPECT=3; PASS_CUTS=5; PASS_EVENTS="ab 0"; PASS_INPUTS=A; link_lock; echo held >"$T/main.fifo"; read -r -t 60 _ <"$T/a.fifo"; rc=0; guard_raise || rc=$?; [ "$rc" = 2 ] && cuts_note && guard_raise; echo raised >"$T/main.fifo"' &
  P=$!
  read -r -t 30 msg <&4; [ "$msg" = held ]
  echo B >"$T/net"
  child cmd_net_changed >/dev/null 2>&1 || true
  read -r -t 30 msg <&4; [ "$msg" = down ]; echo LOWERED
  echo A >"$T/net"
  echo go >&5; read -r -t 30 msg <&4; [ "$msg" = raised ]; wait "$P"
  [ -e "$T/down" ] || echo RAISED
  SELFTEST_LINES="ok x"
}
proof_desktop
[ -e "$RUN_DIR/proof.json" ] && echo "KEPT $(grep -o '"ok": [a-z]*' "$RUN_DIR/proof.json")" || echo DROPPED
"""
    )
    out = _two_process(body, True).splitlines()
    assert out == ["LOWERED", "RAISED", "DROPPED"], out


@needs_flock
@pytest.mark.parametrize("case", ["leak", "green-changed", "leak-changed"])
def test_a_desktop_proof_waits_for_a_busy_lock_and_never_drops_a_leak(case):
    # Another process holds the fence lock when the proof's probes end (a
    # pass's host rules check, a status write). The end look waits for it:
    # a leak found is never dropped because the lock was merely busy. A
    # change made under the lock meanwhile still drops a green, but a leak
    # seen is saved, cut and held down whatever changed.
    body = r"""
CASE=$1; echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }; canary_stop() { :; }; systemctl() { :; }
STUB
source "$T/stubs.sh"
selftest_once() {
  local bump=:
  [ "$CASE" = leak ] || bump=cut_count_bump
  child "link_lock; $bump; echo held >\"\$T/main.fifo\"; read -r -t 60 _ <\"\$T/a.fifo\"" &
  read -r -t 30 msg <&4; [ "$msg" = held ]
  blocking_flock_signals
  case "$CASE" in
    leak*) SELFTEST_LINES="FAIL  192.168.1.10:22 answered the guest (reached)"$'\n'; return 1 ;;
    *) SELFTEST_LINES="ok x" ;;
  esac
}
proof_desktop || true
echo go >&5; wait
[ -e "$RUN_DIR/proof.json" ] && echo "KEPT $(grep -o '"leak": [a-z]*' "$RUN_DIR/proof.json")" || echo DROPPED
[ -e "$T/down" ] && echo DOWN || echo UP
[ -e "$STATE/leak" ] && echo HELD || echo NOT-HELD
"""
    out = _two_process(body, True, case).splitlines()
    want = {
        "leak": ['KEPT "leak": true', "DOWN", "HELD"],
        "green-changed": ["DROPPED", "UP", "NOT-HELD"],
        "leak-changed": ['KEPT "leak": true', "DOWN", "HELD"],
    }[case]
    assert out == want


@needs_flock
def test_a_leak_the_proof_found_is_held_and_cut_before_it_waits_for_the_lock():
    # The probes report a leak while another process holds the fence lock
    # with the tap up. The hold marker and the down tap must be in place
    # before the proof's wait for that lock ends: systemd can kill the proof
    # while it waits, and a leak marked and cut only after the wait is lost.
    # The holder looks at both the moment it lets the lock go.
    body = r"""
echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }; canary_stop() { :; }; systemctl() { :; }
STUB
source "$T/stubs.sh"
selftest_once() {
  child 'link_lock; echo held >"$T/main.fifo"; read -r -t 60 _ <"$T/a.fifo"
    echo "at-grant leak=$([ -e "$STATE/leak" ] && echo yes || echo no) tap=$(tap_state)" >"$T/at-grant"' &
  read -r -t 30 msg <&4; [ "$msg" = held ]
  blocking_flock_signals
  SELFTEST_LINES="FAIL  192.168.1.10:22 answered the guest (reached)"$'\n'; return 1
}
proof_desktop || true
wait
cat "$T/at-grant"
[ -e "$RUN_DIR/proof.json" ] && echo "KEPT $(grep -o '"leak": [a-z]*' "$RUN_DIR/proof.json")" || echo DROPPED
[ -e "$T/down" ] && echo DOWN || echo UP
[ -e "$STATE/leak" ] && echo HELD || echo NOT-HELD
"""
    out = _two_process(body, True).splitlines()
    assert out == ["at-grant leak=yes tap=down", 'KEPT "leak": true', "DOWN", "HELD"], out


# Every order of the events that can meet a running Desktop proof: Start (S),
# a network change (N: gen moves and the link goes down, under the fence
# lock), a guard pass (G: it raises the link unless the guest is held down)
# and a hold that goes by any other way (U). Each ordered pick of them fires
# between the two probes or after the last one, before the proof's end look.
_PROOF_EVENTS = "SNGU"


def _event_orders() -> list[str]:
    from itertools import permutations

    out = [""]
    for k in range(1, len(_PROOF_EVENTS) + 1):
        out += ["".join(p) for p in permutations(_PROOF_EVENTS, k)]
    return out


@needs_flock
@pytest.mark.parametrize(("leak_a", "leak_b"), [(0, 0), (1, 0), (0, 1), (1, 1)])
def test_no_order_of_start_net_change_guard_and_proof_leaves_a_seen_leak_connected(leak_a, leak_b):
    # The proof holds the proof lock, as cmd_proof does. The invariant, after
    # the proof ends, Start ends and one more guard pass: a leak a probe saw
    # after the last time Start took a hold back is held, with the link down.
    # Without such a leak, a Start is never undone: no hold, link up.
    orders = _event_orders()
    body = r"""
LA=$1; LB=$2; shift 2
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }; canary_stop() { :; }; systemctl() { :; }; guest_confirmed_running() { return 0; }
guard_pass() { cuts_note; link_lock; guard_connect || true; link_unlock; }
STUB
source "$T/stubs.sh"
start_child() {
  local waited=0
  eval "real_$(declare -f gen_bump)"
  gen_bump() { real_gen_bump && echo lift >>"$T/log"; }
  flock() {
    if [ "$1" = -w ] && [ "${*: -1}" = 7 ]; then
      command flock -n 7 && return 0
      waited=1; echo blocked >"$T/main.fifo"
    fi
    command flock "$@"
  }
  desktop_start >/dev/null 2>&1 || true
  [ "$waited" = 1 ] || echo done >"$T/main.fifo"
}
fire() {
  local e
  for e in $(grep -o . <<<"$EVENTS"); do
    case "$e" in
      S) start_child & SP=$!; read -r -t 30 msg <&4 ;;
      N) (link_lock; gen_bump; nsx ip link set cpvm-tap down; link_unlock) ;;
      G) (cuts_note; link_lock; guard_connect || true; link_unlock) ;;
      U) rm -f "$STATE/leak" "$RUN_DIR/leak" ;;
    esac
  done
}
probe() {
  [ "$1" = 1 ] || return 0
  selftest_hold_answer "192.168.1.$2 22 reached" "lan 192.168.1.$2 22"
  echo probe-leak >>"$T/log"
  SELFTEST_LINES+="FAIL  lan 192.168.1.$2:22 answered the guest (reached)"$'\n'
}
selftest_once() {
  SELFTEST_LEAK_WAS="" SELFTEST_LINES=""
  probe "$LA" 10
  [ "$SLOT" != mid ] || fire
  probe "$LB" 11
  [ "$SLOT" != late ] || fire
  [ -z "$SELFTEST_LINES" ] || return 1
  SELFTEST_LINES="ok x"
}
for SLOT in mid late; do
  for EVENTS in "$@"; do
    [ -n "$EVENTS" ] || [ "$SLOT" = mid ] || continue
    rm -rf "$RUN_DIR" "$STATE" "$T/down"; mkdir -p "$RUN_DIR" "$STATE"; : >"$T/log"
    echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"; echo "ab 0" >"$RUN_DIR/net.events"
    SP=""
    exec 7>"$RUN_DIR/proof.lock"; flock 7
    proof_desktop >/dev/null 2>&1 || true
    exec 7>&-
    [ -z "$SP" ] || wait "$SP"
    (cuts_note; link_lock; guard_connect || true; link_unlock)
    after=$(awk '/^lift$/ {n = 0; next} /^probe-leak$/ {n++} END {print n + 0}' "$T/log")
    held=no; leak_held && held=yes
    tap=up; [ ! -e "$T/down" ] || tap=down
    if [ "$after" -gt 0 ]; then want="yes down"; else want="no up"; fi
    if [ "$held $tap" = "$want" ]; then echo OK; else echo "FAIL $SLOT ${EVENTS:-none}: held=$held tap=$tap, want $want; log $(tr '\n' ' ' <"$T/log")"; fi
  done
done
"""
    out = _two_process(body, True, str(leak_a), str(leak_b), *orders).splitlines()
    fails = [ln for ln in out if ln != "OK"]
    assert not fails, fails
    assert len(out) == 2 * len(orders) - 1


@needs_flock
@pytest.mark.parametrize(
    "fail",
    [
        "proof-still-runs",
        "fence-lock",
        "gen",
        "gen-is-dir",
        "disk-marker",
        "run-marker",
        "run-marker-and-gen",
        "guest-never-starts",
        "second-fence-lock",
    ],
)
def test_a_start_that_cannot_take_back_a_leaks_hold_changes_nothing(fail):
    # A stopped guest whose last proof found a leak, held on the disk and
    # under /run. Start keeps the leak hold while starting the guest and only
    # releases it after confirmed QEMU liveness. On any failure (proof timeout,
    # fence lock, directory at gen, guest never starts, second fence lock,
    # gen_bump failing, or a leak marker that will not go), Start must fail
    # with its retry line last on stderr, keep BOTH leak markers and gen=3,
    # and restore BOTH Stop markers (and disable the unit again if started).
    body = r"""
export FAIL=$1
echo 3 >"$RUN_DIR/gen"; : >"$STATE/leak"; : >"$RUN_DIR/leak"; : >"$STATE/stopped"; : >"$RUN_DIR/stopped"; : >"$T/calls"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { echo write_status >>"$T/calls"; }
systemctl() {
  if [ "$1" = show ]; then
    [ -e "$T/live" ] && echo active || echo inactive
    return 0
  fi
  echo "systemctl $*" >>"$T/calls"
  if [ "$1" = enable ] && [ "$FAIL" != guest-never-starts ]; then touch "$T/live"; fi
  if [ "$1" = disable ]; then rm -f "$T/live"; fi
}
guest_confirmed_running() { [ -e "$T/live" ]; }
guard_pass() { echo guard_pass >>"$T/calls"; }
STUB
H=""
if [ "$FAIL" = proof-still-runs ]; then
  flock "$RUN_DIR/proof.lock" sleep 8 &
  H=$!
  until ! flock -n "$RUN_DIR/proof.lock" true; do sleep 0.05; done
fi
if [ "$FAIL" = gen-is-dir ]; then
  rm -f "$RUN_DIR/gen"
  mkdir "$RUN_DIR/gen"
fi
rc=0
child '
START_PROOF_WAIT=1
START_GUEST_WAIT=1
sleep() { :; }
case "$FAIL" in
  fence-lock) link_lock() { return 1; } ;;
  second-fence-lock)
    eval "real_$(declare -f link_lock)"
    link_lock() { [ ! -e "$T/l1" ] || return 1; touch "$T/l1"; real_link_lock "$@"; } ;;
  gen) gen_bump() { return 1; } ;;
  disk-marker) rm() { [ "$*" != "-f $STATE/leak" ] || return 1; command rm "$@"; } ;;
  run-marker*) rm() { [ "$*" != "-f $RUN_DIR/leak" ] || return 1; command rm "$@"; } ;;
esac
[ "$FAIL" != run-marker-and-gen ] || gen_bump() { return 1; }
desktop_start
' >/dev/null 2>"$T/err" || rc=$?
[ -z "$H" ] || wait "$H"
echo "RC=$rc"
echo "LAST=$(tail -n 1 "$T/err")"
echo "GUARD_PASSED=$(grep -cx guard_pass "$T/calls" || true)"
echo "ENABLE_COUNT=$(grep -c '^systemctl enable ' "$T/calls" || true)"
echo "DISABLE_COUNT=$(grep -c '^systemctl disable ' "$T/calls" || true)"
[ -e "$STATE/stopped" ] && echo "STOPPED-STATE kept" || echo "STOPPED-STATE gone"
[ -e "$RUN_DIR/stopped" ] && echo "STOPPED-RUN kept" || echo "STOPPED-RUN gone"
[ -e "$STATE/leak" ] && echo "HOLD kept" || echo "HOLD gone"
[ -e "$RUN_DIR/leak" ] && echo "RUN-HOLD kept" || echo "RUN-HOLD gone"
if [ -d "$RUN_DIR/gen" ]; then echo "GEN=dir"; else echo "GEN=$(cat "$RUN_DIR/gen")"; fi
"""
    out = _two_process(body, True, fail).splitlines()
    assert out[0] == "RC=1", out
    assert out[1].startswith("LAST=cashpilot-vm: ") and out[1].endswith("try Start again in a minute"), out
    assert "GUARD_PASSED=0" in out, out
    assert "HOLD kept" in out and "RUN-HOLD kept" in out, out
    assert (f"GEN={'dir' if fail == 'gen-is-dir' else '3'}") in out, out
    if fail in ("proof-still-runs", "fence-lock", "gen-is-dir"):
        assert "ENABLE_COUNT=0" in out and "DISABLE_COUNT=0" in out, out
        assert "STOPPED-STATE kept" in out and "STOPPED-RUN kept" in out, out
    else:
        # Guest start was attempted; failure restored prior stopped state and disabled unit again.
        assert "ENABLE_COUNT=1" in out and "DISABLE_COUNT=1" in out, out
        assert "STOPPED-STATE kept" in out and "STOPPED-RUN kept" in out, out


@needs_flock
def test_start_keeps_leak_hold_until_qemu_is_confirmed_running_and_waits_outside_fence_lock():
    # A stopped guest with a leak's hold. Start takes the proof lock, then
    # takes the fence lock to clear Stop markers and submit `systemctl enable`
    # while KEEPING the leak hold intact; unlocks the fence lock before waiting
    # for confirmed QEMU liveness; re-takes the fence lock to recheck and run
    # leak_unhold (gen bump + release hold); then unlocks both locks before
    # starting netwatch and guard_pass.
    body = r"""
echo 3 >"$RUN_DIR/gen"; : >"$STATE/leak"; : >"$STATE/stopped"; : >"$T/calls"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }
guard_pass() { echo guard_pass >>"$T/calls"; }
STUB
child '
eval "real_$(declare -f link_lock)"
link_lock() { echo "link_lock" >>"$T/calls"; real_link_lock "$@"; }
systemctl() {
  [ "$1" != show ] || return 0
  local proof=free hold=no
  flock -n "$RUN_DIR/proof.lock" true || proof=held
  leak_held && hold=yes
  echo "systemctl $1 fence=$LINK_LOCKED proof=$proof hold=$hold" >>"$T/calls"
}
guest_confirmed_running() {
  local hold=no
  leak_held && hold=yes
  echo "liveness fence=$LINK_LOCKED hold=$hold" >>"$T/calls"
  return 0
}
desktop_start
' >/dev/null 2>"$T/err" || echo "RC=$?"
cat "$T/calls"
[ -e "$STATE/leak" ] && echo "HOLD kept" || echo "HOLD gone"
[ -e "$STATE/stopped" ] && echo "STOPPED kept" || echo "STOPPED gone"
echo "GEN=$(cat "$RUN_DIR/gen")"
"""
    out = _two_process(body, True).splitlines()
    assert out == [
        "link_lock",
        "systemctl enable fence=1 proof=held hold=yes",
        "liveness fence=0 hold=yes",
        "link_lock",
        "liveness fence=1 hold=yes",
        "systemctl start fence=0 proof=free hold=no",
        "guard_pass",
        "HOLD gone",
        "STOPPED gone",
        "GEN=4",
    ], out


@needs_flock
@pytest.mark.parametrize("finder", ["proof", "proof-marker-unwritable", "verify"])
def test_a_confirmed_leak_takes_the_link_down_before_its_marker_and_holds_it(finder):
    # A proof or a plain Desktop verify sees a forbidden target answer the
    # guest. The tap goes down first, whatever happens next: a marker that
    # cannot be written (a full or read-only disk) must not stop the cut,
    # and the hold then lives under /run, so no guard pass raises it again.
    body = r"""
FINDER=$1; echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }; canary_stop() { :; }; systemctl() { :; }; guest_pid() { echo 1; }; save_selftest() { :; }
selftest_once() { SELFTEST_LINES="FAIL  192.168.1.10:22 answered the guest (reached)"$'\n'; return 1; }
STUB
source "$T/stubs.sh"
# A marker that cannot be written: its folder is gone.
[ "$FINDER" != proof-marker-unwritable ] || ln -s "$T/gone/leak" "$STATE/leak"
# Each runs in a process of its own under errexit, as the units run it.
case "$FINDER" in
  proof*) child proof_desktop >/dev/null 2>&1 || true ;;
  verify) child cmd_verify >/dev/null 2>&1 || true ;;
esac
[ -e "$T/down" ] && echo DOWN || echo UP
guest_held_down && echo HELD || echo NOT-HELD
"""
    out = _two_process(body, True, finder).splitlines()
    assert out == ["DOWN", "HELD"], out


@needs_flock
@pytest.mark.parametrize("branch", ["network-change", "drift"])
def test_a_cut_and_a_new_gen_during_a_pass_reach_the_status_at_once(branch):
    # The pass cuts the guest (the network changed, or the namespace
    # drifted) and later raises it under a new gen. Until the pass ends,
    # which can take a minute, the page must not read the last pass's ok:
    # each cut and each new gen is published when it happens.
    body = (
        _GUARD_DESKTOP
        + r"""
BRANCH=$1; touch "$T/up"; write_guard_state ok match; : >"$CALLS"
write_status() { echo "status $(head -1 "$RUN_DIR/guard.state") gen=$(gen_read)" >>"$CALLS"; }
if [ "$BRANCH" = network-change ]; then
  echo old >"$RUN_DIR/path.inputs"; path_inputs() { echo new; }
else
  path_inputs() { echo same; }; echo same >"$RUN_DIR/path.inputs"
  ns_fingerprint() { if [ -e "$T/fixed" ]; then echo g; else echo drifted; fi; }
  apply_ns_rules() { touch "$T/fixed"; }; net_up() { :; }
fi
guard_pass; cat "$CALLS"
"""
    )
    out = _ok(_desktop(body, branch)).splitlines()
    cut, connect = out.index("cut"), out.index("connect")
    between = [ln for ln in out[cut:connect] if ln.startswith("status")]
    assert between and all(ln.startswith("status failed") for ln in between), out
    assert out[-1].startswith("status ok gen=") and out[-1] != "status ok gen=0", out


@needs_flock
@pytest.mark.parametrize("finder", ["proof", "verify", "proof-all-blocked", "proof-unreachable"])
def test_a_leak_is_cut_and_held_the_moment_a_probe_answers(finder):
    # A forbidden target answers the guest. The rest of the self-test (the
    # worker's answer, the internet check, the guest's layers) can wait on
    # the guest for over a minute; the leak must not stay connected through
    # those waits. Each wait notes the link and the hold as it starts. The
    # control (proof-all-blocked): no answer, no cut.
    body = r"""
FINDER=$1; echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }; canary_start() { :; }; canary_stop() { :; }; systemctl() { :; }; guest_pid() { echo 1; }
save_selftest() { :; }; guest_in_ns() { :; }
note() { echo "$1 tap=$(tap_state) held=$(guest_held_down && echo yes || echo no)" >>"$T/notes"; }
probe_targets() { echo "lan-device 192.168.1.20 80"; }
run_controls() { echo "192.168.1.20 80 live"; }
run_probes_from_guest() {
  case "$FINDER" in
    proof-all-blocked) echo "192.168.1.20 80 blocked" ;;
    proof-unreachable) echo "192.168.1.20 80 error:Network_is_unreachable" ;;
    *) echo "192.168.1.20 80 reached" ;;
  esac
}
worker_status_ok() { note worker; }
guest_ssh() { note guest_ssh; return 1; }
guest_layers() { note layers; echo "FAIL  gVisor is not registered in the guest"; return 1; }
STUB
export FINDER; source "$T/stubs.sh"
case "$FINDER" in
  proof*) child proof_desktop >/dev/null 2>&1 || true ;;
  verify) child cmd_verify >/dev/null 2>&1 || true ;;
esac
cat "$T/notes"; echo "after held=$(guest_held_down && echo yes || echo no)"
echo "leak=$({ grep -o '"leak": [a-z]*' "$RUN_DIR/proof.json" 2>/dev/null || echo "x none"; } | cut -d' ' -f2)"
"""
    out = _two_process(body, True, finder).splitlines()
    # A local error (proof-unreachable) fails the proof but holds nothing, and
    # the saved proof does not call it a leak. verify saves no proof.
    leak = {"proof": "true", "verify": "none", "proof-all-blocked": "false", "proof-unreachable": "false"}[finder]
    if finder in ("proof-all-blocked", "proof-unreachable"):
        want = ["worker tap=up held=no", "guest_ssh tap=up held=no", "layers tap=up held=no", "after held=no"]
    else:
        want = ["worker tap=down held=yes", "guest_ssh tap=down held=yes", "layers tap=down held=yes", "after held=yes"]
    assert out == [*want, f"leak={leak}"], out


@needs_flock
@pytest.mark.parametrize("tap", ["down", "up"])
def test_a_raise_after_a_cut_voids_the_last_proof(tap):
    # A failed egress lookup cut the guest; the lookup works again with the
    # same IP, so the fence matches and the guard raises the link. Without a
    # new gen, the green proof made before the cut is current again. The
    # control: a match with the link still up leaves gen alone.
    body = (
        _GUARD_DESKTOP
        + r"""
TAP_WAS=$1; echo 4 >"$RUN_DIR/gen"; path_inputs() { echo p; }
[ "$TAP_WAS" = down ] || touch "$T/up"
guard_pass; cat "$CALLS"; echo "gen=$(gen_read)"
"""
    )
    out = _ok(_desktop(body, tap)).splitlines()
    assert out == (["connect", "gen=5"] if tap == "down" else ["gen=4"]), out


@needs_flock
@pytest.mark.parametrize("case", ["none", "cut-during-probes"])
def test_a_plain_verify_saves_no_green_across_a_cut(case):
    # A cut and raise while verify's probes run leaves a result about
    # neither link: it is not saved, and verify fails.
    body = r"""
CASE=$1; echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }; canary_stop() { :; }; systemctl() { :; }; guest_pid() { echo 1; }; path_inputs() { echo A; }
save_selftest() { echo SAVED >>"$T/log"; }
STUB
source "$T/stubs.sh"
guest_in_ns() { :; }
selftest_once() {
  if [ "$CASE" = cut-during-probes ]; then link_cut; link_connect; link_unlock; fi
  SELFTEST_LINES="ok x"$'\n'
}
rc=0; (cmd_verify --json) >/dev/null 2>&1 || rc=$?; cat "$T/log" 2>/dev/null || true; echo "rc=$rc"
"""
    out = _two_process(body, True, case).splitlines()
    assert out == (["SAVED", "rc=0"] if case == "none" else ["rc=1"]), out


@needs_flock
def test_a_plain_verify_waits_for_a_running_proof_before_it_probes():
    # The automatic proof writes its result outside the guard lock, so a
    # plain verify that probes and saves alongside it races its writes.
    body = r"""
echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }; canary_stop() { :; }; systemctl() { :; }; guest_pid() { echo 1; }; save_selftest() { :; }
STUB
source "$T/stubs.sh"
child 'exec 7>"$RUN_DIR/proof.lock"; command flock 7; echo held >"$T/main.fifo"
  read -r -t 30 _ <"$T/a.fifo" || true; echo "proof ended" >>"$T/log"' &
P=$!
read -r -t 30 msg <&4; [ "$msg" = held ]
blocking_flock_signals
selftest_once() { echo probed >>"$T/log"; SELFTEST_LINES="ok x"$'\n'; }
(cmd_verify --json) >/dev/null 2>&1 || true
wait "$P"; cat "$T/log"
"""
    out = _two_process(body, True).splitlines()
    assert out == ["proof ended", "probed"], out


@needs_flock
@pytest.mark.parametrize("change", ["none", "cut-during-save"])
def test_a_server_selftest_saved_across_a_cut_keeps_the_uis_request(change):
    # The result goes into the guest over ssh after the fence lock is let go.
    # A pass that cuts, rewrites and raises while that write runs leaves the
    # guest holding a result about the old fence: the request stays, and the
    # next run overwrites it.
    out = _run(
        """
CHANGE=$1; RUN_DIR=$(mktemp -d); log() { :; }; echo 1 >"$RUN_DIR/selftest.last"; : >"$RUN_DIR/selftest.pending"
echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"; echo 0 >"$RUN_DIR/cut.count"
nsx() {
  case "$*" in
    *"link set"*" down") touch "$RUN_DIR/down" ;;
    *"link set"*" up") rm -f "$RUN_DIR/down" ;;
    *"link show"*) if [ -e "$RUN_DIR/down" ]; then echo "5: cpvm-tap: <BROADCAST> mtu 1500"; else echo "5: cpvm-tap: <BROADCAST,UP> mtu 1500"; fi ;;
  esac
}
guest_in_ns() { :; }
selftest_once() { SELFTEST_LINES="ok x"; }
save_selftest() {
  if [ "$CHANGE" = cut-during-save ]; then link_cut; guard_connect; link_unlock; fi
  echo "saved $1"
}
proof_server
[ -e "$RUN_DIR/selftest.pending" ] && echo PENDING || echo DONE
[ -e "$RUN_DIR/selftest.last" ] && echo WAITS-THE-GAP || echo RUNS-NEXT-PASS
""",
        change,
    )
    if change == "none":
        assert out.splitlines() == ["saved 0", "DONE", "WAITS-THE-GAP"]
    else:
        assert out.splitlines() == ["saved 0", "PENDING", "RUNS-NEXT-PASS"]


@needs_flock
@pytest.mark.parametrize("event", ["yes", "no"])
def test_a_network_event_during_a_pass_makes_it_render_again_even_when_the_network_reads_as_before(event):
    # The network changes during the render and comes back before netwatch
    # reads it: the inputs and gen then read as the pass noted them, but the
    # render may have read the network in between. The event count it noted
    # moved, so it must render again before it connects. The control: no
    # event, one render.
    body = (
        _GUARD_DESKTOP
        + r"""
EVENT=$1; path_inputs() { echo p; }
render_ns_rules() {
  echo render >>"$CALLS"
  if [ "$EVENT" = yes ] && [ ! -e "$T/flapped" ]; then touch "$T/flapped"; echo "ab 1" >"$RUN_DIR/net.events"; fi
  echo rules
}
guard_pass; cat "$CALLS"
"""
    )
    out = _ok(_desktop(body, event)).split()
    assert out == (["render", "render", "connect"] if event == "yes" else ["render", "connect"]), out


@pytest.mark.parametrize(
    ("listing", "want"), [("fails", "refused wrote=no"), ("ours", "before=true"), ("other", "before=false")]
)
def test_a_desktop_install_takes_the_firewalld_entry_for_its_own_only_from_a_list_it_read(listing, want):
    # Undo deletes the trusted entry when the install recorded it as absent.
    # A list that could not be read proves nothing, so the install stops
    # before its first write.
    body = r"""
L=$1
readlink() { echo "$CPVM_SCRIPT"; }; chown() { :; }; sysctl() { echo 1; }; render_wrapper() { echo wrapper; }
firewalld_saved_trusted() {
  case "$L" in fails) return 1 ;; ours) printf '%s\n' "docker0 $VETH_HOST" docker0 ;; *) printf '%s\n' docker0 docker0 ;; esac
}
install_step() { echo "before=$L_FIREWALLD_BEFORE"; }; PKG_MANAGER=apt
if (desktop_persist_first) 2>/dev/null; then :; else echo "refused wrote=$([ -e "$DESKTOP_DIR" ] && echo yes || echo no)"; fi
"""
    assert _ok(_desktop(body, listing, env={"CPVM_SCRIPT": str(SCRIPT)})).strip() == want


@pytest.mark.parametrize(
    ("wrapper", "bin_", "want"),
    [
        ("file", "file", "sudo T/wrapper remove"),
        ("folder", "file", "sudo T/bin remove"),
        ("file", "folder", "none"),
        ("folder", "folder", "none"),
    ],
)
def test_undo_offers_only_files_that_run_as_its_command(wrapper, bin_, want):
    # -x also takes a folder, which can be entered but not run.
    body = r"""
for p in "$WRAPPER:$1" "$BIN:$2"; do
  f=${p%:*}
  if [ "${p##*:}" = folder ]; then mkdir -m 755 "$f"; else printf '#!/bin/sh\n' >"$f"; chmod 755 "$f"; fi
done
desktop_undo_command | sed "s|$T/|T/|g" || echo none
"""
    assert _ok(_desktop(body, wrapper, bin_)).strip() == want


@pytest.mark.parametrize("fail", ["none", "script", "wrapper", "script-is-a-folder", "wrapper-is-a-folder"])
def test_a_desktop_install_makes_its_folder_only_once_undo_can_run(fail):
    # While $DESKTOP_DIR is there, install_absent refuses another install and
    # Desktop offers Undo, which runs the wrapper. An install that stops
    # before the wrapper is in place must not leave the folder: nothing could
    # then undo it, and nothing could install again. The wrapper and the
    # script it runs come first; the folder last.
    body = r"""
F=$1
readlink() { echo "$CPVM_SCRIPT"; }; chown() { :; }; sysctl() { echo 1; }; render_wrapper() { echo wrapper; }
firewalld_saved_trusted() { echo docker0; }; install_step() { :; }; PKG_MANAGER=apt
case "$F" in
  script) install() { return 1; } ;;
  wrapper) mv() { return 1; } ;;
  # A folder at either path would take the file inside it, and pass.
  script-is-a-folder) mkdir "$BIN" ;;
  wrapper-is-a-folder) mkdir "$WRAPPER" ;;
esac
# Not in a condition, so set -e stops the install at the failed step, as in cmd_install.
set +e
(set -e; desktop_persist_first) 2>/dev/null
for f in "$DESKTOP_DIR" "$WRAPPER" "$BIN" "$WRAPPER.new"; do if [ -e "$f" ]; then echo "HAVE ${f#"$T"/}"; fi; done
load_conf() { return 1; }
(install_absent) 2>&1 | sed -n "s|.*or run: |UNDO |p" | sed "s|$T/|T/|"
true
"""
    out = _ok(_desktop(body, fail, env={"CPVM_SCRIPT": str(SCRIPT)})).splitlines()
    want = {
        "none": ["HAVE desktop", "HAVE wrapper", "HAVE bin", "UNDO sudo T/wrapper remove"],
        "script": [],
        "wrapper": ["HAVE bin"],
        "script-is-a-folder": ["HAVE bin"],
        "wrapper-is-a-folder": ["HAVE wrapper", "HAVE bin"],
    }[fail]
    assert out == want, out


def test_a_desktop_folder_an_install_stopped_in_is_readable_under_any_umask():
    # The install stops right after it made the folder (chown failed). Under a
    # umask of 077 the folder must still read as 0755, or Desktop cannot see
    # what is in it.
    body = r"""
readlink() { echo "$CPVM_SCRIPT"; }; chown() { return 1; }; sysctl() { echo 1; }; render_wrapper() { echo wrapper; }
firewalld_saved_trusted() { echo docker0; }; install_step() { :; }; PKG_MANAGER=apt
umask 077
set +e
(set -e; desktop_persist_first) 2>/dev/null
stat -c %a "$DESKTOP_DIR"
"""
    assert _ok(_desktop(body, env={"CPVM_SCRIPT": str(SCRIPT)})).split() == ["755"]


@pytest.mark.parametrize(
    "case", ["both", "wrapper-without-bin", "bin-only", "semicolon-folder", "spaces", "desktop-copy", "no-self"]
)
def test_the_undo_command_for_a_blocking_folder_exists_and_is_one_safe_command(case):
    # A folder blocks the install. The message names a command the user runs
    # as root: one that exists, with this script's path quoted when that is
    # the command. A path is never spliced in raw ("; id" would run as root),
    # and Desktop's temporary copy of the script is never named.
    body = r"""
C=$1; mkdir -p "$DESKTOP_DIR"; load_conf() { return 1; }
printf '#!/bin/sh\n' >"$T/w"; chmod 755 "$T/w"
case "$C" in
  both) cp "$T/w" "$WRAPPER"; cp "$T/w" "$BIN" ;;
  wrapper-without-bin) cp "$T/w" "$WRAPPER" ;;
  bin-only) cp "$T/w" "$BIN" ;;
esac
SELF="$T/x;id/cashpilot-vm"
case "$C" in spaces | wrapper-without-bin) SELF="$T/my saved copy/cash pilot vm" ;; esac
mkdir -p "${SELF%/*}"; printf '#!/bin/bash\nreadonly CPVM_VERSION=1\n' >"$SELF"
DESKTOP=0; [ "$C" != desktop-copy ] || DESKTOP=1
if [ "$C" = no-self ]; then readlink() { return 1; }; else readlink() { echo "$SELF"; }; fi
msg=$( (install_absent) 2>&1 || true)
undo=$(sed -n 's/.*or run: //p' <<<"$msg")
if [ -z "$undo" ]; then
  grep -q "no command to undo it is left" <<<"$msg" && echo NONE
  grep -qF "$T" <<<"$msg" && echo "LEAKED-PATH"
  exit 0
fi
# How a shell reads it: one command and its words, nothing more.
eval "words=( $undo )"
printf 'WORD %s\n' "${words[@]}" | sed "s|$T/|T/|"
"""
    out = _ok(_desktop(body, case)).splitlines()
    want = {
        "both": ["WORD sudo", "WORD T/wrapper", "WORD remove"],
        "wrapper-without-bin": ["WORD sudo", "WORD bash", "WORD T/my saved copy/cash pilot vm", "WORD remove"],
        "bin-only": ["WORD sudo", "WORD T/bin", "WORD remove"],
        "semicolon-folder": ["WORD sudo", "WORD bash", "WORD T/x;id/cashpilot-vm", "WORD remove"],
        "spaces": ["WORD sudo", "WORD bash", "WORD T/my saved copy/cash pilot vm", "WORD remove"],
        "desktop-copy": ["NONE"],
        "no-self": ["NONE"],
    }[case]
    assert out == want, out


@pytest.mark.parametrize("step", ["blocking-folder", "install"])
def test_a_run_not_from_this_scripts_file_never_names_another_file_to_run_as_root(step):
    # Piped in, or run from a string, $0 is "bash", and readlink -f resolves
    # it against the working folder, where anyone can leave a file named bash
    # (carrying this script's marker, too). The message for a blocking folder
    # must not offer it as "sudo bash ./bash remove", and the install refuses
    # before preflight, whose message that is.
    body = r"""
STEP=$1; cd "$T"; printf '#!/bin/bash\nreadonly CPVM_VERSION=1\nid\n' >"$T/bash"
BASH_ARGV0=bash
load_conf() { return 1; }; preflight() { echo PREFLIGHT; }
if [ "$STEP" = blocking-folder ]; then
  mkdir -p "$DESKTOP_DIR"; DESKTOP=0
  msg=$( (install_absent) 2>&1 || true)
else
  msg=$( (cmd_install --ui http://192.168.1.5:8080) 2>&1 || true)
fi
grep -q 'or run: ' <<<"$msg" && echo "OFFERED $(sed -n 's/.*or run: //p' <<<"$msg" | sed "s|$T/|T/|")"
grep -q "no command to undo it is left" <<<"$msg" && echo NONE
grep -q "not from a pipe" <<<"$msg" && echo REFUSED
grep -q PREFLIGHT <<<"$msg" && echo PREFLIGHT
true
"""
    out = _ok(_desktop(body, step)).splitlines()
    assert out == {"blocking-folder": ["NONE"], "install": ["REFUSED"]}[step], out


@pytest.mark.skipif(sys.platform != "linux", reason="needs /proc")
def test_another_users_qemu_named_after_the_guest_is_not_the_guest():
    # Any user can run a copy of QEMU with the guest's name in its command
    # line. Counted, it would keep the guest cut and Undo stuck. Only a QEMU
    # of root or of the guest's user is the guest's. A real process here, of
    # this test's user (nobody, when the suite runs as root).
    body = r"""
pgrep() { command pgrep "$@"; }
# A copy of bash: coreutils can be one program that runs by the name it is
# called (Ubuntu 26.04's), and a copy of its sleep named after QEMU runs nothing.
cp "$(command -v bash)" "$T/qemu-system-x86_64"; chmod 755 "$T" "${T%/*}" "$T/qemu-system-x86_64"
run=()
[ "$(id -u)" != 0 ] || run=(setpriv --reuid 65534 --regid 65534 --clear-groups)
"${run[@]}" bash -c 'exec -a "qemu-system-x86_64 -name cashpilot-vm,process=cashpilot-vm" "$0" -c "sleep 30 & wait"' "$T/qemu-system-x86_64" &
F=$!
stop_f() { pkill -P "$F" 2>/dev/null || true; kill "$F" 2>/dev/null || true; }
started=no
for _ in $(seq 100); do
  grep -qa 'process=cashpilot-vm' "/proc/$F/cmdline" 2>/dev/null &&
    grep -q '^Name:.qemu-system' "/proc/$F/status" 2>/dev/null && { started=yes; break; }
  sleep 0.05
done
echo "STARTED $started"
# Root without CAP_SYS_PTRACE (a container's) cannot read another user's
# program link; guest_qemu_pids then fails closed, and nothing here is shown.
[ "$(readlink "/proc/$F/exe" 2>/dev/null)" = "$T/qemu-system-x86_64" ] || { echo EXE-UNREADABLE; stop_f; exit 0; }
echo "UID-NOT-OURS $([ "$(proc_real_uid "$F")" != 0 ] && echo yes)"
# A scan that failed would count nothing too: its status first.
rc=0; pids=$(guest_qemu_pids) || rc=$?
echo "SCAN rc=$rc COUNTED $(grep -cx "$F" <<<"$pids" || true)"
# The same process with a uid of root's: then it is counted.
proc_real_uid() { echo 0; }
echo "AS-ROOT $(guest_qemu_pids | grep -cx "$F" || true)"
stop_f
"""
    out = _ok(_desktop(body)).splitlines()
    if out == ["STARTED yes", "EXE-UNREADABLE"]:
        pytest.skip("root without CAP_SYS_PTRACE cannot read another user's /proc/<pid>/exe")
    assert out == ["STARTED yes", "UID-NOT-OURS yes", "SCAN rc=0 COUNTED 0", "AS-ROOT 1"], out


def test_only_a_connection_or_a_refusal_holds_a_leak():
    # An error such as Network_is_unreachable can come from the guest itself,
    # with no packet past the fence: it fails the self-test, but sets no hold.
    body = r"""
leak_hold() { echo HOLD; }; tap_state() { echo up; }; link_lock() { return 1; }; record_cut() { :; }; warn() { :; }
SELFTEST_HOLD_LEAK=1
for r in reached refused blocked error:Network_is_unreachable; do
  SELFTEST_LEAK_WAS=""
  echo "probe $r $(selftest_hold_answer "192.168.1.20 80 $r" "lan-device 192.168.1.20 80")"
  SELFTEST_LINES="FAIL  lan-device 192.168.1.20:80 answered the guest ($r)"
  echo "verify $r $(verify_leak)"
done
"""
    out = [" ".join(ln.split()) for ln in _ok(_desktop(body)).splitlines()]
    assert out == [
        "probe reached HOLD",
        "verify reached HOLD",
        "probe refused HOLD",
        "verify refused HOLD",
        "probe blocked",
        "verify blocked",
        "probe error:Network_is_unreachable",
        "verify error:Network_is_unreachable",
    ], out


def test_netwatch_counts_events_while_net_changed_waits():
    # net-changed can wait for the fence lock. The events that come during
    # that wait must be counted when they come, not after it.
    body = r"""
load_conf() { :; }; systemctl() { :; }
ip() { local i; for i in 1 2 3 4; do echo "192.0.2.$i dev eth0"; sleep 0.5; done; }
cmd_net_changed() { [ -e "$T/once" ] && return 0; touch "$T/once"; sleep 2; net_events_read | cut -d' ' -f2; }
cmd_netwatch
"""
    assert _ok(_desktop(body)).split() == ["4"]


def test_each_netwatch_run_publishes_a_count_of_its_own_and_starts_a_pass():
    body = r"""
load_conf() { :; }; systemctl() { echo "systemctl $*" >>"$T/calls"; }; ip() { :; }
cmd_netwatch; a=$(net_events_read); cmd_netwatch; b=$(net_events_read)
[ "${a##* }" = 0 ] && [ "${b##* }" = 0 ] && [ "${a% *}" != "${b% *}" ] && echo FRESH
sort -u "$T/calls"
"""
    assert _ok(_desktop(body)).splitlines() == ["FRESH", "systemctl start --no-block cashpilot-vm-guard.service"]


def test_a_count_netwatch_cannot_write_is_taken_away_and_the_link_set_down():
    # A count left as it was would read as a quiet network. The run ends at
    # once, so systemd starts one with a new identity: a monitor that stays
    # quiet after the failed write must not keep it alive.
    body = r"""
load_conf() { :; }; systemctl() { :; }; warn() { :; }
nsx() { echo "nsx $*" >>"$T/calls"; }
mkdir -p "$T/bin"; printf '#!/bin/sh\necho "192.0.2.1 dev eth0"\nsleep 30\n' >"$T/bin/ip"; command chmod +x "$T/bin/ip"; PATH=$T/bin:$PATH
cmd_net_changed() { :; }
mv() { if [ -e "$T/published" ]; then return 1; fi; touch "$T/published"; command mv "$@"; }
t0=$SECONDS; rc=0; cmd_netwatch || rc=$?
echo "rc=$rc count=[$(net_events_read)] quick=$([ $((SECONDS - t0)) -lt 10 ] && echo yes || echo no)"; cat "$T/calls"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == ["rc=1 count=[] quick=yes", "nsx ip link set cpvm-tap down"], out


def test_no_pass_connects_the_guest_while_no_netwatch_counts_events():
    # Without a count, a change of network that came and went during the
    # render would go unseen: the guest stays cut off and the page says why.
    body = (
        _GUARD_DESKTOP
        + r"""
touch "$T/up"; rm -f "$RUN_DIR/net.events"; path_inputs() { echo p; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"; sed -n 2p "$RUN_DIR/guard.state"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out[:2] == ["rc=1", "cut"], out
    assert out[-1].startswith("the network watcher is not running"), out


@pytest.mark.skipif(sys.platform != "linux", reason="GNU stat")
def test_an_egress_lookup_made_while_the_network_changed_is_not_reused():
    # The lookup goes out on a network that comes and goes during it: its
    # answer is cached under the inputs read before it, so the event count it
    # noted must keep the next render from taking it.
    out = _run(
        "T=$(mktemp -d)\n"
        + _NET_FILES
        + r"""
getent() { :; }; mkdir -p "$RUN_DIR"; echo "ab 0" >"$RUN_DIR/net.events"
nsx() {
  [ "$1" = curl ] || return 0
  echo lookup >>"$T/lookups"
  [ -e "$T/flapped" ] || { touch "$T/flapped"; echo "ab 1" >"$RUN_DIR/net.events"; }
  echo 198.51.100.9
}
for i in 1 2 3; do orig_egress_ip >/dev/null; done; wc -l <"$T/lookups"
"""
    )
    # The first lookup saw an event, so the second is made again; the third reuses it.
    assert out.split() == ["2"]


@pytest.mark.parametrize(
    ("state", "want"), [("0", "read"), ("252", "offline"), ("252-up", "unreadable"), ("1", "unreadable"), ("none", "")]
)
def test_firewalld_trusted_reads_as_absent_only_from_a_daemon_known_to_be_stopped(state, want):
    body = r"""
STATE_RC=$1
has() { case $1 in firewall-cmd) [ "$STATE_RC" != none ] ;; firewall-offline-cmd) true ;; *) command -v "$1" >/dev/null ;; esac; }
# 252-up: firewall-cmd says "not running", but systemd says the daemon runs.
systemctl() { [ "$STATE_RC" = 252-up ] && [ "$1" = is-active ]; }
firewall-cmd() { if [ "$1" = --state ]; then return "${STATE_RC%-up}"; fi; echo read; }
firewall-offline-cmd() { echo offline; }
if out=$(firewalld_saved_trusted); then sort -u <<<"$out" | head -1; else echo unreadable; fi
"""
    got = _ok(_desktop(body, state)).strip()
    assert got == (want if state != "none" else "offline"), got


@pytest.mark.parametrize("tap", ["up", "down"])
def test_a_watcher_that_stops_takes_its_count_away_and_cuts_the_guest(tap):
    # Until a new run counts, a change of network would go unseen.
    body = r"""
need_root() { :; }; load_conf() { :; }; tap_state() { echo down; }; nsx() { echo "nsx $*"; }; record_cut() { echo "record_cut $1"; }
guest_in_ns() { :; }; log() { :; }; [ "$1" = down ] || echo ok >"$RUN_DIR/guard.state"
( main netwatch-stop ); echo "count=[$(net_events_read)]"
"""
    out = _ok(_desktop(body, tap)).splitlines()
    # Lowered at once, and again when no raise can be under way any more.
    want = ["nsx ip link set cpvm-tap down"] * 2 + (["record_cut the network watcher stopped"] if tap == "up" else [])
    assert out == [*want, "count=[]"], out


@pytest.mark.parametrize(
    ("listing", "want"),
    [("cpvm-host", "yes"), ("docker0 cpvm-host-backup", "no"), ("docker0\ncpvm-host", "yes"), ("", "no")],
)
def test_a_firewalld_list_names_the_veth_only_by_its_whole_name(listing, want):
    out = _ok(_desktop('fw_lists_veth "$1" && echo yes || echo no', listing))
    assert out.strip() == want


def test_install_starts_the_guard_timer_only_once_the_watcher_counts_events():
    # The timer's first pass, started before the watcher's count, cannot
    # connect the guest, and the watcher's own start of a pass queues nothing
    # while it runs: the guest then waited a minute for the next pass, past
    # install's 60 s wait for the fence (seen on a real KVM kernel).
    body = r"""
CALLS=$(mktemp)
rm -f "$RUN_DIR/net.events"
is_unraid() { return 1; }
systemctl() {
  echo "systemctl $* count=[$(net_events_read)]" >>"$CALLS"
  if [ "$2" = cashpilot-vm-netwatch.service ]; then echo "ab 0" >"$RUN_DIR/net.events"; fi
}
svc_start; cat "$CALLS"
"""
    assert _ok(_desktop(body)).splitlines() == [
        "systemctl start cashpilot-vm-net.service count=[]",
        "systemctl start cashpilot-vm-netwatch.service count=[]",
        "systemctl start cashpilot-vm-guard.timer count=[ab 0]",
        "systemctl start cashpilot-vm.service count=[ab 0]",
    ]


@pytest.mark.parametrize("heal", [False, True])
def test_a_marked_pair_is_made_again_and_a_new_pair_is_never_left_half_made(heal):
    # The namespace's end is made in the namespace, so no move into it can
    # fail half way. A pair whose namespace end is still in the host's
    # namespace and carries the guest's alias (heal) is made again; a new
    # pair whose alias cannot be set goes at once, or the next pass would
    # skip it and never prove it ours. An older script's pair has no alias:
    # test_an_older_scripts_unmarked_pair_goes_by_the_documented_step.
    out = _run(
        """
HEAL=$1; CALLS=$(mktemp); T=$(mktemp -d); [ "$HEAL" = yes ] && touch "$T/cpvm-host" "$T/cpvm-ns"
ns_exists() { :; }; sysctl() { :; }; nsx() { :; }; warn() { :; }; host_rules_ensure() { :; }; ns_inode() { echo 1; }
ip() {
  echo "ip $*" >>"$CALLS"
  case "$*" in
    "link show "*) [ -e "$T/$3" ] ;;
    "-o -d link show dev cpvm-ns") [ -e "$T/cpvm-ns" ] && echo '6: cpvm-ns@cpvm-host: <BROADCAST> mtu 1500\\    link/ether aa:bb:cc:dd:ee:ff \\    veth addrgenmode eui64 \\    alias cashpilot-vm' ;;
    "link add cpvm-host type veth peer name cpvm-ns netns cashpilot-vm") touch "$T/cpvm-host" ;;
    "link set dev cpvm-host alias cashpilot-vm") [ "$HEAL" = yes ] ;;
    "link del "*) rm -f "$T/cpvm-host" "$T/cpvm-ns" ;;
    *) return 0 ;;
  esac
}
net_up_steps && echo STEPS=0 || echo STEPS=1
ls "$T"; grep -E '^ip link (add|del|set cpvm-ns)' "$CALLS"
""",
        "yes" if heal else "no",
    )
    if heal:
        assert out.splitlines() == [
            "STEPS=0",
            "cpvm-host",
            "ip link del cpvm-ns",
            "ip link add cpvm-host type veth peer name cpvm-ns netns cashpilot-vm",
        ]
    else:
        assert out.splitlines() == [
            "STEPS=1",
            "ip link add cpvm-host type veth peer name cpvm-ns netns cashpilot-vm",
            "ip link del cpvm-host",
        ]


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc/<pid>/stat")
@needs_flock
def test_a_proof_killed_past_its_exit_trap_does_not_read_as_running():
    # The OOM killer or kill -9 skips the EXIT trap, so proof.running stays.
    # status.json must not say a proof runs, or Verify waits for a proof that
    # never ends until a later one starts some 5 minutes on.
    body = r"""
SCRIPT=$1; mkfifo "$T/wait"
tap_state() { echo up; }; guest_pid() { return 1; }; guest_path() { return 1; }; ip() { :; }; host_addrs() { :; }
running() { status_json up stopped | python3 -c 'import json,sys; print(json.load(sys.stdin)["proof_running"])'; }
cat >"$T/proof.sh" <<EOF
source "$SCRIPT"
DESKTOP=1; RUN_DIR=$RUN_DIR; STATE=$STATE; STATUS_DIR=$STATUS_DIR; DESKTOP_DIR=$DESKTOP_DIR
NET_BASE=10.213.0; derive_net
echo yes >"\$STATE/provisioned"; echo 4 >"\$RUN_DIR/gen"; echo 7 >"\$RUN_DIR/cut.count"
tap_up() { :; }; tap_state() { echo up; }; log() { :; }; write_status() { :; }
selftest_once() { touch "$T/started"; read -r -t 30 _ <>"$T/wait"; }
proof_desktop
EOF
bash "$T/proof.sh" & pid=$!
for _ in $(seq 100); do [ -e "$T/started" ] && break; sleep 0.1; done
echo "alive=$(running)"
kill -9 "$pid"; wait "$pid" 2>/dev/null || true
[ -e "$RUN_DIR/proof.running" ] && echo marker-left
echo "killed=$(running)"
# A marker an older script left, empty, and one whose PID is now another process.
: >"$RUN_DIR/proof.running"; echo "empty=$(running)"
echo "$$ 1" >"$RUN_DIR/proof.running"; echo "reused=$(running)"
"""
    out = _ok(_desktop(body, str(SCRIPT))).split()
    assert out == ["alive=True", "marker-left", "killed=False", "empty=False", "reused=False"]


@pytest.mark.parametrize(
    ("tap", "golden", "cut_lowers", "starts"),
    [
        # A tap that cannot be read may be up: no start over it.
        ("unreadable", "g", False, False),
        ("up", "g", False, False),
        # link_cut's fallback counts a guest with no QEMU as gone whatever the
        # tap reads: the tap itself must read down after the cut.
        ("up", "other", False, False),
        ("up", "other", True, True),
        ("up", "g", True, True),
        ("down", "other", True, True),
    ],
)
def test_the_guest_never_starts_over_a_tap_that_is_not_proven_down_or_matched(tap, golden, cut_lowers, starts):
    body = r"""
TAP_NOW=$1; echo "$2" >"$STATE/fence.golden"; LOWERS=$3; echo "$TAP_NOW" >"$T/tap"
mkdir -p "$T/bin"; printf '#!/bin/sh\necho QEMU-STARTED\n' >"$T/bin/ip"; chmod +x "$T/bin/ip"; PATH="$T/bin:$PATH"
load_conf() { :; }; qemu_bin() { echo qemu; }; ns_exists() { :; }; ns_ready() { :; }; chown() { :; }
qemu_args() { printf '%s\0' -name cashpilot-vm; }; ns_fingerprint() { echo g; }
tap_state() { cat "$T/tap"; }
link_cut() { echo link_cut; [ "$LOWERS" = no ] || echo down >"$T/tap"; }
rc=0; (guest_run) 2>/dev/null || rc=$?; echo "rc=$rc"
"""
    out = _ok(_desktop(body, tap, golden, "yes" if cut_lowers else "no")).split()
    assert ("QEMU-STARTED" in out) is starts, out
    # Whatever the link and the fence look like: every start cuts first.
    assert "link_cut" in out
    if not starts:
        assert out[-1] == "rc=1"


@needs_flock
def test_the_guards_ok_goes_out_with_the_network_its_pass_checked():
    # A host address that changes during or after a pass, before net-changed
    # moves gen, must not reach status.json beside that pass's ok: Desktop's
    # PathMatches would take the old ok as one for the new network.
    body = (
        r"""
eval "real_$(declare -f write_status)"
"""
        + _GUARD_DESKTOP
        + r"""
mkdir -p "$DESKTOP_DIR"; touch "$T/up"; path_inputs() { echo same; }; echo 192.168.1.10 >"$T/addrs"
host_addrs() { cat "$T/addrs"; }; guest_path() { echo "eth0 192.168.1.1"; }; ip() { echo "default via 192.168.1.1 dev eth0"; }
# The change lands during the pass, after its look at the network.
render_ns_rules() { echo 192.168.1.77 >"$T/addrs"; echo rules; }
write_status() { real_write_status; addrs >>"$T/seen"; }
addrs() { python3 -c 'import json,sys; s=json.load(open(sys.argv[1])); print(s["guard"]["state"], *s["path"]["addrs"])' "$STATUS_DIR/status.json"; }
guard_pass
real_write_status; addrs >>"$T/seen"
cat "$T/seen"
# A guard.state an older script wrote has no path: no ok, and it matches no network.
printf 'ok\nmatch\n100\n' >"$RUN_DIR/guard.state"; real_write_status; addrs
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out[:-1] and set(out[:-1]) == {"ok 192.168.1.10"}, out
    assert out[-1] == "failed none"


# A guest_run with the host stubbed: the tap reads as $T/tap says (missing:
# the read fails), and a launch is a line in $CALLS. The launch also notes
# whether the guard lock's descriptor reached it.
_GUEST_RUN = r"""
CALLS=$T/calls; : >"$CALLS"; log() { :; }; warn() { :; }; chown() { :; }
is_unraid() { :; }; load_conf() { :; }; qemu_bin() { echo /bin/true; }; qemu_args() { printf '%s\0' -name x; }
echo g >"$STATE/fence.golden"; ns_fingerprint() { echo g; }
nsx() {
  case "$*" in
    "ip -o link show cpvm-tap") [ -e "$T/tap" ] || return 1; read -r t <"$T/tap"; [ "$t" = up ] && echo "5: cpvm-tap: <BROADCAST,UP>" || echo "5: cpvm-tap: <BROADCAST>" ;;
    "ip -4 -o addr show dev cpvm-tap") [ -e "$T/tap" ] && echo "5: cpvm-tap    inet 10.213.0.1/30 scope global cpvm-tap" ;;
    "ip link set cpvm-tap down") [ ! -e "$T/tap" ] || echo down >"$T/tap" ;;
    "ip link set cpvm-tap up") [ ! -e "$T/tap" ] || echo up >"$T/tap" ;;
  esac
  return 0
}
setsid() {
  local fd9=closed; [ -e "/proc/$BASHPID/fd/9" ] && fd9=open
  echo "launch tap=$(cat "$T/tap" 2>/dev/null || echo unreadable) guard-lock-fd=$fd9" >>"$CALLS"; touch "$T/launched"
  sleep 1  # a QEMU that runs: guest_run waits for its PID while it lives
}
guest_pid() { [ -e "$T/launched" ] && echo 4242; }
"""


# The guest's whole life on a stubbed host, through the script's own entry
# points: each `"$BIN" <command>` is a process of its own, as from Unraid's
# hooks and cron line or from systemd. A QEMU is a real process that sleeps
# (`cashpilot-vm-qemu` in its command line, so guest_pid takes it), and the
# test reads at the end whether one still runs. On Unraid it is started by
# setsid; on systemd by the unit's `run`, through an `ip netns exec` on PATH.
# systemd is a small model of what it does with the guest's unit: its state
# in $T/unit-state (inactive, active, auto-restart: a failure that waits out
# RestartSec, deactivating) and a queued start in $T/job. systemctl changes
# them as systemd does: a start queues a job; a stop cancels a queued start
# or a pending restart, and stops a running unit through its ExecStop
# (`shutdown`); a kill kills every process of the unit ($T/unit, and in
# $T/cgroup its gate and run, so a kill from the gate kills the gate). A
# --no-block call is carried out at once: systemd runs its jobs in the order
# they came, the last one for the unit wins, and no test here sends one
# while another process waits on systemd. sd_tick, in the test's own
# shell, is systemd's loop: a main process that ended runs ExecStop with
# EXIT_CODE set, then a failure waits for its restart and a clean end leaves
# the unit inactive (sd_reap, alone: RestartSec is not over yet); a pending restart (RestartSec is over) or a queued job
# runs the unit's start: its ExecStartPre gate when the script's unit has
# one, then ExecStart. A start whose net unit failed starts nothing when the
# script's unit Requires= it (sd_boot). The hooks in $T: net-up-fails (the
# next net_up fails), net-broken (every net_up fails while it is there),
# qemu-fails (the next QEMU exits before its PID file), qemu-slow (the next
# QEMU never writes its PID file), stop-before-pid (a `stop` runs between
# the start of QEMU and its PID file), stop-after-read (a `stop` starts right
# after guest_run read the desired state, and guest_run goes on once that
# stop waits on the fence lock: $T/lock-wait), outside-ns (the guest reads
# as outside the fence's namespace), no-conf (the config cannot be read),
# kill-not-reaped (a `systemctl kill` kills nothing), system-state and
# restart-job (what systemctl reports), and real-guest-stop (the script's
# own guest_stop).
_LIFE = r"""
SCRIPT_PATH=$1
mkdir -p "$T/path" "$CONF_DIR"; : >"$CONF"; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
cat >"$T/path/ip" <<'IP'
#!/bin/bash
[ "$1 $2" = "netns exec" ] || exit 0
# Told to the test's kill guard: a kill may reach it once it is gone.
[ -z "${CPVM_KILL_SEEN:-}" ] || echo "$$" >>"$CPVM_KILL_SEEN"
exec -a cashpilot-vm-qemu sleep 30
IP
chmod +x "$T/path/ip"
{
  declare -p T RUN_DIR STATE CONF CONF_DIR DESKTOP_DIR STATUS_DIR NETNS_ETC BIN WRAPPER UNIT_DIR
  cat <<'STUBS'
# The stand-ins it starts, for the test's kill guard: it lets a kill reach
# one that is gone only when the test said it started it.
spawned() { ! declare -F cpvm_spawned >/dev/null || cpvm_spawned "$@"; }
DESKTOP=0; NET_BASE=10.213.0; derive_net
need_root() { :; }; load_conf() { [ ! -e "$T/no-conf" ]; }; log() { :; }; warn() { :; }; chown() { :; }; selftest_if_asked() { :; }
qemu_bin() { echo /bin/true; }; qemu_args() { printf '%s\0' -name x; }; pgrep() { return 1; }
guest_in_ns() { [ ! -e "$T/outside-ns" ]; }; host_rules_ensure() { :; }; apply_ns_rules() { :; }; render_ns_rules() { echo rules; }; ns_fingerprint() { echo g; }
ns_exists() { :; }; ns_ready() { [ -e "$T/tap" ]; }; guest_ssh() { return 1; }
# Alive: there, and not a zombie a test's shell has not reaped yet.
alive() { local s; read -r _ _ s _ <"/proc/$1/stat" 2>/dev/null && [ "$s" != Z ]; }
# By its program name alone: until it execs, a new process carries the whole
# command line of the test, which holds that name too.
is_qemu() { local a0=""; alive "$1" && read -r -d '' a0 2>/dev/null <"/proc/$1/cmdline" && [ "$a0" = cashpilot-vm-qemu ]; }
guest_pidfile_proc() { is_qemu "$1"; }
guest_qemu_pids() { local p; for p in $(cat "$T/qemus" 2>/dev/null); do is_qemu "$p" && echo "$p"; done; return 0; }
# A wait on the fence lock says so first.
flock() {
  if [ "$1" = -w ] && ! command flock -n "${*: -1}"; then : >"$T/lock-wait"; fi
  command flock "$@"
}
eval "real_desired_read() $(declare -f desired_read | tail -n +2)"
desired_read() {
  real_desired_read
  if [ "${FUNCNAME[1]}" = guest_run ] && [ -e "$T/stop-after-read" ]; then
    rm -f "$T/stop-after-read" "$T/lock-wait"
    # Not the lock guest_run holds: a stop of its own, from another process.
    ( exec 8>&- 9>&-; "$BIN" stop >/dev/null 2>&1; touch "$T/stop-done" ) </dev/null >/dev/null 2>&1 &
    local i; for i in $(seq 600); do [ -e "$T/lock-wait" ] || [ -e "$T/stop-done" ] && break; sleep 0.05; done
  fi
}
net_up() {
  if [ -e "$T/net-up-fails" ]; then rm -f "$T/net-up-fails"; return 1; fi
  [ ! -e "$T/net-broken" ] || return 1
  [ -e "$T/tap" ] || echo down >"$T/tap"
}
tap_up() { [ "$(cat "$T/tap" 2>/dev/null)" = up ]; }
nsx() {
  case "$*" in
    "ip -o link show cpvm-tap") [ -e "$T/tap" ] || return 1; [ "$(cat "$T/tap")" = up ] && echo "5: cpvm-tap: <BROADCAST,UP>" || echo "5: cpvm-tap: <BROADCAST>" ;;
    "ip link set cpvm-tap down") [ ! -e "$T/tap" ] || echo down >"$T/tap" ;;
    "ip link set cpvm-tap up") [ ! -e "$T/tap" ] || echo up >"$T/tap" ;;
  esac
  return 0
}
[ -e "$T/real-guest-stop" ] || guest_stop() { local pid; pid=$(guest_pid) || return 0; kill "$pid" 2>/dev/null || true; }
stop_between() {
  [ -e "$T/stop-before-pid" ] || return 0
  rm -f "$T/stop-before-pid" "$T/lock-wait"
  ( exec 8>&- 9>&-; "$BIN" stop >/dev/null 2>&1; touch "$T/stop-done" ) </dev/null >/dev/null 2>&1 &
  local i; for i in $(seq 600); do [ -e "$T/lock-wait" ] || [ -e "$T/stop-done" ] && break; sleep 0.05; done
}
setsid() {
  local q fd9=closed; [ -e "/proc/$BASHPID/fd/9" ] && fd9=open
  echo "launch guard-lock-fd=$fd9" >>"$T/calls"
  if [ -e "$T/qemu-fails" ]; then rm -f "$T/qemu-fails"; return 1; fi
  if [ -e "$T/qemu-slow" ]; then rm -f "$T/qemu-slow"; echo "$BASHPID" >>"$T/qemus"; spawned "$BASHPID"; exec -a cashpilot-vm-qemu sleep 30; fi
  bash -c 'exec -a cashpilot-vm-qemu sleep 30' </dev/null >/dev/null 2>&1 &
  q=$!; echo "$q" >>"$T/qemus"; spawned "$q"
  stop_between
  echo "$q" >"$RUN_DIR/qemu.pid"
  wait "$q" || true
}
unit_state() { cat "$T/unit-state" 2>/dev/null || echo inactive; }
in_guest_unit() { grep -qx "$$" "$T/cgroup" 2>/dev/null; }
unit_alive() { local p; for p in $(cat "$T/unit" 2>/dev/null); do alive "$p" && return 0; done; return 1; }
unit_kill() { local p; for p in $(cat "$T/unit" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done; }
systemctl() {
  local p
  case "$*" in
    "start cashpilot-vm.service" | "start --no-block cashpilot-vm.service" | "enable -q --now cashpilot-vm.service" | "enable -q --now --no-block cashpilot-vm.service")
      echo start >>"$T/calls"; [ "$(unit_state)" = active ] || echo start >"$T/job" ;;
    "stop cashpilot-vm.service" | "stop --no-block cashpilot-vm.service" | "disable -q --now cashpilot-vm.service" | "disable -q --now --no-block cashpilot-vm.service")
      echo stop >>"$T/calls"; rm -f "$T/job"
      if [ "$(unit_state)" = active ]; then
        echo deactivating >"$T/unit-state"
        "$BIN" shutdown </dev/null >/dev/null 2>&1 || true
        unit_kill
      fi
      echo inactive >"$T/unit-state" ;;
    # Every process of the unit, the caller too when it is one: its gate.
    "kill -s KILL cashpilot-vm.service")
      echo kill >>"$T/calls"
      [ -e "$T/kill-not-reaped" ] || for p in $(cat "$T/unit" "$T/cgroup" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done ;;
    "is-system-running") cat "$T/system-state" 2>/dev/null || echo running ;;
    "list-jobs --no-legend cashpilot-vm.service") [ ! -e "$T/restart-job" ] || echo "7 cashpilot-vm.service restart running" ;;
    "show -p MainPID --value cashpilot-vm.service")
      if [ "$(unit_state)" = active ] || [ "$(unit_state)" = deactivating ]; then
        for p in $(cat "$T/unit" 2>/dev/null); do alive "$p" && { echo "$p"; return 0; }; done
      fi
      echo 0 ;;
    "show -p ActiveState --value cashpilot-vm.service")
      case "$(unit_state)" in auto-restart) echo activating ;; *) unit_state ;; esac ;;
  esac
  return 0
}
STUBS
} >"$T/stubs.sh"
printf '#!/bin/bash\nset -euo pipefail\nsource %q\nsource %q\nmain "$@"\n' "$SCRIPT_PATH" "$T/stubs.sh" >"$BIN"; chmod +x "$BIN"
: >"$T/calls"
source "$T/stubs.sh"
# The unit's start, as the script writes the unit: its gate first, when it
# has one, then `run`, whose process is the unit's main process. Returns once
# that process runs QEMU or ended.
unit_start() {
  local u i
  if grep -q '^ExecStartPre=\$BIN run --check$' "$SCRIPT_PATH" &&
    ! ( echo "$BASHPID" >>"$T/cgroup"; spawned "$BASHPID"; PATH="$T/path:$PATH" exec "$BIN" run --check </dev/null >/dev/null 2>&1 ); then
    echo gate-failed >>"$T/calls"; echo auto-restart >"$T/unit-state"; return 0
  fi
  ( echo "$BASHPID" >>"$T/cgroup"; spawned "$BASHPID"; PATH="$T/path:$PATH" exec "$BIN" run </dev/null >/dev/null 2>&1 ) &
  u=$!; echo "$u" >>"$T/unit"; echo "$u" >>"$T/qemus"; echo active >"$T/unit-state"
  for i in $(seq 200); do is_qemu "$u" || ! alive "$u" && break; sleep 0.05; done
}
sd_reap() {
  local rc=0 u
  [ "$(unit_state)" = active ] && ! unit_alive || return 0
  u=$(tail -1 "$T/unit"); wait "$u" 2>/dev/null || rc=$?
  EXIT_CODE=x "$BIN" shutdown </dev/null >/dev/null 2>&1 || true
  if [ "$rc" = 0 ]; then echo inactive; else echo auto-restart; fi >"$T/unit-state"
}
sd_tick() {
  sd_reap
  if [ "$(unit_state)" = auto-restart ] || { [ -e "$T/job" ] && [ "$(unit_state)" = inactive ]; }; then
    rm -f "$T/job"; unit_start
  fi
}
# The boot: the net unit's start, then the guest unit's, which a failed net
# unit stops when the script's unit Requires= it.
sd_boot() {
  local net=ok
  "$BIN" net-up </dev/null >/dev/null 2>&1 || net=failed
  if [ "$net" = failed ] && grep -q '^Requires=cashpilot-vm-net.service$' "$SCRIPT_PATH"; then
    echo dependency-failed >>"$T/calls"; return 0
  fi
  unit_start
}
running() { local p n=0; for p in $(cat "$T/qemus" 2>/dev/null); do is_qemu "$p" && n=$((n + 1)); done; echo "$n"; }
qemu_started() { local p; for p in $(cat "$T/unit" 2>/dev/null); do is_qemu "$p" && return 0; done; return 1; }
# A QEMU the guest runs, that no start of this script made: an older
# script's, or one with no PID file. Returns once it runs as QEMU.
stray_qemu() {
  local i
  bash -c 'exec -a cashpilot-vm-qemu sleep 30' </dev/null >/dev/null 2>&1 &
  echo "$!" >>"$T/qemus"; spawned "$!"; [ -z "${1:-}" ] || { echo "$!" >>"$T/unit"; echo active >"$T/unit-state"; }
  for i in $(seq 200); do is_qemu "$!" && break; sleep 0.05; done
}
end() {
  local p alive=0 i
  for i in $(seq 600); do [ ! -e "$T/stop-wait" ] || [ -e "$T/stop-done" ] && break; sleep 0.05; done
  for p in $(cat "$T/qemus" 2>/dev/null); do
    if is_qemu "$p"; then alive=$((alive + 1)); kill -9 "$p" 2>/dev/null || true; fi
  done
  echo "launches=$(grep -c launch "$T/calls" || true) qemu-running=$alive"
}
"""


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize("case", ["clean", "first-net-up-fails", "qemu-fails-once", "stopped-meanwhile"])
def test_unraid_starts_the_guest_one_way_that_survives_a_failed_first_try_and_a_stop(case):
    # Unraid's disks-mounted hook runs `start` once, and its cron line runs
    # only `guard` after it. The start must still happen when the first
    # net-up fails or QEMU fails once (the next guard pass starts it), and a
    # stop that lands between QEMU's start and its PID file must leave no
    # QEMU running, and none started after it.
    body = (
        _LIFE
        + r"""
case "$2" in
  first-net-up-fails) touch "$T/net-up-fails" ;;
  qemu-fails-once) touch "$T/qemu-fails" ;;
  stopped-meanwhile) touch "$T/stop-before-pid" "$T/stop-wait" ;;
esac
echo "is_unraid() { :; }" >>"$T/stubs.sh"
"$BIN" start >/dev/null 2>&1 || true
for _ in 1 2; do "$BIN" guard >/dev/null 2>&1 || true; done
end
"""
    )
    out = _ok(_desktop(body, str(SCRIPT), case)).strip()
    if case == "stopped-meanwhile":
        assert out == "launches=1 qemu-running=0", out
    else:
        assert out.split()[1] == "qemu-running=1", out
        # Once QEMU runs, no pass starts another; QEMU never holds the guard lock.
        assert out.split()[0] == ("launches=2" if case == "qemu-fails-once" else "launches=1"), out
        assert "guard-lock-fd=open" not in _ok(_desktop(body + 'cat "$T/calls"\n', str(SCRIPT), case)), out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize("when", ["before-the-job-runs", "after-qemu-started"])
def test_a_stop_between_a_queued_start_and_the_pid_file_leaves_no_guest(when):
    # systemd: a start of the unit is queued. A server-mode `stop` lands
    # before that start runs, or after its QEMU started but before QEMU wrote
    # the PID file that guest_stop goes by. Either way no QEMU may be running
    # at the end, and nothing starts one after it.
    body = (
        _LIFE
        + r"""
echo "is_unraid() { return 1; }" >>"$T/stubs.sh"
echo down >"$T/tap"; systemctl start cashpilot-vm.service
if [ "$2" = before-the-job-runs ]; then
  "$BIN" stop >/dev/null 2>&1 || true
  sd_tick
else
  sd_tick; qemu_started && echo qemu-started
  "$BIN" stop >/dev/null 2>&1 || true
fi
for _ in 1 2; do "$BIN" guard >/dev/null 2>&1 || true; sd_tick; done
echo "running=$(running) state=$(unit_state)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT), when)).splitlines()
    assert out[-1] == "running=0 state=inactive", out
    if when == "after-qemu-started":
        assert "qemu-started" in out, out


_SYSTEMD = 'echo "is_unraid() { return 1; }" >>"$T/stubs.sh"\n'
_UNRAID = 'echo "is_unraid() { :; }" >>"$T/stubs.sh"\n'


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_an_unraid_stop_while_a_start_reads_the_desired_state_holds_for_good():
    # A `stop` starts right after guest_run read "up", and guest_run goes on
    # once that stop waits for the fence lock. guest_run must write nothing
    # after its read that could undo the stop's down: the guest ends
    # stopped, and three guard passes after it start nothing.
    body = (
        _LIFE
        + _UNRAID
        + r"""
echo down >"$T/tap"; echo up >"$RUN_DIR/desired"; touch "$T/stop-after-read"
"$BIN" guard >/dev/null 2>&1 || true
for _ in $(seq 600); do [ -e "$T/stop-done" ] && break; sleep 0.05; done
echo "after-stop running=$(running) desired=$(cat "$RUN_DIR/desired")"
for _ in 1 2 3; do "$BIN" guard >/dev/null 2>&1 || true; done
echo "after-3-passes running=$(running) desired=$(cat "$RUN_DIR/desired") tap=$(cat "$T/tap")"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT))).splitlines()
    assert out == ["after-stop running=0 desired=down", "after-3-passes running=0 desired=down tap=down"], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize("case", ["pid-file-never-written", "stop-finds-qemu-without-pid-file"])
def test_a_qemu_without_its_pid_file_is_never_left_running(case):
    # pid-file-never-written: QEMU runs but writes no PID file within
    # guest_run's wait; guest_run gives up, and its QEMU must go with it,
    # or nothing would know it is the guest. stop-finds-qemu-without-pid-file:
    # a QEMU of the guest runs with no PID file; `stop` must find and end it.
    body = (
        _LIFE
        + _UNRAID
        + r"""
touch "$T/real-guest-stop"; echo down >"$T/tap"
if [ "$2" = pid-file-never-written ]; then
  touch "$T/qemu-slow"; "$BIN" start >/dev/null 2>&1 || true
else
  echo up >"$RUN_DIR/desired"; stray_qemu
  echo "before running=$(running)"
  "$BIN" stop >/dev/null 2>&1 || true
fi
echo "running=$(running)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT), case)).splitlines()
    if case == "pid-file-never-written":
        assert out == ["running=0"], out
    else:
        assert out == ["before running=1", "running=0"], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_the_guard_holds_a_stopped_unraid_guest_down():
    # The record says down, yet a QEMU of the guest runs over an up tap and a
    # fence that matches: a start that raced a stop. The guard keeps the
    # tap down, stops that QEMU, and starts nothing.
    body = (
        _LIFE
        + _UNRAID
        + r"""
echo up >"$T/tap"; echo down >"$RUN_DIR/desired"; stray_qemu
echo "before running=$(running)"
for _ in 1 2; do "$BIN" guard >/dev/null 2>&1 || true; done
echo "running=$(running) tap=$(cat "$T/tap") launches=$(grep -c launch "$T/calls" || true)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT))).splitlines()
    assert out == ["before running=1", "running=0 tap=down launches=0"], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize(
    ("how", "after"),
    [
        ("systemctl-stop", 0),
        ("stop-in-the-restart-backoff", 0),
        ("stop-after-a-guard-halt", 0),
        ("crash", 1),
        ("guard-halt", 1),
        ("guard-halt-then-the-gate-fails-7-times", 1),
    ],
)
def test_a_systemd_guest_comes_back_after_every_end_but_a_stop_someone_asked_for(how, after):
    # systemd owns the guest's run or stop. A `systemctl stop` holds through
    # three guard passes, also when it lands while systemd waits out
    # RestartSec after a crash or the guard's halt (it cancels the restart,
    # and runs no ExecStop: nothing runs). A crash and the guard's halt are
    # no such stop: Restart= starts the guest again, through the gate, which
    # fails as long as the namespace cannot be set up and passes once it can.
    body = (
        _LIFE
        + _SYSTEMD
        + r"""
echo down >"$T/tap"
"$BIN" start >/dev/null 2>&1 || true; sd_tick
echo "before running=$(running)"
case "$2" in
  systemctl-stop) systemctl stop cashpilot-vm.service ;;
  stop-in-the-restart-backoff) unit_kill; sd_reap; systemctl stop cashpilot-vm.service ;;
  stop-after-a-guard-halt) touch "$T/outside-ns"; "$BIN" guard >/dev/null 2>&1 || true; rm -f "$T/outside-ns"; sd_reap; systemctl stop cashpilot-vm.service ;;
  crash) unit_kill ;;
  guard-halt) touch "$T/outside-ns"; "$BIN" guard >/dev/null 2>&1 || true; rm -f "$T/outside-ns" ;;
  guard-halt-then-the-gate-fails-7-times)
    touch "$T/outside-ns"; "$BIN" guard >/dev/null 2>&1 || true; rm -f "$T/outside-ns"
    rm -f "$T/tap"; touch "$T/net-broken"
    for _ in 1 2 3 4 5 6 7; do sd_tick; done
    echo "gate-failures=$(grep -c gate-failed "$T/calls" || true) running=$(running)"
    rm -f "$T/net-broken" ;;
esac
echo "stopped running=$(running)"
for _ in 1 2 3; do "$BIN" guard >/dev/null 2>&1 || true; sd_tick; done
echo "after running=$(running)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT), how)).splitlines()
    assert out[0] == "before running=1", out
    assert out[-2:] == ["stopped running=0", f"after running={after}"], out
    if how == "guard-halt-then-the-gate-fails-7-times":
        assert out[1] == "gate-failures=7 running=0", out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_a_systemctl_stop_holds_while_another_process_holds_the_fence_lock():
    # A guard pass can hold the fence lock for many seconds (the host's rules
    # repair). A `systemctl stop` meanwhile must still hold: its ExecStop
    # never waits on that lock to record anything.
    body = (
        _LIFE
        + _SYSTEMD
        + r"""
echo down >"$T/tap"
"$BIN" start >/dev/null 2>&1 || true; sd_tick
echo "before running=$(running)"
mkfifo "$T/release"
( exec 8>"$RUN_DIR/link.lock"; command flock 8; : >"$T/held"; read -r _ <"$T/release" ) &
H=$!
for _ in $(seq 600); do [ -e "$T/held" ] && break; sleep 0.05; done
systemctl stop cashpilot-vm.service
echo go >"$T/release"; wait "$H"
for _ in 1 2 3; do "$BIN" guard >/dev/null 2>&1 || true; sd_tick; done
echo "after running=$(running) state=$(unit_state)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT))).splitlines()
    assert out == ["before running=1", "after running=0 state=inactive"], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_an_unraid_stop_holds_when_the_config_cannot_be_read():
    # The config is missing when `stop` runs (Unraid's flash dropped out).
    # The stop is recorded before the config is read, so once the config is
    # back the guard stops the guest and starts nothing.
    body = (
        _LIFE
        + _UNRAID
        + r"""
echo down >"$T/tap"
"$BIN" start >/dev/null 2>&1 || true
echo "before running=$(running)"
touch "$T/no-conf"; rc=0; "$BIN" stop >/dev/null 2>&1 || rc=$?
echo "stop rc=$rc desired=$(cat "$RUN_DIR/desired")"
rm -f "$T/no-conf"
for _ in 1 2; do "$BIN" guard >/dev/null 2>&1 || true; done
echo "after running=$(running) desired=$(cat "$RUN_DIR/desired")"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT))).splitlines()
    assert out == ["before running=1", "stop rc=0 desired=down", "after running=0 desired=down"], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_a_guest_whose_net_unit_failed_at_boot_starts_once_the_network_is_repaired():
    # At boot the net unit fails (the namespace cannot be set up yet). The
    # guest's unit must still try: its gate fails while the namespace is
    # missing, systemd tries again, and once the network is repaired the
    # guest starts by itself, with no start from anyone.
    body = (
        _LIFE
        + _SYSTEMD
        + r"""
touch "$T/net-broken"
sd_boot
echo "boot running=$(running) state=$(unit_state)"
for _ in 1 2 3 4 5 6 7; do sd_tick; done
echo "broken running=$(running)"
rm -f "$T/net-broken"; "$BIN" guard >/dev/null 2>&1 || true
sd_tick
echo "repaired running=$(running) state=$(unit_state)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT))).splitlines()
    assert out == [
        "boot running=0 state=auto-restart",
        "broken running=0",
        "repaired running=1 state=active",
    ], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_the_units_gate_kills_a_stray_qemu_and_never_its_own_unit():
    # A QEMU of the guest runs outside the unit and outside the fence's
    # namespace, over an up tap whose fence does not match. The unit's gate
    # (`run --check`) cuts the link and halts the guest: the stray goes. A
    # kill of the unit from the gate would end the gate before that, and a
    # second QEMU would start beside the stray. The gate fails instead, and
    # systemd's next try starts the one guest.
    body = (
        _LIFE
        + _SYSTEMD
        + r"""
echo up >"$T/tap"; echo other >"$STATE/fence.golden"; touch "$T/outside-ns"
stray_qemu; S=$(tail -1 "$T/qemus")
systemctl start cashpilot-vm.service; sd_tick
echo "first-try stray=$(is_qemu "$S" && echo 1 || echo 0) state=$(unit_state)"
rm -f "$T/outside-ns"; sd_tick
echo "next-try running=$(running) stray=$(is_qemu "$S" && echo 1 || echo 0) state=$(unit_state)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT))).splitlines()
    assert out == ["first-try stray=0 state=auto-restart", "next-try running=1 stray=0 state=active"], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize("marker", ["halted", "none"])
def test_a_systemd_guest_an_older_scripts_guard_halted_starts_again_once(marker):
    # The script was copied over an older one whose guard had halted the
    # guest: its marker, and an inactive unit. Only a halt wrote that marker,
    # so the guard starts the unit once and drops the marker. With no marker
    # the inactive unit is a stop, and nothing starts it.
    body = (
        _LIFE
        + _SYSTEMD
        + r"""
echo down >"$T/tap"; [ "$2" = none ] || touch "$RUN_DIR/halted"
for _ in 1 2 3; do "$BIN" guard >/dev/null 2>&1 || true; sd_tick; done
echo "running=$(running) marker=$([ -e "$RUN_DIR/halted" ] && echo yes || echo no) starts=$(grep -cx start "$T/calls" || true)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT), marker)).splitlines()
    want = "running=1 marker=no starts=1" if marker == "halted" else "running=0 marker=no starts=0"
    assert out == [want], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_an_unraid_start_refused_by_failed_tap_reads_comes_back_on_the_next_guard_pass():
    # Unraid has no Restart=. At boot the start records up, then every read of
    # the tap fails and the start is refused before QEMU. The record still
    # says up, so the next guard pass (cron, every minute) starts the guest.
    body = (
        _LIFE
        + _UNRAID
        + r"""
echo 'eval "life_nsx() $(declare -f nsx | tail -n +2)"; nsx() { if [ "$*" = "ip -o link show cpvm-tap" ] && [ -e "$T/tap-read-fails" ]; then return 1; fi; life_nsx "$@"; }' >>"$T/stubs.sh"
echo down >"$T/tap"; touch "$T/tap-read-fails"
"$BIN" start >/dev/null 2>&1 || true
echo "boot running=$(running) desired=$(cat "$RUN_DIR/desired" 2>/dev/null || echo none)"; rm "$T/tap-read-fails"
"$BIN" guard >/dev/null 2>&1 || true
echo "next-pass running=$(running) desired=$(cat "$RUN_DIR/desired")"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT))).splitlines()
    assert out == ["boot running=0 desired=up", "next-pass running=1 desired=up"], out


@needs_flock
def test_an_older_scripts_halt_marker_starts_no_guest_that_desktops_stop_holds():
    body = r"""
DESKTOP=1; is_unraid() { return 1; }; log() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
touch "$RUN_DIR/halted" "$STATE/stopped"
guard_desired; echo "marker=$([ -e "$RUN_DIR/halted" ] && echo yes || echo no)"; cat "$T/calls" 2>/dev/null || true
"""
    assert _ok(_desktop(body)).splitlines() == ["marker=no"]


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize("case", ["running-no-record", "halted-marker", "stopped"])
def test_an_unraid_guest_an_older_script_left_counts_as_wanted_once(case):
    # The script was copied over an older one, which kept no record: its
    # guest runs (or its guard's halt marker is there), and the record reads
    # none. The guard takes that guest as wanted, once: after a halt it
    # comes back. A stop's down is never overwritten.
    body = (
        _LIFE
        + _UNRAID
        + r"""
echo down >"$T/tap"
case "$2" in
  running-no-record) stray_qemu; tail -1 "$T/qemus" >"$RUN_DIR/qemu.pid" ;;
  halted-marker) touch "$RUN_DIR/halted" ;;
  stopped) echo down >"$RUN_DIR/desired"; touch "$RUN_DIR/halted" ;;
esac
"$BIN" guard >/dev/null 2>&1 || true
touch "$T/outside-ns"; "$BIN" guard >/dev/null 2>&1 || true; rm -f "$T/outside-ns"
for _ in 1 2; do "$BIN" guard >/dev/null 2>&1 || true; done
echo "running=$(running) desired=$(cat "$RUN_DIR/desired" 2>/dev/null || echo none) marker=$([ -e "$RUN_DIR/halted" ] && echo yes || echo no)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"""
    )
    out = _ok(_desktop(body, str(SCRIPT), case)).splitlines()
    want = "running=0 desired=down marker=no" if case == "stopped" else "running=1 desired=up marker=no"
    assert out == [want], out


@needs_flock
def test_the_guard_writes_an_older_scripts_units_as_this_one_writes_them():
    # A script copied over an older one leaves the older one's units: here
    # its guest unit, with Requires= and no gate. The guard's pass writes it
    # as svc_install would, reloads systemd once, and adds no unit.
    body = r"""
DESKTOP=0; is_unraid() { return 1; }; log() { :; }; load_conf() { :; }; guard_check() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
mkdir -p "$UNIT_DIR" "$(dirname "$CONF")"; : >"$CONF"
printf '[Unit]\nRequires=cashpilot-vm-net.service\n[Service]\nExecStart=%s run\nRestart=on-failure\nRestartSec=10\n' "$BIN" >"$UNIT_DIR/cashpilot-vm.service"
guard_pass; guard_pass
grep -c '^ExecStartPre=' "$UNIT_DIR/cashpilot-vm.service" || true
mkdir "$T/fresh"; UNIT_DIR=$T/fresh units_write; cmp -s "$T/fresh/cashpilot-vm.service" "$UNIT_DIR/cashpilot-vm.service" && echo same
ls "$UNIT_DIR"; grep -v '^systemctl show -p NeedDaemonReload' "$T/calls"
"""
    assert _ok(_desktop(body)).splitlines() == ["1", "same", "cashpilot-vm.service", "systemctl daemon-reload"]


def test_the_guard_checks_the_units_before_the_run_dir_exists():
    # At boot the guard's first pass can come before anything made $RUN_DIR
    # (the net unit has not run, or failed first). The unit check must not
    # fail for that and wait a whole pass.
    body = r"""
DESKTOP=0; is_unraid() { return 1; }; log() { :; }; systemctl() { :; }
mkdir -p "$UNIT_DIR"; rm -rf "$RUN_DIR"
if units_refresh; then echo ok; else echo failed; fi
"""
    assert _ok(_desktop(body)).splitlines() == ["ok"]


def test_a_stop_drops_an_older_scripts_halt_marker():
    # The script was copied over an older one whose guard had halted the
    # guest, and the owner stops it before the next guard pass. The stop
    # holds: the marker goes, so no pass starts the guest again.
    body = r"""
DESKTOP=0; is_unraid() { return 1; }; need_root() { :; }; load_conf() { :; }
nsx() { :; }; link_cut() { :; }; link_unlock() { :; }; guest_stop() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
touch "$RUN_DIR/halted"
main stop
echo "marker=$([ -e "$RUN_DIR/halted" ] && echo yes || echo no)"; cat "$T/calls"
"""
    assert _ok(_desktop(body)).splitlines() == ["marker=no", "systemctl stop cashpilot-vm.service"]


@needs_flock
@pytest.mark.parametrize(
    ("cut", "want"),
    [
        ("ok", "rc=0 marker=no locked-at-rm=1 logged=yes promised=no"),
        ("fails", "rc=1 marker=yes locked-at-rm= logged=no promised=no"),
    ],
)
def test_net_down_drops_an_older_scripts_halt_marker_after_its_cut(cut, want):
    # The script was copied over an older one whose guard had halted the
    # guest, and the net unit stops. The next guard pass would start the
    # guest's unit, which brings the net unit back up. A cut that worked
    # drops the marker under its lock; a failed cut leaves it.
    body = r"""
CUT=$1; DESKTOP=0; is_unraid() { return 1; }; need_root() { :; }; load_conf() { :; }; log() { echo "$*" >>"$T/log"; }
link_cut() { [ "$CUT" = ok ] || return 1; LINK_LOCKED=1; }
rm() { [ "$*" != "-f $RUN_DIR/halted" ] || echo "$LINK_LOCKED" >"$T/locked"; command rm "$@"; }
touch "$RUN_DIR/halted"
rc=0; (main net-down) || rc=$?
echo "rc=$rc marker=$([ -e "$RUN_DIR/halted" ] && echo yes || echo no) locked-at-rm=$(cat "$T/locked" 2>/dev/null) logged=$(grep -q "its marker is gone and the guest's link is cut, so no guard pass starts the guest's unit; to keep a guest that still runs down, run: cashpilot-vm stop" "$T/log" 2>/dev/null && echo yes || echo no) promised=$(grep -qi "stays down" "$T/log" 2>/dev/null && echo yes || echo no)"
"""
    assert _ok(_desktop(body, cut)).splitlines() == [want]


def test_a_server_start_goes_on_when_the_net_unit_fails():
    # The guest's unit sets the namespace up itself and retries, so a net
    # unit that fails must not keep the guard's timer and the guest's unit
    # from starting.
    body = r"""
DESKTOP=0; is_unraid() { return 1; }; warn() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; [ "$*" != "start cashpilot-vm-net.service" ]; }
set +e; (set -e; svc_start); echo "rc=$?"; set -e; cat "$T/calls"
"""
    assert _ok(_desktop(body)).splitlines() == [
        "rc=0",
        "systemctl start cashpilot-vm-net.service",
        "systemctl start cashpilot-vm-guard.timer",
        "systemctl start cashpilot-vm.service",
    ]


@needs_flock
def test_an_unraid_start_that_cannot_record_up_fails():
    body = r"""
is_unraid() { :; }; warn() { :; }; desired_set() { return 1; }; guard_pass() { echo guard_pass >>"$T/calls"; }
set +e; (set -e; svc_start) 2>/dev/null; echo "rc=$?"; set -e; cat "$T/calls" 2>/dev/null || true
"""
    assert _ok(_desktop(body)).splitlines() == ["rc=1"]


def test_the_guest_unit_retries_its_gated_start_for_good_and_needs_no_net_unit():
    # The unit systemd gets: no hard dependency on the net unit (a failed net
    # unit would stop the guest's start for good), a gate before every start,
    # every failure tried again after 15 to 30 s, and no start limit, so a gate
    # that keeps failing never leaves the unit failed for good.
    text = SCRIPT.read_text()
    unit = re.search(
        r'cat >"\$UNIT_DIR/cashpilot-vm\.service" <<EOF(?: \|\| return 1)?\n(.*?)\nEOF\n', text, re.S
    ).group(1)
    head, service = unit.split("[Service]")
    lines = unit.splitlines()
    assert "Wants=cashpilot-vm-net.service" in lines and "After=cashpilot-vm-net.service" in lines
    assert not [ln for ln in lines if ln.startswith(("Requires=", "BindsTo=", "Requisite=", "PartOf="))], lines
    assert "StartLimitIntervalSec=0" in head.splitlines(), head
    assert "ExecStartPre=$BIN run --check" in service.splitlines()
    assert "Restart=on-failure" in service.splitlines()
    (restart_sec,) = [int(ln.split("=")[1]) for ln in service.splitlines() if ln.startswith("RestartSec=")]
    assert 15 <= restart_sec <= 30, restart_sec


@pytest.mark.parametrize("state", ["active", "deactivating"])
def test_the_guards_halt_kills_the_guest_and_leaves_a_stopping_one_to_its_stop(state):
    # The halt is a kill, which systemd restarts after RestartSec: it never
    # stops the unit, which would cancel that restart for good. A unit that
    # is stopping is powering the guest off already: no SIGKILL on top.
    out = _run(
        """
STATE_=$1; CALLS=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }; is_unraid() { return 1; }; pgrep() { return 1; }
systemctl() {
  echo "systemctl $*" >>"$CALLS"
  case "$*" in
    "show -p ActiveState --value cashpilot-vm.service") echo "$STATE_" ;;
    show*) echo 0 ;;
  esac
  return 0
}
guest_halt; cat "$CALLS"
""",
        state,
    )
    if state == "active":
        assert out.splitlines() == [
            "systemctl show -p ActiveState --value cashpilot-vm.service",
            "systemctl kill -s KILL cashpilot-vm.service",
            "systemctl show -p MainPID --value cashpilot-vm.service",
        ]
    else:
        assert out.splitlines() == ["systemctl show -p ActiveState --value cashpilot-vm.service"]


@pytest.mark.parametrize(
    ("tap", "golden", "cut", "want"),
    [
        ("down", "g", "ok", "launch"),
        ("up", "g", "ok", "launch"),
        ("up", "other", "ok", "launch"),  # cut first, then started down
        ("up", "other", "fails", "refused"),
        ("unreadable", "g", "ok", "refused"),
        ("", "g", "ok", "refused"),
        ("dormant", "g", "ok", "refused"),
    ],
)
def test_guest_run_starts_only_over_a_tap_that_reads_down_or_up_and_fenced(tap, golden, cut, want):
    # An explicit allowlist: down, or up with the golden match. Any other
    # reading of the tap (a failed read, a value tap_state never meant to
    # give) is no proof the link is closed.
    body = (
        _GUEST_RUN
        + r"""
TAPV=$1; echo "$2" >"$STATE/fence.golden"; CUT=$3; ns_ready() { :; }; ns_exists() { :; }
echo down >"$T/tap"
link_cut() { [ "$CUT" = ok ] || return 1; echo down >"$T/tap"; }
case "$TAPV" in down|up) echo "$TAPV" >"$T/tap" ;; *) tap_state() { echo "$TAPV"; } ;; esac
rc=0; (guest_run --daemonize) 2>/dev/null || rc=$?
grep -q launch "$CALLS" && echo launch || echo refused
desired_read
"""
    )
    out = _ok(_desktop(body, tap, golden, cut)).splitlines()
    assert out[0] == want, out
    # guest_run never writes the desired state, a refused start included:
    # only `cashpilot-vm start` and `stop` do (Unraid).
    assert out[1] == "none", out
    if tap == "up" and golden == "other" and cut == "ok":
        assert "launch tap=down" in _ok(_desktop(body + 'cat "$CALLS"\n', tap, golden, cut))


def test_guest_run_finishes_a_namespace_that_net_up_left_without_its_tap():
    # A net_up that stopped after the namespace and before the tap leaves a
    # namespace that exists but is not set up. guest_run must run net_up
    # again, or every start reads no tap and is refused for good.
    body = (
        _GUEST_RUN
        + r"""
ns_exists() { :; }; net_up() { echo net_up >>"$CALLS"; echo down >"$T/tap"; }
rc=0; (guest_run --daemonize) 2>/dev/null || rc=$?; echo "rc=$rc"; cat "$CALLS"
"""
    )
    assert _ok(_desktop(body)).splitlines() == ["rc=0", "net_up", "launch tap=down guard-lock-fd=closed"]


def _path_matches(p: dict, h: dict) -> bool:
    """CashPilot-Desktop's PathMatches (internal/linuxvm/host.go): the same
    main default route, or none on both, and the same address set."""
    if (p["main_default"] is None) != (h["main_default"] is None):
        return False
    if p["main_default"] is not None and p["main_default"] != h["main_default"]:
        return False
    return sorted(set(p["addrs"])) == sorted(set(h["addrs"]))


def _host_view_addrs_only(addrs: list[str]) -> bool:
    """Whether a list could be Desktop's HostAddrs: IPv4 addresses only."""
    try:
        return all(isinstance(ipaddress.ip_address(a), ipaddress.IPv4Address) for a in addrs)
    except ValueError:
        return False


@needs_flock
@pytest.mark.parametrize(
    "guard_state",
    [
        "ok\nmatch\n100\n",
        "ok\nmatch\n",
        "ok\n",
        "ok\nmatch\n100\nnot json\n",
        "ok\nmatch\n100\n{\n",
        'ok\nmatch\n100\n{"uplink": "eth0", "gateway": "192.168.1.1", "main_default": null, "addrs": ["192.168.1.10"\n',
    ],
)
def test_a_guard_result_without_its_network_is_never_an_ok_for_any_host(guard_state):
    # A guard.state an older script wrote (three lines) or one cut short has
    # no path. Its result must not read ok, and its path must equal no view
    # Desktop can take of any host: not even an offline one, which reads
    # no default route and no address.
    body = r"""
mkdir -p "$DESKTOP_DIR"; tap_state() { echo up; }; guest_pid() { return 1; }
printf '%s' "$1" >"$RUN_DIR/guard.state"; write_status; cat "$STATUS_DIR/status.json"
"""
    status = json.loads(_ok(_desktop(body, guard_state)))
    assert status["guard"]["state"] != "ok", status["guard"]
    path = status["path"]
    assert isinstance(path["addrs"], list)  # Desktop's ParseStatus needs the list
    assert not _path_matches(path, {"main_default": None, "addrs": []})
    assert not _host_view_addrs_only(path["addrs"]), path


@pytest.mark.parametrize("routes", ["", "default via 192.168.1.1 dev eth0"])
def test_a_host_with_no_default_route_has_the_path_desktop_reads_for_it(routes):
    # An empty main table is no default route: Desktop's MainDefault reads
    # null for it, so the path must say null, or no ok ever matches a host
    # without a default route.
    body = r"""
R=$1; host_addrs() { echo 192.168.1.10; }; guest_path() { return 1; }
ip() { [ "$*" != "-4 route show default table main" ] || printf '%s' "$R"; }
status_path_json
"""
    path = json.loads(_ok(_desktop(body, routes)))
    host = {
        "main_default": None if not routes else {"dev": "eth0", "gateway": "192.168.1.1"},
        "addrs": ["192.168.1.10"],
    }
    assert _path_matches(path, host), path


@needs_flock
@pytest.mark.parametrize("state", ["ok", "failed"])
def test_a_guard_result_written_without_its_network_never_takes_a_later_one(state):
    # The pass read the network with 192.168.1.10; the host then moved to
    # 192.168.1.77. A result written with no path of its own must not carry
    # that later address to Desktop (an ok next to it would be trusted for
    # the new network), and an ok without its network is no ok.
    body = r"""
mkdir -p "$DESKTOP_DIR"; tap_state() { echo up; }; guest_pid() { return 1; }
echo 192.168.1.10 >"$T/addrs"; host_addrs() { cat "$T/addrs"; }
guest_path() { echo "eth0 192.168.1.1"; }; ip() { echo "default via 192.168.1.1 dev eth0"; }
echo 192.168.1.77 >"$T/addrs"
write_guard_state "$1" "the pass"; write_status; cat "$STATUS_DIR/status.json"
"""
    status = json.loads(_ok(_desktop(body, state)))
    assert "192.168.1.77" not in status["path"]["addrs"], status
    assert status["guard"]["state"] == "failed", status["guard"]


@needs_flock
def test_a_status_write_after_an_address_change_keeps_the_passs_own_network():
    # The pass checked 192.168.1.10 and wrote its ok; the address changes
    # before the next status write, and a cut publishes a failed. Neither
    # write may show the new address: Desktop must not see a fresh path
    # beside a verdict about the old network.
    body = r"""
mkdir -p "$DESKTOP_DIR"; tap_state() { echo up; }; guest_pid() { return 1; }
echo 192.168.1.10 >"$T/addrs"; host_addrs() { cat "$T/addrs"; }
guest_path() { echo "eth0 192.168.1.1"; }; ip() { echo "default via 192.168.1.1 dev eth0"; }
p=$(status_path_json); write_guard_state ok match "$p"
echo 192.168.1.77 >"$T/addrs"
show() { python3 -c 'import json,sys; s=json.load(open(sys.argv[1])); print(s["guard"]["state"], *s["path"]["addrs"])' "$STATUS_DIR/status.json"; }
write_status; show
guard_cut_published "the network changed"; show
"""
    out = _ok(_desktop(body)).splitlines()
    assert out[0] == "ok 192.168.1.10", out
    assert out[1].split()[0] == "failed" and "192.168.1.77" not in out[1], out


@needs_flock
@pytest.mark.parametrize("fails", ["route", "addr", "none"])
def test_a_pass_that_cannot_read_the_hosts_network_writes_no_ok(fails):
    # A failed `ip` read is not a host without a default route or without
    # addresses: the pass must not publish that as the network beside an ok.
    body = (
        _GUARD_DESKTOP
        + r"""
FAILS=$1; touch "$T/up"; path_inputs() { echo same; }; guest_path() { echo "eth0 192.168.1.1"; }
host_addrs() { [ "$FAILS" != addr ] || return 1; echo 192.168.1.10; }
ip() {
  if [ "$*" = "-4 route show default table main" ]; then
    [ "$FAILS" != route ] || return 1
    echo "default via 192.168.1.1 dev eth0"
  fi
  return 0
}
rc=0; guard_pass || rc=$?
echo "rc=$rc $(head -1 "$RUN_DIR/guard.state") tap=$(tap_state)"
"""
    )
    out = _ok(_desktop(body, fails)).strip()
    if fails == "none":
        assert out == "rc=0 ok tap=up", out
    else:
        assert out == "rc=1 failed tap=down", out


# A host's links as files: $T/host/<name> and $T/ns/<name> hold
# "<kind> <peer> <alias>", "-" for none, and `ip -o -d link show` prints
# them as iproute2 does (the peer after @, the alias last).
_LINKS = r"""
mkdir -p "$T/host" "$T/ns"; CALLS=$T/calls; : >"$CALLS"
ns_exists() { :; }; sysctl() { :; }; warn() { :; }; host_rules_ensure() { :; }; ns_inode() { echo 4026532001; }
link() { printf '%s %s %s\n' "$2" "${3:--}" "${4:--}" >"$T/host/$1"; }
ip() {
  local kind peer alias at=""
  case "$1 $2" in
    "link show") [ -e "$T/host/$3" ] ;;
    "-o -d")
      [ -e "$T/host/$6" ] || return 1; read -r kind peer alias <"$T/host/$6"
      [ "$peer" = - ] || at="@$peer"
      printf '9: %s%s: <BROADCAST,MULTICAST> mtu 1500\\    link/ether aa:bb:cc:dd:ee:ff \\    %s addrgenmode eui64 ' "$6" "$at" "$kind"
      [ "$alias" = - ] || printf '\\    alias %s' "$alias"
      echo ;;
    "link del")
      [ -e "$T/host/$3" ] || return 1; read -r kind peer alias <"$T/host/$3"; rm -f "$T/host/$3"; echo "del $3" >>"$CALLS"
      if [ "$kind" = veth ]; then rm -f "$T/host/$peer"; [ "${peer#if}" = "$peer" ] || rm -f "$T/ns/cpvm-ns"; fi ;;
    "link add")
      # The namespace's end is made in the namespace: `... peer name cpvm-ns netns <ns>`.
      [ "${9:-} ${10:-}" = "netns cashpilot-vm" ] || return 1
      [ ! -e "$T/host/$3" ] && [ ! -e "$T/ns/$8" ] || return 1
      link "$3" veth if9; echo "veth $3 -" >"$T/ns/$8"; echo "add $3" >>"$CALLS" ;;
    "link set")
      if [ "$3 ${5:-}" = "dev alias" ]; then
        [ -e "$T/host/$4" ] || return 1; read -r kind peer alias <"$T/host/$4"; link "$4" "$kind" "$peer" "$6"
      elif [ "${4:-}" = netns ]; then
        [ -e "$T/host/$3" ] || return 1; mv "$T/host/$3" "$T/ns/$3"
        read -r kind peer alias <"$T/host/cpvm-host"; link cpvm-host "$kind" if9 "$alias"
      fi ;;
  esac
}
nsx() {
  case "$*" in
    *" cpvm-ns"|*" cpvm-ns up"|*" cpvm-ns "*|"ip route replace default via"*) [ -e "$T/ns/cpvm-ns" ] ;;
    *) return 0 ;;
  esac
}
"""

_OURS = ["clean", "half-moved", "orphaned-host-end"]


@pytest.mark.parametrize(
    "case",
    _OURS
    + [
        "another-veth-pair",
        "unmarked-orphan",
        "unmarked-half-moved",
        "lookalike-alias",
        "foreign-ns-name",
        "foreign-host-name",
        "foreign-host-name-with-alias",
    ],
)
def test_net_up_heals_only_the_guests_own_veth(case):
    # half-moved: the pair is whole in the host's namespace. orphaned: the
    # host's end is left, its peer went with a stale namespace a QEMU held.
    # A pair net_up made is made again. Any other link by the guest's names
    # (another program's veth pair, a pair no mark proves the guest's, a
    # link of another kind) is left as it is, and net_up fails.
    body = (
        _LINKS
        + r"""
case "$1" in
  half-moved) link cpvm-host veth cpvm-ns cashpilot-vm; link cpvm-ns veth cpvm-host cashpilot-vm ;;
  orphaned-host-end) link cpvm-host veth if42 cashpilot-vm ;;
  another-veth-pair) link cpvm-host veth other-veth; link other-veth veth cpvm-host ;;
  unmarked-orphan) link cpvm-host veth if42 ;;
  unmarked-half-moved) link cpvm-host veth cpvm-ns; link cpvm-ns veth cpvm-host ;;
  lookalike-alias) link cpvm-host veth if42 cashpilot-vm-other ;;
  foreign-ns-name) link cpvm-ns dummy ;;
  foreign-host-name) link cpvm-host dummy ;;
  foreign-host-name-with-alias) link cpvm-host dummy - cashpilot-vm ;;
esac
before=$(cd "$T/host" && { grep -r . || true; } | sort)
rc=0; net_up_steps 2>/dev/null || rc=$?
echo "rc=$rc host=$(ls "$T/host" | tr '\n' ' ')ns=$(ls "$T/ns" | tr '\n' ' ')"
[ "$(cd "$T/host" && { grep -r . || true; } | sort)" = "$before" ] && echo host-untouched || echo host-changed
if [ "$rc" = 0 ]; then
  # The pair net_up made is one it makes again when its peer is lost.
  rm -f "$T/ns/cpvm-ns"; read -r k p a <"$T/host/cpvm-host"; link cpvm-host "$k" if42 "$a"
  rc=0; net_up_steps 2>/dev/null || rc=$?
  echo "again rc=$rc host=$(ls "$T/host" | tr '\n' ' ')ns=$(ls "$T/ns" | tr '\n' ' ')"
fi
cat "$CALLS"
"""
    )
    out = _ok(_desktop(body, case)).splitlines()
    if case in _OURS:
        assert out[0] == "rc=0 host=cpvm-host ns=cpvm-ns ", out
        assert out[2] == "again rc=0 host=cpvm-host ns=cpvm-ns ", out
        assert out.count("add cpvm-host") == 2, out
    else:
        assert out[0].startswith("rc=1"), out
        assert out[1] == "host-untouched", out
        assert not any(ln.startswith(("del", "add")) for ln in out), out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_a_pid_that_is_not_a_number_has_no_process_id():
    out = _run(
        """
for p in "" self "1 2" "../1" 1x; do proc_id "$p" >/dev/null && echo "yes [$p]" || echo "no [$p]"; done
proc_id "$$" >/dev/null && echo "yes self" || echo "no self"
"""
    )
    assert out.splitlines() == ["no []", "no [self]", "no [1 2]", "no [../1]", "no [1x]", "yes self"]


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_a_proof_killed_past_its_trap_never_reads_as_running():
    # The marker names the process that runs the proof, also when that is a
    # subshell: once it is killed with -9 (no EXIT trap), the proof is over.
    body = r"""
fence_snapshot() { echo "1 1 up"; }; write_status() { :; }; canary_stop() { :; }; selftest_once() { sleep 5; }
( proof_desktop ) >/dev/null 2>&1 &
P=$!
for _ in $(seq 100); do [ -s "$RUN_DIR/proof.running" ] && break; sleep 0.1; done
proof_running && echo RUNNING || echo NOT-RUNNING
kill -9 "$P"; wait "$P" 2>/dev/null || true
proof_running && echo RUNNING || echo NOT-RUNNING
"""
    assert _ok(_desktop(body)).split() == ["RUNNING", "NOT-RUNNING"]


def _documented_veth_recovery() -> tuple[list[str], list[str]]:
    """The check and the delete docs/secure-vm.md gives for an older script's pair."""
    text = (ROOT / "docs" / "secure-vm.md").read_text()
    section = text.split("### A veth pair an older script left", 1)[1].split("\n## ", 1)[0]
    lines = [ln.strip() for block in re.findall(r"```bash\n(.*?)```", section, re.S) for ln in block.splitlines()]
    checks = [ln for ln in lines if ln.startswith("ip -o -d link show dev ")]
    deletes = [ln.removeprefix("sudo ") for ln in lines if ln.startswith("sudo ip link del ")]
    return checks, deletes


@pytest.mark.parametrize("case", ["unmarked-half-moved", "unmarked-orphan"])
def test_an_older_scripts_unmarked_pair_goes_by_the_documented_step(case):
    # An older script made the pair without the alias, then its move of the
    # namespace end failed. net_up never deletes a pair no mark proves the
    # guest's, so it fails on it for good; the documented check shows a veth
    # pair with no alias, and the documented delete clears the way.
    checks, deletes = _documented_veth_recovery()
    assert checks and deletes == ["ip link del cpvm-host"], (checks, deletes)
    body = (
        _LINKS
        + r"""
case "$1" in
  unmarked-half-moved) link cpvm-host veth cpvm-ns; link cpvm-ns veth cpvm-host ;;
  unmarked-orphan) link cpvm-host veth if42 ;;
esac
rc=0; net_up_steps 2>/dev/null || rc=$?; echo "before rc=$rc"
while IFS= read -r c; do [ -z "$c" ] || eval "$c" || true; done <<<"$2" >"$T/check"
grep -q ' veth ' "$T/check" && echo veth || echo no-veth
grep -q 'alias' "$T/check" && echo alias || echo no-alias
while IFS= read -r c; do eval "$c"; done <<<"$3"
rc=0; net_up_steps 2>/dev/null || rc=$?
echo "after rc=$rc host=$(ls "$T/host" | tr '\n' ' ')ns=$(ls "$T/ns" | tr '\n' ' ')"
"""
    )
    out = _ok(_desktop(body, case, "\n".join(checks), "\n".join(deletes))).splitlines()
    assert out == ["before rc=1", "veth", "no-alias", "after rc=0 host=cpvm-host ns=cpvm-ns "], out


@pytest.mark.parametrize("case", ["second-mark", "mark-after-failed-delete"])
def test_a_new_pair_whose_mark_fails_is_marked_on_a_retry_not_left_unmarked(case):
    # The alias write fails, and the delete of the pair this call made fails
    # too. Before, the pair stayed with no mark: the next pass found both
    # names, skipped the mark, and later refused to make the pair again.
    body = (
        _LINKS
        + r"""
CASE=$1; echo 0 >"$T/marks"
eval "links_ip() $(declare -f ip | tail -n +2)"
ip() {
  if [ "$*" = "link set dev cpvm-host alias cashpilot-vm" ]; then
    local n; read -r n <"$T/marks"; echo $((n + 1)) >"$T/marks"
    case "$CASE" in second-mark) [ "$n" -ge 1 ] || return 1 ;; *) [ "$n" -ge 2 ] || return 1 ;; esac
  fi
  if [ "$CASE" = mark-after-failed-delete ] && [ "$1 $2" = "link del" ]; then return 1; fi
  links_ip "$@"
}
rc=0; net_up_steps 2>/dev/null || rc=$?
echo "rc=$rc marked=$(veth_ours cpvm-host && echo yes || echo no)"
"""
    )
    out = _ok(_desktop(body, case)).splitlines()
    assert out == ["rc=0 marked=yes" if case == "second-mark" else "rc=1 marked=yes"], out


@pytest.mark.parametrize("unit", ["cashpilot-vm-net.service", "cashpilot-vm.service", "cashpilot-vm-guard.timer"])
def test_units_write_fails_when_any_unit_cannot_be_written(unit):
    # Only the named unit cannot be written: a folder stands in its place.
    # The refresh calls units_write under `if !`, where errexit is off, so a
    # later write that works must not hide the failed one.
    body = r"""
U=$1; mkdir -p "$T/units/$U"
if UNIT_DIR=$T/units units_write 2>/dev/null; then echo ok; else echo failed; fi
"""
    assert _ok(_desktop(body, unit)).splitlines() == ["failed"]


@pytest.mark.parametrize(("need", "reloads"), [("yes", "1"), ("no", "0")])
def test_the_guard_reloads_systemd_when_a_failed_reload_left_the_units_old(need, reloads):
    # A pass wrote the units and its daemon-reload failed. The next pass finds
    # the files as this script writes them; systemd still runs the old ones
    # (NeedDaemonReload=yes), so the pass reloads.
    body = r"""
NEED=$1; DESKTOP=0; is_unraid() { return 1; }; log() { :; }; : >"$T/calls"
mkdir -p "$UNIT_DIR"; units_write
systemctl() {
  echo "systemctl $*" >>"$T/calls"
  case "$*" in "show -p NeedDaemonReload --value "*) shift 4; for _ in "$@"; do echo "$NEED"; done ;; esac
  return 0
}
units_refresh; grep -c daemon-reload "$T/calls" || true
"""
    assert _ok(_desktop(body, need)).splitlines() == [reloads]


@pytest.mark.parametrize(("show", "want"), [("no", "ok reloads=0"), ("fails", "failed reloads=0")])
def test_a_unit_check_systemd_did_not_answer_is_no_clean_check(show, want):
    # The files on disk are this script's. A daemon-reload failed earlier,
    # and now systemd does not answer the NeedDaemonReload query either. That
    # is no proof the units it runs are the ones on disk: the refresh fails,
    # so the guard logs it and the next pass asks again. A confirmed "no"
    # stays the quiet fast path.
    body = r"""
SHOW=$1; DESKTOP=0; is_unraid() { return 1; }; log() { :; }; : >"$T/calls"
mkdir -p "$UNIT_DIR"; units_write
systemctl() {
  echo "systemctl $*" >>"$T/calls"
  case "$*" in "show -p NeedDaemonReload --value "*) [ "$SHOW" = no ] || return 1; shift 4; for _ in "$@"; do echo no; done ;; esac
  return 0
}
if units_refresh; then r=ok; else r=failed; fi
echo "$r reloads=$(grep -c daemon-reload "$T/calls" || true)"
"""
    assert _ok(_desktop(body, show)).splitlines() == [want]


@needs_flock
@pytest.mark.parametrize("caller", ["installer", "holds-lock"])
def test_an_unraid_start_lets_go_of_the_guard_lock_it_took(caller):
    # The installer starts the guest, then waits for the first boot. The
    # guard lock that start's pass took must not stay with the installer, or
    # the cron line's passes cannot retry the start meanwhile. A lock the
    # caller holds (a red test) stays held.
    body = r"""
is_unraid() { :; }; warn() { :; }; log() { :; }; load_conf() { :; }; ns_exists() { return 1; }
if [ "$1" = holds-lock ]; then exec 9>"$RUN_DIR.lock"; flock 9; GUARD_LOCKED=1; fi
svc_start
( exec 3>"$RUN_DIR.lock"; command flock -n 3 ) && echo free || echo held
cat "$RUN_DIR/desired"
"""
    assert _ok(_desktop(body, caller)).splitlines() == ["free" if caller == "installer" else "held", "up"]


@needs_flock
@pytest.mark.parametrize("qemu", ["starting", "none", "unreadable"])
def test_the_guard_starts_no_second_qemu_beside_one_with_no_pid_file(qemu):
    # A QEMU an older script is starting has no PID file yet. The guard's
    # start must count it as running.
    body = r"""
Q=$1; is_unraid() { :; }; log() { :; }; echo up >"$RUN_DIR/desired"; guest_pid() { return 1; }
guest_qemu_pids() { case "$Q" in starting) echo 4242 ;; unreadable) return 1 ;; esac; }
guest_run() { echo guest_run >>"$T/calls"; }
rc=0; guest_restart_if_wanted || rc=$?; cat "$T/calls" 2>/dev/null || true; echo "rc=$rc"
guest_restart_if_wanted; [ "$(grep -c . "$T/calls" 2>/dev/null || true)" != 2 ] || echo "a second start in one pass"
"""
    # A start lowered the link, so the pass checks once more (2) to raise it.
    assert _ok(_desktop(body, qemu)).splitlines() == (["guest_run", "rc=2"] if qemu == "none" else ["rc=0"])


@needs_flock
def test_guest_run_keeps_the_pid_file_and_log_of_a_qemu_that_runs():
    body = (
        _GUEST_RUN
        + r"""
ns_ready() { :; }; echo down >"$T/tap"; guest_pid() { return 1; }; guest_qemu_pids() { echo 4242; }
echo 4242 >"$RUN_DIR/qemu.pid"; echo booting >"$STATE/qemu.log"
rc=0; (guest_run --daemonize) 2>/dev/null || rc=$?; echo "rc=$rc"
cat "$CALLS" "$RUN_DIR/qemu.pid" "$STATE/qemu.log"
"""
    )
    assert _ok(_desktop(body)).splitlines() == ["rc=0", "4242", "booting"]


def test_a_saved_path_with_an_escape_json_str_never_writes_is_no_path():
    good = {"uplink": 'e"t\\h\n', "gateway": "192.168.1.1", "main_default": None, "addrs": ["192.168.1.10"]}
    lines = [
        json.dumps(good),
        '{"uplink": "eth\\q", "gateway": "", "main_default": null, "addrs": []}',
        '{"uplink": "eth\\u0041", "gateway": "", "main_default": null, "addrs": []}',
        '{"uplink": "eth\x01", "gateway": "", "main_default": null, "addrs": []}',
    ]
    out = _run('for l in "$@"; do path_json_ok "$l" && echo yes || echo no; done', *lines)
    assert out.splitlines() == ["yes", "no", "no", "no"]
    json.loads(lines[0])


@needs_flock
@pytest.mark.parametrize(("state", "want"), [("inactive", 0), ("failed", 0), ("", 1), ("deactivating", 1)])
def test_desktop_stop_succeeds_only_once_systemd_reads_the_unit_stopped(state, want):
    # --no-block only queues the stop. A state that cannot be read, or a
    # unit still stopping at the deadline, is no stop.
    body = r"""
STATE_=$1; log() { :; }; warn() { :; }; write_status() { :; }; link_cut() { :; }; nsx() { :; }; sleep() { :; }
systemctl() { [ "$1" != show ] || { [ -n "$STATE_" ] && echo "$STATE_"; } || return 1; }
rc=0; desktop_stop || rc=$?; echo "rc=$rc"
"""
    assert _ok(_desktop(body, state)).splitlines() == [f"rc={want}"]


@needs_flock
@pytest.mark.parametrize("lock", ["held", "times-out"])
def test_a_desktop_stop_without_the_fence_lock_leaves_its_marker_and_no_unit_job(lock):
    # Stop and Start write the marker and ask systemd for the unit under the
    # fence lock, so the last one wins. A Stop that cannot take the lock
    # lowers the link and fails: no stop job a Start could race. Its marker stays,
    # so the next pass does not connect the guest the owner wanted stopped.
    body = r"""
LOCK=$1; log() { :; }; warn() { :; }; write_status() { :; }; link_cut() { :; }; sleep() { :; }
nsx() { echo "nsx $*" >>"$T/calls"; }
systemctl() { echo "systemctl $*" >>"$T/calls"; [ "$1" != show ] || echo inactive; }
[ "$LOCK" = held ] || link_lock() { return 1; }
rc=0; desktop_stop || rc=$?
echo "rc=$rc marker=$([ -e "$STATE/stopped" ] || [ -e "$RUN_DIR/stopped" ] && echo yes || echo no)"
grep -v ' show ' "$T/calls"
"""
    out = _ok(_desktop(body, lock)).splitlines()
    if lock == "held":
        assert out == [
            "rc=0 marker=yes",
            "nsx ip link set cpvm-tap down",
            "systemctl disable -q --now --no-block cashpilot-vm.service",
        ], out
    else:
        assert out == ["rc=1 marker=yes"] + ["nsx ip link set cpvm-tap down"] * 2, out


@needs_flock
@pytest.mark.parametrize(
    ("stop", "load", "want"), [("ok", "loaded", 0), ("fails", "loaded", 1), ("fails", "not-found", 0)]
)
def test_a_server_stop_fails_when_systemd_could_not_stop_a_unit_it_knows(stop, load, want):
    # A unit in restart backoff whose stop fails keeps its restart pending.
    body = r"""
STOP=$1; LOAD=$2; DESKTOP=0; is_unraid() { return 1; }; need_root() { :; }; load_conf() { :; }; log() { :; }
nsx() { :; }; link_cut() { :; }; guest_stop() { echo guest_stop; }
systemctl() { case "$1" in stop) [ "$STOP" = ok ] ;; show) echo "$LOAD" ;; esac; }
rc=0; (main stop) 2>/dev/null || rc=$?; echo "rc=$((rc != 0))"
"""
    assert _ok(_desktop(body, stop, load)).splitlines() == ["guest_stop", f"rc={want}"]


@needs_flock
@pytest.mark.parametrize("platform", ["unraid", "systemd"])
@pytest.mark.parametrize(
    ("cut", "qemu", "want"),
    [("ok", "running", 0), ("fails", "gone", 0), ("fails", "running", 1), ("fails", "unreadable", 1)],
)
def test_a_server_stop_fails_when_its_cut_failed_and_the_guest_is_not_known_gone(platform, cut, qemu, want):
    # The tap reads unreadable and the guest's processes cannot be listed:
    # the cut fails, and guest_stop finds nothing in a list it could not
    # read. Stop must not exit 0 then. A cut that failed for a guest found
    # gone afterwards is a stop. The failure comes after the lock is let go.
    body = r"""
PLAT=$1; CUT=$2; Q=$3; DESKTOP=0; need_root() { :; }; load_conf() { :; }; log() { :; }; nsx() { :; }
is_unraid() { [ "$PLAT" = unraid ]; }; desired_set() { :; }
link_cut() { LINK_LOCKED=1; [ "$CUT" = ok ]; }
systemctl() { :; }; guest_stop() { :; }
guest_qemu_pids() { case "$Q" in running) echo 4242 ;; unreadable) return 1 ;; esac; }
die() { echo "die locked=$LINK_LOCKED: $*" >&2; exit 1; }
rc=0; (main stop) 2>"$T/err" || rc=$?
echo "rc=$rc"; cat "$T/err"
"""
    out = _ok(_desktop(body, platform, cut, qemu)).splitlines()
    assert out[0] == f"rc={want}", out
    if want:
        assert out[1:] == [
            "die locked=0: the guest could not be cut and is not known to be gone, so it may still run; "
            "run cashpilot-vm stop again"
        ], out
    else:
        assert out[1:] == [], out


@needs_flock
def test_a_stop_without_a_config_also_stops_the_guests_unit():
    body = r"""
need_root() { :; }; load_conf() { return 1; }; is_unraid() { return 1; }; ns_exists() { return 1; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
main stop; cat "$T/calls"
"""
    assert _ok(_desktop(body)).splitlines() == ["systemctl stop cashpilot-vm.service"]


@needs_flock
@pytest.mark.parametrize(
    ("state", "mode", "qemu", "want"),
    [
        ("inactive", "control-group", "gone", 0),
        ("failed", "control-group", "gone", 0),
        # A QEMU stuck in I/O past the stop timeout outlives the unit's
        # SIGKILL: systemd reads it failed, even with control-group.
        ("inactive", "control-group", "running", 1),
        ("failed", "control-group", "running", 1),
        ("failed", "control-group", "unreadable", 1),
        ("inactive", "process", "gone", 0),
        ("failed", "none", "gone", 0),
        ("inactive", "process", "running", 1),
        ("failed", "none", "running", 1),
        ("failed", "mixed", "unreadable", 1),
        ("inactive", "", "running", 1),
    ],
)
def test_desktop_stop_takes_a_stopped_unit_for_a_stopped_guest_only_when_none_of_it_can_be_left(
    state, mode, qemu, want
):
    # A drop-in can set KillMode=process or none, and a QEMU stuck in I/O can
    # outlive the SIGKILL of control-group: systemd then reads the unit
    # inactive or failed while the guest's QEMU still runs. Only a guest found
    # gone is a stop, whatever the KillMode.
    body = r"""
STATE_=$1; MODE=$2; Q=$3; log() { :; }; warn() { :; }; write_status() { :; }; link_cut() { :; }; nsx() { :; }; sleep() { :; }
systemctl() {
  case "$*" in
    "show -p ActiveState "*) echo "$STATE_" ;;
    "show -p KillMode "*) [ -n "$MODE" ] || return 1; echo "$MODE" ;;
  esac
}
guest_qemu_pids() { case "$Q" in running) echo 4242 ;; unreadable) return 1 ;; esac; }
rc=0; desktop_stop || rc=$?; echo "rc=$rc"
"""
    assert _ok(_desktop(body, state, mode, qemu)).splitlines() == [f"rc={want}"]


@needs_flock
@pytest.mark.parametrize("read", ["stopped-with-qemu", "no-state"])
def test_a_desktop_stop_rechecks_its_marker_before_it_fails(read):
    # A Start takes the marker back between Stop's last look at it and the
    # read that would fail the stop: the guest runs because someone asked.
    body = r"""
READ=$1; log() { :; }; warn() { echo "WARN $*"; }; write_status() { :; }; link_cut() { :; }; nsx() { :; }; sleep() { :; }
start_takes_it() { rm -f "$STATE/stopped" "$RUN_DIR/stopped"; }
systemctl() {
  case "$*" in
    "show -p ActiveState "*) if [ "$READ" = no-state ]; then start_takes_it; echo unknown; else echo inactive; fi ;;
  esac
}
guest_qemu_pids() { start_takes_it; echo 4242; }
rc=0; desktop_stop || rc=$?; echo "rc=$rc"
"""
    assert _ok(_desktop(body, read)).splitlines() == ["rc=0"]


@needs_flock
def test_a_desktop_stop_that_a_start_took_back_is_not_a_failed_stop():
    # A Start took Stop's marker back while Stop waited: the guest runs again
    # because someone asked for it, so its QEMU is no failed stop.
    body = r"""
log() { :; }; warn() { echo "WARN $*"; }; write_status() { :; }; link_cut() { :; }; nsx() { :; }; sleep() { :; }
systemctl() {
  case "$*" in
    "show -p ActiveState "*) rm -f "$STATE/stopped" "$RUN_DIR/stopped"; echo active ;;
    "show -p KillMode "*) echo control-group ;;
  esac
}
guest_qemu_pids() { echo 4242; }
rc=0; desktop_stop || rc=$?; echo "rc=$rc"
"""
    assert _ok(_desktop(body)).splitlines() == ["rc=0"]


def test_the_guest_unit_stops_every_process_of_its_cgroup():
    # Desktop's Stop counts a failed unit as stopped: with KillMode
    # control-group (systemd's default), a stop leaves no process of the
    # unit. Another KillMode breaks that, so desktop_stop must change with it.
    body = r"""
mkdir -p "$UNIT_DIR"; units_write; cat "$UNIT_DIR/cashpilot-vm.service"
"""
    unit = _ok(_desktop(body))
    modes = [ln.split("=", 1)[1].strip() for ln in unit.splitlines() if ln.strip().startswith("KillMode=")]
    assert modes in ([], ["control-group"]), modes


# ---------------------------------------------------------------------------
# Unified Prepare -> Commit -> Release transition primitive, fail-closed checks,
# field-22 exit proof, launch-UID tracking, and test-harness guards.
# ---------------------------------------------------------------------------


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_kill_and_pkill_guard_recorders_work_when_temp_path_contains_spaces(tmp_path):
    # Finding 4915722691: --basetemp paths with spaces must not break either
    # fake executable recorder script.
    spaced_pkill = tmp_path / "dir with spaces pkill"
    spaced_kill = tmp_path / "dir with spaces kill"
    spaced_pkill.mkdir()
    spaced_kill.mkdir()
    test_the_pkill_guard_passes_only_its_one_shape(spaced_pkill)
    test_the_kill_guard_passes_only_its_allowed_shapes(spaced_kill)


@pytest.mark.parametrize("fail", ["stage-hook", "rename-unmount", "rename-cron", "rename-hook", "update-cron"])
def test_unraid_boot_transition_failure_leaves_no_partial_state(fail):
    # Finding 4915722706 + 4922452635 + 4922452683: a failure in staging, rename,
    # or release fails unraid_boot, leaves no uncommitted staging files, and on
    # any staging or rename failure leaves neither hook nor cron installed.
    body = r"""
FAIL=$1
CONF_DIR=$T/conf; mkdir -p "$CONF_DIR"; printf '#!/bin/bash\n' >"$CONF_DIR/cashpilot-vm"
UNRAID_EVENT_DIR=$T/emhttp/event
UNRAID_CRON=$T/cron/cashpilot-vm.cron
update_cron() { [ "$FAIL" != update-cron ]; }
case "$FAIL" in
  stage-hook)
    mkdir -p "$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm" ;;
  rename-unmount)
    mv() { case "$*" in *unmounting_disks/cashpilot-vm) return 1 ;; esac; command mv "$@"; } ;;
  rename-hook)
    mv() { case "$*" in *disks_mounted/cashpilot-vm) return 1 ;; esac; command mv "$@"; } ;;
  rename-cron)
    mv() { case "$*" in *cashpilot-vm.cron) return 1 ;; esac; command mv "$@"; } ;;
esac
rc=0; (unraid_boot) 2>"$T/err" || rc=$?
echo "rc=$rc"
left_stage=$(find "$T" -name '*.new' 2>/dev/null | wc -l | tr -d ' ')
echo "stage_left=$left_stage"
[ -f "$UNRAID_CRON" ] && echo CRON-PRESENT || echo CRON-ABSENT
[ -f "$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm" ] && echo MOUNT-PRESENT || echo MOUNT-ABSENT
[ -f "$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm" ] && echo UNMOUNT-PRESENT || echo UNMOUNT-ABSENT
"""
    out = _ok(_desktop(body, fail)).splitlines()
    assert out[0] == "rc=1", out
    assert out[1] == "stage_left=0", out
    assert out[2] == "CRON-ABSENT", out
    assert out[3] == "MOUNT-ABSENT", out
    assert out[4] == "UNMOUNT-ABSENT", out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_stand_in_wait_confirms_exe_and_cmdline_before_publishing_pid():
    # Finding 4915722713: wait_stand_in blocks until a delayed child actually
    # execs the target qemu-* binary with process=cashpilot-vm, so the very
    # first guest_pidfile_proc check immediately returns 0.
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + _STAND_IN_QEMU
        + r"""
sh -c 'sleep 0.25; exec "$1" -c "while :; do sleep 0.2; done" qemu-system-x86_64 -name cashpilot-vm,process=cashpilot-vm' sh "$T/qemu-system-x86_64" >/dev/null 2>&1 &
P=$!
echo "$P" >>"$T/stand-ins"
wait_stand_in "$P" 'qemu-*' 'process=cashpilot-vm'
e=$(command readlink "/proc/$P/exe")
echo "EXE=${e##*/}"
rc=0; guest_pidfile_proc "$P" || rc=$?
echo "PROC_RC=$rc"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out == ["EXE=qemu-system-x86_64", "PROC_RC=0"], out


@needs_flock
@pytest.mark.parametrize("case", ["regular-file", "directory", "lock-lost", "stage-write-fails", "rename-fails"])
def test_gen_bump_targets_exact_path_and_rejects_directory_or_lost_lock(case):
    # Outside-diff finding at :1777 + transition primitive: gen_bump targets
    # $RUN_DIR/gen exactly (mv -fT) under link_lock_held. A directory at gen,
    # a lost lock, a failed stage write, or a failed rename all fail closed and
    # keep leak_unhold's markers intact.
    body = r"""
CASE=$1
mkdir -p "$RUN_DIR" "$STATE"
echo 3 >"$RUN_DIR/gen"
: >"$STATE/leak"; : >"$RUN_DIR/leak"
link_lock
case "$CASE" in
  directory)
    rm -f "$RUN_DIR/gen"; mkdir "$RUN_DIR/gen" ;;
  lock-lost)
    rm -f "$RUN_DIR/link.lock" ;;
  stage-write-fails)
    cat() { return 1; } ;;
  rename-fails)
    mv() { return 1; } ;;
esac
rc=0; leak_unhold || rc=$?
echo "rc=$rc"
[ -e "$STATE/leak" ] && echo "STATE_LEAK=kept" || echo "STATE_LEAK=gone"
[ -e "$RUN_DIR/leak" ] && echo "RUN_LEAK=kept" || echo "RUN_LEAK=gone"
if [ -d "$RUN_DIR/gen" ]; then
  echo "GEN=dir:$(ls -A "$RUN_DIR/gen" | wc -l | tr -d ' ')"
else
  echo "GEN=$(command cat "$RUN_DIR/gen")"
fi
stage_left=$(find "$RUN_DIR" -name '*.new' 2>/dev/null | wc -l | tr -d ' ')
echo "STAGE_LEFT=$stage_left"
link_unlock
"""
    out = _ok(_desktop(body, case)).splitlines()
    if case == "regular-file":
        assert out == ["rc=0", "STATE_LEAK=gone", "RUN_LEAK=gone", "GEN=4", "STAGE_LEFT=0"], out
    elif case == "directory":
        assert out == ["rc=1", "STATE_LEAK=kept", "RUN_LEAK=kept", "GEN=dir:0", "STAGE_LEFT=0"], out
    else:
        assert out == ["rc=1", "STATE_LEAK=kept", "RUN_LEAK=kept", "GEN=3", "STAGE_LEFT=0"], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize(
    "outcome",
    [
        "qemu-never-starts",
        "qemu-exits-before-finalize",
        "lock-lost-before-unhold",
        "unhold-rename-fails",
        "unhold-release-fails",
        "qemu-confirmed",
    ],
)
def test_desktop_start_keeps_leak_hold_until_qemu_is_confirmed_running(outcome):
    # Finding 4915722623 (Major): Start keeps the leak hold while starting the
    # guest, waits for confirmed QEMU liveness outside the fence lock, rechecks
    # under the lock, and ONLY THEN bumps gen and releases the leak hold. On
    # any failure, the leak hold and gen stay intact and prior stopped state is
    # restored.
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + _STAND_IN_QEMU
        + r"""
OUTCOME=$1
START_GUEST_WAIT=1
echo 3 >"$RUN_DIR/gen"
: >"$STATE/leak"; : >"$RUN_DIR/leak"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
write_status() { :; }
guard_pass() { echo guard_pass >>"$T/calls"; }
sleep() { :; }
systemctl() {
  echo "systemctl $1 hold=$(leak_held && echo yes || echo no)" >>"$T/calls"
  if [ "$1" = enable ] && [ "$OUTCOME" != qemu-never-starts ]; then
    Q=$(exec 7>&- 8>&-; stand_in)
    echo "$Q" >"$RUN_DIR/qemu.pid"
  fi
}
if [ "$OUTCOME" = qemu-exits-before-finalize ]; then
  eval "real_$(declare -f link_lock)"
  link_lock() {
    real_link_lock "$@" || return 1
    if [ -e "$T/seen-enable-lock" ] && [ ! -e "$T/killed-q" ]; then
      touch "$T/killed-q"
      local qp; qp=$(cat "$RUN_DIR/qemu.pid")
      builtin kill -9 "$qp" 2>/dev/null || true
      for _ in $(seq 50); do [ -d "/proc/$qp" ] || break; command sleep 0.02; done
    fi
    touch "$T/seen-enable-lock"
  }
elif [ "$OUTCOME" = lock-lost-before-unhold ]; then
  eval "real_$(declare -f leak_unhold)"
  leak_unhold() { rm -f "$RUN_DIR/link.lock"; real_leak_unhold; }
elif [ "$OUTCOME" = unhold-rename-fails ]; then
  mv() { case "$*" in *"$RUN_DIR/gen") return 1 ;; esac; command mv "$@"; }
elif [ "$OUTCOME" = unhold-release-fails ]; then
  rm() { [ "$*" != "-f $STATE/leak" ] || return 1; command rm "$@"; }
fi
rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
echo "HOLD_STATE=$([ -e "$STATE/leak" ] && echo kept || echo gone)"
echo "HOLD_RUN=$([ -e "$RUN_DIR/leak" ] && echo kept || echo gone)"
echo "STOP_STATE=$([ -e "$STATE/stopped" ] && echo kept || echo gone)"
echo "STOP_RUN=$([ -e "$RUN_DIR/stopped" ] && echo kept || echo gone)"
echo "GEN=$(cat "$RUN_DIR/gen")"
cat "$T/calls"
"""
    )
    out = _ok(_desktop(body, outcome)).splitlines()
    if outcome == "qemu-confirmed":
        assert out[:6] == [
            "rc=0",
            "HOLD_STATE=gone",
            "HOLD_RUN=gone",
            "STOP_STATE=gone",
            "STOP_RUN=gone",
            "GEN=4",
        ], out
        assert "systemctl enable hold=yes" in out, out
        assert "systemctl start hold=no" in out, out
        assert "guard_pass" in out, out
    else:
        assert out[0] == "rc=1", out
        assert "HOLD_STATE=kept" in out and "HOLD_RUN=kept" in out, out
        assert "GEN=3" in out, out
        assert "guard_pass" not in out, out
        if outcome != "lock-lost-before-unhold":
            assert "STOP_STATE=kept" in out and "STOP_RUN=kept" in out, out
            assert "systemctl disable hold=yes" in out, out


@pytest.mark.parametrize("retry_mode", ["recover-wrapper", "finish-removal"])
def test_undo_keeps_and_reports_wrapper_backup_when_restore_fails_and_retry_recovers(retry_mode):
    # Finding 4915722639: when $BIN cannot be removed AND restoring $WRAPPER
    # from $WRAPPER.keep fails, cleanup MUST retain and report $WRAPPER.keep
    # rather than deleting it. A subsequent retry either recovers $WRAPPER from
    # the backup (if $BIN still cannot be removed) or finishes removing both.
    r = _remove_run(
        _ENTRY_POINTS
        + r"""
touch "$T/deny-bin" "$T/deny-restore"
mv() {
  if [ -e "$T/deny-restore" ] && [ "${*: -1}" = "$WRAPPER" ]; then return 1; fi
  command mv "$@"
}
""",
        after=r"""
[ -e "$WRAPPER" ] && echo "R1_WRAPPER=yes" || echo "R1_WRAPPER=no"
[ -f "$WRAPPER.keep" ] && cmp -s "$WRAPPER.keep" "$T/wrapper.orig" && echo "R1_KEEP=intact" || echo "R1_KEEP=lost"
grep -q "backup kept at $WRAPPER.keep" "$T/err" && echo "R1_WARNED=yes" || echo "R1_WARNED=no"
rm -f "$T/deny-restore"
if [ "$RETRY_MODE" = finish-removal ]; then rm -f "$T/deny-bin"; fi
rc2=0; (cmd_remove --yes --json) >"$T/out2" 2>"$T/err2" || rc2=$?
echo "RC2=$rc2"
echo "OUT2=$(cat "$T/out2")"
[ -f "$WRAPPER" ] && cmp -s "$WRAPPER" "$T/wrapper.orig" && echo "R2_WRAPPER=restored" || echo "R2_WRAPPER=absent"
[ -e "$WRAPPER.keep" ] && echo "R2_KEEP=yes" || echo "R2_KEEP=no"
[ -e "$BIN" ] && echo "R2_BIN=yes" || echo "R2_BIN=no"
[ -e "$DESKTOP_DIR" ] && echo "R2_DESKTOP=yes" || echo "R2_DESKTOP=no"
""",
        RETRY_MODE=retry_mode,
    )
    lines = r["lines"]
    assert "RC=1" in lines, lines
    assert "R1_WRAPPER=no" in lines, lines
    assert "R1_KEEP=intact" in lines, lines
    assert "R1_WARNED=yes" in lines, lines
    assert any(item.endswith("wrapper.keep") for item in r["json"]["left"]), r["json"]
    out2 = json.loads(next(ln[5:] for ln in lines if ln.startswith("OUT2=")))
    if retry_mode == "recover-wrapper":
        assert "RC2=1" in lines, lines
        assert "R2_WRAPPER=restored" in lines, lines
        assert "R2_KEEP=no" in lines, lines
        assert "R2_BIN=yes" in lines and "R2_DESKTOP=yes" in lines, lines
        assert not any(item.endswith("wrapper.keep") for item in out2["left"]), out2
    else:
        assert "RC2=0" in lines, lines
        assert out2["left"] == [], out2
        assert "R2_WRAPPER=absent" in lines and "R2_KEEP=no" in lines, lines
        assert "R2_BIN=no" in lines and "R2_DESKTOP=no" in lines, lines


@pytest.mark.parametrize("fail", ["bin-is-dir", "stage-conf-fails", "put-command-fails", "commit-conf-fails"])
def test_install_publish_transition_failures_never_publish_conf(fail):
    # Finding 4915722609 + transition primitive: failure at any step of
    # install_publish leaves $CONF unpublished and cleans up staged files.
    body = r"""
FAIL=$1
DESKTOP=0
mkdir -p "$CONF_DIR" "$STATE"
self_file() { echo "$CPVM_SCRIPT"; }
write_conf() { echo "CPVM_HOME=$STATE"; }
case "$FAIL" in
  bin-is-dir) mkdir "$BIN" ;;
  stage-conf-fails) mkdir "$CONF" ;;
  put-command-fails) put_command() { return 1; } ;;
  commit-conf-fails) mv() { return 1; } ;;
esac
rc=0; (state_transition _install_publish_prepare _install_publish_commit "" _install_publish_rollback) 2>/dev/null || rc=$?
echo "rc=$rc"
[ -f "$CONF" ] && echo "CONF=file" || echo "CONF=absent"
echo "STAGE_LEFT=$(find "$CONF_DIR" -name '*.new' 2>/dev/null | wc -l | tr -d ' ')"
"""
    out = _ok(_desktop(body, fail, env={"CPVM_SCRIPT": str(SCRIPT)})).splitlines()
    assert out == ["rc=1", "CONF=absent", "STAGE_LEFT=0"], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize(
    "case",
    [
        "proc-gone",
        "start-time-changed",
        "start-time-unreadable",
        "pid-unreadable-during-wait",
        "pid-file-unreadable",
        "pgrep-failed",
        "pgrep-missing-proc-unreadable",
    ],
)
def test_direct_shutdown_and_guest_stop_prove_exit_by_proc_or_start_time(case):
    # Finding 4915722584 + Rules 2 & 3: direct `cashpilot-vm shutdown` returns
    # 0 ONLY when QEMU exit is proven (/proc/<pid> gone or field-22 start time
    # changed). Unreadable PID, unreadable start time, pgrep error, or missing
    # pgrep with unreadable /proc fail closed with exit 2 and never signal an
    # unconfirmed process.
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + 'need_root() { :; }; load_conf() { :; }; call() { echo "$*" >>"$T/calls"; }\n'
        + 'eval "guard_$(declare -f kill)"\n'
        + 'kill() { call "kill $*"; guard_kill "$@"; }\n'
        + 'sleep() { call "sleep $*"; command sleep 0.01; }\n'
        + _STAND_IN_QEMU
        + r"""
CASE=$1
P=$(stand_in)
echo "$P" >"$RUN_DIR/qemu.pid"
echo "TARGET=$P"
case "$CASE" in
  proc-gone)
    guest_ssh() { builtin kill -9 "$P" 2>/dev/null || true; for _ in $(seq 50); do [ -d "/proc/$P" ] || break; command sleep 0.02; done; return 0; } ;;
  start-time-changed)
    eval "real_$(declare -f proc_id)"
    guest_ssh() { touch "$T/reused"; return 1; }
    proc_id() {
      if [ -e "$T/reused" ] && [ "$1" = "$P" ]; then echo "$P 999999999"; else real_proc_id "$@"; fi
    } ;;
  start-time-unreadable)
    eval "real_$(declare -f proc_id)"
    guest_ssh() { touch "$T/no-stat"; return 1; }
    proc_id() {
      if [ -e "$T/no-stat" ] && [ "$1" = "$P" ]; then return 1; else real_proc_id "$@"; fi
    } ;;
  pid-unreadable-during-wait)
    guest_ssh() { touch "$T/blind"; return 1; }
    readlink() { if [ -e "$T/blind" ] && [ "$1" = "/proc/$P/exe" ]; then return 1; else command readlink "$@"; fi; } ;;
  pid-file-unreadable)
    guest_ssh() { return 1; }
    cat() { if [ "$1" = "$RUN_DIR/qemu.pid" ]; then return 1; else command cat "$@"; fi; } ;;
  pgrep-failed)
    rm -f "$RUN_DIR/qemu.pid"
    pgrep() { return 2; }
    guest_ssh() { return 1; } ;;
  pgrep-missing-proc-unreadable)
    rm -f "$RUN_DIR/qemu.pid"
    pgrep() { return 127; }
    PROC_DIR="$T/no-proc"
    guest_ssh() { return 1; } ;;
esac
rc=0; (main shutdown) >/dev/null 2>"$T/err" || rc=$?
echo "RC=$rc"
[ ! -f "$T/calls" ] || sed 's/^/CALL /' "$T/calls"
"""
    )
    out = _ok(_desktop(body, case)).splitlines()
    calls = [ln[5:] for ln in out if ln.startswith("CALL ")]
    if case in ("proc-gone", "start-time-changed"):
        assert "RC=0" in out, out
        assert not any(c.startswith("kill ") for c in calls), calls
    else:
        assert "RC=2" in out, out
        assert not any(c.startswith("kill ") for c in calls), calls


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_undo_with_missing_pgrep_and_live_pidfile_keeps_fence_even_if_ledger_says_fw_never_started():
    # Finding 4915722651: exact exploit reproduction. Even when
    # HOST_FW_NEVER_STARTED=1 and tap reads down, a missing pgrep MUST NOT let
    # guest_in_ns / link_cut pass and drop host firewall rules while a live
    # QEMU is in qemu.pid.
    r = _remove_run(
        r"""
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm" "$RUN_DIR"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=packages NET_BASE=10.213.0
L_USER_CREATED=false; L_HOST_FW_STARTED=false; write_install_json
DESKTOP=0
"""
        + _STAND_IN_QEMU
        + r"""
Q=$(stand_in); echo "$Q" >"$RUN_DIR/qemu.pid"
tap_state() { echo down; }
has() { [ "$1" = firewall-cmd ] || [ "$1" = iptables-save ]; }
pgrep() { return 127; }
host_rules_remove() { call host_rules_remove; }
""",
        after=_STAND_IN_GONE,
    )
    lines = r["lines"]
    assert "RC=1" in lines, lines
    assert "CALL host_rules_remove" not in lines, lines
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(lines), lines


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize("has_record", [True, False])
def test_guest_run_records_launch_uid_and_undo_catches_guest_after_account_uid_change(has_record):
    # Additional finding at :750-751: guest_run records $RUN_DIR/qemu.uid. If
    # cashpilot-vm's UID changes while QEMU runs:
    # - with the record: QEMU is still classified as ours (0) and signalled/kept.
    # - without the record: differing unmapped UID is classified as unknown (2),
    #   status reports unknown (never stopped), and Undo keeps the fence.
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + _STAND_IN_QEMU
        + r"""
HAS_REC=$1
echo "cashpilot-vm:x:990:990::/:/bin/false" >"$PASSWD_FILE"
getent() { return 2; }
# Step 1: verify guest_run writes $RUN_DIR/qemu.uid (990) before launching QEMU.
mkdir -p "$T/bin"; printf '#!/bin/sh\nexit 0\n' >"$T/bin/ip"; chmod +x "$T/bin/ip"
PATH="$T/bin:$PATH"
load_conf() { :; }; qemu_bin() { echo qemu; }; ns_exists() { :; }; ns_ready() { :; }; chown() { :; }
qemu_args() { printf '%s\0' -name cashpilot-vm; }; tap_state() { echo down; }
(guest_run) 2>/dev/null
echo "RECORDED=$(cat "$RUN_DIR/qemu.uid" 2>/dev/null || echo missing)"
# Step 2: stand-in runs as launch UID 990, then cashpilot-vm's UID changes to 99999.
Q=$(stand_in); echo "$Q" >"$RUN_DIR/qemu.pid"
proc_real_uid() { echo 990; }
echo "cashpilot-vm:x:99999:99999::/:/bin/false" >"$PASSWD_FILE"
if [ "$HAS_REC" = no ]; then rm -f "$RUN_DIR/qemu.uid"; fi
prc=0; guest_pidfile_proc "$Q" || prc=$?
echo "PROC_RC=$prc"
WORKER_NAME=w HOST_WORKER=hw VM_RAM_MB=2048 OWNER_UID=1000
tap_up() { return 1; }
cmd_status --json
"""
    )
    out = _ok(_desktop(body, "yes" if has_record else "no")).splitlines()
    assert out[0] == "RECORDED=990", out
    status = json.loads(out[2])
    if has_record:
        assert out[1] == "PROC_RC=0", out
        assert status["guest"] == "running", status
    else:
        assert out[1] == "PROC_RC=2", out
        assert status["guest"] == "unknown", status


@needs_flock
@pytest.mark.parametrize(
    "fail", ["lock-lost", "stage-rules-fails", "stage-golden-fails", "rename-golden-fails", "rename-rules-fails"]
)
def test_fence_rewrite_transition_failure_injection(fail):
    # Fence rewrite transition (guard_check): inject failure at lock-lost,
    # staging write, and rename; previous fence stays intact (before commit),
    # no .new staging files remain, and guest never connects.
    body = r"""
FAIL=$1; CALLS=$(mktemp)
load_conf() { :; }; CONF=$(mktemp); GUARD_LOCKED=1; DESKTOP=0
ns_ready() { :; }; log() { :; }; host_rules_ensure() { :; }
render_ns_rules() { echo new-rules; }
echo old-rules >"$STATE/fence.rules"; echo old-golden >"$STATE/fence.golden"
link_connect() { echo connect >>"$CALLS"; }
apply_ns_rules() {
  if [ "$FAIL" = lock-lost ]; then rm -f "$RUN_DIR/link.lock"; fi
  return 0
}
ns_filter_matches() { echo new-filter; }; ns_base_ok() { :; }; ns_fingerprint() { echo new-live; }
guard_fail() { echo "fail:$1" >>"$CALLS"; }
case "$FAIL" in
  stage-rules-fails) mkdir "$STATE/fence.rules.new" ;;
  stage-golden-fails) mkdir "$STATE/fence.golden.new" ;;
  rename-golden-fails) mv() { case "$*" in *fence.golden.new*) return 1 ;; esac; command mv "$@"; } ;;
  rename-rules-fails) mv() { case "$*" in *fence.rules.new*) return 1 ;; esac; command mv "$@"; } ;;
esac
# Use real link_lock via link_cut stub so lock-lost is genuinely checked!
link_cut() { link_lock && echo cut >>"$CALLS"; }
rc=0; guard_pass || rc=$?
echo "rc=$rc"
echo "RULES=$(cat "$STATE/fence.rules")"
echo "GOLDEN=$(cat "$STATE/fence.golden")"
echo "CONNECTED=$(grep -cx connect "$CALLS" || true)"
echo "NEW_FILES=$(find "$STATE" -maxdepth 1 -type f -name '*.new' | wc -l | tr -d ' ')"
"""
    out = _ok(_desktop(body, fail)).splitlines()
    assert out[0] == "rc=1", out
    assert "RULES=old-rules" in out, out
    if fail != "rename-rules-fails":
        assert "GOLDEN=old-golden" in out, out
    assert "CONNECTED=0" in out, out
    assert "NEW_FILES=0" in out, out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize(
    "fail",
    [
        "lock-lost",
        "marker-stage-fails",
        "marker-rename-fails",
        "live-qemu-remains",
        "pid-file-unreadable",
        "pgrep-failed",
        "pgrep-missing-proc-unreadable",
        "pid-reused-non-qemu",
    ],
)
def test_desktop_stop_transition_failure_injection(fail):
    # Desktop stop transition: fail closed on lock lost, marker stage/rename
    # failure, live QEMU still running, unreadable PID file, pgrep error, or
    # missing pgrep with unreadable /proc; succeed when qemu.pid was reused by
    # a non-QEMU process and no guest QEMU remains.
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + _STAND_IN_QEMU
        + r"""
FAIL=$1
log() { :; }; warn() { :; }; write_status() { :; }; nsx() { :; }; sleep() { :; }
link_cut() { :; }
systemctl() { [ "$1" != show ] || echo inactive; }
case "$FAIL" in
  lock-lost)
    eval "real_$(declare -f state_stage)"
    state_stage() { rm -f "$RUN_DIR/link.lock"; real_state_stage "$@"; } ;;
  marker-stage-fails)
    mkdir "$STATE/stopped" "$RUN_DIR/stopped" ;;
  marker-rename-fails)
    mv() { return 1; } ;;
  live-qemu-remains)
    P=$(stand_in); echo "$P" >"$RUN_DIR/qemu.pid" ;;
  pid-file-unreadable)
    P=$(stand_in); echo "$P" >"$RUN_DIR/qemu.pid"
    cat() { if [ "$1" = "$RUN_DIR/qemu.pid" ]; then return 1; else command cat "$@"; fi; } ;;
  pgrep-failed)
    pgrep() { return 2; } ;;
  pgrep-missing-proc-unreadable)
    pgrep() { return 127; }
    PROC_DIR="$T/no-proc" ;;
  pid-reused-non-qemu)
    command sleep 30 &
    P=$!; echo "$P" >>"$T/stand-ins"; echo "$P" >"$RUN_DIR/qemu.pid" ;;
esac
rc=0; desktop_stop || rc=$?
echo "rc=$rc"
"""
    )
    out = _ok(_desktop(body, fail)).splitlines()
    want = "rc=0" if fail == "pid-reused-non-qemu" else "rc=1"
    assert out == [want], out


@needs_flock
@pytest.mark.parametrize("fail", ["lock-lost", "release-fails", "ok"])
def test_net_down_transition_failure_injection(fail):
    # net-down transition: refuses to drop $RUN_DIR/halted if lock is lost,
    # fails honestly without claiming "marker is gone" if rm fails, and logs
    # the marker-gone message only when actually removed under the lock.
    body = r"""
FAIL=$1; DESKTOP=0; is_unraid() { return 1; }; need_root() { :; }; load_conf() { :; }
log() { echo "$*" >>"$T/log"; }
touch "$RUN_DIR/halted"
link_cut() {
  link_lock || return 1
  if [ "$FAIL" = lock-lost ]; then rm -f "$RUN_DIR/link.lock"; fi
}
if [ "$FAIL" = release-fails ]; then
  rm() { [ "$*" != "-f $RUN_DIR/halted" ] || return 1; command rm "$@"; }
fi
rc=0; (main net-down) || rc=$?
echo "rc=$rc"
[ -e "$RUN_DIR/halted" ] && echo "HALTED=kept" || echo "HALTED=gone"
grep -q "its marker is gone" "$T/log" 2>/dev/null && echo "SAID_GONE=yes" || echo "SAID_GONE=no"
"""
    out = _ok(_desktop(body, fail)).splitlines()
    if fail == "ok":
        assert out == ["rc=0", "HALTED=gone", "SAID_GONE=yes"], out
    else:
        assert out == ["rc=1", "HALTED=kept", "SAID_GONE=no"], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_desktop_start_phase3_stop_recheck_blocks_leak_unhold_when_stop_lands_after_phase2():
    # A Stop lands in the gap after Phase 2 confirmed QEMU running and before
    # Phase 3 acquires the fence lock. Without _start_finalize_prepare's
    # stop_held recheck, Start would bump gen, release the leak hold, and
    # report success over the Stop.
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + _STAND_IN_QEMU
        + r"""
START_GUEST_WAIT=1
echo 3 >"$RUN_DIR/gen"
: >"$STATE/leak"; : >"$RUN_DIR/leak"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
write_status() { :; }
guard_pass() { echo guard_pass >>"$T/calls"; }
sleep() { :; }
systemctl() {
  if [ "$1" = show ]; then echo inactive; return 0; fi
  echo "systemctl $1" >>"$T/calls"
  if [ "$1" = enable ]; then
    Q=$(exec 7>&- 8>&-; stand_in)
    echo "$Q" >"$RUN_DIR/qemu.pid"
  fi
}
eval "real_$(declare -f link_lock)"
link_lock() {
  if [ -e "$T/phase1-done" ] && [ ! -e "$T/stop-injected" ]; then
    touch "$T/stop-injected"
    : >"$STATE/stopped"; : >"$RUN_DIR/stopped"
  fi
  real_link_lock "$@" || return 1
  touch "$T/phase1-done"
}
rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
echo "HOLD_STATE=$([ -e "$STATE/leak" ] && echo kept || echo gone)"
echo "HOLD_RUN=$([ -e "$RUN_DIR/leak" ] && echo kept || echo gone)"
echo "STOP_STATE=$([ -e "$STATE/stopped" ] && echo kept || echo gone)"
echo "STOP_RUN=$([ -e "$RUN_DIR/stopped" ] && echo kept || echo gone)"
echo "GEN=$(cat "$RUN_DIR/gen")"
grep -q "superseded by Stop" "$T/err" && echo "WARNED=superseded" || echo "WARNED=other"
cat "$T/calls"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out[:7] == [
        "rc=1",
        "HOLD_STATE=kept",
        "HOLD_RUN=kept",
        "STOP_STATE=kept",
        "STOP_RUN=kept",
        "GEN=3",
        "WARNED=superseded",
    ], out
    assert "guard_pass" not in out, out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize("when", ["before-gate", "during-gate"])
def test_undo_gate_refuses_to_drop_fence_when_link_lock_lost_before_or_during_gate(when):
    # Undo's gate checks link_lock_held both before and after guest_qemu_pids /
    # link_cut:
    # - before-gate: lock lost before the gate short-circuits without calling
    #   guest_qemu_pids or link_cut, and keeps the fence.
    # - during-gate: lock lost during guest_qemu_pids keeps the fence instead
    #   of proceeding to host_rules_remove without the lock.
    r = _remove_run(
        r"""
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=ready INSTALL_STEP=ready NET_BASE=10.213.0
L_USER_CREATED=false; L_HOST_FW_STARTED=true; write_install_json
DESKTOP=0
unset -f flock
host_rules_remove() { call host_rules_remove; }
eval "real_$(declare -f link_lock)"
link_lock() {
  real_link_lock "$@" || return 1
  touch "$T/locked"
}
eval "real_$(declare -f qemu_pf_note)"
qemu_pf_note() {
  real_qemu_pf_note "$@"
  if [ "$WHEN" = before-gate ] && [ -e "$T/locked" ]; then
    rm -f "$RUN_DIR/link.lock"
  fi
}
guest_qemu_pids() {
  if [ "$LINK_LOCKED" = 1 ]; then
    call gate-guest-qemu-pids
    if [ "$WHEN" = during-gate ]; then
      rm -f "$RUN_DIR/link.lock"
    fi
  fi
  return 0
}
""",
        WHEN=when,
    )
    lines = r["lines"]
    assert "RC=1" in lines, lines
    assert "CALL host_rules_remove" not in lines, lines
    assert {"HAVE wrapper", "HAVE bin", "HAVE desktop"} <= set(lines), lines
    if when == "before-gate":
        assert "CALL gate-guest-qemu-pids" not in lines, lines
    else:
        assert "CALL gate-guest-qemu-pids" in lines, lines


@pytest.mark.parametrize("stop_rc", [0, 1, 2])
def test_server_stop_fails_when_guest_stop_returns_nonzero(stop_rc):
    # `cashpilot-vm stop` (server mode) must fail when guest_stop returns
    # non-zero (1 = still running, 2 = indeterminate) even if link_cut and
    # systemctl stop succeeded.
    body = r"""
STOP_RC=$1
DESKTOP=0
is_unraid() { return 1; }
need_root() { :; }; load_conf() { :; }; nsx() { :; }; link_cut() { :; }; link_unlock() { :; }
systemctl() { return 0; }
guest_stop() { return "$STOP_RC"; }
rc=0; (main stop) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
cat "$T/err"
"""
    out = _ok(_desktop(body, str(stop_rc))).splitlines()
    if stop_rc == 0:
        assert out == ["rc=0"], out
    else:
        assert out[0] == "rc=1", out
        assert f"could not be confirmed stopped (exit {stop_rc})" in "\n".join(out[1:]), out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@pytest.mark.parametrize("case", ["pidfile-unreadable", "pidfile-live", "pidfile-absent"])
def test_guest_gone_checks_qemu_pidfile(case):
    # guest_gone must require guest_pid == 1 (absent or confirmed non-QEMU),
    # failing closed when qemu.pid is unreadable (2) or names a live guest (0),
    # even if MainPID=0 and guest_qemu_pids reads empty.
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + _STAND_IN_QEMU
        + r"""
CASE=$1
is_unraid() { return 1; }
systemctl() { echo 0; }
guest_qemu_pids() { return 0; }
case "$CASE" in
  pidfile-unreadable)
    echo 12345 >"$RUN_DIR/qemu.pid"
    cat() { if [ "$1" = "$RUN_DIR/qemu.pid" ]; then return 1; else command cat "$@"; fi; } ;;
  pidfile-live)
    Q=$(stand_in)
    echo "$Q" >"$RUN_DIR/qemu.pid" ;;
  pidfile-absent)
    rm -f "$RUN_DIR/qemu.pid" ;;
esac
rc=0; guest_gone || rc=$?
echo "rc=$rc"
"""
    )
    out = _ok(_desktop(body, case)).splitlines()
    want = "rc=0" if case == "pidfile-absent" else "rc=1"
    assert out == [want], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize(
    "case",
    [
        "phase2-rollback-ok",
        "phase2-lock-fails-with-leak",
        "phase2-lock-fails-no-leak",
        "phase2-disable-fails",
        "phase2-unlocked-rollback-fails-no-leak",
        "phase3-not-running-rollback-fails",
    ],
)
def test_desktop_start_rollback_reporting(case):
    # desktop_start prints "restored" ONLY when _start_rollback_unit actually
    # ran and succeeded (including unlocked rollback under start.lock when
    # link_lock times out). If rollback fails, it must not claim the prior
    # state was restored, and must state the exact leftover state (stop
    # markers, unit enabled, leak hold) and the stop command.
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + _STAND_IN_QEMU
        + r"""
CASE=$1
START_GUEST_WAIT=1
echo 3 >"$RUN_DIR/gen"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
if [ "$CASE" != phase2-lock-fails-no-leak ] && [ "$CASE" != phase2-unlocked-rollback-fails-no-leak ]; then
  : >"$STATE/leak"; : >"$RUN_DIR/leak"
fi
write_status() { :; }
guard_pass() { echo guard_pass >>"$T/calls"; }
sleep() { :; }
if [ "$CASE" = phase2-unlocked-rollback-fails-no-leak ]; then
  _start_restore_stopped() { return 1; }
fi
systemctl() {
  if [ "$1" = show ]; then echo inactive; return 0; fi
  echo "systemctl $1" >>"$T/calls"
  if [ "$1" = enable ] && [ "$CASE" = phase3-not-running-rollback-fails ]; then
    Q=$(exec 7>&- 8>&-; stand_in)
    echo "$Q" >"$RUN_DIR/qemu.pid"
  fi
  if [ "$1" = disable ] && { [ "$CASE" = phase2-disable-fails ] || [ "$CASE" = phase2-unlocked-rollback-fails-no-leak ] || [ "$CASE" = phase3-not-running-rollback-fails ]; }; then
    return 1
  fi
  return 0
}
eval "real_$(declare -f link_lock)"
link_lock() {
  if [ -e "$T/phase1-done" ]; then
    if [ "$CASE" = phase2-lock-fails-with-leak ] || [ "$CASE" = phase2-lock-fails-no-leak ] || [ "$CASE" = phase2-unlocked-rollback-fails-no-leak ]; then
      return 1
    fi
    real_link_lock "$@" || return 1
    if [ "$CASE" = phase3-not-running-rollback-fails ] && [ ! -e "$T/killed" ]; then
      touch "$T/killed"
      local qp; qp=$(cat "$RUN_DIR/qemu.pid")
      builtin kill -9 "$qp" 2>/dev/null || true
      for _ in $(seq 50); do [ -d "/proc/$qp" ] || break; command sleep 0.02; done
    fi
    return 0
  fi
  real_link_lock "$@" || return 1
  touch "$T/phase1-done"
}
rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
cat "$T/err"
"""
    )
    out = _ok(_desktop(body, case)).splitlines()
    err = "\n".join(out[1:])
    assert out[0] == "rc=1", out
    if case in ("phase2-rollback-ok", "phase2-lock-fails-with-leak", "phase2-lock-fails-no-leak"):
        assert "the prior state was restored" in err, err
        if case == "phase2-lock-fails-no-leak":
            assert "leak" not in err, err
        else:
            assert "the leak's hold stays" in err, err
    else:
        assert "restored" not in err, err
        assert "cashpilot-vm.service remains enabled" in err, err
        assert 'stop"' in err, err
        if case == "phase2-unlocked-rollback-fails-no-leak":
            assert "the stop markers remain removed" in err, err
            assert "no leak hold is held" in err, err
        else:
            assert "the stop marker is back" in err, err
            assert "the leak's hold is still held" in err, err


@pytest.mark.parametrize("mode", ["exec-stop", "cli"])
@pytest.mark.parametrize("guest_stop_rc", [0, 1, 2])
def test_shutdown_exec_stop_exits_zero_after_logging_while_cli_keeps_nonzero(mode, guest_stop_rc):
    # systemd.service(5) Restart= treats a non-zero ExecStop= exit as a service
    # failure, which makes Restart=on-failure restart a guest that powered
    # itself off cleanly. The unit uses `shutdown --exec-stop` so ExecStop logs
    # non-zero guest_stop results and exits 0, while direct `cashpilot-vm
    # shutdown` preserves guest_stop's exit code.
    body = r"""
MODE=$1; GRC=$2
DESKTOP=0
mkdir -p "$UNIT_DIR"
need_root() { :; }; load_conf() { :; }
log() { echo "LOG: $*" >>"$T/log"; }
guest_stop() { return "$GRC"; }
units_write
grep -q "^ExecStop=$BIN shutdown --exec-stop$" "$UNIT_DIR/cashpilot-vm.service" && echo "UNIT=ok" || echo "UNIT=bad"
rc=0
if [ "$MODE" = exec-stop ]; then
  (main shutdown --exec-stop) || rc=$?
else
  (main shutdown) || rc=$?
fi
echo "rc=$rc"
[ ! -f "$T/log" ] || cat "$T/log"
"""
    out = _ok(_desktop(body, mode, str(guest_stop_rc))).splitlines()
    assert out[0] == "UNIT=ok", out
    if mode == "exec-stop":
        assert out[1] == "rc=0", out
        if guest_stop_rc != 0:
            assert any(f"guest_stop exited {guest_stop_rc}" in ln and "Restart=on-failure" in ln for ln in out[2:]), out
        else:
            assert out[2:] == [], out
    else:
        assert out[1] == f"rc={guest_stop_rc}", out


@needs_flock
def test_start_guest_wait_derives_from_unit_restart_sec_and_covers_two_retries():
    # start_guest_wait derives 2*RestartSec + margin from cashpilot-vm.service
    # (never a second hardcoded constant), so Start survives two RestartSec
    # gate retries before QEMU comes up. A net unit that is not up yet adds the
    # 80 s it may wait for the guard lock: the guest's unit starts after it.
    body = r"""
mkdir -p "$UNIT_DIR"
units_write
NET=active
systemctl() { case "$*" in *"-p ActiveState"*cashpilot-vm-net.service) echo "$NET" ;; esac; }
rsec=$(sed -n 's/^RestartSec=\([0-9][0-9]*\)$/\1/p' "$UNIT_DIR/cashpilot-vm.service")
w1=$(start_guest_wait)
echo "DEFAULT rsec=$rsec wait=$w1"
sed -i.bak 's/^RestartSec=.*/RestartSec=35/' "$UNIT_DIR/cashpilot-vm.service"
w2=$(start_guest_wait)
echo "CUSTOM wait=$w2"
for NET in inactive activating ""; do echo "NET_DOWN wait=$(start_guest_wait)"; done
NET=active
sed -i.bak "s/^RestartSec=.*/RestartSec=$rsec/" "$UNIT_DIR/cashpilot-vm.service"
write_status() { :; }
guard_pass() { echo guard_pass >>"$T/calls"; }
echo 0 >"$T/ticks"
sleep() {
  local n; n=$(cat "$T/ticks")
  echo $((n + 1)) >"$T/ticks"
}
guest_confirmed_running() {
  local n; n=$(cat "$T/ticks")
  [ "$n" -ge $((rsec * 2 + 2)) ]
}
rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc ticks=$(cat "$T/ticks")"
cat "$T/calls"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out[0] == "DEFAULT rsec=20 wait=55", out
    assert out[1] == "CUSTOM wait=85", out
    assert out[2:5] == ["NET_DOWN wait=165"] * 3, out
    assert out[5] == "rc=0 ticks=42", out
    assert "guard_pass" in out, out


@needs_flock
@pytest.mark.parametrize("case", ["restore-ok", "restore-fails"])
def test_fence_rewrite_keeps_rules_and_golden_on_same_revision_after_rules_commit_failure(case):
    # Finding 4922452621 (Major): if committing fence.rules fails after
    # fence.golden was committed, rollback must restore the previous golden (or
    # mark the publish incomplete so the next pass re-renders) so a return to
    # the old inputs never traps drift repair against a mismatched golden.
    body = r"""
CASE=$1
mkdir -p "$STATE" "$RUN_DIR"
printf '%s\n' "OLD_RULES" >"$STATE/fence.rules"
printf '%s\n' "BASE" "OLD_FILTER" >"$STATE/fence.golden"
echo 0 >"$RUN_DIR/cut.count"
echo 1 >"$RUN_DIR/gen"
echo "OLD_RULES" >"$T/live_rules"
echo "NEW_RULES" >"$T/desired_rules"
echo 1 >"$T/fail_rules_mv"
[ "$CASE" = restore-fails ] && echo 1 >"$T/fail_golden_restore" || echo 0 >"$T/fail_golden_restore"
touch "$T/down"
guard_desired() { :; }
ns_ready() { return 0; }
guest_in_ns() { return 0; }
path_inputs() { echo "p"; }
status_path_json() { echo '{"iface":"eth0"}'; }
path_json_ok() { return 0; }
host_rules_ensure() { return 0; }
net_conflict() { echo ""; }
net_up() { return 0; }
guard_earners() { return 0; }
guard_guest_internet() { return 0; }
guard_pass_current() { return 0; }
write_guard_state() { :; }
write_status() { :; }
guest_restart_if_wanted() { :; }
guard_fail() { echo "FAIL:$*" >>"$T/log"; }
guard_cut() { touch "$T/down"; }
guard_cut_published() { :; }
record_cut() { :; }
link_cut() { touch "$T/down"; }
tap_state() { [ -e "$T/down" ] && echo down || echo up; }
tap_up() { [ ! -e "$T/down" ]; }
guard_raise() { rm -f "$T/down"; return 0; }
render_ns_rules() { cat "$T/desired_rules"; }
apply_ns_rules() { cat "$1" >"$T/live_rules"; }
ns_base() { echo "BASE"; }
ns_base_ok() { return 0; }
ns_filter_matches() {
  if [ "$1" = "OLD_RULES" ]; then echo "OLD_FILTER"; else echo "NEW_FILTER"; fi
}
ns_fingerprint() {
  if [ "$(cat "$T/live_rules")" = "OLD_RULES" ]; then
    printf '%s\n' "BASE" "OLD_FILTER"
  else
    printf '%s\n' "BASE" "NEW_FILTER"
  fi
}
mv() {
  case "$*" in
    *"$STATE/fence.rules")
      if [ "$(cat "$T/fail_rules_mv")" = 1 ]; then return 1; fi ;;
    *"$STATE/fence.golden")
      if [ "$(cat "$T/fail_golden_restore")" = 1 ] && [[ "$*" == *fence.golden.prev* ]]; then
        return 1
      fi ;;
  esac
  command mv "$@"
}
rc1=0; guard_check || rc1=$?
echo "rc1=$rc1 tap1=$(tap_state)"
# Network returns to OLD_RULES and write failure clears.
echo 0 >"$T/fail_rules_mv"
echo 0 >"$T/fail_golden_restore"
echo "OLD_RULES" >"$T/desired_rules"
rc2=0; guard_check || rc2=$?
echo "rc2=$rc2 tap2=$(tap_state)"
echo "rules=$(cat "$STATE/fence.rules" 2>/dev/null || echo MISSING)"
echo "golden=$(tr '\n' '/' <"$STATE/fence.golden" 2>/dev/null || echo MISSING)"
"""
    out = _ok(_desktop(body, case)).splitlines()
    assert out[0] == "rc1=1 tap1=down", out
    assert out[1] == "rc2=0 tap2=up", out
    assert out[2] == "rules=OLD_RULES", out
    assert out[3] == "golden=BASE/OLD_FILTER/", out


def test_unraid_boot_restores_previous_hooks_and_publishes_start_hook_last():
    # Finding 4922452635 (Major): start hook (disks_mounted) is published only
    # after stop hook (unmounting_disks) and cron are in place, and a commit
    # failure restores pre-existing hook/cron contents instead of leaving
    # partial state.
    body = r"""
CONF_DIR=$T/conf; mkdir -p "$CONF_DIR"; printf '#!/bin/bash\n' >"$CONF_DIR/cashpilot-vm"
UNRAID_EVENT_DIR=$T/emhttp/event
UNRAID_CRON=$T/cron/cashpilot-vm.cron
mkdir -p "$UNRAID_EVENT_DIR/disks_mounted" "$UNRAID_EVENT_DIR/unmounting_disks" "$T/cron"
printf 'OLD_MOUNT\n' >"$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm"
printf 'OLD_UNMOUNT\n' >"$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm"
printf 'OLD_CRON\n' >"$UNRAID_CRON"
update_cron() { return 0; }
mv() {
  case "$*" in *disks_mounted/cashpilot-vm) return 1 ;; esac
  command mv "$@"
}
rc=0; (unraid_boot) 2>"$T/err" || rc=$?
echo "fail_rc=$rc"
echo "mount=$(cat "$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm")"
echo "unmount=$(cat "$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm")"
echo "cron=$(cat "$UNRAID_CRON")"
unset -f mv
mv() {
  for a in "$@"; do last=$a; done
  echo "COMMIT:${last##$T/}" >>"$T/order"
  command mv "$@"
}
rc2=0; (unraid_boot) 2>"$T/err2" || rc2=$?
echo "ok_rc=$rc2"
cat "$T/order"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out[:5] == [
        "fail_rc=1",
        "mount=OLD_MOUNT",
        "unmount=OLD_UNMOUNT",
        "cron=OLD_CRON",
        "ok_rc=0",
    ], out
    commits = [ln for ln in out[5:] if ln.startswith("COMMIT:")]
    assert commits == [
        "COMMIT:emhttp/event/unmounting_disks/cashpilot-vm",
        "COMMIT:cron/cashpilot-vm.cron",
        "COMMIT:emhttp/event/disks_mounted/cashpilot-vm",
    ], commits


@needs_flock
@pytest.mark.parametrize("source", ["systemctl-show", "dropin-file"])
def test_start_guest_wait_uses_systemd_effective_restart_sec_including_dropins(source):
    # Finding 4922452646 (Major): start_guest_wait must use systemd's effective
    # RestartSec (including drop-ins), not only the generated unit file value.
    body = r"""
SOURCE=$1
mkdir -p "$UNIT_DIR"
units_write
if [ "$SOURCE" = systemctl-show ]; then
  systemctl() {
    case "$*" in
      *cashpilot-vm-net.service) echo "active" ;;
      *"-p LoadState"*) echo "loaded" ;;
      *"-p RestartUSec"*) echo "1min" ;;
      *) return 0 ;;
    esac
  }
else
  mkdir -p "$UNIT_DIR/cashpilot-vm.service.d"
  printf '[Service]\nRestartSec=60s\n' >"$UNIT_DIR/cashpilot-vm.service.d/override.conf"
  systemctl() { case "$*" in *cashpilot-vm-net.service) echo active ;; esac; }
fi
w=$(start_guest_wait)
echo "WAIT=$w"
write_status() { :; }
guard_pass() { echo guard_pass >>"$T/calls"; }
echo 0 >"$T/ticks"
sleep() {
  local n; n=$(cat "$T/ticks")
  echo $((n + 1)) >"$T/ticks"
}
# First retry occurs at tick 62 (past the generated unit's 55s wait, within 135s).
guest_confirmed_running() {
  local n; n=$(cat "$T/ticks")
  [ "$n" -ge 62 ]
}
rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc ticks=$(cat "$T/ticks")"
cat "$T/calls" 2>/dev/null || true
"""
    out = _ok(_desktop(body, source)).splitlines()
    assert out[0] == "WAIT=135", out
    assert out[1] == "rc=0 ticks=62", out
    assert "guard_pass" in out, out


@needs_flock
def test_older_start_does_not_roll_back_newer_start():
    # Finding 4922452662 (Major): desktop_start serializes Starts with an
    # exclusive flock on $RUN_DIR/start.lock (fail-fast). While Start A is
    # running, Start B refuses immediately without enabling the unit, so A's
    # rollback can never undo a newer Start; an expired A still rolls back its
    # own state, after which B can run.
    body = r"""
START_GUEST_WAIT=1
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
write_status() { :; }
guard_pass() { :; }
guest_confirmed_running() { return 1; }
guest_pid() { return 1; }
guest_qemu_pids() { return 0; }
systemctl() {
  case "$1" in
    show) echo inactive; return 0 ;;
    *) echo "systemctl $*" >>"$T/sys"; return 0 ;;
  esac
}
sleep() {
  if [ ! -e "$T/tried_b" ]; then
    touch "$T/tried_b"
    rc_b=0
    (desktop_start) >/dev/null 2>"$T/err_b" || rc_b=$?
    echo "b_rc=$rc_b" >"$T/b_res"
  fi
}
rc_a=0; (desktop_start) >/dev/null 2>"$T/err_a" || rc_a=$?
echo "a_rc=$rc_a"
cat "$T/b_res"
grep -q "already running" "$T/err_b" && echo "B_REFUSED=yes" || echo "B_REFUSED=no"
[ -e "$STATE/stopped" ] && echo "STATE_STOP=present" || echo "STATE_STOP=absent"
[ -e "$RUN_DIR/stopped" ] && echo "RUN_STOP=present" || echo "RUN_STOP=absent"
echo "ENABLE_COUNT=$(grep -c '^systemctl enable' "$T/sys" || true)"
echo "DISABLE_COUNT=$(grep -c '^systemctl disable' "$T/sys" || true)"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == [
        "a_rc=1",
        "b_rc=1",
        "B_REFUSED=yes",
        "STATE_STOP=present",
        "RUN_STOP=present",
        "ENABLE_COUNT=1",
        "DISABLE_COUNT=1",
    ], out


@needs_flock
@pytest.mark.parametrize("case", ["stopped-restore-ok", "stopped-restore-fails", "already-running"])
def test_desktop_start_restores_and_verifies_prior_unit_state_without_stop_marker(case):
    # Finding 4922452671 (Major): when a leak-held VM was stopped via
    # `systemctl stop` (no Stop markers), Start rollback must stop and verify
    # the unit before claiming restoration, while preserving an already-running
    # guest.
    body = r"""
CASE=$1
START_GUEST_WAIT=1
echo 3 >"$RUN_DIR/gen"
: >"$STATE/leak"; : >"$RUN_DIR/leak"
rm -f "$STATE/stopped" "$RUN_DIR/stopped"
if [ "$CASE" = already-running ]; then
  echo active >"$T/unit_active"
  echo 1 >"$T/guest_up"
else
  echo inactive >"$T/unit_active"
  echo 0 >"$T/guest_up"
fi
write_status() { :; }
guard_pass() { echo guard_pass >>"$T/calls"; }
sleep() { :; }
guest_confirmed_running() { [ "$(cat "$T/guest_up")" = 1 ]; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p ActiveState"*) cat "$T/unit_active" ;;
        *"-p UnitFileState"*) echo enabled ;;
      esac
      return 0 ;;
    enable)
      echo "systemctl enable" >>"$T/calls"
      echo active >"$T/unit_active"
      echo 1 >"$T/guest_up"
      return 0 ;;
    stop | disable)
      echo "systemctl $1" >>"$T/calls"
      if [ "$CASE" = stopped-restore-ok ]; then
        echo inactive >"$T/unit_active"
        echo 0 >"$T/guest_up"
        return 0
      fi
      return 1 ;;
  esac
}
# Fail leak_unhold in Phase 3 after Start brought QEMU up.
rm() { [ "$*" != "-f $STATE/leak" ] || return 1; command rm "$@"; }
rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
echo "UNIT_ACTIVE=$(cat "$T/unit_active")"
echo "GUEST_UP=$(cat "$T/guest_up")"
echo "CALLS=$(tr '\n' ',' <"$T/calls")"
cat "$T/err"
"""
    out = _ok(_desktop(body, case)).splitlines()
    err = "\n".join(out[4:])
    assert out[0] == "rc=1", out
    if case == "stopped-restore-ok":
        assert out[1] == "UNIT_ACTIVE=inactive", out
        assert out[2] == "GUEST_UP=0", out
        assert "systemctl stop" in out[3], out
        assert "the prior state was restored" in err, err
    elif case == "stopped-restore-fails":
        assert out[1] == "UNIT_ACTIVE=active", out
        assert out[2] == "GUEST_UP=1", out
        assert "systemctl stop" in out[3], out
        assert "restored" not in err, err
    else:
        assert out[1] == "UNIT_ACTIVE=active", out
        assert out[2] == "GUEST_UP=1", out
        assert "systemctl stop" not in out[3] and "systemctl disable" not in out[3], out


@needs_flock
def test_undo_handles_guest_stop_indeterminate_status_and_reaches_fence_gate_and_json_report():
    # Outside-diff Major (~5798): when pgrep returns 2 and /proc is unreadable,
    # guest_stop returns 2. Under set -e, Undo must capture guest_stop's status
    # and still reach the fence gate and emit its JSON report without claiming
    # the guest was removed or dropping the fence.
    body = r"""
set -e
mkdir -p "$STATE" "$RUN_DIR" "$(dirname "$CONF")"
touch "$CONF"
echo "DESKTOP=1" >"$CONF"
echo "NET_BASE=10.213.0" >>"$CONF"
echo "STATE=$STATE" >>"$CONF"
need_root() { :; }
units_present() { :; }
svc_remove() { :; }
nsx() { return 0; }
pgrep() { return 2; }
PROC_DIR="$T/no-such-proc"
host_rules_remove() { echo "HOST_RULES_REMOVED" >>"$T/fence_dropped"; }
ip() {
  if [ "${1:-}" = netns ] && [ "${2:-}" = del ]; then
    echo "NETNS_DELETED" >>"$T/fence_dropped"
  fi
  return 0
}
leftovers() { echo "network namespace $NS"; }
set +e
(set -e; cmd_remove --yes --json) >"$T/out" 2>"$T/err"
rc=$?
set -e
echo "rc=$rc"
[ -e "$T/fence_dropped" ] && echo "FENCE=dropped" || echo "FENCE=kept"
cat "$T/out"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out[0] == "rc=1", out
    assert out[1] == "FENCE=kept", out
    json_lines = [ln for ln in out[2:] if ln.startswith("{")]
    assert json_lines, out
    payload = json.loads(json_lines[0])
    assert "the guest" not in payload["removed"], payload
    assert any("the guest" in item for item in payload["left"]), payload


@pytest.mark.parametrize("mode", ["unraid", "systemd-fallback"])
@pytest.mark.parametrize("stop_rc", [1, 2])
def test_install_failed_deletes_seed_img_when_guest_stop_returns_nonzero(mode, stop_rc):
    # Outside-diff Major (~4529) + r7 item 4: install_failed runs under set -e
    # and must delete seed.img (which holds the plaintext fleet key) FIRST,
    # before calling guest_stop, even when guest_stop returns 1 or 2, on both
    # Unraid and systemd fallback paths.
    body = r"""
set -e
MODE=$1; S_RC=$2
mkdir -p "$STATE"
mkdir -p "$RUN_DIR.seed"
echo "plaintext-fleet-key" >"$RUN_DIR.seed/seed.img"
desired_set_locked() { return 0; }
if [ "$MODE" = unraid ]; then
  is_unraid() { return 0; }
else
  is_unraid() { return 1; }
  systemctl() { return 1; }
fi
guest_stop() {
  [ -e "$RUN_DIR.seed/seed.img" ] && echo "SEED_AT_STOP=present" >>"$T/order" || echo "SEED_AT_STOP=deleted" >>"$T/order"
  return "$S_RC"
}
set +e
(set -e; install_failed) >"$T/out" 2>"$T/err"
rc=$?
set -e
echo "rc=$rc"
[ -e "$RUN_DIR.seed/seed.img" ] && echo "SEED=kept" || echo "SEED=deleted"
cat "$T/order"
cat "$T/out"
cat "$T/err"
"""
    out = _ok(_desktop(body, mode, str(stop_rc))).splitlines()
    assert out[0] == "rc=0", out
    assert out[1] == "SEED=deleted", out
    assert out[2] == "SEED_AT_STOP=deleted", out
    combined = "\n".join(out[3:])
    assert "The guest is stopped" not in combined, combined
    assert f"exit {stop_rc}" in combined, combined
    assert "first-boot disk" in combined and "deleted" in combined, combined


def test_guest_proc_scan_fails_closed_on_unreadable_live_cmdline():
    # Finding 4922452615 (Minor): _guest_proc_scan must return 2 when a live
    # /proc/<pid> entry's cmdline cannot be opened, and skip vanished entries.
    body = r"""
PROC_DIR="$T/proc"
mkdir -p "$PROC_DIR/$BASHPID" "$PROC_DIR/999999"
printf 'bash\0' >"$PROC_DIR/$BASHPID/cmdline"
printf 'Uid:\t0\t0\t0\t0\n' >"$PROC_DIR/$BASHPID/status"
ln -s /nonexistent-cmdline-target "$PROC_DIR/999999/cmdline"
rc=0
_guest_proc_scan >/dev/null 2>&1 || rc=$?
echo "unreadable_rc=$rc"
rm -rf "$PROC_DIR/999999"
rc2=0
_guest_proc_scan >/dev/null 2>&1 || rc2=$?
echo "clean_rc=$rc2"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == ["unreadable_rc=2", "clean_rc=1"], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_stand_in_and_watcher_propagate_readiness_failure():
    # Finding 4922452679 (Minor): stand_in and watcher must propagate a failed
    # wait_stand_in without publishing the PID, and kill the unready child.
    body = (
        'trap \'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"\' EXIT\n'
        + _STAND_IN_QEMU
        + r"""
wait_stand_in() { return 1; }
rc1=0; out1=$(stand_in) || rc1=$?
rc2=0; out2=$(watcher) || rc2=$?
echo "stand_in rc=$rc1 out=$out1"
echo "watcher rc=$rc2 out=$out2"
pids=()
while IFS= read -r q; do
  [ -n "$q" ] && pids+=("$q")
done <"$T/stand-ins"
echo "recorded=${#pids[@]}"
alive=0
for q in "${pids[@]}"; do
  for ((i = 0; i < 50; i++)); do
    builtin kill -0 "$q" 2>/dev/null || break
    command sleep 0.02
  done
  if builtin kill -0 "$q" 2>/dev/null; then
    alive=$((alive + 1))
  fi
done
echo "alive_before_trap=$alive"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out == [
        "stand_in rc=1 out=",
        "watcher rc=1 out=",
        "recorded=2",
        "alive_before_trap=0",
    ], out


@needs_flock
@pytest.mark.parametrize("case", ["rm-hold-fails", "mid-run-abort"])
def test_astra1_red_verify_exit_trap_repairs_even_when_hold_unlink_fails(case):
    # Astra 1 (P0): if unlinking $RUN_DIR/hold fails under set -e during red
    # verify (or an earlier step aborts into the EXIT trap), the trap must cut
    # the guest and run guard_pass as the verified hold owner without aborting
    # on a repeated fallible rm -f.
    body = r"""
CASE=$1
mkdir -p "$STATE" "$RUN_DIR" "$(dirname "$CONF")"
touch "$CONF"
echo "GOLDEN" >"$STATE/fence.golden"
need_root() { :; }
load_conf() { :; }
guest_pid() { echo 12345; return 0; }
tap_up() { return 0; }
verify_lock() { GUARD_LOCKED=1; }
proof_lock_verify() { :; }
gen_bump() { return 0; }
write_guard_state() { :; }
write_status() { :; }
ns_fingerprint() { echo "GOLDEN"; }
red_rule_gone() { echo "POST_REPAIR_CHECK" >>"$T/events"; return 0; }
nsx() {
  if [ "${1:-}" = ip ] && [ "${2:-}" = link ] && [ "${5:-}" = down ]; then
    echo "TAP_DOWN" >>"$T/events"
  fi
  return 0
}
iptables() {
  if [ "$CASE" = mid-run-abort ] && [[ "$*" == *CPVM-IN* ]]; then
    return 1
  fi
  return 0
}
link_cut() { echo "LINK_CUT" >>"$T/events"; return 0; }
selftest_once() {
  if [ "${SELFTEST_HOLD_LEAK:-0}" = 1 ]; then
    echo "GREEN_PROBE" >>"$T/events"
  fi
  SELFTEST_LIVE=1; SELFTEST_ANSWERED=1; return 0
}
units_refresh() { return 0; }
net_events_read() { echo "ev 1"; }
gen_read() { echo "1"; }
guard_check() { echo "GUARD_REPAIRED" >>"$T/events"; return 0; }
rm() {
  case "$*" in *"$RUN_DIR/hold"*) return 1 ;; esac
  command rm "$@"
}
set +e
(set -e; cmd_verify --prove-red) >/dev/null 2>"$T/err"
rc=$?
set -e
echo "rc=$rc"
cat "$T/events" 2>/dev/null || true
"""
    out = _ok(_desktop(body, case)).splitlines()
    assert "GUARD_REPAIRED" in out, out
    if case == "mid-run-abort":
        assert "TAP_DOWN" in out and "LINK_CUT" in out, out
        assert "POST_REPAIR_CHECK" not in out and "GREEN_PROBE" not in out, out
    else:
        assert "POST_REPAIR_CHECK" in out, out
        assert "TAP_DOWN" not in out and "LINK_CUT" not in out, out


@needs_flock
@pytest.mark.parametrize(
    "case",
    [
        "active-disabled-preserved",
        "indeterminate-not-absent",
    ],
)
def test_astra2_start_rollback_runtime_vs_enable_and_indeterminate(case):
    # Astra 2 (P1): Start rollback must (a) not stop an active disabled VM, and
    # (b) not certify stopped on indeterminate PID/scan or empty ActiveState.
    body = r"""
CASE=$1
START_GUEST_WAIT=1
echo 3 >"$RUN_DIR/gen"
write_status() { :; }
guard_pass() { :; }
sleep() { :; }
case "$CASE" in
  active-disabled-preserved)
    : >"$STATE/leak"; : >"$RUN_DIR/leak"
    echo active >"$T/active"
    guest_confirmed_running() { return 0; }
    systemctl() {
      case "$1" in
        show)
          case "$*" in
            *"-p ActiveState"*) cat "$T/active" ;;
            *"-p UnitFileState"*) echo disabled ;;
          esac
          return 0 ;;
        *) echo "systemctl $*" >>"$T/sys"; return 0 ;;
      esac
    }
    rm() { [ "$*" != "-f $STATE/leak" ] || return 1; command rm "$@"; }
    rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
    echo "rc=$rc"
    grep -q "disable -q --now" "$T/sys" && echo "STOPPED_ACTIVE=yes" || echo "STOPPED_ACTIVE=no"
    grep -q "systemctl disable -q cashpilot-vm.service" "$T/sys" && echo "DISABLED_BOOT=yes" || echo "DISABLED_BOOT=no"
    ;;
  indeterminate-not-absent)
    : >"$STATE/stopped"; : >"$RUN_DIR/stopped"
    guest_pid() { return 2; }
    guest_qemu_pids() { return 2; }
    guest_confirmed_running() { return 1; }
    systemctl() {
      case "$1" in
        show) echo inactive; return 0 ;;
        *) return 0 ;;
      esac
    }
    rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
    echo "rc=$rc"
    grep -q "the prior state was restored" "$T/err" && echo "CLAIMED_RESTORED=yes" || echo "CLAIMED_RESTORED=no"
    ;;
esac
"""
    out = _ok(_desktop(body, case)).splitlines()
    if case == "active-disabled-preserved":
        assert out == ["rc=1", "STOPPED_ACTIVE=no", "DISABLED_BOOT=yes"], out
    else:
        assert out == ["rc=1", "CLAIMED_RESTORED=no"], out


@pytest.mark.parametrize("case", ["sort-fails-live-pid", "cmdline-dir-read-error", "unraid-restart-indeterminate-pid"])
def test_astra3_process_evidence_guest_stop_cmdline_io_and_unraid_restart(case):
    # Astra 3 (P1): (a) guest_stop must not drop PIDs if sort fails,
    # (b) _guest_proc_scan must treat read(2) errors on an opened cmdline
    # (e.g. directory) as status 2 rather than EOF, and
    # (c) guest_restart_if_wanted must not launch a replacement VM when
    # guest_pid returns 2 (indeterminate) and guest_qemu_pids is empty.
    body = r"""
CASE=$1
case "$CASE" in
  sort-fails-live-pid)
    guest_pid() { return 1; }
    guest_qemu_pids() { echo 424242; return 0; }
    proc_id() { echo "424242 99999"; return 0; }
    pids_gone() { return 1; }
    guest_proc_state() { return 0; }
    kill() { echo "KILL $*" >>"$T/kills"; return 0; }
    sleep() { :; }
    sort() { return 1; }
    rc=0; guest_stop || rc=$?
    echo "rc=$rc"
    [ -s "$T/kills" ] && echo "SIGNALLED=yes" || echo "SIGNALLED=no"
    ;;
  cmdline-dir-read-error)
    PROC_DIR="$T/proc"
    mkdir -p "$PROC_DIR/$BASHPID" "$PROC_DIR/999998/cmdline"
    printf 'bash\0' >"$PROC_DIR/$BASHPID/cmdline"
    printf 'Uid:\t0\t0\t0\t0\n' >"$PROC_DIR/$BASHPID/status"
    rc=0; _guest_proc_scan >/dev/null 2>&1 || rc=$?
    echo "rc=$rc"
    ;;
  unraid-restart-indeterminate-pid)
    is_unraid() { return 0; }
    desired_read() { echo up; }
    link_lock() { LINK_LOCKED=1; return 0; }
    link_unlock() { LINK_LOCKED=0; return 0; }
    guest_pid() { return 2; }
    guest_qemu_pids() { return 0; }
    guest_run() { echo "LAUNCHED" >>"$T/launched"; return 0; }
    guest_restart_if_wanted
    [ -e "$T/launched" ] && echo "LAUNCHED=yes" || echo "LAUNCHED=no"
    ;;
esac
"""
    out = _ok(_desktop(body, case)).splitlines()
    if case == "sort-fails-live-pid":
        assert out == ["rc=1", "SIGNALLED=yes"], out
    elif case == "cmdline-dir-read-error":
        assert out == ["rc=2"], out
    else:
        assert out == ["LAUNCHED=no"], out


@needs_flock
def test_astra4_failed_fence_prepare_preserves_inherited_publishing_marker():
    # Astra 4 (P1): a recovery pass that fails during _fence_rewrite_prepare
    # must NOT delete an inherited $STATE/fence.publishing marker left by an
    # earlier crash.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR"
echo "OLD_RULES" >"$STATE/fence.rules"
echo "DIRTY_GOLDEN" >"$STATE/fence.golden"
: >"$STATE/fence.publishing"
apply_ns_rules() { return 1; }
link_lock 10
_FR_DESIRED="OLD_RULES"
rc=0
state_transition --locked _fence_rewrite_prepare _fence_rewrite_commit _fence_rewrite_release _fence_rewrite_rollback || rc=$?
link_unlock
echo "rc=$rc"
[ -e "$STATE/fence.publishing" ] && echo "MARKER=kept" || echo "MARKER=deleted"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == ["rc=1", "MARKER=kept"], out


def test_astra5_unraid_boot_update_cron_failure_restores_previous_hooks_and_hides_start_hook():
    # Astra 5 (P1): if update_cron fails during unraid_boot, backups must still
    # exist so previous hooks/cron are restored and no newly published start
    # hook is left executable.
    body = r"""
CONF_DIR=$T/conf; mkdir -p "$CONF_DIR"; printf '#!/bin/bash\n' >"$CONF_DIR/cashpilot-vm"
UNRAID_EVENT_DIR=$T/emhttp/event
UNRAID_CRON=$T/cron/cashpilot-vm.cron
mkdir -p "$UNRAID_EVENT_DIR/disks_mounted" "$UNRAID_EVENT_DIR/unmounting_disks" "$T/cron"
printf 'OLD_MOUNT\n' >"$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm"
printf 'OLD_UNMOUNT\n' >"$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm"
printf 'OLD_CRON\n' >"$UNRAID_CRON"
update_cron() { return 1; }
rc=0; (unraid_boot) 2>"$T/err" || rc=$?
echo "rc=$rc"
echo "mount=$(cat "$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm")"
echo "unmount=$(cat "$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm")"
echo "cron=$(cat "$UNRAID_CRON")"
left_stage=$(find "$T" -name '*.new' 2>/dev/null | wc -l | tr -d ' ')
echo "stage_left=$left_stage"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == [
        "rc=1",
        "mount=OLD_MOUNT",
        "unmount=OLD_UNMOUNT",
        "cron=OLD_CRON",
        "stage_left=0",
    ], out


@needs_flock
def test_r8_start_killed_with_sigkill_frees_start_lock_for_next_start():
    # Round 8: a Start killed with SIGKILL partway through Phase 2 has its
    # kernel flock on $RUN_DIR/start.lock released immediately, so a second
    # Start acquires the lock, samples live state, and finishes cleanly.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
echo inactive >"$T/active"
echo disabled >"$T/ufile"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }
guard_pass() { echo guard_pass >>"$T/calls"; }
guest_pid() { return 1; }
guest_qemu_pids() { return 0; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p ActiveState"*) cat "$T/active" ;;
        *"-p UnitFileState"*) cat "$T/ufile" ;;
      esac
      return 0 ;;
    enable)
      echo activating >"$T/active"
      echo enabled >"$T/ufile"
      return 0 ;;
    *) return 0 ;;
  esac
}
STUB
child '
START_GUEST_WAIT=60
guest_confirmed_running() { return 1; }
sleep() {
  if [ ! -e "$T/in_phase2" ]; then
    touch "$T/in_phase2"
    echo "in_phase2 $$" >"$T/main.fifo"
  fi
  read -r -t 30 _ <"$T/a.fifo" || true
}
desktop_start
' >/dev/null 2>"$T/err_a" &
PA=$!
read -r -t 30 msg child_pid <&4; echo "$msg"
flock -n "$RUN_DIR/start.lock" true && echo "LOCK_WHILE_ALIVE=free" || echo "LOCK_WHILE_ALIVE=held"
kill -9 "$child_pid" "$PA" 2>/dev/null || true
wait "$PA" 2>/dev/null || true
flock -n "$RUN_DIR/start.lock" true && echo "LOCK_AFTER_KILL=free" || echo "LOCK_AFTER_KILL=held"
# Second Start acquires start.lock, samples live state, and succeeds once QEMU is up.
rc_b=0
child '
START_GUEST_WAIT=1
guest_confirmed_running() { return 0; }
sleep() { :; }
desktop_start
' >/dev/null 2>"$T/err_b" || rc_b=$?
echo "rc_b=$rc_b"
grep -cx guard_pass "$T/calls" || true
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == ["in_phase2", "LOCK_WHILE_ALIVE=held", "LOCK_AFTER_KILL=free", "rc_b=0", "1"], out


@needs_flock
def test_r8_overlapping_start_refuses_while_first_holds_start_lock():
    # Round 8: two Starts overlap in separate processes. Start B fails fast
    # with "a Start is already running" without touching markers or systemd,
    # and Start A finishes its own rollback without blaming Stop.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
echo inactive >"$T/active"
echo disabled >"$T/ufile"
cat >>"$T/stubs.sh" <<'STUB'
warn() { printf 'cashpilot-vm: %s\n' "$*" >&2; }
write_status() { :; }
guard_pass() { :; }
guest_confirmed_running() { return 1; }
guest_pid() { return 1; }
guest_qemu_pids() { return 0; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p ActiveState"*) cat "$T/active" ;;
        *"-p UnitFileState"*) cat "$T/ufile" ;;
      esac
      return 0 ;;
    enable)
      echo "enable" >>"$T/sys"
      echo activating >"$T/active"
      echo enabled >"$T/ufile"
      return 0 ;;
    disable)
      echo "disable" >>"$T/sys"
      echo inactive >"$T/active"
      echo disabled >"$T/ufile"
      return 0 ;;
    *) return 0 ;;
  esac
}
STUB
child '
START_GUEST_WAIT=1
sleep() {
  if [ ! -e "$T/p2" ]; then
    touch "$T/p2"
    echo in_phase2 >"$T/main.fifo"
    read -r -t 30 _ <"$T/a.fifo" || true
  fi
}
desktop_start
' >/dev/null 2>"$T/err_a" &
PA=$!
read -r -t 30 msg <&4; echo "$msg"
rc_b=0
child 'START_GUEST_WAIT=1; sleep() { :; }; desktop_start' >/dev/null 2>"$T/err_b" || rc_b=$?
echo "rc_b=$rc_b"
grep -q "a Start is already running" "$T/err_b" && echo "B_MSG=already-running" || echo "B_MSG=other"
echo go >&5
rc_a=0; wait "$PA" || rc_a=$?
echo "rc_a=$rc_a"
grep -q "superseded by Stop" "$T/err_a" && echo "A_BLAMED_STOP=yes" || echo "A_BLAMED_STOP=no"
echo "ENABLES=$(grep -cx enable "$T/sys" || true)"
echo "DISABLES=$(grep -cx disable "$T/sys" || true)"
[ -e "$STATE/stopped" ] && echo "STATE_STOP=present" || echo "STATE_STOP=absent"
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == [
        "in_phase2",
        "rc_b=1",
        "B_MSG=already-running",
        "rc_a=1",
        "A_BLAMED_STOP=no",
        "ENABLES=1",
        "DISABLES=1",
        "STATE_STOP=present",
    ], out


@needs_flock
def test_r8_start_body_keeps_set_e_so_a_failed_proof_lock_open_aborts_honestly():
    # The Start body is called plainly, not on the left of ||, so set -e still
    # applies inside it. When the proof lock cannot be opened (here it is a
    # directory), Start must stop at that line, not go on to report a proof
    # that "still runs after N s".
    body = r"""
mkdir -p "$STATE" "$RUN_DIR" "$RUN_DIR/proof.lock"
cat >>"$T/stubs.sh" <<'STUB'
warn() { printf 'cashpilot-vm: %s\n' "$*" >&2; }
write_status() { :; }
guard_pass() { :; }
leak_held() { return 0; }
STUB
rc=0
child 'START_PROOF_WAIT=1; START_GUEST_WAIT=1; sleep() { :; }; desktop_start' >/dev/null 2>"$T/err" || rc=$?
[ "$rc" -ne 0 ] && echo "RC=nonzero" || echo "RC=0"
grep -q "still runs after" "$T/err" && echo "FALSE_PROOF_MSG=yes" || echo "FALSE_PROOF_MSG=no"
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == ["RC=nonzero", "FALSE_PROOF_MSG=no"], out


@needs_flock
def test_r8_stop_during_start_still_supersedes_without_blocking_on_start_lock():
    # Round 8: desktop_stop does not take start.lock, so a Stop while Start A
    # is in Phase 2 runs immediately, writes Stop markers and disables the unit,
    # and Start A exits as superseded by Stop without touching Stop's state.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR"
cat >>"$T/stubs.sh" <<'STUB'
warn() { printf 'cashpilot-vm: %s\n' "$*" >&2; }
write_status() { :; }
guard_pass() { :; }
link_cut() { :; }
nsx() { :; }
guest_confirmed_running() { return 1; }
guest_pid() { return 1; }
guest_qemu_pids() { return 0; }
systemctl() {
  case "$1" in
    show) echo inactive; return 0 ;;
    *) echo "systemctl $1" >>"$T/sys"; return 0 ;;
  esac
}
STUB
child '
START_GUEST_WAIT=5
sleep() {
  if [ ! -e "$T/p2" ]; then
    touch "$T/p2"
    echo in_phase2 >"$T/main.fifo"
    read -r -t 30 _ <"$T/a.fifo" || true
  fi
}
desktop_start
' >/dev/null 2>"$T/err_a" &
PA=$!
read -r -t 30 msg <&4; echo "$msg"
rc_stop=0
child 'desktop_stop' >/dev/null 2>"$T/err_stop" || rc_stop=$?
echo "rc_stop=$rc_stop"
echo go >&5
rc_a=0; wait "$PA" || rc_a=$?
echo "rc_a=$rc_a"
grep -q "superseded by Stop" "$T/err_a" && echo "A_SUPERSEDED=yes" || echo "A_SUPERSEDED=no"
[ -e "$STATE/stopped" ] && echo "STATE_STOP=present" || echo "STATE_STOP=absent"
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == [
        "in_phase2",
        "rc_stop=0",
        "rc_a=1",
        "A_SUPERSEDED=yes",
        "STATE_STOP=present",
    ], out


@needs_flock
@pytest.mark.parametrize("case", ["slow-stop-succeeds", "timeout-after-disable"])
def test_r7_2_stop_verify_waits_for_timeout_stop_and_never_falsely_claims_enabled(case):
    # Round 7 item 2 (Major): stop verification must wait up to TimeoutStopUSec
    # (+ margin) so a 38 s shutdown succeeds, and if it still times out after
    # disable succeeded, the message must never say "remains enabled".
    body = r"""
CASE=$1
START_GUEST_WAIT=1
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
echo 0 >"$T/stop_ticks"
echo 0 >"$T/disabled"
write_status() { :; }
guard_pass() { :; }
guest_confirmed_running() { return 1; }
guest_pid() { return 1; }
guest_qemu_pids() { return 0; }
sleep() {
  if [ "$(cat "$T/disabled")" = 1 ]; then
    local n; n=$(cat "$T/stop_ticks")
    echo $((n + 1)) >"$T/stop_ticks"
  fi
}
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p LoadState"*) echo loaded ;;
        *"-p TimeoutStopUSec"*) echo 45s ;;
        *"-p ActiveState"*)
          if [ "$(cat "$T/disabled")" = 1 ]; then
            local n; n=$(cat "$T/stop_ticks")
            if [ "$CASE" = slow-stop-succeeds ] && [ "$n" -ge 38 ]; then
              echo inactive
            else
              echo deactivating
            fi
          else
            echo inactive
          fi ;;
        *"-p UnitFileState"*) echo disabled ;;
      esac
      return 0 ;;
    disable)
      echo 1 >"$T/disabled"
      return 0 ;;
    *) return 0 ;;
  esac
}
rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc ticks=$(cat "$T/stop_ticks")"
cat "$T/err"
"""
    out = _ok(_desktop(body, case)).splitlines()
    err = "\n".join(out[1:])
    if case == "slow-stop-succeeds":
        assert out[0] == "rc=1 ticks=38", out
        assert "the prior state was restored" in err, err
        assert "remains enabled" not in err, err
    else:
        assert out[0].startswith("rc=1 "), out
        assert "remains enabled" not in err, err
        assert "was disabled" in err, err


def test_r7_6_unraid_boot_keeps_new_file_when_restoring_previous_fails():
    # Round 7 item 6 (Nit): if restoring a pre-existing stop hook or cron fails
    # during rollback, keep the newly published file instead of rm -f so we
    # never leave a start hook without its stop hook or guard schedule.
    body = r"""
CONF_DIR=$T/conf; mkdir -p "$CONF_DIR"; printf '#!/bin/bash\n' >"$CONF_DIR/cashpilot-vm"
UNRAID_EVENT_DIR=$T/emhttp/event
UNRAID_CRON=$T/cron/cashpilot-vm.cron
mkdir -p "$UNRAID_EVENT_DIR/disks_mounted" "$UNRAID_EVENT_DIR/unmounting_disks" "$T/cron"
printf 'OLD_MOUNT\n' >"$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm"
printf 'OLD_UNMOUNT\n' >"$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm"
printf 'OLD_CRON\n' >"$UNRAID_CRON"
update_cron() { return 1; }
# First mv to unmounting_disks succeeds (commit); second mv (restore) fails.
echo 0 >"$T/um_mv"
mv() {
  case "$*" in
    *unmounting_disks/cashpilot-vm)
      local n; n=$(cat "$T/um_mv")
      echo $((n + 1)) >"$T/um_mv"
      if [ "$n" -ge 1 ]; then return 1; fi ;;
  esac
  command mv "$@"
}
rc=0; (unraid_boot) 2>"$T/err" || rc=$?
echo "rc=$rc"
[ -f "$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm" ] && echo "UNMOUNT=present" || echo "UNMOUNT=absent"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == ["rc=1", "UNMOUNT=present"], out


@needs_flock
def test_r6_1_run_daemonize_preserves_existing_guest_uid_and_pidfile_on_svc_uid_change():
    # Finding 4923427029 (Major): run --daemonize must check for an existing
    # guest under the fence lock BEFORE overwriting qemu.uid with the new
    # service UID, preserving the existing guest, its qemu.uid, and qemu.pid.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR" "$(dirname "$CONF")"
touch "$CONF"
echo 1001 >"$RUN_DIR/qemu.uid"
echo 9999 >"$RUN_DIR/qemu.pid"
need_root() { :; }
load_conf() { :; }
qemu_bin() { echo /usr/bin/qemu-system-x86_64; }
ns_ready() { return 0; }
tap_state() { echo down; }
svc_uid() { echo 1002; }
chown() { :; }
qemu_args() { printf '%s\0' -name cashpilot-vm; }
setsid() { echo "SECOND_LAUNCH" >>"$T/events"; return 1; }
guest_qemu_pids() {
  local l=""
  l=$(guest_launch_uid) || return 2
  if [ "$l" = 1001 ]; then
    echo 9999
  fi
  return 0
}
rc=0
(guest_run --daemonize) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
echo "uid=$(cat "$RUN_DIR/qemu.uid" 2>/dev/null || echo missing)"
echo "pid=$(cat "$RUN_DIR/qemu.pid" 2>/dev/null || echo missing)"
grep -q SECOND_LAUNCH "$T/events" 2>/dev/null && echo "LAUNCHED=yes" || echo "LAUNCHED=no"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == ["rc=0", "uid=1001", "pid=9999", "LAUNCHED=no"], out


@needs_flock
@pytest.mark.parametrize("case", ["rollback-ok", "rollback-failed", "superseded-by-stop"])
def test_r6_2_start_phase3_lock_timeout_rolls_back_in_place_and_respects_stop(case):
    # Finding 4923427048 (Major): when Phase 3 link_lock 120 times out, Start
    # still holds start.lock and rolls back in place before returning: restores
    # Stop markers, disables/stops the unit and verifies it stopped, keeps the
    # leak hold, creates no start.pending file, and skips late stop jobs if a
    # Stop superseded Start.
    body = r"""
CASE=$1
mkdir -p "$STATE" "$RUN_DIR" "$(dirname "$CONF")"
touch "$CONF"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
: >"$STATE/leak"; : >"$RUN_DIR/leak"
echo 3 >"$RUN_DIR/gen"
echo 0 >"$T/ll_calls"
echo inactive >"$T/active"
echo disabled >"$T/ufile"
echo 1 >"$T/running"
START_GUEST_WAIT=1
load_conf() { :; }
write_status() { :; }
sleep() { :; }
link_lock() {
  local n; n=$(cat "$T/ll_calls")
  echo $((n + 1)) >"$T/ll_calls"
  if [ "$n" = 1 ]; then
    if [ "$CASE" = superseded-by-stop ]; then
      : >"$STATE/stopped"
    fi
    return 1
  fi
  LINK_LOCKED=1
  return 0
}
link_unlock() { LINK_LOCKED=0; return 0; }
link_lock_held() { [ "$LINK_LOCKED" = 1 ]; }
guest_confirmed_running() { [ "$(cat "$T/running")" = 1 ]; }
guest_pid() { [ "$(cat "$T/running")" = 1 ] && { echo 4242; return 0; }; return 1; }
guest_qemu_pids() { [ "$(cat "$T/running")" = 1 ] && echo 4242; return 0; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p LoadState"*) echo loaded ;;
        *"-p TimeoutStopUSec"*) echo 2s ;;
        *"-p ActiveState"*) cat "$T/active" ;;
        *"-p UnitFileState"*) cat "$T/ufile" ;;
      esac
      return 0 ;;
    enable)
      echo active >"$T/active"
      echo enabled >"$T/ufile"
      echo "systemctl $*" >>"$T/sys"
      return 0 ;;
    disable | stop)
      echo "systemctl $*" >>"$T/sys"
      if [ "$CASE" != rollback-failed ]; then
        echo inactive >"$T/active"
        echo disabled >"$T/ufile"
        echo 0 >"$T/running"
      fi
      return 0 ;;
    *) echo "systemctl $*" >>"$T/sys"; return 0 ;;
  esac
}
rc=0
(desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "start_rc=$rc"
[ -e "$RUN_DIR/start.pending" ] && echo "PENDING_FILE=yes" || echo "PENDING_FILE=no"
[ -e "$STATE/stopped" ] && echo "STOP_STATE=yes" || echo "STOP_STATE=no"
[ -e "$RUN_DIR/stopped" ] && echo "STOP_RUN=yes" || echo "STOP_RUN=no"
[ -e "$STATE/leak" ] && [ -e "$RUN_DIR/leak" ] && echo "LEAK_HELD=yes" || echo "LEAK_HELD=no"
grep -qE "^systemctl (disable|stop)" "$T/sys" && echo "STOP_JOB=yes" || echo "STOP_JOB=no"
if grep -q "superseded by Stop" "$T/err"; then
  echo "MSG=superseded"
elif grep -q "the prior state was restored and the leak's hold stays" "$T/err"; then
  echo "MSG=restored"
elif grep -q "rollback did not finish" "$T/err" && grep -q "the leak's hold is still held" "$T/err"; then
  echo "MSG=rollback-failed"
else
  echo "MSG=other:$(tail -n 1 "$T/err")"
fi
"""
    out = _ok(_desktop(body, case)).splitlines()
    if case == "rollback-ok":
        assert out == [
            "start_rc=1",
            "PENDING_FILE=no",
            "STOP_STATE=yes",
            "STOP_RUN=yes",
            "LEAK_HELD=yes",
            "STOP_JOB=yes",
            "MSG=restored",
        ], out
    elif case == "rollback-failed":
        assert out == [
            "start_rc=1",
            "PENDING_FILE=no",
            "STOP_STATE=yes",
            "STOP_RUN=yes",
            "LEAK_HELD=yes",
            "STOP_JOB=yes",
            "MSG=rollback-failed",
        ], out
    else:
        assert out == [
            "start_rc=1",
            "PENDING_FILE=no",
            "STOP_STATE=yes",
            "STOP_RUN=no",
            "LEAK_HELD=yes",
            "STOP_JOB=no",
            "MSG=superseded",
        ], out


@needs_flock
@pytest.mark.parametrize("case", ["rollback-ok", "superseded-by-stop"])
def test_r6_2_start_phase2_no_lock_rolls_back_in_place_and_respects_stop(case):
    # Phase 2 timeout whose rollback link_lock 120 also times out takes the
    # same in-place unlocked rollback path under start.lock, and submits no
    # late stop job if Stop superseded Start.
    body = r"""
CASE=$1
mkdir -p "$STATE" "$RUN_DIR" "$(dirname "$CONF")"
touch "$CONF"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
: >"$STATE/leak"; : >"$RUN_DIR/leak"
echo 3 >"$RUN_DIR/gen"
echo 0 >"$T/ll_calls"
echo inactive >"$T/active"
echo disabled >"$T/ufile"
START_GUEST_WAIT=1
load_conf() { :; }
write_status() { :; }
sleep() { :; }
link_lock() {
  local n; n=$(cat "$T/ll_calls")
  echo $((n + 1)) >"$T/ll_calls"
  if [ "$n" = 1 ]; then
    if [ "$CASE" = superseded-by-stop ]; then
      : >"$STATE/stopped"
    fi
    return 1
  fi
  LINK_LOCKED=1
  return 0
}
link_unlock() { LINK_LOCKED=0; return 0; }
link_lock_held() { [ "$LINK_LOCKED" = 1 ]; }
guest_confirmed_running() { return 1; }
guest_pid() { return 1; }
guest_qemu_pids() { return 0; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p LoadState"*) echo loaded ;;
        *"-p TimeoutStopUSec"*) echo 2s ;;
        *"-p ActiveState"*) cat "$T/active" ;;
        *"-p UnitFileState"*) cat "$T/ufile" ;;
      esac
      return 0 ;;
    enable)
      echo active >"$T/active"
      echo enabled >"$T/ufile"
      echo "systemctl $*" >>"$T/sys"
      return 0 ;;
    disable | stop)
      echo inactive >"$T/active"
      echo disabled >"$T/ufile"
      echo "systemctl $*" >>"$T/sys"
      return 0 ;;
    *) echo "systemctl $*" >>"$T/sys"; return 0 ;;
  esac
}
rc=0
(desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "start_rc=$rc"
[ -e "$RUN_DIR/start.pending" ] && echo "PENDING_FILE=yes" || echo "PENDING_FILE=no"
[ -e "$STATE/stopped" ] && echo "STOP_STATE=yes" || echo "STOP_STATE=no"
[ -e "$RUN_DIR/stopped" ] && echo "STOP_RUN=yes" || echo "STOP_RUN=no"
[ -e "$STATE/leak" ] && [ -e "$RUN_DIR/leak" ] && echo "LEAK_HELD=yes" || echo "LEAK_HELD=no"
grep -qE "^systemctl (disable|stop)" "$T/sys" && echo "STOP_JOB=yes" || echo "STOP_JOB=no"
if grep -q "superseded by Stop" "$T/err"; then
  echo "MSG=superseded"
elif grep -q "the guest did not start, so the prior state was restored and the leak's hold stays" "$T/err"; then
  echo "MSG=restored"
else
  echo "MSG=other:$(tail -n 1 "$T/err")"
fi
"""
    out = _ok(_desktop(body, case)).splitlines()
    if case == "rollback-ok":
        assert out == [
            "start_rc=1",
            "PENDING_FILE=no",
            "STOP_STATE=yes",
            "STOP_RUN=yes",
            "LEAK_HELD=yes",
            "STOP_JOB=yes",
            "MSG=restored",
        ], out
    else:
        assert out == [
            "start_rc=1",
            "PENDING_FILE=no",
            "STOP_STATE=yes",
            "STOP_RUN=no",
            "LEAK_HELD=yes",
            "STOP_JOB=no",
            "MSG=superseded",
        ], out


@needs_flock
def test_r6_3_start_killed_during_external_sleep_frees_start_lock():
    # Finding 4923427041 (Minor): an external child (such as /bin/sleep in
    # Phase 2) must not inherit start_fd, so SIGKILLing the Start shell frees
    # $RUN_DIR/start.lock immediately even while the external sleep still runs.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
echo inactive >"$T/active"
echo disabled >"$T/ufile"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }
guard_pass() { :; }
guest_pid() { return 1; }
guest_qemu_pids() { return 0; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p ActiveState"*) cat "$T/active" ;;
        *"-p UnitFileState"*) cat "$T/ufile" ;;
      esac
      return 0 ;;
    *) return 0 ;;
  esac
}
STUB
bash -c 'set -euo pipefail; source "$1"; DESKTOP=$2; source "$T/stubs.sh"; eval "$3"' child "$SCRIPT" "$MODE" '
START_GUEST_WAIT=60
guest_confirmed_running() { return 1; }
sleep() {
  if [ ! -e "$T/in_phase2" ]; then
    touch "$T/in_phase2"
    command sleep 30 &
    local sp=$!
    echo "in_phase2 $$ $sp" >"$T/main.fifo"
    wait "$sp"
  fi
}
desktop_start
' >/dev/null 2>"$T/err_a" &
PA=$!
read -r -t 30 msg child_pid sleep_pid <&4
echo "$msg"
[ "$PA" = "$child_pid" ] && echo "DIRECT_CHILD=yes" || echo "DIRECT_CHILD=no"
trap 'builtin kill -9 "$sleep_pid" 2>/dev/null || true' EXIT
flock -n "$RUN_DIR/start.lock" true && echo "LOCK_WHILE_ALIVE=free" || echo "LOCK_WHILE_ALIVE=held"
kill -9 "$PA" 2>/dev/null || true
wait "$PA" 2>/dev/null || true
kill -0 "$sleep_pid" 2>/dev/null && echo "SLEEP_STILL_ALIVE=yes" || echo "SLEEP_STILL_ALIVE=no"
flock -n "$RUN_DIR/start.lock" true && echo "LOCK_AFTER_KILL=free" || echo "LOCK_AFTER_KILL=held"
builtin kill -9 "$sleep_pid" 2>/dev/null || true
trap - EXIT
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == [
        "in_phase2",
        "DIRECT_CHILD=yes",
        "LOCK_WHILE_ALIVE=held",
        "SLEEP_STILL_ALIVE=yes",
        "LOCK_AFTER_KILL=free",
    ], out


def test_r6_4_unraid_boot_failed_restore_keeps_backup_and_reports_path():
    # Finding 4923427036 (Minor): if restoring a previous Unraid hook/cron
    # fails during rollback, keep the backup file intact and report its path.
    body = r"""
CONF_DIR=$T/conf; mkdir -p "$CONF_DIR"; printf '#!/bin/bash\n' >"$CONF_DIR/cashpilot-vm"
UNRAID_EVENT_DIR=$T/emhttp/event
UNRAID_CRON=$T/cron/cashpilot-vm.cron
mkdir -p "$UNRAID_EVENT_DIR/disks_mounted" "$UNRAID_EVENT_DIR/unmounting_disks" "$T/cron"
printf 'OLD_MOUNT\n' >"$UNRAID_EVENT_DIR/disks_mounted/cashpilot-vm"
printf 'OLD_UNMOUNT\n' >"$UNRAID_EVENT_DIR/unmounting_disks/cashpilot-vm"
printf 'OLD_CRON\n' >"$UNRAID_CRON"
update_cron() { return 1; }
echo 0 >"$T/um_mv"
mv() {
  case "$*" in
    *unmounting_disks/cashpilot-vm)
      local n; n=$(cat "$T/um_mv")
      echo $((n + 1)) >"$T/um_mv"
      if [ "$n" -ge 1 ]; then return 1; fi ;;
  esac
  command mv "$@"
}
rc=0; (unraid_boot) 2>"$T/err" || rc=$?
echo "rc=$rc"
prev=$(find "$UNRAID_EVENT_DIR/unmounting_disks" -maxdepth 1 -type f ! -name cashpilot-vm 2>/dev/null | head -n 1)
if [ -n "$prev" ] && [ -f "$prev" ]; then
  echo "BACKUP=kept"
  echo "BACKUP_BODY=$(cat "$prev")"
  grep -qF "$prev" "$T/err" && echo "PATH_REPORTED=yes" || echo "PATH_REPORTED=no"
else
  echo "BACKUP=deleted"
  echo "BACKUP_BODY=none"
  echo "PATH_REPORTED=no"
fi
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == [
        "rc=1",
        "BACKUP=kept",
        "BACKUP_BODY=OLD_UNMOUNT",
        "PATH_REPORTED=yes",
    ], out


@needs_flock
def test_r6_5_start_netwatch_failure_reports_guest_started_separately():
    # Finding 4923427054 (Minor): when Start has already committed (leak hold
    # removed and gen bumped) and cashpilot-vm-netwatch.service fails to start,
    # report that the guest started but network setup failed rather than
    # implying the prior stopped state is intact.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
: >"$STATE/leak"; : >"$RUN_DIR/leak"
echo 3 >"$RUN_DIR/gen"
START_GUEST_WAIT=1
load_conf() { :; }
write_status() { :; }
guard_pass() { return 1; }
sleep() { :; }
guest_confirmed_running() { return 0; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p ActiveState"*) echo inactive ;;
        *"-p UnitFileState"*) echo disabled ;;
      esac
      return 0 ;;
    start)
      if [ "${2:-}" = cashpilot-vm-netwatch.service ]; then return 1; fi
      return 0 ;;
    *) return 0 ;;
  esac
}
rc=0
(desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
[ -e "$STATE/leak" ] || [ -e "$RUN_DIR/leak" ] && echo "LEAK=present" || echo "LEAK=cleared"
grep -q "the guest started" "$T/err" && echo "REPORTED_STARTED=yes" || echo "REPORTED_STARTED=no"
grep -q "could not confirm cashpilot-vm-netwatch.service started" "$T/err" && echo "REPORTED_NETWATCH=yes" || echo "REPORTED_NETWATCH=no"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == [
        "rc=1",
        "LEAK=cleared",
        "REPORTED_STARTED=yes",
        "REPORTED_NETWATCH=yes",
    ], out


@needs_flock
def test_r8_1_start_netwatch_failure_does_not_claim_guest_cut_off():
    # Finding 4924344610 (Minor): if systemctl start cashpilot-vm-netwatch.service
    # fails while guard_pass still succeeds (e.g. watcher already running with a
    # valid event count), Start must exit non-zero and report it could not confirm
    # the watcher started without claiming the guest is cut off.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
START_GUEST_WAIT=1
load_conf() { :; }
write_status() { :; }
guard_pass() { return 0; }
sleep() { :; }
guest_confirmed_running() { return 0; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p ActiveState"*) echo inactive ;;
        *"-p UnitFileState"*) echo disabled ;;
      esac
      return 0 ;;
    start)
      if [ "${2:-}" = cashpilot-vm-netwatch.service ]; then return 1; fi
      return 0 ;;
    *) return 0 ;;
  esac
}
rc=0
(desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
grep -qi "cut off" "$T/err" && echo "CLAIMED_CUT_OFF=yes" || echo "CLAIMED_CUT_OFF=no"
grep -q "could not confirm cashpilot-vm-netwatch.service started" "$T/err" && echo "REPORTED_UNCONFIRMED=yes" || echo "REPORTED_UNCONFIRMED=no"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out == [
        "rc=1",
        "CLAIMED_CUT_OFF=no",
        "REPORTED_UNCONFIRMED=yes",
    ], out


@needs_flock
def test_r10_1_start_refuses_while_undo_holds_install_lock():
    # Start takes $RUN_DIR.install.lock shared and non-blocking as its first
    # lock, before creating RUN_DIR or taking start.lock. While Undo holds the
    # install lock exclusively, Start fails fast and changes nothing.
    body = r"""
mkdir -p "$STATE" "$(dirname "$CONF")"
rm -rf "$RUN_DIR"
printf 'WORKER_NAME=w\n' >"$CONF"
: >"$STATE/stopped"
cat >>"$T/stubs.sh" <<'STUB'
warn() { printf 'cashpilot-vm: %s\n' "$*" >&2; }
write_status() { echo called >>"$T/status_log"; }
systemctl() { echo "$*" >>"$T/systemctl_log"; return 0; }
STUB
install_lock || exit 2
child '
rc=0
desktop_start >/dev/null 2>"$T/err_start" || rc=$?
echo "start_rc=$rc" >"$T/start_rc"
'
exec 6>&-
cat "$T/start_rc"
grep -q "an install or a remove is still running; nothing was changed. Run start again once it has ended" "$T/err_start" && echo "MSG_OK=yes" || echo "MSG_OK=no"
[ -d "$RUN_DIR" ] && echo "RUN_DIR_EXISTS=yes" || echo "RUN_DIR_EXISTS=no"
[ -e "$STATE/stopped" ] && echo "STATE_STOPPED=yes" || echo "STATE_STOPPED=no"
[ -e "$T/systemctl_log" ] && echo "SYSTEMCTL_CALLED=yes" || echo "SYSTEMCTL_CALLED=no"
[ -e "$T/status_log" ] && echo "STATUS_WRITTEN=yes" || echo "STATUS_WRITTEN=no"
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == [
        "start_rc=1",
        "MSG_OK=yes",
        "RUN_DIR_EXISTS=no",
        "STATE_STOPPED=yes",
        "SYSTEMCTL_CALLED=no",
        "STATUS_WRITTEN=no",
    ], out


@needs_flock
def test_r10_2_undo_refuses_while_start_holds_install_lock():
    # While Start is running, it holds $RUN_DIR.install.lock shared for its
    # whole lifetime, so Desktop Undo (cmd_remove) refuses immediately and
    # leaves the installation untouched.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR" "$STATUS_DIR" "$(dirname "$CONF")"
printf 'WORKER_NAME=w\n' >"$CONF"
printf '{"status":"prior"}\n' >"$STATUS_DIR/remove.json"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
echo inactive >"$T/active"
echo disabled >"$T/ufile"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }
guard_pass() { :; }
guest_pid() { return 1; }
guest_qemu_pids() { return 0; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p ActiveState"*) cat "$T/active" ;;
        *"-p UnitFileState"*) cat "$T/ufile" ;;
      esac
      return 0 ;;
    *) return 0 ;;
  esac
}
STUB
child '
START_GUEST_WAIT=1
sleep() { :; }
guest_confirmed_running() {
  if [ ! -e "$T/p2" ]; then
    touch "$T/p2"
    echo p2 >"$T/main.fifo"
    read -r -t 30 _ <"$T/a.fifo" || true
  fi
  return 0
}
rc=0
desktop_start >/dev/null 2>"$T/err_start" || rc=$?
echo "start_rc=$rc" >"$T/start_rc"
' &
PA=$!
read -r -t 30 msg <&4
echo "$msg"
rm_rc=0
(cmd_remove --yes) >/dev/null 2>"$T/err_rm" || rm_rc=$?
echo "rm_rc=$rm_rc"
grep -q "an install, another remove or a Start is still running; nothing was changed. Run remove again once it has ended" "$T/err_rm" && echo "RM_MSG_OK=yes" || echo "RM_MSG_OK=no"
[ -f "$CONF" ] && echo "CONF_EXISTS=yes" || echo "CONF_EXISTS=no"
[ -e "$CONF.removing" ] && echo "REMOVING_EXISTS=yes" || echo "REMOVING_EXISTS=no"
[ -d "$STATE" ] && echo "STATE_EXISTS=yes" || echo "STATE_EXISTS=no"
[ -d "$RUN_DIR" ] && echo "RUN_DIR_EXISTS=yes" || echo "RUN_DIR_EXISTS=no"
[ -f "$STATUS_DIR/remove.json" ] && echo "REMOVE_JSON=$(cat "$STATUS_DIR/remove.json")" || echo "REMOVE_JSON=missing"
echo go >&5
wait "$PA" || true
cat "$T/start_rc"
flock -n "$RUN_DIR.install.lock" true && echo "INSTALL_LOCK_AFTER=free" || echo "INSTALL_LOCK_AFTER=held"
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == [
        "p2",
        "rm_rc=1",
        "RM_MSG_OK=yes",
        "CONF_EXISTS=yes",
        "REMOVING_EXISTS=no",
        "STATE_EXISTS=yes",
        "RUN_DIR_EXISTS=yes",
        'REMOVE_JSON={"status":"prior"}',
        "start_rc=0",
        "INSTALL_LOCK_AFTER=free",
    ], out


@needs_flock
def test_r10_3_start_killed_during_external_sleep_frees_install_lock():
    # An external child (such as /bin/sleep in Phase 2) must not inherit
    # install_fd, so SIGKILLing the Start shell frees $RUN_DIR.install.lock
    # immediately even while the external sleep still runs.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
echo inactive >"$T/active"
echo disabled >"$T/ufile"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }
guard_pass() { :; }
guest_pid() { return 1; }
guest_qemu_pids() { return 0; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p ActiveState"*) cat "$T/active" ;;
        *"-p UnitFileState"*) cat "$T/ufile" ;;
      esac
      return 0 ;;
    *) return 0 ;;
  esac
}
STUB
bash -c 'set -euo pipefail; source "$1"; DESKTOP=$2; source "$T/stubs.sh"; eval "$3"' child "$SCRIPT" "$MODE" '
START_GUEST_WAIT=60
guest_confirmed_running() { return 1; }
sleep() {
  if [ ! -e "$T/in_phase2" ]; then
    touch "$T/in_phase2"
    command sleep 30 &
    local sp=$!
    echo "in_phase2 $$ $sp" >"$T/main.fifo"
    wait "$sp"
  fi
}
desktop_start
' >/dev/null 2>"$T/err_a" &
PA=$!
read -r -t 30 msg child_pid sleep_pid <&4
echo "$msg"
[ "$PA" = "$child_pid" ] && echo "DIRECT_CHILD=yes" || echo "DIRECT_CHILD=no"
trap 'builtin kill -9 "$sleep_pid" 2>/dev/null || true' EXIT
flock -n "$RUN_DIR.install.lock" true && echo "INSTALL_LOCK_WHILE_ALIVE=free" || echo "INSTALL_LOCK_WHILE_ALIVE=held"
flock -n "$RUN_DIR/start.lock" true && echo "START_LOCK_WHILE_ALIVE=free" || echo "START_LOCK_WHILE_ALIVE=held"
kill -9 "$PA" 2>/dev/null || true
wait "$PA" 2>/dev/null || true
kill -0 "$sleep_pid" 2>/dev/null && echo "SLEEP_STILL_ALIVE=yes" || echo "SLEEP_STILL_ALIVE=no"
flock -n "$RUN_DIR.install.lock" true && echo "INSTALL_LOCK_AFTER_KILL=free" || echo "INSTALL_LOCK_AFTER_KILL=held"
flock -n "$RUN_DIR/start.lock" true && echo "START_LOCK_AFTER_KILL=free" || echo "START_LOCK_AFTER_KILL=held"
builtin kill -9 "$sleep_pid" 2>/dev/null || true
trap - EXIT
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == [
        "in_phase2",
        "DIRECT_CHILD=yes",
        "INSTALL_LOCK_WHILE_ALIVE=held",
        "START_LOCK_WHILE_ALIVE=held",
        "SLEEP_STILL_ALIVE=yes",
        "INSTALL_LOCK_AFTER_KILL=free",
        "START_LOCK_AFTER_KILL=free",
    ], out


@needs_flock
def test_r10_4_start_rollback_cannot_race_undo_because_undo_is_refused():
    # Finding 4924344601 (Minor): a Start rollback can never restore Stop
    # markers after a Desktop Undo removed the installation, because Undo is
    # refused while Start holds $RUN_DIR.install.lock shared.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR" "$STATUS_DIR" "$(dirname "$CONF")"
printf 'WORKER_NAME=w\n' >"$CONF"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
echo inactive >"$T/active"
echo disabled >"$T/ufile"
cat >>"$T/stubs.sh" <<'STUB'
write_status() { :; }
guard_pass() { :; }
guest_pid() { return 1; }
guest_qemu_pids() { return 0; }
systemctl() {
  case "$1" in
    show)
      case "$*" in
        *"-p ActiveState"*) cat "$T/active" ;;
        *"-p UnitFileState"*) cat "$T/ufile" ;;
      esac
      return 0 ;;
    *) return 0 ;;
  esac
}
STUB
child '
START_GUEST_WAIT=1
guest_confirmed_running() { return 1; }
sleep() {
  if [ ! -e "$T/p2" ]; then
    touch "$T/p2"
    echo p2 >"$T/main.fifo"
    read -r -t 30 _ <"$T/a.fifo" || true
  fi
}
rc=0
desktop_start >/dev/null 2>"$T/err_start" || rc=$?
echo "start_rc=$rc" >"$T/start_rc"
' &
PA=$!
read -r -t 30 msg <&4
echo "$msg"
rm_rc=0
(cmd_remove --yes) >/dev/null 2>"$T/err_rm" || rm_rc=$?
echo "rm_rc=$rm_rc"
grep -q "an install, another remove or a Start is still running" "$T/err_rm" && echo "UNDO_REFUSED=yes" || echo "UNDO_REFUSED=no"
echo go >&5
wait "$PA" || true
cat "$T/start_rc"
[ -f "$CONF" ] && echo "CONF_EXISTS=yes" || echo "CONF_EXISTS=no"
[ -e "$STATE/stopped" ] && echo "STATE_STOPPED=yes" || echo "STATE_STOPPED=no"
[ -e "$RUN_DIR/stopped" ] && echo "RUN_STOPPED=yes" || echo "RUN_STOPPED=no"
flock -n "$RUN_DIR.install.lock" true && echo "INSTALL_LOCK_AFTER=free" || echo "INSTALL_LOCK_AFTER=held"
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == [
        "p2",
        "rm_rc=1",
        "UNDO_REFUSED=yes",
        "start_rc=1",
        "CONF_EXISTS=yes",
        "STATE_STOPPED=yes",
        "RUN_STOPPED=yes",
        "INSTALL_LOCK_AFTER=free",
    ], out


@needs_flock
def test_r8_3_daemonize_launch_serialized_and_lock_not_inherited():
    # Finding 4924344594 (Minor): serialize detached `run --daemonize` across
    # guest_qemu_pids -> qemu.pid publication using a dedicated flock that QEMU
    # does not inherit, so a concurrent launch cannot remove qemu.pid or start a
    # second QEMU during the first launch's `ip netns exec` window.
    body = r"""
mkdir -p "$STATE" "$RUN_DIR" "$(dirname "$CONF")"
printf 'WORKER_NAME=w\n' >"$CONF"
echo up >"$RUN_DIR/desired"
echo "GOLDEN" >"$STATE/fence.golden"
cat >>"$T/stubs.sh" <<'STUB'
is_unraid() { return 0; }
qemu_bin() { echo /usr/bin/qemu-system-x86_64; }
ns_ready() { return 0; }
tap_state() { echo down; }
svc_uid() { echo 990; }
chown() { :; }
qemu_args() { printf '%s\0' -name cashpilot-vm; }
guest_qemu_pids() {
  if [ -f "$T/qemu_visible" ]; then
    cat "$T/qemu_visible"
  fi
  return 0
}
guest_pid() {
  [ -f "$RUN_DIR/qemu.pid" ] || return 1
  cat "$RUN_DIR/qemu.pid"
}
STUB
child '
setsid() {
  echo launch_a >>"$T/launches"
  local qpid=$BASHPID
  echo "$qpid" >"$T/qemu_bg_pid"
  echo a_launching >"$T/main.fifo"
  read -r -t 30 _ <"$T/a.fifo" || true
  echo "$qpid" >"$T/qemu_visible"
  echo "$qpid" >"$RUN_DIR/qemu.pid"
  # Keep the polled process itself alive as QEMU; it must NOT inherit launch.lock.
  exec sleep 30
}
guest_run --daemonize >/dev/null 2>"$T/err_a"
echo "a_rc=$?" >"$T/a_rc"
' &
PA=$!
read -r -t 30 msg <&4
echo "$msg"
trap 'q=$(cat "$T/qemu_bg_pid" 2>/dev/null || true); [ -z "$q" ] || builtin kill -9 "$q" 2>/dev/null || true' EXIT
# While Launch A is in its `ip netns exec` window (after link_unlock, before
# qemu.pid is written), start Launch B. It must probe launch.lock non-blocking
# and report contention before the harness releases A, then wait on launch.lock,
# see Launch A'\''s QEMU in guest_qemu_pids, and neither remove qemu.pid nor launch.
child '
setsid() {
  echo launch_b >>"$T/launches"
}
flock() {
  if [ "${1:-}" = -w ] && [ "${*: -1}" != 8 ] && [ ! -e "$T/b_contended" ]; then
    if ! command flock -n "${*: -1}"; then
      touch "$T/b_contended"
      echo b_contended >"$T/main.fifo"
    fi
  fi
  command flock "$@"
}
guest_run --daemonize >/dev/null 2>"$T/err_b"
echo "b_rc=$?" >"$T/b_rc"
' &
PB=$!
msg_b=""
read -r -t 30 msg_b <&4 || true
echo "b_probe=${msg_b:-none}"
echo go >&5
wait "$PA" || true
wait "$PB" || true
cat "$T/a_rc"
cat "$T/b_rc"
echo "LAUNCH_COUNT=$(wc -l <"$T/launches" | tr -d " ")"
[ -f "$RUN_DIR/qemu.pid" ] && echo "PIDFILE=present" || echo "PIDFILE=missing"
qpid=$(cat "$T/qemu_bg_pid")
kill -0 "$qpid" 2>/dev/null && echo "QEMU_ALIVE=yes" || echo "QEMU_ALIVE=no"
flock -n "$RUN_DIR/launch.lock" true && echo "LAUNCH_LOCK_AFTER=free" || echo "LAUNCH_LOCK_AFTER=held"
builtin kill -9 "$qpid" 2>/dev/null || true
trap - EXIT
"""
    out = _two_process(body, desktop=False).splitlines()
    assert out == [
        "a_launching",
        "b_probe=b_contended",
        "a_rc=0",
        "b_rc=0",
        "LAUNCH_COUNT=1",
        "PIDFILE=present",
        "QEMU_ALIVE=yes",
        "LAUNCH_LOCK_AFTER=free",
    ], out


@needs_flock
def test_r11_desktop_start_revalidates_install_under_lock_without_recreating_run_dir():
    # Finding 4925312178 (Minor): `main start` must acquire the shared
    # non-blocking install lock BEFORE loading Desktop config, so Undo cannot
    # race between load_conf and desktop_start. When Undo holds the lock, Start
    # refuses non-blocking; when $CONF was removed, Start exits 1 with "not
    # installed" and does not recreate $RUN_DIR.
    body = r"""
rm -rf "$RUN_DIR" "$CONF"
mkdir -p "$(dirname "$CONF")"
printf 'CPVM_HOME=%s\nDESKTOP=1\n' "$T/state" >"$CONF"
# 1. Verify load_conf runs while $RUN_DIR.install.lock is already held shared.
rc_load=0
bash -c '
  set -euo pipefail
  source "$1"
  RUN_DIR=$2; CONF=$3; STATE=$4; STATUS_DIR=$5; DESKTOP_DIR=$6
  need_root() { :; }
  load_conf() {
    flock -n "$RUN_DIR.install.lock" true && echo "LOCK_IN_LOAD_CONF=free" || echo "LOCK_IN_LOAD_CONF=held"
    return 1
  }
  main start
' bash "$SCRIPT" "$RUN_DIR" "$CONF" "$STATE" "$STATUS_DIR" "$DESKTOP_DIR" >"$T/out1" 2>"$T/err1" || rc_load=$?
cat "$T/out1"
echo "rc_load=$rc_load"
grep -q "not installed" "$T/err1" && echo "NOT_INST_MSG=yes" || echo "NOT_INST_MSG=no"
[ -e "$RUN_DIR" ] && echo "RUN_DIR_AFTER_LOAD=yes" || echo "RUN_DIR_AFTER_LOAD=no"
flock -n "$RUN_DIR.install.lock" true && echo "LOCK_AFTER_LOAD=free" || echo "LOCK_AFTER_LOAD=held"
# 2. While Undo holds install.lock exclusively, main start refuses non-blocking
# before calling load_conf and without recreating $RUN_DIR.
exec 7>"$RUN_DIR.install.lock"
flock -x 7
rc_busy=0
bash -c '
  set -euo pipefail
  source "$1"
  RUN_DIR=$2; CONF=$3; STATE=$4; STATUS_DIR=$5; DESKTOP_DIR=$6
  need_root() { :; }
  load_conf() { echo "LOAD_CONF_CALLED=yes"; return 0; }
  main start
' bash "$SCRIPT" "$RUN_DIR" "$CONF" "$STATE" "$STATUS_DIR" "$DESKTOP_DIR" >"$T/out2" 2>"$T/err2" || rc_busy=$?
exec 7>&-
echo "rc_busy=$rc_busy"
grep -q "an install or a remove is still running" "$T/err2" && echo "BUSY_MSG=yes" || echo "BUSY_MSG=no"
[ -s "$T/out2" ] && echo "LOAD_CONF_CALLED=yes" || echo "LOAD_CONF_CALLED=no"
[ -e "$RUN_DIR" ] && echo "RUN_DIR_AFTER_BUSY=yes" || echo "RUN_DIR_AFTER_BUSY=no"
"""
    out = _two_process(body, desktop=True).splitlines()
    assert out == [
        "LOCK_IN_LOAD_CONF=held",
        "rc_load=1",
        "NOT_INST_MSG=yes",
        "RUN_DIR_AFTER_LOAD=no",
        "LOCK_AFTER_LOAD=free",
        "rc_busy=1",
        "BUSY_MSG=yes",
        "LOAD_CONF_CALLED=no",
        "RUN_DIR_AFTER_BUSY=no",
    ], out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize("case", ["timeout-exits", "stop-exits", "timeout-stuck", "stop-stuck"])
def test_r11_daemonize_waits_for_killed_qemu_and_second_launcher_starts_none_beside_it(case):
    # Finding 4925312170 (Minor): on both timeout and Stop paths, guest_run
    # --daemonize must wait (bounded) for the signalled QEMU to exit before
    # releasing launch.lock. If it still cannot be confirmed gone, a later
    # launcher starts no QEMU beside it: on the timeout path (no PID file) it
    # refuses non-zero; on the Stop path the kept PID file names the survivor,
    # so it reports the guest running.
    body = r"""
CASE=$1
mkdir -p "$STATE" "$RUN_DIR" "$(dirname "$CONF")"
printf 'WORKER_NAME=w\n' >"$CONF"
echo up >"$RUN_DIR/desired"
echo "GOLDEN" >"$STATE/fence.golden"
cat >>"$T/stubs.sh" <<'STUB'
is_unraid() { return 0; }
qemu_bin() { echo /usr/bin/qemu-system-x86_64; }
ns_ready() { return 0; }
tap_state() { echo down; }
svc_uid() { echo 990; }
chown() { :; }
qemu_args() { printf '%s\0' -name cashpilot-vm; }
STUB
case "$CASE" in
  timeout-exits|stop-exits)
    child '
CASE='"$CASE"'
sleep() { :; }
guest_qemu_pids() { return 0; }
if [ "$CASE" = timeout-exits ]; then
  guest_pid() { return 1; }
else
  # sleep() is a no-op here, so wait (bounded) for the stand-in to publish
  # qemu.pid; the Stop path, not the timeout path, must answer.
  guest_pid() {
    local n
    for ((n = 0; n < 200; n++)); do
      [ -s "$RUN_DIR/qemu.pid" ] && break
      command sleep 0.05
    done
    [ -s "$RUN_DIR/qemu.pid" ] || return 1
    cat "$RUN_DIR/qemu.pid"
  }
fi
setsid() {
  local qpid=$BASHPID
  echo "$qpid" >"$T/qemu_pid"
  if [ "$CASE" = stop-exits ]; then
    echo down >"$RUN_DIR/desired"
    echo "$qpid" >"$RUN_DIR/qemu.pid"
  fi
  exec "$(type -P sleep)" 30
}
polls=0
kill() {
  if [ "$1" = -9 ]; then
    echo "sigkill=$2" >>"$T/events"
    return 0
  fi
  if [ "$1" = -0 ]; then
    local qpid
    qpid=$(cat "$T/qemu_pid" 2>/dev/null || true)
    if [ -n "$qpid" ] && [ "$2" = "$qpid" ] && [ -s "$T/events" ]; then
      polls=$((polls + 1))
      if [ "$polls" -eq 1 ]; then
        flock -n "$RUN_DIR/launch.lock" true && echo "lock_during_wait=free" >>"$T/events" || echo "lock_during_wait=held" >>"$T/events"
        return 0
      fi
      builtin kill -9 "$qpid" 2>/dev/null || true
      command sleep 0.05
    fi
  fi
  builtin kill "$@"
}
rc=0
(guest_run --daemonize) >/dev/null 2>"$T/err_a" || rc=$?
echo "a_rc=$rc" >"$T/a_rc"
'
    qpid=$(cat "$T/qemu_pid" 2>/dev/null || true)
    trap 'q=$(cat "$T/qemu_pid" 2>/dev/null || true); [ -z "$q" ] || builtin kill -9 "$q" 2>/dev/null || true' EXIT
    cat "$T/a_rc"
    grep -q "^lock_during_wait=held$" "$T/events" && echo "LOCK_HELD_UNTIL_EXIT=yes" || echo "LOCK_HELD_UNTIL_EXIT=no"
    [ -n "$qpid" ] && builtin kill -0 "$qpid" 2>/dev/null && echo "QEMU_ALIVE_AFTER=yes" || echo "QEMU_ALIVE_AFTER=no"
    [ -f "$RUN_DIR/qemu.pid" ] && echo "PIDFILE_AFTER=present" || echo "PIDFILE_AFTER=absent"
    flock -n "$RUN_DIR/launch.lock" true && echo "LAUNCH_LOCK_AFTER=free" || echo "LAUNCH_LOCK_AFTER=held"
    grep -q "so it is stopped again" "$T/err_a" && echo "STOP_PATH=yes" || echo "STOP_PATH=no"
    trap - EXIT
    ;;
  timeout-stuck|stop-stuck)
    child '
CASE='"$CASE"'
sleep() { :; }
guest_qemu_pids() { return 0; }
if [ "$CASE" = timeout-stuck ]; then
  guest_pid() { return 1; }
else
  # sleep() is a no-op here, so wait (bounded) for the stand-in to publish
  # qemu.pid; the Stop path, not the timeout path, must answer.
  guest_pid() {
    local n
    for ((n = 0; n < 200; n++)); do
      [ -s "$RUN_DIR/qemu.pid" ] && break
      command sleep 0.05
    done
    [ -s "$RUN_DIR/qemu.pid" ] || return 1
    cat "$RUN_DIR/qemu.pid"
  }
fi
setsid() {
  local qpid=$BASHPID
  echo "$qpid" >"$T/qemu_pid"
  if [ "$CASE" = stop-stuck ]; then
    echo down >"$RUN_DIR/desired"
    echo "$qpid" >"$RUN_DIR/qemu.pid"
  fi
  exec "$(type -P sleep)" 30
}
kill() {
  if [ "$1" = -9 ]; then
    return 0
  fi
  builtin kill "$@"
}
rc=0
(guest_run --daemonize) >/dev/null 2>"$T/err_a" || rc=$?
echo "a_rc=$rc" >"$T/a_rc"
'
    qpid=$(cat "$T/qemu_pid")
    trap 'q=$(cat "$T/qemu_pid" 2>/dev/null || true); [ -z "$q" ] || builtin kill -9 "$q" 2>/dev/null || true' EXIT
    echo up >"$RUN_DIR/desired"
    child '
guest_qemu_pids() { cat "$T/qemu_pid"; }
setsid() { echo "SECOND_LAUNCH" >>"$T/second"; }
rc=0
(guest_run --daemonize) >/dev/null 2>"$T/err_b" || rc=$?
echo "b_rc=$rc" >"$T/b_rc"
'
    cat "$T/a_rc"
    cat "$T/b_rc"
    [ -f "$T/second" ] && echo "SECOND_LAUNCH=yes" || echo "SECOND_LAUNCH=no"
    [ -f "$RUN_DIR/qemu.pid" ] && echo "PIDFILE_AFTER=present" || echo "PIDFILE_AFTER=absent"
    grep -q "but its QEMU did not exit" "$T/err_a" && echo "STOP_PATH=yes" || echo "STOP_PATH=no"
    builtin kill -9 "$qpid" 2>/dev/null || true
    trap - EXIT
    ;;
esac
"""
    out = _two_process(body, False, case).splitlines()
    if case in ("timeout-exits", "stop-exits"):
        assert out == [
            "a_rc=1",
            "LOCK_HELD_UNTIL_EXIT=yes",
            "QEMU_ALIVE_AFTER=no",
            "PIDFILE_AFTER=absent",
            "LAUNCH_LOCK_AFTER=free",
            f"STOP_PATH={'yes' if case == 'stop-exits' else 'no'}",
        ], out
    elif case == "stop-stuck":
        # The surviving QEMU keeps the PID file that names it, so a second
        # launcher sees the guest running and starts nothing beside it.
        assert out == [
            "a_rc=1",
            "b_rc=0",
            "SECOND_LAUNCH=no",
            "PIDFILE_AFTER=present",
            "STOP_PATH=yes",
        ], out
    else:
        assert out == [
            "a_rc=1",
            "b_rc=1",
            "SECOND_LAUNCH=no",
            "PIDFILE_AFTER=absent",
            "STOP_PATH=no",
        ], out


@needs_flock
@pytest.mark.parametrize("case", ["disabled", "disabled-with-stop", "enabled", "undo-fails"])
def test_a_start_whose_enable_fails_leaves_the_unit_as_it_was(case):
    # `systemctl enable --now` writes the boot links first, so one that fails
    # can leave them. A guest that did not start at boot must not start to.
    body = r"""
CASE=$1
START_GUEST_WAIT=1
write_status() { :; }
case "$CASE" in disabled-with-stop | undo-fails) : >"$STATE/stopped"; : >"$RUN_DIR/stopped" ;; esac
[ "$CASE" = enabled ] && echo enabled >"$T/unit" || echo disabled >"$T/unit"
systemctl() {
  case "$*" in
    show*ActiveState*) echo inactive ;;
    show*UnitFileState*) cat "$T/unit" ;;
    enable*) echo enabled >"$T/unit"; return 1 ;;
    disable*) [ "$CASE" != undo-fails ] || return 1; echo disabled >"$T/unit" ;;
  esac
}
rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
echo "unit=$(cat "$T/unit")"
stop_held && echo stop=kept || echo stop=none
cat "$T/err"
"""
    out = _ok(_desktop(body, case)).splitlines()
    assert out[0] == "rc=1", out
    assert out[1] == ("unit=disabled" if case.startswith("disabled") else "unit=enabled"), out
    assert out[2] == ("stop=kept" if case in ("disabled-with-stop", "undo-fails") else "stop=none"), out
    err = "\n".join(out[3:])
    assert ("cashpilot-vm.service remains enabled" in err) == (case == "undo-fails"), out


@needs_flock
@pytest.mark.parametrize("undo", ["works", "fails"])
def test_a_leak_found_while_the_guest_starts_puts_the_stopped_state_back(undo):
    body = r"""
UNDO=$1
START_GUEST_WAIT=1 START_STOP_WAIT=1
echo 3 >"$RUN_DIR/gen"
: >"$STATE/stopped"; : >"$RUN_DIR/stopped"
write_status() { :; }; sleep() { :; }
guard_pass() { echo guard_pass >>"$T/calls"; }
guest_confirmed_running() { [ -e "$T/live" ]; }
guest_pid() { return 1; }; guest_qemu_pids() { :; }
systemctl() {
  case "$1" in
    show) [ -e "$T/live" ] && echo active || echo inactive ;;
    enable) touch "$T/live"; : >"$STATE/leak"; : >"$RUN_DIR/leak" ;;
    disable) [ "$UNDO" = works ] || return 1; rm -f "$T/live"; echo disable >>"$T/calls" ;;
  esac
}
rc=0; (desktop_start) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
stop_held && echo stop=kept || echo stop=none
leak_held && echo leak=kept || echo leak=none
[ -e "$T/live" ] && echo guest=up || echo guest=stopped
cat "$T/calls" 2>/dev/null || true
cat "$T/err"
"""
    out = _ok(_desktop(body, undo)).splitlines()
    assert out[:3] == ["rc=1", "stop=kept", "leak=kept"], out
    text = "\n".join(out[4:])
    assert "guard_pass" not in text and "a leak hold appeared" in text, out
    if undo == "works":
        assert out[3] == "guest=stopped" and "the prior state was restored" in text, out
    else:
        assert "restored" not in text and "remains enabled" in text, out


def test_a_remove_that_leaves_a_guest_keeps_the_uid_its_qemu_launched_with():
    # Without the record, and with the account gone, the next remove cannot
    # tell that the QEMU it finds is the guest's, and never stops it.
    r = _remove_run(
        _DESKTOP_INSTALLED
        + r"""
mkdir -p "$RUN_DIR"; echo 4242 >"$RUN_DIR/qemu.uid"
echo 5151 >"$T/qpids"; guest_qemu_pids() { cat "$T/qpids"; }; guest_qemu_proc() { return 0; }
link_cut() { :; }
""",
        after=r"""
echo "UID1=$(cat "$RUN_DIR/qemu.uid" 2>/dev/null || echo lost)"
: >"$T/qpids"
rc=0; (cmd_remove --yes --json) >"$T/out2" 2>/dev/null || rc=$?
echo "RC2=$rc"; [ -e "$RUN_DIR" ] && echo RUN2=kept || echo RUN2=gone
""",
    )
    assert "RC=1" in r["lines"] and "a running guest" in r["json"]["left"], r
    assert "UID1=4242" in r["lines"], r["lines"]
    assert {"RC2=0", "RUN2=gone"} <= set(r["lines"]), r["lines"]


@pytest.mark.parametrize("which", ["WRAPPER", "BIN"])
@pytest.mark.parametrize("denied", [False, True])
def test_undo_takes_or_names_an_entry_point_that_is_a_link_to_nothing(which, denied):
    r = _remove_run(
        _ENTRY_POINTS
        + f'rm -f "${which}"; ln -s "$T/nowhere" "${which}"\n'
        + (f'touch "$T/deny-{which.lower()}"\n' if denied else ""),
        after=f'[ -L "${which}" ] && echo LINK=there || echo LINK=gone',
    )
    name = which.lower()
    left = [item.rsplit("/", 1)[-1] for item in r["json"]["left"]]
    removed = [item.rsplit("/", 1)[-1] for item in r["json"]["removed"]]
    if denied:
        assert "RC=1" in r["lines"] and "LINK=there" in r["lines"], r
        assert name in left and "desktop" in left and name not in removed, r["json"]
    else:
        assert "RC=0" in r["lines"] and "LINK=gone" in r["lines"], r
        assert left == [] and name in removed, r["json"]


@needs_flock
def test_an_unraid_start_records_the_start_before_a_remove_may_run():
    # A remove between the check and the record says down, and the record
    # would then say up again: the guard would start what was just removed.
    body = r"""
is_unraid() { :; }; is_desktop() { return 1; }; need_root() { :; }; load_conf() { :; }
lock() { command flock -n "$RUN_DIR.install.lock" true && echo free || echo held; }
eval "real_$(declare -f desired_set)"
desired_set() { echo "record: $(lock)"; real_desired_set "$@"; }
guard_pass() {
  echo "guard: $(lock)"
  # What the guard starts must not inherit the lock.
  command sleep 5 & echo $! >"$T/child"
}
main start
echo "after: $(lock)"; cat "$RUN_DIR/desired"
kill "$(cat "$T/child")"
"""
    assert _ok(_desktop(body)).splitlines() == ["record: held", "guard: free", "after: free", "up"]


def test_every_program_a_guard_pass_calls_has_a_limit():
    # A wedged name service, D-Bus or kernel lock never ends by itself. The
    # calls go through lim, or through a helper that does.
    text = SCRIPT.read_text()
    code = [ln.strip() for ln in text.splitlines() if not ln.strip().startswith("#")]
    # Left: the helpers, and the install, which no guard pass runs.
    assert [ln for ln in code if "iptables -w" in ln] == ['ipt() { lim 15 iptables -w 10 "$@"; }']
    assert [ln for ln in code if re.search(r"(?<!has )(?<!/)\bfirewall-cmd -|firewall-cmd \"", ln)] == [
        'fwcmd() { lim 10 firewall-cmd "$@"; }'
    ]
    assert not [ln for ln in code if re.search(r"\$\(getent", ln)]
    out = _run(
        r"""
d=$(mktemp -d); for n in iptables firewall-cmd getent; do printf '#!/bin/sh\nexec sleep 60\n' >"$d/$n"; command chmod +x "$d/$n"; done
PATH=$d:$PATH
timeout() { shift 3; echo "limited $1" >"$d/err"; command timeout -k 1 0.2 "$@"; }
for c in "ipt -S" "fwcmd --state" "uid_known_unrelated 1234567"; do rc=0; t=$SECONDS; $c 2>/dev/null || rc=$?
  echo "$(head -1 "$d/err") failed=$([ "$rc" != 0 ] && echo yes) quick=$([ $((SECONDS - t)) -lt 20 ] && echo yes)"; done
"""
    )
    assert out.splitlines() == [
        "limited iptables failed=yes quick=yes",
        "limited firewall-cmd failed=yes quick=yes",
        "limited getent failed=yes quick=yes",
    ]


_GUARD_RUN = (
    _GUARD_DESKTOP
    + r"""
touch "$T/up"; : >"$CONF"; echo ok >"$RUN_DIR/guard.state"; record_cut() { echo "recorded $1" >>"$CALLS"; }
nsx() { case "$*" in "ip link set $TAP down") rm -f "$T/up"; echo lower >>"$CALLS" ;; esac; }
seen() { [ -e "$T/up" ] && echo UP || echo DOWN; cat "$CALLS"; cut -d' ' -f1,3- "$RUN_DIR/guard.state" 2>/dev/null || cat "$RUN_DIR/guard.json" 2>/dev/null || true; }
"""
)


@needs_flock
@pytest.mark.parametrize(
    ("case", "rc", "link"),
    [
        ("hangs", 1, "DOWN"),
        ("is-killed", 1, "DOWN"),
        ("dies", 1, "DOWN"),
        # The fence checked out and only the server's host rules failed.
        ("fence-ok", 1, "UP"),
        ("passes", 0, "UP"),
    ],
)
def test_a_guard_pass_that_ends_without_a_result_cuts_the_guest(case, rc, link):
    body = (
        _GUARD_RUN
        + r"""
case "$1" in hangs) c="sleep 60" ;; is-killed) c='kill -9 $$' ;; dies) c="exit 1" ;; fence-ok) c="exit 3" ;; passes) c="exit 0" ;; esac
echo "$c" >"$T/fake"; BASH_ARGV0=$T/fake
timeout() { if [ "$1 $2" = "-k 5" ]; then echo "$3" >>"$T/limit"; shift 3; command timeout -k 1 1 "$@"; else command timeout "$@"; fi; }
rc=0; guard_run || rc=$?; echo "rc=$rc limit=$(head -1 "$T/limit") $([ -e "$T/up" ] && echo UP || echo DOWN)"
"""
    )
    assert _ok(_desktop(body, case)).splitlines() == [f"rc={rc} limit=75 {link}"]


@needs_flock
def test_a_hung_pass_cuts_the_guest_while_the_fence_lock_is_held():
    # What hangs may hold the fence lock: the link goes down without it.
    body = (
        _GUARD_RUN
        + r"""
( flock 8; touch "$T/held"; sleep 20 ) 8>"$RUN_DIR/link.lock" & holder=$!
until [ -e "$T/held" ]; do sleep 0.05; done
flock() { [ "$1" != -w ] || { shift 2; set -- -w 1 "$@"; }; command flock "$@"; }
guest_cut_now "it hung"
[ -e "$T/up" ] && echo UP || echo DOWN; cat "$CALLS"; command kill "$holder"
"""
    )
    assert _ok(_desktop(body)).splitlines() == ["DOWN", "lower", "lower", "recorded it hung"]


@needs_flock
@pytest.mark.parametrize(
    ("holder", "link"),
    [
        ("hung", "DOWN"),
        ("verify", "UP"),
        ("red-test", "UP"),
        ("old-verify", "DOWN"),
        ("verify-from-the-future", "DOWN"),
    ],
)
def test_a_pass_that_cannot_get_its_lock_cuts_unless_a_test_holds_it(holder, link):
    body = (
        _GUARD_RUN
        + r"""
GUARD_LOCKED=0
( flock 9; touch "$T/held"; sleep 20 ) 9>"$RUN_DIR.lock" & holder=$!
until [ -e "$T/held" ]; do sleep 0.05; done
now=$(date +%s)
# This process's own command line names the script, as a live test's does.
case "$1" in
  verify) echo "$$ $now" >"$RUN_DIR/verify.run" ;;
  red-test) echo "$$ $now" >"$RUN_DIR/hold" ;;
  old-verify) echo "$$ $((now - 1801))" >"$RUN_DIR/verify.run" ;;
  verify-from-the-future) echo "$$ $((now + 600))" >"$RUN_DIR/verify.run" ;;
esac
flock() { [ "$1" != -w ] || { shift 2; set -- -w 1 "$@"; }; command flock "$@"; }
rc=0; guard_pass || rc=$?; echo "rc=$rc $([ -e "$T/up" ] && echo UP || echo DOWN)"; command kill "$holder"
"""
    )
    assert _ok(_desktop(body, holder)).splitlines() == [f"rc={0 if link == 'UP' else 1} {link}"]


@needs_flock
def test_a_failed_pass_never_leaves_the_link_up():
    # A pass whose files cannot be written failed before it reached a cut.
    body = (
        _GUARD_RUN
        + r"""
path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { :; }
state_write() { case "$1" in *path.inputs) cat >/dev/null; return 1 ;; esac; cat >"$1"; }
rc=0; guard_pass || rc=$?; echo "rc=$rc $([ -e "$T/up" ] && echo UP || echo DOWN)"
"""
    )
    assert _ok(_desktop(body)).splitlines() == ["rc=1 DOWN"]


@needs_flock
def test_a_server_pass_over_a_matching_fence_keeps_the_link_when_host_rules_fail():
    body = (
        _GUARD_RUN
        + r"""
DESKTOP=0; units_refresh() { :; }; host_rules_ensure() { return 1; }; guest_restart_if_wanted() { :; }
rc=0; guard_pass || rc=$?; echo "rc=$rc ok=$GUARD_FENCE_OK $([ -e "$T/up" ] && echo UP || echo DOWN)"
"""
    )
    assert _ok(_desktop(body)).splitlines() == ["rc=1 ok=1 UP"]


@needs_flock
@pytest.mark.parametrize(
    ("result", "link"),
    [("success", "UP"), ("exit-code", "UP"), ("timeout", "DOWN"), ("signal", "DOWN"), ("oom-kill", "DOWN")],
)
def test_a_guard_that_systemd_ended_cuts_the_guest(result, link):
    body = (
        _GUARD_RUN
        + r"""
SERVICE_RESULT=$1; need_root() { :; }; main guard-stopped; [ -e "$T/up" ] && echo UP || echo DOWN
"""
    )
    assert _ok(_desktop(body, result)).splitlines() == [link]


def test_every_systemd_limit_leaves_time_for_the_cut():
    body = r"""
mkdir -p "$UNIT_DIR"; units_write
for u in guard sleep; do for k in TimeoutStartSec TimeoutStopSec; do echo "$u $(grep "^$k=" "$UNIT_DIR/cashpilot-vm-$u.service")"; done; done
grep '^TimeoutStartSec=' "$UNIT_DIR/cashpilot-vm-net.service"
grep '^ExecStopPost=' "$UNIT_DIR/cashpilot-vm-guard.service" | sed "s|$BIN|BIN|"; echo "$GUARD_LIMIT $AFTER_LIMIT $CUT_LIMIT"
"""
    out = _ok(_desktop(body)).splitlines()
    guard, after, cut = (int(n) for n in out.pop().split())
    limit = {ln.split("=")[0]: int(ln.split("=")[1]) for ln in out if "Timeout" in ln}
    # Two passes, what follows each of them, and the cut.
    assert limit["guard TimeoutStartSec"] >= 2 * (guard + 5 + after + 5) + cut + 20
    assert limit["guard TimeoutStopSec"] >= cut + 20, "guard-stopped runs in it"
    assert limit["sleep TimeoutStartSec"] >= 2 * cut + 20, "the cut comes twice when its hold goes away"
    assert limit["sleep TimeoutStopSec"] >= guard + 20 and limit["TimeoutStartSec"] == 215
    assert "ExecStopPost=-BIN guard-stopped" in out


@needs_flock
def test_the_guest_is_cut_before_sleep_and_checked_again_after_it():
    body = (
        _GUARD_RUN
        + r"""
need_root() { :; }; systemctl() { case "$*" in "is-active sleep.target") cat "$T/target" ;; *) echo "systemctl $*" >>"$CALLS" ;; esac; }
path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { :; }; units_refresh() { :; }
link_connect() { if guest_held_down; then rm -f "$T/up"; else touch "$T/up"; echo connect >>"$CALLS"; fi; }
guard_connect() { link_connect; }; uptime_now() { cat "$T/uptime"; }
now() { echo "$1 $([ -e "$T/up" ] && echo UP || echo DOWN) gen=$(gen_read) egress=$([ -e "$STATE/egress" ] && echo kept || echo gone)"; }
echo 3 >"$RUN_DIR/gen"; echo 198.51.100.7 >"$STATE/egress"; echo 100.00 >"$T/uptime"; echo active >"$T/target"
main sleep; now asleep
guard_pass; now "pass-in-sleep"
main wake; guard_pass; now awake
# The unit's wake never ran: the sleep ends with systemd's own target.
main sleep; echo 130.00 >"$T/uptime"; echo inactive >"$T/target"; guard_pass; now "early"
echo 161.00 >"$T/uptime"; echo active >"$T/target"; guard_pass; now "still-asleep"
echo inactive >"$T/target"; guard_pass; now "no-wake"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out[:2] == ["asleep DOWN gen=3 egress=kept", "pass-in-sleep DOWN gen=3 egress=kept"], out
    # gen moved, so the proof made before the sleep does not count.
    assert re.fullmatch(r"awake UP gen=[45] egress=gone", out[2]), out
    assert [ln.split(" gen")[0] for ln in out[3:]] == ["early DOWN", "still-asleep DOWN", "no-wake UP"], out


def test_systemd_runs_the_cut_before_sleep_and_the_check_after():
    body = r"""
mkdir -p "$UNIT_DIR"; units_write; sed "s|$BIN|BIN|" "$UNIT_DIR/cashpilot-vm-sleep.service"
systemctl() { echo "systemctl $*"; }; is_unraid() { return 1; }
"""
    unit = _ok(_desktop(body)).splitlines()
    for line in (
        "Before=sleep.target",
        "StopWhenUnneeded=yes",
        "RemainAfterExit=yes",
        "ExecStart=-BIN sleep",
        "ExecStop=-BIN wake",
        "WantedBy=sleep.target",
    ):
        assert line in unit, line


@needs_flock
@pytest.mark.parametrize("timer", ["enabled", "disabled", "missing"])
@pytest.mark.parametrize("unit", ["absent", "not-enabled", "enabled"])
def test_every_pass_makes_sure_that_the_sleep_unit_is_on(timer, unit):
    # A script copied over an older one finds the units of that one. A pass
    # whose reload failed, or that was killed, leaves the unit not enabled.
    body = r"""
is_unraid() { return 1; }; log() { :; }; TIMER=$1; SLEEP=$2; mkdir -p "$UNIT_DIR" "$T/fresh"
UNIT_DIR=$T/fresh units_write
[ "$TIMER" = missing ] || cp "$T/fresh/cashpilot-vm-guard.timer" "$UNIT_DIR"
[ "$SLEEP" = absent ] || cp "$T/fresh/cashpilot-vm-sleep.service" "$UNIT_DIR"
[ "$SLEEP" != enabled ] || touch "$T/on"
systemctl() {
  case "$*" in
    "is-enabled cashpilot-vm-guard.timer cashpilot-vm-sleep.service") echo "$TIMER"; [ -e "$T/on" ] && echo enabled || echo disabled ;;
    "show -p"*) echo no ;;
    *) echo "systemctl $*"; case "$*" in enable*) touch "$T/on" ;; esac ;;
  esac
}
units_refresh; units_refresh; ls "$UNIT_DIR"
"""
    out = _ok(_desktop(body, timer, unit)).splitlines()
    want = []
    if timer == "enabled" and unit == "absent":
        want.append("systemctl daemon-reload")
    if timer == "enabled" and unit != "enabled":
        want.append("systemctl enable -q cashpilot-vm-sleep.service")
    if timer != "missing":
        want.append("cashpilot-vm-guard.timer")
    if timer == "enabled" or unit != "absent":
        want.append("cashpilot-vm-sleep.service")
    assert out == want


_DOCKER_CHURN = """12: veth1a2b3c4@if11: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 master docker0 state UP
    link/ether 02:42:ac:11:00:02 brd ff:ff:ff:ff:ff:ff link-netnsid 2
5: docker0: <NO-CARRIER,BROADCAST,MULTICAST,UP> mtu 1500 state DOWN
    link/ether 02:42:ac:11:00:01 brd ff:ff:ff:ff:ff:ff
Deleted 12: veth1a2b3c4@NONE: <BROADCAST,MULTICAST> mtu 1500 state DOWN
    link/ether 02:42:ac:11:00:02 brd ff:ff:ff:ff:ff:ff
7: br-0a1b2c3d4e5f: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 state UP
    link/ether 02:42:ac:11:00:03 brd ff:ff:ff:ff:ff:ff
"""


@pytest.mark.parametrize(
    ("events", "count", "checks"),
    [
        (_DOCKER_CHURN, "0", 0),
        (_DOCKER_CHURN + "192.0.2.7 dev eth0\n", "1", 1),
        ("2: eth0: <NO-CARRIER,BROADCAST,MULTICAST,UP> mtu 1500\n    link/ether 00:11:22:33:44:55\n", "2", 1),
        # A bridge that only looks like one of Docker's.
        ("7: br-lan: <BROADCAST,MULTICAST,UP> mtu 1500\n", "1", 1),
        # An address or a route on Docker's bridge is an event.
        ("172.18.0.0/16 dev br-0a1b2c3d4e5f proto kernel scope link\n", "1", 1),
    ],
)
def test_a_container_that_starts_or_stops_is_no_change_of_network(events, count, checks):
    body = r"""
load_conf() { :; }; systemctl() { :; }; ip() { printf '%s' "$EVENTS"; }; : >"$T/checks"
cmd_net_changed() { echo checked >>"$T/checks"; }
cmd_netwatch; net_events_read | cut -d' ' -f2; grep -c . "$T/checks" || true
"""
    got, ran = _ok(_desktop(body, env={"EVENTS": events})).split()
    assert got == count and (int(ran) >= 1) is (checks == 1), (got, ran)


def test_netwatch_checks_on_the_first_event_and_waits_for_no_more():
    # The check used to wait for 0.3 s without an event, up to 3 s.
    body = r"""
load_conf() { :; }; systemctl() { :; }
ip() { echo "192.0.2.1 dev eth0"; for i in $(seq 1 12); do command sleep 0.1; echo "192.0.2.2 dev eth0"; done; }
cmd_net_changed() { net_events_read | cut -d' ' -f2 >>"$T/checks"; }
cmd_netwatch; head -1 "$T/checks"; tail -1 "$T/checks"
"""
    first, last = (int(n) for n in _ok(_desktop(body)).split())
    assert first <= 2 and last == 13, (first, last)


@pytest.mark.parametrize(
    ("line", "same"),
    [
        ("172.17.0.0/16 dev docker0 proto kernel scope link src 172.17.0.1", True),
        ("broadcast 172.18.255.255 dev br-0a1b2c3d4e5f table local proto kernel scope link src 172.18.0.1", True),
        ("192.168.1.0/24 dev eth0 proto kernel scope link src 192.168.1.10", False),
        ("10.9.0.0/24 dev br-lan proto kernel scope link src 10.9.0.1", False),
    ],
)
def test_the_carrier_of_dockers_bridges_is_no_part_of_the_path(line, same):
    body = r"""
guest_path() { echo "eth0 192.168.1.1"; }; host_addrs() { echo 192.168.1.10; }
ip() { case "$*" in *route*) echo "$ROUTE" ;; *) echo "0: from all lookup local" ;; esac; }
ROUTE=$1; a=$(path_inputs); ROUTE="$1 linkdown"; b=$(path_inputs); [ "$a" = "$b" ] && echo same || echo changed
"""
    assert _ok(_desktop(body, line)).split() == ["same" if same else "changed"]


@needs_flock
@pytest.mark.parametrize(
    ("up", "ok", "shown", "due"),
    [
        ("5 3 99000.10", "true", True, False),
        ("5 3 77800.10", "true", True, True),
        ("5 3 77799.10", "true", False, True),
        ("5 3 100001.10", "true", False, True),
        ("5 3 ", "true", False, True),
        ("", "true", False, True),
        # The time of another proof: an older script wrote this one.
        ("4 3 99000.10", "true", False, True),
        ("5 2 99000.10", "true", False, True),
        # A leak does not go away with time.
        ("5 3 1.10", "false", True, None),
    ],
)
def test_an_old_proof_is_no_pass(up, ok, shown, due):
    body = r"""
uptime_now() { echo 100000.55; }; echo 3 >"$RUN_DIR/gen"; echo "$1" >"$RUN_DIR/proof.up"
printf '{"checked_at": 5, "gen": 3, "ok": %s, "leak": false, "lines": []}\n' "$2" >"$RUN_DIR/proof.json"
[ "$(proof_json)" = null ] && echo none || echo shown
proof_due && echo due || echo wait
"""
    got = _ok(_desktop(body, up, ok)).split()
    assert got[0] == ("shown" if shown else "none")
    if due is not None:
        assert got[1] == ("due" if due else "wait")


@needs_flock
def test_a_time_still_to_come_is_no_age():
    # Written before the clock went back. Each one would block for as long as
    # the clock went back.
    body = r"""
now=$(date +%s); later=$((now + 7200))
echo "$$ $later" >"$RUN_DIR/hold"; hold_is_live && echo "hold live" || echo "hold gone"
DESKTOP=0; is_unraid() { return 1; }; systemctl() { echo "systemctl $*"; }; guest_ssh() { cat >/dev/null 2>&1 || true; echo pushed; }
cut_state_json() { echo '{}'; }; log() { :; }
echo "$later" >"$RUN_DIR/selftest.last"; : >"$RUN_DIR/selftest.asked"
declare -f push_state_to_guest | grep -q '"\$last" -le "\$now"' && echo "push checks"
declare -f selftest_if_asked | grep -q '"\$last" -gt "\$now"' && echo "self-test checks"
"""
    assert _ok(_desktop(body)).splitlines() == ["hold gone", "push checks", "self-test checks"]


def test_dockers_rules_above_ours_do_not_open_the_desktop_fence():
    # Docker puts its jumps at the top of filter FORWARD at each start, and an
    # ACCEPT there ends that table. The drops are in mangle too, which comes
    # first in both iptables backends and which Docker does not write to.
    body = r"""
guest_path() { echo "eth0 192.168.1.1"; }; fence_dest_drops() { echo 192.168.1.10/32; }
host_chain_rules_desktop filter-CPVM-FWD >"$T/a"; host_chain_rules_desktop mangle-CPVM-FWD | sed 's/-j RETURN$/-j ACCEPT/' >"$T/b"
cmp -s "$T/a" "$T/b" && [ -s "$T/a" ] && echo same; grep -c 'j REJECT' "$T/b" || true
printf '%s\n' "${HOST_CHAINS_DESKTOP[@]}"
"""
    out = _ok(_desktop(body)).splitlines()
    assert out[:2] == ["same", "0"] and "mangle CPVM-FWD FORWARD" in out[2:], out


@pytest.mark.parametrize("desktop", ["1", "0"])
def test_remove_takes_every_host_chain_out_of_both_backends(desktop):
    # Without the files that say it was Desktop mode, and with an iptables that
    # selects another backend now than it did at the install. The backend that
    # holds nothing of ours is not touched.
    body = r"""
DESKTOP=$1; has() { case "$1" in iptables-*) return 0 ;; esac; return 1; }
iptables-legacy-save() { echo ":CPVM-FWD - [0:0]"; }; iptables-nft-save() { echo ":DOCKER - [0:0]"; }
call() { case "$*" in *" -D "*) return 1 ;; *" -X "*) echo "$*" ;; esac; }
iptables() { call iptables "$@"; }; iptables-legacy() { call iptables-legacy "$@"; }; iptables-nft() { call iptables-nft "$@"; }
host_rules_remove || true
"""
    out = _ok(_desktop(body, desktop)).splitlines()
    for backend in ("iptables", "iptables-legacy"):
        for table in ("mangle", "filter"):
            assert f"{backend} -w 10 -t {table} -X CPVM-FWD" in out, out
    assert not [ln for ln in out if "nft" in ln], out


@pytest.mark.parametrize("where", ["iptables-legacy", "ip6tables-legacy", "iptables-nft"])
def test_a_rule_in_the_other_iptables_backend_is_drift(where):
    body = r"""
has() { case "$1" in iptables-legacy-save | ip6tables-legacy-save | iptables-nft-save | ip6tables-save) return 0 ;; esac; return 1; }
ip() { case "$*" in *" ${HIT}-save") echo "*filter"; echo ":FORWARD ACCEPT [1:2]"; [ ! -e "$T/rule" ] || echo "-A FORWARD -j ACCEPT"; echo COMMIT ;; esac; }
HIT=$1; a=$(ns_filter_sections x); touch "$T/rule"; b=$(ns_filter_sections x)
fp_same "$a" "$a" && echo same; fp_same "$b" "$a" && echo same || echo drift
grep -c '^## ' <<<"$a"
"""
    assert _ok(_desktop(body, where)).splitlines() == ["same", "drift", "6"]


@needs_flock
def test_a_fence_checked_by_an_older_script_is_written_again_not_read_as_drift():
    body = (
        _GUARD_DESKTOP
        + r"""
printf '## links\n## iptables\n## ip6tables\n' >"$STATE/fence.golden"; touch "$T/up"
path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { :; }
ns_base_ok() { :; }; apply_ns_rules() { :; }; now() { printf '## iptables\n## ip6tables\n## iptables-legacy\n'; }
ns_fingerprint() { echo '## links'; now; }; ns_filter_matches() { now; }
log() { echo "log $*"; }
guard_pass; grep -c legacy "$STATE/fence.golden"; guard_pass; grep -c connect "$CALLS"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out == ["log the fence was checked by an older script; fence rewritten; connected", "1", "1"], out


@pytest.mark.parametrize(("size", "asks"), [(43, True), (44, False), (50_000_000, False)])
def test_the_worker_key_is_read_to_its_length_and_no_further(size, asks):
    body = r"""
mkdir -p "$DESKTOP_DIR"; head -c "$1" /dev/zero | tr '\0' a >"$DESKTOP_DIR/worker.key"; warn() { :; }
head() { command head "$@" | tee "$T/read"; }; curl() { cat >/dev/null; echo asked; }
worker_status_body || echo refused; wc -c <"$T/read"
"""
    out = _ok(_desktop(body, str(size))).split()
    assert out == ["asked" if asks else "refused", str(min(size, 45))], out


def test_the_wrapper_takes_no_guest_folder_from_its_caller():
    wrapper = _ok(_desktop("render_wrapper"))
    assert "unset CPVM_HOME" in wrapper.splitlines()
    assert wrapper.index("unset CPVM_HOME") < wrapper.index("exec ")


@needs_flock
@pytest.mark.parametrize("caller", ["guard", "guard-stopped", "sleep", "sleep-with-the-fence-lock-held"])
def test_the_cut_works_while_every_call_into_the_namespace_hangs(caller):
    # No call into the namespace returns: the link cannot be lowered or read.
    # The guest's process is killed by its number, whatever holds the locks.
    body = (
        _STAND_IN_QEMU
        + r"""
trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do command kill -9 "$q" 2>/dev/null || true; done' EXIT
P=$(stand_in); pgrep() { [ -e "/proc/$P" ] && echo "$P"; }; echo ok >"$RUN_DIR/guard.state"; load_conf() { :; }; need_root() { :; }; logger() { :; }
mkdir -p "$T/bin" "$DESKTOP_DIR" "$CONF_DIR"; : >"$CONF"; printf '#!/bin/sh\n[ "$1" != netns ] || exec sleep 600\n' >"$T/bin/ip"; chmod +x "$T/bin/ip"; PATH=$T/bin:$PATH
ns_exists() { :; }; systemctl() { echo "systemctl $*" >>"$T/calls"; }
# Each limit counts as it is written, and ends after a moment here.
timeout() {
  local t; if [ "$1" = -k ]; then t=$(($3 + $2)); shift 3; else t=$1; shift; fi
  echo "$t $*" >>"$T/limits"; command timeout -k 0.2 0.3 "$@"
}
case "$1" in
  guard) echo 'kill -9 $$' >"$T/fake"; BASH_ARGV0=$T/fake; guard_run || true ;;
  guard-stopped) SERVICE_RESULT=timeout; main guard-stopped ;;
  sleep*)
    case "$1" in *held) ( command flock 8; touch "$T/held"; exec sleep 20 ) 8>"$RUN_DIR/link.lock" & until [ -e "$T/held" ]; do command sleep 0.05; done; echo $! >>"$T/stand-ins" ;; esac
    main sleep ;;
esac
s=$(ps -o stat= -p "$P" || true); case "$s" in "" | Z*) echo GONE ;; *) echo "ALIVE $s" ;; esac
grep -v guard-pass "$T/limits" | head -1
grep -v guard-pass "$T/limits" | awk '{s += $1} END {print s}'; echo "$CUT_LIMIT"
python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["guard"]["state"])' "$STATUS_DIR/status.json"
"""
    )
    out = _ok(_desktop(body, caller)).splitlines()
    assert out[0] == "GONE", out
    # Lowering the link is the first thing it does: no read, no lock before it.
    assert out[1].endswith("link set cpvm-tap down"), out
    # The waits that are no calls: the kill and the lock.
    assert int(out[2]) + 15 <= int(out[3]), out
    assert out[4] == "failed", "the page says so at once"


@needs_flock
@pytest.mark.parametrize(
    ("running", "enabled", "restarts"),
    [("this", "yes", 0), ("older", "yes", 1), ("ended", "yes", 1), ("ended", "no", 0)],
)
def test_a_pass_starts_the_watcher_again_when_it_ended_or_is_older(running, enabled, restarts):
    body = r"""
is_unraid() { return 1; }; log() { :; }; ENABLED=$2; BIN=$T/bin.sh; echo one >"$BIN"; load_conf() { :; }; ip() { :; }
systemctl() {
  case "$*" in
    "is-enabled -q cashpilot-vm-netwatch.service") [ "$ENABLED" = yes ] ;;
    "restart --no-block cashpilot-vm-netwatch.service") echo restart >>"$T/calls"; (cmd_netwatch) ;;
  esac
}
: >"$T/calls"
case "$1" in ended) rm "$RUN_DIR/net.events" ;; this) cmd_netwatch ;; older) cmd_netwatch; echo two >"$BIN" ;; esac
netwatch_ready; cat "$T/calls"; [ -z "$(net_events_read)" ] && echo none || echo counts
"""
    out = _ok(_desktop(body, running, enabled)).splitlines()
    assert out == ["restart"] * restarts + ["none" if enabled == "no" else "counts"]


def test_systemd_never_gives_up_on_the_watcher_or_the_guard():
    body = r"""
mkdir -p "$UNIT_DIR"; units_write
for u in netwatch guard; do sed '/^\[Service\]/,$d' "$UNIT_DIR/cashpilot-vm-$u.service" | grep -c '^StartLimitIntervalSec=0$' || true; done
"""
    assert _ok(_desktop(body)).split() == ["1", "1"]


@pytest.mark.parametrize("nft", [True, False])
def test_the_fence_empties_every_iptables_backend_also_without_nft(nft):
    body = r"""
NFT=$1; has() { case "$1" in nft) [ "$NFT" = yes ] ;; esac; }; link_lock() { :; }; ns_backend_empty() { echo "$1"; }; nsx() { :; }
echo x >"$T/rules"; apply_ns_rules "$T/rules"
"""
    out = _ok(_desktop(body, "yes" if nft else "no")).split()
    assert out == ["iptables-legacy", "ip6tables-legacy", "iptables-nft", "ip6tables-nft"]


@needs_flock
@pytest.mark.parametrize(
    ("case", "passes", "link"), [("hangs", 1, "UP"), ("fails", 1, "UP"), ("network-changes", 2, "DOWN")]
)
def test_what_follows_a_good_pass_never_cuts_the_guest(case, passes, link):
    body = (
        _GUARD_RUN
        + r"""
case "$1" in hangs) c="sleep 60" ;; fails) c="exit 1" ;; network-changes) c='[ -e "$T/again" ] || { echo failed >"$RUN_DIR/guard.state"; rm -f "$T/up"; touch "$T/again"; }' ;; esac
export T RUN_DIR
{ echo 'if [ "$1" = guard-pass ]; then echo pass >>"$T/passes"; exit 0; fi'; echo "$c"; } >"$T/fake"; BASH_ARGV0=$T/fake
timeout() { if [ "$1 $2" = "-k 5" ]; then shift 3; command timeout -k 1 1 "$@"; else command timeout "$@"; fi; }
rc=0; guard_run || rc=$?; echo "rc=$rc passes=$(grep -c . "$T/passes") $([ -e "$T/up" ] && echo UP || echo DOWN)"
"""
    )
    assert _ok(_desktop(body, case)).splitlines() == [f"rc=0 passes={passes} {link}"]


@needs_flock
def test_the_limit_of_a_pass_covers_nothing_that_the_guest_answers():
    body = (
        _GUARD_DESKTOP
        + r"""
touch "$T/up"; path_inputs() { echo A; }; echo yes >"$STATE/provisioned"
for f in guard_earners guard_guest_internet push_state_to_guest proof_if_due selftest_if_asked guest_ssh; do eval "$f() { echo $f >>\"\$CALLS\"; }"; done
guard_pass; echo "pass: $(tr '\n' ' ' <"$CALLS")"; DESKTOP=0; guard_pass; echo "server: $(tr '\n' ' ' <"$CALLS")"
"""
    )
    assert [ln.strip() for ln in _ok(_desktop(body)).splitlines()] == ["pass:", "server:"]


def test_the_proof_file_has_no_field_that_an_older_reader_refuses():
    body = (
        _PROOF
        + r"""
(proof_desktop); python3 -c 'import json,sys; print(" ".join(json.load(open(sys.argv[1]))))' "$RUN_DIR/proof.json"
[ "$(proof_json)" = null ] && echo old || echo counts
"""
    )
    out = _ok(_desktop(body, env={"LINES": "ok    x\n", "MOVE": "no", "RC": "0"})).splitlines()
    assert out == ["checked_at gen ok leak earners lines", "counts"]


@needs_flock
def test_a_mark_of_a_run_counts_only_for_that_process():
    body = r"""
run_mark "$RUN_DIR/verify.run"; run_is_live "$RUN_DIR/verify.run" && echo live || echo gone
read -r pid time start <"$RUN_DIR/verify.run"; echo "$pid $time $((start + 1))" >"$RUN_DIR/verify.run"
run_is_live "$RUN_DIR/verify.run" && echo live || echo gone
"""
    assert _ok(_desktop(body)).split() == ["live", "gone"]


# The guest's life under systemd with a link that refuses to go down while
# $T/stuck is there, and a note of how the link read when each QEMU started.
_STUCK = (
    _LIFE
    + _SYSTEMD
    + r"""
export T; : >"$T/starts"; : >"$T/kicks"
sed -i 's|^exec -a|echo "qemu tap=$(cat "$T/tap")" >>"$T/starts"; exec -a|' "$T/path/ip"
cat >>"$T/stubs.sh" <<'STUB'
DESKTOP=1; PASSWD_FILE=$T/passwd; units_refresh() { :; }; netwatch_ready() { :; }; net_conflict() { :; }; script_version() { :; }
path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { [ "${1:0:1}" = "{" ]; }
guest_path() { echo "eth0 192.168.1.1"; }; proof_if_due() { :; }
eval "life_nsx() $(declare -f nsx | tail -n +2)"
nsx() { case "$*" in "ip link set cpvm-tap down") [ ! -e "$T/stuck" ] || return 1 ;; esac; life_nsx "$@"; }
eval "life_systemctl() $(declare -f systemctl | tail -n +2)"
systemctl() { case "$*" in "start --no-block cashpilot-vm-guard.service") echo "kick tap=$(cat "$T/tap")" >>"$T/kicks" ;; esac; life_systemctl "$@"; }
STUB
source "$T/stubs.sh"
echo "x:x:1:1::/:/bin/false" >"$T/passwd"; echo 3 >"$RUN_DIR/gen"; echo A >"$RUN_DIR/path.inputs"; echo up >"$T/tap"
says() { python3 -c 'import json,sys; s=json.load(open(sys.argv[1])); print(s["guard"]["state"], "|", s["guard"]["reason"], "|", s["tap"])' "$STATUS_DIR/status.json"; }
cleanup() { for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done; }
"""
)


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize("hold", ["none", "sleep", "leak"])
def test_a_killed_guest_never_starts_again_on_a_link_that_is_up(hold):
    # The cut could not lower the link, so it killed the guest. Then the
    # namespace answers again, and systemd starts the guest over a fence that
    # reads as it should: on a network that no pass has checked.
    body = (
        _STUCK
        + r"""
case "$2" in sleep) echo 1 >"$RUN_DIR/asleep" ;; leak) : >"$STATE/leak" ;; esac
unit_start; : >"$T/starts"; : >"$T/kicks"; echo up >"$T/tap"; echo ok >"$RUN_DIR/guard.state"; touch "$T/stuck"
guest_cut_now "the cut"; echo "after the cut: running=$(running) tap=$(cat "$T/tap")"
# A pass before systemd's next try says no ok over a link that stays up.
"$BIN" guard >/dev/null 2>&1 || true; says | cut -d" " -f1
rm "$T/stuck"; sd_tick; echo "running=$(running) state=$(unit_state)"; cat "$T/starts" "$T/kicks"; says
"$BIN" guard >/dev/null 2>&1 || true; says; cleanup
"""
    )
    out = _ok(_desktop(body, str(SCRIPT), hold)).splitlines()
    assert out.pop(1) == "failed", out
    assert out[:4] == [
        "after the cut: running=0 tap=up",
        "running=1 state=active",
        "qemu tap=down",
        # Asked for at once: the guest does not wait for the timer.
        "kick tap=down",
    ], out
    assert out[4] == "failed | the guest starts; the guard checks the fence and connects it | down", out
    # Only the pass that checks everything raises the link, and no hold is lost.
    if hold == "none":
        assert out[5].startswith("ok | ") and out[5].endswith("| up"), out
    else:
        assert out[5].startswith("failed | ") and out[5].endswith("| down"), out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_a_link_that_never_goes_down_keeps_the_guest_off_and_says_so():
    # Not a guest that starts and is killed again every minute.
    body = (
        _STUCK
        + r"""
touch "$T/stuck"; echo auto-restart >"$T/unit-state"; sd_tick
for _ in 1 2 3; do
  "$BIN" guard >/dev/null 2>&1 || true; says; sd_tick; says
done
echo "starts=$(grep -c . "$T/starts" || true) running=$(running) state=$(unit_state)"
# The link works again: nothing by hand is needed.
rm "$T/stuck"; "$BIN" guard >/dev/null 2>&1; sd_tick; "$BIN" guard >/dev/null 2>&1; cat "$T/starts"; says; echo "running=$(running)"; cleanup
"""
    )
    out = _ok(_desktop(body, str(SCRIPT))).splitlines()
    assert out[:6] == ["failed | the guest's link does not go down, so the guest stays off | up"] * 6, out
    assert out[6] == "starts=0 running=0 state=auto-restart", out
    assert out[7] == "qemu tap=down" and out[8].startswith("ok | ") and out[9] == "running=1", out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_on_unraid_the_pass_that_starts_the_guest_also_connects_it():
    # The start lowers the link. Left at that, the guest waits a minute.
    body = (
        _LIFE
        + _UNRAID
        + r"""
echo up >"$T/tap"; "$BIN" start >/dev/null 2>&1; echo "running=$(running) tap=$(cat "$T/tap")"; end
"""
    )
    assert _ok(_desktop(body, str(SCRIPT))).splitlines() == ["running=1 tap=up", "launches=1 qemu-running=1"]


@pytest.mark.parametrize("found", ["none", "one"])
@pytest.mark.parametrize("systemd", ["answers", "hangs"])
def test_the_kill_always_takes_the_whole_unit(found, systemd):
    # A process list that reads empty is no proof on its own: the unit goes too,
    # and a systemd that does not answer leaves it unknown.
    body = r"""
FOUND=$1; SD=$2; is_unraid() { return 1; }; log() { echo "log $*"; }; sleep() { :; }
up=0; uptime_now() { read -r up 2>/dev/null <"$T/up" || up=0; echo "$((up + 1)).0" | tee "$T/up" | cat; echo "$((up + 1))" >"$T/up"; }
guest_qemu_pids() { [ "$FOUND" = none ] || [ -e "$T/killed" ] || echo 4242; }; guest_pidfile_proc() { [ "$1" = 4242 ]; }
kill() { echo "kill $*" >>"$T/calls"; touch "$T/killed"; }
systemctl() { echo "systemctl $*" >>"$T/calls"; [ "$SD" = answers ] || return 124; }
: >"$T/calls"; rc=0; guest_kill || rc=$?; echo "rc=$rc"; sort -u "$T/calls"
"""
    out = _ok(_desktop(body, found, systemd)).splitlines()
    assert out[0] == ("rc=0" if systemd == "answers" else "rc=1"), out
    assert "systemctl kill -s KILL cashpilot-vm.service" in out, out
    assert ("kill -9 4242" in out) is (found == "one"), out


@needs_flock
def test_the_cut_ends_in_time_when_everything_hangs_and_two_guests_match():
    # The namespace, the process list, systemd, the name service and the log do
    # not answer. What each call may take, as the script limits it, adds up to
    # less than the cut's limit, with two processes that bear the guest's name.
    body = (
        _STAND_IN_QEMU
        + r"""
trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do command kill -9 "$q" 2>/dev/null || true; done' EXIT
A=$(stand_in); B=$(stand_in); unset -f pgrep; rm -f "$RUN_DIR/qemu.uid"
# The account is not in the file: only the name service could tell whose they are.
echo "other:x:1:1::/:/bin/false" >"$PASSWD_FILE"; proc_real_uid() { echo 4711; }
is_unraid() { return 1; }; ns_exists() { :; }; echo ok >"$RUN_DIR/guard.state"; echo "$A" >"$RUN_DIR/qemu.pid"
mkdir -p "$T/bin" "$DESKTOP_DIR"
for n in ip systemctl getent logger; do printf '#!/bin/sh
exec sleep 600
' >"$T/bin/$n"; done
printf '#!/bin/sh
[ ! -e "%s" ] || exec sleep 600
printf "%%s\n" %s %s
' "$T/pgrep-hangs" "$A" "$B" >"$T/bin/pgrep"
chmod +x "$T"/bin/*; PATH=$T/bin:$PATH; hash -r
[ "$1" = no ] || touch "$T/pgrep-hangs"
timeout() {
  local t; if [ "$1" = -k ]; then t=$(($3 + $2)); shift 3; else t=$1; shift; fi
  echo "$t $*" >>"$T/limits"; command timeout -k 0.1 0.2 "$@"
}
s=$SECONDS; guest_cut_now "it hung"; echo "took $((SECONDS - s)) limit $CUT_LIMIT"; cat "$T/limits"
"""
    )
    for pgrep_hangs in ("no", "yes"):
        out = _ok(_desktop(body, pgrep_hangs)).splitlines()
        took, limit = int(out[0].split()[1]), int(out[0].split()[3])
        calls = [(int(ln.split()[0]), ln.split()[1]) for ln in out[1:]]
        names = [n for _, n in calls]
        assert "getent" not in names, "the cut asks the name service nothing"
        assert {"ip", "systemctl", "pgrep", "logger"} <= set(names), names
        kill = names.index("systemctl")
        before = sum(t for t, _ in calls[:kill])
        one_round = calls[kill][0] + next(t for t, n in calls[kill:] if n == "pgrep") + 1
        logs = sum(t for t, n in calls if n == "logger")
        # The last round begins within 5 s. 2 s for the lock, 3 s for the files.
        assert before + 5 + one_round + logs + 2 + 3 <= limit, (before, one_round, logs, limit)
        # Nothing but the rounds, however many processes there are.
        rounds = names[kill : len(names) - names[::-1].index("pgrep")]
        assert rounds == ["systemctl", "pgrep"] * (len(rounds) // 2), names
        assert took <= 12


@needs_flock
@pytest.mark.parametrize("writer", ["status", "pass"])
def test_a_writer_that_began_before_a_cut_never_puts_ok_back(writer):
    # It holds the fence lock and has read the link as up. The cut does not wait
    # for it. What the writer then writes must say what the cut said.
    body = (
        _GUARD_RUN
        + r"""
printf 'ok
match
100
%s
' "$NO_PATH_JSON" >"$RUN_DIR/guard.state"; path_json_ok() { [ "${1:0:1}" = "{" ]; }; guest_pid() { return 1; }
guest_path() { return 1; }; ip() { :; }; host_addrs() { :; }
eval "$(sed -n '/^write_status() {$/,/^}$/p' "$SCRIPT_FILE")"
tap_state() {
  local v; if [ -e "$T/up" ]; then v=up; else v=down; fi
  if [ "${SLOW:-}" = 1 ] && [ ! -e "$T/read" ]; then touch "$T/read"; until [ -e "$T/go" ]; do command sleep 0.05; done; fi
  echo "$v"
}
link_lock
if [ "$1" = status ]; then
  ( SLOW=1; write_status ) & W=$!
  until [ -e "$T/read" ]; do command sleep 0.05; done
  ( LINK_LOCKED=0; exec 8>&-; guest_cut_now "the cut" )
  touch "$T/go"; wait "$W"
else
  cuts_note
  ( LINK_LOCKED=0; exec 8>&-; guest_cut_now "the cut" )
  write_guard_state ok match '{}' || true; write_status
fi
python3 -c 'import json,sys; s=json.load(open(sys.argv[1])); print(s["guard"]["state"], s["guard"]["reason"], s["tap"])' "$STATUS_DIR/status.json"
head -1 "$RUN_DIR/guard.state"
"""
    )
    out = _ok(_desktop(body, writer, env={"SCRIPT_FILE": str(SCRIPT)})).splitlines()
    assert out == ["failed the cut down", "failed"], out


@needs_flock
@pytest.mark.parametrize(("hold", "why"), [("asleep", "the computer sleeps"), ("leak", "a test found a way out")])
def test_a_held_guest_gets_no_ok(hold, why):
    # Set while the pass is at its end: no cut moved the count yet.
    body = (
        _GUARD_RUN
        + r"""
path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { [ "${1:0:1}" = "{" ]; }; units_refresh() { :; }; sleep_end() { :; }
touch "$RUN_DIR/$1"; rc=0; guard_pass || rc=$?; echo "rc=$rc"; head -2 "$RUN_DIR/guard.state"
"""
    )
    out = _ok(_desktop(body, hold)).splitlines()
    assert out[:2] == ["rc=0", "failed"] and out[2].startswith(why), out


@needs_flock
def test_a_cut_by_another_process_makes_the_pass_check_again():
    # It comes after the pass read the fence. The pass may not raise the link or
    # say ok on what it read before, in server mode too.
    body = (
        _GUARD_RUN
        + r"""
DESKTOP=$1; path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { [ "${1:0:1}" = "{" ]; }; units_refresh() { :; }; rm "$T/up"
link_cut() { rm -f "$T/up"; cuts_move; }; link_connect() { touch "$T/up"; cuts_move; echo connect >>"$CALLS"; }
ns_fingerprint() {
  echo check >>"$CALLS"
  if [ ! -e "$T/once" ]; then touch "$T/once"; ( VERDICT_DEPTH=0; guest_cut_now "another cut" ) >/dev/null; fi
  echo g
}
: >"$CALLS"; rc=0; guard_pass || rc=$?; echo "rc=$rc $(grep -c check "$CALLS") checks, $(grep -c connect "$CALLS") raise"; grep -o '"state": "[a-z]*"' "$RUN_DIR/fence.json"
"""
    )
    for desktop in ("1", "0"):
        out = _ok(_desktop(body, desktop)).splitlines()
        assert out == ["rc=0 2 checks, 1 raise", '"state": "ok"'], out


@needs_flock
@pytest.mark.parametrize(
    ("desktop", "meanwhile", "passes"),
    [
        ("1", "nothing", 1),
        ("1", "event", 2),
        ("1", "link-down", 2),
        ("0", "link-down", 2),
        # Held down: the link belongs there, so no pass is asked for.
        ("1", "stopped", 1),
        ("1", "leak", 1),
    ],
)
def test_the_guard_looks_again_after_what_came_during_its_last_step(desktop, meanwhile, passes):
    body = (
        _GUARD_RUN
        + r"""
DESKTOP=$1
case "$2" in
  nothing) c=: ;; event) c='echo "ab 1" >"$RUN_DIR/net.events"' ;; link-down) c='rm -f "$T/up"' ;;
  stopped) c='rm -f "$T/up"; : >"$STATE/stopped"' ;; leak) c='rm -f "$T/up"; : >"$STATE/leak"; echo failed >"$RUN_DIR/guard.state"' ;;
esac
export T RUN_DIR STATE
{ echo 'if [ "$1" = guard-pass ]; then echo pass >>"$T/passes"; exit 0; fi'; echo "$c"; } >"$T/fake"; BASH_ARGV0=$T/fake
guard_run; grep -c . "$T/passes"
"""
    )
    assert _ok(_desktop(body, desktop, meanwhile)).split() == [str(passes)]


@needs_flock
def test_a_network_change_that_cannot_get_the_lock_still_says_that_it_cut():
    # A pass holds the fence lock. It must not end with ok over this cut.
    body = (
        _GUARD_RUN
        + r"""
( flock 8; touch "$T/held"; command sleep 20 ) 8>"$RUN_DIR/link.lock" & holder=$!
until [ -e "$T/held" ]; do command sleep 0.05; done
echo A >"$RUN_DIR/path.inputs"; path_inputs() { echo B; }; systemctl() { :; }; echo 5 >"$RUN_DIR/cut.count"
cmd_net_changed || true; head -2 "$RUN_DIR/guard.state"; cat "$RUN_DIR/cut.count"; cat "$CALLS"; kill "$holder"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out == ["failed", "the network changed", "6", "lower", "lower", "recorded the network changed"], out


@needs_flock
def test_a_writer_that_froze_with_the_lock_writes_again_after_a_cut():
    # It read guard.state and the tap, and stops right before the rename. The cut
    # waits 2 s for the lock and then writes without it. The writer goes on and
    # puts its old answer over the cut's.
    body = (
        _GUARD_RUN
        + r"""
printf 'ok\nmatch\n100\n{}\n' >"$RUN_DIR/guard.state"; path_json_ok() { [ "${1:0:1}" = "{" ]; }; guest_pid() { return 1; }
guest_path() { return 1; }; ip() { :; }; host_addrs() { :; }
eval "$(sed -n '/^write_status() {$/,/^}$/p' "$SCRIPT_FILE")"
mv() {
  case "${*: -1}" in */status.json) if [ "${FREEZES:-}" = 1 ] && [ ! -e "$T/frozen" ]; then touch "$T/frozen"; until [ -e "$T/go" ]; do command sleep 0.05; done; fi ;; esac
  command mv "$@"
}
( FREEZES=1; write_status ) & W=$!
until [ -e "$T/frozen" ]; do command sleep 0.05; done
guest_cut_now "the cut"; touch "$T/go"; wait "$W"
python3 -c 'import json,sys; s=json.load(open(sys.argv[1])); print(s["guard"]["state"], s["guard"]["reason"], s["tap"])' "$STATUS_DIR/status.json"
"""
    )
    out = _ok(_desktop(body, env={"SCRIPT_FILE": str(SCRIPT)})).splitlines()
    assert out == ["failed the cut down"], out


# One pass that has proven the fence and raises the link, in a process of its
# own, with the real raise and the real cut. Server mode: the cut count is all
# that tells the pass of a cut. The tap is a file, and $T/seen has each change.
_RAISE_AND_CUT = r"""
DESKTOP=0; log() { :; }; logger() { :; }; is_unraid() { return 1; }; ns_exists() { :; }; guest_kill() { echo killed >>"$T/seen"; }
echo up >"$T/tap"; : >"$T/seen"; set_tap() { echo "$1" >"$T/tap"; echo "$1" >>"$T/seen"; }
until_file() { local i; for ((i = 0; i < 400; i++)); do [ ! -e "$T/$1" ] || return 0; command sleep 0.05; done; echo "no $1" >>"$T/seen"; return 1; }
nsx() {
  case "$*" in
    "ip link set $TAP down") set_tap down; [ "${ROLE:-}" != cut ] || touch "$T/cut-lowered" ;;
    "ip link set $TAP up") if [ "$CASE" = begun ] || [ "$CASE" = hangs ]; then touch "$T/raising"; until_file raise-on; fi; set_tap up ;;
    "ip -o link show $TAP") if [ "$(cat "$T/tap")" = up ]; then echo "1: $TAP: <BROADCAST,UP>"; else echo "1: $TAP: <BROADCAST>"; fi ;;
  esac
}
raiser() {
  ROLE=raise; cuts_note; link_lock
  # The pass has looked and found no cut; the raise comes next.
  eval "real_connect() $(declare -f guard_connect | tail -n +2)"
  guard_connect() { if [ "$CASE" = inside ]; then touch "$T/raising"; until_file raise-on; fi; real_connect; }
  rc=0; guard_raise || rc=$?; echo "$rc" >"$T/raise-rc"; link_unlock; touch "$T/raise-over"
}
"""


@needs_flock
@pytest.mark.parametrize("case", ["inside", "begun", "hangs"])
def test_a_raise_and_an_emergency_cut_exclude_each_other(case):
    # inside: the raise comes after the cut read the link as down and before it
    # told anyone. begun: the raise was under way when the cut came. hangs: that
    # raise does not end while the cut waits, so only a guest that is gone is cut.
    body = (
        _RAISE_AND_CUT
        + r"""
CASE=$1
guest_in_ns() { if [ "$CASE" = inside ] && [ "${ROLE:-}" = cut ]; then touch "$T/raise-on"; command sleep 1; fi; }
eval "real_tell() $(declare -f cut_tell | tail -n +2)"
cut_tell() { echo "tells $2, the link is $(cat "$T/tap")" >>"$T/seen"; real_tell "$@"; }
set_tap down; : >"$T/seen"
( raiser ) & R=$!
until_file raising
[ "$CASE" != begun ] || ( until_file cut-lowered; command sleep 0.5; touch "$T/raise-on" ) &
( ROLE=cut; guest_cut_now "the cut" )
echo "after the cut: $(cat "$T/tap")"; touch "$T/raise-on"; wait "$R"
echo "at the end: $(cat "$T/tap") raise=$(cat "$T/raise-rc") $(grep -o '"state": "[a-z]*"' "$RUN_DIR/fence.json")"; cat "$T/seen"
"""
    )
    out = _ok(_desktop(body, case)).splitlines()
    assert out[0] == "after the cut: down", out
    assert out[1].startswith("at the end: down ") and out[1].endswith('"state": "failed"'), out
    told = next(ln for ln in out if ln.startswith("tells"))
    assert ("killed" in out) is (case == "hangs"), out
    if case == "hangs":
        assert told == "tells unreadable, the link is down", out
    else:
        assert told == "tells down, the link is down", out
    if case == "inside":
        assert "up" not in out, "the raise waited for the cut, and then it was refused"
        assert "raise=2" in out[1], out


@needs_flock
def test_a_pass_that_starts_after_a_cut_raises_the_link():
    body = (
        _RAISE_AND_CUT
        + r"""CASE=none; guest_in_ns() { :; }; ( guest_cut_now "the cut" ); ( raiser ); cat "$T/tap" "$T/raise-rc" """
    )
    assert _ok(_desktop(body)).split() == ["up", "0"]


@needs_flock
@pytest.mark.parametrize("cut", ["net-changed", "link-cut"])
def test_a_cut_that_cannot_have_the_fence_lock_excludes_a_raise_too(cut):
    # The pass that raises holds the fence lock. The cut lowers the link first and
    # counts right after it: a raise that ends between the two must not stay.
    body = (
        _RAISE_AND_CUT
        + r"""
CASE=inside; guest_in_ns() { :; }; systemctl() { :; }; load_conf() { :; }; flock() { [ "$2" = 8 ] || [ "${3:-}" != 8 ] || { [ "$1 $2" != "-w 30" ] || set -- -w 1 8; }; command flock "$@"; }
for f in cuts_move cut_tell; do eval "real_$f() $(declare -f $f | tail -n +2)"; done
gap() { if [ "${ROLE:-}" = cut ] && [ ! -e "$T/raise-on" ]; then touch "$T/raise-on"; command sleep 1; fi; }
cuts_move() { gap; real_cuts_move; }; cut_tell() { gap; real_cut_tell "$@"; }
set_tap down; : >"$T/seen"; ( raiser ) & R=$!
until_file raising
case "$1" in
  net-changed) is_desktop() { [ "${ROLE:-}" = cut ]; }; echo A >"$RUN_DIR/path.inputs"; path_inputs() { echo B; }; ( ROLE=cut; cmd_net_changed ) || true ;;
  link-cut) ( ROLE=cut; link_cut ) || true ;;
esac
wait "$R"; echo "$(cat "$T/tap") raise=$(cat "$T/raise-rc")"; grep -c up "$T/seen" || true
"""
    )
    assert _ok(_desktop(body, cut)).splitlines() == ["down raise=2", "0"]


@needs_flock
@pytest.mark.parametrize("file", ["fence.json", "guard.state"])
def test_an_ok_that_froze_before_a_cut_is_taken_back(file):
    # The pass has looked and stops right before the rename. The cut waits 2 s for
    # the lock and then writes without it. The old ok lands over the cut's result.
    body = (
        _GUARD_RUN
        + r"""
FILE=$1; path_json_ok() { [ "${1:0:1}" = "{" ]; }; guest_in_ns() { :; }
mv() {
  case "${*: -1}" in */"$FILE") if [ "${FREEZES:-}" = 1 ] && [ ! -e "$T/frozen" ]; then touch "$T/frozen"; until [ -e "$T/go" ]; do command sleep 0.05; done; fi ;; esac
  command mv "$@"
}
cuts_note
( FREEZES=1; rc=0; guard_ok match '{}' || rc=$?; echo "rc=$rc" ) & W=$!
until [ -e "$T/frozen" ]; do command sleep 0.05; done
guest_cut_now "the cut"; touch "$T/go"; wait "$W"
grep -o '"state": "[a-z]*"' "$RUN_DIR/fence.json"; head -1 "$RUN_DIR/guard.state"
"""
    )
    assert _ok(_desktop(body, file)).splitlines() == ["rc=2", '"state": "failed"', "failed"]


@needs_flock
@pytest.mark.parametrize("desktop", ["1", "0"])
@pytest.mark.parametrize("fails", ["the-write", "the-lock"])
def test_a_pass_whose_ok_cannot_be_written_fails(desktop, fails):
    body = (
        _GUARD_RUN
        + r"""
DESKTOP=$1; FAILS=$2; path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { [ "${1:0:1}" = "{" ]; }; units_refresh() { :; }
case "$FAILS" in
  the-write) eval "real_files() $(declare -f guard_state_files | tail -n +2)"; guard_state_files() { [ "$1" != ok ] || return 1; real_files "$@"; } ;;
  the-lock) ( command flock 7; touch "$T/held"; exec sleep 8 ) 7>"$RUN_DIR/verdict.lock" & until [ -e "$T/held" ]; do command sleep 0.05; done ;;
esac
rc=0; guard_pass || rc=$?; echo "rc=$rc $([ -e "$T/up" ] && echo UP || echo DOWN)"; grep -o '"state.*"reason": "[^"]*"' "$RUN_DIR/fence.json"
"""
    )
    out = _ok(_desktop(body, desktop, fails)).splitlines()
    assert out == ["rc=1 DOWN", '"state": "failed", "reason": "the guard\'s result could not be written"'], out


# A folder where one name cannot be written or deleted, as a full or read-only
# disk: root's tests have no other way, so the calls for that name fail.
_FAILING = r"""
need_root() { :; }; load_conf() { :; }; logger() { :; }; is_unraid() { return 1; }; log() { echo "log $*" >>"$T/log"; }; : >"$T/log"
guest_in_ns() { :; }; guest_pid() { return 1; }; guest_kill() { echo killed >>"$T/calls"; }; : >"$T/calls"
systemctl() { echo "systemctl $*" >>"$T/calls"; }; echo up >"$T/tap"
nsx() { case "$*" in "ip link set $TAP down") echo down >"$T/tap" ;; "ip link set $TAP up") echo up >"$T/tap" ;; "ip -o link show $TAP") if [ "$(cat "$T/tap")" = up ]; then echo "1: $TAP: <UP>"; else echo "1: $TAP: <BROADCAST>"; fi ;; esac; }
# A folder of that name with a file in it: no write, no rm -f, no rename over it.
block() { rm -f "$1"; mkdir -p "$1/x"; }
# One pass of the guard, from its look to the raise.
pass() { cuts_note; sleep_end; link_lock; rc=0; guard_raise || rc=$?; link_unlock; echo "pass=$rc tap=$(cat "$T/tap")"; }
GEN_EXPECT=0; gen_bump() { :; }; guard_gen_own() { :; }; status_path_json() { echo '{}'; }; DESKTOP=0
"""


@needs_flock
def test_an_old_word_of_a_wake_never_ends_the_hold_of_the_next_sleep():
    # It could not be deleted. The guest stays cut off until the real wake.
    body = (
        _FAILING
        + r"""
echo old >"$RUN_DIR/woke"; rm() { local a k=(); for a; do case "$a" in */woke) ;; *) k+=("$a") ;; esac; done; command rm "${k[@]}"; [ "${#k[@]}" = $# ]; }
main sleep; sleep_held && echo held || echo "no hold"; pass; main wake; pass
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out == ["held", "pass=0 tap=down", "pass=0 tap=up"], out


@needs_flock
@pytest.mark.parametrize("fails", ["write", "read-back", "goes-away"])
def test_a_sleep_that_cannot_be_recorded_stops_the_guest(fails):
    # The unit ignores an exit code, and a cut alone ends with the next pass.
    # goes-away: a pass that ends the last sleep deletes the hold of this one.
    body = (
        _FAILING
        + r"""
case "$1" in
  write) uptime_now() { return 1; } ;;
  read-back) ln -s /dev/null "$RUN_DIR/asleep" ;;
  goes-away) eval "real_tell() $(declare -f cut_tell | tail -n +2)"; cut_tell() { rm -f "$RUN_DIR/asleep"; real_tell "$@"; } ;;
esac
main sleep; cat "$T/tap" "$T/calls"
"""
    )
    out = _ok(_desktop(body, fails)).splitlines()
    assert out == ["down", "systemctl stop --no-block cashpilot-vm.service", "killed"], out


@needs_flock
def test_a_sleep_without_a_readable_config_leaves_a_hold():
    body = (
        _FAILING
        + r"""load_conf() { return 1; }; ns_exists() { :; }; main sleep; sleep_held && echo held; cat "$T/tap" """
    )
    assert _ok(_desktop(body)).split() == ["held", "down"]


@needs_flock
def test_the_end_of_a_sleep_leaves_the_hold_of_a_new_one():
    # The computer sleeps again while a pass ends the last sleep.
    body = (
        _FAILING
        + r"""
main sleep; main wake
gen_bump() { ( main sleep ); }; sleep_end; sleep_held && echo held || echo "no hold"
"""
    )
    assert _ok(_desktop(body)).split("\n")[0] == "held"


@needs_flock
def test_a_raise_that_writes_the_number_of_a_cut_does_not_take_the_cut_for_its_own():
    # The raise read the count and stalls before it writes the next one. The cut
    # gets neither lock in time, and writes the same number.
    body = (
        _FAILING
        + r"""
cuts_note
eval "real_write() $(declare -f state_write | tail -n +2)"
state_write() {
  case "$*" in *cut.count) if [ "${SLOW:-}" = 1 ] && [ ! -e "$T/read" ]; then touch "$T/read"; until [ -e "$T/go" ]; do command sleep 0.05; done; fi ;; esac
  real_write "$@"
}
( SLOW=1; link_lock; rc=0; guard_raise || rc=$?; echo "raise=$rc tap=$(cat "$T/tap")"; link_unlock; rc=0; write_guard_state ok match || rc=$?; echo "ok=$rc" ) & W=$!
until [ -e "$T/read" ]; do command sleep 0.05; done
guest_cut_now "the cut"; touch "$T/go"; wait "$W"
"""
    )
    assert _ok(_desktop(body)).splitlines() == ["raise=2 tap=down", "ok=2"]


@needs_flock
def test_a_cut_that_cannot_be_counted_stops_the_guest():
    # Nothing would tell a pass that is under way of it.
    body = (
        _FAILING
        + r"""block "$RUN_DIR/cut.count"; block "$RUN_DIR/cut.marks"; guest_cut_now "the cut"; cat "$T/tap" "$T/calls" """
    )
    assert _ok(_desktop(body)).split() == ["down", "killed"]


@needs_flock
def test_a_leak_that_cannot_be_recorded_kills_the_guest_at_once():
    # The stop alone takes as long as the guest's shutdown, and a pass may
    # connect the guest until then.
    body = _FAILING + r"""STATE=/dev/null; ln -s /dev/null/x "$RUN_DIR/leak"; leak_hold; cat "$T/tap" "$T/calls" """
    out = _ok(_desktop(body)).splitlines()
    assert out[0] == "down" and "systemctl disable -q cashpilot-vm.service" in out, out
    assert out[-2:] == ["systemctl stop --no-block cashpilot-vm.service", "killed"], out


@needs_flock
@pytest.mark.parametrize("fails", ["disk", "both"])
def test_a_desktop_stop_that_cannot_be_recorded_still_stops_the_guest(fails):
    body = (
        _FAILING
        + r"""
DESKTOP=1; write_status() { :; }; guest_qemu_pids() { :; }; systemctl() { case "$*" in *ActiveState*) echo inactive ;; *) echo "systemctl $*" >>"$T/calls" ;; esac; }
state_stage() { return 1; }; [ "$1" = both ] || state_stage() { case "$1" in "$STATE"/*) return 1 ;; esac; mktemp "$RUN_DIR/stage.XXXX"; }
rc=0; desktop_stop 2>/dev/null || rc=$?; echo "rc=$rc $(cat "$T/tap")"; cat "$T/calls"
"""
    )
    out = _ok(_desktop(body, fails)).splitlines()
    assert out == [
        f"rc={1 if fails == 'both' else 0} down",
        "systemctl disable -q --now --no-block cashpilot-vm.service",
    ], out


@needs_flock
def test_a_desktop_stop_that_cannot_get_the_fence_lock_leaves_its_marker():
    body = (
        _FAILING
        + r"""DESKTOP=1; link_lock() { return 1; }; rc=0; desktop_stop 2>/dev/null || rc=$?; stop_held && echo "held $rc $(cat "$T/tap")" """
    )
    assert _ok(_desktop(body)).strip() == "held 1 down"


@needs_flock
def test_an_unraid_stop_that_cannot_be_recorded_takes_the_start_back():
    # Else the guard starts the guest again within a minute.
    body = (
        _FAILING
        + r"""
is_unraid() { return 0; }; echo up >"$RUN_DIR/desired"; guest_stop() { :; }; link_cut() { :; }; state_stage() { return 1; }
( main stop ) 2>/dev/null || echo failed; desired_read
"""
    )
    assert _ok(_desktop(body)).split() == ["failed", "none"]


@needs_flock
def test_a_halt_marker_that_cannot_be_deleted_neither_skips_a_stop_nor_undoes_it():
    body = (
        _FAILING
        + r"""
block "$RUN_DIR/halted"; guest_stop() { echo guest_stop >>"$T/calls"; }
( main stop ) 2>/dev/null; cat "$T/tap" "$T/calls"; : >"$T/calls"
link_lock; legacy_adopt || echo refused; cat "$T/calls"
"""
    )
    out = _ok(_desktop(body)).splitlines()
    assert out == ["down", "systemctl stop cashpilot-vm.service", "guest_stop", "refused"], out


@needs_flock
def test_a_watcher_that_stops_cuts_the_guest_when_its_count_cannot_be_deleted():
    # An old count would read as a quiet network.
    body = (
        _FAILING
        + r"""
echo "ab 3" >"$RUN_DIR/net.events"; rm() { case "$*" in *net.events*) return 1 ;; esac; command rm "$@"; }
main netwatch-stop; echo "$(cat "$T/tap") [$(net_events_read)]"
"""
    )
    assert _ok(_desktop(body)).strip() == "down []"


# A pass that checked network A is under way. A cut comes that can write neither
# its mark nor its count, and then the run folder takes writes again.
_UNTOLD = (
    _FAILING
    + r"""
eval "real_move() $(declare -f cuts_move | tail -n +2)"
cut_mark() { [ "${CUTTING:-}" != 1 ]; }; cuts_move() { [ "${CUTTING:-}" != 1 ] && real_move; }
write_status() { :; }; echo A >"$T/net"; path_inputs() { cat "$T/net"; }; echo A >"$RUN_DIR/path.inputs"
"""
)


@needs_flock
@pytest.mark.parametrize("case", ["net-changed", "net-changed-and-back", "netwatch-stop"])
def test_a_network_cut_that_cannot_be_counted_is_not_undone_by_a_pass(case):
    # The guest is stopped, and the pass is refused too: the network it checked, or
    # the watcher's event count, no longer match.
    body = (
        _UNTOLD
        + r"""
DESKTOP=1; echo "ab 1" >"$RUN_DIR/net.events"; cuts_note; PASS_INPUTS=A; PASS_EVENTS="ab 1"; link_lock
case "$1" in
  netwatch-stop) ( LINK_LOCKED=0; exec 8>&-; CUTTING=1; main netwatch-stop ) ;;
  *) echo "ab 2" >"$RUN_DIR/net.events"; echo B >"$T/net"
    ( LINK_LOCKED=0; exec 8>&-; CUTTING=1; main net-changed ) >/dev/null 2>&1 || true
    if [ "$1" = net-changed ]; then echo "ab 1" >"$RUN_DIR/net.events"; else echo A >"$T/net"; fi ;;
esac
echo "$(cat "$T/tap" "$T/calls" | grep -v systemctl | tr '\n' ' ')$(cuts_current && echo unseen || echo seen)"; rc=0; guard_raise || rc=$?; echo "$rc $(cat "$T/tap")"
"""
    )
    assert _ok(_desktop(body, case)).splitlines() == ["down killed unseen", "2 down"]


@needs_flock
def test_a_cut_without_the_lock_that_cannot_be_counted_stops_the_guest():
    # Nothing else holds the link down here: the pass would connect the guest.
    body = (
        _UNTOLD
        + r"""
cuts_note; link_lock; flock() { [ "$1 $2" != "-w 30" ] || set -- -w 1 "$3"; command flock "$@"; }
( LINK_LOCKED=0; exec 8>&-; CUTTING=1; link_cut ) || echo failed; cat "$T/tap" "$T/calls"
"""
    )
    assert _ok(_desktop(body)).split() == ["failed", "down", "killed"]


@needs_flock
@pytest.mark.parametrize("caller", ["net-changed", "netwatch-stop"])
def test_a_network_cut_whose_link_stays_up_stops_the_guest(caller):
    # A host under load: no call lowers the link. A pass holds the fence lock.
    body = (
        _FAILING
        + r"""
DESKTOP=1; write_status() { :; }; echo ok >"$RUN_DIR/guard.state"; echo A >"$RUN_DIR/path.inputs"; path_inputs() { echo B; }
nsx() { case "$*" in "ip -o link show $TAP") echo "1: $TAP: <UP>" ;; *) return 1 ;; esac; }
( command flock 8; touch "$T/held"; exec sleep 20 ) 8>"$RUN_DIR/link.lock" & holder=$!
until [ -e "$T/held" ]; do command sleep 0.05; done
main "$1" >/dev/null 2>&1 || true; kill "$holder"
grep killed "$T/calls"; [ -e "$RUN_DIR/link.stuck" ] && echo stuck; head -1 "$RUN_DIR/guard.state"; grep -c . "$RUN_DIR/cuts.lines"
"""
    )
    assert _ok(_desktop(body, caller)).split() == ["killed", "stuck", "failed", "1"]


@needs_flock
@pytest.mark.parametrize(("blocked", "killed"), [("cut.marks", False), ("cut.count", False), ("both", True)])
def test_one_record_of_a_cut_is_enough_to_keep_the_guest(blocked, killed):
    body = (
        _FAILING
        + r"""
case "$1" in both) block "$RUN_DIR/cut.marks"; block "$RUN_DIR/cut.count" ;; *) block "$RUN_DIR/$1" ;; esac
cuts_note; ( guest_cut_now "the cut" ) 2>/dev/null; cat "$T/tap" "$T/calls"; cuts_current && echo unseen || echo seen
"""
    )
    assert _ok(_desktop(body, blocked)).split() == (["down", "killed", "unseen"] if killed else ["down", "seen"])


# A clock that moves by what each wait may take, as the script limits it: no call
# outside the script answers, and every lock comes at the end of its wait.
_CLOCK = (
    _FAILING
    + r"""
echo 1000 >"$T/clock"; adv() { local c; c=$(awk -v a="$1" '{printf "%.1f", $1 + a}' "$T/clock"); echo "$c" >"$T/clock"; }
uptime_now() { cat "$T/clock"; }; sleep() { adv "$1"; }
timeout() { local k=0; if [ "$1" = -k ]; then k=$2; shift 2; fi; adv $(($1 + k)); return 124; }
LOCKS=come; flock() { [ "$1" = -w ] || return 1; adv "$2"; [ "$LOCKS" = come ]; }
eval "$(sed -n -e '/^nsx() /p' -e '/^log() {$/,/^}$/p' -e '/^guest_kill() {$/,/^}$/p' -e '/^guest_in_ns() {$/,/^}$/p' "$SCRIPT_FILE")"
unset -f systemctl pgrep logger; mkdir -p "$T/bin"; for n in ip systemctl pgrep logger; do printf '#!/bin/sh\nexit 1\n' >"$T/bin/$n"; done
chmod +x "$T"/bin/*; PATH=$T/bin:$PATH; hash -r; ns_exists() { :; }; net_events_drop() { :; }
status_json() { echo '{}'; }; path_json_ok() { :; }; mkdir -p "$UNIT_DIR" "$CONF_DIR"; : >"$CONF"; units_write
spent() { awk '{print $1 - 1000}' "$T/clock"; }
unit() { sed -n "s/^$2=//p" "$UNIT_DIR/cashpilot-vm-$1.service"; }
"""
)


@needs_flock
@pytest.mark.parametrize("disk", ["writes", "full"])
@pytest.mark.parametrize("locks", ["come", "never"])
@pytest.mark.parametrize("caller", ["proof", "net-down", "netwatch-stop", "sleep", "cut-off"])
def test_what_systemd_ends_by_a_limit_is_over_before_it(caller, locks, disk):
    body = (
        _CLOCK
        + r"""
DESKTOP=1; mkdir -p "$CONF_DIR"; units_write; echo ok >"$RUN_DIR/guard.state"
LIMIT=$(case "$1" in proof) unit proof TimeoutStartSec ;; net-down) unit net TimeoutStopSec ;; netwatch-stop) unit netwatch TimeoutStopSec ;; sleep) unit sleep TimeoutStartSec ;; cut-off) echo "$CUT_LIMIT" ;; esac)
LOCKS=$2; case "$3" in full) cut_mark() { return 1; }; state_write() { return 1; }; STATE=/dev/null; ln -s /dev/null/x "$RUN_DIR/leak" ;; esac
case "$1" in
  proof)
    fence_snapshot() { tap_state >/dev/null; echo "1 1 up"; }; probe_targets() { echo "lan-device 192.168.1.20 80"; }; json_list() { echo '[]'; }
    # The probes take their whole time, and the last one finds a way out.
    selftest_once() { adv $((${PROOF_PROBES:-90} + 15)); SELFTEST_LEAK_WAS=""; selftest_hold_answer "192.168.1.20 80 reached" "$(probe_targets)"; SELFTEST_LINES="FAIL  lan-device 192.168.1.20:80 answered the guest (reached)"; return 1; }
    ( proof_desktop ) ;;
  cut-off) guest_cut_now "the cut" off ;;
  *) ( main "$1" ) ;;
esac >/dev/null 2>&1 || true
echo "$(spent) ${LIMIT:-90}"
"""
    )
    spent, limit = _ok(_desktop(body, caller, locks, disk, env={"SCRIPT_FILE": str(SCRIPT)})).split()
    assert 20 < float(spent) <= int(limit) - (0 if caller == "cut-off" else 5), (spent, limit)


@needs_flock
def test_a_leak_is_held_before_the_proofs_time_is_up():
    # The namespace does not answer. The hold comes within seconds of the answer.
    body = (
        _CLOCK
        + r"""
DESKTOP=1; eval "real_hold() $(declare -f leak_hold | tail -n +2)"
SELFTEST_HOLD_LEAK=1; cuts_move() { [ -e "$STATE/leak" ] || adv 2; }; eval "$(declare -f nsx | sed '1s/nsx/real_nsx/')"
nsx() { [ -e "$STATE/leak" ] || { real_nsx "$@" || true; spent >"$T/before"; return 1; }; return 1; }
selftest_hold_answer "192.168.1.20 80 reached" "lan-device 192.168.1.20 80"; leak_held && echo held; cat "$T/before"
"""
    )
    out = _ok(_desktop(body, env={"SCRIPT_FILE": str(SCRIPT)})).split()
    assert out[0] == "held" and float(out[1]) <= 15, out


def test_the_waits_for_a_proof_follow_its_limit():
    body = r"""
mkdir -p "$UNIT_DIR"; units_write; sed -n 's/^TimeoutStartSec=//p' "$UNIT_DIR/cashpilot-vm-proof.service"
flock() { echo "$2"; }; proof_lock_verify; echo "$START_PROOF_WAIT"
"""
    unit, verify, start = (int(n) for n in _ok(_desktop(body)).split())
    # systemd's own stop timeout of 90 s comes after the unit's limit.
    assert verify > unit and start >= unit + 90 + 20, (unit, verify, start)


def test_the_controls_of_a_proof_end_by_its_deadline():
    body = r"""
nsx() { echo "namespace $NSX_LIMIT" >>"$T/limits"; }; timeout() { echo "host $3" >>"$T/limits"; }; : >"$T/limits"
SECONDS=0; echo "192.168.1.1 53" | PROOF_DEADLINE=40 run_controls
SECONDS=50; echo "192.168.1.1 53" | PROOF_DEADLINE=40 run_controls; cat "$T/limits"
"""
    out = [ln.split() for ln in _ok(_desktop(body)).splitlines()]
    assert [n for n, _ in out] == ["namespace", "host"] and all(0 < int(t) <= 40 for _, t in out), out


_CANARY = r"""
mkdir -p "$T/path"; printf '#!/bin/sh\necho $$ >>"%s/canaries"\nexec sleep 30\n' "$T" >"$T/path/systemd-socket-activate"
chmod +x "$T/path/systemd-socket-activate"; PATH=$T/path:$PATH; : >"$T/canaries"
host_addrs() { echo 192.168.1.10; }; ss() { case "$*" in *47801*) cat "$T/canaries" ;; esac; }
trap 'for p in $(cat "$T/canaries"); do kill "$p" 2>/dev/null || true; done' EXIT
"""


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_the_listeners_of_a_self_test_hold_none_of_its_locks():
    body = (
        _CANARY
        + r"""
exec 6>"$T/l6" 7>"$T/l7" 8>"$T/l8" 9>"$T/l9"; canary_start
for p in $(cat "$T/canaries"); do readlink /proc/"$p"/fd/* | grep -c "$T/l[6-9]" || true; done
"""
    )
    assert _ok(_desktop(body)).split() == ["0", "0"]


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
def test_the_probes_of_a_self_test_hold_none_of_its_locks():
    body = r"""
exec 6>"$T/l6" 7>"$T/l7" 8>"$T/l8" 9>"$T/l9"; canary_start() { :; }; worker_status_ok() { :; }; guest_ssh() { :; }; guest_layers() { :; }
probe_targets() { echo "lan-device 192.168.1.20 80"; }; run_controls() { cat; }
run_probes_from_guest() { cat >/dev/null; readlink /proc/"$BASHPID"/fd/* | grep -c "$T/l[6-9]" >"$T/n" || true; }
selftest_once quiet || true; cat "$T/n"
"""
    assert _ok(_desktop(body)).split() == ["0"]


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
@needs_flock
@pytest.mark.parametrize("how", ["TERM", "INT", "HUP", "error"])
@pytest.mark.parametrize("red", ["", "--prove-red"])
def test_a_verify_that_ends_early_stops_its_listeners(how, red):
    body = (
        _CANARY
        + r"""
need_root() { :; }; load_conf() { :; }; guest_pid() { echo 1; }; tap_up() { :; }; tap_state() { echo up; }; nsx() { :; }; ipt() { :; }
guard_pass() { :; }; write_status() { :; }; echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"
probe_targets() { touch "$T/probing"; command sleep 0.5; }; run_controls() { [ "$HOW" != error ] || die "it failed"; command sleep 0.5; }
# A group of its own: INT goes to all of it, as Ctrl-C does, and the others to verify alone.
HOW=$1; set -m; ( trap - EXIT; set +m; selftest_once() { canary_start; probe_targets; run_controls; command sleep 3; }; cmd_verify $2 ) >/dev/null 2>&1 & V=$!
set +m; for _ in $(seq 100); do [ ! -e "$T/probing" ] || break; command sleep 0.05; done
case "$1" in error) ;; INT) builtin kill -s INT -- "-$V" ;; *) kill -s "$1" "$V" ;; esac; wait "$V" || true
for p in $(cat "$T/canaries"); do case "$(ps -o stat= -p "$p" || true)" in "" | Z*) echo gone ;; *) echo listens ;; esac; done
"""
    )
    assert _ok(_desktop(body, how, red)).split() == ["gone", "gone"]


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_the_kill_has_its_own_limits_whoever_calls_it():
    body = (
        _CLOCK
        + r"""
LOG=$T/asked; : >"$LOG"; lim() { echo "$1 $2" >>"$LOG"; adv $(($1 + 2)); return 124; }
guest_kill || echo failed; grep pgrep "$LOG" | sort -u; spent; name_service() { echo "asked ${CUT_NOW:-0}"; }
guest_qemu_pids() { name_service x >&2; }; { guest_kill || true; } 2>&1 | sort -u
"""
    )
    out = _ok(_desktop(body, env={"SCRIPT_FILE": str(SCRIPT)})).splitlines()
    assert out[:2] == ["failed", "2 pgrep"] and float(out[2]) <= 13.5 and out[3] == "asked 1", out


@pytest.mark.skipif(sys.platform != "linux", reason="reads /proc")
def test_the_kill_leaves_a_process_that_took_the_guests_number():
    # The guest ended after the list was read, and its number is another's now.
    body = (
        _STAND_IN_QEMU
        + r"""
is_unraid() { return 1; }; systemctl() { :; }; log() { :; }; guest_launch_uid() { return 1; }
Q=$(stand_in); command sleep 30 & O=$!; kill() { echo "kill $*" | sed -e "s/$Q/guest/" -e "s/$O/other/"; builtin kill "$@"; }
guest_qemu_pids() { [ -e "$T/listed" ] || { touch "$T/listed"; echo "$Q"; echo "$O"; }; }
guest_kill; builtin kill "$O"
"""
    )
    assert _ok(_desktop(body)).splitlines() == ["kill -9 guest"]


@pytest.mark.parametrize(("fails", "log"), [(0, False), (1, False), (9, True)])
def test_a_stop_that_systemd_does_not_take_is_asked_again_and_said(fails, log):
    body = r"""
is_unraid() { return 1; }; sleep() { :; }; log() { echo "log $*"; }; echo 0 >"$T/n"
systemctl() { local n; n=$(($(cat "$T/n") + 1)); echo "$n" >"$T/n"; [ "$n" -gt "$FAILS" ]; }
FAILS=$1; guest_unit_stop; cat "$T/n"
"""
    out = _ok(_desktop(body, str(fails))).splitlines()
    assert out[-1] == str(min(fails + 1, 2)), out
    assert any(ln.startswith("log FAILED") for ln in out) is log, out


@needs_flock
@pytest.mark.parametrize("desktop", ["1", "0"])
def test_a_drift_repair_without_the_guests_network_fails_the_pass(desktop):
    body = (
        _GUARD_DESKTOP
        + r"""
DESKTOP=$1; touch "$T/up"; path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { [ "${1:0:1}" = "{" ]; }; units_refresh() { :; }
ns_fingerprint() { if [ -e "$T/written" ]; then echo g; else echo drifted; fi; }; apply_ns_rules() { touch "$T/written"; }; net_up() { return 1; }
rc=0; guard_pass || rc=$?; echo "rc=$rc $(tap_state)"; grep -o '"state": "[a-z]*"' "$RUN_DIR/fence.json"
"""
    )
    assert _ok(_desktop(body, desktop)).splitlines() == ["rc=1 down", '"state": "failed"']
