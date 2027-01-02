//! Server -> worker HTTP proxy client, URL/key resolution, error sanitization,
//! and password step-up HMAC signing, ported from 3.x `app/main.py` and `app/step_up.py`.

use std::{
    collections::BTreeMap,
    sync::OnceLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use cashpilot_config::secrets::Secret;
use cashpilot_fleet_tls::connections::{Closable, Registered};
use cashpilot_server_auth::{AuthMethod, AuthState, Principal, Role, verify_password};
use cashpilot_store_server::ServerStore;
use regex::Regex;
use reqwest::{Method, header::HeaderMap};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    fleet_bridge::is_phone_system_info,
    fleet_links::{self, Outgoing},
    live_routes::load_catalog,
    outside::{ReadError, read_capped},
};

pub const APPROVAL_HEADER: &str = "X-CashPilot-Step-Up";
pub const ACTION_CUSTOM_IMAGE: &str = "deploy-custom-image";
pub const ACTION_RESTORE: &str = "restore-backup";
pub const ACTION_LEAVE_ROUTE: &str = "leave-route";
pub const ACTION_DELETE_CRITICAL: &str = "delete-critical-volumes";
pub const ACTION_SET_OWNER_PASSWORD: &str = "set-owner-password";
pub const ACTION_MAKE_OWNER: &str = "make-owner";
pub const APPROVAL_TTL_SECONDS: i64 = 300;
const KEY_LABEL: &[u8] = b"cashpilot-step-up-v1";
const CRITICAL_SET_MAX: usize = 4096;
const WORKER_TEXT_MAX: usize = 400;
/// The largest answer read from a worker. The largest it sends is a backup bundle: 64 MiB of
/// archive in base64, below 87 MiB. Container logs stop at 32 MiB before JSON escaping.
const MAX_WORKER_ANSWER: usize = 128 * 1024 * 1024;
/// The same about its browsers. The server reads these for everybody who opens that page.
const MAX_BROWSER_ANSWER: usize = 1024 * 1024;
const MASK_MIN_LEN: usize = 8;
const START_SETTLE_SECONDS: u64 = 120;
const SIDECAR_STOP_SECONDS: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiErrorKind {
    WorkerRefusedKey,
    MalformedWorkerJson,
    WorkerFailed,
    AnswerTooLarge,
}

/// Structured HTTP error produced by server -> worker proxy operations.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub detail: Value,
    pub outcome_unknown: bool,
    pub(crate) retry_after: Option<u64>,
    pub(crate) worker_text: bool,
    pub(crate) plain_text: bool,
    pub(crate) body_parse_reject: bool,
    pub(crate) kind: Option<ApiErrorKind>,
}

impl ApiError {
    pub fn new(status: StatusCode, detail: impl Into<Value>) -> Self {
        Self {
            status,
            detail: detail.into(),
            outcome_unknown: false,
            retry_after: None,
            worker_text: false,
            plain_text: false,
            body_parse_reject: false,
            kind: None,
        }
    }

    pub fn no_answer(status: StatusCode, detail: impl Into<Value>) -> Self {
        Self {
            status,
            detail: detail.into(),
            outcome_unknown: true,
            retry_after: None,
            worker_text: false,
            plain_text: false,
            body_parse_reject: false,
            kind: None,
        }
    }

    pub(crate) fn internal_plain() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            detail: Value::String("Internal Server Error".to_owned()),
            outcome_unknown: false,
            retry_after: None,
            worker_text: false,
            plain_text: true,
            body_parse_reject: false,
            kind: None,
        }
    }

    pub(crate) fn body_parse_reject() -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            detail: Value::String("There was an error parsing the body".to_owned()),
            outcome_unknown: false,
            retry_after: None,
            worker_text: false,
            plain_text: false,
            body_parse_reject: true,
            kind: None,
        }
    }

    pub fn error_code(&self) -> Option<&str> {
        self.detail.get("error").and_then(Value::as_str)
    }

    pub(crate) fn is_worker_key_refusal(&self) -> bool {
        self.kind == Some(ApiErrorKind::WorkerRefusedKey)
    }

    pub(crate) fn is_malformed_worker_json(&self) -> bool {
        self.kind == Some(ApiErrorKind::MalformedWorkerJson)
    }

    /// The worker answered with a 5xx: it may have failed halfway.
    pub(crate) fn worker_failed(&self) -> bool {
        self.kind == Some(ApiErrorKind::WorkerFailed)
    }

    fn with_kind(mut self, kind: ApiErrorKind) -> Self {
        self.kind = Some(kind);
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if self.plain_text {
            return crate::pycompat::internal_server_error();
        }
        let mut response = (self.status, Json(json!({ "detail": self.detail }))).into_response();
        if let Some(wait) = self.retry_after {
            response.headers_mut().insert("retry-after", wait.into());
        }
        if self.body_parse_reject {
            response
                .extensions_mut()
                .insert(cashpilot_server_auth::BodyParseReject);
        }
        response
    }
}

/// Decoded worker row from SQLite `workers`.
#[derive(Debug, Clone)]
pub struct WorkerRecord {
    pub id: i64,
    pub client_id: String,
    pub name: String,
    pub url: String,
    pub status: String,
    pub containers_raw: String,
    pub apps_raw: String,
    pub system_info_raw: String,
    pub system_info: Value,
    pub api_key_enc: Option<String>,
    pub key_confirmed: bool,
}

impl WorkerRecord {
    pub fn is_desktop(&self) -> bool {
        self.system_info["device_type"] == "desktop"
    }

    pub fn is_android(&self) -> bool {
        is_phone_system_info(Some(&self.system_info))
    }

    pub fn features(&self) -> Vec<String> {
        self.system_info
            .get("features")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The worker's last report came before its Docker answered, so it lists no feature that
    /// needs Docker. Such a worker is not too old: this is what to answer instead. One that went
    /// away before its next report is offline, and waiting does not help.
    pub(crate) fn starting_refusal(&self, lang: &str) -> Option<ApiError> {
        if self.system_info["starting"] != true || self.system_info["docker_available"] == true {
            return None;
        }
        let (status, key) = if self.status == "online" {
            (StatusCode::CONFLICT, "api.worker_still_starting")
        } else {
            (StatusCode::SERVICE_UNAVAILABLE, "api.worker_offline")
        };
        Some(ApiError::new(status, tr(lang, key, Value::Null)))
    }

    pub fn arch(&self) -> Option<&str> {
        self.system_info.get("arch").and_then(Value::as_str)
    }
}

pub fn load_worker(store: &ServerStore, worker_id: i64) -> Option<WorkerRecord> {
    try_worker(store, worker_id).unwrap_or_default()
}
fn worker_query_error(_: rusqlite::Error) -> ApiError {
    ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
}
pub(crate) fn try_worker(
    store: &ServerStore,
    worker_id: i64,
) -> Result<Option<WorkerRecord>, ApiError> {
    store.with_connection(|conn| {
        conn.query_row(
            "SELECT id, client_id, COALESCE(name, ''), COALESCE(url, ''), \
             COALESCE(status, 'offline'), COALESCE(containers, '[]'), \
             COALESCE(apps, '[]'), COALESCE(system_info, '{}'), \
             api_key_enc, COALESCE(key_confirmed, 0) \
             FROM workers WHERE id = ?1",
            rusqlite::params![worker_id],
            |r| {
                let si_raw: String = r.get(7)?;
                let system_info: Value = crate::placement::decode_info_lossy(Some(&si_raw));
                Ok(WorkerRecord {
                    id: r.get(0)?,
                    client_id: r.get(1)?,
                    name: r.get(2)?,
                    url: r.get(3)?,
                    status: r.get(4)?,
                    containers_raw: r.get(5)?,
                    apps_raw: r.get(6)?,
                    system_info_raw: si_raw,
                    system_info,
                    api_key_enc: r.get(8)?,
                    key_confirmed: r.get::<_, i64>(9)? != 0,
                })
            },
        )
        .optional()
        .map_err(worker_query_error)
    })
}

pub fn list_workers(store: &ServerStore) -> Vec<WorkerRecord> {
    try_workers(store).unwrap_or_default()
}
pub(crate) fn try_workers(store: &ServerStore) -> rusqlite::Result<Vec<WorkerRecord>> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, client_id, COALESCE(name, ''), COALESCE(url, ''), \
             COALESCE(status, 'offline'), COALESCE(containers, '[]'), \
             COALESCE(apps, '[]'), COALESCE(system_info, '{}'), \
             api_key_enc, COALESCE(key_confirmed, 0) \
             FROM workers ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let si_raw: String = r.get(7)?;
            let system_info: Value = crate::placement::decode_info_lossy(Some(&si_raw));
            Ok(WorkerRecord {
                id: r.get(0)?,
                client_id: r.get(1)?,
                name: r.get(2)?,
                url: r.get(3)?,
                status: r.get(4)?,
                containers_raw: r.get(5)?,
                apps_raw: r.get(6)?,
                system_info_raw: si_raw,
                system_info,
                api_key_enc: r.get(8)?,
                key_confirmed: r.get::<_, i64>(9)? != 0,
            })
        })?;
        rows.collect()
    })
}

