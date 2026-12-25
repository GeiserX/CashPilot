//! Hourly `Obligations` job (`app/main.py:_run_obligations`, `_push_tax_reminder`,
//! `_evaluate_obligations`, `_drop_account_links`, and `app/obligations.py:push_text`,
//! `summary_text`, `pushable`).
//!
//! Shares the exact `build_reward_snapshot` facts with `reward_routes`, calls
//! `cashpilot_claims_api::reminders::evaluate_in` with the owner's locale and local
//! calendar day, uses 10-year dedupe cooldown (`87600` hours), and pushes localized
//! individual or summary notifications.

use std::collections::BTreeSet;

use cashpilot_catalog::Overlay;
use cashpilot_claims_api::{
    calendar::date as parse_date,
    reminders::{self, State as ObligationState},
};
use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_notifications::{LocalTime, PushDecision};
use cashpilot_scheduler::Outcome;
use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc};
use rusqlite::params;
use serde_json::{Value, json};

use crate::ServerJobs;
use crate::notify::{background_locale, device_masks, i18n_catalog, push_alert, translate};
use crate::reward_snapshot::{build_reward_snapshot, owner_local_datetime};

/// Maximum individual obligation pushes before collapsing into one summary push (`app/main.py`).
pub const OBLIGATION_SUMMARY_OVER: usize = 3;
/// Tax reminder dismissal config key (`app/income_export.py:TAX_REMINDER_KEY`).
pub const TAX_REMINDER_KEY: &str = "tax_export_reminder_done";
/// Tax export documentation URL (`app/main.py:TAX_EXPORT_DOC`).
pub const TAX_EXPORT_DOC: &str = "https://geiserx.github.io/CashPilot/income-export/";
/// 10-year cooldown (`app/main.py:_FLATLINE_COOLDOWN_HOURS = 10 * 365 * 24 = 87600`).
pub const REMINDER_COOLDOWN_HOURS: u32 = 87_600;

const MONTHS: [&str; 12] = [
    "obligations.month.1",
    "obligations.month.2",
    "obligations.month.3",
    "obligations.month.4",
    "obligations.month.5",
    "obligations.month.6",
    "obligations.month.7",
    "obligations.month.8",
    "obligations.month.9",
    "obligations.month.10",
    "obligations.month.11",
    "obligations.month.12",
];

/// Current `account_url` rule: return `cashout.dashboard_url` when present and non-empty,
/// otherwise empty string (never `website` or a sign-up page).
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

fn month_name(locale: &str, day: NaiveDate) -> String {
    let idx = day.month0() as usize;
    translate(locale, MONTHS[idx], &[])
}

fn due_text(locale: &str, item: &Value) -> String {
    let Some(due) = parse_date(&item["due"]) else {
        return String::new();
    };
    let month = month_name(locale, due);
    let key = if item["censored"].as_bool().unwrap_or(false) {
        "obligations.due_or_earlier"
    } else {
        "obligations.due"
    };
    translate(
        locale,
        key,
        &[
            ("day", json!(due.day())),
            ("month", json!(month)),
            ("year", json!(due.year())),
        ],
    )
}

