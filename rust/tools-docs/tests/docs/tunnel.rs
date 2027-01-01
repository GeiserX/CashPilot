//! Runs the scripts of the tunnel image (tunnel/) for a WireGuard file, with stand-ins for `ip`,
//! `wg`, `nft` and `curl`. They must let nothing leave from the address of the computer itself.
//! scripts/vpn_leak_test.sh tests the same rules in a real kernel. Every key here is invented.
use crate::shell::{Lab, Ran, text};
use cashpilot_tools_docs::read;
use std::{
    fs,
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn peer() -> String {
    "DAwM".repeat(10) + "DAw="
}

/// The settings that the worker writes for a WireGuard file, with `changes` in them.
fn settings(changes: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
    let private = "CwsL".repeat(10) + "Cws=";
    let conf = format!(
        "[Interface]\nPrivateKey = {private}\n\n[Peer]\nPublicKey = {}\n",
        peer()
    );
    let mut all = vec![
        ("kind", "wireguard".to_owned()),
        ("own_ip", "198.51.100.1".to_owned()),
        ("proxy_host", "vpn.example.net".to_owned()),
        ("proxy_ip", "203.0.113.9".to_owned()),
        ("proxy_port", "51820".to_owned()),
        ("wg_conf", conf),
        ("wg_peer_pub", peer()),
        ("wg_address", "10.64.12.7/32".to_owned()),
        ("wg_mtu", "1420".to_owned()),
        ("wg_dns", "10.64.0.1".to_owned()),
    ];
    for (name, value) in changes {
        all.retain(|(known, _)| known != name);
        all.push((name, (*value).to_owned()));
    }
    all
}

/// A container with these settings. Its /run is the folder `run`.
pub fn container(changes: &[(&'static str, &str)]) -> Lab {
    let lab = Lab::new();
    for (name, value) in settings(changes) {
        lab.file(&format!("run/cashpilot-secret/{name}"), &value);
    }
    lab.file("ip_forward", "1\n");
    lab.file(
        "addresses",
        "1: lo    inet 127.0.0.1/8 scope host lo\n2: eth0    inet 172.17.0.2/16 scope global eth0\n",
    );
    let tool = |name: &str, body: &str| lab.tool(name, &format!("#!/bin/sh\n{body}\n"));
    tool(
        "ip",
        r#"echo "ip $*" >> "$LAB/commands"
case "$*" in
*"-o addr"*) cat "$LAB/addresses" ;;
"-4 route show default") echo "default via 172.17.0.1 dev eth0" ;;
"-4 route get 172.17.0.1") echo "172.17.0.1 dev eth0 src 172.17.0.2" ;;
"-4 route get "*) echo "$4 via 172.17.0.1 dev eth0 src 172.17.0.2" ;;
"link add wg0 type wireguard") [ -z "${NO_MODULE:-}" ] || exit 2 ;;
esac"#,
    );
    tool("wg", r#"echo "wg $*" >> "$LAB/commands""#);
    tool("stat", "echo cgroup2fs");
    tool("curl", "exit 0");
    tool("cp-wg-hold", "exec sleep 5 >/dev/null 2>&1");
    tool(
        "nft",
        r#"[ "$1" = -f ] || exec cat "$LAB/loaded"
echo "nft ${2##*/}" >> "$LAB/commands"
cp "$2" "$LAB/loaded""#,
    );
    lab
}

/// The script up to `end`, with its /run in the lab.
fn script(lab: &Lab, name: &str, end: &str) -> String {
    let whole = read(&format!("tunnel/{name}"));
    let (head, _) = whole.split_once(end).expect("the end");
    in_lab(lab, head)
}

/// A part of a script, with its /run in the lab.
pub fn in_lab(lab: &Lab, script: &str) -> String {
    let run = lab.text("run");
    script
        .replace("/run/", &format!("{run}/"))
        .replace("/run\n", &format!("{run}\n"))
        .replace("/proc/sys/net/ipv4/ip_forward", &lab.text("ip_forward"))
}

const PROBE: &str = "# 4: ready only when";

/// A run of cp-tunnel up to its probe.
pub struct Tunnel {
    pub ran: Ran,
    pub commands: Vec<String>,
    pub rules: String,
}

