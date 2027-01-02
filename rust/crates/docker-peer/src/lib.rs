//! Is this address a container on one of our own Docker networks?
//!
//! A picture of a browser, with every key typed into it, may cross plain HTTP only between the
//! server and the worker of one Compose project. Their traffic then stays on a bridge inside
//! this machine. Each of them asks here for itself. Any doubt means no.
#![forbid(unsafe_code)]

use std::future::Future;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use socket2::{Domain, Socket, Type};
use tokio::net::UdpSocket;
use tokio::time::timeout;

/// Docker's own resolver, in every container on a network that a user or Compose made.
const DOCKER_DNS: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 11)), 53);
const DNS_WAIT: Duration = Duration::from_secs(2);
/// For one whole look, with every question in it.
const LOOK_WAIT: Duration = Duration::from_secs(3);
/// How many names of one address are followed.
const MAX_NAMES: usize = 8;
const A: u16 = 1;
const PTR: u16 = 12;

/// True when `peer` is another container on a bridge network of this container.
///
/// The bridge's gateway is not one: Docker shows it as the sender of whatever came in through a
/// published port, so it can stand for any machine. Of a network without the default route only
/// the usual first address is known here, and a container that has it is refused too.
///
/// From the inside, two more networks look like a bridge of this machine: an overlay network, and
/// a bridge with a real network card as a port. The server has no Docker and keeps to this check.
/// The worker also asks Docker about its network. What nobody sees is a card that the owner added
/// by hand to a bridge that Docker made.
///
/// The worker decides: the server sends no picture and no typed character before the worker's
/// 101. And a worker gets into the server's list only with an enrolment token, the fleet key or
/// its own key.
pub async fn is_container_on_our_network(peer: IpAddr) -> bool {
    let IpAddr::V4(peer) = peer.to_canonical() else {
        return false;
    };
    // The kernel can take a moment while Docker changes its networks.
    let bridge = tokio::task::spawn_blocking(move || {
        let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
        let (resolv_conf, routes) = (read("/etc/resolv.conf"), read("/proc/net/route"));
        shares_a_bridge(peer, &resolv_conf, &routes, is_bridge_link)
    });
    let look = async { bridge.await.unwrap_or(false) && docker_names(DOCKER_DNS, peer).await };
    in_time(look).await
}

/// The answer of `look`, and no when it takes too long.
pub async fn in_time(look: impl Future<Output = bool>) -> bool {
    timeout(LOOK_WAIT, look).await.unwrap_or(false)
}

/// Both halves are needed. Inside an LXC container, `eth0` is a `veth` on the LAN. A container
/// with the host's network has that link too, and only its resolver gives it away.
fn shares_a_bridge(
    peer: Ipv4Addr,
    resolv_conf: &str,
    routes: &str,
    bridge_link: impl Fn(&str) -> bool,
) -> bool {
    asks_only(resolv_conf, DOCKER_DNS.ip()) && on_a_bridge(peer, routes, bridge_link)
}

/// With the host's network, or on Docker's default bridge, the resolver is another one.
fn asks_only(resolv_conf: &str, resolver: IpAddr) -> bool {
    let mut servers = resolv_conf
        .lines()
        .filter_map(|line| line.trim().strip_prefix("nameserver"))
        .peekable();
    servers.peek().is_some() && servers.all(|server| server.trim().parse() == Ok(resolver))
}

/// `routes` is `/proc/net/route`. The address must be directly reachable, and not a gateway.
/// Every route to it must lead to a bridge, because the kernel takes the narrowest one.
fn on_a_bridge(peer: Ipv4Addr, routes: &str, bridge_link: impl Fn(&str) -> bool) -> bool {
    let peer = u32::from(peer);
    let mut direct = false;
    for line in routes.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let number = |at: usize| {
            let hex = fields.get(at)?;
            u32::from_str_radix(hex, 16).ok().map(u32::from_be)
        };
        let (Some(network), Some(gateway), Some(mask)) = (number(1), number(2), number(7)) else {
            return false;
        };
        // Only one network has the default route. The gateway of the others is not in the table:
        // Docker takes the first address for it.
        if gateway == peer || (mask != 0 && peer == network.wrapping_add(1)) {
            return false;
        }
        if mask == 0 || peer & mask != network {
            continue;
        }
        let itself = peer != network && peer != network | !mask;
        if gateway != 0 || !itself || !bridge_link(fields[0]) {
            return false;
        }
        direct = true;
    }
    direct
}

