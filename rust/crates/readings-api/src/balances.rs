use std::collections::BTreeMap;

use cashpilot_earnings::{Ledger, Reading, Stream};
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

/// Seven-day inclusive cutoff, just as in get_balance_history. Never use
/// a live quote to fill a gap in the recorded series.
pub fn movement(earnings: &[Value], slug: &str, today: NaiveDate) -> Option<bool> {
    let mut ledger = Ledger::default();
    let mut count = 0;
    for row in earnings.iter().filter(|r| r["platform"] == slug) {
        if row["retired"].as_bool() == Some(true) || row["retired"].as_i64() == Some(1) {
            continue;
        }
        let date = row["date"].as_str()?.parse::<NaiveDate>().ok()?;
        let day = (date - today).num_days();
        if day < -7 {
            continue;
        }
        let currency = row["currency"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("USD");
        let fx_rate_usd = row["fx_rate_usd"].as_f64();
        if !currency.eq_ignore_ascii_case("USD") && fx_rate_usd.is_none_or(|rate| rate == 0.0) {
            return None;
        }
        let source = row["source"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("server");
        let stream_key = row["account_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(source);
        let stream = Stream::new(slug, stream_key, None).ok()?;
        ledger
            .upsert(
                &stream,
                Reading {
                    day,
                    currency: currency.into(),
                    balance: row["balance"].as_f64()?,
                    earned: row["earned"].as_f64(),
                    fx_rate_usd,
                },
            )
            .ok()?;
        count += 1;
    }
    // The Python gate counts rows across sources, even if there was no
    // comparable pair within a single source.
    (count >= 2).then(|| {
        ledger
            .report(slug, i64::MAX)
            .total
            .accrued_usd
            .unwrap_or_default()
            > 0.0
    })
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
