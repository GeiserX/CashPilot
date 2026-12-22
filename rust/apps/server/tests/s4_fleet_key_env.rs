//! Finding 7 of the S4 review: the fleet key source and the enrollment
//! command's compose reference come from the environment as in 3.x
//! (`app/fleet_key.py:44-54`, `app/enrollment.py:164-167`, `app/version.py`).
//! Its own test binary, because it sets process environment variables.
use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn f07_fleet_key_source_and_compose_ref_follow_the_environment() {
    // SAFETY: this binary has one test, so no other thread reads the environment.
    unsafe {
        std::env::set_var("CASHPILOT_API_KEY", "flt-s4-env-444444");
        std::env::remove_var("CASHPILOT_FLEET_API_KEY");
        std::env::remove_var("CASHPILOT_VERSION");
    }
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password("StrongPass123!").unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![hash],
        )
        .unwrap();
    });
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("s4-env-secret-0123456789abcdef0123456789"),
        bearer: BearerKeys {
            readonly: None,
            admin: None,
            fleet: Some(Secret::new("flt-s4-env-444444")),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();
    let cookie = format!(
        "cashpilot_session={}",
        routers.auth.sessions.create_token(1, "owner", Role::Owner)
    );
    let app = routers.ui;

    let (status, body) = call(
        &app,
        Request::get("/api/fleet/api-key")
            .header(header::COOKIE, &cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "is_set": true, "source": "env" }));

    let enroll = |name: &str| {
        Request::post("/api/fleet/enrollment-tokens")
            .header(header::COOKIE, &cookie)
            .header(header::HOST, "localhost")
            .header(header::ORIGIN, "http://localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": name,
                    "ui_url": "http://192.168.1.10:8080",
                    "address": "192.168.1.20",
                })
                .to_string(),
            ))
            .unwrap()
    };
    let compose = |body: &Value, git_ref: &str| {
        let command = body["command"].as_str().unwrap();
        assert!(
            command.contains(&format!(
                "https://raw.githubusercontent.com/GeiserX/CashPilot/{git_ref}/docker-compose.worker.yml"
            )),
            "{command}"
        );
    };

    // No release version set: the compose file comes from main.
    let (status, body) = call(&app, enroll("box-1")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    compose(&body, "main");

    // A release version names its tag.
    // SAFETY: as above.
    unsafe { std::env::set_var("CASHPILOT_VERSION", "4.2.0") };
    let (status, body) = call(&app, enroll("box-2")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    compose(&body, "v4.2.0");

    let stored: i64 = store.with_connection(|conn| {
        conn.query_row("SELECT COUNT(*) FROM enrollment_tokens", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(stored, 2);
}
