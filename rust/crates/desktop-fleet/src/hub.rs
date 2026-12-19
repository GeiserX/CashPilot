//! Desktop fleet hub HTTP server (**F13**, **F14**, **D14**, **D01**).
//!
//! Matches Go `fleet_server.go`:
//! - `GET /api/health` (F13): `{"status":"ok","app":"CashPilot Desktop"}`
//! - `POST /api/workers/heartbeat` (F14):
//!   - Checks `fleet_server_enabled` FIRST (403 with `"app":"CashPilot Desktop"` marker,
//!     ahead of rate limit and fleet-key checks).
//!   - Accepts Android object-shaped `apps` entries (`{"slug":...,"running":...}`) AND
//!     bare string slugs (**D14**).
//!   - Refuses Desktop spokes (`device_type == "desktop"`) with 403.
//!   - Authenticates per-worker keys in constant time (`classify_fleet_auth`).
//! - `GET /metrics` (D01): mounted only when `metrics_enabled` is true, protected by
//!   `cashpilot_desktop_runtime::hub_metrics::authorize_metrics`.

use crate::lead_workers::FleetCopies;
use crate::miners::sanitize_snapshot;
use crate::protocol::{is_public_ipv4, mint_fleet_key};
use crate::store_fleet::{
    FleetContainer, FleetDevice, FleetReport, confirm_fleet_device_key, fleet_device_key_state,
    hash_fleet_key, list_fleet_devices, set_fleet_device_issued_key, set_fleet_report,
    upsert_fleet_heartbeat,
};
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use cashpilot_desktop_runtime::hub_metrics::{MetricsAuthResult, authorize_metrics};
use cashpilot_desktop_runtime::keychain::Secret;
use chrono::Utc;
use rusqlite::Connection;
use serde::de;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// Legacy marker included in refusal bodies so pre-rename Desktops recognise a Desktop hub.
pub const LEGACY_DESKTOP_MARKER: &str = "CashPilot Desktop";

/// Maximum accepted heartbeat payload size (1 MiB, matching Go `1<<20`).
const MAX_HEARTBEAT_BODY: usize = 1 << 20;

/// Per-IP sliding-window rate limiter matching Go `fleetRateLimiter`.
pub struct FleetRateLimiter {
    inner: Mutex<RateLimiterState>,
    limit: usize,
    window: Duration,
}

struct RateLimiterState {
    hits: HashMap<String, Vec<Instant>>,
}

impl FleetRateLimiter {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self {
            inner: Mutex::new(RateLimiterState {
                hits: HashMap::new(),
            }),
            limit,
            window,
        }
    }

    pub fn allow(&self, ip: &str, now: Instant) -> bool {
        let mut st = self.inner.lock().unwrap();
        let cutoff = now.checked_sub(self.window);
        if st.hits.len() > 1024 {
            st.hits.retain(|_, ts| {
                if let Some(c) = cutoff {
                    ts.retain(|&t| t > c);
                }
                !ts.is_empty()
            });
        }
        let entry = st.hits.entry(ip.to_owned()).or_default();
        if let Some(c) = cutoff {
            entry.retain(|&t| t > c);
        }
        if entry.len() >= self.limit {
            return false;
        }
        entry.push(now);
        true
    }
}

/// One entry in a heartbeat's `apps` array (**D14**).
///
/// Android sends objects (`{"slug": "...", "running": true, "notification_active": false}`),
/// while older clients may send bare strings (`"honeygain"`). Both deserialize cleanly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerApp {
    pub slug: String,
}

impl<'de> Deserialize<'de> for WorkerApp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct WorkerAppVisitor;

        impl<'de> de::Visitor<'de> for WorkerAppVisitor {
            type Value = WorkerApp;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string slug or an object with a \"slug\" field")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(WorkerApp { slug: v.to_owned() })
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: de::MapAccess<'de>,
            {
                let mut slug = String::new();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "slug" {
                        slug = map.next_value::<Option<String>>()?.unwrap_or_default();
                    } else {
                        let _: de::IgnoredAny = map.next_value()?;
                    }
                }
                Ok(WorkerApp { slug })
            }
        }

        deserializer.deserialize_any(WorkerAppVisitor)
    }
}

