//! Shared 3.x eligibility (`app/main.py:11761-12149`), placement (`app/placement.py`),
//! and routed-proxy entry parsing (`app/proxies.py:546-561,736-748`) used by both
//! `GET /api/collector-alerts` and `GET /api/services/deployed`.

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_catalog::Catalog;
use cashpilot_store_server::{DeploymentRow, ServerStore, is_secret_config_key};
use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use serde_json::{Map, Value};

/// `app/constants.py:97`: A Docker worker is offline after three missed heartbeats.
pub(crate) const STALE_WORKER_SECONDS: i64 = 180;
/// `app/placement.py:272`: Grace period before a missing deployment is flagged.
pub(crate) const MISSING_GRACE_MINUTES: i64 = 30;

/// Full worker row from SQLite including `apps` and `last_heartbeat`.
#[derive(Clone, Debug)]
pub(crate) struct WorkerRecord {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) status: String,
    pub(crate) containers_raw: String,
    pub(crate) apps_raw: String,
    pub(crate) system_info_raw: String,
    pub(crate) last_heartbeat: Option<String>,
}

/// Load all workers ordered by `id`.
pub(crate) fn load_workers(store: &ServerStore) -> Result<Vec<WorkerRecord>, String> {
    store
        .with_connection(|conn| -> rusqlite::Result<Vec<WorkerRecord>> {
            let mut stmt = conn.prepare(
                "SELECT id, COALESCE(name, ''), COALESCE(url, ''), \
                 COALESCE(status, 'offline'), COALESCE(containers, '[]'), \
                 COALESCE(apps, '[]'), COALESCE(system_info, '{}'), last_heartbeat \
                 FROM workers ORDER BY id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(WorkerRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    url: r.get(2)?,
                    status: r.get(3)?,
                    containers_raw: r.get(4)?,
                    apps_raw: r.get(5)?,
                    system_info_raw: r.get(6)?,
                    last_heartbeat: r.get(7)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .map_err(|e| format!("load workers: {e}"))
}

/// Parse a JSON object strictly; returns `(map, ok)`.
pub(crate) fn parse_json_object(raw: &str) -> (Map<String, Value>, bool) {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => (map, true),
        _ => (Map::new(), false),
    }
}

/// Parse a JSON array strictly; returns `(vec, ok)`.
pub(crate) fn parse_json_array(raw: &str) -> (Vec<Value>, bool) {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(arr)) => (arr, true),
        _ => (Vec::new(), false),
    }
}

/// Port of `app/placement.py:39-47`: `is_android`.
pub(crate) fn is_android(info: &Map<String, Value>) -> bool {
    if info.get("device_type").and_then(Value::as_str) == Some("android") {
        return true;
    }
    info.get("os")
        .and_then(Value::as_str)
        .is_some_and(|os| os.trim().eq_ignore_ascii_case("android"))
}

/// Port of `app/placement.py:50-53`: `is_desktop`.
pub(crate) fn is_desktop(info: &Map<String, Value>) -> bool {
    info.get("device_type").and_then(Value::as_str) == Some("desktop")
}

pub(crate) fn py_truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Port of `app/placement.py:56-67`: `is_blind`.
pub(crate) fn is_blind(info: &Map<String, Value>) -> bool {
    !is_android(info) && !is_desktop(info) && !py_truthy(info.get("docker_available"))
}

/// Port of `app/proxies.py:736-748`: `proxied_entries`.
pub(crate) fn proxied_entries(info: &Map<String, Value>) -> Vec<&Map<String, Value>> {
    let Some(Value::Array(entries)) = info.get("proxied") else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(Value::as_object)
        .filter(|e| {
            e.get("slug").is_none_or(|v| v.is_null() || v.is_string())
                && e.get("service")
                    .is_none_or(|v| v.is_null() || v.is_string())
        })
        .collect()
}

/// Port of `app/proxies.py:546-561`: `routed_entries`.
pub(crate) fn routed_entries(info: &Map<String, Value>) -> Vec<&Map<String, Value>> {
    proxied_entries(info)
        .into_iter()
        .filter(|e| e.get("routed") == Some(&Value::Bool(true)))
        .collect()
}

