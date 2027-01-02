//! The life of the QEMU process under systemd and on Unraid.

use super::lab::*;
use super::stubs::*;

const UNRAID: &str = "echo \"is_unraid() { :; }\" >>\"$T/stubs.sh\"\n";

#[test]
fn a_guard_pass_in_a_process_that_holds_the_lock_does_not_lock_again() {
    let out = run(
        r#"
load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); flock() { echo flock; }
GUARD_LOCKED=1; touch "$RUN_DIR/hold"; hold_is_live() { :; }
guard_pass; echo done
"#,
        &[],
    );
    assert_eq!(out.words(), ["done"]);
}

fn an_unraid_boot_writes_bin_as_a_file_before_its_hooks_run_it(bin: &str) {
    // Each boot puts $BIN back from the flash copy, then the array hooks and
    // the cron line that run it. Direct writes to temporary destinations and
    // assert both hooks and the cron file exist with expected contents. A folder
    // at $BIN fails before writing any hook or cron file.
    let body = r#"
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
"#;
    let out = desktop(body, &[bin]).ok().split_lines();
    let bin_path = out
        .iter()
        .filter(|ln| ln.starts_with("BIN_PATH="))
        .map(|ln| ln.parts_n("=", 1).remove(1))
        .next()
        .unwrap();
    let out = out
        .iter()
        .filter(|ln| !ln.starts_with("BIN_PATH="))
        .cloned()
        .collect::<Vec<_>>();
    if bin == "absent" {
        assert_eq!(
            out,
            lines![
                "rc=0",
                "BIN-RUNS",
                format!("MOUNT_HOOK=#!/bin/bash|{bin_path} start >/dev/null 2>&1 &|"),
                format!("UNMOUNT_HOOK=#!/bin/bash|{bin_path} stop|"),
                format!(
                    "CRON_FILE=# cashpilot-vm: the Secure VM guard|* * * * * {bin_path} guard >/dev/null 2>&1|"
                ),
                "CRON-UPDATED"
            ],
            "{out:?}"
        );
    } else {
        assert_eq!(out, ["rc=1", "SAID-SO"], "{out:?}");
    }
}

cases!(an_unraid_boot_writes_bin_as_a_file_before_its_hooks_run_it {
    absent("absent");
    folder("folder");
});

fn the_guests_user_is_found_where_qemu_found_it(
    passwd: &str,
    getent: &str,
    launch_uid: &str,
    uid: &str,
    want: &str,
) {
    let out = run(
        r#"
PASSWD_FILE=$(mktemp); printf '%s\n' "root:x:0:0::/root:/bin/bash" "$1" >"$PASSWD_FILE"
RUN_DIR=$(mktemp -d)
GETENT=$2; LUID=$3; QUID=$4
[ -z "$LUID" ] || printf '%s\n' "$LUID" >"$RUN_DIR/qemu.uid"
getent() { set -- $GETENT; [ "$#" -lt 2 ] || echo "$2"; return "$1"; }
pgrep() { echo 4242; }
readlink() { if [ "$1" = /proc/4242/exe ]; then echo /usr/bin/qemu-system-x86_64; else return 1; fi; }
proc_real_uid() { echo "$QUID"; }
rc=0; pids=$(guest_qemu_pids) || rc=$?; echo "rc=$rc pids=$pids"
"#,
        &[passwd, getent, launch_uid, uid],
    );
    assert_eq!(out.trim(), want);
}

cases!(the_guests_user_is_found_where_qemu_found_it {
    // The account is in the name service only (LDAP, sssd, systemd's
    // DynamicUser): QEMU's getpwnam found it there, so its QEMU counts.
    passwd_empty_getent_0_cashpilot_vm_x_990_990_bin_false_launch_uid("", "0 cashpilot-vm:x:990:990::/:/bin/false", "", "990", "rc=0 pids=4242");
    // Another known user's QEMU never counts, from either source.
    other_x_991_991_bin_false_getent_0_cashpilot_vm_x_990_990_bin_false("other:x:991:991::/:/bin/false", "0 cashpilot-vm:x:990:990::/:/bin/false", "", "991", "rc=0 pids=");
    cashpilot_vm_x_990_990_bin_false_getent_2_launch_uid_empty_uid_990_rc("cashpilot-vm:x:990:990::/:/bin/false", "2", "", "990", "rc=0 pids=4242");
    cashpilot_vm_x_990_990_bin_false_getent_2_launch_uid_empty_uid_991_rc("cashpilot-vm:x:990:990::/:/bin/false\nother:x:991:991::/:/bin/false", "2", "", "991", "rc=0 pids=");
    // Recorded launch UID still matches even if cashpilot-vm's UID changed later.
    cashpilot_vm_x_995_995_bin_false_getent_2_launch_uid_990_uid_990_rc_0("cashpilot-vm:x:995:995::/:/bin/false", "2", "990", "990", "rc=0 pids=4242");
    // Recorded launch UID rejects an unrelated UID.
    cashpilot_vm_x_995_995_bin_false_getent_2_launch_uid_990_uid_991_rc_0("cashpilot-vm:x:995:995::/:/bin/false", "2", "990", "991", "rc=0 pids=");
    // Missing launch UID and unmapped differing UID -> unknown (fail closed), not absent!
    cashpilot_vm_x_995_995_bin_false_getent_2_launch_uid_empty_uid_990_rc("cashpilot-vm:x:995:995::/:/bin/false", "2", "", "990", "rc=1 pids=");
    // Account deleted and no launch UID -> orphaned UID is unknown, not absent.
    passwd_empty_getent_2_launch_uid_empty_uid_990_rc_1_pids("", "2", "", "990", "rc=1 pids=");
    // Corrupt launch UID record -> unknown (fail closed).
    cashpilot_vm_x_990_990_bin_false_getent_2_not_a_uid_uid_990_rc_1_pids("cashpilot-vm:x:990:990::/:/bin/false", "2", "not-a-uid", "990", "rc=1 pids=");
    // A name service that does not answer: the list is unknown, not empty.
    passwd_empty_getent_1_launch_uid_empty_uid_990_rc_1_pids("", "1", "", "990", "rc=1 pids=");
});

fn real_guest_stop_rechecks_pid_before_signalling(case: &str) {
    // Exercise the real guest_stop (not _REMOVE_STUBS). A PID that starts as
    // our QEMU and is replaced (answers 1) or becomes unreadable (answers 2)
    // during the wait or right before TERM / KILL must never be signalled.
    let launch;
    let trigger_action;
    let trigger_at;
    if ["replaced-during-wait", "replaced-at-term"].contains(&case) {
        launch = r#""$T/qemu-system-x86_64" -c 'while [ ! -e "$1" ]; do command sleep 0.02; done; exec bash -c "while :; do sleep 0.2; done"' qemu-system-x86_64 "$T/morph" -name cashpilot-vm,process=cashpilot-vm >/dev/null 2>&1 &
P=$!; echo "$P" >>"$T/stand-ins"; wait_stand_in "$P" 'qemu-*' 'process=cashpilot-vm'; echo "$P" >"$RUN_DIR/qemu.pid"
"#.to_string();
        trigger_at = if case == "replaced-during-wait" {
            1
        } else {
            60
        };
        trigger_action = r#"touch "$T/morph"
    for _ in $(seq 100); do
      e=$(command readlink "/proc/$P/exe" 2>/dev/null || true)
      case "${e##*/}" in qemu-* | .qemu-*) command sleep 0.02 ;; *) break ;; esac
    done
"#
        .to_string();
    } else {
        if case == "cant-tell-at-term" {
            launch = "P=$(stand_in); echo \"$P\" >\"$RUN_DIR/qemu.pid\"\n".to_string();
            trigger_at = 60;
            trigger_action = "touch \"$T/blind\"\n".to_string();
        } else {
            launch = r#""$T/qemu-system-x86_64" -c 'trap "" TERM; while :; do command sleep 0.2; done' qemu-system-x86_64 -name cashpilot-vm,process=cashpilot-vm >/dev/null 2>&1 &
P=$!; echo "$P" >>"$T/stand-ins"; wait_stand_in "$P" 'qemu-*' 'process=cashpilot-vm'; echo "$P" >"$RUN_DIR/qemu.pid"
"#.to_string();
            trigger_at = 70;
            trigger_action = "touch \"$T/blind\"\n".to_string();
        }
    }
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
call() { echo "$*" >>"$T/calls"; }
eval "guard_$(declare -f kill)"
kill() { call "kill $*"; guard_kill "$@"; }
guest_ssh() { call "guest_ssh $*"; return 1; }
readlink() { if [ -e "$T/blind" ] && [ "$1" = "/proc/$P/exe" ]; then return 1; else command readlink "$@"; fi; }
SLEEPS=0
sleep() {
  call "sleep $*"
  SLEEPS=$((SLEEPS + 1))
"#, &format!("  if [ \"$SLEEPS\" = {trigger_at} ]; then\n"), &format!("    {trigger_action}"), "  fi\n}\n", STAND_IN_QEMU, &launch, r#"echo "TARGET=$P"
rc=0; guest_stop || rc=$?; echo "STOP_RC=$rc"
if guard_kill -0 "$P" 2>/dev/null; then echo ALIVE=yes; else echo ALIVE=no; fi
[ ! -f "$T/calls" ] || sed "s/^/CALL /" "$T/calls"
"#].concat();
    let out = desktop(&body, &[]).ok();
    let lines = out.split_lines();
    let p = lines
        .iter()
        .find(|ln| ln.starts_with("TARGET="))
        .unwrap()
        .to_string()
        .parts("=")
        .remove(1);
    let calls = lines.tails("CALL ");
    let sleeps = calls
        .iter()
        .filter(|c| c.starts_with("sleep "))
        .cloned()
        .collect::<Vec<_>>();
    assert!(lines.has("ALIVE=yes"), "{lines:?}");
    if case == "replaced-during-wait" {
        assert!(lines.has("STOP_RC=0"), "{lines:?}");
        assert!(!calls.iter().any(|c| c.starts_with("kill ")), "{calls:?}");
        assert!(
            sleeps.len() < 60,
            "wait should stop once PID is no longer ours, got {} sleeps",
            sleeps.len()
        );
    } else {
        if case == "replaced-at-term" {
            assert!(lines.has("STOP_RC=0"), "{lines:?}");
            assert!(!calls.iter().any(|c| c.starts_with("kill ")), "{calls:?}");
        } else {
            if case == "cant-tell-at-term" {
                assert!(lines.has("STOP_RC=2"), "{lines:?}");
                assert!(!calls.iter().any(|c| c.starts_with("kill ")), "{calls:?}");
            } else {
                assert!(lines.has("STOP_RC=2"), "{lines:?}");
                assert!(calls.iter().any(|c| *c == format!("kill {p}")), "{calls:?}");
                assert!(!calls.iter().any(|c| c.starts_with("kill -9")), "{calls:?}");
            }
        }
    }
}

