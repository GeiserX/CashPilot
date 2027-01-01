use std::collections::{BTreeMap, BTreeSet};

use cashpilot_pricing::{Rates, STALE_AFTER_SECONDS, Staleness};
use chrono::NaiveDate;
use serde_json::{Value, json};

/// The SQL summary chooses one date/id winner across *all* sources. The
/// ledger's source preferences are intentionally different for balances.
pub fn latest(earnings: &[Value]) -> Value {
    let mut winners = BTreeMap::new();
    for (ordinal, row) in earnings.iter().enumerate() {
        let (Some(platform), Some(date), Some(_)) = (
            row["platform"].as_str(),
            row["date"].as_str(),
            row["balance"].as_f64(),
        ) else {
            continue;
        };
        let key = (date, row["id"].as_i64().unwrap_or(ordinal as i64));
        let entry = winners.entry(platform).or_insert((key, row));
        if key >= entry.0 {
            *entry = (key, row);
        }
    }
    Value::Array(
        winners
            .into_iter()
            .map(|(platform, ((date, _), row))| {
                json!({
                    "platform": platform,
                    "date": date,
                    "balance": row["balance"],
                    "currency": row.get("currency").cloned().unwrap_or_else(|| json!("USD")),
                    "fx_rate_usd": row["fx_rate_usd"]
                })
            })
            .collect(),
    )
}

/// Seven-day inclusive cutoff, matching 3.x `get_balance_history` + `_EarnedSteps`.
/// Counts retired accounts, carries each series' last balance from before the
/// window or mapping boundary, keeps separate accounts separate, and requires
/// at least two merged `(date, currency)` entries inside the 7-day window.
pub fn movement(earnings: &[Value], slug: &str, today: NaiveDate) -> Option<bool> {
    movement_with_history(earnings, None, slug, today)
}

pub fn movement_with_history(
    earnings: &[Value],
    balance_history: Option<&[Value]>,
    slug: &str,
    today: NaiveDate,
) -> Option<bool> {
    movement_with_history_and_payouts(earnings, balance_history, &[], slug, today)
}

