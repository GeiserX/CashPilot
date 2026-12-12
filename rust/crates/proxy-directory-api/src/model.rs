use super::{Error, Result, StatusCode, error, invalid};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fmt};

/// Synthetic identifiers only. No address syntax or free-form diagnostic text.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(try_from = "String")]
pub struct Label(pub(crate) String);

impl TryFrom<String> for Label {
    type Error = Error;
    fn try_from(s: String) -> Result<Self> {
        if s.len() <= 80
            && s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b' ' | b'#'))
        {
            Ok(Self(s))
        } else {
            Err(invalid("label"))
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Observations {
    pub(crate) today: String,
    pub(crate) proxies: Vec<Value>,
    pub(crate) workers: Vec<Worker>,
    pub(crate) services: Vec<Service>,
    pub(crate) outcomes: Vec<Outcome>,
}

impl Observations {
    pub fn parse(data: Value) -> Result<Self> {
        let mut obs: Self = if data.is_null() {
            Self::default()
        } else {
            serde_json::from_value(data).map_err(|_| invalid("fixture"))?
        };
        if obs.today.is_empty() {
            obs.today = "2000-01-01".into();
        }
        date(&obs.today)?;
        for label in obs
            .workers
            .iter()
            .flat_map(|worker| {
                worker.line.iter().chain(
                    worker
                        .entries
                        .iter()
                        .filter_map(|entry| entry.exit.as_ref()),
                )
            })
            .chain(
                obs.outcomes
                    .iter()
                    .filter_map(|outcome| outcome.exit.as_ref()),
            )
        {
            if !super::metadata::synthetic_label(&label.0) {
                return Err(invalid("fixture"));
            }
        }
        Ok(obs)
    }
    pub(crate) fn worker(&self, wid: i64) -> Option<&Worker> {
        self.workers.iter().find(|w| w.id == wid)
    }
    pub(crate) fn outcome(&self, pid: i64, wid: i64, slug: Option<&Label>) -> Option<&Outcome> {
        self.outcomes
            .iter()
            .find(|o| o.proxy_id == pid && o.worker_id == wid && o.slug.as_ref() == slug)
    }
}

pub(crate) fn date(s: &str) -> Result<()> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| invalid("date"))?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Worker {
    pub id: i64,
    pub name: Label,
    pub line: Option<Label>,
    #[serde(default)]
    pub eligible: bool,
    #[serde(default)]
    pub supported: bool,
    #[serde(default)]
    pub direct: Vec<Label>,
    #[serde(default)]
    pub entries: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub proxy_id: i64,
    pub slug: Label,
    pub exit: Option<Label>,
    pub running: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Service {
    pub slug: Label,
    pub name: Option<Label>,
    pub risk_source: Option<Label>,
    pub devices_per_ip: Option<u32>,
    #[serde(default)]
    pub needs: Vec<Label>,
    #[serde(default)]
    pub volumes: Vec<Label>,
    #[serde(default)]
    pub records: Vec<Record>,
    #[serde(default)]
    pub prohibited: bool,
    #[serde(default)]
    pub unavailable: bool,
    #[serde(default)]
    pub step_up_required: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub worker_id: i64,
    pub volumes: Vec<Label>,
    #[serde(default)]
    pub refused: bool,
    pub routed_via: Option<i64>,
}

/// Worker facts keyed by the exact directory row, never an HTTP response body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outcome {
    pub proxy_id: i64,
    pub worker_id: i64,
    pub slug: Option<Label>,
    pub exit: Option<Label>,
    pub country: Option<Label>,
    pub ms: Option<u64>,
    #[serde(default)]
    pub tested: bool,
    #[serde(default)]
    pub deployed: bool,
    #[serde(default)]
    pub started: bool,
    #[serde(default)]
    pub stopped: bool,
    #[serde(default)]
    pub pending: bool,
    #[serde(default)]
    pub removed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CopyState {
    pub worker_id: i64,
    pub slug: Label,
    #[serde(default)]
    pub stopped_by_cap: bool,
    #[serde(default)]
    pub removing: bool,
    #[serde(default)]
    pub acknowledged: Vec<Label>,
}

#[derive(Clone, Default)]
pub(crate) struct Settings {
    pub name: String,
    pub kind: String,
    pub label: Option<String>,
    pub rotating: bool,
    pub cap_bytes: Option<u64>,
    pub threshold_pct: u64,
    pub reset_day: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Proxy {
    pub id: i64,
    pub settings: Settings,
    pub used_bytes: u64,
    pub period_start: Option<String>,
    pub capped_at: Option<String>,
    pub last_exit: Option<Label>,
    pub last_country: Option<Label>,
    pub last_checked_at: Option<String>,
    pub last_test: Value,
    pub copies: BTreeMap<(i64, Label), CopyState>,
}

#[derive(Default)]
pub struct Directory {
    pub(crate) rows: BTreeMap<i64, Proxy>,
    pub(crate) last_id: i64,
}

impl Directory {
    pub(crate) fn get(&self, pid: i64) -> Result<&Proxy> {
        self.rows
            .get(&pid)
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "api.no_such_proxy"))
    }
    pub(crate) fn get_mut(&mut self, pid: i64) -> Result<&mut Proxy> {
        self.rows
            .get_mut(&pid)
            .ok_or_else(|| error(StatusCode::NOT_FOUND, "api.no_such_proxy"))
    }
}
