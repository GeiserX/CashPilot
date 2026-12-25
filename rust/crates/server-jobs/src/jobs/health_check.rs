//! Job: `HealthCheck` — check health of deployed containers, record `check_ok` /
//! `check_down` health events in one transaction, and run all six fleet health
//! alert checks:
//! 1. `_account_disabled_check` (`app/main.py:841-966`)
//! 2. `_container_down_check` (`app/main.py:649-773`)
//! 3. `_missing_deployment_check` (`app/main.py:1048-1155`, `placement.py:201-408`)
//! 4. `_proxied_copy_check` (`app/main.py:1195-1419`)
//! 5. `_traffic_stall_check` (`app/main.py:1454-1531`, `traffic_stall.py:1-154`)
//! 6. `_worker_docker_check` (`app/main.py:1544-1660`)

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_scheduler::Outcome;
use cashpilot_store_server::{DeploymentPlacement, DeploymentRow, UsageHourlyRow, WorkerFullRow};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Map, Value, json};

use crate::ServerJobs;
use crate::fleet_state::{LogRefusalMap, MissingBellEntry, RefusingCopy};
use crate::jobs::stale_workers::{STALE_WORKER_SECONDS, is_android_info};
use crate::notify::{
    background_locale, device_masks, spawn_push_account_disabled_alert, spawn_push_alert, translate,
};
use crate::startup::parse_timestamp;

/// Grace period before alerting on an exited/dead container, down proxied copy, or lost Docker
/// (`app/main.py:661`: `CONTAINER_DOWN_GRACE = timedelta(minutes=30)`).
pub const CONTAINER_DOWN_GRACE_SECS: i64 = 30 * 60;
/// Grace period before alerting on a missing deployment (`app/placement.py:272`: `MISSING_GRACE = timedelta(minutes=30)`).
pub const MISSING_GRACE_SECS: i64 = 30 * 60;
/// Cooldown for `account_disabled` alerts (1 year, cleared on recovery).
pub const ACCOUNT_DISABLED_COOLDOWN_HOURS: u32 = 24 * 365;
/// Cooldown for `stall` alerts (10 years, cleared on recovery; `app/main.py:1462`).
pub const STALL_COOLDOWN_HOURS: u32 = 24 * 365 * 10;
const CONTAINER_PREFIX: &str = "cashpilot-";
const DOCKER_LOST_DOC: &str = "https://geiserx.github.io/CashPilot/faq/#worker-lost-docker";
const ACCOUNT_DISABLED: &str = "account_disabled";
const BALANCE_READ_KEY: &str = "_balance_read_at:";
const MB: f64 = 1_000_000.0;

#[derive(Debug, Clone)]
pub(crate) struct WorkerStatus {
    pub slug: String,
    pub name: String,
    pub status: String,
    pub deployed_by: String,
    pub instance: Option<i64>,
    pub finished_at: Option<String>,
    pub exit_code: Option<i64>,
    pub restart_policy: Option<String>,
    pub fatal: Option<String>,
    pub fatal_at: Option<String>,
    pub held: Option<String>,
    pub held_reason: Option<Value>,
    pub route_held: bool,
    pub route_proxy_id: Option<i64>,
    pub node: String,
    pub worker_id: i64,
    pub is_android: bool,
}

#[derive(Debug, Clone)]
struct ParsedWorker {
    row: WorkerFullRow,
    info: Value,
    containers: Vec<Value>,
    apps: Vec<Value>,
}

impl ParsedWorker {
    fn from_row(row: WorkerFullRow) -> Self {
        let info = serde_json::from_str::<Value>(&row.system_info_json)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let containers =
            serde_json::from_str::<Vec<Value>>(&row.containers_json).unwrap_or_default();
        let apps = serde_json::from_str::<Vec<Value>>(&row.apps_json).unwrap_or_default();
        Self {
            row,
            info,
            containers,
            apps,
        }
    }

    fn online(&self) -> bool {
        self.row.status == "online"
    }

    fn label(&self) -> String {
        if self.row.name.is_empty() {
            self.row.id.to_string()
        } else {
            self.row.name.clone()
        }
    }

    fn cid(&self) -> String {
        if self.row.client_id.is_empty() {
            self.label()
        } else {
            self.row.client_id.clone()
        }
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn is_desktop(info: &Value) -> bool {
    info.get("device_type").and_then(Value::as_str) == Some("desktop")
}

fn is_blind(info: &Value) -> bool {
    !is_android_info(info) && !is_desktop(info) && !truthy(info.get("docker_available"))
}

fn can_see_docker(info: &Value) -> bool {
    !is_android_info(info) && truthy(info.get("docker_available"))
}

fn opt_str_ok(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null | Value::String(_)))
}

fn proxied_malformed(info: &Value) -> bool {
    let Some(entries) = info.get("proxied") else {
        return false;
    };
    let Some(arr) = entries.as_array() else {
        return true;
    };
    arr.iter()
        .any(|e| !e.is_object() || !opt_str_ok(e.get("slug")) || !opt_str_ok(e.get("service")))
}

fn heartbeat_partial(info: &Value) -> bool {
    info.get("containers_listed") == Some(&Value::Bool(false))
        || info.get("proxied_listed") == Some(&Value::Bool(false))
        || proxied_malformed(info)
        || info.get("routes_read") == Some(&Value::Bool(false))
}

fn proxied_entries(info: &Value) -> Vec<&Map<String, Value>> {
    info.get("proxied")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_object)
                .filter(|e| opt_str_ok(e.get("slug")) && opt_str_ok(e.get("service")))
                .collect()
        })
        .unwrap_or_default()
}

fn routed_entries(info: &Value) -> Vec<&Map<String, Value>> {
    proxied_entries(info)
        .into_iter()
        .filter(|e| e.get("routed") == Some(&Value::Bool(true)))
        .collect()
}

pub(crate) fn entry_slug(e: &Map<String, Value>) -> String {
    e.get("slug")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_default()
}

/// Proxied copy checks accept both `slug` and `service` (`app/egress.py:container_slug`),
/// while routed-row collection uses `entry_slug` (`slug` only).
fn proxied_entry_slug(e: &Map<String, Value>) -> String {
    e.get("slug")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            e.get("service")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .map(str::to_owned)
        .unwrap_or_default()
}

fn fleet_inventory(workers: &[ParsedWorker]) -> (bool, Vec<&ParsedWorker>, Vec<&ParsedWorker>) {
    let mut docker_online = 0usize;
    let mut blind = Vec::new();
    let mut partial = Vec::new();
    for w in workers.iter().filter(|w| w.online()) {
        if is_android_info(&w.info) || is_desktop(&w.info) {
            continue;
        }
        if is_blind(&w.info) {
            blind.push(w);
            continue;
        }
        docker_online += 1;
        let flag = w.info.get("containers_listed");
        let complete = flag == Some(&Value::Bool(true))
            || (matches!(flag, None | Some(Value::Null)) && !w.containers.is_empty());
        if !complete || heartbeat_partial(&w.info) {
            partial.push(w);
        }
    }
    (
        docker_online > 0 && blind.is_empty() && partial.is_empty(),
        blind,
        partial,
    )
}

fn parse_copy_number(val: Option<&Value>) -> Option<i64> {
    match val {
        None | Some(Value::Null) => Some(1),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                Some(if i == 0 { 1 } else { i })
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f.is_finite() {
                    let i = f as i64;
                    Some(if i == 0 { 1 } else { i })
                } else {
                    None
                }
            } else {
                None
            }
        }
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .ok()
            .map(|i| if i == 0 { 1 } else { i }),
        _ => None,
    }
}

pub(crate) fn collect_worker_statuses(workers: &[WorkerFullRow]) -> Vec<WorkerStatus> {
    let parsed: Vec<ParsedWorker> = workers
        .iter()
        .cloned()
        .map(ParsedWorker::from_row)
        .collect();
    collect_parsed_statuses(&parsed)
}

