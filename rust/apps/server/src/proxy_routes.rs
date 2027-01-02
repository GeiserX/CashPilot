//! Live `ServerStore`-backed class (c) proxy routes (3.x `app/proxies.py`,
//! `app/proxy_import.py`, `app/vpn_config.py` and `app/main.py`).
//!
//! - `POST /api/proxies` (`app/main.py:9874`)
//! - `POST /api/proxies/import` (`app/main.py:9898`)
//! - `DELETE /api/proxies/{proxy_id}` (`app/main.py:10009`)
//! - `GET /api/proxies/{proxy_id}/copies/needs` (`app/main.py:10343`)
//!
//! `PATCH /api/proxies/{proxy_id}` is served by `worker_routes`;
//! `GET /api/proxies` is served by `network_routes`.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::Ipv4Addr,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use base64::Engine as _;
use cashpilot_store_server::{ServerStore, public_ip};
use chrono::{DateTime, Utc};
use rusqlite::params;
use serde_json::{Map, Value, json};

use crate::{
    custom_services_routes::{as_service, load_custom_service},
    live_routes,
    s6a_support::{
        Tr, container_slug, detail, internal_error, issue, list_workers, missing, parse_json_list,
        parse_query_int, proxied_entries, py_display, py_float, py_int, py_is_zero, py_space,
        py_splitlines, py_str, py_strip, query_last, shake256_hex, system_info, take_chars, truthy,
        validation, worker_apps,
    },
};

const KINDS: &[&str] = &["socks5", "http", "tailscale", "wireguard"];
const SECRET_FIELDS: &[&str] = &["username", "password", "auth_key", "wg_config"];
const DEFAULT_THRESHOLD_PCT: i64 = 90;
const MIN_CAP_GB: f64 = 0.001;
const GB: f64 = 1_000_000_000.0;
const MAX_LINES: usize = 500;
const MAX_CHARS: usize = 100_000;
const IMPORT_SHARED: &[&str] = &["rotating", "cap_gb", "cap_threshold_pct", "reset_day"];
const ACK_KEYS: &[&str] = &[
    "net_admin",
    "net_raw",
    "tun_device",
    "no_inbound",
    "account_risk",
];
const GPU_VENDORS: &[&str] = &["nvidia", "amd", "intel"];

/// `_WG_FILE_LOCK` and `_IMPORT_LOCK`: a check and the write it guards run together.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone)]
struct ProxyState {
    store: Arc<ServerStore>,
    fixed_now: Option<DateTime<Utc>>,
    proxies: Arc<crate::worker_routes::proxy::Locks>,
}

fn today(fixed_now: Option<DateTime<Utc>>) -> String {
    fixed_now
        .unwrap_or_else(Utc::now)
        .format("%Y-%m-%d")
        .to_string()
}

/// `^[A-Za-z0-9.-]{1,253}$`.
fn host_re(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

/// `^[A-Za-z0-9._:-]{1,253}$`.
fn exit_node_re(val: &str) -> bool {
    !val.is_empty()
        && val.len() <= 253
        && val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// `proxies.valid_login_server`: `^https://host(:port)?(/path)?$`.
fn valid_login_server(val: &str) -> bool {
    let Some(rest) = val.strip_prefix("https://") else {
        return false;
    };
    let host_end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))
        .unwrap_or(rest.len());
    if host_end == 0 || host_end > 253 {
        return false;
    }
    let mut tail = &rest[host_end..];
    if let Some(after) = tail.strip_prefix(':') {
        let digits = after
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after.len());
        if digits == 0 || digits > 5 {
            return false;
        }
        tail = &after[digits..];
    }
    tail.is_empty()
        || (tail.starts_with('/')
            && tail.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'/' | b'-')
            }))
}

/// `proxies._text(value)`.
fn text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(v) => py_strip(&py_display(v)).to_owned(),
    }
}

// ---------------------------------------------------------------------------
// app/vpn_config.py
// ---------------------------------------------------------------------------

struct WireGuard {
    private_key: String,
    address: String,
    dns: String,
    mtu: i64,
    peer_public_key: String,
    endpoint_host: String,
    endpoint_port: i64,
}

impl WireGuard {
    fn summary(&self) -> Value {
        json!({
            "endpoint": format!("{}:{}", self.endpoint_host, self.endpoint_port),
            "address": self.address,
            "dns": self.dns,
            "mtu": self.mtu,
            "peer": take_chars(&self.peer_public_key, 8),
        })
    }
}

const WG_MAX_BYTES: usize = 16_384;

fn wg_key(tr: Tr, value: &str, what: &str) -> Result<String, String> {
    let engine = base64::engine::general_purpose::STANDARD;
    let raw = engine.decode(value).unwrap_or_default();
    if value.len() != 44 || raw.len() != 32 || engine.encode(&raw) != value {
        return Err(tr.t("err.vpn_config.bad_key", json!({ "key": what })));
    }
    Ok(value.to_owned())
}

/// `vpn_config._unicast_v4`.
fn unicast_v4(text: &str) -> Option<Ipv4Addr> {
    let addr: Ipv4Addr = text.parse().ok()?;
    let [a, b, ..] = addr.octets();
    let bad = a == 0 || a == 127 || (a == 169 && b == 254) || a >= 224;
    (!bad).then_some(addr)
}

type Section = (String, Vec<(usize, String, String)>);

fn wg_sections(tr: Tr, text: &str) -> Result<Vec<Section>, String> {
    if text.len() > WG_MAX_BYTES {
        return Err(tr.t("err.vpn_config.too_long", json!({ "n": WG_MAX_BYTES })));
    }
    let mut out: Vec<Section> = Vec::new();
    for (i, raw) in py_splitlines(text).into_iter().enumerate() {
        let number = i + 1;
        let before = raw.split('#').next().unwrap_or("");
        let line = py_strip(before).trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let count = line.chars().count();
            let inner: String = line.chars().skip(1).take(count.saturating_sub(2)).collect();
            let name = py_strip(&inner).to_lowercase();
            if name != "interface" && name != "peer" {
                return Err(tr.t("err.vpn_config.unknown_section", json!({ "line": number })));
            }
            out.push((name, Vec::new()));
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(tr.t("err.vpn_config.bad_line", json!({ "line": number })));
        };
        let Some(last) = out.last_mut() else {
            return Err(tr.t("err.vpn_config.bad_line", json!({ "line": number })));
        };
        last.1
            .push((number, py_strip(key).to_owned(), py_strip(value).to_owned()));
    }
    Ok(out)
}

