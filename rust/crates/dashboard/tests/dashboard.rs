use cashpilot_dashboard::{DailyPoint, Dashboard, NativeRow, Status, Summary, Valuation};
use cashpilot_earnings::{Ledger, Reading, Report, Stream};
use serde_json::{Value, json};

fn valuation(summary: Value) -> Valuation {
    serde_json::from_value::<Summary>(summary)
        .unwrap()
        .valuation()
}

#[test]
fn web_reads_the_current_total_before_bonus_adjustments() {
    let mut response = json!({
        "has_readings": true, "total": 8.25, "total_adjusted": 3.25,
        "total_bonus": 5, "earned_all_time": 42, "unpriced_payouts": 1,
        "unpriced_platforms": []
    });
    assert_eq!(valuation(response.clone()), Valuation::Priced(8.25));
    response["unpriced_platforms"] = json!(["missing"]);
    assert_eq!(valuation(response.clone()), Valuation::Partial(8.25));
    response["total"] = json!(0);
    assert_eq!(valuation(response.clone()), Valuation::Unpriced);
    response["total_known"] = json!(true);
    assert_eq!(valuation(response), Valuation::Partial(0.0));
    assert_eq!(
        valuation(json!({"has_readings": false, "total": 0})),
        Valuation::NoReadings
    );
    assert_eq!(
        valuation(json!({"has_readings": true, "total": 0})),
        Valuation::Priced(0.0)
    );
}

#[test]
fn desktop_requires_a_known_finite_total_even_when_stale() {
    for input in [
        json!({}),
        json!({"total": 8}),
        json!({"totalKnown": true}),
        json!({"totalKnown": true, "total": null}),
        json!({"total": 0, "totalKnown": false, "ratesStale": true}),
    ] {
        assert_eq!(valuation(input), Valuation::Unpriced);
    }
    for n in [f64::NAN, f64::NEG_INFINITY, f64::INFINITY] {
        let summary = Summary {
            total: Some(n),
            total_known: Some(true),
            ..Summary::default()
        };
        assert_eq!(summary.valuation(), Valuation::Unpriced);
    }
    assert_eq!(
        valuation(json!({"totalKnown": true, "total": 0})),
        Valuation::Priced(0.0)
    );
    assert_eq!(
        valuation(json!({"totalKnown": true, "total": 0, "ratesStale": true})),
        Valuation::Partial(0.0)
    );
}

#[test]
fn daily_is_optional_on_the_wire_and_preserves_measured_zero() {
    let legacy = json!({"summary": null, "services": []});
    let mut data: Dashboard = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(data, Dashboard::default());
    assert_eq!(serde_json::to_value(&data).unwrap(), legacy);

    data.daily.push(DailyPoint {
        date: "Jan 02".into(),
        amount: 0.0,
    });
    let encoded = serde_json::to_value(&data).unwrap();
    assert_eq!(encoded["daily"], json!([{"date":"Jan 02", "amount":0.0}]));
    assert_eq!(serde_json::from_value::<Dashboard>(encoded).unwrap(), data);
}

#[test]
fn shared_payload_keeps_zero_missing_and_points_distinct() {
    let data: Dashboard = serde_json::from_value(json!({
        "summary": {"total": 0, "totalKnown": true},
        "services": [
            {"name":"One", "balance":0, "status":"running"},
            {"name":"Two", "status":"future"},
            {"name":"Three", "currency":" GRASS ", "balance":9000, "status":"external"},
            {"name":"Four", "currency":" ", "balance":null}
        ]
    }))
    .unwrap();
    let summary = data.summary.as_ref().unwrap();
    assert_eq!(summary.valuation(), Valuation::Priced(0.0));
    assert_eq!(summary.currency(), "USD");
    let rows = &data.services;
    assert_eq!(rows[0].unit(), "USD");
    assert_eq!(rows[0].balance, Some(0.0));
    assert_eq!(rows[1].balance, None);
    assert_eq!(rows[1].status, Status::Unknown);
    assert_eq!(rows[2].status, Status::Elsewhere);
    assert_eq!(rows[2].unit(), "GRASS");
    assert_eq!(rows[3].unit(), "USD");
    let encoded = serde_json::to_value(&data).unwrap();
    assert_eq!(encoded["summary"]["totalKnown"], true);
    assert_eq!(serde_json::from_value::<Dashboard>(encoded).unwrap(), data);
}

#[test]
fn report_uses_only_current_holdings_and_keeps_every_unit() {
    let mut ledger = Ledger::default();
    let stream = Stream::new("sample", "server", None).unwrap();
    for (day, balance, currency) in [(1, 3.0, "USD"), (2, 5.0, "USD"), (3, 1e-12, "XMR")] {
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
    let mut report = ledger.report("sample", 3);
    assert_eq!(report.total.accrued_usd, Some(2.0));
    let rows = NativeRow::from_report("Sample", Status::Running, &report);
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].unit(), rows[0].balance), ("XMR", Some(1e-12)));
    report.total.balances.insert("EUR".into(), 0.0);
    let rows = NativeRow::from_report("Sample", Status::Running, &report);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].unit(), rows[0].balance), ("EUR", Some(0.0)));
    assert_eq!(rows[1].unit(), "XMR");
    let missing = NativeRow::from_report("New", Status::Stopped, &Report::default());
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].balance, None);
    assert_eq!(missing[0].status, Status::Stopped);
}
