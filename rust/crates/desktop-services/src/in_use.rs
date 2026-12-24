//! Which services the user already uses (Go `eligibility`, `reminders_app.go` at
//! `056620b`). The screens show the sign-up link and code of a provider only for a
//! service that is surely not in use, and its account links only for one that is.

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::DesktopApp;
use cashpilot_desktop_earnings::collect::DEFAULT_RETENTION_DAYS;
use cashpilot_desktop_earnings::reminders::{effective_fleet_status, fleet_offline_after_secs};
use cashpilot_desktop_earnings::{fields, store};
use cashpilot_desktop_fleet::catalog_spec::{LeadServiceMeta, accepts_value};
use serde_json::{Value, json};

type Slugs = BTreeSet<String>;

/// One answer for every service. A service in neither list is not in use, unless
/// `all_unknown` says that a read failed that every service needs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InUse {
    pub in_use: Slugs,
    pub unknown: Slugs,
    pub all_unknown: bool,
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
        let mut out = InUse {
            all_unknown: self.all_unknown,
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

/// Go `credsConfigured` with `validateRequired`: what the balance reader and the
/// catalog need is saved, and every value has the form that the catalog asks for.
fn configured(catalog: &Catalog, slug: &str, credentials: &BTreeMap<String, String>) -> bool {
    let Some(service) = catalog.get(slug) else {
        return false;
    };
    let native = json!({ "docker": { "env": service.data()["native"]["env"] } });
    let docker = LeadServiceMeta::from_catalog(service).env_vars;
    let env = docker
        .into_iter()
        .chain(LeadServiceMeta::from_value(&native).env_vars);
    let mut env = env.filter(|var| !var.seed_file);
    credentials.values().any(|v| !v.trim().is_empty())
        && fields::field_flags(slug)
            .iter()
            .all(|(key, _, required)| !required || !blank(credentials, key))
        && env.all(|var| {
            let missing = blank(credentials, &var.key) && var.default.trim().is_empty();
            let value = credentials.get(&var.key).map_or("", String::as_str);
            !(var.required && missing) && accepts_value(&var, value)
        })
}

fn account_fields<'a>(catalog: &'a Catalog, slug: &str) -> Vec<&'a str> {
    let fields = catalog
        .get(slug)
        .and_then(|s| s.data()["referral"]["account_fields"].as_array());
    let fields = fields.into_iter().flatten();
    fields.filter_map(Value::as_str).collect()
}

fn account_groups(catalog: &Catalog) -> Vec<Vec<String>> {
    let mut groups: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for service in catalog.visible() {
        let group = service.data()["referral"]["account_group"].as_str();
        if let Some(group) = group.map(str::trim).filter(|g| !g.is_empty()) {
            groups
                .entry(group)
                .or_default()
                .push(service.slug().to_owned());
        }
    }
    groups.into_values().collect()
}

/// Reads and decides. It waits on the disk, so an async caller gives it a thread. A
/// read that fails never means "not in use": the services it decides are unknown.
pub fn read(app: &DesktopApp, catalog: &Catalog, now_ms: i64) -> InUse {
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
    let Ok(Ok((deployments, devices, balances, saved, removed))) = all else {
        return InUse {
            all_unknown: true,
            ..InUse::default()
        };
    };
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
        .into_iter()
        .map(|b| (b.platform, b.balance))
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
            Err(_) => {
                facts.unknown.insert(slug);
            }
        }
    }
    for slug in &(&facts.running | &facts.configured) | &facts.holding {
        let names = account_fields(catalog, &slug);
        if names.is_empty() || gone(&facts, &slug) {
            continue;
        }
        match app.get_credentials(&slug) {
            Ok(values) => {
                let missing = |name: &&str| {
                    account_field_key(&slug, name).is_none_or(|key| blank(&values, key))
                };
                if names.iter().any(missing) {
                    facts.missing_account.insert(slug);
                }
            }
            Err(_) => {
                facts.unknown.insert(slug);
            }
        }
    }
    facts.decide()
}
