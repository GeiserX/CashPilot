//! Pure Rust port of `app/procnet.py`: `/proc/net` socket table & SNMP counter parser,
//! bounded snapshot summariser, remote address classifier, netlink `sock_diag` parser,
//! and cgroup v2 inode attribution.
//!
//! Runs both inside the short-lived `cashpilot-worker activity-probe` container
//! (uid 65534, read-only rootfs, no capabilities) and on the worker itself (`classify`).

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use serde_json::{Map, Value, json};

pub const DNS_PORTS: &[u16] = &[53, 853];
pub const DOCKER_DNS: &str = "127.0.0.11";
pub const TAILSCALE_DNS: &str = "100.100.100.100";
pub const METADATA: &[&str] = &["169.254.169.254", "fd00:ec2::254"];
pub const LAN_DRIVERS: &[&str] = &["macvlan", "ipvlan"];

pub const SNMP_TCP: &[&str] = &[
    "ActiveOpens",
    "PassiveOpens",
    "AttemptFails",
    "EstabResets",
    "CurrEstab",
];
pub const SNMP_UDP: &[&str] = &["InDatagrams", "OutDatagrams"];

pub const SOCKET_FILES: &[(&str, &str)] = &[
    ("tcp", "/proc/net/tcp"),
    ("tcp6", "/proc/net/tcp6"),
    ("udp", "/proc/net/udp"),
    ("udp6", "/proc/net/udp6"),
];

pub const NETLINK_SOCK_DIAG: i32 = 4;
pub const SOCK_DIAG_BY_FAMILY: u16 = 20;
pub const NLM_F_REQUEST: u16 = 0x1;
pub const NLM_F_DUMP: u16 = 0x300;
pub const NLM_F_DUMP_INTR: u16 = 0x10;
pub const NLMSG_ERROR: u16 = 2;
pub const NLMSG_DONE: u16 = 3;
pub const INET_DIAG_CGROUP_ID: u16 = 21;
pub const MAX_DIAG_MESSAGES: usize = 200_000;
pub const DIAG_STATES: u32 = !((1 << 6) | (1 << 12));
pub const CGROUP_ROOT: &str = "/sys/fs/cgroup";
pub const CGROUP_MAX_DEPTH: usize = 6;
pub const CGROUP_MAX_DIRS: usize = 5000;

pub const AF_INET_NUM: u8 = 2;
pub const AF_INET6_NUM: u8 = 10;

pub const DIAG_DUMPS: &[(&str, u8, u8)] = &[
    ("tcp", AF_INET_NUM, 6),
    ("tcp6", AF_INET6_NUM, 6),
    ("udp", AF_INET_NUM, 17),
    ("udp6", AF_INET6_NUM, 17),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketRow {
    pub proto: String,
    pub lip: String,
    pub lport: u16,
    pub rip: String,
    pub rport: u16,
    pub state: String,
    pub cgroup: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct NetContext {
    pub gateways: Vec<String>,
    pub dns: Vec<String>,
    pub subnets: Vec<(String, String)>,
    pub peers: Option<Vec<String>>,
}

fn tcp_state_name(hex_upper: &str) -> &'static str {
    match hex_upper {
        "01" => "est",
        "02" => "syn_sent",
        "03" => "syn_recv",
        "04" | "05" | "06" | "08" | "09" | "0B" => "closed",
        "0A" => "listen",
        _ => "other",
    }
}

/// Decode a `/proc/net` hex IP address (8 chars IPv4 or 32 chars IPv6, host byte order).
/// IPv4-mapped IPv6 folds to IPv4 (`app/procnet.py:hex_ip`).
pub fn hex_ip(hexval: &str) -> Result<String, &'static str> {
    if !hexval.is_ascii() {
        return Err("not a /proc/net address");
    }
    if hexval.len() == 8 {
        let word = u32::from_str_radix(hexval, 16).map_err(|_| "not a /proc/net address")?;
        return Ok(Ipv4Addr::from(word.to_ne_bytes()).to_string());
    }
    if hexval.len() == 32 {
        let mut raw = [0u8; 16];
        for i in 0..4 {
            let word = u32::from_str_radix(&hexval[i * 8..(i + 1) * 8], 16)
                .map_err(|_| "not a /proc/net address")?;
            raw[i * 4..(i + 1) * 4].copy_from_slice(&word.to_ne_bytes());
        }
        let addr = Ipv6Addr::from(raw);
        if let Some(v4) = addr.to_ipv4_mapped() {
            return Ok(v4.to_string());
        }
        return Ok(addr.to_string());
    }
    Err("not a /proc/net address")
}

