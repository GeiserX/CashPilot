//! Start and Stop, and what they leave when a step fails.

use super::lab::*;
use super::stubs::*;

fn the_guard_keeps_a_stopped_guest_down(stopped: bool) {
    let body = r#"
STOPPED=$1; CALLS=$(mktemp)
load_conf() { :; }; GUARD_LOCKED=1; CONF=$(mktemp); log() { :; }; write_status() { :; }
[ "$STOPPED" = yes ] && touch "$STATE/stopped"
ns_ready() { :; }; render_ns_rules() { echo rules; }; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
ns_fingerprint() { echo g; }; host_rules_ensure() { :; }
tap_up() { return 1; }
link_cut() { echo cut >>"$CALLS"; }; link_connect() { echo connect >>"$CALLS"; }
guard_pass; cat "$CALLS"
"#;
    let out = desktop(body, &[if stopped { "yes" } else { "no" }])
        .ok()
        .words();
    assert_eq!(
        out,
        if stopped {
            lines!["cut"]
        } else {
            lines!["connect"]
        }
    );
}

cases!(the_guard_keeps_a_stopped_guest_down {
    stopped(true);
    not_stopped(false);
});

#[test]
fn stop_lasts_and_start_takes_it_back() {
    let body = r#"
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
"#;
    // The cut comes before the wait for the guest's shutdown, and the tap goes
    // down before the cut waits for its lock.
    // The unit under the fence lock, then the watcher's start after it,
    // under no lock: no pass connects the guest until the watcher counts.
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        [
            "nsx ip link set cpvm-tap down",
            "link_cut",
            "systemctl disable -q --now --no-block cashpilot-vm.service",
            "systemctl show -p ActiveState --value cashpilot-vm.service",
            "write_status stopped=yes",
            "marker=yes",
            "systemctl show -p LoadState --value cashpilot-vm.service",
            "systemctl show -p ActiveState --value cashpilot-vm-net.service",
            "systemctl show -p ActiveState --value cashpilot-vm.service",
            "systemctl show -p UnitFileState --value cashpilot-vm.service",
            "systemctl enable -q --now --no-block cashpilot-vm.service",
            "systemctl start cashpilot-vm-netwatch.service",
            "guard_pass stopped=no",
            "write_status stopped=no",
            "marker=no"
        ]
    );
}

#[test]
fn a_server_stop_holds_its_cut_through_the_wait_for_the_guest() {
    // Server mode has no Stop marker: a guard pass during the wait for the
    // guest's shutdown (up to 70 s) would find the tap down and the fence
    // matching, and raise it. The cut is made and its lock held before the
    // wait, so such a raise waits for the lock and fails.
    let body = r#"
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
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        ["guest_stop locked=1 tap=down", "after locked=0"]
    );
}

fn a_guest_the_user_stopped_is_not_started_by_the_guard(how: &str) {
    // `cashpilot-vm stop` and Desktop's Stop stop the unit through systemd,
    // which keeps it down; the guard's start (Unraid's only) asks systemd
    // for nothing.
    let body = r#"
HOW=$1; is_unraid() { return 1; }; log() { :; }; need_root() { :; }; load_conf() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; [ "$1" = show ] && echo inactive; return 0; }
guest_stop() { :; }; link_cut() { :; }; write_status() { :; }; nsx() { :; }
if [ "$HOW" = server-stop ]; then DESKTOP=0; main stop; else desktop_stop; fi
grep -E 'stop|disable' "$T/calls"
: >"$T/calls"; guest_restart_if_wanted; cat "$T/calls"; ls "$RUN_DIR" | { grep -vxe link.lock -e net.events || true; }
"#;
    let want = if how == "server-stop" {
        "systemctl stop cashpilot-vm.service"
    } else {
        "systemctl disable -q --now --no-block cashpilot-vm.service"
    };
    assert_eq!(desktop(body, &[how]).ok().split_lines(), [want]);
}

cases!(a_guest_the_user_stopped_is_not_started_by_the_guard {
    server_stop("server-stop");
    desktop_stop("desktop-stop");
});

fn a_stop_whose_marker_the_disk_refuses_is_held_under_run_until_start(disk: &str) {
    // Stop's marker cannot be written to the disk (full, read-only). The
    // guard must still keep the link down while the unit stops and after,
    // and must not start a guest it had halted; Start takes the hold back.
    let body = r#"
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
"#;
    assert_eq!(
        desktop(body, &[disk]).ok().split_lines(),
        ["stop rc=0", "HELD", "0", "NOT-HELD"]
    );
}