cases!(real_guest_stop_rechecks_pid_before_signalling {
    replaced_during_wait("replaced-during-wait");
    replaced_at_term("replaced-at-term");
    cant_tell_at_term("cant-tell-at-term");
    cant_tell_at_kill9("cant-tell-at-kill9");
});

fn the_guests_qemu_is_found_under_a_wrapped_program_name(exe: &str, counted: bool) {
    // NixOS runs QEMU as .qemu-system-x86_64-wrapped. A guest the list misses
    // reads as gone: remove would take the fence down around a running guest.
    let out = run(
        r#"
EXE=$1
pgrep() { echo 4242; }
proc_real_uid() { echo 0; } # the stand-in QEMU is root's
readlink() { if [ "$1" = /proc/4242/exe ]; then echo "$EXE"; else return 1; fi; }
echo "pids=$(guest_qemu_pids)"
"#,
        &[exe],
    );
    assert_eq!(out.trim(), if counted { "pids=4242" } else { "pids=" });
}

cases!(the_guests_qemu_is_found_under_a_wrapped_program_name {
    usr_bin_qemu_system_x86_64_counted("/usr/bin/qemu-system-x86_64", true);
    usr_libexec_qemu_kvm_counted("/usr/libexec/qemu-kvm", true);
    nix_store_0abc_qemu_9_2_0_bin_qemu_counted("/nix/store/0abc-qemu-9.2.0/bin/.qemu-system-x86_64-wrapped", true);
    usr_bin_qemu_system_x86_64_deleted_counted("/usr/bin/qemu-system-x86_64 (deleted)", true);
    usr_bin_watch_not_counted("/usr/bin/watch", false);
    usr_bin_ip_not_counted("/usr/bin/ip", false);
});

#[test]
fn a_guest_the_guard_halted_is_left_to_systemd_to_start_again() {
    // Server mode, systemd: a cut that could not be proven kills the guest.
    // It never stops the unit: a stop would cancel systemd's restart for
    // good. The guard never starts the guest itself, not even on a pass that
    // finds the fence matching: Restart=on-failure does, through the gate.
    let out = run(
        r#"
CALLS=$(mktemp); GUARD_LOCKED=1; load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }
is_unraid() { return 1; }; nsx() { return 1; }; pgrep() { return 1; }
systemctl() { echo "systemctl $*" >>"$CALLS"; case "$*" in *ActiveState*) echo active ;; show*) echo 0 ;; esac; return 0; }
link_cut >/dev/null
ns_ready() { :; }; guest_in_ns() { :; }; host_rules_ensure() { :; }; link_connect() { :; }; tap_up() { :; }
render_ns_rules() { echo rules; }; echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"; ns_fingerprint() { echo g; }
guard_pass; echo "pass 1" >>"$CALLS"; guard_pass; echo "pass 2" >>"$CALLS"; cat "$CALLS"
"#,
        &[],
    );
    assert_eq!(
        out.split_lines(),
        [
            "systemctl show -p ActiveState --value cashpilot-vm.service",
            "systemctl kill -s KILL cashpilot-vm.service",
            "systemctl show -p MainPID --value cashpilot-vm.service",
            "systemctl show -p MainPID --value cashpilot-vm.service",
            "pass 1",
            "pass 2"
        ]
    );
}

#[test]
fn a_process_that_only_names_the_guest_is_not_taken_for_its_qemu() {
    // 4242 is the guest's QEMU, in the fence's namespace. 5151 is an admin's
    // `watch pgrep -af process=cashpilot-vm` in the host's namespace: its
    // command line matches, its program is not QEMU. It must neither make the
    // guard stop the guest nor make a stopped guest look alive.
    let out = run(
        r#"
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
"#,
        &[],
    );
    assert_eq!(out.split_lines(), ["IN-NS", "RUNNING", "GONE"]);
}

#[test]
fn desktop_start_and_stop_never_leave_the_marker_of_one_beside_the_unit_of_the_other() {
    // Start is paused right where it asks systemd to start the unit, and
    // Stop runs meanwhile. The stub logs the calls and runs nothing: with
    // --no-block, systemd runs the unit's jobs in the order the calls came and
    // the last one wins, so the order of the log is the unit's end state. Each writes the marker and asks systemd under the
    // fence lock, so Stop waits for Start: the last word to systemd and the
    // marker agree (a stopped unit and the marker). Before, Start asked
    // systemd after it let go of the lock, after Stop: a started unit beside
    // Stop's marker.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "paused",
            "stop rc=0",
            "enable -q --now --no-block cashpilot-vm.service",
            "disable -q --now --no-block cashpilot-vm.service",
            "marker=yes"
        ],
        "{out:?}"
    );
}

#[test]
fn another_users_qemu_named_after_the_guest_is_not_the_guest() {
    // Any user can run a copy of QEMU with the guest's name in its command
    // line. Counted, it would keep the guest cut and Undo stuck. Only a QEMU
    // of root or of the guest's user is the guest's. A real process here, of
    // this test's user (nobody, when the suite runs as root).
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    if is_root() && out == ["STARTED yes", "EXE-UNREADABLE"] {
        // Root without CAP_SYS_PTRACE cannot read another user's /proc/<pid>/exe.
        return;
    }
    assert_eq!(
        out,
        [
            "STARTED yes",
            "UID-NOT-OURS yes",
            "SCAN rc=0 COUNTED 0",
            "AS-ROOT 1"
        ]
    );
}

fn the_guest_never_starts_over_a_tap_that_is_not_proven_down_or_matched(
    tap: &str,
    golden: &str,
    cut_lowers: bool,
    starts: bool,
) {
    let body = r#"
TAP_NOW=$1; echo "$2" >"$STATE/fence.golden"; LOWERS=$3; echo "$TAP_NOW" >"$T/tap"
mkdir -p "$T/bin"; printf '#!/bin/sh\necho QEMU-STARTED\n' >"$T/bin/ip"; chmod +x "$T/bin/ip"; PATH="$T/bin:$PATH"
load_conf() { :; }; qemu_bin() { echo qemu; }; ns_exists() { :; }; ns_ready() { :; }; chown() { :; }
qemu_args() { printf '%s\0' -name cashpilot-vm; }; ns_fingerprint() { echo g; }
tap_state() { cat "$T/tap"; }
link_cut() { echo link_cut; [ "$LOWERS" = no ] || echo down >"$T/tap"; }
rc=0; (guest_run) 2>/dev/null || rc=$?; echo "rc=$rc"
"#;
    let out = desktop(body, &[tap, golden, if cut_lowers { "yes" } else { "no" }])
        .ok()
        .words();
    assert_eq!(out.has("QEMU-STARTED"), starts, "{out:?}");
    // Whatever the link and the fence look like: every start cuts first.
    assert!(out.has("link_cut"));
    if !(starts) {
        assert_eq!(out[out.len() - 1], "rc=1");
    }
}

cases!(the_guest_never_starts_over_a_tap_that_is_not_proven_down_or_matched {
    // A tap that cannot be read may be up: no start over it.
    unreadable_g_not_cut_lowers_not_starts("unreadable", "g", false, false);
    up_g_not_cut_lowers_not_starts("up", "g", false, false);
    // link_cut's fallback counts a guest with no QEMU as gone whatever the
    // tap reads: the tap itself must read down after the cut.
    up_other_not_cut_lowers_not_starts("up", "other", false, false);
    up_other_cut_lowers_starts("up", "other", true, true);
    up_g_cut_lowers_starts("up", "g", true, true);
    down_other_cut_lowers_starts("down", "other", true, true);
});

fn unraid_starts_the_guest_one_way_that_survives_a_failed_first_try_and_a_stop(case: &str) {
    // Unraid's disks-mounted hook runs `start` once, and its cron line runs
    // only `guard` after it. The start must still happen when the first
    // net-up fails or QEMU fails once (the next guard pass starts it), and a
    // stop that lands between QEMU's start and its PID file must leave no
    // QEMU running, and none started after it.
    let body = [
        LIFE,
        r#"
case "$2" in
  first-net-up-fails) touch "$T/net-up-fails" ;;
  qemu-fails-once) touch "$T/qemu-fails" ;;
  stopped-meanwhile) touch "$T/stop-before-pid" "$T/stop-wait" ;;
esac
echo "is_unraid() { :; }" >>"$T/stubs.sh"
"$BIN" start >/dev/null 2>&1 || true
for _ in 1 2; do "$BIN" guard >/dev/null 2>&1 || true; done
end
"#,
    ]
    .concat();
    let out = desktop(&body, &[&script_path(), case])
        .ok()
        .trim()
        .to_string();
    if case == "stopped-meanwhile" {
        assert_eq!(out, "launches=1 qemu-running=0", "{out:?}");
    } else {
        assert_eq!(out.words()[1], "qemu-running=1", "{out:?}");
        // Once QEMU runs, no pass starts another; QEMU never holds the guard lock.
        assert_eq!(
            out.words()[0],
            if case == "qemu-fails-once" {
                "launches=2"
            } else {
                "launches=1"
            },
            "{out:?}"
        );
        assert!(
            !desktop(
                &[&body, "cat \"$T/calls\"\n"].concat(),
                &[&script_path(), case]
            )
            .ok()
            .contains("guard-lock-fd=open"),
            "{out:?}"
        );
    }
}

cases!(unraid_starts_the_guest_one_way_that_survives_a_failed_first_try_and_a_stop {
    clean("clean");
    first_net_up_fails("first-net-up-fails");
    qemu_fails_once("qemu-fails-once");
    stopped_meanwhile("stopped-meanwhile");
});