/// Port of `app/main.py:_resolve_worker_id` (lines 514-535).
pub fn resolve_worker_id_for(
    store: &ServerStore,
    worker_id: Option<i64>,
    locale: &str,
) -> Result<i64, ApiError> {
    if let Some(wid) = worker_id {
        return Ok(wid);
    }
    let online: Vec<WorkerRecord> = try_workers(store)
        .map_err(worker_query_error)?
        .into_iter()
        .filter(|w| w.status == "online" && !w.url.is_empty() && !w.is_desktop())
        .collect();
    match online.len() {
        1 => Ok(online[0].id),
        0 => Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            tr(locale, "api.no_workers_online_can_receive", Value::Null),
        )),
        _ => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                locale,
                "api.worker_id_required_multiple_workers",
                Value::Null,
            ),
        )),
    }
}

/// Confirmed per-worker key for `worker`, or `None` (`app/main.py:_confirmed_worker_key`).
pub fn confirmed_worker_key(store: &ServerStore, worker: &WorkerRecord) -> Option<String> {
    if !worker.key_confirmed {
        return None;
    }
    worker
        .api_key_enc
        .as_deref()
        .filter(|s| !s.is_empty())
        .and_then(|enc| store.fernet().decrypt_value(enc).ok())
        .filter(|s| !s.is_empty())
}

/// Port of `app/main.py:_get_verified_worker_url` (lines 8526-8578).
/// A worker accepts the shared fleet key for enrollment only, so outbound calls
/// always require the worker's confirmed own key.
async fn get_verified_worker_url(
    store: &ServerStore,
    worker: Option<&WorkerRecord>,
    pinned: bool,
    lang: &str,
) -> Result<(url::Url, Option<String>, Option<std::net::SocketAddr>), ApiError> {
    let Some(worker) = worker else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            tr(lang, "api.worker_not_found", Value::Null),
        ));
    };
    if worker.url.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            tr(
                lang,
                "api.device_only_reports_cashpilot_server",
                Value::Null,
            ),
        ));
    }
    if worker.status != "online" {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            tr(lang, "api.worker_offline", Value::Null),
        ));
    }
    let raw = worker.url.trim();
    let bad = |key| ApiError::new(StatusCode::BAD_REQUEST, tr(lang, key, Value::Null));
    let scheme = raw
        .split_once(':')
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                lang,
                "api.invalid_worker_url_scheme",
                json!({"scheme":scheme}),
            ),
        ));
    }
    let mut base_url = url::Url::parse(raw).map_err(|_| bad("api.worker_url_has_no_host"))?;
    if !base_url.username().is_empty() || base_url.password().is_some() || raw.contains('\\') {
        return Err(bad("api.worker_s_address_cannot_parsed"));
    }
    // The worker's one port speaks TLS too, so a pinned worker keeps the address it reports.
    let https;
    let raw = if pinned && base_url.scheme() == "http" {
        let port = base_url.port_or_known_default();
        let _ = base_url.set_scheme("https");
        let _ = base_url.set_port(port);
        https = base_url.to_string();
        https.as_str()
    } else {
        raw
    };
    let pin = crate::worker_url::pin(&base_url, raw, lang).await?;
    let Some(own_key) = confirmed_worker_key(store, worker) else {
        let key = if worker.key_confirmed && !worker.client_id.is_empty() {
            if worker.is_desktop() {
                "api.desktop_key_unreadable"
            } else {
                "api.worker_key_unreadable"
            }
        } else if worker.is_desktop() {
            "api.desktop_has_not_finished_joining"
        } else {
            "api.worker_still_joining"
        };
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            tr(lang, key, Value::Null),
        ));
    };
    Ok((base_url, Some(own_key), pin))
}

/// Embedded Mozilla root store so outbound HTTPS works inside minimal Docker
/// images that do not ship system CA certificates.
pub(crate) fn outbound_roots() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    if let Ok(file) = std::env::var("SSL_CERT_FILE")
        && !file.trim().is_empty()
    {
        add_pem_roots_from_file(&mut roots, std::path::Path::new(file.trim()));
    }
    roots
}

fn add_pem_roots_from_file(roots: &mut rustls::RootCertStore, path: &std::path::Path) {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    if path.is_file()
        && let Ok(certs) = CertificateDer::pem_file_iter(path)
    {
        for cert in certs.flatten() {
            let _ = roots.add(cert);
        }
    }
}

#[cfg(test)]
pub(crate) fn outbound_roots_count() -> usize {
    outbound_roots().len()
}

pub(crate) fn ensure_tls_provider() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Build a `reqwest::ClientBuilder` configured with the `ring` crypto provider
/// and embedded `webpki-roots`, with `reqwest`'s own environment proxy reading disabled.
#[allow(deprecated)]
fn tls_client_builder() -> Result<reqwest::ClientBuilder, ()> {
    ensure_tls_provider();
    let tls = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| ())?
    .with_root_certificates(outbound_roots())
    .with_no_client_auth();
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .no_proxy())
}

/// Apply `collectors-live` proxy environment rules to a `reqwest::ClientBuilder`:
/// disables `reqwest`'s built-in env reader, validates configured proxies up front so
/// unreadable values fail closed, gives lower-case variables precedence, honors `NO_PROXY`,
/// supports raw special characters in proxy logins, and resolves `socks5://` DNS at the proxy.
pub(crate) fn apply_outbound_proxy(
    builder: reqwest::ClientBuilder,
    env: cashpilot_collectors_live::proxy::ProxyEnv,
) -> Result<reqwest::ClientBuilder, ()> {
    env.validate().map_err(|_| ())?;
    let proxy = reqwest::Proxy::custom(move |target: &url::Url| {
        let raw = env.resolve_for(target)?;
        cashpilot_collectors_live::proxy::parse_reqwest_proxy_url(&raw).ok()
    });
    Ok(builder.no_proxy().proxy(proxy))
}

/// Build an outbound `reqwest::ClientBuilder` using explicit `ProxyEnv` rules.
pub fn outbound_client_builder_with_env(
    env: cashpilot_collectors_live::proxy::ProxyEnv,
) -> Result<reqwest::ClientBuilder, String> {
    let builder = tls_client_builder().map_err(|()| "TLS client setup failed".to_owned())?;
    apply_outbound_proxy(builder, env)
        .map_err(|()| "invalid proxy environment configuration".to_owned())
}

/// Build an outbound `reqwest::ClientBuilder` configured with the `ring` crypto
/// provider, embedded `webpki-roots`, and fail-closed `ProxyEnv` resolution.
pub(crate) fn outbound_client_builder() -> Result<reqwest::ClientBuilder, ()> {
    outbound_client_builder_with_env(cashpilot_collectors_live::proxy::ProxyEnv::from_process_env())
        .map_err(|_| ())
}

/// The client for one call to a worker. Without `pinned_tls` it sends nothing when the worker got
/// its pin in the meantime.
pub(crate) fn http_client(
    store: &ServerStore,
    worker_id: i64,
    host: &str,
    pin: Option<std::net::SocketAddr>,
    pinned_tls: Option<rustls::ClientConfig>,
    locale: &str,
) -> Result<reqwest::Client, ApiError> {
    let fail = || {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            tr(locale, "api.worker_communication_failed", Value::Null),
        )
    };
    // Keep the original authority for Host, TLS SNI and certificate checks.
    // Worker calls on the LAN bypass outbound proxy environment variables.
    let mut builder = match pinned_tls {
        Some(tls) => reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .https_only(true)
            .no_proxy(),
        None => tls_client_builder()
            .map_err(|_| fail())?
            .connector_layer(fleet_links::PinCheck {
                store: store.clone(),
                worker_id,
            }),
    };
    if let Some(addr) = pin {
        builder = builder.resolve(host, addr);
    }
    builder
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| fail())
}

pub fn catalog_stop_timeout(slug: &str) -> u64 {
    let cat = load_catalog();
    let raw = cat
        .get(slug)
        .and_then(|s| s.data().get("docker"))
        .and_then(|d| d.get("stop_timeout"));
    stop_timeout_seconds(raw)
}

