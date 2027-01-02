//! The fence: the rules of the namespace, the chains on the host, and how they are read back.

use super::lab::*;
use super::stubs::*;
use regex::Regex;
use std::collections::BTreeSet;

fn render_body() -> String {
    [
        "\nset -euo pipefail\nsource \"$1\"; shift\n",
        ROOT_PATHS,
        r#"
NET_BASE=10.213.0; derive_net
STATE=$(mktemp -d)/cashpilot-vm; mkdir -p "$STATE"
egress_ip() { echo 198.51.100.7; }
UI_IP=192.168.1.50; UI_PORT=8080; HOST_PORT=18081
"#,
        IP_STUB,
        r###"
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
"###,
    ]
    .concat()
}

const POLICY_STUB: &str = r#"
eval "$(declare -f ip | sed '1s/^ip /stub_ip /')"
ip() {
  case "$*" in
    "-4 rule show") printf '%s\n' "0:	from all lookup local" ${TO_RULE:+"100:	from all to ${TO_PREFIX:-192.0.2.0/24} lookup 100"} "32766:	from all lookup main" "32767:	from all lookup default" ;;
    *) stub_ip "$@" ;;
  esac
}
"#;

const HOST_CHAINS_BODY: &str = r##"
for entry in "${HOST_CHAINS_DESKTOP[@]}"; do
  read -r table chain hook <<<"$entry"
  echo "# $table $chain $hook"
  host_chain_rules "$table-$chain"
done
"##;

const READBACK: &str = r##"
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
"##;

#[test]
fn fence_drops_everything_private_and_the_hosts_own_addresses() {
    let rules = run("render_ns_rules", &[]);
    let fwd = forward_rules(&rules);
    let drops = fwd
        .iter()
        .filter(|r| r.ends_with("-j DROP"))
        .map(|r| group(r"-d (\S+)", r))
        .collect::<BTreeSet<_>>();
    for cidr in [
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "100.64.0.0/10",
        "169.254.0.0/16",
        "127.0.0.0/8",
        "224.0.0.0/4",
        "240.0.0.0/4",
        "0.0.0.0/8",
    ] {
        assert!(drops.contains(cidr), "{cidr:?}");
    }
    // The host's own addresses, its public connected subnet and the home's IP.
    for cidr in [
        "192.168.1.10/32",
        "100.101.102.103/32",
        "203.0.113.0/24",
        "198.51.100.7/32",
    ] {
        assert!(drops.contains(cidr), "{cidr:?}");
    }
    // Default policies drop; only OUTPUT from the namespace itself is open.
    assert!(rules.contains(":FORWARD DROP [0:0]"));
    assert!(rules.contains(":INPUT DROP [0:0]"));
}

#[test]
fn fence_order_puts_the_two_holes_before_the_drops_and_the_internet_last() {
    let fwd = forward_rules(&run("render_ns_rules", &[]));
    let names = fwd
        .iter()
        .map(|r| group(r"cpvm:(\S+)", r))
        .collect::<Vec<_>>();
    assert_eq!(names[0], "reply");
    assert_eq!(names[1..3], ["worker-in", "ui"]);
    assert_eq!(names[names.len() - 1], "internet");
    // The UI hole is one TCP port on one address, from the guest's tap out of
    // the namespace, and it accepts: the whole rule, not a substring of it.
    assert_eq!(
        fwd[2],
        "-A FORWARD -i cpvm-tap -o cpvm-ns -d 192.168.1.50/32 -p tcp -m tcp --dport 8080 -m comment --comment cpvm:ui -j ACCEPT"
    );
    // Replies pass only in the reply direction, so a connection the guest
    // opened meets the drops on every packet.
    assert!(fwd[0].contains("--ctdir REPLY"));
    // The worker port is reachable only after the namespace's own DNAT.
    assert!(fwd[1].contains("--ctstate DNAT"));
    // Every rule has a name the guard can check.
    assert_eq!(names.len(), set_of(&names).len());
}

#[test]
fn every_rule_carries_a_cpvm_comment_the_guard_checks() {
    let rules = run("render_ns_rules", &[]);
    for line in &rules.split_lines() {
        if line.starts_with("-A ") {
            assert!(line.contains("--comment cpvm:"), "{line:?}");
        }
    }
}

fn is_public_ipv4(ip: &str, public: bool) {
    let out = run(&format!("is_public_ipv4 {ip} && echo yes || echo no"), &[])
        .trim()
        .to_string();
    assert_eq!(out, if public { "yes" } else { "no" });
}

cases!(is_public_ipv4 {
    ip_8_8_8_8_public("8.8.8.8", true);
    ip_198_51_100_7_public("198.51.100.7", true);
    ip_192_168_1_1_not_public("192.168.1.1", false);
    ip_10_1_2_3_not_public("10.1.2.3", false);
    ip_100_100_100_100_not_public("100.100.100.100", false);
    ip_169_254_169_254_not_public("169.254.169.254", false);
    ip_172_31_0_1_not_public("172.31.0.1", false);
    ip_224_0_0_1_not_public("224.0.0.1", false);
    ip_256_1_1_1_not_public("256.1.1.1", false);
    not_an_ip_not_public("not-an-ip", false);
});

fn cidr_overlap(a: &str, b: &str, overlap: bool) {
    let out = run(&format!("cidr_overlap {a} {b} && echo yes || echo no"), &[])
        .trim()
        .to_string();
    assert_eq!(out, if overlap { "yes" } else { "no" });
}

cases!(cidr_overlap {
    a_10_213_0_0_29_b_10_0_0_0_8_overlap("10.213.0.0/29", "10.0.0.0/8", true);
    a_10_213_0_0_29_b_10_213_0_4_30_overlap("10.213.0.0/29", "10.213.0.4/30", true);
    a_10_213_0_0_29_b_10_213_1_0_24_not_overlap("10.213.0.0/29", "10.213.1.0/24", false);
    a_10_213_0_0_29_b_192_168_1_0_24_not_overlap("10.213.0.0/29", "192.168.1.0/24", false);
});

fn the_fence_is_not_written_without_a_current_public_ip(cache_age: Option<i64>, want: &str) {
    let setup = "path_inputs() { printf \"## path\\neth0 192.168.1.1\\n\"; };";
    let cached = cache_age.map_or(String::new(), |age| {
        [
            r#"printf "198.51.100.9\n%s\n" "$(path_inputs | cksum)" >"$STATE/egress";"#,
            &format!(r#"touch -d "@$(($(date +%s) - {age}))" "$STATE/egress";"#),
        ]
        .concat()
    });
    // The lookup runs in the namespace; a stub of curl alone would not reach it.
    let body = r#"getent() { :; }; nsx() { echo "$1" >>"$STATE/lookups"; return 7; }; egress_ip() { orig_egress_ip; };
if r=$(render_ns_rules); then grep -o "egress-[0-9.]*" <<<"$r" | cut -d- -f2; else echo refused; fi
echo "lookups=$(sort -u "$STATE/lookups" 2>/dev/null)""#;
    let out = run(&[setup, &cached, body].concat(), &[]);
    let lookups = if cache_age == Some(60) {
        "lookups="
    } else {
        "lookups=curl"
    };
    assert_eq!(out.words(), [want, lookups]);
}

cases!(the_fence_is_not_written_without_a_current_public_ip {
    // no lookup ever worked: no drop for the home's IP
    cache_age_none_refused(None, "refused");
    // fresh
    cache_age_60_want_198_51_100_9(Some(60), "198.51.100.9");
    // every lookup fails: the address may have changed
    cache_age_1800_refused(Some(1800), "refused");
    // the clock stepped back: the age proves nothing
    cache_age_minus_600_refused(Some(-600), "refused");
});

fn the_first_fence_write_checks_the_namespace_links(links: &str, up: &str, ok: bool) {
    let out = run(
        r#"
nsx() {
  case "$*" in
    "ip -o link show up") for l in $UP; do echo "1: $l: <UP>"; done ;;
    "ip -4 rule show") printf '0:\tfrom all lookup local\n32766:\tfrom all lookup main\n32767:\tfrom all lookup default\n' ;;
  esac
}
links=$1; UP=$2
live=$(printf '## links\n'; printf '%s\n' $links; printf '## sysctl\nnet.ipv4.ip_forward=1\n## iptables\n')
ns_base_ok "$live" && echo yes || echo no
"#,
        &[links, up],
    );
    assert_eq!(out.trim(), if ok { "yes" } else { "no" });
}

