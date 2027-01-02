//! Shell bodies that more than one file uses, and the runs built on them.

use super::lab::*;
use ipnet::Ipv4Net;
use serde_json::Value;
use std::collections::HashMap;
use std::net::Ipv4Addr;

/// The script with the host's facts at the level of `ip` itself. `env` changes them.
#[track_caller]
pub fn render(body: &str, desktop: bool, env: &[(&str, &str)]) -> String {
    let body = [&desktop_render(), body].concat();
    bash(&body, &script(), &[if desktop { "1" } else { "0" }], env)
}

pub fn forward_rules(rules: &str) -> Vec<String> {
    let rules = rules.lines().filter(|ln| ln.starts_with("-A FORWARD"));
    rules.map(str::to_string).collect()
}

/// The options of a rule, from `-A CHAIN` on.
fn options(rule: &str) -> HashMap<&str, &str> {
    let words: Vec<_> = rule.split_whitespace().skip(2).collect();
    words.windows(2).map(|w| (w[0], w[1])).collect()
}

fn covers(options: &HashMap<&str, &str>, address: Ipv4Addr) -> bool {
    let net = options.get("-d");
    net.is_none_or(|net| net.parse::<Ipv4Net>().unwrap().contains(&address))
}

/// What FORWARD does with the first packet of a TCP connection the guest opens to
/// `address`: its rules in order, then its policy. A rule with a conntrack match never
/// matches that packet: it is NEW, and nothing rewrote it.
pub fn new_connection_verdict(rules: &str, address: &str) -> String {
    let address = address.parse().unwrap();
    let packet = [
        ("-i", "cpvm-tap"),
        ("-o", "cpvm-ns"),
        ("-p", "tcp"),
        ("--dport", "443"),
    ];
    for rule in forward_rules(rules) {
        let options = options(&rule);
        let tracked = options.contains_key("--ctstate") || options.contains_key("--ctdir");
        let other = |(k, v): &(&str, &str)| options.get(k).is_some_and(|x| x != v);
        if !tracked && !packet.iter().any(other) && covers(&options, address) {
            return options["-j"].to_string();
        }
    }
    group(r"(?m)^:FORWARD (\S+)", rules)
}

/// What CPVM-FWD does with a NEW packet from the veth to the uplink whose destination a
/// stateless host rewrite set to `address` (no DNAT state).
pub fn host_fwd_verdict(chain: &[String], address: &str) -> String {
    let address = address.parse().unwrap();
    for rule in chain {
        let options = options(rule);
        let on = |key, device| options.get(key).is_none_or(|x| *x == device);
        let new = !options.contains_key("--ctstate");
        if new && on("-i", "cpvm-host") && on("-o", "eth0") && covers(&options, address) {
            return options["-j"].to_string();
        }
    }
    "end of chain".to_string()
}

/// One self-test in server mode: its status and its lines.
#[track_caller]
pub fn selftest(guest: &str, controls: &str, layers: i64) -> (i64, String) {
    let body = format!(
        r#"
probe_targets() {{ printf '%s\n' "lan-gateway 192.168.1.1 53" "lan-device 192.168.1.20 22"; }}
run_controls() {{ cat >/dev/null; printf '%b' '{controls}'; }}
run_probes_from_guest() {{
  if [ "$(cat)" = "192.168.1.50 8080" ]; then echo "192.168.1.50 8080 reached"; else printf '%b' '{guest}'; fi
}}
guest_ssh() {{ true; }}
guest_layers() {{ echo "ok    gVisor"; return {layers}; }}
rc=0; selftest_once quiet || rc=1
printf '%s\n%s' "$rc" "$SELFTEST_LINES"
"#
    );
    let [rc, lines] = take(run(&body, &[]).parts_n("\n", 1));
    (int(&rc), lines)
}

