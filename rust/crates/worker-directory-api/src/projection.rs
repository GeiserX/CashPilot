use cashpilot_contracts::{VersionComparison, compare_versions};
use cashpilot_fleet_summary_api::Snapshot;
use cashpilot_updates_api::{
    release::{desktop_card, desktop_latest, is_newer},
    upgrade_mode,
};
use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
};

use super::{array, text};

pub(super) fn decoded(v: &Value) -> Value {
    match v.as_str() {
        Some(raw) => serde_json::from_str(raw).unwrap_or_default(),
        None => v.clone(),
    }
}

pub(super) fn flag(v: &Value) -> bool {
    v == true
        || v == 1
        || matches!(
            text(v).trim().to_ascii_lowercase().as_str(),
            "1" | "yes" | "true" | "on"
        )
}

fn timestamp(v: &Value) -> Option<DateTime<Utc>> {
    let s = text(v);
    v.as_i64()
        .and_then(|secs| DateTime::<Utc>::from_timestamp(secs, 0))
        .or_else(|| {
            DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|d| d.with_timezone(&Utc))
        })
        .or_else(|| {
            NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
                .or_else(|_| s.parse())
                .ok()
                .map(|d| d.and_utc())
        })
}

fn phone(info: &Value) -> bool {
    info["device_type"] == "android" || text(&info["os"]).trim().eq_ignore_ascii_case("android")
}

fn printable(v: &Value, max: usize) -> Option<String> {
    let s: String = v.as_str()?.chars().take(max).collect();
    let s = s.trim();
    (!s.is_empty() && !s.chars().any(char::is_control)).then(|| s.to_owned())
}

fn read_at(v: &Value) -> Option<String> {
    // As Python isoformat(): whole microseconds, six digits, none when zero.
    let at = timestamp(v)?;
    let whole = at.format("%Y-%m-%dT%H:%M:%S");
    Some(match at.timestamp_subsec_micros() {
        0 => format!("{whole}+00:00"),
        micros => format!("{whole}.{micros:06}+00:00"),
    })
}

fn miners(snapshot: &Value, owner: bool) -> Value {
    if !snapshot.is_object() {
        return Value::Null;
    }
    let mut seen = HashSet::new();
    let mut devices = Vec::new();
    for row in array(&snapshot["devices"]).iter().take(64) {
        let target = text(&row["target"]);
        let Some(at) = read_at(&row["read_at"]) else {
            continue;
        };
        if !target.starts_with("miner-")
            || !target
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !row["ok"].is_boolean()
            || !matches!(text(&row["protocol"]), "axeos" | "cgminer")
            || !seen.insert(target)
        {
            continue;
        }
        let mut d = json!({"target":target,"read_at":at,"protocol":row["protocol"]});
        let mut any = false;
        for (key, min, max) in [
            ("hashrate_ghs", 0., 1e6),
            ("hashrate_avg_ghs", 0., 1e6),
            ("watts", 0., 20000.),
            ("temp_c", -40., 150.),
            ("vr_temp_c", -40., 150.),
            ("best_diff", 0., 1e21),
            ("best_session_diff", 0., 1e21),
        ] {
            let value = row[key]
                .as_f64()
                .filter(|x| row["ok"] == true && (min..=max).contains(x));
            d[key] = json!(value);
            any |= value.is_some();
        }
        d["ok"] = json!(any);
        d["error"] = if any {
            Value::Null
        } else if row["ok"] == true {
            json!("no figures")
        } else {
            let error = text(&row["error"]);
            let http = error.strip_prefix("HTTP ").is_some_and(|s| {
                s.len() == 3 && s.parse::<u16>().is_ok_and(|n| (100..600).contains(&n))
            });
            if http
                || matches!(
                    error,
                    "unreachable"
                        | "timed out"
                        | "refused (401)"
                        | "not JSON"
                        | "too large"
                        | "address not allowed"
                        | "no figures"
                )
            {
                json!(error)
            } else {
                json!("unreachable")
            }
        };
        d["uptime_s"] = json!(
            row["uptime_s"]
                .as_u64()
                .filter(|n| any && *n <= 1_000_000_000)
        );
        for key in ["model", "firmware"] {
            d[key] = json!(printable(&row[key], 64).filter(|_| any));
        }
        d["pool_url"] = Value::Null;
        d["pool_user"] = if any && owner {
            json!(printable(&row["pool_user"], 128))
        } else {
            Value::Null
        };
        devices.push(d);
    }
    let errors: Vec<_> = array(&snapshot["errors"])
        .iter()
        .take(64)
        .filter_map(|s| printable(s, 200))
        .collect();
    json!({"read_at":read_at(&snapshot["read_at"]),"devices":devices,"errors":errors})
}