/// Port of `app/obligations.py:push_text`.
pub fn push_text(locale: &str, item: &Value) -> (String, String) {
    let name = item["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| item["slug"].as_str().unwrap_or_default());
    let action = item["action"].as_str().unwrap_or_default();
    let stage = item["stage"].as_str().unwrap_or_default();
    let kind = item["kind"].as_str().unwrap_or_default();
    let days_left = item["days_left"].as_i64();

    let title = if stage == "recheck" {
        translate(locale, "obligations.push.recheck", &[("name", json!(name))])
    } else if kind == "cash-out" {
        translate(
            locale,
            "obligations.push.cash_out",
            &[("name", json!(name))],
        )
    } else if stage == "overdue" {
        translate(
            locale,
            "obligations.push.overdue",
            &[("name", json!(name)), ("action", json!(action))],
        )
    } else if stage == "closing" {
        translate(
            locale,
            "obligations.push.closing",
            &[("name", json!(name)), ("action", json!(action))],
        )
    } else if days_left == Some(0) {
        translate(
            locale,
            "obligations.push.today",
            &[("name", json!(name)), ("action", json!(action))],
        )
    } else if days_left.is_some_and(|d| d <= 1) {
        translate(
            locale,
            "obligations.push.tomorrow",
            &[("name", json!(name)), ("action", json!(action))],
        )
    } else if let Some(days) = days_left {
        translate(
            locale,
            "obligations.push.within",
            &[
                ("name", json!(name)),
                ("action", json!(action)),
                ("days", json!(days)),
            ],
        )
    } else {
        translate(
            locale,
            "obligations.push.plain",
            &[("name", json!(name)), ("action", json!(action))],
        )
    };

    let item_title = item["title"].as_str().unwrap_or_default();
    let item_loss = item["loss"].as_str().unwrap_or_default();
    let mut lines = vec![format!("{item_title}."), item_loss.to_owned()];
    if stage == "overdue" {
        lines.push(translate(locale, "obligations.push.written_off", &[]));
    } else if stage == "closing" {
        lines.push(translate(locale, "obligations.push.may_be_closed", &[]));
    }
    if stage != "closing" {
        let due = due_text(locale, item);
        if !due.is_empty() {
            lines.push(translate(
                locale,
                "obligations.push.due_by",
                &[("due", json!(due))],
            ));
        }
    }
    if stage != "closing"
        && let Some(closes) = parse_date(&item["closes"])
    {
        lines.push(translate(
            locale,
            "obligations.push.closes",
            &[
                ("day", json!(closes.day())),
                ("month", json!(month_name(locale, closes))),
                ("year", json!(closes.year())),
            ],
        ));
    }
    if let Some(url) = item["url"].as_str().filter(|u| !u.is_empty()) {
        lines.push(url.to_owned());
    }
    (title, lines.join("\n"))
}

/// Port of `app/obligations.py:summary_text`.
pub fn summary_text(locale: &str, items: &[Value]) -> (String, String) {
    let mut names: Vec<String> = Vec::new();
    for item in items {
        let name = item["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| item["slug"].as_str().unwrap_or_default());
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    let title = translate(
        locale,
        "obligations.summary.title",
        &[("n", json!(items.len()))],
    );
    let body = translate(
        locale,
        "obligations.summary.body",
        &[("names", json!(names.join(", ")))],
    );
    (title, body)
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

fn has_income_in_year(jobs: &ServerJobs, year: i32) -> Result<bool, String> {
    let like = format!("{year}-%");
    jobs.store
        .with_connection(|conn| -> rusqlite::Result<bool> {
            let e: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM earnings WHERE date LIKE ?1 AND balance > 0)",
                [&like],
                |r| r.get(0),
            )?;
            if e == 1 {
                return Ok(true);
            }
            let p: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM payouts WHERE confirmed = 1 AND detected_at LIKE ?1 AND amount > 0)",
                [&like],
                |r| r.get(0),
            )?;
            Ok(p == 1)
        })
        .map_err(|e| e.to_string())
}

