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
//! - `GET /metrics` (D01): mounted only when `metrics_enabled` is true. It answers this
//!   computer only, as Go does, and asks for the fleet key
//!   (`cashpilot_desktop_runtime::hub_metrics::authorize_metrics`).

use crate::db::{self, FleetDb};
use crate::lead_workers::FleetCopies;
use crate::miners::sanitize_snapshot;
use crate::protocol::{is_public_ipv4, mint_fleet_key};
use crate::store_fleet::{
    FleetContainer, FleetDevice, FleetReport, confirm_fleet_device_key, effective_fleet_status,
    fleet_device_key_state, fleet_offline_after_secs, hash_fleet_key, list_fleet_devices,
    long_silent, set_fleet_device_issued_key, set_fleet_report, upsert_fleet_heartbeat,
};
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use cashpilot_desktop_runtime::hub_metrics::{MetricsAuthResult, authorize_metrics};
use cashpilot_desktop_runtime::keychain::Secret;
use chrono::Utc;
use serde::de;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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

pub(crate) fn null_to_default<'de, D, T>(de: D) -> Result<T, D::Error>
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
    pub db: Arc<dyn FleetDb + Send + Sync>,
    pub master_key: [u8; 32],
    pub fleet_server_enabled: Mutex<bool>,
    pub metrics_enabled: bool,
    pub fleet_key: Mutex<Option<Secret>>,
    /// This computer's own public address now, empty when it is not known.
    pub own_egress_fn: Arc<dyn Fn() -> String + Send + Sync>,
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
    /// `db` is the app itself, so the hub writes the way the app does.
    pub fn new(
        db: Arc<dyn FleetDb + Send + Sync>,
        master_key: [u8; 32],
        fleet_server_enabled: bool,
        metrics_enabled: bool,
        fleet_key: Option<Secret>,
    ) -> Self {
        Self {
            db,
            master_key,
            fleet_server_enabled: Mutex::new(fleet_server_enabled),
            metrics_enabled,
            fleet_key: Mutex::new(fleet_key),
            own_egress_fn: Arc::new(String::new),
            limiter: FleetRateLimiter::new(60, Duration::from_secs(60)),
            metrics_body: Arc::new(|| "# CashPilot Desktop metrics\n".to_owned()),
            fleet_copies: Arc::new(FleetCopies::new()),
            #[cfg(any(test, feature = "fakes"))]
            test_remote_addr: None,
        }
    }

    /// The body of `/metrics` ([`crate::render_metrics`]). It runs on a blocking thread, so it
    /// may read the store.
    pub fn with_metrics_body(mut self, body: Arc<dyn Fn() -> String + Send + Sync>) -> Self {
        self.metrics_body = body;
        self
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

    /// Where the workers' list of the user's other addresses gets the one of this computer. It
    /// is asked at each heartbeat.
    pub fn with_own_egress_fn(mut self, own: Arc<dyn Fn() -> String + Send + Sync>) -> Self {
        self.own_egress_fn = own;
        self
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
                "error": "This CashPilot Club Desktop does not accept workers. Desktop and mobile are \
                          spokes of a CashPilot Club server, which is the hub -- point this device at your \
                          CashPilot Club server instead. If you really want this Desktop to act as a hub, \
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
        // Only this route: any other path is not found.
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            heartbeat_guard_middleware,
        ));
    let mut router = Router::new()
        .route("/api/health", any(handle_fleet_health))
        .merge(heartbeat);
    if state.metrics_enabled {
        router = router.route("/metrics", any(handle_metrics));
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

async fn handle_metrics(
    State(state): State<Arc<HubState>>,
    method: Method,
    extensions: axum::http::Extensions,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET {
        return refusal(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    // The address of the connection, never a header: a header can name any address.
    let local = state
        .remote_addr(&extensions)
        .is_some_and(|peer| peer.ip().to_canonical().is_loopback());
    if !local {
        return refusal(
            StatusCode::FORBIDDEN,
            "metrics are available on loopback only",
        );
    }
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    let x_api_key = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    let authorized = {
        let key = state.fleet_key.lock().unwrap();
        authorize_metrics(state.metrics_enabled, key.as_ref(), auth, x_api_key)
    };
    match authorized {
        MetricsAuthResult::Disabled => StatusCode::NOT_FOUND.into_response(),
        MetricsAuthResult::Unauthorized => refusal(StatusCode::UNAUTHORIZED, "invalid API key"),
        MetricsAuthResult::Authorized => {
            let body = Arc::clone(&state.metrics_body);
            match tokio::task::spawn_blocking(move || body()).await {
                Ok(text) => (
                    StatusCode::OK,
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "text/plain; version=0.0.4; charset=utf-8",
                    )],
                    text,
                )
                    .into_response(),
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
    }
}

fn refusal(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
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
                "error": "CashPilot Club Desktop cannot pair with another Desktop. \
                          Desktop and mobile are spokes of a CashPilot Club server, which is the hub; \
                          point this device at your CashPilot Club server instead."
            })),
        )
            .into_response();
    }

    let presented = bearer_token(&headers);
    let kind = heartbeat_kind(&body);

    // The database can wait for a purge or another process, so it gets its own thread.
    let answer = tokio::task::spawn_blocking(move || {
        let recorded = record_heartbeat(&state, &body, kind, &name, &presented, &shared_key)?;
        let mut resp = serde_json::Map::new();
        resp.insert("status".to_owned(), json!("ok"));
        resp.insert("worker_id".to_owned(), json!(recorded.device_id));
        if let Some(key) = recorded.issued_key {
            resp.insert("worker_key".to_owned(), json!(key));
        }
        if kind != "mobile" {
            resp.insert("fleet_exits".to_owned(), json!(hub_fleet_exits(&state)));
        }
        Ok(resp)
    })
    .await;
    match answer {
        Ok(Ok(resp)) => (StatusCode::OK, Json(Value::Object(resp))).into_response(),
        Ok(Err((status, error))) => refusal(status, error),
        Err(_) => refusal(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not record heartbeat",
        ),
    }
}

