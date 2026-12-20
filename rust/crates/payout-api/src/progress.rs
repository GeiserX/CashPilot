use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
};
use cashpilot_payout_store::{Recorded, server};
use cashpilot_payouts::{
    Progress, Projection, Rates, SeriesPoint, Tier, daily_rate_series, lifetime_earned,
};
use cashpilot_pricing::is_points;
use chrono::NaiveDate;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

use super::{App, Reply, Role, authorize};

fn projection(p: Projection, notes: &str) -> Value {
    let threshold = p.threshold_text.as_deref().unwrap_or_default();
    let rate = p.rate_text.as_deref().unwrap_or_default();
    let remaining = p.remaining_text.as_deref().unwrap_or_default();
    let summary = match p.message_key {
        "payouts.service_does_not_publish_minimum" => {
            "This service does not publish a minimum cashout, so there is nothing to count down to."
                .into()
        }
        "payouts.service_has_no_minimum_whatever" => {
            "This service has no minimum — whatever has accrued can be cashed out at any time."
                .into()
        }
        "payouts.you_have_reached_minimum_can" => {
            format!("You have reached the {threshold} minimum — this can be cashed out now.")
        }
        "payouts.balance_must_exceed" => format!("The balance must exceed {threshold}."),
        "payouts.go_there_not_enough_history" => format!(
            "{remaining} to go. There is not enough history yet to say how long that will take — come back after a few more days of collection."
        ),
        "payouts.go_but_has_earned_nothing" => format!(
            "{remaining} to go, but this has earned nothing recently, so at the current rate it will not get there at all."
        ),
        "payouts.day_would_take_over_year" => format!(
            "At {rate} a day it would take over a year to reach the {threshold} minimum. That is worth knowing before you leave it running."
        ),
        "payouts.days_to_minimum" => {
            let days = p.whole_days.unwrap_or_default();
            let unit = if days == 1 { "day" } else { "days" };
            format!("About {days} {unit} to the {threshold} minimum, at {rate} a day.")
        }
        _ if !notes.is_empty() => notes.to_owned(),
        _ => "Cannot tell yet".into(),
    };
    let mut value = json!({"state":p.state.as_str(),"days":p.days,"summary":summary});
    if let Some(remaining) = p.remaining {
        value["remaining"] = json!(remaining);
    }
    if let Some(rate) = p.rate_per_day {
        value["rate_per_day"] = json!(rate);
    }
    value
}

fn earnings_columns(db: &Connection) -> (bool, bool) {
    let Ok(mut stmt) = db.prepare("PRAGMA table_info(earnings)") else {
        return (false, false);
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return (false, false);
    };
    let mut has_source = false;
    let mut has_account_id = false;
    for name in rows.flatten() {
        if name == "source" {
            has_source = true;
        } else if name == "account_id" {
            has_account_id = true;
        }
    }
    (has_source, has_account_id)
}

fn recent(
    db: &Connection,
    slug: &str,
    today: NaiveDate,
) -> rusqlite::Result<(String, Vec<SeriesPoint>)> {
    let (has_source, has_account_id) = earnings_columns(db);
    let sql = match (has_source, has_account_id) {
        (true, true) => {
            "SELECT date, balance, currency, earned, COALESCE(source, ''), account_id FROM earnings
             WHERE platform = ?1 AND date >= date(?2, '-30 days') ORDER BY date, id"
        }
        (true, false) => {
            "SELECT date, balance, currency, earned, COALESCE(source, ''), NULL FROM earnings
             WHERE platform = ?1 AND date >= date(?2, '-30 days') ORDER BY date, id"
        }
        (false, true) => {
            "SELECT date, balance, currency, earned, '', account_id FROM earnings
             WHERE platform = ?1 AND date >= date(?2, '-30 days') ORDER BY date, id"
        }
        (false, false) => {
            "SELECT date, balance, currency, earned, '', NULL FROM earnings
             WHERE platform = ?1 AND date >= date(?2, '-30 days') ORDER BY date, id"
        }
    };
    let mut stmt = db.prepare(sql)?;
    let mut rows = stmt.query([slug, &today.to_string()])?;
    let mut history = Vec::new();
    let mut unit = String::new();
    while let Some(row) = rows.next()? {
        let day: String = row.get(0)?;
        let currency: String = row.get(2)?;
        unit = currency.clone();
        history.push(SeriesPoint {
            day: NaiveDate::parse_from_str(&day, "%Y-%m-%d")
                .ok()
                .map(|date| date.signed_duration_since(today).num_days()),
            source: row.get(4)?,
            account_id: row.get(5)?,
            currency,
            balance: row.get(1)?,
            earned: row.get(3)?,
        });
    }
    Ok((unit, history))
}

