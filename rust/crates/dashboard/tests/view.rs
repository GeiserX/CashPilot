#![cfg(feature = "view")]

use cashpilot_dashboard::{
    Dashboard, Summary,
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
                services: vec![],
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
