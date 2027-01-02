//! The guard: what a pass checks, what it writes for the page, and when it cuts the guest.

use super::lab::*;
use super::stubs::*;
use regex::Regex;
use serde_json::json;

#[test]
fn a_block_without_a_live_control_proves_nothing() {
    let (rc, lines) = selftest(
        r"192.168.1.1 53 blocked\n192.168.1.20 22 blocked\n",
        r"192.168.1.1 53 live\n192.168.1.20 22 blocked\n",
        0,
    );
    assert_eq!(rc, 0);
    assert!(lines.contains("skip  lan-device 192.168.1.20:22 blocked, but proves nothing"));
    assert!(!lines.contains("ok    lan-device"));
}

#[test]
fn the_status_file_is_readable_by_all_under_umask_077() {
    // umask 077 makes $RUN_DIR untraversable for Desktop. A status folder left
    // 0700 must be opened up too.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(out[0].words(), ["755", "644"], "{:?}", out[0]);
    let status = json(&out[1..].join("\n"));
    assert_eq!(status["schema"], 1);
    assert_eq!(status["gen"], 7);
    assert_eq!(
        status["guard"],
        json!({"state": "ok", "reason": "drift repaired"})
    );
    assert_eq!(status["tap"], "up");
    assert_eq!(status["guest"], "running");
    assert_eq!(status["stopped"], true);
    assert_eq!(status["host_rules"], "ok");
    assert_eq!(
        status["path"],
        json!({"uplink": "eth0", "gateway": "192.168.1.1", "main_default": {"dev": "eth0", "gateway": "192.168.1.1"}, "addrs": ["192.168.1.10", "100.101.102.103"]})
    );
    assert_eq!(status["proof"]["gen"], 7);
    assert_eq!(status["cuts"], json!([]));
    assert!(status["last_cut"].is_null());
    assert!(status["checked_at"].is_i64());
}

#[test]
fn a_status_write_after_the_guard_keeps_the_guards_own_check_time() {
    // A proof or Start writes status.json after the guard's pass. Desktop ages
    // the guard's ok by checked_up, so it must stay the time of the check, not
    // of the write: a dead guard's ok goes stale at 150 s.
    let body = r#"
tap_state() { echo up; }; guest_pid() { return 1; }; guest_path() { echo "eth0 192.168.1.1"; }; ip() { :; }; host_addrs() { :; }
uptime_now() { echo 100.00; }; write_guard_state ok match "$(status_path_json)"
uptime_now() { echo 220.00; }; write_status
cat "$STATUS_DIR/status.json"
"#;
    let status = json(&desktop(body, &[]).ok());
    assert_eq!(status["guard"]["state"], "ok");
    assert_eq!(status["checked_up"], 100.0);
}

fn every_guard_pass_writes_the_status_in_desktop_mode_only(desktop: bool) {
    let body = r#"
DESKTOP=$1; load_conf() { :; }; GUARD_LOCKED=1; CONF=$(mktemp); log() { :; }; warn() { :; }
tap_state() { echo down; }; guest_pid() { return 1; }; guest_path() { echo "eth0 192.168.1.1"; }; host_addrs() { :; }; ip() { :; }
# A pass that fails early, then one that ends on a match.
ns_ready() { return 1; }; net_up() { return 1; }; link_cut() { :; }
guard_pass || true
jq -er '.guard.state' "$STATUS_DIR/status.json" 2>/dev/null || echo none
rm -rf "$STATUS_DIR"
ns_ready() { :; }; render_ns_rules() { echo rules; }; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
ns_fingerprint() { echo g; }; tap_up() { :; }; host_rules_ensure() { :; }; push_state_to_guest() { echo PUSHED; }
echo yes >"$STATE/provisioned"
guard_earners() { :; }; guard_guest_internet() { :; }; proof_if_due() { :; }
guard_pass; guard_after
jq -er '.guard.state' "$STATUS_DIR/status.json" 2>/dev/null || echo none
"#;
    let out = super::lab::desktop(body, &[if desktop { "1" } else { "0" }])
        .ok()
        .words();
    // Desktop mode writes nothing into the guest; server mode still does.
    assert_eq!(
        out,
        if desktop {
            lines!["failed", "ok"]
        } else {
            lines!["none", "PUSHED", "none"]
        }
    );
}

