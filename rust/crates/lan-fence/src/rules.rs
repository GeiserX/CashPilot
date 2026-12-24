//! Pure LAN-fence firewall rule rendering, route parsing, and counter parsing.
//!
//! Matches 3.x `app/lan_fence.py` byte for byte for both nftables and
//! `iptables-legacy` / `ip6tables-legacy` backends.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::LazyLock;

use regex::Regex;

/// Bridge network name managed by CashPilot.
pub const NETWORK_NAME: &str = "cashpilot-isolated";
/// Linux caps interface names at 15 characters, so the network's own name
/// cannot double as the interface name.
pub const BRIDGE_INTERFACE: &str = "cp-isolated";
/// nftables table name (`table ip cashpilot` and `table ip6 cashpilot`).
pub const TABLE: &str = "cashpilot";
/// Docker network label marking the network as managed by CashPilot.
pub const NETWORK_LABEL: &str = "cashpilot.isolation";
pub const NETWORK_LABEL_VALUE: &str = "managed";

/// Blocked private/CGNAT/link-local ranges: `(rule_name, cidr, sentinel_ip)`.
pub const BLOCKED: &[(&str, &str, &str)] = &[
    ("rfc1918-10", "10.0.0.0/8", "10.255.255.254"),
    ("rfc1918-172", "172.16.0.0/12", "172.31.255.254"),
    ("rfc1918-192", "192.168.0.0/16", "192.168.255.254"),
    ("cgnat", "100.64.0.0/10", "100.127.255.254"),
    ("link-local", "169.254.0.0/16", "169.254.169.254"),
];

pub const HOST_RULE: &str = "host";
pub const MASQ_RULE: &str = "masquerade";
pub const EGRESS_PREFIX: &str = "egress-";
pub const MAX_EXITS: usize = 64;
pub const IPV6_FWD_RULE: &str = "ipv6-forward";
pub const IPV6_HOST_RULE: &str = "ipv6-host";
pub const FWD_EST_RULE: &str = "forward-reply";
pub const IN_EST_RULE: &str = "input-reply";
pub const TUNNEL_RULE_PREFIX: &str = "tunnel-";

const VIRTUAL_PREFIXES: &[&str] = &[
    "docker",
    "br-",
    "veth",
    "cp-",
    "lo",
    "tailscale",
    "myst",
    "wg",
    "tun",
    "virbr",
];

static NFT_RULE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"counter packets (\d+) bytes \d+ .*?comment "([^"]+)""#).expect("valid nft regex")
});

static IPT_RULE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(\d+)\s+\d+\s+.*?/\* (\S+) \*/").expect("valid ipt regex"));

/// Minimal IPv4 CIDR representation matching Python `ipaddress.IPv4Network`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ipv4Net {
    network: u32,
    prefix_len: u8,
}

impl Ipv4Net {
    pub fn new(addr: Ipv4Addr, prefix_len: u8, strict: bool) -> Result<Self, String> {
        if prefix_len > 32 {
            return Err(format!("invalid prefix length {prefix_len}"));
        }
        let raw = u32::from(addr);
        let mask = prefix_mask(prefix_len);
        let network = raw & mask;
        if strict && raw != network {
            return Err(format!("{addr}/{prefix_len} has host bits set"));
        }
        Ok(Self {
            network,
            prefix_len,
        })
    }

    pub fn parse_strict(s: &str) -> Result<Self, String> {
        Self::parse_inner(s, true)
    }

    pub fn parse_non_strict(s: &str) -> Result<Self, String> {
        Self::parse_inner(s, false)
    }

    fn parse_inner(s: &str, strict: bool) -> Result<Self, String> {
        let s = s.trim();
        let (addr_str, prefix_len) = match s.split_once('/') {
            Some((a, p)) => {
                if let Ok(len) = p.parse::<u8>() {
                    (a, len)
                } else if let Ok(mask_ip) = p.parse::<Ipv4Addr>() {
                    (a, netmask_to_prefix(mask_ip)?)
                } else {
                    return Err(format!("invalid network mask in {s:?}"));
                }
            }
            None => (s, 32),
        };
        let addr: Ipv4Addr = addr_str
            .parse()
            .map_err(|_| format!("invalid IPv4 address in {s:?}"))?;
        Self::new(addr, prefix_len, strict)
    }

    pub fn prefix_len(&self) -> u8 {
        self.prefix_len
    }

    pub fn network_addr(&self) -> Ipv4Addr {
        Ipv4Addr::from(self.network)
    }