cases!(a_stop_whose_marker_the_disk_refuses_is_held_under_run_until_start {
    writable("writable");
    unwritable("unwritable");
});

fn stop_lowers_the_link_before_it_waits_for_the_guest(mode: &str) {
    // Stopping the guest waits for its shutdown, which can wait on guest ssh
    // for a minute and more. The link goes down before that wait. Desktop's
    // Stop asks systemd under the fence lock, and waits without it: its Stop
    // marker keeps the guard from raising the link. Server mode has no
    // marker, so it holds the cut's lock through the wait.
    let body = r#"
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
"#;
    let out = two_process(body, mode == "desktop", &[]).split_lines();
    if mode == "desktop" {
        assert_eq!(
            out,
            [
                "systemctl disable -q --now --no-block cashpilot-vm.service tap=down lock=held",
                "wait tap=down lock=free",
                "DOWN"
            ],
            "{out:?}"
        );
    } else {
        assert_eq!(out, ["guest_stop tap=down lock=held", "DOWN"], "{out:?}");
    }
}

cases!(stop_lowers_the_link_before_it_waits_for_the_guest {
    desktop("desktop");
    server("server");
});

fn a_server_stop_fails_when_its_cut_failed_and_the_guest_is_not_known_gone(
    platform: &str,
    cut: &str,
    qemu: &str,
    want: i64,
) {
    // The tap reads unreadable and the guest's processes cannot be listed:
    // the cut fails, and guest_stop finds nothing in a list it could not
    // read. Stop must not exit 0 then. A cut that failed for a guest found
    // gone afterwards is a stop. The failure comes after the lock is let go.
    let body = r#"
PLAT=$1; CUT=$2; Q=$3; DESKTOP=0; need_root() { :; }; load_conf() { :; }; log() { :; }; nsx() { :; }
is_unraid() { [ "$PLAT" = unraid ]; }; desired_set() { :; }
link_cut() { LINK_LOCKED=1; [ "$CUT" = ok ]; }
systemctl() { :; }; guest_stop() { :; }
guest_qemu_pids() { case "$Q" in running) echo 4242 ;; unreadable) return 1 ;; esac; }
die() { echo "die locked=$LINK_LOCKED: $*" >&2; exit 1; }
rc=0; (main stop) 2>"$T/err" || rc=$?
echo "rc=$rc"; cat "$T/err"
"#;
    let out = desktop(body, &[platform, cut, qemu]).ok().split_lines();
    assert_eq!(out[0], format!("rc={want}"), "{out:?}");
    if want != 0 {
        assert_eq!(
            out[1..],
            [
                "die locked=0: the guest could not be cut and is not known to be gone, so it may still run; run cashpilot-vm stop again"
            ],
            "{out:?}"
        );
    } else {
        assert!(out[1..].is_empty(), "{out:?}");
    }
}

cases!(a_server_stop_fails_when_its_cut_failed_and_the_guest_is_not_known_gone {
    unraid_ok_running_want_0("unraid", "ok", "running", 0);
    systemd_ok_running_want_0("systemd", "ok", "running", 0);
    unraid_fails_gone_want_0("unraid", "fails", "gone", 0);
    systemd_fails_gone_want_0("systemd", "fails", "gone", 0);
    unraid_fails_running_want_1("unraid", "fails", "running", 1);
    systemd_fails_running_want_1("systemd", "fails", "running", 1);
    unraid_fails_unreadable_want_1("unraid", "fails", "unreadable", 1);
    systemd_fails_unreadable_want_1("systemd", "fails", "unreadable", 1);
});

fn a_desktop_stop_rechecks_its_marker_before_it_fails(read: &str) {
    // A Start takes the marker back between Stop's last look at it and the
    // read that would fail the stop: the guest runs because someone asked.
    let body = r#"
READ=$1; log() { :; }; warn() { echo "WARN $*"; }; write_status() { :; }; link_cut() { :; }; nsx() { :; }; sleep() { :; }
start_takes_it() { rm -f "$STATE/stopped" "$RUN_DIR/stopped"; }
systemctl() {
  case "$*" in
    "show -p ActiveState "*) if [ "$READ" = no-state ]; then start_takes_it; echo unknown; else echo inactive; fi ;;
  esac
}
guest_qemu_pids() { start_takes_it; echo 4242; }
rc=0; desktop_stop || rc=$?; echo "rc=$rc"
"#;
    assert_eq!(desktop(body, &[read]).ok().split_lines(), ["rc=0"]);
}

