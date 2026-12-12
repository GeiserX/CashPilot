use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const LIMIT: usize = 256;

/// The current account screen and the saved history it was prepared against.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewResult {
    pub screen: Screen,
    pub report: CommittedReport,
}

/// Host-supplied totals and income rows for the synthetic Repocket USD sample.
/// A pending grouping proposal has no effect on these values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommittedReport {
    pub balance_usd: f64,
    pub accrued_usd: f64,
    pub income_csv: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screen {
    pub accounts: Vec<Account>,
    pub preview: Option<Preview>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// Unique, snapshot-local handle, never a provider or registry identifier.
    pub key: String,
    /// Public service slug.
    pub platform: String,
    pub source: Source,
    #[serde(default)]
    pub legacy: bool,
    pub first_date: NaiveDate,
    pub last_date: NaiveDate,
    pub balance: f64,
    pub currency: String,
    pub retired: bool,
    /// Display number assigned by the host, shared by members of a group.
    pub group: Option<usize>,
    pub pending: Option<Pending>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Server,
    Worker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pending {
    pub group: usize,
    pub effective_date: NaiveDate,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    Future,
    History,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    /// Account keys. Order is immaterial.
    pub ids: Vec<String>,
    pub scope: Scope,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    /// Host correlation handle, never a signed token.
    pub key: String,
    pub selection: Selection,
    pub effective_date: NaiveDate,
    pub before: Figures,
    pub after: Figures,
    pub changes: Vec<Change>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub date: NaiveDate,
    pub before: Figures,
    pub after: Figures,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Figures {
    pub balances: BTreeMap<String, f64>,
    pub accrued_native: BTreeMap<String, f64>,
    pub accrued_usd: Option<f64>,
    pub unpriced: bool,
}

/// Intents only. The host retains the actual proposal and checks its validity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Response {
    Preview(Selection),
    Cancel { key: String },
    Confirm { key: String, selection: Selection },
}

fn slug(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl Figures {
    fn valid(&self) -> bool {
        self.accrued_usd.is_none_or(f64::is_finite)
            && self
                .balances
                .iter()
                .chain(&self.accrued_native)
                .all(|(unit, value)| slug(unit, 16) && value.is_finite())
    }
}

impl Screen {
    pub fn valid(&self) -> bool {
        let mut accounts = BTreeMap::new();
        for row in &self.accounts {
            if row.key.trim().is_empty()
                || accounts.insert(&row.key, &row.platform).is_some()
                || !slug(&row.platform, 64)
                || !slug(&row.currency, 16)
                || !row.balance.is_finite()
                || row.first_date > row.last_date
            {
                return false;
            }
        }
        let Some(p) = &self.preview else { return true };
        let ids = &p.selection.ids;
        if !(1..=LIMIT).contains(&ids.len()) {
            return false;
        }
        let Some(platform) = accounts.get(&ids[0]) else {
            return false;
        };
        let mut seen = BTreeSet::new();
        !p.key.trim().is_empty()
            && ids
                .iter()
                .all(|id| seen.insert(id) && accounts.get(id) == Some(platform))
            && p.before.valid()
            && p.after.valid()
            && p.changes
                .iter()
                .all(|c| c.before.valid() && c.after.valid())
            && p.changes.windows(2).all(|pair| pair[0].date < pair[1].date)
            && match p.selection.scope {
                Scope::Future => p.changes.is_empty() && p.before == p.after,
                Scope::History => p.changes.iter().all(|c| c.date >= p.effective_date),
            }
    }
}
