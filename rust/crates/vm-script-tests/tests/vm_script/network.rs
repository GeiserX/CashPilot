//! The namespace, its links, the lookup of the public IP, and the watcher of network changes.

use super::lab::*;
use super::stubs::*;
use regex::Regex;
use serde_json::json;
use std::net::Ipv4Addr;

/// The host's network as files under $T, so a test can change one fact.
const NET_FILES: &str = r#"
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
"#;

/// A host's links as files: $T/host/<name> and $T/ns/<name> hold
/// "<kind> <peer> <alias>", "-" for none, and `ip -o -d link show` prints
/// them as iproute2 does (the peer after @, the alias last).
const LINKS: &str = r#"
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
"#;

fn net_up_lets_the_guest_start_cut_off_when_the_first_pass_fails(first_pass: i64, rc: i64) {
    // A failed public-IP lookup at boot must not fail net-up: the namespace
    // is set up, the guest starts cut off, and the guard connects it later. guest_run keeps an
    // unchecked tap down, and the guard connects it later.
    let out = run(
        r#"
FIRST=$1
need_root() { :; }; load_conf() { :; }; RUN_DIR=$(mktemp -d); net_up() { echo net_up; }
guard_pass() { return "$FIRST"; }
# Not in an && list: that would turn errexit off, as it is not when systemd runs it.
set +e; (set -e; main net-up) 2>/dev/null; echo "RC=$?"
"#,
        &[&first_pass.to_string()],
    );
    assert_eq!(out.words(), lines!["net_up", format!("RC={rc}")]);
}

cases!(net_up_lets_the_guest_start_cut_off_when_the_first_pass_fails {
    first_pass_0_rc_0(0, 0);
    first_pass_1_rc_0(1, 0);
});

#[test]
fn net_up_still_fails_when_the_namespace_cannot_be_made() {
    let out = run(
        r#"
need_root() { :; }; load_conf() { :; }; RUN_DIR=$(mktemp -d); net_up() { return 1; }; guard_pass() { :; }
set +e; (set -e; main net-up) 2>/dev/null; echo "RC=$?"
"#,
        &[],
    );
    assert_eq!(out.trim(), "RC=1");
}

fn net_up_fails_when_any_step_fails_and_the_guard_then_stops(step: &str) {
    // The guard calls net_up with errexit off, so the last command's status is
    // not enough: a missing tap gateway must not become the golden copy.
    let out = run(
        r#"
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
"#,
        &[step],
    );
    if step == "none" {
        // the stubbed fence does not read back
        assert_eq!(out.words()[..2], ["NET=0", "PASS=1"]);
        assert!(out.words().has("apply"));
    } else {
        assert_eq!(out.words(), ["NET=1", "PASS=1", "link_cut"]);
    }
}

cases!(net_up_fails_when_any_step_fails_and_the_guard_then_stops {
    tap_gateway("tap-gateway");
    veth("veth");
    none("none");
});

#[test]
fn a_tap_without_its_gateway_address_is_not_ready() {
    let out = run(
        r#"
ns_exists() { :; }
nsx() { [ "$1 $2 $3" = "ip -4 -o" ] && printf '%s
' "$ADDR"; }
ADDR="4: cpvm-tap    inet 10.213.0.1/30 scope global cpvm-tap\       valid_lft forever"; ns_ready && echo yes || echo no
ADDR=""; ns_ready && echo yes || echo no
ADDR="4: cpvm-tap    inet 10.213.0.13/30 scope global cpvm-tap"; ns_ready && echo yes || echo no
"#,
        &[],
    );
    assert_eq!(out.words(), ["yes", "no", "no"]);
}

fn real_guest_stop_skips_watcher_and_stops_stand_in_qemu(kind: &str) {
    // Exercise the real guest_stop / guest_pid path (not _REMOVE_STUBS's
    // stubs). A watcher whose PID is in qemu.pid must neither be waited on nor
    // signalled, and stays alive. A real stand-in QEMU must still be stopped.
    let body = [r#"trap 'for q in $(cat "$T/stand-ins" 2>/dev/null); do builtin kill -9 "$q" 2>/dev/null || true; done; rm -rf "$T"' EXIT
call() { echo "$*" >>"$T/calls"; }
eval "guard_$(declare -f kill)"
kill() { call "kill $*"; guard_kill "$@"; }
guest_ssh() { call "guest_ssh $*"; return 1; }
sleep() { call "sleep $*"; command sleep 0.01; }
"#, STAND_IN_QEMU, if kind == "watcher" { "P=$(watcher); echo \"$P\" >\"$RUN_DIR/qemu.pid\"\n" } else { "P=$(stand_in); echo \"$P\" >\"$RUN_DIR/qemu.pid\"\n" }, r#"echo "TARGET=$P"
guest_stop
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
    if kind == "watcher" {
        assert!(lines.has("ALIVE=yes"), "{lines:?}");
        assert!(!calls.iter().any(|c| c.starts_with("kill ")), "{calls:?}");
        assert!(!calls.iter().any(|c| c.starts_with("sleep ")), "{calls:?}");
        assert!(
            !calls.iter().any(|c| c.starts_with("guest_ssh ")),
            "{calls:?}"
        );
    } else {
        assert!(lines.has("ALIVE=no"), "{lines:?}");
        assert!(calls.iter().any(|c| *c == format!("kill {p}")), "{calls:?}");
    }
}

cases!(real_guest_stop_skips_watcher_and_stops_stand_in_qemu {
    watcher("watcher");
    qemu("qemu");
});

fn an_egress_lookup_that_curl_cut_short_is_not_taken(first: &str) {
    // curl got part of the body and then failed (exit 18, or 28 at --max-time):
    // 81.40.123.45 arrives as 81.40.123.4, still a valid public IPv4, and the
    // fence would drop that one instead of the home's own. A failed curl is
    // no answer: the next service is asked. The control: a whole answer.
    let out = run(
        &[
            "T=$(mktemp -d)\n",
            NET_FILES,
            r#"
FIRST=$1; getent() { :; }
nsx() {
  [ "$1" = curl ] || return 0
  case "${*: -1}" in
    "${EGRESS_URLS[0]}") printf '81.40.123.4'; [ "$FIRST" = whole ] || return 18 ;;
    *) echo 81.40.123.45 ;;
  esac
}
orig_egress_ip
"#,
        ]
        .concat(),
        &[first],
    );
    assert_eq!(
        out.trim(),
        if first == "whole" {
            "81.40.123.4"
        } else {
            "81.40.123.45"
        }
    );
}

cases!(an_egress_lookup_that_curl_cut_short_is_not_taken {
    cut_short("cut-short");
    whole("whole");
});

#[test]
fn the_egress_lookup_runs_in_the_namespace_and_its_cache_follows_the_network() {
    let out = run(
        &[
            "T=$(mktemp -d)\n",
            NET_FILES,
            r#"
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
"#,
        ]
        .concat(),
        &[],
    );
    let lines = out.split_lines();
    // The same inputs within two minutes use the cache: the control.
    assert_eq!(
        lines[..6],
        ["first=1", "same=1", "route=2", "rule=3", "addr=4", "veth=4"]
    );
    // From the namespace, past any proxy, with the name the host resolved.
    assert_eq!(
        lines[6],
        "nsx curl -q -4 -fsS --noproxy * --max-time 5 --resolve api.ipify.org:443:203.0.113.80 https://api.ipify.org"
    );
    assert_eq!(lines[7], "0");
}