fn null_to_default<'de, D, T>(de: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(de)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WorkerHeartbeatBody {
    #[serde(default, deserialize_with = "null_to_default")]
    pub name: String,
    #[serde(default, deserialize_with = "null_to_default")]
    pub url: String,
    #[serde(default, deserialize_with = "null_to_default")]
    pub client_id: String,
    #[serde(default, deserialize_with = "null_to_default")]
    pub containers: Vec<WorkerContainerEntry>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub apps: Vec<WorkerApp>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub system_info: WorkerSystemInfoBody,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WorkerContainerEntry {
    #[serde(default, deserialize_with = "null_to_default")]
    pub slug: String,
    #[serde(default, deserialize_with = "null_to_default")]
    pub status: String,
    #[serde(default, deserialize_with = "null_to_default")]
    pub instance: i32,
    #[serde(default, deserialize_with = "null_to_default")]
    pub deployed_by: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WorkerSystemInfoBody {
    #[serde(default, deserialize_with = "null_to_default")]
    pub os: String,
    #[serde(default, deserialize_with = "null_to_default")]
    pub arch: String,
    #[serde(default, deserialize_with = "null_to_default")]
    pub hostname: String,
    #[serde(default, deserialize_with = "null_to_default")]
    pub device_type: String,
    #[serde(default)]
    pub egress_ip: Option<Value>,
    #[serde(default, deserialize_with = "null_to_default")]
    pub features: Vec<Value>,
    #[serde(default)]
    pub gpu_grants: Option<Value>,
    #[serde(default)]
    pub miners: Option<Value>,
}

/// Classification of a heartbeat's bearer token under the per-worker-key protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FleetAuthAction {
    Reject,
    Issue,
    Ok,
}

/// Decide how to authenticate a heartbeat (matches Go `classifyFleetAuth`).
///
/// Compares fixed-length SHA-256 hex digests in constant time so token lengths never leak.
pub fn classify_fleet_auth(
    stored_hash: &str,
    confirmed: bool,
    presented_token: &str,
    shared_key: &str,
) -> FleetAuthAction {
    if !presented_token.is_empty() && !stored_hash.is_empty() {
        let presented_hash = hash_fleet_key(presented_token);
        if presented_hash.len() == stored_hash.len()
            && bool::from(presented_hash.as_bytes().ct_eq(stored_hash.as_bytes()))
        {
            return FleetAuthAction::Ok;
        }
    }
    let shared_valid = if !presented_token.is_empty() && !shared_key.is_empty() {
        let a = hash_fleet_key(presented_token);
        let b = hash_fleet_key(shared_key);
        bool::from(a.as_bytes().ct_eq(b.as_bytes()))
    } else {
        false
    };
    if stored_hash.is_empty() {
        if shared_valid {
            return FleetAuthAction::Issue;
        }
        return FleetAuthAction::Reject;
    }
    if !confirmed && shared_valid {
        return FleetAuthAction::Issue;
    }
    FleetAuthAction::Reject
}

/// Reports whether this heartbeat claims to be another Desktop (which a Desktop hub must refuse).
pub fn reject_desktop_spoke(info: &WorkerSystemInfoBody) -> bool {
    info.device_type.trim().eq_ignore_ascii_case("desktop")
}

/// Classify a heartbeat as `"mobile"` or `"worker"` (matches Go `heartbeatKind`).
pub fn heartbeat_kind(body: &WorkerHeartbeatBody) -> &'static str {
    let dt = body.system_info.device_type.trim().to_ascii_lowercase();
    let os = body.system_info.os.trim().to_ascii_lowercase();
    if matches!(dt.as_str(), "android" | "ios" | "mobile")
        || os.contains("android")
        || os.contains("ios")
    {
        return "mobile";
    }
    let name = body.name.to_ascii_lowercase();
    if dt.is_empty() && os.is_empty() && (name.contains("android") || name.contains("iphone")) {
        return "mobile";
    }
    "worker"
}

/// Deduplicated service slugs across both `containers` and `apps`.
pub fn heartbeat_services(body: &WorkerHeartbeatBody) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in &body.containers {
        let s = c.slug.trim();
        if !s.is_empty() && seen.insert(s.to_owned()) {
            out.push(s.to_owned());
        }
    }
    for a in &body.apps {
        let s = a.slug.trim();
        if !s.is_empty() && seen.insert(s.to_owned()) {
            out.push(s.to_owned());
        }
    }
    out
}

