use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

const READONLY_KEY: &str = "companion-ro-key-111111";
const ADMIN_KEY: &str = "companion-adm-key-222222";
const FLEET_KEY: &str = "companion-flt-key-333333";
const SEED_PREV_DATE: &str = "2026-12-09";
const SEED_DATE: &str = "2026-12-10";
const SEED_TS: &str = "2026-12-10 00:00:00";

fn companion_owner_pw() -> String {
    format!("{}{}{}", "Companion", "Owner", "123!")
}

fn setup_companion_server_with_clock(
    seed_prev_date: &str,
    seed_date: &str,
    seed_ts: &str,
    fixed_now: Option<DateTime<Utc>>,
) -> (tempfile::TempDir, Arc<ServerStore>, axum::Router) {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password(&companion_owner_pw()).unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO deployments (slug, container_id, status) VALUES ('honeygain', 'cid-hg', 'running')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, account_id) \
             VALUES ('honeygain', 10.0, 'USD', ?1, 'server', '')",
            rusqlite::params![seed_prev_date],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, account_id) \
             VALUES ('honeygain', 14.25, 'USD', ?1, 'server', '')",
            rusqlite::params![seed_date],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at, confirmed_at) \
             VALUES ('honeygain', 2.5, 'USD', 1, 'paypal', ?1, ?1)",
            rusqlite::params![seed_ts],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (id, name, url, client_id, status, key_confirmed, registered_at) \
             VALUES (1, 'worker-1', 'http://10.0.0.5:8081', 'worker-1', 'online', 1, ?1)",
            rusqlite::params![seed_ts],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('image_updates', '{\"mode\": \"auto\", \"hour\": 4}')",
            [],
        )
        .unwrap();
    });

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("companion-gate-secret-key-0123456789"),
        bearer: BearerKeys {
            readonly: Some(Secret::new(READONLY_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            fleet: Some(Secret::new(FLEET_KEY)),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: true,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now,
    })
    .unwrap();

    (dir, store, routers.ui)
}

fn setup_companion_server() -> (tempfile::TempDir, Arc<ServerStore>, axum::Router) {
    setup_companion_server_with_clock(SEED_PREV_DATE, SEED_DATE, SEED_TS, None)
}

// The server caches its catalog for the process lifetime. Start this case in a
// separate process so parallel tests cannot populate the cache from the live catalog.
fn run_with_recorded_services() {
    use flate2::read::GzDecoder;
    use std::{
        collections::BTreeMap,
        fs,
        path::{Component, Path},
        process::Command,
    };

    // The 81 service files, catalog rules and Spanish overlay at 93dda27bb.
    let archive = include_bytes!("fixtures/companion_services.json.gz");
    let files: BTreeMap<String, String> =
        serde_json::from_reader(GzDecoder::new(&archive[..])).unwrap();
    assert_eq!(files.len(), 85);
    assert!(files.contains_key("_i18n/es.yml"));
    let dir = tempfile::tempdir().unwrap();
    for (name, yaml) in files {
        assert!(
            Path::new(&name)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        );
        let dest = dir.path().join(name);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(dest, yaml).unwrap();
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "real_companion_operations_satisfy_3x_parity"])
        .env("CASHPILOT_SERVICES_DIR", dir.path())
        .env("COMPANION_REPLAY_CHILD", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "companion replay failed: {stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_response_body(path: &str, actual: &Value, expected: &Value) {
    assert!(
        actual == expected,
        "companion op GET {path} body mismatch against recorded 3.x response"
    );
}

