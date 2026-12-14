//! Manual entry and summary behavior at Desktop 26eaf87a.
use cashpilot_payouts::{
    Cashout, Payout, Rates, desktop,
    manual::{
        BalanceCurrency::{Known, Missing, Unreadable},
        Error, Manual,
        Origin::{Desktop, Server},
    },
};
use chrono::NaiveDate;

const FX: Rates<'static> = Rates {
    fiat_per_usd: &[("EUR", 0.9)],
    usd_per_token: &[("MYST", 0.25), ("DVPN", 0.1)],
};

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 2).unwrap()
}

fn manual() -> Manual<'static> {
    Manual {
        amount: 5.0,
        ..Manual::default()
    }
}

#[test]
fn desktop_never_infers_a_tier_or_converts_a_progress_bar() {
    let repocket = Cashout {
        currency: "USD",
        min_amount: Some(4.0),
        min_after_first: Some(2.0),
        ..Cashout::default()
    };
    let progress = |balance| desktop::progress(Some(balance), "USD", repocket);
    assert!(progress(1.99).comparable);
    assert!(!progress(2.0).comparable);
    assert!(!progress(3.0).eligible);
    assert!(progress(4.0).eligible);
    assert_eq!(progress(5.0).percent, 100.0);
    assert!(!desktop::progress(Some(5.0), "EUR", repocket).comparable);
    let bitping = Cashout {
        currency: "USD",
        min_amount: Some(0.05),
        min_exclusive: true,
        ..Cashout::default()
    };
    assert!(!desktop::progress(Some(0.05), "USD", bitping).eligible);
    assert!(desktop::progress(Some(0.0501), "USD", bitping).eligible);
}

#[test]
fn user_calendar_day_survives_and_only_today_gets_a_token_quote() {
    let service = Some(Cashout {
        currency: "MYST",
        ..Cashout::default()
    });
    let prepare = |date, currency| {
        Manual {
            date,
            currency,
            method: "  PayPal ",
            ..manual()
        }
        .prepare(Desktop, service, Missing, today(), FX)
    };
    let old = prepare(" 2024-02-29 ", "myst").unwrap();
    assert!(old.explicit_date);
    assert_eq!(old.method, "PayPal");
    assert_eq!(old.paid_on.to_string(), "2024-02-29");
    assert_eq!(old.fx_rate_usd, None);
    assert_eq!(prepare("2024-02-29", "USD").unwrap().fx_rate_usd, Some(1.0));
    let implicit = prepare("", "").unwrap();
    assert_eq!(implicit.paid_on, today());
    assert!(!implicit.explicit_date);
    assert!(prepare("2026-11-02", "").unwrap().explicit_date);
    assert_eq!(prepare("2026-11-02", "").unwrap().fx_rate_usd, Some(0.25));
    assert_eq!(prepare("2026-11-03", ""), Err(Error::FutureDate));
    for invalid in ["2026-02-29", "2026-2-01", "2026-02-01T00:00:00Z"] {
        assert_eq!(prepare(invalid, ""), Err(Error::InvalidDate));
    }
}

#[test]
fn currency_uses_current_successful_read_or_explicit_input() {
    let pool = Some(Cashout::default());
    assert_eq!(
        manual().prepare(Desktop, pool, Missing, today(), FX),
        Err(Error::CurrencyNeeded)
    );
    assert_eq!(
        manual().prepare(Desktop, pool, Unreadable, today(), FX),
        Err(Error::BalanceUnavailable)
    );
    assert_eq!(
        manual()
            .prepare(Desktop, pool, Known("DOGE"), today(), FX)
            .unwrap()
            .currency,
        "DOGE"
    );
    let explicit = Manual {
        currency: " doge ",
        ..manual()
    };
    assert_eq!(
        explicit
            .prepare(Desktop, pool, Unreadable, today(), FX)
            .unwrap()
            .currency,
        "DOGE"
    );
    let grass = Some(Cashout {
        currency: "USDC",
        prefer_payout_currency: true,
        ..Cashout::default()
    });
    let old = Manual {
        date: "2026-01-15",
        ..manual()
    };
    assert_eq!(
        old.prepare(Desktop, grass, Known("GRASS"), today(), FX)
            .unwrap()
            .currency,
        "USDC"
    );
    assert_eq!(
        old.prepare(Server, grass, Known("GRASS"), today(), FX),
        Err(Error::CurrencyNeeded)
    );
    let alias = Some(Cashout {
        currency: "P2P",
        currency_aliases: &["DVPN"],
        ..Cashout::default()
    });
    let paid = manual()
        .prepare(Desktop, alias, Known("DVPN"), today(), FX)
        .unwrap();
    assert_eq!(paid.currency, "P2P");
    assert_eq!(paid.fx_rate_usd, Some(0.1));
}

