//! Opt-in hosted Linux differential check. No application startup is required.
use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

use cashpilot_payouts::{
    Cashout, Payout, Point, Rates, State, Tier, balance_change, cashout_eligibility, daily_rate,
    detect, lifetime_earned, project,
};
use serde_json::{Value, json};

fn cases() -> Vec<Value> {
    let series = json!([[1, 0.0, null], [2, 1.0, null], [3, 2.0, null]]);
    let mut cases = Vec::new();
    let mut add = |cashout: Value, currency: &str, previous: f64, balance: f64, history: &Value| {
        cases.push(json!({"cashout":cashout,"currency":currency,"previous":previous,"balance":balance,"history":history}));
    };
    let usd = json!({"min_amount":20.0,"currency":"USD"});
    for balance in [0.0, 10.0, 20.0] {
        add(usd.clone(), "USD", 25.0, balance, &series);
    }
    add(usd.clone(), "USD", 25.0, 1.0, &json!([]));
    add(
        usd.clone(),
        "USD",
        0.0,
        1.0,
        &json!([[null, 1, null], [null, 1, null], [null, 1, null]]),
    );
    add(
        usd.clone(),
        "USD",
        2.0,
        1.0,
        &json!([[1, 0, null], [2, 0.01, null], [3, 0.02, null]]),
    );
    add(
        usd.clone(),
        "USD",
        25.0,
        1.0,
        &json!([[1, 10, 12], [3, null, null], [4, 0, 14], [11, 1, null]]),
    );
    add(usd, "EUR", 20.0, 12.3456, &series);
    for minimum in [None, Some(0.0), Some(4.0)] {
        add(
            json!({"min_amount":minimum,"currency":"STORJ"}),
            "USD",
            25.0,
            0.5,
            &series,
        );
    }
    add(
        json!({"min_amount":4.0,"currency":"UNKNOWN"}),
        "USD",
        15.0,
        2.0,
        &series,
    );
    add(json!({"min_amount":0.01}), "XMR", 0.011, 0.001, &series);
    add(
        json!({"min_amount":0.01}),
        "XMR",
        0.010999999999,
        0.001,
        &series,
    );
    add(
        json!({"min_amount":0.01048576}),
        "BTC",
        0.01619128,
        0.0002,
        &series,
    );
    add(
        json!({"min_amount":0.05,"min_exclusive":true}),
        "USD",
        0.1,
        0.05,
        &series,
    );
    let tier = json!({"min_amount":4.0,"min_after_first":2.0});
    add(tier.clone(), "USD", 5.0, 3.0, &series);
    add(tier, "USD", 5.0, 3.0, &series);
    cases.last_mut().unwrap()["after_first"] = json!(true);
    cases[0]["reported"] = json!(30.0);
    cases
}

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

#[test]
#[ignore = "hosted Linux with Python 3.10+ and CashPilot c3c833f4 app/payouts.py"]
fn pinned_python() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let reference = std::env::var_os("CASHPILOT_PAYOUTS_PY")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("../../../app/payouts.py"));
    let mut child = Command::new("python3")
        .args(["-I", "-B"])
        .arg(root.join("tests/reference.py"))
        .arg(reference)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let cases = cases();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&cases).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let expected: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(cases.len(), expected.len());
    for (case, expected) in cases.iter().zip(expected) {
        assert_eq!(evaluate(case), expected, "input {case}");
    }
}
