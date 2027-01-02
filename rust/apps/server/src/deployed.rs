//! Production `GET /api/services/deployed` (`app/main.py:4698-5029`) and
//! `POST /api/services/{slug}/drift/ignore` (`app/main.py:4641-4663`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use axum::{
    Json,
    extract::{Extension, Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use cashpilot_catalog::Service;
use cashpilot_deployment_api::drift::{
    catalog_fingerprint, container_drift, drift_warnings_enabled, is_cashpilot_deployed,
    move_advice,
};
use cashpilot_i18n::Catalog as Messages;
use cashpilot_notification_store::Store as NotificationStore;
use cashpilot_reading_health::HealthCounts;
use cashpilot_server_auth::{Principal, Role};
use cashpilot_store_server::ServerStore;
use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde_json::{Map, Value, json};

use crate::{
    collector_routes::catalog_device_masks,
    eligibility::{
        Eligibility, PlacementSpec, WorkerRecord, compute_eligibility, is_android, is_desktop,
        load_workers, missing_deployments, parse_json_array, parse_json_object, py_truthy,
        routed_entries, sqlite_time,
    },
    live_routes::{LiveState, load_catalog, resolve_locale},
    store_bridge::COLLECTOR_ARGS,
};

const FENCE_NETWORK: &str = "cashpilot-isolated";
const ACCOUNT_DISABLED: &str = "account_disabled";

fn message_tables() -> &'static HashMap<&'static str, Value> {
    static TABLES: OnceLock<HashMap<&'static str, Value>> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut out = HashMap::new();
        for &locale in cashpilot_catalog::LOCALES {
            if let Some(raw) = cashpilot_bundled_assets::locale_json(locale)
                && let Ok(val) = serde_json::from_slice::<Value>(raw)
            {
                out.insert(locale, val);
            }
        }
        out
    })
}

pub(crate) fn messages_for(locale: &'static str) -> Messages<'static> {
    let tables = message_tables();
    let en = tables.get("en").unwrap_or(&Value::Null);
    let active = tables.get(locale).unwrap_or(&Value::Null);
    Messages::web(locale, en, active)
}

/// Port of `app/layers_ui.py:90-101` (`kind`).
fn layers_kind(runtime: Option<&str>, report: Option<&Value>) -> Option<&'static str> {
    let runtime = runtime.filter(|s| !s.is_empty())?;
    if let Some(runtimes) = report
        .and_then(Value::as_object)
        .and_then(|r| r.get("runtimes"))
        .and_then(Value::as_array)
    {
        for fact in runtimes.iter().filter_map(Value::as_object) {
            if fact.get("name").and_then(Value::as_str) == Some(runtime) {
                return if py_truthy(fact.get("gvisor")) {
                    Some("gvisor")
                } else {
                    Some("runc")
                };
            }
        }
    }
    if runtime.starts_with("runsc") {
        Some("gvisor")
    } else {
        Some("runc")
    }
}

/// Port of `app/layers_ui.py:208-228` (`fence`).
fn layers_fence(container: &Map<String, Value>, info: &Map<String, Value>) -> Option<bool> {
    let network = container.get("network").and_then(Value::as_str)?;
    let iso = info.get("isolation").and_then(Value::as_object);
    let mode = iso.and_then(|i| i.get("mode")).and_then(Value::as_str)?;
    if network == FENCE_NETWORK {
        if mode != "on" {
            return Some(false);
        }
        let state = iso
            .and_then(|i| i.get("fence"))
            .and_then(Value::as_object)
            .and_then(|f| f.get("state"))
            .and_then(Value::as_str);
        return match state {
            Some("applied") => Some(true),
            None | Some("n/a") => None,
            Some(_) => Some(false),
        };
    }
    let op_net = iso.and_then(|i| i.get("network")).and_then(Value::as_str);
    Some(mode == "operator" && op_net == Some(network))
}

/// Port of `app/main.py:15746-15756` (`_android_app_status`).
fn android_app_status(running: Option<&Value>) -> &'static str {
    match running {
        None | Some(Value::Null) => "unknown",
        Some(v) if py_truthy(Some(v)) => "running",
        Some(_) => "stopped",
    }
}

/// Port of `app/custom_services.py:59-69` (`split_image`).
fn split_image(mut reference: &str) -> (&str, &str, &str) {
    let mut digest = "";
    if let Some((before, after)) = reference.split_once('@') {
        reference = before;
        digest = after;
    }
    let last_colon = reference.rfind(':');
    let last_slash = reference.rfind('/');
    let (repo, tag) = match (last_colon, last_slash) {
        (Some(c), Some(s)) if c > s => (&reference[..c], &reference[c + 1..]),
        (Some(c), None) => (&reference[..c], &reference[c + 1..]),
        _ => (reference, ""),
    };
    (repo, tag, digest)
}

/// Port of `app/main.py:4552-4571` (`_image_outdated`).
fn image_outdated(deployed: &str, catalog_image: &str) -> bool {
    if deployed.is_empty() || catalog_image.is_empty() || deployed.starts_with("sha256:") {
        return false;
    }
    let (d_repo, _, d_digest) = split_image(deployed);
    let (c_repo, _, c_digest) = split_image(catalog_image);
    if d_repo != c_repo {
        return true;
    }
    !c_digest.is_empty() && !d_digest.is_empty() && c_digest != d_digest
}

/// Whether the container runs an older build of the image it should run. That is an update to
/// offer, which `image_outdated` does, and no fault of the container. A `fence_gated` service
/// holds more rights, so there only an image that an earlier release pinned counts as older.
fn only_older_image(docker: &Value, deployed: &str, wanted: &str) -> bool {
    let known = docker["fence_gated"] != true
        || docker["earlier_images"]
            .as_array()
            .is_some_and(|earlier| earlier.iter().any(|image| image == deployed));
    known && image_outdated(deployed, wanted) && split_image(deployed).0 == split_image(wanted).0
}

/// Port of `app/main.py:4574-4587` (`_docker_hub_short`).
fn docker_hub_short(reference: &str) -> &str {
    for prefix in [
        "docker.io/library/",
        "index.docker.io/library/",
        "registry-1.docker.io/library/",
        "docker.io/",
        "index.docker.io/",
        "registry-1.docker.io/",
        "library/",
    ] {
        if let Some(stripped) = reference.strip_prefix(prefix) {
            return stripped;
        }
    }
    reference
}