fn stop_timeout_seconds(raw: Option<&Value>) -> u64 {
    match raw {
        Some(Value::Number(n)) => n.as_i64().filter(|&v| v > 0).map_or(30, |v| v as u64),
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&v| v > 0)
            .map_or(30, |v| v as u64),
        _ => 30,
    }
}

pub fn deploy_timeout(slug: &str) -> Duration {
    Duration::from_secs(60 + catalog_stop_timeout(slug) + START_SETTLE_SECONDS)
}

pub fn image_update_wait(slug: &str) -> u64 {
    START_SETTLE_SECONDS + 30 + catalog_stop_timeout(slug)
}

pub fn command_timeout(store: &ServerStore, slug: &str, worker_id: i64, command: &str) -> Duration {
    let stop_t = catalog_stop_timeout(slug);
    let mut secs: u64 = if matches!(command, "stop" | "restart" | "remove") {
        30 + stop_t
    } else {
        30
    };
    if matches!(command, "stop" | "restart") {
        secs += deploy_timeout(slug).as_secs() + image_update_wait(slug);
    }
    if command == "remove" {
        let fence_gated = load_catalog()
            .get(slug)
            .and_then(|s| s.data().get("docker"))
            .and_then(|d| d.get("fence_gated"))
            .and_then(Value::as_bool)
            == Some(true);
        if fence_gated {
            secs += deploy_timeout(slug).as_secs() + image_update_wait(slug);
        }
        let copies: u64 = store.with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM proxied_copies WHERE worker_id = ?1 AND slug = ?2",
                rusqlite::params![worker_id, slug],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as u64
        });
        secs += (catalog_stop_timeout(slug) + SIDECAR_STOP_SECONDS) * copies;
    }
    Duration::from_secs(secs)
}

fn hex64_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9a-f]{64}$").unwrap())
}

fn slug_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A[a-z0-9][a-z0-9_-]*\z").unwrap())
}

fn ack_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z_]{1,32}$").unwrap())
}

pub fn deploy_target_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:none|[0-9a-f]{12,64})$").unwrap())
}

/// Port of `app/main.py:_safe_worker_detail` (lines 8589-8720).
fn safe_worker_detail(body: &Value) -> Option<Value> {
    let detail = body.get("detail")?.as_object()?;
    let error = detail.get("error")?.as_str()?;

    if error == "confirm_proxy_start_targets" {
        let targets = detail.get("expected_containers")?.as_object()?;
        let proof = detail.get("group_approval")?.as_str()?;
        if !hex64_re().is_match(proof) || targets.is_empty() {
            return None;
        }
        let valid = targets.iter().all(|(k, v)| {
            slug_re().is_match(k) && v.as_str().is_some_and(|cid| hex64_re().is_match(cid))
        });
        if !valid {
            return None;
        }
        return Some(json!({
            "error": error,
            "message": "Starting this copy requires replacing containers in its shared tunnel.",
            "expected_containers": targets,
            "group_approval": proof,
        }));
    }
    if error == cashpilot_desktop_instances_api::REFUSAL {
        return crate::desktops::safe_refusal(detail);
    }
    if error == "proxied_copy_stopped" {
        return Some(json!({
            "error": error,
            "message": "The proxied copy is stopped.",
        }));
    }
    if error == "acknowledge_reduced_isolation" {
        let needs: Vec<String> = detail
            .get("needs")?
            .as_array()?
            .iter()
            .filter_map(|v| v.as_str())
            .filter(|s| ack_re().is_match(s))
            .map(str::to_owned)
            .collect();
        if needs.is_empty() {
            return None;
        }
        let msg: String = detail
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(WORKER_TEXT_MAX)
            .collect();
        return Some(json!({
            "error": error,
            "needs": needs,
            "message": msg,
        }));
    }
    if error == "deploy_target_changed" {
        let actual = detail.get("current_container")?.as_str()?;
        if !deploy_target_id_re().is_match(actual) {
            return None;
        }
        return Some(json!({
            "error": error,
            "message": "The container changed or needs approval. Review it and use Redeploy.",
            "current_container": actual,
        }));
    }
    if matches!(
        error,
        "self_update_unavailable"
            | "isolation_check_busy"
            | "isolation_check_unavailable"
            | "gvisor_check_busy"
            | "gvisor_check_unavailable"
            | "critical_volume_mount"
            | "step_up_required"
            | "step_up_rejected"
            | "restore_unfinished"
            | "restore_cleared"
            | "route_locked"
            | "proxied_only"
            | "route_not_tunnel"
            | "route_unknown"
            | "routed_copy_may_exist"
            | "proxy_recovery_conflict"
            | "invalid_proxy_start_approval"
            | "tunnel_tripped"
            | "copy_not_found"
            | "image_update_rolled_back"
            | "image_update_restore_failed"
            | "image_update_restore_failed_unverified"
            | "image_update_unverified"
            | "image_update_unsupported"
            | "image_check_failed"
            | "container_stopped"
    ) {
        return Some(json!({
            "error": error,
            "message": detail.get("message").and_then(Value::as_str).unwrap_or(""),
        }));
    }
    if error != "critical_volume" {
        return None;
    }
    let blocked = detail.get("blocked")?.as_array()?;
    let reviewed = detail
        .get("critical_set")
        .and_then(Value::as_str)
        .map(|s| s.chars().take(CRITICAL_SET_MAX).collect::<String>())
        .unwrap_or_default();
    let clean_blocked: Vec<Value> = blocked
        .iter()
        .filter_map(Value::as_object)
        .map(|b| {
            json!({
                "volume": b.get("volume").and_then(Value::as_str).unwrap_or(""),
                "target": b.get("target").and_then(Value::as_str).unwrap_or(""),
                "holds": b.get("holds").and_then(Value::as_str).unwrap_or(""),
            })
        })
        .collect();
    Some(json!({
        "error": error,
        "message": detail.get("message").and_then(Value::as_str).unwrap_or(""),
        "hint": detail.get("hint").and_then(Value::as_str).unwrap_or(""),
        "critical_set": reviewed,
        "blocked": clean_blocked,
    }))
}

/// Port of `app/main.py:_worker_refusal_text` (lines 8741-8765).
fn worker_refusal_text(status: u16, body: &Value, sent: Option<&Value>) -> Option<String> {
    if !matches!(status, 400 | 403 | 404 | 409 | 503) {
        return None;
    }
    let detail = body.get("detail")?.as_str()?;
    if detail == "Not Found" {
        return None;
    }
    let mut text = detail.to_owned();
    if let Some(passphrase) = sent
        .and_then(|s| s.get("passphrase"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        mask_passphrase_str(&mut text, passphrase);
    }
    if let Some(env) = sent.and_then(|s| s.get("env")).and_then(Value::as_object) {
        let mut vals: Vec<String> = env
            .values()
            .filter_map(|v| match v {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                other => Some(other.to_string()),
            })
            .filter(|s| s.len() >= MASK_MIN_LEN)
            .collect();
        vals.sort_by_key(|v| std::cmp::Reverse(v.len()));
        for v in vals {
            text = text.replace(&v, "***");
        }
    }
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let printable: String = collapsed.chars().filter(|c| !c.is_control()).collect();
    if printable.is_empty() {
        return None;
    }
    if printable.chars().count() > WORKER_TEXT_MAX {
        let cut: String = printable.chars().take(WORKER_TEXT_MAX - 1).collect();
        Some(format!("{}\u{2026}", cut.trim_end()))
    } else {
        Some(printable)
    }
}

fn mask_passphrase_str(text: &mut String, passphrase: &str) {
    if let Ok(quoted) = serde_json::to_string(passphrase) {
        let escaped = &quoted[1..quoted.len() - 1];
        if escaped != passphrase && text.contains(escaped) {
            *text = text.replace(escaped, "***");
        }
    }
    if text.contains(passphrase) {
        *text = text.replace(passphrase, "***");
    }
}

fn mask_passphrase_value(val: &mut Value, sent: Option<&Value>) {
    let Some(passphrase) = sent
        .and_then(|s| s.get("passphrase"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    match val {
        Value::String(s) => {
            mask_passphrase_str(s, passphrase);
        }
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "error" {
                    continue;
                }
                mask_passphrase_value(v, sent);
            }
        }
        Value::Array(arr) => {
            for v in arr.iter_mut() {
                mask_passphrase_value(v, sent);
            }
        }
        _ => {}
    }
}

/// Port of `app/main.py:_worker_failure_text` (lines 8774-8778).
pub(crate) fn worker_failure_text(status: u16) -> String {
    if status == 404 {
        "The worker does not know this request (HTTP 404); it may be older than the UI, so update it"
            .to_owned()
    } else {
        format!("Worker request failed (HTTP {status}); the worker's log has the reason")
    }
}

/// Accept only canonical service ids.
pub fn validate_slug(slug: &str, locale: &str) -> Result<(), ApiError> {
    if !slug_re().is_match(slug) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            tr(locale, "api.service_not_found", json!({"slug": slug})),
        ));
    }
    Ok(())
}