cases!(every_guard_pass_writes_the_status_in_desktop_mode_only {
    desktop(true);
    server(false);
});

fn status_reports_unknown_when_guest_identity_cannot_be_confirmed(state: &str) {
    // 0 -> running, 1 -> stopped, 2 -> unknown in both status.json and
    // cashpilot-vm status (text and --json). An unconfirmed QEMU PID must
    // never be reported as "stopped".
    // A PID file that is there but cannot be read (status runs without root).
    let setup = match state {
        "running" => "P=$(stand_in); echo \"$P\" >\"$RUN_DIR/qemu.pid\"\n",
        "stopped" => "rm -f \"$RUN_DIR/qemu.pid\"\n",
        "unknown" => {
            r#"P=$(stand_in); echo "$P" >"$RUN_DIR/qemu.pid"
readlink() { if [ "$1" = "/proc/$P/exe" ]; then return 1; else command readlink "$@"; fi; }
"#
        }
        "unreadable-pid-file" => {
            r#"P=$(stand_in); echo "$P" >"$RUN_DIR/qemu.pid"
cat() { if [ "$1" = "$RUN_DIR/qemu.pid" ]; then return 1; else command cat "$@"; fi; }
"#
        }
        _ => unreachable!(),
    };
    let want = if state == "unreadable-pid-file" {
        "unknown"
    } else {
        state
    };
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
load_conf() { :; }; tap_state() { echo down; }; tap_up() { return 1; }
guest_path() { return 1; }; ip() { :; }; host_addrs() { :; }
WORKER_NAME=w HOST_WORKER=hw VM_RAM_MB=2048 OWNER_UID=1000
"#, STAND_IN_QEMU, setup, r#"echo "===STATUS_JSON==="
status_json down "$(guest_word)"
echo "===CLI_JSON==="
cmd_status --json
echo "===CLI_TEXT==="
cmd_status
"#].concat();
    let out = desktop(&body, &[]).ok();
    let [_, rest] = take(out.parts_n("===STATUS_JSON===\n", 1));
    let [sj_raw, rest] = take(rest.parts_n("===CLI_JSON===\n", 1));
    let [cj_raw, text_raw] = take(rest.parts_n("===CLI_TEXT===\n", 1));
    let sj = json(&sj_raw);
    let cj = json(&cj_raw);
    assert_eq!(sj["guest"], want, "{sj:?}");
    assert_eq!(cj["guest"], want, "{cj:?}");
    if want == "running" {
        assert!(cj["rss_mb"].is_i64(), "{cj:?}");
    } else {
        assert!(cj["rss_mb"].is_null(), "{cj:?}");
    }
    assert!(
        text_raw
            .split_lines()
            .iter()
            .any(|ln| ln.starts_with(&format!("  guest:  {want}"))),
        "{text_raw:?}"
    );
}

cases!(status_reports_unknown_when_guest_identity_cannot_be_confirmed {
    running("running");
    stopped("stopped");
    unknown("unknown");
    unreadable_pid_file("unreadable-pid-file");
});

fn a_cut_is_reported_only_once_the_guest_is_proven_gone(mainpid: &str, rc: i64) {
    // ip netns exec fails: the tap's state cannot be read, so it is never
    // taken for down. The guest is killed, and cut only once it is gone. A
    // kill, never the unit's graceful stop: that asks the guest over ssh and
    // waits a minute before any signal, with the link unproven.
    let out = run(
        r#"
is_unraid() { return 1; }  # a systemd host, even on an Unraid test runner
MAINPID=$1; CALLS=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }
nsx() { return 1; }; pgrep() { return 1; }
systemctl() { echo "systemctl $*" >>"$CALLS"; [ "$1" = show ] && echo "$MAINPID"; return 0; }
tap_state; rc=0; link_cut || rc=$?; echo "rc=$rc"; cat "$CALLS"
"#,
        &[mainpid],
    );
    let lines = out.split_lines();
    assert_eq!(
        lines[..5],
        lines![
            "unreadable",
            format!("rc={rc}"),
            "systemctl show -p ActiveState --value cashpilot-vm.service",
            "systemctl kill -s KILL cashpilot-vm.service",
            "systemctl show -p MainPID --value cashpilot-vm.service"
        ],
        "{lines:?}"
    );
    assert!(
        set_of(&lines[5..]).is_subset(&set_of(&[
            "systemctl show -p MainPID --value cashpilot-vm.service"
        ])),
        "{lines:?}"
    );
}