/// Parse one `/proc/net/{tcp,tcp6,udp,udp6}` table (`app/procnet.py:parse_sockets`).
pub fn parse_sockets(text: &str, proto: &str) -> (Vec<SocketRow>, usize) {
    let family = if proto.starts_with("udp") {
        "udp"
    } else {
        "tcp"
    };
    let mut found = Vec::new();
    let mut malformed = 0usize;
    for line in text.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.is_empty() || parts[0] == "sl" {
            continue;
        }
        if parts.len() < 4 {
            malformed += 1;
            continue;
        }
        let Some((la, lp)) = parts[1].split_once(':') else {
            malformed += 1;
            continue;
        };
        let Some((ra, rp)) = parts[2].split_once(':') else {
            malformed += 1;
            continue;
        };
        let state_hex = parts[3].to_ascii_uppercase();
        if state_hex.len() != 2 || u8::from_str_radix(&state_hex, 16).is_err() {
            malformed += 1;
            continue;
        }
        let (Ok(lip), Ok(lport), Ok(rip), Ok(rport)) = (
            hex_ip(la),
            u16::from_str_radix(lp, 16),
            hex_ip(ra),
            u16::from_str_radix(rp, 16),
        ) else {
            malformed += 1;
            continue;
        };
        let state = if family == "udp" {
            let connected = rport != 0
                && rip
                    .parse::<IpAddr>()
                    .is_ok_and(|addr| !addr.is_unspecified());
            if connected { "est" } else { "other" }
        } else {
            tcp_state_name(&state_hex)
        };
        found.push(SocketRow {
            proto: family.to_owned(),
            lip,
            lport,
            rip,
            rport,
            state: state.to_owned(),
            cgroup: None,
        });
    }
    (found, malformed)
}

fn parse_snmp6_udp(text: Option<&str>) -> Option<(i64, i64)> {
    let mut in_dg: Option<i64> = None;
    let mut out_dg: Option<i64> = None;
    for line in text?.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() == 2 {
            match parts[0] {
                "Udp6InDatagrams" => in_dg = Some(parts[1].parse::<i64>().ok()?),
                "Udp6OutDatagrams" => out_dg = Some(parts[1].parse::<i64>().ok()?),
                _ => {}
            }
        }
    }
    Some((in_dg?, out_dg?))
}