cases!(the_first_fence_write_checks_the_namespace_links {
    cpvm_ns_cpvm_tap_lo_lo_cpvm_ns_ok("cpvm-ns cpvm-tap lo", "lo cpvm-ns", true);
    // Unraid loads ipip, so every new namespace gets tunl0. Down, it carries nothing.
    cpvm_ns_cpvm_tap_lo_tunl0_lo_cpvm_ns_ok("cpvm-ns cpvm-tap lo tunl0", "lo cpvm-ns", true);
    cpvm_ns_cpvm_tap_lo_tunl0_lo_cpvm_ns_tunl0_not_ok("cpvm-ns cpvm-tap lo tunl0", "lo cpvm-ns tunl0", false);
    cpvm_ns_cpvm_tap_eth9_lo_lo_cpvm_ns_not_ok("cpvm-ns cpvm-tap eth9 lo", "lo cpvm-ns", false);
    cpvm_ns_lo_lo_cpvm_ns_not_ok("cpvm-ns lo", "lo cpvm-ns", false);
});

fn the_fence_is_not_rendered_when_a_host_list_cannot_be_read(broken: &str) {
    // A drop missing from the fence would open that address to the guest.
    let out = run(
        r#"
eval "$1() { return 1; }"
if render_ns_rules >/dev/null; then echo RENDERED; else echo REFUSED; fi
host_addrs() { :; }; host_connected_public() { :; }
render_ns_rules >/dev/null && echo EMPTY-LISTS-OK
"#,
        &[broken],
    );
    assert_eq!(out.words(), ["REFUSED", "EMPTY-LISTS-OK"]);
}

cases!(the_fence_is_not_rendered_when_a_host_list_cannot_be_read {
    host_addrs("host_addrs");
    host_connected_public("host_connected_public");
});

#[test]
fn no_iptables_call_waits_for_the_xtables_lock_without_a_limit() {
    // iptables -w alone waits for as long as another tool holds the xtables
    // lock, and the guard, net-up, remove and the red run call it while they
    // hold the fence or guard lock.
    let code = script_text()
        .split_lines()
        .iter()
        .filter(|ln| !ln.trim_start().starts_with("#"))
        .cloned()
        .collect::<Vec<_>>();
    let no_limit = Regex::new(r"\biptables(?:-save|-restore)? -w( \d)?").unwrap();
    assert!(
        code.iter()
            .filter(|ln| no_limit.captures_iter(ln).any(|call| call.get(1).is_none()))
            .cloned()
            .collect::<Vec<_>>()
            .is_empty()
    );
}

#[test]
fn an_xtables_lock_that_stays_busy_fails_the_pass_with_the_tap_down() {
    // Another tool holds the xtables lock past the limit. Each read of the
    // host's chains then fails, and the pass fails closed: the link goes
    // down. A call with no limit would wait instead, with the tap up.
    let body = [
        GUARD_DESKTOP,
        r#"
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
"#,
    ]
    .concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "rc=1 tap down",
            "cut",
            "the host's forwarding or NAT rules could not be put back, so the guest is cut off"
        ],
        "{out:?}"
    );
}

fn a_host_rule_that_cannot_be_put_back_is_not_reported_ok(fails: bool, rc: i64) {
    // The guard runs with errexit off, so host_rules_ensure must say itself
    // that an insert failed, and the pass must not end in state ok.
    let out = run(
        r#"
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
desired=$(render_ns_rules); printf '%s
' "$desired" >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"
ns_fingerprint() { echo g; }; tap_up() { :; }; log() { :; }; ns_ready() { :; }
echo yes >"$STATE/provisioned"; push_state_to_guest() { echo pushed >>"$CALLS"; }
eval "real_$(declare -f write_guard_state)"; write_guard_state() { echo "state:$1" >>"$CALLS"; real_write_guard_state "$@"; }
rc=0; guard_pass || rc=$?; guard_after
echo "PASS=$rc"; jq -er '"STATE=\(.state)"' "$RUN_DIR/fence.json"
cat "$CALLS"
"#,
        &[if fails { "yes" } else { "no" }],
    );
    // One state write, after the host rules: never an ok that a failure follows.
    let state = if fails { "failed" } else { "ok" };
    assert_eq!(
        out.words(),
        lines![
            format!("ENSURE={rc}"),
            format!("PASS={rc}"),
            format!("STATE={state}"),
            format!("state:{state}"),
            "pushed"
        ]
    );
}

cases!(a_host_rule_that_cannot_be_put_back_is_not_reported_ok {
    not_fails_rc_0(false, 0);
    fails_rc_1(true, 1);
});

#[test]
fn net_up_does_not_fail_on_the_host_rules() {
    // They carry the guest's traffic, not its fence; the guard puts them back.
    let out = run(
        r#"
ns_exists() { :; }; sysctl() { :; }; ip() { [ "$*" != "link show cpvm-ns" ]; }; nsx() { :; }; host_rules_ensure() { return 1; }
RUN_DIR=$(mktemp -d); ns_inode() { echo 4026532001; }
net_up 2>/dev/null && echo NET=0 || echo NET=1
"#,
        &[],
    );
    assert_eq!(out.trim(), "NET=0");
}

fn a_fence_that_cannot_be_saved_keeps_the_guest_cut_off(fails: &str) {
    // The periodic guard runs with errexit off: a failed move must stop the
    // pass, or the guest connects over rules its golden copy does not match.
    let out = run(
        r#"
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
ls "$STATE" | grep -c '\.new$' >>"$CALLS" || true
cat "$CALLS"
"#,
        &[fails],
    );
    let lines = out.split_lines();
    if fails == "none" {
        assert_eq!(lines, ["cut", "connect", "RC=0", "RULES-SAVED", "0"]);
    } else {
        // The rules stay unsaved, so the next pass rewrites them, still cut off.
        assert_eq!(lines[0], "cut");
        assert!(lines[1].starts_with("fail:the fence could not be saved"));
        // No tap to read here, so the end of the failed pass cuts once more.
        assert_eq!(lines[2..], ["cut now", "RC=1", "RULES-NOT-SAVED", "0"]);
    }
}

cases!(a_fence_that_cannot_be_saved_keeps_the_guest_cut_off {
    golden("golden");
    rules("rules");
    none("none");
});

#[test]
fn server_mode_renders_the_fence_and_host_rules_as_before() {
    // Captured from scripts/cashpilot-vm at 2ac5cf98, before Desktop mode, with
    // _RENDER_BODY. Desktop mode must not move a byte of the server's render.
    // On purpose this keeps CPVM-FWD's `-i cpvm-host -j ACCEPT` with no output
    // device and no DNAT drop (server issue 1 in docs/design/secure-linux-vm.md
    // is fixed here only in the namespace): a server's guest must reach its
    // UI, which may sit behind a Docker port on this host (a DNAT out
    // docker0) or on another device than the uplink. Desktop mode, which has
    // no UI, gets item 9's chain.
    assert_eq!(
        bash(&render_body(), &script(), &[], &[]),
        golden("server_render.golden")
    );
}

fn golden(name: &str) -> String {
    read(
        &root()
            .join("rust/crates/vm-script-tests/tests/vm_script/golden")
            .join(name),
    )
}