/// Returns `true` on clean completion, `false` if reading or storing failed.
async fn push_tax_reminder(
    jobs: &ServerJobs,
    now: DateTime<Utc>,
    today: NaiveDate,
    locale: &str,
) -> bool {
    let done_on = {
        let store = jobs.store.clone();
        match tokio::task::spawn_blocking(move || store.get_config(TAX_REMINDER_KEY)).await {
            Ok(Ok(v)) => v,
            Ok(Err(err)) => {
                eprintln!("Obligations: could not read tax reminder config: {err}");
                return false;
            }
            Err(err) => {
                eprintln!("Obligations: tax reminder config task failed: {err}");
                return false;
            }
        }
    };
    let Some(year) = tax_reminder_year(today, done_on.as_deref()) else {
        return true;
    };
    let jobs_c = jobs.clone();
    let has_income =
        match tokio::task::spawn_blocking(move || has_income_in_year(&jobs_c, year)).await {
            Ok(Ok(v)) => v,
            Ok(Err(err)) => {
                eprintln!("Obligations: could not check tax export reminder: {err}");
                return false;
            }
            Err(err) => {
                eprintln!("Obligations: tax export income task failed: {err}");
                return false;
            }
        };
    if !has_income {
        return true;
    }
    let subject = format!("tax-export:{year}:closed");
    let closed_text = translate(locale, "reminders.tax.closed", &[("year", json!(year))]);
    let body = format!("{closed_text}\n{TAX_EXPORT_DOC}");
    let alert_id = {
        let store = jobs.store.clone();
        let catalog = jobs.catalog.clone();
        let subj = subject.clone();
        let msg = body.clone();
        match tokio::task::spawn_blocking(move || {
            let masks = device_masks(&catalog, None);
            store.with_connection_mut(|conn| {
                let mut ns = NotificationStore::new(conn, &masks)?;
                let mut alert = StoreAlert::new("reminder", &subj, &msg);
                alert.cooldown_hours = REMINDER_COOLDOWN_HOURS;
                ns.record_alert(&alert, now)
            })
        })
        .await
        {
            Ok(Ok(id)) => id,
            Ok(Err(err)) => {
                eprintln!("Obligations: could not record tax reminder alert: {err}");
                return false;
            }
            Err(err) => {
                eprintln!("Obligations: tax reminder record task failed: {err}");
                return false;
            }
        }
    };
    if let Some(alert_id) = alert_id {
        let title = translate(locale, "reminders.tax.push_title", &[("year", json!(year))]);
        let _ = push_alert(
            jobs, "reminder", &subject, &title, &body, alert_id, None, now,
        )
        .await;
    }
    true
}

fn save_anchor_updates(
    jobs: &ServerJobs,
    before: &ObligationState,
    after: &ObligationState,
) -> Result<(), String> {
    jobs.store
        .with_connection(|conn| -> rusqlite::Result<()> {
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
                        conn.execute(
                            "INSERT INTO obligation_state (slug, rule, anchor_at, anchor_censored)
                             VALUES (?1, ?2, ?3, ?4)
                             ON CONFLICT(slug, rule) DO UPDATE SET
                               anchor_at = excluded.anchor_at,
                               anchor_censored = excluded.anchor_censored",
                            params![slug, rule_id, cur_anchor, i64::from(cur_censored)],
                        )?;
                    }
                }
            }
            Ok(())
        })
        .map_err(|e| e.to_string())
}

fn resolve_rule_url(service: &Value, rule_id: &str) -> String {
    if let Some(rules) = service.get("obligations").and_then(Value::as_array)
        && let Some(rule) = rules.iter().find(|r| r["id"].as_str() == Some(rule_id))
        && let Some(u) = rule["url"]
            .as_str()
            .map(str::trim)
            .filter(|u| !u.is_empty())
    {
        return u.to_owned();
    }
    account_url(service)
}

/// Job: `Obligations` (`app/main.py:_run_obligations`).
pub async fn run_obligations(jobs: &ServerJobs) -> Outcome {
    run_obligations_at(jobs, Utc::now()).await
}

