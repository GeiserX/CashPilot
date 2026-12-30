use super::{Changes, nonempty, now, rows, timestamp};
use chrono::TimeDelta;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Server<'a> {
    pub id: i64,
    pub android: bool,
    pub state_id: Option<&'a str>,
    name: String,
    online: bool,
    status: &'a str,
    worker: &'a Value,
}

// Input is the decoded, synthetic heartbeat. Keep offline reports and choose the
// best status independently of the last known state fingerprint.
pub(super) fn servers<'a>(f: &'a Value, slug: &str) -> Vec<Server<'a>> {
    let mut result = Vec::new();
    for w in rows(&f["workers"]) {
        let Some(id) = w["id"].as_i64() else { continue };
        let info = &w["system_info"];
        let android = info["device_type"] == "android"
            || nonempty(&info["os"]).is_some_and(|os| os.trim().eq_ignore_ascii_case("android"));
        let containers = rows(&w["containers"]);
        let mut status = None;
        let mut state_id = None;
        if android {
            for app in rows(&w["apps"]).iter().filter(|a| a["slug"] == slug) {
                let seen = match app["running"].as_bool() {
                    Some(true) => "running",
                    Some(false) => "stopped",
                    None => "unknown",
                };
                if status.is_none() || seen == "running" {
                    status = Some(seen);
                }
            }
        } else {
            state_id = containers
                .iter()
                .rev()
                .filter(|c| c["slug"] == slug)
                .find_map(|c| nonempty(&c["state_id"]));
            let routed = rows(&info["proxied"])
                .iter()
                .filter(|c| c["routed"] == true);
            for c in containers
                .iter()
                .chain(routed)
                .filter(|c| c["slug"] == slug && c["status"] != "missing")
            {
                let seen = nonempty(&c["status"]).unwrap_or("unknown");
                if status.is_none() || seen == "running" {
                    status = Some(seen);
                }
            }
        }
        if let Some(status) = status {
            result.push(Server {
                id,
                android,
                state_id,
                status,
                worker: w,
                name: nonempty(&w["name"]).map_or_else(|| id.to_string(), str::to_owned),
                online: w["status"] == "online",
            });
        }
    }
    result.sort_by_cached_key(|s| s.name.to_lowercase());
    result
}

pub(super) fn critical(service: &Value) -> Vec<Value> {
    rows(&service["docker"]["critical_volumes"]).iter().filter_map(|v| {
        let target = nonempty(&v["target"])?;
        Some(json!({"target":target,"holds":nonempty(&v["holds"]).unwrap_or("Irreplaceable service state.")}))
    }).collect()
}

