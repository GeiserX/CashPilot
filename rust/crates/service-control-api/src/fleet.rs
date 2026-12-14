use chrono::NaiveDateTime;
use serde_json::{Value, json};

use crate::{Result, error};

pub(crate) const PENDING: &str = "The worker has not confirmed yet. CashPilot asks it again with each of its heartbeats and drops the copy once it confirms.";
const UNKNOWN: &str = "CashPilot could not check whether every recorded deployment still runs. Reload the page to try again.";

pub(crate) fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub fn decode_workers(input: &Value) -> Vec<Value> {
    let mut workers = Vec::new();
    for mut worker in rows(&input["workers"])
        .iter()
        .filter(|w| w.is_object())
        .cloned()
    {
        for key in ["system_info", "containers", "apps"] {
            if let Some(text) = worker[key].as_str() {
                worker[key] = serde_json::from_str(text).unwrap_or_default();
            }
        }
        workers.push(worker);
    }
    workers
}

fn android(info: &Value) -> bool {
    info["device_type"] == "android"
        || info["os"]
            .as_str()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("android"))
}

pub(crate) fn has_url(worker: &Value) -> bool {
    worker["url"].as_str().is_some_and(|s| !s.is_empty())
}

pub fn resolve_worker_id(workers: &[Value], requested: Option<i64>) -> Result<i64> {
    if let Some(id) = requested {
        return Ok(id);
    }
    let mut candidates = workers
        .iter()
        .filter(|w| {
            w["status"] == "online" && has_url(w) && w["system_info"]["device_type"] != "desktop"
        })
        .filter_map(|w| w["id"].as_i64());
    let first = candidates
        .next()
        .ok_or_else(|| error(503, "No workers online that can receive commands"))?;
    if candidates.next().is_some() {
        return Err(error(
            400,
            "worker_id is required (multiple workers online)",
        ));
    }
    Ok(first)
}

fn fence(container: &Value, iso: &Value) -> Option<bool> {
    let network = container["network"].as_str()?;
    let mode = iso["mode"].as_str()?;
    if network != "cashpilot-isolated" {
        return Some(mode == "operator" && iso["network"] == network);
    }
    if mode != "on" {
        return Some(false);
    }
    match iso["fence"]["state"].as_str() {
        None | Some("n/a") => None,
        Some(state) => Some(state == "applied"),
    }
}

fn runtime(container: &Value, info: &Value) -> Option<&'static str> {
    let name = container["runtime"].as_str().filter(|s| !s.is_empty())?;
    let gvisor = rows(&info["layers"]["runtimes"])
        .iter()
        .find(|fact| fact["name"] == name)
        .map_or_else(|| name.starts_with("runsc"), |fact| fact["gvisor"] == true);
    Some(if gvisor { "gvisor" } else { "runc" })
}

fn held(container: &Value) -> Value {
    static REASONS: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("held.json")).expect("English reason templates")
    });
    let wire = &container["held_reason"];
    let params = &wire["params"];
    let code = wire["code"].as_str().unwrap_or_default();
    if let Some(template) = REASONS[code].as_str()
        && params
            .as_object()
            .is_some_and(|p| p.values().all(|v| v.is_string() || v.is_number()))
        && template.split('{').skip(1).all(|s| {
            s.split_once('}')
                .is_some_and(|(key, _)| params.get(key).is_some())
        })
    {
        return json!(cashpilot_i18n::format_message("en", template, params));
    }
    container["held"].clone()
}

fn default(row: &Value, key: &str, fallback: Value) -> Value {
    row.get(key).cloned().unwrap_or(fallback)
}

