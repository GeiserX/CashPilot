//! Pure projections over display-safe historical facts. No clock or I/O.
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const DAY: i64 = 86_400;
const FORCE_INTERVAL: i64 = 600;
const LISTS: [(&str, &str); 8] = [
    ("dc", "dc_list"),
    ("dc_asn", "dc_list"),
    ("vpn", "dc_list"),
    ("vpn_asn", "dc_list"),
    ("tor", "tor_list"),
    ("drop", "drop_list"),
    ("drop_asn", "drop_list"),
    ("ipsum", "ipsum"),
];

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn label<'a>(value: &'a Value, prefix: &str) -> Option<&'a str> {
    let text = value.as_str()?.trim();
    let suffix = text.strip_prefix(prefix)?;
    (!suffix.is_empty()
        && suffix
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-'))
    .then_some(text)
}

fn mode(value: &Value) -> Option<&'static str> {
    match value.as_str()?.trim().to_ascii_lowercase().as_str() {
        "off" => Some("off"),
        "online" => Some("online"),
        "local" => Some("local"),
        _ => None,
    }
}

fn iso(at: i64) -> Option<String> {
    if at == 0 {
        return None;
    }
    DateTime::<Utc>::from_timestamp(at, 0).map(|d| d.to_rfc3339_opts(SecondsFormat::Secs, false))
}

fn table(data: &Value, now: i64) -> Value {
    let modified = data["modified_at"].as_i64();
    json!({
        "present":modified.is_some(),
        "rows":modified.and_then(|_| data["rows"].as_u64()),
        "age_seconds":modified.map(|t| now.saturating_sub(t))
    })
}

struct Source {
    id: &'static str,
    key_set: bool,
    cap: u64,
    used: u64,
    paused: i64,
}

impl Source {
    fn new(id: &'static str, data: &Value, now: i64) -> Self {
        let key_set = data["key_set"] == true;
        let cap = if key_set {
            800
        } else if id == "proxycheck" {
            80
        } else {
            0
        };
        let today = DateTime::<Utc>::from_timestamp(now, 0).map(|d| d.date_naive().to_string());
        let used = if today.is_some() && data["day"].as_str() == today.as_deref() {
            data["used"].as_u64().unwrap_or_default()
        } else {
            0
        };
        let paused = data["paused_until"]
            .as_i64()
            .unwrap_or(now)
            .saturating_sub(now)
            .max(0);
        Self {
            id,
            key_set,
            cap,
            used,
            paused,
        }
    }

    fn view(&self) -> Value {
        json!({
            "id":self.id, "host":format!("source-{}",self.id),
            "key_set":self.key_set, "key_required":self.id != "proxycheck",
            "daily_cap":self.cap, "used_today":self.used, "paused_for":self.paused
        })
    }

    fn due(&self, answer: &Value, now: i64, forced: bool) -> bool {
        if self.used >= self.cap || self.paused > 0 {
            return false;
        }
        let ok = answer["ok"] == true;
        let failed = answer["fails"].as_u64().unwrap_or(0) > 0;
        if forced && ok && !failed {
            return true;
        }
        let next = answer["next_at"].as_i64().or_else(|| {
            answer["at"]
                .as_i64()
                .filter(|_| ok)
                .map(|t| t.saturating_add(DAY))
        });
        next.is_none_or(|t| now >= t)
    }
}

#[derive(Default)]
struct Origin {
    residential: bool,
    hosting: bool,
}

impl Origin {
    fn has_hint(&self) -> bool {
        self.residential != self.hosting
    }
}

struct Intent {
    requested_at: i64,
    last_forced: i64,
}

/// The only mutable data. No task, callback or consumer is associated with an intent.
#[derive(Default)]
pub struct Intents(BTreeMap<String, Intent>);

pub struct History<'a> {
    data: &'a Value,
    now: i64,
    mode: &'static str,
    overridden: bool,
    sources: [Source; 3],
}

impl<'a> History<'a> {
    pub fn new(data: &'a Value) -> Self {
        let now = data["now"].as_i64().unwrap_or_default();
        let env = mode(&data["mode_override"]);
        let sources = ["proxycheck", "ipapi_is", "abuseipdb"]
            .map(|id| Source::new(id, &data["sources"][id], now));
        Self {
            data,
            now,
            sources,
            overridden: env.is_some(),
            mode: env
                .or_else(|| mode(&data["config"]["ip_checks"]))
                .unwrap_or("local"),
        }
    }