fn collect_parsed_statuses(workers: &[ParsedWorker]) -> Vec<WorkerStatus> {
    let mut out = Vec::new();
    for w in workers.iter().filter(|w| w.online()) {
        let is_android = is_android_info(&w.info);
        let node = if w.row.name.is_empty() {
            "worker".to_owned()
        } else {
            w.row.name.clone()
        };
        if !is_android {
            for c in w.containers.iter().filter_map(Value::as_object) {
                let slug = c
                    .get("slug")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if slug.trim().is_empty() {
                    continue;
                }
                let name = c
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&slug)
                    .to_owned();
                let status = c
                    .get("status")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown")
                    .to_owned();
                let deployed_by = c
                    .get("deployed_by")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("")
                    .to_owned();
                let route_obj = c.get("route").and_then(Value::as_object);
                let route_held = route_obj.and_then(|r| r.get("held")) == Some(&Value::Bool(true));
                let route_proxy_id = route_obj
                    .and_then(|r| r.get("proxy_id"))
                    .and_then(Value::as_i64);
                out.push(WorkerStatus {
                    slug,
                    name,
                    status,
                    deployed_by,
                    instance: parse_copy_number(c.get("instance")),
                    finished_at: c
                        .get("finished_at")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    exit_code: c.get("exit_code").and_then(Value::as_i64),
                    restart_policy: c
                        .get("restart_policy")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    fatal: c.get("fatal").and_then(Value::as_str).map(str::to_owned),
                    fatal_at: c.get("fatal_at").and_then(Value::as_str).map(str::to_owned),
                    held: c.get("held").and_then(Value::as_str).map(str::to_owned),
                    held_reason: c.get("held_reason").cloned(),
                    route_held,
                    route_proxy_id,
                    node: node.clone(),
                    worker_id: w.row.id,
                    is_android: false,
                });
            }
            for e in routed_entries(&w.info) {
                let slug = entry_slug(e);
                if slug.is_empty() {
                    continue;
                }
                let status = e
                    .get("status")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown")
                    .to_owned();
                let proxy_id = e.get("proxy_id").and_then(Value::as_i64);
                let name = e
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        if let Some(pid) = proxy_id {
                            format!("{CONTAINER_PREFIX}{slug}-p{pid}")
                        } else {
                            slug.clone()
                        }
                    });
                out.push(WorkerStatus {
                    slug,
                    name,
                    status,
                    deployed_by: node.clone(),
                    instance: Some(1),
                    finished_at: e
                        .get("finished_at")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    exit_code: e.get("exit_code").and_then(Value::as_i64),
                    restart_policy: None,
                    fatal: e.get("fatal").and_then(Value::as_str).map(str::to_owned),
                    fatal_at: e.get("fatal_at").and_then(Value::as_str).map(str::to_owned),
                    held: None,
                    held_reason: None,
                    route_held: e.get("held") == Some(&Value::Bool(true)),
                    route_proxy_id: proxy_id,
                    node: node.clone(),
                    worker_id: w.row.id,
                    is_android: false,
                });
            }
        } else {
            for a in w.apps.iter().filter_map(Value::as_object) {
                let slug = a
                    .get("slug")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if slug.trim().is_empty() {
                    continue;
                }
                let status = match a.get("running") {
                    None | Some(Value::Null) => "unknown",
                    Some(v) if truthy(Some(v)) => "running",
                    Some(_) => "stopped",
                };
                out.push(WorkerStatus {
                    slug: slug.clone(),
                    name: slug,
                    status: status.to_owned(),
                    deployed_by: node.clone(),
                    instance: Some(1),
                    finished_at: None,
                    exit_code: None,
                    restart_policy: None,
                    fatal: None,
                    fatal_at: None,
                    held: None,
                    held_reason: None,
                    route_held: false,
                    route_proxy_id: None,
                    node: node.clone(),
                    worker_id: w.row.id,
                    is_android: true,
                });
            }
        }
    }
    out
}

fn svc_name(jobs: &ServerJobs, slug: &str) -> String {
    jobs.catalog
        .get(slug)
        .and_then(|s| s.data().get("name").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .unwrap_or(slug)
        .to_owned()
}

fn balance_read_at(jobs: &ServerJobs, slug: &str) -> Option<DateTime<Utc>> {
    let observed = jobs
        .fleet
        .inner
        .lock()
        .ok()
        .and_then(|g| g.balance_reads.get(slug).copied());
    let saved = jobs
        .store
        .get_config(&format!("{BALANCE_READ_KEY}{slug}"))
        .ok()
        .flatten()
        .as_deref()
        .and_then(|s| parse_timestamp(Some(s)));
    match (observed, saved) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

/// Port of `app/main.py:_account_disabled_check` (`:841-966`).
pub(crate) fn account_disabled_check(
    jobs: &ServerJobs,
    statuses: &[WorkerStatus],
    now: DateTime<Utc>,
) -> BTreeSet<String> {
    let recent = now - ChronoDuration::seconds(STALE_WORKER_SECONDS);
    let (
        mut refusals,
        collected_ok,
        already_alerting,
        from_other_sources,
        prev_disabled,
        clear_failed,
    ) = {
        let g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
        let already: BTreeSet<String> = g
            .account_disabled
            .keys()
            .filter(|k| !g.account_disabled_clear_failed.contains(*k))
            .cloned()
            .collect();
        let mut other: BTreeSet<String> = g.collector_says_disabled.keys().cloned().collect();
        for slug in &g.restored_account_disabled {
            if !g.collected_ok_last_run.contains(slug) {
                other.insert(slug.clone());
            }
        }
        (
            g.disabled_by_logs.clone(),
            g.collected_ok_last_run.clone(),
            already,
            other,
            g.account_disabled.keys().cloned().collect::<BTreeSet<_>>(),
            g.account_disabled_clear_failed.clone(),
        )
    };

    // Cached `renewing` flags only reflect the previous sweep; an offline or absent
    // worker must not keep `renewing = true` indefinitely once a newer balance read
    // supersedes its refusal. Online copies still reporting a recent refusal below
    // set `renewing = true` fresh.
    for copies in refusals.values_mut() {
        for (_, renewing) in copies.values_mut() {
            *renewing = false;
        }
    }

    let mut observed: BTreeSet<String> = BTreeSet::new();
    let mut refusing: BTreeSet<String> = BTreeSet::new();
    for s in statuses {
        if s.deployed_by == "external" || s.is_android {
            continue;
        }
        if matches!(s.status.as_str(), "missing" | "unknown") {
            continue;
        }
        let copy: RefusingCopy = (Some(s.worker_id), s.name.clone());
        observed.insert(s.slug.clone());
        if s.fatal.as_deref() == Some(ACCOUNT_DISABLED) {
            refusing.insert(s.slug.clone());
            let copies = refusals.entry(s.slug.clone()).or_default();
            let refused_at = parse_timestamp(s.fatal_at.as_deref());
            let previous_at = copies.get(&copy).and_then(|(at, _)| *at);
            let renewing = refused_at.is_some_and(|at| at >= recent)
                && matches!(s.status.as_str(), "running" | "restarting");
            if previous_at.is_none() || (refused_at.is_some() && refused_at >= previous_at) {
                copies.insert(copy, (refused_at, renewing));
            }
        } else if let Some(copies) = refusals.get_mut(&s.slug) {
            copies.remove(&copy);
        }
    }

    let unknown_copy: RefusingCopy = (None, String::new());
    for slug in &observed {
        if let Some(copies) = refusals.get_mut(slug)
            && let Some(legacy) = copies.get(&unknown_copy)
            && (!refusing.contains(slug) || legacy.0.is_none())
        {
            copies.remove(&unknown_copy);
        }
    }

    let mut from_logs: BTreeMap<String, LogRefusalMap> = BTreeMap::new();
    for (slug, copies) in refusals {
        let read_at = if copies.values().any(|(at, _)| at.is_some()) {
            balance_read_at(jobs, &slug)
        } else {
            None
        };
        let active: BTreeMap<_, _> = copies
            .into_iter()
            .filter(|(_, (at, renewing))| {
                (*renewing && already_alerting.contains(&slug))
                    || (at.is_some() && read_at.is_some() && *at > read_at)
                    || (!collected_ok.contains(&slug) && (at.is_none() || read_at.is_none()))
            })
            .collect();
        if !active.is_empty() {
            from_logs.insert(slug, active);
        }
    }

    from_logs.retain(|slug, _| !jobs.catalog.is_discontinued(slug));
    let mut disabled: BTreeSet<String> = from_logs.keys().cloned().collect();
    disabled.extend(from_other_sources);
    disabled.retain(|slug| !jobs.catalog.is_discontinued(slug));

    let masks = device_masks(&jobs.catalog, None);
    let to_clear: BTreeSet<String> = prev_disabled
        .difference(&disabled)
        .cloned()
        .chain(clear_failed.iter().cloned())
        .collect();
    for slug in to_clear {
        let cleared = jobs.store.with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.clear_alerts(Some(ACCOUNT_DISABLED), Some(&slug))
        });
        let mut g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
        match cleared {
            Ok(_) => {
                g.account_disabled.remove(&slug);
                g.account_disabled_clear_failed.remove(&slug);
                g.account_disabled_push_sent.retain(|_, s| s != &slug);
            }
            Err(_) => {
                g.account_disabled_clear_failed.insert(slug);
            }
        }
    }

    {
        let mut g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.disabled_by_logs = from_logs.clone();
    }

    let locale = background_locale(jobs);
    let still_clear_failed: BTreeSet<String> = jobs
        .fleet
        .inner
        .lock()
        .map(|g| g.account_disabled_clear_failed.clone())
        .unwrap_or_default();

    for slug in disabled.difference(&still_clear_failed) {
        let name = svc_name(jobs, slug);
        let message = translate(&locale, "alert.account_disabled", &[("name", json!(name))]);
        let (source, collector_at) = {
            let g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
            let source = if g.collector_says_disabled.contains_key(slug) {
                Some("collector")
            } else if !g.restored_account_disabled.contains(slug) {
                Some("log")
            } else {
                None
            };
            let cat = g.collector_says_disabled.get(slug).copied().flatten();
            (source, cat)
        };
        let copies = from_logs.get(slug).cloned().unwrap_or_default();
        let refused_at = copies.values().filter_map(|(at, _)| *at).max();
        let evidence = json!({
            "collector_at": collector_at.map(|t| t.to_rfc3339()),
            "copies": copies.iter().map(|((wid, cname), (at, renewing))| {
                json!([wid, cname, at.map(|t| t.to_rfc3339()), renewing])
            }).collect::<Vec<_>>(),
        });
        let mut store_alert = StoreAlert::new(ACCOUNT_DISABLED, slug, &message);
        store_alert.category = source;
        store_alert.refused_at = refused_at;
        store_alert.account_evidence = Some(&evidence);
        store_alert.cooldown_hours = ACCOUNT_DISABLED_COOLDOWN_HOURS;

        let alert_id = match jobs.store.with_connection_mut(|conn| {
            let mut ns = NotificationStore::new(conn, &masks)?;
            ns.record_alert(&store_alert, now)
        }) {
            Ok(id) => id,
            Err(_) => {
                eprintln!("Could not save account_disabled alert for {slug}");
                continue;
            }
        };
        if let Ok(mut g) = jobs.fleet.inner.lock() {
            g.account_disabled.insert(slug.clone(), message.clone());
        }
        if let Some(alert_id) = alert_id {
            let title = translate(
                &locale,
                "alert.title.account_disabled",
                &[("name", json!(name))],
            );
            spawn_push_account_disabled_alert(jobs, slug, &title, &message, alert_id, now);
        }
    }

    jobs.fleet
        .inner
        .lock()
        .map(|g| g.account_disabled.keys().cloned().collect())
        .unwrap_or_default()
}

