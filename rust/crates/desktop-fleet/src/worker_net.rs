//! Private network filtering and address selection for the server-commands worker API.
//!
//! Matches Go `worker_api_net.go`:
//! - Listens ONLY on RFC 1918 (`10/8`, `172.16/12`, `192.168/16`), Tailscale CGNAT
//!   (`100.64/10`), and IPv6 ULA (`fc00::/7`). Never `0.0.0.0`, public, or loopback.
//! - Unmaps IPv4-mapped IPv6 addresses so they cannot bypass the private check.
//! - Skips container/VM bridge interfaces (`docker`, `br-`, `veth`, `cni`, `podman`,
//!   `virbr`, `vmnet`, `bridge1`, and Hyper-V VM switches) while keeping External
//!   Hyper-V switches (`vEthernet (External)`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

pub const WORKER_API_PORT: u16 = 8086;

/// One interface address input to [`listen_addrs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfaceAddr {
    pub iface: String,
    pub up: bool,
    pub loopback: bool,
    pub addr: IpAddr,
}

/// Unmap IPv4-mapped IPv6 (`::ffff:a.b.c.d`) into `IpAddr::V4`.
pub fn unmap(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

/// Reports whether `ip` is in RFC 1918, Tailscale CGNAT (`100.64.0.0/10`), or IPv6 ULA (`fc00::/7`).
pub fn is_private_addr(ip: IpAddr) -> bool {
    match unmap(ip) {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_ula_v6(v6),
    }
}

fn is_private_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 100 && (64..=127).contains(&o[1]))
}

fn is_cgnat_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

fn is_ula_v6(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

fn is_link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// Reports whether `name` is a container or VM bridge interface that must not host the worker API.
pub fn skipped_interface(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("vethernet (") {
        return [
            "vethernet (wsl",
            "vethernet (default switch)",
            "vethernet (dockernat)",
            "vethernet (nat)",
            "vethernet (cashpilot-vm)",
            "vethernet (cpd-svm-",
        ]
        .iter()
        .any(|prefix| lower.starts_with(prefix));
    }
    [
        "docker", "br-", "veth", "cni", "podman", "virbr", "vmnet", "bridge1",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

/// Filter interface addresses to sorted, deduplicated private non-loopback non-bridge addresses.
pub fn listen_addrs(addrs: &[IfaceAddr]) -> Vec<IpAddr> {
    let mut out = Vec::new();
    for a in addrs {
        if !a.up || a.loopback || skipped_interface(&a.iface) {
            continue;
        }
        let ip = unmap(a.addr);
        if ip.is_loopback() || ip.is_unspecified() || is_link_local(ip) || !is_private_addr(ip) {
            continue;
        }
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out.sort();
    out
}

/// Pick the address to report in heartbeats from `listening`: prefer `to_server` if present,
/// else first RFC 1918 IPv4, else first Tailscale IPv4, else first IPv6.
pub fn pick_url_addr(listening: &[IpAddr], to_server: Option<IpAddr>) -> Option<IpAddr> {
    if listening.is_empty() {
        return None;
    }
    if let Some(target) = to_server.map(unmap)
        && listening.contains(&target)
    {
        return Some(target);
    }
    for &ip in listening {
        if let IpAddr::V4(v4) = ip
            && !is_cgnat_v4(v4)
        {
            return Some(ip);
        }
    }
    for &ip in listening {
        if ip.is_ipv4() {
            return Some(ip);
        }
    }
    Some(listening[0])
}

/// Check whether a remote socket address string (`"ip:port"` or `"ip"`) is from a private source.
pub fn source_allowed(remote_addr: &str) -> bool {
    if let Ok(sock) = remote_addr.parse::<SocketAddr>() {
        return is_private_addr(sock.ip());
    }
    if let Ok(ip) = remote_addr.parse::<IpAddr>() {
        return is_private_addr(ip);
    }
    false
}

/// Read live OS interface addresses using `if-addrs`.
pub fn machine_addrs() -> Vec<IfaceAddr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    ifaces
        .into_iter()
        .map(|iface| {
            let up = iface.is_oper_up();
            let loopback = iface.is_loopback();
            let addr = unmap(iface.ip());
            IfaceAddr {
                iface: iface.name,
                up,
                loopback,
                addr,
            }
        })
        .collect()
}

/// Determine the local IP the OS would use to reach `host` without sending packets.
///
/// Go `net.Dial("udp", host:80)` (`worker_api_net.go:151`) dials each resolved address
/// with a socket of that address's family, so an IPv6-only destination gets an IPv6
/// source.
pub fn route_addr(host: &str) -> Option<IpAddr> {
    use std::net::ToSocketAddrs;
    if host.is_empty() {
        return None;
    }
    for dest in (host, 80).to_socket_addrs().ok()? {
        let local = if dest.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let Ok(sock) = UdpSocket::bind(local) else {
            continue;
        };
        if sock.connect(dest).is_ok()
            && let Ok(addr) = sock.local_addr()
        {
            return Some(unmap(addr.ip()));
        }
    }
    None
}
