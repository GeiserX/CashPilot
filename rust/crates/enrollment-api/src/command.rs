//! Port of `app/enrollment.py`: one-time enrollment tokens and the Add-a-box command.

use std::{
    fmt,
    net::{IpAddr, Ipv4Addr},
};

use base64::Engine as _;
use sha2::{Digest, Sha256};

use crate::cleartext::{bearer_allowed, cleartext_allowed};

/// Every enrollment token starts with this prefix so the heartbeat can distinguish it from a key.
pub const TOKEN_PREFIX: &str = "cpe_";
/// Fixed port the worker image listens on.
pub const WORKER_PORT: u16 = 8081;
/// Where the bootstrap command downloads `docker-compose.worker.yml` from.
pub const RAW_BASE: &str = "https://raw.githubusercontent.com/GeiserX/CashPilot";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InvalidField {
    pub field: &'static str,
}

impl InvalidField {
    pub const fn new(field: &'static str) -> Self {
        Self { field }
    }
}

impl fmt::Display for InvalidField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.field)
    }
}

impl std::error::Error for InvalidField {}

/// Generate a new one-time enrollment token (`cpe_<32 random bytes urlsafe base64>`).
pub fn new_token() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    Ok(format!("{TOKEN_PREFIX}{encoded}"))
}

/// SHA-256 hex digest stored in `enrollment_tokens.token_hash`.
pub fn token_hash(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn looks_like_token(bearer: &str) -> bool {
    bearer.starts_with(TOKEN_PREFIX) && bearer.len() > TOKEN_PREFIX.len()
}

/// Match `uuid4().hex`: exactly 32 lowercase ASCII hex characters.
pub fn client_id_ok(cid: &str) -> bool {
    cid.len() == 32 && cid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn check_name(raw: &str) -> Result<String, InvalidField> {
    let name = raw.trim();
    if !(1..=64).contains(&name.len())
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(InvalidField::new("name"));
    }
    Ok(name.to_owned())
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    host.split('.').all(|label| {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    })
}

fn is_numeric_label(label: &str) -> bool {
    if let Some(hex_part) = label.strip_prefix("0x") {
        return hex_part
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    }
    !label.is_empty() && label.bytes().all(|b| b.is_ascii_digit())
}

fn is_loopback(raw_host: &str) -> bool {
    let host = raw_host.to_ascii_lowercase();
    let host = host.strip_prefix('[').unwrap_or(&host);
    let host = host.strip_suffix(']').unwrap_or(host);
    let host = host.trim_end_matches('.');
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        let ip = match ip {
            IpAddr::V6(v6) => v6
                .to_ipv4_mapped()
                .map(IpAddr::V4)
                .unwrap_or(IpAddr::V6(v6)),
            IpAddr::V4(v4) => IpAddr::V4(v4),
        };
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified() || v4.octets()[0] == 0,
            IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
        };
    }
    let last = host.rsplit('.').next().unwrap_or("");
    is_numeric_label(last)
}

/// Validate the dashboard URL as `scheme://host[:port]` (no path, query, fragment, userinfo, or loopback).
/// Uses literal `urlsplit`-style parsing so non-canonical hosts (`10.1`, `0xa.0.0.1`,
/// `evil。com`, `http:10.0.0.5`, trailing `/.`) are refused rather than rewritten, and
/// explicit default ports like `:80` are preserved verbatim as in Python 3.x.
pub fn check_ui_url(raw: &str) -> Result<String, InvalidField> {
    let trimmed = raw.trim().trim_end_matches('/');
    // Printable non-whitespace ASCII only (matches Python 3.x isprintable + ASCII host rule,
    // refusing control chars, format chars like U+200B, and non-ASCII hosts like bücher.de).
    if trimmed.is_empty()
        || !trimmed.bytes().all(|b| (0x21..=0x7e).contains(&b))
        || trimmed
            .bytes()
            .any(|b| matches!(b, b'\'' | b'"' | b'`' | b'$' | b'\\' | b'%' | b'?' | b'#'))
    {
        return Err(InvalidField::new("ui_url"));
    }
    let parts =
        crate::cleartext::split_http_url(trimmed).ok_or_else(|| InvalidField::new("ui_url"))?;
    if parts.has_userinfo || !parts.rest.is_empty() {
        return Err(InvalidField::new("ui_url"));
    }
    let host_lower = parts.host.to_ascii_lowercase();
    if host_lower.is_empty()
        || !bearer_allowed(trimmed)
        || is_loopback(&host_lower)
        || !(is_valid_hostname(&host_lower) || host_lower.parse::<IpAddr>().is_ok())
    {
        return Err(InvalidField::new("ui_url"));
    }
    if parts.port == Some(0) {
        return Err(InvalidField::new("ui_url"));
    }
    let netloc = if host_lower.contains(':') {
        format!("[{host_lower}]")
    } else {
        host_lower
    };
    Ok(match parts.port {
        Some(p) => format!("{}://{netloc}:{p}", parts.scheme),
        None => format!("{}://{netloc}", parts.scheme),
    })
}