/// Parse `/proc/net/snmp` and optional `/proc/net/snmp6` (`app/procnet.py:parse_snmp`).
pub fn parse_snmp(text: &str, text6: Option<&str>) -> Option<Value> {
    let lines: Vec<&str> = text.lines().collect();
    let mut tcp: Option<BTreeMap<&str, i64>> = None;
    let mut udp: Option<BTreeMap<&str, i64>> = None;
    for pair in lines.windows(2) {
        let n: Vec<&str> = pair[0].split_whitespace().collect();
        let v: Vec<&str> = pair[1].split_whitespace().collect();
        if n.len() > 1 && n[0] == v[0] && matches!(n[0], "Tcp:" | "Udp:") && n.len() == v.len() {
            let mut map = BTreeMap::new();
            let mut ok = true;
            for (&k, &raw) in n[1..].iter().zip(&v[1..]) {
                if let Ok(num) = raw.parse::<i64>() {
                    map.insert(k, num);
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                if n[0] == "Tcp:" {
                    tcp = Some(map);
                } else {
                    udp = Some(map);
                }
            }
        }
    }
    let tcp = tcp?;
    let mut tcp_out = Map::new();
    for &k in SNMP_TCP {
        let &val = tcp.get(k)?;
        tcp_out.insert(k.to_owned(), json!(val));
    }
    let udp_out = if let Some(u) = udp
        && let (Some(&in_v4), Some(&out_v4)) = (u.get("InDatagrams"), u.get("OutDatagrams"))
    {
        let (in_add, out_add) = parse_snmp6_udp(text6).unwrap_or((0, 0));
        json!({
            "InDatagrams": in_v4 + in_add,
            "OutDatagrams": out_v4 + out_add,
        })
    } else {
        Value::Null
    };
    Some(json!({
        "tcp": Value::Object(tcp_out),
        "udp": udp_out,
    }))
}

fn is_loopback_str(ip: &str) -> bool {
    ip.parse::<IpAddr>().map_or(true, |a| a.is_loopback())
}

/// Fold socket snapshots into one bounded summary (`app/procnet.py:summarise`).
pub fn summarise(snapshots: &[Vec<SocketRow>], cap_out: usize, cap_in: usize) -> Value {
    let mut listening: BTreeSet<u16> = BTreeSet::new();
    for snap in snapshots {
        for s in snap {
            if s.proto == "tcp" && s.state == "listen" {
                listening.insert(s.lport);
            }
        }
    }

    type OutKey = (String, String, u16);
    type OutVal = (usize, BTreeMap<String, usize>);
    let mut out: BTreeMap<OutKey, OutVal> = BTreeMap::new();
    let mut inbound: BTreeMap<(u16, String), usize> = BTreeMap::new();
    let mut listen: BTreeSet<u16> = BTreeSet::new();
    let mut est_max = 0usize;
    let mut syn_max = 0usize;
    let mut udp_bound = 0usize;

    for snap in snapshots {
        for s in snap {
            if s.proto == "tcp" && s.state == "listen" && !is_loopback_str(&s.lip) {
                listen.insert(s.lport);
            }
        }
        let mut est = 0usize;
        let mut syn = 0usize;
        let mut bound = 0usize;
        let mut seen_out: BTreeSet<(String, String, u16)> = BTreeSet::new();
        let mut seen_in: BTreeSet<(u16, String)> = BTreeSet::new();

        for s in snap {
            if s.state == "listen" {
                continue;
            }
            if s.proto == "udp" && s.state == "other" {
                if !is_loopback_str(&s.lip) {
                    bound += 1;
                }
                continue;
            }
            if is_loopback_str(&s.rip) {
                continue;
            }
            if s.proto == "tcp" && s.state == "est" {
                est += 1;
            } else if s.state == "syn_sent" {
                syn += 1;
            }
            if s.proto == "tcp" && listening.contains(&s.lport) {
                let key = (s.lport, s.rip.clone());
                let entry = inbound.entry(key.clone()).or_insert(0);
                if seen_in.insert(key) {
                    *entry += 1;
                }
            } else {
                let key = (s.proto.clone(), s.rip.clone(), s.rport);
                let entry = out
                    .entry(key.clone())
                    .or_insert_with(|| (0, BTreeMap::new()));
                *entry.1.entry(s.state.clone()).or_insert(0) += 1;
                if seen_out.insert(key) {
                    entry.0 += 1;
                }
            }
        }
        est_max = est_max.max(est);
        syn_max = syn_max.max(syn);
        udp_bound = udp_bound.max(bound);
    }

    let mut out_rows: Vec<(OutKey, OutVal)> = out.into_iter().collect();
    out_rows.sort_by(|(k1, (s1, _)), (k2, (s2, _))| s2.cmp(s1).then_with(|| k1.cmp(k2)));

    let mut in_rows: Vec<((u16, String), usize)> = inbound.into_iter().collect();
    in_rows.sort_by(|(k1, s1), (k2, s2)| s2.cmp(s1).then_with(|| k1.cmp(k2)));

    let total = out_rows.len() + in_rows.len();
    let truncated = out_rows.len() > cap_out || in_rows.len() > cap_in;
    let out_json: Vec<Value> = out_rows
        .into_iter()
        .take(cap_out)
        .map(|((proto, ip, port), (seen, states))| json!([proto, ip, port, seen, states]))
        .collect();
    let in_json: Vec<Value> = in_rows
        .into_iter()
        .take(cap_in)
        .map(|((lport, ip), seen)| json!([ip, lport, seen]))
        .collect();
    let listen_ports: Vec<u16> = listen.into_iter().take(20).collect();

    json!({
        "est_max": est_max,
        "syn_sent_max": syn_max,
        "udp_bound": udp_bound,
        "listen_ports": listen_ports,
        "remotes_total": total,
        "truncated": truncated,
        "out": out_json,
        "in": in_json,
    })
}

fn is_rfc1918(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
        }
        IpAddr::V6(_) => false,
    }
}