/// Port of `app/main.py:4590-4609` (`_custom_image_outdated`).
fn custom_image_outdated(deployed: &str, wanted: &str) -> bool {
    let deployed = docker_hub_short(deployed);
    let wanted = docker_hub_short(wanted);
    if deployed.is_empty() || wanted.is_empty() || deployed.starts_with("sha256:") {
        return false;
    }
    let (d_repo, d_tag, d_digest) = split_image(deployed);
    let (w_repo, w_tag, w_digest) = split_image(wanted);
    if d_repo != w_repo || d_digest.is_empty() != w_digest.is_empty() {
        return true;
    }
    if !w_digest.is_empty() {
        return d_digest != w_digest;
    }
    let d_eff = if d_tag.is_empty() { "latest" } else { d_tag };
    let w_eff = if w_tag.is_empty() { "latest" } else { w_tag };
    d_eff != w_eff
}

/// Port of `app/main.py:4515-4531` (`_collector_needs_setup`).
/// Only an empty or absent value is unset.
fn collector_needs_setup(
    slug: &str,
    config: &BTreeMap<String, String>,
    cat: &cashpilot_catalog::Catalog,
) -> bool {
    let Some((_, args)) = COLLECTOR_ARGS.iter().find(|(s, _)| *s == slug) else {
        return false;
    };
    if cat.is_discontinued(slug) {
        return false;
    }
    for &arg in *args {
        if arg.starts_with('?') {
            continue;
        }
        let key = format!("{slug}_{arg}");
        if config
            .get(&key)
            .map(String::as_str)
            .unwrap_or("")
            .is_empty()
        {
            return true;
        }
    }
    false
}

/// Port of `app/main.py:4612-4631` (`_apply_service_meta`).
fn apply_service_meta(
    entry: &mut Map<String, Value>,
    svc: Option<&Service>,
    in_use: &Eligibility,
    catalog: &cashpilot_catalog::Catalog,
) {
    let Some(svc) = svc else {
        return;
    };
    let data = svc.data();
    if let Some(cashout) = data.get("cashout").and_then(Value::as_object)
        && !cashout.is_empty()
    {
        entry.insert("cashout".to_owned(), Value::Object(cashout.clone()));
    }
    if let Some(referral) = data.get("referral").and_then(Value::as_object)
        && !referral.is_empty()
    {
        let signup_url = referral
            .get("signup_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let code = referral.get("code").and_then(Value::as_str).unwrap_or("");
        entry.insert(
            "referral_url".to_owned(),
            Value::String(signup_url.to_owned()),
        );
        entry.insert(
            "referral".to_owned(),
            json!({ "code": code, "signup_url": signup_url }),
        );
    }
    let slug = entry
        .get("slug")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let in_use_val = match in_use.state(&slug) {
        Some(b) => Value::Bool(b),
        None => Value::Null,
    };
    entry.insert("in_use".to_owned(), in_use_val);
    entry.insert(
        "website".to_owned(),
        Value::String(
            data.get("website")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        ),
    );
    let support_url = if in_use.link_shown(&slug, catalog) {
        data.get("support_url")
            .and_then(Value::as_str)
            .unwrap_or("")
    } else {
        ""
    };
    entry.insert(
        "support_url".to_owned(),
        Value::String(support_url.to_owned()),
    );
}

#[derive(Clone, Debug)]
struct ParsedInstance {
    slug: String,
    name: String,
    status: String,
    image: String,
    cpu_percent: Option<f64>,
    memory_mb: Option<f64>,
    category: String,
    deployed_by: String,
    instance: i64,
    fatal: Option<String>,
    fatal_at: Option<String>,
    finished_at: Option<String>,
    held: Value,
    shape: Option<Value>,
    route: Option<Value>,
    arch: Option<String>,
    layers: Option<Value>,
    isolation_mode: Option<String>,
    node: String,
    worker_id: i64,
    has_docker: bool,
    can_command: bool,
    desktop_report_only: bool,
    is_android: bool,
    net_tx_24h: Option<Value>,
    net_rx_24h: Option<Value>,
}

fn parse_worker_containers(workers: &[WorkerRecord], locale: &'static str) -> Vec<ParsedInstance> {
    let mut result = Vec::new();
    for w in workers {
        if w.status != "online" {
            continue;
        }
        let (sys_info, _) = parse_json_object(&w.system_info_raw);
        let worker_has_docker = py_truthy(sys_info.get("docker_available"));
        let android = is_android(&sys_info);
        let desktop = is_desktop(&sys_info);
        let worker_can_command = if desktop {
            !w.url.is_empty()
        } else {
            worker_has_docker
        };
        let desktop_report_only = desktop && !worker_can_command;
        let worker_name = if w.name.is_empty() {
            "worker".to_owned()
        } else {
            w.name.clone()
        };
        let arch = sys_info
            .get("arch")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let isolation_mode = sys_info
            .get("isolation")
            .and_then(Value::as_object)
            .and_then(|iso| iso.get("mode"))
            .and_then(Value::as_str)
            .map(str::to_owned);

        if !android {
            let (containers, _) = parse_json_array(&w.containers_raw);
            for item in containers {
                let Some(c) = item.as_object() else {
                    continue;
                };
                let Some(slug) = c
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let cpu_percent = match c.get("cpu_percent") {
                    None => Some(0.0),
                    Some(Value::Null) => None,
                    Some(v) => v.as_f64(),
                };
                let memory_mb = match c.get("memory_mb") {
                    None => Some(0.0),
                    Some(Value::Null) => None,
                    Some(v) => v.as_f64(),
                };
                let deployed_by = c
                    .get("deployed_by")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| worker_name.clone());
                let instance = c
                    .get("instance")
                    .and_then(Value::as_i64)
                    .filter(|&n| n != 0)
                    .unwrap_or(1);
                let layers = json!({
                    "fence": layers_fence(c, &sys_info),
                    "runtime": layers_kind(
                        c.get("runtime").and_then(Value::as_str),
                        sys_info.get("layers"),
                    ),
                });
                result.push(ParsedInstance {
                    slug: slug.to_owned(),
                    name: c
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(slug)
                        .to_owned(),
                    status: c
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_owned(),
                    image: c
                        .get("image")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    cpu_percent,
                    memory_mb,
                    category: String::new(),
                    deployed_by,
                    instance,
                    fatal: c.get("fatal").and_then(Value::as_str).map(str::to_owned),
                    fatal_at: c.get("fatal_at").and_then(Value::as_str).map(str::to_owned),
                    finished_at: c
                        .get("finished_at")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    held: cashpilot_server_jobs::notify::reword_reason_value(
                        c.get("held"),
                        c.get("held_reason"),
                        locale,
                    ),
                    shape: c.get("shape").cloned(),
                    route: None,
                    arch: arch.clone(),
                    layers: Some(layers),
                    isolation_mode: isolation_mode.clone(),
                    node: worker_name.clone(),
                    worker_id: w.id,
                    has_docker: worker_has_docker,
                    can_command: worker_can_command,
                    desktop_report_only,
                    is_android: false,
                    net_tx_24h: None,
                    net_rx_24h: None,
                });
            }

            for e in routed_entries(&sys_info) {
                let Some(rslug) = e
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                let status = e
                    .get("status")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown");
                if status == "missing" {
                    continue;
                }
                let name = e
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(rslug);
                result.push(ParsedInstance {
                    slug: rslug.to_owned(),
                    name: name.to_owned(),
                    status: status.to_owned(),
                    image: e
                        .get("image")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    cpu_percent: e.get("cpu_percent").and_then(Value::as_f64),
                    memory_mb: e.get("memory_mb").and_then(Value::as_f64),
                    category: String::new(),
                    deployed_by: worker_name.clone(),
                    instance: 1,
                    fatal: None,
                    fatal_at: None,
                    finished_at: None,
                    held: Value::Null,
                    shape: None,
                    route: Some(json!({
                        "proxy_id": e.get("proxy_id").cloned().unwrap_or(Value::Null),
                        "exit_ip": e.get("exit_ip").cloned().unwrap_or(Value::Null),
                        "exit_country": e.get("exit_country").cloned().unwrap_or(Value::Null),
                        "tunnel_status": e.get("tunnel_status").cloned().unwrap_or(Value::Null),
                        "held": e.get("held").cloned().unwrap_or(Value::Null),
                    })),
                    arch: arch.clone(),
                    layers: None,
                    isolation_mode: None,
                    node: worker_name.clone(),
                    worker_id: w.id,
                    has_docker: worker_has_docker,
                    can_command: worker_can_command,
                    desktop_report_only,
                    is_android: false,
                    net_tx_24h: None,
                    net_rx_24h: None,
                });
            }
        } else {
            let (apps, _) = parse_json_array(&w.apps_raw);
            for item in apps {
                let Some(a) = item.as_object() else {
                    continue;
                };
                let Some(slug) = a
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                else {
                    continue;
                };
                result.push(ParsedInstance {
                    slug: slug.to_owned(),
                    name: slug.to_owned(),
                    status: android_app_status(a.get("running")).to_owned(),
                    image: String::new(),
                    cpu_percent: Some(0.0),
                    memory_mb: Some(0.0),
                    category: String::new(),
                    deployed_by: worker_name.clone(),
                    instance: 1,
                    fatal: None,
                    fatal_at: None,
                    finished_at: None,
                    held: Value::Null,
                    shape: None,
                    route: None,
                    arch: None,
                    layers: None,
                    isolation_mode: None,
                    node: worker_name.clone(),
                    worker_id: w.id,
                    has_docker: false,
                    can_command: false,
                    desktop_report_only: false,
                    is_android: true,
                    net_tx_24h: Some(a.get("net_tx_24h").cloned().unwrap_or_else(|| json!(0))),
                    net_rx_24h: Some(a.get("net_rx_24h").cloned().unwrap_or_else(|| json!(0))),
                });
            }
        }
    }
    result
}

