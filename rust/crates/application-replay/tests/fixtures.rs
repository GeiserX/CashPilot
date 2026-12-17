//! Positive probes of the composed application using synthetic extensions only.
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header, request::Builder},
    response::Response,
};
use cashpilot_application_replay::routes;
use cashpilot_heartbeat_api::{ActivityMode, AuthKeyKind, Caller as Reporter};
use cashpilot_server_application::{Caller, Observations};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn send(app: &Router, request: Builder, body: Body) -> Response {
    let request = request.body(body).unwrap();
    let path = request.uri().clone();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    response
}

async fn payload(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn fixture_reads_reach_their_providers() {
    let app = routes().unwrap();
    for (request, pointer, expected) in [
        (Request::get("/api/health"), "/status", json!("ok")),
        (
            Request::get("/api/earnings/daily?days=1"),
            "/0/date",
            json!("Jan 01"),
        ),
        (
            Request::get("/api/exchange-rates")
                .extension(Caller {
                    uid: 1,
                    role: "viewer".into(),
                })
                .extension(Observations::for_group(
                    "readings",
                    json!({"rates":{"fiat":{"EUR":0.75}}}),
                )),
            "/fiat/EUR",
            json!(0.75),
        ),
        (
            Request::get("/api/earnings/net?days=7")
                .extension(cashpilot_net_earnings::Caller::Viewer),
            "/window_days",
            json!(7),
        ),
        (
            Request::get("/api/earnings/payouts").extension(cashpilot_payout_api::Caller::Viewer),
            "/confirmed",
            json!([]),
        ),
        (
            Request::get("/api/health/scores").extension(cashpilot_reading_health::Caller::Viewer),
            "",
            json!([]),
        ),
        (
            Request::get("/api/preferences").extension(cashpilot_preferences_api::Caller {
                uid: 1,
                role: "viewer".into(),
            }),
            "/setup_mode",
            json!("fresh"),
        ),
        (
            Request::get("/api/collector-alerts")
                .extension(cashpilot_notification_api::Caller::Viewer),
            "/alerts",
            json!([]),
        ),
    ] {
        let path = request.uri_ref().unwrap().clone();
        let value = payload(send(&app, request, Body::empty()).await).await;
        assert_eq!(value.pointer(pointer), Some(&expected), "{path}");
    }
    let csv =
        Request::get("/api/earnings/income.csv").extension(cashpilot_income_api::Caller::Admin);
    let response = send(&app, csv, Body::empty()).await;
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/csv; charset=utf-8"
    );
}

#[tokio::test]
async fn heartbeat_registry_lives_only_for_one_replay() {
    async fn report(app: &Router, name: &str) -> Value {
        let request = Request::post("/api/workers/heartbeat")
            .header(header::CONTENT_TYPE, "application/json")
            .extension(Reporter {
                client_id: name.into(),
                activity: ActivityMode::Disabled,
                key_kind: AuthKeyKind::OwnKey,
            });
        let body = Body::from(json!({"name":name}).to_string());
        let response = send(app, request, body).await;
        assert!(
            response
                .extensions()
                .get::<cashpilot_heartbeat_api::Receipt>()
                .is_some()
        );
        payload(response).await
    }

    let app = routes().unwrap();
    assert_eq!(report(&app, "sample-a").await["worker_id"], 1);
    assert_eq!(report(&app, "sample-b").await["worker_id"], 2);
    assert_eq!(report(&app, "sample-a").await["worker_id"], 1);
    assert_eq!(report(&routes().unwrap(), "sample-b").await["worker_id"], 1);
}
