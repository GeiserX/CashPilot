//! Remove: what goes, what stays, and the way back when something is left.

use super::lab::*;
use super::stubs::*;
use serde_json::json;
use std::collections::HashMap;

/// A finished Desktop install: config, install.json with its ledger, the
/// disk, the key, a unit, the netns folder, the wrapper and $BIN.
const DESKTOP_INSTALLED: &str = r#"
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
"#;

/// 4242 runs QEMU: the guest's own process, not just its name.
const GUEST_QEMU_4242: &str = r#"readlink() { if [ "$1" = /proc/4242/exe ]; then echo /usr/bin/qemu-system-x86_64; else command readlink "$@"; fi; }
proc_real_uid() { echo 0; }
"#;

const STAND_IN_GONE: &str = r#"
echo "STAND-INS $(tr '\n' ' ' <"$T/stand-ins" 2>/dev/null)"
for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill "$q" 2>/dev/null || true; done
"#;

const ENTRY_POINTS: &str = r#"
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
"#;

const SECOND_UNDO: &str = r#"
rm -f "$T/deny-wrapper" "$T/deny-bin"
rc=0; (cmd_remove --yes --json) >"$T/out2" 2>/dev/null || rc=$?
echo "RC2=$rc"; echo "OUT2=$(cat "$T/out2")"
for f in "$WRAPPER" "$BIN" "$DESKTOP_DIR"; do [ -e "$f" ] && echo "HAVE2 ${f#$T/}"; done
"#;

fn remove_changes_nothing_while_the_guard_lock_is_held(installed: bool) {
    // A guard pass that still holds the lock can write the host rules back
    // while remove takes them away. So remove must stop before it asks the UI
    // to forget the worker, stops the units or the guest, or deletes anything.
    let out = run(
        r#"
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
"#,
        &[if installed { "yes" } else { "no" }],
    );
    assert_eq!(out.words(), ["STOPPED", "CONF-KEPT"]);
}

cases!(remove_changes_nothing_while_the_guard_lock_is_held {
    installed(true);
    not_installed(false);
});

#[test]
fn remove_lists_a_seed_folder_that_is_still_there() {
    let out = run(
        r#"
is_unraid() { return 1; }; is_desktop() { return 1; }; id() { return 1; }; ip() { return 1; }; ns_exists() { return 1; }
has() { return 1; }; guest_qemu_pids() { :; }; pidfile_guest_left() { return 1; }; firewalld_saved_trusted() { :; }
fw_lists_veth() { return 1; }; HOST_FW_NEVER_STARTED=1; L_FIREWALLD_BEFORE=false; L_USER_CREATED=false
mkdir -p "$RUN_DIR.seed"; echo "WANT=folder $RUN_DIR.seed"
echo "--"; leftovers || true; rm -rf "$RUN_DIR.seed"; echo "--"; leftovers || true
"#,
        &[],
    );
    let [want, with_seed, without] = take(out.parts("--\n"));
    let want = want.trim().strip_prefix("WANT=").unwrap();
    assert!(with_seed.split_lines().has(want), "{out}");
    assert!(!without.contains(".seed"), "{out}");
}

fn remove_keeps_the_disk_path_until_the_disk_is_gone(stuck: &str) {
    // A remove that cannot delete the disk must leave a record of where it is,
    // or the next run looks in the default place and calls the host clean. The
    // same for the first-boot disk, which holds the key: remove goes on to its
    // list of what is left and names it, and a second run can finish.
    let out = run(
        r#"
STUCK=$1
need_root() { :; }; flock() { :; }; guest_pid() { return 1; }; svc_remove() { :; }; guest_stop() { :; }
host_rules_remove() { :; }; ns_exists() { return 1; }; ip() { :; }; pkill() { :; }; has() { return 1; }
is_unraid() { return 1; }; id() { return 1; }; leftovers() { local d; for d in "$STATE" "$RUN_DIR.seed"; do [ -e "$d" ] && echo "folder $d"; done; true; }
BIN=$(mktemp); RUN_DIR=$(mktemp -d)/run
CONF_DIR=$(mktemp -d)/cashpilot-vm; mkdir -p "$CONF_DIR"; CONF=$CONF_DIR/config
DISK=$(mktemp -d)/custom/cashpilot-vm; mkdir -p "$DISK"
printf 'CPVM_HOME=%q
WORKER_NAME=w
' "$DISK" >"$CONF"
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
"#,
        &[stuck],
    );
    if stuck == "none" {
        assert_eq!(
            out.words()[..5],
            [
                "RC=0",
                "NOT-LISTED",
                "NO-MARKER",
                "CONF_DIR-GONE",
                "BIN-GONE"
            ]
        );
    } else {
        assert_eq!(
            out.words(),
            [
                "RC=1",
                "LISTED",
                "MARKER",
                "CONF_DIR-KEPT",
                "BIN-KEPT",
                "RETRY=0",
                "GONE"
            ]
        );
    }
}

cases!(remove_keeps_the_disk_path_until_the_disk_is_gone {
    none("none");
    disk("disk");
    seed("seed");
});

fn install_waits_for_an_unfinished_remove(removing: bool) {
    // The marker holds the path of a disk a remove could not delete; a new
    // install would overwrite it on its own next remove.
    let out = run(
        r#"
REMOVING=$1
uname() { echo x86_64; }; is_unraid() { return 1; }; has() { :; }; load_conf() { return 1; }
CONF=$(mktemp -d)/config; [ "$REMOVING" = yes ] && echo "CPVM_HOME=/old/cashpilot-vm" >"$CONF.removing"
# Any character device stands in for /dev/kvm.
eval "$(declare -f preflight | sed 's|/dev/kvm|/dev/null|')"
(preflight) 2>&1 && echo RC=0 || echo RC=1
"#,
        &[if removing { "yes" } else { "no" }],
    );
    if removing {
        assert!(out.contains("a remove did not finish"));
        assert_eq!(out.words().last().unwrap(), "RC=1");
    } else {
        assert_eq!(out.words(), ["RC=0"]);
    }
}

cases!(install_waits_for_an_unfinished_remove {
    removing(true);
    not_removing(false);
});

fn remove_never_calls_firewall_rules_gone_that_it_did_not_read(save: &str) {
    // An early match must not end the read (SIGPIPE under pipefail), and a
    // failed read is not a clean host.
    let out = run(
        r#"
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
"#,
        &[save],
    );
    let want = if save == "big" {
        "host firewall rules"
    } else {
        "host firewall rules (they could not be read)"
    };
    assert_eq!(out.split_lines(), [want]);
}

cases!(remove_never_calls_firewall_rules_gone_that_it_did_not_read {
    big("big");
    fails("fails");
});

