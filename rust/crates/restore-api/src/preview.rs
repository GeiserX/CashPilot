use super::{Error, Observations, Selection, Simulation, StepUp, Upload, error, unavailable};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::LazyLock,
};

#[derive(Deserialize)]
pub(super) struct Service {
    pub name: String,
    #[serde(default)]
    targets: Vec<String>,
    #[serde(default)]
    pub mounts: BTreeMap<String, String>,
}

pub(super) fn service(slug: &str) -> Result<&'static Service, Error> {
    static CATALOG: LazyLock<HashMap<String, Service>> = LazyLock::new(|| {
        serde_json::from_str(include_str!("catalog.json")).expect("pinned catalog projection")
    });
    let svc = CATALOG.get(slug).ok_or_else(|| {
        error(
            400,
            "This backup is not of a service in this CashPilot's catalog.",
        )
    })?;
    let name = &svc.name;
    if svc.targets.is_empty() {
        return Err(error(
            400,
            format!("{name} keeps nothing a backup restores."),
        ));
    }
    if svc
        .targets
        .iter()
        .any(|target| !svc.mounts.contains_key(target))
    {
        return Err(error(
            400,
            format!(
                "{name} keeps its state in a host folder (or more than an export can hold), so the dashboard cannot restore it. Use the command line steps in the backup guide."
            ),
        ));
    }
    Ok(svc)
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Worker {
    id: i64,
    name: String,
    status: String,
    features: Vec<String>,
    android: bool,
    desktop: bool,
    plain_http: bool,
    runs: Vec<String>,
    deployed: Vec<String>,
    partial: bool,
    heartbeat: Option<i64>,
    states: HashMap<String, Vec<Option<String>>>,
}

impl Worker {
    fn name(&self) -> String {
        if self.name.is_empty() {
            format!("worker {}", self.id)
        } else {
            self.name.clone()
        }
    }

    fn runs(&self, slug: &str) -> bool {
        self.runs.iter().chain(&self.deployed).any(|s| s == slug)
    }

    fn holds(&self, record: &Record) -> bool {
        if record.source == Source::Pending || self.partial {
            return true;
        }
        if !self.runs(&record.slug) {
            return false;
        }
        // Only a complete, later inventory with *all* volumes identified
        // can prove that the worker now has a different identity.
        let (Some(here), Some(states), Some(beat), Some(seen)) = (
            &record.here,
            self.states.get(&record.slug),
            self.heartbeat,
            record.last_seen,
        ) else {
            return true;
        };
        here.is_empty()
            || beat <= seen
            || states.is_empty()
            || states
                .iter()
                .any(|s| s.as_ref().is_none_or(|id| id == here || id.is_empty()))
    }
}

#[derive(Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(super) enum Source {
    Export,
    Restore,
    Pending,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub slug: String,
    pub sha256: String,
    pub worker_id: i64,
    pub source: Source,
    pub origin: Option<String>,
    pub here: Option<String>,
    pub first_seen: i64,
    pub last_seen: Option<i64>,
}

impl Record {
    pub(super) fn key(&self) -> (String, String, i64, i64, Option<String>) {
        (
            self.slug.clone(),
            self.sha256.clone(),
            self.worker_id,
            self.first_seen,
            self.origin.clone(),
        )
    }
}

#[derive(Serialize)]
struct Destination {
    id: i64,
    name: String,
    ok: bool,
    why: String,
    plain_http: bool,
}

pub(super) struct Preview {
    pub service: &'static Service,
    pub origin: Option<String>,
    known: bool,
    history: Vec<Value>,
    live: Vec<(i64, String)>,
    runs_on: Vec<String>,
    workers: Vec<Destination>,
}

