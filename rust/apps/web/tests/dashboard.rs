#![cfg(feature = "ssr")]

use cashpilot_dashboard::{Dashboard, Summary};
use cashpilot_web::render_dashboard;
use serde_json::json;

#[test]
fn host_payload_uses_the_web_catalog_and_escaped_text_in_a_standalone_page() {
    let data: Dashboard = serde_json::from_value(json!({
        "summary": {
            "totalKnown": true, "total": 7.25, "displayCurrency": "EUR",
            "unpricedPlatforms": ["points"]
        },
        "services": [
            {"name": "<script>bad()</script>", "status": "running", "balance": 0, "currency": "USD"},
            {"name": "Missing", "status": "stopped", "balance": null},
            {"name": "Points", "status": "elsewhere", "balance": 9000, "currency": "<img src=x>"}
        ]
    }))
    .unwrap();
    let html = render_dashboard(&data);
    assert!(html.starts_with("<!doctype html>"));
    assert!(html.contains("<style>"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("<img"));
    assert!(!html.contains("<link"));
    assert_eq!(html.matches("scope=\"row\"").count(), 3);
    for text in [
        "Offline demo",
        "7.25 EUR",
        "Incomplete",
        "&lt;script",
        "0.00 USD",
        "no reading",
        "External",
        "9000.00 &lt;img",
    ] {
        assert!(html.contains(text), "missing {text}");
    }
    assert!(!html.contains("Honeygain"));
}

#[test]
fn empty_history_and_unavailable_valuation_do_not_use_the_static_fixture() {
    let mut data = Dashboard::default();
    let html = render_dashboard(&data);
    assert!(html.contains("No services deployed yet"));
    assert!(html.contains("Unknown"));
    assert!(!html.contains(" USD"));

    data.summary = Some(Summary {
        has_readings: Some(false),
        total: Some(0.0),
        ..Summary::default()
    });
    let html = render_dashboard(&data);
    assert!(html.contains("Nothing collected yet"));
    assert!(!html.contains("0.00 USD"));
}