#[test]
fn a_desktop_egress_lookup_that_works_is_dated_on_the_boot_clock() {
    let body = [
        NET_FILES,
        r#"
getent() { :; }; nsx() { echo 198.51.100.7; }
egress_ip >/dev/null; cat "$RUN_DIR/internet_ok_up"
"#,
    ]
    .concat();
    let out = desktop(&body, &[]).ok().trim().to_string();
    assert!(full_match(r"\d+(\.\d+)?", &out), "{out:?}");
}

fn net_changed_cuts_the_guest_and_moves_gen_only_when_the_path_inputs_change(change: &str) {
    let body = [
        NET_FILES,
        r#"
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
jq -er '.[0].reason' "$RUN_DIR/cuts.json"
# The next line from the monitor with no further change does nothing.
: >"$CALLS"; cmd_net_changed; echo "again=$(wc -l <"$CALLS") gen=$(gen_read)"
"#,
    ]
    .concat();
    // The cut, published as it is made, then net-changed's own reason.
    assert_eq!(
        desktop(&body, &[change]).ok().split_lines(),
        [
            "same=0 gen=0",
            "link_cut",
            "write_status gen=1",
            "write_status gen=1",
            "systemctl start --no-block cashpilot-vm-guard.service",
            "failed|the network changed; the guard checks the new network|",
            "the network changed",
            "again=0 gen=1"
        ]
    );
}

cases!(net_changed_cuts_the_guest_and_moves_gen_only_when_the_path_inputs_change {
    route("route");
    rule("rule");
    addr("addr");
});

fn net_changed_saves_the_new_path_inputs_only_after_a_proven_cut(cut: &str) {
    // netwatch sees a new network with the guest connected, and its cut fails,
    // or the run dies before the cut is done. path.inputs must still name the
    // old network, so the next guard pass sees the change and cuts. With the
    // new inputs saved first, that pass finds them matching, and a path change
    // that leaves the rendered rules and the fingerprint as they were keeps
    // the guest up on the new network.
    let body = [
        GUARD_DESKTOP,
        r#"
CUT=$1; touch "$T/up"; systemctl() { :; }
echo old >"$T/net"; path_inputs() { cat "$T/net"; }; path_inputs >"$RUN_DIR/path.inputs"
echo new >"$T/net"
eval "good_$(declare -f link_cut)"
if [ "$CUT" = fails ]; then link_cut() { return 1; }; else link_cut() { exit 9; }; fi
( cmd_net_changed ) >/dev/null 2>&1 || true
echo "saved=$(cat "$RUN_DIR/path.inputs")"
eval "$(declare -f good_link_cut | sed '1s/^good_//')"
: >"$CALLS"; rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"
"#,
    ]
    .concat();
    assert_eq!(
        desktop(&body, &[cut]).ok().split_lines(),
        ["saved=old", "rc=0", "cut", "connect"]
    );
}

cases!(net_changed_saves_the_new_path_inputs_only_after_a_proven_cut {
    fails("fails");
    dies("dies");
});

#[test]
fn a_network_change_just_before_the_guard_reads_it_still_cuts_and_moves_gen() {
    // The change lands before the pass reads the path inputs, and netwatch's
    // net-changed (0.3 s later) runs after the pass saved them, so it finds
    // nothing to do. The pass itself must cut before its render (the egress
    // lookup) and move gen, or the guest stays up on the new network and an
    // old proof stays current.
    let body = [GUARD_DESKTOP, r#"
touch "$T/up"; systemctl() { :; }
echo old >"$T/net"; path_inputs() { cat "$T/net"; }; path_inputs >"$RUN_DIR/path.inputs"
guest_in_ns() { echo new >"$T/net"; }
render_ns_rules() { echo "render tap=$(tap_state)" >>"$CALLS"; cmd_net_changed >/dev/null; echo rules; }
rc=0; guard_pass || rc=$?; echo "rc=$rc gen=$(gen_read)"; cat "$CALLS"
"#].concat();
    // gen moves twice: at the cut, and at the raise that follows a cut.
    assert_eq!(
        desktop(&body, &[]).ok().split_lines(),
        ["rc=0 gen=2", "cut", "render tap=down", "connect"]
    );
}

fn a_guest_in_another_namespace_is_not_cut_by_its_tap(qemu_ns: &str, stopped: bool) {
    // The handle was deleted and made again while QEMU kept the old
    // namespace: the new tap reads down, but the guest is still connected.
    let out = run(
        r#"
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
"#,
        &[qemu_ns],
    );
    assert_eq!(
        out.words(),
        ["rc=0", if stopped { "STOPPED" } else { "RUNNING" }]
    );
}

cases!(a_guest_in_another_namespace_is_not_cut_by_its_tap {
    qemu_ns_4026532111_not_stopped("4026532111", false);
    qemu_ns_4026532222_stopped("4026532222", true);
});

fn a_tap_read_in_a_namespace_net_up_did_not_record_is_no_cut(handle: &str) {
    // net_up made the namespace again and failed before it wrote ns.inode:
    // QEMU and ns.inode still name the old namespace, the tap read is of the
    // new one. Or the handle cannot be read. Either way the down tap proves
    // nothing about the guest, so it is stopped.
    let out = run(
        r#"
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
"#,
        &[handle],
    );
    assert_eq!(out.words(), ["rc=0", "STOPPED"]);
}

cases!(a_tap_read_in_a_namespace_net_up_did_not_record_is_no_cut {
    handle_4026532222("4026532222");
    handle_empty("");
});

fn net_up_lowers_the_tap_before_any_wait_and_a_failure_leaves_it_down(case: &str) {
    // net_up is a cut. It may wait 30 s for the fence lock, and the net-up
    // command 80 s for the guard lock before that: a tap that is up goes
    // down before either wait, and stays down when a step fails.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    let want = match case {
        "net_up" => lines!["wait 30 on fd 8, tap down", "rc=0 tap down"],
        "net-up-command" => lines![
            "wait 80 on fd 9, tap down",
            "wait 30 on fd 8, tap down",
            "rc=0 tap down"
        ],
        "net_up-fails" => lines!["wait 30 on fd 8, tap down", "rc=1 tap down"],
        _ => unreachable!(),
    };
    // The count of the cuts has a short lock of its own (2 s), after the tap is down.
    assert!(
        out.iter()
            .filter(|ln| ln.starts_with("wait 2 "))
            .all(|ln| ln == "wait 2 on fd 10, tap down")
    );
    assert_eq!(
        out.iter()
            .filter(|ln| !ln.starts_with("wait 2 "))
            .cloned()
            .collect::<Vec<_>>(),
        want,
        "{out:?}"
    );
}

cases!(net_up_lowers_the_tap_before_any_wait_and_a_failure_leaves_it_down {
    net_up("net_up");
    net_up_command("net-up-command");
    net_up_fails("net_up-fails");
});

#[test]
fn net_up_records_the_namespace_it_set_up_and_fails_without_it() {
    let out = run(
        r#"
ns_exists() { :; }; sysctl() { :; }; ip() { [ "$*" != "link show cpvm-ns" ]; }; nsx() { :; }; host_rules_ensure() { :; }
RUN_DIR=$(mktemp -d)/run
ns_inode() { echo 4026532111; }; net_up && cat "$RUN_DIR/ns.inode"
ns_inode() { return 1; }; net_up && echo NET=0 || echo NET=1
"#,
        &[],
    );
    assert_eq!(out.words(), ["4026532111", "NET=1"]);
}

#[test]
fn a_network_change_after_the_raise_is_caught_before_the_pass_says_ok() {
    let body = [
        GUARD_DESKTOP,
        r#"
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
"#,
    ]
    .concat();
    // The first pass ends with no ok, and the second one, on the new gen, says it.
    assert_eq!(
        desktop(&body, &[]).ok().split_lines(),
        [
            "rc=0",
            "checks gen=0",
            "net-changed",
            "checks gen=1",
            "state ok"
        ]
    );
}

