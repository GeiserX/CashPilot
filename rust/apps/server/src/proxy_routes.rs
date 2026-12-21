//! Live `ServerStore`-backed class (c) proxy routes (3.x `app/proxies.py` + `app/proxy_import.py` + `app/main.py`).
//!
//! - `POST /api/proxies` (`app/main.py:9874`)
//! - `POST /api/proxies/import` (`app/main.py:9898`)
//! - `DELETE /api/proxies/{proxy_id}` (`app/main.py:10009`)
//! - `GET /api/proxies/{proxy_id}/copies/needs` (`app/main.py:10343`)
use std::{
    collections::{BTreeMap, BTreeSet},
    net::Ipv4Addr,
    sync::Arc,
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{
    custom_services_routes::{as_service_view, load_custom_service},
    live_routes,
};

const KINDS: &[&str] = &["socks5", "http", "tailscale", "wireguard"];
const SECRET_FIELDS: &[&str] = &["username", "password", "auth_key", "wg_config"];
const DEFAULT_THRESHOLD_PCT: i64 = 90;
const MIN_CAP_GB: f64 = 0.001;
const MAX_LINES: usize = 500;
const MAX_CHARS: usize = 100_000;
const PROXIED_ISOLATED_CAPS: &[&str] = &["NET_ADMIN", "NET_RAW"];
const PROXIED_FORBIDDEN_CAPS: &[&str] = &[
    "SYS_ADMIN",
    "SYS_PTRACE",
    "SYS_MODULE",
    "SYS_RAWIO",
    "SYS_BOOT",
    "DAC_READ_SEARCH",
    "BPF",
    "PERFMON",
    "NET_ADMIN",
    "NET_RAW",
];

#[derive(Clone)]
struct ProxyState {
    store: Arc<ServerStore>,
    fixed_now: Option<DateTime<Utc>>,
}

fn error_json(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

fn now_date_iso(fixed_now: Option<DateTime<Utc>>) -> String {
    fixed_now
        .unwrap_or_else(Utc::now)
        .format("%Y-%m-%d")
        .to_string()
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn valid_exit_node(val: &str) -> bool {
    !val.is_empty()
        && val.len() <= 253
        && val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

fn valid_login_server(val: &str) -> bool {
    let Some(rest) = val.strip_prefix("https://") else {
        return false;
    };
    if rest.contains('@') || rest.contains('?') || rest.contains('#') {
        return false;
    }
    let (hostport, path) = match rest.split_once('/') {
        Some((hp, p)) => (hp, Some(p)),
        None => (rest, None),
    };
    let (host, port) = match hostport.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (hostport, None),
    };
    if !valid_host(host) {
        return false;
    }
    if let Some(p) = port
        && (p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    if let Some(p) = path
        && !p
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'/' | b'-'))
    {
        return false;
    }
    true
}

fn text_field(obj: &Map<String, Value>, key: &str) -> String {
    match obj.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(other) => other.to_string().trim().to_owned(),
    }
}

fn parse_wireguard_endpoint(wg_config: &str) -> Result<(String, u16, Value), String> {
    let mut section = String::new();
    let mut has_private_key = false;
    let mut has_address = false;
    let mut has_public_key = false;
    let mut endpoint_host = String::new();
    let mut endpoint_port: u16 = 0;

    for raw_line in wg_config.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err("WireGuard config has a malformed line.".to_owned());
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match (section.as_str(), key.as_str()) {
            ("interface", "privatekey") if !val.is_empty() => has_private_key = true,
            ("interface", "address") if !val.is_empty() => has_address = true,
            ("peer", "publickey") if !val.is_empty() => has_public_key = true,
            ("peer", "endpoint") if !val.is_empty() => {
                let Some((h, p)) = val.rsplit_once(':') else {
                    return Err("WireGuard Endpoint must be host:port.".to_owned());
                };
                let port: u16 = p
                    .parse()
                    .map_err(|_| "WireGuard Endpoint port must be 1 to 65535.".to_owned())?;
                if port == 0 || !valid_host(h) {
                    return Err("WireGuard Endpoint host or port is invalid.".to_owned());
                }
                endpoint_host = h.to_owned();
                endpoint_port = port;
            }
            _ => {}
        }
    }
    if !has_private_key || !has_address || !has_public_key || endpoint_host.is_empty() {
        return Err(
            "WireGuard config needs PrivateKey, Address, PublicKey, and Endpoint.".to_owned(),
        );
    }
    let summary = json!({
        "endpoint": format!("{endpoint_host}:{endpoint_port}"),
    });
    Ok((endpoint_host, endpoint_port, summary))
}

