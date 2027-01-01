//! All name resolution and egress measurements are fixture observations.
use std::{collections::BTreeSet, net::IpAddr};

use cashpilot_config::{Egress, WorkerSettings};
use serde_json::Value;

use crate::producer::running;

// The shared config parser exposes the public-address check through Fixed.
// Supplying a single synthetic setting makes this a pure classification.
fn public(raw: &str) -> Option<IpAddr> {
    let settings =
        WorkerSettings::parse("", |key| (key == "CASHPILOT_EGRESS_IP").then_some(raw)).ok()?;
    match settings.egress {
        Egress::Fixed(ip) => Some(ip),
        _ => None,
    }
}

fn host(address: &str) -> &str {
    let address = address.trim();
    if let Some(v6) = address.strip_prefix('[') {
        return v6.split(']').next().unwrap_or_default().trim();
    }
    if let Some((name, port)) = address.split_once(':')
        && !name.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        return name.trim();
    }
    address
}

fn verdict(host: &str, ip: IpAddr, resolved: &Value) -> Option<String> {
    if let Ok(literal) = host.parse::<IpAddr>() {
        let Some(advertised) = public(host) else {
            return Some(format!(
                "This service advertises {host}, a private address the network cannot dial back. Set the advertised address to your public DDNS hostname (preferred) or public IP."
            ));
        };
        if literal.is_ipv4() != ip.is_ipv4() || advertised == ip {
            return None;
        }
        return Some(format!(
            "This service advertises {host}, but this machine's current public IP is {ip} — the network is dialling an address this machine no longer has (a silent ISP re-provision does exactly this). Update the advertised address, and prefer a DDNS hostname so the next IP change heals itself. If this machine's IP changed within the last hour, this can also be a stale reading that clears itself. If you deliberately forward this service through a different WAN than this machine's default egress, this comparison does not apply."
        ));
    }
    if host.is_empty()
        || host.len() > 253
        || !host.as_bytes()[0].is_ascii_alphanumeric()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return None;
    }
    let answers = resolved.as_array()?;
    if answers.is_empty() {
        return Some(format!(
            "This service advertises the hostname {host}, which does not resolve at all — the network cannot even look it up. Check the DNS record (did the DDNS updater stop?)."
        ));
    }
    let comparable: BTreeSet<_> = answers
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| {
            s.parse::<IpAddr>()
                .is_ok_and(|addr| addr.is_ipv4() == ip.is_ipv4())
        })
        .collect();
    if comparable.is_empty()
        || comparable
            .iter()
            .any(|s| s.parse::<IpAddr>().ok() == Some(ip))
    {
        return None;
    }
    let public_ips: Vec<_> = comparable
        .into_iter()
        .filter(|s| public(s).is_some())
        .take(3)
        .collect();
    let shown = if public_ips.is_empty() {
        "only non-public addresses".into()
    } else {
        public_ips.join(", ")
    };
    Some(format!(
        "This service advertises {host}, which resolves to {shown}, but this machine's current public IP is {ip} — the network is dialling an address this machine does not have. If the IP just changed, a DDNS updater may simply be lagging and this clears itself; if it persists, fix the record. If you deliberately forward this service through a different WAN than this machine's default egress, this comparison does not apply."
    ))
}