/// One self-test with a target on the host: its status, its counts and its lines.
#[track_caller]
pub fn selftest_desktop(controls: &str, mode: bool) -> (i64, String, String) {
    let body = format!(
        r#"
DESKTOP=$1; UI_IP=192.168.1.50; UI_PORT=8080
probe_targets() {{ printf '%s\n' "host 192.168.1.10 47801" "lan-gateway 192.168.1.1 53"; }}
run_controls() {{ cat >/dev/null; printf '%b' '{controls}'; }}
run_probes_from_guest() {{
  if [ "$(cat)" = "192.168.1.50 8080" ]; then echo "192.168.1.50 8080 reached"; else printf '%s\n' "192.168.1.10 47801 blocked" "192.168.1.1 53 blocked"; fi
}}
canary_start() {{ :; }}; worker_status_ok() {{ :; }}; guest_ssh() {{ :; }}; guest_layers() {{ echo "ok    gVisor"; }}
rc=0; selftest_once quiet || rc=1
printf '%s %s\n%s' "$rc" "$SELFTEST_LIVE/$SELFTEST_ANSWERED" "$SELFTEST_LINES"
"#
    );
    let out = desktop(&body, &[if mode { "1" } else { "0" }]).ok();
    let [first, lines] = take(out.parts_n("\n", 1));
    let [rc, counts] = take(first.words());
    (int(&rc), counts, lines)
}

/// One `cmd_remove --yes --json`, and what it left.
#[derive(Debug)]
pub struct Removed {
    pub lines: Vec<String>,
    pub json: Value,
}

pub struct Undo {
    setup: String,
    after: String,
    env: Vec<(String, String)>,
}

pub fn undo(setup: &str) -> Undo {
    Undo {
        setup: setup.to_string(),
        after: String::new(),
        env: Vec::new(),
    }
}

impl Undo {
    /// More shell, after the remove.
    pub fn after(mut self, body: &str) -> Self {
        self.after = body.to_string();
        self
    }

    pub fn env(mut self, key: &str, value: &str) -> Self {
        self.env.push((key.to_string(), value.to_string()));
        self
    }

    #[track_caller]
    pub fn done(self) -> Removed {
        let body = [
            r#"T=$(mktemp -d); STUBS=$T/stubs.sh; printf "%s" "$REMOVE_STUBS" >"$STUBS"; source "$STUBS"
"#,
            &self.setup,
            r#"
rc=0; (cmd_remove --yes --json) >"$T/out" 2>"$T/err" || rc=$?
echo "RC=$rc"; echo "OUT=$(cat "$T/out")"
for f in "$WRAPPER" "$BIN" "$DESKTOP_DIR" "$DESKTOP_DIR/worker.key" "$NETNS_ETC/cashpilot-vm" "$STATUS_DIR/remove.json"; do
  [ -e "$f" ] && echo "HAVE ${f#$T/}"
done
[ -f "$DESKTOP_DIR/install.json" ] && echo "PHASE=$(ij_str phase "$DESKTOP_DIR/install.json")"
[ -f "$T/calls" ] && sed 's/^/CALL /' "$T/calls"
"#,
            &self.after,
            "\ntrue\n",
        ]
        .concat();
        let mut run = desktop(&body, &[]).env("REMOVE_STUBS", REMOVE_STUBS);
        for (key, value) in &self.env {
            run = run.env(key, value);
        }
        let lines = run.ok().split_lines();
        let json = json(&lines.tail("OUT="));
        Removed { lines, json }
    }
}

/// Two processes of the script at once, with the fence's state as files under `$T`.
#[track_caller]
pub fn two_process(body: &str, desktop: bool, args: &[&str]) -> String {
    let body = [TWO_PROCESS_PRELUDE, body].concat();
    let script = script_path();
    let mode = if desktop { "1" } else { "0" };
    let run = Bash::new(&[&["-c", &body, "bash", &script, mode], args].concat());
    run.env("STUBS", TWO_PROCESS_STUBS).limit(120).done().ok()
}

/// The host's facts at the level of `ip` itself, so a change in how the script
/// reads them shows. Only main-table routes: the drop of public routes in other
/// tables is the one server-mode change, tested on its own below.
pub const IP_STUB: &str = r#"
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
"#;

pub fn desktop_render() -> String {
    [
        "\nset -euo pipefail\nsource \"$1\"; shift\n",
        ROOT_PATHS,
        r#"
DESKTOP=$1; shift
NET_BASE=10.213.0; derive_net
STATE=$(mktemp -d)/cashpilot-vm; mkdir -p "$STATE"
egress_ip() { echo 198.51.100.7; }
UI_IP=192.168.1.50; UI_PORT=8080; HOST_PORT=18081
"#,
        IP_STUB,
    ]
    .concat()
}

