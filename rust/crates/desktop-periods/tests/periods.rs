use cashpilot_desktop_periods::{DesktopPayout, Error, Point, project, project_with_payouts};
use cashpilot_earnings::{Day, Reading, Stream};
use cashpilot_pricing::Rates;
use cashpilot_readings::{DESKTOP_SOURCE, PoolRow};

const A: Option<&str> = Some("00000000-0000-4000-8000-000000000001");
const B: Option<&str> = Some("00000000-0000-4000-8000-000000000002");

fn close(
    platform: &str,
    account: Option<&str>,
    day: Day,
    balance: f64,
    currency: &str,
) -> (Stream, Reading) {
    (
        Stream::new(platform, DESKTOP_SOURCE, account).unwrap(),
        Reading {
            day,
            balance,
            currency: currency.into(),
            earned: Some(1000.0),
            fx_rate_usd: Some(99.0),
        },
    )
}

#[test]
fn empty_history_still_has_thirty_english_utc_labels() {
    let rates = Rates::default();
    let result = project(&[], &[], 0, &rates, "").unwrap();
    assert_eq!(result.daily.len(), 30);
    assert_eq!(result.daily[0].day, "Dec 03");
    assert_eq!(result.daily[29].day, "Jan 01");
    assert!(result.daily.iter().all(|p| p.amount == 0.0));
    assert_eq!((result.today_change, result.month_change), (0.0, 0.0));
    for day in [Day::MIN, Day::MAX] {
        assert_eq!(
            project(&[], &[], day, &rates, ""),
            Err(Error::InvalidWindow)
        );
    }
}

#[test]
fn month_uses_net_balances_and_the_inclusive_seven_day_margin() {
    // Mar 02, 1970. Jan 31 is day 30, Feb 28 is day 58.
    let rows = [
        close("outside", None, 22, 1.0, "USD"),
        close("inside", None, 23, 10.0, "USD"),
        close("inside", None, 58, 14.0, "USD"),
        close("outside", None, 58, 100.0, "USD"),
        close("inside", None, 59, 20.0, "USD"),
        close("inside", None, 60, 16.0, "USD"),
    ];
    let result = project(&rows, &[], 60, &Rates::default(), "").unwrap();
    assert_eq!(result.daily[28].amount, 6.0);
    assert_eq!((result.today, result.today_change), (0.0, -100.0));
    assert_eq!((result.month, result.month_change), (2.0, -50.0));
}

#[test]
fn carries_gaps_and_clamps_each_account_before_adding_legacy_gains() {
    let rows = [
        close("one", A, -5, 10.0, "USD"),
        close("one", None, -2, 3.0, "USD"),
        close("one", B, -1, 80.0, "USD"),
        close("one", None, -1, 5.0, "USD"),
        close("one", A, 0, 13.0, "USD"),
        close("one", B, 0, 1.0, "USD"),
        close("one", None, 0, 6.0, "USD"),
        close("two", A, 0, 300.0, "USD"),
    ];
    let result = project(&rows, &[], 0, &Rates::default(), "USD").unwrap();
    assert_eq!(result.daily[28].amount, 2.0);
    assert_eq!((result.today, result.today_change), (4.0, 100.0));
    assert_eq!((result.month, result.month_change), (4.0, 0.0));
}

#[test]
fn prices_matching_endpoints_at_current_rates_and_skips_missing_quotes() {
    let mut rates = Rates::default();
    rates.fiat.insert("EUR".into(), 0.5);
    rates.crypto_usd.insert("COIN".into(), 3.0);
    let rows = [
        close("unit", None, 58, 1.0, "USD"),
        close("unit", None, 59, 100.0, "COIN"),
        close("points", None, 59, 1.0, "GRASS"),
        close("outage", None, 59, 1.0, "OTHER"),
        close("unit", None, 60, 102.0, "COIN"),
        close("points", None, 60, 100.0, "GRASS"),
        close("outage", None, 60, 100.0, "OTHER"),
    ];
    let result = project(&rows, &[], 60, &rates, "EUR").unwrap();
    assert_eq!(result.daily[28].amount, 0.0);
    assert_eq!((result.today, result.today_change), (3.0, 0.0));
    assert_eq!(result.month, 0.0);
    assert_eq!(
        project(&rows, &[], 60, &rates, "UNKNOWN").unwrap().today,
        0.0
    );
}