fn container_down_message(
    jobs: &ServerJobs,
    locale: &str,
    slug: &str,
    copies: &[(&WorkerStatus, DateTime<Utc>)],
) -> String {
    let name = svc_name(jobs, slug);
    let since = copies
        .iter()
        .map(|(_, t)| *t)
        .min()
        .unwrap_or_else(Utc::now)
        .format("%Y-%m-%d %H:%M")
        .to_string();
    let nodes: String = copies
        .iter()
        .map(|(c, _)| {
            if c.node.is_empty() {
                "?"
            } else {
                c.node.as_str()
            }
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(", ");
    let codes: Vec<String> = copies
        .iter()
        .filter_map(|(c, _)| c.exit_code)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|c| c.to_string())
        .collect();
    let mut message = if !codes.is_empty() {
        translate(
            locale,
            "alert.container.down_exit",
            &[
                ("name", json!(name)),
                ("since", json!(since)),
                ("nodes", json!(nodes)),
                ("codes", json!(codes.join(", "))),
            ],
        )
    } else {
        translate(
            locale,
            "alert.container.down",
            &[
                ("name", json!(name)),
                ("since", json!(since)),
                ("nodes", json!(nodes)),
            ],
        )
    };

    let fence_gated = jobs
        .catalog
        .get(slug)
        .is_some_and(|s| s.data()["docker"]["fence_gated"] == Value::Bool(true));
    if fence_gated {
        let held: Vec<String> = copies
            .iter()
            .filter_map(|(c, _)| {
                crate::notify::reword_reason(c.held.as_deref(), c.held_reason.as_ref(), locale)
                    .filter(|h| !h.is_empty())
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if !held.is_empty() {
            return format!(
                "{message} {}",
                translate(
                    locale,
                    "alert.container.held",
                    &[("reasons", json!(held.join("; ")))]
                )
            );
        }
        return format!(
            "{message} {}",
            translate(locale, "alert.container.fence_wait", &[])
        );
    }

    let non_restarting: Vec<String> = copies
        .iter()
        .filter_map(|(c, _)| c.restart_policy.as_deref())
        .filter(|p| !p.is_empty() && !matches!(*p, "always" | "unless-stopped"))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !non_restarting.is_empty() {
        message.push(' ');
        message.push_str(&translate(
            locale,
            "alert.container.restart_policy",
            &[("policies", json!(non_restarting.join(", ")))],
        ));
    }
    message.push(' ');
    message.push_str(&translate(locale, "alert.container.start_it", &[]));
    message
}

/// Port of `app/main.py:_container_down_check` (`:649-735`).
fn container_down_check(
    jobs: &ServerJobs,
    statuses: &[WorkerStatus],
    account_disabled: &BTreeSet<String>,
    now: DateTime<Utc>,
) {
    let mut down: BTreeMap<String, Vec<(&WorkerStatus, DateTime<Utc>)>> = BTreeMap::new();
    let mut seen_keys: BTreeSet<(i64, String)> = BTreeSet::new();

    {
        let mut g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
        for s in statuses {
            if s.is_android || s.deployed_by == "external" {
                continue;
            }
            if !matches!(s.status.as_str(), "exited" | "dead") {
                continue;
            }
            if s.fatal.as_deref().is_some_and(|f| !f.is_empty()) || s.route_held {
                continue;
            }
            let key = (s.worker_id, s.name.clone());
            seen_keys.insert(key.clone());
            let since = parse_timestamp(s.finished_at.as_deref())
                .unwrap_or_else(|| *g.container_first_seen_down.entry(key).or_insert(now));
            down.entry(s.slug.clone()).or_default().push((s, since));
        }
        g.container_first_seen_down
            .retain(|k, _| seen_keys.contains(k));
    }

    let locale = background_locale(jobs);
    let mut alerting: BTreeMap<String, String> = BTreeMap::new();
    let mut stopped_here: BTreeSet<String> = BTreeSet::new();

    for (slug, copies) in &down {
        if account_disabled.contains(slug) || jobs.catalog.is_discontinued(slug) {
            continue;
        }
        let mut stopped_on: BTreeSet<(i64, i64)> = BTreeSet::new();
        let mut read_failed_on: BTreeSet<(i64, i64)> = BTreeSet::new();
        let unique_copies: BTreeSet<(i64, Option<i64>)> = copies
            .iter()
            .map(|(c, _)| (c.worker_id, c.instance))
            .collect();
        for (wid, copy_opt) in unique_copies {
            let Some(copy_num) = copy_opt else {
                continue;
            };
            match jobs
                .store
                .get_last_lifecycle_event(slug, Some(wid), copy_num)
            {
                Ok(Some((event, _))) if matches!(event.as_str(), "stop" | "remove") => {
                    stopped_on.insert((wid, copy_num));
                }
                Ok(_) => {}
                Err(_) => {
                    read_failed_on.insert((wid, copy_num));
                }
            }
        }
        let unexplained: Vec<(&WorkerStatus, DateTime<Utc>)> = copies
            .iter()
            .copied()
            .filter(|(c, _)| {
                c.instance.is_none_or(|num| {
                    !stopped_on.contains(&(c.worker_id, num))
                        && !read_failed_on.contains(&(c.worker_id, num))
                })
            })
            .collect();
        if unexplained.is_empty() && read_failed_on.is_empty() {
            stopped_here.insert(slug.clone());
        }
        let long_down: Vec<(&WorkerStatus, DateTime<Utc>)> = unexplained
            .into_iter()
            .filter(|(_, since)| (now - *since).num_seconds() >= CONTAINER_DOWN_GRACE_SECS)
            .collect();
        if !long_down.is_empty() {
            alerting.insert(
                slug.clone(),
                container_down_message(jobs, &locale, slug, &long_down),
            );
        }
    }

    let masks = device_masks(&jobs.catalog, None);
    let existing = match jobs.store.with_connection_mut(|conn| {
        let ns = NotificationStore::new(conn, &masks)?;
        ns.alert_subjects("container")
    }) {
        Ok(list) => list,
        Err(err) => {
            eprintln!("Health check: container alert subjects read failed: {err}");
            return;
        }
    };

    for slug in existing {
        if jobs.catalog.is_discontinued(&slug)
            || account_disabled.contains(&slug)
            || stopped_here.contains(&slug)
            || !down.contains_key(&slug)
        {
            let _ = jobs.store.with_connection_mut(|conn| {
                let ns = NotificationStore::new(conn, &masks)?;
                ns.clear_alerts(Some("container"), Some(&slug))
            });
        }
    }

    for (slug, message) in alerting {
        let alert_id = jobs
            .store
            .with_connection_mut(|conn| {
                let mut ns = NotificationStore::new(conn, &masks)?;
                ns.record_alert(&StoreAlert::new("container", &slug, &message), now)
            })
            .ok()
            .flatten();
        if let Some(alert_id) = alert_id {
            let title = translate(&locale, "alert.title.stopped", &[("name", json!(slug))]);
            spawn_push_alert(
                jobs,
                "container",
                &slug,
                &title,
                &message,
                alert_id,
                None,
                now,
            );
        }
    }
}

fn reported_by_worker(workers: &[ParsedWorker]) -> BTreeMap<String, Vec<(i64, String, String)>> {
    let mut by_slug: BTreeMap<String, BTreeMap<i64, (String, String)>> = BTreeMap::new();
    for w in workers {
        let label = w.label();
        if is_android_info(&w.info) {
            for a in w.apps.iter().filter_map(Value::as_object) {
                let Some(slug) = a
                    .get("slug")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let st = match a.get("running") {
                    None | Some(Value::Null) => "unknown",
                    Some(v) if truthy(Some(v)) => "running",
                    Some(_) => "stopped",
                };
                let entry = by_slug.entry(slug.to_owned()).or_default();
                if entry
                    .get(&w.row.id)
                    .is_none_or(|(_, s)| s != "running" && st == "running")
                {
                    entry.insert(w.row.id, (label.clone(), st.to_owned()));
                }
            }
            continue;
        }
        for c in w.containers.iter().filter_map(Value::as_object) {
            let Some(slug) = c
                .get("slug")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let st = c.get("status").and_then(Value::as_str).unwrap_or("unknown");
            if st == "missing" {
                continue;
            }
            let entry = by_slug.entry(slug.to_owned()).or_default();
            if entry
                .get(&w.row.id)
                .is_none_or(|(_, s)| s != "running" && st == "running")
            {
                entry.insert(w.row.id, (label.clone(), st.to_owned()));
            }
        }
        for e in routed_entries(&w.info) {
            let slug = entry_slug(e);
            if slug.is_empty() {
                continue;
            }
            let st = e.get("status").and_then(Value::as_str).unwrap_or("unknown");
            if st == "missing" {
                continue;
            }
            let entry = by_slug.entry(slug).or_default();
            if entry
                .get(&w.row.id)
                .is_none_or(|(_, s)| s != "running" && st == "running")
            {
                entry.insert(w.row.id, (label.clone(), st.to_owned()));
            }
        }
    }
    by_slug
        .into_iter()
        .map(|(slug, m)| {
            let mut rows: Vec<(i64, String, String)> = m
                .into_iter()
                .map(|(wid, (name, st))| (wid, name, st))
                .collect();
            rows.sort_by_key(|a| a.1.to_lowercase());
            (slug, rows)
        })
        .collect()
}

struct MissingItem {
    everywhere: bool,
    boxes: Vec<(i64, String)>,
    still_on: Vec<String>,
}

fn missing_deployment_message(
    jobs: &ServerJobs,
    locale: &str,
    slug: &str,
    item: &MissingItem,
) -> String {
    let name = svc_name(jobs, slug);
    let boxes = item
        .boxes
        .iter()
        .map(|(_, n)| n.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if item.everywhere {
        if !boxes.is_empty() {
            return translate(
                locale,
                "alert.missing.everywhere_on",
                &[("name", json!(name)), ("boxes", json!(boxes))],
            );
        }
        return translate(locale, "alert.missing.everywhere", &[("name", json!(name))]);
    }
    let still = item.still_on.join(", ");
    if !still.is_empty() {
        return translate(
            locale,
            "alert.missing.boxes_still",
            &[
                ("name", json!(name)),
                ("boxes", json!(boxes)),
                ("n", json!(item.boxes.len())),
                ("still", json!(still)),
            ],
        );
    }
    translate(
        locale,
        "alert.missing.boxes",
        &[
            ("name", json!(name)),
            ("boxes", json!(boxes)),
            ("n", json!(item.boxes.len())),
        ],
    )
}

/// Port of `app/main.py:_missing_deployment_check` (`:1048-1155`) + `placement.missing`.
fn missing_deployment_check(
    jobs: &ServerJobs,
    workers: &[ParsedWorker],
    deployments: &[DeploymentRow],
    placements: &[DeploymentPlacement],
    now: DateTime<Utc>,
) {
    let (complete, _, _) = fleet_inventory(workers);
    if !complete {
        return;
    }

    let masks = device_masks(&jobs.catalog, None);
    let stored = match jobs.store.with_connection_mut(|conn| {
        let ns = NotificationStore::new(conn, &masks)?;
        ns.alert_subjects("missing")
    }) {
        Ok(list) => list,
        Err(err) => {
            eprintln!("Health check: missing alert subjects read failed: {err}");
            return;
        }
    };

    let where_map = reported_by_worker(workers);
    let by_id: BTreeMap<i64, &ParsedWorker> = workers.iter().map(|w| (w.row.id, w)).collect();

    let offline_since: Vec<Option<DateTime<Utc>>> = workers
        .iter()
        .filter(|w| !w.online() && !is_android_info(&w.info))
        .map(|w| parse_timestamp(w.row.last_heartbeat.as_deref()))
        .collect();

    let mut candidates: BTreeMap<(String, Option<i64>), Option<DateTime<Utc>>> = BTreeMap::new();
    let mut held: BTreeSet<(String, Option<i64>)> = BTreeSet::new();

    for d in deployments {
        if d.slug.is_empty()
            || d.status == "external"
            || where_map.contains_key(&d.slug)
            || jobs.catalog.is_discontinued(&d.slug)
        {
            continue;
        }
        let deployed_at = parse_timestamp(Some(&d.deployed_at));
        if deployed_at.is_some_and(|dt| {
            offline_since
                .iter()
                .any(|seen| seen.is_some_and(|s| s < dt))
        }) {
            held.insert((d.slug.clone(), None));
            continue;
        }
        candidates.insert((d.slug.clone(), None), deployed_at);
    }

    for p in placements {
        if p.slug.is_empty() || jobs.catalog.is_discontinued(&p.slug) {
            continue;
        }
        let Some(w) = by_id.get(&p.worker_id) else {
            continue;
        };
        if !w.online() || !can_see_docker(&w.info) {
            held.insert((p.slug.clone(), Some(p.worker_id)));
            continue;
        }
        if where_map
            .get(&p.slug)
            .is_some_and(|rows| rows.iter().any(|(wid, _, _)| *wid == p.worker_id))
        {
            continue;
        }
        candidates.insert(
            (p.slug.clone(), Some(p.worker_id)),
            parse_timestamp(Some(&p.deployed_at)),
        );
    }

    let mut found: BTreeMap<String, MissingItem> = BTreeMap::new();
    let mut to_clear: Vec<String> = Vec::new();
    {
        let mut g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut alerted_bare: BTreeSet<String> = BTreeSet::new();
        let mut alerted_keys: BTreeSet<(String, Option<i64>)> = BTreeSet::new();
        for slug in &stored {
            match g.missing_bell.get(slug) {
                Some(entry) if entry.everywhere.is_some() => {
                    for (wid, _) in &entry.boxes {
                        alerted_keys.insert((slug.clone(), Some(*wid)));
                    }
                    if entry.everywhere == Some(true) {
                        alerted_keys.insert((slug.clone(), None));
                    }
                }
                _ => {
                    alerted_bare.insert(slug.clone());
                }
            }
        }

        g.deployment_first_missing
            .retain(|k, _| candidates.contains_key(k) || held.contains(k));

        for ((slug, wid), deployed_at) in &candidates {
            let since = *g
                .deployment_first_missing
                .entry((slug.clone(), *wid))
                .or_insert(now);
            let start = deployed_at.map_or(since, |dt| since.max(dt));
            let already =
                alerted_keys.contains(&(slug.clone(), *wid)) || alerted_bare.contains(slug);
            if !already && (now - start).num_seconds() < MISSING_GRACE_SECS {
                continue;
            }
            let item = found.entry(slug.clone()).or_insert_with(|| MissingItem {
                everywhere: false,
                boxes: Vec::new(),
                still_on: where_map
                    .get(slug)
                    .map(|rows| rows.iter().map(|(_, n, _)| n.clone()).collect())
                    .unwrap_or_default(),
            });
            match wid {
                None => item.everywhere = true,
                Some(id) => {
                    let bname = by_id
                        .get(id)
                        .map(|w| w.label())
                        .unwrap_or_else(|| id.to_string());
                    item.boxes.push((*id, bname));
                }
            }
        }

        let check_slugs: BTreeSet<String> = stored
            .iter()
            .cloned()
            .chain(g.missing_bell.keys().cloned())
            .collect();
        for slug in check_slugs {
            if found.contains_key(&slug) {
                continue;
            }
            // Port of `app/main.py:_missing_scope` + narrowing loop:
            // Keep only keys in the alert's scope that are still in `deployment_first_missing`.
            // A bare slug (restored at startup, `everywhere == None`) covers the whole service.
            let scope_is_bare = g
                .missing_bell
                .get(&slug)
                .is_none_or(|entry| entry.everywhere.is_none());
            let left: Vec<Option<i64>> = g
                .deployment_first_missing
                .keys()
                .filter(|(s, wid)| {
                    if s != &slug {
                        return false;
                    }
                    if scope_is_bare {
                        return true;
                    }
                    let entry = g.missing_bell.get(&slug).unwrap();
                    match wid {
                        None => entry.everywhere == Some(true),
                        Some(id) => entry.boxes.iter().any(|(bwid, _)| bwid == id),
                    }
                })
                .map(|(_, wid)| *wid)
                .collect();
            if left.is_empty() {
                if stored.contains(&slug) {
                    to_clear.push(slug.clone());
                }
                g.missing_bell.remove(&slug);
                continue;
            }
            if let Some(entry) = g.missing_bell.get_mut(&slug)
                && entry.everywhere.is_some()
            {
                let mut wids: Vec<i64> = left.iter().filter_map(|w| *w).collect();
                wids.sort_unstable();
                entry.everywhere = Some(left.iter().any(Option::is_none));
                entry.boxes = wids
                    .into_iter()
                    .map(|wid| {
                        let bname = by_id
                            .get(&wid)
                            .map(|w| w.label())
                            .unwrap_or_else(|| wid.to_string());
                        (wid, bname)
                    })
                    .collect();
            }
        }

        for (slug, item) in &found {
            g.missing_bell.insert(
                slug.clone(),
                MissingBellEntry {
                    everywhere: Some(item.everywhere),
                    boxes: item.boxes.clone(),
                },
            );
        }
    }

    for slug in to_clear {
        let _ = jobs.store.with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.clear_alerts(Some("missing"), Some(&slug))
        });
    }

    let locale = background_locale(jobs);
    for (slug, item) in found {
        let message = missing_deployment_message(jobs, &locale, &slug, &item);
        let alert_id = jobs
            .store
            .with_connection_mut(|conn| {
                let mut ns = NotificationStore::new(conn, &masks)?;
                ns.record_alert(&StoreAlert::new("missing", &slug, &message), now)
            })
            .ok()
            .flatten();
        if let Some(alert_id) = alert_id {
            let name = svc_name(jobs, &slug);
            let title = if item.everywhere {
                translate(
                    &locale,
                    "alert.title.missing_everywhere",
                    &[("name", json!(name))],
                )
            } else {
                translate(&locale, "alert.title.missing_box", &[("name", json!(name))])
            };
            spawn_push_alert(
                jobs, "missing", &slug, &title, &message, alert_id, None, now,
            );
        }
    }
}

fn proxied_reportable<'a>(
    worker: Option<&'a &'a ParsedWorker>,
) -> Option<Vec<&'a Map<String, Value>>> {
    let w = worker?;
    if !w.online() || !can_see_docker(&w.info) {
        return None;
    }
    let features = w.info.get("features").and_then(Value::as_array)?;
    if !features.iter().any(|f| f.as_str() == Some("proxy_tunnel")) {
        return None;
    }
    if w.info.get("proxied_listed") == Some(&Value::Bool(false)) {
        return None;
    }
    let entries = w.info.get("proxied").and_then(Value::as_array)?;
    Some(entries.iter().filter_map(Value::as_object).collect())
}

