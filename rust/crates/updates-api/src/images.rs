//! Image policy and page projections. Only selected heartbeat fields leave the crate.
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::{Worker, decoded, rows};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Off,
    Notify,
    Auto,
}

impl Mode {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        match value.as_str()? {
            "off" => Some(Self::Off),
            "notify" => Some(Self::Notify),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Settings {
    pub mode: Mode,
    pub hour: u8,
    pub workers: BTreeMap<String, Mode>,
    pub services: BTreeMap<String, Mode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offer: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<String>,
}

fn overrides(value: &Value) -> BTreeMap<String, Mode> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), Mode::parse(value)?)))
        .collect()
}

impl Settings {
    /// Corrupt storage fails closed. Incoming writes are validated separately.
    pub fn parse(raw: &Value) -> Self {
        let data = decoded(raw);
        Self {
            mode: Mode::parse(&data["mode"]).unwrap_or(Mode::Off),
            hour: data["hour"].as_u64().filter(|h| *h < 24).unwrap_or(4) as u8,
            workers: overrides(&data["workers"]),
            services: overrides(&data["services"]),
            offer: data["offer"].as_bool().filter(|b| *b),
            last_run: data["last_run"].as_str().map(str::to_owned),
        }
    }

    pub fn effective_mode(&self, id: i64, slug: &str) -> Mode {
        self.services
            .get(slug)
            .or_else(|| self.workers.get(&id.to_string()))
            .copied()
            .unwrap_or(self.mode)
    }
}

fn supported(worker: &Worker<'_>) -> bool {
    !worker.desktop() && rows(&worker.info["features"]).any(|v| v == "image_updates")
}

fn slugs(worker: &Worker<'_>) -> BTreeSet<String> {
    if !supported(worker) {
        return BTreeSet::new();
    }
    rows(&decoded(&worker.row["containers"]))
        .filter(|c| matches!(c["deployed_by"].as_str(), Some("worker" | "direct")))
        .filter_map(|c| {
            ["slug", "service"]
                .iter()
                .find_map(|key| c[*key].as_str().filter(|s| !s.is_empty()))
        })
        .map(str::to_owned)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub worker_id: i64,
    pub slug: String,
    pub mode: Mode,
}

pub(crate) fn targets(workers: &[Worker<'_>], settings: &Settings) -> Vec<Target> {
    let mut result = Vec::new();
    for worker in workers.iter().filter(|w| w.online()) {
        for slug in slugs(worker) {
            let mode = settings.effective_mode(worker.id, &slug);
            if mode != Mode::Off {
                result.push(Target {
                    worker_id: worker.id,
                    slug,
                    mode,
                });
            }
        }
    }
    result
}

pub(crate) fn page(f: &Value, workers: &[Worker<'_>], settings: Settings, running: bool) -> Value {
    let custom: HashMap<_, _> = rows(&f["custom_services"])
        .filter_map(|row| Some((row["slug"].as_str()?, row["definition"]["name"].as_str()?)))
        .collect();
    let name_of = |slug: &str| {
        custom
            .get(slug)
            .copied()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                f["catalog"][slug]["name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(slug)
            .to_owned()
    };
    let mut names = HashMap::new();
    let mut boxes = Vec::new();
    let mut services = Vec::new();
    let mut seen = HashSet::new();
    for w in workers {
        let name = w.row["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| w.id.to_string());
        boxes.push(
            json!({"id":w.id,"name":name,"online":w.online(),"desktop":w.desktop(),
            "supported":supported(w),"docker":w.info["docker_available"] != false}),
        );
        names.insert(w.id, name);
        // Offline workers still contribute their last reported services to the page.
        for slug in slugs(w) {
            if seen.insert(slug.clone()) {
                services.push((name_of(&slug), slug));
            }
        }
    }
    services.sort_by_cached_key(|(name, _)| name.to_lowercase());
    let services: Vec<_> = services
        .into_iter()
        .map(|(name, slug)| json!({"slug":slug,"name":name}))
        .collect();
    let mut log: Vec<_> = rows(&f["history"]).collect();
    log.sort_by_key(|row| std::cmp::Reverse(row["id"].as_i64()));
    let history: Vec<_> = log.into_iter().take(200).map(|row| {
        let id = &row["worker_id"];
        let worker = id.as_i64().and_then(|i| names.get(&i)).cloned().unwrap_or_else(|| id.to_string());
        json!({"created_at":row["created_at"],"worker_id":id,"slug":row["slug"],
            "result":row["result"],"old_digest":row["old_digest"],"new_digest":row["new_digest"],
            "detail":row["detail"],"worker":worker,"service":name_of(row["slug"].as_str().unwrap_or_default())})
    }).collect();
    json!({"settings":settings,"settle_seconds":120,"workers":boxes,
        "services":services,"history":history,"running":running})
}