/// Build the stored [`FleetReport`] from a worker heartbeat.
pub fn heartbeat_report(body: &WorkerHeartbeatBody) -> FleetReport {
    let containers = body
        .containers
        .iter()
        .filter_map(|c| {
            let slug = c.slug.trim();
            if slug.is_empty() {
                return None;
            }
            Some(FleetContainer {
                slug: slug.to_owned(),
                status: c.status.clone(),
                instance: c.instance.max(1),
                managed: c.deployed_by != "external",
            })
        })
        .collect();
    let features = body
        .system_info
        .features
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let gpu_grants = body
        .system_info
        .gpu_grants
        .as_ref()
        .and_then(|v| v.as_object())
        .map(|obj| {
            obj.iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<BTreeMap<String, Value>>()
        })
        .unwrap_or_default();
    let miners = body.system_info.miners.as_ref().and_then(sanitize_snapshot);
    FleetReport {
        client_id: body.client_id.trim().to_owned(),
        containers,
        features,
        gpu_grants,
        miners,
    }
}

fn worker_exit(kind: &str, reported: &Option<Value>) -> String {
    if kind == "mobile" {
        return String::new();
    }
    let Some(ip) = reported.as_ref().and_then(|v| v.as_str()) else {
        return String::new();
    };
    if is_public_ipv4(ip) {
        ip.trim().to_owned()
    } else {
        String::new()
    }
}

/// Shared state for the Desktop hub HTTP router.
pub struct HubState {
    pub conn: Mutex<Connection>,
    pub master_key: [u8; 32],
    pub fleet_server_enabled: Mutex<bool>,
    pub metrics_enabled: bool,
    pub fleet_key: Mutex<Option<Secret>>,
    pub own_egress_ip: Mutex<String>,
    pub limiter: FleetRateLimiter,
    pub metrics_body: Arc<dyn Fn() -> String + Send + Sync>,
    /// The lead's copies state, shared with [`crate::command_worker_copy`] and
    /// [`crate::deploy_to_worker`] (Go `fleetRemovedCopy`).
    pub fleet_copies: Arc<FleetCopies>,
    /// Test-only peer address for requests served without `ConnectInfo`.
    #[cfg(any(test, feature = "fakes"))]
    pub test_remote_addr: Option<SocketAddr>,
}

impl HubState {
    pub fn new(
        conn: Connection,
        master_key: [u8; 32],
        fleet_server_enabled: bool,
        metrics_enabled: bool,
        fleet_key: Option<Secret>,
    ) -> Self {
        Self {
            conn: Mutex::new(conn),
            master_key,
            fleet_server_enabled: Mutex::new(fleet_server_enabled),
            metrics_enabled,
            fleet_key: Mutex::new(fleet_key),
            own_egress_ip: Mutex::new(String::new()),
            limiter: FleetRateLimiter::new(60, Duration::from_secs(60)),
            metrics_body: Arc::new(|| "# CashPilot Desktop metrics\n".to_owned()),
            fleet_copies: Arc::new(FleetCopies::new()),
            #[cfg(any(test, feature = "fakes"))]
            test_remote_addr: None,
        }
    }

    /// Share the lead's copies state with the lead commands (Go `App.fleetRemovedCopy`).
    pub fn with_fleet_copies(mut self, copies: Arc<FleetCopies>) -> Self {
        self.fleet_copies = copies;
        self
    }

    /// Serve requests that carry no `ConnectInfo` as if they came from `addr` (tests
    /// that drive [`hub_router`] without a socket).
    #[cfg(any(test, feature = "fakes"))]
    pub fn with_test_remote_addr(mut self, addr: SocketAddr) -> Self {
        self.test_remote_addr = Some(addr);
        self
    }

    /// The request's peer address. Go's `Request.RemoteAddr` is always set, so a
    /// request without one is refused rather than counted in a shared bucket.
    fn remote_addr(&self, extensions: &axum::http::Extensions) -> Option<SocketAddr> {
        if let Some(ci) = extensions.get::<ConnectInfo<SocketAddr>>() {
            return Some(ci.0);
        }
        #[cfg(any(test, feature = "fakes"))]
        {
            self.test_remote_addr
        }
        #[cfg(not(any(test, feature = "fakes")))]
        {
            None
        }
    }

    pub fn set_fleet_server_enabled(&self, enabled: bool) {
        *self.fleet_server_enabled.lock().unwrap() = enabled;
    }

    pub fn set_own_egress_ip(&self, ip: impl Into<String>) {
        *self.own_egress_ip.lock().unwrap() = ip.into();
    }
}

