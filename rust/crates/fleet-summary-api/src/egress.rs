use super::{Snapshot, Worker, array, text};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;

// A fixture label stands for an already normalized public exit. No hostnames or IP literals.
fn label(s: &str) -> Option<&str> {
    let suffix = s.strip_prefix("exit-")?;
    (!suffix.is_empty()
        && suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    .then_some(s)
}

fn hint(members: &[&Worker], skip_phone: bool) -> &'static str {
    let mut found = "unknown";
    for w in members.iter().filter(|w| !skip_phone || !w.phone) {
        let next = match text(&w.info()["egress_network_type"])
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "residential" => "residential",
            "hosting" => "hosting",
            _ => continue,
        };
        if found != "unknown" && found != next {
            return "unknown";
        }
        found = next;
    }
    found
}

pub fn quality(score: &Value, fallback: &str) -> Value {
    let flags = &score["flags"];
    let proxy = ["vpn", "tor", "proxy"].iter().any(|&k| flags[k] == true);
    let ty = if score.is_null() {
        fallback
    } else if proxy {
        "proxy"
    } else if score["ip_type"] == "business" {
        "residential"
    } else {
        text(&score["ip_type"])
    };
    let verdict = if score.is_null() {
        match fallback {
            "residential" => "good",
            "hosting" => "poor",
            _ => "unknown",
        }
    } else {
        text(&score["verdict"])
    };
    let remote = array(&score["sources"]).iter().any(|s| {
        s["ok"] == true
            && matches!(
                text(&s["id"]),
                "proxycheck" | "ipapi_is" | "abuseipdb" | "custom_url"
            )
    });
    json!({"ip_type":ty,"quality":if matches!(verdict,"good"|"poor"){verdict}else{"caution"},
        "is_residential":(ty!="unknown").then_some(matches!(ty,"residential"|"mobile")),
        "is_hosting":if score.is_null(){ty=="hosting"}else{flags["hosting"]==true},"is_proxy":proxy,
        "source":if remote{"https"}else if verdict=="unknown"{"fallback"}else{"local"},"checked":verdict!="unknown"})
}

fn hosting_guess(name: &str) -> bool {
    let name = name
        .to_ascii_uppercase()
        .replace(['-', '_'], " ")
        .replace("DATA CENTER", "DATACENTER")
        .replace("DATA CENTRE", "DATACENTRE");
    name.split(|c: char| !c.is_alphanumeric()).any(|s| {
        matches!(
            s,
            "HOSTING"
                | "HOSTER"
                | "CLOUD"
                | "DATACENTER"
                | "DATACENTRE"
                | "SERVER"
                | "SERVERS"
                | "VPS"
                | "COLO"
                | "COLOCATION"
                | "DEDICATED"
                | "COMPUTE"
        )
    })
}