cases!(a_cut_is_reported_only_once_the_guest_is_proven_gone {
    mainpid_0_rc_0("0", 0);
    mainpid_4242_rc_1("4242", 1);
});

fn a_config_that_cannot_be_read_still_lowers_the_link(entry: &str) {
    // The config is gone or unreadable (Unraid's flash dropped out). The
    // namespace and the tap have fixed names, so stop, net-down and the
    // guard still lower the link before they give up. With no namespace at
    // all (nothing installed), the guard touches nothing.
    let body = r#"
ENTRY=$1; need_root() { :; }; load_conf() { return 1; }; log() { :; }; warn() { :; }
ns_exists() { [ "$ENTRY" != guard-no-namespace ]; }
nsx() { echo "nsx $*"; }
case "$ENTRY" in
  guard*) guard_pass ;;
  *) (main "$ENTRY") || true ;;
esac
"#;
    let out = desktop(body, &[entry]).ok().split_lines();
    assert_eq!(
        out,
        if entry == "guard-no-namespace" {
            Vec::<String>::new()
        } else {
            lines!["nsx ip link set cpvm-tap down"]
        },
        "{out:?}"
    );
}

cases!(a_config_that_cannot_be_read_still_lowers_the_link {
    stop("stop");
    net_down("net-down");
    guard("guard");
    guard_no_namespace("guard-no-namespace");
});