    pub fn broadcast_addr(&self) -> Ipv4Addr {
        let mask = prefix_mask(self.prefix_len);
        Ipv4Addr::from(self.network | !mask)
    }

    pub fn contains(&self, addr: Ipv4Addr) -> bool {
        let mask = prefix_mask(self.prefix_len);
        (u32::from(addr) & mask) == self.network
    }

    pub fn subnet_of(&self, other: &Self) -> bool {
        other.prefix_len <= self.prefix_len && other.contains(self.network_addr())
    }

    pub fn is_loopback(&self) -> bool {
        let loopback = Self::new(Ipv4Addr::new(127, 0, 0, 0), 8, true).expect("valid");
        self.subnet_of(&loopback)
    }
}

impl fmt::Display for Ipv4Net {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.network_addr(), self.prefix_len)
    }
}

fn prefix_mask(prefix_len: u8) -> u32 {
    if prefix_len == 0 {
        0
    } else {
        !0u32 << (32 - prefix_len)
    }
}

fn netmask_to_prefix(mask: Ipv4Addr) -> Result<u8, String> {
    let bits = u32::from(mask);
    let ones = bits.leading_ones() as u8;
    if bits == prefix_mask(ones) {
        Ok(ones)
    } else {
        Err(format!("non-contiguous netmask {mask}"))
    }
}

/// An address as `/proc/net/route` prints it (little-endian hex).
fn le_ip(hexval: &str) -> Result<Ipv4Addr, String> {
    let value = u32::from_str_radix(hexval, 16).map_err(|e| e.to_string())?;
    Ok(Ipv4Addr::new(
        (value & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        ((value >> 16) & 0xFF) as u8,
        ((value >> 24) & 0xFF) as u8,
    ))
}

/// Subnets directly connected to a real interface, outside the blocked ranges.
///
/// Covers a LAN numbered in public space and a VPS's neighbours on its
/// provider's segment. Read from `/proc/net/route` of the host namespace.
pub fn connected_subnets(route_text: &str) -> Vec<String> {
    let blocked: Vec<Ipv4Net> = BLOCKED
        .iter()
        .map(|(_n, cidr, _s)| Ipv4Net::parse_strict(cidr).expect("valid blocked CIDR"))
        .collect();
    let mut found = BTreeSet::new();
    for line in route_text.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 8 {
            continue;
        }
        let (iface, dest, gateway, mask) = (parts[0], parts[1], parts[2], parts[7]);
        if VIRTUAL_PREFIXES.iter().any(|p| iface.starts_with(p))
            || gateway != "00000000"
            || dest == "00000000"
        {
            continue;
        }
        let (Ok(dest_ip), Ok(mask_ip)) = (le_ip(dest), le_ip(mask)) else {
            continue;
        };
        let Ok(prefix) = netmask_to_prefix(mask_ip) else {
            continue;
        };
        let Ok(net) = Ipv4Net::new(dest_ip, prefix, false) else {
            continue;
        };
        if net.prefix_len() < 8 || net.is_loopback() || blocked.iter().any(|b| net.subnet_of(b)) {
            continue;
        }
        found.insert(net.to_string());
    }
    found.into_iter().collect()
}

pub fn connected_rule(cidr: &str) -> String {
    format!("connected-{cidr}")
}

/// The masquerade's name carries its subnet so a recreated network on a new
/// subnet forces a rewrite.
pub fn masq_rule(subnet: &str) -> String {
    format!("{MASQ_RULE}-{subnet}")
}

pub fn egress_rule(ip: &str) -> String {
    format!("{EGRESS_PREFIX}{ip}")
}

/// Matches Python `ipaddress.IPv4Address.is_global` and `not is_multicast`.
pub fn is_global_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    if ip.is_multicast() {
        return false;
    }
    // Python _IPv4Constants._private_networks_exceptions: 192.0.0.9/32, 192.0.0.10/32
    if o[0] == 192 && o[1] == 0 && o[2] == 0 && (o[3] == 9 || o[3] == 10) {
        return true;
    }
    let private_or_shared = o[0] == 0 // 0.0.0.0/8
        || o[0] == 10 // 10.0.0.0/8
        || (o[0] == 100 && (o[1] & 0xC0) == 64) // 100.64.0.0/10 (CGNAT)
        || o[0] == 127 // 127.0.0.0/8
        || (o[0] == 169 && o[1] == 254) // 169.254.0.0/16
        || (o[0] == 172 && (16..=31).contains(&o[1])) // 172.16.0.0/12
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24
        || (o[0] == 192 && o[1] == 0 && o[2] == 2) // 192.0.2.0/24
        || (o[0] == 192 && o[1] == 168) // 192.168.0.0/16
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // 198.18.0.0/15
        || (o[0] == 198 && o[1] == 51 && o[2] == 100) // 198.51.100.0/24
        || (o[0] == 203 && o[1] == 0 && o[2] == 113) // 203.0.113.0/24
        || o[0] >= 240; // 240.0.0.0/4 & 255.255.255.255/32
    !private_or_shared
}

