use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
};
use cashpilot_payout_store::{Recorded, server};
use cashpilot_payouts::{
    CashoutEntry, Lifetime, Payout, Progress, Projection, Rates, SeriesPoint, Tier,
    balance_usd_rate, daily_rate_series, discontinued_balance, lifetime_earned, utc_day,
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

struct HoldingMeta {
    currency: String,
    reading_day: i64,
    recorded_rate: Option<f64>,
}

fn legacy_progress(
    db: &Connection,
    slug: &str,
    today: NaiveDate,
) -> rusqlite::Result<(Progress, Option<HoldingMeta>)> {
    // The latest balance has no cutoff. Its currency and rate use the recent
    // series only, even if an older reading established a known balance.
    let latest: Option<(f64, String, String, Option<f64>)> = db
        .query_row(
            "SELECT balance, currency, date, fx_rate_usd FROM earnings WHERE platform = ?1 ORDER BY date DESC, id DESC LIMIT 1",
            [slug],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let (current_balance, meta) = match latest {
        Some((bal, ccy, day, rate)) => {
            let meta = if !ccy.trim().is_empty()
                && let Some(reading_day) = utc_day(&day)
            {
                Some(HoldingMeta {
                    currency: ccy,
                    reading_day,
                    recorded_rate: rate,
                })
            } else {
                None
            };
            (Some(bal), meta)
        }
        None => (None, None),
    };
    let (currency, history) = recent(db, slug, today)?;
    Ok((
        Progress {
            current_balance,
            currency,
            largest_balance: None,
            daily_rate: daily_rate_series(&history),
        },
        meta,
    ))
}

/// Progress from the account-mapped history, as the 3.x endpoint reads it
/// (`app/database.py:7309-7381`, `app/main.py:13467-13487`): the current balance sums the
/// current accounts, and the 30-day window (`get_balance_history`) supplies unit and rate.
fn mapped_progress(
    db: &Connection,
    slug: &str,
    today: NaiveDate,
) -> Option<(Progress, Option<HoldingMeta>)> {
    let day = today
        .and_hms_opt(0, 0, 0)?
        .and_utc()
        .timestamp()
        .div_euclid(86_400);
    let step = cashpilot_account_history::prepare_cached(db).ok()?;
    if !step.exact_at(day) {
        let report = match step {
            cashpilot_account_history::CacheStep::Miss(pending) => {
                let report = pending.ledger().report(slug, day);
                let _ = pending.finish();
                report
            }
            cashpilot_account_history::CacheStep::Hit(_) => {
                cashpilot_account_history::load(db).ok()?.report(slug, day)
            }
        };
        let progress = Progress::from_report(&report, day - 30);
        let meta = if report.total.balances.len() == 1
            && let Some((holding_ccy, &bal)) = report.total.balances.iter().next()
            && !holding_ccy.trim().is_empty()
        {
            let active_day = report.latest_day(holding_ccy);
            let any_day = report.days.last_key_value().map(|(&d, _)| d);
            let reading_day = match (active_day, any_day) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            let recorded_rate = report.recorded_value(holding_ccy).and_then(|rec| {
                if rec.missing_quote {
                    return None;
                }
                if bal == 0.0 {
                    rec.maximum_rate
                } else {
                    rec.priced_usd
                        .map(|usd| usd / bal)
                        .filter(|r| r.is_finite() && *r > 0.0)
                }
            });
            reading_day.map(|reading_day| HoldingMeta {
                currency: holding_ccy.clone(),
                reading_day,
                recorded_rate,
            })
        } else {
            None
        };
        return Some((progress, meta));
    }
    let cached = step.finish();
    let Some(report) = cached.report(slug) else {
        return Some((
            Progress {
                current_balance: None,
                currency: String::new(),
                largest_balance: None,
                daily_rate: None,
            },
            None,
        ));
    };
    let progress = Progress::from_compact_report(report, day - 30);
    // When the holding has exactly one currency, use that currency even when the last
    // reading is older than 30 days (Progress::from_compact_report leaves currency empty then).
    let meta = if report.total.balances.len() == 1
        && let Some((holding_ccy, &bal)) = report.total.balances.iter().next()
        && !holding_ccy.trim().is_empty()
    {
        let active_day = report.latest_day(holding_ccy);
        // Compare against the newest reading of any account of the service, retired included.
        let any_day = report.max_day();
        let reading_day = match (active_day, any_day) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let recorded_rate = report.recorded_value(holding_ccy).and_then(|rec| {
            if rec.missing_quote {
                return None;
            }
            if bal == 0.0 {
                rec.maximum_rate
            } else {
                rec.priced_usd
                    .map(|usd| usd / bal)
                    .filter(|r| r.is_finite() && *r > 0.0)
            }
        });
        reading_day.map(|reading_day| HoldingMeta {
            currency: holding_ccy.clone(),
            reading_day,
            recorded_rate,
        })
    } else {
        None
    };
    Some((progress, meta))
}

fn custom_lifetime(payouts: &[Payout<'_>]) -> Lifetime {
    let mut total = 0.0;
    let mut confirmed_count = 0;
    let mut all_priced = true;
    for row in payouts.iter().filter(|p| p.confirmed) {
        confirmed_count += 1;
        let rate =
            if row.currency.trim().is_empty() || row.currency.trim().eq_ignore_ascii_case("USD") {
                Some(1.0)
            } else {
                row.fx_rate_usd.filter(|r| r.is_finite() && *r > 0.0)
            };
        match rate {
            Some(r) => total += row.amount * r,
            None => all_priced = false,
        }
    }
    let earned = (confirmed_count > 0 && all_priced && total.is_finite())
        .then(|| format!("{total:.12}").parse::<f64>().unwrap_or(total));
    Lifetime {
        earned,
        confirmed_count,
    }
}

pub(super) async fn show(
    State(app): State<Arc<App>>,
    caller: Role,
    Path(slug): Path<String>,
) -> Reply {
    authorize(caller, false)?;
    let today = (app.clock)().date_naive();
    let db = app.db()?;
    let (service, is_custom) = app.service_in(&db, &slug)?;
    let policy = service.cashout;
    let supplied = app.progress.get(&slug);
    let (mut progress, holding_meta) = match supplied {
        Some(snapshot) => (snapshot.clone(), None),
        None if app.live => {
            mapped_progress(&db, &slug, today).ok_or_else(super::Failure::unavailable)?
        }
        None => legacy_progress(&db, &slug, today)?,
    };
    let confirmed = server::list(&db, &slug, true)?;
    let db_node_lifetime = if service.node_lifetime.is_none() {
        match cashpilot_store_server::ops::node_totals_from_conn(&db) {
            Ok(mut totals) => totals.remove(&slug).map(|nt| nt.lifetime),
            Err(err) => {
                eprintln!("Could not read per-node totals for {slug}: {err}");
                None
            }
        }
    } else {
        None
    };
    let effective_node_lifetime = service.node_lifetime.or(db_node_lifetime);
    let has_node_rows: bool = if service.discontinued
        && !service.per_node_earnings
        && effective_node_lifetime.is_none()
    {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM node_earnings WHERE platform = ?1)",
            [&slug],
            |row| row.get(0),
        )?
    } else {
        false
    };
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
    let live_rates = (app.rates)();
    let mut lifetime_balance = progress.current_balance;
    if service.discontinued
        && !service.per_node_earnings
        && effective_node_lifetime.is_none()
        && !has_node_rows
        && let (Some(raw_balance), Some(meta)) = (progress.current_balance, holding_meta.as_ref())
    {
        let bal_rate = balance_usd_rate(
            &meta.currency,
            meta.recorded_rate,
            live_rates.server_to_usd(1.0, &meta.currency),
        );
        let paid_on_strings: Vec<String> = confirmed
            .iter()
            .map(|r| match &r.recorded {
                Recorded::Server { detected_at, .. } => detected_at.clone(),
                Recorded::Desktop { .. } => r.paid_on.to_string(),
            })
            .collect();
        let cashouts: Vec<CashoutEntry<'_>> = confirmed
            .iter()
            .zip(paid_on_strings.iter())
            .map(|(r, paid_at)| CashoutEntry {
                amount: r.amount,
                currency: &r.currency,
                fx_rate_usd: r.fx_rate_usd,
                confirmed: r.confirmed(),
                paid_at: paid_at.as_str(),
            })
            .collect();
        let adjusted = discontinued_balance(
            raw_balance,
            &meta.currency,
            bal_rate,
            meta.reading_day,
            true,
            &cashouts,
        );
        let cashed_out = adjusted < raw_balance;
        progress.current_balance = Some(adjusted);
        if cashed_out && let Some(ref mut largest) = progress.largest_balance {
            *largest = largest.min(adjusted);
        }
        // Add back what was subtracted for cash-outs that `lifetime_earned` leaves out
        // (e.g. cash-outs in another currency), so "Earned in total" does not drop.
        let counted_cashouts: Vec<CashoutEntry<'_>> = cashouts
            .iter()
            .copied()
            .filter(|c| {
                let code = if c.currency.is_empty() {
                    "USD"
                } else {
                    c.currency
                };
                unit.is_empty() || policy.payout_currency(code).eq_ignore_ascii_case(&unit)
            })
            .collect();
        let adjusted_counted = discontinued_balance(
            raw_balance,
            &meta.currency,
            bal_rate,
            meta.reading_day,
            true,
            &counted_cashouts,
        );
        let uncounted_deducted = (adjusted_counted - adjusted).max(0.0);
        lifetime_balance = Some(adjusted + uncounted_deducted);
    }
    let balance = progress.current_balance;
    let ledger = confirmed.iter().map(|r| r.as_payout()).collect::<Vec<_>>();
    let lifetime = if is_custom {
        custom_lifetime(&ledger)
    } else {
        lifetime_earned(
            lifetime_balance,
            &unit,
            policy,
            &ledger,
            effective_node_lifetime,
        )
    };
    let fiat = live_rates
        .fiat
        .iter()
        .filter(|(code, rate)| !is_points(code) && rate.is_finite() && **rate > 0.0)
        .map(|(k, v)| (k.as_str(), *v))
        .collect::<Vec<_>>();
    let tokens = live_rates
        .crypto_usd
        .iter()
        .filter(|(code, rate)| !is_points(code) && rate.is_finite())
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
    let record_currency = if policy.prefer_payout_currency {
        declared
    } else if is_custom {
        Some("USD")
    } else {
        None
    };
    let response = json!({
        "slug":slug, "current_balance":current, "balance_known":balance.is_some(),
        "balance_currency":currency,
        "record_currency":record_currency,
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