fn desktop_field_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_valid_desktop_expected_container(expected: &str) -> bool {
    expected == "none"
        || (expected.len() >= 12
            && expected.len() <= 64
            && expected.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn desktop_deploy_path_slug(path: &str) -> Option<&str> {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() == 5
        && parts[0].is_empty()
        && parts[1] == "api"
        && parts[2] == "containers"
        && parts[4] == "deploy-checked"
        && !parts[3].is_empty()
        && parts[3].bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
    {
        Some(parts[3])
    } else {
        None
    }
}

fn is_ordinary_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn refuse_desktop_wallet_payload(
    store: &ServerStore,
    worker_id: i64,
    path: &str,
    payload: &Value,
    locale: &str,
) -> Result<(), ApiError> {
    let cat = load_catalog();
    let parts: Vec<&str> = path.split('/').collect();
    let path_slug = match parts.as_slice() {
        [
            "",
            "api",
            "containers",
            slug,
            "deploy" | "deploy-checked" | "restore",
        ] => Some(*slug),
        ["", "api", "proxied", slug, _, "deploy"] => Some(*slug),
        _ => None,
    };
    if let Some(slug) = path_slug
        && let Some(svc) = cat.get(slug)
        && crate::action_routes::wallet::seed_key(svc.data()).is_some()
    {
        return Err(crate::action_routes::wallet::desktop_refusal_error(
            Some(svc.data()),
            locale,
            false,
            false,
        ));
    }
    let mut wallet_fields: std::collections::HashMap<String, Option<Value>> = [
        ("walletseed", None),
        ("seedphrase", None),
        ("recoveryphrase", None),
        ("mnemonic", None),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    for svc in cat.services() {
        if let Some(sk) = crate::action_routes::wallet::seed_key(svc.data()) {
            wallet_fields.insert(desktop_field_name(sk), Some(svc.data().clone()));
        }
    }

    let mut keys: Vec<String> = path_slug.map(|s| vec![s.to_owned()]).unwrap_or_default();
    let mut string_values: Vec<(Vec<String>, String)> = Vec::new();
    let mut stack: Vec<(Vec<String>, &Value)> = vec![(Vec::new(), payload)];
    while let Some((fpath, cur)) = stack.pop() {
        match cur {
            Value::Object(map) => {
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                entries.reverse();
                for (k, v) in entries {
                    let norm = desktop_field_name(k);
                    if let Some(svc_opt) = wallet_fields.get(&norm) {
                        return Err(crate::action_routes::wallet::desktop_refusal_error(
                            svc_opt.as_ref(),
                            locale,
                            false,
                            false,
                        ));
                    }
                    keys.push(k.clone());
                    let mut next = fpath.clone();
                    next.push(k.clone());
                    stack.push((next, v));
                }
            }
            Value::Array(arr) => {
                for (i, v) in arr.iter().enumerate().rev() {
                    let mut next = fpath.clone();
                    next.push(i.to_string());
                    stack.push((next, v));
                }
            }
            Value::String(text) => {
                string_values.push((fpath, text.clone()));
            }
            _ => {}
        }
    }

    if keys
        .iter()
        .any(|k| crate::action_routes::wallet::contains_pasted_phrase(k))
    {
        return Err(crate::action_routes::wallet::desktop_refusal_error(
            None, locale, false, false,
        ));
    }
    for (fpath, value) in &string_values {
        if crate::action_routes::wallet::contains_pasted_phrase(value) {
            let root = fpath.first().map(String::as_str).unwrap_or("");
            let location = if root == "env" && fpath.len() > 1 && is_ordinary_env_name(&fpath[1]) {
                format!("environment variable {}", fpath[1])
            } else if matches!(root, "image" | "command" | "entrypoint" | "slug" | "name") {
                format!("the {root} field")
            } else {
                "a deploy field".to_owned()
            };
            return Err(crate::action_routes::wallet::desktop_refusal_with_recovery(
                None,
                locale,
                &format!(
                    " Words in {location} match a recovery phrase. Change that field and try again."
                ),
            ));
        }
    }

    let field_set: std::collections::HashSet<String> = wallet_fields.keys().cloned().collect();
    let known =
        crate::action_routes::wallet::saved_wallet_phrases(store, &field_set).map_err(|err| {
            let svc_label = path_slug.unwrap_or("unknown");
            eprintln!(
                "Failed to read saved wallet phrases for {svc_label} on worker {worker_id}: {err}"
            );
            ApiError::internal_plain()
        })?;
    if known.is_empty() {
        return Ok(());
    }
    let matches_saved = |text: &str| -> bool {
        let words = crate::action_routes::wallet::phrase_words(text);
        if words.is_empty() {
            return false;
        }
        let hay = format!(" {} ", words.join(" "));
        known.iter().any(|p| hay.contains(p.as_str()))
    };
    if keys
        .iter()
        .any(|k| matches_saved(&crate::action_routes::wallet::decode_phrase_text(k)))
    {
        return Err(crate::action_routes::wallet::desktop_refusal_error(
            None, locale, false, false,
        ));
    }
    let decoded: Vec<String> = string_values
        .iter()
        .map(|(_, v)| crate::action_routes::wallet::decode_phrase_text(v))
        .collect();
    if matches_saved(&decoded.join(" ")) || matches_saved(&decoded.concat()) {
        return Err(crate::action_routes::wallet::desktop_refusal_error(
            None, locale, false, false,
        ));
    }
    Ok(())
}

/// Port of `app/main.py:_desktop_deploy_body` (`main.py:8941-8962`).
fn desktop_deploy_body(
    store: &ServerStore,
    worker_id: i64,
    path: &str,
    spec: &Value,
    locale: &str,
) -> Result<Value, ApiError> {
    let deploy_slug = desktop_deploy_path_slug(path);
    let projected = if deploy_slug.is_some()
        && let Some(obj) = spec.as_object()
        && obj.keys().all(|k| {
            matches!(
                k.as_str(),
                "image" | "env" | "instance" | "expected_container"
            )
        })
        && let Some(expected) = obj.get("expected_container").and_then(Value::as_str)
        && is_valid_desktop_expected_container(expected)
        && let Some(image) = obj.get("image").and_then(Value::as_str)
    {
        let mut env_ok = true;
        let mut env_out = serde_json::Map::new();
        if let Some(env_val) = obj.get("env") {
            if let Some(env_map) = env_val.as_object() {
                for (k, v) in env_map {
                    if let Some(sv) = v.as_str() {
                        env_out.insert(k.clone(), Value::String(sv.to_owned()));
                    } else {
                        env_ok = false;
                        break;
                    }
                }
            } else {
                env_ok = false;
            }
        }
        let instance_ok = obj.get("instance").is_none_or(|v| v.as_i64().is_some());
        if env_ok && instance_ok {
            let mut out = serde_json::Map::new();
            out.insert("image".into(), Value::String(image.to_owned()));
            if obj.contains_key("env") {
                out.insert("env".into(), Value::Object(env_out));
            }
            if let Some(inst) = obj.get("instance").and_then(Value::as_i64) {
                out.insert("instance".into(), json!(inst));
            }
            out.insert(
                "expected_container".into(),
                Value::String(expected.to_owned()),
            );
            Some(Value::Object(out))
        } else {
            None
        }
    } else {
        None
    };

    refuse_desktop_wallet_payload(store, worker_id, path, spec, locale)?;
    if let Some(ref proj) = projected {
        refuse_desktop_wallet_payload(store, worker_id, path, proj, locale)?;
    }
    if deploy_slug.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr(
                locale,
                "api.cashpilot_desktop_cannot_take_request",
                Value::Null,
            ),
        ));
    }
    projected.ok_or_else(|| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            tr(
                locale,
                "api.invalid_cashpilot_desktop_deploy_request",
                Value::Null,
            ),
        )
    })
}

pub(crate) fn validate_worker_path(path: &str) -> Result<(), ApiError> {
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.chars().any(|ch| {
            matches!(ch, '?' | '#' | '\\' | '%')
                || (ch as u32) < 0x20
                || ch == '\x7f'
                || ch.is_whitespace()
        })
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Invalid worker path",
        ));
    }
    let mut segments = path.split('/').skip(1).peekable();
    if segments.peek().is_none() || segments.any(|seg| matches!(seg, "" | "." | "..")) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Invalid worker path",
        ));
    }
    Ok(())
}

