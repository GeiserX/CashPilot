//! Hosted-only differential against the pinned Python functions. No application startup.
use std::collections::BTreeMap;
use std::process::{Command, Stdio};

use cashpilot_earnings::{Amounts, Report};
use cashpilot_pricing::{Host, Rates};
use serde_json::{Value, json};

fn compare(rates: &Rates, rows: &[(&str, &str, f64, Option<f64>)]) -> Value {
    let mut holdings = BTreeMap::<&str, Report>::new();
    let mut recorded_usd = BTreeMap::<String, Amounts>::new();
    let mut input = vec![];
    for &(slug, unit, amount, rate) in rows {
        holdings
            .entry(slug)
            .or_default()
            .total
            .balances
            .insert(unit.into(), amount);
        if let Some(rate) = rate {
            recorded_usd
                .entry(slug.into())
                .or_default()
                .insert(unit.into(), rate);
        }
        input.push(json!({
            "platform": slug, "currency": unit, "balance": amount, "fx_rate_usd": rate
        }));
    }
    let host = Host::Server {
        fiat_updated: Some(10000),
        crypto_updated: Some(10000),
        recorded_usd: &recorded_usd,
    };
    let reports = holdings
        .iter()
        .map(|(&slug, report)| (slug, report))
        .collect();
    let summary = rates.summary(&reports, host, 10000);
    json!({
        "rows": input,
        "expected": {
            // Legacy JSON sends zero even for complete loss of coverage.
            "total": summary.total.unwrap_or(0.0),
            "has_readings": summary.has_readings,
            "unpriced_platforms": summary.unpriced_platforms
        }
    })
}

#[test]
#[ignore = "requires Python 3.13 and CASHPILOT_SERVER_REFERENCE at c3c833f4"]
fn compare_pinned_server() {
    let rates = Rates {
        fiat: [("EUR".into(), 0.92)].into(),
        crypto_usd: [("MYST".into(), 0.10)].into(),
    };
    let conversions: BTreeMap<_, _> = ["USD", "EUR", "MYST", "GRASS", "UNKNOWN"]
        .into_iter()
        .map(|unit| (unit, [rates.to_usd(4.0, unit), rates.from_usd(4.0, unit)]))
        .collect();
    let cases = [
        compare(&rates, &[]),
        compare(&rates, &[("a", "USD", 0.0, None)]),
        compare(&rates, &[("a", "USD", 2.675, None)]),
        compare(
            &rates,
            &[("a", "MYST", 20.0, Some(0.5)), ("b", "USD", 10.0, None)],
        ),
        compare(
            &rates,
            &[("a", "OTHER", 110.0, Some(0.12)), ("b", "EUR", 92.0, None)],
        ),
        compare(
            &rates,
            &[("a", "MYST", 0.04, None), ("b", "MYST", 0.04, None)],
        ),
        compare(
            &rates,
            &[
                ("a", "GRASS", 1200.0, None),
                ("b", "OTHER", 10.0, Some(0.0)),
            ],
        ),
        compare(
            &rates,
            &[("a", "OTHER", 20.0, None), ("b", "USD", 0.0, None)],
        ),
    ];
    let input = json!({
        "fiat": rates.fiat, "crypto": rates.crypto_usd, "conversions": conversions, "cases": cases,
    });
    let mut child = Command::new("python3")
        .args(["-IB", "tests/server_reference.py"])
        .arg(std::env::var_os("CASHPILOT_SERVER_REFERENCE").expect("reference checkout"))
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &input).unwrap();
    assert!(child.wait().unwrap().success());
}
