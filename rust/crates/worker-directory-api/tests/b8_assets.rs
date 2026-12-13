use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_worker_directory_api::{Caller, Fixture, Intent, detail, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

#[tokio::test]
async fn trailing_dot_localhost_is_refused() {
    let app = routes();
    for url in [
        "http://localhost./",
        "https://localhost./",
        "https://localhost.localdomain./",
    ] {
        let f = json!({
            "now": "2026-01-31T00:00:00Z",
            "workers": [
                {
                    "id": 1,
                    "name": "Local",
                    "client_id": "local-1",
                    "key_confirmed": true,
                    "status": "online",
                    "url": url,
                    "system_info": {}
                }
            ]
        });
        let req = Request::builder()
            .method("POST")
            .uri("/api/workers/1/command")
            .extension(Fixture(f))
            .extension(Caller {
                uid: 1,
                role: "writer".into(),
            })
            .header("content-type", "application/json")
            .body(Body::from(json!({"command": "stop"}).to_string()))
            .unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        let status = response.status().as_u16();
        let intent = response.extensions().get::<Intent>().cloned();
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(status, 400, "url={url}");
        assert_eq!(
            body["detail"], "Worker URL points to localhost",
            "url={url}"
        );
        assert!(intent.is_none(), "url={url}");
    }
}

#[test]
fn subsecond_timestamps_preserve_precision_for_enrollment_and_miners() {
    let raw = json!({
        "id": 3,
        "name": "Pending",
        "client_id": "cloud",
        "status": "offline",
        "url": "https://offline.invalid",
        "key_confirmed": false,
        "key_issued_at": "2026-01-30 00:00:00",
        "system_info": {
            "miners": {
                "read_at": "2026-01-30T23:59:00.123456Z",
                "devices": [
                    {
                        "ok": true,
                        "target": "miner-one",
                        "protocol": "axeos",
                        "read_at": "2026-01-30T23:59:00.654321Z",
                        "watts": 14
                    }
                ]
            }
        }
    });

    let expired = detail(&raw, &json!("2026-01-31T00:00:00.700000Z"), true);
    assert_eq!(expired["enrollment"], "incomplete");
    assert_eq!(expired["locked_out"], true);
    assert_eq!(
        expired["system_info"]["miners"]["read_at"],
        "2026-01-30T23:59:00.123456+00:00"
    );
    assert_eq!(
        expired["system_info"]["miners"]["devices"][0]["read_at"],
        "2026-01-30T23:59:00.654321+00:00"
    );

    let at_boundary = detail(&raw, &json!("2026-01-31T00:00:00Z"), true);
    assert_eq!(at_boundary["enrollment"], "pending");
    assert_eq!(at_boundary["locked_out"], false);
}

#[test]
fn read_at_prints_microseconds_like_python_isoformat() {
    let raw = |at: &str| {
        json!({"id": 4, "name": "Rig", "client_id": "rig", "status": "online",
               "url": "https://rig.invalid", "key_confirmed": true,
               "system_info": {"miners": {"read_at": at, "devices": []}}})
    };
    let now = json!("2026-01-31T00:00:00Z");
    for (input, expected) in [
        ("2026-01-30T23:59:00.5Z", "2026-01-30T23:59:00.500000+00:00"),
        (
            "2026-01-30T23:59:00.123456789Z",
            "2026-01-30T23:59:00.123456+00:00",
        ),
        ("2026-01-30T23:59:00.000000Z", "2026-01-30T23:59:00+00:00"),
        ("2026-01-30T23:59:00Z", "2026-01-30T23:59:00+00:00"),
    ] {
        let row = detail(&raw(input), &now, true);
        assert_eq!(row["system_info"]["miners"]["read_at"], expected, "{input}");
    }
}
