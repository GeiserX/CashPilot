//! Runs the scripts of the tunnel image (tunnel/) for a SOCKS5 or HTTP proxy, with stand-ins for
//! the network tools and for the clock. Each check also runs on a broken copy of the script.
use crate::{
    shell::{Lab, Ran, text},
    tunnel::{Tunnel, at, chain, container, in_lab},
};
use cashpilot_tools_docs::{re, read};
use std::{
    os::unix::net::UnixListener,
    process::Command,
    thread,
    time::{Duration, Instant},
};

fn script(name: &str) -> String {
    read(&format!("tunnel/{name}"))
}

/// The script with a mistake in it. The check must see it.
fn broken(script: &str, good: &str, bad: &str) -> String {
    assert!(script.contains(good), "the script has no longer: {good}");
    script.replacen(good, bad, 1)
}

/// From `start` to the first `end` after it, both included.
fn part<'a>(script: &'a str, start: &str, end: &str) -> &'a str {
    let from = script.find(start).unwrap_or_else(|| panic!("no {start}"));
    let length = script[from..]
        .find(end)
        .unwrap_or_else(|| panic!("no {end}"));
    &script[from..from + length + end.len()]
}

/// How long the worker waits for /run/ready, in seconds.
fn ready_timeout() -> u64 {
    let worker = read("rust/apps/worker/src/proxy_tunnel/mod.rs");
    let wait = re(r"READY_TIMEOUT: Duration = Duration::from_secs\((\d+)\)");
    wait.captures(&worker).expect("the wait of the worker")[1]
        .parse()
        .expect("seconds")
}

fn run(lab: &Lab, script: &str, env: &[(&str, &str)]) -> Ran {
    let folder = lab.text("");
    lab.run(
        "sh",
        script,
        "",
        &[env, &[("LAB", folder.as_str())]].concat(),
    )
}

fn tool(lab: &Lab, name: &str, body: &str) {
    lab.tool(name, &format!("#!/bin/sh\n{body}\n"));
}

/// The container of a tunnel to a SOCKS5 proxy at 203.0.113.5:1080.
fn proxy(changes: &[(&'static str, &str)]) -> Lab {
    let settings = [
        ("kind", "socks5"),
        ("proxy_scheme", "socks5"),
        ("proxy_ip", "203.0.113.5"),
        ("proxy_port", "1080"),
    ];
    container(&[&settings[..], changes].concat())
}

const TO_THE_PROXY: &str = r#"oifname "eth0" ip daddr 203.0.113.5 tcp dport 1080 accept"#;

// --- The firewall.

/// A run up to the routes. `nft`: "match" counts the test connection on the rule that names the
/// cgroup of the tunnel, "silent" never counts one, "no-cgroup" refuses that rule, and "refuse"
/// takes the closing table only.
fn firewall(lab: &Lab, script: &str, nft: &str) -> Tunnel {
    tool(
        lab,
        "nft",
        r#"if [ "$1" != -f ]; then
    [ "$NFT" != match ] || exec sed 's/counter/counter packets 1 bytes 60/' "$LAB/loaded"
    exec cat "$LAB/loaded"
fi
echo "nft ${2##*/}" >> "$LAB/commands"
case "$NFT ${2##*/}" in
"refuse cp-tunnel.nft") exit 1 ;;
no-cgroup*) ! grep -q cgroupv2 "$2" || exit 1 ;;
esac
cp "$2" "$LAB/loaded"
cp "$2" "$LAB/${2##*/}""#,
    );
    let (head, _) = script
        .split_once("# 3: routes and the tunnel process.")
        .expect("the routes");
    let head = in_lab(lab, head) + "\necho set up\n";
    Tunnel::run(lab, &head, &[("NFT", nft)])
}

