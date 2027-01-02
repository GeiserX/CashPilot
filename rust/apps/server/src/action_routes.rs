//! Real 3.x-parity server routes for:
//! - `GET /api/services/available` (`app/main.py:5032-5094`)
//! - `GET /api/services/{slug}` (`app/main.py:5097-5152`)
//! - `DELETE /api/services/{slug}` (`app/main.py:11303-11315`) & `DELETE /api/remove/{slug}` (`app/main.py:8410-8422`)
//! - `GET /api/services/{slug}/logs` (`app/main.py:11279-11300`)
//! - `POST /api/services/{slug}/start` (`app/main.py:11267-11276`)
//! - `POST /api/services/{slug}/stop` (`app/main.py:11260-11264`) & `POST /api/stop/{slug}` (`app/main.py:8400-8402`)
//! - `POST /api/services/{slug}/restart` (`app/main.py:11253-11257`) & `POST /api/restart/{slug}` (`app/main.py:8405-8407`)
//! - `POST /api/deploy/{slug}` (`app/main.py:5576-6278`)
//! - `POST /api/workers/{worker_id}/command` (`app/main.py:17349-17460`)

mod confirm;
mod copies;
pub(crate) mod deployment;
pub(crate) mod images;
mod merge;
pub use images::Job as ImageUpdateJob;
pub(crate) use merge::shlex_quote;
mod removal;
pub(crate) mod report;
pub(crate) mod restore;
pub(crate) mod routed;
mod runtime;
mod scale;
pub(crate) mod wallet;
use cashpilot_server_auth::{AuthState, client_ip};
use deployment::{Hold, internal, rows, text};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, OnceLock},
    time::Duration,
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server_auth::{AuthMethod, GuardDeferred, Principal, Role};
use cashpilot_store_server::ServerStore;
use regex::Regex;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{
    live_routes::{catalog_overlay, load_catalog, loaded_catalog, resolve_locale},
    net_earnings_routes::audit_done,
    worker_proxy::{
        ACTION_CUSTOM_IMAGE, ACTION_DELETE_CRITICAL, ACTION_LEAVE_ROUTE, APPROVAL_HEADER, ApiError,
        WorkerRecord, command_timeout, delete_target, deploy_target, deploy_target_id_re,
        deploy_timeout, list_workers, load_worker, proxy_to_worker, resolve_worker_id_for,
        sign_for_worker_for, tr, verify_owner_step_up_password,
    },
};

const MAX_INSTANCES: i64 = 10;

/// Slugs present in 3.x `app/collectors/__init__.py:COLLECTOR_MAP`.
const COLLECTOR_SLUGS: &[&str] = &[
    "2miners-etc",
    "anyone-protocol",
    "bitping",
    "bytelixir",
    "earnapp",
    "earnfm",
    "grass",
    "herominers-kas",
    "herominers-prl",
    "herominers-quantus",
    "honeygain",
    "idlepay",
    "iproyal",
    "mysterium",
    "ocean",
    "packetstream",
    "proxyrack",
    "repocket",
    "salad",
    "storj",
    "supportxmr",
    "traffmonetizer",
    "unmineable",
];

const ACK_KEYS: &[&str] = &[
    "net_admin",
    "net_raw",
    "tun_device",
    "no_inbound",
    "account_risk",
];

#[derive(Clone)]
pub(crate) struct ActionState {
    pub store: Arc<ServerStore>,
    rates: cashpilot_server_jobs::LiveRates,
    pub fleet_key: Option<Secret>,
    auth: Arc<AuthState>,
    pub(crate) images: Arc<images::Job>,
    deployments: Arc<DeploymentLocks>,
    pub(crate) proxies: Arc<crate::worker_routes::proxy::Locks>,
    pub(crate) scheduler: Option<cashpilot_scheduler_runtime::Handle>,
}

/// Spawn a non-blocking earnings collection (`app/main.py:_spawn(_run_collection())`).
/// The scheduler enforces a single active collection at a time, so concurrent triggers
/// never start two collections at once, and the caller's HTTP response never waits.
pub(crate) fn spawn_collection(scheduler: &Option<cashpilot_scheduler_runtime::Handle>) {
    if let Some(handle) = scheduler.clone() {
        tokio::spawn(async move {
            let _ = handle.collect_now().await;
        });
    }
}

// The device-id claim and the worker's legacy target probe must cover the
// subsequent write. Serialize by service across workers, as two boxes can
// otherwise both decide that the same device ID is free.
type DeploymentLocks = std::sync::Mutex<HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>>;
impl ActionState {
    pub(crate) fn new(
        auth: Arc<AuthState>,
        fixed_now: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Self {
        Self {
            store: auth.store.clone(),
            rates: Default::default(),
            fleet_key: auth.bearer.fleet.clone(),
            auth,
            images: Arc::new(images::Job::new(fixed_now)),
            deployments: Default::default(),
            proxies: Default::default(),
            scheduler: None,
        }
    }

    pub(crate) fn with_rates(mut self, rates: cashpilot_server_jobs::LiveRates) -> Self {
        self.rates = rates;
        self
    }

    fn eligibility(&self, catalog: &cashpilot_catalog::Catalog) -> crate::eligibility::Eligibility {
        crate::eligibility::compute_eligibility_from_store(
            &self.store,
            catalog,
            &self.rates.snapshot(),
        )
    }

    pub(crate) fn with_scheduler(
        mut self,
        scheduler: Option<cashpilot_scheduler_runtime::Handle>,
    ) -> Self {
        self.scheduler = scheduler;
        self
    }
    /// Canonical global lock order across all server deploy, remove, proxy, and copy paths:
    /// 1. Service claim (`ActionState::claim(slug)`)
    /// 2. Proxy lock (`ActionState::proxies.lock(proxy_id)`)
    /// 3. Deploy/forget lock (`deployment_forget::acquire_deploy_lock_waiting(slug, worker_id)`)
    /// 4. Direct copy lock (`fleet_state::shared_copy_lock(slug, worker_id, instance)`)
    /// 5. Per-copy lock (`action_routes::routed::copy_lock(proxy_id, worker_id, slug)`)
    ///
    /// Never acquire an earlier lock while holding a later one. Every other lock definition
    /// points here as the single source of truth.
    async fn claim(&self, slug: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.service_lock(slug).lock_owned().await
    }

    /// The same claim without waiting: `None` while a deploy or another action holds it.
    /// An image pull can hold it for minutes.
    pub(crate) fn try_claim(&self, slug: &str) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.service_lock(slug).try_lock_owned().ok()
    }

