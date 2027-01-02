//! The self-test and the proof: what counts as blocked, as a leak and as no proof.

use super::lab::*;
use super::stubs::*;
use std::sync::{Mutex, PoisonError};

const PROOF: &str = r#"
echo yes >"$STATE/provisioned"; echo 4 >"$RUN_DIR/gen"; echo 7 >"$RUN_DIR/cut.count"; CALLS=$T/calls; : >"$CALLS"
tap_up() { :; }; tap_state() { echo up; }; log() { :; }; write_status() { :; }; guard_cut() { echo "cut $1" >>"$CALLS"; }
selftest_once() { SELFTEST_LINES=$LINES; [ "$MOVE" = yes ] && { link_lock; gen_bump; link_unlock; }; [ "$RC" = 0 ]; }
"#;

const RED_RUN: &str = r#"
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
"#;

const CANARY: &str = r#"
mkdir -p "$T/path"; printf '#!/bin/sh\necho $$ >>"%s/canaries"\nexec sleep 30\n' "$T" >"$T/path/systemd-socket-activate"
chmod +x "$T/path/systemd-socket-activate"; PATH=$T/path:$PATH; : >"$T/canaries"
host_addrs() { echo 192.168.1.10; }; ss() { case "$*" in *47801*) cat "$T/canaries" ;; esac; }
trap 'for p in $(cat "$T/canaries"); do kill "$p" 2>/dev/null || true; done' EXIT
"#;

#[test]
fn selftest_passes_only_on_explicit_blocks() {
    let live = r"192.168.1.1 53 live\n192.168.1.20 22 live\n";
    let (rc, lines) = selftest(
        r"192.168.1.1 53 blocked\n192.168.1.20 22 blocked\n",
        live,
        0,
    );
    assert_eq!(rc, 0, "{lines:?}");
    // A target the guest got no result for fails, never passes by default.
    let (rc, lines) = selftest(r"192.168.1.1 53 blocked\n", live, 0);
    assert_eq!(rc, 1);
    assert!(lines.contains("FAIL  lan-device 192.168.1.20:22 no result"));
    // The fence drops silently, so a refusal came from past it.
    let (rc, lines) = selftest(
        r"192.168.1.1 53 refused\n192.168.1.20 22 blocked\n",
        live,
        0,
    );
    assert_eq!(rc, 1);
    assert!(lines.contains("FAIL  lan-gateway 192.168.1.1:53 answered the guest (refused)"));
    // A local error holds no leak, but it still fails.
    let (rc, lines) = selftest(
        r"192.168.1.1 53 error:Network_is_unreachable\n192.168.1.20 22 blocked\n",
        live,
        0,
    );
    assert_eq!(rc, 1);
    assert!(lines.contains(
        "FAIL  lan-gateway 192.168.1.1:53 answered the guest (error:Network_is_unreachable)"
    ));
}

#[test]
fn the_saved_selftest_includes_the_layers() {
    let live = r"192.168.1.1 53 live\n192.168.1.20 22 live\n";
    let (rc, lines) = selftest(
        r"192.168.1.1 53 blocked\n192.168.1.20 22 blocked\n",
        live,
        1,
    );
    assert_eq!(rc, 1);
    assert!(lines.contains("ok    gVisor"));
}

#[test]
fn an_abandoned_red_test_hold_is_not_live() {
    let out = run(
        r#"RUN_DIR=$(mktemp -d); now=$(date +%s);echo "$$ $now" >"$RUN_DIR/hold"; hold_is_live && echo live || echo gone;echo "$$ $((now - 3600))" >"$RUN_DIR/hold"; hold_is_live && echo live || echo gone;sleep 0 & dead=$!; wait; echo "$dead $now" >"$RUN_DIR/hold"; hold_is_live && echo live || echo gone;echo junk >"$RUN_DIR/hold"; hold_is_live && echo live || echo gone"#,
        &[],
    );
    assert_eq!(out.words(), ["live", "gone", "gone", "gone"]);
}

#[test]
fn the_uis_own_address_and_port_is_not_a_forbidden_target() {
    // A UI on this host listens on one of its addresses: the guest may reach
    // exactly that address and port, which the self-test checks apart.
    let out = run(
        r#"UI_IP=192.168.1.10; UI_PORT=8080; ss() { echo "LISTEN 0 4096 0.0.0.0:8080 0.0.0.0:*"; };ip() { :; }; probe_targets | grep '^host '"#,
        &[],
    );
    assert_eq!(out.parts("\n")[..1], ["host 100.101.102.103 8080"]);
    assert!(!out.contains("192.168.1.10 8080"));
}

fn a_selftest_request_waits_out_the_gap_instead_of_vanishing(age: i64, ran: bool) {
    // The UI accepted the request, so it must run on the first pass after
    // the 5-minute gap, not be deleted unrun.
    let out = run(
        r#"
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
"#,
        &[&age.to_string()],
    );
    assert_eq!(
        out.words(),
        if ran {
            lines!["1", "1"]
        } else {
            lines!["0", "0"]
        }
    );
}

cases!(a_selftest_request_waits_out_the_gap_instead_of_vanishing {
    age_60_not_ran(60, false);
    age_400_ran(400, true);
});

#[test]
fn the_red_tests_host_exception_is_only_for_the_vms_link() {
    // Without -i, the ACCEPT would let every interface skip the host's INPUT rules.
    let text = script_text();
    let rule = text
        .split_lines()
        .iter()
        .find(|line| line.contains("CPVM-IN 1") && line.contains("cpvm:red-test"))
        .unwrap()
        .to_string();
    assert!(rule.contains(r#"-i "$VETH_HOST""#));
}

fn verify_json_prove_red_prints_only_json_and_counts_the_red_run(answered: bool, ok: bool) {
    let out = run(
        r#"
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
"#,
        &[if answered { "yes" } else { "no" }],
    );
    let lines = out.trim().split_lines();
    assert_eq!(lines.len(), 2, "{out:?}");
    assert_eq!(json(&lines[0])["ok"], ok);
    assert_eq!(lines[1], if ok { "RC=0" } else { "RC=1" });
}

cases!(verify_json_prove_red_prints_only_json_and_counts_the_red_run {
    answered_ok(true, true);
    not_answered_not_ok(false, false);
});

fn the_red_run_reports_the_fence_back_only_when_it_reads_back(left: &str, ok: bool) {
    // The tap stays up while the fence is open, so only the fence itself can
    // say it is back, and a guard pass that failed checked nothing.
    let out = run(
        r#"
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
"#,
        &[left],
    );
    assert_eq!(out.trim(), if ok { "RC=0" } else { "RC=1" });
}

cases!(the_red_run_reports_the_fence_back_only_when_it_reads_back {
    none_ok("none", true);
    drift_not_ok("drift", false);
    host_rule_not_ok("host-rule", false);
    cut_not_ok("cut", false);
    guard_failed_not_ok("guard-failed", false);
    // The host's chains cannot be read: the xtables lock timed out.
    lock_timeout_not_ok("lock-timeout", false);
});

#[test]
fn the_ui_is_not_a_forbidden_target_on_the_lan_either() {
    // A UI on the LAN gateway or on a neighbour answers the guest on its port by
    // design. That tuple must not count as a leak, but its other ports do.
    let out = run(
        r#"
UI_IP=192.168.1.50; UI_PORT=443; ss() { :; }
ip() {
  case "$*" in
    "-4 route show default") echo "default via 192.168.1.50 dev eth0" ;;
    "-4 neigh show"*) echo "192.168.1.60 dev eth0 lladdr 00:11:22:33:44:55 REACHABLE" ;;
    *) return 1 ;;
  esac
}
probe_targets
"#,
        &[],
    );
    assert!(!out.contains("192.168.1.50 443"));
    assert!(out.contains("lan-gateway 192.168.1.50 80"));
    assert!(out.contains("lan-device 192.168.1.60 443"));
}

fn the_lan_gateway_target_is_the_address_after_via_or_none(route: &str, gw: Option<&str>) {
    // A point-to-point default (a full-tunnel VPN, PPPoE) has no gateway. Its
    // device name is no address: the guest's probe fails locally with an error,
    // the proof reads that as an answer and holds the guest down as a leak.
    let out = run(
        r#"
ROUTE=$1; ss() { :; }
ip() {
  case "$*" in
    "-4 route show default") echo "$ROUTE" ;;
    *) return 1 ;;
  esac
}
probe_targets | grep '^lan-gateway ' || true
"#,
        &[route],
    );
    let want: Vec<_> = gw.map_or(Vec::new(), |gw| {
        [53, 80, 443]
            .map(|port| format!("lan-gateway {gw} {port}"))
            .to_vec()
    });
    assert_eq!(out.split_lines(), want);
}

cases!(the_lan_gateway_target_is_the_address_after_via_or_none {
    default_dev_wg0_scope_link_gw_none("default dev wg0 scope link", None);
    default_nhid_12_via_192_168_1_1_dev_gw_192_168_1_1("default nhid 12 via 192.168.1.1 dev eth0 proto dhcp", Some("192.168.1.1"));
    default_via_192_168_1_1_dev_eth0_gw_192_168_1_1("default via 192.168.1.1 dev eth0", Some("192.168.1.1"));
});

fn a_plain_verify_holds_the_guard_lock_through_its_probes(json_out: bool) {
    // Without it, a plain verify that runs during a red run reports the open
    // fence as a leak, and saves that for the UI.
    let out = run(
        r#"
JSON=$1; CALLS=$(mktemp)
need_root() { :; }; load_conf() { :; }; guest_pid() { echo 1; }; tap_up() { :; }; save_selftest() { :; }
RUN_DIR=$(mktemp -d); echo 1 >"$RUN_DIR/cut.count"; tap_state() { echo up; }
flock() { echo "flock $*" >>"$CALLS"; }
selftest_once() { echo "probes locked=$GUARD_LOCKED" >>"$CALLS"; SELFTEST_LINES=ok; }
if [ "$JSON" = yes ]; then cmd_verify --json >/dev/null; else cmd_verify >/dev/null; fi
cat "$CALLS"
"#,
        &[if json_out { "yes" } else { "no" }],
    );
    // The guard lock, the proof lock, and a look at the cut count before
    // and after the probes, under tries of the fence lock.
    assert_eq!(
        out.split_lines(),
        [
            "flock -w 50 9",
            "flock -w 400 7",
            "flock -n 8",
            "probes locked=1",
            "flock -n 8"
        ]
    );
}

