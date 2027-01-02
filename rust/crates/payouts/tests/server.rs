//! Single-series cases from CashPilot c3c833f4.
use cashpilot_payouts::{
    Cashout, Payout, Point, Rates, State, Tier,
    Tier::{AfterFirst, FirstOrUnknown},
    balance_change, cashout_eligibility, daily_rate, detect, lifetime_earned, project,
    server_totals,
};

const FX: Rates<'static> = Rates {
    fiat_per_usd: &[("EUR", 0.8)],
    usd_per_token: &[("STORJ", 0.25)],
};

fn policy(min: f64, currency: &str) -> Cashout<'_> {
    Cashout {
        min_amount: Some(min),
        currency,
        ..Cashout::default()
    }
}

#[test]
fn missing_and_zero_are_distinct_for_minimum_balance_and_rate() {
    let check =
        |balance, policy| cashout_eligibility(balance, policy, "USD", FirstOrUnknown, FX).eligible;
    let zero = Some(policy(0.0, "UNKNOWN"));
    assert_eq!(check(Some(4.0), None), Some(false));
    assert_eq!(check(Some(4.0), Some(Cashout::default())), None);
    assert_eq!(check(Some(4.0), Some(policy(-1.0, "USD"))), None);
    assert_eq!(check(None, zero), None);
    assert_eq!(check(Some(0.0), zero), Some(false));
    assert_eq!(check(Some(0.01), zero), Some(true));
    assert_eq!(
        project(Some(0.0), zero, "USD", FirstOrUnknown, None, FX).state,
        State::NoMinimumRequired
    );
    assert!(detect(Some(25.0), 0.0, zero, "USD", None, FX).is_none());
    let target = Some(policy(10.0, "USD"));
    let projection = |balance, rate| project(balance, target, "USD", FirstOrUnknown, rate, FX);
    assert_eq!(projection(None, Some(1.0)).remaining, None);
    assert_eq!(projection(Some(0.0), None).remaining, Some(10.0));
    assert_eq!(projection(Some(0.0), Some(0.0)).state, State::NotEarning);
}

#[test]
fn minimum_uses_balance_units_and_requires_real_quotes() {
    let token = policy(4.0, " storj ");
    assert_eq!(token.min_payout_in("", FirstOrUnknown, FX), Some(4.0));
    assert_eq!(token.min_payout_in("USD", FirstOrUnknown, FX), Some(1.0));
    assert_eq!(token.min_payout_in("EUR", FirstOrUnknown, FX), Some(0.8));
    assert_eq!(
        token.min_payout_in("USD", FirstOrUnknown, Rates::default()),
        None
    );
    assert_eq!(
        policy(5.0, "USD").min_payout_in("STORJ", FirstOrUnknown, FX),
        Some(20.0)
    );
    assert_eq!(
        policy(5.0, "USD").min_payout_in("MYST", FirstOrUnknown, FX),
        None
    );
    assert_eq!(
        project(Some(3.5), Some(token), "USD", FirstOrUnknown, None, FX).state,
        State::Reached
    );
}

#[test]
fn tiers_need_current_account_evidence_but_drops_use_the_lower_tier() {
    let repocket = Some(Cashout {
        min_after_first: Some(2.0),
        ..policy(4.0, "USD")
    });
    assert_eq!(Tier::from_confirmed(None, &[11]), FirstOrUnknown);
    assert_eq!(Tier::from_confirmed(Some(10), &[9, 10]), FirstOrUnknown);
    assert_eq!(Tier::from_confirmed(Some(10), &[9, 11]), AfterFirst);
    let check = |value, tier| cashout_eligibility(Some(value), repocket, "USD", tier, FX);
    assert_eq!(check(1.99, FirstOrUnknown).eligible, Some(false));
    assert_eq!(check(3.0, FirstOrUnknown).eligible, None);
    assert_eq!(check(3.0, FirstOrUnknown).minimum, Some(4.0));
    assert_eq!(check(4.0, FirstOrUnknown).eligible, Some(true));
    assert_eq!(check(2.0, AfterFirst).eligible, Some(true));
    assert_eq!(check(2.0, AfterFirst).minimum, Some(2.0));
    assert_eq!(
        project(Some(3.0), repocket, "USD", FirstOrUnknown, Some(1.0), FX).remaining,
        None
    );
    assert_eq!(
        detect(Some(3.0), 0.0, repocket, "USD", None, FX)
            .unwrap()
            .threshold,
        2.0
    );
}