/// Port of `app/main.py:_proxy_to_worker` (lines 8964-9080).
#[allow(clippy::too_many_arguments)]
pub async fn proxy_to_worker(
    store: &ServerStore,
    fleet_key: Option<&Secret>,
    worker_id: i64,
    method: Method,
    path: &str,
    params: Option<&[(String, String)]>,
    json_body: Option<&Value>,
    extra_headers: Option<&[(String, String)]>,
    locale: &str,
    timeout: Duration,
) -> Result<Value, ApiError> {
    proxy_to_worker_with_options(
        store,
        fleet_key,
        worker_id,
        method,
        path,
        params,
        json_body,
        extra_headers,
        locale,
        timeout,
        false,
        true,
    )
    .await
}

async fn outgoing(
    store: &ServerStore,
    worker_id: i64,
    stream: bool,
    locale: &str,
) -> Result<Outgoing, ApiError> {
    fleet_links::outgoing(store, worker_id, stream)
        .await
        .map_err(|why| {
            // Without the pin there is no safe way to this worker.
            eprintln!("WARNING: Worker {worker_id} cannot be called: {why}");
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                tr(locale, "api.worker_communication_failed", Value::Null),
            )
        })
}

/// An upgraded connection to a worker. It ends by itself when the worker is removed, unpaired,
/// or pinned while the stream runs over plain HTTP.
pub type WorkerStream = Closable<reqwest::Upgraded>;

/// How long a worker may take to answer an upgrade request.
const UPGRADE_TIMEOUT: Duration = Duration::from_secs(15);

/// The `error` code when a worker answers an upgrade with `404` or `409`.
pub const STREAM_REFUSED: &str = "worker_stream_refused";

/// Open `path` on a worker with the worker's own key and upgrade the connection to `protocol`.
///
/// A pinned worker is always reached over pinned TLS. For another worker, `plain_ok` decides
/// with the address the connection really goes to; it is asked before anything is sent.
pub async fn open_worker_stream(
    store: &ServerStore,
    worker_id: i64,
    path: &str,
    protocol: &str,
    headers: &[(String, String)],
    locale: &str,
    plain_ok: impl Fn(std::net::SocketAddr) -> bool,
) -> Result<WorkerStream, ApiError> {
    validate_worker_path(path)?;
    let failed = || {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            tr(locale, "api.worker_communication_failed", Value::Null),
        )
    };
    // The worker's own text stays here: the page has a translated one for each of these codes.
    let refused = |status| ApiError::new(status, json!({"error": STREAM_REFUSED}));
    let Outgoing { registered, tls } = outgoing(store, worker_id, true, locale).await?;
    let worker = try_worker(store, worker_id)?;
    let (base, key, addr) =
        get_verified_worker_url(store, worker.as_ref(), tls.is_some(), locale).await?;
    if tls.is_none() {
        let port = base.port_or_known_default().unwrap_or_default();
        let target = addr.or_else(|| match base.host()? {
            url::Host::Ipv4(ip) => Some((ip, port).into()),
            url::Host::Ipv6(ip) => Some((ip, port).into()),
            url::Host::Domain(_) => None,
        });
        if !target.is_some_and(plain_ok) {
            return Err(refused(StatusCode::FORBIDDEN));
        }
    }
    let url = crate::worker_url::join_path(&base, path);
    let host = url.host_str().unwrap_or_default();
    let client = http_client(store, worker_id, host, addr, tls, locale)?;
    let mut request = client
        .get(url)
        .version(reqwest::Version::HTTP_11)
        .header(reqwest::header::CONNECTION, "Upgrade")
        .header(reqwest::header::UPGRADE, protocol)
        .header(reqwest::header::ACCEPT_LANGUAGE, locale);
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let answer = async {
        let answer = tokio::time::timeout(UPGRADE_TIMEOUT, request.send())
            .await
            .map_err(|_| failed())?
            .map_err(|_| failed())?;
        match answer.status() {
            StatusCode::SWITCHING_PROTOCOLS => answer.upgrade().await.map_err(|_| failed()),
            StatusCode::UNAUTHORIZED => Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                tr(locale, "api.worker_refused_our_key", Value::Null),
            )
            .with_kind(ApiErrorKind::WorkerRefusedKey)),
            // Nothing to open there, not now, or not over this way.
            status @ (StatusCode::NOT_FOUND | StatusCode::CONFLICT | StatusCode::FORBIDDEN) => {
                Err(refused(status))
            }
            status => Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                worker_failure_text(status.as_u16()),
            )),
        }
    };
    let upgraded = tokio::select! {
        upgraded = answer => upgraded?,
        () = Registered::wait(registered.watch()) => return Err(failed()),
    };
    let (stream, mut closer) = Closable::new(upgraded);
    tokio::spawn(async move {
        tokio::select! {
            () = closer.gone() => return,
            () = Registered::wait(registered.watch()) => {}
        }
        closer.close();
    });
    Ok(stream)
}

