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
    type Prev = (String, f64, Option<f64>);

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
        if (date - today).num_days() < -7 {
            continue;
        }
        rows.push((date, date_str, row));
    }
    rows.sort_by_key(|a| a.0);

    let mut previous: BTreeMap<String, Prev> = BTreeMap::new();
    let mut pending: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut opening: BTreeMap<(String, String), Option<Prev>> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut fallback_first: BTreeMap<(&str, &str), bool> = BTreeMap::new();
    let mut earned_usd = 0.0_f64;

    for (_date, date_str, row) in rows {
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
        let currency = currency_raw.to_ascii_uppercase();
        let fx_rate_usd = row["fx_rate_usd"].as_f64();
        if balance_history.is_none() {
            let ok = currency == "USD" || fx_rate_usd.is_some_and(|r| r != 0.0);
            fallback_first.entry((date_str, currency_raw)).or_insert(ok);
        }
        let rate = if currency == "USD" {
            Some(1.0)
        } else {
            fx_rate_usd.filter(|&r| r.is_finite() && r > 0.0)
        };
        let Some(rate) = rate else {
            previous.remove(series);
            continue;
        };

        let balance = row["balance"].as_f64()?;
        let earned = row["earned"].as_f64();
        let mapped = row["mapped"].as_str().is_some_and(|s| !s.is_empty());
        let counter = if let Some((ref bc, bb, Some(be))) = before
            && *bc == currency
            && earned.is_none()
            && mapped
        {
            Some(be + (balance - bb).max(0.0))
        } else {
            earned
        };
        previous.insert(series.to_owned(), (currency.clone(), balance, counter));

        if let Some((bc, bb, be)) = before
            && bc == currency
        {
            let delta = match (be, earned) {
                (Some(prev_e), Some(cur_e)) => cur_e - prev_e,
                _ => balance - bb,
            }
            .max(0.0);
            earned_usd += delta * rate;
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
}