    fn service_lock(&self, slug: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.deployments.lock().unwrap_or_else(|e| e.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(slug).and_then(std::sync::Weak::upgrade) {
            lock
        } else {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            locks.insert(slug.to_owned(), Arc::downgrade(&lock));
            lock
        }
    }
}

#[derive(Clone)]
struct ClientIp(String);
pub(crate) fn routes(state: ActionState) -> Router {
    let trusted = state.auth.trusted_proxy;
    Router::new()
        .route("/api/services/available", get(api_services_available))
        .route(
            "/api/services/{slug}",
            get(api_get_service).delete(api_service_remove),
        )
        .route("/api/services/{slug}/logs", get(api_service_logs))
        .route("/api/services/{slug}/start", post(api_service_start))
        .route("/api/services/{slug}/stop", post(api_service_stop))
        .route("/api/services/{slug}/restart", post(api_service_restart))
        .route("/api/stop/{slug}", post(api_stop))
        .route("/api/restart/{slug}", post(api_restart))
        .route("/api/remove/{slug}", delete(api_remove))
        .route("/api/deploy/{slug}", post(api_deploy))
        .route(
            "/api/deploy/{slug}/device-names/copies",
            post(copies::rename),
        )
        .route("/api/proxies/{proxy_id}/copies", post(copies::add))
        .route("/api/identities/{identity_id}/change", post(copies::change))
        .route("/api/import/drafts/{slug}/deploy", post(import_deploy))
        .route("/api/workers/{worker_id}/command", post(api_worker_command))
        .layer(axum::middleware::from_fn(
            move |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
                let peer = req
                    .extensions()
                    .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                    .map(|p| p.0);
                let ip = client_ip(req.headers(), peer, trusted).unwrap_or_default();
                req.extensions_mut().insert(ClientIp(ip));
                next.run(req).await
            },
        ))
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Catalog / proxy / eligibility helpers (`app/catalog.py`, `app/proxies.py`)
// ---------------------------------------------------------------------------

fn is_undeployable(status: Option<&str>) -> bool {
    matches!(status, Some("broken" | "dead" | "dropped"))
}

fn has_collector(slug: &str) -> bool {
    COLLECTOR_SLUGS.binary_search(&slug).is_ok()
}

fn is_third_party_image(svc: &Value) -> bool {
    let Some(docker) = svc.get("docker").and_then(Value::as_object) else {
        return false;
    };
    let has_img = docker
        .get("image")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    has_img && docker.get("official").and_then(Value::as_bool) == Some(false)
}

fn requires_third_party_secret_ack(svc: &Value) -> bool {
    if !is_third_party_image(svc) {
        return false;
    }
    svc.get("docker")
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
        .is_some_and(|env| {
            env.iter().any(|item| {
                item.as_object().is_some_and(|obj| {
                    obj.get("secret").and_then(Value::as_bool) == Some(true)
                        || obj
                            .get("key")
                            .and_then(Value::as_str)
                            .is_some_and(|k| k.to_ascii_lowercase().contains("password"))
                })
            })
        })
}

fn volume_per_copy(svc: &Value) -> bool {
    svc.get("docker")
        .and_then(|d| d.get("volume_per_copy"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn route_udp(docker: &Value) -> bool {
    docker
        .get("udp_port_range")
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
}

fn caps_of(docker: &Value) -> Vec<String> {
    docker
        .get("cap_add")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_ascii_uppercase())
                .map(|s| s.strip_prefix("CAP_").unwrap_or(&s).to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn route_refusal(svc: &Value, routed: bool, lang: &str) -> Option<String> {
    let docker = &svc["docker"];
    let name = svc["name"]
        .as_str()
        .or_else(|| svc["slug"].as_str())
        .unwrap_or("This service");
    let reason = |key| Some(tr(lang, key, json!({"name":name})));
    for (field, key) in [
        ("container_prohibited", "api.terms_forbid_container"),
        ("proxy_prohibited", "api.terms_forbid_proxy"),
    ] {
        let rule = &svc["requirements"][field];
        if !rule.is_null() && rule != false && rule != "" && rule != &json!({}) {
            let source = text(&rule["source"]);
            if !source.is_empty() {
                return Some(tr(
                    lang,
                    &format!("{key}_source"),
                    json!({"name":name,"source":source}),
                ));
            }
            return reason(key);
        }
    }
    if docker["network_mode"] == "host" {
        return reason("api.uses_host_s_network_cannot");
    }
    if !rows(&docker["ports"]).is_empty() {
        return reason("api.publishes_port_host_which_proxied");
    }
    if !routed
        && rows(&docker["volumes"])
            .iter()
            .any(|v| text(v).starts_with(['/', '.', '~', '$']))
    {
        return reason("api.keeps_data_host_folder");
    }
    if crate::compose::gpu_grant(svc).is_some() {
        return reason("api.needs_machine_s_gpu_which");
    }
    if docker["serial_devices"] == true
        || rows(&docker["devices"]).iter().any(|v| {
            text(v)
                .split(':')
                .next()
                .unwrap_or("")
                .trim_end_matches('/')
                != "/dev/net/tun"
        })
    {
        return reason("api.needs_device_host_which_proxied");
    }
    let mut risky: Vec<String> = caps_of(docker)
        .into_iter()
        .filter(|c| matches!(c.as_str(), "SYS_ADMIN" | "ALL"))
        .collect();
    risky.sort();
    risky.dedup();
    if !risky.is_empty() {
        return Some(tr(
            lang,
            "api.asks_reaches_past_namespace",
            json!({"name":name,"risky":risky.join(", ")}),
        ));
    }
    None
}

fn route_acknowledgements(svc: &Value) -> Vec<String> {
    let docker = svc.get("docker").cloned().unwrap_or_else(|| json!({}));
    let caps: HashSet<String> = caps_of(&docker).into_iter().collect();
    let has_tun = docker
        .get("devices")
        .and_then(Value::as_array)
        .is_some_and(|devs| {
            devs.iter()
                .filter_map(Value::as_str)
                .any(|d| d.split(':').next().unwrap_or("").trim_end_matches('/') == "/dev/net/tun")
        });
    let proxy_risk = svc
        .get("requirements")
        .and_then(|r| r.get("proxy_risk"))
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
    let mut out = Vec::new();
    for key in ACK_KEYS {
        let needed = match *key {
            "net_admin" => caps.contains("NET_ADMIN"),
            "net_raw" => caps.contains("NET_RAW"),
            "tun_device" => has_tun,
            "no_inbound" => route_udp(&docker),
            "account_risk" => proxy_risk,
            _ => false,
        };
        if needed {
            out.push((*key).to_owned());
        }
    }
    out
}

fn scaling_limit(svc: &Value, lang: &str) -> (i64, String) {
    let docker = svc.get("docker").cloned().unwrap_or_else(|| json!({}));
    let name = svc
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| svc.get("slug").and_then(Value::as_str))
        .unwrap_or("This service");
    let p = json!({"name": name});
    if svc
        .get("requirements")
        .and_then(|r| r.get("devices_per_ip"))
        .and_then(Value::as_i64)
        == Some(1)
    {
        return (1, tr(lang, "api.allows_one_device_per_ip", p));
    }
    if docker.get("gpu").and_then(Value::as_object).is_some() {
        return (1, tr(lang, "api.uses_machine_s_gpu_which", p));
    }
    if docker.get("serial_devices").and_then(Value::as_bool) == Some(true) {
        return (1, tr(lang, "api.reads_machine_s_receiver_which", p));
    }
    if docker
        .get("volumes")
        .and_then(Value::as_array)
        .is_some_and(|v| !v.is_empty())
        && !volume_per_copy(svc)
    {
        return (1, tr(lang, "api.keeps_data_volume_host_directory", p));
    }
    if docker
        .get("ports")
        .and_then(Value::as_array)
        .is_some_and(|p| !p.is_empty())
    {
        return (1, tr(lang, "api.publishes_port_host_which_two", p));
    }
    if let Some(key) = svc
        .get("device_link")
        .and_then(|d| d.get("id_env"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let label = docker
            .get("env")
            .and_then(Value::as_array)
            .and_then(|vars| {
                vars.iter()
                    .find(|v| v.get("key").and_then(Value::as_str) == Some(key))
                    .and_then(|v| v.get("label").and_then(Value::as_str))
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(key);
        return (
            1,
            tr(
                lang,
                "api.knows_each_device_which_two",
                json!({"name": name, "label": label}),
            ),
        );
    }
    (MAX_INSTANCES, String::new())
}

fn collect_worker_containers(workers: &[WorkerRecord]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for w in workers {
        if w.status != "online" {
            continue;
        }
        let node = if w.name.is_empty() {
            "unknown".to_owned()
        } else {
            w.name.clone()
        };
        let raw = if w.is_android() {
            &w.apps_raw
        } else {
            &w.containers_raw
        };
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) {
            for item in items {
                if let Some(slug) = item
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    out.push((slug.to_owned(), node.clone()));
                }
            }
        }
    }
    out
}

/// Per service that a box reports: whether a copy runs.
///
/// Only `running` counts. A restarting, paused, created, exited or dead container does
/// not earn right now. `None`: no copy is known to run, but the state of one is unknown (a
/// phone that may not look at the app, a box that is offline). A service no box reports has
/// no entry. `deployed` stays "installed".
fn running_slugs(workers: &[WorkerRecord]) -> HashMap<String, Option<bool>> {
    let mut out: HashMap<String, Option<bool>> = HashMap::new();
    for w in workers {
        let raw = if w.is_android() {
            &w.apps_raw
        } else {
            &w.containers_raw
        };
        let reported = serde_json::from_str::<Value>(raw).unwrap_or(Value::Null);
        let routed = rows(&w.system_info["proxied"])
            .iter()
            .filter(|e| !w.is_android() && e["routed"] == true);
        for row in rows(&reported).iter().chain(routed) {
            let slug = row
                .as_object()
                .map(crate::placement::container_slug)
                .unwrap_or_default();
            let runs = if w.is_android() {
                row["running"].as_bool()
            } else {
                match text(&row["status"]) {
                    "missing" => continue,
                    "" | "unknown" => None,
                    status => Some(status == "running"),
                }
            };
            if slug.is_empty() {
                continue;
            }
            // The last report of an offline box says nothing about now.
            let runs = runs.filter(|_| w.status == "online");
            out.entry(slug)
                .and_modify(|seen| {
                    *seen = match (*seen, runs) {
                        (Some(true), _) | (_, Some(true)) => Some(true),
                        (Some(false), Some(false)) => Some(false),
                        _ => None,
                    }
                })
                .or_insert(runs);
        }
    }
    out
}

fn list_deployed_slugs(store: &ServerStore) -> HashSet<String> {
    store.with_connection(|conn| {
        let Ok(mut stmt) = conn.prepare("SELECT slug FROM deployments") else {
            return HashSet::new();
        };
        let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
            return HashSet::new();
        };
        rows.flatten().collect()
    })
}

fn list_worker_specs(store: &ServerStore, slug_filter: Option<&str>) -> Vec<(String, i64, Value)> {
    let rows: Vec<(String, i64, String)> = store.with_connection(|conn| {
        let sql = if slug_filter.is_some() {
            "SELECT slug, worker_id, spec_encrypted FROM deployment_specs WHERE slug = ?1"
        } else {
            "SELECT slug, worker_id, spec_encrypted FROM deployment_specs"
        };
        let Ok(mut stmt) = conn.prepare(sql) else {
            return Vec::new();
        };
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<(String, i64, String)> {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        };
        let mapped = if let Some(slug) = slug_filter {
            stmt.query_map(rusqlite::params![slug], map_row)
        } else {
            stmt.query_map([], map_row)
        };
        match mapped {
            Ok(iter) => iter.flatten().collect(),
            Err(_) => Vec::new(),
        }
    });
    rows.into_iter()
        .filter_map(|(slug, wid, enc)| {
            let plain = store.fernet().decrypt_value(&enc).ok()?;
            let spec: Value = serde_json::from_str(&plain).ok()?;
            Some((slug, wid, spec))
        })
        .collect()
}

fn route_of_spec(spec: &Value) -> Option<i64> {
    spec.get("route")
        .and_then(|r| r.get("proxy_id"))
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
}

fn recorded_routes_map(specs: &[(String, i64, Value)]) -> HashMap<String, Map<String, Value>> {
    let mut out: HashMap<String, Map<String, Value>> = HashMap::new();
    for (slug, wid, spec) in specs {
        if let Some(pid) = route_of_spec(spec) {
            out.entry(slug.clone())
                .or_default()
                .insert(wid.to_string(), json!(pid));
        }
    }
    out
}

fn route_acks_missing_map(
    svc: &Value,
    slug: &str,
    specs: &[(String, i64, Value)],
) -> Map<String, Value> {
    let needed = route_acknowledgements(svc);
    let mut out = Map::new();
    for (row_slug, wid, spec) in specs {
        if row_slug != slug || route_of_spec(spec).is_none() {
            continue;
        }
        let given: HashSet<&str> = spec
            .get("route")
            .and_then(|r| r.get("acknowledged"))
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let missing: Vec<Value> = needed
            .iter()
            .filter(|k| !given.contains(k.as_str()))
            .map(|k| Value::String(k.clone()))
            .collect();
        if !missing.is_empty() {
            out.insert(wid.to_string(), Value::Array(missing));
        }
    }
    out
}

fn custom_images_map(specs: &[(String, i64, Value)]) -> Map<String, Value> {
    let mut out = Map::new();
    for (_, wid, spec) in specs {
        if let Some(img) = spec
            .get("custom_image")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            out.insert(wid.to_string(), Value::String(img.to_owned()));
        }
    }
    out
}

fn has_url_userinfo(val: &str) -> bool {
    let Some((_, rest)) = val.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority
        .split_once('@')
        .is_some_and(|(userinfo, _)| !userinfo.is_empty())
}

fn saved_env_maps(
    svc: &Value,
    specs: &[(String, i64, Value)],
    session_owner: bool,
) -> (Map<String, Value>, Map<String, Value>) {
    let mut saved_env = Map::new();
    let mut saved_secrets = Map::new();
    if !session_owner || svc.get("custom").and_then(Value::as_bool) == Some(true) {
        return (saved_env, saved_secrets);
    }
    let declared: Vec<(&str, bool)> = svc
        .get("docker")
        .and_then(|d| d.get("env"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|var| {
                    let key = var.get("key").and_then(Value::as_str)?;
                    let is_secret = var.get("secret").and_then(Value::as_bool) == Some(true)
                        || var.get("per_device").and_then(Value::as_bool) == Some(true)
                        || var
                            .get("seed_file")
                            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
                        || key.to_ascii_lowercase().contains("password");
                    Some((key, is_secret))
                })
                .collect()
        })
        .unwrap_or_default();
    if declared.is_empty() {
        return (saved_env, saved_secrets);
    }
    for (_, wid, spec) in specs {
        let Some(env_obj) = spec.get("env").and_then(Value::as_object) else {
            continue;
        };
        let mut plain = Map::new();
        let mut secrets = Vec::new();
        for &(key, is_secret) in &declared {
            let Some(val) = env_obj
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if is_secret || has_url_userinfo(val) {
                secrets.push(Value::String(key.to_owned()));
            } else {
                plain.insert(key.to_owned(), Value::String(val.to_owned()));
            }
        }
        saved_env.insert(wid.to_string(), Value::Object(plain));
        if !secrets.is_empty() {
            saved_secrets.insert(wid.to_string(), Value::Array(secrets));
        }
    }
    (saved_env, saved_secrets)
}

// ---------------------------------------------------------------------------
// GET /api/services/available & GET /api/services/{slug}
// ---------------------------------------------------------------------------

/// Port of `app/main.py:api_services_available` (`GET /api/services/available`, lines 5032-5094).
async fn api_services_available(State(state): State<ActionState>, headers: HeaderMap) -> Response {
    let (cat, source) = loaded_catalog();
    let locale = resolve_locale(&headers);
    let overlay = catalog_overlay(source.as_deref(), locale);

    let workers = list_workers(&state.store);
    let worker_containers = collect_worker_containers(&workers);
    let mut worker_slugs: HashSet<String> = HashSet::new();
    let mut worker_node_counts: HashMap<String, HashSet<String>> = HashMap::new();
    for (slug, node) in &worker_containers {
        worker_slugs.insert(slug.clone());
        worker_node_counts
            .entry(slug.clone())
            .or_default()
            .insert(node.clone());
    }
    let specs = list_worker_specs(&state.store, None);
    let recorded_routes = recorded_routes_map(&specs);
    let deployed_slugs = list_deployed_slugs(&state.store);
    let eligibility = state.eligibility(cat);

    let running = running_slugs(&workers);

    let mut available = Vec::new();
    for svc in cat.services() {
        if is_undeployable(Some(svc.status())) {
            continue;
        }
        let mut obj = overlay.localized(svc);
        let slug = svc.slug().to_owned();
        let has_image = obj
            .get("docker")
            .and_then(|d| d.get("image"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        let is_deployed = deployed_slugs.contains(&slug) || worker_slugs.contains(&slug);
        let node_count = worker_node_counts.get(&slug).map_or(0, HashSet::len);
        let docker_val = obj.get("docker").cloned().unwrap_or_else(|| json!({}));

        let third_party = is_third_party_image(&obj);
        let req_secret_ack = requires_third_party_secret_ack(&obj);
        let refusal = route_refusal(&obj, true, locale);
        let needs = route_acknowledgements(&obj);
        let udp = route_udp(&docker_val);
        let routes = recorded_routes.get(&slug).cloned().unwrap_or_default();
        let acks_missing = route_acks_missing_map(&obj, &slug, &specs);
        let in_use = eligibility.state(&slug);

        if let Some(map) = obj.as_object_mut() {
            map.insert("deployed".into(), json!(is_deployed));
            if let Some(Some(runs)) = running.get(&slug) {
                map.insert("running".into(), json!(runs));
            }
            map.insert("in_use".into(), json!(in_use));
            map.insert("manual_only".into(), json!(!has_image));
            map.insert("third_party_image".into(), json!(third_party));
            map.insert(
                "requires_third_party_secret_ack".into(),
                json!(req_secret_ack),
            );
            map.insert("node_count".into(), json!(node_count));
            map.insert("has_collector".into(), json!(has_collector(&slug)));
            map.insert("rating_result".into(), svc.rating().clone());
            map.insert("route_refusal".into(), json!(refusal));
            map.insert("route_needs".into(), json!(needs));
            map.insert("route_udp".into(), json!(udp));
            map.insert("routes".into(), Value::Object(routes));
            map.insert("route_acks_missing".into(), Value::Object(acks_missing));
        }
        available.push(obj);
    }
    (StatusCode::OK, Json(Value::Array(available))).into_response()
}

/// Port of `app/main.py:api_get_service` (`GET /api/services/{slug}`, lines 5097-5152).
async fn api_get_service(
    principal: Option<Extension<Principal>>,
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let (cat, source) = loaded_catalog();
    let locale = resolve_locale(&headers);
    let overlay = catalog_overlay(source.as_deref(), locale);
    let owner = principal
        .as_ref()
        .is_some_and(|Extension(p)| p.role == Role::Owner);
    let session_owner = principal
        .as_ref()
        .is_some_and(|Extension(p)| p.role == Role::Owner && p.method == AuthMethod::Session);
    let Some(mut obj) = cat
        .get(&slug)
        .map(|svc| overlay.localized(svc))
        .or_else(|| deployment::custom(&state.store, &slug, false, owner))
    else {
        return ApiError::new(
            StatusCode::NOT_FOUND,
            tr(locale, "api.service_not_found", json!({"slug": slug})),
        )
        .into_response();
    };
    let workers = list_workers(&state.store);
    let worker_containers = collect_worker_containers(&workers);
    let mut worker_slugs: HashSet<String> = HashSet::new();
    let mut worker_nodes: HashSet<String> = HashSet::new();
    for (c_slug, node) in &worker_containers {
        worker_slugs.insert(c_slug.clone());
        if c_slug == &slug {
            worker_nodes.insert(node.clone());
        }
    }
    let deployed_slugs = list_deployed_slugs(&state.store);
    let specs = list_worker_specs(&state.store, Some(&slug));
    let recorded_routes = recorded_routes_map(&specs);

    let is_deployed = deployed_slugs.contains(&slug) || worker_slugs.contains(&slug);
    let docker_val = obj.get("docker").cloned().unwrap_or_else(|| json!({}));
    let third_party = is_third_party_image(&obj);
    let req_secret_ack = requires_third_party_secret_ack(&obj);
    let (max_inst, max_reason) = scaling_limit(&obj, locale);
    let copy_vols = volume_per_copy(&obj);
    let custom_imgs = custom_images_map(&specs);
    // A deleted server leaves its deployment record behind.
    let mut current = specs.clone();
    current.retain(|(_, id, _)| workers.iter().any(|w| w.id == *id));
    let (saved_env, saved_secrets) = saved_env_maps(&obj, &current, session_owner);
    let refusal = route_refusal(&obj, true, locale);
    let needs = route_acknowledgements(&obj);
    let udp = route_udp(&docker_val);
    let routes = recorded_routes.get(&slug).cloned().unwrap_or_default();
    let acks_missing = route_acks_missing_map(&obj, &slug, &specs);

    let eligibility = state.eligibility(cat);
    let in_use = eligibility.state(&slug);

    if let Some(map) = obj.as_object_mut() {
        map.insert("deployed".into(), json!(is_deployed));
        if let Some(Some(runs)) = running_slugs(&workers).get(&slug) {
            map.insert("running".into(), json!(runs));
        }
        map.insert("in_use".into(), json!(in_use));
        map.insert("third_party_image".into(), json!(third_party));
        map.insert(
            "requires_third_party_secret_ack".into(),
            json!(req_secret_ack),
        );
        map.insert("node_count".into(), json!(worker_nodes.len()));
        map.insert("has_collector".into(), json!(has_collector(&slug)));
        map.insert("max_instances".into(), json!(max_inst));
        map.insert("max_instances_reason".into(), json!(max_reason));
        map.insert("copies_need_volumes".into(), json!(copy_vols));
        map.insert("custom_images".into(), Value::Object(custom_imgs));
        if !saved_env.is_empty() {
            map.insert("saved_env".into(), Value::Object(saved_env));
        }
        if !saved_secrets.is_empty() {
            map.insert("saved_secrets".into(), Value::Object(saved_secrets));
        }
        map.insert(
            "rating_result".into(),
            cat.get(&slug)
                .map(|svc| svc.rating().clone())
                .unwrap_or_else(|| json!({"rated":false,"grade":null,"summary":"Not rated yet"})),
        );
        map.insert("route_refusal".into(), json!(refusal));
        map.insert("route_needs".into(), json!(needs));
        map.insert("route_udp".into(), json!(udp));
        map.insert("routes".into(), Value::Object(routes));
        map.insert("route_acks_missing".into(), Value::Object(acks_missing));
    }
    (StatusCode::OK, Json(obj)).into_response()
}

// ---------------------------------------------------------------------------
// Container lifecycle routes: logs, start, stop, restart, remove
// ---------------------------------------------------------------------------

fn validate_instance(instance: i64, locale: &str) -> Result<i64, ApiError> {
    if !(1..=MAX_INSTANCES).contains(&instance) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                locale,
                "api.instance_must_between_1",
                json!({"max_instances": MAX_INSTANCES}),
            ),
        ));
    }
    Ok(instance)
}

