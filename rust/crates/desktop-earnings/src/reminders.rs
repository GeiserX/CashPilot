//! E07 `GetReminders` and E08 `ReminderAction` (Go `reminders_app.go` at
//! `9aeb83bc`), on the `desktop-obligations` engine.

use crate::credentials::CHECK_SLUGS;
use crate::in_use::{self, InUse};
use crate::{EarningsApp, ServiceMeta, fields, store};
use cashpilot_desktop_app::{AppState, ReminderItem, shown_address};
use cashpilot_desktop_obligations::{self as ob, Facts, Key, State};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub use cashpilot_desktop_runtime::fleet_times::{
    FLEET_OFFLINE_AFTER_MOBILE_SECS, FLEET_OFFLINE_AFTER_SECS, FLEET_REAP_AFTER_SECS,
    fleet_offline_after_secs,
};

/// Go `RemindersView`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemindersView {
    pub joined: bool,
    pub server_url: String,
    pub unknown: bool,
    pub items: Vec<ReminderItem>,
    pub muted: Vec<ob::Muted>,
}

/// Go `store.EffectiveFleetStatus` (`store.go:1321-1334`).
pub fn effective_fleet_status(
    status: &str,
    last_seen: &str,
    threshold_secs: i64,
    now_ms: i64,
) -> String {
    if status != "online" {
        return status.to_owned();
    }
    let Ok(seen) = chrono::DateTime::parse_from_rfc3339(last_seen) else {
        return status.to_owned();
    };
    if now_ms - seen.timestamp_millis() > threshold_secs * 1000 {
        return "offline".to_owned();
    }
    status.to_owned()
}

/// The engine's view of a catalog service.
pub fn obligation_service(svc: &ServiceMeta) -> ob::Service {
    ob::Service {
        slug: svc.slug.clone(),
        name: svc.name.clone(),
        status: svc.status.clone(),
        custom: svc.custom,
        website: svc.website.clone(),
        signup_url: svc.signup_url.clone(),
        cashout_method: svc.cashout.method.clone(),
        cashout_dashboard_url: svc.cashout.dashboard_url.clone(),
        cashout_notes: svc.cashout.notes.clone(),
        obligations: svc.obligations.clone(),
    }
}

/// Go `hasClock`.
fn has_clock(svc: &ServiceMeta) -> bool {
    svc.obligations.iter().any(|r| !r.when.since.is_empty())
}

fn today(now_ms: i64) -> NaiveDate {
    chrono::DateTime::from_timestamp_millis(now_ms)
        .map(|t| t.with_timezone(&chrono::Local).date_naive())
        .unwrap_or_default()
}

/// What the window calls a value, as `AppState` holds it.
fn window_shape<T: serde::de::DeserializeOwned>(value: &impl Serialize) -> Result<T, String> {
    serde_json::to_value(value)
        .and_then(serde_json::from_value)
        .map_err(|e| e.to_string())
}

/// The part of `AppState` that this crate knows.
struct MoneyPart {
    earnings: Vec<cashpilot_desktop_app::EarningsRecord>,
    summary: cashpilot_desktop_app::EarningsSummary,
    reminders: cashpilot_desktop_app::RemindersView,
    collector_fields: BTreeMap<String, Vec<serde_json::Value>>,
    credential_checks: Vec<String>,
    balance_readers: Vec<String>,
    used: InUse,
}

impl MoneyPart {
    fn fill(self, state: &mut AppState) {
        state.earnings = self.earnings;
        state.summary = self.summary;
        state.reminders = self.reminders;
        state.collector_fields = self.collector_fields;
        state.credential_checks = self.credential_checks;
        state.balance_readers = self.balance_readers;
        state.in_use = self.used.in_use.into_iter().collect();
        state.in_use_unknown = self.used.unknown.into_iter().collect();
        state.in_use_all_unknown = self.used.all_unknown;
    }
}

impl EarningsApp {
    /// Go `remindersServer`.
    fn reminders_server(&self) -> (bool, String) {
        // Go `refreshConfig` (`reminders_app.go:41`).
        let _ = self.app.reload_config();
        self.joined_server()
    }

    /// Go `remindersServer` after `refreshConfig` (`reminders_app.go:42-45`):
    /// the config already in memory decides, read without the config lock.
    fn joined_server(&self) -> (bool, String) {
        let Ok(config) = self.app.live_config() else {
            return (false, String::new());
        };
        if config.mode != crate::collect::MODE_FOLLOWER {
            return (false, String::new());
        }
        (
            true,
            // The window gets this address, never a login that is in it.
            shown_address(config.upstream_url.trim())
                .trim_end_matches('/')
                .to_owned(),
        )
    }

    /// Go `toUSD`.
    fn to_usd(&self, amount: f64, currency: &str) -> Option<f64> {
        if currency == "USD" {
            return Some(amount);
        }
        self.exchange.to_usd(amount, currency)
    }

    /// Go `minimumIn`.
    fn minimum_in(&self, cash: &crate::Cashout, currency: &str) -> Option<f64> {
        let minimum = cash.min_amount;
        if minimum <= 0.0 {
            return None;
        }
        let declared = cash.currency.trim().to_uppercase();
        if declared.is_empty() || currency.is_empty() || declared == currency {
            return Some(minimum);
        }
        self.exchange.to_display(minimum, &declared, currency)
    }