#[test]
fn desktop_fence_translates_only_host_connections_and_has_no_ui_hole() {
    // Desktop mode has no UI, so it renders with no UI address or port at all.
    let rules = render("unset UI_IP UI_PORT HOST_PORT; render_ns_rules", true, &[]);
    assert!(!rules.contains("cpvm:ui"));
    let dnat = rules
        .split_lines()
        .iter()
        .filter(|ln| ln.contains("cpvm:worker-dnat"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        dnat,
        [
            "-A PREROUTING -s 10.213.0.5/32 -i cpvm-ns -d 10.213.0.6/32 -p tcp -m tcp --dport 8081 -m comment --comment cpvm:worker-dnat -j DNAT --to-destination 10.213.0.2:8081"
        ]
    );
    // With no UI accept, the host's veth address meets the 10/8 drop like the LAN.
    let fwd = forward_rules(&rules);
    let names = fwd
        .iter()
        .map(|r| group(r"cpvm:(\S+)", r))
        .collect::<Vec<_>>();
    assert_eq!(names[..3], ["reply", "worker-in", "this-net"]);
    assert_eq!(names[names.len() - 1], "internet");
    // The control: server mode keeps both, on the same render.
    let server = render("render_ns_rules", false, &[]);
    assert!(server.contains("cpvm:ui"));
    assert!(server.contains("-A PREROUTING -i cpvm-ns -d 10.213.0.6/32"));
}

fn a_public_route_in_another_table_is_dropped_unless_it_is_the_guests_path(desktop: bool) {
    // A VPN's table or a second router can carry public space off the guest's
    // path, in either mode. A route through the path itself stays open.
    let routes =
        "198.51.100.0/24 dev wg0 table 51820\n192.0.2.0/24 via 192.168.1.1 dev eth0 proto static";
    let rules = render("render_ns_rules", desktop, &[("EXTRA_ROUTES", routes)]);
    assert!(rules.contains("-A FORWARD -i cpvm-tap -d 198.51.100.0/24 -m comment --comment cpvm:connected-198.51.100.0/24 -j DROP"));
    assert!(!rules.contains("192.0.2.0/24"));
    // With no path at all, every public route is dropped, the path's one included.
    let rules = render(
        "render_ns_rules",
        desktop,
        &[("EXTRA_ROUTES", routes), ("GUEST_PATH_OUT", "fail")],
    );
    assert!(rules.contains("cpvm:connected-192.0.2.0/24 -j DROP"));
}

cases!(a_public_route_in_another_table_is_dropped_unless_it_is_the_guests_path {
    server(false);
    desktop(true);
});

fn a_public_prefix_a_policy_rule_names_is_dropped(
    desktop: bool,
    gw: &str,
    rule: bool,
    dropped: bool,
) {
    // A rule sends an office's public subnet to a table of its own. Which
    // router that table picks for each address of the prefix cannot be proven
    // from one lookup, so every public prefix a `to` rule names is dropped,
    // even one whose table leads through the path's own gateway. The control:
    // the same route with no rule naming the prefix stays open.
    let routes = if rule {
        format!("default via {gw} dev eth0 table 100")
    } else {
        format!("192.0.2.0/24 via {gw} dev eth0")
    };
    let rules = render(
        &[POLICY_STUB, "render_ns_rules"].concat(),
        desktop,
        &[
            ("EXTRA_ROUTES", &routes),
            ("TO_RULE", if rule { "1" } else { "" }),
        ],
    );
    // What FORWARD does with a new connection into the prefix, by its rules
    // in order: a drop that came after the internet's accept would never act.
    assert_eq!(
        new_connection_verdict(&rules, "192.0.2.77"),
        if dropped { "DROP" } else { "ACCEPT" }
    );
    // The control: a public address outside every drop.
    assert_eq!(new_connection_verdict(&rules, "8.8.8.8"), "ACCEPT");
}

cases!(a_public_prefix_a_policy_rule_names_is_dropped {
    second_router_server(false, "192.168.1.254", true, true);
    second_router_desktop(true, "192.168.1.254", true, true);
    the_paths_gateway_server(false, "192.168.1.1", true, true);
    the_paths_gateway_desktop(true, "192.168.1.1", true, true);
    no_rule_server(false, "192.168.1.1", false, false);
    no_rule_desktop(true, "192.168.1.1", false, false);
});

fn a_policy_prefix_is_skipped_only_when_a_fence_drop_covers_all_of_it(
    desktop: bool,
    prefix: &str,
    dropped: bool,
) {
    // 192.0.0.0/8 begins inside the reserved 192.0.0.0/24, but almost all of
    // it is public, and a second gateway on the uplink could reach it. Only a
    // prefix that one of the fence's own drops covers whole needs no drop.
    let rules = render(
        &[POLICY_STUB, "render_ns_rules"].concat(),
        desktop,
        &[
            (
                "EXTRA_ROUTES",
                "default via 192.168.1.254 dev eth0 table 100",
            ),
            ("TO_RULE", "1"),
            ("TO_PREFIX", prefix),
        ],
    );
    let drop = format!(
        "-A FORWARD -i cpvm-tap -d {prefix} -m comment --comment cpvm:connected-{prefix} -j DROP"
    );
    assert_eq!(rules.contains(&drop), dropped);
    // The reserved range itself is dropped either way.
    assert!(rules.contains("-d 192.0.0.0/24 -m comment --comment cpvm:ietf -j DROP"));
}

cases!(a_policy_prefix_is_skipped_only_when_a_fence_drop_covers_all_of_it {
    starts_in_a_reserved_range_server(false, "192.0.0.0/8", true);
    starts_in_a_reserved_range_desktop(true, "192.0.0.0/8", true);
    wholly_reserved_server(false, "192.0.0.0/25", false);
    wholly_reserved_desktop(true, "192.0.0.0/25", false);
});

fn a_public_subnet_connected_on_the_uplink_is_dropped(desktop: bool, path: &str) {
    // A VPS: its public /24 is connected on the device the guest leaves by.
    // The neighbours there are dropped whether or not the path names a gateway
    // (default dev eth0, a point-to-point link), as server mode always did.
    let rules = render("render_ns_rules", desktop, &[("GUEST_PATH_OUT", path)]);
    assert!(rules.contains("-A FORWARD -i cpvm-tap -d 203.0.113.0/24 -m comment --comment cpvm:connected-203.0.113.0/24 -j DROP"));
}

cases!(a_public_subnet_connected_on_the_uplink_is_dropped {
    path_with_gateway_server(false, "1.1.1.1 from 10.213.0.6 via 203.0.113.1 dev eth1");
    path_with_gateway_desktop(true, "1.1.1.1 from 10.213.0.6 via 203.0.113.1 dev eth1");
    path_without_gateway_server(false, "1.1.1.1 from 10.213.0.6 dev eth1");
    path_without_gateway_desktop(true, "1.1.1.1 from 10.213.0.6 dev eth1");
});

#[test]
fn a_multipath_public_route_is_dropped() {
    // Its next hops sit on the lines below it, so it never looks like the
    // path, not even when no path is known and both sides are empty.
    let routes = r"192.0.2.0/24 proto static
	nexthop via 192.168.1.1 dev eth0 weight 1
	nexthop via 192.168.1.2 dev eth0 weight 1";
    let rules = render(
        "render_ns_rules",
        true,
        &[("EXTRA_ROUTES", routes), ("GUEST_PATH_OUT", "fail")],
    );
    assert!(rules.contains("cpvm:connected-192.0.2.0/24 -j DROP"));
    assert!(!rules.contains("nexthop"));
}

#[test]
fn desktop_host_chains_forward_the_guest_only_out_its_uplink() {
    let out = render(HOST_CHAINS_BODY, true, &[]);
    let tag = "-m comment --comment cashpilot-vm";
    let forward = |passed: &str| {
        let mut chain = vec![format!(
            "-A CPVM-FWD -i cpvm-host -m conntrack --ctstate DNAT {tag} -j DROP"
        )];
        // No stateless rewrite on the host leads the guest to a private or reserved address.
        chain.extend(
            [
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
            ]
            .map(|cidr| format!("-A CPVM-FWD -d {cidr} -i cpvm-host {tag} -j DROP")),
        );
        chain.extend([
            format!("-A CPVM-FWD -i cpvm-host -o eth0 {tag} -j {passed}"),
            format!("-A CPVM-FWD -o cpvm-host -m conntrack --ctstate RELATED,ESTABLISHED {tag} -j {passed}"),
            format!("-A CPVM-FWD -i cpvm-host {tag} -j DROP"),
            format!("-A CPVM-FWD -o cpvm-host {tag} -j DROP"),
        ]);
        chain
    };
    let want = [
        lines![
            "# nat CPVM-POST POSTROUTING",
            format!("-A CPVM-POST -s 10.213.0.4/30 -o eth0 {tag} -j MASQUERADE"),
            "# mangle CPVM-FWD FORWARD"
        ],
        forward("RETURN"),
        lines!["# filter CPVM-FWD FORWARD"],
        forward("ACCEPT"),
        lines![
            "# filter CPVM-IN INPUT",
            format!(
                "-A CPVM-IN -i cpvm-host -m conntrack --ctstate RELATED,ESTABLISHED {tag} -j ACCEPT"
            ),
            format!("-A CPVM-IN -i cpvm-host {tag} -j DROP")
        ],
    ]
    .concat();
    assert_eq!(out.split_lines(), want);
    let wireguard = [(
        "GUEST_PATH_OUT",
        "1.1.1.1 from 10.213.0.6 dev wg0 table 51820",
    )];
    let out = render(HOST_CHAINS_BODY, true, &wireguard);
    assert!(
        out.contains("-A CPVM-FWD -i cpvm-host -o wg0 -m comment --comment cashpilot-vm -j ACCEPT")
    );
    let rules = "host_chain_rules filter-CPVM-FWD && echo WROTE || echo REFUSED";
    assert_eq!(
        render(rules, true, &[("GUEST_PATH_OUT", "fail")]).trim(),
        "REFUSED"
    );
}

#[test]
fn desktop_host_forward_drops_private_destinations_after_any_host_rewrite() {
    // A stateless rewrite (nft `ip daddr set`, before conntrack) leaves no DNAT
    // state, so only a check of the destination as the host forwards it stops
    // a public address the namespace let through from reaching the LAN. The
    // rule is written in the order `iptables -S` prints it back (-d before -i),
    // or every guard pass would read drift.
    let out = render("host_chain_rules filter-CPVM-FWD", true, &[]).split_lines();
    let accept =
        out.at("-A CPVM-FWD -i cpvm-host -o eth0 -m comment --comment cashpilot-vm -j ACCEPT");
    for cidr in [
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "100.64.0.0/10",
        "169.254.0.0/16",
    ] {
        let rule =
            format!("-A CPVM-FWD -d {cidr} -i cpvm-host -m comment --comment cashpilot-vm -j DROP");
        assert!(out.has(&rule));
        assert!(out.at(&rule) < accept);
    }
    // Server mode keeps its byte-identical host chains.
    assert!(!render("host_chain_rules filter-CPVM-FWD", false, &[]).contains("-d 192.168.0.0/16"));
}

#[test]
fn desktop_host_forward_drops_every_destination_the_namespace_drops() {
    // The namespace checks the address the guest sent. A stateless host rule
    // (nft `ip daddr set`) can rewrite an allowed public address, after that
    // check, to a public-numbered LAN on the uplink, to the host itself or to
    // the home's public IP: none is in the fixed private ranges. The host's
    // chain drops the namespace's whole set, taken from the fence in force.
    let body = r###"
render_ns_rules >"$STATE/fence.rules"
echo "## ns"; cat "$STATE/fence.rules"
echo "## host"; host_chain_rules filter-CPVM-FWD
"###;
    let out = render(body, true, &[]);
    let [ns, host] = take(out.parts("## host\n"));
    let ns_drops = ns
        .split_lines()
        .iter()
        .filter(|r| r.starts_with("-A FORWARD -i cpvm-tap -d") && r.ends_with("-j DROP"))
        .map(|r| group(r"-d (\S+)", r))
        .collect::<BTreeSet<_>>();
    let chain = host.split_lines();
    let host_drops = chain
        .iter()
        .filter(|r| r.contains(" -d ") && r.ends_with("-j DROP"))
        .map(|r| group(r"-d (\S+)", r))
        .collect::<BTreeSet<_>>();
    assert!(set_of(&["203.0.113.0/24", "198.51.100.7/32", "203.0.113.9/32"]).is_subset(&ns_drops));
    assert!(
        ns_drops.is_subset(&host_drops),
        "{:?}",
        &ns_drops - &host_drops
    );
    for dst in ["203.0.113.5", "203.0.113.9", "198.51.100.7", "192.168.1.10"] {
        assert_eq!(host_fwd_verdict(&chain, dst), "DROP", "{dst:?}");
    }
    // The control: an ordinary internet address still leaves.
    assert_eq!(host_fwd_verdict(&chain, "1.1.1.1"), "ACCEPT");
    // Written in `iptables -S`'s own order, so a pass that changes nothing
    // writes nothing, and before the uplink's accept.
    let accept =
        chain.at("-A CPVM-FWD -i cpvm-host -o eth0 -m comment --comment cashpilot-vm -j ACCEPT");
    let rule =
        "-A CPVM-FWD -d 198.51.100.7/32 -i cpvm-host -m comment --comment cashpilot-vm -j DROP";
    assert!(chain.has(rule));
    assert!(chain.at(rule) < accept);
}

#[test]
fn a_desktop_fence_rewrite_puts_the_host_chain_in_again_before_the_link_comes_up() {
    // The host's chain carries the fence's destination drops, so a rewrite
    // (a new public IP, a new route) must reach it before the raise: the
    // chain the pass checked first still holds the old set.
    let body = [GUARD_DESKTOP, r#"
rm -f "$STATE/fence.rules" "$STATE/fence.golden"; path_inputs() { echo p; }
apply_ns_rules() { :; }; ns_base_ok() { :; }; ns_filter_matches() { printf '## iptables\nx\n'; }
ns_fingerprint() { printf '## links\nlo\n## iptables\nx\n'; }
host_rules_ensure() { echo "host chain from $(cat "$STATE/fence.rules" 2>/dev/null || echo nothing)" >>"$CALLS"; }
guard_pass; cat "$CALLS"
"#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "host chain from nothing",
            "cut",
            "host chain from rules",
            "connect"
        ],
        "{out:?}"
    );
}

