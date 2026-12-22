//! vmnet bridges as ifconfig prints them (`internal/macvm/bridge.go`).

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::sync::LazyLock;

/// An IPv4 network: Go's `netip.Prefix` for the bridge's subnet.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Prefix4 {
    pub addr: Ipv4Addr,
    pub bits: u8,
}

impl Prefix4 {
    /// Go's `netip.PrefixFrom(a, bits).Masked()`.
    pub fn masked(a: Ipv4Addr, bits: u8) -> Self {
        let mask = if bits == 0 {
            0
        } else {
            u32::MAX << (32 - u32::from(bits))
        };
        Self {
            addr: Ipv4Addr::from(u32::from(a) & mask),
            bits,
        }
    }
}

impl std::fmt::Display for Prefix4 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.bits)
    }
}

impl std::str::FromStr for Prefix4 {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (a, b) = s
            .split_once('/')
            .ok_or_else(|| format!("netip.ParsePrefix({s:?}): no '/'"))?;
        let addr: Ipv4Addr = a.parse().map_err(|e| format!("{e}"))?;
        let bits: u8 = b.parse().map_err(|e| format!("{e}"))?;
        if bits > 32 {
            return Err(format!(
                "netip.ParsePrefix({s:?}): prefix length out of range"
            ));
        }
        Ok(Self { addr, bits })
    }
}

/// One vmnet bridge (bridge.go:13-23). `addr`/`prefix` are `None` when the
/// bridge has no IPv4 address (Go's invalid `netip.Addr`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Bridge {
    pub name: String,
    pub members: Vec<String>,
    pub cache: BTreeMap<String, String>,
    pub addr: Option<Ipv4Addr>,
    pub prefix: Option<Prefix4>,
}

static VMNET_BRIDGE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^bridge1[0-9][0-9]$").unwrap());

/// bridge.go:29
pub fn is_vmnet_bridge(name: &str) -> bool {
    VMNET_BRIDGE.is_match(name)
}

/// bridge.go:32 `ParseBridge`.
pub fn parse_bridge(name: &str, out: &str) -> Bridge {
    let mut b = Bridge {
        name: name.to_owned(),
        ..Bridge::default()
    };
    let mut in_cache = false;
    for line in out.split('\n') {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.is_empty() {
            continue;
        }
        if f[0] == "member:" && f.len() > 1 {
            b.members.push(f[1].to_owned());
            in_cache = false;
        } else if f[0] == "Address" && f.len() > 1 && f[1] == "cache:" {
            in_cache = true;
        } else if f[0] == "inet" && f.len() >= 4 && f[2] == "netmask" && b.addr.is_none() {
            if let (Ok(a), Some(bits)) = (f[1].parse::<Ipv4Addr>(), mask_bits(f[3])) {
                b.addr = Some(a);
                b.prefix = Some(Prefix4::masked(a, bits));
            }
            in_cache = false;
        } else if in_cache && f.len() >= 3 && f[0].matches(':').count() == 5 {
            if let Some(mac) = normalize_mac(f[0]) {
                b.cache.insert(mac, f[2].to_owned());
            }
        } else {
            in_cache = false;
        }
    }
    b
}

impl Bridge {
    /// bridge.go:66
    pub fn has_member(&self, port: &str) -> bool {
        self.members.iter().any(|m| m == port)
    }
}

/// bridge.go:76 `maskBits`.
fn mask_bits(hex_mask: &str) -> Option<u8> {
    let v = u32::from_str_radix(hex_mask.strip_prefix("0x").unwrap_or(hex_mask), 16).ok()?;
    let mut n = 0u8;
    let mut seen_zero = false;
    for i in (0..32).rev() {
        if v & (1 << i) != 0 {
            if seen_zero {
                return None;
            }
            n += 1;
        } else {
            seen_zero = true;
        }
    }
    Some(n)
}

/// bridge.go:98 `NormalizeMAC`.
pub fn normalize_mac(s: &str) -> Option<String> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() != 6 {
        return None;
    }
    let mut out = Vec::with_capacity(6);
    for p in parts {
        if p.is_empty() || p.len() > 2 {
            return None;
        }
        let p = if p.len() == 1 {
            format!("0{p}")
        } else {
            p.to_owned()
        };
        if !p.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        out.push(p.to_ascii_lowercase());
    }
    Some(out.join(":"))
}

/// bridge.go:120 `GuestPort`. Go ranges over a map, but a MAC is cached on
/// one member of one bridge, so the order of `bridges` decides.
pub fn guest_port(bridges: &[Bridge], mac: &str) -> Option<(Bridge, String)> {
    let m = normalize_mac(mac)?;
    for b in bridges {
        if let Some(p) = b.cache.get(&m)
            && p.starts_with("vmenet")
        {
            return Some((b.clone(), p.clone()));
        }
    }
    None
}

