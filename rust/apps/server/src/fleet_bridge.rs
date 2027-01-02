//! Authenticated fleet/worker ingestion bridge mounting `heartbeat_api::routes_v4`
//! (`receive_v4`) behind real fleet/per-worker key authentication on both 8080 and 8443 TLS.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, Mutex, OnceLock},
};

use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::post,
};
use cashpilot_earnings::Day;
use cashpilot_fleet::{
    refusal,
    worker::{Account, Heartbeat, Registry},
};
use cashpilot_fleet_tls::FleetPeer;
use cashpilot_heartbeat_api::{ActivityMode, AuthKeyKind, Caller as HeartbeatCaller};
use cashpilot_i18n::Catalog;
use cashpilot_server_auth::{
    AuthState, WorkerPrincipal, parse_utc_timestamp, request_messages, require_worker_auth,
};
use cashpilot_store_server::{MoveWorkerOutcome, ServerStore};
use chrono::{DateTime, NaiveDate, Utc};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::fleet_links::{self, Caller, Refusal, SharedKey};

/// 24-hour window in which an unconfirmed worker may still present the shared key
/// (`app/main.py:WORKER_KEY_CONFIRM_WINDOW`).
pub const WORKER_KEY_CONFIRM_WINDOW_SECS: i64 = 24 * 3600;
const MAX_EARNINGS_IMPORT_BATCH: usize = 2000;

/// Pure enrollment state matching `app/main.py:enrollment_state`.
/// Returns `"confirmed"`, `"pending"`, or `"incomplete"`.
pub fn enrollment_state(
    key_issued_at: Option<&str>,
    confirmed: bool,
    now: DateTime<Utc>,
) -> &'static str {
    if confirmed {
        return "confirmed";
    }
    let Some(raw) = key_issued_at.map(str::trim).filter(|s| !s.is_empty()) else {
        return "pending";
    };
    let Some(issued) = parse_utc_timestamp(raw) else {
        return "pending";
    };
    if (now - issued).num_seconds() <= WORKER_KEY_CONFIRM_WINDOW_SECS {
        "pending"
    } else {
        "incomplete"
    }
}

/// 32 lowercase hex characters (`app/enrollment.py:client_id_ok`).
fn client_id_ok(cid: &str) -> bool {
    cid.len() == 32 && cid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Match 3.x `app/placement.py:is_android`:
/// `info.get("device_type") == "android" or str(info.get("os") or "").strip().lower() == "android"`.
pub(crate) fn is_phone_system_info(si: Option<&Value>) -> bool {
    let Some(si) = si else {
        return false;
    };
    si.get("device_type").and_then(Value::as_str) == Some("android")
        || si
            .get("os")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("android"))
}

/// Match 3.x `app/placement.py:is_desktop` (with `is_android` precedence).
pub(crate) fn is_desktop_system_info(si: Option<&Value>) -> bool {
    let Some(si) = si else {
        return false;
    };
    !is_phone_system_info(Some(si))
        && si.get("device_type").and_then(Value::as_str) == Some("desktop")
}

/// Match 3.x `app/egress.py:public_ip` + `app/main.py:_fleet_exits` IPv4-only filter.
/// Unwraps IPv6-mapped (`::ffff:a.b.c.d`) and deprecated IPv4-compatible (`::a.b.c.d`)
/// forms, and rejects non-global / private / loopback / CGNAT / multicast / reserved ranges.
pub(crate) fn public_ipv4(value: Option<&Value>) -> Option<String> {
    let text = value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let addr: IpAddr = text.parse().ok()?;
    let v4 = match addr {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                mapped
            } else {
                let bits = u128::from(v6);
                if bits >> 32 == 0 && bits > 1 {
                    Ipv4Addr::from((bits & 0xFFFF_FFFF) as u32)
                } else {
                    return None;
                }
            }
        }
    };
    if !is_global_public_ipv4(v4) {
        return None;
    }
    Some(v4.to_string())
}

fn is_global_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0 // 0.0.0.0/8 unspecified
        || a == 10 // 10.0.0.0/8 private
        || (a == 100 && (b & 0b1100_0000) == 64) // 100.64.0.0/10 CGNAT / tailnet
        || a == 127 // 127.0.0.0/8 loopback
        || (a == 169 && b == 254) // 169.254.0.0/16 link-local
        || (a == 172 && (16..=31).contains(&b)) // 172.16.0.0/12 private
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 IETF protocol assignments
        || (a == 192 && b == 0 && c == 2) // 192.0.2.0/24 TEST-NET-1
        || (a == 192 && b == 168) // 192.168.0.0/16 private
        || (a == 198 && (b == 18 || b == 19)) // 198.18.0.0/15 benchmarking
        || (a == 198 && b == 51 && c == 100) // 198.51.100.0/24 TEST-NET-2
        || (a == 203 && b == 0 && c == 113) // 203.0.113.0/24 TEST-NET-3
        || a >= 224) // 224.0.0.0/4 multicast + 240.0.0.0/4 reserved/broadcast
}

/// Port of `app/main.py:_fleet_exits`: collect sorted public IPv4 exits across all
/// non-phone workers, remembering each box's last known public IPv4 across transient
/// lookup misses and pruning removed boxes. Returns `None` when the fleet table
/// cannot be read so the caller emits JSON `null` (never `[]`).
fn compute_fleet_exits_from_conn(
    conn: &rusqlite::Connection,
    last_exits: &mut HashMap<i64, String>,
) -> Option<Vec<String>> {
    let mut stmt = conn
        .prepare("SELECT id, COALESCE(system_info, '{}') FROM workers")
        .ok()?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .ok()?;
    let mut workers = Vec::new();
    for row in rows {
        workers.push(row.ok()?);
    }

    let mut found = BTreeSet::new();
    let mut present = BTreeSet::new();
    for (wid, sys_info_raw) in workers {
        let Ok(info) = serde_json::from_str::<Value>(&sys_info_raw) else {
            continue;
        };
        if !info.is_object() || is_phone_system_info(Some(&info)) {
            continue;
        }
        present.insert(wid);
        if let Some(ip) = public_ipv4(info.get("egress_ip")) {
            last_exits.insert(wid, ip.clone());
            found.insert(ip);
        } else if let Some(prev) = last_exits.get(&wid) {
            found.insert(prev.clone());
        }
    }
    last_exits.retain(|wid, _| present.contains(wid));
    Some(found.into_iter().collect())
}

fn compute_fleet_exits(store: &ServerStore) -> Option<Vec<String>> {
    static LAST_FLEET_EXITS: OnceLock<Mutex<HashMap<String, HashMap<i64, String>>>> =
        OnceLock::new();
    let caches = LAST_FLEET_EXITS.get_or_init(|| Mutex::new(HashMap::new()));
    let store_ptr = std::ptr::from_ref(store) as usize;
    store.with_connection(|conn| {
        let key = conn
            .path()
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("mem:{store_ptr}"));
        let mut guard = caches.lock().unwrap_or_else(|e| e.into_inner());
        let last_exits = guard.entry(key).or_default();
        compute_fleet_exits_from_conn(conn, last_exits)
    })
}

/// Strict lowercase UUID4 matching `app/earning_accounts.py:UUID4_PATTERN`.
fn is_uuid4(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    if b[8] != b'-' || b[13] != b'-' || b[18] != b'-' || b[23] != b'-' {
        return false;
    }
    if b[14] != b'4' || !matches!(b[19], b'8' | b'9' | b'a' | b'b') {
        return false;
    }
    b.iter()
        .enumerate()
        .all(|(i, &c)| matches!(i, 8 | 13 | 18 | 23) || matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// Resolve the services catalog and cache known service slugs.
pub(crate) fn known_catalog_slugs() -> &'static BTreeSet<String> {
    static SLUGS: OnceLock<BTreeSet<String>> = OnceLock::new();
    SLUGS.get_or_init(|| {
        crate::live_routes::load_catalog()
            .services()
            .iter()
            .map(|s| s.slug().to_owned())
            .collect()
    })
}

/// Build the standalone authenticated fleet router for the 8443 TLS listener.
/// Authenticates every request with `authenticate_worker_headers` before dispatching
/// to `heartbeat_api::routes_v4` (`receive_v4`) or `earnings-import`.
pub(crate) fn fleet_tls_router(auth: Arc<AuthState>) -> Router {
    Router::new()
        .route("/api/workers/heartbeat", post(handle_heartbeat_v4))
        .route("/api/workers/earnings-import", post(handle_earnings_import))
        .route("/api/workers/retire", post(handle_worker_retire))
        .with_state(auth.clone())
        .layer(middleware::from_fn_with_state(auth, require_worker_auth))
}

/// Worker ingestion routes for the 8080 UI listener (already behind `enforce_server_auth`,
/// which inserts `WorkerPrincipal`).
pub(crate) fn ui_worker_ingest_routes(auth: Arc<AuthState>) -> Router {
    Router::new()
        .route("/api/workers/heartbeat", post(handle_heartbeat_v4))
        .route("/api/workers/earnings-import", post(handle_earnings_import))
        .route("/api/workers/retire", post(handle_worker_retire))
        .route("/api/workers/{worker_id}/pair", post(fleet_links::pair))
        .route("/api/workers/{worker_id}/unpair", post(fleet_links::unpair))
        .with_state(auth)
}

const INVALID_API_KEY: &str = "api.invalid_api_key";
/// Desktop knows the English text of this key and the next one (`desktop-fleet/src/protocol.rs`).
const INVALID_WORKER_KEY: &str = "api.invalid_missing_per_worker_key";
const ENROLLMENT_NEVER_COMPLETED: &str = "api.enrollment_never_completed_worker_shared";
const ENROLL_TOKEN_REFUSED: &str = "api.enroll_token_refused";

/// A 401 with the text of the locale `key`.
fn unauthorized(messages: &Catalog, key: &str) -> Response {
    let detail = messages.t(key, &json!({}));
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"))],
        Json(json!({"detail": detail})),
    )
        .into_response()
}

fn random_worker_key() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).expect("CSPRNG failed");
    hex::encode(bytes)
}

#[derive(Debug, PartialEq, Eq)]
enum PersistErr {
    /// The locale key of the answer.
    Unauthorized(&'static str),
    /// The key is known, but not with this key pair.
    Link(Refusal),
    Internal,
}

impl From<Refusal> for PersistErr {
    fn from(refusal: Refusal) -> Self {
        Self::Link(refusal)
    }
}

impl From<rusqlite::Error> for PersistErr {
    fn from(_: rusqlite::Error) -> Self {
        Self::Internal
    }
}

/// Whether an enrollment token enrolled `client_id`. A read that fails is an error, never "no".
fn enrolled_by_token(conn: &rusqlite::Connection, client_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM enrollment_tokens WHERE client_id = ?1)",
        [client_id],
        |r| r.get(0),
    )
}

/// A worker with no `CASHPILOT_WORKER_NAME` reports its container ID, which is new each
/// time the container is recreated. The stored name then stays (`app/database.py:upsert_worker`).
fn name_before_container_id(
    store: &ServerStore,
    client_id: &str,
    reported: &str,
) -> rusqlite::Result<Option<String>> {
    let is_container_id = reported.len() == 12
        && reported
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !is_container_id {
        return Ok(None);
    }
    store.with_connection(|conn| {
        conn.query_row(
            "SELECT name FROM workers WHERE client_id = ?1 AND COALESCE(name, '') != ''",
            [client_id],
            |r| r.get(0),
        )
        .optional()
    })
}