fn clean_definition(body: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    let name: String = text_field(body, "name").chars().take(80).collect();
    if name.is_empty() {
        return Err("Give the proxy a name".to_owned());
    }
    let kind = text_field(body, "kind").to_ascii_lowercase();
    if !KINDS.contains(&kind.as_str()) {
        return Err("Type must be socks5, http, tailscale, or wireguard.".to_owned());
    }
    out.insert("name".to_owned(), json!(name));
    out.insert("kind".to_owned(), json!(kind));

    for &field in SECRET_FIELDS {
        let val = match body.get(field) {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        };
        out.insert(field.to_owned(), json!(val));
    }

    match kind.as_str() {
        "tailscale" => {
            let exit_node = text_field(body, "exit_node");
            let login_server = text_field(body, "login_server");
            if out
                .get("auth_key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
            {
                return Err("A Tailscale proxy needs an auth key.".to_owned());
            }
            if !valid_exit_node(&exit_node) {
                return Err("Give the exit node's Tailscale name or IP.".to_owned());
            }
            if !login_server.is_empty() && !valid_login_server(&login_server) {
                return Err("Login server must be an https:// URL.".to_owned());
            }
            out.insert("exit_node".to_owned(), json!(exit_node));
            out.insert("login_server".to_owned(), json!(login_server));
            out.insert("host".to_owned(), json!(""));
            out.insert("port".to_owned(), json!(0));
            out.insert("username".to_owned(), json!(""));
            out.insert("password".to_owned(), json!(""));
            out.insert("wg_config".to_owned(), json!(""));
        }
        "wireguard" => {
            let wg_raw = out
                .get("wg_config")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if wg_raw.is_empty() {
                return Err("A WireGuard proxy needs a configuration file.".to_owned());
            }
            let (host, port, summary) = parse_wireguard_endpoint(&wg_raw)?;
            out.insert("host".to_owned(), json!(host));
            out.insert("port".to_owned(), json!(port));
            out.insert("wg".to_owned(), summary);
            out.insert("exit_node".to_owned(), json!(""));
            out.insert("login_server".to_owned(), json!(""));
            out.insert("username".to_owned(), json!(""));
            out.insert("password".to_owned(), json!(""));
            out.insert("auth_key".to_owned(), json!(""));
        }
        _ => {
            let host = text_field(body, "host");
            let port: i64 = match body.get("port") {
                Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
                Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
                _ => 0,
            };
            if !valid_host(&host) {
                return Err("Host must be a host name or IPv4 address.".to_owned());
            }
            if !(1..=65535).contains(&port) {
                return Err("The port must be between 1 and 65535".to_owned());
            }
            out.insert("host".to_owned(), json!(host));
            out.insert("port".to_owned(), json!(port));
            out.insert("exit_node".to_owned(), json!(""));
            out.insert("login_server".to_owned(), json!(""));
            out.insert("auth_key".to_owned(), json!(""));
            out.insert("wg_config".to_owned(), json!(""));
        }
    }

    let rotating = body
        .get("rotating")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    out.insert("rotating".to_owned(), json!(rotating));

    let cap_gb = match body.get("cap_gb") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() || s.trim() == "0" => None,
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => None,
        Some(Value::Number(n)) => {
            let v = n
                .as_f64()
                .ok_or_else(|| "Traffic cap must be a number in GB, or empty.".to_owned())?;
            if !(MIN_CAP_GB..=1_000_000.0).contains(&v) {
                return Err("Traffic cap must be between 0.001 and 1000000 GB.".to_owned());
            }
            Some(v)
        }
        Some(Value::String(s)) => {
            let v: f64 = s
                .trim()
                .parse()
                .map_err(|_| "Traffic cap must be a number in GB, or empty.".to_owned())?;
            if !(MIN_CAP_GB..=1_000_000.0).contains(&v) {
                return Err("Traffic cap must be between 0.001 and 1000000 GB.".to_owned());
            }
            Some(v)
        }
        _ => return Err("Traffic cap must be a number in GB, or empty.".to_owned()),
    };
    out.insert("cap_gb".to_owned(), json!(cap_gb));

    let pct: i64 = match body.get("cap_threshold_pct") {
        None | Some(Value::Null) => DEFAULT_THRESHOLD_PCT,
        Some(Value::Number(n)) => n
            .as_i64()
            .ok_or_else(|| "Stop threshold must be a percentage.".to_owned())?,
        Some(Value::String(s)) if s.trim().is_empty() => DEFAULT_THRESHOLD_PCT,
        Some(Value::String(s)) => s
            .trim()
            .parse()
            .map_err(|_| "Stop threshold must be a percentage.".to_owned())?,
        _ => return Err("Stop threshold must be a percentage.".to_owned()),
    };
    if !(10..=100).contains(&pct) {
        return Err("Stop threshold must be between 10 and 100.".to_owned());
    }
    out.insert("cap_threshold_pct".to_owned(), json!(pct));

    let reset_day: Option<i64> = match body.get("reset_day") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() || s.trim() == "0" => None,
        Some(Value::Number(n)) if n.as_i64() == Some(0) => None,
        Some(Value::Number(n)) => {
            let d = n
                .as_i64()
                .ok_or_else(|| "Reset day must be a day of the month.".to_owned())?;
            if !(1..=28).contains(&d) {
                return Err("Reset day must be between 1 and 28.".to_owned());
            }
            Some(d)
        }
        Some(Value::String(s)) => {
            let d: i64 = s
                .trim()
                .parse()
                .map_err(|_| "Reset day must be a day of the month.".to_owned())?;
            if !(1..=28).contains(&d) {
                return Err("Reset day must be between 1 and 28.".to_owned());
            }
            Some(d)
        }
        _ => return Err("Reset day must be a day of the month.".to_owned()),
    };
    out.insert("reset_day".to_owned(), json!(reset_day));
    Ok(out)
}