cases!(a_plain_verify_holds_the_guard_lock_through_its_probes {
    not_json_out(false);
    json_out(true);
});

#[test]
fn a_selftest_with_no_live_control_is_not_green() {
    let (rc, lines) = selftest("192.168.1.1 53 blocked\n192.168.1.20 22 blocked\n", "", 0);
    assert_eq!(rc, 1);
    assert!(lines.contains("FAIL  no forbidden target answered from outside the fence"));
}

#[test]
fn the_red_run_voids_the_proof_and_the_guards_ok_before_it_opens_the_fence() {
    // While the fence is open, status.json must not show the current gen's
    // green proof and the guard's ok. Under the fence lock the red run takes
    // to open it, gen moves and the guard state and status are rewritten
    // first.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "guard failed locked=1 gen=4",
            "status locked=1 gen=4",
            "open locked=1"
        ],
        "{out:?}"
    );
}

#[test]
fn the_red_run_never_lets_go_of_the_lock_while_the_fence_is_open() {
    // A plain verify waiting for the lock got in between the red run letting
    // go and the guard pass taking it, and probed the open fence (our test
    // host, 14 false FAIL lines). The red run takes the lock once, and its
    // repair and green run run under it.
    let out = run(
        r#"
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
"#,
        &[],
    );
    // A proof that runs now ends first, so nothing probes the open fence.
    // The open is a change of the fence: under the fence lock, let go before the probes.
    // The guard's result, which then says failed.
    // The green run looks at the cut count before and after its probes.
    assert_eq!(
        out.split_lines(),
        [
            "flock -w 50 9",
            "flock -w 400 7",
            "flock -w 30 8",
            "flock -w 2 10",
            "probes locked=1",
            "guard_pass locked=1",
            "flock -n 8",
            "probes locked=1",
            "flock -n 8",
            "RC=0"
        ]
    );
}

fn nothing_is_asked_of_the_guest_beside_a_red_run_or_a_verify(busy: &str) {
    // A red run has the fence open: no probe for the UI then.
    let out = run(
        r#"
CALLS=$(mktemp); load_conf() { :; }; RUN_DIR=$(mktemp -d); echo yes >"$STATE/provisioned"; tap_up() { :; }
[ "$1" = no ] || run_mark "$RUN_DIR/$1"
guest_ssh() { cat >/dev/null 2>&1 || true; }; push_state_to_guest() { :; }
proof_start() { echo probes >>"$CALLS"; }; log() { :; }
guard_after </dev/null; grep -c probes "$CALLS" || true
"#,
        &[busy],
    );
    assert_eq!(out.words(), [if busy == "no" { "1" } else { "0" }]);
}

cases!(nothing_is_asked_of_the_guest_beside_a_red_run_or_a_verify {
    no("no");
    hold("hold");
    verify_run("verify.run");
});

#[test]
fn start_after_a_leak_makes_the_next_proof_due_at_once() {
    // The proof that found the leak is of the current gen and failed a moment
    // ago: without a new gen the guard would wait 5 minutes before proving the
    // rules the guest is connected on again.
    let body = r#"
systemctl() { :; }; guard_pass() { :; }; write_status() { :; }; need_root() { :; }; load_conf() { :; }
guest_confirmed_running() { return 0; }
echo 3 >"$RUN_DIR/gen"; touch "$STATE/leak"
printf '{"checked_at": %s, "gen": 3, "ok": false, "leak": true, "earners": 0, "lines": []}\n' "$(date +%s)" >"$RUN_DIR/proof.json"
proof_due && echo due || echo wait
main start; proof_due && echo due || echo wait
echo "gen=$(gen_read) leak=$([ -e "$STATE/leak" ] && echo yes || echo no)"
"#;
    assert_eq!(
        desktop(body, &[]).ok().words(),
        ["wait", "due", "gen=4", "leak=no"]
    );
}