fn a_stop_between_a_queued_start_and_the_pid_file_leaves_no_guest(when: &str) {
    // systemd: a start of the unit is queued. A server-mode `stop` lands
    // before that start runs, or after its QEMU started but before QEMU wrote
    // the PID file that guest_stop goes by. Either way no QEMU may be running
    // at the end, and nothing starts one after it.
    let body = [
        LIFE,
        r#"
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
"#,
    ]
    .concat();
    let out = desktop(&body, &[&script_path(), when]).ok().split_lines();
    assert_eq!(out[out.len() - 1], "running=0 state=inactive", "{out:?}");
    if when == "after-qemu-started" {
        assert!(out.has("qemu-started"), "{out:?}");
    }
}

cases!(a_stop_between_a_queued_start_and_the_pid_file_leaves_no_guest {
    before_the_job_runs("before-the-job-runs");
    after_qemu_started("after-qemu-started");
});

#[test]
fn an_unraid_stop_while_a_start_reads_the_desired_state_holds_for_good() {
    // A `stop` starts right after guest_run read "up", and guest_run goes on
    // once that stop waits for the fence lock. guest_run must write nothing
    // after its read that could undo the stop's down: the guest ends
    // stopped, and three guard passes after it start nothing.
    let body = [
        LIFE,
        UNRAID,
        r#"
echo down >"$T/tap"; echo up >"$RUN_DIR/desired"; touch "$T/stop-after-read"
"$BIN" guard >/dev/null 2>&1 || true
for _ in $(seq 600); do [ -e "$T/stop-done" ] && break; sleep 0.05; done
echo "after-stop running=$(running) desired=$(cat "$RUN_DIR/desired")"
for _ in 1 2 3; do "$BIN" guard >/dev/null 2>&1 || true; done
echo "after-3-passes running=$(running) desired=$(cat "$RUN_DIR/desired") tap=$(cat "$T/tap")"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"#,
    ]
    .concat();
    let out = desktop(&body, &[&script_path()]).ok().split_lines();
    assert_eq!(
        out,
        [
            "after-stop running=0 desired=down",
            "after-3-passes running=0 desired=down tap=down"
        ],
        "{out:?}"
    );
}

fn a_qemu_without_its_pid_file_is_never_left_running(case: &str) {
    // pid-file-never-written: QEMU runs but writes no PID file within
    // guest_run's wait; guest_run gives up, and its QEMU must go with it,
    // or nothing would know it is the guest. stop-finds-qemu-without-pid-file:
    // a QEMU of the guest runs with no PID file; `stop` must find and end it.
    let body = [
        LIFE,
        UNRAID,
        r#"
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
"#,
    ]
    .concat();
    let out = desktop(&body, &[&script_path(), case]).ok().split_lines();
    if case == "pid-file-never-written" {
        assert_eq!(out, ["running=0"], "{out:?}");
    } else {
        assert_eq!(out, ["before running=1", "running=0"], "{out:?}");
    }
}

cases!(a_qemu_without_its_pid_file_is_never_left_running {
    pid_file_never_written("pid-file-never-written");
    stop_finds_qemu_without_pid_file("stop-finds-qemu-without-pid-file");
});

#[test]
fn the_guard_holds_a_stopped_unraid_guest_down() {
    // The record says down, yet a QEMU of the guest runs over an up tap and a
    // fence that matches: a start that raced a stop. The guard keeps the
    // tap down, stops that QEMU, and starts nothing.
    let body = [
        LIFE,
        UNRAID,
        r#"
echo up >"$T/tap"; echo down >"$RUN_DIR/desired"; stray_qemu
echo "before running=$(running)"
for _ in 1 2; do "$BIN" guard >/dev/null 2>&1 || true; done
echo "running=$(running) tap=$(cat "$T/tap") launches=$(grep -c launch "$T/calls" || true)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"#,
    ]
    .concat();
    let out = desktop(&body, &[&script_path()]).ok().split_lines();
    assert_eq!(
        out,
        ["before running=1", "running=0 tap=down launches=0"],
        "{out:?}"
    );
}

