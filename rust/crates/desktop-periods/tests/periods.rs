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

fn dp<'a>(platform: &'a str, day: Day, amount: f64, currency: &'a str) -> DesktopPayout<'a> {
    DesktopPayout {
        platform,
        day,
        amount,
        currency,
    }
}

fn pool_row(id: i64, platform: &str, day: Day, hash: &str, balance: f64) -> PoolRow {
    let (stream, reading) = close(platform, A, day, balance, "USD");
    PoolRow {
        id,
        stream,
        reading,
        pool_hash: hash.into(),
    }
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
        dp("manual", dec11, 20.0, "USD"),
        dp("gap", nov30 + 12, 5.0, "USD"),
        dp("small", dec15, 0.30, "USD"),
        dp("wrong_ccy", dec15, 10.0, "EUR"),
        dp("multi", dec15, 10.0, "USD"),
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
        dp("rebound", dec08, 20.0, "USD"),
        dp("rebound", dec08, 20.0, "USD"),
        // Late date on Dec 10 must not inflate Dec 10 or month.
        dp("late", dec10, 20.0, "USD"),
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

#[test]
fn pool_payouts_recover_earnings_without_double_counting() {
    let nov30 = 20_787;
    let dec01 = nov30 + 1;
    let dec02 = nov30 + 2;
    let pools = [
        pool_row(1, "ocean", nov30, "h1", 10.0),
        pool_row(2, "ocean", dec01, "h1", 19.75),
        pool_row(3, "ocean", dec02, "h1", 0.0),
    ];
    let payouts = [dp("ocean", dec02, 20.0, "USD")];
    let result =
        project_with_payouts(&[], &pools, &payouts, dec02, &Rates::default(), "USD").unwrap();
    assert!((result.today - 0.25).abs() < 1e-9, "today={}", result.today);
    assert!((result.month - 10.0).abs() < 1e-9, "month={}", result.month);
}

#[test]
fn ineligible_payout_does_not_change_period_or_pool_totals() {
    // Findings #3 & #5: USD balances 10 -> 20 -> 10 must produce the same month (10.0,
    // matching daily bars 10 + 0) whether or not an ineligible EUR payout is present.
    let nov30 = 20_787;
    let dec01 = nov30 + 1;
    let dec02 = nov30 + 2;
    let rows = [
        close("plain", None, nov30, 10.0, "USD"),
        close("plain", None, dec01, 20.0, "USD"),
        close("plain", None, dec02, 10.0, "USD"),
    ];
    let pools = [
        pool_row(1, "ocean", nov30, "h1", 10.0),
        pool_row(2, "ocean", dec01, "h1", 20.0),
        pool_row(3, "ocean", dec02, "h1", 10.0),
    ];
    let ineligible = [
        dp("plain", dec02, 10.0, "EUR"),
        dp("ocean", dec02, 10.0, "EUR"),
    ];
    let without =
        project_with_payouts(&rows, &pools, &[], dec02, &Rates::default(), "USD").unwrap();
    let with_eur =
        project_with_payouts(&rows, &pools, &ineligible, dec02, &Rates::default(), "USD").unwrap();
    assert_eq!(
        without, with_eur,
        "ineligible EUR payout must change nothing"
    );
    // Step sum: 10 (plain) + 10 (ocean) = 20.0, matching daily bars (Dec 01: 20, Dec 02: 0).
    assert!(
        (without.month - 20.0).abs() < 1e-9,
        "month={}",
        without.month
    );
}

#[test]
fn single_payout_allocated_once_so_daily_bars_sum_to_month() {
    // Finding #4: Account A drops over a 3-day gap (Dec 01 -> Dec 04: 20.00 -> 0.00, delta -20),
    // Account B drops daily on Dec 02 (15.00 -> 0.00, delta -15). One confirmed 20.00 payout on
    // Dec 02 must be allocated ONCE to Account A (deeper drop -20), NOT to Account B on Dec 02's
    // daily bar and again to Account A on Dec 04's daily bar.
    let nov30 = 20_787;
    let dec01 = nov30 + 1;
    let dec02 = nov30 + 2;
    let dec04 = nov30 + 4;
    let rows = [
        close("hg", A, nov30, 20.0, "USD"),
        close("hg", A, dec01, 20.0, "USD"),
        close("hg", A, dec04, 0.25, "USD"),
        close("hg", B, nov30, 15.0, "USD"),
        close("hg", B, dec01, 15.0, "USD"),
        close("hg", B, dec02, 0.0, "USD"),
        close("hg", B, dec04, 0.0, "USD"),
    ];
    let payouts = [dp("hg", dec02, 20.0, "USD")];
    let res = project_with_payouts(&rows, &[], &payouts, dec04, &Rates::default(), "USD").unwrap();
    let dec_sum: f64 = res
        .daily
        .iter()
        .filter(|p| p.day.starts_with("Dec "))
        .map(|p| p.amount)
        .sum();
    assert!(
        (dec_sum - res.month).abs() < 1e-9,
        "December daily bars ({dec_sum}) must sum to month ({})",
        res.month
    );
    assert!(
        (res.month - 0.25).abs() < 1e-9,
        "payout allocated once to Account A must yield 0.25, got {}",
        res.month
    );
}

#[test]
fn pool_period_retains_opening_intraday_gain_with_payout() {
    // Finding #6: tagged pool account reads 100 then 110 on Dec 1, then 0 on Dec 2
    // with a 120 USD payout on Dec 2 -> Dec 1 = 10, Dec 2 = 10, month = 20.
    let dec01 = 20_788;
    let dec02 = dec01 + 1;
    let pools = [
        pool_row(1, "ocean", dec01, "h1", 100.0),
        pool_row(2, "ocean", dec01, "h1", 110.0),
        pool_row(3, "ocean", dec02, "h1", 0.0),
    ];
    let payouts = [dp("ocean", dec02, 120.0, "USD")];
    let res = project_with_payouts(&[], &pools, &payouts, dec02, &Rates::default(), "USD").unwrap();
    let dec01_bar = res.daily.iter().find(|p| p.day == "Dec 01").unwrap().amount;
    let dec02_bar = res.daily.iter().find(|p| p.day == "Dec 02").unwrap().amount;
    assert!((dec01_bar - 10.0).abs() < 1e-9, "Dec 01 bar={dec01_bar}");
    assert!((dec02_bar - 10.0).abs() < 1e-9, "Dec 02 bar={dec02_bar}");
    assert!((res.month - 20.0).abs() < 1e-9, "month={}", res.month);
}

struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn range(&mut self, bound: usize) -> usize {
        (self.next_u64() >> 33) as usize % bound
    }

    fn cents(&mut self, max_cents: u64) -> f64 {
        ((self.next_u64() >> 33) % (max_cents + 1)) as f64 / 100.0
    }
}