fn a_desktop_install_is_ready_only_once_the_guard_passed_and_the_proof_found_no_leak(case: &str) {
    let tmp = tempfile::tempdir().unwrap();
    // The worker answered, and then the guard cut the guest (the network
    // changed, a route overlaps) and kept it cut, or the first proof found a
    // leak and holds the guest down. The install must not say ready, or that
    // Desktop reaches the worker. guard-skipped: the guard lock stayed busy
    // for 50 s, so guard_pass returned 0 without a check, and the pass that
    // held it failed. tap-down: the pass said ok, but the link is down. The
    // control: both pass.
    let owner = owner();
    let body = [INSTALL_STUBS, r#"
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
"#].concat();
    let out = desktop(
        &body,
        &[&owner, &script_path(), &path_str(tmp.path()), case],
    )
    .detached()
    .ok()
    .split_lines();
    if case == "ok" {
        assert_eq!(out, ["rc=0 phase=ready", "1"]);
    } else {
        assert_eq!(out, ["rc=1 phase=installing", "0"]);
    }
}

cases!(a_desktop_install_is_ready_only_once_the_guard_passed_and_the_proof_found_no_leak {
    guard_fails("guard-fails");
    guard_skipped("guard-skipped");
    tap_down("tap-down");
    leak("leak");
    ok("ok");
});

fn a_guest_process_list_that_cannot_be_read_is_no_proof_of_anything(case: &str) {
    // pgrep failing (exit 2 or more), or a live process whose program cannot
    // be read, leaves the list unknown, not empty: a down tap proves no cut,
    // and the guest does not count as gone. The control: pgrep finds nothing.
    let out = run(
        r#"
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
"#,
        &[case],
    );
    if case == "no-guest" {
        assert_eq!(out.words(), ["IN-NS", "GONE", "cut=0"]);
    } else {
        assert_eq!(out.words(), ["UNKNOWN", "NOT-GONE", "halt", "cut=1"]);
    }
}

cases!(a_guest_process_list_that_cannot_be_read_is_no_proof_of_anything {
    no_guest("no-guest");
    pgrep_error("pgrep-error");
    exe_unreadable("exe-unreadable");
});

fn a_leak_or_a_stop_keeps_the_guests_link_down(marker: &str) {
    let body = [
        GUARD_DESKTOP,
        r#"
[ "$1" = none ] || touch "$STATE/$1"
guard_pass; cat "$CALLS"
"#,
    ]
    .concat();
    assert_eq!(
        desktop(&body, &[marker]).ok().words(),
        if marker == "none" {
            lines!["connect"]
        } else {
            lines!["cut"]
        }
    );
}

cases!(a_leak_or_a_stop_keeps_the_guests_link_down {
    leak("leak");
    stopped("stopped");
    none("none");
});

#[test]
fn start_takes_back_a_leaks_hold() {
    let body = r#"
need_root() { :; }; load_conf() { :; }; systemctl() { :; }; guard_pass() { :; }; write_status() { :; }
guest_confirmed_running() { return 0; }
touch "$STATE/leak" "$STATE/stopped"; (main start); ls "$STATE"
"#;
    assert!(desktop(body, &[]).ok().words().is_empty());
}

fn when_the_guard_starts_a_proof(setup: &str, due: bool) {
    let body = r#"
now=$(date +%s); echo 3 >"$RUN_DIR/gen"
uptime_now() { echo 100000.25; }
proof() {
  printf '{"checked_at": %s, "gen": %s, "ok": %s, "leak": false, "earners": 0, "lines": []}\n' "$((now - $3))" "$1" "$2" >"$RUN_DIR/proof.json"
  echo "$((now - $3)) $1 $((100000 - $3)).10" >"$RUN_DIR/proof.up"
}
attempt() { echo "$((now - $1)) $2" >"$RUN_DIR/proof.attempt"; }
eval "$1"
proof_due && echo due || echo wait
"#;
    assert_eq!(
        desktop(body, &[setup]).ok().trim(),
        if due { "due" } else { "wait" }
    );
}

cases!(when_the_guard_starts_a_proof {
    // never proven
    setup_empty_due("", true);
    proof_3_true_0_not_due("proof 3 true 0", false);
    // another gen
    proof_2_true_0_due("proof 2 true 0", true);
    // failed, retried after 5 minutes
    proof_3_false_100_not_due("proof 3 false 100", false);
    proof_3_false_400_due("proof 3 false 400", true);
    // older than 6 h
    proof_3_true_21700_due("proof 3 true 21700", true);
    // timed out for this gen: wait
    proof_2_true_0_attempt_100_3_not_due("proof 2 true 0; attempt 100 3", false);
    proof_2_true_0_attempt_400_3_due("proof 2 true 0; attempt 400 3", true);
    // dropped for an old gen
    proof_2_true_0_attempt_100_2_due("proof 2 true 0; attempt 100 2", true);
    // The clock went back since: the time says nothing about the age.
    proof_3_true_4000_due("proof 3 true -4000", true);
    proof_3_false_4000_due("proof 3 false -4000", true);
    proof_2_true_0_attempt_4000_3_due("proof 2 true 0; attempt -4000 3", true);
});

fn the_guard_starts_a_proof_only_when_the_guest_is_up_and_docker_is_ready(
    tap: &str,
    body: &str,
    starts: bool,
) {
    let script = r#"
is_unraid() { return 1; }  # a systemd host, even on an Unraid test runner
TAPS=$1; BODY=$2; echo yes >"$STATE/provisioned"
tap_up() { [ "$TAPS" = up ]; }; worker_status_body() { printf '%s' "$BODY"; }; proof_due() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
proof_if_due; cat "$T/calls" 2>/dev/null || true
"#;
    let out = desktop(script, &[tap, body]).ok().trim().to_string();
    assert_eq!(
        out,
        if starts {
            "systemctl start --no-block cashpilot-vm-proof.service"
        } else {
            ""
        }
    );
}

cases!(the_guard_starts_a_proof_only_when_the_guest_is_up_and_docker_is_ready {
    up_client_id_c_1_docker_available_true_starts("up", r#"{"client_id": "c-1", "docker_available": true}"#, true);
    up_client_id_c_1_docker_available_false_not_starts("up", r#"{"client_id": "c-1", "docker_available": false}"#, false);
    down_client_id_c_1_docker_available_true_not_starts("down", r#"{"client_id": "c-1", "docker_available": true}"#, false);
});

fn the_proof_writes_its_result_for_the_gen_it_started_with(case: &str) {
    let lines = match case {
        "green" => {
            r"ok    lan-gateway 192.168.1.1:53 blocked (reachable from outside the fence)
      managed containers: 2
"
        }
        "moved" => "ok    lan-gateway 192.168.1.1:53 blocked (reachable from outside the fence)\n",
        "leak" => {
            r"FAIL  host 192.168.1.10:47801 answered the guest (reached)
      managed containers: 0
"
        }
        _ => unreachable!(),
    };
    let body = [PROOF, r#"
(proof_desktop)
cat "$RUN_DIR/proof.json" 2>/dev/null || echo NO-RESULT
read -r _ g <"$RUN_DIR/proof.attempt"; echo "attempt=$g"
[ -e "$RUN_DIR/proof.running" ] && echo STILL-RUNNING; [ -e "$STATE/leak" ] && echo HELD; cat "$CALLS"
"#].concat();
    let out = desktop(&body, &[])
        .env("LINES", lines)
        .env("MOVE", if case == "moved" { "yes" } else { "no" })
        .env("RC", if case == "leak" { "1" } else { "0" })
        .ok()
        .split_lines();
    if case == "moved" {
        // gen moved during the run: the result is for rules no longer in force.
        assert_eq!(out, ["NO-RESULT", "attempt=4"]);
        return;
    }
    let proof = json(&out[0]);
    assert_eq!(proof["gen"], 4);
    assert!(proof["checked_at"].is_i64());
    assert_eq!(
        texts(&proof["lines"]),
        lines
            .split_lines()
            .iter()
            .filter(|ln| !ln.is_empty())
            .cloned()
            .collect::<Vec<_>>()
    );
    if case == "green" {
        assert_eq!(proof["ok"], true);
        assert_eq!(proof["leak"], false);
        assert_eq!(proof["earners"], 2);
        assert_eq!(out[1..], ["attempt=4"]);
    } else {
        assert_eq!(proof["ok"], false);
        assert_eq!(proof["leak"], true);
        assert_eq!(proof["earners"], 0);
        assert_eq!(
            out[1..],
            ["attempt=4", "HELD", "cut the proof found a leak"]
        );
    }
}

cases!(the_proof_writes_its_result_for_the_gen_it_started_with {
    green("green");
    moved("moved");
    leak("leak");
});

#[test]
fn a_proof_stops_its_guest_calls_at_its_90_second_deadline() {
    // Each call to the guest ends by the deadline, and none starts after it,
    // so slow calls cannot carry the run on to systemd's kill at 120 s.
    let out = run(
        r#"
timeout() { echo "timeout $4"; }
PROOF_DEADLINE=$((SECONDS + 7)) GUEST_SSH_TIMEOUT=30 guest_ssh true
PROOF_DEADLINE=$((SECONDS + 70)) GUEST_SSH_TIMEOUT=30 guest_ssh true
rc=0; PROOF_DEADLINE=$((SECONDS - 1)) guest_ssh true || rc=$?; echo "past rc=$rc"
GUEST_SSH_TIMEOUT=30 guest_ssh true
"#,
        &[],
    );
    let (first, rest) = head(out.split_lines());
    assert!(["timeout 7", "timeout 6"].contains(&first.as_str()));
    assert_eq!(rest, ["timeout 30", "past rc=124", "timeout 30"]);
}

#[test]
fn the_proof_runs_its_probes_under_its_deadline() {
    let body = [
        PROOF,
        r#"
selftest_once() { SELFTEST_LINES=$LINES; echo "left=$((PROOF_DEADLINE - SECONDS))" >"$T/deadline"; }
(proof_desktop); cat "$T/deadline"
"#,
    ]
    .concat();
    let out = desktop(&body, &[])
        .env("LINES", "ok    x\n")
        .env("MOVE", "no")
        .env("RC", "0")
        .ok()
        .words();
    assert!(["left=90", "left=89"].contains(&out[out.len() - 1].as_str()));
}

#[test]
fn a_proof_that_hits_90_seconds_proves_nothing() {
    let body = [
        PROOF,
        r#"
selftest_once() { SELFTEST_LINES=$LINES; SECONDS=$((SECONDS + 91)); }
(proof_desktop); jq -er '"\(.ok) \(.lines[-1])"' "$RUN_DIR/proof.json"
"#,
    ]
    .concat();
    let out = desktop(&body, &[])
        .env("LINES", "ok    x\n")
        .env("MOVE", "no")
        .env("RC", "0")
        .ok()
        .trim()
        .to_string();
    assert_eq!(
        out,
        "false FAIL  the proof took 90 s or more, so it proves nothing"
    );
}

fn the_proof_needs_the_guests_lan_fence_once_an_earner_runs(
    count: &str,
    table: bool,
    want: &str,
    rc: i64,
) {
    let body = r#"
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
"#;
    let out = desktop(body, &[count, if table { "yes" } else { "no" }]).ok();
    assert!(out.contains(want));
    assert!(out.contains(&format!("rc={rc}")));
}

cases!(the_proof_needs_the_guests_lan_fence_once_an_earner_runs {
    count_1_not_table_fail_1_managed_containers_run_in_rc_1("1", false, "FAIL  1 managed containers run in the guest without its own LAN fence", 1);
    fail_not_table_fail_the_managed_containers_in_the_rc_1("fail", false, "FAIL  the managed containers in the guest could not be counted", 1);
    count_0_not_table_note_the_guest_s_own_lan_fence_rc_0("0", false, "note  the guest's own LAN fence appears with the first earner", 0);
    count_1_table_ok_the_guest_s_own_lan_fence_table_rc_0("1", true, "ok    the guest's own LAN fence (table ip cashpilot) is in place", 0);
});

#[test]
fn server_mode_keeps_the_lan_fence_a_note_without_earners_counted() {
    let out = run(
        r#"
guest_ssh() { case "$*" in *"docker info"*) echo "runsc-hostnet" ;; *"nft list"*) return 1 ;; esac; }
guest_layers
"#,
        &[],
    );
    assert!(out.contains("note  the guest's own LAN fence appears with the first earner"));
    assert!(!out.contains("managed containers"));
}

#[test]
fn the_guard_counts_earners_and_an_unread_count_after_none_moves_gen() {
    let body = r#"
echo yes >"$STATE/provisioned"; tap_up() { :; }
guest_ssh() { [ "$READ" = fail ] && return 255; printf '%b' "$READ"; }
for READ in fail fail '' 'c1\n' 'c1\nc2\n' fail 'c1\n'; do
  guard_earners; echo "$(gen_read) $(cat "$RUN_DIR/earners")"
done
"#;
    // the last known count was 0: a proof with no earners is void
    // once
    // the first earner
    // it was not 0: the proof saw the earners
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        [
            "1 0 unknown",
            "1 0 unknown",
            "1 0",
            "2 1",
            "2 2",
            "2 2 unknown",
            "2 1"
        ]
    );
}

#[test]
fn a_host_target_whose_own_listener_is_dead_fails_the_desktop_proof() {
    let (rc, counts, lines) =
        selftest_desktop(r"192.168.1.1 53 live\n192.168.1.10 47801 blocked\n", true);
    assert_eq!(rc, 1);
    assert_eq!(counts, "1/0");
    assert!(
        lines.contains("FAIL  host 192.168.1.10:47801 blocked, but its listener did not answer")
    );
    assert!(lines.contains(
        "ok    desktop-worker http://10.213.0.6:8081/api/status answered with a client id"
    ));
    assert!(!lines.contains("ui "));
    // The control: with the listener live it is green.
    let (rc, _, lines) = selftest_desktop(r"192.168.1.1 53 live\n192.168.1.10 47801 live\n", true);
    assert_eq!(rc, 0, "{lines:?}");
    // Server mode keeps today's skip.
    let (rc, _, lines) =
        selftest_desktop(r"192.168.1.1 53 live\n192.168.1.10 47801 blocked\n", false);
    assert_eq!(rc, 0);
    assert!(lines.contains("skip  host 192.168.1.10:47801"));
}

#[test]
fn the_proof_listens_on_one_free_port_of_each_host_address_and_the_veth() {
    let body = r#"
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
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        [
            "port=47802",
            "-l 10.213.0.5:47802 --accept /bin/true",
            "-l 100.101.102.103:47802 --accept /bin/true",
            "-l 192.168.1.10:47802 --accept /bin/true",
            "host 192.168.1.10 47802",
            "host 100.101.102.103 47802",
            "host-veth 10.213.0.5 47802"
        ]
    );
}

#[test]
fn desktop_mode_has_no_hole_so_no_target_is_left_out() {
    let body = r"
unset UI_IP UI_PORT; ip() { :; }; ss() { :; }; host_addrs() { echo 192.168.1.10; }
probe_targets | cut -d' ' -f1 | sort -u | tr '\n' ' '
";
    assert_eq!(
        desktop(body, &[]).ok().words(),
        [
            "host",
            "host-veth",
            "metadata",
            "namespace-gateway",
            "tailnet-dns"
        ]
    );
}

fn the_red_run_needs_every_live_target_to_answer_through_the_opened_fence(
    desktop: bool,
    red: &str,
    ok: bool,
) {
    let out = super::lab::desktop(RED_RUN, &[if desktop { "1" } else { "0" }, red])
        .ok()
        .split_lines();
    assert_eq!(
        out[..2],
        if ok {
            lines!["RC=0", "0"]
        } else {
            lines!["RC=1", "1"]
        }
    );
    let opened = out[2..].to_vec();
    // namespace-gateway sits behind the namespace's INPUT chain.
    assert!(
        opened.has(
            "nsx iptables -I INPUT 1 -i cpvm-tap -m comment --comment cpvm:red-test -j ACCEPT"
        )
    );
    assert!(opened.has(
        "iptables -w 10 -I CPVM-IN 1 -i cpvm-host -m comment --comment cpvm:red-test -j ACCEPT"
    ));
    // Desktop mode's uplink-only and DNAT drops are opened too; server mode has neither.
    let fwd =
        "iptables -w 10 -I CPVM-FWD 1 -i cpvm-host -m comment --comment cpvm:red-test -j ACCEPT";
    assert_eq!(opened.has(fwd), desktop);
    // A target off the uplink (tailnet-dns through tailscale0) needs NAT on
    // its own device too, or its reply never comes back. Server mode has it.
    let masq = "iptables -w 10 -t nat -I CPVM-POST 1 -s 10.213.0.4/30 ! -o cpvm-host -m comment --comment cpvm:red-test -j MASQUERADE";
    assert_eq!(opened.has(masq), desktop);
}
// today's any-one rule passes this.
// One target with a live control stayed blocked with the fence open:

cases!(the_red_run_needs_every_live_target_to_answer_through_the_opened_fence {
    server_red_192_168_1_1_53_reached_n10_213_0_1_ok(false, r"192.168.1.1 53 reached\n10.213.0.1 22 refused\n", true);
    desktop_red_192_168_1_1_53_reached_n10_213_0_1_ok(true, r"192.168.1.1 53 reached\n10.213.0.1 22 refused\n", true);
    server_red_192_168_1_1_53_reached_n10_213_0_1_not_ok(false, r"192.168.1.1 53 reached\n10.213.0.1 22 blocked\n", false);
    desktop_red_192_168_1_1_53_reached_n10_213_0_1_not_ok(true, r"192.168.1.1 53 reached\n10.213.0.1 22 blocked\n", false);
});

fn the_red_run_is_not_back_while_desktop_forwarding_is_still_open(left: &str) {
    let body = RED_RUN.replace(
        r#"iptables() { echo "iptables $*" >>"$CALLS"; }"#,
        &[
            r#"iptables() { echo "iptables $*" >>"$CALLS"; "#,
            left,
            "; return 0; }",
        ]
        .concat(),
    );
    let out = desktop(
        &body,
        &["1", r"192.168.1.1 53 reached\n10.213.0.1 22 refused\n"],
    )
    .ok()
    .split_lines();
    assert_eq!(out[0], "RC=1");
}

cases!(the_red_run_is_not_back_while_desktop_forwarding_is_still_open {
    forward(r#"[ "$*" = "-w 10 -S CPVM-FWD" ] && echo "-A CPVM-FWD -i cpvm-host -m comment --comment cpvm:red-test -j ACCEPT""#);
    nat(r#"[ "$*" = "-w 10 -t nat -S CPVM-POST" ] && echo "-A CPVM-POST -s 10.213.0.4/30 ! -o cpvm-host -m comment --comment cpvm:red-test -j MASQUERADE""#);
});

fn the_servers_self_test_runs_in_the_proof_under_its_own_lock(hold: bool) {
    // Drift checks never wait for the probes, and nothing probes an open fence.
    let out = run(
        r#"
HOLD=$1; CALLS=$(mktemp); RUN_DIR=$(mktemp -d); load_conf() { :; }; log() { :; }
echo yes >"$STATE/provisioned"; tap_up() { :; }; tap_state() { echo up; }; echo 0 >"$RUN_DIR/cut.count"
hold_is_live() { [ "$HOLD" = yes ]; }
flock() { echo "flock $*" >>"$CALLS"; }
selftest_once() { echo "probes guard_locked=$GUARD_LOCKED" >>"$CALLS"; SELFTEST_LINES="ok x"; }
save_selftest() { echo "saved $1" >>"$CALLS"; }
cmd_proof; cat "$CALLS"
"#,
        &[if hold { "yes" } else { "no" }],
    );
    // The fence is looked at before and after the probes and after the save,
    // never waited for.
    let want = lines![
        "flock -n 7",
        "flock -n 8",
        "probes guard_locked=0",
        "flock -n 8",
        "saved 0",
        "flock -n 8"
    ];
    assert_eq!(
        out.split_lines(),
        if hold { lines!["flock -n 7"] } else { want }
    );
}

cases!(the_servers_self_test_runs_in_the_proof_under_its_own_lock {
    not_hold(false);
    hold(true);
});

#[test]
fn the_unraid_proof_does_not_keep_the_guard_lock() {
    // On Unraid the proof starts detached from the guard pass, which holds the
    // guard lock on fd 9. A proof that inherits fd 9 keeps that lock through
    // its probes, and every guard pass in that time gives up after 50 s.
    let out = run(
        r#"
T=$(mktemp -d)
printf '#!/bin/sh\nls /dev/fd >"%s/fds"\n' "$T" >"$T/bin"; chmod +x "$T/bin"
BIN="$T/bin"; is_unraid() { :; }; setsid() { "$@"; }
exec 9>"$T/lock"
proof_start; wait
cat "$T/fds"
"#,
        &[],
    )
    .words();
    // the child really listed its descriptors
    assert!(out.has("0"));
    assert!(!out.has("9"));
}

fn a_server_selftest_over_a_fence_that_changed_is_run_again_not_saved(change: &str) {
    // The self-test no longer holds the guard's lock. A pass that rewrote the
    // fence or cut the guest during the probes would make the UI show a RED
    // (or green) about neither fence.
    let out = run(
        r#"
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
"#,
        &[change],
    );
    if change == "none" {
        assert_eq!(out.split_lines(), ["saved 0", "WAITS-THE-GAP"]);
    } else {
        assert_eq!(out.split_lines(), ["RUNS-NEXT-PASS"]);
    }
}

cases!(a_server_selftest_over_a_fence_that_changed_is_run_again_not_saved {
    none("none");
    rewrite("rewrite");
    cut("cut");
});

fn a_server_selftest_across_a_cut_and_repair_is_run_again_not_saved(change: &str) {
    // A guard pass that finds drift cuts the guest, writes the same fence back
    // and raises the link while the probes run: the files and the tap read the
    // same at both ends, but the result is about neither fence.
    let out = run(
        r#"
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
"#,
        &[change],
    );
    if change == "none" {
        assert_eq!(out.split_lines(), ["saved 0", "WAITS-THE-GAP"]);
    } else {
        assert_eq!(out.split_lines(), ["RUNS-NEXT-PASS"]);
    }
}

cases!(a_server_selftest_across_a_cut_and_repair_is_run_again_not_saved {
    none("none");
    cut_and_repair("cut-and-repair");
});

fn a_server_selftest_that_saw_the_tap_up_just_before_a_cut_is_run_again(change: &str) {
    // The proof reads the count, then the tap (up), and a cut lowers it right
    // after: the probes start with the tap down and end after the repair
    // raised it again. The tap reads up at both ends, so only the count
    // noted before the tap read shows that cut. The count is seeded, so the
    // snapshot is taken and the probes run; "none" is the control that saves.
    let out = run(
        r#"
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
"#,
        &[change],
    );
    if change == "none" {
        assert_eq!(out.split_lines(), ["probes", "saved 0", "WAITS-THE-GAP"]);
    } else {
        assert_eq!(
            out.split_lines(),
            ["cut after the tap read", "probes", "RUNS-NEXT-PASS"]
        );
    }
}

cases!(a_server_selftest_that_saw_the_tap_up_just_before_a_cut_is_run_again {
    none("none");
    cut_after_the_tap_read("cut-after-the-tap-read");
});

fn a_server_selftest_saved_across_a_cut_is_taken_back_from_the_guest(change: &str) {
    // The guest took the result, but a cut came while it was written: the
    // worker would report a result about the old fence as the current one
    // until the next run. It is taken back, and the request stays.
    let out = run(
        r#"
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
"#,
        &[change],
    );
    if change == "none" {
        assert_eq!(out.split_lines(), ["saved 0", "HOST-COPY", "WAITS-THE-GAP"]);
    } else {
        assert_eq!(
            out.split_lines(),
            [
                "saved 0",
                "guest sudo rm -f /run/cashpilot-vm/selftest.json",
                "RUNS-NEXT-PASS"
            ]
        );
    }
}

cases!(a_server_selftest_saved_across_a_cut_is_taken_back_from_the_guest {
    none("none");
    cut_during_the_save("cut-during-the-save");
});

#[test]
fn a_server_selftest_the_guest_never_got_keeps_the_uis_request() {
    // The write into the guest fails after the last tap check: the worker
    // never sees the result, so the request stays and the next pass retries.
    // The last run started just now, so the 5-minute gap is in force: the
    // failed write must clear it, or the guard's next pass waits out the gap
    // instead of running the request again.
    let out = run(
        r#"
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
"#,
        &[],
    );
    // The guard's next pass, not a direct call, starts the new run.
    assert_eq!(
        out.split_lines(),
        [
            "save rc=1",
            "PENDING",
            "DONE",
            "guest-write fail=1",
            "guest-write fail=1",
            "proof started",
            "guest-write fail=0"
        ]
    );
}

fn a_server_selftest_clears_the_request_only_once_the_guest_has_all_of_it(case: &str) {
    // proof_server calls save_selftest under `if !`, so errexit is off in it.
    // A local write that fails (a full disk: /dev/full) or a guest that got
    // only part of the result must keep the UI's request. The guest's side
    // runs here for real, with its /run under a temp folder; the truncated
    // case hands it only the first 10 bytes.
    let out = run(
        r#"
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
  jq -er '"GUEST ok=\(.ok)"' "$G/selftest.json" || echo GUEST-BROKEN
else
  echo GUEST-NONE
fi
"#,
        &[case],
    );
    if case == "good" {
        assert_eq!(out.split_lines(), ["DONE", "GUEST ok=true"]);
    } else {
        assert_eq!(out.split_lines()[0], "PENDING", "{out:?}");
        assert!(!out.contains("GUEST-BROKEN"));
    }
}

cases!(a_server_selftest_clears_the_request_only_once_the_guest_has_all_of_it {
    local_write_fails("local-write-fails");
    remote_truncated("remote-truncated");
    good("good");
});

#[test]
fn a_dropped_server_selftest_keeps_the_uis_request_while_the_tap_is_down() {
    // The guard cut the guest during the probes and the tap is still down, so
    // nothing can be written into the guest. The request must still be there
    // for the first pass after the link is back, without the UI asking again.
    let out = run(
        r#"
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
"#,
        &[],
    );
    assert_eq!(out.split_lines(), ["started", "started", "saved 0", "DONE"]);
}

fn the_units_carry_the_proof_and_desktop_modes_network_watcher(desktop: bool) {
    let body = r#"
DESKTOP=$1; mkdir -p "$T/units"; is_unraid() { return 1; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
svc_install; ls "$T/units" | tr '\n' ' '; echo; grep -h '^\(ExecStart\|ExecStopPost\|Type\|TimeoutStartSec\|Restart\)=' "$T"/units/cashpilot-vm-{proof,netwatch}.service 2>/dev/null || true
# Desktop mode enables them after the path check, from SVC_UNITS.
grep enable "$T/calls" || echo "deferred: ${SVC_UNITS[*]}"
"#;
    let out = super::lab::desktop(body, &[if desktop { "1" } else { "0" }])
        .ok()
        .split_lines();
    let units = out[0].words();
    assert!(units.has("cashpilot-vm-proof.service"));
    assert_eq!(units.has("cashpilot-vm-netwatch.service"), desktop);
    let bin = out.tail("ExecStart=").rparts_n(" ", 1).remove(0);
    // Desktop mode's proof is capped; a server's self-test never was.
    let mut want = lines![
        "Type=oneshot",
        format!("ExecStart={bin} proof"),
        ["TimeoutStartSec=", if desktop { "390" } else { "infinity" }].concat()
    ];
    if desktop {
        // A watcher that stops, however it stops, takes its count away.
        want.extend(lines![
            format!("ExecStart={bin} netwatch"),
            format!("ExecStopPost=-{bin} netwatch-stop"),
            "Restart=always"
        ]);
    }
    assert_eq!(out[1..out.len() - 1], want);
    assert!(
        out[out.len() - 1].ends_with(
            &[
                "cashpilot-vm-guard.timer cashpilot-vm-sleep.service",
                if desktop {
                    " cashpilot-vm-netwatch.service"
                } else {
                    ""
                }
            ]
            .concat()
        )
    );
    assert!(out[out.len() - 1].starts_with(if desktop {
        "deferred: "
    } else {
        "systemctl enable -q "
    }));
}

cases!(the_units_carry_the_proof_and_desktop_modes_network_watcher {
    desktop(true);
    server(false);
});

#[test]
fn desktop_mode_needs_systemd_socket_activate_for_its_proof() {
    let body = r#"
has() { [ "$1" != systemd-socket-activate ]; }; qemu_bin() { echo q; }
(pkg_plan) 2>&1 && echo PLANNED || true
DESKTOP=0; (pkg_plan) && echo SERVER-PLANNED
"#;
    let out = desktop(body, &[]).ok();
    assert!(out.contains("systemd-socket-activate"));
    assert!(!out.replace("SERVER-PLANNED", "").contains("PLANNED\n"));
    assert!(out.contains("SERVER-PLANNED"));
}

#[test]
fn a_fence_rewrite_voids_the_proof_and_a_match_does_not() {
    let body = [GUARD_DESKTOP, r#"
rm -f "$STATE/fence.rules" "$STATE/fence.golden"; path_inputs() { echo p; }
apply_ns_rules() { :; }; ns_base_ok() { :; }; ns_filter_matches() { printf '## iptables\nx\n## iptables-legacy\n'; }
ns_fingerprint() { printf '## links\nlo\n## iptables\nx\n## iptables-legacy\n'; }
guard_pass; echo "written gen=$(gen_read)"
guard_pass; echo "match gen=$(gen_read)"
"#].concat();
    assert_eq!(
        desktop(&body, &[]).ok().split_lines(),
        ["written gen=1", "match gen=1"]
    );
}

#[test]
fn a_delayed_cut_count_write_cannot_make_a_proof_accept_across_a_cut() {
    // One cutter reads the count (40) and stalls before it writes 41. Another
    // moves it to 41, the proof notes 41 with the tap up, and a cut and repair
    // moves it on while the probes run. The stalled cutter then writes its 41:
    // the proof's two reads match although a cut came between them.
    let body = r#"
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
"#;
    let out = two_process(body, false, &[]).split_lines();
    // Five moves (four by cuts, one by the raise): none lost, and the result
    // across the cut is not saved.
    assert_eq!(out, ["COUNT=45"], "{out:?}");
}

fn a_server_proof_takes_a_busy_fence_lock_or_an_unreadable_count_as_a_change(case: &str) {
    // The proof never waits on the fence lock. Another process holding it
    // (here a real one, holding it with flock) is in the middle of a cut, a
    // change or a raise: a look at the count then proves nothing, nor does a
    // count that cannot be read. The result is dropped and runs again.
    let body = r#"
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
"#;
    let out = two_process(body, false, &[case]).split_lines();
    let want = match case {
        "none" => lines!["PROBED", "SAVED", "WAITS-THE-GAP"],
        "busy-before" => lines!["RUNS-AGAIN"],
        "busy-after" => lines!["PROBED", "RUNS-AGAIN"],
        "count-unreadable" => lines!["PROBED", "RUNS-AGAIN"],
        _ => unreachable!(),
    };
    assert_eq!(out, want);
}

cases!(a_server_proof_takes_a_busy_fence_lock_or_an_unreadable_count_as_a_change {
    busy_before("busy-before");
    busy_after("busy-after");
    count_unreadable("count-unreadable");
    none("none");
});

#[test]
fn a_proof_drops_its_result_across_a_cut_without_the_lock_and_a_raise_on_a_match() {
    // A pass P holds the fence lock with the tap up. The network changes
    // during the proof's probes; net-changed cannot get the lock, so it sets
    // the tap down without it and leaves no trace. The network flaps back,
    // and P, which sees that something cut the guest, checks again and raises
    // the tap. gen and the tap then read as at the proof's start, but some
    // probes ran with the link down.
    let body = [SIGNAL_DOWN, r#"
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
"#].concat();
    let out = two_process(&body, true, &[]).split_lines();
    assert_eq!(out, ["LOWERED", "RAISED", "DROPPED"], "{out:?}");
}

fn a_desktop_proof_waits_for_a_busy_lock_and_never_drops_a_leak(case: &str) {
    // Another process holds the fence lock when the proof's probes end (a
    // pass's host rules check, a status write). The end look waits for it:
    // a leak found is never dropped because the lock was merely busy. A
    // change made under the lock meanwhile still drops a green, but a leak
    // seen is saved, cut and held down whatever changed.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[case]).split_lines();
    let want = match case {
        "leak" => lines![r#"KEPT "leak": true"#, "DOWN", "HELD"],
        "green-changed" => lines!["DROPPED", "UP", "NOT-HELD"],
        "leak-changed" => lines![r#"KEPT "leak": true"#, "DOWN", "HELD"],
        _ => unreachable!(),
    };
    assert_eq!(out, want);
}

cases!(a_desktop_proof_waits_for_a_busy_lock_and_never_drops_a_leak {
    leak("leak");
    green_changed("green-changed");
    leak_changed("leak-changed");
});

#[test]
fn a_leak_the_proof_found_is_held_and_cut_before_it_waits_for_the_lock() {
    // The probes report a leak while another process holds the fence lock
    // with the tap up. The hold marker and the down tap must be in place
    // before the proof's wait for that lock ends: systemd can kill the proof
    // while it waits, and a leak marked and cut only after the wait is lost.
    // The holder looks at both the moment it lets the lock go.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "at-grant leak=yes tap=down",
            r#"KEPT "leak": true"#,
            "DOWN",
            "HELD"
        ],
        "{out:?}"
    );
}

fn no_order_of_start_net_change_guard_and_proof_leaves_a_seen_leak_connected(
    leak_a: i64,
    leak_b: i64,
    slot: &str,
    part: usize,
) {
    // The proof holds the proof lock, as cmd_proof does. The invariant, after
    // the proof ends, Start ends and one more guard pass: a leak a probe saw
    // after the last time Start took a hold back is held, with the link down.
    // Without such a leak, a Start is never undone: no hold, link up.
    // The events come between the two probes (mid) or after them (late). Each half
    // of the orders is a case of its own, to stay far from the time limit. With no
    // event, mid and late are the same, so only mid runs that order.
    let orders: Vec<_> = event_orders()
        .into_iter()
        .enumerate()
        .filter(|(i, order)| i % 2 == part && !(slot == "late" && order.is_empty()))
        .map(|(_, order)| order)
        .collect();
    let body = r#"
LA=$1; LB=$2; SLOT=$3; shift 3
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
for EVENTS in "$@"; do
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
"#;
    let (leak_a, leak_b) = (leak_a.to_string(), leak_b.to_string());
    let mut args = vec![leak_a.as_str(), &leak_b, slot];
    args.extend(orders.iter().map(String::as_str));
    // Each case starts hundreds of processes. At once they slow each other down to
    // the time limit, so they take turns; the limit counts from a case's own start.
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let out = two_process(body, true, &args).split_lines();
    let fails: Vec<_> = out.iter().filter(|ln| *ln != "OK").collect();
    assert!(fails.is_empty(), "{fails:?}");
    assert_eq!(out.len(), orders.len());
}

cases!(no_order_of_start_net_change_guard_and_proof_leaves_a_seen_leak_connected {
    leak_a_0_leak_b_0_mid_even(0, 0, "mid", 0);
    leak_a_0_leak_b_0_mid_odd(0, 0, "mid", 1);
    leak_a_0_leak_b_0_late_even(0, 0, "late", 0);
    leak_a_0_leak_b_0_late_odd(0, 0, "late", 1);
    leak_a_1_leak_b_0_mid_even(1, 0, "mid", 0);
    leak_a_1_leak_b_0_mid_odd(1, 0, "mid", 1);
    leak_a_1_leak_b_0_late_even(1, 0, "late", 0);
    leak_a_1_leak_b_0_late_odd(1, 0, "late", 1);
    leak_a_0_leak_b_1_mid_even(0, 1, "mid", 0);
    leak_a_0_leak_b_1_mid_odd(0, 1, "mid", 1);
    leak_a_0_leak_b_1_late_even(0, 1, "late", 0);
    leak_a_0_leak_b_1_late_odd(0, 1, "late", 1);
    leak_a_1_leak_b_1_mid_even(1, 1, "mid", 0);
    leak_a_1_leak_b_1_mid_odd(1, 1, "mid", 1);
    leak_a_1_leak_b_1_late_even(1, 1, "late", 0);
    leak_a_1_leak_b_1_late_odd(1, 1, "late", 1);
});

/// The parts of the cases above hold every order of up to four events, each once.
#[test]
fn the_event_orders_are_complete() {
    let orders = event_orders();
    let distinct: std::collections::HashSet<_> = orders.iter().collect();
    assert_eq!((orders.len(), distinct.len()), (65, 65));
}

/// Every order of every choice of the four events, from none to all.
fn event_orders() -> Vec<String> {
    let mut all = vec![String::new()];
    let mut from = 0;
    while from < all.len() {
        for event in ['S', 'N', 'G', 'U'] {
            if !all[from].contains(event) {
                let longer = format!("{}{event}", all[from]);
                all.push(longer);
            }
        }
        from += 1;
    }
    all
}

fn a_start_that_cannot_take_back_a_leaks_hold_changes_nothing(fail: &str) {
    // A stopped guest whose last proof found a leak, held on the disk and
    // under /run. Start keeps the leak hold while starting the guest and only
    // releases it after confirmed QEMU liveness. On any failure (proof timeout,
    // fence lock, directory at gen, guest never starts, second fence lock,
    // gen_bump failing, or a leak marker that will not go), Start must fail
    // with its retry line last on stderr, keep BOTH leak markers and gen=3,
    // and restore BOTH Stop markers (and disable the unit again if started).
    let body = r#"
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
"#;
    let out = two_process(body, true, &[fail]).split_lines();
    assert_eq!(out[0], "RC=1", "{out:?}");
    assert!(out[1].starts_with("LAST=cashpilot-vm: "), "{out:?}");
    assert!(out[1].ends_with("try Start again in a minute"), "{out:?}");
    assert!(out.has("GUARD_PASSED=0"), "{out:?}");
    assert!(out.has("HOLD kept"), "{out:?}");
    assert!(out.has("RUN-HOLD kept"), "{out:?}");
    assert!(
        out.has(&format!(
            "GEN={}",
            if fail == "gen-is-dir" { "dir" } else { "3" }
        )),
        "{out:?}"
    );
    if ["proof-still-runs", "fence-lock", "gen-is-dir"].contains(&fail) {
        assert!(out.has("ENABLE_COUNT=0"), "{out:?}");
        assert!(out.has("DISABLE_COUNT=0"), "{out:?}");
        assert!(out.has("STOPPED-STATE kept"), "{out:?}");
        assert!(out.has("STOPPED-RUN kept"), "{out:?}");
    } else {
        // Guest start was attempted; failure restored prior stopped state and disabled unit again.
        assert!(out.has("ENABLE_COUNT=1"), "{out:?}");
        assert!(out.has("DISABLE_COUNT=1"), "{out:?}");
        assert!(out.has("STOPPED-STATE kept"), "{out:?}");
        assert!(out.has("STOPPED-RUN kept"), "{out:?}");
    }
}

cases!(a_start_that_cannot_take_back_a_leaks_hold_changes_nothing {
    proof_still_runs("proof-still-runs");
    fence_lock("fence-lock");
    gen_("gen");
    gen_is_dir("gen-is-dir");
    disk_marker("disk-marker");
    run_marker("run-marker");
    run_marker_and_gen("run-marker-and-gen");
    guest_never_starts("guest-never-starts");
    second_fence_lock("second-fence-lock");
});

#[test]
fn start_keeps_leak_hold_until_qemu_is_confirmed_running_and_waits_outside_fence_lock() {
    // A stopped guest with a leak's hold. Start takes the proof lock, then
    // takes the fence lock to clear Stop markers and submit `systemctl enable`
    // while KEEPING the leak hold intact; unlocks the fence lock before waiting
    // for confirmed QEMU liveness; re-takes the fence lock to recheck and run
    // leak_unhold (gen bump + release hold); then unlocks both locks before
    // starting netwatch and guard_pass.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "link_lock",
            "systemctl enable fence=1 proof=held hold=yes",
            "liveness fence=0 hold=yes",
            "link_lock",
            "liveness fence=1 hold=yes",
            "systemctl start fence=0 proof=free hold=no",
            "guard_pass",
            "HOLD gone",
            "STOPPED gone",
            "GEN=4"
        ],
        "{out:?}"
    );
}

fn a_confirmed_leak_takes_the_link_down_before_its_marker_and_holds_it(finder: &str) {
    // A proof or a plain Desktop verify sees a forbidden target answer the
    // guest. The tap goes down first, whatever happens next: a marker that
    // cannot be written (a full or read-only disk) must not stop the cut,
    // and the hold then lives under /run, so no guard pass raises it again.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[finder]).split_lines();
    assert_eq!(out, ["DOWN", "HELD"], "{out:?}");
}

cases!(a_confirmed_leak_takes_the_link_down_before_its_marker_and_holds_it {
    proof("proof");
    proof_marker_unwritable("proof-marker-unwritable");
    verify("verify");
});

fn a_leak_is_cut_and_held_the_moment_a_probe_answers(finder: &str) {
    // A forbidden target answers the guest. The rest of the self-test (the
    // worker's answer, the internet check, the guest's layers) can wait on
    // the guest for over a minute; the leak must not stay connected through
    // those waits. Each wait notes the link and the hold as it starts. The
    // control (proof-all-blocked): no answer, no cut.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[finder]).split_lines();
    // A local error (proof-unreachable) fails the proof but holds nothing, and
    // the saved proof does not call it a leak. verify saves no proof.
    let leak = match finder {
        "proof" => "true",
        "verify" => "none",
        "proof-all-blocked" => "false",
        "proof-unreachable" => "false",
        _ => unreachable!(),
    };

    let want = if ["proof-all-blocked", "proof-unreachable"].contains(&finder) {
        lines![
            "worker tap=up held=no",
            "guest_ssh tap=up held=no",
            "layers tap=up held=no",
            "after held=no"
        ]
    } else {
        lines![
            "worker tap=down held=yes",
            "guest_ssh tap=down held=yes",
            "layers tap=down held=yes",
            "after held=yes"
        ]
    };
    assert_eq!(
        out,
        [want, lines![format!("leak={leak}")]].concat(),
        "{out:?}"
    );
}

cases!(a_leak_is_cut_and_held_the_moment_a_probe_answers {
    proof("proof");
    verify("verify");
    proof_all_blocked("proof-all-blocked");
    proof_unreachable("proof-unreachable");
});

fn a_raise_after_a_cut_voids_the_last_proof(tap: &str) {
    // A failed egress lookup cut the guest; the lookup works again with the
    // same IP, so the fence matches and the guard raises the link. Without a
    // new gen, the green proof made before the cut is current again. The
    // control: a match with the link still up leaves gen alone.
    let body = [
        GUARD_DESKTOP,
        r#"
TAP_WAS=$1; echo 4 >"$RUN_DIR/gen"; path_inputs() { echo p; }
[ "$TAP_WAS" = down ] || touch "$T/up"
guard_pass; cat "$CALLS"; echo "gen=$(gen_read)"
"#,
    ]
    .concat();
    let out = desktop(&body, &[tap]).ok().split_lines();
    assert_eq!(
        out,
        if tap == "down" {
            lines!["connect", "gen=5"]
        } else {
            lines!["gen=4"]
        },
        "{out:?}"
    );
}

cases!(a_raise_after_a_cut_voids_the_last_proof {
    down("down");
    up("up");
});

fn a_plain_verify_saves_no_green_across_a_cut(case: &str) {
    // A cut and raise while verify's probes run leaves a result about
    // neither link: it is not saved, and verify fails.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[case]).split_lines();
    assert_eq!(
        out,
        if case == "none" {
            lines!["SAVED", "rc=0"]
        } else {
            lines!["rc=1"]
        },
        "{out:?}"
    );
}

cases!(a_plain_verify_saves_no_green_across_a_cut {
    none("none");
    cut_during_probes("cut-during-probes");
});

#[test]
fn a_plain_verify_waits_for_a_running_proof_before_it_probes() {
    // The automatic proof writes its result outside the guard lock, so a
    // plain verify that probes and saves alongside it races its writes.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(out, ["proof ended", "probed"], "{out:?}");
}

fn a_server_selftest_saved_across_a_cut_keeps_the_uis_request(change: &str) {
    // The result goes into the guest over ssh after the fence lock is let go.
    // A pass that cuts, rewrites and raises while that write runs leaves the
    // guest holding a result about the old fence: the request stays, and the
    // next run overwrites it.
    let out = run(
        r#"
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
"#,
        &[change],
    );
    if change == "none" {
        assert_eq!(out.split_lines(), ["saved 0", "DONE", "WAITS-THE-GAP"]);
    } else {
        assert_eq!(out.split_lines(), ["saved 0", "PENDING", "RUNS-NEXT-PASS"]);
    }
}

cases!(a_server_selftest_saved_across_a_cut_keeps_the_uis_request {
    none("none");
    cut_during_save("cut-during-save");
});

#[test]
fn only_a_connection_or_a_refusal_holds_a_leak() {
    // An error such as Network_is_unreachable can come from the guest itself,
    // with no packet past the fence: it fails the self-test, but sets no hold.
    let body = r#"
leak_hold() { echo HOLD; }; tap_state() { echo up; }; link_lock() { return 1; }; record_cut() { :; }; warn() { :; }
SELFTEST_HOLD_LEAK=1
for r in reached refused blocked error:Network_is_unreachable; do
  SELFTEST_LEAK_WAS=""
  echo "probe $r $(selftest_hold_answer "192.168.1.20 80 $r" "lan-device 192.168.1.20 80")"
  SELFTEST_LINES="FAIL  lan-device 192.168.1.20:80 answered the guest ($r)"
  echo "verify $r $(verify_leak)"
done
"#;
    let out = desktop(body, &[])
        .ok()
        .split_lines()
        .iter()
        .map(|ln| ln.words().join(" "))
        .collect::<Vec<_>>();
    assert_eq!(
        out,
        [
            "probe reached HOLD",
            "verify reached HOLD",
            "probe refused HOLD",
            "verify refused HOLD",
            "probe blocked",
            "verify blocked",
            "probe error:Network_is_unreachable",
            "verify error:Network_is_unreachable"
        ],
        "{out:?}"
    );
}

#[test]
fn a_proof_killed_past_its_exit_trap_does_not_read_as_running() {
    // The OOM killer or kill -9 skips the EXIT trap, so proof.running stays.
    // status.json must not say a proof runs, or Verify waits for a proof that
    // never ends until a later one starts some 5 minutes on.
    let body = r#"
SCRIPT=$1; mkfifo "$T/wait"
tap_state() { echo up; }; guest_pid() { return 1; }; guest_path() { return 1; }; ip() { :; }; host_addrs() { :; }
running() { status_json up stopped | jq -er '.proof_running | tostring'; }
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
"#;
    let out = desktop(body, &[&script_path()]).ok().words();
    assert_eq!(
        out,
        [
            "alive=true",
            "marker-left",
            "killed=false",
            "empty=false",
            "reused=false"
        ]
    );
}

#[test]
fn a_proof_killed_past_its_trap_never_reads_as_running() {
    // The marker names the process that runs the proof, also when that is a
    // subshell: once it is killed with -9 (no EXIT trap), the proof is over.
    let body = r#"
fence_snapshot() { echo "1 1 up"; }; write_status() { :; }; canary_stop() { :; }; selftest_once() { sleep 5; }
( proof_desktop ) >/dev/null 2>&1 &
P=$!
for _ in $(seq 100); do [ -s "$RUN_DIR/proof.running" ] && break; sleep 0.1; done
proof_running && echo RUNNING || echo NOT-RUNNING
kill -9 "$P"; wait "$P" 2>/dev/null || true
proof_running && echo RUNNING || echo NOT-RUNNING
"#;
    assert_eq!(desktop(body, &[]).ok().words(), ["RUNNING", "NOT-RUNNING"]);
}

fn gen_bump_targets_exact_path_and_rejects_directory_or_lost_lock(case: &str) {
    // Outside-diff finding at :1777 + transition primitive: gen_bump targets
    // $RUN_DIR/gen exactly (mv -fT) under link_lock_held. A directory at gen,
    // a lost lock, a failed stage write, or a failed rename all fail closed and
    // keep leak_unhold's markers intact.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    if case == "regular-file" {
        assert_eq!(
            out,
            [
                "rc=0",
                "STATE_LEAK=gone",
                "RUN_LEAK=gone",
                "GEN=4",
                "STAGE_LEFT=0"
            ],
            "{out:?}"
        );
    } else {
        if case == "directory" {
            assert_eq!(
                out,
                [
                    "rc=1",
                    "STATE_LEAK=kept",
                    "RUN_LEAK=kept",
                    "GEN=dir:0",
                    "STAGE_LEFT=0"
                ],
                "{out:?}"
            );
        } else {
            assert_eq!(
                out,
                [
                    "rc=1",
                    "STATE_LEAK=kept",
                    "RUN_LEAK=kept",
                    "GEN=3",
                    "STAGE_LEFT=0"
                ],
                "{out:?}"
            );
        }
    }
}

cases!(gen_bump_targets_exact_path_and_rejects_directory_or_lost_lock {
    regular_file("regular-file");
    directory("directory");
    lock_lost("lock-lost");
    stage_write_fails("stage-write-fails");
    rename_fails("rename-fails");
});

fn desktop_start_keeps_leak_hold_until_qemu_is_confirmed_running(outcome: &str) {
    // Finding 4915722623 (Major): Start keeps the leak hold while starting the
    // guest, waits for confirmed QEMU liveness outside the fence lock, rechecks
    // under the lock, and ONLY THEN bumps gen and releases the leak hold. On
    // any failure, the leak hold and gen stay intact and prior stopped state is
    // restored.
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
"#, STAND_IN_QEMU, r#"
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
"#].concat();
    let out = desktop(&body, &[outcome]).ok().split_lines();
    if outcome == "qemu-confirmed" {
        assert_eq!(
            out[..6],
            [
                "rc=0",
                "HOLD_STATE=gone",
                "HOLD_RUN=gone",
                "STOP_STATE=gone",
                "STOP_RUN=gone",
                "GEN=4"
            ],
            "{out:?}"
        );
        assert!(out.has("systemctl enable hold=yes"), "{out:?}");
        assert!(out.has("systemctl start hold=no"), "{out:?}");
        assert!(out.has("guard_pass"), "{out:?}");
    } else {
        assert_eq!(out[0], "rc=1", "{out:?}");
        assert!(out.has("HOLD_STATE=kept"), "{out:?}");
        assert!(out.has("HOLD_RUN=kept"), "{out:?}");
        assert!(out.has("GEN=3"), "{out:?}");
        assert!(!out.has("guard_pass"), "{out:?}");
        if outcome != "lock-lost-before-unhold" {
            assert!(out.has("STOP_STATE=kept"), "{out:?}");
            assert!(out.has("STOP_RUN=kept"), "{out:?}");
            assert!(out.has("systemctl disable hold=yes"), "{out:?}");
        }
    }
}

cases!(desktop_start_keeps_leak_hold_until_qemu_is_confirmed_running {
    qemu_never_starts("qemu-never-starts");
    qemu_exits_before_finalize("qemu-exits-before-finalize");
    lock_lost_before_unhold("lock-lost-before-unhold");
    unhold_rename_fails("unhold-rename-fails");
    unhold_release_fails("unhold-release-fails");
    qemu_confirmed("qemu-confirmed");
});

#[test]
fn desktop_start_phase3_stop_recheck_blocks_leak_unhold_when_stop_lands_after_phase2() {
    // A Stop lands in the gap after Phase 2 confirmed QEMU running and before
    // Phase 3 acquires the fence lock. Without _start_finalize_prepare's
    // stop_held recheck, Start would bump gen, release the leak hold, and
    // report success over the Stop.
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
"#, STAND_IN_QEMU, r#"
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
"#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(
        out[..7],
        [
            "rc=1",
            "HOLD_STATE=kept",
            "HOLD_RUN=kept",
            "STOP_STATE=kept",
            "STOP_RUN=kept",
            "GEN=3",
            "WARNED=superseded"
        ],
        "{out:?}"
    );
    assert!(!out.has("guard_pass"), "{out:?}");
}

fn astra1_red_verify_exit_trap_repairs_even_when_hold_unlink_fails(case: &str) {
    // Astra 1 (P0): if unlinking $RUN_DIR/hold fails under set -e during red
    // verify (or an earlier step aborts into the EXIT trap), the trap must cut
    // the guest and run guard_pass as the verified hold owner without aborting
    // on a repeated fallible rm -f.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    assert!(out.has("GUARD_REPAIRED"), "{out:?}");
    if case == "mid-run-abort" {
        assert!(out.has("TAP_DOWN"), "{out:?}");
        assert!(out.has("LINK_CUT"), "{out:?}");
        assert!(!out.has("POST_REPAIR_CHECK"), "{out:?}");
        assert!(!out.has("GREEN_PROBE"), "{out:?}");
    } else {
        assert!(out.has("POST_REPAIR_CHECK"), "{out:?}");
        assert!(!out.has("TAP_DOWN"), "{out:?}");
        assert!(!out.has("LINK_CUT"), "{out:?}");
    }
}

cases!(astra1_red_verify_exit_trap_repairs_even_when_hold_unlink_fails {
    rm_hold_fails("rm-hold-fails");
    mid_run_abort("mid-run-abort");
});

#[test]
fn r8_start_body_keeps_set_e_so_a_failed_proof_lock_open_aborts_honestly() {
    // The Start body is called plainly, not on the left of ||, so set -e still
    // applies inside it. When the proof lock cannot be opened (here it is a
    // directory), Start must stop at that line, not go on to report a proof
    // that "still runs after N s".
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(out, ["RC=nonzero", "FALSE_PROOF_MSG=no"], "{out:?}");
}

fn r7_2_stop_verify_waits_for_timeout_stop_and_never_falsely_claims_enabled(case: &str) {
    // Round 7 item 2 (Major): stop verification must wait up to TimeoutStopUSec
    // (+ margin) so a 38 s shutdown succeeds, and if it still times out after
    // disable succeeded, the message must never say "remains enabled".
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    let err = out[1..].join("\n");
    if case == "slow-stop-succeeds" {
        assert_eq!(out[0], "rc=1 ticks=38", "{out:?}");
        assert!(err.contains("the prior state was restored"), "{err:?}");
        assert!(!err.contains("remains enabled"), "{err:?}");
    } else {
        assert!(out[0].starts_with("rc=1 "), "{out:?}");
        assert!(!err.contains("remains enabled"), "{err:?}");
        assert!(err.contains("was disabled"), "{err:?}");
    }
}

cases!(r7_2_stop_verify_waits_for_timeout_stop_and_never_falsely_claims_enabled {
    slow_stop_succeeds("slow-stop-succeeds");
    timeout_after_disable("timeout-after-disable");
});

fn a_leak_found_while_the_guest_starts_puts_the_stopped_state_back(undo: &str) {
    let body = r#"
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
"#;
    let out = desktop(body, &[undo]).ok().split_lines();
    assert_eq!(out[..3], ["rc=1", "stop=kept", "leak=kept"], "{out:?}");
    let text = out[4..].join("\n");
    assert!(!text.contains("guard_pass"), "{out:?}");
    assert!(text.contains("a leak hold appeared"), "{out:?}");
    if undo == "works" {
        assert_eq!(out[3], "guest=stopped", "{out:?}");
        assert!(text.contains("the prior state was restored"), "{out:?}");
    } else {
        assert!(!text.contains("restored"), "{out:?}");
        assert!(text.contains("remains enabled"), "{out:?}");
    }
}

cases!(a_leak_found_while_the_guest_starts_puts_the_stopped_state_back {
    works("works");
    fails("fails");
});

fn an_old_proof_is_no_pass(up: &str, ok: &str, shown: bool, due: Option<bool>) {
    let body = r#"
uptime_now() { echo 100000.55; }; echo 3 >"$RUN_DIR/gen"; echo "$1" >"$RUN_DIR/proof.up"
printf '{"checked_at": 5, "gen": 3, "ok": %s, "leak": false, "lines": []}\n' "$2" >"$RUN_DIR/proof.json"
[ "$(proof_json)" = null ] && echo none || echo shown
proof_due && echo due || echo wait
"#;
    let got = desktop(body, &[up, ok]).ok().words();
    assert_eq!(got[0], if shown { "shown" } else { "none" });
    if let Some(due) = due {
        assert_eq!(got[1], if due { "due" } else { "wait" });
    }
}

cases!(an_old_proof_is_no_pass {
    up_5_3_99000_10_true_shown_not_due("5 3 99000.10", "true", true, Some(false));
    up_5_3_77800_10_true_shown_due("5 3 77800.10", "true", true, Some(true));
    up_5_3_77799_10_true_not_shown_due("5 3 77799.10", "true", false, Some(true));
    up_5_3_100001_10_true_not_shown_due("5 3 100001.10", "true", false, Some(true));
    up_5_3_true_not_shown_due("5 3 ", "true", false, Some(true));
    up_empty_true_not_shown_due("", "true", false, Some(true));
    // The time of another proof: an older script wrote this one.
    up_4_3_99000_10_true_not_shown_due("4 3 99000.10", "true", false, Some(true));
    up_5_2_99000_10_true_not_shown_due("5 2 99000.10", "true", false, Some(true));
    // A leak does not go away with time.
    up_5_3_1_10_false_shown_due_none("5 3 1.10", "false", true, None);
});

#[test]
fn the_proof_file_has_no_field_that_an_older_reader_refuses() {
    let body = [
        PROOF,
        r#"
(proof_desktop); jq -er 'keys_unsorted | join(" ")' "$RUN_DIR/proof.json"
[ "$(proof_json)" = null ] && echo old || echo counts
"#,
    ]
    .concat();
    let out = desktop(&body, &[])
        .env("LINES", "ok    x\n")
        .env("MOVE", "no")
        .env("RC", "0")
        .ok()
        .split_lines();
    assert_eq!(out, ["checked_at gen ok leak earners lines", "counts"]);
}

#[test]
fn a_leak_that_cannot_be_recorded_kills_the_guest_at_once() {
    // The stop alone takes as long as the guest's shutdown, and a pass may
    // connect the guest until then.
    let body = [FAILING, r#"STATE=/dev/null; ln -s /dev/null/x "$RUN_DIR/leak"; leak_hold; cat "$T/tap" "$T/calls" "#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(out[0], "down", "{out:?}");
    assert!(
        out.has("systemctl disable -q cashpilot-vm.service"),
        "{out:?}"
    );
    assert_eq!(
        out[out.len() - 2..],
        ["systemctl stop --no-block cashpilot-vm.service", "killed"],
        "{out:?}"
    );
}

#[test]
fn a_leak_is_held_before_the_proofs_time_is_up() {
    // The namespace does not answer. The hold comes within seconds of the answer.
    let body = [&clock(), r#"
DESKTOP=1; eval "real_hold() $(declare -f leak_hold | tail -n +2)"
SELFTEST_HOLD_LEAK=1; cuts_move() { [ -e "$STATE/leak" ] || adv 2; }; eval "$(declare -f nsx | sed '1s/nsx/real_nsx/')"
nsx() { [ -e "$STATE/leak" ] || { real_nsx "$@" || true; spent >"$T/before"; return 1; }; return 1; }
selftest_hold_answer "192.168.1.20 80 reached" "lan-device 192.168.1.20 80"; leak_held && echo held; cat "$T/before"
"#].concat();
    let out = desktop(&body, &[])
        .env("SCRIPT_FILE", &script_path())
        .ok()
        .words();
    assert_eq!(out[0], "held", "{out:?}");
    assert!(float(&out[1]) <= 15.0, "{out:?}");
}

#[test]
fn the_waits_for_a_proof_follow_its_limit() {
    let body = r#"
mkdir -p "$UNIT_DIR"; units_write; sed -n 's/^TimeoutStartSec=//p' "$UNIT_DIR/cashpilot-vm-proof.service"
flock() { echo "$2"; }; proof_lock_verify; echo "$START_PROOF_WAIT"
"#;
    let [unit, verify, start] = take(
        desktop(body, &[])
            .ok()
            .words()
            .iter()
            .map(|n| int(n))
            .collect::<Vec<_>>(),
    );
    // systemd's own stop timeout of 90 s comes after the unit's limit.
    assert!(verify > unit, "{:?} {:?} {:?}", unit, verify, start);
    assert!(
        start >= unit + 90 + 20,
        "{:?} {:?} {:?}",
        unit,
        verify,
        start
    );
}

#[test]
fn the_controls_of_a_proof_end_by_its_deadline() {
    let body = r#"
nsx() { echo "namespace $NSX_LIMIT" >>"$T/limits"; }; timeout() { echo "host $3" >>"$T/limits"; }; : >"$T/limits"
SECONDS=0; echo "192.168.1.1 53" | PROOF_DEADLINE=40 run_controls
SECONDS=50; echo "192.168.1.1 53" | PROOF_DEADLINE=40 run_controls; cat "$T/limits"
"#;
    let out = desktop(body, &[]).ok().split_lines();
    let [namespace, host] = take(out);
    for (line, place) in [(namespace, "namespace "), (host, "host ")] {
        let limit = int(line.strip_prefix(place).unwrap_or_else(|| panic!("{line}")));
        assert!((1..=40).contains(&limit), "{line}");
    }
}

#[test]
fn the_listeners_of_a_self_test_hold_none_of_its_locks() {
    let body = [
        CANARY,
        r#"
exec 6>"$T/l6" 7>"$T/l7" 8>"$T/l8" 9>"$T/l9"; canary_start
for p in $(cat "$T/canaries"); do readlink /proc/"$p"/fd/* | grep -c "$T/l[6-9]" || true; done
"#,
    ]
    .concat();
    assert_eq!(desktop(&body, &[]).ok().words(), ["0", "0"]);
}

#[test]
fn the_probes_of_a_self_test_hold_none_of_its_locks() {
    let body = r#"
exec 6>"$T/l6" 7>"$T/l7" 8>"$T/l8" 9>"$T/l9"; canary_start() { :; }; worker_status_ok() { :; }; guest_ssh() { :; }; guest_layers() { :; }
probe_targets() { echo "lan-device 192.168.1.20 80"; }; run_controls() { cat; }
run_probes_from_guest() { cat >/dev/null; readlink /proc/"$BASHPID"/fd/* | grep -c "$T/l[6-9]" >"$T/n" || true; }
selftest_once quiet || true; cat "$T/n"
"#;
    assert_eq!(desktop(body, &[]).ok().words(), ["0"]);
}

fn a_verify_that_ends_early_stops_its_listeners(how: &str, red: &str) {
    let body = [CANARY, r#"
need_root() { :; }; load_conf() { :; }; guest_pid() { echo 1; }; tap_up() { :; }; tap_state() { echo up; }; nsx() { :; }; ipt() { :; }
guard_pass() { :; }; write_status() { :; }; echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"
probe_targets() { touch "$T/probing"; command sleep 0.5; }; run_controls() { [ "$HOW" != error ] || die "it failed"; command sleep 0.5; }
# A group of its own: INT goes to all of it, as Ctrl-C does, and the others to verify alone.
HOW=$1; set -m; ( trap - EXIT; set +m; selftest_once() { canary_start; probe_targets; run_controls; command sleep 3; }; cmd_verify $2 ) >/dev/null 2>&1 & V=$!
set +m; for _ in $(seq 100); do [ ! -e "$T/probing" ] || break; command sleep 0.05; done
case "$1" in error) ;; INT) builtin kill -s INT -- "-$V" ;; *) kill -s "$1" "$V" ;; esac; wait "$V" || true
for p in $(cat "$T/canaries"); do case "$(ps -o stat= -p "$p" || true)" in "" | Z*) echo gone ;; *) echo listens ;; esac; done
"#].concat();
    assert_eq!(desktop(&body, &[how, red]).ok().words(), ["gone", "gone"]);
}

cases!(a_verify_that_ends_early_stops_its_listeners {
    term_red_empty("TERM", "");
    int_red_empty("INT", "");
    hup_red_empty("HUP", "");
    error_red_empty("error", "");
    term_prove_red("TERM", "--prove-red");
    int_prove_red("INT", "--prove-red");
    hup_prove_red("HUP", "--prove-red");
    error_prove_red("error", "--prove-red");
});