/// Validate the new server's own private IPv4 bind address (10/8, 172.16/12, 192.168/16, 100.64/10).
pub fn check_bind_ip(raw: &str) -> Result<String, InvalidField> {
    let ip: Ipv4Addr = raw
        .trim()
        .parse()
        .map_err(|_| InvalidField::new("address"))?;
    if ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_link_local()
        || ip.octets()[0] >= 240
    {
        return Err(InvalidField::new("address"));
    }
    let text = ip.to_string();
    if !cleartext_allowed(&text) {
        return Err(InvalidField::new("address"));
    }
    Ok(text)
}

/// Validate the host the dashboard uses to reach the worker: `bind_ip` or a private hostname.
pub fn check_worker_host(raw: &str, bind_ip: &str) -> Result<String, InvalidField> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(bind_ip.to_owned());
    }
    let host = trimmed.strip_suffix('.').unwrap_or(trimmed);
    if !is_valid_hostname(host)
        || host.parse::<IpAddr>().is_ok()
        || is_loopback(host)
        || !cleartext_allowed(host)
    {
        return Err(InvalidField::new("hostname"));
    }
    Ok(host.to_owned())
}

/// Git ref whose `docker-compose.worker.yml` matches this dashboard (`vX.Y.Z` or `main`).
pub fn compose_ref(running: Option<&str>) -> String {
    let value = running.unwrap_or("").trim();
    let stripped = value.strip_prefix('v').unwrap_or(value);
    // `app/version.py:release_tuple`: one or more dotted parts, each 1-9 ASCII digits.
    let is_release = stripped
        .split('.')
        .all(|part| (1..=9).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()));
    if is_release {
        format!("v{stripped}")
    } else {
        "main".to_owned()
    }
}

pub struct CommandSpec<'a> {
    pub token: &'a str,
    pub name: &'a str,
    pub ui_url: &'a str,
    pub bind_ip: &'a str,
    pub worker_host: &'a str,
    pub managed: bool,
    pub git_ref: &'a str,
}

/// Build the shell block the owner pastes on the new server (byte-compatible with `app/enrollment.py`).
///
/// Precondition: the caller has already validated every value this function does not check
/// itself. `ui_url` must come from [`check_ui_url`], `bind_ip` from [`check_bind_ip`],
/// `worker_host` from [`check_worker_host`] and `name` from [`check_name`], because
/// each is written verbatim into the shell block. Only `token` and `git_ref` are checked here.
pub fn build_command(spec: &CommandSpec<'_>) -> Result<String, InvalidField> {
    if !looks_like_token(spec.token)
        || !spec
            .token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(InvalidField::new("token"));
    }
    let valid_ref = spec.git_ref == "main"
        || spec.git_ref.strip_prefix('v').is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .split('.')
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        });
    if !valid_ref {
        return Err(InvalidField::new("ref"));
    }

    let env = [
        format!("CASHPILOT_UI_URL={}", spec.ui_url),
        format!("CASHPILOT_ENROLL_TOKEN={}", spec.token),
        format!("CASHPILOT_WORKER_NAME={}", spec.name),
        format!(
            "CASHPILOT_WORKER_URL=http://{}:{WORKER_PORT}",
            spec.worker_host
        ),
        format!("CASHPILOT_WORKER_BIND_ADDR={}", spec.bind_ip),
    ];

    let mut lines: Vec<String> = vec![
        "(".into(),
        "set -e".into(),
        "if docker container inspect cashpilot-worker >/dev/null 2>&1; then".into(),
        "  echo 'CashPilotClub: a worker already runs on this server.' >&2; exit 1".into(),
        "fi".into(),
    ];

    if spec.managed {
        lines.push(r#"case "$PWD" in *[!A-Za-z0-9/._-]*)"#.into());
        lines.push(
            "  echo 'CashPilotClub: run this in a folder whose path has only letters, digits and / . _ -' >&2; exit 1;;"
                .into(),
        );
        lines.push("esac".into());
    }

    lines.push("tmp=$(mktemp)".into());
    lines.push(format!(
        r#"curl -fsSL -o "$tmp" {RAW_BASE}/{}/docker-compose.worker.yml || {{ rm -f "$tmp"; exit 1; }}"#,
        spec.git_ref
    ));
    lines.push(r#"mkdir cashpilot-worker || { rm -f "$tmp"; exit 1; }"#.into());
    lines.push("cd cashpilot-worker".into());
    lines.push(r#"mv "$tmp" docker-compose.worker.yml"#.into());
    lines.push("umask 077".into());
    lines.push("cat > .env <<'EOF'".into());
    lines.extend(env);
    lines.push("EOF".into());
    // A new server keeps earner passwords out of `docker inspect` (docs/earner-secrets.md), as the
    // README's installer does. One that already has earners keeps the mode they were made with.
    lines
        .push(r#"if [ -z "$(docker ps -aq --filter label=cashpilot.managed=true)" ]; then"#.into());
    lines.push("  echo 'CASHPILOT_EARNER_SECRETS=file' >> .env".into());
    lines.push("fi".into());
    if spec.managed {
        lines.push(r#"printf 'CASHPILOT_COMPOSE_DIR=%s\n' "$PWD" >> .env"#.into());
    }
    lines.push("docker compose -f docker-compose.worker.yml up -d".into());
    lines.push(")".into());

    Ok(format!("{}\n", lines.join("\n")))
}
