//! Shared LAN miner snapshot sanitization matching 3.x `app/miner_read.py`.

use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::LazyLock,
};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value, json};

pub const MAX_DEVICES: usize = 64;

/// Letters, marks, numbers, punctuation, symbols, and ASCII space (matching
/// `crates/desktop-fleet/src/miners.rs` `PRINTABLE_RE`).
static PRINTABLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{M}\p{N}\p{P}\p{S} ]*$").expect("printable"));

const FIGURES: &[(&str, f64, f64)] = &[
    ("hashrate_ghs", 0.0, 1e6),
    ("hashrate_avg_ghs", 0.0, 1e6),
    ("watts", 0.0, 20_000.0),
    ("temp_c", -40.0, 150.0),
    ("vr_temp_c", -40.0, 150.0),
    ("best_diff", 0.0, 1e21),
    ("best_session_diff", 0.0, 1e21),
];

const KNOWN_ERRORS: &[&str] = &[
    "unreachable",
    "timed out",
    "refused (401)",
    "not JSON",
    "too large",
    "address not allowed",
    "no figures",
];

fn is_lan_v4(addr: Ipv4Addr) -> bool {
    let [a, b, _, _] = addr.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

fn is_lan_v6(addr: Ipv6Addr) -> bool {
    const AWS_META_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
    addr != AWS_META_V6 && (addr.segments()[0] & 0xfe00) == 0xfc00
}

fn valid_dns_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    (1..=63).contains(&bytes.len())
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

fn valid_scheme(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'+' | b'-' | b'.'))
}

struct ParsedEndpoint {
    scheme: String,
    host: String,
    ip: Option<IpAddr>,
    port: Option<u16>,
    has_tail: bool,
}

fn parse_endpoint(raw: &str) -> Option<ParsedEndpoint> {
    if !raw.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return None;
    }
    let (scheme_raw, rest) = raw.split_once("://")?;
    if !valid_scheme(scheme_raw) {
        return None;
    }
    let split_at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..split_at];
    let has_tail = split_at < rest.len();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }

    let (host_raw, port_raw, bracketed) = if let Some(after_open) = authority.strip_prefix('[') {
        let end = after_open.find(']')?;
        let host = &after_open[..end];
        let after = &after_open[end + 1..];
        let port = if after.is_empty() {
            None
        } else {
            Some(after.strip_prefix(':')?)
        };
        (host, port, true)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        (host, Some(port), false)
    } else {
        (authority, None, false)
    };

    let port = match port_raw {
        None => None,
        Some(p) if (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()) => {
            let parsed = p.parse::<u16>().ok()?;
            if parsed == 0 {
                return None;
            }
            Some(parsed)
        }
        Some(_) => return None,
    };

    let (host, ip) = if bracketed {
        if host_raw.is_empty()
            || !host_raw
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return None;
        }
        let v6 = host_raw.parse::<Ipv6Addr>().ok()?;
        (host_raw.to_ascii_lowercase(), Some(IpAddr::V6(v6)))
    } else {
        if host_raw.is_empty()
            || !host_raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return None;
        }
        if let Ok(v4) = host_raw.parse::<Ipv4Addr>() {
            (v4.to_string(), Some(IpAddr::V4(v4)))
        } else {
            let lower = host_raw.to_ascii_lowercase();
            let dns_name = lower.strip_suffix('.').unwrap_or(&lower);
            if dns_name.is_empty()
                || dns_name.len() > 253
                || !dns_name.split('.').all(valid_dns_label)
            {
                return None;
            }
            (lower, None)
        }
    };

    Some(ParsedEndpoint {
        scheme: scheme_raw.to_ascii_lowercase(),
        host,
        ip,
        port,
        has_tail,
    })
}

fn format_netloc(host: &str, port: Option<u16>) -> String {
    let authority = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    match port {
        Some(p) => format!("{authority}:{p}"),
        None => authority,
    }
}