fn cap_view(def: &Map<String, Value>, state: &Map<String, Value>) -> Value {
    let cap_gb = def.get("cap_gb").and_then(Value::as_f64);
    let threshold_pct = def
        .get("cap_threshold_pct")
        .and_then(Value::as_i64)
        .unwrap_or(DEFAULT_THRESHOLD_PCT);
    let reset_day = def.get("reset_day").and_then(Value::as_i64);
    let used_bytes = state.get("used_bytes").and_then(Value::as_i64).unwrap_or(0);
    json!({
        "cap_gb": cap_gb,
        "threshold_pct": threshold_pct,
        "reset_day": reset_day,
        "used_bytes": used_bytes,
        "period_start": state.get("period_start").cloned().unwrap_or(Value::Null),
        "capped_at": state.get("capped_at").cloned().unwrap_or(Value::Null),
        "cap_reason": state.get("cap_reason").cloned().unwrap_or(Value::Null),
    })
}

fn public_view(
    id: i64,
    def: &Map<String, Value>,
    state: &Map<String, Value>,
    copies: Vec<Value>,
) -> Value {
    let kind = def.get("kind").and_then(Value::as_str).unwrap_or("");
    let wg = if kind == "wireguard" {
        def.get("wg").cloned().unwrap_or_else(|| json!({}))
    } else {
        Value::Null
    };
    let mut secrets = Map::new();
    for &field in SECRET_FIELDS {
        let is_set = def
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        secrets.insert(field.to_owned(), json!(is_set));
    }
    json!({
        "id": id,
        "name": def.get("name").and_then(Value::as_str).unwrap_or(""),
        "kind": kind,
        "host": def.get("host").and_then(Value::as_str).unwrap_or(""),
        "port": def.get("port").and_then(Value::as_i64).unwrap_or(0),
        "exit_node": def.get("exit_node").and_then(Value::as_str).unwrap_or(""),
        "login_server": def.get("login_server").and_then(Value::as_str).unwrap_or(""),
        "wg": wg,
        "rotating": def.get("rotating").and_then(Value::as_bool).unwrap_or(false),
        "secrets": Value::Object(secrets),
        "cap": cap_view(def, state),
        "last_exit_ip": state.get("last_exit_ip").cloned().unwrap_or(Value::Null),
        "last_country": state.get("last_country").cloned().unwrap_or(Value::Null),
        "last_checked_at": state.get("last_checked_at").cloned().unwrap_or(Value::Null),
        "last_test": state.get("last_test").cloned().unwrap_or(Value::Null),
        "copies": copies,
    })
}

