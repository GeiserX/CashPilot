//! Pending account mapping behavior, separate from the pinned Python oracle.
use cashpilot_earnings::{Ledger, Reading, Scope, Selection, Stream};
use cashpilot_payouts::{Cashout, Rates, State, Tier, project_report};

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
