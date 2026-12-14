use std::collections::BTreeMap;

use cashpilot_dashboard::{NativeRow, Status, Valuation};
use cashpilot_earnings::{Amounts, Ledger, Reading, Report, Stream};
use cashpilot_pricing::{Host, Rates};

const NOW: i64 = 100_000;

fn report(rows: &[(&str, f64)]) -> Report {
    let mut report = Report::default();
    for &(unit, value) in rows {
        report.total.balances.insert(unit.into(), value);
    }
    report
}

fn desktop(display: &str) -> Host<'_> {
    Host::Desktop {
        display,
        updated: Some(NOW),
    }
}

fn server(recorded_usd: &BTreeMap<String, Amounts>) -> Host<'_> {
    Host::Server {
        fiat_updated: Some(NOW),
        crypto_updated: Some(NOW),
        recorded_usd,
    }
}

// Desktop 26eaf87a, earnings_total_known_test.go:82-211.
// CashPilot c3c833f4, tests/test_beads_batch_19.py:58-78.
#[test]
fn distinguish_an_empty_install_an_outage_and_a_measured_zero() {
    let mut rates = Rates::default();
    rates.fiat.insert("EUR".into(), 0.9);
    let empty = Report::default();
    let money = report(&[("USD", 250.0)]);
    let zero = report(&[("USD", 0.0)]);
    let missing = report(&[("NOS", 5.0)]);
    let recorded = BTreeMap::new();
    let web = server(&recorded);
    let usd = desktop("USD");
    let vacant = BTreeMap::from([("a", &empty)]);
    assert_eq!(
        rates.summary(&vacant, web, NOW).valuation(),
        Valuation::NoReadings
    );
    assert_eq!(
        rates.summary(&vacant, usd, NOW).valuation(),
        Valuation::Priced(0.0)
    );

    let reports = BTreeMap::from([("a", &money)]);
    let outage = rates.summary(&reports, desktop("JPY"), NOW);
    assert_eq!(outage.valuation(), Valuation::Unpriced);
    assert_eq!(outage.total_known, Some(false));
    assert_eq!(outage.total, None);
    assert!(outage.rates_stale);
    assert_eq!(outage.currency(), "JPY");
    assert_eq!(money.latest(None), Some(250.0));
    assert_eq!(
        rates.summary(&reports, desktop("EUR"), NOW).valuation(),
        Valuation::Priced(225.0)
    );

    for host in [usd, web] {
        let sum = |r| rates.summary(&r, host, NOW);
        assert_eq!(
            sum([("a", &zero)].into()).valuation(),
            Valuation::Priced(0.0)
        );
        assert_eq!(
            sum([("b", &missing)].into()).valuation(),
            Valuation::Unpriced
        );
        for (known, value) in [(&money, 250.0), (&zero, 0.0)] {
            let partial = sum([("a", known), ("b", &missing)].into());
            assert_eq!(partial.valuation(), Valuation::Partial(value));
            assert_eq!(partial.total_known, Some(true));
            assert_eq!(partial.unpriced_platforms, ["b"]);
            assert_eq!(partial.rates_stale, matches!(host, Host::Desktop { .. }));
        }
    }
}

// CashPilot c3c833f4, tests/test_beads_batch_4.py:65-99 and
// tests/test_summary_bonus.py::test_non_usd_bonus_converted.
#[test]
fn use_the_matching_recorded_rate_only_on_server_and_only_as_fallback() {
    let holding = report(&[("MYST", 110.0)]);
    let reports = BTreeMap::from([("a", &holding)]);
    let mut rates = Rates::default();
    let stored = |price| BTreeMap::from([("a".into(), Amounts::from([("MYST".into(), price)]))]);
    for price in [0.0, -1.0, f64::INFINITY, f64::NAN] {
        let summary = rates.summary(&reports, server(&stored(price)), NOW);
        assert_eq!(summary.valuation(), Valuation::Unpriced);
    }
    let unrelated = [
        ("a".into(), Amounts::from([("BTC".into(), 9.0)])),
        ("b".into(), Amounts::from([("MYST".into(), 0.12)])),
    ]
    .into();
    assert_eq!(rates.summary(&reports, server(&unrelated), NOW).total, None);
    let recorded = stored(0.12);
    let fallback = rates.summary(&reports, server(&recorded), NOW);
    assert_eq!(fallback.valuation(), Valuation::Partial(13.2));
    assert!(fallback.unpriced_platforms.is_empty());
    assert_eq!(rates.summary(&reports, desktop("USD"), NOW).total, None);
    rates.crypto_usd.insert("MYST".into(), 0.10);
    assert_eq!(
        rates.summary(&reports, server(&recorded), NOW).valuation(),
        Valuation::Priced(11.0)
    );
    let usd = report(&[("USD", 10.0)]);
    let token = report(&[("MYST", 20.0)]);
    let both = [("a", &token), ("b", &usd)].into();
    assert_eq!(
        rates.summary(&both, server(&recorded), NOW).total,
        Some(12.0)
    );
}