/// A container is on a bridge through one end of a `veth` pair. A macvlan or an ipvlan puts it on
/// the LAN itself. Only the kernel can tell: `/sys` shows the first two alike.
fn is_bridge_link(name: &str) -> bool {
    let index = std::fs::read_to_string(Path::new("/sys/class/net").join(name).join("ifindex"));
    index
        .ok()
        .and_then(|index| {
            let index = index.trim().parse().ok()?;
            link_kind(&ask_kernel(index)?, index)
        })
        .is_some_and(|kind| kind == "veth")
}

const RTM_NEWLINK: u16 = 16;
const RTM_GETLINK: u16 = 18;
const IFLA_LINKINFO: u16 = 18;
const IFLA_INFO_KIND: u16 = 1;
/// A netlink header and the fixed part of a link message.
const LINK_START: usize = 16 + 16;

/// The kernel's answer about one network interface, over netlink. It needs no rights.
fn ask_kernel(index: i32) -> Option<Vec<u8>> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let mut question = Vec::with_capacity(LINK_START);
    question.extend((LINK_START as u32).to_ne_bytes());
    question.extend(RTM_GETLINK.to_ne_bytes());
    // NLM_F_REQUEST, then the number of this question and no sender.
    question.extend(1u16.to_ne_bytes());
    question.extend([0; 8]);
    // Any family and type, this interface, no flags to change.
    question.extend([0; 4]);
    question.extend(index.to_ne_bytes());
    question.extend([0; 8]);

    // AF_NETLINK and SOCK_RAW, with protocol 0: NETLINK_ROUTE.
    let mut kernel = Socket::new(Domain::from(16), Type::from(3), None).ok()?;
    kernel.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    kernel.write_all(&question).ok()?;
    let mut answer = vec![0; 1 << 16];
    let len = kernel.read(&mut answer).ok()?;
    answer.truncate(len);
    Some(answer)
}

/// What kind of link the kernel's answer describes. `None` for an error, for another interface
/// than `index`, and for a real card.
fn link_kind(answer: &[u8], index: i32) -> Option<String> {
    let len = u32::from_ne_bytes(answer.get(..4)?.try_into().ok()?);
    let answer = answer.get(..usize::try_from(len).ok()?)?;
    let kind: [u8; 2] = answer.get(4..6)?.try_into().ok()?;
    let about = answer.get(20..24)?.try_into().ok()?;
    if u16::from_ne_bytes(kind) != RTM_NEWLINK || i32::from_ne_bytes(about) != index {
        return None;
    }
    let info = attribute(answer.get(LINK_START..)?, IFLA_LINKINFO)?;
    let kind = attribute(info, IFLA_INFO_KIND)?;
    let kind = kind.strip_suffix(&[0]).unwrap_or(kind);
    Some(std::str::from_utf8(kind).ok()?.to_owned())
}

/// The netlink attribute `wanted` in `list`.
fn attribute(mut list: &[u8], wanted: u16) -> Option<&[u8]> {
    loop {
        let word = |at: usize| Some(u16::from_ne_bytes(list.get(at..at + 2)?.try_into().ok()?));
        let (len, kind) = (usize::from(word(0)?), word(2)?);
        let value = list.get(4..len)?;
        // The two highest bits are flags.
        if kind & 0x3fff == wanted {
            return Some(value);
        }
        list = list.get(len.next_multiple_of(4)..)?;
    }
}

/// The resolver gives a container's address its name, and the name the same address.
async fn docker_names(resolver: SocketAddr, peer: Ipv4Addr) -> bool {
    let [a, b, c, d] = peer.octets();
    let Some(answer) = ask(resolver, &format!("{d}.{c}.{b}.{a}.in-addr.arpa"), PTR).await else {
        return false;
    };
    let names = answer.records.iter().filter(|r| r.kind == PTR);
    for Record { data, .. } in names.take(MAX_NAMES) {
        if let Some((name, _)) = read_name(&answer.message, *data)
            && let Some(back) = ask(resolver, &name, A).await
            && back.records.iter().any(|r| {
                r.kind == A && back.message.get(r.data..r.data + r.len) == Some(&peer.octets())
            })
        {
            return true;
        }
    }
    false
}

