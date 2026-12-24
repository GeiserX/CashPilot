use super::{nonempty, now, rows};
use chrono::NaiveDate;
use serde_json::{Value, json};

fn destinations(entries: &[Value]) -> impl Iterator<Item = (&str, &str, &str)> {
    entries.iter().filter_map(|e| {
        if !matches!(e["model"].as_str(), Some("external" | "minted")) {
            return None;
        }
        Some((
            nonempty(&e["slug"])?,
            nonempty(&e["chain"])?,
            nonempty(&e["address"])?,
        ))
    })
}

fn observation<'a>(f: &'a Value, chain: &str, address: &str) -> &'a Value {
    rows(&f["observations"])
        .iter()
        .find(|o| o["chain"] == chain && o["address"] == address)
        .unwrap_or(&Value::Null)
}

fn decimal(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if s.parse::<f64>().is_ok_and(f64::is_finite) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Project per-destination synthetic observations into per-service balances.
pub fn balances(f: &Value, entries: &[Value]) -> Value {
    let mut balances = json!({});
    let mut checked = 0;
    let mut unreadable = 0;
    for (slug, chain, address) in destinations(entries) {
        let symbol = match chain {
            "ethereum" => "ETH",
            "ethereum-classic" => "ETC",
            "polygon" => "POL",
            "solana" => "SOL",
            "bitcoin" => "BTC",
            "kaspa" => "KAS",
            "monero" => "XMR",
            _ => continue,
        };
        let private = chain == "monero";
        let b = &observation(f, chain, address)["balance"];
        let amount = decimal(&b["amount"]);
        let state = if private {
            "unsupported"
        } else {
            checked += 1;
            match b["state"].as_str() {
                Some("invalid") => "invalid",
                Some("unsupported") => "unsupported",
                Some("known") | None if amount.is_some() => "known",
                _ => "unreachable",
            }
        };
        if matches!(state, "invalid" | "unreachable") {
            unreadable += 1;
        }
        let detail = if private {
            Some(
                "Reading a Monero balance needs a private view key. Check the balance in your wallet.",
            )
        } else {
            b["detail"].as_str().or_else(|| {
                (state == "invalid").then_some("That address is not well formed for this chain.")
            })
        };
        let known = state == "known";
        balances[slug] = json!({
            "state":state,"chain":chain,"symbol":symbol,"private":private,"detail":detail,
            "amount":amount.filter(|_|known),"pending":decimal(&b["pending"]).filter(|_|known),
            "source":b["source"].as_str().filter(|_|known)
        });
    }
    json!({"balances":balances,"checked":checked,"unreadable":unreadable})
}

fn receipt(chain: &str, address: &str, obs: &Value, fresh: bool) -> Value {
    let raw = &obs[if fresh { "fresh_receipt" } else { "receipt" }];
    let unsupported = match chain {
        "monero" => Some(("monero", "Monero transfers are private by design.")),
        "ethereum-classic" => Some((
            "ethereum_classic",
            "No explorer CashPilotClub can use lists Ethereum Classic transfers.",
        )),
        "solana" => Some((
            "solana",
            "A Solana token payout lands in a token account this address's history does not list.",
        )),
        "bitcoin" | "polygon" | "ethereum" | "kaspa" => None,
        _ => Some(("no_explorer", "No explorer is configured for this chain.")),
    };
    let mut source = raw["source"].as_str();
    let mut arrived = None;
    let (state, reason, detail) = if let Some((reason, detail)) = unsupported {
        source = None;
        ("unsupported", Some(reason), Some(detail))
    } else if raw["state"] == "invalid" {
        (
            "invalid",
            Some("invalid_address"),
            Some("That address is not well formed for this chain."),
        )
    } else if raw["state"] == "unsupported" {
        ("unsupported", Some("chain_off"), raw["detail"].as_str())
    } else if chain == "kaspa" {
        let b = &obs["balance"];
        source = None;
        match decimal(&b["amount"])
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|_| b["state"].is_null() || b["state"] == "known")
        {
            Some(n) if n > 0.0 => {
                source = b["source"].as_str();
                arrived = Some(true);
                ("known", None, None)
            }
            Some(_) => (
                "unreachable",
                Some("kaspa_history"),
                Some(
                    "Kaspa's explorer cannot list an address's full history; only a balance above zero shows a receipt.",
                ),
            ),
            None => (
                "unreachable",
                Some("explorer_failed"),
                Some("The Kaspa balance could not be read."),
            ),
        }
    } else if raw["state"] == "no_key" || (raw.is_null() && matches!(chain, "ethereum" | "polygon"))
    {
        (
            "no_key",
            Some("no_key"),
            Some("Set CASHPILOT_ETHERSCAN_API_KEY to your own Etherscan API key."),
        )
    } else if (raw["state"].is_null() || raw["state"] == "known") && raw["arrived"].is_boolean() {
        arrived = raw["arrived"].as_bool();
        ("known", None, None)
    } else {
        (
            "unreachable",
            Some(nonempty(&raw["reason"]).unwrap_or("explorer_failed")),
            Some(nonempty(&raw["detail"]).unwrap_or("The explorer did not answer.")),
        )
    };
    json!({"chain":chain,"address":address,"state":state,"source":source,
        "arrived":arrived,"reason":reason,"detail":detail})
}

