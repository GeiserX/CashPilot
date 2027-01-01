//! Recorded on synthetic inputs with CashPilot 4.0.7 at 93dda27bb.
#![cfg(target_os = "linux")]

mod common;

use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_net_earnings::{Caller, Snapshot, demo_router};
use common::{base, devices, fleet, running};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn case(data: Snapshot, days: i64) -> Value {
    let mut fixture = json!({
        "days":days, "config":data.config, "earned":data.earned, "inventory":data.inventory,
        "services":data.services, "fiat":data.rates.fiat, "crypto":data.rates.crypto_usd
    });
    let app = demo_router(move |_| Some(data.clone()));
    let request = Request::builder()
        .extension(Caller::Viewer)
        .uri(format!("/api/earnings/net?days={days}"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    fixture["expected"] = serde_json::from_slice(&bytes).unwrap();
    fixture
}

#[tokio::test]
async fn compare_pinned_server() {
    let mut cases = vec![
        case(base(), 30).await,
        case(fleet(), 30).await,
        case(devices(), 7).await,
        case(Snapshot::default(), 0).await,
    ];
    let mut data = fleet();
    data.config.remove("power_price_per_kwh");
    cases.push(case(data.clone(), 30).await);
    data.config
        .insert("electricity_price_per_kwh".into(), "0.21".into());
    data.config.remove("power_currency");
    data.rates.fiat.insert("EUR".into(), 0.84);
    cases.push(case(data.clone(), -1).await);
    data.config
        .insert("power_price_per_kwh".into(), "malformed".into());
    cases.push(case(data.clone(), 7).await);
    data.config.remove("power_price_per_kwh");
    data.inventory = None;
    cases.push(case(data.clone(), 7).await);
    data.rates.fiat.clear();
    cases.push(case(data, 7).await);
    let mut data = devices();
    data.inventory.as_mut().unwrap().containers[1].cpu_percent = Some(60.0);
    cases.push(case(data.clone(), 31).await);
    data.config
        .insert("power_device_device_watts".into(), "0.9".into());
    cases.push(case(data.clone(), 30).await);
    data.inventory = None;
    cases.push(case(data, 30).await);
    let mut data = devices();
    data.inventory.as_mut().unwrap().workers = fleet().inventory.unwrap().workers;
    data.inventory
        .as_mut()
        .unwrap()
        .containers
        .extend([running(2, "cpu", None), running(2, "device", None)]);
    data.config
        .insert("worker_vps_unmetered".into(), "1".into());
    cases.push(case(data, 30).await);

    let total = cases.len();
    check_recording(&json!(cases));
    println!("\nserver GET /api/earnings/net success=1 full=1 cases={total}/{total}");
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
    actual[0]["expected"]["window_days"] = json!(999);
    check_recording(&actual);
}