#[test]
fn the_guard_cuts_when_the_routes_for_the_overlap_check_cannot_be_read() {
    let body = [
        GUARD_DESKTOP,
        r#"
touch "$T/up"; path_inputs() { echo p; }; net_conflict() { return 1; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"; [ -e "$T/up" ] && echo UP || echo DOWN
"#,
    ]
    .concat();
    assert_eq!(
        desktop(&body, &[]).ok().split_lines(),
        ["rc=1", "cut", "DOWN"]
    );
}

#[test]
fn a_fingerprint_that_could_not_be_read_is_never_a_match() {
    // The live fingerprint fails but prints what the golden copy holds (a
    // golden saved from the same failed reads). The guard must not take it
    // for a match and raise the link.
    let body = [
        GUARD_DESKTOP,
        r#"
path_inputs() { echo p; }; net_up() { :; }; apply_ns_rules() { :; }
ns_fingerprint() { echo g; return 1; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"; [ -e "$T/up" ] && echo UP || echo DOWN
"#,
    ]
    .concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(out, ["rc=1", "cut", "DOWN"], "{out:?}");
}

fn every_event_that_lowers_the_tap_moves_the_cut_count_before_and_after(event: &str) {
    // A proof samples the count and the tap at each end. A count that moved
    // only before the tap went down (link_cut), or not at all (net_up), reads
    // the same at a proof's end as at a start taken just before the lower.
    // The count is seeded, so a count that went up and back (7, 8, 7) is
    // caught: it must rise at the lower and again by the end.
    let out = run(
        r#"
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
echo "$(cat "$T/before") | $(tr '
' ' ' <"$T/at-lower")| $(count)"
"#,
        &[event],
    );
    // Every lower is noted. link_cut moves the count before its one lower;
    // net_up lowers once before its lock, so that lower sees the count as it
    // was, and again in its locked setup, after the first move.
    let want = match event {
        "link_cut" => "7 | 8 | 9",
        "net_up" => "7 | 7 8 | 9",
        _ => unreachable!(),
    };
    assert_eq!(out.words().join(" "), want, "{out:?}");
}

cases!(every_event_that_lowers_the_tap_moves_the_cut_count_before_and_after {
    link_cut("link_cut");
    net_up("net_up");
});

#[test]
fn the_status_is_written_under_the_short_lock_and_reads_the_tap_before_it() {
    // A call into the namespace can hang: never while a cut may wait.
    let body = r#"
tap_state() { echo "tap depth=$VERDICT_DEPTH" >>"$T/calls"; echo up; }; guest_word() { echo "guest depth=$VERDICT_DEPTH" >>"$T/calls"; echo running; }
flock() { echo "flock $*" >>"$T/calls"; }; status_json() { echo "json $1 $2 depth=$VERDICT_DEPTH" >>"$T/calls"; echo "{}"; }
write_status; echo "after=$VERDICT_DEPTH fence=$LINK_LOCKED" >>"$T/calls"; cat "$T/calls"
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        [
            "tap depth=0",
            "guest depth=0",
            "flock -w 2 10",
            "json up running depth=1",
            "after=0 fence=0"
        ]
    );
}

fn a_cut_and_a_new_gen_during_a_pass_reach_the_status_at_once(branch: &str) {
    // The pass cuts the guest (the network changed, or the namespace
    // drifted) and later raises it under a new gen. Until the pass ends,
    // which can take a minute, the page must not read the last pass's ok:
    // each cut and each new gen is published when it happens.
    let body = [
        GUARD_DESKTOP,
        r#"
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
"#,
    ]
    .concat();
    let out = desktop(&body, &[branch]).ok().split_lines();
    let cut = out.at("cut");
    let connect = out.at("connect");
    let between = out[cut..connect]
        .iter()
        .filter(|ln| ln.starts_with("status"))
        .cloned()
        .collect::<Vec<_>>();
    assert!(!between.is_empty(), "{out:?}");
    assert!(
        between.iter().all(|ln| ln.starts_with("status failed")),
        "{out:?}"
    );
    assert!(out[out.len() - 1].starts_with("status ok gen="), "{out:?}");
    assert_ne!(out[out.len() - 1], "status ok gen=0", "{out:?}");
}

cases!(a_cut_and_a_new_gen_during_a_pass_reach_the_status_at_once {
    network_change("network-change");
    drift("drift");
});

#[test]
fn guest_proc_scan_fails_closed_on_unreadable_live_cmdline() {
    // Finding 4922452615 (Minor): _guest_proc_scan must return 2 when a live
    // /proc/<pid> entry's cmdline cannot be opened, and skip vanished entries.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(out, ["unreadable_rc=2", "clean_rc=1"], "{out:?}");
}

#[test]
fn every_program_a_guard_pass_calls_has_a_limit() {
    // A wedged name service, D-Bus or kernel lock never ends by itself. The
    // calls go through lim, or through a helper that does.
    let text = script_text();
    let code = text
        .split_lines()
        .iter()
        .filter(|ln| !ln.trim().starts_with("#"))
        .map(|ln| ln.trim().to_string())
        .collect::<Vec<_>>();
    // Left: the helpers, and the install, which no guard pass runs.
    assert_eq!(
        code.iter()
            .filter(|ln| ln.contains("iptables -w"))
            .cloned()
            .collect::<Vec<_>>(),
        [r#"ipt() { lim 15 iptables -w 10 "$@"; }"#]
    );
    let direct = Regex::new(r"\bfirewall-cmd -").unwrap();
    assert_eq!(
        code.iter()
            .filter(|ln| {
                let called = |at: usize| !ln[..at].ends_with("has ") && !ln[..at].ends_with('/');
                ln.contains("firewall-cmd \"") || direct.find_iter(ln).any(|m| called(m.start()))
            })
            .cloned()
            .collect::<Vec<_>>(),
        [r#"fwcmd() { lim 10 firewall-cmd "$@"; }"#]
    );
    assert!(
        code.iter()
            .filter(|ln| search(r"\$\(getent", ln))
            .cloned()
            .collect::<Vec<_>>()
            .is_empty()
    );
    let out = run(
        r#"
d=$(mktemp -d); for n in iptables firewall-cmd getent; do printf '#!/bin/sh\nexec sleep 60\n' >"$d/$n"; command chmod +x "$d/$n"; done
PATH=$d:$PATH
timeout() { shift 3; echo "limited $1" >"$d/err"; command timeout -k 1 0.2 "$@"; }
for c in "ipt -S" "fwcmd --state" "uid_known_unrelated 1234567"; do rc=0; t=$SECONDS; $c 2>/dev/null || rc=$?
  echo "$(head -1 "$d/err") failed=$([ "$rc" != 0 ] && echo yes) quick=$([ $((SECONDS - t)) -lt 20 ] && echo yes)"; done
"#,
        &[],
    );
    assert_eq!(
        out.split_lines(),
        [
            "limited iptables failed=yes quick=yes",
            "limited firewall-cmd failed=yes quick=yes",
            "limited getent failed=yes quick=yes"
        ]
    );
}

fn a_guard_pass_that_ends_without_a_result_cuts_the_guest(case: &str, rc: i64, link: &str) {
    let body = [&guard_run(), r#"
case "$1" in hangs) c="sleep 60" ;; is-killed) c='kill -9 $$' ;; dies) c="exit 1" ;; fence-ok) c="exit 3" ;; passes) c="exit 0" ;; esac
echo "$c" >"$T/fake"; BASH_ARGV0=$T/fake
timeout() { if [ "$1 $2" = "-k 5" ]; then echo "$3" >>"$T/limit"; shift 3; command timeout -k 1 1 "$@"; else command timeout "$@"; fi; }
rc=0; guard_run || rc=$?; echo "rc=$rc limit=$(head -1 "$T/limit") $([ -e "$T/up" ] && echo UP || echo DOWN)"
"#].concat();
    assert_eq!(
        desktop(&body, &[case]).ok().split_lines(),
        lines![format!("rc={rc} limit=75 {link}")]
    );
}