fn load_proxy(
    store: &ServerStore,
    proxy_id: i64,
) -> Option<(Map<String, Value>, Map<String, Value>)> {
    let row: Option<(String, String)> = store.with_connection(|conn| {
        conn.query_row(
            "SELECT definition_encrypted, state FROM proxies WHERE id = ?1",
            params![proxy_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .ok()
        .flatten()
    });
    let (enc, state_raw) = row?;
    let plain = store.fernet().decrypt_value(&enc).ok()?;
    let def = serde_json::from_str::<Value>(&plain)
        .ok()
        .and_then(|v| v.as_object().cloned())?;
    let state = serde_json::from_str::<Value>(&state_raw)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    Some((def, state))
}

/// Port of `app/main.py:api_create_proxy` (`POST /api/proxies`).
async fn create_proxy(
    State(state): State<ProxyState>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(val)) = body else {
        return error_json(StatusCode::BAD_REQUEST, "Send a proxy as a JSON object.");
    };
    let Some(obj) = val.as_object() else {
        return error_json(StatusCode::BAD_REQUEST, "Send a proxy as a JSON object.");
    };
    let def = match clean_definition(obj) {
        Ok(d) => d,
        Err(msg) => return error_json(StatusCode::BAD_REQUEST, &msg),
    };
    let Ok(plain) = serde_json::to_string(&Value::Object(def.clone())) else {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Serialization failed");
    };
    let Ok(enc) = state.store.fernet().encrypt_value(&plain) else {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Encryption failed");
    };
    let mut initial_state = Map::new();
    if def.get("reset_day").and_then(Value::as_i64).is_some() {
        initial_state.insert(
            "period_start".to_owned(),
            json!(now_date_iso(state.fixed_now)),
        );
        initial_state.insert("used_bytes".to_owned(), json!(0));
    }
    let state_json = Value::Object(initial_state.clone()).to_string();
    let res = state.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO proxies (definition_encrypted, state) VALUES (?1, ?2)",
            params![enc, state_json],
        )?;
        Ok::<i64, rusqlite::Error>(conn.last_insert_rowid())
    });
    let pid = match res {
        Ok(id) => id,
        Err(e) => {
            return error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Database error: {e}"),
            );
        }
    };
    (
        StatusCode::OK,
        Json(public_view(pid, &def, &initial_state, Vec::new())),
    )
        .into_response()
}

struct ParsedLine {
    number: usize,
    kind: String,
    host: String,
    port: u16,
    username: String,
    password: String,
    error: String,
    duplicate_of_line: Option<usize>,
    duplicate_of_proxy: Option<i64>,
}

impl ParsedLine {
    fn ok(&self) -> bool {
        self.error.is_empty()
            && self.duplicate_of_line.is_none()
            && self.duplicate_of_proxy.is_none()
    }

    fn key(&self) -> (String, u16, String, String) {
        (
            self.host.to_ascii_lowercase(),
            self.port,
            self.username.clone(),
            self.password.clone(),
        )
    }

    fn view(&self) -> Value {
        json!({
            "line": self.number,
            "ok": self.ok(),
            "kind": self.kind,
            "host": self.host,
            "port": self.port,
            "has_user": !self.username.is_empty(),
            "has_password": !self.password.is_empty(),
            "error": self.error,
            "duplicate_of_line": self.duplicate_of_line,
            "duplicate_of_proxy": self.duplicate_of_proxy,
        })
    }
}

fn parse_port(s: &str) -> Option<u16> {
    if s.is_empty() || s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let p: u16 = s.parse().ok()?;
    (p >= 1).then_some(p)
}

fn host_error(host: &str) -> &'static str {
    if host.starts_with('[') || host.matches(':').count() >= 2 {
        return "IPv6 proxy hosts are not supported.";
    }
    if !valid_host(host) {
        return "Host must be a host name or IPv4 address.";
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') && host.parse::<Ipv4Addr>().is_err() {
        return "Host must be a host name or IPv4 address.";
    }
    ""
}

fn strong_host(host: &str) -> bool {
    host_error(host).is_empty() && (host.parse::<Ipv4Addr>().is_ok() || host.contains('.'))
}