fn proxied_malformed(info: &Map<String, Value>) -> bool {
    let Some(entries) = info.get("proxied") else {
        return false;
    };
    let Some(arr) = entries.as_array() else {
        return true;
    };
    arr.iter().any(|e| {
        let Some(obj) = e.as_object() else {
            return true;
        };
        obj.get("slug")
            .is_some_and(|v| !v.is_null() && !v.is_string())
            || obj
                .get("service")
                .is_some_and(|v| !v.is_null() && !v.is_string())
    })
}

/// Port of `app/placement.py:104-112`: `heartbeat_partial`.
pub(crate) fn heartbeat_partial(info: &Map<String, Value>) -> bool {
    info.get("containers_listed") == Some(&Value::Bool(false))
        || info.get("proxied_listed") == Some(&Value::Bool(false))
        || proxied_malformed(info)
        || info.get("routes_read") == Some(&Value::Bool(false))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InventoryState {
    NotDocker,
    Blind,
    Partial,
    Complete,
}

fn inventory_state(worker: &WorkerRecord, info: &Map<String, Value>) -> InventoryState {
    if is_android(info) || is_desktop(info) {
        return InventoryState::NotDocker;
    }
    if is_blind(info) {
        return InventoryState::Blind;
    }
    let (containers, ok) = parse_json_array(&worker.containers_raw);
    let flag = info.get("containers_listed");
    let containers_complete = flag == Some(&Value::Bool(true))
        || (flag.is_none_or(Value::is_null) && ok && !containers.is_empty());
    if !containers_complete || heartbeat_partial(info) {
        return InventoryState::Partial;
    }
    InventoryState::Complete
}

fn eligibility_inventory_incomplete(worker: &WorkerRecord, info: &Map<String, Value>) -> bool {
    if is_android(info) {
        return false;
    }
    if is_desktop(info) {
        return heartbeat_partial(info);
    }
    matches!(
        inventory_state(worker, info),
        InventoryState::Blind | InventoryState::Partial
    )
}

fn fleet_inventory_complete(workers: &[WorkerRecord]) -> bool {
    let mut docker_online = 0usize;
    let mut blind = 0usize;
    let mut partial = 0usize;
    for w in workers {
        if w.status != "online" {
            continue;
        }
        let (info, _) = parse_json_object(&w.system_info_raw);
        match inventory_state(w, &info) {
            InventoryState::NotDocker => {}
            InventoryState::Blind => blind += 1,
            InventoryState::Partial => {
                docker_online += 1;
                partial += 1;
            }
            InventoryState::Complete => docker_online += 1,
        }
    }
    docker_online > 0 && blind == 0 && partial == 0
}

/// Port of `app/placement.py:275-282`: `_sqlite_time`.
pub(crate) fn sqlite_time(raw: Option<&str>) -> Option<DateTime<Utc>> {
    let s = raw?;
    let prefix = s.get(..19)?;
    let normalized = prefix.replace(' ', "T");
    NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S")
        .ok()
        .map(|dt| dt.and_utc())
}

fn reported_slugs(workers: &[WorkerRecord]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for w in workers {
        let (info, _) = parse_json_object(&w.system_info_raw);
        if is_android(&info) {
            let (apps, _) = parse_json_array(&w.apps_raw);
            for a in apps {
                if let Some(slug) = a
                    .as_object()
                    .and_then(|o| o.get("slug"))
                    .and_then(Value::as_str)
                    && !slug.is_empty()
                {
                    out.insert(slug.to_owned());
                }
            }
            continue;
        }
        let (containers, _) = parse_json_array(&w.containers_raw);
        for c in containers {
            if let Some(obj) = c.as_object()
                && let Some(slug) = obj.get("slug").and_then(Value::as_str)
                && !slug.is_empty()
                && obj.get("status").and_then(Value::as_str) != Some("missing")
            {
                out.insert(slug.to_owned());
            }
        }
        for e in routed_entries(&info) {
            if e.get("status").and_then(Value::as_str) == Some("missing") {
                continue;
            }
            if let Some(slug) = e.get("slug").and_then(Value::as_str) {
                out.insert(slug.to_owned());
            }
        }
    }
    out
}

fn routed_moves(
    worker: &WorkerRecord,
    info: &Map<String, Value>,
    cutoff: DateTime<Utc>,
) -> BTreeSet<String> {
    let seen = sqlite_time(worker.last_heartbeat.as_deref());
    if worker.status != "online" || seen.is_none_or(|t| t < cutoff) {
        return BTreeSet::new();
    }
    let Some(Value::Array(copies)) = info.get("proxied") else {
        return BTreeSet::new();
    };
    copies
        .iter()
        .filter_map(Value::as_object)
        .filter(|e| e.get("routed_move") == Some(&Value::Bool(true)))
        .filter_map(|e| e.get("slug").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn inventory_time(
    worker: &WorkerRecord,
    info: &Map<String, Value>,
    cutoff: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    if worker.status != "online"
        || info.get("docker_available") != Some(&Value::Bool(true))
        || info.get("containers_listed") != Some(&Value::Bool(true))
        || !info.get("proxied").is_some_and(Value::is_array)
        || info.get("proxied_listed") != Some(&Value::Bool(true))
        || info.get("routes_read") != Some(&Value::Bool(true))
    {
        return None;
    }
    let seen = sqlite_time(worker.last_heartbeat.as_deref())?;
    (seen >= cutoff).then_some(seen)
}

#[derive(Clone, Debug)]
pub(crate) struct PlacementSpec {
    pub(crate) slug: String,
    pub(crate) worker_id: i64,
    pub(crate) deployed_at: Option<String>,
}

/// Port of `app/placement.py:366-420`: `missing_deployments`.
pub(crate) fn missing_deployments(
    deployments: &[DeploymentRow],
    specs: &[PlacementSpec],
    workers: &[WorkerRecord],
    now: DateTime<Utc>,
) -> BTreeSet<String> {
    if !fleet_inventory_complete(workers) {
        return BTreeSet::new();
    }
    let grace = TimeDelta::minutes(MISSING_GRACE_MINUTES);
    let cutoff = now - TimeDelta::seconds(STALE_WORKER_SECONDS);
    let mut docker_workers = BTreeSet::new();
    let mut inventory_times = BTreeMap::new();
    let mut present = reported_slugs(workers);

    for w in workers {
        let (info, _) = parse_json_object(&w.system_info_raw);
        if is_android(&info) || is_desktop(&info) {
            continue;
        }
        docker_workers.insert(w.id);
        present.extend(routed_moves(w, &info, cutoff));
        if let Some(confirmed) = inventory_time(w, &info, cutoff) {
            inventory_times.insert(w.id, confirmed);
        }
    }
    if inventory_times.is_empty() {
        return BTreeSet::new();
    }
    type PlacementTarget = (i64, Option<DateTime<Utc>>);
    let mut placements: BTreeMap<&str, Vec<PlacementTarget>> = BTreeMap::new();
    for spec in specs {
        placements
            .entry(&spec.slug)
            .or_default()
            .push((spec.worker_id, sqlite_time(spec.deployed_at.as_deref())));
    }

    let mut missing = BTreeSet::new();
    for d in deployments {
        if d.slug.is_empty() || d.status == "external" || present.contains(&d.slug) {
            continue;
        }
        let Some(deployed_at) = sqlite_time(Some(d.deployed_at.as_str())) else {
            continue;
        };
        if now - deployed_at < grace {
            continue;
        }
        let targets: Vec<(i64, Option<DateTime<Utc>>)> =
            match placements.get(d.slug.as_str()).filter(|v| !v.is_empty()) {
                Some(v) => v.clone(),
                None => docker_workers
                    .iter()
                    .map(|&wid| (wid, Some(deployed_at)))
                    .collect(),
            };
        let all_confirmed = targets.iter().all(|&(wid, placed_at)| {
            let Some(placed) = placed_at else {
                return false;
            };
            if now - placed < grace {
                return false;
            }
            let Some(&seen) = inventory_times.get(&wid) else {
                return false;
            };
            seen > deployed_at.max(placed)
        });
        if all_confirmed {
            missing.insert(d.slug.clone());
        }
    }
    missing
}

/// Port of `app/main.py:11761-11806`: `Eligibility`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Eligibility {
    pub(crate) in_use: BTreeSet<String>,
    pub(crate) unknown: BTreeSet<String>,
    pub(crate) all_unknown: bool,
    pub(crate) money: BTreeSet<String>,
    pub(crate) claims_in_use: BTreeSet<String>,
}

impl Eligibility {
    pub(crate) fn state(&self, slug: &str) -> Option<bool> {
        if self.in_use.contains(slug) {
            Some(true)
        } else if self.all_unknown || self.unknown.contains(slug) {
            None
        } else {
            Some(false)
        }
    }

    pub(crate) fn link_shown(&self, slug: &str, catalog: &Catalog) -> bool {
        !is_referral(slug, catalog) || self.in_use.contains(slug)
    }
}

pub(crate) fn is_referral(slug: &str, catalog: &Catalog) -> bool {
    let Some(svc) = catalog.get(slug) else {
        return false;
    };
    let Some(ref_obj) = svc.data().get("referral").and_then(Value::as_object) else {
        return false;
    };
    let has_code = ref_obj
        .get("code")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let has_url = ref_obj
        .get("signup_url")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    has_code && has_url
}

fn docker_slugs(catalog: &Catalog) -> BTreeSet<String> {
    catalog
        .services()
        .iter()
        .filter(|svc| {
            svc.data()
                .get("docker")
                .and_then(|d| d.get("image"))
                .and_then(Value::as_str)
                .is_some_and(|img| !img.trim().is_empty())
        })
        .map(|svc| svc.slug().to_owned())
        .collect()
}

fn android_slugs(catalog: &Catalog) -> BTreeSet<String> {
    catalog
        .services()
        .iter()
        .filter(|svc| {
            svc.data()
                .get("platforms")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|p| p.as_str() == Some("android")))
        })
        .map(|svc| svc.slug().to_owned())
        .collect()
}

