//! Pending account mapping behavior, separate from the pinned Python oracle.
use cashpilot_earnings::{Ledger, Reading, Scope, Selection, Stream};
use cashpilot_payouts::{Cashout, Progress, Rates, State, Tier, project_report};

#[test]
fn progress_does_not_use_a_pooled_rate_even_when_one_account_holds_zero() {
    let mut ledger = Ledger::account_mapping();
    let policy = Cashout {
        min_amount: Some(10.0),
        currency: "USD",
        ..Default::default()
    };
    let estimate = |p: &Progress| p.project(policy, Tier::FirstOrUnknown, Rates::default());
    let stream = |source| {
        Stream::new(
            "sample",
            source,
            Some("00000000-0000-4000-8000-000000000001"),
        )
        .unwrap()
    };
    let reading = |day, balance| Reading {
        day,
        balance,
        currency: "USD".into(),
        earned: None,
        fx_rate_usd: None,
    };
    for day in 1..=3 {
        ledger
            .upsert(&stream("server"), reading(day, 3.0 + day as f64))
            .unwrap();
    }
    let progress = |ledger: &Ledger| Progress::from_report(&ledger.report("sample", 3), 1);
    let single = progress(&ledger);
    assert_eq!(single.projection_balance(), Some(6.0));
    assert_eq!(estimate(&single).days, Some(4.0));

    for other in [0.0, 6.0] {
        ledger
            .upsert(&stream("desktop"), reading(3, other))
            .unwrap();
        let pooled = progress(&ledger);
        assert_eq!(pooled.current_balance, Some(6.0 + other));
        assert_eq!(pooled.projection_balance(), Some(6.0));
        assert_eq!(pooled.largest_balance, Some(6.0));
        let projection = estimate(&pooled);
        assert_eq!(projection.state, State::NotEnoughData);
        assert_eq!(projection.remaining, Some(4.0));
        assert_eq!(projection.days, None);
    }
}

#[test]
fn a_threshold_is_per_account_even_when_reports_sum_balances() {
    let mut ledger = Ledger::default();
    let streams = [
        Stream::new(
            "fixture",
            "server",
            Some("00000000-0000-4000-8000-000000000001"),
        )
        .unwrap(),
        Stream::new(
            "fixture",
            "desktop",
            Some("00000000-0000-4000-8000-000000000002"),
        )
        .unwrap(),
    ];
    for stream in &streams {
        for day in 1..=3 {
            ledger
                .upsert(
                    stream,
                    Reading {
                        day,
                        balance: 9.0 + day as f64,
                        currency: "USD".into(),
                        earned: None,
                        fx_rate_usd: None,
                    },
                )
                .unwrap();
        }
    }
    let policy = Some(Cashout {
        min_amount: Some(20.0),
        currency: "USD",
        ..Cashout::default()
    });
    let project = |ledger: &Ledger, unit: &str| {
        project_report(
            &ledger.report("fixture", 3),
            1,
            policy,
            unit,
            Tier::FirstOrUnknown,
            Rates::default(),
        )
    };
    assert_eq!(ledger.report("fixture", 3).latest(None), Some(24.0));
    assert_eq!(project(&ledger, "usd").state, State::Projected);
    assert_eq!(project(&ledger, "USD").remaining, Some(8.0));
    assert_eq!(project(&ledger, "USD").days, Some(4.0));
    assert_eq!(project(&ledger, "EUR").state, State::NotEnoughData);
    let selection = Selection {
        streams: streams.to_vec(),
        scope: Scope::History,
    };
    let preview = ledger.preview(1, 3 * 86400, &selection).unwrap();
    assert_eq!(project(&ledger, "USD").days, Some(4.0));
    ledger
        .confirm(&preview, 1, 3 * 86400, &selection, true)
        .unwrap();
    assert_eq!(ledger.report("fixture", 3).latest(None), Some(12.0));
    assert_eq!(project(&ledger, "USD").days, Some(8.0));
}

#[test]
fn a_retired_account_unit_never_labels_the_current_balance() {
    let mut ledger = Ledger::account_mapping();
    let stream = |id| Stream::new("sample", "server", Some(id)).unwrap();
    let old = stream("00000000-0000-4000-8000-00000000000a");
    let new = stream("00000000-0000-4000-8000-00000000000b");
    let reading = |day, balance, currency: &str| Reading {
        day,
        balance,
        currency: currency.into(),
        earned: None,
        fx_rate_usd: None,
    };
    ledger.upsert(&new, reading(1, 6.0, "USD")).unwrap();
    ledger.upsert(&old, reading(2, 40.0, "MYST")).unwrap();
    ledger.retire(&old).unwrap();
    let progress = Progress::from_report(&ledger.report("sample", 2), 0);
    assert_eq!(progress.current_balance, Some(6.0));
    assert_eq!(progress.currency, "USD");
    // Without recent history there is still no unit, as before.
    let stale = Progress::from_report(&ledger.report("sample", 40), 10);
    assert_eq!(stale.currency, "");
    assert_eq!(stale.largest_balance, None);
}