fn parse_proxy_line(number: usize, text: &str, default_kind: &str) -> ParsedLine {
    let mut line = ParsedLine {
        number,
        kind: default_kind.to_owned(),
        host: String::new(),
        port: 0,
        username: String::new(),
        password: String::new(),
        error: String::new(),
        duplicate_of_line: None,
        duplicate_of_proxy: None,
    };

    if let Some((scheme_raw, rest_raw)) = text.split_once("://") {
        let scheme = scheme_raw.to_ascii_lowercase();
        match scheme.as_str() {
            "socks5" | "socks5h" | "socks" => line.kind = "socks5".to_owned(),
            "http" => line.kind = "http".to_owned(),
            "https" => {
                line.error = "HTTPS proxies are not supported; use http or socks5.".to_owned();
                return line;
            }
            "socks4" | "socks4a" => {
                line.error = "SOCKS4 is not supported; use socks5.".to_owned();
                return line;
            }
            _ => {
                line.error = "Unknown proxy scheme.".to_owned();
                return line;
            }
        }
        let rest = rest_raw.trim_end_matches('/');
        if rest.contains('/') || rest.contains('?') || rest.contains('#') {
            line.error = "Proxy URL must not contain a path, query, or fragment.".to_owned();
            return line;
        }
        let (auth, hostport) = match rest.rsplit_once('@') {
            Some((a, hp)) => (Some(a), hp),
            None => (None, rest),
        };
        if let Some(a) = auth {
            let (u, p) = match a.split_once(':') {
                Some((u, p)) => (u, p),
                None => (a, ""),
            };
            line.username = u.to_owned();
            line.password = p.to_owned();
        }
        let Some((h, p_str)) = hostport.rsplit_once(':') else {
            line.error = "Missing or invalid port.".to_owned();
            return line;
        };
        let Some(p) = parse_port(p_str) else {
            line.error = "Missing or invalid port.".to_owned();
            return line;
        };
        line.host = h.to_owned();
        line.port = p;
        return line;
    }

    if text.starts_with('[') {
        line.error = "IPv6 proxy hosts are not supported.".to_owned();
        return line;
    }

    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() == 2 {
        if let Some(p) = parse_port(parts[1]) {
            line.host = parts[0].to_owned();
            line.port = p;
        } else {
            line.error = "Missing or invalid port.".to_owned();
        }
        return line;
    }

    let mut readings: Vec<(String, u16, String, String)> = Vec::new();
    let mut has_hpup = false;
    if parts.len() >= 4
        && let Some(p) = parse_port(parts[1])
        && strong_host(parts[0])
    {
        has_hpup = true;
        readings.push((
            parts[0].to_owned(),
            p,
            parts[2].to_owned(),
            parts[3..].join(":"),
        ));
    }
    if parts.len() == 4
        && let Some(p) = parse_port(parts[3])
        && strong_host(parts[2])
    {
        readings.push((
            parts[2].to_owned(),
            p,
            parts[0].to_owned(),
            parts[1].to_owned(),
        ));
    }
    if let Some((auth, hostport)) = text.rsplit_once('@')
        && let Some((h, p_str)) = hostport.rsplit_once(':')
        && let Some(p) = parse_port(p_str)
        && host_error(h).is_empty()
    {
        let (u, pw) = match auth.split_once(':') {
            Some((u, pw)) => (u, pw),
            None => (auth, ""),
        };
        if !(has_hpup && parts[0].parse::<Ipv4Addr>().is_ok()) {
            readings.push((h.to_owned(), p, u.to_owned(), pw.to_owned()));
        }
    }
    if readings.len() == 1 {
        let (h, p, u, pw) = readings.remove(0);
        line.host = h;
        line.port = p;
        line.username = u;
        line.password = pw;
    } else if !readings.is_empty() {
        line.error = "Ambiguous proxy line format.".to_owned();
    } else {
        line.error = "Unrecognized proxy line format.".to_owned();
    }
    line
}

