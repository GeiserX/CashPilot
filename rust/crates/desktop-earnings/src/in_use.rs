//! Which services the user already uses (Go `eligibility`, `reminders_app.go` at
//! `056620b`). The screens show the sign-up link and code of a provider only for a
//! service that is surely not in use, and its account links only for one that is. The
//! reminders read the same answer.

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_desktop_app::DesktopApp;

use crate::collect::DEFAULT_RETENTION_DAYS;
use crate::reminders::{effective_fleet_status, fleet_offline_after_secs};
use crate::store::DailyBalance;
use crate::{EarningsCatalog, ServiceMeta, fields, store};

type Slugs = BTreeSet<String>;

/// One answer for every service. A service in neither list is not in use, unless
/// `all_unknown` says that a read failed that every service needs.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct InUse {
    pub in_use: Slugs,
    pub unknown: Slugs,
    pub all_unknown: bool,
    /// In use, or a balance above 0 is left even after a removal. Only the reminders
    /// read it, never the links.
    pub money: Slugs,
    /// The balances that were read, the oldest first.
    pub balances: Vec<DailyBalance>,
    /// The first read that failed. The reminders then say "could not check".
    pub error: Option<String>,
}

impl InUse {
    fn failed(why: String) -> Self {
        Self {
            all_unknown: true,
            error: Some(why),
            ..Self::default()
        }
    }

    /// Go `linkShown`: a provider with a referral link shows its account link only
    /// while it is surely in use. Any other provider always shows it.
    pub fn link_shown(&self, service: &ServiceMeta) -> bool {
        let referral =
            !service.referral_code.trim().is_empty() && !service.signup_url.trim().is_empty();
        !referral || self.in_use.contains(&service.slug)
    }
}

/// What was read.
#[derive(Debug, Default, Clone)]
pub struct Facts {
    /// Deployed here, or reported by a worker or phone that is online.
    pub running: Slugs,
    /// The latest balance is above 0.
    pub holding: Slugs,
    /// Every credential that is needed is saved.
    pub configured: Slugs,
    pub removed: Slugs,
    pub removed_unknown: bool,
    pub unknown: Slugs,
    pub all_unknown: bool,
    /// It can run without an account, and no complete account is saved.
    pub missing_account: Slugs,
    /// Services that run on one provider account.
    pub groups: Vec<Vec<String>>,
}

impl Facts {
    fn link(&self, out: &mut InUse, slug: &str, used: bool, unknown: bool) {
        let running = self.running.contains(slug);
        let removal_counts = used || self.configured.contains(slug) || self.holding.contains(slug);
        if self.removed.contains(slug) && !running {
            out.in_use.remove(slug);
            out.unknown.remove(slug);
        } else if unknown
            || self.unknown.contains(slug)
            || (self.removed_unknown && !running && removal_counts)
        {
            out.in_use.remove(slug);
            out.unknown.insert(slug.to_owned());
        } else if used && !self.missing_account.contains(slug) {
            out.in_use.insert(slug.to_owned());
            out.unknown.remove(slug);
        }
    }

    /// Go `decideEligibility`: a removal beats a read that failed, that beats "in use",
    /// and that beats "not in use". One order for a service and for its group.
    pub fn decide(&self) -> InUse {
        let on_account =
            |slug: &&String| !self.missing_account.contains(*slug) && !self.unknown.contains(*slug);
        let set_up = self.configured.difference(&self.removed);
        let used = self.running.iter().chain(set_up).filter(on_account);
        let mut out = InUse {
            all_unknown: self.all_unknown,
            money: self.holding.iter().chain(used).cloned().collect(),
            ..InUse::default()
        };
        if self.all_unknown {
            return out;
        }
        let used: Slugs = &(&self.running | &self.configured) | &self.holding;
        for slug in &used | &self.unknown {
            self.link(&mut out, &slug, used.contains(&slug), false);
        }
        for group in &self.groups {
            let used = group.iter().any(|s| out.in_use.contains(s));
            let unknown = group.iter().any(|s| out.unknown.contains(s));
            if !used && !unknown {
                continue;
            }
            for slug in group {
                let not_known = out.unknown.contains(slug) || !used;
                self.link(&mut out, slug, used, not_known);
            }
        }
        out
    }
}

/// Go `AccountFieldKey`: "email" is `MYSTNODES_EMAIL` for mysterium.
fn account_field_key(slug: &str, name: &str) -> Option<&'static str> {
    let suffix = format!("_{}", name.trim().to_uppercase());
    let mut fields = fields::field_flags(slug).into_iter();
    fields
        .find(|(key, _, required)| *required && key.ends_with(&suffix))
        .map(|(key, _, _)| key)
}