fn parse_docker_time(raw: Option<&str>) -> Option<DateTime<Utc>> {
    let s = raw?;
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| sqlite_time(Some(s)))
}

/// Whether the user stopped this copy: the record of their Stop is the last thing the server
/// did to it (the bell's own rule), and the container is known not to have ended again after
/// that Stop, as one started another way that then crashed would. Without a known end time
/// (a copy behind a proxy) the answer is no: a listed stop is better than a hidden crash.
/// A worker's guard leaves no record.
fn stopped_by_user(store: &ServerStore, inst: &ParsedInstance) -> bool {
    if inst.is_android
        || inst.deployed_by == "external"
        || !matches!(inst.status.as_str(), "exited" | "stopped")
    {
        return false;
    }
    let Ok(Some((event, at))) =
        store.get_last_lifecycle_event(&inst.slug, Some(inst.worker_id), inst.instance)
    else {
        return false;
    };
    // A minute, for clocks of two boxes that do not agree.
    event == "stop"
        && match (
            parse_docker_time(inst.finished_at.as_deref()),
            sqlite_time(Some(&at)),
        ) {
            (Some(ended), Some(stopped)) => ended <= stopped + chrono::TimeDelta::minutes(1),
            _ => false,
        }
}

fn status_priority(status: &str) -> u8 {
    match status {
        "running" => 0,
        "restarting" => 1,
        "exited" | "stopped" => 2,
        "created" => 3,
        "dead" => 4,
        "unknown" => 5,
        _ => 9,
    }
}

struct HealthSummary {
    score: f64,
    uptime_pct: Option<f64>,
    restarts: u64,
    crashes: u64,
}

fn load_health_scores_7d(
    store: &ServerStore,
    now: DateTime<Utc>,
) -> BTreeMap<String, HealthSummary> {
    let mut map = BTreeMap::new();
    let result = store.with_connection(|conn| -> rusqlite::Result<()> {
        let mut stmt = conn.prepare(
            "SELECT slug, SUM(event = 'restart'), SUM(event = 'crash'), SUM(event = 'stop'), \
             SUM(event = 'check_ok'), SUM(event IN ('check_ok', 'check_down')) \
             FROM health_events \
             WHERE created_at >= datetime(?1, 'unixepoch', '-7 days') \
             GROUP BY slug ORDER BY slug",
        )?;
        let rows = stmt.query_map(params![now.timestamp()], |row| {
            let slug: String = row.get(0)?;
            let counts = HealthCounts {
                restarts: row.get(1)?,
                crashes: row.get(2)?,
                stops: row.get(3)?,
                uptime_checks: row.get(4)?,
                total_checks: row.get(5)?,
            };
            Ok((
                slug,
                HealthSummary {
                    score: counts.score(),
                    uptime_pct: counts.uptime_pct(),
                    restarts: counts.restarts,
                    crashes: counts.crashes,
                },
            ))
        })?;
        for row in rows {
            let (slug, summary) = row?;
            map.insert(slug, summary);
        }
        Ok(())
    });
    if result.is_err() {
        eprintln!("Could not load deployment health scores");
        return BTreeMap::new();
    }
    map
}

fn load_deployment_spec(store: &ServerStore, slug: &str, worker_id: i64) -> Option<Value> {
    let raw: Option<String> = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT spec_encrypted FROM deployment_specs WHERE slug = ?1 AND worker_id = ?2",
                params![slug, worker_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
        })
        .unwrap_or_else(|_| {
            eprintln!("Could not load deployment spec");
            None
        })
        .flatten();
    let blob = raw.filter(|s| !s.is_empty())?;
    let plain = store.fernet().decrypt_value(&blob).ok()?;
    let val: Value = serde_json::from_str(&plain).ok()?;
    val.is_object().then_some(val)
}