fn a_systemd_guest_comes_back_after_every_end_but_a_stop_someone_asked_for(how: &str, after: i64) {
    // systemd owns the guest's run or stop. A `systemctl stop` holds through
    // three guard passes, also when it lands while systemd waits out
    // RestartSec after a crash or the guard's halt (it cancels the restart,
    // and runs no ExecStop: nothing runs). A crash and the guard's halt are
    // no such stop: Restart= starts the guest again, through the gate, which
    // fails as long as the namespace cannot be set up and passes once it can.
    let body = [LIFE, SYSTEMD, r#"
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
"#].concat();
    let out = desktop(&body, &[&script_path(), how]).ok().split_lines();
    assert_eq!(out[0], "before running=1", "{out:?}");
    assert_eq!(
        out[out.len() - 2..],
        lines!["stopped running=0", format!("after running={after}")],
        "{out:?}"
    );
    if how == "guard-halt-then-the-gate-fails-7-times" {
        assert_eq!(out[1], "gate-failures=7 running=0", "{out:?}");
    }
}

cases!(a_systemd_guest_comes_back_after_every_end_but_a_stop_someone_asked_for {
    systemctl_stop_after_0("systemctl-stop", 0);
    stop_in_the_restart_backoff_after_0("stop-in-the-restart-backoff", 0);
    stop_after_a_guard_halt_after_0("stop-after-a-guard-halt", 0);
    crash_after_1("crash", 1);
    guard_halt_after_1("guard-halt", 1);
    guard_halt_then_the_gate_fails_7_after_1("guard-halt-then-the-gate-fails-7-times", 1);
});

#[test]
fn an_unraid_stop_holds_when_the_config_cannot_be_read() {
    // The config is missing when `stop` runs (Unraid's flash dropped out).
    // The stop is recorded before the config is read, so once the config is
    // back the guard stops the guest and starts nothing.
    let body = [
        LIFE,
        UNRAID,
        r#"
echo down >"$T/tap"
"$BIN" start >/dev/null 2>&1 || true
echo "before running=$(running)"
touch "$T/no-conf"; rc=0; "$BIN" stop >/dev/null 2>&1 || rc=$?
echo "stop rc=$rc desired=$(cat "$RUN_DIR/desired")"
rm -f "$T/no-conf"
for _ in 1 2; do "$BIN" guard >/dev/null 2>&1 || true; done
echo "after running=$(running) desired=$(cat "$RUN_DIR/desired")"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"#,
    ]
    .concat();
    let out = desktop(&body, &[&script_path()]).ok().split_lines();
    assert_eq!(
        out,
        [
            "before running=1",
            "stop rc=0 desired=down",
            "after running=0 desired=down"
        ],
        "{out:?}"
    );
}

#[test]
fn the_units_gate_kills_a_stray_qemu_and_never_its_own_unit() {
    // A QEMU of the guest runs outside the unit and outside the fence's
    // namespace, over an up tap whose fence does not match. The unit's gate
    // (`run --check`) cuts the link and halts the guest: the stray goes. A
    // kill of the unit from the gate would end the gate before that, and a
    // second QEMU would start beside the stray. The gate fails instead, and
    // systemd's next try starts the one guest.
    let body = [
        LIFE,
        SYSTEMD,
        r#"
echo up >"$T/tap"; echo other >"$STATE/fence.golden"; touch "$T/outside-ns"
stray_qemu; S=$(tail -1 "$T/qemus")
systemctl start cashpilot-vm.service; sd_tick
echo "first-try stray=$(is_qemu "$S" && echo 1 || echo 0) state=$(unit_state)"
rm -f "$T/outside-ns"; sd_tick
echo "next-try running=$(running) stray=$(is_qemu "$S" && echo 1 || echo 0) state=$(unit_state)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"#,
    ]
    .concat();
    let out = desktop(&body, &[&script_path()]).ok().split_lines();
    assert_eq!(
        out,
        [
            "first-try stray=0 state=auto-restart",
            "next-try running=1 stray=0 state=active"
        ],
        "{out:?}"
    );
}

fn a_systemd_guest_an_older_scripts_guard_halted_starts_again_once(marker: &str) {
    // The script was copied over an older one whose guard had halted the
    // guest: its marker, and an inactive unit. Only a halt wrote that marker,
    // so the guard starts the unit once and drops the marker. With no marker
    // the inactive unit is a stop, and nothing starts it.
    let body = [LIFE, SYSTEMD, r#"
echo down >"$T/tap"; [ "$2" = none ] || touch "$RUN_DIR/halted"
for _ in 1 2 3; do "$BIN" guard >/dev/null 2>&1 || true; sd_tick; done
echo "running=$(running) marker=$([ -e "$RUN_DIR/halted" ] && echo yes || echo no) starts=$(grep -cx start "$T/calls" || true)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"#].concat();
    let out = desktop(&body, &[&script_path(), marker]).ok().split_lines();
    let want = if marker == "halted" {
        "running=1 marker=no starts=1"
    } else {
        "running=0 marker=no starts=0"
    };
    assert_eq!(out, [want], "{out:?}");
}

cases!(a_systemd_guest_an_older_scripts_guard_halted_starts_again_once {
    halted("halted");
    none("none");
});

#[test]
fn an_unraid_start_refused_by_failed_tap_reads_comes_back_on_the_next_guard_pass() {
    // Unraid has no Restart=. At boot the start records up, then every read of
    // the tap fails and the start is refused before QEMU. The record still
    // says up, so the next guard pass (cron, every minute) starts the guest.
    let body = [LIFE, UNRAID, r#"
echo 'eval "life_nsx() $(declare -f nsx | tail -n +2)"; nsx() { if [ "$*" = "ip -o link show cpvm-tap" ] && [ -e "$T/tap-read-fails" ]; then return 1; fi; life_nsx "$@"; }' >>"$T/stubs.sh"
echo down >"$T/tap"; touch "$T/tap-read-fails"
"$BIN" start >/dev/null 2>&1 || true
echo "boot running=$(running) desired=$(cat "$RUN_DIR/desired" 2>/dev/null || echo none)"; rm "$T/tap-read-fails"
"$BIN" guard >/dev/null 2>&1 || true
echo "next-pass running=$(running) desired=$(cat "$RUN_DIR/desired")"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"#].concat();
    let out = desktop(&body, &[&script_path()]).ok().split_lines();
    assert_eq!(
        out,
        [
            "boot running=0 desired=up",
            "next-pass running=1 desired=up"
        ],
        "{out:?}"
    );
}

#[test]
fn an_older_scripts_halt_marker_starts_no_guest_that_desktops_stop_holds() {
    let body = r#"
DESKTOP=1; is_unraid() { return 1; }; log() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
touch "$RUN_DIR/halted" "$STATE/stopped"
guard_desired; echo "marker=$([ -e "$RUN_DIR/halted" ] && echo yes || echo no)"; cat "$T/calls" 2>/dev/null || true
"#;
    assert_eq!(desktop(body, &[]).ok().split_lines(), ["marker=no"]);
}

fn an_unraid_guest_an_older_script_left_counts_as_wanted_once(case: &str) {
    // The script was copied over an older one, which kept no record: its
    // guest runs (or its guard's halt marker is there), and the record reads
    // none. The guard takes that guest as wanted, once: after a halt it
    // comes back. A stop's down is never overwritten.
    let body = [LIFE, UNRAID, r#"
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
"#].concat();
    let out = desktop(&body, &[&script_path(), case]).ok().split_lines();
    let want = if case == "stopped" {
        "running=0 desired=down marker=no"
    } else {
        "running=1 desired=up marker=no"
    };
    assert_eq!(out, [want], "{out:?}");
}

cases!(an_unraid_guest_an_older_script_left_counts_as_wanted_once {
    running_no_record("running-no-record");
    halted_marker("halted-marker");
    stopped("stopped");
});

#[test]
fn the_guard_writes_an_older_scripts_units_as_this_one_writes_them() {
    // A script copied over an older one leaves the older one's units: here
    // its guest unit, with Requires= and no gate. The guard's pass writes it
    // as svc_install would, reloads systemd once, and adds no unit.
    let body = r#"
DESKTOP=0; is_unraid() { return 1; }; log() { :; }; load_conf() { :; }; guard_check() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
mkdir -p "$UNIT_DIR" "$(dirname "$CONF")"; : >"$CONF"
printf '[Unit]\nRequires=cashpilot-vm-net.service\n[Service]\nExecStart=%s run\nRestart=on-failure\nRestartSec=10\n' "$BIN" >"$UNIT_DIR/cashpilot-vm.service"
guard_pass; guard_pass
grep -c '^ExecStartPre=' "$UNIT_DIR/cashpilot-vm.service" || true
mkdir "$T/fresh"; UNIT_DIR=$T/fresh units_write; cmp -s "$T/fresh/cashpilot-vm.service" "$UNIT_DIR/cashpilot-vm.service" && echo same
ls "$UNIT_DIR"; grep -v '^systemctl show -p NeedDaemonReload' "$T/calls"
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        [
            "1",
            "same",
            "cashpilot-vm.service",
            "systemctl daemon-reload"
        ]
    );
}

#[test]
fn the_guard_checks_the_units_before_the_run_dir_exists() {
    // At boot the guard's first pass can come before anything made $RUN_DIR
    // (the net unit has not run, or failed first). The unit check must not
    // fail for that and wait a whole pass.
    let body = r#"
DESKTOP=0; is_unraid() { return 1; }; log() { :; }; systemctl() { :; }
mkdir -p "$UNIT_DIR"; rm -rf "$RUN_DIR"
if units_refresh; then echo ok; else echo failed; fi
"#;
    assert_eq!(desktop(body, &[]).ok().split_lines(), ["ok"]);
}

#[test]
fn a_stop_drops_an_older_scripts_halt_marker() {
    // The script was copied over an older one whose guard had halted the
    // guest, and the owner stops it before the next guard pass. The stop
    // holds: the marker goes, so no pass starts the guest again.
    let body = r#"
DESKTOP=0; is_unraid() { return 1; }; need_root() { :; }; load_conf() { :; }
nsx() { :; }; link_cut() { :; }; link_unlock() { :; }; guest_stop() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
touch "$RUN_DIR/halted"
main stop
echo "marker=$([ -e "$RUN_DIR/halted" ] && echo yes || echo no)"; cat "$T/calls"
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        ["marker=no", "systemctl stop cashpilot-vm.service"]
    );
}

#[test]
fn an_unraid_start_that_cannot_record_up_fails() {
    let body = r#"
is_unraid() { :; }; warn() { :; }; desired_set() { return 1; }; guard_pass() { echo guard_pass >>"$T/calls"; }
set +e; (set -e; svc_start) 2>/dev/null; echo "rc=$?"; set -e; cat "$T/calls" 2>/dev/null || true
"#;
    assert_eq!(desktop(body, &[]).ok().split_lines(), ["rc=1"]);
}

fn the_guards_halt_kills_the_guest_and_leaves_a_stopping_one_to_its_stop(state: &str) {
    // The halt is a kill, which systemd restarts after RestartSec: it never
    // stops the unit, which would cancel that restart for good. A unit that
    // is stopping is powering the guest off already: no SIGKILL on top.
    let out = run(
        r#"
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
"#,
        &[state],
    );
    if state == "active" {
        assert_eq!(
            out.split_lines(),
            [
                "systemctl show -p ActiveState --value cashpilot-vm.service",
                "systemctl kill -s KILL cashpilot-vm.service",
                "systemctl show -p MainPID --value cashpilot-vm.service"
            ]
        );
    } else {
        assert_eq!(
            out.split_lines(),
            ["systemctl show -p ActiveState --value cashpilot-vm.service"]
        );
    }
}

cases!(the_guards_halt_kills_the_guest_and_leaves_a_stopping_one_to_its_stop {
    active("active");
    deactivating("deactivating");
});

#[test]
fn a_pid_that_is_not_a_number_has_no_process_id() {
    let out = run(
        r#"
for p in "" self "1 2" "../1" 1x; do proc_id "$p" >/dev/null && echo "yes [$p]" || echo "no [$p]"; done
proc_id "$$" >/dev/null && echo "yes self" || echo "no self"
"#,
        &[],
    );
    assert_eq!(
        out.split_lines(),
        [
            "no []",
            "no [self]",
            "no [1 2]",
            "no [../1]",
            "no [1x]",
            "yes self"
        ]
    );
}

fn units_write_fails_when_any_unit_cannot_be_written(unit: &str) {
    // Only the named unit cannot be written: a folder stands in its place.
    // The refresh calls units_write under `if !`, where errexit is off, so a
    // later write that works must not hide the failed one.
    let body = r#"
U=$1; mkdir -p "$T/units/$U"
if UNIT_DIR=$T/units units_write 2>/dev/null; then echo ok; else echo failed; fi
"#;
    assert_eq!(desktop(body, &[unit]).ok().split_lines(), ["failed"]);
}

cases!(units_write_fails_when_any_unit_cannot_be_written {
    cashpilot_vm_net_service("cashpilot-vm-net.service");
    cashpilot_vm_service("cashpilot-vm.service");
    cashpilot_vm_guard_timer("cashpilot-vm-guard.timer");
});

fn the_guard_reloads_systemd_when_a_failed_reload_left_the_units_old(need: &str, reloads: &str) {
    // A pass wrote the units and its daemon-reload failed. The next pass finds
    // the files as this script writes them; systemd still runs the old ones
    // (NeedDaemonReload=yes), so the pass reloads.
    let body = r#"
NEED=$1; DESKTOP=0; is_unraid() { return 1; }; log() { :; }; : >"$T/calls"
mkdir -p "$UNIT_DIR"; units_write
systemctl() {
  echo "systemctl $*" >>"$T/calls"
  case "$*" in "show -p NeedDaemonReload --value "*) shift 4; for _ in "$@"; do echo "$NEED"; done ;; esac
  return 0
}
units_refresh; grep -c daemon-reload "$T/calls" || true
"#;
    assert_eq!(desktop(body, &[need]).ok().split_lines(), [reloads]);
}

cases!(the_guard_reloads_systemd_when_a_failed_reload_left_the_units_old {
    yes_reloads_1("yes", "1");
    no_reloads_0("no", "0");
});

fn a_unit_check_systemd_did_not_answer_is_no_clean_check(show: &str, want: &str) {
    // The files on disk are this script's. A daemon-reload failed earlier,
    // and now systemd does not answer the NeedDaemonReload query either. That
    // is no proof the units it runs are the ones on disk: the refresh fails,
    // so the guard logs it and the next pass asks again. A confirmed "no"
    // stays the quiet fast path.
    let body = r#"
SHOW=$1; DESKTOP=0; is_unraid() { return 1; }; log() { :; }; : >"$T/calls"
mkdir -p "$UNIT_DIR"; units_write
systemctl() {
  echo "systemctl $*" >>"$T/calls"
  case "$*" in "show -p NeedDaemonReload --value "*) [ "$SHOW" = no ] || return 1; shift 4; for _ in "$@"; do echo no; done ;; esac
  return 0
}
if units_refresh; then r=ok; else r=failed; fi
echo "$r reloads=$(grep -c daemon-reload "$T/calls" || true)"
"#;
    assert_eq!(desktop(body, &[show]).ok().split_lines(), [want]);
}

cases!(a_unit_check_systemd_did_not_answer_is_no_clean_check {
    no_ok_reloads_0("no", "ok reloads=0");
    fails_failed_reloads_0("fails", "failed reloads=0");
});

fn an_unraid_start_lets_go_of_the_guard_lock_it_took(caller: &str) {
    // The installer starts the guest, then waits for the first boot. The
    // guard lock that start's pass took must not stay with the installer, or
    // the cron line's passes cannot retry the start meanwhile. A lock the
    // caller holds (a red test) stays held.
    let body = r#"
is_unraid() { :; }; warn() { :; }; log() { :; }; load_conf() { :; }; ns_exists() { return 1; }
if [ "$1" = holds-lock ]; then exec 9>"$RUN_DIR.lock"; flock 9; GUARD_LOCKED=1; fi
svc_start
( exec 3>"$RUN_DIR.lock"; command flock -n 3 ) && echo free || echo held
cat "$RUN_DIR/desired"
"#;
    assert_eq!(
        desktop(body, &[caller]).ok().split_lines(),
        [
            if caller == "installer" {
                "free"
            } else {
                "held"
            },
            "up"
        ]
    );
}