pub fn score(exit: &str, obs: &Value, hint: &str, mode: &str, now: i64) -> Value {
    let mut result = json!({"ip":exit,"verdict":"unknown","score":null,"ip_type":"unknown",
        "flags":{"hosting":null,"vpn":null,"proxy":null,"tor":null,"abuse":null},
        "asn":null,"reasons":[],"sources":[],"checked_at":null,"mode":mode,"state":"off"});
    if mode == "off" {
        return result;
    }
    let listed = &obs["in"];
    let mut sources = Vec::new();
    let mut local = |id: &str| sources.push(json!({"id":id,"ok":true,"checked_at":null}));
    let asn = &obs["asn"];
    if asn.is_object() {
        result["asn"] = json!({"number":asn["number"],"name":asn["name"],"country":asn["country"]});
        local("local_asn");
    }
    for (id, keys) in [
        ("dc_list", &["dc", "dc_asn", "vpn", "vpn_asn"][..]),
        ("tor_list", &["tor"][..]),
        ("drop_list", &["drop", "drop_asn"][..]),
        ("ipsum", &["ipsum"][..]),
    ] {
        if keys.iter().any(|&k| listed[k].is_boolean()) {
            local(id)
        }
    }
    if hint != "unknown" {
        local("worker_hint")
    }
    let mut remote = Vec::new();
    let mut fresh = false;
    let mut checked = None;
    let mut allowed = false;
    if mode == "online" {
        for answer in array(&obs["answers"]) {
            let id = text(&answer["id"]);
            if !matches!(id, "proxycheck" | "ipapi_is" | "abuseipdb" | "custom_url")
                || answer["enabled"] == false
            {
                continue;
            }
            allowed = true;
            let ok = answer["ok"] == true;
            let at = answer["at"].as_i64();
            let stamp = at
                .filter(|&s| s != 0)
                .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0))
                .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, false));
            sources.push(json!({"id":id,"ok":ok,"checked_at":stamp}));
            if ok {
                checked = checked.max(stamp);
                if answer["data"].is_object() {
                    remote.push(&answer["data"]);
                    fresh |= at.is_none_or(|s| now < s.saturating_add(86400));
                }
            }
        }
    }
    let flag = |key: &str| remote.iter().filter_map(|r| r[key].as_bool()).max();
    let has = |kind: &str| remote.iter().any(|r| r["type"] == kind);
    let maximum = |key: &str| {
        remote
            .iter()
            .filter_map(|r| r[key].as_i64())
            .filter(|n| (0..=100).contains(n))
            .max()
    };
    let listed_any = |keys: &[&str]| keys.iter().filter_map(|&k| listed[k].as_bool()).max();
    let tor = listed_any(&["tor"]).max(flag("tor"));
    let vpn = listed_any(&["vpn", "vpn_asn"]).max(flag("vpn"));
    let proxy = flag("proxy");
    let anonymous = [tor, vpn, proxy].contains(&Some(true));
    let dc = listed_any(&["dc", "dc_asn"]);
    let host = flag("hosting").max(has("hosting").then_some(true));
    let drop = listed_any(&["drop", "drop_asn"]);
    let ipsum = listed["ipsum"].as_bool();
    let abuse = maximum("abuse_score");
    let abuser = flag("abuser");
    let risk = maximum("risk").unwrap_or(0);
    let mut reasons = Vec::new();
    for (active, reason) in [(tor, "tor_exit"), (vpn, "vpn"), (proxy, "proxy")] {
        if active == Some(true) {
            reasons.push(reason)
        }
    }
    let (ty, why) = if dc == Some(true) {
        ("hosting", "hosting_list")
    } else if host == Some(true) {
        ("hosting", "hosting_remote")
    } else if hint == "hosting" {
        ("hosting", "worker_says_hosting")
    } else if !anonymous && has("mobile") {
        ("mobile", "mobile")
    } else if has("business") {
        ("business", "business")
    } else if !anonymous && has("residential") {
        ("residential", "residential")
    } else if !anonymous && hint == "residential" {
        ("residential", "worker_says_residential")
    } else if asn.is_object() && hosting_guess(text(&asn["name"])) {
        ("hosting", "hosting_guess")
    } else if asn.is_object() && !anonymous {
        ("residential", "residential_asn")
    } else if tor == Some(true) {
        ("hosting", "")
    } else {
        ("unknown", "")
    };
    if !why.is_empty() {
        reasons.push(why)
    }
    if drop == Some(true) {
        reasons.push("drop_listed")
    }
    if ipsum == Some(true) {
        reasons.push("ipsum_listed")
    }
    if abuser == Some(true) || abuse >= Some(25) {
        reasons.push("abuse_reported")
    }
    if risk >= 34 {
        reasons.push("high_risk")
    }
    let hosting = if why == "hosting_guess" {
        None
    } else {
        dc.max(host).max((hint == "hosting").then_some(true))
    };
    let poor = anonymous
        || [drop, ipsum, abuser].contains(&Some(true))
        || (ty == "hosting" && why != "hosting_guess")
        || abuse >= Some(50)
        || risk >= 67;
    let verdict = if reasons.is_empty() {
        reasons.push("no_data");
        "unknown"
    } else if poor {
        "poor"
    } else if matches!(why, "mobile" | "residential" | "worker_says_residential")
        && abuse < Some(25)
        && risk < 34
    {
        "good"
    } else {
        "fair"
    };
    let penalty: i64 = reasons
        .iter()
        .map(|&reason| match reason {
            "tor_exit" => 80,
            "hosting_list" | "hosting_remote" | "worker_says_hosting" | "drop_listed" => 60,
            "vpn" | "proxy" => 50,
            "ipsum_listed" => 40,
            "business" => 25,
            "residential_asn" => 20,
            "hosting_guess" => 35,
            _ => 0,
        })
        .sum();
    let raw = 100 - penalty - abuse.unwrap_or(0) / 2 - risk / 3;
    let number = match verdict {
        "good" => Some(raw.clamp(70, 100)),
        "fair" => Some(40 + (29.0 * (raw as f64 / 100.0).clamp(0.0, 1.0)).round_ties_even() as i64),
        "poor" => {
            Some((39.0 * ((raw + 100) as f64 / 200.0).clamp(0.0, 1.0)).round_ties_even() as i64)
        }
        _ => None,
    };
    let state = if mode == "online"
        && obs["queued"] == true
        && (allowed || obs["source_enabled"] == true)
    {
        "pending"
    } else if fresh {
        "fresh"
    } else {
        "local_only"
    };
    result["flags"] = json!({"hosting":hosting,"vpn":vpn,"proxy":proxy,"tor":tor,
        "abuse":drop.max(ipsum).max(abuser).max(abuse.map(|n|n>=25))});
    result["reasons"] = json!(reasons);
    result["ip_type"] = json!(ty);
    result["verdict"] = json!(verdict);
    result["score"] = json!(number);
    result["sources"] = json!(sources);
    result["checked_at"] = json!(checked);
    result["state"] = json!(state);
    result
}

