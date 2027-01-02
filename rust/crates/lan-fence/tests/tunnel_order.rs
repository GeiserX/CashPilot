//! A tunnel's opening must come before the drop of the exit it reaches, in both firewalls.

use cashpilot_lan_fence::{parse_tunnels, render_iptables, render_nft, tunnel_allows};

const SUBNET: &str = "172.18.0.0/16";
const TUNNELS: &str = "172.18.0.5:udp,172.18.0.6:tcp:88.1.2.3:1080,172.18.0.7:udp:88.1.2.3:51820";

type Render = fn(
    &str,
    &str,
    &[String],
    bool,
    &[String],
    bool,
    &[cashpilot_lan_fence::Allow],
) -> Result<String, String>;

fn rules(render: Render) -> Vec<String> {
    let exits = ["81.61.1.9".to_owned(), "88.1.2.3".to_owned()];
    let allow = tunnel_allows(&parse_tunnels(Some(TUNNELS), SUBNET).unwrap(), &exits);
    let text = render("cp-isolated", SUBNET, &[], true, &exits, false, &allow).unwrap();
    text.lines().map(str::to_owned).collect()
}

fn line(rules: &[String], name: &str) -> usize {
    let found: Vec<usize> = (0..rules.len())
        .filter(|&i| rules[i].split([' ', '"']).any(|word| word == name))
        .collect();
    assert_eq!(found.len(), 1, "{name}: {rules:#?}");
    found[0]
}

#[test]
fn a_tunnel_is_let_through_before_its_exit_is_dropped() {
    for (render, pass) in [
        (render_nft as Render, " accept "),
        (render_iptables as Render, " -j RETURN"),
    ] {
        let rules = rules(render);
        // The home's own addresses stay closed to a tunnel: their drops come first.
        let lan = line(&rules, "rfc1918-192");
        for (name, exit) in [
            ("tunnel-172.18.0.5-81.61.1.9-udp", "egress-81.61.1.9"),
            ("tunnel-172.18.0.5-88.1.2.3-udp", "egress-88.1.2.3"),
            ("tunnel-172.18.0.6-88.1.2.3-tcp1080", "egress-88.1.2.3"),
            ("tunnel-172.18.0.7-88.1.2.3-udp51820", "egress-88.1.2.3"),
        ] {
            let opening = line(&rules, name);
            assert!(rules[opening].contains(pass), "{}", rules[opening]);
            assert!(lan < opening, "{name}");
            assert!(opening < line(&rules, exit), "{name}: {rules:#?}");
        }
    }
}

#[test]
fn a_wireguard_tunnel_gets_one_port_of_its_server_and_nothing_else() {
    for (render, port) in [
        (render_nft as Render, "udp dport 51820"),
        (render_iptables as Render, "-p udp --dport 51820"),
    ] {
        let rules = rules(render);
        let of_it: Vec<&String> = rules.iter().filter(|l| l.contains("172.18.0.7")).collect();
        assert_eq!(of_it.len(), 1, "{of_it:?}");
        assert!(of_it[0].contains(port), "{}", of_it[0]);
        assert!(of_it[0].contains("88.1.2.3"), "{}", of_it[0]);
    }
}