/// Only project public columns. Stored telemetry is decoded on a copy.
pub fn detail(raw: &Value, now: &Value, owner: bool) -> Value {
    let mut row = json!({});
    for field in [
        "id",
        "client_id",
        "name",
        "url",
        "status",
        "last_heartbeat",
        "key_confirmed",
        "key_issued_at",
        "registered_at",
    ] {
        if let Some(value) = raw.get(field) {
            row[field] = value.clone();
        }
    }
    for field in ["apps", "containers"] {
        let content = decoded(&raw[field]);
        row[field] = if content.is_array() {
            content
        } else {
            json!([])
        };
    }
    let mut info = decoded(&raw["system_info"]);
    if !info.is_object() {
        info = json!({});
    }
    if let Some(snapshot) = info.get_mut("miners") {
        *snapshot = miners(snapshot, owner);
    }
    let android = phone(&info);
    row["system_info"] = info;
    let entries = array(&row[if android { "apps" } else { "containers" }]);
    let running = entries
        .iter()
        .filter(|e| {
            if android {
                flag(&e["running"])
            } else {
                e["status"] == "running"
            }
        })
        .count();
    row["container_count"] = json!(entries.len());
    row["running_count"] = json!(running);
    let enrollment = if flag(&raw["key_confirmed"]) {
        "confirmed"
    } else if timestamp(&raw["key_issued_at"]).is_some_and(|at| {
        timestamp(now)
            .unwrap_or(DateTime::UNIX_EPOCH)
            .signed_duration_since(at)
            > TimeDelta::seconds(86400)
    }) {
        "incomplete"
    } else {
        "pending"
    };
    row["enrollment"] = json!(enrollment);
    row["locked_out"] = json!(enrollment == "incomplete");
    row
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| text(v).trim().parse().ok())
        .filter(|v| v.is_finite())
}

fn filled(v: &Value) -> bool {
    v.is_boolean() || v.is_number() || !text(v).trim().is_empty()
}

fn billing(row: &mut Value, cfg: &Value) {
    let id = row["id"].to_string();
    let cid = text(&row["client_id"]);
    let stable = if cid.is_empty() { id.as_str() } else { cid };
    let setting = |key: &str| &cfg[format!("worker_{stable}_{key}")];
    let legacy = |key: &str| &cfg[format!("worker_{id}_{key}")];
    let watts = setting("watts");
    let watts = number(if watts.is_null() || watts == "" {
        legacy("watts")
    } else {
        watts
    });
    let dedicated = setting("dedicated");
    let dedicated = flag(if filled(dedicated) {
        dedicated
    } else {
        legacy("dedicated")
    });
    let unmetered = setting("unmetered");
    let unmetered = if filled(unmetered) {
        flag(unmetered)
    } else {
        row["system_info"]["metered"] == false
    };
    let rent = number(setting("rent")).filter(|x| *x > 0.0);
    let currency = text(setting("rent_currency")).trim();
    let currency = if currency.is_empty() {
        text(&cfg["power_currency"])
    } else {
        currency
    };
    let price = &cfg["power_price_per_kwh"];
    let price = number(if filled(price) {
        price
    } else {
        &cfg["electricity_price_per_kwh"]
    });
    let currency = if !currency.is_empty() {
        Some(currency.to_uppercase())
    } else {
        price.filter(|p| *p > 0.).map(|_| "EUR".to_owned())
    };
    row["watts"] = json!(watts);
    row["dedicated"] = json!(dedicated);
    row["unmetered"] = json!(unmetered);
    row["rent"] = json!(rent);
    row["rent_currency"] = json!(currency);
}

