//! Recorded on synthetic inputs with CashPilot 4.0.7 at 93dda27bb.
mod support;

use axum::http::StatusCode;
use cashpilot_reading_health::Caller;
use serde_json::json;

use support::{FLATLINES, NOW, SCORES, context, fixture, get};

#[tokio::test]
async fn compare_pinned_server() {
    let app = fixture();
    let mut scores = Vec::new();
    for days in [1, 7, 90] {
        let uri = format!("{SCORES}?days={days}");
        let rows = get(&app, &uri, Some(Caller::Reader), StatusCode::OK).await;
        scores.push(json!({"days":days,"rows":rows}));
    }
    let flatlines = get(&app, FLATLINES, Some(Caller::Owner), StatusCode::OK).await;
    let total_scores = scores.len();
    let catalog = context();
    let input = json!({
        "now": NOW, "names": catalog.names, "quiet_days": catalog.quiet_days,
        "scores": scores, "flatlines": flatlines,
    });
    check_recording(&input);
    println!("\nserver GET {SCORES} success=1 full=1 cases={total_scores}/{total_scores}");
    println!("server GET {FLATLINES} success=1 full=1 cases=1/1");
}

fn recorded() -> serde_json::Value {
    serde_json::from_str(include_str!("recorded.json")).unwrap()
}

fn check_recording(actual: &serde_json::Value) {
    assert_eq!(actual, &recorded(), "4.0.7 response changed");
}

#[test]
#[should_panic(expected = "4.0.7 response changed")]
fn rejects_changed_response() {
    let mut actual = recorded();
    actual["scores"][0]["rows"][0]["score"] = json!(-1.0);
    check_recording(&actual);
}