#[test]
#[should_panic(expected = "companion op GET /api/services/honeygain body mismatch")]
fn changed_service_response_fails_the_companion_check() {
    let golden: Value =
        serde_json::from_str(include_str!("fixtures/companion_3x_golden.json")).unwrap();
    let path = "/api/services/honeygain";
    let expected = &golden["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == path)
        .unwrap()["body"];
    let mut changed = expected.clone();
    changed["name"] = json!("unexpected name");
    assert_response_body(path, &changed, expected);
}

#[tokio::test]
async fn real_companion_operations_satisfy_3x_parity() {
    if std::env::var_os("COMPANION_REPLAY_CHILD").is_none() {
        run_with_recorded_services();
        return;
    }
    // Compare each sampled route with the original response at the same UTC time.
    let golden_raw = include_str!("fixtures/companion_3x_golden.json");
    let golden: Value = serde_json::from_str(golden_raw).unwrap();
    let frozen_now = DateTime::parse_from_rfc3339(golden["frozen_now"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let (_dir, _store, app) =
        setup_companion_server_with_clock(SEED_PREV_DATE, SEED_DATE, SEED_TS, Some(frozen_now));
    let sampled = golden["routes"].as_array().unwrap();
    assert_eq!(sampled.len(), 12);

    let carried_in_golden: &[&str] = &[];

    for entry in sampled {
        let path = entry["path"].as_str().unwrap();
        let role = entry["role"].as_str().unwrap();
        let key = if role == "readonly" {
            READONLY_KEY
        } else {
            ADMIN_KEY
        };
        let expected_status = entry["status"].as_u64().unwrap() as u16;
        let expected_ct = entry["content_type"].as_str().unwrap();
        let expected_body = &entry["body"];

        let mut req_builder =
            Request::get(path).header(header::AUTHORIZATION, format!("Bearer {key}"));
        if let Some(extra_headers) = entry.get("headers").and_then(Value::as_object) {
            for (hname, hval) in extra_headers {
                req_builder = req_builder.header(hname.as_str(), hval.as_str().unwrap());
            }
        }
        let resp = app
            .clone()
            .oneshot(req_builder.body(Body::empty()).unwrap())
            .await
            .unwrap();

        if carried_in_golden.contains(&path) {
            assert_eq!(expected_status, 200, "3.x golden for {path} must be 200");
            assert_eq!(
                resp.status(),
                StatusCode::NOT_IMPLEMENTED,
                "carried companion op GET {path} must return explicit 501"
            );
            let body_bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
            let actual_body: Value = serde_json::from_slice(&body_bytes).unwrap();
            assert_eq!(
                actual_body,
                json!({ "detail": "not_implemented_in_rust_yet" }),
                "carried companion op GET {path} must return explicit 501 detail"
            );
            continue;
        }

        assert_ne!(
            resp.status(),
            StatusCode::NOT_IMPLEMENTED,
            "real companion op GET {path} must never return 501"
        );
        assert_eq!(
            resp.status().as_u16(),
            expected_status,
            "companion op GET {path} status mismatch"
        );
        let actual_ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert_eq!(
            actual_ct, expected_ct,
            "companion op GET {path} content-type mismatch"
        );
        let body_bytes = to_bytes(resp.into_body(), 8 * 1024 * 1024).await.unwrap();
        let mut actual_body: Value = serde_json::from_slice(&body_bytes).unwrap();
        if path.starts_with("/api/services") {
            // 4.1 adds this block to the services with a browser extension. 3.x has none.
            for service in actual_body.as_array_mut().into_iter().flatten() {
                service.as_object_mut().unwrap().remove("browser_extension");
            }
        }
        if path.starts_with("/api/workers") {
            // 4.1 says how each Docker worker is linked. 3.x has no such field.
            let workers = match &mut actual_body {
                Value::Array(list) => list.iter_mut().collect(),
                one => vec![one],
            };
            for worker in workers {
                let link = worker.as_object_mut().unwrap().remove("link").unwrap();
                let expected = json!({"state": "legacy", "id": null, "can_unpair": false});
                assert_eq!(link, expected, "{path}");
            }
        }
        assert_response_body(path, &actual_body, expected_body);
    }

    // 2. Remaining real GET companion endpoints (status + JSON content-type).
    let other_real_get_ops: &[(&str, &str, StatusCode)] = &[
        ("/api/earnings/breakdown", READONLY_KEY, StatusCode::OK),
        ("/api/earnings/daily", ADMIN_KEY, StatusCode::OK),
        ("/api/earnings/history", ADMIN_KEY, StatusCode::OK),
    ];

    for (path, key, expected_status) in other_real_get_ops {
        let resp = app
            .clone()
            .oneshot(
                Request::get(*path)
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(
            resp.status(),
            StatusCode::NOT_IMPLEMENTED,
            "real companion op GET {path} must never return 501"
        );
        assert_eq!(
            resp.status(),
            *expected_status,
            "companion op GET {path} parity mismatch"
        );
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert_eq!(ct, "application/json", "GET {path} must return JSON");
    }

    // Op 21: POST /login (HA) -> 303 + session cookie
    let owner_pw = companion_owner_pw();
    let login_resp = app
        .clone()
        .oneshot(
            Request::post("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("username=owner&password={owner_pw}")))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login_resp.status(), StatusCode::SEE_OTHER);
    assert!(login_resp.headers().contains_key(header::SET_COOKIE));

    // Op 27: POST /api/config (n8n) -> 200 {"status": "saved"}
    let cfg_resp = app
        .clone()
        .oneshot(
            Request::post("/api/config")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"data": {"power_currency": "USD"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cfg_resp.status(), StatusCode::OK);
    let cfg_json: Value =
        serde_json::from_slice(&to_bytes(cfg_resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(cfg_json, json!({"status": "saved"}));

    // Op 29: POST /api/workers/heartbeat (Android) -> 200 + worker_key
    let hb_resp = app
        .clone()
        .oneshot(
            Request::post("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "Pixel-8",
                        "client_id": "android-pixel-8",
                        "apps": [],
                        "system_info": {"os": "android", "device_type": "phone"}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(hb_resp.status(), StatusCode::OK);
    let hb_json: Value =
        serde_json::from_slice(&to_bytes(hb_resp.into_body(), 16 * 1024).await.unwrap()).unwrap();
    assert!(hb_json["worker_key"].as_str().is_some());

    // Op 25: DELETE /api/workers/{worker_id} (n8n) -> 200 {"status": "deleted"}
    let del_resp = app
        .clone()
        .oneshot(
            Request::delete("/api/workers/1")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    let del_json: Value =
        serde_json::from_slice(&to_bytes(del_resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(del_json, json!({"status": "deleted"}));
}

/// The 11 carried companion operations (7 Docker/collector runtime ops + 4 honest 501 ops
/// from F2) are carried to train2/B17b: they MUST enforce auth/roles and return explicit
/// 501 {"detail":"not_implemented_in_rust_yet"} rather than claiming fake success.
/// R4 item 2: Prove the companion gate is date-independent and will not break on 2027-01-01.
/// With `fixed_now` set to `2027-01-15T12:00:00Z`, the unshifted 2026-12 seed reports `month: 0.0`
/// (proving the injected clock controls `/api/earnings/summary`), while shifting the seed by one
/// month (`2027-01-09` / `2027-01-10`) matches the recorded golden `/api/earnings/summary` body.
#[tokio::test]
async fn companion_gate_clock_is_date_independent_on_2027_01_15() {
    let golden: Value =
        serde_json::from_str(include_str!("fixtures/companion_3x_golden.json")).unwrap();
    let expected_summary = golden["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"].as_str() == Some("/api/earnings/summary"))
        .expect("golden /api/earnings/summary entry")
        .get("body")
        .unwrap();

    let jan_2027 = DateTime::parse_from_rfc3339("2027-01-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    // Unshifted 2026-12 seed evaluated on 2027-01-15 -> month drops to 0.0.
    let (_d1, _s1, app_unshifted) =
        setup_companion_server_with_clock(SEED_PREV_DATE, SEED_DATE, SEED_TS, Some(jan_2027));
    let resp_unshifted = app_unshifted
        .oneshot(
            Request::get("/api/earnings/summary")
                .header(header::AUTHORIZATION, format!("Bearer {READONLY_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_unshifted.status(), StatusCode::OK);
    let body_unshifted: Value = serde_json::from_slice(
        &to_bytes(resp_unshifted.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        body_unshifted["month"],
        json!(0.0),
        "fixed_now=2027-01-15 must move 2026-12 earnings out of current month"
    );

    // Seed shifted by one month (2027-01-09 / 2027-01-10) evaluated on 2027-01-15 -> matches golden.
    let (_d2, _s2, app_shifted) = setup_companion_server_with_clock(
        "2027-01-09",
        "2027-01-10",
        "2027-01-10 00:00:00",
        Some(jan_2027),
    );
    let resp_shifted = app_shifted
        .oneshot(
            Request::get("/api/earnings/summary")
                .header(header::AUTHORIZATION, format!("Bearer {READONLY_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_shifted.status(), StatusCode::OK);
    let body_shifted: Value = serde_json::from_slice(
        &to_bytes(resp_shifted.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let mut expected_shifted = expected_summary.clone();
    expected_shifted["latest_reading"] = json!("2027-01-10");
    assert_eq!(body_shifted, expected_shifted);
}

#[tokio::test]
async fn unknown_api_route_enforces_auth_and_returns_3x_404() {
    let (_dir, _store, app) = setup_companion_server();

    let unknown: &[(Method, &str)] = &[(Method::GET, "/api/unimplemented-route-check")];

    for (method, path) in unknown {
        // Unauthorized -> 401
        let anon = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(*path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(anon.status(), StatusCode::UNAUTHORIZED, "{method} {path}");

        // Authorized -> 3.x 404
        let auth_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method.clone())
                    .uri(*path)
                    .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            auth_resp.status(),
            StatusCode::NOT_FOUND,
            "unknown route {method} {path} must return 3.x 404"
        );
        let body: Value =
            serde_json::from_slice(&to_bytes(auth_resp.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body, json!({"detail": "Not Found"}));
    }
}