/// Deterministic entry point for tests.
pub async fn run_obligations_at(jobs: &ServerJobs, now: DateTime<Utc>) -> Outcome {
    let locale = background_locale(jobs);
    let prefs = jobs.fleet.notification_prefs();

    // Resolve owner's local wall-clock time on the blocking pool (never on the async runtime).
    let (today, local_time) = {
        let store = jobs.store.clone();
        match tokio::task::spawn_blocking(move || {
            store.with_connection(|conn| owner_local_datetime(conn, now))
        })
        .await
        {
            Ok(Ok(local_dt)) => {
                let lt = LocalTime::new(
                    local_dt.weekday().num_days_from_monday() as u8,
                    local_dt.hour() as u8,
                    local_dt.minute() as u8,
                );
                (local_dt.date_naive(), lt)
            }
            _ => {
                let lt = LocalTime::new(
                    now.weekday().num_days_from_monday() as u8,
                    now.hour() as u8,
                    now.minute() as u8,
                );
                (now.date_naive(), lt)
            }
        }
    };

    // 1. Yearly tax reminder runs first and independently of catalog evaluation.
    let mut had_error = false;
    if prefs.decision("reminder", local_time, None) == PushDecision::Send
        && !push_tax_reminder(jobs, now, today, &locale).await
    {
        had_error = true;
    }

    // 2. Evaluate catalog obligations using the shared `build_reward_snapshot` facts and
    //    `cashpilot_claims_api::reminders::evaluate_in` in the owner's language.
    let eval_res = {
        let jobs_c = jobs.clone();
        let loc = locale.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<Value>, String> {
            let settings = jobs_c.store.config_snapshot().map_err(|e| e.to_string())?;
            let overlay =
                Overlay::from_bytes(&loc, cashpilot_bundled_assets::catalog_overlay_yml(&loc));
            let rejected: BTreeSet<String> = jobs_c
                .store
                .list_alerts_by_kind("collector", 256)
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|a| a.category.as_deref() == Some("auth"))
                .map(|a| a.subject)
                .collect();
            let (mut scene, _accounts) = jobs_c
                .store
                .with_connection(|conn| {
                    build_reward_snapshot(
                        conn,
                        &settings,
                        &jobs_c.catalog,
                        &overlay,
                        &jobs_c.rates,
                        now,
                        true,
                        &rejected,
                    )
                })
                .map_err(|e| e.to_string())?;
            scene
                .prepare()
                .map_err(|_| "scene prepare failed".to_owned())?;
            let eval_today = scene.local_now.map(|dt| dt.date_naive()).unwrap_or(today);
            let before = scene.seed.obligation_state.clone();
            let cat = i18n_catalog(&loc);
            let eval = reminders::evaluate_in(
                &scene.services,
                &scene.facts,
                &mut scene.seed.obligation_state,
                eval_today,
                Some(&cat),
            );
            save_anchor_updates(&jobs_c, &before, &scene.seed.obligation_state)?;

            let mut items = eval.items;
            for item in &mut items {
                let slug = item["slug"].as_str().unwrap_or_default().to_owned();
                let rule_id = item["rule"].as_str().unwrap_or_default().to_owned();
                let svc_data = jobs_c.catalog.get(&slug).map(|s| s.data());
                let is_referral = svc_data.and_then(|d| d.get("referral")).is_some_and(|r| {
                    r.get("code")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                        && r.get("signup_url")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                });
                let account_fields: Vec<&str> = svc_data
                    .and_then(|d| {
                        d.get("account_fields")
                            .or_else(|| d.get("referral").and_then(|r| r.get("account_fields")))
                    })
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let off_account = !account_fields.is_empty()
                    && account_fields.iter().any(|field| {
                        let key = format!("{slug}_{field}");
                        settings.unreadable_keys.contains(&key)
                            || settings
                                .values
                                .get(&key)
                                .map(|v| v.trim())
                                .unwrap_or_default()
                                .is_empty()
                    });
                let removed = settings
                    .values
                    .contains_key(&format!("_removed_deployment:{slug}"));
                let drop_link =
                    is_referral && (removed || scene.unknown.contains(&slug) || off_account);
                let url = if drop_link {
                    String::new()
                } else {
                    svc_data
                        .map(|d| resolve_rule_url(d, &rule_id))
                        .unwrap_or_default()
                };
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
            jobs.mark_job_error_logged(cashpilot_scheduler::Job::Obligations);
            return Outcome::Failed;
        }
    };

    if prefs.decision("obligation", local_time, None) != PushDecision::Send {
        return if had_error {
            jobs.mark_job_error_logged(cashpilot_scheduler::Job::Obligations);
            Outcome::Failed
        } else {
            Outcome::Success
        };
    }

    // 3. Record one alert per pushable stage (everything except `expired`), with 10-year cooldown.
    let mut due: Vec<(Value, String, String, String, i64)> = Vec::new();
    for item in items {
        let stage = item["stage"].as_str().unwrap_or_default();
        if stage == "expired" || stage.is_empty() {
            continue;
        }
        let slug = item["slug"].as_str().unwrap_or_default();
        let rule = item["rule"].as_str().unwrap_or_default();
        let occ = item["occurrence"].as_str().unwrap_or_default();
        let subject = format!("{slug}:{rule}:{occ}:{stage}");
        let (title, body) = push_text(&locale, &item);
        let alert_id = {
            let store = jobs.store.clone();
            let catalog = jobs.catalog.clone();
            let subj = subject.clone();
            let msg = body.clone();
            match tokio::task::spawn_blocking(move || {
                let masks = device_masks(&catalog, None);
                store.with_connection_mut(|conn| {
                    let mut ns = NotificationStore::new(conn, &masks)?;
                    let mut alert = StoreAlert::new("obligation", &subj, &msg);
                    alert.cooldown_hours = REMINDER_COOLDOWN_HOURS;
                    ns.record_alert(&alert, now)
                })
            })
            .await
            {
                Ok(Ok(id)) => id,
                Ok(Err(err)) => {
                    eprintln!("Obligations: could not record alert {subject}: {err}");
                    had_error = true;
                    None
                }
                Err(err) => {
                    eprintln!("Obligations: alert record task failed for {subject}: {err}");
                    had_error = true;
                    None
                }
            }
        };
        if let Some(id) = alert_id {
            due.push((item, subject, title, body, id));
        }
    }

    if due.len() > OBLIGATION_SUMMARY_OVER {
        let due_items: Vec<Value> = due.iter().map(|(it, _, _, _, _)| it.clone()).collect();
        let (title, body) = summary_text(&locale, &due_items);
        let summary_id = due[0].4;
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
            let ids: Vec<i64> = due.iter().map(|(_, _, _, _, id)| *id).collect();
            let store = jobs.store.clone();
            let catalog = jobs.catalog.clone();
            match tokio::task::spawn_blocking(move || {
                let masks = device_masks(&catalog, None);
                store.with_connection_mut(
                    |conn| -> Result<(), cashpilot_notification_store::Error> {
                        let ns = NotificationStore::new(conn, &masks)?;
                        let mut first_err: Option<cashpilot_notification_store::Error> = None;
                        for id in ids {
                            if let Err(err) = ns.delete_alert(id)
                                && first_err.is_none()
                            {
                                first_err = Some(err);
                            }
                        }
                        match first_err {
                            Some(err) => Err(err),
                            None => Ok(()),
                        }
                    },
                )
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    eprintln!("Obligations: failed to roll back summary alerts: {err}");
                    had_error = true;
                }
                Err(err) => {
                    eprintln!("Obligations: rollback task failed: {err}");
                    had_error = true;
                }
            }
        }
        return if had_error {
            jobs.mark_job_error_logged(cashpilot_scheduler::Job::Obligations);
            Outcome::Failed
        } else {
            Outcome::Success
        };
    }

    for (_item, subject, title, body, alert_id) in due {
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
    if had_error {
        jobs.mark_job_error_logged(cashpilot_scheduler::Job::Obligations);
        Outcome::Failed
    } else {
        Outcome::Success
    }
}