fn a_network_change_that_moves_no_gen_is_caught_before_the_pass_says_ok(case: &str) {
    // Neither moves gen, so the end check must read the network itself.
    // cut-after-the-raise: net-changed found the lock busy after the pass
    // raised the link, lowered the tap without it and left gen and
    // path.inputs alone; an ok then leaves the guest offline until the next
    // timer pass. change-before-the-connect: the network changed between the
    // raise's own look and the connect, and net-changed never got the lock;
    // an ok then leaves the tap up on a fence made for the old network; the
    // raise's second look, before it lets the lock go, takes it down at once.
    let body = [GUARD_DESKTOP, r#"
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
"#].concat();
    let out = desktop(&body, &[case]).ok().split_lines();
    let first = if case == "cut-after-the-raise" {
        lines!["lockless cut", "cut"]
    } else {
        lines!["cut", "cut"]
    };
    // The pass's own cut reaches the state at once.
    assert_eq!(
        out,
        [
            lines!["rc=0", "connect"],
            first,
            lines!["state failed", "connect", "state ok", "UP", "checked B"]
        ]
        .concat(),
        "{out:?}"
    );
}

cases!(a_network_change_that_moves_no_gen_is_caught_before_the_pass_says_ok {
    cut_after_the_raise("cut-after-the-raise");
    change_before_the_connect("change-before-the-connect");
});

#[test]
fn the_netwatch_unit_checks_a_burst_of_changes_at_once() {
    let body = r#"
load_conf() { :; }; systemctl() { :; }
ip() { echo "ip $*" >"$T/args"; printf '%s\n' "10.0.0.0/8 dev tun0" "Deleted 10.0.0.0/8 dev tun0" "192.0.2.7 dev eth0"; }
cmd_net_changed() { echo checked >>"$T/checks"; }
cmd_netwatch; cat "$T/args"; wc -l <"$T/checks"
"#;
    // At the first event, and again for what came after it.
    let [args, checks] = take(desktop(body, &[]).ok().parts("\n")[..2].to_vec());
    assert_eq!(
        args, "ip -4 monitor route address rule link",
        "{:?} {:?}",
        args, checks
    );
    assert!(
        1 <= int(&checks) && int(&checks) <= 3,
        "{:?} {:?}",
        args,
        checks
    );
}

#[test]
fn netwatch_counts_every_event_and_checks_during_a_burst_that_never_pauses() {
    // The check must run while events keep coming, and every event moves the
    // count a guard pass notes.
    let body = r#"
load_conf() { :; }; systemctl() { :; }
ip() { local i; for i in $(seq 1 40); do echo "192.0.2.$i dev eth0"; sleep 0.05; done; }
cmd_net_changed() { net_events_read | cut -d' ' -f2 >>"$T/checks"; }
cmd_netwatch; tr '\n' ' ' <"$T/checks"; echo; net_events_read | cut -d' ' -f2
"#;
    let [checks, total] = take(desktop(body, &[]).ok().split_lines());
    let seen = checks.words().iter().map(|n| int(n)).collect::<Vec<_>>();
    assert!(seen.len() >= 4, "{:?} {:?}", seen, total);
    assert!(seen.is_sorted(), "{:?} {:?}", seen, total);
    assert_eq!(seen[seen.len() - 1], 40, "{:?} {:?}", seen, total);
    assert_eq!(total, "40", "{:?} {:?}", seen, total);
}

fn every_cut_and_repair_is_recorded_for_the_page(desktop_mode: bool) {
    let body = [GUARD_DESKTOP, r#"
DESKTOP=$1; net_up() { :; }; touch "$T/up"
ns_fingerprint() { if [ -e "$T/drift" ]; then echo drift; else echo g; fi; }
apply_ns_rules() { rm -f "$T/drift"; }
for i in 1 2 3 4 5 6 7; do touch "$T/drift"; guard_pass; done
if [ -f "$RUN_DIR/cuts.json" ]; then cat "$RUN_DIR/cuts.json" "$RUN_DIR/last_cut.json"; else echo NO-CUTS; fi
echo "gen=$(gen_read)"
"#].concat();
    let out = desktop(&body, &[if desktop_mode { "1" } else { "0" }])
        .ok()
        .split_lines();
    if !desktop_mode {
        assert_eq!(out, ["NO-CUTS", "gen=0"]);
        return;
    }
    let (cuts, last) = (json(&out[0]), json(&out[1]));
    let cuts = items(&cuts);
    assert_eq!(cuts.len(), 5);
    assert_eq!(last, cuts[4]);
    for cut in cuts {
        let reason = cut["reason"].as_str().unwrap();
        assert!(
            reason.starts_with("drift; the fence was written back"),
            "{reason}"
        );
        assert!(cut["at"].is_i64(), "{cut}");
    }
    assert_eq!(out[2], "gen=7");
}

cases!(every_cut_and_repair_is_recorded_for_the_page {
    desktop(true);
    server(false);
});

fn the_status_carries_the_guests_own_internet_check(works: bool) {
    let body = r#"
WORKS=$1; echo yes >"$STATE/provisioned"; tap_up() { :; }; mkdir -p "$DESKTOP_DIR"
guest_ssh() { echo "$*" >"$T/ssh"; [ "$WORKS" = yes ]; }
tap_state() { echo up; }; guest_pid() { echo 1; }; guest_path() { echo "eth0 192.168.1.1"; }; host_addrs() { :; }; ip() { :; }
guard_guest_internet; write_status; cat "$T/ssh"
jq -er '.guest_internet_up | tostring' "$STATUS_DIR/status.json"
"#;
    let out = desktop(body, &[if works { "yes" } else { "no" }])
        .ok()
        .split_lines();
    assert_eq!(
        out[0],
        "curl -q -fsS --max-time 5 -o /dev/null https://deb.debian.org/"
    );
    if works {
        assert!(full_match(r"\d+(\.\d+)?", &out[1]), "{out:?}");
    } else {
        assert_eq!(out[1], "null");
    }
}

cases!(the_status_carries_the_guests_own_internet_check {
    works(true);
    not_works(false);
});

#[test]
fn a_network_change_right_after_the_pass_runs_it_again() {
    // net-changed starts the guard, but a guard that runs already queues
    // nothing: the pass itself looks at gen once more as it ends.
    let body = [
        GUARD_DESKTOP,
        r#"
touch "$T/up"; path_inputs() { echo same; }
write_guard_state() { echo "state $1" >>"$CALLS"; }
write_status() { [ -e "$T/once" ] || { touch "$T/once"; gen_bump; }; }
guard_pass; cat "$CALLS"
"#,
    ]
    .concat();
    assert_eq!(
        desktop(&body, &[]).ok().split_lines(),
        ["state ok", "state ok"]
    );
}

#[test]
fn netwatch_counts_events_while_net_changed_waits() {
    // net-changed can wait for the fence lock. The events that come during
    // that wait must be counted when they come, not after it.
    let body = r#"
load_conf() { :; }; systemctl() { :; }
ip() { local i; for i in 1 2 3 4; do echo "192.0.2.$i dev eth0"; sleep 0.5; done; }
cmd_net_changed() { [ -e "$T/once" ] && return 0; touch "$T/once"; sleep 2; net_events_read | cut -d' ' -f2; }
cmd_netwatch
"#;
    assert_eq!(desktop(body, &[]).ok().words(), ["4"]);
}

#[test]
fn each_netwatch_run_publishes_a_count_of_its_own_and_starts_a_pass() {
    let body = r#"
load_conf() { :; }; systemctl() { echo "systemctl $*" >>"$T/calls"; }; ip() { :; }
cmd_netwatch; a=$(net_events_read); cmd_netwatch; b=$(net_events_read)
[ "${a##* }" = 0 ] && [ "${b##* }" = 0 ] && [ "${a% *}" != "${b% *}" ] && echo FRESH
sort -u "$T/calls"
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        [
            "FRESH",
            "systemctl start --no-block cashpilot-vm-guard.service"
        ]
    );
}

#[test]
fn a_count_netwatch_cannot_write_is_taken_away_and_the_link_set_down() {
    // A count left as it was would read as a quiet network. The run ends at
    // once, so systemd starts one with a new identity: a monitor that stays
    // quiet after the failed write must not keep it alive.
    let body = r#"
load_conf() { :; }; systemctl() { :; }; warn() { :; }
nsx() { echo "nsx $*" >>"$T/calls"; }
mkdir -p "$T/bin"; printf '#!/bin/sh\necho "192.0.2.1 dev eth0"\nsleep 30\n' >"$T/bin/ip"; command chmod +x "$T/bin/ip"; PATH=$T/bin:$PATH
cmd_net_changed() { :; }
mv() { if [ -e "$T/published" ]; then return 1; fi; touch "$T/published"; command mv "$@"; }
t0=$SECONDS; rc=0; cmd_netwatch || rc=$?
echo "rc=$rc count=[$(net_events_read)] quick=$([ $((SECONDS - t0)) -lt 10 ] && echo yes || echo no)"; cat "$T/calls"
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(
        out,
        ["rc=1 count=[] quick=yes", "nsx ip link set cpvm-tap down"],
        "{out:?}"
    );
}

#[test]
fn no_pass_connects_the_guest_while_no_netwatch_counts_events() {
    // Without a count, a change of network that came and went during the
    // render would go unseen: the guest stays cut off and the page says why.
    let body = [
        GUARD_DESKTOP,
        r#"
touch "$T/up"; rm -f "$RUN_DIR/net.events"; path_inputs() { echo p; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"; sed -n 2p "$RUN_DIR/guard.state"
"#,
    ]
    .concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(out[..2], ["rc=1", "cut"], "{out:?}");
    assert!(
        out[out.len() - 1].starts_with("the network watcher is not running"),
        "{out:?}"
    );
}

#[test]
fn an_egress_lookup_made_while_the_network_changed_is_not_reused() {
    // The lookup goes out on a network that comes and goes during it: its
    // answer is cached under the inputs read before it, so the event count it
    // noted must keep the next render from taking it.
    let out = run(
        &[
            "T=$(mktemp -d)\n",
            NET_FILES,
            r#"
getent() { :; }; mkdir -p "$RUN_DIR"; echo "ab 0" >"$RUN_DIR/net.events"
nsx() {
  [ "$1" = curl ] || return 0
  echo lookup >>"$T/lookups"
  [ -e "$T/flapped" ] || { touch "$T/flapped"; echo "ab 1" >"$RUN_DIR/net.events"; }
  echo 198.51.100.9
}
for i in 1 2 3; do orig_egress_ip >/dev/null; done; wc -l <"$T/lookups"
"#,
        ]
        .concat(),
        &[],
    );
    // The first lookup saw an event, so the second is made again; the third reuses it.
    assert_eq!(out.words(), ["2"]);
}

fn a_watcher_that_stops_takes_its_count_away_and_cuts_the_guest(tap: &str) {
    // Until a new run counts, a change of network would go unseen.
    let body = r#"
need_root() { :; }; load_conf() { :; }; tap_state() { echo down; }; nsx() { echo "nsx $*"; }; record_cut() { echo "record_cut $1"; }
guest_in_ns() { :; }; log() { :; }; [ "$1" = down ] || echo ok >"$RUN_DIR/guard.state"
( main netwatch-stop ); echo "count=[$(net_events_read)]"
"#;
    let out = desktop(body, &[tap]).ok().split_lines();
    // Lowered at once, and again when no raise can be under way any more.
    let want = [
        vec!["nsx ip link set cpvm-tap down".to_string(); 2],
        if tap == "up" {
            lines!["record_cut the network watcher stopped"]
        } else {
            Vec::<String>::new()
        },
    ]
    .concat();
    assert_eq!(out, [want, lines!["count=[]"]].concat(), "{out:?}");
}

cases!(a_watcher_that_stops_takes_its_count_away_and_cuts_the_guest {
    up("up");
    down("down");
});

fn a_marked_pair_is_made_again_and_a_new_pair_is_never_left_half_made(heal: bool) {
    // The namespace's end is made in the namespace, so no move into it can
    // fail half way. A pair whose namespace end is still in the host's
    // namespace and carries the guest's alias (heal) is made again; a new
    // pair whose alias cannot be set goes at once, or the next pass would
    // skip it and never prove it ours. An older script's pair has no alias:
    // test_an_older_scripts_unmarked_pair_goes_by_the_documented_step.
    let out = run(
        r#"
HEAL=$1; CALLS=$(mktemp); T=$(mktemp -d); [ "$HEAL" = yes ] && touch "$T/cpvm-host" "$T/cpvm-ns"
ns_exists() { :; }; sysctl() { :; }; nsx() { :; }; warn() { :; }; host_rules_ensure() { :; }; ns_inode() { echo 1; }
ip() {
  echo "ip $*" >>"$CALLS"
  case "$*" in
    "link show "*) [ -e "$T/$3" ] ;;
    "-o -d link show dev cpvm-ns") [ -e "$T/cpvm-ns" ] && echo '6: cpvm-ns@cpvm-host: <BROADCAST> mtu 1500\    link/ether aa:bb:cc:dd:ee:ff \    veth addrgenmode eui64 \    alias cashpilot-vm' ;;
    "link add cpvm-host type veth peer name cpvm-ns netns cashpilot-vm") touch "$T/cpvm-host" ;;
    "link set dev cpvm-host alias cashpilot-vm") [ "$HEAL" = yes ] ;;
    "link del "*) rm -f "$T/cpvm-host" "$T/cpvm-ns" ;;
    *) return 0 ;;
  esac
}
net_up_steps && echo STEPS=0 || echo STEPS=1
ls "$T"; grep -E '^ip link (add|del|set cpvm-ns)' "$CALLS"
"#,
        &[if heal { "yes" } else { "no" }],
    );
    if heal {
        assert_eq!(
            out.split_lines(),
            [
                "STEPS=0",
                "cpvm-host",
                "ip link del cpvm-ns",
                "ip link add cpvm-host type veth peer name cpvm-ns netns cashpilot-vm"
            ]
        );
    } else {
        assert_eq!(
            out.split_lines(),
            [
                "STEPS=1",
                "ip link add cpvm-host type veth peer name cpvm-ns netns cashpilot-vm",
                "ip link del cpvm-host"
            ]
        );
    }
}