// CashPilot c3c833f4, tests/test_log_noise.py:85-108.
// Desktop 26eaf87a, app_test.go:75-129 and TestEarningsSummaryPointsClassificationDuringOutage.
#[test]
fn points_are_native_and_omissions_are_sorted_once_per_platform() {
    let mut rates = Rates::default();
    rates.crypto_usd.insert("GRASS".into(), 0.5);
    let grass = report(&[("GRASS", 1200.0)]);
    let mixed = report(&[("USD", 2.0), ("NOS", 1.0), ("ABC", 6.0)]);
    let token = report(&[("MYST", 10.0)]);
    let recorded = [("grass".into(), Amounts::from([("GRASS".into(), 1.0)]))].into();
    for host in [server(&recorded), desktop("")] {
        let only = rates.summary(&[("grass", &grass)].into(), host, NOW);
        assert_eq!(only.valuation(), Valuation::Priced(0.0));
        let reports = [("z", &mixed), ("grass", &grass), ("a", &token)].into();
        let sum = rates.summary(&reports, host, NOW);
        assert_eq!(sum.valuation(), Valuation::Partial(2.0));
        assert_eq!(sum.unpriced_platforms, ["a", "z"]);
        assert_eq!(sum.currency(), "USD");
    }
    let rows = NativeRow::from_report("Grass", Status::Running, &grass);
    assert_eq!((rows[0].unit(), rows[0].balance), ("GRASS", Some(1200.0)));
}

// CashPilot c3c833f4, app/database.py:2468 and app/main.py:11199.
// Desktop 26eaf87a, app.go:1097-1166 retains full precision.
#[test]
fn server_rounds_usd_once_then_each_conversion_while_desktop_keeps_fractions() {
    let mut rates = Rates::default();
    rates.crypto_usd.insert("MYST".into(), 1.0);
    let usd = report(&[("USD", 0.004)]);
    let myst = report(&[("MYST", 0.004)]);
    let rows = [("a", &myst), ("b", &usd), ("c", &usd), ("d", &myst)].into();
    let recorded = BTreeMap::new();
    assert_eq!(
        rates.summary(&rows, server(&recorded), NOW).total,
        Some(0.01)
    );
    assert_eq!(rates.summary(&rows, desktop("USD"), NOW).total, Some(0.016));
    for (value, expected) in [(2.675, 2.67), (0.125, 0.12), (0.375, 0.38)] {
        let holding = report(&[("USD", value)]);
        let row = [("a", &holding)].into();
        assert_eq!(
            rates.summary(&row, server(&recorded), NOW).total,
            Some(expected)
        );
    }
}

#[test]
fn a_unit_change_uses_only_current_holdings_and_preserves_native_precision() {
    let mut ledger = Ledger::default();
    let stream = Stream::new("pool", "server", None).unwrap();
    for (day, balance, currency) in [(1, 2.0, "USD"), (2, 5.0, "USD"), (3, 1e-12, "XMR")] {
        ledger
            .upsert(
                &stream,
                Reading {
                    day,
                    balance,
                    currency: currency.into(),
                    earned: None,
                    fx_rate_usd: None,
                },
            )
            .unwrap();
    }
    let current = ledger.report("pool", 3);
    assert_eq!(current.total.accrued_usd, Some(3.0));
    assert!(current.total.unpriced);
    let mut rates = Rates::default();
    rates.crypto_usd.insert("XMR".into(), 100.0);
    let reports = [("pool", &current)].into();
    let recorded = BTreeMap::new();
    let web = server(&recorded);
    assert_eq!(
        rates.summary(&reports, web, NOW).valuation(),
        Valuation::Priced(0.0)
    );
    let value = 1e-12 * 100.0;
    assert_eq!(
        rates.summary(&reports, desktop("USD"), NOW).valuation(),
        Valuation::Priced(value)
    );
    assert_eq!(
        rates
            .summary(&reports, desktop("USD"), NOW + 1801)
            .valuation(),
        Valuation::Partial(value)
    );
    let rows = NativeRow::from_report("Pool", Status::Unknown, &current);
    assert_eq!((rows[0].unit(), rows[0].balance), ("XMR", Some(1e-12)));
}

#[test]
fn stale_server_quotes_depend_on_the_source_that_valued_the_holding() {
    let mut rates = Rates::default();
    rates.crypto_usd.insert("MYST".into(), 0.25);
    rates.fiat.insert("EUR".into(), 0.8);
    let stored = [("a".into(), Amounts::from([("MYST".into(), 1.0)]))].into();
    let host = Host::Server {
        crypto_updated: None,
        fiat_updated: Some(NOW),
        recorded_usd: &stored,
    };
    let token = report(&[("MYST", 4.0)]);
    let fiat = report(&[("EUR", 8.0)]);
    let sum = |r| rates.summary(&[("a", r)].into(), host, NOW).valuation();
    assert_eq!(sum(&token), Valuation::Partial(1.0));
    assert_eq!(sum(&fiat), Valuation::Priced(10.0));
}