/// Middleware enforcing hub method, `fleet_server_enabled`, rate limit, and fleet key
/// availability BEFORE Axum buffers the heartbeat request body (m2).
async fn heartbeat_guard_middleware(
    State(state): State<Arc<HubState>>,
    req: Request,
    next: Next,
) -> Response {
    if req.method() != Method::POST {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            Json(json!({"error": "method not allowed"})),
        )
            .into_response();
    }
    if !*state.fleet_server_enabled.lock().unwrap() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "app": LEGACY_DESKTOP_MARKER,
                "error": "This CashPilotClub Desktop does not accept workers. Desktop and mobile are \
                          spokes of a CashPilotClub server, which is the hub -- point this device at your \
                          CashPilotClub server instead. If you really want this Desktop to act as a hub, \
                          enable it in Settings."
            })),
        )
            .into_response();
    }
    // Go keys the limiter on `RemoteAddr`'s host (fleet_server.go:265-273), which
    // net/http always sets. Without a peer address there is no per-client bucket, so
    // the request is refused instead of sharing one bucket with every other such
    // request ([`serve_hub`] always attaches it).
    let Some(remote) = state.remote_addr(req.extensions()) else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "the client address is unknown"})),
        )
            .into_response();
    };
    let remote_ip = remote.ip().to_string();
    if !state.limiter.allow(&remote_ip, Instant::now()) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error": "rate limit exceeded"})),
        )
            .into_response();
    }
    // Go fleet_server.go:275-278: with no fleet key there is nothing to check a
    // heartbeat against, and Go says so before it reads the body. The handler checks
    // again for a key removed after this point.
    let key_set = state
        .fleet_key
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|k| !k.expose().is_empty());
    if !key_set {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "fleet key not configured"})),
        )
            .into_response();
    }
    next.run(req).await
}

/// Serve the Desktop hub on `listener` until `cancel`, with Go's fleet server deadlines
/// (`startFleetAPI`, fleet_server.go:164-190: read header 5 s, read 15 s, write 15 s,
/// idle 60 s) and the peer address on every request.
pub async fn serve_hub(listener: TcpListener, state: Arc<HubState>, cancel: CancellationToken) {
    crate::go_http::serve_go_style(
        listener,
        hub_router(state),
        crate::go_http::FLEET_API_TIMEOUTS,
        cancel,
    )
    .await;
}

/// Build the Desktop hub Axum [`Router`] (F13, F14, D14, D01).
pub fn hub_router(state: Arc<HubState>) -> Router {
    let heartbeat = Router::new()
        .route("/api/workers/heartbeat", any(handle_worker_heartbeat))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            heartbeat_guard_middleware,
        ));
    let mut router = Router::new()
        .route("/api/health", any(handle_fleet_health))
        .merge(heartbeat);
    if state.metrics_enabled {
        router = router.route("/metrics", get(handle_metrics));
    }
    router.with_state(state)
}

async fn handle_fleet_health(method: Method) -> Response {
    if method != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            Json(json!({"error": "method not allowed"})),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({"status": "ok", "app": LEGACY_DESKTOP_MARKER})),
    )
        .into_response()
}

async fn handle_metrics(State(state): State<Arc<HubState>>, headers: HeaderMap) -> Response {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    let x_api_key = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    let key_guard = state.fleet_key.lock().unwrap();
    match authorize_metrics(state.metrics_enabled, key_guard.as_ref(), auth, x_api_key) {
        MetricsAuthResult::Disabled => StatusCode::NOT_FOUND.into_response(),
        MetricsAuthResult::Unauthorized => (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "invalid API key"})),
        )
            .into_response(),
        MetricsAuthResult::Authorized => {
            drop(key_guard);
            let body = (state.metrics_body)();
            (
                StatusCode::OK,
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/plain; version=0.0.4; charset=utf-8",
                )],
                body,
            )
                .into_response()
        }
    }
}