/// Port of `app/main.py:api_import_proxies` (`POST /api/proxies/import`).
async fn import_proxies(
    State(state): State<ProxyState>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(val)) = body else {
        return error_json(StatusCode::BAD_REQUEST, "Send a proxy as a JSON object.");
    };
    let Some(obj) = val.as_object() else {
        return error_json(StatusCode::BAD_REQUEST, "Send a proxy as a JSON object.");
    };
    let Some(text) = obj.get("text").and_then(Value::as_str) else {
        return error_json(StatusCode::BAD_REQUEST, "Send the proxy list as 'text'.");
    };
    let default_kind = obj
        .get("default_kind")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("socks5");
    if !matches!(default_kind, "socks5" | "http") {
        return error_json(
            StatusCode::BAD_REQUEST,
            "default_kind must be 'socks5' or 'http'.",
        );
    }
    if text.len() > MAX_CHARS {
        return error_json(
            StatusCode::BAD_REQUEST,
            &format!("Paste is longer than {MAX_CHARS} characters."),
        );
    }

    let mut shared = Map::new();
    for k in ["rotating", "cap_gb", "cap_threshold_pct", "reset_day"] {
        if let Some(v) = obj.get(k) {
            shared.insert(k.to_owned(), v.clone());
        }
    }
    let mut probe = shared.clone();
    probe.insert("name".to_owned(), json!("x"));
    probe.insert("kind".to_owned(), json!("socks5"));
    probe.insert("host".to_owned(), json!("example.net"));
    probe.insert("port".to_owned(), json!(1));
    if let Err(msg) = clean_definition(&probe) {
        return error_json(StatusCode::BAD_REQUEST, &msg);
    }

    let mut parsed = Vec::new();
    let mut seen_in_paste = BTreeMap::<(String, u16, String, String), usize>::new();
    for (idx, raw) in text.lines().enumerate() {
        let number = idx + 1;
        let stripped = raw.trim().trim_start_matches('\u{feff}');
        if stripped.is_empty() || stripped.starts_with('#') {
            continue;
        }
        if parsed.len() >= MAX_LINES {
            return error_json(
                StatusCode::BAD_REQUEST,
                &format!("At most {MAX_LINES} lines per import."),
            );
        }
        let mut line = parse_proxy_line(number, stripped, default_kind);
        if line.error.is_empty() {
            let herr = host_error(&line.host);
            if !herr.is_empty() {
                line.error = herr.to_owned();
            }
        }
        if line.error.is_empty() && !line.password.is_empty() && line.username.is_empty() {
            line.error = "Password without a username.".to_owned();
        }
        if !line.error.is_empty() {
            line.host.clear();
            line.port = 0;
            line.username.clear();
            line.password.clear();
        } else if let Some(&first) = seen_in_paste.get(&line.key()) {
            line.duplicate_of_line = Some(first);
        } else {
            seen_in_paste.insert(line.key(), number);
        }
        parsed.push(line);
    }

    // Load existing proxies to detect duplicates and name collisions
    let mut existing_keys = BTreeMap::<(String, u16, String, String), i64>::new();
    let mut used_names = BTreeSet::<String>::new();
    let stored_rows: Vec<(i64, String)> = state.store.with_connection(|conn| {
        let mut out = Vec::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT id, definition_encrypted FROM proxies ORDER BY id")
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        {
            for r in rows.flatten() {
                out.push(r);
            }
        }
        out
    });
    for (pid, enc) in stored_rows {
        if let Ok(plain) = state.store.fernet().decrypt_value(&enc)
            && let Ok(Value::Object(d)) = serde_json::from_str::<Value>(&plain)
        {
            if let Some(n) = d.get("name").and_then(Value::as_str) {
                used_names.insert(n.to_ascii_lowercase());
            }
            let kind = d.get("kind").and_then(Value::as_str).unwrap_or("");
            if matches!(kind, "socks5" | "http") {
                let port = d.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
                let key = (
                    d.get("host")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase(),
                    port,
                    d.get("username")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    d.get("password")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                );
                existing_keys.entry(key).or_insert(pid);
            }
        }
    }

    let prefix: String = obj
        .get("name_prefix")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(60)
        .collect();

    let mut ready: Vec<(usize, Map<String, Value>)> = Vec::new();
    for line in &mut parsed {
        if line.error.is_empty()
            && line.duplicate_of_line.is_none()
            && let Some(&pid) = existing_keys.get(&line.key())
        {
            line.duplicate_of_proxy = Some(pid);
        }
        if !line.ok() {
            continue;
        }
        let name = {
            let base = if !prefix.is_empty() {
                prefix.clone()
            } else {
                format!("{}:{}", line.host, line.port)
            };
            let first_suffix = !prefix.is_empty();
            let mut n = 1usize;
            loop {
                let suffix = if first_suffix {
                    format!(" {n}")
                } else if n == 1 {
                    String::new()
                } else {
                    format!(" #{n}")
                };
                let max_base = 80usize.saturating_sub(suffix.len());
                let candidate = format!("{}{suffix}", &base[..base.len().min(max_base)]);
                if used_names.insert(candidate.to_ascii_lowercase()) {
                    break candidate;
                }
                n += 1;
            }
        };
        let mut def_in = shared.clone();
        def_in.insert("name".to_owned(), json!(name));
        def_in.insert("kind".to_owned(), json!(line.kind));
        def_in.insert("host".to_owned(), json!(line.host));
        def_in.insert("port".to_owned(), json!(line.port));
        def_in.insert("username".to_owned(), json!(line.username));
        def_in.insert("password".to_owned(), json!(line.password));
        match clean_definition(&def_in) {
            Ok(cleaned) => ready.push((line.number, cleaned)),
            Err(e) => line.error = e,
        }
    }

    let dry_run = obj.get("dry_run").and_then(Value::as_bool).unwrap_or(true);
    let mut added = Vec::new();
    if !dry_run && !ready.is_empty() {
        let today = now_date_iso(state.fixed_now);
        let mut to_insert = Vec::with_capacity(ready.len());
        for (line_num, def) in &ready {
            let Ok(plain) = serde_json::to_string(&Value::Object(def.clone())) else {
                return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Serialization failed");
            };
            let Ok(enc) = state.store.fernet().encrypt_value(&plain) else {
                return error_json(StatusCode::INTERNAL_SERVER_ERROR, "Encryption failed");
            };
            let st_json = if def.get("reset_day").and_then(Value::as_i64).is_some() {
                json!({ "period_start": today, "used_bytes": 0 }).to_string()
            } else {
                "{}".to_owned()
            };
            to_insert.push((*line_num, enc, st_json));
        }
        let tx_res = state.store.with_connection_mut(|conn| {
            let tx = conn.transaction()?;
            let mut ids = Vec::with_capacity(to_insert.len());
            for (line_num, enc, st_json) in &to_insert {
                tx.execute(
                    "INSERT INTO proxies (definition_encrypted, state) VALUES (?1, ?2)",
                    params![enc, st_json],
                )?;
                ids.push((*line_num, tx.last_insert_rowid()));
            }
            tx.commit()?;
            Ok::<_, rusqlite::Error>(ids)
        });
        match tx_res {
            Ok(ids) => {
                for (line_num, pid) in ids {
                    added.push(json!({ "line": line_num, "id": pid }));
                }
            }
            Err(e) => {
                return error_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &format!("Database error: {e}"),
                );
            }
        }
    }

    let dup_count = parsed
        .iter()
        .filter(|l| l.duplicate_of_line.is_some() || l.duplicate_of_proxy.is_some())
        .count();
    let err_count = parsed.iter().filter(|l| !l.error.is_empty()).count();
    let line_views: Vec<Value> = parsed.iter().map(ParsedLine::view).collect();
    (
        StatusCode::OK,
        Json(json!({
            "lines": line_views,
            "added": added,
            "counts": {
                "ok": ready.len(),
                "duplicate": dup_count,
                "error": err_count,
                "added": added.len(),
            }
        })),
    )
        .into_response()
}