#[test]
fn desktop_mode_puts_in_no_port_forward_on_the_host() {
    // No CPVM-PRE or CPVM-OUT: a LAN peer that dials this computer's address
    // never reaches the worker. The control: server mode puts in all five.
    let body = r#"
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
"#;
    assert_eq!(
        render(body, true, &[]).words(),
        ["CPVM-POST", "CPVM-FWD", "CPVM-FWD", "CPVM-IN"]
    );
    assert_eq!(
        render(body, false, &[]).words(),
        ["CPVM-POST", "CPVM-PRE", "CPVM-OUT", "CPVM-FWD", "CPVM-IN"]
    );
}

fn desktop_mode_closes_an_open_forward_policy_before_turning_forwarding_on(
    desktop: bool,
    forward: &str,
    policy: &str,
    closes: bool,
) {
    let body = r#"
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
"#;
    let out = bash(
        &[&desktop_render(), body].concat(),
        &script(),
        &[if desktop { "1" } else { "0" }, "x", forward, policy],
        &[],
    )
    .split_lines();
    let mut want = if closes {
        lines![
            "SET=1",
            "iptables -w 10 -P FORWARD DROP",
            "sysctl -qw net.ipv4.ip_forward=1"
        ]
    } else {
        lines!["SET=0"]
    };
    if !(closes) && forward == "0" {
        want = lines!["SET=0", "sysctl -qw net.ipv4.ip_forward=1"];
    }
    assert_eq!(out, want);
}

cases!(desktop_mode_closes_an_open_forward_policy_before_turning_forwarding_on {
    // a laptop with no Docker: close the policy first
    desktop_forward_0_accept_closes(true, "0", "ACCEPT", true);
    // closed already
    desktop_forward_0_drop_not_closes(true, "0", "DROP", false);
    // forwarding on already: someone else's choice
    desktop_forward_1_accept_not_closes(true, "1", "ACCEPT", false);
    // server mode does as it did
    server_forward_0_accept_not_closes(false, "0", "ACCEPT", false);
});

#[test]
fn a_desktop_host_chain_is_never_flushed_while_the_guests_link_is_up() {
    // CPVM-FWD holds the uplink and DNAT drops; a flush with the link up
    // leaves the guest's packets to FORWARD's later rules and its policy.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            lines!["cut", "flush CPVM-POST down"],
            vec!["flush CPVM-FWD down".to_string(); 2],
            lines!["flush CPVM-IN down"]
        ]
        .concat()
    );
}

fn a_desktop_host_chain_changes_only_after_a_proven_cut(cut: &str) {
    // The tap cannot be read, so it is neither up nor down, and the guest
    // does not stop: no cut is proven, and no chain or jump may change, nor
    // may a missing chain be made. The control: a tap that reads down in the
    // guest's namespace is a proven cut, and the missing chain is made.
    let body = r#"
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
"#;
    let out = desktop(body, &[cut]).ok().split_lines();
    if cut == "proven" {
        assert_eq!(out[0], "rc=0");
        assert!(out.at("new CPVM-FWD") < out.at("flush CPVM-FWD"), "{out:?}");
    } else {
        assert_eq!(out, ["rc=1", "halt"]);
    }
}

cases!(a_desktop_host_chain_changes_only_after_a_proven_cut {
    proven("proven");
    unreadable("unreadable");
});

fn desktop_host_setup_with_forwarding_off_changes_nothing_before_a_proven_cut(case: &str) {
    // Forwarding is off and our chains are not there yet (the first net-up).
    // A FORWARD policy or a forwarding flag that cannot be read leaves nothing
    // to decide on, and a cut that is not proven leaves the guest's link as it
    // was: either way no forwarding switch, no chain, no policy, no flush. The
    // control: with the cut proven, the policy closes, forwarding comes on,
    // and then the chains go in. As in the kernel, the guest has no path (so
    // its chains cannot be written) until forwarding is on.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    if case == "cut-proven" {
        assert_eq!(out[0], "rc=0", "{out:?}");
        let policy = out.at("iptables -w 10 -P FORWARD DROP");
        let forwarding = out.at("sysctl -qw net.ipv4.ip_forward=1");
        assert!(
            policy < forwarding && forwarding < out.at("iptables -w 10 -t filter -N CPVM-FWD"),
            "{out:?}"
        );
    } else {
        if case == "cut-unproven" {
            assert_eq!(out, ["rc=1", "halt"]);
        } else {
            assert_eq!(out, ["rc=1"]);
        }
    }
}

cases!(desktop_host_setup_with_forwarding_off_changes_nothing_before_a_proven_cut {
    policy_unreadable("policy-unreadable");
    forwarding_unreadable("forwarding-unreadable");
    cut_unproven("cut-unproven");
    cut_proven("cut-proven");
});

fn desktop_records_the_forward_policy_in_the_ledger_before_it_closes_it(ledger: &str) {
    // Forwarding is off and the FORWARD policy is open, so Desktop closes the
    // policy before it turns forwarding on. Undo reads the ledger, so the
    // change is in it before the policy moves: a run that dies right after
    // the change must not leave it unreported. install.json still says false
    // here, as a run that died before its next write leaves it. A ledger that
    // cannot be written leaves the policy and forwarding as they were.
    let body = r#"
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
"#;
    let out = desktop(body, &[ledger]).ok().split_lines();
    if ledger == "writable" {
        assert_eq!(
            out,
            [
                "rc=0",
                "policy closed, ledger=true",
                "sysctl -qw net.ipv4.ip_forward=1"
            ]
        );
    } else {
        assert_eq!(out, ["rc=1"]);
    }
}

