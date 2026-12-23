//! Pure, platform-independent specification for CashPilot proxy tunnel sidecars:
//! naming, pinned tunnel image validation, WireGuard `.conf` parsing and `setconf`,
//! secret file generation and SHA-256 `settings` digest, POSIX tar encoding,
//! credential redaction, public egress IP validation, and Docker create payloads.
#![forbid(unsafe_code)]

pub mod redact;
pub mod tar;
pub mod wireguard;

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const PROXY_KINDS: [&str; 4] = ["socks5", "http", "tailscale", "wireguard"];
pub const TUNNEL_REPOSITORY: &str = "drumsergio/cashpilot-tunnel";
pub const SECRET_DIR: &str = "/run/cashpilot-secret";
pub const CONTAINER_PREFIX: &str = "cashpilot-";
pub const TUNNEL_PREFIX: &str = "cashpilot-tunnel-";
pub const SHARED_SLUG: &str = "proxy-tunnel";
pub const TEST_SLUG: &str = "proxy-test";
pub const GATE_SLUG: &str = "proxy-gate";
pub const LABEL_MANAGED: &str = "cashpilot.managed";
pub const LABEL_ROLE: &str = "cashpilot.role";
pub const ROLE_TUNNEL: &str = "tunnel";
pub const LABEL_SERVICE: &str = "cashpilot.service";
pub const LABEL_DEPLOYED_BY: &str = "cashpilot.deployed-by";
pub const LABEL_PROXY: &str = "cashpilot.proxy";
pub const LABEL_TUNNEL_FOR: &str = "cashpilot.tunnel-for";
pub const LABEL_GATE: &str = "cashpilot.gate";
pub const LABEL_GATE_OF: &str = "cashpilot.gate-of";
pub const ISOLATED_SUFFIX: &str = ".own";
pub const INNER_DNS: &str = "1.1.1.1";

pub const FLOATING_TAGS: [&str; 6] = ["", "latest", "stable", "edge", "main", "master"];