fn route_on(store: &ServerStore, worker_id: i64, slug: &str) -> Option<i64> {
    let specs = list_worker_specs(store, Some(slug));
    specs
        .into_iter()
        .find(|(_, wid, _)| *wid == worker_id)
        .and_then(|(_, _, spec)| route_of_spec(&spec))
}

fn record_health_event_best_effort(
    store: &ServerStore,
    slug: &str,
    event: &str,
    detail: &str,
    worker_id: i64,
    instance: i64,
) {
    store.with_connection(|conn| {
        let _ = conn.execute(
            "INSERT INTO health_events (slug, event, detail, worker_id, instance) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                slug,
                event,
                detail,
                worker_id,
                (event != "remove").then_some(instance)
            ],
        );
    });
}

fn parse_opt_query_int(
    raw_query: Option<&str>,
    name: &str,
    with_input: bool,
    errs: &mut Vec<Value>,
) -> Option<i64> {
    let raw = crate::s6a_support::query_last(raw_query, name)?;
    match crate::s6a_support::parse_query_int_checked(&raw) {
        crate::s6a_support::QueryInt::InRange(v) => Some(v),
        crate::s6a_support::QueryInt::Overflow => {
            errs.push(crate::s6a_support::issue(
                json!(["query", name]),
                "int_parsing_size",
                "Unable to parse input string as an integer, exceeded maximum size",
                with_input.then(|| json!(raw)),
            ));
            None
        }
        crate::s6a_support::QueryInt::Invalid(kind, msg) => {
            errs.push(crate::s6a_support::issue(
                json!(["query", name]),
                kind,
                msg,
                with_input.then(|| json!(raw)),
            ));
            None
        }
    }
}

fn parse_query_bool_default(
    raw_query: Option<&str>,
    name: &str,
    with_input: bool,
    errs: &mut Vec<Value>,
) -> bool {
    let Some(raw) = crate::s6a_support::query_last(raw_query, name) else {
        return false;
    };
    match crate::pycompat::lax_bool_str(&raw) {
        Some(v) => v,
        None => {
            errs.push(crate::s6a_support::issue(
                json!(["query", name]),
                "bool_parsing",
                "Input should be a valid boolean, unable to interpret input",
                with_input.then(|| json!(raw)),
            ));
            false
        }
    }
}

struct LogsQuery {
    lines: i64,
    worker_id: Option<i64>,
    instance: i64,
}

fn parse_logs_query(raw_query: Option<&str>) -> Result<LogsQuery, Response> {
    let mut errs = Vec::new();
    let lines = parse_opt_query_int(raw_query, "lines", false, &mut errs).unwrap_or(50);
    let worker_id = parse_opt_query_int(raw_query, "worker_id", false, &mut errs);
    let instance = parse_opt_query_int(raw_query, "instance", false, &mut errs).unwrap_or(1);
    if !errs.is_empty() {
        return Err(crate::s6a_support::validation(errs));
    }
    Ok(LogsQuery {
        lines,
        worker_id,
        instance,
    })
}

/// Port of `app/main.py:api_service_logs` (`GET /api/services/{slug}/logs`, lines 11279-11300).
async fn api_service_logs(
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    RawQuery(raw_query): RawQuery,
    deferred: Option<Extension<GuardDeferred>>,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
) -> Response {
    let query = match parse_logs_query(raw_query.as_deref()) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let locale = resolve_locale(&headers);
    if let Err(e) = crate::worker_proxy::validate_slug(&slug, locale) {
        return e.into_response();
    }
    let worker_id = match resolve_worker_id_for(&state.store, query.worker_id, locale) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let copy = match validate_instance(query.instance, locale) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    let clamped_lines = query.lines.min(1000);
    let mut params = vec![("lines".to_owned(), clamped_lines.to_string())];
    if copy > 1 {
        params.push(("instance".to_owned(), copy.to_string()));
    }
    let direct = proxy_to_worker(
        &state.store,
        state.fleet_key.as_ref(),
        worker_id,
        Method::GET,
        &format!("/api/containers/{slug}/logs"),
        Some(&params),
        None,
        None,
        locale,
        Duration::from_secs(30),
    )
    .await;

    let mut resp = match direct {
        Ok(v) => v,
        Err(err) => {
            if err.status == StatusCode::NOT_FOUND
                && copy == 1
                && let Some(pid) = route_on(&state.store, worker_id, &slug)
            {
                let routed_params =
                    vec![("lines".to_owned(), query.lines.clamp(1, 1000).to_string())];
                match proxy_to_worker(
                    &state.store,
                    state.fleet_key.as_ref(),
                    worker_id,
                    Method::GET,
                    &format!("/api/proxied/{slug}/{pid}/logs"),
                    Some(&routed_params),
                    None,
                    None,
                    locale,
                    Duration::from_secs(30),
                )
                .await
                {
                    Ok(v) => v,
                    Err(e2) => return e2.into_response(),
                }
            } else {
                return err.into_response();
            }
        }
    };

    // Mask EarnApp device ids in logs for non-owner-session callers (app/main.py:11295-11299).
    let is_signed_in_owner = principal
        .as_ref()
        .is_some_and(|Extension(p)| p.role == Role::Owner && p.method == AuthMethod::Session);
    if !is_signed_in_owner
        && let Some(logs) = resp.get("logs").and_then(Value::as_str).map(str::to_owned)
        && let Ok(re) = Regex::new(r"sdk-node-[0-9a-fA-F]{16,64}")
    {
        let masked = re.replace_all(&logs, "sdk-node-***").into_owned();
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("logs".into(), Value::String(masked));
        }
    }

    (StatusCode::OK, Json(resp)).into_response()
}

struct LifecycleQuery {
    worker_id: Option<i64>,
    instance: i64,
}

fn parse_lifecycle_query(raw_query: Option<&str>) -> Result<LifecycleQuery, Response> {
    let mut errs = Vec::new();
    let worker_id = parse_opt_query_int(raw_query, "worker_id", false, &mut errs);
    let instance = parse_opt_query_int(raw_query, "instance", false, &mut errs).unwrap_or(1);
    if !errs.is_empty() {
        return Err(crate::s6a_support::validation(errs));
    }
    Ok(LifecycleQuery {
        worker_id,
        instance,
    })
}

fn parse_legacy_lifecycle_query(raw_query: Option<&str>) -> Result<Option<i64>, Response> {
    crate::s6a_support::query_int(raw_query, "worker_id", true)
}

async fn run_lifecycle_command(
    state: &ActionState,
    fleet: Option<&cashpilot_server_jobs::FleetHealthState>,
    slug: &str,
    command: &str,
    worker_id: Option<i64>,
    instance: i64,
    locale: &str,
) -> Response {
    if let Err(e) = crate::worker_proxy::validate_slug(slug, locale) {
        return e.into_response();
    }
    run_lifecycle_command_validated(state, fleet, slug, command, worker_id, instance, locale).await
}

