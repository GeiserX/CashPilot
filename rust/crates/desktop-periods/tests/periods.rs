use cashpilot_desktop_periods::{Error, Point, project};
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
