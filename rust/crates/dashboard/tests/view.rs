#![cfg(feature = "view")]

use cashpilot_dashboard::{
    DailyPoint, Dashboard, Summary,
    view::{labels, project},
};
use cashpilot_i18n::{Catalog, source_hash};
use cashpilot_ui::{Status, Total};
use serde_json::{Value, json};

#[test]
fn web_uses_current_translations_and_projects_rows_independently() {
    let english = json!({"dashboard.heading": "Dashboard", "app.status.running": "Running"});
    let translated = json!({
        "dashboard.heading": {"text":"لوحة التحكم", "source":source_hash("Dashboard")},
        "app.status.running": {"text":"old", "source":"stale"}
    });
    let catalog = Catalog::web("ar", &english, &translated);
    let mut data: Dashboard = serde_json::from_value(json!({
        "services": [
            {"name":"One", "status":"running", "balance":0},
            {"name":"Two", "status":"exited"},
            {"name":"Three", "status":"elsewhere", "balance":1e-12, "currency":"XMR"},
            {"name":"Four"}
        ]
    }))
    .unwrap();
    data.services[3].balance = Some(f64::INFINITY);
    let (snapshot, labels) = project(&data, &catalog);
    assert_eq!(labels.direction.as_str(), "rtl");
    assert_eq!(labels.language, "ar");
    assert_eq!(labels.title, "لوحة التحكم");
    assert_eq!(labels.running, "Running");
    assert!(matches!(snapshot.total, Total::Unpriced));
    let rows = snapshot.services;
    assert!(matches!(rows[0].status, Status::Running));
    assert!(matches!(rows[1].status, Status::Stopped));
    assert!(matches!(rows[2].status, Status::Elsewhere));
    assert!(matches!(rows[3].status, Status::Unknown));
    assert!(rows[0].native.is_some());
    assert!(rows[1].native.is_none());
    assert!(rows[2].native.is_some());
    assert!(rows[3].native.is_none());
}

#[test]
fn desktop_keeps_each_headline_state_even_with_an_empty_table() {
    let english =
        json!({"main.dashboard.title":"Dashboard", "total.caption.stale":"Rates may be stale"});
    let translated = json!({"main.dashboard.title":"Panel"});
    let catalog = Catalog::desktop("es", &english, &translated, &Value::Null);
    let labels = labels(&catalog);
    assert_eq!(labels.direction.as_str(), "ltr");
    assert_eq!(labels.title, "Panel");
    assert_eq!(labels.partial, "Rates may be stale");
    assert_eq!(labels.daily, "Earned per day");

    let summary = Summary {
        total: Some(0.0),
        total_known: Some(true),
        display_currency: Some("EUR".into()),
        ..Summary::default()
    };
    assert_eq!(summary.currency(), "EUR");
    let snapshot = |summary| {
        project(
            &Dashboard {
                summary: Some(summary),
                ..Dashboard::default()
            },
            &catalog,
        )
        .0
    };
    assert!(matches!(snapshot(summary.clone()).total, Total::Priced(_)));
    assert!(matches!(
        snapshot(Summary {
            rates_stale: true,
            ..summary.clone()
        })
        .total,
        Total::Partial(_)
    ));
    assert!(matches!(
        snapshot(Summary {
            total_known: Some(false),
            ..summary.clone()
        })
        .total,
        Total::Unpriced
    ));
    let empty = snapshot(Summary {
        has_readings: Some(false),
        ..summary
    });
    assert!(matches!(empty.total, Total::NoReadings));
    assert!(empty.services.is_empty());
}

#[test]
fn daily_keeps_host_order_and_unrounded_gains_with_a_localized_title() {
    let english = json!({"dashboard.chart.title": "Earned per day"});
    let translated = json!({
        "dashboard.chart.title": {"text":"Ganancias diarias", "source":source_hash("Earned per day")}
    });
    let catalog = Catalog::web("es", &english, &translated);
    let data: Dashboard = serde_json::from_value(json!({
        "summary": {"has_readings": true, "total": 8, "display_currency": "EUR"},
        "services": [],
        "daily": [{"date": "Dec 31", "amount": 0}, {"date": "Jan 01", "amount": 1.125}]
    }))
    .unwrap();
    let (snapshot, labels) = project(&data, &catalog);
    assert_eq!(labels.daily, "Ganancias diarias");
    let bars: Vec<_> = snapshot
        .daily
        .iter()
        .map(|bar| (bar.date.as_str(), bar.value))
        .collect();
    assert_eq!(bars, [("Dec 31", 0.0), ("Jan 01", 1.125)]);
}

#[test]
fn daily_distinguishes_known_zero_from_an_unavailable_total() {
    let empty = Value::Null;
    let catalog = Catalog::desktop("en", &empty, &empty, &empty);
    let mut data = Dashboard::default();
    data.daily.push(DailyPoint {
        date: "Jan 02".into(),
        amount: 0.0,
    });
    assert!(project(&data, &catalog).0.daily.is_empty());
    for summary in [
        json!({"totalKnown": true}),
        json!({"totalKnown": false, "total": 0}),
        json!({"has_readings": false, "total": 0}),
        json!({"has_readings": true, "total": 0, "unpriced_platforms": ["missing"]}),
    ] {
        data.summary = Some(serde_json::from_value(summary).unwrap());
        assert!(project(&data, &catalog).0.daily.is_empty());
    }
    for rates_stale in [false, true] {
        data.summary = Some(Summary {
            total: Some(0.0),
            total_known: Some(true),
            rates_stale,
            ..Summary::default()
        });
        let daily = project(&data, &catalog).0.daily;
        assert_eq!(daily.len(), 1);
        assert_eq!(daily[0].value, 0.0);
    }
    data.daily.clear();
    assert!(project(&data, &catalog).0.daily.is_empty());
}

#[test]
fn an_invalid_day_hides_only_the_chart() {
    let empty = Value::Null;
    let catalog = Catalog::web("en", &empty, &empty);
    let mut data: Dashboard = serde_json::from_value(json!({
        "summary": {"has_readings": true, "total": 8},
        "services": [{"name": "Example", "balance": 8}],
        "daily": [{"date": "Jan 01", "amount": 1}, {"date": "Jan 02", "amount": 2}]
    }))
    .unwrap();
    for (date, amount) in [
        (" ", 2.0),
        ("Jan 02", -1.0),
        ("Jan 02", f64::NAN),
        ("Jan 02", f64::INFINITY),
        ("Jan 02", f64::NEG_INFINITY),
    ] {
        data.daily[1] = DailyPoint {
            date: date.into(),
            amount,
        };
        let snapshot = project(&data, &catalog).0;
        assert!(snapshot.daily.is_empty());
        assert!(matches!(snapshot.total, Total::Priced(_)));
        assert!(snapshot.services[0].native.is_some());
    }
}