async fn run_lifecycle_command_validated(
    state: &ActionState,
    fleet: Option<&cashpilot_server_jobs::FleetHealthState>,
    slug: &str,
    command: &str,
    worker_id: Option<i64>,
    instance: i64,
    locale: &str,
) -> Response {
    let worker_id = match resolve_worker_id_for(&state.store, worker_id, locale) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let copy = match validate_instance(instance, locale) {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    let _copy_lock = cashpilot_server_jobs::fleet_state::shared_copy_lock(slug, worker_id, copy)
        .lock_owned()
        .await;
    if command == "stop"
        && let Some(f) = fleet
    {
        let now_unix = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
        f.record_owner_stop(slug, worker_id, copy, now_unix);
    }
    let params = if copy > 1 {
        Some(vec![("instance".to_owned(), copy.to_string())])
    } else {
        None
    };
    let timeout = command_timeout(&state.store, slug, worker_id, command);
    let direct = proxy_to_worker(
        &state.store,
        state.fleet_key.as_ref(),
        worker_id,
        Method::POST,
        &format!("/api/containers/{slug}/{command}"),
        params.as_deref(),
        None,
        None,
        locale,
        timeout,
    )
    .await;

    let mut answered = report::Which::Direct(copy);
    let result = match direct {
        Ok(v) => Ok(v),
        Err(err) => {
            if err.status == StatusCode::NOT_FOUND
                && copy == 1
                && let Some(pid) = route_on(&state.store, worker_id, slug)
            {
                answered = report::Which::Proxied(pid);
                let _copy_lock = routed::copy_lock(pid, worker_id, slug).await;
                let pending_removal = if matches!(command, "start" | "restart") {
                    state
                        .store
                        .with_connection(|c| {
                            c.query_row(
                                "SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE proxy_id=?1 AND worker_id=?2 AND slug=?3 AND COALESCE(removing_since, '') != '')",
                                rusqlite::params![pid, worker_id, slug],
                                |r| r.get::<_, bool>(0),
                            )
                        })
                        .map_err(internal)
                } else {
                    Ok(false)
                };
                match pending_removal {
                    Err(e) => Err(e),
                    Ok(true) => Err(ApiError::new(
                        StatusCode::CONFLICT,
                        tr(locale, "api.removed_meanwhile", Value::Null),
                    )),
                    Ok(false) => match routed::proxy(&state.store, pid, locale) {
                        Err(e) => Err(e),
                        Ok(p) => {
                            let mut eff_cmd = command;
                            let mut restart_res: Option<Result<Value, ApiError>> = None;
                            if eff_cmd == "restart" {
                                let r = proxy_to_worker(
                                    &state.store,
                                    state.fleet_key.as_ref(),
                                    worker_id,
                                    Method::POST,
                                    &format!("/api/proxied/{slug}/{pid}/restart"),
                                    None,
                                    Some(&json!({"report_stopped": true})),
                                    None,
                                    locale,
                                    timeout,
                                )
                                .await
                                .map_err(|e| p.mask(e));
                                match r {
                                    Err(ref e)
                                        if e.status == StatusCode::CONFLICT
                                            && e.detail.get("error").and_then(Value::as_str)
                                                == Some("proxied_copy_stopped") =>
                                    {
                                        eff_cmd = "start";
                                    }
                                    other => {
                                        restart_res = Some(other);
                                    }
                                }
                            }
                            if let Some(res) = restart_res {
                                res
                            } else if eff_cmd == "start" {
                                let wg_old = p.definition["kind"].as_str() == Some("wireguard")
                                    && !load_worker(&state.store, worker_id)
                                        .map(|w| w.features())
                                        .unwrap_or_default()
                                        .iter()
                                        .any(|f| f == "proxy_wireguard");
                                if let Err(e) = p.check_cap(locale) {
                                    Err(e)
                                } else if wg_old {
                                    Err(ApiError::new(
                                        StatusCode::CONFLICT,
                                        tr(locale, "api.worker_too_old_wireguard", Value::Null),
                                    ))
                                } else {
                                    let start_body = json!({"proxy": p.spec(), "expected_container": Value::Null});
                                    let res = match proxy_to_worker(
                                        &state.store,
                                        state.fleet_key.as_ref(),
                                        worker_id,
                                        Method::POST,
                                        &format!("/api/proxied/{slug}/{pid}/start-checked"),
                                        None,
                                        Some(&start_body),
                                        None,
                                        locale,
                                        timeout,
                                    )
                                    .await
                                    {
                                        Ok(v) => Ok(v),
                                        Err(e)
                                            if e.status == StatusCode::METHOD_NOT_ALLOWED
                                                || (e.status == StatusCode::NOT_FOUND
                                                    && e.detail.as_str().is_some_and(|s| {
                                                        s.contains("HTTP 404")
                                                    })) =>
                                        {
                                            proxy_to_worker(
                                                &state.store,
                                                state.fleet_key.as_ref(),
                                                worker_id,
                                                Method::POST,
                                                &format!("/api/proxied/{slug}/{pid}/start"),
                                                None,
                                                Some(&json!({"proxy": p.spec()})),
                                                None,
                                                locale,
                                                timeout,
                                            )
                                            .await
                                        }
                                        Err(e) => Err(e),
                                    }
                                    .map_err(|e| {
                                        let masked = p.mask(e);
                                        if masked.status == StatusCode::CONFLICT
                                            && matches!(
                                                masked.detail.get("error").and_then(Value::as_str),
                                                Some(
                                                    "deploy_target_changed"
                                                        | "confirm_proxy_start_targets"
                                                )
                                            )
                                        {
                                            ApiError::new(
                                                StatusCode::CONFLICT,
                                                tr(
                                                    locale,
                                                    "api.starting_would_replace_container_worker",
                                                    json!({"slug": slug}),
                                                ),
                                            )
                                        } else {
                                            masked
                                        }
                                    });
                                    if res.is_ok() {
                                        let _ = state.store.with_connection(|c| {
                                        c.execute(
                                            "UPDATE proxied_copies SET stopped_by_cap=0 WHERE proxy_id=? AND worker_id=? AND slug=?",
                                            rusqlite::params![pid, worker_id, slug],
                                        )
                                    });
                                    }
                                    res
                                }
                            } else {
                                let res = proxy_to_worker(
                                    &state.store,
                                    state.fleet_key.as_ref(),
                                    worker_id,
                                    Method::POST,
                                    &format!("/api/proxied/{slug}/{pid}/{eff_cmd}"),
                                    None,
                                    None,
                                    None,
                                    locale,
                                    timeout,
                                )
                                .await
                                .map_err(|e| p.mask(e));
                                if res.is_ok() {
                                    let _ = state.store.with_connection(|c| {
                                    c.execute(
                                        "UPDATE proxied_copies SET stopped_by_cap=0 WHERE proxy_id=? AND worker_id=? AND slug=?",
                                        rusqlite::params![pid, worker_id, slug],
                                    )
                                });
                                }
                                res
                            }
                        }
                    },
                }
            } else {
                Err(err)
            }
        }
    };

    match result {
        Ok(v) => {
            if command == "stop"
                && let Some(f) = fleet
            {
                // A heartbeat during a slow stop still says "running"; only a later one counts.
                let now_unix = chrono::Utc::now().timestamp_millis() as f64 / 1000.0;
                f.record_owner_stop(slug, worker_id, copy, now_unix);
            }
            report::confirmed(&state.store, worker_id, slug, answered, command);
            record_health_event_best_effort(&state.store, slug, command, "", worker_id, copy);
            crate::metrics_bridge::record_container_lifecycle(&state.store, command, slug);
            (StatusCode::OK, Json(v)).into_response()
        }
        Err(err) => {
            if err.status == StatusCode::GATEWAY_TIMEOUT && matches!(command, "start" | "restart") {
                record_health_event_best_effort(&state.store, slug, command, "", worker_id, copy);
            }
            err.into_response()
        }
    }
}

async fn run_lifecycle_detached(
    state: ActionState,
    fleet: Option<cashpilot_server_jobs::FleetHealthState>,
    slug: String,
    command: &'static str,
    worker_id: Option<i64>,
    instance: i64,
    headers: HeaderMap,
) -> Response {
    crate::detached::spawn(async move {
        let locale = resolve_locale(&headers);
        run_lifecycle_command(
            &state,
            fleet.as_ref(),
            &slug,
            command,
            worker_id,
            instance,
            locale,
        )
        .await
    })
    .await
    .unwrap_or_else(|e| internal(e).into_response())
}

/// Port of `app/main.py:api_service_start` (`POST /api/services/{slug}/start`, lines 11267-11276).
async fn api_service_start(
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    RawQuery(raw_query): RawQuery,
    deferred: Option<Extension<GuardDeferred>>,
    fleet: Option<Extension<cashpilot_server_jobs::FleetHealthState>>,
    headers: HeaderMap,
) -> Response {
    let q = match parse_lifecycle_query(raw_query.as_deref()) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    run_lifecycle_detached(
        state,
        fleet.map(|Extension(f)| f),
        slug,
        "start",
        q.worker_id,
        q.instance,
        headers,
    )
    .await
}

/// Port of `app/main.py:api_service_stop` (`POST /api/services/{slug}/stop`, lines 11260-11264).
async fn api_service_stop(
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    RawQuery(raw_query): RawQuery,
    deferred: Option<Extension<GuardDeferred>>,
    fleet: Option<Extension<cashpilot_server_jobs::FleetHealthState>>,
    headers: HeaderMap,
) -> Response {
    let q = match parse_lifecycle_query(raw_query.as_deref()) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    run_lifecycle_detached(
        state,
        fleet.map(|Extension(f)| f),
        slug,
        "stop",
        q.worker_id,
        q.instance,
        headers,
    )
    .await
}

/// Port of `app/main.py:api_service_restart` (`POST /api/services/{slug}/restart`, lines 11253-11257).
async fn api_service_restart(
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    RawQuery(raw_query): RawQuery,
    deferred: Option<Extension<GuardDeferred>>,
    fleet: Option<Extension<cashpilot_server_jobs::FleetHealthState>>,
    headers: HeaderMap,
) -> Response {
    let q = match parse_lifecycle_query(raw_query.as_deref()) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    run_lifecycle_detached(
        state,
        fleet.map(|Extension(f)| f),
        slug,
        "restart",
        q.worker_id,
        q.instance,
        headers,
    )
    .await
}

/// Port of `app/main.py:api_stop` (`POST /api/stop/{slug}`, lines 8400-8402).
async fn api_stop(
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    RawQuery(raw_query): RawQuery,
    deferred: Option<Extension<GuardDeferred>>,
    fleet: Option<Extension<cashpilot_server_jobs::FleetHealthState>>,
    headers: HeaderMap,
) -> Response {
    let worker_id = match parse_legacy_lifecycle_query(raw_query.as_deref()) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    run_lifecycle_detached(
        state,
        fleet.map(|Extension(f)| f),
        slug,
        "stop",
        worker_id,
        1,
        headers,
    )
    .await
}

/// Port of `app/main.py:api_restart` (`POST /api/restart/{slug}`, lines 8405-8407).
async fn api_restart(
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    RawQuery(raw_query): RawQuery,
    deferred: Option<Extension<GuardDeferred>>,
    fleet: Option<Extension<cashpilot_server_jobs::FleetHealthState>>,
    headers: HeaderMap,
) -> Response {
    let worker_id = match parse_legacy_lifecycle_query(raw_query.as_deref()) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    run_lifecycle_detached(
        state,
        fleet.map(|Extension(f)| f),
        slug,
        "restart",
        worker_id,
        1,
        headers,
    )
    .await
}

// ---------------------------------------------------------------------------
// DELETE /api/services/{slug} and DELETE /api/remove/{slug}
// ---------------------------------------------------------------------------

struct RemoveQuery {
    worker_id: Option<i64>,
    delete_volumes: bool,
    allow_delete_critical: bool,
    only_if_restore_unfinished: bool,
    critical_set: Option<String>,
}

fn parse_remove_query(raw_query: Option<&str>, with_input: bool) -> Result<RemoveQuery, Response> {
    let mut errs = Vec::new();
    let worker_id = parse_opt_query_int(raw_query, "worker_id", with_input, &mut errs);
    let delete_volumes =
        parse_query_bool_default(raw_query, "delete_volumes", with_input, &mut errs);
    let allow_delete_critical =
        parse_query_bool_default(raw_query, "allow_delete_critical", with_input, &mut errs);
    let only_if_restore_unfinished = parse_query_bool_default(
        raw_query,
        "only_if_restore_unfinished",
        with_input,
        &mut errs,
    );
    let critical_set = crate::s6a_support::query_last(raw_query, "critical_set");
    if !errs.is_empty() {
        return Err(crate::s6a_support::validation(errs));
    }
    Ok(RemoveQuery {
        worker_id,
        delete_volumes,
        allow_delete_critical,
        only_if_restore_unfinished,
        critical_set,
    })
}

async fn svc_remove(
    ip: &str,
    state: &ActionState,
    slug: &str,
    q: RemoveQuery,
    body_bytes: Bytes,
    headers: &HeaderMap,
    principal: Option<&Principal>,
) -> Response {
    if let Err(e) = crate::worker_proxy::validate_slug(slug, resolve_locale(headers)) {
        return e.into_response();
    }
    svc_remove_validated(ip, state, slug, q, body_bytes, headers, principal).await
}

async fn svc_remove_validated(
    ip: &str,
    state: &ActionState,
    slug: &str,
    q: RemoveQuery,
    body_bytes: Bytes,
    headers: &HeaderMap,
    principal: Option<&Principal>,
) -> Response {
    if q.allow_delete_critical {
        let is_owner = principal.is_some_and(|p| p.role == Role::Owner);
        if !is_owner {
            return ApiError::new(
                StatusCode::FORBIDDEN,
                tr(
                    resolve_locale(headers),
                    "api.owner_access_required",
                    Value::Null,
                ),
            )
            .into_response();
        }
    }
    let worker_id = match resolve_worker_id_for(&state.store, q.worker_id, resolve_locale(headers))
    {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let keep_wallet_seed = wallet::seed_to_keep(&state.store, slug, worker_id, q.delete_volumes);
    let _claim = state.claim(slug).await;
    let _deploy_lock =
        match crate::deployment_forget::acquire_deploy_lock_waiting(slug, Some(worker_id)).await {
            Ok(g) => g,
            Err(_) => return internal("deploy lock poisoned").into_response(),
        };
    let critical_set = if q.delete_volumes && q.allow_delete_critical {
        q.critical_set
    } else {
        None
    };

    let mut extra_headers: Vec<(String, String)> = Vec::new();
    if q.delete_volumes && q.allow_delete_critical {
        let parsed_body: Option<Value> = serde_json::from_slice(&body_bytes).ok();
        let password = parsed_body
            .as_ref()
            .and_then(|v| v.get("step_up_password"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let Some(pw) = password else {
            let box_name = load_worker(&state.store, worker_id)
                .map(|w| {
                    if w.name.is_empty() {
                        format!("worker {worker_id}")
                    } else {
                        w.name
                    }
                })
                .unwrap_or_else(|| format!("worker {worker_id}"));
            return ApiError::new(
                StatusCode::FORBIDDEN,
                json!({
                    "error": "step_up_required",
                    "message": tr(resolve_locale(headers),"api.deleting_data_destroys_any_node",json!({"slug":slug,"box":box_name})),
                }),
            )
            .into_response();
        };
        if let Err(e) = verify_owner_step_up_password(
            &state.auth,
            principal,
            pw,
            ACTION_DELETE_CRITICAL,
            &format!("{slug}|{worker_id}"),
            ip,
            resolve_locale(headers),
        )
        .await
        {
            return e.into_response();
        }
        let client_id = load_worker(&state.store, worker_id)
            .map(|w| w.client_id)
            .unwrap_or_default();
        let target = delete_target(slug, &client_id, critical_set.as_deref());
        let token = match sign_for_worker_for(
            &state.store,
            worker_id,
            ACTION_DELETE_CRITICAL,
            &target,
            resolve_locale(headers),
        ) {
            Ok(tok) => tok,
            Err(e) => return e.into_response(),
        };
        extra_headers.push((APPROVAL_HEADER.to_owned(), token));
    }

    let mut params: Vec<(String, String)> = Vec::new();
    if q.delete_volumes {
        params.push(("delete_volumes".to_owned(), "true".to_owned()));
        if q.allow_delete_critical {
            params.push(("allow_delete_critical".to_owned(), "true".to_owned()));
        }
        if let Some(ref cset) = critical_set {
            params.push(("critical_set".to_owned(), cset.clone()));
        }
    }
    if q.only_if_restore_unfinished {
        params.push(("only_if_restore_unfinished".to_owned(), "true".to_owned()));
    }

    let timeout = command_timeout(&state.store, slug, worker_id, "remove");
    let locale = resolve_locale(headers);
    let resp = proxy_to_worker(
        &state.store,
        state.fleet_key.as_ref(),
        worker_id,
        Method::DELETE,
        &format!("/api/containers/{slug}"),
        if params.is_empty() {
            None
        } else {
            Some(&params)
        },
        None,
        if extra_headers.is_empty() {
            None
        } else {
            Some(&extra_headers)
        },
        locale,
        timeout,
    )
    .await;

    let fallback_pid = if matches!(&resp,Err(e) if e.status==StatusCode::NOT_FOUND && e.error_code()!=Some("restore_unfinished"))
        && !q.only_if_restore_unfinished
    {
        route_on(&state.store, worker_id, slug)
    } else {
        None
    };
    let fallback = fallback_pid.is_some();
    let result = match resp {
        Ok(v) => v,
        Err(_) if fallback => {
            let pid = fallback_pid.unwrap();
            match routed::remove_all(state, pid, worker_id, slug, locale).await {
                Ok(v) if v["status"] == "removing" => {
                    record_health_event_best_effort(&state.store, slug, "remove", "", worker_id, 1);
                    crate::metrics_bridge::record_container_lifecycle(&state.store, "remove", slug);
                    return Json(v).into_response();
                }
                Ok(v) => v,
                Err(e) => return e.into_response(),
            }
        }
        Err(mut err) => {
            if err.error_code() == Some("restore_unfinished")
                && let Some(obj) = err.detail.as_object_mut()
            {
                let wname = load_worker(&state.store, worker_id)
                    .map(|w| w.name)
                    .unwrap_or_default();
                obj.insert("worker_id".into(), json!(worker_id));
                obj.insert("worker_name".into(), json!(wname));
            }
            return err.into_response();
        }
    };

    if !fallback && q.delete_volumes && q.allow_delete_critical {
        let outcome = if result
            .get("failed_volumes")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
            || result
                .get("replaced_volumes")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
        {
            "partial"
        } else if result
            .get("deleted_volumes")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
        {
            "deleted"
        } else {
            "none_deleted"
        };
        audit_done(
            &state.store,
            principal,
            "delete_critical_volumes",
            slug,
            outcome,
            Some(worker_id),
            "",
        );
    }
    if let Err(e) = state
        .store
        .with_connection_mut(|conn| -> rusqlite::Result<()> {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let args = rusqlite::params![slug, worker_id];
            if let Some(ref key) = keep_wallet_seed {
                wallet::keep_removed_wallet(&tx, &state.store, slug, worker_id, key)?;
            }
            removal::forget_deployment(&state.store, &tx, worker_id, slug)?;
            use rusqlite::OptionalExtension;
            if let Some(raw) = tx
                .query_row(
                    "SELECT COALESCE(containers,'[]') FROM workers WHERE id=?",
                    [worker_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                && let Ok(mut arr) = serde_json::from_str::<Vec<Value>>(&raw)
            {
                arr.retain(|c| c["slug"] != slug);
                tx.execute(
                    "UPDATE workers SET containers=? WHERE id=?",
                    rusqlite::params![json!(arr).to_string(), worker_id],
                )?;
            }
            if result.get("proxied_error").is_none() {
                tx.execute(
                    "DELETE FROM proxied_copies WHERE slug=? AND worker_id=?",
                    args,
                )?;
                tx.execute(
                    "UPDATE device_identities SET status='retired',retired_at=datetime('now') \
                     WHERE slug=? AND worker_id=? AND instance LIKE 'p%' AND kind!='backup' AND status='active'",
                    args,
                )?;
                if let Some(info_raw) = tx
                    .query_row(
                        "SELECT COALESCE(system_info,'{}') FROM workers WHERE id=?",
                        [worker_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    && let Ok(mut info) = serde_json::from_str::<Value>(&info_raw)
                    && let Some(entries) = info["proxied"].as_array_mut()
                {
                    let before = entries.len();
                    entries.retain(|e| {
                        e.as_object()
                            .map(crate::placement::container_slug)
                            .as_deref()
                            != Some(slug)
                    });
                    if entries.len() != before {
                        tx.execute(
                            "UPDATE workers SET system_info=? WHERE id=? AND system_info=?",
                            rusqlite::params![info.to_string(), worker_id, info_raw],
                        )?;
                    }
                }
            }
            tx.commit()
        })
    {
        return internal(e).into_response();
    }
    record_health_event_best_effort(&state.store, slug, "remove", "", worker_id, 1);
    crate::metrics_bridge::record_container_lifecycle(&state.store, "remove", slug);
    (StatusCode::OK, Json(result)).into_response()
}

/// Port of `app/main.py:api_service_remove` (`DELETE /api/services/{slug}`, lines 11303-11315).
async fn api_service_remove(
    Extension(ClientIp(ip)): Extension<ClientIp>,
    State(state): State<ActionState>,
    (Path(slug), RawQuery(raw_query)): (Path<String>, RawQuery),
    deferred: Option<Extension<GuardDeferred>>,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    let q = match parse_remove_query(raw_query.as_deref(), false) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    crate::detached::spawn(async move {
        svc_remove(
            &ip,
            &state,
            &slug,
            q,
            body,
            &headers,
            principal.as_ref().map(|Extension(p)| p),
        )
        .await
    })
    .await
    .unwrap_or_else(|_| crate::pycompat::internal_server_error())
}

/// Port of `app/main.py:api_remove` (`DELETE /api/remove/{slug}`, lines 8410-8422).
async fn api_remove(
    Extension(ClientIp(ip)): Extension<ClientIp>,
    State(state): State<ActionState>,
    (Path(slug), RawQuery(raw_query)): (Path<String>, RawQuery),
    deferred: Option<Extension<GuardDeferred>>,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Response {
    let q = match parse_remove_query(raw_query.as_deref(), true) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    crate::detached::spawn(async move {
        svc_remove(
            &ip,
            &state,
            &slug,
            q,
            body,
            &headers,
            principal.as_ref().map(|Extension(p)| p),
        )
        .await
    })
    .await
    .unwrap_or_else(|_| crate::pycompat::internal_server_error())
}

// ---------------------------------------------------------------------------
// POST /api/deploy/{slug} (`app/main.py:5576-6278`)
// ---------------------------------------------------------------------------

struct DeployQuery {
    worker_id: Option<i64>,
}

#[derive(Deserialize, Default)]
struct DeployRequest {
    #[serde(skip)]
    update: Option<images::Update>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    replace_existing: bool,
    expected_containers: Option<HashMap<String, String>>,
    hostname: Option<String>,
    instances: Option<i64>,
    image: Option<String>,
    #[serde(default)]
    rename_devices: bool,
    step_up_password: Option<String>,
    route: Option<i64>,
    route_acknowledged: Option<Vec<String>>,
    #[serde(default)]
    allow_shared_identity: bool,
    wallet_seed: Option<wallet::WalletSeedChoice>,
    #[serde(default)]
    only_if_running: bool,
}

fn image_ref_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^[a-z0-9](?:[a-z0-9._/-]*[a-z0-9])?(?::[A-Za-z0-9_.-]+)?(?:@sha256:[0-9a-f]{64})?$",
        )
        .unwrap()
    })
}

fn var_placeholder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\$\{(\w+)\}").unwrap())
}

fn parse_port_mapping(mapping: &str) -> Result<(String, Value), String> {
    let parts: Vec<&str> = mapping.split(':').collect();
    match parts.as_slice() {
        [host, container] => {
            let key = if container.contains('/') {
                (*container).to_owned()
            } else {
                format!("{container}/tcp")
            };
            let host_port: i64 = host
                .parse()
                .map_err(|_| format!("invalid host port '{host}'"))?;
            Ok((key, json!(host_port)))
        }
        [addr, host, container] => {
            let key = if container.contains('/') {
                (*container).to_owned()
            } else {
                format!("{container}/tcp")
            };
            let host_port: i64 = host
                .parse()
                .map_err(|_| format!("invalid host port '{host}'"))?;
            Ok((key, json!([addr, host_port])))
        }
        _ => Err(format!("invalid port mapping '{mapping}'")),
    }
}

pub(crate) fn get_recorded_spec(store: &ServerStore, slug: &str, worker_id: i64) -> Option<Value> {
    let enc: Option<String> = store.with_connection(|conn| {
        conn.query_row(
            "SELECT spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
            rusqlite::params![slug, worker_id],
            |r| r.get(0),
        )
        .ok()
    });
    enc.and_then(|e| store.fernet().decrypt_value(&e).ok())
        .and_then(|p| serde_json::from_str(&p).ok())
}

fn save_deployment_records(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    container_id: &str,
    spec: &Value,
) -> Result<(), ApiError> {
    save_records(store, slug, worker_id, container_id, spec, false)
}

/// `renamed`: the new record names the devices differently, so every proxied copy
/// is marked for its rebuild in the same transaction. A deploy that stops before
/// the rebuild then leaves copies that a retry still finds.
fn save_records(
    store: &ServerStore,
    slug: &str,
    worker_id: i64,
    container_id: &str,
    spec: &Value,
    renamed: bool,
) -> Result<(), ApiError> {
    let spec_enc = store
        .fernet()
        .encrypt_value(&spec.to_string())
        .map_err(internal)?;
    let seed_key = load_catalog()
        .get(slug)
        .and_then(|s| wallet::seed_key(s.data()))
        .map(str::to_owned);
    store
        .with_connection_mut(|conn| -> rusqlite::Result<()> {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if let Some(ref key) = seed_key {
                wallet::keep_legacy_fleet_wallet(&tx, store, slug, key, worker_id)?;
            }
            tx.execute(
                "INSERT INTO deployments (slug, container_id, spec_encrypted, status) \
             VALUES (?1, ?2, ?3, 'running') \
             ON CONFLICT(slug) DO UPDATE SET \
               container_id = excluded.container_id, \
               spec_encrypted = excluded.spec_encrypted, \
               deployed_at = datetime('now'), \
               status = 'running'",
                rusqlite::params![slug, container_id, spec_enc],
            )?;
            tx.execute(
                "DELETE FROM config WHERE key = ?1",
                [format!("_removed_deployment:{slug}")],
            )?;
            tx.execute(
                "DELETE FROM config WHERE key = ?1",
                [format!("_import_waiting:{slug}")],
            )?;
            use rusqlite::OptionalExtension;
            let old_row: Option<(Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
                    rusqlite::params![slug, worker_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let prior_enc = match old_row {
                Some((ref old_cur, ref old_prior)) => {
                    let same = old_cur
                        .as_deref()
                        .and_then(|e| store.fernet().decrypt_value(e).ok())
                        .and_then(|p: String| serde_json::from_str::<Value>(&p).ok())
                        .is_some_and(|v| v == *spec);
                    if same {
                        old_prior.clone()
                    } else {
                        old_cur.clone()
                    }
                }
                None => None,
            };
            tx.execute(
                "INSERT OR REPLACE INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at, prior_spec_encrypted) \
             VALUES (?1, ?2, ?3, datetime('now'), ?4)",
                rusqlite::params![slug, worker_id, spec_enc, prior_enc],
            )?;
            if renamed {
                // The routed copy is the service itself, never a copy to rebuild.
                tx.execute(
                    "UPDATE proxied_copies SET rename_pending = 1 \
                     WHERE slug = ?1 AND worker_id = ?2 AND proxy_id IS NOT ?3",
                    rusqlite::params![slug, worker_id, route_of_spec(spec)],
                )?;
            }
            tx.commit()
        })
        .map_err(internal)
}

async fn probe_target(
    state: &ActionState,
    worker_id: i64,
    slug: &str,
    instance: i64,
    proxy: Option<i64>,
    locale: &str,
) -> Result<(String, bool), ApiError> {
    let base = proxy.map_or_else(
        || format!("/api/containers/{slug}"),
        |p| format!("/api/proxied/{slug}/{p}"),
    );
    let endpoint = if proxy.is_some() {
        "deploy"
    } else {
        "deploy-checked"
    };
    let params = [("instance".to_owned(), instance.to_string())];
    let params = proxy.is_none().then_some(params.as_slice());
    let probe = match proxy_to_worker(
        &state.store,
        state.fleet_key.as_ref(),
        worker_id,
        Method::GET,
        &format!("{base}/{endpoint}"),
        params,
        None,
        None,
        locale,
        Duration::from_secs(30),
    )
    .await
    {
        Ok(v) => v,
        Err(e) if matches!(e.status.as_u16(), 404 | 405) => Value::Null,
        Err(e) => return Err(e),
    };
    let (current, checked) = if let Some(id) = probe["expected_container"]
        .as_str()
        .filter(|s| deploy_target_id_re().is_match(s))
    {
        (id.to_owned(), true)
    } else {
        let worker = load_worker(&state.store, worker_id);
        if proxy.is_none() && worker.as_ref().is_some_and(WorkerRecord::is_desktop) {
            return Err(ApiError::new(StatusCode::CONFLICT, {
                let w = worker.as_ref().unwrap();
                let name = if w.name.is_empty() {
                    format!("worker {worker_id}")
                } else {
                    w.name.clone()
                };
                let version = text(&w.system_info["version"])
                    .trim()
                    .trim_start_matches('v');
                let runs = if version.split('.').count() == 3
                    && version.split('.').all(|s| s.parse::<u64>().is_ok())
                {
                    format!("CashPilotClub Desktop {version}")
                } else {
                    "a CashPilotClub Desktop".into()
                };
                format!(
                    "{name} runs {runs} that cannot check which container a deploy would replace, so nothing was deployed. Update CashPilot Club Desktop on that computer to 2.0.0 or newer, then deploy again."
                )
            }));
        }
        let mut absent = probe["exists"] == false;
        if !probe["exists"].is_boolean() {
            let mut query = params.unwrap_or_default().to_vec();
            query.push(("lines".into(), "1".into()));
            if let Err(e) = proxy_to_worker(
                &state.store,
                state.fleet_key.as_ref(),
                worker_id,
                Method::GET,
                &format!("{base}/logs"),
                Some(&query),
                None,
                None,
                locale,
                Duration::from_secs(30),
            )
            .await
            {
                let key = if proxy.is_some() {
                    "err.proxy_tunnel.no_proxied_copy_through_proxy"
                } else if instance > 1 {
                    "err.orchestrator.instance_not_found"
                } else {
                    "err.orchestrator.container_not_found"
                };
                // A worker older than its translations answers in English.
                let args = json!({"slug":slug,"instance":instance,"proxy_id":proxy});
                let gone = [locale, "en"]
                    .iter()
                    .any(|lang| e.detail == tr(lang, key, args.clone()));
                if e.status != StatusCode::NOT_FOUND || !gone {
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        tr(locale, "api.worker_could_not_check_deploy", Value::Null),
                    ));
                }
                absent = true;
            }
        }
        if absent {
            ("none".into(), false)
        } else {
            let inventory = if proxy.is_some() {
                worker
                    .map(|w| w.system_info["proxied"].clone())
                    .unwrap_or_default()
            } else {
                proxy_to_worker(
                    &state.store,
                    state.fleet_key.as_ref(),
                    worker_id,
                    Method::GET,
                    "/api/containers",
                    None,
                    None,
                    None,
                    locale,
                    Duration::from_secs(30),
                )
                .await?
            };
            let target = rows(&inventory)
                .iter()
                .find(|row| {
                    row["slug"] == slug
                        && proxy.map_or_else(
                            || row["instance"].as_i64().unwrap_or(1) == instance,
                            |p| row["proxy_id"] == p,
                        )
                })
                .and_then(|row| row["container_id"].as_str())
                .filter(|id| *id != "none" && deploy_target_id_re().is_match(id))
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::CONFLICT,
                        tr(
                            locale,
                            "api.container_already_exists_update_worker",
                            Value::Null,
                        ),
                    )
                })?;
            (target.to_owned(), false)
        }
    };
    Ok((current, checked))
}

pub(super) fn deploy_in_use(state: &ActionState, slug: &str) -> Value {
    let snap = state.eligibility(load_catalog());
    match snap.state(slug) {
        Some(b) => Value::Bool(b),
        None => Value::Null,
    }
}

fn only_if_running_unsupported() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        json!({
            "error": "only_if_running_unsupported",
            "message": "This deploy target cannot check whether the earner is still running before replacing it. Update the worker or deploy directly."
        }),
    )
}