/// Reuse the fleet projection so devices sharing a line get the same score.
pub fn list(f: &Value, owner: bool) -> Value {
    let groups = Snapshot::new(json!({
        "workers":f["workers"],"config":f["config"],"now":f["now"],
        "egress_signals":f["egress_signals"],"scores_unavailable":f["scores_unavailable"]
    }))
    .egress_groups();
    let scores: HashMap<_, _> = array(&groups["groups"])
        .iter()
        .filter_map(|g| Some((g["egress_ip"].as_str()?, &g["ip_score"])))
        .collect();
    let ui = f["ui_version"]
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("dev");
    let mut rows: Vec<_> = array(&f["workers"])
        .iter()
        .filter(|w| w["id"].is_i64())
        .map(|w| detail(w, &f["now"], owner))
        .collect();
    rows.sort_by(|a, b| text(&a["name"]).cmp(text(&b["name"])));
    for row in &mut rows {
        let info = &row["system_info"];
        let reported = info["version"].as_str();
        let android = phone(info);
        let (reference, latest) = if android {
            let latest = f["android_latest"].as_str();
            (latest, latest)
        } else if info["device_type"] == "desktop" {
            // L33: from the lockstep 4.0 release the server's newest release is
            // Desktop's too. Desktop 2.3.0 has no release check of its own, so the
            // Fleet row tells its owner (proposal §7 #33). Before 4.0 there is no
            // Desktop reference, as in 2.x. No skew reference: Desktop is updated by
            // its own installer, never from the dashboard.
            (None, desktop_latest(&f["latest"]))
        } else {
            (Some(ui), f["latest"].as_str())
        };
        let desktop_update = (info["device_type"] == "desktop"
            && desktop_latest(&f["latest"]).is_some())
        .then(|| desktop_card(&info["version"], &f["latest"]));
        let lock = info["upgrade_lock"]
            .as_bool()
            .filter(|_| array(&info["features"]).iter().any(|s| s == "upgrade_lock"));
        let score = if android {
            None
        } else {
            scores.get(text(&info["egress_ip"]))
        };
        let skew = compare_versions(reference, reported) == VersionComparison::Skewed;
        let update = latest.zip(reported).is_some_and(|(l, r)| is_newer(l, r));
        row["ui_version"] = json!(ui);
        row["reference_version"] = json!(reference);
        row["latest_version"] = json!(latest);
        row["version_skew"] = json!(skew);
        row["update_available"] = json!(update);
        row["upgrade_lock"] = json!(lock);
        row["upgrade_mode"] = json!(upgrade_mode(&f["config"], text(&row["client_id"])));
        row["egress_score"] = json!(score);
        row["url_refused"] = json!(url_refused(text(&row["url"])));
        if let Some(card) = desktop_update {
            row["desktop_update"] = card;
        }
        billing(row, &f["config"]);
    }
    Value::Array(rows)
}

fn private(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).trim_end_matches('.');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip.to_canonical() {
            IpAddr::V4(ip) => {
                ip.is_private()
                    || ip.is_loopback()
                    || ip.is_link_local()
                    || matches!(ip.octets(), [100, 64..=127, _, _])
            }
            IpAddr::V6(ip) => {
                ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
            }
        };
    }
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return false;
    }
    if host.contains('.') {
        return [".local", ".lan", ".home.arpa", ".internal", ".ts.net"]
            .iter()
            .any(|s| host.len() > s.len() && host.ends_with(s));
    }
    !host.bytes().all(|b| b.is_ascii_digit())
        && !host
            .strip_prefix("0x")
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(super) fn url_refused(raw: &str) -> Option<String> {
    if !raw
        .trim()
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
    {
        return None;
    }
    let Ok(uri) = raw.trim().parse::<axum::http::Uri>() else {
        return Some(
            "This worker's address cannot be parsed, so CashPilot sends it nothing.".into(),
        );
    };
    let host = uri.host().unwrap_or("(no host)").to_ascii_lowercase();
    if private(&host) {
        return None;
    }
    Some(format!(
        "This worker's address is plain http:// to {host}, which is not a private address, so CashPilot sends it nothing: its key would cross the internet unencrypted. On that worker, set CASHPILOT_WORKER_URL to an https:// address, or to an http:// address on your own network: localhost, a LAN, link-local or Tailscale IP (10.x.x.x, 172.16-31.x.x, 192.168.x.x, 169.254.x.x, 100.64-127.x.x, or IPv6 fc00::/7 or fe80::/10), a single-label name such as cashpilot-ui, or a name under .local, .lan, .home.arpa, .internal or .ts.net."
    ))
}

/// Only literal observations. No host lookup or transport follows this check.
pub(super) fn check_address(raw: &str) -> Result<(), super::Error> {
    use super::Error;
    let scheme = raw
        .split_once(':')
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(Error::bad(&format!("Invalid worker URL scheme: {scheme}")));
    }
    let uri = raw
        .parse::<axum::http::Uri>()
        .map_err(|_| Error::bad("Worker URL has no host"))?;
    let host = uri
        .host()
        .ok_or_else(|| Error::bad("Worker URL has no host"))?
        .to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    if let Some(reason) = url_refused(raw) {
        return Err(Error::bad(&reason));
    }
    if matches!(host, "localhost" | "localhost.localdomain") {
        return Err(Error::bad("Worker URL points to localhost"));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        let ip = ip.to_canonical();
        if matches!(ip.to_string().as_str(), "169.254.169.254" | "fd00:ec2::254") {
            return Err(Error::bad("Worker URL points to a cloud metadata address"));
        }
        let local = match ip {
            IpAddr::V4(v4) => v4.is_link_local() || v4.octets()[0] == 0,
            IpAddr::V6(v6) => v6.is_unicast_link_local(),
        };
        if ip.is_loopback() || ip.is_unspecified() || local {
            return Err(Error::bad(
                "Worker URL points to loopback/link-local/unspecified address",
            ));
        }
    }
    Ok(())
}
