use crate::{collectors, custom, list, present, string};
use cashpilot_catalog::Catalog;
use indexmap::IndexMap;
use serde_json::{Value, json};

fn status(copy: &Value) -> &str {
    copy["status"].as_str().unwrap_or("unknown")
}

fn priority(state: &str) -> u8 {
    match state {
        "running" => 0,
        "restarting" => 1,
        "exited" | "stopped" => 2,
        "created" => 3,
        "dead" => 4,
        "unknown" => 5,
        _ => 9,
    }
}

fn stats(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|v| v.is_finite())
}

fn image_for<'a>(copy: &Value, images: &'a Value) -> Option<&'a str> {
    images[copy["_worker_id"].to_string()].as_str()
}

fn instance(copy: &Value, images: &Value, show_route: bool) -> Value {
    let android = copy["_is_android"] == true;
    let unmanaged = copy["deployed_by"] == "external";
    let mut detail = json!({
        "node":copy["_node"].as_str().unwrap_or("unknown"), "worker_id":copy["_worker_id"],
        "status":status(copy), "cpu":stats(&copy["cpu_percent"]).map(|v| format!("{v:.2}")),
        "memory":stats(&copy["memory_mb"]).map(|v| format!("{v:.1} MB")),
        "container_name":string(&copy["name"]), "has_docker":copy["_has_docker"] == true,
        "can_command":copy["_can_command"] == true, "desktop_report_only":copy["_desktop_report_only"] == true,
        "is_android":android, "unmanaged":unmanaged, "instance":copy["instance"].as_u64().filter(|&i| i != 0).unwrap_or(1),
        "custom_image":image_for(copy, images), "hints":list(&copy["hints"]), "fatal":copy["fatal"],
        "held":copy["held"], "layers":if unmanaged { &Value::Null } else { &copy["_layers"] }
    });
    if show_route && present(&copy["route"]) {
        detail["route"] = copy["route"].clone();
    }
    if android {
        for field in ["net_tx_24h", "net_rx_24h"] {
            detail[field] = copy.get(format!("_{field}")).cloned().unwrap_or(0.into());
        }
    }
    detail
}

// Synthetic inventory times are UTC Unix seconds. An incomplete online host
// prevents a missing verdict even if a different host was the recorded target.
fn missing(deployment: &Value, fixture: &Value) -> bool {
    let (Some(now), Some(started)) = (fixture["now"].as_i64(), deployment["deployed_at"].as_i64())
    else {
        return false;
    };
    let inventories = list(&fixture["inventories"]);
    let grace = now.saturating_sub(1800);
    let cutoff = now.saturating_sub(180);
    if started > grace
        || inventories.is_empty()
        || inventories.iter().any(|host| {
            host["online"] == true
                && (host["complete"] != true
                    || (host["seen_at"].as_i64().is_some_and(|t| t >= cutoff)
                        && list(&host["routed_moves"]).contains(&deployment["slug"])))
        })
    {
        return false;
    }
    let confirmed = |host: &Value, placed: i64| {
        placed <= grace
            && host["online"] == true
            && host["complete"] == true
            && host["seen_at"]
                .as_i64()
                .is_some_and(|t| t >= cutoff && t > placed.max(started))
    };
    let mut placements = list(&fixture["placements"])
        .iter()
        .filter(|p| p["slug"] == deployment["slug"])
        .peekable();
    if placements.peek().is_none() {
        return inventories.iter().all(|host| confirmed(host, started));
    }
    placements.all(|p| {
        p["deployed_at"].as_i64().is_some_and(|at| {
            inventories
                .iter()
                .any(|host| host["worker_id"] == p["worker_id"] && confirmed(host, at))
        })
    })
}

fn row_metadata(
    slug: &str,
    catalog: &Catalog,
    svc: &Value,
    fixture: &Value,
    external: bool,
    disabled: bool,
) -> Value {
    let is_dead = catalog.is_discontinued(slug);
    let earnings = list(&fixture["earnings"])
        .iter()
        .rfind(|r| r["platform"] == slug);
    let health = list(&fixture["health"])
        .iter()
        .rfind(|r| !external && r["slug"] == slug)
        .unwrap_or(&Value::Null);
    let crashes = health["crashes"].as_u64().unwrap_or(0);
    let mut alert = false;
    let mut notice = "";
    for a in list(&fixture["alerts"])
        .iter()
        .filter(|a| a["platform"] == slug)
    {
        match a["kind"].as_str().unwrap_or("collector") {
            "collector" => alert = true,
            "notice" => notice = string(&a["error"]),
            _ => {}
        }
    }
    let mut row = json!({
        "slug":slug, "name":svc["name"].as_str().unwrap_or(slug),
        "balance":earnings.map(|e| &e["balance"]), "balance_known":earnings.is_some(),
        "currency":earnings.and_then(|e| e["currency"].as_str()).unwrap_or("USD"),
        "health_score":health["score"], "uptime_pct":health["uptime_pct"],
        "restarts_7d":health["restarts"].as_u64().unwrap_or(0), "crashes_7d":crashes, "unstable":crashes >= 3,
        "discontinued":is_dead,
        "collector_disconnected":!is_dead && alert && !disabled,
        "collector_needs_setup":!is_dead && !alert && collectors::needs_setup(slug, catalog, fixture),
        "account_disabled":!is_dead && disabled,
        "collector_notice":if is_dead { "" } else { notice }
    });
    if svc.is_object() {
        if present(&svc["cashout"]) {
            row["cashout"] = svc["cashout"].clone();
        }
        if present(&svc["referral"]) {
            row["referral_url"] = string(&svc["referral"]["signup_url"]).into();
        }
        row["website"] = string(&svc["website"]).into();
        row["support_url"] = string(&svc["support_url"]).into();
    }
    row
}