cases!(a_guard_pass_that_ends_without_a_result_cuts_the_guest {
    hangs_rc_1_down("hangs", 1, "DOWN");
    is_killed_rc_1_down("is-killed", 1, "DOWN");
    dies_rc_1_down("dies", 1, "DOWN");
    // The fence checked out and only the server's host rules failed.
    fence_ok_rc_1_up("fence-ok", 1, "UP");
    passes_rc_0_up("passes", 0, "UP");
});

fn a_pass_that_cannot_get_its_lock_cuts_unless_a_test_holds_it(holder: &str, link: &str) {
    let body = [&guard_run(), r#"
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
"#].concat();
    assert_eq!(
        desktop(&body, &[holder]).ok().split_lines(),
        lines![format!("rc={} {link}", if link == "UP" { 0 } else { 1 })]
    );
}

cases!(a_pass_that_cannot_get_its_lock_cuts_unless_a_test_holds_it {
    hung_down("hung", "DOWN");
    verify_up("verify", "UP");
    red_test_up("red-test", "UP");
    old_verify_down("old-verify", "DOWN");
    verify_from_the_future_down("verify-from-the-future", "DOWN");
});

#[test]
fn a_failed_pass_never_leaves_the_link_up() {
    // A pass whose files cannot be written failed before it reached a cut.
    let body = [
        &guard_run(),
        r#"
path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { :; }
state_write() { case "$1" in *path.inputs) cat >/dev/null; return 1 ;; esac; cat >"$1"; }
rc=0; guard_pass || rc=$?; echo "rc=$rc $([ -e "$T/up" ] && echo UP || echo DOWN)"
"#,
    ]
    .concat();
    assert_eq!(desktop(&body, &[]).ok().split_lines(), ["rc=1 DOWN"]);
}

#[test]
fn a_time_still_to_come_is_no_age() {
    // Written before the clock went back. Each one would block for as long as
    // the clock went back.
    let body = r#"
now=$(date +%s); later=$((now + 7200))
echo "$$ $later" >"$RUN_DIR/hold"; hold_is_live && echo "hold live" || echo "hold gone"
DESKTOP=0; is_unraid() { return 1; }; systemctl() { echo "systemctl $*"; }; guest_ssh() { cat >/dev/null 2>&1 || true; echo pushed; }
cut_state_json() { echo '{}'; }; log() { :; }
echo "$later" >"$RUN_DIR/selftest.last"; : >"$RUN_DIR/selftest.asked"
declare -f push_state_to_guest | grep -q '"\$last" -le "\$now"' && echo "push checks"
declare -f selftest_if_asked | grep -q '"\$last" -gt "\$now"' && echo "self-test checks"
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        ["hold gone", "push checks", "self-test checks"]
    );
}

fn the_worker_key_is_read_to_its_length_and_no_further(size: i64, asks: bool) {
    let body = r#"
mkdir -p "$DESKTOP_DIR"; head -c "$1" /dev/zero | tr '\0' a >"$DESKTOP_DIR/worker.key"; warn() { :; }
head() { command head "$@" | tee "$T/read"; }; curl() { cat >/dev/null; echo asked; }
worker_status_body || echo refused; wc -c <"$T/read"
"#;
    let out = desktop(body, &[&size.to_string()]).ok().words();
    assert_eq!(
        out,
        lines![
            if asks { "asked" } else { "refused" },
            size.min(45).to_string()
        ],
        "{out:?}"
    );
}