cases!(desktop_records_the_forward_policy_in_the_ledger_before_it_closes_it {
    writable("writable");
    unwritable("unwritable");
});

#[test]
fn a_desktop_jump_moved_back_to_the_top_is_moved_with_the_link_down() {
    // Deleting our jump and inserting it again leaves FORWARD without it for
    // a moment, the same gap as a flush.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    // The jump is back at the top of FORWARD, ahead of DOCKER-USER, and both
    // steps ran with the link down.
    let want = ["mangle", "filter"]
        .iter()
        .map(|t| {
            lines![
                format!("delete {t} CPVM-FWD down"),
                format!("insert -t {t} -I FORWARD 1 -j CPVM-FWD down")
            ]
        })
        .collect::<Vec<_>>();
    assert_eq!(
        out,
        [lines!["cut"], want[0].clone(), want[1].clone()].concat()
    );
}

#[test]
fn a_drift_repair_does_not_raise_the_link_over_host_rules_that_failed() {
    // The repair's net_up puts the host's rules back but only warns when that
    // fails; the link must not come up over a CPVM-FWD left flushed or partial.
    let body = [
        GUARD_DESKTOP,
        r#"
DESKTOP=1; touch "$T/up"; N=$T/n; echo 0 >"$N"
host_rules_ensure() { local n; n=$(($(cat "$N") + 1)); echo "$n" >"$N"; [ "$n" = 1 ]; }
ns_exists() { :; }; sysctl() { :; }; ip() { :; }; nsx() { :; }; ns_inode() { echo 1; }
ns_fingerprint() { if [ -e "$T/drift" ]; then echo drift; else echo g; fi; }
apply_ns_rules() { rm -f "$T/drift"; }
touch "$T/drift"; rc=0; guard_pass || rc=$?
echo "rc=$rc"; if tap_up; then echo UP; else echo DOWN; fi
"#,
    ]
    .concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(out[out.len() - 2..], ["rc=1", "DOWN"]);
}

fn a_failed_host_rule_repair_cuts_the_guest_in_desktop_mode(desktop: bool, cut: bool) {
    // In Desktop mode the host's rules hold CPVM-FWD's drops. Server mode
    // keeps the link up: there they only carry the guest's traffic.
    let body = [GUARD_DESKTOP, r#"
DESKTOP=$1; touch "$T/up"; host_rules_ensure() { return 1; }
rc=0; guard_pass || rc=$?
echo "rc=$rc"; cat "$CALLS"; head -1 "$RUN_DIR/guard.state" 2>/dev/null || true; cat "$RUN_DIR/host_rules" 2>/dev/null || true
"#].concat();
    let out = super::lab::desktop(&body, &[if desktop { "1" } else { "0" }])
        .ok()
        .split_lines();
    assert_eq!(out[0], "rc=1");
    assert_eq!(out.has("cut"), cut);
    if desktop {
        assert_eq!(out[out.len() - 2..], ["failed", "failed"]);
    }
}

cases!(a_failed_host_rule_repair_cuts_the_guest_in_desktop_mode {
    desktop_cut(true, true);
    server_not_cut(false, false);
});

fn a_network_change_during_the_pass_keeps_the_tap_down_until_a_new_render(changes: i64) {
    // net-changed lands between the guard's render and its raise of the link.
    // Raising anyway would connect the guest over rules made for the old network.
    let body = [
        GUARD_DESKTOP,
        r#"
CHANGES=$1; echo 0 >"$T/n"; echo 0 >"$T/net"; systemctl() { :; }
path_inputs() { echo "inputs $(cat "$T/net")"; }
render_ns_rules() {
  local n; n=$(($(cat "$T/n") + 1)); echo "$n" >"$T/n"; echo "render $n" >>"$CALLS"
  if [ "$n" -le "$CHANGES" ]; then echo "$n" >"$T/net"; cmd_net_changed >/dev/null; fi
  echo rules
}
rc=0; guard_pass || rc=$?; echo "rc=$rc gen=$(gen_read)"; cat "$CALLS"
"#,
    ]
    .concat();
    let out = desktop(&body, &[&changes.to_string()]).ok().split_lines();
    if changes == 1 {
        // gen moves at the cut and again at the raise after it.
        assert_eq!(
            out,
            ["rc=0 gen=2", "render 1", "cut", "render 2", "connect"]
        );
    } else {
        // It renders again up to 5 times, then fails with the guest cut off.
        assert_eq!(out[0], "rc=1 gen=5");
        assert_eq!(
            out.iter()
                .filter(|ln| ln.starts_with("render"))
                .cloned()
                .collect::<Vec<_>>(),
            (1..6).map(|i| format!("render {i}")).collect::<Vec<_>>()
        );
        assert!(!out.has("connect"));
        assert!(
            desktop(
                &[&body, r#"sed -n 2p "$RUN_DIR/guard.state""#].concat(),
                &[&changes.to_string()]
            )
            .ok()
            .contains("5 checks in a row")
        );
    }
}

cases!(a_network_change_during_the_pass_keeps_the_tap_down_until_a_new_render {
    changes_1(1);
    changes_9(9);
});

fn the_fence_reads_back_rule_by_rule_against_iptables_own_save(live: &str, ok: bool) {
    let out = run(
        &[
            READBACK,
            r#"
LIVE=$1
if want=$(ns_filter_matches "$RENDER"); then echo MATCH; printf '%s\n' "$want"; else echo DIFF; fi
cat "$CALLS"; [ "$(cat "$T/restored")" = "$RENDER" ] && echo RESTORED-THE-RENDER
"#,
        ]
        .concat(),
        &[live],
    );
    let lines = out.split_lines();
    assert_eq!(lines[0], if ok { "MATCH" } else { "DIFF" });
    if ok {
        assert_eq!(lines[1..3], ["## iptables", "*filter"]);
        assert!(lines.has(
            "-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP"
        ));
    }
    // The scratch namespace goes again on every path.
    assert_eq!(
        lines[lines.len() - 3..],
        [
            "ip netns add cashpilot-vm-check",
            "ip netns del cashpilot-vm-check",
            "RESTORED-THE-RENDER"
        ]
    );
}

cases!(the_fence_reads_back_rule_by_rule_against_iptables_own_save {
    // The control: iptables' own reading, with live counters, matches.
    counters(r"*filter\n:INPUT ACCEPT [9:9]\n:FORWARD DROP [12:3456]\n:OUTPUT ACCEPT [1:2]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT", true);
    // One match differs; the comment and the rule count are the same.
    match_differs(r"*filter\n:INPUT ACCEPT [0:0]\n:FORWARD DROP [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/9 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT", false);
    // A policy differs.
    policy_differs(r"*filter\n:INPUT ACCEPT [0:0]\n:FORWARD ACCEPT [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT", false);
    // iptables-legacy: an admin's `iptables -t mangle -S` left an empty
    // mangle table, printed first, in the order the namespace used it.
    legacy_empty_mangle_first(r"*mangle\n:PREROUTING ACCEPT [0:0]\n:INPUT ACCEPT [0:0]\n:FORWARD ACCEPT [0:0]\n:OUTPUT ACCEPT [0:0]\n:POSTROUTING ACCEPT [0:0]\nCOMMIT\n*filter\n:INPUT ACCEPT [0:0]\n:FORWARD DROP [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT", true);
    // The control: a mangle table that holds a rule still counts.
    mangle_with_a_rule(r"*mangle\n:PREROUTING ACCEPT [0:0]\n:INPUT ACCEPT [0:0]\n:FORWARD ACCEPT [0:0]\n:OUTPUT ACCEPT [0:0]\n:POSTROUTING ACCEPT [0:0]\n-A PREROUTING -j MARK --set-xmark 0x1/0xffffffff\nCOMMIT\n*filter\n:INPUT ACCEPT [0:0]\n:FORWARD DROP [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT", false);
    // And so does one with a policy that is not ACCEPT.
    raw_with_drop_policy(r"*raw\n:PREROUTING DROP [0:0]\n:OUTPUT ACCEPT [0:0]\nCOMMIT\n*filter\n:INPUT ACCEPT [0:0]\n:FORWARD DROP [0:0]\n:OUTPUT ACCEPT [0:0]\n-A FORWARD -d 10.0.0.0/8 -i cpvm-tap -m comment --comment cpvm:rfc1918-10 -j DROP\nCOMMIT", false);
});

fn a_firewall_read_that_fails_never_reads_back_as_a_match(failing: &str) {
    // The same read fails in the scratch namespace and in the live one. With
    // its output taken as it came, both reduce to the same headings, which
    // match: the guard would save that as golden and raise the link.
    let out = run(
        &[
            READBACK,
            r##"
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
"##,
        ]
        .concat(),
        &[failing],
    );
    if failing == "none" {
        assert_eq!(out.split_lines(), ["MATCH", "FINGERPRINT"]);
    } else {
        if failing == "ip -o link show" {
            assert_eq!(out.split_lines(), ["MATCH", "NO-FINGERPRINT"]);
        } else {
            assert_eq!(out.split_lines(), ["DIFF", "NO-FINGERPRINT"]);
        }
    }
}

cases!(a_firewall_read_that_fails_never_reads_back_as_a_match {
    none("none");
    iptables_save("iptables-save");
    ip6tables_save("ip6tables-save");
    nft_s("nft -s");
    ip_o_link_show("ip -o link show");
});

fn a_host_read_that_fails_fails_the_render_and_the_overlap_check(failing: &str) {
    // The host's addresses and its routes feed the fence's drops and the
    // overlap check. Piped straight into a filter, a failed read reads as
    // none: a fence with drops missing, a network with no overlap.
    let body = r#"
FAILING=$1
eval "stub_$(declare -f ip)"
ip() { [ "$*" != "$FAILING" ] || return 1; stub_ip "$@"; }
render_ns_rules >/dev/null && echo RENDERED || echo NO-RENDER
net_conflict 10.213.0 >/dev/null && echo CHECKED || echo NOT-CHECKED
"#;
    let out = bash(
        &[&desktop_render(), body].concat(),
        &script(),
        &["1", failing],
        &[],
    );
    if failing == "none" {
        assert_eq!(out.split_lines(), ["RENDERED", "CHECKED"]);
    } else {
        if failing == "-4 -o addr show" {
            assert_eq!(out.split_lines(), ["NO-RENDER", "CHECKED"]);
        } else {
            assert_eq!(out.split_lines(), ["NO-RENDER", "NOT-CHECKED"]);
        }
    }
}

cases!(a_host_read_that_fails_fails_the_render_and_the_overlap_check {
    none("none");
    failing_4_o_addr_show("-4 -o addr show");
    failing_4_route_show_table_all("-4 route show table all");
});

#[test]
fn a_render_iptables_cannot_restore_never_reads_back() {
    let out = run(&[READBACK, r#"
LIVE=$CHECKED
ip() { case "$*" in *iptables-restore) cat >/dev/null; return 2 ;; "netns "*) echo "ip $*" >>"$CALLS" ;; esac; }
ns_filter_matches "$RENDER" >/dev/null && echo MATCH || echo DIFF; cat "$CALLS"
"#].concat(), &[]);
    assert_eq!(
        out.split_lines(),
        [
            "DIFF",
            "ip netns del cashpilot-vm-check",
            "ip netns add cashpilot-vm-check",
            "ip netns del cashpilot-vm-check"
        ]
    );
}

fn a_legacy_table_order_or_an_empty_table_is_not_drift(extra: &str, cut: bool) {
    // The golden copy holds nat before filter. The live save, on
    // iptables-legacy, lists filter first and an empty raw table that someone
    // touched. Neither moves a packet, so the guest stays connected; a raw
    // table with a rule in it is drift.
    let out = run(
        r#"
EXTRA=$1; GUARD_LOCKED=1; load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }
ns_ready() { :; }; guest_in_ns() { :; }; host_rules_ensure() { :; }; tap_up() { :; }; net_up() { :; }
link_cut() { echo CUT; }; link_connect() { :; }; apply_ns_rules() { :; }
render_ns_rules() { echo rules; }; echo rules >"$STATE/fence.rules"
printf '## links\nlo\n## iptables\n*nat\n:PREROUTING ACCEPT \nCOMMIT\n*filter\n:FORWARD DROP \nCOMMIT\n## iptables-legacy\n' >"$STATE/fence.golden"
ns_fingerprint() {
  printf '## links\nlo\n## iptables\n*filter\n:FORWARD DROP \nCOMMIT\n*raw\n:PREROUTING ACCEPT \n%s\nCOMMIT\n*nat\n:PREROUTING ACCEPT \nCOMMIT\n## iptables-legacy\n' "$EXTRA"
}
rc=0; guard_pass 2>/dev/null || rc=$?; echo "rc=$rc"
"#,
        &[extra],
    );
    if cut {
        assert!(out.contains("CUT"), "{out}");
    } else {
        // A pass that fails early cuts nothing either, so it must end well too.
        assert_eq!(out.split_lines(), ["rc=0"]);
    }
}

cases!(a_legacy_table_order_or_an_empty_table_is_not_drift {
    output_accept_not_cut(":OUTPUT ACCEPT ", false);
    a_output_j_accept_cut("-A OUTPUT -j ACCEPT", true);
});

#[test]
fn the_golden_copy_holds_iptables_own_reading_never_the_live_one() {
    let out = run(
        r#"
GUARD_LOCKED=1; load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }
ns_ready() { :; }; guest_in_ns() { :; }; host_rules_ensure() { :; }; link_cut() { :; }; link_connect() { :; }
apply_ns_rules() { :; }; ns_base_ok() { :; }
ns_fingerprint() { printf '## links\nlo\n## iptables\nTHE-LIVE-SAVE\n'; }
ns_filter_matches() { printf '## iptables\nFROM-THE-SCRATCH-NAMESPACE\n'; }
guard_pass; cat "$STATE/fence.golden"
"#,
        &[],
    );
    assert_eq!(
        out.split_lines(),
        [
            "## links",
            "lo",
            "## iptables",
            "FROM-THE-SCRATCH-NAMESPACE"
        ]
    );
}