#[allow(clippy::too_many_arguments)]
fn persist_enroll_tx(
    store: &ServerStore,
    conn: &rusqlite::Connection,
    existing_row_id: Option<i64>,
    effective_cid: &str,
    display_name: &str,
    url: &str,
    now: DateTime<Utc>,
    now_sqlite: &str,
    containers_json: &str,
    apps_json: &str,
    system_info_json: &str,
    peer: Option<&FleetPeer>,
) -> Result<(i64, Option<String>), PersistErr> {
    // Atomic bootstrap enrollment under BEGIN IMMEDIATE: re-check current row state
    // so concurrent bootstrap heartbeats never overwrite an already-issued key and
    // instead receive the same pending key while the confirm window is open.
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|_| PersistErr::Internal)?;
    let tx_res = (|| -> Result<(i64, Option<String>), PersistErr> {
        let token_bound =
            enrolled_by_token(conn, effective_cid).map_err(|_| PersistErr::Internal)?;
        if token_bound {
            return Err(PersistErr::Unauthorized(INVALID_WORKER_KEY));
        }

        let current_row: Option<(i64, Option<String>, i64, Option<String>)> =
            if let Some(row_id) = existing_row_id {
                conn.query_row(
                    "SELECT id, api_key_enc, COALESCE(key_confirmed, 0), key_issued_at \
                     FROM workers WHERE id = ?1 AND client_id = ?2",
                    rusqlite::params![row_id, effective_cid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            } else {
                conn.query_row(
                    "SELECT id, api_key_enc, COALESCE(key_confirmed, 0), key_issued_at \
                     FROM workers WHERE client_id = ?1",
                    [effective_cid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            }
            .optional()
            .map_err(|_| PersistErr::Internal)?;

        match (existing_row_id, current_row) {
            (Some(_), None) => Err(PersistErr::Unauthorized(INVALID_WORKER_KEY)),
            (_, Some((row_id, key_enc, confirmed_int, key_issued_at))) => {
                // The row can be new since the key was checked: another box enrolled it.
                fleet_links::admit_shared_key(conn, row_id, peer, now)??;
                let existing_plain = key_enc
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .and_then(|enc| store.fernet().decrypt_value(enc).ok());
                if let Some(existing_key) = existing_plain {
                    if confirmed_int != 0 {
                        return Err(PersistErr::Unauthorized(INVALID_WORKER_KEY));
                    }
                    if enrollment_state(key_issued_at.as_deref(), false, now) != "pending" {
                        return Err(PersistErr::Unauthorized(ENROLLMENT_NEVER_COMPLETED));
                    }
                    let changed = conn
                        .execute(
                            "UPDATE workers SET name = ?1, url = ?2, last_heartbeat = ?3, \
                             containers = ?4, apps = ?5, system_info = ?6, status = 'online' \
                             WHERE id = ?7",
                            rusqlite::params![
                                display_name,
                                url,
                                now_sqlite,
                                containers_json,
                                apps_json,
                                system_info_json,
                                row_id,
                            ],
                        )
                        .map_err(|_| PersistErr::Internal)?;
                    if changed == 0 {
                        return Err(PersistErr::Unauthorized(INVALID_WORKER_KEY));
                    }
                    Ok((row_id, Some(existing_key)))
                } else {
                    let plain = random_worker_key();
                    let enc = store
                        .fernet()
                        .encrypt_value(&plain)
                        .map_err(|_| PersistErr::Internal)?;
                    let changed = conn
                        .execute(
                            "UPDATE workers SET name = ?1, url = ?2, last_heartbeat = ?3, \
                             containers = ?4, apps = ?5, system_info = ?6, status = 'online', \
                             api_key_enc = ?7, key_issued_at = ?8, key_confirmed = 0 \
                             WHERE id = ?9",
                            rusqlite::params![
                                display_name,
                                url,
                                now_sqlite,
                                containers_json,
                                apps_json,
                                system_info_json,
                                &enc,
                                now_sqlite,
                                row_id,
                            ],
                        )
                        .map_err(|_| PersistErr::Internal)?;
                    if changed == 0 {
                        return Err(PersistErr::Unauthorized(INVALID_WORKER_KEY));
                    }
                    Ok((row_id, Some(plain)))
                }
            }
            (None, None) => {
                fleet_links::may_enrol(conn, peer, now)??;
                let plain = random_worker_key();
                let enc = store
                    .fernet()
                    .encrypt_value(&plain)
                    .map_err(|_| PersistErr::Internal)?;
                match conn.execute(
                    "INSERT INTO workers (name, url, client_id, last_heartbeat, containers, apps, \
                     system_info, status, api_key_enc, key_issued_at, key_confirmed) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'online', ?8, ?9, 0)",
                    rusqlite::params![
                        display_name,
                        url,
                        effective_cid,
                        now_sqlite,
                        containers_json,
                        apps_json,
                        system_info_json,
                        &enc,
                        now_sqlite,
                    ],
                ) {
                    Ok(_) => {
                        let row_id = conn.last_insert_rowid();
                        fleet_links::enrolled(conn, row_id, peer, now)?;
                        Ok((row_id, Some(plain)))
                    }
                    Err(rusqlite::Error::SqliteFailure(e, _))
                        if e.code == rusqlite::ErrorCode::ConstraintViolation =>
                    {
                        Err(PersistErr::Unauthorized(INVALID_WORKER_KEY))
                    }
                    Err(_) => Err(PersistErr::Internal),
                }
            }
        }
    })();
    match tx_res {
        Ok(pair) => {
            if conn.execute_batch("COMMIT").is_err() {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(PersistErr::Internal);
            }
            Ok(pair)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// Port of `app/main.py:WorkerHeartbeat._mark_filtered_partial` + `_sanitize_entries`.
/// Drops non-object or blank-slug entries from `containers` and `apps`, and flags
/// `system_info.containers_listed = false` / `system_info.apps_listed = false` when
/// malformed entries were filtered out.
fn is_malformed_heartbeat_entry(item: &Value) -> bool {
    !item.is_object()
        || item
            .get("slug")
            .is_some_and(|s| !s.is_null() && !s.is_string())
}

fn is_valid_heartbeat_entry(item: &Value) -> bool {
    item.as_object()
        .and_then(|m| m.get("slug"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

/// Every state a worker reports for a container: Docker's seven, Podman's own three,
/// `stopped` and `unknown` from the phone and Desktop apps, and `missing` for a proxied
/// copy or its tunnel.
const CONTAINER_STATUSES: [&str; 13] = [
    "created",
    "running",
    "paused",
    "restarting",
    "removing",
    "exited",
    "dead",
    "configured",
    "initialized",
    "stopping",
    "stopped",
    "unknown",
    "missing",
];

/// Keep the fields the pages show in the form they expect: a known status word (any
/// other becomes `unknown`), and numbers for the stats and the copy number (anything
/// else becomes null, which reads as not measured, or as the first copy). A number
/// sent as text stays a number.
fn normalize_container_entry(item: &mut Value) {
    let Some(entry) = item.as_object_mut() else {
        return;
    };
    for key in ["status", "tunnel_status"] {
        if let Some(value) = entry.get_mut(key).filter(|v| !v.is_null()) {
            let word = value.as_str().unwrap_or("unknown").trim();
            let word = word.to_ascii_lowercase();
            // An empty word is a container Docker gave no state for.
            let known = word.is_empty() || CONTAINER_STATUSES.contains(&word.as_str());
            *value = json!(if known { word.as_str() } else { "unknown" });
        }
    }
    for key in ["cpu_percent", "memory_mb"] {
        if let Some(value) = entry.get_mut(key).filter(|v| !v.is_number()) {
            let number = value.as_str().and_then(|s| s.trim().parse::<f64>().ok());
            // `json!` writes null for a number that is not finite.
            *value = json!(number);
        }
    }
    if let Some(value) = entry.get_mut("instance").filter(|v| !v.is_number()) {
        let number = value.as_str().and_then(|s| s.trim().parse::<i64>().ok());
        *value = json!(number);
    }
}

fn sanitize_heartbeat_payload(payload: &mut Value) {
    let Some(obj) = payload.as_object_mut() else {
        return;
    };
    let bad_containers = obj
        .get("containers")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(is_malformed_heartbeat_entry));
    let bad_apps = obj
        .get("apps")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(is_malformed_heartbeat_entry));

    if let Some(arr) = obj.get_mut("containers").and_then(Value::as_array_mut) {
        arr.retain(is_valid_heartbeat_entry);
        arr.iter_mut().for_each(normalize_container_entry);
    }
    if let Some(arr) = obj
        .get_mut("system_info")
        .and_then(|info| info.get_mut("proxied"))
        .and_then(Value::as_array_mut)
    {
        arr.iter_mut().for_each(normalize_container_entry);
    }
    if let Some(arr) = obj.get_mut("apps").and_then(Value::as_array_mut) {
        arr.retain(is_valid_heartbeat_entry);
    }

    if (bad_containers || bad_apps)
        && (!obj.contains_key("system_info")
            || obj.get("system_info").is_some_and(Value::is_object))
    {
        let sys_info = obj
            .entry("system_info".to_owned())
            .or_insert_with(|| json!({}));
        if let Some(si_map) = sys_info.as_object_mut() {
            if bad_containers {
                si_map.insert("containers_listed".to_owned(), json!(false));
            }
            if bad_apps {
                si_map.insert("apps_listed".to_owned(), json!(false));
            }
        }
    }

    if let Some(si_map) = obj.get_mut("system_info").and_then(Value::as_object_mut)
        && let Some(raw_miners) = si_map.get("miners")
    {
        let sanitized = cashpilot_fleet_summary_api::miners::sanitize_snapshot(raw_miners)
            .unwrap_or(Value::Null);
        si_map.insert("miners".to_owned(), sanitized);
    }
}

fn apply_fleet_exits_to_reply(
    map: &mut serde_json::Map<String, Value>,
    fleet_exits: Option<Option<Vec<String>>>,
) {
    match fleet_exits {
        None => {
            map.remove("fleet_exits");
        }
        Some(Some(exits)) => {
            map.insert("fleet_exits".to_owned(), json!(exits));
        }
        Some(None) => {
            map.insert("fleet_exits".to_owned(), Value::Null);
        }
    }
}

fn load_registry_from_store(store: &ServerStore) -> (Registry, Account) {
    let mut next_id = 1i64;
    let mut existing: Vec<(i64, String, String, String, String)> = Vec::new();
    store.with_connection(|conn| {
        if let Ok(max_id) =
            conn.query_row("SELECT COALESCE(MAX(id), 0) FROM workers", [], |r| {
                r.get::<_, i64>(0)
            })
        {
            next_id = max_id + 1;
        }
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, name, COALESCE(url, ''), COALESCE(client_id, name), COALESCE(system_info, '{}') FROM workers ORDER BY id",
        ) && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        }) {
            existing.extend(rows.flatten());
        }
    });

    let mut registry = Registry::new(next_id.max(1) as u64);
    let account = Account {
        measured_usd: BTreeMap::new(),
        shared: BTreeSet::new(),
    };
    for (_id, name, url, cid, sys_info_raw) in existing {
        let sys_info: Value = serde_json::from_str(&sys_info_raw).unwrap_or_else(|_| json!({}));
        let seed_json = json!({
            "name": name,
            "url": url,
            "client_id": cid,
            "containers": [],
            "system_info": sys_info,
        });
        if let Ok(hb) = serde_json::from_value(seed_json) {
            let _ = registry.receive_v4(&hb, &account);
        }
    }
    (registry, account)
}

enum HeartbeatAuthDecision {
    /// Worker presented its own per-worker key matching this `client_id`.
    Ok { row_id: i64 },
    /// Worker has no key yet and presented the shared fleet key (not token-enrolled).
    Enroll { existing_row_id: Option<i64> },
    /// Worker has an unconfirmed key within the 24h window and presented the shared key.
    Reissue { row_id: i64, key: String },
    /// Worker presented an enrollment token; atomically claimed or reissued inside `BEGIN IMMEDIATE`.
    TokenClaim { token_hash: String },
}

/// The workers whose enrollment never completed and that the log has named, by `client_id`.
static ENROLLMENT_WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// 3.x wrote this on every heartbeat. Here a worker is named once, until it joins.
fn warn_enrollment_never_completed(store: &ServerStore, row_id: i64, cid: &str) {
    let mut warned = ENROLLMENT_WARNED.lock().unwrap_or_else(|e| e.into_inner());
    if !warned.insert(cid.to_owned()) {
        return;
    }
    drop(warned);
    let name = store
        .with_connection(|conn| {
            conn.query_row("SELECT name FROM workers WHERE id = ?1", [row_id], |r| {
                r.get::<_, String>(0)
            })
        })
        .unwrap_or_default();
    eprintln!(
        "WARNING: Worker {name:?} (client ID {cid:?}) sent the shared fleet key more than {} hours \
         after it got its own key, and has never used its own key. The shared key is no longer \
         accepted for it. Upgrade that worker to 1.0.0+, give it a writable and persistent /data, \
         then remove it on the Fleet page so that it can enroll again.",
        WORKER_KEY_CONFIRM_WINDOW_SECS / 3600
    );
}

/// Port of `_authenticate_worker_heartbeat` (`app/main.py:15620-15688`).
fn authenticate_heartbeat_for_cid(
    auth: &AuthState,
    principal: &WorkerPrincipal,
    cid: &str,
    raw_cid_exact: &str,
    peer: Option<&FleetPeer>,
    messages: &Catalog,
) -> Result<HeartbeatAuthDecision, Response> {
    if auth.bearer.fleet.is_none()
        && matches!(
            principal,
            WorkerPrincipal::SharedFleetKey | WorkerPrincipal::EnrollmentToken { .. }
        )
    {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": refusal::NO_FLEET_KEY})),
        )
            .into_response());
    }

    if let WorkerPrincipal::EnrollmentToken { token_hash, .. } = principal {
        if !client_id_ok(raw_cid_exact) {
            return Err(unauthorized(messages, ENROLL_TOKEN_REFUSED));
        }
        return Ok(HeartbeatAuthDecision::TokenClaim {
            token_hash: token_hash.clone(),
        });
    }

    type KeyRow = (i64, Option<String>, i64, Option<String>);
    let read = auth.store.with_connection(|conn| -> rusqlite::Result<_> {
        let row: Option<KeyRow> = conn
            .query_row(
                "SELECT id, api_key_enc, COALESCE(key_confirmed, 0), key_issued_at \
                 FROM workers WHERE client_id = ?1",
                [cid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        Ok((row, enrolled_by_token(conn, cid)?))
    });
    // A worker drops its key on 401 only, so a failed read must not look like one.
    let Ok((row, enrolled_by_token)) = read else {
        return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    };

    match principal {
        WorkerPrincipal::OwnKey {
            worker_row_id,
            client_id,
        } => {
            // A concurrent move can rename the authenticated row to `cid` after the key
            // was checked under its old client_id; 3.x looks the key up by the body's
            // client_id (app/main.py _authenticate_worker_heartbeat), so it accepts that
            // request. A `cid` held by another row stays refused.
            let row_now_holds_cid = row.as_ref().is_some_and(|r| r.0 == *worker_row_id);
            if client_id == cid || row_now_holds_cid {
                Ok(HeartbeatAuthDecision::Ok {
                    row_id: *worker_row_id,
                })
            } else {
                Err(unauthorized(messages, INVALID_WORKER_KEY))
            }
        }
        WorkerPrincipal::SharedFleetKey => match row {
            None => {
                if enrolled_by_token {
                    return Err(unauthorized(messages, INVALID_WORKER_KEY));
                }
                Ok(HeartbeatAuthDecision::Enroll {
                    existing_row_id: None,
                })
            }
            Some((row_id, key_enc, confirmed_int, key_issued_at)) => {
                let admitted = auth.store.with_connection(|conn| {
                    fleet_links::admit_shared_key(conn, row_id, peer, Utc::now())
                });
                let admitted = match admitted {
                    Ok(Ok(admitted)) => admitted,
                    Ok(Err(refusal)) => return Err(refusal.into_response()),
                    Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
                };
                let decrypted = key_enc
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .and_then(|enc| auth.store.fernet().decrypt_value(enc).ok());
                let Some(key_plain) = decrypted else {
                    if enrolled_by_token {
                        return Err(unauthorized(messages, INVALID_WORKER_KEY));
                    }
                    return Ok(HeartbeatAuthDecision::Enroll {
                        existing_row_id: Some(row_id),
                    });
                };
                // The owner approved the key pair of a box that lost its own key.
                if admitted == SharedKey::Reissue {
                    return Ok(HeartbeatAuthDecision::Reissue {
                        row_id,
                        key: key_plain,
                    });
                }
                let confirmed = confirmed_int != 0;
                if confirmed {
                    return Err(unauthorized(messages, INVALID_WORKER_KEY));
                }
                if enrolled_by_token {
                    return Err(unauthorized(messages, INVALID_WORKER_KEY));
                }
                if enrollment_state(key_issued_at.as_deref(), false, Utc::now()) == "pending" {
                    return Ok(HeartbeatAuthDecision::Reissue {
                        row_id,
                        key: key_plain,
                    });
                }
                warn_enrollment_never_completed(&auth.store, row_id, cid);
                Err(unauthorized(messages, ENROLLMENT_NEVER_COMPLETED))
            }
        },
        WorkerPrincipal::EnrollmentToken { .. } => unreachable!(),
    }
}

/// The id a report is stored under, the id its worker moves to (empty for none) and how it
/// signed in (`app/main.py:api_worker_heartbeat`).
///
/// `identity` had a worker when `move_to` was set. When that worker is gone by now, another
/// report moved it or it was removed, and the install id decides: the old name never gets a
/// second worker.
fn authenticate_report<'a>(
    auth: &AuthState,
    principal: &WorkerPrincipal,
    identity: &'a str,
    move_to: &'a str,
    raw_cid_exact: &str,
    peer: Option<&FleetPeer>,
    messages: &Catalog,
) -> Result<(&'a str, &'a str, HeartbeatAuthDecision), Response> {
    let decision =
        authenticate_heartbeat_for_cid(auth, principal, identity, raw_cid_exact, peer, messages)?;
    let gone = matches!(
        decision,
        HeartbeatAuthDecision::Enroll {
            existing_row_id: None
        }
    );
    if gone && !move_to.is_empty() {
        let decision = authenticate_heartbeat_for_cid(
            auth,
            principal,
            move_to,
            raw_cid_exact,
            peer,
            messages,
        )?;
        return Ok((move_to, "", decision));
    }
    Ok((identity, move_to, decision))
}

/// The report as `heartbeat_api` takes it from a caller without its own worker key.
///
/// Only a worker's own key can move a worker, and `heartbeat_api` refuses every other caller
/// that asks. The id is decided here, so the report goes on under it and asks for no move.
fn without_move(payload: &Value, identity: &str) -> Value {
    let mut report = payload.clone();
    report["client_id"] = json!(identity);
    if let Some(fields) = report.as_object_mut() {
        fields.remove("new_client_id");
    }
    report
}

/// Authenticated `POST /api/workers/heartbeat` mounted over `heartbeat_api::routes_v4` (`receive_v4`)
/// and synchronized with durable `ServerStore` persistence (`workers`, `api_key_enc`,
/// and atomic `move_worker_client_id`).
async fn handle_heartbeat_v4(State(auth): State<Arc<AuthState>>, request: Request) -> Response {
    let messages = request_messages(request.headers());
    let rounds = request
        .extensions()
        .get::<crate::activity::Rounds>()
        .cloned();
    let reconciler = request
        .extensions()
        .get::<crate::identity_reconcile::Reconciler>()
        .cloned();
    let ip_checks = request
        .extensions()
        .get::<Arc<crate::ip_checks::Checks>>()
        .cloned();
    let fleet = request
        .extensions()
        .get::<cashpilot_server_jobs::FleetHealthState>()
        .cloned();
    let peer = request.extensions().get::<FleetPeer>().cloned();
    let peer = peer.as_ref();
    let Some(worker_principal) = request.extensions().get::<WorkerPrincipal>().cloned() else {
        return unauthorized(messages, INVALID_API_KEY);
    };

    let (parts, body) = request.into_parts();
    let Ok(raw_body) = to_bytes(body, 2 * 1024 * 1024).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(mut payload) = serde_json::from_slice::<Value>(&raw_body) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    if !payload.is_object() {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    sanitize_heartbeat_payload(&mut payload);
    let Some(obj) = payload.as_object() else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };

    let name = obj.get("name").and_then(Value::as_str).unwrap_or("").trim();
    let raw_cid_exact = obj.get("client_id").and_then(Value::as_str).unwrap_or("");
    let raw_cid = raw_cid_exact.trim();
    let base_identity = if !raw_cid.is_empty() { raw_cid } else { name };
    if base_identity.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "Worker name or client_id required" })),
        )
            .into_response();
    }
    let new_cid = obj
        .get("new_client_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let url = obj.get("url").and_then(Value::as_str).unwrap_or("").trim();

    // Phone (`app/main.py:_phone_move_target`) and Desktop 3.0 (`fleet/src/worker.rs:receive_v4`)
    // client_id move targets.
    let (candidate_move, move_device_type) = if base_identity != "server"
        && !new_cid.is_empty()
        && new_cid != base_identity
        && client_id_ok(new_cid)
    {
        if raw_cid.is_empty() && is_phone_system_info(obj.get("system_info")) {
            (new_cid, Some("android"))
        } else if !raw_cid.is_empty() && is_desktop_system_info(obj.get("system_info")) {
            (new_cid, Some("desktop"))
        } else {
            ("", None)
        }
    } else {
        ("", None)
    };
    let (identity, move_to) = if !candidate_move.is_empty() {
        let old_exists = auth.store.with_connection(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM workers WHERE client_id = ?1)",
                [base_identity],
                |r| r.get::<_, bool>(0),
            )
        });
        let Ok(old_exists) = old_exists else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        if !old_exists {
            (candidate_move, "")
        } else {
            (base_identity, candidate_move)
        }
    } else {
        (base_identity, "")
    };

    // Enforce `_authenticate_worker_heartbeat` BEFORE mutating anything.
    let (identity, move_to, decision) = match authenticate_report(
        &auth,
        &worker_principal,
        identity,
        move_to,
        raw_cid_exact,
        peer,
        messages,
    ) {
        Ok(decided) => decided,
        Err(resp) => return resp,
    };
    let mut fleet_link = None;
    if let HeartbeatAuthDecision::Ok { row_id } = decision {
        let caller = Caller {
            peer,
            run: fleet_links::run_id(&payload),
            url,
        };
        match fleet_links::admit_own_key(&auth.store, row_id, &caller, Utc::now()) {
            Ok(Ok(word)) => fleet_link = word,
            Ok(Err(refusal)) => return refusal.into_response(),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }

    let (registry, account) = load_registry_from_store(&auth.store);
    let asks_to_move = obj
        .get("new_client_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty());

    // Map verified WorkerPrincipal to heartbeat_api::Caller (never infer OwnKey from payload!).
    let hb_caller = match &worker_principal {
        WorkerPrincipal::OwnKey {
            worker_row_id,
            client_id,
        } => {
            // Another report of this worker can move it after its key was checked. Its row
            // then has the new id, and `heartbeat_api` knows the worker by that id only.
            let moved_to = if asks_to_move && !registry.has_worker(client_id) {
                match auth.store.get_worker_client_id(*worker_row_id) {
                    Ok(current) => current,
                    Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                }
            } else {
                None
            };
            HeartbeatCaller {
                client_id: moved_to.unwrap_or_else(|| client_id.clone()),
                activity: ActivityMode::Disabled,
                key_kind: AuthKeyKind::OwnKey,
            }
        }
        WorkerPrincipal::SharedFleetKey | WorkerPrincipal::EnrollmentToken { .. } => {
            HeartbeatCaller {
                client_id: identity.to_owned(),
                activity: ActivityMode::Disabled,
                key_kind: AuthKeyKind::SharedFleetKey,
            }
        }
    };

    // Build and invoke the real `cashpilot_heartbeat_api::routes_v4` (`receive_v4`) router.
    let v4_router = cashpilot_heartbeat_api::routes_v4(registry, account);
    let sanitized_body = if asks_to_move && hb_caller.key_kind != AuthKeyKind::OwnKey {
        serde_json::to_vec(&without_move(&payload, identity))
    } else {
        serde_json::to_vec(&payload)
    };
    let Ok(sanitized_body) = sanitized_body else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut forwarded = Request::from_parts(parts, Body::from(sanitized_body));
    forwarded.extensions_mut().insert(hb_caller);

    let resp = match v4_router.oneshot(forwarded).await {
        Ok(r) => r,
        Err(never) => match never {},
    };
    if !resp.status().is_success() {
        return resp;
    }

    let Ok(resp_bytes) = to_bytes(resp.into_body(), 1024 * 1024).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(mut reply_json) = serde_json::from_slice::<Value>(&resp_bytes) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let now = Utc::now();
    // 3.x SQLite `datetime('now')` format (`YYYY-MM-DD HH:MM:SS`) so rollback to 3.x
    // keeps `key_issued_at > datetime('now', '-N seconds')` comparisons accurate.
    let now_sqlite = now.format("%Y-%m-%d %H:%M:%S").to_string();
    // Port of `app/main.py:_move_phone` + Desktop 3.0 move: move only when authenticated
    // with OwnKey; if the move cannot happen, stay under the old id rather than failing.
    let effective_cid = if !move_to.is_empty()
        && let Some(expected_dt) = move_device_type
        && let HeartbeatAuthDecision::Ok { row_id } = decision
    {
        match auth
            .store
            .move_worker_client_id(row_id, identity, move_to, expected_dt)
        {
            Ok(MoveWorkerOutcome::Moved) => {
                if let Some(f) = &fleet {
                    f.rename_worker_client_id(identity, move_to);
                }
                move_to
            }
            _ => identity,
        }
    } else {
        identity
    };

    let containers_json = obj
        .get("containers")
        .map(Value::to_string)
        .unwrap_or_else(|| "[]".to_owned());
    let apps_json = obj
        .get("apps")
        .map(Value::to_string)
        .unwrap_or_else(|| "[]".to_owned());
    let system_info_json = obj
        .get("system_info")
        .map(Value::to_string)
        .unwrap_or_else(|| "{}".to_owned());
    let Ok(kept_name) = name_before_container_id(&auth.store, effective_cid, name) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let display_name = match &kept_name {
        Some(kept) => kept.as_str(),
        None if name.is_empty() => effective_cid,
        None => name,
    };

    let persist_res: Result<(i64, Option<String>), PersistErr> =
        auth.store.with_connection_mut(|conn| match decision {
            HeartbeatAuthDecision::Ok { row_id } => {
                let changed = conn
                    .execute(
                        "UPDATE workers SET name = ?1, url = ?2, last_heartbeat = ?3, containers = ?4, \
                         apps = ?5, system_info = ?6, status = 'online', key_confirmed = 1 WHERE id = ?7",
                        rusqlite::params![
                            display_name,
                            url,
                            &now_sqlite,
                            &containers_json,
                            &apps_json,
                            &system_info_json,
                            row_id,
                        ],
                    )
                    .map_err(|_| PersistErr::Internal)?;
                if changed == 0 {
                    return Err(PersistErr::Unauthorized(INVALID_WORKER_KEY));
                }
                Ok((row_id, None))
            }
            HeartbeatAuthDecision::Reissue { row_id, key } => {
                fleet_links::admit_shared_key(conn, row_id, peer, now)??;
                let changed = conn
                    .execute(
                        "UPDATE workers SET name = ?1, url = ?2, last_heartbeat = ?3, containers = ?4, \
                         apps = ?5, system_info = ?6, status = 'online' WHERE id = ?7",
                        rusqlite::params![
                            display_name,
                            url,
                            &now_sqlite,
                            &containers_json,
                            &apps_json,
                            &system_info_json,
                            row_id,
                        ],
                    )
                    .map_err(|_| PersistErr::Internal)?;
                if changed == 0 {
                    return Err(PersistErr::Unauthorized(INVALID_WORKER_KEY));
                }
                Ok((row_id, Some(key)))
            }
            HeartbeatAuthDecision::Enroll { existing_row_id } => persist_enroll_tx(
                &auth.store,
                conn,
                existing_row_id,
                effective_cid,
                display_name,
                url,
                now,
                &now_sqlite,
                &containers_json,
                &apps_json,
                &system_info_json,
                peer,
            ),
            HeartbeatAuthDecision::TokenClaim { token_hash } => {
                // Atomic port of `app/database.py:claim_enrollment_token`.
                conn.execute_batch("BEGIN IMMEDIATE")
                    .map_err(|_| PersistErr::Internal)?;
                let tx_res = (|| -> Result<(i64, Option<String>, bool), PersistErr> {
                    type TokenRow = (
                        i64,
                        String,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        String,
                    );
                    let token_row: Option<TokenRow> = conn
                        .query_row(
                            "SELECT id, COALESCE(upgrade_mode, ''), used_at, client_id, revoked_at, expires_at \
                             FROM enrollment_tokens WHERE token_hash = ?1",
                            [&token_hash],
                            |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                ))
                            },
                        )
                        .optional()
                        .map_err(|_| PersistErr::Internal)?;
                    let Some((token_id, upgrade_mode, used_at, bound_cid, revoked_at, expires_at)) =
                        token_row
                    else {
                        return Err(PersistErr::Unauthorized(ENROLL_TOKEN_REFUSED));
                    };
                    if revoked_at.is_some() {
                        return Err(PersistErr::Unauthorized(ENROLL_TOKEN_REFUSED));
                    }

                    let worker_row: Option<(i64, Option<String>, i64, Option<String>)> = conn
                        .query_row(
                            "SELECT id, api_key_enc, COALESCE(key_confirmed, 0), key_issued_at \
                             FROM workers WHERE client_id = ?1",
                            [effective_cid],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                        )
                        .optional()
                        .map_err(|_| PersistErr::Internal)?;

                    // Lost-reply reissue for the same token and same client_id inside confirm window.
                    // Match 3.x `app/database.py:claim_enrollment_token`: never update the worker
                    // row inside the claim transaction.
                    if used_at.is_some() {
                        if bound_cid.as_deref() != Some(effective_cid) {
                            return Err(PersistErr::Unauthorized(ENROLL_TOKEN_REFUSED));
                        }
                        let Some((row_id, key_enc, confirmed_int, key_issued_at)) = worker_row
                        else {
                            return Err(PersistErr::Unauthorized(ENROLL_TOKEN_REFUSED));
                        };
                        if confirmed_int != 0
                            || enrollment_state(key_issued_at.as_deref(), false, now) != "pending"
                        {
                            return Err(PersistErr::Unauthorized(ENROLL_TOKEN_REFUSED));
                        }
                        let Some(plain) = key_enc
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .and_then(|enc| auth.store.fernet().decrypt_value(enc).ok())
                        else {
                            return Err(PersistErr::Unauthorized(ENROLL_TOKEN_REFUSED));
                        };
                        fleet_links::token_may_reissue(conn, row_id, peer, now)??;
                        return Ok((row_id, Some(plain), true));
                    }

                    // First claim: token must be unexpired, worker must not exist yet,
                    // and UPDATE must affect exactly 1 row.
                    let is_live = parse_utc_timestamp(&expires_at).is_some_and(|exp| exp > now);
                    if !is_live || worker_row.is_some() {
                        return Err(PersistErr::Unauthorized(ENROLL_TOKEN_REFUSED));
                    }
                    // The worker that was to move is gone since it was looked up. The next
                    // report enrols under the new id, and the token stays unused for it.
                    if !move_to.is_empty() {
                        return Err(PersistErr::Internal);
                    }
                    fleet_links::may_enrol(conn, peer, now)??;
                    let changed = conn
                        .execute(
                            "UPDATE enrollment_tokens SET used_at = ?1, client_id = ?2 \
                             WHERE id = ?3 AND used_at IS NULL AND revoked_at IS NULL",
                            rusqlite::params![&now_sqlite, effective_cid, token_id],
                        )
                        .map_err(|_| PersistErr::Internal)?;
                    if changed != 1 {
                        return Err(PersistErr::Unauthorized(ENROLL_TOKEN_REFUSED));
                    }

                    let plain = random_worker_key();
                    let enc = auth
                        .store
                        .fernet()
                        .encrypt_value(&plain)
                        .map_err(|_| PersistErr::Internal)?;
                    match conn.execute(
                        "INSERT INTO workers (name, url, client_id, last_heartbeat, containers, apps, \
                         system_info, status, api_key_enc, key_issued_at, key_confirmed) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'online', ?8, ?9, 0)",
                        rusqlite::params![
                            display_name,
                            url,
                            effective_cid,
                            &now_sqlite,
                            &containers_json,
                            &apps_json,
                            &system_info_json,
                            &enc,
                            &now_sqlite,
                        ],
                    ) {
                        Ok(_) => {}
                        Err(rusqlite::Error::SqliteFailure(e, _))
                            if e.code == rusqlite::ErrorCode::ConstraintViolation =>
                        {
                            return Err(PersistErr::Unauthorized(ENROLL_TOKEN_REFUSED));
                        }
                        Err(_) => return Err(PersistErr::Internal),
                    }
                    let worker_id = conn.last_insert_rowid();
                    fleet_links::enrolled(conn, worker_id, peer, now)?;
                    let mode_key = format!("worker_{effective_cid}_upgrade_mode");
                    conn.execute(
                        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?1, ?2, ?3)",
                        rusqlite::params![mode_key, upgrade_mode, &now_sqlite],
                    )
                    .map_err(|_| PersistErr::Internal)?;
                    Ok((worker_id, Some(plain), false))
                })();
                match tx_res {
                    Ok((worker_id, key, is_reissue)) => {
                        if is_reissue {
                            let _ = conn.execute_batch("ROLLBACK");
                            // Match 3.x `api_worker_heartbeat`: upsert_worker runs after the
                            // claim returns (outside the claim transaction).
                            let changed = conn
                                .execute(
                                    "UPDATE workers SET name = ?1, url = ?2, last_heartbeat = ?3, \
                                     containers = ?4, apps = ?5, system_info = ?6, status = 'online' \
                                     WHERE id = ?7",
                                    rusqlite::params![
                                        display_name,
                                        url,
                                        &now_sqlite,
                                        &containers_json,
                                        &apps_json,
                                        &system_info_json,
                                        worker_id,
                                    ],
                                )
                                .map_err(|_| PersistErr::Internal)?;
                            if changed == 0 {
                                return Err(PersistErr::Unauthorized(ENROLL_TOKEN_REFUSED));
                            }
                            Ok((worker_id, key))
                        } else {
                            if conn.execute_batch("COMMIT").is_err() {
                                let _ = conn.execute_batch("ROLLBACK");
                                return Err(PersistErr::Internal);
                            }
                            Ok((worker_id, key))
                        }
                    }
                    Err(e) => {
                        let _ = conn.execute_batch("ROLLBACK");
                        if matches!(e, PersistErr::Link(Refusal::Unapproved)) {
                            fleet_links::record_refused_token(conn, effective_cid, peer, now)?;
                        }
                        Err(e)
                    }
                }
            }
        });

    let persisted = match persist_res {
        Ok(pair) => pair,
        Err(PersistErr::Unauthorized(key)) => return unauthorized(messages, key),
        Err(PersistErr::Link(refusal)) => return refusal.into_response(),
        Err(PersistErr::Internal) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    ENROLLMENT_WARNED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(effective_cid);

    if auth.metrics_enabled {
        crate::metrics_bridge::record_heartbeat(display_name);
    }

    let is_phone = is_phone_system_info(obj.get("system_info"));
    let lookups = crate::ip_quality_queue::HeartbeatLookups::new(ip_checks.as_ref(), is_phone);
    if let Some(lookups) = &lookups {
        lookups.queue_own_exit(obj.get("system_info"));
    }
    let usage_now = rounds.as_ref().map_or_else(
        || {
            let dt = Utc::now();
            dt.timestamp() as f64 + f64::from(dt.timestamp_subsec_nanos()) / 1_000_000_000.0
        },
        crate::activity::Rounds::now_f64,
    );
    crate::usage::record_from_heartbeat(
        &auth.store,
        persisted.0,
        obj.get("containers")
            .and_then(Value::as_array)
            .map(Vec::as_slice),
        is_phone,
        usage_now,
    );
    let proxied = obj
        .get("system_info")
        .and_then(|s| s.get("proxied"))
        .and_then(Value::as_array)
        .filter(|_| !is_phone);
    if let Some(proxied) = proxied {
        crate::proxy_caps::account_heartbeat(
            auth.store.clone(),
            auth.bearer.fleet.clone(),
            fleet.clone(),
            persisted.0,
            proxied,
        )
        .await;
        if let Some(lookups) = &lookups {
            lookups.queue_proxied_exits(&auth.store, persisted.0, proxied);
        }
    }
    crate::action_routes::routed::queue_copy_removals(
        auth.store.clone(),
        auth.bearer.fleet.clone(),
        persisted.0,
    );
    if let Some(proxied) = proxied {
        crate::worker_routes::proxy::queue_cap_release_retries(
            auth.store.clone(),
            auth.bearer.fleet.clone(),
            fleet.clone(),
            persisted.0,
            proxied,
        );
    }
    if !is_phone && let Some(reconciler) = reconciler {
        let hb_now = DateTime::<Utc>::from_timestamp(
            usage_now.floor() as i64,
            ((usage_now.fract().max(0.0)) * 1_000_000_000.0) as u32,
        )
        .unwrap_or_else(Utc::now);
        let containers_slice = obj
            .get("containers")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let info_val = obj.get("system_info").unwrap_or(&Value::Null);
        reconciler
            .reconcile_heartbeat(
                &auth.store,
                auth.bearer.fleet.as_ref().map(|s| s.expose()),
                persisted.0,
                containers_slice,
                info_val,
                hb_now,
            )
            .await;
    }
    let fleet_exits = if is_phone {
        None
    } else {
        Some(compute_fleet_exits(&auth.store))
    };

    if let Some(map) = reply_json.as_object_mut() {
        map.insert("worker_id".to_owned(), json!(persisted.0));
        map.insert("client_id".to_owned(), json!(effective_cid));
        map.insert("earnings_account_ids".to_owned(), json!(true));
        if let Some(word) = fleet_link {
            map.insert("fleet_link".to_owned(), json!(word));
        }
        if let Some(key) = persisted.1 {
            map.insert("worker_key".to_owned(), json!(key));
        }
        if !is_phone && let Some(rounds) = rounds {
            rounds.receive(
                &auth.store,
                persisted.0,
                effective_cid,
                display_name,
                &payload["activity"],
                map,
            );
        }
        apply_fleet_exits_to_reply(map, fleet_exits);
        // The earnings of the platforms this worker runs, read after this heartbeat was
        // stored, as 3.x does (`app/main.py:16279`). Unknown stays `null`, never zero, and
        // when the figures cannot be read at all the key is left out.
        let today = Utc::now().timestamp().div_euclid(86_400);
        let earnings = serde_json::from_value::<Heartbeat>(payload.clone())
            .ok()
            .filter(|report| {
                // No platform slug means no figures (fleet worker.rs:133), so skip the read.
                report
                    .apps
                    .iter()
                    .chain(&report.containers)
                    .filter_map(|item| item.get("slug")?.as_str())
                    .any(|slug| !slug.trim().is_empty())
            })
            .and_then(|report| {
                heartbeat_account(&auth.store, today)?
                    .earnings(&report)
                    .and_then(|e| serde_json::to_value(e).ok())
            });
        match earnings {
            Some(earnings) => {
                map.insert("earnings".to_owned(), earnings);
            }
            None => {
                map.remove("earnings");
            }
        }
    }

    (StatusCode::OK, Json(reply_json)).into_response()
}

