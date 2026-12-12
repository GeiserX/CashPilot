use cashpilot_desktop_pools::{active, income_steps, period_delta};
use cashpilot_earnings::{Day, Reading, Step, Stream};
use cashpilot_readings::{DESKTOP_SOURCE, PoolRow};

const A: Option<&str> = Some("00000000-0000-4000-8000-000000000001");
const B: Option<&str> = Some("00000000-0000-4000-8000-000000000002");

fn row(id: i64, day: Day, account: Option<&str>, hash: &str, balance: f64, unit: &str) -> PoolRow {
    PoolRow {
        id,
        stream: Stream::new("synthetic", DESKTOP_SOURCE, account).unwrap(),
        reading: Reading {
            day,
            balance,
            currency: unit.into(),
            earned: None,
            fx_rate_usd: None,
        },
        pool_hash: hash.into(),
    }
}

#[test]
fn active_borrows_the_last_exact_match_across_accounts() {
    let rows = [
        row(9, 1, A, "x", 60., "USD"),
        row(1, 2, A, "x", 61., "USD"),
        row(2, 2, B, "x", 10., "USD"),
        row(3, 2, A, "X", 80., "USD"),
        row(4, 3, None, "", 99., "USD"),
    ];
    let selected = active(&rows, &String::from("x")).unwrap();
    assert!(std::ptr::eq(selected, &rows[2]));
    assert!(active(&rows, "").is_none());
    assert!(active(&rows, "missing").is_none());
    assert!(active(&[], "x").is_none());
}

#[test]
fn income_uses_daily_closes_in_insert_order_for_every_account_and_hash() {
    let rows = [
        row(1, 1, A, "x", 1., "USD"),
        row(2, 1, A, "y", 10., "USD"),
        row(3, 1, B, "x", 20., "USD"),
        row(4, 1, A, "x", 2., "USD"),
        row(5, 1, None, "", 30., "USD"),
        row(6, 3, A, "x", 90., "USD"),
        row(7, 3, B, "x", 23., "USD"),
        row(8, 3, A, "y", 12., "USD"),
        row(9, 3, None, "", 34., "USD"),
        row(10, 3, A, "x", 3., "USD"),
        row(11, 4, A, "x", 8., "USD"),
    ];
    let steps = income_steps(&rows);
    let amounts: Vec<_> = steps.iter().map(|s| (s.since, s.day, s.amount)).collect();
    assert_eq!(
        amounts,
        [(1, 3, 3.), (1, 3, 2.), (1, 3, 4.), (1, 3, 1.), (3, 4, 5.)]
    );
}

#[test]
fn income_resets_on_dips_and_unit_changes_and_prices_only_at_the_close() {
    let mut rows = [
        row(1, 1, None, "x", 9., "USD"),
        row(2, 2, None, "x", 3., ""),
        row(3, 3, None, "x", 4., " usd "),
        row(4, 4, None, "x", 40., "coin"),
        row(5, 5, None, "x", 42., " COIN "),
        row(6, 6, None, "x", 45., "COIN"),
        row(7, 7, None, "x", 60., "grass"),
        row(8, 8, None, "x", 70., "GRASS"),
        row(9, 9, None, "x", 80., "coin"),
    ];
    rows[2].reading.fx_rate_usd = Some(77.);
    rows[4].reading.fx_rate_usd = Some(3.);
    rows[5].reading.fx_rate_usd = Some(f64::INFINITY);
    let steps = income_steps(&rows);
    assert_eq!(steps.len(), 3);
    assert_eq!(
        steps[0],
        Step {
            since: 2,
            day: 3,
            currency: "USD".into(),
            amount: 1.,
            closing_rate_usd: Some(1.),
            usd: Some(1.),
        }
    );
    assert_eq!(
        steps[1],
        Step {
            since: 4,
            day: 5,
            currency: "COIN".into(),
            amount: 2.,
            closing_rate_usd: Some(3.),
            usd: Some(6.),
        }
    );
    assert_eq!(
        steps[2],
        Step {
            since: 5,
            day: 6,
            currency: "COIN".into(),
            amount: 3.,
            closing_rate_usd: None,
            usd: None,
        }
    );
}

#[test]
fn periods_restart_on_return_while_income_keeps_the_previous_hash_close() {
    let rows = [
        row(1, 0, None, "x", 1., "USD"),
        row(2, 0, None, "x", 5., "USD"),
        row(3, 3, None, "x", 7., "USD"),
        row(4, 3, None, "y", 10., "ALT"),
        row(5, 3, None, "y", 14., "ALT"),
        row(6, 3, None, "x", 80., "USD"),
        row(7, 3, None, "x", 83., "USD"),
        row(8, 4, None, "x", 99., "USD"),
    ];
    let convert = |value: f64, unit: &str| match unit {
        "USD" => Some(value),
        "ALT" => Some(value * 2.),
        _ => None,
    };
    assert_eq!(period_delta(&rows, 0, 3, convert), 2. + 8. + 3.);
    assert_eq!(period_delta(&rows, 2, 3, convert), 13.);
    assert_eq!(period_delta(&rows, 3, 4, convert), 16.);
    assert_eq!(period_delta(&rows, 0, 2, convert), 0.);
    assert_eq!(income_steps(&rows)[0].amount, 78.);
}

#[test]
fn tagged_accounts_open_inside_the_window_and_legacy_needs_a_switch() {
    let rows = [
        row(1, 1, None, "", 1., "USD"),
        row(2, 1, A, "x", 4., "USD"),
        row(3, 1, B, "x", 100., "USD"),
        row(4, 1, None, "", 90., "USD"),
        row(5, 1, A, "x", 6., "USD"),
        row(6, 1, None, "y", 10., "USD"),
        row(7, 1, B, "x", 103., "USD"),
        row(8, 1, None, "y", 14., "USD"),
    ];
    assert_eq!(period_delta(&rows, 0, 1, |v, _| Some(v)), 2. + 3. + 4.);
    assert!(income_steps(&rows).is_empty());
}

#[test]
fn each_period_converts_both_endpoints_then_clamps_its_net_change() {
    let rows = [
        row(1, 0, A, "x", 4., ""),
        row(2, 1, A, "x", 90., "USD"),
        row(3, 1, A, "x", 6., "USD"),
        row(4, 1, A, "y", 80., "USD"),
        row(5, 1, A, "y", 1., "USD"),
        row(6, 1, A, "z", 10., "ALT"),
        row(7, 1, A, "z", 11., "ALT"),
        row(8, 1, A, "w", 5., "ALT"),
        row(9, 1, A, "w", 7., "ALT"),
        row(10, 2, A, "v", 100., "FINAL"),
    ];
    let mut calls = Vec::new();
    let delta = period_delta(&rows, 0, 1, |value, unit| {
        calls.push((value, unit.to_owned()));
        match unit {
            "FINAL" => Some(value * value),
            "USD" => Some(value),
            "ALT" if value == 10. => Some(value),
            _ => None,
        }
    });
    assert_eq!(delta, 36. - 16.);
    assert_eq!(
        calls,
        [
            (4., "FINAL".to_owned()),
            (6., "FINAL".to_owned()),
            (80., "USD".to_owned()),
            (1., "USD".to_owned()),
            (10., "ALT".to_owned()),
            (11., "ALT".to_owned()),
            (5., "ALT".to_owned()),
        ]
    );
}
