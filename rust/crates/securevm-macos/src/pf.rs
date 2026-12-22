//! The pf fence and softnet's lists (`internal/macvm/pf.go`).

use crate::bridge::is_vmnet_bridge;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::LazyLock;

/// pf.go:15 `FixedDeny`.
pub const FIXED_DENY: [&str; 15] = [
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
    "255.255.255.255/32",
];

/// pf.go:23 `Hole`: the guest may reach `addr` (or the gateway) on `port`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Hole {
    pub addr: Option<IpAddr>,
    pub gateway: bool,
    pub port: u16,
}

impl Hole {
    fn target(&self, gw: Ipv4Addr) -> Option<IpAddr> {
        if self.gateway {
            Some(IpAddr::V4(gw))
        } else {
            self.addr
        }
    }
}

/// Go's `%v` of a `netip.Addr`.
pub fn addr_text(a: Option<IpAddr>) -> String {
    a.map_or_else(|| "invalid IP".to_owned(), |a| a.to_string())
}

/// pf.go:44 `Rules`.
pub fn rules(
    bridge: &str,
    gw: Option<IpAddr>,
    deny: &[IpAddr],
    holes: &[Hole],
) -> Result<String, String> {
    if !is_vmnet_bridge(bridge) {
        return Err(format!("{bridge:?} is not a vmnet bridge"));
    }
    let gw4 = match gw {
        Some(IpAddr::V4(a)) => a,
        other => return Err(format!("gateway {} is not IPv4", addr_text(other))),
    };
    let mut table: Vec<String> = FIXED_DENY.iter().map(|s| (*s).to_owned()).collect();
    for a in deny {
        if !a.is_ipv4() {
            return Err(format!("deny address {a} is not IPv4"));
        }
        table.push(a.to_string());
    }
    let mut b = String::new();
    b += &format!("table <cp_deny> const {{ {} }}\n", table.join(" "));
    b += &format!("block drop in  quick log on {bridge} inet6 all label \"cp-v6-in\"\n");
    b += &format!("block drop out quick log on {bridge} inet6 all label \"cp-v6-out\"\n");
    b += &format!(
        "block drop out quick on {bridge} inet from any to {{ 224.0.0.0/4, 255.255.255.255 }} label \"cp-mcast-out\"\n"
    );
    b += &format!(
        "pass in quick on {bridge} inet proto udp from any port 68 to {{ {gw4}, 255.255.255.255 }} port 67 keep state label \"cp-dhcp\"\n"
    );
    for h in holes {
        let a = h.target(gw4);
        let a4 = match a {
            Some(IpAddr::V4(a4)) if h.port != 0 => a4,
            _ => return Err(format!("bad proof hole {}:{}", addr_text(a), h.port)),
        };
        b += &format!(
            "pass in quick on {bridge} inet proto {{ tcp, udp }} from any to {a4} port {} keep state label \"cp-hole\"\n",
            h.port
        );
    }
    b += &format!(
        "block drop in quick log on {bridge} inet from any to {gw4} label \"cp-host-gw\"\n"
    );
    b += &format!(
        "block drop in quick log on {bridge} inet from any to <cp_deny> label \"cp-deny\"\n"
    );
    b += &format!(
        "pass in quick on {bridge} inet from any to any keep state label \"cp-internet\"\n"
    );
    Ok(b)
}

/// pf.go:78 `CutRules`.
pub fn cut_rules(bridge: &str) -> String {
    format!("block drop quick on {bridge} all label \"cp-cut\"\n")
}

static ON_BRIDGE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r" on bridge1[0-9][0-9] ").unwrap());