/// The trailing window of the heartbeat earnings (`app/main.py:15759`, `days: int = 30`).
const HEARTBEAT_EARNINGS_DAYS: Day = 30;

/// Port of the data half of `_earnings_for_worker` (`app/main.py:15788-15835`).
///
/// `measured_usd[slug]` is the USD the platform earned over the trailing 30 days
/// (`database.get_earned_by_platform`, `app/database.py:5589`): priced native deltas between
/// two readings that are both inside the window, clamped per source. A platform with no
/// priced delta in the window is `None` (unknown), never `0.0`. `shared` holds the slugs
/// that more than one worker reports in its apps or containers. `None` when the store
/// cannot be read, so the reply leaves `earnings` out as 3.x does.
fn heartbeat_account(store: &ServerStore, today: Day) -> Option<Account> {
    let (step, worker_rows) = store.with_connection(|conn| {
        let step = cashpilot_account_history::prepare_lenient_cached(conn).ok()?;
        let mut wstmt = conn
            .prepare("SELECT COALESCE(apps, '[]'), COALESCE(containers, '[]') FROM workers")
            .ok()?;
        let wrows: Vec<(String, String)> = wstmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .ok()?
            .collect::<rusqlite::Result<_>>()
            .ok()?;
        Some((step, wrows))
    })?;

    // Compute reports and filter outside the shared SQLite connection lock.
    let cached = step.finish();
    // Which platforms run on more than one worker, counted across the fleet
    // (`app/main.py:15806-15815`): each worker counts a slug once.
    let mut running_on: BTreeMap<String, usize> = BTreeMap::new();
    for (apps, containers) in worker_rows {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for raw in [apps, containers] {
            let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            for entry in entries {
                let slug = entry
                    .get("slug")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if !slug.is_empty() && seen.insert(slug.to_owned()) {
                    *running_on.entry(slug.to_owned()).or_default() += 1;
                }
            }
        }
    }

    let cutoff = today - HEARTBEAT_EARNINGS_DAYS;
    let mut measured_usd: BTreeMap<String, Option<f64>> = BTreeMap::new();
    for (slug, report) in cached.iter() {
        // 3.x selects only readings inside the window, so a delta whose opening
        // reading predates the window earns nothing there and measures nothing:
        // a day priced only by such a delta stays unknown.
        // 3.x marks a platform measured on any priced delta with both readings
        // in the window, a zero gain included (database.py:5617-5632).
        let mut measured = false;
        let mut usd = 0.0;
        for &(since, day, amount) in &report.priced_spans {
            if since >= cutoff && day >= cutoff && day <= today {
                measured = true;
                usd += amount;
            }
        }
        measured_usd.insert(slug.to_owned(), measured.then_some(usd.max(0.0)));
    }
    let shared = running_on
        .into_iter()
        .filter(|(_, workers)| *workers > 1)
        .map(|(slug, _)| slug)
        .collect();
    Some(Account {
        measured_usd,
        shared,
    })
}