#[test]
fn strict_cutoff_allows_an_exact_drop_but_not_a_withdrawal() {
    let bitping = Some(Cashout {
        min_exclusive: true,
        ..policy(0.05, "USD")
    });
    let result = project(Some(0.05), bitping, "USD", FirstOrUnknown, Some(1.0), FX);
    assert_eq!(result.state, State::NotEnoughData);
    assert_eq!(result.message_key, "payouts.balance_must_exceed");
    let drop = detect(Some(0.0501), 0.0001, bitping, "USD", None, FX).unwrap();
    assert_eq!(drop.amount, 0.05);
    assert_eq!(drop.amount_text, "0.05");
    assert!(detect(None, 0.0, bitping, "USD", None, FX).is_none());
    assert!(detect(Some(1.0), 0.0, bitping, "USD", Some(0.0), FX).is_none());
    assert!(detect(Some(1.0), 0.0, bitping, "USD", Some(2.0), FX).is_none());
    assert_eq!(
        detect(Some(150010.0), 10.0, None, "SHIB", Some(150000.0), FX)
            .unwrap()
            .amount,
        150000.0
    );
}

#[test]
fn piconero_precision_for_drop_and_recovery() {
    let pool = Some(policy(0.01, "XMR"));
    assert!(detect(Some(0.010999999999), 0.001, pool, "XMR", None, FX).is_none());
    assert_eq!(
        detect(Some(0.011), 0.001, pool, "XMR", None, FX)
            .unwrap()
            .amount,
        0.01
    );
    assert_eq!(balance_change(0.001, 0.011), 0.01);
    assert_eq!(balance_change(0.001, 0.010999999999), 0.009999999999);
    assert_eq!(balance_change(100000.01, 100000.0), -0.01);
    for (value, unit, text) in [
        (0.000613902892, "XMR", "0.00061390289"),
        (0.000000004, "BTC", "0.000000004"),
        (0.01599128, "BTC", "0.01599128"),
        (1.5, "BTC", "1.50"),
        (12.3456, "EUR", "12.35"),
        (12.3456, "", "12.35"),
    ] {
        assert_eq!(FX.format_amount(value, unit), text);
    }
}

#[test]
fn rate_uses_positive_counter_steps_and_elapsed_days() {
    let point = |day, balance, earned| Point {
        day,
        balance: Some(balance),
        earned,
    };
    let mut rows = [
        point(Some(1), 20.0, Some(30.0)),
        Point::default(),
        point(Some(5), 1.0, Some(35.0)),
        point(Some(11), 6.0, None),
    ];
    assert_eq!(daily_rate(&rows[..3]), None);
    assert_eq!(daily_rate(&rows), Some(1.0));
    rows[0].day = Some(21);
    assert_eq!(daily_rate(&rows), Some(1.0));
    rows[0].day = None;
    assert_eq!(daily_rate(&rows), Some(5.0));
    rows[0].earned = None;
    assert_eq!(daily_rate(&rows), Some(2.5));
}