fn backup(f: &Value, slug: &str, hosts: &[Server<'_>], changes: &Changes) -> Value {
    let now = now(f);
    let mut boxes = Vec::new();
    for host in hosts.iter().filter(|h| !h.android) {
        let record = match changes.get(&(slug.to_owned(), host.id)) {
            Some(change) => change.as_ref(),
            None => rows(&f["confirmations"])
                .iter()
                .find(|c| c["slug"] == slug && c["worker_id"] == host.id),
        };
        let state = match record {
            None => "none",
            Some(r) if host.state_id.is_some() && r["state_id"].is_null() => "recheck",
            Some(r) if host.state_id.is_some() && host.state_id != r["state_id"].as_str() => {
                "changed"
            }
            Some(r)
                if timestamp(&r["confirmed_at"])
                    .is_none_or(|at| now - at > TimeDelta::days(183)) =>
            {
                "expired"
            }
            Some(_) => "confirmed",
        };
        boxes.push(json!({
            "worker_id":host.id,"name":host.name,"online":host.online,"state":state,
            "confirmed_at":record.and_then(|r|r["confirmed_at"].as_str()),
            "method":record.and_then(|r|r["method"].as_str()),"tracks_changes":host.state_id.is_some()
        }));
    }
    let confirmed = !boxes.is_empty() && boxes.iter().all(|b| b["state"] == "confirmed");
    json!({"boxes":boxes,"confirmed":confirmed})
}

fn trimmed(v: &Value) -> Option<&str> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn readable(payout: &Value) -> bool {
    match payout["model"].as_str() {
        Some("external") => payout["address_read"].is_object(),
        Some("minted") => payout["address_file"].is_object(),
        _ => false,
    }
}

/// The address nobody owns. A Mysterium node names it when no payout address is set, and
/// what is sent there is lost.
fn is_zero(label: &str) -> bool {
    let digits = label.strip_prefix("0x").or(label.strip_prefix("0X"));
    digits.is_some_and(|d| d.len() == 40 && d.bytes().all(|b| b == b'0'))
}

// A present but empty record and an absent record have different meanings.
// Only pre-extracted synthetic public labels are accepted here.
fn address_view(
    targets: &BTreeSet<i64>,
    payout: &Value,
    model: &str,
    slug: &str,
    hosts: &[Server<'_>],
    deployment: &Value,
    settings: Option<&Value>,
) -> Value {
    let env = nonempty(&payout["address_env"]).is_some();
    let source = nonempty(&payout["address_source"]).unwrap_or(if env { "env" } else { "" });
    let mut by_address: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut empty = Vec::new();
    let mut unread = false;
    let mut missing = false;
    let mut unchecked = None;
    let external = model == "external";
    if external && source == "collector" {
        if settings.is_some_and(Value::is_null) {
            unchecked = Some("settings");
        } else if let Some(label) =
            settings.and_then(|cfg| trimmed(&cfg[format!("{slug}_address")])).filter(|a| !is_zero(a))
        {
            by_address.insert(label, Vec::new());
        } else {
            missing = true;
        }
    } else if external || model == "minted" {
        let readable = readable(payout);
        for host in hosts {
            if host.android {
                continue;
            }
            if external && env {
                match host.worker["records"].get(slug) {
                    None => unread = true,
                    Some(value) => match trimmed(value).filter(|a| !is_zero(a)) {
                        Some(label) => by_address.entry(label).or_default().push(&host.name),
                        None => empty.push(host.name.as_str()),
                    },
                }
                continue;
            }
            let mut labels = BTreeSet::new();
            let mut unset = false;
            if external && payout["recorded_address"] == true {
                if let Some(label) = nonempty(&host.worker["records"][slug]) {
                    labels.insert(label);
                }
            } else if readable && targets.contains(&host.id) {
                for row in rows(&host.worker["reads"]) {
                    if row["slug"] == slug
                        && !row["error"].as_bool().unwrap_or(false)
                        && nonempty(&row["error"]).is_none()
                        && let Some(label) = nonempty(&row["address"])
                    {
                        if is_zero(label) {
                            unset = true;
                        } else {
                            labels.insert(label);
                        }
                    }
                }
            }
            // The node answered, and its answer is that no address is set.
            if external && unset {
                empty.push(host.name.as_str());
            } else {
                unread |= labels.is_empty();
            }
            for label in labels {
                by_address.entry(label).or_default().push(&host.name);
            }
        }
        if external && source == "env" {
            if by_address.is_empty() && empty.is_empty() {
                if env
                    && let Some(label) = trimmed(&deployment["address"]).filter(|a| !is_zero(a))
                {
                    by_address.insert(label, Vec::new());
                }
                missing = by_address.is_empty();
            } else {
                missing = !empty.is_empty();
            }
            if unread && (!by_address.is_empty() || !empty.is_empty()) {
                unchecked = Some("record");
            }
        } else if external {
            missing = !empty.is_empty();
            if unread
                || (by_address.is_empty() && !missing)
                || hosts.iter().any(|s| s.android)
            {
                unchecked = Some(if source == "app" { "app" } else { "outside" });
            }
        }
    }
    let addresses: Vec<_> = by_address
        .into_iter()
        .map(|(label, mut names)| {
            names.sort_unstable();
            json!({"address":label,"servers":names})
        })
        .collect();
    let mut view = json!({
        "address":(addresses.len()==1).then(||&addresses[0]["address"]),
        "addresses":addresses, "address_missing":missing, "address_unchecked":unchecked
    });
    if external && !hosts.is_empty() && (source == "env" || missing) {
        empty.sort_unstable();
        view["address_missing_on"] = json!(empty);
    }
    view
}

/// Build the registry from synthetic records alone, without HTTP or mutable state.
pub fn registry(f: &Value) -> Value {
    with_changes(f, &Changes::new())
}

pub(super) fn with_changes(f: &Value, changes: &Changes) -> Value {
    let unknown = f.get("workers").is_some_and(Value::is_null);
    // One running readable service selects a worker. Its observation batch
    // may also describe other readable services that it reported.
    let mut targets = BTreeSet::new();
    let mut placed = Vec::new();
    for service in rows(&f["services"]) {
        let Some(slug) = nonempty(&service["slug"]) else {
            continue;
        };
        let hosts = servers(f, slug);
        if readable(&service["payout"]) {
            targets.extend(
                hosts
                    .iter()
                    .filter(|h| h.online && !h.android && h.status == "running")
                    .map(|h| h.id),
            );
        }
        placed.push((service, slug, hosts));
    }
    let mut entries = Vec::new();
    for (service, slug, hosts) in placed {
        let p = &service["payout"];
        let model = p["model"]
            .as_str()
            .filter(|value| matches!(*value, "external" | "internal" | "minted"))
            .unwrap_or("unknown");
        let deployment = rows(&f["deployments"]).iter().find(|d| d["slug"] == slug);
        let recorded = deployment.is_some();
        let tracked_only = deployment.is_some_and(|d| d["status"] == "external");
        let deployed = if unknown {
            recorded && !tracked_only
        } else {
            !hosts.is_empty()
        };
        let runs: Vec<_> = hosts
            .iter()
            .map(|s| json!({"name":s.name,"status":s.status,"online":s.online}))
            .collect();
        let volumes = critical(service);
        let backup = (deployed && !volumes.is_empty()).then(|| backup(f, slug, &hosts, changes));
        let view = address_view(
            &targets,
            p,
            model,
            slug,
            &hosts,
            deployment.unwrap_or(&Value::Null),
            f.get("config"),
        );
        let mut row = json!({
            "slug":slug,"name":nonempty(&service["name"]).unwrap_or(slug),
            "category":service["category"].as_str(),"deployed":deployed,"recorded":recorded,
            "runs_on":runs,"model":model,"chain":p["chain"].as_str(),
            "address_env":nonempty(&p["address_env"]),"address_source":p["address_source"].as_str(),
            "notes":p["notes"].as_str(),"critical_state":volumes,"tracked_only":tracked_only,
            "runs_on_unknown":unknown,"backup":backup
        });
        if let (Value::Object(fields), Value::Object(addresses)) = (&mut row, view) {
            fields.extend(addresses);
        }
        entries.push(row);
    }
    entries.sort_by_cached_key(|e| {
        (
            e["deployed"] != true && e["recorded"] != true,
            e["name"].as_str().unwrap_or_default().to_lowercase(),
        )
    });
    let count = |test: fn(&Value) -> bool| entries.iter().filter(|e| test(e)).count();
    json!({"entries":entries,"summary":{
        "total":entries.len(),
        "deployed":count(|e|e["deployed"]==true),
        "needs_an_address":count(|e|e["deployed"]==true && e["address_missing"]==true),
        "recorded_not_running":count(|e|e["recorded"]==true && e["deployed"]!=true && e["tracked_only"]!=true),
        "unclassified":count(|e|e["model"]=="unknown"),
        "holding_irreplaceable_state":count(|e|!e["backup"].is_null() && e["backup"]["confirmed"]!=true)
    }})
}