fn is_malformed_heartbeat_entry(entry: &Value) -> bool {
    let Some(obj) = entry.as_object() else {
        return true;
    };
    obj.get("slug")
        .is_some_and(|v| !v.is_null() && !v.is_string())
}

fn worker_unknown_slugs(worker: &WorkerRecord, catalog: &Catalog) -> (BTreeSet<String>, bool) {
    let (info, info_ok) = parse_json_object(&worker.system_info_raw);
    if !info_ok {
        return (BTreeSet::new(), true);
    }
    let android = is_android(&info);
    let raw = if android {
        &worker.apps_raw
    } else {
        &worker.containers_raw
    };
    let (items, items_ok) = parse_json_array(raw);
    let malformed = !items_ok || items.iter().any(is_malformed_heartbeat_entry);
    if malformed {
        return if android {
            (android_slugs(catalog), false)
        } else {
            (docker_slugs(catalog), false)
        };
    }
    if android && info.get("apps_listed") == Some(&Value::Bool(false)) {
        return (android_slugs(catalog), false);
    }
    if eligibility_inventory_incomplete(worker, &info) {
        return (docker_slugs(catalog), false);
    }
    (BTreeSet::new(), false)
}

fn worker_presence_slugs(
    worker: &WorkerRecord,
    catalog: &Catalog,
) -> (BTreeSet<String>, BTreeSet<String>, bool) {
    let (info, info_ok) = parse_json_object(&worker.system_info_raw);
    if !info_ok {
        return (BTreeSet::new(), BTreeSet::new(), true);
    }
    let mut present = BTreeSet::new();
    let mut unknown = BTreeSet::new();
    if is_android(&info) {
        let (apps, apps_ok) = parse_json_array(&worker.apps_raw);
        if !apps_ok {
            return (BTreeSet::new(), android_slugs(catalog), false);
        }
        for a in apps {
            if let Some(slug) = a
                .as_object()
                .and_then(|o| o.get("slug"))
                .and_then(Value::as_str)
                && !slug.trim().is_empty()
            {
                present.insert(slug.to_owned());
            }
        }
        return (present, unknown, false);
    }
    let (containers, containers_ok) = parse_json_array(&worker.containers_raw);
    if !containers_ok {
        unknown.extend(docker_slugs(catalog));
    } else {
        for c in containers {
            if let Some(obj) = c.as_object()
                && let Some(slug) = obj.get("slug").and_then(Value::as_str)
                && !slug.trim().is_empty()
                && obj.get("status").and_then(Value::as_str) != Some("missing")
            {
                present.insert(slug.to_owned());
            }
        }
    }
    for e in routed_entries(&info) {
        if let Some(slug) = e.get("slug").and_then(Value::as_str)
            && !slug.trim().is_empty()
            && e.get("status").and_then(Value::as_str) != Some("missing")
        {
            present.insert(slug.to_owned());
        }
    }
    (present, unknown, false)
}