/// `vpn_config.parse_wireguard`.
fn parse_wireguard(tr: Tr, text: &str) -> Result<WireGuard, String> {
    if py_strip(text).is_empty() {
        return Err(tr.s("err.vpn_config.empty"));
    }
    let sections = wg_sections(tr, text)?;
    let interfaces: Vec<_> = sections.iter().filter(|s| s.0 == "interface").collect();
    let peers: Vec<_> = sections.iter().filter(|s| s.0 == "peer").collect();
    if interfaces.len() != 1 {
        return Err(tr.s("err.vpn_config.one_interface"));
    }
    if peers.len() != 1 {
        return Err(tr.s("err.vpn_config.one_peer"));
    }
    let read = |items: &[(usize, String, String)],
                allowed: &[&str]|
     -> Result<HashMap<String, String>, String> {
        let mut found: HashMap<String, String> = HashMap::new();
        for (number, key, value) in items {
            let low = key.to_lowercase();
            let hook = match low.as_str() {
                "preup" => Some("PreUp"),
                "postup" => Some("PostUp"),
                "predown" => Some("PreDown"),
                "postdown" => Some("PostDown"),
                _ => None,
            };
            if let Some(hook) = hook {
                return Err(tr.t("err.vpn_config.runs_command", json!({ "key": hook })));
            }
            let ours = match low.as_str() {
                "table" => Some("Table"),
                "fwmark" => Some("FwMark"),
                "saveconfig" => Some("SaveConfig"),
                _ => None,
            };
            if let Some(ours) = ours {
                return Err(tr.t("err.vpn_config.set_by_tunnel", json!({ "key": ours })));
            }
            if !allowed.contains(&low.as_str()) {
                return Err(tr.t("err.vpn_config.unknown_key", json!({ "line": number })));
            }
            let joined = match found.get(&low) {
                Some(prev) => format!("{prev},{value}"),
                None => value.clone(),
            };
            found.insert(low, joined);
        }
        Ok(found)
    };
    let iface = read(
        &interfaces[0].1,
        &["privatekey", "address", "dns", "mtu", "listenport"],
    )?;
    let peer = read(
        &peers[0].1,
        &[
            "publickey",
            "presharedkey",
            "endpoint",
            "allowedips",
            "persistentkeepalive",
        ],
    )?;
    let get = |m: &HashMap<String, String>, k: &str| m.get(k).cloned().unwrap_or_default();

    let private_key = wg_key(tr, &get(&iface, "privatekey"), "PrivateKey")?;
    let peer_public_key = wg_key(tr, &get(&peer, "publickey"), "PublicKey")?;
    let psk = get(&peer, "presharedkey");
    if !psk.is_empty() {
        wg_key(tr, &psk, "PresharedKey")?;
    }

    let mut address = String::new();
    for entry in get(&iface, "address").split(',').map(py_strip) {
        if entry.is_empty() || entry.contains(':') {
            continue;
        }
        let host = entry.split('/').next().unwrap_or("");
        let Some(addr) = unicast_v4(host) else {
            return Err(tr.s("err.vpn_config.bad_address"));
        };
        address = format!("{addr}/32");
        break;
    }
    if address.is_empty() {
        return Err(tr.s("err.vpn_config.no_ipv4_address"));
    }

    let dns = get(&iface, "dns")
        .split(',')
        .map(py_strip)
        .filter(|e| !e.is_empty())
        .find_map(unicast_v4)
        .map(|a| a.to_string())
        .unwrap_or_default();

    let mut mtu = 1420;
    let raw_mtu = get(&iface, "mtu");
    if !raw_mtu.is_empty() {
        mtu = crate::s6a_support::py_int_text(&raw_mtu).unwrap_or(0);
        if !(1280..=1500).contains(&mtu) {
            return Err(tr.s("err.vpn_config.bad_mtu"));
        }
    }

    let endpoint = get(&peer, "endpoint");
    if endpoint.starts_with('[') {
        return Err(tr.s("err.vpn_config.endpoint_ipv6"));
    }
    let bad_endpoint = || tr.s("err.vpn_config.bad_endpoint");
    let Some((host, port)) = endpoint.rsplit_once(':') else {
        return Err(bad_endpoint());
    };
    let port_ok = !port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit());
    let port_num: i64 = if port_ok {
        port.parse().unwrap_or(0)
    } else {
        0
    };
    if !host_re(host) || !port_ok || !(1..=65535).contains(&port_num) {
        return Err(bad_endpoint());
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') && unicast_v4(host).is_none() {
        return Err(bad_endpoint());
    }

    let mut routes: BTreeSet<(u32, u8)> = BTreeSet::new();
    for entry in get(&peer, "allowedips").split(',').map(py_strip) {
        let parsed = if entry.contains('/') {
            entry.parse::<ipnet::Ipv4Net>().ok()
        } else {
            entry
                .parse::<Ipv4Addr>()
                .ok()
                .and_then(|a| ipnet::Ipv4Net::new(a, 32).ok())
        };
        if let Some(net) = parsed {
            let net = net.trunc();
            routes.insert((u32::from(net.network()), net.prefix_len()));
        }
    }
    let full = routes.contains(&(0, 0))
        || (routes.contains(&(0, 1)) && routes.contains(&(0x8000_0000, 1)));
    if !full {
        return Err(tr.s("err.vpn_config.not_full_tunnel"));
    }

    let keepalive = get(&peer, "persistentkeepalive").to_lowercase();
    if !keepalive.is_empty() && keepalive != "off" {
        let k = crate::s6a_support::py_int_text(&keepalive).unwrap_or(-1);
        if !(0..=600).contains(&k) {
            return Err(tr.s("err.vpn_config.bad_keepalive"));
        }
    }

    Ok(WireGuard {
        private_key,
        address,
        dns,
        mtu,
        peer_public_key,
        endpoint_host: host.to_owned(),
        endpoint_port: port_num,
    })
}

// ---------------------------------------------------------------------------
// app/proxies.py
// ---------------------------------------------------------------------------

/// `proxies.clean_definition(body)` for a new proxy (no `existing`).
fn clean_definition(tr: Tr, body: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    let name = take_chars(&text(body.get("name")), 80);
    if name.is_empty() {
        return Err(tr.s("err.proxies.give_proxy_name"));
    }
    out.insert("name".into(), json!(name));
    let kind = text(body.get("kind")).to_lowercase();
    if !KINDS.contains(&kind.as_str()) {
        return Err(tr.s("err.proxies.type_must_socks5_http_tailscale"));
    }
    out.insert("kind".into(), json!(kind));

    for &field in SECRET_FIELDS {
        let value = if truthy(body.get(&format!("clear_{field}"))) {
            String::new()
        } else {
            match body.get(field) {
                None | Some(Value::Null) => String::new(),
                Some(v) => py_display(v),
            }
        };
        out.insert(field.into(), json!(value));
    }
    let field = |out: &Map<String, Value>, k: &str| {
        out.get(k).and_then(Value::as_str).unwrap_or("").to_owned()
    };

    match kind.as_str() {
        "tailscale" => {
            let exit_node = text(body.get("exit_node"));
            let login_server = text(body.get("login_server"));
            if field(&out, "auth_key").is_empty() {
                return Err(tr.s("err.proxies.tailscale_proxy_needs_auth_key"));
            }
            if !exit_node_re(&exit_node) {
                return Err(tr.s("err.proxies.give_exit_node_s_tailscale"));
            }
            if !login_server.is_empty() && !valid_login_server(&login_server) {
                return Err(tr.s("err.proxies.login_server_must_https_url"));
            }
            out.insert("exit_node".into(), json!(exit_node));
            out.insert("login_server".into(), json!(login_server));
            out.insert("host".into(), json!(""));
            out.insert("port".into(), json!(0));
            for k in ["username", "password", "wg_config"] {
                out.insert(k.into(), json!(""));
            }
        }
        "wireguard" => {
            let conf = field(&out, "wg_config");
            if conf.is_empty() {
                return Err(tr.s("err.proxies.wireguard_needs_file"));
            }
            let wg = parse_wireguard(tr, &conf)?;
            out.insert("host".into(), json!(wg.endpoint_host));
            out.insert("port".into(), json!(wg.endpoint_port));
            out.insert("wg".into(), wg.summary());
            out.insert("exit_node".into(), json!(""));
            out.insert("login_server".into(), json!(""));
            for k in ["username", "password", "auth_key"] {
                out.insert(k.into(), json!(""));
            }
        }
        _ => {
            let host = text(body.get("host"));
            let port = match body.get("port") {
                Some(v) if truthy(Some(v)) => py_int(v).unwrap_or(0),
                _ => 0,
            };
            if !host_re(&host) {
                return Err(tr.s("err.proxies.host_must_host_name_ipv4"));
            }
            if !(1..=65535).contains(&port) {
                return Err(tr.s("err.proxies.port_must_between_1_65535"));
            }
            out.insert("host".into(), json!(host));
            out.insert("port".into(), json!(port));
            out.insert("exit_node".into(), json!(""));
            out.insert("login_server".into(), json!(""));
            out.insert("auth_key".into(), json!(""));
            out.insert("wg_config".into(), json!(""));
        }
    }

    out.insert("rotating".into(), json!(truthy(body.get("rotating"))));

    let cap = body.get("cap_gb");
    let cap_off = match cap {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty() || s == "0",
        Some(v) => py_is_zero(v),
    };
    if cap_off {
        out.insert("cap_gb".into(), Value::Null);
    } else {
        let Some(gb) = cap.and_then(py_float) else {
            return Err(tr.s("err.proxies.traffic_cap_number_gb_empty"));
        };
        if !(MIN_CAP_GB..=1_000_000.0).contains(&gb) {
            return Err(tr.s("err.proxies.traffic_cap_must_between_0"));
        }
        out.insert("cap_gb".into(), json!(gb));
    }

    let pct = match body.get("cap_threshold_pct") {
        Some(v) if truthy(Some(v)) => {
            py_int(v).ok_or_else(|| tr.s("err.proxies.stop_threshold_percentage"))?
        }
        _ => DEFAULT_THRESHOLD_PCT,
    };
    if !(10..=100).contains(&pct) {
        return Err(tr.s("err.proxies.stop_threshold_must_between_10"));
    }
    out.insert("cap_threshold_pct".into(), json!(pct));

    let reset = body.get("reset_day");
    let reset_off = match reset {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty() || s == "0",
        Some(v) => py_is_zero(v),
    };
    if reset_off {
        out.insert("reset_day".into(), Value::Null);
    } else {
        let Some(day) = reset.and_then(py_int) else {
            return Err(tr.s("err.proxies.reset_day_day_month"));
        };
        if !(1..=28).contains(&day) {
            return Err(tr.s("err.proxies.reset_day_must_between_1"));
        }
        out.insert("reset_day".into(), json!(day));
    }
    Ok(out)
}

/// `proxies.cap_bytes`.
fn cap_bytes(def: &Map<String, Value>) -> Option<i64> {
    let cap = def.get("cap_gb").filter(|c| truthy(Some(c)))?;
    py_float(cap).map(|gb| (gb * GB) as i64)
}