fn load_custom_images(store: &ServerStore, slug: &str) -> BTreeMap<i64, String> {
    let mut map = BTreeMap::new();
    let rows: Vec<(i64, String)> = store
        .with_connection(|conn| -> rusqlite::Result<Vec<(i64, String)>> {
            let mut stmt = conn.prepare(
                "SELECT worker_id, COALESCE(spec_encrypted, '') \
                 FROM deployment_specs WHERE slug = ?1",
            )?;
            let iter = stmt.query_map([slug], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for row in iter {
                out.push(row?);
            }
            Ok(out)
        })
        .unwrap_or_else(|_| {
            eprintln!("Could not load custom images");
            Vec::new()
        });
    for (wid, blob) in rows {
        if blob.is_empty() {
            continue;
        }
        if let Ok(plain) = store.fernet().decrypt_value(&blob)
            && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&plain)
            && let Some(custom) = obj
                .get("custom_image")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            map.insert(wid, custom.to_owned());
        }
    }
    map
}

fn load_custom_services(store: &ServerStore) -> BTreeMap<String, Map<String, Value>> {
    let mut map = BTreeMap::new();
    let rows: Vec<(String, String)> = store
        .with_connection(|conn| -> rusqlite::Result<Vec<(String, String)>> {
            let mut stmt = conn.prepare(
                "SELECT slug, COALESCE(definition_encrypted, '') \
                 FROM custom_services ORDER BY slug",
            )?;
            let iter = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for row in iter {
                out.push(row?);
            }
            Ok(out)
        })
        .unwrap_or_else(|_| {
            eprintln!("Could not load custom services");
            Vec::new()
        });
    for (slug, blob) in rows {
        if blob.is_empty() {
            continue;
        }
        if let Ok(plain) = store.fernet().decrypt_value(&blob)
            && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&plain)
        {
            map.insert(slug, obj);
        }
    }
    map
}