    pub fn checks(&self) -> Value {
        let lists: Vec<_> = LISTS
            .iter()
            .map(|&(id, source)| {
                let mut row = table(&self.data["lists"][id], self.now);
                row["id"] = json!(id);
                row["source"] = json!(source);
                row
            })
            .collect();
        let network = &self.data["network_table"];
        let mut network_table = table(network, self.now);
        network_table["download_enabled"] = json!(network["download_enabled"] == true);
        json!({
            "mode":self.mode, "mode_from_env":self.overridden,
            "lists":lists, "network_table":network_table,
            "sources":self.sources.each_ref().map(Source::view),
            "custom_host":if self.data["custom_enabled"] == true { "source-custom" } else { "" }
        })
    }

    fn known(&self, owner: bool) -> BTreeMap<String, Origin> {
        let mut known = BTreeMap::<String, Origin>::new();
        for worker in rows(&self.data["workers"]) {
            let raw = &worker["system_info"];
            let parsed: Value;
            let info = if let Some(text) = raw.as_str() {
                parsed = serde_json::from_str(text).unwrap_or_default();
                &parsed
            } else {
                raw
            };
            if info["device_type"] == "android"
                || info["os"]
                    .as_str()
                    .is_some_and(|os| os.trim().eq_ignore_ascii_case("android"))
            {
                continue;
            }
            if let Some(id) = label(&info["egress_ip"], "exit-") {
                let entry = known.entry(id.to_owned()).or_default();
                match info["egress_network_type"]
                    .as_str()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "residential" => entry.residential = true,
                    "hosting" => entry.hosting = true,
                    _ => {}
                }
            }
        }
        if owner {
            for proxy in rows(&self.data["proxies"]) {
                let key = if proxy["definition"]["rotating"] == true {
                    "last_test_exit_ip"
                } else {
                    "last_exit_ip"
                };
                if let Some(id) = label(&proxy["state"][key], "exit-") {
                    known.entry(id.to_owned()).or_default();
                }
            }
        }
        known
    }

    pub fn scores(&self, owner: bool, intents: &Intents) -> Value {
        let scores: BTreeMap<_, _> = self
            .known(owner)
            .into_iter()
            .map(|(id, origin)| {
                let view = self.view(&id, &origin, intents);
                (id, view)
            })
            .collect();
        json!({"mode":self.mode, "scores":scores})
    }

    /// Only called after the owner gate. A known label is required even when off.
    pub fn refresh(&self, id: &str, intents: &mut Intents) -> Option<Value> {
        let known = self.known(true);
        let origin = known.get(id)?;
        if self.mode == "online" {
            let record = &self.data["history"][id];
            let previous = intents.0.get(id);
            let force = previous.is_none_or(|intent| {
                !(0..FORCE_INTERVAL).contains(&self.now.saturating_sub(intent.last_forced))
            });
            // During the cooldown an ordinary due request can still be accepted.
            // Don't downgrade an existing forced intent before it has settled.
            if previous.is_none_or(|intent| !intent.pending(record, self.now))
                && self.due(record, force)
            {
                let last_forced = previous
                    .filter(|_| !force)
                    .map_or(self.now, |p| p.last_forced);
                intents.0.insert(
                    id.to_owned(),
                    Intent {
                        requested_at: self.now,
                        last_forced,
                    },
                );
            }
        }
        Some(self.view(id, origin, intents))
    }

    fn due(&self, record: &Value, forced: bool) -> bool {
        self.sources
            .iter()
            .any(|source| source.due(&record["answers"][source.id], self.now, forced))
    }

    fn allowed(&self, id: &str) -> bool {
        self.mode == "online"
            && (self.sources.iter().any(|s| s.id == id && s.cap > 0)
                || (id == "custom_url" && self.data["custom_enabled"] == true))
    }

    fn view(&self, id: &str, origin: &Origin, intents: &Intents) -> Value {
        let mut out = json!({
            "ip":id, "mode":self.mode, "state":"off", "checked_at":null,
            "verdict":"unknown", "score":null, "ip_type":"unknown",
            "flags":{"hosting":null,"vpn":null,"proxy":null,"tor":null,"abuse":null},
            "asn":null, "sources":[], "reasons":[]
        });
        if self.mode == "off" {
            return out;
        }
        let record = &self.data["history"][id];
        let mut sources = Vec::new();
        let asn = &record["asn"];
        if let Some(number) = asn["number"].as_u64().and_then(|n| u32::try_from(n).ok()) {
            out["asn"] = json!({
                "number":number, "name":label(&asn["name"],"network-"),
                "country":asn["country"].as_str().filter(|v| v.len() == 2 && v.bytes().all(|b| b.is_ascii_uppercase()))
            });
            sources.push(json!({"id":"local_asn","ok":true,"checked_at":null}));
        }
        for sid in ["dc_list", "tor_list", "drop_list", "ipsum", "worker_hint"] {
            let present = if sid == "worker_hint" {
                origin.has_hint()
            } else {
                record["local_sources"][sid] == true
            };
            if present {
                sources.push(json!({"id":sid,"ok":true,"checked_at":null}));
            }
        }

        let mut newest = None;
        let mut fresh = false;
        for sid in ["proxycheck", "ipapi_is", "abuseipdb", "custom_url"] {
            let answer = &record["answers"][sid];
            if !self.allowed(sid) || !answer.is_object() {
                continue;
            }
            let ok = answer["ok"] == true;
            let at = answer["at"].as_i64();
            let stamp = at.and_then(iso);
            sources.push(json!({"id":sid,"ok":ok,"checked_at":stamp}));
            if ok {
                newest = newest.max(stamp);
                fresh |= answer["has_data"] != false
                    && at.is_none_or(|t| self.now < t.saturating_add(DAY));
            }
        }

        // The fixture supplies historical assessment facts, never a response or raw signals.
        // Do not expose a combined record after any of its contributors is disabled.
        let combined = &record["combined"];
        let contributors = &combined["contributors"];
        let usable = contributors.as_array().is_some_and(|ids| {
            !ids.is_empty()
                && ids.iter().all(|value| {
                    value.as_str().is_some_and(|sid| {
                        self.allowed(sid)
                            && record["answers"][sid]["ok"] == true
                            && record["answers"][sid]["has_data"] != false
                    })
                })
        });
        project_facts(&mut out, if usable { combined } else { &record["local"] });
        let intent = intents.0.get(id).filter(|i| i.pending(record, self.now));
        let forced = intent.is_some_and(|i| i.requested_at == i.last_forced);
        let pending = self.mode == "online"
            && (intent.is_some() || record["queued"] == true)
            && self.due(record, forced);
        out["state"] = json!(if pending {
            "pending"
        } else if fresh {
            "fresh"
        } else {
            "local_only"
        });
        out["sources"] = Value::Array(sources);
        out["checked_at"] = json!(newest);
        out
    }
}