cases!(a_marked_pair_is_made_again_and_a_new_pair_is_never_left_half_made {
    not_heal(false);
    heal(true);
});

#[test]
fn the_guards_ok_goes_out_with_the_network_its_pass_checked() {
    // A host address that changes during or after a pass, before net-changed
    // moves gen, must not reach status.json beside that pass's ok: Desktop's
    // PathMatches would take the old ok as one for the new network.
    let body = ["\neval \"real_$(declare -f write_status)\"\n", GUARD_DESKTOP, r#"
mkdir -p "$DESKTOP_DIR"; touch "$T/up"; path_inputs() { echo same; }; echo 192.168.1.10 >"$T/addrs"
host_addrs() { cat "$T/addrs"; }; guest_path() { echo "eth0 192.168.1.1"; }; ip() { echo "default via 192.168.1.1 dev eth0"; }
# The change lands during the pass, after its look at the network.
render_ns_rules() { echo 192.168.1.77 >"$T/addrs"; echo rules; }
write_status() { real_write_status; addrs >>"$T/seen"; }
addrs() { jq -er '[.guard.state] + .path.addrs | join(" ")' "$STATUS_DIR/status.json"; }
guard_pass
real_write_status; addrs >>"$T/seen"
cat "$T/seen"
# A guard.state an older script wrote has no path: no ok, and it matches no network.
printf 'ok\nmatch\n100\n' >"$RUN_DIR/guard.state"; real_write_status; addrs
"#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert!(!out[..out.len() - 1].is_empty(), "{out:?}");
    assert_eq!(
        set_of(&out[..out.len() - 1]),
        set_of(&["ok 192.168.1.10"]),
        "{out:?}"
    );
    assert_eq!(out[out.len() - 1], "failed none");
}

#[test]
fn a_guest_whose_net_unit_failed_at_boot_starts_once_the_network_is_repaired() {
    // At boot the net unit fails (the namespace cannot be set up yet). The
    // guest's unit must still try: its gate fails while the namespace is
    // missing, systemd tries again, and once the network is repaired the
    // guest starts by itself, with no start from anyone.
    let body = [
        LIFE,
        SYSTEMD,
        r#"
touch "$T/net-broken"
sd_boot
echo "boot running=$(running) state=$(unit_state)"
for _ in 1 2 3 4 5 6 7; do sd_tick; done
echo "broken running=$(running)"
rm -f "$T/net-broken"; "$BIN" guard >/dev/null 2>&1 || true
sd_tick
echo "repaired running=$(running) state=$(unit_state)"
for p in $(cat "$T/qemus" 2>/dev/null); do kill -9 "$p" 2>/dev/null || true; done
"#,
    ]
    .concat();
    let out = desktop(&body, &[&script_path()]).ok().split_lines();
    assert_eq!(
        out,
        [
            "boot running=0 state=auto-restart",
            "broken running=0",
            "repaired running=1 state=active"
        ],
        "{out:?}"
    );
}

fn net_down_drops_an_older_scripts_halt_marker_after_its_cut(cut: &str, want: &str) {
    // The script was copied over an older one whose guard had halted the
    // guest, and the net unit stops. The next guard pass would start the
    // guest's unit, which brings the net unit back up. A cut that worked
    // drops the marker under its lock; a failed cut leaves it.
    let body = r#"
CUT=$1; DESKTOP=0; is_unraid() { return 1; }; need_root() { :; }; load_conf() { :; }; log() { echo "$*" >>"$T/log"; }
link_cut() { [ "$CUT" = ok ] || return 1; LINK_LOCKED=1; }
rm() { [ "$*" != "-f $RUN_DIR/halted" ] || echo "$LINK_LOCKED" >"$T/locked"; command rm "$@"; }
touch "$RUN_DIR/halted"
rc=0; (main net-down) || rc=$?
echo "rc=$rc marker=$([ -e "$RUN_DIR/halted" ] && echo yes || echo no) locked-at-rm=$(cat "$T/locked" 2>/dev/null) logged=$(grep -q "its marker is gone and the guest's link is cut, so no guard pass starts the guest's unit; to keep a guest that still runs down, run: cashpilot-vm stop" "$T/log" 2>/dev/null && echo yes || echo no) promised=$(grep -qi "stays down" "$T/log" 2>/dev/null && echo yes || echo no)"
"#;
    assert_eq!(desktop(body, &[cut]).ok().split_lines(), [want]);
}

cases!(net_down_drops_an_older_scripts_halt_marker_after_its_cut {
    ok_rc_0_marker_no_locked_at_rm_1("ok", "rc=0 marker=no locked-at-rm=1 logged=yes promised=no");
    fails_rc_1_marker_yes_locked_at_rm_logged("fails", "rc=1 marker=yes locked-at-rm= logged=no promised=no");
});

#[test]
fn a_server_start_goes_on_when_the_net_unit_fails() {
    // The guest's unit sets the namespace up itself and retries, so a net
    // unit that fails must not keep the guard's timer and the guest's unit
    // from starting.
    let body = r#"
DESKTOP=0; is_unraid() { return 1; }; warn() { :; }
systemctl() { echo "systemctl $*" >>"$T/calls"; [ "$*" != "start cashpilot-vm-net.service" ]; }
set +e; (set -e; svc_start); echo "rc=$?"; set -e; cat "$T/calls"
"#;
    assert_eq!(
        desktop(body, &[]).ok().split_lines(),
        [
            "rc=0",
            "systemctl start cashpilot-vm-net.service",
            "systemctl start cashpilot-vm-guard.timer",
            "systemctl start cashpilot-vm.service"
        ]
    );
}

#[test]
fn the_guest_unit_retries_its_gated_start_for_good_and_needs_no_net_unit() {
    // The unit systemd gets: no hard dependency on the net unit (a failed net
    // unit would stop the guest's start for good), a gate before every start,
    // every failure tried again after 15 to 30 s, and no start limit, so a gate
    // that keeps failing never leaves the unit failed for good.
    let text = script_text();
    let unit = group(
        r#"(?s)cat >"\$UNIT_DIR/cashpilot-vm\.service" <<EOF(?: \|\| return 1)?\n(.*?)\nEOF\n"#,
        &text,
    );
    let [head, service] = take(unit.parts("[Service]"));
    let lines = unit.split_lines();
    assert!(lines.has("Wants=cashpilot-vm-net.service"));
    assert!(lines.has("After=cashpilot-vm-net.service"));
    assert!(
        lines
            .iter()
            .filter(|ln| ln.starts_with("Requires=")
                || ln.starts_with("BindsTo=")
                || ln.starts_with("Requisite=")
                || ln.starts_with("PartOf="))
            .cloned()
            .collect::<Vec<_>>()
            .is_empty(),
        "{lines:?}"
    );
    assert!(
        head.split_lines().has("StartLimitIntervalSec=0"),
        "{head:?}"
    );
    assert!(service.split_lines().has("ExecStartPre=$BIN run --check"));
    assert!(service.split_lines().has("Restart=on-failure"));
    let [restart_sec] = take(
        service
            .split_lines()
            .iter()
            .filter(|ln| ln.starts_with("RestartSec="))
            .map(|ln| int(&ln.parts("=")[1]))
            .collect::<Vec<_>>(),
    );
    assert!((15..=30).contains(&restart_sec), "{restart_sec:?}");
}

#[test]
fn guest_run_finishes_a_namespace_that_net_up_left_without_its_tap() {
    // A net_up that stopped after the namespace and before the tap leaves a
    // namespace that exists but is not set up. guest_run must run net_up
    // again, or every start reads no tap and is refused for good.
    let body = [
        GUEST_RUN,
        r#"
ns_exists() { :; }; net_up() { echo net_up >>"$CALLS"; echo down >"$T/tap"; }
rc=0; (guest_run --daemonize) 2>/dev/null || rc=$?; echo "rc=$rc"; cat "$CALLS"
"#,
    ]
    .concat();
    assert_eq!(
        desktop(&body, &[]).ok().split_lines(),
        ["rc=0", "net_up", "launch tap=down guard-lock-fd=closed"]
    );
}

fn a_guard_result_without_its_network_is_never_an_ok_for_any_host(guard_state: &str) {
    // A guard.state an older script wrote (three lines) or one cut short has
    // no path. Its result must not read ok, and its path must equal no view
    // Desktop can take of any host: not even an offline one, which reads
    // no default route and no address.
    let body = r#"
mkdir -p "$DESKTOP_DIR"; tap_state() { echo up; }; guest_pid() { return 1; }
printf '%s' "$1" >"$RUN_DIR/guard.state"; write_status; cat "$STATUS_DIR/status.json"
"#;
    let status = json(&desktop(body, &[guard_state]).ok());
    assert_ne!(status["guard"]["state"], "ok", "{}", status["guard"]);
    let path = &status["path"];
    // Desktop's ParseStatus needs the list.
    let addrs = texts(&path["addrs"]);
    assert!(!path_matches(
        path,
        &json!({"main_default": null, "addrs": []})
    ));
    // Desktop's HostAddrs are IPv4 addresses only, so this list can be no host's.
    assert!(
        !addrs.iter().all(|a| a.parse::<Ipv4Addr>().is_ok()),
        "{path}"
    );
}

cases!(a_guard_result_without_its_network_is_never_an_ok_for_any_host {
    ok_match_100("ok\nmatch\n100\n");
    ok_match("ok\nmatch\n");
    ok("ok\n");
    ok_match_100_not_json("ok\nmatch\n100\nnot json\n");
    ok_match_100_2("ok\nmatch\n100\n{\n");
    ok_match_100_uplink_eth0_gateway(r#"ok
match
100
{"uplink": "eth0", "gateway": "192.168.1.1", "main_default": null, "addrs": ["192.168.1.10"
"#);
});

/// Desktop's check of a path against the host: the same main default route, or none on
/// both, and the same address set.
fn path_matches(path: &serde_json::Value, host: &serde_json::Value) -> bool {
    let addrs = |p: &serde_json::Value| set_of(&texts(&p["addrs"]));
    path["main_default"] == host["main_default"] && addrs(path) == addrs(host)
}

fn a_host_with_no_default_route_has_the_path_desktop_reads_for_it(routes: &str) {
    // An empty main table is no default route: Desktop's MainDefault reads
    // null for it, so the path must say null, or no ok ever matches a host
    // without a default route.
    let body = r#"
R=$1; host_addrs() { echo 192.168.1.10; }; guest_path() { return 1; }
ip() { [ "$*" != "-4 route show default table main" ] || printf '%s' "$R"; }
status_path_json
"#;
    let path = json(&desktop(body, &[routes]).ok());
    let main_default = match routes {
        "" => json!(null),
        _ => json!({"dev": "eth0", "gateway": "192.168.1.1"}),
    };
    let host = json!({"main_default": main_default, "addrs": ["192.168.1.10"]});
    assert!(path_matches(&path, &host), "{path}");
}

cases!(a_host_with_no_default_route_has_the_path_desktop_reads_for_it {
    routes_empty("");
    default_via_192_168_1_1_dev_eth0("default via 192.168.1.1 dev eth0");
});

fn a_guard_result_written_without_its_network_never_takes_a_later_one(state: &str) {
    // The pass read the network with 192.168.1.10; the host then moved to
    // 192.168.1.77. A result written with no path of its own must not carry
    // that later address to Desktop (an ok next to it would be trusted for
    // the new network), and an ok without its network is no ok.
    let body = r#"
mkdir -p "$DESKTOP_DIR"; tap_state() { echo up; }; guest_pid() { return 1; }
echo 192.168.1.10 >"$T/addrs"; host_addrs() { cat "$T/addrs"; }
guest_path() { echo "eth0 192.168.1.1"; }; ip() { echo "default via 192.168.1.1 dev eth0"; }
echo 192.168.1.77 >"$T/addrs"
write_guard_state "$1" "the pass"; write_status; cat "$STATUS_DIR/status.json"
"#;
    let status = json(&desktop(body, &[state]).ok());
    assert!(
        !texts(&status["path"]["addrs"]).has("192.168.1.77"),
        "{status:?}"
    );
    assert_eq!(status["guard"]["state"], "failed", "{:?}", status["guard"]);
}

cases!(a_guard_result_written_without_its_network_never_takes_a_later_one {
    ok("ok");
    failed("failed");
});

#[test]
fn a_status_write_after_an_address_change_keeps_the_passs_own_network() {
    // The pass checked 192.168.1.10 and wrote its ok; the address changes
    // before the next status write, and a cut publishes a failed. Neither
    // write may show the new address: Desktop must not see a fresh path
    // beside a verdict about the old network.
    let body = r#"
mkdir -p "$DESKTOP_DIR"; tap_state() { echo up; }; guest_pid() { return 1; }
echo 192.168.1.10 >"$T/addrs"; host_addrs() { cat "$T/addrs"; }
guest_path() { echo "eth0 192.168.1.1"; }; ip() { echo "default via 192.168.1.1 dev eth0"; }
p=$(status_path_json); write_guard_state ok match "$p"
echo 192.168.1.77 >"$T/addrs"
show() { jq -er '[.guard.state] + .path.addrs | join(" ")' "$STATUS_DIR/status.json"; }
write_status; show
guard_cut_published "the network changed"; show
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(out[0], "ok 192.168.1.10", "{out:?}");
    assert_eq!(out[1].words()[0], "failed", "{out:?}");
    assert!(!out[1].contains("192.168.1.77"), "{out:?}");
}

fn a_pass_that_cannot_read_the_hosts_network_writes_no_ok(fails: &str) {
    // A failed `ip` read is not a host without a default route or without
    // addresses: the pass must not publish that as the network beside an ok.
    let body = [
        GUARD_DESKTOP,
        r#"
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
"#,
    ]
    .concat();
    let out = desktop(&body, &[fails]).ok().trim().to_string();
    if fails == "none" {
        assert_eq!(out, "rc=0 ok tap=up", "{out:?}");
    } else {
        assert_eq!(out, "rc=1 failed tap=down", "{out:?}");
    }
}

cases!(a_pass_that_cannot_read_the_hosts_network_writes_no_ok {
    route("route");
    addr("addr");
    none("none");
});

fn net_up_heals_only_the_guests_own_veth(case: &str) {
    // half-moved: the pair is whole in the host's namespace. orphaned: the
    // host's end is left, its peer went with a stale namespace a QEMU held.
    // A pair net_up made is made again. Any other link by the guest's names
    // (another program's veth pair, a pair no mark proves the guest's, a
    // link of another kind) is left as it is, and net_up fails.
    let body = [LINKS, r#"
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
"#].concat();
    let out = desktop(&body, &[case]).ok().split_lines();
    if ours().has(case) {
        assert_eq!(out[0], "rc=0 host=cpvm-host ns=cpvm-ns ", "{out:?}");
        assert_eq!(out[2], "again rc=0 host=cpvm-host ns=cpvm-ns ", "{out:?}");
        assert_eq!(out.times("add cpvm-host"), 2, "{out:?}");
    } else {
        assert!(out[0].starts_with("rc=1"), "{out:?}");
        assert_eq!(out[1], "host-untouched", "{out:?}");
        assert!(
            !out.iter()
                .any(|ln| ln.starts_with("del") || ln.starts_with("add")),
            "{out:?}"
        );
    }
}

cases!(net_up_heals_only_the_guests_own_veth {
    clean("clean");
    half_moved("half-moved");
    orphaned_host_end("orphaned-host-end");
    another_veth_pair("another-veth-pair");
    unmarked_orphan("unmarked-orphan");
    unmarked_half_moved("unmarked-half-moved");
    lookalike_alias("lookalike-alias");
    foreign_ns_name("foreign-ns-name");
    foreign_host_name("foreign-host-name");
    foreign_host_name_with_alias("foreign-host-name-with-alias");
});

fn an_older_scripts_unmarked_pair_goes_by_the_documented_step(case: &str) {
    // An older script made the pair without the alias, then its move of the
    // namespace end failed. net_up never deletes a pair no mark proves the
    // guest's, so it fails on it for good; the documented check shows a veth
    // pair with no alias, and the documented delete clears the way.
    let (checks, deletes) = documented_veth_recovery();
    assert!(!checks.is_empty());
    assert_eq!(deletes, ["ip link del cpvm-host"]);
    let body = [
        LINKS,
        r#"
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
"#,
    ]
    .concat();
    let out = desktop(&body, &[case, &checks.join("\n"), &deletes.join("\n")])
        .ok()
        .split_lines();
    assert_eq!(
        out,
        [
            "before rc=1",
            "veth",
            "no-alias",
            "after rc=0 host=cpvm-host ns=cpvm-ns "
        ]
    );
}

cases!(an_older_scripts_unmarked_pair_goes_by_the_documented_step {
    unmarked_half_moved("unmarked-half-moved");
    unmarked_orphan("unmarked-orphan");
});

/// The check and the delete docs/secure-vm.md gives for an older script's pair.
fn documented_veth_recovery() -> (Vec<String>, Vec<String>) {
    let text = read(&root().join("docs/secure-vm.md"));
    let (_, section) = text
        .split_once("### A veth pair an older script left")
        .unwrap();
    let section = section.split("\n## ").next().unwrap();
    let blocks = Regex::new(r"(?s)```bash\n(.*?)```").unwrap();
    let blocks = blocks
        .captures_iter(section)
        .flat_map(|b| b[1].split_lines());
    let lines: Vec<_> = blocks.map(|ln| ln.trim().to_string()).collect();
    let checks = lines
        .iter()
        .filter(|ln| ln.starts_with("ip -o -d link show dev "));
    let deletes = lines
        .iter()
        .filter(|ln| ln.starts_with("sudo ip link del "));
    let deletes = deletes.map(|ln| ln["sudo ".len()..].to_string()).collect();
    (checks.cloned().collect(), deletes)
}

fn a_new_pair_whose_mark_fails_is_marked_on_a_retry_not_left_unmarked(case: &str) {
    // The alias write fails, and the delete of the pair this call made fails
    // too. Before, the pair stayed with no mark: the next pass found both
    // names, skipped the mark, and later refused to make the pair again.
    let body = [
        LINKS,
        r#"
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
"#,
    ]
    .concat();
    let out = desktop(&body, &[case]).ok().split_lines();
    assert_eq!(
        out,
        [if case == "second-mark" {
            "rc=0 marked=yes"
        } else {
            "rc=1 marked=yes"
        }],
        "{out:?}"
    );
}

cases!(a_new_pair_whose_mark_fails_is_marked_on_a_retry_not_left_unmarked {
    second_mark("second-mark");
    mark_after_failed_delete("mark-after-failed-delete");
});

fn net_down_transition_failure_injection(fail: &str) {
    // net-down transition: refuses to drop $RUN_DIR/halted if lock is lost,
    // fails honestly without claiming "marker is gone" if rm fails, and logs
    // the marker-gone message only when actually removed under the lock.
    let body = r#"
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
"#;
    let out = desktop(body, &[fail]).ok().split_lines();
    if fail == "ok" {
        assert_eq!(out, ["rc=0", "HALTED=gone", "SAID_GONE=yes"], "{out:?}");
    } else {
        assert_eq!(out, ["rc=1", "HALTED=kept", "SAID_GONE=no"], "{out:?}");
    }
}

cases!(net_down_transition_failure_injection {
    lock_lost("lock-lost");
    release_fails("release-fails");
    ok("ok");
});

#[test]
fn r6_5_start_netwatch_failure_reports_guest_started_separately() {
    // Finding 4923427054 (Minor): when Start has already committed (leak hold
    // removed and gen bumped) and cashpilot-vm-netwatch.service fails to start,
    // report that the guest started but network setup failed rather than
    // implying the prior stopped state is intact.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "rc=1",
            "LEAK=cleared",
            "REPORTED_STARTED=yes",
            "REPORTED_NETWATCH=yes"
        ],
        "{out:?}"
    );
}

#[test]
fn r8_1_start_netwatch_failure_does_not_claim_guest_cut_off() {
    // Finding 4924344610 (Minor): if systemctl start cashpilot-vm-netwatch.service
    // fails while guard_pass still succeeds (e.g. watcher already running with a
    // valid event count), Start must exit non-zero and report it could not confirm
    // the watcher started without claiming the guest is cut off.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(
        out,
        ["rc=1", "CLAIMED_CUT_OFF=no", "REPORTED_UNCONFIRMED=yes"],
        "{out:?}"
    );
}

fn a_container_that_starts_or_stops_is_no_change_of_network(
    events: &str,
    count: &str,
    checks: i64,
) {
    let body = r#"
load_conf() { :; }; systemctl() { :; }; ip() { printf '%s' "$EVENTS"; }; : >"$T/checks"
cmd_net_changed() { echo checked >>"$T/checks"; }
cmd_netwatch; net_events_read | cut -d' ' -f2; grep -c . "$T/checks" || true
"#;
    let [got, ran] = take(desktop(body, &[]).env("EVENTS", events).ok().words());
    assert_eq!(got, count, "{:?} {:?}", got, ran);
    assert_eq!(int(&ran) >= 1, checks == 1, "{:?} {:?}", got, ran);
}

cases!(a_container_that_starts_or_stops_is_no_change_of_network {
    events_12_veth1a2b3c4_if11_broadcast_count_0_checks_0(r"12: veth1a2b3c4@if11: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 master docker0 state UP
    link/ether 02:42:ac:11:00:02 brd ff:ff:ff:ff:ff:ff link-netnsid 2
5: docker0: <NO-CARRIER,BROADCAST,MULTICAST,UP> mtu 1500 state DOWN
    link/ether 02:42:ac:11:00:01 brd ff:ff:ff:ff:ff:ff
Deleted 12: veth1a2b3c4@NONE: <BROADCAST,MULTICAST> mtu 1500 state DOWN
    link/ether 02:42:ac:11:00:02 brd ff:ff:ff:ff:ff:ff
7: br-0a1b2c3d4e5f: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 state UP
    link/ether 02:42:ac:11:00:03 brd ff:ff:ff:ff:ff:ff
", "0", 0);
    events_12_veth1a2b3c4_if11_broadcast_count_1_checks_1(r"12: veth1a2b3c4@if11: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 master docker0 state UP
    link/ether 02:42:ac:11:00:02 brd ff:ff:ff:ff:ff:ff link-netnsid 2
5: docker0: <NO-CARRIER,BROADCAST,MULTICAST,UP> mtu 1500 state DOWN
    link/ether 02:42:ac:11:00:01 brd ff:ff:ff:ff:ff:ff
Deleted 12: veth1a2b3c4@NONE: <BROADCAST,MULTICAST> mtu 1500 state DOWN
    link/ether 02:42:ac:11:00:02 brd ff:ff:ff:ff:ff:ff
7: br-0a1b2c3d4e5f: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 state UP
    link/ether 02:42:ac:11:00:03 brd ff:ff:ff:ff:ff:ff
192.0.2.7 dev eth0
", "1", 1);
    events_2_eth0_no_carrier_broadcast_count_2_checks_1(r"2: eth0: <NO-CARRIER,BROADCAST,MULTICAST,UP> mtu 1500
    link/ether 00:11:22:33:44:55
", "2", 1);
    // A bridge that only looks like one of Docker's.
    events_7_br_lan_broadcast_multicast_up_mtu_count_1_checks_1("7: br-lan: <BROADCAST,MULTICAST,UP> mtu 1500\n", "1", 1);
    // An address or a route on Docker's bridge is an event.
    events_172_18_0_0_16_dev_br_0a1b2c3d4e5f_count_1_checks_1("172.18.0.0/16 dev br-0a1b2c3d4e5f proto kernel scope link\n", "1", 1);
});

#[test]
fn netwatch_checks_on_the_first_event_and_waits_for_no_more() {
    // The check used to wait for 0.3 s without an event, up to 3 s.
    let body = r#"
load_conf() { :; }; systemctl() { :; }
ip() { echo "192.0.2.1 dev eth0"; for i in $(seq 1 12); do command sleep 0.1; echo "192.0.2.2 dev eth0"; done; }
cmd_net_changed() { net_events_read | cut -d' ' -f2 >>"$T/checks"; }
cmd_netwatch; head -1 "$T/checks"; tail -1 "$T/checks"
"#;
    let [first, last] = take(
        desktop(body, &[])
            .ok()
            .words()
            .iter()
            .map(|n| int(n))
            .collect::<Vec<_>>(),
    );
    assert!(first <= 2, "{:?} {:?}", first, last);
    assert_eq!(last, 13, "{:?} {:?}", first, last);
}

fn the_carrier_of_dockers_bridges_is_no_part_of_the_path(line: &str, same: bool) {
    let body = r#"
guest_path() { echo "eth0 192.168.1.1"; }; host_addrs() { echo 192.168.1.10; }
ip() { case "$*" in *route*) echo "$ROUTE" ;; *) echo "0: from all lookup local" ;; esac; }
ROUTE=$1; a=$(path_inputs); ROUTE="$1 linkdown"; b=$(path_inputs); [ "$a" = "$b" ] && echo same || echo changed
"#;
    assert_eq!(
        desktop(body, &[line]).ok().words(),
        [if same { "same" } else { "changed" }]
    );
}

cases!(the_carrier_of_dockers_bridges_is_no_part_of_the_path {
    line_172_17_0_0_16_dev_docker0_proto_same("172.17.0.0/16 dev docker0 proto kernel scope link src 172.17.0.1", true);
    broadcast_172_18_255_255_dev_br_same("broadcast 172.18.255.255 dev br-0a1b2c3d4e5f table local proto kernel scope link src 172.18.0.1", true);
    line_192_168_1_0_24_dev_eth0_proto_not_same("192.168.1.0/24 dev eth0 proto kernel scope link src 192.168.1.10", false);
    line_10_9_0_0_24_dev_br_lan_proto_kernel_not_same("10.9.0.0/24 dev br-lan proto kernel scope link src 10.9.0.1", false);
});

fn the_cut_works_while_every_call_into_the_namespace_hangs(caller: &str) {
    // No call into the namespace returns: the link cannot be lowered or read.
    // The guest's process is killed by its number, whatever holds the locks.
    let body = [STAND_IN_QEMU, r#"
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
jq -er '.guard.state' "$STATUS_DIR/status.json"
"#].concat();
    let out = desktop(&body, &[caller]).ok().split_lines();
    assert_eq!(out[0], "GONE", "{out:?}");
    // Lowering the link is the first thing it does: no read, no lock before it.
    assert!(out[1].ends_with("link set cpvm-tap down"), "{out:?}");
    // The waits that are no calls: the kill and the lock.
    assert!(int(&out[2]) + 15 <= int(&out[3]), "{out:?}");
    assert_eq!(out[4], "failed", "the page says so at once");
}

cases!(the_cut_works_while_every_call_into_the_namespace_hangs {
    guard("guard");
    guard_stopped("guard-stopped");
    sleep("sleep");
    sleep_with_the_fence_lock_held("sleep-with-the-fence-lock-held");
});

fn a_pass_starts_the_watcher_again_when_it_ended_or_is_older(
    running: &str,
    enabled: &str,
    restarts: usize,
) {
    let body = r#"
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
"#;
    let out = desktop(body, &[running, enabled]).ok().split_lines();
    assert_eq!(
        out,
        [
            vec!["restart".to_string(); restarts],
            lines![if enabled == "no" { "none" } else { "counts" }]
        ]
        .concat()
    );
}

cases!(a_pass_starts_the_watcher_again_when_it_ended_or_is_older {
    this_yes_restarts_0("this", "yes", 0);
    older_yes_restarts_1("older", "yes", 1);
    ended_yes_restarts_1("ended", "yes", 1);
    ended_no_restarts_0("ended", "no", 0);
});

#[test]
fn systemd_never_gives_up_on_the_watcher_or_the_guard() {
    let body = r#"
mkdir -p "$UNIT_DIR"; units_write
for u in netwatch guard; do sed '/^\[Service\]/,$d' "$UNIT_DIR/cashpilot-vm-$u.service" | grep -c '^StartLimitIntervalSec=0$' || true; done
"#;
    assert_eq!(desktop(body, &[]).ok().words(), ["1", "1"]);
}

#[test]
fn a_network_change_that_cannot_get_the_lock_still_says_that_it_cut() {
    // A pass holds the fence lock. It must not end with ok over this cut.
    let body = [&guard_run(), r#"
( flock 8; touch "$T/held"; command sleep 20 ) 8>"$RUN_DIR/link.lock" & holder=$!
until [ -e "$T/held" ]; do command sleep 0.05; done
echo A >"$RUN_DIR/path.inputs"; path_inputs() { echo B; }; systemctl() { :; }; echo 5 >"$RUN_DIR/cut.count"
cmd_net_changed || true; head -2 "$RUN_DIR/guard.state"; cat "$RUN_DIR/cut.count"; cat "$CALLS"; kill "$holder"
"#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "failed",
            "the network changed",
            "6",
            "lower",
            "lower",
            "recorded the network changed"
        ],
        "{out:?}"
    );
}

#[test]
fn a_watcher_that_stops_cuts_the_guest_when_its_count_cannot_be_deleted() {
    // An old count would read as a quiet network.
    let body = [FAILING, r#"
echo "ab 3" >"$RUN_DIR/net.events"; rm() { case "$*" in *net.events*) return 1 ;; esac; command rm "$@"; }
main netwatch-stop; echo "$(cat "$T/tap") [$(net_events_read)]"
"#].concat();
    assert_eq!(desktop(&body, &[]).ok().trim(), "down []");
}

fn a_network_cut_whose_link_stays_up_stops_the_guest(caller: &str) {
    // A host under load: no call lowers the link. A pass holds the fence lock.
    let body = [FAILING, r#"
DESKTOP=1; write_status() { :; }; echo ok >"$RUN_DIR/guard.state"; echo A >"$RUN_DIR/path.inputs"; path_inputs() { echo B; }
nsx() { case "$*" in "ip -o link show $TAP") echo "1: $TAP: <UP>" ;; *) return 1 ;; esac; }
( command flock 8; touch "$T/held"; exec sleep 20 ) 8>"$RUN_DIR/link.lock" & holder=$!
until [ -e "$T/held" ]; do command sleep 0.05; done
main "$1" >/dev/null 2>&1 || true; kill "$holder"
grep killed "$T/calls"; [ -e "$RUN_DIR/link.stuck" ] && echo stuck; head -1 "$RUN_DIR/guard.state"; grep -c . "$RUN_DIR/cuts.lines"
"#].concat();
    assert_eq!(
        desktop(&body, &[caller]).ok().words(),
        ["killed", "stuck", "failed", "1"]
    );
}

cases!(a_network_cut_whose_link_stays_up_stops_the_guest {
    net_changed("net-changed");
    netwatch_stop("netwatch-stop");
});