// CashPilot 2391fbc, metrics._refresh_gauges. Each unit contributes once.
#[test]
fn platform_gauge_adds_cached_and_partially_recorded_holdings_without_rounding() {
    let mut ledger = Ledger::account_mapping();
    for (source, currency, balance, fx_rate_usd) in [
        ("server", "USD", 5.23, None),
        ("a", "XMR", 2.0, Some(50.0)),
        ("b", "MYST", 10.0, Some(0.1)),
        ("c", "MYST", 10.0, None),
        ("d", "GRASS", 123.0, Some(9.0)),
    ] {
        let stream =
            Stream::new("pool", source, Some("0faeca01-0000-4000-8000-000000000001")).unwrap();
        ledger
            .upsert(
                &stream,
                Reading {
                    day: 1,
                    balance,
                    currency: currency.into(),
                    earned: None,
                    fx_rate_usd,
                },
            )
            .unwrap();
    }
    let pool = ledger.report("pool", 1);
    let mut rates = Rates::default();
    rates.crypto_usd.insert("XMR".into(), 100.0);
    let holding = rates.platform_usd(&pool).unwrap();
    assert!((holding - 206.23).abs() < 1e-10);
    let other = report(&[("USD", 3.10)]);
    assert!((holding + rates.platform_usd(&other).unwrap() - 209.33).abs() < 1e-10);
    assert_eq!(rates.platform_usd(&report(&[("USD", 0.004)])), Some(0.004));
    assert_eq!(rates.platform_usd(&report(&[("NOS", 1.0)])), None);
    assert_eq!(rates.platform_usd(&report(&[("USD", 0.0)])), Some(0.0));
    assert_eq!(
        rates
            .summary(
                &[("pool", &pool), ("other", &other)].into(),
                server(&BTreeMap::new()),
                NOW
            )
            .total,
        Some(209.33)
    );
}

// CashPilot #1326, _LATEST_BALANCES and api_earnings_summary. A quote from
// one source must never be used to price a second source's holding.
#[test]
fn missing_quotes_keep_the_known_portion_of_distinct_and_linked_accounts() {
    use cashpilot_earnings::{Scope, Selection};
    let mut ledger = Ledger::default();
    let id = Some("0faeca01-0000-4000-8000-000000000001");
    let first = Stream::new("pool", "server", id).unwrap();
    let second = Stream::new("pool", "desktop", id).unwrap();
    let reading = |day, balance, fx_rate_usd| Reading {
        day,
        balance,
        currency: "MYST".into(),
        earned: None,
        fx_rate_usd,
    };
    ledger.upsert(&first, reading(1, 8.0, Some(0.25))).unwrap();
    ledger.upsert(&second, reading(1, 4.0, Some(0.5))).unwrap();
    let unrelated = [("pool".into(), Amounts::from([("MYST".into(), 99.0)]))].into();
    let host = server(&unrelated);
    let value = |ledger: &Ledger, rates: &Rates| {
        let current = ledger.report("pool", 2);
        rates.summary(&[("pool", &current)].into(), host, NOW)
    };
    let rates = Rates::default();
    let full = value(&ledger, &rates);
    assert_eq!(full.total, Some(4.0));
    assert!(full.rates_stale && full.unpriced_platforms.is_empty());

    ledger.upsert(&second, reading(2, 6.0, None)).unwrap();
    let partial = value(&ledger, &rates);
    assert_eq!(partial.valuation(), Valuation::Partial(2.0));
    assert_eq!(partial.unpriced_platforms, ["pool"]);

    let mut cached = Rates::default();
    cached.crypto_usd.insert("MYST".into(), 0.5);
    assert_eq!(value(&ledger, &cached).valuation(), Valuation::Priced(7.0));

    let selection = Selection {
        streams: vec![first.clone(), second],
        scope: Scope::History,
    };
    let preview = ledger.preview(7, 2 * 86400, &selection).unwrap();
    ledger
        .confirm(&preview, 7, 2 * 86400, &selection, true)
        .unwrap();
    // The newest unpriced reading supersedes the older server reading.
    assert_eq!(value(&ledger, &rates).valuation(), Valuation::Unpriced);
    ledger.upsert(&first, reading(2, 0.0, Some(0.25))).unwrap();
    let zero = value(&ledger, &rates);
    assert_eq!(zero.total, Some(0.0));
    assert!(zero.unpriced_platforms.is_empty());
}