pub(super) fn mismatch(data: &Value, matches: &[&Value], worker: Option<i64>) -> Option<String> {
    let reported = matches.iter().find(|c| {
        running(c)
            && c["_worker_id"]
                .as_i64()
                .is_some_and(|id| worker.is_none_or(|w| w == id))
            && c["advertised_address"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
    })?;
    let id = reported["_worker_id"].as_i64()?.to_string();
    let ip = public(data["egress"][id].as_str()?)?;
    let name = host(reported["advertised_address"].as_str()?);
    let reason = verdict(name, ip, &data["resolved"][name])?;
    match reported["_node"].as_str().filter(|s| !s.is_empty()) {
        Some(node) => Some(format!("On {node}: {reason}")),
        None => Some(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// N12 (#53 regression): expanded vs compressed IPv6 textual forms compare equal by parsed IpAddr.
    #[test]
    fn ipv6_expanded_and_compressed_forms_match_without_false_mismatch() {
        let compressed: IpAddr = "2001:4860:4860::8888".parse().unwrap();
        let resolved = json!(["2001:4860:4860:0000:0000:0000:0000:8888"]);
        assert_eq!(verdict("node.example.com", compressed, &resolved), None);

        // Different public IPv6 still produces a mismatch verdict
        let other_resolved = json!(["2001:4860:4860::8844"]);
        assert!(verdict("node.example.com", compressed, &other_resolved).is_some());
    }

    #[test]
    fn the_host_is_taken_out_of_an_advertised_address() {
        for (given, wanted) in [
            ("84.54.25.89:28967", "84.54.25.89"),
            ("mynode.ddns.net:28967", "mynode.ddns.net"),
            ("mynode.ddns.net", "mynode.ddns.net"),
            // A colon with nothing after it is a typing slip, not part of the name.
            ("mynode.ddns.net:", "mynode.ddns.net"),
            ("[2001:db8::1]:28967", "2001:db8::1"),
            ("2001:db8::1", "2001:db8::1"),
            ("2001:db8::", "2001:db8::"),
            ("  host:1  ", "host"),
            ("[]:28967", ""),
            ("   ", ""),
        ] {
            assert_eq!(host(given), wanted, "{given:?}");
        }
    }

    /// What the owner is told, or None when nothing can be said, for one advertised address.
    fn told(advertised: &str, egress: Value, resolved: Value) -> Option<String> {
        let copy = json!({
            "status": "running", "_worker_id": 7, "_node": "nas", "advertised_address": advertised
        });
        let data = json!({"egress": {"7": egress}, "resolved": {(host(advertised)): resolved}});
        mismatch(&data, &[&copy], None)
    }

    /// A node that advertises an address this machine no longer has looks healthy and is dialled
    /// by nobody. Each case here is one where that is certain.
    #[test]
    fn an_address_this_machine_does_not_have_is_reported() {
        let own = || json!("81.61.1.9");
        for (advertised, resolved, words) in [
            (
                "84.54.25.89:28967",
                Value::Null,
                &["84.54.25.89", "81.61.1.9"][..],
            ),
            (
                "192.168.50.100:28967",
                Value::Null,
                &["private address"][..],
            ),
            (
                "node.example.org:28967",
                json!(["84.54.25.89"]),
                &["node.example.org", "84.54.25.89", "81.61.1.9"][..],
            ),
            (
                "node.example.org:28967",
                json!(["84.54.25.89", "2606:4700::9"]),
                &["84.54.25.89"][..],
            ),
            (
                "gone.example.org:28967",
                json!([]),
                &["does not resolve"][..],
            ),
        ] {
            let reason = told(advertised, own(), resolved).expect(advertised);
            assert!(reason.starts_with("On nas: "), "{reason}");
            for word in words {
                assert!(reason.contains(word), "{word}: {reason}");
            }
        }
        // The name is the worker's, the answer is from inside this network: never repeated.
        let inside = told("in.example.org:1", own(), json!(["192.168.50.100"])).unwrap();
        assert!(!inside.contains("192.168.50.100"), "{inside}");
        assert!(inside.contains("only non-public addresses"), "{inside}");
    }

    /// A wrong warning sends the owner to repair a DNS record that is fine.
    #[test]
    fn nothing_is_said_when_the_address_fits_or_cannot_be_judged() {
        let own = || json!("81.61.1.9");
        for (advertised, egress, resolved, why) in [
            ("81.61.1.9:28967", own(), Value::Null, "the same address"),
            (
                "n.example.org:1",
                own(),
                json!(["81.61.1.9"]),
                "resolves here",
            ),
            (
                "n.example.org:1",
                own(),
                json!(["81.61.1.9", "2606:4700::9"]),
                "one of its records is this machine",
            ),
            ("n.example.org:1", own(), Value::Null, "the lookup failed"),
            (
                "n.example.org:1",
                own(),
                json!(["2606:4700::9"]),
                "only IPv6",
            ),
            (
                "84.54.25.89:1",
                json!("2606:4700::1234"),
                Value::Null,
                "this machine was seen on IPv6",
            ),
            (
                "84.54.25.89:1",
                Value::Null,
                Value::Null,
                "own address unknown",
            ),
            ("", own(), json!(["84.54.25.89"]), "nothing advertised"),
            ("[]:1", own(), json!([]), "no host in it"),
        ] {
            assert_eq!(told(advertised, egress, resolved), None, "{why}");
        }
    }
}