#[test]
fn pool_providers_keep_separate_intraday_periods_and_set_the_month_endpoint() {
    let pool = |id, platform: &str, day, hash: &str, balance, unit: &str| {
        let (stream, reading) = close(platform, A, day, balance, unit);
        PoolRow {
            id,
            stream,
            reading,
            pool_hash: hash.into(),
        }
    };
    let mut rates = Rates::default();
    rates.crypto_usd.insert("COIN".into(), 2.0);
    // Mar 01, 2024. Both providers share an account ID and a hash.
    let today = 19_783;
    let pools = [
        pool(1, "first", today - 1, "x", 10.0, "COIN"),
        pool(2, "second", today, "x", 50.0, "USD"),
        pool(3, "first", today, "x", 11.0, "COIN"),
        pool(4, "first", today, "y", 100.0, "USD"),
        pool(5, "second", today, "x", 54.0, "USD"),
        pool(6, "first", today, "y", 103.0, "USD"),
        pool(7, "first", today + 1, "y", 110.0, "USD"),
    ];
    let rows = [
        close("plain", None, today - 1, 1.0, "USD"),
        close("plain", None, today, 2.0, "USD"),
    ];
    let result = project(&rows, &pools, today, &rates, "USD").unwrap();
    assert_eq!(result.daily[28].day, "Feb 29");
    assert_eq!(
        result.daily[29],
        Point {
            day: "Mar 01".into(),
            amount: 10.0
        }
    );
    assert_eq!(result.today, 10.0);
    assert_eq!(result.month, 17.0);
}

#[test]
fn unassigned_pools_need_a_retained_baseline_for_each_window() {
    let pool = |id, platform: &str, day, balance| {
        let (stream, reading) = close(platform, None, day, balance, "USD");
        PoolRow {
            id,
            stream,
            reading,
            pool_hash: String::new(),
        }
    };
    // On Mar 02 the cutoff is Jan 24. Only "inside" has a February baseline.
    let pools = [
        pool(1, "outside", 22, 1.0),
        pool(2, "inside", 23, 2.0),
        pool(3, "outside", 58, 100.0),
        pool(4, "inside", 58, 6.0),
        pool(5, "new", 59, 10.0),
        pool(6, "new", 60, 14.0),
        pool(7, "outside", 60, 102.0),
        pool(8, "inside", 60, 10.0),
    ];
    let result = project(&[], &pools, 60, &Rates::default(), "USD").unwrap();
    // "new" has a prior close for today, but none before March.
    assert_eq!(result.today, 10.0);
    assert_eq!((result.month, result.month_change), (6.0, 50.0));
}

#[test]
fn payouts_recover_daily_and_monthly_earnings_without_double_counting() {
    // Dec 2026: Nov 30 is day 20787, Dec 10 is 20797, Dec 14 is 20801, Dec 15 is 20802.
    let nov30 = 20_787;
    let dec10 = nov30 + 10;
    let dec11 = nov30 + 11;
    let dec14 = nov30 + 14;
    let dec15 = nov30 + 15;
    let rows = [
        // Case 1: drop on payout day (19.75 -> 0.00 with 20.00 payout = 0.25 earned).
        close("manual", None, nov30, 12.25, "USD"),
        close("manual", None, dec10, 19.75, "USD"),
        close("manual", None, dec11, 0.0, "USD"),
        close("manual", None, dec15, 0.0, "USD"),
        // Case 5: 5.00 payout during 4-day gap without readings (10.0 -> 6.0 = 1.0 earned).
        close("gap", None, nov30, 10.0, "USD"),
        close("gap", None, dec10, 10.0, "USD"),
        close("gap", None, dec14, 6.0, "USD"),
        close("gap", None, dec15, 6.0, "USD"),
        // Case 6: small payout (0.30) smaller than day's 0.50 earnings (10.0 -> 10.20).
        close("small", None, nov30, 10.0, "USD"),
        close("small", None, dec14, 10.0, "USD"),
        close("small", None, dec15, 10.20, "USD"),
        // Wrong-currency payout must be ignored.
        close("wrong_ccy", None, nov30, 10.0, "USD"),
        close("wrong_ccy", None, dec14, 10.0, "USD"),
        close("wrong_ccy", None, dec15, 5.0, "USD"),
        // Multi-account: one payout allocates once to the dropping account only.
        close("multi", A, nov30, 10.0, "USD"),
        close("multi", A, dec14, 10.0, "USD"),
        close("multi", A, dec15, 0.25, "USD"),
        close("multi", B, nov30, 5.0, "USD"),
        close("multi", B, dec14, 5.0, "USD"),
        close("multi", B, dec15, 5.50, "USD"),
    ];
    let payouts = [
        DesktopPayout {
            platform: "manual",
            day: dec11,
            amount: 20.0,
            currency: "USD",
        },
        DesktopPayout {
            platform: "gap",
            day: dec12(nov30),
            amount: 5.0,
            currency: "USD",
        },
        DesktopPayout {
            platform: "small",
            day: dec15,
            amount: 0.30,
            currency: "USD",
        },
        DesktopPayout {
            platform: "wrong_ccy",
            day: dec15,
            amount: 10.0,
            currency: "EUR",
        },
        DesktopPayout {
            platform: "multi",
            day: dec15,
            amount: 10.0,
            currency: "USD",
        },
    ];
    let result =
        project_with_payouts(&rows, &[], &payouts, dec15, &Rates::default(), "USD").unwrap();
    // Gap days (dec11, dec12, dec13) must not count the gap payout early.
    let by_day = |label: &str| {
        result
            .daily
            .iter()
            .find(|p| p.day == label)
            .map(|p| p.amount)
            .unwrap()
    };
    assert!((by_day("Dec 11") - 0.25).abs() < 1e-9);
    assert!((by_day("Dec 12") - 0.0).abs() < 1e-9);
    assert!((by_day("Dec 13") - 0.0).abs() < 1e-9);
    assert!((by_day("Dec 14") - 1.0).abs() < 1e-9);
    // Today (Dec 15): small (0.20, payout not applied on rising day) + multi A (0.25) + multi B (0.50) = 0.95.
    assert!((result.today - 0.95).abs() < 1e-9, "today={}", result.today);
    // Month: manual (7.75) + gap (1.00) + small (0.20) + wrong_ccy (0.00) + multi (0.75) = 9.70.
    assert!((result.month - 9.70).abs() < 1e-9, "month={}", result.month);
}