fn is_ula(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
        IpAddr::V4(_) => false,
    }
}

fn is_cgnat(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 100 && (o[1] & 0xc0) == 64
        }
        IpAddr::V6(_) => false,
    }
}

fn is_link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 169 && o[1] == 254
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

fn ip_in_cidr(addr: IpAddr, cidr: &str) -> bool {
    let Some((net_str, prefix_str)) = cidr.split_once('/') else {
        return false;
    };
    let (Ok(net_ip), Ok(prefix)) = (net_str.parse::<IpAddr>(), prefix_str.parse::<u32>()) else {
        return false;
    };
    match (addr, net_ip) {
        (IpAddr::V4(a), IpAddr::V4(n)) if prefix <= 32 => {
            let mask = if prefix == 0 {
                0
            } else {
                !0u32 << (32 - prefix)
            };
            (u32::from(a) & mask) == (u32::from(n) & mask)
        }
        (IpAddr::V6(a), IpAddr::V6(n)) if prefix <= 128 => {
            let mask = if prefix == 0 {
                0
            } else {
                !0u128 << (128 - prefix)
            };
            (u128::from(a) & mask) == (u128::from(n) & mask)
        }
        _ => false,
    }
}

/// Classify a remote address from the earner's point of view (`app/procnet.py:classify`).
pub fn classify(ip: &str, port: Option<u16>, ctx: Option<&NetContext>) -> &'static str {
    let Ok(addr) = ip.parse::<IpAddr>() else {
        return "public";
    };
    let text = addr.to_string();
    let empty = NetContext::default();
    let ctx = ctx.unwrap_or(&empty);
    if text == DOCKER_DNS
        || (port == Some(53)
            && (ctx.gateways.iter().any(|g| g == &text)
                || ctx.dns.iter().any(|d| d == &text)
                || text == TAILSCALE_DNS))
    {
        return "infra";
    }
    if METADATA.contains(&text.as_str()) {
        return "metadata";
    }
    if port.is_some_and(|p| DNS_PORTS.contains(&p))
        && (is_rfc1918(addr) || is_ula(addr) || is_cgnat(addr) || is_link_local(addr))
    {
        return "infra";
    }
    if ctx.gateways.iter().any(|g| g == &text) {
        return "docker_host";
    }
    for (cidr, driver) in &ctx.subnets {
        if ip_in_cidr(addr, cidr) {
            if LAN_DRIVERS.contains(&driver.as_str()) {
                return "lan";
            }
            return match &ctx.peers {
                None => "peer",
                Some(peers) if peers.iter().any(|p| p == &text) => "peer",
                Some(_) => "docker_peer",
            };
        }
    }
    if is_rfc1918(addr) || is_ula(addr) {
        return "lan";
    }
    if is_cgnat(addr) {
        return "tailnet";
    }
    if is_link_local(addr) {
        return "link_local";
    }
    if addr.is_multicast() {
        return "multicast";
    }
    if addr.is_loopback() {
        return "infra";
    }
    "public"
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn diag_addr(raw: &[u8; 16], family: u8) -> Option<String> {
    if family == AF_INET_NUM {
        return Some(Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]).to_string());
    }
    if family == AF_INET6_NUM {
        let addr = Ipv6Addr::from(*raw);
        if let Some(v4) = addr.to_ipv4_mapped() {
            return Some(v4.to_string());
        }
        return Some(addr.to_string());
    }
    None
}