/// Port of `app/miner_read.py:_target`: accepts `axeos://host[:port]` and
/// `cgminer://host[:port]` for LAN IPs or DNS hostnames, rejecting credentials,
/// paths, queries, fragments, non-LAN IPs, and AWS IPv6 metadata.
pub fn sanitize_miner_target(raw: &str) -> Option<(&'static str, String)> {
    if raw.len() > 200 {
        return None;
    }
    let parsed = parse_endpoint(raw)?;
    if parsed.has_tail {
        return None;
    }
    let protocol = match parsed.scheme.as_str() {
        "axeos" => "axeos",
        "cgminer" => "cgminer",
        _ => return None,
    };

    let canonical_host = match parsed.ip {
        Some(IpAddr::V4(v4)) => {
            if !is_lan_v4(v4) {
                return None;
            }
            v4.to_string()
        }
        Some(IpAddr::V6(v6)) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                if !is_lan_v4(v4) {
                    return None;
                }
                v4.to_string()
            } else {
                if !is_lan_v6(v6) {
                    return None;
                }
                v6.to_string()
            }
        }
        None => parsed.host,
    };

    let url = format!(
        "{protocol}://{}",
        format_netloc(&canonical_host, parsed.port)
    );
    Some((protocol, url))
}

fn sanitize_pool_url(value: Option<&Value>) -> Option<String> {
    let raw = value?.as_str()?;
    if raw.is_empty() || raw.len() > 200 {
        return None;
    }
    let with_scheme = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("stratum+tcp://{raw}")
    };
    let parsed = parse_endpoint(&with_scheme)?;
    let port = parsed.port?;
    let result = format!(
        "{}://{}",
        parsed.scheme,
        format_netloc(&parsed.host, Some(port))
    );
    (result.len() <= 200).then_some(result)
}

fn sanitize_number(value: Option<&Value>, min: f64, max: f64) -> Option<f64> {
    let n = value?.as_f64()?;
    (n.is_finite() && (min..=max).contains(&n)).then_some(n)
}

fn sanitize_text(value: Option<&Value>, limit: usize) -> Option<String> {
    let raw = value?.as_str()?;
    let truncated: String = raw.chars().take(limit).collect();
    let trimmed = truncated.trim();
    PRINTABLE_RE.is_match(trimmed).then(|| trimmed.to_owned())
}

fn sanitize_timestamp(value: Option<&Value>) -> Option<String> {
    let raw = value?.as_str()?;
    if raw.len() > 40 {
        return None;
    }
    let parsed = DateTime::parse_from_rfc3339(raw).ok().or_else(|| {
        let bytes = raw.as_bytes();
        if bytes.len() > 10 && bytes[10] == b' ' {
            let mut normalized = raw.to_owned();
            normalized.replace_range(10..11, "T");
            DateTime::parse_from_rfc3339(&normalized).ok()
        } else {
            None
        }
    })?;
    let utc = parsed.with_timezone(&Utc);
    let whole = utc.format("%Y-%m-%dT%H:%M:%S");
    Some(match utc.timestamp_subsec_micros() {
        0 => format!("{whole}+00:00"),
        micros => format!("{whole}.{micros:06}+00:00"),
    })
}

fn valid_http_error(error: &str) -> bool {
    let Some(code) = error.strip_prefix("HTTP ") else {
        return false;
    };
    let bytes = code.as_bytes();
    bytes.len() == 3
        && (b'1'..=b'5').contains(&bytes[0])
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
}