impl Tunnel {
    fn start(lab: &Lab, env: &[(&str, &str)]) -> Self {
        let script = script(lab, "cp-tunnel", PROBE) + "\necho set up\nkill \"$TPID\"\n";
        Self::run(lab, &script, env)
    }

    pub fn run(lab: &Lab, script: &str, env: &[(&str, &str)]) -> Self {
        let folder = lab.text("");
        let ran = lab.run(
            "sh",
            script,
            "",
            &[env, &[("LAB", folder.as_str())]].concat(),
        );
        Self {
            ran,
            commands: lab.lines("commands"),
            rules: lab.lines("loaded").join("\n"),
        }
    }

    fn with(changes: &[(&'static str, &str)]) -> Self {
        let tunnel = Self::start(&container(changes), &[]);
        tunnel.is_up();
        tunnel
    }

    /// The container of an isolated copy sends everything through this one.
    fn gate(changes: &[(&'static str, &str)]) -> Self {
        let lab = container(&[changes, &[("gate", "1")]].concat());
        let addresses = text(&lab.at("addresses"));
        let copy = "3: eth1    inet 10.99.0.2/24 scope global eth1\n";
        lab.file("addresses", &(addresses + copy));
        let tunnel = Self::start(&lab, &[]);
        tunnel.is_up();
        tunnel
    }

    pub fn is_up(&self) {
        assert!(
            self.ran.ok() && self.ran.out.contains("set up"),
            "{}",
            self.ran.err
        );
    }

    pub fn is_closed(&self) {
        assert_eq!(self.ran.code, Some(1), "{}", self.ran.out);
        assert!(!self.ran.out.contains("set up"));
        let first = self.chain("out").first().cloned().unwrap_or_default();
        assert!(first.ends_with("policy drop;"), "{}", self.rules);
    }

    pub fn chain(&self, name: &str) -> Vec<String> {
        chain(&self.rules, name)
    }

    fn has(&self, command: &str) -> bool {
        self.commands.iter().any(|line| line == command)
    }
}

pub fn chain(rules: &str, name: &str) -> Vec<String> {
    let start = format!("chain {name} {{");
    let (_, rules) = rules.split_once(&start).unwrap_or_default();
    rules
        .lines()
        .map(str::trim)
        .take_while(|line| *line != "}")
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn at(lines: &[String], rule: &str) -> usize {
    let at = lines.iter().position(|line| line == rule);
    at.unwrap_or_else(|| panic!("no {rule}: {lines:#?}"))
}

/// The rule that drops what goes to the network of the VPN server.
fn private_ranges(lines: &[String]) -> usize {
    let drops = |line: &String| line.contains("10.0.0.0/8") && line.ends_with("drop");
    lines.iter().position(drops).expect("the rule")
}

// --- The firewall.

#[test]
fn only_the_packets_of_wireguard_leave_on_the_real_interface() {
    let out = Tunnel::with(&[]).chain("out");
    assert!(out[0].ends_with("policy drop;"), "{}", out[0]);
    let real: Vec<_> = out
        .iter()
        .filter(|line| line.contains(r#"oifname "eth0""#))
        .collect();
    assert_eq!(
        real,
        [r#"oifname "eth0" meta mark 0x43500 ip daddr 203.0.113.9 udp dport 51820 accept"#]
    );
}

#[test]
fn the_network_of_the_vpn_server_is_closed_but_for_its_resolver() {
    let out = Tunnel::with(&[]).chain("out");
    let accept = at(&out, r#"oifname "wg0" accept"#);
    let lookup = r#"oifname "wg0" ip daddr 10.64.0.1 meta l4proto { tcp, udp } th dport 53 accept"#;
    assert!(at(&out, lookup) < private_ranges(&out) && private_ranges(&out) < accept);
    assert!(at(&out, r#"oifname "wg0" meta nfproto ipv6 drop"#) < accept);
    let clamp = r#"oifname "wg0" tcp flags syn tcp option maxseg size set rt mtu"#;
    assert!(at(&out, clamp) < accept);
}

/// Docker's resolver is 127.0.0.11. On its default bridge a container asks that of the host.
#[test]
fn each_lookup_goes_to_the_resolver_through_the_vpn() {
    for (file, used) in [("10.64.0.1", "10.64.0.1"), ("", "1.1.1.1")] {
        let tunnel = Tunnel::with(&[("wg_dns", file)]);
        let dns = tunnel.chain("dns");
        at(
            &dns,
            &format!("ip daddr 127.0.0.11 udp dport 53 dnat ip to {used}"),
        );
        let port = "meta l4proto { tcp, udp } th dport 53";
        at(
            &dns,
            &format!("meta mark != 0x43500 {port} dnat ip to {used}"),
        );
        // The VPN server takes packets from the address of the tunnel only.
        let source = format!(r#"oifname "wg0" ip daddr {used} {port} masquerade"#);
        at(&tunnel.chain("dns_src"), &source);
        // The output chain still sees eth0 for it. The last chain sees where it really leaves.
        let out = tunnel.chain("out");
        let lookup = at(
            &out,
            &format!("ct status dnat ip daddr {used} {port} accept"),
        );
        let local = out
            .iter()
            .position(|line| line.starts_with(r#"oifname "lo""#));
        assert!(lookup < local.expect("the rule"));
        let guard = format!(r#"ct status dnat {port} oifname != "wg0" drop"#);
        at(&tunnel.chain("dns_guard"), &guard);
        assert_eq!(opens_a_resolver(&out), !file.is_empty());
    }
}

fn opens_a_resolver(out: &[String]) -> bool {
    out.iter()
        .any(|line| line.starts_with(r#"oifname "wg0""#) && line.contains("dport 53"))
}

/// The address of the VPN server and the computer's own network are reached outside the tunnel.
#[test]
fn a_resolver_that_the_vpn_cannot_reach_gives_way_to_a_public_one() {
    for (resolver, why) in [
        ("203.0.113.9", "the VPN server's own address"),
        ("172.17.0.1", "on this box's own network"),
    ] {
        let tunnel = Tunnel::with(&[("wg_dns", resolver)]);
        assert!(tunnel.ran.err.contains(why), "{}", tunnel.ran.err);
        let dns = tunnel.chain("dns").join("\n");
        assert!(
            dns.contains("dnat ip to 1.1.1.1") && !dns.contains(resolver),
            "{dns}"
        );
        assert!(!opens_a_resolver(&tunnel.chain("out")));
    }
}

/// These rules are for WireGuard only, and nothing in the environment can add one.
#[test]
fn a_proxy_gets_no_rule_of_wireguard() {
    let lab = container(&[("kind", "socks5")]);
    let script = script(&lab, "cp-tunnel", "# 3: routes and the tunnel process.");
    let env = ["DNS_ALL", "DNS_SRC", "DNS_OUT", "DNS_GUARD"].map(|name| (name, "planted"));
    let tunnel = Tunnel::run(&lab, &script, &env);
    assert!(tunnel.ran.ok(), "{}", tunnel.ran.err);
    assert!(tunnel.chain("out")[0].ends_with("policy drop;"));
    assert_eq!(tunnel.chain("dns").len(), 3, "{}", tunnel.rules);
    assert_eq!(tunnel.chain("dns_src").len(), 2, "{}", tunnel.rules);
    for never in ["planted", "dns_guard", "ct status dnat"] {
        assert!(!tunnel.rules.contains(never), "{never}: {}", tunnel.rules);
    }
}

#[test]
fn wireguard_prints_no_warning_about_cgroups() {
    assert!(!Tunnel::with(&[]).ran.err.contains("cgroup"));
}

#[test]
fn a_gate_sends_its_copy_through_the_vpn_only() {
    for (file, used) in [("10.64.0.1", "10.64.0.1"), ("172.17.0.1", "1.1.1.1")] {
        let gate = Tunnel::gate(&[("wg_dns", file)]);
        at(
            &gate.chain("gate_nat"),
            r#"iifname "eth1" oifname "wg0" masquerade"#,
        );
        // The copy reads its resolver from the file. Only the gate knows that it uses another.
        let dns = [
            "type nat hook prerouting priority -100; policy accept;".to_owned(),
            format!(r#"iifname "eth1" meta l4proto {{ tcp, udp }} th dport 53 dnat ip to {used}"#),
        ];
        assert_eq!(gate.chain("gate_dns"), dns);
        let guard = r#"ct status dnat meta l4proto { tcp, udp } th dport 53 oifname != "wg0" drop"#;
        at(&gate.chain("dns_guard"), guard);
        let forward = gate.chain("gate_forward");
        assert!(forward[0].ends_with("policy drop;"));
        let private = private_ranges(&forward);
        assert!(private < at(&forward, r#"iifname "eth1" oifname "wg0" accept"#));
        if file == used {
            let lookup = r#"iifname "eth1" oifname "wg0" ip daddr 10.64.0.1 meta l4proto { tcp, udp } th dport 53 accept"#;
            assert!(at(&forward, lookup) < private);
        }
    }
}

// --- The setup.

#[test]
fn the_firewall_is_closed_first_and_wg0_gets_the_keys_of_the_file() {
    let tunnel = Tunnel::with(&[]);
    let commands = &tunnel.commands;
    assert_eq!(
        commands[0], "nft cp-tunnel-closed.nft",
        "before anything else"
    );
    let add = at(commands, "ip link add wg0 type wireguard");
    assert!(at(commands, "nft cp-tunnel.nft") < add);
    let keys = |line: &&String| {
        line.starts_with("wg setconf wg0 ") && line.ends_with("/cashpilot-secret/wg_conf")
    };
    assert_eq!(commands.iter().filter(keys).count(), 1, "{commands:?}");
    let server = format!("fwmark 0x43500 peer {} endpoint 203.0.113.9:51820", peer());
    assert!(tunnel.has(&format!("wg set wg0 {server}")), "{commands:?}");
    assert!(tunnel.has("ip addr add 10.64.12.7/32 dev wg0"));
    assert!(tunnel.has("ip link set wg0 mtu 1420 up"));
    let routes: Vec<_> = commands
        .iter()
        .filter(|line| line.starts_with("ip route"))
        .collect();
    assert_eq!(
        routes,
        [
            "ip route replace 203.0.113.9/32 via 172.17.0.1 dev eth0",
            "ip route del default",
            "ip route add default dev wg0",
        ]
    );
    let whole = read("tunnel/cp-tunnel");
    let (_, after) = whole
        .split_once("ip route add default dev wg0")
        .expect("the route");
    assert!(after.trim_start().starts_with("cp-wg-hold &"));
    // wg0 carries traffic for as long as it exists, so it goes with the run.
    let last = commands.iter().rfind(|line| line.starts_with("ip "));
    assert_eq!(last.map(String::as_str), Some("ip link del wg0"));
}

#[test]
fn a_host_without_wireguard_says_so_and_stays_closed() {
    let tunnel = Tunnel::start(&container(&[]), &[("NO_MODULE", "1")]);
    tunnel.is_closed();
    assert!(
        tunnel.ran.err.contains("modprobe wireguard"),
        "{}",
        tunnel.ran.err
    );
    assert!(
        !tunnel
            .commands
            .iter()
            .any(|line| line.starts_with("ip route"))
    );
}

#[test]
fn a_bad_setting_stops_it_before_the_firewall_opens() {
    let short = &peer()[..43];
    for (name, value) in [
        ("wg_dns", "127.0.0.53"),
        ("wg_dns", "169.254.169.254"),
        ("wg_dns", "224.0.0.251"),
        ("wg_dns", "0.1.2.3"),
        ("wg_dns", "10.64.0.300"),
        ("wg_dns", "10.64.0"),
        ("wg_dns", "10.064.0.1"),
        ("wg_address", "10.64.12.7/24"),
        ("wg_address", "10.64.12.7"),
        ("wg_mtu", "9000"),
        ("wg_mtu", "x"),
        ("wg_peer_pub", "$(reboot)"),
        ("wg_peer_pub", short),
        ("proxy_ip", "vpn.example.net"),
        ("proxy_port", ""),
        ("wg_conf", ""),
    ] {
        let tunnel = Tunnel::start(&container(&[(name, value)]), &[]);
        tunnel.is_closed();
        assert!(!tunnel.rules.contains("wg0"), "{name} {value}");
        assert!(
            !tunnel.commands.iter().any(|line| line.contains("wg0")),
            "{name} {value}"
        );
    }
}

// --- cp-wg-hold runs for as long as wg0 exists. It says when the VPN server stopped to answer.

const READY: &str = r#"{"ip":"203.0.113.50","country":"NL"}"#;
const STALE: &str = r#"{"ip":"203.0.113.50","country":"NL","stale":true}"#;

fn hold_script(lab: &Lab) -> String {
    read("tunnel/cp-wg-hold").replace("/run/", &format!("{}/", lab.text("run")))
}

/// wg0 exists for one check for each handshake, and then it is gone. It gives /run/ready as it was
/// at each check and at the end.
fn hold(lab: &Lab, handshakes: &[u64]) -> Vec<String> {
    lab.folder("run");
    let times: String = handshakes.iter().map(|time| format!("{time}\n")).collect();
    lab.file("handshakes", &times);
    lab.tool(
        "ip",
        "#!/bin/sh\n[ \"$*\" != 'link show wg0' ] || [ -s \"$LAB/handshakes\" ]\n",
    );
    lab.tool(
        "wg",
        r#"#!/bin/sh
printf 'key\t%s\n' "$(head -n 1 "$LAB/handshakes")"
sed 1d "$LAB/handshakes" > "$LAB/rest" && mv "$LAB/rest" "$LAB/handshakes"
cat "$LAB/run/ready" >> "$LAB/seen" 2>/dev/null || true
"#,
    );
    let script = hold_script(lab).replace("sleep 5 &", "sleep 0.05 &");
    let folder = lab.text("");
    let env = [("LAB", folder.as_str()), ("CP_WG_STALE_AFTER", "180")];
    let ran = lab.run("sh", &script, "", &env);
    assert!(ran.ok(), "{}", ran.err);
    [lab.lines("seen"), lab.lines("run/ready")].concat()
}

#[test]
fn a_vpn_server_that_stops_to_answer_is_marked_until_it_answers() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a time")
        .as_secs();
    for (handshakes, ready) in [
        (&[][..], &[READY][..]),
        (&[now - 600, now], &[READY, STALE, READY]),
        (&[0], &[READY, STALE]),
    ] {
        let lab = Lab::new();
        lab.file("run/ready", &format!("{READY}\n"));
        assert_eq!(hold(&lab, handshakes), ready);
    }
}

/// The worker starts an earner when it sees /run/ready.
#[test]
fn a_tunnel_that_is_not_ready_or_was_stopped_never_gets_ready_again() {
    let lab = Lab::new();
    assert_eq!(hold(&lab, &[0]), [""; 0]);
    assert!(!lab.at("run/ready").exists());

    let lab = Lab::new();
    lab.file("run/ready", &format!("{READY}\n"));
    lab.file("run/tripped", "");
    assert_eq!(hold(&lab, &[0]), [READY]);
    assert!(!lab.at("run/ready").exists());
}

#[test]
fn a_stop_deletes_wg0() {
    let lab = Lab::new();
    lab.folder("run");
    lab.tool("ip", "#!/bin/sh\necho \"ip $*\" >> \"$LAB/commands\"\n");
    lab.tool("wg", "#!/bin/sh\n");
    let folder = lab.text("");
    let mut running = lab.start("sh", &hold_script(&lab), "", &[("LAB", &folder)]);
    let end = Instant::now() + Duration::from_secs(10);
    while lab.lines("commands").is_empty() {
        assert!(Instant::now() < end, "it does not start");
        thread::sleep(Duration::from_millis(10));
    }
    let stop = Command::new("kill")
        .arg(running.0.id().to_string())
        .status();
    assert!(stop.expect("kill").success());
    assert!(lab.finish(&mut running).ok());
    assert_eq!(
        lab.lines("commands").last().map(String::as_str),
        Some("ip link del wg0")
    );
}

// --- The other scripts.

#[test]
fn the_watchdog_deletes_wg0_when_the_firewall_cannot_be_read() {
    let lab = container(&[]);
    lab.file("run/ready", READY);
    lab.tool("nft", "#!/bin/sh\nexit 1\n");
    let watch = read("tunnel/cp-watch").replace("/run/", &format!("{}/", lab.text("run")));
    let tunnel = Tunnel::run(&lab, &format!("set -- 0 firewall\n{watch}"), &[]);
    assert_eq!(tunnel.ran.code, Some(86), "{}", tunnel.ran.err);
    assert_eq!(tunnel.commands, ["ip link del wg0"]);
    assert!(lab.at("run/tripped").exists() && !lab.at("run/ready").exists());
}

/// The script runs under `set -e`, and wg0 can be gone already.
#[test]
fn a_stopped_tunnel_deletes_wg0_and_ends_well() {
    let whole = read("tunnel/cp-tunnel");
    let (_, leave) = whole.split_once("\nleave() {").expect("leave");
    let (leave, _) = leave.split_once("\n}\n").expect("its end");
    for (kind, deleted) in [("wireguard", 1), ("socks5", 0)] {
        let lab = container(&[]);
        lab.tool(
            "ip",
            "#!/bin/sh\necho \"ip $*\" >> \"$LAB/commands\"\nexit 1\n",
        );
        let leave = leave.replace("/run/", &format!("{}/", lab.text("run")));
        let script = format!("set -eu\nKIND={kind}\nleave() {{{leave}\n}}\nleave\n");
        let tunnel = Tunnel::run(&lab, &script, &[]);
        assert!(tunnel.ran.ok(), "{}", tunnel.ran.err);
        assert_eq!(tunnel.commands, vec!["ip link del wg0"; deleted]);
    }
}

#[test]
fn an_isolated_copy_uses_the_resolver_of_its_gate() {
    let all = "meta l4proto { tcp, udp } th dport 53 dnat ip to";
    for (kind, resolver, used) in [
        ("wireguard", "10.64.0.1", Some("10.64.0.1")),
        ("wireguard", "", Some("1.1.1.1")),
        ("socks5", "", None),
    ] {
        let lab = container(&[
            ("kind", kind),
            ("wg_dns", resolver),
            ("gate_ip", "10.99.0.2"),
        ]);
        let inner = script(&lab, "cp-inner", "# A deploy waits 45 s");
        let copy = Tunnel::run(&lab, &inner, &[]);
        assert!(copy.ran.ok(), "{}", copy.ran.err);
        let dns = copy.chain("dns");
        let docker = used.unwrap_or("1.1.1.1");
        at(
            &dns,
            &format!("ip daddr 127.0.0.11 udp dport 53 dnat ip to {docker}"),
        );
        let every: Vec<_> = dns.iter().filter(|line| line.starts_with("meta")).collect();
        let wanted: Vec<_> = used.iter().map(|used| format!("{all} {used}")).collect();
        assert_eq!(every, wanted.iter().collect::<Vec<_>>());
    }

    let lab = container(&[("wg_dns", "127.0.0.53"), ("gate_ip", "10.99.0.2")]);
    let inner = script(&lab, "cp-inner", "# A deploy waits 45 s");
    let copy = Tunnel::run(&lab, &inner, &[]);
    assert!(!copy.ran.ok() && copy.rules.is_empty(), "{}", copy.rules);
}

/// wg-quick would run the commands that a WireGuard file can hold.
#[test]
fn the_image_has_wg_and_not_wg_quick() {
    let image = read("Dockerfile.tunnel");
    for part in [
        "wireguard-tools",
        "rm -f /usr/bin/wg-quick",
        "tunnel/cp-wg-hold",
        "/usr/local/bin/cp-wg-hold",
    ] {
        assert!(image.contains(part), "{part}");
    }
    for file in fs::read_dir(cashpilot_tools_docs::root().join("tunnel")).expect("tunnel/") {
        let path = file.expect("a file").path();
        let code = text(&path);
        let calls = |line: &&str| !line.trim_start().starts_with('#') && line.contains("wg-quick");
        assert_eq!(code.lines().find(calls), None, "{}", path.display());
    }
}