#[test]
fn reject_bad_amounts_and_count_method_characters() {
    let service = Some(Cashout {
        currency: "USD",
        ..Cashout::default()
    });
    let prepare = |entry: Manual<'_>| entry.prepare(Desktop, service, Missing, today(), FX);
    for amount in [0.0, -1.0, f64::INFINITY, f64::NAN] {
        assert_eq!(prepare(Manual { amount, ..manual() }), Err(Error::Amount));
    }
    assert!(
        prepare(Manual {
            method: &"é".repeat(40),
            ..manual()
        })
        .is_ok()
    );
    assert_eq!(
        prepare(Manual {
            method: &"é".repeat(41),
            ..manual()
        }),
        Err(Error::MethodLong)
    );
    assert_eq!(
        prepare(Manual {
            currency: "1234567890123",
            ..manual()
        }),
        Err(Error::CurrencyLong)
    );
    assert_eq!(
        manual().prepare(Desktop, None, Missing, today(), FX),
        Err(Error::UnknownService)
    );
}

#[test]
fn display_totals_preserve_recorded_quotes_and_unknowns() {
    let paid = Payout {
        amount: 100.0,
        currency: "MYST",
        fx_rate_usd: Some(0.25),
        confirmed: true,
    };
    let rows = [
        paid,
        Payout {
            fx_rate_usd: None,
            ..paid
        },
    ];
    let totals = desktop::totals(Some(10.0), Some(&rows), "EUR", FX);
    assert_eq!(totals.paid_out, Some(22.5));
    assert_eq!(totals.earned_all_time, Some(32.5));
    assert_eq!(totals.unpriced_payouts, 1);
    assert_eq!(
        desktop::totals(None, Some(&rows), "USD", FX).earned_all_time,
        None
    );
    assert_eq!(desktop::totals(Some(0.0), None, "USD", FX).paid_out, None);
    assert_eq!(
        desktop::totals(Some(0.0), Some(&[]), "USD", FX).paid_out,
        Some(0.0)
    );
    assert_eq!(
        desktop::totals(Some(0.0), Some(&rows), "XYZ", FX).paid_out,
        None
    );
    let huge = Payout {
        amount: 1e308,
        currency: "USD",
        fx_rate_usd: Some(1.0),
        ..paid
    };
    let sum = desktop::totals(Some(1e308), Some(&[huge]), "USD", FX);
    assert_eq!(sum.paid_out, Some(1e308));
    assert_eq!(sum.earned_all_time, None);
    assert_eq!(
        desktop::totals(Some(0.0), Some(&[huge, huge]), "USD", FX).paid_out,
        None
    );
}

#[test]
fn missing_display_quote_preserves_unpriced_confirmations_in_any_order() {
    let unpriced = Payout {
        amount: 10.0,
        currency: "MYST",
        fx_rate_usd: None,
        confirmed: true,
    };
    let priced = Payout {
        fx_rate_usd: Some(0.25),
        ..unpriced
    };
    let pending = Payout {
        confirmed: false,
        ..unpriced
    };
    let single = desktop::totals(Some(10.0), Some(&[unpriced]), "XYZ", FX);
    assert_eq!(single.unpriced_payouts, 1);
    for rows in [[unpriced, priced, pending], [priced, pending, unpriced]] {
        let totals = desktop::totals(Some(10.0), Some(&rows), "XYZ", FX);
        assert_eq!(totals.unpriced_payouts, 1);
        assert_eq!(totals.paid_out, None);
        assert_eq!(totals.earned_all_time, None);
    }
}