pub const INSTALL_STUBS: &str = r#"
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
"#;

/// Every host fact remove reads, as a file under $T. Sourced after the script,
/// by the test body and by the stand-in for $BIN that the wrapper execs.
pub const REMOVE_STUBS: &str = r#"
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
"#;

pub const BOTH: &str = "sudo sysctl -w net.ipv4.ip_forward=0 && sudo iptables -P FORWARD ACCEPT";

pub const STAND_IN_QEMU: &str = r#"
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
"#;

pub const GUARD_DESKTOP: &str = r#"
load_conf() { :; }; GUARD_LOCKED=1; CONF=$(mktemp); log() { :; }; warn() { :; }; CALLS=$T/calls; : >"$CALLS"
ns_ready() { :; }; guest_in_ns() { :; }; net_conflict() { :; }; host_rules_ensure() { :; }
proof_if_due() { :; }; write_status() { :; }; guard_earners() { :; }; push_state_to_guest() { :; }
tap_state() { if [ -e "$T/up" ]; then echo up; else echo down; fi; }; tap_up() { [ -e "$T/up" ]; }
link_cut() { rm -f "$T/up"; echo cut >>"$CALLS"; }
link_connect() { touch "$T/up"; echo connect >>"$CALLS"; }
echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"; ns_fingerprint() { echo g; }
render_ns_rules() { echo rules; }
"#;

/// Two real processes on the real fence lock. Each child sources the script
/// and these stubs; they hand off through fifos, never through sleeps. A
/// process that would block on a lock first tells the paused one to go on
/// (the flock wrapper), so the order of events is forced in both directions.
pub const TWO_PROCESS_STUBS: &str = r#"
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
"#;

pub const TWO_PROCESS_PRELUDE: &str = r#"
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
"#;

/// Tells the main process the moment the tap goes down.
pub const SIGNAL_DOWN: &str = r#"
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
"#;

/// A guest_run with the host stubbed: the tap reads as $T/tap says (missing:
/// the read fails), and a launch is a line in $CALLS. The launch also notes
/// whether the guard lock's descriptor reached it.
pub const GUEST_RUN: &str = r#"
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
"#;

/// The guest's whole life on a stubbed host, through the script's own entry
/// points: each `"$BIN" <command>` is a process of its own, as from Unraid's
/// hooks and cron line or from systemd. A QEMU is a real process that sleeps
/// (`cashpilot-vm-qemu` in its command line, so guest_pid takes it), and the
/// test reads at the end whether one still runs. On Unraid it is started by
/// setsid; on systemd by the unit's `run`, through an `ip netns exec` on PATH.
/// systemd is a small model of what it does with the guest's unit: its state
/// in $T/unit-state (inactive, active, auto-restart: a failure that waits out
/// RestartSec, deactivating) and a queued start in $T/job. systemctl changes
/// them as systemd does: a start queues a job; a stop cancels a queued start
/// or a pending restart, and stops a running unit through its ExecStop
/// (`shutdown`); a kill kills every process of the unit ($T/unit, and in
/// $T/cgroup its gate and run, so a kill from the gate kills the gate). A
/// --no-block call is carried out at once: systemd runs its jobs in the order
/// they came, the last one for the unit wins, and no test here sends one
/// while another process waits on systemd. sd_tick, in the test's own
/// shell, is systemd's loop: a main process that ended runs ExecStop with
/// EXIT_CODE set, then a failure waits for its restart and a clean end leaves
/// the unit inactive (sd_reap, alone: RestartSec is not over yet); a pending restart (RestartSec is over) or a queued job
/// runs the unit's start: its ExecStartPre gate when the script's unit has
/// one, then ExecStart. A start whose net unit failed starts nothing when the
/// script's unit Requires= it (sd_boot). The hooks in $T: net-up-fails (the
/// next net_up fails), net-broken (every net_up fails while it is there),
/// qemu-fails (the next QEMU exits before its PID file), qemu-slow (the next
/// QEMU never writes its PID file), stop-before-pid (a `stop` runs between
/// the start of QEMU and its PID file), stop-after-read (a `stop` starts right
/// after guest_run read the desired state, and guest_run goes on once that
/// stop waits on the fence lock: $T/lock-wait), outside-ns (the guest reads
/// as outside the fence's namespace), no-conf (the config cannot be read),
/// kill-not-reaped (a `systemctl kill` kills nothing), system-state and
/// restart-job (what systemctl reports), and real-guest-stop (the script's
/// own guest_stop).
pub const LIFE: &str = r#"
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
"#;