/// `proxies.cap_view`.
fn cap_view(def: &Map<String, Value>, state: &Map<String, Value>) -> Value {
    let pct = def
        .get("cap_threshold_pct")
        .filter(|v| truthy(Some(v)))
        .and_then(py_int)
        .unwrap_or(DEFAULT_THRESHOLD_PCT);
    let used = state
        .get("used_bytes")
        .filter(|v| truthy(Some(v)))
        .and_then(py_int)
        .unwrap_or(0);
    let cap = cap_bytes(def);
    json!({
        "enabled": cap.is_some(),
        "cap_bytes": cap,
        "threshold_pct": pct,
        "reset_day": def.get("reset_day").cloned().unwrap_or(Value::Null),
        "used_bytes": used,
        "period_start": state.get("period_start").cloned().unwrap_or(Value::Null),
        "capped_at": state.get("capped_at").cloned().unwrap_or(Value::Null),
        "cap_reason": state.get("cap_reason").cloned().unwrap_or(Value::Null),
    })
}

/// `proxies.public_view(proxy)` of a proxy with no copies.
fn public_view(id: i64, def: &Map<String, Value>, state: &Map<String, Value>) -> Value {
    let get = |k: &str, d: Value| def.get(k).cloned().unwrap_or(d);
    let wg = if def.get("kind").and_then(Value::as_str) == Some("wireguard") {
        match def.get("wg") {
            Some(Value::Object(m)) => Value::Object(m.clone()),
            _ => json!({}),
        }
    } else {
        Value::Null
    };
    let secrets: Map<String, Value> = SECRET_FIELDS
        .iter()
        .map(|f| ((*f).to_owned(), json!(truthy(def.get(*f)))))
        .collect();
    let st = |k: &str| state.get(k).cloned().unwrap_or(Value::Null);
    json!({
        "id": id,
        "name": get("name", json!("")),
        "kind": get("kind", json!("")),
        "host": get("host", json!("")),
        "port": get("port", json!(0)),
        "exit_node": get("exit_node", json!("")),
        "login_server": get("login_server", json!("")),
        "wg": wg,
        "rotating": truthy(def.get("rotating")),
        "secrets": secrets,
        "cap": cap_view(def, state),
        "last_exit_ip": st("last_exit_ip"),
        "last_country": st("last_country"),
        "last_checked_at": st("last_checked_at"),
        "last_test": st("last_test"),
        "copies": [],
    })
}

struct Proxy {
    id: i64,
    definition: Map<String, Value>,
    state: Map<String, Value>,
}

/// `database._decode_proxy`: `None` for a row that cannot be decrypted or read.
fn decode_proxy(store: &ServerStore, id: i64, enc: &str, state: &str) -> Option<Proxy> {
    let plain = store.fernet().decrypt_value(enc).ok()?;
    let Ok(Value::Object(definition)) = serde_json::from_str::<Value>(&plain) else {
        return None;
    };
    let state = match serde_json::from_str::<Value>(state) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    Some(Proxy {
        id,
        definition,
        state,
    })
}

fn proxy_rows(
    store: &ServerStore,
    id: Option<i64>,
) -> Result<Vec<(i64, String, String)>, rusqlite::Error> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, COALESCE(definition_encrypted, ''), COALESCE(state, '{}') FROM proxies \
             WHERE ?1 IS NULL OR id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    })
}

/// `database.list_proxies()`.
fn list_proxies(store: &ServerStore) -> Result<Vec<Proxy>, rusqlite::Error> {
    Ok(proxy_rows(store, None)?
        .into_iter()
        .filter_map(|(id, enc, st)| decode_proxy(store, id, &enc, &st))
        .collect())
}

/// `_proxy_or_404`.
fn proxy_or_404(store: &ServerStore, id: i64, tr: Tr) -> Result<Proxy, Response> {
    let rows = proxy_rows(store, Some(id)).map_err(|_| internal_error())?;
    rows.into_iter()
        .find_map(|(id, enc, st)| decode_proxy(store, id, &enc, &st))
        .ok_or_else(|| detail(StatusCode::NOT_FOUND, tr.s("api.no_such_proxy")))
}

/// `proxies.reset_state({}, today)`.
fn reset_state(fixed_now: Option<DateTime<Utc>>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("used_bytes".into(), json!(0));
    m.insert("period_start".into(), json!(today(fixed_now)));
    m
}

/// A proxy definition and its state, as stored.
type DefinitionAndState = (Map<String, Value>, Map<String, Value>);

/// Insert proxies in one transaction, as `database.create_proxies` does.
fn insert_proxies(store: &ServerStore, items: &[DefinitionAndState]) -> Result<Vec<i64>, ()> {
    let mut rows = Vec::new();
    for (def, state) in items {
        let plain = serde_json::to_string(&Value::Object(def.clone())).map_err(|_| ())?;
        let blob = store.fernet().encrypt_value(&plain).map_err(|_| ())?;
        rows.push((blob, Value::Object(state.clone()).to_string()));
    }
    store
        .with_connection(|conn| {
            let tx = conn.unchecked_transaction()?;
            let mut ids = Vec::new();
            for (blob, state) in &rows {
                tx.execute(
                    "INSERT INTO proxies (definition_encrypted, state) VALUES (?1, ?2)",
                    params![blob, state],
                )?;
                ids.push(tx.last_insert_rowid());
            }
            tx.commit()?;
            Ok::<_, rusqlite::Error>(ids)
        })
        .map_err(|_| ())
}

/// `_wireguard_key(definition)`.
fn wireguard_key(def: &Map<String, Value>) -> Option<String> {
    if def.get("kind").and_then(Value::as_str) != Some("wireguard") {
        return None;
    }
    let conf = py_str(def.get("wg_config"));
    parse_wireguard(Tr::EN, &conf).ok().map(|w| w.private_key)
}

/// The JSON body as `await request.json()` reads it, or the 400 3.x answers.
fn request_json(bytes: &[u8], tr: Tr) -> Result<Value, Response> {
    serde_json::from_slice::<Value>(bytes)
        .map_err(|_| detail(StatusCode::BAD_REQUEST, tr.s("api.send_proxy_json_object")))
}

/// Port of `app/main.py:api_create_proxy` (`POST /api/proxies`).
async fn create_proxy(State(state): State<ProxyState>, tr: Tr, bytes: Bytes) -> Response {
    let body = match request_json(&bytes, tr) {
        Ok(Value::Object(m)) => m,
        Ok(_) => Map::new(),
        Err(resp) => return resp,
    };
    let def = match clean_definition(tr, &body) {
        Ok(d) => d,
        Err(msg) => return detail(StatusCode::BAD_REQUEST, msg),
    };
    let first_state = if truthy(def.get("reset_day")) {
        reset_state(state.fixed_now)
    } else {
        Map::new()
    };
    let id = {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // `_require_own_wireguard_file`: one file is one tunnel, across proxies too.
        if let Some(mine) = wireguard_key(&def) {
            let Ok(all) = list_proxies(&state.store) else {
                return internal_error();
            };
            for other in all {
                if wireguard_key(&other.definition).as_deref() == Some(mine.as_str()) {
                    let name = match py_str(other.definition.get("name")) {
                        n if n.is_empty() => format!("#{}", other.id),
                        n => n,
                    };
                    return detail(
                        StatusCode::CONFLICT,
                        tr.t("api.wireguard_file_in_use", json!({ "proxy": name })),
                    );
                }
            }
        }
        match insert_proxies(&state.store, &[(def.clone(), first_state.clone())]) {
            Ok(ids) => ids[0],
            Err(()) => return internal_error(),
        }
    };
    Json(public_view(id, &def, &first_state)).into_response()
}

// ---------------------------------------------------------------------------
// app/proxy_import.py
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Line {
    number: usize,
    kind: String,
    host: String,
    port: i64,
    username: String,
    password: String,
    error: String,
    duplicate_of_line: Option<usize>,
    duplicate_of_proxy: Option<i64>,
}

type ExitKey = (String, i64, String, String);

impl Line {
    fn new(number: usize, kind: &str) -> Self {
        Line {
            number,
            kind: kind.to_owned(),
            ..Line::default()
        }
    }

    fn ok(&self) -> bool {
        self.error.is_empty()
            && self.duplicate_of_line.is_none()
            && self.duplicate_of_proxy.is_none()
    }

