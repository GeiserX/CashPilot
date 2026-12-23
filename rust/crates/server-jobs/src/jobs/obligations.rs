//! Hourly `Obligations` job (`app/main.py:_run_obligations`, `_push_tax_reminder`,
//! `_push_obligation_summary`, `_evaluate_obligations`).
//!
//! Calls `cashpilot_claims_api::reminders::evaluate_in` without modifying `claims-api`,
//! enforces the `account_url` link rule (`cashout.dashboard_url` or empty, never a
//! sign-up or marketing page), persists updated anchors, and pushes individual or
//! summary notifications in the owner's language.

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_claims_api::{
    calendar::Facts,
    reminders::{self, State as ObligationState},
};
use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_notifications::PushDecision;
use cashpilot_scheduler::Outcome;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use rusqlite::params;
use serde_json::{Value, json};

use crate::ServerJobs;
use crate::notify::{background_locale, device_masks, owner_local_time, push_alert, translate};

/// Maximum individual obligation pushes before collapsing into one summary push (`app/main.py`).
pub const OBLIGATION_SUMMARY_OVER: usize = 3;
/// Tax reminder dismissal config key (`app/income_export.py:TAX_REMINDER_KEY`).
pub const TAX_REMINDER_KEY: &str = "tax_export_reminder_done";
/// Tax export documentation URL (`app/main.py:TAX_EXPORT_DOC`).
pub const TAX_EXPORT_DOC: &str = "https://geiserx.github.io/CashPilot/income-export/";

/// Current 3.x `account_url` rule: return `cashout.dashboard_url` when present and non-empty,
/// otherwise empty string (never `website` or `signup_url`).
pub fn account_url(service: &Value) -> String {
    service
        .get("cashout")
        .and_then(|c| c.get("dashboard_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or("")
        .to_owned()
}

fn tax_reminder_year(today: NaiveDate, done_on: Option<&str>) -> Option<i32> {
    if today.month() != 1 {
        return None;
    }
    if let Some(raw) = done_on
        && let Ok(done) = NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        && done.year() == today.year()
    {
        return None;
    }
    Some(today.year() - 1)
}

fn has_income_in_year(jobs: &ServerJobs, year: i32) -> bool {
    let like = format!("{year}-%");
    jobs.store
        .with_connection(|conn| -> rusqlite::Result<bool> {
            let e: i64 = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM earnings WHERE date LIKE ?1 AND balance > 0)",
                    [&like],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if e == 1 {
                return Ok(true);
            }
            let p: i64 = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM payouts WHERE confirmed = 1 AND detected_at LIKE ?1 AND amount > 0)",
                    [&like],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            Ok(p == 1)
        })
        .unwrap_or(false)
}

async fn push_tax_reminder(jobs: &ServerJobs, now: DateTime<Utc>, today: NaiveDate, locale: &str) {
    let done_on = {
        let store = jobs.store.clone();
        tokio::task::spawn_blocking(move || store.get_config(TAX_REMINDER_KEY).ok().flatten())
            .await
            .ok()
            .flatten()
    };
    let Some(year) = tax_reminder_year(today, done_on.as_deref()) else {
        return;
    };
    let jobs_c = jobs.clone();
    let has_income = tokio::task::spawn_blocking(move || has_income_in_year(&jobs_c, year))
        .await
        .unwrap_or(false);
    if !has_income {
        return;
    }
    let subject = format!("tax-export:{year}:closed");
    let closed_text = translate(locale, "reminders.tax.closed", &[("year", json!(year))]);
    let body = format!("{closed_text}\n{TAX_EXPORT_DOC}");
    let alert_id = {
        let store = jobs.store.clone();
        let catalog = jobs.catalog.clone();
        let subj = subject.clone();
        let msg = body.clone();
        tokio::task::spawn_blocking(move || {
            let masks = device_masks(&catalog, None);
            store
                .with_connection_mut(|conn| {
                    let mut ns = NotificationStore::new(conn, &masks)?;
                    ns.record_alert(&StoreAlert::new("reminder", &subj, &msg), now)
                })
                .ok()
                .flatten()
        })
        .await
        .ok()
        .flatten()
    };
    if let Some(alert_id) = alert_id {
        let title = translate(locale, "reminders.tax.push_title", &[("year", json!(year))]);
        let _ = push_alert(
            jobs, "reminder", &subject, &title, &body, alert_id, None, now,
        )
        .await;
    }
}