cases!(an_unraid_start_lets_go_of_the_guard_lock_it_took {
    installer("installer");
    holds_lock("holds-lock");
});

fn the_guard_starts_no_second_qemu_beside_one_with_no_pid_file(qemu: &str) {
    // A QEMU an older script is starting has no PID file yet. The guard's
    // start must count it as running.
    let body = r#"
Q=$1; is_unraid() { :; }; log() { :; }; echo up >"$RUN_DIR/desired"; guest_pid() { return 1; }
guest_qemu_pids() { case "$Q" in starting) echo 4242 ;; unreadable) return 1 ;; esac; }
guest_run() { echo guest_run >>"$T/calls"; }
rc=0; guest_restart_if_wanted || rc=$?; cat "$T/calls" 2>/dev/null || true; echo "rc=$rc"
guest_restart_if_wanted; [ "$(grep -c . "$T/calls" 2>/dev/null || true)" != 2 ] || echo "a second start in one pass"
"#;
    // A start lowered the link, so the pass checks once more (2) to raise it.
    assert_eq!(
        desktop(body, &[qemu]).ok().split_lines(),
        if qemu == "none" {
            lines!["guest_run", "rc=2"]
        } else {
            lines!["rc=0"]
        }
    );
}

cases!(the_guard_starts_no_second_qemu_beside_one_with_no_pid_file {
    starting("starting");
    none("none");
    unreadable("unreadable");
});

#[test]
fn guest_run_keeps_the_pid_file_and_log_of_a_qemu_that_runs() {
    let body = [
        GUEST_RUN,
        r#"
ns_ready() { :; }; echo down >"$T/tap"; guest_pid() { return 1; }; guest_qemu_pids() { echo 4242; }
echo 4242 >"$RUN_DIR/qemu.pid"; echo booting >"$STATE/qemu.log"
rc=0; (guest_run --daemonize) 2>/dev/null || rc=$?; echo "rc=$rc"
cat "$CALLS" "$RUN_DIR/qemu.pid" "$STATE/qemu.log"
"#,
    ]
    .concat();
    assert_eq!(
        desktop(&body, &[]).ok().split_lines(),
        ["rc=0", "4242", "booting"]
    );
}

fn desktop_stop_succeeds_only_once_systemd_reads_the_unit_stopped(state: &str, want: i64) {
    // --no-block only queues the stop. A state that cannot be read, or a
    // unit still stopping at the deadline, is no stop.
    let body = r#"
STATE_=$1; log() { :; }; warn() { :; }; write_status() { :; }; link_cut() { :; }; nsx() { :; }; sleep() { :; }
systemctl() { [ "$1" != show ] || { [ -n "$STATE_" ] && echo "$STATE_"; } || return 1; }
rc=0; desktop_stop || rc=$?; echo "rc=$rc"
"#;
    assert_eq!(
        desktop(body, &[state]).ok().split_lines(),
        lines![format!("rc={want}")]
    );
}

cases!(desktop_stop_succeeds_only_once_systemd_reads_the_unit_stopped {
    inactive_want_0("inactive", 0);
    failed_want_0("failed", 0);
    state_empty_want_1("", 1);
    deactivating_want_1("deactivating", 1);
});

fn a_server_stop_fails_when_systemd_could_not_stop_a_unit_it_knows(
    stop: &str,
    load: &str,
    want: i64,
) {
    // A unit in restart backoff whose stop fails keeps its restart pending.
    let body = r#"
STOP=$1; LOAD=$2; DESKTOP=0; is_unraid() { return 1; }; need_root() { :; }; load_conf() { :; }; log() { :; }
nsx() { :; }; link_cut() { :; }; guest_stop() { echo guest_stop; }
systemctl() { case "$1" in stop) [ "$STOP" = ok ] ;; show) echo "$LOAD" ;; esac; }
rc=0; (main stop) 2>/dev/null || rc=$?; echo "rc=$((rc != 0))"
"#;
    assert_eq!(
        desktop(body, &[stop, load]).ok().split_lines(),
        lines!["guest_stop", format!("rc={want}")]
    );
}

cases!(a_server_stop_fails_when_systemd_could_not_stop_a_unit_it_knows {
    ok_loaded_want_0("ok", "loaded", 0);
    fails_loaded_want_1("fails", "loaded", 1);
    fails_not_found_want_0("fails", "not-found", 0);
});

#[test]
fn a_stop_without_a_config_also_stops_the_guests_unit() {
    let body = r#"
need_root() { :; }; load_conf() { return 1; }; is_unraid() { return 1; }; ns_exists() { return 1; }
systemctl() { echo "systemctl $*" >>"$T/calls"; }
main stop; cat "$T/calls"
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        ["systemctl stop cashpilot-vm.service"]
    );
}

fn desktop_stop_takes_a_stopped_unit_for_a_stopped_guest_only_when_none_of_it_can_be_left(
    state: &str,
    mode: &str,
    qemu: &str,
    want: i64,
) {
    // A drop-in can set KillMode=process or none, and a QEMU stuck in I/O can
    // outlive the SIGKILL of control-group: systemd then reads the unit
    // inactive or failed while the guest's QEMU still runs. Only a guest found
    // gone is a stop, whatever the KillMode.
    let body = r#"
STATE_=$1; MODE=$2; Q=$3; log() { :; }; warn() { :; }; write_status() { :; }; link_cut() { :; }; nsx() { :; }; sleep() { :; }
systemctl() {
  case "$*" in
    "show -p ActiveState "*) echo "$STATE_" ;;
    "show -p KillMode "*) [ -n "$MODE" ] || return 1; echo "$MODE" ;;
  esac
}
guest_qemu_pids() { case "$Q" in running) echo 4242 ;; unreadable) return 1 ;; esac; }
rc=0; desktop_stop || rc=$?; echo "rc=$rc"
"#;
    assert_eq!(
        desktop(body, &[state, mode, qemu]).ok().split_lines(),
        lines![format!("rc={want}")]
    );
}

cases!(desktop_stop_takes_a_stopped_unit_for_a_stopped_guest_only_when_none_of_it_can_be_left {
    inactive_control_group_gone_want_0("inactive", "control-group", "gone", 0);
    failed_control_group_gone_want_0("failed", "control-group", "gone", 0);
    // A QEMU stuck in I/O past the stop timeout outlives the unit's
    // SIGKILL: systemd reads it failed, even with control-group.
    inactive_control_group_running_want_1("inactive", "control-group", "running", 1);
    failed_control_group_running_want_1("failed", "control-group", "running", 1);
    failed_control_group_unreadable_want_1("failed", "control-group", "unreadable", 1);
    inactive_process_gone_want_0("inactive", "process", "gone", 0);
    failed_none_gone_want_0("failed", "none", "gone", 0);
    inactive_process_running_want_1("inactive", "process", "running", 1);
    failed_none_running_want_1("failed", "none", "running", 1);
    failed_mixed_unreadable_want_1("failed", "mixed", "unreadable", 1);
    inactive_mode_empty_running_want_1("inactive", "", "running", 1);
});

#[test]
fn the_guest_unit_stops_every_process_of_its_cgroup() {
    // Desktop's Stop counts a failed unit as stopped: with KillMode
    // control-group (systemd's default), a stop leaves no process of the
    // unit. Another KillMode breaks that, so desktop_stop must change with it.
    let body = r#"
mkdir -p "$UNIT_DIR"; units_write; cat "$UNIT_DIR/cashpilot-vm.service"
"#;
    let unit = desktop(body, &[]).ok().split_lines();
    let modes = unit
        .iter()
        .filter_map(|ln| ln.trim().strip_prefix("KillMode="));
    let modes: Vec<_> = modes.map(str::trim).collect();
    assert!(modes.is_empty() || modes == ["control-group"], "{modes:?}");
}

fn unraid_boot_transition_failure_leaves_no_partial_state(fail: &str) {
    // Finding 4915722706 + 4922452635 + 4922452683: a failure in staging, rename,
    // or release fails unraid_boot, leaves no uncommitted staging files, and on
    // any staging or rename failure leaves neither hook nor cron installed.
    let body = r#"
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
"#;
    let out = desktop(body, &[fail]).ok().split_lines();
    assert_eq!(out[0], "rc=1", "{out:?}");
    assert_eq!(out[1], "stage_left=0", "{out:?}");
    assert_eq!(out[2], "CRON-ABSENT", "{out:?}");
    assert_eq!(out[3], "MOUNT-ABSENT", "{out:?}");
    assert_eq!(out[4], "UNMOUNT-ABSENT", "{out:?}");
}

cases!(unraid_boot_transition_failure_leaves_no_partial_state {
    stage_hook("stage-hook");
    rename_unmount("rename-unmount");
    rename_cron("rename-cron");
    rename_hook("rename-hook");
    update_cron("update-cron");
});

fn direct_shutdown_and_guest_stop_prove_exit_by_proc_or_start_time(case: &str) {
    // Finding 4915722584 + Rules 2 & 3: direct `cashpilot-vm shutdown` returns
    // 0 ONLY when QEMU exit is proven (/proc/<pid> gone or field-22 start time
    // changed). Unreadable PID, unreadable start time, pgrep error, or missing
    // pgrep with unreadable /proc fail closed with exit 2 and never signal an
    // unconfirmed process.
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
need_root() { :; }; load_conf() { :; }; call() { echo "$*" >>"$T/calls"; }
eval "guard_$(declare -f kill)"
kill() { call "kill $*"; guard_kill "$@"; }
sleep() { call "sleep $*"; command sleep 0.01; }
"#, STAND_IN_QEMU, r#"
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
"#].concat();
    let out = desktop(&body, &[case]).ok().split_lines();
    let calls = out.tails("CALL ");
    if ["proc-gone", "start-time-changed"].contains(&case) {
        assert!(out.has("RC=0"), "{out:?}");
        assert!(!calls.iter().any(|c| c.starts_with("kill ")), "{calls:?}");
    } else {
        assert!(out.has("RC=2"), "{out:?}");
        assert!(!calls.iter().any(|c| c.starts_with("kill ")), "{calls:?}");
    }
}

