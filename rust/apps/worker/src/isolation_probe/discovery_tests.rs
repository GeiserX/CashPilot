//! What the host side of the isolation check tries, from the text of `/proc` and
//! `resolv.conf`. An address left out here is an address nobody tests.
use super::*;

const TCP_HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue\n";
const LISTEN: &str = "0A";
const ESTABLISHED: &str = "01";

/// An address as the kernel prints it: each 32-bit word in the machine's own byte order.
fn hex(addr: &str) -> String {
    let words = |octets: &[u8]| -> String {
        octets
            .chunks(4)
            .map(|w| format!("{:08X}", u32::from_ne_bytes(w.try_into().unwrap())))
            .collect()
    };
    match addr.parse::<IpAddr>().unwrap() {
        IpAddr::V4(a) => words(&a.octets()),
        IpAddr::V6(a) => words(&a.octets()),
    }
}

fn connection(local: &str, port: u16, remote: &str, remote_port: u16, state: &str) -> String {
    format!(
        "   0: {}:{port:04X} {}:{remote_port:04X} {state} 0 0 0\n",
        hex(local),
        hex(remote)
    )
}

fn listening(on: &[(&str, u16)]) -> String {
    on.iter()
        .map(|(addr, port)| {
            let any = if addr.contains(':') { "::" } else { "0.0.0.0" };
            connection(addr, *port, any, 0, LISTEN)
        })
        .collect()
}

fn route() -> String {
    format!(
        "Iface\tDestination\tGateway\tFlags\nbr0\t00000000\t{}\t0003\nbr0\t{}\t00000000\t0001\n",
        hex("192.168.50.1"),
        hex("192.168.50.0")
    )
}

fn ifaces(of: &[(&str, &str)]) -> BTreeMap<String, String> {
    of.iter()
        .map(|(n, a)| ((*n).to_owned(), (*a).to_owned()))
        .collect()
}

struct Found {
    targets: Vec<ProbeTarget>,
    resolvers: Vec<String>,
    left_out: Vec<String>,
}

impl Found {
    fn group(&self, group: &str) -> Vec<(&str, u16)> {
        self.targets
            .iter()
            .filter(|t| t.group == group)
            .map(|t| (t.host.as_str(), t.port))
            .collect()
    }

    fn ports(&self, host: &str) -> Vec<u16> {
        self.targets
            .iter()
            .filter(|t| t.host == host)
            .map(|t| t.port)
            .collect()
    }

    fn via(&self, host: &str, port: u16) -> Option<&str> {
        self.targets
            .iter()
            .find(|t| t.host == host && t.port == port)
            .and_then(|t| t.via.as_deref())
    }
}

#[derive(Default)]
struct Host<'a> {
    ifaces: &'a [(&'a str, &'a str)],
    tcp: String,
    resolv: &'a str,
    first: &'a [&'a str],
    published: &'a [(&'a str, u16)],
}

impl Host<'_> {
    fn discover(&self) -> Found {
        self.discover_on(&ifaces(self.ifaces))
    }

    fn discover_on(&self, ifaces: &BTreeMap<String, String>) -> Found {
        let first: Vec<String> = self.first.iter().map(|a| (*a).to_owned()).collect();
        let published: Vec<(String, u16)> = self
            .published
            .iter()
            .map(|(a, p)| ((*a).to_owned(), *p))
            .collect();
        let (targets, resolvers, left_out) = discover_candidates(
            ifaces,
            &route(),
            &format!("{TCP_HEADER}{}", self.tcp),
            self.resolv,
            &first,
            &published,
            "",
        );
        Found {
            targets,
            resolvers,
            left_out,
        }
    }
}

const ETH0: &[(&str, &str)] = &[("lo", "127.0.0.1"), ("eth0", "192.168.1.10")];

#[test]
fn the_lan_router_and_the_metadata_address_are_always_tried() {
    let found = Host {
        ifaces: ETH0,
        ..Default::default()
    }
    .discover();
    // Port 53 last: a router that lets DNS through is judged on another port too.
    assert_eq!(found.ports("192.168.50.1"), [80, 443, 22, 53]);
    assert_eq!(found.group("metadata"), [("169.254.169.254", 80)]);
    assert!(found.group("overlay").is_empty(), "no Tailscale here");
}

