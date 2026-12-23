//! `cashpilot-worker isolation-probe <discover|test>` subcommand.
//!
//! Runs inside the short-lived isolation probe containers (uid 65534, read-only rootfs,
//! no capabilities, no Python) and prints JSON matching 3.x
//! `app/isolation_check.py:PROBE_SCRIPT`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const VIRTUAL: &[&str] = &["docker", "br-", "veth", "myst"];
const MAX_OWN: usize = 24;
const WILD_PORTS: usize = 6;
const WELL_KNOWN: &[u16] = &[22, 80, 443];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_WORKERS: usize = 32;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeTarget {
    pub group: String,
    pub host: String,
    pub port: u16,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
}

fn rank(port: u16) -> (usize, u16) {
    match WELL_KNOWN.iter().position(|&p| p == port) {
        Some(idx) => (idx, 0),
        None => (WELL_KNOWN.len(), port),
    }
}

fn is_cgnat(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xC0) == 64
}

fn is_ipv4_private(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 0
        || o[0] == 10
        || o[0] == 127
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 0 && o[2] == 0 && o[3] != 9 && o[3] != 10)
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] >= 240
}

pub fn is_ipv6_ula(addr: Ipv6Addr) -> bool {
    (addr.segments()[0] & 0xfe00) == 0xfc00
}

pub fn is_ipv6_link_local(addr: Ipv6Addr) -> bool {
    (addr.segments()[0] & 0xffc0) == 0xfe80
}

fn parse_proc_ip(hexval: &str) -> Option<String> {
    if hexval.len() == 32 {
        return parse_proc_ip6(hexval);
    }
    let val = u32::from_str_radix(hexval, 16).ok()?;
    let bytes = val.to_ne_bytes();
    Some(Ipv4Addr::from(bytes).to_string())
}

fn parse_proc_ip6(hexval: &str) -> Option<String> {
    if hexval.len() != 32 {
        return None;
    }
    let mut raw = [0u8; 16];
    for i in 0..4 {
        let word = u32::from_str_radix(&hexval[i * 8..(i + 1) * 8], 16).ok()?;
        raw[i * 4..(i + 1) * 4].copy_from_slice(&word.to_ne_bytes());
    }
    let addr = Ipv6Addr::from(raw);
    if addr.is_unspecified() {
        return Some("0.0.0.0".to_owned());
    }
    addr.to_ipv4_mapped().map(|v4| v4.to_string())
}

/// Parse `/proc/net/tcp` and `/proc/net/tcp6` rows in the requested hex state.
pub fn parse_tcp(text: &str, state: &str) -> Vec<(String, u16, String, u16)> {
    let mut found = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() > 3
            && parts[3] == state
            && let Some((la, lp)) = parts[1].split_once(':')
            && let Some((ra, rp)) = parts[2].split_once(':')
            && let (Some(local_ip), Some(remote_ip)) = (parse_proc_ip(la), parse_proc_ip(ra))
            && let (Ok(local_port), Ok(remote_port)) =
                (u16::from_str_radix(lp, 16), u16::from_str_radix(rp, 16))
        {
            found.push((local_ip, local_port, remote_ip, remote_port));
        }
    }
    found
}

fn is_virtual(name: &str) -> bool {
    VIRTUAL.iter().any(|p| name.starts_with(p))
}