fn undo_lists_only_the_packages_of_the_ledger_that_are_still_here(gone: &str) {
    // The ledger names a change before it is made, so an install killed
    // before the package manager ran names packages it never added. Undo's
    // list of what it keeps, with its commands, names only what is here.
    let r = undo(&[&*DESKTOP_INSTALLED.replace("write_install_json", r#"L_USER_CREATED=false L_IP_FORWARD_WAS=1 L_PKG_MANAGER=apt L_PKGS="qemu-utils mtools" L_KMOD=kernel-modules-extra-x86_64; write_install_json"#), &r#"
pkg_present() { [ "$1" != "$GONE" ]; }; rpm() { [ "$GONE" != kmod ]; }
"#.replace("$GONE", gone)].concat()).done();
    let kept = items(&r.json["kept"])
        .iter()
        .map(|k| k["undo"].as_str().unwrap().to_string());
    let want = match gone {
        "none" => lines![
            "sudo apt-get remove qemu-utils mtools",
            "sudo dnf remove kernel-modules-extra-x86_64"
        ],
        "mtools" => lines![
            "sudo apt-get remove qemu-utils",
            "sudo dnf remove kernel-modules-extra-x86_64"
        ],
        "kmod" => lines!["sudo apt-get remove qemu-utils mtools"],
        _ => unreachable!(),
    };
    assert_eq!(sorted(kept.collect()), want, "{}", r.json);
}

cases!(undo_lists_only_the_packages_of_the_ledger_that_are_still_here {
    none("none");
    mtools("mtools");
    kmod("kmod");
});

#[test]
fn undo_lowers_the_link_before_it_waits_for_the_guard_lock() {
    // A guard pass or red test can hold the guard lock for up to 60 s. Desktop
    // mode has no retire step that needs the link, so it goes down first.
    let r = undo(
        &[
            DESKTOP_INSTALLED,
            r#"
nsx() { call "nsx $*"; }
flock() { [ "$1" != -w ] || call "flock $*"; }
"#,
        ]
        .concat(),
    )
    .done();
    let calls = r.lines.tails("CALL ");
    assert!(
        calls.at("nsx ip link set cpvm-tap down") < calls.at("flock -w 60 9"),
        "{calls:?}"
    );
}

#[test]
fn undo_lowers_the_link_first_and_keeps_the_fence_of_a_guest_it_cannot_cut() {
    // The guest's unit would not stop and its QEMU is still there, with a
    // link that cannot be read. Undo lowers the link before it waits for any
    // unit, and then needs a proven cut, or no guest at all, before it takes
    // out the host's rules and the namespace. Without one, the fence stays
    // and so do the commands of the next Undo.
    let r = undo(
        &[
            DESKTOP_INSTALLED,
            r#"
nsx() { call "nsx $*"; return 1; }
svc_remove() { call svc_remove; }
host_rules_remove() { call host_rules_remove; }
guest_qemu_pids() { echo 4242; }
"#,
        ]
        .concat(),
    )
    .done();
    let lines = &r.lines;
    let calls = lines.tails("CALL ");
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(
        calls.at("nsx ip link set cpvm-tap down") < calls.at("svc_remove"),
        "{calls:?}"
    );
    assert!(!calls.has("host_rules_remove"), "{calls:?}");
    assert!(lines.has("HAVE wrapper"), "{lines:?}");
    assert!(lines.has("HAVE bin"), "{lines:?}");
}

fn undo_keeps_its_commands_until_every_cleanup_reads_back(case: &str) {
    // firewalld-unreadable: the trusted zone cannot be read, which is no
    // proof the interface left it. legacy-backend: iptables now selects nft,
    // and the rules sit in the legacy tables, which iptables-save does not
    // show. folder-stays: $DESKTOP_DIR, the ledger, could not be deleted.
    // Each leaves something, so the wrapper and $BIN stay for the next Undo.
    let r = undo(&[DESKTOP_INSTALLED, &r#"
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
"#.replace("CASE=$1", &format!("CASE={case}"))].concat()).done();
    let lines = &r.lines;
    let want = match case {
        "none" => Vec::<String>::new(),
        "firewalld-unreadable" => lines!["firewalld trusted interface (it could not be read)"],
        "legacy-backend" => lines!["host firewall rules"],
        "folder-stays" => lines!["folder <T>/desktop"],
        _ => unreachable!(),
    };
    let left = texts(&r.json["left"])
        .iter()
        .map(|item| sub(r"^folder /\S+/desktop$", "folder <T>/desktop", item))
        .collect::<Vec<_>>();
    assert_eq!(left, want, "{:?}", r.json);
    if case == "none" {
        assert!(lines.has("RC=0"), "{lines:?}");
        assert!(!lines.has("HAVE wrapper"), "{lines:?}");
    } else {
        assert!(lines.has("RC=1"), "{lines:?}");
        assert!(lines.has("HAVE wrapper"), "{lines:?}");
        assert!(lines.has("HAVE bin"), "{lines:?}");
    }
}

cases!(undo_keeps_its_commands_until_every_cleanup_reads_back {
    none("none");
    firewalld_unreadable("firewalld-unreadable");
    legacy_backend("legacy-backend");
    folder_stays("folder-stays");
});

#[test]
fn undo_of_an_install_that_stopped_before_iptables_was_installed_finishes() {
    // Install wrote install.json, then stopped before pkg_install put iptables
    // on the host: no host rule of ours can exist, so Undo must not keep its
    // entry points over a firewall it cannot read.
    let r = undo(r#"
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=preflight NET_BASE=10.213.0
L_USER_CREATED=false; L_HOST_FW_STARTED=false; write_install_json
DESKTOP=0
# Not installed: has() says so, and the commands fail as missing ones do.
has() { [ "$1" = firewall-cmd ]; }; iptables() { return 127; }; iptables-save() { return 127; }
"#).done();
    let lines = &r.lines;
    assert!(lines.has("RC=0"), "{lines:?}");
    assert_eq!(r.json["left"], json!([]));
    assert_eq!(
        lines
            .iter()
            .filter(|ln| ln.starts_with("HAVE"))
            .cloned()
            .collect::<Vec<_>>(),
        ["HAVE status/remove.json"]
    );
}

fn undo_takes_the_short_way_only_for_a_ledger_that_was_never_written(ledger: &str) {
    // No config either way. none: the install stopped before its first
    // install.json, and wrote only the wrapper, $BIN and the folder, so
    // those go. unreadable: install.json is there but cannot be read, so the
    // install may have gone much further: a host rule of ours is still
    // loaded. Undo must find it and keep its way back.
    let r = undo(
        &r#"
mkdir -p "$T/units" "$DESKTOP_DIR"; touch "$WRAPPER" "$BIN"
if [ "$LEDGER" = unreadable ]; then
  printf '{"install_id": "not a ledger' >"$DESKTOP_DIR/install.json"
  iptables-save() { printf '%s\n' '*filter' ':CPVM-FWD - [0:0]' COMMIT; }
fi
"#
        .replace("$LEDGER", ledger),
    )
    .done();
    let lines = &r.lines;
    if ledger == "none" {
        assert!(lines.has("RC=0"), "{lines:?}");
        assert_eq!(
            lines
                .iter()
                .filter(|ln| ln.starts_with("HAVE"))
                .cloned()
                .collect::<Vec<_>>(),
            ["HAVE status/remove.json"]
        );
    } else {
        assert!(lines.has("RC=1"), "{lines:?}");
        assert!(
            texts(&r.json["left"]).has("host firewall rules"),
            "{:?}",
            r.json
        );
        assert!(
            lines.has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop"]),
            "{lines:?}"
        );
    }
}

cases!(undo_takes_the_short_way_only_for_a_ledger_that_was_never_written {
    none("none");
    unreadable("unreadable");
});

fn undo_without_pgrep_keeps_the_fence_even_when_ledger_says_fw_never_started(
    case: &str,
    started: bool,
) {
    // Without pgrep (procps), guest_pgrep falls back to scanning /proc/*/cmdline
    // (and /proc/*/status):
    // - live-guest: finds a running guest QEMU even with no qemu.pid -> fence stays
    // - no-guest: confirms no guest is running -> Undo finishes cleanly
    // - proc-unreadable: fails closed -> fence stays, with a message naming procps
    let (extra, after) = match case {
        "live-guest" => ([STAND_IN_QEMU, "Q=$(stand_in)\n"].concat(), STAND_IN_GONE),
        "proc-unreadable" => (
            "PROC_DIR=\"$T/no-proc\"\n".to_string(),
            r#"grep -q procps "$T/err" && echo "ERR_PROCPS=yes" || echo "ERR_PROCPS=no"
"#,
        ),
        // As root every process named qemu-* counts as the guest, also the stand-in
        // of a test that runs at the same time. So the scan sees only its own shell
        // and the process that started this test.
        "no-guest" => (
            r#"
eval "real$(declare -f _guest_proc_scan)"
_guest_proc_scan() {
  local PROC_DIR=$T/proc p
  mkdir -p "$PROC_DIR"
  for p in "$BASHPID" "$PPID"; do ln -sfn "/proc/$p" "$PROC_DIR/$p"; done
  real_guest_proc_scan; local rc=$?
  echo "scan=$rc" >>"$T/scans"
  return "$rc"
}
"#
            .to_string(),
            r#"sort -u "$T/scans"
"#,
        ),
        _ => unreachable!(),
    };
    let r = undo(&[&*r#"
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=packages NET_BASE=10.213.0
L_USER_CREATED=false; L_HOST_FW_STARTED=@STARTED@; write_install_json
DESKTOP=0
# No pgrep: has() says so, and pgrep fails as a missing command does.
has() { [ "$1" = firewall-cmd ] || [ "$1" = iptables-save ]; }; pgrep() { return 127; }
host_rules_remove() { call host_rules_remove; }
"#.replace("@STARTED@", if started { "true" } else { "false" }), &extra].concat()).after(after).done();
    let lines = &r.lines;
    if case == "no-guest" {
        assert!(lines.has("RC=0"), "{lines:?}");
        assert_eq!(lines.tails("scan="), ["1"], "{lines:?}");
        assert_eq!(
            lines
                .iter()
                .filter(|ln| ln.starts_with("HAVE"))
                .cloned()
                .collect::<Vec<_>>(),
            ["HAVE status/remove.json"],
            "{lines:?}"
        );
    } else {
        if case == "live-guest" {
            assert!(lines.has("RC=1"), "{lines:?}");
            assert!(lines.has("HAVE wrapper"), "{lines:?}");
            assert!(lines.has("HAVE bin"), "{lines:?}");
            assert!(lines.has("HAVE desktop"), "{lines:?}");
            assert!(!lines.has("CALL host_rules_remove"), "{lines:?}");
            assert!(
                texts(&r.json["left"]).has("a running guest"),
                "{:?}",
                r.json
            );
        } else {
            assert!(lines.has("RC=1"), "{lines:?}");
            assert!(lines.has("HAVE wrapper"), "{lines:?}");
            assert!(lines.has("HAVE bin"), "{lines:?}");
            assert!(lines.has("HAVE desktop"), "{lines:?}");
            assert!(!lines.has("CALL host_rules_remove"), "{lines:?}");
            assert!(
                texts(&r.json["left"])
                    .iter()
                    .any(|item| item.contains("procps")),
                "{:?}",
                r.json
            );
            assert!(lines.has("ERR_PROCPS=yes"), "{lines:?}");
        }
    }
}

cases!(undo_without_pgrep_keeps_the_fence_even_when_ledger_says_fw_never_started {
    live_guest_not_started("live-guest", false);
    no_guest_not_started("no-guest", false);
    proc_unreadable_not_started("proc-unreadable", false);
    live_guest_started("live-guest", true);
    no_guest_started("no-guest", true);
    proc_unreadable_started("proc-unreadable", true);
});

#[test]
fn undo_without_iptables_after_firewall_setup_started_cannot_verify_and_keeps_its_way_back() {
    // The ledger says host firewall setup started, then iptables went away:
    // its kernel rules can still be loaded, and nothing here can read them.
    // Undo must say so and keep the wrapper, $BIN and the folder.
    let r = undo(r#"
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=path-check NET_BASE=10.213.0
L_USER_CREATED=false; L_HOST_FW_STARTED=true; write_install_json
DESKTOP=0 L_HOST_FW_STARTED=false
has() { [ "$1" = firewall-cmd ]; }; iptables() { return 127; }; iptables-save() { return 127; }
"#).done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert_eq!(
        r.json["left"],
        json!(["host firewall rules (they could not be read)"])
    );
    assert_eq!(
        lines
            .iter()
            .filter(|ln| ln.starts_with("HAVE"))
            .cloned()
            .collect::<Vec<_>>(),
        [
            "HAVE wrapper",
            "HAVE bin",
            "HAVE desktop",
            "HAVE status/remove.json"
        ]
    );
}

#[test]
fn undo_with_a_ledger_that_does_not_say_whether_firewall_setup_started_keeps_its_way_back() {
    // A ledger without host_firewall_started (an older install, a hand edit)
    // proves nothing about the host's rules, and with iptables gone nothing
    // can read them. Undo keeps the wrapper, $BIN and the folder, and the
    // ledger it writes back still does not say false.
    let r = undo(r#"
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=ready INSTALL_STEP=ready NET_BASE=10.213.0
VM_RAM_MB=2048 VM_CPUS=2 VM_DISK_GB=20 L_USER_CREATED=false; L_HOST_FW_STARTED=true; write_install_json
sed -i -e '/"host_firewall_started"/d' -e 's/^\( *"user_created": [a-z]*\),$/\1/' "$DESKTOP_DIR/install.json"
jq -e '.ledger | has("host_firewall_started") | not' "$DESKTOP_DIR/install.json" >/dev/null
DESKTOP=0 L_HOST_FW_STARTED=false
has() { [ "$1" = firewall-cmd ]; }; iptables() { return 127; }; iptables-save() { return 127; }
"#).after(r#"
if [ -f "$DESKTOP_DIR/install.json" ]; then
  jq -er '"LEDGER=\(.ledger.host_firewall_started)"' "$DESKTOP_DIR/install.json"
fi
"#).done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert_eq!(
        r.json["left"],
        json!(["host firewall rules (they could not be read)"])
    );
    assert_eq!(
        lines
            .iter()
            .filter(|ln| ln.starts_with("HAVE"))
            .cloned()
            .collect::<Vec<_>>(),
        [
            "HAVE wrapper",
            "HAVE bin",
            "HAVE desktop",
            "HAVE status/remove.json"
        ]
    );
    assert!(!lines.has("LEDGER=false"), "{lines:?}");
}

#[test]
fn undo_never_takes_a_live_install_for_an_abandoned_one() {
    let tmp = tempfile::tempdir().unwrap();
    // The install has written its folder, $BIN and the wrapper, and not yet
    // its first install.json. An Undo then (Desktop's button, the wrapper)
    // must not read that as an install that stopped before its ledger, and
    // delete the three under the running install: it changes nothing. The
    // install goes on and finishes. The control for an install that is gone:
    // test_with_no_install_json_remove_deletes_only_what_came_before_it.
    let owner = owner();
    let body = [INSTALL_STUBS, r#"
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
"#].concat();
    let out = desktop(&body, &[&owner, &script_path(), &path_str(tmp.path())])
        .detached()
        .ok()
        .split_lines();
    assert_eq!(
        out,
        [
            "no install.json yet",
            "remove rc=1",
            "HAVE wrapper",
            "HAVE bin",
            "HAVE desktop",
            "INSTALLED"
        ]
    );
}

fn undo_of_an_install_stopped_at_its_packages_reports_no_guest_or_unit(guest: bool) {
    // No unit and no guest existed yet, so Undo must not say it removed them.
    // The control: a guest that ran and is gone after the stop is reported.
    let r = undo(&[r#"
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=packages NET_BASE=10.213.0
L_USER_CREATED=false; write_install_json
DESKTOP=0
guest_qemu_pids() { [ -e "$T/qemu" ] && echo 4242; true; }; guest_stop() { rm -f "$T/qemu"; }
"#, if guest { "touch \"$T/qemu\"\n" } else { "" }].concat()).done();
    let removed = &r.json["removed"];
    assert!(r.lines.has("RC=0"), "{:?}", r.lines);
    assert!(
        !texts(removed).iter().any(|item| item.contains("unit")),
        "{removed:?}"
    );
    assert!((texts(removed).has("the guest")) == guest, "{removed:?}");
}

cases!(undo_of_an_install_stopped_at_its_packages_reports_no_guest_or_unit {
    not_guest(false);
    guest(true);
});

#[test]
fn remove_keeps_the_user_and_firewalld_entry_that_were_there_before() {
    let r = undo(&DESKTOP_INSTALLED.replace("write_install_json", r#"L_USER_CREATED=false L_FIREWALLD_BEFORE=true L_IP_FORWARD_WAS=1; touch "$T/fw"; write_install_json"#)).done();
    let lines = &r.lines;
    assert!(lines.has("RC=0"));
    // Neither is deleted, and neither counts as left over.
    assert!(
        !lines
            .iter()
            .any(|ln| ln.starts_with("CALL userdel") || ln.contains("remove-interface")),
        "{lines:?}"
    );
    assert_eq!(r.json["left"], json!([]));
    // Forwarding was on before: nothing to keep.
    assert_eq!(r.json["kept"], json!([]));
    // With nothing left, the entry points of the next Undo go last.
    assert_eq!(
        lines
            .iter()
            .filter(|ln| ln.starts_with("HAVE"))
            .cloned()
            .collect::<Vec<_>>(),
        ["HAVE status/remove.json"]
    );
    for gone in [
        "the worker key",
        "netns/cashpilot-vm",
        "state/cashpilot-vm",
        "unit cashpilot-vm.service",
    ] {
        assert!(
            texts(&r.json["removed"])
                .iter()
                .any(|item| item.contains(gone)),
            "{gone:?}"
        );
    }
}

fn remove_undoes_what_its_install_did_and_keeps_forwarding(ledger: &str, undo_command: &str) {
    // Forwarding and the policy DROP go back together or not at all: the
    // policy reopened with forwarding still on makes this computer route
    // for anything on its network.
    let r = undo(&DESKTOP_INSTALLED.replace("write_install_json", &format!(r#"L_USER_CREATED=true L_FIREWALLD_BEFORE=false L_IP_FORWARD_WAS=0 {ledger}; L_PKG_MANAGER=apt L_PKGS="qemu-utils mtools"; touch "$T/fw"; write_install_json"#))).done();
    let lines = &r.lines;
    assert!(lines.has("CALL userdel cashpilot-vm"));
    assert!(
        lines
            .iter()
            .any(|ln| ln.contains("remove-interface=cpvm-host"))
    );
    let kept = items(&r.json["kept"]).iter();
    let kept: HashMap<_, _> = kept
        .map(|k| (k["undo"].as_str().unwrap(), k["what"].as_str().unwrap()))
        .collect();
    let undos: Vec<_> = kept.keys().collect();
    assert_eq!(
        set_of(&undos),
        set_of(&[undo_command, "sudo apt-get remove qemu-utils mtools"])
    );
    if undo_command == BOTH {
        assert!(kept[undo_command].contains("together"), "{kept:?}");
    }
    assert_eq!(r.json["left"], json!([]));
}

cases!(remove_undoes_what_its_install_did_and_keeps_forwarding {
    policy_set("L_FORWARD_POLICY_SET=true", BOTH);
    // A run that died just after it closed the policy, before install.json
    // was written again: the mark it made first still says so.
    policy_set_mark_only(r#"L_FORWARD_POLICY_SET=false; touch "$DESKTOP_DIR/forward_policy_set""#, BOTH);
    // The policy was closed already: forwarding alone.
    forwarding_only("L_FORWARD_POLICY_SET=false", "sudo sysctl -w net.ipv4.ip_forward=0");
});

#[test]
fn a_remove_that_leaves_something_keeps_the_way_back_and_a_second_run_finishes() {
    let r = undo(
        &[
            "touch \"$T/stuck\"\n",
            &*DESKTOP_INSTALLED.replace(
                "write_install_json",
                "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json",
            ),
        ]
        .concat(),
    )
    .after(
        r#"
rm -f "$T/stuck" "$T/calls" "$T/out"
rc=0; (cmd_remove --yes --json) >"$T/out" 2>"$T/err" || rc=$?
echo "RC2=$rc"; echo "OUT2=$(cat "$T/out")"
for f in "$WRAPPER" "$BIN" "$DESKTOP_DIR"; do [ -e "$f" ] && echo "HAVE2 ${f#$T/}"; done
[ -f "$T/calls" ] && sed 's/^/CALL2 /' "$T/calls"
"#,
    )
    .done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"));
    assert_eq!(r.json["left"], json!(["unit cashpilot-vm.service"]));
    assert!(
        !texts(&r.json["removed"])
            .iter()
            .any(|item| item.contains("unit")),
        "{:?}",
        r.json["removed"]
    );
    // The disk is gone and no guest runs, so Desktop's gate opens, but the
    // wrapper, $BIN and the folder stay for the next Undo.
    assert!(lines.has("PHASE=removed"));
    assert!(lines.has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop"]));
    // The second run has no config, and reads the ledger from install.json:
    // the user that was there before still stays.
    let second = json(&lines.tail("OUT2="));
    assert!(lines.has("RC2=0"));
    assert_eq!(second["left"], json!([]));
    assert!(texts(&second["removed"]).has("unit cashpilot-vm.service"));
    assert!(
        !lines
            .iter()
            .any(|ln| ln.starts_with("HAVE2") || ln.starts_with("CALL2 userdel")),
        "{lines:?}"
    );
}

#[test]
fn remove_never_reports_removed_while_a_guest_process_is_left() {
    // The disk goes, but a QEMU of the guest still runs: Desktop's gate must
    // stay shut, or the earners start on the host while their VM copies run.
    let r = undo(
        &[
            &*DESKTOP_INSTALLED.replace(
                "write_install_json",
                "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json",
            ),
            "pgrep() { echo 4242; }\n",
            GUEST_QEMU_4242,
        ]
        .concat(),
    )
    .done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"));
    assert!(lines.has("PHASE=removing"));
    assert!(texts(&r.json["left"]).has("a running guest"));
    assert!(lines.has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop"]));
    // Undo tried to stop it, through the stub: 4242 is made up.
    assert!(lines.has("CALL kill 4242"), "{lines:?}");
}

#[test]
fn undo_never_reports_removed_while_the_qemu_its_pid_file_names_runs() {
    // The process list misses the guest (here: pgrep finds nothing), but the
    // PID file names a QEMU of the guest that is still there, and stays there:
    // Undo must not pass, and its commands stay for the next Undo.
    let r = undo(
        &[
            &*DESKTOP_INSTALLED.replace(
                "write_install_json",
                "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json",
            ),
            STAND_IN_QEMU,
            r#"
Q=$(stand_in); mkdir -p "$RUN_DIR"; echo "$Q" >"$RUN_DIR/qemu.pid"
"#,
        ]
        .concat(),
    )
    .after(
        r#"
echo "ALIVE=$([ -d "/proc/$Q" ] && echo yes || echo no)"
builtin kill "$Q" 2>/dev/null || true
grep -qx "kill $Q" "$T/calls" && echo KILL-TRIED
"#,
    )
    .done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(lines.has("ALIVE=yes"), "{lines:?}");
    assert!(lines.has("KILL-TRIED"), "{lines:?}");
    assert!(lines.has("PHASE=removing"), "{lines:?}");
    assert!(
        texts(&r.json["left"]).has("a running guest"),
        "{:?}",
        r.json
    );
    assert!(
        lines.has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop"]),
        "{lines:?}"
    );
}

fn undo_reads_the_pid_file_again_once_the_guest_stopped(before: &str, when: &str) {
    // The PID file names no live QEMU when Undo begins: none yet, or an old
    // one. The guest's QEMU starts again during the stop, or writes its file
    // late, once the fence check passed, and the file names it then. Undo
    // must find it before it deletes the run folder, and refuse. live: the
    // QEMU the file named first runs on, while the stop rewrites the file
    // with a PID that is gone. Undo must still go by the first one.
    let r = undo(
        &[
            &*DESKTOP_INSTALLED.replace(
                "write_install_json",
                "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json",
            ),
            STAND_IN_QEMU,
            match before {
                "absent" => "",
                "stale" => "mkdir -p \"$RUN_DIR\"; echo 999999999 >\"$RUN_DIR/qemu.pid\"\n",
                "live" => "mkdir -p \"$RUN_DIR\"; stand_in >\"$RUN_DIR/qemu.pid\"\n",
                _ => unreachable!(),
            },
            match when {
                "stop" => {
                    r#"guest_stop() { mkdir -p "$RUN_DIR"; stand_in >"$RUN_DIR/qemu.pid"; }
"#
                }
                "after-the-cut" => {
                    r#"host_rules_remove() { mkdir -p "$RUN_DIR"; stand_in >"$RUN_DIR/qemu.pid"; }
"#
                }
                "stop-names-a-gone-one" => {
                    "guest_stop() { echo 999999999 >\"$RUN_DIR/qemu.pid\"; }\n"
                }
                _ => unreachable!(),
            },
        ]
        .concat(),
    )
    .after(STAND_IN_GONE)
    .done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(lines.has("PHASE=removing"), "{lines:?}");
    assert!(
        texts(&r.json["left"]).has("a running guest"),
        "{:?}",
        r.json
    );
    if when != "after-the-cut" {
        assert!(!texts(&r.json["removed"]).has("the guest"), "{:?}", r.json);
        // Undo's kill reaches every QEMU the file named before it.
        let qemus = lines
            .iter()
            .find(|ln| ln.starts_with("STAND-INS"))
            .unwrap()
            .to_string()
            .words()[1..]
            .to_vec();
        assert!(!qemus.is_empty(), "{lines:?}");
        assert!(
            qemus.iter().all(|q| lines.has(&format!("CALL kill {q}"))),
            "{lines:?}"
        );
    }
    assert!(
        lines.has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop"]),
        "{lines:?}"
    );
}

cases!(undo_reads_the_pid_file_again_once_the_guest_stopped {
    absent_stop("absent", "stop");
    stale_stop("stale", "stop");
    absent_after_the_cut("absent", "after-the-cut");
    live_stop_names_a_gone_one("live", "stop-names-a-gone-one");
});

fn undo_reports_the_guest_removed_only_when_its_pid_file_qemu_is_gone_too(pidfile_qemu: &str) {
    // stays: the process list's QEMU (4242) goes with the stop, the one the
    // PID file names does not. "the guest" must not be in removed while
    // left says a running guest. stops: only the PID file knew the guest,
    // and it went with the stop: then it is reported removed.
    let r = undo(&[&*DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json"), STAND_IN_QEMU, r#"
mkdir -p "$RUN_DIR"; Q=$(stand_in); echo "$Q" >"$RUN_DIR/qemu.pid"
"#, if pidfile_qemu == "stays" { r#"
pgrep() { [ -e "$T/stopped" ] || echo 4242; }
proc_real_uid() { echo 0; }
readlink() { if [ "$1" = /proc/4242/exe ]; then echo /usr/bin/qemu-system-x86_64; else command readlink "$@"; fi; }
guest_stop() { touch "$T/stopped"; }
"# } else { r#"
guest_stop() { builtin kill "$Q"; wait "$Q" 2>/dev/null || true; }
"# }].concat()).after(STAND_IN_GONE).done();
    let lines = &r.lines;
    let result = &r.json;
    if pidfile_qemu == "stays" {
        assert!(lines.has("RC=1"), "{lines:?}");
        assert!(texts(&result["left"]).has("a running guest"), "{result:?}");
        assert!(!texts(&result["removed"]).has("the guest"), "{result:?}");
    } else {
        assert!(lines.has("RC=0"), "{lines:?}");
        assert!(texts(&result["removed"]).has("the guest"), "{result:?}");
    }
}

cases!(undo_reports_the_guest_removed_only_when_its_pid_file_qemu_is_gone_too {
    stays("stays");
    stops("stops");
});

#[test]
fn undo_counts_a_qemu_that_wrote_its_pid_file_while_undo_waited_for_the_fence_lock() {
    // The guest's QEMU starts again while Undo waits for the fence lock, after
    // Undo last read the PID file, and the guest's link cannot be proven cut.
    // Undo must read the file again under the lock and keep the whole fence.
    let r = undo(
        &[
            &*DESKTOP_INSTALLED.replace(
                "write_install_json",
                "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json",
            ),
            STAND_IN_QEMU,
            r#"
eval "orig_$(declare -f link_lock)"
link_lock() {
  if [ "${FUNCNAME[1]}" = cmd_remove ] && [ ! -e "$T/late" ]; then
    touch "$T/late"; mkdir -p "$RUN_DIR"; stand_in >"$RUN_DIR/qemu.pid"
  fi
  orig_link_lock "$@"
}
link_cut() { call "link_cut"; return 1; }
host_rules_remove() { call "host_rules_remove $*"; }
"#,
        ]
        .concat(),
    )
    .after(STAND_IN_GONE)
    .done();
    let lines = &r.lines;
    let result = &r.json;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(lines.has("CALL link_cut"), "{lines:?}");
    assert!(
        !lines
            .iter()
            .any(|ln| ln.starts_with("CALL host_rules_remove")),
        "{lines:?}"
    );
    assert!(
        texts(&result["left"]).has("the guest (it could not be cut off, so its fence stays)"),
        "{result:?}"
    );
    assert!(lines.has("HAVE netns/cashpilot-vm"), "{lines:?}");
}

#[test]
fn undo_neither_kills_nor_waits_on_a_pid_file_pid_that_no_qemu_holds() {
    // The PID file names a PID that is now an admin's `watch pgrep -af
    // process=cashpilot-vm`: its command line names the guest, its program
    // is no QEMU. Undo must not kill it, and must finish.
    let r = undo(
        &[
            &*DESKTOP_INSTALLED.replace(
                "write_install_json",
                "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json",
            ),
            STAND_IN_QEMU,
            r#"mkdir -p "$RUN_DIR"; W=$(watcher); echo "$W" >"$RUN_DIR/qemu.pid"; echo "WATCHER=$W"
"#,
        ]
        .concat(),
    )
    .after(STAND_IN_GONE)
    .done();
    let lines = &r.lines;
    let result = &r.json;
    let w = lines
        .iter()
        .find(|ln| ln.starts_with("WATCHER="))
        .unwrap()
        .to_string()
        .parts("=")
        .remove(1);
    assert!(!lines.has(&format!("CALL kill {w}")), "{lines:?}");
    assert!(lines.has("RC=0"), "{lines:?}");
    assert_eq!(result["left"], json!([]), "{result:?}");
}

fn undo_does_not_kill_an_unconfirmed_pid_file_process(blind: &str) {
    // A PID in qemu.pid whose identity cannot be confirmed (guest_qemu_proc
    // returns 2, or cmdline cannot be read) must NEVER be signalled, yet Undo
    // must still treat it as possibly running: refuse to finish and never
    // report the guest removed.
    let blind_stub = match blind { "exe" => r#"readlink() { if [ "$1" = "/proc/$Q/exe" ]; then return 1; else command readlink "$@"; fi; }
"#.to_string(), "status" => "proc_real_uid() { return 1; }\n".to_string(), "cmdline" => r#"tr() { if [ "$1" = '\0' ]; then return 1; else command tr "$@"; fi; }
"#.to_string(), "getent" => "proc_real_uid() { echo 9999; }; PASSWD_FILE=/dev/null; getent() { return 1; }\n".to_string(), _ => unreachable!(), };
    let r = undo(
        &[
            &*DESKTOP_INSTALLED.replace(
                "write_install_json",
                "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json",
            ),
            STAND_IN_QEMU,
            r#"mkdir -p "$RUN_DIR"; Q=$(stand_in); echo "$Q" >"$RUN_DIR/qemu.pid"; echo "QPID=$Q"
"#,
            &blind_stub,
        ]
        .concat(),
    )
    .after(STAND_IN_GONE)
    .done();
    let lines = &r.lines;
    let result = &r.json;
    let q = lines
        .iter()
        .find(|ln| ln.starts_with("QPID="))
        .unwrap()
        .to_string()
        .parts("=")
        .remove(1);
    assert!(!lines.has(&format!("CALL kill {q}")), "{lines:?}");
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(texts(&result["left"]).has("a running guest"), "{result:?}");
    assert!(!texts(&result["removed"]).has("the guest"), "{result:?}");
    assert!(
        lines.has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop"]),
        "{lines:?}"
    );
}

cases!(undo_does_not_kill_an_unconfirmed_pid_file_process {
    exe("exe");
    status("status");
    cmdline("cmdline");
    getent("getent");
});

#[test]
fn remove_does_not_take_a_process_that_only_names_the_guest_for_a_running_guest() {
    // The guest is gone. 5151 is an admin's `watch pgrep -af process=cashpilot-vm`:
    // its command line matches, its program is not QEMU. Undo must still
    // reach removed and finish, not report a running guest forever.
    let r = undo(&[&*DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json"), r#"pgrep() { echo 5151; }
readlink() { if [ "$1" = /proc/5151/exe ]; then echo /usr/bin/watch; else command readlink "$@"; fi; }
"#].concat()).done();
    assert!(r.lines.has("RC=0"), "{:?}", r.lines);
    assert_eq!(r.json["left"], json!([]), "{:?}", r.json);
    assert!(!r.lines.has("HAVE desktop"));
}

#[test]
fn remove_kills_only_the_guests_qemu_never_a_command_that_names_it() {
    // 4242 is the guest's QEMU; 5151 is an admin's `watch pgrep -af
    // process=cashpilot-vm`. Undo stops the guest, and leaves the admin's
    // command alone: no kill of 5151, and no pkill by the guest's name.
    let r = undo(
        &[
            &*DESKTOP_INSTALLED.replace(
                "write_install_json",
                "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json",
            ),
            r#"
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
"#,
        ]
        .concat(),
    )
    .done();
    let calls = r.lines.tails("CALL ");
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("kill") && c.contains("4242")),
        "{calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|c| c.contains("5151") || c.starts_with("pkill")),
        "{calls:?}"
    );
}

fn remove_reports_only_what_was_there_to_take_out(fw: bool) {
    // No firewalld entry and no host chain: neither is reported as removed.
    // The control (fw): both were there, and both are reported.
    let r = undo(&[&*DESKTOP_INSTALLED.replace("write_install_json", &[if fw { r#"touch "$T/fw"; "# } else { "" }, "L_USER_CREATED=false L_FIREWALLD_BEFORE=false L_IP_FORWARD_WAS=1; write_install_json"].concat()), if fw { "" } else { r#"iptables() { case " $* " in *" -S "* | *" -D "* | *" -X "*) return 1 ;; esac; return 0; }
"# }].concat()).done();
    let removed = &r.json["removed"];
    assert_eq!(
        texts(removed).has("firewalld trusted interface cpvm-host"),
        fw
    );
    assert_eq!(texts(removed).has("host firewall rules"), fw);
}

cases!(remove_reports_only_what_was_there_to_take_out {
    fw(true);
    not_fw(false);
});

fn undo_reports_the_trusted_zone_entry_and_the_user_removed_only_once_they_are_gone(stays: &str) {
    // firewalld refuses to take the interface out of the trusted zone, or
    // userdel fails: each was there before, but is not gone now. Undo must
    // list it as left, never as removed too. The control (none): both go.
    let r = undo(&[&*DESKTOP_INSTALLED.replace("write_install_json", r#"touch "$T/fw"; L_USER_CREATED=true L_FIREWALLD_BEFORE=false L_IP_FORWARD_WAS=1; write_install_json"#), &r#"
STAYS=%s
if [ "$STAYS" = firewalld ]; then
  eval "stub_$(declare -f firewall-cmd)"
  firewall-cmd() { case "$*" in *--remove-interface*) call "firewall-cmd $*"; return 1 ;; esac; stub_firewall-cmd "$@"; }
fi
if [ "$STAYS" = user ]; then userdel() { call "userdel $*"; return 1; }; fi
"#.replace("STAYS=%s", &format!("STAYS={stays}"))].concat()).done();
    let removed = &r.json["removed"];
    let left = &r.json["left"];
    let fw = "firewalld trusted interface cpvm-host";
    let user = "user cashpilot-vm";
    assert_eq!(texts(removed).has(fw), stays != "firewalld", "{:?}", r.json);
    assert_eq!(texts(removed).has(user), stays != "user", "{:?}", r.json);
    assert_eq!(
        texts(left).has("firewalld trusted interface"),
        stays == "firewalld",
        "{:?}",
        r.json
    );
    assert_eq!(texts(left).has(user), stays == "user", "{:?}", r.json);
}

cases!(undo_reports_the_trusted_zone_entry_and_the_user_removed_only_once_they_are_gone {
    none("none");
    firewalld("firewalld");
    user("user");
});

fn remove_reports_host_rules_removed_only_once_they_read_back_gone(save: &str) {
    // The chains were there, and deleting them failed (the xtables lock timed
    // out, another tool holds a reference to them). Or the firewall cannot be
    // read back. Neither is removed: the rules go to left alone, and the
    // entry points of the next Undo stay. The control, rules that read back
    // gone: test_remove_reports_only_what_was_there_to_take_out.
    let r = undo(&[&*DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_FIREWALLD_BEFORE=false L_IP_FORWARD_WAS=1; write_install_json"), r#"iptables-save() { [ "$SAVE" = still-there ] || return 1; printf "%s\n" "*filter" ":CPVM-FWD - [0:0]" "COMMIT"; }
"#].concat()).env("SAVE", save).done();
    let removed = &r.json["removed"];
    let left = &r.json["left"];
    assert!(
        !texts(removed)
            .iter()
            .any(|item| item.contains("host firewall rules")),
        "{removed:?}"
    );
    let want = if save == "still-there" {
        "host firewall rules"
    } else {
        "host firewall rules (they could not be read)"
    };
    assert!(texts(left).has(want), "{left:?}");
    assert!(
        r.lines
            .has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop"])
    );
}

cases!(remove_reports_host_rules_removed_only_once_they_read_back_gone {
    still_there("still-there");
    unreadable("unreadable");
});

#[test]
fn an_earlier_removes_result_is_gone_before_this_run_can_stop() {
    // The second Undo dies on the guard's lock: Desktop must not read the
    // first run's remove.json as this run's.
    let body = r#"
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"; source "$T/stubs.sh"
mkdir -p "$STATUS_DIR" "$DESKTOP_DIR"; echo '{"removed": [], "kept": [], "left": ["unit x"]}' >"$STATUS_DIR/remove.json"
flock() { [ "${*: -1}" = 9 ] && return 1; return 0; }
rc=0; (cmd_remove --yes --json) >/dev/null 2>&1 || rc=$?
echo "RC=$rc"; [ -e "$STATUS_DIR/remove.json" ] && echo STALE-RESULT || echo NO-RESULT
"#;
    assert_eq!(
        desktop(body, &[])
            .env("REMOVE_STUBS", REMOVE_STUBS)
            .ok()
            .words(),
        ["RC=1", "NO-RESULT"]
    );
}

#[test]
fn a_server_remove_refuses_json_it_would_never_print() {
    let body = r#"
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"; source "$T/stubs.sh"
mkdir -p "$T/units" "$T/conf" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$BIN" "$T/user"
DESKTOP=0; CPVM_HOME=$STATE WORKER_NAME=w write_conf >"$CONF"
rc=0; (cmd_remove --yes --json) >"$T/out" 2>"$T/err" || rc=$?
echo "RC=$rc"; [ -e "$CONF" ] && echo STILL-INSTALLED; grep -c 'Desktop mode' "$T/err"
"#;
    assert_eq!(
        desktop(body, &[])
            .env("REMOVE_STUBS", REMOVE_STUBS)
            .ok()
            .words(),
        ["RC=1", "STILL-INSTALLED", "1"]
    );
}

#[test]
fn a_half_finished_install_is_removed_through_the_wrapper() {
    // It stopped after install.json and before the config: the wrapper still
    // reaches remove, which reads all it needs from install.json.
    let body = r#"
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
"#;
    let out = desktop(body, &[])
        .env("REMOVE_STUBS", REMOVE_STUBS)
        .env("SCRIPT_FILE", &script_path())
        .ok()
        .split_lines();
    assert_eq!(out[0], "RC=0", "{out:?}");
    let result = json(&out[1]);
    assert_eq!(result["left"], json!([]));
    assert!(texts(&result["removed"]).join(" ").contains("folder"));
    assert!(out[2..].is_empty());
}

fn undo_through_the_wrapper_never_keeps_the_wrapper_or_bin_without_the_other(stuck: &str) {
    // Desktop runs `sh $WRAPPER remove`. The wrapper, $BIN and the folder sit
    // in folders of their own, and one of those folders cannot be written
    // (read-only, immutable). Whatever stays: the wrapper and $BIN stay
    // together or go together, the folder never stays without both, every
    // file that stays is in "left", and a folder that stays lets Undo run again.
    if is_root() {
        // Root may write into any folder, so nothing would be stuck.
        return;
    }
    let body = [r#"
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"
printf 'WRAPPER=$T/wdir/wrapper; BIN=$T/bdir/bin; DESKTOP_DIR=$T/ddir/desktop\n' >>"$T/stubs.sh"
source "$T/stubs.sh"; mkdir -p "$T/wdir" "$T/bdir" "$T/ddir"
STUCK=$1
"#, &*DESKTOP_INSTALLED.replace("write_install_json", "L_USER_CREATED=false L_IP_FORWARD_WAS=1; write_install_json"), r#"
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
"#].concat();
    let out = desktop(&body, &[stuck])
        .env("REMOVE_STUBS", REMOVE_STUBS)
        .env("SCRIPT_FILE", &script_path())
        .ok()
        .split_lines();
    let looks = out
        .iter()
        .filter(|ln| ln.starts_with("FIRST") || ln.starts_with("SECOND"));
    let looks: Vec<_> = looks.collect();
    for look in &looks {
        let [_, wrapper, bin, folder] = take(look.words());
        let yes = |part: &str| part.ends_with("=yes");
        assert_eq!(
            yes(&wrapper),
            yes(&bin),
            "one entry point without the other: {look}"
        );
        assert!(
            !yes(&folder) || yes(&wrapper),
            "a folder with no way to run Undo: {look}"
        );
    }
    let names = |left: &serde_json::Value| -> Vec<String> {
        let last = |item: String| item.rsplit('/').next().unwrap().to_string();
        texts(left).into_iter().map(last).collect()
    };
    let first = json(&out.tail("OUT="));
    let (want_left, want_look): (&[&str], _) = match stuck {
        "none" => (&[], "FIRST wrapper=no bin=no folder=no"),
        // The wrapper's folder takes no copy to put back: nothing goes.
        "wrapper" => (
            &["desktop", "wrapper", "bin"],
            "FIRST wrapper=yes bin=yes folder=yes",
        ),
        // $BIN stays: the wrapper comes back from its copy, and so does the
        // folder, so Desktop offers Undo again.
        "bin" => (
            &["desktop", "wrapper", "bin"],
            "FIRST wrapper=yes bin=yes folder=yes",
        ),
        "folder" => (&["desktop"], "FIRST wrapper=yes bin=yes folder=yes"),
        _ => unreachable!(),
    };
    assert_eq!(names(&first["left"]), want_left, "{first}");
    assert_eq!(looks[0], want_look, "{out:?}");
    assert!(
        out.has(if stuck == "none" { "RC=0" } else { "RC=1" }),
        "{out:?}"
    );
    if stuck != "none" {
        // Undo runs again through the same wrapper, and finishes.
        let second = json(&out.tail("OUT2="));
        assert!(out.has("RC2=0"), "{out:?}");
        assert_eq!(second["left"], json!([]), "{out:?}");
        assert_eq!(looks[1], "SECOND wrapper=no bin=no folder=no", "{out:?}");
    }
}

cases!(undo_through_the_wrapper_never_keeps_the_wrapper_or_bin_without_the_other {
    none("none");
    wrapper("wrapper");
    bin("bin");
    folder("folder");
});

#[test]
fn an_install_that_stopped_before_its_ledger_is_undone_through_the_wrapper() {
    // The folder, the wrapper and $BIN, and no install.json yet: Desktop's
    // Undo runs `sh $WRAPPER remove` in a fresh process, with no network
    // named anywhere. It must finish and report, not die on an unset name.
    let body = r#"
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"; source "$T/stubs.sh"
mkdir -p "$DESKTOP_DIR"
printf '#!/usr/bin/env bash\nset -euo pipefail\nsource %q\nT=%q; source "$T/stubs.sh"\nmain "$@"\n' "$SCRIPT_FILE" "$T" >"$BIN"
chmod 755 "$BIN"; render_wrapper >"$WRAPPER"
rc=0; env -u NET_BASE sh "$WRAPPER" remove >"$T/out" 2>"$T/err" || rc=$?
echo "RC=$rc"; echo "OUT=$(cat "$T/out")"; sed 's/^/ERR /' "$T/err"
for f in "$WRAPPER" "$BIN" "$DESKTOP_DIR"; do if [ -e "$f" ]; then echo "HAVE ${f#"$T"/}"; fi; done
true
"#;
    let out = desktop(body, &[])
        .env("REMOVE_STUBS", REMOVE_STUBS)
        .env("SCRIPT_FILE", &script_path())
        .ok()
        .split_lines();
    assert_eq!(out[0], "RC=0", "{:?}", out.join("\n"));
    let result = json(&out[1][4..]);
    assert_eq!(result["left"], json!([]));
    assert_eq!(
        texts(&result["removed"])
            .iter()
            .map(|i| i.rparts_n("/", 1).last().unwrap().to_string())
            .collect::<Vec<_>>(),
        ["desktop", "wrapper", "bin"]
    );
    assert!(!out.iter().any(|ln| ln.starts_with("HAVE")), "{out:?}");
}

#[test]
fn with_no_install_json_remove_deletes_only_what_came_before_it() {
    let r = undo(
        r#"mkdir -p "$DESKTOP_DIR" "$T/units"; touch "$WRAPPER" "$BIN" "$T/user" "$T/fw"
"#,
    )
    .done();
    let lines = &r.lines;
    assert!(lines.has("RC=0"));
    assert_eq!(
        texts(&r.json["removed"])
            .iter()
            .map(|item| item.rparts_n("/", 1).last().unwrap().to_string())
            .collect::<Vec<_>>(),
        ["desktop", "wrapper", "bin"]
    );
    assert_eq!(
        lines
            .iter()
            .filter(|ln| ln.starts_with("HAVE"))
            .cloned()
            .collect::<Vec<_>>(),
        ["HAVE status/remove.json"]
    );
    assert!(!lines.iter().any(|ln| ln.starts_with("CALL")), "{lines:?}");
}

fn an_undo_that_left_an_entry_point_can_run_again_and_finish(denied: &str) {
    // The folder went, then the wrapper or $BIN would not. Without the folder
    // the wrapper exits 3 and $BIN runs no Desktop remove: nothing could ever
    // take them. The folder comes back, with the pair, and once the unlink
    // works again the next Undo takes all three.
    let r = undo(&[ENTRY_POINTS, &format!("touch \"$T/deny-{denied}\"\n")].concat())
        .after(
            &[
                "cmp -s \"$WRAPPER\" \"$T/wrapper.orig\" && echo SAME-WRAPPER\n",
                SECOND_UNDO,
            ]
            .concat(),
        )
        .done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(
        lines.has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop", "SAME-WRAPPER"]),
        "{lines:?}"
    );
    assert_eq!(
        texts(&r.json["left"])
            .iter()
            .map(|item| item.rparts_n("/", 1).last().unwrap().to_string())
            .collect::<Vec<_>>(),
        ["desktop", "wrapper", "bin"],
        "{:?}",
        r.json
    );
    assert!(
        !texts(&r.json["removed"])
            .iter()
            .any(|item| item.starts_with("folder")),
        "{:?}",
        r.json
    );
    assert!(lines.has("RC2=0"), "{lines:?}");
    assert!(!lines.iter().any(|ln| ln.starts_with("HAVE2")), "{lines:?}");
}

cases!(an_undo_that_left_an_entry_point_can_run_again_and_finish {
    wrapper("wrapper");
    bin("bin");
});

fn undo_puts_back_the_very_wrapper_it_took_when_bin_stays(new_is_a_folder: bool) {
    // $BIN will not go after the wrapper did. The wrapper comes back from the
    // copy made before anything changed, not from a new render: a folder at
    // $WRAPPER.new, where a render would go, cannot lose it.
    let r = undo(
        &[
            ENTRY_POINTS,
            "touch \"$T/deny-bin\"\n",
            if new_is_a_folder {
                "mkdir \"$WRAPPER.new\"\n"
            } else {
                ""
            },
        ]
        .concat(),
    )
    .after(
        r#"cmp -s "$WRAPPER" "$T/wrapper.orig" && echo SAME-WRAPPER
[ -x "$WRAPPER" ] && echo RUNS
[ -e "$WRAPPER.keep" ] && echo HAVE-KEEP
true"#,
    )
    .done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(
        lines.has_all(&["HAVE wrapper", "HAVE bin", "SAME-WRAPPER", "RUNS"]),
        "{lines:?}"
    );
    assert!(!lines.has("HAVE-KEEP"), "{lines:?}");
}

cases!(undo_puts_back_the_very_wrapper_it_took_when_bin_stays {
    not_new_is_a_folder(false);
    new_is_a_folder(true);
});

#[test]
fn undo_changes_no_entry_point_when_it_cannot_copy_the_wrapper_first() {
    // The copy goes where a folder now sits: Undo stops before the folder,
    // the wrapper or $BIN, and names all three as left.
    let r = undo(&[ENTRY_POINTS, "mkdir \"$WRAPPER.keep\"\n"].concat()).done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(
        lines.has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop"]),
        "{lines:?}"
    );
    assert_eq!(
        texts(&r.json["left"])
            .iter()
            .map(|item| item.rparts_n("/", 1).last().unwrap().to_string())
            .collect::<Vec<_>>(),
        ["desktop", "wrapper", "bin"],
        "{:?}",
        r.json
    );
}

#[test]
fn server_mode_remove_still_takes_the_user_and_the_trusted_entry() {
    // The control for the ledger tests: a server install keeps today's remove.
    let body = r#"
T=$(mktemp -d); printf "%s" "$REMOVE_STUBS" >"$T/stubs.sh"; source "$T/stubs.sh"
mkdir -p "$T/units" "$T/conf" "$T/state/cashpilot-vm"; STATE=$T/state/cashpilot-vm
touch "$BIN" "$T/user" "$T/fw"
DESKTOP=0; CPVM_HOME=$STATE WORKER_NAME=w write_conf >"$CONF"
rc=0; (cmd_remove --yes) >/dev/null 2>&1 || rc=$?
echo "RC=$rc"; sed 's/^/CALL /' "$T/calls"; [ -e "$BIN" ] && echo HAVE-BIN; [ -e "$STATUS_DIR" ] && echo HAVE-STATUS
true
"#;
    let out = desktop(body, &[])
        .env("REMOVE_STUBS", REMOVE_STUBS)
        .ok()
        .split_lines();
    assert_eq!(out[0], "RC=0");
    assert!(out.has("CALL userdel cashpilot-vm"));
    assert!(
        out.iter()
            .any(|ln| ln.contains("remove-interface=cpvm-host"))
    );
    assert!(!out.has("HAVE-BIN"));
    assert!(!out.has("HAVE-STATUS"));
}

#[test]
fn a_stop_cannot_be_undone_by_a_guard_raise_already_under_way() {
    // A guard pass has read that the guest is not held down and is about to
    // raise the link when Desktop's Stop writes its marker and cuts. The
    // raise holds the fence lock from that read to the raise, and the Stop's
    // cut waits for the lock, so the cut comes last and the link stays down.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        ["read held=1", "stop rc=0", "raised rc=0", "DOWN"],
        "{out:?}"
    );
}

fn a_raise_under_way_cannot_undo_a_cut_whose_maker_timed_out_on_the_lock(cutter: &str) {
    // A guard pass holds the fence lock, has read that the guest is not held
    // down and the network is the one it checked, and is about to raise the
    // link. Meanwhile a proof finds a leak (or the network changes): it marks
    // the hold, lowers the tap without the lock and gives up waiting for it.
    // The raise then must not stand: it is checked again right after it,
    // before the lock is let go, and the link goes back down.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[cutter]).split_lines();
    let rc = if cutter == "leak" { "0" } else { "2" };
    assert_eq!(
        out,
        lines!["read held=1", format!("raised rc={rc}"), "DOWN"],
        "{out:?}"
    );
}

cases!(a_raise_under_way_cannot_undo_a_cut_whose_maker_timed_out_on_the_lock {
    leak("leak");
    network("network");
});

fn undo_offers_only_files_that_run_as_its_command(wrapper: &str, bin: &str, want: &str) {
    // -x also takes a folder, which can be entered but not run.
    let body = r#"
for p in "$WRAPPER:$1" "$BIN:$2"; do
  f=${p%:*}
  if [ "${p##*:}" = folder ]; then mkdir -m 755 "$f"; else printf '#!/bin/sh\n' >"$f"; chmod 755 "$f"; fi
done
desktop_undo_command | sed "s|$T/|T/|g" || echo none
"#;
    assert_eq!(desktop(body, &[wrapper, bin]).ok().trim(), want);
}

cases!(undo_offers_only_files_that_run_as_its_command {
    file_file_sudo_t_wrapper_remove("file", "file", "sudo T/wrapper remove");
    folder_file_sudo_t_bin_remove("folder", "file", "sudo T/bin remove");
    file_folder_none("file", "folder", "none");
    folder_folder_none("folder", "folder", "none");
});

fn a_desktop_install_makes_its_folder_only_once_undo_can_run(fail: &str) {
    // While $DESKTOP_DIR is there, install_absent refuses another install and
    // Desktop offers Undo, which runs the wrapper. An install that stops
    // before the wrapper is in place must not leave the folder: nothing could
    // then undo it, and nothing could install again. The wrapper and the
    // script it runs come first; the folder last.
    let body = r#"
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
"#;
    let out = desktop(body, &[fail])
        .env("CPVM_SCRIPT", &script_path())
        .ok()
        .split_lines();
    let want = match fail {
        "none" => lines![
            "HAVE desktop",
            "HAVE wrapper",
            "HAVE bin",
            "UNDO sudo T/wrapper remove"
        ],
        "script" => Vec::<String>::new(),
        "wrapper" => lines!["HAVE bin"],
        "script-is-a-folder" => lines!["HAVE bin"],
        "wrapper-is-a-folder" => lines!["HAVE wrapper", "HAVE bin"],
        _ => unreachable!(),
    };
    assert_eq!(out, want, "{out:?}");
}

cases!(a_desktop_install_makes_its_folder_only_once_undo_can_run {
    none("none");
    script("script");
    wrapper("wrapper");
    script_is_a_folder("script-is-a-folder");
    wrapper_is_a_folder("wrapper-is-a-folder");
});

fn the_undo_command_for_a_blocking_folder_exists_and_is_one_safe_command(case: &str) {
    // A folder blocks the install. The message names a command the user runs
    // as root: one that exists, with this script's path quoted when that is
    // the command. A path is never spliced in raw ("; id" would run as root),
    // and Desktop's temporary copy of the script is never named.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    let want = match case {
        "both" => lines!["WORD sudo", "WORD T/wrapper", "WORD remove"],
        "wrapper-without-bin" => lines![
            "WORD sudo",
            "WORD bash",
            "WORD T/my saved copy/cash pilot vm",
            "WORD remove"
        ],
        "bin-only" => lines!["WORD sudo", "WORD T/bin", "WORD remove"],
        "semicolon-folder" => lines![
            "WORD sudo",
            "WORD bash",
            "WORD T/x;id/cashpilot-vm",
            "WORD remove"
        ],
        "spaces" => lines![
            "WORD sudo",
            "WORD bash",
            "WORD T/my saved copy/cash pilot vm",
            "WORD remove"
        ],
        "desktop-copy" => lines!["NONE"],
        "no-self" => lines!["NONE"],
        _ => unreachable!(),
    };
    assert_eq!(out, want, "{out:?}");
}

cases!(the_undo_command_for_a_blocking_folder_exists_and_is_one_safe_command {
    both("both");
    wrapper_without_bin("wrapper-without-bin");
    bin_only("bin-only");
    semicolon_folder("semicolon-folder");
    spaces("spaces");
    desktop_copy("desktop-copy");
    no_self("no-self");
});

fn undo_keeps_and_reports_wrapper_backup_when_restore_fails_and_retry_recovers(retry_mode: &str) {
    // Finding 4915722639: when $BIN cannot be removed AND restoring $WRAPPER
    // from $WRAPPER.keep fails, cleanup MUST retain and report $WRAPPER.keep
    // rather than deleting it. A subsequent retry either recovers $WRAPPER from
    // the backup (if $BIN still cannot be removed) or finishes removing both.
    let r = undo(&[ENTRY_POINTS, r#"
touch "$T/deny-bin" "$T/deny-restore"
mv() {
  if [ -e "$T/deny-restore" ] && [ "${*: -1}" = "$WRAPPER" ]; then return 1; fi
  command mv "$@"
}
"#].concat()).after(r#"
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
"#).env("RETRY_MODE", retry_mode).done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(lines.has("R1_WRAPPER=no"), "{lines:?}");
    assert!(lines.has("R1_KEEP=intact"), "{lines:?}");
    assert!(lines.has("R1_WARNED=yes"), "{lines:?}");
    assert!(
        texts(&r.json["left"])
            .iter()
            .any(|item| item.ends_with("wrapper.keep")),
        "{:?}",
        r.json
    );
    let out2 = json(&lines.tail("OUT2="));
    if retry_mode == "recover-wrapper" {
        assert!(lines.has("RC2=1"), "{lines:?}");
        assert!(lines.has("R2_WRAPPER=restored"), "{lines:?}");
        assert!(lines.has("R2_KEEP=no"), "{lines:?}");
        assert!(lines.has("R2_BIN=yes"), "{lines:?}");
        assert!(lines.has("R2_DESKTOP=yes"), "{lines:?}");
        assert!(
            !texts(&out2["left"])
                .iter()
                .any(|item| item.ends_with("wrapper.keep")),
            "{out2:?}"
        );
    } else {
        assert!(lines.has("RC2=0"), "{lines:?}");
        assert_eq!(out2["left"], json!([]), "{out2:?}");
        assert!(lines.has("R2_WRAPPER=absent"), "{lines:?}");
        assert!(lines.has("R2_KEEP=no"), "{lines:?}");
        assert!(lines.has("R2_BIN=no"), "{lines:?}");
        assert!(lines.has("R2_DESKTOP=no"), "{lines:?}");
    }
}

cases!(undo_keeps_and_reports_wrapper_backup_when_restore_fails_and_retry_recovers {
    recover_wrapper("recover-wrapper");
    finish_removal("finish-removal");
});

#[test]
fn undo_with_missing_pgrep_and_live_pidfile_keeps_fence_even_if_ledger_says_fw_never_started() {
    // Finding 4915722651: exact exploit reproduction. Even when
    // HOST_FW_NEVER_STARTED=1 and tap reads down, a missing pgrep MUST NOT let
    // guest_in_ns / link_cut pass and drop host firewall rules while a live
    // QEMU is in qemu.pid.
    let r = undo(&[r#"
mkdir -p "$T/units" "$DESKTOP_DIR" "$T/state/cashpilot-vm" "$RUN_DIR"; STATE=$T/state/cashpilot-vm
touch "$WRAPPER" "$BIN"
DESKTOP=1 OWNER_UID=1000 INSTALL_ID=0123456789abcdef0123456789abcdef INSTALL_PHASE=installing INSTALL_STEP=packages NET_BASE=10.213.0
L_USER_CREATED=false; L_HOST_FW_STARTED=false; write_install_json
DESKTOP=0
"#, STAND_IN_QEMU, r#"
Q=$(stand_in); echo "$Q" >"$RUN_DIR/qemu.pid"
tap_state() { echo down; }
has() { [ "$1" = firewall-cmd ] || [ "$1" = iptables-save ]; }
pgrep() { return 127; }
host_rules_remove() { call host_rules_remove; }
"#].concat()).after(STAND_IN_GONE).done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(!lines.has("CALL host_rules_remove"), "{lines:?}");
    assert!(
        lines.has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop"]),
        "{lines:?}"
    );
}

fn guest_run_records_launch_uid_and_undo_catches_guest_after_account_uid_change(has_record: bool) {
    // Additional finding at :750-751: guest_run records $RUN_DIR/qemu.uid. If
    // cashpilot-vm's UID changes while QEMU runs:
    // - with the record: QEMU is still classified as ours (0) and signalled/kept.
    // - without the record: differing unmapped UID is classified as unknown (2),
    // status reports unknown (never stopped), and Undo keeps the fence.
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
"#, STAND_IN_QEMU, r#"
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
"#].concat();
    let out = desktop(&body, &[if has_record { "yes" } else { "no" }])
        .ok()
        .split_lines();
    assert_eq!(out[0], "RECORDED=990", "{out:?}");
    let status = json(&out[2]);
    if has_record {
        assert_eq!(out[1], "PROC_RC=0", "{out:?}");
        assert_eq!(status["guest"], "running", "{status:?}");
    } else {
        assert_eq!(out[1], "PROC_RC=2", "{out:?}");
        assert_eq!(status["guest"], "unknown", "{status:?}");
    }
}

cases!(guest_run_records_launch_uid_and_undo_catches_guest_after_account_uid_change {
    has_record(true);
    not_has_record(false);
});

fn undo_gate_refuses_to_drop_fence_when_link_lock_lost_before_or_during_gate(when: &str) {
    // Undo's gate checks link_lock_held both before and after guest_qemu_pids /
    // link_cut:
    // - before-gate: lock lost before the gate short-circuits without calling
    // guest_qemu_pids or link_cut, and keeps the fence.
    // - during-gate: lock lost during guest_qemu_pids keeps the fence instead
    // of proceeding to host_rules_remove without the lock.
    let r = undo(r#"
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
"#).env("WHEN", when).done();
    let lines = &r.lines;
    assert!(lines.has("RC=1"), "{lines:?}");
    assert!(!lines.has("CALL host_rules_remove"), "{lines:?}");
    assert!(
        lines.has_all(&["HAVE wrapper", "HAVE bin", "HAVE desktop"]),
        "{lines:?}"
    );
    if when == "before-gate" {
        assert!(!lines.has("CALL gate-guest-qemu-pids"), "{lines:?}");
    } else {
        assert!(lines.has("CALL gate-guest-qemu-pids"), "{lines:?}");
    }
}

cases!(undo_gate_refuses_to_drop_fence_when_link_lock_lost_before_or_during_gate {
    before_gate("before-gate");
    during_gate("during-gate");
});

#[test]
fn undo_handles_guest_stop_indeterminate_status_and_reaches_fence_gate_and_json_report() {
    // Outside-diff Major (~5798): when pgrep returns 2 and /proc is unreadable,
    // guest_stop returns 2. Under set -e, Undo must capture guest_stop's status
    // and still reach the fence gate and emit its JSON report without claiming
    // the guest was removed or dropping the fence.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(out[0], "rc=1", "{out:?}");
    assert_eq!(out[1], "FENCE=kept", "{out:?}");
    let json_lines = out[2..]
        .iter()
        .filter(|ln| ln.starts_with("{"))
        .cloned()
        .collect::<Vec<_>>();
    assert!(!json_lines.is_empty(), "{out:?}");
    let payload = json(&json_lines[0]);
    assert!(!texts(&payload["removed"]).has("the guest"), "{payload:?}");
    assert!(
        texts(&payload["left"])
            .iter()
            .any(|item| item.contains("the guest")),
        "{payload:?}"
    );
}

#[test]
fn r10_1_start_refuses_while_undo_holds_install_lock() {
    // Start takes $RUN_DIR.install.lock shared and non-blocking as its first
    // lock, before creating RUN_DIR or taking start.lock. While Undo holds the
    // install lock exclusively, Start fails fast and changes nothing.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "start_rc=1",
            "MSG_OK=yes",
            "RUN_DIR_EXISTS=no",
            "STATE_STOPPED=yes",
            "SYSTEMCTL_CALLED=no",
            "STATUS_WRITTEN=no"
        ],
        "{out:?}"
    );
}

#[test]
fn r10_2_undo_refuses_while_start_holds_install_lock() {
    // While Start is running, it holds $RUN_DIR.install.lock shared for its
    // whole lifetime, so Desktop Undo (cmd_remove) refuses immediately and
    // leaves the installation untouched.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "p2",
            "rm_rc=1",
            "RM_MSG_OK=yes",
            "CONF_EXISTS=yes",
            "REMOVING_EXISTS=no",
            "STATE_EXISTS=yes",
            "RUN_DIR_EXISTS=yes",
            r#"REMOVE_JSON={"status":"prior"}"#,
            "start_rc=0",
            "INSTALL_LOCK_AFTER=free"
        ],
        "{out:?}"
    );
}

#[test]
fn r10_4_start_rollback_cannot_race_undo_because_undo_is_refused() {
    // Finding 4924344601 (Minor): a Start rollback can never restore Stop
    // markers after a Desktop Undo removed the installation, because Undo is
    // refused while Start holds $RUN_DIR.install.lock shared.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert_eq!(
        out,
        [
            "p2",
            "rm_rc=1",
            "UNDO_REFUSED=yes",
            "start_rc=1",
            "CONF_EXISTS=yes",
            "STATE_STOPPED=yes",
            "RUN_STOPPED=yes",
            "INSTALL_LOCK_AFTER=free"
        ],
        "{out:?}"
    );
}

#[test]
fn a_remove_that_leaves_a_guest_keeps_the_uid_its_qemu_launched_with() {
    // Without the record, and with the account gone, the next remove cannot
    // tell that the QEMU it finds is the guest's, and never stops it.
    let r = undo(
        &[
            DESKTOP_INSTALLED,
            r#"
mkdir -p "$RUN_DIR"; echo 4242 >"$RUN_DIR/qemu.uid"
echo 5151 >"$T/qpids"; guest_qemu_pids() { cat "$T/qpids"; }; guest_qemu_proc() { return 0; }
link_cut() { :; }
"#,
        ]
        .concat(),
    )
    .after(
        r#"
echo "UID1=$(cat "$RUN_DIR/qemu.uid" 2>/dev/null || echo lost)"
: >"$T/qpids"
rc=0; (cmd_remove --yes --json) >"$T/out2" 2>/dev/null || rc=$?
echo "RC2=$rc"; [ -e "$RUN_DIR" ] && echo RUN2=kept || echo RUN2=gone
"#,
    )
    .done();
    assert!(r.lines.has("RC=1"), "{r:?}");
    assert!(texts(&r.json["left"]).has("a running guest"), "{r:?}");
    assert!(r.lines.has("UID1=4242"), "{:?}", r.lines);
    assert!(r.lines.has_all(&["RC2=0", "RUN2=gone"]), "{:?}", r.lines);
}

fn undo_takes_or_names_an_entry_point_that_is_a_link_to_nothing(which: &str, denied: bool) {
    let r = undo(
        &[
            ENTRY_POINTS,
            &format!("rm -f \"${which}\"; ln -s \"$T/nowhere\" \"${which}\"\n"),
            &if denied {
                format!("touch \"$T/deny-{}\"\n", which.to_lowercase())
            } else {
                "".to_string()
            },
        ]
        .concat(),
    )
    .after(&format!(
        r#"[ -L "${which}" ] && echo LINK=there || echo LINK=gone"#
    ))
    .done();
    let name = which.to_lowercase();
    let left = texts(&r.json["left"])
        .iter()
        .map(|item| item.rparts_n("/", 1).last().unwrap().to_string())
        .collect::<Vec<_>>();
    let removed = texts(&r.json["removed"])
        .iter()
        .map(|item| item.rparts_n("/", 1).last().unwrap().to_string())
        .collect::<Vec<_>>();
    if denied {
        assert!(r.lines.has("RC=1"), "{r:?}");
        assert!(r.lines.has("LINK=there"), "{r:?}");
        assert!(left.has(&name), "{:?}", r.json);
        assert!(left.has("desktop"), "{:?}", r.json);
        assert!(!removed.has(&name), "{:?}", r.json);
    } else {
        assert!(r.lines.has("RC=0"), "{r:?}");
        assert!(r.lines.has("LINK=gone"), "{r:?}");
        assert!(left.is_empty(), "{:?}", r.json);
        assert!(removed.has(&name), "{:?}", r.json);
    }
}

cases!(undo_takes_or_names_an_entry_point_that_is_a_link_to_nothing {
    wrapper_not_denied("WRAPPER", false);
    bin_not_denied("BIN", false);
    wrapper_denied("WRAPPER", true);
    bin_denied("BIN", true);
});

#[test]
fn an_unraid_start_records_the_start_before_a_remove_may_run() {
    // A remove between the check and the record says down, and the record
    // would then say up again: the guard would start what was just removed.
    let body = r#"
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
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        ["record: held", "guard: free", "after: free", "up"]
    );
}

fn remove_takes_every_host_chain_out_of_both_backends(desktop: &str) {
    // Without the files that say it was Desktop mode, and with an iptables that
    // selects another backend now than it did at the install. The backend that
    // holds nothing of ours is not touched.
    let body = r#"
DESKTOP=$1; has() { case "$1" in iptables-*) return 0 ;; esac; return 1; }
iptables-legacy-save() { echo ":CPVM-FWD - [0:0]"; }; iptables-nft-save() { echo ":DOCKER - [0:0]"; }
call() { case "$*" in *" -D "*) return 1 ;; *" -X "*) echo "$*" ;; esac; }
iptables() { call iptables "$@"; }; iptables-legacy() { call iptables-legacy "$@"; }; iptables-nft() { call iptables-nft "$@"; }
host_rules_remove || true
"#;
    let out = super::lab::desktop(body, &[desktop]).ok().split_lines();
    for backend in ["iptables", "iptables-legacy"] {
        for table in ["mangle", "filter"] {
            assert!(
                out.has(&format!("{backend} -w 10 -t {table} -X CPVM-FWD")),
                "{out:?}"
            );
        }
    }
    assert!(
        out.iter()
            .filter(|ln| ln.contains("nft"))
            .cloned()
            .collect::<Vec<_>>()
            .is_empty(),
        "{out:?}"
    );
}

cases!(remove_takes_every_host_chain_out_of_both_backends {
    desktop_1("1");
    desktop_0("0");
});

#[test]
fn a_halt_marker_that_cannot_be_deleted_neither_skips_a_stop_nor_undoes_it() {
    let body = [
        FAILING,
        r#"
block "$RUN_DIR/halted"; guest_stop() { echo guest_stop >>"$T/calls"; }
( main stop ) 2>/dev/null; cat "$T/tap" "$T/calls"; : >"$T/calls"
link_lock; legacy_adopt || echo refused; cat "$T/calls"
"#,
    ]
    .concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "down",
            "systemctl stop cashpilot-vm.service",
            "guest_stop",
            "refused"
        ],
        "{out:?}"
    );
}

fn a_network_cut_that_cannot_be_counted_is_not_undone_by_a_pass(case: &str) {
    // The guest is stopped, and the pass is refused too: the network it checked, or
    // the watcher's event count, no longer match.
    let body = [&untold(), r#"
DESKTOP=1; echo "ab 1" >"$RUN_DIR/net.events"; cuts_note; PASS_INPUTS=A; PASS_EVENTS="ab 1"; link_lock
case "$1" in
  netwatch-stop) ( LINK_LOCKED=0; exec 8>&-; CUTTING=1; main netwatch-stop ) ;;
  *) echo "ab 2" >"$RUN_DIR/net.events"; echo B >"$T/net"
    ( LINK_LOCKED=0; exec 8>&-; CUTTING=1; main net-changed ) >/dev/null 2>&1 || true
    if [ "$1" = net-changed ]; then echo "ab 1" >"$RUN_DIR/net.events"; else echo A >"$T/net"; fi ;;
esac
echo "$(cat "$T/tap" "$T/calls" | grep -v systemctl | tr '\n' ' ')$(cuts_current && echo unseen || echo seen)"; rc=0; guard_raise || rc=$?; echo "$rc $(cat "$T/tap")"
"#].concat();
    assert_eq!(
        desktop(&body, &[case]).ok().split_lines(),
        ["down killed unseen", "2 down"]
    );
}

cases!(a_network_cut_that_cannot_be_counted_is_not_undone_by_a_pass {
    net_changed("net-changed");
    net_changed_and_back("net-changed-and-back");
    netwatch_stop("netwatch-stop");
});