/// Without it the earner could open its own session to the proxy and ask for the network of the
/// proxy host.
#[test]
fn only_the_sockets_of_the_tunnel_reach_the_proxy() {
    let tunnel = firewall(&proxy(&[]), &script("cp-tunnel"), "match");
    tunnel.is_up();
    let out = tunnel.chain("out");
    assert!(out[0].ends_with("policy drop;"), "{}", out[0]);
    let real: Vec<_> = out
        .iter()
        .filter(|line| line.contains(r#"oifname "eth0""#))
        .collect();
    assert!(!real.is_empty());
    for rule in real {
        assert!(rule.contains("socket cgroupv2 level"), "{rule}");
    }
    assert!(
        !tunnel.ran.err.contains("directly too"),
        "{}",
        tunnel.ran.err
    );
}

#[test]
fn a_kernel_that_cannot_match_the_cgroup_gets_the_older_rule() {
    let whole = script("cp-tunnel");
    for nft in ["no-cgroup", "silent"] {
        let tunnel = firewall(&proxy(&[]), &whole, nft);
        tunnel.is_up();
        let out = tunnel.chain("out");
        assert!(out[0].ends_with("policy drop;"), "{}", out[0]);
        at(&out, TO_THE_PROXY);
        assert!(!tunnel.rules.contains("cgroupv2"), "{}", tunnel.rules);
        let warning = "can reach the proxy directly too";
        assert!(tunnel.ran.err.contains(warning), "{}", tunnel.ran.err);

        let never = broken(&whole, r#"if [ -z "$cg_matches" ]; then"#, "if false; then");
        let tunnel = firewall(&proxy(&[]), &never, nft);
        assert!(!tunnel.chain("out").iter().any(|line| line == TO_THE_PROXY));
    }
}

#[test]
fn a_tunnel_whose_rules_are_refused_stays_closed() {
    let whole = script("cp-tunnel");
    let tunnel = firewall(&proxy(&[]), &whole, "refuse");
    tunnel.is_closed();
    assert!(tunnel.ran.err.contains("refusing to start"));

    let goes_on = broken(
        &whole,
        "        load_rules || die",
        "        load_rules || echo",
    );
    assert!(firewall(&proxy(&[]), &goes_on, "refuse").ran.ok());
}

fn gate(changes: &[(&'static str, &str)]) -> Lab {
    let lab = proxy(&[&[("gate", "1")], changes].concat());
    let addresses = text(&lab.at("addresses"));
    let copy = "3: eth1    inet 10.99.0.2/24 scope global eth1\n";
    lab.file("addresses", &(addresses + copy));
    lab
}

/// Whether the private ranges are dropped before the copy gets its way into the tunnel.
fn private_ranges_stay_closed(forward: &[String]) -> bool {
    let place = |wanted: &dyn Fn(&str) -> bool| forward.iter().position(|line| wanted(line));
    let drop = place(&|line| {
        line.starts_with(r#"iifname "eth1" oifname "tun0" ip daddr { 100.64.0.0/10"#)
            && line.contains("192.168.0.0/16")
            && line.ends_with("drop")
    });
    let accept = place(&|line| line == r#"iifname "eth1" oifname "tun0" accept"#);
    matches!((drop, accept), (Some(drop), Some(accept)) if drop < accept)
}

#[test]
fn a_gate_sends_its_copy_into_the_tunnel_and_nowhere_else() {
    let whole = script("cp-tunnel");
    let tunnel = firewall(&gate(&[]), &whole, "match");
    tunnel.is_up();
    let forward = tunnel.chain("gate_forward");
    assert_eq!(
        forward[0],
        "type filter hook forward priority 0; policy drop;"
    );
    at(
        &forward,
        r#"iifname "tun0" oifname "eth1" ct state established,related accept"#,
    );
    assert!(private_ranges_stay_closed(&forward), "{forward:#?}");
    assert!(
        !forward
            .iter()
            .any(|line| line.contains(r#"oifname "eth0""#))
    );
    // tun2proxy answers any source, and the copy sends its lookups to its own resolver.
    for never in ["gate_nat", "gate_dns"] {
        assert!(!tunnel.rules.contains(never), "{}", tunnel.rules);
    }
    at(
        &tunnel.chain("out"),
        r#"oifname "eth1" ip protocol icmp accept"#,
    );

    let open = broken(&whole, "\n$INNER_DENY\n", "\n");
    let tunnel = firewall(&gate(&[]), &open, "match");
    assert!(!private_ranges_stay_closed(&tunnel.chain("gate_forward")));
}

#[test]
fn a_tunnel_that_is_no_gate_forwards_nothing() {
    let tunnel = firewall(&proxy(&[]), &script("cp-tunnel"), "match");
    tunnel.is_up();
    for never in ["gate_forward", r#"oifname "eth1""#] {
        assert!(!tunnel.rules.contains(never), "{}", tunnel.rules);
    }
}

#[test]
fn a_gate_without_forwarding_or_without_a_copy_never_starts() {
    let whole = script("cp-tunnel");
    let lab = gate(&[]);
    lab.file("ip_forward", "0\n");
    let tunnel = firewall(&lab, &whole, "match");
    tunnel.is_closed();
    assert!(tunnel.ran.err.contains("without IP forwarding"));

    let tunnel = firewall(&proxy(&[("gate", "1")]), &whole, "match");
    tunnel.is_closed();
    let why = "no interface on its copy's network";
    assert!(tunnel.ran.err.contains(why), "{}", tunnel.ran.err);
}

/// The commands, with each read of a setting among them.
fn first_steps(script: &str) -> (Lab, Vec<String>) {
    let lab = proxy(&[]);
    tool(
        &lab,
        "cat",
        r#"case "$*" in *cashpilot-secret*) echo "read ${1##*/}" >> "$LAB/commands" ;; esac
exec /bin/cat "$@""#,
    );
    tool(&lab, "stat", "echo tmpfs");
    let tunnel = firewall(&lab, script, "match");
    tunnel.is_up();
    (lab, tunnel.commands)
}

/// An earner that somebody starts into it by hand could otherwise send from the address of the
/// computer until the settings are read.
#[test]
fn the_network_is_closed_before_anything_is_read() {
    let whole = script("cp-tunnel");
    let (lab, commands) = first_steps(&whole);
    assert_eq!(commands[0], "nft cp-tunnel-closed.nft", "{commands:?}");
    assert!(commands.contains(&"read kind".to_owned()), "{commands:?}");
    assert!(commands.iter().any(|line| line.starts_with("ip ")));
    let loads: Vec<_> = commands
        .iter()
        .filter(|line| line.starts_with("nft "))
        .collect();
    assert_eq!(loads, ["nft cp-tunnel-closed.nft", "nft cp-tunnel.nft"]);

    let closed = text(&lab.at("cp-tunnel-closed.nft"));
    for name in ["out", "in"] {
        let rules = chain(&closed, name);
        assert_eq!(rules.len(), 1, "{closed}");
        assert!(rules[0].ends_with("policy drop;"), "{closed}");
    }
    // The real rules take the place of this table in one step.
    let real = text(&lab.at("cp-tunnel.nft"));
    for rules in [&closed, &real] {
        assert!(rules.starts_with("table inet cashpilot\ndelete table inet cashpilot\n"));
    }
    at(&chain(&real, "out"), TO_THE_PROXY);

    let late = broken(&whole, "nft -f /run/cp-tunnel-closed.nft || {", "true || {");
    assert_ne!(first_steps(&late).1[0], "nft cp-tunnel-closed.nft");
}

#[test]
fn a_network_that_cannot_be_closed_stops_the_run() {
    let lab = proxy(&[]);
    tool(&lab, "nft", "exit 1");
    let ran = run(&lab, &in_lab(&lab, &script("cp-tunnel")), &[]);
    assert_eq!(ran.code, Some(1));
    assert!(ran.err.contains("refusing to start"), "{}", ran.err);
    assert_eq!(lab.lines("commands"), [""; 0]);
}

/// The whole script, until its tunnel process ends. `exit` is the address that the probe sees.
fn whole_run(script: &str, exit: &str) -> (Lab, Ran) {
    let lab = proxy(&[]);
    tool(&lab, "stat", "echo tmpfs");
    tool(&lab, "timeout", "shift\nexec \"$@\"");
    tool(&lab, "getent", "exit 0");
    tool(&lab, "sleep", "exec /bin/sleep 0.05");
    tool(&lab, "cp-watch", "exec /bin/sleep 5");
    tool(
        &lab,
        "cp-probe",
        // The tunnel process starts in the background. Without it there is no way out.
        r#"grep -q "^tun2proxy" "$LAB/commands" || exit 1
echo probe >> "$LAB/commands"
printf '{"ip":"%s","country":"NL"}\n' "$EXIT""#,
    );
    tool(
        &lab,
        "tun2proxy-bin",
        r#"echo "tun2proxy $*" >> "$LAB/commands"
i=0
until [ -s "$LAB/run/ready" ] || [ "$(grep -c probe "$LAB/commands")" -ge 5 ] || [ "$i" -ge 400 ]; do
    i=$((i + 1))
    /bin/sleep 0.05
done"#,
    );
    let ran = run(&lab, &in_lab(&lab, script), &[("EXIT", exit)]);
    assert_eq!(ran.code, Some(1), "{}", ran.err);
    assert!(ran.err.contains("the tunnel process exited"), "{}", ran.err);
    (lab, ran)
}

/// The worker starts an earner when it sees /run/ready.
#[test]
fn a_tunnel_is_ready_after_its_rules_and_only_with_another_address() {
    let whole = script("cp-tunnel");
    let (lab, _) = whole_run(&whole, "203.0.113.50");
    let commands = lab.lines("commands");
    let rules = at(&commands, "nft cp-tunnel.nft");
    let process = commands.iter().position(|line| {
        line == "tun2proxy --tun tun0 --proxy socks5://203.0.113.5:1080 --dns over-tcp --exit-on-fatal-error --verbosity warn"
    });
    let process = process.unwrap_or_else(|| panic!("{commands:#?}"));
    assert!(rules < process, "{commands:#?}");
    assert_eq!(
        text(&lab.at("run/ready")),
        "{\"ip\":\"203.0.113.50\",\"country\":\"NL\"}\n"
    );

    // The address of the computer itself: the settings of `container`.
    let own = "198.51.100.1";
    let (lab, ran) = whole_run(&whole, own);
    assert!(!lab.at("run/ready").exists());
    assert!(ran.err.contains("this box's own address"), "{}", ran.err);

    let blind = broken(&whole, r#" && [ "$exit_ip" != "$OWN_IP" ]"#, "");
    assert!(whole_run(&blind, own).0.at("run/ready").exists());
}

// --- Names. A proxy that refuses port 53 resolves them itself.

/// For one step without the deadline: it gets its full time.
const FULL_TIME: &str = "cap() { echo \"$1\"; }\n";

fn refuses(whole: &str) -> &str {
    part(whole, "    proxy_refuses_dns() {", "\n    }\n")
}

fn names_loop(whole: &str) -> &str {
    let all = part(whole, "    start_tun2proxy over-tcp\n", "\n    done\n");
    all.trim_start_matches("    start_tun2proxy over-tcp\n")
}

/// `first` is the exit code of curl for a request through the proxy. `out` and `code` are what
/// curl 8 says for a request to port 53: 97 is a refusal, 28 no answer in time, 56 and 52 a close.
fn refuses_port_53(whole: &str, scheme: &str, first: &str, out: &str, code: &str) -> bool {
    let lab = Lab::new();
    tool(
        &lab,
        "curl",
        r#"case "$*" in *:53/*) printf %s "$OUT"; exit "$CODE" ;; esac
exit "$FIRST""#,
    );
    let script = format!(
        "read_key() {{ [ \"$1\" != proxy_scheme ] || echo {scheme}; }}\n{FULL_TIME}\
         PROXY_IP=203.0.113.5 PROXY_PORT=1080 DNS_TARGET=1.1.1.1\n{}\nproxy_refuses_dns\n",
        refuses(whole)
    );
    run(
        &lab,
        &script,
        &[("FIRST", first), ("OUT", out), ("CODE", code)],
    )
    .ok()
}

#[test]
fn a_proxy_that_works_but_refuses_port_53_is_told_apart() {
    let whole = script("cp-tunnel");
    for (scheme, out, code) in [
        ("socks5", "0.000000", "97"),
        ("socks5", "0.000000", "28"),
        ("http", "403", "56"),
        ("http", "000", "28"),
        ("http", "000", "52"),
    ] {
        assert!(
            refuses_port_53(&whole, scheme, "0", out, code),
            "{scheme} {out} {code}"
        );
        // A proxy that is down.
        assert!(
            !refuses_port_53(&whole, scheme, "7", out, code),
            "{scheme} {out} {code}"
        );
    }
    for (scheme, out, code) in [
        ("socks5", "0.005044", "28"),
        ("socks5", "0.008344", "56"),
        ("http", "200", "52"),
        ("http", "200", "28"),
    ] {
        assert!(
            !refuses_port_53(&whole, scheme, "0", out, code),
            "{scheme} {out} {code}"
        );
    }

    let down = broken(&whole, r#"[ -n "$live" ] || return 1"#, "");
    assert!(refuses_port_53(&down, "http", "7", "000", "28"));
    let open = broken(&whole, "*[1-9]*) return 1", "*[1-9]*) return 0");
    assert!(refuses_port_53(&open, "socks5", "0", "0.005044", "28"));
}

/// A clock that goes on by `step` seconds at each look.
fn ticking(lab: &Lab, step: u64) {
    lab.file("clock", "0");
    tool(
        lab,
        "date",
        &format!("t=$(cat \"$LAB/clock\")\necho $((t + {step})) > \"$LAB/clock\"\necho \"$t\""),
    );
}

/// The names that the script asks for while it waits for DNS. The resolver knows `known`.
fn names_asked(whole: &str, known: &str, step: u64) -> Vec<String> {
    let lab = Lab::new();
    ticking(&lab, step);
    tool(
        &lab,
        "getent",
        "echo \"$2\" >> \"$LAB/asked\"\ncase \" $KNOWN \" in *\" $2 \"*) exit 0 ;; esac\nexit 2",
    );
    tool(&lab, "timeout", "shift\nexec \"$@\"");
    tool(&lab, "sleep", "exit 0");
    let script = format!(
        "{FULL_TIME}proxy_refuses_dns() {{ return 1; }}\n/bin/sleep 30 &\nTPID=$!\n{}kill $TPID\n",
        names_loop(whole)
    );
    let ran = run(&lab, &script, &[("KNOWN", known)]);
    assert!(ran.ok(), "{}", ran.err);
    lab.lines("asked")
}

#[test]
fn the_wait_for_names_ends_with_the_first_answer_or_after_15_seconds() {
    let whole = script("cp-tunnel");
    let all = ["api.ipify.org", "ifconfig.me", "icanhazip.com"];
    assert_eq!(names_asked(&whole, &all.join(" "), 1), all[..1]);
    assert_eq!(
        names_asked(&whole, "ifconfig.me icanhazip.com", 1),
        all[..2]
    );
    assert_eq!(names_asked(&whole, "", 4), all);

    let long = broken(
        &whole,
        "end=$(($(date +%s) + 15))",
        "end=$(($(date +%s) + 45))",
    );
    assert!(names_asked(&long, "", 4).len() > all.len());
    let same = broken(&whole, r#"set -- "$@" "$name""#, r#"set -- "$name" "$@""#);
    assert_ne!(names_asked(&same, "ifconfig.me icanhazip.com", 1), all[..2]);
}

/// How tun2proxy is started again, for an HTTP proxy that refuses port 53. No name resolves.
/// `https` is what a request through the proxy does.
fn dns_modes(lab: &Lab, whole: &str, https: &str, env: &[(&str, &str)]) -> Vec<String> {
    ticking(lab, 1);
    tool(lab, "getent", "exit 2");
    tool(lab, "timeout", "shift\nexec \"$@\"");
    tool(lab, "sleep", "exit 0");
    tool(lab, "ip", "exit 0");
    tool(
        lab,
        "curl",
        &format!("case \"$*\" in *:53/*) printf 403; exit 56 ;; esac\n{https}"),
    );
    let script = format!(
        "read_key() {{ [ \"$1\" != proxy_scheme ] || echo http; }}\n{FULL_TIME}\
         PROXY_IP=203.0.113.5 PROXY_PORT=3128 DNS_TARGET=1.1.1.1\n\
         start_tun2proxy() {{ echo \"$1\" >> \"$LAB/modes\"; /bin/sleep 30 & TPID=$!; }}\n\
         {}\n/bin/sleep 30 &\nTPID=$!\n{}kill $TPID\n",
        refuses(whole),
        names_loop(whole)
    );
    let ran = run(lab, &script, env);
    assert!(ran.ok(), "{}", ran.err);
    lab.lines("modes")
}

#[test]
fn a_proxy_that_blocks_one_of_the_sites_still_resolves_the_names() {
    let blocks =
        r#"for site in $BLOCKED; do case "$*" in *"https://$site/"*) exit 7 ;; esac; done"#;
    let modes =
        |whole: &str, blocked: &str| dns_modes(&Lab::new(), whole, blocks, &[("BLOCKED", blocked)]);
    let whole = script("cp-tunnel");
    assert_eq!(modes(&whole, "api.ipify.org"), ["virtual"]);
    // A proxy that carries nothing is down, and keeps DNS over TCP.
    assert_eq!(
        modes(&whole, "api.ipify.org ifconfig.me icanhazip.com"),
        [""; 0]
    );

    let one = broken(
        &whole,
        "for e in api.ipify.org ifconfig.me icanhazip.com; do",
        "for e in api.ipify.org; do",
    );
    assert_eq!(modes(&one, "api.ipify.org"), [""; 0]);
}

/// Each site that does not answer costs 6 seconds. One after the other they would use up the time
/// that the worker waits.
#[test]
fn the_sites_are_asked_at_the_same_time() {
    // Each request waits for the two others. Only the last site answers. One that waits in vain
    // says so. The script asks again after that, and then the files of all three are there.
    let waits = r#"case "$*" in
*https://api.ipify.org/*) own=1 ;;
*https://ifconfig.me/*) own=2 ;;
*) own=3 ;;
esac
: > "$LAB/asked-$own"
i=0
while [ "$i" -lt "$TURNS" ]; do
    i=$((i + 1))
    if [ -e "$LAB/asked-1" ] && [ -e "$LAB/asked-2" ] && [ -e "$LAB/asked-3" ]; then
        [ "$own" = 3 ]
        exit
    fi
    /bin/sleep 0.05
done
echo "$own" >> "$LAB/alone"
exit 1"#;
    let alone = |whole: &str, turns: &str| {
        let lab = Lab::new();
        let modes = dns_modes(&lab, whole, waits, &[("TURNS", turns)]);
        (modes, lab.lines("alone"))
    };
    let whole = script("cp-tunnel");
    assert_eq!(alone(&whole, "400"), (vec!["virtual".to_owned()], vec![]));

    let in_turn = broken(
        &whole,
        r#"pids="$pids $!""#,
        r#"pids="$pids $!"; wait "$!""#,
    );
    assert_eq!(alone(&in_turn, "4").1, ["1", "2"]);
}

// --- The time to /run/ready, on a clock that only a stand-in moves.

/// The clock, and a curl with `cases` for its URL. Any other request uses all the time it gets.
fn stopped_clock(lab: &Lab, start: u64, probe: &str, cases: &str) {
    lab.file("clock", &start.to_string());
    let nap = "nap() { echo $(($(cat \"$LAB/clock\") + $1)) > \"$LAB/clock\"; }\n";
    tool(lab, "date", "cat \"$LAB/clock\"");
    tool(lab, "sleep", &format!("{nap}nap \"$1\""));
    tool(lab, "timeout", "export LIMIT=\"$1\"\nshift\nexec \"$@\"");
    tool(lab, "getent", &format!("{nap}nap \"$LIMIT\"\nexit 2"));
    tool(
        lab,
        "curl",
        &format!(
            "{nap}{}case \"$*\" in\n{cases}\nesac\nnap \"$m\"\n\
             case \"$*\" in *:53/*) printf 000 ;; esac\nexit 28",
            r#"m=
prev=
for a in "$@"; do
    case "$prev" in -m | --max-time) m=$a ;; esac
    prev=$a
done
now=$(cat "$LAB/clock")
"#
        ),
    );
    lab.tool("cp-probe", probe);
}

fn clock(lab: &Lab) -> u64 {
    text(&lab.at("clock")).trim().parse().expect("seconds")
}

/// The deadline of cp-tunnel, and its wait for an exit.
fn until_ready(lab: &Lab, whole: &str) -> String {
    lab.folder("run");
    let deadline = part(whole, "DEADLINE=", "\n}\n");
    let probe = part(whole, "probe_until_ready() {", "\n}\n");
    in_lab(lab, &format!("OWN_IP=198.51.100.1\n{deadline}{probe}"))
}

/// When the slowest proxy that works is ready. It refuses port 53, the first two sites never
/// answer, the third needs 4 seconds, and the site that knows the country never answers.
fn slowest_proxy(whole: &str) -> u64 {
    let lab = Lab::new();
    stopped_clock(
        &lab,
        0,
        &script("cp-probe"),
        r#"*" -x "*https://icanhazip.com/* | *" -x "*https://ifconfig.me/*) exit 0 ;;
*"https://icanhazip.com") if [ "$m" -ge 4 ]; then nap 4; echo 203.0.113.7; exit 0; fi ;;"#,
    );
    let script = format!(
        "read_key() {{ [ \"$1\" != proxy_scheme ] || echo http; }}\n\
         PROXY_IP=203.0.113.5 PROXY_PORT=3128 DNS_TARGET=1.1.1.1\n{}\
         start_tun2proxy() {{ echo \"$1\" >> \"$LAB/modes\"; /bin/sleep 30 & TPID=$!; }}\n\
         {}\n/bin/sleep 30 &\nTPID=$!\n{}probe_until_ready && cat \"$LAB/clock\" > \"$LAB/ready_at\"\n\
         kill $TPID\n",
        until_ready(&lab, whole),
        refuses(whole),
        names_loop(whole)
    );
    let ran = run(&lab, &script, &[]);
    assert!(ran.ok(), "{}", ran.err);
    assert_eq!(lab.lines("modes"), ["virtual"]);
    assert!(text(&lab.at("run/ready")).contains(r#""ip":"203.0.113.7""#));
    text(&lab.at("ready_at")).trim().parse().expect("seconds")
}

#[test]
fn the_slowest_proxy_that_works_is_ready_while_the_worker_waits() {
    let whole = script("cp-tunnel");
    assert!(slowest_proxy(&whole) < ready_timeout());
    let no_deadline = broken(&whole, "$(date +%s) + 40", "$(date +%s) + 400");
    assert!(slowest_proxy(&no_deadline) >= ready_timeout());
}

/// The first attempt ends at the deadline without an answer. The second one has 5 seconds.
#[test]
fn a_second_attempt_is_still_ready_while_the_worker_waits() {
    let whole = script("cp-tunnel");
    let ready_at = |probe: &str| {
        let lab = Lab::new();
        let cases = r#"*https://api.ipify.org*) if [ "$now" -ge 41 ]; then nap 1; echo 203.0.113.7; exit 0; fi ;;"#;
        stopped_clock(&lab, 0, probe, cases);
        let wait = until_ready(&lab, &whole);
        let script = wait.replace(
            "probe_until_ready() {",
            "echo 20 > \"$LAB/clock\"\nprobe_until_ready() {",
        );
        let ran = run(&lab, &(script + "probe_until_ready\n"), &[]);
        assert!(ran.ok(), "{}", ran.err);
        assert!(text(&lab.at("run/ready")).contains(r#""ip":"203.0.113.7""#));
        clock(&lab)
    };
    let probe = script("cp-probe");
    assert!(ready_at(&probe) < ready_timeout());
    assert!(ready_at(&no_grace(&probe)) >= ready_timeout());
}

/// A probe that takes its full time again as soon as the deadline is over.
fn no_grace(probe: &str) -> String {
    broken(probe, r#"[ "$left" -lt -5 ]"#, r#"[ "$left" -lt 1 ]"#)
}

// --- cp-probe says from which address the traffic leaves.

/// Runs the probe at `start` with a deadline at 40. It gives its answer and the time at its end.
fn probe(script: &str, start: u64, cases: &str, body: &str) -> (String, u64) {
    let lab = Lab::new();
    stopped_clock(&lab, start, script, cases);
    let ran = run(
        &lab,
        "exec cp-probe",
        &[("CP_DEADLINE", "40"), ("BODY", body)],
    );
    (ran.out, clock(&lab))
}

/// What the probe makes of `body` from the first site. The second site gives 203.0.113.7. Nobody
/// waits any more at 46, so each request has its full time.
fn exit_for(script: &str, body: &str, code: u8) -> String {
    let cases = format!(
        "*https://api.ipify.org*) printf \"$BODY\"; exit {code} ;;\n\
         *https://ifconfig.me/ip*) echo 203.0.113.7; exit 0 ;;"
    );
    let (out, _) = probe(script, 46, &cases, body);
    let ip = re(r#""ip":"([^"]*)""#);
    let found = ip.captures(&out).unwrap_or_else(|| panic!("{body}: {out}"));
    found[1].to_owned()
}

const SECOND: &str = "203.0.113.7";

/// An error page cut down to its hex letters is no exit, and neither is a part of an address.
#[test]
fn only_a_whole_address_is_an_exit() {
    let shipped = script("cp-probe");
    for body in [
        "e",
        "deadbeef",
        "1.2.3",
        "1.2.3.4.5",
        "256.1.1.1",
        "1..2.3",
        "1234.1.1.1",
        ":::",
        "1:::2",
        "1::2::3",
        ":1::2",
        "1::2:",
        "1:2:3",
        "12345::1",
        "1:2:3:4:5:6:7:8:9",
        "1:2:3:4:5:6:7:8::",
        "::1:2:3:4:5:6:7:8",
        "1:2:3:4::5:6:7:8",
        "203.0.113.007",
        "01.2.3.4",
        "::ffff:1.2.3",
        "::ffff:1.2.3.04",
        "::ffff:1.2.3.4.5",
        "1:2:3:4:5:6:7:1.2.3.4",
        "1.2.3.4::",
        // More than an address.
        r"198.51.100.7\n8",
        "<p>198.51.100.7</p>",
        "ip=198.51.100.7",
        "198.51.100.7 198.51.100.8",
        "198.51.100.7 8",
        r"198.51.100.7\t8",
        "2001:db8::7 8",
    ] {
        assert_eq!(
            exit_for(&shipped, &format!("{body}\\n"), 0),
            SECOND,
            "{body}"
        );
    }
    // What follows the first 64 characters counts too.
    for body in [
        format!("198.51.100.7{}x\\n", " ".repeat(60)),
        format!("198.51.100.7{}8", r"\n".repeat(54)),
    ] {
        assert_eq!(exit_for(&shipped, &body, 0), SECOND, "{body}");
    }
    for body in [
        "198.51.100.8",
        "0.0.0.0",
        "2001:db8::7",
        "::1",
        "fe80::",
        "2001:db8:0:0:0:0:0:7",
        "::",
        "1:2:3:4:5:6:7::",
        "::2:3:4:5:6:7:8",
        "1:2:3::5:6:7:8",
        "100.0.0.1",
        "::ffff:203.0.113.7",
        "::1.2.3.4",
        "1:2:3:4:5:6:1.2.3.4",
    ] {
        assert_eq!(exit_for(&shipped, &format!("{body}\\n"), 0), body);
    }
    for body in [
        r"198.51.100.7\r\n",
        r" \t198.51.100.7 \n\n",
        r"\n198.51.100.7",
    ] {
        assert_eq!(exit_for(&shipped, body, 0), "198.51.100.7", "{body}");
    }

    let takes_all = broken(
        &shipped,
        r#"is_ip "$ip" && break"#,
        r#"[ -n "$ip" ] && break"#,
    );
    assert_eq!(exit_for(&takes_all, "e", 0), "e");
    let joins = broken(
        &shipped,
        r#"ip=$(trim "$raw")"#,
        r#"ip=$(printf %s "$raw" | tr -d ' \n')"#,
    );
    assert_eq!(exit_for(&joins, "198.51.100.7 8", 0), "198.51.100.78");
}

/// 18 is a connection that was cut, 28 one that used up its time.
#[test]
fn a_part_of_an_answer_is_no_exit() {
    let shipped = script("cp-probe");
    for code in [18, 28] {
        assert_eq!(exit_for(&shipped, "203.0.113.75", 0), "203.0.113.75");
        assert_eq!(exit_for(&shipped, "198.51.100.1", code), SECOND);
        let hides = broken(&shipped, "|| echo '!'", "|| true");
        assert_eq!(exit_for(&hides, "198.51.100.1", code), "198.51.100.1");
    }
}

/// The worker waits 5 seconds longer than the deadline of the script. An exit found in them must
/// be written in them.
#[test]
fn the_probe_ends_while_the_worker_waits() {
    // The first site and the one for the country never answer. The second one needs a second.
    let cases = r#"*https://ifconfig.me/ip*) if [ "$m" -ge 1 ]; then nap 1; echo 203.0.113.7; exit 0; fi ;;"#;
    let shipped = script("cp-probe");
    for start in 30..43 {
        let (out, end) = probe(&shipped, start, cases, "");
        assert!(out.contains(r#""ip":"203.0.113.7""#), "{start}: {out}");
        assert!(end < ready_timeout(), "{start}: {end}");
    }
    assert!(probe(&no_grace(&shipped), 41, cases, "").1 >= ready_timeout());
}

#[test]
fn the_country_gets_its_full_time_when_nobody_waits() {
    let cases = r#"*https://api.ipify.org*) echo 203.0.113.7; exit 0 ;;
*ipinfo.io*) if [ "$m" -ge 8 ]; then echo ES; exit 0; fi ;;"#;
    let (out, _) = probe(&script("cp-probe"), 46, cases, "");
    assert_eq!(out, r#"{"ip":"203.0.113.7","country":"ES"}"#);
}

// --- The end of a run. 86 tells the worker that the watchdog stopped the tunnel.

/// cp-tunnel from the start of its watchdog, with `watch` as cp-watch and `process` as the tunnel.
fn supervised(whole: &str, watch: &str, process: &str) -> (Ran, bool) {
    let lab = Lab::new();
    lab.file("run/ready", "{}");
    tool(&lab, "cp-watch", watch);
    let (_, end) = whole
        .split_once("# 5: every rule is loaded")
        .expect("the end of the script");
    let script = format!(
        "die() {{ echo \"cp-tunnel: $*\" >&2; exit 1; }}\n{process} &\nTPID=$!\n#{}",
        in_lab(&lab, end)
    );
    (run(&lab, &script, &[]), lab.at("run/ready").exists())
}

#[test]
fn a_tunnel_ends_with_its_watchdog() {
    let whole = script("cp-tunnel");
    let (ran, ready) = supervised(&whole, "exit 0", "sleep 30");
    assert_eq!(ran.code, Some(1), "{}", ran.err);
    assert!(ran.err.contains("the watchdog exited"), "{}", ran.err);
    assert!(!ready);

    let trip = ": > \"$LAB/run/tripped\"\nrm -f \"$LAB/run/ready\"\nkill \"$1\"\nexit 86";
    let (ran, ready) = supervised(&whole, trip, "sleep 30");
    assert_eq!(ran.code, Some(86), "{}", ran.err);
    assert!(!ready);

    let (ran, _) = supervised(&whole, "sleep 5", "sleep 1");
    assert_eq!(ran.code, Some(1));
    assert!(ran.err.contains("the tunnel process exited"), "{}", ran.err);

    let alone = broken(
        &whole,
        r#"if ! kill -0 "$WPID" 2>/dev/null && [ ! -f /run/tripped ]; then"#,
        "if false; then",
    );
    let (ran, ready) = supervised(&alone, "exit 0", "sleep 2");
    assert!(ready && !ran.err.contains("the watchdog exited"));
}

/// Waits until the watchdog runs and then does what a stop does. `watch` is its process.
fn stopped(whole: &str, tripped: bool, watch: &str, process: &str) -> Option<i32> {
    let lab = Lab::new();
    lab.folder("run");
    if tripped {
        lab.file("run/tripped", "");
    }
    let leave = in_lab(&lab, part(whole, "leave() {", "\n}\n"));
    let script = format!(
        "set -eu\nKIND=socks5\n{leave}{process}\n{watch} &\nWPID=$!\n\
         until [ -e \"$LAB/watching\" ]; do sleep 0.01; done\nleave\n"
    );
    run(&lab, &script, &[]).code
}

/// The worker would start the other copies again after a stop that looks like any other.
#[test]
fn a_stop_during_a_trip_says_that_it_was_a_trip() {
    let watch = r#"sh -c ': > "$LAB/watching"; exec sleep 30'"#;
    // It is in the middle of its trip and writes it down as it ends.
    let trips = r#"sh -c 'trap "sleep 0.3; : > \"$LAB/run/tripped\"; exit 86" TERM; : > "$LAB/watching"; while :; do sleep 0.05; done'"#;
    let process = "sleep 30 &\nTPID=$!";
    // The trip stopped the process of the tunnel already.
    let gone = "true &\nTPID=$!\nwait \"$TPID\"";
    for name in ["cp-tunnel", "cp-inner"] {
        let whole = script(name);
        // cp-inner has no process of its own.
        let process = if name == "cp-inner" { ":" } else { process };
        assert_eq!(stopped(&whole, true, watch, process), Some(86), "{name}");
        assert_eq!(stopped(&whole, false, trips, process), Some(86), "{name}");
        assert_eq!(stopped(&whole, true, watch, gone), Some(86), "{name}");
        assert_eq!(stopped(&whole, false, watch, process), Some(0), "{name}");

        let leave = part(&whole, "leave() {", "\n}\n");
        let hides = broken(leave, "[ -f /run/tripped ] && exit 86", "");
        assert_eq!(stopped(&hides, true, watch, process), Some(0), "{name}");
        let hurries = broken(leave, r#"wait "$WPID" 2>/dev/null || true"#, "");
        assert_eq!(stopped(&hurries, false, trips, process), Some(0), "{name}");
    }
    let whole = script("cp-tunnel");
    let fails = broken(
        &whole,
        r#"kill "$TPID" 2>/dev/null || true
    [ -f"#,
        r#"kill "$TPID" 2>/dev/null
    [ -f"#,
    );
    assert_ne!(stopped(&fails, true, watch, gone), Some(86));
}

/// Without it the device stays in the tailnet, and the next start gets the name "<name>-1".
#[test]
fn a_stopped_tailscale_tunnel_logs_out() {
    let logs_out = |whole: &str| {
        let lab = Lab::new();
        lab.folder("run/ts");
        let _socket = UnixListener::bind(lab.at("run/ts/ts.sock")).expect("a socket");
        tool(&lab, "timeout", "shift\nexec \"$@\"");
        tool(&lab, "tailscale", "echo \"$*\" >> \"$LAB/commands\"");
        let (_, rest) = whole.split_once("\nleave() {").expect("leave");
        let (leave, _) = rest.split_once("# 3: routes").expect("the routes");
        let script = format!(
            "set -eu\nKIND=tailscale\nleave() {{{}: > \"$LAB/waiting\"\nwhile :; do sleep 0.05; done\n",
            in_lab(&lab, leave)
        );
        let folder = lab.text("");
        let mut running = lab.start("sh", &script, "", &[("LAB", &folder)]);
        let end = Instant::now() + Duration::from_secs(10);
        while !lab.at("waiting").exists() {
            assert!(Instant::now() < end, "it does not start");
            thread::sleep(Duration::from_millis(10));
        }
        let pid = running.0.id().to_string();
        let stop = Command::new("kill").arg(pid).status().expect("kill");
        assert!(stop.success());
        let ran = lab.finish(&mut running);
        let logout = format!("--socket={} logout", lab.text("run/ts/ts.sock"));
        ran.ok() && lab.lines("commands") == [logout]
    };
    let whole = script("cp-tunnel");
    assert!(logs_out(&whole));
    assert!(!logs_out(&broken(&whole, "\ntrap leave TERM INT\n", "\n")));
}

// --- cp-inner: the side of an isolated copy.

/// Docker's own resolver is the one way out of that network that does not go to the gate: before
/// 25.0.5 Docker forwarded a lookup from the computer itself (CVE-2024-29018).
fn closes_dockers_resolver(whole: &str) -> bool {
    // Only a WireGuard file names a resolver of its own.
    let lab = proxy(&[("gate_ip", "10.99.0.2"), ("wg_dns", "")]);
    let (head, _) = whole.split_once("# A deploy waits 45 s").expect("the wait");
    let copy = Tunnel::run(&lab, &in_lab(&lab, head), &[]);
    assert!(copy.ran.ok(), "{}", copy.ran.err);
    let spec = read("rust/crates/tunnel-spec/src/lib.rs");
    let resolver = re(r#"INNER_DNS: &str = "([0-9.]+)";"#);
    let resolver = &resolver.captures(&spec).expect("the resolver")[1];
    let lookup =
        |protocol: &str| format!("ip daddr 127.0.0.11 {protocol} dport 53 dnat ip to {resolver}");
    let drops = |hook: &str| {
        [
            format!("type filter hook {hook} priority 0; policy accept;"),
            "ip daddr 127.0.0.11 drop".to_owned(),
        ]
    };
    // -150 is before 0: a lookup gets its new address before the drop.
    copy.chain("dns")
        == [
            "type nat hook output priority -150; policy accept;".to_owned(),
            lookup("udp"),
            lookup("tcp"),
        ]
        && copy.chain("out") == drops("output")
        // A raw packet on lo never sees the output chain.
        && copy.chain("in") == drops("input")
}

#[test]
fn an_isolated_copy_cannot_use_the_resolver_of_docker() {
    let whole = script("cp-inner");
    assert!(closes_dockers_resolver(&whole));
    for (good, bad) in [
        ("DNS_TARGET=1.1.1.1", "DNS_TARGET=9.9.9.9"),
        ("output priority -150", "output priority 10"),
        (
            "input priority 0; policy accept;\n        ip daddr 127.0.0.11 drop",
            "input priority 0; policy accept;",
        ),
    ] {
        assert!(
            !closes_dockers_resolver(&broken(&whole, good, bad)),
            "{bad}"
        );
    }
}

/// The start of each probe of cp-inner and its deadline. Each one fails after 10 seconds.
fn inner_probes(whole: &str) -> Vec<(u64, u64)> {
    let lab = Lab::new();
    lab.folder("run");
    stopped_clock(
        &lab,
        1000,
        "#!/bin/sh\necho \"$(cat \"$LAB/clock\") $CP_DEADLINE\" >> \"$LAB/probes\"\nsleep 10\nexit 1\n",
        "",
    );
    let wait = in_lab(&lab, part(whole, "START=$(date +%s)", "\ndone\n"));
    let ran = run(&lab, &format!("OWN_IP=198.51.100.9\n{wait}"), &[]);
    assert!(ran.ok(), "{}", ran.err);
    let times = lab.lines("probes").into_iter().map(|line| {
        let (start, end) = line.split_once(' ').expect("two times");
        let after = |time: &str| time.parse::<u64>().expect("seconds") - 1000;
        (after(start), after(end))
    });
    times.collect()
}

#[test]
fn a_probe_of_an_isolated_copy_ends_while_the_worker_waits() {
    let whole = script("cp-inner");
    let probes = inner_probes(&whole);
    let (early, late): (Vec<(u64, u64)>, Vec<_>) = probes
        .iter()
        .copied()
        .partition(|(start, _)| *start <= ready_timeout());
    assert_eq!(early[0].0, 0);
    assert!(early.iter().all(|(_, end)| *end == 40), "{probes:?}");
    assert!(!late.is_empty() && late.iter().all(|(start, end)| *start < 120 && *end == 120));

    let long = broken(&whole, "deadline=$WAIT", "deadline=$END");
    assert_eq!(inner_probes(&long)[0].1, 120);
}

// --- cp-watch.

/// cp-watch without the firewall, with a probe at each turn. `sleep` is a stand-in that ends the
/// watchdog after some turns: then it gives 0.
fn watch(lab: &Lab, script: &str, env: &[(&str, &str)]) -> Ran {
    let script = format!("set -- 0 egress\n{}", in_lab(lab, script));
    run(
        lab,
        &script,
        &[env, &[("CP_WATCH_PROBE_EVERY", "1")]].concat(),
    )
}

/// A watchdog whose probe leaves from the address of the computer. It gives its exit code and its
/// turns. With `lost`, the first probe cannot write its answer.
fn watch_a_leak(script: &str, lost: bool) -> (Option<i32>, String) {
    let lab = proxy(&[]);
    tool(
        &lab,
        "sleep",
        r#"n=$(cat "$LAB/turns" 2>/dev/null || echo 0)
echo $((n + 1)) > "$LAB/turns"
i=0
while [ -z "$LOST" ] && [ "$n" -gt 0 ] && [ ! -e "$LAB/run/cp-watch-probe.rc" ] && [ "$i" -lt 1000 ]; do
    i=$((i + 1))
    /bin/sleep 0.01
done
/bin/sleep 0.01
[ "$n" -lt 200 ]"#,
    );
    tool(&lab, "cp-probe", r#"echo '{"ip":"198.51.100.1"}'"#);
    tool(
        &lab,
        "mv",
        r#"if [ -n "$LOST" ] && [ ! -e "$LAB/lost" ]; then : > "$LAB/lost"; exit 1; fi
exec /bin/mv "$@""#,
    );
    let ran = watch(&lab, script, &[("LOST", if lost { "1" } else { "" })]);
    assert_eq!(ran.code == Some(86), lab.at("run/tripped").exists());
    (ran.code, lab.lines("turns").join(""))
}

#[test]
fn a_leak_stops_the_tunnel() {
    let whole = script("cp-watch");
    // The probe starts after the first turn and is read after the second.
    assert_eq!(watch_a_leak(&whole, false), (Some(86), "2".to_owned()));
    let blind = broken(&whole, r#"[ "$ip" = "$OWN_IP" ] && trip"#, "false && trip");
    assert_eq!(watch_a_leak(&blind, false).0, Some(0));
}

#[test]
fn a_probe_without_an_answer_does_not_end_the_checks() {
    let whole = script("cp-watch");
    assert_eq!(watch_a_leak(&whole, true).0, Some(86));
    let waits = broken(&whole, "\nSTALE=24\n", "\nSTALE=99999\n");
    assert_eq!(watch_a_leak(&waits, true).0, Some(0));
}

fn alive(pid: &str) -> bool {
    let state = Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .expect("ps");
    let state = String::from_utf8_lossy(&state.stdout).trim().to_owned();
    !state.is_empty() && !state.starts_with('Z')
}

/// How many probes that hang still run at the end, but for the newest one.
fn old_probes(script: &str) -> usize {
    let lab = proxy(&[]);
    tool(
        &lab,
        "sleep",
        r#"n=$(cat "$LAB/turns" 2>/dev/null || echo 0)
echo $((n + 1)) > "$LAB/turns"
/bin/sleep 0.01
[ "$n" -lt 80 ]"#,
    );
    tool(
        &lab,
        "cp-probe",
        "echo $$ >> \"$LAB/probes\"\nexec /bin/sleep 120",
    );
    let ran = watch(&lab, script, &[]);
    let probes = lab.lines("probes");
    let (_, old) = probes.split_last().expect("a probe");
    let end = Instant::now() + Duration::from_secs(1);
    let mut left = old.len();
    while left > 0 && Instant::now() < end {
        left = old.iter().filter(|pid| alive(pid)).count();
        thread::sleep(Duration::from_millis(50));
    }
    let _ = Command::new("kill").args(&probes).output();
    assert!(ran.ok(), "{}", ran.err);
    assert!(!old.is_empty(), "one probe only");
    left
}

#[test]
fn a_probe_that_hangs_is_stopped_before_the_next_one() {
    let whole = script("cp-watch");
    assert_eq!(old_probes(&whole), 0);
    let leaves = broken(&whole, r#"kill "${cpid:-}" 2>/dev/null; exit 1"#, "exit 1");
    assert!(old_probes(&leaves) > 0);
}

/// The firewall of a tunnel changes at the third turn.
fn watch_a_change(script: &str) -> (Option<i32>, bool) {
    let lab = proxy(&[]);
    lab.file("run/ready", "{}");
    tool(
        &lab,
        "sleep",
        r#"n=$(cat "$LAB/turns" 2>/dev/null || echo 0)
echo $((n + 1)) > "$LAB/turns"
[ "$n" -lt 9 ]"#,
    );
    tool(
        &lab,
        "nft",
        r#"[ "$*" = "-s list table inet cashpilot" ] || exit 1
echo "policy drop"
[ "$(cat "$LAB/turns" 2>/dev/null || echo 0)" -lt 3 ] || echo "oifname eth0 accept""#,
    );
    // macOS has no sha256sum.
    tool(&lab, "sha256sum", "exec cksum");
    let script = format!(
        "/bin/sleep 30 &\necho $! > \"$LAB/process\"\nset -- $! firewall\n{}",
        in_lab(&lab, script)
    );
    let ran = run(&lab, &script, &[]);
    assert_eq!(ran.code == Some(86), lab.at("run/tripped").exists());
    assert_eq!(ran.code == Some(86), !lab.at("run/ready").exists());
    let process = text(&lab.at("process"));
    let runs = alive(process.trim());
    let _ = Command::new("kill").arg(process.trim()).output();
    (ran.code, runs)
}

#[test]
fn a_changed_firewall_stops_the_tunnel() {
    let whole = script("cp-watch");
    assert_eq!(watch_a_change(&whole), (Some(86), false));
    let blind = broken(&whole, r#"[ "$now" = "$BASE" ] ||"#, "true ||");
    assert_eq!(watch_a_change(&blind), (Some(0), true));
}