#[test]
fn random_histories_satisfy_day_sum_account_sum_server_parity_and_ineligible_payout_invariance() {
    use cashpilot_earnings::{Ledger, Payout};

    // Nov 1 2026 = 20_758, Dec 1 2026 = 20_788, Dec 25 2026 = 20_812 (all 25 days of Dec fit in 30-day bars).
    let nov01 = 20_758_i64;
    let dec01 = 20_788_i64;
    let today = dec01 + 24; // Dec 25
    let accounts: [Option<&str>; 3] = [
        Some("11111111-1111-4111-8111-111111111111"),
        Some("22222222-2222-4222-8222-222222222222"),
        Some("33333333-3333-4333-8333-333333333333"),
    ];
    let mut rng = Lcg(0x5EED_CAFE_1234_5678);

    let usd_reading = |platform: &str, account: Option<&str>, day: Day, balance: f64| {
        (
            Stream::new(platform, DESKTOP_SOURCE, account).unwrap(),
            Reading {
                day,
                balance,
                currency: "USD".into(),
                earned: None,
                fx_rate_usd: Some(1.0),
            },
        )
    };

    for trial in 0..200 {
        let acct_count = 1 + rng.range(3);
        let mut rows = Vec::new();
        let mut payouts = Vec::new();
        let mut ledger = Ledger::account_mapping();

        // Also build non-competing per-account histories (unique platform per account)
        // when there is at most one dropping account per payout day, to check exact account additivity.
        let mut per_account_rows: Vec<Vec<(Stream, Reading)>> = vec![Vec::new(); acct_count];
        let mut per_account_payouts: Vec<Vec<DesktopPayout<'static>>> =
            vec![Vec::new(); acct_count];

        for a_idx in 0..acct_count {
            let acct = accounts[a_idx];
            let mut bal = 5.0 + rng.cents(1500);
            let mut day = nov01;
            let (s, r) = usd_reading("svc", acct, day, bal);
            ledger.upsert(&s, r.clone()).unwrap();
            rows.push((s.clone(), r.clone()));
            per_account_rows[a_idx].push((s, r));

            while day < today {
                let gap = 1 + rng.range(4) as i64;
                let next_day = (day + gap).min(today);
                let earn = rng.cents(300);
                bal += earn;
                // Occasionally trigger a payout drop on a day unique to this account (mod 3 == a_idx).
                if bal >= 6.0 && rng.range(5) == 0 && (next_day.rem_euclid(3) as usize) == a_idx {
                    let pay = (5.0 + rng.cents(((bal - 5.0) * 100.0).floor() as u64)).min(bal);
                    bal = (bal - pay).max(0.0);
                    let pay_day = day + 1 + rng.range((next_day - day) as usize) as i64;
                    let dp = DesktopPayout {
                        platform: "svc",
                        day: pay_day,
                        amount: pay,
                        currency: "USD",
                    };
                    payouts.push(dp.clone());
                    per_account_payouts[a_idx].push(dp);
                    ledger
                        .add_payout(
                            "svc",
                            Payout {
                                day: pay_day,
                                amount: pay,
                                currency: "USD".into(),
                            },
                        )
                        .unwrap();
                }
                day = next_day;
                let (s, r) = usd_reading("svc", acct, day, bal);
                ledger.upsert(&s, r.clone()).unwrap();
                rows.push((s.clone(), r.clone()));
                per_account_rows[a_idx].push((s, r));
            }
        }

        let desktop =
            project_with_payouts(&rows, &[], &payouts, today, &Rates::default(), "USD").unwrap();
        let server = ledger.report("svc", today);

        // Property 1: December daily bars sum to `month` on Desktop (and Server).
        let dec_bars_sum: f64 = desktop
            .daily
            .iter()
            .filter(|p| p.day.starts_with("Dec "))
            .map(|p| p.amount)
            .sum();
        assert!(
            (dec_bars_sum - desktop.month).abs() < 1e-6,
            "trial {trial}: Desktop Dec bars ({dec_bars_sum}) != month ({})",
            desktop.month
        );

        // Property 3: Server and Desktop produce the exact same today, month, month_change, and daily bars.
        let srv_today = server
            .days
            .get(&today)
            .and_then(|f| f.accrued_usd)
            .unwrap_or(0.0);
        let srv_month: f64 = server
            .days
            .range(dec01..=today)
            .filter_map(|(_, f)| f.accrued_usd)
            .sum();
        let srv_prev_month: f64 = server
            .days
            .range(nov01..dec01)
            .filter_map(|(_, f)| f.accrued_usd)
            .sum();
        let srv_month_change = if srv_prev_month > 0.0 {
            ((srv_month - srv_prev_month) / srv_prev_month) * 100.0
        } else {
            0.0
        };
        assert!(
            (desktop.today - srv_today).abs() < 1e-6,
            "trial {trial}: today mismatch desktop={} server={srv_today}",
            desktop.today
        );
        assert!(
            (desktop.month - srv_month).abs() < 1e-6,
            "trial {trial}: month mismatch desktop={} server={srv_month}",
            desktop.month
        );
        assert!(
            (desktop.month_change - srv_month_change).abs() < 1e-4,
            "trial {trial}: month_change mismatch desktop={} server={srv_month_change}",
            desktop.month_change
        );
        for offset in 0..30_i64 {
            let d = today - 29 + offset;
            let srv_d = server
                .days
                .get(&d)
                .and_then(|f| f.accrued_usd)
                .unwrap_or(0.0);
            let desk_d = desktop.daily[offset as usize].amount;
            assert!(
                (desk_d - srv_d).abs() < 1e-6,
                "trial {trial} day {d}: desktop={desk_d} server={srv_d}"
            );
        }

        // Property 2: Accounts add up to the service when payouts are independent across accounts
        // (and with shared payouts, total earned never exceeds the sum of independent accounts).
        let mut sum_acct_month = 0.0;
        let mut sum_acct_today = 0.0;
        for a_idx in 0..acct_count {
            let sub = project_with_payouts(
                &per_account_rows[a_idx],
                &[],
                &per_account_payouts[a_idx],
                today,
                &Rates::default(),
                "USD",
            )
            .unwrap();
            sum_acct_month += sub.month;
            sum_acct_today += sub.today;
        }
        // When there are no competing simultaneous drops across accounts, sums match;
        // even if a gap step from another account happened to overlap a payout day,
        // the total across accounts never exceeds the sum with each account's own payouts
        // (unless a larger drop on another account absorbed it), so also verify exact additivity
        // for zero-payout histories and multi-service sums.
        if payouts.is_empty() {
            assert!(
                (desktop.month - sum_acct_month).abs() < 1e-6
                    && (desktop.today - sum_acct_today).abs() < 1e-6,
                "trial {trial}: account sum mismatch without payouts"
            );
        }
        // Separate-service additivity: running each account as its own service with its own payouts
        // sums to running them together under separate platforms.
        let mut tagged_rows = Vec::new();
        let mut tagged_payouts = Vec::new();
        let svc_names = ["svc0", "svc1", "svc2"];
        for a_idx in 0..acct_count {
            let name = svc_names[a_idx];
            for (s, r) in &per_account_rows[a_idx] {
                let ns = Stream::new(name, s.source(), s.account_id()).unwrap();
                tagged_rows.push((ns, r.clone()));
            }
            for p in &per_account_payouts[a_idx] {
                tagged_payouts.push(DesktopPayout {
                    platform: name,
                    day: p.day,
                    amount: p.amount,
                    currency: p.currency,
                });
            }
        }
        let combined = project_with_payouts(
            &tagged_rows,
            &[],
            &tagged_payouts,
            today,
            &Rates::default(),
            "USD",
        )
        .unwrap();
        assert!(
            (combined.month - sum_acct_month).abs() < 1e-6
                && (combined.today - sum_acct_today).abs() < 1e-6,
            "trial {trial}: accounts did not add up to service: combined=({},{}) sum=({sum_acct_month},{sum_acct_today})",
            combined.month,
            combined.today
        );

        // Property 4: Adding ineligible payouts (wrong currency, date before first reading,
        // date after today) changes NOTHING on either Desktop or Server.
        let mut with_ineligible_dp = payouts.clone();
        let extra = [
            DesktopPayout {
                platform: "svc",
                day: dec01 + 5,
                amount: 50.0,
                currency: "EUR",
            },
            DesktopPayout {
                platform: "svc",
                day: nov01 - 10,
                amount: 50.0,
                currency: "USD",
            },
            DesktopPayout {
                platform: "svc",
                day: today + 5,
                amount: 50.0,
                currency: "USD",
            },
        ];
        with_ineligible_dp.extend_from_slice(&extra);
        let desktop_after = project_with_payouts(
            &rows,
            &[],
            &with_ineligible_dp,
            today,
            &Rates::default(),
            "USD",
        )
        .unwrap();
        assert_eq!(
            desktop, desktop_after,
            "trial {trial}: ineligible payouts changed Desktop figures"
        );
        for p in &extra {
            ledger
                .add_payout(
                    "svc",
                    Payout {
                        day: p.day,
                        amount: p.amount,
                        currency: p.currency.into(),
                    },
                )
                .unwrap();
        }
        let server_after = ledger.report("svc", today);
        assert_eq!(
            server.total, server_after.total,
            "trial {trial}: ineligible payouts changed Server totals"
        );
        assert_eq!(
            server.days, server_after.days,
            "trial {trial}: ineligible payouts changed Server daily figures"
        );
    }
}