/// Port of `app/miner_read.py:sanitize_row`.
pub fn sanitize_row(row: &Value) -> Option<Value> {
    let map = row.as_object()?;
    let target_raw = map.get("target")?.as_str()?;
    let raw_ok = map.get("ok")?.as_bool()?;
    let (protocol, target_url) = sanitize_miner_target(target_raw)?;
    let read_at = sanitize_timestamp(map.get("read_at"))?;
    if map.get("protocol").and_then(Value::as_str) != Some(protocol) {
        return None;
    }

    let mut figures: Vec<(&str, Option<f64>)> = Vec::with_capacity(FIGURES.len());
    let mut any_figure = false;
    for &(key, min, max) in FIGURES {
        let val = sanitize_number(map.get(key), min, max);
        any_figure |= val.is_some();
        figures.push((key, val));
    }

    let ok = raw_ok && any_figure;
    let error = if ok {
        None
    } else if raw_ok {
        Some("no figures")
    } else {
        match map.get("error").and_then(Value::as_str) {
            Some(e) if KNOWN_ERRORS.contains(&e) || valid_http_error(e) => Some(e),
            _ => Some("unreachable"),
        }
    };

    let uptime_s = if ok {
        map.get("uptime_s")
            .and_then(Value::as_u64)
            .filter(|&u| u <= 1_000_000_000)
    } else {
        None
    };

    let mut out = Map::new();
    out.insert("target".to_owned(), json!(target_url));
    out.insert("protocol".to_owned(), json!(protocol));
    out.insert("ok".to_owned(), json!(ok));
    out.insert("error".to_owned(), json!(error));
    out.insert("read_at".to_owned(), json!(read_at));
    for (key, val) in figures {
        out.insert(key.to_owned(), if ok { json!(val) } else { Value::Null });
    }
    out.insert("uptime_s".to_owned(), json!(uptime_s));
    out.insert(
        "model".to_owned(),
        if ok {
            json!(sanitize_text(map.get("model"), 64))
        } else {
            Value::Null
        },
    );
    out.insert(
        "firmware".to_owned(),
        if ok {
            json!(sanitize_text(map.get("firmware"), 64))
        } else {
            Value::Null
        },
    );
    out.insert(
        "pool_url".to_owned(),
        if ok {
            json!(sanitize_pool_url(map.get("pool_url")))
        } else {
            Value::Null
        },
    );
    out.insert(
        "pool_user".to_owned(),
        if ok {
            json!(sanitize_text(map.get("pool_user"), 128))
        } else {
            Value::Null
        },
    );
    Some(Value::Object(out))
}

/// Port of `app/miner_read.py:sanitize_snapshot`.
pub fn sanitize_snapshot(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    let mut seen = HashSet::new();
    let mut devices = Vec::new();
    if let Some(items) = map.get("devices").and_then(Value::as_array) {
        for item in items.iter().take(MAX_DEVICES) {
            if let Some(row) = sanitize_row(item)
                && let Some(target) = row.get("target").and_then(Value::as_str)
                && seen.insert(target.to_owned())
            {
                devices.push(row);
            }
        }
    }
    let errors: Vec<Value> = map
        .get("errors")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(MAX_DEVICES)
                .filter_map(|item| sanitize_text(Some(item), 200))
                .filter(|s| !s.is_empty())
                .map(Value::String)
                .collect()
        })
        .unwrap_or_default();
    Some(json!({
        "read_at": sanitize_timestamp(map.get("read_at")),
        "errors": errors,
        "devices": devices,
    }))
}