/// Project decoded heartbeat rows in worker order. Copy only the public fields.
pub fn statuses(workers: &[Value]) -> Vec<Value> {
    let mut out = vec![];
    for worker in workers.iter().filter(|w| w["status"] == "online") {
        let info = &worker["system_info"];
        let name = default(worker, "name", json!("worker"));
        if android(info) {
            for app in rows(&worker["apps"]) {
                let Some(slug) = app["slug"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let status = match app["running"].as_bool() {
                    None => "unknown",
                    Some(true) => "running",
                    Some(false) => "stopped",
                };
                out.push(json!({"slug":slug,"name":slug,"status":status,"image":"","cpu_percent":0,"memory_mb":0,
                    "category":"","deployed_by":name,"_node":name,"_worker_id":worker["id"],"_has_docker":false,
                    "_is_android":true,"_net_tx_24h":default(app,"net_tx_24h",json!(0)),
                    "_net_rx_24h":default(app,"net_rx_24h",json!(0))}));
            }
            continue;
        }
        let desktop = info["device_type"] == "desktop";
        let docker = info["docker_available"] == true;
        let commands = if desktop { has_url(worker) } else { docker };
        let direct = rows(&worker["containers"]).iter().map(|c| (c, false));
        let routed = rows(&info["proxied"])
            .iter()
            .filter(|e| e["routed"] == true)
            .map(|e| (e, true));
        for (c, route) in direct.chain(routed) {
            let Some(slug) = c["slug"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let mut row = json!({"slug":slug,"category":"","deployed_by":name,"instance":1,
                "net_rx_bytes":c["net_rx_bytes"],"net_tx_bytes":c["net_tx_bytes"],"_arch":info["arch"],
                "_node":name,"_worker_id":worker["id"],"_has_docker":docker,"_can_command":commands,
                "_desktop_report_only":desktop && !commands,"_is_android":false});
            if route {
                for (key, fallback) in [("name", slug), ("status", "unknown"), ("image", "")] {
                    row[key] = json!(
                        c[key]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(fallback)
                    );
                }
                row["cpu_percent"] = c["cpu_percent"].clone();
                row["memory_mb"] = c["memory_mb"].clone();
                row["route"] = json!({"proxy_id":c["proxy_id"],"exit_ip":c["exit_ip"],"exit_country":c["exit_country"],
                    "tunnel_status":c["tunnel_status"],"held":c["held"]});
            } else {
                row["name"] = default(c, "name", json!(slug));
                row["status"] = default(c, "status", json!("unknown"));
                row["image"] = default(c, "image", json!(""));
                row["cpu_percent"] = default(c, "cpu_percent", json!(0));
                row["memory_mb"] = default(c, "memory_mb", json!(0));
                if c["deployed_by"].as_str().is_some_and(|s| !s.is_empty()) {
                    row["deployed_by"] = c["deployed_by"].clone()
                }
                row["instance"] = json!(c["instance"].as_i64().filter(|n| *n != 0).unwrap_or(1));
                for key in [
                    "advertised_address",
                    "finished_at",
                    "exit_code",
                    "restart_policy",
                    "fatal",
                    "fatal_at",
                    "shape",
                ] {
                    row[key] = c[key].clone();
                }
                row["held"] = held(c);
                row["_isolation_mode"] = info["isolation"]["mode"].clone();
                row["_layers"] =
                    json!({"runtime":runtime(c,info),"fence":fence(c,&info["isolation"])});
            }
            out.push(row);
        }
    }
    out
}

fn time(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    let text = v.as_str()?.get(..19)?.replace('T', " ");
    NaiveDateTime::parse_from_str(&text, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|t| t.and_utc().timestamp())
}

fn reports(worker: &Value, slug: &str) -> bool {
    let info = &worker["system_info"];
    if android(info) {
        return rows(&worker["apps"]).iter().any(|a| a["slug"] == slug);
    }
    rows(&worker["containers"])
        .iter()
        .chain(
            rows(&info["proxied"])
                .iter()
                .filter(|c| c["routed"] == true),
        )
        .any(|c| c["slug"] == slug && c["status"] != "missing")
}

fn blind(info: &Value) -> bool {
    !android(info) && info["device_type"] != "desktop" && info["docker_available"] != true
}

fn incomplete(worker: &Value) -> bool {
    let info = &worker["system_info"];
    if worker["status"] != "online" || android(info) {
        return false;
    }
    if info["docker_available"] != true {
        return blind(info);
    }
    let listed = info["containers_listed"] == true
        || (info["containers_listed"].is_null() && !rows(&worker["containers"]).is_empty());
    !listed
        || info["proxied_listed"] == false
        || info["routes_read"] == false
        || info.get("proxied").is_some_and(Value::is_null)
}

fn check_inventory(worker: &Value, slug: &str, now: i64, stamps: [Option<i64>; 2]) -> Result<()> {
    let info = &worker["system_info"];
    if android(info) || info["device_type"] == "desktop" {
        return Ok(());
    }
    let online = worker["status"] == "online";
    if online && blind(info) {
        let name = worker_name(worker);
        return Err(error(
            409,
            format!(
                "{name} cannot read Docker right now, so CashPilot cannot tell whether {slug} runs there."
            ),
        ));
    }
    let seen = time(&worker["last_heartbeat"]).ok_or_else(|| error(409, UNKNOWN))?;
    if (online && seen < now.saturating_sub(180))
        || !info["proxied"].is_array()
        || [
            "docker_available",
            "containers_listed",
            "proxied_listed",
            "routes_read",
        ]
        .iter()
        .any(|&key| info[key] != true)
        || stamps
            .into_iter()
            .flatten()
            .any(|stamp| seen <= stamp || now.saturating_sub(stamp) < 1800)
    {
        return Err(error(409, UNKNOWN));
    }
    Ok(())
}

fn worker_name(w: &Value) -> String {
    w["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| w["id"].to_string())
}

fn route(record: &Value) -> Option<i64> {
    record["route"]["proxy_id"].as_i64().filter(|id| *id > 0)
}

#[derive(Clone, Default)]
pub struct Records {
    pub deployments: Vec<Value>,
    pub placements: Vec<Value>,
    pub copies: Vec<Value>,
    pub health_events: Vec<Value>,
    pub audits: Vec<Value>,
    pub stops: Vec<Value>,
    // Only suppress the report that was present when removal succeeded.
    removed: Vec<(i64, String, Value, Value)>,
}

impl Records {
    pub fn new(input: &Value) -> Self {
        Self {
            deployments: rows(&input["deployments"]).to_vec(),
            placements: rows(&input["placements"]).to_vec(),
            copies: rows(&input["proxied_copies"]).to_vec(),
            ..Self::default()
        }
    }

    pub(crate) fn apply_removals(&mut self, workers: &mut [Value]) {
        // Apply removals in order. Each saved list includes the effects of
        // earlier removals. A fresh heartbeat supersedes the old observation.
        self.removed.retain(|(id, slug, stamp, list)| {
            let Some(worker) = workers.iter_mut().find(|w| w["id"] == *id) else {
                return true;
            };
            if &worker["last_heartbeat"] != stamp || &worker["containers"] != list {
                return false;
            }
            if let Some(containers) = worker.get_mut("containers").and_then(Value::as_array_mut) {
                containers.retain(|c| c["slug"] != slug.as_str());
            }
            true
        });
    }

    pub(crate) fn was_removed(&self, id: i64, slug: &str) -> bool {
        self.removed
            .iter()
            .any(|(wid, s, _, _)| *wid == id && s == slug)
    }

    pub(crate) fn removed(&mut self, worker: &Value, id: i64, slug: &str) {
        self.removed.push((
            id,
            slug.to_owned(),
            worker["last_heartbeat"].clone(),
            worker["containers"].clone(),
        ));
    }

    pub(crate) fn route_on(&self, worker: &Value, id: i64, slug: &str) -> Option<i64> {
        if let Some(spec) = self
            .placements
            .iter()
            .find(|s| s["slug"] == slug && s["worker_id"] == id)
        {
            return route(spec);
        }
        let deployment = self.deployments.iter().find(|s| s["slug"] == slug)?;
        let full = deployment["container_id"].as_str()?;
        rows(&worker["containers"])
            .iter()
            .any(|c| {
                c["slug"] == slug
                    && c["container_id"]
                        .as_str()
                        .is_some_and(|s| s.len() >= 12 && full.starts_with(s))
            })
            .then(|| route(deployment))
            .flatten()
    }

    pub(crate) fn drop_record(&mut self, workers: &[Value], slug: &str, worker: Option<i64>) {
        self.placements
            .retain(|s| s["slug"] != slug || worker.is_some_and(|id| s["worker_id"] != id));
        if let Some(id) = worker
            && (self.placements.iter().any(|s| s["slug"] == slug)
                || workers.iter().any(|w| {
                    w["id"] != id
                        && (blind(&w["system_info"])
                            || rows(&w["containers"]).iter().any(|c| c["slug"] == slug))
                }))
        {
            return;
        }
        self.deployments.retain(|s| s["slug"] != slug);
    }

    /// Only discard a missing deployment after checking the exact scope of
    /// reports, outstanding moves, inventory timestamps and proxy ownership.
    pub fn forget(
        &mut self,
        input: &Value,
        workers: &[Value],
        slug: &str,
        worker: Option<i64>,
    ) -> Result<()> {
        let placements: Vec<_> = self
            .placements
            .iter()
            .filter(|s| s["slug"] == slug)
            .collect();
        let deployment = self.deployments.iter().find(|d| d["slug"] == slug);
        let managed = deployment.is_some_and(|d| d["status"] != "external");
        let legacy = managed && placements.is_empty();
        let mut running: Vec<_> = workers.iter().filter(|w| reports(w, slug)).collect();
        if let Some(id) = worker
            && running.iter().any(|w| w["id"] == id)
        {
            return Err(error(
                409,
                format!("{slug} still runs on that box. Remove it there instead."),
            ));
        }
        let all = worker.is_none() || legacy;
        if all && !running.is_empty() {
            running.sort_by_key(|w| worker_name(w).to_lowercase());
            let names = running
                .into_iter()
                .map(worker_name)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(error(
                409,
                format!("{slug} still runs on {names}. Remove it there instead."),
            ));
        }
        if rows(&input["deploy_locks"])
            .iter()
            .any(|l| l["slug"] == slug && (all || l["worker_id"].as_i64() == worker))
        {
            return Err(error(409, UNKNOWN));
        }
        let now = time(&input["now"]).unwrap_or(0);
        let deployed = deployment
            .filter(|_| managed && all)
            .and_then(|d| time(&d["deployed_at"]));
        for w in workers {
            if !all && w["id"].as_i64() != worker {
                continue;
            }
            if rows(&w["system_info"]["proxied"])
                .iter()
                .any(|e| e["slug"] == slug && e["routed_move"] == true)
            {
                return Err(error(409, UNKNOWN));
            }
            let spec = placements.iter().find(|s| s["worker_id"] == w["id"]);
            if !legacy && worker.is_none() && spec.is_none() {
                continue;
            }
            check_inventory(
                w,
                slug,
                now,
                [deployed, spec.and_then(|s| time(&s["deployed_at"]))],
            )?;
        }
        if (worker.is_none()
            && (managed || !placements.is_empty())
            && workers.iter().any(incomplete))
            || input["snapshot_changed"] == true
        {
            return Err(error(409, UNKNOWN));
        }
        for copy in self.copies.iter().filter(|c| {
            c["slug"] == slug
                && (placements.is_empty() || worker.is_none() || c["worker_id"].as_i64() == worker)
        }) {
            if !copy["removing_since"].is_null() {
                return Err(error(409, PENDING));
            }
            let record = if placements.is_empty() {
                deployment
            } else {
                placements
                    .iter()
                    .copied()
                    .find(|s| s["worker_id"] == copy["worker_id"])
            };
            if record
                .and_then(route)
                .is_some_and(|id| copy["proxy_id"] == id)
            {
                return Err(error(
                    409,
                    "Remove the copies running through this proxy first",
                ));
            }
        }
        self.drop_record(workers, slug, worker);
        Ok(())
    }
}