/// Port of `app/main.py:_say_route_left` (`main.py:6861-6895`).
fn say_route_left(
    store: &ServerStore,
    err: &mut ApiError,
    svc: &Value,
    slug: &str,
    proxy_ids: &[i64],
    locale: &str,
) {
    if proxy_ids.is_empty() {
        return;
    }
    let proxy_names: Vec<String> = proxy_ids
        .iter()
        .map(|&id| {
            routed::proxy(store, id, locale)
                .ok()
                .and_then(|p| {
                    p.definition["name"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| tr(locale, "app.route.proxy_n", json!({"id": id})))
        })
        .collect();
    let service_name = svc["name"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or(slug);
    let detail_text = err
        .detail
        .as_str()
        .or_else(|| err.detail.get("message").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_owned();
    let key = if err.outcome_unknown {
        "api.route_left_no_answer"
    } else {
        "api.route_left_then_refused"
    };
    let message = tr(
        locale,
        key,
        json!({"service": service_name, "detail": detail_text, "proxy": proxy_names.join(", ")}),
    );
    if let Some(obj) = err.detail.as_object_mut() {
        obj.insert("message".into(), Value::String(message));
        obj.insert("route_left".into(), json!(proxy_ids));
    } else {
        err.detail = Value::String(message);
    }
}

/// An image update also waits out the worker's trial, its grace and the clean stop of a new build
/// it undoes.
fn direct_deploy_timeout(slug: &str, settle: Option<u64>) -> Duration {
    let trial = settle.map_or(0, |s| {
        s + 30 + crate::worker_proxy::catalog_stop_timeout(slug)
    });
    deploy_timeout(slug) + Duration::from_secs(trial)
}

#[allow(clippy::too_many_arguments)]
async fn send_worker_deploy_locked(
    state: &ActionState,
    worker_id: i64,
    slug: &str,
    spec: &Value,
    expected: &str,
    locale: &str,
    proxy: Option<&routed::Proxy>,
    approve: bool,
) -> Result<Value, ApiError> {
    if !deploy_target_id_re().is_match(expected) {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            tr(locale, "api.expected_container_id_none", Value::Null),
        ));
    }
    let instance = spec.get("instance").and_then(Value::as_i64).unwrap_or(1);

    let base = proxy.map_or_else(
        || format!("/api/containers/{slug}"),
        |p| format!("/api/proxied/{slug}/{}", p.id),
    );
    let endpoint = if proxy.is_some() {
        "deploy"
    } else {
        "deploy-checked"
    };
    let (current, checked) = probe_target(
        state,
        worker_id,
        slug,
        instance,
        proxy.map(|p| p.id),
        locale,
    )
    .await?;
    if !checked && current != expected {
        if current != "none" && expected == "none" {
            let key = proxy.map_or_else(|| instance.to_string(), |p| format!("p{}", p.id));
            confirm::ask_confirmation(
                &state.store,
                worker_id,
                slug,
                &[(key, current.clone())],
                true,
                locale,
            )?;
        }
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            json!({
                "error": "deploy_target_changed",
                "message": tr(locale,"api.deploy_target_changed_review_again",json!({"product":"the worker"})),
                "current_container": current,
            }),
        ));
    }

    if spec.get("settle_seconds").is_some()
        && (!checked
            || !load_worker(&state.store, worker_id)
                .is_some_and(|w| w.features().iter().any(|f| f == "image_updates")))
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            json!({"error":"image_update_unsupported","message":"This box's worker is too old for an image update with a check. Update the worker."}),
        ));
    }
    if proxy.is_none()
        && spec.get("only_if_running") == Some(&Value::Bool(true))
        && (!checked
            || !load_worker(&state.store, worker_id)
                .is_some_and(|w| w.features().iter().any(|f| f == "earner_secrets_switch")))
    {
        return Err(only_if_running_unsupported());
    }
    let mut body = spec.clone();
    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            "expected_container".into(),
            Value::String(expected.to_owned()),
        );
        obj.remove("replace_existing");
        if !checked && current != "none" && proxy.is_none() {
            obj.insert("replace_existing".into(), Value::Bool(true));
        }
    }

    if approve {
        let spec = if proxy.is_some() {
            &mut body["earner"]
        } else {
            &mut body
        };
        let target = deploy_target(
            slug,
            text(&spec["image"]),
            spec["command"].as_str(),
            spec["env"].as_object(),
            spec["volumes"].as_object(),
        );
        spec["approval"] = json!(sign_for_worker_for(
            &state.store,
            worker_id,
            ACTION_CUSTOM_IMAGE,
            &target,
            locale,
        )?);
    }
    let route = if checked { endpoint } else { "deploy" };
    let timeout = if proxy.is_some() {
        Duration::from_secs(180)
    } else {
        direct_deploy_timeout(slug, spec["settle_seconds"].as_u64())
    };
    let response = proxy_to_worker(
        &state.store,
        state.fleet_key.as_ref(),
        worker_id,
        Method::POST,
        &format!("{base}/{route}"),
        None,
        Some(&body),
        None,
        locale,
        timeout,
    )
    .await;
    match proxy {
        Some(p) => response.map_err(|e| p.mask(e)),
        None => response,
    }
}