#[test]
fn desktop_month_recovers_drop_after_rebound_and_rejects_late_or_duplicate_payouts() {
    let nov30 = 20_787;
    let dec08 = nov30 + 8;
    let dec09 = nov30 + 9;
    let dec10 = nov30 + 10;
    let dec31 = nov30 + 31;
    // Rebound case: balance drops on Dec 08 (19.75 -> 0.00 with 20.00 payout = 0.25),
    // then climbs to 15.00 by Dec 31 (above Nov 30's 12.25).
    // Month must be 7.50 + 0.25 + 15.00 = 22.75.
    let rows = [
        close("rebound", None, nov30, 12.25, "USD"),
        close("rebound", None, dec08 - 1, 19.75, "USD"),
        close("rebound", None, dec08, 0.00, "USD"),
        close("rebound", None, dec31, 15.00, "USD"),
        // Late date case: drop on Dec 08, payout typed on Dec 10 (rising 0.25 -> 0.50).
        close("late", None, nov30, 18.00, "USD"),
        close("late", None, dec08 - 1, 19.75, "USD"),
        close("late", None, dec08, 0.00, "USD"),
        close("late", None, dec09, 0.25, "USD"),
        close("late", None, dec10, 0.50, "USD"),
        close("late", None, dec31, 0.50, "USD"),
    ];
    let payouts = [
        // Two duplicate entries on rebound's drop day must only count once.
        DesktopPayout {
            platform: "rebound",
            day: dec08,
            amount: 20.0,
            currency: "USD",
        },
        DesktopPayout {
            platform: "rebound",
            day: dec08,
            amount: 20.0,
            currency: "USD",
        },
        // Late date on Dec 10 must not inflate Dec 10 or month.
        DesktopPayout {
            platform: "late",
            day: dec10,
            amount: 20.0,
            currency: "USD",
        },
    ];
    let result =
        project_with_payouts(&rows, &[], &payouts, dec31, &Rates::default(), "USD").unwrap();
    // rebound month = 22.75; late month = 1.75 + 0.00 + 0.25 + 0.25 = 2.25 -> total 25.00.
    assert!((result.month - 25.0).abs() < 1e-9, "month={}", result.month);
    let dec10_bar = result
        .daily
        .iter()
        .find(|p| p.day == "Dec 10")
        .unwrap()
        .amount;
    assert!((dec10_bar - 0.25).abs() < 1e-9, "dec10={dec10_bar}");
}

fn dec12(nov30: Day) -> Day {
    nov30 + 12
}

#[test]
fn pool_payouts_recover_earnings_without_double_counting() {
    let pool = |id, platform: &str, day, hash: &str, balance| {
        let (stream, reading) = close(platform, A, day, balance, "USD");
        PoolRow {
            id,
            stream,
            reading,
            pool_hash: hash.into(),
        }
    };
    let nov30 = 20_787;
    let dec01 = nov30 + 1;
    let dec02 = nov30 + 2;
    let pools = [
        pool(1, "ocean", nov30, "h1", 10.0),
        pool(2, "ocean", dec01, "h1", 19.75),
        pool(3, "ocean", dec02, "h1", 0.0),
    ];
    let payouts = [DesktopPayout {
        platform: "ocean",
        day: dec02,
        amount: 20.0,
        currency: "USD",
    }];
    let result =
        project_with_payouts(&[], &pools, &payouts, dec02, &Rates::default(), "USD").unwrap();
    assert!((result.today - 0.25).abs() < 1e-9, "today={}", result.today);
    assert!((result.month - 10.0).abs() < 1e-9, "month={}", result.month);
}