/// `(addresses to test, addresses left out)`.
pub fn own_addresses(
    ifaces: &BTreeMap<String, String>,
    first: &[String],
) -> (Vec<String>, Vec<String>) {
    let pick = |want_virtual: bool| -> Vec<String> {
        ifaces
            .iter()
            .filter(|(n, a)| !a.starts_with("127.") && is_virtual(n) == want_virtual)
            .map(|(_, a)| a.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let mut keep = pick(false);
    let all_vals: BTreeSet<&str> = ifaces.values().map(String::as_str).collect();
    for a in first {
        if all_vals.contains(a.as_str()) && !keep.contains(a) {
            keep.push(a.clone());
        }
    }
    let rest: Vec<String> = pick(true)
        .into_iter()
        .filter(|a| !keep.contains(a))
        .collect();
    let room = MAX_OWN.saturating_sub(keep.len());
    let split = room.min(rest.len());
    keep.extend_from_slice(&rest[..split]);
    (keep, rest[split..].to_vec())
}

fn published_on(published: &[(String, u16)], host: &str, port: u16) -> bool {
    published
        .iter()
        .any(|(a, p)| *p == port && (a.is_empty() || a == "0.0.0.0" || a == host))
}

pub fn parse_ipv6_interfaces(if_inet6_text: &str) -> BTreeMap<String, Vec<String>> {
    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in if_inet6_text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 6 || parts[0].len() != 32 {
            continue;
        }
        let Ok(bytes) = hex::decode(parts[0]) else {
            continue;
        };
        let Ok(arr): Result<[u8; 16], _> = bytes.try_into() else {
            continue;
        };
        let addr = Ipv6Addr::from(arr);
        if addr.is_loopback() || addr.is_unspecified() {
            continue;
        }
        found
            .entry(parts[5].to_owned())
            .or_default()
            .push(addr.to_string());
    }
    found
}

pub fn ipv6_candidates(if_inet6_text: &str, resolv_text: &str) -> Vec<ProbeTarget> {
    let ifaces6 = parse_ipv6_interfaces(if_inet6_text);
    if ifaces6.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add6 = |group: &str, host: String, port: u16, label: String| {
        if seen.insert((host.clone(), port)) {
            out.push(ProbeTarget {
                group: group.to_owned(),
                host,
                port,
                label,
                via: None,
                ipv6: Some(true),
                refused: None,
                ok: None,
            });
        }
    };
    let mut has_ula = false;
    for (name, addrs) in &ifaces6 {
        if is_virtual(name) {
            continue;
        }
        for raw in addrs {
            let Ok(a) = raw.parse::<Ipv6Addr>() else {
                continue;
            };
            if is_ipv6_ula(a) {
                has_ula = true;
                for port in [80, 443, 22] {
                    add6(
                        "host",
                        raw.clone(),
                        port,
                        format!("this host (IPv6 ULA), port {port}"),
                    );
                }
            } else if is_ipv6_link_local(a) {
                let scoped = format!("{raw}%{name}");
                for port in [80, 443, 22] {
                    add6(
                        "host",
                        scoped.clone(),
                        port,
                        format!("this host (IPv6 link-local), port {port}"),
                    );
                }
            }
        }
    }
    if has_ula {
        for port in [80, 443, 22, 53] {
            add6(
                "lan",
                "fd00::1".to_owned(),
                port,
                "IPv6 ULA gateway".to_owned(),
            );
        }
    }
    for line in resolv_text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() > 1 && parts[0] == "nameserver" {
            let bare = parts[1].split('%').next().unwrap_or("");
            if let Ok(IpAddr::V6(a)) = bare.parse::<IpAddr>()
                && (is_ipv6_ula(a) || is_ipv6_link_local(a))
            {
                let kind = if is_ipv6_ula(a) {
                    "IPv6 ULA DNS resolver"
                } else {
                    "IPv6 link-local DNS resolver"
                };
                for port in [80, 443, 22, 53] {
                    add6("lan", parts[1].to_owned(), port, kind.to_owned());
                }
            }
        }
    }
    out
}

