//! WireGuard `.conf` parser and `wg setconf` generator (`app/vpn_config.py`).

use std::{collections::BTreeMap, net::Ipv4Addr, sync::LazyLock};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Value, json};

pub const MAX_BYTES: usize = 16_384;
pub const DEFAULT_MTU: u16 = 1420;
pub const DEFAULT_KEEPALIVE: u16 = 25;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpnConfigError {
    pub code: &'static str,
    pub params: Value,
}

impl VpnConfigError {
    fn simple(code: &'static str) -> Self {
        Self {
            code,
            params: json!({}),
        }
    }

    fn with_params(code: &'static str, params: Value) -> Self {
        Self { code, params }
    }

    pub fn i18n_key(&self) -> String {
        format!("err.vpn_config.{}", self.code)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct WireGuard {
    pub private_key: String,
    pub address: String,
    pub dns: String,
    pub mtu: u16,
    pub peer_public_key: String,
    pub preshared_key: String,
    pub endpoint_host: String,
    pub endpoint_port: u16,
    pub keepalive: u16,
}

impl std::fmt::Debug for WireGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WireGuard")
            .field("private_key", &"[redacted]")
            .field("address", &self.address)
            .field("dns", &self.dns)
            .field("mtu", &self.mtu)
            .field("peer_public_key", &self.peer_public_key)
            .field(
                "preshared_key",
                if self.preshared_key.is_empty() {
                    &""
                } else {
                    &"[redacted]"
                },
            )
            .field("endpoint_host", &self.endpoint_host)
            .field("endpoint_port", &self.endpoint_port)
            .field("keepalive", &self.keepalive)
            .finish()
    }
}

impl WireGuard {
    /// Non-secret summary for API display.
    pub fn summary(&self) -> Value {
        json!({
            "endpoint": format!("{}:{}", self.endpoint_host, self.endpoint_port),
            "address": self.address,
            "dns": self.dns,
            "mtu": self.mtu,
            "peer": self.peer_public_key.chars().take(8).collect::<String>(),
        })
    }

    /// Clean `wg setconf` file: keys only, no `Endpoint`.
    pub fn setconf(&self) -> String {
        let mut lines = vec![
            "[Interface]".to_owned(),
            format!("PrivateKey = {}", self.private_key),
            String::new(),
            "[Peer]".to_owned(),
            format!("PublicKey = {}", self.peer_public_key),
        ];
        if !self.preshared_key.is_empty() {
            lines.push(format!("PresharedKey = {}", self.preshared_key));
        }
        lines.push("AllowedIPs = 0.0.0.0/0, ::/0".to_owned());
        lines.push(format!("PersistentKeepalive = {}", self.keepalive));
        lines.push(String::new());
        lines.join("\n")
    }
}