/// Port of `app/main.py:api_deploy` (`POST /api/deploy/{slug}`, lines 5576-6278).
async fn api_deploy(
    Extension(ClientIp(ip)): Extension<ClientIp>,
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    RawQuery(raw_query): RawQuery,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    bytes: Bytes,
) -> Response {
    let mut errs = Vec::new();
    let worker_id = parse_opt_query_int(raw_query.as_deref(), "worker_id", false, &mut errs);
    let parsed = match crate::worker_routes::collect_422(
        crate::worker_routes::model(&headers, &bytes, true, crate::worker_routes::DEPLOY_FIELDS),
        &mut errs,
    ) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    if !errs.is_empty() {
        return crate::s6a_support::validation(errs);
    }
    let body = match serde_json::from_value::<DeployRequest>(parsed.expect("validated deploy body"))
    {
        Ok(req) => req,
        Err(_) => return crate::pycompat::internal_server_error(),
    };
    let q = DeployQuery { worker_id };
    crate::detached::spawn(async move {
        let _claim = state.claim(&slug).await;
        deploy_locked(
            Extension(ClientIp(ip)),
            State(state),
            Path(slug),
            q,
            headers,
            principal,
            Json(body),
        )
        .await
    })
    .await
    .unwrap_or_else(|_| crate::pycompat::internal_server_error())
}