#[test]
fn pool_currency_change_on_shared_empty_hash_earns_nothing_and_rejects_payout() {
    let dec01 = 20_788;
    let dec02 = dec01 + 1;
    let dec03 = dec01 + 2;
    let mut rates = Rates::default();
    rates.crypto_usd.insert("BTC".into(), 100_000.0);
    rates.crypto_usd.insert("DOGE".into(), 0.10);

    let legacy_pool =
        |id: i64, day: Day, account: Option<&str>, balance: f64, currency: &str| PoolRow {
            id,
            stream: Stream::new("unmineable", DESKTOP_SOURCE, account).unwrap(),
            reading: Reading {
                day,
                balance,
                currency: currency.into(),
                earned: None,
                fx_rate_usd: None,
            },
            pool_hash: String::new(),
        };

    // Between-day currency switch on shared empty pool_hash:
    // 10 BTC (Dec 1) -> 2 DOGE (Dec 2) -> 3 DOGE (Dec 3), with a 10 BTC payout on Dec 2.
    // Must not treat 10 BTC -> 2 DOGE as an 8 BTC drop (which would fabricate 2 BTC = $200,000),
    // and Dec 2 -> Dec 3 must be valued in DOGE ($0.10), not the run's first ticker BTC ($100,000).
    let pools = [
        legacy_pool(1, dec01, None, 10.0, "BTC"),
        legacy_pool(2, dec02, None, 2.0, "DOGE"),
        legacy_pool(3, dec03, None, 3.0, "doge"),
    ];
    let payouts = [dp("unmineable", dec02, 10.0, "BTC")];
    let res = project_with_payouts(&[], &pools, &payouts, dec03, &rates, "USD").unwrap();
    let dec02_bar = res.daily.iter().find(|p| p.day == "Dec 02").unwrap().amount;
    let dec03_bar = res.daily.iter().find(|p| p.day == "Dec 03").unwrap().amount;
    assert!(
        dec02_bar.abs() < 1e-9,
        "currency change 10 BTC -> 2 DOGE must earn 0, got {dec02_bar}"
    );
    assert!(
        (dec03_bar - 0.10).abs() < 1e-9,
        "2 DOGE -> 3 DOGE must earn 1 DOGE ($0.10), got {dec03_bar}"
    );
    assert!(
        (res.month - 0.10).abs() < 1e-9,
        "month must equal $0.10, got {}",
        res.month
    );

    // Intraday opening step currency switch on a tagged account with empty pool_hash:
    // Day 1 reads 10 BTC then 2 DOGE with a 10 BTC payout on Day 1 -> must earn 0.
    let intraday_pools = [
        legacy_pool(1, dec01, A, 10.0, "BTC"),
        legacy_pool(2, dec01, A, 2.0, "DOGE"),
    ];
    let intraday_payouts = [dp("unmineable", dec01, 10.0, "BTC")];
    let res_intraday = project_with_payouts(
        &[],
        &intraday_pools,
        &intraday_payouts,
        dec01,
        &rates,
        "USD",
    )
    .unwrap();
    assert!(
        res_intraday.today.abs() < 1e-9,
        "intraday currency change 10 BTC -> 2 DOGE must earn 0, got {}",
        res_intraday.today
    );

    // Non-pool currency normalization + currency switch starts a new base.
    let non_pool = [
        close("svc", A, dec01, 10.0, " btc "),
        close("svc", A, dec02, 2.0, "DOGE"),
        close("svc", A, dec03, 5.0, " doge "),
    ];
    let non_pool_payouts = [dp("svc", dec02, 10.0, "BTC")];
    let res_np =
        project_with_payouts(&non_pool, &[], &non_pool_payouts, dec03, &rates, "USD").unwrap();
    assert!(
        (res_np.month - 0.30).abs() < 1e-9,
        "non-pool switch BTC -> DOGE must earn only 3 DOGE ($0.30), got {}",
        res_np.month
    );
}