cases!(a_desktop_stop_rechecks_its_marker_before_it_fails {
    stopped_with_qemu("stopped-with-qemu");
    no_state("no-state");
});

#[test]
fn a_desktop_stop_that_a_start_took_back_is_not_a_failed_stop() {
    // A Start took Stop's marker back while Stop waited: the guest runs again
    // because someone asked for it, so its QEMU is no failed stop.
    let body = r#"
log() { :; }; warn() { echo "WARN $*"; }; write_status() { :; }; link_cut() { :; }; nsx() { :; }; sleep() { :; }
systemctl() {
  case "$*" in
    "show -p ActiveState "*) rm -f "$STATE/stopped" "$RUN_DIR/stopped"; echo active ;;
    "show -p KillMode "*) echo control-group ;;
  esac
}
guest_qemu_pids() { echo 4242; }
rc=0; desktop_stop || rc=$?; echo "rc=$rc"
"#;
    assert_eq!(desktop(body, &[]).ok().split_lines(), ["rc=0"]);
}

fn desktop_stop_transition_failure_injection(fail: &str) {
    // Desktop stop transition: fail closed on lock lost, marker stage/rename
    // failure, live QEMU still running, unreadable PID file, pgrep error, or
    // missing pgrep with unreadable /proc; succeed when qemu.pid was reused by
    // a non-QEMU process and no guest QEMU remains.
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
"#, STAND_IN_QEMU, r#"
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
"#].concat();
    let out = desktop(&body, &[fail]).ok().split_lines();
    let want = if fail == "pid-reused-non-qemu" {
        "rc=0"
    } else {
        "rc=1"
    };
    assert_eq!(out, [want], "{out:?}");
}

cases!(desktop_stop_transition_failure_injection {
    lock_lost("lock-lost");
    marker_stage_fails("marker-stage-fails");
    marker_rename_fails("marker-rename-fails");
    live_qemu_remains("live-qemu-remains");
    pid_file_unreadable("pid-file-unreadable");
    pgrep_failed("pgrep-failed");
    pgrep_missing_proc_unreadable("pgrep-missing-proc-unreadable");
    pid_reused_non_qemu("pid-reused-non-qemu");
});

fn desktop_start_rollback_reporting(case: &str) {
    // desktop_start prints "restored" ONLY when _start_rollback_unit actually
    // ran and succeeded (including unlocked rollback under start.lock when
    // link_lock times out). If rollback fails, it must not claim the prior
    // state was restored, and must state the exact leftover state (stop
    // markers, unit enabled, leak hold) and the stop command.
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
"#, STAND_IN_QEMU, r#"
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
"#].concat();
    let out = desktop(&body, &[case]).ok().split_lines();
    let err = out[1..].join("\n");
    assert_eq!(out[0], "rc=1", "{out:?}");
    if [
        "phase2-rollback-ok",
        "phase2-lock-fails-with-leak",
        "phase2-lock-fails-no-leak",
    ]
    .contains(&case)
    {
        assert!(err.contains("the prior state was restored"), "{err:?}");
        if case == "phase2-lock-fails-no-leak" {
            assert!(!err.contains("leak"), "{err:?}");
        } else {
            assert!(err.contains("the leak's hold stays"), "{err:?}");
        }
    } else {
        assert!(!err.contains("restored"), "{err:?}");
        assert!(
            err.contains("cashpilot-vm.service remains enabled"),
            "{err:?}"
        );
        assert!(err.contains(r#"stop""#), "{err:?}");
        if case == "phase2-unlocked-rollback-fails-no-leak" {
            assert!(err.contains("the stop markers remain removed"), "{err:?}");
            assert!(err.contains("no leak hold is held"), "{err:?}");
        } else {
            assert!(err.contains("the stop marker is back"), "{err:?}");
            assert!(err.contains("the leak's hold is still held"), "{err:?}");
        }
    }
}

cases!(desktop_start_rollback_reporting {
    phase2_rollback_ok("phase2-rollback-ok");
    phase2_lock_fails_with_leak("phase2-lock-fails-with-leak");
    phase2_lock_fails_no_leak("phase2-lock-fails-no-leak");
    phase2_disable_fails("phase2-disable-fails");
    phase2_unlocked_rollback_fails_no("phase2-unlocked-rollback-fails-no-leak");
    phase3_not_running_rollback_fails("phase3-not-running-rollback-fails");
});

#[test]
fn older_start_does_not_roll_back_newer_start() {
    // Finding 4922452662 (Major): desktop_start serializes Starts with an
    // exclusive flock on $RUN_DIR/start.lock (fail-fast). While Start A is
    // running, Start B refuses immediately without enabling the unit, so A's
    // rollback can never undo a newer Start; an expired A still rolls back its
    // own state, after which B can run.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "a_rc=1",
            "b_rc=1",
            "B_REFUSED=yes",
            "STATE_STOP=present",
            "RUN_STOP=present",
            "ENABLE_COUNT=1",
            "DISABLE_COUNT=1"
        ],
        "{out:?}"
    );
}