/// Port of `app/main.py:_proxy_to_worker` with `marked` and `allow_plain_http` options
/// used by `POST /api/restore` (`_proxy_worker_restore`).
#[allow(clippy::too_many_arguments)]
pub async fn proxy_to_worker_with_options(
    store: &ServerStore,
    _fleet_key: Option<&Secret>,
    worker_id: i64,
    method: Method,
    path: &str,
    params: Option<&[(String, String)]>,
    json_body: Option<&Value>,
    extra_headers: Option<&[(String, String)]>,
    locale: &str,
    timeout: Duration,
    marked: bool,
    allow_plain_http: bool,
) -> Result<Value, ApiError> {
    validate_worker_path(path)?;
    let Outgoing { registered, tls } = outgoing(store, worker_id, false, locale).await?;
    let worker = try_worker(store, worker_id)?;
    let desktop_projected: Option<Value> = if let Some(body) = json_body
        && worker.as_ref().is_some_and(WorkerRecord::is_desktop)
    {
        Some(desktop_deploy_body(store, worker_id, path, body, locale)?)
    } else {
        None
    };
    let effective_body = desktop_projected.as_ref().or(json_body);
    let (mut parsed_url, auth_key, pin) =
        get_verified_worker_url(store, worker.as_ref(), tls.is_some(), locale).await?;
    if !allow_plain_http && parsed_url.scheme() != "https" {
        let name = worker
            .as_ref()
            .map(|w| w.name.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| tr(locale, "api.this_worker", Value::Null));
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            json!({
                "error": "restore_plain_http",
                "message": tr(locale, "api.reached_over_plain_http_now", json!({"name": name})),
            }),
        ));
    }
    parsed_url.set_path(&format!(
        "{}{}",
        parsed_url.path().trim_end_matches('/'),
        path
    ));
    parsed_url.set_query(None);
    parsed_url.set_fragment(None);
    if let Some(q) = params
        && !q.is_empty()
    {
        let mut pairs = parsed_url.query_pairs_mut();
        for (k, v) in q {
            pairs.append_pair(k, v);
        }
    }
    let host = parsed_url.host_str().unwrap_or_default();
    let client = http_client(store, worker_id, host, pin, tls, locale)?;

    let mut headers = HeaderMap::new();
    if let Some(key) = auth_key
        && let Ok(val) = format!("Bearer {key}").parse()
    {
        headers.insert(reqwest::header::AUTHORIZATION, val);
    }
    if let Ok(val) = locale.parse() {
        headers.insert(reqwest::header::ACCEPT_LANGUAGE, val);
    }
    if let Some(extra) = extra_headers {
        for (k, v) in extra {
            if let (Ok(name), Ok(val)) = (
                reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                headers.insert(name, val);
            }
        }
    }

    let mut req = client
        .request(method, parsed_url)
        .headers(headers)
        .timeout(timeout);
    if let Some(body) = effective_body {
        req = req.json(body);
    }

    let dropped = || {
        ApiError::no_answer(
            StatusCode::GATEWAY_TIMEOUT,
            "The connection to the worker dropped before it answered. It may still be working on it; check the worker.",
        )
    };
    let sent = tokio::select! {
        sent = req.send() => sent,
        // The worker was removed.
        () = Registered::wait(registered.watch()) => return Err(dropped()),
    };
    let resp = match sent {
        Ok(r) => r,
        Err(err) => {
            if err.is_connect() || err.is_builder() {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    tr(locale, "api.worker_communication_failed", Value::Null),
                ));
            }
            if err.is_timeout() {
                return Err(ApiError::no_answer(
                    StatusCode::GATEWAY_TIMEOUT,
                    format!(
                        "The worker did not answer within {} s. It may still be working on it; check the worker.",
                        timeout.as_secs()
                    ),
                ));
            }
            return Err(dropped());
        }
    };

    let status_u16 = resp.status().as_u16();
    let status = StatusCode::from_u16(status_u16).unwrap_or(StatusCode::BAD_GATEWAY);
    let is_success = (200..300).contains(&status_u16);
    let largest = match path.strip_prefix("/api/desktops") {
        Some("") => MAX_BROWSER_ANSWER,
        Some(rest) if rest.starts_with('/') => MAX_BROWSER_ANSWER,
        _ => MAX_WORKER_ANSWER,
    };
    let body = tokio::select! {
        body = read_capped(resp, largest) => body,
        () = Registered::wait(registered.watch()) => return Err(dropped()),
    };
    let body_bytes = match body {
        Ok(b) => b,
        Err(ReadError::TooLarge) => {
            return Err(ApiError::no_answer(
                StatusCode::BAD_GATEWAY,
                "The worker's answer was too large to read. It may have done what you asked; check the worker.",
            )
            .with_kind(ApiErrorKind::AnswerTooLarge));
        }
        Err(ReadError::Transport(err)) => {
            if err.is_timeout() {
                return Err(ApiError::no_answer(
                    StatusCode::GATEWAY_TIMEOUT,
                    format!(
                        "The worker did not answer within {} s. It may still be working on it; check the worker.",
                        timeout.as_secs()
                    ),
                ));
            }
            return Err(dropped());
        }
    };
    let parsed: Value = match serde_json::from_slice::<Value>(&body_bytes) {
        Ok(value) if status_u16 < 400 && marked && !value.is_object() => {
            return Err(ApiError::no_answer(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
            )
            .with_kind(ApiErrorKind::MalformedWorkerJson));
        }
        Ok(value) => value,
        Err(_) if is_success || (marked && status_u16 < 400) => {
            return Err(ApiError::no_answer(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
            )
            .with_kind(ApiErrorKind::MalformedWorkerJson));
        }
        Err(_) => Value::Null,
    };

    if !is_success {
        if status_u16 < 400 {
            // The worker never redirects: something in front of it answered, so a
            // marked call may still have been carried out.
            let mut err = ApiError::new(StatusCode::BAD_GATEWAY, worker_failure_text(status_u16));
            err.outcome_unknown = marked;
            return Err(err);
        }
        if status_u16 == 401 {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                tr(locale, "api.worker_refused_our_key", Value::Null),
            )
            .with_kind(ApiErrorKind::WorkerRefusedKey));
        }
        let mut safe = safe_worker_detail(&parsed)
            .or_else(|| worker_refusal_text(status_u16, &parsed, json_body).map(Value::String));
        if let Some(val) = safe.as_mut() {
            mask_passphrase_value(val, json_body);
        }
        let worker_text = safe.is_some();
        let detail = safe.unwrap_or_else(|| Value::String(worker_failure_text(status_u16)));
        let worker_restored_nothing = parsed.get("restored") == Some(&Value::Bool(false));
        let worker_left_restore = parsed.get("left").is_some_and(|v| match v {
            Value::Array(a) => !a.is_empty(),
            Value::String(s) => !s.is_empty(),
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64() != Some(0.0),
            Value::Object(m) => !m.is_empty(),
            Value::Null => false,
        });
        let unknown = if marked {
            (status_u16 >= 500 && !worker_restored_nothing) || worker_left_restore
        } else {
            matches!(status_u16, 502 | 504 | 520 | 524)
        };
        return Err(ApiError {
            status,
            detail,
            outcome_unknown: unknown,
            retry_after: None,
            worker_text,
            plain_text: false,
            body_parse_reject: false,
            kind: (status_u16 >= 500).then_some(ApiErrorKind::WorkerFailed),
        });
    }

    Ok(parsed)
}

// ---------------------------------------------------------------------------
// Step-up HMAC signing & owner password verification (`app/step_up.py`)
// ---------------------------------------------------------------------------

fn derive_step_up_key(worker_key: &str) -> hmac::Key {
    let outer = hmac::Key::new(hmac::HMAC_SHA256, worker_key.as_bytes());
    let derived = hmac::sign(&outer, KEY_LABEL);
    hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref())
}

fn random_nonce_hex() -> String {
    let mut buf = [0u8; 16];
    SystemRandom::new().fill(&mut buf).expect("CSPRNG failed");
    hex::encode(buf)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn restore_target(slug: &str, worker_client_id: &str, bundle_sha256: &str) -> String {
    format!("{slug}|{worker_client_id}|{bundle_sha256}")
}

pub fn delete_target(slug: &str, worker_client_id: &str, critical_set: Option<&str>) -> String {
    match critical_set {
        None => format!("{slug}|{worker_client_id}"),
        Some(set) => {
            let digest = hex::encode(Sha256::digest(set.as_bytes()));
            format!("{slug}|{worker_client_id}|{digest}")
        }
    }
}

/// Port of `app/step_up.py:deploy_target` (lines 101-118).
pub fn deploy_target(
    slug: &str,
    image: &str,
    command: Option<&str>,
    env: Option<&Map<String, Value>>,
    volumes: Option<&Map<String, Value>>,
) -> String {
    let mut env_sorted = BTreeMap::new();
    if let Some(m) = env {
        for (k, v) in m {
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            env_sorted.insert(k.clone(), Value::String(s));
        }
    }
    let mut vols_sorted = BTreeMap::new();
    if let Some(m) = volumes {
        for (src, mount) in m {
            let mut inner = BTreeMap::new();
            if let Some(obj) = mount.as_object() {
                for (k, v) in obj {
                    let s = match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    inner.insert(k.clone(), Value::String(s));
                }
            }
            vols_sorted.insert(
                src.clone(),
                Value::Object(inner.into_iter().collect::<Map<String, Value>>()),
            );
        }
    }
    let mut body = Map::new();
    body.insert(
        "command".into(),
        command
            .filter(|c| !c.is_empty())
            .map(|c| Value::String(c.to_owned()))
            .unwrap_or(Value::Null),
    );
    body.insert(
        "env".into(),
        Value::Object(env_sorted.into_iter().collect::<Map<String, Value>>()),
    );
    body.insert(
        "volumes".into(),
        Value::Object(vols_sorted.into_iter().collect::<Map<String, Value>>()),
    );
    // Python json.dumps(..., ensure_ascii=True) escapes non-ASCII UTF-16 units.
    use std::fmt::Write as _;
    let mut encoded = String::new();
    for unit in Value::Object(body).to_string().encode_utf16() {
        if unit <= 126 {
            encoded.push(unit as u8 as char);
        } else {
            write!(&mut encoded, "\\u{unit:04x}").unwrap();
        }
    }
    let digest = hex::encode(Sha256::digest(encoded.as_bytes()));
    format!("{slug}|{image}|{digest}")
}

/// Sign an approval token matching `app/step_up.py:sign` and `worker/src/step_up.rs:sign`.
pub fn sign_step_up_for(
    worker_key: &str,
    action: &str,
    target: &str,
    lang: &str,
) -> Result<String, ApiError> {
    if worker_key.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            tr(lang, "api.worker_has_not_finished_enrolling", Value::Null),
        ));
    }
    let exp = now_unix() + APPROVAL_TTL_SECONDS;
    let nonce = random_nonce_hex();
    let mut map = Map::new();
    map.insert("a".into(), Value::String(action.to_owned()));
    map.insert("exp".into(), Value::Number(exp.into()));
    map.insert("n".into(), Value::String(nonce));
    map.insert("t".into(), Value::String(target.to_owned()));
    let json_bytes = serde_json::to_vec(&Value::Object(map))
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Approval encoding error"))?;
    let body = URL_SAFE_NO_PAD.encode(json_bytes);
    let key = derive_step_up_key(worker_key);
    let mac = hex::encode(hmac::sign(&key, body.as_bytes()).as_ref());
    Ok(format!("{body}.{mac}"))
}

/// Port of `app/main.py:_sign_for_worker` (lines 7838-7847).
pub fn sign_for_worker_for(
    store: &ServerStore,
    worker_id: i64,
    action: &str,
    target: &str,
    lang: &str,
) -> Result<String, ApiError> {
    let worker = try_worker(store, worker_id)?;
    let key = worker
        .as_ref()
        .and_then(|w| confirmed_worker_key(store, w))
        .ok_or_else(|| {
            let msg_key = match worker.as_ref() {
                Some(w) if w.key_confirmed && !w.client_id.is_empty() => {
                    if w.is_desktop() {
                        "api.desktop_key_unreadable"
                    } else {
                        "api.worker_key_unreadable"
                    }
                }
                _ => "api.worker_has_not_finished_enrolling",
            };
            ApiError::new(StatusCode::CONFLICT, tr(lang, msg_key, Value::Null))
        })?;
    sign_step_up_for(&key, action, target, lang)
}

