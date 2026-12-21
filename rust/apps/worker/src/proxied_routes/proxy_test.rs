//! Request-only checks in worker_api._validate_proxy and vpn_config.parse_wireguard.
//! No secret values are interpolated in a refusal.
use std::{collections::BTreeMap, net::Ipv4Addr, sync::LazyLock};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::{guards::py_repr, i18n::t};

fn host_ok(host: &str) -> bool {
    (1..=253).contains(&host.len())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

pub(super) fn validate(proxy: &Map<String, Value>) -> Result<(), String> {
    let string = |key: &str| proxy.get(key).and_then(Value::as_str).unwrap_or_default();
    match string("kind") {
        "tailscale" => {
            static LOGIN: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"^https://[A-Za-z0-9.-]{1,253}(:[0-9]{1,5})?(/[A-Za-z0-9._~/-]*)?$")
                    .unwrap()
            });
            let node = string("exit_node")
                .strip_suffix('\n')
                .unwrap_or(string("exit_node"));
            if string("auth_key").is_empty()
                || !(1..=253).contains(&node.len())
                || !node
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
            {
                return Err(t("worker.tailscale_proxy_needs_auth_key", json!({})));
            }
            let login = string("login_server");
            if !login.is_empty() && !LOGIN.is_match(login.strip_suffix('\n').unwrap_or(login)) {
                return Err(t("worker.tailscale_login_server_must_https", json!({})));
            }
        }
        "wireguard" => wireguard(string("wg_config"))?,
        "http" | "socks5" => {
            let port = match proxy.get("port") {
                Some(Value::Number(n)) => n.as_f64().unwrap_or_default() as i64,
                Some(Value::Bool(b)) => i64::from(*b),
                _ => cashpilot_worker_api::int_text(string("port")).unwrap_or_default(),
            };
            let host = string("host");
            if !host_ok(host.strip_suffix('\n').unwrap_or(host)) || !(1..=65535).contains(&port) {
                return Err(t("worker.proxy_needs_host_name_ipv4", json!({})));
            }
        }
        kind => {
            return Err(t(
                "worker.unknown_proxy_type",
                json!({"kind":py_repr(kind)}),
            ));
        }
    }
    Ok(())
}

fn unicast(addr: &str) -> bool {
    addr.parse::<Ipv4Addr>()
        .is_ok_and(|ip| !matches!(ip.octets(), [0 | 127 | 224..=255, ..] | [169, 254, ..]))
}

fn error(code: &str) -> String {
    t(&format!("err.vpn_config.{code}"), json!({}))
}

type Lines<'a> = Vec<(usize, &'a str, &'a str)>;
fn sections(text: &str) -> Result<(Lines<'_>, Lines<'_>), String> {
    if text.trim().is_empty() {
        return Err(error("empty"));
    }
    if text.len() > 16_384 {
        return Err(t("err.vpn_config.too_long", json!({"n":16384})));
    }
    let mut sections: [Vec<Lines>; 2] = Default::default();
    let mut active: Option<usize> = None;
    for (index, raw) in text.lines().enumerate() {
        let number = index + 1;
        let line = raw
            .split('#')
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let section = match line[1..line.len() - 1].trim().to_ascii_lowercase().as_str() {
                "interface" => 0,
                "peer" => 1,
                _ => return Err(t("err.vpn_config.unknown_section", json!({"line":number}))),
            };
            sections[section].push(Vec::new());
            active = Some(section);
        } else if let (Some(section), Some((key, value))) = (active, line.split_once('=')) {
            sections[section]
                .last_mut()
                .unwrap()
                .push((number, key.trim(), value.trim()));
        } else {
            return Err(t("err.vpn_config.bad_line", json!({"line":number})));
        }
    }
    let [mut interface, mut peer] = sections;
    if interface.len() != 1 {
        return Err(error("one_interface"));
    }
    if peer.len() != 1 {
        return Err(error("one_peer"));
    }
    Ok((interface.pop().unwrap(), peer.pop().unwrap()))
}

