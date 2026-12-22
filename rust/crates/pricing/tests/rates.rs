use cashpilot_pricing::{Host, Rates, Staleness, is_points};

// CashPilot c3c833f4, tests/test_exchange_rates.py::TestToUsd and
// tests/test_currency_correctness.py::test_the_inverse_rate_direction_is_right.
// Desktop 26eaf87a, internal/exchange/exchange_test.go::TestRefreshAndConvert.
#[test]
fn conversions_preserve_direction_and_host_targets() {
    let rates = Rates {
        fiat: [("EUR".into(), 0.92), ("USD".into(), 2.0)].into(),
        crypto_usd: [("MYST".into(), 0.25)].into(),
    };
    assert!(rates.is_fiat(None));
    assert!(rates.is_fiat(Some(" eur ")));
    assert!(!rates.is_fiat(Some("MYST")));
    assert_eq!(rates.to_usd(5.0, "USD"), Some(5.0));
    assert_eq!(rates.from_usd(5.0, "USD"), Some(5.0));
    assert_eq!(rates.to_usd(92.0, "EUR"), Some(100.0));
    assert_eq!(rates.from_usd(100.0, "EUR"), Some(92.0));
    assert_eq!(rates.to_usd(4.0, "MYST"), Some(1.0));
    assert_eq!(rates.from_usd(1.0, "MYST"), None);
    assert_eq!(rates.to_display(1.0, "USD", "MYST"), Some(4.0));
    assert_eq!(rates.to_display(4.0, "MYST", "EUR"), Some(0.92));
    assert_eq!(rates.to_display(1.0, "JPY", "JPY"), None);
    for unit in ["USD", "EUR", "MYST"] {
        assert!(rates.convertible(unit));
        assert_eq!(rates.to_usd(0.0, unit), Some(0.0));
    }
}

// Desktop 26eaf87a, internal/exchange/exchange_test.go::TestIsPoints and
// TestConvertibleRequiresPositiveRate. Also exercise malformed cache values.
#[test]
fn reject_bad_prices_and_overflow_without_converting_points() {
    for rate in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let rates = Rates {
            fiat: [("ZWL".into(), rate)].into(),
            crypto_usd: [("MYST".into(), rate), ("GRASS".into(), 1.0)].into(),
        };
        for unit in ["ZWL", "MYST", "UNKNOWN", "GRASS"] {
            assert!(!rates.convertible(unit));
            assert_eq!(rates.to_usd(1.0, unit), None);
            assert_eq!(rates.to_display(1.0, "USD", unit), None);
        }
        assert!(!is_points("MYST"));
        assert!(is_points("Grass"));
    }
    let mut rates = Rates::default();
    rates.crypto_usd.insert("BTC".into(), 2.0);
    assert_eq!(rates.to_usd(f64::MAX, "BTC"), None);
    assert_eq!(rates.to_usd(f64::NAN, "USD"), None);
}

#[test]
fn server_to_usd_prices_zero_and_negative_crypto_but_requires_positive_fiat() {
    let rates = Rates {
        fiat: [
            ("EUR".into(), 0.8),
            ("BAD".into(), 0.0),
            ("NEG".into(), -1.0),
        ]
        .into(),
        crypto_usd: [
            ("KAS".into(), 0.0),
            ("NEG_COIN".into(), -0.5),
            ("NAN_COIN".into(), f64::NAN),
            ("GRASS".into(), 0.0),
        ]
        .into(),
    };
    assert_eq!(rates.server_to_usd(100.0, "KAS"), Some(0.0));
    assert_eq!(rates.server_to_usd(10.0, "NEG_COIN"), Some(-5.0));
    assert_eq!(rates.server_to_usd(10.0, "NAN_COIN"), None);
    assert_eq!(rates.server_to_usd(10.0, "GRASS"), None);
    assert_eq!(rates.server_to_usd(80.0, "EUR"), Some(100.0));
    assert_eq!(rates.server_to_usd(10.0, "BAD"), None);
    assert_eq!(rates.server_to_usd(10.0, "NEG"), None);
    // Desktop to_usd keeps positive-only rule for crypto.
    assert_eq!(rates.to_usd(100.0, "KAS"), None);
    assert_eq!(rates.to_usd(10.0, "NEG_COIN"), None);
}

// CashPilot c3c833f4, tests/test_exchange_rates.py::TestPerSourceStaleness.
// Desktop 26eaf87a, internal/exchange/daily_fiat_test.go:12.
#[test]
fn only_the_failed_source_ages_and_stale_prices_remain_displayable() {
    let recorded = Default::default();
    let server = |fiat_updated, crypto_updated| Host::Server {
        fiat_updated,
        crypto_updated,
        recorded_usd: &recorded,
    };
    let now = 10_000;
    assert_eq!(
        server(Some(8_200), None).staleness(now),
        Staleness {
            fiat: false,
            crypto: true
        }
    );
    let age = server(Some(8_199), Some(now)).staleness(now);
    assert!(age.fiat && !age.crypto && age.any());
    assert!(!server(Some(now), Some(now)).staleness(now).any());
    let desktop = Host::Desktop {
        display: "EUR",
        updated: None,
    };
    assert_eq!(
        desktop.staleness(now),
        Staleness {
            fiat: true,
            crypto: true
        }
    );
    let rates = Rates {
        fiat: [("EUR".into(), 0.8)].into(),
        crypto_usd: [("MYST".into(), 0.25)].into(),
    };
    assert_eq!(rates.fresh_usd_rate(" usd ", now, None), Some(1.0));
    assert_eq!(rates.fresh_usd_rate("MYST", now, None), None);
    assert_eq!(rates.fresh_usd_rate("MYST", now, Some(8_199)), None);
    assert_eq!(rates.fresh_usd_rate(" myst ", now, Some(8_200)), Some(0.25));
    assert_eq!(rates.fresh_usd_rate("EUR", now, Some(now)), Some(1.25));
    assert_eq!(rates.to_usd(4.0, "MYST"), Some(1.0));
}