/// Port of `app/main.py:api_delete_proxy` (`DELETE /api/proxies/{proxy_id}`).
async fn delete_proxy(State(state): State<ProxyState>, Path(proxy_id): Path<i64>) -> Response {
    if load_proxy(&state.store, proxy_id).is_none() {
        return error_json(StatusCode::NOT_FOUND, "No such proxy");
    }
    let copies: Vec<Option<String>> = state.store.with_connection(|conn| {
        let mut out = Vec::new();
        if let Ok(mut stmt) =
            conn.prepare("SELECT removing_since FROM proxied_copies WHERE proxy_id = ?1")
            && let Ok(rows) = stmt.query_map(params![proxy_id], |r| r.get::<_, Option<String>>(0))
        {
            for r in rows.flatten() {
                out.push(r);
            }
        }
        out
    });
    if !copies.is_empty() {
        if copies.iter().all(Option::is_some) {
            return error_json(
                StatusCode::CONFLICT,
                "The copies through this proxy are still being removed: their worker has not confirmed yet. Try again once they are gone from the list.",
            );
        }
        return error_json(
            StatusCode::CONFLICT,
            "Remove the copies running through this proxy first",
        );
    }
    if let Err(e) = state.store.with_connection(|conn| {
        conn.execute("DELETE FROM proxies WHERE id = ?1", params![proxy_id])
    }) {
        return error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Database error: {e}"),
        );
    }
    (StatusCode::OK, Json(json!({ "status": "deleted" }))).into_response()
}

#[derive(Deserialize)]
struct CopyNeedsQuery {
    slug: String,
    #[serde(default)]
    worker_id: Option<i64>,
}

fn proxy_refusal(svc: &Value, kind: &str) -> Option<String> {
    let docker = svc.get("docker").and_then(Value::as_object);
    let reqs = svc.get("requirements").and_then(Value::as_object);
    let name = svc
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| svc.get("slug").and_then(Value::as_str))
        .unwrap_or("This service");
    if reqs
        .and_then(|r| r.get("container_prohibited"))
        .is_some_and(|v| !v.is_null() && v != &json!(false))
    {
        return Some(format!("{name}'s terms forbid running in a container."));
    }
    if reqs
        .and_then(|r| r.get("proxy_prohibited"))
        .is_some_and(|v| !v.is_null() && v != &json!(false))
    {
        return Some(format!("{name}'s terms forbid running through a proxy."));
    }
    if docker
        .and_then(|d| d.get("network_mode"))
        .and_then(Value::as_str)
        == Some("host")
    {
        return Some(format!(
            "{name} uses the host's network and cannot run through a proxy."
        ));
    }
    if docker
        .and_then(|d| d.get("ports"))
        .and_then(Value::as_array)
        .is_some_and(|p| !p.is_empty())
    {
        return Some(format!(
            "{name} publishes a port on the host, which a proxied copy cannot do."
        ));
    }
    if docker
        .and_then(|d| d.get("volumes"))
        .and_then(Value::as_array)
        .is_some_and(|vols| {
            vols.iter().any(|v| {
                v.as_str()
                    .and_then(|s| s.split(':').next())
                    .is_some_and(|src| {
                        src.starts_with('/')
                            || src.starts_with('.')
                            || src.starts_with('~')
                            || src.starts_with('$')
                    })
            })
        })
    {
        return Some(format!(
            "{name} keeps data in a host folder, which a proxied copy cannot share."
        ));
    }
    if docker
        .and_then(|d| d.get("gpu"))
        .is_some_and(|g| !g.is_null() && g != &json!(false))
    {
        return Some(format!(
            "{name} needs the machine's GPU, which a proxied copy cannot use."
        ));
    }
    if let Some(caps) = docker
        .and_then(|d| d.get("cap_add"))
        .and_then(Value::as_array)
    {
        let mut risky = Vec::new();
        for c in caps {
            if let Some(s) = c.as_str() {
                let norm = s.to_ascii_uppercase();
                let norm = norm.strip_prefix("CAP_").unwrap_or(&norm);
                if PROXIED_FORBIDDEN_CAPS.contains(&norm) && !PROXIED_ISOLATED_CAPS.contains(&norm)
                {
                    risky.push(norm.to_owned());
                }
            }
        }
        if !risky.is_empty() {
            return Some(format!(
                "{name} asks for {} which reaches past the tunnel namespace.",
                risky.join(", ")
            ));
        }
    }
    if docker
        .and_then(|d| d.get("udp_port_range"))
        .is_some_and(|u| !u.is_null())
        && matches!(kind, "socks5" | "http")
    {
        return Some(format!(
            "{name} needs inbound UDP ports; use a Tailscale or WireGuard proxy."
        ));
    }
    None
}