    /// Go `reminderFacts`: what the engine needs for every service that is used here
    /// or holds a balance (`money`). After a failed read nothing is sure.
    #[allow(clippy::type_complexity)]
    fn reminder_facts(
        &self,
        used: &InUse,
    ) -> Result<(BTreeMap<String, Facts>, BTreeMap<String, String>), String> {
        if let Some(why) = &used.error {
            return Err(why.clone());
        }
        let mut by_platform: BTreeMap<&str, Vec<&store::DailyBalance>> = BTreeMap::new();
        for b in &used.balances {
            by_platform.entry(&b.platform).or_default().push(b);
        }

        let mut out = BTreeMap::new();
        let mut accounts = BTreeMap::new();
        for slug in &used.money {
            let Some(svc) = self.catalog.get(slug) else {
                continue;
            };
            if !ob::in_use(&obligation_service(&svc)) {
                continue;
            }
            let mut f = Facts {
                collected: self.collectors.supports(slug),
                ..Default::default()
            };
            if let Some(days) = by_platform.get(slug.as_str())
                && let Some(latest) = days.last()
            {
                accounts.insert(slug.clone(), latest.account_id.clone());
                let (balance, currency) = (latest.balance, latest.currency.to_uppercase());
                f.balance = Some(balance);
                f.currency = currency.clone();
                f.balance_usd = self.to_usd(balance, &currency);
                f.minimum = self.minimum_in(&svc.cashout, &currency);
                for d in days {
                    if d.account_id != latest.account_id
                        || d.pool_address_hash != latest.pool_address_hash
                        || d.currency.to_lowercase() != currency.to_lowercase()
                    {
                        continue;
                    }
                    if let Some(day) = ob::parse_day(&d.day) {
                        f.readings.push(ob::Reading {
                            day,
                            balance: d.balance,
                        });
                    }
                }
                if has_clock(&svc) {
                    let payouts = self
                        .app
                        .with_store(|s| store::list_payouts(s.connection(), slug))?
                        .map_err(|e| e.to_string())?;
                    for p in payouts {
                        if let Some(day) = ob::parse_day(&p.paid_on) {
                            f.payouts.push(day);
                        }
                    }
                }
            }
            out.insert(slug.clone(), f);
        }
        Ok((out, accounts))
    }

    /// Go `evaluateReminders` (`reminders_app.go:131-182`).
    fn evaluate_reminders(
        &self,
        now_ms: i64,
        used: &InUse,
    ) -> Result<(ob::Evaluation, BTreeMap<Key, State>), String> {
        let (rows, anchors) = self.app.with_store(|s| -> Result<_, String> {
            let c = s.connection();
            Ok((
                ob::store::list_state(c).map_err(|e| e.to_string())?,
                ob::store::list_anchors(c).map_err(|e| e.to_string())?,
            ))
        })??;
        let mut state: BTreeMap<Key, State> = rows
            .into_iter()
            .map(|r| ((r.slug, r.rule), r.state))
            .collect();
        let (facts, accounts) = self.reminder_facts(used)?;
        let scoped: BTreeSet<Key> = anchors
            .iter()
            .map(|a| (a.slug.clone(), a.rule.clone()))
            .collect();
        for key in scoped {
            let st = state.entry(key).or_default();
            st.anchor_at.clear();
            st.anchor_censored = false;
        }
        for an in &anchors {
            if accounts.get(&an.slug).map(String::as_str).unwrap_or("") != an.account_id {
                continue;
            }
            let st = state.entry((an.slug.clone(), an.rule.clone())).or_default();
            st.anchor_at = an.anchor_at.clone();
            st.anchor_censored = an.anchor_censored;
        }
        let services: Vec<ob::Service> =
            self.catalog.list().iter().map(obligation_service).collect();
        let mut ev = ob::evaluate(&services, &facts, &state, today(now_ms), &self.locale());
        // The reminder of a provider that is removed or not sure keeps its text and
        // loses its link.
        for item in &mut ev.items {
            let service = self.catalog.get(&item.slug);
            if service.is_some_and(|s| !used.link_shown(&s)) {
                item.url.clear();
            }
        }
        for anchor in &ev.anchors {
            let account = accounts.get(&anchor.slug).cloned().unwrap_or_default();
            self.app
                .with_store_mut(|s| {
                    s.write(|tx| {
                        Ok(ob::store::set_account_anchor(
                            tx,
                            &anchor.slug,
                            &anchor.rule,
                            &account,
                            &anchor.at,
                            anchor.censored,
                        )?)
                    })
                })?
                .map_err(|e| e.to_string())?;
        }
        Ok((ev, state))
    }

    /// Go `remindersView`.
    fn reminders_view(&self) -> Result<RemindersView, String> {
        let _ = self.app.reload_config();
        self.reminders_view_loaded(&self.in_use())
    }