    fn key(&self) -> ExitKey {
        (
            self.host.to_lowercase(),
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

/// `_is_port`.
fn is_port(value: &str) -> Option<i64> {
    if value.is_empty() || value.len() > 5 || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value
        .parse::<i64>()
        .ok()
        .filter(|p| (1..=65535).contains(p))
}

/// `_host_error`.
fn host_error(tr: Tr, host: &str) -> String {
    if host.starts_with('[') || host.matches(':').count() >= 2 {
        return tr.s("err.proxy_import.ipv6_host");
    }
    if !host_re(host) {
        return tr.s("err.proxy_import.bad_host");
    }
    if host.parse::<Ipv4Addr>().is_err() && host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return tr.s("err.proxy_import.bad_host");
    }
    String::new()
}

/// `_strong_host`.
fn strong_host(tr: Tr, host: &str) -> bool {
    host_error(tr, host).is_empty() && (host.parse::<Ipv4Addr>().is_ok() || host.contains('.'))
}

/// `urllib.parse.unquote`: percent-decoding as UTF-8, bad bytes replaced.
fn unquote(s: &str) -> String {
    if !s.contains('%') {
        return s.to_owned();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `_parse_url`.
fn parse_url(tr: Tr, number: usize, scheme: &str, rest: &str) -> Line {
    let mut line = Line::new(number, "");
    let scheme = scheme.to_lowercase();
    match scheme.as_str() {
        "https" => {
            line.error = tr.s("err.proxy_import.https_proxy");
            return line;
        }
        "socks4" | "socks4a" => {
            line.error = tr.s("err.proxy_import.socks4");
            return line;
        }
        "socks5" | "socks5h" | "socks" => line.kind = "socks5".into(),
        "http" => line.kind = "http".into(),
        _ => {
            line.error = tr.s("err.proxy_import.unknown_scheme");
            return line;
        }
    }
    let rest = rest.trim_end_matches('/');
    if rest.contains(['/', '?', '#']) {
        line.error = tr.s("err.proxy_import.path_in_url");
        return line;
    }
    let hostport = match rest.rsplit_once('@') {
        Some((auth, hostport)) => {
            match auth.split_once(':') {
                Some((user, password)) => {
                    line.username = unquote(user);
                    line.password = unquote(password);
                }
                None => line.username = unquote(auth),
            }
            hostport
        }
        None => rest,
    };
    match hostport.rsplit_once(':') {
        Some((host, port)) if is_port(port).is_some() => {
            line.host = host.to_owned();
            line.port = is_port(port).unwrap_or(0);
        }
        _ => line.error = tr.s("err.proxy_import.no_port"),
    }
    line
}

/// Python's `str.split(None, 3)`.
fn split_ws(text: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text.trim_start_matches(py_space);
    while !rest.is_empty() {
        if out.len() == max {
            out.push(rest.trim_end_matches(py_space).to_owned());
            break;
        }
        let end = rest.find(py_space).unwrap_or(rest.len());
        out.push(rest[..end].to_owned());
        rest = rest[end..].trim_start_matches(py_space);
    }
    out
}

/// `_delimited`.
fn delimited(tr: Tr, number: usize, text: &str, default_kind: &str) -> Option<Line> {
    for sep in [Some(','), Some('\t'), None] {
        let fields: Vec<String> = match sep {
            Some(c) => {
                if !text.contains(c) {
                    continue;
                }
                text.splitn(4, c).map(|f| py_strip(f).to_owned()).collect()
            }
            None => {
                if !text.contains(' ') {
                    continue;
                }
                split_ws(text, 3)
            }
        };
        if (fields.len() == 2 || fields.len() == 4)
            && let Some(port) = is_port(&fields[1])
            && host_error(tr, &fields[0]).is_empty()
        {
            if fields.len() == 4 && !strong_host(tr, &fields[0]) {
                continue;
            }
            let mut line = Line::new(number, default_kind);
            line.host = fields[0].clone();
            line.port = port;
            if fields.len() == 4 {
                line.username = fields[2].clone();
                line.password = fields[3].clone();
            }
            return Some(line);
        }
    }
    None
}

/// `_parse_plain`.
fn parse_plain(tr: Tr, number: usize, text: &str, default_kind: &str) -> Line {
    let mut line = Line::new(number, default_kind);
    if text.starts_with('[') {
        line.error = tr.s("err.proxy_import.ipv6_host");
        return line;
    }
    if let Some(found) = delimited(tr, number, text, default_kind) {
        return found;
    }
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() == 2 {
        match is_port(parts[1]) {
            Some(port) => {
                line.host = parts[0].to_owned();
                line.port = port;
            }
            None => line.error = tr.s("err.proxy_import.no_port"),
        }
        return line;
    }
    let mut readings: BTreeMap<&str, (String, i64, String, String)> = BTreeMap::new();
    if parts.len() >= 4
        && let Some(port) = is_port(parts[1])
        && strong_host(tr, parts[0])
    {
        readings.insert(
            "hpup",
            (
                parts[0].to_owned(),
                port,
                parts[2].to_owned(),
                parts[3..].join(":"),
            ),
        );
    }
    if parts.len() == 4
        && let Some(port) = is_port(parts[3])
        && strong_host(tr, parts[2])
    {
        readings.insert(
            "uphp",
            (
                parts[2].to_owned(),
                port,
                parts[0].to_owned(),
                parts[1].to_owned(),
            ),
        );
    }
    if let Some((auth, hostport)) = text.rsplit_once('@')
        && let Some((host, port)) = hostport.rsplit_once(':')
        && let Some(port) = is_port(port)
        && host_error(tr, host).is_empty()
    {
        let (user, password) = auth.split_once(':').unwrap_or((auth, ""));
        readings.insert(
            "at",
            (host.to_owned(), port, user.to_owned(), password.to_owned()),
        );
    }
    if readings.contains_key("hpup") && parts[0].parse::<Ipv4Addr>().is_ok() {
        readings.remove("at");
    }
    if readings.len() == 1 {
        let (host, port, user, password) = readings.into_values().next().unwrap_or_default();
        line.host = host;
        line.port = port;
        line.username = user;
        line.password = password;
    } else if readings.is_empty() {
        line.error = tr.s("err.proxy_import.unknown_shape");
    } else {
        line.error = tr.s("err.proxy_import.ambiguous_shape");
    }
    line
}

/// `^[A-Za-z][A-Za-z0-9+.-]*://(.*)$`.
fn url_parts(text: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = text.split_once("://")?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    (first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
    .then_some((scheme, rest))
}

/// `proxy_import.parse`.
fn parse_lines(tr: Tr, text: &str, default_kind: &str) -> Result<Vec<Line>, String> {
    if default_kind != "socks5" && default_kind != "http" {
        return Err(tr.s("err.proxy_import.default_kind"));
    }
    if text.chars().count() > MAX_CHARS {
        return Err(tr.t("err.proxy_import.too_long", json!({ "n": MAX_CHARS })));
    }
    let mut out: Vec<Line> = Vec::new();
    let mut seen: HashMap<ExitKey, usize> = HashMap::new();
    for (i, raw) in py_splitlines(text).into_iter().enumerate() {
        let number = i + 1;
        let stripped = py_strip(raw).trim_start_matches('\u{feff}');
        if stripped.is_empty() || stripped.starts_with('#') {
            continue;
        }
        if out.len() >= MAX_LINES {
            return Err(tr.t("err.proxy_import.too_many", json!({ "n": MAX_LINES })));
        }
        let mut line = match url_parts(stripped) {
            Some((scheme, rest)) => parse_url(tr, number, scheme, rest),
            None => parse_plain(tr, number, stripped, default_kind),
        };
        if line.error.is_empty() {
            line.error = host_error(tr, &line.host);
        }
        if line.error.is_empty() && !line.password.is_empty() && line.username.is_empty() {
            line.error = tr.s("err.proxy_import.password_without_user");
        }
        if !line.error.is_empty() {
            line.host.clear();
            line.port = 0;
            line.username.clear();
            line.password.clear();
        } else if let Some(first) = seen.get(&line.key()) {
            line.duplicate_of_line = Some(*first);
        } else {
            seen.insert(line.key(), number);
        }
        out.push(line);
    }
    Ok(out)
}

/// `proxy_import.existing_keys`.
fn existing_keys(stored: &[Proxy]) -> HashMap<ExitKey, i64> {
    let mut keys = HashMap::new();
    for p in stored {
        let d = &p.definition;
        let kind = d.get("kind").and_then(Value::as_str);
        if kind != Some("socks5") && kind != Some("http") {
            continue;
        }
        let port = match d.get("port") {
            Some(v) if truthy(Some(v)) => match py_int(v) {
                Some(p) => p,
                None => continue,
            },
            _ => 0,
        };
        let key = (
            py_str(d.get("host")).to_lowercase(),
            port,
            py_str(d.get("username")),
            py_str(d.get("password")),
        );
        keys.entry(key).or_insert(p.id);
    }
    keys
}

/// `proxy_import.names`.
fn line_names(lines: &[Line], prefix: &str, taken: &BTreeSet<String>) -> HashMap<usize, String> {
    let prefix = take_chars(py_strip(prefix), 60);
    let mut used: BTreeSet<String> = taken.iter().map(|n| n.to_lowercase()).collect();
    let mut out = HashMap::new();
    for line in lines.iter().filter(|l| l.ok()) {
        let (base, first_suffix) = if prefix.is_empty() {
            (format!("{}:{}", line.host, line.port), false)
        } else {
            (prefix.clone(), true)
        };
        let mut n = 1;
        loop {
            let suffix = if first_suffix {
                format!(" {n}")
            } else if n == 1 {
                String::new()
            } else {
                format!(" #{n}")
            };
            let name = take_chars(&base, 80 - suffix.chars().count()) + &suffix;
            if used.insert(name.to_lowercase()) {
                out.insert(line.number, name);
                break;
            }
            n += 1;
        }
    }
    out
}

/// Port of `app/main.py:api_import_proxies` (`POST /api/proxies/import`).
async fn import_proxies(State(state): State<ProxyState>, tr: Tr, bytes: Bytes) -> Response {
    let body = match request_json(&bytes, tr) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let Some(text_raw) = body
        .get("text")
        .and_then(Value::as_str)
        .filter(|_| body.is_object())
    else {
        return detail(StatusCode::BAD_REQUEST, tr.s("api.proxy_import.send_text"));
    };
    let default_kind = match py_str(body.get("default_kind")) {
        k if k.is_empty() => "socks5".to_owned(),
        k => k,
    };
    let mut lines = match parse_lines(tr, text_raw, &default_kind) {
        Ok(l) => l,
        Err(msg) => return detail(StatusCode::BAD_REQUEST, msg),
    };
    let shared: Map<String, Value> = IMPORT_SHARED
        .iter()
        .filter_map(|k| body.get(*k).map(|v| ((*k).to_owned(), v.clone())))
        .collect();
    let mut stand_in = shared.clone();
    stand_in.insert("name".into(), json!("x"));
    stand_in.insert("kind".into(), json!("socks5"));
    stand_in.insert("host".into(), json!("example.net"));
    stand_in.insert("port".into(), json!(1));
    if let Err(msg) = clean_definition(tr, &stand_in) {
        return detail(StatusCode::BAD_REQUEST, msg);
    }

    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(stored) = list_proxies(&state.store) else {
        return internal_error();
    };
    let keys = existing_keys(&stored);
    for line in &mut lines {
        if line.error.is_empty()
            && line.duplicate_of_line.is_none()
            && let Some(pid) = keys.get(&line.key())
        {
            line.duplicate_of_proxy = Some(*pid);
        }
    }
    let taken: BTreeSet<String> = stored
        .iter()
        .map(|p| py_str(p.definition.get("name")))
        .collect();
    let prefix = py_str(body.get("name_prefix"));
    let names = line_names(&lines, &prefix, &taken);
    let mut ready: Vec<(usize, Map<String, Value>)> = Vec::new();
    for line in &mut lines {
        if !line.ok() {
            continue;
        }
        let mut def = shared.clone();
        def.insert(
            "name".into(),
            json!(names.get(&line.number).cloned().unwrap_or_default()),
        );
        def.insert("kind".into(), json!(line.kind));
        def.insert("host".into(), json!(line.host));
        def.insert("port".into(), json!(line.port));
        def.insert("username".into(), json!(line.username));
        def.insert("password".into(), json!(line.password));
        match clean_definition(tr, &def) {
            Ok(clean) => ready.push((line.number, clean)),
            Err(msg) => line.error = msg,
        }
    }
    let mut added: Vec<Value> = Vec::new();
    if body.get("dry_run") == Some(&Value::Bool(false)) && !ready.is_empty() {
        let items: Vec<_> = ready
            .iter()
            .map(|(_, d)| {
                let st = if truthy(d.get("reset_day")) {
                    reset_state(state.fixed_now)
                } else {
                    Map::new()
                };
                (d.clone(), st)
            })
            .collect();
        let Ok(ids) = insert_proxies(&state.store, &items) else {
            return internal_error();
        };
        added = ready
            .iter()
            .zip(ids)
            .map(|((number, _), id)| json!({ "line": number, "id": id }))
            .collect();
    }
    Json(json!({
        "lines": lines.iter().map(Line::view).collect::<Vec<_>>(),
        "added": added,
        "counts": {
            "ok": ready.len(),
            "duplicate": lines.iter().filter(|l| l.duplicate_of_line.is_some() || l.duplicate_of_proxy.is_some()).count(),
            "error": lines.iter().filter(|l| !l.error.is_empty()).count(),
            "added": added.len(),
        },
    }))
    .into_response()
}

// ---------------------------------------------------------------------------
// DELETE /api/proxies/{id}
// ---------------------------------------------------------------------------

/// FastAPI's `proxy_id: int` path parameter (the 422 drops `input` here).
fn path_id(raw: &str) -> Result<i64, Response> {
    match crate::s6a_support::parse_query_int_checked(raw) {
        crate::s6a_support::QueryInt::InRange(id) => Ok(id),
        crate::s6a_support::QueryInt::Overflow => Err(validation(vec![issue(
            json!(["path", "proxy_id"]),
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size",
            None,
        )])),
        crate::s6a_support::QueryInt::Invalid(kind, msg) => Err(validation(vec![issue(
            json!(["path", "proxy_id"]),
            kind,
            msg,
            None,
        )])),
    }
}

/// `proxies.derive_device_id(device_id, seed)`, `None` where 3.x refuses it.
fn derive_device_id(device_id: &str, seed: &str) -> Option<String> {
    let lower = !device_id.is_empty()
        && device_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let upper = !device_id.is_empty()
        && device_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b));
    if !lower && !upper {
        return None;
    }
    let len = device_id.len();
    let digest = shake256_hex(format!("{device_id}-{seed}").as_bytes(), len.div_ceil(2));
    let digest = &digest[..len];
    // `str.isupper()`: at least one cased character, all of them upper case.
    let is_upper = device_id.bytes().any(|b| b.is_ascii_alphabetic()) && upper;
    Some(if is_upper {
        digest.to_ascii_uppercase()
    } else {
        digest.to_owned()
    })
}

/// `database.get_deployed_env_values(slug, key)`.
fn deployed_env_values(
    store: &ServerStore,
    slug: &str,
    key: &str,
) -> Result<BTreeSet<String>, rusqlite::Error> {
    let blobs: Vec<String> = store.with_connection(|conn| -> rusqlite::Result<Vec<String>> {
        let mut stmt = conn.prepare(
            "SELECT COALESCE(spec_encrypted, '') FROM deployment_specs \
             WHERE slug = ?1 AND worker_id IN (SELECT id FROM workers)",
        )?;
        let rows = stmt.query_map(params![slug], |r| r.get(0))?;
        rows.collect()
    })?;
    let mut out = BTreeSet::new();
    for blob in blobs {
        let spec = store.decode_spec(&blob).unwrap_or(Value::Null);
        if let Some(Value::Object(env)) = spec.get("env") {
            let value = py_strip(&py_str(env.get(key))).to_owned();
            if !value.is_empty() {
                out.insert(value);
            }
        }
    }
    Ok(out)
}

/// `_drop_copy_device_links(proxy_id)` after the proxy is gone.
fn drop_copy_device_links(store: &ServerStore, proxy_id: i64) -> Result<(), rusqlite::Error> {
    let links: Vec<(String, String)> =
        store.with_connection(|conn| -> rusqlite::Result<Vec<(String, String)>> {
            let mut stmt =
                conn.prepare("SELECT slug, device_id FROM pending_device_links ORDER BY next_at")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect()
        })?;
    let copies: Vec<(i64, String)> =
        store.with_connection(|conn| -> rusqlite::Result<Vec<(i64, String)>> {
            let mut stmt = conn.prepare(
                "SELECT proxy_id, slug FROM proxied_copies WHERE COALESCE(removing_since, '') = '' \
             ORDER BY proxy_id, worker_id, slug",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect()
        })?;
    let catalog = live_routes::load_catalog();
    for (slug, device_id) in links {
        let id_env = catalog
            .get(&slug)
            .and_then(|s| s.data().get("device_link").cloned())
            .map(|l| py_str(l.get("id_env")))
            .unwrap_or_default();
        if id_env.is_empty() {
            continue;
        }
        let deployed = deployed_env_values(store, &slug, &id_env)?;
        let derived: BTreeSet<String> = deployed
            .iter()
            .filter_map(|o| derive_device_id(o, &format!("p{proxy_id}")))
            .collect();
        if !derived.contains(&device_id) {
            continue;
        }
        // `_device_still_deployed`.
        let still = deployed.contains(&device_id)
            || copies.iter().any(|(pid, s)| {
                *s == slug
                    && deployed.iter().any(|o| {
                        derive_device_id(o, &format!("p{pid}")).as_deref()
                            == Some(device_id.as_str())
                    })
            });
        if !still {
            store.with_connection(|conn| {
                conn.execute(
                    "DELETE FROM pending_device_links WHERE slug = ?1 AND device_id = ?2",
                    params![slug, device_id],
                )
            })?;
        }
    }
    Ok(())
}

/// Port of `app/main.py:api_delete_proxy` (`DELETE /api/proxies/{proxy_id}`).
async fn delete_proxy(
    State(state): State<ProxyState>,
    Path(raw): Path<String>,
    tr: Tr,
) -> Response {
    let proxy_id = match path_id(&raw) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if let Err(resp) = proxy_or_404(&state.store, proxy_id, tr) {
        return resp;
    }
    let result = {
        let _proxy_lock = state.proxies.lock(proxy_id).await;
        let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        state.store.with_connection_mut(|conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let copies = {
                let mut stmt =
                    tx.prepare("SELECT removing_since FROM proxied_copies WHERE proxy_id = ?1")?;
                stmt.query_map(params![proxy_id], |r| r.get::<_, Option<String>>(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            if !copies.is_empty() {
                let all_removing = copies
                    .iter()
                    .all(|c| c.as_deref().is_some_and(|s| !s.is_empty()));
                tx.commit()?;
                return Ok(Some(all_removing));
            }
            tx.execute(
                "DELETE FROM proxied_copies WHERE proxy_id = ?1",
                params![proxy_id],
            )?;
            tx.execute("DELETE FROM proxies WHERE id = ?1", params![proxy_id])?;
            tx.commit()?;
            Ok::<_, rusqlite::Error>(None)
        })
    };
    match result {
        Err(_) => return internal_error(),
        Ok(Some(true)) => {
            return detail(
                StatusCode::CONFLICT,
                tr.s("api.copies_through_proxy_still_being"),
            );
        }
        Ok(Some(false)) => {
            return detail(
                StatusCode::CONFLICT,
                tr.s("api.remove_copies_running_through_proxy"),
            );
        }
        Ok(None) => {}
    }
    if drop_copy_device_links(&state.store, proxy_id).is_err() {
        return internal_error();
    }
    Json(json!({ "status": "deleted" })).into_response()
}

// ---------------------------------------------------------------------------
// GET /api/proxies/{id}/copies/needs
// ---------------------------------------------------------------------------

fn docker_of(svc: &Value) -> Value {
    svc.get("docker")
        .filter(|d| truthy(Some(d)))
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// `proxies._caps`.
fn caps(values: Option<&Value>) -> BTreeSet<String> {
    values
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|c| {
                    let up = c.to_uppercase();
                    up.strip_prefix("CAP_")
                        .map_or_else(|| up.clone(), str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `{str(d).split(":")[0].rstrip("/") for d in devices}`.
fn devices(docker: &Value) -> BTreeSet<String> {
    docker
        .get("devices")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|d| {
                    let s = py_display(d);
                    s.split(':')
                        .next()
                        .unwrap_or("")
                        .trim_end_matches('/')
                        .to_owned()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn host_folder(source: &str) -> bool {
    source.starts_with(['/', '.', '~', '$'])
}

fn volume_sources(docker: &Value) -> Vec<String> {
    docker
        .get("volumes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|v| v.split(':').next().unwrap_or("").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// `gpu.spec_of(svc) is not None`.
fn has_gpu(docker: &Value) -> bool {
    let Some(block) = docker.get("gpu").and_then(Value::as_object) else {
        return false;
    };
    if !block
        .get("vendor")
        .and_then(Value::as_str)
        .is_some_and(|v| GPU_VENDORS.contains(&v))
    {
        return false;
    }
    match block.get("count") {
        None => true,
        Some(Value::String(s)) => s == "all",
        Some(Value::Number(n)) => n.as_i64() == Some(1) && n.is_i64(),
        _ => false,
    }
}

/// `proxies.refusal(svc, kind=kind)`.
fn refusal(tr: Tr, svc: &Value, kind: Option<&str>) -> Option<String> {
    let docker = docker_of(svc);
    let name = [svc.get("name"), svc.get("slug")]
        .into_iter()
        .map(py_str)
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| "This service".to_owned());
    let reqs = svc.get("requirements").cloned().unwrap_or(Value::Null);
    for (field, plain, sourced) in [
        (
            "container_prohibited",
            "api.terms_forbid_container",
            "api.terms_forbid_container_source",
        ),
        (
            "proxy_prohibited",
            "api.terms_forbid_proxy",
            "api.terms_forbid_proxy_source",
        ),
    ] {
        let prohibited = reqs.get(field);
        if truthy(prohibited) {
            let source = prohibited
                .and_then(|p| p.get("source"))
                .filter(|s| truthy(Some(s)));
            return Some(match source {
                Some(src) => tr.t(sourced, json!({ "name": name, "source": py_display(src) })),
                None => tr.t(plain, json!({ "name": name })),
            });
        }
    }
    let p = json!({ "name": name });
    if docker.get("network_mode").and_then(Value::as_str) == Some("host") {
        return Some(tr.t("api.uses_host_s_network_cannot", p));
    }
    if truthy(docker.get("ports")) {
        return Some(tr.t("api.publishes_port_host_which_proxied", p));
    }
    if volume_sources(&docker).iter().any(|s| host_folder(s)) {
        return Some(tr.t("api.keeps_data_host_folder", p));
    }
    if has_gpu(&docker) {
        return Some(tr.t("api.needs_machine_s_gpu_which", p));
    }
    let devs = devices(&docker);
    if devs.iter().any(|d| d != "/dev/net/tun")
        || docker.get("serial_devices") == Some(&Value::Bool(true))
    {
        return Some(tr.t("api.needs_device_host_which_proxied", p));
    }
    let risky: Vec<String> = caps(docker.get("cap_add"))
        .into_iter()
        .filter(|c| c == "SYS_ADMIN" || c == "ALL")
        .collect();
    if !risky.is_empty() {
        return Some(tr.t(
            "api.asks_reaches_past_namespace",
            json!({ "name": name, "risky": risky.join(", ") }),
        ));
    }
    if truthy(docker.get("udp_port_range")) && matches!(kind, Some("socks5" | "http")) {
        return Some(tr.t("api.udp_needs_tailscale", p));
    }
    None
}

/// `proxies.acknowledgements(svc)`.
fn acknowledgements(svc: &Value) -> Vec<&'static str> {
    let docker = docker_of(svc);
    let caps = caps(docker.get("cap_add"));
    let needs = |key: &str| match key {
        "net_admin" => caps.contains("NET_ADMIN"),
        "net_raw" => caps.contains("NET_RAW"),
        "tun_device" => devices(&docker).contains("/dev/net/tun"),
        "no_inbound" => truthy(docker.get("udp_port_range")),
        _ => truthy(svc.get("requirements").and_then(|r| r.get("proxy_risk"))),
    };
    ACK_KEYS.iter().copied().filter(|k| needs(k)).collect()
}

/// `egress.devices_per_ip_limit(svc)`.
fn devices_per_ip(svc: &Value) -> Value {
    match svc
        .get("requirements")
        .and_then(|r| r.get("devices_per_ip"))
    {
        None | Some(Value::Null) | Some(Value::Bool(_)) => Value::Null,
        Some(v) => py_int(v)
            .filter(|n| *n >= 0)
            .map_or(Value::Null, |n| json!(n)),
    }
}

/// The volumes a copy gets from this worker's record, or the refusal 3.x gives.
fn record_volumes(
    tr: Tr,
    svc: &Value,
    slug: &str,
    recorded: &Value,
    proxy_id: i64,
) -> Result<Vec<String>, String> {
    let name = match py_str(svc.get("name")) {
        n if n.is_empty() => slug.to_owned(),
        n => n,
    };
    let malformed = || {
        tr.t(
            "api.deploy_worker_first_proxied_copy",
            json!({ "name": name }),
        )
    };
    let volumes = match recorded.get("volumes") {
        None | Some(Value::Null) => Map::new(),
        Some(v) if !truthy(Some(v)) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(malformed()),
    };
    for source in volumes.keys() {
        if host_folder(source) {
            return Err(format!("{name}: {}", tr.s("err.proxies.copy_host_folder")));
        }
        let copy = format!("{source}-p{proxy_id}");
        if volumes.contains_key(&copy) {
            return Err(format!(
                "{name}: {}",
                tr.t("err.proxies.copy_volume_taken", json!({ "volume": copy }))
            ));
        }
    }
    if volumes.values().any(|m| !m.is_object()) {
        return Err(malformed());
    }
    Ok(volumes.keys().map(|s| format!("{s}-p{proxy_id}")).collect())
}

/// `proxies.same_exit_sources(workers, slug, exit_ip, itself)`.
fn same_exit_sources(
    store: &ServerStore,
    slug: &str,
    exit_ip: Option<&Value>,
    itself: Option<(i64, i64)>,
) -> Result<Vec<Value>, rusqlite::Error> {
    let Some(ip) = exit_ip.map(|v| py_str(Some(v))).and_then(|s| public_ip(&s)) else {
        return Ok(Vec::new());
    };
    let workers = list_workers(store)?;
    let apps = worker_apps(store)?;
    let mut found = Vec::new();
    for w in &workers {
        let info = system_info(w);
        let name = if w.name.is_empty() {
            w.id.to_string()
        } else {
            w.name.clone()
        };
        let egress = info
            .get("egress_ip")
            .map(|v| py_str(Some(v)))
            .and_then(|s| public_ip(&s));
        let running = parse_json_list(&w.containers_json).iter().any(|c| {
            c.is_object()
                && container_slug(c) == slug
                && py_display(&c.get("status").cloned().unwrap_or(json!(""))).to_lowercase()
                    == "running"
        }) || parse_json_list(apps.get(&w.id).map_or("[]", String::as_str))
            .iter()
            .any(|a| a.is_object() && truthy(a.get("running")) && container_slug(a) == slug);
        if egress.as_deref() == Some(ip.as_str()) && running {
            found.push(json!({ "worker_id": w.id, "worker_name": name, "proxy_id": null }));
        }
        for entry in proxied_entries(&info) {
            let pid = entry.get("proxy_id").cloned().unwrap_or(Value::Null);
            if let Some((wid, iid)) = itself
                && w.id == wid
                && pid.as_i64() == Some(iid)
            {
                continue;
            }
            let entry_ip = entry
                .get("exit_ip")
                .map(|v| py_str(Some(v)))
                .and_then(|s| public_ip(&s));
            if container_slug(&entry) == slug
                && py_display(&entry.get("status").cloned().unwrap_or(Value::Null)) == "running"
                && entry_ip.as_deref() == Some(ip.as_str())
            {
                found.push(json!({ "worker_id": w.id, "worker_name": name, "proxy_id": pid }));
            }
        }
    }
    Ok(found)
}

/// Port of `app/main.py:api_proxied_copy_needs`.
async fn get_proxied_copy_needs(
    State(state): State<ProxyState>,
    Path(raw): Path<String>,
    RawQuery(query): RawQuery,
    tr: Tr,
) -> Response {
    let store = &state.store;
    let mut errors = Vec::new();
    let proxy_id = parse_query_int(&raw);
    if proxy_id.is_none() {
        errors.push(issue(
            json!(["path", "proxy_id"]),
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
            None,
        ));
    }
    let slug = query_last(query.as_deref(), "slug");
    if slug.is_none() {
        errors.push(missing(json!(["query", "slug"]), None));
    }
    let worker_raw = query_last(query.as_deref(), "worker_id");
    let worker_id = worker_raw.as_deref().map(parse_query_int);
    if worker_id == Some(None) {
        errors.push(issue(
            json!(["query", "worker_id"]),
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
            None,
        ));
    }
    if !errors.is_empty() {
        return validation(errors);
    }
    let (Some(proxy_id), Some(slug)) = (proxy_id, slug) else {
        return internal_error();
    };
    let worker_id = worker_id.flatten();
    let proxy = match proxy_or_404(store, proxy_id, tr) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let svc = match live_routes::load_catalog().get(&slug) {
        Some(s) => s.data().clone(),
        None => match load_custom_service(store, &slug) {
            Ok(Some(def)) => as_service(&slug, &def, false),
            Ok(None) => {
                return detail(
                    StatusCode::NOT_FOUND,
                    tr.t("api.service_not_found", json!({ "slug": slug })),
                );
            }
            Err(resp) => return resp,
        },
    };
    let kind = proxy.definition.get("kind").and_then(Value::as_str);
    let mut refused = refusal(tr, &svc, kind);
    let mut volumes: Vec<String> = Vec::new();
    if refused.is_none() {
        let recorded = match worker_id {
            Some(wid) => match store.get_deployment_spec(&slug, wid) {
                Ok(r) => r.filter(|r| truthy(Some(r))),
                Err(_) => return internal_error(),
            },
            None => None,
        };
        match recorded {
            Some(rec) => match record_volumes(tr, &svc, &slug, &rec, proxy_id) {
                Ok(v) => volumes = v,
                Err(why) => refused = Some(why),
            },
            None => {
                volumes = volume_sources(&docker_of(&svc))
                    .into_iter()
                    .filter(|s| !host_folder(s))
                    .map(|s| format!("{s}-p{proxy_id}"))
                    .collect();
            }
        }
    }
    let risk = svc.get("requirements").and_then(|r| r.get("proxy_risk"));
    let risk_source = match risk {
        Some(Value::Object(r)) => py_str(r.get("source")),
        _ => String::new(),
    };
    let mut same_exit = Vec::new();
    if refused.is_none() && !truthy(proxy.definition.get("rotating")) {
        let itself = worker_id.map(|w| (w, proxy_id));
        match same_exit_sources(store, &slug, proxy.state.get("last_exit_ip"), itself) {
            Ok(found) => same_exit = found,
            Err(_) => return internal_error(),
        }
    }
    let name = match py_str(svc.get("name")) {
        n if n.is_empty() => slug.clone(),
        n => n,
    };
    let none = refused.is_some();
    Json(json!({
        "refusal": refused,
        "needs": if none { Vec::new() } else { acknowledgements(&svc) },
        "volumes": if none { Vec::new() } else { volumes },
        "name": name,
        "risk_source": risk_source,
        "same_exit": same_exit,
        "devices_per_ip": devices_per_ip(&svc),
    }))
    .into_response()
}

pub fn routes(store: Arc<ServerStore>, fixed_now: Option<DateTime<Utc>>) -> Router {
    routes_with_locks(store, fixed_now, Arc::default())
}

pub(crate) fn routes_with_locks(
    store: Arc<ServerStore>,
    fixed_now: Option<DateTime<Utc>>,
    proxies: Arc<crate::worker_routes::proxy::Locks>,
) -> Router {
    Router::new()
        // GET /api/proxies is mounted by `network_routes`.
        .route("/api/proxies", axum::routing::post(create_proxy))
        .route("/api/proxies/import", axum::routing::post(import_proxies))
        // PATCH /api/proxies/{proxy_id} is mounted by `worker_routes`.
        .route(
            "/api/proxies/{proxy_id}",
            axum::routing::delete(delete_proxy),
        )
        .route(
            "/api/proxies/{proxy_id}/copies/needs",
            get(get_proxied_copy_needs),
        )
        .with_state(ProxyState {
            store,
            fixed_now,
            proxies,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worker's reader (crates/tunnel-spec) passes the same files.
    #[test]
    fn every_wireguard_file_is_read_or_refused_with_its_reason() {
        let cases: Value = serde_json::from_str(include_str!(
            "../../../crates/tunnel-spec/tests/fixtures/wireguard_files.json"
        ))
        .unwrap();
        let file = cases["file"].as_str().unwrap();
        let edited = |case: &Value| {
            let old = case["replace"].as_str().unwrap();
            assert_eq!(file.matches(old).count(), 1, "{old}");
            file.replace(old, case["with"].as_str().unwrap())
        };
        for case in cases["accepted"].as_array().unwrap() {
            let text = edited(case);
            for text in [format!("\u{feff}{}", text.replace('\n', "\r\n")), text] {
                let got = parse_wireguard(Tr::EN, &text).map(|wg| wg.summary());
                assert_eq!(got, Ok(case["summary"].clone()), "{text}");
            }
        }
        let refusal = |text: &str| parse_wireguard(Tr::EN, text).map(|wg| wg.summary());
        for case in cases["refused"].as_array().unwrap() {
            let key = format!("err.vpn_config.{}", case["code"].as_str().unwrap());
            let wanted = Tr::EN.t(&key, case["params"].clone());
            assert_eq!(refusal(&edited(case)), Err(wanted), "{}", case["with"]);
        }
        let too_long = format!("{file}{}", "#".repeat(WG_MAX_BYTES));
        for (text, wanted) in [
            ("   \n", Tr::EN.s("err.vpn_config.empty")),
            (
                file.split("[Peer]").next().unwrap(),
                Tr::EN.s("err.vpn_config.one_peer"),
            ),
            (
                &too_long,
                Tr::EN.t("err.vpn_config.too_long", json!({"n": WG_MAX_BYTES})),
            ),
        ] {
            assert_eq!(refusal(text), Err(wanted));
        }
    }

    /// The single line of `text`, read where a line without a type is SOCKS5.
    #[track_caller]
    fn one(text: &str) -> Line {
        let mut lines = parse_lines(Tr::EN, text, "socks5").unwrap();
        assert_eq!(lines.len(), 1);
        lines.remove(0)
    }

    /// Sellers write a proxy in many ways, and a wrong guess sends the password to another host.
    #[test]
    fn a_proxy_line_is_read_in_the_only_way_that_makes_sense() {
        for (text, host, port, user, password) in [
            (
                "alice:12345:proxy.example.com:8080",
                "proxy.example.com",
                8080,
                "alice",
                "12345",
            ),
            (
                "1.2.3.4:1080:me:p@ssword",
                "1.2.3.4",
                1080,
                "me",
                "p@ssword",
            ),
            (
                "1.2.3.4:1080:a@example.com:8080",
                "1.2.3.4",
                1080,
                "a@example.com",
                "8080",
            ),
            ("1.2.3.4:1080:me:pa,ss", "1.2.3.4", 1080, "me", "pa,ss"),
            ("me:pa ss@1.2.3.4:1080", "1.2.3.4", 1080, "me", "pa ss"),
            (
                "me:p@ss:w@rd@gate.example.net:7000",
                "gate.example.net",
                7000,
                "me",
                "p@ss:w@rd",
            ),
            // After the third separator the rest is the password.
            (
                "gate.example.net,7000,me,pa,ss",
                "gate.example.net",
                7000,
                "me",
                "pa,ss",
            ),
            (
                "gate.example.net 7000 me pa ss",
                "gate.example.net",
                7000,
                "me",
                "pa ss",
            ),
            (
                "gate.example.net\t7000\tme\tpa\tss",
                "gate.example.net",
                7000,
                "me",
                "pa\tss",
            ),
        ] {
            let line = one(text);
            assert_eq!(line.error, "", "{text}");
            assert_eq!((line.host.as_str(), line.port), (host, port), "{text}");
            assert_eq!(
                (line.username.as_str(), line.password.as_str()),
                (user, password),
                "{text}"
            );
        }
        for text in [
            "user.name:12345:proxy.example.com:8080",
            "alice.example:1234:pw@gate.example.net:8080",
        ] {
            let line = one(text);
            assert_eq!(line.error, Tr::EN.s("err.proxy_import.ambiguous_shape"));
            assert!(line.host.is_empty() && line.username.is_empty(), "{text}");
        }
    }

    #[test]
    fn any_password_survives_every_way_to_write_it() {
        let signs: Vec<char> = "abXY019/@:'\"$!%^&*()[]{}<>?=+~`|\\;-_.".chars().collect();
        let mut seed = 4u32;
        let mut next = |below: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % below
        };
        let hidden = |text: &str| -> String { text.bytes().map(|b| format!("%{b:02X}")).collect() };
        for case in 0..300 {
            let length = 1 + next(24);
            let password: String = (0..length).map(|_| signs[next(signs.len())]).collect();
            let user = format!("u_{}", next(1000));
            let encoded = format!("{}:{}", hidden(&user), hidden(&password));
            for (way, text) in [
                format!("socks5://{encoded}@gate.example.net:7000"),
                format!("http://{encoded}@gate.example.net:7000"),
                format!("{user}:{password}@gate.example.net:7000"),
                format!("203.0.113.9:7000:{user}:{password}"),
            ]
            .into_iter()
            .enumerate()
            {
                let line = one(&text);
                assert_eq!(
                    (line.error.as_str(), &line.username, &line.password),
                    ("", &user, &password),
                    "case {case}, way {way}"
                );
            }
        }
    }

    #[test]
    fn a_pasted_list_has_limits_and_finds_the_line_that_is_there_twice() {
        let read = |text: &str| parse_lines(Tr::EN, text, "socks5");
        let list =
            |n: usize| -> String { (0..n).map(|i| format!("a.example:{}\n", i + 1)).collect() };
        assert_eq!(read(&list(MAX_LINES)).unwrap().len(), MAX_LINES);
        assert!(read(&list(MAX_LINES + 1)).is_err());
        assert!(read(&"x".repeat(MAX_CHARS + 1)).is_err());
        // A comment is no line, but the numbers are the ones of the pasted text.
        let commented = format!("{}a.example:1", "# c\n".repeat(MAX_LINES));
        assert_eq!(read(&commented).unwrap()[0].number, MAX_LINES + 1);

        let same =
            read("socks5://u:p@gate.example.net:7000\nhttp://u:p@GATE.example.net:7000").unwrap();
        assert_eq!(same[1].duplicate_of_line, Some(1));
        // One gateway gives another exit for another session, in the user name or the password.
        let sessions = ["u-sid-a:p", "u-sid-b:p", "u:p_session-01", "u:p_session-02"]
            .map(|login| format!("gate.example.net:7000:{login}"))
            .join("\n");
        assert!(read(&sessions).unwrap().iter().all(Line::ok));
    }

    /// The page shows the lines it refuses, and a refused line can hold a password anywhere.
    #[test]
    fn a_refused_line_shows_nothing_of_itself() {
        for text in [
            "sk_live_TOKEN123@gate.example.net:8080",
            "buyer pa55word:8080",
            "buyer:pa55word",
            "https://buyer:pa55word@gate.example.net:443",
            "gate.example.net:x:buyer:pa55word",
        ] {
            let line = one(text);
            assert!(!line.error.is_empty(), "{text}");
            let view = line.view().to_string();
            for part in ["TOKEN123", "pa55word", "buyer", "sk_live"] {
                assert!(!view.contains(part), "{text}: {view}");
            }
        }
    }

    #[test]
    fn every_imported_proxy_gets_a_name_of_its_own() {
        let names = |text: &str, prefix: &str, taken: &[&str]| -> Vec<String> {
            let lines = parse_lines(Tr::EN, text, "socks5").unwrap();
            let taken = taken.iter().map(|n| (*n).to_owned()).collect();
            let found = line_names(&lines, prefix, &taken);
            lines.iter().map(|l| found[&l.number].clone()).collect()
        };
        let three = "a.example:1\nb.example:2\na.example:1:u:p";
        assert_eq!(
            names(three, "", &[]),
            ["a.example:1", "b.example:2", "a.example:1 #2"]
        );
        assert_eq!(names(three, " isp ", &[]), ["isp 1", "isp 2", "isp 3"]);
        // A stored name is skipped, however it is written.
        assert_eq!(
            names(three, "isp", &["ISP 1", "isp 3"]),
            ["isp 2", "isp 4", "isp 5"]
        );
        assert_eq!(
            names(three, "", &["a.example:1"]),
            ["a.example:1 #2", "b.example:2", "a.example:1 #3"]
        );
        // A long host is cut, and its number stays.
        let host = format!("{}.{}.example.net", "a".repeat(40), "b".repeat(29));
        let long: Vec<String> = (0..3).map(|n| format!("{host}:8080:user{n}:pw")).collect();
        let stored: String = format!("{host}:8080").chars().take(80).collect();
        let found = names(&long.join("\n"), "", &[&stored]);
        for (name, end) in found.iter().zip([" #2", " #3", " #4"]) {
            assert!(name.ends_with(end), "{name}");
            assert_eq!(name.chars().count(), 80, "{name}");
        }
    }

    #[test]
    fn derived_device_ids_match_3x() {
        // hashlib.shake_256(b"abcdef12-p1").hexdigest(4), and the upper-case id
        // keeps its case: shake_256(b"ABCDEF12-p1").hexdigest(4).upper().
        assert_eq!(
            derive_device_id("abcdef12", "p1").as_deref(),
            Some("91174da1")
        );
        assert_eq!(
            derive_device_id("abcdef12", "p2").as_deref(),
            Some("6daf7dee")
        );
        assert_eq!(
            derive_device_id("ABCDEF12", "p1").as_deref(),
            Some("40D537EB")
        );
        assert_eq!(derive_device_id("xyz", "p1"), None);
        assert_eq!(derive_device_id("", "p1"), None);
    }

    #[test]
    fn unquote_matches_python() {
        assert_eq!(unquote("user%40mail"), "user@mail");
        assert_eq!(unquote("p%3Ass"), "p:ss");
        assert_eq!(unquote("100%"), "100%");
        assert_eq!(unquote("%zz"), "%zz");
    }

    #[tokio::test]
    async fn delete_proxy_waits_for_shared_proxy_lock() {
        use axum::body::Body;
        use axum::http::Request;
        use cashpilot_store_server::OpenOptions;
        use tower::ServiceExt;

        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let store = Arc::new(store);
        let def_enc = store
            .fernet()
            .encrypt_value(
                &json!({"name":"p","kind":"socks5","host":"198.51.100.1","port":1080}).to_string(),
            )
            .unwrap();
        let pid: i64 = store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO proxies (definition_encrypted, state) VALUES (?1, '{}')",
                    [def_enc],
                )?;
                Ok::<_, rusqlite::Error>(c.last_insert_rowid())
            })
            .unwrap();

        let locks = Arc::new(crate::worker_routes::proxy::Locks::default());
        let app = routes_with_locks(store.clone(), None, locks.clone());

        let held = locks.lock(pid).await;
        let del = tokio::spawn({
            let app = app.clone();
            async move {
                app.oneshot(
                    Request::builder()
                        .method("DELETE")
                        .uri(format!("/api/proxies/{pid}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
            }
        });

        // While the proxy lock is held, delete_proxy must not complete.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert!(
            !del.is_finished(),
            "delete_proxy must wait on the shared proxy lock"
        );

        // Simulate a copy-add recording its row before releasing the proxy lock.
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO proxied_copies (proxy_id, worker_id, slug, acknowledged) VALUES (?1, 1, 'honeygain', '[]')",
                    [pid],
                )
            })
            .unwrap();
        drop(held);

        let resp = del.await.unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
    }
}