/// Every file `cp-tunnel` reads. A rewrite writes them all so nothing from old settings remains.
pub const SECRET_KEYS: [&str; 17] = [
    "kind",
    "own_ip",
    "auth_key",
    "exit_node",
    "hostname",
    "login_server",
    "proxy_host",
    "proxy_ip",
    "proxy_port",
    "proxy_scheme",
    "proxy_auth",
    "wg_conf",
    "wg_peer_pub",
    "wg_address",
    "wg_mtu",
    "wg_dns",
    "settings",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelImageError {
    FloatingOverride(String),
    DevelopmentBuild,
}

/// Resolve the pinned tunnel image reference, rejecting floating tags and dev builds.
pub fn tunnel_image(
    override_env: Option<&str>,
    current_version: &str,
) -> Result<String, TunnelImageError> {
    let trimmed_override = override_env.unwrap_or("").trim();
    if !trimmed_override.is_empty() {
        if trimmed_override.contains("@sha256:") {
            return Ok(trimmed_override.to_owned());
        }
        let last_segment = trimmed_override.rsplit('/').next().unwrap_or("");
        let tag = last_segment.rsplit_once(':').map(|(_, t)| t).unwrap_or("");
        if FLOATING_TAGS.contains(&tag.to_ascii_lowercase().as_str()) {
            return Err(TunnelImageError::FloatingOverride(
                trimmed_override.to_owned(),
            ));
        }
        return Ok(trimmed_override.to_owned());
    }
    let current = current_version.trim();
    let stripped = current
        .to_ascii_lowercase()
        .strip_prefix('v')
        .map(str::to_owned)
        .unwrap_or_else(|| current.to_ascii_lowercase());
    if current.is_empty() || current == "dev" || FLOATING_TAGS.contains(&stripped.as_str()) {
        return Err(TunnelImageError::DevelopmentBuild);
    }
    let tag = current.strip_prefix('v').unwrap_or(current);
    Ok(format!("{TUNNEL_REPOSITORY}:{tag}"))
}

/// Legacy tunnel name: one per copy (`cashpilot-tunnel-<slug>-p<proxy_id>`).
pub fn tunnel_name(slug: &str, proxy_id: i64) -> String {
    format!("{TUNNEL_PREFIX}{slug}-p{proxy_id}")
}

/// Shared tunnel name (`cashpilot-tunnel-p<proxy_id>`), or with `slug` a routed/isolated
/// service's own tunnel (`cashpilot-tunnel-p<proxy_id>-<slug>`).
pub fn shared_tunnel_name(proxy_id: i64, slug: Option<&str>) -> String {
    match slug.filter(|s| !s.is_empty()) {
        Some(s) => format!("{TUNNEL_PREFIX}p{proxy_id}-{s}"),
        None => format!("{TUNNEL_PREFIX}p{proxy_id}"),
    }
}

/// Label used inside the tunnel (e.g. its tailnet host name).
pub fn shared_label(proxy_id: i64, slug: Option<&str>) -> String {
    match slug.filter(|s| !s.is_empty()) {
        Some(s) => format!("{s}-p{proxy_id}"),
        None => format!("p{proxy_id}"),
    }
}

/// Proxied earner container name (`cashpilot-<slug>-p<proxy_id>`).
pub fn earner_name(slug: &str, proxy_id: i64) -> String {
    format!("{CONTAINER_PREFIX}{slug}-p{proxy_id}")
}

/// Isolated gate container and network name (`cashpilot-tunnel-gate-<tag>`).
pub fn gate_name(tag: &str) -> String {
    format!("{TUNNEL_PREFIX}gate-{tag}")
}

/// Container hostname derived from its name (strip `cashpilot-`, max 63 chars).
pub fn hostname_for(name: &str) -> String {
    name.strip_prefix(CONTAINER_PREFIX)
        .unwrap_or(name)
        .chars()
        .take(63)
        .collect()
}

/// Tailscale hostname (`cashpilot-<label>`, lowercased, non-`[a-z0-9-]` -> `-`, max 63 chars).
pub fn ts_hostname(label: &str) -> String {
    let raw = format!("cashpilot-{label}").to_ascii_lowercase();
    raw.chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(63)
        .collect()
}

/// Percent-encode a string identically to Python's `urllib.parse.quote(s, safe="")`.
pub fn percent_encode_strict(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

/// Percent-decode a string identically to Python's `urllib.parse.unquote(s)`.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// The `user:password@` part of a proxy URL, percent-encoded, or empty.
pub fn proxy_auth(username: &str, password: &str) -> String {
    if username.is_empty() && password.is_empty() {
        return String::new();
    }
    format!(
        "{}:{}@",
        percent_encode_strict(username),
        percent_encode_strict(password)
    )
}

/// Serialize a `BTreeMap<String, String>` identically to Python's `json.dumps(d, sort_keys=True)`:
/// ASCII-escaped strings, `", "` item separator, `": "` key-value separator.
fn py_json_dumps_str_map(map: &BTreeMap<String, String>) -> String {
    let mut out = String::from("{");
    for (idx, (k, v)) in map.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        push_py_json_str(&mut out, k);
        out.push_str(": ");
        push_py_json_str(&mut out, v);
    }
    out.push('}');
    out
}

fn push_py_json_str(out: &mut String, s: &str) {
    use std::fmt::Write as _;
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c if c.is_ascii() => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}

/// Add the `settings` SHA-256 digest over all non-empty keys except `own_ip`, `proxy_ip`, `settings`.
pub fn with_digest(files: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = files
        .iter()
        .filter(|(k, _)| k.as_str() != "settings")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let digest_of: BTreeMap<String, String> = out
        .iter()
        .filter(|(k, v)| !matches!(k.as_str(), "own_ip" | "proxy_ip") && !v.is_empty())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let encoded = py_json_dumps_str_map(&digest_of);
    let sum = Sha256::digest(encoded.as_bytes());
    out.insert("settings".to_owned(), hex::encode(sum));
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecError {
    UnknownKind(String),
    TailscaleMissingFields,
    ProxyMissingHostOrPort,
    WireGuard(wireguard::VpnConfigError),
}

/// Extract the host that needs DNS resolution before building secret files, if any.
pub fn host_to_resolve(proxy: &Map<String, Value>) -> Result<Option<String>, SpecError> {
    let kind = proxy.get("kind").and_then(Value::as_str).unwrap_or("");
    if !PROXY_KINDS.contains(&kind) {
        return Err(SpecError::UnknownKind(kind.to_owned()));
    }
    match kind {
        "tailscale" => Ok(None),
        "wireguard" => {
            let raw = proxy.get("wg_config").and_then(Value::as_str).unwrap_or("");
            let wg = wireguard::parse_wireguard(raw).map_err(SpecError::WireGuard)?;
            Ok(Some(wg.endpoint_host))
        }
        "socks5" | "http" => {
            let host = proxy
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let port = proxy_port(proxy);
            if host.is_empty() || !(1..=65535).contains(&port) {
                return Err(SpecError::ProxyMissingHostOrPort);
            }
            Ok(Some(host.to_owned()))
        }
        _ => Err(SpecError::UnknownKind(kind.to_owned())),
    }
}

fn proxy_port(proxy: &Map<String, Value>) -> i64 {
    match proxy.get("port") {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Some(Value::Bool(b)) => i64::from(*b),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// Build the secret files map (including `settings` digest) using a pre-resolved `proxy_ip`
/// for `socks5`, `http`, and `wireguard`.
pub fn secret_files_with_ip(
    proxy: &Map<String, Value>,
    own_ip: Option<&str>,
    label: &str,
    resolved_ip: Option<&str>,
) -> Result<BTreeMap<String, String>, SpecError> {
    let kind = proxy.get("kind").and_then(Value::as_str).unwrap_or("");
    if !PROXY_KINDS.contains(&kind) {
        return Err(SpecError::UnknownKind(kind.to_owned()));
    }
    let mut files = BTreeMap::new();
    files.insert("kind".to_owned(), kind.to_owned());
    files.insert("own_ip".to_owned(), own_ip.unwrap_or("").to_owned());

    match kind {
        "tailscale" => {
            let auth_key = proxy.get("auth_key").and_then(Value::as_str).unwrap_or("");
            let exit_node = proxy.get("exit_node").and_then(Value::as_str).unwrap_or("");
            if auth_key.is_empty() || exit_node.is_empty() {
                return Err(SpecError::TailscaleMissingFields);
            }
            files.insert("auth_key".to_owned(), auth_key.to_owned());
            files.insert("exit_node".to_owned(), exit_node.to_owned());
            files.insert("hostname".to_owned(), ts_hostname(label));
            if let Some(ls) = proxy
                .get("login_server")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                files.insert("login_server".to_owned(), ls.to_owned());
            }
        }
        "wireguard" => {
            let raw = proxy.get("wg_config").and_then(Value::as_str).unwrap_or("");
            let wg = wireguard::parse_wireguard(raw).map_err(SpecError::WireGuard)?;
            files.insert("proxy_host".to_owned(), wg.endpoint_host.clone());
            files.insert("proxy_ip".to_owned(), resolved_ip.unwrap_or("").to_owned());
            files.insert("proxy_port".to_owned(), wg.endpoint_port.to_string());
            files.insert("wg_conf".to_owned(), wg.setconf());
            files.insert("wg_peer_pub".to_owned(), wg.peer_public_key);
            files.insert("wg_address".to_owned(), wg.address);
            files.insert("wg_mtu".to_owned(), wg.mtu.to_string());
            files.insert("wg_dns".to_owned(), wg.dns);
        }
        "socks5" | "http" => {
            let host = proxy
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let port = proxy_port(proxy);
            if host.is_empty() || !(1..=65535).contains(&port) {
                return Err(SpecError::ProxyMissingHostOrPort);
            }
            let username = proxy.get("username").and_then(Value::as_str).unwrap_or("");
            let password = proxy.get("password").and_then(Value::as_str).unwrap_or("");
            files.insert("proxy_host".to_owned(), host.to_owned());
            files.insert("proxy_ip".to_owned(), resolved_ip.unwrap_or("").to_owned());
            files.insert("proxy_port".to_owned(), port.to_string());
            files.insert(
                "proxy_scheme".to_owned(),
                if kind == "socks5" { "socks5" } else { "http" }.to_owned(),
            );
            files.insert("proxy_auth".to_owned(), proxy_auth(username, password));
        }
        _ => unreachable!(),
    }

    Ok(with_digest(&files))
}

/// Parameters for building a sidecar Docker `/containers/create` JSON body.
#[derive(Debug, Clone)]
pub struct SidecarSpec<'a> {
    pub image: &'a str,
    pub slug: &'a str,
    pub proxy_id: Option<i64>,
    pub network: Option<&'a str>,
    pub dns: Option<&'a [String]>,
    pub hostname: &'a str,
    pub tunnel_for: Option<&'a str>,
    pub gate_tag: Option<&'a str>,
    pub gate_of: Option<&'a str>,
    pub isolated_inner: bool,
}

/// Build the Docker Engine API `/containers/create` JSON body for a tunnel or gate sidecar.
/// No secret value ever appears here.
pub fn sidecar_create_body(spec: &SidecarSpec<'_>) -> Value {
    let mut labels = Map::new();
    labels.insert(LABEL_MANAGED.to_owned(), json!("true"));
    labels.insert(LABEL_ROLE.to_owned(), json!(ROLE_TUNNEL));
    labels.insert(LABEL_SERVICE.to_owned(), json!(spec.slug));
    labels.insert(LABEL_DEPLOYED_BY.to_owned(), json!("worker"));
    if let Some(pid) = spec.proxy_id {
        labels.insert(LABEL_PROXY.to_owned(), json!(pid.to_string()));
    }
    if let Some(tf) = spec.tunnel_for.filter(|s| !s.is_empty()) {
        labels.insert(LABEL_TUNNEL_FOR.to_owned(), json!(tf));
    }
    if let Some(tag) = spec.gate_tag.filter(|s| !s.is_empty()) {
        labels.insert(LABEL_GATE.to_owned(), json!(tag));
    }
    if let Some(tag) = spec.gate_of.filter(|s| !s.is_empty()) {
        labels.insert(LABEL_GATE_OF.to_owned(), json!(tag));
    }

    let mut sysctls = Map::new();
    sysctls.insert("net.ipv6.conf.all.disable_ipv6".to_owned(), json!("1"));
    sysctls.insert("net.ipv6.conf.default.disable_ipv6".to_owned(), json!("1"));
    sysctls.insert("net.ipv4.conf.all.route_localnet".to_owned(), json!("1"));
    if spec.gate_of.is_some() {
        sysctls.insert("net.ipv4.ip_forward".to_owned(), json!("1"));
    }

    let devices: Value = if spec.isolated_inner {
        json!([])
    } else {
        json!([{
            "PathOnHost": "/dev/net/tun",
            "PathInContainer": "/dev/net/tun",
            "CgroupPermissions": "rwm",
        }])
    };

    let mut host_config = Map::new();
    host_config.insert("CapDrop".to_owned(), json!(["ALL"]));
    host_config.insert("CapAdd".to_owned(), json!(["NET_ADMIN"]));
    host_config.insert("Devices".to_owned(), devices);
    host_config.insert("Privileged".to_owned(), json!(false));
    host_config.insert("SecurityOpt".to_owned(), json!(["no-new-privileges:true"]));
    host_config.insert("PidsLimit".to_owned(), json!(64));
    host_config.insert("ReadonlyRootfs".to_owned(), json!(true));
    host_config.insert("Tmpfs".to_owned(), json!({"/run": "size=8m,mode=0755"}));
    host_config.insert(
        "Mounts".to_owned(),
        json!([{"Target": SECRET_DIR, "Type": "volume"}]),
    );
    host_config.insert("Init".to_owned(), json!(true));
    host_config.insert("Sysctls".to_owned(), Value::Object(sysctls));
    host_config.insert("RestartPolicy".to_owned(), json!({"Name": "no"}));
    host_config.insert(
        "LogConfig".to_owned(),
        json!({
            "Type": "json-file",
            "Config": {"max-size": "1m", "max-file": "2"},
        }),
    );
    if let Some(net) = spec.network.filter(|s| !s.is_empty()) {
        host_config.insert("NetworkMode".to_owned(), json!(net));
    }
    if let Some(dns) = spec.dns.filter(|d| !d.is_empty()) {
        host_config.insert("Dns".to_owned(), json!(dns));
    }

    json!({
        "Image": spec.image,
        "Hostname": spec.hostname,
        "Labels": labels,
        "HostConfig": host_config,
    })
}

/// Return `value` normalized if it is a usable public egress IP (`app/egress.py:public_ip`).
pub fn public_ip(value: Option<&str>) -> Option<String> {
    let text = value?.trim();
    if text.is_empty() {
        return None;
    }
    let addr: IpAddr = text.parse().ok()?;
    let unwrapped = unwrap_v4(addr);
    if is_translation_prefix(unwrapped) || !is_global_unicast(unwrapped) {
        return None;
    }
    Some(unwrapped.to_string())
}

fn unwrap_v4(addr: IpAddr) -> IpAddr {
    match addr {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return IpAddr::V4(mapped);
            }
            let bits = u128::from(v6);
            if (bits >> 32) == 0 && bits > 1 {
                return IpAddr::V4(Ipv4Addr::from((bits & 0xFFFF_FFFF) as u32));
            }
            IpAddr::V6(v6)
        }
    }
}