fn messages(lang: &str) -> &'static cashpilot_i18n::Catalog<'static> {
    static MESSAGES: OnceLock<BTreeMap<String, cashpilot_i18n::Catalog<'static>>> = OnceLock::new();
    static FILES: OnceLock<BTreeMap<String, Value>> = OnceLock::new();
    let messages = MESSAGES.get_or_init(|| {
        let files = FILES.get_or_init(|| {
            cashpilot_bundled_assets::locales()
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), serde_json::from_slice(v).ok()?)))
                .collect()
        });
        files
            .iter()
            .map(|(k, v)| (k.clone(), cashpilot_i18n::Catalog::web(k, &files["en"], v)))
            .collect()
    });
    messages.get(lang).unwrap_or(&messages["en"])
}

pub(crate) fn tr(lang: &str, key: &str, params: Value) -> String {
    messages(lang).t(key, &params)
}

/// A worker can only name a published reason, with all its scalar arguments.
/// Leave the original text in place when an older UI cannot render the wire form.
pub(crate) fn reason(lang: &str, wire: &Value) -> Option<String> {
    cashpilot_server_jobs::notify::reword_reason(None, Some(wire), lang)
}

pub(crate) fn audit(
    store: &ServerStore,
    actor: Option<&Principal>,
    action: &str,
    target: &str,
    outcome: &str,
    worker_id: Option<i64>,
    detail: &str,
) -> Result<(), ApiError> {
    store.with_connection(|c|c.execute("INSERT INTO audit_events(action,target,outcome,actor,actor_uid,worker_id,detail) VALUES(substr(?,1,300),substr(?,1,300),substr(?,1,300),substr(?,1,300),?,?,substr(?,1,300))",
        rusqlite::params![action,target,outcome,actor.map(|p|p.username.as_str()),actor.map(|p|p.uid),worker_id,detail]))
        .map(|_|()).map_err(|_|ApiError::new(StatusCode::INTERNAL_SERVER_ERROR,"Internal Server Error"))
}

/// Count one try to confirm a password: inside the login's budget for `ip`, with a bucket per
/// account for all confirmations. Clear the returned key once the password is right.
pub(crate) fn reserve_step_up(
    auth: &AuthState,
    ip: &str,
    username: &str,
) -> Result<String, ApiError> {
    let key = format!("step-up:{username}");
    if let Err(wait) = auth.rate_limiter.reserve_attempt(ip, &key) {
        let mut e = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many login attempts. Try again in a few minutes.",
        );
        e.retry_after = Some(wait);
        return Err(e);
    }
    Ok(key)
}

/// app/deps.py:274-312. Share the login IP budget, but keep the account
/// bucket distinct. Confirmation is never granted if its audit write fails.
pub(crate) async fn verify_owner_step_up_password(
    auth: &AuthState,
    principal: Option<&Principal>,
    password: &str,
    action: &str,
    target: &str,
    ip: &str,
    lang: &str,
) -> Result<(), ApiError> {
    let Some(p) = principal else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            tr(lang, "api.not_authenticated", Value::Null),
        ));
    };
    let log = |outcome, detail| audit(&auth.store, Some(p), action, target, outcome, None, detail);
    let reject = |code: &str, key| {
        ApiError::new(
            StatusCode::FORBIDDEN,
            json!({"error":code,"message":tr(lang,key,Value::Null)}),
        )
    };
    if p.role != Role::Owner {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            tr(lang, "api.owner_access_required", Value::Null),
        ));
    }
    if p.method != AuthMethod::Session || p.uid <= 0 {
        log("refused", "an API key cannot confirm with a password")?;
        return Err(reject(
            "step_up_api_key",
            "api.needs_owner_s_password_cannot",
        ));
    }
    let key = reserve_step_up(auth, ip, &p.username)?;
    let hash = auth
        .store
        .with_connection(|c| {
            c.query_row("SELECT password FROM users WHERE id=?", [p.uid], |r| {
                r.get::<_, String>(0)
            })
            .optional()
        })
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"))?;
    let pw = password.to_owned();
    let valid = tokio::task::spawn_blocking(move || {
        !pw.is_empty() && hash.is_some_and(|h| verify_password(&pw, &h))
    })
    .await
    .unwrap_or(false);
    if !valid {
        log("failed", "wrong password")?;
        return Err(reject("step_up_failed", "api.password_not_correct"));
    }
    auth.rate_limiter.clear(ip, &key);
    log("confirmed", "")
}

#[cfg(test)]
mod tls_client_tests {
    use super::*;