cases!(the_worker_key_is_read_to_its_length_and_no_further {
    size_43_asks(43, true);
    size_44_not_asks(44, false);
    size_50000000_not_asks(50000000, false);
});

fn what_follows_a_good_pass_never_cuts_the_guest(case: &str, passes: i64, link: &str) {
    let body = [&guard_run(), r#"
case "$1" in hangs) c="sleep 60" ;; fails) c="exit 1" ;; network-changes) c='[ -e "$T/again" ] || { echo failed >"$RUN_DIR/guard.state"; rm -f "$T/up"; touch "$T/again"; }' ;; esac
export T RUN_DIR
{ echo 'if [ "$1" = guard-pass ]; then echo pass >>"$T/passes"; exit 0; fi'; echo "$c"; } >"$T/fake"; BASH_ARGV0=$T/fake
timeout() { if [ "$1 $2" = "-k 5" ]; then shift 3; command timeout -k 1 1 "$@"; else command timeout "$@"; fi; }
rc=0; guard_run || rc=$?; echo "rc=$rc passes=$(grep -c . "$T/passes") $([ -e "$T/up" ] && echo UP || echo DOWN)"
"#].concat();
    assert_eq!(
        desktop(&body, &[case]).ok().split_lines(),
        lines![format!("rc=0 passes={passes} {link}")]
    );
}

cases!(what_follows_a_good_pass_never_cuts_the_guest {
    hangs_passes_1_up("hangs", 1, "UP");
    fails_passes_1_up("fails", 1, "UP");
    network_changes_passes_2_down("network-changes", 2, "DOWN");
});