/// Parse one netlink read of a `sock_diag` dump (`app/procnet.py:parse_diag`).
/// Returns `(sockets, done, error, interrupted)`.
pub fn parse_diag(data: &[u8], proto: &str) -> (Vec<SocketRow>, bool, i32, bool) {
    const NLMSG_HDR_LEN: usize = 16;
    const DIAG_MSG_LEN: usize = 72;
    const RTA_HDR_LEN: usize = 4;

    let family_name = if proto.starts_with("udp") {
        "udp"
    } else {
        "tcp"
    };
    let mut found = Vec::new();
    let mut off = 0usize;

    while off + NLMSG_HDR_LEN <= data.len() {
        let length = u32::from_ne_bytes(data[off..off + 4].try_into().unwrap()) as usize;
        let kind = u16::from_ne_bytes(data[off + 4..off + 6].try_into().unwrap());
        let flags = u16::from_ne_bytes(data[off + 6..off + 8].try_into().unwrap());
        if length < NLMSG_HDR_LEN || off + length > data.len() {
            return (found, true, -1, false);
        }
        let body = &data[off + NLMSG_HDR_LEN..off + length];
        off += align4(length);

        if kind == NLMSG_DONE {
            let err = if body.len() >= 4 {
                let raw = i32::from_ne_bytes(body[0..4].try_into().unwrap());
                if raw < 0 { -raw } else { 0 }
            } else {
                0
            };
            return (found, true, err, (flags & NLM_F_DUMP_INTR) != 0);
        }
        if kind == NLMSG_ERROR {
            let err = if body.len() >= 4 {
                let raw = i32::from_ne_bytes(body[0..4].try_into().unwrap());
                if raw < 0 { -raw } else { raw }
            } else {
                -1
            };
            return (found, true, err, false);
        }
        if kind != SOCK_DIAG_BY_FAMILY || body.len() < DIAG_MSG_LEN {
            continue;
        }
        let fam = body[0];
        let state_num = body[1];
        let sport = u16::from_be_bytes([body[4], body[5]]);
        let dport = u16::from_be_bytes([body[6], body[7]]);
        let src: [u8; 16] = body[8..24].try_into().unwrap();
        let dst: [u8; 16] = body[24..40].try_into().unwrap();
        let (Some(lip), Some(rip)) = (diag_addr(&src, fam), diag_addr(&dst, fam)) else {
            continue;
        };

        let mut cgroup: Option<u64> = None;
        let mut a = DIAG_MSG_LEN;
        while a + RTA_HDR_LEN <= body.len() {
            let alen = u16::from_ne_bytes([body[a], body[a + 1]]) as usize;
            let atype = u16::from_ne_bytes([body[a + 2], body[a + 3]]);
            if alen < RTA_HDR_LEN || a + alen > body.len() {
                break;
            }
            if atype == INET_DIAG_CGROUP_ID && alen >= RTA_HDR_LEN + 8 {
                let val = u64::from_ne_bytes(
                    body[a + RTA_HDR_LEN..a + RTA_HDR_LEN + 8]
                        .try_into()
                        .unwrap(),
                );
                cgroup = (val != 0).then_some(val);
            }
            a += align4(alen);
        }

        let state = if family_name == "udp" {
            let connected = dport != 0
                && rip
                    .parse::<IpAddr>()
                    .is_ok_and(|addr| !addr.is_unspecified());
            if connected { "est" } else { "other" }
        } else {
            let hex = format!("{state_num:02X}");
            tcp_state_name(&hex)
        };

        found.push(SocketRow {
            proto: family_name.to_owned(),
            lip,
            lport: sport,
            rip,
            rport: dport,
            state: state.to_owned(),
            cgroup,
        });
    }
    (found, false, 0, false)
}