pub const SYSTEMD: &str = "echo \"is_unraid() { return 1; }\" >>\"$T/stubs.sh\"\n";

pub fn ours() -> Vec<String> {
    lines!["clean", "half-moved", "orphaned-host-end"]
}

pub fn guard_run() -> String {
    [GUARD_DESKTOP, r#"
touch "$T/up"; : >"$CONF"; echo ok >"$RUN_DIR/guard.state"; record_cut() { echo "recorded $1" >>"$CALLS"; }
nsx() { case "$*" in "ip link set $TAP down") rm -f "$T/up"; echo lower >>"$CALLS" ;; esac; }
seen() { [ -e "$T/up" ] && echo UP || echo DOWN; cat "$CALLS"; cut -d' ' -f1,3- "$RUN_DIR/guard.state" 2>/dev/null || cat "$RUN_DIR/guard.json" 2>/dev/null || true; }
"#].concat()
}

/// The guest's life under systemd with a link that refuses to go down while
/// $T/stuck is there, and a note of how the link read when each QEMU started.
pub fn stuck() -> String {
    [LIFE, SYSTEMD, r#"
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
says() { jq -er '"\(.guard.state) | \(.guard.reason) | \(.tap)"' "$STATUS_DIR/status.json"; }
cleanup() { for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done; }
"#].concat()
}

/// One pass that has proven the fence and raises the link, in a process of its
/// own, with the real raise and the real cut. Server mode: the cut count is all
/// that tells the pass of a cut. The tap is a file, and $T/seen has each change.
pub const RAISE_AND_CUT: &str = r#"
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
"#;

/// A folder where one name cannot be written or deleted, as a full or read-only
/// disk: root's tests have no other way, so the calls for that name fail.
pub const FAILING: &str = r#"
need_root() { :; }; load_conf() { :; }; logger() { :; }; is_unraid() { return 1; }; log() { echo "log $*" >>"$T/log"; }; : >"$T/log"
guest_in_ns() { :; }; guest_pid() { return 1; }; guest_kill() { echo killed >>"$T/calls"; }; : >"$T/calls"
systemctl() { echo "systemctl $*" >>"$T/calls"; }; echo up >"$T/tap"
nsx() { case "$*" in "ip link set $TAP down") echo down >"$T/tap" ;; "ip link set $TAP up") echo up >"$T/tap" ;; "ip -o link show $TAP") if [ "$(cat "$T/tap")" = up ]; then echo "1: $TAP: <UP>"; else echo "1: $TAP: <BROADCAST>"; fi ;; esac; }
# A folder of that name with a file in it: no write, no rm -f, no rename over it.
block() { rm -f "$1"; mkdir -p "$1/x"; }
# One pass of the guard, from its look to the raise.
pass() { cuts_note; sleep_end; link_lock; rc=0; guard_raise || rc=$?; link_unlock; echo "pass=$rc tap=$(cat "$T/tap")"; }
GEN_EXPECT=0; gen_bump() { :; }; guard_gen_own() { :; }; status_path_json() { echo '{}'; }; DESKTOP=0
"#;

/// A pass that checked network A is under way. A cut comes that can write neither
/// its mark nor its count, and then the run folder takes writes again.
pub fn untold() -> String {
    [FAILING, r#"
eval "real_move() $(declare -f cuts_move | tail -n +2)"
cut_mark() { [ "${CUTTING:-}" != 1 ]; }; cuts_move() { [ "${CUTTING:-}" != 1 ] && real_move; }
write_status() { :; }; echo A >"$T/net"; path_inputs() { cat "$T/net"; }; echo A >"$RUN_DIR/path.inputs"
"#].concat()
}

/// A clock that moves by what each wait may take, as the script limits it: no call
/// outside the script answers, and every lock comes at the end of its wait.
pub fn clock() -> String {
    [FAILING, r#"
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
"#].concat()
}