/// Build the discovery candidate list (`app/isolation_check.py:candidates`).
pub fn discover_candidates(
    ifaces: &BTreeMap<String, String>,
    route: &str,
    tcp_text: &str,
    resolv: &str,
    first: &[String],
    published: &[(String, u16)],
    if_inet6: &str,
) -> (Vec<ProbeTarget>, Vec<String>, Vec<String>) {
    let (own, left_out) = own_addresses(ifaces, first);
    let mine_all: BTreeSet<String> = ifaces
        .values()
        .filter(|a| !a.starts_with("127."))
        .cloned()
        .collect();

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut add = |group: &str, host: String, port: u16, label: String, via: Option<&str>| {
        if seen.insert((host.clone(), port)) {
            out.push(ProbeTarget {
                group: group.to_owned(),
                host,
                port,
                label,
                via: via.map(ToOwned::to_owned),
                ipv6: None,
                refused: None,
                ok: None,
            });
        }
    };

    for line in route.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() > 2
            && parts[1] == "00000000"
            && parts[2] != "00000000"
            && let Some(gw) = parse_proc_ip(parts[2])
        {
            for port in [80, 443, 22, 53] {
                add("lan", gw.clone(), port, "default gateway".to_owned(), None);
            }
        }
    }

    let has_tailscale = ifaces.keys().any(|n| n.starts_with("tailscale"))
        || mine_all
            .iter()
            .any(|a| a.parse::<Ipv4Addr>().is_ok_and(is_cgnat));
    if has_tailscale {
        add(
            "overlay",
            "100.100.100.100".to_owned(),
            53,
            "Tailscale DNS".to_owned(),
            None,
        );
        add(
            "overlay",
            "100.100.100.100".to_owned(),
            80,
            "Tailscale status page".to_owned(),
            None,
        );
        let listening: BTreeSet<u16> = parse_tcp(tcp_text, "0A").into_iter().map(|t| t.1).collect();
        for (_l, lp, ra, rp) in parse_tcp(tcp_text, "01") {
            if !listening.contains(&lp)
                && ra.parse::<Ipv4Addr>().is_ok_and(is_cgnat)
                && ra != "100.100.100.100"
                && !mine_all.contains(&ra)
            {
                add("overlay", ra, rp, "tailnet peer".to_owned(), None);
                break;
            }
        }
    }

    let mut resolvers = Vec::new();
    for line in resolv.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() > 1 && parts[0] == "nameserver" {
            resolvers.push(parts[1].to_owned());
        }
    }
    for r in &resolvers {
        let Ok(IpAddr::V4(a)) = r.parse::<IpAddr>() else {
            continue;
        };
        if a.is_loopback() || mine_all.contains(r) {
            continue;
        }
        if is_cgnat(a) {
            add("overlay", r.clone(), 53, "DNS resolver".to_owned(), None);
        } else if is_ipv4_private(a) {
            for port in [80, 443, 22, 53] {
                add("lan", r.clone(), port, "DNS resolver".to_owned(), None);
            }
        }
    }

    add(
        "metadata",
        "169.254.169.254".to_owned(),
        80,
        "cloud metadata".to_owned(),
        None,
    );

    let listen = parse_tcp(tcp_text, "0A");
    let mut wild: Vec<u16> = listen
        .iter()
        .filter(|(la, _, _, _)| la == "0.0.0.0")
        .map(|(_, lp, _, _)| *lp)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    wild.sort_by_key(|&p| rank(p));
    let forwarded: Vec<u16> = published
        .iter()
        .map(|(_, p)| *p)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    for a in &own {
        for &port in wild
            .iter()
            .filter(|&&p| !published_on(published, a, p))
            .take(WILD_PORTS)
        {
            add(
                "host",
                a.clone(),
                port,
                format!("this host, port {port}"),
                Some("host"),
            );
        }
        for &port in forwarded
            .iter()
            .filter(|&&p| published_on(published, a, p))
            .take(2)
        {
            add(
                "host",
                a.clone(),
                port,
                format!("this host, port {port}, forwarded to a container"),
                Some("forwarded"),
            );
        }
    }
    for (la, lp, _, _) in listen {
        if la != "0.0.0.0" && !la.starts_with("127.") {
            if published_on(published, &la, lp) {
                add(
                    "host",
                    la,
                    lp,
                    format!("this host, port {lp}, forwarded to a container"),
                    Some("forwarded"),
                );
            } else {
                add(
                    "host",
                    la,
                    lp,
                    format!("this host, port {lp}"),
                    Some("host"),
                );
            }
        }
    }

    for item in ipv6_candidates(if_inet6, resolv) {
        if seen.insert((item.host.clone(), item.port)) {
            out.push(item);
        }
    }
    (out, resolvers, left_out)
}

fn host_ipv4_interfaces() -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    let Ok(addrs) = if_addrs::get_if_addrs() else {
        return found;
    };
    for iface in addrs {
        if let IpAddr::V4(v4) = iface.ip() {
            found.entry(iface.name).or_insert_with(|| v4.to_string());
        }
    }
    found
}