/// Build the raw netlink `SOCK_DIAG_BY_FAMILY` dump request bytes (`app/procnet.py:diag_dump`).
pub fn build_diag_request(family: u8, ipproto: u8) -> [u8; 72] {
    let mut buf = [0u8; 72];
    // nlmsghdr: len=72, type=SOCK_DIAG_BY_FAMILY, flags=NLM_F_REQUEST|NLM_F_DUMP, seq=1, pid=0
    buf[0..4].copy_from_slice(&72u32.to_ne_bytes());
    buf[4..6].copy_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    buf[6..8].copy_from_slice(&(NLM_F_REQUEST | NLM_F_DUMP).to_ne_bytes());
    buf[8..12].copy_from_slice(&1u32.to_ne_bytes());
    // inet_diag_req_v2: family, protocol, ext=0, pad=0, states=DIAG_STATES, sockid=0[48]
    buf[16] = family;
    buf[17] = ipproto;
    buf[20..24].copy_from_slice(&DIAG_STATES.to_ne_bytes());
    buf
}

fn has_subdir(path: &Path) -> bool {
    let Ok(rd) = fs::read_dir(path) else {
        return false;
    };
    for entry in rd.flatten() {
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            return true;
        }
    }
    false
}

/// Collect cgroup v2 directory inodes for `container_id` (`app/procnet.py:cgroup_ids`).
pub fn cgroup_ids(
    container_id: &str,
    root: &Path,
    max_depth: usize,
    max_dirs: usize,
) -> (BTreeSet<u64>, &'static str) {
    if !root.join("cgroup.controllers").exists() {
        return (BTreeSet::new(), "cgroup_v1");
    }
    let cid = container_id.to_ascii_lowercase();
    if cid.len() != 64 || !cid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return (BTreeSet::new(), "cgroup_missing");
    }
    let mut queue: Vec<(PathBuf, usize, bool)> = vec![(root.to_path_buf(), 0, false)];
    let mut seen = 0usize;
    let mut ids = BTreeSet::new();
    let mut cut = false;

    while let Some((path, depth, inside)) = queue.pop() {
        if seen >= max_dirs {
            queue.push((path, depth, inside));
            break;
        }
        let Ok(rd) = fs::read_dir(&path) else {
            cut = cut || inside;
            continue;
        };
        let entries: Vec<fs::DirEntry> = rd.flatten().collect();
        for (i, e) in entries.iter().enumerate() {
            let Ok(ft) = e.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let ino = entry_inode(e);
            seen += 1;
            if seen > max_dirs {
                let remaining_mine = entries[i..]
                    .iter()
                    .any(|x| x.file_name().to_string_lossy().contains(&cid));
                cut = cut || inside || remaining_mine;
                break;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let mine = inside || name.contains(&cid);
            if mine && let Some(inode) = ino {
                ids.insert(inode);
            }
            if depth + 1 < max_depth {
                queue.push((e.path(), depth + 1, mine));
            } else if mine && has_subdir(&e.path()) {
                cut = true;
            }
        }
    }
    if queue.iter().any(|(_, _, mine)| *mine) {
        cut = true;
    }
    if ids.is_empty() {
        return (ids, "cgroup_missing");
    }
    (ids, if cut { "cgroup_partial" } else { "" })
}

#[cfg(unix)]
fn entry_inode(e: &fs::DirEntry) -> Option<u64> {
    use std::os::unix::fs::DirEntryExt;
    Some(e.ino())
}

#[cfg(not(unix))]
fn entry_inode(_e: &fs::DirEntry) -> Option<u64> {
    None
}

pub type DiagDumpFn<'a> = &'a dyn Fn(
    &str,
    u8,
    u8,
    &mut dyn FnMut(&SocketRow) -> bool,
    usize,
) -> io::Result<(Vec<SocketRow>, bool)>;

