//! Unit and randomized property tests for payout-aware earnings in `cashpilot-earnings`.
use cashpilot_earnings::{Day, Error, Ledger, Payout, Reading, Stream, parse_utc_day};

fn stream(platform: &str, source: &str, account: Option<&str>) -> Stream {
    Stream::new(platform, source, account).unwrap()
}

fn usd(day: Day, balance: f64) -> Reading {
    Reading {
        day,
        balance,
        currency: "USD".into(),
        earned: None,
        fx_rate_usd: None,
    }
}

fn payout(day: Day, amount: f64, currency: &str) -> Payout {
    Payout {
        day,
        amount,
        currency: currency.into(),
    }
}

#[test]
fn parse_utc_day_handles_dates_timestamps_and_timezone_offsets() {
    assert_eq!(parse_utc_day("1970-01-01"), Some(0));
    assert_eq!(parse_utc_day("2026-12-01"), Some(20_788));
    assert_eq!(parse_utc_day("2026-12-01 00:00:00"), Some(20_788));
    assert_eq!(parse_utc_day("2026-12-01T00:00:00Z"), Some(20_788));
    assert_eq!(parse_utc_day("2026-12-01T12:34:56.789Z"), Some(20_788));
    // Positive offset crossing midnight backward into November 30 UTC.
    assert_eq!(parse_utc_day("2026-12-01T00:30:00+02:00"), Some(20_787));
    assert_eq!(parse_utc_day("2026-12-01 00:30:00+01:00"), Some(20_787));
    // Negative offset crossing midnight forward into December 1 UTC.
    assert_eq!(parse_utc_day("2026-11-30T23:30:00-05:00"), Some(20_788));
    assert_eq!(parse_utc_day("2026-11-30 23:30:00-0500"), Some(20_788));
    // Invalid inputs rejected.
    assert_eq!(parse_utc_day(""), None);
    assert_eq!(parse_utc_day("2026-02-29"), None);
    assert_eq!(parse_utc_day("2026-13-01"), None);
    assert_eq!(parse_utc_day("not-a-date"), None);
}

#[test]
fn add_payout_rejects_invalid_inputs() {
    let mut ledger = Ledger::default();
    assert_eq!(
        ledger.add_payout("", payout(1, 5.0, "USD")),
        Err(Error::InvalidReading)
    );
    assert_eq!(
        ledger.add_payout("hg", payout(1, 0.0, "USD")),
        Err(Error::InvalidReading)
    );
    assert_eq!(
        ledger.add_payout("hg", payout(1, -5.0, "USD")),
        Err(Error::InvalidReading)
    );
    assert_eq!(
        ledger.add_payout("hg", payout(1, f64::NAN, "USD")),
        Err(Error::InvalidReading)
    );
    assert_eq!(
        ledger.add_payout("hg", payout(1, 5.0, "   ")),
        Err(Error::InvalidReading)
    );
}

#[test]
fn constrained_matching_prevents_overcount_across_overlapping_accounts() {
    // Account A has a 4-day gap (1, 5] dropping by 9.60 (paid 10.00 on day 4).
    // Account B has daily steps (2, 3] dropping by 9.50 (paid 10.00 on day 3) and (3, 4] +0.50.
    // Day 4 payout must match Account A (its only dropping candidate), leaving Account B for day 3.
    let mut ledger = Ledger::account_mapping();
    let acc_a = stream("hg", "server", Some("00000000-0000-4000-8000-000000000001"));
    let acc_b = stream(
        "hg",
        "desktop",
        Some("00000000-0000-4000-8000-000000000002"),
    );

    ledger.upsert(&acc_a, usd(1, 9.60)).unwrap();
    ledger.upsert(&acc_a, usd(5, 0.00)).unwrap();

    ledger.upsert(&acc_b, usd(2, 9.50)).unwrap();
    ledger.upsert(&acc_b, usd(3, 0.00)).unwrap();
    ledger.upsert(&acc_b, usd(4, 0.50)).unwrap();

    ledger.add_payout("hg", payout(3, 10.00, "USD")).unwrap();
    ledger.add_payout("hg", payout(4, 10.00, "USD")).unwrap();

    let report = ledger.report("hg", 5);
    assert!(
        (report.total.accrued_usd.unwrap() - 1.40).abs() < 1e-9,
        "expected 0.40 + 0.50 + 0.50 = 1.40, got {:?}",
        report.total.accrued_usd
    );
}

#[test]
fn floating_point_zero_net_gain_does_not_emit_spurious_step() {
    // 0.1 + 0.2 - 0.3 has IEEE-754 remainder 5.55e-17; must clamp cleanly to 0.0.
    let mut ledger = Ledger::account_mapping();
    let s = stream("hg", "server", None);
    ledger.upsert(&s, usd(1, 0.3)).unwrap();
    ledger.upsert(&s, usd(2, 0.1)).unwrap();
    ledger.add_payout("hg", payout(2, 0.2, "USD")).unwrap();

    let report = ledger.report("hg", 2);
    assert_eq!(report.days[&2].accrued_usd, Some(0.0));
    assert!(report.steps.is_empty(), "zero-earned day must emit no step");
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }

    fn cents(&mut self, max_cents: u64) -> f64 {
        ((self.next_u64() % (max_cents + 1)) as f64) / 100.0
    }
}