#[test]
fn the_limit_of_a_pass_covers_nothing_that_the_guest_answers() {
    let body = [GUARD_DESKTOP, r#"
touch "$T/up"; path_inputs() { echo A; }; echo yes >"$STATE/provisioned"
for f in guard_earners guard_guest_internet push_state_to_guest proof_if_due selftest_if_asked guest_ssh; do eval "$f() { echo $f >>\"\$CALLS\"; }"; done
guard_pass; echo "pass: $(tr '\n' ' ' <"$CALLS")"; DESKTOP=0; guard_pass; echo "server: $(tr '\n' ' ' <"$CALLS")"
"#].concat();
    assert_eq!(
        desktop(&body, &[])
            .ok()
            .split_lines()
            .iter()
            .map(|ln| ln.trim().to_string())
            .collect::<Vec<_>>(),
        ["pass:", "server:"]
    );
}

#[test]
fn the_cut_ends_in_time_when_everything_hangs_and_two_guests_match() {
    // The namespace, the process list, systemd, the name service and the log do
    // not answer. What each call may take, as the script limits it, adds up to
    // less than the cut's limit, with two processes that bear the guest's name.
    let body = [STAND_IN_QEMU, r#"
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
"#].concat();
    for pgrep_hangs in ["no", "yes"] {
        let (first, calls) = head(desktop(&body, &[pgrep_hangs]).ok().split_lines());
        let first = first.words();
        let (took, limit) = (int(&first[1]), int(&first[3]));
        let calls = calls.iter().map(|ln| ln.words());
        let (times, names): (Vec<i64>, Vec<String>) =
            calls.map(|c| (int(&c[0]), c[1].clone())).unzip();
        assert!(
            !names.has("getent"),
            "the cut asks the name service nothing"
        );
        assert!(
            names.has_all(&["ip", "systemctl", "pgrep", "logger"]),
            "{names:?}"
        );
        let kill = names.at("systemctl");
        let before: i64 = times[..kill].iter().sum();
        let one_round = times[kill] + times[kill + names[kill..].at("pgrep")] + 1;
        let each = names.iter().zip(&times);
        let logs: i64 = each.filter(|(n, _)| *n == "logger").map(|(_, t)| t).sum();
        // The last round begins within 5 s. 2 s for the lock, 3 s for the files.
        let all = before + 5 + one_round + logs + 2 + 3;
        assert!(all <= limit, "{before} {one_round} {logs} {limit}");
        // Nothing but the rounds, however many processes there are.
        let last = names.iter().rposition(|n| n == "pgrep").unwrap();
        let rounds = &names[kill..=last];
        assert_eq!(
            rounds,
            ["systemctl", "pgrep"].repeat(rounds.len() / 2),
            "{names:?}"
        );
        assert!(took <= 12);
    }
}

fn a_writer_that_began_before_a_cut_never_puts_ok_back(writer: &str) {
    // It holds the fence lock and has read the link as up. The cut does not wait
    // for it. What the writer then writes must say what the cut said.
    let body = [&guard_run(), r#"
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
jq -er '"\(.guard.state) \(.guard.reason) \(.tap)"' "$STATUS_DIR/status.json"
head -1 "$RUN_DIR/guard.state"
"#].concat();
    let out = desktop(&body, &[writer])
        .env("SCRIPT_FILE", &script_path())
        .ok()
        .split_lines();
    assert_eq!(out, ["failed the cut down", "failed"], "{out:?}");
}

cases!(a_writer_that_began_before_a_cut_never_puts_ok_back {
    status("status");
    pass("pass");
});

fn a_held_guest_gets_no_ok(hold: &str, why: &str) {
    // Set while the pass is at its end: no cut moved the count yet.
    let body = [&guard_run(), r#"
path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { [ "${1:0:1}" = "{" ]; }; units_refresh() { :; }; sleep_end() { :; }
touch "$RUN_DIR/$1"; rc=0; guard_pass || rc=$?; echo "rc=$rc"; head -2 "$RUN_DIR/guard.state"
"#].concat();
    let out = desktop(&body, &[hold]).ok().split_lines();
    assert_eq!(out[..2], ["rc=0", "failed"], "{out:?}");
    assert!(out[2].starts_with(why), "{out:?}");
}

cases!(a_held_guest_gets_no_ok {
    asleep_the_computer_sleeps("asleep", "the computer sleeps");
    leak_a_test_found_a_way_out("leak", "a test found a way out");
});

fn the_guard_looks_again_after_what_came_during_its_last_step(
    desktop: &str,
    meanwhile: &str,
    passes: i64,
) {
    let body = [&guard_run(), r#"
DESKTOP=$1
case "$2" in
  nothing) c=: ;; event) c='echo "ab 1" >"$RUN_DIR/net.events"' ;; link-down) c='rm -f "$T/up"' ;;
  stopped) c='rm -f "$T/up"; : >"$STATE/stopped"' ;; leak) c='rm -f "$T/up"; : >"$STATE/leak"; echo failed >"$RUN_DIR/guard.state"' ;;
esac
export T RUN_DIR STATE
{ echo 'if [ "$1" = guard-pass ]; then echo pass >>"$T/passes"; exit 0; fi'; echo "$c"; } >"$T/fake"; BASH_ARGV0=$T/fake
guard_run; grep -c . "$T/passes"
"#].concat();
    assert_eq!(
        super::lab::desktop(&body, &[desktop, meanwhile])
            .ok()
            .words(),
        lines![passes.to_string()]
    );
}

cases!(the_guard_looks_again_after_what_came_during_its_last_step {
    desktop_1_nothing_passes_1("1", "nothing", 1);
    desktop_1_event_passes_2("1", "event", 2);
    desktop_1_link_down_passes_2("1", "link-down", 2);
    desktop_0_link_down_passes_2("0", "link-down", 2);
    // Held down: the link belongs there, so no pass is asked for.
    desktop_1_stopped_passes_1("1", "stopped", 1);
    desktop_1_leak_passes_1("1", "leak", 1);
});