#[derive(Clone)]
struct ProxiedFault {
    what: &'static str,
    svc: String,
    box_name: String,
    proxy: String,
    earner: String,
    created_at: Option<String>,
    tunnel: String,
    gone: bool,
    age: Option<i64>,
    reason: String,
    copies: Vec<String>,
}

fn proxied_alert_text(
    locale: &str,
    fault: &ProxiedFault,
    since: DateTime<Utc>,
) -> (String, String) {
    let svc = &fault.svc;
    let box_name = &fault.box_name;
    let proxy = &fault.proxy;
    match fault.what {
        "recovery_skipped" => {
            let reason = fault.reason.trim().trim_end_matches('.');
            let reason = if reason.is_empty() {
                translate(locale, "alert.proxied.no_reason", &[])
            } else {
                reason.to_owned()
            };
            (
                translate(
                    locale,
                    "alert.proxied.recovery_skipped_title",
                    &[("svc", json!(svc)), ("box", json!(box_name))],
                ),
                translate(
                    locale,
                    "alert.proxied.recovery_skipped_detail",
                    &[
                        ("svc", json!(svc)),
                        ("proxy", json!(proxy)),
                        ("box", json!(box_name)),
                        ("reason", json!(reason)),
                    ],
                ),
            )
        }
        "start_needs_approval" => (
            translate(
                locale,
                "alert.proxied.needs_approval_title",
                &[("svc", json!(svc)), ("box", json!(box_name))],
            ),
            translate(
                locale,
                "alert.proxied.needs_approval",
                &[
                    ("proxy", json!(proxy)),
                    ("svc", json!(svc)),
                    ("earner", json!(fault.earner)),
                    ("box", json!(box_name)),
                ],
            ),
        ),
        "tunnel_stuck" => {
            let mut copies = fault.copies.clone();
            copies.sort();
            let minutes = fault.age.unwrap_or(0).max(0) / 60;
            let age = if minutes >= 60 {
                translate(
                    locale,
                    "alert.proxied.age_hours",
                    &[("h", json!(minutes / 60)), ("m", json!(minutes % 60))],
                )
            } else {
                translate(
                    locale,
                    "alert.proxied.age_minutes",
                    &[("m", json!(minutes))],
                )
            };
            let reason = fault.reason.trim().trim_end_matches('.');
            let reason = if reason.is_empty() {
                translate(locale, "alert.proxied.no_reason", &[])
            } else {
                reason.to_owned()
            };
            (
                translate(
                    locale,
                    "alert.proxied.tunnel_stuck_title",
                    &[("proxy", json!(proxy)), ("box", json!(box_name))],
                ),
                translate(
                    locale,
                    "alert.proxied.tunnel_stuck",
                    &[
                        ("proxy", json!(proxy)),
                        ("box", json!(box_name)),
                        ("age", json!(age)),
                        ("reason", json!(reason)),
                        ("tunnel", json!(fault.tunnel)),
                        ("copies", json!(copies.join(", "))),
                    ],
                ),
            )
        }
        "tunnel" => {
            let mut copies = fault.copies.clone();
            copies.sort();
            if fault.gone {
                (
                    translate(
                        locale,
                        "alert.proxied.tunnel_gone_title",
                        &[("tunnel", json!(fault.tunnel)), ("box", json!(box_name))],
                    ),
                    translate(
                        locale,
                        "alert.proxied.tunnel_gone",
                        &[
                            ("tunnel", json!(fault.tunnel)),
                            ("proxy", json!(proxy)),
                            ("box", json!(box_name)),
                            ("copies", json!(copies.join(", "))),
                        ],
                    ),
                )
            } else {
                (
                    translate(
                        locale,
                        "alert.proxied.tunnel_down_title",
                        &[("tunnel", json!(fault.tunnel))],
                    ),
                    translate(
                        locale,
                        "alert.proxied.tunnel_down",
                        &[
                            ("tunnel", json!(fault.tunnel)),
                            ("proxy", json!(proxy)),
                            ("box", json!(box_name)),
                            ("since", json!(since.format("%Y-%m-%d %H:%M").to_string())),
                            ("copies", json!(copies.join(", "))),
                        ],
                    ),
                )
            }
        }
        "copy_missing" => (
            translate(
                locale,
                "alert.proxied.copy_missing_title",
                &[("earner", json!(fault.earner)), ("box", json!(box_name))],
            ),
            translate(
                locale,
                "alert.proxied.copy_missing",
                &[
                    ("svc", json!(svc)),
                    ("proxy", json!(proxy)),
                    ("earner", json!(fault.earner)),
                    ("box", json!(box_name)),
                ],
            ),
        ),
        _ => (
            translate(
                locale,
                "alert.proxied.copy_down_title",
                &[("earner", json!(fault.earner))],
            ),
            translate(
                locale,
                "alert.proxied.copy_down",
                &[
                    ("svc", json!(svc)),
                    ("proxy", json!(proxy)),
                    ("earner", json!(fault.earner)),
                    ("since", json!(since.format("%Y-%m-%d %H:%M").to_string())),
                    ("box", json!(box_name)),
                ],
            ),
        ),
    }
}