fn blank(credentials: &BTreeMap<String, String>, key: &str) -> bool {
    credentials.get(key).is_none_or(|v| v.trim().is_empty())
}

/// Go `credsConfigured`: what the balance reader and the catalog need is saved, and
/// every value has the form that the catalog asks for.
fn configured(
    catalog: &dyn EarningsCatalog,
    slug: &str,
    credentials: &BTreeMap<String, String>,
) -> bool {
    credentials.values().any(|v| !v.trim().is_empty())
        && fields::field_flags(slug)
            .iter()
            .all(|(key, _, required)| !required || !blank(credentials, key))
        && catalog.required_credentials_met(slug, credentials)
}

fn account_groups(catalog: &dyn EarningsCatalog) -> Vec<Vec<String>> {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for service in catalog.list() {
        let group = service.referral_account_group.trim();
        if !group.is_empty() {
            groups
                .entry(group.to_owned())
                .or_default()
                .push(service.slug);
        }
    }
    groups.into_values().collect()
}

/// Reads and decides. It waits on the disk, so an async caller gives it a thread. A
/// read that fails never means "not in use": the services it decides are unknown.
pub fn read(app: &DesktopApp, catalog: &dyn EarningsCatalog, now_ms: i64) -> InUse {
    let days = app.live_config().map_or(0, |c| c.retention_days);
    let days = if days > 0 {
        days
    } else {
        DEFAULT_RETENTION_DAYS
    };
    let all = app.with_store(|s| -> Result<_, String> {
        let db = s.connection();
        let text = |e: rusqlite::Error| e.to_string();
        Ok((
            store::deployment_slugs(db).map_err(text)?,
            store::fleet_devices(db)?,
            store::daily_balances(db, i64::from(days) + 1, now_ms).map_err(text)?,
            cashpilot_desktop_app::list_credential_slugs(s).map_err(|e| e.to_string())?,
            store::removed_slugs(db).map_err(text),
        ))
    });
    let (deployments, devices, balances, saved, removed) = match all {
        Ok(Ok(all)) => all,
        Ok(Err(why)) => return InUse::failed(why),
        Err(why) => return InUse::failed(why.to_string()),
    };
    let mut error = removed.as_ref().err().cloned();
    let mut facts = Facts {
        running: deployments.into_iter().collect(),
        removed_unknown: removed.is_err(),
        removed: removed.unwrap_or_default(),
        groups: account_groups(catalog),
        ..Facts::default()
    };
    for device in devices {
        let limit = fleet_offline_after_secs(&device.kind);
        if effective_fleet_status(&device.status, &device.last_seen, limit, now_ms) == "online" {
            facts.running.extend(device.services);
        }
    }
    // The oldest is first, so the last one of a service stays.
    let latest: BTreeMap<_, _> = balances
        .iter()
        .map(|b| (b.platform.clone(), b.balance))
        .collect();
    let above = latest.into_iter().filter(|(_, balance)| *balance > 0.0);
    facts.holding = above.map(|(slug, _)| slug).collect();
    // The credentials of a removed service decide nothing, so they are not read.
    let gone =
        |facts: &Facts, slug: &str| facts.removed.contains(slug) && !facts.running.contains(slug);
    for slug in saved {
        if gone(&facts, &slug) {
            continue;
        }
        match app.get_credentials(&slug) {
            Ok(values) if configured(catalog, &slug, &values) => {
                facts.configured.insert(slug);
            }
            Ok(_) => {}
            Err(why) => {
                error.get_or_insert(why.to_string());
                facts.unknown.insert(slug);
            }
        }
    }
    for slug in &(&facts.running | &facts.configured) | &facts.holding {
        let service = catalog.get(&slug);
        let names = service.map_or_else(Vec::new, |s| s.referral_account_fields);
        if names.is_empty() || gone(&facts, &slug) {
            continue;
        }
        match app.get_credentials(&slug) {
            Ok(values) => {
                let missing = |name: &String| {
                    account_field_key(&slug, name).is_none_or(|key| blank(&values, key))
                };
                if names.iter().any(missing) {
                    facts.missing_account.insert(slug);
                }
            }
            Err(why) => {
                error.get_or_insert(why.to_string());
                facts.unknown.insert(slug);
            }
        }
    }
    InUse {
        balances,
        error,
        ..facts.decide()
    }
}