/// Port of `app/main.py:4698-5029` (`GET /api/services/deployed`).
/// Mounted behind `AccessClass::Reader` (`_require_reader`).
pub(crate) async fn get_services_deployed(
    State(state): State<LiveState>,
    Extension(principal): Extension<Principal>,
    fleet: Option<Extension<cashpilot_server_jobs::FleetHealthState>>,
    headers: HeaderMap,
) -> Response {
    let show_route = principal.role != Role::Reader;
    let now = state.fixed_now.unwrap_or_else(Utc::now);
    let locale = resolve_locale(&headers);
    let cat = load_catalog();
    let masks = catalog_device_masks();

    let workers = match load_workers(&state.store) {
        Ok(w) => w,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let statuses: Vec<ParsedInstance> = parse_worker_containers(&workers, locale)
        .into_iter()
        .filter(|s| s.status != "missing")
        .collect();

    // Active alerts restored from the `alerts` table (same as 3.x `_collector_alerts`).
    let bell = state
        .store
        .with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, masks)?;
            ns.bell(false, now, 0, 60)
        })
        .inspect_err(|_| eprintln!("Could not restore deployment alerts"))
        .ok();

    let mut alert_slugs: BTreeSet<String> = BTreeSet::new();
    let mut notice_map: BTreeMap<String, String> = BTreeMap::new();
    let mut account_disabled: BTreeSet<String> = BTreeSet::new();
    if let Some(b) = &bell {
        for a in &b.alerts {
            match a.kind.as_str() {
                "collector" => {
                    alert_slugs.insert(a.platform.clone());
                }
                "notice" => {
                    notice_map.insert(a.platform.clone(), a.error.clone());
                }
                "account_disabled" => {
                    account_disabled.insert(a.platform.clone());
                }
                _ => {}
            }
        }
    }

    // Evaluate container-reported `fatal == "account_disabled"` evidence against `_balance_read_at:{slug}`.
    for s in &statuses {
        if s.deployed_by == "external"
            || s.is_android
            || matches!(s.status.as_str(), "missing" | "unknown")
        {
            continue;
        }
        if s.fatal.as_deref() == Some(ACCOUNT_DISABLED) {
            let refused_at = parse_docker_time(s.fatal_at.as_deref());
            let read_at = state
                .store
                .get_config(&format!("_balance_read_at:{}", s.slug))
                .unwrap_or_else(|_| {
                    eprintln!("Could not read balance timestamp");
                    None
                })
                .as_deref()
                .and_then(|raw| parse_docker_time(Some(raw)));
            let active = match (refused_at, read_at) {
                (Some(at), Some(read)) => at > read,
                _ => true,
            };
            if active {
                account_disabled.insert(s.slug.clone());
            }
        }
    }

    let deployments = match state.store.list_deployments() {
        Ok(d) => d,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let present_slugs: BTreeSet<String> = statuses.iter().map(|s| s.slug.clone()).collect();
    let live_rates = state.rates.snapshot();
    let Ok(balances) = crate::store_bridge::current_balances(
        &state.store,
        cat,
        Some(&live_rates),
        &now.date_naive().to_string(),
    ) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let in_use = compute_eligibility(
        &state.store,
        cat,
        Some(&workers),
        Some(&deployments),
        Some(&present_slugs),
        &balances,
    );

    // Latest earnings per platform
    let mut balance_map: BTreeMap<String, f64> = BTreeMap::new();
    let mut currency_map: BTreeMap<String, String> = BTreeMap::new();
    for row in balances {
        balance_map.insert(row.platform.clone(), row.balance);
        currency_map.insert(row.platform, row.currency);
    }

    let health_map = load_health_scores_7d(&state.store, now);
    let config = state.store.get_all_config().unwrap_or_else(|err| {
        eprintln!("Could not load config for collector-setup check: {err}");
        BTreeMap::new()
    });

    // Aggregate by slug preserving first-seen order (matches Python dict insertion order).
    struct Agg {
        instances: Vec<ParsedInstance>,
        total_cpu: f64,
        total_mem: f64,
        measured: usize,
        unknown_stats: usize,
        best_status: String,
        image: String,
    }
    let mut slug_order: Vec<String> = Vec::new();
    let mut slug_agg: HashMap<String, Agg> = HashMap::new();
    for s in statuses {
        let slug = s.slug.clone();
        if !slug_agg.contains_key(&slug) {
            slug_order.push(slug.clone());
            slug_agg.insert(
                slug.clone(),
                Agg {
                    instances: Vec::new(),
                    total_cpu: 0.0,
                    total_mem: 0.0,
                    measured: 0,
                    unknown_stats: 0,
                    best_status: s.status.clone(),
                    image: s.image.clone(),
                },
            );
        }
        let agg = slug_agg.get_mut(&slug).unwrap();
        match (s.cpu_percent, s.memory_mb) {
            (Some(cpu), Some(mem)) => {
                agg.total_cpu += cpu;
                agg.total_mem += mem;
                agg.measured += 1;
            }
            _ => {
                agg.unknown_stats += 1;
            }
        }
        if status_priority(&s.status) < status_priority(&agg.best_status) {
            agg.best_status = s.status.clone();
        }
        agg.instances.push(s);
    }

    let mut missing_slugs = BTreeSet::new();
    let needs_missing_check = deployments
        .iter()
        .any(|d| d.status != "external" && !slug_agg.contains_key(&d.slug));
    if needs_missing_check {
        match state
            .store
            .with_connection(|conn| -> rusqlite::Result<Vec<PlacementSpec>> {
                let mut stmt = conn.prepare(
                    "SELECT slug, worker_id, deployed_at \
                     FROM deployment_specs ORDER BY slug, worker_id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok(PlacementSpec {
                        slug: r.get(0)?,
                        worker_id: r.get(1)?,
                        deployed_at: r.get(2)?,
                    })
                })?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            }) {
            Ok(placement_specs) => {
                missing_slugs = missing_deployments(&deployments, &placement_specs, &workers, now);
            }
            Err(err) => {
                eprintln!("Could not load deployment specs: {err}");
            }
        }
    }

    let has_custom = slug_order
        .iter()
        .chain(missing_slugs.iter())
        .any(|s| s.starts_with("custom-"));
    let customs = if has_custom {
        load_custom_services(&state.store)
    } else {
        BTreeMap::new()
    };

    let drift_on = drift_warnings_enabled();
    let drift_ignored = if drift_on {
        state
            .store
            .get_drift_ignored()
            .inspect_err(|_| eprintln!("Could not load ignored drift warnings"))
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    let mut specs_cache: HashMap<(String, i64), Option<Value>> = HashMap::new();

    let mut result: Vec<Value> = Vec::new();
    for slug in &slug_order {
        let agg = &slug_agg[slug];
        let svc = cat.get(slug);
        let health = health_map.get(slug);
        let custom_images = if svc.is_some() {
            load_custom_images(&state.store, slug)
        } else {
            BTreeMap::new()
        };

        let mut instance_details: Vec<Map<String, Value>> = Vec::new();
        for inst in &agg.instances {
            let mut detail = Map::new();
            detail.insert("node".to_owned(), json!(inst.node));
            detail.insert("worker_id".to_owned(), json!(inst.worker_id));
            detail.insert("status".to_owned(), json!(inst.status));
            detail.insert(
                "cpu".to_owned(),
                match inst.cpu_percent {
                    Some(c) => json!(format!("{c:.2}")),
                    None => Value::Null,
                },
            );
            detail.insert(
                "memory".to_owned(),
                match inst.memory_mb {
                    Some(m) => json!(format!("{m:.1} MB")),
                    None => Value::Null,
                },
            );
            detail.insert("container_name".to_owned(), json!(inst.name));
            detail.insert("has_docker".to_owned(), json!(inst.has_docker));
            detail.insert("can_command".to_owned(), json!(inst.can_command));
            detail.insert(
                "desktop_report_only".to_owned(),
                json!(inst.desktop_report_only),
            );
            detail.insert("is_android".to_owned(), json!(inst.is_android));
            detail.insert(
                "unmanaged".to_owned(),
                json!(inst.deployed_by == "external"),
            );
            detail.insert("instance".to_owned(), json!(inst.instance));
            detail.insert(
                "custom_image".to_owned(),
                match custom_images.get(&inst.worker_id) {
                    Some(img) => json!(img),
                    None => Value::Null,
                },
            );
            let hints = fleet
                .as_ref()
                .map(|Extension(f)| f.windowed_hints_for(slug, inst.worker_id, inst.instance))
                .unwrap_or_default();
            detail.insert("hints".to_owned(), json!(hints));
            detail.insert("fatal".to_owned(), json!(inst.fatal));
            detail.insert("held".to_owned(), inst.held.clone());
            if stopped_by_user(&state.store, inst) {
                detail.insert("stopped_by_user".to_owned(), json!(true));
            }
            detail.insert(
                "layers".to_owned(),
                if inst.deployed_by == "external" {
                    Value::Null
                } else {
                    inst.layers.clone().unwrap_or(Value::Null)
                },
            );

            if show_route && let Some(route) = &inst.route {
                detail.insert("route".to_owned(), route.clone());
            }

            if drift_on
                && !cat.is_discontinued(slug)
                && let Some(svc_data) = svc.map(Service::data)
                && let Some(shape) = inst.shape.as_ref().filter(|v| v.is_object())
                && is_cashpilot_deployed(Some(&inst.deployed_by))
            {
                let svc_fp = catalog_fingerprint(svc_data);
                let ignore_key = format!("{slug}|{}", inst.worker_id);
                if drift_ignored.get(&ignore_key).map(String::as_str) != Some(svc_fp.as_str()) {
                    let cache_key = (slug.clone(), inst.worker_id);
                    let recorded = specs_cache
                        .entry(cache_key)
                        .or_insert_with(|| load_deployment_spec(&state.store, slug, inst.worker_id))
                        .clone();
                    let custom_image = custom_images.get(&inst.worker_id).map(String::as_str);
                    let wanted_image = custom_image
                        .or_else(|| svc_data.pointer("/docker/image").and_then(Value::as_str));
                    let mut compared = shape.clone();
                    if let Some(wanted) = wanted_image
                        && let Some(deployed) = shape["image"].as_str()
                        && only_older_image(&svc_data["docker"], deployed, wanted)
                        && let Some(fields) = compared.as_object_mut()
                    {
                        fields.remove("image");
                    }
                    let found = container_drift(
                        svc_data,
                        &compared,
                        recorded.as_ref(),
                        custom_image,
                        inst.arch.as_deref(),
                    );
                    if !found.is_empty() {
                        let m = messages_for(locale);
                        let mv = move_advice(
                            svc_data,
                            shape,
                            recorded.as_ref(),
                            inst.isolation_mode.as_deref(),
                            &m,
                        );
                        detail.insert("drift".to_owned(), json!(found));
                        detail.insert("drift_has_record".to_owned(), json!(recorded.is_some()));
                        if let Ok(Some(advice)) = mv {
                            detail.insert("drift_move".to_owned(), advice);
                        }
                    }
                }
            }

            if inst.is_android {
                detail.insert(
                    "net_tx_24h".to_owned(),
                    inst.net_tx_24h.clone().unwrap_or_else(|| json!(0)),
                );
                detail.insert(
                    "net_rx_24h".to_owned(),
                    inst.net_rx_24h.clone().unwrap_or_else(|| json!(0)),
                );
            }
            instance_details.push(detail);
        }

        instance_details.sort_by(|a, b| {
            let na = a.get("node").and_then(Value::as_str).unwrap_or("");
            let nb = b.get("node").and_then(Value::as_str).unwrap_or("");
            let pa = u8::from(na != "local");
            let pb = u8::from(nb != "local");
            pa.cmp(&pb).then_with(|| na.cmp(nb))
        });

        let all_external =
            !agg.instances.is_empty() && agg.instances.iter().all(|i| i.deployed_by == "external");
        let category = agg
            .instances
            .first()
            .filter(|i| !i.category.is_empty())
            .map(|i| i.category.as_str())
            .or_else(|| {
                svc.and_then(|s| s.data().get("category"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("");

        let mut entry = Map::new();
        entry.insert("slug".to_owned(), json!(slug));
        entry.insert(
            "name".to_owned(),
            json!(
                svc.and_then(|s| s.data().get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(slug)
            ),
        );
        entry.insert("container_status".to_owned(), json!(agg.best_status));
        entry.insert("unmanaged".to_owned(), json!(all_external));
        entry.insert("balance".to_owned(), json!(balance_map.get(slug)));
        entry.insert(
            "balance_known".to_owned(),
            json!(balance_map.contains_key(slug)),
        );
        entry.insert(
            "currency".to_owned(),
            json!(currency_map.get(slug).map(String::as_str).unwrap_or("USD")),
        );
        entry.insert(
            "cpu".to_owned(),
            if agg.measured > 0 {
                json!(format!("{:.2}", agg.total_cpu))
            } else {
                Value::Null
            },
        );
        entry.insert(
            "memory".to_owned(),
            if agg.measured > 0 {
                json!(format!("{:.1} MB", agg.total_mem))
            } else {
                Value::Null
            },
        );
        entry.insert("stats_unknown".to_owned(), json!(agg.unknown_stats));
        entry.insert("image".to_owned(), json!(agg.image));
        entry.insert("category".to_owned(), json!(category));
        entry.insert("health_score".to_owned(), json!(health.map(|h| h.score)));
        entry.insert(
            "uptime_pct".to_owned(),
            json!(health.and_then(|h| h.uptime_pct)),
        );
        entry.insert(
            "restarts_7d".to_owned(),
            json!(health.map_or(0, |h| h.restarts)),
        );
        entry.insert(
            "crashes_7d".to_owned(),
            json!(health.map_or(0, |h| h.crashes)),
        );
        entry.insert(
            "unstable".to_owned(),
            json!(health.is_some_and(|h| h.crashes >= 3)),
        );
        entry.insert("instances".to_owned(), json!(agg.instances.len()));
        entry.insert(
            "instance_details".to_owned(),
            Value::Array(instance_details.into_iter().map(Value::Object).collect()),
        );
        let is_dead = cat.is_discontinued(slug);
        entry.insert("discontinued".to_owned(), json!(is_dead));
        entry.insert(
            "collector_disconnected".to_owned(),
            json!(!is_dead && alert_slugs.contains(slug) && !account_disabled.contains(slug)),
        );
        entry.insert(
            "collector_needs_setup".to_owned(),
            json!(
                !is_dead
                    && !alert_slugs.contains(slug)
                    && collector_needs_setup(slug, &config, cat)
            ),
        );
        entry.insert(
            "account_disabled".to_owned(),
            json!(!is_dead && account_disabled.contains(slug)),
        );
        entry.insert(
            "collector_notice".to_owned(),
            json!(if is_dead {
                ""
            } else {
                notice_map.get(slug).map(String::as_str).unwrap_or("")
            }),
        );
        entry.insert("image_outdated".to_owned(), json!(false));

        apply_service_meta(&mut entry, svc, &in_use, cat);

        if let Some(s) = svc.filter(|_| !is_dead) {
            let catalog_image = s
                .data()
                .get("docker")
                .and_then(|d| d.get("image"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let outdated = agg.instances.iter().any(|inst| {
                let target = custom_images
                    .get(&inst.worker_id)
                    .map(String::as_str)
                    .unwrap_or(catalog_image);
                image_outdated(&inst.image, target)
            });
            entry.insert("image_outdated".to_owned(), json!(outdated));
        } else if let Some(def) = customs.get(slug) {
            let name = def
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(slug);
            let wanted_image = def.get("image").and_then(Value::as_str).unwrap_or("");
            let outdated = agg
                .instances
                .iter()
                .any(|inst| custom_image_outdated(&inst.image, wanted_image));
            entry.insert("name".to_owned(), json!(name));
            entry.insert("category".to_owned(), json!("custom"));
            entry.insert("custom".to_owned(), json!(true));
            entry.insert("image_outdated".to_owned(), json!(outdated));
        }

        result.push(Value::Object(entry));
    }

    // External and confirmed-missing deployments (`app/main.py:4972-5028`)
    let seen: BTreeSet<&str> = slug_order.iter().map(String::as_str).collect();
    for d in &deployments {
        if seen.contains(d.slug.as_str()) {
            continue;
        }
        let is_external = d.status == "external";
        if !is_external && !missing_slugs.contains(&d.slug) {
            continue;
        }
        let slug = &d.slug;
        let svc = cat.get(slug);
        let health = health_map.get(slug);
        let mut entry = Map::new();
        entry.insert("slug".to_owned(), json!(slug));
        entry.insert(
            "name".to_owned(),
            json!(
                svc.and_then(|s| s.data().get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(slug)
            ),
        );
        entry.insert(
            "container_status".to_owned(),
            json!(if is_external { "external" } else { "missing" }),
        );
        entry.insert("balance".to_owned(), json!(balance_map.get(slug)));
        entry.insert(
            "balance_known".to_owned(),
            json!(balance_map.contains_key(slug)),
        );
        entry.insert(
            "currency".to_owned(),
            json!(currency_map.get(slug).map(String::as_str).unwrap_or("USD")),
        );
        entry.insert(
            "cpu".to_owned(),
            if is_external { json!("") } else { Value::Null },
        );
        entry.insert(
            "memory".to_owned(),
            if is_external { json!("") } else { Value::Null },
        );
        entry.insert(
            "image".to_owned(),
            json!(if is_external {
                ""
            } else {
                svc.and_then(|s| s.data().get("docker"))
                    .and_then(|d| d.get("image"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            }),
        );
        entry.insert(
            "category".to_owned(),
            json!(
                svc.and_then(|s| s.data().get("category"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            ),
        );
        entry.insert(
            "health_score".to_owned(),
            if is_external {
                Value::Null
            } else {
                json!(health.map(|h| h.score))
            },
        );
        entry.insert(
            "uptime_pct".to_owned(),
            if is_external {
                Value::Null
            } else {
                json!(health.and_then(|h| h.uptime_pct))
            },
        );
        entry.insert(
            "restarts_7d".to_owned(),
            json!(if is_external {
                0
            } else {
                health.map_or(0, |h| h.restarts)
            }),
        );
        entry.insert(
            "crashes_7d".to_owned(),
            json!(if is_external {
                0
            } else {
                health.map_or(0, |h| h.crashes)
            }),
        );
        entry.insert(
            "unstable".to_owned(),
            json!(!is_external && health.is_some_and(|h| h.crashes >= 3)),
        );
        entry.insert("instances".to_owned(), json!(0));
        entry.insert("instance_details".to_owned(), json!([]));
        let is_dead = cat.is_discontinued(slug);
        entry.insert("discontinued".to_owned(), json!(is_dead));
        entry.insert(
            "collector_disconnected".to_owned(),
            json!(!is_dead && alert_slugs.contains(slug) && !account_disabled.contains(slug)),
        );
        entry.insert(
            "collector_needs_setup".to_owned(),
            json!(
                !is_dead
                    && !alert_slugs.contains(slug)
                    && collector_needs_setup(slug, &config, cat)
            ),
        );
        entry.insert(
            "account_disabled".to_owned(),
            json!(!is_dead && account_disabled.contains(slug)),
        );
        entry.insert(
            "collector_notice".to_owned(),
            json!(if is_dead {
                ""
            } else {
                notice_map.get(slug).map(String::as_str).unwrap_or("")
            }),
        );

        apply_service_meta(&mut entry, svc, &in_use, cat);

        if !is_external
            && svc.is_none()
            && let Some(def) = customs.get(slug)
        {
            let name = def
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(slug);
            entry.insert("name".to_owned(), json!(name));
            entry.insert("category".to_owned(), json!("custom"));
            entry.insert("custom".to_owned(), json!(true));
            entry.insert(
                "image".to_owned(),
                json!(def.get("image").and_then(Value::as_str).unwrap_or("")),
            );
        }

        result.push(Value::Object(entry));
    }

    // Discontinued services whose main container was already removed while a
    // proxied copy (or legacy per-service tunnel) is still reported by an online
    // worker keep a row so the dashboard's Discontinued card and Remove button
    // stay visible without changing running counts, totals, or alerts.
    let seen_all: BTreeSet<String> = result
        .iter()
        .filter_map(|r| r.get("slug").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let mut proxied_dead: BTreeSet<String> = BTreeSet::new();
    for w in &workers {
        if w.status != "online" {
            continue;
        }
        let info = crate::placement::decode_info_lossy(Some(&w.system_info_raw));
        let Some(arr) = info.get("proxied").and_then(Value::as_array) else {
            continue;
        };
        for item in arr.iter().filter_map(Value::as_object) {
            let p_slug = crate::placement::container_slug(item);
            if p_slug.is_empty() || seen_all.contains(&p_slug) || !cat.is_discontinued(&p_slug) {
                continue;
            }
            let st = item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let tunnel_left = item.get("tunnel_shared") == Some(&Value::Bool(false))
                && item
                    .get("tunnel_status")
                    .and_then(Value::as_str)
                    .is_some_and(|ts| !ts.is_empty() && !ts.eq_ignore_ascii_case("missing"));
            if st != "missing" || tunnel_left {
                proxied_dead.insert(p_slug);
            }
        }
    }
    for slug in proxied_dead {
        let svc = cat.get(&slug);
        let health = health_map.get(&slug);
        let mut entry = Map::new();
        entry.insert("slug".to_owned(), json!(slug));
        entry.insert(
            "name".to_owned(),
            json!(
                svc.and_then(|s| s.data().get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(&slug)
            ),
        );
        entry.insert("container_status".to_owned(), json!("stopped"));
        entry.insert("balance".to_owned(), json!(balance_map.get(&slug)));
        entry.insert(
            "balance_known".to_owned(),
            json!(balance_map.contains_key(&slug)),
        );
        entry.insert(
            "currency".to_owned(),
            json!(currency_map.get(&slug).map(String::as_str).unwrap_or("USD")),
        );
        entry.insert("cpu".to_owned(), Value::Null);
        entry.insert("memory".to_owned(), Value::Null);
        entry.insert(
            "image".to_owned(),
            json!(
                svc.and_then(|s| s.data().get("docker"))
                    .and_then(|d| d.get("image"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            ),
        );
        entry.insert(
            "category".to_owned(),
            json!(
                svc.and_then(|s| s.data().get("category"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            ),
        );
        entry.insert("health_score".to_owned(), json!(health.map(|h| h.score)));
        entry.insert(
            "uptime_pct".to_owned(),
            json!(health.and_then(|h| h.uptime_pct)),
        );
        entry.insert(
            "restarts_7d".to_owned(),
            json!(health.map_or(0, |h| h.restarts)),
        );
        entry.insert(
            "crashes_7d".to_owned(),
            json!(health.map_or(0, |h| h.crashes)),
        );
        entry.insert(
            "unstable".to_owned(),
            json!(health.is_some_and(|h| h.crashes >= 3)),
        );
        entry.insert("instances".to_owned(), json!(0));
        entry.insert("instance_details".to_owned(), json!([]));
        entry.insert("discontinued".to_owned(), json!(true));
        entry.insert("collector_disconnected".to_owned(), json!(false));
        entry.insert("collector_needs_setup".to_owned(), json!(false));
        entry.insert("account_disabled".to_owned(), json!(false));
        entry.insert("collector_notice".to_owned(), json!(""));
        apply_service_meta(&mut entry, svc, &in_use, cat);
        result.push(Value::Object(entry));
    }

    (StatusCode::OK, Json(Value::Array(result))).into_response()
}

/// Port of `app/main.py:4645-4663` (`POST /api/services/{slug}/drift/ignore`).
/// Mounted behind `AccessClass::Owner` (`_require_owner`).
pub(crate) async fn post_drift_ignore(
    State(state): State<LiveState>,
    Path(slug): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    // FastAPI validates the query before the handler runs: the last `worker_id` wins
    // (Starlette's `QueryParams`), and a bare `worker_id` reads as "".
    let mut raw_worker_id: Option<String> = None;
    for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if k == "worker_id" {
            raw_worker_id = Some(v.into_owned());
        }
    }
    // 3.x `_validation_error_handler` drops `input` and `ctx` under `/api/services/`.
    let rejected = |kind: &str, msg: &str| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": [{ "type": kind, "loc": ["query", "worker_id"], "msg": msg }]
            })),
        )
            .into_response()
    };
    let worker_id = match raw_worker_id.as_deref().map(lax_int) {
        None => return rejected("missing", "Field required"),
        Some(Ok(id)) => id,
        Some(Err(LaxIntError::Parsing)) => {
            return rejected(
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            );
        }
        Some(Err(LaxIntError::Size)) => {
            return rejected(
                "int_parsing_size",
                "Unable to parse input string as an integer, exceeded maximum size",
            );
        }
    };

    let cat = load_catalog();
    let Some(svc) = cat.get(&slug) else {
        let locale = resolve_locale(&headers);
        let m = messages_for(locale);
        let detail = m.t("api.service_not_found", &json!({ "slug": slug }));
        return (StatusCode::NOT_FOUND, Json(json!({ "detail": detail }))).into_response();
    };

    let fp = catalog_fingerprint(svc.data());
    // `f"{slug}|{worker_id}"` with Python's unbounded int.
    if state
        .store
        .ignore_drift_key(&format!("{slug}|{worker_id}"), &fp)
        .is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    (StatusCode::OK, Json(json!({ "status": "ignored" }))).into_response()
}

#[derive(Debug, PartialEq, Eq)]
enum LaxIntError {
    Parsing,
    Size,
}

/// A query string read as `int` the way pydantic-core 2.46 does in lax mode
/// (`src/input/shared.rs` `str_as_int`): first as a JSON integer, then once more after
/// `clean_int_str`. Returns the decimal form Python's `str(int)` prints, of any size.
fn lax_int(raw: &str) -> Result<String, LaxIntError> {
    match json_int(raw) {
        Ok(int) => return Ok(int),
        Err(JsonIntError::OutOfRange) => return Err(LaxIntError::Size),
        Err(JsonIntError::Invalid) => {}
    }
    let cleaned = clean_int_str(raw).ok_or(LaxIntError::Parsing)?;
    json_int(&cleaned).map_err(|_| LaxIntError::Parsing)
}

enum JsonIntError {
    Invalid,
    OutOfRange,
}

/// jiter 0.14 `NumberInt::try_from(&[u8])`: `-?(0|[1-9][0-9]*)` filling the whole input,
/// out of range past 4300 bytes of sign and digits.
fn json_int(s: &str) -> Result<String, JsonIntError> {
    let bytes = s.as_bytes();
    let negative = bytes.first() == Some(&b'-');
    let start = usize::from(negative);
    match bytes.get(start) {
        Some(b'0') if bytes.len() == start + 1 => Ok("0".to_owned()),
        Some(b'1'..=b'9') => {
            let end = start
                + bytes[start..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
            if end > 4300 {
                Err(JsonIntError::OutOfRange)
            } else if end != bytes.len() {
                Err(JsonIntError::Invalid)
            } else {
                Ok(s.to_owned())
            }
        }
        _ => Err(JsonIntError::Invalid),
    }
}

/// pydantic-core 2.46 `clean_int_str`: trim, one sign, leading zeros, `.0+`, single
/// underscores. `None` when nothing changed or the shape is refused.
fn clean_int_str(raw: &str) -> Option<String> {
    let len_before = raw.len();
    let mut s = raw.trim();
    if let Some(suffix) = s.strip_prefix('+') {
        if suffix.starts_with('-') {
            return None;
        }
        s = suffix;
    }
    let mut negative = false;
    if let Some(suffix) = s.strip_prefix('-') {
        if suffix.starts_with('-') || suffix.starts_with('+') {
            return None;
        }
        negative = true;
        s = suffix;
    }
    s = strip_leading_zeros(s)?;
    if let Some(i) = s.find('.') {
        let decimals = &s[i + 1..];
        if !decimals.is_empty() && decimals.bytes().all(|c| c == b'0') {
            s = &s[..i];
        }
    }
    let sign = if negative { "-" } else { "" };
    if !s.starts_with('_') && !s.ends_with('_') && s.contains('_') && !s.contains("__") {
        return Some(format!("{sign}{}", s.replace('_', "")));
    }
    if len_before == s.len() {
        return None;
    }
    Some(format!("{sign}{s}"))
}

/// pydantic-core 2.46 `strip_leading_zeros`.
fn strip_leading_zeros(s: &str) -> Option<&str> {
    let mut chars = s.char_indices();
    match chars.next() {
        Some((_, '0')) => {}
        Some((_, c)) if c.is_ascii_digit() || c == '-' => return Some(s),
        _ => return None,
    }
    for (i, c) in chars {
        match c {
            '0' | '_' => {}
            '1'..='9' | '-' => return Some(&s[i..]),
            // `i - 1` is the byte before the dot: a `0` or `_`, both one byte.
            '.' => return Some(&s[i - 1..]),
            _ => return None,
        }
    }
    Some(&s[s.len() - 1..])
}

/// Services whose latest collection the provider rejected with an auth failure,
/// restored from the persisted `alerts` table (3.x `app/main.py:_rejected_credentials`).
pub(crate) fn rejected_credentials(store: &ServerStore, now: DateTime<Utc>) -> BTreeSet<String> {
    let masks = catalog_device_masks();
    let bell = store
        .with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, masks)?;
            ns.bell(false, now, 0, 60)
        })
        .ok();
    let cat = load_catalog();
    let mut rejected = BTreeSet::new();
    if let Some(b) = bell {
        for a in b.alerts {
            if a.kind == "collector"
                && a.category.as_deref() == Some("auth")
                && !cat.is_discontinued(&a.platform)
            {
                rejected.insert(a.platform);
            }
        }
    }
    rejected
}

#[cfg(test)]
mod custom_outdated_tests {
    use super::custom_image_outdated;

    #[test]
    fn custom_image_outdated_matches_3x_matrix() {
        let dig_a = format!("x/y@sha256:{}", "a".repeat(64));
        let dig_b = format!("x/y@sha256:{}", "b".repeat(64));
        for (deployed, wanted) in [
            ("busybox:1.36", "library/busybox:1.36"),
            ("busybox:1.36", "docker.io/library/busybox:1.36"),
            (dig_a.as_str(), dig_a.as_str()),
            ("busybox:latest", "busybox"),
        ] {
            assert!(
                !custom_image_outdated(deployed, wanted),
                "expected not outdated: deployed={deployed:?} wanted={wanted:?}"
            );
        }
        for (deployed, wanted) in [
            (dig_a.as_str(), "x/y:2"),
            ("x/y:1", dig_b.as_str()),
            (dig_a.as_str(), dig_b.as_str()),
            ("x/y:1", "x/y:2"),
            ("x/y:1", "x/z:1"),
        ] {
            assert!(
                custom_image_outdated(deployed, wanted),
                "expected outdated: deployed={deployed:?} wanted={wanted:?}"
            );
        }
    }
}