cases!(direct_shutdown_and_guest_stop_prove_exit_by_proc_or_start_time {
    proc_gone("proc-gone");
    start_time_changed("start-time-changed");
    start_time_unreadable("start-time-unreadable");
    pid_unreadable_during_wait("pid-unreadable-during-wait");
    pid_file_unreadable("pid-file-unreadable");
    pgrep_failed("pgrep-failed");
    pgrep_missing_proc_unreadable("pgrep-missing-proc-unreadable");
});

fn server_stop_fails_when_guest_stop_returns_nonzero(stop_rc: i64) {
    // `cashpilot-vm stop` (server mode) must fail when guest_stop returns
    // non-zero (1 = still running, 2 = indeterminate) even if link_cut and
    // systemctl stop succeeded.
    let body = r#"
STOP_RC=$1
DESKTOP=0
is_unraid() { return 1; }
need_root() { :; }; load_conf() { :; }; nsx() { :; }; link_cut() { :; }; link_unlock() { :; }
systemctl() { return 0; }
guest_stop() { return "$STOP_RC"; }
rc=0; (main stop) >/dev/null 2>"$T/err" || rc=$?
echo "rc=$rc"
cat "$T/err"
"#;
    let out = desktop(body, &[&stop_rc.to_string()]).ok().split_lines();
    if stop_rc == 0 {
        assert_eq!(out, ["rc=0"], "{out:?}");
    } else {
        assert_eq!(out[0], "rc=1", "{out:?}");
        assert!(
            out[1..]
                .join("\n")
                .contains(&format!("could not be confirmed stopped (exit {stop_rc})")),
            "{out:?}"
        );
    }
}

cases!(server_stop_fails_when_guest_stop_returns_nonzero {
    stop_rc_0(0);
    stop_rc_1(1);
    stop_rc_2(2);
});

fn guest_gone_checks_qemu_pidfile(case: &str) {
    // guest_gone must require guest_pid == 1 (absent or confirmed non-QEMU),
    // failing closed when qemu.pid is unreadable (2) or names a live guest (0),
    // even if MainPID=0 and guest_qemu_pids reads empty.
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
"#, STAND_IN_QEMU, r#"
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
"#].concat();
    let out = desktop(&body, &[case]).ok().split_lines();
    let want = if case == "pidfile-absent" {
        "rc=0"
    } else {
        "rc=1"
    };
    assert_eq!(out, [want], "{out:?}");
}

cases!(guest_gone_checks_qemu_pidfile {
    pidfile_unreadable("pidfile-unreadable");
    pidfile_live("pidfile-live");
    pidfile_absent("pidfile-absent");
});

fn shutdown_exec_stop_exits_zero_after_logging_while_cli_keeps_nonzero(
    mode: &str,
    guest_stop_rc: i64,
) {
    // systemd.service(5) Restart= treats a non-zero ExecStop= exit as a service
    // failure, which makes Restart=on-failure restart a guest that powered
    // itself off cleanly. The unit uses `shutdown --exec-stop` so ExecStop logs
    // non-zero guest_stop results and exits 0, while direct `cashpilot-vm
    // shutdown` preserves guest_stop's exit code.
    let body = r#"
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
"#;
    let out = desktop(body, &[mode, &guest_stop_rc.to_string()])
        .ok()
        .split_lines();
    assert_eq!(out[0], "UNIT=ok", "{out:?}");
    if mode == "exec-stop" {
        assert_eq!(out[1], "rc=0", "{out:?}");
        if guest_stop_rc != 0 {
            assert!(
                out[2..].iter().any(|ln| ln
                    .contains(&format!("guest_stop exited {guest_stop_rc}"))
                    && ln.contains("Restart=on-failure")),
                "{out:?}"
            );
        } else {
            assert!(out[2..].is_empty(), "{out:?}");
        }
    } else {
        assert_eq!(out[1], format!("rc={guest_stop_rc}"), "{out:?}");
    }
}

cases!(shutdown_exec_stop_exits_zero_after_logging_while_cli_keeps_nonzero {
    exec_stop_guest_stop_rc_0("exec-stop", 0);
    cli_guest_stop_rc_0("cli", 0);
    exec_stop_guest_stop_rc_1("exec-stop", 1);
    cli_guest_stop_rc_1("cli", 1);
    exec_stop_guest_stop_rc_2("exec-stop", 2);
    cli_guest_stop_rc_2("cli", 2);
});

#[test]
fn start_guest_wait_derives_from_unit_restart_sec_and_covers_two_retries() {
    // start_guest_wait derives 2*RestartSec + margin from cashpilot-vm.service
    // (never a second hardcoded constant), so Start survives two RestartSec
    // gate retries before QEMU comes up. A net unit that is not up yet adds the
    // 80 s it may wait for the guard lock: the guest's unit starts after it.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(out[0], "DEFAULT rsec=20 wait=55", "{out:?}");
    assert_eq!(out[1], "CUSTOM wait=85", "{out:?}");
    assert_eq!(
        out[2..5],
        vec!["NET_DOWN wait=165".to_string(); 3],
        "{out:?}"
    );
    assert_eq!(out[5], "rc=0 ticks=42", "{out:?}");
    assert!(out.has("guard_pass"), "{out:?}");
}

#[test]
fn unraid_boot_restores_previous_hooks_and_publishes_start_hook_last() {
    // Finding 4922452635 (Major): start hook (disks_mounted) is published only
    // after stop hook (unmounting_disks) and cron are in place, and a commit
    // failure restores pre-existing hook/cron contents instead of leaving
    // partial state.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(
        out[..5],
        [
            "fail_rc=1",
            "mount=OLD_MOUNT",
            "unmount=OLD_UNMOUNT",
            "cron=OLD_CRON",
            "ok_rc=0"
        ],
        "{out:?}"
    );
    let commits = out[5..]
        .iter()
        .filter(|ln| ln.starts_with("COMMIT:"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        commits,
        [
            "COMMIT:emhttp/event/unmounting_disks/cashpilot-vm",
            "COMMIT:cron/cashpilot-vm.cron",
            "COMMIT:emhttp/event/disks_mounted/cashpilot-vm"
        ],
        "{commits:?}"
    );
}

fn start_guest_wait_uses_systemd_effective_restart_sec_including_dropins(source: &str) {
    // Finding 4922452646 (Major): start_guest_wait must use systemd's effective
    // RestartSec (including drop-ins), not only the generated unit file value.
    let body = r#"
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
"#;
    let out = desktop(body, &[source]).ok().split_lines();
    assert_eq!(out[0], "WAIT=135", "{out:?}");
    assert_eq!(out[1], "rc=0 ticks=62", "{out:?}");
    assert!(out.has("guard_pass"), "{out:?}");
}

cases!(start_guest_wait_uses_systemd_effective_restart_sec_including_dropins {
    systemctl_show("systemctl-show");
    dropin_file("dropin-file");
});

fn desktop_start_restores_and_verifies_prior_unit_state_without_stop_marker(case: &str) {
    // Finding 4922452671 (Major): when a leak-held VM was stopped via
    // `systemctl stop` (no Stop markers), Start rollback must stop and verify
    // the unit before claiming restoration, while preserving an already-running
    // guest.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    let err = out[4..].join("\n");
    assert_eq!(out[0], "rc=1", "{out:?}");
    if case == "stopped-restore-ok" {
        assert_eq!(out[1], "UNIT_ACTIVE=inactive", "{out:?}");
        assert_eq!(out[2], "GUEST_UP=0", "{out:?}");
        assert!(out[3].contains("systemctl stop"), "{out:?}");
        assert!(err.contains("the prior state was restored"), "{err:?}");
    } else {
        if case == "stopped-restore-fails" {
            assert_eq!(out[1], "UNIT_ACTIVE=active", "{out:?}");
            assert_eq!(out[2], "GUEST_UP=1", "{out:?}");
            assert!(out[3].contains("systemctl stop"), "{out:?}");
            assert!(!err.contains("restored"), "{err:?}");
        } else {
            assert_eq!(out[1], "UNIT_ACTIVE=active", "{out:?}");
            assert_eq!(out[2], "GUEST_UP=1", "{out:?}");
            assert!(!out[3].contains("systemctl stop"), "{out:?}");
            assert!(!out[3].contains("systemctl disable"), "{out:?}");
        }
    }
}

cases!(desktop_start_restores_and_verifies_prior_unit_state_without_stop_marker {
    stopped_restore_ok("stopped-restore-ok");
    stopped_restore_fails("stopped-restore-fails");
    already_running("already-running");
});

fn astra3_process_evidence_guest_stop_cmdline_io_and_unraid_restart(case: &str) {
    // Astra 3 (P1): (a) guest_stop must not drop PIDs if sort fails,
    // (b) _guest_proc_scan must treat read(2) errors on an opened cmdline
    // (e.g. directory) as status 2 rather than EOF, and
    // (c) guest_restart_if_wanted must not launch a replacement VM when
    // guest_pid returns 2 (indeterminate) and guest_qemu_pids is empty.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    if case == "sort-fails-live-pid" {
        assert_eq!(out, ["rc=1", "SIGNALLED=yes"], "{out:?}");
    } else {
        if case == "cmdline-dir-read-error" {
            assert_eq!(out, ["rc=2"], "{out:?}");
        } else {
            assert_eq!(out, ["LAUNCHED=no"], "{out:?}");
        }
    }
}

cases!(astra3_process_evidence_guest_stop_cmdline_io_and_unraid_restart {
    sort_fails_live_pid("sort-fails-live-pid");
    cmdline_dir_read_error("cmdline-dir-read-error");
    unraid_restart_indeterminate_pid("unraid-restart-indeterminate-pid");
});

#[test]
fn astra5_unraid_boot_update_cron_failure_restores_previous_hooks_and_hides_start_hook() {
    // Astra 5 (P1): if update_cron fails during unraid_boot, backups must still
    // exist so previous hooks/cron are restored and no newly published start
    // hook is left executable.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "rc=1",
            "mount=OLD_MOUNT",
            "unmount=OLD_UNMOUNT",
            "cron=OLD_CRON",
            "stage_left=0"
        ],
        "{out:?}"
    );
}

