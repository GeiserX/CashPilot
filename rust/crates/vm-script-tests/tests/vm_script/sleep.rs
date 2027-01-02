//! The guest is cut before the computer sleeps and checked again when it wakes.

use super::lab::*;
use super::stubs::*;

#[test]
fn r6_3_start_killed_during_external_sleep_frees_start_lock() {
    // Finding 4923427041 (Minor): an external child (such as /bin/sleep in
    // Phase 2) must not inherit start_fd, so SIGKILLing the Start shell frees
    // $RUN_DIR/start.lock immediately even while the external sleep still runs.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "in_phase2",
            "DIRECT_CHILD=yes",
            "LOCK_WHILE_ALIVE=held",
            "SLEEP_STILL_ALIVE=yes",
            "LOCK_AFTER_KILL=free"
        ],
        "{out:?}"
    );
}

#[test]
fn r10_3_start_killed_during_external_sleep_frees_install_lock() {
    // An external child (such as /bin/sleep in Phase 2) must not inherit
    // install_fd, so SIGKILLing the Start shell frees $RUN_DIR.install.lock
    // immediately even while the external sleep still runs.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "in_phase2",
            "DIRECT_CHILD=yes",
            "INSTALL_LOCK_WHILE_ALIVE=held",
            "START_LOCK_WHILE_ALIVE=held",
            "SLEEP_STILL_ALIVE=yes",
            "INSTALL_LOCK_AFTER_KILL=free",
            "START_LOCK_AFTER_KILL=free"
        ],
        "{out:?}"
    );
}

#[test]
fn the_guest_is_cut_before_sleep_and_checked_again_after_it() {
    let body = [&guard_run(), r#"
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
"#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(
        out[..2],
        [
            "asleep DOWN gen=3 egress=kept",
            "pass-in-sleep DOWN gen=3 egress=kept"
        ],
        "{out:?}"
    );
    // gen moved, so the proof made before the sleep does not count.
    assert!(
        full_match("awake UP gen=[45] egress=gone", &out[2]),
        "{out:?}"
    );
    assert_eq!(
        out[3..]
            .iter()
            .map(|ln| ln.parts(" gen").remove(0))
            .collect::<Vec<_>>(),
        ["early DOWN", "still-asleep DOWN", "no-wake UP"],
        "{out:?}"
    );
}

#[test]
fn systemd_runs_the_cut_before_sleep_and_the_check_after() {
    let body = r#"
mkdir -p "$UNIT_DIR"; units_write; sed "s|$BIN|BIN|" "$UNIT_DIR/cashpilot-vm-sleep.service"
systemctl() { echo "systemctl $*"; }; is_unraid() { return 1; }
"#;
    let unit = desktop(body, &[]).ok().split_lines();
    for line in [
        "Before=sleep.target",
        "StopWhenUnneeded=yes",
        "RemainAfterExit=yes",
        "ExecStart=-BIN sleep",
        "ExecStop=-BIN wake",
        "WantedBy=sleep.target",
    ] {
        assert!(unit.has(line), "{line:?}");
    }
}

fn every_pass_makes_sure_that_the_sleep_unit_is_on(timer: &str, unit: &str) {
    // A script copied over an older one finds the units of that one. A pass
    // whose reload failed, or that was killed, leaves the unit not enabled.
    let body = r#"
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
"#;
    let out = desktop(body, &[timer, unit]).ok().split_lines();
    let mut want = Vec::new();
    if timer == "enabled" && unit == "absent" {
        want.push("systemctl daemon-reload");
    }
    if timer == "enabled" && unit != "enabled" {
        want.push("systemctl enable -q cashpilot-vm-sleep.service");
    }
    if timer != "missing" {
        want.push("cashpilot-vm-guard.timer");
    }
    if timer == "enabled" || unit != "absent" {
        want.push("cashpilot-vm-sleep.service");
    }
    assert_eq!(out, want);
}

cases!(every_pass_makes_sure_that_the_sleep_unit_is_on {
    enabled_absent("enabled", "absent");
    disabled_absent("disabled", "absent");
    missing_absent("missing", "absent");
    enabled_not_enabled("enabled", "not-enabled");
    disabled_not_enabled("disabled", "not-enabled");
    missing_not_enabled("missing", "not-enabled");
    enabled_enabled("enabled", "enabled");
    disabled_enabled("disabled", "enabled");
    missing_enabled("missing", "enabled");
});

#[test]
fn an_old_word_of_a_wake_never_ends_the_hold_of_the_next_sleep() {
    // It could not be deleted. The guest stays cut off until the real wake.
    let body = [FAILING, r#"
echo old >"$RUN_DIR/woke"; rm() { local a k=(); for a; do case "$a" in */woke) ;; *) k+=("$a") ;; esac; done; command rm "${k[@]}"; [ "${#k[@]}" = $# ]; }
main sleep; sleep_held && echo held || echo "no hold"; pass; main wake; pass
"#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(out, ["held", "pass=0 tap=down", "pass=0 tap=up"], "{out:?}");
}

fn a_sleep_that_cannot_be_recorded_stops_the_guest(fails: &str) {
    // The unit ignores an exit code, and a cut alone ends with the next pass.
    // goes-away: a pass that ends the last sleep deletes the hold of this one.
    let body = [FAILING, r#"
case "$1" in
  write) uptime_now() { return 1; } ;;
  read-back) ln -s /dev/null "$RUN_DIR/asleep" ;;
  goes-away) eval "real_tell() $(declare -f cut_tell | tail -n +2)"; cut_tell() { rm -f "$RUN_DIR/asleep"; real_tell "$@"; } ;;
esac
main sleep; cat "$T/tap" "$T/calls"
"#].concat();
    let out = desktop(&body, &[fails]).ok().split_lines();
    assert_eq!(
        out,
        [
            "down",
            "systemctl stop --no-block cashpilot-vm.service",
            "killed"
        ],
        "{out:?}"
    );
}

cases!(a_sleep_that_cannot_be_recorded_stops_the_guest {
    write("write");
    read_back("read-back");
    goes_away("goes-away");
});

#[test]
fn a_sleep_without_a_readable_config_leaves_a_hold() {
    let body = [FAILING, r#"load_conf() { return 1; }; ns_exists() { :; }; main sleep; sleep_held && echo held; cat "$T/tap" "#].concat();
    assert_eq!(desktop(&body, &[]).ok().words(), ["held", "down"]);
}

#[test]
fn the_end_of_a_sleep_leaves_the_hold_of_a_new_one() {
    // The computer sleeps again while a pass ends the last sleep.
    let body = [
        FAILING,
        r#"
main sleep; main wake
gen_bump() { ( main sleep ); }; sleep_end; sleep_held && echo held || echo "no hold"
"#,
    ]
    .concat();
    assert_eq!(desktop(&body, &[]).ok().parts("\n")[0], "held");
}