/// Port of `app/main.py:_proxied_copy_check` (`:1195-1419`).
fn proxied_copy_check(
    jobs: &ServerJobs,
    workers: &[ParsedWorker],
    placements: &[DeploymentPlacement],
    now: DateTime<Utc>,
) -> bool {
    let proxy_infos = match jobs.store.list_proxy_infos() {
        Ok(v) => v,
        Err(err) => {
            eprintln!("Health check: proxies read failed: {err}");
            return false;
        }
    };
    let copies = match jobs.store.list_proxied_copies() {
        Ok(v) => v,
        Err(err) => {
            eprintln!("Health check: proxied_copies read failed: {err}");
            return false;
        }
    };
    let by_id: BTreeMap<i64, &ParsedWorker> = workers.iter().map(|w| (w.row.id, w)).collect();
    let proxy_map: BTreeMap<i64, _> = proxy_infos.into_iter().map(|p| (p.id, p)).collect();
    let locale = background_locale(jobs);
    let masks = device_masks(&jobs.catalog, None);
    let stored = match jobs.store.with_connection_mut(|conn| {
        let ns = NotificationStore::new(conn, &masks)?;
        ns.alert_subjects("proxied")
    }) {
        Ok(list) => list,
        Err(err) => {
            eprintln!("Health check: proxied alert subjects read failed: {err}");
            return false;
        }
    };

    let placed: BTreeSet<(String, i64)> = placements
        .iter()
        .map(|p| (p.slug.clone(), p.worker_id))
        .collect();
    let mut reported_pairs: BTreeSet<(String, i64)> = BTreeSet::new();
    for (slug, rows) in reported_by_worker(workers) {
        for (wid, _, _) in rows {
            reported_pairs.insert((slug.clone(), wid));
        }
    }

    let (account_disabled, needs_approval) = {
        let g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
        (
            g.account_disabled.keys().cloned().collect::<BTreeSet<_>>(),
            g.proxy_start_needs_approval.clone(),
        )
    };

    let mut faults: BTreeMap<String, ProxiedFault> = BTreeMap::new();
    let mut tunnel_faults: BTreeMap<String, ProxiedFault> = BTreeMap::new();
    let mut unjudged: BTreeSet<String> = BTreeSet::new();

    for copy in copies {
        let Some(proxy) = proxy_map.get(&copy.proxy_id) else {
            continue;
        };
        let proxy_state: Value = serde_json::from_str(&proxy.state_json).unwrap_or(Value::Null);
        let capped = truthy(proxy_state.get("capped_at"));
        if copy.removing_since.is_some()
            || (copy.stopped_by_cap
                && !needs_approval.contains(&(copy.proxy_id, copy.worker_id, copy.slug.clone())))
            || capped
            || account_disabled.contains(&copy.slug)
            || jobs.catalog.is_discontinued(&copy.slug)
        {
            continue;
        }
        let Some(entries) = proxied_reportable(by_id.get(&copy.worker_id)) else {
            unjudged.insert(copy.worker_id.to_string());
            continue;
        };
        let entry = entries.into_iter().find(|e| {
            e.get("proxy_id").and_then(Value::as_i64) == Some(copy.proxy_id)
                && proxied_entry_slug(e) == copy.slug
        });
        let routed = entry.is_some_and(|e| e.get("routed") == Some(&Value::Bool(true)));
        if !placed.contains(&(copy.slug.clone(), copy.worker_id))
            && !reported_pairs.contains(&(copy.slug.clone(), copy.worker_id))
            && !routed
        {
            continue;
        }
        let box_name = by_id
            .get(&copy.worker_id)
            .map(|w| w.label())
            .unwrap_or_else(|| copy.worker_id.to_string());
        let pname = proxy
            .name
            .clone()
            .unwrap_or_else(|| format!("proxy {}", copy.proxy_id));
        let svc = svc_name(jobs, &copy.slug);
        let earner = format!("{CONTAINER_PREFIX}{}-p{}", copy.slug, copy.proxy_id);
        let make_base = |what: &'static str| ProxiedFault {
            what,
            svc: svc.clone(),
            box_name: box_name.clone(),
            proxy: pname.clone(),
            earner: earner.clone(),
            created_at: Some(copy.created_at.clone()),
            tunnel: String::new(),
            gone: false,
            age: None,
            reason: String::new(),
            copies: Vec::new(),
        };

        if copy.stopped_by_cap {
            faults.insert(
                format!("{earner}@{}", copy.worker_id),
                make_base("start_needs_approval"),
            );
            continue;
        }
        let Some(entry) =
            entry.filter(|e| e.get("status").and_then(Value::as_str) != Some("missing"))
        else {
            // Skip duplicate `proxied` alert when a routed copy is already covered by `missing`
            // (`app/main.py:1300-1304`).
            let covered_by_missing = routed
                && jobs.fleet.inner.lock().ok().is_some_and(|g| {
                    g.missing_bell.get(&copy.slug).is_some_and(|m| {
                        m.everywhere == Some(true)
                            || m.boxes.is_empty()
                            || m.boxes.iter().any(|(wid, _)| *wid == copy.worker_id)
                    })
                });
            if covered_by_missing {
                continue;
            }
            faults.insert(
                format!("{earner}@{}", copy.worker_id),
                make_base("copy_missing"),
            );
            continue;
        };
        if let Some(reason) = entry
            .get("recovery_skipped")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let mut f = make_base("recovery_skipped");
            f.reason = crate::notify::reword_reason(
                Some(reason),
                entry.get("recovery_skipped_wire"),
                &locale,
            )
            .unwrap_or_else(|| reason.to_owned())
            .chars()
            .take(300)
            .collect();
            faults.insert(format!("{earner}@{}", copy.worker_id), f);
            continue;
        }
        let held = entry.get("held").and_then(Value::as_bool);
        let tunnel_status = entry
            .get("tunnel_status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if tunnel_status == "missing"
            && let Some(change) = entry.get("tunnel_change").and_then(Value::as_object)
        {
            let staged = format!("{CONTAINER_PREFIX}tunnel-p{}-next", copy.proxy_id);
            let subj = format!("{staged}@{}", copy.worker_id);
            let f = tunnel_faults.entry(subj).or_insert_with(|| {
                let mut f = make_base("tunnel_stuck");
                f.tunnel = staged;
                f.age = change.get("age_seconds").and_then(Value::as_i64);
                let raw_reason = change
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                f.reason = crate::notify::reword_reason(
                    Some(raw_reason),
                    change.get("reason_wire"),
                    &locale,
                )
                .unwrap_or_else(|| raw_reason.to_owned())
                .chars()
                .take(300)
                .collect();
                f
            });
            f.copies.push(earner);
            continue;
        }
        if tunnel_status == "missing"
            || (held == Some(false) && !matches!(tunnel_status, "running" | "restarting"))
        {
            let shared = entry.get("tunnel_shared") == Some(&Value::Bool(true))
                || tunnel_status == "missing";
            let tunnel = if shared {
                format!("{CONTAINER_PREFIX}tunnel-p{}", copy.proxy_id)
            } else {
                format!("{CONTAINER_PREFIX}tunnel-{}-p{}", copy.slug, copy.proxy_id)
            };
            let subj = format!("{tunnel}@{}", copy.worker_id);
            let f = tunnel_faults.entry(subj).or_insert_with(|| {
                let mut f = make_base("tunnel");
                f.tunnel = tunnel;
                f.gone = tunnel_status == "missing";
                f
            });
            f.copies.push(earner);
            continue;
        }
        let copy_status = entry
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if held == Some(false) && !matches!(copy_status, "running" | "restarting") {
            faults.insert(
                format!("{earner}@{}", copy.worker_id),
                make_base("copy_down"),
            );
        }
    }
    faults.extend(tunnel_faults);

    let locale = background_locale(jobs);
    let mut alerting: BTreeMap<String, (String, String)> = BTreeMap::new();
    {
        let mut g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
        for subject in faults.keys() {
            g.proxied_first_seen.entry(subject.clone()).or_insert(now);
        }
        g.proxied_first_seen.retain(|subject, _| {
            let wid = subject.rsplit_once('@').map_or("", |(_, w)| w);
            faults.contains_key(subject) || unjudged.contains(wid)
        });
        for (subject, fault) in &faults {
            let first = g.proxied_first_seen[subject];
            let created = parse_timestamp(fault.created_at.as_deref());
            let start = if let Some(c) = created
                && !matches!(fault.what, "tunnel" | "tunnel_stuck")
            {
                first.max(c)
            } else {
                first
            };
            if !stored.contains(subject) && (now - start).num_seconds() < CONTAINER_DOWN_GRACE_SECS
            {
                continue;
            }
            alerting.insert(subject.clone(), proxied_alert_text(&locale, fault, first));
        }
    }

    for subject in stored {
        let wid = subject.rsplit_once('@').map_or("", |(_, w)| w);
        if faults.contains_key(&subject) || unjudged.contains(wid) {
            continue;
        }
        let _ = jobs.store.with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.clear_alerts(Some("proxied"), Some(&subject))
        });
    }

    for (subject, (title, message)) in alerting {
        let alert_id = jobs
            .store
            .with_connection_mut(|conn| {
                let mut ns = NotificationStore::new(conn, &masks)?;
                ns.record_alert(&StoreAlert::new("proxied", &subject, &message), now)
            })
            .ok()
            .flatten();
        if let Some(alert_id) = alert_id {
            spawn_push_alert(
                jobs, "proxied", &subject, &title, &message, alert_id, None, now,
            );
        }
    }
    true
}

