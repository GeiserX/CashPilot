use crate::grammar::csv;
use ipnet::IpNet;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

// ipaddress.ip_network(..., strict=False) accepts bare addresses, host
// bits, IPv4 netmasks and hostmasks.
pub(crate) fn network(raw: &str) -> Option<IpNet> {
    let Some((host, mask)) = raw.split_once('/') else {
        return raw.parse::<IpAddr>().ok().map(IpNet::from);
    };
    let address = host.parse::<IpAddr>().ok()?;
    let prefix = if mask.contains('.') && address.is_ipv4() {
        let mut bits = u32::from(mask.parse::<Ipv4Addr>().ok()?);
        if bits != 0 && bits.leading_zeros() > 0 {
            bits = !bits;
        }
        if bits.leading_ones() + bits.trailing_zeros() != 32 {
            return None;
        }
        bits.leading_ones() as u8
    } else {
        if !mask.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        mask.parse().ok()?
    };
    IpNet::new(address, prefix).ok().map(|net| net.trunc())
}

#[derive(Default)]
pub struct AllowedHosts {
    pub networks: Vec<IpNet>,
    pub suffixes: Vec<String>,
    pub exact: BTreeSet<String>,
}

impl AllowedHosts {
    /// The hosts, and the entries that could never match a host name.
    pub(crate) fn parse(raw: &str) -> (Self, Vec<&str>) {
        let mut hosts = Self::default();
        let mut skipped = Vec::new();
        let name = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '.' | '_'))
        };
        for entry in csv(raw) {
            if let Some(suffix) = entry.strip_prefix("*.").filter(|s| name(s)) {
                hosts.suffixes.push(suffix.to_lowercase());
            } else if let Some(net) = network(entry) {
                hosts.networks.push(net);
            } else if name(entry) {
                hosts.exact.insert(entry.to_lowercase());
            } else {
                skipped.push(entry);
            }
        }
        (hosts, skipped)
    }
}

pub(crate) fn dns_name(host: &str) -> bool {
    let name = host.strip_suffix('.').unwrap_or(host);
    name.len() <= 253
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[derive(Default)]
pub struct FenceExits {
    pub addresses: Vec<Ipv4Addr>,
    pub names: Vec<String>,
}

impl FenceExits {
    /// The exits, and the entries that are neither a public IPv4 address nor
    /// a DNS name. A repeated name is not an error.
    pub(crate) fn parse(raw: &str) -> (Self, Vec<&str>) {
        let mut exits = Self::default();
        let mut skipped = Vec::new();
        for entry in csv(raw) {
            match entry.parse::<IpAddr>() {
                Ok(IpAddr::V4(addr)) if public_v4(addr) => {
                    exits.addresses.push(addr);
                    continue;
                }
                Ok(_) => {
                    skipped.push(entry);
                    continue;
                }
                Err(_) => {}
            }
            let name = entry.trim_end_matches('.').to_ascii_lowercase();
            if entry.len() <= 253
                && dns_name(entry)
                && name.rsplit_once('.').is_some_and(|(_, tld)| {
                    tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
                })
            {
                if !exits.names.contains(&name) {
                    exits.names.push(name);
                }
            } else {
                skipped.push(entry);
            }
        }
        (exits, skipped)
    }
}

// app/egress.py uses ipaddress.is_global, excluding multicast, translation
// prefixes and the old site-local range. Rust 1.85 has no stable is_global.
fn public_v4(ip: Ipv4Addr) -> bool {
    match ip.octets() {
        [192, 0, 0, 9 | 10] => true,
        [0 | 10 | 127 | 224..=255, ..]
        | [100, 64..=127, ..]
        | [169, 254, ..]
        | [172, 16..=31, ..]
        | [192, 0, 0 | 2, _]
        | [192, 168, ..]
        | [198, 18 | 19, ..]
        | [198, 51, 100, _]
        | [203, 0, 113, _] => false,
        _ => true,
    }
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let [a, b, c, ..] = ip.segments();
    match (a, b, c) {
        (0x64, 0xff9b, 0) if ip.segments()[3..6] == [0, 0, 0] => false,
        (0x64, 0xff9b, 1) | (0x2002, ..) | (0xfc00..=0xfdff | 0xfe80..=0xffff, ..) => false,
        (0x100, 0, 0) if ip.segments()[3] == 0 => false,
        (0x2001, 0x0..=0x1ff, _) => {
            matches!(
                u128::from(ip),
                0x20010001000000000000000000000001 | 0x20010001000000000000000000000002
            ) || matches!((b, c), (3 | 0x20..=0x3f, _) | (4, 0x112))
        }
        (0x2001, 0xdb8, _) | (0x3fff, 0..=0xfff, _) => false,
        _ => !ip.is_unspecified() && !ip.is_loopback(),
    }
}

pub(crate) fn public_ip(raw: &str) -> Option<IpAddr> {
    let ip = raw.trim().parse::<IpAddr>().ok()?;
    match ip {
        IpAddr::V4(addr) => public_v4(addr).then_some(ip),
        IpAddr::V6(addr) => match addr.to_ipv4() {
            Some(v4) => public_v4(v4).then_some(IpAddr::V4(v4)),
            None => public_v6(addr).then_some(ip),
        },
    }
}