pub fn movement_with_history_and_payouts(
    earnings: &[Value],
    balance_history: Option<&[Value]>,
    payouts: &[Value],
    slug: &str,
    today: NaiveDate,
) -> Option<bool> {
    type Prev = (String, f64, Option<f64>, NaiveDate, bool);

    if let Some(hist) = balance_history {
        let mut first: BTreeMap<(&str, &str), bool> = BTreeMap::new();
        for row in hist {
            let date = row["date"].as_str()?;
            let currency = row["currency"].as_str().unwrap_or("USD");
            let ok = currency.is_empty()
                || currency.eq_ignore_ascii_case("USD")
                || row["fx_rate_usd"].as_f64().is_some_and(|r| r != 0.0);
            first.entry((date, currency)).or_insert(ok);
        }
        if first.len() < 2 || !first.values().all(|&ok| ok) {
            return None;
        }
    }

    let mut rows: Vec<(NaiveDate, &str, &Value)> = Vec::new();
    for row in earnings.iter().filter(|r| r["platform"] == slug) {
        let date_str = row["date"].as_str()?;
        let date = date_str.parse::<NaiveDate>().ok()?;
        rows.push((date, date_str, row));
    }
    rows.sort_by_key(|a| a.0);

    let mut confirmed_payouts: Vec<cashpilot_earnings::Payout> = Vec::new();
    for p in payouts {
        if let Some(plat) = p.get("platform").and_then(Value::as_str)
            && plat != slug
        {
            continue;
        }
        if p.get("confirmed")
            .is_some_and(|v| v == false || v.as_i64() == Some(0))
        {
            continue;
        }
        let Some(amount) = p["amount"].as_f64().filter(|a| a.is_finite() && *a > 0.0) else {
            continue;
        };
        let Some(at) = p["detected_at"].as_str().or_else(|| p["paid_on"].as_str()) else {
            continue;
        };
        let Some(day) = cashpilot_earnings::parse_utc_day(at) else {
            continue;
        };
        let ccy = p["currency"].as_str().unwrap_or("USD").trim();
        confirmed_payouts.push(cashpilot_earnings::Payout {
            day,
            amount,
            currency: if ccy.is_empty() {
                "USD".to_owned()
            } else {
                ccy.to_ascii_uppercase()
            },
        });
    }

    struct BalanceDiff {
        since: i64,
        day: i64,
        in_window: bool,
        currency: String,
        before_bal: f64,
        after_bal: f64,
        rate: Option<f64>,
        prefer_server: bool,
        tie_key: String,
    }

    let epoch_day = |d: NaiveDate| {
        d.and_hms_opt(0, 0, 0)
            .map(|dt| dt.and_utc().timestamp().div_euclid(86_400))
            .unwrap_or(0)
    };

    let mut previous: BTreeMap<String, Prev> = BTreeMap::new();
    let mut pending: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut opening: BTreeMap<(String, String), Option<Prev>> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut fallback_first: BTreeMap<(&str, &str), bool> = BTreeMap::new();
    let mut earned_usd = 0.0_f64;
    let mut diff_steps: Vec<BalanceDiff> = Vec::new();

    for (date, date_str, row) in rows {
        let source = row["source"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("server");
        let series = row["account_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(source);

        let mut before = previous.get(series).cloned();
        if let Some(raw_splits) = row["split_dates"].as_str().filter(|s| !s.is_empty()) {
            let entry = pending.entry(series.to_owned()).or_insert_with(|| {
                let mut list: Vec<String> = serde_json::from_str(raw_splits).unwrap_or_default();
                list.sort();
                list.reverse();
                list
            });
            while entry.last().is_some_and(|d| d.as_str() <= date_str) {
                if let Some(split_day) = entry.pop() {
                    opening.insert((series.to_owned(), split_day), before.clone());
                }
            }
        }
        if !seen.contains(series)
            && let Some(boundary) = row["boundary"]
                .as_str()
                .filter(|b| !b.is_empty() && *b > "0001-01-01")
            && let Some(prior) = row["prior_series"].as_str().filter(|s| !s.is_empty())
        {
            before = opening
                .get(&(prior.to_owned(), boundary.to_owned()))
                .cloned()
                .unwrap_or_else(|| previous.get(prior).cloned());
        }
        seen.insert(series.to_owned());

        let currency_raw = row["currency"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("USD");
        let currency_trimmed = currency_raw.trim();
        let currency = if currency_trimmed.is_empty() {
            "USD".to_owned()
        } else {
            currency_trimmed.to_ascii_uppercase()
        };
        let fx_rate_usd = row["fx_rate_usd"].as_f64();
        let row_in_window = (date - today).num_days() >= -7;
        if balance_history.is_none() && row_in_window {
            let ok = currency == "USD" || fx_rate_usd.is_some_and(|r| r != 0.0);
            fallback_first.entry((date_str, currency_raw)).or_insert(ok);
        }
        let rate = if currency == "USD" {
            Some(1.0)
        } else {
            fx_rate_usd.filter(|&r| r.is_finite() && r > 0.0)
        };
        let Some(balance) = row["balance"].as_f64() else {
            if rate.is_none() {
                previous.remove(series);
                continue;
            }
            return None;
        };
        let earned = row["earned"].as_f64();
        let mapped = row["mapped"].as_str().is_some_and(|s| !s.is_empty());
        let step_rate = before
            .as_ref()
            .and_then(|(_, _, _, _, before_priced)| if *before_priced { rate } else { None });
        let counter = if let Some((ref bc, bb, Some(be), _, true)) = before
            && *bc == currency
            && earned.is_none()
            && mapped
            && rate.is_some()
        {
            Some(be + (balance - bb).max(0.0))
        } else if rate.is_some() {
            earned
        } else {
            None
        };
        previous.insert(
            series.to_owned(),
            (currency.clone(), balance, counter, date, rate.is_some()),
        );

        if let Some((bc, bb, be, bdate, _)) = before
            && bc == currency
        {
            let step_in_window = row_in_window && (bdate - today).num_days() >= -7;
            if let (Some(prev_e), Some(cur_e)) = (be, earned) {
                if step_in_window && let Some(r) = step_rate {
                    earned_usd += (cur_e - prev_e).max(0.0) * r;
                }
            } else {
                diff_steps.push(BalanceDiff {
                    since: epoch_day(bdate),
                    day: epoch_day(date),
                    in_window: step_in_window,
                    currency,
                    before_bal: bb,
                    after_bal: balance,
                    rate: step_rate,
                    prefer_server: source == "server",
                    tie_key: series.to_owned(),
                });
            }
        }
    }

    if !diff_steps.is_empty() {
        let payout_steps: Vec<cashpilot_earnings::PayoutStep<'_>> = diff_steps
            .iter()
            .map(|s| cashpilot_earnings::PayoutStep {
                since: s.since,
                day: s.day,
                currency: &s.currency,
                raw_delta: s.after_bal - s.before_bal,
                prefer_server: s.prefer_server,
                tie_key: &s.tie_key,
            })
            .collect();
        let allocated = cashpilot_earnings::allocate_payouts(&payout_steps, &confirmed_payouts);
        for (step, payout) in diff_steps.iter().zip(allocated) {
            if step.in_window
                && let Some(rate) = step.rate
            {
                earned_usd +=
                    cashpilot_earnings::balance_gain(step.before_bal, step.after_bal, payout)
                        * rate;
            }
        }
    }

    if balance_history.is_none()
        && (fallback_first.len() < 2 || !fallback_first.values().all(|&ok| ok))
    {
        return None;
    }

    Some(earned_usd > 0.0)
}

pub fn exchange_rates(cache: &Value, now: f64) -> Value {
    let mut rates = Rates {
        fiat: serde_json::from_value(cache["fiat"].clone()).unwrap_or_default(),
        crypto_usd: serde_json::from_value(cache["crypto_usd"].clone()).unwrap_or_default(),
    };
    rates.fiat.insert("USD".into(), 1.0);
    // The server records fractional Unix seconds. Avoid rounding the
    // observation across the shared pricing threshold.
    let fiat = &cache["fiat_updated"];
    let crypto = &cache["crypto_updated"];
    let stale = |stamp: &Value| {
        stamp
            .as_f64()
            .is_none_or(|t| t <= 0.0 || now - t > STALE_AFTER_SECONDS as f64)
    };
    let age = Staleness {
        fiat: stale(fiat),
        crypto: stale(crypto),
    };
    let oldest = match (fiat.as_f64(), crypto.as_f64()) {
        (Some(a), Some(b)) if a > 0.0 && b > 0.0 => {
            if a <= b {
                fiat.clone()
            } else {
                crypto.clone()
            }
        }
        _ => json!(0),
    };
    json!({
        "fiat": rates.fiat, "crypto_usd": rates.crypto_usd, "last_updated": oldest,
        "stale": age.any(), "fiat_stale": age.fiat, "crypto_stale": age.crypto
    })
}

fn amount(item: &Value, key: &str) -> Option<f64> {
    let Some(raw) = item.get(key) else {
        return Some(0.0);
    };
    raw.as_f64()
        .or_else(|| raw.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}

fn rounded(n: f64) -> Option<f64> {
    format!("{n:.6}")
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
}

fn node_row(node: &Value) -> Option<Value> {
    node.as_object()?;
    let mut sum = 0.0;
    if let Some(items) = node.get("earnings") {
        for item in items.as_array()? {
            item.as_object()?;
            sum += amount(item, "etherAmount")?;
        }
    }
    let lifetime = &node["lifetimeEarnings"];
    if !lifetime.is_null() && !lifetime.is_object() {
        return None;
    }
    let field = |key: &str| node.get(key).cloned().unwrap_or(json!(""));
    let nested = |key: &str, name: &str, default: Value| -> Option<Value> {
        Some(match node.get(key) {
            None => default,
            Some(obj) => obj.as_object()?.get(name).cloned().unwrap_or(default),
        })
    };
    Some(json!({
        "identity":field("identity"), "name":node["name"].as_str().unwrap_or_default(),
        "local_ip":field("localIp"),"online":nested("nodeStatus","online",json!(false))?,
        "country":nested("country","code",json!(""))?, "version":field("version"),
        "earnings_myst":rounded(sum)?, "lifetime_myst":rounded(amount(lifetime,"totalEther")?)?,
        "lifetime_settled_myst":rounded(amount(lifetime,"settledEther")?)?,
        "lifetime_unsettled_myst":rounded(amount(lifetime,"unsettledEther")?)?
    }))
}

/// A successful observation holds raw node measurements. Missing collector
/// support, unavailable observations and malformed batches all yield [].
pub fn per_node(service: &Value, observation: &Value) -> Value {
    if service["collector"]["per_node_earnings"] != true || observation["available"] != true {
        return json!([]);
    }
    let nodes = super::rows(&observation["nodes"]);
    Value::Array(
        nodes
            .iter()
            .map(node_row)
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_empty_currency_in_the_history_counts_as_usd() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 10).unwrap();
        let readings = [
            json!({"platform": "honeygain", "source": "server", "date": "2026-10-09", "balance": 10.0, "currency": ""}),
            json!({"platform": "honeygain", "source": "server", "date": "2026-10-10", "balance": 15.0, "currency": ""}),
        ];
        assert_eq!(
            movement_with_history(&readings, Some(&readings), "honeygain", today),
            Some(true)
        );
    }

    #[test]
    fn movement_counts_confirmed_same_currency_payout_on_balance_drop() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 10).unwrap();
        let readings = [
            json!({"platform": "honeygain", "source": "server", "date": "2026-10-09", "balance": 19.75, "currency": "USD"}),
            json!({"platform": "honeygain", "source": "server", "date": "2026-10-10", "balance": 0.0, "currency": "USD"}),
        ];
        assert_eq!(
            movement_with_history_and_payouts(&readings, Some(&readings), &[], "honeygain", today),
            Some(false)
        );
        let confirmed = [json!({
            "platform": "honeygain",
            "amount": 20.0,
            "currency": "USD",
            "confirmed": 1,
            "detected_at": "2026-10-10 08:00:00"
        })];
        assert_eq!(
            movement_with_history_and_payouts(
                &readings,
                Some(&readings),
                &confirmed,
                "honeygain",
                today
            ),
            Some(true)
        );
        let unconfirmed = [json!({
            "platform": "honeygain",
            "amount": 20.0,
            "currency": "USD",
            "confirmed": 0,
            "detected_at": "2026-10-10 08:00:00"
        })];
        assert_eq!(
            movement_with_history_and_payouts(
                &readings,
                Some(&readings),
                &unconfirmed,
                "honeygain",
                today
            ),
            Some(false)
        );
        let wrong_currency = [json!({
            "platform": "honeygain",
            "amount": 20.0,
            "currency": "EUR",
            "confirmed": 1,
            "detected_at": "2026-10-10 08:00:00"
        })];
        assert_eq!(
            movement_with_history_and_payouts(
                &readings,
                Some(&readings),
                &wrong_currency,
                "honeygain",
                today
            ),
            Some(false)
        );
    }

    #[test]
    fn movement_allocates_payouts_before_applying_seven_day_window() {
        // Account A opened before the 7-day window (2026-10-01: 20.0 -> 2026-10-09: 0.0, earned 0).
        // Account B dropped inside the window (2026-10-08: 16.0 -> 2026-10-09: 0.0, drop 16 >= 0.75 * 20).
        // One confirmed 20.0 payout on 2026-10-09 belongs to Account A's deeper -20.0 drop;
        // dropping pre-window rows before allocation or double-crediting would leak it to Account B (+4.0 -> true).
        let today = NaiveDate::from_ymd_opt(2026, 10, 10).unwrap();
        let readings = [
            json!({"platform": "honeygain", "source": "server", "account_id": "a1", "date": "2026-10-01", "balance": 20.0, "currency": "USD"}),
            json!({"platform": "honeygain", "source": "server", "account_id": "a1", "date": "2026-10-09", "balance": 0.0, "currency": "USD"}),
            json!({"platform": "honeygain", "source": "worker-1", "account_id": "a2", "date": "2026-10-08", "balance": 16.0, "currency": "USD"}),
            json!({"platform": "honeygain", "source": "worker-1", "account_id": "a2", "date": "2026-10-09", "balance": 0.0, "currency": "USD"}),
        ];
        let history = [
            json!({"date": "2026-10-08", "currency": "USD", "fx_rate_usd": 1.0}),
            json!({"date": "2026-10-09", "currency": "USD", "fx_rate_usd": 1.0}),
        ];
        let payouts = [json!({
            "platform": "honeygain",
            "amount": 20.0,
            "currency": "USD",
            "confirmed": 1,
            "detected_at": "2026-10-09 08:00:00"
        })];
        assert_eq!(
            movement_with_history_and_payouts(
                &readings,
                Some(&history),
                &payouts,
                "honeygain",
                today
            ),
            Some(false)
        );
    }

    #[test]
    fn movement_allocates_payouts_before_filtering_unpriced_steps() {
        // Minor 3: Account A has an unpriced EUR drop of -19.75; Account B has a priced
        // EUR drop of -19.00 (fx_rate_usd = 2.0). Priced rows appear first on each date so
        // the history pricing gate passes. One confirmed 20.00 EUR payout must be allocated
        // to Account A's deeper -19.75 drop first, then filtered out as unpriced -> Some(false)
        // instead of leaking the payout onto priced Account B (+2.00 USD -> Some(true)).
        let today = NaiveDate::from_ymd_opt(2026, 10, 10).unwrap();
        let readings = [
            json!({"platform": "svc", "source": "server", "account_id": "b", "date": "2026-10-08", "balance": 19.0, "currency": "EUR", "fx_rate_usd": 2.0}),
            json!({"platform": "svc", "source": "worker", "account_id": "a", "date": "2026-10-08", "balance": 19.75, "currency": "EUR", "fx_rate_usd": null}),
            json!({"platform": "svc", "source": "server", "account_id": "b", "date": "2026-10-09", "balance": 0.0, "currency": "EUR", "fx_rate_usd": 2.0}),
            json!({"platform": "svc", "source": "worker", "account_id": "a", "date": "2026-10-09", "balance": 0.0, "currency": "EUR", "fx_rate_usd": null}),
        ];
        let payouts = [json!({
            "platform": "svc",
            "amount": 20.0,
            "currency": "EUR",
            "confirmed": 1,
            "detected_at": "2026-10-09 08:00:00"
        })];
        assert_eq!(
            movement_with_history_and_payouts(&readings, None, &payouts, "svc", today),
            Some(false)
        );

        // An unpriced intermediate day must still break pricing continuity (10 priced ->
        // 15 unpriced -> 20 priced with no payouts must not report positive priced gain).
        let gap_readings = [
            json!({"platform": "svc", "source": "server", "account_id": "a", "date": "2026-10-07", "balance": 10.0, "currency": "EUR", "fx_rate_usd": 2.0}),
            json!({"platform": "svc", "source": "server", "account_id": "a", "date": "2026-10-08", "balance": 15.0, "currency": "EUR", "fx_rate_usd": null}),
            json!({"platform": "svc", "source": "server", "account_id": "a", "date": "2026-10-09", "balance": 20.0, "currency": "EUR", "fx_rate_usd": 2.0}),
        ];
        let history = [
            json!({"date": "2026-10-07", "currency": "EUR", "fx_rate_usd": 2.0}),
            json!({"date": "2026-10-09", "currency": "EUR", "fx_rate_usd": 2.0}),
        ];
        assert_eq!(
            movement_with_history_and_payouts(&gap_readings, Some(&history), &[], "svc", today),
            Some(false)
        );
    }
}