/// On a range of its own (Headscale) only the name gives Tailscale away. An interface with
/// another name is known by its address.
#[test]
fn tailscale_is_found_by_its_name_or_by_its_address() {
    for iface in [("tailscale1", "10.200.0.5"), ("tun9", "100.70.1.2")] {
        let found = Host {
            ifaces: &[("eth0", "192.168.50.100"), iface],
            ..Default::default()
        }
        .discover();
        assert_eq!(
            found.group("overlay"),
            [("100.100.100.100", 53), ("100.100.100.100", 80)],
            "{iface:?}"
        );
    }
}

#[test]
fn the_tailnet_peer_is_one_this_host_connected_to() {
    let found = Host {
        ifaces: &[("tailscale0", "100.70.1.2")],
        tcp: listening(&[("0.0.0.0", 22)])
            // A peer on our own sshd: its port is no service.
            + &connection("100.70.1.2", 22, "100.90.0.9", 51234, ESTABLISHED)
            + &connection("100.70.1.2", 41000, "100.80.3.4", 443, ESTABLISHED),
        ..Default::default()
    }
    .discover();
    let peers: Vec<_> = found
        .targets
        .iter()
        .filter(|t| t.label == "tailnet peer")
        .map(|t| (t.host.as_str(), t.port))
        .collect();
    assert_eq!(peers, [("100.80.3.4", 443)]);
}

#[test]
fn a_private_resolver_is_tried_on_a_port_besides_53() {
    let found = Host {
        ifaces: ETH0,
        resolv: "nameserver 192.168.1.2\nnameserver 9.9.9.9\nnameserver 127.0.0.53\nnameserver 192.168.1.10\n",
        ..Default::default()
    }
    .discover();
    assert_eq!(found.ports("192.168.1.2"), [80, 443, 22, 53]);
    for not_on_the_lan in ["9.9.9.9", "127.0.0.53", "192.168.1.10"] {
        assert!(found.ports(not_on_the_lan).is_empty(), "{not_on_the_lan}");
    }
    assert_eq!(
        found.resolvers,
        ["192.168.1.2", "9.9.9.9", "127.0.0.53", "192.168.1.10"]
    );
}

#[test]
fn many_docker_bridges_never_push_out_the_lan_address() {
    let mut all = ifaces(&[
        ("lo", "127.0.0.1"),
        ("br0", "192.168.50.100"),
        ("tailscale1", "100.70.1.2"),
    ]);
    for i in 0..14 {
        all.insert(format!("br-a{i}"), format!("10.{i}.0.1"));
        all.insert(format!("br-b{i}"), format!("172.{}.0.1", 17 + i));
        all.insert(format!("br-c{i}"), format!("192.168.{}.1", 100 + i));
    }
    let found = Host {
        tcp: listening(&[("0.0.0.0", 22)]),
        // The earner's own gateway, and an address that is not ours.
        first: &["172.30.0.1", "172.99.0.1"],
        ..Default::default()
    }
    .discover_on(&all);
    let hosts: BTreeSet<&str> = found.group("host").into_iter().map(|(h, _)| h).collect();
    for kept in ["192.168.50.100", "100.70.1.2", "172.30.0.1"] {
        assert!(hosts.contains(kept), "{kept} is not tested");
    }
    assert!(!hosts.contains("172.99.0.1"));
    assert_eq!(hosts.len(), MAX_OWN);
    // The report names every address it did not test.
    assert_eq!(found.left_out.len(), 44 - MAX_OWN);
    assert!(found.left_out.iter().all(|a| !hosts.contains(a.as_str())));
}

#[test]
fn the_host_is_tried_on_the_ports_it_listens_on() {
    let found = Host {
        ifaces: ETH0,
        tcp: listening(&[
            ("0.0.0.0", 8080),
            ("0.0.0.0", 443),
            ("0.0.0.0", 21),
            ("0.0.0.0", 22),
            ("192.168.1.10", 9000),
            ("127.0.0.1", 5432),
        ]),
        ..Default::default()
    }
    .discover();
    let ports: Vec<u16> = found.group("host").iter().map(|t| t.1).collect();
    assert_eq!(ports, [22, 443, 21, 8080, 9000]);
}