/// Port of `app/main.py:_public_worker_miners`: sanitize `system_info.miners`
/// on read (cleaning legacy rows too) and hide `pool_user` for non-owners.
pub fn public_worker_miners(system_info: &mut Value, show_pool_user: bool) {
    let Some(si) = system_info.as_object_mut() else {
        return;
    };
    let Some(raw) = si.get("miners") else {
        return;
    };
    let mut snapshot = sanitize_snapshot(raw);
    if let Some(ref mut snap) = snapshot
        && !show_pool_user
        && let Some(devices) = snap.get_mut("devices").and_then(Value::as_array_mut)
    {
        for dev in devices {
            if let Some(obj) = dev.as_object_mut() {
                obj.insert("pool_user".to_owned(), Value::Null);
            }
        }
    }
    si.insert("miners".to_owned(), snapshot.unwrap_or(Value::Null));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_miner_target_refuses_public_ipv4_inside_mapped_ipv6() {
        assert_eq!(sanitize_miner_target("axeos://[::ffff:8.8.8.8]"), None);
        assert_eq!(
            sanitize_miner_target("cgminer://[::ffff:1.1.1.1]:4028"),
            None
        );
        assert_eq!(
            sanitize_miner_target("axeos://[::ffff:192.168.1.5]"),
            Some(("axeos", "axeos://192.168.1.5".to_owned()))
        );
    }

    #[test]
    fn sanitize_snapshot_drops_credentials_extra_fields_and_non_objects() {
        assert_eq!(sanitize_snapshot(&json!("bad")), None);
        assert_eq!(
            sanitize_snapshot(&json!({})),
            Some(json!({ "read_at": null, "errors": [], "devices": [] }))
        );
        let snap = sanitize_snapshot(&json!({
            "read_at": "2026-01-30T23:59:00Z",
            "errors": ["ok err", "   ", "ctrl\x07err"],
            "extra": 123,
            "devices": [
                {
                    "target": "axeos://user:pass@192.168.1.8",
                    "protocol": "axeos",
                    "ok": true,
                    "watts": 10.0,
                    "read_at": "2026-01-30T23:59:00Z"
                },
                {
                    "target": "axeos://192.168.1.5",
                    "protocol": "axeos",
                    "ok": true,
                    "watts": 15.0,
                    "pool_url": "mine.ocean.xyz:3334",
                    "pool_user": "wallet.worker",
                    "read_at": "2026-01-30T23:59:00Z",
                    "unknown_field": "drop"
                }
            ]
        }))
        .unwrap();
        assert_eq!(snap["errors"], json!(["ok err"]));
        assert!(snap.get("extra").is_none());
        let devs = snap["devices"].as_array().unwrap();
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0]["target"], "axeos://192.168.1.5");
        assert_eq!(devs[0]["pool_url"], "stratum+tcp://mine.ocean.xyz:3334");
        assert_eq!(devs[0]["pool_user"], "wallet.worker");
        assert!(devs[0].get("unknown_field").is_none());
    }

    #[test]
    fn sanitize_text_rejects_unprintable_unicode_characters() {
        for bad in [
            "rtl\u{202E}override",
            "zero\u{200B}width",
            "nbsp\u{00A0}space",
            "line\u{2028}sep",
            "pua\u{E000}char",
        ] {
            let snap = sanitize_snapshot(&json!({
                "errors": [bad],
                "devices": [{
                    "target": "axeos://192.168.1.5",
                    "protocol": "axeos",
                    "ok": true,
                    "watts": 15,
                    "model": bad,
                    "read_at": "2026-01-30T23:59:00Z"
                }]
            }))
            .unwrap();
            assert_eq!(snap["errors"], json!([]), "error `{bad:?}` must be dropped");
            assert!(
                snap["devices"][0]["model"].is_null(),
                "model `{bad:?}` must be dropped"
            );
        }
    }

    #[test]
    fn sanitize_snapshot_keeps_whole_number_figures_and_enforces_64_row_limit() {
        let mut devices = Vec::new();
        let mut errors = Vec::new();
        for i in 1..=65 {
            devices.push(json!({
                "target": format!("axeos://192.168.1.{i}"),
                "protocol": "axeos",
                "ok": true,
                "watts": 15,
                "hashrate_ghs": 500,
                "temp_c": 60,
                "read_at": "2026-01-30T23:59:00Z"
            }));
            errors.push(json!(format!("err-{i}")));
        }
        let snap = sanitize_snapshot(&json!({
            "read_at": "2026-01-30T23:59:00Z",
            "errors": errors,
            "devices": devices
        }))
        .unwrap();
        let kept_devices = snap["devices"].as_array().unwrap();
        let kept_errors = snap["errors"].as_array().unwrap();
        assert_eq!(kept_devices.len(), 64, "devices must be capped at 64");
        assert_eq!(kept_errors.len(), 64, "errors must be capped at 64");
        assert_eq!(kept_devices[0]["ok"], true);
        assert_eq!(kept_devices[0]["watts"], 15.0);
        assert_eq!(kept_devices[0]["hashrate_ghs"], 500.0);
        assert_eq!(kept_devices[0]["temp_c"], 60.0);
        assert_eq!(kept_devices[63]["target"], "axeos://192.168.1.64");
    }
}