#[test]
fn a_writer_that_froze_with_the_lock_writes_again_after_a_cut() {
    // It read guard.state and the tap, and stops right before the rename. The cut
    // waits 2 s for the lock and then writes without it. The writer goes on and
    // puts its old answer over the cut's.
    let body = [&guard_run(), r#"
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
jq -er '"\(.guard.state) \(.guard.reason) \(.tap)"' "$STATUS_DIR/status.json"
"#].concat();
    let out = desktop(&body, &[])
        .env("SCRIPT_FILE", &script_path())
        .ok()
        .split_lines();
    assert_eq!(out, ["failed the cut down"], "{out:?}");
}

fn an_ok_that_froze_before_a_cut_is_taken_back(file: &str) {
    // The pass has looked and stops right before the rename. The cut waits 2 s for
    // the lock and then writes without it. The old ok lands over the cut's result.
    let body = [&guard_run(), r#"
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
"#].concat();
    assert_eq!(
        desktop(&body, &[file]).ok().split_lines(),
        ["rc=2", r#""state": "failed""#, "failed"]
    );
}

cases!(an_ok_that_froze_before_a_cut_is_taken_back {
    fence_json("fence.json");
    guard_state("guard.state");
});

fn a_pass_whose_ok_cannot_be_written_fails(desktop: &str, fails: &str) {
    let body = [&guard_run(), r#"
DESKTOP=$1; FAILS=$2; path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { [ "${1:0:1}" = "{" ]; }; units_refresh() { :; }
case "$FAILS" in
  the-write) eval "real_files() $(declare -f guard_state_files | tail -n +2)"; guard_state_files() { [ "$1" != ok ] || return 1; real_files "$@"; } ;;
  the-lock) ( command flock 7; touch "$T/held"; exec sleep 8 ) 7>"$RUN_DIR/verdict.lock" & until [ -e "$T/held" ]; do command sleep 0.05; done ;;
esac
rc=0; guard_pass || rc=$?; echo "rc=$rc $([ -e "$T/up" ] && echo UP || echo DOWN)"; grep -o '"state.*"reason": "[^"]*"' "$RUN_DIR/fence.json"
"#].concat();
    let out = super::lab::desktop(&body, &[desktop, fails])
        .ok()
        .split_lines();
    assert_eq!(
        out,
        [
            "rc=1 DOWN",
            r#""state": "failed", "reason": "the guard's result could not be written""#
        ],
        "{out:?}"
    );
}

cases!(a_pass_whose_ok_cannot_be_written_fails {
    desktop_1_the_write("1", "the-write");
    desktop_0_the_write("0", "the-write");
    desktop_1_the_lock("1", "the-lock");
    desktop_0_the_lock("0", "the-lock");
});

#[test]
fn a_raise_that_writes_the_number_of_a_cut_does_not_take_the_cut_for_its_own() {
    // The raise read the count and stalls before it writes the next one. The cut
    // gets neither lock in time, and writes the same number.
    let body = [FAILING, r#"
cuts_note
eval "real_write() $(declare -f state_write | tail -n +2)"
state_write() {
  case "$*" in *cut.count) if [ "${SLOW:-}" = 1 ] && [ ! -e "$T/read" ]; then touch "$T/read"; until [ -e "$T/go" ]; do command sleep 0.05; done; fi ;; esac
  real_write "$@"
}
( SLOW=1; link_lock; rc=0; guard_raise || rc=$?; echo "raise=$rc tap=$(cat "$T/tap")"; link_unlock; rc=0; write_guard_state ok match || rc=$?; echo "ok=$rc" ) & W=$!
until [ -e "$T/read" ]; do command sleep 0.05; done
guest_cut_now "the cut"; touch "$T/go"; wait "$W"
"#].concat();
    assert_eq!(
        desktop(&body, &[]).ok().split_lines(),
        ["raise=2 tap=down", "ok=2"]
    );
}

fn one_record_of_a_cut_is_enough_to_keep_the_guest(blocked: &str, killed: bool) {
    let body = [FAILING, r#"
case "$1" in both) block "$RUN_DIR/cut.marks"; block "$RUN_DIR/cut.count" ;; *) block "$RUN_DIR/$1" ;; esac
cuts_note; ( guest_cut_now "the cut" ) 2>/dev/null; cat "$T/tap" "$T/calls"; cuts_current && echo unseen || echo seen
"#].concat();
    assert_eq!(
        desktop(&body, &[blocked]).ok().words(),
        if killed {
            lines!["down", "killed", "unseen"]
        } else {
            lines!["down", "seen"]
        }
    );
}

cases!(one_record_of_a_cut_is_enough_to_keep_the_guest {
    cut_marks_not_killed("cut.marks", false);
    cut_count_not_killed("cut.count", false);
    both_killed("both", true);
});