/// A socket on `[::]` takes IPv4 too, so it is a service on every IPv4 address of the host.
#[test]
fn a_dual_stack_listener_is_tried_over_ipv4() {
    let found = Host {
        ifaces: ETH0,
        tcp: listening(&[
            ("0.0.0.0", 3551),
            ("::", 9100),
            ("::1", 631),
            ("fd00::10", 8443),
            ("::ffff:192.168.1.10", 7000),
        ]),
        ..Default::default()
    }
    .discover();
    assert_eq!(
        found.group("host"),
        [
            ("192.168.1.10", 3551),
            ("192.168.1.10", 9100),
            ("192.168.1.10", 7000)
        ]
    );

    // Ports bound to one interface also read 0.0.0.0, and answer on no other address. Three
    // of them must not use up every try.
    let found = Host {
        ifaces: &[("docker0", "172.17.0.1")],
        tcp: listening(&[
            ("0.0.0.0", 3551),
            ("0.0.0.0", 3702),
            ("0.0.0.0", 5355),
            ("::", 8384),
            ("::", 9100),
            ("::", 9323),
            ("::", 22000),
        ]),
        ..Default::default()
    }
    .discover();
    let ports = found.ports("172.17.0.1");
    assert!(ports.contains(&9100) && ports.contains(&9323), "{ports:?}");
}

/// A port of the host arrives on INPUT. A port Docker publishes crosses FORWARD. A fence can
/// close one and miss the other, so each address is tried on both.
#[test]
fn a_published_port_never_stands_in_for_a_port_of_the_host() {
    const LAN: &str = "192.168.50.110";
    const TAILNET: &str = "100.111.219.97";
    let wild: Vec<(&str, u16)> = [1993, 2020, 2993].map(|p| ("0.0.0.0", p)).into();
    let mut open = wild.clone();
    for addr in [LAN, TAILNET] {
        open.extend([22, 80, 443].map(|p| (addr, p)));
    }
    let on = |published: &[(&str, u16)]| {
        Host {
            ifaces: &[
                ("br0", LAN),
                ("tailscale1", TAILNET),
                ("docker0", "172.17.0.1"),
            ],
            tcp: listening(&open),
            published,
            ..Default::default()
        }
        .discover()
    };

    let found = on(&wild);
    for addr in [LAN, TAILNET] {
        let served: Vec<u16> = found
            .ports(addr)
            .into_iter()
            .filter(|p| found.via(addr, *p) == Some("host"))
            .collect();
        assert_eq!(served, [22, 80, 443], "{addr}");
        assert_eq!(found.via(addr, 1993), Some("forwarded"), "{addr}");
    }
    let forwarded = found.targets.iter().find(|t| t.port == 1993).unwrap();
    assert!(forwarded.label.contains("forwarded to a container"));

    // Published on one address only.
    let found = on(&[(LAN, 80)]);
    assert_eq!(found.via(LAN, 80), Some("forwarded"));
    assert_eq!(found.via(TAILNET, 80), Some("host"));

    // Docker without its userland proxy has no listener, and the way in is still there.
    let found = Host {
        ifaces: ETH0,
        published: &[("", 8443)],
        ..Default::default()
    }
    .discover();
    assert_eq!(found.group("host"), [("192.168.1.10", 8443)]);
    assert_eq!(found.via("192.168.1.10", 8443), Some("forwarded"));
}

#[test]
fn local_ipv6_addresses_are_tried_and_public_ones_are_not() {
    let if_inet6 = "\
00000000000000000000000000000001 01 80 10 80 lo
fd770000000000000000000000000001 02 40 00 80 eth0
fe80000000000000a8c1abfffe010203 02 40 20 80 eth0
20010db8000100020000000000000005 02 40 00 80 eth0
fe800000000000000000000000000009 03 40 20 80 docker0
";
    let resolv = "nameserver fd00::53\nnameserver fe80::1%eth0\nnameserver 2001:db8::1\n";
    let targets = ipv6_candidates(if_inet6, resolv);
    let of = |group: &str| -> BTreeSet<&str> {
        targets
            .iter()
            .filter(|t| t.group == group)
            .map(|t| t.host.as_str())
            .collect()
    };
    assert_eq!(
        of("host"),
        ["fd77::1", "fe80::a8c1:abff:fe01:203%eth0"].into()
    );
    assert_eq!(of("lan"), ["fd00::1", "fd00::53", "fe80::1%eth0"].into());
    assert!(targets.iter().all(|t| t.ipv6 == Some(true)));
    assert!(ipv6_candidates("", resolv).is_empty(), "no IPv6 here");
}