#[derive(Default)]
enum AccountIdField {
    #[default]
    Omitted,
    ExplicitNull,
    Value(String),
}

fn deserialize_account_id<'de, D>(deserializer: D) -> Result<AccountIdField, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(match opt {
        None => AccountIdField::ExplicitNull,
        Some(s) => AccountIdField::Value(s),
    })
}

#[derive(Deserialize)]
struct EarningsReadingInput {
    #[serde(default)]
    slug: String,
    balance: f64,
    #[serde(default)]
    currency: Option<String>,
    date: String,
    #[serde(default)]
    fx_rate_usd: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_account_id")]
    account_id: AccountIdField,
}

#[derive(Deserialize)]
struct EarningsImportInput {
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    readings: Vec<EarningsReadingInput>,
}

/// A currency code as the product writes them: letters and digits (`USD`, `P2P`, `POINTS`),
/// with the separators a token or a network name can carry.
fn is_currency_code(code: &str) -> bool {
    code.len() <= 32
        && code.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '$')
        && code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "$._-".contains(c))
}

/// Authenticated `POST /api/workers/earnings-import` (mounted on both 8080 and 8443 TLS).
/// Port of `app/main.py:15886-15970`.
struct ImportRow {
    platform: String,
    balance: f64,
    currency: String,
    date: String,
    fx_rate_usd: Option<f64>,
    source: String,
    account_id: String,
}