#[test]
fn a_route_that_takes_the_guests_network_later_cuts_it() {
    let body = ["eval \"$(declare -f net_conflict | sed 's/^net_conflict/real_net_conflict/')\"\n", GUARD_DESKTOP, r#"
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
"#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(out[..3], ["first rc=0", "then rc=1", "cut"]);
    assert!(out[3].contains("10.213.0.0/29"));
}

#[test]
fn the_host_rules_go_back_before_the_render_that_needs_them() {
    // The egress lookup leaves through the host's NAT. After a firewall reload
    // flushed it, a pass that renders first could never look the IP up again,
    // and so never reach the repair at its end.
    let out = run(
        r#"
CALLS=$(mktemp); GUARD_LOCKED=1; load_conf() { :; }; CONF=$(mktemp); RUN_DIR=$(mktemp -d); log() { :; }
ns_ready() { :; }; guest_in_ns() { :; }; link_cut() { :; }; link_connect() { :; }; tap_up() { :; }
host_rules_ensure() { touch "$RUN_DIR/nat"; echo ensure >>"$CALLS"; }
render_ns_rules() { [ -e "$RUN_DIR/nat" ] || return 1; echo rules; }
echo rules >"$STATE/fence.rules"; echo g >"$STATE/fence.golden"; ns_fingerprint() { echo g; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"
"#,
        &[],
    );
    assert_eq!(out.words(), ["rc=0", "ensure", "ensure"]);
}

fn the_guard_stops_a_guest_that_runs_outside_the_fences_namespace(desktop: bool) {
    let body = [GUARD_DESKTOP, r#"
DESKTOP=$1; touch "$T/up"; path_inputs() { echo p; }
guest_in_ns() { [ -e "$T/gone" ]; }
link_cut() { rm -f "$T/up"; touch "$T/gone"; echo cut >>"$CALLS"; }
rc=0; guard_pass || rc=$?; echo "rc=$rc"; cat "$CALLS"; sed -n 's/.*"reason": "\([^"]*\)".*/\1/p' "$RUN_DIR/fence.json"
"#].concat();
    let out = super::lab::desktop(&body, &[if desktop { "1" } else { "0" }])
        .ok()
        .split_lines();
    assert_eq!(
        out,
        [
            "rc=1",
            "cut",
            "the guest ran outside the fence's network namespace, so it was stopped"
        ]
    );
}

cases!(the_guard_stops_a_guest_that_runs_outside_the_fences_namespace {
    desktop(true);
    server(false);
});

#[test]
fn a_guard_cannot_raise_the_link_while_net_up_repairs_the_host_rules_under_its_cut() {
    // net-up proves a cut and stalls before it flushes CPVM-FWD. A guard pass
    // that runs meanwhile does its own repair and raises the link. When net-up
    // goes on, it flushes the chain with the guest connected.
    let body = r#"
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
"#;
    let out = two_process(body, true, &[]).split_lines();
    assert!(!out.is_empty(), "net-up never flushed a chain");
    assert_eq!(set_of(&out), set_of(&["A flush down"]), "{out:?}");
}

fn a_cut_never_waits_on_a_busy_fence_lock_before_the_tap_goes_down(cutter: &str) {
    // Another process holds the fence lock with the tap up (a pass stuck in
    // host_rules_ensure behind iptables -w). A network change, or any cut,
    // must lower the tap before it waits for the lock at all, not after even
    // a short wait. The cutter says when it starts a wait, so the order is
    // read from the events, never from a clock: the first one must be the
    // tap going down. A net-changed cut of a connected guest is recorded for
    // the page, although the tap already reads down by the time it has the lock.
    let body = [SIGNAL_DOWN, r#"
CUTTER=$1; echo 5 >"$RUN_DIR/cut.count"; echo 3 >"$RUN_DIR/gen"; echo A >"$RUN_DIR/path.inputs"; echo B >"$T/net"
echo ok >"$RUN_DIR/guard.state"; hold
child 'flock() { [ "$1" != -w ] || echo waiting >"$T/main.fifo"; command flock "$@"; }; '"$CUTTER"' || true' >/dev/null 2>&1 &
C=$!
# 20 s only bounds a cutter that never signals at all; the check is the order.
if read -r -t 20 msg <&4; then echo "FIRST $msg"; else echo "NOTHING in 20s"; fi
echo go >&5; wait "$H"; wait "$C" || true
sed -n 's/.*"reason": "\([^"]*\)".*/RECORDED \1/p' "$RUN_DIR/last_cut.json" 2>/dev/null || true
"#].concat();
    let out = two_process(&body, true, &[cutter]).split_lines();
    let want = [
        lines!["FIRST down"],
        if cutter == "cmd_net_changed" {
            lines!["RECORDED the network changed"]
        } else {
            Vec::<String>::new()
        },
    ]
    .concat();
    assert_eq!(out, want, "{out:?}");
}

cases!(a_cut_never_waits_on_a_busy_fence_lock_before_the_tap_goes_down {
    cmd_net_changed("cmd_net_changed");
    link_cut("link_cut");
});

fn a_network_event_during_a_pass_makes_it_render_again_even_when_the_network_reads_as_before(
    event: &str,
) {
    // The network changes during the render and comes back before netwatch
    // reads it: the inputs and gen then read as the pass noted them, but the
    // render may have read the network in between. The event count it noted
    // moved, so it must render again before it connects. The control: no
    // event, one render.
    let body = [GUARD_DESKTOP, r#"
EVENT=$1; path_inputs() { echo p; }
render_ns_rules() {
  echo render >>"$CALLS"
  if [ "$EVENT" = yes ] && [ ! -e "$T/flapped" ]; then touch "$T/flapped"; echo "ab 1" >"$RUN_DIR/net.events"; fi
  echo rules
}
guard_pass; cat "$CALLS"
"#].concat();
    let out = desktop(&body, &[event]).ok().words();
    assert_eq!(
        out,
        if event == "yes" {
            lines!["render", "render", "connect"]
        } else {
            lines!["render", "connect"]
        },
        "{out:?}"
    );
}

cases!(a_network_event_during_a_pass_makes_it_render_again_even_when_the_network_reads_as_before {
    yes("yes");
    no("no");
});

#[test]
fn a_systemctl_stop_holds_while_another_process_holds_the_fence_lock() {
    // A guard pass can hold the fence lock for many seconds (the host's rules
    // repair). A `systemctl stop` meanwhile must still hold: its ExecStop
    // never waits on that lock to record anything.
    let body = [
        LIFE,
        SYSTEMD,
        r#"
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
"#,
    ]
    .concat();
    let out = desktop(&body, &[&script_path()]).ok().split_lines();
    assert_eq!(
        out,
        ["before running=1", "after running=0 state=inactive"],
        "{out:?}"
    );
}

fn guest_run_starts_only_over_a_tap_that_reads_down_or_up_and_fenced(
    tap: &str,
    golden: &str,
    cut: &str,
    want: &str,
) {
    // An explicit allowlist: down, or up with the golden match. Any other
    // reading of the tap (a failed read, a value tap_state never meant to
    // give) is no proof the link is closed.
    let body = [
        GUEST_RUN,
        r#"
TAPV=$1; echo "$2" >"$STATE/fence.golden"; CUT=$3; ns_ready() { :; }; ns_exists() { :; }
echo down >"$T/tap"
link_cut() { [ "$CUT" = ok ] || return 1; echo down >"$T/tap"; }
case "$TAPV" in down|up) echo "$TAPV" >"$T/tap" ;; *) tap_state() { echo "$TAPV"; } ;; esac
rc=0; (guest_run --daemonize) 2>/dev/null || rc=$?
grep -q launch "$CALLS" && echo launch || echo refused
desired_read
"#,
    ]
    .concat();
    let out = desktop(&body, &[tap, golden, cut]).ok().split_lines();
    assert_eq!(out[0], want, "{out:?}");
    // guest_run never writes the desired state, a refused start included:
    // only `cashpilot-vm start` and `stop` do (Unraid).
    assert_eq!(out[1], "none", "{out:?}");
    if tap == "up" && golden == "other" && cut == "ok" {
        assert!(
            desktop(&[&body, "cat \"$CALLS\"\n"].concat(), &[tap, golden, cut])
                .ok()
                .contains("launch tap=down")
        );
    }
}

cases!(guest_run_starts_only_over_a_tap_that_reads_down_or_up_and_fenced {
    down_g_ok_launch("down", "g", "ok", "launch");
    up_g_ok_launch("up", "g", "ok", "launch");
    // cut first, then started down
    up_other_ok_launch("up", "other", "ok", "launch");
    up_other_fails_refused("up", "other", "fails", "refused");
    unreadable_g_ok_refused("unreadable", "g", "ok", "refused");
    tap_empty_g_ok_refused("", "g", "ok", "refused");
    dormant_g_ok_refused("dormant", "g", "ok", "refused");
});

fn a_desktop_stop_without_the_fence_lock_leaves_its_marker_and_no_unit_job(lock: &str) {
    // Stop and Start write the marker and ask systemd for the unit under the
    // fence lock, so the last one wins. A Stop that cannot take the lock
    // lowers the link and fails: no stop job a Start could race. Its marker stays,
    // so the next pass does not connect the guest the owner wanted stopped.
    let body = r#"
LOCK=$1; log() { :; }; warn() { :; }; write_status() { :; }; link_cut() { :; }; sleep() { :; }
nsx() { echo "nsx $*" >>"$T/calls"; }
systemctl() { echo "systemctl $*" >>"$T/calls"; [ "$1" != show ] || echo inactive; }
[ "$LOCK" = held ] || link_lock() { return 1; }
rc=0; desktop_stop || rc=$?
echo "rc=$rc marker=$([ -e "$STATE/stopped" ] || [ -e "$RUN_DIR/stopped" ] && echo yes || echo no)"
grep -v ' show ' "$T/calls"
"#;
    let out = desktop(body, &[lock]).ok().split_lines();
    if lock == "held" {
        assert_eq!(
            out,
            [
                "rc=0 marker=yes",
                "nsx ip link set cpvm-tap down",
                "systemctl disable -q --now --no-block cashpilot-vm.service"
            ],
            "{out:?}"
        );
    } else {
        assert_eq!(
            out,
            [
                lines!["rc=1 marker=yes"],
                vec!["nsx ip link set cpvm-tap down".to_string(); 2]
            ]
            .concat(),
            "{out:?}"
        );
    }
}

cases!(a_desktop_stop_without_the_fence_lock_leaves_its_marker_and_no_unit_job {
    held("held");
    times_out("times-out");
});

fn fence_rewrite_transition_failure_injection(fail: &str) {
    // Fence rewrite transition (guard_check): inject failure at lock-lost,
    // staging write, and rename; previous fence stays intact (before commit),
    // no .new staging files remain, and guest never connects.
    let body = r#"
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
"#;
    let out = desktop(body, &[fail]).ok().split_lines();
    assert_eq!(out[0], "rc=1", "{out:?}");
    assert!(out.has("RULES=old-rules"), "{out:?}");
    if fail != "rename-rules-fails" {
        assert!(out.has("GOLDEN=old-golden"), "{out:?}");
    }
    assert!(out.has("CONNECTED=0"), "{out:?}");
    assert!(out.has("NEW_FILES=0"), "{out:?}");
}

cases!(fence_rewrite_transition_failure_injection {
    lock_lost("lock-lost");
    stage_rules_fails("stage-rules-fails");
    stage_golden_fails("stage-golden-fails");
    rename_golden_fails("rename-golden-fails");
    rename_rules_fails("rename-rules-fails");
});

fn fence_rewrite_keeps_rules_and_golden_on_same_revision_after_rules_commit_failure(case: &str) {
    // Finding 4922452621 (Major): if committing fence.rules fails after
    // fence.golden was committed, rollback must restore the previous golden (or
    // mark the publish incomplete so the next pass re-renders) so a return to
    // the old inputs never traps drift repair against a mismatched golden.
    let body = r#"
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
"#;
    let out = desktop(body, &[case]).ok().split_lines();
    assert_eq!(out[0], "rc1=1 tap1=down", "{out:?}");
    assert_eq!(out[1], "rc2=0 tap2=up", "{out:?}");
    assert_eq!(out[2], "rules=OLD_RULES", "{out:?}");
    assert_eq!(out[3], "golden=BASE/OLD_FILTER/", "{out:?}");
}

cases!(fence_rewrite_keeps_rules_and_golden_on_same_revision_after_rules_commit_failure {
    restore_ok("restore-ok");
    restore_fails("restore-fails");
});

#[test]
fn astra4_failed_fence_prepare_preserves_inherited_publishing_marker() {
    // Astra 4 (P1): a recovery pass that fails during _fence_rewrite_prepare
    // must NOT delete an inherited $STATE/fence.publishing marker left by an
    // earlier crash.
    let body = r#"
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
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(out, ["rc=1", "MARKER=kept"], "{out:?}");
}

#[test]
fn a_hung_pass_cuts_the_guest_while_the_fence_lock_is_held() {
    // What hangs may hold the fence lock: the link goes down without it.
    let body = [
        &guard_run(),
        r#"
( flock 8; touch "$T/held"; sleep 20 ) 8>"$RUN_DIR/link.lock" & holder=$!
until [ -e "$T/held" ]; do sleep 0.05; done
flock() { [ "$1" != -w ] || { shift 2; set -- -w 1 "$@"; }; command flock "$@"; }
guest_cut_now "it hung"
[ -e "$T/up" ] && echo UP || echo DOWN; cat "$CALLS"; command kill "$holder"
"#,
    ]
    .concat();
    assert_eq!(
        desktop(&body, &[]).ok().split_lines(),
        ["DOWN", "lower", "lower", "recorded it hung"]
    );
}

#[test]
fn a_server_pass_over_a_matching_fence_keeps_the_link_when_host_rules_fail() {
    let body = [&guard_run(), r#"
DESKTOP=0; units_refresh() { :; }; host_rules_ensure() { return 1; }; guest_restart_if_wanted() { :; }
rc=0; guard_pass || rc=$?; echo "rc=$rc ok=$GUARD_FENCE_OK $([ -e "$T/up" ] && echo UP || echo DOWN)"
"#].concat();
    assert_eq!(desktop(&body, &[]).ok().split_lines(), ["rc=1 ok=1 UP"]);
}

#[test]
fn dockers_rules_above_ours_do_not_open_the_desktop_fence() {
    // Docker puts its jumps at the top of filter FORWARD at each start, and an
    // ACCEPT there ends that table. The drops are in mangle too, which comes
    // first in both iptables backends and which Docker does not write to.
    let body = r#"
guest_path() { echo "eth0 192.168.1.1"; }; fence_dest_drops() { echo 192.168.1.10/32; }
host_chain_rules_desktop filter-CPVM-FWD >"$T/a"; host_chain_rules_desktop mangle-CPVM-FWD | sed 's/-j RETURN$/-j ACCEPT/' >"$T/b"
cmp -s "$T/a" "$T/b" && [ -s "$T/a" ] && echo same; grep -c 'j REJECT' "$T/b" || true
printf '%s\n' "${HOST_CHAINS_DESKTOP[@]}"
"#;
    let out = desktop(body, &[]).ok().split_lines();
    assert_eq!(out[..2], ["same", "0"], "{out:?}");
    assert!(out[2..].has("mangle CPVM-FWD FORWARD"), "{out:?}");
}

fn a_rule_in_the_other_iptables_backend_is_drift(where_: &str) {
    let body = r#"
has() { case "$1" in iptables-legacy-save | ip6tables-legacy-save | iptables-nft-save | ip6tables-save) return 0 ;; esac; return 1; }
ip() { case "$*" in *" ${HIT}-save") echo "*filter"; echo ":FORWARD ACCEPT [1:2]"; [ ! -e "$T/rule" ] || echo "-A FORWARD -j ACCEPT"; echo COMMIT ;; esac; }
HIT=$1; a=$(ns_filter_sections x); touch "$T/rule"; b=$(ns_filter_sections x)
fp_same "$a" "$a" && echo same; fp_same "$b" "$a" && echo same || echo drift
grep -c '^## ' <<<"$a"
"#;
    assert_eq!(
        desktop(body, &[where_]).ok().split_lines(),
        ["same", "drift", "6"]
    );
}

cases!(a_rule_in_the_other_iptables_backend_is_drift {
    iptables_legacy("iptables-legacy");
    ip6tables_legacy("ip6tables-legacy");
    iptables_nft("iptables-nft");
});

#[test]
fn a_fence_checked_by_an_older_script_is_written_again_not_read_as_drift() {
    let body = [GUARD_DESKTOP, r#"
printf '## links\n## iptables\n## ip6tables\n' >"$STATE/fence.golden"; touch "$T/up"
path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { :; }
ns_base_ok() { :; }; apply_ns_rules() { :; }; now() { printf '## iptables\n## ip6tables\n## iptables-legacy\n'; }
ns_fingerprint() { echo '## links'; now; }; ns_filter_matches() { now; }
log() { echo "log $*"; }
guard_pass; grep -c legacy "$STATE/fence.golden"; guard_pass; grep -c connect "$CALLS"
"#].concat();
    let out = desktop(&body, &[]).ok().split_lines();
    assert_eq!(
        out,
        [
            "log the fence was checked by an older script; fence rewritten; connected",
            "1",
            "1"
        ],
        "{out:?}"
    );
}

fn the_fence_empties_every_iptables_backend_also_without_nft(nft: bool) {
    let body = r#"
NFT=$1; has() { case "$1" in nft) [ "$NFT" = yes ] ;; esac; }; link_lock() { :; }; ns_backend_empty() { echo "$1"; }; nsx() { :; }
echo x >"$T/rules"; apply_ns_rules "$T/rules"
"#;
    let out = desktop(body, &[if nft { "yes" } else { "no" }])
        .ok()
        .words();
    assert_eq!(
        out,
        [
            "iptables-legacy",
            "ip6tables-legacy",
            "iptables-nft",
            "ip6tables-nft"
        ]
    );
}

cases!(the_fence_empties_every_iptables_backend_also_without_nft {
    nft(true);
    not_nft(false);
});

fn a_raise_and_an_emergency_cut_exclude_each_other(case: &str) {
    // inside: the raise comes after the cut read the link as down and before it
    // told anyone. begun: the raise was under way when the cut came. hangs: that
    // raise does not end while the cut waits, so only a guest that is gone is cut.
    let body = [RAISE_AND_CUT, r#"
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
"#].concat();
    let out = desktop(&body, &[case]).ok().split_lines();
    assert_eq!(out[0], "after the cut: down", "{out:?}");
    assert!(out[1].starts_with("at the end: down "), "{out:?}");
    assert!(out[1].ends_with(r#""state": "failed""#), "{out:?}");
    let told = out
        .iter()
        .find(|ln| ln.starts_with("tells"))
        .unwrap()
        .to_string();
    assert_eq!(out.has("killed"), case == "hangs", "{out:?}");
    if case == "hangs" {
        assert_eq!(told, "tells unreadable, the link is down", "{out:?}");
    } else {
        assert_eq!(told, "tells down, the link is down", "{out:?}");
    }
    if case == "inside" {
        assert!(
            !out.has("up"),
            "the raise waited for the cut, and then it was refused"
        );
        assert!(out[1].contains("raise=2"), "{out:?}");
    }
}

cases!(a_raise_and_an_emergency_cut_exclude_each_other {
    inside("inside");
    begun("begun");
    hangs("hangs");
});

fn a_cut_that_cannot_have_the_fence_lock_excludes_a_raise_too(cut: &str) {
    // The pass that raises holds the fence lock. The cut lowers the link first and
    // counts right after it: a raise that ends between the two must not stay.
    let body = [RAISE_AND_CUT, r#"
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
"#].concat();
    assert_eq!(
        desktop(&body, &[cut]).ok().split_lines(),
        ["down raise=2", "0"]
    );
}

cases!(a_cut_that_cannot_have_the_fence_lock_excludes_a_raise_too {
    net_changed("net-changed");
    link_cut("link-cut");
});

#[test]
fn a_desktop_stop_that_cannot_get_the_fence_lock_leaves_its_marker() {
    let body = [FAILING, r#"DESKTOP=1; link_lock() { return 1; }; rc=0; desktop_stop 2>/dev/null || rc=$?; stop_held && echo "held $rc $(cat "$T/tap")" "#].concat();
    assert_eq!(desktop(&body, &[]).ok().trim(), "held 1 down");
}

fn a_drift_repair_without_the_guests_network_fails_the_pass(desktop: &str) {
    let body = [GUARD_DESKTOP, r#"
DESKTOP=$1; touch "$T/up"; path_inputs() { echo A; }; status_path_json() { echo '{}'; }; path_json_ok() { [ "${1:0:1}" = "{" ]; }; units_refresh() { :; }
ns_fingerprint() { if [ -e "$T/written" ]; then echo g; else echo drifted; fi; }; apply_ns_rules() { touch "$T/written"; }; net_up() { return 1; }
rc=0; guard_pass || rc=$?; echo "rc=$rc $(tap_state)"; grep -o '"state": "[a-z]*"' "$RUN_DIR/fence.json"
"#].concat();
    assert_eq!(
        super::lab::desktop(&body, &[desktop]).ok().split_lines(),
        ["rc=1 down", r#""state": "failed""#]
    );
}

cases!(a_drift_repair_without_the_guests_network_fails_the_pass {
    desktop_1("1");
    desktop_0("0");
});