/// The home's own public IPv4, or `None`.
pub fn egress_target(value: Option<&str>) -> Option<String> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    let Ok(IpAddr::V4(v4)) = raw.parse::<IpAddr>() else {
        return None;
    };
    if !is_global_ipv4(v4) {
        return None;
    }
    Some(v4.to_string())
}

/// The owner's public IPv4 exits among `values`, deduplicated and lexicographically sorted
/// (matching Python's `sorted({ip for ...})`).
pub fn exit_targets<S: AsRef<str>>(values: &[S]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for v in values {
        if let Some(ip) = egress_target(Some(v.as_ref())) {
            set.insert(ip);
        }
    }
    set.into_iter().collect()
}

/// Validate and sort IPv4 exit strings for rule rendering (matching Python `_exits`).
fn parse_exits<S: AsRef<str>>(egress: &[S]) -> Result<Vec<String>, String> {
    let mut set = BTreeSet::new();
    for v in egress {
        let s = v.as_ref();
        if s.is_empty() {
            continue;
        }
        let addr: Ipv4Addr = s
            .parse()
            .map_err(|_| format!("invalid IPv4 egress address {s:?}"))?;
        set.insert(addr.to_string());
    }
    Ok(set.into_iter().collect())
}

/// Parsed entry from `FENCE_TUNNELS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelSpec {
    pub src: String,
    pub proto: String,
    pub dst: Option<String>,
    pub port: Option<u16>,
}

/// One allowed exception for a proxy tunnel to reach an exit dropped by the fence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Allow {
    pub src: String,
    pub dst: String,
    pub proto: String,
    pub port: Option<u16>,
}

pub fn tunnel_rule(allow: &Allow) -> String {
    match allow.port {
        Some(p) => format!(
            "{TUNNEL_RULE_PREFIX}{}-{}-{}{}",
            allow.src, allow.dst, allow.proto, p
        ),
        None => format!(
            "{TUNNEL_RULE_PREFIX}{}-{}-{}",
            allow.src, allow.dst, allow.proto
        ),
    }
}

/// Parse `FENCE_TUNNELS`: `src:udp` for Tailscale, `src:tcp:proxy_ip:port` for SOCKS5/HTTP,
/// `src:udp:server_ip:port` for WireGuard.
pub fn parse_tunnels(text: Option<&str>, subnet: &str) -> Result<Vec<TunnelSpec>, String> {
    let net = Ipv4Net::parse_strict(subnet)?;
    let mut found = Vec::new();
    let Some(text) = text else {
        return Ok(found);
    };
    for entry in text.split(',') {
        let parts: Vec<&str> = entry.trim().split(':').collect();
        let Some(first) = parts.first() else {
            continue;
        };
        let Ok(src) = first.parse::<Ipv4Addr>() else {
            continue;
        };
        if !net.contains(src) {
            continue;
        }
        if parts.len() == 2 && parts[1] == "udp" {
            found.push(TunnelSpec {
                src: src.to_string(),
                proto: "udp".to_owned(),
                dst: None,
                port: None,
            });
        } else if parts.len() == 4
            && (parts[1] == "tcp" || parts[1] == "udp")
            && parts[3].bytes().all(|b| b.is_ascii_digit())
            && !parts[3].is_empty()
        {
            let Ok(port) = parts[3].parse::<u32>() else {
                continue;
            };
            if port == 0 || port >= 65536 {
                continue;
            }
            let Ok(dst) = parts[2].parse::<Ipv4Addr>() else {
                continue;
            };
            found.push(TunnelSpec {
                src: src.to_string(),
                proto: parts[1].to_owned(),
                dst: Some(dst.to_string()),
                port: Some(port as u16),
            });
        }
    }
    Ok(found)
}