struct Record {
    kind: u16,
    data: usize,
    len: usize,
}

struct Answer {
    message: Vec<u8>,
    records: Vec<Record>,
}

async fn ask(resolver: SocketAddr, name: &str, kind: u16) -> Option<Answer> {
    let mut query = vec![0x43, 0x50, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.split('.') {
        query.push(
            u8::try_from(label.len())
                .ok()
                .filter(|n| (1..64).contains(n))?,
        );
        query.extend_from_slice(label.as_bytes());
    }
    query.push(0);
    query.extend_from_slice(&kind.to_be_bytes());
    query.extend_from_slice(&[0, 1]);

    // Connected, so only the resolver can answer.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok()?;
    socket.connect(resolver).await.ok()?;
    socket.send(&query).await.ok()?;
    let mut message = vec![0; 1500];
    let len = timeout(DNS_WAIT, socket.recv(&mut message))
        .await
        .ok()?
        .ok()?;
    message.truncate(len);
    let records = parse(&message, &query)?;
    Some(Answer { message, records })
}

/// The answer records of a successful reply to `query`.
fn parse(message: &[u8], query: &[u8]) -> Option<Vec<Record>> {
    let word = |at: usize| {
        Some(u16::from_be_bytes(
            message.get(at..at + 2)?.try_into().ok()?,
        ))
    };
    let is_reply = message.get(2)? & 0x80 != 0;
    let failed = message.get(3)? & 0x0f != 0;
    if message.get(..2) != query.get(..2) || !is_reply || failed || word(4)? != 1 {
        return None;
    }
    let mut at = read_name(message, 12)?.1 + 4;
    let mut records = Vec::new();
    for _ in 0..word(6)? {
        at = read_name(message, at)?.1;
        let len = word(at + 8)?.into();
        let data = at + 10;
        message.get(data..data + len)?;
        records.push(Record {
            kind: word(at)?,
            data,
            len,
        });
        at = data + len;
    }
    Some(records)
}

/// The name at `at`, and where the bytes after it start.
fn read_name(message: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut labels: Vec<&str> = Vec::new();
    let mut end = None;
    // A name has at most 127 labels. The limit also ends a loop of pointers.
    for _ in 0..255 {
        let len = usize::from(*message.get(at)?);
        match len {
            0 => return Some((labels.join("."), end.unwrap_or(at + 1))),
            0xc0.. => {
                end.get_or_insert(at + 2);
                at = (len & 0x3f) << 8 | usize::from(*message.get(at + 1)?);
            }
            1..64 => {
                labels.push(std::str::from_utf8(message.get(at + 1..at + 1 + len)?).ok()?);
                at += 1 + len;
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// eth0 is `172.20.0.0/16` with the default route, eth1 is `10.5.0.0/24` beside it.
    const ROUTES: &str = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
eth0\t00000000\t010014AC\t0003\t0\t0\t0\t00000000\t0\t0\t0
eth0\t000014AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0
eth1\t0000050A\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
";

    fn ip(text: &str) -> Ipv4Addr {
        text.parse().unwrap()
    }

    #[test]
    fn only_a_neighbour_on_a_bridge_is_near() {
        for near in ["172.20.0.3", "172.20.9.9", "10.5.0.2"] {
            assert!(on_a_bridge(ip(near), ROUTES, |_| true), "{near}");
            assert!(
                !on_a_bridge(ip(near), ROUTES, |_| false),
                "{near} on the LAN"
            );
            assert!(
                !on_a_bridge(ip(near), "", |_| true),
                "{near} without a table"
            );
        }
        for (far, why) in [
            ("172.20.0.1", "the gateway"),
            ("10.5.0.1", "the gateway of the second network"),
            ("192.168.1.20", "a box on the LAN"),
            ("8.8.8.8", "a box on the internet"),
            ("172.20.255.255", "everyone on the network"),
            ("172.20.0.0", "the network"),
            ("127.0.0.1", "ourselves"),
        ] {
            assert!(!on_a_bridge(ip(far), ROUTES, |_| true), "{far}: {why}");
        }
        assert!(
            !on_a_bridge(ip("172.20.0.3"), "head\neth0 zz\n", |_| true),
            "a table we cannot read"
        );
    }

    /// eth0 is a bridge with `192.168.0.0/16`. The second route is part of it.
    #[test]
    fn a_narrower_way_out_of_the_bridge_counts() {
        let near = |second: &str| {
            let first = "eth0\t0000A8C0\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0";
            let routes = format!("head\n{first}\n{second}\n");
            on_a_bridge(ip("192.168.10.7"), &routes, |name| name != "eth1")
        };
        assert!(near(""));
        assert!(
            !near("eth1\t000AA8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0"),
            "a macvlan"
        );
        assert!(
            !near("eth0\t000AA8C0\t0900A8C0\t0003\t0\t0\t0\t00FFFFFF\t0\t0\t0"),
            "a gateway"
        );
        assert!(
            near("eth1\t0014A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0"),
            "elsewhere"
        );
    }

    /// The link is a `veth`, and its other end is on the LAN's bridge of the LXC host.
    #[test]
    fn the_hosts_network_inside_an_lxc_container_is_the_lan() {
        let routes = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
eth0\t00000000\t0101A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0
eth0\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
";
        let peer = ip("192.168.1.20");
        let near = |resolv_conf: &str| shares_a_bridge(peer, resolv_conf, routes, |_| true);
        assert!(on_a_bridge(peer, routes, |_| true), "the link says yes");
        assert!(!near("nameserver 192.168.1.1\n"));
        assert!(near("nameserver 127.0.0.11\n"), "a Docker network");
    }

    /// An attribute, filled up to four bytes.
    fn packed(kind: u16, value: &[u8]) -> Vec<u8> {
        let mut out = (value.len() as u16 + 4).to_ne_bytes().to_vec();
        out.extend(kind.to_ne_bytes());
        out.extend(value);
        out.resize(out.len().next_multiple_of(4), 0);
        out
    }

    #[test]
    fn the_kernel_names_the_kind_of_a_link() {
        let answer = |message: u16, attributes: &[u8]| {
            let mut out = vec![0; LINK_START];
            out[4..6].copy_from_slice(&message.to_ne_bytes());
            out[20..24].copy_from_slice(&7i32.to_ne_bytes());
            out.extend(attributes);
            let len = out.len() as u32;
            out[..4].copy_from_slice(&len.to_ne_bytes());
            out
        };
        let name = packed(3, b"eth0\0");
        for kind in ["veth", "macvlan", "ipvlan"] {
            let text = format!("{kind}\0");
            let info = packed(IFLA_LINKINFO | 0x8000, &packed(1, text.as_bytes()));
            let all = [name.clone(), info].concat();
            assert_eq!(link_kind(&answer(16, &all), 7).as_deref(), Some(kind));
            assert_eq!(link_kind(&answer(2, &all), 7), None, "an error");
            let cut = answer(16, &all[..all.len() - 8]);
            assert_eq!(link_kind(&cut, 7), None, "cut off");
            assert_eq!(link_kind(&answer(16, &all), 8), None, "another one");
            let mut short = answer(16, &all);
            short.truncate(short.len() - 1);
            assert_eq!(link_kind(&short, 7), None, "less than it says");
        }
        assert_eq!(link_kind(&answer(16, &name), 7), None, "a real card");
        assert_eq!(link_kind(&answer(16, &[0; 8]), 7), None, "nonsense");
        assert_eq!(link_kind(&[], 7), None);
    }

    /// Against the kernel this test runs on. Number 1 is the loopback interface everywhere.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_kernel_answers_an_ordinary_user() {
        let loopback = ask_kernel(1).unwrap();
        let name = attribute(&loopback[LINK_START..], 3);
        assert_eq!(name, Some(b"lo\0".as_slice()));
        assert!(!is_bridge_link("lo"));
        assert!(!is_bridge_link("no-such-link"));
        assert_eq!(link_kind(&ask_kernel(i32::MAX).unwrap(), i32::MAX), None);
    }

    #[test]
    fn only_dockers_own_resolver_counts() {
        let docker = DOCKER_DNS.ip();
        assert!(asks_only(
            "search lan\nnameserver 127.0.0.11\noptions ndots:0\n",
            docker
        ));
        for other in [
            "",
            "nameserver 192.168.1.1",
            "nameserver 127.0.0.11\nnameserver 192.168.1.1",
            "# nameserver 127.0.0.11",
        ] {
            assert!(!asks_only(other, docker), "{other:?}");
        }
    }

    /// A resolver that knows `ui.net` as 172.20.0.3, and answers for `lie.net` with `lie`.
    async fn resolver(lie: Ipv4Addr) -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0; 512];
            loop {
                let (len, from) = socket.recv_from(&mut buf).await.unwrap();
                let (name, end) = read_name(&buf[..len], 12).unwrap();
                let data: Option<Vec<u8>> = match name.as_str() {
                    "3.0.20.172.in-addr.arpa" => Some(b"\x02ui\x03net\0".into()),
                    "4.0.20.172.in-addr.arpa" => Some(b"\x03lie\x03net\0".into()),
                    "ui.net" => Some(ip("172.20.0.3").octets().into()),
                    "lie.net" => Some(lie.octets().into()),
                    _ => None,
                };
                let mut reply = buf[..end + 4].to_vec();
                reply[2] = 0x81;
                match data {
                    None => reply[3] = 3,
                    Some(data) => {
                        reply[7] = 1;
                        // The name again, as a pointer to the question.
                        reply.extend_from_slice(&[0xc0, 12]);
                        reply.extend_from_slice(&buf[end..end + 4]);
                        reply.extend_from_slice(&[0, 0, 2, 88, 0, data.len() as u8]);
                        reply.extend_from_slice(&data);
                    }
                }
                socket.send_to(&reply, from).await.unwrap();
            }
        });
        addr
    }

    #[tokio::test]
    async fn the_name_must_lead_back_to_the_address() {
        let dns = resolver(ip("172.20.0.9")).await;
        assert!(docker_names(dns, ip("172.20.0.3")).await);
        assert!(
            !docker_names(dns, ip("172.20.0.4")).await,
            "another address"
        );
        assert!(!docker_names(dns, ip("172.20.0.5")).await, "no name");
        let dns = resolver(ip("172.20.0.4")).await;
        assert!(docker_names(dns, ip("172.20.0.4")).await);
    }

    /// It gives the address 20 names and never says where they lead.
    #[tokio::test]
    async fn many_names_do_not_add_up() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dns = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0; 512];
            loop {
                let (len, from) = socket.recv_from(&mut buf).await.unwrap();
                let (_, end) = read_name(&buf[..len], 12).unwrap();
                if buf[end..end + 2] != PTR.to_be_bytes() {
                    continue;
                }
                let mut reply = buf[..end + 4].to_vec();
                (reply[2], reply[7]) = (0x81, 20);
                for _ in 0..20 {
                    reply.extend_from_slice(&[0xc0, 12, 0, 12, 0, 1, 0, 0, 2, 88, 0, 3]);
                    reply.extend_from_slice(b"\x01a\0");
                }
                socket.send_to(&reply, from).await.unwrap();
            }
        });
        let look = in_time(docker_names(dns, ip("172.20.0.3")));
        let near = timeout(2 * LOOK_WAIT, look).await;
        assert_eq!(near, Ok(false), "a limit for all names together");
    }

    #[test]
    fn a_broken_reply_is_no_answer() {
        assert!(read_name(&[0xc0, 0], 0).is_none(), "a pointer to itself");
        assert!(read_name(&[5, b'a'], 0).is_none(), "cut off");
        let query = [0x43, 0x50, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1];
        let mut reply = query;
        reply[2] = 0x81;
        assert!(parse(&reply, &query).is_some_and(|records| records.is_empty()));
        for (at, value) in [(0, 9), (2, 1), (3, 3), (7, 1)] {
            let mut bad = reply;
            bad[at] = value;
            assert!(parse(&bad, &query).is_none(), "byte {at} = {value}");
        }
    }
}