async fn handle_worker_heartbeat(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let shared_key = {
        let g = state.fleet_key.lock().unwrap();
        match g.as_ref() {
            Some(s) if !s.expose().is_empty() => s.expose().to_owned(),
            _ => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({"error": "fleet key not configured"})),
                )
                    .into_response();
            }
        }
    };

    let body_bytes = match to_bytes(body, MAX_HEARTBEAT_BODY + 1).await {
        Ok(bytes) if bytes.len() <= MAX_HEARTBEAT_BODY => bytes,
        Ok(_) | Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid heartbeat"})),
            )
                .into_response();
        }
    };

    // Match Go's `json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<20)).Decode(&body)`
    // (fleet_server.go:280): decode the first JSON value and ignore trailing bytes.
    let mut de = serde_json::Deserializer::from_slice(&body_bytes);
    let mut body: WorkerHeartbeatBody = match WorkerHeartbeatBody::deserialize(&mut de) {
        Ok(b) => b,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid heartbeat"})),
            )
                .into_response();
        }
    };

    if body.name.trim().is_empty() {
        body.name = body.client_id.clone();
    }
    let name = body.name.trim().to_owned();
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "worker name or client_id is required"})),
        )
            .into_response();
    }

    if reject_desktop_spoke(&body.system_info) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "app": LEGACY_DESKTOP_MARKER,
                "error": "CashPilotClub Desktop cannot pair with another Desktop. \
                          Desktop and mobile are spokes of a CashPilotClub server, which is the hub; \
                          point this device at your CashPilotClub server instead."
            })),
        )
            .into_response();
    }

    let presented = bearer_token(&headers);
    let kind = heartbeat_kind(&body);

    let (mut resp_obj, needs_exits) = {
        let conn = state.conn.lock().unwrap();
        let (stored_hash, confirmed) = match fleet_device_key_state(&conn, kind, &name) {
            Ok(st) => st,
            Err(_) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": "could not record heartbeat"})),
                )
                    .into_response();
            }
        };
        let action = classify_fleet_auth(&stored_hash, confirmed, &presented, &shared_key);
        if action == FleetAuthAction::Reject {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "invalid API key"})),
            )
                .into_response();
        }
        // Go fleet_server.go:353-370: a removal a worker just acknowledged keeps its slug
        // out of that worker's next heartbeat, once, so a heartbeat sent before the
        // removal cannot bring the copy back. The lock is held until the report is
        // written, as Go holds fleetMu.
        let mut services = heartbeat_services(&body);
        let mut report = (kind != "mobile").then(|| heartbeat_report(&body));
        let mut pending = state.fleet_copies.lock();
        if !pending.is_empty()
            && let Some(before) = list_fleet_devices(&conn)
                .ok()
                .and_then(|all| all.into_iter().find(|d| d.kind == kind && d.name == name))
        {
            let suppressed = FleetCopies::take_device(&mut pending, before.id);
            if !suppressed.is_empty() {
                services.retain(|slug| !suppressed.contains(slug));
                if let Some(report) = report.as_mut() {
                    report.containers.retain(|c| !suppressed.contains(&c.slug));
                }
            }
        }
        let device = match upsert_fleet_heartbeat(
            &conn,
            FleetDevice {
                id: 0,
                name: name.clone(),
                kind: kind.to_owned(),
                endpoint: body.url.trim().to_owned(),
                os: body.system_info.os.clone(),
                arch: body.system_info.arch.clone(),
                status: "online".to_owned(),
                services,
                last_seen: Utc::now().to_rfc3339(),
                egress_ip: worker_exit(kind, &body.system_info.egress_ip),
            },
        ) {
            Ok(d) => d,
            Err(_) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": "could not record heartbeat"})),
                )
                    .into_response();
            }
        };
        if let Some(report) = report {
            let _ = set_fleet_report(&conn, kind, &name, &report);
        }
        drop(pending);
        let mut resp = serde_json::Map::new();
        resp.insert("status".to_owned(), json!("ok"));
        resp.insert("worker_id".to_owned(), json!(device.id));
        match action {
            FleetAuthAction::Issue => {
                let issued = match mint_fleet_key().and_then(|k| {
                    set_fleet_device_issued_key(&conn, &state.master_key, kind, &name, &k)?;
                    Ok(k)
                }) {
                    Ok(k) => k,
                    Err(_) => {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error": "could not issue worker key"})),
                        )
                            .into_response();
                    }
                };
                resp.insert("worker_key".to_owned(), json!(issued));
            }
            FleetAuthAction::Ok => {
                let _ = confirm_fleet_device_key(&conn, kind, &name);
            }
            FleetAuthAction::Reject => unreachable!(),
        }
        (resp, kind != "mobile")
    };

    if needs_exits {
        let own = state.own_egress_ip.lock().unwrap().clone();
        let exits = {
            let conn = state.conn.lock().unwrap();
            match list_fleet_devices(&conn) {
                Ok(devices) => {
                    let mut ips = Vec::new();
                    if is_public_ipv4(&own) {
                        ips.push(own);
                    }
                    for d in devices {
                        if d.kind != "mobile"
                            && is_public_ipv4(&d.egress_ip)
                            && !ips.contains(&d.egress_ip)
                        {
                            ips.push(d.egress_ip);
                        }
                    }
                    Some(ips)
                }
                Err(_) => None,
            }
        };
        resp_obj.insert("fleet_exits".to_owned(), json!(exits));
    }

    (StatusCode::OK, Json(Value::Object(resp_obj))).into_response()
}

fn bearer_token(headers: &HeaderMap) -> String {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned()
}