/// Exceptions the tunnels need among the exits the fence drops.
pub fn tunnel_allows(tunnels: &[TunnelSpec], exits: &[String]) -> Vec<Allow> {
    let dropped: BTreeSet<&str> = exits.iter().map(String::as_str).collect();
    let mut found = BTreeSet::new();
    for t in tunnels {
        match (&t.dst, t.port) {
            (None, _) => {
                for &ip in &dropped {
                    found.insert(Allow {
                        src: t.src.clone(),
                        dst: ip.to_owned(),
                        proto: "udp".to_owned(),
                        port: None,
                    });
                }
            }
            (Some(dst), port) if dropped.contains(dst.as_str()) => {
                found.insert(Allow {
                    src: t.src.clone(),
                    dst: dst.clone(),
                    proto: t.proto.clone(),
                    port,
                });
            }
            _ => {}
        }
    }
    let mut list: Vec<Allow> = found.into_iter().collect();
    list.sort_by(|a, b| {
        (&a.src, &a.dst, &a.proto, a.port.unwrap_or(0)).cmp(&(
            &b.src,
            &b.dst,
            &b.proto,
            b.port.unwrap_or(0),
        ))
    });
    list
}

/// The comment of every rule the tables should hold. Each rule has its own.
pub fn rule_names(
    subnet: &str,
    extra_subnets: &[String],
    filtered: bool,
    egress: &[String],
    ipv6: bool,
    allow: &[Allow],
) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    names.insert(masq_rule(subnet));
    if filtered {
        names.insert(FWD_EST_RULE.to_owned());
        names.insert(IN_EST_RULE.to_owned());
        names.insert(HOST_RULE.to_owned());
        for &(name, _cidr, _s) in BLOCKED {
            names.insert(name.to_owned());
        }
        for cidr in extra_subnets {
            names.insert(connected_rule(cidr));
        }
        for ip in parse_exits(egress)? {
            names.insert(egress_rule(&ip));
        }
        for a in allow {
            names.insert(tunnel_rule(a));
        }
        if ipv6 {
            names.insert(IPV6_FWD_RULE.to_owned());
            names.insert(IPV6_HOST_RULE.to_owned());
        }
    }
    Ok(names)
}

/// Render the whole nftables ruleset, replaced atomically by `nft -f -`.
pub fn render_nft(
    iface: &str,
    subnet: &str,
    extra_subnets: &[String],
    filtered: bool,
    egress: &[String],
    ipv6: bool,
    allow: &[Allow],
) -> Result<String, String> {
    Ipv4Net::parse_strict(subnet)?;
    let q = serde_json::to_string(iface).map_err(|e| e.to_string())?;
    let mut lines = vec![
        format!("table ip {TABLE}"),
        format!("delete table ip {TABLE}"),
    ];
    if ipv6 {
        lines.push(format!("table ip6 {TABLE}"));
        lines.push(format!("delete table ip6 {TABLE}"));
    }
    lines.push(format!("table ip {TABLE} {{"));
    lines.push("  chain postrouting {".to_owned());
    lines.push("    type nat hook postrouting priority srcnat; policy accept;".to_owned());
    lines.push(format!(
        "    ip saddr {subnet} oifname != {q} counter masquerade comment \"{}\"",
        masq_rule(subnet)
    ));
    lines.push("  }".to_owned());

    if filtered {
        lines.push("  chain forward {".to_owned());
        lines.push("    type filter hook forward priority -150; policy accept;".to_owned());
        lines.push(format!(
            "    iifname {q} ct state established,related ct direction reply counter accept comment \"{FWD_EST_RULE}\""
        ));
        for &(name, cidr, _s) in BLOCKED {
            lines.push(format!(
                "    iifname {q} ip daddr {cidr} counter drop comment \"{name}\""
            ));
        }
        for cidr in extra_subnets {
            Ipv4Net::parse_strict(cidr)?;
            lines.push(format!(
                "    iifname {q} ip daddr {cidr} counter drop comment \"{}\"",
                connected_rule(cidr)
            ));
        }
        for a in allow {
            let src: Ipv4Addr = a
                .src
                .parse()
                .map_err(|_| format!("invalid allow src {:?}", a.src))?;
            let dst: Ipv4Addr = a
                .dst
                .parse()
                .map_err(|_| format!("invalid allow dst {:?}", a.dst))?;
            let what = match a.port {
                Some(p) if p > 0 => format!("{} dport {p}", a.proto),
                _ => "meta l4proto udp".to_owned(),
            };
            let canonical = Allow {
                src: src.to_string(),
                dst: dst.to_string(),
                proto: a.proto.clone(),
                port: a.port,
            };
            lines.push(format!(
                "    iifname {q} ip saddr {src} ip daddr {dst} {what} counter accept comment \"{}\"",
                tunnel_rule(&canonical)
            ));
        }
        for ip in parse_exits(egress)? {
            lines.push(format!(
                "    iifname {q} ip daddr {ip} counter drop comment \"{}\"",
                egress_rule(&ip)
            ));
        }
        lines.push("  }".to_owned());
        lines.push("  chain input {".to_owned());
        lines.push("    type filter hook input priority -150; policy accept;".to_owned());
        lines.push(format!(
            "    iifname {q} ct state established,related ct direction reply counter accept comment \"{IN_EST_RULE}\""
        ));
        lines.push(format!(
            "    iifname {q} counter drop comment \"{HOST_RULE}\""
        ));
        lines.push("  }".to_owned());
    }
    lines.push("}".to_owned());

    if filtered && ipv6 {
        lines.push(format!("table ip6 {TABLE} {{"));
        lines.push("  chain forward {".to_owned());
        lines.push("    type filter hook forward priority -150; policy accept;".to_owned());
        lines.push(format!(
            "    iifname {q} counter drop comment \"{IPV6_FWD_RULE}\""
        ));
        lines.push("  }".to_owned());
        lines.push("  chain input {".to_owned());
        lines.push("    type filter hook input priority -150; policy accept;".to_owned());
        lines.push(format!(
            "    iifname {q} counter drop comment \"{IPV6_HOST_RULE}\""
        ));
        lines.push("  }".to_owned());
        lines.push("}".to_owned());
    }
    Ok(format!("{}\n", lines.join("\n")))
}