fn elsewhere(live: &[(i64, String)], id: i64) -> String {
    live.iter()
        .filter(|(w, _)| *w != id)
        .map(|(_, name)| name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

impl Simulation {
    pub(super) fn preview(&self, obs: &Observations, entry: &Upload) -> Result<Preview, Error> {
        let slug = &entry.slug;
        let service = service(slug)?;
        let workers: HashMap<_, _> = obs.workers.iter().map(|w| (w.id, w)).collect();
        if workers.len() != obs.workers.len() {
            return Err(unavailable());
        }
        // A successful retry settles the pending rows of that file on that
        // worker written before it: rows in the ledger it saw, or from an
        // earlier second. A newer unanswered attempt stays visible.
        let rows: Vec<_> = obs
            .ledger
            .iter()
            .filter(|seed| {
                seed.source != Source::Pending
                    || !self.records.iter().any(|r| {
                        r.source == Source::Restore
                            && r.sha256 == seed.sha256
                            && r.worker_id == seed.worker_id
                            && (seed.first_seen < r.first_seen
                                || self.settled.contains(&seed.key()))
                    })
            })
            .chain(&self.records)
            .filter(|r| &r.slug == slug)
            .collect();
        let own = rows.iter().copied().filter(|r| r.sha256 == entry.sha256);
        let known = own.clone().any(|r| r.source != Source::Pending);
        let origins: BTreeSet<_> = own
            .filter_map(|r| r.origin.as_deref())
            .filter(|s| !s.is_empty())
            .collect();
        let mut history = vec![];
        let mut live_ids = BTreeSet::new();
        for row in rows {
            let same_file = row.sha256 == entry.sha256;
            if !same_file && !row.origin.as_deref().is_some_and(|o| origins.contains(o)) {
                continue;
            }
            let what = match row.source {
                Source::Export => "made here",
                Source::Restore => "restored here",
                Source::Pending => "restore sent here, no answer yet",
            };
            let worker = workers.get(&row.worker_id);
            if worker.is_some_and(|w| w.holds(row)) {
                live_ids.insert(row.worker_id);
            }
            let when = DateTime::from_timestamp(row.first_seen, 0).ok_or_else(unavailable)?;
            history.push(json!({
                "what": if same_file {what.to_owned()} else {format!("another backup of this node {what}")},
                "worker": worker.map_or_else(|| format!("a removed worker (#{})",row.worker_id), |w| w.name()),
                "when": when.format("%Y-%m-%d %H:%M:%S").to_string(),
            }));
        }
        let mut runs_on = vec![];
        for w in obs.workers.iter().filter(|w| w.runs(slug)) {
            let name = w.name();
            if !known && entry.made_on.as_ref() == Some(&name) {
                live_ids.insert(w.id);
            }
            runs_on.push(name);
        }
        runs_on.sort();
        let mut live: Vec<_> = live_ids
            .into_iter()
            .map(|id| (id, workers[&id].name()))
            .collect();
        live.sort_by(|a, b| a.1.cmp(&b.1));
        let mut boxes = vec![];
        for w in obs.workers.iter().filter(|w| !w.android && !w.desktop) {
            let why = if w.status != "online" {
                "offline".to_owned()
            } else if !w.features.iter().any(|s| s == "state_restore") {
                "its worker is too old to restore; update it".to_owned()
            } else if w.runs(slug) {
                format!("it already runs {}", service.name)
            } else {
                let names = elsewhere(&live, w.id);
                if names.is_empty() {
                    String::new()
                } else {
                    format!("this identity already runs on {names}")
                }
            };
            boxes.push(Destination {
                id: w.id,
                name: w.name(),
                ok: why.is_empty(),
                why,
                plain_http: w.plain_http,
            });
        }
        Ok(Preview {
            service,
            origin: origins.first().map(|s| s.to_string()),
            known,
            history,
            live,
            runs_on,
            workers: boxes,
        })
    }
}

impl Preview {
    pub(super) fn response(&self, id: &str, entry: &Upload) -> Value {
        let creates: Vec<_> = self
            .service
            .mounts
            .iter()
            .map(|(target, volume)| json!({"target":target,"volume":volume}))
            .collect();
        let (live_ids, live_on): (Vec<_>, Vec<_>) = self
            .live
            .iter()
            .map(|(id, name)| (*id, name.as_str()))
            .unzip();
        json!({
            "upload_id":id,"slug":entry.slug,"service":self.service.name,"bytes":entry.bytes,
            "sha256":entry.sha256,"known":self.known,"history":self.history,
            "live_ids":live_ids,"live_on":live_on,"runs_on":self.runs_on,
            "container":format!("cashpilot-{}",entry.slug),"creates":creates,"workers":self.workers,
        })
    }

    pub(super) fn check(
        &self,
        id: i64,
        body: &Selection,
        slug: &str,
        obs: &Observations,
    ) -> Result<String, Error> {
        let target = self
            .workers
            .iter()
            .find(|w| w.id == id)
            .ok_or_else(|| error(404, "No such worker, or it cannot run containers."))?;
        let others = elsewhere(&self.live, id);
        if !others.is_empty() {
            return Err(error(
                409,
                format!(
                    "This backup's identity already runs on {others}. Two boxes on one identity look to the provider like one node, which it may merge or ban. Remove the service there first; if that box is gone for good, delete it on the Fleet page. If you know it runs another node now, Forget this backup's rows for it under Settings, Device ids."
                ),
            ));
        }
        let name = &target.name;
        let service = &self.service.name;
        if !target.ok {
            return Err(error(
                409,
                format!("Cannot restore on {name}: {}.", target.why),
            ));
        }
        if target.plain_http && body.allow_plain_http != true {
            return Err(error(
                400,
                json!({"error":"restore_plain_http","message":format!("{name} is reached over plain HTTP, so the passphrase would cross your network unencrypted. Tick the checkbox that accepts this, or give that worker an HTTPS address.")}),
            ));
        }
        let typed = body
            .confirm_name
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if !self.known && typed != service.to_lowercase() && typed != slug.to_lowercase() {
            return Err(error(
                400,
                json!({"error":"restore_confirm_required","message":format!("This CashPilot did not make this file, so it cannot tell whose identity or wallet is inside. Type {service} to restore it anyway.")}),
            ));
        }
        if !obs.phrase_present {
            return Err(error(400, "Enter the passphrase the backup was made with."));
        }
        match obs.step_up {
            StepUp::Missing => Err(error(
                403,
                json!({"error":"step_up_required","message":format!("Restoring {service} on {name} puts a node identity or wallet there. Enter your password to continue.")}),
            )),
            StepUp::Failed => Err(error(
                403,
                json!({"error":"step_up_failed","message":"The password is not correct."}),
            )),
            StepUp::Limited => Err(error(
                429,
                "Too many login attempts. Try again in a few minutes.",
            )),
            StepUp::Confirmed => Ok(name.clone()),
        }
    }
}