fn proxy_acknowledgements(svc: &Value) -> Vec<&'static str> {
    let mut out = Vec::new();
    let docker = svc.get("docker").and_then(Value::as_object);
    let caps: BTreeSet<String> = docker
        .and_then(|d| d.get("cap_add"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| {
                    let up = s.to_ascii_uppercase();
                    up.strip_prefix("CAP_").unwrap_or(&up).to_owned()
                })
                .collect()
        })
        .unwrap_or_default();
    if caps.contains("NET_ADMIN") {
        out.push("net_admin");
    }
    if caps.contains("NET_RAW") {
        out.push("net_raw");
    }
    if docker
        .and_then(|d| d.get("devices"))
        .and_then(Value::as_array)
        .is_some_and(|devs| {
            devs.iter()
                .any(|d| d.as_str().is_some_and(|s| s.starts_with("/dev/net/tun")))
        })
    {
        out.push("tun_device");
    }
    if svc
        .get("requirements")
        .and_then(|r| r.get("proxy_risk"))
        .is_some_and(|v| !v.is_null() && v != &json!(false))
    {
        out.push("account_risk");
    }
    out
}

/// Port of `app/main.py:api_proxied_copy_needs` (`GET /api/proxies/{proxy_id}/copies/needs`).
async fn get_proxied_copy_needs(
    State(state): State<ProxyState>,
    Path(proxy_id): Path<i64>,
    Query(q): Query<CopyNeedsQuery>,
) -> Response {
    let Some((def, _pstate)) = load_proxy(&state.store, proxy_id) else {
        return error_json(StatusCode::NOT_FOUND, "No such proxy.");
    };
    let cat = live_routes::load_catalog();
    let svc = if let Some(s) = cat.get(&q.slug) {
        s.data().clone()
    } else if let Some(cdef) = load_custom_service(&state.store, &q.slug) {
        as_service_view(&q.slug, &cdef, false)
    } else {
        return error_json(
            StatusCode::NOT_FOUND,
            &format!("Service '{}' not found.", q.slug),
        );
    };
    let kind = def.get("kind").and_then(Value::as_str).unwrap_or("");
    let refusal = proxy_refusal(&svc, kind);
    let volumes: Vec<String> = if refusal.is_some() {
        Vec::new()
    } else {
        svc.get("docker")
            .and_then(|d| d.get("volumes"))
            .and_then(Value::as_array)
            .map(|vols| {
                vols.iter()
                    .filter_map(Value::as_str)
                    .filter_map(|v| v.split(':').next())
                    .map(|src| format!("{src}-p{proxy_id}"))
                    .collect()
            })
            .unwrap_or_default()
    };
    let needs = if refusal.is_some() {
        Vec::new()
    } else {
        proxy_acknowledgements(&svc)
    };
    let name = svc
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(q.slug.as_str());
    let risk_source = svc
        .get("requirements")
        .and_then(|r| r.get("proxy_risk"))
        .and_then(|pr| pr.get("source"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let devices_per_ip = svc
        .get("requirements")
        .and_then(|r| r.get("devices_per_ip"))
        .cloned()
        .unwrap_or(Value::Null);
    let _ = q.worker_id;
    (
        StatusCode::OK,
        Json(json!({
            "refusal": refusal,
            "needs": needs,
            "volumes": volumes,
            "name": name,
            "risk_source": risk_source,
            "same_exit": [],
            "devices_per_ip": devices_per_ip,
        })),
    )
        .into_response()
}

pub fn routes(store: Arc<ServerStore>, fixed_now: Option<DateTime<Utc>>) -> Router {
    Router::new()
        .route("/api/proxies", post(create_proxy))
        .route("/api/proxies/import", post(import_proxies))
        .route("/api/proxies/{proxy_id}", delete(delete_proxy))
        .route(
            "/api/proxies/{proxy_id}/copies/needs",
            get(get_proxied_copy_needs),
        )
        .with_state(ProxyState { store, fixed_now })
}
