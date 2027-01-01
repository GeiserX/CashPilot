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
                            gap_recorded += 1;
                        } else {
                            gap_unrecorded += 1;
                        }
                    }
                }
            }
            day += gap;
            true_earned += gap_earned;
            if gap_unrecorded > 0 || (gap_recorded > 0 && balance >= start_balance) {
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

        // If unpriced wins (strictly deeper drop, or equal drop since unpriced is "server"):
        // USD must stay 0.0 and native gain = max(0, payout_amt - drop_unpriced).
        // If priced wins (strictly deeper drop):
        // native gain = max(0, payout_amt - drop_priced) and usd_gain == native_gain * rate.
        let unpriced_wins = drop_unpriced >= drop_priced - 1e-9;
        if unpriced_wins {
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