#[test]
fn r8_start_killed_with_sigkill_frees_start_lock_for_next_start() {
    // Round 8: a Start killed with SIGKILL partway through Phase 2 has its
    // kernel flock on $RUN_DIR/start.lock released immediately, so a second
    // Start acquires the lock, samples live state, and finishes cleanly.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "in_phase2",
            "LOCK_WHILE_ALIVE=held",
            "LOCK_AFTER_KILL=free",
            "rc_b=0",
            "1"
        ],
        "{out:?}"
    );
}

#[test]
fn r7_6_unraid_boot_keeps_new_file_when_restoring_previous_fails() {
    // Round 7 item 6 (Nit): if restoring a pre-existing stop hook or cron fails
    // during rollback, keep the newly published file instead of rm -f so we
    // never leave a start hook without its stop hook or guard schedule.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(out, ["rc=1", "UNMOUNT=present"], "{out:?}");
}

#[test]
fn r6_1_run_daemonize_preserves_existing_guest_uid_and_pidfile_on_svc_uid_change() {
    // Finding 4923427029 (Major): run --daemonize must check for an existing
    // guest under the fence lock BEFORE overwriting qemu.uid with the new
    // service UID, preserving the existing guest, its qemu.uid, and qemu.pid.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(
        out,
        ["rc=0", "uid=1001", "pid=9999", "LAUNCHED=no"],
        "{out:?}"
    );
}

#[test]
fn r6_4_unraid_boot_failed_restore_keeps_backup_and_reports_path() {
    // Finding 4923427036 (Minor): if restoring a previous Unraid hook/cron
    // fails during rollback, keep the backup file intact and report its path.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "rc=1",
            "BACKUP=kept",
            "BACKUP_BODY=OLD_UNMOUNT",
            "PATH_REPORTED=yes"
        ],
        "{out:?}"
    );
}

#[test]
fn r8_3_daemonize_launch_serialized_and_lock_not_inherited() {
    // Finding 4924344594 (Minor): serialize detached `run --daemonize` across
    // guest_qemu_pids -> qemu.pid publication using a dedicated flock that QEMU
    // does not inherit, so a concurrent launch cannot remove qemu.pid or start a
    // second QEMU during the first launch's `ip netns exec` window.
    let body = r#"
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
"#;
    let out = two_process(body, false, &[]).split_lines();
    assert_eq!(
        out,
        [
            "a_launching",
            "b_probe=b_contended",
            "a_rc=0",
            "b_rc=0",
            "LAUNCH_COUNT=1",
            "PIDFILE=present",
            "QEMU_ALIVE=yes",
            "LAUNCH_LOCK_AFTER=free"
        ],
        "{out:?}"
    );
}

fn r11_daemonize_waits_for_killed_qemu_and_second_launcher_starts_none_beside_it(case: &str) {
    // Finding 4925312170 (Minor): on both timeout and Stop paths, guest_run
    // --daemonize must wait (bounded) for the signalled QEMU to exit before
    // releasing launch.lock. If it still cannot be confirmed gone, a later
    // launcher starts no QEMU beside it: on the timeout path (no PID file) it
    // refuses non-zero; on the Stop path the kept PID file names the survivor,
    // so it reports the guest running.
    let body = r#"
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
"#;
    let out = two_process(body, false, &[case]).split_lines();
    if ["timeout-exits", "stop-exits"].contains(&case) {
        assert_eq!(
            out,
            lines![
                "a_rc=1",
                "LOCK_HELD_UNTIL_EXIT=yes",
                "QEMU_ALIVE_AFTER=no",
                "PIDFILE_AFTER=absent",
                "LAUNCH_LOCK_AFTER=free",
                format!(
                    "STOP_PATH={}",
                    if case == "stop-exits" { "yes" } else { "no" }
                )
            ],
            "{out:?}"
        );
    } else {
        if case == "stop-stuck" {
            // The surviving QEMU keeps the PID file that names it, so a second
            // launcher sees the guest running and starts nothing beside it.
            assert_eq!(
                out,
                [
                    "a_rc=1",
                    "b_rc=0",
                    "SECOND_LAUNCH=no",
                    "PIDFILE_AFTER=present",
                    "STOP_PATH=yes"
                ],
                "{out:?}"
            );
        } else {
            assert_eq!(
                out,
                [
                    "a_rc=1",
                    "b_rc=1",
                    "SECOND_LAUNCH=no",
                    "PIDFILE_AFTER=absent",
                    "STOP_PATH=no"
                ],
                "{out:?}"
            );
        }
    }
}

cases!(r11_daemonize_waits_for_killed_qemu_and_second_launcher_starts_none_beside_it {
    timeout_exits("timeout-exits");
    stop_exits("stop-exits");
    timeout_stuck("timeout-stuck");
    stop_stuck("stop-stuck");
});

fn a_start_whose_enable_fails_leaves_the_unit_as_it_was(case: &str) {
    // `systemctl enable --now` writes the boot links first, so one that fails
    // can leave them. A guest that did not start at boot must not start to.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    assert_eq!(out[0], "rc=1", "{out:?}");
    assert_eq!(
        out[1],
        if case.starts_with("disabled") {
            "unit=disabled"
        } else {
            "unit=enabled"
        },
        "{out:?}"
    );
    assert_eq!(
        out[2],
        if ["disabled-with-stop", "undo-fails"].contains(&case) {
            "stop=kept"
        } else {
            "stop=none"
        },
        "{out:?}"
    );
    let err = out[3..].join("\n");
    assert!(
        (err.contains("cashpilot-vm.service remains enabled")) == (case == "undo-fails"),
        "{out:?}"
    );
}

cases!(a_start_whose_enable_fails_leaves_the_unit_as_it_was {
    disabled("disabled");
    disabled_with_stop("disabled-with-stop");
    enabled("enabled");
    undo_fails("undo-fails");
});

fn a_guard_that_systemd_ended_cuts_the_guest(result: &str, link: &str) {
    let body = [
        &guard_run(),
        r#"
SERVICE_RESULT=$1; need_root() { :; }; main guard-stopped; [ -e "$T/up" ] && echo UP || echo DOWN
"#,
    ]
    .concat();
    assert_eq!(desktop(&body, &[result]).ok().split_lines(), [link]);
}

cases!(a_guard_that_systemd_ended_cuts_the_guest {
    success_up("success", "UP");
    exit_code_up("exit-code", "UP");
    timeout_down("timeout", "DOWN");
    signal_down("signal", "DOWN");
    oom_kill_down("oom-kill", "DOWN");
});

#[test]
fn every_systemd_limit_leaves_time_for_the_cut() {
    let body = r#"
mkdir -p "$UNIT_DIR"; units_write
for u in guard sleep; do for k in TimeoutStartSec TimeoutStopSec; do echo "$u $(grep "^$k=" "$UNIT_DIR/cashpilot-vm-$u.service")"; done; done
grep '^TimeoutStartSec=' "$UNIT_DIR/cashpilot-vm-net.service"
grep '^ExecStopPost=' "$UNIT_DIR/cashpilot-vm-guard.service" | sed "s|$BIN|BIN|"; echo "$GUARD_LIMIT $AFTER_LIMIT $CUT_LIMIT"
"#;
    let mut out = desktop(body, &[]).ok().split_lines();
    let limits = out.pop().unwrap().words();
    let [guard, after, cut] = take(limits.iter().map(|n| int(n)).collect());
    let limit = |name: &str| int(&out.tail(&format!("{name}=")));
    // Two passes, what follows each of them, and the cut.
    assert!(limit("guard TimeoutStartSec") >= 2 * (guard + 5 + after + 5) + cut + 20);
    assert!(
        limit("guard TimeoutStopSec") >= cut + 20,
        "guard-stopped runs in it"
    );
    let sleep = limit("sleep TimeoutStartSec");
    assert!(
        sleep >= 2 * cut + 20,
        "the cut comes twice when its hold goes away"
    );
    assert!(limit("sleep TimeoutStopSec") >= guard + 20);
    assert_eq!(limit("TimeoutStartSec"), 215);
    assert!(out.has("ExecStopPost=-BIN guard-stopped"));
}

#[test]
fn a_mark_of_a_run_counts_only_for_that_process() {
    let body = r#"
run_mark "$RUN_DIR/verify.run"; run_is_live "$RUN_DIR/verify.run" && echo live || echo gone
read -r pid time start <"$RUN_DIR/verify.run"; echo "$pid $time $((start + 1))" >"$RUN_DIR/verify.run"
run_is_live "$RUN_DIR/verify.run" && echo live || echo gone
"#;
    assert_eq!(desktop(body, &[]).ok().words(), ["live", "gone"]);
}

fn a_killed_guest_never_starts_again_on_a_link_that_is_up(hold: &str) {
    // The cut could not lower the link, so it killed the guest. Then the
    // namespace answers again, and systemd starts the guest over a fence that
    // reads as it should: on a network that no pass has checked.
    let body = [&stuck(), r#"
case "$2" in sleep) echo 1 >"$RUN_DIR/asleep" ;; leak) : >"$STATE/leak" ;; esac
unit_start; : >"$T/starts"; : >"$T/kicks"; echo up >"$T/tap"; echo ok >"$RUN_DIR/guard.state"; touch "$T/stuck"
guest_cut_now "the cut"; echo "after the cut: running=$(running) tap=$(cat "$T/tap")"
# A pass before systemd's next try says no ok over a link that stays up.
"$BIN" guard >/dev/null 2>&1 || true; says | cut -d" " -f1
rm "$T/stuck"; sd_tick; echo "running=$(running) state=$(unit_state)"; cat "$T/starts" "$T/kicks"; says
"$BIN" guard >/dev/null 2>&1 || true; says; cleanup
"#].concat();
    let mut out = desktop(&body, &[&script_path(), hold]).ok().split_lines();
    assert_eq!(out.remove(1), "failed", "{out:?}");
    assert_eq!(
        out[..4],
        [
            "after the cut: running=0 tap=up",
            "running=1 state=active",
            "qemu tap=down",
            // Asked for at once: the guest does not wait for the timer.
            "kick tap=down",
        ]
    );
    assert_eq!(
        out[4], "failed | the guest starts; the guard checks the fence and connects it | down",
        "{out:?}"
    );
    // Only the pass that checks everything raises the link, and no hold is lost.
    let (word, tap) = if hold == "none" {
        ("ok | ", "| up")
    } else {
        ("failed | ", "| down")
    };
    assert!(out[5].starts_with(word) && out[5].ends_with(tap), "{out:?}");
}