/// Render the `iptables-legacy` / `ip6tables-legacy` idempotent sh script.
///
/// Each table is swapped atomically via `iptables-legacy-restore --noflush -w`
/// (`ip6tables-legacy-restore --noflush -w` for IPv6) with one `COMMIT` per table,
/// so an active chain is never flushed empty while its jump is in place and a
/// failed restore leaves the previous rules intact. IPv4 `mangle` is populated and
/// linked before `nat`, so a fresh install never opens a forwarding gap. IPv6 comes
/// last, so its failure costs no IPv4 rule.
pub fn render_iptables(
    iface: &str,
    subnet: &str,
    extra_subnets: &[String],
    filtered: bool,
    egress: &[String],
    ipv6: bool,
    allow: &[Allow],
) -> Result<String, String> {
    Ipv4Net::parse_strict(subnet)?;
    let mut out = vec!["set -e".to_owned()];

    let comment = |name: &str| format!("-m comment --comment {name}");
    let jump = |out: &mut Vec<String>, ipt: &str, table: &str, hook: &str, m: &str, name: &str| {
        out.push(format!(
            "{ipt} -t {table} -C {hook} {m} -j {name} 2>/dev/null || {ipt} -t {table} -I {hook} 1 {m} -j {name}"
        ));
    };

    let ipt = "iptables-legacy -w";
    let ipt_restore = "iptables-legacy-restore --noflush -w";

    // 1. IPv4 mangle (DROP rules) before IPv6 and before nat MASQUERADE.
    out.push(format!("{ipt_restore} <<'EOF'"));
    out.push("*mangle".to_owned());
    out.push(":CP-FWD - [0:0]".to_owned());
    out.push(":CP-IN - [0:0]".to_owned());
    out.push("-F CP-FWD".to_owned());
    out.push("-F CP-IN".to_owned());
    if filtered {
        let est = "-m conntrack --ctstate ESTABLISHED,RELATED --ctdir REPLY";
        out.push(format!(
            "-A CP-FWD {est} {} -j RETURN",
            comment(FWD_EST_RULE)
        ));
        for &(name, cidr, _s) in BLOCKED {
            out.push(format!("-A CP-FWD -d {cidr} {} -j DROP", comment(name)));
        }
        for cidr in extra_subnets {
            Ipv4Net::parse_strict(cidr)?;
            out.push(format!(
                "-A CP-FWD -d {cidr} {} -j DROP",
                comment(&connected_rule(cidr))
            ));
        }
        for a in allow {
            let src: Ipv4Addr = a
                .src
                .parse()
                .map_err(|_| format!("invalid allow src {:?}", a.src))?;
            let dst: Ipv4Addr = a
                .dst
                .parse()
                .map_err(|_| format!("invalid allow dst {:?}", a.dst))?;
            let what = match a.port {
                Some(p) if p > 0 => format!("-p {} --dport {p}", a.proto),
                _ => "-p udp".to_owned(),
            };
            let canonical = Allow {
                src: src.to_string(),
                dst: dst.to_string(),
                proto: a.proto.clone(),
                port: a.port,
            };
            out.push(format!(
                "-A CP-FWD -s {src}/32 -d {dst}/32 {what} {} -j RETURN",
                comment(&tunnel_rule(&canonical))
            ));
        }
        for ip in parse_exits(egress)? {
            out.push(format!(
                "-A CP-FWD -d {ip}/32 {} -j DROP",
                comment(&egress_rule(&ip))
            ));
        }
        out.push(format!("-A CP-IN {est} {} -j RETURN", comment(IN_EST_RULE)));
        out.push(format!("-A CP-IN {} -j DROP", comment(HOST_RULE)));
    }
    out.push("COMMIT".to_owned());
    out.push("EOF".to_owned());
    jump(
        &mut out,
        ipt,
        "mangle",
        "FORWARD",
        &format!("-i {iface}"),
        "CP-FWD",
    );
    jump(
        &mut out,
        ipt,
        "mangle",
        "INPUT",
        &format!("-i {iface}"),
        "CP-IN",
    );

    // 2. IPv4 nat (MASQUERADE), once the IPv4 DROP rules and jumps are in place.
    out.push(format!("{ipt_restore} <<'EOF'"));
    out.push("*nat".to_owned());
    out.push(":CP-POST - [0:0]".to_owned());
    out.push("-F CP-POST".to_owned());
    out.push(format!(
        "-A CP-POST ! -o {iface} {} -j MASQUERADE",
        comment(&masq_rule(subnet))
    ));
    out.push("COMMIT".to_owned());
    out.push("EOF".to_owned());
    jump(
        &mut out,
        ipt,
        "nat",
        "POSTROUTING",
        &format!("-s {subnet}"),
        "CP-POST",
    );

    // 3. IPv6 mangle last: a host without a working ip6tables still gets its nat rule, as in 3.x.
    if ipv6 {
        let ip6t = "ip6tables-legacy -w";
        let ip6t_restore = "ip6tables-legacy-restore --noflush -w";
        out.push(format!("{ip6t_restore} <<'EOF'"));
        out.push("*mangle".to_owned());
        out.push(":CP6-FWD - [0:0]".to_owned());
        out.push(":CP6-IN - [0:0]".to_owned());
        out.push("-F CP6-FWD".to_owned());
        out.push("-F CP6-IN".to_owned());
        if filtered {
            out.push(format!("-A CP6-FWD {} -j DROP", comment(IPV6_FWD_RULE)));
            out.push(format!("-A CP6-IN {} -j DROP", comment(IPV6_HOST_RULE)));
        }
        out.push("COMMIT".to_owned());
        out.push("EOF".to_owned());
        jump(
            &mut out,
            ip6t,
            "mangle",
            "FORWARD",
            &format!("-i {iface}"),
            "CP6-FWD",
        );
        jump(
            &mut out,
            ip6t,
            "mangle",
            "INPUT",
            &format!("-i {iface}"),
            "CP6-IN",
        );
    }

    Ok(format!("{}\n", out.join("\n")))
}

/// Packets per rule name from `nft list table ip cashpilot` / `ip6 cashpilot`.
pub fn parse_nft_counters(listing: &str) -> BTreeMap<String, i64> {
    let mut found = BTreeMap::new();
    for cap in NFT_RULE_RE.captures_iter(listing) {
        if let (Some(pkts), Some(name)) = (cap.get(1), cap.get(2))
            && let Ok(n) = pkts.as_str().parse::<i64>()
        {
            found.insert(name.as_str().to_owned(), n);
        }
    }
    found
}

/// Packets per rule name from `iptables-legacy -L <chain> -v -x -n`.
pub fn parse_iptables_counters(listing: &str) -> BTreeMap<String, i64> {
    let mut found = BTreeMap::new();
    for line in listing.lines() {
        if let Some(cap) = IPT_RULE_RE.captures(line)
            && let (Some(pkts), Some(name)) = (cap.get(1), cap.get(2))
            && let Ok(n) = pkts.as_str().parse::<i64>()
        {
            found.insert(name.as_str().to_owned(), n);
        }
    }
    found
}