/// Write one earnings-import batch in a single `BEGIN IMMEDIATE` transaction.
/// `Ok(false)`: the authenticated worker row no longer holds `cid` (a concurrent
/// move), so nothing is written. Any failure, `COMMIT` included, rolls back so
/// the shared connection never stays inside an open transaction.
fn write_import_rows(
    conn: &mut rusqlite::Connection,
    auth_row_id: i64,
    cid: &str,
    rows: &[ImportRow],
) -> rusqlite::Result<bool> {
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let exec_res = (|| -> rusqlite::Result<bool> {
        let current: Option<String> = conn
            .query_row(
                "SELECT client_id FROM workers WHERE id = ?1",
                [auth_row_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        if current.as_deref() != Some(cid) {
            return Ok(false);
        }
        let mut stmt = conn.prepare(
                "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(platform, source, account_id, date) DO UPDATE SET \
                     balance = excluded.balance, \
                     currency = excluded.currency, \
                     fx_rate_usd = CASE \
                         WHEN earnings.currency IS excluded.currency \
                         THEN COALESCE(excluded.fx_rate_usd, earnings.fx_rate_usd) \
                         ELSE excluded.fx_rate_usd END, \
                     payout_address = CASE WHEN earnings.payout_address IS NULL THEN NULL ELSE '' END, \
                     daily_low = NULL, \
                     created_at = datetime('now') \
                 WHERE earnings.balance != excluded.balance \
                    OR earnings.fx_rate_usd IS NULL \
                    OR earnings.currency IS NOT excluded.currency",
            )?;
        for row in rows {
            stmt.execute(rusqlite::params![
                &row.platform,
                row.balance,
                &row.currency,
                &row.date,
                row.fx_rate_usd,
                &row.source,
                &row.account_id,
            ])?;
        }
        Ok(true)
    })();
    match exec_res {
        Ok(true) => match conn.execute_batch("COMMIT") {
            Ok(()) => Ok(true),
            Err(e) => {
                // A failed COMMIT can leave the transaction open on the shared
                // connection; roll it back so the next BEGIN IMMEDIATE works
                // (3.x app/database.py rolls back on commit failure too).
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        },
        Ok(false) => {
            let _ = conn.execute_batch("ROLLBACK");
            Ok(false)
        }
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

async fn handle_earnings_import(
    State(auth): State<Arc<AuthState>>,
    worker: Option<axum::Extension<WorkerPrincipal>>,
    peer: Option<axum::Extension<FleetPeer>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let messages = request_messages(&headers);
    let Some(axum::Extension(principal)) = worker else {
        return unauthorized(messages, INVALID_API_KEY);
    };
    let Ok(payload) = serde_json::from_slice::<EarningsImportInput>(&body) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    if payload.readings.len() > MAX_EARNINGS_IMPORT_BATCH {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": format!("Batch exceeds maximum of {MAX_EARNINGS_IMPORT_BATCH} readings") })),
        )
            .into_response();
    }

    let cid = payload.client_id.trim();
    if cid.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "client_id required" })),
        )
            .into_response();
    }

    // Require the worker's own key matching `cid`, and refuse `client_id: "server"`.
    match &principal {
        WorkerPrincipal::OwnKey { client_id, .. } => {
            if client_id != cid {
                return unauthorized(messages, INVALID_WORKER_KEY);
            }
            if cid == "server" {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({ "detail": "Importing earnings requires the worker's own key" })),
                )
                    .into_response();
            }
        }
        WorkerPrincipal::SharedFleetKey | WorkerPrincipal::EnrollmentToken { .. } => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "detail": "Importing earnings requires the worker's own key" })),
            )
                .into_response();
        }
    }

    if let Some(refused) = refused_link(&auth, &principal, peer.as_deref()) {
        return refused;
    }

    // Validate dates (YYYY-MM-DD, real calendar date, not in the future), finite balances,
    // and account_id (omitted or valid lowercase UUID4; never explicit null).
    let today = Utc::now().date_naive();
    for r in &payload.readings {
        match &r.account_id {
            AccountIdField::Omitted => {}
            AccountIdField::ExplicitNull => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "detail": "Omit account_id for a legacy reading" })),
                )
                    .into_response();
            }
            AccountIdField::Value(val) => {
                if !is_uuid4(val) {
                    return (
                        StatusCode::UNPROCESSABLE_ENTITY,
                        Json(json!({ "detail": "account_id must be a valid UUID4" })),
                    )
                        .into_response();
                }
            }
        }
        if !r.balance.is_finite() {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "detail": "balance must be finite" })),
            )
                .into_response();
        }
        let date = r.date.trim();
        if date.len() != 10 {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "detail": "date must be YYYY-MM-DD" })),
            )
                .into_response();
        }
        let Ok(day) = NaiveDate::parse_from_str(date, "%Y-%m-%d") else {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "detail": "date must be a real calendar date" })),
            )
                .into_response();
        };
        if day > today {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "detail": "date cannot be in the future" })),
            )
                .into_response();
        }
    }

    let known = known_catalog_slugs();
    let mut skipped: BTreeSet<String> = BTreeSet::new();
    let mut rows: Vec<ImportRow> = Vec::new();
    for r in payload.readings {
        let slug = r.slug.trim();
        if slug.is_empty() || !known.contains(slug) {
            skipped.insert(if slug.is_empty() {
                "(blank)".to_owned()
            } else {
                slug.to_owned()
            });
            continue;
        }
        let currency = r
            .currency
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("USD")
            .to_ascii_uppercase();
        if !is_currency_code(&currency) {
            skipped.insert(slug.to_owned());
            continue;
        }
        let account_id = match r.account_id {
            AccountIdField::Value(v) => v,
            AccountIdField::Omitted | AccountIdField::ExplicitNull => String::new(),
        };
        rows.push(ImportRow {
            platform: slug.to_owned(),
            balance: r.balance,
            currency,
            date: r.date.trim().to_owned(),
            fx_rate_usd: r.fx_rate_usd,
            source: cid.to_owned(),
            account_id,
        });
    }
    // Desktop counts each reading of a skipped service as not imported, so none of them is.
    rows.retain(|row| !skipped.contains(&row.platform));

    // The row this key authenticated; the import re-reads its client_id inside the
    // write transaction, so a concurrent move to a new client_id cannot leave
    // readings under the old source after a 200.
    let auth_row_id = match &principal {
        WorkerPrincipal::OwnKey { worker_row_id, .. } => *worker_row_id,
        _ => return unauthorized(messages, INVALID_WORKER_KEY),
    };
    let written = rows.len();
    if written > 0 {
        let res = auth
            .store
            .with_connection_mut(|conn| write_import_rows(conn, auth_row_id, cid, &rows));
        match res {
            Ok(true) => {}
            Ok(false) => return unauthorized(messages, INVALID_WORKER_KEY),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }

    let skipped_vec: Vec<String> = skipped.into_iter().collect();
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "imported": written,
            "skipped": skipped_vec,
            "source": cid,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct WorkerRetireInput {
    #[serde(default)]
    client_id: String,
}

/// The refusal of a request with a worker's own key that did not come with its key pair.
fn refused_link(
    auth: &AuthState,
    principal: &WorkerPrincipal,
    peer: Option<&FleetPeer>,
) -> Option<Response> {
    let WorkerPrincipal::OwnKey { worker_row_id, .. } = principal else {
        return None;
    };
    match fleet_links::may_use_own_key(&auth.store, *worker_row_id, peer) {
        Ok(Ok(())) => None,
        Ok(Err(refusal)) => Some(refusal.into_response()),
        Err(_) => Some(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
    }
}

/// Authenticated `POST /api/workers/retire` (mounted on both 8080 and 8443 TLS).
/// Port of `app/main.py:16731-16758`.
async fn handle_worker_retire(
    State(auth): State<Arc<AuthState>>,
    worker: Option<axum::Extension<WorkerPrincipal>>,
    peer: Option<axum::Extension<FleetPeer>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let messages = request_messages(&headers);
    let Some(axum::Extension(principal)) = worker else {
        return unauthorized(messages, INVALID_API_KEY);
    };
    let Ok(payload) = serde_json::from_slice::<WorkerRetireInput>(&body) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    let cid = payload.client_id.trim();
    if cid.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "client_id required" })),
        )
            .into_response();
    }

    let worker_row_id = match &principal {
        WorkerPrincipal::OwnKey {
            worker_row_id,
            client_id,
        } => {
            if client_id != cid {
                return unauthorized(messages, INVALID_WORKER_KEY);
            }
            *worker_row_id
        }
        WorkerPrincipal::SharedFleetKey | WorkerPrincipal::EnrollmentToken { .. } => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "detail": "Retiring a worker requires its own key" })),
            )
                .into_response();
        }
    };

    if let Some(refused) = refused_link(&auth, &principal, peer.as_deref()) {
        return refused;
    }

    let sys_info_raw = auth.store.with_connection(|conn| {
        conn.query_row(
            "SELECT COALESCE(system_info, '{}') FROM workers WHERE id = ?1",
            [worker_row_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
    });
    let raw = match sys_info_raw {
        Ok(Some(raw)) => raw,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "Worker not found" })),
            )
                .into_response();
        }
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let info: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let is_secure_vm = info
        .as_object()
        .and_then(|m| m.get("secure_vm"))
        .is_some_and(Value::is_object);
    if !is_secure_vm {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "Only a Secure VM's worker can retire itself" })),
        )
            .into_response();
    }

    match crate::store_bridge::delete_worker_tx(&auth.store, worker_row_id) {
        Ok(true) => {
            fleet_links::close_worker_but(&auth.store, worker_row_id, peer.as_deref());
            (StatusCode::OK, Json(json!({ "status": "deleted" }))).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "detail": "Worker not found" })),
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cashpilot_config::secrets::Secret;

    /// The report was looked up under the old name, and another report then moved the worker.
    #[test]
    fn a_shared_key_report_during_a_move_enrols_no_second_worker() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);
        let auth = AuthState::new(
            store.clone(),
            Secret::new("0123456789abcdef0123456789abcdef"),
            cashpilot_server_auth::BearerKeys {
                admin: None,
                readonly: None,
                fleet: Some(Secret::new("fleet")),
                metrics: None,
            },
            0.0,
            cashpilot_server_auth::SecureCookiePolicy::Never,
            false,
        )
        .unwrap();
        let (old, new) = (
            "Google Pixel 7 (a1b2c3d4)",
            "550e8400e29b41d4a716446655440000",
        );
        let decide = || {
            authenticate_report(
                &auth,
                &WorkerPrincipal::SharedFleetKey,
                old,
                new,
                "",
                None,
                request_messages(&HeaderMap::new()),
            )
        };

        // Moved: the worker has its own key, so the shared key is refused there.
        let key = store.fernet().encrypt_value("own").unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO workers (name, url, client_id, api_key_enc, key_confirmed) \
                 VALUES (?1, '', ?2, ?3, 1)",
                rusqlite::params![old, new, key],
            )
            .unwrap();
        });
        let Err(refused) = decide() else {
            panic!("the shared key was taken for a worker with its own key");
        };
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

        // Removed: it enrols under the install id, not under the old name.
        store.with_connection(|conn| {
            conn.execute("DELETE FROM workers", []).unwrap();
        });
        let Ok((identity, move_to, decision)) = decide() else {
            panic!("a removed phone was refused");
        };
        assert_eq!((identity, move_to), (new, ""));
        assert!(matches!(
            decision,
            HeartbeatAuthDecision::Enroll {
                existing_row_id: None
            }
        ));
    }

    /// Another report moved the worker and it was paired, all after this one was looked up. So
    /// only the second look sees the pin, and it must know the connection too.
    #[test]
    fn a_shared_key_report_during_a_move_finds_the_pin_under_the_new_id() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), Default::default()).unwrap();
        let store = Arc::new(store);
        let auth = AuthState::new(
            store.clone(),
            Secret::new("0123456789abcdef0123456789abcdef"),
            cashpilot_server_auth::BearerKeys {
                fleet: Some(Secret::new("fleet")),
                ..Default::default()
            },
            0.0,
            cashpilot_server_auth::SecureCookiePolicy::Never,
            false,
        )
        .unwrap();
        let (own, foreign) = ("a".repeat(64), "b".repeat(64));
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO workers (id, name, url, client_id, key_confirmed) \
                 VALUES (1, 'box', '', 'new', 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO worker_identities (worker_id, endpoint_id) VALUES (1, ?1)",
                [&own],
            )
            .unwrap();
        });
        let listed = cashpilot_fleet_tls::connections::Connections::default();
        let peer = |id: &String| FleetPeer {
            endpoint_id: Some(id.clone()),
            addr: ([192, 168, 1, 20], 40000).into(),
            connection: Arc::new(listed.register("")),
        };
        for (peer, want) in [
            (None, StatusCode::UPGRADE_REQUIRED),
            (Some(peer(&foreign)), StatusCode::CONFLICT),
            (Some(peer(&own)), StatusCode::CONFLICT),
        ] {
            let decided = authenticate_report(
                &auth,
                &WorkerPrincipal::SharedFleetKey,
                "old",
                "new",
                "",
                peer.as_ref(),
                request_messages(&HeaderMap::new()),
            );
            let Err(refused) = decided else {
                panic!("the shared key was taken for a paired worker");
            };
            assert_eq!(refused.status(), want);
        }
    }

    #[tokio::test]
    async fn a_token_enrols_nobody_under_the_id_of_a_worker_that_was_just_removed() {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

        const OLD_ID: &str = "440e8400e29b41d4a716446655440000";
        const NEW_ID: &str = "550e8400e29b41d4a716446655440000";
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), Default::default()).unwrap();
        let store = Arc::new(store);
        let auth = AuthState::new(
            store.clone(),
            Secret::new("0123456789abcdef0123456789abcdef"),
            cashpilot_server_auth::BearerKeys {
                fleet: Some(Secret::new("fleet")),
                ..Default::default()
            },
            0.0,
            cashpilot_server_auth::SecureCookiePolicy::Never,
            false,
        )
        .unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO workers (id, name, url, client_id) VALUES (1, 'desk', '', ?1)",
                [OLD_ID],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO enrollment_tokens (token_hash, name, upgrade_mode, created_at, \
                 expires_at) VALUES ('hash', 'a', '', datetime('now'), datetime('now', '+1 hour'))",
                [],
            )
            .unwrap();
        });
        // The worker goes away when the handler reads the list of workers, which is after it
        // looked for the old id and before it takes the token.
        let other = rusqlite::Connection::open(dir.path().join("cashpilot.db")).unwrap();
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = gone.clone();
        store.with_connection(|conn| {
            conn.authorizer(Some(move |context: AuthContext<'_>| {
                if let AuthAction::Read {
                    table_name: "workers",
                    column_name: "url",
                } = context.action
                    && !done.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    assert_eq!(other.execute("DELETE FROM workers", []).unwrap(), 1);
                }
                Authorization::Allow
            }));
        });
        let mut request = Request::post("/api/workers/heartbeat")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "desk",
                    "client_id": OLD_ID,
                    "new_client_id": NEW_ID,
                    "containers": [],
                    "system_info": {"device_type": "desktop", "os": "macos"},
                })
                .to_string(),
            ))
            .unwrap();
        request
            .extensions_mut()
            .insert(WorkerPrincipal::EnrollmentToken {
                token_id: 1,
                token_hash: "hash".to_owned(),
                upgrade_mode: String::new(),
            });
        let answer = handle_heartbeat_v4(State(Arc::new(auth)), request).await;
        assert!(gone.load(std::sync::atomic::Ordering::SeqCst));
        let left: (i64, i64) = store.with_connection(|conn| {
            conn.query_row(
                "SELECT (SELECT COUNT(*) FROM workers), \
                 (SELECT COUNT(*) FROM enrollment_tokens WHERE used_at IS NULL)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        });
        // No worker, and the token is still unused.
        assert_eq!(left, (0, 1));
        assert_eq!(answer.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// Sends a phone's report with its own key, while another report moves the worker at the
    /// moment the handler reads `column` of `workers`. Without a column it moved before.
    async fn report_during_a_move(column: Option<&'static str>) {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

        const OLD: &str = "Google Pixel 7 (a1b2c3d4)";
        const NEW: &str = "550e8400e29b41d4a716446655440000";
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let store = Arc::new(store);
        let auth = AuthState::new(
            store.clone(),
            Secret::new("0123456789abcdef0123456789abcdef"),
            cashpilot_server_auth::BearerKeys {
                admin: None,
                readonly: None,
                fleet: Some(Secret::new("fleet")),
                metrics: None,
            },
            0.0,
            cashpilot_server_auth::SecureCookiePolicy::Never,
            false,
        )
        .unwrap();
        let key = store.fernet().encrypt_value("own").unwrap();
        let row_id = store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO workers (name, url, client_id, system_info, api_key_enc, key_confirmed) \
                 VALUES (?1, '', ?1, '{\"device_type\":\"android\"}', ?2, 1)",
                rusqlite::params![OLD, key],
            )
            .unwrap();
            conn.last_insert_rowid()
        });

        let other = rusqlite::Connection::open(dir.path().join("cashpilot.db")).unwrap();
        let moves_it = move || {
            let moved = other
                .execute(
                    "UPDATE workers SET client_id = ?1 WHERE id = ?2",
                    rusqlite::params![NEW, row_id],
                )
                .unwrap();
            assert_eq!(moved, 1);
        };
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Some(column) = column {
            let done = done.clone();
            store.with_connection(|conn| {
                conn.authorizer(Some(move |context: AuthContext<'_>| {
                    if let AuthAction::Read {
                        table_name: "workers",
                        column_name,
                    } = context.action
                        && column_name == column
                        && !done.swap(true, std::sync::atomic::Ordering::SeqCst)
                    {
                        moves_it();
                    }
                    Authorization::Allow
                }));
            });
        } else {
            moves_it();
            done.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        let mut request = Request::post("/api/workers/heartbeat")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": OLD,
                    "url": "",
                    "new_client_id": NEW,
                    "containers": [],
                    "system_info": {"device_type": "android", "os": "android"},
                })
                .to_string(),
            ))
            .unwrap();
        request.extensions_mut().insert(WorkerPrincipal::OwnKey {
            worker_row_id: row_id,
            client_id: OLD.to_owned(),
        });
        let response = handle_heartbeat_v4(State(Arc::new(auth)), request).await;

        assert!(
            done.load(std::sync::atomic::Ordering::SeqCst),
            "the worker never moved"
        );
        let status = response.status();
        let body = to_bytes(response.into_body(), 65536).await.unwrap();
        assert_eq!(status, StatusCode::OK, "{body:?}");
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["client_id"], NEW);
        let workers = store.with_connection(|conn| {
            conn.prepare("SELECT id, client_id, api_key_enc FROM workers")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<(i64, String, String)>>>()
                .unwrap()
        });
        assert_eq!(workers, [(row_id, NEW.to_owned(), key)]);
    }

    #[tokio::test]
    async fn a_report_is_taken_when_the_worker_moved_before_the_lookup() {
        report_during_a_move(None).await;
    }

    #[tokio::test]
    async fn a_report_is_taken_when_the_worker_moves_before_the_key_check() {
        // Of the handler's reads, the key check is the first one that takes the key.
        report_during_a_move(Some("api_key_enc")).await;
    }

    #[tokio::test]
    async fn a_report_is_taken_when_the_worker_moves_after_the_key_check() {
        // The list of workers is read next, and it is the first read of the address.
        report_during_a_move(Some("url")).await;
    }

    #[tokio::test]
    async fn the_connection_a_worker_retires_on_stays_open_for_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), Default::default()).unwrap();
        let id = "a".repeat(64);
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO workers (id, client_id, name, url, system_info, key_confirmed) \
                 VALUES (1, 'cid', 'box', '', '{\"secure_vm\":{}}', 1)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO worker_identities (worker_id, endpoint_id) VALUES (1, ?1)",
                [&id],
            )
            .unwrap();
        });
        let listed = cashpilot_fleet_tls::connections::Connections::default();
        let connect = || FleetPeer {
            endpoint_id: Some(id.clone()),
            addr: ([192, 168, 1, 20], 40000).into(),
            connection: Arc::new(listed.register("")),
        };
        let (asking, other) = (connect(), connect());
        fleet_links::may_use_own_key(&store, 1, Some(&other))
            .unwrap()
            .unwrap();
        let auth = AuthState::new(
            Arc::new(store),
            cashpilot_config::secrets::Secret::new("x".repeat(48)),
            cashpilot_server_auth::BearerKeys::default(),
            0.0,
            cashpilot_server_auth::SecureCookiePolicy::Never,
            false,
        )
        .unwrap();
        let answer = handle_worker_retire(
            State(Arc::new(auth)),
            Some(axum::Extension(WorkerPrincipal::OwnKey {
                worker_row_id: 1,
                client_id: "cid".to_owned(),
            })),
            Some(axum::Extension(asking.clone())),
            HeaderMap::new(),
            Bytes::from_static(br#"{"client_id":"cid"}"#),
        )
        .await;
        assert_eq!(answer.status(), StatusCode::OK);
        assert!(other.connection.is_closed());
        // A closed connection fails every write, so the worker would not get the answer.
        assert!(!asking.connection.is_closed());
    }

    #[test]
    fn enrollment_stops_when_a_lookup_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(
            dir.path(),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let now = Utc::now();
        let now_sql = now.format("%Y-%m-%d %H:%M:%S").to_string();
        let enroll = |existing| {
            store.with_connection_mut(|conn| {
                persist_enroll_tx(
                    &store, conn, existing, "box", "box", "", now, &now_sql, "[]", "[]", "{}", None,
                )
            })
        };
        store.with_connection(|conn| {
            conn.execute_batch("INSERT INTO workers (id, name, url, client_id, key_confirmed) VALUES (1, 'box', '', 'box', 'x')")
                .unwrap();
        });
        assert_eq!(enroll(Some(1)), Err(PersistErr::Internal));
        assert_eq!(enroll(None), Err(PersistErr::Internal));
        store.with_connection(|conn| {
            conn.execute_batch("DELETE FROM workers; DROP TABLE enrollment_tokens")
                .unwrap();
        });
        assert_eq!(enroll(None), Err(PersistErr::Internal));
    }

    /// The owner removes the server, or a token enrols it, between the key check of a
    /// shared-key heartbeat and the write of its row.
    #[test]
    fn a_change_before_the_write_gives_the_shared_key_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) =
            ServerStore::open(dir.path(), cashpilot_store_server::OpenOptions::default()).unwrap();
        let now = Utc::now();
        let now_sql = now.format("%Y-%m-%d %H:%M:%S").to_string();
        let enroll = |existing| {
            store.with_connection_mut(|conn| {
                persist_enroll_tx(
                    &store, conn, existing, "box", "box", "", now, &now_sql, "[]", "[]", "{}", None,
                )
            })
        };
        let refused = |r: Result<_, _>| matches!(r, Err(PersistErr::Unauthorized(_)));
        let (row, key) = enroll(None).unwrap();
        assert!(key.is_some());
        store.delete_worker_tx(row).unwrap();
        assert!(refused(enroll(Some(row))), "removed");
        store.with_connection(|conn| {
            conn.execute_batch(
                "INSERT INTO enrollment_tokens (token_hash, name, expires_at, used_at, client_id) \
                 VALUES ('h', 'b', datetime('now', '+1 hour'), datetime('now'), 'box')",
            )
            .unwrap();
        });
        assert!(refused(enroll(None)), "enrolled by a token");
        let rows: i64 = store.with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM workers", [], |r| r.get(0))
                .unwrap()
        });
        assert_eq!(rows, 0);
    }

    #[test]
    fn concurrent_bootstrap_enroll_issues_single_key_for_existing_and_new_rows() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA user_version = 23;
             CREATE TABLE workers (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL,
                 url TEXT NOT NULL DEFAULT '',
                 client_id TEXT UNIQUE,
                 last_heartbeat TEXT,
                 containers TEXT DEFAULT '[]',
                 apps TEXT DEFAULT '[]',
                 system_info TEXT DEFAULT '{}',
                 status TEXT DEFAULT 'offline',
                 api_key_enc TEXT,
                 key_issued_at TEXT,
                 key_confirmed INTEGER DEFAULT 0
             );
             CREATE TABLE enrollment_tokens (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 token_hash TEXT UNIQUE NOT NULL,
                 client_id TEXT
             );
             CREATE TABLE worker_identities (
                 worker_id INTEGER PRIMARY KEY,
                 endpoint_id TEXT, confirmed_at TEXT,
                 approved_id TEXT, approved_until TEXT,
                 presented_id TEXT, presented_at TEXT,
                 run_id TEXT, run_addr TEXT, previous_run TEXT,
                 refused_run TEXT, refused_addr TEXT, refused_at TEXT
             );",
        )
        .unwrap();
        let store = ServerStore::from_connection(
            conn,
            cashpilot_store_server::FernetKey::generate().unwrap(),
            cashpilot_store_server::KeySource::Generated,
            true,
        )
        .unwrap();
        let now = Utc::now();
        let now_sql = now.format("%Y-%m-%d %H:%M:%S").to_string();

        // 1. Existing legacy worker row with no key: two overlapping Enroll decisions must
        //    mint ONE key and return the exact same key to both callers without overwriting.
        let legacy_row_id: i64 = store.with_connection_mut(|conn| {
            conn.execute(
                "INSERT INTO workers (name, url, client_id, last_heartbeat, containers, apps, \
                 system_info, status) VALUES ('legacy-box', '', 'legacy-box', ?1, '[]', '[]', '{}', 'online')",
                [&now_sql],
            )
            .unwrap();
            conn.last_insert_rowid()
        });

        let (id1, key1) = store
            .with_connection_mut(|conn| {
                persist_enroll_tx(
                    &store,
                    conn,
                    Some(legacy_row_id),
                    "legacy-box",
                    "legacy-box",
                    "",
                    now,
                    &now_sql,
                    "[]",
                    "[]",
                    "{}",
                    None,
                )
            })
            .expect("first bootstrap enroll must succeed");
        let (id2, key2) = store
            .with_connection_mut(|conn| {
                persist_enroll_tx(
                    &store,
                    conn,
                    Some(legacy_row_id),
                    "legacy-box",
                    "legacy-box",
                    "",
                    now,
                    &now_sql,
                    "[]",
                    "[]",
                    "{}",
                    None,
                )
            })
            .expect("concurrent second bootstrap enroll must reuse pending key");
        assert_eq!(id1, legacy_row_id);
        assert_eq!(id2, legacy_row_id);
        assert!(key1.is_some());
        assert_eq!(
            key1, key2,
            "concurrent bootstrap heartbeats on an existing keyless row must receive the same key"
        );

        // Stored key in DB must still decrypt to key1.
        let stored_enc: String = store.with_connection(|conn| {
            conn.query_row(
                "SELECT api_key_enc FROM workers WHERE id = ?1",
                [legacy_row_id],
                |r| r.get(0),
            )
            .unwrap()
        });
        assert_eq!(
            store.fernet().decrypt_value(&stored_enc).unwrap(),
            key1.unwrap()
        );

        // Once confirmed, a stale concurrent Enroll decision MUST be rejected with Unauthorized.
        store.with_connection_mut(|conn| {
            conn.execute(
                "UPDATE workers SET key_confirmed = 1 WHERE id = ?1",
                [legacy_row_id],
            )
            .unwrap();
        });
        let after_confirm = store.with_connection_mut(|conn| {
            persist_enroll_tx(
                &store,
                conn,
                Some(legacy_row_id),
                "legacy-box",
                "legacy-box",
                "",
                now,
                &now_sql,
                "[]",
                "[]",
                "{}",
                None,
            )
        });
        assert!(matches!(after_confirm, Err(PersistErr::Unauthorized(_))));

        // 2. Brand-new worker (existing_row_id = None): two overlapping Enroll decisions
        //    must also produce a single row and return the exact same key to both callers.
        let (nid1, nkey1) = store
            .with_connection_mut(|conn| {
                persist_enroll_tx(
                    &store,
                    conn,
                    None,
                    "fresh-box",
                    "fresh-box",
                    "",
                    now,
                    &now_sql,
                    "[]",
                    "[]",
                    "{}",
                    None,
                )
            })
            .expect("first fresh enroll must succeed");
        let (nid2, nkey2) = store
            .with_connection_mut(|conn| {
                persist_enroll_tx(
                    &store,
                    conn,
                    None,
                    "fresh-box",
                    "fresh-box",
                    "",
                    now,
                    &now_sql,
                    "[]",
                    "[]",
                    "{}",
                    None,
                )
            })
            .expect("concurrent second fresh enroll must reuse pending key");
        assert_eq!(nid1, nid2);
        assert!(nkey1.is_some());
        assert_eq!(nkey1, nkey2);
    }

    #[test]
    fn fleet_exits_unavailable_returns_null_never_empty_array() {
        // Missing `workers` table simulates a DB read failure; must return None -> JSON null.
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let mut cache = HashMap::new();
        let exits = compute_fleet_exits_from_conn(&conn, &mut cache);
        assert_eq!(
            exits, None,
            "unavailable fleet table must return None, never Some(vec![])"
        );

        let mut reply = serde_json::Map::new();
        reply.insert("fleet_exits".to_owned(), json!([]));
        apply_fleet_exits_to_reply(&mut reply, Some(exits));
        assert_eq!(
            reply.get("fleet_exits"),
            Some(&Value::Null),
            "unavailable fleet exits must serialize as JSON null, never []"
        );

        // Phone heartbeat omits fleet_exits altogether (3.x `if not _is_phone`).
        apply_fleet_exits_to_reply(&mut reply, None);
        assert!(
            !reply.contains_key("fleet_exits"),
            "phone heartbeat must omit fleet_exits"
        );
    }

    #[test]
    fn public_ipv4_unwraps_mapped_and_rejects_non_global() {
        assert_eq!(
            public_ipv4(Some(&json!("81.61.1.9"))),
            Some("81.61.1.9".to_owned())
        );
        assert_eq!(
            public_ipv4(Some(&json!("::ffff:82.62.2.10"))),
            Some("82.62.2.10".to_owned())
        );
        assert_eq!(
            public_ipv4(Some(&json!("::83.63.3.11"))),
            Some("83.63.3.11".to_owned())
        );
        for bad in [
            "192.168.1.5",
            "10.0.0.1",
            "172.16.0.1",
            "100.64.0.5",
            "127.0.0.1",
            "169.254.1.1",
            "198.51.100.1",
            "203.0.113.5",
            "224.0.0.1",
            "255.255.255.255",
            "::ffff:192.168.1.5",
            "::192.168.1.5",
            "2606:4700:4700::1111",
            "",
            "not-an-ip",
        ] {
            assert_eq!(
                public_ipv4(Some(&json!(bad))),
                None,
                "expected {bad:?} to be rejected"
            );
        }
    }

    fn import_test_conn(deferred_fk: bool) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(
            "CREATE TABLE workers (id INTEGER PRIMARY KEY, client_id TEXT); \
             CREATE TABLE platforms (slug TEXT PRIMARY KEY); \
             INSERT INTO workers (id, client_id) VALUES (7, 'vm-new');",
        )
        .unwrap();
        let fk = if deferred_fk {
            " REFERENCES platforms(slug) DEFERRABLE INITIALLY DEFERRED"
        } else {
            ""
        };
        conn.execute_batch(&format!(
            "CREATE TABLE earnings (platform TEXT{fk}, balance REAL, currency TEXT, \
             date TEXT, fx_rate_usd REAL, source TEXT, account_id TEXT DEFAULT '', \
             payout_address TEXT, daily_low REAL, created_at TEXT, \
             UNIQUE(platform, source, account_id, date));"
        ))
        .unwrap();
        conn
    }

    fn import_row(source: &str) -> ImportRow {
        ImportRow {
            platform: "honeygain".to_owned(),
            balance: 1.5,
            currency: "USD".to_owned(),
            date: "2026-04-01".to_owned(),
            fx_rate_usd: None,
            source: source.to_owned(),
            account_id: String::new(),
        }
    }

    #[test]
    fn import_refuses_a_client_id_the_authenticated_row_no_longer_holds() {
        let mut conn = import_test_conn(false);
        // Row 7 moved from vm-old to vm-new after the key was checked.
        let res = write_import_rows(&mut conn, 7, "vm-old", &[import_row("vm-old")]);
        assert!(matches!(res, Ok(false)), "{res:?}");
        assert!(conn.is_autocommit());
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM earnings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        // The current id still imports.
        let res = write_import_rows(&mut conn, 7, "vm-new", &[import_row("vm-new")]);
        assert!(matches!(res, Ok(true)), "{res:?}");
    }

    #[test]
    fn import_rolls_back_a_failed_commit() {
        let mut conn = import_test_conn(true);
        // The deferred foreign key fails only at COMMIT.
        let res = write_import_rows(&mut conn, 7, "vm-new", &[import_row("vm-new")]);
        assert!(res.is_err());
        assert!(
            conn.is_autocommit(),
            "transaction left open after COMMIT failed"
        );
        conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
    }

    #[test]
    fn heartbeat_earnings_read_the_store_window_and_shared_platforms() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA user_version = 23; \
             CREATE TABLE workers (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, \
                 client_id TEXT UNIQUE, containers TEXT DEFAULT '[]', apps TEXT DEFAULT '[]'); \
             CREATE TABLE earnings (id INTEGER PRIMARY KEY AUTOINCREMENT, platform TEXT, \
                 date TEXT, balance REAL, currency TEXT, fx_rate_usd REAL, earned REAL, \
                 source TEXT, account_id TEXT DEFAULT ''); \
             CREATE TABLE source_accounts (id TEXT PRIMARY KEY, platform TEXT, source TEXT, \
                 account_id TEXT, retired INTEGER DEFAULT 0); \
             CREATE TABLE account_rules (stream TEXT, effective TEXT, canonical TEXT);",
        )
        .unwrap();
        let today: Day = 20_000;
        let date = |day: Day| {
            (NaiveDate::from_ymd_opt(1970, 1, 1).unwrap() + chrono::Days::new(day as u64))
                .to_string()
        };
        for (platform, day, balance) in [
            // Opening reading before the window: its delta into the window does not count.
            ("honeygain", today - 40, 0.0),
            ("honeygain", today - 5, 1.0),
            ("honeygain", today - 1, 3.5),
            // One reading only: no priced delta, so unknown rather than zero.
            ("earnapp", today - 2, 4.0),
            // The only priced delta crosses the cutoff: unknown, not a measured zero.
            ("crossing", today - 40, 0.0),
            ("crossing", today - 5, 1.0),
            // A priced pair inside the window with no gain: a measured zero.
            ("flat", today - 5, 2.0),
            ("flat", today - 1, 2.0),
            // The only priced pair crosses the cutoff with no gain: still unknown.
            ("still", today - 40, 2.0),
            ("still", today - 5, 2.0),
        ] {
            conn.execute(
                "INSERT INTO earnings (platform, date, balance, currency, fx_rate_usd, source) \
                 VALUES (?1, ?2, ?3, 'USD', 1.0, 'server')",
                rusqlite::params![platform, date(day), balance],
            )
            .unwrap();
        }
        conn.execute_batch(
            "INSERT INTO workers (name, client_id, apps, containers) \
                 VALUES ('a', 'a', '[{\"slug\":\"honeygain\"}]', '[]'); \
             INSERT INTO workers (name, client_id, apps, containers) \
                 VALUES ('b', 'b', '[]', '[{\"slug\":\"honeygain\"},{\"slug\":\"earnapp\"},{\"slug\":\"earnapp\"}]');",
        )
        .unwrap();
        let store = ServerStore::from_connection(
            conn,
            cashpilot_store_server::FernetKey::generate().unwrap(),
            cashpilot_store_server::KeySource::Generated,
            true,
        )
        .unwrap();

        let account = heartbeat_account(&store, today).expect("store is readable");
        assert_eq!(account.measured_usd.get("honeygain"), Some(&Some(2.5)));
        assert_eq!(account.measured_usd.get("earnapp"), Some(&None));
        assert_eq!(account.measured_usd.get("crossing"), Some(&None));
        assert_eq!(account.measured_usd.get("flat"), Some(&Some(0.0)));
        assert_eq!(account.measured_usd.get("still"), Some(&None));
        assert!(account.shared.contains("honeygain"));
        assert!(!account.shared.contains("earnapp"));

        let report: Heartbeat = serde_json::from_value(json!({
            "name": "b",
            "client_id": "b",
            "containers": [{"slug": "honeygain"}, {"slug": "earnapp"}, {"slug": "peer2profit"}],
        }))
        .unwrap();
        let reply = serde_json::to_value(account.earnings(&report).unwrap()).unwrap();
        assert_eq!(reply["total_usd"], json!(2.5));
        assert_eq!(
            reply["platforms_without_readings"],
            json!(["earnapp", "peer2profit"])
        );
        assert_eq!(reply["platforms"][1]["slug"], "honeygain");
        assert_eq!(reply["platforms"][1]["usd"], json!(2.5));
        assert_eq!(reply["platforms"][1]["shared_with_other_workers"], true);
        assert_eq!(reply["platforms"][0]["usd"], Value::Null);
    }
}