#[derive(Clone, Copy)]
struct StallSpec {
    share: f64,
    peer_min_bytes: f64,
    hours: i64,
}

fn stall_spec_of(data: &Value) -> Option<StallSpec> {
    let raw = data.get("docker")?.get("traffic_stall")?.as_object()?;
    let share = raw.get("share").and_then(Value::as_f64).unwrap_or(0.05);
    let peer_min = raw
        .get("peer_min_mb_per_hour")
        .and_then(Value::as_f64)
        .unwrap_or(10.0);
    let hours = raw.get("hours").and_then(Value::as_i64).unwrap_or(12);
    if !(0.0..1.0).contains(&share) || peer_min <= 0.0 || !(1..=168).contains(&hours) {
        return None;
    }
    Some(StallSpec {
        share,
        peer_min_bytes: peer_min * MB,
        hours,
    })
}

fn median_f64(mut vals: Vec<f64>) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        Some(vals[mid])
    } else {
        Some((vals[mid - 1] + vals[mid]) / 2.0)
    }
}

type StallCopyKey = (i64, String);
type StallJudgement = (BTreeMap<StallCopyKey, (f64, f64)>, BTreeSet<StallCopyKey>);

/// Port of `app/traffic_stall.py:judge`.
fn judge_stalls(rows: &[&UsageHourlyRow], spec: StallSpec, now_unix: i64) -> StallJudgement {
    let last = (now_unix.div_euclid(3600)) * 3600 - 3600;
    let window: Vec<i64> = (0..spec.hours).map(|i| last - 3600 * i).collect();
    let mut sent: BTreeMap<(i64, String), BTreeMap<i64, f64>> = BTreeMap::new();
    for r in rows {
        let Some(tx) = r.tx_bytes else {
            continue;
        };
        if r.net_seconds <= 0.0 {
            continue;
        }
        sent.entry((r.worker_id, r.container.clone()))
            .or_default()
            .insert(r.hour, (tx as f64) * 3600.0 / r.net_seconds);
    }
    let mut stalled = BTreeMap::new();
    let mut carrying = BTreeSet::new();
    for (copy, mine) in &sent {
        let peer_median = |hour: i64| -> Option<f64> {
            let others: Vec<f64> = sent
                .iter()
                .filter(|(k, _)| *k != copy)
                .filter_map(|(_, s)| s.get(&hour).copied())
                .collect();
            median_f64(others)
        };
        if let Some(&rate_last) = mine.get(&last) {
            let med = peer_median(last);
            if rate_last >= spec.peer_min_bytes
                || med.is_some_and(|m| m >= spec.peer_min_bytes && rate_last >= spec.share * m)
            {
                carrying.insert(copy.clone());
                continue;
            }
        }
        let mut medians = Vec::new();
        let mut all_stalled = true;
        for &hour in &window {
            let Some(&my_rate) = mine.get(&hour) else {
                all_stalled = false;
                break;
            };
            let Some(med) = peer_median(hour) else {
                all_stalled = false;
                break;
            };
            if med < spec.peer_min_bytes || my_rate >= spec.share * med {
                all_stalled = false;
                break;
            }
            medians.push(med);
        }
        if all_stalled && let Some(peers) = median_f64(medians) {
            let mean_sent = window.iter().map(|h| mine[h]).sum::<f64>() / (window.len() as f64);
            stalled.insert(copy.clone(), (mean_sent, peers));
        }
    }
    (stalled, carrying)
}