/// pf.go:87 `NormalizeRules`.
pub fn normalize_rules(out: &str) -> String {
    out.split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| ON_BRIDGE.replace_all(l, " on BRIDGE ").into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// pf.go:100 `NormalizeTable`.
pub fn normalize_table(out: &str) -> String {
    let mut lines: Vec<&str> = out
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines.sort_unstable();
    lines.join("\n")
}

/// pf.go:112
const BLOCK_LABELS: [&str; 5] = [
    "cp-host-gw",
    "cp-deny",
    "cp-v6-in",
    "cp-v6-out",
    "cp-mcast-out",
];

/// pf.go:116 `Blocked`: the drop counters' sum, `None` when no drop rule is
/// loaded.
pub fn blocked(out: &str) -> Option<u64> {
    let c = rule_counters(out);
    let mut n = 0u64;
    let mut ok = false;
    for l in BLOCK_LABELS {
        if let Some(v) = c.get(l) {
            n = n.wrapping_add(*v);
            ok = true;
        }
    }
    ok.then_some(n)
}

/// pf.go:128 `RuleCounters`.
pub fn rule_counters(out: &str) -> BTreeMap<String, u64> {
    let mut c = BTreeMap::new();
    let mut label = String::new();
    for l in out.lines() {
        if !l.is_empty() && !l.starts_with(' ') && !l.starts_with('\t') {
            label.clear();
            if let Some(i) = l.find("label \"") {
                let rest = &l[i + "label \"".len()..];
                if let Some(j) = rest.find('"') {
                    label = rest[..j].to_owned();
                }
            }
            continue;
        }
        if label.is_empty() {
            continue;
        }
        if let Some(i) = l.find("Packets:")
            && let Some(f) = l[i + "Packets:".len()..].split_whitespace().next()
            && let Ok(n) = f.parse::<u64>()
        {
            let e = c.entry(label.clone()).or_insert(0u64);
            *e = e.wrapping_add(n);
        }
    }
    c
}

/// pf.go:165 `SoftnetBlock`.
pub fn softnet_block(deny: &[Ipv4Addr]) -> String {
    let mut parts = vec!["@host".to_owned()];
    parts.extend(deny.iter().map(|a| format!("{a}/32")));
    parts.join(",")
}

/// pf.go:176 `SoftnetAllow`.
pub fn softnet_allow(holes: &[Hole]) -> String {
    let mut parts = Vec::new();
    for h in holes {
        let target = if h.gateway {
            "@host".to_owned()
        } else {
            format!("{}/32", addr_text(h.addr))
        };
        for proto in ["tcp", "udp"] {
            parts.push(format!("out proto {proto} {target} port {}", h.port));
        }
    }
    parts.join(",")
}

/// pf.go:191 `ParseDeny`.
pub fn parse_deny(s: &str) -> Result<Vec<Ipv4Addr>, String> {
    let mut out: Vec<Ipv4Addr> = Vec::new();
    for l in s.split('\n') {
        let l = match l.find('#') {
            Some(i) => &l[..i],
            None => l,
        };
        let l = l.trim();
        if l.is_empty() {
            continue;
        }
        let a: Ipv4Addr = l
            .parse()
            .map_err(|_| format!("deny.list: {l:?} is not an IPv4 address"))?;
        if !out.contains(&a) {
            out.push(a);
        }
    }
    out.sort();
    Ok(out)
}

/// pf.go:216 `FormatDeny`.
pub fn format_deny<A: std::fmt::Display>(deny: &[A]) -> String {
    let mut b =
        String::from("# The owner's public IPv4 addresses. The guest may never reach them.\n");
    for a in deny {
        b += &format!("{a}\n");
    }
    b
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn gw() -> Option<IpAddr> {
        Some("192.168.64.1".parse().unwrap())
    }

    /// Go `TestRulesRefuseBadInput`.
    #[test]
    fn rules_refuse_bad_input() {
        assert!(rules("bridge0", gw(), &[], &[]).is_err());
        assert!(rules("bridge100", gw(), &["2001:db8::1".parse().unwrap()], &[]).is_err());
        let r = rules("bridge100", gw(), &[], &[]).unwrap();
        let host_gw = r.find("\"cp-host-gw\"").unwrap();
        let deny = r.find("\"cp-deny\"").unwrap();
        let internet = r.find("\"cp-internet\"").unwrap();
        assert!(host_gw < internet && deny < internet);
        assert!(!r.contains("cp-hole"));
    }

    /// The whole anchor for one deny IP and one hole, as Go's `Rules` writes it.
    #[test]
    fn rules_text_vector() {
        let r = rules(
            "bridge101",
            gw(),
            &["203.0.113.7".parse().unwrap()],
            &[Hole {
                addr: None,
                gateway: true,
                port: 41000,
            }],
        )
        .unwrap();
        assert_eq!(
            r,
            "table <cp_deny> const { 0.0.0.0/8 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 169.254.0.0/16 172.16.0.0/12 192.0.0.0/24 192.0.2.0/24 192.168.0.0/16 198.18.0.0/15 198.51.100.0/24 203.0.113.0/24 224.0.0.0/4 240.0.0.0/4 255.255.255.255/32 203.0.113.7 }\n\
block drop in  quick log on bridge101 inet6 all label \"cp-v6-in\"\n\
block drop out quick log on bridge101 inet6 all label \"cp-v6-out\"\n\
block drop out quick on bridge101 inet from any to { 224.0.0.0/4, 255.255.255.255 } label \"cp-mcast-out\"\n\
pass in quick on bridge101 inet proto udp from any port 68 to { 192.168.64.1, 255.255.255.255 } port 67 keep state label \"cp-dhcp\"\n\
pass in quick on bridge101 inet proto { tcp, udp } from any to 192.168.64.1 port 41000 keep state label \"cp-hole\"\n\
block drop in quick log on bridge101 inet from any to 192.168.64.1 label \"cp-host-gw\"\n\
block drop in quick log on bridge101 inet from any to <cp_deny> label \"cp-deny\"\n\
pass in quick on bridge101 inet from any to any keep state label \"cp-internet\"\n"
        );
        assert!(
            rules("bridge101", None, &[], &[]).unwrap_err() == "gateway invalid IP is not IPv4"
        );
    }

    /// Go `TestRuleCountersAndBlocked`, verbatim.
    #[test]
    fn rule_counters_and_blocked() {
        let out = "block drop in quick log on bridge100 inet from any to 192.168.64.1 label \"cp-host-gw\"
  [ Evaluations: 10  Packets: 3  Bytes: 180  States: 0 ]
  [ Inserted: uid 0 pid 1 State Creations: 0 ]
block drop in quick on bridge100 inet6 all
  [ Evaluations: 10  Packets: 50  Bytes: 4000  States: 0 ]
block drop in quick log on bridge100 inet from any to <cp_deny> label \"cp-deny\"
  [ Evaluations: 10  Packets: 4  Bytes: 240  States: 0 ]
pass in quick on bridge100 inet all flags S/SA keep state label \"cp-internet\"
  [ Evaluations: 10  Packets: 900  Bytes: 9000  States: 2 ]";
        let c = rule_counters(out);
        assert_eq!(c["cp-host-gw"], 3);
        assert_eq!(c["cp-deny"], 4);
        assert_eq!(c["cp-internet"], 900);
        assert_eq!(blocked(out), Some(7));
        assert_eq!(blocked(""), None);
    }

    /// Go `TestDenyRoundTrip`.
    #[test]
    fn deny_round_trip() {
        let a: Ipv4Addr = "203.0.113.7".parse().unwrap();
        let b: Ipv4Addr = "198.51.100.2".parse().unwrap();
        let got = parse_deny(&format_deny(&[a, b, a])).unwrap();
        assert_eq!(got, vec![b, a]);
        let s = softnet_block(&got);
        assert_eq!(s, "@host,198.51.100.2/32,203.0.113.7/32");
        assert_eq!(
            parse_deny("2001:db8::1\n").unwrap_err(),
            "deny.list: \"2001:db8::1\" is not an IPv4 address"
        );
        assert_eq!(
            softnet_allow(&[
                Hole {
                    addr: None,
                    gateway: true,
                    port: 5
                },
                Hole {
                    addr: Some("1.2.3.4".parse().unwrap()),
                    gateway: false,
                    port: 6
                }
            ]),
            "out proto tcp @host port 5,out proto udp @host port 5,out proto tcp 1.2.3.4/32 port 6,out proto udp 1.2.3.4/32 port 6"
        );
    }

    #[test]
    fn normalizes_rules_and_tables() {
        assert_eq!(
            normalize_rules("  block drop quick on bridge101 all\n\n pass in on bridge100 x\n"),
            "block drop quick on BRIDGE all\npass in on BRIDGE x"
        );
        assert_eq!(
            normalize_table(" 10.0.0.0/8\n 0.0.0.0/8\n\n"),
            "0.0.0.0/8\n10.0.0.0/8"
        );
        assert_eq!(
            cut_rules("bridge100"),
            "block drop quick on bridge100 all label \"cp-cut\"\n"
        );
    }
}