async fn deploy_locked(
    Extension(ClientIp(ip)): Extension<ClientIp>,
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    q: DeployQuery,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    Json(body): Json<DeployRequest>,
) -> Response {
    let locale = resolve_locale(&headers);
    if let Err(e) = crate::worker_proxy::validate_slug(&slug, locale) {
        return e.into_response();
    }
    let cat = load_catalog();

    let custom = cat
        .get(&slug)
        .is_none()
        .then(|| deployment::custom(&state.store, &slug, true, true))
        .flatten();
    let Some(data) = cat.get(&slug).map(|s| s.data()).or(custom.as_ref()) else {
        return ApiError::new(
            StatusCode::NOT_FOUND,
            tr(locale, "api.service_not_found", json!({"slug":slug})),
        )
        .into_response();
    };
    if custom.is_some() {
        if body.image.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            return ApiError::new(
                StatusCode::BAD_REQUEST,
                tr(
                    locale,
                    "api.change_image_editing_custom_service",
                    Value::Null,
                ),
            )
            .into_response();
        }
        if body.env.values().any(|s| !s.trim().is_empty()) {
            return ApiError::new(
                StatusCode::BAD_REQUEST,
                tr(
                    locale,
                    "api.edit_custom_service_change_variables",
                    Value::Null,
                ),
            )
            .into_response();
        }
    }
    let status = text(&data["status"]);
    if is_undeployable(Some(status)) {
        let code = if status == "broken" {
            StatusCode::CONFLICT
        } else {
            StatusCode::GONE
        };
        return ApiError::new(
            code,
            tr(
                locale,
                "api.service_no_longer_available_deployment",
                json!({"slug":slug,"status":status}),
            ),
        )
        .into_response();
    }

    let worker_id = match resolve_worker_id_for(&state.store, q.worker_id, locale) {
        Ok(id) => id,
        Err(e) => return e.into_response(),
    };
    let docker_conf = data.get("docker").cloned().unwrap_or_else(|| json!({}));
    let Some(default_image) = docker_conf
        .get("image")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                locale,
                "api.service_has_no_docker_image",
                json!({"slug": slug}),
            ),
        )
        .into_response();
    };

    let worker = load_worker(&state.store, worker_id);
    let recorded = match copies::record(&state, worker_id, &slug, data) {
        Ok(spec) => spec,
        Err(e) => return e.into_response(),
    };
    let recorded_env: HashMap<String, String> = recorded
        .as_ref()
        .filter(|_| custom.is_none())
        .and_then(|r| r.get("env"))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default();

    let hn = body
        .hostname
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| deployment::device_hostname(worker.as_ref(), worker_id));

    let mut env: BTreeMap<String, String> = BTreeMap::new();
    if let Some(vars) = docker_conf.get("env").and_then(Value::as_array) {
        for var in vars {
            if let Some(key) = var.get("key").and_then(Value::as_str) {
                let def = var
                    .get("default")
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                env.insert(key.to_owned(), def);
            }
        }
    }
    for (k, v) in &recorded_env {
        if !v.trim().is_empty() {
            env.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in &body.env {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            env.insert(k.clone(), trimmed.to_owned());
        }
    }
    for v in env.values_mut() {
        if v.contains("{hostname}") {
            *v = v.replace("{hostname}", &hn);
        }
    }

    if let Some(refusal) = worker.as_ref().and_then(|w| w.starting_refusal(locale)) {
        return refusal.into_response();
    }
    let worker_features = worker
        .as_ref()
        .map(WorkerRecord::features)
        .unwrap_or_default();
    let is_desktop = worker.as_ref().is_some_and(WorkerRecord::is_desktop);
    if is_desktop
        && custom.is_none()
        && let Some(sk) = wallet::seed_key(data)
    {
        let confirmed = body
            .wallet_seed
            .as_ref()
            .filter(|c| c.mode == "import")
            .and_then(|c| c.phrase.as_deref())
            .map(wallet::normalize)
            .unwrap_or_default();
        let (removed, retained) =
            match wallet::forget_env_value(&state.store, &slug, worker_id, sk, Some(&confirmed)) {
                Ok(pair) => pair,
                Err(_) => return internal("failed to clear saved wallet phrase").into_response(),
            };
        return wallet::desktop_refusal_error(Some(data), locale, removed, retained)
            .into_response();
    }
    let (seed_key, wallet_wanted) = match wallet::decide(
        data,
        custom.is_some(),
        body.wallet_seed.as_ref(),
        is_desktop,
        &worker_features,
        &body.env,
        &recorded_env,
        locale,
    ) {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };
    if wallet_wanted.is_some()
        && let Some(ref sk) = seed_key
    {
        env.remove(sk);
    }

    // Validate required env vars
    let mut missing = Vec::new();
    if let Some(vars) = docker_conf.get("env").and_then(Value::as_array) {
        for var in vars {
            if var.get("required").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let Some(key) = var.get("key").and_then(Value::as_str) else {
                continue;
            };
            if wallet_wanted.is_some() && seed_key.as_deref() == Some(key) {
                continue;
            }
            let has_val = env.get(key).is_some_and(|v| !v.trim().is_empty());
            if !has_val {
                missing.push(
                    var.get("label")
                        .and_then(Value::as_str)
                        .unwrap_or(key)
                        .to_owned(),
                );
            }
        }
    }
    if !missing.is_empty() {
        return ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(
                locale,
                "api.missing_required_fields",
                json!({"missing":missing.join(", ")}),
            ),
        )
        .into_response();
    }

    // Custom image validation
    let custom_image = match body.image.as_deref() {
        None => recorded
            .as_ref()
            .filter(|_| custom.is_none())
            .and_then(|r| r.get("custom_image"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        Some(raw) => {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && (trimmed.len() > 256 || !image_ref_re().is_match(trimmed)) {
                return ApiError::new(
                    StatusCode::BAD_REQUEST,
                    tr(locale, "api.image_not_valid_image_reference", Value::Null),
                )
                .into_response();
            }
            trimmed.to_owned()
        }
    };

    if let Some(r) = body.route
        && r < 0
    {
        return ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(locale, "api.route_proxy_id_0_worker", Value::Null),
        )
        .into_response();
    }

    let instances = body
        .instances
        .or_else(|| {
            recorded
                .as_ref()
                .and_then(|r| r.get("instances"))
                .and_then(Value::as_i64)
        })
        .unwrap_or(1);
    if let Err(e) = validate_instance(instances, locale) {
        return e.into_response();
    }
    let route = match routed::check(
        &state.store,
        worker.as_ref(),
        data,
        &body,
        recorded.as_ref(),
        instances,
        locale,
    ) {
        Ok(r) => r,
        Err(e) => return e.into_response(),
    };
    if body.only_if_running && (is_desktop || route.is_some()) {
        return only_if_running_unsupported().into_response();
    }
    let device_renames = deployment::device_renames(
        &slug,
        rows(&docker_conf["env"]),
        body.hostname.as_deref().filter(|s| !s.trim().is_empty()),
        |k| body.env.get(k).map(String::as_str),
        worker.as_ref().map(|w| w.client_id.as_str()),
        worker.as_ref().map(|w| w.containers_raw.as_str()),
        worker_id,
        recorded.as_ref(),
    );
    if body.replace_existing && body.expected_containers.is_none() {
        let mut keys = confirm::target_keys(route.as_ref().map(|r| r.proxy.id), instances);
        if !device_renames.is_empty() && body.rename_devices {
            match copies::rebuild_target_keys(
                &state.store,
                worker_id,
                &slug,
                route.as_ref().map(|r| r.proxy.id),
            ) {
                Ok(extra) => keys.extend(extra),
                Err(e) => return e.into_response(),
            }
        }
        if let Err(e) =
            confirm::confirm_deploy_targets(&state, worker_id, &slug, &keys, locale).await
        {
            return e.into_response();
        }
    }
    let copies_involved = body.instances.is_some()
        || recorded
            .as_ref()
            .and_then(|r| r.get("instances"))
            .and_then(Value::as_i64)
            .is_some_and(|n| n > 0)
        || scaling_limit(data, locale).0 == 1;
    let running_copies = scale::worker_running_copies(
        &state.store,
        worker.as_ref(),
        worker_id,
        &slug,
        copies_involved,
    );
    if instances > 1 {
        if worker.as_ref().is_some_and(WorkerRecord::is_desktop) {
            return ApiError::new(
                StatusCode::CONFLICT,
                tr(locale, "api.cashpilot_desktop_runs_one_copy", Value::Null),
            )
            .into_response();
        }
        let (limit, why) = scaling_limit(data, locale);
        if instances > limit {
            return ApiError::new(StatusCode::BAD_REQUEST, why).into_response();
        }
        let features = worker
            .as_ref()
            .map(WorkerRecord::features)
            .unwrap_or_default();
        if !features.iter().any(|s| s == "instances")
            || volume_per_copy(data) && !features.iter().any(|s| s == "copy_volumes")
        {
            return ApiError::new(
                StatusCode::CONFLICT,
                tr(locale, "api.worker_too_old_run_service", Value::Null),
            )
            .into_response();
        }
    }
    if let Some(grant) = crate::compose::gpu_grant(data) {
        if !custom_image.is_empty() {
            return ApiError::new(
                StatusCode::BAD_REQUEST,
                tr(
                    locale,
                    "api.uses_gpu_runs_only_catalog",
                    json!({"slug":slug}),
                ),
            )
            .into_response();
        }
        if !worker
            .as_ref()
            .is_some_and(|w| w.system_info["gpu_grants"][&slug] == grant)
        {
            return ApiError::new(
                StatusCode::CONFLICT,
                tr(
                    locale,
                    "api.worker_did_not_report_catalog",
                    json!({"name":data["name"].as_str().unwrap_or(&slug)}),
                ),
            )
            .into_response();
        }
    }

    // Ports
    let mut ports = Map::new();
    if let Some(port_list) = docker_conf.get("ports").and_then(Value::as_array) {
        for p in port_list {
            if let Some(s) = p.as_str() {
                match parse_port_mapping(s) {
                    Ok((k, v)) => {
                        ports.insert(k, v);
                    }
                    Err(e) => {
                        return ApiError::new(
                            StatusCode::BAD_REQUEST,
                            tr(
                                locale,
                                "api.invalid_catalog_port",
                                json!({"slug": slug, "exc": e}),
                            ),
                        )
                        .into_response();
                    }
                }
            }
        }
    }

    // Volumes
    let mut volumes = Map::new();
    if let Some(vol_list) = docker_conf.get("volumes").and_then(Value::as_array) {
        for v in vol_list {
            if let Some(raw) = v.as_str()
                && raw.contains(':')
            {
                let parts: Vec<&str> = raw.split(':').collect();
                let host_path = var_placeholder_re()
                    .replace_all(parts[0], |caps: &regex::Captures<'_>| {
                        env.get(&caps[1])
                            .cloned()
                            .unwrap_or_else(|| caps[0].to_owned())
                    })
                    .into_owned();
                let container_path = parts[1];
                let mode = parts.get(2).copied().unwrap_or("rw");
                volumes.insert(host_path, json!({ "bind": container_path, "mode": mode }));
            }
        }
    }

    // Image resolution for worker architecture
    let effective_image = if !custom_image.is_empty() {
        custom_image.as_str()
    } else {
        cashpilot_catalog::image_override(&docker_conf, worker.as_ref().and_then(|w| w.arch()))
            .unwrap_or(default_image)
    };

    // Build command
    let command = docker_conf
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .and_then(|cmd| merge::filled_catalog_command(cmd, &env).ok());

    let env_map: Map<String, Value> = env
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();

    let mut devices = rows(&docker_conf["devices"]).to_vec();
    if docker_conf["serial_devices"] == true
        && let Some(dev) = env.get("SERIAL_DEVICE").filter(|s| !s.is_empty())
    {
        devices.push(json!(format!("{dev}:{dev}:rw")));
    }
    let moved_mounts: std::collections::BTreeSet<_> = rows(&docker_conf["volumes"])
        .iter()
        .filter_map(|m| {
            let (source, rest) = m.as_str()?.split_once(':')?;
            var_placeholder_re()
                .captures_iter(source)
                .any(|cap| {
                    body.env.get(&cap[1]).is_some_and(|v| {
                        !v.trim().is_empty()
                            && !rows(&docker_conf["env"])
                                .iter()
                                .any(|var| var["key"] == cap[1] && var["default"] == v.trim())
                    })
                })
                .then(|| rest.split(':').next().unwrap_or_default())
        })
        .collect();
    let mut spec = json!({
        "image": effective_image,
        "env": Value::Object(env_map.clone()),
        "hostname": body.hostname,
        "ports": Value::Object(ports),
        "volumes": Value::Object(volumes.clone()),
        "network_mode": docker_conf.get("network_mode").filter(|v| !v.is_null() && v.as_str() != Some("")).cloned().unwrap_or(Value::Null),
        "cap_add": docker_conf.get("cap_add").cloned().unwrap_or(Value::Null),
        "devices": (!devices.is_empty()).then_some(devices),
        "privileged": docker_conf.get("privileged").and_then(Value::as_bool).unwrap_or(false),
    });
    if let Some(ref cmd) = command {
        spec["command"] = Value::String(cmd.clone());
    }
    if let Some(res) = docker_conf.get("resources")
        && !res.is_null()
    {
        spec["resources"] = res.clone();
    }

    let mut divergence = Vec::new();
    if let Some(rec) = recorded.as_ref().filter(|_| custom.is_none()) {
        let (merged, div) = merge::apply_recorded(&spec, rec, data, &docker_conf, &body.env, &env);
        spec = merged;
        divergence = div;
    }
    if !device_renames.is_empty()
        && let Some(env_obj) = spec.get_mut("env").and_then(Value::as_object_mut)
    {
        for r in &device_renames {
            let chosen = if body.rename_devices { &r.new } else { &r.old };
            env_obj.insert(r.key.clone(), Value::String(chosen.clone()));
        }
    }
    let merged_env: BTreeMap<String, String> = spec
        .get("env")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    if let Err(e) = deployment::validate_vars(&docker_conf, &merged_env, locale) {
        return e.into_response();
    }
    if let Some(raw_cmd) = docker_conf
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        match merge::filled_catalog_command(raw_cmd, &merged_env) {
            Ok(cmd) => spec["command"] = Value::String(cmd),
            Err(_) => {
                return ApiError::new(
                    StatusCode::BAD_REQUEST,
                    tr(
                        locale,
                        "api.invalid_value",
                        json!({"invalid": tr(locale, "app.custom.command", Value::Null)}),
                    ),
                )
                .into_response();
            }
        }
    }
    if docker_conf["fence_gated"] == true {
        match merge::apply_fence_gated(
            &spec,
            &docker_conf,
            &worker_features,
            &slug,
            &custom_image,
            &mut divergence,
            locale,
        ) {
            Ok(fg) => spec = fg,
            Err(e) => return e.into_response(),
        }
    }
    if let Some(rec) = recorded.as_ref().filter(|_| custom.is_none())
        && rec.as_object().is_some_and(|m| m.contains_key("command"))
    {
        let rec_env: BTreeMap<String, String> = rec
            .get("env")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let raw_cmd = docker_conf
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Ok(expected_cmd) = merge::filled_catalog_command(raw_cmd, &rec_env)
            && !merge::same_docker_command(
                rec.get("command").and_then(Value::as_str),
                Some(&expected_cmd),
            )
        {
            divergence.push(
                "command: using the catalog's current command; this service last ran a different one"
                    .to_owned(),
            );
        }
    }
    if wallet_wanted.is_some()
        && let Some(ref sk) = seed_key
        && let Some(env_obj) = spec.get_mut("env").and_then(Value::as_object_mut)
    {
        env_obj.remove(sk);
    }
    if custom.is_some() {
        spec["labels"] = json!({"cashpilot.custom":"true"})
    }
    let actor = principal.as_ref().map(|Extension(p)| p);
    let session = actor.is_some_and(|p| p.method == AuthMethod::Session && p.uid > 0);
    if !body.allow_shared_identity
        && let Err(e) =
            deployment::shared(&state.store, data, &slug, worker_id, &spec["env"], locale)
    {
        return e.into_response();
    }
    let carries_id = !custom_image.is_empty()
        && !recorded
            .as_ref()
            .is_some_and(|r| r["custom_image"] == custom_image)
        && !deployment::identifiers(data, &spec["env"], true).is_empty();
    let step_up = body.step_up_password.as_deref().unwrap_or("");
    let confirmation = deployment::Confirmation {
        state: &state,
        actor,
        slug: &slug,
        svc: data,
        password: step_up,
        ip: &ip,
        lang: locale,
    };
    let approve = match confirmation.check(&custom_image, carries_id).await {
        Ok(b) => b,
        Err(e) => return e.into_response(),
    };
    let runtime_worker = worker.as_ref();
    let runtime_choice = if let Some(w) = runtime_worker {
        match runtime::choice(
            &state.store,
            w,
            &slug,
            data,
            route.is_some(),
            text(&spec["network_mode"]),
            locale,
        ) {
            Ok(choice) => choice,
            Err(e) => return e.into_response(),
        }
    } else {
        None
    };
    let expected_map = body.expected_containers.unwrap_or_default();
    let expected_json = json!(expected_map);
    let rename_copies = !device_renames.is_empty() && body.rename_devices;
    spec["moved_mounts"] = json!(moved_mounts);
    if let Some(route) = route {
        let key = format!("p{}", route.proxy.id);
        let expected = expected_map.get(&key).map(String::as_str).unwrap_or("none");
        if !custom_image.is_empty() {
            spec["custom_image"] = json!(custom_image)
        }
        return match routed::deploy(
            &state,
            route,
            worker_id,
            &slug,
            data,
            spec,
            expected,
            &expected_json,
            rename_copies,
            locale,
            approve,
            divergence,
            session,
        )
        .await
        {
            Ok(v) => Json(v).into_response(),
            Err(e) => {
                deployment::refusal(&state.store, actor, &slug, worker_id, &e);
                e.into_response()
            }
        };
    }
    let mut left_routes: Vec<i64> = Vec::new();
    if let Some(pid) = recorded.as_ref().and_then(route_of_spec) {
        match confirmation.leave(worker_id, &[pid]).await {
            Ok(token) => {
                spec["route_approval"] = json!(token);
                left_routes.push(pid);
            }
            Err(e) => return e.into_response(),
        }
    }
    let expected_1 = expected_map.get("1").map(String::as_str).unwrap_or("none");
    let hold = match Hold::reserve(&state.store, &slug, worker_id, 1, &spec["env"], locale) {
        Ok(h) => h,
        Err(mut e) => {
            say_route_left(&state.store, &mut e, data, &slug, &left_routes, locale);
            return e.into_response();
        }
    };
    if let Some(update) = &body.update {
        spec["settle_seconds"] = json!(120);
        spec["expect_image"] = json!(update.image);
    }
    if body.only_if_running {
        spec["only_if_running"] = json!(true);
    }
    if let Some(choice) = &runtime_choice {
        spec["runtime_choice"] = json!(choice)
    }
    if let Some(ref wanted) = wallet_wanted {
        spec["wallet_seed"] = wanted.clone();
    }
    let _deploy_lock =
        match crate::deployment_forget::acquire_deploy_lock_waiting(&slug, Some(worker_id)).await {
            Ok(g) => g,
            Err(_) => return internal("deploy lock poisoned").into_response(),
        };
    let mut deploy_spec = if is_desktop {
        let mut d = Map::new();
        if let Some(img) = spec.get("image") {
            d.insert("image".into(), img.clone());
        }
        if let Some(e) = spec.get("env") {
            d.insert("env".into(), e.clone());
        }
        if let Some(inst) = spec.get("instance") {
            d.insert("instance".into(), inst.clone());
        }
        Value::Object(d)
    } else {
        spec.clone()
    };
    let mut answer = send_worker_deploy_locked(
        &state,
        worker_id,
        &slug,
        &deploy_spec,
        expected_1,
        locale,
        None,
        approve,
    )
    .await;
    // A route this server has no record of (a lost record, a worker that joined again): the
    // worker remembers it. Same confirmation as above, then the same deploy once more.
    if !is_desktop
        && left_routes.is_empty()
        && let Err(e) = &answer
        && e.error_code() == Some("route_locked")
    {
        let pids = worker
            .as_ref()
            .map(|w| routed::reported(w, &slug))
            .unwrap_or_default();
        match confirmation.leave(worker_id, &pids).await {
            Ok(token) => {
                deploy_spec["route_approval"] = json!(token);
                left_routes = pids;
            }
            Err(e) => {
                let _ = hold.finish(false);
                return e.into_response();
            }
        }
        answer = send_worker_deploy_locked(
            &state,
            worker_id,
            &slug,
            &deploy_spec,
            expected_1,
            locale,
            None,
            approve,
        )
        .await;
    }
    let result = match answer {
        Ok(v) => v,
        Err(mut e) => {
            if e.is_malformed_worker_json()
                && let Some(update) = &body.update
            {
                update
                    .malformed
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            if !e.outcome_unknown {
                let _ = hold.finish(false);
            }
            say_route_left(&state.store, &mut e, data, &slug, &left_routes, locale);
            if !e.is_malformed_worker_json() {
                deployment::refusal(&state.store, actor, &slug, worker_id, &e);
            }
            return e.into_response();
        }
    };
    let container_id = result
        .get("container_id")
        .and_then(Value::as_str)
        .unwrap_or("remote")
        .to_owned();

    if let Some(update) = &body.update {
        *update.answer.lock().unwrap() = Some(result.clone());
        if let Some(o) = spec.as_object_mut() {
            o.remove("settle_seconds");
            o.remove("expect_image");
        }
    }
    if let Some(w) = runtime_worker {
        runtime::remember(&state.store, w, &slug, runtime_choice.as_deref())
    }
    let mut stored_spec = spec.clone();
    if let Some(obj) = stored_spec.as_object_mut() {
        obj.remove("runtime_choice");
        obj.remove("wallet_seed");
        obj.remove("approval");
        obj.remove("route_approval");
        obj.remove("moved_mounts");
        obj.remove("only_if_running");
        if custom_image.is_empty() {
            obj.insert("image".into(), json!(default_image));
        }
        if !custom_image.is_empty() {
            obj.insert("custom_image".into(), Value::String(custom_image));
        }
        if instances > 1 {
            obj.insert("instances".into(), json!(instances));
        }
        if wallet_wanted.is_some() {
            let addr = result
                .get("wallet")
                .and_then(|w| w.get("address"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    recorded
                        .as_ref()
                        .and_then(|r| r.get("wallet_address"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                });
            if let Some(a) = addr {
                obj.insert("wallet_address".into(), Value::String(a.to_owned()));
            }
        }
    }

    if let Err(e) = save_records(
        &state.store,
        &slug,
        worker_id,
        &container_id,
        &stored_spec,
        rename_copies,
    )
    .and_then(|_| hold.finish(true))
    {
        return e.into_response();
    }
    if wallet_wanted.is_some()
        && let Some(ref sk) = seed_key
        && let Err(err) = wallet::forget_env_value(&state.store, &slug, worker_id, sk, None)
    {
        return internal(err).into_response();
    }
    // Only now: saving the records reads the reports to find whose a legacy wallet is.
    let direct = report::Which::Direct;
    let image = text(&deploy_spec["image"]);
    report::deployed(&state.store, worker_id, &slug, direct(1), image, &result);
    record_health_event_best_effort(
        &state.store,
        &slug,
        "start",
        &format!("deployed to worker {worker_id}"),
        worker_id,
        1,
    );

    // Extra instances 2..=instances
    for n in 2..=instances {
        let mut copy_spec = merge::instance_spec(&spec, n, &docker_conf);
        if instances > 1 {
            copy_spec["instances"] = json!(instances);
        }
        let exp_n = expected_map
            .get(&n.to_string())
            .map(String::as_str)
            .unwrap_or("none");
        let held = match Hold::reserve(&state.store, &slug, worker_id, n, &copy_spec["env"], locale)
        {
            Ok(h) => h,
            Err(_) => return deployment::ids_not_recorded(locale, &n.to_string()).into_response(),
        };
        record_health_event_best_effort(
            &state.store,
            &slug,
            "start",
            &format!("deployed to worker {worker_id}"),
            worker_id,
            n,
        );
        let answer = match send_worker_deploy_locked(
            &state, worker_id, &slug, &copy_spec, exp_n, locale, None, approve,
        )
        .await
        {
            Ok(v) => v,
            Err(e) => {
                if !e.outcome_unknown {
                    let _ = held.finish(false);
                }
                return e.into_response();
            }
        };
        let image = text(&copy_spec["image"]);
        report::deployed(&state.store, worker_id, &slug, direct(n), image, &answer);
        if let Err(e) = held.finish(true) {
            return e.into_response();
        }
    }
    let (stayed_volumes, deleted_copies) = match scale::remove_extra_copies(
        &state,
        worker_id,
        &slug,
        &running_copies,
        instances,
        locale,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    if let Err(err) = state.store.with_connection(|c| -> rusqlite::Result<()> {
        use rusqlite::OptionalExtension as _;
        let prior_enc: Option<String> = c
            .query_row(
                "SELECT prior_spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
                rusqlite::params![slug, worker_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let prior = prior_enc
            .as_deref()
            .filter(|s| !s.is_empty())
            .and_then(|enc| state.store.fernet().decrypt_value(enc).ok())
            .and_then(|plain: String| serde_json::from_str::<Value>(&plain).ok())
            .filter(Value::is_object);
        let above: std::collections::BTreeSet<i64> = prior
            .as_ref()
            .map(|p| {
                scale::spec_copies(p)
                    .into_iter()
                    .filter(|&n| n > instances && !deleted_copies.contains(&n))
                    .collect()
            })
            .unwrap_or_default();
        let can_clear = if above.is_empty() {
            true
        } else {
            let mut stmt = c.prepare(
                "SELECT DISTINCT instance FROM device_identities WHERE slug = ?1 AND worker_id = ?2 AND kind = 'env' AND status = 'active'",
            )?;
            let have: std::collections::HashSet<String> = stmt
                .query_map(rusqlite::params![slug, worker_id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            above.iter().all(|n| have.contains(&n.to_string()))
        };
        if can_clear {
            c.execute(
                "UPDATE deployment_specs SET prior_spec_encrypted = NULL WHERE slug = ?1 AND worker_id = ?2",
                rusqlite::params![slug, worker_id],
            )?;
        }
        Ok(())
    }) {
        eprintln!("Could not forget the prior spec of {slug} on worker {worker_id}: {err}");
    }
    drop(_deploy_lock);
    if rename_copies {
        divergence.extend(
            copies::refresh_proxied_copies(
                &state,
                &slug,
                worker_id,
                locale,
                data,
                &stored_spec,
                &expected_json,
                approve,
            )
            .await,
        );
    }
    crate::metrics_bridge::record_container_lifecycle(&state.store, "deploy", &slug);
    spawn_collection(&state.scheduler);
    let mut response = json!({
        "status": "deployed",
        "container_id": container_id,
    });
    copies::add_device_step(
        &state,
        &slug,
        data,
        &stored_spec["env"],
        session,
        &mut response,
    )
    .await;
    if let Some(kept) = result.get("kept_mounts").and_then(Value::as_array) {
        for k in kept.iter().filter_map(Value::as_object) {
            divergence.push(format!(
                "mounts: {} stays on {}, where the running container keeps it, instead of {}",
                k.get("target").and_then(Value::as_str).unwrap_or(""),
                k.get("kept").and_then(Value::as_str).unwrap_or(""),
                k.get("requested").and_then(Value::as_str).unwrap_or(""),
            ));
        }
    }
    if !stayed_volumes.is_empty() {
        response["failed_volumes"] = json!(stayed_volumes);
        divergence.push(format!(
            "volumes: Docker kept {} of the copies removed; delete it by hand",
            stayed_volumes.join(", ")
        ));
    }
    if let Some(wallet) = result.get("wallet").and_then(Value::as_object) {
        let mut w_out = Map::new();
        for k in ["created", "address", "phrase"] {
            if let Some(v) = wallet.get(k)
                && !v.is_null()
            {
                w_out.insert(k.to_owned(), v.clone());
            }
        }
        if !w_out.is_empty() {
            response["wallet"] = Value::Object(w_out);
        }
    }
    if !divergence.is_empty() {
        response["kept_from_previous_deployment"] = json!(divergence);
    }

    (StatusCode::OK, Json(response)).into_response()
}

// ---------------------------------------------------------------------------
// POST /api/workers/{worker_id}/command (`app/main.py:17349-17460`)
// ---------------------------------------------------------------------------

struct WorkerCommandBody {
    command: String,
    slug: String,
    spec: Value,
    step_up_password: Option<String>,
    allow_shared_identity: bool,
}

#[allow(clippy::too_many_arguments)]
async fn api_worker_command(
    ip: Extension<ClientIp>,
    state: State<ActionState>,
    Path(raw_worker_id): Path<String>,
    deferred: Option<Extension<GuardDeferred>>,
    fleet: Option<Extension<cashpilot_server_jobs::FleetHealthState>>,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    bytes: Bytes,
) -> Response {
    let mut errs = Vec::new();
    let worker_id = match crate::s6a_support::parse_query_int_checked(&raw_worker_id) {
        crate::s6a_support::QueryInt::InRange(id) => Some(id),
        crate::s6a_support::QueryInt::Overflow => {
            errs.push(crate::s6a_support::issue(
                json!(["path", "worker_id"]),
                "int_parsing_size",
                "Unable to parse input string as an integer, exceeded maximum size",
                None,
            ));
            None
        }
        crate::s6a_support::QueryInt::Invalid(kind, msg) => {
            errs.push(crate::s6a_support::issue(
                json!(["path", "worker_id"]),
                kind,
                msg,
                None,
            ));
            None
        }
    };
    let parsed = match crate::worker_routes::collect_422(
        crate::worker_routes::model(
            &headers,
            &bytes,
            true,
            &[
                crate::worker_routes::Field::RequiredString("command"),
                crate::worker_routes::Field::NonNullString("slug"),
                crate::worker_routes::Field::Object("spec"),
                crate::worker_routes::Field::Bool("allow_shared_identity"),
                crate::worker_routes::Field::String("step_up_password"),
            ],
        ),
        &mut errs,
    ) {
        Ok(v) => v,
        Err(err) => return err.into_response(),
    };
    if !errs.is_empty() {
        return crate::s6a_support::validation(errs);
    }
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let worker_id = worker_id.expect("validated worker_id");
    let parsed = parsed.expect("validated body");
    let body = WorkerCommandBody {
        command: parsed["command"].as_str().unwrap_or_default().to_owned(),
        slug: parsed
            .get("slug")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        spec: parsed.get("spec").cloned().unwrap_or_else(|| json!({})),
        step_up_password: parsed
            .get("step_up_password")
            .and_then(Value::as_str)
            .map(str::to_owned),
        allow_shared_identity: parsed
            .get("allow_shared_identity")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    let spec_env_errs = if body.command == "deploy" {
        crate::worker_routes::spec_env_errors(&bytes)
    } else {
        Vec::new()
    };
    crate::detached::spawn(api_worker_command_inner(
        ip,
        state,
        fleet,
        worker_id,
        headers,
        principal,
        Json(body),
        spec_env_errs,
    ))
    .await
    .unwrap_or_else(|_| crate::pycompat::internal_server_error())
}

fn is_valid_worker_service_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

#[allow(clippy::too_many_arguments)]
async fn api_worker_command_inner(
    Extension(ClientIp(ip)): Extension<ClientIp>,
    State(state): State<ActionState>,
    fleet: Option<Extension<cashpilot_server_jobs::FleetHealthState>>,
    worker_id: i64,
    headers: HeaderMap,
    principal: Option<Extension<Principal>>,
    Json(body): Json<WorkerCommandBody>,
    spec_env_errs: Vec<Value>,
) -> Response {
    let locale = resolve_locale(&headers);
    let cmd = body.command.as_str();
    let role = principal.as_ref().map(|Extension(p)| p.role);
    if cmd == "deploy" {
        if role != Some(Role::Owner) {
            return ApiError::new(
                StatusCode::FORBIDDEN,
                tr(locale, "api.owner_access_required", Value::Null),
            )
            .into_response();
        }
    } else if !matches!(role, Some(Role::Owner | Role::Writer)) {
        return ApiError::new(
            StatusCode::FORBIDDEN,
            tr(locale, "api.insufficient_permissions", Value::Null),
        )
        .into_response();
    }
    if cmd == "deploy" && !spec_env_errs.is_empty() {
        return crate::s6a_support::validation(spec_env_errs);
    }
    if !matches!(cmd, "deploy" | "stop" | "restart" | "start" | "remove") {
        return ApiError::new(
            StatusCode::BAD_REQUEST,
            tr(locale, "api.unknown_command", json!({"command": cmd})),
        )
        .into_response();
    }
    if !is_valid_worker_service_name(&body.slug) {
        return ApiError::new(StatusCode::BAD_REQUEST, "Invalid service slug").into_response();
    }
    if cmd == "deploy" {
        let cat = load_catalog();
        if let Some(svc) = cat.get(&body.slug)
            && is_undeployable(Some(svc.status()))
        {
            let code = if svc.status() == "broken" {
                StatusCode::CONFLICT
            } else {
                StatusCode::GONE
            };
            return ApiError::new(
                code,
                tr(
                    locale,
                    "api.service_no_longer_available_deployment_3",
                    json!({"slug":body.slug,"deploy_status":svc.status()}),
                ),
            )
            .into_response();
        }
        // This route also takes slugs that nothing defines. Only a custom service that was
        // deleted while this command waited for its turn is refused.
        let defined = || deployment::try_custom(&state.store, &body.slug, false, true);
        let before = match defined() {
            Ok(v) => v.is_some(),
            Err(e) => return e.into_response(),
        };
        let _claim = state.claim(&body.slug).await;
        if before {
            match defined() {
                Ok(Some(_)) => {}
                Ok(None) => {
                    return ApiError::new(
                        StatusCode::NOT_FOUND,
                        tr(locale, "api.service_not_found", json!({"slug":body.slug})),
                    )
                    .into_response();
                }
                Err(e) => return e.into_response(),
            }
        }
        let mut clean_spec = body.spec.clone();
        let expected = clean_spec
            .get("expected_container")
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_owned();
        if let Some(obj) = clean_spec.as_object_mut() {
            if obj.contains_key("settle_seconds") || obj.contains_key("expect_image") {
                return ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "settle_seconds and expect_image are set by the image updater only.",
                )
                .into_response();
            }
            if obj.contains_key("only_if_running") {
                return ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "only_if_running is set by the deploy route only.",
                )
                .into_response();
            }
            obj.remove("approval");
            obj.remove("route_approval");
            obj.remove("route");
        }
        let actor = principal.as_ref().map(|Extension(p)| p);
        let slug = &body.slug;
        let env = &clean_spec["env"];
        let worker = load_worker(&state.store, worker_id);
        if let Some(svc) = cat.get(slug).map(|s| s.data())
            && env.is_object()
        {
            if !body.allow_shared_identity
                && let Err(e) = deployment::shared(&state.store, svc, slug, worker_id, env, locale)
            {
                return e.into_response();
            }
            let image = text(&clean_spec["image"]);
            if !image.is_empty()
                && image != svc["docker"]["image"]
                && !deployment::identifiers(svc, env, true).is_empty()
                && !get_recorded_spec(&state.store, slug, worker_id)
                    .is_some_and(|r| r["image"] == image)
            {
                let step_up = body.step_up_password.as_deref().unwrap_or("");
                let confirmation = deployment::Confirmation {
                    state: &state,
                    actor,
                    slug,
                    svc,
                    password: step_up,
                    ip: &ip,
                    lang: locale,
                };
                if let Err(e) = confirmation.check(image, true).await {
                    return e.into_response();
                }
            }
        }
        let empty_svc = json!({});
        let cmd_svc = cat.get(slug).map(|s| s.data()).unwrap_or(&empty_svc);
        let (record_runtime, cmd_runtime_choice) = match runtime::apply_for_spec(
            &state.store,
            worker.as_ref(),
            slug,
            cmd_svc,
            &mut clean_spec,
            locale,
        ) {
            Ok(v) => v,
            Err(e) => return e.into_response(),
        };
        let copy = clean_spec["instance"].as_i64().unwrap_or(1).max(1);
        let hold = match Hold::reserve(
            &state.store,
            slug,
            worker_id,
            copy,
            &clean_spec["env"],
            locale,
        ) {
            Ok(h) => h,
            Err(e) => return e.into_response(),
        };
        let _deploy_lock = match crate::deployment_forget::acquire_deploy_lock_waiting(
            slug,
            Some(worker_id),
        )
        .await
        {
            Ok(g) => g,
            Err(_) => return internal("deploy lock poisoned").into_response(),
        };
        let result = match send_worker_deploy_locked(
            &state,
            worker_id,
            slug,
            &clean_spec,
            &expected,
            locale,
            None,
            false,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                if !e.outcome_unknown {
                    let _ = hold.finish(false);
                }
                if !e.is_malformed_worker_json() {
                    deployment::refusal(&state.store, actor, slug, worker_id, &e);
                }
                return e.into_response();
            }
        };
        if let Some(obj) = clean_spec.as_object_mut() {
            for k in [
                "replace_existing",
                "expected_container",
                "wallet_seed",
                "runtime_choice",
            ] {
                obj.remove(k);
            }
            if worker
                .as_ref()
                .is_some_and(|w| w.features().iter().any(|f| f == "wallet_seed_file"))
                && let Some(svc) = cat.get(slug)
                && let Some(vars) = obj.get_mut("env").and_then(Value::as_object_mut)
            {
                for var in rows(&svc.data()["docker"]["env"]) {
                    if var["seed_file"].is_object() {
                        vars.remove(text(&var["key"]));
                    }
                }
            }
        }
        if record_runtime && let Some(ref w) = worker {
            runtime::remember(&state.store, w, slug, cmd_runtime_choice.as_deref());
        }
        let id = result["container_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("remote");
        if let Err(e) = save_deployment_records(&state.store, slug, worker_id, id, &clean_spec)
            .and_then(|_| hold.finish(true))
        {
            return e.into_response();
        }
        let image = text(&clean_spec["image"]);
        let which = report::Which::Direct(copy);
        report::deployed(&state.store, worker_id, slug, which, image, &result);
        record_health_event_best_effort(
            &state.store,
            slug,
            "start",
            &format!("deployed to worker {worker_id}"),
            worker_id,
            copy,
        );
        crate::metrics_bridge::record_container_lifecycle(&state.store, "deploy", slug);
        spawn_collection(&state.scheduler);
        return Json(result).into_response();
    }

    if matches!(cmd, "start" | "stop" | "restart") {
        return run_lifecycle_command_validated(
            &state,
            fleet.as_ref().map(|Extension(f)| f),
            &body.slug,
            cmd,
            Some(worker_id),
            1,
            locale,
        )
        .await;
    }

    if cmd == "remove" {
        let q = RemoveQuery {
            worker_id: Some(worker_id),
            delete_volumes: false,
            allow_delete_critical: false,
            only_if_restore_unfinished: false,
            critical_set: None,
        };
        return svc_remove_validated(
            &ip,
            &state,
            &body.slug,
            q,
            Bytes::new(),
            &headers,
            principal.as_ref().map(|Extension(p)| p),
        )
        .await;
    }

    ApiError::new(
        StatusCode::BAD_REQUEST,
        tr(locale, "api.unknown_command", json!({"command": cmd})),
    )
    .into_response()
}

async fn import_deploy(
    ip: Extension<ClientIp>,
    state: State<ActionState>,
    slug: Path<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    actor: Option<Extension<Principal>>,
    bytes: Bytes,
) -> Response {
    crate::detached::spawn(import_deploy_inner(
        ip, state, slug, uri, headers, actor, bytes,
    ))
    .await
    .unwrap_or_else(|_| crate::pycompat::internal_server_error())
}

async fn import_deploy_inner(
    ip: Extension<ClientIp>,
    State(state): State<ActionState>,
    Path(slug): Path<String>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    actor: Option<Extension<Principal>>,
    bytes: Bytes,
) -> Response {
    use crate::worker_routes::Field;
    let mut errs = Vec::new();
    let worker_id =
        match crate::worker_routes::collect_422(crate::worker_routes::query_id(&uri), &mut errs) {
            Ok(v) => v,
            Err(e) => return e.into_response(),
        };
    let body = match crate::worker_routes::collect_422(
        crate::worker_routes::model(
            &headers,
            &bytes,
            false,
            &[
                Field::StringMap("expected_containers"),
                Field::Bool("allow_shared_identity"),
                Field::String("step_up_password"),
            ],
        ),
        &mut errs,
    ) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    if !errs.is_empty() {
        return crate::s6a_support::validation(errs);
    }
    let worker_id = worker_id.expect("validated worker_id");
    let body = body.expect("validated body");
    let allow = body["allow_shared_identity"].as_bool().unwrap_or(false);
    let draft = state
        .store
        .with_connection(|c| {
            c.query_row(
                "SELECT env_encrypted FROM import_drafts WHERE slug=?",
                [&slug],
                |r| r.get::<_, String>(0),
            )
        })
        .ok()
        .and_then(|v| state.store.fernet().decrypt_value(&v).ok())
        .and_then(|s| serde_json::from_str(&s).ok());
    let Some(env) = draft else {
        return ApiError::new(
            StatusCode::NOT_FOUND,
            tr(
                resolve_locale(&headers),
                "api.nothing_imported_service",
                Value::Null,
            ),
        )
        .into_response();
    };
    let request = DeployRequest {
        env,
        allow_shared_identity: allow,
        step_up_password: body["step_up_password"].as_str().map(str::to_owned),
        expected_containers: serde_json::from_value(body["expected_containers"].clone()).ok(),
        ..Default::default()
    };
    crate::detached::spawn(async move {
        let _claim = state.claim(&slug).await;
        deploy_locked(
            ip,
            State(state),
            Path(slug),
            DeployQuery { worker_id },
            headers,
            actor,
            Json(request),
        )
        .await
    })
    .await
    .unwrap_or_else(|_| crate::pycompat::internal_server_error())
}

#[cfg(test)]
mod catalog_pattern_tests {
    use super::*;

    #[test]
    fn a_deploy_takes_the_station_password_of_onocoy_on_one_line_only() {
        let service = load_catalog().get("onocoy").unwrap();
        let accepted = |value: &str| {
            let env = BTreeMap::from([("ONOCOY_PASSWORD".to_owned(), value.to_owned())]);
            deployment::validate_vars(&service.data()["docker"], &env, "en").is_ok()
        };
        assert!(accepted(r"x|y.z*w&v\u[t]s$"));
        for (n, value) in ["first\nsecond", "first\rsecond", "one\n"]
            .into_iter()
            .enumerate()
        {
            assert!(!accepted(value), "case {n}");
        }
    }
}

#[cfg(test)]
mod scaling_limit_tests {
    use super::*;

    #[test]
    fn scaling_limit_checks_device_link_id_env() {
        let svc = json!({
            "slug": "earnapp",
            "name": "EarnApp",
            "device_link": {"id_env": "EARNAPP_UUID"},
            "docker": {"env": [{"key": "EARNAPP_UUID", "label": "Device UUID"}]}
        });
        let (limit, reason) = scaling_limit(&svc, "en");
        assert_eq!(limit, 1, "device_link.id_env must cap scaling_limit at 1");
        assert!(
            reason.contains("Device UUID"),
            "reason should name env label, got: {reason}"
        );
    }
}