/// bridge.go:135 `MemberSet`.
pub fn member_set(bridges: &[Bridge]) -> BTreeSet<String> {
    let mut s = BTreeSet::new();
    for b in bridges {
        for m in &b.members {
            if m.starts_with("vmenet") {
                s.insert(format!("{} {}", b.name, m));
            }
        }
    }
    s
}

/// bridge.go:148 `NewMember`.
pub fn new_member(before: &BTreeSet<String>, after: &BTreeSet<String>) -> Option<(String, String)> {
    let found: Vec<&String> = after.iter().filter(|k| !before.contains(*k)).collect();
    if found.len() != 1 {
        return None;
    }
    let (b, p) = found[0].split_once(' ').unwrap_or((found[0], ""));
    Some((b.to_owned(), p.to_owned()))
}

/// bridge.go:163 `OtherNewMember`.
pub fn other_new_member(before: &BTreeSet<String>, after: &BTreeSet<String>, cut: &str) -> String {
    after
        .iter()
        .find(|k| !before.contains(*k) && k.as_str() != cut)
        .cloned()
        .unwrap_or_default()
}

/// bridge.go:173 `DefaultRoute`: the router (`None` when unparsable) and
/// its interface.
pub fn default_route(out: &str) -> Result<(Option<std::net::IpAddr>, String), String> {
    let mut gateway = None;
    let mut iface = String::new();
    for line in out.split('\n') {
        let Some((k, v)) = line.trim().split_once(':') else {
            continue;
        };
        let v = v.trim();
        match k {
            "gateway" => {
                if let Ok(a) = v.parse() {
                    gateway = Some(a);
                }
            }
            "interface" => iface = v.to_owned(),
            _ => {}
        }
    }
    if iface.is_empty() {
        return Err("no default route".into());
    }
    Ok((gateway, iface))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Go parse_test.go `TestParseBridge`, verbatim.
    #[test]
    fn parses_ifconfig_bridge() {
        let out = "bridge100: flags=8a63<UP> mtu 1500\n\
\tinet 192.168.64.1 netmask 0xffffff00 broadcast 192.168.64.255\n\
\tmember: vmenet0 flags=10803<LEARNING>\n\
\tmember: vmenet1 flags=10803<LEARNING>\n\
\tAddress cache:\n\
\t    5a:94:ef:e4:c:72 Vlan1 vmenet0 1200 flags=0<>\n";
        let b = parse_bridge("bridge100", out);
        assert_eq!(b.addr, Some(Ipv4Addr::new(192, 168, 64, 1)));
        assert_eq!(b.prefix.unwrap().to_string(), "192.168.64.0/24");
        assert!(b.has_member("vmenet1") && !b.has_member("vmenet2"));
        let (_, port) = guest_port(std::slice::from_ref(&b), "5A:94:EF:E4:0C:72").unwrap();
        assert_eq!(port, "vmenet0");
        assert!(!is_vmnet_bridge("bridge0") && is_vmnet_bridge("bridge101"));
    }

    #[test]
    fn bridge_names_masks_and_macs() {
        assert!(is_vmnet_bridge("bridge100"));
        assert!(is_vmnet_bridge("bridge199"));
        assert!(!is_vmnet_bridge("bridge0"));
        assert!(!is_vmnet_bridge("bridge1000"));
        assert_eq!(mask_bits("0xffffff00"), Some(24));
        assert_eq!(mask_bits("0xffff00ff"), None);
        assert_eq!(
            normalize_mac("a:b:c:d:e:f").as_deref(),
            Some("0a:0b:0c:0d:0e:0f")
        );
        assert_eq!(normalize_mac("a:b:c:d:e"), None);
        assert_eq!(normalize_mac("zz:b:c:d:e:f"), None);
    }

    #[test]
    fn members_and_default_route() {
        let before: BTreeSet<String> = ["bridge100 vmenet0".to_owned()].into();
        let after: BTreeSet<String> = [
            "bridge100 vmenet0".to_owned(),
            "bridge100 vmenet1".to_owned(),
        ]
        .into();
        assert_eq!(
            new_member(&before, &after),
            Some(("bridge100".into(), "vmenet1".into()))
        );
        assert_eq!(other_new_member(&before, &after, "bridge100 vmenet1"), "");
        let (gw, ifc) = default_route(
            "   route to: default\ndestination: default\n       mask: default\n    gateway: 192.168.1.1\n  interface: en0\n",
        )
        .unwrap();
        assert_eq!(gw, Some("192.168.1.1".parse().unwrap()));
        assert_eq!(ifc, "en0");
        assert_eq!(default_route("nothing").unwrap_err(), "no default route");
    }
}
