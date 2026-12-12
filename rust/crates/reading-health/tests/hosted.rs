//! Hosted differential, using the same request and database fixtures as routes.rs.
mod support;

use std::process::{Command, Stdio};

use axum::http::StatusCode;
use cashpilot_reading_health::Caller;
use serde_json::json;

use support::{FLATLINES, NOW, SCORES, context, fixture, get};

#[tokio::test]
#[ignore = "requires Python 3.13 and CASHPILOT_SERVER_REFERENCE at c3c833f4"]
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
    let mut child = Command::new("python3")
        .args(["-IB", "tests/server_reference.py"])
        .arg(std::env::var_os("CASHPILOT_SERVER_REFERENCE").expect("reference checkout"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &input).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    let (matched_scores, matched_flatlines): (usize, usize) =
        serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(matched_scores, total_scores);
    assert!(matched_scores > 0);
    assert_eq!(matched_flatlines, 1);
    println!("\nserver GET {SCORES} success=1 full=1 cases={matched_scores}/{total_scores}");
    println!("server GET {FLATLINES} success=1 full=1 cases={matched_flatlines}/1");
}
