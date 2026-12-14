//! The five balance snapshot regressions retained by CashPilot #1326,
//! plus counter, price and overlap cases from the account mapping tests.
use cashpilot_earnings::{Day, Ledger, Reading, Scope, Selection, Stream};

fn legacy(platform: &str, source: &str) -> Stream {
    Stream::new(platform, source, None).unwrap()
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

fn counter(day: Day, balance: f64, earned: f64) -> Reading {
    Reading {
        earned: Some(earned),
        ..usd(day, balance)
    }
}

fn xmr(day: Day, balance: f64, rate: Option<f64>) -> Reading {
    Reading {
        currency: "XMR".into(),
        fx_rate_usd: rate,
        ..usd(day, balance)
    }
}

fn seed() -> Ledger {
    let mut ledger = Ledger::account_mapping();
    for day in 1..=4 {
        let value = 9.0 + day as f64;
        ledger
            .upsert(&legacy("grass", "desktop"), usd(day, value + 0.4))
            .unwrap();
        ledger
            .upsert(&legacy("grass", "server"), usd(day, value))
            .unwrap();
    }
    ledger.upsert(&legacy("grass", "old"), usd(0, 9.0)).unwrap();
    ledger
}

fn dashboard_usd(ledger: &Ledger) -> f64 {
    ["grass", "pool", "other"]
        .iter()
        .filter_map(|p| ledger.report(p, 4).latest(Some("USD")))
        .sum()
}

#[test]
fn one_current_legacy_balance_per_platform_despite_late_import() {
    let mut ledger = seed();
    ledger
        .upsert(&legacy("other", "server"), usd(4, 5.0))
        .unwrap();
    assert_eq!(dashboard_usd(&ledger), 18.0);
}

#[test]
fn currency_filter_does_not_resurrect_an_old_usd_balance() {
    let mut ledger = seed();
    let pool = legacy("pool", "server");
    ledger.upsert(&pool, usd(3, 50.0)).unwrap();
    ledger.upsert(&pool, xmr(4, 1.0, Some(200.0))).unwrap();
    assert_eq!(dashboard_usd(&ledger), 13.0);
    let report = ledger.report("pool", 4);
    assert_eq!(report.latest(Some("USD")), None);
    assert_eq!(report.latest(Some("xmr")), Some(1.0));
    assert_eq!(report.previous["XMR"], 0.0);
    assert!(report.steps.is_empty());
}

#[test]
fn breakdown_uses_one_previous_close_per_account() {
    let mut ledger = seed();
    ledger
        .upsert(&legacy("other", "server"), usd(4, 5.0))
        .unwrap();
    for (platform, current, previous) in [("grass", 13.0, 12.0), ("other", 5.0, 0.0)] {
        let report = ledger.report(platform, 4);
        assert_eq!(report.latest(None), Some(current));
        assert_eq!(report.previous["USD"], previous);
    }
}

#[test]
fn projection_uses_one_balance_per_day() {
    let report = seed().report("grass", 4);
    let balances: Vec<_> = report
        .days
        .range(1..)
        .map(|(_, d)| d.balances["USD"])
        .collect();
    assert_eq!(balances, [10.0, 11.0, 12.0, 13.0]);
    assert_eq!(report.latest(None), balances.last().copied());
    assert_eq!(report.daily_rate("USD", 1), Some(1.0));
    assert_eq!(report.daily_rate("USD", 3), None);
}

#[test]
fn legacy_balance_ties_keep_the_last_import_over_source_preference() {
    // Either order: the later import wins, even over a server counter.
    for (first, second) in [("server", "desktop"), ("desktop", "server")] {
        let mut ledger = Ledger::default();
        let (a, b) = (legacy("grass", first), legacy("grass", second));
        let first_reading = if first == "server" {
            counter(1, 10.0, 10.0)
        } else {
            usd(1, 10.0)
        };
        ledger.upsert(&a, first_reading).unwrap();
        ledger.upsert(&b, usd(1, 20.0)).unwrap();
        let report = ledger.report("grass", 1);
        assert_eq!(report.latest(None), Some(20.0));
        assert_eq!(report.days[&1].balances["USD"], 20.0);
        // A retry updates the close in place and keeps its import position.
        ledger.upsert(&a, usd(1, 11.0)).unwrap();
        assert_eq!(ledger.report("grass", 1).latest(None), Some(20.0));
    }
}

#[test]
fn mapped_legacy_streams_still_prefer_the_server() {
    let [server, desktop] = [legacy("grass", "server"), legacy("grass", "desktop")];
    let mut ledger = Ledger::default();
    ledger.upsert(&server, usd(1, 10.0)).unwrap();
    ledger.upsert(&desktop, usd(1, 20.0)).unwrap();
    let before = ledger.report("grass", 1);
    assert_eq!(before.latest(None), Some(20.0));
    assert_eq!(before.days[&1].balances["USD"], 20.0);
    let selected = Selection {
        streams: vec![server, desktop],
        scope: Scope::History,
    };
    let preview = ledger.preview(1, 86_400, &selected).unwrap();
    ledger
        .confirm(&preview, 1, 86_400, &selected, true)
        .unwrap();
    let report = ledger.report("grass", 1);
    assert_eq!(report.latest(None), Some(10.0));
    assert_eq!(report.days[&1].balances["USD"], 10.0);
}

#[test]
fn late_same_day_import_does_not_hide_server_settlement() {
    let mut ledger = Ledger::account_mapping();
    for (day, value) in [(1, 10.0), (2, 1.0), (3, 2.0)] {
        ledger
            .upsert(
                &legacy("node", "server"),
                counter(day, value, 9.0 + day as f64),
            )
            .unwrap();
        ledger
            .upsert(&legacy("node", "mac"), usd(day, value + 0.1))
            .unwrap();
    }
    // The imported row has the higher ID each day. Only the owner can
    // establish that both sources observe the same settlement counter.
    let selected = Selection {
        streams: vec![legacy("node", "server"), legacy("node", "mac")],
        scope: Scope::History,
    };
    let now = 3 * 86_400;
    assert_eq!(ledger.report("node", 3).latest(None), Some(2.1));
    let preview = ledger.preview(1, now, &selected).unwrap();
    assert_eq!(ledger.report("node", 3).latest(None), Some(2.1));
    ledger.confirm(&preview, 1, now, &selected, true).unwrap();
    let report = ledger.report("node", 3);
    assert_eq!(report.daily_rate("USD", 1), Some(1.0));
    assert_eq!(report.latest(None), Some(2.0));
    assert_eq!(report.previous["USD"], 1.0);
}

fn pair() -> [Stream; 2] {
    [
        Stream::new(
            "node",
            "server",
            Some("00000000-0000-4000-8000-000000000001"),
        )
        .unwrap(),
        Stream::new("node", "mac", Some("00000000-0000-4000-8000-000000000002")).unwrap(),
    ]
}

fn link(ledger: &mut Ledger) {
    let selected = Selection {
        streams: pair().to_vec(),
        scope: Scope::History,
    };
    let now = 5 * 86400;
    let preview = ledger.preview(1, now, &selected).unwrap();
    ledger.confirm(&preview, 1, now, &selected, true).unwrap();
    assert_eq!(preview.review().after, ledger.report("node", 5).total);
}

#[test]
fn partial_overlap_preserves_settlement_counter_for_projection_and_export() {
    let mut ledger = Ledger::default();
    let [server, mac] = pair();
    for (day, value) in [(1, 9.0), (2, 10.0), (3, 1.0), (4, 2.0)] {
        if day > 1 {
            ledger
                .upsert(&server, counter(day, value, day as f64))
                .unwrap();
        }
        if day < 4 {
            ledger
                .upsert(&mac, usd(day, if day == 1 { value } else { value + 0.1 }))
                .unwrap();
        }
    }
    link(&mut ledger);
    let report = ledger.report("node", 4);
    assert_eq!(report.total.accrued_usd, Some(3.0));
    assert_eq!(report.daily_rate("USD", 1), Some(1.0));
    assert_eq!(
        report
            .days
            .values()
            .map(|d| d.balances["USD"])
            .collect::<Vec<_>>(),
        [9.0, 10.0, 1.0, 2.0]
    );
    assert_eq!(
        report.steps.iter().map(|s| s.amount).collect::<Vec<_>>(),
        [1.0; 3]
    );
}

#[test]
fn fallback_day_advances_counter_before_settlement() {
    let mut ledger = Ledger::default();
    let [server, mac] = pair();
    ledger.upsert(&server, counter(1, 10.0, 10.0)).unwrap();
    ledger.upsert(&mac, usd(2, 11.0)).unwrap();
    ledger.upsert(&server, counter(3, 1.0, 12.0)).unwrap();
    link(&mut ledger);
    let report = ledger.report("node", 3);
    assert_eq!(report.total.accrued_usd, Some(2.0));
    assert_eq!(
        report.steps.iter().map(|s| s.amount).collect::<Vec<_>>(),
        [1.0; 2]
    );
}

#[test]
fn currency_switch_and_missing_rate_reset_priced_baseline_only() {
    for gap in [
        None,
        Some(-1.0),
        Some(0.0),
        Some(f64::NAN),
        Some(f64::INFINITY),
    ] {
        let mut ledger = Ledger::default();
        for s in pair() {
            for reading in [
                usd(1, 1.0),
                xmr(2, 2.0, Some(10.0)),
                xmr(3, 3.0, gap),
                xmr(4, 4.0, Some(12.0)),
                xmr(5, 5.0, Some(13.0)),
            ] {
                ledger.upsert(&s, reading).unwrap();
            }
        }
        link(&mut ledger);
        let report = ledger.report("node", 5);
        assert_eq!(report.latest(None), Some(5.0));
        assert_eq!(report.latest(Some("USD")), None);
        assert!(report.total.unpriced);
        assert_eq!(report.days[&4].accrued_usd, None);
        assert_eq!(report.days[&5].accrued_usd, Some(13.0));
        assert_eq!(report.total.accrued_usd, Some(13.0));
        assert_eq!(report.total.accrued_native["XMR"], 3.0);
        assert_eq!(report.steps.iter().map(|s| s.amount).sum::<f64>(), 3.0);
    }
}

#[test]
fn payout_does_not_cancel_other_accounts_gains_or_shorten_calendar_gaps() {
    let [first, second] = pair();
    let mut ledger = Ledger::default();
    for (day, a, b) in [
        (1, 10.0, 100.0),
        (2, 11.0, 101.0),
        (3, 1.0, 102.0),
        (11, 2.0, 103.0),
    ] {
        ledger.upsert(&first, usd(day, a)).unwrap();
        ledger.upsert(&second, usd(day, b)).unwrap();
    }
    let report = ledger.report("node", 11);
    assert_eq!(report.total.accrued_usd, Some(5.0));
    assert_eq!(report.days[&3].accrued_usd, Some(1.0));
    assert_eq!(report.daily_rate("USD", 1), Some(0.5));
    assert_eq!(report.steps.len(), 5);
}

#[test]
fn zero_is_a_measurement_and_multiple_units_need_an_explicit_filter() {
    let [one, two] = pair();
    let mut ledger = Ledger::default();
    assert_eq!(ledger.report("node", 1).latest(None), None);
    ledger.upsert(&one, usd(1, 0.0)).unwrap();
    assert_eq!(ledger.report("node", 1).latest(None), Some(0.0));
    assert_eq!(ledger.report("node", 1).total.accrued_usd, None);
    ledger.upsert(&one, usd(2, 0.0)).unwrap();
    ledger.upsert(&two, xmr(2, 1.0, Some(10.0))).unwrap();
    let report = ledger.report("node", 2);
    assert_eq!(report.total.accrued_usd, Some(0.0));
    assert_eq!(report.latest(None), None);
    assert_eq!(report.latest(Some("USD")), Some(0.0));
    assert_eq!(report.latest(Some("XMR")), Some(1.0));
}

fn split(ledger: &mut Ledger) {
    let [server, mac] = pair();
    ledger
        .restore_rules([
            (server, Day::MIN, "shared".into()),
            (mac.clone(), Day::MIN, "shared".into()),
            (mac, 2, "split".into()),
        ])
        .unwrap();
}

#[test]
fn late_split_uses_the_pre_boundary_winner_even_after_retention() {
    for keep_losing_row in [true, false] {
        let [server, mac] = pair();
        let mut ledger = Ledger::default();
        ledger.upsert(&server, usd(1, 10.0)).unwrap();
        if keep_losing_row {
            ledger.upsert(&mac, usd(1, 9.0)).unwrap();
        }
        ledger.upsert(&server, usd(2, 30.0)).unwrap();
        ledger.upsert(&mac, usd(3, 12.0)).unwrap();
        split(&mut ledger);
        let report = ledger.report("node", 3);
        assert_eq!(report.account_count, 2);
        assert_eq!(report.latest(None), Some(42.0));
        assert_eq!(report.previous["USD"], 20.0);
        assert_eq!(report.delta["USD"], 22.0);
        assert_eq!(report.total.accrued_usd, Some(22.0));
        assert_eq!(report.days[&3].accrued_usd, Some(2.0));
        assert_eq!(report.daily_rate("USD", 1), Some(11.0));
        assert_eq!(
            report
                .steps
                .iter()
                .map(|s| (s.since, s.day, s.amount))
                .collect::<Vec<_>>(),
            [(1, 2, 20.0), (1, 3, 2.0)]
        );
        ledger.upsert(&server, usd(3, 31.0)).unwrap();
        let later = ledger.report("node", 3);
        assert_eq!(later.days[&3].accrued_usd, Some(3.0));
        assert_eq!(later.delta["USD"], 3.0);
    }
}

#[test]
fn late_split_preserves_an_unquoted_opening_and_rejects_a_currency_switch() {
    let [server, mac] = pair();
    let mut ledger = Ledger::default();
    // A missing quote must not revive an older priced baseline.
    ledger.upsert(&server, xmr(0, 10.0, Some(1.0))).unwrap();
    ledger.upsert(&server, xmr(1, 10.0, None)).unwrap();
    ledger.upsert(&mac, xmr(1, 10.0, Some(1.0))).unwrap();
    ledger.upsert(&server, usd(2, 30.0)).unwrap();
    ledger.upsert(&mac, xmr(3, 12.0, Some(1.0))).unwrap();
    split(&mut ledger);
    let report = ledger.report("node", 3);
    assert_eq!(report.previous["USD"], 0.0);
    assert_eq!(report.delta["USD"], 0.0);
    assert_eq!(report.previous["XMR"], 10.0);
    assert_eq!(report.delta["XMR"], 2.0);
    assert_eq!(report.steps.len(), 1);
    assert_eq!(report.steps[0].closing_rate_usd, Some(1.0));
    assert_eq!(report.steps[0].usd, None);
    let selection = Selection {
        streams: vec![mac],
        scope: Scope::Future,
    };
    let preview = ledger.preview(1, 3 * 86400, &selection).unwrap();
    let review = preview.review();
    assert_eq!(review.before, review.after);
    assert!(review.before.unpriced);
    assert_eq!(review.before.accrued_usd, None);
    assert_eq!(review.before.accrued_native.len(), 1);
    assert_eq!(review.before.accrued_native["XMR"], 2.0);
}

#[test]
fn retired_daily_winner_and_an_initial_holding_do_not_inflate_the_trend() {
    let [server, mac] = pair();
    let mut ledger = Ledger::account_mapping();
    for stream in [&server, &mac] {
        ledger.upsert(stream, usd(1, 10.0)).unwrap();
        ledger.upsert(stream, usd(2, 12.0)).unwrap();
    }
    link(&mut ledger);
    ledger.retire(&server).unwrap();
    ledger
        .upsert(&legacy("node", "other"), usd(2, 90.0))
        .unwrap();
    let report = ledger.report("node", 2);
    assert_eq!(report.account_count, 2);
    assert_eq!(report.latest(None), Some(102.0));
    assert_eq!(report.previous["USD"], 10.0);
    assert_eq!(report.delta["USD"], 2.0);
    ledger.upsert(&mac, usd(3, 1.0)).unwrap();
    let settled = ledger.report("node", 3);
    assert_eq!(settled.delta["USD"], -11.0);
    assert_eq!(settled.days[&3].accrued_usd, Some(0.0));
}

#[test]
fn legacy_row_id_wins_until_an_explicit_mapping_prefers_the_server() {
    let mut ledger = Ledger::default();
    let server = legacy("node", "server");
    let mac = legacy("node", "mac");
    ledger.upsert(&server, counter(1, 8.0, 18.0)).unwrap();
    ledger.upsert(&mac, usd(1, 12.0)).unwrap();
    ledger.upsert(&server, counter(1, 10.0, 20.0)).unwrap();
    let selection = Selection {
        streams: vec![server, mac],
        scope: Scope::History,
    };
    let old = ledger.preview(1, 86400, &selection).unwrap();
    ledger.restore_rules([]).unwrap();
    assert_eq!(
        ledger.confirm(&old, 1, 86400, &selection, true),
        Err(cashpilot_earnings::Error::StalePreview)
    );
    let report = ledger.report("node", 1);
    assert_eq!(report.account_count, 1);
    assert_eq!(report.latest(None), Some(12.0));
    assert_eq!(report.days[&1].balances["USD"], 12.0);
    let preview = ledger.preview(1, 86400, &selection).unwrap();
    assert_eq!(preview.review().before.balances["USD"], 12.0);
    assert_eq!(preview.review().after.balances["USD"], 10.0);
    ledger
        .confirm(&preview, 1, 86400, &selection, true)
        .unwrap();
    assert_eq!(ledger.report("node", 1).latest(None), Some(10.0));
}

#[test]
fn points_are_not_pricing_gaps_and_zero_holdings_count_across_units() {
    let [server, mac] = pair();
    let mut ledger = Ledger::account_mapping();
    ledger.upsert(&server, usd(1, 0.0)).unwrap();
    ledger
        .upsert(
            &mac,
            Reading {
                currency: "GRASS".into(),
                ..usd(1, 10.0)
            },
        )
        .unwrap();
    let report = ledger.report("node", 1);
    assert_eq!(report.account_count, 2);
    assert_eq!(report.delta["USD"], 0.0);
    assert_eq!(report.delta["GRASS"], 0.0);
    assert!(!report.days[&1].unpriced);
    let selection = Selection {
        streams: vec![mac],
        scope: Scope::History,
    };
    let preview = ledger.preview(1, 86400, &selection).unwrap();
    assert!(!preview.review().before.unpriced);
    assert!(!preview.review().after.unpriced);
}

#[test]
fn split_freezes_the_adjusted_counter_across_a_settlement() {
    let [server, mac] = pair();
    let mut ledger = Ledger::default();
    ledger.upsert(&server, counter(0, 9.0, 99.0)).unwrap();
    // The fallback gain advances the shared counter to 100 before the split.
    ledger.upsert(&mac, usd(1, 10.0)).unwrap();
    ledger.upsert(&server, counter(2, 30.0, 120.0)).unwrap();
    ledger.upsert(&mac, counter(3, 1.0, 102.0)).unwrap();
    split(&mut ledger);
    let report = ledger.report("node", 3);
    assert_eq!(report.days[&3].accrued_usd, Some(2.0));
    assert_eq!(report.total.accrued_usd, Some(23.0));
    assert_eq!(report.previous["USD"], 20.0);
    assert_eq!(report.delta["USD"], 11.0);
}