fn normalized(chain: &str, address: &str) -> String {
    let label = address.trim();
    if matches!(chain, "ethereum" | "polygon" | "ethereum-classic")
        || (chain == "bitcoin" && label.to_ascii_lowercase().starts_with("bc1"))
    {
        label.to_ascii_lowercase()
    } else {
        label.to_owned()
    }
}

fn number(v: &Value) -> Option<f64> {
    // SQLite readings are REAL. Refuse integer inputs that could round across
    // a threshold when projected to that representation.
    v.as_f64()
        .filter(|n| n.is_finite() && n.abs() < 9_007_199_254_740_992.0)
}

// SQLite returns REAL readings, which Python compares by value: 2 and 2.0
// are the same reading.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

pub fn candidate(f: &Value, slug: &str, chain: &str, address: &str) -> Option<Value> {
    let service = rows(&f["services"]).iter().find(|s| s["slug"] == slug)?;
    let terms = &service["cashout"];
    let minimum = number(&terms["min_amount"])?;
    let currency = terms["currency"].as_str()?.trim().to_uppercase();
    if minimum <= 0.0
        || currency.is_empty()
        || terms["min_fixed"] != true
        || terms["method"] != "auto"
        || service["collector"]["per_node_earnings"] == true
    {
        return None;
    }

    let today = now(f).date();
    let label = normalized(chain, address);
    let mut history: Vec<_> = rows(&f["history"][slug])
        .iter()
        .filter(|r| r["source"].is_null() || r["source"] == "server")
        .collect();
    history.sort_by(|a, b| b["date"].as_str().cmp(&a["date"].as_str()));
    // Walk backwards. An older invalid day ends the run but cannot invalidate
    // a complete, more recent run. A recent gap or drop cannot be skipped.
    let mut newer: Option<(NaiveDate, f64)> = None;
    let mut closing = None;
    let mut held = 0;
    for r in history {
        let (Some(day), Some(low), Some(last)) = (
            r["date"]
                .as_str()
                .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()),
            number(&r["daily_low"]),
            number(&r["balance"]),
        ) else {
            break;
        };
        if r["payout_address"] != label
            || !r["currency"]
                .as_str()
                .is_some_and(|c| c.to_uppercase() == currency)
            || (today - day).num_days() > 90
            || low <= minimum
            || last < low
        {
            break;
        }
        if let Some((next, next_low)) = newer {
            if (next - day).num_days() != 1 || last > next_low {
                break;
            }
            held += 1;
        } else {
            if !(0..=1).contains(&(today - day).num_days()) {
                return None;
            }
            closing = Some(last);
        }
        newer = Some((day, low));
    }
    if held < 7 || closing? <= newer?.1 {
        return None;
    }
    Some(
        json!({"address":address,"held_days":held,"minimum":terms["min_amount"].to_string(),"currency":currency}),
    )
}

/// Only a successful fresh read can replace the first receipt. A warning also
/// needs an unchanged history and two explicit negative answers.
pub fn receipts(f: &Value, entries: &[Value]) -> Value {
    let mut receipts = json!({});
    let mut findings = json!({});
    for (slug, chain, address) in destinations(entries) {
        let chain = chain.to_lowercase();
        let obs = observation(f, &chain, address);
        let mut result = receipt(&chain, address, obs, false);
        if result["arrived"] == false
            && let Some(warning) = candidate(f, slug, &chain, address)
        {
            let fresh = receipt(&chain, address, obs, true);
            if fresh["state"] == "known" {
                if fresh["arrived"] == false
                    && f["fresh_history"]
                        .get(slug)
                        .is_none_or(|h| same(h, &f["history"][slug]))
                {
                    findings[slug] = warning;
                }
                result = fresh;
            }
        }
        receipts[slug] = result;
    }
    json!({"receipts":receipts,"findings":findings})
}