fn read(lines: Lines<'_>, allowed: &[&str]) -> Result<BTreeMap<String, String>, String> {
    let mut fields = BTreeMap::<String, String>::new();
    for (line, key, value) in lines {
        for (names, code) in [
            (
                &["PreUp", "PostUp", "PreDown", "PostDown"][..],
                "runs_command",
            ),
            (&["Table", "FwMark", "SaveConfig"][..], "set_by_tunnel"),
        ] {
            if let Some(name) = names.iter().find(|name| name.eq_ignore_ascii_case(key)) {
                return Err(t(&format!("err.vpn_config.{code}"), json!({"key":name})));
            }
        }
        let key = key.to_ascii_lowercase();
        if !allowed.contains(&key.as_str()) {
            return Err(t("err.vpn_config.unknown_key", json!({"line":line})));
        }
        fields
            .entry(key)
            .and_modify(|s| s.push(','))
            .or_default()
            .push_str(value);
    }
    Ok(fields)
}

fn wireguard(text: &str) -> Result<(), String> {
    let (iface, peer) = sections(text)?;
    let mut fields = read(
        iface,
        &["privatekey", "address", "dns", "mtu", "listenport"],
    )?;
    fields.extend(read(
        peer,
        &[
            "publickey",
            "presharedkey",
            "endpoint",
            "allowedips",
            "persistentkeepalive",
        ],
    )?);
    let get = |key: &str| fields.get(key).map(String::as_str).unwrap_or_default();
    for name in ["PrivateKey", "PublicKey", "PresharedKey"] {
        let value = get(&name.to_ascii_lowercase());
        if name == "PresharedKey" && value.is_empty() {
            continue;
        }
        if value.len() != 44
            || !STANDARD
                .decode(value)
                .is_ok_and(|raw| raw.len() == 32 && STANDARD.encode(raw) == value)
        {
            return Err(t("err.vpn_config.bad_key", json!({"key":name})));
        }
    }
    let address = get("address")
        .split(',')
        .map(str::trim)
        .find(|a| !a.is_empty() && !a.contains(':'))
        .ok_or_else(|| error("no_ipv4_address"))?;
    if !unicast(address.split('/').next().unwrap_or("")) {
        return Err(error("bad_address"));
    }
    let mtu = get("mtu");
    if !mtu.is_empty() && !matches!(mtu.parse::<u16>(), Ok(1280..=1500)) {
        return Err(error("bad_mtu"));
    }
    let endpoint = get("endpoint");
    if endpoint.starts_with('[') {
        return Err(error("endpoint_ipv6"));
    }
    let (host, port) = endpoint
        .rsplit_once(':')
        .ok_or_else(|| error("bad_endpoint"))?;
    if !host_ok(host)
        || (host.bytes().all(|b| b == b'.' || b.is_ascii_digit()) && !unicast(host))
        || port.len() > 5
        || !port.bytes().all(|b| b.is_ascii_digit())
        || port.parse::<u16>().unwrap_or_default() == 0
    {
        return Err(error("bad_endpoint"));
    }
    let mut halves = 0;
    for route in get("allowedips").split(',').map(str::trim) {
        if let Some((addr, bits)) = route.split_once('/')
            && let Ok(ip) = addr.parse::<Ipv4Addr>()
        {
            halves |= match bits {
                "0" | "0.0.0.0" => 3,
                "1" | "128.0.0.0" | "127.255.255.255" => 1 << (ip.octets()[0] >> 7),
                _ => 0,
            };
        }
    }
    if halves != 3 {
        return Err(error("not_full_tunnel"));
    }
    let keepalive = get("persistentkeepalive");
    if !keepalive.is_empty()
        && !keepalive.eq_ignore_ascii_case("off")
        && !matches!(keepalive.parse::<u16>(), Ok(0..=600))
    {
        return Err(error("bad_keepalive"));
    }
    Ok(())
}