    /// Go `eligibility`: one read for the links and the reminders.
    fn in_use(&self) -> InUse {
        in_use::read(&self.app, self.catalog.as_ref(), self.clock.now_ms())
    }

    /// Go `remindersView` on the config already reloaded.
    fn reminders_view_loaded(&self, used: &InUse) -> Result<RemindersView, String> {
        let mut view = RemindersView::default();
        let (joined, server) = self.joined_server();
        if joined {
            view.joined = true;
            view.server_url = server;
            return Ok(view);
        }
        match self.evaluate_reminders(self.clock.now_ms(), used) {
            Ok((ev, _)) => {
                view.items = ev.items;
                view.muted = ev.muted;
                let _ = self.app.set_reminders(view.items.clone());
                Ok(view)
            }
            Err(e) => {
                view.unknown = true;
                Err(e)
            }
        }
    }

    /// Go `reminders`: the panel for `GetAppState`; a failure is `unknown`.
    pub fn reminders(&self) -> RemindersView {
        let _ = self.app.reload_config();
        self.reminders_loaded(&self.in_use())
    }

    /// [`Self::reminders`] on the config already reloaded.
    fn reminders_loaded(&self, used: &InUse) -> RemindersView {
        match self.reminders_view_loaded(used) {
            Ok(v) => v,
            Err(_) => RemindersView {
                unknown: true,
                ..Default::default()
            },
        }
    }

    /// Go `GetAppState` (`app.go:803-815`): the config is read again and the
    /// reminders evaluated, so a join or a change another process saved shows.
    ///
    /// The money part is read here too: the latest earnings, the summary made from the same
    /// rows, the credential fields and the services whose login can be tested.
    pub async fn get_app_state(self: &Arc<Self>) -> Result<AppState, String> {
        self.app.ready()?;
        // Go `refreshConfig` (`reminders_app.go:41`). Another process can hold
        // config.json.lock, so the wait runs on a blocking task with an end, never on
        // this async worker.
        match self.app.reload_config_off_worker().await {
            Err(error) if error == cashpilot_desktop_app::ERR_SETTINGS_LOCKED => return Err(error),
            _ => {}
        }
        // The database is on the disk, so its reads stay off this async worker too.
        let app = Arc::clone(self);
        let money = tokio::task::spawn_blocking(move || app.money_part())
            .await
            .map_err(|e| e.to_string())??;
        // The bell reads the reminders, so this comes after `money_part` stored them.
        let mut state = self.app.get_app_state().await?;
        money.fill(&mut state);
        Ok(state)
    }

    fn money_part(&self) -> Result<MoneyPart, String> {
        let used = self.in_use();
        let view = self.reminders_loaded(&used);
        let _ = self.app.set_reminders(if view.joined {
            Vec::new()
        } else {
            view.items.clone()
        });
        // The services that ended are in it too, each once, with the balance that the summary
        // counts (`with_ended_balances` adds the same rows to the answer without this crate).
        let latest = self.latest_earnings()?;
        let summary = self.compute_earnings_summary_at(&latest, self.clock.now_ms());
        Ok(MoneyPart {
            balance_readers: self.balance_readers(),
            earnings: latest.iter().map(|row| row.to_record()).collect(),
            summary: window_shape(&summary)?,
            reminders: window_shape(&view)?,
            collector_fields: window_shape(&fields::all_fields(&self.locale()))?,
            credential_checks: CHECK_SLUGS
                .iter()
                .filter(|slug| !self.discontinued(slug))
                .map(|slug| (*slug).to_owned())
                .collect(),
            used,
        })
    }

    /// E07: Go `GetReminders`.
    pub fn get_reminders(&self) -> Result<RemindersView, String> {
        self.app.ready()?;
        self.reminders_view()
    }

    /// E08: Go `ReminderAction` (`reminders_app.go:88-114`).
    pub fn reminder_action(
        &self,
        slug: &str,
        rule: &str,
        action: &str,
        occurrence: &str,
        days: i64,
    ) -> Result<RemindersView, String> {
        self.app.ready()?;
        if self.reminders_server().0 {
            return Err(self.t("go.app.reminders.joined", &[]));
        }
        let Some(svc) = self.catalog.get(slug) else {
            return Err(ob::ERR_UNKNOWN_REMINDER.to_owned());
        };
        // Read, decide and write as one step, so two actions never decide from
        // the same stored row.
        let _action = self
            .reminder_action_mu
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let now = self.clock.now_ms();
        let (ev, state) = self.evaluate_reminders(now, &self.in_use())?;
        let row = state
            .get(&(slug.to_owned(), rule.to_owned()))
            .cloned()
            .unwrap_or_default();
        let change = ob::decide(
            &obligation_service(&svc),
            &ev,
            &row,
            rule,
            action,
            occurrence,
            days,
            today(now),
        )
        .map_err(str::to_owned)?;
        self.app
            .with_store_mut(|s| s.write(|tx| Ok(ob::store::set_action(tx, slug, rule, &change)?)))?
            .map_err(|e| e.to_string())?;
        // The action is saved. Go returns the error of this new read, which looks like an
        // action that failed; here the panel says "could not check" instead.
        Ok(self.reminders())
    }
}