fn account_fields(slug: &str, catalog: &Catalog) -> Vec<String> {
    catalog
        .get(slug)
        .and_then(|s| s.data().get("referral"))
        .and_then(|r| r.get("account_fields"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn account_groups(catalog: &Catalog) -> BTreeMap<String, BTreeSet<String>> {
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for svc in catalog.services() {
        if let Some(group) = svc
            .data()
            .get("referral")
            .and_then(|r| r.get("account_group"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|g| !g.is_empty())
        {
            groups
                .entry(group.to_owned())
                .or_default()
                .insert(svc.slug().to_owned());
        }
    }
    groups
}

/// Port of `app/main.py:12126-12148`: `_off_account`.
fn off_account(
    store: &ServerStore,
    catalog: &Catalog,
    slugs: &BTreeSet<String>,
) -> Result<(BTreeSet<String>, BTreeSet<String>), String> {
    let mut marked: Vec<(&str, Vec<String>)> = Vec::new();
    for slug in slugs {
        let fields = account_fields(slug, catalog);
        if !fields.is_empty() {
            marked.push((slug.as_str(), fields));
        }
    }
    if marked.is_empty() {
        return Ok((BTreeSet::new(), BTreeSet::new()));
    }
    let raw_cfg: BTreeMap<String, String> = store
        .with_connection(|conn| -> rusqlite::Result<BTreeMap<String, String>> {
            let mut stmt = conn.prepare("SELECT key, COALESCE(value, '') FROM config")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut map = BTreeMap::new();
            for row in rows {
                let (k, v) = row?;
                map.insert(k, v);
            }
            Ok(map)
        })
        .map_err(|e| format!("read config: {e}"))?;

    let mut plain_cfg: BTreeMap<String, String> = BTreeMap::new();
    let mut unreadable_keys: BTreeSet<String> = BTreeSet::new();
    for (k, v) in raw_cfg {
        if is_secret_config_key(&k) && v.starts_with("enc:") {
            match store.fernet().decrypt_value(&v) {
                Ok(plain) => {
                    plain_cfg.insert(k, plain);
                }
                Err(_) => {
                    unreadable_keys.insert(k);
                }
            }
        } else {
            plain_cfg.insert(k, v);
        }
    }

    let mut off = BTreeSet::new();
    let mut unreadable = BTreeSet::new();
    for (slug, fields) in marked {
        let keys: Vec<String> = fields.iter().map(|f| format!("{slug}_{f}")).collect();
        let any_missing = keys.iter().any(|k| {
            !unreadable_keys.contains(k)
                && plain_cfg
                    .get(k)
                    .map(|v| v.trim().is_empty())
                    .unwrap_or(true)
        });
        if any_missing {
            off.insert(slug.to_owned());
        } else if keys.iter().any(|k| unreadable_keys.contains(k)) {
            unreadable.insert(slug.to_owned());
        }
    }
    Ok((off, unreadable))
}

/// Read current balances from `store` and compute eligibility. If balances
/// cannot be read, every provider not proven in use becomes unknown (`None`),
/// never `false` (matching 3.x `app/main.py:_eligibility`).
pub(crate) fn compute_eligibility_from_store(
    store: &ServerStore,
    catalog: &Catalog,
) -> Eligibility {
    compute_eligibility_from_store_with_rates(store, catalog, None)
}

pub(crate) fn compute_eligibility_from_store_with_rates(
    store: &ServerStore,
    catalog: &Catalog,
    rates: Option<&cashpilot_pricing::Rates>,
) -> Eligibility {
    let today = chrono::Utc::now().date_naive().to_string();
    let balances = store
        .current_balances(None, Some(&today))
        .ok()
        .and_then(|mut rows| {
            crate::store_bridge::adjust_current_balances(store, catalog, rates, &mut rows)
                .ok()
                .map(|()| rows)
        });
    compute_eligibility_inner(store, catalog, None, None, None, balances.as_deref())
}

/// Port of `app/main.py:17800`: `_stamp_in_use`.
/// Sets `response["in_use"]` and blanks `response["device_link"]["url"]` when
/// account links may not be shown for `slug`.
pub(crate) fn stamp_in_use(
    store: &ServerStore,
    catalog: &Catalog,
    slug: &str,
    response: &mut Value,
) {
    let snap = compute_eligibility_from_store(store, catalog);
    response["in_use"] = match snap.state(slug) {
        Some(b) => Value::Bool(b),
        None => Value::Null,
    };
    if !snap.link_shown(slug, catalog)
        && let Some(link) = response
            .get_mut("device_link")
            .and_then(Value::as_object_mut)
    {
        link.insert("url".to_owned(), Value::String(String::new()));
    }
}

/// Port of `app/main.py:11932-12107`: `_eligibility`.
pub(crate) fn compute_eligibility(
    store: &ServerStore,
    catalog: &Catalog,
    workers_opt: Option<&[WorkerRecord]>,
    deployments_opt: Option<&[DeploymentRow]>,
    present_container_slugs: Option<&BTreeSet<String>>,
    balances: &[cashpilot_store_server::ops::CurrentBalance],
) -> Eligibility {
    compute_eligibility_inner(
        store,
        catalog,
        workers_opt,
        deployments_opt,
        present_container_slugs,
        Some(balances),
    )
}

fn compute_eligibility_inner(
    store: &ServerStore,
    catalog: &Catalog,
    workers_opt: Option<&[WorkerRecord]>,
    deployments_opt: Option<&[DeploymentRow]>,
    present_container_slugs: Option<&BTreeSet<String>>,
    balances_opt: Option<&[cashpilot_store_server::ops::CurrentBalance]>,
) -> Eligibility {
    let mut all_unknown = false;
    let mut tracking = BTreeSet::new();
    let mut unknown = BTreeSet::new();

    let owned_workers;
    let workers: &[WorkerRecord] = match workers_opt {
        Some(w) => w,
        None => match load_workers(store) {
            Ok(w) => {
                owned_workers = w;
                &owned_workers
            }
            Err(_) => {
                eprintln!("Eligibility: could not read workers");
                all_unknown = true;
                owned_workers = Vec::new();
                &owned_workers
            }
        },
    };

    let mut online_present = BTreeSet::new();
    if let Some(slugs) = present_container_slugs {
        online_present.extend(slugs.iter().cloned());
    } else {
        for w in workers {
            if w.status != "online" {
                continue;
            }
            let (w_present, w_unknown, w_all) = worker_presence_slugs(w, catalog);
            online_present.extend(w_present);
            unknown.extend(w_unknown);
            if w_all {
                all_unknown = true;
            }
        }
    }

    let owned_deps;
    let deployments: &[DeploymentRow] = match deployments_opt {
        Some(d) => d,
        None => match store.list_deployments() {
            Ok(d) => {
                owned_deps = d;
                &owned_deps
            }
            Err(_) => {
                eprintln!("Eligibility: could not read deployments");
                all_unknown = true;
                owned_deps = Vec::new();
                &owned_deps
            }
        },
    };

    let mut running = online_present.clone();
    let mut strict_running = online_present;
    for d in deployments {
        if !d.slug.trim().is_empty() {
            if d.status == "external" {
                tracking.insert(d.slug.clone());
                running.insert(d.slug.clone());
            } else {
                running.insert(d.slug.clone());
                strict_running.insert(d.slug.clone());
            }
        } else {
            all_unknown = true;
        }
    }

    let mut holding = BTreeSet::new();
    match balances_opt {
        Some(balances) => {
            for row in balances {
                if row.balance > 0.0 {
                    holding.insert(row.platform.clone());
                }
                if tracking.contains(&row.platform) {
                    strict_running.insert(row.platform.clone());
                }
            }
        }
        None => {
            eprintln!("Eligibility: could not read balances");
            all_unknown = true;
        }
    }

    let removed: BTreeSet<String> = match store.list_removed_deployments() {
        Ok(rows) => rows.into_iter().map(|(slug, _)| slug).collect(),
        Err(_) => {
            eprintln!("Eligibility: could not read removed deployments");
            for slug in holding.difference(&running) {
                unknown.insert(slug.clone());
            }
            BTreeSet::new()
        }
    };

    let mut in_use: BTreeSet<String> = running.clone();
    let mut claims_in_use: BTreeSet<String> = strict_running.clone();
    for slug in &holding {
        if !removed.contains(slug) && !unknown.contains(slug) {
            in_use.insert(slug.clone());
            claims_in_use.insert(slug.clone());
        }
    }
    let mut money: BTreeSet<String> = running.union(&holding).cloned().collect();

    for w in workers {
        let (w_unknown, w_all) = worker_unknown_slugs(w, catalog);
        unknown.extend(w_unknown);
        if w_all {
            all_unknown = true;
        }
    }
    for w in workers {
        if w.status == "online" {
            continue;
        }
        let (o_present, o_unknown, o_all) = worker_presence_slugs(w, catalog);
        unknown.extend(o_present);
        unknown.extend(o_unknown);
        if o_all {
            all_unknown = true;
        }
    }

    let check_set: BTreeSet<String> = in_use.union(&money).cloned().collect();
    let (off, unreadable_accounts, account_read_ok) = match off_account(store, catalog, &check_set)
    {
        Ok((off, unreadable)) => (off, unreadable, true),
        Err(_) => {
            eprintln!("Eligibility: could not read account settings");
            let off: BTreeSet<String> = check_set
                .iter()
                .filter(|slug| !account_fields(slug, catalog).is_empty())
                .cloned()
                .collect();
            for slug in off.intersection(&in_use) {
                unknown.insert(slug.clone());
            }
            (off, BTreeSet::new(), false)
        }
    };
    for slug in unreadable_accounts.intersection(&in_use) {
        unknown.insert(slug.clone());
    }
    for slug in off.union(&unreadable_accounts) {
        in_use.remove(slug);
        claims_in_use.remove(slug);
    }
    if account_read_ok {
        for slug in off.difference(&holding) {
            money.remove(slug);
        }
    }

    for members in account_groups(catalog).values() {
        if members.iter().any(|m| in_use.contains(m)) {
            in_use.extend(members.iter().cloned());
        } else if all_unknown || members.iter().any(|m| unknown.contains(m)) {
            unknown.extend(members.iter().cloned());
        }
        if members.iter().any(|m| claims_in_use.contains(m)) {
            claims_in_use.extend(members.iter().cloned());
        }
    }

    Eligibility {
        in_use,
        unknown,
        all_unknown,
        money,
        claims_in_use,
    }
}

#[cfg(test)]
mod eligibility_unit_tests {
    use super::*;
    use cashpilot_store_server::OpenOptions;
    use serde_json::json;

    #[test]
    fn stamp_in_use_blanks_device_link_url_when_link_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let cat = crate::live_routes::load_catalog();
        // Honeygain is a referral service and not in use -> link_shown is false.
        let mut resp = json!({
            "status": "deployed",
            "device_link": {
                "id": "dev-1",
                "url": "https://dashboard.honeygain.com/device/dev-1"
            }
        });
        stamp_in_use(&store, cat, "honeygain", &mut resp);
        assert_eq!(resp["in_use"], json!(false));
        assert_eq!(
            resp["device_link"]["url"],
            json!(""),
            "add-copy device_link.url must be blanked when link_shown is false"
        );
    }

    #[test]
    fn blank_deployment_slug_marks_in_use_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let cat = crate::live_routes::load_catalog();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('', 'c-blank', 'running')",
                [],
            )
            .unwrap();
        });
        let mut resp = json!({});
        stamp_in_use(&store, cat, "honeygain", &mut resp);
        assert_eq!(
            resp["in_use"],
            serde_json::Value::Null,
            "a deployment row with a blank slug must mark in_use unknown (null), not false"
        );
    }
}