#[test]
fn daily_rate_series_skips_currency_changes_and_separates_accounts() {
    use cashpilot_payouts::{SeriesPoint, daily_rate_series};

    // §7 #51: 1 USD, then 10 EUR and 11 EUR over 2 days must skip USD->EUR
    // and report 1.0 / 2.0 = 0.5/day, never (9 + 1) / 2 = 5.0/day.
    let mixed = [
        SeriesPoint {
            day: Some(1),
            source: "server".into(),
            account_id: None,
            currency: "USD".into(),
            balance: Some(1.0),
            earned: None,
        },
        SeriesPoint {
            day: Some(2),
            source: "server".into(),
            account_id: None,
            currency: "EUR".into(),
            balance: Some(10.0),
            earned: None,
        },
        SeriesPoint {
            day: Some(3),
            source: "server".into(),
            account_id: None,
            currency: "EUR".into(),
            balance: Some(11.0),
            earned: None,
        },
    ];
    assert_eq!(daily_rate_series(&mixed), Some(0.5));

    // Two accounts sharing source="server" with distinct account_ids on the same days
    // never interleave: account A holds 10 -> 11 -> 12 (+1/day) and account B holds
    // 100 -> 102 -> 104 (+2/day) => combined 3.0/day (never 100 - 10 = 90/day).
    let multi = [
        SeriesPoint {
            day: Some(1),
            source: "server".into(),
            account_id: Some("acct-a".into()),
            currency: "USD".into(),
            balance: Some(10.0),
            earned: None,
        },
        SeriesPoint {
            day: Some(1),
            source: "server".into(),
            account_id: Some("acct-b".into()),
            currency: "USD".into(),
            balance: Some(100.0),
            earned: None,
        },
        SeriesPoint {
            day: Some(2),
            source: "server".into(),
            account_id: Some("acct-a".into()),
            currency: "USD".into(),
            balance: Some(11.0),
            earned: None,
        },
        SeriesPoint {
            day: Some(2),
            source: "server".into(),
            account_id: Some("acct-b".into()),
            currency: "USD".into(),
            balance: Some(102.0),
            earned: None,
        },
        SeriesPoint {
            day: Some(3),
            source: "server".into(),
            account_id: Some("acct-a".into()),
            currency: "USD".into(),
            balance: Some(12.0),
            earned: None,
        },
        SeriesPoint {
            day: Some(3),
            source: "server".into(),
            account_id: Some("acct-b".into()),
            currency: "USD".into(),
            balance: Some(104.0),
            earned: None,
        },
    ];
    assert_eq!(daily_rate_series(&multi), Some(3.0));
}

#[test]
fn projections_use_raw_rates_for_cutoffs_and_summary_rounding() {
    let estimate = |min| {
        project(
            Some(0.0),
            Some(policy(min, "USD")),
            "USD",
            FirstOrUnknown,
            Some(1.0),
            FX,
        )
    };
    assert_eq!(estimate(365.0).days, Some(365.0));
    assert_eq!(estimate(365.01).state, State::TooFar);
    let projection = estimate(10.51);
    assert_eq!(projection.days, Some(10.5));
    assert_eq!(projection.whole_days, Some(11));
    assert_eq!(projection.rate_text.as_deref(), Some("1.0000"));
    assert_eq!(estimate(20.0).threshold_text.as_deref(), Some("20"));
    let btc = project(
        Some(0.0045),
        Some(policy(0.01048576, "BTC")),
        "BTC",
        FirstOrUnknown,
        Some(0.0002),
        FX,
    );
    assert_eq!(btc.remaining, Some(0.00598576));
    assert_eq!(btc.rate_text.as_deref(), Some("0.0002"));
    assert_eq!(btc.threshold_text.as_deref(), Some("0.01048576"));
}

#[test]
fn confirmed_native_and_priced_totals_have_different_units() {
    let paid = Payout {
        amount: 0.00012345,
        currency: "BTC",
        confirmed: true,
        fx_rate_usd: None,
    };
    let rows = [
        paid,
        Payout {
            amount: 99.0,
            confirmed: false,
            ..paid
        },
        Payout {
            amount: 10.0,
            currency: "USD",
            ..paid
        },
    ];
    let lifetime = |balance, rows: &[Payout<'_>]| {
        lifetime_earned(balance, "BTC", Cashout::default(), rows, None)
    };
    assert_eq!(lifetime(None, &[]).earned, None);
    assert_eq!(lifetime(None, &rows).earned, Some(0.00012345));
    assert_eq!(lifetime(Some(0.005), &rows).earned, Some(0.00512345));
    assert_eq!(lifetime(Some(0.005), &rows).confirmed_count, 1);
    let totals = server_totals(Some(20.0), Some(&rows));
    assert_eq!(totals.paid_out, Some(10.0));
    assert_eq!(totals.earned_all_time, Some(30.0));
    assert_eq!(totals.unpriced_payouts, 1);
    let grass = Cashout {
        currency: "USDC",
        prefer_payout_currency: true,
        ..Cashout::default()
    };
    let separate = lifetime_earned(Some(200.0), "GRASS", grass, &rows, None);
    assert_eq!(separate.earned, None);
    assert_eq!(separate.confirmed_count, 2);
    let alias = Cashout {
        currency: "P2P",
        currency_aliases: &["DVPN"],
        ..Cashout::default()
    };
    let legacy = [Payout {
        currency: "DVPN",
        amount: 5.0,
        ..paid
    }];
    assert_eq!(
        lifetime_earned(Some(10.0), "P2P", alias, &legacy, None).earned,
        Some(15.0)
    );
    assert_eq!(
        lifetime_earned(Some(10.0), "P2P", alias, &legacy, Some(18.0)).earned,
        Some(18.0)
    );
}