fn load_obligation_state(jobs: &ServerJobs) -> Result<ObligationState, String> {
    jobs.store
        .with_connection(|conn| -> rusqlite::Result<ObligationState> {
            let mut out: ObligationState = BTreeMap::new();
            let exists: i64 = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'obligation_state')",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if exists == 0 {
                return Ok(out);
            }
            let mut stmt = conn.prepare(
                "SELECT slug, rule, done_for, done_at, snoozed_until, muted, anchor_at, anchor_censored
                 FROM obligation_state",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5).unwrap_or(0) != 0,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, i64>(7).unwrap_or(0) != 0,
                ))
            })?;
            for row in rows {
                let (slug, rule_id, done_for, done_at, snoozed, muted, anchor_at, anchor_censored) =
                    row?;
                out.entry(slug).or_default().insert(
                    rule_id,
                    json!({
                        "done_for": done_for.unwrap_or_default(),
                        "done_at": done_at,
                        "snoozed_until": snoozed,
                        "muted": muted,
                        "anchor_at": anchor_at,
                        "anchor_censored": anchor_censored,
                    }),
                );
            }
            Ok(out)
        })
        .map_err(|e| e.to_string())
}

fn save_anchor_updates(jobs: &ServerJobs, before: &ObligationState, after: &ObligationState) {
    let _ = jobs.store.with_connection(|conn| -> rusqlite::Result<()> {
        for (slug, rules) in after {
            for (rule_id, row) in rules {
                let prev = before.get(slug).and_then(|m| m.get(rule_id));
                let cur_anchor = row.get("anchor_at").and_then(Value::as_str);
                let prev_anchor = prev
                    .and_then(|p| p.get("anchor_at"))
                    .and_then(Value::as_str);
                let cur_censored = row
                    .get("anchor_censored")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let prev_censored = prev
                    .and_then(|p| p.get("anchor_censored"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if cur_anchor != prev_anchor || cur_censored != prev_censored {
                    let _ = conn.execute(
                        "INSERT INTO obligation_state (slug, rule, anchor_at, anchor_censored)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(slug, rule) DO UPDATE SET
                           anchor_at = excluded.anchor_at,
                           anchor_censored = excluded.anchor_censored",
                        params![slug, rule_id, cur_anchor, i64::from(cur_censored)],
                    );
                }
            }
        }
        Ok(())
    });
}

fn build_facts_for_in_use(jobs: &ServerJobs) -> Result<BTreeMap<String, Facts>, String> {
    jobs.store
        .with_connection(|conn| -> rusqlite::Result<BTreeMap<String, Facts>> {
            let mut slugs: BTreeSet<String> = BTreeSet::new();
            let mut d_stmt = conn.prepare("SELECT DISTINCT slug FROM deployments")?;
            for s in d_stmt.query_map([], |r| r.get::<_, String>(0))?.flatten() {
                if !s.is_empty() {
                    slugs.insert(s);
                }
            }
            let mut e_stmt = conn.prepare("SELECT DISTINCT platform FROM earnings")?;
            for s in e_stmt.query_map([], |r| r.get::<_, String>(0))?.flatten() {
                if !s.is_empty() {
                    slugs.insert(s);
                }
            }
            let mut out = BTreeMap::new();
            for slug in slugs {
                let mut facts = Facts::default();
                if let Ok((bal, cur, fx)) = conn.query_row(
                    "SELECT balance, currency, fx_rate_usd FROM earnings WHERE platform = ?1 ORDER BY date DESC, id DESC LIMIT 1",
                    [&slug],
                    |r| Ok((r.get::<_, f64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<f64>>(2)?)),
                ) {
                    facts.balance = Some(bal);
                    facts.currency = Some(cur.clone());
                    facts.balance_usd = if cur == "USD" {
                        Some(bal)
                    } else {
                        fx.map(|r| bal * r)
                    };
                    facts.collected = true;
                }
                if let Ok(mut e_stmt) = conn.prepare(
                    "SELECT date, balance FROM earnings WHERE platform = ?1 ORDER BY date ASC, id ASC",
                ) && let Ok(rows) = e_stmt.query_map([&slug], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
                }) {
                    for (raw, bal) in rows.flatten() {
                        if let Some(prefix) = raw.get(..10)
                            && let Ok(date) = NaiveDate::parse_from_str(prefix, "%Y-%m-%d")
                        {
                            facts.readings.push((date, bal));
                        }
                    }
                }
                if let Ok(mut p_stmt) = conn.prepare(
                    "SELECT detected_at FROM payouts WHERE platform = ?1 AND confirmed = 1 ORDER BY detected_at ASC",
                ) && let Ok(rows) = p_stmt.query_map([&slug], |r| r.get::<_, String>(0))
                {
                    for raw in rows.flatten() {
                        if let Some(prefix) = raw.get(..10)
                            && let Ok(date) = NaiveDate::parse_from_str(prefix, "%Y-%m-%d")
                        {
                            facts.payouts.push(date);
                        }
                    }
                }
                out.insert(slug, facts);
            }
            Ok(out)
        })
        .map_err(|e| e.to_string())
}

fn is_pushable_stage(stage: &str) -> bool {
    matches!(stage, "warn" | "last" | "due" | "overdue" | "recheck")
}

/// Job: `Obligations` (`app/main.py:_run_obligations`).
pub async fn run_obligations(jobs: &ServerJobs) -> Outcome {
    run_obligations_at(jobs, Utc::now()).await
}

/// Deterministic entry point for tests.
pub async fn run_obligations_at(jobs: &ServerJobs, now: DateTime<Utc>) -> Outcome {
    let locale = background_locale(jobs);
    let today = now.date_naive();
    let prefs = jobs.fleet.notification_prefs();
    let local = owner_local_time(jobs, now);

    // 1. Yearly tax reminder runs first and independently of catalog evaluation.
    if prefs.decision("reminder", local, None) == PushDecision::Send {
        push_tax_reminder(jobs, now, today, &locale).await;
    }

    // 2. Evaluate catalog obligations via `cashpilot_claims_api::reminders::evaluate_in`.
    let eval_res = {
        let jobs_c = jobs.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<Value>, String> {
            let facts = build_facts_for_in_use(&jobs_c)?;
            let mut state = load_obligation_state(&jobs_c)?;
            let before = state.clone();
            let services: Vec<Value> = jobs_c
                .catalog
                .services()
                .iter()
                .map(|s| s.data().clone())
                .collect();
            let eval = reminders::evaluate(&services, &facts, &mut state, today);
            save_anchor_updates(&jobs_c, &before, &state);
            let mut items = eval.items;
            // Enforce current 3.x `account_url` rule (dashboard_url or empty, never website/signup).
            for item in &mut items {
                let slug = item.get("slug").and_then(Value::as_str).unwrap_or_default();
                let url = jobs_c
                    .catalog
                    .get(slug)
                    .map(|s| account_url(s.data()))
                    .unwrap_or_default();
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("url".to_owned(), json!(url));
                }
            }
            Ok(items)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r)
    };
    let items = match eval_res {
        Ok(items) => items,
        Err(err) => {
            eprintln!("Obligations: evaluation failed: {err}");
            return Outcome::Failed;
        }
    };

    if prefs.decision("obligation", local, None) != PushDecision::Send {
        return Outcome::Success;
    }

    // 3. Record one alert per pushable stage (deduped by subject).
    let mut due: Vec<(String, String, String, i64)> = Vec::new();
    for item in items {
        let stage = item
            .get("stage")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !is_pushable_stage(stage) {
            continue;
        }
        let slug = item.get("slug").and_then(Value::as_str).unwrap_or_default();
        let name = item.get("name").and_then(Value::as_str).unwrap_or(slug);
        let rule = item.get("rule").and_then(Value::as_str).unwrap_or_default();
        let occ = item
            .get("occurrence")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let subject = format!("{slug}:{rule}:{occ}:{stage}");
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|t| format!("{name}: {t}"))
            .unwrap_or_else(|| name.to_owned());
        let url = item.get("url").and_then(Value::as_str).unwrap_or_default();
        let mut body = item
            .get("loss")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&title)
            .to_owned();
        if !url.is_empty() {
            body = format!("{body}\n{url}");
        }
        let alert_id = {
            let store = jobs.store.clone();
            let catalog = jobs.catalog.clone();
            let subj = subject.clone();
            let msg = body.clone();
            tokio::task::spawn_blocking(move || {
                let masks = device_masks(&catalog, None);
                store
                    .with_connection_mut(|conn| {
                        let mut ns = NotificationStore::new(conn, &masks)?;
                        ns.record_alert(&StoreAlert::new("obligation", &subj, &msg), now)
                    })
                    .ok()
                    .flatten()
            })
            .await
            .ok()
            .flatten()
        };
        if let Some(id) = alert_id {
            due.push((subject, title, body, id));
        }
    }

    if due.len() > OBLIGATION_SUMMARY_OVER {
        let count = due.len();
        let title = translate(&locale, "reminders.summary.title", &[("n", json!(count))]);
        let body = due
            .iter()
            .map(|(_, t, _, _)| t.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let summary_id = due[0].3;
        let ok = push_alert(
            jobs,
            "obligation",
            "summary",
            &title,
            &body,
            summary_id,
            None,
            now,
        )
        .await;
        if !ok {
            let ids: Vec<i64> = due.iter().map(|(_, _, _, id)| *id).collect();
            let store = jobs.store.clone();
            let catalog = jobs.catalog.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let masks = device_masks(&catalog, None);
                let _ = store.with_connection_mut(
                    |conn| -> Result<(), cashpilot_notification_store::Error> {
                        let ns = NotificationStore::new(conn, &masks)?;
                        for id in ids {
                            let _ = ns.delete_alert(id);
                        }
                        Ok(())
                    },
                );
            })
            .await;
        }
        return Outcome::Success;
    }

    for (subject, title, body, alert_id) in due {
        let _ = push_alert(
            jobs,
            "obligation",
            &subject,
            &title,
            &body,
            alert_id,
            None,
            now,
        )
        .await;
    }
    Outcome::Success
}