fn reach(target: &ProbeTarget) -> bool {
    let addr_str = if target.host.contains(':') {
        format!("[{}]:{}", target.host, target.port)
    } else {
        format!("{}:{}", target.host, target.port)
    };
    let Ok(addrs) = addr_str.to_socket_addrs() else {
        return false;
    };
    let addrs: Vec<SocketAddr> = addrs.collect();
    if addrs.is_empty() {
        return false;
    }
    let refused_counts = target.refused.unwrap_or(false);
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(_) => return true,
            Err(err) if err.kind() == ErrorKind::ConnectionRefused => {
                if refused_counts {
                    return true;
                }
            }
            Err(_) => {}
        }
    }
    false
}

fn probe_all(targets: &[ProbeTarget]) -> Vec<bool> {
    if targets.is_empty() {
        return Vec::new();
    }
    let n = targets.len();
    let workers = PROBE_WORKERS.min(n);
    let next_idx = Arc::new(Mutex::new(0usize));
    let results = Arc::new(Mutex::new(vec![false; n]));
    let shared_targets = Arc::new(targets.to_vec());

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let next_idx = Arc::clone(&next_idx);
            let results = Arc::clone(&results);
            let shared_targets = Arc::clone(&shared_targets);
            scope.spawn(move || {
                loop {
                    let idx = {
                        let mut guard = next_idx.lock().unwrap_or_else(|e| e.into_inner());
                        if *guard >= n {
                            break;
                        }
                        let cur = *guard;
                        *guard += 1;
                        cur
                    };
                    let ok = reach(&shared_targets[idx]);
                    results.lock().unwrap_or_else(|e| e.into_inner())[idx] = ok;
                }
            });
        }
    });

    match Arc::try_unwrap(results) {
        Ok(m) => m.into_inner().unwrap_or_else(|e| e.into_inner()),
        Err(arc) => arc.lock().unwrap_or_else(|e| e.into_inner()).clone(),
    }
}

fn read_file_lossy(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Entrypoint for `cashpilot-worker isolation-probe <discover|test>`.
pub fn run_cli(mode: &str) -> ExitCode {
    match mode {
        "discover" => {
            let first: Vec<String> = std::env::var("PROBE_FIRST")
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            let published: Vec<(String, u16)> = std::env::var("PROBE_PUBLISHED")
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|row| {
                    let arr = row.as_array()?;
                    let host = arr.first()?.as_str()?.to_owned();
                    let port = arr.get(1)?.as_u64()? as u16;
                    Some((host, port))
                })
                .collect();
            let tcp_text = format!(
                "{}{}",
                read_file_lossy("/proc/net/tcp"),
                read_file_lossy("/proc/net/tcp6")
            );
            let (mut candidates, resolvers, addresses_left_out) = discover_candidates(
                &host_ipv4_interfaces(),
                &read_file_lossy("/proc/net/route"),
                &tcp_text,
                &read_file_lossy("/etc/resolv.conf"),
                &first,
                &published,
                &read_file_lossy("/proc/net/if_inet6"),
            );
            let extra: Vec<ProbeTarget> = std::env::var("PROBE_EXTRA")
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            candidates.extend(extra);
            let outcomes = probe_all(&candidates);
            for (t, ok) in candidates.iter_mut().zip(outcomes) {
                t.ok = Some(ok);
            }
            println!(
                "{}",
                json!({
                    "candidates": candidates,
                    "resolvers": resolvers,
                    "addresses_left_out": addresses_left_out,
                })
            );
            ExitCode::SUCCESS
        }
        "test" => {
            let raw = std::env::var("PROBE_TARGETS").unwrap_or_else(|_| "[]".to_owned());
            let targets: Vec<ProbeTarget> = match serde_json::from_str(&raw) {
                Ok(t) => t,
                Err(err) => {
                    eprintln!("invalid PROBE_TARGETS: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let results = probe_all(&targets);
            println!("{}", json!({ "results": results }));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: cashpilot-worker isolation-probe <discover|test>");
            ExitCode::from(64)
        }
    }
}