#[test]
fn daily_rate_series_returns_none_when_calendar_span_is_zero() {
    use cashpilot_payouts::{SeriesPoint, daily_rate_series};

    let same_day = Some(20_605);
    let pts = [
        SeriesPoint {
            day: same_day,
            source: "server".into(),
            account_id: None,
            currency: "USD".into(),
            balance: Some(1.0),
            earned: None,
        },
        SeriesPoint {
            day: same_day,
            source: "server".into(),
            account_id: None,
            currency: "BTC".into(),
            balance: Some(2.0),
            earned: None,
        },
        SeriesPoint {
            day: same_day,
            source: "server".into(),
            account_id: None,
            currency: "EUR".into(),
            balance: Some(3.0),
            earned: None,
        },
    ];
    assert_eq!(
        daily_rate_series(&pts),
        None,
        "zero calendar span must return None"
    );
}

#[test]
fn discontinued_balance_rules_table() {
    use cashpilot_payouts::{CashoutEntry, discontinued_balance, utc_day};

    let day10 = utc_day("2026-06-10").expect("valid day");
    assert_eq!(utc_day("2026-06-09"), Some(day10 - 1));
    assert_eq!(utc_day("2026-06-10 23:59:59"), Some(day10));
    assert_eq!(utc_day("2026-06-10T23:59:59Z"), Some(day10));
    assert_eq!(utc_day("2026-06-11 00:00:00"), Some(day10 + 1));
    assert_eq!(utc_day("2026-06-11T00:00:00Z"), Some(day10 + 1));
    // Timezone offsets crossing UTC midnight
    assert_eq!(utc_day("2026-06-10T23:30:00-02:00"), Some(day10 + 1));
    assert_eq!(utc_day("2026-06-11T00:30:00+02:00"), Some(day10));

    let entry = |amount: f64,
                 currency: &'static str,
                 fx_rate_usd: Option<f64>,
                 confirmed: bool,
                 paid_at: &'static str| {
        CashoutEntry {
            amount,
            currency,
            fx_rate_usd,
            confirmed,
            paid_at,
        }
    };

    struct Case<'a> {
        name: &'a str,
        balance: f64,
        currency: &'a str,
        balance_fx_rate_usd: Option<f64>,
        reading_day: i64,
        discontinued: bool,
        payouts: Vec<CashoutEntry<'a>>,
        expected: f64,
    }

    let cases = [
        Case {
            name: "day before reading is not subtracted",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(10.0, "USD", Some(1.0), true, "2026-06-09 23:59:59")],
            expected: 20.0,
        },
        Case {
            name: "same UTC day (just before midnight) is not subtracted",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(10.0, "USD", Some(1.0), true, "2026-06-10T23:59:59Z")],
            expected: 20.0,
        },
        Case {
            name: "same UTC day via positive offset is not subtracted",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(
                10.0,
                "USD",
                Some(1.0),
                true,
                "2026-06-11T00:30:00+02:00",
            )],
            expected: 20.0,
        },
        Case {
            name: "next UTC day at midnight is subtracted",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(10.0, "USD", Some(1.0), true, "2026-06-11T00:00:00Z")],
            expected: 10.0,
        },
        Case {
            name: "next UTC day via negative offset is subtracted",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(
                10.0,
                "USD",
                Some(1.0),
                true,
                "2026-06-10T23:30:00-02:00",
            )],
            expected: 10.0,
        },
        Case {
            name: "same currency needs no stored rate",
            balance: 50.0,
            currency: "MYST",
            balance_fx_rate_usd: None,
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(30.0, "myst", None, true, "2026-06-11")],
            expected: 20.0,
        },
        Case {
            name: "other currency with stored rate converts to USD balance",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: None,
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(0.0001, "BTC", Some(60_000.0), true, "2026-06-11")],
            expected: 14.0,
        },
        Case {
            name: "other currency with stored rate converts to non-USD balance",
            balance: 10.0,
            currency: "EUR",
            balance_fx_rate_usd: Some(1.10),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(5.5, "USD", Some(1.0), true, "2026-06-11")],
            expected: 5.0,
        },
        Case {
            name: "other currency without stored rate is not subtracted",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(0.0001, "BTC", None, true, "2026-06-11")],
            expected: 20.0,
        },
        Case {
            name: "other currency without balance rate is not subtracted",
            balance: 10.0,
            currency: "EUR",
            balance_fx_rate_usd: None,
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(5.5, "USD", Some(1.0), true, "2026-06-11")],
            expected: 10.0,
        },
        Case {
            name: "two confirmed cash-outs subtract cumulatively",
            balance: 25.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![
                entry(10.0, "USD", Some(1.0), true, "2026-06-11"),
                entry(7.5, "USD", Some(1.0), true, "2026-06-12"),
            ],
            expected: 7.5,
        },
        Case {
            name: "cash-out larger than balance clamps at zero",
            balance: 10.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(15.0, "USD", Some(1.0), true, "2026-06-11")],
            expected: 0.0,
        },
        Case {
            name: "unconfirmed cash-out is not subtracted",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(20.0, "USD", Some(1.0), false, "2026-06-11")],
            expected: 20.0,
        },
        Case {
            name: "live service is untouched",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: false,
            payouts: vec![entry(20.0, "USD", Some(1.0), true, "2026-06-11")],
            expected: 20.0,
        },
        Case {
            name: "several accounts or workers summed into one service balance",
            balance: 9.0 + 6.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(12.0, "USD", Some(1.0), true, "2026-06-11")],
            expected: 3.0,
        },
        Case {
            name: "NaN and infinite payout amounts and rates are ignored",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![
                entry(f64::NAN, "USD", Some(1.0), true, "2026-06-11"),
                entry(f64::INFINITY, "USD", Some(1.0), true, "2026-06-11"),
                entry(f64::NEG_INFINITY, "USD", Some(1.0), true, "2026-06-11"),
                entry(1.0, "BTC", Some(f64::NAN), true, "2026-06-11"),
                entry(1.0, "BTC", Some(f64::INFINITY), true, "2026-06-11"),
                entry(1.0, "BTC", Some(0.0), true, "2026-06-11"),
                entry(1.0, "BTC", Some(-5.0), true, "2026-06-11"),
                entry(5.0, "USD", Some(1.0), true, "2026-06-11"),
            ],
            expected: 15.0,
        },
        Case {
            name: "float sum 0.1 + 0.2 minus 0.3 snaps sub-1e-9 dust to exact 0",
            balance: 0.1 + 0.2,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(0.3, "USD", Some(1.0), true, "2026-06-11")],
            expected: 0.0,
        },
        Case {
            name: "15.30 minus 5.10 and 10.20 snaps sub-1e-9 dust to exact 0",
            balance: 15.30,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![
                entry(5.10, "USD", Some(1.0), true, "2026-06-11"),
                entry(10.20, "USD", Some(1.0), true, "2026-06-12"),
            ],
            expected: 0.0,
        },
        Case {
            name: "real leftover >= 1e-9 stays intact",
            balance: 15.0034,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(15.00, "USD", Some(1.0), true, "2026-06-11")],
            expected: 0.0034,
        },
        Case {
            name: "tiny positive balance with no subtraction stays unchanged",
            balance: 1e-10,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![],
            expected: 1e-10,
        },
        Case {
            name: "negative balance with no cash-out stays unchanged",
            balance: -2.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![],
            expected: -2.0,
        },
        Case {
            name: "negative balance with cash-out stays unchanged",
            balance: -2.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(10.0, "USD", Some(1.0), true, "2026-06-11")],
            expected: -2.0,
        },
        Case {
            name: "zero and negative payout amounts are ignored",
            balance: 20.0,
            currency: "USD",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![
                entry(0.0, "USD", Some(1.0), true, "2026-06-11"),
                entry(-5.0, "USD", Some(1.0), true, "2026-06-11"),
            ],
            expected: 20.0,
        },
        Case {
            name: "blank balance and payout currency default to USD",
            balance: 20.0,
            currency: "",
            balance_fx_rate_usd: None,
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(7.0, "", None, true, "2026-06-11")],
            expected: 13.0,
        },
        Case {
            name: "stored USD rate on non-USD balance is honored",
            balance: 10.0,
            currency: "EUR",
            balance_fx_rate_usd: Some(1.0),
            reading_day: day10,
            discontinued: true,
            payouts: vec![entry(3.0, "USD", Some(2.0), true, "2026-06-11")],
            expected: 4.0,
        },
    ];

    for case in cases {
        let got = discontinued_balance(
            case.balance,
            case.currency,
            case.balance_fx_rate_usd,
            case.reading_day,
            case.discontinued,
            &case.payouts,
        );
        if case.expected == 0.0 {
            assert_eq!(
                got, 0.0,
                "case '{}' must be exact 0.0, got {got:e}",
                case.name
            );
        } else {
            assert!(
                (got - case.expected).abs() < 1e-12,
                "case '{}' failed: got {got}, expected {}",
                case.name,
                case.expected
            );
        }
    }

    // Non-finite balances are returned unchanged.
    assert!(discontinued_balance(f64::NAN, "USD", Some(1.0), day10, true, &[]).is_nan());
    assert_eq!(
        discontinued_balance(f64::INFINITY, "USD", Some(1.0), day10, true, &[]),
        f64::INFINITY
    );
    assert_eq!(
        discontinued_balance(f64::NEG_INFINITY, "USD", Some(1.0), day10, true, &[]),
        f64::NEG_INFINITY
    );
}