fn legacy_progress(db: &Connection, slug: &str, today: NaiveDate) -> rusqlite::Result<Progress> {
    // The latest balance has no cutoff. Its currency and rate use the recent
    // series only, even if an older reading established a known balance.
    let current_balance = db
        .query_row(
            "SELECT balance FROM earnings WHERE platform = ?1 ORDER BY date DESC, id DESC LIMIT 1",
            [slug],
            |row| row.get(0),
        )
        .optional()?;
    let (currency, history) = recent(db, slug, today)?;
    Ok(Progress {
        current_balance,
        currency,
        largest_balance: None,
        daily_rate: daily_rate_series(&history),
    })
}

/// Progress from the account-mapped history, as the 3.x endpoint reads it
/// (`app/database.py:7309-7381`, `app/main.py:13467-13487`): the current balance sums the
/// current accounts, and the 30-day window (`get_balance_history`) supplies unit and rate.
fn mapped_progress(db: &Connection, slug: &str, today: NaiveDate) -> Option<Progress> {
    let day = today
        .and_hms_opt(0, 0, 0)?
        .and_utc()
        .timestamp()
        .div_euclid(86_400);
    let ledger = cashpilot_account_history::load(db).ok()?;
    Some(Progress::from_report(&ledger.report(slug, day), day - 30))
}

pub(super) async fn show(
    State(app): State<Arc<App>>,
    caller: Role,
    Path(slug): Path<String>,
) -> Reply {
    authorize(caller, false)?;
    let service = app.service(&slug)?;
    let policy = service.cashout;
    let today = (app.clock)().date_naive();
    let db = app.db()?;
    let supplied = app.progress.get(&slug);
    let progress = match supplied {
        Some(snapshot) => snapshot.clone(),
        None if app.live => {
            mapped_progress(&db, &slug, today).ok_or_else(super::Failure::unavailable)?
        }
        None => legacy_progress(&db, &slug, today)?,
    };
    let balance = progress.current_balance;
    let confirmed = server::list(&db, &slug, true)?;
    let since: Option<String> = if policy.min_after_first.is_some() && !confirmed.is_empty() {
        db.query_row(
            "SELECT updated_at FROM config WHERE key = ?1",
            [format!("{slug}_email")],
            |row| row.get(0),
        )
        .optional()?
        .flatten()
    } else {
        None
    };
    drop(db);
    let after_first = since
        .filter(|stamp| !stamp.is_empty())
        .is_some_and(|stamp| {
            confirmed.iter().any(|row| {
            matches!(&row.recorded, Recorded::Server { detected_at, .. } if detected_at > &stamp)
        })
        });
    let tier = if after_first {
        Tier::AfterFirst
    } else {
        Tier::FirstOrUnknown
    };

    let unit = policy.payout_currency(&progress.currency);
    let currency = (!unit.is_empty()).then_some(unit.as_str());
    let declared = policy.currency.trim().to_uppercase();
    let declared = (!declared.is_empty()).then_some(declared.as_str());
    let ledger = confirmed.iter().map(|r| r.as_payout()).collect::<Vec<_>>();
    let lifetime = lifetime_earned(balance, &unit, policy, &ledger, service.node_lifetime);
    let quotes =
        |(code, rate): (&String, &f64)| !is_points(code) && rate.is_finite() && *rate > 0.0;
    let rates = &app.context.rates;
    let fiat = rates
        .fiat
        .iter()
        .filter(|pair| quotes(*pair))
        .map(|(k, v)| (k.as_str(), *v))
        .collect::<Vec<_>>();
    let tokens = rates
        .crypto_usd
        .iter()
        .filter(|pair| quotes(*pair))
        .map(|(k, v)| (k.as_str(), *v))
        .collect::<Vec<_>>();
    let rates = Rates {
        fiat_per_usd: &fiat,
        usd_per_token: &tokens,
    };
    let minimum = policy.min_payout_in(&unit, tier, rates);
    let estimate = progress.project(policy, tier, rates);
    let rounded = |b: f64| format!("{b:.12}").parse::<f64>().unwrap_or(b);
    let current = balance.map(rounded);
    let response = json!({
        "slug":slug, "current_balance":current, "balance_known":balance.is_some(),
        "balance_currency":currency,
        "record_currency":if policy.prefer_payout_currency { declared } else { None },
        "min_amount":minimum, "min_amount_exclusive":policy.min_exclusive,
        "min_amount_currency":minimum.and(currency).or(declared),
        "comparable":progress.largest_balance.is_none()
            && (minimum.is_some() || policy.min_payout(Tier::FirstOrUnknown).is_none()),
        "lifetime_earned":lifetime.earned,"confirmed_payout_count":lifetime.confirmed_count,
        // 3.x app/main.py:13470-13474 always sends it: the largest account balance when the
        // service is pooled, otherwise the current balance, and null when nothing was read.
        "projection_balance":progress.projection_balance().map(rounded),
        "projection":projection(estimate, service.notes)
    });
    Ok(Json(response))
}