#[test]
fn random_sequences_never_count_a_payout_twice_or_exceed_true_earnings() {
    let mut rng = Rng(0x5eed_cafe_1234_5678);
    let uuids = [
        None,
        Some("00000000-0000-4000-8000-000000000001"),
        Some("00000000-0000-4000-8000-000000000002"),
        Some("00000000-0000-4000-8000-000000000003"),
    ];
    let sources = ["server", "desktop", "worker-a"];

    // Part 1: single-stream ground-truth check with random gaps, partial/full payouts,
    // multiple payouts per gap, and unrecorded payouts.
    for trial in 0..250 {
        let mut ledger = Ledger::account_mapping();
        let s = stream("prov", "server", None);
        let mut balance = rng.cents(2000);
        ledger.upsert(&s, usd(0, balance)).unwrap();

        let mut true_earned = 0.0;
        let mut unrecorded_count = 0usize;
        let mut recorded_payout_sum = 0.0;

        let mut day = 0_i64;
        for _ in 0..25 {
            let gap = 1 + rng.range(4) as i64;
            let mut gap_earned = 0.0;
            for offset in 1..=gap {
                let d = day + offset;
                let earn = rng.cents(300);
                balance += earn;
                gap_earned += earn;
                // 0, 1, or 2 payouts on this day.
                let num_payouts = match rng.range(6) {
                    0 => 2,
                    1 | 2 => 1,
                    _ => 0,
                };
                for _ in 0..num_payouts {
                    if balance > 0.05 {
                        let max_c = (balance * 100.0).floor() as u64;
                        let p = rng.cents(max_c).max(0.01).min(balance);
                        balance = (balance - p).max(0.0);
                        let record = rng.range(4) != 0; // 75% recorded, 25% unrecorded
                        if record {
                            ledger.add_payout("prov", payout(d, p, "USD")).unwrap();
                            recorded_payout_sum += p;
                        } else {
                            unrecorded_count += 1;
                        }
                    }
                }
            }
            day += gap;
            true_earned += gap_earned;
            ledger.upsert(&s, usd(day, balance)).unwrap();
        }

        let got = ledger.report("prov", day).total.accrued_usd.unwrap_or(0.0);
        assert!(
            got <= true_earned + 1e-6,
            "trial {trial}: showed {got} > true_earned {true_earned}"
        );
        if unrecorded_count == 0 {
            assert!(
                (got - true_earned).abs() < 1e-6,
                "trial {trial}: with all payouts recorded, got {got} != true_earned {true_earned}"
            );
        }
        // Check that without payouts, adding recorded payouts never increases total by more than recorded_payout_sum.
        let mut base = Ledger::account_mapping();
        for r in ledger.raw(&s) {
            base.upsert(&s, r.clone()).unwrap();
        }
        let base_got = base.report("prov", day).total.accrued_usd.unwrap_or(0.0);
        assert!(
            got >= base_got - 1e-9,
            "trial {trial}: payouts reduced earned ({got} < {base_got})"
        );
        assert!(
            got - base_got <= recorded_payout_sum + 1e-6,
            "trial {trial}: payout gain {} exceeded payout sum {recorded_payout_sum}",
            got - base_got
        );
    }

    // Part 2: multi-stream, multi-currency arbitrary random sequences — no payout is EVER counted twice.
    let currencies = ["USD", "EUR", "MYST"];
    for trial in 0..250 {
        let mut base = Ledger::account_mapping();
        let mut with_payouts = Ledger::account_mapping();
        let stream_count = 1 + rng.range(4);
        let mut chosen = Vec::new();
        for i in 0..stream_count {
            let s = stream("multi", sources[i % sources.len()], uuids[i % uuids.len()]);
            chosen.push(s);
        }
        for s in &chosen {
            let ccy = currencies[rng.range(currencies.len())];
            let mut d = 0_i64;
            for _ in 0..10 {
                d += 1 + rng.range(3) as i64;
                let r = Reading {
                    day: d,
                    balance: rng.cents(5000),
                    currency: ccy.into(),
                    earned: None,
                    fx_rate_usd: Some(1.0),
                };
                base.upsert(s, r.clone()).unwrap();
                with_payouts.upsert(s, r).unwrap();
            }
        }

        let mut sum_by_ccy = std::collections::BTreeMap::<&str, f64>::new();
        let payout_count = 1 + rng.range(12);
        for _ in 0..payout_count {
            let d = 1 + rng.range(30) as i64;
            let amt = rng.cents(2500).max(0.01);
            let ccy = currencies[rng.range(currencies.len())];
            let before_native = with_payouts
                .report("multi", 40)
                .total
                .accrued_native
                .get(ccy)
                .copied()
                .unwrap_or(0.0);
            with_payouts
                .add_payout("multi", payout(d, amt, ccy))
                .unwrap();
            let after_native = with_payouts
                .report("multi", 40)
                .total
                .accrued_native
                .get(ccy)
                .copied()
                .unwrap_or(0.0);
            // Adding one payout of `amt` in `ccy` can increase earned in `ccy` by at most `amt`.
            assert!(
                after_native - before_native <= amt + 1e-6,
                "trial {trial}: single payout {amt} {ccy} increased earned by {}",
                after_native - before_native
            );
            *sum_by_ccy.entry(ccy).or_default() += amt;
        }

        let base_report = base.report("multi", 40);
        let full_report = with_payouts.report("multi", 40);
        for ccy in currencies {
            let base_amt = base_report
                .total
                .accrued_native
                .get(ccy)
                .copied()
                .unwrap_or(0.0);
            let full_amt = full_report
                .total
                .accrued_native
                .get(ccy)
                .copied()
                .unwrap_or(0.0);
            let paid = sum_by_ccy.get(ccy).copied().unwrap_or(0.0);
            assert!(
                full_amt - base_amt <= paid + 1e-6,
                "trial {trial}: total payout lift {} exceeded sum {paid} for {ccy}",
                full_amt - base_amt
            );
        }
    }
}