#[test]
fn discontinued_balances_allocates_once_and_prefers_recorded_rate() {
    use cashpilot_payouts::{
        CashoutEntry, Holding, balance_usd_rate, discontinued_balances, utc_day,
    };

    let day10 = utc_day("2026-06-10").unwrap();
    // Recorded rate first, live rate only when no recorded rate is stored.
    assert_eq!(balance_usd_rate("PRE", Some(0.02), Some(0.01)), Some(0.02));
    assert_eq!(balance_usd_rate("PRE", None, Some(0.01)), Some(0.01));
    assert_eq!(balance_usd_rate("PRE", Some(0.0), Some(0.01)), Some(0.01));
    assert_eq!(balance_usd_rate("USD", None, None), Some(1.0));

    // $10 USD + 10 EUR (@ 1.25), single $10 USD cash-out -> $0 USD and 10 EUR.
    let holdings = [
        Holding {
            currency: "EUR",
            balance: 10.0,
            recorded_fx_rate_usd: Some(1.25),
            live_fx_rate_usd: Some(0.8),
        },
        Holding {
            currency: "USD",
            balance: 10.0,
            recorded_fx_rate_usd: Some(1.0),
            live_fx_rate_usd: Some(1.0),
        },
    ];
    let paid_10 = [CashoutEntry {
        amount: 10.0,
        currency: "USD",
        fx_rate_usd: Some(1.0),
        confirmed: true,
        paid_at: "2026-06-20 10:00:00",
    }];
    let after_10 = discontinued_balances(&holdings, day10, true, &paid_10);
    assert_eq!(after_10[0], 10.0, "EUR must stay untouched");
    assert_eq!(after_10[1], 0.0, "USD must be emptied");

    // $15 USD cash-out empties $10 USD and takes $5 / 1.25 = 4 EUR from EUR.
    let paid_15 = [CashoutEntry {
        amount: 15.0,
        currency: "USD",
        fx_rate_usd: Some(1.0),
        confirmed: true,
        paid_at: "2026-06-20 10:00:00",
    }];
    let after_15 = discontinued_balances(&holdings, day10, true, &paid_15);
    assert!((after_15[0] - 6.0).abs() < 1e-12);
    assert_eq!(after_15[1], 0.0);
}

#[test]
fn format_amount_uses_iso4217_fiat_decimals() {
    let fx = Rates {
        fiat_per_usd: &[
            ("EUR", 0.8),
            ("JPY", 150.0),
            ("KRW", 1350.0),
            ("KWD", 0.31),
            ("BHD", 0.376),
        ],
        usd_per_token: &[("BTC", 95000.0)],
    };
    for (value, unit, expected) in [
        (1500.0, "JPY", "1500"),
        (12.5, "JPY", "12.5"),
        (12.25, "JPY", "12.25"),
        (12.345, "JPY", "12.35"),
        (12.001, "JPY", "12"),
        (1000.0, "KRW", "1000"),
        (1.2, "KWD", "1.200"),
        (1.2345, "KWD", "1.235"),
        (1.2, "BHD", "1.200"),
        (1.005, "EUR", "1.01"),
        (1.125, "EUR", "1.13"),
        (2.675, "USD", "2.68"),
        (12.3456, "EUR", "12.35"),
        (12.3456, "", "12.35"),
    ] {
        assert_eq!(fx.format_amount(value, unit), expected, "{value} {unit}");
    }
}