fn is_translation_prefix(addr: IpAddr) -> bool {
    let IpAddr::V6(v6) = addr else {
        return false;
    };
    let seg = v6.segments();
    // 64:ff9b::/96
    (seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 && seg[5] == 0)
        // 64:ff9b:1::/48
        || (seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001)
        // 2002::/16 (6to4)
        || seg[0] == 0x2002
        // fec0::/10 (deprecated site-local)
        || (seg[0] & 0xffc0) == 0xfec0
}

fn is_global_unicast(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => {
            let [a, b, c, d] = v4.octets();
            if v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
            {
                return false;
            }
            // 0.0.0.0/8
            if a == 0 {
                return false;
            }
            // 100.64.0.0/10 (CGNAT / Tailscale)
            if a == 100 && (64..=127).contains(&b) {
                return false;
            }
            // 192.0.0.0/24 (IETF protocol assignments; 192.0.0.9 and 192.0.0.10 are global in 3.x)
            if a == 192 && b == 0 && c == 0 && d != 9 && d != 10 {
                return false;
            }
            // 198.18.0.0/15 (benchmarking)
            if a == 198 && (b == 18 || b == 19) {
                return false;
            }
            // 240.0.0.0/4 (reserved)
            if a >= 240 {
                return false;
            }
            true
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            if v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
                || (seg[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation 2001:db8::/32
                || (seg[0] == 0x3fff && (seg[1] & 0xf000) == 0) // documentation 3fff::/20 (RFC 9637)
                || (seg[0] == 0x2001 && seg[1] == 0x0040) // 2001:40::/32 (non-global in Python ipaddress)
                || (seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0) // discard 100::/64
                || (seg[0] == 0x2001
                    && seg[1] < 0x0020
                    && !(seg[1] == 0x0001
                        && seg[2] == 0
                        && seg[3] == 0
                        && seg[4] == 0
                        && seg[5] == 0
                        && seg[6] == 0
                        && (seg[7] == 1 || seg[7] == 2))
                    && !(seg[1] == 0x0002 && seg[2] == 0)
                    && seg[1] != 0x0003
                    && !(seg[1] == 0x0004 && seg[2] == 0x0112))
            {
                return false;
            }
            // 2001:2::/48 benchmarking
            if seg[0] == 0x2001 && seg[1] == 0x0002 && seg[2] == 0 {
                return false;
            }
            // 2001::/32 Teredo (not global in Python's ipaddress)
            if seg[0] == 0x2001 && seg[1] == 0 {
                return false;
            }
            let _ = Ipv6Addr::LOCALHOST;
            true
        }
    }
}

/// Check if a string is a valid IPv4 or IPv6 address (`proxy_tunnel._is_ip`).
pub fn is_ip(value: Option<&str>) -> bool {
    value.is_some_and(|s| s.parse::<IpAddr>().is_ok())
}