/// Collect sockets belonging to `ids` across all `DIAG_DUMPS` (`app/procnet.py:cgroup_snapshot`).
pub fn cgroup_snapshot(
    ids: &BTreeSet<u64>,
    dump: DiagDumpFn<'_>,
) -> (Vec<SocketRow>, bool, usize, bool) {
    let mut tagged = false;
    let mut seen = false;
    let mut mine = Vec::new();
    let mut worked = 0usize;
    let mut partial = false;

    for &(proto, family, ipproto) in DIAG_DUMPS {
        let mut keep = |s: &SocketRow| -> bool {
            seen = true;
            let Some(cg) = s.cgroup else {
                return false;
            };
            if cg != 1 {
                tagged = true;
            }
            ids.contains(&cg)
        };
        match dump(proto, family, ipproto, &mut keep, MAX_DIAG_MESSAGES) {
            Ok((sockets, truncated)) => {
                worked += 1;
                partial = partial || truncated;
                for mut s in sockets {
                    s.cgroup = None;
                    mine.push(s);
                }
            }
            Err(_) => {
                partial = true;
            }
        }
    }
    (mine, tagged || !seen, worked, partial)
}

fn classify_summary(mut summary: Value, ctx: &NetContext) -> Value {
    if let Some(out_arr) = summary.get("out").and_then(Value::as_array) {
        let mut classified = Vec::with_capacity(out_arr.len());
        for item in out_arr {
            if let Some(a) = item.as_array()
                && a.len() >= 5
            {
                let ip = a[1].as_str().unwrap_or("");
                let port = a[2].as_u64().and_then(|p| u16::try_from(p).ok());
                let cls = classify(ip, port, Some(ctx));
                classified.push(json!([a[0], a[1], a[2], cls, a[3], a[4]]));
            }
        }
        summary["out"] = Value::Array(classified);
    }
    if let Some(in_arr) = summary.get("in").and_then(Value::as_array) {
        let mut classified = Vec::with_capacity(in_arr.len());
        for item in in_arr {
            if let Some(a) = item.as_array()
                && a.len() >= 3
            {
                let ip = a[0].as_str().unwrap_or("");
                let cls = classify(ip, None, Some(ctx));
                classified.push(json!([a[0], a[1], cls, a[2]]));
            }
        }
        summary["in"] = Value::Array(classified);
    }
    summary
}

fn ctx_from_env() -> Option<NetContext> {
    let raw = std::env::var("PROBE_CTX").ok()?;
    if raw.is_empty() {
        return None;
    }
    let val: Value = serde_json::from_str(&raw).ok()?;
    let obj = val.as_object()?;
    let mut subnets = Vec::new();
    if let Some(arr) = obj.get("subnets").and_then(Value::as_array) {
        for item in arr {
            if let Some(pair) = item.as_array()
                && pair.len() == 2
                && let (Some(a), Some(b)) = (pair[0].as_str(), pair[1].as_str())
            {
                subnets.push((a.to_owned(), b.to_owned()));
            }
        }
    }
    let str_list = |key: &str| -> Vec<String> {
        obj.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(ToOwned::to_owned))
            .collect()
    };
    let peers = match obj.get("peers") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => Some(
            arr.iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                .collect(),
        ),
        _ => Some(Vec::new()),
    };
    Some(NetContext {
        gateways: str_list("gateways"),
        dns: str_list("dns"),
        subnets,
        peers,
    })
}

fn env_int(name: &str, default: usize, low: usize, high: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .map(|n| n.clamp(low as i64, high as i64) as usize)
        .unwrap_or(default)
}

