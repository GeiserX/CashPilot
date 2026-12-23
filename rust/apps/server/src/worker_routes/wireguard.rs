//! Validate an uploaded configuration without echoing its contents (app/vpn_config.py).
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::net::Ipv4Addr;

fn unicast(raw: &str) -> Option<Ipv4Addr> {
    raw.parse::<Ipv4Addr>()
        .ok()
        .filter(|ip| !matches!(ip.octets()[0], 0 | 127 | 224..=255) && !ip.is_link_local())
}
pub(super) fn parse(raw: &str, lang: &str) -> Result<(String, Value), ApiError> {
    let fail = |key: &str, params: Value| {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(lang, &format!("err.vpn_config.{key}"), params),
        )
    };
    let bad = |key: &str| fail(key, Value::Null);
    if raw.trim().is_empty() {
        return Err(bad("empty"));
    }
    if raw.len() > 16384 {
        return Err(fail("too_long", json!({"n":16384})));
    }
    let mut sections = Vec::new();
    let mut fields = Vec::new();
    for (i, line) in raw.lines().enumerate() {
        let line = line
            .split('#')
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }
        let n = i + 1;
        if line.starts_with('[') && line.ends_with(']') {
            let name = line[1..line.len() - 1].trim().to_ascii_lowercase();
            if !matches!(name.as_str(), "interface" | "peer") {
                return Err(fail("unknown_section", json!({"line":n})));
            }
            sections.push(name == "peer");
            continue;
        }
        let Some((&peer, (k, v))) = sections.last().zip(line.split_once('=')) else {
            return Err(fail("bad_line", json!({"line":n})));
        };
        fields.push((peer, n, k.trim().to_ascii_lowercase(), v.trim()));
    }
    if sections.iter().filter(|p| !**p).count() != 1 {
        return Err(bad("one_interface"));
    }
    if sections.len() != 2 {
        return Err(bad("one_peer"));
    }
    let mut data = HashMap::<String, String>::new();
    for peer in [false, true] {
        for (_, n, key, value) in fields.iter().filter(|r| r.0 == peer) {
            for (reason, names) in [
                (
                    "runs_command",
                    &["PreUp", "PostUp", "PreDown", "PostDown"][..],
                ),
                ("set_by_tunnel", &["Table", "FwMark", "SaveConfig"][..]),
            ] {
                if let Some(name) = names.iter().find(|s| s.eq_ignore_ascii_case(key)) {
                    return Err(fail(reason, json!({"key":name})));
                }
            }
            let allowed = if peer {
                [
                    "publickey",
                    "presharedkey",
                    "endpoint",
                    "allowedips",
                    "persistentkeepalive",
                ]
            } else {
                ["privatekey", "address", "dns", "mtu", "listenport"]
            };
            if !allowed.contains(&key.as_str()) {
                return Err(fail("unknown_key", json!({"line":n})));
            }
            data.entry(key.clone())
                .and_modify(|s| {
                    s.push(',');
                    s.push_str(value)
                })
                .or_insert_with(|| value.to_string());
        }
    }
    let field = |key: &str| data.get(key).map_or("", String::as_str);
    for key in ["PrivateKey", "PublicKey", "PresharedKey"] {
        let value = field(&key.to_ascii_lowercase());
        if key == "PresharedKey" && value.is_empty() {
            continue;
        }
        if !STANDARD
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == 32 && STANDARD.encode(bytes) == value)
        {
            return Err(fail("bad_key", json!({"key":key})));
        }
    }
    let address = field("address")
        .split(',')
        .map(str::trim)
        .find(|v| !v.is_empty() && !v.contains(':'))
        .ok_or_else(|| bad("no_ipv4_address"))?;
    let address =
        unicast(address.split('/').next().unwrap_or_default()).ok_or_else(|| bad("bad_address"))?;
    let dns = field("dns")
        .split(',')
        .find_map(|s| unicast(s.trim()))
        .map(|v| v.to_string())
        .unwrap_or_default();
    let mtu = if field("mtu").is_empty() {
        1420
    } else {
        crate::s6a_support::py_int_text(field("mtu"))
            .filter(|v| (1280..=1500).contains(v))
            .ok_or_else(|| bad("bad_mtu"))? as u16
    };
    let endpoint = field("endpoint");
    if endpoint.starts_with('[') {
        return Err(bad("endpoint_ipv6"));
    }
    let (host, port) = endpoint
        .rsplit_once(':')
        .ok_or_else(|| bad("bad_endpoint"))?;
    if !valid_host(host)
        || host.bytes().all(|b| b == b'.' || b.is_ascii_digit()) && unicast(host).is_none()
    {
        return Err(bad("bad_endpoint"));
    }
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|&p| p > 0 && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| bad("bad_endpoint"))?;
    let networks: std::collections::HashSet<_> = field("allowedips")
        .split(',')
        .filter_map(|s| s.trim().parse::<ipnet::Ipv4Net>().ok())
        .map(|n| n.trunc().to_string())
        .collect();
    if !(networks.contains("0.0.0.0/0")
        || networks.contains("0.0.0.0/1") && networks.contains("128.0.0.0/1"))
    {
        return Err(bad("not_full_tunnel"));
    }
    let keep = field("persistentkeepalive");
    if !keep.is_empty()
        && !keep.eq_ignore_ascii_case("off")
        && !crate::s6a_support::py_int_text(keep).is_some_and(|n| (0..=600).contains(&n))
    {
        return Err(bad("bad_keepalive"));
    }
    Ok((
        field("privatekey").to_string(),
        json!({"host":host,"port":port,"wg":{"endpoint":format!("{host}:{port}"),"address":format!("{address}/32"),"dns":dns,"mtu":mtu,"peer":&field("publickey")[..8]}}),
    ))
}
pub(super) fn valid_host(host: &str) -> bool {
    (1..=253).contains(&host.len())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
}