fn host_ok(host: &str) -> bool {
    (1..=253).contains(&host.len())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn unicast_v4(text: &str) -> Option<Ipv4Addr> {
    let addr: Ipv4Addr = text.parse().ok()?;
    let [a, b, ..] = addr.octets();
    if a == 0 || a == 127 || a >= 224 || (a == 169 && b == 254) {
        return None;
    }
    Some(addr)
}

fn check_wg_key(value: &str, what: &'static str) -> Result<String, VpnConfigError> {
    let ok = value.len() == 44
        && STANDARD
            .decode(value)
            .is_ok_and(|raw| raw.len() == 32 && STANDARD.encode(raw) == value);
    if !ok {
        return Err(VpnConfigError::with_params("bad_key", json!({"key": what})));
    }
    Ok(value.to_owned())
}

type SectionItems<'a> = Vec<(usize, &'a str, &'a str)>;

fn parse_sections(text: &str) -> Result<(SectionItems<'_>, SectionItems<'_>), VpnConfigError> {
    if text.trim().is_empty() {
        return Err(VpnConfigError::simple("empty"));
    }
    if text.len() > MAX_BYTES {
        return Err(VpnConfigError::with_params(
            "too_long",
            json!({"n": MAX_BYTES}),
        ));
    }
    let mut interfaces: Vec<SectionItems<'_>> = Vec::new();
    let mut peers: Vec<SectionItems<'_>> = Vec::new();
    let mut active: Option<usize> = None;

    for (idx, raw) in text.lines().enumerate() {
        let number = idx + 1;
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
            match line[1..line.len() - 1].trim().to_ascii_lowercase().as_str() {
                "interface" => {
                    interfaces.push(Vec::new());
                    active = Some(0);
                }
                "peer" => {
                    peers.push(Vec::new());
                    active = Some(1);
                }
                _ => {
                    return Err(VpnConfigError::with_params(
                        "unknown_section",
                        json!({"line": number}),
                    ));
                }
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(VpnConfigError::with_params(
                "bad_line",
                json!({"line": number}),
            ));
        };
        match active {
            Some(0) => interfaces
                .last_mut()
                .unwrap()
                .push((number, key.trim(), value.trim())),
            Some(1) => peers
                .last_mut()
                .unwrap()
                .push((number, key.trim(), value.trim())),
            _ => {
                return Err(VpnConfigError::with_params(
                    "bad_line",
                    json!({"line": number}),
                ));
            }
        }
    }
    if interfaces.len() != 1 {
        return Err(VpnConfigError::simple("one_interface"));
    }
    if peers.len() != 1 {
        return Err(VpnConfigError::simple("one_peer"));
    }
    Ok((interfaces.pop().unwrap(), peers.pop().unwrap()))
}

fn read_section(
    items: SectionItems<'_>,
    allowed: &[&str],
) -> Result<BTreeMap<String, String>, VpnConfigError> {
    let mut found = BTreeMap::<String, String>::new();
    for (number, key, value) in items {
        for (names, code) in [
            (
                &["PreUp", "PostUp", "PreDown", "PostDown"][..],
                "runs_command",
            ),
            (&["Table", "FwMark", "SaveConfig"][..], "set_by_tunnel"),
        ] {
            if let Some(name) = names.iter().find(|n| n.eq_ignore_ascii_case(key)) {
                return Err(VpnConfigError::with_params(code, json!({"key": name})));
            }
        }
        let low = key.to_ascii_lowercase();
        if !allowed.contains(&low.as_str()) {
            return Err(VpnConfigError::with_params(
                "unknown_key",
                json!({"line": number}),
            ));
        }
        found
            .entry(low)
            .and_modify(|s| {
                s.push(',');
                s.push_str(value);
            })
            .or_insert_with(|| value.to_owned());
    }
    Ok(found)
}

/// Parse and validate a WireGuard `.conf` file.
pub fn parse_wireguard(text: &str) -> Result<WireGuard, VpnConfigError> {
    let (iface_items, peer_items) = parse_sections(text)?;
    let iface = read_section(
        iface_items,
        &["privatekey", "address", "dns", "mtu", "listenport"],
    )?;
    let peer = read_section(
        peer_items,
        &[
            "publickey",
            "presharedkey",
            "endpoint",
            "allowedips",
            "persistentkeepalive",
        ],
    )?;

    let private_key = check_wg_key(
        iface.get("privatekey").map(String::as_str).unwrap_or(""),
        "PrivateKey",
    )?;
    let peer_public_key = check_wg_key(
        peer.get("publickey").map(String::as_str).unwrap_or(""),
        "PublicKey",
    )?;
    let preshared_key = match peer.get("presharedkey").map(String::as_str) {
        Some(v) if !v.is_empty() => check_wg_key(v, "PresharedKey")?,
        _ => String::new(),
    };

    let mut address = String::new();
    for entry in iface
        .get("address")
        .map(String::as_str)
        .unwrap_or("")
        .split(',')
        .map(str::trim)
    {
        if entry.is_empty() || entry.contains(':') {
            continue;
        }
        let host_part = entry.split('/').next().unwrap_or("");
        let addr = unicast_v4(host_part).ok_or_else(|| VpnConfigError::simple("bad_address"))?;
        address = format!("{addr}/32");
        break;
    }
    if address.is_empty() {
        return Err(VpnConfigError::simple("no_ipv4_address"));
    }

    let mut dns = String::new();
    for entry in iface
        .get("dns")
        .map(String::as_str)
        .unwrap_or("")
        .split(',')
        .map(str::trim)
    {
        if !entry.is_empty()
            && let Some(addr) = unicast_v4(entry)
        {
            dns = addr.to_string();
            break;
        }
    }

    let mut mtu = DEFAULT_MTU;
    if let Some(raw_mtu) = iface.get("mtu").filter(|s| !s.is_empty()) {
        let parsed = raw_mtu.parse::<u16>().unwrap_or(0);
        if !(1280..=1500).contains(&parsed) {
            return Err(VpnConfigError::simple("bad_mtu"));
        }
        mtu = parsed;
    }

    let endpoint = peer.get("endpoint").map(String::as_str).unwrap_or("");
    if endpoint.starts_with('[') {
        return Err(VpnConfigError::simple("endpoint_ipv6"));
    }
    let (host, port_str) = endpoint
        .rsplit_once(':')
        .ok_or_else(|| VpnConfigError::simple("bad_endpoint"))?;
    if !host_ok(host)
        || port_str.is_empty()
        || port_str.len() > 5
        || !port_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(VpnConfigError::simple("bad_endpoint"));
    }
    let port = port_str.parse::<u16>().unwrap_or(0);
    if port == 0 {
        return Err(VpnConfigError::simple("bad_endpoint"));
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') && unicast_v4(host).is_none() {
        return Err(VpnConfigError::simple("bad_endpoint"));
    }

    let mut halves = 0u8;
    for route in peer
        .get("allowedips")
        .map(String::as_str)
        .unwrap_or("")
        .split(',')
        .map(str::trim)
    {
        if let Some((addr_str, bits)) = route.split_once('/')
            && let Ok(ip) = addr_str.parse::<Ipv4Addr>()
        {
            halves |= match bits {
                "0" | "0.0.0.0" => 3,
                "1" | "128.0.0.0" | "127.255.255.255" => 1 << (ip.octets()[0] >> 7),
                _ => 0,
            };
        }
    }
    if halves != 3 {
        return Err(VpnConfigError::simple("not_full_tunnel"));
    }

    let mut keepalive = DEFAULT_KEEPALIVE;
    let raw_ka = peer
        .get("persistentkeepalive")
        .map(String::as_str)
        .unwrap_or("");
    if !raw_ka.is_empty() && !raw_ka.eq_ignore_ascii_case("off") {
        let parsed = raw_ka
            .parse::<u16>()
            .map_err(|_| VpnConfigError::simple("bad_keepalive"))?;
        if parsed > 600 {
            return Err(VpnConfigError::simple("bad_keepalive"));
        }
        keepalive = if parsed == 0 {
            DEFAULT_KEEPALIVE
        } else {
            parsed
        };
    }

    Ok(WireGuard {
        private_key,
        address,
        dns,
        mtu,
        peer_public_key,
        preshared_key,
        endpoint_host: host.to_owned(),
        endpoint_port: port,
        keepalive,
    })
}

/// Extract the whole file and any `PrivateKey`/`PresharedKey` values for redaction,
/// even from a file that does not parse.
pub fn secret_values(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    static KEY_LINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?im)^\s*(?:PrivateKey|PresharedKey)\s*=\s*([A-Za-z0-9+/=]{16,})").unwrap()
    });
    let mut out = vec![text.to_owned()];
    for cap in KEY_LINE.captures_iter(text) {
        if let Some(m) = cap.get(1) {
            out.push(m.as_str().to_owned());
        }
    }
    out
}

/// Whether two `wg setconf` files hold the same `PrivateKey`.
pub fn same_wireguard_key(old: Option<&str>, new: Option<&str>) -> bool {
    static WG_PRIVATE_KEY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?im)^\s*PrivateKey\s*=\s*(\S+)").unwrap());
    let old_key = old.and_then(|s| WG_PRIVATE_KEY.captures(s)?.get(1).map(|m| m.as_str()));
    let new_key = new.and_then(|s| WG_PRIVATE_KEY.captures(s)?.get(1).map(|m| m.as_str()));
    matches!((old_key, new_key), (Some(a), Some(b)) if a == b)
}