fn astra2_start_rollback_runtime_vs_enable_and_indeterminate(case: &str) {
    // Astra 2 (P1): Start rollback must (a) not stop an active disabled VM, and
    // (b) not certify stopped on indeterminate PID/scan or empty ActiveState.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    if case == "active-disabled-preserved" {
        assert_eq!(
            out,
            ["rc=1", "STOPPED_ACTIVE=no", "DISABLED_BOOT=yes"],
            "{out:?}"
        );
    } else {
        assert_eq!(out, ["rc=1", "CLAIMED_RESTORED=no"], "{out:?}");
    }
}

cases!(astra2_start_rollback_runtime_vs_enable_and_indeterminate {
    active_disabled_preserved("active-disabled-preserved");
    indeterminate_not_absent("indeterminate-not-absent");
});

#[test]
fn r8_overlapping_start_refuses_while_first_holds_start_lock() {
    // Round 8: two Starts overlap in separate processes. Start B fails fast
    // with "a Start is already running" without touching markers or systemd,
    // and Start A finishes its own rollback without blaming Stop.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "in_phase2",
            "rc_b=1",
            "B_MSG=already-running",
            "rc_a=1",
            "A_BLAMED_STOP=no",
            "ENABLES=1",
            "DISABLES=1",
            "STATE_STOP=present"
        ],
        "{out:?}"
    );
}

#[test]
fn r8_stop_during_start_still_supersedes_without_blocking_on_start_lock() {
    // Round 8: desktop_stop does not take start.lock, so a Stop while Start A
    // is in Phase 2 runs immediately, writes Stop markers and disables the unit,
    // and Start A exits as superseded by Stop without touching Stop's state.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "in_phase2",
            "rc_stop=0",
            "rc_a=1",
            "A_SUPERSEDED=yes",
            "STATE_STOP=present"
        ],
        "{out:?}"
    );
}

fn r6_2_start_phase3_lock_timeout_rolls_back_in_place_and_respects_stop(case: &str) {
    // Finding 4923427048 (Major): when Phase 3 link_lock 120 times out, Start
    // still holds start.lock and rolls back in place before returning: restores
    // Stop markers, disables/stops the unit and verifies it stopped, keeps the
    // leak hold, creates no start.pending file, and skips late stop jobs if a
    // Stop superseded Start.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    if case == "rollback-ok" {
        assert_eq!(
            out,
            [
                "start_rc=1",
                "PENDING_FILE=no",
                "STOP_STATE=yes",
                "STOP_RUN=yes",
                "LEAK_HELD=yes",
                "STOP_JOB=yes",
                "MSG=restored"
            ],
            "{out:?}"
        );
    } else {
        if case == "rollback-failed" {
            assert_eq!(
                out,
                [
                    "start_rc=1",
                    "PENDING_FILE=no",
                    "STOP_STATE=yes",
                    "STOP_RUN=yes",
                    "LEAK_HELD=yes",
                    "STOP_JOB=yes",
                    "MSG=rollback-failed"
                ],
                "{out:?}"
            );
        } else {
            assert_eq!(
                out,
                [
                    "start_rc=1",
                    "PENDING_FILE=no",
                    "STOP_STATE=yes",
                    "STOP_RUN=no",
                    "LEAK_HELD=yes",
                    "STOP_JOB=no",
                    "MSG=superseded"
                ],
                "{out:?}"
            );
        }
    }
}