    #[test]
    fn production_reqwest_clients_embed_webpki_roots() {
        assert!(
            outbound_roots_count() > 0,
            "production reqwest clients must embed webpki-roots instead of relying on system CA files"
        );
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), Default::default()).unwrap();
        let _worker =
            http_client(&store, 1, "worker.lan", None, None, "en").expect("worker_proxy client");
        let _balances =
            crate::worker_routes::chains::chain_http_client(false).expect("chains balance client");
        let _receipts =
            crate::worker_routes::chains::chain_http_client(true).expect("chains receipt client");
        let _push = crate::action_routes::images::push_http_client().expect("image push client");
    }

    #[test]
    fn command_timeout_includes_image_update_wait() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = cashpilot_store_server::ServerStore::open(
            dir.path(),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let stop_t = catalog_stop_timeout("honeygain");
        let expected_stop =
            30 + stop_t + deploy_timeout("honeygain").as_secs() + (120 + 30 + stop_t);
        assert_eq!(
            command_timeout(&store, "honeygain", 1, "stop").as_secs(),
            expected_stop
        );
        // storj takes up to 300 s to stop; cut off sooner, a stop that went through is never recorded.
        for command in ["stop", "restart", "remove"] {
            assert!(
                command_timeout(&store, "storj", 1, command).as_secs() > 300,
                "{command}"
            );
        }
    }

    #[test]
    fn a_stop_timeout_that_is_no_positive_number_means_thirty_seconds() {
        for (raw, seconds) in [
            (json!(300), 300),
            (json!("45"), 45),
            (json!(0), 30),
            (json!(-5), 30),
            (Value::Null, 30),
            (json!("junk"), 30),
        ] {
            assert_eq!(stop_timeout_seconds(Some(&raw)), seconds, "{raw}");
        }
        assert_eq!(stop_timeout_seconds(None), 30);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssl_cert_file_adds_custom_ca_root() {
        if std::env::var_os("CASHPILOT_TEST_SSL_CERT_FILE_CHILD").is_some() {
            let base = rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            }
            .len();
            let with_env = outbound_roots().len();
            assert!(
                with_env > base,
                "outbound_roots() must load custom CA roots from SSL_CERT_FILE (base={base}, with_env={with_env})"
            );
            return;
        }
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key = rcgen::KeyPair::generate().unwrap();
        let ca = params.self_signed(&key).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let pem_path = dir.path().join("ca.pem");
        std::fs::write(&pem_path, ca.pem()).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env("CASHPILOT_TEST_SSL_CERT_FILE_CHILD", "1")
            .env("SSL_CERT_FILE", &pem_path)
            .args([
                "--exact",
                "worker_proxy::tests::ssl_cert_file_adds_custom_ca_root",
                "--nocapture",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "child process failed: {status}");
    }

    /// An https worker named by its host name: the call goes to the address that was
    /// checked, and the certificate must still carry the name.
    #[tokio::test]
    async fn an_https_worker_is_called_at_its_checked_address_and_by_its_name() {
        const NAME: &str = "worker.cashpilot.test";
        if let Ok(port) = std::env::var("CASHPILOT_TEST_TLS_NAME_CHILD") {
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port.parse().unwrap()));
            let dir = tempfile::tempdir().unwrap();
            let (store, _) = ServerStore::open(dir.path(), Default::default()).unwrap();
            let client = http_client(&store, 1, NAME, Some(addr), None, "en").unwrap();
            let url = format!("https://{NAME}:{port}/api/health");
            let answer = client.get(url).send().await;
            if std::env::var_os("CASHPILOT_TEST_TLS_OTHER").is_some() {
                assert!(answer.unwrap_err().is_connect());
            } else {
                // The worker answers with the names it was called by.
                assert_eq!(
                    answer.unwrap().text().await.unwrap(),
                    format!("{NAME} {NAME}:{port}")
                );
            }
            return;
        }
        ensure_tls_provider();
        let mut ca = rcgen::CertificateParams::default();
        ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let ca = ca.self_signed(&ca_key).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let roots = dir.path().join("ca.pem");
        std::fs::write(&roots, ca.pem()).unwrap();
        for (san, other) in [(NAME, false), ("someone-else.cashpilot.test", true)] {
            let key = rcgen::KeyPair::generate().unwrap();
            let cert = rcgen::CertificateParams::new(vec![san.to_owned()])
                .unwrap()
                .signed_by(&key, &ca, &ca_key)
                .unwrap();
            #[allow(deprecated)]
            let tls = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls_pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
            )
            .unwrap();
            let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(tls));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let Ok(stream) = acceptor.accept(stream).await else {
                        continue;
                    };
                    let sni = stream.get_ref().1.server_name().unwrap_or("-").to_owned();
                    let app = axum::Router::new().fallback(move |headers: HeaderMap| async move {
                        format!("{sni} {}", headers["host"].to_str().unwrap())
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            hyper_util::rt::TokioIo::new(stream),
                            hyper_util::service::TowerToHyperService::new(app),
                        )
                        .await;
                }
            });
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .env("CASHPILOT_TEST_TLS_NAME_CHILD", port.to_string())
                .env("SSL_CERT_FILE", &roots)
                .args([
                    "--exact",
                    "worker_proxy::tests::an_https_worker_is_called_at_its_checked_address_and_by_its_name",
                    "--nocapture",
                ]);
            if other {
                child.env("CASHPILOT_TEST_TLS_OTHER", "1");
            }
            let status = tokio::task::spawn_blocking(move || child.status().unwrap())
                .await
                .unwrap();
            server.abort();
            assert!(status.success(), "{san}: {status}");
        }
    }

    #[test]
    fn validate_slug_accepts_only_canonical_ids() {
        for ok in ["honeygain", "sia-hostd", "custom-my-app-v2", "a_b", "0svc"] {
            assert!(validate_slug(ok, "en").is_ok(), "should accept {ok:?}");
        }
        for bad in [
            "",
            ".",
            "..",
            "honeygain\n",
            "custom-my_app.v2",
            "Honeygain",
            "-leading",
            "_leading",
            "../proxied",
            "a/b",
            "a?b",
            "a#b",
            "a\\b",
            "a%2fb",
            "a\x01b",
        ] {
            let err = validate_slug(bad, "en").expect_err(&format!("should reject {bad:?}"));
            assert_eq!(err.status, StatusCode::NOT_FOUND, "slug {bad:?}");
        }
    }

    /// Whether the worker's key goes out over plain HTTP in a command, or in a stream, when the
    /// worker gets its pin while the connection opens.
    async fn key_goes_out(stream: bool, pinned: bool) -> bool {
        use std::io::Read;
        // The address rules refuse loopback, so this needs the address of a real interface.
        let route = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        route.connect("192.0.2.1:9").unwrap();
        let ip = route.local_addr().unwrap().ip();
        let port = std::net::TcpListener::bind((ip, 0)).unwrap();
        let url = format!("http://{}", port.local_addr().unwrap());
        let (tx, got) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut io, _) = port.accept().unwrap();
            let mut all = Vec::new();
            io.read_to_end(&mut all).ok();
            tx.send(String::from_utf8_lossy(&all).into_owned()).ok();
        });
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), Default::default()).unwrap();
        let key = store.fernet().encrypt_value("the-worker-key").unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO workers (id, client_id, name, url, status, api_key_enc, \
                 key_confirmed) VALUES (1, 'box-1', 'box', ?1, 'online', ?2, 1)",
                [&url, &key],
            )
            .unwrap();
        });
        {
            let call = async {
                if stream {
                    let open = open_worker_stream(&store, 1, "/api/x", "x", &[], "en", |_| true);
                    // The worker never answers.
                    tokio::time::timeout(Duration::from_secs(2), open)
                        .await
                        .is_ok_and(|opened| opened.is_ok())
                } else {
                    proxy_to_worker(
                        &store,
                        None,
                        1,
                        Method::GET,
                        "/api/status",
                        None,
                        None,
                        None,
                        "en",
                        Duration::from_secs(2),
                    )
                    .await
                    .is_ok()
                }
            };
            let mut call = std::pin::pin!(call);
            // Up to the first wait: the pin was read, and the connection is not open yet.
            tokio::select! {
                biased;
                _ = &mut call => panic!("the call did not wait for the connection"),
                () = std::future::ready(()) => {}
            }
            if pinned {
                store.with_connection(|conn| {
                    conn.execute(
                        "INSERT INTO worker_identities (worker_id, endpoint_id) VALUES (1, ?1)",
                        ["a".repeat(64)],
                    )
                    .unwrap();
                });
            }
            assert!(!call.await);
        }
        // Wait on another thread: the connection is closed by a task of this runtime.
        let got = tokio::task::spawn_blocking(move || got.recv_timeout(Duration::from_secs(5)))
            .await
            .unwrap()
            .unwrap_or_else(|err| panic!("stream: {stream}, pinned: {pinned}: {err}"));
        got.contains("the-worker-key")
    }

    // In both tests the key does go out without a pin, so the first check is not empty.
    #[tokio::test]
    async fn a_command_never_takes_the_key_over_plain_http_to_a_worker_pinned_meanwhile() {
        assert!(!key_goes_out(false, true).await);
        assert!(key_goes_out(false, false).await);
    }

    #[tokio::test]
    async fn a_stream_never_takes_the_key_over_plain_http_to_a_worker_pinned_meanwhile() {
        assert!(!key_goes_out(true, true).await);
        assert!(key_goes_out(true, false).await);
    }

    #[tokio::test]
    async fn proxy_to_worker_refuses_non_canonical_paths_without_sending() {
        use std::sync::{Arc, Mutex};
        let hits: Arc<Mutex<Vec<String>>> = Default::default();
        let h = hits.clone();
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let h = h.clone();
            async move {
                h.lock().unwrap().push(uri.to_string());
                axum::Json(json!({"status": "ok"}))
            }
        });
        let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        sock.connect("192.0.2.1:9").unwrap();
        let ip = sock.local_addr().unwrap().ip();
        let listener = tokio::net::TcpListener::bind((ip, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let (store, _) = cashpilot_store_server::ServerStore::open(
            dir.path(),
            cashpilot_store_server::OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            },
        )
        .unwrap();
        let url = format!("http://{ip}:{port}");
        let key_enc = store.fernet().encrypt_value("wk-test-key").unwrap();
        store.with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, api_key_enc, key_confirmed) \
                 VALUES (1, 'box-1', 'Box1', ?1, 'online', ?2, 1)",
                rusqlite::params![url, key_enc],
            )
            .unwrap();
        });

        for bad_path in [
            "/api/containers/../status",
            "/api/containers/./logs",
            "/api/containers//logs",
            "/api/containers/a?b",
            "/api/containers/a#b",
            "/api/containers/a\\b",
            "/api/containers/a%2fb",
            "/api/containers/a\x01b",
            "/api/containers/a\nb",
        ] {
            let err = proxy_to_worker(
                &store,
                None,
                1,
                Method::GET,
                bad_path,
                None,
                None,
                None,
                "en",
                Duration::from_secs(5),
            )
            .await
            .expect_err(&format!("must refuse path {bad_path:?}"));
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "path {bad_path:?}");
            assert_eq!(
                err.detail,
                json!("Invalid worker path"),
                "path {bad_path:?}"
            );
        }
        assert!(
            hits.lock().unwrap().is_empty(),
            "no request may leave for refused paths: {:?}",
            *hits.lock().unwrap()
        );
    }

    /// The form needs the ticks the worker asks for, and nothing else the worker wrote.
    #[test]
    fn a_tick_refusal_reaches_the_form_with_its_keys_only() {
        let refusal = |needs: Value| {
            json!({"detail": {
                "error": "acknowledge_reduced_isolation",
                "needs": needs,
                "message": "Tick what it lowers.",
                "extra": "not forwarded",
            }})
        };
        assert_eq!(
            safe_worker_detail(&refusal(json!([
                "net_admin", "account_risk", "Bad Key", "x".repeat(40), 7, {"k": "v"}
            ]))),
            Some(json!({
                "error": "acknowledge_reduced_isolation",
                "needs": ["net_admin", "account_risk"],
                "message": "Tick what it lowers.",
            }))
        );
        for needs in [
            json!([]),
            json!(["Bad Key", 7]),
            json!("net_admin"),
            Value::Null,
        ] {
            assert_eq!(safe_worker_detail(&refusal(needs.clone())), None, "{needs}");
        }
    }
}