cases!(a_killed_guest_never_starts_again_on_a_link_that_is_up {
    none("none");
    sleep("sleep");
    leak("leak");
});

#[test]
fn a_link_that_never_goes_down_keeps_the_guest_off_and_says_so() {
    // Not a guest that starts and is killed again every minute.
    let body = [&stuck(), r#"
touch "$T/stuck"; echo auto-restart >"$T/unit-state"; sd_tick
for _ in 1 2 3; do
  "$BIN" guard >/dev/null 2>&1 || true; says; sd_tick; says
done
echo "starts=$(grep -c . "$T/starts" || true) running=$(running) state=$(unit_state)"
# The link works again: nothing by hand is needed.
rm "$T/stuck"; "$BIN" guard >/dev/null 2>&1; sd_tick; "$BIN" guard >/dev/null 2>&1; cat "$T/starts"; says; echo "running=$(running)"; cleanup
"#].concat();
    let out = desktop(&body, &[&script_path()]).ok().split_lines();
    assert_eq!(
        out[..6],
        vec![
            "failed | the guest's link does not go down, so the guest stays off | up".to_string();
            6
        ],
        "{out:?}"
    );
    assert_eq!(out[6], "starts=0 running=0 state=auto-restart", "{out:?}");
    assert_eq!(out[7], "qemu tap=down", "{out:?}");
    assert!(out[8].starts_with("ok | "), "{out:?}");
    assert_eq!(out[9], "running=1", "{out:?}");
}

#[test]
fn on_unraid_the_pass_that_starts_the_guest_also_connects_it() {
    // The start lowers the link. Left at that, the guest waits a minute.
    let body = [
        LIFE,
        UNRAID,
        r#"
echo up >"$T/tap"; "$BIN" start >/dev/null 2>&1; echo "running=$(running) tap=$(cat "$T/tap")"; end
"#,
    ]
    .concat();
    assert_eq!(
        desktop(&body, &[&script_path()]).ok().split_lines(),
        ["running=1 tap=up", "launches=1 qemu-running=1"]
    );
}

fn the_kill_always_takes_the_whole_unit(found: &str, systemd: &str) {
    // A process list that reads empty is no proof on its own: the unit goes too,
    // and a systemd that does not answer leaves it unknown.
    let body = r#"
FOUND=$1; SD=$2; is_unraid() { return 1; }; log() { echo "log $*"; }; sleep() { :; }
up=0; uptime_now() { read -r up 2>/dev/null <"$T/up" || up=0; echo "$((up + 1)).0" | tee "$T/up" | cat; echo "$((up + 1))" >"$T/up"; }
guest_qemu_pids() { [ "$FOUND" = none ] || [ -e "$T/killed" ] || echo 4242; }; guest_pidfile_proc() { [ "$1" = 4242 ]; }
kill() { echo "kill $*" >>"$T/calls"; touch "$T/killed"; }
systemctl() { echo "systemctl $*" >>"$T/calls"; [ "$SD" = answers ] || return 124; }
: >"$T/calls"; rc=0; guest_kill || rc=$?; echo "rc=$rc"; sort -u "$T/calls"
"#;
    let out = desktop(body, &[found, systemd]).ok().split_lines();
    assert_eq!(
        out[0],
        if systemd == "answers" { "rc=0" } else { "rc=1" },
        "{out:?}"
    );
    assert!(
        out.has("systemctl kill -s KILL cashpilot-vm.service"),
        "{out:?}"
    );
    assert_eq!(out.has("kill -9 4242"), found == "one", "{out:?}");
}

cases!(the_kill_always_takes_the_whole_unit {
    none_answers("none", "answers");
    one_answers("one", "answers");
    none_hangs("none", "hangs");
    one_hangs("one", "hangs");
});

#[test]
fn a_cut_by_another_process_makes_the_pass_check_again() {
    // It comes after the pass read the fence. The pass may not raise the link or
    // say ok on what it read before, in server mode too.
    let body = [&guard_run(), r#"
DESKTOP=$1; path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { [ "${1:0:1}" = "{" ]; }; units_refresh() { :; }; rm "$T/up"
link_cut() { rm -f "$T/up"; cuts_move; }; link_connect() { touch "$T/up"; cuts_move; echo connect >>"$CALLS"; }
ns_fingerprint() {
  echo check >>"$CALLS"
  if [ ! -e "$T/once" ]; then touch "$T/once"; ( VERDICT_DEPTH=0; guest_cut_now "another cut" ) >/dev/null; fi
  echo g
}
: >"$CALLS"; rc=0; guard_pass || rc=$?; echo "rc=$rc $(grep -c check "$CALLS") checks, $(grep -c connect "$CALLS") raise"; grep -o '"state": "[a-z]*"' "$RUN_DIR/fence.json"
"#].concat();
    for desktop in ["1", "0"] {
        let out = super::lab::desktop(&body, &[desktop]).ok().split_lines();
        assert_eq!(
            out,
            ["rc=0 2 checks, 1 raise", r#""state": "ok""#],
            "{out:?}"
        );
    }
}

#[test]
fn an_unraid_stop_that_cannot_be_recorded_takes_the_start_back() {
    // Else the guard starts the guest again within a minute.
    let body = [FAILING, r#"
is_unraid() { return 0; }; echo up >"$RUN_DIR/desired"; guest_stop() { :; }; link_cut() { :; }; state_stage() { return 1; }
( main stop ) 2>/dev/null || echo failed; desired_read
"#].concat();
    assert_eq!(desktop(&body, &[]).ok().words(), ["failed", "none"]);
}

fn what_systemd_ends_by_a_limit_is_over_before_it(caller: &str, locks: &str, disk: &str) {
    let body = [&clock(), r#"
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
"#].concat();
    let [spent, limit] = take(
        desktop(&body, &[caller, locks, disk])
            .env("SCRIPT_FILE", &script_path())
            .ok()
            .words(),
    );
    assert!(
        20.0 < float(&spent)
            && float(&spent) <= float(&limit) - if caller == "cut-off" { 0.0 } else { 5.0 },
        "{:?} {:?}",
        spent,
        limit
    );
}

cases!(what_systemd_ends_by_a_limit_is_over_before_it {
    proof_come_writes("proof", "come", "writes");
    proof_come_full("proof", "come", "full");
    proof_never_writes("proof", "never", "writes");
    proof_never_full("proof", "never", "full");
    net_down_come_writes("net-down", "come", "writes");
    net_down_come_full("net-down", "come", "full");
    net_down_never_writes("net-down", "never", "writes");
    net_down_never_full("net-down", "never", "full");
    netwatch_stop_come_writes("netwatch-stop", "come", "writes");
    netwatch_stop_come_full("netwatch-stop", "come", "full");
    netwatch_stop_never_writes("netwatch-stop", "never", "writes");
    netwatch_stop_never_full("netwatch-stop", "never", "full");
    sleep_come_writes("sleep", "come", "writes");
    sleep_come_full("sleep", "come", "full");
    sleep_never_writes("sleep", "never", "writes");
    sleep_never_full("sleep", "never", "full");
    cut_off_come_writes("cut-off", "come", "writes");
    cut_off_come_full("cut-off", "come", "full");
    cut_off_never_writes("cut-off", "never", "writes");
    cut_off_never_full("cut-off", "never", "full");
});

#[test]
fn the_kill_has_its_own_limits_whoever_calls_it() {
    let body = [&clock(), r#"
LOG=$T/asked; : >"$LOG"; lim() { echo "$1 $2" >>"$LOG"; adv $(($1 + 2)); return 124; }
guest_kill || echo failed; grep pgrep "$LOG" | sort -u; spent; name_service() { echo "asked ${CUT_NOW:-0}"; }
guest_qemu_pids() { name_service x >&2; }; { guest_kill || true; } 2>&1 | sort -u
"#].concat();
    let out = desktop(&body, &[])
        .env("SCRIPT_FILE", &script_path())
        .ok()
        .split_lines();
    assert_eq!(out[..2], ["failed", "2 pgrep"], "{out:?}");
    assert!(float(&out[2]) <= 13.5, "{out:?}");
    assert_eq!(out[3], "asked 1", "{out:?}");
}

#[test]
fn the_kill_leaves_a_process_that_took_the_guests_number() {
    // The guest ended after the list was read, and its number is another's now.
    let body = [STAND_IN_QEMU, r#"
is_unraid() { return 1; }; systemctl() { :; }; log() { :; }; guest_launch_uid() { return 1; }
Q=$(stand_in); command sleep 30 & O=$!; kill() { echo "kill $*" | sed -e "s/$Q/guest/" -e "s/$O/other/"; builtin kill "$@"; }
guest_qemu_pids() { [ -e "$T/listed" ] || { touch "$T/listed"; echo "$Q"; echo "$O"; }; }
guest_kill; builtin kill "$O"
"#].concat();
    assert_eq!(desktop(&body, &[]).ok().split_lines(), ["kill -9 guest"]);
}

fn a_stop_that_systemd_does_not_take_is_asked_again_and_said(fails: i64, log: bool) {
    let body = r#"
is_unraid() { return 1; }; sleep() { :; }; log() { echo "log $*"; }; echo 0 >"$T/n"
systemctl() { local n; n=$(($(cat "$T/n") + 1)); echo "$n" >"$T/n"; [ "$n" -gt "$FAILS" ]; }
FAILS=$1; guest_unit_stop; cat "$T/n"
"#;
    let out = desktop(body, &[&fails.to_string()]).ok().split_lines();
    assert_eq!(
        out[out.len() - 1],
        (fails + 1).min(2).to_string(),
        "{out:?}"
    );
    assert_eq!(
        out.iter().any(|ln| ln.starts_with("log FAILED")),
        log,
        "{out:?}"
    );
}

cases!(a_stop_that_systemd_does_not_take_is_asked_again_and_said {
    fails_0_not_log(0, false);
    fails_1_not_log(1, false);
    fails_9_log(9, true);
});
