//! Port of `app/cleartext.py`: whether a bearer key may travel over plain HTTP.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

const PRIVATE_SUFFIXES: &[&str] = &[".local", ".lan", ".home.arpa", ".internal", ".ts.net"];

fn is_numeric_label(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    if let Some(hex_part) = s.strip_prefix("0x") {
        return hex_part
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    }
    s.bytes().all(|b| b.is_ascii_digit())
}

fn ipv4_cleartext_allowed(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    // 127.0.0.0/8, 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16, 100.64.0.0/10
    octets[0] == 127
        || octets[0] == 10
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 168)
        || (octets[0] == 169 && octets[1] == 254)
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
}

fn ipv6_cleartext_allowed(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return ipv4_cleartext_allowed(v4);
    }
    let segs = ip.segments();
    // ::1/128, fc00::/7, fe80::/10
    ip.is_loopback() || (segs[0] & 0xfe00) == 0xfc00 || (segs[0] & 0xffc0) == 0xfe80
}

/// Whether plain HTTP may go to `host` (a hostname or IP, with or without brackets).
pub fn cleartext_allowed(raw_host: &str) -> bool {
    let host = raw_host.to_ascii_lowercase();
    let host = host.strip_prefix('[').unwrap_or(&host);
    let host = host.strip_suffix(']').unwrap_or(host);
    let host = host.trim_end_matches('.');
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b':' | b'-'))
    {
        return false;
    }
    if host == "localhost" {
        return true;
    }
    if let Ok(addr) = host.parse::<IpAddr>() {
        return match addr {
            IpAddr::V4(v4) => ipv4_cleartext_allowed(v4),
            IpAddr::V6(v6) => ipv6_cleartext_allowed(v6),
        };
    }
    if host.contains('.') {
        return PRIVATE_SUFFIXES
            .iter()
            .any(|suffix| host.ends_with(suffix) && host.len() > suffix.len());
    }
    !host.contains(':') && !is_numeric_label(host)
}

/// Literal `urlsplit`-style parts of an `http://` or `https://` URL.
/// Unlike `url::Url`, this never normalises or rewrites hosts (no IDNA, no percent-decoding,
/// no shorthand/hex IPv4 expansion, no dropping `:80`/`:443`).
#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct SplitHttpUrl<'a> {
    pub scheme: &'static str,
    pub host: &'a str,
    pub port: Option<u16>,
    pub has_userinfo: bool,
    pub rest: &'a str,
}

/// `raw` without its case-insensitive ASCII `prefix`, never slicing inside a multi-byte char.
fn strip_prefix_ignore_ascii_case<'a>(raw: &'a str, prefix: &str) -> Option<&'a str> {
    let head = raw.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &raw[prefix.len()..])
}

pub(crate) fn split_http_url(raw: &str) -> Option<SplitHttpUrl<'_>> {
    let trimmed = raw.trim();
    let (scheme, after_scheme) = if let Some(rest) = trimmed.strip_prefix("http://") {
        ("http", rest)
    } else if let Some(rest) = trimmed.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "http://") {
        ("http", rest)
    } else {
        (
            "https",
            strip_prefix_ignore_ascii_case(trimmed, "https://")?,
        )
    };

    let auth_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..auth_end];
    let rest = &after_scheme[auth_end..];
    if authority.is_empty() {
        return None;
    }

    let (has_userinfo, hostport) = match authority.rsplit_once('@') {
        Some((_, hp)) => (true, hp),
        None => (false, authority),
    };
    if hostport.is_empty() {
        return None;
    }

    let (host, port_str) = if let Some(after_open) = hostport.strip_prefix('[') {
        let close = after_open.find(']')?;
        let host = &after_open[..close];
        // Brackets hold only an IPv6 literal, as `urlsplit` requires.
        if host.parse::<Ipv6Addr>().is_err() {
            return None;
        }
        let tail = &after_open[close + 1..];
        let port_str = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':')?)
        };
        (host, port_str)
    } else if let Some((h, p)) = hostport.split_once(':') {
        if p.contains(':') {
            return None;
        }
        (h, Some(p))
    } else {
        (hostport, None)
    };

    if host.is_empty() {
        return None;
    }

    let port = match port_str {
        None => None,
        Some(p) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(p.parse::<u16>().ok()?)
        }
    };

    Some(SplitHttpUrl {
        scheme,
        host,
        port,
        has_userinfo,
        rest,
    })
}

/// Whether a bearer key may be sent to `raw_url`: https anywhere, http to a private host only.
pub fn bearer_allowed(raw_url: &str) -> bool {
    let Some(parts) = split_http_url(raw_url) else {
        return false;
    };
    match parts.scheme {
        "https" => true,
        "http" => cleartext_allowed(parts.host),
        _ => false,
    }
}

/// The URL's host, safe to show (never userinfo).
pub fn host_of(raw_url: &str) -> String {
    match split_http_url(raw_url) {
        Some(parts) => parts.host.to_ascii_lowercase(),
        None => "(unparseable)".to_owned(),
    }
}