/// Port of `app/main.py:_traffic_stall_check` (`:1454-1531`).
fn traffic_stall_check(
    jobs: &ServerJobs,
    workers: &[ParsedWorker],
    statuses: &[WorkerStatus],
    now: DateTime<Utc>,
) {
    let specs: BTreeMap<String, StallSpec> = jobs
        .catalog
        .services()
        .iter()
        .filter(|s| !s.is_discontinued())
        .filter_map(|s| stall_spec_of(s.data()).map(|spec| (s.slug().to_owned(), spec)))
        .collect();

    let mut stalled: BTreeMap<(i64, String), (String, f64, f64, i64)> = BTreeMap::new();
    let mut carrying: BTreeSet<(i64, String)> = BTreeSet::new();
    if let Some(longest) = specs.values().map(|s| s.hours).max() {
        let last = (now.timestamp().div_euclid(3600)) * 3600 - 3600;
        if let Ok(rows) = jobs
            .store
            .get_usage_hourly_since(last - 3600 * (longest - 1))
        {
            for (slug, &spec) in &specs {
                let matching: Vec<&UsageHourlyRow> =
                    rows.iter().filter(|r| &r.slug == slug).collect();
                let (found, busy) = judge_stalls(&matching, spec, now.timestamp());
                for (copy, (sent, peers)) in found {
                    stalled.insert(copy, (slug.clone(), sent, peers, spec.hours));
                }
                carrying.extend(busy);
            }
        }
    }

    let boxes: BTreeMap<String, &ParsedWorker> =
        workers.iter().map(|w| (w.row.id.to_string(), w)).collect();
    let online: BTreeMap<String, &ParsedWorker> = boxes
        .iter()
        .filter(|(_, w)| w.online())
        .map(|(k, w)| (k.clone(), *w))
        .collect();
    let unsure: BTreeSet<String> = online
        .iter()
        .filter(|(_, w)| is_blind(&w.info) || heartbeat_partial(&w.info))
        .map(|(k, _)| k.clone())
        .collect();
    let running: BTreeMap<(i64, String), String> = statuses
        .iter()
        .filter(|s| s.status == "running")
        .map(|s| ((s.worker_id, s.name.clone()), s.slug.clone()))
        .collect();
    let listed: BTreeMap<(i64, String), String> = statuses
        .iter()
        .map(|s| ((s.worker_id, s.name.clone()), s.slug.clone()))
        .collect();
    let stopped: BTreeSet<(i64, String)> = statuses
        .iter()
        .filter(|s| matches!(s.status.as_str(), "exited" | "dead"))
        .map(|s| (s.worker_id, s.name.clone()))
        .collect();

    let locale = background_locale(jobs);
    let mb_text = |rate: f64| -> String {
        if rate < 0.1 * MB {
            translate(
                &locale,
                "alert.stall.under_tenth_mb",
                &[("mb", json!(cashpilot_i18n::decimal(&locale, 0.1, 1)))],
            )
        } else {
            translate(
                &locale,
                "alert.stall.mb",
                &[("mb", json!(cashpilot_i18n::decimal(&locale, rate / MB, 1)))],
            )
        }
    };

    let mut alerting: BTreeMap<String, (String, String)> = BTreeMap::new();
    for ((wid, container), (slug, sent, peers, hours)) in &stalled {
        if running.get(&(*wid, container.clone())) != Some(slug) {
            continue;
        }
        let wid_str = wid.to_string();
        let Some(w) = online.get(&wid_str) else {
            continue;
        };
        let name = svc_name(jobs, slug);
        let box_name = w.label();
        let title = translate(
            &locale,
            "alert.stall.title",
            &[("name", json!(name)), ("box", json!(box_name))],
        );
        let msg = translate(
            &locale,
            "alert.stall",
            &[
                ("name", json!(name)),
                ("box", json!(box_name)),
                ("sent", json!(mb_text(*sent))),
                ("hours", json!(hours)),
                ("peers", json!(mb_text(*peers))),
            ],
        );
        alerting.insert(format!("{container}@{wid}"), (title, msg));
    }

    let masks = device_masks(&jobs.catalog, None);
    let existing = jobs
        .store
        .with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.alert_subjects("stall")
        })
        .unwrap_or_default();

    for subject in existing {
        if alerting.contains_key(&subject) {
            continue;
        }
        let (container, wid_text) = subject.rsplit_once('@').unwrap_or((&subject, ""));
        if let Some(w) = boxes.get(wid_text) {
            if !online.contains_key(wid_text) || unsure.contains(wid_text) {
                continue;
            }
            let copy = (w.row.id, container.to_owned());
            if running.get(&copy).is_some_and(|s| specs.contains_key(s))
                && !carrying.contains(&copy)
            {
                continue;
            }
            if listed.get(&copy).is_some_and(|s| specs.contains_key(s))
                && !running.contains_key(&copy)
                && !stopped.contains(&copy)
            {
                continue;
            }
        }
        let _ = jobs.store.with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.clear_alerts(Some("stall"), Some(&subject))
        });
    }

    for (subject, (title, message)) in alerting {
        let mut store_alert = StoreAlert::new("stall", &subject, &message);
        store_alert.cooldown_hours = STALL_COOLDOWN_HOURS;
        let alert_id = jobs
            .store
            .with_connection_mut(|conn| {
                let mut ns = NotificationStore::new(conn, &masks)?;
                ns.record_alert(&store_alert, now)
            })
            .ok()
            .flatten();
        if let Some(alert_id) = alert_id {
            spawn_push_alert(
                jobs, "stall", &subject, &title, &message, alert_id, None, now,
            );
        }
    }
}

fn docker_reported_start(w: &ParsedWorker) -> Option<DateTime<Utc>> {
    let secs = w
        .info
        .get("docker_unreachable_for")
        .and_then(Value::as_i64)?;
    if secs < 0 {
        return None;
    }
    let at = parse_timestamp(w.row.last_heartbeat.as_deref())?;
    at.checked_sub_signed(ChronoDuration::seconds(secs))
}