/// A heartbeat that was written.
struct Recorded {
    device_id: i64,
    issued_key: Option<String>,
    /// The device came online, its services changed or it takes commands now, so the window reads
    /// the state again.
    changed: bool,
    /// Writes that failed and cost the heartbeat nothing.
    failed: Vec<String>,
}

/// Go `recordWorkerHeartbeat` (fleet_server.go:320-432). The whole heartbeat is one write
/// transaction under the lock that a remote removal, an added or removed device and the
/// sweep take too: an error leaves the device as it was, and its key is never half changed.
fn record_heartbeat(
    state: &HubState,
    body: &WorkerHeartbeatBody,
    kind: &'static str,
    name: &str,
    presented: &str,
    shared_key: &str,
) -> Result<Recorded, (StatusCode, &'static str)> {
    let copies = &state.fleet_copies;
    let mut pending = copies.lock();
    let mut no_key = false;
    // `None` is a refused key. An error undoes the whole heartbeat.
    let written = db::write(state.db.as_ref(), |conn| {
        no_key = false;
        let (stored_hash, confirmed) = fleet_device_key_state(conn, kind, name)?;
        let action = classify_fleet_auth(&stored_hash, confirmed, presented, shared_key);
        if action == FleetAuthAction::Reject {
            return Ok(None);
        }
        let before = list_fleet_devices(conn)?
            .into_iter()
            .find(|d| d.kind == kind && d.name == name);
        // A removal that a worker just acknowledged keeps its slug out of that worker's next
        // heartbeat, once, so a heartbeat sent before the removal cannot bring the copy back.
        let removed = before
            .as_ref()
            .map(|d| FleetCopies::removed_from(&pending, d.id))
            .unwrap_or_default();
        let mut services = heartbeat_services(body);
        services.retain(|slug| !removed.contains(slug));
        let device = upsert_fleet_heartbeat(
            conn,
            FleetDevice {
                id: 0,
                name: name.to_owned(),
                kind: kind.to_owned(),
                endpoint: body.url.trim().to_owned(),
                os: body.system_info.os.clone(),
                arch: body.system_info.arch.clone(),
                status: "online".to_owned(),
                services,
                last_seen: Utc::now().to_rfc3339(),
                egress_ip: worker_exit(kind, &body.system_info.egress_ip),
            },
        )?;
        let mut failed = Vec::new();
        if kind != "mobile" {
            let mut report = heartbeat_report(body);
            report.containers.retain(|c| !removed.contains(&c.slug));
            failed.extend(set_fleet_report(conn, kind, name, &report).err());
        }
        let mut issued_key = None;
        let mut takes_commands_now = false;
        if action == FleetAuthAction::Issue {
            let key = mint_fleet_key().and_then(|key| {
                set_fleet_device_issued_key(conn, &state.master_key, kind, name, &key)?;
                Ok(key)
            });
            match key {
                Ok(key) => issued_key = Some(key),
                Err(why) => {
                    no_key = true;
                    return Err(why);
                }
            }
        } else {
            let saved = confirm_fleet_device_key(conn, kind, name);
            takes_commands_now = saved.is_ok() && !confirmed;
            failed.extend(saved.err());
        }
        // The status the window last drew: a worker stored as online but silent for too long
        // is already offline there.
        let changed = takes_commands_now
            || before.is_none_or(|b| {
                let limit = fleet_offline_after_secs(&b.kind);
                effective_fleet_status(&b.status, &b.last_seen, limit, Utc::now()) != device.status
                    || !same_services(&b.services, &device.services)
            });
        Ok(Some(Recorded {
            device_id: device.id,
            issued_key,
            changed,
            failed,
        }))
    });
    if let Ok(Some(recorded)) = &written {
        pending.retain(|(id, _)| *id != recorded.device_id);
    }
    drop(pending);
    match written {
        Ok(Some(recorded)) => {
            if recorded.changed {
                copies.announce();
            }
            for why in &recorded.failed {
                copies.emit_error(HEARTBEAT_ERRORS, why);
            }
            Ok(recorded)
        }
        Ok(None) => Err((StatusCode::UNAUTHORIZED, "invalid API key")),
        Err(why) => {
            copies.emit_error(HEARTBEAT_ERRORS, &why);
            let error = if no_key {
                "could not issue worker key"
            } else {
                "could not record heartbeat"
            };
            Err((StatusCode::INTERNAL_SERVER_ERROR, error))
        }
    }
}

/// Where Go reports a heartbeat that could not be saved.
const HEARTBEAT_ERRORS: &str = "fleet-heartbeat";

/// Go `sameServiceSet`: order and repeats say nothing.
pub(crate) fn same_services(a: &[String], b: &[String]) -> bool {
    a.iter().collect::<BTreeSet<_>>() == b.iter().collect::<BTreeSet<_>>()
}

/// Go `hubFleetExits`: the public address of every computer that reports here, and this
/// one's own. `None` when the devices cannot be read, so the worker keeps the list it has.
/// An address of a device that is silent for long may belong to somebody else by now.
fn hub_fleet_exits(state: &HubState) -> Option<Vec<String>> {
    let own = (state.own_egress_fn)();
    let devices = db::read(state.db.as_ref(), list_fleet_devices).ok()?;
    let now = Utc::now();
    let reported = devices
        .into_iter()
        .filter(|d| d.kind != "mobile" && !long_silent(&d.last_seen, now))
        .map(|d| d.egress_ip);
    let mut ips = Vec::new();
    for ip in std::iter::once(own).chain(reported) {
        if is_public_ipv4(&ip) && !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    Some(ips)
}

fn bearer_token(headers: &HeaderMap) -> String {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned()
}