impl Intent {
    fn pending(&self, record: &Value, now: i64) -> bool {
        self.requested_at <= now
            && record["settled_at"]
                .as_i64()
                .is_none_or(|finished| finished < self.requested_at)
    }
}

const REASONS: &[&str] = &[
    "tor_exit",
    "vpn",
    "proxy",
    "hosting_list",
    "hosting_remote",
    "worker_says_hosting",
    "mobile",
    "business",
    "residential",
    "worker_says_residential",
    "hosting_guess",
    "residential_asn",
    "drop_listed",
    "ipsum_listed",
    "abuse_reported",
    "high_risk",
    "no_data",
];

fn project_facts(out: &mut Value, facts: &Value) {
    if let Some(verdict @ ("good" | "fair" | "poor")) = facts["verdict"].as_str() {
        out["verdict"] = json!(verdict);
        out["score"] = json!(facts["score"].as_u64().filter(|n| *n <= 100));
    }
    if let Some(kind @ ("mobile" | "hosting" | "residential" | "business")) =
        facts["ip_type"].as_str()
    {
        out["ip_type"] = json!(kind);
    }
    for key in ["hosting", "vpn", "proxy", "tor", "abuse"] {
        out["flags"][key] = json!(facts["flags"][key].as_bool());
    }
    let reasons: Vec<_> = REASONS
        .iter()
        .copied()
        .filter(|&code| rows(&facts["reasons"]).any(|v| v == code))
        .collect();
    out["reasons"] = if reasons.is_empty() {
        json!(["no_data"])
    } else {
        json!(reasons)
    };
}