fn aggregate(
    row: &mut Value,
    copies: &[&Value],
    images: &Value,
    wanted: &str,
    fallback_category: &str,
    custom: bool,
    show_route: bool,
) {
    let mut details = Vec::with_capacity(copies.len());
    let (mut cpu, mut memory, mut measured) = (0.0, 0.0, 0);
    let mut outdated = false;
    for &copy in copies {
        details.push(instance(copy, images, show_route));
        if let (Some(c), Some(m)) = (stats(&copy["cpu_percent"]), stats(&copy["memory_mb"])) {
            cpu += c;
            memory += m;
            measured += 1;
        }
        let target = image_for(copy, images)
            .filter(|s| !s.is_empty())
            .unwrap_or(wanted);
        outdated |= custom::outdated(string(&copy["image"]), target, custom);
    }
    details.sort_by(|a, b| {
        let (a, b) = (string(&a["node"]), string(&b["node"]));
        (a != "local", a).cmp(&(b != "local", b))
    });
    row["container_status"] = copies
        .iter()
        .map(|c| status(c))
        .min_by_key(|s| priority(s))
        .unwrap_or("unknown")
        .into();
    row["unmanaged"] = copies.iter().all(|c| c["deployed_by"] == "external").into();
    row["cpu"] = json!((measured != 0).then(|| format!("{cpu:.2}")));
    row["memory"] = json!((measured != 0).then(|| format!("{memory:.1} MB")));
    row["stats_unknown"] = (copies.len() - measured).into();
    row["instances"] = copies.len().into();
    row["instance_details"] = Value::Array(details);
    let is_dead = row["discontinued"] == true;
    row["image"] = string(&copies[0]["image"]).into();
    row["image_outdated"] = (!is_dead && outdated).into();
    let category = string(&copies[0]["category"]);
    row["category"] = if category.is_empty() {
        fallback_category
    } else {
        category
    }
    .into();
}

/// Container rows in first-seen order, then external and confirmed missing rows
/// in deployment order. The host supplies one coherent observation snapshot.
pub fn rows(catalog: &Catalog, fixture: &Value, show_route: bool) -> Vec<Value> {
    let mut groups: IndexMap<&str, Vec<&Value>> = IndexMap::new();
    for copy in list(&fixture["containers"]) {
        if let Some(slug) = copy["slug"].as_str()
            && status(copy) != "missing"
        {
            groups.entry(slug).or_default().push(copy);
        }
    }
    let mut rows = Vec::new();
    let disabled = |slug: &str| list(&fixture["account_disabled"]).iter().any(|s| s == slug);
    for (&slug, copies) in &groups {
        let svc = catalog.get(slug).map(|s| s.data()).unwrap_or(&Value::Null);
        let custom = custom::definition(slug, fixture);
        let images = if svc.is_object() {
            &fixture["custom_images"][slug]
        } else {
            &Value::Null
        };
        let wanted = custom
            .map(|d| &d["image"])
            .unwrap_or(&svc["docker"]["image"]);
        let refused = copies.iter().any(|c| {
            c["fatal"] == "account_disabled"
                && c["deployed_by"] != "external"
                && c["_is_android"] != true
                && status(c) != "unknown"
        });
        let mut row = row_metadata(
            slug,
            catalog,
            svc,
            fixture,
            false,
            disabled(slug) || refused,
        );
        aggregate(
            &mut row,
            copies,
            images,
            string(wanted),
            string(&svc["category"]),
            custom.is_some(),
            show_route,
        );
        if let Some(def) = custom {
            row["custom"] = true.into();
            row["category"] = "custom".into();
            row["name"] = def["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(slug)
                .into();
        }
        rows.push(row);
    }
    for deployment in list(&fixture["deployments"]) {
        let Some(slug) = deployment["slug"].as_str() else {
            continue;
        };
        let external = deployment["status"] == "external";
        if groups.contains_key(slug) || (!external && !missing(deployment, fixture)) {
            continue;
        }
        let svc = catalog.get(slug).map(|s| s.data()).unwrap_or(&Value::Null);
        let mut row = row_metadata(slug, catalog, svc, fixture, external, disabled(slug));
        row["container_status"] = if external { "external" } else { "missing" }.into();
        row["cpu"] = if external { "".into() } else { Value::Null };
        row["memory"] = row["cpu"].clone();
        row["instances"] = 0.into();
        row["instance_details"] = json!([]);
        row["image"] = if external {
            ""
        } else {
            string(&svc["docker"]["image"])
        }
        .into();
        row["category"] = string(&svc["category"]).into();
        if !external && let Some(def) = custom::definition(slug, fixture) {
            row["name"] = def["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(slug)
                .into();
            row["custom"] = true.into();
            row["category"] = "custom".into();
            row["image"] = string(&def["image"]).into();
        }
        rows.push(row);
    }
    rows
}