fn docker_alert_text(
    locale: &str,
    name: &str,
    w: &ParsedWorker,
    since: DateTime<Utc>,
) -> (String, String) {
    let access = w.info.get("docker_access").and_then(Value::as_str);
    let (fix, cause) = match access {
        Some("socket") => (
            translate(locale, "alert.docker.fix_socket", &[]),
            String::new(),
        ),
        Some("proxy" | "proxy_and_socket") => (
            translate(locale, "alert.docker.fix_proxy", &[]),
            format!(" {}", translate(locale, "alert.docker.cause", &[])),
        ),
        _ => (
            translate(locale, "alert.docker.fix_either", &[]),
            format!(" {}", translate(locale, "alert.docker.cause", &[])),
        ),
    };
    let title = translate(locale, "alert.docker.title", &[("name", json!(name))]);
    let body = translate(
        locale,
        "alert.docker",
        &[
            ("name", json!(name)),
            ("since", json!(since.format("%Y-%m-%d %H:%M").to_string())),
            ("fix", json!(fix)),
            ("doc", json!(DOCKER_LOST_DOC)),
        ],
    );
    (title, format!("{body}{cause}"))
}

/// Port of `app/main.py:_worker_docker_check` (`:1544-1660`).
fn worker_docker_check(jobs: &ServerJobs, workers: &[ParsedWorker], now: DateTime<Utc>) {
    let masks = device_masks(&jobs.catalog, None);
    let stored_at = jobs
        .store
        .with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.alert_first_times("docker")
        })
        .unwrap_or_default();

    let mut blind: BTreeMap<String, &ParsedWorker> = BTreeMap::new();
    let mut unjudged: BTreeSet<String> = BTreeSet::new();
    for w in workers {
        let cid = w.cid();
        if !w.online() {
            unjudged.insert(cid);
        } else if w.info.get("docker_available") == Some(&Value::Bool(false)) && is_blind(&w.info) {
            blind.insert(cid, w);
        }
    }

    let locale = background_locale(jobs);
    let mut alerting: BTreeMap<String, (String, String)> = BTreeMap::new();
    {
        let mut g = jobs.fleet.inner.lock().unwrap_or_else(|e| e.into_inner());
        for (cid, w) in &blind {
            if let Some(reported) = docker_reported_start(w) {
                g.docker_first_seen.insert(cid.clone(), reported);
            } else {
                g.docker_first_seen.entry(cid.clone()).or_insert_with(|| {
                    stored_at
                        .get(cid)
                        .and_then(|s| parse_timestamp(Some(s)))
                        .map_or(now, |at| {
                            at - ChronoDuration::seconds(CONTAINER_DOWN_GRACE_SECS)
                        })
                });
            }
        }
        g.docker_first_seen
            .retain(|cid, _| blind.contains_key(cid) || unjudged.contains(cid));

        for (cid, w) in &blind {
            let first = g.docker_first_seen[cid];
            if !stored_at.contains_key(cid)
                && (now - first).num_seconds() < CONTAINER_DOWN_GRACE_SECS
            {
                continue;
            }
            let name = w.label();
            alerting.insert(cid.clone(), docker_alert_text(&locale, &name, w, first));
        }
    }

    for cid in stored_at.keys() {
        if blind.contains_key(cid) || unjudged.contains(cid) {
            continue;
        }
        let _ = jobs.store.with_connection_mut(|conn| {
            let ns = NotificationStore::new(conn, &masks)?;
            ns.clear_alerts(Some("docker"), Some(cid))
        });
    }

    for (cid, (title, message)) in alerting {
        let alert_id = jobs
            .store
            .with_connection_mut(|conn| {
                let mut ns = NotificationStore::new(conn, &masks)?;
                ns.record_alert(&StoreAlert::new("docker", &cid, &message), now)
            })
            .ok()
            .flatten();
        if let Some(alert_id) = alert_id {
            spawn_push_alert(jobs, "docker", &cid, &title, &message, alert_id, None, now);
        }
    }
}

pub async fn run_health_check(jobs: &ServerJobs) -> Outcome {
    run_health_check_at(jobs, Utc::now()).await
}

/// Deterministic entry point for tests.
pub async fn run_health_check_at(jobs: &ServerJobs, now: DateTime<Utc>) -> Outcome {
    let phase1 = {
        let _guard = jobs.fleet.account_disabled_lock.lock().await;
        let jobs = jobs.clone();
        tokio::task::spawn_blocking(move || {
            let Ok(raw_workers) = jobs.store.list_workers_full() else {
                eprintln!("Health check skipped: workers read failed");
                jobs.mark_job_error_logged(cashpilot_scheduler::Job::HealthCheck);
                return None;
            };
            let parsed: Vec<ParsedWorker> = raw_workers
                .into_iter()
                .map(ParsedWorker::from_row)
                .collect();
            let statuses = collect_parsed_statuses(&parsed);
            let disabled = account_disabled_check(&jobs, &statuses, now);
            container_down_check(&jobs, &statuses, &disabled, now);
            Some((parsed, statuses))
        })
        .await
        .ok()
        .flatten()
    };
    let Some((workers, statuses)) = phase1 else {
        return Outcome::Failed;
    };

    let jobs = jobs.clone();
    tokio::task::spawn_blocking(move || run_health_check_phase2(&jobs, workers, statuses, now))
        .await
        .unwrap_or(Outcome::Failed)
}

fn run_health_check_phase2(
    jobs: &ServerJobs,
    workers: Vec<ParsedWorker>,
    statuses: Vec<WorkerStatus>,
    now: DateTime<Utc>,
) -> Outcome {
    // Aggregate: slug -> best status (running wins); skip Android unknown.
    let mut slug_best: BTreeMap<String, String> = BTreeMap::new();
    for s in &statuses {
        if s.is_android && s.status == "unknown" {
            continue;
        }
        if slug_best.get(&s.slug).map(String::as_str) != Some("running") {
            slug_best.insert(s.slug.clone(), s.status.clone());
        }
    }

    let mut events: Vec<(String, String, String)> = Vec::new();
    for (slug, status) in &slug_best {
        if status == "running" {
            events.push((slug.clone(), "check_ok".to_owned(), String::new()));
        } else {
            events.push((slug.clone(), "check_down".to_owned(), status.clone()));
        }
    }

    let (complete, blind, partial) = fleet_inventory(&workers);
    if let Ok(mut g) = jobs.fleet.inner.lock() {
        let pair = (
            blind.iter().map(|w| w.label()).collect::<BTreeSet<_>>(),
            partial.iter().map(|w| w.label()).collect::<BTreeSet<_>>(),
        );
        if g.blind_workers_logged.as_ref() != Some(&pair) {
            if !pair.0.is_empty() || !pair.1.is_empty() {
                eprintln!(
                    "Fleet inventory incomplete: blind={:?} partial={:?}",
                    pair.0, pair.1
                );
            }
            g.blind_workers_logged = Some(pair);
        }
    }

    // Read only the deployment columns needed by health_check (`slug`, `status`, `deployed_at`),
    // so an unrelated column (e.g. non-text `container_id`) cannot silence downstream checks.
    let deployments_res: Result<Vec<DeploymentRow>, _> = jobs.store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT slug, COALESCE(status, ''), deployed_at FROM deployments ORDER BY slug",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(DeploymentRow {
                slug: r.get(0)?,
                status: r.get(1)?,
                deployed_at: r.get(2)?,
                container_id: String::new(),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    });
    let mut had_error = false;
    let deployments = match deployments_res {
        Ok(d) => Some(d),
        Err(_) => {
            eprintln!("Health check: deployments read failed");
            had_error = true;
            None
        }
    };
    if complete && let Some(deps) = &deployments {
        for d in deps {
            if d.status == "external" || slug_best.contains_key(&d.slug) {
                continue;
            }
            events.push((
                d.slug.clone(),
                "check_down".to_owned(),
                "missing from heartbeat".to_owned(),
            ));
        }
    }

    if jobs.store.record_health_events(&events).is_err() {
        eprintln!("Health check: health_events write failed");
        had_error = true;
    }

    match jobs.store.list_deployment_placements() {
        Ok(placements) => {
            if let Some(deps) = &deployments {
                missing_deployment_check(jobs, &workers, deps, &placements, now);
            }
            if !proxied_copy_check(jobs, &workers, &placements, now) {
                had_error = true;
            }
        }
        Err(_) => {
            eprintln!("Health check: placements read failed");
            had_error = true;
        }
    }
    // Stall and Docker checks do not depend on deployments or placements; always run them.
    traffic_stall_check(jobs, &workers, &statuses, now);
    worker_docker_check(jobs, &workers, now);

    if had_error {
        jobs.mark_job_error_logged(cashpilot_scheduler::Job::HealthCheck);
        Outcome::Failed
    } else {
        Outcome::Success
    }
}
