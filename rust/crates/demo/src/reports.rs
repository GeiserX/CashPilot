//! In-process only. Feed the dashboard's reports to all five GETs.
use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use cashpilot_earnings_api::{Context, Snapshot, demo_router};
use cashpilot_income_api::{Caller, Fixture, routes};
use cashpilot_income_export::{HEADER, Service};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{DAY, desktop_snapshot, server_snapshot};

async fn fetch(app: &Router, path: &str) -> Vec<u8> {
    let req = Request::get(format!("/api/earnings/{path}"))
        .extension(Caller::Owner {
            uid: 7,
            name: "fixture",
        })
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    to_bytes(response.into_body(), 65_536)
        .await
        .unwrap()
        .to_vec()
}

async fn get(app: &Router, path: &str) -> Value {
    serde_json::from_slice(&fetch(app, path).await).unwrap()
}

#[tokio::test]
async fn both_reopened_stores_agree_on_dashboard_history_and_export() {
    for mut demo in [server_snapshot().unwrap(), desktop_snapshot().unwrap()] {
        let display = demo.dashboard.summary.unwrap();
        let snapshot = Arc::new(
            Snapshot::from_reports(&demo.reports, demo.through, Context::default()).unwrap(),
        );
        let app = demo_router(move || Some(snapshot.clone()), || DAY);
        let summary = get(&app, "summary").await;
        assert_eq!(summary["total"], json!(display.total));
        assert_eq!(
            summary["unpriced_platforms"],
            json!(display.unpriced_platforms)
        );
        assert_eq!(summary["latest_reading"], "1970-01-02");
        let chart = get(&app, "daily?days=2").await;
        assert_eq!(chart[1]["amount"], 6.25);
        let history = get(&app, "history?period=all").await;
        assert_eq!(history.as_array().unwrap().len(), 3);
        assert_eq!(history[2]["balance"], 0.0);
        let breakdown = get(&app, "breakdown").await;
        assert_eq!(breakdown.as_array().unwrap().len(), 2);
        assert!(
            breakdown
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["platform"] == "grass"
                    && row["balance"] == 420.0
                    && row["currency"] == "GRASS")
        );

        let mut fixture = Fixture::new(demo.through);
        for slug in ["grass", "repocket"] {
            fixture.reports.push((
                Service {
                    slug,
                    category: "bandwidth",
                    pool: false,
                },
                demo.reports.remove(slug).unwrap(),
            ));
        }
        let download = routes(fixture, |event| {
            assert_eq!(event.actor_uid, 7);
            Ok(())
        });
        let csv = fetch(&download, "income.csv").await;
        let expected = format!(
            "{HEADER}\r\n1970-01-02,1970-01-01,earned,repocket,USD,6.25,1,6.25,USD,1,6.25,\r\n"
        );
        assert_eq!(csv, expected.as_bytes());
    }
}