impl Snapshot {
    pub fn egress_groups(&self) -> Value {
        let mode = match text(&self.raw["config"]["ip_checks"])
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "off" => "off",
            "online" => "online",
            _ => "local",
        };
        let mut groups = BTreeMap::<Option<&str>, Vec<&Worker>>::new();
        for worker in &self.workers {
            groups
                .entry(label(text(&worker.info()["egress_ip"])))
                .or_default()
                .push(worker);
        }
        let undetermined = groups.get(&None).map_or(0, Vec::len);
        let mut grouped: Vec<_> = groups.into_iter().collect();
        grouped
            .sort_by_key(|(key, members)| (key.is_none(), std::cmp::Reverse(members.len()), *key));
        let mut shared = 0;
        let mut rows = Vec::with_capacity(grouped.len());
        for (key, members) in grouped {
            let known = key.is_some();
            let kind = if known {
                hint(&members, false)
            } else {
                "unknown"
            };
            let multiple = known && members.len() > 1;
            shared += usize::from(multiple);
            let scored = key
                .filter(|_| {
                    members.iter().any(|w| !w.phone) && self.raw["scores_unavailable"] != true
                })
                .map(|id| {
                    score(
                        id,
                        &self.raw["egress_signals"][id],
                        hint(&members, true),
                        mode,
                        self.now,
                    )
                })
                .unwrap_or_default();
            let legacy = quality(&scored, if mode == "off" { "unknown" } else { kind });
            let workers: Vec<_> = members
                .iter()
                .map(
                    |w| json!({"id": w.id, "name": w.row["name"], "client_id": w.row["client_id"]}),
                )
                .collect();
            rows.push(json!({
                "egress_ip": key, "known": known, "network_type": kind,
                "shared": multiple, "worker_count": workers.len(), "workers": workers,
                "ip_score": scored, "ip_quality": legacy
            }));
        }
        json!({"groups":rows,"shared_groups":shared,"undetermined":undetermined})
    }
}
