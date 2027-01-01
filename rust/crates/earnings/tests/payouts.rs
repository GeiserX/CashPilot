//! Unit and randomized property tests for payout-aware earnings in `cashpilot-earnings`.
use cashpilot_earnings::{
    Day, Error, Ledger, Payout, PayoutStep, Reading, Stream, allocate_payouts, parse_utc_day,
};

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
fn parse_utc_day_rejects_non_ascii_without_panicking() {
    // Non-ASCII bytes at day, seconds, and offset slice cuts must return None, never panic.
    assert_eq!(parse_utc_day("2026-12-0é"), None);
    assert_eq!(parse_utc_day("2026-12-1é"), None);
    assert_eq!(parse_utc_day("2026-12-01T00:00:0é"), None);
    assert_eq!(parse_utc_day("2026-12-01T00:00:00+1é0"), None);
    assert_eq!(parse_utc_day("2026-12-01T00:00:00+1:é0"), None);
}

#[test]
fn linked_stream_priced_fallback_allocates_payout_when_native_counter_survives() {
    // Finding #11: linked MYST stream loses priced_counter across a missing quote on day 2
    // while native_counter survives. Day 4 drops 19.75 -> 0.00 with a 20 MYST payout.
    let mut ledger = Ledger::account_mapping();
    let srv = stream(
        "myst",
        "server",
        Some("00000000-0000-4000-8000-000000000001"),
    );
    let dsk = stream(
        "myst",
        "desktop",
        Some("00000000-0000-4000-8000-000000000002"),
    );
    let myst = |day, balance, earned, fx_rate_usd| Reading {
        day,
        balance,
        currency: "MYST".into(),
        earned,
        fx_rate_usd,
    };
    ledger
        .upsert(&srv, myst(1, 20.00, Some(100.0), Some(1.0)))
        .unwrap();
    ledger.upsert(&dsk, myst(2, 20.00, None, None)).unwrap();
    ledger
        .upsert(&dsk, myst(3, 19.75, None, Some(1.0)))
        .unwrap();
    ledger
        .upsert(&srv, myst(4, 0.00, Some(100.5), Some(1.0)))
        .unwrap();
    ledger
        .restore_rules(vec![
            (srv.clone(), 1, "grp-1".into()),
            (dsk.clone(), 1, "grp-1".into()),
        ])
        .unwrap();
    ledger.add_payout("myst", payout(4, 20.0, "MYST")).unwrap();

    let report = ledger.report("myst", 4);
    let native = report.days[&4].accrued_native["MYST"];
    let usd = report.days[&4].accrued_usd.unwrap_or(0.0);
    assert!(
        (native - 0.50).abs() < 1e-9,
        "native={native}, expected 0.50"
    );
    assert!((usd - 0.25).abs() < 1e-9, "usd={usd}, expected 0.25");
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

#[test]
fn payout_typed_two_days_after_drop_does_not_overstate() {
    // 0.25/day; provider takes 20.00 off on day 8; user types arrival date day 10.
    // Day 10 rises by 0.25 (no drop), so day 10 must stay 0.25, never 20.25.
    let mut ledger = Ledger::account_mapping();
    let s = stream("hg", "server", None);
    ledger.upsert(&s, usd(7, 19.75)).unwrap();
    ledger.upsert(&s, usd(8, 0.00)).unwrap();
    ledger.upsert(&s, usd(9, 0.25)).unwrap();
    ledger.upsert(&s, usd(10, 0.50)).unwrap();
    ledger.add_payout("hg", payout(10, 20.00, "USD")).unwrap();

    let report = ledger.report("hg", 10);
    assert!((report.days[&8].accrued_usd.unwrap() - 0.0).abs() < 1e-9);
    assert!((report.days[&9].accrued_usd.unwrap() - 0.25).abs() < 1e-9);
    assert!((report.days[&10].accrued_usd.unwrap() - 0.25).abs() < 1e-9);
    assert!((report.total.accrued_usd.unwrap() - 0.50).abs() < 1e-9);
}

#[test]
fn duplicate_payout_detected_and_manual_counts_at_most_once() {
    // Both a detected payout and a manual entry on day 8 must never count twice.
    let mut ledger = Ledger::account_mapping();
    let s = stream("hg", "server", None);
    ledger.upsert(&s, usd(7, 19.75)).unwrap();
    ledger.upsert(&s, usd(8, 0.00)).unwrap();
    ledger.add_payout("hg", payout(8, 20.00, "USD")).unwrap();
    ledger.add_payout("hg", payout(8, 20.00, "USD")).unwrap();

    let report = ledger.report("hg", 8);
    assert!((report.days[&8].accrued_usd.unwrap() - 0.25).abs() < 1e-9);

    // Also guard IEEE-754 exact-zero remainder (0.1 - 0.4 + 0.3 = -5.55e-17):
    // a duplicate 0.30 payout must still be rejected.
    let mut exact = Ledger::account_mapping();
    let s2 = stream("fp", "server", None);
    exact.upsert(&s2, usd(1, 0.4)).unwrap();
    exact.upsert(&s2, usd(2, 0.1)).unwrap();
    exact.add_payout("fp", payout(2, 0.3, "USD")).unwrap();
    exact.add_payout("fp", payout(2, 0.3, "USD")).unwrap();
    let r2 = exact.report("fp", 2);
    assert_eq!(r2.days[&2].accrued_usd, Some(0.0));
}

#[test]
fn balance_that_never_drops_ignores_payout() {
    let mut ledger = Ledger::account_mapping();
    let s = stream("hg", "server", None);
    ledger.upsert(&s, usd(1, 10.00)).unwrap();
    ledger.upsert(&s, usd(2, 10.25)).unwrap();
    ledger.upsert(&s, usd(3, 10.50)).unwrap();
    ledger.add_payout("hg", payout(2, 20.00, "USD")).unwrap();

    let report = ledger.report("hg", 3);
    assert!((report.days[&2].accrued_usd.unwrap() - 0.25).abs() < 1e-9);
    assert!((report.total.accrued_usd.unwrap() - 0.50).abs() < 1e-9);
}

#[test]
fn payout_dated_day_before_drop_does_not_overstate() {
    let mut ledger = Ledger::account_mapping();
    let s = stream("hg", "server", None);
    ledger.upsert(&s, usd(6, 19.50)).unwrap();
    ledger.upsert(&s, usd(7, 19.75)).unwrap();
    ledger.upsert(&s, usd(8, 0.00)).unwrap();
    ledger.add_payout("hg", payout(7, 20.00, "USD")).unwrap();

    let report = ledger.report("hg", 8);
    assert!((report.days[&7].accrued_usd.unwrap() - 0.25).abs() < 1e-9);
    assert!((report.days[&8].accrued_usd.unwrap() - 0.0).abs() < 1e-9);
    assert!((report.total.accrued_usd.unwrap() - 0.25).abs() < 1e-9);
}

#[test]
fn two_real_payouts_in_one_gap_both_count_when_drop_exceeds_first() {
    let mut ledger = Ledger::account_mapping();
    let s = stream("hg", "server", None);
    ledger.upsert(&s, usd(1, 20.00)).unwrap();
    ledger.upsert(&s, usd(5, 1.50)).unwrap();
    ledger.add_payout("hg", payout(2, 10.00, "USD")).unwrap();
    ledger.add_payout("hg", payout(4, 10.00, "USD")).unwrap();

    let report = ledger.report("hg", 5);
    assert!((report.days[&5].accrued_usd.unwrap() - 1.50).abs() < 1e-9);

    // A third duplicate payout on the same gap is rejected once remaining delta >= 0.
    ledger.add_payout("hg", payout(4, 10.00, "USD")).unwrap();
    let after_dup = ledger.report("hg", 5);
    assert!((after_dup.days[&5].accrued_usd.unwrap() - 1.50).abs() < 1e-9);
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
        let mut all_steps_dropped_with_payouts = true;
        let mut recorded_payout_sum = 0.0;

        let mut day = 0_i64;
        for _ in 0..25 {
            let gap = 1 + rng.range(4) as i64;
            let start_balance = balance;
            let mut gap_earned = 0.0;
            let mut gap_recorded = 0usize;
            let mut gap_recorded_sum = 0.0;
            let mut gap_unrecorded = 0usize;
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
                            gap_recorded_sum += p;
                            gap_recorded += 1;
                        } else {
                            gap_unrecorded += 1;
                        }
                    }
                }
            }
            day += gap;
            true_earned += gap_earned;
            if gap_unrecorded > 0
                || (gap_recorded > 0
                    && (gap_recorded > 1 || start_balance - balance < 0.75 * gap_recorded_sum))
            {
                all_steps_dropped_with_payouts = false;
            }
            ledger.upsert(&s, usd(day, balance)).unwrap();
        }

        let got = ledger.report("prov", day).total.accrued_usd.unwrap_or(0.0);
        assert!(
            got <= true_earned + 1e-6,
            "trial {trial}: showed {got} > true_earned {true_earned}"
        );
        if all_steps_dropped_with_payouts {
            assert!(
                (got - true_earned).abs() < 1e-6,
                "trial {trial}: with all payouts recorded on dropping steps, got {got} != true_earned {true_earned}"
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

    // Part 1b: random date jitter (off by up to +-3 days) and duplicate payout rows
    // (detected + manual) must never cause total earned to exceed true earnings.
    for trial in 0..250 {
        let mut ledger = Ledger::account_mapping();
        let s = stream("jitter", "server", None);
        let mut balance = rng.cents(2000) + 5.0;
        ledger.upsert(&s, usd(0, balance)).unwrap();

        let mut true_earned = 0.0;
        let mut last_payout_day = -10_i64;
        let mut day = 0_i64;
        for _ in 0..35 {
            let gap = 1 + rng.range(3) as i64;
            for offset in 1..=gap {
                let d = day + offset;
                let earn = rng.cents(200);
                balance += earn;
                true_earned += earn;
                if d - last_payout_day >= 8 && balance >= 5.0 && rng.range(4) == 0 {
                    // Pay out more than earned so the step drops.
                    let max_c = (balance * 100.0).floor() as u64;
                    let p = (rng.cents(max_c)).max(5.0).min(balance);
                    balance = (balance - p).max(0.0);
                    last_payout_day = d;
                    // Record with date jitter in [-3, +3] and 1..=3 copies (duplicates).
                    let copies = 1 + rng.range(3);
                    for _ in 0..copies {
                        let jitter = (rng.range(7) as i64) - 3;
                        let recorded_day = (d + jitter).max(1);
                        ledger
                            .add_payout("jitter", payout(recorded_day, p, "USD"))
                            .unwrap();
                    }
                }
            }
            day += gap;
            ledger.upsert(&s, usd(day, balance)).unwrap();
        }
        let got = ledger
            .report("jitter", day + 3)
            .total
            .accrued_usd
            .unwrap_or(0.0);
        assert!(
            got <= true_earned + 1e-6,
            "jitter trial {trial}: showed {got} > true_earned {true_earned}"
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

#[test]
fn random_histories_credit_native_and_usd_to_the_same_account() {
    // Property 5: With one unpriced stream and one priced stream in the same non-USD currency,
    // a single payout must be allocated ONCE so native and USD always credit the exact same stream.
    let mut rng = Rng(0xA110_CA7E_9988_7766);
    let s_unpriced = stream(
        "coin",
        "server",
        Some("11111111-1111-4111-8111-111111111111"),
    );
    let s_priced = stream(
        "coin",
        "worker-1",
        Some("22222222-2222-4222-8222-222222222222"),
    );

    for trial in 0..200 {
        let rate = 0.5 + rng.cents(400); // 0.50 .. 4.50 USD per EUR
        let drop_unpriced = 5.0 + rng.cents(2000);
        let drop_priced = 5.0 + rng.cents(2000);
        let payout_amt = 6.0 + rng.cents(2500);

        let mut base = Ledger::account_mapping();
        let mut with_p = Ledger::account_mapping();
        for l in [&mut base, &mut with_p] {
            l.upsert(
                &s_unpriced,
                Reading {
                    day: 1,
                    balance: drop_unpriced,
                    currency: "EUR".into(),
                    earned: None,
                    fx_rate_usd: None,
                },
            )
            .unwrap();
            l.upsert(
                &s_unpriced,
                Reading {
                    day: 2,
                    balance: 0.0,
                    currency: "EUR".into(),
                    earned: None,
                    fx_rate_usd: None,
                },
            )
            .unwrap();
            l.upsert(
                &s_priced,
                Reading {
                    day: 1,
                    balance: drop_priced,
                    currency: "EUR".into(),
                    earned: None,
                    fx_rate_usd: Some(rate),
                },
            )
            .unwrap();
            l.upsert(
                &s_priced,
                Reading {
                    day: 2,
                    balance: 0.0,
                    currency: "EUR".into(),
                    earned: None,
                    fx_rate_usd: Some(rate),
                },
            )
            .unwrap();
        }
        with_p
            .add_payout("coin", payout(2, payout_amt, "EUR"))
            .unwrap();

        let r_base = base.report("coin", 5);
        let r_with = with_p.report("coin", 5);
        let native_gain = r_with
            .total
            .accrued_native
            .get("EUR")
            .copied()
            .unwrap_or(0.0)
            - r_base
                .total
                .accrued_native
                .get("EUR")
                .copied()
                .unwrap_or(0.0);
        let usd_gain =
            r_with.total.accrued_usd.unwrap_or(0.0) - r_base.total.accrued_usd.unwrap_or(0.0);

        // Under k=0.75, only streams with drop >= 0.75 * payout_amt qualify.
        // If neither qualifies, both native and USD stay 0.0.
        // If unpriced wins (deeper drop, or equal drop since unpriced is "server"):
        // USD must stay 0.0 and native gain = max(0, payout_amt - drop_unpriced).
        // If priced wins: native gain = max(0, payout_amt - drop_priced) and usd_gain == native_gain * rate.
        let unpriced_ok = drop_unpriced + 1e-9 >= 0.75 * payout_amt;
        let priced_ok = drop_priced + 1e-9 >= 0.75 * payout_amt;
        if !unpriced_ok && !priced_ok {
            assert!(
                native_gain.abs() < 1e-6 && usd_gain.abs() < 1e-6,
                "trial {trial}: neither stream met 75% drop, got native={native_gain} usd={usd_gain}"
            );
        } else if unpriced_ok && (!priced_ok || drop_unpriced >= drop_priced - 1e-9) {
            let expected_native = (payout_amt - drop_unpriced).max(0.0);
            assert!(
                (native_gain - expected_native).abs() < 1e-6,
                "trial {trial}: unpriced won, native={native_gain} expected={expected_native}"
            );
            assert!(
                usd_gain.abs() < 1e-6,
                "trial {trial}: unpriced won, USD must stay 0.0, got {usd_gain}"
            );
        } else {
            let expected_native = (payout_amt - drop_priced).max(0.0);
            assert!(
                (native_gain - expected_native).abs() < 1e-6,
                "trial {trial}: priced won, native={native_gain} expected={expected_native}"
            );
            assert!(
                (usd_gain - expected_native * rate).abs() < 1e-6,
                "trial {trial}: priced won, usd={usd_gain} expected={}",
                expected_native * rate
            );
        }
    }
}

#[test]
fn late_payout_on_small_drop_is_refused() {
    // Review Finding 1: day 6 = 20.00, day 7 = 0.00, day 9 = 1.00, day 10 = 0.98,
    // with a 20.00 payout dated day 10. Drop 0.02 < 0.75 * 20 -> refused; shown must be 1.00.
    let mut ledger = Ledger::account_mapping();
    let s = stream("hg", "server", None);
    ledger.upsert(&s, usd(6, 20.00)).unwrap();
    ledger.upsert(&s, usd(7, 0.00)).unwrap();
    ledger.upsert(&s, usd(9, 1.00)).unwrap();
    ledger.upsert(&s, usd(10, 0.98)).unwrap();
    ledger.add_payout("hg", payout(10, 20.00, "USD")).unwrap();

    let got = ledger.report("hg", 10).total.accrued_usd.unwrap_or(0.0);
    assert!(
        (got - 1.00).abs() < 1e-9,
        "late payout on 0.02 drop must be refused (expected 1.00, got {got})"
    );
}

#[test]
fn duplicate_net_of_fee_payouts_do_not_both_count() {
    // Review Finding 4: balance 20 -> 0 with two entries of 19.
    // First consumes 19 (remaining drop 1 < 0.75 * 19), second is refused -> 0.00.
    let mut ledger = Ledger::account_mapping();
    let s = stream("hg", "server", None);
    ledger.upsert(&s, usd(1, 20.00)).unwrap();
    ledger.upsert(&s, usd(2, 0.00)).unwrap();
    ledger.add_payout("hg", payout(2, 19.00, "USD")).unwrap();
    ledger.add_payout("hg", payout(2, 19.00, "USD")).unwrap();

    let got = ledger.report("hg", 2).total.accrued_usd.unwrap_or(0.0);
    assert!(
        got.abs() < 1e-9,
        "duplicate net-of-fee payouts must yield 0.00, got {got}"
    );
}

#[test]
fn three_accounts_with_gaps_allocate_payouts_without_overstating() {
    // Review Finding 5:
    // A: 10 -> 1 over days 0..=5 (drop 9); B: 20 -> 1 over days 0..=5 (drop 19);
    // C: 5 -> 4 over days 3..=4 (drop 1).
    // Payouts: 10 on day 2 (A) and 20 on day 4 (B).
    // Under k=0.75, P2=20 has only B (19 >= 15), so P2->B (+1), P1->A (+1), C=0 -> total 2.00.
    let mut ledger = Ledger::account_mapping();
    let a = stream("hg", "server", Some("00000000-0000-4000-8000-000000000001"));
    let b = stream("hg", "server", Some("00000000-0000-4000-8000-000000000002"));
    let c = stream("hg", "server", Some("00000000-0000-4000-8000-000000000003"));
    ledger.upsert(&a, usd(0, 10.0)).unwrap();
    ledger.upsert(&a, usd(5, 1.0)).unwrap();
    ledger.upsert(&b, usd(0, 20.0)).unwrap();
    ledger.upsert(&b, usd(5, 1.0)).unwrap();
    ledger.upsert(&c, usd(3, 5.0)).unwrap();
    ledger.upsert(&c, usd(4, 4.0)).unwrap();
    ledger.add_payout("hg", payout(2, 10.0, "USD")).unwrap();
    ledger.add_payout("hg", payout(4, 20.0, "USD")).unwrap();

    let got = ledger.report("hg", 5).total.accrued_usd.unwrap_or(0.0);
    assert!(
        (got - 2.0).abs() < 1e-9,
        "three accounts with gaps must total 2.00, got {got}"
    );
}

#[test]
fn monthly_export_cutoffs_do_not_count_one_payout_twice() {
    // Review Finding 6: A is 20 -> 1 on days 29..=30, B is 20 -> 0.50 on days 29..=32,
    // payout of 20 on day 30. Full-history allocation gives the payout to B (deeper drop -19.50),
    // so cutoff day 30 gets 0.00 and days 31..=32 get 0.50 (never 1.00 + 0.50 = 1.50).
    let mut ledger = Ledger::account_mapping();
    let a = stream("hg", "server", Some("00000000-0000-4000-8000-000000000001"));
    let b = stream("hg", "server", Some("00000000-0000-4000-8000-000000000002"));
    ledger.upsert(&a, usd(29, 20.0)).unwrap();
    ledger.upsert(&a, usd(30, 1.0)).unwrap();
    ledger.upsert(&b, usd(29, 20.0)).unwrap();
    ledger.upsert(&b, usd(32, 0.50)).unwrap();
    ledger.add_payout("hg", payout(30, 20.0, "USD")).unwrap();

    let m1 = ledger.report("hg", 30);
    let m1_usd: f64 = m1
        .steps
        .iter()
        .filter(|s| s.day <= 30)
        .filter_map(|s| s.usd)
        .sum();
    let m2 = ledger.report("hg", 32);
    let m2_usd: f64 = m2
        .steps
        .iter()
        .filter(|s| s.day > 30 && s.day <= 32)
        .filter_map(|s| s.usd)
        .sum();
    assert!(
        m1_usd.abs() < 1e-9,
        "first export (<=30) must be 0.00, got {m1_usd}"
    );
    assert!(
        (m2_usd - 0.50).abs() < 1e-9,
        "second export (31..=32) must be 0.50, got {m2_usd}"
    );
}

#[test]
fn late_payout_counterexamples_under_75_percent_rule() {
    // Counterexample 1 (single account, 2-3 days late):
    // Day 1: 20, Day 2: 0 (P1=20 typed day 5), Day 3: 5, Day 4: 10, Day 5: 0 (P2=10 typed day 7), Day 7: 0.
    // Drop on day 4->5 is 10 < 0.75 * 20 = 15 -> P1 refused -> shown = 10.00 (exact real earnings).
    let mut l1 = Ledger::account_mapping();
    let s1 = stream("c1", "server", None);
    for (d, b) in [(1, 20.0), (2, 0.0), (3, 5.0), (4, 10.0), (5, 0.0), (7, 0.0)] {
        l1.upsert(&s1, usd(d, b)).unwrap();
    }
    l1.add_payout("c1", payout(5, 20.0, "USD")).unwrap();
    l1.add_payout("c1", payout(7, 10.0, "USD")).unwrap();
    let got1 = l1.report("c1", 7).total.accrued_usd.unwrap_or(0.0);
    assert!(
        (got1 - 10.0).abs() < 1e-9,
        "counterexample 1 under k=0.75 must show 10.00, got {got1}"
    );

    // Counterexample 2 (two accounts, 1 day late, zero true earnings):
    // A: day 1=20, day 2=0 (P1=20 typed day 3); B: day 2=10, day 3=0 (P2=10 typed day 4).
    // Drop on B is 10 < 0.75 * 20 = 15 -> P1 refused -> shown = 0.00 (exact real earnings).
    let mut l2 = Ledger::account_mapping();
    let a = stream("c2", "server", Some("00000000-0000-4000-8000-000000000001"));
    let b = stream("c2", "server", Some("00000000-0000-4000-8000-000000000002"));
    l2.upsert(&a, usd(1, 20.0)).unwrap();
    l2.upsert(&a, usd(2, 0.0)).unwrap();
    l2.upsert(&b, usd(2, 10.0)).unwrap();
    l2.upsert(&b, usd(3, 0.0)).unwrap();
    l2.add_payout("c2", payout(3, 20.0, "USD")).unwrap();
    l2.add_payout("c2", payout(4, 10.0, "USD")).unwrap();
    let got2 = l2.report("c2", 4).total.accrued_usd.unwrap_or(0.0);
    assert!(
        got2.abs() < 1e-9,
        "counterexample 2 under k=0.75 must show 0.00, got {got2}"
    );
}

#[test]
fn two_accounts_paid_in_one_step_and_late_push_counterexamples() {
    let uuids = [
        Some("00000000-0000-4000-8000-000000000001"),
        Some("00000000-0000-4000-8000-000000000002"),
    ];

    // Counterexample A (two accounts paid in one step, exact dates, zero earned):
    // A: 29 -> 0 (payouts 12 and 17), B: 26 -> 0 (payout 26).
    // Greedy largest-first puts 26 on A (-3 left) and both 17 and 12 on B (+3.00).
    let mut la = Ledger::account_mapping();
    let sa = stream("two_accts", "server", uuids[0]);
    let sb = stream("two_accts", "server", uuids[1]);
    la.upsert(&sa, usd(1, 29.0)).unwrap();
    la.upsert(&sa, usd(2, 0.0)).unwrap();
    la.upsert(&sb, usd(1, 26.0)).unwrap();
    la.upsert(&sb, usd(2, 0.0)).unwrap();
    la.add_payout("two_accts", payout(2, 12.0, "USD")).unwrap();
    la.add_payout("two_accts", payout(2, 17.0, "USD")).unwrap();
    la.add_payout("two_accts", payout(2, 26.0, "USD")).unwrap();
    let got_a = la.report("two_accts", 2).total.accrued_usd.unwrap_or(0.0);
    assert!(
        (got_a - 3.0).abs() < 1e-9,
        "two-account exact-date counterexample should show 3.00, got {got_a}"
    );

    // Counterexample B (late payout pushes another payout onto another drop, zero earned):
    // A falls 7 on day 4; B falls 11 on day 3 and 9 on day 4.
    // Payouts: 11 dated day 4 (late), 9 dated day 4 (exact), 7 dated day 5 (late).
    // 11 takes B's -9 (+2), 9 takes A's -7 (+2), 7 unassigned -> 4.00 (> 25% of 11, <= 25% of 11+9).
    let mut lb = Ledger::account_mapping();
    let sa = stream("late_push", "server", uuids[0]);
    let sb = stream("late_push", "server", uuids[1]);
    lb.upsert(&sa, usd(3, 7.0)).unwrap();
    lb.upsert(&sa, usd(4, 0.0)).unwrap();
    lb.upsert(&sb, usd(2, 20.0)).unwrap();
    lb.upsert(&sb, usd(3, 9.0)).unwrap();
    lb.upsert(&sb, usd(4, 0.0)).unwrap();
    lb.add_payout("late_push", payout(4, 11.0, "USD")).unwrap();
    lb.add_payout("late_push", payout(4, 9.0, "USD")).unwrap();
    lb.add_payout("late_push", payout(5, 7.0, "USD")).unwrap();
    let got_b = lb.report("late_push", 5).total.accrued_usd.unwrap_or(0.0);
    assert!(
        (got_b - 4.0).abs() < 1e-9,
        "late-push counterexample should show 4.00, got {got_b}"
    );
    assert!(got_b <= 0.25 * (11.0 + 9.0) + 1e-9);
}

#[test]
fn independent_brute_force_check_exact_and_late_payouts() {
    // Independent ground-truth generator checking the real k=0.75 invariants:
    // 1) Single account with exact payout dates (both zero-income and positive-income,
    //    including up to two payouts in one step): shown <= real_earned + rounding.
    // 2) Multi-account exact dates and late dates (0..=5 days late, both zero-income and
    //    positive-income, including two payouts in one step): shown <= real_earned +
    //    0.25 * sum(payouts eligible for any covering drop >= 0.75 * payout) + rounding.
    //    Lowering the threshold to 0.50 fails this check deterministically on zero-income trials.
    // 3) >25% of a payout earned inside its own step: not counted (0.00).
    let mut rng = Rng(0xB417_F04C_E075_0001);
    let uuids = [
        Some("00000000-0000-4000-8000-000000000001"),
        Some("00000000-0000-4000-8000-000000000002"),
        Some("00000000-0000-4000-8000-000000000003"),
    ];

    // Run six regimes: zero-income (no positive earnings to mask overstatement) and
    // positive-income, across single-account exact dates, multi-account exact dates,
    // and multi-account late dates (up to 5 days late), including two payouts in one step.
    let regimes = [
        (1_usize, 0_i64, false, "single_exact_zero_income"),
        (1_usize, 0_i64, true, "single_exact_with_income"),
        (3_usize, 0_i64, false, "multi_exact_zero_income"),
        (3_usize, 0_i64, true, "multi_exact_with_income"),
        (3_usize, 5_i64, false, "multi_late_zero_income"),
        (3_usize, 5_i64, true, "multi_late_with_income"),
    ];
    for (max_accts, late_max, with_income, label) in regimes {
        for trial in 0..250 {
            let acct_count = if max_accts == 1 {
                1
            } else {
                2 + rng.range(max_accts - 1)
            };
            let mut ledger = Ledger::account_mapping();
            let mut base_ledger = Ledger::account_mapping();
            let mut recorded_readings: Vec<(Stream, Reading)> = Vec::new();
            let mut real_earned = 0.0_f64;
            let mut all_steps: Vec<(i64, i64, f64)> = Vec::new();
            let mut payouts_seen: Vec<(i64, f64)> = Vec::new();

            for &uuid in uuids.iter().take(acct_count) {
                let s = stream("bf", "server", uuid);
                let mut bal = 20.0 + rng.cents(4000);
                let mut day = 1_i64;
                let open = usd(day, bal);
                ledger.upsert(&s, open.clone()).unwrap();
                base_ledger.upsert(&s, open.clone()).unwrap();
                recorded_readings.push((s.clone(), open));

                let steps = 4 + rng.range(6);
                for _ in 0..steps {
                    let prev_day = day;
                    let prev_bal = bal;
                    let gap = 1 + rng.range(3) as i64;
                    for offset in 1..=gap {
                        let d = prev_day + offset;
                        if with_income {
                            let earn = rng.cents(200);
                            bal += earn;
                            real_earned += earn;
                        }
                        // Occasional unrecorded drop (small dip or 50-70% balance drop)
                        // to stress the 75% threshold when a late/other payout lands on it.
                        if bal > 6.0 && rng.range(8) == 0 {
                            let dip = 1.0 + rng.cents(500).min(bal - 1.0);
                            bal = (bal - dip).max(0.0);
                        }
                        // Allow up to two payouts inside the same reading step.
                        let payout_slots = if rng.range(4) == 0 { 2 } else { 1 };
                        for _ in 0..payout_slots {
                            if bal >= 5.0 && rng.range(3) == 0 {
                                let max_c = ((bal * 100.0).floor() as u64).min(2000);
                                let p = (5.0 + rng.cents(max_c.saturating_sub(500))).min(bal);
                                bal = (bal - p).max(0.0);
                                let delay = if late_max == 0 {
                                    0
                                } else {
                                    rng.range((late_max + 1) as usize) as i64
                                };
                                let rec_day = d + delay;
                                ledger.add_payout("bf", payout(rec_day, p, "USD")).unwrap();
                                payouts_seen.push((rec_day, p));
                            }
                        }
                    }
                    day = prev_day + gap;
                    let close = usd(day, bal);
                    ledger.upsert(&s, close.clone()).unwrap();
                    base_ledger.upsert(&s, close.clone()).unwrap();
                    recorded_readings.push((s.clone(), close));
                    if bal < prev_bal {
                        all_steps.push((prev_day, day, prev_bal - bal));
                    }
                }
            }

            let max_day = all_steps
                .iter()
                .map(|s| s.1)
                .chain(payouts_seen.iter().map(|p| p.0))
                .max()
                .unwrap_or(1)
                + 1;
            let base_report = base_ledger.report("bf", max_day);
            let base_earned = base_report.total.accrued_usd.unwrap_or(0.0);
            let report = ledger.report("bf", max_day);
            let shown = report.total.accrued_usd.unwrap_or(0.0);

            // Per-payout single-credit check: each payout credited over all accounts
            // must never exceed that payout, and may credit at most one step across all
            // accounts (catches bugs that credit one payout to multiple accounts).
            let total_payouts: f64 = payouts_seen.iter().map(|p| p.1).sum();
            assert!(
                shown - base_earned <= total_payouts + 1e-6,
                "{label} trial {trial}: total credited {} > sum of payouts {total_payouts}",
                shown - base_earned
            );
            for &(rec_day, amt) in &payouts_seen {
                let mut single = Ledger::account_mapping();
                for (s, r) in &recorded_readings {
                    single.upsert(s, r.clone()).unwrap();
                }
                single
                    .add_payout("bf", payout(rec_day, amt, "USD"))
                    .unwrap();
                let single_report = single.report("bf", max_day);
                let credited = single_report.total.accrued_usd.unwrap_or(0.0) - base_earned;
                assert!(
                    credited <= amt + 1e-6,
                    "{label} trial {trial}: single payout {amt} on day {rec_day} credited {credited} across all accounts"
                );
                let added_steps = single_report
                    .steps
                    .len()
                    .saturating_sub(base_report.steps.len());
                assert!(
                    added_steps <= 1,
                    "{label} trial {trial}: single payout {amt} on day {rec_day} created {added_steps} new steps across accounts"
                );
                // Also verify directly against allocate_payouts on all covering drops:
                // no single payout can be assigned across multiple steps or above `amt`.
                let p_steps: Vec<PayoutStep<'_>> = all_steps
                    .iter()
                    .enumerate()
                    .map(|(idx, &(since, end, drop))| PayoutStep {
                        since,
                        day: end,
                        currency: "USD",
                        raw_delta: -drop,
                        prefer_server: true,
                        tie_key: match idx % 3 {
                            0 => "a",
                            1 => "b",
                            _ => "c",
                        },
                    })
                    .collect();
                let assigned = allocate_payouts(&p_steps, &[payout(rec_day, amt, "USD")]);
                let assigned_sum: f64 = assigned.iter().sum();
                let assigned_count = assigned.iter().filter(|&&v| v > 0.0).count();
                assert!(
                    assigned_sum <= amt + 1e-9 && assigned_count <= 1,
                    "{label} trial {trial}: allocate_payouts assigned {assigned_sum} across {assigned_count} steps for payout {amt}"
                );
            }

            if acct_count == 1 && late_max == 0 {
                assert!(
                    shown <= real_earned + 1e-6,
                    "{label} trial {trial}: shown {shown} > real_earned {real_earned}"
                );
            } else {
                // Every payout assigned under k=0.75 requires a covering drop >= 0.75 * amt,
                // so it can add at most 0.25 * amt in excess of real earnings.
                let assigned_cap: f64 = payouts_seen
                    .iter()
                    .filter(|&&(rec_day, amt)| {
                        all_steps.iter().any(|&(since, end, drop)| {
                            since < rec_day && rec_day <= end && drop + 1e-9 >= 0.75 * amt
                        })
                    })
                    .map(|&(_, amt)| 0.25 * amt)
                    .sum();
                assert!(
                    shown <= real_earned + assigned_cap + 1e-6,
                    "{label} trial {trial}: shown {shown} > real_earned {real_earned} + cap {assigned_cap}"
                );
            }
        }
    }

    // Invariant 3 (deterministic boundary): earn 3.00 and pay out 10.00 on the same step
    // (10.00 -> 3.00, drop 7.00 < 0.75 * 10 = 7.50, i.e. 30% > 25% earned in its own step).
    {
        let mut l = Ledger::account_mapping();
        let s = stream("over25", "server", uuids[0]);
        l.upsert(&s, usd(1, 10.0)).unwrap();
        l.upsert(&s, usd(2, 3.0)).unwrap();
        l.add_payout("over25", payout(2, 10.0, "USD")).unwrap();
        let got = l.report("over25", 2).total.accrued_usd.unwrap_or(0.0);
        assert!(
            got.abs() < 1e-9,
            ">25% earned inside payout step must not be counted, got {got}"
        );
    }

    // Two sources ("server" + "desktop") with currency changes (USD <-> EUR) across both
    // tagged accounts and unscoped legacy streams: verify currency changes never absorb
    // payouts, k=0.75 bounds hold, and projection agrees with accrual.
    let reading_in = |day: Day, bal: f64, ccy: &str| Reading {
        day,
        balance: bal,
        currency: ccy.into(),
        earned: None,
        fx_rate_usd: Some(if ccy == "EUR" { 2.0 } else { 1.0 }),
    };
    for (tagged, label) in [
        (true, "two_sources_tagged_currency_changes"),
        (false, "two_sources_legacy_currency_changes"),
    ] {
        for trial in 0..200 {
            let mut ledger = Ledger::account_mapping();
            let mut base_ledger = Ledger::account_mapping();
            let sources: [Stream; 2] = if tagged {
                [
                    stream("bf2", "server", uuids[0]),
                    stream("bf2", "desktop", uuids[1]),
                ]
            } else {
                [
                    stream("bf2", "server", None),
                    stream("bf2", "desktop", None),
                ]
            };
            let mut real_earned_usd = 0.0_f64;
            let mut same_ccy_drops: Vec<(Day, Day, &'static str, f64)> = Vec::new();
            let mut payouts_seen: Vec<(Day, &'static str, f64)> = Vec::new();
            let mut max_day = 1_i64;

            for src in &sources {
                let mut ccy: &'static str = if rng.range(2) == 0 { "USD" } else { "EUR" };
                let mut bal = 20.0 + rng.cents(3000);
                let mut day = 1_i64;
                let open = reading_in(day, bal, ccy);
                ledger.upsert(src, open.clone()).unwrap();
                base_ledger.upsert(src, open).unwrap();

                let steps = 4 + rng.range(5);
                for _ in 0..steps {
                    let prev_day = day;
                    let prev_bal = bal;
                    let prev_ccy = ccy;
                    let gap = 1 + rng.range(3) as i64;
                    let switched = rng.range(5) == 0;
                    if switched {
                        ccy = if ccy == "USD" { "EUR" } else { "USD" };
                        bal = 1.0 + rng.cents(2000);
                        // Occasionally record a payout in the old currency on the switch day:
                        // the currency change must not absorb it.
                        if rng.range(2) == 0 {
                            let p = 5.0 + rng.cents(1500);
                            let p_day = prev_day + gap;
                            ledger
                                .add_payout("bf2", payout(p_day, p, prev_ccy))
                                .unwrap();
                            payouts_seen.push((p_day, prev_ccy, p));
                        }
                    } else {
                        let fx = if ccy == "EUR" { 2.0 } else { 1.0 };
                        for offset in 1..=gap {
                            let d = prev_day + offset;
                            if rng.range(2) == 0 {
                                let earn = rng.cents(150);
                                bal += earn;
                                real_earned_usd += earn * fx;
                            }
                            if bal >= 5.0 && rng.range(3) == 0 {
                                let max_c = ((bal * 100.0).floor() as u64).min(2000);
                                let p = (5.0 + rng.cents(max_c.saturating_sub(500))).min(bal);
                                bal = (bal - p).max(0.0);
                                let rec_day = d + rng.range(3) as i64;
                                ledger.add_payout("bf2", payout(rec_day, p, ccy)).unwrap();
                                payouts_seen.push((rec_day, ccy, p));
                            }
                        }
                    }
                    day = prev_day + gap;
                    max_day = max_day.max(day);
                    let close = reading_in(day, bal, ccy);
                    ledger.upsert(src, close.clone()).unwrap();
                    base_ledger.upsert(src, close).unwrap();
                    if !switched && bal < prev_bal {
                        same_ccy_drops.push((prev_day, day, ccy, prev_bal - bal));
                    }
                }
            }

            for &(p_day, _, _) in &payouts_seen {
                max_day = max_day.max(p_day);
            }
            let base_report = base_ledger.report("bf2", max_day + 1);
            let report = ledger.report("bf2", max_day + 1);
            let shown_usd = report.total.accrued_usd.unwrap_or(0.0);
            let cap_usd: f64 = payouts_seen
                .iter()
                .filter(|&&(rec_day, ccy, amt)| {
                    same_ccy_drops.iter().any(|&(since, end, sc, drop)| {
                        sc == ccy && since < rec_day && rec_day <= end && drop + 1e-9 >= 0.75 * amt
                    })
                })
                .map(|&(_, ccy, amt)| 0.25 * amt * if ccy == "EUR" { 2.0 } else { 1.0 })
                .sum();
            assert!(
                shown_usd <= real_earned_usd + cap_usd + 1e-6,
                "{label} trial {trial}: shown_usd {shown_usd} > real {real_earned_usd} + cap {cap_usd}"
            );

            // Projection and accrual must agree on payout allocation per currency.
            for ccy in ["USD", "EUR"] {
                let mut ccy_days = report
                    .days
                    .iter()
                    .filter(|(_, d)| d.balances.contains_key(ccy))
                    .map(|(&day, _)| day);
                let Some(first) = ccy_days.next() else {
                    continue;
                };
                if ccy_days.next().is_none() {
                    continue;
                }
                let Some(last) = ccy_days.next_back() else {
                    continue;
                };
                let span = last.abs_diff(first) as f64;
                let rate = report
                    .daily_rate(ccy, 1)
                    .expect("daily_rate present for >=3 days");
                let base_rate = base_report
                    .daily_rate(ccy, 1)
                    .expect("base daily_rate present for >=3 days");
                let proj_total = rate * span;
                let proj_payout_delta = (rate - base_rate) * span;
                let accrual_total: f64 = report
                    .steps
                    .iter()
                    .filter(|s| s.currency == ccy && s.since >= first)
                    .map(|s| s.amount)
                    .sum();
                let base_accrual_total: f64 = base_report
                    .steps
                    .iter()
                    .filter(|s| s.currency == ccy && s.since >= first)
                    .map(|s| s.amount)
                    .sum();
                let accrual_payout_delta = accrual_total - base_accrual_total;
                assert!(
                    (proj_payout_delta - accrual_payout_delta).abs() < 1e-6,
                    "{label} trial {trial} ({ccy}): projection payout gain {proj_payout_delta} != accrual payout gain {accrual_payout_delta}"
                );
                if tagged {
                    assert!(
                        (proj_total - accrual_total).abs() < 1e-6,
                        "{label} trial {trial} ({ccy}): tagged projection total {proj_total} != accrual total {accrual_total}"
                    );
                }
            }
        }
    }
}

#[test]
fn projection_and_accrual_share_one_payout_allocation() {
    // Minor 2: unscoped legacy streams (server: day 1 19.50 -> day 2 0.50;
    // desktop: day 1 20.00 -> day 3 0.25) with one USD 20 payout on day 2.
    // Accrual allocates the payout to desktop's deeper drop (-19.75), earning 0.25.
    // Projection must use that same allocation -> 0.25 / 2 days = 0.125/day,
    // NOT 0.25/day from a separate allocation over merged legacy balances.
    let mut ledger = Ledger::account_mapping();
    let srv = stream("probe", "server", None);
    let desk = stream("probe", "desktop", None);
    ledger.upsert(&srv, usd(1, 19.50)).unwrap();
    ledger.upsert(&srv, usd(2, 0.50)).unwrap();
    ledger.upsert(&desk, usd(1, 20.00)).unwrap();
    ledger.upsert(&desk, usd(3, 0.25)).unwrap();
    ledger.add_payout("probe", payout(2, 20.00, "USD")).unwrap();

    let report = ledger.report("probe", 3);
    let accrued = report.total.accrued_usd.unwrap_or(0.0);
    assert!(
        (accrued - 0.25).abs() < 1e-9,
        "accrued must be 0.25, got {accrued}"
    );
    let rate = report.daily_rate("USD", 1).expect("daily_rate present");
    assert!(
        (rate - 0.125).abs() < 1e-9,
        "daily_rate must be 0.125/day (0.25 over 2 days), got {rate}"
    );

    // Linked counter + fallback balance with a payout on the fallback day:
    // Day 1 (server): bal=20.0, earned=20.0
    // Day 2 (mac fallback, no counter): bal=0.25 + $20 payout -> gain 0.25, counter advances to 20.25
    // Day 3 (server): bal=1.25, earned=21.25 -> gain 1.00
    // Total accrual = 1.25; projection must also be 1.25 / 2 days = 0.625/day (never double-counted).
    let mut linked = Ledger::account_mapping();
    let s1 = stream(
        "linked",
        "server",
        Some("00000000-0000-4000-8000-000000000001"),
    );
    let s2 = stream(
        "linked",
        "mac",
        Some("00000000-0000-4000-8000-000000000002"),
    );
    linked
        .upsert(
            &s1,
            Reading {
                day: 1,
                balance: 20.0,
                currency: "USD".into(),
                earned: Some(20.0),
                fx_rate_usd: Some(1.0),
            },
        )
        .unwrap();
    linked.upsert(&s2, usd(2, 0.25)).unwrap();
    linked
        .upsert(
            &s1,
            Reading {
                day: 3,
                balance: 1.25,
                currency: "USD".into(),
                earned: Some(21.25),
                fx_rate_usd: Some(1.0),
            },
        )
        .unwrap();
    linked.add_payout("linked", payout(2, 20.0, "USD")).unwrap();
    let sel = cashpilot_earnings::Selection {
        streams: vec![s1, s2],
        scope: cashpilot_earnings::Scope::History,
    };
    let preview = linked.preview(1, 3 * 86_400, &sel).unwrap();
    linked.confirm(&preview, 1, 3 * 86_400, &sel, true).unwrap();
    let lrep = linked.report("linked", 3);
    assert!(
        (lrep.total.accrued_usd.unwrap_or(0.0) - 1.25).abs() < 1e-9,
        "linked accrued must be 1.25, got {:?}",
        lrep.total.accrued_usd
    );
    let lrate = lrep.daily_rate("USD", 1).expect("linked daily_rate");
    assert!(
        (lrate - 0.625).abs() < 1e-9,
        "linked daily_rate must be 0.625/day (1.25 over 2 days), got {lrate}"
    );
}