cases!(r6_2_start_phase3_lock_timeout_rolls_back_in_place_and_respects_stop {
    rollback_ok("rollback-ok");
    rollback_failed("rollback-failed");
    superseded_by_stop("superseded-by-stop");
});

fn r6_2_start_phase2_no_lock_rolls_back_in_place_and_respects_stop(case: &str) {
    // Phase 2 timeout whose rollback link_lock 120 also times out takes the
    // same in-place unlocked rollback path under start.lock, and submits no
    // late stop job if Stop superseded Start.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    if case == "rollback-ok" {
        assert_eq!(
            out,
            [
                "start_rc=1",
                "PENDING_FILE=no",
                "STOP_STATE=yes",
                "STOP_RUN=yes",
                "LEAK_HELD=yes",
                "STOP_JOB=yes",
                "MSG=restored"
            ],
            "{out:?}"
        );
    } else {
        assert_eq!(
            out,
            [
                "start_rc=1",
                "PENDING_FILE=no",
                "STOP_STATE=yes",
                "STOP_RUN=no",
                "LEAK_HELD=yes",
                "STOP_JOB=no",
                "MSG=superseded"
            ],
            "{out:?}"
        );
    }
}

cases!(r6_2_start_phase2_no_lock_rolls_back_in_place_and_respects_stop {
    rollback_ok("rollback-ok");
    superseded_by_stop("superseded-by-stop");
});

#[test]
fn a_pass_that_starts_after_a_cut_raises_the_link() {
    let body = [RAISE_AND_CUT, r#"CASE=none; guest_in_ns() { :; }; ( guest_cut_now "the cut" ); ( raiser ); cat "$T/tap" "$T/raise-rc" "#].concat();
    assert_eq!(desktop(&body, &[]).ok().words(), ["up", "0"]);
}

#[test]
fn a_cut_that_cannot_be_counted_stops_the_guest() {
    // Nothing would tell a pass that is under way of it.
    let body = [FAILING, r#"block "$RUN_DIR/cut.count"; block "$RUN_DIR/cut.marks"; guest_cut_now "the cut"; cat "$T/tap" "$T/calls" "#].concat();
    assert_eq!(desktop(&body, &[]).ok().words(), ["down", "killed"]);
}

fn a_desktop_stop_that_cannot_be_recorded_still_stops_the_guest(fails: &str) {
    let body = [FAILING, r#"
DESKTOP=1; write_status() { :; }; guest_qemu_pids() { :; }; systemctl() { case "$*" in *ActiveState*) echo inactive ;; *) echo "systemctl $*" >>"$T/calls" ;; esac; }
state_stage() { return 1; }; [ "$1" = both ] || state_stage() { case "$1" in "$STATE"/*) return 1 ;; esac; mktemp "$RUN_DIR/stage.XXXX"; }
rc=0; desktop_stop 2>/dev/null || rc=$?; echo "rc=$rc $(cat "$T/tap")"; cat "$T/calls"
"#].concat();
    let out = desktop(&body, &[fails]).ok().split_lines();
    assert_eq!(
        out,
        lines![
            format!("rc={} down", if fails == "both" { 1 } else { 0 }),
            "systemctl disable -q --now --no-block cashpilot-vm.service"
        ],
        "{out:?}"
    );
}

cases!(a_desktop_stop_that_cannot_be_recorded_still_stops_the_guest {
    disk("disk");
    both("both");
});

#[test]
fn a_cut_without_the_lock_that_cannot_be_counted_stops_the_guest() {
    // Nothing else holds the link down here: the pass would connect the guest.
    let body = [
        &untold(),
        r#"
cuts_note; link_lock; flock() { [ "$1 $2" != "-w 30" ] || set -- -w 1 "$3"; command flock "$@"; }
( LINK_LOCKED=0; exec 8>&-; CUTTING=1; link_cut ) || echo failed; cat "$T/tap" "$T/calls"
"#,
    ]
    .concat();
    assert_eq!(
        desktop(&body, &[]).ok().words(),
        ["failed", "down", "killed"]
    );
}