/// Run the `activity-probe` CLI mode (`app/procnet.py:main`).
pub fn run_probe_mode(proc_root: &Path, cgroup_root: &Path, dump: DiagDumpFn<'_>) -> Value {
    let snapshots_n = env_int("PROBE_SNAPSHOTS", 5, 1, 10);
    let gap = env_int("PROBE_GAP", 2, 0, 5);
    let ctx = ctx_from_env();

    if std::env::var("PROBE_MODE").ok().as_deref() == Some("cgroup") {
        let cid = std::env::var("PROBE_CONTAINER").unwrap_or_default();
        let (ids, reason) = cgroup_ids(&cid, cgroup_root, CGROUP_MAX_DEPTH, CGROUP_MAX_DIRS);
        let cut = reason == "cgroup_partial";
        let (snapshots, final_reason, partial) = if !reason.is_empty() && !cut {
            (Vec::new(), reason, false)
        } else {
            let mut snaps = Vec::with_capacity(snapshots_n);
            let mut tagged = false;
            let mut worked = 0usize;
            let mut partial = cut;
            for i in 0..snapshots_n {
                if i > 0 && gap > 0 {
                    thread::sleep(Duration::from_secs(gap as u64));
                }
                let (mine, any_tagged, dumps, missed) = cgroup_snapshot(&ids, dump);
                tagged = tagged || any_tagged;
                worked = worked.max(dumps);
                partial = partial || missed;
                snaps.push(mine);
            }
            if worked == 0 {
                (Vec::new(), "sock_diag_refused", false)
            } else if !tagged {
                (Vec::new(), "kernel_no_cgroup_id", false)
            } else {
                (snaps, "", partial)
            }
        };
        let mut summary = summarise(&snapshots, 40, 20);
        let trunc = summary["truncated"].as_bool().unwrap_or(false) || partial;
        summary["truncated"] = json!(trunc);
        let summary_val = match &ctx {
            Some(c) => classify_summary(summary, c),
            None => summary,
        };
        let mut out = json!({
            "v": 1,
            "attribution": "cgroup",
            "reason": final_reason,
            "netns": null,
            "snmp_start": null,
            "snmp_end": null,
            "summary": summary_val,
            "snapshots": snapshots_n,
        });
        if ctx.is_some() {
            out["classified"] = json!(true);
        }
        return out;
    }

    let netns = fs::read_link(proc_root.join("self/ns/net"))
        .ok()
        .map(|p| p.display().to_string());
    let snmp_start = fs::read_to_string(proc_root.join("net/snmp"))
        .ok()
        .and_then(|s| {
            let s6 = fs::read_to_string(proc_root.join("net/snmp6")).ok();
            parse_snmp(&s, s6.as_deref())
        });

    let mut files = Map::new();
    let mut snapshots = Vec::with_capacity(snapshots_n);
    let mut malformed = 0usize;
    for i in 0..snapshots_n {
        if i > 0 && gap > 0 {
            thread::sleep(Duration::from_secs(gap as u64));
        }
        let mut snap = Vec::new();
        for &(name, _) in SOCKET_FILES {
            let text = fs::read_to_string(proc_root.join("net").join(name)).ok();
            files.insert(name.to_owned(), json!(text.is_some()));
            if let Some(t) = text {
                let (sockets, bad) = parse_sockets(&t, name);
                snap.extend(sockets);
                malformed += bad;
            }
        }
        snapshots.push(snap);
    }

    let snmp_end = fs::read_to_string(proc_root.join("net/snmp"))
        .ok()
        .and_then(|s| {
            let s6 = fs::read_to_string(proc_root.join("net/snmp6")).ok();
            parse_snmp(&s, s6.as_deref())
        });
    let summary = summarise(&snapshots, 40, 20);
    let summary_val = match &ctx {
        Some(c) => classify_summary(summary, c),
        None => summary,
    };
    let mut out = json!({
        "v": 1,
        "netns": netns,
        "snmp_start": snmp_start,
        "snmp_end": snmp_end,
        "summary": summary_val,
        "files": Value::Object(files),
        "malformed": malformed,
        "snapshots": snapshots_n,
    });
    if ctx.is_some() {
        out["classified"] = json!(true);
    }
    out
}
