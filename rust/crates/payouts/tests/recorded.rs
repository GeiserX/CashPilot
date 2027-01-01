//! Recorded on synthetic inputs with CashPilot 4.0.7 at 93dda27bb.
use cashpilot_payouts::{
    Cashout, Payout, Point, Rates, State, Tier, balance_change, cashout_eligibility, daily_rate,
    detect, lifetime_earned, project,
};
use serde_json::{Value, json};

fn evaluate(case: &Value) -> Value {
    let fx = Rates {
        fiat_per_usd: &[("EUR", 0.8)],
        usd_per_token: &[("STORJ", 0.25)],
    };
    let raw = &case["cashout"];
    let policy = Cashout {
        min_amount: raw["min_amount"].as_f64(),
        min_after_first: raw["min_after_first"].as_f64(),
        min_exclusive: raw["min_exclusive"].as_bool().unwrap_or_default(),
        currency: raw["currency"].as_str().unwrap_or(""),
        ..Cashout::default()
    };
    let tier = if case["after_first"].as_bool().unwrap_or_default() {
        Tier::AfterFirst
    } else {
        Tier::FirstOrUnknown
    };
    let currency = case["currency"].as_str().unwrap();
    let balance = case["balance"].as_f64().unwrap();
    let previous = case["previous"].as_f64().unwrap();
    let history: Vec<_> = case["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| Point {
            day: row[0].as_i64(),
            balance: row[1].as_f64(),
            earned: row[2].as_f64(),
        })
        .collect();
    let check = cashout_eligibility(Some(balance), Some(policy), currency, tier, fx);
    let rate = daily_rate(&history);
    let out = project(Some(balance), Some(policy), currency, tier, rate, fx);
    let mut args = json!({});
    if matches!(out.state, State::Projected | State::TooFar | State::Reached)
        || out.message_key == "payouts.balance_must_exceed"
    {
        args["threshold"] = json!(out.threshold_text);
    }
    if let Some(days) = out.whole_days {
        args["days"] = json!(days);
    }
    if let Some(text) = out.rate_text {
        args["rate"] = json!(text);
    } else if let Some(text) = out.remaining_text {
        args["remaining"] = json!(text);
    }
    let drop = detect(
        Some(previous),
        balance,
        Some(policy),
        currency,
        case["reported"].as_f64(),
        fx,
    )
    .map(|p| json!([p.amount,false,{"amount":p.amount_text,"threshold":p.threshold_text}]));
    let paid = Payout {
        amount: 0.00012345,
        currency,
        confirmed: true,
        fx_rate_usd: None,
    };
    let ledger = [
        paid,
        Payout {
            amount: 10.0,
            confirmed: false,
            ..paid
        },
    ];
    json!({
        "eligibility":[check.eligible,check.minimum],
        "rate":rate,
        "state":out.state.as_str(),
        "days":out.days,
        "remaining":out.remaining,
        "rate_per_day":out.rate_per_day,
        "summary":[out.message_key,args],
        "change":balance_change(previous,balance),
        "drop":drop,
        "amount":fx.format_amount(balance,currency),
        "lifetime":lifetime_earned(Some(balance),currency,policy,&ledger,None).earned,
    })
}

fn records() -> Vec<(Value, Value)> {
    let pairs: Vec<(Value, Value)> = serde_json::from_str(include_str!("recorded.json")).unwrap();
    assert_eq!(pairs.len(), 18);
    pairs
}

#[test]
fn recorded_payouts() {
    for (case, expected) in records() {
        assert_eq!(evaluate(&case), expected, "input {case}");
    }
}

#[test]
fn rejects_changed_cashout_state() {
    let (case, expected) = records().remove(0);
    let mut actual = evaluate(&case);
    actual["state"] = Value::Null;
    assert_ne!(actual, expected);
}
